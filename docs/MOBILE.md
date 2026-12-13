# 手机端方案

> 状态：**草案，待审核**（2026-12-08）。调研和选型已完成，代码、原型和服务器都还没有开始。审核通过后，先改 [ARCHITECTURE.md](ARCHITECTURE.md) 第 12 节里「手机端无关」那一条，再按文末的阶段推进。

手机端用来在离开电脑时跟进 Peregrine 的会话：看 Agent 在做什么，批准或拒绝它的操作，回答它的提问，补一句话让它继续，必要时打断它。Agent、项目文件和终端始终留在 Mac 上，手机是同一个会话的另一块屏幕。

## 1. 进度

| 事项 | 状态 |
|---|---|
| 调研 Orca、Antumi、T3 Code 的中转和手机端实现（读源码和官方文档） | 完成，结论见第 3 节 |
| 选定连接、中转、加密、手机框架 | 完成，**待你审核**，见第 2 节 |
| 找到桌面端要接的入口（发送、停止、审批、提问、总览分组） | 完成，见第 5 节 |
| 技术验证（iroh 跑在 nsh 的 iPhone 和鸿蒙 App 里） | 未开始，第一阶段 |
| 统一原型里的手机页面和「设置 → 手机」 | 未开始，写代码前先交你审核 |
| 桌面端、手机 App、中转和推送服务 | 未开始 |

## 2. 决定

| 项 | 选择 | 理由 |
|---|---|---|
| 连接和加密 | [iroh](https://www.iroh.computer/blog/v1) 1.x | Rust，和桌面同栈。能直连时直连（同一 Wi‑Fi、打洞成功），不行时自动走中转。每个设备一把密钥，连接端到端加密，不用再自己实现 Noise。网络切换、多中转故障切换都由它处理。 |
| 中转 | 自建开源的 `iroh-relay`，开发期用 n0 的公共中转 | 中转无状态、不要数据库，挂一台自动换另一台。443 端口 HTTPS，内置 ACME 证书，UDP 被封的网络也能用。支持白名单或 HTTP 回调做访问控制。中转只转发密文。官方文档不建议生产环境用公共中转。 |
| 手机 App | [nsh](https://github.com/longbridge/nsh)（Native Shell），整个 App 用 Rust 写 | iOS 用 UIKit、Android 用原生 View 绘制，不带 JS 引擎。手机直接依赖桌面同一份协议 crate 和 iroh，不需要 UniFFI 生成 Swift 或 Kotlin 绑定。有 GPUI 后端，会话页组件以后可能在桌面复用。 |
| 鸿蒙 | nsh 的社区平台 [nsh-platform-harmonyos](https://github.com/huacnlee/nsh-platform-harmonyos) | nsh 官方不支持鸿蒙，作者把鸿蒙后端放在独立仓库维护，跟随 nsh 0.8，用 ArkUI 原生节点绘制。风险比 iOS、Android 高一档，第一阶段先验证。 |
| 推送 | 单独的小服务 `peregrine-push` | App 被系统挂起后，中转唤不醒它，只能靠 APNs、鸿蒙 Push Kit 等系统推送。推送正文只写「哪个会话在等你」，不带代码和命令。 |
| 运行位置 | Agent 全部在 Mac 上运行，手机只做遥控 | Pi、Codex、Claude Code 和 ACP Agent 都是 Mac 上的命令行进程，要读写本地仓库、调用本地工具链、使用 Mac 上的登录凭据，手机上跑不了。手机只收发消息、审批和切换选项，会话记录和文件都留在 Mac。 |
| 进程 | 第一版沿用现在的单进程 | Host 还在界面进程里，退出 Peregrine 或 Mac 睡眠时手机显示离线。关掉窗口后继续运行，等架构第 11 节第 6 步（Host 搬进后台进程）。 |

没选的方案：

- **照 Orca 自研中转。** 一整套分布式服务（调度、地区节点、Postgres、Cloudflare Durable Objects），还要自己写端到端加密。我们一个人维护不划算。
- **照 Antumi 自写中转加 Noise。** 结构简单，但只有中转没有直连，Noise 握手和中转协议都要用 Rust 重写一遍，iroh 已经做好了。
- **照 T3 用 Cloudflare Tunnel。** 依赖 Cloudflare 账号，每台主机一条隧道，也没有应用层端到端加密。
- **WireGuard。** 手机要装 VPN App，占用系统 VPN。
- **React Native 或 Expo**（三家都用）。他们的桌面是 Electron 加 TypeScript，协议和加密能直接搬到手机。Peregrine 是 Rust，用 RN 要拿 TypeScript 重写一遍协议和同步，iroh 也要另外封装。

## 3. 三家怎么做的

### 中转

| | Orca | Antumi | T3 Code |
|---|---|---|---|
| 结构 | 自研中转，MIT 开源。调度服务把主机分到地区节点，桌面和手机都主动连节点的 WebSocket，节点把两条连接接起来。另有一版跑在 Cloudflare Durable Objects 上，每台主机几个连接槽，慢手机只占满自己的槽。 | 自建中转，约 55KB，默认端口 7830。电脑保持一条控制连接，手机来了中转通知电脑再开一条，之后按消息原样转发。也可以改走 WireGuard：服务器装 `wireguard-tools`，电脑跑 `wireproxy`，手机装 WireGuard App。 | T3 Connect：Clerk 账号加 Cloudflare Worker，Worker 只登记主机、分配 Cloudflare Tunnel、签发一次性凭据。会话流量经 Cloudflare Tunnel 到主机上的 `cloudflared`，不经过 Worker。 |
| 技术 | Node（Hono、ws）、Postgres，部署在 Google Cloud 和 Cloudflare。推送网关另部署，持有 APNs 密钥，发 APNs 和 FCM。 | Node 加 `ws`，systemd 运行。服务器只要有 Node 14 以上。 | Cloudflare Workers、Cloudflare Tunnel、Clerk。 |
| 加密 | 应用层端到端：X25519 交换密钥，NaCl secretbox 加密，v2 可协商 AES-256-GCM。 | Noise 端到端（首次配对 `XXpsk3`，之后 `XX`）。中转本身是明文 `ws://`，传的是密文。 | 没有应用层端到端加密，文档写明保密性靠每一段的 TLS。据此推断 Cloudflare 边缘能看到解密后的内容。 |
| 身份 | 中转要求桌面登录 Orca 账号，设备令牌。 | 中转第一次见到电脑 ID 时记下密钥哈希，之后只认这把。 | 凭据绑定设备密钥（DPoP），可开启新设备审批。 |
| 代价 | 运维一整套分布式服务。 | 用户自备服务器，没有公开中转，作者的按邀请共用。 | 依赖 Cloudflare 和账号，免费账号最多 3 台主机。 |

### 手机端

| | Orca | Antumi | T3 Code |
|---|---|---|---|
| 框架 | React Native 0.88、Expo 58、Expo Router | React Native 0.88、Expo 58（Android 发包，iOS 可从源码构建），另写原生鸿蒙版（ArkTS、hvigor） | React Native、Expo 58。另有实验性的 `mobile-nitro`（Nitro 原生 UI） |
| 加密库 | `react-native-libsodium`、`tweetnacl`、`@noble/hashes` | 共享 TypeScript 协议包里的 Noise。鸿蒙版用纯 JS 的 `@noble/*` | 用 T3 Connect，没有自己的加密 |
| 能做的事 | 多台机器的 Agent 状态、聊天、终端（WebView 里跑 xterm.js）、文件、Git | 会话列表、聊天、审批、提问、发消息和图片、打断、新建会话和任务。不开终端、文件和 Git | 环境、会话、推送、桌面小组件、语音等，Expo 模块用得最多 |

来源见文末。

## 4. 第一版范围

| 做 | 不做 |
|---|---|
| 会话列表，按「等你处理 / 正在干活 / 做完了」分组，同桌面总览 | 终端、文件编辑、Git、审查面板 |
| 读会话，加载更早的消息。工具调用只显示标题、状态和输出末尾，改动只显示文件名和增删行数 | 完整 diff 和完整工具输出（回到电脑上看） |
| 批准或拒绝审批，回答提问 | 编辑 Agent 提议的命令再批准 |
| 发文字和图片，打断本轮，在最近项目里新建会话 | 设置、模型服务商、插件、MCP、凭据 |
| 切换模型和思考强度，切换权限模式（包括「全部放行」） | 添加任意项目路径 |
| 推送：有审批或提问在等、本轮失败、本轮完成（手机不在前台时） | 群聊发起和主持（第一版只读群聊） |
| 打开 App 时 Face ID 或指纹解锁（可选） | 多人共享一台电脑 |

## 5. 桌面端

### 结构

```
┌──────────── peregrine（GPUI 界面进程）─────────────┐
│ Session 实体   总览   设置 → 手机                     │
│        ▲ 调用现有入口         │ 观察 Session 变化      │
│ remote.rs（Global，主线程）：请求 → Session，变化 → 增量 │
└───────────────▲───────────────┬─────────────────────┘
                │ async-channel │
┌───────────────┴───────────────▼─────────────────────┐
│ peregrine_remote（不依赖 GPUI，自己的 tokio 线程）       │
│ iroh Endpoint、配对、设备表、协议类型、收发和限流          │
└───────────────────────┬─────────────────────────────┘
                        │ iroh（直连，或经 iroh-relay）
                     手机 App（nsh + peregrine_remote 的客户端部分）
```

### 新 crate `crates/peregrine_remote`

- 不依赖 GPUI，以后能和 Host 一起搬进后台进程。
- `protocol` 模块：协议消息和传输类型，桌面和手机共用。
- `host` 功能（桌面用）：iroh `Endpoint`、配对、设备表、每个连接的收发和限流。iroh 需要 tokio，这里起一个专用线程跑 tokio 运行时，和界面主线程之间只用现有的 `async-channel` 通信。
- `client` 功能（手机用）：连接和重连、配对、本地缓存的会话状态、按序号补齐增量。
- 只在用户打开「允许手机连接」时创建 `Endpoint`。关掉时断开所有连接并释放端点。

### 接进界面：`crates/peregrine/src/remote.rs`

手机的操作全部走桌面已有的入口，行为和在桌面上点一样：

| 手机操作 | 调用 |
|---|---|
| 发消息 | `Session::submit_with_context`（`crates/peregrine/src/session.rs:1297`） |
| 打断 | `Session::stop`（`crates/peregrine/src/session.rs:1590`） |
| 批准或拒绝 | `Session::answer_approval`（`crates/peregrine/src/session.rs:1644`），`edited` 固定为 `None` |
| 回答提问 | `Session::answer_dialog`（`crates/peregrine/src/session.rs:1662`） |
| 切换模型 | `Session::set_model`（`crates/peregrine/src/session.rs:1772`），思考强度和模式走对应的现有方法 |

- **会话分组**：把总览里决定分组的判断（`crates/peregrine/src/workspace/overview.rs:124` 的 `overview_cards`）抽成一个函数，总览和手机共用，保证两边分组一致。总览只看已打开的会话，手机列表再补上存储里最近的会话。
- **打开桌面没打开的会话**：需要在桌面创建一个 `Session`。是否同时在桌面出现一个后台标签，属于界面行为，在原型里定（见第 12 节）。
- **变化推送**：对每个被手机订阅的 `Session` 用 `cx.observe` 观察，变化时比较条目的 `revision`，只把变了的条目转成传输类型发出。
- **审批来源**：`Record::Answer` 加一个可选字段 `origin`（设备 ID），带 `#[serde(default, skip_serializing_if = "Option::is_none")]`，旧日志照常读取。用于事后查是谁批准的。
- **防睡眠**：「允许手机连接」开着、且有会话在运行或等审批时，持有 macOS 的空闲睡眠断言（`IOPMAssertionCreateWithName`），会话都空闲后释放。合盖仍会睡眠，这点在设置页写明。

### 存储

放在 `agent_core::data_dir()`（默认 `~/Library/Application Support/Peregrine/`）下：

```
settings.json            新增 remote: { enabled, relay_url }
remote/secret.key        Mac 的 iroh 私钥，0600。公钥即 Mac 的长期身份
remote/devices.json      已配对手机：设备 ID（公钥）、名字、平台、配对时间、最后在线、推送令牌
```

## 6. 协议

- 应用层协议名（ALPN）：配对用 `peregrine/pair/1`，日常用 `peregrine/remote/1`。
- 每个连接一条双向控制流，消息是「4 字节长度 + JSON」，单条上限 1 MiB。图片另开单向流上传，大小上限沿用桌面附件的限制。
- 不直接序列化 `ChatItem`（它没有实现 serde，内容也太大）。协议里单独定义 `RemoteItem`：用户消息、回复、思考（默认折叠）、工具摘要（标题、状态、输出末尾 4KB、改动的文件名和增删行数）、审批（标题、说明、可选项）、提问、提示、计划。

手机发给 Mac：

| 消息 | 说明 |
|---|---|
| `hello` | 协议版本、App 版本 |
| `list` | 取会话列表，之后有变化时 Mac 主动推 |
| `subscribe { conversation, epoch, seq }` / `unsubscribe` | 订阅一个会话。带上次看到的 `epoch` 和 `seq` 时只补差量 |
| `older { conversation, before }` | 加载更早的消息 |
| `send { conversation, client_id, text, images }` | 发消息 |
| `approve { conversation, item, request_id, choice, reason }` | 批准或拒绝 |
| `answer { conversation, item, request_id, answer }` | 回答提问 |
| `stop { conversation }` | 打断本轮 |
| `create { project, agent, text, client_id }` | 在最近项目里新建会话 |
| `set_option { conversation, option }` | 模型、思考强度、权限模式（包括「全部放行」） |
| `register_push { platform, token }` | 登记推送令牌 |

Mac 发给手机：`welcome`（电脑名、能力、协议版本）、`conversations`（列表或单条变化）、`snapshot`（最近 50 条和会话状态）、`changes`（变了的条目和状态，带 `seq`）、`result { client_id, ok | error }`、`bye { reason }`。

规则：

- **序号。** Mac 给每个会话的每次变化发一个递增的 `seq`。Peregrine 重启后换一个新的 `epoch`。手机重连时带上 `epoch` 和 `seq`：同一个 `epoch` 且差量还在缓存里，只补差量，否则重发快照。
- **审批先到先得。** `answer_approval` 返回 `false`（已被桌面或另一台手机处理）时，回 `already_resolved` 并附上条目的最新状态，手机刷新卡片。
- **不重复发送。** `send` 和 `create` 带 `client_id`，Mac 为每台设备记住最近 10 分钟的 `client_id`，重连后重发的同一条只执行一次。
- **版本。** `hello` 和 `welcome` 交换协议版本，主版本不同时双方提示升级，不继续通信。

## 7. 配对和设备

1. 桌面「设置 → 手机」打开「允许手机连接」，点「添加手机」，显示二维码：`peregrine://pair?v=1&id=<Mac 公钥>&relay=<中转地址>&code=<一次性配对码>&name=<电脑名>`。配对码 128 位随机数，10 分钟有效，用一次就失效，最多试 5 次。
2. 手机扫码，用 `peregrine/pair/1` 连接 Mac，发送配对码、设备名和平台。手机的公钥由 iroh 连接本身提供。
3. 配对码正确后直接写进 `devices.json`，桌面不再弹确认。二维码关闭，设备列表里出现这台手机，并显示一条「iPhone（张三）已连接」提示。
4. 之后手机用 `peregrine/remote/1` 连接。Mac 只接受 `devices.json` 里的公钥，其余直接断开。手机按配对时记下的 Mac 公钥拨号，别的机器冒充不了。
5. 设置页列出已配对手机，可逐台撤销。撤销后立即断开它的所有连接，删除它的推送令牌。

手机把自己的私钥存在 iOS Keychain、Android Keystore、鸿蒙 HUKS 里。

## 8. 中转

- **开发期**：iroh 默认的 n0 公共中转，不用部署。
- **上线前**：自建 `iroh-relay`。官方 Docker 镜像或二进制，配置文件里开 `https_bind_addr = "[::]:443"` 和 ACME 自动证书。先部署 1 台，用户多了再加第二个地区，客户端会自动在多台之间切换。
- **访问控制**：`iroh-relay` 的 HTTP 回调方式。每次有端点连中转，中转问 `peregrine-push` 这个端点是否登记过，登记过的 Mac 和它配对的手机才放行。Mac 配对成功时顺便把手机的公钥登记过去。
- **自定义中转**：设置页可以填自己的中转地址，自建的人用 `iroh-relay` 的白名单即可。
- **服务器位置**：见第 12 节。大陆服务器对外提供 443 的域名需要 ICP 备案，香港或新加坡不需要，但跨境延迟高一些。

## 9. 推送

`peregrine-push` 是一个小的 Rust 服务（axum），和中转的访问控制回调放在一起：

- Mac 用自己的 iroh 密钥签名证明身份，登记它的手机和推送令牌。手机不持有任何服务端凭据。
- 触发：有审批或提问在等、本轮失败、本轮完成。Mac 在手机连接着且 App 在前台时不发推送。
- 正文固定为「Peregrine：『会话标题』在等你批准」这一类，不带命令、代码和回复内容。会话标题是否也隐藏，做成设置项。
- 渠道：iOS 用 APNs（需要 Apple 开发者账号的推送密钥），鸿蒙用 Push Kit。国内 Android 手机大多没有 FCM，第一版 Android 用 UnifiedPush（例如 ntfy），海外设备可用 FCM。nsh 的推送模块在 iOS 上直接注册 APNs，Android 要接对应推送服务的 Rust 绑定。
- 每台 Mac 限频，Apple 或厂商报告令牌失效时立即删除。

## 10. 手机 App

- 放在仓库的 `mobile/` 下，用 nsh 的 Rust 模板（`nsh init --template rust`），依赖 `peregrine_remote` 的 `client` 功能。
- 页面（都要先进统一原型审核）：电脑列表和扫码配对、会话列表（三组）、会话页（消息、工具摘要、审批卡、提问卡、输入框、停止）、新建会话、设置（已配对电脑、通知、解锁）、电脑离线。
- nsh 现成能力：推送、相机、相册、分享、通知点击、生命周期（前后台）。
- 要自己写的原生扩展：扫二维码（iOS AVFoundation，Android 用 ZXing 以免依赖 Google 服务，鸿蒙 Scan Kit），密钥安全存储（Keychain、Keystore、HUKS）。
- App 回到前台时立即重连并按序号补齐，进后台后不维持长连接，靠推送提醒。
- 鸿蒙用 `nsh add nsh-platform-harmonyos`，`nsh run --target harmonyos` 构建 HAP。需要 API 20 以上的 NDK 和 DevEco Studio。鸿蒙手机上 nsh 报告的 `platform.os` 是 `android`，平台判断改用平台名 `harmonyos`。

## 11. 安全

- 身份只认密钥：Mac 只接受已配对手机的公钥，手机只拨配对时记下的 Mac 公钥。
- 配对靠二维码里的一次性配对码：128 位随机数，10 分钟有效，用一次就失效，最多试 5 次。
- 中转和推送服务看不到会话内容，只看到连接元数据和「某会话在等你」这类提醒。
- 手机可以切换全部权限模式，包括「全部放行」。手机不能改设置、凭据、MCP 和插件，不能打开终端和任意路径。
- 每台设备可单独撤销，撤销立即生效。
- 审批记录写明来源设备。
- 协议输入按不可信数据处理：长度上限、每台设备限流、JSON 解析失败直接断开。

## 12. 待你决定

1. 先做哪个手机平台：iPhone、鸿蒙还是 Android？
2. 是只给自己用，还是对外发布？对外发布要 Apple 开发者账号（App Store、APNs），以及长期运行中转和推送服务的费用。
3. 中转和推送服务器放哪里：香港或新加坡（免备案），还是大陆（需 ICP 备案，延迟低）？
4. 从手机打开一个桌面没打开的会话时，桌面要不要出现一个后台标签？
5. 推送里显示会话标题，还是只写「有 1 项等你处理」？

## 13. 阶段和验收

按 AGENTS.md：界面改动先进统一原型并交你审核，通过后再写界面代码。每个阶段的验收记录写明用的是真实模型、模拟模型还是没调用模型，测试数据目录用 `PEREGRINE_DATA_DIR` 隔离，不动你的会话和模型配置。工作量是粗估。

| 阶段 | 内容 | 验收 | 粗估 |
|---|---|---|---|
| 0 技术验证 | 命令行小程序在 Mac 上起 iroh 端点。nsh Rust 模板做最小 App，在真 iPhone 和鸿蒙设备或模拟器上连 Mac，收发一条消息 | 同一 Wi‑Fi 走直连；手机切 5G 后走中转；Wi‑Fi 和 5G 来回切能恢复；App 从后台回来能重连。记录各情况的延迟。鸿蒙上 iroh 能编译和运行 | 2–3 天 |
| 1 设计稿 | 统一原型补手机全部页面和状态，桌面「设置 → 手机」、二维码、设备列表 | 你审核通过 | 2–3 天 |
| 2 桌面核心 | `peregrine_remote`（协议、配对、设备、主机端），`remote.rs` 接入，`Record::Answer` 加来源，防睡眠。另做一个命令行手机客户端用于测试 | 离线测试：协议编解码、序号补差、审批先到先得、`client_id` 去重、撤销断开。用模拟模型走一遍：发消息、审批、拒绝、提问、打断、重连补齐。用真实模型短测一次审批往返 | 1.5–2 周 |
| 3 桌面界面 | 「设置 → 手机」、二维码、设备管理 | 在运行的应用里按原型逐项对照 | 3–4 天 |
| 4 第一个手机平台 | 按第 12 节第 1 条的选择，做全部页面、扫码和密钥存储扩展 | 真机上按原型逐项验收。阶段 2 的场景在真机上全部走通 | 2–3 周 |
| 5 中转和推送 | 部署 `iroh-relay` 和 `peregrine-push`，接访问控制回调和该平台的推送 | 关掉开发期公共中转，只用自建中转连通。App 被挂起时收到审批提醒，点开直接进对应会话 | 1 周 |
| 6 其余平台 | 另外两个平台的打包、扫码、密钥存储和推送渠道 | 同阶段 4 | 每个 1 周左右 |

## 14. 风险

- **nsh 很新**：2026 年 10 月建仓，目前 v0.8.1，几乎每周发版，API 还会变。锁定版本，升级单独验证。
- **鸿蒙**：依赖社区平台，nsh 官方不测试，许可证尚未标明。阶段 0 确认能跑之前，不承诺鸿蒙。
- **iroh 刚到 1.0**：iOS 后台恢复、鸿蒙编译要靠阶段 0 实测。
- **中转成本**：走中转的流量费用随用户增长，靠访问控制和限流管住。
- **离线**：Peregrine 退出或 Mac 睡眠时手机只能显示离线，要等 Host 搬进后台进程。

## 参考

- Orca：[中转说明](https://github.com/stablyai/orca/blob/main/cloud/README.md)、[手机端文档](https://orca.dev/docs/mobile)、[手机端依赖](https://github.com/stablyai/orca/blob/main/mobile/package.json)
- Antumi：[手机端设计](https://github.com/flyhero/antumi/blob/main/docs/MOBILE.md)、[中转代码](https://github.com/flyhero/antumi/blob/main/packages/core/src/bridge-server.ts)、[手机端依赖](https://github.com/flyhero/antumi/blob/main/packages/mobile/package.json)
- T3 Code：[T3 Connect 内部设计](https://github.com/pingdotgg/t3code/blob/main/docs/internals/06_t3-connect.md)、[远程访问](https://t3.codes/docs/remote-access)、[手机端依赖](https://github.com/pingdotgg/t3code/blob/main/apps/mobile/package.json)
- iroh：[1.0 发布](https://www.iroh.computer/blog/v1)、[添加中转](https://github.com/n0-computer/docs.iroh.computer/blob/main/add-a-relay.mdx)、[iroh-relay 配置](https://github.com/n0-computer/iroh/blob/main/iroh-relay/src/main.rs)
- nsh：[仓库](https://github.com/longbridge/nsh)、[用 Rust 写应用](https://nsh.dev/docs/rust/)、[推送模块](https://github.com/longbridge/nsh/blob/main/crates/nsh-extra/src/push/mod.rs)、[鸿蒙支持的回复](https://github.com/longbridge/nsh/issues/2201)、[鸿蒙平台](https://github.com/huacnlee/nsh-platform-harmonyos/blob/main/README.zh-CN.md)
