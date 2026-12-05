# Peregrine 实现步骤与原型待办

**第三阶段主流程已验收。** Pi / Codex 桌面入口已实现，同项目真实模型在 Mac 原生窗口各自重开并续聊。**第四阶段已完成 OpenCode 首接与界面验收**：同一项目里 Pi、Codex、OpenCode 的真实对话能各自重开续聊（GPUI 无头）。需要登录、版本过旧、斜杠命令列表和计划进度条已按审核后的原型在 Mac 原生窗口验证；Gemini、Kimi 等确认后再接。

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
2. **Gemini CLI 第二。** 方言最简单，但 Antumi 刻意不用它的原生恢复：0.66.0 的 `session/load` 先应答、再无限期回放历史，没有结束标记（gemini-cli#29707）。用它验证「不能原生恢复」的路径。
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
- [ ] **真实服务商：** 在隔离项目里短测新建、流式回复、一次真实审批、停止。OpenCode 验证原生续聊；Gemini 验证重开后能看到历史、拒绝续聊并说明原因。验收记录注明真实和模拟各覆盖了什么。
- [x] **不串、不挡：** 同一项目同时开 Pi、Codex 和 ACP Agent 的对话，退出重开后各自找回，Agent 标记、模型和权限不串；检测不到某个 ACP Agent 时不影响其他 Agent。
- [ ] **扩展到其他方言：** 后续 Agent 各自只新增方言、适配层和录制 fixture；需要改 `AcpDriver` 通用逻辑时，先回归已有 Agent 的 fixture。

### 第四阶段进度与验收记录

按 4.0 只接了 OpenCode，到此停下，Gemini、Kimi 等确认后再接。勾选的条目以 OpenCode 为准；「方言与适配层」「真实服务商」「扩展到其他方言」要等其余 Agent 接完才关闭。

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
  - Gemini、Kimi 还没接。

## 原型已设计、Rust 尚未完整落地的清单

以下按仓库里的统一 HTML 原型和当前 Rust 源码对照。**未做**是没有对应功能；**部分**是已有入口、基础功能或底层能力，但仍缺原型里的行为；**仅演示**是 HTML 有可见交互，但用模拟数据或假结果，落地时必须接真实能力。本表是排期与验收清单，不表示功能已经实测通过，也不要求把原型假数据带进应用。

### 会话与工作区（统一索引后）

| 编号 / 功能 | 当前缺口 | 怎么验收 |
| --- | --- | --- |
| W1 · 全局搜索 / 命令面板 | **已实现**。两处搜索入口和 `⌘K` 打开同一面板，按标题或项目名搜会话索引，合并已打开的会话；显示最近六条匹配及匹配的应用命令。输入框默认聚焦，但不预选结果。 | 两处搜索和快捷键打开同一面板；能打开未在标签栏里的历史，也能新建、关闭标签、拆分、切侧栏/审查、打开命令日志。不默认选中或执行结果。 |
| W2 · 会话右上角「…」 | **已接入口**。原生已验收裸按 Enter 不动作、选中后向右拆分及保留草稿、关闭其他标签，以及复制当前会话真实存在的文件路径。重命名和归档仍是占位。 | 补验分屏中从不同窗格关闭其他标签；操作只应影响当前窗格。保留独立的标签右键菜单。 |
| W3 · 从指定消息分叉 | **已实现单阶段 Pi 分叉**。基于 Pi 的当前叶节点只复制所选轮次之前的祖先；消息和附件恢复到新草稿。原生验证第一轮和中间轮分叉、新草稿选中且不自动发送、原文件不变及两边独立续聊。其他 Agent 或已交接的多阶段会话暂不开放。 | 重复文字的轮次与已有分支祖先走离线回归；带附件的草稿另验预览。 |
| W4 · 整份复制的可见反馈 | **已实现单阶段 Pi 整份复制**。原生确认来源说明、侧栏及标签标记、独立 ID、原标签保留和重启后单独打开副本；复制后原会话文件校验值不变。多阶段会话不提供可执行的整份复制，以免只复制最后一段。 | 与 W3 一起回归；确认两份会话互不影响。 |
| W5 · 运行中取消单条排队消息 | **部分**。Peregrine 管理的 OpenCode 等 ACP 队列可以按稳定 ID 取消单条；Pi 原生队列仍只读展示，不能用清空重发冒充单条取消。 | 多条待发消息中取消指定一条，其余保留顺序。只在队列确实能更新时显示取消成功。 |
| W6 · 后台完成通知可直达会话 | **已实现**。未展示的会话完成后标记未读并提示；打开总览或设置时，被遮住的对话也算未展示。关闭的后台标签保留到读完，通知可以直接重新打开原会话。 | 非当前会话完成时，点通知回到对应的标签或重开会话；阅读后清掉未读，不抢当前输入焦点。 |

**W1 验收（不调用模型）**：[实现](../crates/peregrine/src/workspace/palette.rs)和[无头测试](../crates/peregrine/src/workspace/agent_tests.rs)覆盖项目名、标题、去重、空结果、六个命令、明确选择和草稿保留。Mac 原生窗口用隔离索引和本地重放记录，在同一窗口验证 1440×900 深色与 900×560 浅色、两处点击及 `⌘K`、无选择回车、方向键选中并滚动、打开侧栏未显示的旧会话、鼠标打开结果、打开命令日志和 Esc 返回。工作区测试 77 项通过，UI 测试 30 项通过、2 项需要隔离模型环境的用例默认跳过；原生验收构建通过。

### Agent 选择、管理与总览（接通 Pi + Codex）

| 编号 / 功能 | 当前缺口 | 怎么验收 |
| --- | --- | --- |
| A1 · [新对话选 Agent](../design/peregrine-prototype.html#agent-picker)及[各自权限](../design/peregrine-prototype.html#agent-modes)、[各自模型](../design/peregrine-prototype.html#agent-model) | **已实现并走查 Mac 原生窗口**。草稿可换 Agent，模型和思考强度按 Agent 独立，权限差异有提示；已发送的对话从[会话菜单](../design/peregrine-prototype.html#agent-menu)进入 A6 交接或设置，不会直接替换 Agent。 | 第一条消息前可以换，发送后不能直接换；模型、思考强度、权限和 Agent 标记来自本会话。 |
| A2 · [智能体设置](../design/peregrine-prototype.html#agents)和[重新检测](../design/peregrine-prototype.html#agents-checking) | **已实现并走查 Mac 原生窗口**。使用真实路径、版本、登录/模型探测，提供启停、默认、重检和复制安装命令。显式点「在终端里安装」才交给终端，不伪造安装结果；没有驱动的候选项不可运行。安装提示核对了 [Pi](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/README.md)、[Codex](https://developers.openai.com/cookbook/examples/codex/using_goals_in_codex)、[Claude Code](https://code.claude.com/docs/en/setup#install-with-npm)、[Gemini CLI](https://geminicli.com/docs/get-started/installation/)、[OpenCode](https://opencode.ai/docs) 的上游说明。 | 用真实探测更新分组，完整展示检测中、空和失败状态；停用不妨碍看历史；不让默认指向不可用项。安装命令只在用户明确操作时交给终端；不要把原型右侧的命令日志当交互 shell，也不宣称未接的 Agent 可用。 |
| A3 · [常规 → 外观](../design/peregrine-prototype.html#settings-general) | **已实现并走查 Mac 原生窗口**。设置里有跟随系统、浅色和深色，`⌘,` 打开设置，Esc 返回对话并保留草稿。 | 切成浅色后可从设置回到跟随系统；重启保留选择，跟随模式下系统改变能实时反映；Esc 返回对话不丢草稿。 |
| A4 · 设置并发和全局排队 | **已实现**总上限、每类 Agent 上限与 FIFO 等待队列。原生在总上限为 1 时验证两条独立 Pi 对话的排队与自动开跑。 | 等待审批的运行仍占名额；验收不同 Agent 同时排队、调整上限，以及发送失败归还草稿。全局队列独立于 W5 的单会话队列。 |
| A5 · [三列总览](../design/peregrine-prototype.html#overview) | **主流程已实现**。三列由真实会话状态驱动；`⌘⇧O` 打开，Esc 返回。显示 Agent、项目、耗时、活动和最新回复；有可统计的编辑记录才显示改动行数。直接审批复用原请求，提问跳回对话；并发提示已接 A4。异常退出的待处理卡还没有审核设计。 | 走一遍「等你处理 → 正在干活 → 做完了还没看 → 打开后移走」；审批卡复用同一个请求，不能重复决策；问答跳到原对话；亮暗两色及窄窗检查布局和动效。 |
| A6 · [交接](../design/peregrine-prototype.html#handoff)、[运行中交接](../design/peregrine-prototype.html#handoff-busy)、[交接后分段](../design/peregrine-prototype.html#handoff-done) | **已实现**可用目标、运行/待处理警告、可编辑说明、权限映射、交接文件和阶段分隔线。原生验收 Pi → OpenCode → Pi，包含空闲和运行中确认后停止、保持同一个会话 ID、双方可以继续发送、重启后可读历史阶段。模拟请求确认接手方收到说明，界面不把它混进用户消息。 | 补验 Codex 双向、待审批与权限降级交接。 |
| A7 · [交互导览](../design/peregrine-prototype.html#tour) | **仅演示**。HTML 有高亮、步骤卡、上一步/下一步、等待和退出；Rust 无对应导览。等 A1—A6 主流程可用再做。 | 游览覆盖总览、选 Agent、审批、交接和管理；用隔离演示记录，导览不替用户批准真实命令，也不启动真实任务或安装软件。 |

#### A5 / W6 验收记录

- [实现](../crates/peregrine/src/workspace/overview.rs)和[无头测试](../crates/peregrine/src/workspace/agent_tests.rs)：用 OpenCode 录制帧覆盖卡片状态、初始回车不审批、已关标签通过通知重开并清除未读；用 Pi 提问帧验证「去回答」打开原会话且不代答。
- **Mac 原生 UI（模拟）**：用隔离目录和 [OpenCode 模拟进程](../dev/mock-opencode-acp.mjs)对照原型。同一窗口实测 1440×900 深色三列与 900×560 浅色堆叠、空状态、键盘和鼠标审批、卡片迁移、点击顶部完成通知返回原会话并移走已读卡。直接回车不发送审批，主动选择后只有一条审批回复。模拟进程未运行卡片里的命令，没有调用真实模型；动画未逐帧计时。
- **离线和构建**：工作区测试通过；`ui-test` 通过 28 项，2 项需隔离模型环境的用例默认跳过；Mac 原生验收构建通过。

### 输入区、审查和视觉细节（可独立排期）

| 编号 / 功能 | 当前缺口 | 怎么验收 |
| --- | --- | --- |
| P1 · 添加图片或文件 | **已实现**。图片缩略图可放大和切换；视频显示封面和时长，可在 macOS 内播放；文本显示摘要和全文；其他文件按路径发送。已发送消息可重开预览。 | macOS 宽窄窗用本地图片、文本和真实视频验证预览；发送使用模拟 OpenCode，已核对图片内容块，不计为真实模型兼容性通过。 |
| P2 · 语音输入 | **仅演示**。原型有录音态并逐字填入范例；Rust 麦克风只报未接入。 | 能处理未授权、拒绝、录音和退出状态；转写插到当前草稿，不替用户发送；不使用演示文字作为结果。 |
| P3 · 对话内的模型 / 压缩反馈 | **部分**。已能换模型和思考强度、压缩和自动压缩；缺原型的对话内「之后使用…」切换说明，以及压缩前后用量反馈。 | 用 Agent 确认的信息显示变更；压缩后确实未知时继续显示「—」，不照搬原型估算来充当实测。验收重放无重复说明，百分比和底栏不回退。 |
| P4 · [审查面板](../design/peregrine-prototype.html#review)的暂存与 Diff | **已接实现**。同时展示索引和工作区改动，支持逐块取消暂存、全部取消、块数进度、滚动固定文件头和差异语法高亮。原生点击暂存及撤销暂存，隔离 Git 确认两步只改索引，文件内容不变。 | 补验大 Diff 省略说明、固定文件头与文件定位反馈。 |
| P5 · 提交弹窗和结果反馈 | **已实现**。核对分支与实际提交范围；生成可编辑的 AI 说明，支持停止、撤销和重试；推送默认关闭，单独反馈。 | macOS 用模拟 OpenCode 验证生成、停止、撤销和本地提交；离线 Git 测试覆盖范围变动、推送成功和失败，未调用真实模型或线上远端。 |
| P6 · 审查里的命令日志 | **已用模拟长输出在原生窗口验证**。留在底部时跟尾，向上浏览时新输出到达不会拉回底部；切到另一个会话后不串日志。面板只展示日志，不接受命令输入。 | 需复核运行光标、亮暗和窄窗样式时，使用隔离的长输出夹具，不运行实际命令。 |
| P7 · 已有功能还缺的视觉/操作细节 | **部分**。审批/问答卡已有 340ms 上移淡入，还缺缩放与离场过渡。工具/思考展开收起缺高度过渡，流式回复缺末尾闪烁光标，完成通知缺原型的入退场。右侧浮动改动卡验收退场与审查面板联动，长标题验收鼠标离开后的回弹。[标签和分屏](../design/peregrine-prototype.html#split-3)、[项目菜单](../design/peregrine-prototype.html#sidebar-menu)、[重开与底栏](../design/peregrine-prototype.html#status-aligned)只做对照回归，不重做已实现能力。 | 用同一真实验收窗口对照亮暗、单栏/窄窗/三分栏、悬停/打开/关闭/键盘状态；核对字、图标、阴影、进退方向、时长和缓动。不以编译或一张静态截图代替。 |
| P8 · 审批和模型菜单的键盘选择 | **已回归**。初始不选中操作，直接回车不执行；方向键和数字 1–9 可显式选取。用 Pi 提问帧验证按 9 能选中第九项；模型列表已保存的勾选与键盘选择独立。 | 打开后直接回车保持当前状态。主动用方向键、数字或鼠标选择后才执行。已保存模型保留勾选。用四个以上选项验证后半段快捷键。 |
| P9 · 在草稿中调用斜杠命令 | **已在原生窗口验证**。「＋ → 斜杠命令」在现有文字和已选中文件引用之后追加 `/`，输入焦点返回草稿，可继续输入命令名，不自动发送。 | 固定流程用临时 Git 仓库的文件，先从引用候选选择文件，再操作「＋」。 |

**本轮原生验收环境**：macOS 单验收窗口，1440×900 与 900×560，使用隔离项目与 Agent 配置。Git、菜单、滚动和文件引用操作不调用模型；分叉、全局等待与交接使用 Pi 原生 CLI 对接本地模拟模型，OpenCode 用模拟 ACP。未把模拟结果计为真实服务商兼容性验收。

**已落地**：[审批或提问时的交接入口](../design/peregrine-prototype.html#next-handoff-entry)。等审批或回答时，在替换输入框的卡片右下角直接打开同一个交接弹窗；平时仍从输入框左下的 Agent 菜单进入。原生单窗口在 1440×900 和 900×560 验证了入口位置、鼠标打开、裸按 Enter 不触发、Tab 聚焦后可回车打开，以及 Esc 退出不处理请求。确认 Pi → Codex 交接后，原问题只标为「已取消」，接手 Agent 降为只读。原生 CLI 连接本地模拟模型，Pi 提问由隔离扩展触发；自动回归覆盖 Pi 和 Codex 审批，未连接真实模型服务。

**已落地**：[自动化](../design/peregrine-prototype.html#automation)，应用左侧竖栏从上往下第 4 个时钟图标。支持 Pi / Codex 只读项目计划：新建默认暂停，启用后按本机时间运行，错过记为「已跳过」、不补跑；▷ 只运行一次，不改变计划。每次运行新开独立对话，原任务运行记录可打开它，侧栏可按「自动化」筛选。未处理的失败显示在总览「等你处理」和竖栏红点；不自动授权或重试。计划和运行记录保存在应用数据目录。测试区分：离线覆盖调度、重开、重复触发和窄窗键盘；Pi 和 Codex 用隔离目录和已配置的真实模型读取测试文件，不修改用户模型配置或原会话。

验收实例的调度额外实测了到点触发 Pi、应用未运行时记为跳过、项目缺失时记录失败；Pi 使用真实模型，其余两条不调用模型。实例重启后保留了计划与记录。Mac 原生单窗口在 1440×900、900×560 对照了列表、浅色和深色、新建和编辑、状态筛选、启用和暂停、删除确认与取消、侧栏自动化筛选，以及总览失败卡、历史跳转、标为已处理后红点消失。点击 Codex 行的 ▷ 使用真实模型，按钮先转圈、随后提示完成；其他 UI 操作不调用模型。验收修正了表单尺寸、时间列对齐、矮窗 Tab 跟随滚动和历史记录的 Tab / Enter 顺序。新建和编辑都可点时间字段右侧时钟，鼠标或键盘选择小时、分钟；也可直接输入 24 小时时间。原生验证鼠标选 11:32、键盘改 11:33、保存后在浅色窄窗重开保留时间，以及直接回车不改值、Esc 只关浮层。

### 原型只有占位的入口（单列，先补设计再实现）

- 设置里的「快捷键」，以及会话菜单「重命名」「归档」，在 HTML 点击只提示还没做；保留为待设计，不算已有可照搬的功能。
- [设置 → 模型](../design/peregrine-prototype.html#settings-models)原型已审核并接入应用（`crates/peregrine/src/model_settings/`），**已原生验收**。离线配置读写测试和不调用模型的界面测试（隐藏模型、菜单与弹窗裸按 Enter 不触发、Tab 选中的按钮按 Enter 生效、测试后焦点留在弹窗、窄窗、用户在 magpie 地址上添加的供应商可增删改模型）已通过。Mac 原生单窗口在 1440×900 和 900×560 对照了页面、卡片折叠、新对话默认选择器（含搜索与 Esc 只关选择器）、magpie 与自定义供应商菜单、模型菜单（magpie 的编辑/删除置灰）、分组筛选与吸顶、全部隐藏/显示（写隔离 `settings.json` 后还原）、添加/编辑供应商、编辑模型（改价保存写入隔离 `models.json`，焦点回到行菜单）、删除确认（裸 Enter 不删除，取消未删）、关闭后再次打开。真实调用仅 magpie `/v1/models`（70 个模型），写入都在隔离目录，未改用户配置。验收中修正：窄窗 magpie 卡片地址被压成省略号；选择器搜索框缺少聚焦金色边框；用户在 magpie 地址添加的供应商被误判为「magpie 托管」，读取只读且改模型被拒；弹窗输入框文字多了约 10px 内边距。原型内容：以供应商为中心。magpie 这类网关托管的供应商只读，只控制模型是否出现在选择器里和新对话默认；自定义供应商可增删改（Base URL、接口类型、密钥存钥匙串或配置文件、给哪些 Agent 用、测试并获取模型、单个模型增删改），直接写各 Agent 的配置文件（Pi `models.json` / `settings.json`，Codex `config.toml`），改前备份。官方账号（ChatGPT、Pi `/login`、OpenCode）只显示状态并引导登录。
- 「调用命令」在 HTML 和 Rust 都只有插入 `/` 的入口。Agent 自带命令的[列表](../design/peregrine-prototype.html#slash-commands)已在第四阶段补进原型，正在等审核。它与全局搜索面板里的应用命令是两回事。
- 原型中的固定项目名、假 Agent 版本/账号、随机 token、模拟审批计时和提交哈希，只用于展示状态；实现和验收必须用真实数据或明确隔离的测试数据。

**逐项关闭规则：** 每个编号记录实现位置、实机验收结果和还没覆盖的状态。有一点能用就标「部分」，不能仅因入口已出现或构建通过就标完成。新增或修改已审核的交互时，先更新原型再交审核；照已审核的细节实现无需重复审核。
