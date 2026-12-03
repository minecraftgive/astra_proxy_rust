# 系统级进程出口的原生验证

`astra_platform::process_routing` 在 Windows、Linux 和 macOS 上均可枚举本机进程。对于已经进入核心的连接，Windows 和 Linux 还可查询本机 TCP/UDP 连接的归属，供 `process_name` 和 `process_path` 路由规则匹配。macOS 上的实际流量会跳过这些规则，加载含此类规则的规则表时会提示警告。

**实例配置 `process_bindings`（仅 Windows）** 按可执行文件绝对路径接管应用流量。Windows 核心启动时通过 netfilter2 安装绑定策略。Linux 和 macOS 在检查、启动或热重载时跳过这些绑定，并在警告中列出 `process_bindings`。配置仍需至少一个当前平台可用的入站。Linux 的 eBPF 和 macOS 的 Network Extension 使用各自的策略入口，见下文。由系统 DNS 服务代发的请求归属于该服务。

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

在 TUI 的核心实例配置编辑器中打开「分应用代理（仅 Windows）」，选择「添加应用绑定」，输入可执行文件的本地盘符绝对路径。同名程序放在不同目录可以选择不同出口。仅使用分应用绑定的配置可以独立运行，最小示例如下。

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

出口还可选 `direct` 和 `block`。修改已绑定路径的转发出口可以热重载，新建连接使用新的出口。新增、删除路径或在阻断与转发之间切换时，停止实例、保存配置再启动。启用策略后让选定应用重新连接。

**UDP 回环限制。** 在 Windows 11（内部版本 29712）和 WFP 驱动 1.7.3.0 上，以 `127.0.0.1` 或 `::1` 为原始目标的 UDP 流量可以送到出口，但向应用注入的回包会超时。这个限制指的是应用访问的目的地址。Astra 的 SOCKS5 上游仍可监听在本机回环地址。仅需要本机应用间 UDP 通信时，可使用本机网卡的单播地址。

### 准备 netfilter2

Windows x64 的分应用绑定通过 NetFilter SDK 的 `nfapi.dll` 连接服务名为 `netfilter2` 的驱动。Astra 按完整可执行文件路径匹配应用。TCP 回调保留原目标和 PID，将连接送到该绑定的回环监听端口。UDP 回调按端点接收数据报，核心按绑定转发，再通过驱动把回包送回同一端点。选择 `block` 的路径也使用同一驱动。

准备兼容的 x64 C API 版本 `nfapi.dll` 和已签名的 x64 WFP 驱动。SDK 二进制由部署方提供。使用 Netch 源码树中的对应版本时，DLL 在 `Redirector\static\nfapi.dll`，驱动在 `Storage\nfdriver.sys`。构建 Astra 本身只需要常规 Windows Rust 构建环境。分发 SDK 文件时请参考供应商条款。[NetFilter SDK 许可协议](https://www.netfiltersdk.com/license.html)

在仓库根目录运行以下命令。将 `$sdkDll`、`$sdkDriver` 替换为实际文件路径，`$bin` 指向包含 `astra-core.exe` 的目录。

~~~powershell
$bin = 'target\x86_64-pc-windows-msvc\debug'
$sdkDll = 'C:\SDK\nfapi.dll'
$sdkDriver = 'C:\SDK\netfilter2.sys'
python scripts/setup_netfilter.py --dll $sdkDll --bin-dir $bin
sc.exe query netfilter2
~~~

如果服务已存在，核对 DLL 与已安装驱动的兼容性。已停止的服务可在管理员终端用 `sc.exe start netfilter2` 启动。如果服务尚未安装，在管理员终端使用 64 位 Python 执行一次以下命令。脚本将驱动复制到系统驱动目录并调用 SDK 注册和启动服务。已安装服务由原安装程序管理。[驱动安装说明](https://netfiltersdk.com/help/nfsdk_wfp/installation.html)

~~~powershell
python scripts/setup_netfilter.py --dll $sdkDll --bin-dir $bin --install-driver $sdkDriver
~~~

每个名为 `netfilter2` 的驱动同一时间只接受一个捕获客户端。请把需要同时生效的绑定放在同一个 Astra 实例中。使用同名驱动的 Netch 或另一个 Astra 实例正在捕获时，先停止其代理会话，再启动当前实例。停止实例会释放捕获会话。驱动运行且当前账户有访问权限时，仅启用分应用绑定的实例可在普通用户会话中启动。若同一实例还启用 TUN 并通过 Astra 权限服务启动，先将 `nfapi.dll` 放在核心旁，再安装或重新安装 Astra 权限服务，以更新其受保护的副本。[NetFilter SDK 客户端说明](https://www.netfiltersdk.com/help/nfsdk_wfp/using_api.html)

### 原生 Windows 验证

驱动启动并空闲后，在能够访问该驱动的 Windows 会话中顺序执行。测试进程从测试可执行文件所在的目录加载 DLL，以下命令从 Cargo 的构建输出取得该目录。

~~~powershell
cargo build --locked -p astra-core
$testExe = cargo test --locked -p astra-platform --lib --no-run --message-format=json |
    ForEach-Object { $_ | ConvertFrom-Json } |
    Where-Object { $_.reason -eq 'compiler-artifact' -and $_.profile.test -and $_.target.name -eq 'astra_platform' } |
    Select-Object -ExpandProperty executable
python scripts/setup_netfilter.py --dll $sdkDll --bin-dir (Split-Path $testExe)
cargo test --locked -p astra-platform --lib -- --ignored --exact process_routing::windows::tests::native_netfilter_block --nocapture
cargo test --locked -p astra-platform --lib -- --ignored --exact process_routing::windows::tests::native_netfilter_tcp_redirect --nocapture
cargo test --locked -p astra-platform --lib -- --ignored --exact process_routing::windows::tests::native_netfilter_udp_reply --nocapture
~~~

正式核心的端到端回归还需要 Python、aioquic、OpenSSL 和 rustc。在已运行且空闲的驱动上，选择本机一块网卡的非回环地址进行验证。下面的示例中将 `Wi-Fi` 改为实际接口名。两个 SOCKS 出口和目标地址都在本机。测试覆盖双栈 TCP、connected UDP、多目标 sendto、回包来源、同名程序区分、热重载后的出口和驱动占用冲突，并对每个地址族执行 QUIC 握手及 64 KiB 回传。

~~~powershell
$adapterName = 'Wi-Fi'
$ipv4 = Get-NetIPAddress -InterfaceAlias $adapterName -AddressFamily IPv4 -AddressState Preferred |
    Select-Object -First 1 -ExpandProperty IPAddress
$ipv6 = Get-NetIPAddress -InterfaceAlias $adapterName -AddressFamily IPv6 -AddressState Preferred |
    Where-Object { -not ([ipaddress]$_.IPAddress).IsIPv6LinkLocal } |
    Select-Object -First 1 -ExpandProperty IPAddress
foreach ($selector in 'alias','index') {
    $reportDir = Join-Path 'target' ("netfilter-{0}-{1}" -f $selector, [guid]::NewGuid())
    python scripts/process_capture_windows_regression.py --bin-dir $bin --output-dir $reportDir --ipv4 $ipv4 --ipv6 $ipv6 --interface-selector $selector
    if ($LASTEXITCODE) { break }
}
~~~

`--interface-selector alias` 和 `index` 分别验证按名称和按索引选择同一出口网卡。只有本机 IPv4 时省略 `--ipv6 $ipv6`。省略两个地址参数会选择 `127.0.0.1` 与 `::1`，可单独定位回环问题。实测当前驱动能向本机网卡的非回环地址回注 UDP，回环目标的 UDP 回包未交付给应用。每次运行的结果在新输出目录的 `result.json` 中。
