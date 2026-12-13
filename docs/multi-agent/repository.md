# Peregrine 现有能力与多智能体接入边界

2026-12-13 · 结合主工作区未提交快照复核 · 工作树基线 `0e82a1f`，包含未提交改动。以下“现有”指查阅时的本地源码，单独检出该提交可能找不到部分接口。链接指向当前仓库，行号随并行开发漂移时可按符号定位。本篇记录代码走查，合并检查与离线测试另见[同步记录](workspace-check.md)。

**结论**　保留引擎原生子任务的显示和追踪。凡是要求指定身份、跨引擎、可恢复或必须按顺序执行的任务，由宿主持有执行记录，逐次启动独立的受限执行器。优先复用驱动与进程协议，补上任务所有权、统一名额、权限核验和结果交付。仓库中很接近的三个先例分别解决了不同的问题。

| 需要解决的问题 | 现有先例 | 仍需补齐 |
|---|---|---|
| 多个 Agent 如何分头做事 | 群聊为不同成员创建独立会话，分轮回答、互评、总结 | 任意任务依赖、必需与可选结果、跨轮重启 |
| 不开聊天面板如何驱动 Agent | 只读自动化直接驱动 Pi、Codex | 可归属的角色和任务输入、独立取消、结构化终态、父任务回传 |
| 启动回执丢失了怎么办 | 插件任务用 requestId 追查原任务，按 handle、cursor 跟踪 | Agent 进程未必能按外部 ID 查询，需要保留“无法确认” |

## 1. 从用户输入到引擎

1. [mention.rs](../../crates/peregrine/src/mention.rs#L48) 的 `File::token` 保存文件引用原文，[Session::submit_prompt](../../crates/peregrine/src/session.rs#L1390) 再解析文件、附件、斜杠命令、插件检查和知识库上下文。未来选择角色要保存带类型与稳定 ID 的引用。与文件同名时不得用字符串猜测，也不能把粘贴的外部文档、模型输出中的 `@名字` 当作用户授权。
2. [agents.rs](../../crates/peregrine/src/agents.rs#L67) 的 `intern` 将插件声明的 ACP 命令注册为引擎，`AgentKind::adapter` 选择适配器。[插件注册表](../../crates/peregrine/src/plugins/registry.rs#L88) 接受 `agents`，仍将 `subagents` 列作保留名。自建角色应另存定义与修订，运行时引用已注册引擎。无需为每次改提示词注册新的 ACP 命令，也不能由角色导入隐式安装可执行文件。
3. [Session::ensure_process_for](../../crates/peregrine/src/session.rs#L1952) 决定是否复用进程，解析原生恢复引用和扩展，再组装 [Launch / ExtensionSet](../../crates/agent_core/src/agent.rs#L71)。当前扩展变更检测包含库版本、项目、只读状态、会话覆盖等，忙碌时可能继续沿用旧进程。角色修订、可用团队、工具和目录变更要在新尝试启动前重新核对。权限被收回时，应立即阻断后续调用，不能只靠下次启动刷新。
4. [AgentAdapter](../../crates/agent_core/src/agent.rs#L175) 封装启动和历史读取，[ChatDriver](../../crates/agent_core/src/driver.rs#L149) 用事件驱动协议状态机，[StageRunner](../../crates/agent_core/src/stage.rs#L170) 负责进程、收发和记录。建议独立执行器拥有自己的 StageRunner，给调度器返回结构化事件。避免把任务执行绑定到 GPUI 窗口、焦点或侧栏中的 Session 实体。
5. [Session::commit_submission](../../crates/peregrine/src/session.rs#L1610) 登记会话、开始本轮授权并发送，[Session::sync](../../crates/peregrine/src/session.rs#L2201) 消费 `Signal::Finished`、停止扩展并运行回合结束钩子。驱动回合结束、子任务完成和父任务收到结果是三个独立事实。不能将父回合结束直接映射为整组成功。

有两处容易遗漏的差异。直接用 StageRunner 会绕过普通聊天的部分发送检查，未来需显式执行适用的宿主策略。直接复用聊天提交又会把内部材料送入插件观察、笔记等流程。应分别标识用户消息、主 Agent 委派和工具产物，按来源决定哪些钩子可以看见什么。

## 2. 当前的原生子任务能做到什么

[extensions::resolve](../../crates/peregrine/src/extensions/mod.rs#L1069) 在阶段准备时筛选启用的 Claude 格式插件，排除群聊，生成引擎专属配置及 `subagent_display`。后者服务于展示，不能用作权限依据。原生协议事件的关联方式各不相同。

| 引擎 | 本地实现与可复用信号 | 宿主必须区分的边界 |
|---|---|---|
| Codex | [child_started / child_frame / child_update](../../crates/agent_codex/src/driver.rs#L283) 按子线程关联行、审批和状态，结合 `subAgentActivity`、`collabAgentToolCall` | 任务路径与角色 ID 不同。展示输出经过 `text::tail`，不可从卡片重建完整产物 |
| Claude Code | [subagent_event](../../crates/agent_claude/src/driver.rs#L356) 按 tool_use_id 处理 task_started 和 task_notification | 后台启动回执与实际结束分开。完成通知可能缺少全文 |
| OpenCode | [ACP 驱动](../../crates/agent_acp/src/driver.rs#L868) 记录后台子会话，[recover_open_code_subagent](../../crates/peregrine/src/session.rs#L2169) 最多追踪约 300 秒，取不到可靠结果时记录 unconfirmed | 不能看到启动工具 completed 就让下游开始。新执行器若绕开 Session，需单独接入这段追踪，或禁用该模式 |
| Gemini | [ACP received](../../crates/agent_acp/src/driver.rs#L1366) 用 call 与 role 匹配专用结果帧，补足已完成但内容为空的工具行 | 当前注入路径跳过只读父会话，原生输出补齐也不代表能续接子任务 |
| Pi、通用 ACP | [扩展分派](../../crates/peregrine/src/extensions/mod.rs#L1079) 没有为这两类生成上述插件角色 | 可另行验证宿主独立调用，不能据此推断它们原生支持同一套委派接口 |

**权限映射存在需要验证的差异。** 主工作区的 `docs/CLAUDE_PLUGIN_COMPAT.md` 第 6 节约定只读角色不可扩大权限。实际 [stage_role](../../crates/peregrine/src/extensions/claude_plugin.rs#L261) 在 Codex、Gemini 路径读取 `readOnly` 和 `disallowedTools`。Codex 生成沙箱选项，不能据此承诺禁用单个命令工具。[stage](../../crates/peregrine/src/extensions/claude_plugin.rs#L219) 在父只读时重写 Claude 工具清单，其余由原生端解释。[opencode](../../crates/peregrine/src/extensions/claude_plugin.rs#L342) 主要按 `tools` 推导 edit 和 shell 权限，未见等价的两个字段映射。静态走查只能确认配置生成逻辑。[本次隔离实验](experiments.md)已另外验证 Codex 0.177.3 在可写父会话下没有按角色配置收紧到只读。其他映射还需逐项实测。

上线前应以“父可写、子只读”“声明禁止命令”“工具未声明”“原生插件或命令可产生外部副作用”分别测试。对必须满足的限制，缺少证据时拒绝该执行路径，并报告缺失能力。对同一逻辑任务，原生委派和宿主执行只选一条路径。若原生端无法关闭嵌套调用或无法区分调用者身份，不能把宿主的委派权限透传给它。

## 3. 群聊、交接、调度分别由谁负责

- [group.rs](../../crates/peregrine/src/group.rs#L976) 的 `runner_for` 为成员创建或恢复独立会话。`pump` 对每位空闲成员发下一条，`on_member` 拒绝审批并取消提问。[member_mode](../../crates/peregrine/src/group.rs#L44) 按只读、计划、默认顺序回退。这个回退配合群聊限制服务于讨论，不能直接作为强制只读的能力证明。[Group::restore](../../crates/peregrine/src/group.rs#L399) 将未完成回答和私聊置为已停止，丢弃未结束的总结。固定流程需要持久化已完成依赖及未交付结果。
- [request_handoff / switch_stage](../../crates/peregrine/src/session.rs#L873) 在同一对话中停下当前引擎并切换阶段，要求目标权限不扩大。[handoff_context::transcript](../../crates/peregrine/src/session/handoff_context.rs#L15) 提取可见对话、附件引用、问答等，排除内部推理和原始工具流水。委派期间保留主会话，子任务只接收必要的输入和已授权产物。即使是用户可见的全文和附件路径也不默认跨引擎发送。
- [host::Concurrency](../../crates/peregrine/src/host.rs#L148) 默认总数 8、每引擎 4，总数限制在 1–16。[Workspace::slot_available / drain_schedule](../../crates/peregrine/src/workspace.rs#L862) 只统计 `open_sessions`，按 AgentKind 计同引擎，按最早排队顺序尝试启动。队首名额不足时停止。这里已有实际逻辑，不宜依据[早期计划中的“尚未接入”](../IMPLEMENTATION_PLAN.md#L48)推断现状。
- [Session::occupies_slot](../../crates/peregrine/src/session.rs#L1149) 包括待启动或 driver 非 Idle。[现有审批测试](../../crates/peregrine/src/workspace/agent_tests.rs#L725) 明确等待审批占名额。群聊 `pump` 直接以 queue=false 提交，自动化另起 StageRunner，原生子线程也不逐个变成 open_sessions。因此当前设置不能解释为覆盖所有后台任务的全局硬上限。

**要先解决的死锁。** 总数设为 1，或同引擎上限为 1 时，主 Agent 占有最后一个可用名额，若它同步等待排队中的同引擎子任务就无法前进。多个父任务互相占满名额也会出现同样的问题。建议由一个仲裁点核算活跃父执行、受控子执行和队列。只在父回合已确认结束或可安全挂起且不再消耗相应资源时释放名额。没有进展路径就立即返回容量冲突，允许主 Agent 自行回答或由用户改成分阶段执行。不得把等待审批的进程偷偷扣除。对不可观测的原生并行，单列为引擎内部行为，要求硬上限时关闭该路径。

## 4. 协作工具与审批

[扩展解析](../../crates/peregrine/src/extensions/mod.rs#L827) 处理项目范围、扩展开关、会话覆盖及群聊限制。[run_bridge](../../crates/peregrine/src/extensions/bridge.rs#L2093) 在单个 stdio 循环内依次处理请求。[Target::Tasks 对应的 AgentSource](../../crates/peregrine/src/task_sources.rs#L949) 用于外部事项查询与写回提议，不能直接解释为启动智能体。宿主协作工具应有独立的目标类型和只对本次授权可见的目录。

| 现有事实 | 对新能力的约束 |
|---|---|
| 桥接一次处理一条请求，[McpLaunch](../../crates/agent_core/src/agent.rs#L114) 还定义了调用超时 | 创建任务落盘后快速返回 ID。等待采用短时有界查询。取消要能由独立宿主路径发起，避免一个长等待堵住同连接的取消 |
| [Broker::call](../../crates/peregrine/src/extensions/bridge.rs#L1187) 重新检查服务、工具描述、声明类别及规则 | 模型只能提交允许的角色和输入。服务端绑定项目、会话、父任务、尝试、目录及修订。禁止请求参数指定任意引擎命令、提升模式或选取其他会话 |
| [Gate::begin_turn / stop](../../crates/peregrine/src/extensions/approval.rs#L348) 开启或失效本回合 epoch，清理待处理请求 | 每个并发子执行使用独立 Gate。旧审批即使请求号重用也不得批准下一次尝试。父回合结束后继续运行的子任务由宿主管理，禁止借用已失效的父令牌 |
| [Session::commit_submission](../../crates/peregrine/src/session.rs#L1636) 对普通聊天才开放相关项目规则，按模式决定是否可写 | 子任务须显式标识来源。复用普通会话默认值可能误继承权限。先禁用记住授权，独立核验文件、MCP、外发、原生工具、嵌套委派 |
| [能力描述](../../crates/agent_core/src/agent.rs#L37) 中 steer 与 follow_up 是不同字段 | 有结果优先由本轮工具返回。父已结束时先存待交付，不自动续写旧线程。不能以“支持排队”推断“支持中途插话” |

工具目录碰撞还要覆盖大小写及下划线和短横线同名的情况，见 [same_server](../../crates/peregrine/src/extensions/mod.rs#L732)。协作工具的授权主体必须来自宿主建立的连接。仅靠模型提交的角色名或任务 ID 无法证明调用者身份。

## 5. 自动化、插件任务与持久化

[automation::execute](../../crates/peregrine/src/automation.rs#L438) 是当前最短的无界面执行路径。它只接受 Pi、Codex，使用空扩展和新会话。Pi 限定 read、grep、find、ls，Codex 使用隔离目录并禁用多智能体等功能。它检查模式、人工输入、审批和错误，同时等待已发送、Finished 和 Idle，再提取非空回复。这个模式适合验证单次只读子执行。它没有通用的任务依赖、逐任务中断、重启后接管或任意工具配置。

[前台调度](../../crates/peregrine/src/workspace/automation.rs#L140)首次检查时把中断的普通自动化标为失败。插件任务另有恢复路径。[Binding::call](../../crates/peregrine/src/extensions/jobs.rs#L267)核对项目、目录、安装快照、内容摘要和原生实现修订。在探测与启动前还会核验安装凭据。[Execution::step](../../crates/peregrine/src/extensions/jobs.rs#L423)首次启动前核对范围和预设，再从持久化记录确认授权。已有句柄就查询状态或请求取消，拒绝句柄变化和游标回退。

恢复时没有句柄，插件先按原请求号查询。如果明确返回 `missing` 且没有句柄，已取消的请求可以结束。定时请求在登记后 10 秒内还可重新检查授权并尝试启动。手动请求、超过窗口或仅发生超时都没有该资格。最终传给 [Run::apply](../../crates/peregrine/src/automation.rs#L265) 的 `missing` 记为失败。受管模型没有统一的请求号查询保证。缺少发送或退出证据时仍要保留占位与费用，禁止从超时、空历史或缺少句柄推断可以重发。

**恢复时需要独立处理四类数据。**

| 现有位置 | 可以恢复的内容 | 新增要求 |
|---|---|---|
| [ConversationMeta / ConversationStore](../../crates/agent_core/src/store.rs#L94) 和 [Session::open](../../crates/peregrine/src/session.rs#L583) | 原生恢复引用、交接分段、历史和阶段日志。读取失败仍可尝试本地重放 | 保存任务、尝试、受控子会话与父会话的显式映射，禁止凭标题或模型名认领 |
| [StageRunner::write_with_log / log](../../crates/agent_core/src/stage.rs#L299) | 进程收发痕迹。出站先写进程再记日志，日志写失败后可停止记录 | 先持久化派发意图，回执另记。崩溃后无证据时不得盲发。只重放展示不触发外部动作 |
| [queue_journal](../../crates/peregrine/src/queue_journal.rs#L6) 和 [restore_journal](../../crates/peregrine/src/session.rs#L1176) | 未发消息、交付不确定标识，恢复时暂停队列 | 单独记录结果已落盘、已通知、已消费。消息重放不得产生第二个执行 |
| [侧栏历史](../../crates/peregrine/src/store.rs#L254)、[history::recent / refresh](../../crates/peregrine/src/extensions/history.rs#L145) | 现有逻辑按群聊、自动化和来源过滤部分记录 | 受控子会话默认不进普通历史检索和记忆提炼。主 Agent 的任务指令不可被当成用户偏好。Pi 原生历史导入也需覆盖 |

## 6. 与并行会话错开及后续复核

编排库和文档在独立 worktree 开发。插件接口、测试报告与宿主交互仍在演进，未提交接口仅用于隔离验证。合并快照可以同时构建这些包，桌面入口尚未链接编排库。

接入前按以下顺序复核，以下都是未来验收项。

1. 对照当时的 `Session::commit_submission`、扩展解析、`Gate`、插件任务和会话索引，确认测试报告转草稿、附件引用不会无意启动委派。发起新任务只接受经过明确授权的结构化请求。
2. 离线重放四类原生事件，加入重复完成、同 ID 不同尝试、父先结束、结果为空、追查超时。模拟总名额 1、同引擎名额 1、多个父任务和迟到审批。断电点覆盖写入意图前后、进程写入后、结果交付前后。
3. 用隔离空项目和独立会话做最小真实验证，分别证明主引擎可调用、子引擎按限制执行、父正确取得结果。一次成功不能替代取消、恢复、权限和第二种引擎组合的验收。届时按[项目约定](../../AGENTS.md)另排原型与单实例应用验收。
