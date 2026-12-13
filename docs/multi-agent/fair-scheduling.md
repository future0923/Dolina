# 多会话争抢执行名额时，谁先运行

2026-12-12 · 独立编排库 · PGOR v5 · [调度实现](../../crates/agent_orchestration/src/fairness.rs) · [验收数据](fair-evidence.json)

只有一个执行名额、两个窗口各有两项任务时，即使 A 每次都先轮询，实际领取顺序也是 **A → B → A → B**。第一次完成后关闭两条连接并重新打开，B 仍排在下一位。三个名额、两组都有足够工作时，首批 A 取两个、B 取一个，下一批 A 取一个、B 取两个。两组都需先登记等待意向。

后续 [PGOR v6](three-engine-runtime.md) 增加 Claude、父回合费用预留和整组停止。下文 v5 数据保留原始验收版本。

## 宿主调用

| 场景 | 宿主动作 | 行为 |
|---|---|---|
| 用户指定必做角色 | 用 `start` 或 `start_flow` 固定计划，再用 `claim_queued` | 在一个写事务里登记当前就绪项、按顺序分配并实际占位。空结果时查看状态并稍后轮询 |
| 多组同时就绪 | 逐组 `enqueue`，再对各组 `claim` | 先登记本轮候选，随后各窗口可以任意顺序领取。已发出的任务不会被抢占 |
| 查询与撤回 | `queue_status`、`withdraw` | 只能看到本次运行的任务名、等待原因和到期时间。读取不会续期。撤回只放弃全局排队优先权 |
| 模型临时委派 | 保持 `delegate` | 只能使用排队任务分配后的余量。无法同时满足全批时返回 `Capacity`，不落部分预订，也不自动转成后台必做任务 |
| 已暂停的父会话需要汇总 | `enqueue_resume`，再用 `resume_session` 或 `resume_pi_session` | 每个等待项绑定会话及代次。成功后才增加代次。旧事件无法释放新名额。可用 `withdraw_resume` 撤回 |
| 普通新会话或单次尝试 | `prepare_session`、`enqueue_resume`、`reserve_session`、未登记的 `claim`、未登记的恢复 | 空队列时使用余量。宿主可以先用 `prepare_session` 登记一个第 0 代暂停租约，再用 `enqueue_resume` 排队，轮到它时用 `resume_session` 占位 |

宿主需要主动轮询。建议仍在等待时每 5 秒刷新一次，忙时可在任务结束或配额变化后立即重查。可重复调用 `enqueue`、`claim_queued` 或 `enqueue_resume`，续期保留原排名。热路径没有后台模型调用。收到 `Dispatch` 后仍按[受管执行协议](managed-runtime.md)校验实时权限和外发许可。

`QUEUE_LEASE_MS` 为 **15 秒**。实际截止取租期、整组截止和本次审批截止中的最早时间。超时后即使原宿主没有再上线，其他连接也能继续使用空位。租期仅约束尚未领取的优先权。已占位的失联、停止中或结果不明的任务仍要等确认退出或明确核对。宿主应统一使用 Unix 毫秒，模拟时钟时使用 `reserve_session_at` 和 `resume_session_at`。

## 顺序怎样确定

1. SQLite 写事务先扣掉子任务和普通会话占用的总名额及各引擎名额。具名设备、构建等资源仍执行[原有的先来先服务规则](../../crates/agent_orchestration/src/pools.rs)。缺少任意必要资源的任务让出全局机会。放弃全局排队不会让任务丢失设备排位，需要取消时调用 `stop`。
2. 以宿主核验的项目、会话、阶段、父回合组成 `Owner`。先在父回合之间分配，再在同一父回合的运行和恢复请求之间分配。每层优先选择已分得名额较少的一方，同数时按登记顺序。新入队者从当前队尾的计数开始，同一父回合拆分更多运行不会增加外层份额。
3. 每次推算一个具体任务，遵守组内并发上限、计划顺序和引擎容量。比如 Pi、Codex 各剩一个，两个计划都把 Pi 放在第一项，排第二的窗口抢先领取时只能拿到 Codex。新通过审批的任务也可以使用余量，无需等待同组缺设备的成员。
4. 只对这次真正领取的任务数记账。其他窗口的推算结果没有占位，也不会创建尝试或代为执行。任务登记、预订和最终准入都会核验相应授权。审批答案、上游字段和项目输入不复制到公平队列表。授权复核失败会撤掉本组的旧优先权。
5. 取消、撤权、审批过期和成功领取清除对应等待项。重试和新一轮执行要重新具备资格并取得新的尝试号。父会话有尚未核对的发送时不能登记恢复，排队也无法替代 Pi 原生历史核验。

`available` 表示未实际占用的名额。即使显示还有一个，排在后面的窗口也可能拿不到。用下列状态解释当前等待。状态只代表查询当时的结果。

| `queue_status` | 含义 |
|---|---|
| `Next` | 现在轮到该任务，仍需正式领取 |
| `WaitingTurn` | 有空位，但当前轮次分给了其他任务 |
| `Resource` | 具名资源不足或前方有等待项。可用 `waiting_resources` 查看本组受阻的池名 |
| `TeamLimit` | 当前运行的并发名额已满 |
| `EngineLimit` | 需要的引擎没有空位 |
| `GlobalLimit` | 同库的全局名额已占满 |
| `Budget` | v6 新增。可预留的金额不足，或同一父回合更早的工作已排到最后一笔额度 |

## 验收与限制

- [竞争测试](../../crates/agent_orchestration/tests/fair_contention.rs)使用两条真实 SQLite 连接和线程屏障，覆盖轮询抢占、同父多组、奇数余位、不同引擎、设备 FIFO 和批量委派回滚。9 项竞争测试在全功能回归后又连续执行 25 轮，225 次检查全部通过，重复执行不计入独立测试项数。
- [生命周期测试](../../crates/agent_orchestration/tests/fair_lifecycle.rs)使用确定时钟，覆盖租期、时钟回拨、授权变化、审批答案、等待原因、失联、重试和旧库升级。[恢复测试](../../crates/agent_orchestration/tests/fair_resume.rs)验证父会话轮转、旧代次拒绝、撤回、退出与撤权。
- [驱动示例](../../crates/agent_orchestration/examples/driver_session.rs)使用真实 Pi RPC 和本机模拟回复。在子任务占位时登记父会话恢复，重开数据库后让另一个窗口抢先领取。父会话保住下一次机会，恢复到原生会话第 2 代，退出后竞争任务排到下一位。历史改动和过期回调仍被拒绝。
- [联合示例](../../crates/agent_orchestration/examples/parent_review.rs)使用真实 Pi、Codex 和本机模拟回复。父会话恢复后汇总两份结果，发送进程在签收前退出，重新核对历史只签收一次。此轮没有访问上游模型。[先前真实模型实验](parent-delivery.md)单独记录。

共享范围为同一份本地数据库，按成功取得的执行名额衡量，未按运行时长、Token 或费用加权。长期阻塞的资源独立遵循其先后顺序，无法承诺固定等待时长。未做大规模吞吐评估。PGOR v1 至 v4 由独立库打开时升级到 v5，保留旧占位、收件和发送记录，既有运行不会自动入队。升级前先退出旧调度进程。此次只使用临时库，未迁移应用数据。

## 复现

以下命令在独立 worktree 根目录执行。最后两项为 macOS 驱动联调，需要本机 Pi、Codex 和 Python 3，使用临时工程与本机回环服务。

```sh
cargo run --offline --locked -p agent_orchestration --example fair_queue
cargo test --offline --locked -p agent_orchestration --test fair_contention --test fair_lifecycle --test fair_resume
cargo run --offline --locked -p agent_orchestration --features driver-session --example driver_session
cargo run --offline --locked -p agent_orchestration --features driver-session --example parent_review
```
