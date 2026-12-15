# 实例运行时配置

每份客户端或服务端配置对应一个运行时 TOML 文件。文件位于管理器运行目录的 `settings/<配置路径哈希>.toml`。同一运行目录、同一规范化配置路径共用设置。移动或重命名配置文件会改变对应路径。通过环境变量 `ASTRA_RUNTIME_DIR` 指定与管理器相同的目录，尤其是在服务账户下运行时。

## 迁移和编辑

先停止要迁移的旧版实例，避免旧版程序自动重载。使用对应的新版本程序运行以下命令。

```sh
astra-core --migrate-settings client.toml
astra-server-core --migrate-settings server.toml
```

命令先原子写入运行参数，再从原文件移除对应字段，并输出运行时文件路径。新配置也可以用该命令生成默认设置。已有运行时文件与待迁移内容冲突时，命令会停止，保留两个文件供核对。只查询路径可使用 `--settings-path` 替代 `--migrate-settings`。

编辑输出路径的文件。未迁移的旧实例在没有运行时文件时仍读取旧字段。创建运行时文件后，缺失字段使用默认值，旧字段不再提供回退值。无效的运行时文件会导致加载失败。自动启动在下次打开 TUI 或静默启动时生效。修改其他参数后重启实例，网络恢复只在启动时初始化。客户端的文件监测功能针对原配置及其关联文件，单独修改运行时文件不会触发该监测。

## 客户端默认值

```toml
auto_start = false
watch_config = false
connect_timeout_secs = 8
diagnostic_connect_timeout_secs = 3
shutdown_timeout_secs = 2
max_connections = 4096
max_udp_flows = 512
udp_targets_per_association = 32
udp_idle_timeout_secs = 120
decision_cache_ttl_secs = 5

[experimental]
network_recovery = false
```

## 服务端默认值

```toml
auto_start = false
connect_timeout_secs = 8
shutdown_timeout_secs = 10
max_connections = 1024
max_udp_flows = 512
handshake_timeout_secs = 10
idle_timeout_secs = 120
```

系统代理、TUN、LAN、模式和节点选择继续由现有运行控制接口写入 `overrides/`。监听、DNS、协议、路由、节点、认证和访问控制仍保存在原配置中。
