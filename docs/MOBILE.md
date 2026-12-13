# 手机端技术选型记录

> 状态：2026-12-13 暂停移动端开发。这里只保留选型和验证结论，移动端 App、桌面远程模块、原型和验收环境已移除。

## 选型

| 项 | 选择 | 说明 |
|---|---|---|
| 连接与加密 | [iroh](https://www.iroh.computer/blog/v1) 1.x | Rust，与桌面同栈。优先直连，打洞失败自动走中转。每台设备一把密钥，连接端到端加密。 |
| 中转 | 自建开源 `iroh-relay`，开发期用 n0 公共中转 | 无状态，可多台切换，443 端口 HTTPS，只转发密文。 |
| 首发平台 | iOS | Android、鸿蒙后续单独验证。 |
| 手机 App | [nsh](https://github.com/longbridge/nsh) 0.8.x（Rust 原生壳） | iOS 用 UIKit，Android 用原生 View，鸿蒙用社区 ArkUI 后端，不带 JS 引擎。 |
| 共享协议 | Rust crate `peregrine_remote` | 桌面和手机共用配对、设备登记、协议和 iroh 客户端，不需要 UniFFI 生成 Swift 或 Kotlin 绑定。 |
| 推送 | 独立服务 `peregrine-push` | Rust axum，接 APNs、鸿蒙 Push Kit，Android 用 UnifiedPush 或 FCM。正文只写哪个会话在等，不带代码和命令。 |
| 运行位置 | Agent 全部在 Mac 上运行 | 手机只做查看、审批、回答、发消息和打断，会话记录和文件留在 Mac。 |
| 桌面进程 | 首版沿用单进程 Host | 退出 Peregrine 或 Mac 睡眠时手机显示离线，等 Host 搬进后台进程后再解决。 |

## 未采用

- 自研分布式中转（Orca 方案）：调度、地区节点、数据库的运维成本高。
- 自写 Noise 中转（Antumi 方案）：iroh 已经覆盖直连、中转和加密。
- Cloudflare Tunnel（T3 Connect 方案）：依赖账号和隧道，缺少应用层端到端加密。
- WireGuard：需要装 VPN App，占用系统 VPN。
- React Native 或 Expo：桌面是 Rust，协议和加密需要另写一套 TypeScript 实现。

## 验证结论

- iPhone 真机用 nsh 探针跑通 iroh：禁用中转时直连往返约 7.7 / 5.4 ms，禁用直连走 n0 公共中转约 6.17 / 1.03 s。
- 配对核心离线测试通过，覆盖一次性配对码、两台手机并发配对、输错锁定、撤销、重启保留身份。iOS 客户端通过 `aarch64-apple-ios` 编译检查。
- 联动验收使用模拟模型，覆盖审批、新建会话和真机断线自动重连。没有做真实模型的长期运行验证。
