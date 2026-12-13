# Orca 与 T3 Code 给 Peregrine 的设计启示

2026-12-12 · 对照调研。核对 Orca 官网、[stablyai/orca 源码](https://github.com/stablyai/orca/tree/c17d0f285e896c1ae4ddf0b28091738056419239)和 [pingdotgg/t3code 主仓库](https://github.com/pingdotgg/t3code/tree/2eca90e084b14975f8f2aae2bf84c0ddd6bf690b)。下文 GitHub 链接固定到本次查阅的提交，Orca 官网会持续更新。仅静态核查，未安装或运行两款产品，未调用模型。

**建议让用户保存角色，给主 Agent 传递有范围的委派资格，给宿主传递必须执行的任务。** 在退款审查中，用户可能想请两位专家各查一件事，也可能想比较两种独立的修法。这两个意图都会产生并行任务，但验收、工作目录和交付完全不同。

先看产品状态。[Orca 的 Orchestration](https://orca.dev/docs/cli/orchestration) 标注 Experimental。文档要求开启实验设置，同时注明实验面板及其开关暂不可用，CLI 依赖运行中的 Orca。需按目标版本实测可用入口。[T3 Code 的 Workflows](https://github.com/pingdotgg/t3code/blob/2eca90e084b14975f8f2aae2bf84c0ddd6bf690b/docs/user/workflows.md#L1-L17) 属于 Labs，需要在执行任务的服务端启用。以下借鉴具体机制，不能据此认定任意安装版已开放全部功能。

## 1. 从创建自己的智能体到委派

[Orca Bots](https://orca.dev/docs/bots) 把名称、职责、记忆、自动化、运行机器和模型选择放在一个长期对象上。[导入说明](https://orca.dev/docs/bots/import)会先列出导入计划，旧机器人的自述保留为参考资料，自动过滤凭据仍有遗漏风险。另一个入口 [Orca 的监督执行](https://orca.dev/docs/cli/orchestration#preferred-supervised-loop)按执行机器支持的引擎启动成员，启动回执可区分申请的参数和实际采用的参数。两套文档没有证明任意 Bot 可直接作为同名 CLI worker 启动。

[T3 的子任务说明](https://github.com/pingdotgg/t3code/blob/2eca90e084b14975f8f2aae2bf84c0ddd6bf690b/docs/user/subagents.md)把模型提示、宿主委派和引擎内部子任务区分开。输入模型引用能提示主 Agent 选择委派对象，主线程本身的模型保持不变。通过 `delegate_task` 创建的子线程可选择其他提供方、模型、独立工作树或关联机器。本地委派线程可继续交互，原生子任务由父线程接收指令。文档中的只读查看指交互方式，不能据此判断进程有没有写文件权限。

### 套用到退款审查

先创建「需求审查员」和「测试审查员」。前者对照需求与补丁找偏差，后者对照需求与测试找遗漏。都要求返回结论、证据和无法判断的事项。先选清材料范围，再解析引擎和模型，保存为两个独立修订。见[角色定义](agent-spec.md)和[退款流程](flow-review.json)。

| 用户原话 | 应建立的执行关系 | 用户如何核对 |
|---|---|---|
| 「以后按这套规则检查测试」 | 保存角色草稿，确认职责、工具、输入和适用项目后发布修订 | 保存不产生任务。角色被修改后，旧运行仍能查到原修订 |
| 「这两位都要查」 | 宿主直接登记两项必做任务，容量不足时依次排队 | 即使主 Agent 提前回答，仍能看见未完成的任务 |
| 「需要时问这两位」 | 给主 Agent 一个只含允许委派项的目录，由它选择零、一或多项 | 显示实际选用的成员，不把未选者计作成功。现有独立核心的自主委派一批需一次取得全部名额 |
| 「我就想和测试审查员聊」 | 以该角色单独开始对话 | 新对话负责回答，原对话不等待子结果 |
| 「让另一位接手后面的工作」 | 对明确选择的上下文做交接，另行核对仍在运行的任务 | 原任务不会因切换对话自动获准再次执行 |

建议主 Agent 只看到本次候选项的标识、职责、输入要求和结果格式。宿主负责解析角色版本、执行环境、实际模型能力和授权。用户点名必须使用的角色不可静默替换。保存或导入角色时，记忆、脚本、定时任务和外部连接分别审核。第一步只需建立职责与输入契约。

## 2. 并行分工和竞选方案应分开验收

[Orca 的竞选示例](https://orca.dev/docs/recipes/parallel-agents)给三个独立工作树相同的起点与请求，最后由人比较改动，选一份。它描述了一种人工操作流程，未证明能自动评出最佳实现。其[并行启动指南](https://github.com/stablyai/orca/blob/c17d0f285e896c1ae4ddf0b28091738056419239/src/cli/skills/guides/orchestration/references/parallel-start.md#L1-L15)另指出，多次单独调用可能依次等待成员就绪，启动回执缺失还需先核对原任务。因此，计划能并行和实际有时间重叠要分别记录。

| 本次意图 | 分配方式 | 工作目录建议 | 收尾 |
|---|---|---|---|
| 并行分工，分别检查规则和测试 | 两份任务说明，独立输入范围 | 仅传文本时不给仓库。需要读文件时用同一冻结快照，按角色限制读取 | 保留全部必做意见和缺失项，按来源汇总 |
| 并行开发，分别改业务和测试 | 各自负责明确的修改范围，约定接口 | 每个写入者一份独立工作树，另建临时集成副本 | 检查补丁能否组合，组合后执行完整测试，再核对目标目录 |
| 竞选方案，各自修复同一问题 | 同一基线、同一说明、同一验收集，候选间隔离 | 纯方案比较可只传文本。改代码则每个候选一份工作树 | 逐一验证，允许一个也不选。只交付选中候选，禁止把所有补丁自动叠加 |

**涉及写入的竞选规则。** 用户确认候选数和总预算。宿主保存比较所用的基线摘要、验收集版本和每个候选的产物摘要。先排除越权、缺失必需测试或基线不一致的候选，再展示测试结果、改动范围和残余风险。先完成只影响展示顺序。若要融合两个候选，建立新的集成任务，重新测试并审批。现有的 `all_settled` 只表达等待所有分支结束，不能单靠它实现评选。

[Orca 工作树](https://orca.dev/docs/model/worktrees)能隔离文件副本。端口、共享服务、凭据和仓库外写入还要各自管控。Peregrine 的[合成 Git 实验](worktree-results.md)已经展示两个改不同文件的补丁都可单测通过，组合后却超出共享额度。建议无可验证的写入隔离时只交付方案，或明确改为串行。目标目录在并行期间发生变化时，保留候选等待重新比较。

## 3. 如何处理审批、失联和迟到结果

### 任务、尝试和决定

[Orca 的运行模型](https://orca.dev/docs/cli/orchestration#core-model)将 Run 用作持久化分组和协调人的收件箱，Task 管任务与依赖，Dispatch 代表一次具体执行。[报告结算源码](https://github.com/stablyai/orca/blob/c17d0f285e896c1ae4ddf0b28091738056419239/src/main/runtime/orchestration/db/dispatch-context/worker-report-settlement.ts#L75-L153)核对任务与派发的对应关系，处理冲突或过时的派发。[决策实现](https://github.com/stablyai/orca/blob/c17d0f285e896c1ae4ddf0b28091738056419239/src/main/runtime/orchestration/db/decision-gates/decision-gate-store.ts#L119-L168)保留首先生效的决定，重复相同决定可接受，冲突回答会失败，迟到超时也不能覆盖已处理的答案。

在 Peregrine 应分别处理三类用户动作。

1. **回答业务问题。** 如补充退款验收规则。记录问题、输入、目标任务和有效期，只放行相关步骤。审查找到缺陷仍可算审查成功。
2. **允许执行动作。** 如实际应用补丁。保留原生请求标识和来源，绑定动作、参数、目标与基线，基础权限不够时直接阻止。Orca 有可选的协调人代批配置，首版建议保留用户本人审批。T3 也按原生或宿主委派区分[审批归属](https://github.com/pingdotgg/t3code/blob/2eca90e084b14975f8f2aae2bf84c0ddd6bf690b/docs/user/subagents.md#L5-L19)。
3. **确认收到报告。** 仅表明指定报告已被接收。不能将它当作同意修复、允许写入或认可候选。

[Orca 对失联的说明](https://orca.dev/docs/cli/orchestration#when-a-worker-ends)明确提示，超时或无法验证存活状态时原工作仍可能继续。Peregrine 应继续占用对应名额，核对原生回合和外部副作用。停止请求、进程确认结束、工作区清理分别记录。

### 重启和外部副作用

[T3 的架构说明](https://github.com/pingdotgg/t3code/blob/2eca90e084b14975f8f2aae2bf84c0ddd6bf690b/docs/internals/01_architecture.md#L30-L65)由拥有工作区的服务端决定并持久化状态。命令收据、状态和待执行动作在同一事务中写入，随后才执行外部动作。[提交实现](https://github.com/pingdotgg/t3code/blob/2eca90e084b14975f8f2aae2bf84c0ddd6bf690b/apps/server/src/orchestration-v2/EventSink.ts#L987-L1024)与[执行器恢复逻辑](https://github.com/pingdotgg/t3code/blob/2eca90e084b14975f8f2aae2bf84c0ddd6bf690b/apps/server/src/orchestration-v2/EffectWorker.ts#L936-L944)说明，外部动作已成功但保存结果失败时，只有明确可重放的类型才重新入队。模型回合结束与后续检查点保存也有独立状态。

[T3 工作流](https://github.com/pingdotgg/t3code/blob/2eca90e084b14975f8f2aae2bf84c0ddd6bf690b/docs/user/workflows.md#L61-L90)另有启动去重、问题列表、并发池及失败策略。代码步骤与 Agent 步骤的重试策略不同，后者一般暂停等待人工恢复，离线启动失败有例外。服务端离线期间运行不会自行推进。[工作流执行接口](https://github.com/pingdotgg/t3code/blob/2eca90e084b14975f8f2aae2bf84c0ddd6bf690b/apps/server/src/workflows/WorkflowAgents.ts#L74-L101)用稳定的键关联步骤和回合。对 Peregrine，建议先落实下表，保留当前声明式流程，暂不引入可任意执行的 TypeScript 工作流。

| 中断点 | 恢复时先做什么 | 禁止默认执行 |
|---|---|---|
| 已认领，还没有发送证据 | 仅持有未发送请求且能证明未送出的执行器可报告未发送，否则核查 | 看到没有回执就再次启动 |
| 已最终放行，原生回执丢失 | 用原票据、执行引用、原生历史和产物核对 | 新开会话重复计费或覆盖文件 |
| 报告已持久化，接收确认丢失 | 按运行和报告版本查收，接收方去重 | 重新执行子任务或重复启动主模型 |
| 写入已发生，完成状态未保存 | 比对基线、实际改动和目标服务的收据，无法证明则等待核对 | 把状态未知解释成写入失败 |

## 4. 跨引擎交接应该传什么

[T3 可移植交接](https://github.com/pingdotgg/t3code/blob/2eca90e084b14975f8f2aae2bf84c0ddd6bf690b/docs/user/portable-handoffs.md)优先保留当前请求与重要历史，对长对话限制预算，排除推理轨迹、原始工具状态和附件，并引用省略内容。[实现](https://github.com/pingdotgg/t3code/blob/2eca90e084b14975f8f2aae2bf84c0ddd6bf690b/apps/server/src/orchestration-v2/ContextHandoffService.ts#L374-L431)按预算选择历史。正在运行的后台工作仍然存在。

建议 Peregrine 区分接管和分工。接管可携带用户目标、不可省略的约束、近期决定、原任务标识及未决动作。分工只携带该任务所需材料和明确允许的上游字段。需要回查时，每次重新核对当前接收者的访问权。关键材料超出预算则报告缺口，不能悄悄删掉约束。历史中的许可、命令文本和引用内容都不能自动变成新授权。

## 5. 独立核心的本轮接入与待验收边界

以下设计已进入独立工作树，见[受管执行与协作验收](managed-runtime.md)。对 Orca 和 T3 的判断取自上方资料。下面的本地验证只针对 Peregrine，桌面应用尚未接入。

| 可借鉴的机制 | Peregrine 的实现与限制 |
|---|---|
| 同题多方案、人工选取 | [候选对照](../../crates/agent_orchestration/src/comparison.rs)采用同一基线及输入。显式择优模式下先看对照，定案后只交付胜出正文。临时 Git 工作树演示未执行自动写回 |
| 并行开发的工作副本 | [Git 项目执行](project-runtime.md)仅复制批准的文件，独立验证成员提议与组合结果。重开后可核对审批和回收状态。源目录不写回 |
| 普通进度与需要答复的问题分开 | [成员通信](../../crates/agent_orchestration/src/progress.rs)绑定唯一尝试，普通进度不会唤醒待处理清单。问答没有审批效力 |
| 问题清单与交付回执 | [待处理项](../../crates/agent_orchestration/src/attention.rs)可限时等待，范围为单个父回合。界面与自动唤醒模型均未接入 |
| 按资源限制并行 | [资源池](../../crates/agent_orchestration/src/pools.rs)按就绪顺序等待，一次取得全部所需资源。同一调度库内另按[父回合轮转](fair-scheduling.md)分配总名额和引擎名额，支持暂停的父会话排队恢复 |
| 控制交接成本与内容 | [交接](../../crates/agent_orchestration/src/handoff.rs)按字节预算交接获准顶层标量。关键约束不得截断，无法容纳时明确失败 |
| 提交意图和执行结果分离 | [监督器](../../crates/agent_orchestration/src/managed.rs)先持久化尝试和关联标识，再允许中继外发。缺少终态或退出证据时保留名额。当前使用快照和收件记录，尚无通用外部动作队列 |

- [Store::attention 和 acknowledge](../../crates/agent_orchestration/src/attention.rs)提供按父回合隔离的待处理项，包括待答问题、结果未知、是否结束追加、待收报告。查看列表不消耗正文。确认按单个运行的报告版本顺序推进，重复确认不再推进，跳号会拒绝。宿主应在接收方可靠保存后再确认，不能在显示提醒时自动确认。
- [Store::admit 和 should_interrupt](../../crates/agent_orchestration/src/store.rs)把认领、最终放行和中断判断分开。[调度检查](../../crates/agent_orchestration/src/scheduler.rs)会复核请求摘要、当前权限、期限和适用的审批输入。适配器仍需在放行后按原请求发送，收到中断信号后真正中断并核对原生结果。这些接口本身不能证明外部写入只发生一次。

| 验收维度 | 方法 | 判定条件 |
|---|---|---|
| 必做与可选委派 | 离线固定输入后再用隔离真实引擎验证 | 点名两位必有两项记录，可选目录允许零调用。模型未调用时不得自称已审查 |
| 决策竞争与报告确认 | 两个独立数据库连接同时答复，同一报告重复确认，读取后模拟崩溃 | 一个有效决定，未确认报告仍可取回，已确认旧报告不吞掉新版本 |
| 放行与撤权竞争 | 在认领后和最终放行后分别撤权，模拟执行器记录发送次数 | 前者不发送，后者请求中断，未证实结束前不能复用名额 |
| 竞选与组合 | 合成仓库内固定基线，注入不同候选和目标目录漂移 | 竞选仅保留选中的交付物。组合须另验。基线不符不写回 |
| 交接与后台任务 | 从长上下文跨引擎交接，用新建隔离会话核对授权 | 新请求及关键约束完整，无未授权附件或旧审批，不重复派发存活任务 |

后续具体执行规则见[编排设计](orchestration.md)和[流程运行规则](flow-runtime.md)。
