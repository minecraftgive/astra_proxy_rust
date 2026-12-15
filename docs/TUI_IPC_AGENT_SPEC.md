# Astra Core TUI & IPC 工程参考规范（面向 Coding Agent）

> **定位**：本文档为构建/改造 `astra-core` TUI 或原生前端的 AI Agent 提供**源码级真值契约**。所有协议版本、Serde 标签、字段名、超时与约束均核对自当前 Rust 源码；**若与旧文档 `docs/MANAGEMENT.md` 冲突，一律以本文档及对应源码为准**。

---

## 1. Agent 快速上手与架构总览

### 1.1 进程与 Crate 拓扑

```text
前端进程（astra-tui / 自定义 TUI / macOS Bridge）
  │  [可选复用 headless crate: astra-client -> crates/astra-tui/src/frontend.rs]
  ├──(1) Management IPC (AMV2 JSON, v2::VERSION=8) ──▶ 守护进程 (`astra-tui --manager`)
  │        │  状态目录 <state_dir>/instances.toml + 内存有界事件/审计队列 (无 SQLite)
  │        ├──(a) 控制连接/断开/热重载/配置/规则/诊断/回滚 ──▶ astra-core (`ASTRA_CONTROL_SOCKET`)
  │        ├──(b) 隔离诊断与探测子进程 (`astra-core --network-diagnostics-stream` / `--probe-serve`)
  │        └──(c) Windows 权限代理 (`astra-service.exe`, 仅 Windows TUN 服务)
  ├──(2) Core Control IPC (bincode, API_VERSION=7) ──▶ astra-core (直连只读遥测、WatchTelemetry、InspectConnection 与快速运行时控制)
  └──(3) 本地/Management 日志与增量流 ──▶ Query::LogChunk (`LogCursor`) + <state_dir>/logs/<instance>/<session>.log
```

- **纯代理客户端模型（Pure Client）**：`astra-tui` 为纯客户端代理 UI，已彻底移除 `astra-server-tui` 二进制与 `Kind::Server` / `CoreKind` 分支。`--manager` 守护进程仍由 `astra-tui` 自举派生（见 `crates/astra-tui/src/entry.rs`）。
- **核心 Crate 分层**：
  - `crates/astra-platform`：跨平台 Unix Socket / Windows Named Pipe、权限校验、`ProcessSample`、OS 网络状态快照、Unix 提权交接。
  - `crates/astra-model`：纯数据结构与配置校验（无 I/O），定义 `runtime::*`、`control::*`、`nettool::*`、`network_analysis::*`、`config::*`。
  - `crates/astra-ipc`：Management v2 (`AMV2`, `VERSION=8`)、Core Control (`API_VERSION=7`)、连接池与进度通道。
  - `crates/astra-client`（`crates/astra-client/Cargo.toml` 指向 `../astra-tui/src/frontend.rs`）：**无头前端引擎**，导出 `app`、`client`、`i18n`（`app::i18n`）与 `kit::TextInput`，**不链接 `ratatui` 与 `astra-manager`**，已被相邻工作区 `../astra-core-mac/Bridge/src/lib.rs` 直接复用。

### 1.2 两条接入路线

| 路线 | 适用场景 | 推荐做法 |
| :--- | :--- | :--- |
| **A. Rust 复用 `astra-client` + `astra-ipc` + `astra-model`** | 构建新 Rust TUI / 原生桌面端 | 直接依赖 `astra-client`（获得 `Client`、`Feeds`、`Jobs`、`Tasks`、`Editor`、`Draft`、`bootstrap`、`core_link`、`protocol`、`network_diagnostics`、`wizard`、`undo`、`rules`、`doctor`、`profiles`、`i18n`），只需实现视图渲染与按键映射。 |
| **B. 独立进程 / 跨语言对接原生 IPC** | 非 Rust 客户端或完全自研状态机 | 使用第 2–5 节的 `AMV2`（JSON, v8）与 Control（bincode, v7）原生线协议；**务必严格遵守第 4 节的读写边界与 `operation_id` 幂等规则**。 |

> [!IMPORTANT]
> **协议演进摘要（相比早期 v6/v7 规范）**：
> 1. `astra-ipc::management::v2::VERSION = 8`（`AMV2` + 4B 大端长度 + UTF-8 JSON），**所有计数器与修订号均改为原生 JSON `u64` 整数**（不再使用十进制字符串编码）。
> 2. `astra-ipc::API_VERSION = 7`（Control IPC），新增 `Command::Capabilities`、`Command::WatchTelemetryStream(Subscription)`（强类型增量遥测流，`TYPED_STREAM_VERSION = 2`）、`WatchTelemetry { interval_ms }`、`InspectConnection { connection_id }`、`runtime::Command::{TestNode, SelectFastest}`。
> 3. Management `v2` 新增事件长轮询 `Query::Events { cursor, wait_ms }`（服务端采用 3 信号量池隔离：`capacity` / `events_capacity` / `overflow`；Core Control 服务端使用独立 `stream_permits` 隔离遥测流）、配置修订与回滚 `Query::ConfigHistory` / `Command::{DryRunSave, Rollback}`、首次引导导入 `Query::PreviewImport` / `Command::Import`、配置档接管检查 `Query::InspectProfile` / `Command::ActivateProfile`、健康诊断与自动修复 `Query::Health` / `Command::ApplyFix`、双出口探测 `Query::DualExitProbe`、增量化日志分片 `Query::LogChunk`、实时规则原子增删改移 `Command::{AddRule, UpdateRule, DeleteRule, MoveRule}`、以及结构化错误修复建议 `ApiError.remedy: Option<Remedy>` 与 `Command::ClearLatch`。
> 4. 运行时实例设置（`auto_start`、`[experimental]` 等）已剥离至独立的 `astra_platform::instance_settings`（`<runtime_root>/settings/<配置路径哈希>.toml`，见 `docs/INSTANCE_SETTINGS.md`），不再修改静态代理配置 TOML；客户端侧通过声明式 `DataLayer` / `DataDemand` 统一封装 `Query::Events` 与强类型增量遥测流，并支持可持久化的 `UiLayout` 页面/模块显隐与重排。

---

## 2. 传输层、实例发现与协议帧

### 2.1 端点路径与平台安全校验（`astra-platform`）

| 端点角色 | 默认路径规则 | 源码依据 |
| :--- | :--- | :--- |
| **Manager IPC** | `local_ipc.endpoint` 优先，否则 `(runtime_dir \|\| state_dir)/management.sock`；TUI 默认 `~/.astra/tui/management.sock`（旧 `manager.sock` 会自动归一化/拒绝） | `crates/astra-ipc/src/management/config.rs#L145-L152`、`crates/astra-tui/src/client/bootstrap.rs` |
| **Core Control IPC** | `<state_dir>/<name>.sock`（启动时注入环境变量 `ASTRA_CONTROL_SOCKET`） | `crates/astra-manager/src/manager.rs`、`crates/astra-ipc/src/control.rs` |
| **实例注册表** | `<state_dir>/instances.toml`（原子临时文件 + `sync_all` + rename） | `crates/astra-manager/src/registry.rs` |
| **进程身份记录** | `<state_dir>/processes/<name>.json` | `crates/astra-manager/src/manager.rs` |

- **Unix 监听与信任校验**（`crates/astra-platform/src/unix_listener.rs`、`crates/astra-platform/src/platform.rs#L89-L95`）：
  - `validate_state_directory` 强制 `state_dir.as_os_str().len() + 30 < 104`（规避 Unix `sun_path` 104 字节上限）。
  - 绑定时获取 `<path>.owner-lock`（`O_NOFOLLOW | O_CLOEXEC` + `try_lock`），强制 `0o600` 权限（macOS 用 `libc::lchmod`，支持 `ASTRA_ELEVATED_OWNER` 归属调整），并在 `Drop` 时校验 inode。
  - `connect_trusted()` 校验服务端 `peer_cred().uid()` 等于当前用户 `uid` 或 `0`（兼容提权核心）。
- **Windows 命名管道与 SDDL**（`crates/astra-platform/src/platform.rs#L456-L560`）：
  - `/tmp/<name>` 自动映射到 `temp_dir().join(name)`。
  - 绑定时在磁盘创建独占 0 字节 marker 文件，并将规范化小写父路径（`/` 转 `\`）编码为 UTF-16LE，计算 64 位 FNV-1a（初始 `0xcbf29ce484222325`，乘子 `0x100000001b3`），生成管道名 `\\.\pipe\astra-{hash:016x}`。
  - 管道安全描述符 `D:P(A;OICI;GA;;;{sid})` +（除非 `allow_unelevated_clients()`）高完整性标签 `S:(ML;;NWNR;;;HI)`，且开启 `reject_remote_clients(true)`。

### 2.2 线协议帧格式与版本握手

| 协议 | 版本常量 | 帧格式 | 上限 | 传输语义 |
| :--- | :--- | :--- | :--- | :--- |
| **Management v2 (`AMV2`)** | `v2::VERSION = 8` | `b"AMV2"` (4B) + `u32` 大端长度 (4B) + UTF-8 JSON | `MAX_FRAME_BYTES = 8 MiB` | **短连接 1-shot**：每连接仅读 1 `Request`、写 1 `Response` 后关闭（`Query::Events` 支持 25s 服务端长轮询挂起） |
| **Core Control IPC** | `astra_ipc::API_VERSION = 7` | `u32` 大端长度 (4B, `0` 非法) + `bincode` | `MAX_MESSAGE_BYTES = 8192`（普通）/ `8 MiB`（`send_management`）/ `16 KiB`（`Identity`） | 支持单次短连接、`WatchRuntime`/`WatchTelemetry` 推送流、以及 `Session` 长连接复用 |
| **Unix TUN Handoff** | `unix_handoff::PROTOCOL_VERSION = 3` | `u32` 大端长度 (4B) + `bincode` | `64 KiB` | 临时 Unix socket `<state_dir>/elevation/<16hex>.sock` |

- **Management 逻辑握手**：连接建立前无 socket 握手；客户端发 `Query::Hello`，校验返回 `Hello { version: 8, role: "agent", epoch, build_id }`。`astra-client` 强制 **`hello.version == 8 && hello.role == "agent" && hello.build_id == CARGO_PKG_VERSION`**（严格单版本匹配，不降级；版本不匹配时提示 `--shutdown` 重启旧后台）。
- **实例与 Control Socket 发现**：前端不硬编码 `<name>.sock`，而是调 `Query::Instances` 读取 `Instance.details.control_socket`、`Instance.pid` 与 `Instance.details.boot_id`。
- **Management 服务端连接池隔离**（`crates/astra-manager/src/service.rs`）：采用三信号量隔离并发许可——`capacity`（常规请求）、`events_capacity`（`Query::Events` 长轮询）与 `overflow`（高优/溢出通道），同时 Core Control 服务端（`crates/astra-ipc/src/control/server.rs`）使用独立 `stream_permits` 隔离遥测流连接，确保长挂起连接永不耗尽短查询与写操作槽位。
- **实例运行时配置（`instance_settings`）**（`crates/astra-platform/src/instance_settings.rs`）：`Command::SetAutoStart`、健康/恢复实验开关等实例级运行时偏好通过 `astra_platform::instance_settings::path_in` 持久化在 `<runtime_root>/settings/<配置路径哈希>.toml`（见 `docs/INSTANCE_SETTINGS.md`），与静态代理配置 TOML 解耦，避免变更 `auto_start` 触发配置脏检测或重写用户 TOML。

### 2.3 启动附着（Attach / Auto-Start）、超时与重连策略

1. **Manager 启动/附着流程**（`crates/astra-tui/src/client/bootstrap.rs`、`crates/astra-tui/src/entry.rs`）：
   - 指定 `--endpoint PATH`：仅附着并校对 `Hello`，绝不自动拉起本地进程。
   - 本地模式：校验 `state_dir != config_dir` 且互不嵌套；先探测 `Query::Instances`；若未就绪则运行 `recover_stale_manager_endpoint` 清理僵尸端点，以当前可执行文件派生 `--manager --state-dir ... --config-dir ... --bin-dir ...`（日志文件 `manager.log` `0o600`），轮询 `Instances` 至多 120 次（前 20 次间隔 10ms，后 100 次间隔 50ms，共 ~5.2s），最后校验 `Query::StoragePaths` 与预期一致。
   - `--silent` 模式（`startup_instances::run_silent`）：筛选 `stopped && auto_start && !config_unavailable` 实例，每次启动前重新查询 `Instances` 并发送 `Command::StartSilent`（禁止交互提权）。
2. **超时矩阵**：
   - **Management 服务端**（`crates/astra-manager/src/service.rs#L164-L178`）：读 `Request` 5s、写 `Response` 35s。
   - **Management 客户端**（`crates/astra-ipc/src/management/client.rs#L17-L36`）：`ManagerClient::request_v2` 总超时 **2400s**（兼容慢诊断/重载），**单次尝试，绝不在超时/断连后自动重放**。
   - **Core Control 客户端**（`crates/astra-ipc/src/control.rs`、`crates/astra-ipc/src/session.rs`）：建连 3s；`Session` 握手等 `Event::Ready(7)` 3s；默认命令 3s；`Snapshot` / `Monitor` / `GetConfig` / `ExplainRoute` / `FakeIpLookup` / `InspectConnection` 4s；`Reload` / `UpdateSubscriptions` / 变更类 `Runtime` 65s（匹配核心 `OPERATION_DEADLINE = 60s`）。取消或超时的 `Peer` 立即丢弃连接，绝不重放。
   - **Feeds 轮询与退避**（`crates/astra-tui/src/client/feeds.rs`）：`Feed::instances_with_events` 在首次 `Query::Instances` 后转入 `Query::Events { cursor, wait_ms: 25_000 }` 长轮询；失败后按 `50ms -> ... -> 2000ms` 指数退避，本地变更后通过 `Feed::nudge()` 立即唤醒重同步。

---

## 3. Management IPC 接口全览（`AMV2`, `v2::VERSION = 8`）

### 3.1 信封结构与 Serde 标签约定

- **`Request`**：`{ "version": 8, "id": "<req-id>", "body": <RequestBody> }`
- **`RequestBody`**（`#[serde(tag = "type", content = "data", rename_all = "snake_case")]`）：
  - `local` -> `LocalCommand`
  - `query` -> `Query`
  - `execute` -> `{ "operation_id": "<1..160 chars>", "command": <Command> }`
- **`Response`**：`{ "version": 8, "id": "<req-id>", "result": { "Ok": <ResponseBody> } | { "Err": <ApiError> } }`（Rust `Result` 默认**外部标签** `Ok` / `Err`；`ApiError` 含 `code`, `message`, `details?: SaveOutcome`, `remedy?: Remedy`）。
- **`ResponseBody`** 与 **`Query`/`Command`/`LocalCommand`** 均采用 `#[serde(tag = "type", content = "data", rename_all = "snake_case")]`；无数据 unit 变体（如 `Hello`、`Instances`、`Shutdown`、`ClearLatch`）**省略 `data` 字段**。

**最小 JSON 线格式示例**：
```json
// 1) Query 请求 & 成功响应 (u64 使用原生整数)
{"version":8,"id":"q1","body":{"type":"query","data":{"type":"hello"}}}
{"version":8,"id":"q1","result":{"Ok":{"type":"hello","data":{"version":8,"role":"agent","epoch":"boot-1","build_id":"0.1.0"}}}}

// 2) 事件长轮询 Query::Events -> EventBatch
{"version":8,"id":"q2","body":{"type":"query","data":{"type":"events","data":{"cursor":0,"wait_ms":25000}}}}

// 3) 预检保存与配置历史回滚
{"version":8,"id":"e1","body":{"type":"execute","data":{"operation_id":"dry-1","command":{"type":"dry_run_save","data":{"instance":"main","files":[{"scope":"routing","original":"...","text":"..."}]}}}}}
{"version":8,"id":"e2","body":{"type":"execute","data":{"operation_id":"rb-1","command":{"type":"rollback","data":{"instance":"main","revision":11}}}}}
```

### 3.2 按业务域分组接口清单

#### (A) 握手与实例发现（`Query`）
| 变体名 (`type`) | 参数 (`data`) | 返回 `ResponseBody` (`type`) | 说明 |
| :--- | :--- | :--- | :--- |
| `Hello` (`hello`) | 无 | `Hello` (`hello`) | 校验 `version=8`, `role="agent"`, `epoch`, `build_id` |
| `Instances` (`instances`) | 无 | `Instances` (`instances`: `Vec<Instance>`) | 返回全部受管客户端配置档及 `InstanceDetails` |
| `InspectProfile` (`inspect_profile`) | `instance` | `ProfileInspection` (`profile_inspection`) | 返回配置校验状态、占用端口与 `PortConflict`、接管状态及条目统计 |
| `ProgramInfo` (`program_info`) | 无 | `ProgramInfo` (`program_info`) | 宿主程序构建信息与功能开关列表 |
| `StoragePaths` (`storage_paths`) | 无 | `StoragePaths` (`storage_paths`) | `{ config: PathBuf, state: PathBuf }` |

#### (B) 连接/激活生命周期、日志级别与 TUN 提权（`Command` & `LocalCommand`）
| 类型 & 变体 (`type`) | 参数 (`data`) | 返回 `ResponseBody` | 关键语义 |
| :--- | :--- | :--- | :--- |
| `Command::Connect` (`connect`) | `instance`, `takeover?: InboundTakeover`, `force?: bool` | `StartOutcome` (`start_outcome`) | 客户端单激活连接：互斥停用其余活跃配置档并应用入站接管配置 |
| `Command::Disconnect` (`disconnect`) | `instance` | `Done` (`done`) | 优雅断开当前活跃代理连接 |
| `Command::ActivateProfile` (`activate_profile`) | `instance`, `force?: bool` | `StartOutcome` (`start_outcome`) | 切换到目标配置档并接管流量（冲突端口需 `force: true` 或先调 `ReallocatePort`） |
| `Command::SetAutoStart` (`set_auto_start`) | `instance`, `enabled: bool` | `Done` (`done`) | 设置登录/启动时自动激活的配置档 |
| `Command::Start` / `StartSilent` / `ForceStart` | `instance` | `StartOutcome` / `Done` | 基础启停与旧会话强制接管（`StartSilent` 禁止 UAC/sudo 交互） |
| `Command::Stop` / `Restart` / `Reload` | `instance` | `Done` (`done`) | 优雅停用（含 macOS root lifeline）/ 重启 / 磁盘热重载 |
| `Command::Shutdown` (`shutdown`) | 无 | `Done` (`done`) | 暂停诊断调度、停止所有运行核心并关闭 Manager 后台守护进程 |
| `Command::SetLogLevel` (`set_log_level`) | `instance`, `level: LogLevel` | `Done` (`done`) | 更新注册表日志级别并在运行时透传给核心 |
| `Command::ClearLatch` (`clear_latch`) | 无 | `Done` (`done`) | 清理残留诊断/测速锁闩（`CleanupUnconfirmed`） |
| `LocalCommand::PrepareElevation` (`prepare_elevation`) | `instance`, `expected_pid?: u32` | `Local` (`local`: `unix_handoff::Offer`) | Unix 两阶段提权第 1 步，绑定 `elevation/<hex>.sock` 返回 `ticket`/`sudo`/`binary` |
| `LocalCommand::WaitElevation` (`wait_elevation`) | `instance`, `ticket` | `Local` (`local`: `runtime::Snapshot`) | Unix 提权第 2 步，等待 `sudo` 子核心校验 digest 并原子切换 |
| `LocalCommand::CancelElevation` (`cancel_elevation`) | `instance`, `ticket` | `Local` (`local`: `String`) | 取消挂起提权并回收 socket |
| `LocalCommand::EnableTun` (`enable_tun`) | `instance`, `expected_pid?: u32` | `Local` (`local`: `runtime::Snapshot`) | 全平台在 `Tun(true)` 且无需交互式提权（`!details.elevation_supported`）时调用：Windows 未提权触发 `elevate_runtime_tun`（`astra-service`/UAC）；Unix 直接透传 `Tun(true)` 给已具权核心 |

> **注意**：`Runtime` / `RuntimeCommand`（切换模式、代理节点选择、测速 `TestGroup`、断连等）**不在 `v2::Command` 中**，而是通过 Control IPC (`control::Command::Runtime`) 执行（见第 4 节）。

#### (C) 节点、向导导入、双出口探测与订阅
| 类型 & 变体 (`type`) | 参数 (`data`) | 返回 `ResponseBody` | 关键语义 |
| :--- | :--- | :--- | :--- |
| `Query::PreviewImport` (`preview_import`) | `source: ImportSource` | `ImportPreview` (`import_preview`) | 解析订阅链接或本地文件并预览有效节点数、区域分布与告警，**不落盘** |
| `Command::Import` (`import`) | `instance`, `source`, `activate: bool` | `ImportOutcome` (`import_outcome`) | 正式导入节点与配置，若 `activate=true` 则立即激活 |
| `Query::DualExitProbe` (`dual_exit_probe`) | `instance`, `force_refresh?: bool` | `DualExitStatus` (`dual_exit_status`) | 并行对比直连出口与代理出口 IP、地区和延迟 |
| `Query::NodeSources` (`node_sources`) | `instance` | `NodeSources` (`node_sources`: `Vec<NodeSourceInfo>`) | 列出伴随 `<stem>.nodes.toml` 与外部节点文件及订阅 URL |
| `Query::NodesDocument` (`nodes_document`) | `instance`, `path?: PathBuf` | `NodesDocument` (`nodes_document`) | 读取指定节点文件（`path=None` 读伴随文件），上限 2 MiB |
| `Query::NodeTags` (`node_tags`) | `instance` | `NodeTags` (`node_tags`: `Vec<String>`) | 合并所有节点源的有效节点名 |
| `Query::SubscriptionNodes` (`subscription_nodes`) | `instance` | `SubscriptionNodes` (`subscription_nodes`: `BTreeMap<String, SubscriptionNodes>`) | 各订阅键对应的 `{ url, tags }` |
| `Command::SaveNodes` (`save_nodes`) | `instance`, `path?`, `original?`, `text` | `SaveOutcome` (`save_outcome`) | 校验合并配置 + 写目标节点文件 + 运行时热重载 + 失败回滚 |
| `Command::SaveBundle` (`save_bundle`) | `instance`, `files: Vec<BundleFileWrite>` | `SaveOutcome` (`save_outcome`) | **多文件事务原子保存**（主配置 + 路由 + 多个节点文件一起校验与回滚） |
| `Command::UpdateSubscriptions` (`update_subscriptions`) | `instance` | `Done` (`done`) | 迁移内联订阅并更新伴随 `.nodes.toml`，运行中自动热刷 |
| `Query::ExitProbe` (`exit_probe`) | `instance`, `outbound`, `ip`, `keep_alive_secs?` | `ExitProbe` (`exit_probe`: `diagnostics::Probe`) | 复用 `--probe-serve` 池探测单个出站握手耗时与出口 IP |

> 节点组测速 `TestGroup` / 单节点测速 `TestNode` / 最快节点切换 `SelectFastest` 走 Control IPC `runtime::Command`（见第 4 节）。

#### (D) 实例与配置增删改查、原子规则修改、预检与版本回滚
| 类型 & 变体 (`type`) | 参数 (`data`) | 返回 `ResponseBody` | 关键语义 |
| :--- | :--- | :--- | :--- |
| `Command::Create` (`create`) | `name` | `Done` (`done`) | 生成默认客户端模板配置并注册；名称限 1..24 ASCII `[A-Za-z0-9_-]`，禁 `manager`/`management` |
| `Command::Add` (`add`) | `name`, `config: PathBuf` | `Done` (`done`) | 注册已有配置文件（先校验） |
| `Command::Remove` (`remove`) | `instance` | `Done` (`done`) | 非破坏性移除注册表条目（保留磁盘配置文件），需先断开活跃连接 |
| `Command::Validate` / `SetConfig` / `CloneConfig` | `instance`, ... | `Done` (`done`) | 调用核心校验 / 绑定新路径 / `0o600` 排他克隆 |
| `Query::Document` / `Query::RoutingDocument` | `instance` | `Document` (`document`) | 读取主配置或伴随 `<stem>.routing.toml` 及 SHA-256 `revision`（限 480 KiB） |
| `Command::SaveConfig` / `SaveRouting` | `instance`, `original`, `text` | `SaveOutcome` (`save_outcome`) | 乐观锁比对 -> 校验 -> 备份历史快照 -> 原子写 -> 运行中热应用/回滚 |
| `Command::AddRule` / `UpdateRule` / `DeleteRule` / `MoveRule` | `instance`, `rule`/`index`/`from_index`/`to_index` | `SaveOutcome` (`save_outcome`) | **原子规则变更并立即热重载**（活动页快捷规则与规则页结构化编辑共用） |
| `Command::DryRunSave` (`dry_run_save`) | `instance`, `files: Vec<BundleFileWrite>` | `DryRunOutcome` (`dry_run_outcome`) | **仅预检保存影响**（不写盘、不改运行态），返回 `effect`（`applied`/`next_start`/`rejected`）、字节数与 diff |
| `Query::ConfigHistory` (`config_history`) | `instance` | `ConfigHistory` (`config_history`: `Vec<ConfigRevisionInfo>`) | 查询可回滚的配置历史快照列表（`revision: u64`, `created_at_ms: u64`, `summary`, `files`） |
| `Command::Rollback` (`rollback`) | `instance`, `revision: u64` | `SaveOutcome` (`save_outcome`) | 一键回滚到历史 `revision` 快照并立即热重载 |

#### (E) 任务状态、日志增量与长轮询事件流（`Query::Events` & `Query::LogChunk`）
| 类型 & 变体 (`type`) | 参数 (`data`) | 返回 `ResponseBody` | 关键语义 |
| :--- | :--- | :--- | :--- |
| `Query::Events` (`events`) | `cursor: u64`, `wait_ms: u64` | `EventBatch` (`event_batch`) | 长轮询事件流：有新事件或状态突变立即返回，`EventPayload` 覆盖 `ProfileState` / `TaskProgress` / `HealthChanged` / `DualExit` / `SubscriptionSynced` |
| `Query::LogChunk` (`log_chunk`) | `source`, `session?`, `cursor?: LogCursor`, ... | `LogChunk` (`log_chunk`) | 增量拉取 Manager/Core/TUI 日志切片，基于 `(device, inode, offset)` 自动处理日志轮转 |
| `Query::Task` (`task`) | `operation_id` | `Task` (`task`) | 查询任务状态（`running`/`complete`/`failed`/`outcome_unknown`/`needs_recovery`） |
| `Command::CancelTask` (`cancel_task`) | `operation_id` | `NetworkReport` 或 `Cancellation` | 安全中止排队或运行中的网络诊断 |
| `Query::LogLevel` (`log_level`) | `instance` | `LogLevel` (`log_level`) | 读取 Core 当前日志级别 |

#### (F) 健康检查与自动修复、网络工具诊断
| 类型 & 变体 (`type`) | 参数 (`data`) | 返回 `ResponseBody` | 关键语义 |
| :--- | :--- | :--- | :--- |
| `Query::Health` (`health`) | `instance` | `HealthReport` (`health_report`) | 获取综合健康检查项列表（含 `incomplete` 标记与可用 `fix_id`/`fix_diff`） |
| `Command::ApplyFix` (`apply_fix`) | `instance`, `fix_id` | `SaveOutcome` (`save_outcome`) | 一键应用结构化诊断修复建议并热重载 |
| `Query::DiagnosticTargets` (`diagnostic_targets`) | `instance` | `DiagnosticTargets` (`diagnostic_targets`: `Vec<String>`) | 获取核心可测出站目标列表 |
| `Command::Diagnostics` (`diagnostics`) | `instance`, `targets?: Vec<String>` | `Diagnostics` (`diagnostics`: `diagnostics::Report`) | 同步执行基础出站连接探测（受 `Scheduler::legacy_permit` 并发控制） |
| `Query::NetworkState` (`network_state`) | 无 | `NetworkState` (`network_state`: `network_state::Snapshot`) | 采样 **Agent 宿主机** OS 网卡、DNS 与路由表（绝非前端本机） |
| `Query::NetworkCore` (`network_core`) | `instance` | `NetworkCore` (`network_core`: `NetworkCoreReply`) | 探测运行中核心的 `Identity`（`boot_id`/`pid`/`applied_digest`） |
| `Command::NetworkDiagnostics` (`network_diagnostics`) | `instance`, `request: NetworkDiagnosticsRequest` | `Task` (`task`, 通常 `running`) | 立即入队异步单项目网络诊断（180s 总期限）；结果用 `Query::NetworkReport` 拉取 |
| `Command::NetworkDiagnosticsBatch` (`network_diagnostics_batch`) | `instance`, `request: NetworkBatchRequest` | `Task` (`task`) | 多项目批量诊断（1–32 个 project，≤3 个 `path_id`，用于 5:诊断 页 A/B 对比） |
| `Query::NetworkReport` (`network_report`) | `operation_id`, `cursor?: u64` | `NetworkReport` (`network_report`) | 游标分页读取诊断事件与最终 `AnalysisReport`（每页 ≤64 KiB） |

#### (G) `ErrorCode`、`ApiError.remedy` 与幂等规则
- **`ErrorCode`**（`snake_case`）：`version_mismatch`、`invalid_request`、`not_found`、`conflict`、`outcome_unknown`、`unsupported`、`requires_local_action`、`internal`。
- **`ApiError.remedy: Option<Remedy>`**：端口占用或陈旧会话等可恢复错误附带结构化建议（如 `Remedy::ReallocatePort { instance, listener, occupied_port, suggested_port, occupant_name, occupant_pid }`、`Remedy::ForceTakeover { instance, stale_pid }`），供前端弹出确认恢复弹窗。
- **`operation_id` 幂等与 `OutcomeUnknown`**（`crates/astra-manager/src/registry.rs`）：
  - `Execute` 必须提供长度 **1..=160** 的唯一 `operation_id`。
  - 内存保留最近 `MAX_OPERATIONS = 256` 条记录。同 ID + 同请求 JSON 指纹 -> 直接重放缓存结果；同 ID + 不同请求 JSON -> 返回 `ErrorCode::Conflict`。
  - 若持久化或回滚状态未确认，Manager 返回 `ErrorCode::OutcomeUnknown`（保存失败时 `ApiError.details` 携带 `SaveOutcome`）。**客户端绝不可换新 ID 重试写操作**，必须先用相同 `operation_id` 查 `Query::Task` 或 `Query::NetworkReport` 确认最终态。

---

## 4. Control IPC 边界说明（`API_VERSION = 7`）

### 4.1 协议范围、Session 流与连接池 Lane

Core Control IPC（`crates/astra-ipc/src/control.rs`、`crates/astra-model/src/control.rs`）嵌入在每个 `astra-core` 进程内（`bincode`，`API_VERSION = 7`）：
- **请求信封**：`control::Request { api_version: 7, expected_boot_id: Option<String>, command: control::Command }`；`control::identity` 校验 `Identity { version: 1, boot_id, process: ProcessIdentity { pid, started }, applied: Option<Applied { path, digest }> }` 且 `identity.process.pid == peer_process_id`；带 `expected_boot_id` 时若 Core 已重启且 `boot_id` 不匹配则拒绝请求。
- **命令集合**（`astra_model::control::Command`）：`Status`、`Stop`、`Reload { path }`、`SetLogLevel(LogLevel)`、`GetConfig`、`ExplainRoute(RouteRequest)`、`UpdateSubscriptions`、`Runtime(runtime::Command)`、`Session`、`Capabilities`、`WatchRuntime { interval_ms }`、`WatchTelemetry { interval_ms }`、`WatchTelemetryStream(Subscription)`、`InspectConnection { connection_id }`、`Identity`、`CommitService { boot_id }`、`StopIdentified { boot_id, force }`、`Monitor`、`FakeIpLookup { expected_boot_id, addresses }`、`RuntimeTelemetry { expected_boot_id }`。
- **强类型增量遥测流（`TYPED_STREAM_VERSION = 2`）**（`crates/astra-model/src/control.rs`、`crates/astra-ipc/src/control/stream.rs`）：
  - 客户端先通过 `Command::Capabilities` 探测核心能力版本；当 `typed_stream_version >= TYPED_STREAM_VERSION`（`2`）时建立 `Command::WatchTelemetryStream(Subscription { id, interval_ms, topics })` 双向流（`topics` 位掩码：`OVERVIEW` / `GROUPS` / `CONNECTIONS` / `DNS` / `PROCESS` / `MONITOR`）。
  - 服务端按主题掩码（单次锁无关 `current.load_full()` + `generation_counter.load(Acquire)`）发送 `TypedStreamFrame`：`Baseline(TelemetryBaseline)`（全量基线）、`Delta(TelemetryDelta)`（增量更新，含连接与代理组的 `KeyedDelta<K, V>` 增删改以及 `top_hosts` 聚合）、`Reset`（配置/代际变更重同步）、`Heartbeat`。
  - 客户端可在同一连接上发送 `ClientStreamControl::UpdateSubscription(Subscription)` 原地热更新主题与采样频率，无需断链重连；若核心版本 `< 2` 则自动平滑降级到 `WatchTelemetry` 或单次 `RuntimeTelemetry` 轮询。
- **`runtime::Command`**：`Snapshot`、`SetMode(Mode)`、`Select { group, member }`、`TestGroup(String)`、`TestNode { group, node }`、`SelectFastest { group }`、`Disconnect(Option<u64>)`、`SystemProxy(bool)`、`Tun(bool)`、`Reset`、`AllowLan(bool)`、`SetChain { group, members: Option<Vec<String>> }`、`SetModes { system_proxy, tun }`。
- **持久化连接池（`control::POOL`）**：最多缓存 128 个 `session::Peer<Request, Response>`，按 `(PathBuf, lane)` 隔离：
  - **Lane 0（只读快通道）**：`Status`、`Monitor`、`Runtime(Snapshot)`、`RuntimeTelemetry`、`WatchTelemetry`、`InspectConnection`、`FakeIpLookup`
  - **Lane 1（变更通道）**：所有变更类 `Runtime`、`Reload`、`Stop`、`SetLogLevel`、`UpdateSubscriptions` 等
  - **Lane 2（中等耗时只读）**：`GetConfig`、`ExplainRoute`
  - `Session` 握手发送 `Command::Session` 并等待 `session::Event::Ready(7)`；执行期可流式接收 `Event::Progress(Progress { timestamp_ms, phase, detail, current, total })`，最后收 `Event::Reply(Response)`。
- **Push 流（`WatchTelemetry` / `WatchRuntime`）**：`WatchTelemetry { interval_ms }` 推送强类型 `TelemetryFrame`；连接异常自动降级到短轮询。

### 4.2 混合架构硬性不变量（何事直连 Core vs 何事必经 Manager）

前端通过 `astra_ipc::instance::*`（在 TUI 中重导出为 `core_link`）直连核心时，**必须遵守以下边界**：

| 操作类别 | 正确通道 | 原因与不变量 |
| :--- | :--- | :--- |
| **只读遥测与查询**<br>`RuntimeTelemetry`、`Snapshot`、`Monitor`、`ExplainRoute`、`FakeIpLookup` | **直连 Control IPC**（`core_link`） | 500ms–1s 高频采样避免阻塞 Manager 串行锁；`core_link` 每次校验 `expected_pid` + `expected_boot_id` 防止 PID 复用错连。 |
| **瞬态运行时切换**<br>`SetMode`、`Select`、`SelectFastest`、`TestGroup`、`TestNode`、`SetChain`、`Disconnect`、`SystemProxy`、`AllowLan`、`Tun(false)`、`Reset` | **直连 Control IPC**（`core_link`） | 低延迟交互响应；先校验 `Identity`（`pid` + `boot_id`）再下发；部分操作触发 8s `TransientUndo` (`u`)。 |
| **TUN 开启（提权）**<br>`EnableTun` / `PrepareElevation` -> `WaitElevation` | **必经 Manager（`AMV2` `LocalCommand`）** | 涉及 UAC/`astra-service` 替换进程或 Unix `sudo` 交接与 `AdoptedChild` 托管，Core 自身无法完成进程接管。 |
| **生命周期与配置变更**<br>`Start`/`Stop`/`Restart`/`Reload`/`Save*`/`SetLogLevel`/`UpdateSubscriptions` | **必经 Manager（`AMV2`）** | **严禁前端直接发 `Reload`/`Stop`/`SetLogLevel`/`UpdateSubscriptions` 给 Core**：Manager 维护内存 `Running` 快照、`changed` 脏检测、`<state_dir>/processes/<name>.json` 身份记录及诊断 `Scheduler::pause()` 互斥门禁；绕过 Manager 将导致配置状态撕裂、误判外部修改及破坏诊断路径独占性。 |

---

## 5. 核心数据模型（`astra-model` & `v2` DTO）速查

### 5.1 关键 DTO 与字段摘要

1. **`RuntimeView` & `Snapshot`**（`crates/astra-model/src/runtime.rs`）：
   - `Snapshot`（`#[serde(default)]`，Control bincode 通道直接返回）：`pid: u32`、`mode: Mode`（`rule`/`global`/`direct`）、`system_proxy: bool`、`tun: bool`、`allow_lan: bool`、`upload`/`download`/`proxy_upload`/`proxy_download: u64`、`active: usize`、`total: u64`、`truncated: bool`、`connections: Vec<Connection>`、`groups: Vec<Group>`。
   - `Connection`：`id: u64`、`source: Option<String>`、`host: String`、`port: u16`、`network: String`、`inbound: String`、`outbound: String`、`upload: u64`、`download: u64`、`elapsed_ms: u64`。
   - `Group` / `Member`：`Group { name, mode, selected, testing, members }`；`Member { name, delay_ms: Option<u64>, alive: Option<bool> }`（`alive=None` 表示未测）。
   - `RuntimeView`（**仅 `RuntimeTelemetry` JSON 通道**）：`#[serde(flatten)] snapshot: Snapshot` + `telemetry: Option<RuntimeTelemetry>`。
   - `RuntimeTelemetry`：`host_boot_id`、`active_generation`、`ingress_paused`、`sample_sequence`、`sample_elapsed_ms`（宿主单调时钟，非墙钟）、`sample_age_ms`、`coverage: Coverage`（`unknown`/`complete`/`partial`/`stale`）、`generations`、`connection_generations`、`traffic: Option<Box<TrafficTelemetry>>`（含 `nodes: BTreeMap<String, NodeTraffic { session, hour, day, week, month, persist }>`）、`dns: Option<Box<DnsQueryLog>>`（上限 `DNS_QUERY_LIMIT = 128`）、`dns_resolver: Option<Box<DnsResolverStatus>>`、`egress: Option<Box<EgressStatus>>`、`chains: Option<Box<ChainTelemetry>>`（`connections` 与 `previews` 映射 `ChainPath { hops: Vec<ChainHop { name, protocol }>, groups, status, issue }`）。
2. **组模式、路由请求与链约束**（`crates/astra-model/src/groups.rs`、`chain.rs`、`lib.rs`）：
   - `groups::Mode`：`select`、`auto`（别名 `url-test`/`url_test`）、`fallback`、`load_balance`（别名 `load-balance`）、`relay`。保留组名：`PROXY`、`DIRECT`、`REJECT`。
   - `chain::MAX_HOPS = 32`；QUIC 节点（`Tuic`/`Hysteria2`）仅允许作为链首跳；`Mode::Relay` 会覆盖后续节点的 `dialer_proxy`。
   - `RouteRequest`：`destination_ip: Option<IpAddr>`（真实观测 IP，**严禁填入 Fake-IP**）、`target: Target { host, port }`、`network: Network`（`Tcp`/`Udp`）、`inbound: Inbound`（`Socks5`/`HttpConnect`/`Tun`/`Tproxy`/`Redirect`/`Mixed`/`ProcessCapture`）、`process: Option<ProcessInfo { pid, name, path }>`。
   - `RouteExplanation`（`crates/astra-model/src/control.rs#L68-L79`）：`api_version`、`pid`、`revision`、`config`、`request`、`action: RouteAction`（`Direct`/`Block`/`Proxy(String)`）、`path`、`default_action`、`condition: Option<(String, String)>`。
3. **实例与启动/保存结果**（`crates/astra-ipc/src/management/v2.rs`）：
   - `Instance`：`id`、`name`、`config`、`pid`、`state`、`uptime_secs: u64`、`capabilities: Vec<String>`、`changed: bool`、`details: Option<InstanceDetails>`（纯客户端，不含 `kind`/`server_status`）。
   - `ProfileInspection` / `DryRunOutcome` / `ConfigRevisionInfo` / `HealthReport` / `DualExitStatus` / `ImportPreview` / `Remedy`（`crates/astra-ipc/src/management/v2.rs`）：支撑 6+1 双栏 TUI 全业务闭环。
   - `StartOutcome`（`#[serde(tag = "status", content = "data", rename_all = "snake_case")]`）：`started { message }` / `config_regenerated(Document)` / `stale_session { message }`。
   - `SaveOutcome`：`state: SaveState`（`applied`/`next_start`/`rejected`/`restored`/`recovery_failed`/`outcome_unknown`）、`disk_saved: Option<bool>`、`runtime_applied: Option<bool>`、`recovery: Option<String>`、`operation_id`、`message`。
   - `Task`（`#[serde(deny_unknown_fields)]`）：`id`、`state: TaskState`（`running`/`complete`/`failed`/`outcome_unknown`/`needs_recovery`）、`message`、`started_ms`、`finished_ms`。
4. **监控、诊断、NetTool 与 Fake-IP**：
   - `MonitorSnapshot`（`crates/astra-ipc/src/management/v2.rs#L405-L421`）：由 `core_link::monitor_snapshot` 在前端本地聚合进程采样（`cpu_percent`、`memory_bytes`、`virtual_memory_bytes`）与核心流量/内部指标 `internal: Option<InternalSnapshot { epoch, metrics: Vec<Metric> }>`（`crates/astra-model/src/monitor.rs`）。
   - `nettool::Egress`（`tag = "kind", content = "name", rename_all = "snake_case"`）：`system` / `interface(String)` / `outbound(String)`；`nettool::Probe`（`tag = "kind", rename_all = "snake_case"`, `MAX_COUNT = 50`）：`dns { name, record, server }`、`tcp { host, port }`、`icmp { host }`、`tcp_ports { host, ports }`、`http { url, method }`、`https_ip { url }`、`trace { host, max_hops, probes_per_hop }`；`AddressFamily`: `ipv4`/`ipv6`。
   - `NetworkReport`（`crates/astra-ipc/src/management/v2/network.rs#L53-L69`）：`operation_id`、`schema_version`、`revision`、`state: NetworkState`（`queued`/`running`/`complete`/`partial`/`failed`/`cancelled`/`interrupted`）、`message`、`started_ms`、`finished_ms`、`truncated`、`expired`、`items: Vec<NetworkResult { id, sampled_at_ms, data }>`、`cursor`、`has_more`。其中 `data` 为 `nettool::Event`（`#[serde(tag = "event", rename_all = "snake_case")]`）；最终分析报告经 `nettool::Event::Analysis(Box<AnalysisReport>)` 序列化，在 JSON 中携带外层 `"event": "analysis"` 判别字段与 `AnalysisReport { rules_version: 1, comparison_requested, comparison_status, findings, topology, visibility, incomplete, truncated, notes }` 平铺在同一对象内（`FindingKind`: `plaintext_dns`/`plaintext_proxy_segment`/`certificate_verification_disabled`/`dns_difference`/`resolution_path_mismatch`/`ipv4_ipv6_egress_difference`；`Severity`: `risk`/`needs_verification`/`information`；`Confidence`: `high`/`medium`）。
   - `NetworkCoreReply`（`crates/astra-ipc/src/management/v2/core_network.rs`）与 `FakeIpLookupReply`：`v2::Query::NetworkCore` 返回 `NetworkCoreReply { schema_version, instance, sampled_at_ms, status: CoreQueryStatus, message, identity }`（`CoreQueryStatus`: `ok`/`unsupported`/`communication_error`/`protocol_error`/`core_error`/`invalid_request`）。注意 `v2/core_network.rs` 中的 `FakeIpLookupReply` **未暴露**在任何 `v2::Query`/`ResponseBody` 中；前端直连 Control IPC（`core_link::fake_ip_lookup`，`crates/astra-ipc/src/instance.rs#L20-L28,L142-L196`）实际返回 `astra_ipc::instance::FakeIpLookupReply`（`status: &'static str` 固定 `"ok"`，失败直接返回 `Err`），单次上限 `MAX_FAKE_IP_LOOKUP = 64`（`crates/astra-model/src/control/fake_ip.rs#L4`）。
   - `network_state::Snapshot`（`crates/astra-model/src/network_state.rs`）：`schema_version`、`agent_id`、`sampled_at_ms`、`dns_sampled_at_ms`、`interfaces`（`kind`: `physical`/`virtual`/`loopback`/`unknown`）、`dns`、`routes`、`issues`、`truncated`。

### 5.2 Serde 序列化规则（v8 全原生 `u64` 整数）

> [!IMPORTANT]
> 从 `v2::VERSION = 8` 起，**`AMV2` 管理协议与 Control `RuntimeTelemetry` 统一使用原生 JSON `u64` 整数**（`Instance.uptime_secs`、`Task.started_ms`、`MonitorSnapshot.*`、`NetworkDiagnosticsRequest.{interval_ms, timeout_ms}`、`NetworkReport.{started_ms, cursor}`、`ConfigRevisionInfo.{revision, created_at_ms}`、`DualExitStatus.sampled_at_ms`、`LogCursor.{device, inode, offset}`、`Event.{sequence, timestamp_ms}`、`EventBatch.cursor` 均为原生 JSON integer）；仅配置内容摘要哈希（如 `Document.revision` SHA-256 字符串）为文本。

- **配置/模型常用标签模式**：
  - `RequestBody`/`Query`/`Command`/`ResponseBody`、`nettool::Egress`：`tag = "type"|"kind", content = "data"|"name", rename_all = "snake_case"`。
  - `StartOutcome` / `Cancellation`：`tag = "status", content = "data"|"message", rename_all = "snake_case"`。
  - `diagnostics::Event`、`nettool::Event`、`nettool::Probe`、`nettool::DnsDetail`、`network_tls::HttpDetail`：`tag = "event"|"kind", rename_all = "snake_case"`（内部邻接平铺，无 `content`）；`OutboundConfig` 为 `#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]`（同样无 `content`）。
  - `NetworkBatchRequest` / `NetworkBatchProject` / `Task` / `Overrides` / `Group` / `ProxyConfig` / `RoutingConfig`：`#[serde(deny_unknown_fields)]`，构造请求时严禁附带多余字段。

---

## 6. 6+1 双栏 TUI 页面架构与 IPC / 按键映射

### 6.1 响应式双栏布局、全局按键与事件/轮询模型

- **响应式断点**（`crate::kit::layout::split_dual_pane` & `ui/shell.rs`）：
  - `>= 110 cols`：左栏 **34%** / 右栏 **66%**；焦点栏使用圆角高亮边框 + `●` (`╭─ ● Title ─╮`)，非焦点栏使用直角边框 + `○` (`┌─ ○ Title ─┐`)。
  - `85..=109 cols`：左栏 **40%** / 右栏 **60%**（右侧采用紧凑状态卡片）。
  - `< 85 cols`：单栏折叠视图，`Tab` / `h` / `l` 在左列表栏与右详情栏间切换。
- **无冲突全局键位规范**（`ui/commands.rs`、`ui/layers.rs`、`ui/focus.rs`）：
  - `1`–`6` / `,`：切换 6 个主视图与 `, :设置`（`?:帮助`、`:/Ctrl-K` 命令面板）。
  - `Tab` / `h` / `l`（非文本输入状态）：严格在左栏与右栏间切换焦点，移动左栏光标自动刷新右栏预览。
  - `Space`：仅用于暂停实时流或切换复选框（Auto-Select / 入站接管），**绝不绑定主连接开关**（主连接开关为 `1:概览` 的 `c`）。
  - 子视图与互斥快捷键：`2:节点`/`3:活动` 用 `w` 切换（`3:活动` 亦支持 `[` / `]`）；`4:规则` 用 `e` 切换 `Structured`/`Toml`/`Diff`；`5:诊断` 用 `a` 切换 `Health`/`ABComparison`，`x` 忽略检查项；`u` 触发 8s `TransientUndo` 逆操作；`Ctrl-Z` 丢弃草稿或回滚历史版本；`q` 保持后台服务仅退 UI；`Q` 确认后发 `Command::Shutdown` 退出。
- **声明式数据层（`DataLayer` / `DataDemand`）**（`crates/astra-tui/src/client/data_layer.rs`）：
  - 前端视图只需通过 `DataDemand::for_view(page, activity_subview, monitor_open, base_interval_ms, paused)` 或 `DataDemand::background()` 声明当前所需数据主题与采样间隔，由 `DataLayer` 统一协调 `Query::Events` 长轮询、强类型 `WatchTelemetryStream`（支持 `UpdateSubscription` 原地切换与 `< 2` 自动降级）以及暂停/恢复缓冲，UI 层零感知底层传输细节。
- **可定制界面布局（`UiLayout`）**（`crates/astra-tui/src/client/layout.rs`、`crates/astra-tui/src/ui/{shell,home,settings}.rs`）：
  - `Preferences.layout: UiLayout`（`UI_LAYOUT_VERSION = 1`）控制顶栏页面（`PageId`）与页内模块（`ModuleId`，含 `Home` 的 `Status`/`Kpi`/`TrafficChart`/`TopHosts`/`Events`/`Monitor` 与 `Activity` 的 `Connections`/`Dns`/`Logs`）的显隐和顺序，强制保留至少 1 个非 `Settings` 页面、锁定 `Settings` 不可隐藏、且 `Activity` 至少保留 1 个可见子视图。
  - 顶栏按 `visible_pages()` 动态渲染 `1..=N` 标签与 `Target::TopPage(PageId)` 点击热区，`,` 始终直达 `Settings`；`Settings -> 6. 界面布局 (Layout)` 支持 `Space`/`Enter` 切换显隐、`Alt+↑↓` 或 `[`/`]` 调整顺序、`R`/`Backspace` 重置默认，并通过 `change_preferences` 立即持久化到 `ui-preferences.json`。

### 6.2 8 大界面/流与模态框映射表（6+1 主视图 + 首次向导 + 统一弹窗）

| 页面 / 流（常量 / 模块） | 数据源 / IPC | 核心交互与键位 -> IPC 调用 |
| :--- | :--- | :--- |
| **First-Run Onboarding Wizard** (`ui/wizard.rs`) | `Query::PreviewImport` -> `Command::Import` | 3 步模态向导：导入源 + 预览节点 -> 入站接管复选 -> 导入并可选激活连接 |
| **1. 概览 Home** (`HOME`, `ui/home.rs`) | `RowsSnapshot` + `RuntimeView` (`top_hosts`) + `DualExitStatus` + DNS/CPU/RAM | 按 `UiLayout.visible_modules(PageId::Home)` 模块化渲染（含 `TopHosts` 活跃主机 Top 5 卡片与全隐藏空态提示），`c` 启停 (`Connect`/`Disconnect`), `p` 双出口探测 (`Query::DualExitProbe`), `m` 切路由模式 (`SetMode`), `Space` 切换入站接管 |
| **2. 节点 Proxies** (`PROXIES`, `ui/proxies.rs`) | `Snapshot.groups` + `RuntimeTelemetry.chains` + `NodeSources` | `w` 切 `NodeSelect`/`Sources`, `Space` Auto-Select (`SelectFastest`), `t`/`T` (`TestNode`/`TestGroup`), `s` 排序, `U` 更新订阅, `E` 链式编辑器 (`SetChain` + QUIC 仅第 1 跳约束) |
| **3. 活动 Activity** (`ACTIVITY`, `ui/activity.rs`) | `Snapshot.connections` + `InspectConnection` + `DNS` + `LogChunk` | `[`/`]`/`w` 切 Connections/Dns/Logs, `/` 过滤, `Space` 暂停, 右栏自动 `InspectConnection`, `m`/`p`/`o`/`b` 置顶快捷规则 (`AddRule`), `x` 断流, `e` 跳规则, `L` 日志级别 |
| **4. 规则 Rules** (`RULES`, `ui/rules.rs`) | `RoutingDocument` + `DryRunSave` + `ExplainRoute` + `ConfigHistory` | `e` 切 Structured/Toml/Diff, `n`/`d`/`J`/`K` (`AddRule`/`DeleteRule`/`MoveRule`), 底部栏 `DryRunSave` 影响摘要, `ExplainRoute` 拦截 `198.18.0.0/15` Fake-IP, `H` `ConfigHistory` + `Rollback`, `Ctrl-S`/`Ctrl-E` |
| **5. 诊断 Doctor** (`DOCTOR`, `ui/doctor.rs`) | `Query::Health` + `NetworkDiagnosticsBatch` + `NetworkReport` | `a` 切 `Health`/`ABComparison`, `incomplete=true` 顶部风险横幅, `Enter` 查看 `fix_diff` 并 `ApplyFix`, `x` 忽略项, `d` 详情, `r` 重检 |
| **6. 配置档 Profiles** (`PROFILES`, `ui/profiles.rs`) | `RowsSnapshot` + `Query::InspectProfile` | 移动光标自动 `InspectProfile` 交接报告, `Enter` `ActivateProfile`, `F` 强制接管, `n`/`i`/`y`/`a`/`o`/`d` (非破坏性删除确认) |
| **7. 设置 Settings** (`,`, `ui/settings.rs`) | `ui-preferences.json` (`UiLayout`) + `ProgramInfo` + `StoragePaths` + `audit_trail` | 5 类全局设置 + `6. 界面布局 (Layout)` 编辑器（`Space`/`Enter` 显隐、`Alt+↑↓`/`[`/`]` 重排、`R`/`Backspace` 重置）+ `K` `ClearLatch` + `q`/`Q` + Socket 字节上限检测 (`/ 104`) + 最近 `operation_id` 审计记录 |
| **统一弹窗与浮层** (`ui/confirm.rs`, `ui/shell.rs`) | `Prompt::Remedy` / `ForceTakeover` / `Remove` / `Palette` / `Help` | `ReallocatePort` 安全建议端口迁移, `ForceTakeover` 清理陈旧锁, 非破坏性 `Remove`, 命令面板 (`:`/`Ctrl-K`), 帮助 (`?`) |

- **UI 浮层优先级**（`crates/astra-tui/src/ui/layers.rs`）：`Wizard / Help > Tasks > TuiLog > Monitor > Palette > Confirm > ChainEditor > NodeTransfer > Prompt > Explanation > Diagnostics > Editor > LogViewer`。
- **可复用无头模块参考**：`astra-client` 已在相邻工作区 `../astra-core-mac/Bridge/src/{lib,document}.rs` 中用于原生 Swift 客户端——直接复用 `astra_client::client::{bootstrap, protocol, explanation, logs, diagnostics::View, nettools, startup_instances, preferences, wizard, rules, doctor, profiles, undo}` 与 `astra_client::app::{Document, editor::Editor}`。

---

## 7. 关键约束、跨平台坑点与源码导航索引

### 7.1 跨平台坑点与硬约束

1. **Socket 路径长度与文件名**：Unix 上 `state_dir.len() + 30 < 104`，否则 `validate_state_directory` 直接拒启。Windows 使用 64 位 FNV-1a 映射的 `\\.\pipe\astra-<16hex>` 并依赖 0 字节 marker 文件判活。
2. **TUN 提权差异**：
   - **Windows**：`Command::StartSilent` 与所有后台自动重启**禁止 UAC**；开启 TUN 需调 `LocalCommand::EnableTun`（优先走 `astra-service`，降级 UAC）或前台 `Command::Start`。
   - **Linux / macOS**：必须走 `LocalCommand::PrepareElevation` -> 前端用 `sudo`（或 macOS `osascript`）启动核心 -> `LocalCommand::WaitElevation`。Linux 子核心会降权回原 `uid`/`gid` 仅保留 `CAP_NET_ADMIN`；macOS 因 `utun` 要求保持 `root`，由 Manager 持有的 `lifeline` UnixStream 代理优雅关停（`LifelineCommand::{Graceful, Forced}`）。
3. **双重大小限制与注册上限**：`astra-model` 定义 `DOCUMENT_LIMIT = 1 MiB`、`NODES_DOCUMENT_LIMIT = 2 MiB`、`MAX_NODE_FILES = 32`、`MAX_MERGED_OUTBOUNDS = 4096`；**`astra-manager` 对 Core 主配置与路由配置强制更严的 `CONFIG_LIMIT = 480 KiB`**，仅节点文件允许到 `2 MiB`。注册表最多容纳 `MAX_INSTANCES = 64` 个配置档。所有 `Save*` 务必传 `original` 触发乐观并发校验；跨文件改动必须用 `Command::SaveBundle`。
4. **`blocked` 实例与 `ForceStart`**：Manager 重启后若 `recover_processes` 对残留 PID 校验 `Identity` + `ConfigSnapshot` 摘要失败，会将该实例标为 `blocked`（拒绝常规 `Start`/`Save`），唯有用户确认后调用 `Command::ForceStart` 才可清理并接管。
5. **`CleanupUnconfirmed` 闩锁与诊断互斥**：`Scheduler`（最多 2 并发 / 4 排队 / 180s 期限，对照或独占模式抢占全部 2 槽）在取消诊断或手动测速超时未能确认子进程/测试已停止时，会触发 `CleanupUnconfirmed` 闩锁，阻塞后续诊断与 `Shutdown` 外的核心替换操作。
6. **`NetworkReport` 分页与结论边界**：单页上限 `NETWORK_PAGE_BYTES = 64 KiB`，单报告上限 `NETWORK_REPORT_BYTES = 2 MiB` / `256` 条事件（保留最多 32 份 / 64 MiB / 7 天；`AnalysisReport` 内部裁剪至 ≤52 KiB 以适配分页）。前端必须循环 `Query::NetworkReport { cursor }` 直到 `state.terminal() && !has_more`；且当 `AnalysisReport.incomplete == true` 时，**无 findings 不代表链路安全**。

### 7.2 源码快速导航索引

| 模块主题 | 关键文件（相对仓库根目录） |
| :--- | :--- |
| **Management v2 协议与帧** | `crates/astra-ipc/src/management/v2.rs`, `crates/astra-ipc/src/management/v2/network.rs`, `crates/astra-ipc/src/management/v2/core_network.rs`, `crates/astra-ipc/src/management/client.rs`, `crates/astra-ipc/src/management/config.rs` |
| **Control IPC** | `crates/astra-ipc/src/lib.rs`, `crates/astra-ipc/src/control.rs`, `crates/astra-ipc/src/control/server.rs`, `crates/astra-ipc/src/session.rs`, `crates/astra-ipc/src/instance.rs` |
| **平台传输与提权交接** | `crates/astra-platform/src/platform.rs`, `crates/astra-platform/src/unix_listener.rs`, `crates/astra-platform/src/unix_handoff.rs` |
| **共享数据模型** | `crates/astra-model/src/lib.rs`, `crates/astra-model/src/runtime.rs`, `crates/astra-model/src/control.rs`, `crates/astra-model/src/groups.rs`, `crates/astra-model/src/chain.rs`, `crates/astra-model/src/nettool.rs`, `crates/astra-model/src/network_analysis.rs`, `crates/astra-model/src/network_state.rs`, `crates/astra-model/src/monitor.rs`, `crates/astra-model/src/config/mod.rs` |
| **Manager 调度与持久化** | `crates/astra-manager/src/service.rs`, `crates/astra-manager/src/agent.rs`, `crates/astra-manager/src/registry.rs`, `crates/astra-manager/src/manager.rs`, `crates/astra-manager/src/manager/elevation.rs`, `crates/astra-manager/src/save.rs`, `crates/astra-manager/src/network.rs`, `crates/astra-manager/src/agent/network_batch.rs` |
| **无头客户端 & 6+1 TUI** | `crates/astra-client/Cargo.toml`, `crates/astra-tui/src/frontend.rs`, `crates/astra-tui/src/client/{bootstrap,protocol,core_link,feeds,operations,navigation,state,overview,proxies,activity,rules,doctor,profiles,wizard,undo,settings}.rs`, `crates/astra-tui/src/ui/{shell,focus,layers,commands,confirm,wizard,home,proxies,activity,rules,doctor,profiles,settings}.rs` |
