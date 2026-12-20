# 第 1 步计划 B：控得了（键鼠、剪贴板、授权、串流窗口、操作手感）实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在计划 A 的串流闭环上让主控端能操作被控端：键鼠和文字从主控端到被控端，剪贴板文字双向同步，连接要经被控端同意并分"只看 / 可控制"，串流窗口有工具栏和统计面板，节点私钥落盘，被控端公钥变化有告警界面。操作手感（M9：主控端按下鼠标，到远端的响应显示在主控端屏幕上）由 `yq-bench click` 自动量：同机回环 1080p60 中位数 ≤ 40ms，命令可复现。

**Architecture:** 输入和剪贴板是 `yq-core` 里会话之上的两条新通道。点击、按键、滚轮、文字走一条可靠有序的单向流，优先级最高；鼠标的绝对位移走数据报，带序号，旧的丢弃；剪贴板每条消息一条流，优先级最低。平台接口增加"注入键鼠"和"读写剪贴板"两个 trait，Windows 实现（`SendInput`、`CF_UNICODETEXT`、DPAPI 保护私钥文件）在 `yq-platform-windows`。主控端的采集在 Slint 串流窗口上完成：指针和滚轮用 Slint 的事件，扫描码经 winit 的事件钩子取得，窗口失焦时释放全部按键。授权在握手里完成：被控端问用户，`Welcome` 带上实际授予的权限，只读会话不注入任何输入、不收发剪贴板；被控端的公钥和记录里的不一样时主控端先弹告警，人点了信任才连。主控端和被控端跑在同一台机器上时，注入回来的输入在窗口过程那一层被认出并吞掉，不会自己喂自己。协议版本从 1 升到 2。

**Tech Stack:** Rust stable（MSVC，2024 版）；`iroh` 1.7（QUIC、数据报、流优先级、tokio）；`serde` + `bincode` 2；`windows` 0.101（`SendInput`、剪贴板、DPAPI、窗口子类化）；`slint` ~1.19（`unstable-wgpu-30`、`unstable-winit-030`）及其自带的 winit 0.30.13；`tracing`、`thiserror`、`clap` 4。

**Spec:** `docs/superpowers/specs/2026-12-16-yqdesk-design.md`。直接依据是第 8 节"1. Windows 对 Windows"一行里计划 A 没有覆盖的部分（键鼠、剪贴板文字、串流窗口、统计面板，出口条件"操作手感 ≤ 40ms"）和 2.2 的 M9；细节在 7.0（会话模型）、7.1（密钥与公钥固定）、7.3（通道与流优先级）、7.6（输入）、7.7（剪贴板）、7.9（授权）、7.10（界面）。计划 A 的实测起点和给后续计划的输入在 `docs/bench/phase1a-results.md`。本计划引用的库接口都先在仓库外的草稿工程里编译验证过，出处记在工作区的 `facts-iroh.md`、`facts-slint.md`、`facts-windows.md`。

## 范围

做的：

- 输入协议、被控端 `SendInput` 注入（扫描码按键、Unicode 文字、鼠标绝对位移、按键、滚轮）、主控端采集（Slint 指针事件 + winit 钩子取扫描码 + 输入法提交的文字）、相对鼠标模式（游戏用，锁定指针）。
- 剪贴板文字双向同步，主控端可开关，只读会话不同步。
- 被控端连接提示（来源、请求的权限、允许控制 / 仅允许观看 / 拒绝、超时），权限在核心里强制执行。
- 串流窗口：工具栏（全屏、剪贴板开关、统计开关、文字输入、相对鼠标、关于、断开）、统计面板（直连或中继、往返时间、接收码率、帧率、每一环的延迟、迟到与丢弃的帧数）、"连接中断，等待恢复"提示、只读标记、关于面板（带 Slint 的署名）。
- 节点私钥落盘（DPAPI），被控端公钥变化的告警界面。
- `yq-bench click`：操作手感的自动测量与 `--check`；结果文档与设计文档回写。
- 第一次画文字的时间归因：计时补丁加一个几分钟的实验，数进结果文档（计划 A 结果文档给本计划的输入第 1 条）。修法看数说话，留给计划 C。
- 界面测试不开窗口也能跑：Slint 的软件渲染器顶替窗口系统（`ui_stream_headless.rs`），门禁里每次都跑；只有真窗口才有的东西留给桌面测试。

不做的（属于第 8 节的第 2 步或计划 C）：

- 显示器切换、文件传输按钮、画质档位（第 2 步的多显示器和文件传输；画质在计划 C 的码率自适应）。
- 密码、可信设备名单、服务端（第 2 步）。本计划的授权方式只有"被控端弹窗确认"加上连接票据本身。
- UAC 安全桌面和锁屏界面的输入（设计 3.1：需要系统服务，第 6 步以后）。`SendInput` 进不了提权的窗口，这是已知限制。
- 剪贴板的图片和文件（设计 7.7：后面做）。
- 音频通道和它的优先级（第 2 步）。

---

## Global Constraints

计划 A 的全局约束原样有效（工具链、最低系统、依赖许可、`yq-core` 不依赖界面和 Windows、clippy 零警告、单文件不超过 2000 行、`tracing` 与类型化错误、时间戳一律 `yq_core::clock::monotonic_ns()`、测试是交付物、验证不了的标"未验证"）。以下是本计划新增或改动的：

- **协议版本是 2。** `PROTOCOL_VERSION` 从 1 升到 2：`Welcome` 多一个 `granted` 字段，布局变了，必须升版本，让旧的对端得到明确的 `Version` 拒绝而不是把新 `Welcome` 当成未知消息跳过。`ControlMessage`、`InputKind`、`MouseButton`、`ClipboardMessage` 四个枚举仍然只追加；`StreamKind` 的值不变（`Video = 1`、`Input = 2`、`Clipboard = 3`）。版本 1 的 `Hello` 快照保留，用来钉住"版本 1 的对端被拒绝"。
- **授权在核心里强制，不靠调用方自觉。** 被控端只对 `granted == permission::CONTROL` 的会话启动输入应用；只读会话发来的输入流和剪贴板流都被 `stop`，不读、不注入，被控端自己也只对可控制的会话发剪贴板。授予的权限永不超过请求的权限；主控端以授予的为准，不看自己申请了什么。
- **不留按住的键。** 输入流结束、连接关闭、注入器出错退出之前，被控端必须释放全部按下的键和鼠标键（`InputInjector::release_all`）。主控端串流窗口失焦时发送 `InputKind::ReleaseAll`。
- **注入标记。** 注入器给每个 `SendInput` 事件写 `dwExtraInfo = YQ_INJECT_TAG`（`0x5951_4B31`）。主控端串流窗口的子类过程（`InjectedInputFilter`）用 `GetMessageExtraInfo()` 认出带这个标记的消息并吞掉，所以主控端和被控端跑在同一台机器上（演示、测试）时不会自己喂自己。这一条依赖一个只有桌面测试才能确认的系统行为，所以采集状态机另有一层不依赖任何系统接口的回声守卫兜底。
- **工具栏不让路，也不挡路。** 顶边触发条上的指针事件照常转给采集（远端画面最上面的像素点得到）；指针在顶边停满 400 ms 工具栏才出来；工具栏整块接住指针；文字输入框有焦点时按键不发到被控端。
- **公钥变了先问人。** 连接时被控端的公钥和记录里的不一样，主控端弹模态告警，等 60 秒；点了"信任"才记下新公钥并重连。
- **长度来自对端的帧一律有上界。** 输入帧正文不超过 `INPUT_MAX_LEN`（4096 字节），剪贴板帧正文不超过 `CLIPBOARD_MAX_LEN`（1 MiB）；超过就停掉那条流，不按声明分配。
- **权限与隐私的默认值。** 被控端的授权提示默认打开（命令行 `--auto-accept` 才跳过，只给基准和测试用）；主控端默认请求 `control`；剪贴板同步在主控端工具栏上默认开启，被控端只在主控端打开它之后才同步。
- **自动化测试不碰用户的输入和剪贴板。** 任何会调用 `SendInput` 的测试，要么用低级钩子只拦截带 `YQ_INJECT_TAG` 的事件并吞掉（不进任何窗口），要么标 `#[ignore = "需要桌面会话，且用户不能在操作"]`。会读写系统剪贴板的测试一律标 `#[ignore = "会改写系统剪贴板"]`。
- **`windows` crate 的特性**（`facts-windows.md` "需要新增的特性"）：工作区根 `Cargo.toml` 的 `windows` 依赖加 `Win32_UI_Input_KeyboardAndMouse`（`SendInput`、Raw Input）、`Win32_UI_Shell`（`SetWindowSubclass`）、`Win32_Security_Cryptography`（DPAPI）；`Win32_System_DataExchange`、`Win32_System_Memory`（剪贴板）从应用 crate 挪到工作区表（平台 crate 也要用）。低级钩子、`XBUTTON1/2`、`WHEEL_DELTA`、`RI_KEY_*`、`GetMessageExtraInfo` 都在已有的 `Win32_UI_WindowsAndMessaging` 里，不用加。
- **分支**：在分支 `phase1b-control` 上本地提交（计划 A 并入 `main` 之后从 `main` 切出），不推送。并行任务各用一个 `.worktrees/<任务名>` 工作树和分支 `phase1b-<任务名>`，由控制者合入 `phase1b-control`；并入 `main` 前先问用户。
- **性能数字的规矩不变**：只在 release 构建、安静窗口、显示器点亮、合成器按刷新率、主控窗口隐匿的运行里采；同机回环不是网络；报告进 `docs/bench/reports/`。会注入输入的测量（`yq-bench click`）只在用户离开时跑，用户一回来就作废。
- **依赖版本不动**：iroh 1.7.0、Slint 1.19.1、winit 0.30.13、windows 0.101.0。不引入新的 crate：`bytes` 成为 `yq-core` 的直接依赖（锁文件里本来就有，iroh 在用）；Slint 的 `renderer-software` 特性只加在 `yq-app-desktop` 的开发依赖上（无窗口的界面测试用，产品二进制不带）。

## Review Focus

设计文档隐含、但没有哪个任务的测试会顺带覆盖、最可能伤到使用者的八种情况。每一行在拥有那段代码的任务里都有测试钉住。

1. **按键还按着，主控端窗口就失去了焦点**（用户按了 Alt+Tab，或弹出了别的窗口）。被控端那台机器上 Shift、Ctrl 或鼠标左键会一直按着。应该发生的：远端立刻松开全部按键和鼠标键。Task 3 的 `events_reach_the_injector_in_order_and_release_on_end`（流结束）、Task 10 的 `focus_loss_sends_release_all_and_forgets_what_was_down` 钉住它。
2. **只读的主控端（或者一个不守规矩的对端）发来输入或剪贴板。** 一台只被允许观看的机器不该能移动对方的鼠标，也不该把剪贴板内容带走。应该发生的：一个事件也不注入，流被停掉，被控端也不往外发。Task 3 的 `a_view_only_session_refuses_input_and_clipboard_streams_both_ways` 钉住它。
3. **迟到的鼠标位移数据报比新的先到，或者主控端和被控端在同一台机器上。** 前者让光标往回跳，后者让注入的输入又被采回去、无限循环。应该发生的：旧位移丢弃；带注入标记的输入在窗口过程那一层就被吞掉，漏过来的回声由采集的回声守卫丢弃。Task 3 的 `stale_moves_are_dropped_newer_clicks_still_apply`、Task 8 的桌面测试 `the_window_filter_drops_tagged_input_and_passes_untagged`、Task 10 的 `a_click_echoing_back_within_the_window_is_dropped_and_a_double_click_is_not` 钉住它。
4. **对端声明的长度是伪造的**（4 GiB 的输入帧或剪贴板帧）。应该发生的：不分配、停掉那条流、会话继续传画面。Task 1 的 `input_frames_are_bounded_and_closed_on_bad_length`、Task 3 的 `oversized_clipboard_frame_is_refused_without_allocating` 钉住它。
5. **被控端没有人回答授权提示。** 主控端不该永远停在"等待对方同意"。应该发生的：30 秒后被控端按拒绝处理，主控端在 40 秒内一定得到一个结果。Task 2 的 `unanswered_prompt_becomes_a_reject`、`authorizing_extends_the_wait_and_ends_in_a_result` 钉住它。
6. **人在工具栏的文字输入框里打字，每个键同时被发到了被控端**（键盘走 winit 的钩子，不经过 Slint 的焦点）。应该发生的：输入框有焦点时按键和输入法的文字都留在本地，进入输入时远端先松开全部按键；回车发出去的那段文字例外——它在输入框还有焦点的那一刻交给工具栏，必须照样发得出去。Task 10 的 `keys_and_input_method_text_belong_to_the_text_entry_while_it_has_the_focus`、`text_from_the_toolbar_goes_out_while_the_entry_still_has_the_focus`、Task 11 的界面测试 `the_text_entry_takes_the_focus_and_its_text_goes_to_the_capture` 钉住它（第二条是核验时补的：文字框的文字原先走 `commit_text`，被同一道闸门吞掉，编译和测试都不会报）。
7. **工具栏挡在指针要去的路上，或者把点击漏给远端。** 去远端画面顶部（标签页、菜单栏）时工具栏弹出来，一次误触点到"断开"；按钮之间的空隙不接指针，工具栏收起、点击发到被控端。应该发生的：停满 400 ms 才出来，路过不触发；整块接住指针。Task 11 的 `the_toolbar_comes_up_after_a_rest_on_the_top_edge_and_leaves_with_the_pointer`、`a_passing_touch_of_the_top_edge_does_not_raise_the_toolbar`、`clicks_on_the_top_edge_reach_the_capture_too` 钉住它（文字输入框那个测试的点击要跨过按钮之间的空隙才找得到输入框，空隙漏事件时工具栏会先收起）。
8. **被控端的公钥变了，没人发现。** 重装、换数据目录，或者有人在冒充。应该发生的：弹告警、写出两个公钥，人点了信任才记下新公钥并重连；取消或 60 秒不回答都是连接失败。Task 13 的 `a_trusted_new_key_is_remembered_and_the_connect_is_tried_again`、`a_cancelled_alert_returns_the_error_and_tries_nothing`、`an_unanswered_alert_times_out_and_nothing_is_trusted` 钉住它。

## 文件结构

```
Cargo.toml                        改：工作区依赖加 bytes；windows 特性表加五项
Cargo.lock                        改：yq-core、yq-platform-windows 的依赖列表
crates/
  yq-core/
    Cargo.toml                    改：依赖加 bytes；开发依赖 tokio 加 test-util
    src/protocol/{mod,control,stream}.rs   改：版本 2、Welcome.granted、两条新控制消息、输入与剪贴板的流帧
    src/protocol/input.rs         新：输入事件、位移数据报、剪贴板消息及其帧格式
    src/transport/endpoint.rs     改：EndpointConfig.secret_key
    src/transport/keys.rs         新：私钥的存取接口与"读不出就新建"的规则
    src/transport/priority.rs     新：流的三个优先级
    src/transport/pin_alert.rs    新：公钥变化的告警（先问人再连）
    src/transport/controlled.rs   改：授权回调、接收并筛掉主控端的流、发剪贴板、关键帧优先
    src/transport/controller.rs   改：授权等待、单向流分派、open_input、剪贴板、连接信息
    src/transport/mod.rs          改：模块声明与重导出
    src/input.rs                  新：被控端的输入应用（流 + 数据报 → 注入器）
    src/clipboard.rs              新：剪贴板同步任务
    src/panel.rs                  新：工具栏与面板的状态和动作
    src/platform.rs               改：InputInjector、Clipboard 两个 trait
    src/media/recv.rs             改：快照里的分环延迟和接收码率
    src/testutil.rs               改：假注入器、假剪贴板、带权限的 connected_pair
    src/lib.rs                    改：模块声明
    tests/common/mod.rs           改：raw_hello 跳过 Authorizing；hello_and_two_replies、welcome
    tests/{protocol_snapshots,protocol_compat,controlled_session,controller_session}.rs   改
    tests/receiver_pipeline.rs    改：快照多四个字段
    tests/{input_wire,input_stream,controller_input,clipboard_sync,keys,connection_info}.rs   新
    tests/snapshots/              改：v2 的快照、新消息的快照；welcome_v1.bin 删除
  yq-platform-windows/
    Cargo.toml                    改：windows 特性加五项；依赖加 iroh，开发依赖加 tempfile
    src/lib.rs                    改：模块声明
    src/input.rs                  新：SendInput 注入器、注入标记、主控窗口的注入过滤器
    src/clipboard.rs              新：CF_UNICODETEXT 的读写与序列号
    src/dpapi.rs                  新：DPAPI 保护的私钥文件
    src/{capture_dxgi,capture_wgc}.rs   改：三处注释的指向
    tests/{input_inject,clipboard}.rs   新：桌面测试（注入、剪贴板），默认不跑
    tests/support/mod.rs          新：桌面测试共用的窗口与消息记录
  yq-app-desktop/
    Cargo.toml                    改：开发依赖加 slint 的 renderer-software；iroh 挪到依赖；windows 特性减两项
    ui/stream_window.slint        改：采集面、顶边触发条、工具栏、统计面板、提示条、关于、告警
    ui/main_window.slint          改：授权提示面板
    src/ui.rs                     改：两个窗口的新属性和回调
    src/stream_input.rs           新：串流窗口的键鼠采集、回声守卫、winit 接线
    src/stream_panel.rs           新：工具栏的接线（停顿计时、效果分发）
    src/controller.rs             改：权限、公钥告警、采集与剪贴板接线、统计面板、断开
    src/controlled.rs             改：授权提示、注入器、剪贴板、持久密钥、--auto-accept
    src/paths.rs                  改：数据目录可指向别处（测试用）
    src/lib.rs                    改：命令行参数
    tests/ui_stream_headless.rs   新：不开窗口的界面测试（软件渲染器顶替窗口系统）
    tests/ui_stream_desktop.rs    新：要真窗口的那部分（默认不跑）
    tests/first_text.rs           新：第一次画文字的计时实验（默认不跑）
    tests/node_key.rs             新：节点密钥跨次运行不变（默认不跑）
    tests/common/mod.rs           新：应用测试共用的辅助
    tests/{cli,app_smoke,paths}.rs   改
  yq-bench/
    Cargo.toml                    改：windows 特性加 Win32_System_LibraryLoader
    src/{click,click_pad}.rs      新：click 场景、点击板窗口
    src/{lib,controlled,controller,report,stream}.rs   改：新子命令、角色参数、门槛与检查
vendor/i-slint-renderer-femtovg/{font_cache,lib}.rs    改：可选的计时（YQ_TEXT_TIMING）
vendor/i-slint-renderer-femtovg/YQDESK-PATCH.md         改：补丁清单
docs/bench/phase1b-results.md     新：计划 B 的结果与结论
docs/bench/reports/               改：计划 A 的四份 json 在计划 B 的代码上重出；新：phase1b-click.json、phase1b-first-text.txt
docs/superpowers/specs/2026-12-16-yqdesk-design.md   改：计划 B 落地的内容回写
tools/run-phase1a-bench.ps1       改：加第五条命令 click
```

## 并行分组

- Task 1（协议）先做完，之后四条车道同时开工：
  - 核心车道：Task 2（被控端：授权与接收流）→ Task 3（输入应用与流优先级）→ Task 4（主控端：分派与输入发送）→ Task 5（剪贴板同步）→ Task 6（密钥持久化）→ Task 7（连接信息与快照）。
  - 平台车道：Task 8（`SendInput` 注入器与注入过滤器，在 Task 1 和 Task 3 的 `InputInjector` 之后）→ Task 9（剪贴板与 DPAPI 私钥文件，在 Task 5、Task 6 之后）。
  - 界面车道：Task 10（采集与界面接线，在 Task 4、Task 8 之后）→ Task 11（工具栏与面板，在 Task 7、Task 10 之后）→ Task 12（被控端授权提示，在 Task 2 之后）→ Task 14（被控端接线，在 Task 3、5、8、9、12 之后）→ Task 13（主控端接线，在 Task 6、7、9、11、14 之后——它用 Task 14 的 `load_node_key`）→ Task 15（相对鼠标模式，在 Task 11 之后，可单独放弃）。
  - 基准车道：Task 16（`yq-bench click`，在 Task 3、4、8 之后）。
- Task 17（第一次画文字的计时）只碰 `vendor/` 和一个新测试文件，可以在 Task 11 之后任何时候做。Task 18 最后。
- 文件归属：每个任务只改自己列出的文件。`crates/yq-core/src/lib.rs`、`crates/yq-core/src/transport/mod.rs`、`crates/yq-platform-windows/src/lib.rs`、`crates/yq-app-desktop/src/lib.rs` 的模块声明会被多个任务各加一行，按字母序插入，合并时由控制者取排序后的并集。`crates/yq-core/src/transport/controller.rs` 被 Task 4 和 Task 7 先后修改，Task 7 在 Task 4 合入之后才开始；`crates/yq-app-desktop/src/ui.rs` 被 Task 12 和 Task 13 先后修改，Task 13 在 Task 12 合入之后才开始。工作区根 `Cargo.toml` 被三条车道各改一处（Task 3 加 `bytes`，Task 8、Task 9 加 `windows` 特性），`Cargo.lock` 被 Task 3 和 Task 9 各改一项；都在不同的行上，冲突时取并集，锁文件冲突以重新解析出的那份为准。

### 测试约定

- 沿用计划 A 的：单元测试写在模块里，集成测试放 `crates/<crate>/tests/`；真实 iroh 的集成测试都用回环上的两个端点（`bind = Some("127.0.0.1:0")`、`RelayOpt::Disabled`）。
- `yq_core::testutil::connected_pair()` 建立的会话权限是只读（`permission::VIEW`）；只读会话收不到输入流和剪贴板流，凡是走这两条的测试都用 Task 3 新增的 `connected_pair_with_permission(permission::CONTROL)`。
- 界面测试分两类：不开窗口的（`yq-app-desktop/tests/ui_stream_headless.rs`，软件渲染器顶替窗口系统，门禁里每次都跑）和要真窗口的（`ui_stream_desktop.rs` 等，默认不跑）。一个测试二进制只起一个 Slint 平台；无窗口的那份里所有窗口操作走同一个 `on_ui_thread`。
- 输入与剪贴板的测试不碰真的键鼠和剪贴板：用 `FakeInjector`、`FakeClipboard`（Task 3、Task 5 提供）。
- 需要桌面会话的测试标 `#[ignore = "需要桌面会话和显卡"]`；会注入输入的测试标 `#[ignore = "需要桌面会话，且用户不能在操作"]`；会改写剪贴板的标 `#[ignore = "会改写系统剪贴板"]`。在解锁的桌面上用 `cargo test -p <crate> --test <文件> -- --ignored --nocapture` 单独跑。
- 每个启动管线、子进程或窗口的套件都包在 `timeout <秒> cargo test …` 里跑，卡死要表现为可报告的失败。

---

---

### Task 1: 协议 v2 —— 授权、输入与剪贴板的消息

把计划 B 要用的线上格式一次定死：协议版本升到 2（`Welcome` 带上授予的权限，两条新的控制消息追加在枚举末尾），输入事件、鼠标位移数据报、剪贴板消息各自有固定的布局和快照。本任务不改变任何行为：握手仍然照请求的权限原样授予（Task 2 才加授权提示）。

**Files:**
- Modify: `crates/yq-core/src/protocol/stream.rs`、`crates/yq-core/src/protocol/control.rs`、`crates/yq-core/src/protocol/mod.rs`、`crates/yq-core/src/transport/controlled.rs`（只改 `Welcome` 的构造处）、`crates/yq-core/tests/protocol_snapshots.rs`、`crates/yq-core/tests/protocol_compat.rs`、`crates/yq-core/tests/controlled_session.rs`、`crates/yq-core/tests/controller_session.rs`
- Create: `crates/yq-core/src/protocol/input.rs`、`crates/yq-core/tests/input_wire.rs`、`crates/yq-core/tests/snapshots/{hello_v2.bin,welcome_v2.bin,authorizing_v1.bin,set_clipboard_sync_v1.bin,input_key_down_v1.bin,input_mouse_button_v1.bin,input_wheel_v1.bin,input_text_v1.bin,clipboard_text_v1.bin}`
- Delete: `crates/yq-core/tests/snapshots/welcome_v1.bin`（布局变了，由 `welcome_v2.bin` 取代；`hello_v1.bin` 保留）

**Interfaces:**
- Consumes: 计划 A 的 `yq_core::protocol`（`wire::{encode, decode, WireError}`、`StreamKind`、`ControlMessage`、`RejectReason`、`permission`）。
- Produces（都在 `yq_core::protocol` 下，由 `mod.rs` 重导出）:
  - `pub const PROTOCOL_VERSION: u16 = 2;`（原为 1）
  - `ControlMessage::Welcome { version: u16, display: DisplayInfo, codec: u8, width: u16, height: u16, granted: u8 }`（`granted` 追加在末尾）
  - `ControlMessage::Authorizing`、`ControlMessage::SetClipboardSync { enabled: bool }`（追加在枚举末尾，排在 `SenderStats` 之后）
  - `pub const INPUT_MAX_LEN: usize = 4096;`、`pub const CLIPBOARD_MAX_LEN: usize = 1024 * 1024;`、`pub const MOUSE_AXIS_MAX: u16 = u16::MAX;`、`pub const WHEEL_NOTCH: i16 = 120;`、`pub const MOVE_MARKER: u8 = 1;`、`pub const MOVE_DATAGRAM_LEN: usize = 17;`
  - `pub struct InputEvent { pub seq: u32, pub t_ns: u64, pub kind: InputKind }`（派生 `Clone, Debug, PartialEq, Eq, Serialize, Deserialize`）
  - `pub enum InputKind { KeyDown { scan: u16, extended: bool }, KeyUp { scan: u16, extended: bool }, MouseMove { x: u16, y: u16 }, MouseButton { button: MouseButton, down: bool, x: u16, y: u16 }, Wheel { dx: i16, dy: i16, x: u16, y: u16 }, Text(String), ReleaseAll }`（只追加，派生同上；相对鼠标模式的变体由 Task 15 追加）
  - `pub enum MouseButton { Left = 0, Right = 1, Middle = 2, X1 = 3, X2 = 4 }`（只追加，派生 `Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize`）
  - `pub struct MoveDatagram { pub seq: u32, pub t_ns: u64, pub x: u16, pub y: u16 }`（派生 `Clone, Copy, Debug, PartialEq, Eq`）
  - `pub enum ClipboardMessage { Text(String) }`（只追加）
  - `pub enum FrameError { #[error("unknown message")] Unknown, #[error("frame too large")] TooLarge, #[error("the stream is closed")] Closed, #[error("read failed: {0}")] Read(#[source] iroh::endpoint::ReadError) }`（`Debug, thiserror::Error`）
  - `pub fn encode_input(event: &InputEvent) -> Result<Vec<u8>, WireError>`、`pub fn decode_input(frame: &[u8]) -> Result<InputEvent, FrameError>`、`pub async fn read_input(recv: &mut RecvStream) -> Result<InputEvent, FrameError>`、`pub async fn write_input(send: &mut SendStream, event: &InputEvent) -> Result<(), iroh::endpoint::WriteError>`
  - `pub fn encode_clipboard(msg: &ClipboardMessage) -> Result<Vec<u8>, WireError>`、`pub fn decode_clipboard(frame: &[u8]) -> Result<ClipboardMessage, FrameError>`、`pub async fn read_clipboard(recv: &mut RecvStream) -> Result<ClipboardMessage, FrameError>`、`pub async fn write_clipboard(send: &mut SendStream, msg: &ClipboardMessage) -> Result<(), iroh::endpoint::WriteError>`
  - `pub fn encode_move_datagram(seq: u32, t_ns: u64, x: u16, y: u16) -> [u8; MOVE_DATAGRAM_LEN]`、`pub fn decode_move_datagram(bytes: &[u8]) -> Option<MoveDatagram>`
  - `control.rs` 里 `read_exact_or_closed` 改为 `pub(crate)`（`input.rs` 复用它，不另抄一份）
- 布局约定（写进 `input.rs` 的模块文档）：输入和剪贴板的帧都是 `[u32 小端长度][bincode 正文]`，与控制消息相同；数据报是 17 个定长字节：`[MOVE_MARKER][seq u32 小端][t_ns u64 小端][x u16 小端][y u16 小端]`，不经过 bincode，标记字节不是 `MOVE_MARKER` 的数据报一律丢弃。

- [ ] **Step 1: 建分支**

Run: `git checkout -b phase1b-control`（在 `main` 上，计划 A 已并入；工作区干净）

- [ ] **Step 2: 写失败的测试**

`crates/yq-core/tests/input_wire.rs`（新文件）:

```rust
mod common;
use common::*;
use std::path::PathBuf;

use yq_core::protocol::ALPN;
use yq_core::protocol::input::*;
use yq_core::transport::*;

fn snapshot_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("snapshots")
        .join(name)
}

fn check_snapshot(name: &str, bytes: &[u8]) {
    let path = snapshot_path(name);
    if std::env::var("YQ_BLESS").is_ok() {
        std::fs::write(&path, bytes).unwrap();
    }
    assert_eq!(bytes, std::fs::read(&path).unwrap(), "{name} drifted from its frozen snapshot");
}

fn event(seq: u32, t_ns: u64, kind: InputKind) -> InputEvent {
    InputEvent { seq, t_ns, kind }
}

#[test]
fn input_events_round_trip_and_match_their_snapshots() {
    let cases: [(&str, InputEvent); 4] = [
        ("input_key_down_v1.bin", event(1, 2, InputKind::KeyDown { scan: 0x1E, extended: false })),
        ("input_mouse_button_v1.bin", event(7, 9, InputKind::MouseButton {
            button: MouseButton::Left, down: true, x: 32768, y: 65535 })),
        ("input_wheel_v1.bin", event(7, 9, InputKind::Wheel { dx: -120, dy: 240, x: 0, y: 1 })),
        ("input_text_v1.bin", event(7, 9, InputKind::Text("你好".into()))),
    ];
    for (name, expected) in &cases {
        let frame = encode_input(expected).unwrap();
        check_snapshot(name, &frame);
        assert_eq!(decode_input(&frame).unwrap(), *expected);
    }
}

#[test]
fn input_frames_are_bounded_and_closed_on_bad_length() {
    assert!(matches!(decode_input(&(INPUT_MAX_LEN as u32 + 1).to_le_bytes()), Err(FrameError::TooLarge)));

    let frame = encode_input(&event(1, 1, InputKind::ReleaseAll)).unwrap();
    // 正文被截掉：这条流到此为止。
    assert!(matches!(decode_input(&frame[..frame.len() - 1]), Err(FrameError::Closed)));
    // 声明的长度和正文一致，但正文后面多一个字节：不是一个已知的事件。
    let mut trailing = frame.clone();
    let len = u32::from_le_bytes(trailing[..4].try_into().unwrap()) + 1;
    trailing[..4].copy_from_slice(&len.to_le_bytes());
    trailing.push(0);
    assert!(matches!(decode_input(&trailing), Err(FrameError::Unknown)));
    // 变体号超出已知的：未知事件，不断连接。
    let mut unknown = encode_input(&event(1, 1, InputKind::ReleaseAll)).unwrap();
    *unknown.last_mut().unwrap() = 99;
    assert!(matches!(decode_input(&unknown), Err(FrameError::Unknown)));
}

#[test]
fn move_datagram_layout_is_frozen() {
    let bytes = encode_move_datagram(0x0102_0304, 0x0102_0304_0506_0708, 0x1122, 0x3344);
    assert_eq!(MOVE_DATAGRAM_LEN, 17);
    assert_eq!(bytes, [1, 4, 3, 2, 1, 8, 7, 6, 5, 4, 3, 2, 1, 0x22, 0x11, 0x44, 0x33]);
    assert_eq!(decode_move_datagram(&bytes), Some(MoveDatagram {
        seq: 0x0102_0304, t_ns: 0x0102_0304_0506_0708, x: 0x1122, y: 0x3344 }));
    assert_eq!(decode_move_datagram(&bytes[..16]), None);
    assert_eq!(decode_move_datagram(&[2; 17]), None); // 未知标记：丢弃
}

#[test]
fn clipboard_messages_round_trip_and_match_their_snapshot() {
    let msg = ClipboardMessage::Text("来自被控端".into());
    let frame = encode_clipboard(&msg).unwrap();
    check_snapshot("clipboard_text_v1.bin", &frame);
    assert_eq!(decode_clipboard(&frame).unwrap(), msg);
    assert!(matches!(decode_clipboard(&(CLIPBOARD_MAX_LEN as u32 + 1).to_le_bytes()), Err(FrameError::TooLarge)));
    let mut unknown = encode_clipboard(&ClipboardMessage::Text("a".into())).unwrap();
    unknown[4] = 7; // 变体号超出已知的
    assert!(matches!(decode_clipboard(&unknown), Err(FrameError::Unknown)));
}

#[tokio::test]
async fn input_frames_travel_on_a_loopback_stream() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let server = tokio::spawn(async move {
        let conn = controlled.endpoint.accept().await.unwrap().accept().unwrap().await.unwrap();
        let mut recv = conn.accept_uni().await.unwrap();
        let mut kind = [0u8; 1];
        recv.read_exact(&mut kind).await.unwrap();
        assert_eq!(kind[0], StreamKind::Input as u8);
        let got = [read_input(&mut recv).await.unwrap(), read_input(&mut recv).await.unwrap()];
        (got, conn, controlled)
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let mut send = conn.open_uni().await.unwrap();
    send.write_all(&[StreamKind::Input as u8]).await.unwrap();
    let events = [
        event(1, 10, InputKind::KeyDown { scan: 0x1E, extended: false }),
        event(2, 11, InputKind::KeyUp { scan: 0x1E, extended: false }),
    ];
    for e in &events {
        write_input(&mut send, e).await.unwrap();
    }
    let (got, _conn, _controlled) = server.await.unwrap();
    assert_eq!(got, events);
}
```

`crates/yq-core/tests/protocol_snapshots.rs`（改）: `control_messages_match_their_snapshots` 的用例表换成下面六项，其余不动:

```rust
    let caps = Capabilities { codecs: vec![0], max_width: 3840, max_height: 2160 };
    let display = DisplayInfo { display_id: 0, width: 1920, height: 1080 };
    let cases: [(&str, ControlMessage); 6] = [
        // 版本 1 的 Hello 留着：它钉住"版本 1 的对端被拒绝"的测试用的就是这些字节。
        ("hello_v1.bin", ControlMessage::Hello { version: 1, token: [7; 32], capabilities: caps.clone(), permission: permission::VIEW }),
        ("hello_v2.bin", ControlMessage::Hello { version: 2, token: [7; 32], capabilities: caps, permission: permission::CONTROL }),
        ("welcome_v2.bin", ControlMessage::Welcome { version: 2, display, codec: 0, width: 1920, height: 1080, granted: permission::VIEW }),
        ("receiver_report_v1.bin", ControlMessage::ReceiverReport(ReceiverReport { received: 10, decoded: 9, dropped_stale: 1, late: 0, last_decoded_seq: 9 })),
        ("authorizing_v1.bin", ControlMessage::Authorizing),
        ("set_clipboard_sync_v1.bin", ControlMessage::SetClipboardSync { enabled: true }),
    ];
```

同文件加一个:

```rust
#[test]
fn protocol_version_is_2() {
    assert_eq!(PROTOCOL_VERSION, 2);
}
```

`crates/yq-core/tests/protocol_compat.rs` 的 `enum_values_are_stable` 末尾加:

```rust
    // 计划 B：流类型的值不变，鼠标键的值从此冻结。
    assert_eq!(StreamKind::Video as u8, 1);
    assert_eq!(StreamKind::Input as u8, 2);
    assert_eq!(StreamKind::Clipboard as u8, 3);
    assert_eq!(MouseButton::X2 as u8, 4);
```

`crates/yq-core/tests/controlled_session.rs` 加一个:

```rust
#[tokio::test]
async fn version_1_hello_is_rejected_with_version() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move {
        accept_controller(&controlled, TOKEN, offer(), false)
            .await
            .unwrap()
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    write_control(
        &mut send,
        &ControlMessage::Hello {
            version: 1,
            token: TOKEN,
            capabilities: test_caps(),
            permission: permission::VIEW,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        read_control(&mut recv).await.unwrap(),
        ControlMessage::Reject { reason: RejectReason::Version }
    );
    assert!(matches!(
        session.await.unwrap(),
        AcceptOutcome::Rejected(RejectReason::Version)
    ));
}
```

- [ ] **Step 3: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 600 cargo test -p yq-core --test input_wire --test protocol_snapshots --test protocol_compat -j 6`
Expected: 编译失败，报 `yq_core::protocol::input` 不存在、`ControlMessage` 没有变体 `Authorizing`、`Welcome` 没有字段 `granted`。

- [ ] **Step 4: 实现**

- `stream.rs`: `PROTOCOL_VERSION` 改为 2。
- `control.rs`: `Welcome` 末尾加 `granted: u8`；枚举末尾加 `Authorizing`、`SetClipboardSync { enabled: bool }`；手写的 `Debug` 补上 `granted` 字段和两个新变体（编译器会逼着改）；`read_exact_or_closed` 改 `pub(crate)`。
- `input.rs`: 按 Interfaces 实现。`decode_input`、`decode_clipboard` 共用一个私有函数拆帧：不足 4 字节或正文长度与声明不符 → `Closed`；声明超过上限 → `TooLarge`；正文解不出 → `Unknown`。`read_input`、`read_clipboard` 共用 `pub(crate) async fn read_bounded_frame(recv: &mut RecvStream, max_len: usize) -> Result<Vec<u8>, FrameError>`：先读 4 字节长度（`read_exact_or_closed`），超过上限直接回 `TooLarge`，再按长度读正文。`write_input`、`write_clipboard` 里编码不可能失败（小结构加短字符串），与 `write_control` 同样处理。
- `controlled.rs`: 构造 `Welcome` 处加 `granted: permission`（照请求的权限原样授予；Task 2 改成用户的决定）。
- `mod.rs`: `pub mod input;`，并把 Interfaces 列出的名字重导出到 `yq_core::protocol`。
- 其他编译器指出要改的 `Welcome { .. }` 构造处（测试里断言 `Welcome` 字段的地方）。

- [ ] **Step 5: 生成快照并让测试通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && git rm -q crates/yq-core/tests/snapshots/welcome_v1.bin && YQ_BLESS=1 timeout 600 cargo test -p yq-core --test input_wire --test protocol_snapshots -j 6 && timeout 900 cargo test -p yq-core -j 6`
Expected: 快照生成后全部通过；`controlled_session.rs`、`controller_session.rs` 里原有的握手测试在新版本号下照常通过（`valid_hello_gets_welcome` 断言的 `Welcome` 现在带 `granted`）。

Run: `timeout 300 cargo test -p yq-core --doc -j 6 && cargo fmt --all && cargo clippy -p yq-core --all-targets -j 6 -- -D warnings`
Expected: 无警告。

- [ ] **Step 6: Commit**

```bash
git add crates/yq-core
git commit -m "feat(protocol): version 2 with authorization, input and clipboard messages"
```

---

---

### Task 2: 授权握手（两端）

被控端在令牌核对之后问本机用户；主控端在这段时间里等。线上多了一条控制消息 `Authorizing`（被控端先发它，再去问用户），`Welcome` 带上实际授予的权限。没人回答时被控端 30 秒后按拒绝处理；主控端无论如何在 40 秒内得到一个结果。`accept_controller` 保持原样（照请求的权限立即授予），基准和现有测试不受影响。

**Files:**
- Modify: `crates/yq-core/src/transport/controlled.rs`、`crates/yq-core/src/transport/controller.rs`、`crates/yq-core/src/transport/mod.rs`、`crates/yq-core/tests/common/mod.rs`、`crates/yq-core/tests/controlled_session.rs`、`crates/yq-core/tests/controller_session.rs`

**Interfaces:**
- Consumes: Task 1 的 `ControlMessage::{Authorizing, Welcome { granted, .. }}`、`RejectReason::Unauthorized`；计划 A 的 `accept_controller_within`、`read_reply`。
- Produces（`yq_core::transport::controlled`）:
  - `pub struct ConnectRequest { pub remote: EndpointId, pub requested: u8 }`
  - `pub enum Decision { Allow(u8), Reject(RejectReason) }`（派生 `Clone, Copy, Debug, PartialEq, Eq`）；授予的权限超过请求的时按请求的算
  - `pub const AUTHORIZE_TIMEOUT: Duration = Duration::from_secs(30);`
  - `pub async fn accept_controller_with<F, Fut>(node: &NodeEndpoint, token: [u8; 32], offer: VideoOffer, busy: bool, authorizer: F) -> Result<AcceptOutcome, AcceptError> where F: FnOnce(ConnectRequest) -> Fut + Send, Fut: Future<Output = Decision> + Send`：握手通过后先发 `Authorizing`，再调 `authorizer`；超过 `AUTHORIZE_TIMEOUT` 没回答按 `Decision::Reject(RejectReason::Unauthorized)` 处理
  - `pub async fn accept_controller_with_within(node, token, offer, busy, handshake_timeout: Duration, authorize_timeout: Duration, authorizer: F) -> Result<AcceptOutcome, AcceptError>`（同上，两个上界都由调用方给；测试用）
  - `ControlledSession::granted(&self) -> u8`：实际授予的权限；原有的 `permission()` 仍是"请求的权限"
- Produces（`yq_core::transport::controller`）:
  - `pub const AUTHORIZE_WAIT: Duration = Duration::from_secs(40);`
  - `ConnectError::AuthorizeTimeout`（`#[error("the remote did not finish asking its user within {AUTHORIZE_WAIT:?}")]`）
  - `pub async fn connect_controller_within(node, ticket: &Ticket, caps: Capabilities, permission: u8, pins: Option<(&PinStore, &str)>, connect_timeout: Duration, authorize_wait: Duration, on_authorizing: impl FnOnce() + Send) -> Result<ControllerSession, ConnectError>`：`connect_timeout` 管拨号、开流和**第一条**回复；第一条回复是 `Authorizing` 时，调一次 `on_authorizing`，再用 `authorize_wait` 等第二条
  - `pub async fn connect_controller_report(node, ticket, caps, permission, pins, on_authorizing: impl FnOnce() + Send) -> Result<ControllerSession, ConnectError>`：常数版；原有的 `connect_controller` 等于它传 `|| {}`
  - `ControllerSession::permission(&self) -> u8`：被控端授予的权限
- 行为约定（写进两端的模块文档）：`accept_controller` 也先发 `Authorizing`，只是立刻授予请求的权限，所以对主控端来说两条路径看到的线上顺序一致：`Authorizing` 之后才是 `Welcome`、`Reject` 或 `Busy`。`Busy` 和握手阶段的 `Reject`（令牌、版本、编码）不在 `Authorizing` 之后，它们在问用户之前就回了。

- [ ] **Step 1: 写失败的测试**

`crates/yq-core/tests/common/mod.rs` 加（`use yq_core::protocol::{..}` 里补上 `DisplayInfo`）。两个辅助放在公共模块里：Task 3 的新测试文件 `tests/input_stream.rs` 也要用它们:

```rust
/// 以裸客户端身份发一个请求 `permission` 的 Hello，读回 Authorizing 和它后面的那一条。
pub async fn hello_and_two_replies(
    conn: &iroh::endpoint::Connection,
    token: [u8; 32],
    permission: u8,
) -> (iroh::endpoint::SendStream, iroh::endpoint::RecvStream, ControlMessage, ControlMessage) {
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    write_control(
        &mut send,
        &ControlMessage::Hello {
            version: PROTOCOL_VERSION,
            token,
            capabilities: test_caps(),
            permission,
        },
    )
    .await
    .unwrap();
    let first = read_control(&mut recv).await.unwrap();
    let second = read_control(&mut recv).await.unwrap();
    (send, recv, first, second)
}

/// 一条 1080p、H.264、授予 `granted` 的 Welcome。
pub fn welcome(granted: u8) -> ControlMessage {
    ControlMessage::Welcome {
        version: PROTOCOL_VERSION,
        display: DisplayInfo { display_id: 0, width: 1920, height: 1080 },
        codec: 0,
        width: 1920,
        height: 1080,
        granted,
    }
}
```

`crates/yq-core/tests/controlled_session.rs` 加（文件头的 `use` 补上 `accept_controller_with_within`、`ConnectRequest`、`Decision`、`AUTHORIZE_TIMEOUT`）:

```rust
#[tokio::test]
async fn the_grant_never_exceeds_the_request() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let controller_id = controller.addr.id.clone();
    let session = tokio::spawn(async move {
        accept_controller_with(&controlled, TOKEN, offer(), false, |request| async move {
            assert_eq!(request.remote, controller_id);
            assert_eq!(request.requested, permission::VIEW);
            // 用户点的按钮是"允许控制"，但对方只请求了"看"
            Decision::Allow(permission::CONTROL)
        })
        .await
        .unwrap()
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (_send, _recv, first, second) = hello_and_two_replies(&conn, TOKEN, permission::VIEW).await;
    assert_eq!(first, ControlMessage::Authorizing);
    assert_eq!(second, welcome(permission::VIEW));
    let AcceptOutcome::Session(session) = session.await.unwrap() else {
        panic!("expected a session")
    };
    assert_eq!(session.permission(), permission::VIEW);
    assert_eq!(session.granted(), permission::VIEW);
}

#[tokio::test]
async fn an_unknown_grant_byte_is_view_only() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move {
        accept_controller_with(&controlled, TOKEN, offer(), false, |_| async {
            Decision::Allow(0x80)
        })
        .await
        .unwrap()
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (_send, _recv, _first, second) = hello_and_two_replies(&conn, TOKEN, permission::CONTROL).await;
    assert_eq!(second, welcome(permission::VIEW));
}

#[tokio::test]
async fn the_user_may_downgrade_to_view_only() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move {
        accept_controller_with(&controlled, TOKEN, offer(), false, |_| async {
            Decision::Allow(permission::VIEW)
        })
        .await
        .unwrap()
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (_send, _recv, first, second) = hello_and_two_replies(&conn, TOKEN, permission::CONTROL).await;
    assert_eq!(first, ControlMessage::Authorizing);
    assert_eq!(second, welcome(permission::VIEW));
    let AcceptOutcome::Session(session) = session.await.unwrap() else {
        panic!("expected a session")
    };
    assert_eq!(session.granted(), permission::VIEW);
    assert_eq!(session.permission(), permission::CONTROL);
}

#[tokio::test]
async fn a_refused_prompt_is_replied_with_the_reason() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move {
        accept_controller_with(&controlled, TOKEN, offer(), false, |_| async {
            Decision::Reject(RejectReason::Unauthorized)
        })
        .await
        .unwrap()
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (_send, _recv, first, second) = hello_and_two_replies(&conn, TOKEN, permission::CONTROL).await;
    assert_eq!(first, ControlMessage::Authorizing);
    assert_eq!(second, ControlMessage::Reject { reason: RejectReason::Unauthorized });
    assert!(matches!(session.await.unwrap(), AcceptOutcome::Rejected(RejectReason::Unauthorized)));
}

#[tokio::test]
async fn unanswered_prompt_becomes_a_reject() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move {
        accept_controller_with_within(
            &controlled,
            TOKEN,
            offer(),
            false,
            Duration::from_secs(5),
            Duration::from_millis(300),
            |_| std::future::pending::<Decision>(),
        )
        .await
        .unwrap()
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (_send, _recv, first, second) = hello_and_two_replies(&conn, TOKEN, permission::CONTROL).await;
    assert_eq!(first, ControlMessage::Authorizing);
    assert_eq!(second, ControlMessage::Reject { reason: RejectReason::Unauthorized });
    assert!(matches!(session.await.unwrap(), AcceptOutcome::Rejected(RejectReason::Unauthorized)));
}

#[tokio::test]
async fn auto_accept_announces_authorizing_then_grants_what_was_asked() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move {
        accept_controller(&controlled, TOKEN, offer(), false).await.unwrap()
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (_send, _recv, first, second) = hello_and_two_replies(&conn, TOKEN, permission::VIEW).await;
    assert_eq!(first, ControlMessage::Authorizing);
    assert_eq!(second, welcome(permission::VIEW));
    assert!(matches!(session.await.unwrap(), AcceptOutcome::Session(_)));
}
```

`crates/yq-core/tests/controller_session.rs` 加（文件头的 `use` 补上 `connect_controller_within`、`Decision`）:

```rust
#[tokio::test]
async fn authorizing_extends_the_wait_and_ends_in_a_result() {
    let (controlled, controller) = build_pair().await;
    let ticket = new_ticket(controlled.addr.clone(), TOKEN, TICKET_TTL).unwrap();
    let accepted = tokio::spawn(async move {
        accept_controller_with(&controlled, TOKEN, offer(), false, |request| async move {
            tokio::time::sleep(Duration::from_millis(600)).await;
            Decision::Allow(permission::VIEW)
        })
        .await
        .unwrap()
    });
    let told = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&told);
    // 连接上界 300 ms：提示花了 600 ms，没有延长等待的话这里早就超时了。
    let session = connect_controller_within(
        &controller,
        &ticket,
        test_caps(),
        permission::CONTROL,
        None,
        Duration::from_millis(300),
        Duration::from_secs(5),
        move || flag.store(true, Ordering::SeqCst),
    )
    .await
    .unwrap();
    assert!(told.load(Ordering::SeqCst), "the controller was not told the remote is asking");
    assert_eq!(session.permission(), permission::VIEW);
    let AcceptOutcome::Session(_remote) = accepted.await.unwrap() else {
        panic!("expected a session")
    };
}

#[tokio::test]
async fn a_refused_prompt_is_a_rejected_connect() {
    let (controlled, controller) = build_pair().await;
    let ticket = new_ticket(controlled.addr.clone(), TOKEN, TICKET_TTL).unwrap();
    let accepted = tokio::spawn(async move {
        accept_controller_with(&controlled, TOKEN, offer(), false, |_| async {
            Decision::Reject(RejectReason::Unauthorized)
        })
        .await
        .unwrap()
    });
    let err = connect_controller(&controller, &ticket, test_caps(), permission::CONTROL, None)
        .await
        .unwrap_err();
    assert!(matches!(err, ConnectError::Rejected(RejectReason::Unauthorized)));
    assert!(matches!(accepted.await.unwrap(), AcceptOutcome::Rejected(RejectReason::Unauthorized)));
}

#[tokio::test]
async fn a_prompt_that_never_ends_times_out() {
    let (controlled, controller) = build_pair().await;
    let ticket = new_ticket(controlled.addr.clone(), TOKEN, TICKET_TTL).unwrap();
    let accepted = tokio::spawn(async move {
        accept_controller_with_within(
            &controlled,
            TOKEN,
            offer(),
            false,
            Duration::from_secs(5),
            Duration::from_secs(10), // 被控端自己还没放弃
            |_| std::future::pending::<Decision>(),
        )
        .await
    });
    let started = Instant::now();
    let err = connect_controller_within(
        &controller,
        &ticket,
        test_caps(),
        permission::CONTROL,
        None,
        Duration::from_millis(300),
        Duration::from_millis(400),
        || {},
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ConnectError::AuthorizeTimeout));
    assert!(started.elapsed() >= Duration::from_millis(400));
    drop(accepted);
}
```

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core --test controlled_session --test controller_session -j 6`
Expected: 编译失败，报 `accept_controller_with`、`Decision`、`ConnectRequest`、`connect_controller_within`、`granted` 不存在。

- [ ] **Step 3: 被控端实现**

- `controlled.rs`: 加 `ConnectRequest`、`Decision`、`AUTHORIZE_TIMEOUT`。把 `accept_controller_within` 的函数体挪成私有的 `accept_inner`，多收一个 `authorize_timeout: Duration` 和一个 `Option<Box<dyn FnOnce(ConnectRequest) -> Pin<Box<dyn Future<Output = Decision> + Send>> + Send>>`；`accept_controller_within` 传 `None`，`accept_controller_with`、`accept_controller_with_within` 传 `Some`。握手（到 `hello_verdict` 为止）仍受 `handshake_timeout` 管。之后一律 `write_control(&mut send, &Authorizing)`；有授权回调时 `tokio::time::timeout(authorize_timeout, authorizer(request))`，超时按 `Decision::Reject(RejectReason::Unauthorized)`。`Decision::Reject(reason)` 走 `reply_and_close` 并返回 `AcceptOutcome::Rejected(reason)`。`Decision::Allow(p)` 的授予规则只有一个：请求的是 `permission::CONTROL` **并且** `p == permission::CONTROL` 时授予 `permission::CONTROL`，其余一律 `permission::VIEW`（请求只读的会话不可能变成可控制；不认识的权限字节当只读）。`Welcome` 里写 `granted`。`ControlledSession` 多存一个 `granted: u8`，加 `granted()`。`busy` 与握手阶段的拒绝在发 `Authorizing` **之前**就回了（它们在 `hello_verdict` 里）。
- `mod.rs`: 重导出 `ConnectRequest`、`Decision`、`AUTHORIZE_TIMEOUT`、`AUTHORIZE_WAIT`。

- [ ] **Step 4: 主控端实现**

- `controller.rs`: 加 `AUTHORIZE_WAIT`、`ConnectError::AuthorizeTimeout`、`connect_controller_report`、`connect_controller_within`。`connect_controller` 的函数体改成调 `connect_controller_within(..., CONNECT_TIMEOUT, AUTHORIZE_WAIT, || {})`。在 `dial_and_handshake` 里：拨号、开双向流、发 `Hello`、读第一条回复都在 `connect_timeout` 之内（用 `tokio::time::timeout_at(deadline, ..)`，`deadline` 在拨号之前取，保持"拨号加握手一共 10 秒"的原义）；第一条回复是 `ControlMessage::Authorizing` 时调 `on_authorizing()`，再 `tokio::time::timeout(authorize_wait, read_reply(&mut recv))`，超时关连接并回 `AuthorizeTimeout`。`read_reply` 不改：`Authorizing` 是已知消息，不会被当成未知跳过。`Welcome` 的 `granted` 存进 `ControllerSession`，加 `permission()`。

- [ ] **Step 5: 更新公共测试辅助，跑测试**

- `tests/common/mod.rs` 的 `raw_hello`: 读回复的循环跳过 `Authorizing`（"读回第一条不是 `Authorizing` 的控制消息"）。
- `controller_session.rs` 里断言 `session.welcome()` 整体相等的测试（如有）按新字段更新。

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core -j 6 && cargo fmt --all && cargo clippy -p yq-core --all-targets -j 6 -- -D warnings`
Expected: 新增的九个测试通过；`yq-core` 的其他套件照常（`connected_pair` 走的 `accept_controller` 仍然立即授予）；下游 crate 用 `cargo check -p yq-bench -p yq-app-desktop -j 6` 确认没被签名变化打断。

- [ ] **Step 6: Commit**

```bash
git add crates/yq-core
git commit -m "feat(core): the controlled side asks its user; the controller waits for the answer"
```

---

---

### Task 3: 被控端的输入通道与流优先级

被控端这一侧：收下主控端打开的流（输入流、剪贴板流，别的一律停掉），把输入事件按顺序交给注入器，从数据报里收鼠标的绝对位移并丢掉过期的；只读会话的输入流和剪贴板流在核心里就被停掉，输入永远到不了注入器。流结束时释放全部按键。同时定下流优先级：输入流、控制流和关键帧排在视频前面，视频排在剪贴板前面。本任务只用假注入器；`SendInput` 的实现是 Task 8。

**Files:**
- Modify: `crates/yq-core/src/platform.rs`、`crates/yq-core/src/lib.rs`、`crates/yq-core/src/transport/{mod,controlled,controller}.rs`、`crates/yq-core/src/testutil.rs`、`crates/yq-core/Cargo.toml`、`Cargo.toml`（工作区依赖加 `bytes`）、`Cargo.lock`（`yq-core` 的依赖列表多一项，版本不变）
- Create: `crates/yq-core/src/input.rs`、`crates/yq-core/src/transport/priority.rs`、`crates/yq-core/tests/input_stream.rs`

**Interfaces:**
- Consumes: Task 1 的 `InputEvent`、`InputKind`、`read_input`、`write_input`、`read_clipboard`、`write_clipboard`、`FrameError`、`encode_move_datagram`、`decode_move_datagram`、`StreamKind`、`ClipboardMessage`；Task 2 的 `ControlledSession::granted`。
- Produces:
  - `yq_core::platform::InputInjector`：`pub trait InputInjector: Send { fn inject(&mut self, event: &InputKind) -> Result<(), PlatformError>; fn release_all(&mut self) -> Result<(), PlatformError>; }`，以及 `Arc<T>`、`Box<T>` 上的转发实现
  - `yq_core::transport::priority`：`pub const HIGH: i32 = 1;`（输入流、控制流、关键帧）、`pub const VIDEO: i32 = 0;`（iroh 的默认值，其余的帧）、`pub const LOW: i32 = -1;`（剪贴板流）；`pub fn for_frame(keyframe: bool) -> i32`（关键帧 `HIGH`，其余 `VIDEO`）；`pub fn apply(send: &SendStream, level: i32)`（调 `SendStream::set_priority(&self, i32) -> Result<(), ClosedStream>`，流已关只记 `debug`）。只用三个等级：iroh 的文档提醒等级多了会影响性能。数值大的先发，只影响本端的发送顺序（`facts-iroh.md` Q2）
  - `ControlledSession`：
    - `pub async fn next_incoming(&self) -> Result<Option<Incoming>, SessionError>`：等主控端打开的下一条流。授予的权限不是 `permission::CONTROL` 时，输入流和剪贴板流在这里就被 `stop`、计数并跳过，调用方永远拿不到它们；未知的流类型同样停掉跳过；连接结束返回 `Ok(None)`
    - `pub enum Incoming { Input(RecvStream), Clipboard(RecvStream) }`
    - `pub fn refused_streams(&self) -> u64`：被 `next_incoming` 停掉、没有交出去的流条数（只读会话里的输入流和剪贴板流，加上未知类型；主控端不守规矩的次数，写日志和统计用）
    - `pub async fn send_clipboard(&self, msg: &ClipboardMessage) -> Result<(), SessionError>`：只读会话直接回 `SessionError::Open("a view-only session does not sync the clipboard".into())`，不开流；可控制的会话开一条优先级为 `LOW` 的单向流，写 kind 字节和一帧，`finish`
  - `ControllerSession`（测试和诊断用的裸接口，镜像被控端已有的 `open_raw_uni`；产品走的路径是 Task 4 的 `open_input`）：
    - `pub async fn open_raw_uni(&self, kind: u8) -> Result<SendStream, SessionError>`
    - `pub fn send_raw_datagram(&self, data: Bytes) -> Result<(), SessionError>`
  - `yq_core::input`：
    - `pub struct InputStats { pub injected: u64, pub skipped_stale: u64, pub failed: u64 }`（派生 `Clone, Copy, Debug, Default, PartialEq, Eq`）
    - `pub enum InputError { #[error("the input stream is closed")] Closed, #[error("read failed: {0}")] Read(String) }`（`Debug, thiserror::Error`）
    - `pub async fn run_input(session: Arc<ControlledSession>, recv: RecvStream, injector: Box<dyn InputInjector>) -> Result<InputStats, InputError>`：一直跑到输入流结束；返回之前一定调用过 `injector.release_all()`。注入失败只计数，不中断通道（提权窗口在前台时 `SendInput` 就会被系统挡住，那是常态）
  - `yq_core::testutil::FakeInjector`：`pub fn new() -> Self`、`pub fn events(&self) -> Vec<InputKind>`、`pub fn fail_everything(&self)`。实现 `InputInjector`：成功的 `inject` 把事件记下来，失败模式下什么都不记、返回错误；`release_all` 总是往记录里压一个 `InputKind::ReleaseAll`（失败模式下压完再返回错误）
  - `yq_core::testutil::connected_pair_with_permission(permission: u8) -> (Arc<ControlledSession>, Arc<ControllerSession>)`；原来的 `connected_pair()` 等于 `connected_pair_with_permission(permission::VIEW)`
  - `pub type InputRun = tokio::task::JoinHandle<Result<InputStats, InputError>>`
  - `pub fn start_fake_input(session: &Arc<ControlledSession>) -> (Arc<FakeInjector>, InputRun)`：取来会话的输入流并用假注入器跑 `run_input`（取不到输入流就 panic）
  - `pub async fn wait_events(injector: &FakeInjector, count: usize)`：等注入器的记录达到 `count` 条，最多 2 秒，到时不够就带条数失败
- 优先级的落点：控制流的发送半边（两端 `write_task` 开头）用 `HIGH`；被控端的 `open_video` 按帧头选：`priority::apply(&send, priority::for_frame(header.is_keyframe()))`，关键帧排在它前后的小 P 帧前面发，画面恢复时先到的是能独立解码的那一帧；输入流（Task 4 的 `open_input`）用 `HIGH`；两端的 `send_clipboard` 用 `LOW`。

- [ ] **Step 1: 写失败的测试**

`crates/yq-core/tests/input_stream.rs`:

```rust
mod common;
use common::*;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;

use yq_core::input::InputStats;
use yq_core::platform::InputInjector;
use yq_core::protocol::{
    CLIPBOARD_MAX_LEN, ClipboardMessage, InputEvent, InputKind, MouseButton, StreamKind,
    encode_move_datagram, permission, read_clipboard, write_clipboard, write_input,
};
use yq_core::testutil::{
    FakeInjector, connected_pair, connected_pair_with_permission, start_fake_input, wait_events,
};
use yq_core::transport::Incoming;
use yq_core::transport::controlled::ControlledSession;

const TOKEN: [u8; 32] = [42; 32];

fn offer() -> yq_core::transport::controlled::VideoOffer {
    yq_core::transport::controlled::VideoOffer {
        display: yq_core::protocol::DisplayInfo { display_id: 0, width: 1920, height: 1080 },
        codec: yq_core::protocol::Codec::H264,
        width: 1920,
        height: 1080,
    }
}

fn key(seq: u32, down: bool) -> InputEvent {
    InputEvent {
        seq,
        t_ns: u64::from(seq),
        kind: if down {
            InputKind::KeyDown { scan: 0x1E, extended: false }
        } else {
            InputKind::KeyUp { scan: 0x1E, extended: false }
        },
    }
}

fn click(seq: u32, down: bool) -> InputEvent {
    InputEvent {
        seq,
        t_ns: u64::from(seq),
        kind: InputKind::MouseButton { button: MouseButton::Left, down, x: 32768, y: 32768 },
    }
}


#[tokio::test]
async fn events_reach_the_injector_in_order_and_release_on_end() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let (injector, task) = start_fake_input(&controlled);
    let mut stream = controller.open_raw_uni(StreamKind::Input as u8).await.unwrap();
    for event in [key(1, true), click(2, true), click(3, false), key(4, false)] {
        write_input(&mut stream, &event).await.unwrap();
    }
    wait_events(&injector, 4).await;
    assert_eq!(
        injector.events(),
        [
            InputKind::KeyDown { scan: 0x1E, extended: false },
            InputKind::MouseButton { button: MouseButton::Left, down: true, x: 32768, y: 32768 },
            InputKind::MouseButton { button: MouseButton::Left, down: false, x: 32768, y: 32768 },
            InputKind::KeyUp { scan: 0x1E, extended: false },
        ]
    );
    // 流一结束，注入器就释放全部按键，然后任务才返回。
    stream.finish().unwrap();
    let stats = task.await.unwrap().unwrap();
    assert_eq!(stats, InputStats { injected: 4, skipped_stale: 0, failed: 0 });
    assert_eq!(injector.events().last(), Some(&InputKind::ReleaseAll));
}

#[tokio::test]
async fn a_view_only_session_refuses_input_and_clipboard_streams_both_ways() {
    let (controlled, controller) = connected_pair().await; // 只读会话
    assert_eq!(controlled.granted(), permission::VIEW);
    // 被控端这边有人在收流（产品里就是输入通道的取流循环）。
    let watcher = tokio::spawn({
        let controlled = Arc::clone(&controlled);
        async move {
            let mut handed_out = 0;
            while let Ok(Some(_)) = controlled.next_incoming().await {
                handed_out += 1;
            }
            handed_out
        }
    });
    // 一个不守规矩的只读主控端：照样发输入流和剪贴板流。
    let mut input = controller.open_raw_uni(StreamKind::Input as u8).await.unwrap();
    write_input(&mut input, &key(1, true)).await.unwrap();
    let mut clip = controller.open_raw_uni(StreamKind::Clipboard as u8).await.unwrap();
    write_clipboard(&mut clip, &ClipboardMessage::Text("hi".into())).await.unwrap();
    // 两条都被停掉、各记了一笔。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while controlled.refused_streams() < 2 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(controlled.refused_streams(), 2, "the streams were not refused");
    watcher.abort();
    for stream in [&mut input, &mut clip] {
        let stopped = tokio::time::timeout(Duration::from_secs(2), stream.stopped()).await;
        assert!(matches!(stopped, Ok(Ok(Some(_)))), "a stream was not stopped: {stopped:?}");
    }
    // 只读会话自己也不往外发剪贴板。
    let refused = controlled
        .send_clipboard(&ClipboardMessage::Text("no".into()))
        .await;
    assert!(refused.is_err(), "a view-only session opened a clipboard stream");
}

#[tokio::test]
async fn oversized_clipboard_frame_is_refused_without_allocating() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let mut bad = controller.open_raw_uni(StreamKind::Clipboard as u8).await.unwrap();
    bad.write_all(&(CLIPBOARD_MAX_LEN as u32 + 1).to_le_bytes()).await.unwrap();
    // 第二条流是好的，会话没有因为第一条坏流而断。
    let mut good = controller.open_raw_uni(StreamKind::Clipboard as u8).await.unwrap();
    write_clipboard(&mut good, &ClipboardMessage::Text("fine".into())).await.unwrap();
    let Some(Incoming::Clipboard(mut first)) = controlled.next_incoming().await.unwrap() else {
        panic!("expected a clipboard stream")
    };
    assert!(matches!(
        read_clipboard(&mut first).await,
        Err(yq_core::protocol::FrameError::TooLarge)
    ));
    let _ = first.stop(0u32.into());
    let Some(Incoming::Clipboard(mut second)) = controlled.next_incoming().await.unwrap() else {
        panic!("expected a clipboard stream")
    };
    assert_eq!(
        read_clipboard(&mut second).await.unwrap(),
        ClipboardMessage::Text("fine".into())
    );
}

#[tokio::test]
async fn stale_moves_are_dropped_newer_clicks_still_apply() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let (injector, _task) = start_fake_input(&controlled);
    let move_to = |seq: u32, x: u16| {
        controller
            .send_raw_datagram(Bytes::copy_from_slice(&encode_move_datagram(seq, u64::from(seq), x, 0)))
            .unwrap();
    };
    move_to(1, 100);
    wait_events(&injector, 1).await;
    // 点击（序号 3）先到，随后才到的是一个迟到的位移（序号 2）。
    let mut stream = controller.open_raw_uni(StreamKind::Input as u8).await.unwrap();
    write_input(&mut stream, &click(3, true)).await.unwrap();
    wait_events(&injector, 2).await;
    move_to(2, 200);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        injector.events(),
        [
            InputKind::MouseMove { x: 100, y: 0 },
            InputKind::MouseButton { button: MouseButton::Left, down: true, x: 32768, y: 32768 },
        ]
    );
}

#[tokio::test]
async fn injection_failures_are_counted_not_fatal() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let (injector, task) = start_fake_input(&controlled);
    injector.fail_everything();
    let mut stream = controller.open_raw_uni(StreamKind::Input as u8).await.unwrap();
    for event in [key(1, true), key(2, false)] {
        write_input(&mut stream, &event).await.unwrap();
    }
    stream.finish().unwrap();
    let stats = task.await.unwrap().unwrap();
    assert_eq!(stats, InputStats { injected: 0, skipped_stale: 0, failed: 2 });
    assert_eq!(injector.events(), [InputKind::ReleaseAll]);
}

#[tokio::test]
async fn a_control_session_sends_one_clipboard_stream_per_message() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move {
        yq_core::transport::controlled::accept_controller(&controlled, TOKEN, offer(), false)
            .await
            .unwrap()
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    // 握手之后是两条回复：先 Authorizing，再 Welcome（Task 2）。
    let (_send, _recv, first, reply) = hello_and_two_replies(&conn, TOKEN, permission::CONTROL).await;
    assert!(matches!(first, ControlMessage::Authorizing));
    assert!(matches!(reply, ControlMessage::Welcome { granted: permission::CONTROL, .. }));
    let yq_core::transport::controlled::AcceptOutcome::Session(remote) = session.await.unwrap() else {
        panic!("expected a session")
    };
    remote.send_clipboard(&ClipboardMessage::Text("one".into())).await.unwrap();
    remote.send_clipboard(&ClipboardMessage::Text("two".into())).await.unwrap();
    for expected in ["one", "two"] {
        let mut recv = conn.accept_uni().await.unwrap();
        let mut kind = [0u8; 1];
        recv.read_exact(&mut kind).await.unwrap();
        assert_eq!(kind[0], StreamKind::Clipboard as u8);
        assert_eq!(
            read_clipboard(&mut recv).await.unwrap(),
            ClipboardMessage::Text(expected.into())
        );
    }
}
```

（`hello_and_two_replies` 是 Task 2 在 `tests/common` 里加的辅助。）

`crates/yq-core/src/transport/priority.rs` 里的单元测试:

```rust
#[test]
fn keyframes_go_ahead_of_the_other_frames_and_clipboard_goes_last() {
    assert_eq!(for_frame(true), HIGH);
    assert_eq!(for_frame(false), VIDEO);
    assert!(HIGH > VIDEO && VIDEO > LOW);
}
```

`crates/yq-core/src/input.rs` 里的单元测试:

```rust
#[test]
fn the_ordering_rule_skips_only_stale_moves() {
    let r#move = |seq| InputEvent { seq, t_ns: 0, kind: InputKind::MouseMove { x: 0, y: 0 } };
    assert!(should_apply(&r#move(5), 4));
    assert!(!should_apply(&r#move(4), 4));
    assert!(!should_apply(&r#move(3), 4));
    // 点击永远应用：点击自带位置，不会落在旧位置上；丢掉一个点击比乱序糟得多。
    let click = InputEvent {
        seq: 3,
        t_ns: 0,
        kind: InputKind::MouseButton { button: MouseButton::Left, down: true, x: 1, y: 1 },
    };
    assert!(should_apply(&click, 4));
}
```

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core --test input_stream -j 6`
Expected: 编译失败，报 `yq_core::input`、`yq_core::transport::priority`、`yq_core::transport::Incoming`、`InputInjector`、`next_incoming`、`FakeInjector`、`connected_pair_with_permission` 不存在（`hello_and_two_replies` 是 Task 2 交下来的，已经在了）。

- [ ] **Step 3: 实现**

- 工作区根 `Cargo.toml` 的 `[workspace.dependencies]` 加 `bytes = "1"`（锁文件里已有 1.12.2，iroh 用它；`Connection::send_datagram` 的参数类型是 `bytes::Bytes`）；`crates/yq-core/Cargo.toml` 加 `bytes.workspace = true`。
- `transport/priority.rs`：三个常量和 `apply`；`transport/mod.rs` 加 `pub mod priority;`，并在已有的重导出块里加一行 `pub use controlled::Incoming;`（调用方拿到的流类型，和端点的类型一样从 `yq_core::transport` 这一层取；`AcceptOutcome`、`SessionError` 仍只在 `transport::controlled` 里）。
- `platform.rs`：`InputInjector` trait 与 `Arc`、`Box` 的转发实现。
- `controlled.rs`：
  - `write_task` 开头 `priority::apply(&send, priority::HIGH)`（`controller.rs` 的 `write_task` 同样，这一行归本任务）。
  - `ControlledSession` 加 `refused: AtomicU64`、`next_incoming`、`refused_streams`、`send_clipboard`。
  - `open_video` 开头加 `priority::apply(&send, priority::for_frame(header.is_keyframe()))`（`FrameHeader::is_keyframe` 是计划 A 就有的）。
  - `next_incoming`：循环 `self.conn.accept_uni()`，出错即认为连接结束，返回 `Ok(None)`；读 kind 字节，读不出就跳过这条流。`granted != permission::CONTROL` 且 kind 是 `Input` 或 `Clipboard` 时 `warn!` 一句、`recv.stop(0u32.into())`、计数加一、继续等下一条；可控制的会话里这两种流交出去；别的 kind 停掉跳过、也计数。iroh 的 `accept_uni` 要等到流上有数据才返回（`facts-iroh.md` Q5），所以 kind 字节总是读得到的。
- `controller.rs`：`open_raw_uni`、`send_raw_datagram`（`iroh::endpoint::SendDatagramError` 统一转成 `SessionError::Write(e.to_string())`）。
- `input.rs`：`run_input` 起两个任务、自己当消费者：
  - 流读取任务：独占 `RecvStream`，循环 `read_input`。`Ok` 就送进 `stream_tx`；`Err(FrameError::Unknown)` 跳过；`Err(TooLarge)` 记 `warn`、`recv.stop(0u32.into())`、结束；`Err(Closed | Read(..))` 结束。
  - 数据报任务：循环 `conn.read_datagram().await`（返回 `Result<Bytes, ConnectionError>`），`decode_move_datagram` 解得出就包成 `InputKind::MouseMove` 送进 `move_tx`，解不出（未知的标记、长度不对）丢掉；连接结束即返回。`conn` 通过 `ControlledSession` 上新加的 `pub(crate) fn connection(&self) -> &Connection` 拿。
  - 消费循环 `tokio::select!` 两个接收端。流读取任务结束时（`stream_rx.recv()` 得到 `None`）跳出循环；数据报任务结束时把这个分支关掉（`if moves_open`），别让它空转。每条事件先过私有函数 `should_apply(&InputEvent, last_seq: u32) -> bool`：被跳过的计入 `skipped_stale`；应用的更新 `last_seq = last_seq.max(seq)`，`injector.inject` 成功计入 `injected`，失败计入 `failed` 并记日志（第一次 `warn`，之后每 100 次 `warn` 一次，其余 `debug`）。
  - 跳出循环后 `injector.release_all()`，失败只记 `warn`；返回统计。
- `testutil.rs`：`FakeInjector`；`connected_pair_with_permission`；`connected_pair` 改成调它；`InputRun`、`start_fake_input`（`tokio::spawn` 里取输入流、用 `Arc<FakeInjector>` 跑 `run_input`）、`wait_events`（每 5 ms 看一次，上限 2 秒）。

- [ ] **Step 4: 跑测试，确认通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core --test input_stream -j 6 && timeout 900 cargo test -p yq-core -j 6 && cargo fmt --all && cargo clippy -p yq-core --all-targets -j 6 -- -D warnings`
Expected: 新增的八个测试通过（集成 6 个、单元 2 个）；原有套件不受影响；无警告。

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml Cargo.lock crates/yq-core
git commit -m "feat(core): the controlled side applies input, refuses it for view-only sessions, and sets stream priorities"
```

---

---

### Task 4: 主控端的输入通道、单向流分派与剪贴板发送

主控端这一侧：一个 `InputSender` 接收界面线程交来的事件，写进优先级最高的输入流；鼠标的绝对位移在对端支持数据报时走数据报（间隔小于 2 ms 的位移合并成最新的一个），否则走流；`ReleaseAll` 丢掉还没发出去的位移、立刻发出。会话的单向流不再由 `next_frame_stream` 直接 `accept_uni`，而是由一个分派任务按类型送到三个去处：视频流给接收管线，剪贴板消息给应用，未知的停掉。剪贴板一条消息一条流，优先级最低。

**Files:**
- Modify: `crates/yq-core/src/transport/controller.rs`、`crates/yq-core/src/transport/controlled.rs`（只加 `read_raw_datagram`）、`crates/yq-core/src/transport/mod.rs`
- Create: `crates/yq-core/tests/controller_input.rs`

**Interfaces:**
- Consumes: Task 1 的 `write_input`、`write_clipboard`、`read_clipboard`、`read_input`、`encode_move_datagram`、`ClipboardMessage`、`ControlMessage::SetClipboardSync`、`FrameError`；Task 3 的 `priority`、`run_input`、`start_fake_input`、`wait_events`、`connected_pair_with_permission`；计划 A 的 `FrameStream`、`MAX_PAYLOAD_LEN`。
- Produces（`yq_core::transport::controller`）:
  - `pub const MOVE_COALESCE: Duration = Duration::from_millis(2);`
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub struct InputOptions { pub moves_on_datagrams: bool }`，`Default` 是 `true`
  - `#[derive(Clone, Debug)] pub struct InputSender { .. }`，`pub fn send(&self, event: InputEvent) -> Result<(), SessionError>`（永不阻塞：界面线程调它；会话没了回 `SessionError::Closed`）
  - `pub async fn open_input(&self) -> Result<InputSender, SessionError>`（默认选项，等于 `open_input_with(InputOptions::default())`）、`pub async fn open_input_with(&self, opts: InputOptions) -> Result<InputSender, SessionError>`：每个会话只能开一次，第二次回 `SessionError::Open("the input stream is already open".into())`。默认选项下，对端的 `max_datagram_size()` 不小于 `MOVE_DATAGRAM_LEN` 时位移走数据报，否则走流
  - `pub async fn send_clipboard(&self, msg: &ClipboardMessage) -> Result<(), SessionError>`
  - `pub async fn next_clipboard(&self) -> Option<ClipboardMessage>`：等下一条剪贴板消息；会话结束返回 `None`
  - `pub async fn set_clipboard_sync(&self, enabled: bool) -> Result<(), SessionError>`：发 `ControlMessage::SetClipboardSync`
- Produces（`yq_core::transport::controlled`，测试和诊断用）: `pub async fn read_raw_datagram(&self) -> Option<Bytes>`（连接结束返回 `None`）
- 不变：`next_frame_stream` 的签名和语义（`run_receiver`、基准、现有测试照常调用），只是内部改成分派任务送来的流。

- [ ] **Step 1: 写失败的测试**

`crates/yq-core/tests/controller_input.rs`:

```rust
mod common;
use common::*;
use std::sync::Arc;
use std::time::Duration;

use yq_core::protocol::{
    ControlMessage, FLAG_KEYFRAME, FrameHeader, InputEvent, InputKind, MouseButton, StreamKind,
    decode_move_datagram, permission, read_input,
};
use yq_core::testutil::{
    connected_pair_with_permission, start_fake_input, wait_events,
};
use yq_core::transport::Incoming;
use yq_core::transport::controlled::SessionError;
use yq_core::transport::controller::{ControllerSession, InputOptions};

fn r#move(seq: u32, x: u16) -> InputEvent {
    InputEvent { seq, t_ns: u64::from(seq), kind: InputKind::MouseMove { x, y: 0 } }
}

fn click(seq: u32) -> InputEvent {
    InputEvent {
        seq,
        t_ns: u64::from(seq),
        kind: InputKind::MouseButton { button: MouseButton::Left, down: true, x: 1, y: 1 },
    }
}

/// 不走数据报的发送器：所有事件都按顺序进流，断言可以写成精确的序列。
async fn stream_only_input(session: &Arc<ControllerSession>) -> yq_core::transport::controller::InputSender {
    session
        .open_input_with(InputOptions { moves_on_datagrams: false })
        .await
        .unwrap()
}

#[tokio::test]
async fn moves_are_merged_and_a_click_flushes_the_latest() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let (injector, _task) = start_fake_input(&controlled);
    let input = stream_only_input(&controller).await;
    for event in [r#move(1, 10), r#move(2, 20), r#move(3, 30), click(4)] {
        input.send(event).unwrap();
    }
    wait_events(&injector, 3).await;
    assert_eq!(
        injector.events(),
        [
            InputKind::MouseMove { x: 10, y: 0 },
            InputKind::MouseMove { x: 30, y: 0 }, // 第二、三个位移只发最新的那个
            InputKind::MouseButton { button: MouseButton::Left, down: true, x: 1, y: 1 },
        ]
    );
}

#[tokio::test]
async fn release_all_drops_pending_moves_and_goes_at_once() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let (injector, _task) = start_fake_input(&controlled);
    let input = stream_only_input(&controller).await;
    for event in [r#move(1, 10), r#move(2, 20), InputEvent { seq: 3, t_ns: 3, kind: InputKind::ReleaseAll }] {
        input.send(event).unwrap();
    }
    wait_events(&injector, 2).await;
    assert_eq!(
        injector.events(),
        [
            InputKind::MouseMove { x: 10, y: 0 },
            InputKind::ReleaseAll,
        ]
    );
}

#[tokio::test]
async fn moves_travel_as_datagrams_when_the_peer_supports_them() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let Some(Incoming::Input(mut stream)) = controlled.next_incoming().await.unwrap() else {
        panic!("expected the input stream")
    };
    let input = controller.open_input().await.unwrap();
    input.send(r#move(7, 1234)).unwrap();
    let datagram = tokio::time::timeout(Duration::from_secs(2), controlled.read_raw_datagram())
        .await
        .expect("no datagram within 2 s")
        .expect("the connection ended");
    assert_eq!(decode_move_datagram(&datagram).map(|m| (m.seq, m.x, m.y)), Some((7, 1234, 0)));
    // 流上没有位移帧。
    assert!(tokio::time::timeout(Duration::from_millis(100), read_input(&mut stream)).await.is_err());
}

#[tokio::test]
async fn video_and_clipboard_streams_reach_their_callers() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    controlled.send_clipboard(&yq_core::protocol::ClipboardMessage::Text("hi".into())).await.unwrap();
    let mut video = controlled
        .open_video(&FrameHeader {
            seq: 7,
            capture_ns: 7,
            codec: 0,
            flags: FLAG_KEYFRAME,
            display_id: 0,
            width: 1920,
            height: 1080,
            payload_len: 1,
        })
        .await
        .unwrap();
    video.write_payload(&[7]).await.unwrap();
    video.finish().unwrap();
    assert_eq!(
        controller.next_clipboard().await,
        Some(yq_core::protocol::ClipboardMessage::Text("hi".into()))
    );
    let frame = controller.next_frame_stream().await.unwrap().expect("video stream");
    assert_eq!(frame.header.seq, 7);
}

#[tokio::test]
async fn a_broken_clipboard_stream_does_not_stall_video() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    // 声称 2 MiB 的剪贴板帧：超过了上限，分派任务必须停掉这条流并继续。
    let mut bad = controlled.open_raw_uni(StreamKind::Clipboard as u8).await.unwrap();
    bad.write_all(&(2 * 1024 * 1024u32).to_le_bytes()).await.unwrap();
    let mut video = controlled
        .open_video(&FrameHeader {
            seq: 8,
            capture_ns: 8,
            codec: 0,
            flags: FLAG_KEYFRAME,
            display_id: 0,
            width: 1920,
            height: 1080,
            payload_len: 1,
        })
        .await
        .unwrap();
    video.write_payload(&[8]).await.unwrap();
    video.finish().unwrap();
    let frame = tokio::time::timeout(Duration::from_secs(2), controller.next_frame_stream())
        .await
        .expect("video stalled behind a broken clipboard stream")
        .unwrap()
        .expect("video stream");
    assert_eq!(frame.header.seq, 8);
    assert!(tokio::time::timeout(Duration::from_millis(200), controller.next_clipboard()).await.is_err());
}

#[tokio::test]
async fn the_clipboard_switch_reaches_the_controlled_side() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    settle_clock(&controller).await;
    let mut control = controlled.subscribe_control();
    controller.set_clipboard_sync(false).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(left, control.recv()).await {
            Ok(Ok(ControlMessage::SetClipboardSync { enabled })) => {
                assert!(!enabled);
                break;
            }
            Ok(_) => continue, // 别的控制消息（时钟、报告）
            Err(_) => panic!("SetClipboardSync did not arrive within 2 s"),
        }
    }
}

#[tokio::test]
async fn the_input_stream_can_be_opened_once() {
    let (_controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    controller.open_input().await.unwrap();
    let err = controller.open_input().await.unwrap_err();
    assert!(matches!(err, SessionError::Open(reason) if reason.contains("already open")));
}

#[tokio::test]
async fn sending_after_the_session_ended_is_an_error() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let input = controller.open_input().await.unwrap();
    controlled.close().await;
    controller.wait_closed().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        match input.send(click(1)) {
            Err(SessionError::Closed) => break,
            Err(e) => panic!("unexpected error: {e}"),
            Ok(()) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok(()) => panic!("send still succeeded 2 s after the session ended"),
        }
    }
}
```

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core --test controller_input -j 6`
Expected: 编译失败，报 `open_input`、`InputSender`、`InputOptions`、`next_clipboard`、`send_clipboard`、`set_clipboard_sync`、`read_raw_datagram` 在 `ControllerSession` / `ControlledSession` 上不存在。

- [ ] **Step 3: 实现**

- `controller.rs`：
  - `ControllerSession` 多三个字段：`frame_rx: tokio::sync::Mutex<mpsc::Receiver<FrameStream>>`（容量 `FRAME_QUEUE = 64`）、`clipboard_rx: tokio::sync::Mutex<mpsc::Receiver<ClipboardMessage>>`（容量 `CLIPBOARD_QUEUE = 16`）、`input_open: AtomicBool`。握手成功后 `tokio::spawn(uni_dispatcher(conn.clone(), frame_tx, clipboard_tx))`。
  - `uni_dispatcher`：把原来 `next_frame_stream` 里的 `accept_uni` 循环整个挪过来。kind 是 `Video` 时照旧读帧头、查 `MAX_PAYLOAD_LEN`，然后 `frame_tx.send(frame).await`（接收管线不来取时这里等着，退压和原来一样）；kind 是 `Clipboard` 时 `read_clipboard`，读出就 `clipboard_tx.try_send`——队列满了丢掉这条并 `warn!`（剪贴板永远不许拖住视频），读不出就 `warn!`、`recv.stop(0u32.into())`；别的 kind 停掉跳过。`accept_uni` 出错即结束任务（它的发送端随之释放，两个接收端的 `recv()` 都返回 `None`）。
  - `next_frame_stream` 改成 `self.frame_rx.lock().await.recv().await`：`Some` 包成 `Ok(Some(..))`，`None` 是 `Ok(None)`。
  - `open_input` 就是 `open_input_with(InputOptions::default())`。`open_input_with`：`input_open.compare_exchange` 失败就回 `Open("the input stream is already open")`；`open_uni`、`priority::apply(&send, priority::HIGH)`、写 kind 字节 `Input`；`opts.moves_on_datagrams && conn.max_datagram_size().is_some_and(|m| m >= MOVE_DATAGRAM_LEN)` 决定位移走哪条路；`tokio::spawn(input_writer(rx, send, conn.clone(), on_datagrams))`；返回持有 `UnboundedSender` 的 `InputSender`。
  - `input_writer`：一个 `tokio::select!` 循环，三个分支——`rx.recv()`、"到了合并期限"的定时器（只在有待发位移时启用）、`conn.closed()`（连接结束，丢掉 `rx` 让发送器报错，然后退出）。`MouseMove`：`last_move_sent` 为空（这一会话的第一条位移）或距它已超过 `MOVE_COALESCE` 就立刻发，并记下 `last_move_sent`；否则存成待发（覆盖更早的待发位移），定时器定在 `last_move_sent + MOVE_COALESCE`。非位移事件：先发掉待发的位移，再写这一帧。`ReleaseAll`：丢掉待发的位移，立刻写帧。`rx.recv()` 返回 `None`（发送器被丢）时 `finish` 并结束。发位移：走数据报时 `conn.send_datagram(Bytes::copy_from_slice(&encode_move_datagram(..)))`，出错只记 `debug`（数据报本来就允许丢）；走流时 `write_input`，出错记 `warn` 并结束。
  - `send_clipboard`：与被控端同一个写法（`open_uni`、`priority::LOW`、kind 字节、`write_clipboard`、`finish`）。
  - `next_clipboard`：`self.clipboard_rx.lock().await.recv().await`。
  - `set_clipboard_sync`：`self.send_control(ControlMessage::SetClipboardSync { enabled }).await`。
- `controlled.rs`：`pub async fn read_raw_datagram(&self) -> Option<Bytes>`（`self.conn.read_datagram().await.ok()`）。
- `mod.rs`：重导出 `InputSender`、`InputOptions`、`MOVE_COALESCE`。

- [ ] **Step 4: 跑测试，确认通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core --test controller_input -j 6 && timeout 900 cargo test -p yq-core -j 6 && timeout 900 cargo test -p yq-platform-windows -p yq-bench -p yq-app-desktop -j 6 && cargo fmt --all && cargo clippy -p yq-core --all-targets -j 6 -- -D warnings`
Expected: 新增的八个测试通过；`controller_session.rs` 里原有的 `unknown_stream_kind_is_skipped`、`late_frame_is_stopped`、`oversized_payload_len_is_refused_without_allocating` 在分派任务下照常通过；回环套件（`end_to_end_loopback`）不受影响；无警告。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-core
git commit -m "feat(core): the controller sends input, clipboard and priorities; one dispatcher for every uni stream"
```

---

---

### Task 5: 剪贴板文字双向同步

一个与方向无关的同步任务：轮询本机剪贴板的序列号，变了就把文字发过去；对端发来的文字写进本机剪贴板，并且不把自己刚写进去的内容再发回去。同步默认是关的，由一个 `watch` 开关打开。Windows 的剪贴板实现在 Task 9；本任务只用假剪贴板。

**Files:**
- Modify: `crates/yq-core/src/platform.rs`、`crates/yq-core/src/lib.rs`、`crates/yq-core/src/testutil.rs`
- Create: `crates/yq-core/src/clipboard.rs`、`crates/yq-core/tests/clipboard_sync.rs`

**Interfaces:**
- Consumes: Task 1 的 `ClipboardMessage`、`CLIPBOARD_MAX_LEN`、`read_clipboard`；Task 3 的 `ControlledSession::send_clipboard`、`connected_pair_with_permission`；Task 4 的 `ControllerSession::{send_clipboard, next_clipboard}`。
- Produces:
  - `yq_core::platform::Clipboard`（`pub trait Clipboard: Send { fn sequence(&self) -> Result<u64, PlatformError>; fn text(&self) -> Result<Option<String>, PlatformError>; fn set_text(&self, text: &str) -> Result<(), PlatformError>; }`），以及 `Arc<T>`、`Box<T>` 上的转发实现（与 `Capture` 对 `Box<T>` 的做法相同），让调用方一边持有实现一边把它交给任务
  - `yq_core::clipboard::CLIPBOARD_POLL: Duration = 250ms`
  - `pub fn run_clipboard_sync(clip: Box<dyn Clipboard>, outgoing: mpsc::Sender<ClipboardMessage>, incoming: mpsc::Receiver<ClipboardMessage>, enabled: watch::Receiver<bool>) -> impl Future<Output = ()> + Send`
  - `pub async fn run_clipboard_sync_with(clip: Box<dyn Clipboard>, outgoing: mpsc::Sender<ClipboardMessage>, incoming: mpsc::Receiver<ClipboardMessage>, enabled: watch::Receiver<bool>, poll: Duration)`（上面那个用它，`poll = CLIPBOARD_POLL`；测试传很短的间隔）
  - `pub async fn send_controller_clipboard(outgoing: mpsc::Receiver<ClipboardMessage>, session: Arc<ControllerSession>)`、`pub async fn send_controlled_clipboard(outgoing: mpsc::Receiver<ClipboardMessage>, session: Arc<ControlledSession>)`：把 `outgoing` 里的每条消息发到对端；发送失败只记日志并结束
  - `pub async fn receive_controller_clipboard(session: Arc<ControllerSession>, incoming: mpsc::Sender<ClipboardMessage>)`：循环 `session.next_clipboard()`，转进 `incoming`；会话结束即返回
  - `pub async fn read_clipboard_stream(recv: RecvStream, incoming: mpsc::Sender<ClipboardMessage>)`：被控端每收到一条剪贴板流调一次：读出一条消息转进 `incoming`；读不出（过长、未知、截断）就 `stop` 那条流并记日志
  - `yq_core::testutil::FakeClipboard`：`pub fn new(text: Option<&str>) -> Self`、`pub fn user_copies(&self, text: &str)`（模拟用户复制：写入文字并把序列号加一）、`pub fn text(&self) -> Option<String>`、`pub fn set_count(&self) -> u64`（`set_text` 被调用的次数）、`pub fn fail_next_read(&self)`；实现 `Clipboard`。它的 `set_text` 和真实剪贴板一样，会改变序列号

- [ ] **Step 1: 写失败的测试**

`crates/yq-core/tests/clipboard_sync.rs`:

```rust
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Semaphore, mpsc, watch};

use yq_core::clipboard::run_clipboard_sync_with;
use yq_core::protocol::{CLIPBOARD_MAX_LEN, ClipboardMessage};
use yq_core::testutil::FakeClipboard;

const POLL: Duration = Duration::from_millis(20);

/// 一侧的同步任务：它的假剪贴板、开关和结束信号。
struct Handle {
    clip: Arc<FakeClipboard>,
    enabled: watch::Sender<bool>,
    /// 任务返回时放出一个许可；一直是 0 说明任务还在跑。
    done: Arc<Semaphore>,
}

fn start(
    text: Option<&str>,
    on: bool,
    outgoing: mpsc::Sender<ClipboardMessage>,
    incoming: mpsc::Receiver<ClipboardMessage>,
) -> Handle {
    let clip = Arc::new(FakeClipboard::new(text));
    let (enabled, enabled_rx) = watch::channel(on);
    let done = Arc::new(Semaphore::new(0));
    let task_done = Arc::clone(&done);
    let task_clip = Arc::clone(&clip);
    tokio::spawn(async move {
        run_clipboard_sync_with(Box::new(task_clip), outgoing, incoming, enabled_rx, POLL).await;
        task_done.add_permits(1);
    });
    Handle { clip, enabled, done }
}

/// 等到 `f` 为真，最多 `secs` 秒。
async fn until(secs: f64, what: &str, f: impl Fn() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs_f64(secs);
    while !f() {
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(POLL).await;
    }
}

fn is_empty(rx: &mut mpsc::Receiver<ClipboardMessage>) -> bool {
    matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty))
}

async fn next(rx: &mut mpsc::Receiver<ClipboardMessage>) -> ClipboardMessage {
    tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.expect("no message within 2 s").unwrap()
}

#[tokio::test]
async fn local_copy_reaches_the_remote_side() {
    // 两侧真接起来：A 发出的进 B 的收到，反过来也一样。
    let (a_to_b_tx, a_to_b_rx) = mpsc::channel(16);
    let (b_to_a_tx, b_to_a_rx) = mpsc::channel(16);
    let a = start(None, true, a_to_b_tx, b_to_a_rx);
    let b = start(None, true, b_to_a_tx, a_to_b_rx);
    a.clip.user_copies("hello");
    until(2.0, "B's clipboard to hold the copy", || b.clip.text().as_deref() == Some("hello")).await;
    b.clip.user_copies("back");
    until(2.0, "A's clipboard to hold the answer", || a.clip.text().as_deref() == Some("back")).await;
    // 两边都写了一次，谁也没有来回弹。
    tokio::time::sleep(POLL * 10).await;
    assert_eq!(a.clip.set_count(), 1);
    assert_eq!(b.clip.set_count(), 1);
}

#[tokio::test]
async fn remote_text_is_not_sent_back() {
    let (outgoing_tx, mut outgoing) = mpsc::channel(16);
    let (incoming_tx, incoming) = mpsc::channel(16);
    let a = start(Some("old"), true, outgoing_tx, incoming);
    incoming_tx.send(ClipboardMessage::Text("from remote".into())).await.unwrap();
    until(2.0, "A's clipboard to hold the remote text", || a.clip.text().as_deref() == Some("from remote")).await;
    // 过了五个轮询周期：A 自己写入引起的序列号变化没有让它再发一遍
    tokio::time::sleep(POLL * 5).await;
    assert!(is_empty(&mut outgoing));
    assert_eq!(a.clip.set_count(), 1);
}

#[tokio::test]
async fn nothing_flows_until_sync_is_enabled() {
    let (outgoing_tx, mut outgoing) = mpsc::channel(16);
    let (incoming_tx, incoming) = mpsc::channel(16);
    let a = start(None, false, outgoing_tx, incoming);
    a.clip.user_copies("secret");
    // 开着的那一侧发来的消息，关着的一侧也不写进剪贴板
    incoming_tx.send(ClipboardMessage::Text("remote".into())).await.unwrap();
    tokio::time::sleep(POLL * 5).await;
    assert!(is_empty(&mut outgoing));
    assert_eq!(a.clip.text(), None);
    a.enabled.send(true).unwrap();
    // 打开开关时在剪贴板里的内容不算新变化，不发
    tokio::time::sleep(POLL * 5).await;
    assert!(is_empty(&mut outgoing));
    a.clip.user_copies("later");
    assert_eq!(next(&mut outgoing).await, ClipboardMessage::Text("later".into()));
}

#[tokio::test]
async fn text_present_before_enabling_is_not_sent() {
    let (outgoing_tx, mut outgoing) = mpsc::channel(16);
    let (_incoming_tx, incoming) = mpsc::channel(16);
    let a = start(Some("old"), false, outgoing_tx, incoming);
    a.enabled.send(true).unwrap();
    tokio::time::sleep(POLL * 5).await;
    assert!(is_empty(&mut outgoing));
}

#[tokio::test]
async fn changes_between_two_polls_send_only_the_latest() {
    let (outgoing_tx, mut outgoing) = mpsc::channel(16);
    let (_incoming_tx, incoming) = mpsc::channel(16);
    let a = start(None, true, outgoing_tx, incoming);
    a.clip.user_copies("first");
    a.clip.user_copies("second");
    assert_eq!(next(&mut outgoing).await, ClipboardMessage::Text("second".into()));
    tokio::time::sleep(POLL * 5).await;
    assert!(is_empty(&mut outgoing));
}

#[tokio::test]
async fn oversized_text_is_not_sent() {
    let (outgoing_tx, mut outgoing) = mpsc::channel(16);
    let (_incoming_tx, incoming) = mpsc::channel(16);
    let a = start(None, true, outgoing_tx, incoming);
    a.clip.user_copies(&"x".repeat(CLIPBOARD_MAX_LEN + 1));
    tokio::time::sleep(POLL * 5).await;
    assert!(is_empty(&mut outgoing));
    // 之后正常的复制照发
    a.clip.user_copies("ok");
    assert_eq!(next(&mut outgoing).await, ClipboardMessage::Text("ok".into()));
}

#[tokio::test]
async fn a_failed_read_is_tried_again_on_the_next_poll() {
    let (outgoing_tx, mut outgoing) = mpsc::channel(16);
    let (_incoming_tx, incoming) = mpsc::channel(16);
    let a = start(None, true, outgoing_tx, incoming);
    // 剪贴板被别的程序占着：这一轮读不到文字。
    a.clip.fail_next_read();
    a.clip.user_copies("kept");
    // 读失败的那一轮不记序列号，下一轮再读，照发。
    assert_eq!(next(&mut outgoing).await, ClipboardMessage::Text("kept".into()));
    assert_eq!(a.done.available_permits(), 0);
}
```

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 600 cargo test -p yq-core --test clipboard_sync -j 6`
Expected: 编译失败，报 `yq_core::clipboard`、`yq_core::platform::Clipboard`、`FakeClipboard` 不存在。

- [ ] **Step 3: 实现**

- `platform.rs`: `Clipboard` trait，以及 `impl<T: Clipboard + ?Sized> Clipboard for Arc<T>`、`impl<T: Clipboard + ?Sized> Clipboard for Box<T>` 两个转发实现。
- `testutil.rs`: `FakeClipboard`（一个 `Mutex` 里的文字、序列号、`set_count`、下一次读失败的开关）。
- `lib.rs`: `pub mod clipboard;`。
- `clipboard.rs`: `run_clipboard_sync_with` 是一个 `tokio::select!` 循环，三个分支。启动时先取基线：`last_seq = clip.sequence()`、`last_text = None`。
  - 定时器（间隔 `poll`）: 开关关着就跳过。读 `clip.sequence()`，和 `last_seq` 不同才往下走。`clip.text()` 出错只记 `warn` 并继续——**`last_seq` 只在读到文字之后才更新**，读失败的那一轮（剪贴板被别的程序占着）什么都不发，下一轮会再读一次，内容不会丢。拿到 `Ok(Some(text))`，且 `text` 非空、与 `last_text` 不同、不超过 `CLIPBOARD_MAX_LEN`（超过记 `warn`）时，`outgoing.send(ClipboardMessage::Text(text.clone()))`：发送失败说明对端没了，返回；成功后 `last_text = Some(text)`。
  - `incoming.recv()`: 返回 `None` 就返回。开关关着就丢掉这条消息。`ClipboardMessage::Text(text)` → `clip.set_text(&text)`，成功后 `last_seq = clip.sequence()`（自己写入引起的序列号变化不再发回去）、`last_text = Some(text)`；失败只记 `warn`。
  - `enabled.changed()`: 变化后重新取基线（`last_seq = clip.sequence()`、`last_text = None`），这样打开开关那一刻剪贴板里已有的内容不会被当成新变化发出去。`changed()` 返回 `Err`（开关的发送端没了）时按最后一次的值继续。
  - 四个接线函数（`send_controller_clipboard`、`send_controlled_clipboard`、`receive_controller_clipboard`、`read_clipboard_stream`）照 Interfaces 写。

- [ ] **Step 4: 跑测试，确认通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 600 cargo test -p yq-core --test clipboard_sync -j 6 && timeout 900 cargo test -p yq-core -j 6 && cargo fmt --all && cargo clippy -p yq-core --all-targets -j 6 -- -D warnings`
Expected: 七个新测试通过；原有测试不受影响；无警告。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-core
git commit -m "feat(core): text clipboard sync with echo suppression and an off switch"
```

---

---

### Task 6: 节点私钥落盘

现在每次运行 iroh 都生成一把新的节点密钥：被控端重启一次，它的节点公钥就变了，主控端记住的公钥（计划 A 的 `PinStore`）下一次必然告警。设计 7.1 要求私钥存系统的安全存储。本任务在核心里定下"读出来、读不出就换新的、绝不悄悄覆盖"的规则和存储接口；Windows 上用 DPAPI 保护文件的实现是 Task 9；应用和基准接上它是 Task 13、Task 14。

**Files:**
- Modify: `crates/yq-core/src/transport/endpoint.rs`、`crates/yq-core/src/transport/mod.rs`
- Create: `crates/yq-core/src/transport/keys.rs`、`crates/yq-core/tests/keys.rs`

**Interfaces:**
- Consumes: iroh 1.7.0 的 `iroh::SecretKey::{generate() -> Self, from_bytes(&[u8; 32]) -> Self, to_bytes() -> [u8; 32], public() -> PublicKey}`、`iroh::Endpoint::builder(..).secret_key(SecretKey) -> Builder`（`facts-iroh.md` Q4）；`EndpointId` 就是 `PublicKey`。
- Produces（`yq_core::transport::keys`，`mod.rs` 重导出）:
  - `pub trait SecretStore: Send + Sync { fn load(&self) -> Result<Option<SecretKey>, KeyStoreError>; fn discard(&self) -> Result<(), KeyStoreError>; fn save(&self, key: &SecretKey) -> Result<(), KeyStoreError>; }`：`load` 没存过回 `Ok(None)`；`discard` 把一份读不回来的密钥挪开或删掉，让下一次 `save` 从干净的状态开始；`save` 无条件替换
  - `#[derive(Debug, thiserror::Error)] #[error("key store: {0}")] pub struct KeyStoreError(pub String);`
  - `#[derive(Debug)] pub struct NodeKey { pub key: SecretKey, pub replaced_unreadable: bool }`
  - `pub fn load_or_create(store: &dyn SecretStore) -> Result<NodeKey, KeyStoreError>`
  - `EndpointConfig` 加 `pub secret_key: Option<SecretKey>`（默认 `None`：照旧每次生成新密钥）；`build_endpoint` 在给了密钥时调 `builder.secret_key(key.clone())`
- `load_or_create` 的规则：
  1. `load` 得到 `Some(key)`：直接用，`replaced_unreadable = false`。
  2. `load` 得到 `None`：`SecretKey::generate()`，`save`，`replaced_unreadable = false`。
  3. `load` 报错（文件坏了、换了用户或机器解不开）：记一句 `warn`，先 `discard`——`discard` 也失败就原样返回错误，**不覆盖**那份读不出来的密钥；然后生成新密钥、`save`，`replaced_unreadable = true`。调用方要把这个标志给用户看：这台机器的身份变了。

- [ ] **Step 1: 写失败的测试**

`crates/yq-core/tests/keys.rs`:

```rust
mod common;
use common::*;
use std::sync::Mutex;

use yq_core::transport::keys::{KeyStoreError, SecretStore, load_or_create};
use yq_core::transport::{EndpointConfig, build_endpoint};

/// 一个可以被测试摆布的存储：`stored` 是它"磁盘上"的 32 字节，`fail_load`
/// 让 `load` 报错，`fail_discard`、`fail_save` 同理；`discarded` 记 `discard`
/// 被调过没有。
struct FakeStore {
    stored: Mutex<Option<[u8; 32]>>,
    fail_load: bool,
    fail_discard: bool,
    fail_save: bool,
    discarded: Mutex<bool>,
}

impl FakeStore {
    fn empty() -> Self {
        Self {
            stored: Mutex::new(None),
            fail_load: false,
            fail_discard: false,
            fail_save: false,
            discarded: Mutex::new(false),
        }
    }
}

impl SecretStore for FakeStore {
    fn load(&self) -> Result<Option<iroh::SecretKey>, KeyStoreError> {
        if self.fail_load {
            return Err(KeyStoreError("unreadable".into()));
        }
        Ok(self.stored.lock().unwrap().map(iroh::SecretKey::from_bytes))
    }

    fn discard(&self) -> Result<(), KeyStoreError> {
        *self.discarded.lock().unwrap() = true;
        if self.fail_discard {
            return Err(KeyStoreError("cannot move the file".into()));
        }
        *self.stored.lock().unwrap() = None;
        Ok(())
    }

    fn save(&self, key: &iroh::SecretKey) -> Result<(), KeyStoreError> {
        if self.fail_save {
            return Err(KeyStoreError("disk full".into()));
        }
        *self.stored.lock().unwrap() = Some(key.to_bytes());
        Ok(())
    }
}

#[test]
fn the_first_run_creates_a_key_and_later_runs_keep_it() {
    let store = FakeStore::empty();
    let first = load_or_create(&store).unwrap();
    assert!(!first.replaced_unreadable);
    assert!(store.stored.lock().unwrap().is_some(), "the new key was not saved");
    let again = load_or_create(&store).unwrap();
    assert_eq!(again.key.public(), first.key.public());
    assert!(!again.replaced_unreadable);
}

#[test]
fn an_unreadable_key_is_moved_aside_and_replaced() {
    let store = FakeStore { fail_load: true, ..FakeStore::empty() };
    let replaced = load_or_create(&store).unwrap();
    assert!(replaced.replaced_unreadable, "the caller must be told the identity changed");
    assert!(*store.discarded.lock().unwrap(), "the unreadable key was not moved aside");
    assert!(store.stored.lock().unwrap().is_some(), "the new key was not saved");
}

#[test]
fn nothing_is_overwritten_when_the_unreadable_key_cannot_be_moved() {
    let store = FakeStore { fail_load: true, fail_discard: true, ..FakeStore::empty() };
    let err = load_or_create(&store).unwrap_err();
    assert!(err.to_string().contains("cannot move the file"));
    assert!(store.stored.lock().unwrap().is_none(), "a new key was saved over the unreadable one");
}

#[test]
fn a_failed_save_is_reported() {
    let store = FakeStore { fail_save: true, ..FakeStore::empty() };
    let err = load_or_create(&store).unwrap_err();
    assert!(err.to_string().contains("disk full"));
}

#[tokio::test]
async fn an_endpoint_built_with_a_stored_key_keeps_its_node_id() {
    let key = iroh::SecretKey::generate();
    let first = build_endpoint(&EndpointConfig {
        bind: Some("127.0.0.1:0".parse().unwrap()),
        secret_key: Some(key.clone()),
        ..Default::default()
    })
    .await
    .unwrap();
    let id = first.addr.id.clone();
    first.endpoint.close().await;
    let second = build_endpoint(&EndpointConfig {
        bind: Some("127.0.0.1:0".parse().unwrap()),
        secret_key: Some(key),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(second.addr.id, id);
    // 不给密钥：照旧每次一把新钥匙。
    let other = build_endpoint(&EndpointConfig {
        bind: Some("127.0.0.1:0".parse().unwrap()),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_ne!(other.addr.id, id);
}
```

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core --test keys -j 6`
Expected: 编译失败，报 `yq_core::transport::keys` 不存在、`EndpointConfig` 没有字段 `secret_key`。

- [ ] **Step 3: 实现**

- `keys.rs`：按 Interfaces 和那三条规则写。`load_or_create` 不做任何 I/O 细节，细节全在 `SecretStore` 的实现里。
- `endpoint.rs`：`EndpointConfig` 加字段（放在 `accept` 之后），文档写明默认行为不变；`build_endpoint` 里 `if let Some(key) = &cfg.secret_key { builder = builder.secret_key(key.clone()); }`，位置在 `transport_config`、`bind_addr` 之后、中继设置之前。
- `mod.rs`：`pub mod keys;`，重导出 `SecretStore`、`KeyStoreError`、`NodeKey`、`load_or_create`。

- [ ] **Step 4: 跑测试，确认通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core --test keys -j 6 && timeout 900 cargo test -p yq-core -j 6 && timeout 900 cargo test -p yq-platform-windows -p yq-bench -p yq-app-desktop -j 6 && cargo fmt --all && cargo clippy -p yq-core --all-targets -j 6 -- -D warnings`
Expected: 五个新测试通过；原有套件不受影响（`EndpointConfig { ..Default::default() }` 的构造处不用改）；无警告。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-core
git commit -m "feat(core): a node key that survives restarts, with the rules for an unreadable one"
```

---

---

### Task 7: 连接信息与接收快照的分环延迟

统计面板（设计 7.10：直连还是中继、往返时间、码率、帧率、每一环的延迟、丢包）需要两组现在还没有的数字：连接本身的（走的是哪条路径、往返时间、丢包比例），和接收管线每一环的中位数与接收码率。本任务把它们算出来放进 `ControllerSession::connection_info()` 和 `ReceiverSnapshot`；界面在 Task 11。

**Files:**
- Modify: `crates/yq-core/src/transport/controller.rs`、`crates/yq-core/src/transport/mod.rs`、`crates/yq-core/src/media/recv.rs`、`crates/yq-core/tests/receiver_pipeline.rs`
- Create: `crates/yq-core/tests/connection_info.rs`

**Interfaces:**
- Consumes: iroh 1.7.0 的 `Connection::paths() -> PathList`（`iter()`、`len()`）、`Path::{is_selected, is_ip, is_relay, rtt}`、`Connection::stats() -> ConnectionStats { sent_packets, lost_packets, .. }`（`facts-iroh.md` Q3）；计划 A 的 `FrameTrace`、`Samples`、`SNAPSHOT_TRACE_WINDOW`。
- Produces（`yq_core::transport::controller`，`mod.rs` 重导出）:
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum PathKind { Direct, Relay, Unknown }`
  - `#[derive(Clone, Copy, Debug, PartialEq)] pub struct ConnectionInfo { pub path: PathKind, pub rtt_ms: Option<f64>, pub lost_fraction: Option<f32> }`：`rtt_ms` 是所选路径的最新往返时间；`lost_fraction` 是传输层报告的"已丢包数 ÷ 已发包数"（一个包都没发过时是 `None`）
  - `ControllerSession::connection_info(&self) -> ConnectionInfo`：路径取 `paths()` 里 `is_selected()` 的那一条，没有就取第一条，一条都没有是 `Unknown`；`is_relay()` 是 `Relay`，`is_ip()` 是 `Direct`
- Produces（`yq_core::media::recv`）: `ReceiverSnapshot` 多四个字段:
  - `pub capture_to_recv_p50_ns: Option<u64>`：被控端采集完成到主控端收满，换算到同一时钟之后的中位数；时钟偏差还没估出来时是 `None`
  - `pub decode_p50_ns: Option<u64>`：`decode_done_ns − recv_done_ns` 的中位数
  - `pub render_p50_ns: Option<u64>`：`render_done_ns − submitted_ns` 的中位数（只统计有渲染确认的帧）
  - `pub decoded_bytes_per_sec: u64`：最近一个报告周期里解码成功的帧负载折算成每秒字节数
  三个中位数和玻璃到玻璃用同一个窗口（最近 `SNAPSHOT_TRACE_WINDOW` 条迹）。

- [ ] **Step 1: 写失败的测试**

`crates/yq-core/tests/connection_info.rs`:

```rust
mod common;
use common::*;
use yq_core::testutil::{connected_pair, settle_clock};
use yq_core::transport::controller::PathKind;

#[tokio::test]
async fn a_loopback_connection_is_direct_with_an_rtt() {
    let (_remote, session) = connected_pair().await;
    settle_clock(&session).await;
    let info = session.connection_info();
    assert_eq!(info.path, PathKind::Direct);
    assert!(info.rtt_ms.is_some_and(|ms| ms >= 0.0), "rtt: {:?}", info.rtt_ms);
    assert_eq!(info.lost_fraction, Some(0.0));
}
```

`crates/yq-core/tests/receiver_pipeline.rs` 加:

```rust
#[tokio::test]
async fn snapshot_carries_stage_medians_and_bitrate() {
    let (remote, session) = connected_pair().await;
    settle_clock(&session).await;
    let mut presenter = FakePresenter::default();
    presenter.render_delay = Duration::from_millis(1);
    let receiver = run_receiver(
        session,
        FakeDecoder { delay: Duration::from_millis(2) },
        presenter,
        ReceiverConfig::default(),
    )
    .unwrap();
    send(&remote, 1, true).await;
    for seq in 2..=40u64 {
        send(&remote, seq, false).await;
    }
    // 报告任务每 100 ms 刷一次快照；等到分环延迟和码率都填上为止，最多 5 秒。
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let snap = receiver.snapshot.borrow().clone();
        let ready = snap.capture_to_recv_p50_ns.is_some()
            && snap.decode_p50_ns.is_some()
            && snap.render_p50_ns.is_some()
            && snap.decoded_bytes_per_sec > 0;
        if ready {
            assert!(snap.decode_p50_ns.unwrap() >= 2_000_000, "decode: {snap:?}");
            assert!(snap.render_p50_ns.unwrap() >= 1_000_000, "render: {snap:?}");
            break;
        }
        assert!(Instant::now() < deadline, "the snapshot never filled in: {snap:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    receiver.stop();
    tokio::time::timeout(Duration::from_secs(10), receiver.join())
        .await
        .expect("the receiver did not stop")
        .unwrap();
}
```

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core --test connection_info --test receiver_pipeline -j 6`
Expected: 编译失败，报 `connection_info`、`PathKind` 不存在，`ReceiverSnapshot` 没有那四个字段。

- [ ] **Step 3: 实现**

- `controller.rs`：`PathKind`、`ConnectionInfo`、`connection_info`。往返时间取所选路径的 `rtt()`（`Duration`）换成毫秒；丢包比例取 `self.conn.stats()` 的 `lost_packets as f32 / sent_packets as f32`，`sent_packets == 0` 时是 `None`。读统计不改变任何状态，界面线程之外随便调。
- `recv.rs`：
  - `Pipeline` 加 `decoded_bytes: AtomicU64`；`decode_loop` 里 `decoded.fetch_add` 的旁边按 `frame.header.payload_len as u64` 累加。
  - `report_task` 里算玻璃到玻璃中位数的那个作用域扩成同时算三个分环中位数：各用一个 `Samples`，窗口、取法与玻璃到玻璃相同。采集到收到需要时钟偏差：`session.clock().offset_ns` 是 `Some` 时才算，值是 `recv_done_ns as i64 − capture_ns as i64 + offset`，负数按 0 计（与玻璃到玻璃的现有处理一致）。
  - `decoded_bytes_per_sec`：`report_task` 记下上一轮的 `decoded_bytes` 读数和那一轮的时刻，本轮的差值按经过的时间折算成每秒；第一轮是 0。
  - 所有构造 `ReceiverSnapshot` 的地方（测试、基准若直接构造）补上四个字段。

- [ ] **Step 4: 跑测试，确认通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core --test connection_info --test receiver_pipeline -j 6 && timeout 900 cargo test -p yq-core -j 6 && timeout 900 cargo test -p yq-platform-windows -p yq-bench -p yq-app-desktop -j 6 && cargo fmt --all && cargo clippy -p yq-core --all-targets -j 6 -- -D warnings`
Expected: 两个新测试通过；原有套件不受影响；无警告。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-core
git commit -m "feat(core): connection info (path kind, rtt, loss) and per-stage medians in the receiver snapshot"
```

---

---

### Task 8: `SendInput` 注入器与注入标记

被控端把 `InputKind` 变成真正的键鼠事件：扫描码按键、Unicode 文字、鼠标绝对位移、按键、滚轮，每个事件带一个固定的标记（`dwExtraInfo`）。这个标记还有第二个用处：主控端和被控端跑在同一台机器的同一个桌面上时（演示、开发中的自测），被控端注入的点击就落在主控窗口自己身上，被采到、再发、再注入，几毫秒一圈，成了点击风暴——光标停在工具栏上时还会反复点中"断开"这些按钮。winit 和 Slint 的事件里都读不到这个标记（`facts-slint.md` Q3），所以主控端的过滤在窗口过程那一层做：本任务给窗口提供一个过滤器，串流窗口装上它之后，带标记的输入到不了 winit，别的窗口照常收到（同机时被控的仍是这台机器，别的窗口必须收得到）。串流窗口接线是 Task 10；把注入器接进被控端是 Task 14。

本任务的两个桌面测试会真的调用 `SendInput`，默认不跑，只在桌面解锁、用户不在机器旁时由控制者跑（步骤 5）。**第二个测试是"注入标记能被窗口过程读到"这条文档行为的唯一验证**，读不到时按步骤 5 的裁定退回低级钩子方案。

**Files:**
- Modify: `Cargo.toml`（工作区 `windows` 特性表加两项）、`crates/yq-platform-windows/Cargo.toml`、`crates/yq-platform-windows/src/lib.rs`、`crates/yq-platform-windows/src/{capture_dxgi,capture_wgc}.rs`（只改三处注释的指向）
- Create: `crates/yq-platform-windows/src/input.rs`、`crates/yq-platform-windows/tests/input_inject.rs`、`crates/yq-platform-windows/tests/support/mod.rs`

**Interfaces:**
- Consumes: Task 1 的 `InputKind`、`MouseButton`；Task 3 的 `yq_core::platform::InputInjector`、`yq_core::platform::PlatformError`；`windows` 0.101.0 的 `SendInput(pinputs: &[INPUT], cbsize: i32) -> u32`、`INPUT`/`INPUT_0`/`KEYBDINPUT`/`MOUSEINPUT`、`KEYEVENTF_*`、`MOUSEEVENTF_*`、`XBUTTON1/2`、`SetWindowSubclass`/`RemoveWindowSubclass`/`DefSubclassProc`、`GetMessageExtraInfo`、低级钩子一族（`facts-windows.md` Q1、Q1g、Q2c、Q9）；`facts-slint.md` Q4（取 HWND）。
- Produces（`yq_platform_windows::input`，`lib.rs` 加 `pub mod input;`）:
  - `pub const YQ_INJECT_TAG: usize = 0x5951_4B31;`、`pub fn is_injected(extra_info: usize) -> bool`
  - `pub const INPUT_MESSAGES: [u32; 19];`：把用户的键鼠输入交给窗口的消息（键盘 8 条、鼠标 11 条）
  - `pub struct SendInputInjector`，`pub fn new() -> Self`（`Default` 同），实现 `InputInjector`
  - `pub struct InjectedInputFilter { hwnd: HWND }`，`pub fn install(hwnd: HWND) -> Result<Self, PlatformError>`：给窗口装一层子类（固定子类 id `0x5951_0002`），19 条输入消息里 `GetMessageExtraInfo()` 带标记的直接回 0，不交给窗口原来的过程；别的消息原样 `DefSubclassProc`。`Drop` 卸掉这一层。**必须在窗口所属的线程上装和卸**（`SendInputInjector` 没有这个限制）
  - `pub fn stream_hwnd(window: &slint::Window) -> Option<HWND>`：winit 还没建出窗口时是 `None`
- [ ] **Step 1: 写失败的测试**

`crates/yq-platform-windows/src/input.rs` 里的单元测试（不调 `SendInput`，只看排出来的事件）:

```rust
mod tests {
    use super::*;

    fn keyboard(input: &INPUT) -> (u16, u32, usize) {
        assert_eq!(input.r#type, INPUT_KEYBOARD);
        // SAFETY: the test only reads events it knows are keyboard events.
        let ki = unsafe { input.Anonymous.ki };
        (ki.wScan, ki.dwFlags.0, ki.dwExtraInfo)
    }

    fn mouse(input: &INPUT) -> (i32, i32, u32, u32, usize) {
        assert_eq!(input.r#type, INPUT_MOUSE);
        // SAFETY: the test only reads events it knows are mouse events.
        let mi = unsafe { input.Anonymous.mi };
        (mi.dx, mi.dy, mi.dwFlags.0, mi.mouseData, mi.dwExtraInfo)
    }

    fn plan(event: &InputKind, pressed: &mut Pressed) -> Vec<INPUT> {
        super::plan(event, pressed)
    }

    #[test]
    fn key_events_carry_the_scan_code_the_direction_and_the_tag() {
        let mut pressed = Pressed::default();
        let down = plan(&InputKind::KeyDown { scan: 0x1E, extended: false }, &mut pressed);
        assert!(pressed.keys.contains(&(0x1E, false)), "the key was not remembered as down");
        let up = plan(&InputKind::KeyUp { scan: 0x1E, extended: false }, &mut pressed);
        assert!(pressed.keys.is_empty(), "the key was not forgotten on key up");
        assert_eq!(down.len(), 1);
        assert_eq!(up.len(), 1);
        assert_eq!(keyboard(&down[0]).0, 0x1E);
        assert!(keyboard(&down[0]).1 & KEYEVENTF_SCANCODE.0 != 0);
        assert_eq!(keyboard(&down[0]).1 & KEYEVENTF_KEYUP.0, 0);
        assert!(keyboard(&up[0]).1 & KEYEVENTF_KEYUP.0 != 0);
        assert_eq!(keyboard(&down[0]).2, YQ_INJECT_TAG);
    }

    #[test]
    fn extended_keys_get_the_extended_flag() {
        let mut pressed = Pressed::default();
        let events = plan(&InputKind::KeyDown { scan: 0x1D, extended: true }, &mut pressed);
        assert!(keyboard(&events[0]).1 & KEYEVENTF_EXTENDEDKEY.0 != 0);
        assert_eq!(pressed.keys, [(0x1D, true)]);
    }

    #[test]
    fn a_click_moves_the_cursor_to_its_own_position_in_one_event() {
        let mut pressed = Pressed::default();
        let events = plan(
            &InputKind::MouseButton { button: MouseButton::Left, down: true, x: 1000, y: 60000 },
            &mut pressed,
        );
        assert_eq!(events.len(), 1);
        let (dx, dy, flags, _, tag) = mouse(&events[0]);
        assert_eq!((dx, dy), (1000, 60000));
        assert!(flags & MOUSEEVENTF_MOVE.0 != 0);
        assert!(flags & MOUSEEVENTF_ABSOLUTE.0 != 0);
        assert!(flags & MOUSEEVENTF_LEFTDOWN.0 != 0);
        assert_eq!(tag, YQ_INJECT_TAG);
        assert_eq!(pressed.buttons, 1);
    }

    #[test]
    fn side_buttons_use_the_x_flags_and_their_number() {
        let mut pressed = Pressed::default();
        let down = plan(
            &InputKind::MouseButton { button: MouseButton::X2, down: true, x: 0, y: 0 },
            &mut pressed,
        );
        let up = plan(
            &InputKind::MouseButton { button: MouseButton::X2, down: false, x: 0, y: 0 },
            &mut pressed,
        );
        let (_, _, flags, data, _) = mouse(&down[0]);
        assert!(flags & MOUSEEVENTF_XDOWN.0 != 0);
        assert_eq!(data, u32::from(XBUTTON2));
        assert!(mouse(&up[0]).2 & MOUSEEVENTF_XUP.0 != 0);
        assert_eq!(pressed.buttons, 0);
    }

    #[test]
    fn wheel_notches_are_signed_120ths_after_a_move() {
        let mut pressed = Pressed::default();
        let events = plan(&InputKind::Wheel { dx: -120, dy: -240, x: 5, y: 7 }, &mut pressed);
        assert_eq!(events.len(), 3);
        let (dx, dy, _, _, _) = mouse(&events[0]);
        assert_eq!((dx, dy), (5, 7));
        let (_, _, wheel_flags, wheel_data, _) = mouse(&events[1]);
        assert!(wheel_flags & MOUSEEVENTF_WHEEL.0 != 0);
        assert_eq!(wheel_data, (-240i32) as u32);
        let (_, _, hwheel_flags, hwheel_data, _) = mouse(&events[2]);
        assert!(hwheel_flags & MOUSEEVENTF_HWHEEL.0 != 0);
        assert_eq!(hwheel_data, (-120i32) as u32);
    }

    #[test]
    fn text_becomes_a_down_up_pair_per_utf16_unit() {
        let mut pressed = Pressed::default();
        let events = plan(&InputKind::Text("中a".into()), &mut pressed);
        assert_eq!(events.len(), 4);
        for pair in events.chunks(2) {
            let down = keyboard(&pair[0]);
            let up = keyboard(&pair[1]);
            assert_eq!(down.0, up.0);
            assert!(down.1 & KEYEVENTF_UNICODE.0 != 0);
            assert_eq!(down.1 & KEYEVENTF_KEYUP.0, 0);
            assert!(up.1 & KEYEVENTF_KEYUP.0 != 0);
        }
        assert_eq!(keyboard(&events[0]).0, '中' as u16);
        // A surrogate pair: two units, four events.
        let events = plan(&InputKind::Text("\u{1D11E}".into()), &mut pressed);
        assert_eq!(events.len(), 4);
        assert_eq!(keyboard(&events[0]).0, 0xD834);
        assert_eq!(keyboard(&events[2]).0, 0xDD1E);
        // Text changes nothing in the held-key record.
        assert!(pressed.keys.is_empty());
        assert!(plan(&InputKind::Text(String::new()), &mut pressed).is_empty());
    }

    #[test]
    fn release_all_lifts_what_is_down_and_sweeps_the_modifiers() {
        let mut pressed = Pressed::default();
        for event in [
            InputKind::KeyDown { scan: 0x1E, extended: false },
            InputKind::KeyDown { scan: 0x2A, extended: false },
            InputKind::MouseButton { button: MouseButton::Left, down: true, x: 0, y: 0 },
            InputKind::MouseButton { button: MouseButton::X1, down: true, x: 0, y: 0 },
        ] {
            plan(&event, &mut pressed);
        }
        let events = release_all_plan(&mut pressed);
        let keys: Vec<(u16, bool, bool)> = events
            .iter()
            .filter(|input| input.r#type == INPUT_KEYBOARD)
            .map(|input| {
                let (scan, flags, _) = keyboard(input);
                (
                    scan,
                    flags & KEYEVENTF_EXTENDEDKEY.0 != 0,
                    flags & KEYEVENTF_KEYUP.0 != 0,
                )
            })
            .collect();
        assert!(keys.contains(&(0x1E, false, true)), "A was not lifted: {keys:?}");
        assert!(keys.contains(&(0x2A, false, true)), "Shift was not lifted");
        assert!(keys.iter().all(|(_, _, up)| *up), "release_all sent a key down");
        // The two held keys plus the sweep over eight modifiers.
        assert_eq!(keys.len(), 2 + MODIFIER_SWEEP.len());
        let mouse_ups = events.iter().filter(|input| input.r#type == INPUT_MOUSE).count();
        assert_eq!(mouse_ups, 2);
        assert!(pressed.keys.is_empty());
        assert_eq!(pressed.buttons, 0);
        // Once more: only the sweep is left.
        assert_eq!(release_all_plan(&mut pressed).len(), MODIFIER_SWEEP.len());
    }

    #[test]
    fn a_release_all_event_lifts_what_the_stream_had_down() {
        let mut pressed = Pressed::default();
        plan(&InputKind::KeyDown { scan: 0x1E, extended: false }, &mut pressed);
        let events = plan(&InputKind::ReleaseAll, &mut pressed);
        assert_eq!(events.len(), 1 + MODIFIER_SWEEP.len());
        assert!(pressed.keys.is_empty());
    }

    #[test]
    fn the_tag_is_recognized_and_the_message_list_is_the_input_set() {
        assert!(is_injected(YQ_INJECT_TAG));
        assert!(!is_injected(0));
        assert!(!is_injected(YQ_INJECT_TAG ^ 1));
        assert_eq!(INPUT_MESSAGES.len(), 19);
        let mut sorted = INPUT_MESSAGES;
        sorted.sort_unstable();
        assert!(sorted.windows(2).all(|pair| pair[0] != pair[1]), "the message list has a duplicate");
        for msg in [
            WM_KEYDOWN,
            WM_SYSKEYDOWN,
            WM_CHAR,
            WM_MOUSEMOVE,
            WM_MOUSEWHEEL,
            WM_MOUSEHWHEEL,
            WM_XBUTTONUP,
        ] {
            assert!(INPUT_MESSAGES.contains(&msg), "{msg} is missing");
        }
        assert!(is_tagged(LPARAM(YQ_INJECT_TAG as isize)));
        assert!(!is_tagged(LPARAM(0)));
    }
}
```

`crates/yq-platform-windows/tests/support/mod.rs`（只给测试用：低级钩子把带标记的事件吞掉，不进任何窗口）:

```rust
//! Test support for the desktop tests that inject input: low-level hooks
//! that swallow every tagged event, so an injected event reaches no window
//! at all — not even the foreground program.
#![allow(dead_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, HHOOK, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, PM_REMOVE,
    PeekMessageW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL,
    WH_MOUSE_LL,
};

use yq_platform_windows::input::is_injected;

static SWALLOWED_KEYS: AtomicUsize = AtomicUsize::new(0);
static SWALLOWED_MOUSE: AtomicUsize = AtomicUsize::new(0);

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: a WH_KEYBOARD_LL hook is handed a pointer to a KBDLLHOOKSTRUCT.
    unsafe {
        if code >= 0 && is_injected((&*(lparam.0 as *const KBDLLHOOKSTRUCT)).dwExtraInfo) {
            SWALLOWED_KEYS.fetch_add(1, Ordering::SeqCst);
            return LRESULT(1);
        }
        CallNextHookEx(None, code, wparam, lparam)
    }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: a WH_MOUSE_LL hook is handed a pointer to an MSLLHOOKSTRUCT.
    unsafe {
        if code >= 0 && is_injected((&*(lparam.0 as *const MSLLHOOKSTRUCT)).dwExtraInfo) {
            SWALLOWED_MOUSE.fetch_add(1, Ordering::SeqCst);
            return LRESULT(1);
        }
        CallNextHookEx(None, code, wparam, lparam)
    }
}

/// Both low-level hooks; dropped, they are removed. The hook procedures run
/// only while the installing thread pumps messages, so a test that injects
/// must call [`pump`] afterwards.
pub struct Shield {
    keyboard: HHOOK,
    mouse: HHOOK,
}

impl Shield {
    pub fn install() -> Result<Self, String> {
        // SAFETY: both procedures are `extern "system"` and never unwind.
        unsafe {
            let keyboard = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), None, 0)
                .map_err(|e| format!("WH_KEYBOARD_LL: {e}"))?;
            let mouse = match SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), None, 0) {
                Ok(mouse) => mouse,
                Err(e) => {
                    let _ = UnhookWindowsHookEx(keyboard);
                    return Err(format!("WH_MOUSE_LL: {e}"));
                }
            };
            Ok(Self { keyboard, mouse })
        }
    }
}

impl Drop for Shield {
    fn drop(&mut self) {
        // SAFETY: both handles came from SetWindowsHookExW and are removed once.
        unsafe {
            let _ = UnhookWindowsHookEx(self.keyboard);
            let _ = UnhookWindowsHookEx(self.mouse);
        }
    }
}

/// How many events each hook has swallowed so far: (mouse, keys).
pub fn swallowed() -> (usize, usize) {
    (
        SWALLOWED_MOUSE.load(Ordering::SeqCst),
        SWALLOWED_KEYS.load(Ordering::SeqCst),
    )
}

/// Tests that inject input run one at a time: with two at once, the first
/// one's hooks would swallow the second one's events and its assertions
/// would pass over nothing.
pub fn serial() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner())
}

/// Pumps this thread's messages for `ms` milliseconds (a round every 5 ms).
pub fn pump(ms: u64) {
    let until = Instant::now() + Duration::from_millis(ms);
    let mut msg = MSG::default();
    loop {
        // SAFETY: `msg` is a valid out-pointer and this runs on the hooks' thread.
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() } {
            // SAFETY: as above; the message was just taken off this queue.
            unsafe {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        }
        if Instant::now() >= until {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
```

`crates/yq-platform-windows/tests/input_inject.rs`（会注入输入，默认不跑）:

```rust
//! The injector's desktop tests. Both call `SendInput`, so neither runs by
//! default:
//! `cargo test -p yq-platform-windows -j 6 --test input_inject -- --ignored --nocapture --test-threads 1`
//! Run them only on an unlocked desktop with the user away. The first test
//! swallows what it injects with low-level hooks before any window sees it;
//! the second one's window is the test's own topmost window, so an event the
//! filter missed still lands on that window alone. Neither injects a left,
//! right or middle click, nor a wheel notch.
mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT, SendInput,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
    GetForegroundWindow, GetSystemMetrics, HCURSOR, HICON, HWND_TOPMOST, MSG, PM_REMOVE, PeekMessageW,
    RegisterClassExW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetCursorPos,
    SetForegroundWindow, SetWindowPos, SM_CXSCREEN, SM_CYSCREEN, TranslateMessage,
    WINDOW_EX_STYLE, WNDCLASSEXW, WM_KEYDOWN, WM_KEYUP, WM_MOUSEMOVE, WM_XBUTTONDOWN, WS_POPUP,
    WS_VISIBLE,
};
use yq_core::platform::InputInjector;
use yq_core::protocol::{InputKind, MouseButton};
use yq_platform_windows::input::{InjectedInputFilter, SendInputInjector};

static SEEN_MOUSE: AtomicUsize = AtomicUsize::new(0);
static SEEN_KEYS: AtomicUsize = AtomicUsize::new(0);

unsafe extern "system" fn probe_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEMOVE | WM_XBUTTONDOWN => {
            SEEN_MOUSE.fetch_add(1, Ordering::SeqCst);
        }
        WM_KEYDOWN | WM_KEYUP => {
            SEEN_KEYS.fetch_add(1, Ordering::SeqCst);
        }
        _ => {}
    }
    // SAFETY: default processing for a window this test owns.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// A topmost empty window over the centre of the primary screen, made the
/// foreground window. Fails when it cannot take the foreground: keys go to
/// the foreground window, and the test must not inject keys into any other
/// program. The caller pumps and destroys the window on this same thread.
fn probe_window() -> Result<HWND, String> {
    let class_name: Vec<u16> = "yq_inject_probe_window"
        .encode_utf16()
        .chain(core::iter::once(0))
        .collect();
    // SAFETY: every call below is made on this thread with arguments built
    // here; the window this builds stays on this thread.
    unsafe {
        let hmodule = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: Default::default(),
            lpfnWndProc: Some(probe_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: HINSTANCE(hmodule.0),
            hIcon: HICON::default(),
            hCursor: HCURSOR::default(),
            hbrBackground: HBRUSH::default(),
            lpszMenuName: windows::core::PCWSTR::null(),
            lpszClassName: windows::core::PCWSTR(class_name.as_ptr()),
            hIconSm: HICON::default(),
        };
        if RegisterClassExW(&wc) == 0 {
            return Err(format!("RegisterClassExW: {}", GetLastError()));
        }
        let (screen_w, screen_h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let (width, height) = (400i32, 300i32);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            windows::core::PCWSTR(class_name.as_ptr()),
            windows::core::PCWSTR::null(),
            WS_POPUP | WS_VISIBLE,
            (screen_w - width) / 2,
            (screen_h - height) / 2,
            width,
            height,
            None,
            None,
            Some(HINSTANCE(hmodule.0)),
            None,
        )
        .map_err(|e| format!("CreateWindowExW: {e}"))?;
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
        .map_err(|e| format!("SetWindowPos: {e}"))?;
        let _ = SetForegroundWindow(hwnd);
        pump(200);
        if GetForegroundWindow() != hwnd {
            let _ = DestroyWindow(hwnd);
            return Err("the probe window could not become the foreground window".into());
        }
        Ok(hwnd)
    }
}

/// A pixel on the primary screen as the injector's absolute axis (0..65535
/// maps to 0..length-1).
fn axis(pixel: i32, size: i32) -> u16 {
    (f64::from(pixel) / f64::from(size - 1) * 65535.0).round().clamp(0.0, 65535.0) as u16
}

fn pump(ms: u64) {
    let until = Instant::now() + Duration::from_millis(ms);
    let mut msg = MSG::default();
    loop {
        // SAFETY: `msg` is a valid out-pointer; the probe window belongs to this thread.
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() } {
            // SAFETY: as above; the message was just taken off this queue.
            unsafe {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        }
        if Instant::now() >= until {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn cursor_pos() -> POINT {
    let mut point = POINT::default();
    // SAFETY: writes through the valid pointer given.
    unsafe { GetCursorPos(&mut point).expect("GetCursorPos") };
    point
}

/// Injected events carry the tag where the low-level hooks see it, and the
/// hooks keep them from every window.
#[test]
#[ignore = "需要桌面会话，且用户不能在操作（会注入输入）"]
fn tagged_injection_is_swallowed_and_never_reaches_a_window() {
    let _serial = support::serial();
    let shield = support::Shield::install().expect("low-level hooks");
    let mut injector = SendInputInjector::new();
    // One pair of side-button events first (harmless on any window): the
    // hooks must prove they see the tag before anything else is injected.
    for down in [true, false] {
        injector
            .inject(&InputKind::MouseButton { button: MouseButton::X1, down, x: 0, y: 0 })
            .unwrap();
    }
    support::pump(300);
    assert_eq!(
        support::swallowed(),
        (2, 0),
        "the hooks did not see the tag on the first pair; nothing else was injected"
    );
    // The tag is visible to the hooks: now the rest — a move to the primary
    // screen's top-left corner and F15 (scan 0x66), which no program uses.
    injector.inject(&InputKind::MouseMove { x: 0, y: 0 }).unwrap();
    injector.inject(&InputKind::KeyDown { scan: 0x66, extended: false }).unwrap();
    injector.inject(&InputKind::KeyUp { scan: 0x66, extended: false }).unwrap();
    support::pump(300);
    assert_eq!(support::swallowed(), (3, 2));
    drop(shield);
}

/// A window with the filter never receives tagged input; untagged input
/// still reaches it.
#[test]
#[ignore = "需要桌面会话，且用户不能在操作（会注入输入）"]
fn the_window_filter_drops_tagged_input_and_passes_untagged() {
    let _serial = support::serial();
    let saved = cursor_pos();
    {
        let hwnd = probe_window().expect("probe window");
        let filter = InjectedInputFilter::install(hwnd).expect("subclass");
        // SAFETY: two argument-only queries.
        let screen = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        let center = (axis(screen.0 / 2, screen.0), axis(screen.1 / 2, screen.1));
        let mut injector = SendInputInjector::new();
        injector.inject(&InputKind::MouseMove { x: center.0, y: center.1 }).unwrap();
        for down in [true, false] {
            injector
                .inject(&InputKind::MouseButton { button: MouseButton::X1, down, x: center.0, y: center.1 })
                .unwrap();
        }
        injector.inject(&InputKind::KeyDown { scan: 0x66, extended: false }).unwrap();
        injector.inject(&InputKind::KeyUp { scan: 0x66, extended: false }).unwrap();
        pump(400);
        assert_eq!(
            SEEN_MOUSE.load(Ordering::SeqCst),
            0,
            "tagged mouse input reached the filtered window"
        );
        assert_eq!(
            SEEN_KEYS.load(Ordering::SeqCst),
            0,
            "tagged key input reached the filtered window"
        );
        // The injection did happen: the cursor sits at the window's centre.
        let now = cursor_pos();
        assert!(
            (now.x - screen.0 / 2).abs() <= 2 && (now.y - screen.1 / 2).abs() <= 2,
            "the cursor is at {}, {} instead of {}, {}",
            now.x,
            now.y,
            screen.0 / 2,
            screen.1 / 2
        );
        // The control: an untagged one-pixel move (built by hand; the
        // injector always tags) must reach the window.
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 1,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        // SAFETY: one `INPUT` of the type's own size.
        assert_eq!(unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) }, 1);
        pump(300);
        assert!(
            SEEN_MOUSE.load(Ordering::SeqCst) >= 1,
            "untagged input did not reach the window: the filter is eating everything"
        );
        drop(filter);
        // SAFETY: the probe window belongs to this thread; two integers.
        unsafe {
            let _ = DestroyWindow(hwnd);
            let _ = SetCursorPos(saved.x, saved.y);
        }
    }
}
```

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-platform-windows -j 6 --lib input`
Expected: 编译失败，报 `input` 模块不存在。

- [ ] **Step 3: 实现**

上面的测试代码和下面的实现都在仓库外的草稿工程里编译并跑过（9 个单元测试通过，clippy `-D warnings` 零警告；`facts-windows.md` Q9）。`crates/yq-platform-windows/src/input.rs` 的实现部分:

```rust
use std::mem::size_of;

use windows::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE, MOUSE_EVENT_FLAGS,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, SendInput,
    VIRTUAL_KEY,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageExtraInfo, WM_CHAR, WM_DEADCHAR, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SYSCHAR, WM_SYSDEADCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN,
    WM_XBUTTONUP, XBUTTON1, XBUTTON2,
};

use yq_core::platform::InputInjector;
use yq_core::platform::PlatformError;
use yq_core::protocol::{InputKind, MouseButton};

/// Every event YQdesk injects carries this value in `dwExtraInfo`.
pub const YQ_INJECT_TAG: usize = 0x5951_4B31;

/// The subclass id the window filter installs under.
const FILTER_SUBCLASS_ID: usize = 0x5951_0002;

/// Events per `SendInput` call.
const SEND_CHUNK: usize = 32;

/// The eight modifier keys `release_all` lifts whether or not it remembers
/// them as down: (scan code, extended).
const MODIFIER_SWEEP: [(u16, bool); 8] = [
    (0x1D, false), // left ctrl
    (0x1D, true),  // right ctrl
    (0x2A, false), // left shift
    (0x36, false), // right shift
    (0x38, false), // left alt
    (0x38, true),  // right alt
    (0x5B, true),  // left windows
    (0x5C, true),  // right windows
];

/// The messages that hand a window its user input: eight keyboard, eleven
/// mouse.
pub const INPUT_MESSAGES: [u32; 19] = [
    WM_KEYDOWN,
    WM_KEYUP,
    WM_SYSKEYDOWN,
    WM_SYSKEYUP,
    WM_CHAR,
    WM_SYSCHAR,
    WM_DEADCHAR,
    WM_SYSDEADCHAR,
    WM_MOUSEMOVE,
    WM_LBUTTONDOWN,
    WM_LBUTTONUP,
    WM_RBUTTONDOWN,
    WM_RBUTTONUP,
    WM_MBUTTONDOWN,
    WM_MBUTTONUP,
    WM_XBUTTONDOWN,
    WM_XBUTTONUP,
    WM_MOUSEWHEEL,
    WM_MOUSEHWHEEL,
];

pub fn is_injected(extra_info: usize) -> bool {
    extra_info == YQ_INJECT_TAG
}

pub fn is_input_message(msg: u32) -> bool {
    INPUT_MESSAGES.contains(&msg)
}

/// What the injector remembers as held down.
#[derive(Default)]
struct Pressed {
    /// Keys held, in press order: (scan code, extended).
    keys: Vec<(u16, bool)>,
    /// One bit per `MouseButton` value.
    buttons: u8,
}

fn key_event(scan: u16, extended: bool, up: bool) -> INPUT {
    let mut flags = KEYEVENTF_SCANCODE;
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: YQ_INJECT_TAG,
            },
        },
    }
}

fn unicode_event(unit: u16, up: bool) -> INPUT {
    let flags = if up {
        KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
    } else {
        KEYEVENTF_UNICODE
    };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: unit,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: YQ_INJECT_TAG,
            },
        },
    }
}

fn mouse_event(x: u16, y: u16, flags: MOUSE_EVENT_FLAGS, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: i32::from(x),
                dy: i32::from(y),
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: YQ_INJECT_TAG,
            },
        },
    }
}

fn button_event(button: MouseButton, down: bool) -> INPUT {
    let (flag, data) = match (button, down) {
        (MouseButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
        (MouseButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
        (MouseButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
        (MouseButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
        (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        (MouseButton::X1, true) => (MOUSEEVENTF_XDOWN, u32::from(XBUTTON1)),
        (MouseButton::X1, false) => (MOUSEEVENTF_XUP, u32::from(XBUTTON1)),
        (MouseButton::X2, true) => (MOUSEEVENTF_XDOWN, u32::from(XBUTTON2)),
        (MouseButton::X2, false) => (MOUSEEVENTF_XUP, u32::from(XBUTTON2)),
    };
    mouse_event(0, 0, flag, data)
}

/// The events one input event turns into, and what it changes in `pressed`.
fn plan(event: &InputKind, pressed: &mut Pressed) -> Vec<INPUT> {
    match event {
        InputKind::KeyDown { scan, extended } => {
            let key = (*scan, *extended);
            if !pressed.keys.contains(&key) {
                pressed.keys.push(key);
            }
            vec![key_event(*scan, *extended, false)]
        }
        InputKind::KeyUp { scan, extended } => {
            pressed.keys.retain(|key| *key != (*scan, *extended));
            vec![key_event(*scan, *extended, true)]
        }
        InputKind::MouseMove { x, y } => {
            vec![mouse_event(*x, *y, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE, 0)]
        }
        InputKind::MouseButton { button, down, x, y } => {
            let bit = 1u8 << (*button as u8);
            if *down {
                pressed.buttons |= bit;
            } else {
                pressed.buttons &= !bit;
            }
            let (flag, data) = match (*button, *down) {
                (MouseButton::X1, true) => (MOUSEEVENTF_XDOWN, u32::from(XBUTTON1)),
                (MouseButton::X1, false) => (MOUSEEVENTF_XUP, u32::from(XBUTTON1)),
                (MouseButton::X2, true) => (MOUSEEVENTF_XDOWN, u32::from(XBUTTON2)),
                (MouseButton::X2, false) => (MOUSEEVENTF_XUP, u32::from(XBUTTON2)),
                (MouseButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
                (MouseButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
                (MouseButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
                (MouseButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
                (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
                (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            };
            vec![mouse_event(*x, *y, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | flag, data)]
        }
        InputKind::Wheel { dx, dy, x, y } => {
            let mut out = vec![mouse_event(*x, *y, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE, 0)];
            if *dy != 0 {
                out.push(mouse_event(*x, *y, MOUSEEVENTF_WHEEL, i32::from(*dy) as u32));
            }
            if *dx != 0 {
                out.push(mouse_event(*x, *y, MOUSEEVENTF_HWHEEL, i32::from(*dx) as u32));
            }
            out
        }
        InputKind::Text(text) => text
            .encode_utf16()
            .flat_map(|unit| [unicode_event(unit, false), unicode_event(unit, true)])
            .collect(),
        InputKind::ReleaseAll => release_all_plan(pressed),
    }
}

/// Lifts every key and button remembered as down, then sweeps the eight
/// modifier keys, and forgets everything.
fn release_all_plan(pressed: &mut Pressed) -> Vec<INPUT> {
    let mut out: Vec<INPUT> = pressed
        .keys
        .drain(..)
        .map(|(scan, extended)| key_event(scan, extended, true))
        .collect();
    for button in [
        MouseButton::Left,
        MouseButton::Right,
        MouseButton::Middle,
        MouseButton::X1,
        MouseButton::X2,
    ] {
        let bit = 1u8 << (button as u8);
        if pressed.buttons & bit != 0 {
            out.push(button_event(button, false));
        }
    }
    pressed.buttons = 0;
    out.extend(
        MODIFIER_SWEEP
            .iter()
            .map(|(scan, extended)| key_event(*scan, *extended, true)),
    );
    out
}

fn send_all(inputs: &[INPUT]) -> Result<(), PlatformError> {
    for chunk in inputs.chunks(SEND_CHUNK) {
        // SAFETY: the slice is made of `INPUT` values built above and the
        // size is the type's own.
        let inserted = unsafe { SendInput(chunk, size_of::<INPUT>() as i32) };
        if usize::try_from(inserted).unwrap_or(usize::MAX) != chunk.len() {
            return Err(PlatformError::Other(format!(
                "SendInput 只插入了 {inserted}/{} 个事件",
                chunk.len()
            )));
        }
    }
    Ok(())
}

/// Turns `InputKind` values into real keyboard and mouse input.
pub struct SendInputInjector {
    pressed: Pressed,
}

impl Default for SendInputInjector {
    fn default() -> Self {
        Self::new()
    }
}

impl SendInputInjector {
    pub fn new() -> Self {
        Self {
            pressed: Pressed::default(),
        }
    }
}

impl InputInjector for SendInputInjector {
    fn inject(&mut self, event: &InputKind) -> Result<(), PlatformError> {
        let inputs = plan(event, &mut self.pressed);
        send_all(&inputs)
    }

    fn release_all(&mut self) -> Result<(), PlatformError> {
        let inputs = release_all_plan(&mut self.pressed);
        send_all(&inputs)
    }
}

fn is_tagged(extra_info: LPARAM) -> bool {
    extra_info.0 as usize == YQ_INJECT_TAG
}

unsafe extern "system" fn filter_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid_subclass: usize,
    _ref_data: usize,
) -> LRESULT {
    // SAFETY: two argument-only calls of the APIs this proc exists to join.
    unsafe {
        if is_input_message(msg) && is_tagged(GetMessageExtraInfo()) {
            return LRESULT(0);
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

/// Keeps a window from receiving input that YQdesk injected.
pub struct InjectedInputFilter {
    hwnd: HWND,
}

impl InjectedInputFilter {
    /// Installs the filter on `hwnd`. Call it on the window's own thread.
    pub fn install(hwnd: HWND) -> Result<Self, PlatformError> {
        // SAFETY: the caller runs this on the window's thread and passes a
        // live window it owns.
        let installed = unsafe { SetWindowSubclass(hwnd, Some(filter_proc), FILTER_SUBCLASS_ID, 0) };
        if !installed.as_bool() {
            // SAFETY: a thread-local read of the last error.
            return Err(PlatformError::Other(format!(
                "SetWindowSubclass 失败（{}）",
                unsafe { GetLastError() }
            )));
        }
        Ok(Self { hwnd })
    }
}

impl Drop for InjectedInputFilter {
    fn drop(&mut self) {
        // SAFETY: dropped on the window's thread while the window lives.
        let _ = unsafe { RemoveWindowSubclass(self.hwnd, Some(filter_proc), FILTER_SUBCLASS_ID) };
    }
}

/// The stream window's `HWND`, once winit has created the window.
pub fn stream_hwnd(window: &slint::Window) -> Option<HWND> {
    use slint::winit_030::WinitWindowAccessor;
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    window
        .with_winit_window(|winit_window: &slint::winit_030::winit::window::Window| {
            let handle = winit_window.window_handle().ok()?;
            match handle.as_raw() {
                RawWindowHandle::Win32(h) => {
                    Some(HWND(h.hwnd.get() as *mut core::ffi::c_void))
                }
                _ => None,
            }
        })
        .flatten()
}
```

- 实现之上补模块文档，写清五件事：
  1. 注入方式对照表（每种 `InputKind` 排出什么）。
  2. `release_all` 的清扫：先抬记录里按着的键和鼠标键，再**一律**扫一遍八个修饰键——抬起一个没按下的键没有副作用，而注入器中途重建后它的记录是空的，这一遍扫保证远端不留按住的键。
  3. UIPI：前台是提权的窗口（UAC、管理员程序）时 `SendInput` 插不进去，`inject` 报错；这是已知限制（设计 3.1：要系统服务才进得去），调用方只计数。
  4. **绝对坐标映射到主显示器**（`MOUSEEVENTF_ABSOLUTE`，不带 `MOUSEEVENTF_VIRTUALDESK`）。被控端采集的不是主显示器时落点不保证；多显示器是第 2 步的工作，结果文档的未验证项里记一条。
  5. 过滤器的用途、线程要求，以及它只认标记：别的远程桌面软件注入的事件不在这个标记上，照常进窗口。
- 工作区根 `Cargo.toml`：`windows` 特性表加 `Win32_UI_Input_KeyboardAndMouse`（`SendInput` 和 `INPUT` 一族）、`Win32_UI_Shell`（`SetWindowSubclass`）。表里已有 `Win32_UI_WindowsAndMessaging`，`GetMessageExtraInfo`、低级钩子、`XBUTTON1/2` 和窗口消息的常量都在它里面。`Cargo.lock` 不变。
- `crates/yq-platform-windows/Cargo.toml`：`windows` 的特性列表同样加这两项，各写一句注释说明给谁用。
- `capture_dxgi.rs`、`capture_wgc.rs`：三处注释里的 `Plan B's multi-display work` 改成 `Step 2's multi-display work`（设计文档第 8 节把多显示器放在第 2 步，计划 B 不做；留着它，下一个读者会照着来找）。

- [ ] **Step 4: 跑测试，确认通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-platform-windows -j 6 && cargo test -p yq-platform-windows -j 6 --test input_inject --no-run && cargo fmt --all && cargo clippy -p yq-platform-windows --all-targets -j 6 -- -D warnings`
Expected: 九个新单元测试通过；两个桌面测试只编译；原有套件不受影响；无警告。

- [ ] **Step 5: 桌面测试（控制者在解锁的桌面上、用户不在场时跑）**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 300 cargo test -p yq-platform-windows -j 6 --test input_inject -- --ignored --nocapture --test-threads 1`
Expected: 两个测试通过。两个测试都不注入左键、右键、中键，也不发滚轮；第二个测试会把光标移到屏幕中央再放回原处，并要求它自己的窗口成为前台窗口（拿不到前台就直接失败，不注入任何按键）。

不过时按这条裁定处理，不许带着不过的测试往下走，记进账本：

- **第二个测试不过**（带标记的输入进了装了过滤器的窗口）：`GetMessageExtraInfo` 在窗口过程里读不到注入标记。主控端的过滤器改为低级钩子（和本任务测试里的一样，装在界面线程上，只吞带标记的事件）。代价要写明白：钩子是全局的，同机运行时被控端注入的事件到不了这台机器的任何窗口——**同机运行只能看、不能控**。Task 10 按裁定实现，Global Constraints 的"注入标记"一条相应改写。
- **第一个测试不过**（钩子看不到标记，断言在第一对侧键事件上就停了）：低级钩子这条验证路径作废，桌面测试改成只发位移（靠 `GetCursorPos` 证明注入发生了），注入器本身不受影响。

- [ ] **Step 6: Commit**

```bash
git add Cargo.toml crates/yq-platform-windows
git commit -m "feat(platform): a SendInput injector tagged so a controller can recognise its own input"
```

---

---

### Task 9: Windows 剪贴板与 DPAPI 私钥文件

Task 5 的 `Clipboard` 和 Task 6 的 `SecretStore` 在 Windows 上的实现：剪贴板只管文字（`CF_UNICODETEXT`）和序列号；节点私钥用 DPAPI（绑定当前 Windows 用户）保护后存进数据目录的一个文件，读不出来时由 Task 6 的规则决定换新。顺带把一条 windows 0.101 的坑写进代码：`GlobalUnlock` 和 `GlobalFree` 在**成功**时都返回 code 为 0 的 `Err`（`facts-windows.md` Q10），结果一律不看——计划 A 的"复制"按钮就是因为看了它而每次都报失败（已在 `4af1eb0` 修掉；本任务的剪贴板桌面测试是那条真实路径的验证）。应用里复制票据改用这里的实现是 Task 14。

**Files:**
- Modify: `Cargo.toml`、`Cargo.lock`（工作区 `windows` 特性表加三项；平台 crate 多两个依赖）、`crates/yq-platform-windows/Cargo.toml`、`crates/yq-platform-windows/src/lib.rs`
- Create: `crates/yq-platform-windows/src/clipboard.rs`、`crates/yq-platform-windows/src/dpapi.rs`、`crates/yq-platform-windows/tests/clipboard.rs`

**Interfaces:**
- Consumes: Task 5 的 `yq_core::platform::Clipboard`、`PlatformError`；Task 6 的 `yq_core::transport::keys::{SecretStore, KeyStoreError}`；`windows` 0.101.0 的 `OpenClipboard`/`CloseClipboard`/`EmptyClipboard`/`GetClipboardData`/`SetClipboardData`/`IsClipboardFormatAvailable`/`GetClipboardSequenceNumber`、`CF_UNICODETEXT`、`GlobalAlloc`/`GlobalLock`/`GlobalSize`/`GlobalUnlock`/`GlobalFree`、`CryptProtectData`/`CryptUnprotectData`/`CRYPT_INTEGER_BLOB`/`CRYPTPROTECT_UI_FORBIDDEN`、`LocalFree`（`facts-windows.md` Q3、Q4、Q10）；`iroh::SecretKey::{from_bytes, to_bytes, generate, public}`。
- Produces（`lib.rs` 加 `pub mod clipboard;`、`pub mod dpapi;`）:
  - `yq_platform_windows::clipboard::WinClipboard`（单元结构，`pub fn new() -> Self`，`Clone + Copy + Debug + Default`），实现 `Clipboard`：`sequence` 是系统序列号；`text` 在剪贴板里没有 `CF_UNICODETEXT` 时回 `Ok(None)`，读到空串也回 `Ok(None)`；`set_text` 先 `OpenClipboard`（别的程序占着时每 5 ms 重试，最多 5 次），再分配、`EmptyClipboard`、`SetClipboardData`。剪贴板被别的程序占着打不开是唯一会拖时间的情况，上限 25 ms
  - `yq_platform_windows::dpapi::DpapiFileStore`，`pub fn new(path: PathBuf) -> Self`，实现 `SecretStore`。文件是 8 字节魔数 `YQKEY1\0\0` 加 DPAPI 密文：`load` 遇到文件不存在回 `Ok(None)`，别的读错误、魔数不对、解不开、长度不是 32 字节都报错；`save` 先写同目录的 `<名字>.tmp`（写入并 `sync_all`），再改名覆盖目标，磁盘上的文件永远是完整的一份；`discard` 不删，把文件改名成 `<名字>.unreadable-<Unix 毫秒>`，改不动就报错
- [ ] **Step 1: 写失败的测试**

`crates/yq-platform-windows/src/clipboard.rs` 里的单元测试（不碰系统剪贴板，只测分配和读取两步）:

```rust
mod tests {
    use super::*;

    /// The clipboard is not touched: this only checks the two helpers that
    /// read a block's text and copy text into one.
    #[test]
    fn a_locked_block_reads_back_as_text_and_stops_at_the_nul() {
        let handle = alloc_text("你好 yqdesk").unwrap();
        // SAFETY: the block was made by `alloc_text` and is unlocked here.
        unsafe {
            let pointer = GlobalLock(handle);
            assert!(!pointer.is_null());
            let text = locked_text(pointer.cast::<u16>(), GlobalSize(handle));
            let _ = GlobalUnlock(handle);
            let _ = GlobalFree(Some(handle));
            assert_eq!(text.as_deref(), Some("你好 yqdesk"));
        }
    }

    #[test]
    fn an_empty_block_reads_as_no_text() {
        let handle = alloc_text("").unwrap();
        // SAFETY: as above.
        unsafe {
            let pointer = GlobalLock(handle);
            let text = locked_text(pointer.cast::<u16>(), GlobalSize(handle));
            let _ = GlobalUnlock(handle);
            let _ = GlobalFree(Some(handle));
            assert_eq!(text, None);
        }
    }

    /// `alloc_text` must not treat the unlock that brings the lock count to
    /// zero as an error: that was the copy button's old bug. (`GlobalFree` is
    /// the same story in windows 0.101: on success it answers `Err` with code
    /// 0, so its result is never consulted.)
    #[test]
    fn alloc_text_succeeds_although_global_unlock_reports_an_error() {
        let handle = alloc_text("copied").unwrap();
        // SAFETY: the block came from `alloc_text`; the result is ignored on
        // purpose (see the test's doc).
        let _ = unsafe { GlobalFree(Some(handle)) };
    }
}
```

`crates/yq-platform-windows/src/dpapi.rs` 里的单元测试（DPAPI 往返、临时目录；默认就跑）:

```rust
mod tests {
    use super::*;

    fn store(name: &str) -> (tempfile::TempDir, DpapiFileStore, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        let store = DpapiFileStore::new(path.clone());
        (dir, store, path)
    }

    #[test]
    fn a_key_survives_save_and_load() {
        let (_dir, store, path) = store("node.key");
        let key = SecretKey::generate();
        store.save(&key).unwrap();
        let loaded = store.load().unwrap().expect("the key was not saved");
        assert_eq!(loaded.public(), key.public());
        assert!(path.is_file());
        // Nothing is left behind from the write.
        let entries: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, ["node.key"]);
    }

    #[test]
    fn a_missing_file_means_no_key_and_discard_is_harmless() {
        let (_dir, store, _) = store("node.key");
        assert!(store.load().unwrap().is_none());
        store.discard().unwrap();
        assert!(store.load().unwrap().is_none());
    }

    #[test]
    fn the_saved_file_holds_no_plaintext_key() {
        let (_dir, store, path) = store("node.key");
        let key = SecretKey::generate();
        store.save(&key).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.starts_with(MAGIC));
        assert!(
            !bytes
                .windows(KEY_LEN)
                .any(|window| window == key.to_bytes())
        );
    }

    #[test]
    fn a_truncated_file_is_unreadable_not_empty() {
        let (_dir, store, path) = store("node.key");
        store.save(&SecretKey::generate()).unwrap();
        let whole = std::fs::read(&path).unwrap();
        std::fs::write(&path, &whole[..whole.len() / 2]).unwrap();
        let error = store.load().unwrap_err();
        assert!(error.to_string().contains("DPAPI"), "{error}");
        // A file without the magic is refused without going near DPAPI.
        std::fs::write(
            &path,
            b"not a key file at all, much longer than eight bytes",
        )
        .unwrap();
        let error = store.load().unwrap_err();
        assert!(
            error.to_string().contains("不是 YQdesk 的密钥文件"),
            "{error}"
        );
        // Six bytes is shorter than the magic.
        std::fs::write(&path, b"YQKEY1").unwrap();
        assert!(store.load().is_err());
    }

    #[test]
    fn discard_moves_an_unreadable_file_aside_instead_of_deleting_it() {
        let (_dir, store, path) = store("node.key");
        std::fs::write(&path, b"YQKEY1\0\0broken blob").unwrap();
        assert!(store.load().is_err());
        store.discard().unwrap();
        assert!(
            store.load().unwrap().is_none(),
            "the store still hands out a key"
        );
        let entries: Vec<String> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert!(
            entries[0].starts_with("node.key.unreadable-"),
            "{entries:?}"
        );
        let moved = path.parent().unwrap().join(&entries[0]);
        assert_eq!(std::fs::read(&moved).unwrap(), b"YQKEY1\0\0broken blob");
    }

    #[test]
    fn discard_reports_a_file_it_cannot_move() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let (_dir, store, path) = store("node.key");
        store.save(&SecretKey::generate()).unwrap();
        // A handle that shares nothing: the file cannot be renamed under it.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        assert!(
            store.discard().is_err(),
            "discard moved a file it must not touch"
        );
        assert!(path.is_file());
        drop(held);
        store.discard().unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn save_replaces_an_older_key() {
        let (_dir, store, _) = store("node.key");
        store.save(&SecretKey::generate()).unwrap();
        let second = SecretKey::generate();
        store.save(&second).unwrap();
        assert_eq!(store.load().unwrap().unwrap().public(), second.public());
    }

    #[test]
    fn a_read_error_other_than_missing_is_reported() {
        // A directory where the file should be: reading it is not "missing".
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("node.key");
        std::fs::create_dir(&path).unwrap();
        let store = DpapiFileStore::new(path);
        assert!(store.load().is_err());
    }
}
```

`crates/yq-platform-windows/tests/clipboard.rs`（会改写系统剪贴板，默认不跑）:

```rust
//! The Windows clipboard test. It replaces the clipboard's content and, at
//! the end, puts back only the text that was there before — an image or a
//! file list that was on the clipboard is gone afterwards. So it never runs
//! by default:
//! `cargo test -p yq-platform-windows -j 6 --test clipboard -- --ignored --nocapture`
//! Run it only on an unlocked desktop with the user away.
use yq_core::platform::Clipboard;
use yq_platform_windows::clipboard::WinClipboard;

#[test]
#[ignore = "会改写系统剪贴板"]
fn text_written_by_one_handle_is_read_by_another_and_bumps_the_sequence() {
    let writer = WinClipboard::new();
    let reader = WinClipboard::new();
    let before = reader.sequence().unwrap();
    let previous = reader.text().unwrap();
    let marker = format!("YQdesk 剪贴板测试 {}", std::process::id());
    writer.set_text(&marker).unwrap();
    assert_ne!(
        reader.sequence().unwrap(),
        before,
        "the sequence number did not change"
    );
    assert_eq!(reader.text().unwrap().as_deref(), Some(marker.as_str()));
    if let Some(text) = previous {
        writer.set_text(&text).unwrap();
    }
}
```

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-platform-windows -j 6 --lib`
Expected: 编译失败，报 `clipboard`、`dpapi` 模块不存在。

- [ ] **Step 3: 实现**

两段实现都在草稿工程里编译并跑过（11 个单元测试通过，clippy `-D warnings` 零警告）。`crates/yq-platform-windows/src/clipboard.rs`:

```rust
use std::mem::size_of;
use std::thread::sleep;
use std::time::Duration;

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::CF_UNICODETEXT;

use yq_core::platform::Clipboard;
use yq_core::platform::PlatformError;

/// How many times the clipboard is tried while another program holds it open,
/// and how long between tries (25 ms in total, on a tokio worker thread).
const OPEN_ATTEMPTS: usize = 5;
const OPEN_RETRY: Duration = Duration::from_millis(5);

/// The system clipboard: text only (`CF_UNICODETEXT`).
#[derive(Clone, Copy, Debug, Default)]
pub struct WinClipboard;

impl WinClipboard {
    pub fn new() -> Self {
        Self
    }
}

/// A clipboard opened by this thread, closed on every path.
struct ClipboardOpen;

impl Drop for ClipboardOpen {
    fn drop(&mut self) {
        // SAFETY: pairs with the `OpenClipboard` that built this value.
        let _ = unsafe { CloseClipboard() };
    }
}

fn open_clipboard() -> Result<ClipboardOpen, PlatformError> {
    let mut last = None;
    for attempt in 1..=OPEN_ATTEMPTS {
        // SAFETY: no arguments.
        match unsafe { OpenClipboard(None) } {
            Ok(()) => return Ok(ClipboardOpen),
            Err(error) => {
                last = Some(error);
                if attempt < OPEN_ATTEMPTS {
                    sleep(OPEN_RETRY);
                }
            }
        }
    }
    Err(PlatformError::Other(format!(
        "剪贴板被别的程序占用（试了 {OPEN_ATTEMPTS} 次）：{}",
        last.unwrap()
    )))
}

/// Reads the NUL-terminated UTF-16 text in a locked block of `bytes` bytes.
fn locked_text(units: *const u16, bytes: usize) -> Option<String> {
    let capacity = bytes / size_of::<u16>();
    let mut len = 0usize;
    // SAFETY: every index is inside the `capacity` units the block holds.
    while len < capacity && unsafe { *units.add(len) } != 0 {
        len += 1;
    }
    if len == 0 {
        return None;
    }
    // SAFETY: the first `len` units were just read.
    Some(String::from_utf16_lossy(unsafe {
        std::slice::from_raw_parts(units, len)
    }))
}

/// Copies `text` into a new movable global block, NUL-terminated.
fn alloc_text(text: &str) -> Result<HGLOBAL, PlatformError> {
    let utf16: Vec<u16> = text.encode_utf16().chain(core::iter::once(0)).collect();
    let bytes = utf16.len() * size_of::<u16>();
    // SAFETY: the block is allocated, locked, filled and unlocked right here.
    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE, bytes)
            .map_err(|error| PlatformError::Other(format!("GlobalAlloc：{error}")))?;
        let pointer = GlobalLock(handle);
        if pointer.is_null() {
            let _ = GlobalFree(Some(handle));
            return Err(PlatformError::Other("GlobalLock 失败".into()));
        }
        pointer
            .cast::<u16>()
            .copy_from_nonoverlapping(utf16.as_ptr(), utf16.len());
        // The return value only says whether anything else still holds a
        // lock: when the count reaches zero (the normal case) it is FALSE with
        // NO_ERROR, which windows-rs wraps as an `Err` whose code is 0.
        let _ = GlobalUnlock(handle);
        Ok(handle)
    }
}

impl Clipboard for WinClipboard {
    fn sequence(&self) -> Result<u64, PlatformError> {
        // SAFETY: no arguments; never fails.
        Ok(u64::from(unsafe { GetClipboardSequenceNumber() }))
    }

    fn text(&self) -> Result<Option<String>, PlatformError> {
        // SAFETY: one argument-only query.
        if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32) }.is_err() {
            return Ok(None);
        }
        let _open = open_clipboard()?;
        // SAFETY: the clipboard is open on this thread for this block.
        unsafe {
            let data = GetClipboardData(CF_UNICODETEXT.0 as u32)
                .map_err(|error| PlatformError::Other(format!("GetClipboardData：{error}")))?;
            let handle = HGLOBAL(data.0);
            let pointer = GlobalLock(handle);
            if pointer.is_null() {
                return Err(PlatformError::Other("GlobalLock 失败".into()));
            }
            let text = locked_text(pointer.cast::<u16>(), GlobalSize(handle));
            let _ = GlobalUnlock(handle);
            Ok(text)
        }
    }

    fn set_text(&self, text: &str) -> Result<(), PlatformError> {
        let _open = open_clipboard()?;
        let handle = alloc_text(text)?;
        // SAFETY: the clipboard is open on this thread; once handed over, the
        // system owns the block.
        unsafe {
            EmptyClipboard()
                .map_err(|error| PlatformError::Other(format!("EmptyClipboard：{error}")))?;
            match SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(handle.0))) {
                Ok(_) => Ok(()),
                Err(error) => {
                    let _ = GlobalFree(Some(handle));
                    Err(PlatformError::Other(format!("SetClipboardData：{error}")))
                }
            }
        }
    }
}
```

`crates/yq-platform-windows/src/dpapi.rs`:

```rust
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use iroh::SecretKey;
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::core::{PCWSTR, PWSTR, w};

use yq_core::transport::keys::{KeyStoreError, SecretStore};

/// The first eight bytes of a key file: `YQKEY1` and two zero bytes.
const MAGIC: &[u8; 8] = b"YQKEY1\0\0";

const KEY_LEN: usize = 32;

/// The description DPAPI stores with the blob (not a secret).
const DESCRIPTION: PCWSTR = w!("YQdesk node key");

/// A node key in one file, protected for the current Windows user with DPAPI.
pub struct DpapiFileStore {
    path: PathBuf,
}

impl DpapiFileStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl SecretStore for DpapiFileStore {
    fn load(&self) -> Result<Option<SecretKey>, KeyStoreError> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(KeyStoreError(format!("读取 {}：{e}", self.path.display()))),
        };
        let blob = bytes.strip_prefix(MAGIC).ok_or_else(|| {
            KeyStoreError(format!("{} 不是 YQdesk 的密钥文件", self.path.display()))
        })?;
        let plain: [u8; KEY_LEN] = unprotect(blob)?.as_slice().try_into().map_err(|_| {
            KeyStoreError(format!(
                "{} 里的密钥不是 {KEY_LEN} 字节",
                self.path.display()
            ))
        })?;
        Ok(Some(SecretKey::from_bytes(&plain)))
    }

    fn discard(&self) -> Result<(), KeyStoreError> {
        if !self.path.exists() {
            return Ok(());
        }
        let name = self
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "node.key".to_string());
        let aside = self
            .path
            .with_file_name(format!("{name}.unreadable-{}", unix_ms_now()));
        std::fs::rename(&self.path, &aside)
            .map_err(|e| KeyStoreError(format!("挪不开 {}：{e}", self.path.display())))
    }

    fn save(&self, key: &SecretKey) -> Result<(), KeyStoreError> {
        let blob = protect(&key.to_bytes())?;
        let mut bytes = Vec::with_capacity(MAGIC.len() + blob.len());
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&blob);
        write_replaced(&self.path, &bytes)
    }
}

/// Writes `bytes` to `path` through a sibling `.tmp` file: write, flush to
/// disk, then rename over the target, so the file on disk is always a whole
/// older or a whole newer version.
fn write_replaced(path: &Path, bytes: &[u8]) -> Result<(), KeyStoreError> {
    let mut tmp_name = path.as_os_str().to_os_string();
    tmp_name.push(".tmp");
    let tmp = PathBuf::from(tmp_name);
    let failed = |what: &str, e: std::io::Error| {
        let _ = std::fs::remove_file(&tmp);
        KeyStoreError(format!("{what} {}：{e}", tmp.display()))
    };
    let mut file = std::fs::File::create(&tmp).map_err(|e| failed("创建", e))?;
    std::io::Write::write_all(&mut file, bytes).map_err(|e| failed("写入", e))?;
    file.sync_all().map_err(|e| failed("刷盘", e))?;
    drop(file);
    std::fs::rename(&tmp, path).map_err(|e| {
        KeyStoreError(format!(
            "把 {} 改名为 {}：{e}",
            tmp.display(),
            path.display()
        ))
    })
}

/// Wraps `plain` for the current user; the blob is bound to this Windows
/// account on this machine.
fn protect(plain: &[u8]) -> Result<Vec<u8>, KeyStoreError> {
    let input = as_blob(plain);
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: `input` points at `plain` for the call; `output` is a valid
    // out-pointer whose buffer is released in `take_blob`.
    unsafe {
        CryptProtectData(
            &input,
            DESCRIPTION,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    }
    .map_err(|e| KeyStoreError(format!("DPAPI 保护失败：{e}")))?;
    take_blob(output)
}

/// Unwraps a blob `protect` made.
fn unprotect(blob: &[u8]) -> Result<Vec<u8>, KeyStoreError> {
    let input = as_blob(blob);
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let mut description = PWSTR::null();
    // SAFETY: as in `protect`; the description string is released when set.
    unsafe {
        CryptUnprotectData(
            &input,
            Some(&mut description),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    }
    .map_err(|e| {
        KeyStoreError(format!(
            "DPAPI 解不开这个文件（换了 Windows 用户或机器，或文件损坏）：{e}"
        ))
    })?;
    if !description.is_null() {
        // SAFETY: DPAPI allocated the string with LocalAlloc.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(description.0.cast())));
        }
    }
    take_blob(output)
}

/// A `CRYPT_INTEGER_BLOB` view of `bytes`.
fn as_blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
    let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    CRYPT_INTEGER_BLOB {
        cbData: len,
        pbData: bytes.as_ptr() as *mut u8,
    }
}

/// Copies a blob DPAPI produced out of its buffer and releases the buffer.
fn take_blob(blob: CRYPT_INTEGER_BLOB) -> Result<Vec<u8>, KeyStoreError> {
    if blob.pbData.is_null() {
        return Err(KeyStoreError("DPAPI 没有返回数据".into()));
    }
    let len = blob.cbData as usize;
    // SAFETY: DPAPI reports `cbData` valid bytes at `pbData` and expects the
    // buffer back through LocalFree; its result is ignored on purpose
    // (windows 0.101 answers `Err` with code 0 when the free succeeds).
    unsafe {
        let bytes = std::slice::from_raw_parts(blob.pbData, len).to_vec();
        let _ = LocalFree(Some(HLOCAL(blob.pbData.cast())));
        Ok(bytes)
    }
}

fn unix_ms_now() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}
```

- 模块文档各写一句限制：剪贴板只有文字（图片、文件在设计 7.7 留给后面）；DPAPI 不加 `CRYPTPROTECT_LOCAL_MACHINE`，密文只有本机本用户解得开——换用户、换机器、重装系统之后 `load` 报错，走 Task 6 的"挪开、换新、提示身份变了"。
- 工作区根 `Cargo.toml`：`windows` 特性表加 `Win32_System_DataExchange`、`Win32_System_Memory`、`Win32_Security_Cryptography`（`Win32_System_Ole`、`Win32_Foundation` 表里已有）。前两项原先只写在应用 crate 里；应用 crate 那两行由 Task 14 删掉。
- `crates/yq-platform-windows/Cargo.toml`：
  - `[dependencies]` 加 `iroh.workspace = true`。`DpapiFileStore` 实现的 `SecretStore` 收发的是 `iroh::SecretKey`，而 `yq-core` 不重导出 iroh（草稿工程里这一行靠工作区表才有，产品里得自己声明）。
  - `[dev-dependencies]` 加 `tempfile.workspace = true`：`dpapi.rs` 的单元测试用临时目录。
  - `windows` 特性列表加这三项，各写一句给谁用。
  - `Cargo.lock` 只有 `yq-platform-windows` 那一项的依赖列表变（多 `iroh`、`tempfile`）；两个包本来就在锁文件里，版本不动。

- [ ] **Step 4: 跑测试，确认通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-platform-windows -j 6 && cargo test -p yq-platform-windows -j 6 --test clipboard --no-run && cargo fmt --all && cargo clippy -p yq-platform-windows --all-targets -j 6 -- -D warnings`
Expected: 11 个新单元测试通过；剪贴板桌面测试只编译；原有套件不受影响；无警告。

- [ ] **Step 5: 桌面测试（控制者在解锁的桌面上、用户不在场时跑）**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 300 cargo test -p yq-platform-windows -j 6 --test clipboard -- --ignored --nocapture`
Expected: 通过。它会**替换**系统剪贴板的内容，结束时只把原来的文字放回去（原来的图片或文件列表会丢），所以跑之前看一眼剪贴板里没有要紧的东西。这条测试通过，等于"复制"按钮的真实路径（写 `CF_UNICODETEXT` 再读回）得到验证。

- [ ] **Step 6: Commit**

```bash
git add Cargo.toml Cargo.lock crates/yq-platform-windows
git commit -m "feat(platform): the Windows clipboard and a DPAPI-protected node key file"
```

---

---

### Task 10: 串流窗口的键鼠采集

主控端把窗口里发生的事变成 `InputEvent` 交给 `InputSender`（Task 4）。指针和滚轮走 Slint 的事件（`TouchArea` 的 `pointer-event`/`scroll-event`，`facts-slint.md` Q1）；扫描码 Slint 给不了（它的 `KeyEvent` 只有文字），走 winit 的事件钩子（`on_winit_window_event`，从 `physical_key.to_scancode()` 取 16 位扫描码，Q3）；窗口失去焦点时发 `ReleaseAll`。状态机本身不依赖 Slint 和 winit：界面层只负责把它们的事件翻译成对它的调用，所以 17 个单元测试不用开窗口。界面接线也不开窗口就能测：Slint 的软件渲染器可以顶替窗口系统（Q10），界面测试因此每次都跑，只有真窗口才有的三样东西（winit 钩子、输入法、HWND 上的过滤器）留给桌面测试。

四件事值得单独说明：

- **坐标。** 协议的位移是 0..65535 的归一化坐标。Slint 给的是相对采集面的逻辑像素，除以采集面的逻辑宽高再乘 65535，和显示器缩放无关。
- **输入法。** 串流窗口的画面上没有 `TextInput`，winit 建窗口时把输入法关掉了，Slint 只在 `TextInput` 要的时候才打开（Q2c），所以这里自己对 winit 窗口调 `set_ime_allowed(true)`；输入法的提交事件（`Ime::Commit`）在 winit 钩子里截住，变成 `Text` 发出去。拼字进行中（`Ime::Preedit` 非空）按键不转发——否则拼"nihao"的每个字母都会作为按键发给被控端一次。这一条的真实行为没有桌面测不了（结果文档的未验证项），所以 Task 11 的工具栏里另有一个文字输入框，是不依赖输入法钩子的保底路径。
- **输入框的焦点。** 按键是从 winit 钩子里拿的，不经过 Slint 的焦点：工具栏的文字输入框有了焦点，人敲的每一个键仍然会先到钩子。所以状态机有一个 `typing` 闸门——输入框有焦点时，按键、拼字、输入法提交都留给输入框，不发出去。进入输入时先发一个 `ReleaseAll`：事先按着的修饰键（比如按着 Ctrl 点进输入框）在输入期间抬起的那个事件也是输入框的，不发给被控端，远端的 Ctrl 就一直按着了。Task 11 把 `.slint` 里输入框的焦点接进来；这一步只做状态机和它的三个测试。
- **回声。** 过滤器（Task 8）是同机运行时不出点击风暴的正解，但它依赖一条只有桌面测试才能确认的文档行为。这里再加一层不依赖任何系统接口的保险，叫回声守卫：自己刚发出去的按键转换（同一个鼠标键的按下/抬起、同一个键的抬起）25 ms 内又回来，就丢掉；重复上一个位置的位移丢掉。人手做不出 25 ms 内的两次点击，两台机器之间没有回声，所以它只在同机时起作用，而且只减少损失——窗口过滤失败时同机控制仍然是坏的（位移会自己走掉），只是不会无限点击。单元测试用显式的时钟钉住每一种情形。

**Files:**
- Modify: `crates/yq-app-desktop/ui/stream_window.slint`、`crates/yq-app-desktop/Cargo.toml`、`crates/yq-app-desktop/src/lib.rs`
- Create: `crates/yq-app-desktop/src/stream_input.rs`、`crates/yq-app-desktop/tests/ui_stream_headless.rs`、`crates/yq-app-desktop/tests/ui_stream_desktop.rs`

**Interfaces:**
- Consumes: Task 1 的 `InputEvent`、`InputKind`、`MouseButton`；Task 4 的 `InputSender`；Task 8 的 `InjectedInputFilter`；Slint 1.19.1 的 `TouchArea` 回调、`PointerEventKind`/`PointerEventButton`（都是 `#[non_exhaustive]`）、`Window::dispatch_event`、`slint::platform::WindowEvent`、`Timer::single_shot`、`WinitWindowAccessor::{on_winit_window_event, with_winit_window}`、`EventResult`、无窗口测试用的 `slint::platform::Platform`/`MinimalSoftwareWindow`/`update_timers_and_animations`（`facts-slint.md` Q1、Q3、Q4、Q5、Q9、Q10）；winit 0.30.13 的 `WindowEvent::{KeyboardInput, Ime, Focused}`、`PhysicalKeyExtScancode::to_scancode`、`Window::set_ime_allowed`、`raw_window_handle::{HasWindowHandle, RawWindowHandle}`。
- Produces（`yq_app_desktop::stream_input`）:
  - `pub type SharedCapture = Rc<RefCell<Capture>>`
  - `pub const ECHO_WINDOW_NS: u64 = 25_000_000;`
  - `pub enum Pointer { Move, Down, Up, Cancel }`、`pub enum UiButton { Left, Right, Middle, Back, Forward, Other }`
  - `pub struct PointerAt { pub x: f32, pub y: f32, pub width: f32, pub height: f32 }`
  - `pub trait InputSink: Send + Sync { fn send(&self, event: InputEvent); }`，`impl InputSink for InputSender`（发送失败只记日志：会话没了之后界面还在收事件是正常的）
  - `pub struct CaptureStats { pub sent: u64, pub dropped_echo: u64, pub suppressed_repeats: u64 }`
  - `pub fn normalize(pixel: f32, size: f32) -> u16`、`pub fn split_scancode(scan: u32) -> (u16, bool)`、`pub struct WheelAccumulator`（`push(delta_x, delta_y) -> Option<(i16, i16)>`）
  - `pub struct Capture`：`new(sink: Arc<dyn InputSink>)`、`stats()`、`pointer(kind, button, at: PointerAt, now)`、`scroll(delta: (f32, f32), at: PointerAt, now)`、`key(scan, down, now)`、`composition(active)`、`commit_text(text, now)`、`send_text(text, now)`、`typing(on, now)`、`focus_lost(now)`（Task 15 追加的相对模式接口不在此列）。每个带 `now` 的方法最后一个参数是 `yq_core::clock::monotonic_ns()`，由调用方传入
  - `pub fn attach(ui: &crate::ui::StreamWindow, capture: SharedCapture)`：界面线程上调一次——注册 Slint 的两个采集回调、注册 winit 钩子（每个窗口只有一格，这里是唯一一次注册）、起"等 winit 窗口出来后打开输入法、装过滤器"的重试
  - `#[doc(hidden)] pub fn filter_installed() -> bool`：桌面测试等过滤器装上用的
  - `.slint`：`in property <bool> input-enabled: true;`，回调 `pointer-seen(length, length, length, length, PointerEventKind, PointerEventButton)`、`scroll-seen(length, length, length, length, length, length)`；生成代码里的名字是 `on_pointer_seen`、`on_scroll_seen`、`get_input_enabled`、`set_input_enabled`
- 行为规则（写进模块文档）:
  - `Pointer::Cancel`（Slint 在元素失去指针时给的）把记录里按着的鼠标键逐个抬起：远端多收一个抬起没有副作用，少收一个就是键一直按着。
  - 按着的键的自动重复不转发（同一个键已经记为按下时再来的按下丢弃）：被控端自己会重复按住的键，转发只会让重复率翻倍。
  - `Text` 每条最多 1024 字节，按字符边界切；NUL 丢掉。
  - `typing(true)`：发 `ReleaseAll`，忘掉按着的键和鼠标键；此后 `key`、`composition`、`commit_text` 都不动。`typing(false)` 只清拼字状态。
  - `send_text` 不受上一条管：工具栏的文字框在回车时交出文字，那一刻它还有焦点（`.slint` 先调 `send-text`，再清焦点），而这是用户明确要发的文字。`commit_text` 是给输入法的，输入框有焦点时输入法的文字留在本地，所以它在那道闸门后面；两件事长得像，分两个方法（计划核验时发现文字框的文字原先走 `commit_text`，会被静默丢掉）。
  - `focus_lost`：发 `ReleaseAll`，清空按着的键、鼠标键、输入法状态、`typing`、滚轮余数和回声记录。

- [ ] **Step 1: 写失败的测试**

`crates/yq-app-desktop/src/stream_input.rs` 里的单元测试（不开窗口）:

```rust
mod tests {
    use super::*;
    use std::sync::Mutex;


    /// Keeps every event the capture sends.
    #[derive(Default)]
    struct Recorder {
        events: Mutex<Vec<InputEvent>>,
    }

    impl InputSink for Recorder {
        fn send(&self, event: InputEvent) {
            self.events.lock().unwrap().push(event);
        }
    }

    /// A point in a 1920x1080 window.
    fn at(x: f32, y: f32) -> PointerAt {
        PointerAt {
            x,
            y,
            width: 1920.0,
            height: 1080.0,
        }
    }

    struct Rig {
        capture: Capture,
        recorder: Arc<Recorder>,
        now: u64,
    }

    fn rig() -> Rig {
        let recorder = Arc::new(Recorder::default());
        Rig {
            capture: Capture::new(recorder.clone()),
            recorder,
            now: 1_000_000_000,
        }
    }

    impl Rig {
        fn tick(&mut self, ms: u64) {
            self.now += ms * 1_000_000;
        }
        fn pointer(&mut self, kind: Pointer, button: UiButton, px: f32, py: f32) {
            self.capture.pointer(kind, button, at(px, py), self.now);
        }
        fn key(&mut self, scan: u32, down: bool) {
            self.capture.key(scan, down, self.now);
        }
        fn typing(&mut self, on: bool) {
            self.capture.typing(on, self.now);
        }
        fn kinds(&self) -> Vec<InputKind> {
            self.recorder
                .events
                .lock()
                .unwrap()
                .iter()
                .map(|event| event.kind.clone())
                .collect()
        }
    }

    #[test]
    fn pointer_events_are_normalized_to_the_remote_display() {
        let mut r = rig();
        r.pointer(Pointer::Move, UiButton::Other, 960.0, 540.0);
        r.pointer(Pointer::Move, UiButton::Other, 0.0, 0.0);
        r.pointer(Pointer::Move, UiButton::Other, 5000.0, -20.0);
        r.pointer(Pointer::Down, UiButton::Left, 480.0, 270.0);
        r.pointer(Pointer::Up, UiButton::Left, 480.0, 270.0);
        assert_eq!(
            r.kinds(),
            [
                InputKind::MouseMove { x: 32768, y: 32768 },
                InputKind::MouseMove { x: 0, y: 0 },
                InputKind::MouseMove { x: 65535, y: 0 },
                InputKind::MouseButton {
                    button: MouseButton::Left,
                    down: true,
                    x: 16384,
                    y: 16384
                },
                InputKind::MouseButton {
                    button: MouseButton::Left,
                    down: false,
                    x: 16384,
                    y: 16384
                },
            ]
        );
        assert_eq!(normalize(10.0, 0.0), 0);
        assert_eq!(normalize(f32::NAN, 10.0), 0);
    }

    #[test]
    fn side_buttons_map_to_x1_and_x2() {
        let mut r = rig();
        r.pointer(Pointer::Down, UiButton::Back, 1.0, 1.0);
        r.tick(50);
        r.pointer(Pointer::Up, UiButton::Back, 1.0, 1.0);
        r.tick(50);
        r.pointer(Pointer::Down, UiButton::Forward, 1.0, 1.0);
        r.tick(50);
        r.pointer(Pointer::Up, UiButton::Forward, 1.0, 1.0);
        let buttons: Vec<(MouseButton, bool)> = r
            .kinds()
            .into_iter()
            .map(|kind| match kind {
                InputKind::MouseButton { button, down, .. } => (button, down),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            buttons,
            [
                (MouseButton::X1, true),
                (MouseButton::X1, false),
                (MouseButton::X2, true),
                (MouseButton::X2, false)
            ]
        );
    }

    #[test]
    fn a_cancel_lifts_the_buttons_that_were_down() {
        let mut r = rig();
        r.pointer(Pointer::Down, UiButton::Left, 5.0, 5.0);
        r.tick(50);
        r.pointer(Pointer::Down, UiButton::Right, 5.0, 5.0);
        r.pointer(Pointer::Cancel, UiButton::Other, 5.0, 5.0);
        let lifted: Vec<bool> = r
            .kinds()
            .iter()
            .map(|kind| match kind {
                InputKind::MouseButton { down, .. } => *down,
                _ => panic!(),
            })
            .collect();
        assert_eq!(lifted, [true, true, false, false]);
        // Nothing is remembered as down: another Cancel sends nothing.
        r.recorder.events.lock().unwrap().clear();
        r.pointer(Pointer::Cancel, UiButton::Other, 5.0, 5.0);
        assert!(r.kinds().is_empty());
    }

    #[test]
    fn wheel_notches_become_120ths_and_fractions_are_kept() {
        let mut wheel = WheelAccumulator::default();
        assert_eq!(wheel.push(0.0, 60.0), Some((0, 120)));
        assert_eq!(wheel.push(0.0, -60.0), Some((0, -120)));
        assert_eq!(wheel.push(-60.0, 60.0), Some((-120, 120)));
        // A precision wheel's small steps add up instead of being lost:
        // a quarter pixel is half a wire unit.
        let mut wheel = WheelAccumulator::default();
        assert_eq!(wheel.push(0.0, 0.25), None);
        assert_eq!(wheel.push(0.0, 0.25), Some((0, 1)));
        assert_eq!(wheel.push(0.0, 0.25), None);
        assert_eq!(wheel.push(f32::NAN, 0.0), None);
        let mut wheel = WheelAccumulator::default();
        assert_eq!(wheel.push(3.0, -3.0), Some((6, -6)));
        assert_eq!(wheel.push(1.0e9, 0.0), Some((i16::MAX, 0)));
    }

    #[test]
    fn scroll_events_carry_the_pointer_position() {
        let mut r = rig();
        r.capture.scroll((0.0, 60.0), at(960.0, 0.0), r.now);
        r.capture.scroll((0.0, 0.0), at(960.0, 0.0), r.now);
        assert_eq!(
            r.kinds(),
            [InputKind::Wheel {
                dx: 0,
                dy: 120,
                x: 32768,
                y: 0
            }]
        );
    }

    #[test]
    fn scan_codes_split_into_code_and_extended_flag() {
        assert_eq!(split_scancode(0x001E), (0x1E, false));
        assert_eq!(split_scancode(0x1E), (0x1E, false));
        assert_eq!(split_scancode(0xE01D), (0x1D, true));
        assert_eq!(split_scancode(0xE05B), (0x5B, true));
        let mut r = rig();
        r.key(0xE01D, true);
        r.key(0x001E, true);
        assert_eq!(
            r.kinds(),
            [
                InputKind::KeyDown {
                    scan: 0x1D,
                    extended: true
                },
                InputKind::KeyDown {
                    scan: 0x1E,
                    extended: false
                },
            ]
        );
    }

    #[test]
    fn a_held_key_is_sent_once_and_repeats_are_left_to_the_remote_side() {
        let mut r = rig();
        r.key(0x1E, true);
        for _ in 0..5 {
            r.tick(35);
            r.key(0x1E, true);
        }
        r.key(0x1E, false);
        assert_eq!(r.kinds().len(), 2, "{:?}", r.kinds());
        assert_eq!(r.capture.stats().suppressed_repeats, 5);
        // Released and pressed again: a new key down.
        r.tick(200);
        r.key(0x1E, true);
        assert_eq!(r.kinds().len(), 3);
    }

    #[test]
    fn focus_loss_sends_release_all_and_forgets_what_was_down() {
        let mut r = rig();
        r.key(0x2A, true);
        r.key(0x1E, true);
        r.pointer(Pointer::Down, UiButton::Left, 5.0, 5.0);
        r.capture.focus_lost(r.now);
        assert_eq!(r.kinds().last(), Some(&InputKind::ReleaseAll));
        // Nothing is remembered: the same key down is a new press, and a
        // stray key up is still forwarded (lifting a key that is not down
        // is harmless).
        r.tick(1);
        r.key(0x1E, true);
        assert_eq!(
            r.kinds().last(),
            Some(&InputKind::KeyDown {
                scan: 0x1E,
                extended: false
            })
        );
        // The stale positions of before the focus loss no longer swallow moves.
        r.pointer(Pointer::Move, UiButton::Other, 5.0, 5.0);
        assert_eq!(r.capture.stats().dropped_echo, 0);
    }

    #[test]
    fn a_click_echoing_back_within_the_window_is_dropped_and_a_double_click_is_not() {
        let mut r = rig();
        r.pointer(Pointer::Down, UiButton::Left, 100.0, 100.0);
        // Two milliseconds later the same click comes back (same desktop).
        r.tick(2);
        r.pointer(Pointer::Down, UiButton::Left, 100.0, 100.0);
        r.pointer(Pointer::Up, UiButton::Left, 100.0, 100.0);
        r.tick(1);
        r.pointer(Pointer::Up, UiButton::Left, 100.0, 100.0);
        assert_eq!(r.kinds().len(), 2, "{:?}", r.kinds());
        assert_eq!(r.capture.stats().dropped_echo, 2);
        // A real double click: 150 ms after the first press.
        r.tick(150);
        r.pointer(Pointer::Down, UiButton::Left, 100.0, 100.0);
        assert_eq!(r.kinds().len(), 3);
        // The echo is dropped wherever it lands: the window need not be where
        // the remote screen is.
        r.tick(2);
        r.pointer(Pointer::Down, UiButton::Left, 700.0, 300.0);
        assert_eq!(r.kinds().len(), 3);
        // Another button is not affected by the first one's echo window.
        r.pointer(Pointer::Down, UiButton::Right, 700.0, 300.0);
        assert_eq!(r.kinds().len(), 4);
    }

    #[test]
    fn a_move_repeating_the_last_position_is_dropped() {
        let mut r = rig();
        r.pointer(Pointer::Move, UiButton::Other, 10.0, 10.0);
        r.pointer(Pointer::Move, UiButton::Other, 10.0, 10.0);
        r.pointer(Pointer::Move, UiButton::Other, 11.0, 10.0);
        r.pointer(Pointer::Move, UiButton::Other, 10.0, 10.0);
        assert_eq!(r.kinds().len(), 3, "{:?}", r.kinds());
        assert_eq!(r.capture.stats().dropped_echo, 1);
    }

    #[test]
    fn a_key_up_echoing_back_is_dropped() {
        let mut r = rig();
        r.key(0x1E, true);
        r.tick(100);
        r.key(0x1E, false);
        // The controlled side's injected key up, coming back two milliseconds later.
        r.tick(2);
        r.key(0x1E, false);
        r.tick(2);
        r.key(0x1E, false);
        assert_eq!(r.kinds().len(), 2, "{:?}", r.kinds());
        assert_eq!(r.capture.stats().dropped_echo, 2);
        // Pressed and released again later: both go out.
        r.tick(100);
        r.key(0x1E, true);
        r.tick(60);
        r.key(0x1E, false);
        assert_eq!(r.kinds().len(), 4);
    }

    #[test]
    fn keys_wait_while_a_composition_is_active_and_the_commit_is_text() {
        let mut r = rig();
        r.capture.composition(true);
        r.key(0x1E, true);
        r.key(0x1E, false);
        r.capture.commit_text("你好", r.now);
        assert_eq!(
            r.kinds(),
            [InputKind::Text("你好".into())],
            "composition keys must not reach the controlled side twice"
        );
        r.key(0x1E, true);
        r.key(0x1E, false);
        assert_eq!(r.kinds().len(), 3);
        // An empty commit sends nothing; so does a commit of only NULs.
        r.capture.commit_text("\0", r.now);
        assert_eq!(r.kinds().len(), 3);
    }

    #[test]
    fn long_text_is_split_to_fit_the_input_frame() {
        let mut r = rig();
        let text = format!(
            "{}{}{}",
            "a".repeat(2500),
            "中".repeat(300),
            "b".repeat(100)
        );
        r.capture.commit_text(&text, r.now);
        let kinds = r.kinds();
        let joined: String = kinds
            .iter()
            .map(|kind| match kind {
                InputKind::Text(text) => text.clone(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(joined, text);
        assert!(kinds.len() > 1);
        for kind in &kinds {
            let InputKind::Text(text) = kind else {
                panic!()
            };
            assert!(text.len() <= TEXT_CHUNK_BYTES);
        }
        // Two characters too long for one chunk split on the boundary.
        let mut splitter = split_text(&format!("{}中", "a".repeat(1023)));
        assert_eq!(splitter.remove(0), "a".repeat(1023));
        assert_eq!(splitter, ["中".to_string()]);
        assert!(split_text("").is_empty());
    }

    #[test]
    fn keys_and_input_method_text_belong_to_the_text_entry_while_it_has_the_focus() {
        let mut r = rig();
        r.key(0x1D, true); // left Ctrl, held from before
        assert_eq!(
            r.kinds(),
            [InputKind::KeyDown {
                scan: 0x1D,
                extended: false
            }]
        );
        r.typing(true);
        assert_eq!(
            r.kinds()[1..],
            [InputKind::ReleaseAll],
            "the modifier stayed down on the controlled side"
        );
        // Typing "nihao" there: letters, the input method's composition and
        // its commit, Enter, and the Ctrl that is still physically down.
        for scan in [0x17u32, 0x23, 0x24, 0x1E] {
            r.key(scan, true);
            r.key(scan, false);
        }
        r.capture.composition(true);
        r.capture.commit_text("你好", r.now);
        r.key(0x1C, true);
        r.key(0x1C, false);
        r.key(0x1D, false);
        assert_eq!(r.kinds()[1..], [InputKind::ReleaseAll]);
        // The entry lost the focus: keys go to the controlled side again.
        r.typing(false);
        r.key(0x1C, true);
        assert_eq!(
            r.kinds()[2..],
            [InputKind::KeyDown {
                scan: 0x1C,
                extended: false
            }]
        );
        // Saying the same thing twice changes nothing.
        r.typing(false);
        r.key(0x1C, false);
        assert_eq!(r.kinds().len(), 4);
    }

    #[test]
    fn text_from_the_toolbar_goes_out_while_the_entry_still_has_the_focus() {
        let mut r = rig();
        r.typing(true);
        // The toolbar hands the text over on `accepted` and clears the focus
        // right after: at this moment the entry still has it.
        r.capture.send_text("你好", r.now);
        assert_eq!(r.kinds()[1..], [InputKind::Text("你好".into())]);
        // Keys and input-method text stay local until the focus is gone.
        r.key(0x1E, true);
        r.capture.commit_text("输入法", r.now);
        assert_eq!(r.kinds().len(), 2);
        // A long text is split like any other.
        let long = format!("{}中", "a".repeat(1023));
        r.capture.send_text(&long, r.now);
        assert_eq!(
            r.kinds()[2..],
            [
                InputKind::Text("a".repeat(1023)),
                InputKind::Text("中".into())
            ]
        );
    }

    #[test]
    fn losing_the_window_focus_also_ends_typing() {
        let mut r = rig();
        r.typing(true);
        r.capture.focus_lost(r.now); // sends its own release-all
        r.key(0x1E, true);
        assert_eq!(
            r.kinds()[2..],
            [InputKind::KeyDown {
                scan: 0x1E,
                extended: false
            }]
        );
    }

    #[test]
    fn sequence_numbers_are_sequential_and_timestamps_are_the_callers() {
        let mut r = rig();
        r.pointer(Pointer::Down, UiButton::Left, 1.0, 1.0);
        r.tick(5);
        r.key(0x1E, true);
        let events = r.recorder.events.lock().unwrap().clone();
        assert_eq!(events.iter().map(|e| e.seq).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(
            events.iter().map(|e| e.t_ns).collect::<Vec<_>>(),
            [1_000_000_000, 1_005_000_000]
        );
        assert_eq!(r.capture.stats().sent, 2);
    }
}
```

`crates/yq-app-desktop/tests/ui_stream_headless.rs`（不开窗口的界面测试，门禁里每次都跑；Task 11 在同一个文件里追加工具栏的测试）:

```rust
use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, Once, OnceLock};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::ComponentHandle as _;
use yq_app_desktop::stream_input::{SharedCapture, attach, Capture, InputSink};
use yq_app_desktop::ui::StreamWindow;
use yq_core::protocol::{InputEvent, InputKind, MouseButton};

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

/// Slint's platform and its windows belong to one thread. Every test hands
/// its body to that thread and gets the result back: a failed assertion
/// fails its own test with its message, and nothing waits if the thread is
/// gone.
fn on_ui_thread(body: impl FnOnce() + Send + 'static) {
    static JOBS: OnceLock<mpsc::Sender<Box<dyn FnOnce() + Send>>> = OnceLock::new();
    static START: Once = Once::new();
    START.call_once(|| {
        let (sender, jobs) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        JOBS.set(sender).unwrap();
        std::thread::spawn(move || {
            slint::platform::set_platform(Box::new(Headless)).unwrap();
            for job in jobs {
                job();
            }
        });
    });
    let (done, finished) = mpsc::channel::<Result<(), String>>();
    JOBS.get()
        .unwrap()
        .send(Box::new(move || {
            let outcome = catch_unwind(AssertUnwindSafe(body)).map_err(|payload| {
                if let Some(text) = payload.downcast_ref::<&str>() {
                    (*text).to_string()
                } else if let Some(text) = payload.downcast_ref::<String>() {
                    text.clone()
                } else {
                    "the UI thread panicked".to_string()
                }
            });
            let _ = done.send(outcome);
        }))
        .unwrap();
    if let Err(message) = finished.recv().unwrap() {
        panic!("{message}");
    }
}

/// Keeps every event the capture sends.
#[derive(Default)]
struct Recorder(Mutex<Vec<InputEvent>>);

impl InputSink for Recorder {
    fn send(&self, event: InputEvent) {
        self.0.lock().unwrap().push(event);
    }
}

impl Recorder {
    fn kinds(&self) -> Vec<InputKind> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|event| event.kind.clone())
            .collect()
    }
}

/// A shown 1920x1080 window wired to a capture that records. The capture
/// comes along: the toolbar's text goes to it.
fn capturing() -> (StreamWindow, Arc<Recorder>, SharedCapture) {
    let recorder = Arc::new(Recorder::default());
    let ui = window();
    let capture = Rc::new(RefCell::new(Capture::new(recorder.clone())));
    attach(&ui, Rc::clone(&capture));
    (ui, recorder, capture)
}

/// A shown window. The headless platform's scale factor is 1, so logical
/// pixels are physical ones.
fn window() -> StreamWindow {
    let ui = StreamWindow::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(1920, 1080));
    ui.show().unwrap();
    assert_eq!(ui.window().scale_factor(), 1.0);
    ui
}

fn point(x: f32, y: f32) -> slint::LogicalPosition {
    slint::LogicalPosition { x, y }
}

fn send(ui: &StreamWindow, event: slint::platform::WindowEvent) {
    ui.window().dispatch_event(event);
}

fn move_to(ui: &StreamWindow, position: slint::LogicalPosition) {
    send(ui, slint::platform::WindowEvent::PointerMoved { position });
}

/// A press or release at `position`. Slint hands a press to the element
/// under the pointer as of the last move, so a test moves there first.
fn button(
    ui: &StreamWindow,
    position: slint::LogicalPosition,
    button: slint::language::PointerEventButton,
    pressed: bool,
) {
    move_to(ui, position);
    send(
        ui,
        if pressed {
            slint::platform::WindowEvent::PointerPressed { position, button }
        } else {
            slint::platform::WindowEvent::PointerReleased { position, button }
        },
    );
}

#[test]
fn pointer_and_wheel_events_become_input_events() {
    on_ui_thread(|| {
        let (ui, recorder, _capture) = capturing();
        let centre = point(960.0, 540.0);
        move_to(&ui, centre);
        button(&ui, centre, slint::language::PointerEventButton::Left, true);
        button(
            &ui,
            centre,
            slint::language::PointerEventButton::Left,
            false,
        );
        send(
            &ui,
            slint::platform::WindowEvent::PointerScrolled {
                position: centre,
                delta_x: 0.0,
                delta_y: 60.0,
            },
        );
        assert_eq!(
            recorder.kinds(),
            [
                // The moves each button event is preceded by repeat the last
                // position; the capture drops those.
                InputKind::MouseMove { x: 32768, y: 32768 },
                InputKind::MouseButton {
                    button: MouseButton::Left,
                    down: true,
                    x: 32768,
                    y: 32768,
                },
                InputKind::MouseButton {
                    button: MouseButton::Left,
                    down: false,
                    x: 32768,
                    y: 32768,
                },
                InputKind::Wheel {
                    dx: 0,
                    dy: 120,
                    x: 32768,
                    y: 32768
                },
            ]
        );
    });
}

#[test]
fn a_disabled_capture_sends_nothing() {
    on_ui_thread(|| {
        let (ui, recorder, _capture) = capturing();
        ui.set_input_enabled(false);
        let spot = point(100.0, 100.0);
        move_to(&ui, spot);
        button(&ui, spot, slint::language::PointerEventButton::Left, true);
        send(
            &ui,
            slint::platform::WindowEvent::PointerScrolled {
                position: spot,
                delta_x: 0.0,
                delta_y: 60.0,
            },
        );
        assert!(recorder.kinds().is_empty());
    });
}
```

`crates/yq-app-desktop/tests/ui_stream_desktop.rs`（要真窗口的那一部分：默认不跑，桌面测试）:

```rust
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use slint::ComponentHandle as _;
use yq_app_desktop::stream_input::{attach, Capture, filter_installed, InputSink};
use yq_app_desktop::ui::StreamWindow;
use yq_core::protocol::InputEvent;

/// The capture needs a sink; this test does not look at what it sends.
struct Sink;

impl InputSink for Sink {
    fn send(&self, _event: InputEvent) {}
}

#[test]
#[ignore = "需要桌面会话和显卡（会弹出真实窗口）"]
fn the_glue_attaches_to_a_real_window_and_the_filter_goes_on_it() {
    let ui = StreamWindow::new().unwrap();
    ui.show().unwrap();
    attach(&ui, Rc::new(RefCell::new(Capture::new(Arc::new(Sink)))));
    // winit's window exists after the event loop has turned once; the glue
    // retries on a timer. Keep the loop turning for up to 6 s.
    let deadline = Instant::now() + Duration::from_secs(6);
    while !filter_installed() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        slint::platform::update_timers_and_animations();
    }
    assert!(
        filter_installed(),
        "the injected-input filter was not installed on the window"
    );
    let _ = ui.hide();
}
```

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-app-desktop -j 6 --lib`
Expected: 编译失败，报 `stream_input` 模块不存在。（两个界面测试文件此时也编译不过：同一个原因。）

- [ ] **Step 3: 实现**

状态机、接线、`.slint` 和两个界面测试都在草稿工程里跑过（17 个单元测试、2 个无窗口界面测试通过，clippy 零警告；桌面测试只编译）。`crates/yq-app-desktop/src/stream_input.rs` 的实现分两段，先是状态机:

```rust
use std::collections::HashMap;
use std::sync::Arc;

use yq_core::protocol::{InputEvent, InputKind, MouseButton};

/// How long after this controller sent a button or key-up transition an
/// identical incoming transition is taken for its own echo and dropped.
pub const ECHO_WINDOW_NS: u64 = 25_000_000;


/// Logical pixels Slint reports per wheel notch on Windows (`LineDelta * 60`).
const SLINT_NOTCH_PX: f32 = 60.0;

/// Wire units per wheel notch (`WHEEL_DELTA`).
const WIRE_NOTCH: f32 = 120.0;

/// The most UTF-8 bytes one `Text` event carries, so the frame stays far
/// below `INPUT_MAX_LEN` (4096).
const TEXT_CHUNK_BYTES: usize = 1024;

const ALL_BUTTONS: [MouseButton; 5] = [
    MouseButton::Left,
    MouseButton::Right,
    MouseButton::Middle,
    MouseButton::X1,
    MouseButton::X2,
];

/// What the glue reports for a pointer event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pointer {
    Move,
    Down,
    Up,
    /// Slint's `Cancel`: the element lost the pointer while a button may
    /// still be down.
    Cancel,
}

/// The button a pointer event names, as the UI reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
    Other,
}

/// Where the capture's events go. `InputSender` (Task 4) implements it.
pub trait InputSink: Send + Sync {
    fn send(&self, event: InputEvent);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CaptureStats {
    pub sent: u64,
    /// Events dropped because they were this controller's own echo.
    pub dropped_echo: u64,
    /// Key downs dropped because the key was already down (auto-repeat).
    pub suppressed_repeats: u64,
}

/// A window-relative pixel as the wire's 0..65535 axis.
pub fn normalize(pixel: f32, size: f32) -> u16 {
    if size <= 0.0 || !size.is_finite() {
        return 0;
    }
    (pixel / size * 65535.0).round().clamp(0.0, 65535.0) as u16
}

/// Where a pointer event happened: the point in window-relative logical
/// pixels, and how large the capture area is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerAt {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl PointerAt {
    /// The point as the wire's 0..65535 axes.
    fn normalized(&self) -> (u16, u16) {
        (
            normalize(self.x, self.width),
            normalize(self.y, self.height),
        )
    }
}

/// winit's 16-bit scancode: the scan code in the low byte, a prefix byte
/// (0xE0 for extended keys) in the high one.
pub fn split_scancode(scan: u32) -> (u16, bool) {
    ((scan & 0xFF) as u16, scan & 0xFF00 != 0)
}

fn wire_button(button: UiButton) -> Option<MouseButton> {
    match button {
        UiButton::Left => Some(MouseButton::Left),
        UiButton::Right => Some(MouseButton::Right),
        UiButton::Middle => Some(MouseButton::Middle),
        UiButton::Back => Some(MouseButton::X1),
        UiButton::Forward => Some(MouseButton::X2),
        UiButton::Other => None,
    }
}

/// Turns wheel deltas into whole wire units and keeps the fraction.
#[derive(Default, PartialEq, Debug)]
pub struct WheelAccumulator {
    x: f32,
    y: f32,
}

impl WheelAccumulator {
    /// Adds a delta in logical pixels; returns the whole units to send, if
    /// any.
    pub fn push(&mut self, delta_x: f32, delta_y: f32) -> Option<(i16, i16)> {
        if !delta_x.is_finite() || !delta_y.is_finite() {
            return None;
        }
        let scale = WIRE_NOTCH / SLINT_NOTCH_PX;
        self.x += delta_x * scale;
        self.y += delta_y * scale;
        let (whole_x, whole_y) = (self.x.trunc(), self.y.trunc());
        if whole_x == 0.0 && whole_y == 0.0 {
            return None;
        }
        self.x -= whole_x;
        self.y -= whole_y;
        Some((unit(whole_x), unit(whole_y)))
    }
}

fn unit(value: f32) -> i16 {
    value.clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
}

/// Splits text into `Text` events of at most `TEXT_CHUNK_BYTES` bytes, on
/// character boundaries.
fn split_text(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        if ch == '\0' {
            continue;
        }
        if current.len() + ch.len_utf8() > TEXT_CHUNK_BYTES && !current.is_empty() {
            out.push(std::mem::take(&mut current));
        }
        current.push(ch);
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

#[derive(Default)]
struct EchoGuard {
    /// When each button's last Down and Up were sent: `[button][0 = down, 1 = up]`.
    buttons: [[Option<u64>; 2]; 5],
    /// When each key's last Up was sent.
    keys_up: HashMap<(u16, bool), u64>,
    /// The last move position sent.
    last_move: Option<(u16, u16)>,
}

impl EchoGuard {
    fn button_ok(&self, button: MouseButton, down: bool, now: u64) -> bool {
        fresh(self.buttons[button as usize][usize::from(!down)], now)
    }

    fn note_button(&mut self, button: MouseButton, down: bool, now: u64) {
        self.buttons[button as usize][usize::from(!down)] = Some(now);
    }

    fn key_up_ok(&self, key: (u16, bool), now: u64) -> bool {
        fresh(self.keys_up.get(&key).copied(), now)
    }

    fn note_key_up(&mut self, key: (u16, bool), now: u64) {
        self.keys_up.insert(key, now);
    }

    fn move_ok(&self, x: u16, y: u16) -> bool {
        self.last_move != Some((x, y))
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

/// Whether an incoming transition is later than the last one sent by more
/// than the echo window.
fn fresh(last: Option<u64>, now: u64) -> bool {
    match last {
        Some(last) => now.saturating_sub(last) >= ECHO_WINDOW_NS,
        None => true,
    }
}


/// The capture's state machine. Every method takes the current
/// `monotonic_ns()` so tests can supply their own clock.
pub struct Capture {
    seq: u32,
    sink: Arc<dyn InputSink>,
    keys_down: Vec<(u16, bool)>,
    buttons_down: u8,
    composing: bool,
    /// The toolbar's text entry has the focus: keys and input-method text
    /// belong to it, not to the controlled side.
    typing: bool,
    wheel: WheelAccumulator,
    echo: EchoGuard,
    stats: CaptureStats,
}

impl Capture {
    pub fn new(sink: Arc<dyn InputSink>) -> Self {
        Self {
            seq: 0,
            sink,
            keys_down: Vec::new(),
            buttons_down: 0,
            composing: false,
            typing: false,
            wheel: WheelAccumulator::default(),
            echo: EchoGuard::default(),
            stats: CaptureStats::default(),
        }
    }

    pub fn stats(&self) -> CaptureStats {
        self.stats
    }

    /// A pointer event at window-relative logical pixel `(px, py)` in a
    /// capture area of `width` x `height` logical pixels.
    pub fn pointer(&mut self, kind: Pointer, button: UiButton, at: PointerAt, now: u64) {
        let (x, y) = at.normalized();
        match kind {
            Pointer::Move => {
                self.point_move(x, y, now);
                return;
            }
            Pointer::Cancel => {
                // The element lost the pointer; the physical button may
                // still be down. Lift everything rather than leave a button
                // held on the controlled side.
                let down = self.buttons_down;
                self.buttons_down = 0;
                for (button, bit) in ALL_BUTTONS.into_iter().zip(0..) {
                    if down & (1 << bit) != 0 {
                        self.emit(
                            InputKind::MouseButton {
                                button,
                                down: false,
                                x,
                                y,
                            },
                            now,
                        );
                    }
                }
                return;
            }
            Pointer::Down | Pointer::Up => {}
        }
        let Some(button) = wire_button(button) else {
            // A press of a button the UI does not name still tells where.
            self.point_move(x, y, now);
            return;
        };
        let down = kind == Pointer::Down;
        if !self.echo.button_ok(button, down, now) {
            self.stats.dropped_echo += 1;
            return;
        }
        self.echo.note_button(button, down, now);
        let bit = 1u8 << (button as u8);
        if down {
            self.buttons_down |= bit;
        } else {
            self.buttons_down &= !bit;
        }
        self.emit(InputKind::MouseButton { button, down, x, y }, now);
    }

    fn point_move(&mut self, x: u16, y: u16, now: u64) {
        if self.echo.move_ok(x, y) {
            self.echo.last_move = Some((x, y));
            self.emit(InputKind::MouseMove { x, y }, now);
        } else {
            self.stats.dropped_echo += 1;
        }
    }


    /// A wheel event of `(delta_x, delta_y)` logical pixels at `(px, py)`.
    pub fn scroll(&mut self, delta: (f32, f32), at: PointerAt, now: u64) {
        let Some((dx, dy)) = self.wheel.push(delta.0, delta.1) else {
            return;
        };
        let (x, y) = at.normalized();
        self.emit(InputKind::Wheel { dx, dy, x, y }, now);
    }

    /// A key event with winit's 16-bit scancode.
    pub fn key(&mut self, scan: u32, down: bool, now: u64) {
        if self.typing || self.composing {
            return;
        }
        let (code, extended) = split_scancode(scan);
        let key = (code, extended);
        if down {
            if self.keys_down.contains(&key) {
                // Auto-repeat: the controlled side repeats a held key by
                // itself. (An echo of our own key down lands here too.)
                self.stats.suppressed_repeats += 1;
                return;
            }
            self.keys_down.push(key);
            self.emit(
                InputKind::KeyDown {
                    scan: code,
                    extended,
                },
                now,
            );
        } else {
            if !self.echo.key_up_ok(key, now) {
                self.stats.dropped_echo += 1;
                return;
            }
            self.keys_down.retain(|other| *other != key);
            self.echo.note_key_up(key, now);
            self.emit(
                InputKind::KeyUp {
                    scan: code,
                    extended,
                },
                now,
            );
        }
    }

    /// Whether an input method is composing (its keys go to the composition,
    /// not to the controlled side).
    pub fn composition(&mut self, active: bool) {
        if !self.typing {
            self.composing = active;
        }
    }

    /// Text an input method committed.
    pub fn commit_text(&mut self, text: &str, now: u64) {
        if self.typing {
            return;
        }
        self.composing = false;
        self.push_text(text, now);
    }

    /// Text the user typed into the toolbar's text entry and sent. This is a
    /// deliberate send: it goes out even though the entry still has the
    /// focus (the toolbar hands the text over on `accepted` and clears the
    /// focus right after). Keys and input-method text stay local as before.
    pub fn send_text(&mut self, text: &str, now: u64) {
        let was_typing = self.typing;
        self.typing = false;
        self.commit_text(text, now);
        self.typing = was_typing;
    }

    fn push_text(&mut self, text: &str, now: u64) {
        for chunk in split_text(text) {
            self.emit(InputKind::Text(chunk), now);
        }
    }

    /// The window lost focus: lift everything on the controlled side and
    /// forget what was down.
    pub fn focus_lost(&mut self, now: u64) {
        self.keys_down.clear();
        self.buttons_down = 0;
        self.composing = false;
        self.typing = false;
        self.wheel = WheelAccumulator::default();
        self.echo.clear();
        self.emit(InputKind::ReleaseAll, now);
    }

    /// The toolbar's text entry gained or lost the focus. Whatever was held
    /// on the controlled side is lifted when typing starts: a modifier held
    /// from before would stay stuck there, since every key up that ends the
    /// typing is the text entry's.
    pub fn typing(&mut self, on: bool, now: u64) {
        if on == self.typing {
            return;
        }
        self.typing = on;
        if on {
            self.keys_down.clear();
            self.buttons_down = 0;
            self.emit(InputKind::ReleaseAll, now);
        } else {
            self.composing = false;
        }
    }

    fn emit(&mut self, kind: InputKind, now: u64) {
        self.seq = self.seq.wrapping_add(1);
        self.sink.send(InputEvent {
            seq: self.seq,
            t_ns: now,
            kind,
        });
        self.stats.sent += 1;
    }
}
```

然后是界面接线（同一个文件里，接在状态机后面；它的 `use` 和状态机的合并到文件开头，另加一行 `use yq_platform_windows::input::InjectedInputFilter;`）:

```rust
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use slint::ComponentHandle as _;
use slint::winit_030::winit::event::{ElementState, Ime, WindowEvent as WinitWindowEvent};
use slint::winit_030::winit::platform::scancode::PhysicalKeyExtScancode as _;
use slint::winit_030::{EventResult, WinitWindowAccessor as _};

use crate::ui::StreamWindow;
use yq_platform_windows::input::InjectedInputFilter;

/// The capture, shared by the callbacks that all run on the UI thread.
pub type SharedCapture = Rc<RefCell<Capture>>;

/// How often and how long the filter installation waits for winit's window.
const FILTER_TRY_EVERY: Duration = Duration::from_millis(50);
const FILTER_TRIES: u32 = 100;

// Lives as long as the UI thread: dropping the filter removes the subclass.
thread_local! {
    static FILTER: RefCell<Option<InjectedInputFilter>> = const { RefCell::new(None) };
}

/// Whether the injected-input filter is on the stream window. Only the
/// desktop test asks.
#[doc(hidden)]
pub fn filter_installed() -> bool {
    FILTER.with(|slot| slot.borrow().is_some())
}

fn pointer_kind(kind: slint::language::PointerEventKind) -> Pointer {
    use slint::language::PointerEventKind as K;
    match kind {
        K::Move => Pointer::Move,
        K::Down => Pointer::Down,
        K::Up => Pointer::Up,
        K::Cancel => Pointer::Cancel,
        // The enum is `#[non_exhaustive]`: a kind this build does not know
        // is treated as the harmless one.
        _ => Pointer::Move,
    }
}

fn ui_button(button: slint::language::PointerEventButton) -> UiButton {
    use slint::language::PointerEventButton as B;
    match button {
        B::Left => UiButton::Left,
        B::Right => UiButton::Right,
        B::Middle => UiButton::Middle,
        B::Back => UiButton::Back,
        B::Forward => UiButton::Forward,
        B::Other => UiButton::Other,
        _ => UiButton::Other,
    }
}

/// Wires the stream window to a capture: Slint's pointer and wheel
/// callbacks, winit's key, IME and focus events, and the injected-input
/// filter. Runs on the UI thread, once the window exists.
pub fn attach(ui: &StreamWindow, capture: SharedCapture) {
    {
        let capture = Rc::clone(&capture);
        ui.on_pointer_seen(move |x, y, width, height, kind, button| {
            capture
                .borrow_mut()
                .pointer(pointer_kind(kind), ui_button(button), PointerAt { x, y, width, height }, yq_core::clock::monotonic_ns());
        });
    }
    {
        let capture = Rc::clone(&capture);
        ui.on_scroll_seen(move |x, y, width, height, delta_x, delta_y| {
            capture
                .borrow_mut()
                .scroll((delta_x, delta_y), PointerAt { x, y, width, height }, yq_core::clock::monotonic_ns());
        });
    }
    let window = ui.window();
    {
        let capture = Rc::clone(&capture);
        // The hook is one slot per window: this is the only registration.
        window.on_winit_window_event(move |_window, event: &WinitWindowEvent| {
            let mut capture = capture.borrow_mut();
            let now = yq_core::clock::monotonic_ns();
            match event {
                WinitWindowEvent::KeyboardInput { event, is_synthetic, .. } => {
                    // winit 合成的按下/抬起（窗口得到或失去焦点时）不转发：失焦由下面的事件统一处理。
                    if !*is_synthetic && let Some(scan) = event.physical_key.to_scancode() {
                        capture.key(scan, event.state == ElementState::Pressed, now);
                    }
                }
                WinitWindowEvent::Ime(Ime::Preedit(text, _)) => capture.composition(!text.is_empty()),
                WinitWindowEvent::Ime(Ime::Commit(text)) => capture.commit_text(text, now),
                WinitWindowEvent::Focused(false) => capture.focus_lost(now),
                _ => {}
            }
            EventResult::Propagate
        });
    }
    install_filter_when_ready(ui.as_weak());
}

///
/// winit's window exists only once the event loop has turned: try every
/// 50 ms, up to [`FILTER_TRIES`] times (5 s).
fn install_filter_when_ready(weak: slint::Weak<StreamWindow>) {
    fn try_once(weak: slint::Weak<StreamWindow>, attempts_left: u32) {
        slint::Timer::single_shot(FILTER_TRY_EVERY, move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let window = ui.window();
            if finish_on_winit_window(window) {
                return;
            }
            if attempts_left > 1 {
                try_once(weak, attempts_left - 1);
            } else {
                tracing::warn!(
                    tries = FILTER_TRIES,
                    "the input method and the injected-input filter were not set up: no native window yet"
                );
            }
        });
    }
    try_once(weak, FILTER_TRIES);
}

/// True once there is no point trying again (installed, or failed for good).
/// Runs the two things that need winit's window: the input method (a window
/// without a `TextInput` is created with it off, and Slint never turns it on)
/// and the injected-input filter.
fn finish_on_winit_window(window: &slint::Window) -> bool {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    window
        .with_winit_window(|winit_window: &slint::winit_030::winit::window::Window| {
            winit_window.set_ime_allowed(true);
            let Ok(handle) = winit_window.window_handle() else {
                return false;
            };
            let RawWindowHandle::Win32(h) = handle.as_raw() else {
                return true;
            };
            let hwnd = windows::Win32::Foundation::HWND(h.hwnd.get() as *mut core::ffi::c_void);
            match InjectedInputFilter::install(hwnd) {
                Ok(filter) => {
                    FILTER.with(|slot| *slot.borrow_mut() = Some(filter));
                    true
                }
                Err(error) => {
                    tracing::warn!(error = %error, "the injected-input filter could not be installed");
                    true
                }
            }
        })
        .unwrap_or(false)
}
```

- `impl InputSink for InputSender`：`send` 出错时 `debug!` 一句（会话结束时界面还会交来最后几个事件）。
- 模块文档写上面"行为规则"和开头四段的意思。
- `ui/stream_window.slint` 换成下面这版（采集面在画面之上、浮层之下；Task 11 在它之上再加工具栏）:

```slint
// 主控端串流窗口（计划 B Task 10 之后的形态：采集面 + 计划 A 的浮层）。
export component StreamWindow inherits Window {
    title: "YQdesk";
    background: black;

    in-out property <image> frame;
    in-out property <string> stats;
    in-out property <string> status;

    in property <bool> input-enabled: true;
    callback pointer-seen(length, length, length, length, PointerEventKind, PointerEventButton);
    callback scroll-seen(length, length, length, length, length, length);

    Text {
        text: root.status;
        color: white;
        font-size: 16px;
        width: 100%;
        height: 100%;
        vertical-alignment: center;
        horizontal-alignment: center;
    }

    Image {
        source: root.frame;
        width: 100%;
        height: 100%;
    }

    pad := TouchArea {
        width: 100%;
        height: 100%;

        pointer-event(event) => {
            if (root.input-enabled) {
                root.pointer-seen(self.mouse-x, self.mouse-y, self.width, self.height, event.kind, event.button);
            }
        }
        scroll-event(event) => {
            if (root.input-enabled) {
                root.scroll-seen(self.mouse-x, self.mouse-y, self.width, self.height, event.delta-x, event.delta-y);
            }
            return accept;
        }
    }

    Rectangle {
        x: parent.width - self.width - 8px;
        y: 8px;
        width: overlay-text.preferred-width + 16px;
        height: overlay-text.preferred-height + 12px;
        background: rgba(0, 0, 0, 0.55);
        border-radius: 6px;

        overlay-text := Text {
            text: root.stats;
            color: white;
            x: 8px;
            y: 6px;
            font-size: 13px;
        }
    }
}
```

- `Cargo.toml` 的 `[dev-dependencies]` 加 `slint = { workspace = true, features = ["renderer-software"] }`：无窗口的界面测试用软件渲染器顶替窗口系统，产品二进制不带它（特性只在测试构建里合并）。
- `lib.rs`：`pub mod stream_input;`。

- [ ] **Step 4: 跑测试，确认通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-app-desktop -j 6 && cargo fmt --all && cargo clippy -p yq-app-desktop -j 6 --all-targets -- -D warnings`
Expected: 17 个新单元测试通过；`ui_stream_headless` 的 2 个测试通过（不开窗口）；桌面测试只编译、不跑；原有测试（`ui_handles_cross_thread`、`ui_main_window`、`ui_stream_window`）不受影响；无警告。

- [ ] **Step 5: 桌面界面测试（控制者在解锁的桌面上跑）**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 300 cargo test -p yq-app-desktop -j 6 --test ui_stream_desktop -- --ignored --nocapture`
Expected: 通过。它弹出串流窗口，等 winit 的窗口出来、过滤器装上（最多 6 秒）。这一步验证的是真窗口才有的那条链：`with_winit_window` 取得到 HWND、`set_ime_allowed(true)` 不报错、`InjectedInputFilter::install` 成功。它不向桌面注入任何输入，也不敲键盘；键盘和输入法的真实行为仍然只有人手能确认（结果文档的未验证项）。

- [ ] **Step 6: Commit**

```bash
git add crates/yq-app-desktop
git commit -m "feat(app): the stream window captures pointer, wheel, keys and text for the controlled side"
```

---

---

### Task 11: 工具栏、统计面板、关于面板与文字输入

设计 2.2 的工具栏。逻辑分两层：面板状态——哪些面板开着、每个开关产生什么效果——放在 `yq_core::panel`，不依赖界面，单元测试；界面接线放在 `yq_app_desktop::stream_panel`，由无窗口的界面测试钉住（Task 10 建的那个文件里再追加 8 个）。

四件事值得单独说明：

- **工具栏怎么出来。** 顶边 3 像素是一条触发条，它把指针事件照常转给采集：远端画面最上面的 3 像素光标跟得到、点得到。指针在顶边**停满 400 ms** 工具栏才出来——路过不触发。不这样，每次去远端画面顶部（标签页、菜单栏、拖窗口到顶边），工具栏都会弹到指针要去的路上，一次误触就点到"断开"。计时在 Rust（`.slint` 没有计时器）：`.slint` 发 `top-edge(bool)`，接线用一个 `slint::Timer`。工具栏出来后整块接住指针，按钮之间的空隙和留白也不漏给画面；指针回到画面上就收起，输入框有焦点时不收。
- **文字输入框。** 用基本元素 `TextInput` 自己拼，不用 std-widgets 的 `LineEdit`：后者不暴露"有没有焦点"，而按键该不该发给被控端取决于它（Task 10 的 `typing` 闸门）。根组件上 `in-out property <bool> typing: text-input.has-focus;`，`changed typing => { root.typing-changed(self.typing); }` 交给 Rust。`TextInput` 没有 `placeholder-text`（编译就报错），占位文字是自己叠的一个 `Text`。回车发出文字、清空、交还焦点。这是不依赖输入法钩子的保底路径。
- **模态。** "关于"和公钥告警各用一个盖满窗口的 `TouchArea` 挡住落在画面上的点击——不然人在关于面板上点"关闭"，被控端同时收到一次点击。统计面板、紧凑统计和只读标记都不挡指针。
- **关于面板与 Slint 的许可。** Slint 的许可（GPL-3.0 或 royalty-free）要求分发时保留它的署名：`AboutSlint` 部件（`facts-slint.md` Q6）放在"关于"面板里。分发前要再对一遍许可条款（收尾清单里有）。

**Files:**
- Create: `crates/yq-core/src/panel.rs`、`crates/yq-app-desktop/src/stream_panel.rs`
- Modify: `crates/yq-core/src/lib.rs`、`crates/yq-app-desktop/ui/stream_window.slint`、`crates/yq-app-desktop/src/stream_input.rs`、`crates/yq-app-desktop/src/lib.rs`、`crates/yq-app-desktop/tests/ui_stream_headless.rs`

**Interfaces:**
- Consumes: Task 10 的 `SharedCapture`、`Capture::typing`、`Capture::send_text`、`stream_input::attach`；Slint 1.19.1 的 `Timer`（`TimerMode::SingleShot`、`start`、`stop`）、`TextInput` 的 `has-focus`/`accepted`/`clear-focus()`、根组件属性上的 `changed` 回调、`Button`、`AboutSlint`（`facts-slint.md` Q6、Q9、Q10）。
- Produces:
  - `yq_core::panel`：`pub struct PanelState { pub fullscreen, pub stats_shown, pub about_shown, pub clipboard_on, pub control: bool }`（默认只有 `clipboard_on` 为真）、`pub enum Action { ToggleFullscreen, ToggleStats, ShowAbout, CloseAbout, ToggleClipboard, SendText(String) }`、`pub enum Effect { Fullscreen(bool), ClipboardSync(bool), SendText(String) }`、`pub fn apply(state: &mut PanelState, action: Action) -> Vec<Effect>`、`pub struct PanelNumbers`（统计面板的数：路径、往返、丢包、接收码率、帧率、玻璃到玻璃、采集→收到、解码、上屏、迟到、作废、序号）、`pub fn format_panel(&PanelNumbers) -> String`
  - `yq_app_desktop::stream_panel`：`pub type SharedPanel = Rc<RefCell<PanelState>>`、`pub type EffectSink = Rc<RefCell<dyn FnMut(Effect)>>`、`pub const TOOLBAR_DWELL: Duration = 400 ms`、`pub fn show(ui: &StreamWindow, state: &PanelState)`、`pub fn attach_panel(ui: &StreamWindow, panel: SharedPanel, fullscreen: Rc<dyn Fn(bool)>, text_out: Option<SharedCapture>, effects: EffectSink)`——界面线程上调一次；全屏是窗口自己的事，由 `fullscreen` 闭包去做；文字框发出去的文字交给 `text_out` 的采集（`send_text`，它编序号、切段），只读会话没有采集，传 `None`；其余效果交给 `effects`
  - `stream_input::attach` 多注册一个回调（`on_typing_changed`）
  - `.slint`（Task 10 的那版之上）：`in-out property <bool> toolbar-shown / stats-shown / about-shown / clipboard-on / typing`，`in property <bool> read-only`，`in property <string> notice / panel-text / pin-alert-text`；回调 `top-edge(bool)`、`typing-changed(bool)`、`toggle-fullscreen()`、`toggle-clipboard()`、`toggle-stats()`、`show-about()`、`close-about()`、`disconnect()`、`send-text(string)`、`trust-key()`、`cancel-key()`。生成代码里的名字是下划线式：`on_top_edge`、`on_typing_changed`、`on_toggle_fullscreen`、`on_toggle_clipboard`、`on_toggle_stats`、`on_show_about`、`on_close_about`、`on_disconnect`、`on_send_text`、`on_trust_key`、`on_cancel_key`，`get_/set_toolbar_shown`、`set_stats_shown`、`set_about_shown`、`set_clipboard_on`、`set_read_only`、`set_notice`、`set_panel_text`、`set_pin_alert_text`、`get_typing`
- 规则:
  - 只读会话（`control` 为假）没有剪贴板开关可动：`ToggleClipboard` 不产生效果，`clipboard_on` 不变（被控端在核心里就拒收只读会话的剪贴板流，Task 3）。
  - `SendText` 去掉首尾空白，空的不发；发出的文字由 `attach_panel` 直接交给采集，不经过 `effects`（文字框交出文字时还有焦点，走的是 `Capture::send_text`，不是输入法的 `commit_text`）。
  - `on_disconnect`、`on_trust_key`、`on_cancel_key` 这三个回调由 Task 13 接（它们要会话和连接过程）；这一步的测试不碰它们。

- [ ] **Step 1: 写失败的测试**

`crates/yq-core/src/panel.rs` 里的单元测试（不开窗口）:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolbar_actions_toggle_their_flag_and_name_their_effect() {
        let mut state = PanelState {
            control: true,
            ..PanelState::default()
        };
        assert_eq!(
            apply(&mut state, Action::ToggleFullscreen),
            [Effect::Fullscreen(true)]
        );
        assert!(state.fullscreen);
        assert_eq!(
            apply(&mut state, Action::ToggleFullscreen),
            [Effect::Fullscreen(false)]
        );
        assert_eq!(
            apply(&mut state, Action::ToggleClipboard),
            [Effect::ClipboardSync(false)]
        );
        assert!(!state.clipboard_on);
        assert!(apply(&mut state, Action::ToggleStats).is_empty());
        assert!(state.stats_shown);
        assert!(apply(&mut state, Action::ShowAbout).is_empty());
        assert!(state.about_shown);
        assert!(apply(&mut state, Action::CloseAbout).is_empty());
        assert!(!state.about_shown);
    }

    #[test]
    fn a_view_only_session_ignores_the_clipboard_switch_and_the_text_entry() {
        let mut state = PanelState::default();
        assert!(apply(&mut state, Action::ToggleClipboard).is_empty());
        assert!(
            state.clipboard_on,
            "the switch moved for a view-only session"
        );
        assert!(apply(&mut state, Action::SendText("  你好 ".into())).is_empty());
        state.control = true;
        assert!(apply(&mut state, Action::SendText("  \n".into())).is_empty());
        assert_eq!(
            apply(&mut state, Action::SendText("  你好 \n".into())),
            [Effect::SendText("你好".into())]
        );
    }

    #[test]
    fn the_panel_shows_every_number_and_a_dash_where_there_is_none() {
        let mut numbers = PanelNumbers {
            path: "直连",
            decoded_bytes_per_sec: 5_000_000,
            fps: 60.0,
            late: 2,
            dropped_stale: 3,
            last_seq: 1234,
            ..PanelNumbers::default()
        };
        let text = format_panel(&numbers);
        assert!(text.contains("路径        直连"));
        assert!(text.contains("接收码率    40.0 Mbit/s"));
        assert!(text.contains("玻璃到玻璃  — ms"));
        assert!(text.contains("迟到/作废   2 / 3 帧"));
        assert!(text.contains("序号        1234"));
        numbers.rtt_ms = Some(0.75);
        numbers.lost_fraction = Some(0.0);
        numbers.glass_to_glass_p50_ns = Some(10_870_000);
        let text = format_panel(&numbers);
        assert!(text.contains("往返        0.75 ms"));
        assert!(text.contains("丢包        0.00 %"));
        assert!(text.contains("玻璃到玻璃  10.9 ms"));
    }
}
```

`crates/yq-app-desktop/tests/ui_stream_headless.rs`：在文件顶部的导入里加两行，然后在文件末尾追加工具栏的测试（8 个）:

```rust
use yq_app_desktop::stream_panel::{attach_panel, TOOLBAR_DWELL};
use yq_core::panel::{Effect, PanelState};
```

```rust
/// Lets a timer come due and runs it (there is no event loop here).
fn wait_for_timers(wait: std::time::Duration) {
    std::thread::sleep(wait + std::time::Duration::from_millis(50));
    slint::platform::update_timers_and_animations();
}

/// A key event. `text` is the character typed, or one of
/// `slint::platform::Key` for the special keys.
fn key(ui: &StreamWindow, pressed: bool, text: impl Into<slint::SharedString>) {
    send(
        ui,
        if pressed {
            slint::platform::WindowEvent::KeyPressed { text: text.into() }
        } else {
            slint::platform::WindowEvent::KeyReleased { text: text.into() }
        },
    );
}

/// What the panel glue handed out.
#[derive(Default)]
struct Seen {
    fullscreen: Mutex<Vec<bool>>,
    effects: Mutex<Vec<Effect>>,
}

/// `text_out` is the capture the text entry's text goes to (`None`: read-only).
fn with_panel(
    ui: &StreamWindow,
    state: PanelState,
    text_out: Option<SharedCapture>,
    seen: &Arc<Seen>,
) {
    attach_panel(
        ui,
        Rc::new(RefCell::new(state)),
        {
            let seen = Arc::clone(seen);
            Rc::new(move |on: bool| seen.fullscreen.lock().unwrap().push(on))
        },
        text_out,
        {
            let seen = Arc::clone(seen);
            Rc::new(RefCell::new(move |effect: Effect| {
                seen.effects.lock().unwrap().push(effect)
            }))
        },
    );
}

#[test]
fn the_toolbar_comes_up_after_a_rest_on_the_top_edge_and_leaves_with_the_pointer() {
    on_ui_thread(|| {
        let (ui, recorder, capture) = capturing();
        let seen = Arc::new(Seen::default());
        with_panel(&ui, PanelState::default(), Some(capture), &seen);
        assert!(!ui.get_toolbar_shown());
        move_to(&ui, point(960.0, 1.0));
        // At the edge the picture still gets its events: the remote cursor
        // follows all the way to the top.
        assert_eq!(recorder.kinds(), [InputKind::MouseMove { x: 32768, y: 61 }]);
        assert!(
            !ui.get_toolbar_shown(),
            "the toolbar came up before the pointer had rested"
        );
        wait_for_timers(TOOLBAR_DWELL);
        assert!(
            ui.get_toolbar_shown(),
            "resting on the top edge did not show the toolbar"
        );
        // Over the toolbar itself the picture gets no events, so it stays.
        move_to(&ui, point(960.0, 14.0));
        assert!(
            ui.get_toolbar_shown(),
            "the toolbar hid while the pointer was on it"
        );
        move_to(&ui, point(960.0, 540.0));
        assert!(
            !ui.get_toolbar_shown(),
            "moving back over the picture did not hide it"
        );
        assert_eq!(
            recorder.kinds()[1..],
            [InputKind::MouseMove { x: 32768, y: 32768 }]
        );
    });
}

#[test]
fn a_passing_touch_of_the_top_edge_does_not_raise_the_toolbar() {
    on_ui_thread(|| {
        let (ui, _recorder, capture) = capturing();
        let seen = Arc::new(Seen::default());
        with_panel(&ui, PanelState::default(), Some(capture), &seen);
        move_to(&ui, point(960.0, 1.0));
        move_to(&ui, point(960.0, 60.0));
        wait_for_timers(TOOLBAR_DWELL);
        assert!(
            !ui.get_toolbar_shown(),
            "the toolbar came up after the pointer had left the edge"
        );
    });
}

#[test]
fn clicks_on_the_top_edge_reach_the_capture_too() {
    on_ui_thread(|| {
        let (ui, recorder, _capture) = capturing();
        let edge = point(480.0, 1.0);
        button(&ui, edge, slint::language::PointerEventButton::Left, true);
        button(&ui, edge, slint::language::PointerEventButton::Left, false);
        assert_eq!(
            recorder.kinds(),
            [
                InputKind::MouseMove { x: 16384, y: 61 },
                InputKind::MouseButton {
                    button: MouseButton::Left,
                    down: true,
                    x: 16384,
                    y: 61,
                },
                InputKind::MouseButton {
                    button: MouseButton::Left,
                    down: false,
                    x: 16384,
                    y: 61,
                },
            ]
        );
    });
}

#[test]
fn the_toolbar_switches_act_on_the_panel_and_report_their_effects() {
    on_ui_thread(|| {
        let ui = window();
        let seen = Arc::new(Seen::default());
        with_panel(
            &ui,
            PanelState {
                control: true,
                ..PanelState::default()
            },
            None,
            &seen,
        );
        ui.invoke_toggle_stats();
        assert!(ui.get_stats_shown());
        ui.invoke_toggle_stats();
        assert!(!ui.get_stats_shown());
        ui.invoke_toggle_clipboard();
        assert!(!ui.get_clipboard_on());
        ui.invoke_show_about();
        assert!(ui.get_about_shown());
        ui.invoke_close_about();
        assert!(!ui.get_about_shown());
        ui.invoke_toggle_fullscreen();
        assert_eq!(*seen.fullscreen.lock().unwrap(), [true]);
        assert_eq!(
            *seen.effects.lock().unwrap(),
            [Effect::ClipboardSync(false)]
        );
    });
}

#[test]
fn a_view_only_session_ignores_the_clipboard_switch() {
    on_ui_thread(|| {
        let ui = window();
        let seen = Arc::new(Seen::default());
        with_panel(&ui, PanelState::default(), None, &seen);
        ui.invoke_toggle_clipboard();
        assert!(ui.get_clipboard_on());
        assert!(seen.effects.lock().unwrap().is_empty());
    });
}

#[test]
fn the_about_dialog_stops_clicks_on_the_picture() {
    on_ui_thread(|| {
        let (ui, recorder, _capture) = capturing();
        let centre = point(960.0, 540.0);
        ui.set_about_shown(true);
        button(&ui, centre, slint::language::PointerEventButton::Left, true);
        button(
            &ui,
            centre,
            slint::language::PointerEventButton::Left,
            false,
        );
        assert!(
            recorder.kinds().is_empty(),
            "a click went through the About dialog"
        );
        ui.set_about_shown(false);
        move_to(&ui, point(10.0, 10.0));
        assert_eq!(recorder.kinds(), [InputKind::MouseMove { x: 341, y: 607 }]);
    });
}

#[test]
fn the_pin_alert_stops_clicks_on_the_picture() {
    on_ui_thread(|| {
        let (ui, recorder, _capture) = capturing();
        let centre = point(960.0, 540.0);
        ui.set_pin_alert_text("被控端的身份变了".into());
        button(&ui, centre, slint::language::PointerEventButton::Left, true);
        assert!(
            recorder.kinds().is_empty(),
            "a click went through the pin alert"
        );
    });
}

#[test]
fn the_text_entry_takes_the_focus_and_its_text_goes_to_the_capture() {
    on_ui_thread(|| {
        let (ui, recorder, capture) = capturing();
        let seen = Arc::new(Seen::default());
        with_panel(
            &ui,
            PanelState {
                control: true,
                ..PanelState::default()
            },
            Some(capture),
            &seen,
        );
        assert!(!ui.get_typing());
        move_to(&ui, point(960.0, 1.0));
        wait_for_timers(TOOLBAR_DWELL);
        assert!(ui.get_toolbar_shown());
        // The entry sits in the toolbar after three buttons, whose widths
        // depend on the fonts: click along the toolbar's row until the entry
        // has the focus. The row is walked from well inside the toolbar: a
        // step outside it would land on the picture and hide the toolbar.
        // The buttons on the way are toggled by those clicks; this test
        // does not look at the panel state, and the scan stops before the
        // two buttons that follow the entry.
        for x in (760..1150).step_by(4) {
            button(
                &ui,
                point(x as f32, 14.0),
                slint::language::PointerEventButton::Left,
                true,
            );
            button(
                &ui,
                point(x as f32, 14.0),
                slint::language::PointerEventButton::Left,
                false,
            );
            if ui.get_typing() {
                break;
            }
        }
        assert!(ui.get_typing(), "the text entry never got the focus");
        // Taking the focus tells the capture, which lifts what the controlled
        // side was holding.
        assert_eq!(
            recorder.kinds(),
            [
                InputKind::MouseMove { x: 32768, y: 61 },
                InputKind::ReleaseAll
            ]
        );
        for text in ["你", "好"] {
            key(&ui, true, text);
            key(&ui, false, text);
        }
        key(&ui, true, slint::platform::Key::Return);
        key(&ui, false, slint::platform::Key::Return);
        // Enter hands the text to the toolbar, which gives it to the
        // capture although the entry still has the focus at that moment,
        // and then gives up the focus. The keys typed before it stayed
        // local.
        assert_eq!(
            recorder.kinds(),
            [
                InputKind::MouseMove { x: 32768, y: 61 },
                InputKind::ReleaseAll,
                InputKind::Text("你好".into()),
            ]
        );
        assert!(!ui.get_typing());
        assert!(
            !seen
                .effects
                .lock()
                .unwrap()
                .iter()
                .any(|effect| matches!(effect, Effect::SendText(_))),
            "the text went to the effect sink instead of the capture"
        );
        // With the focus gone the pointer's next move over the picture
        // hides the toolbar again.
        move_to(&ui, point(960.0, 540.0));
        assert!(!ui.get_toolbar_shown());
    });
}
```

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core -j 6 --lib && timeout 900 cargo test -p yq-app-desktop -j 6 --test ui_stream_headless`
Expected: `yq-core` 编译失败，报 `panel` 模块不存在；`yq-app-desktop` 的界面测试编译失败，报 `stream_panel`、`TOOLBAR_DWELL`、`PanelState` 找不到。

- [ ] **Step 3: 实现**

`crates/yq-core/src/panel.rs`（草稿工程里跑过：3 个单元测试通过，clippy 零警告）:

```rust
/// What the stream window's toolbar and panels show. The glue copies it
/// into the `.slint` properties after every action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanelState {
    pub fullscreen: bool,
    pub stats_shown: bool,
    pub about_shown: bool,
    pub clipboard_on: bool,
    /// Whether this session may control the controlled side.
    pub control: bool,
}

impl Default for PanelState {
    fn default() -> Self {
        Self {
            fullscreen: false,
            stats_shown: false,
            about_shown: false,
            clipboard_on: true,
            control: false,
        }
    }
}

/// Something the user asked for in the toolbar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    ToggleFullscreen,
    ToggleStats,
    ShowAbout,
    CloseAbout,
    ToggleClipboard,
    /// Enter in the toolbar's text entry.
    SendText(String),
}

/// What an action changes outside the panel state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    Fullscreen(bool),
    ClipboardSync(bool),
    SendText(String),
}

/// Applies one action; returns what it changes outside the panel.
pub fn apply(state: &mut PanelState, action: Action) -> Vec<Effect> {
    match action {
        Action::ToggleFullscreen => {
            state.fullscreen = !state.fullscreen;
            vec![Effect::Fullscreen(state.fullscreen)]
        }
        Action::ToggleStats => {
            state.stats_shown = !state.stats_shown;
            Vec::new()
        }
        Action::ShowAbout => {
            state.about_shown = true;
            Vec::new()
        }
        Action::CloseAbout => {
            state.about_shown = false;
            Vec::new()
        }
        Action::ToggleClipboard => {
            // A view-only session never syncs the clipboard: the controlled
            // side refuses it in the core, so the switch has nothing to do.
            if !state.control {
                return Vec::new();
            }
            state.clipboard_on = !state.clipboard_on;
            vec![Effect::ClipboardSync(state.clipboard_on)]
        }
        Action::SendText(text) => {
            // A view-only session has nowhere to send text, like the clipboard.
            let text = text.trim().to_string();
            if !state.control || text.is_empty() {
                Vec::new()
            } else {
                vec![Effect::SendText(text)]
            }
        }
    }
}

/// The text of the statistics panel.
pub fn format_panel(panel: &PanelNumbers) -> String {
    let ms = |ns: Option<u64>| {
        ns.map_or_else(|| "—".to_string(), |ns| format!("{:.1}", ns as f64 / 1e6))
    };
    format!(
        "路径        {}\n往返        {}\n丢包        {}\n接收码率    {:.1} Mbit/s\n帧率        {:.1} fps\n玻璃到玻璃  {} ms\n采集→收到   {} ms\n解码        {} ms\n上屏        {} ms\n迟到/作废   {} / {} 帧\n序号        {}",
        panel.path,
        panel
            .rtt_ms
            .map_or_else(|| "—".to_string(), |ms| format!("{ms:.2} ms")),
        panel
            .lost_fraction
            .map_or_else(|| "—".to_string(), |lost| format!("{:.2} %", lost * 100.0)),
        panel.decoded_bytes_per_sec as f64 * 8.0 / 1e6,
        panel.fps,
        ms(panel.glass_to_glass_p50_ns),
        ms(panel.capture_to_recv_p50_ns),
        ms(panel.decode_p50_ns),
        ms(panel.render_p50_ns),
        panel.late,
        panel.dropped_stale,
        panel.last_seq,
    )
}

/// The numbers the statistics panel shows (filled in by the glue from the
/// receiver snapshot and the connection info).
#[derive(Clone, Debug, Default)]
pub struct PanelNumbers {
    pub path: &'static str,
    pub rtt_ms: Option<f64>,
    pub lost_fraction: Option<f32>,
    pub decoded_bytes_per_sec: u64,
    pub fps: f32,
    pub glass_to_glass_p50_ns: Option<u64>,
    pub capture_to_recv_p50_ns: Option<u64>,
    pub decode_p50_ns: Option<u64>,
    pub render_p50_ns: Option<u64>,
    /// From the receiver report (`u64` there, as here).
    pub late: u64,
    pub dropped_stale: u64,
    pub last_seq: u64,
}
```

`crates/yq-app-desktop/src/stream_panel.rs`（和下面这版 `.slint`、`stream_input.rs` 的改动一起在草稿工程里跑过：8 个无窗口界面测试通过）:

```rust
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use slint::ComponentHandle as _;

use yq_core::panel::{Action, Effect, PanelState, apply};

use crate::stream_input::SharedCapture;
use crate::ui::StreamWindow;

pub type SharedPanel = Rc<RefCell<PanelState>>;
pub type EffectSink = Rc<RefCell<dyn FnMut(Effect)>>;

/// How long the pointer rests on the top edge before the toolbar appears.
/// A pointer on its way somewhere else passes the edge in a few
/// milliseconds; without this pause every trip to the remote screen's top
/// would raise the toolbar into the pointer's path.
pub const TOOLBAR_DWELL: Duration = Duration::from_millis(400);

/// Copies the panel state into the window's properties.
pub fn show(ui: &StreamWindow, state: &PanelState) {
    ui.set_stats_shown(state.stats_shown);
    ui.set_about_shown(state.about_shown);
    ui.set_clipboard_on(state.clipboard_on);
}

/// Wires the toolbar and the two dialogs to the panel state. Two effects
/// need nothing but the window and are applied here: `fullscreen` (a window
/// property) and the text entry's text, which goes to `text_out` through the
/// capture (it numbers and splits it) — `None` when there is no capture (a
/// read-only session, where the entry does nothing anyway). The other
/// effects go to `effects`. Runs on the UI thread, once the window exists.
pub fn attach_panel(
    ui: &StreamWindow,
    panel: SharedPanel,
    fullscreen: Rc<dyn Fn(bool)>,
    text_out: Option<SharedCapture>,
    effects: EffectSink,
) {
    fn act(
        ui: Option<&StreamWindow>,
        panel: &SharedPanel,
        fullscreen: &Rc<dyn Fn(bool)>,
        text_out: &Option<SharedCapture>,
        effects: &EffectSink,
        action: Action,
    ) {
        let produced = {
            let mut state = panel.borrow_mut();
            apply(&mut state, action)
        };
        if let Some(ui) = ui {
            show(ui, &panel.borrow());
        }
        for effect in produced {
            match effect {
                Effect::Fullscreen(on) => fullscreen(on),
                // The entry still has the focus here: the toolbar hands the
                // text over on `accepted` and clears the focus right after.
                // So this is `send_text`, not `commit_text` (which belongs
                // to input methods and stays silent while the entry types).
                Effect::SendText(text) => {
                    if let Some(capture) = text_out {
                        capture.borrow_mut().send_text(&text, yq_core::clock::monotonic_ns());
                    }
                }
                other => (effects.borrow_mut())(other),
            }
        }
    }

    let weak = ui.as_weak();
    {
        let (at_edge, dwell, weak) =
            (Rc::new(Cell::new(false)), Rc::new(slint::Timer::default()), weak.clone());
        ui.on_top_edge(move |now: bool| {
            let was = at_edge.replace(now);
            if !now {
                dwell.stop();
            } else if !was {
                let (at_edge, weak) = (Rc::clone(&at_edge), weak.clone());
                dwell.start(
                    slint::TimerMode::SingleShot,
                    TOOLBAR_DWELL,
                    move || {
                        // Still at the edge, and not up already.
                        if at_edge.get() && let Some(ui) = weak.upgrade() && !ui.get_toolbar_shown() {
                            ui.set_toolbar_shown(true);
                        }
                    },
                );
            }
        });
    }
    // Every callback holds its own clones and a weak handle to the window:
    // a callback that borrowed the component would keep it alive.
    macro_rules! wire {
        ($register:ident, $action:expr) => {{
            let (panel, effects, fullscreen, text_out, weak) = (
                Rc::clone(&panel),
                Rc::clone(&effects),
                Rc::clone(&fullscreen),
                text_out.clone(),
                weak.clone(),
            );
            ui.$register(move || {
                act(weak.upgrade().as_ref(), &panel, &fullscreen, &text_out, &effects, $action)
            });
        }};
    }
    wire!(on_toggle_fullscreen, Action::ToggleFullscreen);
    wire!(on_toggle_stats, Action::ToggleStats);
    wire!(on_show_about, Action::ShowAbout);
    wire!(on_close_about, Action::CloseAbout);
    wire!(on_toggle_clipboard, Action::ToggleClipboard);
    {
        let (panel, effects, fullscreen, text_out, weak) = (
            Rc::clone(&panel),
            Rc::clone(&effects),
            Rc::clone(&fullscreen),
            text_out.clone(),
            weak.clone(),
        );
        ui.on_send_text(move |text| {
            act(
                weak.upgrade().as_ref(),
                &panel,
                &fullscreen,
                &text_out,
                &effects,
                Action::SendText(text.to_string()),
            )
        });
    }
}
```

`crates/yq-app-desktop/src/stream_input.rs` 的 `attach` 里，在 `install_filter_when_ready(ui.as_weak());` 之前加:

```rust
    {
        let capture = Rc::clone(&capture);
        ui.on_typing_changed(move |typing| {
            capture.borrow_mut().typing(typing, yq_core::clock::monotonic_ns());
        });
    }
```

`crates/yq-app-desktop/ui/stream_window.slint` 换成下面这版（Task 10 的采集面之下加了触发条、工具栏和几个面板）:

```slint
// 主控端串流窗口（计划 B 的完整形态，供编译核实）：画面铺满窗口；顶边 3px
// 的触发条呼出浮动工具栏；右上角一行紧凑统计；可选的统计面板、提示条、
// 只读标记、关于和公钥告警。
import { Button, AboutSlint } from "std-widgets.slint";

export component StreamWindow inherits Window {
    title: "YQdesk";
    background: black;

    in-out property <image> frame;
    in-out property <string> stats;
    in-out property <string> status;

    // ---- 采集（Task 10）----
    in property <bool> input-enabled: true;
    callback pointer-seen(length, length, length, length, PointerEventKind, PointerEventButton);
    callback scroll-seen(length, length, length, length, length, length);

    // ---- 工具栏与面板（Task 11）----
    in-out property <bool> toolbar-shown;
    in-out property <bool> stats-shown;
    in-out property <bool> about-shown;
    in-out property <bool> clipboard-on;
    in property <bool> read-only: false;
    in property <string> notice;
    in property <string> panel-text;
    in property <string> pin-alert-text;
    callback toggle-fullscreen();
    callback toggle-clipboard();
    callback toggle-stats();
    callback show-about();
    callback close-about();
    callback disconnect();
    callback send-text(string);
    callback trust-key();
    callback cancel-key();
    // 指针到了顶边触发条上（true），或回到画面上（false）。停满一小会儿工具栏
    // 才出来，计时在 Rust 里（stream_panel.rs）。
    callback top-edge(bool);
    // 工具栏的文字输入框有焦点：按键和输入法的文字归它，不发给被控端（见 stream_input.rs）。
    in-out property <bool> typing: text-input.has-focus;
    callback typing-changed(bool);

    changed typing => { root.typing-changed(self.typing); }

    // 画面出来之前居中显示 status；第一帧到达后它被画面盖住。
    Text {
        text: root.status;
        color: white;
        font-size: 16px;
        width: 100%;
        height: 100%;
        vertical-alignment: center;
        horizontal-alignment: center;
    }

    Image {
        source: root.frame;
        width: 100%;
        height: 100%;
    }

    // 采集面：指针事件和滚轮都从这里转给 Rust。键盘不走 Slint（扫描码经
    // winit 的事件钩子取，见 stream_input.rs）。
    pad := TouchArea {
        width: 100%;
        height: 100%;

        pointer-event(event) => {
            if (root.input-enabled) {
                if (event.kind == PointerEventKind.move) {
                    // 指针回到画面里：它离开了顶边和工具栏（在那两处时事件到不了这里）。
                    // 正在输入文字时不收工具栏：收了焦点就没了。
                    root.top-edge(false);
                    if (root.toolbar-shown && !root.typing) {
                        root.toolbar-shown = false;
                    }
                }
                root.pointer-seen(self.mouse-x, self.mouse-y, self.width, self.height, event.kind, event.button);
            }
        }
        scroll-event(event) => {
            if (root.input-enabled) {
                root.scroll-seen(self.mouse-x, self.mouse-y, self.width, self.height, event.delta-x, event.delta-y);
            }
            return accept;
        }
    }

    // 顶边触发条：指针停在这里一小会儿，工具栏就出来。这一条上的指针事件
    // 照常转给采集——远端画面最上面的 3 像素仍然点得到，光标也跟得到。
    trigger := TouchArea {
        x: 0;
        y: 0;
        width: 100%;
        height: 3px;

        pointer-event(event) => {
            if (root.input-enabled) {
                root.pointer-seen(self.mouse-x, self.mouse-y, root.width, root.height, event.kind, event.button);
            }
            if (event.kind == PointerEventKind.move) {
                root.top-edge(true);
            }
        }
        scroll-event(event) => {
            if (root.input-enabled) {
                root.scroll-seen(self.mouse-x, self.mouse-y, root.width, root.height, event.delta-x, event.delta-y);
            }
            return accept;
        }
    }

    // 浮动工具栏。不显示时只是不可见（不可见的元素不接指针事件），这样它的
    // 文字输入框的焦点状态从外面看得到。
    toolbar := Rectangle {
        visible: root.toolbar-shown;
        x: (parent.width - self.width) / 2;
        y: 3px;
        width: bar-layout.preferred-width;
        height: bar-layout.preferred-height;
        background: rgba(24, 24, 24, 0.88);
        border-radius: 6px;

        // 整块接住指针：按钮之间的空隙和四周的留白也不漏给画面——漏了的话
        // 指针一进空隙工具栏就收起，落在空隙上的点击还会发到被控端。
        TouchArea { }

        bar-layout := HorizontalLayout {
            padding: 4px;
            spacing: 6px;

            Button {
                text: "全屏";
                clicked => { root.toggle-fullscreen(); }
            }
            Button {
                text: root.clipboard-on ? "剪贴板：开" : "剪贴板：关";
                clicked => { root.toggle-clipboard(); }
            }
            Button {
                text: "统计";
                clicked => { root.toggle-stats(); }
            }
            // 用 TextInput 直接拼而不用 std-widgets 的 LineEdit：后者不暴露
            // 有没有焦点，而按键该不该发给被控端取决于它。
            Rectangle {
                width: 220px;
                height: 28px;
                background: #202020;
                border-radius: 4px;
                border-color: text-input.has-focus ? #2aa5ff : #606060;
                border-width: 1px;
                clip: true;

                text-input := TextInput {
                    x: 8px;
                    width: parent.width - 16px;
                    height: 100%;
                    color: white;
                    font-size: 13px;
                    vertical-alignment: center;
                    single-line: true;
                    accepted => {
                        root.send-text(self.text);
                        self.text = "";
                        self.clear-focus();
                    }
                }

                // 占位文字（TextInput 自己没有这个属性；文字不接指针事件）
                if text-input.text == "": Text {
                    x: 8px;
                    width: parent.width - 16px;
                    height: 100%;
                    text: "输入文字，回车发送";
                    color: #909090;
                    font-size: 13px;
                    vertical-alignment: center;
                }
            }
            Button {
                text: "关于";
                clicked => { root.show-about(); }
            }
            Button {
                text: "断开";
                clicked => { root.disconnect(); }
            }
        }
    }

    // 右上角一行紧凑统计（计划 A 的浮层）
    Rectangle {
        x: parent.width - self.width - 8px;
        y: 8px;
        width: overlay-text.preferred-width + 16px;
        height: overlay-text.preferred-height + 12px;
        background: rgba(0, 0, 0, 0.55);
        border-radius: 6px;

        overlay_text := Text {
            text: root.stats;
            color: white;
            x: 8px;
            y: 6px;
            font-size: 13px;
        }
    }

    // 只读标记
    if root.read-only: Text {
        x: 8px;
        y: 10px;
        text: "只读";
        color: #ffb000;
        font-size: 13px;
    }

    // 提示条（画面中断、等待恢复）
    if root.notice != "": Rectangle {
        x: (parent.width - self.width) / 2;
        y: parent.height / 2 - 20px;
        width: notice-text.preferred-width + 24px;
        height: notice-text.preferred-height + 12px;
        background: rgba(0, 0, 0, 0.7);
        border-radius: 6px;

        notice-text := Text {
            x: 12px;
            y: 6px;
            text: root.notice;
            color: white;
            font-size: 14px;
        }
    }

    // 统计面板（不挡指针：面板上按下、移动都落回采集面）
    if root.stats-shown: Rectangle {
        x: parent.width - self.width - 8px;
        y: 48px;
        width: panel-text.preferred-width + 16px;
        height: panel-text.preferred-height + 12px;
        background: rgba(0, 0, 0, 0.7);
        border-radius: 6px;

        panel-text := Text {
            x: 8px;
            y: 6px;
            text: root.panel-text;
            color: white;
            font-size: 13px;
        }
    }

    // 关于（模态：盖住整个窗口，挡住落在画面上的点击）
    if root.about-shown: Rectangle {
        width: 100%;
        height: 100%;
        background: rgba(0, 0, 0, 0.6);

        TouchArea {
            width: 100%;
            height: 100%;
        }

        VerticalLayout {
            alignment: center;
            HorizontalLayout {
                alignment: center;
                Rectangle {
                    width: about-col.preferred-width;
                    height: about-col.preferred-height;
                    background: #202020;
                    border-radius: 8px;
                    border-color: gray;
                    border-width: 1px;

                    about-col := VerticalLayout {
                        padding: 16px;
                        spacing: 10px;
                        Text {
                            text: "YQdesk";
                            font-size: 20px;
                            font-weight: 700;
                            color: white;
                        }
                        Text {
                            text: "Windows 对 Windows 的远程桌面（第 1 步）";
                            color: #c0c0c0;
                        }
                        AboutSlint { }
                        Button {
                            text: "关闭";
                            clicked => { root.close-about(); }
                        }
                    }
                }
            }
        }
    }

    // 公钥变化的告警（模态）
    if root.pin-alert-text != "": Rectangle {
        width: 100%;
        height: 100%;
        background: rgba(0, 0, 0, 0.6);

        TouchArea {
            width: 100%;
            height: 100%;
        }

        VerticalLayout {
            alignment: center;
            HorizontalLayout {
                alignment: center;
                Rectangle {
                    width: alert-col.preferred-width;
                    height: alert-col.preferred-height;
                    background: #202020;
                    border-radius: 8px;
                    border-color: #ffb000;
                    border-width: 1px;

                    alert-col := VerticalLayout {
                        padding: 16px;
                        spacing: 10px;
                        Text {
                            text: "被控端的身份变了";
                            font-size: 16px;
                            font-weight: 700;
                            color: #ffb000;
                        }
                        Text {
                            text: root.pin-alert-text;
                            color: white;
                            width: 420px;
                            wrap: word-wrap;
                        }
                        HorizontalLayout {
                            spacing: 8px;
                            Button {
                                text: "信任并连接";
                                clicked => { root.trust-key(); }
                            }
                            Button {
                                text: "取消";
                                clicked => { root.cancel-key(); }
                            }
                        }
                    }
                }
            }
        }
    }
}
```

- `yq-core/src/lib.rs`：`pub mod panel;`；`yq-app-desktop/src/lib.rs`：`pub mod stream_panel;`。两个 crate 都不加依赖。

- [ ] **Step 4: 跑测试，确认通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core -j 6 --lib && timeout 900 cargo test -p yq-app-desktop -j 6 && cargo fmt --all && cargo clippy -p yq-core -p yq-app-desktop -j 6 --all-targets -- -D warnings`
Expected: `yq-core` 多 3 个单元测试；`ui_stream_headless` 的 10 个测试全部通过（Task 10 的 2 个加这里的 8 个）；桌面测试照旧只编译；无警告。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-core crates/yq-app-desktop
git commit -m "feat(app): the stream window's toolbar, panels, About and text entry"
```

---

---

### Task 12: 被控端的授权提示

被控端的主窗口在有人拿着有效票据来连时变成一个提示：谁在连（对方节点公钥的缩写）、要什么权限，三个按钮——允许控制、仅允许观看、拒绝。30 秒没人动按拒绝处理（核心已经这么做了，界面只需把提示收起来）。命令行 `--auto-accept view|control` 跳过提示，只给基准和测试用。

**Files:**
- Modify: `crates/yq-app-desktop/ui/main_window.slint`、`crates/yq-app-desktop/src/ui.rs`、`crates/yq-app-desktop/src/lib.rs`、`crates/yq-app-desktop/src/controlled.rs`、`crates/yq-app-desktop/Cargo.toml`（`iroh` 从开发依赖挪到依赖）、`crates/yq-app-desktop/tests/cli.rs`、`crates/yq-app-desktop/tests/app_smoke.rs`

**Interfaces:**
- Consumes: Task 2 的 `accept_controller_with`、`ConnectRequest`、`Decision`、`AUTHORIZE_TIMEOUT`；`yq_core::protocol::{permission, RejectReason}`；`iroh::EndpointId`。
- Produces:
  - `main_window.slint`：`in-out property <bool> prompting;`、`in-out property <string> prompt-text;`，回调 `allow-control()`、`allow-view()`、`reject()`。`prompting` 为真时窗口显示提示面板（标题"有主控端请求连接"、`prompt-text`、三个按钮），票据那一组控件藏起来；为假时恢复原样
  - `MainWindowHandle`：`set_prompting(&self, bool)`、`set_prompt_text(&self, String)`、`on_allow_control(&self, impl Fn() + 'static)`、`on_allow_view(..)`、`on_reject(..)`（前两个可从任意线程调，后三个在界面线程上调——与现有句柄的约定一致）
  - `yq_app_desktop::AutoAccept`（`#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum AutoAccept { Off, View, Control }`）；`ControlledArgs` 加 `#[arg(long, default_value = "off")] pub auto_accept: String`，`ControlledOpts` 加 `pub auto_accept: AutoAccept`；取值 `off`、`view`、`control`，别的值报"未知的 --auto-accept 值 …：可选 off（每次询问）、view（自动允许观看）或 control（自动允许控制）"
  - `crates/yq-app-desktop/src/controlled.rs` 里的私有函数 `short_id(&EndpointId) -> String`（只有授权提示用它；主控端的公钥告警显示的是两个完整的公钥）：公钥十六进制形式的前 8 位加"…"加后 4 位
- 权限在应用层的执行：会话建立后 `session.granted()` 不是 `permission::CONTROL` 时，被控端不启动输入通道（Task 14 负责把它接上），明细行写"只读会话"。

- [ ] **Step 1: 写失败的测试**

`crates/yq-app-desktop/tests/cli.rs` 加:

```rust
#[test]
fn the_prompt_is_on_by_default() {
    let args = expect_controlled(Cli::try_parse_from(["yq-app-desktop", "controlled"]).unwrap());
    let opts = yq_app_desktop::ControlledOpts::try_from(args).unwrap();
    assert_eq!(opts.auto_accept, yq_app_desktop::AutoAccept::Off);
}

#[test]
fn auto_accept_takes_view_or_control() {
    for (value, expected) in [("view", yq_app_desktop::AutoAccept::View), ("control", yq_app_desktop::AutoAccept::Control)] {
        let args = expect_controlled(
            Cli::try_parse_from(["yq-app-desktop", "controlled", "--auto-accept", value]).unwrap(),
        );
        assert_eq!(yq_app_desktop::ControlledOpts::try_from(args).unwrap().auto_accept, expected);
    }
}

#[test]
fn an_unknown_auto_accept_value_is_rejected_with_an_explanation() {
    let args = expect_controlled(
        Cli::try_parse_from(["yq-app-desktop", "controlled", "--auto-accept", "yes"]).unwrap(),
    );
    let err = yq_app_desktop::ControlledOpts::try_from(args).unwrap_err().to_string();
    assert!(err.contains("--auto-accept") && err.contains("off"), "{err}");
}
```

`crates/yq-app-desktop/src/controlled.rs` 里加单元测试（`#[cfg(test)] mod tests`）:

```rust
#[test]
fn short_id_keeps_the_ends_of_the_key() {
    let id = iroh::SecretKey::generate().public();
    let full = id.to_string();
    let short = short_id(&id);
    assert_eq!(short, format!("{}…{}", &full[..8], &full[full.len() - 4..]));
    assert_eq!(short.len(), 8 + '…'.len_utf8() + 4);
}

#[test]
fn prompt_answers_map_to_decisions() {
    assert_eq!(answer_to_decision(PromptAnswer::Control), Decision::Allow(permission::CONTROL));
    assert_eq!(answer_to_decision(PromptAnswer::View), Decision::Allow(permission::VIEW));
    assert_eq!(
        answer_to_decision(PromptAnswer::Reject),
        Decision::Reject(RejectReason::Unauthorized)
    );
}
```

（`PromptAnswer`、`answer_to_decision` 是本任务加的私有项，测试模块里可以访问。）

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-app-desktop -j 6`
Expected: 编译失败，报 `AutoAccept`、`auto_accept`、`short_id`、`PromptAnswer` 不存在。

- [ ] **Step 3: 界面**

- `main_window.slint`：加三个属性、三个回调。原有内容包进 `if !root.prompting: VerticalLayout { .. }`；新加 `if root.prompting: VerticalLayout { padding: 16px; spacing: 10px; .. }`，里面是标题 `Text`、`Text { text: root.prompt-text; }` 和一行三个 `Button`（"允许控制"、"仅允许观看"、"拒绝"），`clicked` 分别调三个回调。
- `ui.rs`：`MainWindowHandle` 加五个方法，照现有 `set_status` / `on_new_ticket` 的写法。

- [ ] **Step 4: 被控端接线**

- `lib.rs`：`AutoAccept`、两个结构体的字段、`TryFrom<ControlledArgs>` 里的解析。
- `crates/yq-app-desktop/Cargo.toml`：`iroh.workspace = true` 从 `[dev-dependencies]` 挪到 `[dependencies]`。`short_id` 的签名里有 `iroh::EndpointId`，而 `yq-core` 不重导出 iroh；此前应用 crate 的产品代码从不直接写 iroh 的类型，所以它只在开发依赖里。锁文件不变（两种依赖在锁文件里是同一张表）。
- `controlled.rs`：
  - `enum PromptAnswer { Control, View, Reject }`，`fn answer_to_decision(PromptAnswer) -> Decision`。
  - `run`：多建一条 `mpsc::channel::<PromptAnswer>(1)`；界面线程的 `build_ui` 多收它的发送端，把三个按钮回调接上（按钮只往通道里投一个答案，不做别的事）。
  - `flow` 里原来调 `accept_controller` 的地方换成按 `opts.auto_accept` 分支：
    - `Control`：`accept_controller_with(.., |request| async move { Decision::Allow(request.requested) })`
    - `View`：`accept_controller_with(.., |_| async { Decision::Allow(permission::VIEW) })`
    - `Off`：`accept_controller_with(.., |request| prompt(&window, request, &mut prompt_rx))`。`prompt` 是一个 `async fn`：先把通道里迟到的旧答案排空（`while prompt_rx.try_recv().is_ok() {}`），`set_prompt_text`（"来源：{short_id}\n请求的权限：{可控制|只读}"，按 `request.requested` 写），`set_prompting(true)`，然后 `tokio::time::timeout(AUTHORIZE_TIMEOUT - 1 s, prompt_rx.recv())`，拿到答案转成 `Decision`，超时回 `Reject(Unauthorized)`。核心那边有自己的 30 秒上界，这里早 1 秒收尾，保证界面先于握手结果安静下来。
  - 每次 `accept_controller_with` 返回之后（任何结果）`window.set_prompting(false)`；`set_prompting` 走 `dispatch`，在运行时线程上调没问题。
  - 会话建立后的明细行按 `session.granted()` 写"可控制会话"或"只读会话"。
- `tests/app_smoke.rs` 的 `start_controlled`：参数里加 `--auto-accept control`（否则被控端会一直等人点按钮，冒烟测试永远等不到 `TICKET` 之后的连接）。`relay_mode.rs`、`paths.rs` 不受影响。

- [ ] **Step 5: 跑测试，确认通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-app-desktop -j 6 && cargo fmt --all && cargo clippy -p yq-app-desktop --all-targets -j 6 -- -D warnings`
Expected: 新增的五个测试通过；原有测试（含 `cli.rs` 的默认值测试——它断言的 `ControlledArgs` 现在多了 `auto_accept` 字段，按新字段更新）通过；无警告。桌面测试（`#[ignore]`）留给控制者在解锁的桌面上跑：`controller_shows_a_frame_from_a_controlled_process`、`controller_exits_zero_when_the_connection_ends`。

- [ ] **Step 6: Commit**

```bash
git add crates/yq-app-desktop
git commit -m "feat(app): the controlled side asks its user before a session (view, control or refuse)"
```

---

---

### Task 13: 主控端接线 —— 权限、公钥告警、采集、剪贴板、统计面板、断开

把前面各件东西接到主控端的运行流程上：申请权限（`--permission view|control`，默认 `control`）、被控端的公钥变了先问人再连、可控制会话把串流窗口接上采集、剪贴板双向同步、统计面板和提示条每 200 ms 刷新、"断开"按钮。被控端只给观看权限时，这一侧从窗口到会话都是只读的。

两件事值得单独说明：

- **公钥告警。** 连接时被控端出示的公钥和记录里的不一样（重装系统、换数据目录，或者有人在冒充），不能默默信任，也不能只报一句错就走。`connect_trusting_new_key`：第一次连接带着 `IdentityChanged` 回来时，把两个公钥显示在窗口的模态告警里等 60 秒；人点"信任并连接"就把新公钥记下来再连一次，点"取消"、超时、没开 pin 记录（`--no-pin`）都原样返回错误。令牌不会因此泄露：核心在发出任何东西之前就核对公钥，第一次连接在令牌离开本机之前就结束了。这段逻辑在 `yq-core` 里，不依赖界面，6 个测试钉住它（其中 3 个把时钟暂停）。
- **只读会话。** 被控端授予的权限以 `session.permission()` 为准，不看自己申请了什么。不是 `CONTROL` 时：采集面不转发（`input-enabled` 为假）、窗口挂"只读"、不开输入通道、不起剪贴板同步；工具栏的剪贴板开关和文字输入框也不产生效果（Task 11）。只读会话不向被控端发任何输入或剪贴板流。

这一步的接线代码没有在草稿工程里编译过（它依赖 Task 2–12 的接口和 `yq-app-desktop` 现有的运行流程）；公钥告警的逻辑和它的测试、`panel_numbers` 的测试不在此列。实现时以编译器为准：接口名字和本文不一致，先查对应任务的"Produces"一节，再改这里的调用，不要改接口。

**Files:**
- Create: `crates/yq-core/src/transport/pin_alert.rs`
- Modify: `crates/yq-core/src/transport/mod.rs`、`crates/yq-core/Cargo.toml`、`crates/yq-app-desktop/src/lib.rs`、`crates/yq-app-desktop/src/ui.rs`、`crates/yq-app-desktop/src/controller.rs`、`crates/yq-app-desktop/tests/cli.rs`

**Interfaces:**
- Consumes: Task 2 的 `connect_controller_report`、`ControllerSession::permission`；Task 4 的 `ControllerSession::{open_input, set_clipboard_sync}`、`InputSender`；Task 5 的 `run_clipboard_sync`、`send_controller_clipboard`、`receive_controller_clipboard`；Task 6 的 `EndpointConfig::secret_key`；Task 7 的 `ConnectionInfo`、`PathKind`、`ControllerSession::connection_info`、`ReceiverSnapshot` 的四个新字段；Task 9 的 `WinClipboard`；Task 10 的 `stream_input::{attach, Capture, InputSink}`；Task 11 的 `stream_panel::{attach_panel, EffectSink}`、`yq_core::panel::{Effect, PanelNumbers, format_panel}`；Task 14 的 `controlled::load_node_key`；计划 A 的 `yq_core::pin::{PinStore, PinError, PinCheck}`、`ConnectError::IdentityChanged { pinned, presented }`、`ReceiverReport`。
- Produces:
  - `yq_core::transport::pin_alert`：`pub const PIN_ALERT_WAIT: Duration = 60 s`、`pub enum PinAnswer { Trust, Cancel }`、`pub fn pin_alert_text(pinned: &str, presented: &str) -> String`、`pub async fn connect_trusting_new_key<T, F, Fut, A>(connect: F, pins: Option<(&PinStore, &str)>, answers: UnboundedReceiver<PinAnswer>, alert: A) -> Result<T, ConnectError>`
  - `yq_app_desktop`：`pub enum PermissionArg { View, Control }`（clap 的 `ValueEnum`）；`ControllerArgs` 加 `--permission`（默认 `control`）；`ControllerOpts` 加 `pub permission: u8`
  - `StreamWindowHandle` 加：`set_notice(String)`、`set_panel_text(String)`、`set_read_only(bool)`、`set_input_enabled(bool)`、`set_pin_alert_text(String)`（任意线程）、`with_component(&self, impl FnOnce(&StreamWindow) + Send + 'static)`（把闭包排到界面线程上执行；连接之后接线用）、`on_trust_key(&self, impl Fn() + 'static)`、`on_cancel_key(..)`（界面线程上调，照 `MainWindowHandle::on_disconnect` 的写法，要给 `StreamWindowHandle` 加一个同样的私有 `register`）
- 规则:
  - 申请的权限来自命令行；能不能控制看授予的。授予 `VIEW` 时在日志里记一句，窗口状态写"已连接（只读）"。
  - 离开时（断开按钮、窗口关闭、连接结束、首帧退出都算）可控制会话先发一个 `ReleaseAll`，再停接收管线。`seq` 随便给（被控端的顺序规则只丢过期的位移）。
  - 剪贴板同步只在可控制会话里起；离开时三个任务 `abort()`。

- [ ] **Step 1: 写失败的测试**

`crates/yq-core/src/transport/pin_alert.rs` 里的单元测试（暂停的时钟）:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    use tokio::sync::mpsc;

    /// An alert recorder: `(sink to hand to the connect, what it showed)`.
    fn alert_recorder() -> (Arc<Mutex<Option<String>>>, impl FnOnce(String)) {
        let seen = Arc::new(Mutex::new(None));
        let sink = Arc::clone(&seen);
        (seen, move |text| *sink.lock().unwrap() = Some(text))
    }

    #[test]
    fn the_pin_alert_shows_both_keys_without_quotes() {
        let text = pin_alert_text("\"aaaa1111\"", "\"bbbb2222\"");
        assert!(text.contains("\"aaaa1111\"".trim_matches('"')));
        assert!(text.contains("bbbb2222"));
        assert!(!text.contains('"'));
        assert!(text.contains("有人在冒充"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_trusted_new_key_is_remembered_and_the_connect_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let store = PinStore::open(dir.path()).unwrap();
        let presented = iroh::SecretKey::generate().public();
        let pinned = iroh::SecretKey::generate().public();
        let (tx, rx) = mpsc::unbounded_channel();
        tx.send(PinAnswer::Trust).unwrap();
        let alert = alert_recorder();
        let mut calls = 0;
        let outcome: Result<(), _> = connect_trusting_new_key(
            || {
                calls += 1;
                let answer = if calls == 1 {
                    Err(ConnectError::IdentityChanged {
                        pinned: serde_json::to_string(&pinned).unwrap(),
                        presented: serde_json::to_string(&presented).unwrap(),
                    })
                } else {
                    Ok(())
                };
                async move { answer }
            },
            Some((&store, "machine")),
            rx,
            alert.1,
        )
        .await;
        assert!(outcome.is_ok(), "{outcome:?}");
        assert!(
            alert
                .0
                .lock()
                .unwrap()
                .as_deref()
                .is_some_and(|text| text.contains("公钥变了"))
        );
        assert_eq!(calls, 2);
        assert_eq!(
            store.check("machine", &presented).unwrap(),
            crate::pin::PinCheck::Known
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_cancelled_alert_returns_the_error_and_tries_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = PinStore::open(dir.path()).unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        tx.send(PinAnswer::Cancel).unwrap();
        let alert = alert_recorder();
        let mut calls = 0;
        let outcome: Result<(), _> = connect_trusting_new_key(
            || {
                calls += 1;
                let answer = Err(ConnectError::IdentityChanged {
                    pinned: "\"old\"".into(),
                    presented: "\"new\"".into(),
                });
                async move { answer }
            },
            Some((&store, "machine")),
            rx,
            alert.1,
        )
        .await;
        assert!(alert.0.lock().unwrap().is_some(), "the alert was not shown");
        assert!(matches!(outcome, Err(ConnectError::IdentityChanged { .. })));
        assert_eq!(calls, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn an_unanswered_alert_times_out_and_nothing_is_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let store = PinStore::open(dir.path()).unwrap();
        let (_tx, rx) = mpsc::unbounded_channel();
        let alert = alert_recorder();
        let started = tokio::time::Instant::now();
        let outcome: Result<(), _> = connect_trusting_new_key(
            || async {
                Err(ConnectError::IdentityChanged {
                    pinned: "\"old\"".into(),
                    presented: "\"new\"".into(),
                })
            },
            Some((&store, "machine")),
            rx,
            alert.1,
        )
        .await;
        assert!(matches!(outcome, Err(ConnectError::IdentityChanged { .. })));
        assert_eq!(tokio::time::Instant::now() - started, PIN_ALERT_WAIT);
        assert_eq!(
            store
                .check("machine", &iroh::SecretKey::generate().public())
                .unwrap(),
            crate::pin::PinCheck::New
        );
    }

    #[tokio::test]
    async fn without_a_pin_store_the_error_is_returned_as_it_is() {
        let (tx, rx) = mpsc::unbounded_channel();
        tx.send(PinAnswer::Trust).unwrap();
        let alert = alert_recorder();
        let outcome: Result<(), _> = connect_trusting_new_key(
            || async {
                Err(ConnectError::IdentityChanged {
                    pinned: "\"old\"".into(),
                    presented: "\"new\"".into(),
                })
            },
            None,
            rx,
            alert.1,
        )
        .await;
        assert!(alert.0.lock().unwrap().is_none(), "--no-pin must not ask");
        assert!(matches!(outcome, Err(ConnectError::IdentityChanged { .. })));
    }

    #[tokio::test]
    async fn a_connect_that_succeeds_is_not_asked_about() {
        let (tx, rx) = mpsc::unbounded_channel();
        let alert = alert_recorder();
        let outcome: Result<u8, _> =
            connect_trusting_new_key(|| async { Ok(7u8) }, None, rx, alert.1).await;
        assert!(alert.0.lock().unwrap().is_none());
        assert!(matches!(outcome, Ok(7)), "{outcome:?}");
        drop(tx);
    }
}
```

`crates/yq-app-desktop/tests/cli.rs` 里加（照 `controlled_accepts_explicit_values` 的写法，取 `Command::Controller` 的辅助函数自己写一个）:

```rust
#[test]
fn the_controller_asks_for_control_by_default_and_view_is_an_option() {
    let cli = Cli::parse_from(["yq-app-desktop", "controller", "TICKET some-base64"]);
    let opts = ControllerOpts::from(expect_controller(cli.command));
    assert_eq!(opts.permission, yq_core::protocol::permission::CONTROL);

    let cli = Cli::parse_from([
        "yq-app-desktop",
        "controller",
        "--permission",
        "view",
        "TICKET some-base64",
    ]);
    let opts = ControllerOpts::from(expect_controller(cli.command));
    assert_eq!(opts.permission, yq_core::protocol::permission::VIEW);

    let odd = Cli::try_parse_from(["yq-app-desktop", "controller", "--permission", "root", "T"]);
    assert!(odd.is_err(), "--permission must take view or control");
}
```

`crates/yq-app-desktop/src/controller.rs` 里加（不开窗口）:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_panel_takes_its_numbers_from_the_snapshot_and_the_connection() {
        let mut snapshot = ReceiverSnapshot::default();
        snapshot.report.late = 2;
        snapshot.report.dropped_stale = 3;
        snapshot.decoded_bytes_per_sec = 5_000_000;
        snapshot.last_seq = 1234;
        let info = ConnectionInfo {
            path: PathKind::Relay,
            rtt_ms: Some(42.0),
            lost_fraction: Some(0.01),
        };
        let numbers = panel_numbers(&snapshot, &info);
        assert_eq!(numbers.path, "中继");
        assert_eq!(numbers.rtt_ms, Some(42.0));
        assert_eq!((numbers.late, numbers.dropped_stale, numbers.last_seq), (2, 3, 1234));
        assert_eq!(numbers.decoded_bytes_per_sec, 5_000_000);
        assert!(format_panel(&numbers).contains("往返        42.00 ms"));
    }
}
```

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core -j 6 --lib && timeout 900 cargo test -p yq-app-desktop -j 6 --test cli`
Expected: `yq-core` 编译失败，报 `pin_alert` 模块不存在；`yq-app-desktop` 编译失败，报 `ControllerOpts` 没有字段 `permission`、`expect_controller` 里的 `Command` 变体不变。

- [ ] **Step 3: 实现**

`crates/yq-core/src/transport/pin_alert.rs`（草稿工程里跑过：6 个单元测试通过）:

```rust
use std::future::Future;
use std::time::Duration;

use tokio::sync::mpsc::UnboundedReceiver;

use crate::pin::PinStore;
use crate::transport::controller::ConnectError;

/// How long the pin alert waits for the user.
pub const PIN_ALERT_WAIT: Duration = Duration::from_secs(60);

/// The user's answer to the pin alert.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinAnswer {
    Trust,
    Cancel,
}

/// The pin alert's text. `pinned` and `presented` are the two public keys
/// in the JSON string form the pin store keeps.
pub fn pin_alert_text(pinned: &str, presented: &str) -> String {
    format!(
        "上一次连接时，这台机器的公钥是：\n{}\n现在它出示的是：\n{}\n公钥变了：可能是被控端重装了系统、换了数据目录，也可能有人在冒充它。确认无误再信任。",
        unquote(pinned),
        unquote(presented)
    )
}

fn unquote(key: &str) -> &str {
    key.trim().trim_matches('"')
}

/// Runs `connect`; when the controlled side presents a key that differs
/// from the pinned one, asks the user through `answers`. "Trust" remembers
/// the presented key under the ticket's label and connects again; "Cancel",
/// or no answer within [`PIN_ALERT_WAIT`], returns the error.
///
/// The token is never at risk either way: the core checks the pin before
/// anything is said on the wire, so the first attempt ended before the
/// token left this machine.
pub async fn connect_trusting_new_key<T, F, Fut, A>(
    mut connect: F,
    pins: Option<(&PinStore, &str)>,
    mut answers: UnboundedReceiver<PinAnswer>,
    alert: A,
) -> Result<T, ConnectError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, ConnectError>>,
    A: FnOnce(String),
{
    let (pinned, presented) = match connect().await {
        Ok(value) => return Ok(value),
        Err(ConnectError::IdentityChanged { pinned, presented }) => (pinned, presented),
        Err(error) => return Err(error),
    };
    let refused = || ConnectError::IdentityChanged {
        pinned: pinned.clone(),
        presented: presented.clone(),
    };
    let Some((store, label)) = pins else {
        return Err(refused());
    };
    alert(pin_alert_text(&pinned, &presented));
    match tokio::time::timeout(PIN_ALERT_WAIT, answers.recv()).await {
        Ok(Some(PinAnswer::Trust)) => {}
        _ => return Err(refused()),
    }
    let presented_id: iroh::EndpointId = serde_json::from_str(&presented)
        .map_err(|e| ConnectError::Pin(crate::pin::PinError::Corrupt(e.to_string())))?;
    store
        .remember(label, &presented_id)
        .map_err(ConnectError::Pin)?;
    connect().await
}
```

- `transport/mod.rs`：`pub mod pin_alert;`。`crates/yq-core/Cargo.toml` 的 `[dev-dependencies]` 加 `tokio = { workspace = true, features = ["test-util"] }`（测试要暂停时钟）。

`crates/yq-app-desktop/src/lib.rs`:

```rust
/// 主控端向被控端申请的权限。
#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionArg {
    /// 只看。
    View,
    /// 看并操作。
    Control,
}
```

`ControllerArgs` 加 `#[arg(long, value_enum, default_value_t = PermissionArg::Control)] pub permission: PermissionArg`；`ControllerOpts` 加 `pub permission: u8`；`From<ControllerArgs>` 里 `permission: match args.permission { PermissionArg::View => yq_core::protocol::permission::VIEW, PermissionArg::Control => yq_core::protocol::permission::CONTROL }`。

`crates/yq-app-desktop/src/ui.rs`，`StreamWindowHandle` 加五个设置方法（照 `set_stats` 各写一行）和一个接线入口:

```rust
    /// 提示条（画面中断、等待恢复）；空串不显示。
    pub fn set_notice(&self, value: String) {
        self.dispatch(move |window| window.set_notice(value.into()));
    }

    /// 统计面板的文字。
    pub fn set_panel_text(&self, value: String) {
        self.dispatch(move |window| window.set_panel_text(value.into()));
    }

    /// 只读标记。
    pub fn set_read_only(&self, value: bool) {
        self.dispatch(move |window| window.set_read_only(value));
    }

    /// 采集面是否把指针事件交给采集（只读会话关掉）。
    pub fn set_input_enabled(&self, value: bool) {
        self.dispatch(move |window| window.set_input_enabled(value));
    }

    /// 公钥告警的文字；空串不显示。
    pub fn set_pin_alert_text(&self, value: String) {
        self.dispatch(move |window| window.set_pin_alert_text(value.into()));
    }

    /// 把闭包排到界面线程上对组件执行一次（连接之后给窗口接线用）。
    /// 窗口已关、或事件循环没在跑时闭包被丢弃，后者会记一条日志。
    pub fn with_component(&self, apply: impl FnOnce(&StreamWindow) + Send + 'static) {
        self.dispatch(apply);
    }

    /// 注册公钥告警的"信任并连接"。在界面线程上调用。
    pub fn on_trust_key(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_trust_key(callback));
    }

    /// 注册公钥告警的"取消"。在界面线程上调用。
    pub fn on_cancel_key(&self, callback: impl Fn() + 'static) {
        self.register(move |window| window.on_cancel_key(callback));
    }

    fn register(&self, apply: impl FnOnce(&StreamWindow)) {
        if let Some(window) = self.weak.upgrade() {
            apply(&window);
        }
    }
```

`crates/yq-app-desktop/src/controller.rs`，按运行顺序。文件开头的 `use` 先补上下面这几行（片段里写全路径的不用导；别的缺什么编译器会逐个指出）:

```rust
use yq_core::panel::{Effect, PanelNumbers, PanelState, format_panel};
use yq_core::protocol::{InputEvent, InputKind};
use yq_core::transport::pin_alert::{PinAnswer, connect_trusting_new_key};
use yq_core::transport::{ConnectionInfo, InputSender};

use crate::stream_input::{Capture, InputSink};
```

1. `run`：解析完 pin 记录后建答案通道，交给你（界面线程）和流程各一头:

```rust
    // 公钥告警的按钮在界面线程上，答案要送回连接流程：通道两头分给两边。
    let (answer_tx, answers) = tokio::sync::mpsc::unbounded_channel::<PinAnswer>();
```

`UiHost::spawn` 的闭包改成 `move |globals: &UiGlobals| build_ui(globals, ui_tx, answer_tx)`；`flow` 的参数表加 `answers`。

2. `build_ui` 的签名加 `answer_tx: tokio::sync::mpsc::UnboundedSender<PinAnswer>`，在 `show()` 之后、创建 `VideoView` 之前注册两个按钮（告警可能在连接阶段就弹出来，所以要在交回句柄之前接好）:

```rust
    let weak = window.component();
    let trust = answer_tx.clone();
    window.on_trust_key(move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_pin_alert_text(Default::default());
        }
        let _ = trust.send(PinAnswer::Trust);
    });
    let weak = window.component();
    window.on_cancel_key(move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_pin_alert_text(Default::default());
        }
        let _ = answer_tx.send(PinAnswer::Cancel);
    });
```

3. `flow` 开头取节点密钥（Task 14 的 `load_node_key`；`replaced_unreadable` 时记一句 `warn!`，这台机器的身份变了），端点配置带上它:

```rust
    let node_key = crate::controlled::load_node_key()?;
    if node_key.replaced_unreadable {
        tracing::warn!("节点密钥读不出来，已换成新的：这台机器的身份变了");
    }
```

`EndpointConfig { relay: relay_mode_for(&ticket), bind: None, accept: false, secret_key: Some(node_key.key) }`。

4. 连接换成"先问再信"。`capabilities` 照旧建；原来的 `match connect_controller(..)` 整段换成:

```rust
    let authorizing = |window: &StreamWindowHandle| {
        let window = window.clone();
        move || window.set_status("对方正在确认授权…".into())
    };
    let outcome = connect_trusting_new_key(
        || {
            let (node, ticket, caps, window) =
                (node.clone(), ticket.clone(), capabilities.clone(), window.clone());
            async move {
                connect_controller_report(&node, &ticket, caps, opts.permission, pins, authorizing(&window))
                    .await
            }
        },
        pins,
        answers,
        {
            let window = window.clone();
            move |text| window.set_pin_alert_text(text)
        },
    )
    .await;
    // 人没来得及回答（60 秒）时告警还挂着：不管怎么结束都先收起来。
    window.set_pin_alert_text(Default::default());
    let session = match outcome {
        Ok(session) => session,
        Err(error) => {
            drop(decoder_build);
            window.set_status(error.to_string());
            tracing::warn!(error = %error, "连接被控端失败");
            tokio::time::sleep(ERROR_WINDOW_STAY).await;
            return Err(AppError::Connect(error));
        }
    };
    let session = Arc::new(session);
    // 能不能控制看被控端给的，不看自己要的。
    let control = session.permission() == yq_core::protocol::permission::CONTROL;
    if !control {
        tracing::info!("只读会话：被控端只允许观看");
    }
```

5. 可控制会话在 `println!("CONNECTED")` 之后开输入通道:

```rust
    let input = if control {
        Some(
            session
                .open_input()
                .await
                .map_err(|e| AppError::Startup(format!("打开输入通道：{e}")))?,
        )
    } else {
        None
    };
```

6. 接收管线起好之后给窗口接线（一次排到界面线程上）:

```rust
    let (disconnect_tx, disconnect) = tokio::sync::mpsc::unbounded_channel::<()>();
    let (clipboard_tx, clipboard_rx) = tokio::sync::watch::channel(control);
    let runtime = tokio::runtime::Handle::current();
    let sink = input.clone().map(|input| Arc::new(input) as Arc<dyn InputSink>);
    window.with_component(move |ui| {
        ui.set_input_enabled(control);
        ui.set_read_only(!control);
        let capture = sink.map(|sink| Rc::new(RefCell::new(Capture::new(sink))));
        if let Some(capture) = &capture {
            crate::stream_input::attach(ui, Rc::clone(capture));
        }
        let weak = ui.as_weak();
        let remote = session.clone();
        crate::stream_panel::attach_panel(
            ui,
            Rc::new(RefCell::new(PanelState { control, ..PanelState::default() })),
            Rc::new(move |on: bool| {
                if let Some(ui) = weak.upgrade() {
                    ui.window().set_fullscreen(on);
                }
            }),
            // 文字框发出去的文字由 attach_panel 交给采集（它编序号、切段）。
            capture.clone(),
            // 全屏和文字由 attach_panel 自己接走，这里只收剪贴板开关。
            Rc::new(RefCell::new(move |effect: Effect| match effect {
                Effect::Fullscreen(_) | Effect::SendText(_) => {}
                Effect::ClipboardSync(on) => {
                    let _ = clipboard_tx.send(on);
                    let remote = remote.clone();
                    runtime.spawn(async move {
                        if let Err(error) = remote.set_clipboard_sync(on).await {
                            tracing::warn!(error = %error, "剪贴板开关没有送到被控端");
                        }
                    });
                }
            })),
        );
        let weak = ui.as_weak();
        ui.on_disconnect(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_notice("正在断开…".into());
            }
            let _ = disconnect_tx.send(());
        });
    });
```

（`input`、`session` 都要先 `clone()` 出交给闭包的那一份；`input` 原件留给第 8 步。）

7. 剪贴板同步，只在可控制会话里（放在 `run_receiver` 之后）:

```rust
    let mut clipboard_tasks = Vec::new();
    if control {
        let (outgoing_tx, outgoing_rx) = tokio::sync::mpsc::channel(16);
        let (incoming_tx, incoming_rx) = tokio::sync::mpsc::channel(16);
        clipboard_tasks.push(tokio::spawn(yq_core::clipboard::run_clipboard_sync(
            Box::new(WinClipboard::new()),
            outgoing_tx,
            incoming_rx,
            clipboard_rx,
        )));
        clipboard_tasks.push(tokio::spawn(yq_core::clipboard::send_controller_clipboard(
            outgoing_rx,
            Arc::clone(&session),
        )));
        clipboard_tasks.push(tokio::spawn(
            yq_core::clipboard::receive_controller_clipboard(Arc::clone(&session), incoming_tx),
        ));
        if let Err(error) = session.set_clipboard_sync(true).await {
            tracing::warn!(error = %error, "无法告诉被控端开始同步剪贴板");
        }
    }
```

8. `drive_receiver` 多收一组东西，放在一个结构体里（否则参数超过 clippy 的上限）:

```rust
/// 会话的输入通道和窗口回调交给 `drive_receiver` 的东西。
struct Control {
    /// 只读会话没有。
    input: Option<InputSender>,
    /// 工具栏的"断开"按钮。
    disconnect: tokio::sync::mpsc::UnboundedReceiver<()>,
}
```

`drive_receiver(.., control: &mut Control, ..)` 的 `select!` 多一支（`let mut disconnect_open = true;` 和 `leaving` 的循环放在一起），`Leaving` 多一个 `UserDisconnect`（日志原因 `"disconnect button"`，归到新的 `ReceiverEnd::Disconnected` → `Ok(())`）:

```rust
            answer = control.disconnect.recv(), if disconnect_open => {
                match answer {
                    Some(()) => break Leaving::UserDisconnect,
                    // The window is gone and took its sender with it: stop asking.
                    None => disconnect_open = false,
                }
            }
```

`let mut disconnect_open = true;` 和 `leaving` 的循环放在一起。循环之后、`teardown` 之前:

```rust
    // 让被控端把还按着的键和鼠标键都松开；会话随后就关了。
    if let Some(input) = &control.input {
        let _ = input.send(InputEvent {
            seq: u32::MAX,
            t_ns: monotonic_ns(),
            kind: InputKind::ReleaseAll,
        });
    }
```

`flow` 里 `drive_receiver` 返回之后 `for task in clipboard_tasks { task.abort(); }`。

9. 统计那一 tick 多刷三样:

```rust
                let snap = snapshot.borrow_and_update().clone();
                window.set_stats(format_stats(&snap));
                window.set_panel_text(format_panel(&panel_numbers(
                    &snap,
                    &session.connection_info(),
                )));
                window.set_notice(if snap.awaiting_keyframe {
                    "画面中断，等待恢复…".into()
                } else {
                    String::new()
                });
```

以及:

```rust
/// 统计面板的数：接收快照和连接信息各取一半。
fn panel_numbers(snapshot: &ReceiverSnapshot, info: &ConnectionInfo) -> PanelNumbers {
    PanelNumbers {
        path: match info.path {
            PathKind::Direct => "直连",
            PathKind::Relay => "中继",
            PathKind::Unknown => "未知",
        },
        rtt_ms: info.rtt_ms,
        lost_fraction: info.lost_fraction,
        decoded_bytes_per_sec: snapshot.decoded_bytes_per_sec,
        fps: snapshot.fps,
        glass_to_glass_p50_ns: snapshot.glass_to_glass_p50_ns,
        capture_to_recv_p50_ns: snapshot.capture_to_recv_p50_ns,
        decode_p50_ns: snapshot.decode_p50_ns,
        render_p50_ns: snapshot.render_p50_ns,
        late: snapshot.report.late,
        dropped_stale: snapshot.report.dropped_stale,
        last_seq: snapshot.last_seq,
    }
}
```

连接成功后的状态行按权限写：可控制"已连接，等待第一帧…"，只读"已连接（只读），等待第一帧…"。

10. 模块文档（`controller.rs` 顶部）补上这四样：权限、公钥告警、只读会话、剪贴板。

- [ ] **Step 4: 跑测试，确认通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core -j 6 --lib && timeout 900 cargo test -p yq-app-desktop -j 6 && cargo fmt --all && cargo clippy -p yq-core -p yq-app-desktop -j 6 --all-targets -- -D warnings`
Expected: `yq-core` 多 6 个单元测试；`yq-app-desktop` 多 2 个（`cli` 里 1 个，`controller` 里 1 个）；`ui_stream_headless` 的 10 个照旧；桌面测试只编译；无警告。

- [ ] **Step 5: 桌面冒烟（控制者在解锁的桌面上跑）**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 300 cargo test -p yq-app-desktop -j 6 --test app_smoke -- --ignored --nocapture`
Expected: 通过。被控端带 `--auto-accept control`（Task 12 改的），主控端默认申请控制并拿到：窗口接上了采集、剪贴板同步和工具栏，首帧照出、以 0 退出。"申请控制、只拿到观看"（被控端 `--auto-accept view` 对主控端的默认权限）这条路径没有人手点不动，留给 Task 18。真的控制一次远端（键鼠、剪贴板）也是 Task 18 的事。

- [ ] **Step 6: Commit**

```bash
git add crates/yq-core crates/yq-app-desktop
git commit -m "feat(app): the controller asks for permission, asks about changed keys, and wires input, clipboard and the panel"
```

---

---

### Task 14: 被控端接线 —— 注入器、剪贴板同步、持久密钥

把前面几件的被控端那一侧接进应用：可控制的会话启动输入通道并接上 `SendInput` 注入器；剪贴板同步随会话启停、由主控端的开关决定；节点私钥从数据目录读出来交给端点，读不出来时换新的并在明细行告诉用户身份变了。

**Files:**
- Modify: `crates/yq-app-desktop/src/controlled.rs`、`crates/yq-app-desktop/src/paths.rs`、`crates/yq-app-desktop/Cargo.toml`（`windows` 的特性减两个）、`crates/yq-app-desktop/tests/{paths,app_smoke}.rs`
- Create: `crates/yq-app-desktop/tests/common/mod.rs`、`crates/yq-app-desktop/tests/node_key.rs`

**Interfaces:**
- Consumes: Task 3 的 `run_input`、`next_incoming`、`Incoming`；Task 5 的 `run_clipboard_sync`、`send_controlled_clipboard`、`read_clipboard_stream`、`yq_core::platform::Clipboard`；Task 6 的 `load_or_create`、`SecretStore`、`NodeKey`；Task 8 的 `yq_platform_windows::input::SendInputInjector::new() -> Self`（不会失败）；Task 9 的 `yq_platform_windows::clipboard::WinClipboard::new() -> Self`、`yq_platform_windows::dpapi::DpapiFileStore::new(path: PathBuf) -> Self`（实现 `SecretStore`）；Task 12 的授权提示与 `session.granted()`。
- Produces:
  - `yq_app_desktop::paths::data_dir_from(base: Option<PathBuf>, override_dir: Option<std::ffi::OsString>) -> Option<PathBuf>`（纯函数，不碰文件系统：有 `override_dir` 就是它，不再套一层 `YQdesk`；否则是 `base` 下的 `YQdesk`；两者都没有是 `None`）。`data_dir()` 读 `YQDESK_DATA_DIR` 和 `LOCALAPPDATA` 交给它算，`None` 时报今天的那个 `NotFound` 错误，`Some(dir)` 就 `create_dir_all` 再返回。原有的 `data_dir_under` 不动。测试用这个环境变量把应用指到临时目录，不碰用户真实的数据
  - `yq_app_desktop::controlled::load_node_key() -> Result<yq_core::transport::keys::NodeKey, AppError>`：数据目录下的 `node.key`，经 `DpapiFileStore` 调 `load_or_create`
  - 私有的 `incoming_loop(session: Arc<ControlledSession>)`：被控端会话期间唯一调 `next_incoming` 的地方，输入流交给 `run_input`，剪贴板流读出来交给同步任务
  - 测试辅助 `crates/yq-app-desktop/tests/common/mod.rs`：把 `app_smoke.rs` 里的 `KillOnDrop`、`read_ticket`、`wait_for_connected` 挪过来，另加
    - `pub fn test_data_dir() -> tempfile::TempDir`
    - `pub fn start_controlled(exe: &str, extra_args: &[&str], env: &[(&str, &std::path::Path)]) -> KillOnDrop`：参数 `controlled --relay disabled --width 1280 --height 720 --auto-accept control`，再接 `extra_args`，再设 `env`
    - `pub fn start_controller(exe: &str, ticket: &str, extra_args: &[&str], env: &[(&str, &std::path::Path)]) -> KillOnDrop`

- [ ] **Step 1: 写失败的测试**

`crates/yq-app-desktop/tests/paths.rs` 加:

```rust
#[test]
fn the_data_dir_can_be_pointed_elsewhere() {
    use std::path::PathBuf;
    let base = PathBuf::from("C:/Users/someone/AppData/Local");
    // 没设环境变量：%LOCALAPPDATA%\YQdesk
    assert_eq!(
        yq_app_desktop::paths::data_dir_from(Some(base.clone()), None),
        Some(base.join("YQdesk"))
    );
    // 设了 YQDESK_DATA_DIR：就是它，不再套一层 YQdesk，也不要求 %LOCALAPPDATA% 存在
    let pointed = PathBuf::from("D:/scratch/yq-test");
    assert_eq!(
        yq_app_desktop::paths::data_dir_from(None, Some(pointed.clone().into_os_string())),
        Some(pointed)
    );
    // 两者都没有：没有目录可用
    assert_eq!(yq_app_desktop::paths::data_dir_from(None, None), None);
}
```

（这个测试只比路径、不建目录：`data_dir_from` 是纯函数，建目录的是 `data_dir()`，由下面的桌面测试带着 `YQDESK_DATA_DIR` 走到。）

`crates/yq-app-desktop/tests/node_key.rs`（需要桌面：被控端会开主窗口）:

```rust
mod common;
use common::*;

#[test]
#[ignore = "需要桌面会话和显卡"]
fn the_node_key_survives_a_second_start() {
    let exe = env!("CARGO_BIN_EXE_yq-app-desktop");
    let data_dir = test_data_dir();
    let first = node_id(exe, data_dir.path());
    let again = node_id(exe, data_dir.path());
    assert_eq!(first, again, "the node id changed between two starts with the same data dir");
}

/// 起一次被控端，从它打印的票据里取节点公钥，然后结束进程。
fn node_id(exe: &str, data_dir: &std::path::Path) -> String {
    let mut controlled = start_controlled(exe, &[], &[("YQDESK_DATA_DIR", data_dir)]);
    let ticket = yq_core::ticket::Ticket::decode_from_string(&read_ticket(&mut controlled)).unwrap();
    ticket.addr.id.to_string()
}
```

`app_smoke.rs`：两个测试改用 `common::*`，被控端和主控端都带上 `("YQDESK_DATA_DIR", data_dir.path())`（各自 `test_data_dir()`）。断言不变。

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-app-desktop -j 6`
Expected: 编译失败，报 `data_dir_from` 不存在（`node_key.rs` 在辅助挪好之前编译不过，先只跑 `--test paths`）。

- [ ] **Step 3: 实现**

- `paths.rs`：`data_dir_from`、`data_dir`。
- `tests/common/mod.rs`：挪辅助、加三个函数；`app_smoke.rs` 改用它们。
- `controlled.rs`（文件开头补上 `use`：`yq_core::clipboard::{read_clipboard_stream, run_clipboard_sync, send_controlled_clipboard}`、`yq_core::input::run_input`、`yq_core::transport::Incoming`、`yq_core::transport::keys::{NodeKey, load_or_create}`、`yq_platform_windows::clipboard::WinClipboard`、`yq_platform_windows::dpapi::DpapiFileStore`、`yq_platform_windows::input::SendInputInjector`；其余缺什么编译器会指出）:
  - `load_node_key`：`paths::data_dir()` → `DpapiFileStore::new(dir.join("node.key"))` → `load_or_create`。
  - `flow` 开头：取节点密钥；`replaced_unreadable` 时 `warn!` 并 `window.set_detail("节点密钥读不出来，已换成新的：这台机器的身份变了，主控端会提示。")`。`build_endpoint` 的配置里带上 `secret_key: Some(node_key.key)`。
  - `incoming_loop`：建剪贴板同步的三件套（`WinClipboard`、`outgoing`/`incoming` 两条通道、默认关着的 `watch` 开关），`tokio::spawn(run_clipboard_sync(..))`、`tokio::spawn(send_controlled_clipboard(..))`；再起一个小任务读 `session.subscribe_control()`，看到 `ControlMessage::SetClipboardSync { enabled }` 就改开关；然后循环 `next_incoming`：`Incoming::Input` → `SendInputInjector::new()`，起 `run_input` 任务，记一句它返回时的统计（`injected`、`skipped_stale`、`failed`）；`Incoming::Clipboard` → 起 `read_clipboard_stream`；`None` 或出错就跳出。
  - `stream()`：起 `incoming_loop` 任务；离开条件不变；收尾时在 `session.close()` 之后等这个任务最多 `PIPELINE_JOIN_BOUND`，到时没停就中止它（连接已关，它正常情况下早就退出了）。
  - 只读会话不需要特殊处理：`next_incoming` 本来就不会把输入流和剪贴板流交出来（Task 3）。
  - "复制"按钮改走 Task 9：`copy_text_to_clipboard` 的函数体换成 `WinClipboard::new().set_text(text).map_err(|e| e.to_string())`，`place_on_clipboard` 和只为它服务的 `windows` 导入（`GlobalAlloc`、`GlobalLock`、`SetClipboardData` 等）一并删掉。计划 A 的这个按钮因为把 `GlobalUnlock` 的正常返回当成了失败而每次都报错（`4af1eb0` 修过），换成 Task 9 那份带单元测试的实现之后这段手工代码就没有留下的理由了。`Cargo.toml` 里 `windows` 的特性去掉 `Win32_System_DataExchange` 和 `Win32_System_Memory`；`Win32_Foundation`、`Win32_System_Ole` 还有没有别处用，以编译器为准，不用就一并去掉。
  - `SendInputInjector` 的第一次真注入发生在这里：被控端只在 `session.granted() == permission::CONTROL` 时才会拿到输入流（Task 3），所以不用再判一次。

- [ ] **Step 4: 跑测试，确认通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-app-desktop -j 6 && cargo fmt --all && cargo clippy -p yq-app-desktop --all-targets -j 6 -- -D warnings`
Expected: 默认测试全部通过（`paths` 套件多一个）。三个桌面测试留给控制者在解锁的桌面上跑：`cargo test -p yq-app-desktop -j 6 --test node_key --test app_smoke -- --ignored --nocapture`（`--test` 是 cargo 的参数，在 `--` 之前）。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-app-desktop
git commit -m "feat(app): the controlled side injects input, syncs the clipboard and keeps its node key"
```

---

---

### Task 15: 相对鼠标模式（锁定指针）

设计 2.2：鼠标有绝对映射和相对模式（游戏用，锁定指针）两种。绝对映射下指针的位置就是远端的位置；相对模式下远端的光标按位移走，本地指针藏在窗口中央附近，到窗口边就回到中央，游戏里转视角才转得动。

四件事值得单独说明：

- **怎么量位移。** 位移就是 Slint 相邻两次上报的指针位置之差（逻辑像素），小数部分留着凑整。指针离窗口边不到 48 逻辑像素时，把系统光标放回窗口中央，之后的第一次移动只用来重新定基准——它通常是光标落回中央的那一次，偶尔是一次抢在它前面的真实移动，无论哪种都只当基准，不产生位移。这比读原始输入（winit 的 `DeviceEvent`）粗一点，但 Slint 占着事件循环，`DeviceEvent` 拿不到（`facts-slint.md` Q3）。
- **怎么开怎么关。** 工具栏的"相对鼠标"按钮（只在能控制时起作用）；快捷键 Ctrl+Alt+Shift+R 开关（相对模式下指针到不了顶边，工具栏呼不出来，得有别的出口）；窗口失去焦点时自动关——光标是藏着的，不关的话它在别的程序里也看不见。快捷键在 winit 钩子里判断，R 自己不发出去（三个修饰键的按下在它之前已经发出去了，抬照常）。
- **被控端不落绝对坐标。** 相对模式里点击事件仍然带着主控端窗口里的位置，被控端如果照绝对坐标注入，光标就会被拉回那个位置。所以协议里有一条 `PointerMode`：注入器记住它，相对模式下点击只注入键的状态，滚轮只注入滚轮，绝对位移丢掉。会话结束这份记忆随注入器一起没了。
- **不做的。** 两台机器的缩放比例不同、被控端的指针加速，都不折算；触屏不进这个模式。

被控端的顺序规则（Task 3）只丢过期的绝对位移，`MouseRel` 和别的事件一样照常应用，不用改。

这一步里只有 winit 钩子的改动没有在草稿工程里编译过（它要真窗口）；其余都在草稿工程里跑过：采集 3 个单元测试、注入器 1 个、界面 1 个。

**Files:**
- Modify: `crates/yq-core/src/protocol/input.rs`、`crates/yq-platform-windows/src/input.rs`、`crates/yq-app-desktop/src/stream_input.rs`、`crates/yq-app-desktop/ui/stream_window.slint`、`crates/yq-app-desktop/tests/ui_stream_headless.rs`

**Interfaces:**
- Consumes: Task 10 的 `Capture`、`attach`、winit 钩子；Task 11 的工具栏；winit 0.30.13 的 `Window::{inner_size, set_cursor_position, set_cursor_visible}`（`facts-slint.md` Q3、Q5）。
- Produces:
  - `yq_core::protocol::InputKind` 追加两个变体：`PointerMode { relative: bool }`、`MouseRel { dx: i16, dy: i16 }`（追加在最后；序列化随枚举的派生走）
  - `yq_app_desktop::stream_input`：`pub const RECENTER_MARGIN: f32 = 48.0;`、`pub const RELATIVE_KEY: u16 = 0x13;`（R）、`Capture::{relative(on), is_relative() -> bool, set_recenter(Rc<dyn Fn()>), toggles_relative(scan: u32) -> bool}`
  - `SendInputInjector` 认得两个新变体
  - `.slint`：`in-out property <bool> relative: false;`、回调 `toggle-relative()`、`relative-changed(bool)`；工具栏多一个按钮，"关于"多一行说明

- [ ] **Step 1: 写失败的测试**

`crates/yq-app-desktop/src/stream_input.rs` 的 `mod tests` 里追加（`rig()`、`Rig`、`Recorder` 都是已有的）:

```rust
#[test]
fn relative_mode_sends_deltas_and_recenters_at_the_edge() {
    let recenters = Rc::new(std::cell::Cell::new(0u32));
    let recorder = Arc::new(Recorder::default());
    let mut r = Rig {
        capture: Capture::new(recorder.clone()),
        recorder,
        now: 1_000_000_000,
    };
    let count = Rc::clone(&recenters);
    r.capture
        .set_recenter(Rc::new(move || count.set(count.get() + 1)));
    // Absolute mapping is the default.
    r.pointer(Pointer::Move, UiButton::Other, 500.0, 500.0);
    assert!(matches!(r.kinds()[0], InputKind::MouseMove { .. }));
    r.capture.relative(true);
    // The first move is only the reference.
    r.pointer(Pointer::Move, UiButton::Other, 960.0, 540.0);
    assert_eq!(r.kinds().len(), 1);
    r.pointer(Pointer::Move, UiButton::Other, 970.5, 538.0);
    assert_eq!(r.kinds()[1..], [InputKind::MouseRel { dx: 11, dy: -2 }]);
    // Half of the 10.5 is owed: the next quarter does not make a pixel,
    // the one after is a whole one back.
    r.pointer(Pointer::Move, UiButton::Other, 970.75, 538.0);
    assert_eq!(r.kinds().len(), 2);
    r.pointer(Pointer::Move, UiButton::Other, 970.25, 538.0);
    assert_eq!(r.kinds()[2..], [InputKind::MouseRel { dx: -1, dy: 0 }]);
    // Near the edge the cursor is put back and the next move is only
    // the new reference.
    r.pointer(Pointer::Move, UiButton::Other, 47.0, 538.0);
    assert_eq!(recenters.get(), 1);
    r.pointer(Pointer::Move, UiButton::Other, 960.0, 540.0);
    assert_eq!(r.kinds().len(), 4);
    r.pointer(Pointer::Move, UiButton::Other, 950.0, 540.0);
    assert_eq!(r.kinds()[4..], [InputKind::MouseRel { dx: -10, dy: 0 }]);
    // Clicks go on as in absolute mode.
    r.pointer(Pointer::Down, UiButton::Left, 950.0, 540.0);
    assert!(matches!(
        r.kinds()[5],
        InputKind::MouseButton { down: true, .. }
    ));
    assert_eq!(recenters.get(), 1);
    // Back to absolute mapping.
    r.capture.relative(false);
    r.tick(50);
    r.pointer(Pointer::Move, UiButton::Other, 900.0, 500.0);
    assert!(matches!(r.kinds()[6], InputKind::MouseMove { .. }));
}

#[test]
fn relative_mode_never_recenters_in_a_small_window_and_ends_with_the_focus() {
    let recenters = Rc::new(std::cell::Cell::new(0u32));
    let mut r = rig();
    let count = Rc::clone(&recenters);
    r.capture
        .set_recenter(Rc::new(move || count.set(count.get() + 1)));
    r.capture.relative(true);
    let small = PointerAt {
        x: 1.0,
        y: 1.0,
        width: 80.0,
        height: 60.0,
    };
    r.capture
        .pointer(Pointer::Move, UiButton::Other, small, r.now);
    r.capture.pointer(
        Pointer::Move,
        UiButton::Other,
        PointerAt { x: 2.0, ..small },
        r.now,
    );
    assert_eq!(r.kinds(), [InputKind::MouseRel { dx: 1, dy: 0 }]);
    assert_eq!(recenters.get(), 0);
    assert!(r.capture.is_relative());
    r.capture.focus_lost(r.now);
    assert!(!r.capture.is_relative());
    // The mode is off: the next move is absolute again (after the
    // release-all that losing the focus sends).
    r.pointer(Pointer::Move, UiButton::Other, 960.0, 540.0);
    assert_eq!(
        r.kinds()[2..],
        [InputKind::MouseMove { x: 32768, y: 32768 }]
    );
}
#[test]
fn ctrl_alt_shift_r_is_the_relative_mode_chord() {
    let mut r = rig();
    r.key(0x1D, true);
    r.key(0x38, true);
    assert!(
        !r.capture.toggles_relative(0x13),
        "Ctrl and Alt alone are not the chord"
    );
    r.key(0x2A, true);
    assert!(r.capture.toggles_relative(0x13));
    assert!(!r.capture.toggles_relative(0x1E));
    r.key(0x2A, false);
    assert!(!r.capture.toggles_relative(0x13));
    // The right-hand modifiers count too.
    r.key(0x36, true);
    assert!(r.capture.toggles_relative(0x13));
}
```

`crates/yq-platform-windows/src/input.rs` 的 `mod tests` 里追加（`mouse`、`plan`、`Pressed` 都是已有的）:

```rust
#[test]
fn relative_mode_moves_by_deltas_and_drops_positions() {
    let mut pressed = Pressed::default();
    // The switch injects nothing.
    assert!(plan(&InputKind::PointerMode { relative: true }, &mut pressed).is_empty());
    let events = plan(&InputKind::MouseRel { dx: 7, dy: -3 }, &mut pressed);
    assert_eq!(
        mouse(&events[0]),
        (7, -3, MOUSEEVENTF_MOVE.0, 0, YQ_INJECT_TAG)
    );
    // A click carries no position, so the remote pointer stays where it is.
    let events = plan(
        &InputKind::MouseButton {
            button: MouseButton::Left,
            down: true,
            x: 40000,
            y: 40000,
        },
        &mut pressed,
    );
    assert_eq!(
        mouse(&events[0]),
        (0, 0, MOUSEEVENTF_LEFTDOWN.0, 0, YQ_INJECT_TAG)
    );
    // Absolute moves are dropped, and so is a late delta once the mode is off.
    assert!(plan(&InputKind::MouseMove { x: 1, y: 1 }, &mut pressed).is_empty());
    assert!(plan(&InputKind::PointerMode { relative: false }, &mut pressed).is_empty());
    assert!(plan(&InputKind::MouseRel { dx: 1, dy: 1 }, &mut pressed).is_empty());
}
```

`crates/yq-app-desktop/tests/ui_stream_headless.rs` 末尾追加:

```rust
#[test]
fn relative_mode_sends_deltas_and_the_switch_respects_a_read_only_session() {
    on_ui_thread(|| {
        let (ui, recorder, _capture) = capturing();
        ui.invoke_toggle_relative();
        assert!(ui.get_relative());
        // The first move is only the reference.
        move_to(&ui, point(960.0, 540.0));
        move_to(&ui, point(970.0, 530.0));
        assert_eq!(recorder.kinds(), [InputKind::MouseRel { dx: 10, dy: -10 }]);
        // A read-only session never locks the pointer.
        ui.set_input_enabled(false);
        ui.invoke_toggle_relative();
        assert!(
            ui.get_relative(),
            "the switch worked on a read-only session"
        );
        ui.set_input_enabled(true);
        ui.invoke_toggle_relative();
        assert!(!ui.get_relative());
        move_to(&ui, point(100.0, 100.0));
        assert!(matches!(recorder.kinds()[1], InputKind::MouseMove { .. }));
    });
}
```

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-platform-windows -j 6 --lib && timeout 900 cargo test -p yq-app-desktop -j 6 --lib`
Expected: 编译失败，报 `InputKind` 没有 `MouseRel`/`PointerMode`，`Capture` 没有 `relative`/`set_recenter`/`toggles_relative`。

- [ ] **Step 3: 实现**

1. `crates/yq-core/src/protocol/input.rs`（Task 1 建的；`InputKind` 在这里，不在 `control.rs`），`InputKind` 的最后追加:

```rust
    /// Relative pointer mode on or off ("locked pointer", for games).
    PointerMode { relative: bool },
    /// A relative move, in logical pixels of the controller's window.
    MouseRel { dx: i16, dy: i16 },
```

2. `crates/yq-app-desktop/src/stream_input.rs`，自上而下。导入:

```rust
use std::rc::Rc;
```

常数（接在 `ECHO_WINDOW_NS` 之后）:

```rust
/// In relative mode the OS cursor is put back at the centre of the
/// window once the pointer comes this close (logical pixels) to an edge.
pub const RECENTER_MARGIN: f32 = 48.0;

/// The scan code of the key that toggles relative mode with Ctrl, Alt and
/// Shift held.
pub const RELATIVE_KEY: u16 = 0x13;
```

`Capture` 的文档注释之前:

```rust
/// The reference of relative mode: where the pointer was, and the
/// fractions of a pixel not sent yet.
#[derive(Clone, Copy)]
struct RelRef {
    x: f32,
    y: f32,
    rest_x: f32,
    rest_y: f32,
}
```

`Capture` 的字段（最后）:

```rust
/// Relative mode ("locked pointer", for games): moves are sent as deltas.
relative: bool,
/// Where the pointer was at the last move of relative mode, and the
/// fractions of a pixel not sent yet. `None` until a move is seen.
rel: Option<RelRef>,
/// Asks for the OS cursor to be put back at the centre of the window.
recenter: Option<Rc<dyn Fn()>>,
```

`new()` 的初始化（最后）:

```rust
relative: false,
rel: None,
recenter: None,
```

`pointer()` 的第一行:

```rust
if self.relative {
    self.pointer_relative(kind, button, at, now);
    return;
}
```

`scroll()` 之前:

```rust
/// Switches between absolute mapping and relative mode. The first
/// move in relative mode only sets the reference.
pub fn relative(&mut self, on: bool) {
    self.relative = on;
    self.rel = None;
}

pub fn is_relative(&self) -> bool {
    self.relative
}

/// What to do when the pointer runs out of window: the glue puts the
/// OS cursor back at the centre of the window.
pub fn set_recenter(&mut self, request: Rc<dyn Fn()>) {
    self.recenter = Some(request);
}

fn pointer_relative(&mut self, kind: Pointer, button: UiButton, at: PointerAt, now: u64) {
    if let Pointer::Move = kind {
        self.move_relative(at, now);
        return;
    }
    // Buttons are handled exactly as in absolute mode. The controlled
    // side drops the position while in relative mode.
    self.relative = false;
    self.pointer(kind, button, at, now);
    self.relative = true;
}

fn move_relative(&mut self, at: PointerAt, now: u64) {
    let Some(last) = self.rel else {
        self.rel = Some(RelRef {
            x: at.x,
            y: at.y,
            rest_x: 0.0,
            rest_y: 0.0,
        });
        return;
    };
    let (fx, fy) = (at.x - last.x + last.rest_x, at.y - last.y + last.rest_y);
    let (dx, dy) = (fx.round(), fy.round());
    self.rel = Some(RelRef {
        x: at.x,
        y: at.y,
        rest_x: fx - dx,
        rest_y: fy - dy,
    });
    if dx != 0.0 || dy != 0.0 {
        self.emit(
            InputKind::MouseRel {
                dx: dx as i16,
                dy: dy as i16,
            },
            now,
        );
    }
    let near_edge = at.x < RECENTER_MARGIN
        || at.y < RECENTER_MARGIN
        || at.x > at.width - RECENTER_MARGIN
        || at.y > at.height - RECENTER_MARGIN;
    // A window narrower than two margins would recenter on every move.
    let room = at.width > 2.0 * RECENTER_MARGIN && at.height > 2.0 * RECENTER_MARGIN;
    if near_edge && room {
        // The next move is the cursor arriving at the centre, or a real
        // one that overtook it: either way it is only a new reference.
        self.rel = None;
        let request = self.recenter.clone();
        if let Some(request) = request {
            request();
        }
    }
}

/// Whether a press of `scan` is the chord that toggles relative mode
/// (Ctrl, Alt and Shift held). Ask before forwarding the key, so the key
/// itself can stay here.
pub fn toggles_relative(&self, scan: u32) -> bool {
    let (code, extended) = split_scancode(scan);
    code == RELATIVE_KEY
        && !extended
        && self.held(&[0x1D])
        && self.held(&[0x38])
        && self.held(&[0x2A, 0x36])
}

fn held(&self, codes: &[u16]) -> bool {
    self.keys_down.iter().any(|(code, _)| codes.contains(code))
}
```

`focus_lost()` 里 `self.typing = false;` 之后:

```rust
// The cursor comes back with the focus: relative mode ends here.
self.relative = false;
self.rel = None;
```

3. `crates/yq-platform-windows/src/input.rs`。`Pressed` 的字段（最后）:

```rust
/// The controller asked for relative pointer mode.
relative: bool,
```

`plan()` 的第一行:

```rust
// 相对模式下指针不落绝对坐标。
if pressed.relative
    && let Some(events) = plan_relative(event, pressed)
{
    return events;
}
```

`plan()` 的 `match` 里，`InputKind::ReleaseAll` 那一支之前:

```rust
InputKind::PointerMode { relative } => {
    pressed.relative = *relative;
    Vec::new()
}
// A delta that arrived after relative mode had ended.
InputKind::MouseRel { .. } => Vec::new(),
```

`plan()` 之后:

```rust
/// What an event becomes while the pointer is in relative mode; `None`
/// for the events that are the same in both modes.
fn plan_relative(event: &InputKind, pressed: &mut Pressed) -> Option<Vec<INPUT>> {
    match event {
        InputKind::MouseRel { dx, dy } => Some(vec![relative_event(*dx, *dy)]),
        // The remote pointer is wherever the game put it: buttons come
        // without a position.
        InputKind::MouseButton { button, down, .. } => {
            let bit = 1u8 << (*button as u8);
            if *down {
                pressed.buttons |= bit;
            } else {
                pressed.buttons &= !bit;
            }
            Some(vec![button_event(*button, *down)])
        }
        InputKind::Wheel { dx, dy, .. } => {
            let mut out = Vec::new();
            if *dy != 0 {
                out.push(mouse_event(0, 0, MOUSEEVENTF_WHEEL, i32::from(*dy) as u32));
            }
            if *dx != 0 {
                out.push(mouse_event(0, 0, MOUSEEVENTF_HWHEEL, i32::from(*dx) as u32));
            }
            Some(out)
        }
        InputKind::MouseMove { .. } => Some(Vec::new()),
        _ => None,
    }
}

/// A relative move of `dx`/`dy` pixels: no absolute flag.
fn relative_event(dx: i16, dy: i16) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: i32::from(dx),
                dy: i32::from(dy),
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE,
                time: 0,
                dwExtraInfo: YQ_INJECT_TAG,
            },
        },
    }
}
```

4. `crates/yq-app-desktop/ui/stream_window.slint`。`callback typing-changed(bool);` 之后:

```slint
// 相对鼠标模式（"锁定指针"，游戏用）：位移按增量发，光标藏起来、到窗口边就回到中央。
in-out property <bool> relative: false;
callback toggle-relative();
callback relative-changed(bool);
changed relative => { root.relative-changed(self.relative); }
```

工具栏里"关于"按钮之前:

```slint
Button {
    text: root.relative ? "相对鼠标：开" : "相对鼠标：关";
    clicked => { root.toggle-relative(); }
}
```

"关于"面板里 `AboutSlint { }` 之后:

```slint
Text {
    text: "相对鼠标模式（游戏用）：工具栏的按钮打开，Ctrl+Alt+Shift+R 开关，窗口失去焦点时自动关闭。";
    color: #c0c0c0;
    width: 360px;
    wrap: word-wrap;
}
```

5. `crates/yq-app-desktop/src/stream_input.rs` 的 `attach()`：`on_typing_changed` 那一块之后、`install_filter_when_ready(ui.as_weak());` 之前:

```rust
{
    let weak = ui.as_weak();
    ui.on_toggle_relative(move || {
        // A read-only session never locks the pointer.
        if let Some(ui) = weak.upgrade() && ui.get_input_enabled() {
            ui.set_relative(!ui.get_relative());
        }
    });
}
{
    let (capture, weak) = (Rc::clone(&capture), ui.as_weak());
    ui.on_relative_changed(move |on| {
        capture.borrow_mut().relative(on);
        // The cursor is hidden while it is locked, and starts from the centre.
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let _ = ui.window().with_winit_window(
            |winit_window: &slint::winit_030::winit::window::Window| {
                winit_window.set_cursor_visible(!on);
                if on {
                    recenter(winit_window);
                }
            },
        );
    });
}
{
    let (capture, weak) = (Rc::clone(&capture), ui.as_weak());
    capture.borrow_mut().set_recenter(Rc::new(move || {
        if let Some(ui) = weak.upgrade() {
            let _ = ui.window().with_winit_window(
                |winit_window: &slint::winit_030::winit::window::Window| recenter(winit_window),
            );
        }
    }));
}
```

模块里加一个函数:

```rust
/// Puts the OS cursor at the centre of the window: what relative mode
/// does instead of letting the pointer leave the window.
fn recenter(winit_window: &slint::winit_030::winit::window::Window) {
    use slint::winit_030::winit::dpi::PhysicalPosition;
    let size = winit_window.inner_size();
    let centre = PhysicalPosition { x: f64::from(size.width) / 2.0, y: f64::from(size.height) / 2.0 };
    let _ = winit_window.set_cursor_position(centre);
}
```

6. `attach()` 里 winit 钩子那一块换成下面这版（多了快捷键和"失焦关相对模式"；两处都先把采集的借用放开，再去动窗口——窗口的 `changed` 回调会回来动采集）:

```rust
    let window = ui.window();
    {
        let (capture, weak) = (Rc::clone(&capture), ui.as_weak());
        // The hook is one slot per window: this is the only registration.
        window.on_winit_window_event(move |_window, event: &WinitWindowEvent| {
            let mut capture = capture.borrow_mut();
            let now = yq_core::clock::monotonic_ns();
            match event {
                WinitWindowEvent::KeyboardInput { event, is_synthetic, .. } => {
                    // winit 合成的按下/抬起（窗口得到或失去焦点时）不转发：失焦由下面的事件统一处理。
                    if !*is_synthetic && let Some(scan) = event.physical_key.to_scancode() {
                        let pressed = event.state == ElementState::Pressed;
                        // Ctrl+Alt+Shift+R 开关相对鼠标模式：R 自己不发出去。
                        if pressed && capture.toggles_relative(scan) {
                            drop(capture);
                            if let Some(ui) = weak.upgrade() && ui.get_input_enabled() {
                                ui.set_relative(!ui.get_relative());
                            }
                        } else {
                            capture.key(scan, pressed, now);
                        }
                    }
                }
                WinitWindowEvent::Ime(Ime::Preedit(text, _)) => capture.composition(!text.is_empty()),
                WinitWindowEvent::Ime(Ime::Commit(text)) => capture.commit_text(text, now),
                WinitWindowEvent::Focused(false) => {
                    capture.focus_lost(now);
                    // 光标得在别的程序里露面：相对模式随焦点一起结束。
                    drop(capture);
                    if let Some(ui) = weak.upgrade() && ui.get_relative() {
                        ui.set_relative(false);
                    }
                }
                _ => {}
            }
            EventResult::Propagate
        });
    }
```

7. 模块文档补一句相对模式，"行为规则"加：相对模式下点击照常发（带位置），被控端不用那个位置。

- [ ] **Step 4: 跑测试，确认通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-core -p yq-platform-windows -p yq-app-desktop -j 6 && cargo fmt --all && cargo clippy -p yq-core -p yq-platform-windows -p yq-app-desktop -j 6 --all-targets -- -D warnings`
Expected: `yq-platform-windows` 多 1 个单元测试；`yq-app-desktop` 的 `stream_input` 多 3 个，`ui_stream_headless` 多 1 个（共 11 个）；其余照旧；无警告。

- [ ] **Step 5: Commit**

```bash
git add crates/yq-core crates/yq-platform-windows crates/yq-app-desktop
git commit -m "feat(app): relative pointer mode for games"
```

---

---

### Task 16: `yq-bench click` ——操作手感的自动测量

设计 2.2 的 M9：主控端按下鼠标，到远端的响应显示在主控端屏幕上。同机回环上的自动测量：被控端的子进程摆一块置顶的"点击板"，主控端的子进程每隔一段向板中心发一次点击（走 Task 4 的 `InputSender`，不经过真人按键和 Slint 的事件分发），被控端用 `SendInput` 注入，点击板收到按下后当场重画并记下"重画完成"的时刻；主控端看每一帧的采集时间戳，第一帧采集时间不早于那次重画完成时刻的帧，就是第一帧"看得见这次点击"的画面，它的上屏时刻减去发点击的时刻是 `click_to_glass_ms`。

为什么用时间戳而不是像素回读：同一台机器同一个单调时钟。点击板在同步重画（`UpdateWindow` 返回）之后才戳时间；帧的 `capture_ns` 是合成器那一帧的呈现时刻，所以采集时刻不早于重画完成时刻的帧一定包含重画后的点击板。回读像素要给上屏路径加钩子，拖慢被测的东西，这里不做；结果文档的口径里写明这一条。

点击板必须真的收到每一次点击，所以 `--check` 同时看落空数：点击板记下的次数和主控端发出的次数对不上的都算落空，落空一次就不达标。

**Files:**
- Modify: `crates/yq-bench/Cargo.toml`（`windows` 特性列表加一项）、`crates/yq-bench/src/lib.rs`、`crates/yq-bench/src/report.rs`、`crates/yq-bench/src/controller.rs`、`crates/yq-bench/src/controlled.rs`、`crates/yq-bench/src/stream.rs`、`tools/run-phase1a-bench.ps1`
- Create: `crates/yq-bench/src/click.rs`、`crates/yq-bench/src/click_pad.rs`

**Interfaces:**
- Consumes: Task 1 的 `InputEvent`、`InputKind`；Task 2 的 `accept_controller_with`、`Decision`、`permission`；Task 3 的 `yq_core::input::run_input`；Task 4 的 `ControllerSession::open_input`、`InputSender::send`；Task 8 的 `SendInputInjector`；计划 A 的 `FrameTrace`（`capture_ns`、`render_done_ns`）、`ReceiverHandle::drain_traces`、`stream` 场景的子进程辅助（`controlled_command`、`controller_command`、`ChildGuard`、`WorkDirGuard`、`keep_stages`、`ensure_stage_measured`、`parse_report_json`、`child_notes`）、`DisplayOn::keep_on`、`load_note`、`resolve_bench_exe`。
- Produces:
  - `crates/yq-bench/src/click.rs`（`pub(crate) mod`）：`ClickRecord`、`ClickSample`、`Clicker`、`measure`、`click_stages`、`click_note`、`landed_from_notes`、`click_target`、`clicks_to_json`、`records_from_extra`，常量 `WARM_UP_NS`、`HOLD_NS`、`SETTLE_NS`、`PAUSE_NS`、`CLICK_NOTE`
  - `crates/yq-bench/src/click_pad.rs`（`pub(crate) mod`）：`ClickPad::new((x, y, width, height), Arc<Mutex<Vec<u64>>>) -> Result<Self, String>`、`pump_events(&mut self) -> bool`、`Drop` 销毁窗口
  - `Command::Click(ClickArgs)`：`--clicks`（默认 100）、`--out`（默认 `docs/bench/reports/click.json`）、`--check`；`ClickOpts { clicks, out, check, skip_quiet_window }`；`pub fn run_click(opts: ClickOpts) -> Result<Report, String>`（`lib.rs` 重导出）
  - `ControlledArgs` 加 `#[arg(long)] pub click_pad: bool`、`#[arg(long)] pub click_rect: Option<String>`（`x,y,w,h`，屏幕像素）、`#[arg(long)] pub click_log: Option<PathBuf>`；`ControllerArgs` 加 `#[arg(long)] pub click: Option<u32>`、`#[arg(long)] pub click_target: Option<String>`（`x,y`，协议的 0..65535 坐标）
  - `Report` 加 `#[serde(skip_serializing_if = "Option::is_none")] pub extra: Option<serde_json::Value>`（计划 A 的报告没有这个字段，读它们的代码按 `None` 处理；子进程的中间报告用它携带点击记录）
  - `BenchThresholds` 加 `click_p50_ms: f64`（默认 40.0）；`pub fn check_click(report: &Report, t: &BenchThresholds) -> Result<(), Vec<String>>`
- 点击报告的阶段（固定顺序）：`click_to_glass_ms`（发点击→那一帧上屏，门槛看它的中位数）、`click_to_pad_ms`（发点击→点击板重画完成：输入路径）、`pad_to_glass_ms`（重画完成→那一帧上屏：采集、编码、传输、解码、上屏），加上同一次运行的 `glass_to_glass_ms`、`frame_interval_ms`。备注里固定有一条 `click: <落板次数> of <发出次数> landed on the pad`。

- [ ] **Step 1: 写失败的测试**

`crates/yq-bench/src/click.rs` 里的单元测试（不开窗口、不注入）:

```rust
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    const MS: u64 = 1_000_000;

    struct Rig {
        sent: Arc<Mutex<Vec<InputEvent>>>,
        clicker: Clicker<'static>,
        now: u64,
    }

    fn rig(count: u32) -> Rig {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&sent);
        Rig {
            sent,
            clicker: Clicker::new(count, (32768, 32768), 0, move |event| {
                sink.lock().unwrap().push(event)
            }),
            now: 0,
        }
    }

    impl Rig {
        fn tick(&mut self, ms: u64) {
            self.now += ms * MS;
            self.clicker.advance(self.now, []);
        }

        fn downs(&self) -> usize {
            self.sent
                .lock()
                .unwrap()
                .iter()
                .filter(|event| matches!(event.kind, InputKind::MouseButton { down: true, .. }))
                .count()
        }

        fn sent(&self) -> Vec<InputEvent> {
            self.sent.lock().unwrap().clone()
        }
    }

    fn record(index: u32, sent_ns: u64, frames: Vec<(u64, Option<u64>)>) -> ClickRecord {
        ClickRecord {
            index,
            sent_ns,
            frames,
        }
    }

    #[test]
    fn clicks_wait_for_the_warm_up_are_held_briefly_and_pause_between() {
        let mut r = rig(3);
        r.tick(WARM_UP_NS / MS - 1);
        assert!(r.sent().is_empty(), "a click was sent during the warm-up");
        r.tick(1);
        assert_eq!(r.downs(), 1);
        let first = r.sent()[0].clone();
        assert_eq!((first.seq, first.t_ns), (1, WARM_UP_NS));
        assert!(matches!(
            first.kind,
            InputKind::MouseButton {
                button: MouseButton::Left,
                down: true,
                x: 32768,
                y: 32768
            }
        ));
        r.tick(HOLD_NS / MS - 1);
        assert_eq!(
            r.sent().len(),
            1,
            "the button was released before its hold time"
        );
        r.tick(1);
        assert_eq!(r.sent().len(), 2);
        r.tick(SETTLE_NS / MS - 1);
        assert!(r.clicker.records().is_empty());
        r.tick(1);
        assert_eq!(r.clicker.records().len(), 1);
        r.tick(PAUSE_NS / MS - 1);
        assert_eq!(
            r.downs(),
            1,
            "the next click came before the pause was over"
        );
        r.tick(1);
        assert_eq!(r.downs(), 2);
    }

    #[test]
    fn frames_captured_after_a_click_are_kept_with_that_click() {
        let mut r = rig(1);
        r.tick(WARM_UP_NS / MS);
        let sent_ns = WARM_UP_NS;
        // While the button is held the settle window has not opened yet.
        r.clicker
            .advance(r.now, [(1, sent_ns + 1, Some(sent_ns + 2))]);
        r.tick(HOLD_NS / MS);
        r.clicker.advance(
            r.now,
            [
                (2, sent_ns + 3, Some(sent_ns + 9)),
                (3, sent_ns + 20, None),
                (4, sent_ns + 35, Some(sent_ns + 40)),
            ],
        );
        r.tick(SETTLE_NS / MS);
        let records = r.clicker.records();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].index, 1);
        assert_eq!(records[0].sent_ns, sent_ns);
        assert_eq!(
            records[0].frames,
            [
                (sent_ns + 3, Some(sent_ns + 9)),
                (sent_ns + 20, None),
                (sent_ns + 35, Some(sent_ns + 40)),
            ]
        );
    }

    #[test]
    fn the_clicker_stops_after_its_count() {
        let mut r = rig(2);
        for _ in 0..200 {
            r.tick(10);
        }
        assert!(r.clicker.is_done());
        assert_eq!(r.sent().len(), 4, "two presses and two releases");
        let seqs: Vec<u32> = r.sent().iter().map(|event| event.seq).collect();
        assert_eq!(seqs, [1, 2, 3, 4]);
        assert_eq!(r.clicker.records().len(), 2);
        assert_eq!(r.clicker.records()[1].index, 2);
    }

    #[test]
    fn a_click_no_frame_confirms_is_recorded_and_the_run_goes_on() {
        let mut r = rig(2);
        r.tick(WARM_UP_NS / MS);
        r.tick(HOLD_NS / MS);
        r.tick(SETTLE_NS / MS);
        assert_eq!(r.clicker.records().len(), 1);
        assert!(r.clicker.records()[0].frames.is_empty());
        r.tick(PAUSE_NS / MS + 1);
        assert_eq!(r.downs(), 2, "the run stopped after an unconfirmed click");
    }

    #[test]
    fn a_landed_click_measures_the_input_path_and_click_to_glass() {
        let sent = 10_000_000_000;
        let painted = sent + 3 * MS;
        let clicks = [record(
            1,
            sent,
            vec![
                (sent + MS, Some(sent + 2 * MS)),
                (painted, Some(sent + 20 * MS)),
            ],
        )];
        let (samples, missed) = measure(&clicks, &[painted]);
        assert_eq!(missed, 0);
        assert_eq!(samples[0].to_pad_ms, Some(3.0));
        assert_eq!(samples[0].to_glass_ms, Some(20.0));
        assert_eq!(samples[0].pad_to_glass_ms, Some(17.0));
    }

    #[test]
    fn frames_captured_before_the_pad_repainted_do_not_count() {
        // Two frames were captured and rendered after the click was sent but
        // before the pad had repainted: they do not show the click.
        let clicks = [record(
            1,
            0,
            vec![
                (2 * MS, Some(4 * MS)),
                (4 * MS, Some(9 * MS)),
                (5 * MS, Some(12 * MS)),
                (6 * MS, Some(13 * MS)),
            ],
        )];
        let (samples, _) = measure(&clicks, &[5 * MS]);
        assert_eq!(samples[0].to_glass_ms, Some(12.0));
        assert_eq!(samples[0].pad_to_glass_ms, Some(7.0));
    }

    #[test]
    fn a_frame_that_never_rendered_is_skipped() {
        let clicks = [record(1, 0, vec![(5 * MS, None), (6 * MS, Some(14 * MS))])];
        let (samples, _) = measure(&clicks, &[5 * MS]);
        assert_eq!(samples[0].to_glass_ms, Some(14.0));
        // Nothing after the repaint rendered: the click has no glass time.
        let clicks = [record(1, 0, vec![(5 * MS, None)])];
        let (samples, _) = measure(&clicks, &[5 * MS]);
        assert_eq!(samples[0].to_glass_ms, None);
        assert_eq!(samples[0].to_pad_ms, Some(5.0));
    }

    #[test]
    fn clicks_that_did_not_land_on_the_pad_are_counted_as_missed() {
        let (samples, missed) = measure(&[record(1, 0, vec![]), record(2, 0, vec![])], &[10]);
        assert_eq!(missed, 1);
        assert_eq!(samples[1].to_pad_ms, None);
        // More pad stamps than clicks (a stray click reached the pad) counts
        // as a miss too: then something other than the bench clicked.
        let (_, missed) = measure(&[record(1, 0, vec![])], &[10, 20]);
        assert_eq!(missed, 1);
    }

    #[test]
    fn the_clicks_travel_through_the_child_report_unchanged() {
        let clicks = [
            record(1, 50, vec![(60, Some(75)), (80, None)]),
            record(2, 100, vec![]),
        ];
        let extra = clicks_to_json(&clicks);
        assert_eq!(records_from_extra(&extra).unwrap(), clicks);
        assert!(records_from_extra(&serde_json::json!({})).is_err());
        let broken = serde_json::json!({"click": {"clicks": [{"index": 1}]}});
        assert!(records_from_extra(&broken).is_err());
    }

    #[test]
    fn the_click_target_is_the_centre_of_the_pad_on_the_wire_axes() {
        // A 400x300 pad centred on a 1920x1080 screen: its centre is pixel
        // (960, 540), and the wire axes map 0..65535 onto 0..1919 and 0..1079
        // (the injector's `MOUSEEVENTF_ABSOLUTE`).
        let rect = (760, 390, 400, 300);
        assert_eq!(click_target(rect, (1920, 1080)), (32785, 32798));
        assert_eq!(click_target((0, 0, 2, 2), (1920, 1080)), (34, 61));
        assert_eq!(
            click_target((1918, 1078, 2, 2), (1920, 1080)),
            (65535, 65535)
        );
    }

    #[test]
    fn the_stages_and_the_note_carry_what_the_check_needs() {
        let samples = [
            ClickSample {
                to_pad_ms: Some(3.0),
                to_glass_ms: Some(20.0),
                pad_to_glass_ms: Some(17.0),
            },
            ClickSample {
                to_pad_ms: Some(4.0),
                to_glass_ms: None,
                pad_to_glass_ms: None,
            },
        ];
        let stages = click_stages(&samples);
        assert_eq!(
            stages
                .iter()
                .map(|stage| stage.name.as_str())
                .collect::<Vec<_>>(),
            ["click_to_glass_ms", "click_to_pad_ms", "pad_to_glass_ms"]
        );
        assert_eq!(stages[0].count, 1);
        assert_eq!(stages[0].p50, Some(20.0));
        assert_eq!(stages[1].count, 2);
        assert_eq!(landed_from_notes(&[click_note(99, 100)]), Some((99, 100)));
        assert_eq!(landed_from_notes(&["display: NOT held".to_string()]), None);
    }
}
```

`crates/yq-bench/src/click_pad.rs` 里的单元测试:

```rust
mod tests {
    use super::*;

    /// A click's mark is a rectangle of `MARK` pixels well inside the client
    /// area, whatever the count.
    #[test]
    fn marks_stay_inside_the_pad_and_wrap() {
        let r = mark_rect(0, 400, 300);
        assert_eq!(
            (r.left, r.right - r.left, r.bottom - r.top),
            (GAP, MARK, MARK)
        );
        let r9 = mark_rect(9, 400, 300);
        assert!(r9.right <= 400 && r9.top >= 0);
        // Twenty marks at 20 px a time do not fit in 400 px: the row wraps upward.
        assert!(
            mark_rect(20, 400, 300).top < mark_rect(19, 400, 300).top
                || mark_rect(19, 400, 300).right <= 400
        );
        assert!(mark_rect(3999, 400, 300).bottom <= 300);
        // A tiny window still yields a valid, non-negative rectangle.
        let tiny = mark_rect(0, 10, 10);
        assert!(tiny.left >= 0 && tiny.right <= 10.max(tiny.left + MARK));
    }
}
```

`crates/yq-bench/src/report.rs` 里加（已有的 `mod tests` 或新建）:

```rust
#[test]
fn a_click_report_passes_only_with_a_good_median_and_no_missed_click() {
    let mut samples = Samples::new();
    for ms in [22.0, 24.0, 26.0, 28.0, 30.0, 90.0] {
        samples.push(ms);
    }
    let report = Report {
        title: "click".into(),
        env: serde_json::Value::Null,
        network_label: NETWORK_LABEL.to_string(),
        stages: vec![StageStat::new("click_to_glass_ms", "ms", &samples)],
        notes: vec![crate::click::click_note(100, 100)],
        extra: None,
    };
    let thresholds = BenchThresholds::default();
    assert!(check_click(&report, &thresholds).is_ok());
    // One click the pad never saw is a miss, however good the median.
    let mut missed = report.clone();
    missed.notes = vec![crate::click::click_note(99, 100)];
    let misses = check_click(&missed, &thresholds).unwrap_err();
    assert_eq!(misses.len(), 1, "{misses:?}");
    // No note at all: the report cannot say every click landed.
    let mut silent = report.clone();
    silent.notes.clear();
    assert!(check_click(&silent, &thresholds).is_err());
    // A slow median, and a report with no stage.
    let mut slow = report.clone();
    let mut values = Samples::new();
    values.push(55.0);
    slow.stages = vec![StageStat::new("click_to_glass_ms", "ms", &values)];
    assert!(check_click(&slow, &thresholds).is_err());
    let mut empty = report.clone();
    empty.stages.clear();
    assert!(check_click(&empty, &thresholds).is_err());
}
```

（`Report` 要么派生 `Clone`，要么这个测试自己重建三份——实现时二选一，别为了测试给 `Report` 加不该有的派生。）

- [ ] **Step 2: 跑测试，确认它们因预期的原因失败**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-bench -j 6 --lib`
Expected: 编译失败，报 `click`、`click_pad` 模块不存在，`Report` 没有字段 `extra`。

- [ ] **Step 3: 实现**

两个模块都在草稿工程里编译并跑过（12 个单元测试通过，clippy 零警告）。`crates/yq-bench/src/click.rs`:

```rust
use yq_core::stats::{Samples, StageStat};

use yq_core::protocol::{InputEvent, InputKind, MouseButton};

/// How long the stream runs before the first click is sent.
pub const WARM_UP_NS: u64 = 700_000_000;
/// How long the mouse button is held.
pub const HOLD_NS: u64 = 8_000_000;
/// How long each click is observed before the next one is sent.
pub const SETTLE_NS: u64 = 200_000_000;
/// The pause after one click settled before the next is sent.
pub const PAUSE_NS: u64 = 100_000_000;

/// The start of the note every click report carries:
/// `click: <landed> of <total> landed on the pad`.
pub const CLICK_NOTE: &str = "click: ";

/// One click as the controller child saw it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClickRecord {
    /// 1-based: the order the clicks were sent in.
    pub index: u32,
    pub sent_ns: u64,
    /// `(capture_ns, render_done_ns)` of every frame captured after the
    /// click was sent, in capture order.
    pub frames: Vec<(u64, Option<u64>)>,
}

/// What one click measured, in milliseconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClickSample {
    /// The controller sent the click → the pad had repainted itself.
    pub to_pad_ms: Option<f64>,
    /// The controller sent the click → a frame that shows the pad's repaint
    /// had rendered in the controller's window.
    pub to_glass_ms: Option<f64>,
    /// The pad repainted → that frame rendered.
    pub pad_to_glass_ms: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    WarmUp,
    Idle,
    Held,
    Settling,
    Done,
}

/// Sends one click after another and keeps the frames captured after each.
/// The controller child's measurement loop advances it; `now` is
/// `monotonic_ns()`, so tests drive it on their own clock.
pub struct Clicker<'a> {
    target: (u16, u16),
    remaining: u32,
    seq: u32,
    next_step_ns: u64,
    phase: Phase,
    current: ClickRecord,
    records: Vec<ClickRecord>,
    send: Box<dyn FnMut(InputEvent) + 'a>,
}

fn button((x, y): (u16, u16), down: bool) -> InputKind {
    InputKind::MouseButton {
        button: MouseButton::Left,
        down,
        x,
        y,
    }
}

impl<'a> Clicker<'a> {
    /// `count` clicks at `target` (the wire's 0..65535 axes), the first one
    /// [`WARM_UP_NS`] after `started_ns`. `send` is the session's input
    /// sender.
    pub fn new(
        count: u32,
        target: (u16, u16),
        started_ns: u64,
        send: impl FnMut(InputEvent) + 'a,
    ) -> Self {
        Self {
            target,
            remaining: count,
            seq: 0,
            next_step_ns: started_ns + WARM_UP_NS,
            phase: Phase::WarmUp,
            current: ClickRecord {
                index: 0,
                sent_ns: 0,
                frames: Vec::new(),
            },
            records: Vec::new(),
            send: Box::new(send),
        }
    }

    /// Feeds the frames drained since the last call — `(seq, capture_ns,
    /// render_done_ns)` — and moves the machine on to `now`.
    pub fn advance(&mut self, now: u64, frames: impl IntoIterator<Item = (u64, u64, Option<u64>)>) {
        if self.phase == Phase::Settling {
            self.current.frames.extend(
                frames
                    .into_iter()
                    .map(|(_seq, capture_ns, render_done_ns)| (capture_ns, render_done_ns)),
            );
        }
        if self.phase == Phase::WarmUp {
            if now < self.next_step_ns {
                return;
            }
            self.phase = Phase::Idle;
        }
        match self.phase {
            Phase::Done | Phase::WarmUp => {}
            Phase::Idle => {
                if self.remaining == 0 {
                    self.phase = Phase::Done;
                } else if now >= self.next_step_ns {
                    self.seq += 1;
                    (self.send)(InputEvent {
                        seq: self.seq,
                        t_ns: now,
                        kind: button(self.target, true),
                    });
                    self.current = ClickRecord {
                        index: self.records.len() as u32 + 1,
                        sent_ns: now,
                        frames: Vec::new(),
                    };
                    self.phase = Phase::Held;
                    self.next_step_ns = now + HOLD_NS;
                }
            }
            Phase::Held => {
                if now >= self.next_step_ns {
                    self.seq += 1;
                    (self.send)(InputEvent {
                        seq: self.seq,
                        t_ns: now,
                        kind: button(self.target, false),
                    });
                    self.phase = Phase::Settling;
                    self.next_step_ns = now + SETTLE_NS;
                }
            }
            Phase::Settling => {
                if now >= self.next_step_ns {
                    self.records.push(std::mem::take(&mut self.current));
                    self.remaining -= 1;
                    self.phase = Phase::Idle;
                    self.next_step_ns = now + PAUSE_NS;
                }
            }
        }
    }

    /// True once every click was sent and settled.
    pub fn is_done(&self) -> bool {
        self.phase == Phase::Done
    }

    /// The clicks sent so far, in order.
    pub fn records(&self) -> &[ClickRecord] {
        &self.records
    }
}

/// Joins the controller's clicks with the pad's paint stamps. Returns one
/// sample per click and how many clicks did not land on the pad.
///
/// Same machine, one clock: the pad stamps the moment its repaint is done,
/// and a frame's `capture_ns` is the compositor's present time, so the first
/// frame captured at or after the stamp is the first one that shows the
/// repaint.
pub fn measure(records: &[ClickRecord], painted_ns: &[u64]) -> (Vec<ClickSample>, u32) {
    let mut missed = painted_ns.len().saturating_sub(records.len()) as u32;
    let samples = records
        .iter()
        .enumerate()
        .map(|(i, record)| {
            let none = ClickSample {
                to_pad_ms: None,
                to_glass_ms: None,
                pad_to_glass_ms: None,
            };
            let Some(painted) = painted_ns.get(i) else {
                missed += 1;
                return none;
            };
            let shown = record
                .frames
                .iter()
                .find(|(capture_ns, render_done_ns)| {
                    *capture_ns >= *painted && render_done_ns.is_some()
                })
                .and_then(|(_, render_done_ns)| *render_done_ns);
            ClickSample {
                to_pad_ms: Some((*painted as f64 - record.sent_ns as f64) / 1e6),
                to_glass_ms: shown.map(|render| (render as f64 - record.sent_ns as f64) / 1e6),
                pad_to_glass_ms: shown.map(|render| (render as f64 - *painted as f64) / 1e6),
            }
        })
        .collect();
    (samples, missed)
}

/// The stages a click report carries besides the stream ones.
pub fn click_stages(samples: &[ClickSample]) -> Vec<StageStat> {
    let stage = |name: &str, pick: fn(&ClickSample) -> Option<f64>| {
        let mut values = Samples::new();
        for sample in samples {
            if let Some(value) = pick(sample) {
                values.push(value);
            }
        }
        StageStat::new(name, "ms", &values)
    };
    vec![
        stage("click_to_glass_ms", |s| s.to_glass_ms),
        stage("click_to_pad_ms", |s| s.to_pad_ms),
        stage("pad_to_glass_ms", |s| s.pad_to_glass_ms),
    ]
}

/// The wire coordinates — the 0..65535 axes of the primary screen — of a
/// screen rectangle's centre.
pub fn click_target(
    (x, y, w, h): (i32, i32, i32, i32),
    (screen_w, screen_h): (i32, i32),
) -> (u16, u16) {
    let axis = |pixel: i32, size: i32| {
        (f64::from(pixel) / f64::from(size - 1) * 65535.0)
            .round()
            .clamp(0.0, 65535.0) as u16
    };
    (axis(x + w / 2, screen_w), axis(y + h / 2, screen_h))
}

/// The controller child's clicks as the JSON its report's `extra` carries.
pub fn clicks_to_json(records: &[ClickRecord]) -> serde_json::Value {
    serde_json::json!({
        "click": {
            "clicks": records.iter().map(|record| serde_json::json!({
                "index": record.index,
                "sent_ns": record.sent_ns,
                "frames": record.frames.iter()
                    .map(|(capture_ns, render_done_ns)| serde_json::json!([capture_ns, render_done_ns]))
                    .collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        }
    })
}

/// The clicks out of that JSON.
pub fn records_from_extra(extra: &serde_json::Value) -> Result<Vec<ClickRecord>, String> {
    let field = |value: &serde_json::Value, what: &str| {
        value
            .as_u64()
            .map(|number| number as u32)
            .ok_or_else(|| format!("a click record has no {what}"))
    };
    let clicks = extra
        .pointer("/click/clicks")
        .and_then(|value| value.as_array())
        .ok_or("the controller's report carries no click records")?;
    clicks
        .iter()
        .map(|click| {
            let frames = click["frames"]
                .as_array()
                .ok_or("a click record has no frames")?
                .iter()
                .map(|frame| {
                    let capture_ns = frame[0].as_u64().ok_or("a frame has no capture time")?;
                    Ok((capture_ns, frame[1].as_u64()))
                })
                .collect::<Result<Vec<_>, String>>()?;
            Ok(ClickRecord {
                index: field(&click["index"], "index")?,
                sent_ns: click["sent_ns"]
                    .as_u64()
                    .ok_or("a click record has no send time")?,
                frames,
            })
        })
        .collect()
}

/// `click: <landed> of <total> landed on the pad`.
pub fn click_note(landed: u32, total: u32) -> String {
    format!("{CLICK_NOTE}{landed} of {total} landed on the pad")
}

/// `(landed, total)` from the click note; `None` when the report has none.
pub fn landed_from_notes(notes: &[String]) -> Option<(u32, u32)> {
    let note = notes.iter().find(|note| note.starts_with(CLICK_NOTE))?;
    let mut words = note[CLICK_NOTE.len()..].split_whitespace();
    let landed = words.next()?.parse().ok()?;
    let total = words.nth(1)?.parse().ok()?;
    Some((landed, total))
}
```

`crates/yq-bench/src/click_pad.rs`:

```rust
use std::cell::Cell;
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Foundation::{
    COLORREF, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, HBRUSH, InvalidateRect,
    PAINTSTRUCT, SetBkMode, SetTextColor, TRANSPARENT, TextOutW, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetClientRect,
    GetWindowLongPtrW, HCURSOR, HICON, IsWindow, MSG, PM_REMOVE, PeekMessageW, RegisterClassW,
    SetWindowLongPtrW, TranslateMessage, WM_LBUTTONDOWN, WM_PAINT, WM_QUIT, WNDCLASS_STYLES,
    WNDCLASSW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::PCWSTR;
use yq_core::clock::monotonic_ns;

/// The fixed window title.
const WINDOW_TITLE: &str = "YQbench click pad";

/// Side of each click's mark, in pixels.
const MARK: i32 = 14;
/// Gap between marks, in pixels.
const GAP: i32 = 6;

struct PadState {
    client_w: i32,
    client_h: i32,
    clicks: Cell<u32>,
    /// The clock stamps of the clicks that landed, in order.
    painted_ns: Arc<Mutex<Vec<u64>>>,
}

pub struct ClickPad {
    pub hwnd: HWND,
    state: *mut PadState,
}

impl ClickPad {
    /// Creates a visible, borderless topmost window over the screen
    /// rectangle `(x, y, width, height)`; every click on it pushes the
    /// moment its repaint is done onto `painted_ns`.
    pub fn new(
        (x, y, width, height): (i32, i32, i32, i32),
        painted_ns: Arc<Mutex<Vec<u64>>>,
    ) -> Result<Self, String> {
        // SAFETY: the window is created, used and destroyed on this thread.
        unsafe {
            let hmodule = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
            let hinstance = HINSTANCE(hmodule.0);
            let class_name = Self::register_class(hinstance)?;
            let title_wide: Vec<u16> = WINDOW_TITLE
                .encode_utf16()
                .chain(core::iter::once(0))
                .collect();
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title_wide.as_ptr()),
                WS_POPUP | WS_VISIBLE,
                x,
                y,
                width,
                height,
                None,
                None,
                Some(hinstance),
                None,
            )
            .map_err(|e| format!("CreateWindowExW: {e}"))?;
            let mut rect = RECT::default();
            GetClientRect(hwnd, &mut rect).map_err(|e| format!("GetClientRect: {e}"))?;
            let state = Box::into_raw(Box::new(PadState {
                client_w: rect.right - rect.left,
                client_h: rect.bottom - rect.top,
                clicks: Cell::new(0),
                painted_ns,
            }));
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
            let _ = InvalidateRect(Some(hwnd), None, false);
            let _ = UpdateWindow(hwnd);
            Ok(Self { hwnd, state })
        }
    }

    /// Registers the window class once per process (never unregistered).
    fn register_class(hinstance: HINSTANCE) -> Result<&'static [u16], String> {
        static REGISTERED: OnceLock<Result<&'static [u16], String>> = OnceLock::new();
        REGISTERED
            .get_or_init(|| {
                let wide: Vec<u16> = "yq_bench_click_pad_window"
                    .encode_utf16()
                    .chain(core::iter::once(0))
                    .collect();
                let name: &'static [u16] = Box::leak(wide.into_boxed_slice());
                let wc = WNDCLASSW {
                    style: WNDCLASS_STYLES(0),
                    lpfnWndProc: Some(pad_proc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: hinstance,
                    hIcon: HICON::default(),
                    hCursor: HCURSOR::default(),
                    hbrBackground: HBRUSH::default(),
                    lpszMenuName: PCWSTR::null(),
                    lpszClassName: PCWSTR(name.as_ptr()),
                };
                // SAFETY: a struct of plain values and pointers that outlive the call.
                if unsafe { RegisterClassW(&wc) } == 0 {
                    // SAFETY: a thread-local read.
                    return Err(format!("RegisterClassW: {}", unsafe { GetLastError() }));
                }
                Ok(name)
            })
            .clone()
    }

    /// Processes one round of the window's messages. Returns false once the
    /// window has been closed or on `WM_QUIT`.
    pub fn pump_events(&mut self) -> bool {
        let mut msg = MSG::default();
        // SAFETY: `msg` is a valid out-pointer and the window is this thread's.
        unsafe {
            while PeekMessageW(&mut msg, Some(self.hwnd), 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    return false;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            IsWindow(Some(self.hwnd)).as_bool()
        }
    }
}

impl Drop for ClickPad {
    fn drop(&mut self) {
        // SAFETY: the window and the state belong to this thread.
        unsafe {
            if IsWindow(Some(self.hwnd)).as_bool() {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.hwnd);
            }
            drop(Box::from_raw(self.state));
        }
    }
}

/// Where the `index`-th click's mark (0-based) is painted, relative to the
/// client area: a row along the bottom that wraps.
fn mark_rect(index: u32, client_w: i32, client_h: i32) -> RECT {
    let per_row = ((client_w - GAP) / (MARK + GAP)).max(1);
    let index = index % 4000; // stays positive whatever the count
    let (col, row) = (index as i32 % per_row, index as i32 / per_row);
    RECT {
        left: GAP + col * (MARK + GAP),
        top: client_h - GAP - MARK - row * (MARK + GAP),
        right: GAP + col * (MARK + GAP) + MARK,
        bottom: client_h - GAP - row * (MARK + GAP),
    }
}

unsafe extern "system" fn pad_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: every call below takes the handle and arguments of this message.
    unsafe {
        if msg == WM_LBUTTONDOWN {
            let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PadState;
            if !state.is_null() {
                (*state).clicks.set((*state).clicks.get() + 1);
                // 重画同步完成后才戳时间：这一刻之后合成器给出的桌面帧才带着这次点击的痕迹。
                let _ = InvalidateRect(Some(hwnd), None, false);
                let _ = UpdateWindow(hwnd);
                (*state)
                    .painted_ns
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(monotonic_ns());
                return LRESULT(0);
            }
        }
        if msg == WM_PAINT {
            let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const PadState;
            if !state.is_null() {
                paint(hwnd, &*state);
                return LRESULT(0);
            }
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

/// Dark background, a crosshair at the centre, a counter and one mark per
/// click along the bottom.
unsafe fn paint(hwnd: HWND, state: &PadState) {
    // SAFETY: called from the window's own `WM_PAINT` with its handle.
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        if hdc.is_invalid() {
            return;
        }
        let background = CreateSolidBrush(COLORREF(0x00_20_20_20));
        FillRect(hdc, &ps.rcPaint, background);
        let _ = DeleteObject(background.into());
        let centre = RECT {
            left: state.client_w / 2 - 30,
            top: state.client_h / 2 - 30,
            right: state.client_w / 2 + 30,
            bottom: state.client_h / 2 + 30,
        };
        let cross = CreateSolidBrush(COLORREF(0x00_2A_A5_FF));
        FillRect(hdc, &centre, cross);
        let _ = DeleteObject(cross.into());
        let mark = CreateSolidBrush(COLORREF(0x00_00_FF_50));
        let clicks = state.clicks.get().min(4000);
        for index in 0..clicks {
            FillRect(hdc, &mark_rect(index, state.client_w, state.client_h), mark);
        }
        let _ = DeleteObject(mark.into());
        let text: Vec<u16> = format!("clicks {}", state.clicks.get())
            .encode_utf16()
            .collect();
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = SetTextColor(hdc, COLORREF(0x00_E0_E0_E0));
        let _ = TextOutW(hdc, 8, 8, &text);
        let _ = EndPaint(hwnd, &ps);
    }
}
```

其余接线:

- `crates/yq-bench/Cargo.toml`：`windows` 特性列表加 `Win32_System_LibraryLoader`（点击板窗口用 `GetModuleHandleW` 取模块句柄）。工作区表里已有这一项，此前只是靠别的 crate 带进来的；按规矩自己声明。`Cargo.lock` 不变。
- `lib.rs`：`pub(crate) mod click;`、`pub(crate) mod click_pad;`；`Command::Click(ClickArgs)`、`ClickOpts`、`From<ClickArgs>`（照 `StreamArgs` 的写法，`skip_quiet_window` 命令行恒为假）；`run_command` 加一支：`click::run_click(opts.clone())?` → `stream::print_table(&report)` → `--check` 时 `check_click`。四个子角色的参数结构各加字段，`stream.rs` 的 `controlled_command`/`controller_command` 把它们接到命令行上（`Option` 字段为 `None` 时不加参数）。
- `report.rs`：`Report.extra`；`BenchThresholds.click_p50_ms = 40.0`；`check_click`——`click_to_glass_ms` 的中位数不超过 `click_p50_ms`（没有这个阶段算不达标）；`landed_from_notes` 必须给出 `(landed, total)` 且两者相等，否则一条不达标（没有这条备注也算）；再并上 `display_not_held`、`compositor_unpaced`、`window_not_cloaked` 三条作废备注（和另两个检查一样）。
- `controlled.rs`（被控端子进程）：
  - `--click-pad` 时在起端点之前起"点击板线程"：建 `ClickPad`，位置和尺寸来自 `--click-rect`，`Arc<Mutex<Vec<u64>>>` 由调用方交进去；线程每 10 ms `pump_events()` 一次，直到 `stop` 标志置位（与场景线程同一写法）；创建结果经通道交回，失败即整轮失败。
  - 一轮结束后（`run_rounds` 返回之后），把 `Arc` 里的时间戳写成 JSON（一个对象，键 `painted_ns`，值是时间戳数组）到 `--click-log`（先写 `.tmp` 再改名，和票据同一个写法）。
  - 会话建立后、发送管线起好之后，取来输入流并用 `SendInputInjector::new()` 跑 `run_input`（`yq_core::input::run_input(session.clone(), recv, Box::new(injector))`，`tokio::spawn`，会话结束时等它最多 1 s）。**这一步要求被控端授予可控制权限**：被控端子进程用 `accept_controller_with(.., |request| async move { Decision::Allow(request.requested) })`（Task 2），其余角色不变（`accept_controller` 照旧）。被控端的授权提示是给人的，基准里没有人在场。
  - 这一步是本计划里被控端第一次真的注入输入：被控端子进程只在 `--click-pad` 时启动输入通道。
- `controller.rs`（主控端子进程）：
  - `connect_controller(.., permission::CONTROL, ..)`（`--click` 时请求可控制；否则照旧请求只读——`run_click` 之外的场景不变）。
  - `run_measurement`：有 `--click` 时握手后 `session.open_input().await`，解析 `--click-target`，建 `Clicker::new(count, target, started_ns, move |event| { let _ = input.send(event); })`。测量循环改成每 10 ms 一轮（没有 `--click` 时仍是 100 ms），每轮先 `receiver.drain_traces()` 累进 `all_traces`，再 `clicker.advance(monotonic_ns(), traces.iter().map(|t| (t.seq, t.capture_ns, t.render_done_ns)))`。循环结束后不再 `drain_traces`，`build_report` 用 `&all_traces`；`ReportInput` 加 `clicks: &[ClickRecord]`，`build_report` 把 `clicks_to_json` 写进 `extra`（没有点击记录时是 `None`）。统计浮层的刷新照旧。
- `click.rs` 的 `run_click`（接在上面两个模块之后）:
  1. `DisplayOn::keep_on()`、`load_note(opts.skip_quiet_window)`、`resolve_bench_exe()`、`WorkDirGuard::create()`，`create_parent_dirs(&opts.out)`——与 `run_stream` 同一套。
  2. 主屏尺寸取 `GetSystemMetrics(SM_CXSCREEN/SM_CYSCREEN)`；点击板 400×300 放在正中；`target = click_target(rect, screen)`。
  3. 先起被控端：`Source::Desktop`、1920×1080、8000 kbit/s、`seconds = 45`、`click_pad: true`、`click_rect`、`click_log`；隔 `CHILD_GRACE` 起主控端：`click: Some(opts.clicks)`、`click_target`、`seconds = 45`。两个子进程都带 `YQ_BENCH_LOAD_NOTE`、`YQ_BENCH_DISPLAY_NOTE`。
  4. 等两个子进程退出（上限 `45 + 60` 秒）、`ensure_success`；读主控端的中间报告和点击板的日志。
  5. `records = records_from_extra(child["extra"])`、`(samples, missed) = measure(&records, &painted)`；`landed = opts.clicks − missed`。阶段：`click_stages(&samples)` 之后接 `keep_stages(child, &["glass_to_glass_ms", "frame_interval_ms"])?`；备注：子进程的备注加 `click_note(landed, opts.clicks)`；`ensure_stage_measured(&child, "glass_to_glass_ms")?`；`extra: None`；`write_json`。
- `tools/run-phase1a-bench.ps1`：命令表里四项的 `[n/4]` 改成 `[n/5]`，末尾加第五项：

```powershell
    [pscustomobject]@{ Name = "[5/5] click --check"
        Args = @("click", "--clicks", "100", "--check", "--out", "docs/bench/reports/phase1b-click.json")
        Log = "5-click.log"
        Report = "docs/bench/reports/phase1b-click.json"
        Check = $true }
```

  文件头和命令表上方的注释里"四条命令"改成"五条"，并写明第五条会真的移动光标、点击一百次：脚本开头已经要求桌面解锁、用户离开，这一条的备注里再强调一次。

- [ ] **Step 4: 跑测试，确认通过**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && timeout 900 cargo test -p yq-bench -j 6 && cargo fmt --all && cargo clippy -p yq-bench --all-targets -j 6 -- -D warnings`
Expected: 13 个新单元测试通过（两个模块里的 12 个，加 `report.rs` 里的 1 个）；计划 A 的基准测试（含 `a_frameless_child_report_fails_the_run`、`the_resolver_finds_the_bench_binary_from_the_test_harness`、门槛检查的那些）不受影响；无警告。**不要**在这一步跑 `yq-bench click`：它会注入输入。

- [ ] **Step 5: 桌面上的一次冒烟（控制者在解锁的桌面上、用户不在场时跑）**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && cargo build --release -p yq-bench -j 6 && "$CARGO_TARGET_DIR/release/yq-bench.exe" click --clicks 5 --out "$TEMP/yq-click-smoke.json"; echo "exit $?"`
Expected: 退出码 0；表里 `click_to_glass_ms` 有 5 个样本，备注 `click: 5 of 5 landed on the pad`。落空不为 0 时按 Task 18 步骤 3 的顺序查（点击板被盖住、`SendInput` 被 UIPI 挡住、被控端没拿到可控制权限）。5 次点击的冒烟只为确认链路是通的，不是测量。

- [ ] **Step 6: Commit**

```bash
git add crates/yq-bench tools/run-phase1a-bench.ps1
git commit -m "feat(bench): the click scenario measures click-to-glass on the loop"
```

---

---

### Task 17: 第一次画文字的时间花在哪

计划 A 结果文档"给计划 B、C 的输入"第 1 条：冷启动到首帧里最大的一项是渲染器第一次画文字——基准窗口 1.3–1.7 s，应用的串流窗口 2.5 s，之后的渲染只要几毫秒；跨网络首帧 ≤ 500 ms 的目标在这一项降下来之前达不到。那句话的结尾是"要先弄清这段时间花在哪（字体、字形图集、着色器编译），再决定是预热还是换渲染路径"。这个任务就是把它弄清：给打补丁的那份 Slint 渲染器加一个开关式的计时（`YQ_TEXT_TIMING`），跑一个几分钟的实验，把数写进结果文档。修法不在这个计划里——数出来才知道该预热什么。

实验的做法：同一次运行里先显示一个**没有文字**的串流窗口，再显示一个**带中文**的。第一次渲染付的是管线、着色器和第一次呈现；第二次多付的才是文字。渲染器把每次渲染的总时长和每个字体的装载时长打到标准错误上，三者相减就把时间分给了"着色器与管线""字体装载（读文件加解析）""排版、栅格化、字形图集"。

补丁本身在草稿工程里的一份拷贝上编译并过了一遍 clippy 和 rustfmt（`scratch/vendor-timing`）；实验测试要真窗口和显卡，没有跑过。

**Files:**
- Modify: `vendor/i-slint-renderer-femtovg/font_cache.rs`、`vendor/i-slint-renderer-femtovg/lib.rs`、`vendor/i-slint-renderer-femtovg/YQDESK-PATCH.md`
- Create: `crates/yq-app-desktop/tests/first_text.rs`、`docs/bench/reports/phase1b-first-text.txt`

**Interfaces:**
- Consumes: 计划 A 的 `StreamWindowHandle`、补丁说明里的核对命令。
- Produces: 环境变量 `YQ_TEXT_TIMING`（设了非空值就计时；不设时代码路径和现在完全一样，只多一次 `var_os`）；标准错误上的两类行：`yq text timing: render #N on this thread: X ms`（每个线程的前八次渲染）和 `yq text timing: font load (B bytes, index I): X ms`。

- [ ] **Step 1: 写实验**

`crates/yq-app-desktop/tests/first_text.rs`（桌面测试，默认不跑；一个二进制一个平台，见 `ui_handles_cross_thread.rs` 的注释）:

```rust
//! 第一次画文字的计时实验（桌面测试，默认不跑）：
//! `YQ_TEXT_TIMING=1 cargo test -p yq-app-desktop -j 6 --test first_text -- --ignored --nocapture`
//! 先显示一个没有文字的串流窗口，再显示一个带中文的：第一次渲染付的是管线、着色器和第一次
//! 呈现，第二次多付的才是文字。逐项的时长由打补丁的渲染器打到标准错误上。

use std::time::Duration;

use slint::ComponentHandle as _;
use yq_app_desktop::ui::StreamWindowHandle;

#[test]
#[ignore = "需要桌面会话和显卡（会弹出真实窗口）"]
fn the_first_text_render_is_split_into_fonts_and_the_rest() {
    let plain = StreamWindowHandle::new().unwrap();
    plain.set_status(String::new());
    plain.set_physical_size(640, 360);
    plain.show().unwrap();
    let text = StreamWindowHandle::new().unwrap();
    text.set_status("连接中… 被控端的公钥：a1b2c3d4e5f6".into());
    text.set_physical_size(640, 360);
    text.show().unwrap();
    // 看门狗：6 秒后退出事件循环（与 `ui_handles_cross_thread` 同一写法）。
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(6));
        let _ = slint::quit_event_loop();
    });
    let _ = slint::run_event_loop();
}
```

- [ ] **Step 2: 在桌面上跑一次，确认还没有计时**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && export YQ_TEXT_TIMING=1 && timeout 300 cargo test -p yq-app-desktop -j 6 --test first_text -- --ignored --nocapture 2>&1 | grep -c "yq text timing"`
Expected: `0`（补丁还没打）。先只编译一遍确认测试本身写得对：`cargo test -p yq-app-desktop -j 6 --test first_text --no-run`。

- [ ] **Step 3: 给渲染器打补丁**

`vendor/i-slint-renderer-femtovg/font_cache.rs`：`or_insert_with` 的闭包换成一次调用，文件末尾（`thread_local!` 之前）加两个函数:

```rust
            .or_insert_with(move || load_font(&text_context, font))
```

```rust
// YQdesk patch: opt-in timing of font loads, for the startup investigation
// (plan B Task 17). With `YQ_TEXT_TIMING` set, each load is logged to stderr.
fn load_font(text_context: &femtovg::TextContext, font: &parley::FontData) -> femtovg::FontId {
    let started = std::time::Instant::now();
    let id = text_context
        .add_shared_font_with_index(font.data.clone(), font.index)
        .unwrap();
    if text_timing() {
        eprintln!(
            "yq text timing: font load ({} bytes, index {}): {} ms",
            font.data.len(),
            font.index,
            started.elapsed().as_millis()
        );
    }
    id
}

/// YQdesk patch: whether the text renderings are timed (`YQ_TEXT_TIMING`).
pub(crate) fn text_timing() -> bool {
    std::env::var_os("YQ_TEXT_TIMING").is_some_and(|value| !value.is_empty())
}
```

`vendor/i-slint-renderer-femtovg/lib.rs`：`pub struct FemtoVGRenderer<B: GraphicsBackend>` 之前加:

```rust
// YQdesk patch: logs how long a render took when `YQ_TEXT_TIMING` is set
// (the first eight on each thread).
struct RenderTiming(Option<(std::time::Instant, u32)>);

impl RenderTiming {
    fn start() -> Self {
        thread_local!(static RENDERS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });
        let count = RENDERS.with(|count| count.get());
        RENDERS.with(|count| count.set(count.get() + 1));
        Self(
            (count < 8 && crate::font_cache::text_timing())
                .then(|| (std::time::Instant::now(), count + 1)),
        )
    }
}

impl Drop for RenderTiming {
    fn drop(&mut self) {
        if let Some((started, count)) = self.0 {
            eprintln!(
                "yq text timing: render #{count} on this thread: {} ms",
                started.elapsed().as_millis()
            );
        }
    }
}
```

`internal_render_transformed` 的第一行（`let surface = match self.graphics_backend.begin_surface_rendering()?` 之前）:

```rust
        // YQdesk patch: opt-in timing of the first renders (`YQ_TEXT_TIMING=1`),
        // for the startup investigation (plan B Task 17).
        let _timing = RenderTiming::start();
```

（它是个守卫：函数有几处提前返回，哪一处返回都会在离开作用域时打一行。）

`YQDESK-PATCH.md`：开头那份清单里补上 `font_cache.rs` 和 `lib.rs` 里标了 `// YQdesk patch:` 的行；"What"一节后面加一段 `YQ_TEXT_TIMING`——它是什么、为什么留在仓库里（以后换 Slint 版本或者换渲染路径时还要再量）、不设时代码路径不变。

- [ ] **Step 4: 格式、静态检查、核对补丁范围**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && cargo fmt --all && cargo clippy -p i-slint-renderer-femtovg -j 6 --all-targets -- -D warnings && timeout 900 cargo test -p yq-app-desktop -j 6 --test first_text --no-run`
Expected: 无警告；测试编译。再照 `YQDESK-PATCH.md` 开头那条命令和 registry 里的原包比一次：多出来的应当只有清单里列的那些。

- [ ] **Step 5: 在桌面上量（控制者在解锁的桌面上跑，共三次）**

Run: `cd <worktree> && export PATH="/c/Users/FLY/.cargo/bin:$PATH" && export CARGO_TARGET_DIR="<车道构建目录>" && export YQ_TEXT_TIMING=1 && for i in 1 2 3; do echo "=== run $i"; timeout 300 cargo test -p yq-app-desktop -j 6 --test first_text -- --ignored --nocapture 2>&1 | grep "yq text timing"; done | tee docs/bench/reports/phase1b-first-text.txt`
Expected: 每次都有 `render #1`（没有文字的那个窗口）和 `render #2`（带中文的那个），`render #2` 之前有若干行 `font load`。冷热差别大（第一次运行才是冷的：磁盘缓存里没有字体文件），文件开头记一句哪一次是重启后第一次。

把三次的中位数填成结果文档里的一张表（Task 18 的结果文档里留了位置）：

| 段 | 怎么算 | 中位数 |
| --- | --- | --- |
| 着色器、管线与第一次呈现 | `render #1` | |
| 字体装载（读文件加解析） | `render #2` 之前的 `font load` 之和，并记下装了几个、各多大 | |
| 排版、栅格化、字形图集 | `render #2` 减去上一行 | |

表后面写结论（三选一，数说话）：字体装载占大头 → 该在 `show()` 之前把要用的字体交给渲染器，并让这段时间和端点、解码器的启动并行，这是计划 C 的启动优化；排版、栅格化、图集占大头 → 看无文字那次是否也大（是则是管线或着色器，考虑预编译管线或换渲染路径）；两样都不大、可应用窗口仍然慢 → 时间不在渲染器里，回到 `diag-startup-report` 那条线去查。

- [ ] **Step 6: Commit**

```bash
git add vendor/i-slint-renderer-femtovg crates/yq-app-desktop/tests/first_text.rs docs/bench/reports/phase1b-first-text.txt
git commit -m "diag(render): opt-in timing of the first text renders and font loads"
```

---

---

### Task 18: 测量、结果文档与设计文档回写

**Files:**
- Create: `docs/bench/phase1b-results.md`、`docs/bench/reports/phase1b-click.json` 以及计划 A 四份报告在计划 B 代码上的新版本
- Modify: `docs/superpowers/specs/2026-12-16-yqdesk-design.md`（第 8 节第 1 步一行；7.1、7.3、7.6、7.7、7.9、7.10 里本计划落地的内容）

**Interfaces:**
- Consumes: Task 16 的 `yq-bench click` 和加了第五条命令的 `tools/run-phase1a-bench.ps1`。

**计划 B 的通过标准**

| 编号 | 命令 | 标准 |
|---|---|---|
| B-1 | `yq-bench click --check` | `click_to_glass_ms` 中位数 ≤ 40ms，没有落空的点击（`missed = 0`） |
| B-2 | `tools/run-phase1a-bench.ps1` 的前两条（计划 A 的 A-1、A-2） | 在计划 B 的代码上仍然达标：画面延迟中位数 ≤ 20ms、帧率 ≥ 58、首帧中位数 ≤ 150ms |
| B-3 | 以上报告和脚本已提交 | 别人照着脚本能复现 |

同机回环、内部时间戳（主控端点击时刻到主控端渲染完成，不含显示器扫描），报告里必须这样标。`click` 是自动点击（走 `InputSender`，不经过真人按键和 Slint 的事件分发），结果文档写明。"看得见这次点击"的判据是帧的采集时间戳不早于点击板重画完成的时刻，**没有做像素回读**，口径里写明。

- [ ] **Step 1: 测量前的检查**

1. `git status` 干净，`cargo build --release -p yq-bench -p yq-app-desktop -j 6` 通过。
2. 桌面解锁、显示器亮着、用户离开：**`click` 会真的移动光标并点击 100 次**，用户在机器旁边时不许跑。用户一回来（有任何输入）这次运行作废，重来。
3. 负载：照计划 A 的做法，记录测量前 3 秒的 CPU 占用（脚本自己会记）；机器上有模拟器或别的重负载时先请用户决定。

- [ ] **Step 1b: 人工验收（控制者在解锁的桌面上做；真人手感那一条请用户来）**

自动化测试覆盖不到真人的手。测量之前，用 `--release` 构建的两个进程（被控端 `controlled`、主控端 `controller <票据>`）在同机回环上过一遍，每条记通过或不过：

1. 被控端的授权提示：分别点"允许控制""仅允许观看""拒绝"，主控端分别得到可控制窗口、带"只读"标记且点不动的窗口、连接被拒的错误。
2. 可控制会话：点击、双击、右键、拖动窗口、滚轮上下、前进/后退侧键，都落在远端的同一个位置上；同机回环下光标不会自己走、不会连点（注入过滤器起作用的证据）。
3. 键盘：字母、数字、组合键（Ctrl+A、Alt+Tab）、方向键；按住不放时远端只重复一次；切换到别的窗口后回来，远端没有卡住的键。
4. 中文输入法：在串流窗口里拼"nihao"选"你好"，远端收到"你好"，中间的字母没有各发一次。
5. 工具栏的文字输入框：输入"你好"回车，远端收到"你好"，这些按键没有同时作为按键发到远端。
6. 剪贴板：主控端复制一段文字，被控端粘贴出来；反过来一次；工具栏关掉开关后不再同步；同机回环下不会来回抖。
7. 公钥告警：停掉被控端，删掉数据目录里的 `node.key` 再启动（身份变了），主控端连接时弹出告警，两个公钥都在；点"取消"连接失败，再来一次点"信任并连接"连上，之后再连不再问。
8. 相对鼠标模式：打开后光标藏起来，在"画图"一类程序里能一直往一个方向移动光标；Ctrl+Alt+Shift+R 或切到别的窗口后光标回来、恢复绝对映射。
9. 统计面板、关于面板、全屏、断开按钮；全屏下顶边停一下工具栏出来，路过不出来。
10. **请用户试一次**（第 2、3 条）：手感上有没有说不出的别扭——跟在本地操作比，点击有没有延迟感、拖动跟不跟手。这一条没有数字，只记用户的原话。

哪一条不过，先修（修在这条车道里，照 TDD），再测量。修不了的写进结果文档的未验证项。

- [ ] **Step 2: 跑脚本**

Run: `powershell -NoProfile -ExecutionPolicy Bypass -File tools/run-phase1a-bench.ps1`
Expected: 五份报告落在 `docs/bench/reports/`；带 `--check` 的三条（first-frame、1080p scene、click）退出码都是 0。计划 A 的四份报告被新版本覆盖——它们是同一台机器同一组场景在计划 B 代码上的数字，正好用来对照有没有回归。脚本运行期间（约 14 分钟）不要碰鼠标键盘。

- [ ] **Step 3: B-1 不达标时按这个顺序查**

1. 先看有效性备注：`display: NOT held`、`compositor: UNPACED`、`controller window: NOT cloaked` 任一出现，这次运行无效，不是指标不达标。
2. `missed > 0`：被控端的点击没有落空的原因只有几种——点击板被别的窗口盖住（它是置顶的，只有用户在操作才会发生）、`SendInput` 被 UIPI 挡住（桌面上有提权的窗口在前台）、注入器没拿到可控制权限（看被控端子进程的日志）。逐个排除，写进结果文档。
3. 中位数高：先看同一次运行里的 `glass_to_glass_ms`——它应当仍在 11 ms 左右；两者的差就是输入路径、点击板重画和等待合成这几段。`click_to_pad_ms`（发点击到点击板重画完成）应当在几毫秒：它大，说明 `SendInput` 到点击板 `WM_LBUTTONDOWN` 这一段慢（提权窗口、UIPI、负载）；它不大而总中位数大，时间花在等合成和采集上，和输入无关。
4. 查出来的原因和处理写进结果文档。查不出就如实记"未达标"，不调门槛。

- [ ] **Step 4: 写结果文档**

`docs/bench/phase1b-results.md`，固定六节：一、命令与环境（含"测量期间用户不在场"的记载和两次作废运行的记录方式沿用计划 A 的做法）；二、结果表（`click_to_glass_ms` 的中位数、95 分位、99 分位、最大值、点击次数、落空次数；B-2 的两组回归数字）；三、对照上面的通过标准；四、一次点击的延迟由哪些段组成（输入路径、点击板重画、等待合成、采集到上屏各环），和玻璃到玻璃的差；加一节第一次画文字的归因（Task 17 的那张表和结论）；五、未验证项和原因（跨机器的操作手感、真人手感、输入法拼字的真实使用、相对鼠标模式在游戏里的表现、UAC 窗口、真实中继路径的"直连/中继"显示）；六、给计划 C 的输入。每个数字旁边写它来自哪份报告。数字不手抄：照计划 A 的 `fill-results.py`（在计划 A 的 SDD 工作区 `.superpowers/sdd/2026-12-17-phase1a-stream/` 里）写一个 `fill-results-b.py`，从 JSON 报告算出中位数、分位数和落空数，生成结果表的各行；脚本放在本计划的 SDD 工作区，不进仓库。

- [ ] **Step 5: 回写设计文档**

同样用一次性脚本做（照计划 A 的 `apply-writeback.py` 写 `apply-writeback-b.py`，放 SDD 工作区，不进仓库）：数字取自报告，每个锚点在文档里必须恰好出现一次，否则一处都不写；跑完用 `git diff` 逐行核对。

- 第 8 节第 1 步一行：在计划 A 的结果之后追加 `**计划 B 结果（<日期>，同机回环，docs/bench/phase1b-results.md）**：操作手感 <M9 中位数> ms（自动点击，100 次的中位数），<达标|未达标>（门槛 ≤ 40ms）；键鼠、剪贴板文字、授权提示、工具栏和统计面板已落地；弱网留给计划 C`。
- 7.1 "私钥存系统的安全存储"一条：加"实现已落地：Windows 上私钥经 DPAPI 保护存在数据目录，节点公钥跨次运行不变；读不出来时换新密钥并提示身份已变"。
- 7.3 "流优先级"一条：加"实现已落地：控制流、输入流和关键帧优先级最高、其余的帧保持默认、剪贴板最低（iroh 的 `set_priority`，数值大的先发）"。
- 7.6 输入：加"实现已落地：扫描码按键、Unicode 文字（含输入法提交）、鼠标绝对位移走数据报、点击和滚轮自带位置；相对鼠标模式（锁定指针）供游戏使用；失焦和断线时释放全部按键；同机运行时注入的事件带标记、不会被采回去"。
- 7.7 剪贴板：加"实现已落地：文字双向同步，主控端可开关；只读会话不同步"。
- 7.9 授权：加"实现已落地：被控端弹窗确认（允许控制 / 仅允许观看 / 拒绝，30 秒不答按拒绝），只读会话在核心里不注入任何输入、不收发剪贴板；主控端遇到公钥变化先弹告警，人点了信任才连；密码和可信设备名单在第 2 步"。
- 7.10 界面：加"实现已落地：串流窗口工具栏（全屏、剪贴板开关、统计、文字输入、相对鼠标、关于、断开）、统计面板、关于面板（含 Slint 署名）、被控端连接提示；显示器切换、文件、画质档位随第 2 步和计划 C"。
- 只改这几处；其余【待验证】原样保留。

- [ ] **Step 6: 全量检查**

Run: `powershell -NoProfile -ExecutionPolicy Bypass -File tools/check.ps1`
Expected: fmt、clippy、全部默认测试通过。另在解锁的桌面上跑 `cargo test -p yq-platform-windows -p yq-bench -p yq-app-desktop -j 6 -- --ignored --skip dxgi_returns_none`，全部通过——其中有会注入输入的（`input_inject`）、改写剪贴板的（`clipboard`）、弹真窗口的（`ui_stream_desktop`、`first_text`、`node_key`、`app_smoke`），都要用户不在场时跑；`dxgi_returns_none_on_static_screen` 仍按计划 A 的办法盖屏单独跑。

- [ ] **Step 7: Commit**

```bash
git add docs/bench docs/superpowers/specs/2026-12-16-yqdesk-design.md
git commit -m "docs: phase 1B results and spec write-back"
```

---

## 完成定义

Task 18 之后：对 `phase1b-control` 做一次整体审阅（从 `main` 分叉点到头），修复、复审；然后请用户确认后再并入 `main`。不推送。执行期间凡是偏离本计划的决定（接口改名、门槛口径、计划没写到的情况怎么处理）记进账本，并入 `main` 前列给用户过目。

---
