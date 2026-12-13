# 真实模型提议修改、审批签名与共享名额

2026-12-12 · [验收数据](project-evidence.json) · [Git 项目执行](project-runtime.md) · [示例代码](../../crates/agent_orchestration/examples/project_review.rs) · [编排核心](../../crates/agent_orchestration/README.md)

下文记录前一轮真实网关验收。之后的[本机驱动与沙箱检查](host-runtime.md)新增了原生续聊、账户凭据和单独签名的脚本检查，存储版本升至 v3。本机新示例的模型回复全部由回环服务提供。

## 这次实测回答了什么

**Pi 和 Codex 各收到一份获准的配置，模型各自生成修改建议，宿主把它们组合成一份可通过 Git 预检的补丁。** 两路使用同一个本机网关配置的 `workbuddy/deepseek-v4.1-flash`。CLI、模型、签名验证、SQLite 和 Git 都实际运行。输入来自临时合成仓库，审批决定与普通父会话的暂停、恢复由脚本模拟。

| 轮次 | 请求 | 观测 |
|---|---|---|
| 首轮真实模型 | Pi、Codex 各 1 次 | 两路都正常结束。至少一份结果未通过示例对建议内容的严格检查，未产生补丁。首轮没有保存原文或按角色的差异，无法断言是哪一项出错 |
| 修订指令后复测 | Pi、Codex 各 1 次 | 在指令中加入字段、格式和无关数字 73 的示例。未改变实际输入和预期值。两份提议都将自己的并发数从 4 改到 5，保留换行。组合测试得到 10，恰好达到上限 |
| 本地对照 | 2 次本地请求，外发 0 次 | 同一套真实 CLI 与脚本回复。验证审批签名、父会话让出名额、组合、补丁预检、重开和回收。另用离线故障测试验证无效建议与局部重试 |

真实调用共 4 次。第二轮换了指令，使用新运行重新测试两路。没有自动重试模型。单个通过样本不足以估算长期成功率或证明提示示例一定能修复某一类错误。原始回复只在临时数据库处理，证据文件保留成功样本的摘要。实际验收仍逐字检查逻辑输入名、替换值和结尾换行。

### 并行证据

下表以最先发完 HTTP 请求的时刻为 0，单位为毫秒。两条本机中继进程共用系统时钟，从各自发完请求计到读取服务商首个非空正文片段。该计时在 CLI 的首段干预延时之前结束。

| CLI | 请求发完 | 收到首段正文 | 等待时长 | 从任务认领至完成 |
|---|---:|---:|---:|---:|
| Pi | 0 | 534 | 534 | 1938 |
| Codex | 67 | 651 | 584 | 1923 |

两路同时等待首段正文的区间为 **67 至 534 毫秒，共 467 毫秒**。从数据库准入到许可发出的区间另有 878 毫秒重叠。前者能证明有两份同时在途的请求，后者反映启动与核对过程。服务商内部排队、推理并行度和计费均不可见。Codex 使用宿主将同一网关的完整文本适配成 Responses 事件的路径。

## 审批如何验证

[审批实现](../../crates/agent_orchestration/src/authority.rs)把信任建立在宿主预先登记的项目公钥上。示例在内存中生成一次性 Ed25519 密钥，对两份派发许可和一份补丁交付许可分别签名。审批决定由脚本做出。密钥持有人和实际使用者的关系，仍需由产品宿主认证。

1. 宿主核实项目身份、审批人和公钥来源后调用 `pin_approver`。同一项目的主体和公钥一一对应。重复登记同一绑定幂等，替换、改名与复活已撤销密钥都被拒绝。轮换使用新标识及新密钥。项目一旦登记过公钥就拒绝未签名的项目派发与补丁交付。尚未登记密钥的旧本地接口仍可使用宿主直接授权。此次真实队列路由独立要求签名。
2. 先用 `ProjectFiles::authorize` 构造待审批对象。宿主核对所选材料、指令、角色、去向、期限与可编辑输入。取 `ProjectExecution::signing_bytes()` 的原始字节签名，经 `with_signature` 提交给 `supervise_project`。签名覆盖父回合、运行、尝试、审批号、审批人、去向、材料与请求摘要。请求摘要含引擎、模型、工具和超时等字段。不得签署模型或网络请求直接提供的任意字节。
3. [派发检查](../../crates/agent_orchestration/src/project.rs)在准入事务验签入账，发送前重新读取有效密钥、签名与停止状态。已失联的执行若没有放行记录，不能事后补记为成功。放行后仍须核对原生终态与退出证据。
4. 宿主复核补丁及组合测试后，对 `PatchApproval::signing_bytes(owner, case)` 的字节单独签名，再调用 `CandidateSpace::release`。两种操作各有独立的签名用途标识。补丁审批包含候选编号和本次复核摘要。更换候选、重测或重放都会令旧许可失效。
5. `revoke_approver` 在一个事务中停用密钥、撤回相应任务和依赖任务，返回需要中断的受管尝试。正在停止或失联的尝试继续占位。重开后收件箱屏蔽已撤回的正文，禁止重新审查和交付，仍可核对和清理已有副本。`approval_audit` 可按父回合和审批号查主体、公钥指纹、签名消息摘要及撤销时间。此前已离开宿主的数据无法追回。

项目授权的可编辑集合为空时，保留自由文本审查。非空时，宿主要求结构化的 `changes`，在发布结果前解析并检查目标、重复项、未知字段和 NUL 字符。错误结果标为 `Failure::InvalidOutput`，不保存正文。关窗重开后，可用 `retry` 只重试失败节点，重新取得票据和审批。旧尝试不能替代新结果。[局部重试测试](../../crates/agent_orchestration/tests/support/project_cases.rs)中，一路成功、一路越界，重开后前者仍只有一次尝试。数值是否正确、改动是否必要和业务组合是否兼容仍由宿主审查。结构校验和失联补记保护在真实复测之后加入，随后用离线与本地回环回归。

## 普通会话如何与子任务共用名额

[普通会话租约](../../crates/agent_orchestration/src/session_capacity.rs)与受管任务在同一个 SQLite 数据库内共用全局及每种引擎的上限。每个申请和恢复都在写事务中重新统计两类占用。设备等具名资源池仍只用于受管任务。此轮父会话由脚本模拟。后续在独立程序里复用了 Pi 驱动，桌面应用仍未接入。

| 时点 | 宿主动作 | 示例中剩余总名额 |
|---|---|---:|
| 父会话运行 | `reserve_session` 后用一次性凭据 `admit_session` | 1 |
| 正在请求暂停 | `observe_session(PauseRequested)`，停止发新工作 | 1 |
| 确认驱动安全暂停 | `observe_session(PauseConfirmed)` | 2 |
| 两位成员获准运行 | `claim` 取得两张票据。此时父会话抢先恢复会收到容量不足 | 0 |
| 两位成员结束 | 结果入库并释放各自名额 | 2 |
| 父会话重新运行 | `resume_session` 获取新一代凭据，再次准入。旧代次退出通知被拒绝 | 1 |
| 父会话退出 | `observe_session(Exited)` | 2 |

普通会话的相同操作号不会再次派发。被拒绝的容量申请没有暗中排队，后续由宿主决定何时再试。等待人工答复、请求停止和执行失联本身不会释放已占名额。若引擎不能确认安全暂停，保留占用，避免父回合同步等待需要同一名额的子任务。重开时通过 `session_leases` 核对历史记录。普通驱动持续检查 `session_should_stop`，返回真或发生错误就停止发起工作。`revoke_turn` 返回受管尝试，普通驱动另按其租约和撤权标记处理。

本次数据库 `user_version` 从 1 升至 2，新增会话租约和签名记录。升级在初始化事务内完成。旧版运行、名额和收件记录沿用原表，未知版本拒绝打开。升级前结束旧版本连接，避免旧进程继续按旧规则调度。测试只升级临时数据库，未接触用户现有存储。

## 如何复现

以下命令不发送真实请求。示例依赖 macOS、Git、Python 3、Pi 和 Codex。

```sh
cargo test --offline --locked -p agent_orchestration --test project_dispatch --test session_capacity
cargo test --offline --locked -p agent_orchestration --example project_review
python3 -I -B crates/agent_orchestration/examples/managed/test_relay.py
cargo run --offline --locked -p agent_orchestration --example project_review
```

下条命令只接受固定合成双队列场景，每轮最多发起 2 次真实模型请求，可能计费。不能传入用户项目或自选目的地。`--offline` 仅限制 Cargo 构建工具联网。

```sh
cargo run --offline --locked -p agent_orchestration --example project_review -- --queue-live
```

[验签测试](../../crates/agent_orchestration/tests/support/signatures.rs)覆盖跨项目与跨尝试篡改、公钥替换、启动中撤权、交付审批重放以及历史记录。[名额测试](../../crates/agent_orchestration/tests/session_capacity.rs)覆盖单名额、抢占、断线、恢复、降配和升级。本轮项目派发与普通会话合计 32 项测试并行连续 5 轮通过。完整库回归和已知边界见[核心说明](../../crates/agent_orchestration/README.md)。
