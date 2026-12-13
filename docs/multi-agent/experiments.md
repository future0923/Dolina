# 隔离实验与证据边界

2026-12-12 · macOS · Python 3.9.6 · Codex CLI 0.177.3 · Pi 1.7.0。本文五组实验均使用独立的调研夹具，不链接 Peregrine，不启动桌面应用。每次实验新建临时工作目录、HOME 和会话。父、子模型响应来自本机回环地址上的模拟服务。没有使用用户模型凭据，没有提交真实业务数据，没有验证真实服务商。

另见[首轮真实模型验收](live-validation.md)、[三引擎互调与流程执行](routes-results.md)和[原生会话续聊](resume-results.md)。这些实验使用了真实账户和合成材料，单独记录。

## 1. 主 Agent 能否通过工具并行使用另一种引擎

**能通过这一条协议路径。** [bridge_probe.py](lab/bridge_probe.py) 启动真实 Codex App Server，配置只含两个工具的实验 MCP 服务。关闭两个原生多智能体开关，检查父模型收到的工具表包含 `pg_delegate`、`pg_result`，没有 `spawn_agent`。从 `turn/start` 到 `turn/completed` 运行一次完整的脚本化父回合。

```text
宿主夹具 → Codex App Server → 本地 Responses 模型夹具
                                ↓ 依次要求派发 spec、tests
           Codex → stdio MCP → 后台线程池
                                 ├─ Pi RPC A → 本地模型端点 A ─┐
                                 └─ Pi RPC B → 本地模型端点 B ─┤ 同一屏障
           Codex ← 按 ID 读结果 ← 两个独立回复                 ┘
                → 模拟父模型看见两个随机标记 → 回复 BOTH_RETURNED
```

1. 每个 Pi 子进程有独立目录，启动时禁用工具、上下文文件、技能、MCP 和扩展发现。两次 HTTP 请求必须同时到达屏障才能成功。每个子请求只能带一个任务标识，模型服务在收到请求后返回各自的随机标记。任务指令没有这两个标记。
2. `tests` 的模拟服务先结束，`spec` 后结束。父模型按任务 ID 轮询，只有在收到的模型输入里找到两个标记后才结束。夹具再用 `mcpServer/tool/call` 复读并逐一比对，包含未知角色被拒和重复提交返回原 ID 的检查。夹具按角色去重只适用于这个特定案例，正式协议用操作 ID。
3. 最终版本连续 3 次通过。每次父回合有 6 次本地模型请求，两路模拟 HTTP 处理时间各有约 40 ms 重叠。该数字由屏障和人为延迟产生，只证明并发，不能推断真实加速。模型轮询也容易放大开销，正式方案应批量读状态，优先由宿主收齐再汇总。
4. Pi 这次依次发出 `response`、`agent_start`、消息更新、`turn_end`、`agent_end` 等。夹具只处理一次无工具调用，取 `agent_end` 的本轮助手回复并关闭进程。常驻进程、后续队列和原生子任务还需单独核对最终状态。

实验服务使用静态角色和进程内表，显式允许该本地测试服务的工具调用。**不能将此授权配置复制到生产。** 未覆盖调用方身份、访问真实仓库、预算拦截、真实模型是否正确选人、向外部提供方传输数据或父会话恢复。此处测试 Codex → Pi × 2。后续真实模型的 Pi + Codex 混合执行使用[模型生成的定义](generated-review.json)，与[手写示例包](review.json)分别保留。

协议依据见 [Codex App Server](https://learn.chatgpt.com/docs/app-server)、[模型端点配置](https://learn.chatgpt.com/docs/config-file/config-reference)、[Pi RPC](https://github.com/earendil-works/pi/blob/v1.7.0/packages/coding-agent/docs/rpc.md) 和 [MCP stdio](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports)。本机额外用 `codex app-server generate-json-schema` 核对请求字段。早期探测中，直接调用无命名空间的 `spawn_agent` 被拒绝。此版本模型工具表里的原生工具位于 `multi_agent_v1` 下，不能把历史测试的工具名作为跨版本契约。

## 2. 可写父会话能否通过角色 TOML 限制子角色只读

**该版本不能。** [role_probe.py](lab/role_probe.py) 按仓库 [stage_role](../../crates/peregrine/src/extensions/claude_plugin.rs#L261) 的方式传入 `config.agents` 和独立角色 TOML。两组使用相同的 `developer_instructions` 标记及 `sandbox_mode = "read-only"`，只有父线程的沙箱设置不同。模拟模型要求真实原生子角色用固定命令向新建空目录内的 `probe.txt` 写入无害标记，不执行仓库命令。

| 父线程 | 子模型输入中的权限说明 | 实际命令 | 文件 |
|---|---|---|---|
| read-only | read-only | 退出码 1，Operation not permitted | 不存在 |
| workspace-write | workspace-write | 退出码 0 | 内容为 fixture |

两组均在子模型请求中检查了角色正文的唯一标记。实验同时核对实际文件，排除了只看提示词的误判。结果和[官方字段限制](https://learn.chatgpt.com/docs/agent-configuration/subagents)及[对应版本的覆盖逻辑](https://github.com/openai/codex/blob/rust-v0.177.3/codex-rs/core/src/agent/role.rs#L30-L114)一致。Codex 在临时 HOME 下发出不能创建辅助命令别名的警告，两组均实际执行了测试命令。

**对现有功能的影响**　若插件角色要求只读，且主会话可写，当前配置文件不足以提供这种限制。此次没有改动现有适配。后续可先阻止这种组合被声明为只读可用，并在独立受限阶段可用后以新阶段执行。实验没有证明全部工具都能写，也没有证明只读父会话能防止 MCP 外部副作用或限制文件读取范围。

## 3. 崩溃后应该重发还是补交结果

[recovery_probe.py](lab/recovery_probe.py) 用实际 SQLite 文件保存两个任务。A 已成功且交付，B 正在执行。在五个固定位置用独立子进程直接退出，用新连接读库。外部标记文件模拟已发生的副作用，恢复代码不以该文件作为可用的运行证据。

| 退出点 | 重启读到 B | 外部标记 | B 待交付 | 建议动作 |
|---|---|---|---|---|
| 派发意图未提交 | ready | 无 | 无 | 可按原条件重新认领 |
| 派发意图已提交，发送前 | dispatching | 无 | 无 | 查原请求 |
| 发送后，未记回执 | dispatching | 有 | 无 | 查原请求 |
| 结果与待交付记录事务未提交 | dispatching | 有 | 无 | 查原请求或终态 |
| 结果与待交付记录事务已提交 | ok | 有 | 一条 | 只补交结果 |

五组数据库一致性检查均通过，A 始终保持成功。重复投到带唯一键的本地收件箱只有一条。另枚举停止、当前结果、旧尝试结果的 6 种串行顺序，满足先停止则不释放下游、先成功则保留结果的策略。这是策略模型测试，不覆盖真实线程竞争、系统断电、远程收件方去重或应用实现。参见 [SQLite 事务](https://sqlite.org/lang_transaction.html) 与 [原子提交](https://www.sqlite.org/atomiccommit.html)。

## 4. 工作流定义能否在运行前发现错误

[validate.py](lab/validate.py) 按 [JSON Schema](bundle.schema.json) 校验 [样例](review.json)，再检查跨对象引用、版本、依赖、终点和上限。并行、串行和[三引擎审查](three-engine-review.json)三个合法图通过。14 个变体被拒，包含未知引擎、写权限、只接收输入却申请工具、注入命令字段、角色和团队版本错配、预算超限、越界成员、自环、依赖不存在、重复 ID、未提供输入、超时过长及遗漏末端分支。它不检测引擎安装、身份、真实授权或模型是否可用。

## 5. 混合引擎并行、中断和单分支重试

**2026-12-12，最终脚本连续三轮、两个中断方向，共六例通过。** [mixed_recovery.py](lab/mixed_recovery.py) 启动两个同级执行者，一个真实 Codex App Server，一个真实 Pi RPC。由实验调度器指定分工。两端都连接本机模拟模型，不读取用户模型配置、不使用用户凭据。与[真实模型选人验证](live-validation.md)互补。

### 实验经过

1. 两个请求必须同时抵达同一个屏障。没有另一侧请求，模拟端点就无法正常返回。这只验证混合 CLI 能并行发起任务。
2. 两侧分别拿到独立随机标记。一侧正常返回，另一侧只发出正文片段，保持连接，等待客户端中断。收到真实 CLI 的正文增量后才发出中断指令，核对引擎终态，随后关闭两个进程。
3. 把成功输出和另一侧已确认的中断状态提交到独立 SQLite 库。实验调度子进程直接退出，外层测试核对成功标记和空的中断结果，随后启动全新的调度子进程。恢复进程从数据库重新识别待处理分支。
4. 夹具模拟用户明确选择单项重试。相同逻辑任务使用第二次尝试和新的独立会话。向状态库注入上次尝试的迟到结果及本次的重复完成通知，两次都必须拒绝。两份有效结果到齐后，重复投递两次，本地收件箱只允许有一份内容匹配的汇总记录。

| 中断谁 | 每例模拟模型请求次数 | 真实客户端观测顺序 | 结果 |
|---|---|---|---|
| Codex | Codex 2 次，Pi 1 次 | 收到部分正文 → 发 turn/interrupt → 请求确认 → turn/completed 报 interrupted | 保留 Pi 原结果，只重试 Codex |
| Pi | Pi 2 次，Codex 1 次 | 收到部分正文 → clear_queue 确认 → 发 abort → agent_end 报 aborted → agent_settled 报 aborted=true → abort 确认 | 保留 Codex 原结果，只重试 Pi |

**实现建议**　分别记录「停止命令是否有回执」「目标任务是否确认结束」「进程是否退出」。用引擎身份和尝试 ID 匹配事件，允许命令回执和终态以任意顺序到达。不得在回执到来后才开始监听终态，也不能把中断前的部分回复当成成功结果。用户主动停止后默认不自动重试。只有明确的新意图才创建下一次尝试。

**验证边界**　测试中的退出点在两侧状态已经落盘、进程已收尾之后。它没有证明可以接管仍在运行的进程，没有恢复原生会话，也没有验证远端是否停止计费。迟到与重复事件由夹具注入。本地收件箱的唯一键只覆盖本地去重，不保证接收模型只计费一次。与第 3 组实验一样，派发后尚未确认的任务必须先查证，不能据此允许所有任务自动重试。

## 复现

从本目录运行。第 1、2、5 项需要上述 CLI 版本、macOS 和可用的本机回环端口。第 2 项会在自己新建的临时目录中测试写权限。第 3、4 项不依赖 CLI，第 4 项使用隔离 Python 环境安装的 `jsonschema==4.23.0`。不使用 Python 的 `-O`，以免关掉断言。CLI 升级后应先检查工具名与事件格式。

```sh
python3 -B lab/bridge_probe.py
python3 -B lab/role_probe.py
python3 -B lab/recovery_probe.py
python3 -B lab/validate.py
python3 -B lab/mixed_recovery.py
```
