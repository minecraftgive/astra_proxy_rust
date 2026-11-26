# 本地管理服务（astra-manager）

`astra-manager` 是独立的本地 Agent 管理守护进程，通过私有本地 IPC（Unix 域套接字或 Windows 仅当前用户可访问的命名管道）管理本机 **`astra-core`** 与 **`astra-server-core`** 实例。

- 本地前端 **`astra-tui`** 与 **`astra-server-tui`** 通过 `astra-client` 连接本地 `astra-manager`；如后台尚未运行，前端自动拉起同一版本的 `astra-manager`。
- 本架构仅保留本地单机管理模式：已移除远程多主机 Controller/WSS 拓扑、Web 网关以及常驻宿主入口。

```text
astra-tui / astra-server-tui
        │  私有 IPC（bincode + 长度帧，v2::VERSION = 4）
        ▼
  astra-manager (local Agent)
        ├── management.sqlite（SQLite user_version = 4）
        ├── astra-core        （ASTRA_CONTROL_SOCKET，API_VERSION = 5）
        └── astra-server-core （server control IPC，API version = 2）
```

## 命令行与部署配置

通常直接运行 `astra-tui` 自动管理守护进程；独立部署或调试也可直接运行 `astra-manager`：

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

`runtime_dir` 会显式传递给由 Agent 启动、校验、诊断与维护的 `astra-core` 子进程；独立运行 `astra-core` 时应设置相同的 `ASTRA_RUNTIME_DIR`。

## 协议版本与单版本握手

管理协议 `astra_ipc::management::v2::VERSION` 固定为 **`4`**（包含按核心配置与规则配置区分的 `Query::Document` / `Query::RoutingDocument` 及 `Command::SaveDocument` / `Command::SaveRouting`），核心控制帧 `astra_ipc::API_VERSION` 为 **`5`**。

- 客户端在发起业务请求或诊断提交前查询 `Query::Hello`，返回 `Hello { version, role, epoch, build_id }`。
- `astra_client::protocol::check_hello` 执行**单版本严格匹配**：要求 `hello.version == v2::VERSION`（`4`）且 `hello.build_id == env!("CARGO_PKG_VERSION")`，且 `hello.role == "agent"`。不再使用 `Hello.capabilities` 或跨版本兼容降级；若运行中的后台 `astra-manager` 版本不一致，界面提示通过维护重启或重启后台切换到匹配版本。

## SQLite 存储与旧双核心数据库拒绝策略

Agent 的持久化数据位于状态目录下的 `management.sqlite`（独立 SQLite 线程串行执行，5 秒忙等待超时，线程 panic 时 fail-closed 停止服务）。当前 Schema 版本为 `PRAGMA user_version = 4`：

- `instances` 表仅允许 `kind IN ('core', 'server')`（对应 `CoreKind::Core` 与 `CoreKind::Server`）。
- 旧版双核心的 `instance_start_bindings` 表已被移除。
- **旧数据库拒绝启动**：打开 `user_version` 为 `2` 或 `3` 的旧库时，若存在任何 `kind IN ('rule', 'proxy')` 的实例记录或任何 `instance_start_bindings` 行，管理器会**拒绝启动并保持原数据库完整不变**，给出明确迁移提示：
  1. 使用 `astra-convert merge-legacy <legacy-proxy.toml> <legacy-rule.toml> -o <core.toml>` 将旧版分离配置迁移为 `<core.toml>` 与伴随 `<core.routing.toml>`；
  2. 备份后重置或重新注册新 `core` 实例。
- 仅包含 `server` 实例且无绑定表的 v3 数据库会自动迁移至 `user_version = 4`。

## 数据一致性与并发语义

- **操作幂等**：写请求携带调用方生成的 `operation_id`。Agent 持久化请求指纹与结果；相同 ID 配相同输入返回既有结果，配不同输入返回 `Conflict`。连接断开不重放，结果未持久化时标记 `OutcomeUnknown`。
- **乐观并发草稿**：编辑器草稿通过 `revision` 与 `source_revision` 校验磁盘修改，绝不静默覆盖外部改动。
- **维护与损坏保护**：开启写连接前以只读方式校验 SQLite 文件头；头损坏或数据库异常时拒绝启动并保留 `-wal` / `-shm` 文件，不自动重建或修复。
