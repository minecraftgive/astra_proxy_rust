# Astra

原生 Rust 单核心网络代理、规则分流与终端管理套件，当前版本 `0.1.0`。协议编解码直接在核心进程内完成（基于 `meow-proxy`、`meow-transport`、`shadowsocks`、`quinn` 与 `tokio-rustls` / AWS-LC / BoringSSL），不依赖 Xray 或 sing-box 等外部协议核心。

## 核心架构与程序

客户端采用单进程 **`astra-core`**，将入站接入、出站协议栈、同进程规则引擎（独立伴随规则文件 `<配置名>.routing.toml`，`core.toml` 不允许内嵌 `[routing]`）、代理组、订阅管理、内置 DNS/Fake-IP 与网络诊断整合在同一进程内；`standalone = true` 或仅使用自路由入站时可省略 `.routing.toml`。旧版双核心配置可通过 `astra-convert merge-legacy <legacy-proxy.toml> <legacy-rule.toml> -o <core.toml>` 迁移为 `<core.toml>` 与伴随 `<core.routing.toml>`。

| 角色 / 包 | 可执行文件 | 说明 |
|---|---|---|
| `client` | `astra-core`、`astra-tui`、`astra-manager`、`astra-convert` | 客户端核心、终端界面、本地管理守护进程与配置转换器（Windows 另含 `astra-service.exe` 与可选 `wintun.dll`） |
| `server` | `astra-server-core`、`astra-server-tui`、`astra-manager` | 独立认证服务端核心（不依赖客户端路由）、服务端 TUI 入口与本地管理进程 |

```text
astra-tui / astra-server-tui
        │  本地私有 IPC (UDS / Windows 命名管道, v2::VERSION = 4)
        ▼
  astra-manager
        ├── 控制 IPC (API_VERSION = 5) ──────────────► astra-core
        └── 服务端控制 IPC (server::VERSION = 2) ──► astra-server-core
```

## 快速开始

需要 Rust 1.91+、CMake、Clang/C++、libclang 与 Python 3.11+（Windows x64 另需 MSVC 构建工具与 NASM）。

```sh
# 1. 构建客户端（默认 debug，仅编译不测试不打包）
./scripts/build.sh --non-interactive       # Windows: ./scripts/build.ps1 --non-interactive
# 构建 release 并生成两个角色分发包（dist/<时间戳>/release/*.tar.gz）
./scripts/build.sh --profile release --role all --package --non-interactive

# 2. 启动原生终端界面（自动拉起后台 astra-manager）
./target/<本机 Rust target>/debug/astra-tui

# 3. 或直接校验并运行单核心配置（完整示例见根目录 example_core.toml）
./target/<本机 Rust target>/debug/astra-core --check example_core.toml
./target/<本机 Rust target>/debug/astra-core example_core.toml
```

服务端构建与校验：`./scripts/build.sh --role server`、`astra-server-core --config configs/server.example.toml --check`。使用 `astra-convert` 导入 Mihomo YAML、订阅链接或分享链接默认生成 `core.toml`（加 `--include-config` 另写伴随 `core.routing.toml`，并在 `core.toml` 写入代理组与 DNS）。

## 协议、模式与测试

- **入站与出站**：SOCKS5（CONNECT / UDP ASSOCIATE）、HTTP CONNECT、Mixed、原生 TUN（Windows Wintun / macOS utun / Linux tun）、Linux TPROXY/REDIRECT、Windows WFP 分应用绑定；出站支持 Direct、SOCKS5、HTTP CONNECT、Shadowsocks/SS2022、VMess、Trojan、VLESS（TLS / REALITY / Vision / Encryption / Mux / WS / gRPC / HTTPUpgrade / XHTTP）、Hysteria2（Salamander）与 TUIC v5。
- **测试套件**：构建与测试分离，使用 `python3 scripts/test.py --debug` 运行（可选套件：`tools`、`architecture`、`check`、`unit`、`live`、`client`、`server`、`management`、`package`、`release`）。架构依赖检查：`python3 scripts/check_architecture.py`。

## 工作区 14 个 Crate

| 分层 | Crate | 职责 |
|---|---|---|
| **前端** | `astra-tui` | 8 页终端界面与键盘/鼠标交互（内含 `kit` 组件模块），提供 `astra-tui` 与 `astra-server-tui` 入口 |
| **应用核心** | `astra-core` | 单进程客户端核心：入站、出站、同进程 `.routing.toml` 规则与资源热重载、DNS、订阅与诊断桥接 |
| | `astra-server-core` | 独立多用户认证入站服务端核心，支持 REALITY、Vision、VLESS 解密、Mux/XUDP 与 Salamander |
| | `astra-manager` | 本地管理守护进程、SQLite 状态库（`user_version = 4`）、30s 维护重启协调与 Windows `astra-service` |
| **共享库** | `astra-model` | 纯数据模型、配置结构、`observe` 指标、控制/运行时/文档 DTO（无 Tokio/OS 依赖） |
| | `astra-platform` | 跨平台系统适配、私有 IPC 传输、权限/提权、出口/路径探测及 `process_routing`（含 `native/`） |
| | `astra-ipc` | 定长 bincode 帧、核心控制 IPC（`API_VERSION = 5`）与本地管理协议（`v2::VERSION = 4`） |
| | `astra-protocols` | SOCKS5/HTTP/Trojan/VLESS/VMess/SS/TUIC/Hysteria2 协议编解码与出站传输 |
| | `astra-dns` | DoH/DoT/UDP/TCP DNS 解析、TTL 缓存、Magic DNS 与 Fake-IP 地址映射 |
| | `astra-nettool` | 库模式网络诊断引擎（Ping/TCP/DNS/TLS/HTTP/STUN/NAT/Trace）与 `--nettool` 执行器 |
| | `astra-convert` | 离线 Mihomo YAML / 订阅 / 分享链接转换与 `merge-legacy` 迁移命令行 |
| | `astra-app` | TOML 文档、Schema、引用校验、模板、`i18n` 多语言与 `editor` 草稿编辑状态 |
| | `astra-update` | 版本清单验证、SHA-256 校验、解包暂存与本地安装管理 |
| | `astra-client` | 无渲染客户端状态机、命令注册表、任务进度、诊断客户端与维护引导 |

## 文档索引

- 架构与管理：[架构边界](docs/ARCHITECTURE.md) · [本地管理服务](docs/MANAGEMENT.md) · [更新与维护重启](docs/SEAMLESS_UPDATES.md) · [异常退出与恢复](docs/ERROR_RECOVERY.md)
- 安装与交互：[安装与打包](docs/INSTALL.md) · [TUI 使用指南](docs/TUI.md) · [TUI 交互语义](docs/TUI_INTERACTION.md) · [监视器](docs/MONITORING.md)
- 协议与功能：[原生协议配置](docs/NATIVE_PROTOCOLS.md) · [兼容性与边界](docs/COMPATIBILITY.md) · [系统接管与热重载](docs/PROXY_MODES.md) · [DNS 与 Fake-IP](docs/DNS.md) · [TUN 域名与路由](docs/TUN_ROUTING.md) · [出口网卡切换](docs/EGRESS_SWITCHING.md) · [Mihomo 转换](docs/MIHOMO_CONVERTER.md) · [功能对照](docs/MIHOMO_FEATURES.md)
- 诊断、进程与服务端：[网络诊断](docs/network-diagnostics.md) · [NAT 测试](docs/network-nat-testing.md) · [物理路径诊断](docs/network-path-testing.md) · [分应用进程路由](docs/PROCESS_ROUTING.md) · [服务端说明](docs/SERVER.md) · [服务端扩展](docs/SERVER_EXTENSIONS.md)
- 性能与历史记录：[性能基线](docs/PERFORMANCE.md) · [历史验收与优化归档](docs/history/)
