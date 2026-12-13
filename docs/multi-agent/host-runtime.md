# 普通会话交接、账户签名与项目检查

2026-12-12 · macOS · [本机验收数据](host-evidence.json) · [项目执行](project-runtime.md) · [上一轮真实模型复测](signed-execution.md)

后续[父子联合验收](parent-delivery.md)已把两条路径接在一起，另做了真实模型验证，存储升级至 v4。下文保留此前 v3 的分项验收记录。

本轮用了两条独立的验收路径。两条路径都启动了真实的本地进程，模型回答和批准操作由脚本提供。没有向服务商发请求，没有打开桌面应用，也没有使用现有对话、项目、模型配置或钥匙串。

| 路径 | 实际运行的部分 | 结果 |
|---|---|---|
| [单名额委派](../../crates/agent_orchestration/examples/driver_session.rs) | `StageRunner`、`PiDriver`、4 次 Pi RPC 启动、原生会话文件、SQLite 和[本机流式服务](../../crates/agent_orchestration/examples/driver_session/model.py) | 父回合与子任务交替使用一个名额，重开后父会话收到一份报告。另一次在流中断开，保留名额待核对 |
| [并行项目审查](../../crates/agent_orchestration/examples/project_review.rs) | Pi、Codex、Git、系统对端凭据、Ed25519、SQLite 和受限 Python | 两份修改合计 10，检查通过，生成补丁并通过 `git apply --check`。共消费四次签名。重开后复核检查和交付记录，回收候选目录。该例的父会话由脚本模拟 |

两次演示验证不同的边界。单名额模式按顺序执行。并行示例有两个可用名额，记录的区间从准入到中继放行，仅能说明两路同时在途。上一篇的服务商首段正文时间来自单独的真实请求，本轮没有测量服务商速度。

## 父会话何时可以让出名额

[租约实现](../../crates/agent_orchestration/src/session_capacity.rs)把名额绑定到父回合、操作号和代次。普通会话与受管任务共用同一数据库。下面是单名额实测中每一步的状态。

| 步骤 | 证据与操作 | 剩余名额 |
|---|---|---|
| 领取 | 宿主保留并准入第 1 代父会话。父会话从允许的任务中选中 `check-req`，此时直接派发会返回 `Capacity` | 0 |
| 请求暂停 | 等待流和驱动共同确认回复完成，匹配最后一次 `agent_settled` 之后的状态查询，核对没有流式工作、压缩、待发消息和未完成的刷新 | 0 |
| 确认退出 | 记录 `PauseRequested`，停止新请求。宿主关闭进程，从原接收端读到 `Exit(Some(0))`，保存原生引用，调用 `confirm_pi_pause` | 1 |
| 执行子任务 | `delegate` 仅下发获准的需求和补丁。子任务执行时父会话抢先恢复被拒绝 | 0 |
| 收到结果 | 核对回复、退出、任务和尝试编号，提交成功。关闭再打开数据库，另一个父回合读不到这份报告 | 1 |
| 续聊 | `resume_pi_session` 核验文件并领取第 2 代。旧代次退出事件被拒绝。新进程恢复相同的原生 ID 和历史。回环服务逐条比对请求，确认包含上次对话和本次子任务结果 | 0 |
| 结束 | 父会话再次确认退出，归还名额 | 1 |

`StageRunner::release` 写入的合成退出记录不能证明进程已经结束。第四个进程只返回首个文本片段就被中断。原始接收端返回 `Exit(None)`，其中可能包括信号终止或等待失败。宿主写入 `Uncertain` 后重开库，既不能补报暂停成功，也不能启动替代进程。测试结束时销毁一次性数据库。生产宿主仍需独立对账证据才能释放这类占用。

[原生文件检查](../../crates/agent_orchestration/src/pi_checkpoint.rs)在宿主指定的会话目录下校验原生引用，要求完整 JSONL 记录且文件不超过 16 MiB。摘要覆盖路径、提供方 ID 和完整文件。原生引用由宿主保存，数据库只在租约里增加摘要。验收故意修改临时会话的历史正文，保留路径和文件头。Pi 自身的引用检查仍成功，调度层拒绝续聊，名额和代次保持原状。还原后才能恢复。普通 `resume_session` 以及没有启用驱动的构建都不能绕过已经固定的摘要。

该接口假设宿主独占会话目录、持有正确的进程事件通道，并在创建检查点前确认回合已稳定。文件检查与数据库占位之间没有操作系统级原子性。其他进程可以同时写入时，需先取得该目录的独占控制。重启不会自动启动进程。

## 本机身份能证明什么

[签名组件](../../crates/agent_orchestration/src/local_signer.rs)通过已连接的 Unix 套接字读取系统给出的对端 UID，要求和本进程真实及有效 UID 一致。角色标识同时含 UID 和公钥指纹。在同一账户下还能创建不同密钥，用于轮换或撤销。调用方必须先通过可信路径登记公钥。

本机示例以随机主密钥、随机盐和随机数封装 Ed25519 种子。使用 HKDF-SHA256 派生加密密钥，ChaCha20-Poly1305 验证项目和 UID。新连接重新打开密文后核对公钥。数据库只登记公钥、签名与审计信息。密封文件和会话数据在各自的临时目录内，主密钥没有写入数据库或配置。

实际用到了内核返回的当前账户凭据。不同 UID 的拒绝用例通过模拟输入覆盖，未切换系统账户。同一 UID 下还有其他进程，产品需要认证应用通道、核对用户审批意图并保管主密钥。本轮没有接入真实登录、用户在场验证、钥匙串或跨设备恢复。

## 两份派发、一次检查、一次导出

1. [派发](../../crates/agent_orchestration/src/project.rs)分别签署 Pi 和 Codex 的材料、目的地、角色、可编辑输入与期限。回环示例把 `budget.py` 作为双方可读的合成规格。每位成员另外只收到自己的队列数值。固定的真实网关模式仍只允许原来的数字材料，并用宿主内置检查，未向网关开放脚本。
2. 组合候选后，宿主调用 [`python_request`](../../crates/agent_orchestration/src/candidate_space/checks.rs) 指定检查脚本、输入和超时。脚本必须属于已派发的只读材料。任一成员获准修改该脚本就会拒绝，即使实际内容没变。文件清单只能缩小。`sign_check` 绑定父回合、候选编号、完整的原始及修改后文件与执行位、脚本路径、输入清单、解释器启动方式、隔离规则、期限与审批号。
3. `review_python` 在一个事务内消费签名、清除旧复核摘要、登记结果未知。复制时逐一比对将运行的字节和执行位。提交等待和文件复制结束后，启动子进程前再次核对签名、撤销和有效期。在数据库事务外执行检查，再复核源文件、工作副本、补丁及签名。
4. 只有成功结果才会生成新的复核摘要。`sign_patch` 另签交付许可。导出时同时核对派发、检查和交付签名。三个用途共享审批号的唯一约束。复测的内容即使完全相同，也要重新批准导出。`release` 最多返回一次补丁字节，不向源仓库应用修改。

### macOS 测试范围

[沙箱执行器](../../crates/agent_orchestration/src/sandbox_checks.rs)只复制获准文件到私有临时目录。固定引导程序在隔离模式下解析系统 Python 路径，关闭额外文件描述符并启动 `sandbox-exec`。脚本只在沙箱建立、负向探针确认拒绝读取指定目录后执行。检查进程看不到原项目、Git 元数据、模型凭据和其他候选文件。允许系统解释器和它依赖的框架。超时范围 1 毫秒至 60 秒。宿主只读取就绪信号与退出状态，丢弃脚本输出。

实测包括 `unittest.main`、拒绝读取未选文件、拒绝写入、拒绝创建子进程、拒绝连接本地监听端口、链接替换、输入变化与超时。需要标准位置的 Xcode 或 Command Line Tools。当前没有独立的内存总量限制，进程异常终止也可能留下临时文件。此路径仅支持受信任的宿主明确批准的单个 Python 脚本，尚未覆盖任意工程、依赖安装、通用构建或其他系统。

原有 `review` 仍供宿主内置的可信检查使用。一旦候选已经消费过沙箱审批，就拒绝改用该回调。宿主负责选择受信流程，模型无权调用任意回调、选择解释器或构造审批。

### 故障与恢复

| 注入点 | 期望和实测行为 |
|---|---|
| 请求已发出，首次登记项目公钥 | 旧任务无签名的成功回复失效。确认终止后标记 `InvalidOutput`，丢弃正文并归还名额。失联则持有名额等对账 |
| 启动前过期或撤销 | 复制完成后拦截启动。保留已消费的审批和未知结果，不能重用审批号 |
| 检查没有得到所需的数据文件 | 脚本失败，记录 `passed=false`，无可导出的复核摘要 |
| 最终结果提交失败 | SQLite 触发器模拟提交失败。重开见 `Staged`、`passed=null`。不能使用旧补丁审批、重放检查或改用可信回调，需要新的检查签名 |
| 检查完成后撤销检查密钥 | 旧结果无法交付。派发仍然有效时，可以使用另一把已登记的有效密钥重新检查。撤销不会中止已开始的检查进程，返回结果仍需验签 |
| 升级存储 | PGOR v1、v2 在初始化事务中升级到 v3，保留原租约和旧版手动检查摘要。v3 持久化沙箱检查和原生文件摘要。升级前结束旧进程，避免旧写入者丢弃新字段 |

[检查与恢复测试](../../crates/agent_orchestration/tests/support/sandbox_review.rs) · [签名测试](../../crates/agent_orchestration/tests/support/signatures.rs) · [租约与升级](../../crates/agent_orchestration/tests/session_capacity.rs)

## 复现

以下命令在独立 worktree 根目录执行。默认构建不依赖会话驱动。启用 `driver-session` 才会编译与现有驱动相关的校验及示例。演示需要本机 Pi、Codex、Git 和 Python 3，均使用一次性目录和本机端点。

```sh
cargo test --offline --locked -p agent_orchestration --all-features -- --include-ignored
cargo test --offline --locked -p agent_orchestration --example project_review
python3 -I -B crates/agent_orchestration/examples/managed/test_relay.py
cargo run --offline --locked -p agent_orchestration --features driver-session --example driver_session
cargo run --offline --locked -p agent_orchestration --example project_review
```

本轮默认测试通过 179 项。启用驱动并包含两项真实 CLI 联调后共通过 185 项，另有 1 项示例预检和 4 项 Python 中继测试。项目派发和会话租约共 40 项，另连续复测 3 轮通过。

格式检查和默认构建的严格 Clippy 已通过。启用驱动后，本包全部目标的 `--no-deps` 严格检查通过。连同依赖执行 `-D warnings` 时，既有 `agent_core/src/process.rs` 第 193 行、`agent_core/src/stage.rs` 第 104 和 107 行仍有三处 Clippy 提示。为与另一会话错开，这些应用文件保持原状。
