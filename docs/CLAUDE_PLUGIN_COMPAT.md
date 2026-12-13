# Claude 插件兼容：命令、子 Agent、钩子

路线图 P-10 中 Claude 插件部分的技术设计，属于 M5。P-10 的 Magpie 兼容清单和 Peregrine 自有市场见 [EXTENSION_ROADMAP.md](EXTENSION_ROADMAP.md#41-插件平台p)。插件安装和市场的现有行为见 [EXTENSIONS.md](EXTENSIONS.md) §9，清单和扩展点见 [PLUGIN_PLATFORM.md](PLUGIN_PLATFORM.md)。涉及界面的部分按 AGENTS.md 先补统一原型并交用户审核（§9）。

**M5 验收（路线图）：** Claude 插件的命令和子 Agent 能用；兼容清单里每个包都有自动测试。

## 1. 现状

| 部分 | 现在的行为 | 位置 |
|---|---|---|
| 安装 Claude 插件 | 读 `.claude-plugin/plugin.json`、`skills/`、`.mcp.json` 和纯文本 `commands/`。读取预执行命令、`agents/` 和 `hooks/`，逐项列入安装清单 | [catalog.rs](../crates/peregrine/src/extensions/catalog.rs) |
| 安装和更新确认 | 同一个确认清单：列出技能、MCP 命令或网址、斜杠命令和「跳过」项，更新时另列旧版里被替换的 MCP；确认后装入新的不可变快照 | `crates/peregrine/src/extensions/settings.rs:2489` |
| 斜杠命令 | 宿主统一的斜杠入口：手动技能和原生清单的 `slashCommands` 在用户发送时展开；模板上限 8 KB，别名只许小写字母、数字、横线；和当前 Agent 原生命令同名时原生命令优先 | `crates/peregrine/src/plugins/declarative.rs:266`、`:138`、`:98` |
| 每次对话的扩展目录 | 阶段目录 `ext/` 下生成 MCP 桥接配置和技能；Claude Code 对话另写一个 `peregrine-session` 插件，经 `--plugin-dir` 传入 | `crates/peregrine/src/extensions/mod.rs:742`、`crates/agent_claude/src/lib.rs:358` |
| OpenCode 配置 | 经 `OPENCODE_CONFIG_CONTENT` 加入 Peregrine 的三档主 Agent；只读档 `subagent: deny`，自动档 `subagent: ask` | `crates/agent_acp/src/opencode.rs:147` |
| Codex 配置 | `thread/start` 的 `config` 覆盖 `mcp_servers`，开场说明走 `developerInstructions` | `crates/agent_codex/src/driver.rs:1040` |
| Gemini 配置 | 对话进程用用户自己的 Gemini 目录。只有列模型目录的探测进程用临时 `GEMINI_CLI_HOME` | `crates/agent_acp/src/gemini.rs:87`、`:197` |
| 子 Agent 输出 | Claude Code 的 Agent/Task 调用和 OpenCode 的插件子 Agent 调用显示独立时间线条目。调用名称与配色信息随阶段记录重放 | `crates/agent_claude/src/driver.rs:632` |
| 原生清单的 `subagents` | 保留名，清单里出现即拒绝 | `crates/peregrine/src/plugins/registry.rs:73` |

## 2. 官方插件实际用到的格式

统计自 `anthropics/claude-plugins-official` 提交 `97d4867`（2026-12-08），`plugins/` 43 个、`external_plugins/` 14 个包。

**命令（33 个文件）：**

| 用法 | 文件数 | 备注 |
|---|---|---|
| `description` | 33 | |
| `argument-hint` | 22 | |
| `allowed-tools` | 14 | 如 `Bash(git add:*)`，Claude Code 在这条命令内免询问 |
| `arguments` | 13 | 具名参数，如 `arguments: system target_stack`，正文用 `$system` |
| `disable-model-invocation`、`hide-from-slash-command-tool` | 各 2 | 禁止模型自己调用 |
| `$ARGUMENTS` | 14 | |
| `$1`… 位置参数 | 2 | |
| `${CLAUDE_PLUGIN_ROOT}` | 17 | 引用包内脚本、参考文件 |
| `` !`命令` `` 预执行 | 2 | `commit-commands`：发送前跑 `git status`、`git diff HEAD` 等，把输出填进提示词 |
| `@路径` 引用文件 | 2 | |

- 最大 20.6 KB，11 个超过现在的 8 KB 上限；单包最多 13 个（`code-modernization`）。
- 都在 `commands/` 第一层，没有子目录。`clean_gone` 带下划线，不符合现在的别名规则。

**子 Agent（48 个文件）：** 正文是系统提示词。frontmatter 有 `name`、`description`（各 45）、`model`（37，`inherit` 23、`sonnet` 11、`opus` 3）、`tools`（36，如 `Read, Glob, Grep, Bash`）、`color`（30）、`effort`（20）、`omitClaudeMd`（14）、`maxTurns`（3）、`initialPrompt`（1）。最大 16.5 KB，单包最多 17 个（`claude-security`）。

**钩子（8 个 `hooks/hooks.json`）：** 30 条全是 `type: "command"`，命令大多是 `${CLAUDE_PLUGIN_ROOT}/hooks/…` 下的脚本。事件分布：`PostToolUse` 10、`Stop` 5、`SessionStart` 4、`UserPromptSubmit` 3、`PreToolUse` 2、`PostToolUseFailure` 2、`UserPromptExpansion` 2、`StopFailure` 1、`PermissionRequest` 1。`ralph-loop` 靠 `Stop` 钩子拦下结束、让 Agent 继续做；`security-guidance` 的 `SessionStart` 会装 Python 依赖，超时设为 180 秒。

## 3. 各 Agent 怎么接

| Agent | 命令 | 子 Agent | 钩子 |
|---|---|---|---|
| Claude Code 2.1.339 | 宿主展开（§5） | 原生：按插件生成过滤后的插件目录，`--plugin-dir` 传入（§6.1） | 宿主执行发送前和启动事件；其他事件交给 Claude Code（§7） |
| OpenCode 2.4.5 | 宿主展开 | `OPENCODE_CONFIG_CONTENT` 的 `agents`，`mode: "subagent"`（已用 `opencode debug agents` 验证，§6.2） | 宿主代跑 `UserPromptSubmit`、`SessionStart` |
| Codex 0.174 | 宿主展开 | `thread/start` 的 `config.agents` 加角色，角色文件写 `developer_instructions`（已用真实模型验证，§6.3） | 同 OpenCode |
| Gemini 0.72 | 宿主展开 | 每个对话一个叠加的 `GEMINI_CLI_HOME`，在其中的 `.gemini/agents/` 写子 Agent（已用真实模型验证，§6.4） | 同 OpenCode |
| Pi 1.7 | 宿主展开 | 不支持 | 同 OpenCode |

命令一律由宿主展开，包括 Claude Code：入口、范围检查、预执行命令的确认都只有一套。代价是 `allowed-tools` 不生效，Claude Code 照当前权限档询问（§5.3）。

## 4. 安装和存储

安装时解析三类文件，结果存在插件记录上（`Plugin` 新增 `claude` 字段，空时不序列化）。正文不进 `library.json`，用到时从不可变的安装快照 `<data_dir>/plugins/<id>/<sha>/` 读。

| 字段 | 内容 |
|---|---|
| `commands[]` | `name`、`description`、`hint`（来自 `argument-hint`）、`arguments`（具名参数）、`file`、`inline`（预执行命令原文，按出现顺序） |
| `agents[]` | `name`、`description`、`file`、`tools`（原样保存）、`readOnly`（`tools` 存在且不含 `Write`、`Edit`、`MultiEdit`、`NotebookEdit`、`Bash`） |
| `hooks[]` | `event`、`matcher`、`command`、`timeout` |
| `hooksOn` | 钩子开关，默认关 |

**解析规则：**

- 名称取 `name` 或文件名，只许小写字母、数字、`-`、`_`，最长 64。`commands/` 和 `agents/` 下的子目录不读。
- 命令和子 Agent 正文上限 32 KB，每类每包最多 32 个。
- 钩子来自 `hooks/hooks.json`，或 `plugin.json` 的 `hooks`（对象或包内路径）。只收 `type: "command"`。
- `plugin.json` 里自定义的 `commands`、`agents` 路径按包内相对路径读，越出包目录的报错。
- 解析不了的单项跳过，写进确认清单已有的「跳过」项，其余照装。原来整类的「不加载 commands」等三条改成逐项说明，例如「子 Agent `x`：缺少 description」「钩子 `Stop`：Claude Code 以外的 Agent 不运行」。

**更新：** 沿用现有的更新确认清单。预执行命令和钩子命令逐条列出，和旧版不同的标「有变化」；钩子命令或其所在的包快照有变化时，更新后钩子回到关闭。命令和子 Agent 正文的变化不单独提示。

**卸载** 会移除命令、子 Agent 和钩子，保留插件数据目录 `<data_dir>/plugins/<id>/data/`（§5.2 的 `CLAUDE_PLUGIN_DATA`）。清理选项见[路线图 §7](EXTENSION_ROADMAP.md#7-已定范围与后续事项)。

## 5. 命令

Claude 命令接入现有斜杠入口，命令名取 Markdown 文件名。含本机预执行命令的包需要勾选确认。带独立上下文、命令级钩子或禁止用户调用的命令列入「跳过」。升级前安装的插件需重新读取安装清单，才能纳入子 Agent、钩子和预执行命令。混合包优先使用 Peregrine 原生清单。

### 5.1 入口和名称

- 并入 `slash_entries` 和 `resolve_slash`，和原生清单的斜杠命令共用范围检查：插件停用、不在当前项目范围、被本对话关闭时不显示，发送时再核对一次。群聊不提供。
- 每个命令有两个名字。全名 `插件名:命令名`（Claude Code 的写法）总是可用。短名 `命令名` 只在没有重名时提供：和其他插件重名时双方都只留全名，和当前 Agent 原生命令重名时原生命令优先（现有规则）。`resolve_slash` 现在用 `valid_id` 拦掉带 `:` 的名字，要放宽。
- `argument-hint` 作为输入提示；没有时用现在的「可补充任务说明，确认后发送」。
- 只有用户能触发。`disable-model-invocation`、`hide-from-slash-command-tool` 记下但没有额外效果。
- 不进命令面板和菜单，安装清单标「只能用 /」（原型已有）。

### 5.2 展开顺序

用户发送 `/名称 参数` 时：

1. 从快照读正文，去掉 frontmatter。
2. 按出现顺序运行已确认的预执行命令（§5.4），输出放进对应位置。
3. 只在模板原文上做替换，命令输出和用户参数里的 `$…` 不再展开：
   - `${CLAUDE_PLUGIN_ROOT}` → 快照的绝对路径；`${CLAUDE_PLUGIN_DATA}` → 插件数据目录（不存在时创建）。
   - `$ARGUMENTS` → 用户输入的整段参数。
   - `$N` 或 `$ARGUMENTS[N]` → 按 shell 引号规则切分，从 `$0` 取第一个参数。缺少对应参数时，位置占位符保留原文，具名占位符展开为空。[Claude Code 参数规则](https://code.claude.com/docs/en/skills#available-string-substitutions)
   - `arguments` 声明的具名参数按位置对应，`$名称` 替换成对应值。
4. 正文没有任何参数占位符时，参数接在末尾，和现在一样。
5. `@路径` 原样保留，由 Agent 自己读文件。

展开结果沿用现有插件斜杠命令的发送流程，作为普通用户消息发给 Agent。展开后的正文上限为 256 KiB，附件记录在展开后接回正文末尾。

### 5.3 不沿用的字段

| 字段 | 处理 | 原因 |
|---|---|---|
| `allowed-tools` | 忽略，安装清单提示「不沿用免询问的工具授权」 | 权限只跟当前对话的权限档走 |
| `model` | 忽略 | 模型由对话决定，`sonnet`、`opus` 在其他 Agent 上没有对应 |

### 5.4 预执行命令

`` !`命令` `` 在用户的电脑上运行，按本机命令对待：

- 安装和更新确认清单逐条列出原文，和 MCP 启动命令同等对待：确认安装即允许运行。
- 只运行确认过的安装快照里的原文。参数替换在运行之后，用户参数进不了命令。
- 用 `/bin/sh -c` 在对话的项目目录运行，环境变量和项目 MCP 同一规则：不带模型密钥。每条最多 10 秒，输出最多 16 KB，超出截断并注明。
- 失败或超时时，把退出码和错误输出放进该位置，消息照常发出，由 Agent 判断。

## 6. 子 Agent

**通用规则：**

- 跟插件的范围和本对话的开关走，群聊不提供。在对话启动 Agent 时确定，中途开关插件要到新对话或 Agent 重启后生效。
- 子 Agent 的权限只能比所在对话更严。`readOnly` 的子 Agent 必须能落实「不能写」，落实不了就不给这个 Agent 加载，安装清单写明原因。
- `model`、`effort`、`color`、`maxTurns` 等只有 Claude Code 认，其他 Agent 一律沿用当前对话的模型。
- 非 Claude Code 的 Agent 里，名称加插件前缀（插件 ID 的点转成横线，再接 `-名称`），避免和 Agent 自己的子 Agent 撞名；正文里的 `${CLAUDE_PLUGIN_ROOT}`、`${CLAUDE_PLUGIN_DATA}` 先替换成绝对路径。

### 6.1 Claude Code

每个启用的插件在阶段目录生成 `ext/claude-plugins/<插件ID>/`，再加一个 `--plugin-dir`：

- `.claude-plugin/plugin.json` 重写，只留 `name`、`version`、`description`；钩子开着时加上 `hooks`。
- 将审核过的子 Agent 定义和所需的包内资源复制到阶段目录。只生成或复制本次允许加载的贡献。钩子关闭时，阶段目录不包含可被 Claude Code 发现的钩子清单。
- 子 Agent 由 Claude Code 按 `插件名:名称` 注册。根据当前对话权限和支持字段生成 frontmatter。`${CLAUDE_PLUGIN_ROOT}` 指向生成的目录。

**验证：** Claude Code 2.1.339 的离线校验通过了阶段清单。隔离对话用真实模型调用 `team-review:code-reviewer`，收到夹具指定的结果。原生驱动使用 `task_started` 和 `task_notification` 更新任务状态、结果和耗时。

### 6.2 OpenCode

在 `opencode_config` 里和 Peregrine 的三档主 Agent 一起加：

```json
{ "agents": { "pr-review-toolkit-silent-failure-hunter": {
  "description": "…", "mode": "subagent", "system": "<正文>",
  "permissions": [ … ]
} } }
```

- 提示词字段是 `system`。用 OpenCode 2.4.5 实测，`prompt`、`instructions`、`systemPrompt` 都会被丢弃。
- `permissions` 以自动档为底（`edit` allow、`shell` ask、`external_directory` ask），再加 `subagent` deny 防止嵌套。`tools` 里没有写文件类工具时 `edit` deny，没有 `Bash` 时 `shell` deny。
- 只读档的主 Agent 已经 `subagent: deny`，只读对话里调不了子 Agent。

**验证。** OpenCode 2.4.5 通过 `debug agents` 识别注入的子 Agent 和 `system` 内容。原生应用在「自动」和「全部放行」两档使用真实 Big Pickle 模型调用 `team-review-code-reviewer`，子 Agent 均返回 `PG_M5_CHILD_OK`。「全部放行」会话的原生记录确认主 Agent 为 `peregrine-bypass`，调用未发出审批请求。

ACP 上的工具 `completed` 可以只代表子 Agent 已启动。此时用 OpenCode 返回的子会话 ID 关联输出，核对原生子会话的终止结果后再更新完成状态、耗时和结果。父回合提前结束时，仍继续追踪子会话。

### 6.3 Codex

**配置。**

- 在阶段目录写 `ext/codex-agents/<名称>.toml`，`developer_instructions` 放正文。`readOnly` 或 `tools` 里没有写文件类工具时加 `sandbox_mode = "read-only"`，其余情况不写，沿用对话的沙箱。
- `thread/start` 和 `thread/resume` 的 `config` 里加 `agents.<名称> = { description, config_file }`，不写用户的 `~/.codex`。
- Codex 只能按沙箱限制读写，不能按工具名关掉终端。`tools` 里没有 `Bash` 的子 Agent 在 Codex 里仍能运行命令，命令照常受对话沙箱和审批约束。安装清单在这个子 Agent 的 Codex 一栏注明。

**验证（2026-12-10，真实模型）。** 隔离的 `CODEX_HOME` 只复制了登录凭据，项目目录为空，用户当前配置的模型（`gpt-6.2-sol`），对话为只读沙箱。经 `thread/start` 传入角色 `pg-echo` 后，主 Agent 调用 `spawn_agent`，参数为 `agent_type: "pg-echo"`。子 Agent 按角色文件的 `developer_instructions` 返回了 `PG_CODEX_CHILD_OK`。连字符名称可用，0.174 默认开启的多 Agent 功能不需要额外开关。

**事件和驱动改动。** 实测的事件顺序如下。

1. 父线程上的 `item/started`，`subAgentActivity`，`kind: "started"`，带 `agentThreadId` 和 `agentPath`（模型起的任务名，如 `/root/pg_echo`）。事件里没有角色名，`spawnAgent` 也没有单独的 `collabAgentToolCall` 条目。
2. 子线程自己的 `turn/started`、`item/*`、`turn/completed` 与父线程共用一条连接，用 `threadId` 区分。
3. 父线程上的 `collabAgentToolCall`，`tool: "wait"`，表示主 Agent 在等结果。
4. 父线程上的 `subAgentActivity`，`kind: "completed"`。

驱动按子线程 ID 跟踪调用。收到启动事件后用 `thread/read` 获取 `agentRole`，据此匹配安装清单里的名称和颜色。子线程的最终回复和完成事件更新自己的时间线条目。子线程发起的审批保留原请求 ID，并在标题中显示来源。停止对话时向仍在运行的子回合发送中断。

**应用驱动验收（真实模型）。** 隔离会话使用 `gpt-6.2-astra`、只读沙箱。安装测试插件后，Peregrine 生成角色配置，模型调用 `verify-check`，子 Agent 返回只写在角色正文里的 `PG_CHILD_X917`。测试核对运行后的名称、颜色、完成状态和返回值，并从阶段日志重放核对同一条记录。

### 6.4 Gemini

**加载位置。** Gemini 0.72 只从三处加载子 Agent，分别是项目的 `.gemini/agents/`（项目需受信任）、`$GEMINI_CLI_HOME/.gemini/agents/` 和已安装扩展。写进项目会改用户的仓库，写进 `~/.gemini` 会改用户的全局配置，都不行。

**叠加目录。** 对话启用了带子 Agent 的插件时，每次启动 Gemini 前在阶段目录重建 `ext/gemini-home/.gemini/`，并把 `GEMINI_CLI_HOME` 指向 `ext/gemini-home`。没有插件子 Agent 的对话保持现状，不设这个变量。

- 用户 Gemini 目录下除 `agents` 外的每一项都在叠加目录里建同名符号链接，包括 `settings.json`、`.env`、`tmp/`、`history/`、`projects.json`、扩展和凭据。对话记录写进真实的 `tmp/`，原生续聊和用户在终端里继续该会话都不受影响。
- `agents/` 是真实目录。先为用户自己的每个子 Agent 文件建符号链接，再写插件子 Agent。名称按 §6 加插件前缀，与用户的同名时跳过插件的并在日志记一条。
- `projects.json` 由 Gemini 先写临时文件再改名，新项目第一次登记时，叠加目录里的链接会被替换成普通文件，真实文件不变。Gemini 会在真实的 `tmp/<短名>/.project_root` 写归属标记，之后用户直接运行 Gemini 时，会靠这个标记认回同一个短名。每次启动都重建叠加目录，替换出来的文件不会留到下次。`settings.json` 同理，对话里改的 Gemini 设置不会写回用户文件，与现在不改 Agent 配置文件的规则一致。

**子 Agent 文件。** frontmatter 写 `name`、`description`、`kind: local`，正文照搬。`tools` 按下表换成 Gemini 的工具名，换不了的名称丢弃。Claude 插件没写 `tools` 时不写，沿用 Gemini 的默认（继承全部工具）。

| Claude | Gemini |
|---|---|
| `Read` | `read_file`、`read_many_files` |
| `Glob`、`Grep`、`LS` | `glob`、`grep_search`、`list_directory` |
| `WebFetch`、`WebSearch` | `web_fetch`、`google_web_search` |
| `Bash` | `run_shell_command` |
| `Edit`、`MultiEdit`、`Write` | `replace`、`write_file` |

`readOnly` 的子 Agent 只给读取、搜索和网页类工具，去掉 `run_shell_command`、`replace`、`write_file`。只读对话里不加载插件子 Agent，与 OpenCode 只读档一致。

**验证（2026-12-10，真实模型）。** 临时 `GEMINI_CLI_HOME` 里只放了复制的 `settings.json`、`.env` 和 `agents/pg-echo.md`，项目目录为空，用 `-p` 非交互运行，模型取用户设置里的 `trae-cn/DeepSeek-V4-Flash`。主 Agent 调用 `invoke_agent`，参数为 `agent_name: "pg-echo"`，子 Agent 返回 `PG_GEMINI_CHILD_OK`。这次运行用了 `--skip-trust`，ACP 对话里未受信任的项目能否加载用户级子 Agent，在实现时确认。

**应用驱动验收（真实模型）。** Gemini 0.72 的 ACP 默认策略拒绝测试角色，时间线记录为已拒绝。独立测试配置仅放行 `verify-check` 后，使用 `qoder/dfmodel` 完成实际委派。原配置的 `trae-cn/DeepSeek-V4-Flash` 本次返回 HTTP 429。产品沿用 Gemini 的原生策略。

**时间线。** 驱动从工具参数或 ACP 的委派标题识别角色。ACP 完成事件缺少正文时，在同一原生会话中按工具调用 ID 和角色取回子 Agent 的结果，写入阶段记录。真实模型用例核对了角色名称、颜色、完成状态、结果 `PG_CHILD_X917` 和重放。Gemini 子 Agent 内部工具的交互审批待单独验收。

**原生窗口复核（2026-12-10）。** 重新运行上述两个真实模型用例，将本次阶段记录放入隔离验收实例。在同一窗口用 1440 × 900 和 900 × 720 打开两个历史对话。测试角色均显示青色烧瓶和完整名称 `check`，窄窗优先截断描述。Codex 行显示「✓ 6 秒」，Gemini 行显示「✓ 已完成」。点击折叠和展开后，两条记录都能读到 `PG_CHILD_X917` 及各自的插件、引擎来源。

### 6.5 Pi

Pi 没有子 Agent。安装清单在子 Agent 行注明可用的 Agent，Pi 对话里不出现。

## 7. 钩子

**开关和确认：**

- 钩子默认关闭。安装清单按事件列出每条命令原文，装好后在插件详情里单独打开，打开时再提示它会在本机运行。
- 更新时钩子命令或包快照有变化，钩子回到关闭（§4）。
- 范围、单个对话的开关、群聊规则同子 Agent。

### 7.1 宿主代跑

宿主在普通单聊里处理两个事件。其余事件在安装清单标「仅 Claude Code 对话」。Peregrine 拦不到其他 Agent 自己的工具调用和结束判断，`PreToolUse`、`PostToolUse`、`Stop` 等没法照原意执行。

| Claude 事件 | 时机 | 结果怎么用 |
|---|---|---|
| `UserPromptSubmit` | 发送前，排在 Peregrine 自己的 `prompt.before` 钩子之后 | 退出码 0：标准输出作为附注随消息发给 Agent（`attach_notes`，时间线不显示）。退出码 2，或 JSON 输出 `decision: "block"`：不发送，草稿保留，显示 `reason` 或错误输出。JSON 的 `hookSpecificOutput.additionalContext` 同样作为附注。其他退出码：照常发送并提示钩子出错 |
| `SessionStart` | 启动 Agent 时，`source` 为 `startup` 或 `resume` | 标准输出或 `additionalContext` 加进本次的开场说明 |

- **标准输入：** Claude 格式的 JSON，包括 `session_id`（Peregrine 会话 ID）、`cwd`、`hook_event_name`、`permission_mode`、`prompt` 或 `source`。`transcript_path` 给空字符串，Peregrine 没有 Claude 格式的对话记录。
- **环境：** `CLAUDE_PLUGIN_ROOT`（快照路径）、`CLAUDE_PLUGIN_DATA`、`CLAUDE_PROJECT_DIR`（项目目录），不带模型密钥。工作目录是项目目录。
- **超时：** 用钩子自己的 `timeout`。`UserPromptSubmit` 最长 60 秒，`SessionStart` 最长 30 秒，超时按出错处理，照常继续。
- **`matcher`：** 这两个事件不使用，忽略。
- **不支持的行为字段：** 不把 `async`、`asyncRewake`、`if`、`holdsTools` 等转换成普通同步命令。导入时跳过对应条目并在清单中说明；不加载 `modules`。

### 7.2 Claude Code

钩子开着时，§6.1 的阶段清单内联宿主未接管的已确认钩子。Claude Code 负责触发这些事件，脚本运行环境只传入路径和插件变量。发送前钩子走宿主流程，因此 Claude Code 对话也可以取消发送。

## 8. 权限确认汇总

| 内容 | 安装时 | 更新时 | 运行时 |
|---|---|---|---|
| 命令、子 Agent | 逐条列出名称 | 随更新替换 | 范围和开关检查 |
| 预执行命令 | 逐条列出，确认安装即允许 | 逐条列出并标出变化 | 只跑确认过的快照里的原文 |
| 钩子命令 | 逐条列出；默认关，装好后单独打开 | 有增改就回到关闭 | 范围和开关检查 |
| `allowed-tools`、`model` | 提示不沿用 | — | — |

## 9. 已审核的原型与应用界面

2026-12-09 审核通过，保留「取消发送」。

1. **安装和更新确认清单：** 预执行命令；子 Agent 行注明能在哪些 Agent 用；钩子分组（事件、命令原文、生效的 Agent、默认关闭）；变化标记；不沿用字段的提示。原型现有的插件条目见 `design/peregrine-prototype.html` 的 `commit-commands`、`pr-review-toolkit`。
2. **插件详情：** 钩子开关和打开时的本机运行提示，参照已有的「对话钩子 · 可单独关闭」。
3. **时间线：** 子 Agent 调用的显示，包括进行中、完成和出错，接收 Claude Code、OpenCode、Codex、Gemini 的调用事件。
   每个子 Agent 在安装清单、插件详情和时间线里用同一个图标和颜色。图标按名称和 `description` 里的职责词匹配：错误类用 `Bug`，测试用 `FlaskConical`，类型用 `Braces`，注释用 `MessageSquareText`，简化和重构用 `Scissors`，安全用 `Shield`，审查用 `ScanEye`，探索和查找用 `Search`，都不匹配时用 `Bot`。颜色取 frontmatter 的 `color`（red、orange、yellow、green、blue、purple、pink、cyan），没写时按名称散列到这 8 种颜色之一。
4. **发送：** 输入框上方显示检查托盘和拦截原因。「取消发送」终止正在运行的检查，草稿与附件保留。非拦截错误在时间线提示。

审核入口见 [M5 Claude 插件兼容原型](../design/peregrine-prototype.html?claudecompat=install#claude-compat-install)。

## 10. 测试

按 AGENTS.md 的测试模型选择，验收记录注明用了哪种方式。

2026-12-09 在隔离数据目录完成本轮验收。

- **离线。** 工作区测试覆盖安装快照、斜杠参数、预执行输出、钩子拦截与取消、子 Agent 生命周期和阶段记录。GPUI 测试覆盖 480px 宽的确认弹窗、初始焦点、键盘勾选与确认、取消或拦截后保留草稿。OpenCode 用 `debug agents` 检查配置导入。
- **原生窗口。** 同一个实例里对照宽窗与应用支持的最小窗口，验证安装清单、插件卡片、钩子开启、取消发送、消息拦截和更新。把验收包从 1.0.0 更新到 1.1.0 后，子 Agent 从 6 个增至 7 个，钩子恢复关闭。
- **真实模型。** Claude Code 在隔离项目内通过应用发送插件命令，钩子返回错误后消息继续发送。时间线显示子 Agent 调用出错、重试完成和展开结果。该对话返回了预期的验证 token。OpenCode 用真实 Big Pickle 模型通过「自动」档的一次审批调用插件子 Agent，核对了绿色审查图标、「待审批 → 运行中 → 完成」和展开结果。 「全部放行」档也用真实 Big Pickle 在单独的隔离对话复验。原生记录有运行与完成事件，无审批请求，子 Agent 耗时 2.413 秒。宽窗和窄窗均显示绿色审查图标与「✓ 2 秒」，展开可见任务和 `PG_M5_CHILD_OK`。

**离线单元测试：**

- 解析：frontmatter、名称规则、大小和数量上限、越界路径、钩子的两种来源、逐项跳过的提示。
- 展开：`$ARGUMENTS`、位置参数、具名参数、插件路径变量；参数和命令输出不被二次展开；预执行命令只跑已确认原文；超时和截断。
- 对话准备：Claude Code 插件目录的结构（跳过的条目、钩子开关）、OpenCode 配置 JSON，`readOnly` 的权限落实。Codex 角色文件和 Gemini 叠加目录另有真实模型驱动验收，见 §6.3、§6.4。
- 钩子：用测试脚本覆盖标准输入、退出码 0 和 2、JSON 输出、超时。
- 安装和更新：确认清单列出预执行命令和钩子命令并标出变化；钩子命令有增改时回到关闭。

**逐包兼容测试。** 已固定到[官方仓库提交 `97d4867`](https://github.com/anthropics/claude-plugins-official/tree/97d48671a0c2549d39b604f82d76fbd4e73e9d6a/plugins)。[离线回归](../crates/peregrine/src/extensions/claude_compat_tests.rs)为每个包准备了最小夹具，默认运行；另以原仓库的 8 个包逐包安装验证。两组测试都不执行上游脚本、不调用模型，不代表逐包通过运行时验收。

| 包 | 原包导入结果（命令 / 子 Agent / 支持的钩子） | 覆盖与限制 |
|---|---:|---|
| `commit-commands` | 3 / 0 / 0 | 预执行命令、`clean_gone`、不继承 `allowed-tools` 授权 |
| `pr-review-toolkit` | 1 / 6 / 0 | 六个子 Agent；兼容其中一个未加引号的描述；Claude Code 只读档收紧工具 |
| `feature-dev` | 1 / 3 / 0 | 命令保留子 Agent 引用；OpenCode 生成插件子 Agent 定义并保留编辑和终端限制 |
| `code-modernization` | 13 / 8 / 0 | 具名参数、超过 8 KB 的命令、两段方括号参数提示、`${CLAUDE_PLUGIN_ROOT}`。五种事件的六条钩子均依赖 `asyncRewake`，不执行；未加载钩子模块或插件自定义设置 |
| `hookify` | 4 / 1 / 4 | 宿主负责 `UserPromptSubmit`；其余三个事件只接给 Claude Code |
| `ralph-loop` | 3 / 0 / 1 | `Stop` 仅 Claude Code；命令保留包内脚本引用 |
| `security-guidance` | 0 / 0 / 2 | `SessionStart` 声明 180 秒，宿主仍限 30 秒；保留带编辑工具匹配的 `PostToolUse`。跳过使用 `holdsTools`、`if` 或 `asyncRewake` 的条目 |
| `learning-output-style` | 0 / 0 / 1 | 仅宿主 `SessionStart`；不生成含钩子的 Claude Code 阶段清单 |

重新核验时，使用干净的固定提交 checkout，不会联网更新其中的包：

```sh
PEREGRINE_CLAUDE_PLUGIN_FIXTURES=/absolute/path/to/claude-plugins-official \
  cargo test -p peregrine claude_compat_tests::official_packages -- --ignored --nocapture
```

**后续真实模型验证。** 在隔离目录继续验证兼容清单里的实际插件。Codex、Gemini 的测试角色已通过应用驱动和重放验收，见 §6.3、§6.4。

**应用内验收：** 按 AGENTS.md 在运行中的应用里对照原型走一遍安装、斜杠调用、子 Agent 显示、钩子开关。

## 11. 实现顺序

1. **命令（不含预执行命令）：** 解析、存储、斜杠入口、展开规则、全名和短名。无新界面。
2. **验证：** §6.1–§6.4 的实现前验证已完成，结果见各节。
3. **原型：** §9 的界面补进统一原型，交用户审核。
4. **预执行命令：** 确认清单展示、运行、更新时标出变化。
5. **子 Agent：** 先 Claude Code、OpenCode，再按验证结果做 Codex、Gemini；时间线显示。
6. **钩子：** Claude Code 原生，再做宿主代跑的两个事件。
7. **兼容清单和验收：** 补齐 §10 的测试，更新 EXTENSION_REVIEW 和路线图。

## 12. 待定

| 问题 | 选项 | 倾向 |
|---|---|---|
| `@路径` | 原样保留 / 展开时附上文件 | 先原样保留，看实际效果 |
| Pi 的子 Agent | 不支持 / 在 Peregrine 的 Pi 扩展里实现 | 先不支持 |
| Codex 的钩子 | 宿主代跑两个事件 / 映射到 Codex 自己的钩子配置（0.174 有 `PreToolUse`、`PostToolUse`、`SessionStart` 等事件） | M5 先代跑，之后评估映射 |
| 原生清单开放 `subagents` | M5 / 之后 | Claude 格式稳定后，复用同一套存储和对话准备开放 |
