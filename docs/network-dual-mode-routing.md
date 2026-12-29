# YQdesk 双模式智能网络选路架构与开发设计文档（标准 QUIC/中继 & OpenGNB 虚拟专网）

> 本文保留早期设计目标。当前三种策略在目录、LAN、票据目标上的行为不同。2.5 秒是特定直拨尝试的预算，整个连接和线路重拨耗时另计。见 [0.5 选路审查](review-0.5/README.md#连接链路审查)。

> **适用版本**：v0.3.1+\
> **覆盖范围**：`yq-core`（网络配置、路径分类、代理规则与诊断）、`yq-ffi`（双端点建连、中继→GNB 后台热切、物理网卡冲突治理）、`app_flutter`（三档策略设置与 HUD 精细链路标识）

---

## 1. 设计目标与核心原则

YQdesk 需要同时覆盖两类用户网络环境：

1. **不开 GNB（默认开箱即用）**：零额外驱动、零管理员权限，覆盖跨平台桌面端、移动端与 Web 门户，依托 `iroh` QUIC（BBR3 + `MTU <= 1380`）完成「局域网 → 公网 IPv6/STUN P2P → 自建 `8711` 中继 → n0 公共中继」全自动选路，并在代理 TUN 场景提供物理网卡穿透绑定。
2. **开启 GNB（OpenGNB 虚拟专网增强）**：面向跨省跨运营商对称 NAT、企业内网限流或希望零中继高码率（`> 20 Mbps`）的场景，在原有体系之上叠加 OpenGNB L3 虚拟专网（`10.199.0.0/16`），以**「优先 `2.5s` 零中继直拨 + 瞬时失败无缝回退 + 会话期中继→GNB 后台热切」**实现只提速、不降可用性。

### 架构不变量（Invariants）
- **单一事实源**：所有远控会话链路类型一律由 `iroh::endpoint::Path::remote_addr()` 实时真值判定，禁止前端通过字符串关键字猜测。
- **永不退化连通性**：任何模式下的 GNB 零中继直拨均受 `2.5s` 硬超时保护，遇非鉴权类瞬时失败（超时/不可达/传输中断）立即无缝回退目录 + 自建/公共中继。
- **物理网卡穿透与 GNB 无冲突**：开启 GNB 且非 `standard` 模式时，被控端自动保持 `0.0.0.0:0` 全网卡监听，避免单物理 IP 绑定导致内核丢弃 `10.199.0.x` WinTun 报文。
- **零断流优先的热切纪律**：会话运行于中继时，先经由 `endpoint.network_change()` 促成 `iroh` 原生无感多路径升直连；仅当后台 UDP `48710` 验签探活实测目标 `10.199.x.y` 已通、无活跃文件传输/远程终端、且本会话尚未执行过自动热切时，才执行最多 1 次免密静默热切（`RESUME_GRACE = 120s`），彻底杜绝震荡断流。

---

## 2. 极简三档连接策略（`NetworkRouteMode`）

持久化字段：`SettingsFile.network_route_mode`（`settings.json`），默认 `"auto"`，向后兼容旧版配置缺失字段。

| 策略值 | UI 名称 | 建连时是否尝试 GNB `2.5s` 零中继直拨 | 物理网卡穿透（`direct_physical_nic`） | 会话期中继→GNB 热切 | 适用场景 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `auto`（默认） | **自动推荐** | 仅当本机 GNB 正在运行时自动启用；未开 GNB 时零开销直接走标准方案 | 未开 GNB 时按用户开关生效；开启 GNB 时自动回退 `0.0.0.0:0` 保障双网段互通 | GNB 运行时启用（阶段 1 无感多路径 + 阶段 2 单次验通静默热切） | 绝大多数用户（默认推荐） |
| `standard` | **标准直连+中继** | **严格跳过**（即使后台挂载了 GNB 也不做 `2.5s` 虚拟 IP 探测） | 完全按用户开关生效 | 仅执行常规 `RelayP2pUpgrader` 公网/局域网 P2P 重探，跳过 GNB 探活与热切 | 局域网/公网 IPv6 良好、或临时排查 GNB 干扰 |
| `gnb_first` | **GNB 专网优先** | 只要 GNB 运行中即最高优先级直拨 `10.199.x.y`（含 `350ms` UDP `48710` 按需单播寻址） | GNB 运行时自动保持 `0.0.0.0:0` 监听，确保 `10.199.0.x` 畅通 | 启用（阶段 1 无感多路径 + 阶段 2 单次验通静默热切 + HUD 显式一键热切入口） | 双端对称 NAT、跨运营商高频远控、追求零中继满带宽 |

---

## 3. 双模式总控选路流程

```mermaid
flowchart TD
    Start["发起远控 connect(target)"] --> ModeCheck{"route_mode != standard\n且本地 gnb.running?"}
    ModeCheck -->|否（不开 GNB / standard）| StdPath["方案 A：标准 QUIC 端点\n(可选 direct_physical_nic 绑定)"]
    ModeCheck -->|是（auto+GNB / gnb_first）| ResolveGnb["解析目标 GNB 虚拟地址\n1. lan_cache 缓存\n2. 目录地址 IPv4 匹配\n3. 350ms UDP 48710 单播探测 10.199.x.y"]
    ResolveGnb -->|命中有效 10.199.x.y:port| ZeroDial["零中继端点 RelayOpt::Disabled\n2.5s 硬超时直拨 GNB"]
    ResolveGnb -->|未命中| StdPath
    ZeroDial -->|成功| LiveDirect["进入会话：GNB P2P (无中继 20Mbps 封顶)"]
    ZeroDial -->|鉴权/拒绝错误| FailAuth["直接返回鉴权提示（不回退）"]
    ZeroDial -->|超时或瞬态传输错| StdPath
    StdPath --> RelayLadder["iroh 多路径建连\n局域网/IPv6/STUN P2P ↔ 自建 8711 ↔ n0 公共中继热备"]
    RelayLadder -->|直连打通| LiveP2P["进入会话：LAN 直连 / P2P 直连"]
    RelayLadder -->|经中继出画| LiveRelay["进入会话：自建中继 / 公共中继\n(码率上限 20 Mbps)"]
    LiveRelay --> Upgrader["后台热升级调度 (8s -> 15s -> 30s, <=12 轮)"]
    Upgrader --> Stage1["阶段 1（零断流）：\n主/被控端 endpoint.network_change()\n促使 iroh 原生多路径切换直连"]
    Stage1 -->|仍在中继 且 GNB 可用| ProbeGnb["非阻塞 350ms UDP 48710\n验签探活目标 10.199.x.y"]
    ProbeGnb -->|验通 且 经过>=1轮无感升级| BusyCheck{"存在活跃文件传输\n或远程终端?"}
    BusyCheck -->|否 且 本会话热切次数==0| AutoSwap["阶段 2（单次静默热切）：\n关闭旧中继连接 -> supervise_sessions\n凭 RESUME_GRACE=120s 免密切至 GNB"]
    BusyCheck -->|是 / 已热切过| HudHint["点亮 hudGnbUpgradeReady=true\nHUD 展示「切 GNB 直连」按钮由用户确认"]
```

---

## 4. 五类链路真值判定规范（`RouteKind`）

在 `crates/yq-core/src/transport/route.rs` 中实现纯函数 `classify_transport_addr(addr: &TransportAddr, custom_relay_host: Option<&str>) -> RouteKind`：

| `TransportAddr` 形态 | 判定条件 | `RouteKind` | 序列化值 (`hudPathKind`) | `hudRelay` | HUD 展示文案 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `Ip(SocketAddr::V4(v4))` | `v4` 属于 `10.199.0.0/16`（OpenGNB 虚拟专网段） | `Gnb` | `"gnb"` | `false` | `GNB P2P` |
| `Ip(sock)` | 非 GNB 网段的私网/环回/链路本地地址（RFC1918 `10/8`, `172.16/12`, `192.168/16`、`127/8`、`169.254/16`、IPv6 `::1` / `fc00::/7` / `fe80::/10`） | `Lan` | `"lan"` | `false` | `LAN 直连` |
| `Ip(sock)` | 其余公网 IPv4 或全局单播 IPv6 | `P2p` | `"p2p"` | `false` | `P2P 直连` |
| `Relay(url)` | host 匹配已配置自建中继域名/IP，或不属于 n0 公共域名（`.iroh.link` / `.n0.computer`） | `SelfRelay` | `"self_relay"` | `true` | `自建中继` |
| `Relay(url)` | host 为 `.iroh.link` 或 `.n0.computer` | `PublicRelay` | `"public_relay"` | `true` | `公共中继` |
| 无选中路径 / 未知 | 默认兜底 | `Unknown` | `""` | `false` | 按 `hudRelay` 兼容回退 `Relay 中继` / `P2P 直连` |

> **向后兼容**：`ConnectionInfo` 保留既有 `path: PathKind` 字段不破坏旧调用方；`SessionSnapshot` 保留 `hud_relay: bool` 并新增 `hud_path_kind: String`、`hud_gnb_upgrade_ready: bool`。

---

## 5. 中继 → GNB 两阶段后台热切详细设计

### 5.1 为什么分两阶段
1. **阶段 1（零断流优先）**：当被控端未锁定单物理网卡（监听 `0.0.0.0:0`）时，WinTun 分配的 `10.199.0.x` 地址会随 `endpoint.network_change()` 进入 `iroh` 的本地候选地址集合，并通过中继发送 `CallMeMaybe` 自动完成 QUIC 多路径迁移，**画面零中断、音视频零抖动**。
   - **被控端联动**：`GnbCoordinator` 在后台轮询 `gnb_ctl` 时，每当观察到在线直连对端数增加或本机 GNB 状态由停止转为运行，立即通过 `Notify` 唤醒被控待机端触发一次 `endpoint.network_change().await`。
2. **阶段 2（验通后单次静默热切）**：若因对称 NAT 映射或早期路由表原因，经过至少 1 轮阶段 1 无感探测后仍停留在中继，但后台 `350ms` UDP `48710` 单播探活已**验签确认**对端 `10.199.x.y:<quic_port>` 可达：
   - 更新 `lan_cache`，确保下次 `dial_once` 直接拿到最新的 GNB `EndpointAddr`；
   - 将 `s.session.hud_gnb_upgrade_ready = true` 同步至前端 HUD；
   - 若满足 `auto_hot_swap_allowed`（`route_mode != "standard"`、当前无活跃文件传输且不在终端交互态、本会话自动热切次数 `== 0`、已完成至少 1 轮无感重探），自动触发一次静默热切（发送内部 `UpgradeToGnb` 控制动作关闭当前中继连接，由 `supervise_sessions` 零退避立即重拨并命中 `gnb_node` 零中继直连，且依托被控端 `RESUME_GRACE = 120s` 信任窗口免密免弹窗秒连）；
   - 若当前正在传文件或敲终端，**绝不打断用户**，仅在 HUD 展示「切 GNB 直连」轻按钮，由用户在合适时机点击调用 FFI `{"op":"trigger_gnb_hot_upgrade"}`。

---

## 6. 代理分流规则增强（Clash / Mihomo / Surge / Sing-box）

在 `crates/yq-core/src/net_iface.rs::build_proxy_direct_rules` 中补齐 OpenGNB 放行项（新增可选参数 `gnb_index_addr: Option<&str>`，同时提供兼容包装或更新所有内部调用方）：

- 进程放行新增：`PROCESS-NAME,gnb.exe,DIRECT`、`PROCESS-NAME,gnb,DIRECT`；
- 虚拟内网放行新增：`IP-CIDR,10.199.0.0/16,DIRECT,no-resolve`；
- Index 寻址节点放行：解析 `gnb_index_addr`（格式 `host/port`，默认 `107.172.127.175/9001`），自动生成对应 `IP-CIDR,<ip>/32,DIRECT,no-resolve` 或 `DOMAIN,<host>,DIRECT` 并标注 UDP `9001`（Index 寻址）与 UDP `48710`（局域网/GNB 信标）；
- `dns.fake-ip-filter` 追加 `'+.199.10.in-addr.arpa'` 及非 IP 形式的 Index 域名；
- `build_router_ai_prompt` 同步补充 OpenGNB 放行提示（`10.199.0.0/16` 与 UDP `9001`）。

---

## 7. 跨层接口契约

### 7.1 Rust `yq-core` & `yq-ffi`
- `SettingsFile.network_route_mode: String`（`"auto" | "standard" | "gnb_first"`，默认 `"auto"`）
- `AppStateSnapshot.network_route_mode: String`
- `SessionSnapshot.hud_path_kind: String`（`"lan" | "gnb" | "p2p" | "self_relay" | "public_relay" | ""`）
- `SessionSnapshot.hud_gnb_upgrade_ready: bool`
- 新增 FFI 指令：
  - `{"op": "set_network_route_mode", "mode": "auto" | "standard" | "gnb_first"}`
  - `{"op": "trigger_gnb_hot_upgrade"}`

### 7.2 Flutter (`app_flutter`)
- `YqState.networkRouteMode`（默认 `'auto'`）
- `YqSessionState.hudPathKind`（默认 `''`）、`YqSessionState.hudGnbUpgradeReady`（默认 `false`）
- `YqFfiBridge` & `YqFfiBridgeMock`：`setNetworkRouteMode(String mode)`、`triggerGnbHotUpgrade()`
- UI 变更（严格保留全部既有测试 `Key` 与回退文案）：
  - **设置 → 网络**：在局域网/物理网卡穿透卡片顶部增加三档连接策略选择器 `Key('network_route_mode_selector')`，含自动推荐提示条（联动 `state.doctor` / `state.gnb` 状态）。
  - **远控 HUD（悬浮球、顶部详情卡、重连横幅、移动端 Snug 顶栏）**：统一消费 `hudPathKind` 展示 5 类精确链路标签；当 `hudGnbUpgradeReady && hudRelay` 时显示轻量「切 GNB」按钮 `Key('hud_gnb_hot_upgrade_btn')`。

---

## 8. 验收测试矩阵

1. **`yq-core` 单测**：
   - `classify_transport_addr` 覆盖 6 种场景（`10.199.0.2`→`Gnb`、`192.168.1.5`/`fe80::1`/`fc00::1`→`Lan`、`1.1.1.1`/`240e::1`→`P2p`、自建中继 URL→`SelfRelay`、`.iroh.link`/`.n0.computer`→`PublicRelay`）。
   - `normalize_network_route_mode` 与 `SettingsFile` 向后兼容反序列化测试。
   - `build_proxy_direct_rules` 覆盖 `gnb.exe`、`10.199.0.0/16`、Index IP/域名、`fake-ip-filter`。
2. **`yq-ffi` 单测**：
   - `should_attempt_gnb_direct` 与 `effective_physical_bind_addr`（验证 `gnb_running` 下不锁定单物理网卡、且 `standard` 模式下跳过 GNB 直拨）。
   - `GnbHotUpgradeState` 纯状态机单测（验证：必须经过 1 轮无感重探后才允许自动热切、活跃 IO 阻止自动热切并置位 `upgrade_ready`、每会话最多 1 次自动热切、切回直连后复位状态）。
   - `parse_command_json` 覆盖 `set_network_route_mode` 与 `trigger_gnb_hot_upgrade`。
3. **`app_flutter` 测试**：
   - `YqState` / `YqSessionState` 序列化与 `copyWith`；
   - `settings_screen` 三档连接策略切换测试（`network_route_mode_selector`）；
   - `stream_hud` 5 类精细链路徽章展示 + `hudGnbUpgradeReady` 一键切换按钮交互 + 兼容既有 `Relay 中继` 断言全量回归。
