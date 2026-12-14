# 慢命令提醒与单条停止

2026-12-14 · 已接入应用 · [验收记录](#应用验收)

[在统一原型中查看四个场景](../design/peregrine-prototype.html#command-watch) · [查看提醒前的入口](../design/peregrine-prototype.html#command-live)

## 决策

先让用户能在 Pi 中停掉当前前台 Bash 调用，保留本轮和已收到的输出。其他引擎先提供运行时长、静默提醒和明确的整轮停止入口。仅在能准确控制执行且能确认属于简单只读搜索时，才增加默认超时。

截图中的正则扫描耗时可能来自搜索方式、输入规模或等待输入。命令行被截断，缺少进程采样，无法据此认定具体原因。[前次真实模型试验](SYSTEM_PROMPT_VALIDATION.md#3-慢命令复查)中，即便有系统指令，模型仍给一次扫描设置了 60 秒。提示词可以引导模型缩小范围，实际限时和停止需要执行端配合。

## 用户能看到什么

| 原型会话 | 操作与反馈 |
| --- | --- |
| [检查搜索能力](../design/peregrine-prototype.html#command-watch) | Pi 命令已运行 2 分 34 秒，暂未收到输出。可以继续等待，也可以只停止这条命令。确认退出前显示「正在停止」。 |
| [运行驱动测试](../design/peregrine-prototype.html#command-turn) | Codex 测试有部分结果，超过 1 分钟未收到新输出。保留已有内容，不自动中止。选择「停止本轮…」后再确认影响范围。 |
| [查找配置声明](../design/peregrine-prototype.html#command-timeout) | 简单搜索达到 30 秒限时并确认退出。保留部分结果，示例中的智能体据此改读一个文件。 |
| [核对停止结果](../design/peregrine-prototype.html#command-unknown) | 引擎尚未确认停止。不能重复发送停止请求或自动重试，用户仍可单独选择停止整轮。 |

命令行可展开查看完整命令和已有输出。提醒显示在时间线命令下方，不弹窗、不抢焦点。确认时聚焦提示容器，Enter 不默认执行，Tab 可移到按钮，Esc 仅退出该确认。输入区原有的整轮停止按钮和其他场景的 Esc 行为保持不变。窄窗时按钮换行。

- **计时。** 从实际开始执行计时，排队、等待审批和历史重放不计入。首次没有输出或最后一次可见输出后满 60 秒提醒。无流式输出的引擎只能说明界面未收到输出，不能判定进程卡死。收到新输出后撤下提醒并重新计时。
- **继续等待。** 仅对当前调用静默 2 分钟，期间保留停止入口。新输出重置静默计时，下一次提醒取两个截止时间的较晚者。原有执行限时不变。
- **默认限时。** 只给 Pi 受控的、未指定超时且未要求长时间运行的简单本地只读搜索补 30 秒限时。按解析后的最终参数做白名单判断，首批只覆盖已验证的 rg / grep 选项和显式本地普通文件或源码目录。无法确认可执行文件、参数或路径时跳过。排除管道、重定向、环境赋值、命令替换、组合命令、脚本和标准输入。构建、测试、安装、服务、用户终端均不自动中止。截图同类的复杂 grep 首版只提醒并允许手动停止。
- **结果。** 保留引擎已返回的部分输出，把用户停止、超时、普通失败分开回传。用户主动停止后提示模型不要原样重跑，超时后可建议缩小范围。应用不自动重新执行命令，不承诺模型必然采取示例中的下一步。

## 四个引擎的能力边界

本机 CLI 版本与当前项目接法如下。结论只适用于模型发起的前台命令，后续适配以每次实际协商的能力为准。

| 引擎 | 依据 | 首版 |
| --- | --- | --- |
| Pi 1.7.0 | [现有驱动](../crates/agent_pi/src/driver.rs) 发出 clear_queue 和 abort。[RPC 的 abort_bash](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/rpc-commands.md#abort_bash) 在下述试验中未停止模型调用。[扩展可包装内置工具](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/extensions.md#overriding-built-in-tools)。 | 仅已注册并握手成功的 Bash 调用支持单条停止。其他情况只提供整轮停止。 |
| Codex 0.177.3 | [现有驱动](../crates/agent_codex/src/driver.rs) 使用 turn/interrupt。[App Server](https://developers.openai.com/codex/app-server/) 的 command/exec/terminate 需要独立 command/exec 的 processId。本机生成的协议 schema 也要求该字段。不能用会话里的命令条目 ID 代替。 | 整轮停止。 |
| Claude Code 2.1.339 | [现有驱动](../crates/agent_claude/src/driver.rs) 发送 interrupt。[SDK 的 stopTask](https://code.claude.com/docs/en/agent-sdk/typescript) 面向有 taskId 的后台任务。 | 整轮停止。 |
| OpenCode 2.4.5 | [现有驱动](../crates/agent_acp/src/driver.rs) 使用 [ACP 的 session/cancel](https://agentclientprotocol.com/protocol/v1/prompt-turn)。[terminal/kill](https://agentclientprotocol.com/protocol/terminals) 用于客户端托管的终端，当前接入未托管这些命令。 | 整轮停止。 |

## 隔离探针

真实 Pi CLI，临时工作目录和扩展，本地模拟模型按固定顺序调用 Bash 再回复。用例为 `echo START; sleep 2; echo FINISHED`。本次没有调用真实服务商，其他三套引擎仅核对协议和现有驱动。

| 操作 | 实际观察 |
| --- | --- |
| 收到第一段输出后发送 abort_bash | RPC 返回成功，约 2.02 秒后仍输出 FINISHED，退出码 0。 |
| 发送 abort | 整轮结束，stopReason 为 aborted。 |
| 临时扩展包装 createBashTool，合并原信号和单次 AbortController，约 400 毫秒触发 | 约 0.41 秒返回 Command aborted，模拟模型仍能正常完成本轮。 |
| 临时工具钩子设置 timeout 为 1 秒 | 约 1.02 秒返回超时，保留 START，模拟模型可以继续。 |
| 通过临时标记指定调用 ID，命令尾部另写完成标记 | 收到停止后仅看到 START，再等 2.1 秒仍无完成标记。未取消的对照组写出标记。 |

探针证明了这条简单命令的行为。并发隔离、任意子进程的清理和正式应用通信仍须独立验证。

## 接入顺序与验收门槛

1. **调用身份和范围。** 在 [ChatDriver](../crates/agent_core/src/driver.rs) 和 [Stage](../crates/agent_core/src/stage.rs) 增加可选的单调用控制能力，默认关闭。[Session::stop](../crates/peregrine/src/session.rs) 仍专门处理整轮。用会话、运行实例代次、原生 toolCallId 和本次执行令牌共同定位。禁止按命令文本、最近一条或裸 PID 猜测目标。
2. **Pi 执行。** 复用每个 Pi 进程独立的 RPC 管道。启动时开启扩展协议，执行前用异步 select 登记当前 toolCallId 和 Pi 签发的一次性请求 ID。宿主只响应目标行绑定的请求，工具结束后撤销。保留 [现有审批](../crates/agent_pi/assets/peregrine-extension.ts)、用户编辑和拒绝流程，最终执行前重新判断限时。包装器沿用原工具的工作目录、输出、截断和原生取消信号。用户扩展已替换 Bash、自定义了 shell 或缺少兼容能力时不覆盖，降级到整轮入口。
3. **状态收敛。** 每个调用只接收一次有效停止请求。发送成功只表示请求已送出。以执行端最终结果判定已停止、超时或正常结束，先完成的命令照常显示。3 秒没有确认或通道中断则显示待确认，继续接收迟到结果，不自动升级到整轮。忽略旧实例事件。整轮结束与子进程退出分别记录，不能由前者推断后者。历史只重放已记录的事实，不恢复可用的控制令牌。
4. **时间线。** 在 [run_step](../crates/peregrine/src/timeline.rs) 接入原型状态。复用原有输出存储、截断和脱敏规则，不再复制完整命令到诊断日志。停止单条不清空队列，不影响其他会话或并行调用。
5. **验收。** 离线验证分类、计时、审批改写、回放和并发身份。模拟覆盖无回执、重复点击、自然完成竞态、晚到事件和断线。隔离真实 Pi 与已配置模型，核实单条停止和超时后仍能继续、同一原生会话可续聊、并行命令不被误停、子进程不遗留。其他引擎分别验证整轮停止和后续新轮次。最后在单个运行中的应用窗口对照原型检查宽窄窗、分屏、键盘、焦点及动画。按离线、模拟、真实模型分别记录，不混报结果。

## 应用验收

2026-12-14，macOS。以下结果对应接入后的应用。前文的临时探针只用于选型。

### 真实模型与应用窗口测试

[验收测试](../crates/peregrine/src/workspace/command_tests.rs)通过 GPUI 的测试窗口、实际 Session、真实 CLI 和本机已配置的 magpie 网关执行。每个用例使用独立临时 HOME、项目、配置、原生会话目录和应用数据库。不读取已有用户对话。普通停止用例在命令开始后模拟已静默 60 秒，加快提醒测试。实际执行和停止都经过真实引擎。超时用例使用真实时间。

| 用例 | 实测 |
| --- | --- |
| Pi 单条停止 | qoder/dfmodel 运行带有开头和结尾标记的前台 sleep。点击继续等待后切到窄窗，点击停止命令。保留 PG_STARTED，没有 PG_FINISHED，本轮收到 CONTROL_DONE。下一轮收到 CONTROL_NEXT，原生会话引用相同。 |
| Pi 默认超时 | qoder/dfmodel 生成未设置 timeout 的 grep。测试夹具仅暂停隔离项目里该次启动的 grep 来稳定复现慢搜索。约 30 秒后执行端中止搜索，应用显示已超时。收到 SEARCH_DONE 和下一轮 CONTROL_NEXT，原生会话引用相同。检查该 grep 进程已退出。 |
| Codex | 临时配置使用 magpie 的 qoder/dfmodel。验证仅有整轮入口，Enter 不默认确认，Esc 返回等待，明确确认后中断。新一轮收到 CONTROL_NEXT，原生会话引用相同。 |
| Claude Code | 默认路由返回 429。仅在隔离配置中选择已配置的 qoder/dfmodel 后通过整轮停止及下一轮回复。 |
| OpenCode | 使用配置的 magpie 路由，通过整轮停止及下一轮回复。 |

Claude Code 和 OpenCode 的本次测试没有可比较的 session_ref，只核对同一应用对话能发送下一轮并收到指定回复。未验证这两个引擎重启后的原生会话恢复。

### 复合 grep 复查

2026-12-14，在隔离的 GPUI 测试窗口中使用真实 Pi、系统 Bash 和 grep，本地模拟模型只负责固定调用和回复。截图没有显示完整输入，以下用管道等待模拟无输出，不推断原进程的耗时原因。

```sh
echo PG_STARTED; cd /tmp && sleep 90 | LC_ALL=C grep -aoE '.{80}Allow WebSearch.{80}'; echo PG_FINISHED
```

这条命令超过 30 秒仍在运行。实等 60 秒出现静默提醒，测试点击「继续等待」后在窄窗点「停止命令」。约 60.75 秒收到停止结果，保留 PG_STARTED，未输出 PG_FINISHED。记录的 grep 和 sleep 进程都已退出，下一轮仍使用同一原生会话。可按下方隔离要求设置 `COMMAND_AGENT=pi-grep` 复测，模型须原样调用指定命令且不额外设置限时。

同一版另测 `grep -n NEEDLE ./src/probe.txt`。仅暂停测试进程树中此次启动的系统 grep，约 30.09 秒后收到自动超时结果，确认该进程退出，同一会话可继续。这两次都使用本机模拟模型，不测试模型自行选择搜索方式的能力。

### 原生界面和离线测试

- **macOS 验收应用。** 使用独立临时配置、真实 Pi 和本机模拟模型，在同一窗口核对浅色、深色、1440 × 900、900 × 560 和左右分屏。审批通过后开始命令计时。实等 60 秒出现提醒，折叠和展开可用，继续等待后直接按 Enter 没有中断，Tab 聚焦后按 Enter 成功停止并保留部分输出。两个窗格同时运行同名命令且模拟模型给出相同调用 ID，停止右侧后左侧仍运行，随后也可独立停止。修正宽窗计时对齐后重新构建并在原生窗口点击验证。验证完毕退出临时模拟实例。
- **离线与回归。** 核心和四个引擎的 Rust 库测试通过 76 项。应用库开启 ui-test 后常规测试通过 414 项，另有 72 项默认忽略，前述真实模型用例另行显式启用。覆盖取消凭据不入日志、旧调用 ID 复用、并行调用、重复停止、正常完成、无回执和迟到结果。Node 策略测试通过 2 项，覆盖命令分类、用户时长要求、显式限时、自定义工具与审批改写。
- **限制。** 默认限时只覆盖白名单内的本地搜索，未知路径、复杂 shell 语法和自定义 Bash 保持保守处理。对用户时长要求的识别基于常见中英文表达。未对任意脱离原进程组的后台进程作退出保证。

### 回归命令

```sh
cargo test -p agent_core -p agent_pi -p agent_codex -p agent_claude -p agent_acp --lib
cargo test -p peregrine --features ui-test --lib -- --test-threads=3
node --test crates/agent_pi/tests/command-control.test.mjs
```

真实测试为显式启用项。使用独立 HOME，创建标记文件 `.isolated-smoke`、项目 `project/` 和该 HOME 下的 `PEREGRINE_DATA_DIR`，相关 CLI 配置、会话和 XDG 目录全部隔离。分别设置 `COMMAND_AGENT` 为 `pi`、`codex`、`claude`、`opencode` 或 `timeout`，运行 `cargo test -p peregrine --features ui-test --lib real_command_control -- --ignored --nocapture`。超时用例还需要夹具提供 `project/src/probe.txt` 并使本次 grep 持续超过 30 秒。不要对已有用户进程做暂停操作。
