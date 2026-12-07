# Peregrine 实现步骤与原型待办

**第三阶段主流程已验收。** Pi / Codex 桌面入口已实现，同项目真实模型在 Mac 原生窗口各自重开并续聊。**第四阶段已接入 OpenCode 和 Gemini CLI**。OpenCode 的登录、版本、斜杠命令和计划进度条已有原生验收记录；Gemini 的真实流式回复与同会话续聊见文末。Kimi 等后续方言尚未接入。

本文是实施和验收清单；存储布局与模块边界以[架构文档](ARCHITECTURE.md)为准，界面以[已审核的统一原型](../design/peregrine-prototype.html)为准。保持 Rust + GPUI。第二阶段不重做侧栏，也不改原型。总览、会话移交、其他 Agent 以及已审原型中尚未落地的细节，一并列在下方待办，不挤占本阶段范围。

**模型验收：** 按 [测试模型选择](../AGENTS.md#测试模型选择) 执行。固定场景和边界可用模拟或离线测试；真实服务商与原生续聊用已配置模型短测。区分并记录两种验收结果。

## 第二阶段：Peregrine 管会话，Pi 继续管自己的原生记录

### 2.1 建会话索引

- [x] 在 [`agent_core::ConversationStore`](../crates/agent_core/src/store.rs) 实现不依赖 GPUI 的存储。写入 `conversations/<id>/meta.json`，记录稳定会话 ID、标题、所属项目、创建时工作目录、Agent ID、原生恢复引用和创建/更新时间。项目配置继续使用 `projects.json`。
- [x] 元数据带格式版本并原子写入；损坏或不支持的记录单独报告、保留原文件。临时目录测试已覆盖写入、重读、更新及损坏隔离，应用继续使用 `PEREGRINE_DATA_DIR`。

### 2.2 只读导入已有 Pi 会话

- [x] [启动扫描](../crates/peregrine/src/store.rs)复用平铺 / 项目子目录布局和已有项目归属规则。导入只写 Peregrine 元数据，按 Agent 与原生 ID（缺失时用规范化路径）去重，不按标题去重。
- [x] 反复扫描或重启复用同一个 ID；保留项目归属、原工作目录和可见性规则。同一条旧会话只显示一次；导入失败仍可从 Pi 文件打开。临时目录测试覆盖重复 ID、同名不同会话、原生文件改名与损坏记录回退。

### 2.3 让新建、重开和恢复走同一套记录

- [x] [发送与登记](../crates/peregrine/src/session.rs)：首次发送时登记，Pi 报告原生引用后更新同一条；空草稿不登记，重开浏览不新增条目、不更改更新时间。传输首次写入失败时回滚未提交的登记。
- [x] [侧栏查询与合并](../crates/peregrine/src/store.rs)以及 [Agent 原生恢复](../crates/agent_pi/src/history.rs)：由记录选择 Agent 和原生会话，保留创建时工作目录；新对话使用当前主目录。找不到原生文件或原生 ID 不符时保留本地记录、拒绝发送，不改为新对话。
- [x] [阶段日志与重放](../crates/agent_core/src/stage.rs)：用户发消息后的阶段写入 `conversations/<id>/stages/`，临时日志清理不会触及；Pi 原生历史为主，审批按原工具调用合并，同一轮不会同时追加原生与重放两份内容。

### 第二阶段验收

- [x] **旧对话**：在单独的「多目录演示」验收实例中，平铺和分目录各打开一条由已配置真实 Pi 模型生成的历史。退出重开后仍各显示一条，ID、原工作目录和浏览前后的排序时间不变；续聊前原文件 SHA-256 不变，续聊后两条都接上各自上一轮，并写回各自原会话。
- [x] **新对话**：用已配置的真实 Pi 模型验收跨目录 `@`、首条消息、空草稿、重启和同一原生会话续聊。用本地模拟模型触发 Pi 的实际审批，允许后只执行一次；重开时审批与工具各显示一次，不再询问。
- [x] **失败场景**：用隔离文件夹移开原生会话、损坏另一个索引。实机确认缺失历史可读本地日志，尝试发送保留草稿且没创建新会话；损坏索引不被覆盖，仍可从 Pi 原文件打开，其他历史不受影响。
- [x] **交付门槛**：34 项工作区测试及应用构建通过。实机回归侧栏、项目菜单、亮暗外观和同窗口窄窗操作；未修改原型和既有交互设计。

## 第三阶段：同一个项目能分别开 Pi 和 Codex 对话

1. **先接运行层。** 实现 `agent_codex` 的适配层和协议驱动，接入现有注册表。验证检测、新建、流式回复、停止、恢复和真实审批结果；Pi 和 Codex 的运行选项独立，不把 Pi 的模型或权限状态套给 Codex。
2. **再接原型里的入口。** 对照[新对话 Agent 选择](../design/peregrine-prototype.html#agent-picker)和[智能体设置](../design/peregrine-prototype.html#agents)。已审核的状态直接还原；如果真实协议要求新增状态或改变交互，先更新统一原型并审核。已有对话不在这期切换 Agent。
3. **最后双 Agent 联调。** 在隔离的测试项目中分别验证 Pi 和 Codex 的审批、回复和重开续聊。可用模拟覆盖可重复的审批和故障场景；用已配置的真实模型短测两者各自的回复和原生续聊。核对项目归属、Agent 标记和恢复目标不串。检测不到 Codex 时不挡 Pi，也不偷偷用 Pi 替 Codex 跑。

**做完的标志：** 同一个项目能开 Pi 和 Codex，两条对话退出重开后都能找回并各自续聊。达到这个标志，再做用真实状态驱动的总览。

### 第三阶段进度与验收记录

- **3.1 运行层**：[Codex app-server 适配和驱动](../crates/agent_codex/src/lib.rs)已接入[注册表](../crates/peregrine/src/agents.rs)。模型目录和权限按 Agent 隔离，Codex 只按服务端确认的 thread ID 恢复；恢复目标不符时拒绝发送，不改跑 Pi，也不新建替代会话。
- **真实模型短测**：使用隔离的 `CODEX_HOME`、项目及应用数据，检测到本机 Codex CLI，读到账号就绪和模型目录；真实模型流式返回标记，关闭进程并从会话索引重开后，仍在相同原生 thread 回忆并返回第一轮的标记。未修改用户配置、未续写现有会话。
- **原生协议 + 模拟模型**：`bash script/test-codex-protocol.sh` 驱动真实 app-server。命令被允许后标记文件只写一行；拒绝后文件不存在；流式回复可停，并可重开原 thread。文件修改和额外权限的卡片只验证了原型，未做桌面实机验收。
- **离线及构建**：`cargo test --workspace` 通过 44 项测试，含同项目双 Agent 索引去重、默认 Agent 回退、设置持久化、恢复 ID 不符、审批决策和实时/重放一致；`cargo build -p peregrine` 通过。
- **3.2 原型已审核、入口已实现**：Codex 不提供「每次改文件和运行命令前都问」；改稿只保留[真实权限模式](../design/peregrine-prototype.html#agent-modes)，从 Pi 切到 Codex 时说明自动模式如何执行。[Codex 审批](../design/peregrine-prototype.html#codex-approval)只读显示原动作，不编辑命令或附加拒绝说明；按钮按服务端提供的决定显示，包括[本会话允许同类请求](../design/peregrine-prototype.html#codex-approval-session)、[文件修改](../design/peregrine-prototype.html#codex-file-approval)和[仅本轮授权](../design/peregrine-prototype.html#codex-permission-approval)。Rust 已接入草稿选 Agent、已有对话锁定、各自的模型和思考强度、智能体探测/重检、安装入口、启停与默认设置，以及只显示原生决定的审批卡。智能体设置显示不同安装状态，不会把未接入驱动的候选项当成可运行。并发步进器明示尚未接入。
- **3.3 真实双 Agent 联调（GPUI 无头）**：[测试](../crates/peregrine/src/workspace/agent_tests.rs)用隔离项目、隔离模型目录和已配置的真实模型，从应用输入框分别向 Pi / Codex 发消息。关闭测试窗口并释放两个进程后重建窗口，从索引依次打开两条记录；两者各自回忆了第一轮的不同口令，项目、Agent、会话 ID 与原生恢复目标均正确。没有使用用户现有会话。
- **3.3 模拟模型联调（GPUI 无头）**：`bash script/test-agent-approvals-ui.sh` 在真实 Pi、Codex CLI 上触发审批；卡片打开后直接回车不会批准，Tab 导航后回车各批准一次，Codex 只写入一行验证标记。独立的 `script/test-codex-protocol.sh` 另外覆盖拒绝不写文件、停止和原生重开。无模型 UI 测试覆盖设置往返保留草稿、菜单不默认执行、主动选 Codex 后加载正确目录，以及同窗口缩到 900×560 后设置页仍可见。
- **Mac 原生窗口实机验收（真实模型）**：从同一隔离项目侧栏重开 Pi 和 Codex，分别用各自的真实模型续聊；两条均回忆起各自不同的口令，保存的两条记录仍指向各自原生会话。已发送对话的 Agent 菜单只保留管理入口。
- **Mac 原生窗口交互对照（无模型 / 审批帧夹具）**：同一窗口在 1440×900 和 900×560 点间调整，检查亮暗、跟随系统、窄窗分屏及设置滚动。验证 Agent / 模型菜单打开后直接回车不误选，设置往返不丢草稿；重检期间按钮禁用，缺少 Codex 仍能新建 Pi 对话。修正 Agent 菜单勾选位置、无障碍名称、安装命令栏尺寸、以及改默认 Agent 后复用空标签仍带旧 Agent 的问题，已在原生窗口复验。命令、文件修改、额外权限三种卡用协议帧夹具走查待审、Tab / 数字 / 鼠标、只读命令和审批消退反馈；夹具不执行命令、不写文件、不授权网络。真实 CLI 的命令执行结果由独立的模拟模型测试验证。未实际安装候选 Agent，动画未逐帧计时。

## 第四阶段：通用 ACP，先接一个，再用方言扩展

**前提：** 第三阶段达标。多 Agent 的注册、选择、独立运行选项和恢复已经用 Pi + Codex 验证过，ACP 才开工，不与第三阶段并行改同一套底座。

按[架构文档](ARCHITECTURE.md)新增 `agent_acp`：一个通用的无 IO `AcpDriver`，每个 Agent 一份 `AcpDialect` 和适配层。Claude Code 仍按架构走 `agent_claude`，不在本阶段。

**参考实现：** [Antumi](https://github.com/flyhero/antumi) 的 `packages/core/src/agents/acp/`（`acp-driver.ts`、`acp-dialect.ts`）已用同样的「通用驱动 + 方言」接了 Gemini、OpenCode、Kimi、Cursor 等十多个 Agent，并为每家录了真实 CLI 的收发记录。下面的做法和各家差异按它 2026-12 的 main 分支整理。照搬做法和教训，不照搬 TypeScript 结构；版本号和行为在接入时用自己的录制重新确认。

### 4.0 接入顺序

1. **OpenCode 先接。** Antumi 里它能原生恢复（`session/load`）、整份复制（`session/fork`），模型和思考强度走会话配置项，能完整走一遍 Peregrine「重开后续聊」的主路径；它的免费模型不用登录服务商，便于录制和真实短测。
2. **Gemini CLI 第二。** 旧版本的 `session/load` 回放时序不可靠（gemini-cli#29707）；本机 0.72.0 的隔离验证见文末，首版以该版本为基线。
3. **Kimi Code 第三。** Cursor 这类有私有请求（模型列表、提问、计划）的放到最后。

### 4.1 补齐共用模型

- [x] **计划 / 待办条目。** ACP 的 `plan` 更新在 [`ItemKind`](../crates/agent_core/src/model.rs) 里没有对应项。按架构文档补 `Todos`，每次整份替换而非追加；没有计划的 Agent 不受影响。
- [x] **工具调用的补充信息。** ACP 工具调用带 `kind`（读、改、执行、搜索等）、`locations` 和 diff 内容。给 [`Tool`](../crates/agent_core/src/model.rs) 补上类别、涉及路径和改动，界面先沿用现有工具卡；需要新样式时先改原型再审核。
- [x] **消息内容块。** [`UserMessage`](../crates/agent_core/src/driver.rs) 支持文本、文件引用和图片。ACP 将 `@` 文件引用映射为资源链接，并将图片映射为原生图片内容块。
- [x] **审批选项映射。** ACP 权限请求带一组选项（`allow_once`、`allow_always`、`reject_once`、`reject_always`），映射到 [`ApprovalChoice`](../crates/agent_core/src/model.rs) 的允许、本会话允许、拒绝，只显示 Agent 给了的选项；「总是拒绝」暂不提供入口。拒绝回 Agent 给的 `reject_once`，没有就回 `cancelled`（Antumi 一律回 `cancelled`）。
- [x] **拒绝理由。** ACP 的回复里没有理由字段，Antumi 记录的 OpenCode、Gemini、Kimi 收到拒绝都会直接结束本轮。用户填了理由，就在本轮结束后作为下一条消息发出；没填不发。

### 4.2 通用驱动 `AcpDriver`

- [x] **握手。** 复用 `needs_handshake`：`initialize` → 方言声明了认证方式时 `authenticate` → `session/new`、`session/load` 或 `session/resume`，之后才接受 prompt。只接受协议版本 1，其他版本报错说明，不猜。客户端能力 `fs` 读写和 `terminal` 都声明为 false，文件和命令由 Agent 自己执行。会话 ID 由 Agent 在 `session/new` 的回复里给出，收到后再写入索引的原生引用。启动超时按 60 秒（OpenCode 先起自己的服务、加载服务商模型才应答）。
- [x] **恢复方式按能力选。** 声明了 `sessionCapabilities.resume` 且方言偏好时用 `session/resume`（不必整段回放），否则在声明 `loadSession` 时用 `session/load`；`session/resume` 报读取失败时退回一次 `session/load`。方言可以认出「会话已丢失」的错误，按原生会话缺失处理：保留本地记录、拒绝续聊、说明原因，不悄悄开新会话。
- [x] **日志与重放。** ACP 没有最终的整段消息，所有增量都要写进阶段日志（图片字节去掉）。恢复时 Agent 回放的历史（消息、思考、工具调用）在会话就绪前到达，不进日志、不生成条目，历史以本地阶段日志为准，同一轮不出现两份；就绪后的模式通知等照常处理。
- [x] **收发映射。** `session/update` 的消息、思考、工具调用及其更新、计划、可用命令、当前模式、配置项、用量进 `apply`；未知的更新类型记一条提示后跳过。权限请求进 `respond`；`session/prompt` 的 `stopReason` 生成本轮结果和完成信号，`cancelled` 记为已停止。
- [x] **选项。** Agent 返回的 `configOptions` 里有对应类别（模式、模型、思考强度）就用 `session/set_config_option`，否则用 `session/set_mode` / `session/set_model`。可选值以 Agent 当前会话报告的为准，不把别的 Agent 的选项套过来；切换失败把错误显示出来并回到原值。
- [x] **停止。** 先以取消回复所有未答复的权限请求，再发 `session/cancel`；宽限 2–3 秒仍未结束就终止进程（Antumi 的做法），下次发消息时恢复会话。
- [x] **一次一轮。** ACP 默认不能在运行中插话，描述里 `steer` 为否；运行中的消息排队等本轮结束。
- [x] **只读。** Agent 有原生只读模式就用。没有的就锁在「逐项询问」，由驱动自动拒绝写文件的权限请求；发现 Agent 自己切出了只读对应的模式，取消当前轮。两种都做不到的 Agent 不提供只读和只读参考目录。
- [x] **多目录，按优先顺序。** Agent 声明 `sessionCapabilities.additionalDirectories` 时放进会话的 `additionalDirectories`；否则用它的启动参数（Gemini `--include-directories`、Cursor `--add-dir`）；都没有时，只能在首条消息前列出其余目录的绝对路径（Antumi 对 Gemini、Kimi 也附了这段说明），这时不提供只读参考目录。

### 4.3 方言要覆盖的差异

第一版的 `AcpDialect` 只放首个 Agent 真用到的字段，接一个 Agent 加一点，不提前照搬 Antumi 的全部字段。

| 差异 | Antumi 记录的例子 | 处理 |
| --- | --- | --- |
| 权限模式的叫法 | Gemini `default` / `autoEdit` / `plan` / `yolo`；Kimi `default` / `plan` / `auto` / `yolo`；OpenCode 的模式就是它的主 Agent，自带的 Plan 仍会跑 shell。 | 方言给出模式映射。OpenCode 缺的只读、自动、全部放行，由适配层在启动环境 `OPENCODE_CONFIG_CONTENT` 里加专用 Agent，不改用户的配置文件。 |
| 模式通知 | Gemini 用 `[MODE_UPDATE] <mode>` 文本块报告模式变化，空闲时也会发。 | 方言认出后只更新状态，不显示成回复。 |
| 工具名和输入 | Gemini 的工具 ID 是 `<注册名>__<调用 ID>`，没有原始输入；Kimi 用 title 当工具名；OpenCode 在 kind 旁另给 name。 | 方言从 ID、title、locations 推出工具名和要展示的输入，推不出就按 kind 显示。 |
| 提问和计划走权限请求 | Kimi 的 `AskUserQuestion`、`ExitPlanMode`；Gemini 的计划审批（title 以 `Requesting plan approval for:` 开头）；Cursor 用自己的方法。 | 方言转成 `Question` 或计划审批。方言还没处理计划审批的 Agent 不提供「规划」模式，认不出的请求按普通审批显示。 |
| 用量 | Gemini 的输入 token 含缓存读取。 | 方言标记，统计时扣除。 |
| 登录 | OpenCode `opencode-login`、Cursor `cursor_login`；Gemini 读 `~/.gemini/settings.json` 的认证类型，再看 OAuth 凭据或 `GEMINI_API_KEY`，从 Finder 启动时要从登录 shell 读这个变量。 | 适配层判断是否已登录；Peregrine 不代为登录，未登录时给出终端命令。 |
| 版本 | Antumi 要求 Gemini CLI 0.66.0 以上；OpenCode 区分 1.x 和 2.x。 | 适配层限时问版本，过旧时提示升级、不启动。 |

### 4.4 入口和界面

- [ ] **方言与适配层。** 按 4.0 的顺序为每个 Agent 写方言和适配层（定位、版本、登录判断、模型目录、启动参数和环境），加入 [`AgentKind`](../crates/peregrine/src/agents.rs)。
- [x] **模型目录。** Antumi 起一个短进程，`initialize` 加 `session/new` 后读会话配置项里的模型。先确认这样会不会在 Agent 自己的历史里留下空会话；会留下就改为打开会话后再读，不污染用户的历史。
- [x] **界面状态先过设计。** 需要登录、版本过旧、Agent 自带的斜杠命令列表、计划进度条已在[统一原型](../design/peregrine-prototype.html)审核通过，并已在应用里还原；Agent 选择和智能体设置沿用 A1、A2 的已审设计。

### 第一版不做

Antumi 有、但 Peregrine 第一版不做：向 Agent 注入 Peregrine 自己的 MCP 服务、运行中插话（`_meta.steering`）、回退到某条消息、子 Agent、表单提问（`elicitation/create`）、额度用尽识别与换账号、代管服务商密钥。需要时再补对应的方言字段。

### 第四阶段验收

- [x] **录制 fixture：** 照 Antumi 的录法，用真实 CLI、隔离的配置目录和假密钥，把服务商地址指向本地脚本化模型（可扩展 `dev/mock-openai.mjs`）录下收发帧；也可用 OpenCode 的免费模型录真实回复。替换会话 ID、UUID、临时路径和时间，同目录写一份录制说明，记下 CLI 版本、录法和观察到的差异。
- [x] **离线驱动测试：** 覆盖流式回复、思考、工具调用、计划、审批允许 / 拒绝、停止时的取消和恢复。逐帧对比聊天条目，验证实时与重放一致，恢复时回放的历史不重复。
- [x] **模拟边界：** 不支持恢复、`session/resume` 失败退回 `session/load`、不支持附加目录、认证失败、取消后进程不退出被终止、进程中途退出、未知的 `session/update` 类型。
- [x] **真实服务商：** 在隔离项目里短测新建、流式回复、一次真实审批、停止。OpenCode 已验证原生续聊；Gemini 验证重开后能看到历史，原会话仍在时在同一会话续聊，找不到原会话时不静默新建。验收记录注明真实和模拟各覆盖了什么。（Gemini 的审批、停止和会话丢失见文末 2026-12-06 补充验收。）
- [x] **不串、不挡：** 同一项目同时开 Pi、Codex 和 ACP Agent 的对话，退出重开后各自找回，Agent 标记、模型和权限不串；检测不到某个 ACP Agent 时不影响其他 Agent。
- [ ] **扩展到其他方言：** 后续 Agent 各自只新增方言、适配层和录制 fixture；需要改 `AcpDriver` 通用逻辑时，先回归已有 Agent 的 fixture。

### 第四阶段进度与验收记录

本节记录第四阶段的 OpenCode 首接；Gemini CLI 的后续接入与验收见文末。勾选的条目以 OpenCode 为准，Kimi 等后续方言尚未接入。

- **4.1 共用模型**：[`model.rs`](../crates/agent_core/src/model.rs) 新增 `ItemKind::Todos`（整份替换）和 `Tool` 的 `kind`、`locations`、`diffs`；[`driver.rs`](../crates/agent_core/src/driver.rs) 的 `UserMessage` 增加 `references`，新增 `Record::Queue` 和 `ChatDriver::queues`，[`state.rs`](../crates/agent_core/src/state.rs) 增加 Agent 报告的斜杠命令；[`text.rs`](../crates/agent_core/src/text.rs) 解析 `@` 引用，应用里只把存在的文件作为引用发送。新字段都有默认值，Pi、Codex 的测试和重放不受影响。工具卡沿用现有样式。
- **4.2 驱动**：[`AcpDriver`](../crates/agent_acp/src/driver.rs) 无 IO，只说协议版本 1，`fs`、`terminal` 均声明为 false。恢复优先 `session/resume`，失败时退回一次 `session/load`；会话丢失时报告原因，不新建会话。就绪前的历史回放不写日志，其余增量都写；`restore` 只读本地日志，即使会话自己的日志从握手之后开始也能完整重建（Peregrine 首条消息时才登记会话，握手记在全局阶段目录）。选项优先用 `configOptions`，切换失败时回到原值。停止时先以取消回复未答复的请求，再发一次 `session/cancel`；[`Session::stop`](../crates/peregrine/src/session.rs) 在 OpenCode 的 3 秒宽限后仍在运行就终止进程，下次发消息时恢复。运行中的消息由驱动排队，停止或进程退出时还给输入框。没有原生只读的 Agent 锁在「逐项询问」，驱动自动拒绝写入请求，Agent 自行切出只读时取消本轮。多目录优先放进 `additionalDirectories`，否则在首条消息前附一段不显示的目录说明。拒绝理由在本轮结束后作为下一条消息发出。
- **4.3、4.4 OpenCode**：[`opencode.rs`](../crates/agent_acp/src/opencode.rs) 的方言只含 OpenCode 用到的字段。只读、自动、全部放行通过 `OPENCODE_CONFIG_CONTENT` 注入 `peregrine-readonly`、`peregrine-auto`、`peregrine-bypass` 三个主 Agent，与用户已有的同名环境变量合并，不改配置文件；同时关闭自动更新。2.x 以下报「版本过旧」并给出升级命令；启动超时 60 秒。模型目录由 `OPENCODE_DB=:memory:` 的短进程读取，已确认不在 OpenCode 历史里留下会话；未登录（`-32000`）时返回空目录。[`AgentKind::OpenCode`](../crates/peregrine/src/agents.rs) 已加入注册表并移出候选列表；模型菜单的思考强度改按模型报告的档位显示。
- **录制（OpenCode 2.4.4）**：用[录制器](../crates/agent_acp/examples/record.rs)驱动真实 CLI，XDG 目录全部隔离，录了 12 份 fixture，说明见[录制说明](../crates/agent_acp/fixtures/opencode-recordings.md)。其中 9 份用 `dev/mock-openai.mjs` 模拟模型，3 份用 OpenCode 默认免费模型。会话 ID、UUID、路径和时间均已替换。
- **离线及模拟测试**：[`tests/opencode.rs`](../crates/agent_acp/tests/opencode.rs) 有 11 项，逐帧检查录制里 Peregrine 发出的每一帧都是驱动当时要求的，并验证实时与重放的条目、标题、用量、模型和模式一致。[`tests/edges.rs`](../crates/agent_acp/tests/edges.rs) 有 18 项脚本帧测试，覆盖协议版本、认证失败、resume 失败退回 load、不能恢复、无附加目录、`@` 引用、一次一轮与停止归还草稿、先取消请求再 cancel 且进程被杀后状态正确、进程中途退出、未知更新、计划整份替换、非原生只读、自行切出只读、审批选项、拒绝未提供的请求、选项切换失败回退、启动时模式被拒、重试提示去重。`cargo test --workspace` 通过 77 项，`cargo test -p peregrine --features ui-test` 通过 23 项，`cargo build -p peregrine` 通过。
- **真实模型（免费模型）**：录制器在隔离 XDG 中完成新建、流式回复、思考、一次真实命令审批（`echo PEREGRINE_OK`）、新进程 `session/resume` 后回忆口令，以及长回复中停止（约 20ms 后返回 `cancelled`）。真实 CLI 的 `--catalog` 探测列出 10 个免费模型。
- **同项目三个 Agent（GPUI 无头，真实模型）**：[`real_models_resume_in_same_project`](../crates/peregrine/src/workspace/agent_tests.rs) 加入 OpenCode。隔离项目、`PEREGRINE_DATA_DIR`、`CODEX_HOME`、Pi 目录和 OpenCode 的 XDG 目录，Pi、Codex 使用复制的已配置模型，OpenCode 用免费模型。三者从输入框各发一条只读消息，关窗、释放进程后从索引重开并续聊，各自答出不同口令；OpenCode 用 `session/resume` 原生续聊。三条记录的项目、Agent 和恢复目标都正确，没有续写用户已有的会话。这次联调发现会话日志从握手之后开始时重开看不到历史，已修复并补了回归测试。
- **4.4 已审界面（2026-12-04）**：[统一原型的审核入口](../design/README.md)覆盖四组状态。[`host.rs`](../crates/peregrine/src/host.rs)、[`pane.rs`](../crates/peregrine/src/pane.rs) 和 [`settings.rs`](../crates/peregrine/src/settings.rs) 共用登录和升级提示、固定终端命令及重新检测。会话被拦截时留住草稿，不创建历史，不自动发送。OpenCode 斜杠菜单用内存目录探测到的列表作为初值，会话命令优先；键盘或鼠标选择只填入，不发送，也不默认选中。[`session.rs`](../crates/peregrine/src/session.rs) 和 [`timeline.rs`](../crates/peregrine/src/timeline.rs) 将运行计划固定在输入区上方，展开向上，完成或停止后只在轮末留一行可展开摘要。计划在离线重放时按原轮次归档。
- **Mac 原生 UI（模拟）**：用 [`dev/mock-opencode-acp.mjs`](../dev/mock-opencode-acp.mjs) 切换登录失败、版本过旧和恢复就绪，验证对话、设置、重新检测和草稿保留；实测斜杠过滤和方向键选择、输入区计划展开和 Esc 收起、完成与停止后轮末摘要。验证深色、浅色和同一实例 930×600 窄窗。没有在用户的终端执行真实登录或安装。另有 [GPUI 无头回归](../crates/peregrine/src/workspace/agent_tests.rs)，覆盖拦截草稿、斜杠只填不发、计划实时与重放归档一致。最终 `cargo test --workspace` 通过 77 项；`cargo test -p peregrine --features ui-test` 通过 26 项、2 个需隔离环境的用例默认跳过；`cargo build -p peregrine` 通过。
- **Mac 原生 UI（真实）**：用 OpenCode 2.4.4 的 Big Pickle 免费模型，隔离项目、`HOME`、XDG 和 Peregrine 数据目录。空对话先按 `/` 即看到真实目录（含 `/init`、`/review`），再发一轮最小流式回复；关掉对话页、从侧栏重开，在原会话问回相同口令。日志确认有 `session/resume`，两轮都以 `end_turn` 结束。真实审批和停止见上面的真实 CLI 录制，没有在原生窗口重复跑。
- **没覆盖**：
  - 登录、版本过旧和计划更新的原生 UI 验收使用模拟 ACP；没有执行真实登录和升级，真实 OpenCode 录制中也没有出现计划更新。
  - 停止后进程迟迟不退、被宽限期终止的情形只有驱动层的离线测试，`Session` 的宽限计时没有自动化测试。
  - 只能拿到当前模型的思考强度档位，其他模型切换后才知道。
  - 需要登录和版本过旧没有真实录制。
  - Kimi 等后续方言还没接；Gemini CLI 的接入见文末。

## 原型已设计、Rust 尚未完整落地的清单

以下按仓库里的统一 HTML 原型和当前 Rust 源码对照。**未做**是没有对应功能；**部分**是已有入口、基础功能或底层能力，但仍缺原型里的行为；**仅演示**是 HTML 有可见交互，但用模拟数据或假结果，落地时必须接真实能力。本表是排期与验收清单，不表示功能已经实测通过，也不要求把原型假数据带进应用。

### 会话与工作区（统一索引后）

| 编号 / 功能 | 当前缺口 | 怎么验收 |
| --- | --- | --- |
| W1 · 全局搜索 / 命令面板 | **已实现**。两处搜索入口和 `⌘K` 打开同一面板，按标题或项目名搜会话索引，合并已打开的会话；显示最近六条匹配及匹配的应用命令。输入框默认聚焦，但不预选结果。 | 两处搜索和快捷键打开同一面板；能打开未在标签栏里的历史，也能新建、关闭标签、拆分、切侧栏/审查、打开命令日志。不默认选中或执行结果。 |
| W2 · 会话右上角「…」 | **已实现并原生验收**。支持向右拆分、关闭其他标签、复制会话文件路径、重命名和归档。归档后可从侧栏恢复，保留原 Agent 历史。 | 裸按 Enter 不选中菜单操作；关闭其他标签只影响目标窗格；保留独立的标签右键菜单。 |
| W3 · 从指定消息分叉 | **已实现并原生验收单阶段 Pi / Codex 分叉**。Pi 按当前叶节点复制所选轮次之前的祖先；Codex 按精确的原生轮次分叉。消息与附件回到可编辑草稿，不自动发送；原记录不变，新分支可独立续聊。其他 Agent 和多阶段会话暂不开放。 | 重复文字和既有分支祖先走离线回归；Codex 带图分叉及真实续聊见 2026-12-06 记录。 |
| W4 · 整份复制的可见反馈 | **已实现单阶段 Pi 整份复制**。原生确认来源说明、侧栏及标签标记、独立 ID、原标签保留和重启后单独打开副本；复制后原会话文件校验值不变。多阶段会话不提供可执行的整份复制，以免只复制最后一段。 | 与 W3 一起回归；确认两份会话互不影响。 |
| W5 · [排队／引导当前轮](../design/peregrine-prototype.html#steer) | **Pi 和 Codex 已接入原生引导和应用队列**。运行中回车或点发送即排队，空草稿时按钮为停止；`⌘↵` 直接引导。输入框上方的队列可逐条引导、删除、编辑、移到最前，或暂停和恢复自动发送；输入不会重播已有队列行的动画。已有 OpenCode 队列机制不变。 | 开一轮长任务，验证输入不抖、单条引导不新开轮也不影响草稿、暂停后待发条目不丢且不自动发送，恢复后按调整后的顺序发送。 |
| W6 · 后台完成通知可直达会话 | **已实现**。未展示的会话完成后标记未读并提示；打开总览或设置时，被遮住的对话也算未展示。关闭的后台标签保留到读完，通知可以直接重新打开原会话。 | 非当前会话完成时，点通知回到对应的标签或重开会话；阅读后清掉未读，不抢当前输入焦点。 |

**W1 验收（不调用模型）**：[实现](../crates/peregrine/src/workspace/palette.rs)和[无头测试](../crates/peregrine/src/workspace/agent_tests.rs)覆盖项目名、标题、去重、空结果、六个命令、明确选择和草稿保留。Mac 原生窗口用隔离索引和本地重放记录，在同一窗口验证 1440×900 深色与 900×560 浅色、两处点击及 `⌘K`、无选择回车、方向键选中并滚动、打开侧栏未显示的旧会话、鼠标打开结果、打开命令日志和 Esc 返回。工作区测试 77 项通过，UI 测试 30 项通过、2 项需要隔离模型环境的用例默认跳过；原生验收构建通过。

### Agent 选择、管理与总览（接通 Pi + Codex）

| 编号 / 功能 | 当前缺口 | 怎么验收 |
| --- | --- | --- |
| A1 · [新对话选 Agent](../design/peregrine-prototype.html#agent-picker)及[各自权限](../design/peregrine-prototype.html#agent-modes)、[各自模型](../design/peregrine-prototype.html#agent-model) | **已实现并走查 Mac 原生窗口**。草稿可换 Agent，模型和思考强度按 Agent 独立，权限差异有提示；已发送的对话从[会话菜单](../design/peregrine-prototype.html#agent-menu)进入 A6 交接或设置，不会直接替换 Agent。 | 第一条消息前可以换，发送后不能直接换；模型、思考强度、权限和 Agent 标记来自本会话。 |
| A2 · [智能体设置](../design/peregrine-prototype.html#agents)和[重新检测](../design/peregrine-prototype.html#agents-checking) | **已实现并走查 Mac 原生窗口**。使用真实路径、版本、登录/模型探测，提供启停、默认、重检和复制安装命令。显式点「在终端里安装」才交给终端，不伪造安装结果；没有驱动的候选项不可运行。安装提示核对了 [Pi](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/README.md)、[Codex](https://developers.openai.com/cookbook/examples/codex/using_goals_in_codex)、[Claude Code](https://code.claude.com/docs/en/setup#install-with-npm)、[Gemini CLI](https://geminicli.com/docs/get-started/installation/)、[OpenCode](https://opencode.ai/docs) 的上游说明。 | 用真实探测更新分组，完整展示检测中、空和失败状态；停用不妨碍看历史；不让默认指向不可用项。安装命令只在用户明确操作时交给终端；不要把原型右侧的命令日志当交互 shell，也不宣称未接的 Agent 可用。 |
| A3 · [常规 → 外观](../design/peregrine-prototype.html#settings-general) | **已实现并走查 Mac 原生窗口**。设置里有跟随系统、浅色和深色，`⌘,` 打开设置，Esc 返回对话并保留草稿。 | 切成浅色后可从设置回到跟随系统；重启保留选择，跟随模式下系统改变能实时反映；Esc 返回对话不丢草稿。 |
| A4 · 设置并发和全局排队 | **已实现**总上限、每类 Agent 上限与 FIFO 等待队列。原生在总上限为 1 时验证了两条独立 Pi 对话的排队与自动开跑；无头回归验证待处理占名额、不同 Agent 受总量与各自限制、启动失败归还草稿。 | 全局队列管多条对话的启动；W5 只管同一对话的后续消息。 |
| A5 · [三列总览](../design/peregrine-prototype.html#overview) | **已实现**。三列由真实会话状态驱动；`⌘⇧O` 打开，Esc 返回。直接审批复用原请求，提问跳回对话；并发提示已接 A4。[异常退出待处理卡](../design/peregrine-prototype.html#next-failure)已审核并在原生窗口用隔离进程退出验证。 | 异常卡定位原消息，标为已处理不重试、不删除历史；审批卡不重复决策，亮暗两色及窄窗检查布局和动效。 |
| A6 · [交接](../design/peregrine-prototype.html#handoff)、[运行中交接](../design/peregrine-prototype.html#handoff-busy)、[交接后分段](../design/peregrine-prototype.html#handoff-done) | **已实现**。Pi → OpenCode → Pi 走过模拟原生界面；Pi → Codex → Pi 用真实 CLI 和已配置模型做了无头集成验收，使用同一会话 ID，接手可续聊；交接文件写入失败时不覆盖已有文件，也不换掉原 Agent 或草稿。 | 待审批与权限收紧已在原生窗口双向对照（2026-12-06，见文末记录）。900×560 点下交接弹窗的按钮截断已修复，并完成深浅色原生复验。 |
| A7 · [交互导览](../design/peregrine-prototype.html#tour) | **暂缓**。按用户决定先不做，应用里不提供入口；原型保留设计记录。 | 恢复时重新审核导览设计后再实现。 |

**W5 / [模型反馈](../design/peregrine-prototype.html#context-feedback) 验收**：在隔离目录用真实 Pi / Codex CLI 连接本地模拟模型，验证点发送与回车入队、删除指定条目、队列里引导与 `⌘↵`、保留草稿及原生请求类型；未使用真实服务商。Mac 原生 1440×900 输入前后队列区域像素相同，900×560 验证操作按钮与模型/思考强度合并反馈。

**W5 / [附件与正文文件引用](../design/peregrine-prototype.html#steer-attachments) 验收**：原生单窗口对照 1440×900 深浅色、900×560 深浅色。队列中正文保留可点击的文件标签，图片、视频、文本和普通文件在下一行展示，窄窗附件换行；检查了图片放大、切换到视频、打开正文引用，以及编辑消息时还原全部附件和引用标签。引导发出后的气泡保留内联引用，重开会话仍能点击预览；裸按 Enter 不关闭预览，Tab 聚焦关闭按钮后才可用 Enter 关闭。无头用真实 Pi / Codex CLI 对接本地模拟模型验证原生引导同时保留路径和附件；未调用真实服务商。

#### A5 / W6 验收记录

- [实现](../crates/peregrine/src/workspace/overview.rs)和[无头测试](../crates/peregrine/src/workspace/agent_tests.rs)：用 OpenCode 录制帧覆盖卡片状态、初始回车不审批、已关标签通过通知重开并清除未读；用 Pi 提问帧验证「去回答」打开原会话且不代答。
- **Mac 原生 UI（模拟）**：用隔离目录和 [OpenCode 模拟进程](../dev/mock-opencode-acp.mjs)对照原型。同一窗口实测 1440×900 深色三列与 900×560 浅色堆叠、空状态、键盘和鼠标审批、卡片迁移、点击顶部完成通知返回原会话并移走已读卡。直接回车不发送审批，主动选择后只有一条审批回复。模拟进程未运行卡片里的命令，没有调用真实模型；动画未逐帧计时。
- **离线和构建**：工作区测试通过；`ui-test` 通过 28 项，2 项需隔离模型环境的用例默认跳过；Mac 原生验收构建通过。

### 输入区、审查和视觉细节（可独立排期）

| 编号 / 功能 | 当前缺口 | 怎么验收 |
| --- | --- | --- |
| P1 · 添加图片或文件 | **已实现**。图片缩略图可放大和切换；视频显示封面和时长，可在 macOS 内播放；文本显示摘要和全文；其他文件按路径发送。已发送消息可重开预览。 | macOS 宽窄窗用本地图片、文本和真实视频验证预览；发送使用模拟 OpenCode，已核对图片内容块，不计为真实模型兼容性通过。 |
| P2 · [语音输入](../design/peregrine-prototype.html#voice-permission) | **已接入 macOS 端侧识别**。只有系统允许麦克风和语音识别后才录音；检测不到端侧能力时失败，不回退到云端。成功结果插到同一会话的草稿光标，取消或失败不修改草稿。 | [打包与验收](./MACOS.md)。已用模拟语音在 macOS 原生窗口走查授权说明、拒绝、录音、完成、取消和失败；真实麦克风和端侧语言资源需用户授权后单独验收，不调用聊天模型。 |
| P3 · [对话内的模型／压缩反馈](../design/peregrine-prototype.html#context-feedback) | **先接 Pi 和 Codex**。Pi 读回确认的模型与思考强度；Codex 在下一轮接受所选配置后记一条说明。两者都从原生压缩完成事件显示前后用量，没报告的显示「—」；Codex 不展示原生接口不接受的压缩备注。 | 用真实模型验证过手动压缩；用离线记录验收未知用量、重开不重复。 |
| P4 · [审查面板](../design/peregrine-prototype.html#review)的暂存与 Diff | **已接实现**。同时展示索引和工作区改动，支持逐块取消暂存、全部取消、块数进度、滚动固定文件头和差异语法高亮。原生验证暂存与撤销暂存只改索引；用 2,003 行的隔离 Git 夹具验证文件定位后仍显示截断提示，且不改工作区。 | 固定文件头以及定位时的闪动仍需做原生视觉对照。 |
| P5 · 提交弹窗和结果反馈 | **已实现**。核对分支与实际提交范围；生成可编辑的 AI 说明，支持停止、撤销和重试；推送默认关闭，单独反馈。 | macOS 用模拟 OpenCode 验证生成、停止、撤销和本地提交；离线 Git 测试覆盖范围变动、推送成功和失败，未调用真实模型或线上远端。 |
| P6 · 审查里的命令日志 | **已用模拟长输出在原生窗口验证**。留在底部时跟尾，向上浏览时新输出到达不会拉回底部；切到另一个会话后不串日志。面板只展示日志，不接受命令输入。 | 需复核运行光标、亮暗和窄窗样式时，使用隔离的长输出夹具，不运行实际命令。 |
| P7 · 已有功能的视觉／操作细节 | **已接审批和问答卡离场、工具和思考过程高度过渡、流式光标、完成通知缩放与淡出**。大 Diff 与分屏关闭标签做回归，不重做原有功能。 | 锁屏时只能做 GPUI 无头交互和 Ego 原型检查。解锁后须在同一原生窗口对照亮暗、宽窄和分屏的视觉与动画；不能把这一轮的无头结果算成原生 1:1 验收。 |
| P8 · 审批和模型菜单的键盘选择 | **已回归**。初始不选中操作，直接回车不执行；方向键和数字 1–9 可显式选取。用 Pi 提问帧验证按 9 能选中第九项；模型列表已保存的勾选与键盘选择独立。 | 打开后直接回车保持当前状态。主动用方向键、数字或鼠标选择后才执行。已保存模型保留勾选。用四个以上选项验证后半段快捷键。 |
| P9 · 在草稿中调用斜杠命令 | **已在原生窗口验证**。「＋ → 斜杠命令」在现有文字和已选中文件引用之后追加 `/`，输入焦点返回草稿，可继续输入命令名，不自动发送。 | 固定流程用临时 Git 仓库的文件，先从引用候选选择文件，再操作「＋」。 |

**本轮原生验收环境**：macOS 单验收窗口，1440×900 与 900×560，使用隔离项目与 Agent 配置。Git、菜单、滚动和文件引用操作不调用模型；分叉、全局等待与交接使用 Pi 原生 CLI 对接本地模拟模型，OpenCode 用模拟 ACP。未把模拟结果计为真实服务商兼容性验收。

**本轮补充验收（2026-12-04）**：使用隔离工作目录和原生 Pi / Codex CLI，通过本地模拟模型及已配置的真实模型分别验证同轮引导、逐条取消、后续消息顺序和双向交接。真实模型输出出现了引导和两条保留消息各自的确认字样。原生压缩入口分别调用 Pi RPC 和 [Codex App Server 的 `thread/compact/start`](https://learn.chatgpt.com/docs/app-server#trigger-thread-compaction)，只有完成后才显示结果。语音继续暂缓，新功能不纳入此前的语音未提交改动。

复测：工作区 90 项通过、GPUI 常规测试 47 项通过（3 项隔离用例默认跳过）；另外手动执行了真实 Pi/Codex 端到端用例，覆盖双向交接、失败保留草稿、压缩显示且每次只记一条。原型在 Ego 验证了同轮引导不移除已有待发消息，以及演示审批结束后才能继续。**当前桌面锁屏，原生宽窄窗逐帧与焦点验收待解锁，不标为通过。**

### 下一批：从原型到验收

[已审核的统一原型](../design/peregrine-prototype.html#next-review)。审查面板复用已审设计。导览和语音不计入这批。

| 事项 | 落地与验收边界 |
| --- | --- |
| 截图直贴 | 复用附件校验、缩略图和模型限制；普通文字粘贴不变，不自动发送。一张真实剪贴板截图离线走通。 |
| 重命名、归档和恢复 | 仅改会话索引，保留原 Agent 历史；运行中和有未发送队列时不归档。离线覆盖重启及原日志不变。 |
| 正文搜索 | 搜已保存和打开的用户／Agent 消息，结果带摘要和来源；用会话及消息标识定位，不靠文本相等；默认不选中结果。 |
| 未发队列恢复 | 恢复顺序、附件和引用；启动不自动发送。需区分明确未提交的条目与发送结果未知的条目，防止重复投递。 |
| 总览异常 | 用模拟进程退出验证待处理卡及原消息定位；标为已处理不重试，也不删除历史。 |
| 审查收尾 | 以原型对照文件定位、固定头、闪动、逐块暂存；同一窗口测宽窄，核对工作区内容未变。 |
| Codex 消息分叉 | 只做单阶段且能精确定位原生轮次的会话；检验源线程不变、新线程可续聊、目标消息与附件回到草稿。 |
| 侧栏筛选、快捷键页 | 项目与状态可组合、清除后恢复全部；快捷键来自实际绑定，只提示同一生效范围的应用内冲突。 |
| 交接边界 | 用隔离审批和权限夹具确认取消原请求而不代答，不将原审批带到新 Agent。无法安全映射权限时不交接。 |

**实现与验证（2026-12-05）**：以上功能已接入应用。离线测试覆盖截图附件的缓存与恢复、会话索引恢复及原历史不变、总览异常定位和交接权限降级。隔离联调用真实的 Pi / Codex CLI 对接本地模拟模型，覆盖正文搜索和定位、重命名与归档恢复、未发队列暂停恢复、Codex 按原生轮次分叉后独立续聊，以及同轮引导和跨 Agent 交接。队列恢复涵盖应用管理的后续消息和延后启动请求；OpenCode 原生驱动管理的运行中队列不在本批恢复范围。未调用真实模型服务。

**原生验收（解锁后，同一窗口 1440×900／900×560）**：实测普通文字及真实 PNG 剪贴板粘贴、缩略图点击放大和 Esc 退出；正文搜索未选择时回车不跳转，方向键选中后定位并高亮；重命名、归档和恢复保留历史，只有主动聚焦归档或恢复按钮才响应回车；筛选菜单初始不选中操作，Tab 和方向键在菜单内移动；快捷键页对照了亮色布局。重启后队列仍暂停，截图和文件引用保留。模拟终止隔离 Pi 进程，总览出现异常，详情定位只显示一张异常卡，标为已处理并不重跑。

Codex 带图分叉实机定位并修复了 macOS 后台线程启动进程时继承屏蔽子进程退出信号、导致分叉超时的问题。新标签保留历史和可编辑草稿（含截图与文件引用）；显式发送后在独立线程续聊，源记录 SHA-256 不变。Pi → Codex 的常规交接在原生窗口显示并启用了只读权限。审查面板此前在这两种尺寸已验出固定文件头、定位高亮和逐块暂存只改索引。最终复跑 119 项常规自动测试，另外 2 项隔离联调通过；用真实 CLI 接本地模拟模型，没有调用真实模型服务。

**已落地**：[审批或提问时的交接入口](../design/peregrine-prototype.html#next-handoff-entry)。等审批或回答时，在替换输入框的卡片右下角直接打开同一个交接弹窗；平时仍从输入框左下的 Agent 菜单进入。原生单窗口在 1440×900 和 900×560 验证了入口位置、鼠标打开、裸按 Enter 不触发、Tab 聚焦后可回车打开，以及 Esc 退出不处理请求。确认 Pi → Codex 交接后，原问题只标为「已取消」，接手 Agent 降为只读。原生 CLI 连接本地模拟模型，Pi 提问由隔离扩展触发；自动回归覆盖 Pi 和 Codex 审批，未连接真实模型服务。

**已落地**：[自动化](../design/peregrine-prototype.html#automation)，应用左侧竖栏从上往下第 4 个时钟图标。支持 Pi / Codex 只读项目计划：新建默认暂停，启用后按本机时间运行，错过记为「已跳过」、不补跑；▷ 只运行一次，不改变计划。每次运行新开独立对话，原任务运行记录可打开它，侧栏可按「自动化」筛选。未处理的失败显示在总览「等你处理」和竖栏红点；不自动授权或重试。计划和运行记录保存在应用数据目录。测试区分：离线覆盖调度、重开、重复触发和窄窗键盘；Pi 和 Codex 用隔离目录和已配置的真实模型读取测试文件，不修改用户模型配置或原会话。

验收实例的调度额外实测了到点触发 Pi、应用未运行时记为跳过、项目缺失时记录失败；Pi 使用真实模型，其余两条不调用模型。实例重启后保留了计划与记录。Mac 原生单窗口在 1440×900、900×560 对照了列表、浅色和深色、新建和编辑、状态筛选、启用和暂停、删除确认与取消、侧栏自动化筛选，以及总览失败卡、历史跳转、标为已处理后红点消失。点击 Codex 行的 ▷ 使用真实模型，按钮先转圈、随后提示完成；其他 UI 操作不调用模型。验收修正了表单尺寸、时间列对齐、矮窗 Tab 跟随滚动和历史记录的 Tab / Enter 顺序。新建和编辑都可点时间字段右侧时钟，鼠标或键盘选择小时、分钟；也可直接输入 24 小时时间。原生验证鼠标选 11:32、键盘改 11:33、保存后在浅色窄窗重开保留时间，以及直接回车不改值、Esc 只关浮层。

### 其他入口和检查项

- [设置 → 模型](../design/peregrine-prototype.html#settings-models)原型已审核并接入应用（`crates/peregrine/src/model_settings/`），**已原生验收**。离线配置读写测试和不调用模型的界面测试（隐藏模型、菜单与弹窗裸按 Enter 不触发、Tab 选中的按钮按 Enter 生效、测试后焦点留在弹窗、窄窗、用户在 magpie 地址上添加的供应商可增删改模型）已通过。Mac 原生单窗口在 1440×900 和 900×560 对照了页面、卡片折叠、新对话默认选择器（含搜索与 Esc 只关选择器）、magpie 与自定义供应商菜单、模型菜单（magpie 的编辑/删除置灰）、分组筛选与吸顶、全部隐藏/显示（写隔离 `settings.json` 后还原）、添加/编辑供应商、编辑模型（改价保存写入隔离 `models.json`，焦点回到行菜单）、删除确认（裸 Enter 不删除，取消未删）、关闭后再次打开。真实调用仅 magpie `/v1/models`（70 个模型），写入都在隔离目录，未改用户配置。验收中修正：窄窗 magpie 卡片地址被压成省略号；选择器搜索框缺少聚焦金色边框；用户在 magpie 地址添加的供应商被误判为「magpie 托管」，读取只读且改模型被拒；弹窗输入框文字多了约 10px 内边距。原型内容：以供应商为中心。magpie 这类网关托管的供应商只读，只控制模型是否出现在选择器里和新对话默认；自定义供应商可增删改（Base URL、接口类型、密钥存钥匙串或配置文件、给哪些 Agent 用、测试并获取模型、单个模型增删改），直接写各 Agent 的配置文件（Pi `models.json` / `settings.json`，Codex `config.toml`），改前备份。官方账号（ChatGPT、Pi `/login`、OpenCode）只显示状态并引导登录。
- **斜杠命令已审核、已实现。** [Pi 命令列表](../design/peregrine-prototype.html#slash-commands-pi) · [没有匹配的命令](../design/peregrine-prototype.html#slash-commands-pi-empty) · [选中命令后的草稿标签](../design/peregrine-prototype.html#slash-command-picked)。Pi 用 `get_commands` 发现候选，OpenCode 使用 ACP 命令列表。按前缀过滤，明确选中后只填草稿，裸回车不发送。原生验收见 2026-12-06 记录；不把 Codex 终端命令当作 App Server 支持的命令。
- 原型中的固定项目名、假 Agent 版本/账号、随机 token、模拟审批计时和提交哈希，只用于展示状态；实现和验收必须用真实数据或明确隔离的测试数据。

**逐项关闭规则：** 每个编号记录实现位置、实机验收结果和还没覆盖的状态。有一点能用就标「部分」，不能仅因入口已出现或构建通过就标完成。新增或修改已审核的交互时，先更新原型再交审核；照已审核的细节实现无需重复审核。

## 2026-12-06 真实验收记录

本轮使用隔离项目、Agent 配置和新会话。下表区分 **macOS 原生窗口 + 真实模型**、**GPUI 测试窗口 + 真实模型** 和**真实本地操作（不调用模型）**；不把模拟联调或离线回归算成真实服务商通过。以下证据文件名相对于本机临时取证目录 `/private/tmp/peregrine-matrix-real.au9vtb/`。

| 项目 | 本轮结果 | 证据 |
| --- | --- | --- |
| Pi、Codex、OpenCode、Claude Code 对话 | 原生窗口：四个真实 Agent 均流式回复，关闭标签后重开并续聊，仍用各自的原生会话。Codex 新草稿显示实际配置的默认模型和思考强度，移除了不可用的斜杠入口。 | `unlocked/resumed-all.png`、`unlocked/codex-fixed-catalog.png`；独立的四 Agent 真实续聊用例见 `final-resume.log` |
| 斜杠菜单、参数与 Pi 信任 | 原生窗口：1440×900 深色、900×560 浅色逐行移动，光标停住后菜单区域各五帧一致；Pi、OpenCode、Claude Code 均验证了新草稿发现项目技能、选中显示标签、带参数发送并收到真实回复。Pi 不重启即可反映撤销和恢复信任。 | `unlocked/pi-still-menu-*.png`、`unlocked/narrow-crop-*.png`、`unlocked/final-chip-*.png`、`unlocked/latest-{trusted,revoked,retrusted}.png` |
| 审批、停止、排队与引导 | 原生窗口：Claude 写入审批裸按 Enter 不授权，拒绝不写入，单次允许后才写入；停止后可续发。Pi 实际运行了隔离项目中经批准的只读命令，命令日志可见；实际验证了取消指定队列项和同轮引导。Pi / Codex 的双向交接、顺序和上下文压缩另在 GPUI 测试窗口以真实模型跑过。 | `unlocked/claude-allowed.png`、`unlocked/native-terminal.png`、`unlocked/native-claude-after-stop-send.png`、`unlocked/native-queue-final-*.png`、`native-steer-battery/result.log` |
| 工作区与会话 | 真实本地操作：项目添加、历史及正文搜索、分屏、重命名、归档和恢复。原生 Pi 验证了指定消息分叉、整份复制、HTML 导出；分叉后的续聊使用真实模型。 | `unlocked/new-project-added.png`、`unlocked/palette-history.png`、`unlocked/split-native.png`、`unlocked/restore-repeat-click.png`、`unlocked/pi-native-fork.png`、`unlocked/pi-clone.png`、`unlocked/export-html-native.png` |
| 引用、附件与审查 | 原生窗口：选中文件引用、图片预览和发送（真实 Claude 正确识别颜色）、视频原生播放、Git 逐块暂存和取消暂存。修复后真实 Claude 生成提交说明，提交和推送结果在隔离仓库及本地测试远端核对一致，未推到线上。 | `unlocked/mention-chip.png`、`unlocked/image-preview.png`、`unlocked/video-playing.png`、`unlocked/hunk-staged.png`、`unlocked/commit-and-local-push.png` |
| 自动化与最终构建 | 原生窗口：真实 Pi 手动只读运行、真实 Codex 到点只读运行，均完成并返回文件标记；随后暂停测试计划。最终打包、单原生窗口及离线回归通过（141 通过，7 个专用用例默认跳过，不能算进 141）。 | `unlocked/automation-paused-final.png`、`unlocked/scheduled-native-codex.png`、`native-auto-battery/result.log`、`unlocked/final-build.log`、`unlocked/final-tests.log`、`unlocked/latest-window-left-open.png` |

### 剩余真实验收及边界

| 状态 | 项目 | 关闭条件 |
| --- | --- | --- |
| 待实测 | macOS 麦克风语音转写 | 用户授权麦克风及语音识别后实际说一句话：转写插到原光标、保留两边的草稿且不发送；再次录音取消不改草稿。本轮未开启麦克风。 |
| 原生实测通过 | OpenCode 自定义模板命令实时回显 | OpenCode 2.4.5 的 [ACP 提前结束问题](https://github.com/anomalyco/opencode/issues/53914) 仍在。Peregrine 在同一个 OpenCode 进程里订阅[原生文字事件](https://opencode.ai/docs/build/plugins/server/#events)，收到真实增量就更新原来的同一条回复；完成时用原生会话记录对齐。不支持这套事件或监听未加载时，只读取最终结果，不补发命令。真机从新对话选中 `/qa-stream-native`、带参数按一次回车：运行中先看到第 10 行、再看到第 36 行，完成前共记录 86 次文字更新；发送日志和原生会话各只有一次提交，关闭并重开后仍只有一条回复。 |
| 原生实测通过 | Pi / Codex 双向交接、上下文压缩 | 同一会话在原生窗口 Pi → Codex → Pi，两边真实模型均延续交接口令。核对 Codex 原生 `contextCompaction` 完成事件与 Pi `compact` 成功回复。证据：`unlocked/native-handoff-pi-to-codex.png`、`unlocked/codex-native-compaction-notice.png`、`unlocked/native-pi-compaction-and-return.png`。 |
| 原生实测通过 | Codex 带图分叉独立续聊；重启恢复未发队列 | 实际退出并重启 Peregrine 后，未发消息仍暂停、保留图片和 `@qa-layout.txt`；检查原生记录，点击「继续发送」前未调起该轮，点击后才发送，真实 Codex 返回旧口令与图片颜色。再从该轮分叉，原消息和图片回到草稿；显式发送后独立线程仍正确回复，源原生记录 SHA-256 未变。证据：`unlocked/native-restarted-queue-visible.png`、`unlocked/native-resumed-queue-reply.png`、`unlocked/native-codex-fork-draft.png`、`unlocked/native-codex-fork-real-reply.png`。 |
| 能力边界 | Codex 终端的通用斜杠菜单 | 已验证真实 App Server 能列出技能，但没有供 Peregrine 使用的通用斜杠目录；目前不作为已实现功能，也不算验收漏测。 |

补验后的应用构建及打包通过；最终离线回归 **143 通过、0 失败**（7 个专用用例默认跳过）。麦克风按要求未启用。补验构建和回归日志：`unlocked/remainder-build.log`、`unlocked/remainder-regression-final.log`。

**OpenCode 实时回显复验**：原生截图 `unlocked/native-opencode-stream-{chip,early,later,complete,reopened}.png`，发送与原生会话计数见 `unlocked/opencode-stream-verification.txt`。另单独通过 1 项真实 OpenCode GPUI 回归（`app-opencode-stream2/test.log`）；本次全量离线回归 **144 通过、0 失败**（8 个需独立配置的用例默认跳过，见 `unlocked/opencode-stream-regression.log`）。麦克风未启用。

清单留在仓库；原始截图、日志和隔离运行记录在上述本机临时目录，可能随系统清理失效。目录包含仅供本机使用的测试配置，不应整包分享或提交。

## Gemini CLI 接入与原生验收（2026-12-06）

[新对话与权限](../design/peregrine-prototype.html#gemini-ready) · [需要登录](../design/peregrine-prototype.html#gemini-login) · [版本过旧](../design/peregrine-prototype.html#gemini-outdated)已审核并接入。智能体设置与对话使用已有的检测和提示样式；Gemini 默认使用自身的默认审批策略，不开放规划模式、只读自动化或交接目标。登录和升级都需要用户明确启动，重新检测不会发送草稿。默认模型由 Gemini CLI 的配置决定；应用内可换当前会话的模型，不替 Gemini 写全局模型配置。

- **适配层**：首版最低版本为 0.72.0，使用 Gemini CLI 的 ACP 1 接口。不自动调用登录。模型探测使用独立临时目录，仅读取所需的认证和模型设置，不发送提示词。脚本帧覆盖认证缺失、模型切换确认、初始权限配置失败不发送、原生恢复与本地日志去重。旧 CLI 的恢复回放时序不再作为 0.72.0 的限制。
- **原生窗口 · 真实模型**：Gemini CLI 0.72.0 连接本机已配置的网关模型 DeepSeek-V4-Flash，不是模拟模型，也不代表直连 Google 模型已验收。使用隔离项目、Gemini 配置副本和新会话。在 1440×900 点窗口看到回复从第 1 行逐步增长到第 8 行，日志记录 628 次文字增量，最终 `end_turn`。关闭标签后从侧栏打开，第一轮历史可见且不重复；第二轮未提供口令，模型仍返回第一轮口令。日志有一次 `session/load`，两次 `session/prompt` 都指向同一个原生会话 ID，两轮均以 `end_turn` 结束。
- **界面及回归**：同一原生窗口缩到 900×560 点，检查浅色和深色及权限菜单，裸按 Enter 未改变模式。工作区测试 122 项通过；GPUI 测试 67 项通过、8 项专用用例未跑。没有实际登录、升级或触发工具审批。原始截图和日志在本机临时目录 `/private/tmp/peregrine-gemini-native.mkxhbT/`；目录含隔离认证配置，不应整体分享或提交。

**补充验收（2026-12-06 下午）· 真实审批、停止与会话丢失**：同一隔离环境，Gemini CLI 0.72.0 连接已配置的网关模型 DeepSeek-V4-Flash（真实模型，非模拟）。
- **审批**：默认询问模式下请求运行 `echo approved > approved.txt`，审批卡三项均未预选；点「允许运行」后回复 `selected/proceed_once`，文件写入，模型回复 DONE。另一轮拒绝 `echo denied > denied.txt`，回复 `selected/cancel`，文件未创建。
- **拒绝不结束本轮**：Gemini 拒绝后把结果交回模型并以 `end_turn` 结束，与 OpenCode 不同。原先所有 ACP Agent 的拒绝项都写「拒绝并停止本轮」，与 Gemini 的实际行为不符。现由方言的 `denial_stops_turn` 决定，Gemini 显示原型已有的「拒绝」文案，OpenCode 不变。新版原生窗口复验审批卡显示「拒绝」，拒绝后模型回复且 `second.txt` 未创建。
- **停止**：长输出到第 132 个数字时点停止，发出 `session/cancel` 后 4 毫秒收到 `stopReason: cancelled`，进程未退出；随后在同一原生会话续发，回复 AFTER-STOP。
- **找不到原会话**：关闭标签后，把 Gemini 隔离目录中该会话文件移到 `moved-sessions/`，再从侧栏打开并发送。Gemini 对 `session/load` 返回 `Internal error`，真实原因在 `data.details`（`Invalid session identifier`）。原先只按 `message` 判断，界面只显示「无法恢复原会话：Internal error」。现在同时检查 `data.details`；新版原生窗口显示「找不到原会话……本地记录仍保留，但这条对话不能续聊」，历史和草稿保留，日志只有一次 `session/load`，没有 `session/new`。
- **回归与未覆盖**：`agent_acp` 新增 2 项 Gemini 脚本帧测试（拒绝不结束本轮、`data.details` 中的会话丢失）。工作区测试 124 项通过；GPUI 测试 67 项通过、8 项专用用例未跑。找不到原会话时，对话里会出现驱动和发送失败各一条内容相同的错误；这是 OpenCode 已有的通用行为，原型没有对应状态，本次未改。截图在 `/private/tmp/peregrine-gemini-native.mkxhbT/real-*.png`。

## A6 交接 · 待审批与权限收紧原生对照（2026-12-06）

Pi 和 Codex 都是真实 CLI（Pi 1.7.0、Codex 0.171.0-alpha.13.2），接本机模拟模型（`dev/mock-openai.mjs`、`dev/mock-codex.mjs`），没有调用真实服务商；本节结果不代表真实模型已验收。使用隔离数据目录、隔离项目和 Agent 配置副本，没有改用户配置，也没有续写已有会话。

- **Pi → Codex（Pi 有待审批）**：弹窗文案、目标 Agent 和「权限收紧：执行命令前询问 → 只读」与[原型](../design/peregrine-prototype.html#handoff)一致。打开时没有按钮被聚焦或高亮，光标停在「补充：」后。Tab 依次到「取消」「交接」，焦点环清楚；按 Enter 完成交接。按 Esc 关闭时原审批保留，焦点回到触发按钮。交接后原审批显示「审批已取消」，`echo` 没有执行；运行中的工具显示「已停止」，并出现「pi › Codex · 第 2 段」交接卡片，与[交接后分段](../design/peregrine-prototype.html#handoff-done)一致。输入框权限为「只读」。接手的 Codex 继续回复，流式输出正常。
- **Codex → Pi（Codex 有待审批）**：模拟模型请求带越界权限的写文件命令，Codex「自动」模式下弹出审批。交接弹窗显示“权限沿用：Codex「自动」→ pi「执行命令前询问」”，与原型的判断逻辑一致；用键盘 Tab 到「交接」再按 Enter。交接后原审批显示「审批已取消」，`approval-marker.txt` 没有生成。Pi 接手后再次请求运行命令时，按「执行命令前询问」弹出审批。
- **窄窗与主题**：同一窗口调到 900×560 点，在 Pi 待审批状态下分别检查浅色和深色：审批卡完整，颜色与原型一致。**发现问题**：有待审批时，交接弹窗高度超过窗口，底部「取消」「交接」被截到窗口外，只能用 ⌘↩ 交接。原型在同样尺寸下也会截断，所以原生与原型一致，但两者都需要修正。修复及复验见下。
- **本次修复**（`03e4449`）：待处理命令改用等宽字体；交接说明的光标移到末尾；生成的说明每项压成一行；在说明里按 Tab / Shift-Tab 时移动焦点，不再插入缩进；Enter 触发当前聚焦的按钮。新增回归测试 `handoff_dialog_tab_leaves_note_and_enter_activates_the_focused_button`，去掉修复后该测试失败。原型中待处理命令改为排在提示文字下方（`b8e1894`），原生实现原本就是这种排法。
- **回归**：工作区测试 124 项通过；GPUI 测试 68 项通过、8 项专用用例默认跳过。
- **已知问题**：Pi 命令在重启后仍显示「正在运行」的问题已在下文修复。交接成功提示原先使用固定宽度的通用通知，见下文专项修复；其他通用通知不变。
- **证据**：本机临时目录 `/private/tmp/peregrine-handoff-native.lurOXv/`，包括 `native-handoff-dialog-pending.png`、`native-handoff-done.png`、`native-handoff-codex-reply.jpg`、`native-handoff-dialog-codex-to-pi{,-focus}.jpg`、`native-handoff-done-codex-to-pi.jpg`、`native-handoff-pi-continues.jpg`、`native-900-{approval,dialog}-{light,dark}.jpg`，以及原型对照图 `proto-900-pending-{light,dark}.png`、`proto-900-pending-proposed.png`、`proto-1280-pending-proposed.png`。目录中有隔离的 Agent 配置，不应整体分享或提交。

### 窄窗按钮截断修复与复验

- 按用户审核通过的[统一原型](../design/peregrine-prototype.html#handoff)（`06a4da4`）实现：保留窗口上下各 16 点的留白，标题和底部按钮固定，仅中间内容滚动。重开时从顶部显示待审批提示，内容放得下时自然撑开，不需要滚动。
- 在同一个 macOS 原生窗口，用 **900×560 点**的浅色、深色分别实测：滚动到权限提示时标题和按钮不动；打开默认焦点在交接说明，裸按 Enter 不会交接，Tab 到按钮才出现焦点环。用鼠标点击「取消」，原审批仍在；重新打开并点击「交接」，时间线显示「审批已取消」，Codex 从第 2 段以「只读」接手。窗口放大至 **1830×1050 点**后，从 Codex 会话菜单打开，完整内容和按钮一次可见。验收使用隔离会话、真实 Pi / Codex CLI 和本机模拟模型；未调用真实服务商。
- 新增 GPUI 回归，在 900×560 点重放一条待审批记录，验证滚动只移动中间区域、两个按钮保持可见、点击取消不处理审批。最终工作区 **124 项通过**；GPUI **69 项通过、8 项专用用例默认跳过**。macOS 构建与打包通过。截图与测试日志位于同一本机临时目录，文件名以 `short-dialog-` 开头。

### Pi 交接后重启：历史命令状态

- **原因与修复**：Pi 的原生会话可能只写入工具调用、还没有写入结果；合并本地记录后，这类调用不应再显示为进行中。恢复时优先保留原生结果，原生结果缺失时可使用本地 RPC 的明确完成结果，两边都没有结果的历史调用收为「已停止」。显式取消的审批维持「审批已取消」，即使 Pi 将取消写成一条错误结果。
- **原生复验**：在旧版重开同一条隔离的 Codex → Pi 会话，复现 Pi 的审批未完成但历史命令一直显示「正在运行」。换成新版再次重开同一会话，命令显示「已停止」，不再转圈。再新建 Pi 会话，在待审批时交给 Codex，退出应用并启动新进程，从侧栏重开：仍显示「审批已取消」及第 2 段，测试标记文件未生成。真实 Pi / Codex CLI，模型为本机模拟；没有调用真实服务商或修改用户会话。证据：`pi-restart-before.jpg`、`pi-restart-after.jpg`、`pi-restart-handoff-{live,reopened}.jpg`。
- **回归**：新增两项离线驱动测试，两项在旧逻辑下均失败。最终工作区 **126 项通过**；GPUI **69 项通过、8 项专用用例默认跳过**。macOS 构建与打包通过。

### 交接成功提示条对照

- 按[统一原型](../design/peregrine-prototype.html#handoff)复用顶部居中的提示条样式，仅替换交接成功通知。绿色双向箭头 14 点，路径和 1.8 SVG 线宽与原型相同；宽度由图标、文案和内边距撑开。无悬停动作、不可点击，不抢输入框焦点。入场 300 毫秒，触发后 2.6 秒开始退场、250 毫秒移除；其他通知的表现和时序不变。
- **原生实测**：同一窗口先在 1440×900 点深色执行 Pi → Codex，再用现有验收快捷键调到 900×560 点浅色执行 Codex → Pi。在两种状态下，看到带图标的提示出现于离窗口顶部 62 点的居中位置，并自动消失；交接记录及审批取消状态保留。原型中两条文案的 DOM 外宽分别约 227、200 CSS px；用等比例截图在同一高度取背景色，原生与原型分别只差约 1 点。用真实 CLI 和隔离的本机模拟模型，未调用真实服务商；越界审批的测试标记未生成。证据位于同一本机临时目录：`toast-compare.png`，及 `toast-{prototype,native}-{light,dark}.*`。
- **回归**：新增 GPUI 测试，覆盖宽窗到窄窗时宽度不随窗口变化、短文案收窄、顶部居中以及到时移除。最终串行回归工作区 **126 项通过**，GPUI **70 项通过、8 项默认跳过**。首次并行回归有一项既有自动化租约测试失败，串行重跑通过。

## 聊天与群聊原生验收（2026-12-06）

- 按[已审核的统一原型](../design/peregrine-prototype.html#group-setup)实现「聊天／项目」并存，新对话内切换单聊与群聊。群聊可按成员选择 Agent、模型和主持人，支持各自回答后直接总结、先互相回应再总结。完整回答和单独对话放在侧栏，不撑开成员卡片。
- **原生操作（隔离目录、真实 pi CLI、本地模拟模型）**：同一窗口在 1440×900 和 900×560 点查看浅色与深色状态。实测无项目单聊、项目群聊和无项目群聊，覆盖成员与模型选择、失败重试、主持总结、`@` 打开成员侧栏、单独回复手动并入新版总结、Esc 关闭侧栏、再讨论一轮、转单聊，以及选项目后执行交接。执行确认框裸按 Enter 不启动任务。
- **离线回归**：工作区 132 项通过；启用 `ui-test` 后 Peregrine 77 项通过，8 项专用用例默认跳过。macOS 构建和打包通过。
- **真实模型短测（macOS 原生窗口）**：在新的隔离数据目录发起不关联项目的群聊，pi（DeepSeek-Flash）和 Codex（GPT-6.2-Sol）分别流式回答，pi 主持生成结构化总结。关闭标签后从侧栏重开，用 `@` 单独问 Codex；协议日志记录 `thread/resume`，两轮提交使用同一个原生线程。单独回复起初未进入总结，手动点「更新总结」后生成第 2 版，依据显示 2 份群聊回答和 1 条单独回复。其他 Agent 和讨论模式未在本次真实模型短测中覆盖。

### 五 Agent 与原型逐页复验

本轮在一个 macOS 原生窗口内切换 1440×900 点与 900×560 点，走查浅色、深色及键盘操作。使用全新数据目录、空 Git 项目和测试会话；配置用独立副本。**五位真实成员在同一项目群聊里完成了两轮**：pi（DeepSeek-Flash）、Codex（GPT-6.2-Sol）、OpenCode（Big Pickle）、Claude Code（已配置的默认模型）、Gemini CLI（网关 DeepSeek-V4-Flash）。不是五个模拟成员，也不等于遍历每家目录里的所有模型。

| 原型入口 | 本轮验收结果 |
| --- | --- |
| [聊天](../design/peregrine-prototype.html#chat)、[单聊切群聊](../design/peregrine-prototype.html#group-setup)、[无项目群聊](../design/peregrine-prototype.html#group-chat-new) | 实测无项目 Pi 单聊收到回复，和无项目群聊一起归「聊天」；项目群聊另归「项目」。检查项目菜单、单聊/群聊切换和两张流程卡的选中圆环。 |
| [成员与主持](../design/peregrine-prototype.html#group-new) | 实测常用组合、添加至五位、添加后打开模型选择器、裸按 Enter 不选择、Esc 关闭；运行中及窄窗检查成员弹窗。修正长模型名越出常用组合菜单的问题，复验窄窗正常换行。 |
| [运行](../design/peregrine-prototype.html#group-running)、[回答与总结](../design/peregrine-prototype.html#group-summary)、[互相回应](../design/peregrine-prototype.html#group-debate) | 两种模式都走真实模型，验证运行中计数和预览、窄窗单列、主持结构化总结与旧版本折叠；无项目群聊点「再讨论一轮」，三位均回应，生成第 2 版。另在隔离实例延后 OpenCode 启动：原生点击「不等了，先总结」时，Pi 已完成，Codex 与 OpenCode 尚未完成；两者均标为「已跳过」，Pi 只基于已完成的 1 份真实回答生成总结，卡片明确列出未纳入的成员。 |
| [侧栏](../design/peregrine-prototype.html#group-side)、[`@` 单独找一位](../design/peregrine-prototype.html#group-mention) | 五位时从 `@` 打开末位，修复选中标签被截断；复验窄窗覆盖、侧栏长回答、圆形发送按钮 Tab 焦点与 Enter、Esc、回复通知点回指定成员。Gemini 重开后复述上条口令；转成独立单聊仍能复述。单独回复先不进总结，点「更新总结」才纳入新版。 |
| [失败与重试](../design/peregrine-prototype.html#group-failed) | 只断开隔离实例的 OpenCode 启动入口，得到单成员失败卡片，其余成员完成。恢复入口并点重试，真实 Big Pickle 完成回答。没有改服务商或全机网络配置。 |
| [项目群聊交接](../design/peregrine-prototype.html#group-execute)、[无项目群聊选项目执行](../design/peregrine-prototype.html#group-execute-chat) | 项目群聊使用真实 Pi 复验：预选原项目和主持人，独立执行单聊收到验收回复，原群聊保留交接记录。无项目群聊用真实 Codex 实测：没选项目不能开始、裸按 Enter 不提交、窄窗正文可滚动而页脚保持可见；选项目后实际只在隔离项目写入验收标记。 |

**新增成员动效**：补齐原型的 300 毫秒淡入和居中缩放（95% → 100%，使用原型缓动）。离线布局回归确认卡片初始宽高为 95%，缩放中心和外层槽位不移动，完成及减少动态效果时均显示完整尺寸；原生窗口重新点按移出、添加并操作自动打开的模型选择器，裸按 Enter 不误选。此项用模拟目录，未调用模型。

**离线回归**：工作区 132 项通过；使用隔离 `HOME` 运行 UI 夹具，79 项通过、8 项专用用例默认跳过。新增回归覆盖通知点击打开指定成员、900×560 点下最后一位标签完整可见，以及成员卡片的缩放和减少动态效果。原生走查没有逐帧量测其他动效。

### 群聊全宽阅读与主持人只总结

- 按已通过的 [宽屏长回答](../design/peregrine-prototype.html#group-reading)、[生成中阅读](../design/peregrine-prototype.html#group-reading-live) 和 [主持分工](../design/peregrine-prototype.html#group-new) 实现。卡片按面板宽度均分，按时间线可用高度限制正文；卡内滚到边缘后，滚轮交给时间线，完整回答和总结都能阅读。「查看全文」只打开阅读区，不聚焦发送按钮。
- **真实模型与原生窗口**：隔离项目中 Codex（Claude Opus 5.5）和 OpenCode（DeepSeek-V4-Flash）各完成两轮，pi（DeepSeek-Flash）仅生成总结。用真实回复在同一个 macOS 窗口复验 1440×900、900×560 点的卡片和全文侧栏；在窄窗内先滚到答复第 10 节，再从卡片末尾滚到总结。确认交接入口可打开，裸按 Enter 不提交。未续写用户会话。
- **离线回归**：工作区 132 项通过，启用 `ui-test` 后 80 项通过、8 项专用用例默认跳过。覆盖两位答题成员的下限、历史中主持人的旧回答保留、独立滚动时新内容不抢位置、「回到最新」、卡片边缘交给整页滚动以及全文侧栏。

### 主持总结直接显示原文

- 主持人按问题自由输出 Markdown，应用复用普通回复的渲染。总结边生成边展示；正文完整落盘和交接，不再解析成固定栏目。仍可查看旧版总结，旧结构化记录按保存的内容与归属呈现。
- **原生实测**：隔离群聊用真实 Codex、OpenCode 作答与互评，pi 主持按要求只输出一张两列表格。实际窗口中没有附加固定栏目；宽窗、窄窗和交接说明均保留原内容。没有执行交接对话。兼容性另复验同一隔离群聊原有的结构化总结。
- **离线回归**：工作区 132 项通过，`ui-test` 81 项通过、8 项专用用例默认跳过。检查总结生成中不提供交接操作、Markdown 无损保存、旧格式兼容和交接原文。

## 侧栏命令预览（2026-12-07）

- 按[已审核原型](../design/peregrine-prototype.html#sidebar-command-approval)实现：会话当前确实在等待命令审批时才在侧栏标题下显示命令和等待时间。允许、拒绝或取消后只移除这一行；已允许后仍执行、自动允许、[完全访问](../design/peregrine-prototype.html#sidebar-command-full)不展示命令第二行。保留运行指示、非命令活动、时间线和总览。
- **原生验收**：同一 macOS 窗口用 1440×900 点浅色、900×560 点浅色和深色试过等待、点击允许、Esc 取消和通过权限菜单切到完全访问。命令持续运行时已看不到侧栏命令和计时，时间线上仍可看到命令和运行状态。通过真实 Pi CLI、隔离项目及本地模拟模型验收，未调用真实服务商。
- **离线回归**：新增 GPUI 测试覆盖命令从运行进入待审批、本会话内允许、同类命令自动运行、下一条审批、拒绝以及非命令预览。隔离构建工作区串行 181 项通过（Peregrine 89 项通过、9 项专用用例默认跳过）。共享工作区同时进行的扩展模块未完成；验收构建未纳入该未完模块，未修改共享工作区的扩展代码。
