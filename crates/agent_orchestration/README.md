# Peregrine 多智能体调度核心

独立 Rust 库。通过 [0.1 角色和流程定义](../../docs/multi-agent/agent-spec.md)描述基础任务，通过 [0.2 运行规则](../../docs/multi-agent/flow-runtime.md)描述受控分支、转交、审批、重复和追加。两个版本号指交换格式与规则，当前 crate 版本仍为 0.1.0。桌面应用的智能体委派和普通会话都已接入运行记录、会话租约、按项目公平轮转和结果收件箱。

[编排方式与产品入口](../../docs/multi-agent/orchestration.md) · [完整 JSON 示例](../../docs/multi-agent/flow-review.json) · [可运行的离线示例](examples/flow_review.rs) · [调研记录](../../docs/multi-agent/README.md)

[Orca 与 T3 Code 对照](../../docs/multi-agent/orca-t3.md) · [受管执行、验证范围与复现命令](../../docs/multi-agent/managed-runtime.md)

[会话交接、账户签名与项目检查](../../docs/multi-agent/host-runtime.md) · [本机验收数据](../../docs/multi-agent/host-evidence.json)

## 已经能做的事

- [三引擎联调](../../docs/multi-agent/three-engine-runtime.md)让 Claude Code、Codex 与 Pi 同时请求本机模拟服务，验证单分支恢复和整组停止。[可加载定义](../../docs/multi-agent/three-engine-review.json)给三位成员分配不同的输入。
- [预算账本](src/budget.rs)按父回合、子任务尝试预留费用。预算任务必须交给能落实单次上限的 `supervise` 执行器。未核实的费用保留到逐笔结算。当前真实付费桥接不能提供该上限。
- [整组停止](src/group_stop.rs)返回待核对的尝试和引擎。拒绝中断时继续占用名额，确认退出再释放。宿主可以限时回收持有句柄的本地子进程。

- [公平调度](src/fairness.rs)在多个窗口间按父回合及工作流两层分配名额。登记的父会话恢复请求参与轮转。队列可重开，等待优先权最长保留 15 秒，可续期。详见[调用方式与验收](../../docs/multi-agent/fair-scheduling.md)。

- [父会话回传](src/parent_report.rs)按授权挑选已成功的成员结果，限制整份报告字节数。一个窗口获得发送权后，其他窗口只能核对。恢复支持比对 Pi 原生历史，签收与推进收件游标在同一事务内完成。

- [项目审批](src/authority.rs)按项目登记 Ed25519 公钥，本机签名使用 `pin_local_approver` 从同一对象取得项目、账户和密钥，分别验证派发、沙箱检查和补丁交付。撤销时同时撤回相应任务和后继，保留审批审计记录。
- [宿主运行记录](src/host_runs.rs)让桌面应用把自己的运行正文和租约变化放在同一个事务里保存。每条记录绑定一个所有者，按项目列出，清理时跳过仍持有租约的运行。同一文件里的结果收件箱按版本记录每份结果，重复提交相同文本不新增版本，新结果会把还没送出的旧版本标为已替换。宿主交付前标为可能已发送，消息被接受后确认送达，确定没发出时退回。
- [普通会话排队](src/host_queue.rs)让宿主把自己的会话也放进同一套轮转。`prepare_session` 登记一个不占名额的第 0 代暂停租约，`enqueue_resume` 排队并续期，`session_can_start` 只读判断是否轮到，`resume_session` 领取名额，空闲或重开后用 `forget_session` 连同排队项一起删除。`stage_leases` 按阶段列出重启后要核对的租约。
- [普通会话租约](src/session_capacity.rs)与子任务共享同库的总名额和引擎名额。重开后核对租约，确认暂停才能释放占用，重新准入会拒绝旧代次回调。详见[真实模型复测与宿主接入](../../docs/multi-agent/signed-execution.md)。
- [项目执行](src/project.rs)按任务限定提交版文件，核对源文件、授权和去向。[候选工作副本](src/candidate_space.rs)只组合经授权的结构化建议。审查后交付补丁，源仓库不写回。详见[调用顺序、恢复与边界](../../docs/multi-agent/project-runtime.md)。

- [受管执行](src/managed.rs)以 `supervise` 消费一次认领，`admit` 固定当前请求与执行引用，原生回合确认后再向中继放行一次。需要可中断的进程时使用此路径。普通 `run_batch` 仍由回调自己负责授权、截止与中断。
- [协作](src/progress.rs)和[待处理清单](src/attention.rs)区分普通进度、成员提问、审批、待核查、待选方案、结束追加及待收报告。短等待不占用模型。按版本明确确认后推进游标。
- [同题择优](src/comparison.rs)在 `start_comparison` 下等用户选择，只有选中正文进入父收件箱。[字段交接](src/handoff.rs)按字节预算保留必要约束，重新读取时检查来源与撤权。[资源池](src/pools.rs)为多个运行共用的设备等资源排队。

- [定义](src/definition.rs)和[项目版本库](src/catalog.rs)支持创建、校验、导入、列出和读取角色、团队与工作流。相同标识和修订只接受相同内容。更新时发布新修订，旧流程仍保留原始定义。导入失败会回滚整套变更。
- [权限预检](src/policy.rs)核对角色修订、明确的模型路由、工具集合、实际隔离范围和授权材料。未知边界、额外工具或缺失材料会阻止派发。执行者只收到本任务允许的字段。依赖顺序不会自动给下游开放上游结果。
- [调度器](src/scheduler.rs)支持依赖图、计划顺序、团队并发上限、每种引擎上限、超时和两种汇合规则。数据库默认允许两个受管执行同时进行，宿主可通过 `set_limits` 修改。多个连接在同一数据库争抢名额时，认领、占位和写入尝试在同一个写事务内完成。
- [规则校验](src/flow.rs)和[执行控制](src/control.rs)支持按直接前置的标量结果决定分支、按明确授权转交字段、等待一次性人工答复、在上限内重复单个节点，以及选择预审的可选模板。未选、无法判断、拒绝、过期和耗尽分别记录。
- [执行批次](src/batch.rs)在事务外并发运行宿主提供的执行函数。先完成的成员先保存，汇总按定义顺序排列。执行器异常退出且无法确认结果时保留名额等待核对。
- [协议处理](src/stream.rs)对接 Codex App Server、Pi RPC 和 Claude Code stream-json 的无工具回合事件。核对连接、线程、回合或请求身份、终态和停止回执。半截输出不写入成功结果。当前 Claude 受管任务只支持 `input_only`。
- [持久化](src/store.rs)保留版本化的本地收件箱和尝试记录。重复提交相同意图可找回原运行。另一父回合无权用相同运行号查阅或提交结果。恢复时核对输入与原授权的摘要。仅重试选中的未成功任务，不需要重新提供已完成成员的私有材料。

## 宿主如何使用

1. 同一并发上限下的所有窗口和项目，通过 `Store::open` 打开同一份宿主私有 SQLite 文件。项目隔离由宿主提供的 `Owner.project` 和项目授权控制。分库会分别计算名额。见[跨项目复测](tests/shared_host.rs)。用 `Bundle::parse` 导入，核对定义和要开放的版本后调用 `publish`。导入本身不触发执行。通过 `bundle` 加载指定版本。
2. 从可信连接取得 `Owner` 中的项目、会话、阶段和回合身份。宿主为每位允许的成员提供独立 `Grant` 和当前 `Capabilities`。模型输入里不得接受这些对象，也不能把 CLI 自称只读作为隔离证据。实际限制由执行器落实。
3. 必做流程调用 `start`，多窗口时使用 `claim_queued` 登记并领取，也可以先给各组 `enqueue` 再用 `claim`。单独调用 `claim` 遵守已登记的顺序，不主动登记或续期。也可用 `run_batch` 在工作线程内执行一批，完成后再推进后继。每次调用只认领当前批次。调用方使用毫秒时间戳定期 `tick`，处理超时和停止。
4. 可选协作使用独立的授权目录。模型只能从中选择无依赖任务的标识，宿主调用 `delegate`，原子地获得全批请求，容量不足时不创建部分任务。第一版保守地限制每个父回合一批自主委派，重复同一意图只返回原运行号。一个已指定的工作流不能通过这条可选路径删掉必做步骤。宿主必须把两份目录分开。
5. 异步执行时，将 `Dispatch` 交给受信执行器，启动前核对当前权限和截止时间。用 `bind` 存储原生追踪引用。为每次尝试单独建立 `Stream`。退出确认后通过 `complete` 提交终态。失联时提交 `Unknown` 并保留名额，按原始凭据核对后再用同一个 `Ticket` 补齐结果。禁止依据超时、命令回执或本地进程消失就重新派发。
6. `stop` 记录单任务或整组停止意图。`revoke_turn` 同时关闭该父回合的新请求、撤回收件箱读取、返回仍待停止的票据。宿主负责向实际进程发送中断。调度库无法撤回已经离开进程的数据。受信宿主可通过 `snapshot` 核查历史，这个接口不能直接作为模型工具。
7. 通过 `runs` 和 `snapshot` 找到待核对任务。已确认失败、中断或单项超时的任务可以由宿主明确调用 `retry`。重试保留历史版本，旧尝试的迟到输出不能覆盖新结果。用 `inbox` 按版本增量读取。全部成功、部分成功和失败报告表示执行状态。业务结论要另行判断。

### 带规则的流程

使用 `Flow::parse`、`publish_flow`、`flow` 和 `start_flow` 处理完整定义。项目内同一工作流修订只能对应一种格式。注册后不能绕过规则改走 `start` 或 `delegate`。宿主可提交未发布草稿，已发布的角色和团队修订仍须逐一相符。

每次认领前提供当前 `Context`。除静态输入和角色授权外，`transfers` 逐条批准来源字段和目标输入。读取 `snapshot` 中处于 `Awaiting` 的请求，用 `decide` 答复。提供文字时，派发前还须按请求 ID 在 `answers` 中提供同一份原文。通过 `append` 选中已列出的模板。若仍有未选模板且无需继续选择，调用 `seal` 结束追加。最终用 `inbox` 收取结果。完整调用顺序和撤权规则见[宿主接入说明](../../docs/multi-agent/flow-runtime.md)。

## 复现

完整入口使用独立 Python 环境中的 `jsonschema` 4.x。默认及整组停止示例都只请求本机模拟服务。

```sh
python3 -I -B docs/multi-agent/lab/check_orchestration.py
cargo run --offline --locked -p agent_orchestration --example claude_review
cargo run --offline --locked -p agent_orchestration --example claude_review -- --stop-group
```

[单槽双窗口示例](examples/fair_queue.rs)使用两条本地数据库连接和模拟执行器，两组每轮都由同一窗口先轮询。

```sh
cargo run --offline --locked -p agent_orchestration --example fair_queue
```

在当前 worktree 根目录可直接运行[退款审查演示](examples/flow_review.rs)。模型、人工意见和时钟均由示例脚本模拟，调度、审批检查、并发执行和收件箱使用实际代码。

```sh
cargo run --offline --locked -p agent_orchestration --example flow_review
cargo run --offline --locked -p agent_orchestration --example flow_review -- --pass
cargo run --offline --locked -p agent_orchestration --example flow_review -- --reject
cargo run --offline --locked -p agent_orchestration --example flow_review -- --limit
```

下面列出测试与静态检查命令。离线构建需要已缓存的依赖。第三条额外需要本机的 Codex、Pi 和 Python 3。双引擎联调使用临时目录和回环服务，不读取模型凭据。

```sh
cargo test --offline --locked -p agent_orchestration
cargo clippy --offline --locked -p agent_orchestration --all-targets -- -D warnings
cargo test --offline --locked -p agent_orchestration --test cli -- --ignored
```

[隔离审查示例](examples/pi_review.rs)加载[已核对的两人流程](../../docs/multi-agent/generated-review.json)，把两项作为可选任务，选择其中的需求审查。示例验证只有需求与补丁进入 Pi 请求，另一位的测试材料被排除。收尾时关闭再打开数据库，校验收件箱中的随机证据号。默认使用模拟回复。依赖 macOS、Python 3、Pi 和[实验中继](../../docs/multi-agent/lab/pi_gate.py)。

```sh
cargo run --offline --locked -p agent_orchestration --example pi_review
```

下条命令会用已配置的 Pi 本地网关发起一次真实模型请求，可能计费。Cargo 的 `--offline` 只限制构建工具联网。示例只接受固定合成材料，使用临时目录和一次性凭据。

```sh
cargo run --offline --locked -p agent_orchestration --example pi_review -- --live
```

### 受管执行和同题择优

```sh
cargo run --offline --locked -p agent_orchestration --example managed_review -- --interrupt
cargo run --offline --locked -p agent_orchestration --example managed_review -- --revoke
cargo run --offline --locked -p agent_orchestration --example compare_review
```

前两条使用真实 CLI 和本地模拟端点，第三条用临时 Git 仓库与模拟成员。真实网关模式及其请求次数见[验收说明](../../docs/multi-agent/managed-runtime.md)。

### 项目材料与组合测试

[双引擎示例](examples/project_review.rs)在临时仓库中验证两路并行、组合测试、补丁预检、重开与回收。需要本机 macOS、Git、Python 3、Pi 和 Codex。默认使用模拟模型与脚本审批，临时密钥实际签名。默认路径另用 [macOS 账户签名](src/local_signer.rs) 批准一次[只读 Python 检查](src/sandbox_checks.rs)。示例不接受用户项目路径。固定合成任务的真实网关验收及费用说明见[复测记录](../../docs/multi-agent/signed-execution.md)。

```sh
cargo run --offline --locked -p agent_orchestration --example project_review
python3 -I -B crates/agent_orchestration/examples/managed/test_relay.py
```

### 单名额交接与原生续聊

可选的 `driver-session` 功能引入既有驱动依赖。[驱动示例](examples/driver_session.rs)启动真实 Pi CLI 和回环模拟模型。父会话在退出确认后交出唯一名额，子任务结束后校验历史摘要并恢复原会话。另有一次故意断流，确认状态不明时不释放名额。临时数据库和会话目录随示例销毁。

```sh
cargo run --offline --locked -p agent_orchestration --features driver-session --example driver_session
cargo test --offline --locked -p agent_orchestration --all-features -- --include-ignored
cargo clippy --offline --locked -p agent_orchestration --all-features --all-targets --no-deps -- -D warnings
```

### 父子联合验收

[联合示例](examples/parent_review.rs)以真实 Pi 父会话调度两项工作，并在签收前故意退出发送进程。下列命令都使用本机模拟模型。固定合成场景的真实网关入口及请求数见[完整验收记录](../../docs/multi-agent/parent-delivery.md)。

```sh
cargo run --offline --locked -p agent_orchestration --features driver-session --example parent_review
cargo run --offline --locked -p agent_orchestration --features driver-session --example parent_review -- --gateway-fake
python3 -I -B crates/agent_orchestration/examples/driver_session/test_gateway.py
```

## 2026-12-12 本机验收

默认测试通过 253 项。开启驱动并运行全部用例后共 263 项 Rust 测试通过，含 261 项离线测试和 2 项使用真实 CLI 的本地模拟联调。另有 2 项示例预检和 13 项 Python 网关和中继测试通过。真实模型调用和演示程序另计。

| 方式 | 实测结果 |
|---|---|
| 离线 Rust | 67 项单元、23 项公平调度、15 项费用、14 项 Claude、6 项整组停止、29 项项目派发与组合、13 项父回传、11 项普通会话、18 项基础运行、11 项流程、7 项流程并发、9 项放行、6 项待处理、8 项择优、6 项交接、5 项监督、5 项资源及 6 项成员通信测试通过。本包 Clippy 严格检查与格式检查通过。启用驱动时依赖自身仍有[三处已有告警](../../docs/multi-agent/host-runtime.md) |
| 真实 CLI 与模拟模型 | 2 项联调通过。基础流程并行回传。0.2 流程另验证两路结果按字段转交、独立复核、两轮模拟审批和重开数据库后继续，最终只交付一次 |
| 真实父子联合执行 | [本轮数据](../../docs/multi-agent/parent-evidence.json)记录四次真实请求。两位成员等待模型首段正文重叠 278 毫秒，父会话恢复后返回 5、5、10。另一进程确认收件，没有重发 |
| 真实双引擎修改建议 | [验收数据](../../docs/multi-agent/project-evidence.json)记录首轮建议未通过检查。调整格式指令后，两路等待首段正文重叠 467 毫秒，产生一份通过预检的补丁。两轮共 4 次真实请求，审批人为模拟身份 |
| 早期单项真实模型实验 | Pi 的 `workbuddy/deepseek-v4.1-flash` 路由通过临时中继受理并转发一次。回复指出重试时重新生成 UUID 违反复用幂等键的要求，存在重复退款风险。重新打开数据库仍能核对证据号 `R-953f6ded64c0` |
| 故障与恢复 | 模拟过期授权、迟到结果、执行线程异常、收件箱落盘失败和重开 SQLite。另有[真实受管回合](../../docs/multi-agent/managed-evidence.json)，共用同一模型的两种 CLI 完成多轮审查，人工意见由脚本提供，重试只重跑中断节点。独立撤权用例未交付正文。 |

## 接入边界

数据库保存角色说明、任务指令、成员进度、问答、原生关联标识和获准的结果正文，单份成功正文限制为 64 KiB。输入按任务计算指纹，原始材料不作为独立字段入库。调用者仍须防止把敏感原文写入指令或结果。示例无长期数据保留设计。项目工作副本使用 Unix 文件接口和本机 /usr/bin/git。只支持选择的提交版普通文本文件。未经复核的目录变化会阻止清理。未实现跨项目共享、真实收费通道的上限与账单对接、任意改写运行中的依赖图、跨节点自动修复、通用操作系统沙箱或生产模型连接。

独立库会把原有 PGOR v1 至 v5 存储升级到 v6，不要混用新旧进程。应用接入时需让普通会话驱动实际使用租约、接入已认证审批人及密钥保管、落实引擎停止与撤权，并按配置验证工具和数据去向。名额只在同一数据库内共享。UI 与原型仍需单独安排。合并时以主分支最新 Cargo 工作区成员和锁文件为准，保留另一个会话新增的成员。
