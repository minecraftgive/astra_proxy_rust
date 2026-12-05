# 出口网卡检测与切换

## 全局 `[egress]` 配置

出口网卡与网关配置统一放在顶层 `[egress]` 表中，作用于所有代理模式（TUN、系统代理、显式 SOCKS5/HTTP、TPROXY/REDIRECT），不再写入 `[tun]`。`[tun]` 中不再支持 `interface`、`auto_interface`、`auto_gateway`、`gateway`、`gateway6`。

```toml
[egress]
interface = "auto" # "auto" | "system" | "<NIC>"
gateway = "auto"   # "auto" | "none" | "<IPv4>"
gateway6 = "auto"  # "auto" | "none" | "<IPv6>"
```

- `interface`：
  - `"auto"`（默认）：在所有模式下自动探测物理默认出口网卡，避免 TUN 自环；`DIRECT` 流量保留子网感知路由（见下文）。
  - `"system"`：未启用 TUN 时跟随操作系统默认路由（不额外绑定物理网卡）；启用 TUN 时仍自动探测物理网卡以避免回环。
  - `"<NIC>"`：手动固定具体物理或虚拟网卡，例如 `"en0"`、`"eth0"`、Windows 适配器别名/索引（如 `"Ethernet"`），或 macOS Hardware Port 友好名称（如 `"Wi-Fi"`）。
- `gateway` / `gateway6`：
  - `"auto"`（默认）：从所选或探测到的出口网卡自动读取 IPv4 / IPv6 默认网关。
  - `"none"`：无网关（On-Link 直连链路）。
  - `"<IPv4>"` / `"<IPv6>"`：静态指定网关地址（Windows 上 IPv6 链路本地网关的 scope 根据物理 `interface` 自动推断）。

在 TUI 与 macOS 客户端的配置编辑器中，顶层「出口与网卡（`egress`）」区块支持从刷新后的本机网卡列表选择：包含 `自动识别（推荐 · 当前: ...）`、`跟随系统路由` 与各物理/虚拟网卡（排除回环与当前 TUN 自身接口），网关字段同样提供 `自动识别`、`无网关（On-Link）` 与当前检测到的网关快捷选项及自定义输入。

### macOS 硬件端口友好名称

在 macOS 上，`interface` 支持直接填写系统网络设置中的 Hardware Port 友好名称（例如 `"Wi-Fi"`、`"Thunderbolt Bridge"`），也支持内核接口名（例如 `"en0"`）。Astra 通过 `/usr/sbin/networksetup -listallhardwareports` 将友好名称解析为底层设备名用于 socket 绑定与路由操作，并在运行时遥测（`telemetry.egress.friendly_name`）及 TUI/GUI 列表中展示如 `Wi-Fi (en0)` 的友好标签。

### 自动检测与手动示例

自动模式（全部省略或显式写 `"auto"`）每两秒检查物理默认出口，连续两次观察到相同变化后重新准备出口。Windows 选择工作中的硬件网卡，排除 TUN/虚拟网卡，按默认路由与接口 metric 之和选择；优先 IPv4 默认出口，IPv6-only 网络可选择 IPv6 默认出口。Linux 依据 `ip -j route show default` 与底层硬件设备判断，macOS 从 IPv4/IPv6 路由表中选择有效的默认物理出口。

手动固定 Wi-Fi，但自动跟随它的 DHCP 网关：

```toml
[egress]
interface = "Wi-Fi" # macOS 支持 Hardware Port 友好名或 en0；Windows 支持适配器别名或索引
gateway = "auto"
gateway6 = "auto"
```

完全手动设置出口和静态网关：

```toml
[egress]
interface = "Wi-Fi"
gateway = "192.168.1.1" # 替换为该网卡实际网关，或设为 "none"
gateway6 = "fe80::1"    # 或设为 "none"
```

### 旧配置迁移（`astra-convert`）

加载包含旧 `[tun]` 出口字段（`auto_interface`、`interface`、`auto_gateway`、`gateway`、`gateway6`）的配置时，`astra-core` 会调用同目录的 `astra-convert` 进行内存迁移，保留原文件不变：

- `tun.auto_interface = true` 会移除旧记录的网卡名，迁移为自动选择（`auto`）；`auto_interface = false` 时保留手动填写的 `interface`。
- `tun.auto_gateway = true` 迁移为自动网关；`auto_gateway = false` 时保留 `gateway` / `gateway6`（若未填写任何静态网关，则迁移为 `gateway = "none"`）。
- 所有旧出口键从 `[tun]` 中移除（即使 `[tun]` 变为空表也会保留 `[tun]` 节以维持 TUN 启用配置）。

也可手动通过标准输入/输出将旧配置就地转换为新版格式：

```sh
astra-convert migrate-config --kind core --stdin < old-core.toml > migrated-core.toml
```

自动检测不依赖 `watch_config`。网络临时断开或新出口准备失败时保留当前配置并继续重试，相同错误不会每两秒重复刷屏。成功切换后关闭旧出口上的 TCP/UDP 会话，让应用重连；已建立的 TCP 连接不能透明迁移到另一网卡。

## 子网感知 `DIRECT` 路由

当流量命中 `DIRECT` 规则时，Astra 根据是否显式固定网卡决定绑定策略：

- **显式固定网卡**（`[egress].interface` 指定具体网卡，或命中的代理组显式配置了非 `auto`/`system` 网卡）：所有非回环 `DIRECT` 流量统一绑定到该固定网卡。
- **自动 / 系统模式**（`[egress].interface = "auto"` 或 `"system"`，且代理组未显式固定具体网卡）：
  1. 回环地址（`127.0.0.0/8`、`::1`）保持不绑定。
  2. 首先按最长前缀匹配查询内核路由表快照中的**非接管直连子网路由**（排除 Astra 自身 TUN 与接管默认路由的虚拟隧道，保留局域网子网以及如 Tailscale 等带 `IFSCOPE` / 未接管默认路由的旁路 VPN 子网接口）。
  3. 未命中更具体子网路由的公网 `DIRECT` 流量，回退到 `[egress]` 解析出的主物理出口网卡（在 `system` 且未开启 TUN 时则交由操作系统默认路由决定）。

这样在开启全局 TUN（`routes = ["0.0.0.0/1", "128.0.0.0/1"]`）或全局 `[egress] interface = "auto"` 时，访问局域网设备或其他分段 VPN 子网仍可直连可达，无需手工为代理组配置 `interface = "en0"` 作为绕过手段。

## NetTools 自动出口诊断

在 NetTools（TUI/GUI 网络诊断与路径检查）中选择代理组或 `DIRECT`（`outbound:<TAG>`）时，不再要求 `[egress]` 或代理组必须静态写死网卡名：

- 当目标路径解析到 `auto`（或 TUN 开启时的 `system`）时，管理器会优先读取运行中核心的 `runtime.telemetry.egress` 快照，以核心实际生效的物理网卡（来源记为 `runtime.egress.interface`）执行绑定探测。
- 在核心未运行时的离线探测场景下，会直接采样当前默认的已连接物理适配器作为探测出口。
- 当配置明确了核心运行中或已开启 TUN 却缺少有效的 `telemetry.egress` 时，诊断会明确报错而不会静默回退到可能形成回环的系统路由。

## 每个代理组绑定不同网卡

代理组也有“出口网卡”选项（`interface`）。可分别选择具体物理网卡、macOS 友好端口名、VPN 虚拟网卡，或设为 `"auto"`（主物理网卡）/ `"system"`（跟随系统路由）。留空（省略）表示沿用外层组或全局 `[egress]` 的设定。

```toml
[proxy_groups.wifi]
members = ["node-a"]
interface = "Wi-Fi"

[proxy_groups.wired]
members = ["node-a"]
interface = "Ethernet"
```

同一个节点可以在不同组中使用不同网卡。TCP、UDP 及组测速均按组绑定；复用连接和 QUIC 会话按网卡隔离。嵌套组采用选择路径上第一个明确设置的网卡，即外层明确绑定优先；外层未绑定时可使用子组绑定。组内显式固定具体网卡时，组内 `DIRECT` 也会绑定该网卡；若组设置为 `auto`/`system` 或留空继承，则 `DIRECT` 保留子网感知路由。所选网卡不存在或无法绑定时连接失败，不自动回退到其他网卡；配置中的网卡名称应与本机列表一致。

更换组的网卡并保存、重载后，新连接使用新网卡。已有连接保留原出口；开启组的“成员或模式变更时断开”选项后，网卡变更也会关闭该组旧连接。

## Windows 路由所有权

修复了接口切换时报“prefix ... already exists on interface ...”的情况：旧配置的路由还活着，
此前被统一当作外部路由拒绝。现在每条本进程创建的 Windows 路由持有共享租约，比较完整的
前缀、接口索引、下一跳/IPv6 scope、metric 和协议来识别所有权。

切换可先创建新出口的绕行路由，提交后释放旧会话及其租约。Ethernet → Wi-Fi → Ethernet
可复用尚存的同一条路由，最后一份租约释放时才删除。准备失败仅回收候选的新资源。
其他进程创建的路由、外部修改的路由仍会拒绝，不清除或接管它们。

第一次使用修复版时先正常停止旧版实例，再启动新版，以便旧版释放其路由。
旧进程异常退出遗留的路由、其他代理实例的路由不自动认领；报错会区分“不属于本实例或已被外部修改”。

## 缓存与平台

检测结果写到独立运行目录的 `~/.astra/runtime/egress/<源路径摘要>.cache`（可通过 `ASTRA_RUNTIME_DIR` 自定义根目录），临时文件写完并同步后原子替换。
缓存只包含接口和网关，不包含订阅或认证信息；它是诊断快照，不用于认领路由或在断网时
强行采用过期网关。自动模式不再把检测结果补写成配置里的手动 interface。

检测策略在共享层，网卡和路由 API 在平台适配层。Windows 使用 IP Helper，Linux 根据
iproute2 的默认路由和底层物理设备识别以太网、VLAN、桥接和绑定接口，macOS 从 IPv4/IPv6 路由表中选择有效的默认出口；当前自动/手动切换的
完整路由租约修复及发布验证针对 Windows。Linux/macOS 的同前缀路由迁移仍依赖各自的
路由命令语义，不应把 Windows 的验证结果视为其他系统的验收。

## 验证

使用模拟路由表验证已持有的 /32 和 IPv6 /128、跨接口共存、外部下一跳/metric 修改及
外部同前缀路由拒绝；测试不会添加系统路由。回归还覆盖检测防抖、自动/手动选择、原配置
不被缓存覆盖、原子缓存更新，以及旧 TCP 会话结束后同一监听器接受新会话。
