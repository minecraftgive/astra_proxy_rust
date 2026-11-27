# 核心能力与 Fake-IP 查询

当前版本已移除运行期能力扩展矩阵（不再在核心身份后附加 `ASTRA-CAPS\0`，也不再使用旧能力位降级兼容路径）。管理层与核心、管理客户与服务端之间采用**单版本精确协议握手**：

- 本地控制 IPC（`crates/astra-ipc/src/control.rs`）要求 `API_VERSION == 5`。
- 本地管理 IPC（`crates/astra-ipc/src/management/v2.rs`）要求 `v2::VERSION == 6`，客户端同时校验 `Hello.role == "agent"` 与 `Hello.build_id == CARGO_PKG_VERSION`。
- 不再支持 Gen-1 `--nettool`、`--nettool-stream`、旧版 `Command::NetTool` 降级分支或部分支持的能力掩码；版本不匹配时直接拒绝连接或提示同步升级。

## 运行核心身份与 Fake-IP 只读查询

- `astra_ipc::control::identity(path)` 读取目标核心当前的 `Identity { version: 1, boot_id, process, applied }`，不附带额外能力标记。
- `astra_ipc::control::fake_ip_lookup(path, addresses)`（以及管理查询 `Query::FakeIpLookup`）每次先重新读取目标核心身份并绑定 `expected_boot_id`，直接发送 `Command::FakeIpLookup`。
- 客户端与核心各自检查一次最多 64 个地址（`MAX_FAKE_IP_LOOKUP`）。返回结果保持请求顺序，每项为地址和可选域名。查询只读取尚未过期的 Fake-IP 映射表，不分配地址、不刷新 TTL、不将普通反向映射当成 Fake-IP，也不因地址属于常见 Fake-IP 网段就作判断。未找到映射的 `domain` 为 `null`。
- 错误分类（`FakeIpLookupErrorKind`）区分通信失败（`Communication`）、协议错误（`Protocol`）、核心内部拒绝或错误（`Core`）以及非法请求（`InvalidRequest`）。核心重启切换 `boot_id` 后必须重新读取身份再查询，不跨重启沿用旧会话假设。

对应校验测试：

```sh
cargo test -p astra-ipc fake_ip
cargo test -p astra-dns
```

## 诊断子进程入口与环境隔离

后台网络诊断在 `astra-manager` 库（运行于 `astra-tui --manager` / `astra-server-tui --manager`）中通过本地状态机直接驱动同二进制的诊断子进程执行，不再经由 `astra-core --nettool`、`--nettool-stream` 或旧版能力探测逻辑：

- 探测上下文 `DiagnosticContext.probe_binary` 由管理服务记录实际执行的诊断二进制路径及 `astra_platform::build_info!()` 编译元信息（与运行核心之间的身份校验继续通过控制 IPC `Identity` 完成）。
- 结构化网络诊断统一使用 `astra-tui --network-diagnostics-stream <配置路径>`（或 `astra-server-tui --network-diagnostics-stream <配置路径>`），通过标准输入接收 `astra_model::nettool::DetailedRequest`，调用 `astra_nettool::run_detailed_context` 执行探测，不加载完整代理 profile、不启动健康检查/订阅刷新或入站监听。
- 由管理服务启动的诊断子进程将应用状态与真实网络上下文分开：默认使用每次私有的 runtime、临时和工作目录，清除继承的 `ASTRA_*` 控制变量并显式设置隔离的 runtime 目录。
- 诊断保留目标 Agent 的当前账户/权限、网络命名空间、接口、路由、TUN、系统 DNS 和账户可见根证书；这不是完整文件系统访问沙箱。`SSL_CERT_FILE` / `SSL_CERT_DIR` 等实际信任输入不能被清空，相对证书路径、文件型系统 DNS 环境路径和 `PATH` 搜索目录在改工作目录前固定。非空 `LD_*` / `DYLD_*` 保留原 cwd，不重写加载器语法；路径列表无法无损表示时（例如 Unix cwd 含 `:`）整体放弃改写并保留原 cwd 与全部原路径变量，但这两种例外仍会隔离 runtime 与临时目录。逐工具边界见 [网络诊断文档](network-diagnostics.md)。

## 报告上下文与固定出口约束

- 新作业报告包含 Manager 注入的 `context` 项，记录采样时间、运行核心身份、配置摘要与实际探测程序身份。运行配置采样由前后两次身份夹取，只有启动/进程/应用摘要均保持一致且文本摘要匹配时才标记 `matched_running`；离线文件标记 `saved_not_applied`，读不到或变化中标记 `unconfirmed`。system/interface 探测的 `config_used=false`、`selection_chain=[]`、`egress_source=requested`；固定出站为 `config_used=true`、`egress_source=pinned_request`，表示使用从确认配置中提取的单节点或 DIRECT 参数。子进程不能伪造 Manager 的 `context`。
- 固定出站使用 `DetailedRequest`，由 Manager 以 `Identity`、配置快照、`Runtime`、`Identity` 配对重建每层组选择，并将剥离了无关业务、仅含目标链路的单节点配置经 stdin 交给子进程（不落盘、不写入报告）。发送前重新确认核心 `Identity` 与 `Runtime`，重启、重载或整条选择链变化均拒绝启动。
- 负载均衡、缺层、未知成员、截断、成员/模式不符、无法确认的自动 TUN 网卡、订阅缓存与源配置版本不一致，均拒绝自动固定。用户选择已确认的具体本地节点可以绕过组选择，但仍必须保证实际网卡/出口约束可审计。配置解析错误输出不包含可能带凭据的 TOML 原文。
- 自动解析器只来自目标 Agent 本次采样中可确认的具体网卡。DNS/NRPT 查询失败、截断或无法绑定接口的分域策略会阻断自动选择并要求显式指定解析器，不会过滤掉未知策略后悄悄回退普通网卡 DNS。
