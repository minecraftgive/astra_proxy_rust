# 本地管理服务（astra-manager）

`astra-manager` 是独立的本地 Agent 管理守护进程，通过私有本地 IPC（Unix 域套接字或 Windows 仅当前用户可访问的命名管道）管理本机 **`astra-core`** 与 **`astra-server-core`** 实例，并调度隔离的网络诊断进程。

- 本地前端 **`astra-tui`** 与独立服务端入口 **`astra-server-tui`** 通过内置管理客户端直接连接本地 `astra-manager`；如后台尚未运行，前端自动拉起同一版本的 `astra-manager`。
- 本架构仅保留本地单机管理模式：已移除远程多主机 Controller/WSS 拓扑、Web 网关、`astra-update` 内置安装更新引擎以及维护重启协调器。

```text
astra-tui / astra-server-tui
        │  私有 IPC（bincode + 长度帧，v2::VERSION = 5）
        ▼
  astra-manager (+ Windows astra-service)
        ├── <state_dir>/instances.toml（原子持久化实例注册表，无 SQLite）
        ├── 有界内存任务/事件/诊断报告队列
        ├── astra-core        （ASTRA_CONTROL_SOCKET，API_VERSION = 5）
        ├── astra-server-core （server control IPC，server::VERSION = 2）
        └── astra-manager --network-diagnostics-stream（隔离诊断子进程）
```

## 命令行与部署配置

通常直接运行 `astra-tui` 或 `astra-server-tui` 自动管理守护进程；独立部署或调试也可直接运行 `astra-manager`：

```sh
astra-manager --state-dir ~/.astra/tui --config-dir ~/.astra/config --bin-dir <二进制目录>
# 或通过配置文件启动：
astra-manager --config manager.toml
# 查询状态或正常停止全部受管实例与守护进程：
astra-manager --status
astra-manager --shutdown
```

常用配置文件字段（示例模板见 [configs/manager-agent.example.toml](../configs/manager-agent.example.toml)）：
- `[storage]`：`state_dir`、`config_dir`、`bin_dir`、`runtime_dir`（可选）。`state_dir` 与 `config_dir` 必须分离且不得互相嵌套，路径相对配置文件解析。
- `[agent]`：`id`（默认 `"local"`）、`name`（默认 `"Local host"`）。
- `[local_ipc]`：`endpoint`（可选；未设置时使用 `runtime_dir/management.sock` 或 `state_dir/management.sock`；Windows 上自动映射为当前用户命名管道）。
- `[limits]`：`concurrent_tasks`、`event_buffer`、`upload_bytes`、`ipc_connections`。

`runtime_dir` 会显式传递给由 Agent 启动、校验与诊断的 `astra-core` / 诊断子进程；独立运行 `astra-core` 时应设置相同的 `ASTRA_RUNTIME_DIR`。

## 协议版本与单版本握手

管理协议 `astra_ipc::management::v2::VERSION` 固定为 **`5`**（采用单 RPC `SaveConfig` 保存主配置并在运行中同步热应用，伴随规则使用 `SaveRouting`），核心控制帧 `astra_ipc::API_VERSION` 为 **`5`**，服务端控制 IPC 版本为 **`2`**。

- 客户端在发起业务请求或诊断提交前查询 `Query::Hello`，返回 `Hello { version, role, epoch, build_id }`。
- 客户端握手执行**单版本严格匹配**：要求 `hello.version == v2::VERSION`（`5`）、`hello.build_id == env!("CARGO_PKG_VERSION")` 且 `hello.role == "agent"`。不再使用跨版本兼容降级；若运行中的后台 `astra-manager` 版本不一致，界面提示用户停止并重启后台管理服务以匹配当前版本。

## 原子状态存储与有界内存队列

`astra-manager` 已完全移除 SQLite（`management.sqlite` / `rusqlite`），持久化与运行期状态采用如下轻量模型：

- **原子注册表 `<state_dir>/instances.toml`**：保存受管实例列表（`name`、`kind`、`config`、`log_level`），仅允许 `CoreKind::Core`（`core`）与 `CoreKind::Server`（`server`）。每次变更写入临时文件、执行同步刷盘并原子重命名，损坏或无效格式拒绝启动并保留原文件。
- **旧双核心配置迁移**：不再维护双核心绑定表；旧版分离配置可使用 `astra-convert merge-legacy <legacy-proxy.toml> <legacy-rule.toml> -o <core.toml>` 迁移为单核心 `<core.toml>` 与伴随 `<core.routing.toml>`。
- **有界内存队列**：后台任务状态、事件批与诊断报告均保存在有界内存队列中（遵循长度与字节配额并定时清理），重启后从干净会话开始，不再在磁盘积累无界历史库。

## 数据一致性与并发语义

- **单 RPC 配置保存（`SaveConfig`）**：编辑器不再维护服务端长期会话锁，改为在提交保存时通过单次 `SaveConfig` RPC 携带原始配置内容与编辑文本；`astra-manager` 先核对磁盘文件未被外部改动，调用对应核心校验（`--check-stdin` / `--check-routing-stdin`），再备份旧配置为 `backups/<实例名>.toml.bak` 并原子写回，最后在运行中实例上触发热应用，失败时完整回滚并绝不静默覆盖外部改动。
- **操作幂等**：写请求携带调用方生成的 `operation_id`，Agent 在有界内存表中记录请求指纹与结果；相同 ID 配相同输入返回既有结果，配不同输入返回 `Conflict`。连接断开不重放；结果未确认时返回 `OutcomeUnknown`，不自动重放写操作。
- **Windows 权限服务**：Windows 端保留 `astra-service` 权限服务，仅负责以受保护副本启动本地 TUN 核心；`astra-manager` 本身保持普通当前用户权限运行。
