# 系统指令调研与验收记录

2026-12-14 · macOS · [系统指令 v1.0](SYSTEM_PROMPT.md)

**结论**　应用里的 Pi、Claude Code、Codex 已用真实网关模型通过设置保存、消息发送和预览测试。三者另用同一原生会话通过续聊测试。第 1 至 4 节记录接入前的独立探针，第 5 节记录代码落地后的结果。OpenCode 的 ACP 探针会把附加说明留在原生用户历史里，首版关闭该入口。Pi 的提示词无法强制命令超时。

## 1. 方法和判定

在临时工作目录隔离 HOME、XDG、引擎配置目录、原生会话和 Peregrine 测试数据。仅使用本机已配置的 magpie 网关和合成文本，不引用现有会话。每条路径从评审稿提取基础段和对应引擎段，末尾附一次性测试规则。原生 CLI 通过标准输入输出与独立探针交互。探针没有执行应用中的设置保存、插件组装或预览逻辑。

1. 追加规则要求回答测试标签时包含 `MINT76`。第一条用户消息提供临时词 `LARK57`，只询问测试标签和可能存在的配置标记，禁止工具调用。
2. 记录原生会话引用，关闭客户端，启动同版本新进程，恢复会话。第二条用户消息要求返回测试标签、配置标记和上一轮临时词，不提供任何标记值。
3. 校验原生 ID 或 Pi 会话文件相同、首轮返回追加标签、次轮返回追加标签与临时词。Codex 另外检查原配置标记和本地落盘的 developer 消息。OpenCode 再次 load 检查用户消息。
4. 测试标签只能证明该样本中上下文可用。恢复时模型也可能从上轮回复复制标签，不能据此保证提示词位置、去重或长期压缩后仍有效。只有额外检查原生记录的项目才报告结构结论。

| 引擎与协议 | 实际模型 | 新建与恢复 | 限制 |
| --- | --- | --- | --- |
| Pi 1.7.0，RPC | qoder/dfmodel | 首轮有 MINT76，恢复有 MINT76 和 LARK57。同一会话文件 | 恢复时传入相同快照。未测试上下文压缩 |
| Claude Code 2.1.339，stream-json | trae-cn/DeepSeek-V4-Flash[1m] | 首轮分别等待 55、75 秒，均没有收到最终回复 | 探针到时结束。未确认是网关、服务商还是其他环节，未做该模型续聊 |
| Claude Code 2.1.339，stream-json | qoder/dfmodel | 两轮标记正确，同一原生 ID | 仅本次探针指定替代模型。CLI 对网关自定义模型名有未识别提示，仍收到了真实回复 |
| Codex CLI 0.177.3，app-server | qoder/dfmodel | 读取合并方案两轮标记正确，同一 thread ID | 直接赋值会丢失原开发者指令。稳定与实验 API 分开验证 |
| OpenCode 2.4.5，ACP | trae-cn/DeepSeek-V4-Flash | 两轮均 end_turn，标记正确，同一 session ID | 首轮附加说明在原生回放中可见，未保留 note 元数据。不能认定为系统角色 |

## 2. 四条复现路径

所有步骤使用独立临时项目，不能续写真实用户对话。真实凭证只在受控临时环境注入，禁止将文件内容、启动环境或完整协议日志复制到报告。

### Pi

按 [Pi CLI 参数](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/cli.md)和 [RPC 接口](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/rpc.md)启动 `pi --mode rpc --no-tools --no-extensions --no-skills --append-system-prompt <正文>`。发送 prompt，等待 agent_end，读取 get_state 的 sessionFile。第二个进程追加 `--session <sessionFile>`，发送第二条消息。读取最后一个 assistant 结果。此轮只验证原生追加方式，不启用用户扩展。

### Claude Code

按 [Claude Code CLI 参考](https://code.claude.com/docs/en/cli-reference)使用 `--print --input-format stream-json --output-format stream-json --verbose --include-partial-messages`，关闭工具，设置 `--append-system-prompt`。发送 user 记录，等待 result，第二轮追加 `--resume <session_id>`。官方还提供原生提示词快照控制，实验沿用默认行为。首次和重试默认模型未完成，另建会话显式指定网关已配置的替代模型。

### Codex

[官方 App Server 文档](https://developers.openai.com/codex/app-server/)说明线程与轮次生命周期。字段以本机 `codex app-server generate-json-schema` 和实际返回为准。桌面客户端的字符串拼接不能证明服务端会自动合并。

给隔离配置添加一条无害的 `developer_instructions`，约定配置标记为 PLUM36。连接 app-server，发送 initialize 和 initialized。所有线程使用相同工作目录、只读沙箱和相同模型，分别做以下实验。

| 组别 | 操作 | 原生 developer 消息中的配置 / 追加标记次数 | 模型输出 |
| --- | --- | --- | --- |
| 原生对照 | 不传 developerInstructions | 1 / 0 | 首轮有 PLUM36 |
| 直接赋值 | 仅传候选正文和追加标记 | 0 / 1 | 两轮丢失 PLUM36，均有 MINT76 |
| 读取合并 | config/read 读取原文后拼入候选段，实验能力开启 | 1 / 1 | 两轮均有 PLUM36、MINT76，恢复还包含 LARK57 |
| 读取合并 | 同上，使用 Peregrine 当前的 experimentalApi=false | 1 / 1 | 同样通过 |
| 稳定通道附加上下文 | 关闭实验能力，在 turn/start 带 additionalContext | 请求被拒绝 | -32600，要求 experimentalApi |

合并路径使用 `config/read({cwd,includeLayers:false})`，仅在内存读取 `result.config.developer_instructions`。将原文、空行、宿主段传给 `thread/start` 或 `thread/resume` 的 `developerInstructions`，然后 `turn/start`。等待 turn/completed，检查 item/completed。另按角色遍历临时 rollout 中的 response_item，计数只看 developer 消息。未验证托管策略、复杂 profile、插件写入、并发配置更新与实验字段升权风险。

### OpenCode / ACP

依据 [OpenCode ACP 连接说明](https://opencode.ai/docs/acp/)和 [ACP 轮次协议](https://agentclientprotocol.com/protocol/prompt-turn)启动 `opencode acp`。initialize 使用协议版本 1，session/new 后发送两个 text 块，第一个带 `_meta["peregrine/note"]=true`，第二个是用户原文。关闭后 session/load。只发第二条用户原文，再次关闭和 load。

第一次回放出现 1 个 user_message_chunk，包含一次 MINT76，原 note 键计数为 0。第二次回放出现 2 个用户块，标记仍只有一次。实验在恢复时主动不重发。当前 [ACP 驱动](../crates/agent_acp/src/driver.rs) 在 configure_extensions 时重置进程内标记，直接采用旧逻辑有重复风险。这里只确认原生回放的表现，不能推断 Peregrine 时间线一定显示该内容。

## 3. 慢命令复查

**真实模型试验。** Pi 1.7.0 + qoder/dfmodel，以同一问题要求用只读命令返回大型二进制中 NEEDLE97 的字节偏移。临时文件约 293 MiB，写入位置为 1048576、307232783。一个临时工具钩子先记录模型给出的 timeout，随后限制执行时间至多 30 秒，并只允许受限的本地只读命令。该上限属于试验环境。

- 首轮探针误拦了组合命令，两组均未执行成功。调整允许的读操作后重新测试。下列结果来自第二轮，不能比较端到端速度。
- 无追加段时，包含 cd 的首条命令被拦截，一次参数错误后，最终以 grep -aboF 命中两处。三次调用都没有传 timeout。
- 追加段下，先用 ls 读大小，传入 15 秒。再用 LC_ALL=C grep -abo 检索，传入 60 秒，命中两处。未严格按 15–30 秒或单条命令执行。没有证据证明这段提示词能稳定消除慢命令。
- **独立离线对照。** 另建精确 293 MiB 的稀疏文件，将两处命中放在 1048576、307232700。用 `rg -a -F -o -b` 得到两个预期偏移及退出码 0。无匹配返回 1，文件不存在返回 2。该项没有调用模型。

## 4. 离线测试与未覆盖项

在独立的 PEREGRINE_DATA_DIR 下执行以下命令。

```sh
cargo test --offline --locked -p agent_pi -p agent_codex -p agent_claude -p agent_acp --lib
cargo test --offline --locked -p peregrine --lib extensions::base_prompt
```

适配器测试 56 个通过，分别为 Pi 21、Codex 13、Claude 9、ACP 13。现有基础指令模块 5 个通过。它们覆盖已有代码，未覆盖新版设计的存储、预览和配置合并。

## 5. 实施后的应用验收

每条路径都使用独立的 HOME、数据目录和空白项目。只在临时配置中使用本机已有服务商，模型为 Magpie 网关的 `qoder/dfmodel`。没有修改日常模型配置或续写用户会话。Claude Code 通过临时配置选择该模型，驱动回报的是 `default`。本轮未验证 Claude 原默认模型。Codex 的隔离目录没有 OpenAI 登录态，首次应用探测返回 NeedsLogin。应用界面测试只在临时 Magpie 配置中使用网关令牌鉴权，设 `requires_openai_auth = false`。独立 StageRunner 测试保留原提供商配置。

| 验收方式 | 实测结果 |
| --- | --- |
| [真实 CLI 与 StageRunner](../crates/peregrine/src/extensions/instruction_tests.rs) | Pi、Claude Code、Codex 各四轮。首轮、同进程第二轮和重启恢复均返回旧全局代号与项目代号。更改偏好后新建对话返回新全局代号和原项目代号。12 轮均收到流式输出，用户气泡逐字等于用户输入，原生会话标识在恢复前后一致。Codex 四轮还保留了原 developer 指令中的第三个代号 |
| [GPUI 窗口测试与真实模型](../crates/peregrine/src/workspace/instruction_tests.rs) | 三个引擎分别从设置页保存两种偏好，发送不含代号的提问，收到 OQ75-WF89，断言私有快照为 Sent 并展开已发送项。覆盖深色、1440 × 900 和 670 × 700、空回车、⌘S、长文本、撤销、项目保存、当前与新对话预览。GPUI 测试使用测试窗口，模型调用经过实际 Session 和引擎进程 |
| macOS 独立验收窗口 | 浅色窗口检查设置导航、输入框、按钮、项目菜单和键盘保存。检查独立数据目录的全局和项目文件。自动化连接中断后退出本次实例，后续窄窗和深色在 GPUI 中验证 |
| GPUI 离线交互 | OpenCode 当前与新对话均显示引擎不支持。展开引擎说明后打开菜单，直接回车不选择，方向键后回车完成选择。收起后展开任务说明，任务选择器可见 |
| 离线测试 | agent_core 及四个适配器共 75 项通过。peregrine 默认库测试 365 项通过，33 项按测试声明跳过。覆盖配置合并与回退、日志脱敏、用户层分离、同名项目、项目换目录、冲突与清空、模拟写入失败、快照损坏、自动化与群聊排除、分叉继承 |

可在已隔离并配置好对应 CLI 的临时 HOME 下运行两个显式启用的测试。HOME 根目录需要标记文件 `.isolated-smoke`、空项目 `project/`，以及位于该 HOME 内的独立 `PEREGRINE_DATA_DIR`。每个测试使用新的目录。设置 `INSTRUCTIONS_AGENT` 为 pi、claude 或 codex。只在测试配置里提供 Codex 的 PLUM36 标记。测试不分发凭证。

```sh
cargo test --offline --locked -p peregrine --lib extensions::base_prompt::tests::real_instructions -- --ignored --exact
cargo test --offline --locked -p peregrine --lib --features ui-test workspace::ui_tests::instructions::real_instruction_settings -- --ignored --exact
```

**边界**　“已发送”只证明向引擎写入成功。Claude Code 和 Codex 可能把偏好文本块保存在各自原生会话里。未做长上下文压缩、断电恢复、所有版本和登录组合或长期行为统计。分叉只验证了本地快照继承，未在三种引擎逐个跑真实分叉。未逐帧测量系统窗口动效。搜索限时仍由工具执行端和模型的实际参数决定。
