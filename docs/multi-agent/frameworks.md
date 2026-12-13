# 七种协作与编排方案的执行语义

2026-12-12 · 调研与架构建议 · 只读核查官方文档和固定提交的源码，未安装或运行这些框架，未调用模型。源码链接锁定本次查看的版本，官网文档可能跟随发布更新。文中涉及 Peregrine 的新行为均为建议。

**建议优先实现主 Agent 委派、宿主并行执行、结果按任务回收。** 主 Agent 能决定找谁帮忙，用户指定的必做任务、依赖关系、资源上限和审批约束由宿主强制执行。先让一个任务可追踪、可核对，再让用户复用一组任务。下面用同一个故障场景比较各种方案。

## 同一条请求会产生哪些承诺

> 请让日志分析师和代码审查员并行查退款重复通知，两边都查完再给出补丁建议。等我同意，才可以修改代码。改完再复核。

假设两位专家已具备相应的只读能力，分析同一份问题描述和代码快照。后面的修改阶段仅用来研究失败边界，超出首版只读验证范围。

| 可观察的事实 | 不能据此推断的事情 | 宿主还需要什么证据 |
|---|---|---|
| 主 Agent 说已安排两人 | 两个子进程已同时工作 | 两个已接受的任务，以及各自的开始和结束时间。只有一个名额时应显示排队 |
| 日志分支先完成 | 代码分支已有结论 | 两个指定分支各自的终态、有效结果和输入版本 |
| 主回合已结束 | 子任务已取消，或主会话已收到结论 | 父子关系、取消记录、结果接收记录 |
| 用户认可修复思路 | 已授权某个具体命令或任意代码修改 | 具体范围内的授权和驱动实际提供的审批决定 |
| 产生补丁后连接中断 | 写入失败，可安全再写一次 | 当前工作区、原任务收据、改动指纹和仍在运行的进程 |

### 快速选型

| 来源 | 最有参考价值的机制 | 套到这个案例时的限制 |
|---|---|---|
| OpenAI Agents SDK | 由主 Agent 负责的委派、嵌套工具审批 | 不应让模型自由决定是否跳过用户指定的专家 |
| Google ADK | 显式并行、分支结果、顺序汇总 | 恢复可能重复调用工具，需检查写入 |
| LangGraph | 分支写入持久化、中断与节点重试 | 节点会从头执行，外部动作需另做去重 |
| CrewAI | 角色、任务、团队组织和交付标准 | 输出校验失败与进程崩溃需要不同处理 |
| OpenClaw | 后台任务、回合结束后的结果交付 | 原生引擎调度有自己的预算，不能按宿主额度推算 |
| Dify | 逐项失败策略、人工决策和超时分支 | 互斥分支与并行分支的汇合方式不同 |
| n8n | 子流程接口、等待、异常处理 | 画布上的分支无法保证同时执行 |

## 1. OpenAI Agents SDK · 谁对最终答复负责

以 Python SDK 为准。[编排指南](https://openai.github.io/openai-agents-python/multi_agent/)区分两种关系。主 Agent 通过 `Agent.as_tool()` 请求专家帮助，仍由主 Agent 综合结果。通过 handoff 切换时，接收方接管本回合余下对话。若要保证两位专家都被调用，指南另提供在代码里并发执行的做法。手工指定两位专家时，宿主应直接登记两个任务，并对缺席给出原因。

- **交付内容。** [工具实现](https://github.com/openai/openai-agents-python/blob/f6a4ffba148ffb5383be51f3e37232db67352e0c/src/agents/agent.py#L1139-L1170)支持自定义提取结果。给主 Agent 传结论、证据位置和不确定项即可。切换责任人时需另行定义交接历史，参考 [handoff 的输入过滤](https://openai.github.io/openai-agents-python/handoffs/)。
- **审批和恢复。** 外层调用专家前可以审批，专家内部的工具也可以另行申请。嵌套审批在外层运行暴露，可用序列化的 `RunState` 恢复。会话历史与这份暂停状态分别保存，恢复还需相同会话存储。[人工审批](https://openai.github.io/openai-agents-python/human_in_the_loop/)和[会话管理](https://openai.github.io/openai-agents-python/sessions/)分别说明两种用途。
- **错误处理。** 普通 `@function_tool` 的异常可以格式化成模型可读信息，也可抛给应用处理。[工具错误处理](https://openai.github.io/openai-agents-python/tools/#handling-errors-in-function-tools)说明了不同配置。因此“拿到一段输出”不足以确认成功，宿主应保留独立的执行状态。

**对 Peregrine 的决定。** 「委派」归还任务结果，「交接」更换后续对话的负责人。保留现有的[阶段与交接语义](../ARCHITECTURE.md#恢复移交分叉)。SDK 的暂停机制只说明这种实现方式可行，无法推导出 Codex CLI 等独立进程支持同样的暂停序列化。

## 2. Google ADK · 并行任务怎样收齐

这里研究 ADK 的 Python 模板工作流。`ParallelAgent` 可与 `SequentialAgent` 组合，先并发调查，再调用汇总者。执行中会交错产生事件，结束后可按分支各自的 `output_key` 从会话状态读取结果。[并行工作流](https://adk.dev/agents/workflow-agents/parallel-agents/)和[执行模式](https://adk.dev/workflows/patterns/)明确区分事件流和结果收集。

- [并行事件合并实现](https://github.com/google/adk-python/blob/5b3096eb30ee3da950feb78e9a296bcdfa892a25/src/google/adk/agents/parallel_agent.py#L134-L163)会向外抛出分支异常，特定退出事件可取消挂起任务。业务要求“即使失败也等另一方出报告”时，要显式规定等待与取消行为。
- 开启可恢复配置后，[源码会排除已完成的子 Agent](https://github.com/google/adk-python/blob/5b3096eb30ee3da950feb78e9a296bcdfa892a25/src/google/adk/agents/parallel_agent.py#L209-L237)。[恢复说明](https://adk.dev/runtime/resume/)同时警告工具可能多次执行，恢复过程中不支持改动工作流结构。Python 可通过 [FunctionTool 的确认选项](https://adk.dev/tools-custom/confirmation/)在实际动作前申请确认。

**对 Peregrine 的决定。** 本例先固定两个任务 ID 和输入版本。允许同一角色被重复调用，每次都有自己的结果槽。实时文本按发生时间展示，最终报告按原任务顺序收集。日志分支成功后应用退出，重启时保留该分支，先查证代码分支，再决定如何补齐。修改流程定义应创建新版本。

## 3. LangGraph · 到底从哪里恢复

[检查点说明](https://docs.langchain.com/oss/python/langgraph/checkpointers)把整步快照和步骤内已完成任务的写入分开。同一轮并行时，某个节点失败，已写入检查点存储的其他成功节点结果可在恢复时复用。要跨进程使用，必须选择持久化存储并保留正确的线程标识。

[人工中断](https://docs.langchain.com/oss/python/langgraph/interrupts)可以携带可序列化的请求。恢复时，含中断的节点从开头重新运行，之前执行的动作有机会重复发生。[故障处理](https://docs.langchain.com/oss/python/langgraph/fault-tolerance)和[重试源码](https://github.com/langchain-ai/langgraph/blob/288f4046d72b2af31b1c5a9b3b8f5ce6a97ed0db/libs/langgraph/langgraph/pregel/_retry.py#L623-L691)显示，重试会清理本次尝试的图内写入，按异常类型、次数和退避策略决定后续执行。已经修改的外部文件不在图的回滚范围内。

**对 Peregrine 的决定。** 把「拟定补丁 → 收到审批 → 应用补丁 → 复核」分开记录。审批绑定任务、动作、参数和目标版本。若“写完文件”和“记下完成”之间发生崩溃，先检查实际改动和既有收据。不能确认时停止自动重试，交由用户核对。图快照只能证明宿主保存了什么。

## 4. CrewAI · 如何复用角色与交付要求

[团队流程](https://docs.crewai.com/en/concepts/processes)有顺序执行和由管理者规划、委派与校验的层级模式。[任务](https://docs.crewai.com/en/concepts/tasks)可声明目标输出、上下文来源、异步执行和结果校验。适合把“日志分析师”作为长期角色，把“在指定时间段找出通知重复的证据”作为这次任务，把“提供事件标识或明确说证据不足”作为验收条件。

- [输出校验源码](https://github.com/crewAIInc/crewAI/blob/a3bed5bab0c9905644b5e0bd63b1ab06cf0bb150/lib/crewai/src/crewai/task.py#L1530-L1582)为校验失败单独计算重试次数。专家缺少证据位置时可以请求补充。已经得到“没有可用日志”的有效结论时，不能为获得肯定答案不断重试。
- [Flows 持久化](https://docs.crewai.com/en/concepts/flows)允许保存状态、沿原标识继续，或复制快照到新的执行标识。[人工反馈](https://docs.crewai.com/en/learn/human-feedback-in-flows)允许暂停、收集意见和分流。反馈分类的结果不应直接成为执行命令的授权。

**对 Peregrine 的决定。** 角色定义、单次任务和执行尝试分别记录。管理者可以分派未指定的分工，不能改写用户点名的必做任务。复制历史运行时只复制可复用的定义和明确选定的输入，重新计算授权。另设补充说明的成本上限，避免一次执行错误引发多层自动重试。

## 5. OpenClaw · 主回合结束后谁接收结果

[会话工具](https://docs.openclaw.ai/session-tool)中的 `sessions_spawn` 在受理后台任务后返回运行和子会话标识。任务执行与结果通知各有生命周期。[等待与交接](https://docs.openclaw.ai/concepts/subagent-yield-handoff)说明主回合可结束，登记的任务和接收者继续存在。满足条件后，系统可另起后续回合。

- **结果回传。** [结果通知](https://docs.openclaw.ai/tools/subagents/announce)区分子任务结束和接收方已消费结果。[投递重试源码](https://github.com/openclaw/openclaw/blob/981eec3637e2f058a88b54568e35e21e788ce79d/src/agents/subagents/announce/subagent-announce-delivery-retry.ts#L39-L69)检查是否已有部分发送证据，降低重复发送的可能。
- **运行边界。** [嵌套和认证](https://docs.openclaw.ai/tools/subagents/nesting)包含深度、直接子任务数、逐级回传和共享凭据回退。[会话配置](https://docs.openclaw.ai/gateway/config-tools/sessions-and-subagents)明确区分普通子任务的并发预算与 Codex 原生调度。[执行审批](https://docs.openclaw.ai/tools/exec-approvals)还单独定义了无人处理审批时的策略。

**对 Peregrine 的决定。** 结果和待交付记录一起持久化。接收方改换引擎、会话被归档、用户停止任务或撤回授权时，保留可查结果，重新判断可否继续交付。失去确认时先查历史，防止第二次创建计费回合。首版以主动读取已完成结果为基础，自动唤起新回合要有明确授权和预算。只按宿主可见的任务统计并发，需严格控制总量时应关闭不可控的原生再委派，不能关闭则拒绝这种配置。子任务只取得本次执行需要且获准的凭据。

## 6. Dify · 分支、批量、失败与审批

有三种容易混淆的执行关系。

| 关系 | 官方定义与源码 | 对退款案例的意义 |
|---|---|---|
| 同一处理过程应用到多个输入 | [Iteration](https://docs.dify.ai/en/cloud/use-dify/nodes/iteration)可串行或并行，单项失败可终止、保留空位，或移除失败项。[Dify 的依赖声明](https://github.com/langgenius/dify/blob/477d11a65aff1c2672af00453aac1c836bc72b81/api/pyproject.toml#L60-L83)对应的 [Graphon 实现](https://github.com/langgenius/graphon/blob/58e5c313c8518b25d7db353c0a3262eebfb00186/src/graphon/nodes/iteration/iteration_node.py#L85-L106)对初始并行任务数取上限和输入长度的较小值 | 同一日志角色查多个时间窗。保留每个时间窗的身份和失败原因 |
| 多条互斥路径之一产生结果 | [Variable Aggregator](https://docs.dify.ai/en/cloud/use-dify/nodes/variable-aggregator)只适用于互斥路径。多个并行输出需要其他合并逻辑 | 审批通过与拒绝属于互斥路径。两名专家各自的结果必须分别收集 |
| 人工决策后分流 | [Human Input](https://docs.dify.ai/en/cloud/use-dify/nodes/human-input)由首个响应结束请求，超时可走单独分支，未连接时结束流程 | 同意、拒绝、超时分别记录。单次审批不能冒充多人会签 |

[错误处理](https://docs.dify.ai/en/cloud/use-dify/build/predefined-error-handling-logic)允许部分节点在失败时停止、返回默认值或转向失败分支。[HTTP 节点说明](https://docs.dify.ai/en/cloud/use-dify/nodes/http-request)指出超时请求仍可能已执行，修改数据时需要确认重复请求的效果。所查资料不足以证明所有版本和部署都能在宿主崩溃后从任意节点恢复。

**对 Peregrine 的决定。** 本例中“没有查到异常”和“日志读取失败”必须有区别。只有互斥分支可以直接选择一个上游值。用户要求两方查完时，缺少任一必需结果就阻止后续写入，允许生成标明缺失证据的进度说明。

## 7. n8n · 画布顺序、子流程与等待

[执行顺序](https://docs.n8n.io/build/flow-logic/understand-execution-order)说明，自 1.0 起新建工作流默认逐条执行分支，先完整走完一条，才处理下一条，画布位置会影响顺序，相关设置可以改变。[子工作流](https://docs.n8n.io/build/flow-logic/break-workflows-into-smaller-parts)允许约定输入，父流程等待完成时可取得子流程末节点数据。对于要求时间重叠的分析，必须由调度器明确启动独立执行单元。

- [Wait](https://docs.n8n.io/integrations/builtin/core-nodes/n8n-nodes-base.wait)描述挂起和恢复，支持按条件唤醒。[工具审批](https://docs.n8n.io/build/integrate-ai/ai-examples/human-in-the-loop-for-tools)把待执行的工具和参数呈给审核者。用于一个具体动作的许可应保留目标和参数版本。
- [执行引擎源码](https://github.com/n8n-io/n8n/blob/51a1e384065dee75257fb14c660a43f416024f45/packages/core/src/execution-engine/workflow-execute.ts#L1907-L1935)对节点尝试次数及间隔设置上限，恢复后没有可重新执行内容的错误会跳过此重试路径。[错误工作流](https://docs.n8n.io/build/flow-logic/handle-errors-gracefully)可集中处理失败通知，触发器自身失败时可用的运行信息更少。

**对 Peregrine 的决定。** 执行计划必须独立于布局。每个可复用流程声明输入、输出和可调用范围。工作流级等待可以落盘并释放已结束的执行资源，原生驱动若仍在等待审批则保留其实际占用。等待审批超时后不得代用户放行。

## 将调研结论变成可验证的约束

### 先解决三个边界

1. **责任边界。** 由主 Agent 提出任务和最终答复，宿主验证角色是否可调用、实际权限、输入来源及用户指定的依赖。手工工作流和模型提出的任务共用同一套校验。现有[群聊](../ARCHITECTURE.md)适合多位成员回答同一个问题，可借鉴独立上下文和总结机制。这里两名专家各有分工，需追踪不同的输入和结果要求。
2. **时间边界。** 主对话的一轮消息、一次协作、每个子任务的每次执行有不同的起止时间。原生会话可续聊只解决对话上下文延续。现有 [queue_journal.rs](../../crates/peregrine/src/queue_journal.rs) 中的待核对标识提供了先例，子任务回传还需要接收方、任务、尝试和结果版本。
3. **外部动作边界。** 任务完成、结果交付、写入生效分别确认。已有[自动化运行记录](../../crates/peregrine/src/automation.rs)里的 `Run::apply` 会对插件任务收据进行核对，任务缺失时不自动重新提交。可延续这一原则。禁止把重试交付转换成再次调用专家，禁止把重试分析转换成再次应用补丁。

### 在同一个案例上验证差异

以下是验收建议，未运行。前六项用模拟执行器和独立存储能稳定复现，第七项需真实驱动。

| 场景 | 故障注入或输入 | 应观察到的结果 |
|---|---|---|
| 并行与限额 | 两个分支都等到对方启动再放行，设外部测试超时。另用单名额串行夹具 | 两名额时两者都能开始并最终收齐。单名额时第二个排队，完成时间线准确反映串行过程 |
| 分支隔离 | 按反序回传，两个结果都有名为 `summary` 的字段 | 两份结果按原分工归属，互不覆盖 |
| 部分恢复 | 日志结果已落盘，代码分支未完成时终止宿主，再重启 | 日志只调用一次，代码分支先查状态，未知不盲重跑 |
| 补交结果 | 子任务已完成，接收确认丢失，重复送达同一条完成事件 | 接收方只保留一次有效结果。无可核验回执时标记待核对，不自动新增模型回合 |
| 审批过期 | 同意后目标文件被另一会话改动，或用户在超时后回复 | 旧审批无法用于新版本，拒绝或过期路径的写入次数为零 |
| 写入中断 | 执行器模拟已写入但未返回收据 | 不自动重写。可证明已生效时继续复核，证据不足则暂停 |
| 引擎能力 | 以隔离项目和真实模型最小化验证两个不同引擎的只读分工 | 分别核对启动、实际并行、终态、证据、主会话获取结果及可获得的用量。缺少原生回执时记录限制 |

### 框架取舍

第一阶段建议在现有 Rust 宿主内实现最小的任务依赖、并发、审批关联与结果交付。现有驱动掌握原生会话和停止方式，外接编排框架仍需对接这几项，且会新增第二套状态恢复责任。若后续确有跨机器调度或长时间无人值守需求，再以同一组故障用例比较外部运行服务。做外部集成时应先约定谁保存最终状态、谁可以重试、谁可发起计费请求。

调研无法直接证明各家 CLI 支持后台唤醒、跨进程续批、原生子任务硬并发限制或完备的用量统计。上述能力要按引擎与版本实测。文档中各框架提供的机制也不构成 Peregrine 已实现这些能力的承诺。
