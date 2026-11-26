# 系统级进程出口的原生验证

`astra_platform::process_routing`（位于 `crates/astra-platform/src/process_routing/`）提供目标主机上的进程枚举、连接归属查询和平台接管原语。管理协议 v2（`v2::VERSION == 5`）支持 `Query::RunningProcesses` 查询，可执行路径和 PID 来自收到查询的 Agent。搜索先过滤再截取最多 128 项，响应的 `truncated` 表示还有匹配项。

现有 `process_path`、`process_name` 继续用于已经进入核心的连接。系统接管需要显式安装接管策略。由系统 DNS 服务代发的请求归属于该服务。Windows 的绑定保存在各代理实例的配置中，Agent 提供远端进程列表和配置编辑，TUI 可选择或编辑进程路径。实例启动时安装该实例的系统策略。

## Linux

在可使用 root 的隔离 Linux VM 内运行以下命令。需要 cgroup v2、内核 BTF、支持 `bpf_loop` 和 socket storage 的 eBPF 内核、nftables 的 socket/TPROXY 支持，以及 clang、libbpf 开发头文件、iproute2、util-linux、Python 3 和 Rust。

```sh
python3 scripts/process_capture_linux_regression.py
```

脚本以普通用户构建真实核心和 CO-RE 对象，只对独立网络命名空间内的原生测试调用 sudo。可用 `--bpf-cflags=-I/path/to/include` 指定已安装的 libbpf 头文件位置。

测试把两个不同路径下名为 `client` 的程序放入同一测试 cgroup。IPv4/IPv6 回显验证 TCP、connected UDP 和一个 socket 向多个目的地发送 UDP 时的原始地址和回包。第二个网络命名空间通过两对 veth 接入，以服务端看到的源地址区分出口。测试覆盖切换为 BLOCK、保持已有 socket、网卡断开和核心退出。

`Capture::attach` 在四个 hook 全部加载成功后返回，释放句柄会移除其链接。`Capture::set` 接收规范绝对路径，可以先登记尚未创建的文件。路径身份包括可见根文件系统的设备号和根目录 inode。共享主机根的 private mount namespace 同样参与匹配。通过 `exclude_forwarders` 登记专用子 cgroup 后，放在其中的核心及其转发 worker 可正常拨号。非零 mark 对应调用者已准备好的透明监听器、策略路由和缺少监听器时的丢弃规则。测试脚本负责搭建这些设施。

## macOS

最低目标系统为 macOS 15。先构建宿主和 Network Extension。

```sh
python3 scripts/build_process_routing_macos.py --output target/capture/AstraProcessRouting.app
cargo build -p astra-core
python3 scripts/process_capture_channel_regression.py --bin-dir target/aarch64-apple-darwin/debug
```

最后一项在用户态用扩展实际使用的 Swift 通道连接 Rust 核心，使用项目的测试用 Xray 验证代理组选路。Intel Mac 的核心目录为 `target/x86_64-apple-darwin/debug`。Xray 测试依赖由 `scripts/install_test_servers.py` 提供。

系统测试需要 macOS 测试团队为宿主和扩展分别提供 provisioning profile。宿主需要系统扩展安装权限，两者需要 Network Extension 权限以及相匹配的应用组。构建器从扩展到宿主依次签名并执行 `codesign --verify --strict`。以下变量对应测试团队已配置的本地资源。

```sh
python3 scripts/build_process_routing_macos.py \
  --output target/signed/AstraProcessRouting.app --bundle-id "$ASTRA_TEST_BUNDLE" \
  --team "$ASTRA_TEST_TEAM" --sign "$ASTRA_TEST_IDENTITY" \
  --host-profile "$ASTRA_HOST_PROFILE" --extension-profile "$ASTRA_EXTENSION_PROFILE"
```

将已签名的测试宿主安装到 `/Applications` 后运行其 `Contents/MacOS/AstraProcessRouting activate` 并在系统设置中批准。为原生验收准备两个端口，同时提供 IPv4/IPv6 的 TCP、UDP 回显。使用独立的测试 bundle ID，其下应无现存代理配置。

```sh
python3 scripts/process_capture_macos_regression.py \
  --host /Applications/AstraProcessRouting.app/Contents/MacOS/AstraProcessRouting \
  --core target/aarch64-apple-darwin/debug/astra-core \
  --ipv4 "$ECHO_V4" --ipv6 "$ECHO_V6" --ports 31441 31442
```

宿主的 `apply policy.json` 接受完整策略列表，以扩展确认作为成功条件。各实例的核心可以通过设置 `ASTRA_PROCESS_INGRESS` 在私有目录创建数据 socket。示例中的 `socket` 需要与相应实例一致。

```json
[
  {"path":"/Applications/Example.app/Contents/MacOS/Example","socket":"/private/var/run/astra/example.sock","egress":{"kind":"interface","name":"en1"}}
]
```

其他出口形式为 `{"kind":"direct"}`、`{"kind":"proxy","tag":"节点或组名"}` 和 `{"kind":"block"}`。`clear` 停用并删除该宿主的透明代理配置，`remove` 还会请求卸载扩展。原生验收脚本结束时执行 `clear`。

## Windows

在目标 Agent 的核心实例中打开「分应用代理」，可以在 TUI 中搜索主机进程或手动输入完整路径。路径采用目标 Windows 主机的本地盘符绝对路径。同名程序放在不同目录可以选择不同出口。仅使用分应用绑定的配置可以独立运行，最小示例如下。

~~~toml
[process_bindings.'C:\Apps\Browser\browser.exe']
kind = "proxy"
tag = "work"

[process_bindings.'D:\Tools\sync.exe']
kind = "interface"
name = "Ethernet"

[proxy_groups.work]
members = ["edge"]

[[outbounds]]
kind = "socks5"
tag = "edge"
server = "127.0.0.1:1080"
~~~

出口还可选 direct 和 block。在本机安装并启动 AstraRoute 后启动该实例，或使用实例的自动启动设置。运行时需要管理员权限，无人值守启动沿用现有 Windows 权限服务。两个实例争用同一应用时后启动的实例会报错。修改已绑定路径的转发出口可以热重载，新建流使用新出口。新增、删除路径或切换阻断与转发时，先停止实例、保存配置再启动。

- **TCP** 在双栈回环监听器上读取 WFP 提供的原始目的地址、端口、IPv6 作用域和源 PID，按该路径的绑定选择出口。在新建出站 TCP socket 连接前写入 WFP 重定向记录。
- **UDP** 在 ALE 层按应用标识关联新流，在数据报层接收选中流的出站数据。启用策略前已经建立的会话需要重新连接。核心按绑定打开 UDP 会话。驱动仅接受该核心持有的活动流的回包，按原对端地址、端口及接口送回应用。使用代理节点时出口必须支持 UDP。[Microsoft WFP 的 UDP 层顺序](https://learn.microsoft.com/en-us/windows/win32/fwp/udp-packet-flows)
- **阻断** 使用系统 WFP 的双栈 TCP/UDP 过滤器，无需安装 AstraRoute。绑定由运行该配置的核心持有，核心停止或退出时 WFP 释放动态策略。若开启自动启动，下次启动会重新安装。

驱动工程位于 `crates/astra-platform/native/windows`，面向 Windows 10 2004 及以后版本的 x64。在安装了匹配版本 Visual Studio、SDK 和 WDK 的开发命令行构建。

```powershell
$build = Join-Path $PWD 'target\AstraRoute'
msbuild crates\astra-platform\native\windows\AstraRoute.vcxproj /p:Configuration=Release /p:Platform=x64 "/p:OutDir=$build/"
```

本次构建使用 x64 MSBuild。若使用 Visual Studio 18 搭配仅提供 `Microsoft.DriverKit.Build.Tasks.17.0.dll` 的 WDK 10.0.26100，给上述命令附加 `/p:VisualStudioVersion=17.0`。

在仓库根目录可生成用于测试场景的 attestation 提交包。打包器运行 WDK 的 INF、Universal API 和符号匹配检查，把 INF、SYS、CAT 和 PDB 放在 CAB 的同一子目录，再解包逐一核对内容。输出路径须为新文件。组织使用已关联的证书签署 CAB 后，可通过 Partner Center 提交。[Microsoft 测试场景 attestation 签名说明](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/code-signing-attestation)

```powershell
python scripts/package_windows_driver.py --build-dir target/AstraRoute --output target/AstraRoute/AstraRoute-x64-attestation-unsigned.cab
```

正式发布使用组织的 Windows Hardware Developer Program 帐户。在目标 Windows 版本完成适用的 HLK 测试，用关联的签名证书签署 HLK 提交包，通过 Hardware Dashboard 提交认证。安装前，在返回的 Microsoft 签名包中验证 SYS 和 INF 都属于该签名目录。[Microsoft 硬件认证提交流程](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/hardware-submission-create)

```powershell
signtool verify /kp /c AstraRoute.cat AstraRoute.sys
signtool verify /kp /c AstraRoute.cat AstraRoute.inf
.\manage-driver.ps1 -PackageDirectory C:\Astra\signed-driver
```

以管理员身份在原生 Windows 运行以下回归。测试只拦截临时目录里的程序副本。

```powershell
cargo test --locked -p astra-platform --lib -- --ignored --exact process_routing::windows::tests::native_block_lease --nocapture
cargo test --locked -p astra-platform --lib -- --ignored --exact process_routing::windows::tests::native_tcp_redirect --nocapture
```

正式核心的端到端回归还需要 Python、aioquic、OpenSSL 和 rustc。脚本使用两个同名可执行文件和两个回环 SOCKS 出口，核对双栈 TCP、connected UDP、多目标 sendto、回包来源和热重载后的出口。QUIC 用独立的程序路径，通过选定的 SOCKS 出口完成 TLS 握手和 64 KiB 回传。

~~~powershell
python scripts/process_capture_windows_regression.py --bin-dir target/x86_64-pc-windows-msvc/debug --output-dir target/wfp-native-run
~~~

2026-11-19 在 Windows x64 使用 WDK 10.0.26100 构建了 SYS、INF 和 CAT，Inf2Cat 的可签名性检查为零错误、零警告。InfVerif 的 WHQL 规则检查、Universal DDI 检查和 SYS/PDB 匹配检查均通过，测试提交 CAB 的解包校验通过。CAB 和目录文件均未签名。

同日在 Windows 上运行分应用用户态回归。IPv4 和 IPv6 的 TCP 连接分别经直连、指定回环网卡、指定 SOCKS 节点和代理组传输。每条路径都在出站 socket 连接前执行一次重定向记录设置回调，代理收到原目标，客户端半关闭后仍收到完整响应。回调返回错误时直连和代理组均未建立出站连接。UDP 经指定代理组回传空包与二进制数据，并完成真实 QUIC 握手和 64 KiB 双向回传。TCP 回调与 UDP 通道在这些测试中替代驱动接口。

2026-11-19，在 Windows 11 x64（10.0.26340）的管理员会话通过了 `native_block_lease`。IPv4 与 IPv6 上，已绑定程序的 TCP 建连返回拒绝访问，两个 UDP 接收端均未收到该程序的 connected UDP 或 sendto 数据。同名未绑定程序能正常通信，释放策略后原程序恢复通信。验收以接收端观察的数据为准，因为 Winsock 的 UDP 发送调用可以先返回成功。TCP 重定向和 UDP 截获回注的内核测试仍需要已签名的 AstraRoute。

卸载前关闭使用该驱动的接管会话，从 `pnputil /enum-drivers` 确认其发布名称。例如 `.\manage-driver.ps1 -RemovePublishedInf oem42.inf`，脚本会核对原始 INF 文件名和提供商，并通过 Windows 的 primitive driver API 卸载该包。[Microsoft primitive driver 安装接口](https://learn.microsoft.com/en-us/windows-hardware/drivers/develop/creating-a-primitive-driver)
