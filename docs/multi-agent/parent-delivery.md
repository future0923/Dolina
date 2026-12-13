# 父会话选人、并行执行与中断后的签收核对

2026-12-12 · macOS · [验收数据](parent-evidence.json) · [联合示例](../../crates/agent_orchestration/examples/parent_review.rs) · [上一轮分项验收](host-runtime.md)

**四次真实请求完成了一次跨引擎委派。** 父会话由 Pi 驱动。它选出 `left`、`right` 两项，调度器从已发布的团队定义中查到对应的 Pi、Codex 成员。两位各建议把自己的队列数值从 4 调到 5，父会话恢复后给出左右各 5、合计 10。发送宿主随后在本地签收事务之前退出。另一进程只读原生历史就找到了报告，完成签收没有增加模型请求。

## 这次实际执行了什么

| 步骤 | 实际证据 |
|---|---|
| 建立团队 | 在临时数据库发布两份角色、一支团队、一个工作流。按工作流 ID 和修订重新加载。角色、引擎、工具、文件和回传目标由宿主固定 |
| 第 1 次请求 | 真实 Pi RPC 父回合只收到合成任务菜单和目标，返回两个任务 ID。两个任务同时需要两个名额，父回合占用一个时整批申请失败，没有残留任务 |
| 让出名额 | 核对流、驱动状态、原生身份和真实进程退出，保存完整会话摘要后让出名额。调度器按定义顺序认领两任务。此时父会话提前恢复会被拒绝 |
| 第 2、3 次请求 | Pi 只收到总额与左队列，Codex 只收到总额与右队列。各自签署材料和可改范围。两个任务从数据库准入到中继放行重叠 281 毫秒。两次网关请求从发出到首段非空正文重叠 278 毫秒 |
| 组合检查 | 把两份结构化建议组合到独立 Git 副本。真实网关路径只使用数字，由宿主做加法检查，补丁另行签名且通过 `git apply --check`。候选已回收，临时源仓库的索引、工作树列表和既有草稿保持原样 |
| 第 4 次请求 | Pi 以同一原生 ID、同一历史文件、第 2 代租约启动。宿主核对报告中的成员、引擎、任务和尝试。网关只发送核验过的任务信息和修改值。模型按要求返回 `{"left":5,"right":5,"total":10}` |
| 故障注入 | 确认父进程正常退出后，发送宿主调用 `process::exit(73)`，故意跳过签收。新的宿主看到待核对项，认出原始报告，推进一次游标。再次打开数据库不会重复确认 |

两个 CLI 都走已配置的同一个 `workbuddy/deepseek-v4.1-flash` 模型。重叠时长说明两路确实同时等待响应，无法由此推断服务商内部推理时间或长期提速。父模型这次从两个可用成员中选择了明确要求的两项，不能据此判断它面对开放问题时是否会主动找人。零委派和可选成员的早期实验见[选人对照](optional-evidence.json)。

## 如何防止重复回传

[回传协议](../../crates/agent_orchestration/src/parent_report.rs)与[收件游标](../../crates/agent_orchestration/src/attention.rs)共同约束发送。宿主先验证原生连接、对端、角色、权限和接收模型的实际数据范围。调度器只负责本地许可、回执和恢复判断。

1. `prepare_parent_report` 生成本地预览。`ParentPlan` 限制运行、版本、目标会话代次、允许回传的任务和 JSON 编码后的总字节数。只选当前成功尝试，拒绝失效授权、旧版本、非选中方案和超出预算的正文。选择任务即批准它的完整结果，字段级转交另用 `HandoffPlan`。
2. 当前代次处于运行态，原生恢复与刷新完成后，宿主在实际写入前调用 `send_pi_parent_report`。它重新检查历史和权限，在短事务中写入待核对回执。多个窗口可以预览，只有一个能获得同一版本的发送权。同一代次最多有一份待核对的回传。
3. 事务提交后才向驱动写入。回执保存报告号、摘要、版本、代次和原生历史的摘要及字节边界，不另存报告正文。登记成功表示可能已经发出。普通 `acknowledge` 不能越过待核对状态。该代次未完成核对时，不能被新代次覆盖。
4. 恢复时读取 `Attention::ReconcileParent`。`confirm_pi_parent_report` 重新读取同一 ID 与路径下的 JSONL。旧内容必须逐字匹配，新增记录必须直接续接原分支，首条为唯一新增的用户消息。再用 Pi 活跃历史和报告摘要交叉核验。助手的回答、旧消息、另一分支或复制到其他路径的历史均不能代替回执。
5. 在同一事务中确认回执并推进收件游标。游标写入失败时两者一起回滚，可以用原证据再核对。重复确认返回 `false`。确认依据是原生用户消息，模型是否答对另行验证。
6. 若宿主有独立证据证明从未发送，并确认原进程退出，才可显式调用 `discard_unsent_pi_report`。原历史还必须完全未变。旧编号永久作废，重新准备必须取得新授权。只有超时、日志缺失或含义不明的退出时，保持待核对。

通用执行器提供 `send_parent_report` 与 `confirm_parent_report`，由可信宿主证明实际观察到了对应用户消息。已经绑定 Pi 原生检查点的回传不能退回通用确认路径。当前只支持一次暂停后首条报告的严格核对。发生历史压缩、额外用户输入、分支切换或证据损坏时需要人工对账。宿主仍须独占会话目录。对外部服务的执行、收件或计费没有全局恰好一次保证。

存储版本升级到 PGOR v4，新增 `parent_sends`，保留 v1 至 v3 的运行、租约和收件记录。升级前应退出旧进程。测试没有接触用户数据库。macOS 本地公钥现在通过 `pin_local_approver` 注册，由签名对象提供项目、系统 UID 和公钥。通用接口保留本地标识前缀。旧绑定可以核对指纹，历史登记当时的操作者仍需宿主证明。

## 网关和真实调用边界

[固定验收网关](../../crates/agent_orchestration/examples/driver_session/gateway.py)只接受选人、两条可并发的已知子任务、回传汇总四个阶段，每个阶段最多转发一次。校验模型、消息顺序、身份、任务名、输入、回复结构和数值。仅把验证过的成员原始结果重新编码为汇总材料，去除运行号、尝试号和报告号。外发内容不含 CLI 系统提示、工具表、用户项目、原生会话路径或本地身份。真实模式只有独立网关读取已配置的本机路由。驱动和工作进程使用临时 HOME、测试配置和短期本机令牌。

网关只放行符合固定预期的回复。报告中记录的是一轮完整通过的样本，无法据此推断任意任务的回答质量。审批由脚本模拟，临时密钥实际签名。桌面入口、生产用户审批、系统密钥保管和自动写回仍未接入。

## 复现

在独立 worktree 根目录执行。以下命令没有真实网关调用。第一种联合演示以受限 Python 检查和四次签名复核两份建议。第二种走与真实模式相同的网关校验，使用模拟回复、固定数字和三次签名。

```sh
cargo run --offline --locked -p agent_orchestration --features driver-session --example parent_review
cargo run --offline --locked -p agent_orchestration --features driver-session --example parent_review -- --gateway-fake
cargo test --offline --locked -p agent_orchestration --features driver-session --test parent_report
python3 -I -B crates/agent_orchestration/examples/driver_session/test_gateway.py
```

下条命令会使用已配置的本机网关，最多发起四次可能计费的真实模型请求。Cargo 的 `--offline` 只限制编译工具，不关闭示例的网络访问。示例不接受自定义项目、提示、模型或上游地址。

```sh
cargo run --offline --locked -p agent_orchestration --features driver-session --example parent_review -- --gateway-live
```

[协议测试](../../crates/agent_orchestration/tests/parent_report.rs)覆盖窗口竞争、版本顺序、撤权、回滚和原生签收。[检查点测试](../../crates/agent_orchestration/src/pi_checkpoint.rs)覆盖旧历史、越界路径、错误分支和截断。[网关测试](../../crates/agent_orchestration/examples/driver_session/test_gateway.py)覆盖越权消息、重复请求、脱敏、异常流和失败计数。真实模型验收后又把摘要和字节边界改为从同一次文件读取取得，最终版本已用本机模拟网关重跑，未追加真实请求。
