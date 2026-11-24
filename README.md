# Astra Dual Core

原生 Rust 代理与规则核心项目，当前版本为 0.1.0。在本重构分支（`refactor/slim-tui-gui`）中，客户端与管理界面聚焦于原生 **`astra-tui`** 与 GPUI **`astra-gui`**；以下旧实验/外围组件已标记为 **Abandoned** 并从默认构建/运行路径解耦：

- **Web 前端与网关**（`astra-web`、`apps/web`、`prototype/gui`）
- **远程多主机 Controller/WSS 拓扑**（`astra-manager` `controller` 模式，需 `--features abandoned-controller`）
- **实验性多代 Worker 无缝热切**（`astra-proxy::hosted` 与多代在线升级事务，需 `--features abandoned-hosted`）

流量处理由 `astra-proxy` 与 `astra-rule` 承担；协议在代理进程内实现，不依赖 Xray/sing-box 等外部协议核心。Rust 协议库与 Quinn 直接链接；TLS 的 AWS-LC/BoringSSL 属于加密依赖，并非代理核心。

首版提供常见 TCP 代理、SOCKS5 UDP 入站及 SS/SS2022、VMess、Trojan、VLESS、Hysteria2、TUIC 原生出站。macOS arm64 release 的 24 组 TCP 矩阵、UDP、Vision、mux、认证失败与生命周期检查已通过，并提供可解压运行的安装包和本地性能基线。实际支持范围及已确认的服务端限制见 [兼容性说明](docs/COMPATIBILITY.md)，验证证据见 [验收记录](docs/V1_ACCEPTANCE.md)，节点字段见 [原生协议配置](docs/NATIVE_PROTOCOLS.md)。

## 架构

配套服务端已单独提供 `astra-server-core` 和 `astra-server-tui`，覆盖客户端全部协议类型（SS/SS2022、VMess、Trojan、VLESS、Hysteria2、TUIC，以及认证 SOCKS5/HTTP CONNECT）。服务端原生 Rust 实现，独立配置、管理接口和安装包，无需客户端规则核心；REALITY、Vision、VLESS 解密、Mux/XUDP 等入站扩展见 [服务器端扩展](docs/SERVER_EXTENSIONS.md)，启动与独立打包方法见 [服务端说明](docs/SERVER.md)。客户端使用出站配置，服务器端使用独立的入站配置，两端程序与安装包分开。

- `astra-proxy` / `astra-rule` / `astra-server-core`：流量、规则和认证服务端 Core。
- `astra-manager`：配置选择 Controller 或 Agent；Agent 主动连接 Controller，同时保留私有本地管理。Controller 只路由管理请求，不运行 Core。
- `astra-tui` / `astra-server-tui`：同一终端库的两个薄入口；`astra-host` 是独立管理程序的本地兼容入口。
- `astra-web`：独立 HTTPS 网关与 React 界面，浏览器同页选择 Agent，无需每台 Agent 暴露公网管理端口。
- `astra-model`、`astra-platform`、`astra-resource`、`astra-app`、`astra-management`、`astra-tui-kit`：分别承担公共数据、系统操作、资源缓存、文档算法、管理契约和终端组件，详见 [架构边界](docs/ARCHITECTURE.md)。

多主机部署、Agent 注册/轮换/撤销、Web 单管理员初始化与纯本地模式见 [管理服务说明](docs/MANAGEMENT.md)。远程连接默认关闭；新拓扑的跨平台部署与系统接管须在目标机器验收。

```text
客户端 -> SOCKS5 / HTTP CONNECT -> 决策缓存
                                     | 未命中
                                     v
                              UDS 连接池 -> Rule Core
                                     | 路由结果
                                     v
                           Direct / 原生协议出站 -> 目标
```

网络载荷始终留在 Proxy Core。TCP 连接建立时决定路由；UDP 按关联内的目标创建流并决定路由。既有流不会逐包查询规则，也不会因为 Rule Core 重启而重新选择出口。配置可通过 TUI、SIGHUP、管理 IPC 或文件监测热重载；规则版本通知使旧决策缓存失效。

客户端本地二进制更新处于实验阶段：默认校验并暂存版本包，可选常驻管理器、每实例网络宿主与多代 worker 的在线切换。Windows 本机 TCP 更新/回滚事务和有限 SOCKS5 UDP、Fake-IP 场景已通过回归，三平台全部接管模式尚未完成更新验收；适用范围、首次迁移和宿主延后更新的边界见 [无缝更新说明](docs/SEAMLESS_UPDATES.md)。

## 日常代理与运行时面板

内置性能、内存、网络和程序内部统计监视器：Web 打开「监视器」，TUI 按 `F9`。支持 CPU/RSS 与流量趋势、路由和 DNS 缓存、规则 IPC 耗时/错误、连接配额、宿主/worker 状态，以及 Web JSON 调试导出。统计范围和操作说明见 [调试监视器](docs/MONITORING.md)。

支持混合 SOCKS5/HTTP 入站、用户名/密码认证和来源网段控制；TUI 提供规则/全局/直连切换、实时选点和后台测速、fallback 与轮询负载均衡、实际上传/下载趋势及 TCP/UDP 连接关闭。模式、选择与开关独立持久化，不写回原配置。范围、快捷键、JSON 控制命令和未实现项见 [功能对照](docs/MIHOMO_FEATURES.md)。这不是 Mihomo 外部 API 的完整兼容实现。

## 系统接管与热重载

提供 macOS/Linux 原生 TUN、Windows Wintun、Linux TPROXY TCP/UDP 和 REDIRECT TCP，以及 macOS/GNOME 系统 SOCKS 代理和 Windows 当前用户 HTTP/HTTPS 系统代理。Windows 系统代理和 Wintun 已通过本机有限范围集成验证，见 [验证记录](docs/WINDOWS_MODES_VERIFICATION.md)。系统代理/TUN/LAN 启停只保存在独立运行状态，默认关闭，使用 TUI S/T/A 切换；配置仅保留监听、节点、规则和固定网络参数，添加参数表不会隐式启用。TUI 保存/切换配置时可热应用，`R` 手动热重载，顶层 `watch_config = true` 开启文件监测。候选失败保留旧配置；节点切换默认保留既有连接，代理组可按手动、自动优选、故障、恢复和成员/模式变更分别配置是否断开旧连接，见 [代理组设置](docs/TUI.md#配置可选项与切换后的连接)。

精简配置见 [configs/modes.toml](configs/modes.toml)，平台权限、TUN 防自环、透明代理路由、设置恢复及实测边界见 [模式与热重载说明](docs/PROXY_MODES.md)。设备和防火墙权限相关路径尚需目标机器验收，不能仅凭配置校验视为已接管系统流量。

崩溃后的网络恢复助手、管理器重新接管、操作结果不确定和手动恢复入口见 [异常退出与恢复](docs/ERROR_RECOVERY.md)。关闭界面保留后台实例；核心故障后清理并报告，不自动重启。

## 独立代理模式

在代理配置顶层设置 `standalone = true`，所有 SOCKS5 / HTTP CONNECT 入站流量都使用固定出站，跳过规则查询与决策缓存，无需启动 Rule Core。只有一个出站时自动选用；多个出站时必须填写 `standalone_outbound = "节点标签"`。节点故障时请求失败，不回退直连。TCP、UDP 均遵循此选择，UDP 能力取决于所选协议。

将本地配置的 `standalone` 设置为 `true` 后，可直接启动（替换下列配置路径）：

```sh
./target/<本机 Rust target>/release/astra-proxy /path/to/proxy-standalone.toml
# 启动器也会根据 standalone 自动只启动 Proxy Core：
python3 scripts/astra.py --bin-dir target/<本机 Rust target>/release --proxy /path/to/proxy-standalone.toml
```

独立模式可省略 `rule_socket`；`ipc_connections`、`decision_timeout_ms` 和决策缓存设置在此模式不参与流量路由。默认 `standalone = false`，保留双核心行为。

## 已验证范围与限制

本地参考服务端为 Xray v26.3.27、sing-box v1.14.3，仅由测试脚本启动。

| 能力 | 当前范围 |
|---|---|
| 入站 | SOCKS5 CONNECT / UDP ASSOCIATE；HTTP CONNECT |
| 常见出站 | Direct；SOCKS5 TCP/UDP（可选用户名密码）；HTTP CONNECT（可选 Basic 认证） |
| 加密 TCP 出站 | Shadowsocks/SS2022、VMess、Trojan、VLESS、Hysteria2、TUIC v5 |
| VLESS 传输 | TCP/TLS、WebSocket、gRPC、HTTPUpgrade、XHTTP HTTP/2 三种模式 |
| REALITY / Vision | TCP 基础互通通过；Vision 内层 TLS 1.3 的 8 MiB 传输与双向 raw-switch 通过 |
| 加密 UDP 出站 | VMess、Trojan、SS/SS2022、Hysteria2、TUIC；VLESS 的 TLS/REALITY/WS/gRPC/HTTPUpgrade/XHTTP 路径通过基础互通 |
| UDP 未完项 | 部分协议的大包/空包边界；Hysteria2/sing-box 返回方向超过 4096 字节仍有截断 |
| XHTTP | stream-one、stream-up、packet-up；当前范围为 HTTP/2 |
| TCP 半关闭 | relay 使用 `copy_bidirectional`，但最终行为取决于协议和服务端；不能据此保证所有路径支持半关闭 |
| DNS / Fake IP | UDP/TCP、DoH/DoT、TTL 缓存、TUN DNS 接管、IPv4/IPv6 Fake IP 与域名还原；详见 [DNS](docs/DNS.md) |

XHTTP packet-up 关闭上传时不能发送独立的上传 EOF，当前实现确认已排队 POST 后结束整个隧道；需要上传结束后继续接收响应的应用不能依赖该模式。普通互通测试是在收到回显后才关闭上传；严格半关闭测试使用 `--trailer`，当前 VLESS/Xray 路径仍有失败。

`kind = "trojan_tls"` / `"vless_tls"` 是旧 TCP 配置，功能有限。新节点使用 `kind = "native"`，见 [配置说明](docs/NATIVE_PROTOCOLS.md)。入站可配置 SOCKS5/HTTP 用户认证与来源 CIDR 限制，默认只监听 loopback。

## 安装包

本机客户端/服务端完整包安装后，TUI / GUI 支持立即维护重启、默认 30 秒自动维护以及取消后手动执行。维护会中断连接，更新管理器与运行中的核心并精确恢复原运行清单；失败等待手动处理，不自动回退。三平台权限与验收边界见 [维护重启说明](docs/SEAMLESS_UPDATES.md#安装后的维护重启windows--macos--linux)。

分发包的解压和启动步骤见 [安装说明](docs/INSTALL.md)。按 `client`、`server`、`controller`、`web` 分别打包。客户端与服务端包包含各自 Core、终端入口及独立管理程序；Controller/Web 可单独部署，运行包内容见 [安装说明](docs/INSTALL.md)。客户端另包含离线转换工具及可选 Wintun 运行库。本机初始性能数据见 [性能基线](docs/PERFORMANCE.md)。

VLESS Encryption、Vision 与 XHTTP 的配置字段见 [原生协议说明](docs/NATIVE_PROTOCOLS.md)。私人节点配置及验证记录保存在 Git 忽略的 `Local/` 目录，不随项目发布。

## 完整配置示例

### 转换 Mihomo 配置

独立原生 Rust 工具 `astra-convert` 默认只提取 mihomo YAML 或订阅中的节点，输出 `proxy.toml`。需要完整代理和规则配置时显式添加 `--include-config`；不支持的配置项会跳过并输出提示，无需运行 mihomo 或 Python：

```sh
cargo build --release -p astra-convert
target/<本机 Rust target>/release/astra-convert your-mihomo.yaml --include-config -o converted
# 可选：--select '代理组=成员'、--check、--rule-socket /tmp/custom.sock
target/<本机 Rust target>/release/astra-rule --check converted/rule.toml
target/<本机 Rust target>/release/astra-proxy --check converted/proxy.toml
```

`--include-config` 保留 select、url-test、fallback 和轮询 load-balance 代理组，以及混合端口、入站认证和来源 CIDR 限制；未知规则会跳过。默认节点模式不导入来源的组、规则、DNS 或监听设置。详见 [转换范围和使用说明](docs/MIHOMO_CONVERTER.md)，本地示例见 [mihomo-example.yaml](configs/mihomo-example.yaml)。

### Astra 配置

项目根目录的 [example_proxy.toml](example_proxy.toml) 覆盖全部设置项、协议、传输与变体；[example_rule.toml](example_rule.toml) 覆盖全部规则类型和动作。两者配套使用，节点值均为占位数据，运行前替换。配置检查：

```sh
python3 scripts/astra.py --check --proxy example_proxy.toml --rules example_rule.toml
```

## 构建与启动

目标平台：Linux/macOS/Windows。Windows 本地 IPC 使用仅当前用户可访问的命名管道，支持双核心、独立代理及 TUI；已加入 Wintun 与当前用户系统 HTTP/HTTPS 代理实现，已通过系统 HTTP/HTTPS、恢复和 TUN 双栈专用地址转发检查，全局路由接管尚未验收。透明代理 TPROXY/REDIRECT 仍仅限 Linux。加密协议矩阵的既有验收环境为 macOS arm64，Windows 本地验证范围见 [安装说明](docs/INSTALL.md)。需要 Rust 工具链、CMake、Clang/C++ 与 libclang；Windows x64 另需 MSVC C++ 工具和 NASM。Python 3 用于构建、启动和测试脚本。

编译客户端原生程序（默认 `debug + client`，不测试、不打包）：

```sh
./scripts/build.sh
python3 scripts/test.py --debug    # 测试与构建分开运行
```

Rust 测试统一放在各 crate 的 `src/test/<testname>_test.rs`（包含 `vendor`）。单元测试通过 `#[cfg(test)]` 和 `#[path]` 保留原模块作用域；集成测试在 `Cargo.toml` 的 `[[test]]` 中声明路径，保留独立测试目标。

Windows PowerShell 使用 `./scripts/build.ps1`，参数与上面的脚本相同；两者都转调 `python scripts/build.py`。默认构建后运行 `./target/x86_64-pc-windows-msvc/debug/astra-tui.exe`。Windows TUI 默认状态目录为 `%LOCALAPPDATA%/.astra/tui`，支持 `--state-dir` 自定义路径。配置独立存放在 `%LOCALAPPDATA%/.astra/config`（`--config-dir`），订阅和远程规则缓存位于 `%LOCALAPPDATA%/.astra/runtime`（`ASTRA_RUNTIME_DIR`）。

终端运行时显示构建表单，输入字段编号选择 profile、架构、角色、打包和耗时报告，`B` 回车开始，`Q` 回车取消，不再倒计时自动构建。`--arch 64bits` 要求当前 Rust 本机目标为 64 位（x86_64/ARM64）；`--non-interactive` 跳过表单。

工作区只有两个 Cargo profile：`--profile debug` 对应 `dev`，以编译速度为唯一目标（不优化、无调试信息、256 个代码生成单元、增量编译，保留断言与溢出检查）；`--profile release` 对应 `release`，以运行性能为唯一目标（三级优化、完整 LTO、单个代码生成单元）。`--debug` 是 `--profile debug` 的别名；`--profile both` 依次构建两者。两者都保留 panic 展开，release 不启用本机专用 CPU 指令，产物可分发。直接 `cargo build` / `cargo build --release` 与脚本使用完全相同的配置。

加 `--package` 时安装包输出到 `dist/`，包含客户端程序与完整示例配置，并输出 SHA-256。支持 `--role client|server|controller|web|all`、`--label`、`--output-dir` 和 `--timings`；完整参数、输出路径及测量方法见 [构建与打包说明](docs/INSTALL.md)。

构建脚本复用管理器的一次链接结果，复制为兼容入口 `astra-host`，两者仍是独立普通文件。release 的 Linux/macOS 分发副本会剥离符号，并在独立的 `symbols/` 目录保存匹配的原始二进制与前后 SHA-256 映射；`target/` 原件不变。Windows MSVC 可执行文件保持原样，同名 PDB 仅在已有时另存，不据此承诺 Windows 体积下降。符号包用于排错，不能导入更新面板。

修改本地 Cargo 依赖后运行 `python3 scripts/build_metadata_inputs.py` 更新构建元数据监听表；`--check` 可校验表是否同步。Web 类型合同按需生成：`cargo run --locked -p astra-management --features bindings --bin export-contracts`，追加 `-- --check` 只校验；普通构建不启用类型生成依赖。

```sh
./scripts/build.sh --profile both --timings
./scripts/build.sh --profile release --package
python3 scripts/test.py --artifact-dir dist/<本次构建目录>
```

原生 Rust TUI（无需 Python）：

```sh
./target/<本机 Rust target>/debug/astra-tui
```

按 1–6 或点击页面栏切换概览、代理、连接、规则、日志和配置档，`:` / Ctrl-K 打开列出全部命令的命令面板，p 切换当前配置档，c 连接/断开，r 应用改动、R 完整重启，e 编辑配置；在配置档页按 n 添加实例，Tab 切换代理实例与路由引擎。q 退出界面后实例继续运行；Q 确认后停止全部实例。规则模式首次请添加并启动 Rule Core，再添加 Proxy Core；独立模式只需添加并启动 Proxy Core。详见 [TUI 管理说明](docs/TUI.md)。客户端打包脚本会包含 `client/astra-tui`；旧安装包需重新构建。

本地直连示例：

```sh
python3 scripts/astra.py --debug --check
python3 scripts/astra.py --debug
```

规则模式启动器先校验两个配置，再启动两个 Astra 可执行文件；任一进程退出时停止另一进程。收到停止信号后，先让代理停止接受连接并等待现有会话，再停止规则进程。启动器和测试脚本使用 debug 产物时添加 `--debug`；可传 `--artifact-dir dist/<本次构建目录>` 从索引读取程序目录。

连接自有节点时，先填写 `configs/native.toml` 或 `configs/tuic.toml` 的服务器、凭据与 TLS 配置，然后选择代理规则：

```sh
python3 scripts/astra.py --check --proxy configs/native.toml --rules configs/proxy-all-rule.toml
python3 scripts/astra.py --proxy configs/native.toml --rules configs/proxy-all-rule.toml
```

**原始 `configs/rule.toml` 默认直连；`configs/proxy-all-rule.toml` 才将流量交给 `edge`。** TLS CA 文件路径相对代理配置文件，默认验证证书和服务器名。

也可以分别启动：

```sh
target/<本机 Rust target>/release/astra-rule configs/rule.toml
target/<本机 Rust target>/release/astra-proxy configs/proxy.toml
```

若 UDS 路径已存在，程序拒绝覆盖。确认没有运行中的规则进程后再删除遗留 socket；正常 SIGINT/SIGTERM 会清理它。

## GPUI 桌面界面

新增 `astra-gui` 和 `astra-server-gui`，通过 `astra-client` 与 TUI 共享客户端模型，使用固定版本 `gpui-component 0.9.0`。桌面入口提供实时管理页、配置编辑、日志、诊断、任务和设置；安装、启动注册与更新使用共享客户端流程。功能和验收清单见 [GUI 实施说明](docs/GPUI_GUI_IMPLEMENTATION.md)，当前验证记录见 [实施进度](docs/GPUI_GUI_PROGRESS.md)。

先构建与 GUI 同目录的管理器及运行核心，再启动桌面入口：

```sh
python3 scripts/build.py --role client --profile debug --non-interactive
python3 scripts/build.py --role server --profile debug --non-interactive
cargo build --locked -p astra-gui --bins
cargo run --locked -p astra-gui --bin astra-gui
# 服务端入口默认打开配置档页：
cargo run --locked -p astra-gui --bin astra-server-gui
```

Linux 除上文的构建工具外，需要 `libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libvulkan-dev libx11-xcb-dev libxcb1-dev libfontconfig-dev libfreetype-dev`；GUI 同时启用 Wayland 与 X11。Windows 使用 MSVC 与 Windows SDK，两个入口均不创建控制台窗口。macOS 应用包声明最低版本为 12.0。

`python3 scripts/package_gui.py --profile debug --output-dir dist/gui` 将两种桌面入口分别与对应运行核心打包；macOS 产物包含带图标的 `.app`，Windows 可执行文件嵌入图标并带入构建目录中已有的可选 `wintun.dll`，Linux 包含 `.desktop` 文件和 PNG/SVG 图标。发布包使用 `release`，需先用同一 profile 构建两个角色及 GUI。CI 的桌面任务独立覆盖 Linux、Windows、macOS ARM64 和 x86_64，并在 Linux Xvfb 中验证窗口绘制、会话保存和 SIGTERM 正常退出。`astra-gui-update-<target>.tar.gz` 是供更新面板导入的客户端更新包；带 `.app` 的原生发布包用于解压启动，不直接作为更新包导入。

GUI 的 release 打包同样保留独立的 `astra-gui-<target>-symbols.tar.gz` 和 `astra-server-gui-<target>-symbols.tar.gz`；符号与原件不进入原生安装包或客户端更新包。当前 profile 不生成完整源码调试信息，保留未剥离原件不能恢复本来不存在的源码行号。

可在有桌面的 Unix 环境运行 `python3 scripts/gui_smoke.py --bin-dir target/<本机 Rust target>/debug`；该检查使用临时管理节点和数据目录，不修改真实配置或安装位置；macOS 加 `--termination native` 可验证系统“退出”同样先保存会话并完成后台清理。

## 规则与缓存

```toml
socket = "/tmp/astra-rule.sock"
default_action = "direct"

[[rules]]
kind = "domain_suffix"
value = "example.com"
action = "proxy:edge"

[[rules]]
kind = "ip_cidr"
value = "10.0.0.0/8"
action = "block"
```

- 支持 `domain_exact`、`domain_suffix`、`ip_cidr`、`port`、`network`（`tcp` / `udp`）、`process_name`、`process_path`、`domain_keyword`、`domain_regex`、`geoip`、`geosite` 和 `rule_set`。不同规则类型仍严格按文件顺序，第一条匹配生效。
- 本地 IP 段默认 DIRECT（`direct_local = true`）：私有、回环、链路本地 IPv4/IPv6；显式规则优先，可在规则表单关闭。进程规则由 Windows/Linux 本机连接归属提供身份，无法识别时继续匹配其他规则。
- GeoIP 使用本地或 HTTP(S) 缓存 MMDB / geoip.dat，支持国家与 telegram 等自定义分类；GEOSITE 使用标准 geosite.dat 并支持属性筛选；命名规则集支持 inline/file/http、classical/domain/ipcidr 和 YAML/text。Mihomo converter 保留 provider 引用和顺序，使用方式见 [转换说明](docs/MIHOMO_CONVERTER.md)。
- `proxy:TAG` 对应代理配置中的出站标签；未知标签阻止连接，不会回退直连。
- 后缀按域名标签边界匹配；CIDR 只匹配请求中已有的 IP，不会为了规则匹配主动解析域名。
- 缓存键区分目标、TCP/UDP、入站和进程身份；最大 65536 项，默认 TTL 5 秒，`decision_cache_ttl_secs = 0` 可禁用。
- Rule Core 不可用时，缓存未命中的新请求失败关闭；缓存命中仍可能沿用旧策略至 TTL 到期。重启规则进程不会使代理缓存立即失效。

IPC 默认 8 个持久通道，每通道一条在途请求。一次决策的总超时包含排队、连接和重试；取消、超时或不完整响应会关闭该通道。帧上限 8192 字节，响应校验版本及 request ID。

## 资源与排障

远程订阅、proxy-provider、规则集与 GeoIP/GeoSite 下载支持 HTTP(S)（URL 中不得包含账号密码）；明文 HTTP 内容可被链路篡改，建议优先使用 HTTPS。配置为 HTTPS 的地址，重定向不得降级为 HTTP。远程订阅不能引用本机 `type: file` provider；订阅更新不导入远端 DNS 设置，保留本地 DNS 配置。DNS 监听与代理入站使用同一套来源准入（LAN 开关、`lan_allowed_ips` / `lan_disallowed_ips`）。规则核心冷启动时直接使用已过期但有效的资源缓存，并在启动后立即于后台刷新。

默认 `max_connections = 4096`；空闲监听器不占用会话额度。UDP 默认全局最多 512 个流、每个关联最多 32 个目标，每流发送队列 4 个包，空闲 120 秒回收。UDP 关联随 TCP 控制连接关闭，禁止 SOCKS 分片并固定客户端来源；超限丢包，不无限积压。

Unix 代理核心与托管工作进程启动时尝试将文件描述符软上限提升至 65536，受继承的硬上限及 macOS `kern.maxfilesperproc` 限制；不降低已有上限，不修改系统全局设置。若无法达到目标，启动日志会给出警告。`Too many open files (os error 24)` 表示进程描述符耗尽：一个 TCP 转发通常占用两个描述符，另需预留 IPC、DNS、UDP 和日志开销；`max_connections` 并不是描述符数量。可提高启动服务的文件上限或降低并发配置；只在另一个终端执行 `ulimit` 不会改变已运行进程的上限。

`connect_timeout_secs` 默认 8 秒，`decision_timeout_ms` 默认 500 毫秒，`shutdown_timeout_secs` 默认 2 秒。运行时可用 `RUST_LOG=debug` 查看会话错误；`--check` 只验证配置，不能证明节点可连接或凭据有效。

节点诊断和出口探测的 TCP/代理握手超时由实例顶层配置 `diagnostic_connect_timeout_secs` 控制，默认 `3` 秒，可设为 `1..60` 秒。也可在实例配置编辑器修改“诊断 TCP/代理连接超时（秒）”。例如链式节点可设 `diagnostic_connect_timeout_secs = 15`；保存后，运行中的实例需重载配置（或重启）再测试。此项独立于普通流量的 `connect_timeout_secs`；单节点总预算为该值加 2 秒，批次预算为至少 30 秒，随较大的单节点预算延长。

## 验证

```sh
cargo build
python3 scripts/install_test_servers.py
python3 scripts/protocol_matrix.py
python3 scripts/protocol_matrix.py --udp --case vless-xhttp:packet-up
python3 scripts/core_regression.py
python3 scripts/udp_regression.py
python3 scripts/tuic_regression.py
```

参考服务端安装器固定版本和 SHA-256；Astra 本身不会下载或启动它们。完整 TCP 矩阵覆盖 24 组配置（含 sing-box VMess、REALITY/gRPC 和 REALITY/XHTTP 三种模式）；UDP 应按已实现的配置选择测试，HTTP CONNECT 本身不提供 UDP。`--udp-edge` 检查空包和 8192 字节，`--trailer` 检查上传 EOF 后的响应，二者包含尚未通过的路径。

## 性能改进原则

双进程的价值是规则与连接生命周期隔离，尚无数据证明它比单进程更快。索引、缓存及持久 IPC 已减少每个新连接的工作；后续先测缓存命中/未命中的建连 p50/p95/p99、吞吐、CPU 和峰值内存，再决定调整 IPC 池或 relay 缓冲。当前单规则微基准不能代表大量规则或整机代理性能。

优先补协议边界、取消清理与可定位错误，再做有测量依据的优化。架构审查及验收方案见 [架构评价](docs/ARCHITECTURE_REVIEW.md)。

## 代码分层

共享协议、proxy 核心和操作系统适配的目录及依赖规则见 [模块架构](docs/ARCHITECTURE.md)。运行 `python scripts/check_architecture.py` 检查模块边界。

### 链式代理

节点的 `dialer_proxy` 指定前置节点或代理组；`proxy_groups` 的 `relay` 模式按 `members` 的显式顺序连接。两种配置都会生成实际的 `entry → relay → … → exit` 路径。

```toml
standalone = true
standalone_outbound = "chain"
socks5_listen = "127.0.0.1:1080"

[[outbounds]]
tag = "entry"
kind = "socks5"
server = "127.0.0.1:1081"

[[outbounds]]
tag = "relay"
kind = "socks5"
server = "127.0.0.1:1082"

[[outbounds]]
tag = "exit"
kind = "socks5"
server = "127.0.0.1:1083"
# 单独选择 exit 时，经 entry 连接；放在 relay 后续跳时，以组顺序为准。
dialer_proxy = "entry"

[proxy_groups.chain]
mode = "relay"
members = ["entry", "relay", "exit"]
```

运行中可在 Web 的「代理组 → 运行时组链」按入口到出口逐行填写节点或组名，也可通过核心管理套接字执行：

```sh
astra-proxy --runtime "$SOCKET" chain PROXY entry relay exit
astra-proxy --runtime "$SOCKET" chain-clear PROXY
```

第一条命令把发往 `PROXY` 的新连接切到三跳链，第二条恢复该组的配置和选择。可替换普通组或已有 relay 组，订阅组可作为其中一跳。核心在切换前校验完整依赖图。临时组合随同一配置热重载保留，重启核心、切换配置文件或重置运行状态时清除。已有连接遵循组的配置变更断连策略。验证临时组合可查看运行时连接路径或执行该组的运行时测速；单独从配置文件启动的诊断进程使用已保存的链路。

- 前置代理可继续指定前置，relay 可以嵌套，也可以把普通选择组作为一跳。代理组的选择层级不计入实际代理跳数。
- relay 的顺序优先：只应用实际首跳自身的前置链路，后续跳的 `dialer_proxy` 不重复应用。relay 不接受 `selected`、动态收集或过滤成员；需要动态选择时，引用普通代理组。
- 支持现有 TCP 协议组合。native Trojan/VLESS/VMess 的 UDP 通过 TCP 链路传输；SOCKS5/SS 的 UDP 要求前置链路具备 UDP 能力。HTTP CONNECT 和旧格式 TCP 出口不支持 UDP。
- Hysteria2/TUIC 仅可位于实际首跳；不支持的组合、循环引用、缺失节点及超过 32 跳的路径会报错。入口失败不会改为直连出口。
- TUI 概览右栏“快照”内下方显示路径：连接焦点显示建立时记录的实际路线，代理组焦点显示预览。负载均衡预览提示按连接选择；长链和较小窗口会压缩显示。普通组标签不作为网络跳。
- GUI 成员编辑器提供上下移动，TUI 成员编辑器用 `Shift+↑/↓` 调整顺序；Web 成员字段提供顺序按钮，修改后写入草稿。保存前可查看路径预览。
- 链式测速、出口探测和订阅代理下载使用整条链路。单节点分享链接不能保存前置配置，请导出完整配置。独立详细网络诊断暂不支持链式出口，会明确拒绝执行。
