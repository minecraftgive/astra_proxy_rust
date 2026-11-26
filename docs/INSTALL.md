# 安装、构建与打包

当前锁定依赖要求 **Rust 1.91+**，构建与测试脚本使用 **Python 3.11+**；纯原生 Rust 构建不需要 Node.js 或 Playwright。

发行打包仅包含两个角色：**`client`** 与 **`server`**。每个压缩包内置对应程序、版本清单（`manifest.json`）及完整配置示例；说明文档、测试脚本、源码与历史记录保留在仓库中。

## 客户端与服务端分发包

### 客户端（`--role client`）

解压 `astra-client-<版本>-<target>.tar.gz` 后进入 `client/` 目录：
- `astra-core`：单进程客户端核心（内置代理入站、出站、伴随 `.routing.toml` 分流与 DNS）
- `astra-tui`：终端管理界面（自动拉起同目录 `astra-manager`）
- `astra-manager`：本地 Agent 管理守护进程
- `astra-convert`：Mihomo YAML / 订阅 / 分享链接转换与 `merge-legacy` 工具
- `client.example.toml`、`client.example.routing.toml`、`manifest.json`
- Windows 另附 `astra-service.exe`（TUN 权限服务）及（若已准备）`wintun.dll`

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
- `astra-server-tui`：默认打开服务端配置档的终端入口
- `astra-manager`：本地管理守护进程
- `server.example.toml`、`manifest.json`

按注释替换域名、凭据与证书后运行 `astra-server-core --config server.example.toml --check`，或直接启动 `astra-server-tui`。详情见 [服务端说明](SERVER.md) 与 [服务端扩展](SERVER_EXTENSIONS.md)。

## 默认目录与系统集成

`astra-tui` 与 `astra-server-tui` 默认目录如下（Windows 的 `~` 为 `%LOCALAPPDATA%`）：
- 状态目录：`~/.astra/tui`（`--state-dir DIR`）— 保存管理端点、会话、日志、备份与更新暂存。
- 配置目录：`~/.astra/config`（`--config-dir DIR`）— 保存实例配置文件；必须与状态目录分离且不嵌套。
- 运行时缓存：`~/.astra/runtime`（`ASTRA_RUNTIME_DIR`）— 保存订阅缓存、GeoIP/GeoSite/规则集下载、运行时开关覆盖与恢复记录。

平台特性与登录自启动：
- **静默后台启动**：`astra-tui --silent`（或 `astra-server-tui --silent`）不打开终端窗口，在后台拉起 `astra-manager` 并启动配置了 `auto_start = true` 的实例，错误记录到 `STATE_DIR/startup.log`。
- **UI 内安装与自启动**：在 TUI **8 设置 → 安装** 可将完整包部署到用户级或系统级目录，并通过 **8 设置 → 启动** 生成 Windows 登录快捷方式、macOS LaunchAgent 或 Linux systemd 用户服务文件（要求 systemd 242+），详见 [TUI 使用指南](TUI.md)。
  - 用户级目录：Windows `%LOCALAPPDATA%/Programs/Astra/<角色>`、Linux `~/.local/share/astra/<角色>`（并在 `~/.local/bin` 创建 `astra-client` / `astra-server` 入口）、macOS `~/Library/Application Support/Astra/<角色>`。
  - 系统级目录：Windows Program Files `Astra/<角色>`、Linux `/opt/astra/<角色>`（`/usr/local/bin` 入口）、macOS `/Library/Application Support/Astra/<角色>`。
- **Windows TUN 权限服务**：在本地 TUI **8 设置 → 启动 → Windows 权限服务** 完成一次 UAC 注册后，受保护的 `astra-service.exe`、`astra-core.exe` 与 `wintun.dll` 副本会用于后续手动、自动及静默 TUN 启动，无需每次弹出 UAC。更新后需先停止 TUN 实例，再在设置中关闭并重新开启服务以更新受保护副本。

## 从源码构建与打包

### 环境准备

- **Windows**：Rust MSVC 工具链、Visual Studio C++ 构建工具及 Windows SDK、CMake、NASM（x64 BoringSSL 依赖）、libclang 与 Python 3.11+。构建脚本自动识别 `.build-tools/windows/nasm-*/nasm.exe` 与 `.build-tools/windows/python/clang/native/libclang.dll`（或 `LIBCLANG_PATH` / `PATH`）。运行产物动态依赖架构匹配的 Microsoft Visual C++ v14 Redistributable。
  - 若需使用 Wintun，在构建前执行：`python scripts/install_wintun.py`（从 [Wintun 官方发布](https://www.wintun.net/) 下载并核对 SHA-256，仅复制文件不安装驱动）。
- **Linux / macOS**：Rust 1.91+、CMake、Clang/C++（`CC`/`CXX`）、libclang 与 Python 3.11+。

### 构建命令

`./scripts/build.sh`（Unix）与 `./scripts/build.ps1`（Windows PowerShell）均转调 `scripts/build.py`，支持以下参数：

```sh
# 默认：构建本机 client debug 版本（终端运行时显示交互表单，--non-interactive 跳过）
./scripts/build.sh --non-interactive

# 构建 release 并将两个角色打包到 dist/<时间戳>/
./scripts/build.sh --profile release --role all --package --non-interactive

# 构建服务端 debug
./scripts/build.sh --role server --debug --non-interactive

# 同时构建 debug + release 并导出 Cargo 编译耗时报告
./scripts/build.sh --profile both --timings --non-interactive
```

工作区在 `Cargo.toml` 中仅允许两个 profile：
- `--profile debug`（别名 `--debug`）：Cargo `dev`，极速编译（`opt-level=0`、无调试信息、256 个代码生成单元、增量编译、保留断言与溢出检查），**不可用于性能测试**。
- `--profile release`：Cargo `release`，最高运行性能（`opt-level=3`、fat LTO、单代码生成单元），不开启 `target-cpu=native` 以保证同架构可分发。

`release` 构建的 Linux/macOS 分发副本会在计算 `manifest.json` 前剥离符号，并将原始未剥离文件及 SHA-256 映射保存至 `release/symbols/astra-<role>-<label>-<target>-symbols.tar.gz`；Windows 另存已有 PDB。符号包仅供排错，不可导入更新面板。

修改工作区本地依赖后，运行 `python3 scripts/build_metadata_inputs.py` 更新元数据监听表（`--check` 仅校验）。

## 测试套件

构建与测试分离，使用 `scripts/test.py` 对 `scripts/build.py` 的产物执行验证（debug 构建传入 `--debug`，多组产物时传入 `--artifact-dir dist/<构建目录>`）：

```sh
python3 scripts/test.py --debug                   # 默认：tools + unit + live + client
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
| `live` | `astra-tui` 与 `astra-manager` 驱动真实 `astra-core` 的端到端测试 |
| `client` | 订阅诊断、DNS、路由日志、规则集、代理组、单/多订阅回归（Windows 含 `windows_regression`） |
| `server` | 服务端协议互通与生命周期回归 |
| `management` | 本地 Agent、实例/草稿/维护/日志/诊断生命周期集成测试 |
| `package` | 解压 `client` / `server` 归档，校验清单、示例配置、核心启动与 SOCKS5 回显 |
| `release` | 完整协议矩阵门禁（需先运行 `scripts/install_test_servers.py` 准备参考服务端） |

历史平台验证记录见 [history/LINUX_REFACTOR_VERIFICATION.md](history/LINUX_REFACTOR_VERIFICATION.md)、[history/MACOS_REFACTOR_VERIFICATION.md](history/MACOS_REFACTOR_VERIFICATION.md)、[history/WINDOWS_MODES_VERIFICATION.md](history/WINDOWS_MODES_VERIFICATION.md) 与 [性能基线](PERFORMANCE.md)。
