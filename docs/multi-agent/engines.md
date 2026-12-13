# 五种引擎的委派、权限与恢复边界

2026-12-12 调研。本文核对官方文档、发布版源码和本机工作树，另引用[本次隔离实验](experiments.md)。文中的「历史实测」取自仓库 [Claude 插件兼容记录](../CLAUDE_PLUGIN_COMPAT.md#6-子-agent)，不能替代本次新功能验收。上游滚动文档只能说明调研时的产品行为，版本有差异时优先核对目标发布版和协议实测。

[首轮真实模型验收](live-validation.md)已观察到 Codex 主模型选人、Pi 两路请求同时在途和正确回传。[后续实验](routes-results.md)完成 Codex、Pi、Claude Code 两两双向委派，并分别验证[已完成会话续聊](resume-results.md)。Claude Code 使用已配置的 GLM 路由，尚未验证 Anthropic 原生模型。其他候选引擎没有纳入本次实测。

## 先确定由谁保证执行

假设用户要求「让审查员和测试员分别只读分析，两个结果都到齐再汇总」。让主模型看见两个角色，仍可能出现未调用、选错角色、重复调用、提前总结。建议由 Peregrine 锁定两个角色版本，创建两个独立任务并收集终态。即使两人都用 Codex，也走相同的流程。用户只是想让主模型自行找帮手时，才考虑放开原生委派。

| 用户意图 | 由谁启动和收尾 | 结果依据 |
|---|---|---|
| 使用某个角色独立处理 | 宿主开一个带角色说明的普通新会话 | 指定阶段的目标回合和输出 |
| 将几个角色交给主 Agent 自行选择 | 宿主向本轮主 Agent 提供有限目录和委派工具，每次受理后创建独立子任务 | 主 Agent 可不选，已受理的任务各有记录 |
| 指定参与者、并行关系或下游依赖 | 宿主直接建任务，模型只执行分配到的步骤 | 依赖规定的全部结果，缺失必须可见 |
| 使用插件附带的引擎原生角色 | 引擎调度，宿主关联并展示可观察到的活动 | 按引擎证据标记，不能代替上面已受理的独立任务 |

**关键限制**是原生角色通常处于父引擎的权限域。任务需要更窄的工具、更小的工作区、明确的模型、独立预算或确定的执行次数时，先检查宿主能否在新阶段实际执行这些限制。做不到就报告具体缺口，避免切回权限更宽的路径。即使另开进程，继承的用户配置、项目扩展和原生 MCP 仍需核对。

## 本地接入现状

以下按 [AgentDescriptor 和 ExtensionSet](../../crates/agent_core/src/agent.rs)、[阶段扩展组装](../../crates/peregrine/src/extensions/mod.rs) 和 [插件角色转换](../../crates/peregrine/src/extensions/claude_plugin.rs) 逐项核对。表中「主会话」也适用于未来宿主单独启动的子任务。现有插件导入受会话范围和插件开关限制，群聊不加载这些角色。

| 引擎 | 主会话指令进入哪里 | 现有插件角色进入哪里 | 只读适用性与先决条件 |
|---|---|---|---|
| [Codex](../../crates/agent_codex/src/driver.rs) | App Server 的 `developerInstructions` | 阶段 TOML 文件加 `config.agents` | 有独立只读模式。父会话可写时，不能靠角色文件保证子任务只读 |
| [Claude Code](../../crates/agent_claude/src/lib.rs) | `--append-system-prompt` | 阶段插件目录经 `--plugin-dir` 注入 | 描述符的 `read_only_mode` 为空。计划模式、询问模式都不能直接充当严格只读 |
| [OpenCode](../../crates/agent_acp/src/opencode.rs) | 现行 ACP 驱动首次提示的文本块 | v2 的 `agents` 配置，限非只读父会话 | 有只读模式，但 shell 和外部目录仍为询问。无人工值守时需拒绝，且要核对已有授权 |
| [Gemini CLI](../../crates/agent_acp/src/gemini.rs) | 现行 ACP 驱动首次提示的文本块 | Unix 阶段覆盖目录，限非只读父会话 | 描述符的 `read_only_mode` 为空。项目策略和工具授权均需核对 |
| [Pi](../../crates/agent_pi/src/adapter.rs) | `--append-system-prompt` | 未接入插件原生角色 | 有宿主扩展实施的只读工具集合。新委派 MCP 工具默认也会被挡住 |

**推荐的首轮验证组合**为独立的 Codex 与 Pi 只读执行者，使用只含合成输入的隔离目录。先由宿主确定性派发，再验证一个能安全调用协作工具的主引擎。这个选择只代表接入优先级。是否能禁止非预期原生委派、限制本机扩展和还原结果，仍需逐项测试。

## Codex

- **原生定义与并行。** 自定义角色可用项目或用户目录下的 TOML 定义，指定名称、描述、开发者指令、模型和推理偏好。并发限制针对同一会话中打开的子线程，不能控制另一个引擎或另一个父会话。当前文档推荐 `agents.max_concurrent_threads_per_session`，旧键 `agents.max_threads` 仍作为别名。见 [Codex 子智能体说明](https://learn.chatgpt.com/docs/agent-configuration/subagents)。
- **权限实质。** [0.174.0 的角色覆盖逻辑](https://github.com/openai/codex/blob/rust-v0.174.0/codex-rs/core/src/agent/role.rs#L30-L114) 和 [0.177.3 同一实现](https://github.com/openai/codex/blob/rust-v0.177.3/codex-rs/core/src/agent/role.rs#L30-L114) 都只复制有限字段。可关闭部分功能，包括 shell 工具，但不会把角色文件的 `sandbox_mode`、`approval_policy`、`mcp_servers` 应用为独立授权。当前机器的 standalone 目录指向 0.177.3，历史验收使用 0.174 系列。另见 [0.177.3 的 config_file 加载逻辑](https://github.com/openai/codex/blob/rust-v0.177.3/codex-rs/agent-roles/src/loader.rs#L140-L160)。
- **历史证据的边界。** 仓库 `stage_role` 会在只读角色文件里写入 `sandbox_mode`。[既往测试](../CLAUDE_PLUGIN_COMPAT.md#63-codex)能证明父会话只读时成功加载并调用角色。若父会话允许写，不能据此承诺子角色只读。需要把必须只读的角色单独开到只读阶段，同时收窄全部有副作用的工具。
- **事件与续聊。** [App Server](https://learn.chatgpt.com/docs/app-server) 区分读取、恢复、派生线程及中断回合。仓库 [CodexDriver](../../crates/agent_codex/src/driver.rs) 通过 `subAgentActivity.agentThreadId` 绑定子线程，查 `agentRole` 解析身份，接收子线程请求与 `turn/completed`。保存线程、回合及审批请求各自的 ID。标题和路径可变，不能用于授权。崩溃后先读原线程核对结果，再决定是否续聊，避免重复发送上一任务。

**本次隔离实验已复现此差异。** [Codex 0.177.3 实验记录](experiments.md)使用模拟 Responses 服务驱动本机真实引擎。在角色 TOML 指定只读时，父会话为 `workspace-write` 的子角色仍能写入临时标记，父会话只读时写入失败。该对照验证了这条命令的执行边界，未验证真实服务商。新方案遇到权限不匹配应在启动前改走可落实限制的独立阶段，或明确拒绝运行。

## Claude Code、Agent SDK 与 Agent Teams

三者提供不同的控制面，不能把 SDK 的类型直接当成现行桌面驱动已经实现的接口。

| 入口 | 可借鉴的机制 | 约束 |
|---|---|---|
| [Claude Code 子智能体](https://code.claude.com/docs/en/sub-agents) | Markdown 加 YAML 头部，工具允许和拒绝清单、模型、回合限制，支持前后台和嵌套 | 插件来源不采用部分字段，如 `permissionMode`、`mcpServers`、`hooks`。在非交互模式下，后台孙任务可能晚于直接父任务结束。要限制嵌套需实际禁止派生工具 |
| [Claude Agent SDK](https://code.claude.com/docs/en/agent-sdk/subagents) | 在 `query` 选项中传递角色字典，通过 `parent_tool_use_id` 关联中间消息。可并行，支持同一会话内按子智能体身份继续 | 续聊依赖原会话和可用的子身份。部分内置角色可能缺少该 ID。达到 `maxTurns` 可能留下部分结果。字段定义见 [Python SDK 的 AgentDefinition](https://github.com/anthropics/claude-agent-sdk-python/blob/main/src/claude_agent_sdk/types.py#L98-L115) |
| [Agent Teams](https://code.claude.com/docs/en/agent-teams) | 负责人、独立成员、共享依赖清单、认领锁和点对点消息 | 实验功能，默认关闭。启动时无法为每名成员分别指定权限模式。单会话单团队，不能嵌套团队，恢复主会话不会恢复进程内成员 |

[本地驱动](../../crates/agent_claude/src/driver.rs) 基于 CLI 流式事件，`subagent_event` 用 `tool_use_id` 对齐 `task_started` 与 `task_notification`，按状态、耗时和摘要更新。仓库 [2.1.339 历史验证](../CLAUDE_PLUGIN_COMPAT.md#61-claude-code)覆盖插件角色的调用。尚无证据说明任意 Teams 成员或后台嵌套任务都能经该路径单独恢复、精确取消。

**迁移建议**　保持 CLI 作为当前接入点。新角色独立运行时显式约束派生工具、文件操作和 MCP。不要仅凭在角色头部添加 `readOnly` 对外保证权限。当前 `stage` 仅在父环境传入只读时主动覆盖工具列表。若未来需要 SDK 的子会话续聊，先证明 CLI 事件能稳定取得同类身份，再评估引入第二套运行环境的价值。

## OpenCode v2

[上游角色文档](https://opencode.ai/docs/agents/) 将主角色与子角色分开。子任务在独立后台会话中运行，每轮空闲时都可以报告。父角色决定能启动谁，子角色按自己的权限运行。子角色可指定模型，缺省继承父会话。当前配置中的 [subagent_depth](https://opencode.ai/docs/config/) 默认限制为一层，不能据此推定机器上没有覆盖配置。

**最容易出现错误的两处映射**如下。

1. [权限规则](https://opencode.ai/docs/permissions/) 按顺序合并，最后匹配项生效，另有项目保存的授权和更高层策略。子角色不会自动继承父角色的所有限制。当前 [转换函数 `opencode`](../../crates/peregrine/src/extensions/claude_plugin.rs) 按 `tools` 生成 `edit` 和 `shell`，未逐项应用源角色 `readOnly` 与 `disallowedTools`。例如只声明 `disallowedTools: Write` 时，该函数仍可能输出 `edit: allow`。这是静态映射差异，最终动作还受运行策略影响。导入器应先计算有效权限，不能无损映射时阻止该运行方式。
2. 工具的完成事件可仅表示派发成功。[既往 2.4.5 测试](../CLAUDE_PLUGIN_COMPAT.md#62-opencode)与 [本地 completed_subagent](../../crates/agent_acp/src/opencode.rs) 显示，需要核对子会话、父 ID、发送时刻之后唯一对应的用户回合及末尾 `idle.outcome`。当前 [Session 补查](../../crates/peregrine/src/session.rs) 最长尝试 300 秒。多个新回合、缺少终态和超时都不应直接放行下游，也不应自动再执行一遍。新增任务应保存可校验的回合关联，减少按时间匹配的歧义。

## Gemini CLI

[官方子智能体说明](https://geminicli.com/docs/core/subagents/) 支持按描述自动选择与输入开头指定角色。用户或项目 Markdown 可声明工具、模型、回合和时限。省略工具字段会继承父工具，空白的配置编辑器不能未经确认就解释为「允许全部」。策略可按 `subagent` 选择生效范围。[0.72.0 本地执行器](https://github.com/google-gemini/gemini-cli/blob/v0.72.0/packages/core/src/agents/local-executor.ts#L550-L735) 区分超时、外部中断和回合上限，部分终止路径还会尝试输出收尾信息。有文字返回仍可能超时。

[当前接入](../../crates/peregrine/src/extensions/claude_plugin.rs) 用 `GEMINI_CLI_HOME` 指向阶段覆盖目录，将源角色工具名映射成 Gemini 工具。Unix 下仍链接原目录中的设置、凭据及历史等内容，因而该覆盖层只解决注入位置问题。独立验收须另用隔离目录和新会话，不能把这一层视为数据隔离。[0.72 历史记录](../CLAUDE_PLUGIN_COMPAT.md#64-gemini) 中 ACP 默认策略曾拒绝调用，独立配置精确允许测试角色后才验证通过，内部工具交互审批仍待验证。

**首轮约束**　保留宿主的结构化角色引用，避免把原始 `@名字` 直接转交 CLI 触发第二次委派。模型配置、角色发现、角色调用许可、内部工具权限必须逐项检查。当前没有足够证据承诺任意本地角色经 ACP 并发执行后可独立重连。

## Pi

[Pi 官方说明](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/README.md) 将子智能体交给扩展实现。[官方示例](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/examples/extensions/subagent/README.md) 有单任务、并行和链式调用，示例最多接收八项、同时运行四项。其 [实现](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/examples/extensions/subagent/index.ts#L440-L520) 为角色派生单独进程，并把取消信号传下去。这些上限和清理逻辑属于示例，不能当成内置保证。

Peregrine 已经使用自己的 [Pi 扩展](../../crates/agent_pi/assets/peregrine-extension.ts)。只读模式以工具白名单为准，对新 MCP 工具默认阻止。建议初期把 Pi 用作独立只读执行者。若需作为主调度者，先验证协作工具调用者身份、项目和运行范围。受理任务涉及启动新执行者，不能仅按工具名称将整个服务列入只读例外。

[Pi 1.7.0 RPC 命令](https://github.com/earendil-works/pi/blob/v1.7.0/packages/coding-agent/docs/rpc-commands.md) 中断时会继续处理未清空的排队消息。[本地驱动](../../crates/agent_pi/src/driver.rs) 的停止测试已覆盖回应悬挂请求、`clear_queue`、`abort` 的顺序。新调度器应先冻结宿主派发，再清引擎队列并确认 `agent_settled` 或进程退出，核对目标回合与错误状态。只读最后一条助手文本可能得到上一次成功任务的答案。

Pi 1.7.0 在本次空配置实验中启用 `--no-extensions` 会同时移除协作 MCP 工具。[工具表对照](routes-results.md)中，主调度者使用隔离目录、仅加载协作服务，才看到了唯一允许的工具。子执行者仍可关闭扩展。不能把负责人启动参数原样应用于已有用户会话。

## 跨引擎契约与验证顺序

[ACP 会话协议](https://agentclientprotocol.com/protocol/v1/session-setup) 分别协商加载、恢复和系统级指令。只有对方声明相关能力时才能发送 `systemPrompt`，完全覆盖还需额外能力。[现行 AcpDriver](../../crates/agent_acp/src/driver.rs) 的 `prompt` 在首次请求中附加文本，`session/new` 等路径只组装工作目录、MCP 和所需的会话标识。若角色要求系统级指令，应拒绝无法落实的组合。可接受任务说明的角色可按普通文本发送，并记录实际级别。

[ACP 回合协议](https://agentclientprotocol.com/protocol/v1/prompt-turn) 允许取消通知后到达最后的更新。停止请求发出后仍需处理旧回合的更新和未决审批，等原请求返回取消结果，或记录未确认状态。停止不能撤销已经执行的外部写入。

| 验证顺序 | 具体夹具 | 通过条件 | 所需环境 |
|---|---|---|---|
| 1. 角色有效权限 | 可写父配只读子、仅有禁止列表、工具字段缺失和空集合、已有同名原生角色 | 逐项比较生成配置与有效能力。无可靠约束时阻止派发，无静默放宽 | 离线转换测试，随后按目标版本做隔离探测 |
| 2. 调度工具归属 | 父会话可用协作工具，原生子回合或同项目其他会话尝试调用 | 只有指定调用方可创建任务。若引擎让原生子角色共享父级工具且无法识别来源，必须关闭该嵌套路径或停用自主调度 | 模拟协议，随后真实引擎 |
| 3. 并行与结果 | 两个新阶段各读取独立随机标记，调换完成顺序并制造一次重复通知 | 重叠执行可证，结果各归原任务，每条依赖只释放一次。引用其他任务或旧会话的文字不算通过 | 模拟乱序，真实模型验证跨引擎 |
| 4. 取消与审批 | 一个成员等待审批、一个流式输出，父回合提前停止 | 不再新增任务，未决审批关闭，晚到帧不复活任务。无法确认停止时保留待核对状态 | 模拟时序，按支持范围做真实抽查 |
| 5. 崩溃恢复 | 派发后失联、已完成未回传、原生历史缺失或出现多个候选回合 | 先核对身份和终态，只补缺失的回传。无法归属时不自动重发 | 离线重放，真实模型验证原生续聊 |

上线按「引擎版本、接入协议、权限模式、操作」分别记录资格。原生角色可被发现、可运行、可安全限制、结果可追踪、可恢复是五个独立结论。历史角色回显测试仅能证明其覆盖的组合。
