# 内置调试监视器

监视器同时观察核心内部统计和操作系统进程资源，直接通过 `astra-core` 控制 IPC（`astra-ipc::control`）读取（服务端实例经管理 IPC 读取），不新增监听端口。

## 打开与操作

- TUI：在配置档页选中实例，或在其他页面使用当前核心/服务端实例，按 `F9`；也可以在命令面板选择性能/内存/网络监视器。`Space` 暂停/继续，`c` 清空历史，方向键和 `PageUp` / `PageDown` 滚动，`Esc` / `F9` 关闭。

监视器最多保留 120 个采样点，每秒采样一次；关闭监视器后停止该视图的采样。清空历史只清除界面记录，不重置核心内部计数。

## 程序内部统计

| 子系统 | 统计内容 |
| --- | --- |
| 路由 | 单进程 `astra-core` 同进程规则引擎（加载伴随 `.routing.toml`）的决策开始/完成/错误/取消、进行中数量、累计耗时，直连/代理/拦截结果，决策缓存命中/未命中/绕过/写入，规则版本与重载统计 |
| DNS | 应答、真实解析及上游交换的数量/耗时/错误/取消，缓存命中/未命中/过期/驱逐，Fake-IP 应答，限流拒绝与超时 |
| 服务端 | 接受/拒绝/活跃连接，连接及 UDP 配额剩余量，UDP 缓冲预算，监听器、连接任务和日志缓冲数量，重载统计 |
| 控制接口 | 控制请求队列、任务及连接数量；遥测流连接数（`ipc.streams`）、活跃订阅数（`ipc.subscriptions`）、集中采样耗时（`ipc.sample_us`）、流发送/接收字节（`ipc.stream_tx_bytes` / `ipc.stream_rx_bytes`）、背压覆盖计数（`ipc.stream_overflow`）及重同步计数（`ipc.resync`） |

## 强类型遥测流与管理事件协议

- **强类型 Bincode 增量流（`TYPED_STREAM_VERSION = 2`）**：核心控制 IPC 通过 `Command::Capabilities` 探测流版本，通过 `Command::WatchTelemetryStream` 建立长连接，传输强类型 `TypedStreamFrame`（`Snapshot` / `Delta` / `Reset` / `Heartbeat` / `Error`）。全链路使用 Bincode 编解码，不在控制管道上传输 `serde_json::Value` 树。
- **集中采样 `Hub`**：服务端以单实例 `Hub` 在 20ms 时间窗内合并到期订阅，对各订阅的主题掩码求并集后仅调用一次 `Provider(mask)`，并集中计算一次 `ProcessMetrics`（仅在包含 `PROCESS` 主题时通过单 `Sampler` 在 `spawn_blocking` 采样）、吞吐速率（`upload_bps` / `download_bps`）与内部监控快照（`MONITOR` 主题）。旧版 `Command::WatchTelemetry` 也经由同一 `Hub` 订阅 `topics::FULL` 提供服务，零重复采样。
- **按需主题掩码与动态切换**：`topics` 位掩码支持 `CONNECTIONS (1)`、`DNS (2)`、`GROUPS (4)`、`OVERVIEW (8)`、`MONITOR (16)`、`PROCESS (32)` 与 `FULL (63)`。客户端可随时发送 `StreamCommand::UpdateSubscription` 在不重连的情况下切换订阅主题与采样间隔；服务端在发送前按单连接掩码裁剪（`project`）未请求的字段。
- **连接耗时归一化与自动 `Reset` 回退**：差量引擎（`KeyedDelta`）按 `sample_elapsed_ms` 归一化连接 `elapsed_ms`（允许 `<= 5ms` 抖动），避免静止连接在每次采样时重复传输。当 `active_generation` 变化、增量编码体积不小于完整基线，或慢消费导致 `watch::channel` 覆盖（`revision != last_revision + 1`，累加 `ipc.stream_overflow`）时，自动回退发送 `Reset` 全量帧。客户端检测到序列号跳变后发送 `StreamCommand::Resync`（累加 `ipc.resync`）并丢弃后续 `Delta` 直至收到 `Reset`。
- **流资源隔离**：控制服务端为长连接遥测流分配独立的 16 个 `stream_permits` 信号量，与常规控制连接的 64 个 `permits` 隔离。握手识别为遥测流后会立即释放常规控制配额，确保即使遥测流配额打满，常规控制指令（如 `Status` / `Stop` / `Reload`）仍可立即响应。
- **管理协议 v8 事件长轮询（`Query::Events`）**：管理器对外管理协议（`AMV2 VERSION = 8`）通过 `Query::Events { cursor, wait_ms }` 提供单调游标长轮询，客户端携带上次返回的 `cursor` 等待新事件，避免高频空轮询。

内部指标采用固定名称，不把域名、连接 ID 或请求内容作为标签。指标在对应代码路径首次执行时注册；尚未出现的指标代表没有注册，不能据此推断功能异常。热重载保留进程内累计计数，进程退出后清零；`epoch` 标识统计周期。

`counter` 是累计值，`gauge` 是当前值。操作的 `completed` 包含成功与错误，`failed` 是其中的错误数；`cancelled` 单独记录被取消或中断的操作。`duration_us` 是已完成操作的累计微秒耗时，不包含取消的操作；除以同组 `completed` 得到累计平均耗时。异步操作耗时包含等待和排队，并非纯 CPU 时间，也不是 p95/p99 延迟。

按同一周期中的相邻整数计数计算每秒增量，使用各指标自身的采样时间；没有指标时间戳时不显示速率。采样不是所有计数器的事务快照，短暂并发变化可能造成指标间微小不一致。

## CPU、内存与网络

TUI 概览右侧「快照」第二行显示会话累计代理/直连流量（上传＋下载），以及当前出口节点的累计代理流量。`b` 循环切换节点统计周期：`this session → 1h → 24h → 7d → 1mon → persist`。`S P`/`D` 分别表示会话代理/直连；中文显示「会话 代」/「直」。单位采用 1024 进制，`K/M/G/T/P/E` 为缩写，无后缀表示字节。

会话指当前核心的运行周期，重新打开 TUI 不会清零，核心重启则重置；热重载延续计数。节点按当前配置档内的实际出站标签独立记账，包含已关闭的 TCP/UDP 连接，不会把其他节点或直连流量算到当前节点。`1h/24h/7d/1mon` 为滚动窗口，`1mon` 固定为最近 30 天，以一分钟为时间桶（边界精度一分钟）；`persist` 为启用此功能以来保存的全部累计量。

节点历史由本地管理器/核心采样并在退出或关闭界面后持续保存于该配置档对应的 runtime `traffic-history` 文件中，每 30 秒原子保存一次。异常退出可能丢失最后一次保存后的增量。旧记录或采样不完整时节点统计显示 `—`，不会用活跃连接求和冒充累计量；`~` 表示显示上次数据。历史无法读取或保存时保留原文件，历史周期显示 `—`，本次会话仍可计数。

CPU 和内存仅属于所选受管 PID。CPU 的 100% 表示一个逻辑核心，多线程进程可以超过 100%；第一份样本不足以计算 CPU。RSS/Working Set 为当前驻留内存；Linux/macOS 另提供虚拟地址空间大小，Windows 此项显示不可用。

网络显示核心已有的累计上传/下载字节、活跃及累计连接数，以及相邻样本计算的速率。它代表核心转发统计，不是整机网卡流量或抓包。

进程切换、重启、计数回退、暂停后继续和采样失败会重建速率基线。无法采集的字段显示 `—`；错误和最后采样时间保留在界面上。Windows 本机测试不能替代 Linux/macOS 实机验收。

## 调试数据与扩展

新增内部指标使用 `astra_model::observe` 的固定名称 `counter!`、`gauge!` 或 `operation!`。注册后热路径只更新原子计数；操作 guard 在取消时释放进行中计数。不要为用户输入动态创建指标，或在每个转发数据包中生成快照。该库不创建后台线程、不执行 I/O，也不记录数据包内容。

相关验证：

```sh
cargo test -p astra-model monitor
cargo test -p astra-platform -p astra-ipc -p astra-manager -p astra-tui monitor
cargo test -p astra-dns
cargo test -p astra-server-core monitor
```
