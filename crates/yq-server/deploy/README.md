# yq-server 部署

yq-server 是一个自托管服务器：单个二进制里装着**目录 API**（注册、短 ID、
在线状态、地址簿、中继地址下发）和**内嵌 iroh 中继**（纯 HTTP）。媒体从不
经过服务器；中继只转发两端之间端到端加密的 QUIC 字节（或协助打洞），看不见
任何会话内容。

规模按个人与小团队自托管设计（几千台设备），数据落 SQLite 单文件。

## 命令行选项

| 选项 | 默认 | 说明 |
|---|---|---|
| `--http <addr>` | `0.0.0.0:8710` | 目录 API 的监听地址。 |
| `--db <path>` | （必填） | SQLite 数据库文件路径。 |
| `--registration-code <code>` | 环境 `YQ_SERVER_REGISTRATION_CODE` | 设备注册必须出示的注册码；两者都没给时**首跑生成**，明文只打印一次，库里只存 Argon2id 哈希。注册码是机密：别写进命令行历史、别写进受版本控制的文件。 |
| `--relay <on\|off>` | `on` | `off` 关闭内嵌中继（只留目录 API）。 |
| `--relay-http <addr>` | `0.0.0.0:8711` | 中继的 HTTP 监听地址。 |
| `--relay-quic <addr>` | 关 | QUIC 中继监听。**必须带 TLS 证书**：没有证书服务器拒绝启动（iroh 的 `TlsNotConfigured`）；v1 默认不开，TLS 由反代终结。 |
| `--public-host <host>` | 空 | 对外宣告的主机名：设备拿到的中继地址是 `http://<public-host>:<中继端口>`。留空（或空白）时改用每个请求的 Host 头拼地址，只适合回环/同机测试。 |

## 直接运行（systemd 示例）

生产建议：API 与中继只绑回环/内网地址，前面放一个反向代理终结 TLS。

```ini
# /etc/systemd/system/yq-server.service —— 示例，按需调整
[Unit]
Description=YQdesk self-hosted directory and relay
After=network-online.target
Wants=network-online.target

[Service]
User=yq
StateDirectory=yq
ExecStart=/usr/local/bin/yq-server \
  --db /var/lib/yq/yq.sqlite \
  --http 127.0.0.1:8710 \
  --relay-http 127.0.0.1:8711 \
  --public-host relay.example.com
# 注册码等机密放在这里（文件权限 600），不要写进本单元文件或命令行：
EnvironmentFile=-/etc/yq/server.env
Restart=on-failure

[Install]
WantedBy=multi-user.target
```

`/etc/yq/server.env` 里可以放 `YQ_SERVER_REGISTRATION_CODE=...`；什么都不放
则首跑自动生成一个注册码并在日志输出一次。

## Docker

`deploy/docker-compose.yml` 起单服务 `yq-server`：卷 `./data:/data`，端口
`8710`、`8711`，健康检查打 `/health`。构建上下文是仓库根（工作区把
`vendor/` 里的补丁钉进了根清单），真实部署前建议配 `.dockerignore` 排除
`docs/`、`spikes/`、`tools/` 等无关目录。

```bash
cd crates/yq-server/deploy
YQ_PUBLIC_HOST=relay.example.com docker compose up -d --build
```

**未验证**：本机没有 docker，Dockerfile 与 compose 只做过书面检查（端口、
卷、健康检查、环境变量名逐项对过）；第一次真实 `up` 在计划末尾
《留给正式测量的清单》里。

## TLS 与反向代理

- v1 的中继是**纯 HTTP**（无 TLS）：监听回环或内网地址，由操作者的反向代理
  终结 TLS。客户端把 `http(s)` 的中继地址换 `ws(s)` 连接（iroh 的行为），
  所以反代需要同时转发普通请求与 WebSocket 升级。
- 设置了自定义中继后，**n0 的公共中继与地址查找一律关闭，这台自托管服务器
  的目录就是唯一的地址查找来源**——目录不可达时只剩局域网直连可用。
- 目前下发的中继地址是 `http://<public-host>:<中继端口>`：反代需要把这个
  端口原样转发给中继（`https://` 形式的下发地址留给带 TLS 证书的部署，
  见清单）。
- 走中继的会话起步码率封顶 20000 kbps 由被控端的会话守护执行；服务器不下发
  任何限速值。
- 中继自身的准入保持默认开放（iroh 的 `AllowAll`）：自托管服务器的准入靠
  "只有注册设备能查询目录"，中继只转发加密包，不增设自己的准入。
