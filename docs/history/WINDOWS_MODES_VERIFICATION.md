# Windows 系统代理与 TUN 验证

2026-10-19，Windows AMD64、Rust MSVC 原生开发构建。本记录针对客户端 `astra-proxy`；服务端没有系统代理/TUN 接管功能，也不参与修改本机网络设置。

## 系统代理

以下 7 项本机集成检查通过：

- 读取真实 WinINet LAN 设置并接管 HTTP/HTTPS，保存原始代理、PAC、绕过列表和标志。
- Windows WinINet PRECONFIG 请求实际读取系统代理，通过测试上游回传 HTTP 64 KiB。
- 同样通过系统代理完成 HTTPS CONNECT 与 TLS 内 64 KiB 回传。仅测试请求接受临时自签证书，不改变系统证书信任或客户端证书校验设置。
- 单独验证 CONNECT 隧道；第二实例拒绝争抢接管权。
- 热重载关闭系统代理时恢复原设置，再开启时重新接管。
- 正常退出后原代理/PAC/绕过/标志逐项相等，恢复文件删除。
- 强制结束进程后保留恢复文件，执行恢复命令后设置逐项还原。

测试使用保留的 `.invalid` 域名与只连接回环目标的测试上游，确认请求确实经过 Astra，无需外部站点。

## TUN

通过管理员进程加载官方 Wintun，创建独立测试设备。仅接管两个专用测试地址的主机路由，不改默认路由：`198.19.253.2/32`、`fd00:198:19:253::2/128`。

- 实际创建设备及配置 IPv4/IPv6 地址、MTU、两条拥有明确归属的路由。
- IPv4 与 IPv6 原生 TCP 各回传 1、4096、65536、1048576 字节，并验证上传半关闭后的 EOF。
- IPv4 与 IPv6 原生 UDP 各回传 0、1、64、1200 字节，验证源地址、源端口与内容。
- 同设备热重载保留两条路由，重载后继续成功转发。
- 停止后测试设备消失、两条测试路由均删除。

首轮实际设备测试发现 UDP 回包被重新送入协议栈，造成回包超时。已改为将完整 UDP 回包直接写到 TUN 设备；修复后上述双栈测试全部通过。另有 3 项 TUN 协议栈/封包单元测试通过，既有 Windows IPC、SOCKS/HTTP、UDP、重载回滚回归通过。

上述历史记录覆盖专用地址转发。全局路由、DNS、切网、分片与持续负载的验收入口见下文。

## 复现

同名 Wintun 复用已通过独立管理员测试（`scripts/windows_tun_reuse_regression.py`）：外部先创建空闲网卡，Astra 按名称绑定后接口索引不变，IPv4/IPv6 地址按配置生效，同设备重载成功；另一个实例争用该设备时在设置地址/MTU 前失败，原地址与 MTU 保持不变。Astra 停止后释放会话，外部仍可开启会话，网卡保留至其创建者关闭句柄。该测试不添加接管路由。

系统代理在普通当前用户终端运行：

```powershell
python scripts/windows_modes_regression.py --mode system-proxy --output-dir .test-tools/windows-system-proxy
```

TUN 在管理员终端运行，`--interface` 填实际物理出口的接口索引（用 `Get-NetAdapter` 查询），不要填 TUN 接口：

```powershell
python scripts/windows_modes_regression.py --mode tun --interface 27 --output-dir .test-tools/windows-tun
```

默认程序目录为 `target/debug`，可用 `--bin-dir` 更改。系统代理 HTTPS 测试可用 `--test-cert-dir` 指定已有临时证书；未提供时借助 `astra-server-core --generate-cert` 离线生成临时证书，该命令只生成文件，不启动服务端或外部协议核心。结果分别写入输出目录的 `result.json`，运行日志留在同目录。脚本在退出路径停止所属进程、恢复代理；TUN 正常退出删除所属设备与路由。

## 分发包再次验证

2026-10-19 在 Windows 11（10.0.26340）解压最新客户端包，并直接运行包内 `client/astra-proxy.exe`，重新完成系统代理 7 项和 Wintun 5 项检查。使用已有临时证书，未复制或运行服务端程序。

- 压缩包：`astra-client-0.1.0-preview-windows-AMD64.tar.gz`。
- 包 SHA-256：`9bde516790b8dc06fd856d332630e899fffab21aab7f7681b790e8357cbb2aa2`。
- 已测程序 SHA-256：`ddaa3e0f127c2229870741326dabf8199bb80ced1e3f2f2be2c744ec17f064b6`，两类报告一致。
- 新增检查：TUN 热重载前已建立的 TCP 连接继续传输；错误 MTU 配置重载被拒绝，旧连接继续传输。
- 完成后没有测试设备或测试路由残留；系统代理逐项恢复到测试前状态，原先运行的 TUI 与代理进程保持运行。
- 精简包文件集合与解压运行回归再次通过；运行报告位于 `.test-tools/windows-package-validation/system-proxy/result.json`、`tun/result.json` 和 `archive-result.json`。

## 全局路由、DNS 与切网验收

在具有真实物理默认出口的 Windows 测试机上，以管理员身份运行。脚本会临时接管双栈默认路由并启用系统 DNS。每次使用新的输出目录。切网用例需要两个物理出口，按终端提示切换并恢复原网络。

~~~powershell
$bin = "target/x86_64-pc-windows-msvc/debug"
python scripts/windows_global_tun_regression.py --case stop --bin-dir $bin --wintun "$bin/wintun.dll" --output-dir target/global-stop
python scripts/windows_global_tun_regression.py --case kill --bin-dir $bin --wintun "$bin/wintun.dll" --output-dir target/global-kill
python scripts/windows_global_tun_regression.py --case switch --bin-dir $bin --wintun "$bin/wintun.dll" --output-dir target/global-switch
python scripts/windows_modes_regression.py --mode tun --interface 27 --bin-dir $bin --soak-seconds 1800 --output-dir target/tun-soak
~~~

全局脚本用系统解析器查询本次生成的域名，检查返回的 Fake IP，再通过该 IP 发起 TCP 连接。规则默认阻断，仅放行测试域名到指定代理组。选中组的 SOCKS 服务必须收到原始域名并回传完整负载。切网时还核对核心检测到的新出口。启用接管前，脚本将原始网络设置写入输出目录的 `before.json`。结束时按网卡核对 IPv4 和 IPv6 的有效 DNS、静态 DNS 设置、搜索后缀以及路由的下一跳、协议和度量值。强杀用例显式开启 experimental.network_recovery。

专用地址脚本使用 `192.0.2.231/32` 和 `fd00:198:19:253::2/128`，覆盖 1473、4096、32000 字节 UDP 回传及按地址族计时的持续负载。原 IPv4 测试地址与保留的 Fake IP 段重合，核心会拒绝没有域名映射的连接。双栈分片的内存回归已验证 1280 字节 MTU 下的乱序重组。

实机还暴露出本地 SOCKS 节点的 UDP 中继错误绑定到物理网卡，导致 Winsock 返回 10049。修复后回环中继走本地路由，外部中继继续绑定所选出口。在 MTU 1500 的 Wintun 网卡上，两种地址族均实测通过 0、1、64、1200、1473、4096、32000 字节 UDP 回传、对端地址及端口检查，以及 1、4096、65536、1048576 字节 TCP 回传及半关闭检查。

同机持续 1800 秒交替发送 IPv4 和 IPv6 UDP，每个地址族完成 1,566,449 次往返。每次核对序号、负载和回包对端。38 次抽样中核心工作集为 36.9–37.3 MiB。随后同一 TCP 连接在配置重载和无效 MTU 回滚后继续传输，正常停止后专用路由和测试网卡均已移除。本次负载测试核心 SHA-256 为 `57a0d05bbde151824888a25c2600eaf3187edc10a4d0b482d6153054f65abcdb`。

2026-11-19 在 Windows 11 x64（10.0.26340）使用 Ethernet 2 实测。修正管理员运行时状态目录和临时文件的所有者处理后，已在管理员会话验证对新目录和旧目录的重复写入。全局正常退出和强杀两个用例均通过，核心 SHA-256 为 `fc36d69b11752367fe4cad65e73866517e73c17b33457086eb7d2ced1b550a7a`。

- 两次启用双栈全局路由后，Windows 系统解析器为不同的测试域名返回了 `198.19.0.8` 和 `198.19.0.9`。核心用 Fake IP 找回原域名，指定代理组的 SOCKS 出口收到原域名，并各回传 4096 字节。
- 两次退出后，31 个网卡条目的 DNS 和搜索后缀、81 条路由均与各自的启动前快照相同。强杀时启用了 `experimental.network_recovery`，恢复助手留下 `recovered` 状态，待处理的恢复记录已清除。
- 本机仅有一个可用物理出口，本次未执行切网用例。
