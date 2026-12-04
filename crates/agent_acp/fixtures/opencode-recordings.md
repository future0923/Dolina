# OpenCode 录制说明

这些 fixture 是真实 OpenCode CLI 的 ACP 帧，由 `crates/agent_acp/examples/record.rs` 用 `AcpDriver` 驱动录下，测试逐帧重放（`crates/agent_acp/tests/opencode.rs`）。版本号和行为以这里的录制为准，不沿用 Antumi 的结论。

## 环境

- OpenCode `@opencode/cli` 2.4.4（`agentInfo.version` 同），协议版本 1；录于 2026-12-04，macOS。
- 配置与数据完全隔离：`XDG_CONFIG_HOME`、`XDG_DATA_HOME`、`XDG_STATE_HOME`、`XDG_CACHE_HOME` 都指向 `/tmp/peregrine-acp/rec-iso/*`，不读写用户的 OpenCode 配置、登录和会话。
- 项目目录 `/tmp/peregrine-acp/rec-project`，附加目录 `/tmp/peregrine-acp/other`。
- 模型：
  - **模拟**：`OPENCODE_CONFIG_CONTENT` 加一个 `mock` 服务商（`@ai-sdk/openai-compatible`，`baseURL` 为 `http://127.0.0.1:8798/v1`），指向 `PORT=8798 node dev/mock-openai.mjs`。提示里的 `[qa:think]` 先流式思考，`[qa:reply]` 只回文字，`[qa:slow]` 慢速长回复（用于停止）；其余提示先调一次 shell 或写文件工具再回答。
  - **真实**：`opencode-free*` 用 OpenCode 自带的默认免费模型（录制时为 `opencode/seaglass-alpha-free`），无需登录、不用任何密钥。
- Peregrine 的三种模式通过同一个 `OPENCODE_CONFIG_CONTENT` 注入的 `peregrine-readonly`、`peregrine-auto`、`peregrine-bypass` 三个 Agent 实现（`opencode_config`），录制时与模拟服务商的配置合并。

```sh
. /tmp/peregrine-acp/rec-env.sh   # 隔离 XDG、PEREGRINE_OPENCODE_BIN、mock 服务商
cargo build -p agent_acp --example record
./target/debug/examples/record crates/agent_acp/fixtures/opencode-session.jsonl \
  --cwd /tmp/peregrine-acp/rec-project --model mock/mock --decide allow \
  --queue "[qa:reply] 排队的第二条消息" -- "[qa:think] 看看当前目录" "写一个文件"
```

录制器参数：`--model`、`--decide allow|deny:理由`、`--queue`（第一轮运行中发送）、`--cancel-after 毫秒`、`--resume 会话ID`（配 `--load` 强制走 load）、`--mode readonly|bypass`、`--dirs A,B`。

## 替换规则

写文件时逐行替换，测试只依赖替换后的值：

- 会话 ID `ses_…` 按出现顺序换成 `ses_0001`、`ses_0002`…
- UUID 换成 `00000000-0000-4000-8000-00000000000N`。
- 项目目录（含 `/private` 前缀）换成 `/work/repo`，附加目录换成 `/work/extraN`，主目录换成 `/home/user`。
- 每条记录的 `at` 改为相对录制开始的毫秒数。
- 图片字节在驱动写日志前已剥离（本组录制未用到图片）。

## 文件

| 文件 | 模型 | 覆盖 |
| --- | --- | --- |
| `opencode-session` | 模拟 | 新建会话、思考、命令审批允许、运行中排队、写文件 |
| `opencode-deny` | 模拟 | 拒绝并附理由，理由作为下一条消息发出 |
| `opencode-cancel` | 模拟 | 停止：`session/cancel` 后本轮以 `cancelled` 结束 |
| `opencode-resume` | 模拟 | `session/resume` 恢复，不回放历史 |
| `opencode-load` | 模拟 | `session/load` 恢复，响应前回放 16 条历史更新 |
| `opencode-lost` | 模拟 | 恢复一个不存在的会话 |
| `opencode-readonly` | 模拟 | 只读 Agent：写工具对模型不可见，工具调用失败 |
| `opencode-bypass` | 模拟 | 全部放行：不发审批请求 |
| `opencode-dirs` | 模拟 | `additionalDirectories` 进入 `session/new` |
| `opencode-free` | 真实免费模型 | 流式回复、思考、真实审批运行 `echo PEREGRINE_OK`，记住口令 `FALCON_AMBER_42` |
| `opencode-free-resume` | 真实免费模型 | 新进程 resume 上一个会话，正确答出口令 |
| `opencode-free-stop` | 真实免费模型 | 长回复中停止，约 20ms 后返回 `cancelled` |

## 观察到的行为（2.4.4）

- `initialize` 声明 `loadSession` 和 `sessionCapabilities.resume`、`additionalDirectories`；`authMethods` 有 `opencode-login`，`authenticate` 返回 `{}`。
- 每个会话打开后都会发一次 `available_commands_update`，列出斜杠命令（如 `init`、`review`），驱动存进 `ChatState.commands`。OpenCode 还会读 `~/.agents/skills` 这类不受 XDG 控制的全局技能目录，所以录到的命令列表里带有录制机器上的技能名（`browser`、`querycraft` 等），测试不依赖这些条目。
- `session/new` 返回 `configOptions`（`mode`、`model`、`thought_level`）；`thought_level` 只列当前模型支持的档位，其他模型的档位要切换后才知道。
- `session/load` 在响应前把整段历史作为 `session/update` 回放，没有结束标记；`session/resume` 不回放。驱动在就绪前丢弃这些回放，不进日志、不生成条目。
- 恢复不存在的会话返回 `-32602`，消息含 `session not found`，驱动报告会话丢失，不自动新建。
- 拒绝审批后工具标为 `failed`，本轮以 `stopReason: cancelled` 结束；拒绝理由只能作为下一条用户消息送达。
- 只读 Agent 下写工具不出现在模型的工具列表里，模型调用会直接失败，不会发审批请求；驱动仍保留自动拒绝写入的兜底。
- 服务商连不上时 OpenCode 无限重试，并在更新的 `_meta["opencode/retry"]` 报告；驱动按轮只提示一次。
- 运行中再发 `session/prompt` 不会插话（`_meta.steering` 未使用），所以 Peregrine 自己排队，本轮结束后再发。
- 用 `OPENCODE_DB=:memory:` 启动的进程不会在历史里留下会话，模型目录探测用这种方式。它也等候这次会话的 `available_commands_update`；原生窗口实测在首条消息前输入 `/` 已能看到真实命令目录。
- OpenCode 会启动后台服务；录完要在同一组 XDG 环境下运行 `opencode service stop`。

## 没录到的

- 需要登录（`-32000`）和版本过旧只有离线测试，没有真实录制。
- 真实停止后进程迟迟不退、被宽限期终止的情形只有离线测试。
- 计划（`plan` 更新）在本组录制里没有出现，由 `tests/edges.rs` 的脚本帧和 `dev/mock-opencode-acp.mjs` 的原生窗口验收覆盖，不算真实模型验收。
