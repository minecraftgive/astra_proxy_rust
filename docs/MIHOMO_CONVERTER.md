# Mihomo 配置转换工具

`astra-convert` 是独立的原生 Rust 命令行工具和 Rust library。CLI 对本地 mihomo YAML、stdin 和分享链接默认只提取节点并生成单份 `core.nodes.toml`（纯 `NodesConfig` 仅含 `[[outbounds]]`，不生成合成监听与规则文件）；指定 URL 或 `--subscribe` 绑定订阅时默认生成 `core.toml`（含 `[subscriptions.primary]` 与本地代理组）；显式添加 `--include-config` 时采用来源的代理组、规则、DNS 和监听配置，并输出三件套：`core.toml`（核心设置与 `proxy_groups`，不含内联 `[[outbounds]]`）、伴随的 `core.nodes.toml`（`[[outbounds]]`）与伴随的 `core.routing.toml`（规则与规则集）。另外提供 `astra-convert split-nodes` 将现有单文件中的内联 `[[outbounds]]` 拆分为独立的 `.nodes.toml`。运行时不需要 Python、mihomo 或代理核心；URL 输入和 HTTP proxy-provider 会在转换时下载，规则集由 `astra-core` 启动后加载并按 interval 更新，转换不会连接节点。只编译此工具也不需要代理协议库、CMake 或 libclang。

```sh
cargo build --release -p astra-convert
# 默认仅提取节点到 converted/core.nodes.toml：
target/<本机 Rust target>/release/astra-convert configs/mihomo-example.yaml -o converted
# 完整转换三件套（converted/core.toml + core.nodes.toml + core.routing.toml）：
target/<本机 Rust target>/release/astra-convert configs/mihomo-rulesets-example.yaml --include-config -o converted
# 指定代理组成员；多个代理组可重复 --select：
target/<本机 Rust target>/release/astra-convert your-mihomo.yaml --include-config -o your-config --select 'Proxy=节点名称'
# 只解析检查，不创建输出目录：
target/<本机 Rust target>/release/astra-convert your-mihomo.yaml --check
# 标准输入：
cat your-mihomo.yaml | target/<本机 Rust target>/release/astra-convert - -o converted-stdin
# 从现有 core.toml 拆分内联 [[outbounds]]（默认只输出到 stdout；加 --in-place 才修改原文件）：
target/<本机 Rust target>/release/astra-convert split-nodes core.toml
target/<本机 Rust target>/release/astra-convert split-nodes core.toml --output-nodes core.nodes.toml --in-place
# 合并旧双核配置为 converted/core.toml 与伴随 converted/core.routing.toml：
target/<本机 Rust target>/release/astra-convert merge-legacy <legacy-proxy.toml> <legacy-rule.toml> -o converted/core.toml
```

未指定 `-o/--output-dir` 时，输出文件写到输入 YAML 所在目录；输入为 `-`（stdin）或 URL 时写到当前工作目录。`--base-dir` 仅影响资源路径解析，不改变输出位置。已有输出文件不会覆盖，Unix 下新文件权限为 `0600`。

使用 `--include-config` 完整转换后，用 `astra-core` 检查实际协议参数，再启动：

```sh
target/<本机 Rust target>/release/astra-core --check converted/core.toml
target/<本机 Rust target>/release/astra-core converted/core.toml
```

转换器的 `--check` 只检查解析和映射，并输出跳过摘要；核心的 `--check` 进一步验证协议和加密参数。这些检查均不能证明节点在线、凭据有效或服务端互通。

完整转换中跳过节点、代理组、规则和规则集的提示附带输入 YAML 中条目的原始行号。CLI 以 `── 完整输入路径 ──` 作为分隔，只显示一次源文件路径；下面逐条显示 `提示: [第 42 行] 跳过节点 example: 不支持的协议 ssr`。行号从 1 开始，按原文计算，保留注释、空行、CRLF、行内列表及锚点引用的位置；多行字符串定位到内容起始行。独立条目使用别名时定位到引用行，整个列表通过合并/别名继承时定位到定义中的条目。默认节点提取和 provider 展开后的行号对应提取/展开后的 YAML。标准输入以 `── <stdin> ──` 分隔。`--include-config --strict` 的规则/规则集错误也带行号；TUI 导入使用同样的提示。

## 拆分内联节点（`split-nodes`）

`astra-convert split-nodes <core.toml> [--output-nodes <path>] [--in-place]` 用于将旧版单文件 `core.toml` 中的内联 `[[outbounds]]` 提取为独立的 `NodesConfig` 文件，保留原文件注释与排版：

- 默认非破坏性：只将提取出的 `[[outbounds]]` 写入标准输出，不修改 `<core.toml>`，也不写入磁盘文件。
- `--output-nodes <path>`：将提取的节点写入指定路径（已有文件不会覆盖，Unix 权限 `0600`）；未加 `--in-place` 时仍不改动 `<core.toml>`。
- `--in-place`：将提取的节点写入伴随 `<stem>.nodes.toml`（或 `--output-nodes` 指定路径，拒绝覆盖已有文件），并通过 `toml_edit` 保留注释与格式后原子移除 `<core.toml>` 中的内联 `[[outbounds]]`。

## 迁移原生 TOML

`astra-convert migrate-config --kind core --stdin` 从标准输入读取客户端配置，`--kind manager` 用于管理器部署配置。成功时，标准输出返回迁移后的 UTF-8 TOML；已有规范配置按原文返回。输入和输出上限均为 1 MiB。失败时进程返回非零状态，诊断写到标准错误。源文件由调用方管理。

```sh
astra-convert migrate-config --kind core --stdin < old-core.toml > migrated-core.toml
astra-convert migrate-config --kind manager --stdin < old-manager.toml > migrated-manager.toml
```

客户端迁移识别旧 `[subscription]` 以及旧 `[tun]` 出口字段（`auto_interface`、`interface`、`auto_gateway`、`gateway`、`gateway6`），并将其迁移至顶层 `[egress]`（`interface`、`gateway`、`gateway6`），同时保持 `[tun]` 整洁（即使 `[tun]` 中不再有其他键，也会保留空的 `[tun]` 表）：
- `tun.auto_interface = true` 时移除已记录的网卡名，回落到默认的 `[egress]` 自动探测；`auto_interface = false` 时将非空的 `tun.interface`（包括 `"Wi-Fi"` 等 macOS Hardware Port 友好名、`"en0"`、`"Ethernet"` 等）迁至 `egress.interface`。
- `tun.auto_gateway = true` 时省略静态网关以使用默认的自动探测；`auto_gateway = false` 时将 `tun.gateway` / `tun.gateway6` 迁至 `egress.gateway` / `egress.gateway6`（若未填写静态网关则生成 `gateway = "none"`）。
- 若所有迁移后的 `[egress]` 字段均为默认值 `"auto"`，则按规范化省略或仅保留必要的表结构。

管理器迁移识别旧的本地 Agent 部署声明（`role`、`[upstream]`、`[web]`）以及已停用的 `agent.name`、`limits.upload_bytes`。有冲突的订阅名称、错误的字段类型或仍启用的远程管理设置会导致迁移失败。

更早的双核心配置仍需用 `astra-convert merge-legacy` 显式指定代理文件和规则文件。

`astra-core` 加载规范配置时可以独立运行。加载或重载包含上述旧字段的客户端配置时，核心调用同目录的 `astra-convert`（Windows 为 `astra-convert.exe`）。迁移结果仅用于本次加载，源文件保留原文。转换器缺失或拒绝旧配置时，检查会报告失败；运行中的实例在重载失败后继续使用原配置。

## 转换范围

| Mihomo | Astra |
|---|---|
| `socks-port` | `socks5_listen` |
| `port` | `http_listen`，仅 HTTP CONNECT |
| `mixed-port` | `mixed_listen`（自动识别 SOCKS5 / HTTP） |
| `allow-lan`、`bind-address` | 决定 `socks5_listen` / `http_listen` / `mixed_listen` 的绑定 IP（默认 loopback，`allow-lan: true` 时按 `bind-address` 绑定 `0.0.0.0` 或指定 IP，不生成单独开关） |
| `ss` | native shadowsocks；SS plugin 不支持，跳过该节点 |
| `vmess` | native vmess；仅 alterId 0，支持 auto/aes-128-gcm/chacha20-poly1305 |
| `vless` | native vless；UUID、flow、encryption |
| `trojan` | native trojan，启用 TLS |
| `hysteria2` | native hysteria2；password、Salamander、证书 pin |
| `tuic` | native TUIC v5；UUID、password、UDP 模式、拥塞控制 |
| `socks5`、`http` | 对应上游；可选用户名/密码；上游 TLS 不支持，跳过该节点 |
| `tls`、`servername`/`sni` | TLS 和服务器名称 |
| `client-fingerprint` | TLS ClientHello fingerprint |
| `fingerprint` | 证书 SHA-256 pin；Hysteria2 使用 `pin_sha256`，普通 TLS 使用 `cert_pin_sha256`；TUIC 忽略 |
| `reality-opts` | public-key、short-id |
| `network` | tcp、ws、grpc、httpupgrade/http-upgrade、xhttp |
| `ws-opts`、`grpc-opts`、`xhttp-opts` | path、host、headers、grpc-service-name、mode 等已有字段 |
| `ws-opts.v2ray-http-upgrade` | http_upgrade |
| `smux` | VLESS/VMess 的 enabled、protocol |
| `DOMAIN`、`DOMAIN-SUFFIX`、`DOMAIN-KEYWORD` | domain_exact、domain_suffix、domain_keyword |
| `GEOSITE` | geosite（标准 geosite.dat，支持 @属性/@!属性） |
| `DOMAIN-REGEX` | domain_regex（Rust regex 支持的语法） |
| `GEOIP` | geoip（MMDB / geoip.dat，支持国家、LAN 和 telegram 等分类） |
| `PROCESS-NAME`、`PROCESS-PATH` | process_name、process_path |
| `RULE-SET`、`rule-providers` | 保留命名引用和 inline/file/http 规则集定义 |
| `IP-CIDR`、`IP-CIDR6` | ip_cidr；接受 no-resolve |
| `DST-PORT`、`NETWORK` | 单个目标端口、tcp/udp |
| `MATCH` | default_action；其后的规则不再转换 |
| `DIRECT`、`REJECT`、`REJECT-DROP` | direct、block；不保留 REJECT-DROP 的静默丢包差异 |

支持 YAML anchors 和合并键。数字形式的端口、密码和 short-id 按解析后的标量转换；带前导零的 short-id 等必须在源 YAML 中加引号。

`skip-cert-verify` 忽略且输出提示，Astra 仍验证证书。不转换 CA、客户端证书、ECH、自定义 ALPN 等未映射 TLS 项；这些节点可能需要手工调整。`authentication` 保留为用户名:密码列表，作用于 SOCKS5、HTTP CONNECT 和普通 HTTP 转发；`mixed-port` 对应原生混合端口（`mixed_listen`）。`allow-lan` 与 `bind-address` 共同决定监听绑定的 IP（不生成单独的静态开关），允许/拒绝来源网段与 `skip-auth-prefixes` 也会保留。

## 代理组和跳过策略

`select`、`url-test`、`fallback`、`load-balance` 保留为原生 `proxy_groups`，对应 `select`、`auto`、`fallback`、`load_balance`。fallback 按配置顺序选择健康成员；load_balance 在健康成员中按新流轮询，尚未实现 consistent-hashing 和 sticky-sessions。保留成员、有效的嵌套引用、url、interval、timeout、tolerance；`include-all-proxies`、`filter`、`exclude-filter` 映射为动态节点规则。`--select GROUP=MEMBER` 必须指定直接成员，并将该组改为手动选择此成员；不存在或不可转换的选择报错。原生组上限 128 个、总计 4096 个成员、嵌套最多 32 层，不允许循环。无法保留的组会带源行号提示；非轮询的 load-balance 策略不会保留原算法，请转换后确认组行为。链式 `relay` 组忽略。

转换结果始终定义 `PROXY` 组，源配置未定义同名组时，默认动态包含所有已转换节点。所有代理动作（包括 MATCH/默认代理动作及 RULE-SET 的代理动作）统一写成 `proxy:PROXY`；明确的 DIRECT、REJECT 保持原动作，规则顺序不变。保留下来的其他组可在 PROXY 的 members 中引用，或手动调整原生规则指向这些组。`--select` 修改对应保留组的选择；该组被 PROXY 引用时才参与统一代理路径。节点使用保留名称 PROXY 时转换报错，需先改名。

`mode: rule` 按源顺序转换规则；未知策略、不支持的规则、引用被跳过节点的规则会跳过。没有可用 `MATCH` 时默认 `block`。`mode: direct` 使用默认直连并忽略规则；`mode: global` 使用源配置中显式声明的 `GLOBAL` 组，无可用组时默认 `block`。

显式使用 `--include-config` 时，DNS/Fake-IP 常用字段可转换，支持范围见 [DNS](DNS.md)。没有对应实现的字段忽略，包括 sniffer、面板及控制 API。TUN、重定向、透明代理及自定义 listeners 也不自动映射：双方的路由和系统设置语义不同。没有可转换监听器时补充 `127.0.0.1:1080` SOCKS5 并提示。代理 provider 在转换阶段展开为节点；规则 provider 由 `astra-core` 在运行时加载。

跳过信息输出到标准错误；摘要不保证枚举每个未映射字段，首条提示说明其他字段被忽略。语法错误、顶层数组格式错误、重复名称、端口冲突、错误的 `--select` 会失败；单个节点缺少必要字段会跳过该节点。转换结果是功能子集，忽略规则及字段会改变源配置的路由行为，应检查摘要及输出后再使用。

源字段参考：[Mihomo TLS](https://wiki.metacubex.one/config/proxies/tls/)、[传输层](https://wiki.metacubex.one/config/proxies/transport/)、[TUIC](https://wiki.metacubex.one/config/proxies/tuic/)。

## 开发验证

```sh
cargo test -p astra-convert
```

测试覆盖节点和传输映射、规则顺序、未知项跳过、代理组循环/选择、YAML 合并、模式、认证监听限制、错误输入、文件权限及拒绝覆盖。

## GeoIP 与规则集

```sh
astra-convert mihomo.yaml --include-config -o converted --geoip-db /path/to/Country.mmdb --strict
```

`GEOIP` 支持 MMDB 和标准 V2Ray `geoip.dat`，按文件内容识别格式。MMDB 支持 GeoIP2/GeoLite2 国家记录、分类字符串和分类列表；`geoip.dat` 支持 CN、telegram 等命名分类、IPv4/IPv6 CIDR 和数据库的 inverse_match。分类不区分大小写，必须存在于所用数据库；DAT 缺少引用分类会拒绝加载，并在更新时保留有效缓存和当前规则。

`--geoip-db` 指定本地数据库并禁用源配置的 GeoIP 下载地址。未指定时，`geodata-mode: true` 使用 `geox-url.geoip`（DAT），否则使用 `geox-url.mmdb`；缓存放在输出目录中的 `geoip/`。没有提供下载地址的自定义分类规则会优先读取源 YAML 旁的 `geoip.dat`，缺少文件时使用 MetaCubeX 默认 DAT 下载源；普通国家规则继续使用源 YAML 旁的 `Country.mmdb`。转换离线进行，数据库在核心校验或启动时加载。MRS 规则集暂不支持。

支持 `rule-providers` 的 `inline`、`file`、`http`；`behavior` 为 `classical`、`domain`、`ipcidr`，`format` 为 `yaml`、`text`。本地文件路径按输入 YAML 的目录解析并输出绝对路径；HTTP 缓存放在输出规则文件旁的 `rule-cache/`，保留 URL 和更新间隔。stdin 可用 `--base-dir DIR` 指定本地资源目录。规则集文件不会在转换时下载或复制；迁移设备时需同时迁移本地文件和数据库并调整路径。

`domain` 支持精确域名、`+.example.com`（含根域）、`.example.com`（仅子域）以及按域名层级的 `*`。`classical` 支持当前核心可表示的 DOMAIN/DOMAIN-SUFFIX/DOMAIN-KEYWORD、IP-CIDR/IP-CIDR6、DST-PORT、NETWORK、GEOIP、PROCESS-NAME/PROCESS-PATH；未知条目会使该规则集加载失败，保留运行中的旧规则。RULE-SET 引用按原位置和动作展开，可被前面的规则覆盖。

引用缺失或不支持的 provider 会导致转换失败。`--strict` 还会拒绝其他不支持的规则/规则集，默认模式保留原有的跳过提示。provider 的自定义 header、proxy 和 path-in-bundle 暂不映射，会给出提示；下载直连并验证 TLS，不应用源配置的下载代理。

转换后的规则集可在 TUI 中展开编辑、重命名并同步引用、启停；实际命中可在运行中的规则实例上按 `t` 查询。classical 内的无效正则在转换内联列表或加载文件时即拒绝，文件错误保留条目序号，text 文件还显示原始行号。

转换结果设置 `direct_local=false`，使 Mihomo 的显式规则与 MATCH 默认动作顺序保持一致；需要本地兜底直连时可手动开启。所有支持的规则（包括 DOMAIN、DOMAIN-SUFFIX 和 classical 规则集条目）均接受末尾的 `no-resolve`，不会因此跳过。核心匹配仅使用请求已有的域名或 IP，不主动进行 DNS 查询，因此该标记无需写入生成的 TOML；IP/GEOIP 仅匹配已有目标 IP，未携带 no-resolve 的源规则可能需要调整。未知附加参数仍报错或按原文件行号提示跳过。

格式参考：[Mihomo 规则集](https://wiki.metacubex.one/config/rule-providers/)、[规则集内容](https://wiki.metacubex.one/config/rule-providers/content/)。

## GEOSITE

`GEOSITE,google,策略` 和 classical provider 中的 `GEOSITE,google` 会转换为原位置的 geosite 匹配，保留动作与分组/属性选择器。支持 `google@cn`、`google@!cn` 以及多个属性的交集。读取标准 V2Ray protobuf `geosite.dat`，支持关键词、正则、域名后缀及精确域名。分组或数据库缺失时拒绝候选配置，不静默跳过。正则使用 Rust regex 语法及大小限制，不支持回溯引用或环视。

可用 `--geosite-db /path/geosite.dat` 指定本地数据（优先于源 URL）；否则保留源 `geox-url.geosite`，或使用输入目录的现有 geosite.dat，再无本地数据时预设 MetaCubeX 下载地址。远程缓存路径为输出目录下的 `geosite/geosite.dat`。原生配置使用 `geosite_database`、`geosite_url`、`geosite_interval`，默认模板已提供下载地址；首次使用 GEOSITE 时加载，后续更新保留有效缓存与当前规则。


## `astra-core` 管理 Clash 订阅

订阅链接保存在核心实例自己的 `core.toml`。`astra-core` 负责获取、定时更新以及持久化上次成功的节点列表，无需 converter 常驻。TUI 的核心配置「订阅」中可填写链接、更新间隔和 User-Agent。

```toml
[subscriptions.primary]
url = "https://example.com/clash?token=YOUR_TOKEN"
interval = 3600
user_agent = "mihomo/1.19.0"
proxy = "PROXY" # 更新使用的代理组、节点名，或 DIRECT
# 默认 false：只导入节点，保留本地代理组。
import_groups = false
```

可以直接为现有代理实例添加该段配置；原有手动节点会保留。订阅尚未下载时，动态 PROXY 组可以暂时为空，连接会明确失败，不会自动直连。首次下载成功后即可使用。订阅更新的 `proxy` 默认是 `PROXY`，手动更新、定时更新及远程 provider 下载均使用此出口；可设为其他代理组、节点名或 `DIRECT`。默认组无可用节点时不会自动直连，首次下载可先设为 `DIRECT`，下载完成后再改回 `PROXY`。链接和周期随实例配置保存，节点归属和成功结果由核心缓存管理。

converter 也能生成包含订阅链接的代理配置：

```powershell
astra-convert "https://example.com/clash?token=YOUR_TOKEN" -o configs/subscribed --interval 3600
```

绑定订阅（URL 输入或 `--subscribe URL`）默认生成 `core.toml`（含 `[subscriptions.primary]` 与节点/组信息），不采用订阅的组、规则、DNS/Fake IP、代理监听或 TUN 设置；未绑定订阅的本地 YAML、stdin 与分享链接默认仅生成 `core.nodes.toml`（纯节点，不添加合成监听）。所有输入都需要显式 `--include-config` 才采用来源的其他配置并输出三件套（`core.toml` + `core.nodes.toml` + `core.routing.toml`）。

需要首次转换时额外采用源配置的组、规则、DNS 和监听配置，可显式使用 `--include-config`；绑定订阅时还会设置 `import_groups = true`，后续核心更新节点及订阅管理的组。定时更新始终不会覆盖本地已有 `.routing.toml` 规则、本地 DNS 和入站设置。只有设置 `import_groups = true` 时，订阅里的组定义才参与周期转换与校验；默认节点模式会忽略无效或不支持的远程规则、组、DNS 和监听设置。

`--user-agent` 控制下载请求的 User-Agent，默认 `mihomo/1.19.0`，可按服务商要求覆盖；生成的订阅配置会保存该值，后续更新继续使用。URL 输入未指定输出目录时使用当前目录；本地 YAML 仍默认写到输入文件旁。已有输出文件不会覆盖，`--check` 不写配置。

支持完整 Clash/Mihomo YAML 中的节点、仅含 `proxies` 的节点订阅、YAML 锚点/合并键，以及 HTTP、file、inline 类型的 `proxy-providers`。provider 的 `filter`、`exclude-filter`、`exclude-type` 会过滤节点；暂不支持 provider `override`，遇到时明确失败。本地输入的 file 路径相对于输入目录或 `--base-dir`；远程订阅不允许读取本地 file provider。完整文件转换保留原始行号；provider 展开或节点提取后的诊断使用展开后的内容行号。

更新周期允许 60–604800 秒，默认 3600 秒。`astra-core` 启动后检查一次，之后定时重试。无需启用 `watch_config`。空节点列表、名称冲突、无效节点配置或下载失败，均保留上次成功的运行状态。订阅只替换自身管理的节点；与手动节点同名时拒绝更新，避免覆盖手动配置。converter 自动填写的 `managed_nodes`/`managed_groups` 用于兼容初始导出的条目，TUI 不要求用户编辑这些内部列表。

默认保留全部本地代理组，包括断开连接策略和选择。若更新移除了本地静态组正在引用的节点，此次更新会被拒绝；推荐使用动态成员筛选。开启导入订阅组后，本地同名组优先，订阅组会保留仍有效的手动选择及断开连接策略，连接切换遵守 `disconnect_on_*`。

成功结果写入 `~/.astra/runtime/subscriptions/<源路径摘要>.cache`（可用 `ASTRA_RUNTIME_DIR` 指定根目录）；旧配置旁的 `*.subscription-cache.json` 只兼容读取。重启或修改配置后，核心按订阅名称恢复仍可通过校验的缓存节点，再使用当前配置中的链接更新。替换链接失败时仍可使用上次成功的节点。删除订阅会移除该来源的缓存节点。缓存文件包含节点凭据，权限与本地配置同样需要妥善保管。

每份 YAML/响应上限为 8 MiB，最多展开 32 个 providers、4096 个节点；核心仍校验自身节点与组的容量限制。订阅和 HTTP proxy-provider 请求默认使用 `User-Agent: mihomo/1.19.0`、`Accept: */*` 和 `Accept-Encoding: gzip, deflate`，支持未压缩、gzip（包括多个成员）和 zlib 封装的 deflate 响应；压缩体与解压后内容分别限制为 8 MiB。

每次下载最多跟随 10 次 HTTP 301/302/303/307/308 重定向，包括相对地址；所有跳转共享 30 秒下载预算，provider 的每次下载分别计时。每一跳都会校验 URL，禁止 URL 账号密码及 HTTPS 降级为 HTTP，并保持 TLS 证书校验。`astra-core` 的超时覆盖 DNS/出口连接、TLS、响应头和响应体；独立 converter 的系统 DNS 解析仍受操作系统解析超时约束，可能超出该预算。更新日志不输出订阅链接路径或凭据；CLI 下载进度写入 stderr，默认 `info`，可用 `RUST_LOG` 调整。订阅的 interval 统一控制其中 providers 的检查周期。


## 多订阅与手动刷新

推荐使用具名订阅，最多 32 个，每个来源分别保存链接、周期和节点归属：

```toml
[subscriptions.home]
url = "https://example.com/home-clash"
interval = 3600

[subscriptions.backup]
url = "https://example.net/backup-clash"
interval = 7200
```

转换器统一生成 `[subscriptions.primary]`。读取旧配置时由独立转换器把 `[subscription]` 映射为 `[subscriptions.__legacy__]`，以沿用原缓存和组名。TUI 显式保存或导出时才在输出中使用具名表。旧表可与其他名称并存，同时声明旧表和 `[subscriptions.__legacy__]` 会报名称冲突。默认仍仅导入节点。各来源按自己的周期检查。成功校验后按标签新增、修改或移除该来源的节点，内容相同时跳过运行时切换和缓存重写。单个来源失败时，其他来源仍可更新。

TUI 编辑核心配置中的「订阅列表」，选中后按 `n` 输入订阅名称，再填写 URL；选中订阅后按 `d` 可删除，Ctrl+S 保存。保存运行中实例会热重载，并触发新增或修改链接的首次检查；停止的实例在下次启动时检查。外部直接修改文件时，启用 `watch_config = true` 可自动检测，否则手动热重载。

在 **2 代理** 页按 `U` 或在命令面板选择「立即更新订阅」，可直接触发核心后台排队检查全部订阅来源，无需重新启动核心，也不会重载本地监听。命令行可调用：

```powershell
astra-core --update-subscriptions "实例的管理 socket 路径"
```

触发成功表示已排队，实际下载/校验结果见核心日志。刷新期间核心管理接口保持可响应；重复触发合并为待处理轮次，各来源不同时执行重叠更新。保存配置后当前实现会重新检查全部来源，而不只检查改变的链接。


## VLESS 分享链接导入

核心配置编辑页按 Ctrl+I 或 Ctrl+O 后粘贴 `vless://...`，也可在浏览配置时直接粘贴链接。支持每行一个节点的链接列表，可整段粘贴；兼容整段或逐行的配对引号、UTF-8 BOM、Windows 换行和空行。预览列表中按空格勾选、`a` 全选或清空、Enter 导入选中节点。节点追加到当前草稿，现有节点、组、订阅、路由与监听设置保留；Ctrl+S 校验并保存。名称冲突会报错，不覆盖原节点。

converter 支持直接将链接作为输入（包含 `&` 时须加引号），也可通过标准输入读取，每行一个链接。`astra-core` 的节点订阅同样支持返回 VLESS 链接列表。

```powershell
astra-convert "vless://UUID@server.example:443?security=tls&sni=server.example&type=xhttp&path=%2Fproxy&mode=auto#my-node" -o imported
```

支持 UUID、百分号编码的节点名称、IPv6、VLESS encryption、Vision flow、TLS/REALITY、SNI、客户端指纹 `fp`、证书 SHA-256 指纹 `pcs`、REALITY `pbk`/`sid`，以及 TCP、WebSocket、gRPC、HTTP Upgrade、XHTTP。`pcs` 映射为 `cert_pin_sha256`，与客户端指纹 `fp` 不同。XHTTP path/host/mode 按原值导入。未知参数、重复参数、不支持的 TLS 设置和不安全证书跳过选项会明确拒绝，避免静默改变节点行为。导入不发起节点连通性测试；解析错误不输出原始链接。

兼容客户端分享链接中未启用伪装的 `headerType=` / `headerType=none`，以及 REALITY 的空 `spx` 或默认 `spx=%2F`。默认 spider 路径可导入并提示当前内核未实现 HTTP spider 回退；自定义 spider 路径和非空、非 `none` 的 headerType 仍明确拒绝。中文及 emoji 名称按百分号编码解码；同一服务器的不同名称保留为独立节点。


## 更多协议分享链接

导入入口现支持 `vmess://`、`trojan://`、`ss://`、`tuic://`、`hysteria2://`/`hy2://`、`socks://`/`socks5://`，以及已有的 `vless://`。在核心配置编辑页 Ctrl+O 粘贴，或直接粘贴到浏览状态，追加到草稿；也可导入包含每行一个链接的文本文件。converter 支持直接输入、文件和 stdin；`astra-core` 节点订阅使用相同解析器。支持标准和 URL-safe Base64（有/无 padding）的混合协议订阅列表。

| 协议 | 支持格式与主要参数 |
| --- | --- |
| VMess | Base64 JSON v2，字符串/数字端口，UUID、AEAD cipher、TLS、SNI、WebSocket/gRPC 等已有传输 |
| Trojan | URI password、TLS/SNI、客户端指纹、证书 pin、已有 TCP/WS/gRPC/XHTTP/HTTP Upgrade 传输 |
| Shadowsocks | SIP002 Base64 用户信息或明文 method:password；兼容旧版整个地址 Base64；AEAD-2022 明文用户信息；密码中的冒号和百分号编码保留 |
| TUIC | UUID:password、SNI、congestion_control、udp_relay_mode |
| Hysteria2 | hy2 别名、auth/user:pass、默认 443、SNI、salamander obfs/obfs-password、pinSHA256 |
| SOCKS5 | 无认证、明文 username:password 或 Base64 用户信息、IPv4/IPv6 |

导入支持不代表核心新增了协议能力：旧版 VMess alterId、SS 插件、Hysteria1、Hysteria2 Gecko/端口跳跃/ECH、AnyTLS/WireGuard、TLS 不安全跳过和自定义 ALPN 等当前无法正确执行的选项会拒绝，不会默默丢弃。有效导入不会自动联网测试节点；未知查询参数、混合列表中的错误和重名节点使本次导入失败，不留下半份草稿。

格式核对来源：[Shadowsocks SIP002](https://shadowsocks.org/doc/sip002.html)、[Hysteria2 URI Scheme](https://hysteria.network/docs/developers/URI-Scheme/)、[v2rayN VMess 分享格式](https://github.com/2dust/v2rayN/wiki/Description-of-VMess-share-link)、[TUIC 导入实现](https://github.com/2dust/v2rayN/blob/master/v2rayN/ServiceLib/Handler/Fmt/TuicFmt.cs)、[Trojan 导入实现](https://github.com/2dust/v2rayN/blob/master/v2rayN/ServiceLib/Handler/Fmt/TrojanFmt.cs)。


订阅节点默认按订阅来源形成代理组，并作为 `PROXY` 的子组。订阅代理组中的 `subscription` 记录来源键，`include_in_proxy` 默认 `true`；在该代理组内设为 `false` 可从默认组排除整个订阅。组成员由订阅更新维护，其他组设置保留。单一旧式 `[subscription]` 使用来源键 `__legacy__`，默认显示组名 `subscription`。
