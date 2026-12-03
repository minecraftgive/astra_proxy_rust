# 安装、构建与打包

当前锁定依赖要求 **Rust 1.91+**。在仓库根目录使用 Cargo 编译工作区，打包与测试脚本使用 **Python 3.11+**。

发行打包仅包含两个角色：**`client`** 与 **`server`**。每个压缩包内置对应程序、版本清单（`manifest.json`）及完整配置示例；说明文档、测试脚本、源码与历史记录保留在仓库中。

## 客户端与服务端分发包

### 客户端（`--role client`）

解压 `astra-client-<版本>-<target>.tar.gz` 后进入 `client/` 目录：
- `astra-core`：单进程客户端核心（内置代理入站、出站、伴随 `.routing.toml` 分流与 DNS）
- `astra-tui`：终端管理界面（内置 `--manager` 本地管理守护模式及隔离网络诊断执行器）
- `astra-convert`：Mihomo YAML、订阅和分享链接导入，以及旧配置迁移工具
- `client.example.toml`、`client.example.routing.toml`、`manifest.json`
- Windows 另附 `astra-service.exe`（TUN 权限服务）及（若已准备）`wintun.dll`。Windows x64 的分应用绑定另需在目标机器准备 NetFilter SDK 运行库和驱动，见[分应用代理部署步骤](PROCESS_ROUTING.md#windows)

直接运行 `astra-tui` 启动管理界面；也可以命令行直接校验与运行核心（需确保同目录存在伴随 `client.example.routing.toml`）：

```sh
./astra-core --check client.example.toml
./astra-core client.example.toml
```

从旧版双核心迁移已有配置时，将其转换为 `core.toml` 与伴随 `core.routing.toml`：

```sh
./astra-convert merge-legacy <legacy-proxy.toml> <legacy-rule.toml> -o core.toml --check
```

### 服务端（`--role server`）

解压 `astra-server-<版本>-<target>.tar.gz` 后进入 `server/` 目录：
- `astra-server-core`：独立多用户认证服务端核心
- `astra-server-tui`：独立服务端终端管理入口（内置 `--manager` 本地管理守护模式，默认打开服务端配置档视图）
- `astra-convert`：将旧管理配置转换为当前格式，须与管理程序放在同一目录
- `server.example.toml`、`manifest.json`

按注释替换域名、凭据与证书后运行 `astra-server-core --config server.example.toml --check`，或直接启动 `astra-server-tui`。详情见 [服务端说明](SERVER.md) 与 [服务端扩展](SERVER_EXTENSIONS.md)。

## 默认目录与系统集成

`astra-tui` 与 `astra-server-tui` 默认目录如下（Windows 的 `~` 为 `%LOCALAPPDATA%`）：
- 状态目录：`~/.astra/tui`（`--state-dir DIR`）— 保存管理端点、实例注册表 `instances.toml`、会话、日志与配置备份。
- 配置目录：`~/.astra/config`（`--config-dir DIR`）— 保存实例配置文件；必须与状态目录分离且不嵌套。
- 运行时缓存：`~/.astra/runtime`（`ASTRA_RUNTIME_DIR`）— 保存订阅缓存、GeoIP/GeoSite/规则集下载、运行时开关覆盖与恢复记录。

平台特性与登录自启动（已移除内置安装器与 `astra-update`，请直接从解压目录或自选部署路径启动）：
- **静默后台启动**：`astra-tui --silent`（或 `astra-server-tui --silent`）不打开终端窗口，在后台拉起自身 `--manager` 守护模式并启动配置了 `auto_start = true` 的实例，错误记录到 `STATE_DIR/startup.log`。
- **外部终端宿主与登录自启动**：在 TUI **8 设置 → 启动** 中可选择用于打开界面窗口的外部终端宿主（如 Windows Terminal / WezTerm / Alacritty / 原生控制台、macOS Terminal、Linux 桌面终端），并生成 Windows 登录快捷方式、macOS LaunchAgent 或 Linux systemd 用户服务文件（要求 systemd 242+，均支持 `--silent` 后台自启动），详见 [TUI 使用指南](TUI.md)。
- **Windows TUN 权限服务**：在本地 TUI **8 设置 → 启动 → Windows 权限服务** 完成一次 UAC 注册后，受保护的 `astra-service.exe`、`astra-core.exe`、`astra-convert.exe`、`wintun.dll` 和可选的 `nfapi.dll` 副本会用于后续手动、自动及静默 TUN 启动（包括同时启用分应用代理的实例），无需每次弹出 UAC。替换程序文件或 DLL 后需先停止使用权限服务的实例，再在设置中关闭并重新开启服务以更新受保护副本。

## 从源码构建与打包

### 环境准备

- **Windows** 使用 Rust MSVC 工具链、Visual Studio C++ 构建工具、Windows SDK、CMake 和 libclang。x64 的 BoringSSL 还需要 NASM。在对应架构的 Visual Studio 开发者终端中运行 Cargo，确保 `cmake` 和 `nasm` 在 `PATH` 中。可用 `LIBCLANG_PATH` 指定 `libclang.dll` 所在目录。运行产物动态依赖架构匹配的 Microsoft Visual C++ v14 Redistributable。
  - 直接构建后如需 Windows TUN，可运行 `python scripts/install_wintun.py --bin-dir target/x86_64-pc-windows-msvc/debug`，按实际架构和构建目录调整路径。脚本会校验下载文件并将匹配的 DLL 复制到可执行文件旁。
- **Linux / macOS** 需要 CMake、C/C++ 编译器和 libclang。在运行 Cargo 的终端确认 `cmake --version` 可用。若工具安装在项目本地，将 CMake 所在目录加入 `PATH`，按需用 `LIBCLANG_PATH` 指定动态库目录。

### 构建命令

在仓库根目录运行以下命令。默认同时构建客户端和服务端，产物位于 `target/<本机 Rust target>/{debug,release}/`。设置 `CARGO_TARGET_DIR` 可更改输出根目录。

```sh
# 开发构建
cargo build

# 发行构建，可加 --timings 生成 Cargo 编译耗时报告
cargo build --release

# 仅构建服务端所需的三个程序
cargo build --bin astra-server-core --bin astra-server-tui --bin astra-convert
```

直接构建和打包脚本都使用根目录 `Cargo.toml` 定义的 profile。脚本默认选择 release，直接运行 `cargo build` 默认选择 dev。

| Cargo 命令 | `scripts/build.py` 选项 | Cargo profile | 优化级别 / LTO / 代码生成单元 | 增量编译 | 调试断言与溢出检查 |
|---|---|---|---|---|---|
| `cargo build` | `--debug` 或 `--profile debug` | `dev` | `0` / `off` / `256` | 开 | 开 |
| `cargo build --release` | `--profile release`（默认） | `release` | `3` / `fat` / `1` | 关 | 关 |

本地和 CI 构建均使用上表中的 profile 配置。两种 profile 均使用 `debug = false` 和 `panic = "unwind"`。release 额外使用 `strip = "symbols"` 剥离符号。

### 生成分发包

需要分发时，下面的命令会构建 release，将二进制、示例配置和 `manifest.json` 打入 `dist/<时间戳>/release/` 下的两个角色归档，并写入 `artifacts.json`。单独打包一个角色可将 `all` 改为 `client` 或 `server`。Windows 可使用 `python` 调用脚本。

```sh
python3 scripts/build.py --role all --package --non-interactive
```

## 测试套件

使用 `scripts/test.py` 验证 Cargo 的构建产物。`cargo build` 对应 `--debug`，`cargo build --release` 对应测试脚本默认的发行版本。验证指定分发包时传入 `--artifact-dir dist/<构建目录>`。

```sh
python3 scripts/test.py --debug                   # 默认：unit + live + client（含 tools）
python3 scripts/test.py --debug check unit        # 编译检查与全工作区单测/集成测试
python3 scripts/test.py --debug live client       # 真实进程 TUI/Manager/Client 回归
python3 scripts/test.py --debug server            # 服务端互通与生命周期回归
python3 scripts/test.py --artifact-dir dist/<构建目录> --debug package management
```

| 套件 | 验证内容 |
|---|---|
| `tools` | `scripts/tests/` Python 构建与工具单元测试 |
| `architecture` | `scripts/check_architecture.py` 模块边界与依赖方向检查 |
| `check` | `cargo check --workspace --all-targets` |
| `unit` | `cargo test --workspace`（含 `tools`） |
| `live` | `astra-tui` 与 `astra-manager`（内嵌管理库）驱动真实 `astra-core` 的端到端测试 |
| `client` | 订阅诊断、DNS、路由日志、规则集、代理组、单/多订阅回归（Windows 含 `windows_regression`；管理员场景见 `windows_regression.py --modes` / `--global-tun` / `--tun-reuse`） |
| `server` | 服务端协议互通与生命周期回归 |
| `management` | 本地 Agent、实例/保存/日志/诊断生命周期及角色包集成测试 |
| `package` | 解压 `client` / `server` 归档，校验清单、示例配置、核心启动与 SOCKS5 回显 |
| `release` | 完整协议矩阵门禁（需先运行 `scripts/install_test_servers.py` 准备参考服务端） |

历史平台验证记录见 [history/README.md](history/README.md)（含 [LINUX_REFACTOR_VERIFICATION.md](history/LINUX_REFACTOR_VERIFICATION.md)、[MACOS_REFACTOR_VERIFICATION.md](history/MACOS_REFACTOR_VERIFICATION.md)、[WINDOWS_MODES_VERIFICATION.md](history/WINDOWS_MODES_VERIFICATION.md)）与 [性能基线](PERFORMANCE.md)。
