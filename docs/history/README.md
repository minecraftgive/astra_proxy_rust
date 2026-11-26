# 历史验收、优化与排障归档

本目录保留 Astra 演进过程中的历史审查、验收、性能/内存优化与故障排查笔记（其中部分文档记录的是单核合并前的双核心阶段状态；原始 JSON 基准转储与临时补丁已清理）。

## 架构、设计规划与界面方案

- [ARCHITECTURE_REVIEW.md](ARCHITECTURE_REVIEW.md) — 2026-10-18 架构评价与改进方案，记录早期双核心/IPC 边界与分阶段改进方向。
- [TUN_UDP_PLAN.md](TUN_UDP_PLAN.md) — 双核心早期阶段将 TUN 与 UDP 接入数据路径的设计草案。
- [UI_REDESIGN.md](UI_REDESIGN.md) — 客户端 TUI + GUI 界面重设计方案与布局规划（配套 ASCII 概览布局示意：[UI_LAYOUT_DEMO.txt](UI_LAYOUT_DEMO.txt)）。

## 阶段验收与平台验证记录

- [V1_ACCEPTANCE.md](V1_ACCEPTANCE.md) — 2026-10-18 Astra 0.1.0 首版功能与协议互通验收记录。
- [SERVER_VERIFICATION.md](SERVER_VERIFICATION.md) — 服务端核心与 TUI 在 Windows 原生开发构建下的互通验证记录。
- [WINDOWS_MODES_VERIFICATION.md](WINDOWS_MODES_VERIFICATION.md) — 2026-10-19 Windows 系统代理与 TUN 集成检查记录。
- [REFACTOR_IMPLEMENTATION.md](REFACTOR_IMPLEMENTATION.md) — 2026-11-03 公共库与独立管理系统实施过程与验证边界说明。
- [LINUX_REFACTOR_VERIFICATION.md](LINUX_REFACTOR_VERIFICATION.md) — 2026-11-03 公共库与管理重构的 Linux（WSL2）编译与单元测试验证记录。
- [MACOS_REFACTOR_VERIFICATION.md](MACOS_REFACTOR_VERIFICATION.md) — 2026-11-03 macOS 15 ARM64/Intel 原生重构 GitHub Actions 验收记录。
- [network-plan-acceptance.md](network-plan-acceptance.md) — 网络诊断工具计划逐项追踪与阶段验证证据。
- [network-windows-validation.md](network-windows-validation.md) — 2026-11-09 Windows 原生网络诊断与短时 TUN 实测验证记录。

## 性能、内存与构建优化记录

- [OPTIMIZATION_TASKS.md](OPTIMIZATION_TASKS.md) — 精简与性能优化任务书及各阶段整合状态。
- [OPTIMIZATION_RESULTS.md](OPTIMIZATION_RESULTS.md) — 2026-11-03 优化整合验证结果（基准提交 `d76db8f`）。
- [optimization-results/NETWORK.md](optimization-results/NETWORK.md) — 2026-11-03 网络整合验证记录（hosted DNS 中继缓冲与 Linux 进程归属缓存）。
- [optimization/T9.md](optimization/T9.md) — 2026-11-03 T9 规则匹配优化验证（Aho-Corasick 关键词匹配、域名标签分组与 GeoIP 区间合并）。
- [optimization/T14.md](optimization/T14.md) — 2026-11-03 T14 管理前端轮询与 SSE 同步优化验证。
- [RULE_MEMORY_OPTIMIZATION.md](RULE_MEMORY_OPTIMIZATION.md) — 2026-10-20 Rule Core GEOIP 内存优化与早期源码审查记录。
- [PROXY_RULE_MEMORY_OPTIMIZATION.md](PROXY_RULE_MEMORY_OPTIMIZATION.md) — 2026-11-08 Proxy / Rule Core（GEOSITE、紧凑表与连接）内存优化记录。
- [ADAPTIVE_MEMORY.md](ADAPTIVE_MEMORY.md) — 自适应 relay 缓冲与 DNS/Fake-IP 常驻内存优化记录。
- [BUILD_DEPENDENCY_OPTIMIZATION.md](BUILD_DEPENDENCY_OPTIMIZATION.md) — 2026-11-09 编译加速、产物体积、符号剥离与依赖收敛方案。
- [WINDOWS_LOAD_BASELINE.md](WINDOWS_LOAD_BASELINE.md) — 2026-10-19 Windows release 构建下的高频消息负载基线记录。

## 故障排查与调试记录

- [TUN_RECAPTURE_FIX.md](TUN_RECAPTURE_FIX.md) — 2026-10-20 Windows TUN IPv6 回环导致高内存占用的现场排查与修复记录。
- [memory-fix-2026-10-21.md](memory-fix-2026-10-21.md) — 2026-10-21 Windows proxy 进程高内存排查与 netstack 修复记录。
- [windows-proxy-debug-2026-10-21.md](windows-proxy-debug-2026-10-21.md) — 2026-10-21 Windows 系统代理与 TUN 调试记录。
- [TUI_STACK_OVERFLOW_VERIFICATION.md](TUI_STACK_OVERFLOW_VERIFICATION.md) — 2026-11-03 Windows TUI 连接与日志主线程栈溢出排查与回归验证。
