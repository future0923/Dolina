# M4 插件界面：侧栏入口和插件页

详见[插件自定义界面设计评审稿](PLUGIN_UI_ARCHITECTURE.md)。文中区分当前 Worker 组件、宿主业务模板和拟议的独立页面接口，说明热更新及 Test Lab、禅道迁移顺序。

本页也记录[第三批：底栏状态项](#第三批底栏状态项)和[第五批：输入框入口](#第五批输入框入口)。

当前已开放 **M4 侧栏插件页的本地安装**：在「设置 → 插件 → 从文件夹或 git 安装」选择本地 `^1.4` 插件文件夹，按项确认侧栏入口。市场、Git 远程地址和 npm 不开放 Worker 安装。可用 `--features ui-test` 和 `PEREGRINE_PLUGIN_UI_PREVIEW=1` 启动独立的内置样例；普通启动不会自动添加样例。

## 你在应用里会看到什么

| 场景 | 谁负责 | 行为 |
|---|---|---|
| 从侧栏进「项目看板」 | Peregrine | 侧栏「插件」分组、页面标题、插件来源和导航由宿主绘制。切到其他对话不受影响。 |
| 内容、筛选和刷新 | 插件提供数据，Peregrine 绘制 | 第一批组件使用统一字号、颜色与键盘行为。用户点按钮才会发对应动作，插件不能替用户发送对话或打开任意网址。 |
| 插件出错 | Peregrine | 仅在该页展示「这个插件页面出错了」及「重试」；不保留可触发的旧树，不影响其他插件和会话。 |
| 项目失去授权 | Peregrine | 从侧栏撤下入口。若页面已打开，立即撤回数据与动作，只保留说明及「管理插件」，不能靠重试恢复权限。 |

原型：[项目看板](../design/peregrine-prototype.html?m4review=board#m4-plugin-board) · [多个插件页](../design/peregrine-prototype.html?m4review=many#m4-plugin-many) · [出错与重试](../design/peregrine-prototype.html?m4review=error#m4-plugin-error) · [授权撤回](../design/peregrine-prototype.html?m4review=revoked#m4-plugin-revoked)。右下角切换条只用于原型审核。侧栏「插件」分组可折叠，默认最多显示 3 个页面，其余收进「展开其余 N 个」；当前打开的页面总是可见。

## 开发协议

- Worker 用 `api: "^1.4"`，在 `contributes.views` 中登记最多 8 个页面，只有 `surface: "sidebarPage"`，对应路线图的侧栏入口和页面组合。现有 `^1.3` 不增加页面；`^1.4` 支持桌面从本地安装，以及 CLI 的 `validate` / `pack` / `run … view`，尚不支持桌面调试和 CLI `watch`。
- SDK `serve({ views })` 把 `ui.render({view})` 分给该视图的 `render(host)`。用户明确选择某个按钮后，宿主检查它来自本次视图树且为启用状态，才发 `ui.action({view,action})`，用返回的**整树**替换当前树。第一批先不加通用输入事件和增量补丁。
- M4 第一批树节点是 `Stack/Row/Text/Heading/Badge/Button/List/ListItem/KeyValue/EmptyState/Callout` 的语义数据。主进程校验上限 **256 KiB、2000 节点、16 层**和字段类型，拒绝已知组件的未知属性、重复动作、超限数据。未知组件变为不可操作占位，子树一起丢弃。没有 HTML、WebView、CSS、任意 URL、内核指令或 Agent 操作字段。
- `Button.action` 是当前插件页面里的动作 ID，不是 shell 命令或者全局命令。禁用、被占位屏蔽和没有出现在树上的动作均不能发送。开发预览每次显式 `view … [action]` 在同一个本机 Worker 里先渲染再验证动作，临时宿主数据不用正式安装目录。插件 Worker 依然是可信本机代码，不是系统沙箱。

```sh
cargo build -p peregrine
node script/peregrine-plugin.mjs validate examples/plugins/project-board
node script/peregrine-plugin.mjs run examples/plugins/project-board --trust-local-code view board
node script/peregrine-plugin.mjs run examples/plugins/project-board --trust-local-code view board toggle-open
```

## 原生接线与边界

1. 验收构建只加载随源码编译的样例包，不从项目目录或用户安装目录执行代码。宿主不授予样例任何接口权限，进程数据放临时目录。五个样例入口用同一个 Worker 协议，不连接任何外部服务。
2. 页面动作和异步结果绑定项目、页面、当前渲染代次；新打开的页面不会接收前一个页面的结果。按钮必须来自当前树且处于启用状态。撤回时清空旧树中所有可操作内容，关闭页面时停止其 Worker。
3. 后台渲染与派发各限 3 秒；原生 UI 一次只处理一个动作，宿主决定加载和错误状态。主题、布局和焦点由 GPUI 绘制。
4. 上述是独立的内置预览；下面的正式本地安装统一使用安装快照和逐页权限。两种入口都由同一个 GPUI 渲染器绘制。

本批不调用模型。隔离 macOS 窗口验证侧栏与插件页：初始显示 3 条样例任务、裸回车不启动动作、筛选调用真实 Node、刷新、展开后切换页面、收起与返回对话。GPUI 回归另覆盖模拟错误后的真实重试、撤回时隐藏旧动作、窄窗和运行中结果失效。

## 第二批：第三方侧栏页面授权

- **安装：** 仍只从明确选择的本地文件夹安装本机代码插件。沿用已有宿主权限确认，在同一清单追加「侧栏页面 · 可选」。每个入口默认不勾；不勾也能安装，且不会因安装而启动或渲染页面。原型样例不请求其他宿主权限，不连接网络。
- **更新：** 按页面 ID、显示标题和放置位置比较新旧清单。没变的沿用允许或拒绝；新增和改名的入口需重选，默认关闭；已移除的入口不保留授权。「保留旧版」不改文件和权限。批准更新后，旧页面树和动作都作废，不将旧树交给新版。
- **管理：** 在「设置 → 插件 → 我安装的」展开插件卡片的「页面权限」。每个入口独立关闭，立刻移除侧栏项；已打开的页面收回内容和操作，只留说明和「管理插件」。重新打开需明确确认，不影响插件数据或其他权限；不写入历史对话或记忆。
- **范围：** 页面跟随插件的全局或项目范围。首次安装有页面的插件时，若工作区已有当前项目，默认限定为该项目；没有当前项目则沿用「所有项目」。页面不继承「只在手动开启时」的对话授权。页面权限不赋予插件任何额外的主机能力，也不是系统沙箱。

原型入口：[安装前](../design/peregrine-prototype.html?m4access=install#m4-access-install) · [更新新增入口](../design/peregrine-prototype.html?m4access=update#m4-access-update) · [管理与撤回](../design/peregrine-prototype.html?m4access=manage#m4-access-manage)。

落地：授权记录存于 Worker 的受审版本，页面 ID、标题、放置位置与授权代次一起绑定到安装快照。打开、动作和异步结果都复核授权和项目；撤回、停用、卸载、更新或改作用域会使旧句柄失效。页进程独立于同插件的其他页、命令和钩子，关闭页面时停掉其 Worker；同插件已授权的数据路径不因关闭入口改变。项目内没有可用入口时不显示「插件」分组。

**2026-12-07 验收（不调用模型）**：单一隔离 macOS 窗口，从本地文件夹安装 0.1.0（不勾选，侧栏无入口），再在卡片授权看板并执行筛选；更新到 0.2.0 时先保留旧版，再勾选新增「构建状态」，打开真实 Worker 页面并刷新。撤回构建页后原地只剩说明和管理入口，看板仍在；在同一窗口调整窄窗，并重启验证只恢复已授权看板。GPUI 和真实 Node 测试另覆盖卸载、过期确认、撤回再允许不复活旧句柄、拒绝未显示动作和不同项目不可见。全量回归 162 项，单独真实 Worker 9 项通过。

这一批验收时尚未开放远程 Worker 安装和系统沙箱，当时也未接入正式禅道。消息卡片、任务来源及输入框入口的后续记录见下文。

## 第三批：底栏状态项

- 在本地 `^1.4` 清单的 `contributes.statusBarItems` 声明至多四项，每项包含 `id`、`title` 和本插件声明的侧栏页面 `view`。安装或更新确认会列出与该页相连的底栏项；给已获准的页面增改底栏项，必须重新批准页面。撤回、停用、卸载或离开项目时隐藏状态，不移除数据。
- SDK `serve({ statusBarItems })` 按 ID 返回 `{ text, tone, detail? }`，返回 `null` 表示隐藏。只接收纯文本、宿主定义的颜色和 4 KiB 内的有效数据；不接收动作、网址或 HTML。点击只导航到同一个已批准的页面。
- 只从可见项目会话的当前分栏取快照，整窗最多展示八项；单项正常时可在宽窗口显示文字，其余情况放在紧凑菜单，极窄时优先保留对话用量。失败只在菜单标「暂不可用」。普通轮询约每 30 秒，单项执行上限 1.5 秒；状态进程不获授任何宿主能力，与页面、命令和钩子隔离。仍是本地可信进程，**不是 OS 沙箱**。

```sh
node script/peregrine-plugin.mjs validate examples/plugins/build-status
node script/peregrine-plugin.mjs run examples/plugins/build-status --trust-local-code status build
```

[示例插件](../examples/plugins/build-status/) · [普通原型](../design/peregrine-prototype.html?m4status=normal#m4-status-normal) · [紧凑](../design/peregrine-prototype.html?m4status=compact#m4-status-compact) · [错误](../design/peregrine-prototype.html?m4status=error#m4-status-error) · [撤回](../design/peregrine-prototype.html?m4status=revoked#m4-status-revoked)。

## 第四批：任务来源与消息卡片

[禅道独立插件原型](../design/peregrine-prototype.html?zt=page#zt-page) · [历史写回卡片原型（模拟）](../design/peregrine-prototype.html?m4zentao=card#m4-zentao-card)

### 在应用里使用

1. 在「设置 → 插件 → 从文件夹或 git 安装」选择独立仓库里的 [plugin 目录](../../peregrine-zentao/plugin/)，按需要允许侧栏页面和输入框入口。
2. 打开「侧栏 → 插件 → 禅道」或插件卡片上的「去连接」。0.9.1 只填浏览器里的禅道地址、账号和密码，地址带不带 `/zentao/` 都可以。建议使用 HTTPS。密码首尾空格保留。成功登录后所有项目共用这个连接。连接设置支持取消、重新登录和断开。断开后保留已有草稿及对话中的副本。
3. 「我的待办」显示指派给当前账号的未结束事项，支持按类型筛选和标题搜索。输入 `588` 并等待片刻或按回车，会同时查 Bug、任务和研发需求。`Bug 588`、`任务 588`、`需求 663` 查询指定类型，范围由禅道账号权限决定，包含已关闭事项。窄窗选中事项后进详情，用「返回列表」返回。
4. 「交给 Agent」新建一条草稿。也可以从输入框「＋ → 来自插件 → 禅道…」选择事项，附入当前草稿。两处都附上正文和可用截图，发送由用户确认。点当前草稿里的禅道事项可回到详情。连接已断开或插件停用时，草稿仍可打开已保存的文字。
5. 如需写回 Bug，在对话卡片核对账号、Bug 编号、操作和说明后点「确认写回」。一次确认只对这次操作生效。连接设置不需要打开开关或预填编号。任务和研发需求仍然只读。

### Worker 协议与安全边界

- `taskConnection: "sharedPassword"` 表示共享登录。早期只读来源和按项目连接的旧来源保留原有语义。禅道 0.9.1 使用 Worker API `^1.9` 的 `task.writeAuthorization: "perAction"`。其他插件未声明时继续按原来的连接范围限制和确认规则执行。
- 同一插件的 `composerSource` 通过 `taskSource: "zentao"` 指向已授权的任务来源。两个入口共用连接和查询规则，分别受贡献项授权控制。`tasks.lookup` 接收 `{ id, kinds }`，返回与类型顺序对齐的详情或 `missing`、`denied`、`unknown`。只有服务明确返回未找到或禁止访问时才分别显示对应原因。
- 禅道使用网页登录会话，Cookie 只保存在内存，同一有效会话可复用。宿主校验安装快照、当前授权、连接修订、事项类型和编号。编号查询、待办和详情共用连接。列表和详情分别缓存。
- macOS 使用系统钥匙串保存密码，正常连接不回退到明文文件。新连接先验证再替换。旧连接断开后不能继续访问，旧缓存会清理，迟到的查询不能覆盖当前结果。已发送到对话的附件副本保留。系统密码删除失败会在后续保存或断开连接时重试。
- 桌面组合可为已审核来源静态链接 Rust 适配器。未注册该来源时走 Worker。已有注册但指纹不匹配时会阻止请求。两条路径都使用宿主的连接及确认接口，详见[禅道连接与请求](../../peregrine-zentao/docs/ZENTAO_PLUGIN_IMPLEMENTATION.md#44-凭据和会话)。
- `tasks.image` 只读当前事项列出的图片。插件使用同源的禅道文件读取路由，宿主再校验图片格式、大小和连接版本。每条最多 4 张 PNG/JPEG/WebP，每张最多 2 MiB。不可用的图片会提示，正文仍可放进草稿。

### 通用消息卡片

- 在已声明的页面下绑定 `contributes.messageBlocks: [{ "id": "report", "title": "构建报告", "view": "build" }]`，要求 `^1.5`。安装确认会列出卡片权限；已有页面新增或改动卡片，要重新确认。每个插件最多 4 个卡片贡献，每轮最多调用 8 个已批准卡片。
- SDK `serve({ messageBlocks: { report: { render, action } } })`。普通项目单聊回答成功后调用 `render({ agent, turn }, host)`，不传消息正文、附件或路径。返回 `null` 不出卡；否则返回 `{ text, tree }`，其中 `text` 是至多 4 KiB 的纯文字回退，`tree` 是宿主组件树（含 `quote`）。响应最大 32 KiB，沿用既有字段、动作去重和节点校验。
- 卡片内只有本次实际显示且可用的动作能进入 `action(id, event, host)`；返回新快照整张替换。不暴露发消息、打开网址、读凭据等宿主动作。Worker 每次限 3 秒、无宿主能力；任意本机代码仍不是 OS 沙箱。读取失败可点「重试」；动作结果不明不自动重试。
- 卡片本地存入 `message-blocks.json`，按回复位置和正文摘要匹配，不进模型上下文。重启可回放；停用、卸载、撤回或版本代次不匹配时仅保留快照，按钮收回。

```sh
node script/peregrine-plugin.mjs run examples/plugins/build-status --trust-local-code message report
node script/peregrine-plugin.mjs run examples/plugins/build-status --trust-local-code message report details
```

### 早期验收记录

这些记录保留各次测试时的插件版本和授权方式。0.9.1 的逐次确认需按当前实现单独验收。

- **真实模型 + 模拟禅道（macOS 隔离实例）**：从文件夹安装并允许侧栏页、测试连接、同步 4 条、按任务/Bug 筛选、生成带 Bug 4812 的未发草稿。Pi（DeepSeek-Flash / Qoder）准确复述 200 万行 CSV、3 分钟超时和峰值 3 GB。裸回车与「先不写」不提交；编辑说明后明确确认，模拟服务只收到一次解决请求；停用插件后侧栏入口和写回动作消失，历史说明仍可见。重启后回放已写回卡片；模拟断线能看缓存，窄窗口点详情再返回列表；恢复连接点「重试」，已解决的 Bug 从待办消失，其余 3 条仍可用。
- **当时的离线回归**：`node --test ../peregrine-zentao/plugin/worker.test.mjs` 用真实 Node Worker 和本机模拟 HTTP 覆盖错误凭据、待办范围、同号不同类型、已关闭事项、无权限、截图、断线及写回拒绝。
- **截图与独立插件卡片复验（2026-12-08）**：最新隔离 macOS 实例升级禅道到 0.2.0、安装构建状态示例并授权。详情预览 PNG、交给 Agent 后草稿有文字和图片，两者均等用户确认后发送。真实 Pi（Magpie 的 GPT-6.2 Sol 路由）回复只在像素里出现的 `7391`，原生 Pi 记录确认是 `image/png`。裸回车不触发；点「查看构建详情」得到新组件树；停用时只剩文字历史。编辑说明后写回本机模拟服务一次，正式禅道未写入。

## 第五批：输入框入口

本地 Worker 使用 API `^1.6`。在 `contributes.views` 中声明 `surface: "composerButton"` 或 `"composerSource"`；ID 对应 SDK 的 `serve({ composerActions: { [id]: { run, list, select } } })`。按钮仅在明确点击时运行 `run(host)`；来源打开后调用 `list(host)`，宿主显示可搜索的列表，选中一项后只将该项 ID 传给 `select(id, host)`。返回 `null` 不修改草稿；支持文字（8 KiB），或带文件名与 base64 数据的 PNG/文件（解码后 2 MiB）。不接受本机路径、发送动作或草稿读取。

- 安装时默认不勾，更新新增或改变的入口须重新审阅。「设置 → 插件 → 我安装的 → 输入框入口」可逐项关闭，已经接受进草稿的内容保留。退出对话或取消后，迟到结果不能进入其他草稿。普通 Worker 操作每次最多 10 秒，不授予宿主能力；此限制不是系统沙箱。
- 第三方入口只出现于单聊；跟随插件启停和项目/手动会话范围。宽窗最多直出两个第三方按钮，超过两个或窗格不超过 480 时进「+ → 来自插件」。语音是独立内置插件，关掉后不显示麦克风，也不改变系统授权。电脑控制不占输入框入口：操作期间输入框上方显示「正在操作 · 应用」和「停止控制」，应用授权在对话里按应用询问，「始终允许」的应用在「设置 → 电脑操控」管理。
- [快速截图样例](../examples/plugins/screenshot/)从文件夹安装，勾选「截当前窗口」后调用；仅实现 macOS，调用系统截图且只选属于 Peregrine 进程的窗口。不会自动发送。Windows/Linux 可使用通用 Worker 入口，但没有这个样例的原生捕获实现。
- [禅道插件](../../peregrine-zentao/plugin/)用 `taskSource` 把输入框来源指向同一插件里已授权的任务页。通过插件自己的只读连接附上事项和截图。

**离线验收（隔离数据，不调用模型）：** 工作区测试与 GPUI 原生界面回归通过。另单独验证真实 Node Worker 的逐项授权与撤回、宽窄切换、按钮加附件、裸回车不选中、方向键选择填入草稿、已有附件不随撤权删除、语音独立停用。

**真实 Pi + 模拟禅道（2026-12-08）：** `real_pi_reads_image_from_zentao_composer_source` 在隔离 GPUI 原生界面中，从「添加 → 禅道待办」搜索并选择 Bug 4812，确认一条任务和一张 PNG 进草稿、没有自动发送。手动发送后，真实 Pi（`magpie/auto/gpt-6.2-sol`）读出只出现在图片像素中的 `7391`，出站记录正好有一张 `image/png`。输入框选入的事项不产生写回卡，模拟服务写回计数为 0。

**macOS 真截图（2026-12-08，不调用模型）：** 用独立 AppKit 测试小窗运行仓库的真实截图 Worker；返回 720 × 544 PNG，验证像素属于该测试窗。没有关闭正在使用的 Phone QA，也未启动第二个 Peregrine 验收实例；正式包自身的系统屏幕录制授权仍未验收。

### 对话中的出处与记忆引用

声明式插件可在 `contributes.knowledgeBases` 中声明包内目录 `path` 或公开 HTTPS 文档 `url`。安装审核会显示地址。确认安装后，宿主下载并索引文档。资料更新后，可以在知识库设置重新建索引。Agent 执行知识库检索时，查询和返回片段沿用宿主的项目及插件权限。

「参考了」从已发送的知识库片段和本轮成功的知识库、记忆工具结果生成，重新打开对话时从原始记录重建。打开出处时，宿主根据知识库配置解析原始网页或本地文件，并重新检查项目和插件授权。「标为不对」保留本轮原记录，把当前条目移入候选并保存反馈。用户可以在记忆设置里重新确认。

### 独立禅道插件

从 0.7.0 起，任务来源的 MCP 工具 `propose_writeback` 接收 Agent 在工作完成并验证后的写回提议。工具读取指定 Bug，将提议保存到当前会话的临时目录。正常回复结束后，宿主消费该提议，将说明和操作保存为待确认卡片。查询状态或解释工单可以直接回答。用户也可以在带 Bug 附件的原消息菜单中选择「写回禅道…」。

0.9.1 在卡片上逐次确认。卡片显示写入账号，支持编辑说明、加备注，以及按当前状态解决或重新激活。选择「重复 Bug」时填写的是要关联的另一条 Bug 编号。确认后宿主重读记录、复验授权，插件再提交并核对新增操作历史。状态冲突时需重新查看事项。超时、断开或回执不明确导致结果未知时，请先到禅道核对，重启后也不会自动重发。

**历史验收范围。** 下文的正式写回测试使用旧版「允许写回」开关和指定 Bug 限制。0.9.1 已删除这两项设置。已有连接与审核快照绑定，升级后按提示重新授权或重新连接。

2026-12-08 正式服务验收使用新建的专用 Bug 27072。真实 Codex 在 GPUI 窗口查标题时未出卡；下一轮调用提议工具后出卡，点击确认追加备注，测试回读禅道历史核实。插件另在同一条 Bug 验证了解决、重新激活以及对应操作历史。

插件 0.6.0 按禅道开源版的登录和我的工作接口实现只读连接。包内只需要 `main.mjs`、`sdk.mjs` 和清单，使用 Peregrine 的 Worker 运行时和 Node，无需额外部署服务。更新已安装旧版时，重新审阅变更的侧栏和输入框入口后，在「连接设置」保存这个插件的独立账号。[登录实现](https://github.com/easysoft/zentaopms/blob/master/module/user/control.php) · [我的工作](https://github.com/easysoft/zentaopms/blob/master/module/my/control.php)

- **正式禅道**：通过原生应用连接 HTTP 服务。当前账号的待办为 0 条。编号 `588` 返回同号的 Bug、任务和需求。另核对已关闭的需求 `663`，以及窄窗返回和输入框仅附入草稿。正式服务的数据用于只读验收。
- **真实 Pi 与本机模拟禅道**：输入框查询并选择 Bug 4812 后，事项和 PNG 一起进入草稿。手动发送后 Pi 读出只在图片像素中出现的 `7391`，出站记录含一张 `image/png`。模拟写回计数为 0。
