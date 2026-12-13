# 插件市场的签名、审核与 Worker 安装

2026-12-12 · 本地协议和安装回归已运行，公开市场与原生审核界面尚未开放。对应[后续规划 §2](EXTENSION_AFTER_M6.md#2-插件市场)。首轮只用本地 Git 测试仓库、临时密钥和[团队流程](../examples/plugins/team-workflow/)，不发布到公开市场，不给正式构建配置测试信任根。

## 0. 当前实现和复验

**正式客户端仍只接受本机授权的 Worker。** 正式构建没有测试信任根，不能用市场自报的公钥、目录里的标记或本地伪造的来源信息启动市场 Worker。以下验收在 macOS arm64 的测试构建中运行。使用本机临时 Git 仓库、临时配置档、两把独立的 Ed25519 密钥和示例插件，全程不调用模型。真实沙箱调用使用成品中的 Node 26.15.0。

| 部分 | 当前证据 |
|---|---|
| [固定提交](../crates/peregrine/src/extensions/catalog/market_snapshot.rs) | 仅读取本地完整仓库中固定的 40 位提交和原始 Git 对象。验证对象标识、目录、文件类型和限额。工作区改动和替换引用不参与读取 |
| [离线归档](../crates/peregrine/src/extensions/catalog/market_offline.rs) | 验证同一份原始字节。拒绝链接、脚本、重复、非规范路径、可执行权限、隐藏成员和尾随归档。归档 SHA-256 用作本次离线输入标识 |
| [签名和审核](../crates/peregrine/src/extensions/catalog/market_signature.rs) | 两种输入共用签名域、身份、发布版本、权限、文件摘要、时效、审核序号和永久撤回校验。对照实际打包器指纹。仅允许 API `^1.7`、根清单、`main.mjs` 和可选的 `sdk.mjs` |
| [安装与恢复](../crates/peregrine/src/extensions/catalog/market_worker/channel.rs) | 预览和确认分别重读。撤回、换包、拒绝扩权、目录中断、写入失败、并发修改、旧凭据损坏均有回归。审核记录独立写入，卸载后仍保留。离线安装后可经同源 Git 更新并回退 |
| [宿主权限](../crates/peregrine/src/extensions/catalog/market_worker.rs) | 安装时在写锁内重新核对。对已保存的市场 Worker 读取时复核，缺少有效信任或凭据则关闭。实际以 0.1.0、0.2.0、回退后的 0.1.0 连续写入同一交接清单，待处理数量依次为 1、2、3。旧手动授权失效，撤回后拒绝调用 |

测试格式使用上限 18 MiB 的未压缩 GNU/USTAR，只允许普通、无执行位的成员。根部三个文件为 `listing.json`、`release.json` 和 `reviews.json`，分别为含 `name`、`source`、`version` 的目录条目、作者信封和审核信封。插件文件在 `package/` 下。离线和 Git 的 `source` 必须与作者签名完全相同。此格式只用于验证流程。随包目录及发行脚本输出的 `testlab.tar`、`zentao.tar` 继续走现有安装路径。

```sh
export PEREGRINE_DATA_DIR="$(mktemp -d)" PEREGRINE_NO_KEYCHAIN=1
cargo test --locked --offline -p peregrine --lib extensions::catalog::market_ -- --include-ignored
```

2026-12-12 上述 31 项通过。归档 6 项、固定提交 7 项、签名 12 项、安装和恢复 6 项。其中 1 项显式启用沙箱 Worker。未验证真实远程仓库拉取、后台定期刷新、正式密钥轮换或原生 UI。未向公众发布插件。以下为长期设计，实施状态以上表为准。

## 1. 首轮范围

用户在「设置 → 插件 → 市场」选择团队流程。宿主先核对作者签名，再查市场对**这个版本、这份内容**的审核结论，最后由用户授权。三步分别回答谁发布、谁批准上架、这次允许读写什么。任一步未通过都不执行包代码。审核员在仓库外审核和签发记录，桌面端不持有私钥，也没有「仍然安装」入口。

- 沿用原生 Git 市场和同仓库目录。仅放行受信市场中的原生 Worker，首批限定已启用严格沙箱权限的 API `^1.7`。旧版 Worker 有隐式网络和进程权限，不能沿用这条路径。后续 API 逐版评估。禁止混装其他清单、启动脚本、依赖安装步骤或额外文件。
- 首轮在 macOS 隔离验收，Linux arm64 复测同一流程后再开。Windows 运行验收挂起，在预览、确认、运行三处均拒绝市场 Worker。其他未经验证的平台默认关闭。沙箱失败绝不降级。保留现有本地开发、文件夹安装和声明式市场安装，直接 Git、npm、Claude 和 Codex 市场不能借此安装 Worker。
- 本轮验证分发与恢复，不扩展 Worker API，不接入 Test Lab，不做 WebView。只保证本示例的数据格式前后兼容。代码回退不会把用户数据恢复到历史时刻。

## 2. 现有路径与改动位置

| 位置 | 当前行为 | 拟改动 |
|---|---|---|
| [catalog.rs](../crates/peregrine/src/extensions/catalog.rs) 的 `read_market`、`MarketCatalog::inspect` | 原生目录检查 Git 提交和同仓库路径，预览拒绝 Worker | 目录只做发现。将 Worker 交给专用校验器，返回不可由 UI 构造的已验证凭据。非 Worker 维持原规则 |
| `cached_market`、`update_source` | 目录可复用一天，部分刷新失败可用旧缓存 | 浏览允许缓存。安全决策单独强制刷新，失败不使用旧审核结果完成安装 |
| `prepare_worker_review`、`install_reviewed_worker` | 只接受同一本地绝对路径，复核暂存文件，清除回退记录 | 保留本地分支。市场分支要求同源凭据，保存一份前版，校验通过才切换 |
| [settings.rs](../crates/peregrine/src/extensions/settings.rs) 和 [worker_ui.rs](../crates/peregrine/src/extensions/settings/worker_ui.rs) | 市场预览已走 Worker 授权入口，回退仍走普通 PluginConfirm | 用安装、更新、回退三种意图替代布尔值。市场 Worker 回退也走权限确认，先校验撤回再判「最新」 |
| [worker.rs](../crates/peregrine/src/plugins/worker.rs) | `Files::digest` 计算打包内容，`fingerprint` 复核安装目录，`acquire` 检查授权 | 分开保留这两个摘要。启动与复用进程都检查来源凭据、已知撤回和本地指纹 |

## 3. 签发协议 v1

### 3.1 信任与职责

测试入口显式传入只读信任表，按精确 HTTPS 市场 URL 绑定市场名称、审核公钥、允许的插件 ID、作者公钥和显示名称。标识 `keyId` 取原始 32 字节 Ed25519 公钥的 SHA-256 小写十六进制。角色不得共用密钥。作者名称来自本地表，禁止采用市场自报的姓名、公钥或「已审核」标签。没有信任项的自定义市场仍可用于原有声明式插件。正式版默认空表，测试入口只在测试构建可用。

作者用打包产物签名。审核员复算包摘要并核对作者、清单、所有源文件、依赖、扩展点、权限用途及升级和回退的数据兼容性，记录审核人、时间、理由及测试结果，独立决定通过、暂缓或撤回。任何改包都要新版本、新签名和新审核。审核密钥只签审核快照。测试密钥按次生成，私钥只驻留测试进程内存。

### 3.2 仓库与字节格式

保留 `.peregrine-plugin/marketplace.json` 中的 `plugins` 列表。样例条目如下。签名材料在包目录外，审核文件与目录同在一个 Git 提交，避免把提交号签进生成该提交的文件。

```json
{"name":"team-workflow","source":"./plugins/team-workflow","version":"0.1.0","workerRelease":"releases/team-workflow/0.1.0.json"}
```

`workerRelease` 相对 `.peregrine-plugin/`。签名文件和固定路径 `.peregrine-plugin/reviews.json` 都是三字段 JSON 信封 `{keyId, payload, signature}`，后两项是标准带填充 Base64。签名输入是固定 ASCII 域、一个零字节和解码后的原始 payload 字节。域分别为 `peregrine.release.v1`、`peregrine.reviews.v1`。使用 [RFC 8032 Ed25519](https://www.rfc-editor.org/rfc/rfc8032.html#section-5.1)，Rust 可复用依赖树已有的 ring。先按用途和预置公钥验签，再严格解析 UTF-8 JSON，不对重排后的 JSON 验签。拒绝未知字段、重复键、重复 ID 或版本、非法编码和越界数值。信封分别限 64 KiB 和 1 MiB。

作者 payload 示例，尖括号为占位符。

```json
{
  "market":"https://example.invalid/team/market.git",
  "entry":"team-workflow","source":"./plugins/team-workflow",
  "id":"example.team-workflow","version":"0.1.0","api":"^1.7",
  "digest":"<包 SHA-256>",
  "capabilities":["automation:read","changes:read","storage:own"]
}
```

- 在固定提交上读取普通 Git blob，拒绝路径穿越、链接、子模块、特殊文件、大小写碰撞与未声明文件。清单、main 和全部 files 必须恰好覆盖包目录。路径按 UTF-8 字节序排序，分隔符为 /。每项依次写入 u64 小端路径字节数、路径、u64 小端内容字节数、原始内容，流式计算 SHA-256。与 `Files::collect(package, &[])` 和 `Files::digest` 对齐，最多 127 个文件、单文件 8 MiB、总计 32 MiB、清单 256 KiB。安装目录另算 `fingerprint`，它还包含目录和类型标记。
- 原生清单严格解析，逐项比对 ID、SemVer、API、排序去重后的权限、内容摘要、来源和目录条目。钩子、页面和入口也在清单原始字节内。对照 Git 对象和暂存快照，不能只读 HEAD 文本或只核对 main。网络拉取走受限的 HTTPS Git，不递归子模块，不运行仓库脚本、过滤器或 Worker。测试用本地仓库只替代传输层。
- 审核 payload 为完整快照。每项的 `releaseHash` 是作者原始 payload 的 SHA-256。审核按作者密钥和该摘要定位，同名同版本不够。一个条目可以同时保留多个历史版本。

```json
{
  "market":"https://example.invalid/team/market.git",
  "sequence":42,"issuedAt":1797033600,"expiresAt":1797120000,
  "releases":[
    {"id":"example.team-workflow","version":"0.1.0","authorKeyId":"<作者 keyId>",
     "releaseHash":"<作者 payload SHA-256>","status":"approved"}
  ]
}
```

### 3.3 时效与撤回

时间为 UTC 秒，要求 issuedAt ≤ 当前时间 < expiresAt，测试有效期最多 24 小时。每个市场独立持久化已验证的最大序号和快照摘要，拒绝更低序号、同序号不同内容、同版本换包。成功刷新立即记录，取消安装、卸载和回退都不能降低序号。只接受 `approved`。缺项或 `pending` 视作未审核，`withdrawn` 作为永久撤回记录保留，重新上架须换版本。未知状态拒绝。序号与过期检查参考 [TUF 更新流程](https://theupdateframework.github.io/specification/latest/#detailed-client-workflow)，本方案没有实现完整 TUF 或独立在线时间戳。首次连接仍可能拿到有效期内的旧快照。

**测试期已安装副本的处理建议**　收到有效撤回或有效快照取消批准时，停止对应进程，禁止新调用、重启及回退到该版本，保留设置、数据和会话。可显式换到仍获批准的版本。刷新失败不视作撤回，已有副本可用到上次审核到期，到期暂停并提示重试。启动、手动检查、到期前后台刷新，调用时本地复核时效。旧结果不能覆盖新撤回。损坏的本地信任记录保留原件，拒绝运行并提示恢复。停用、卸载始终可用。

**正式发布前另定**　由谁维护信任表、审核与复核分工、密钥轮换和紧急吊销、离线宽限期及已安装副本的处置。评估独立时效服务和签名元数据更新方案。未经决定不发正式信任根。

## 4. 预览、确认和恢复

1. 浏览时可显示上次有效的签名和审核结论及同步时间。未验证时不显示成功标记。点安装、更新或回退，重新拉取审核快照并锁定目标。验证结果包含市场、条目、路径、提交、作者信封、审核序号、目标包摘要和本地指纹。凭据由专用模块创建，禁止只传一个 trusted 布尔值。
2. 首装逐项授权。更新只勾新增能力，未变化项列明，删除项即时收回。可选钩子和入口沿用现有逐项规则，变更不自动批准。取消更新不触碰当前版本。严禁跨市场、跨作者、跨路径、跨插件类型覆盖。普通更新只接受更高版本，相同版本不同摘要拒绝。
3. 确认前在锁外再次刷新审核，检查目标仍一致，变化则丢弃授权草稿并重新预览。回退针对保留的旧包和原始签名，用**最新**审核快照验证，无需旧提交仍在市场列表。必须重新勾选全部目标权限，观察钩子和可选入口恢复为未选。不能恢复旧会话的手动授权。
4. 在 `Library::update` 内对照预览时的安装实例、版本、启停、范围、授权和最新审核记录。为目标新建 release 目录，重验内容和指纹。写入当前版本与其凭据，同时更新 `plugin_previous`。成功更新仅保留前一版，成功回退消耗回退记录，再升级走正常更新。保留本次安装的 storage、设置、范围及启停状态。更新后重建入口授权代次，停止旧进程并让旧引用失效。卸载清除回退记录，重装分配新数据目录。
5. 下载中断、拒绝授权、磁盘失败或竞争修改只清理临时目录。原子写入 library.json 成功才切换，重启时只按已提交记录恢复，清理孤立目录时保护当前、上一版和备份引用。独立生效的安全撤回不随失败回滚。旧记录用可选字段兼容，来源是市场的 Worker 缺凭据一律拒绝。

## 5. 界面与验收

[统一原型 · 市场](../design/peregrine-prototype.html?marketReview=list#market-worker-list) · [安装](../design/peregrine-prototype.html?marketReview=install#market-worker-install) · [更新](../design/peregrine-prototype.html?marketReview=update#market-worker-update) · [回退](../design/peregrine-prototype.html?marketReview=rollback#market-worker-rollback) · [撤回](../design/peregrine-prototype.html?marketReview=withdrawn#market-worker-withdrawn) · [中断](../design/peregrine-prototype.html?marketReview=interrupted#market-worker-interrupted)

沿用插件页、Worker 权限弹窗与卡片。列表区分未审核、已撤回和签名异常，确认页分列作者、市场、目标版本和权限。无确认时裸按 Enter 无动作。审核工具条只用于原型。用户通过原型后才接入应用 UI。

| 阶段 | 验收证据 |
|---|---|
| A · 离线签名协议 | 临时 Git 仓库与双密钥。原包通过，替换入口、清单、版本、权限、作者、审核、来源和快照序号均失败。与 Rust 打包摘要对照 |
| B · 宿主和授权 | 隔离库测试缓存过期、检查后撤回、并发修改、拒绝扩权、停用与卸载、缺凭据及平台限制。验证预览和失败路径从未启动代码 |
| C · 分发和恢复 | 测试市场发布 0.1.0，模拟 0.2.0 新增通知。下载中断后原版可用，批准更新后用真实沙箱 Node 验证交接数据。回退重验权限，旧会话保留、手动授权失效。检查重启、写入失败及撤回后停止调用 |
| D · 原生 UI | 一个隔离实例核对宽窄窗、明暗主题、鼠标与键盘、焦点和动效。模拟市场故障，不调用模型。离线脚本和 HTML 演示不计作原生验收 |
