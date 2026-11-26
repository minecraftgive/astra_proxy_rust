# 本地版本包暂存与维护重启

Astra 支持在本地对完整发布包进行 SHA-256 校验、解包暂存与目录安装，并通过独立的维护重启事务切换运行中的 `astra-manager`、`astra-core`、`astra-server-core` 与 `astra-tui`。

本分支已移除实验性在线多代 worker 热切换、`update-status` 与 `rollback` 命令。升级过程通过明确停机、恢复精确运行清单的方式切换版本；停机期间代理连接会中断。

## 本地版本包暂存

版本包以 `astra-client-<label>-<target>.tar.gz` 或 `astra-server-<label>-<target>.tar.gz`（亦支持 `.zip` / `.tgz` / 已解压目录）形式提供，内含 `manifest.json`、角色可执行文件及示例配置：

- **`client` 角色包**：`astra-core`、`astra-tui`、`astra-manager`、`astra-convert`、`client.example.toml`、`client.example.routing.toml`、`manifest.json`（Windows 另含 `astra-service.exe` 与可选 `wintun.dll`）。
- **`server` 角色包**：`astra-server-core`、`astra-server-tui`、`astra-manager`、`server.example.toml`、`manifest.json`。

可通过命令行先校验并暂存，不修改当前运行进程：

```sh
./astra-tui update /path/to/astra-client-0.1.0-<target>.tar.gz
```

- 导入器校验 `manifest.json` 的平台 target、Cargo profile、必需组件列表及每个文件的大小和 SHA-256 摘要，随后写入 `STATE_DIR/updates/releases/<release_id>`。
- 暂存不会覆盖正在运行的二进制，也不会自动切换下一次启动版本或覆盖用户配置文件；SHA-256 校验仅保证包内容完整，不代表发布者代码签名。

## 安装与 30 秒维护重启

在 TUI 的 **8 设置 → 安装 → 安装当前程序包**（或打开新版完整包目录提示安装）完成用户级或系统级部署后，本地 `client` / `server` 界面进入维护准备状态，默认显示 **30 秒倒计时**后自动执行维护重启：

| 快捷键 | 安装/维护面板操作 |
|---|---|
| `l` | 立即执行维护重启 |
| `a` | 切换自动 30 秒倒计时 / 手动启动 |
| `c` | 停机前取消维护（保留已安装目录，待手动执行） |
| `m` | 维护失败后重试新版 |
| `b` | 维护失败后手动恢复旧版 |
| `v` | 查看维护操作日志（`STATE_DIR/maintenance/operation.log`） |

倒计时到达或确认执行后，维护流程按以下顺序推进：

1. **前置预检**：`astra-manager` 核对目标目录的 `manifest.json` 摘要、必需组件、以及当前每个运行实例（`core` / `server`）在新版本核心下使用 `--check-stdin` 校验通过；所有未保存编辑器草稿与窗口会话必须先保存或退出阻塞。
2. **启动维护助手**：由目标版本包中的 `astra-manager` 以 `--maintenance-run <STATE_DIRECTORY> <OPERATION_ID>`（重试/恢复/提权分别对应 `--maintenance-retry`、`--maintenance-previous`、`--maintenance-privileged`）启动独立维护助手进程，持有状态目录独占锁并持久化 `STATE_DIR/maintenance/current.json`。
3. **停机与切换**：助手等待旧 `astra-manager`、运行中的 `astra-core` / `astra-server-core` 与旧界面退出并释放 IPC 端点，Windows 已注册 TUN 权限服务时通过一次 UAC 更新受保护服务副本。
4. **恢复精确运行清单**：助手启动新版 `astra-manager`，后者携带 `ASTRA_MAINTENANCE_OPERATION` 校验身份后，只恢复停机前**原本处于运行状态**的实例及其运行时模式、组选择与开关（原本停止的实例即使 `auto_start = true` 也不拉起）。
5. **切换界面**：助手打开新版 `astra-tui`，待新版界面渲染首帧写入就绪标记后，发布下一次启动选择并结束维护事务。

## 故障处理与恢复边界

- **无自动回退**：任一步骤失败即停止推进，并将阶段、进程记录与错误保存在 `STATE_DIR/maintenance/current.json` 与 `operation.log` 中。
- **重启拦截**：存在未完成或失败的维护记录时，直接启动 `astra-manager` 会被拒绝；打开 `astra-tui` 会直接进入安装/恢复面板，由用户显式选择 **重试新版（`m`）** 或 **手动恢复旧版（`b`）**，防止后台自动拉起冲突实例或遗漏恢复。
- **跨不兼容大版本升级**：若旧管理服务不兼容当前维护协议，请正常执行 `astra-tui --shutdown` 停止所有旧核心与管理器后，再解压运行新版。

## 自动化验证

在构建好 `client` 与 `server` 二进制后，可通过独立进程回归测试维护重启流程（使用隔离临时目录，不修改日常状态与服务注册）：

```sh
ASTRA_TEST_BIN_DIR=target/<本机 Rust target>/debug \
  cargo test --locked -p astra-manager --test maintenance -- --ignored --test-threads=1
```

Windows / macOS / Linux 上涉及真实 TUN、系统代理或管理员权限服务的完整升级仍需在目标平台实机验收。
