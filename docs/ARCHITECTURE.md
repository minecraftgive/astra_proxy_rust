# 模块边界与依赖方向

Astra 将纯数据模型、平台适配、通信协议、核心运行时、本地管理守护进程与终端界面分离，工作区由 **11 个 crate** 组成。Linux、macOS 与 Windows 共用同一份协议、路由与业务代码，平台差异全部收口到适配层。

## 运行进程与通信拓扑

```text
astra-tui / astra-server-tui（前端界面）
        ├── 本地管理 IPC（UDS / Windows 命名管道，v2::VERSION = 6 + build_id 校验）
        │     └──▶ astra-tui --manager / astra-server-tui --manager（内置守护模式 + Windows astra-service）
        │                ├── 控制 IPC（API_VERSION = 5） ──────────────► astra-core（单进程客户端核心）
        │                ├── 服务端控制 IPC（server::VERSION = 2） ────► astra-server-core（独立认证服务端核心）
        │                └── --network-diagnostics-stream ────────────► 隔离网络诊断子进程（astra-nettool）
        ├── 直连控制 IPC（astra-ipc::control，API_VERSION = 5） ──────► astra-core（运行时快照、开关、代理组、路由解释与 Fake-IP）
        └── 直接跟踪本地会话日志文件（<state_dir>/logs/<instance>/）
```

- 客户端采用单进程 **`astra-core`**，原分离的规则进程与代理进程已合并，无跨进程路由 IPC，且已移除 `standalone` 模式；节点、代理组、订阅、DNS 与监听配置保存在 `core.toml`（禁止内嵌 `[routing]`），规则表、规则集与 GeoIP/GeoSite 配置保存在伴随的 `<stem>.routing.toml`。
- **`astra-manager`** 已作为库内置于 `astra-tui` / `astra-server-tui`（通过 `--manager` 运行本地 Agent 管理服务，不再发行独立 `astra-manager` 可执行文件；Windows 保留 `astra-service.exe`），负责原子实例注册（`<state_dir>/instances.toml`，无 SQLite / `rusqlite`）、有界内存任务/事件/诊断队列、合并 `StartOutcome`（`PrepareConfig` + `Start` + `StaleSession`）、单 RPC `SaveConfig` / `SaveRouting` 保存、订阅/日志级别持久化与隔离诊断调度（通过 `<current_exe> --network-diagnostics-stream` 运行 `astra-nettool`）；已移除 `astra-update`、内置安装器与多阶段维护重启协调器。
- **`astra-tui`** 与独立入口 **`astra-server-tui`** 均由 `astra-tui` crate 提供，内部整合客户端状态机、TOML 文档/Schema/草稿编辑逻辑与 `--manager` 守护模式：实例生命周期、配置保存与后台诊断经 `v2::VERSION = 6` 管理 IPC 处理；运行时快照与控制操作直连 `astra-core` 控制 IPC（`astra-ipc::control`），日志页直接跟踪 `<state_dir>/logs/<instance>/` 会话文件；关闭界面不停止运行中的核心。

## 11 个 Crate 职责与依赖

| 分层 | crate | 依赖（内部） | 所有权与边界限制 |
|---|---|---|---|
| **纯模型** | `astra-model` | — | `CoreKind`、路由/运行/管理/诊断 DTO、配置与纯校验、文档 Schema、`observe` 进程内原子指标；无 Tokio、文件或网络 I/O |
| **基础库** | `astra-platform` | `model` | 私有 IPC 端点与权限、原子存储、进程生命周期、`program_info`、提权、Unix handoff、`diagnostic_path`、`network_snapshot`、`client_os`、`egress_os` 与 `process_routing`（含 `native/` 原生驱动/扩展） |
| | `astra-ipc` | `model`, `platform` | 定长 bincode 帧、核心控制 IPC（`API_VERSION = 5`）、本地管理协议（`management::v2::VERSION = 6`）、会话池与进度时间戳 |
| | `astra-protocols` | `model` | SOCKS5/HTTP/Trojan/VLESS/VMess/SS/TUIC/Hysteria2/XHTTP 协议编解码与传输，按 `client` / `server` feature 拆分；不依赖核心、manager 或 OS crate |
| | `astra-dns` | `model` | DNS 报文编解码、DoH/DoT/UDP/TCP 上游、TTL 缓存、Magic DNS 与 Fake-IP 映射 |
| | `astra-nettool` | `model`, `platform`, `dns`, `protocols`（`client`） | 精简网络诊断引擎（Ping/TCP/DNS/HTTP(S)/Trace），由 `astra-tui --network-diagnostics-stream`（或 `astra-server-tui`）在隔离环境中执行；已移除 STUN/NAT、X.509 证书取证与旧 `--nettool` 入口 |
| | `astra-convert` | `model` | 离线 Mihomo YAML / 订阅 / 分享链接转换（含可选 `download` feature，基于 `serde_yaml`，已移除 `yaml-rust2`）与 `merge-legacy` 旧配置迁移命令 |
| **应用核心** | `astra-core` | `model`, `platform`, `dns`, `protocols`（`client`）, `ipc`, `convert` | 单进程客户端核心：入站、代理组、伴随 `.routing.toml` 规则与资源监测、DNS 监听/接管、订阅定时更新与节点连通性探测（无 `standalone` 模式） |
| | `astra-server-core` | `model`, `platform`, `protocols`（`server`）, `ipc` | 独立多用户认证服务端核心（入站协议、REALITY、Vision、VLESS 解密、Mux/XUDP、Salamander）；不依赖客户端路由或 DNS |
| **管理服务库** | `astra-manager` | `model`, `platform`, `ipc`, `nettool` | 本地守护服务库（`<state_dir>/instances.toml` 原子存储、有界内存队列、`SaveConfig`、`StartOutcome`、`--network-diagnostics-stream`）与 Windows 权限服务 `astra-service`；不依赖终端渲染或核心实现 |
| **前端** | `astra-tui` | `model`, `platform`, `ipc`, `convert`, `manager` | 统一终端前端（内部整合 `client` 状态机/命令/诊断客户端、`app` TOML 文档/Schema/i18n/草稿编辑、`kit` 组件与内置 `--manager` 守护模式），提供 `astra-tui` 与独立 `astra-server-tui`；不依赖 `astra-core`、`astra-server-core` 或 OS crate |

依赖方向严格单向：基础库不依赖应用核心、管理库与前端；`astra-tui` 允许依赖 `astra-manager` 库以提供 `--manager` 守护模式，但严禁依赖 `astra-core` 或 `astra-server-core`；`astra-manager` 及所有非前端 crate 严禁依赖 `astra-tui`、`ratatui` 或 `crossterm`；`astra-model` 不依赖 `tokio`；`astra-protocols`/`astra-core`/`astra-server-core`/`astra-nettool` 的平台差异仅允许写在 `platform/` 模块中。

## 客户端流量路径

| 职责 | 所有者 |
|---|---|
| 应用接入 | `astra-core::inbound` 接收 SOCKS5、HTTP、Mixed、TUN、TPROXY/REDIRECT 及 Windows netfilter2 分应用流量，保留原始目标、来源和可用的进程身份。 |
| DNS 与 Fake-IP | `astra-dns` 负责解析、上游策略与映射；`astra-core::dns` 接管监听与出站查询；TUN 启动时按需挂载 Fake-IP 路由与系统 DNS 接管。 |
| 规则决策 | `astra-core::routing` 在同进程内根据运行模式（Rule / Global / Direct）、`self_routed_inbounds()`、版本隔离决策缓存与伴随 `<stem>.routing.toml` 规则表输出路由动作。 |
| 代理出站 | `astra-core::proxy` 管理代理组（`select`/`auto` 等）、链式前置（`dialer_proxy`）与会话配额，并通过 `astra-protocols`（`client`）建立 TCP/UDP 出站。 |

TUN 处理真实目标 IP 时可通过 `tun.sniff` 嗅探 HTTP Host / TLS SNI 补充域名匹配规则，实际拨号仍保留原目标 IP；Fake-IP 流量先还原域名再匹配规则并远端解析。

## 配置处理的三个阶段

1. **解析**：带 480 KiB 上限的 TOML 文档解析；编辑器草稿保留注释、格式与未知字段。
2. **纯校验**：`astra-model` 的 `validate_structure` / 规则配置校验检查字段类型、凭据约束、监听/TUN 形状、路由动作与匹配器、代理组引用与无环约束（并拒绝 `core.toml` 中出现 `[routing]`），不访问磁盘或网络。
3. **资源准备与切换**：`astra-core` / `astra-server-core` 加载证书、伴随 `.routing.toml`、GeoIP/GeoSite/规则集、订阅缓存并检查平台接管能力；候选配置校验与资源准备全部成功后才原子切换，失败保留原运行配置。`--check-stdin PATH` 与 `--check-routing-stdin PATH` 分别从标准输入校验主配置与伴随规则配置并保持原配置目录作为相对资源基准。

## 架构检查与验证

运行 `python3 scripts/check_architecture.py` 验证以下不变量：
- Crate 依赖方向与无环约束（允许 `astra-tui` 依赖 `astra-manager` 库但不允许依赖 `astra-core`/`astra-server-core`；基础库不依赖 `astra-core`/`astra-server-core`/`astra-manager`/TUI；`astra-manager` 及非 UI crate 不依赖 `astra-tui`/`ratatui`/`crossterm`；核心包消费 `astra-protocols`；`astra-model` 保持同步无 Tokio）。
- 前端与纯模型/协议/转换/DNS 库不直接依赖 `windows` / `windows-sys` / `libc`。
- `astra-core` 与 `astra-server-core` 的 `main.rs` 保持薄入口，OS 适配隔离在 `platform/` 目录。

历史上分立的架构审查、双核心重构与优化记录归档于 [history/README.md](history/README.md)。
