# 受管执行与协作验收

2026-12-12 · [设计取舍](orca-t3.md) · [工作流规则](flow-runtime.md) · [Rust 核心](../../crates/agent_orchestration/README.md) · [脱敏验收数据](managed-evidence.json)

这一版可以在独立调度库中创建角色和团队，运行流程，处理成员问题，比较同题方案，交接指定结果。所有操作都由可信宿主发起。这里的角色、引擎进程和运行记录各有独立身份。UI、桌面会话和后台服务尚未接入。

## 用同一个例子区分分工和择优

| 用户意图 | 宿主入口 | 决策与交付 |
|---|---|---|
| 两位专家分别审查需求和测试 | `start_flow` | 两项必做。报告保留各自的证据和缺口 |
| 需要时从专家目录找人 | `delegate` | 模型可选零项。选定一批时必须同时满足授权、引擎名额与资源限制 |
| 两位专家各自提出退款重试策略，我来选 | `start_comparison` | 同一题目、输入和基线。至少两份合格答案才进入待选择态。先完成没有额外权重 |
| 换一位专家继续核验我选中的策略 | `handoff` 和 `handoff_inputs` | 优先保留本次问题、目标和约束，只从获准结果取指定字段。目标任务单独授权 |

### 同题多方案

[示例](../../crates/agent_orchestration/examples/compare_review.rs)在临时 Git 仓库创建基线和两个独立的 detached worktree。两个模拟成员并发返回 JSON，宿主只在各自副本写入固定的 `policy.json`，核对基线、差异、重试次数和总等待上限。Pi 候选是两次、每次 250 毫秒。Codex 候选是三次、每次 150 毫秒。两者都通过约束，不预选。示例退出时清理临时仓库，不会合并或写回用户项目。

```sh
cargo run --offline --locked -p agent_orchestration --example compare_review
cargo run --offline --locked -p agent_orchestration --example compare_review -- --choose-pi
cargo run --offline --locked -p agent_orchestration --example compare_review -- --choose-codex
```

每条命令独立运行。三种情形均核对了数据库重开后的决定。示例中的候选数据和用户选择可复现，未调用在线模型。它不证明能自动创建、清理或合并任意用户项目的工作树。

[对照接口](../../crates/agent_orchestration/src/comparison.rs)当前接收静态 `Bundle` 的独立 `input_only` 任务。要求相同任务指令、相同输入键列表和非空 `baseline`。宿主需要自行取得可信基线，纳入这次要求保留的本地变更。只有提交号无法代表脏工作目录。

- 用 `compare` 检查候选。待选择期间，父收件箱和交接接口不会提供候选正文。可信宿主仍能展示对照。
- 用 `choose` 绑定确切的报告版本和尝试。相同选择重放只确认已有决定，两个窗口不能选出两个胜者。选择后父收件箱仍列出各成员状态，只展示选中答案的正文。该专用运行已经定案，不能再重试改选。
- 不选可保留待定，或停止该组。停止后不再允许选择，未选正文仍受限。若成功结果不足两项或整组判定失败，报告只交付状态和缺口。
- 普通 `start` 的报告按原有规则交付全部成功项。事后用 `compare` 查阅适用的普通报告，无法撤回先前已经交付的内容。需要选择前保护正文时务必使用 `start_comparison`。

## 成员进展、审批和收件箱

[待处理清单](../../crates/agent_orchestration/src/attention.rs)按项目、会话、阶段和父回合隔离。宿主可用 `attention` 读取当前清单，也可在独立后台线程用 `wait_for_attention` 对比上次清单并限时等待。后者短轮询 SQLite，等待时不持有事务。不会占用模型名额，不自动发消息或启动计费回合。

| 类型 | 用户或宿主能做什么 |
|---|---|
| `Question` | 正在运行的成员需要澄清。按票据和问题标识回复。答复不得代替操作审批 |
| `Awaiting` | 开始下一项工作前需要批准或输入。到期、拒绝和重试分别处理。等待时不占执行名额 |
| `Uncertain` | 核查失联的执行，保留名额和资源，禁止自动重发 |
| `Seal` | 基础任务已经结束，可追加获批模板或关闭选择窗口 |
| `Choose` | 比较同题候选，推迟决定或明确选一份 |
| `Delivery` | 按版本查收。接收方可靠保存后再 `acknowledge`，重复确认返回 false，跳过版本会拒绝 |

[成员通信](../../crates/agent_orchestration/src/progress.rs)区分无需处理的 `report_progress` 和等回复的 `ask_member_question`。进度最多 512 字节，问题与回答各最多 4096 字节。正文仅保存在本地数据库，由宿主在该尝试运行期间查询。成员提问不会释放已启动进程的名额。回复通过 `answer_member_question` 记录，原尝试可用 `member_reply` 取回。重开保留问题，旧尝试、其他成员、停止或撤权后的访问均被拒绝。模型对话中出现一段看似提问的文字，不会自动调用这些接口。

## 共享资源与上下文交接

[资源池](../../crates/agent_orchestration/src/pools.rs)由宿主分配。假设两个项目共用同一份调度数据库和一台设备，下面的设置会让 `check-tests` 同时申请设备和构建名额。

```rust
db.set_pool_limit("test-device", 1)?;
db.set_pool_limit("builder", 2)?;
ctx.pools.insert("check-tests".into(), ["test-device".into(), "builder".into()].into());
```

在启动前设置，领取和最终放行时重验。资源和执行名额一次性取得。相同资源按就绪顺序排队，容量降为 0 时暂停新任务。前方任务在等另一资源时也保留队列优先级，可能造成队头阻塞。用 `waiting_resources` 只能查本次任务在等哪些资源。开始新一轮重新排队。等待审批不占资源。已派发、停止中和失联的尝试都保留资源，直至确认退出。队列需要宿主持续推进，就绪项不能靠数据库自行运行。[普通会话租约](signed-execution.md)共用同库的总名额与引擎名额。具名资源池、其他数据库和实际桌面驱动仍需单独接入。

[交接接口](../../crates/agent_orchestration/src/handoff.rs)用 `HandoffPlan` 指定报告版本、目标任务、问题、目标、约束和字段来源。每条来源同时绑定成功尝试与宿主许可的 `Transfer`。以紧凑 JSON 的 UTF-8 字节数计算输入预算。必选内容超额时拒绝，其他字段按声明顺序尝试加入，省略项留在宿主清单。交接引用不携带成员回复原文。使用前再读源记录并核对撤权、版本与选择。目标仍需自己的 `Grant` 和执行器能力。已经取出的明文无法追回，宿主应紧邻发送重新核对，不能缓存后跨回合复用。

## 真实模型验收

[受管示例](../../crates/agent_orchestration/examples/managed_review.rs)使用[退款审查定义](flow-review.json)、临时 SQLite、隔离 CLI 目录和合成材料。两种引擎都通过已配置的本机网关使用 `workbuddy/deepseek-v4.1-flash`。Pi 使用 RPC，Codex 使用 App Server。中继将真实模型的完整文本转成 Codex 接收的 Responses 事件。本次覆盖两种 CLI 和同一个模型，未测试两个独立服务商，也未使用现有用户会话。

| 场景 | 观测结果 |
|---|---|
| 多轮与中断 | 共 5 次真实请求。Pi 与 Codex 并行领取两份审查，从首批启动计时分别在 3567 和 5482 毫秒完成。Pi 生成第一份建议时，收到首段正文后请求原生中断。确认退出，重开数据库，没有自动重发。只重试建议任务，重新确认后完成初稿和定稿 |
| 结果归因 | 只有补丁材料含 `P-2ccf3bd2`，只有测试材料含 `T-7fa92ded`。定稿包含两份随机编号和幂等性说明。三次审批意见由测试脚本提供。关闭追加窗口后只产生一份最终报告，重复确认无效果 |
| 运行中撤权 | 另发 1 次真实 Pi 请求。首段正文抵达时由第二条 SQLite 连接撤销父回合。退出前名额仍在，确认后释放。重开后整组取消，收件箱与待处理清单均为空 |
| 模拟对照 | 同一受管示例用真实 CLI 和本地模拟回复分别跑过正常执行、中断后重试、运行中撤权。后续新增原生标识落库和转发前复核后，也重跑了这三条模拟路径 |

时长是本地任务完成时间，没有测量上游推理重叠区间。每个真实场景只取一组样本，不能推断长期成功率。测试在 Pi 首个文本增量后保留约 350 毫秒的干预窗口。中断后重新派发一个新尝试，已完成的审查分支不重跑。实验没有强杀服务商、核实计费停止、原地续写半截输出或接管崩溃后仍存活的进程。

### 发出请求前后分别检查什么

```mermaid
flowchart LR
    Q[领取任务并占位] --> A{最终复核}
    A -->|拒绝且证实未发送| X[释放预留]
    A -->|通过| B[绑定受控执行]
    B --> C[保存原生回合标识]
    C --> D{复核停止状态和能力}
    D -->|允许一次| E[中继向模型转发]
    D -->|撤权或到期| F[发中断并核对]
    E --> G[检查终态与进程退出]
    F --> G
    G -->|证据完整| H[落库并释放资源]
    G -->|不确定| U[保留名额等待核查]
```

[监督器](../../crates/agent_orchestration/src/managed.rs)通过 `admit` 一次性复核请求摘要、角色授权、路由、审批原文、期限与任务状态。只有持有未发送请求、能确认请求从未交给执行器的宿主才能调用 `discard_unsent`。原生标识用于核对，Pi 的请求标识必须连同连接身份使用。宿主发送停止请求后，仍需中断编号、回执、原生终态和已退出的证据。缺失时保持待核对。受管路径使用 `supervise`，普通 `run_batch` 和直接 `bind` 的调用方仍须自行负责授权与进程管理。

[受控中继](../../crates/agent_orchestration/examples/managed/relay.py)的 `--live` 入口只接受本例退款任务，校验单次令牌和完整任务提示，重新构造发给模型的文本。独立的 `--queue-live` 入口仅允许[签名后的固定合成队列任务](signed-execution.md)。通用[项目材料模式](project-runtime.md)只走本机模拟回复，禁止与真实网关模式混用。CLI 自带的环境说明、工具描述和请求头不会转交上游。关闭工具开关后仍可能看到 CLI 声明内部工具，或尝试再次请求，因此中继只允许文本结果和单次转发。验收使用 macOS 临时进程限制，不能据此宣称所有操作系统、任意 CLI 或生产项目都已严格隔离。停止与网络发送不可能共享一个本地原子事务，已离开本机的数据不能撤回。

### 复现

在独立 worktree 根目录执行。受管示例依赖 macOS、Python 3、Pi、Codex 和已缓存的 Rust 依赖。以下三条只走本地模拟回复。

```sh
cargo run --offline --locked -p agent_orchestration --example managed_review
cargo run --offline --locked -p agent_orchestration --example managed_review -- --interrupt
cargo run --offline --locked -p agent_orchestration --example managed_review -- --revoke
```

下面两条使用本机已有配置，依次发起最多 5 次和 1 次真实模型请求，可能计费。Cargo 的离线开关只约束构建工具。

```sh
cargo run --offline --locked -p agent_orchestration --example managed_review -- --live --interrupt
cargo run --offline --locked -p agent_orchestration --example managed_review -- --live --revoke
```
