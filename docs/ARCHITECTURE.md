# 模块边界与依赖方向

> [!NOTE]
> 本分支（`refactor/slim-tui-gui`）聚焦于原生 **`astra-tui` + `astra-gui`** 与本地管理服务。`astra-web` / `apps/web` / `prototype/gui`、远程多主机 `Controller/WSS` 及实验性 `hosted.rs` 多代 Worker 热切换已标记为 **Abandoned** 并从默认路径移除。

Astra 将纯数据模型、平台操作、通信、文档算法、管理服务和界面分开。Linux、macOS、Windows 使用同一份协议与业务代码；平台差异由适配层处理。

## 运行进程

```text
astra-tui / astra-gui ---> Agent 私有 IPC (astra-manager)
                                 |
                         本地生命周期服务
                          /      |       \
                astra-proxy  astra-rule  astra-server-core
```

`astra-manager` 的配置选择 Controller 或 Agent。Controller 只做节点认证、连接、请求路由、任务及快照索引，不运行 Core。Agent 拥有源配置、草稿、资源、进程与更新操作；关闭 upstream 时保留完整本地模式。远程连接中断不自动结束运行中的 Core，也不会重放未确定结果的修改。

`astra-web` 是独立二进制，静态 React 前端、管理员认证和固定管理 IPC 网关均在该进程。Manager 可监督这个子进程，但 Web 不嵌入 manager/core。`astra-host` 是 manager crate 的兼容入口；`astra-server-tui` 是 tui crate 默认选择 Server 的薄入口，两者都没有复制模块树。

## 库职责

| crate | 所有权与限制 |
|---|---|
| `astra-model` | CoreKind、路由/运行状态/管理业务 DTO、各类配置与默认值、纯字段/引用校验、文档 schema/编辑命令、`observe` 进程内原子指标；可选 TS 绑定；无文件、进程或网络访问 |
| `astra-platform` | 私有 IPC 端点、权限、原子文件写入、运行目录、日志、进程标志、提权、Unix handoff 与前端 `client_os` 适配；不依赖 IPC/manager/UI |
| `astra-ipc` | bincode/控制帧、会话、Core 控制服务器、宿主/worker 数据通道及任务进度传输；不再作为平台/业务类型的转发集合 |
| `astra-protocols` | SOCKS/HTTP/Trojan/VLESS/VMess/SS/TUIC/Hysteria2 协议适配、wire/datagram；不依赖 proxy/server/manager |
| `astra-dns` | DNS 编解码、Fake IP 映射等 DNS 能力；配置类型归 model |
| `astra-nettool` | 网络诊断探针、路径追踪、HTTP/TLS/STUN/NAT 探测引擎与 CLI 运行器，通过 `OutboundConnector` trait 解耦出站连接（由 `astra-proxy::nettool_bridge` 实现）；不依赖 proxy/server/rule/manager/UI |
| `astra-rule` | 规则引擎、`data`（规则集/GeoIP/GeoSite DAT 解码）与 `resource`（受限缓存/下载）；既可独立运行 Rule Core IPC 服务，也可通过 `rule_file` 嵌入 `astra-proxy` |
| `astra-convert` | 离线 YAML/分享链接转换；下载由可选 download feature 提供；不依赖 IPC/DNS运行时 |
| `astra-app` | TOML 文档、schema、引用更新、模板、导入、撤销/重做；以禁用下载的 converter 为依赖，无终端或 HTTP 客户端 |
| `astra-management` | 管理 v2 DTO 与 `updates` 协议、客户端与部署配置，组合 `model` 公共数据；含 server/host control 客户端，不依赖 Core 或 UI |
| `astra-manager` | 本地 Agent 生命周期（`InstanceSupervisor`）、统一 `management.sqlite`（Proxy/Rule/Server 实例、草稿/任务数据库）、更新与诊断服务；远程 Controller 已标记 Abandoned |
| `astra-update` | 版本清单、解包、校验、版本存储与事务支持；不承担界面或 Controller 路由 |
| `astra-i18n` | 全局语言状态与本地化翻译 (`tr!`)；不依赖 Core、UI 或 OS crate |
| `astra-editor` | 配置草稿、语法高亮、节点导入导出与终端文本编辑状态；不依赖 Core、UI 或 OS crate |
| `astra-tui-kit` | ratatui 终端会话、输入、列表、面板和布局工具；不依赖管理业务 |
| `astra-client` | TUI 与 GUI 共享的非渲染客户端状态（分组为 `runtime`、`updates`、`overlays`、`live_state`）、操作协调与诊断任务模型，并重导出 `astra-i18n` / `astra-editor`；不直接依赖 OS crate 或 Core |
| `astra-tui` | UI 状态、命令与终端渲染，调用 client/app/management/tui-kit；不包含管理 daemon 或 OS crate 依赖 |
| `astra-gui` | GPUI 原生桌面界面与窗口模型，共享 `astra-client` 服务；不依赖 Core |
| `astra-process-routing` | Windows/Linux/macOS 进程归属识别与分应用转发捕获；不依赖 Core/UI |
| `astra-web` / `apps/web` | **Abandoned**：原独立 HTTPS 网关与浏览器界面，已移出默认构建 |

依赖方向是从应用到能力库。model 不依赖 platform/ipc；platform 不依赖 ipc；management 不依赖 manager/core/tui；app 不依赖 management，避免文档 schema 与管理 DTO 互相引用。核心直接消费 model DTO 和 ipc framing，客户端 UI 不需要链接代理实现。

## 客户端流量路径

| 职责 | 所有者 |
|---|---|
| 应用接入 | `astra-proxy::inbound` 接收 SOCKS5、HTTP、TUN、透明代理和分应用流量，保留原始目标、来源和可用的进程身份。接管资源的准备、系统设置恢复及操作系统调用分别由接入层和平台适配层承担。 |
| DNS 与 Fake IP | `astra-dns` 负责解析、上游策略及映射。代理核心的 DNS 适配层将查询交给所选出站。接入层从解析器获取 Fake IP 网段并设置 TUN 路由。 |
| 规则 | `astra-proxy::rules` 根据模式、standalone 配置、缓存、内嵌 `rule_file`（单进程）或 Rule Core IPC（双进程）产出路由动作；规则匹配统一在 `astra-rule` 内完成。 |
| 代理出站 | `astra-proxy::proxy` 选择代理组成员、持有会话租约并建立 TCP 或 UDP 出站。显式应用绑定直接交给出站层，可指定直连、拒绝、网卡或代理组。 |

TUN 处理真实目标 IP 时可以用嗅探到的域名匹配规则，拨号仍使用原始 IP。Fake IP 流量则先恢复域名，再匹配规则和建立出站。每个 TCP 连接或 UDP 目的流持有选定的出口。运行时统一协调监听器、系统接管、DNS 和配置代之间的热切换与回滚。

## 配置处理的三个阶段

1. 解析：带大小限制的 TOML 文档或类型反序列化。编辑草稿保留注释、格式和未知字段；不完整草稿也可保存为草稿。
2. 纯校验：model 的 `validate_structure` 检查字段、凭据约束、监听/TUN 形状、规则动作/匹配器、引用和跨字段组合，不访问磁盘或系统资源。app 提供统一文档入口。
3. 资源准备：Core 加载证书、规则数据、协议加密参数，检查目标平台能力并准备候选。候选准备失败保留当前运行配置。真正监听与权限变更只在启动/应用阶段执行。

Server 的 `--check-stdin PATH` 保留原配置路径作为相对资源基目录，不创建临时源文件。Agent 的 runtime_dir 被显式传给本地生命周期服务、诊断/校验子进程与更新代；manager 通过带 root 参数的存储 API 读取相同状态，不修改多线程进程的全局环境。

## 协议与平台适配

`astra-protocols::accept` 接收流与凭据，返回请求信息；路由、配额、超时、重载与统计由 Core 负责。客户端本地入口与服务器强制认证是不同策略，共用格式解析不改变认证要求。密码学继续使用已有 meow-proxy/shadowsocks/TLS 库。

`astra-proxy/src/platform/` 保留与代理网络资源紧密相关的 TUN、系统代理、透明代理及进程/接口路由适配。通用权限、本地流、日志、提权、存储及底层接口绑定归 `astra-platform`，ICMP 与网络诊断探针归 `astra-nettool`（由 `astra-proxy::nettool_bridge` 桥接出站）。服务器 protocols/transports 模块是服务端会话协调，不复制到客户端。协议库不得引入 Windows API、std::os 或操作系统条件分支。

## 修改与验证

`python scripts/check_architecture.py` 检查 crate 依赖、薄入口、模块与平台边界。构建工具公共代码集中于 scripts/astra_tools，角色包清单和产物索引统一，脚本按 Cargo package/产物定位而非旧源码路径。

修改纯文档或模型后运行对应库测试；改协议或运行时后增加核心互通/生命周期回归。Windows 使用 scripts/build.py 的构建环境找到 NASM/libclang。Linux/macOS 的系统代理、TUN、权限与服务安装仍需要对应平台验收，Windows 的编译/单元测试不能替代它们。

本次是允许不兼容的管理与库边界重构。原生 Core 配置语义尽量保持，新的部署配置和 v2 管理契约以当前文档为准；旧状态迁移、备份与回退步骤见 MANAGEMENT.md。历史验收报告的日期和二进制哈希保持原值。
