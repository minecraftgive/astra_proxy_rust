# 模块边界与依赖方向

Astra 将纯数据模型、平台适配、通信协议、文档编辑算法、本地管理守护进程与终端界面分离，工作区由 **14 个 crate** 组成。Linux、macOS 与 Windows 共用同一份协议、路由与业务代码，平台差异全部收口到适配层。

## 运行进程与通信拓扑

```text
astra-tui / astra-server-tui
        │  本地私有 IPC（UDS / Windows 命名管道，v2::VERSION = 4 + build_id 校验）
        ▼
  astra-manager (Agent)
        │  核心控制 IPC（API_VERSION = 5） / 服务端控制 IPC
        ├──► astra-core         （单进程客户端核心：入站 + 同进程规则引擎 + DNS + 出站）
        └──► astra-server-core  （独立多用户认证服务端核心）
```

- 客户端采用单进程 **`astra-core`**，原分离的规则进程与代理进程已合并，无跨进程路由 IPC；节点、代理组、订阅、DNS 与监听配置保存在 `core.toml`（禁止内嵌 `[routing]`），规则表、规则集与 GeoIP/GeoSite 配置保存在伴随的 `<stem>.routing.toml`。
- **`astra-manager`** 只运行本地 Agent 管理服务，负责实例注册（SQLite `user_version = 4`）、草稿编辑、订阅/诊断调度、阶段任务、日志流与本地版本包维护重启。
- **`astra-tui`** 与 **`astra-server-tui`** 均为 `astra-tui` crate 提供的终端入口，通过 `astra-client` 与本地 `astra-manager` 通信；关闭界面不停止运行中的核心。

## 14 个 Crate 职责与依赖

| 分层 | crate | 依赖（内部） | 所有权与边界限制 |
|---|---|---|---|
| **纯模型** | `astra-model` | — | `CoreKind`、路由/运行/管理/诊断 DTO、配置与纯校验、文档 Schema、`observe` 进程内原子指标；无 Tokio、文件或网络 I/O |
| **基础库** | `astra-platform` | `model` | 私有 IPC 端点与权限、原子存储、进程生命周期、`program_info`、提权、Unix handoff、`diagnostic_path`、`network_snapshot`、`client_os`、`egress_os` 与 `process_routing`（含 `native/` 原生驱动/扩展） |
| | `astra-ipc` | `model`, `platform` | 定长 bincode 帧、核心控制 IPC（`API_VERSION = 5`）、本地管理协议（`management::v2::VERSION = 4`）、会话池与进度时间戳 |
| | `astra-protocols` | `model` | SOCKS5/HTTP/Trojan/VLESS/VMess/SS/TUIC/Hysteria2/XHTTP 协议编解码与出站；不依赖核心、manager 或 OS crate |
| | `astra-dns` | `model` | DNS 报文编解码、DoH/DoT/UDP/TCP 上游、TTL 缓存、Magic DNS 与 Fake-IP 映射 |
| | `astra-nettool` | `model`, `platform`, `dns`, `protocols` | 库模式诊断探针（Ping/TCP/DNS/TLS/HTTP/STUN/NAT/Trace）与 `--nettool` 执行器，通过 `OutboundConnector` trait 由 `astra-core::nettool_bridge` 实现出站 |
| | `astra-convert` | `model` | 离线 Mihomo YAML / 订阅 / 分享链接转换（含可选 `download` feature）与 `merge-legacy` 旧配置迁移命令 |
| | `astra-app` | `model`, `platform`, `convert` | TOML 文档读写、Schema、引用更新、模板、导入、`i18n` 多语言翻译与 `editor` 草稿编辑状态（禁用 converter 下载，无终端/HTTP 客户端） |
| | `astra-update` | `model`, `platform` | 版本清单校验、SHA-256 核对、解包暂存、版本存储与本地安装引擎 |
| | `astra-client` | `model`, `platform`, `ipc`, `app`, `update`, `convert` | 无渲染客户端状态机、命令注册表、任务进度、诊断客户端、维护引导与版本握手校验；不直接依赖 OS crate 或应用核心 |
| **应用核心** | `astra-core` | `model`, `platform`, `dns`, `nettool`, `protocols`, `ipc`, `convert` | 单进程客户端核心：入站、代理组、伴随 `.routing.toml` 规则与资源监测、DNS 监听/接管、订阅定时更新与诊断执行 |
| | `astra-server-core` | `model`, `platform`, `protocols`, `ipc` | 独立多用户认证服务端核心（入站协议、REALITY、Vision、VLESS 解密、Mux/XUDP、Salamander）；不依赖客户端路由或 DNS |
| | `astra-manager` | `model`, `platform`, `ipc`, `app`, `update` | 本地守护进程、`management.sqlite`（`user_version = 4`）、维护协调器与 Windows 权限服务 `astra-service` |
| **前端** | `astra-tui` | `model`, `platform`, `ipc`, `app`, `client` | ratatui 渲染（含内置 `kit` 组件模块）与键盘/鼠标事件处理，提供 `astra-tui` 与 `astra-server-tui`；不包含守护进程逻辑或 OS crate 直接依赖 |

依赖方向严格单向：基础库不依赖应用核心与前端，前端不依赖 `astra-manager` 或核心实现，`astra-model` 不依赖 `tokio`，`astra-protocols`/`astra-core`/`astra-server-core`/`astra-nettool` 的平台差异仅允许写在 `platform/` 模块中。

## 客户端流量路径

| 职责 | 所有者 |
|---|---|
| 应用接入 | `astra-core::inbound` 接收 SOCKS5、HTTP、Mixed、TUN、TPROXY/REDIRECT 及 Windows WFP 分应用流量，保留原始目标、来源和可用的进程身份。 |
| DNS 与 Fake-IP | `astra-dns` 负责解析、上游策略与映射；`astra-core::dns` 接管监听与出站查询；TUN 启动时按需挂载 Fake-IP 路由与系统 DNS 接管。 |
| 规则决策 | `astra-core::routing` 在同进程内根据运行模式（Rule / Global / Direct）、`standalone`、`self_routed_inbounds()`、版本隔离决策缓存与伴随 `<stem>.routing.toml` 规则表输出路由动作。 |
| 代理出站 | `astra-core::proxy` 管理代理组（`select`/`auto`/`fallback`/`load_balance`/`relay`）、链式前置（`dialer_proxy`）与会话配额，并通过 `astra-protocols` 建立 TCP/UDP 出站。 |

TUN 处理真实目标 IP 时可通过 `tun.sniff` 嗅探 HTTP Host / TLS SNI 补充域名匹配规则，实际拨号仍保留原目标 IP；Fake-IP 流量先还原域名再匹配规则并远端解析。

## 配置处理的三个阶段

1. **解析**：带 480 KiB 上限的 TOML 文档解析；编辑器草稿保留注释、格式与未知字段。
2. **纯校验**：`astra-model` 的 `validate_structure` / 规则配置校验检查字段类型、凭据约束、监听/TUN 形状、路由动作与匹配器、代理组引用与无环约束（并拒绝 `core.toml` 中出现 `[routing]`），不访问磁盘或网络。
3. **资源准备与切换**：`astra-core` / `astra-server-core` 加载证书、伴随 `.routing.toml`、GeoIP/GeoSite/规则集、订阅缓存并检查平台接管能力；候选配置校验与资源准备全部成功后才原子切换，失败保留原运行配置。`--check-stdin PATH` 与 `--check-routing-stdin PATH` 分别从标准输入校验主配置与伴随规则配置并保持原配置目录作为相对资源基准。

## 架构检查与验证

运行 `python3 scripts/check_architecture.py` 验证以下不变量：
- Crate 依赖方向与无环约束（前端不依赖 `astra-manager`、库不依赖核心/TUI、核心包消费 `astra-protocols`、`astra-model` 保持同步无 Tokio）。
- 前端与纯模型/协议/应用库不直接依赖 `windows` / `windows-sys` / `libc`。
- `astra-core` 与 `astra-server-core` 的 `main.rs` 保持薄入口，OS 适配隔离在 `platform/` 目录。
- `crates/astra-platform/build_metadata_inputs.rs` 与本地依赖列表一致（更新依赖后运行 `python3 scripts/build_metadata_inputs.py`）。

历史上分立的架构审查、双核心重构与优化记录归档于 [history/](history/)。
