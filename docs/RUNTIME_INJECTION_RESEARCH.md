# Dolina 搜索环境动态注入调研与接入方案

2026-12-14 · macOS arm64 · 第 1–4 节保留独立协议调研和初始验收目标。[应用接入](#v12) · [OpenCode 模型对照](#opencode-model-comparison) · [OpenCode 验收](#opencode-acceptance) · [四个引擎的统一验收入口](#search-acceptance)

## 1. 结论

在 [跨平台运行环境探测](RUNTIME_ENVIRONMENT.md) 之上，把「何时更新」和「是否写入原生历史」分开设计。优先 OpenCode、Claude Code，随后做 Codex 的轮次边界更新。Gemini CLI 保留验证分支。现有 Pi 作为对照，通用 ACP 暂不启用。

| 引擎 | 可用通道 | 更新时机 | 原生记录 | 建议 |
| --- | --- | --- | --- | --- |
| Pi 1.7.0 | context_with_system | 每次模型请求 | 之前验收中临时段未落入会话 | 维持现状 |
| OpenCode 2.4.5 | 插件 ctx.session.hook("context") 修改 event.system | 主会话每次模型请求，含工具后续推理 | 重载用户消息和会话导出都没有注入段 | 首选，限定验证过的版本与本地目标 |
| Claude Code 2.1.339 | stream-json 注册 SDK hooks，返回 additionalContext | 提交用户消息、工具成功或失败 | 记作 hook_additional_context 附件，恢复时可重放 | 仅发发生变化的状态，避免重复 |
| Codex CLI 0.177.3 | 稳定 App Server 的 thread/inject_items，发送 developer 项 | 空闲且准备开始新一轮时 | rollout 持久保存 developer 项，用户消息不变 | 轮前串行发送，轮内不抢发 |
| Gemini CLI 0.72.0 | 受信任临时项目中的 BeforeModel | 本次网关测试可作用于每次请求 | 测试中原生用户历史没有注入段 | 暂缓默认开启，仍有角色兼容性和配置接入问题 |
| 其他 ACP | session/prompt | 用户输入 | 额外文本块可能成为用户消息 | 默认关闭，按引擎验证独立接口 |

如果产品要求动态内容完全不进入原生会话，首批只接 OpenCode，保留 Pi。若允许原生历史中保存**有明确来源的非用户记录**，再启用 Claude Code 和 Codex。两种方案都不改写用户输入，不向旧会话追补新版指令。

## 2. 真实验证方法

- 直接运行与 Dolina 同类的 CLI 协议，使用临时 HOME、工作目录、配置副本和全新会话。主验证均指定已配置的 magpie 网关和 qoder/dfmodel。只发送合成测试数据。没有向用户项目写入钩子或更改用户设置、信任或历史。
- 同一进程依次给出 candidate 和 not_found 两份状态，关闭进程，用同一原生会话恢复后给出 unknown。每次生成独立随机码，用户问题不含答案。检查实际模型回复、原生持久化和重放结果。用户消息中没有随机码与模型在回答中主动复述随机码是两件事。
- 单独验证工具后续请求。Codex 和 Claude Code 在临时样本上通过局部 PATH 模拟 rg 不可用，真实命令返回 127，再单独执行 grep 返回 0。OpenCode 和 Gemini CLI 读取临时文本文件，第二次请求换成新码。状态由探针控制，验证传输时机。应用自动判定缺失、工具映射以及超时降级尚未接入验收。
- 这轮没有做缓存命中率、长上下文压缩、Windows 或 Linux 真机、远程沙箱、OAuth 原厂账号、多项目并发或 UI 验收。未把独立协议测试算作 Dolina 应用已上线。

## 3. 各引擎实测

### OpenCode

按 [OpenCode 服务端插件文档](https://opencode.ai/docs/build/plugins/server/)使用临时 Plugin.define，注册 context 回调。以 ACP sessionId 对照事件的 sessionID，只向 event.system 追加一段 text。未改 prompt、messages、工具清单、标题或压缩请求。[ACP 的 session/prompt](https://agentclientprotocol.com/protocol/v1/prompt-turn) 发送的只有用户原文。

- OpenCode 第一次自动选择了 opencode/big-pickle，三轮也成功。第二次直接指定网关模型时目录中没有该项，返回 -32602。随后仅在隔离配置副本中显式声明 [provider 模型](https://opencode.ai/docs/providers/)，并核对运行时 providerID 和 model ID，以下结果来自 magpie / qoder/dfmodel。
- 三轮依次返回 TXDD2843、TX97AD5B、TX4F9C94 及对应状态。再次 session/load 重放三条用户消息，均没有探针标记。session export 中完整注入段为 0 份。
- 另一次只提交一个用户请求，工具读取前后各触发一次 context，进入回调时都没有上一份动态段，最终回答含第二个码 TX5ABDBA。导出中仍为 0 份注入段。官方文档也将 context 限定为当前请求。
- 接入时复用 [OpenCodeStream 的临时插件安装方式](../crates/agent_acp/src/opencode.rs)，与现有[命令流插件](../crates/agent_acp/src/opencode_stream.mjs)独立开关。每次启动写入私有目录，原子更新只含枚举的快照。检查会话、实例代次、过期时间及本地目标。文件不可读、目标不明或配置冲突时不改请求。插件回调不得卡住主请求。

### Claude Code

使用 [Agent SDK hooks](https://code.claude.com/docs/en/agent-sdk/hooks) 对应的双向 stream-json。在 initialize 的 hooks 中注册回调 ID，按 control_request 的 hook_callback 返回 hookSpecificOutput。使用 [additionalContext](https://code.claude.com/docs/en/hooks) 提供事实。保留现有 --append-system-prompt 稳定正文。

- 三轮依次得到 TX80F5DF、TX28D420、TX81004B，同一 session_id 恢复成功。额外一轮 Read 失败，模型使用了 PostToolUseFailure 注入的新码 TXF03EEF。真实 Bash 失败和成功分别触发 PostToolUseFailure 与 PostToolUse，回复都含工具后的新码。一次成功回复也复述了旧码，提醒我们上下文会累计。
- 原生 JSONL 里是独立附件，用户原文没有注入内容。失败回调在本版给出 error 字符串和 is_interrupt，未见独立结构化退出码。不要单凭错误文字把工具永久标为缺失。
- [现有 Claude 驱动](../crates/agent_claude/src/driver.rs)只对 can_use_tool 实现审批处理。新增回调分支应在审批路由前独立处理，仅接受本实例注册 ID、会话与事件，排除子代理。超时或停用时回空对象，不返回任何权限决策，不改工具输入输出。不能把包含原始 prompt、路径或工具输出的回调帧记入宿主日志。探针和纯文本任务继续保持禁用钩子。
- [CLI 的 system-prompt-snapshot](https://code.claude.com/docs/en/cli-reference) 控制系统提示重建。无需为动态状态关闭它或反复重启 CLI。

### Codex

[App Server](https://developers.openai.com/codex/app-server/) 提供 thread/inject_items，可向已经加载的线程追加模型可见历史。使用本机 generate-json-schema 对比稳定和 --experimental 结果，再用真实模型验证。

- experimentalApi=false 时，turn/start.additionalContext 返回 -32600。同一稳定连接改用 thread/inject_items，元素为 message、developer、input_text，等成功回复后再 turn/start。三轮返回 TX734AC7、TX188E61、TXBC549A，保留固定标签。thread/read 中用户消息无标记，rollout 依次保存三条 developer 消息。
- experimentalApi=true 时，turn/start.additionalContext 传同一键、kind=application 的不同值，三轮更新同样成功，仍写入 developer 历史。另一个会话第二轮传空对象，模型仍答出首轮码。旧记录和先前回答都可影响后续输出。清空集合不能撤回已发送内容。
- 工具结束时立即追加的两个样本都读到了新码。人为延迟 350 毫秒再发时，两轮各产生两条助手消息，第一条使用旧码，第二条使用新码。thread/read 也包含这四条回复。350 毫秒是复现条件，不能当作安全时限。
- [Codex 驱动](../crates/agent_codex/src/driver.rs)保持稳定 API 和现有开发者指令合并。只在普通主线程空闲、有已提交用户输入时串行处理新状态。收到确认后才启动该轮。忙碌、steer、排队、取消时只更新本机缓存。当轮继续让模型读取原始工具返回。实验接口不作为首选。[Codex Hooks](https://developers.openai.com/codex/hooks/) 还涉及额外的钩子信任审核，本次未安装。
- 两个 RPC 缺少原子性。明确收到不支持时保留静态规则。确认丢失时不重发注入，也不自动重发用户输入。若已追加后用户取消，保留原生记录，下一次按新上下文发送完整状态或 unknown。

### Gemini CLI

按 [Gemini Hooks](https://geminicli.com/docs/hooks/reference/) 分别测试 BeforeAgent 和 BeforeModel。默认 trae-cn/DeepSeek-V4-Flash 路由返回 429，后续在临时配置切换 qoder/dfmodel。未受信任的测试目录里模型正常回复，但未观察到钩子。仅给新建的临时样本目录建立独立[受信任目录](https://geminicli.com/docs/cli/trusted-folders/)测试条件，随后钩子触发。

| 路径 | 真实结果 | 产品处理 |
| --- | --- | --- |
| BeforeAgent.additionalContext | 三轮更新成功，原生 JSONL 中出现三条包含快照的 user 记录，session/load 也能读回 | 排除 |
| BeforeModel 修改最后一条用户文本的请求副本 | 三轮模型可读，原生用户历史无注入段 | 修改了实际发给模型的用户文本，排除 |
| BeforeModel 在请求消息列表末尾追加 system 项 | 当前网关三轮返回 TX9CEAE5、TX17BEBE、TX1BD0F6。读文件后再次触发，得到第二次新码 TX9623CF。重载与 JSONL 中未发现注入段 | 仅保留实验结果 |
| BeforeModel 只传 config.systemInstruction | 一次对照，钩子触发，模型没有读到测试码 | 未验证可用 |

[Google Content 角色说明](https://ai.google.dev/api/caching#Content)限定 user 和 model。当前网关能接受 system 项，不能证明 Google 原生接口支持，也不能证明网关保留了系统权限。本机 0.72.0 的请求转换还会重组文本块，需先验证多模态和工具参数完整性。后续应先找到不改用户信任、配置和消息角色的官方接入方式，再做原生服务商验证。不能通过替换用户设置目录、强制信任项目或关闭信任检查来上线。

## 4. 推荐实施顺序与验收门槛

1. **统一信息来源。** [SearchProbe](../crates/agent_core/src/runtime.rs) 继续只提供启动路径证据。增加单独的模型可见结构，只允许固定工具名、状态、适用目标和版本。指纹、凭证、目录、原始命令、回调载荷不得进入该结构。执行端不明时省略本机断言。工具非零退出、无匹配、权限拒绝和中断要分开判断。
2. **按会话管理。** 复用 [StageRunner](../crates/agent_core/src/stage.rs) 的实例生命周期。只对新版本合格单聊开启，分叉及恢复遵循快照版本。Pi、OpenCode 在每次请求读取当前值。Claude Code、Codex 按变化发送整份小型快照，首发、恢复或权限切换先重新核对。明确失效后用 unknown 或 restricted 覆盖旧结论。不能靠沉默消除旧记录。
3. **分阶段发布。** 先做 OpenCode，随后做 Claude Code，再做 Codex。每个引擎独立降级，不强制开启实验协议，不更改用户模型选择。Gemini CLI 与其他 ACP 等兼容性验证完成再接入。无需新 UI，稳定指令预览沿用现有语义。
4. **应用验收。** 每个适配器补齐离线测试，覆盖旧版本、禁用钩子、超时、连续不变、并发会话、分叉、权限切换、取消及重启。用真实模型在隔离会话中从有工具变成缺失再恢复，验证含空格路径、未跟踪文件、无匹配、拒绝、超时及工具后续推理。核对用户原文、原生历史、宿主日志和助手回复次数。单独测量首字延迟、提示长度和缓存使用量，未测前不承诺缓存无损。

<a id="v12"></a>

## 5. v1.2 接入与验收

**范围**　符合条件的新普通单聊启用。Pi 保留 v1.1 的更新能力，Codex 和 Claude Code 由已发送的 v1.2 快照控制。OpenCode 以首次会话记录中的独立标记为准，缺少标记的旧记录默认关闭。恢复和分叉沿用来源记录。群聊、交接、自动化及隔离任务不新增这份信息。Gemini CLI 和通用 ACP 保留原有行为。没有修改用户配置、项目授权或界面。

**共用探测**　[SearchProbe](../crates/agent_core/src/runtime.rs) 检查启动 CLI 时传给本机进程的 PATH。仅检查文件元数据，不运行探测到的程序。candidate 表示存在候选文件，not_found 表示在检查范围内未发现，unknown 表示证据不足。它们都不证明远端、容器、WSL 或某种 Shell 中的实际可用性。候选缓存 5 分钟，其他状态 30 秒。状态到期后按需重查，权限切换和新进程会重新核对。探测不会修改系统 PATH。没有常驻扫描或自动安装。

**发送与降级**

- [Session](../crates/dolina/src/session.rs) 在发送前安排后台准备。冷缓存读取最多等待约 55 毫秒，发送流程为这项后台工作预留 80 毫秒。没有可用值时按引擎省略提示或使用 unknown。时间上限只针对准备工作，不代表整轮耗时。
- [OpenCode](../crates/agent_acp/src/opencode.rs) 在 2.4.5 及以上的 2.x 使用当前进程的临时插件。提交前原子发布快照，工具结束后异步更新。[插件](../crates/agent_acp/src/opencode_stream.mjs) 在每次主会话请求时读取有效数据，只追加过滤后的固定字段和说明。单次等待读取最多 60 毫秒，文件缺失、过期、会话不符或插件不可用就跳过。发送前等待解决了恢复时请求和文件写入顺序不确定的问题。工具后的异步刷新依然可能赶不上紧接着的请求。
- [Claude Code](../crates/agent_claude/src/driver.rs) 在 UserPromptSubmit、PostToolUse 和 PostToolUseFailure 检查变化，过滤子代理、未知回调、不同会话和中断。符合条件的 Bash 126/127 诊断只触发重新检查。回调不修改审批结果。原生会话可保留附件及请求记录。
- [Codex](../crates/agent_codex/src/driver.rs) 仅在空闲且有待提交的用户输入时，通过稳定接口发送 developer 项。未变化不重复发送。明确返回错误后本进程退回静态指令。Codex 要等新线程初始化完成才确认这项更新，首轮可能需要几秒，所以等待确认算作智能体启动的一部分，与启动共用连接时限（Codex 为 15 秒）。超时后提示「智能体连接超时」，中止本次提交并恢复草稿，不自动重发。原生记录一旦追加不能撤回。执行中和 steer 不追加，主线程命令返回 126/127 时刷新本地缓存，待下轮再发送。两种保留历史的引擎在恢复进程或压缩后会重新提供状态。
- [StageRunner](../crates/agent_core/src/stage.rs) 将内部确认、钩子载荷和回复与宿主会话日志分开。提示不拼入用户正文或设置页的稳定快照。模型仍可能在自己的输出里复述收到的内容。

**应用级验收**　使用 [real_search_environment](../crates/dolina/src/workspace/command_tests.rs) 通过 Dolina 的 Session、StageRunner 和真实 CLI 运行。每个样本使用单独的临时 HOME、配置副本、项目、会话和 PATH。使用 magpie 网关配置的 qoder/dfmodel，Claude Code 在应用内回报的模型名为 default，测试配置和进程环境均指定 qoder/dfmodel。只检查模型是否能读到当前事实，测试不允许模型调用工具。

1. 首轮和第二轮都没有 rg。检查同一原生会话、原始用户文本、每轮唯一助手回复和工具调用数为零。
2. 在临时 PATH 的 bin 目录创建名为 rg 的空文件，仅使元数据满足候选条件。等待 31 秒让未发现的缓存自然到期，不重启 CLI。
3. 释放进程后删除样本文件，恢复同一原生会话，再次确认 rg 未发现。这里没有安装或执行真正的 ripgrep。

Codex 与 Claude Code 的真实模型四轮均返回 not_found、not_found、candidate、not_found。Codex 原生记录中有三条 developer 项，Claude Code 有三份 hook 附件及相关请求记录。连续未变化时没有多发一份。另一次切换权限模式再恢复的测试也通过，进入只读模式可能重建进程，因此和同进程缓存到期分开验证。

OpenCode 使用真实 CLI 和本地模拟服务逐轮核对请求体。四轮主请求中各有一份临时系统段，顺序为 not_found、not_found、candidate、not_found。自动标题请求没有动态段。真实模型连续回答相同的单词时，出现过第三轮沿用上轮答案的情况。诊断版插件记录到第三轮已经追加 candidate，单次测得传输正确仍不能保证模型始终采纳。后续插件在状态变化时明确提醒模型，并通过回读完整 JSON 同时检查三个字段。

OpenCode 最终用 8 位随机十六进制版本号区分快照。同一进程内只在工具字段变化时更新版本，重启重新生成。版本号与用户、项目、会话和路径指纹无关。诊断运行前三轮的版本和字段逐一匹配，恢复后的第四轮插件已发出新版本，模型却回答 ABSENT。另一次模型读回新版本但沿用了旧 rg 值。最终插件在结构化状态旁补充了对应的搜索建议。即使版本匹配，也要以真实工具结果为准。

**离线与平台范围**　Dolina 测试 415 项通过、73 项按标记跳过。核心库和四个适配器 86 项通过，Pi 与 OpenCode 的 Node 测试 10 项通过。核心库与适配器连同测试在 x86_64-pc-windows-msvc 和 x86_64-unknown-linux-gnu 通过 cargo check。真实模型验收仅在 macOS arm64 进行。未覆盖这两个目标系统的真机运行、远端执行、长上下文压缩后真实回复、所有服务商、缓存命中率或首字延迟。第 4 节的完整场景矩阵仍是回归目标。

```sh
cargo test -p agent_core -p agent_codex -p agent_claude -p agent_acp -p agent_pi --lib
node --test crates/agent_pi/tests/*.test.mjs crates/agent_acp/tests/*.test.mjs
cargo test -p dolina --features ui-test --lib -- --test-threads=3
```

以上为最初的应用验收记录。四个引擎现在都通过[统一脚本](#search-acceptance)启动带 ignore 标记的 real_search_environment。脚本创建隔离 HOME、临时配置和会话，并核对每个实际请求。不要单独以 Rust 采集测试的退出状态判断注入或采纳是否通过。

**最终判定**　Codex、Claude Code 的应用级四轮真实模型验收通过。OpenCode 动态发送已接入，真实模型稳定性验收未通过。工作区直接构建的版本在 qoder/dfmodel 第三轮发布了 candidate，模型却返回旧版本的 not_found。另一条已配置的 trae-cn/DeepSeek-V4-Flash 路由首轮返回 HTTP 429，等待 60 秒后停止本次验证。没有据此推断该模型的能力。动态信息仅作为搜索建议，不能用作授权、执行保证或修改用户会话的依据。

中途隔离编辑模块的验证接口变更导致应用无法编译，曾用临时副本继续诊断。最终在[两处调用点](../crates/dolina/src/workspace/delivery.rs)使用已有的 Verdict::passed() 取得已通过验证的补丁。工作区直接构建与回归均已恢复。没有修改隔离验证规则。

<a id="opencode-model-comparison"></a>

## 6. OpenCode 更换真实模型对照

2026-12-14，macOS arm64。使用同一个 Dolina 测试程序、OpenCode 插件和已配置的 Magpie 网关，每个模型单独建立临时 HOME 与原生会话。四轮合成问题和工具变化与第 5 节一致。通过仅绑定回环地址的临时转发程序，在真实调用时比对发往 Magpie 的请求与返回的流式正文。正常轮次原样转发请求体，没有用模拟答案。只核对快照枚举和短版本号，不记录凭证或完整请求。

| Magpie 路由 | 三个工具字段均正确 | 再要求版本号完全一致 | 差异 |
| --- | --- | --- | --- |
| GLM-5.4（qoder/gmodel_latest） | 4/4 | 4/4 | 本次均匹配 |
| Qwen4-Max（qoder/qmodel_latest） | 4/4 | 3/4 | 第三轮请求版本 7fee9f8a，回答 25739751。工具字段正确 |
| DeepSeek-Flash（qoder/dfmodel，第一组） | 3/4 | 3/4 | 第四轮请求版本 95fae587，rg 为 not_found，回答沿用第三轮 46ea826a 和 candidate |

三组共 12 个主请求都只含一份当前系统段，用户正文未注入。第三轮新增候选，第四轮删除后恢复原会话。原有 real_search_environment 断言会检查版本号长度以及是否发生变化，无法发现模型编造了另一个新版本号。上表使用实际发出值逐字段比较。每个模型仅有小样本，不宜把通过率当作长期可靠性排名。

取 DeepSeek-Flash 第一组失败的第四轮请求，保留消息内容，仅把模型改为 Qwen4-Max 重新提交，仍然复述了上一轮的版本和状态。单独换模型没有消除这份请求上的错误。

DeepSeek-Flash 第二组使用全新隔离会话，四轮的工具和版本均匹配。因此两组共 7/8 完全匹配，四组 16 个主请求发往网关时都符合预期。另取第二组第四轮的正确请求做三个独立对照，均为仅在测试中重放合成请求体，不改变用户历史。

| 单次重放改动 | 模型回读 |
| --- | --- |
| 只保留原系统消息和最后一个用户问题 | 当前版本 0edaaaf4，not_found，正确 |
| 保留对话历史，将环境段从开头系统消息拆出，放到最后一个用户问题之前的独立 system 消息 | 旧版本 4a6588a7，candidate，错误 |
| 原消息保持不变，仅改用 Magpie 的 auto/glm-5.3-flash 路由 | 当前版本 0edaaaf4，not_found，正确 |

**判断**　错误出现时，Dolina 经 OpenCode 发往 Magpie 的请求已经包含正确的新值，过期内容出现在网关返回的正文里。本次没有观察到应用漏发或重复注入。模型及路由对带历史的输入反应有差异，无法仅靠这个观测点拆分网关处理、上游会话复用与模型生成各自的作用。对照没有支持将系统段移到末尾的改动。保留当前注入位置，后续分别验收请求值和模型采纳情况，执行仍以工具实际返回为准。

<a id="opencode-acceptance"></a>

## 7. OpenCode 分开验收与复跑

保留现有插件和注入位置。使用[验收脚本](../dev/verify-opencode-search.mjs)和[判定逻辑](../dev/search-acceptance.mjs)分别记录两项结果。Rust 测试负责提交问题、变更样本、恢复会话并采集应用内的回答。它还会检查用户原文、原生会话标识、单轮回复数量和未调用工具。单独的 Rust 测试结果不能替代请求核对。

- **注入正确性**看 OpenCode 发出的每轮 HTTP 请求。按问题和工具列表定位四轮主请求，验证每轮只有一份系统快照，用户正文和自动标题请求中均无注入。rg 依次为 not_found、not_found、candidate、not_found，git 和 grep 始终为 candidate。第二轮沿用首轮版本，变更和重启后使用新版本。默认本机服务固定回复 OK，不需要模型复述任何状态。
- **模型采纳情况**只在显式指定真实模型时评估。逐轮将应用收到的 JSON 与该轮实际发出的快照对比。checked 为已核对轮数，fields 为三个工具状态全部相符的轮数，exact 还要求版本号逐字相同且无多余字段。mismatch 列出不一致字段。格式错误、回答 ABSENT 或复述旧值均记录为不匹配，继续下一轮。模型答错不会改变注入结果。此项衡量按要求回读状态的表现，不代表实际选择搜索工具的成功率。

在仓库根目录运行。以下应用级命令已在 macOS 上验证，需要 Node、Cargo、OpenCode 及含 git、grep 且无 rg 的系统命令目录。脚本自动构建测试程序，创建独立 HOME、数据目录和会话，等 31 秒让未发现的缓存到期。真实模式使用本机 OpenCode 配置里的 Magpie 回环网关。仅测试进程获得临时凭证，报告不保存原始请求、完整回答或密钥。

```sh
# 判定规则回归，无需 CLI 或模型
node --test dev/opencode-search.test.mjs crates/agent_acp/tests/runtime-search.test.mjs

# 真实 OpenCode + 本机固定回复，单独验收注入
node dev/verify-opencode-search.mjs

# 真实 OpenCode + 真实模型，另报采纳情况
node dev/verify-opencode-search.mjs --model qoder/gmodel_latest
node dev/verify-opencode-search.mjs --model qoder/dfmodel
```

标准输出为 JSON。退出码 0 表示所选检查通过，默认模式下 adoption 为 not-run。1 表示注入错误。2 表示测试未完成或证据不足，网关错误会记录在 httpErrors 中。3 表示注入通过、真实模型未完全匹配。只验收注入时运行默认命令，避免将模型波动计入应用回归。

**2026-12-14 分项复测**　使用上面的同一套四轮场景。两次真实调用都通过本机 Magpie，未改动用户配置或现有会话。

| 验收来源 | 请求注入 | 工具字段匹配 | 含版本号完全匹配 | 退出码 |
| --- | --- | --- | --- | --- |
| 真实 OpenCode，本机固定回复 | 4/4 | 未评估 | 未评估 | 0 |
| 真实 OpenCode，DeepSeek-Flash | 4/4 | 4/4 | 3/4，恢复后第四轮版本号不符 | 3 |
| 真实 OpenCode，GLM-5.4 | 4/4 | 4/4 | 4/4 | 0 |

<a id="search-acceptance"></a>

## 8. 四个引擎共用的分项验收

[统一入口](../dev/verify-search.mjs)使用真实 Dolina 会话和所选 CLI。[协议适配](../dev/search-protocols.mjs)仅用于隔离测试。四个引擎均沿用原来的注入渠道，没有为测试向用户问题添加工具值或版本号。

| 引擎 | 对照的请求内容 | 还需精确匹配的字段 |
| --- | --- | --- |
| Pi | Chat Completions 单次 system 段内的嵌套 tools 对象 | 本地目标、操作系统、Shell 和实际出现的原生搜索标志 |
| Codex | Responses input 中的 developer 消息 | mode，本测试为 accept_edits |
| Claude Code | Messages 中标有 UserPromptSubmit hook additional context 的 system 消息 | mode，本测试为 ask |
| OpenCode | Chat Completions 主请求的临时 system 段 | 实际发出的八位十六进制 revision |

**注入**　只比较发出的请求与夹具。四轮依次为首次无 rg、同进程未变化、创建空候选文件并等缓存过期、删除候选文件并恢复原生会话。Pi、OpenCode 每个主请求只有当前段。Codex 和 Claude Code 保留原生历史，四轮分别应有 1、1、2、3 份记录。逐份检查历史顺序，取最后一份作为本轮的核对依据。用户消息不能含注入段。离线服务一律回答 OK，结果中 adoption 为 not-run。

**采纳**　指定模型后，转发同一份请求体至本机 Magpie，并将应用中收到的回答与本轮实际发送值逐字段比较。fields 只统计 rg、grep、git 都答对的轮次，exact 同时要求表中的额外字段匹配，且没有多余字段。Pi 在解析后将嵌套工具字段展开进行比较。模型输出缺失、格式错误或沿用旧答案不会使合法注入变成错误。缺少有效请求时不会给模型判通过。此项验证回读表现，实际工具执行仍以执行端反馈为准。

在仓库根目录按需运行。需要 Node、Cargo、对应 CLI，以及第 7 节的系统命令环境。四个引擎均已在 macOS 上试验。以下命令同一时间只启动一个验收实例。旧版 OpenCode 脚本继续可用。

```sh
# 离线检查判定逻辑
node --test dev/*search*.test.mjs

# 真实 CLI + 本机固定回复，不调用真实模型
for engine in pi codex claude opencode; do
  node dev/verify-search.mjs "$engine"
done

# 真实 CLI + 真实模型，模型参数为 Magpie 路由 ID
node dev/verify-search.mjs pi --model qoder/dfmodel
node dev/verify-search.mjs codex --model qoder/dfmodel
node dev/verify-search.mjs claude --model qoder/dfmodel
node dev/verify-search.mjs opencode --model qoder/gmodel_latest
```

脚本从本机 OpenCode 的 Magpie 配置读取回环网关地址和密钥，未配置时查找 Pi 的 Magpie 配置。CLI 只收到临时回环服务的随机凭证，真实凭证只在转发端使用。没有指定模型时不读取网关配置。报告使用第 7 节的退出码和 JSON 字段。输出只保留经过校验的快照及差异字段名，不保存完整请求或原始模型回复。

### 本次验收记录

2026-12-14，macOS arm64，三组真实调用均使用 Magpie 的 qoder/dfmodel。每组四轮，模型只需复述状态，不调用工具。表中回复结果只衡量本次回读，不推断模型在真实搜索任务中一定会选择哪种工具。

| 引擎 | 本机固定回复时的注入 | 真实模型请求中的注入 | 回答中三个工具字段均匹配 | 全部字段匹配 |
| --- | --- | --- | --- | --- |
| Pi 修复后 | 4/4 | 4/4 | 3/4 | 3/4，恢复后第四轮 rg 不匹配 |
| Codex | 4/4 | 4/4 | 4/4 | 4/4 |
| Claude Code | 4/4 | 4/4 | 3/4 | 3/4，第二轮未得到匹配的工具字段和权限模式 |

**Pi 的漏发**　修复前有一次真实请求在第三轮缺少环境段，按注入失败记录，当轮不评价模型。缓存过期以后，第一次读取会触发后台查询，立即重读仍可能得不到结果。[扩展](../crates/agent_pi/assets/dolina-extension.ts)现在仅在首次返回零有效期时等待 10 毫秒再重读，保留原有 80 毫秒总时限、最多两次读取和失效保护。没有重试用户命令或模型请求。[针对延迟和失效的测试](../crates/agent_pi/tests/runtime-search.test.mjs)覆盖了此次修复。极慢的文件查询仍可能超时，此时宁可省略提示也不沿用旧值。
