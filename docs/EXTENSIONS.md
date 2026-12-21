# Dolina 扩展：插件、MCP、技能、知识库、记忆

界面见[统一原型](../design/dolina-prototype.html)里的「设置 → 插件」「设置 → MCP 服务」「设置 → 技能」「设置 → 知识库」「设置 → 记忆」和输入框的扩展入口，入口列在[页面索引](../design/README.md)。以下区分当前已经实现的行为与后续设计，不把原型中的示例数据当作应用能力。

现状、剩余工作、路线图和规范统一见 [EXTENSION_ROADMAP.md](EXTENSION_ROADMAP.md)；本文只写具体行为和数据格式。

## 当前实现

| 设置页 | 可用操作与数据 |
|---|---|
| 插件 | 本地目录、HTTPS Git、Claude/Codex 官方目录及自定义 Git 市场；先核对清单再安装。Dolina JS 工具插件由独立宿主执行，经 MCP 注入当前对话。已打开的市场缓存每天刷新；已装插件可以检查更新或重新确认后回退一个本机版本。电脑控制接已安装的 [Cua Driver](https://cua.ai/docs/cua-driver/quickstart)：只在空闲单聊选窗授权，授权限时、只限该窗；允许读取状态，点击和输入逐次确认。不给 Agent 全桌面或脚本工具。macOS 上 Worker 插件在系统沙箱里运行；插件还可以提供 Agent（ACP）、服务商预设、提交说明、审查意见、交接目标和自动化的触发与动作，见 [M6_DESIGN.md](M6_DESIGN.md)。 |
| MCP 服务 | 添加 stdio 或 Streamable HTTP 服务，握手并读取工具。支持静态密钥和支持公共客户端动态注册的 OAuth 服务，凭据只持久化到 macOS 钥匙串。stdio 可按项目共用或按对话单开，可设置断开后的空闲回收。默认只转发准许的只读工具；用户可对单个服务开启写申请，逐次在对话中批准。可停用单个工具、合并服务、查看最近调用（不记参数）；只读和群聊不开放写操作。 |
| 技能 | 链接或复制 SKILL.md 目录、skills.sh 搜索和安装、索引模式、Agent 自带技能的只读展示，手动技能可用 `/skill:pg-…`。 |
| 知识库 | 支持 Markdown、纯文本、PDF 文本层、DOCX、HTML，以及手动保存的 HTTPS 网页快照。文件夹变化触发增量重建，复用未改文件的切块和向量。全文检索可与本机 BGE、MiniLM 或已确认的供应商嵌入模型结果用 RRF 合并。输入框可用 @ 引用，发送前检索，消息附可查看的出处。以前的对话默认关闭，开启后只查同项目的已记录单聊文字。 |
| 记忆 | Agent 共用的 Markdown 记忆。支持按作用域检索、开场摘要、从对话学习、候选确认、每晚整理与撤销，以及分日活动统计。 |

运行代码在 `crates/dolina/src/extensions/`；`agent_core::Launch` 传送本阶段的扩展清单，各 Agent 适配层不改全局配置。知识库、记忆、操控电脑往对话里注入的部分，以及知识库索引、记忆备份和整理这些后台任务，已改为内置插件（`crates/dolina/src/builtin/`），经插件内核注册，见[插件平台](PLUGIN_PLATFORM.md)。当前桥接以私有阶段文件启动；写审批使用带随机票据的阶段级回环通道，不在文件里接受审批决定。停止会撤销本轮票据，桥接向 stdio 和 HTTP 上游尽力发取消通知；已经发生的副作用不能撤销。调用日志保留 30 天，7 天前 gzip 归档。会话级开关在当前打开的会话保留，安全续聊后生效；全局与项目范围写入本机库。

**仍按后续方案执行：** Cua Driver 在实际桌面上的端到端操作和多平台权限验收；完整向量基准和四类 Agent 的扩展功能真实聊天模型端到端验证。PDF 只提取文字层，不做扫描件 OCR。下文是目标设计；选项名称、参数与当前实现不一致时，以本节和 §5.1.1 为准。

**验收方式：** 五页在 1440/900px 用无头 GPUI 验证；原生 macOS 验收实例用隔离数据走过 MCP 测试弹窗、裸回车不确认、读取工具、切换为对话单开和保存 5 分钟回收，并在新版 900×560 的窗口确认重启后仍保留设置。MCP 权限、作用域、增量索引和候选校验用离线测试。中文改写召回有使用真实的本机 BGE 嵌入模型验证；未发送聊天模型请求，也未替换用户安装的应用。

**一句话：** Dolina 自己做一套类似 magpie 的统一库、本机网关和记忆，不依赖 magpie。注入方式不同：不改各个 Agent 的全局配置，而是在每次对话启动时传入。

## 1. 仿 magpie：照着做哪些，改进哪些

Dolina 自己实现，运行时不读取、不调用 Magpie。参考源码已固定为 [yetone/magpie v0.1.5860](https://github.com/yetone/magpie/tree/v0.1.5860)，提交 `24f0612990774309865102c3fec1388e61a16f87`；与本机安装版匹配。共享工作机的检出在 Dolina 同级 `magpie/`，直接阅读，不需要启动 Magpie，也不需要读取用户的配置和登录数据。

### 源码索引

| 要查的机制 | Magpie 源码证据 | Dolina 的选择 |
|---|---|---|
| 一份库分发给各 Agent | [`library.go` 的 Library / Applied](https://github.com/yetone/magpie/blob/v0.1.5860/internal/library/library.go#L24)、[`sync.go` 的 Sync](https://github.com/yetone/magpie/blob/v0.1.5860/internal/library/sync.go#L275)。记录写入项以便撤销，不覆盖用户自己的同名条目。 | 保留统一库；只生成本对话的清单，不同步改写 Agent 全局文件。 |
| MCP 合并、复用与回收 | [`mcp_hub.go` 的 backendOf / hubKey](https://github.com/yetone/magpie/blob/v0.1.5860/internal/library/mcp_hub.go#L622) 按服务名共享后端、用配置和选中的 OAuth 账号判断重建。[`use` / `done`](https://github.com/yetone/magpie/blob/v0.1.5860/internal/library/mcp_hub.go#L789) 从最后一次调用计空闲；依赖项目工作目录或会话状态的服务可以绕开路由。 | 同项目共用或对话单开，并以最后一个阶段引用释放计空闲；审批、Stop 分开。Magpie 的工具清单缓存与 tools/list_changed 通知可参考，但目前 Dolina 发调用前实时复核。 |
| HTTP MCP 登录 | [`mcp_signin.go` 的 through / SignInServer](https://github.com/yetone/magpie/blob/v0.1.5860/internal/library/mcp_signin.go#L50)，[`mcpauth.go` 的 start](https://github.com/yetone/magpie/blob/v0.1.5860/internal/mcpauth/mcpauth.go#L1355) 与 [Token](https://github.com/yetone/magpie/blob/v0.1.5860/internal/mcpauth/mcpauth.go#L608)。网关统一代转发，支持动态注册或用户自己的 OAuth 客户端；其登录记录是权限为 0600 的 `mcp-signins.json`。 | 支持动态注册和用户登记的客户端。密钥与令牌分别保存在 macOS 钥匙串。 |
| 技能索引 | [`skill_router.go` 的 writeRouter](https://github.com/yetone/magpie/blob/v0.1.5860/internal/library/skill_router.go#L519) 生成 `magpie-skills/SKILL.md`，只汇总适用技能的摘要与正文路径；各 Agent 的 slash 能力另做适配。 | 保留索引与手动技能的分工；由每个对话按项目生成。 |
| 插件安装与运行 | [`library/plugin.go` 的 ProbePlugins / installPlugin](https://github.com/yetone/magpie/blob/v0.1.5860/internal/library/plugin.go#L1227) 检查清单再将部件加入统一库；[`host.go`](https://github.com/yetone/magpie/blob/v0.1.5860/internal/plugin/host.go#L1187) 启动独立 Bun 进程，用 IPC 找到 `spec + tool name` 执行；[`RunTool`](https://github.com/yetone/magpie/blob/v0.1.5860/internal/plugin/tools.go#L63) 为调用设置超时。 | 采用独立宿主 → 工具注册 → MCP 路由的结构，但用内嵌 QuickJS。除 Dolina 自有 ABI，已支持原版 Magpie Calc 的两个工具；不加载任意 npm 包或认证/网关钩子。详见 [脚本插件运行时](PLUGIN_RUNTIME.md)。 |
| 记忆检索和知识 RAG | [`memory/search.go` 的 Search / fuse](https://github.com/yetone/magpie/blob/v0.1.5860/internal/memory/search.go#L50) 将关键词排名与向量近邻做 RRF；[`memembed.Index`](https://github.com/yetone/magpie/blob/v0.1.5860/internal/memembed/memembed.go#L399) 用本机 multilingual MiniLM 按内容哈希复用向量。这是记忆检索的源码证据，不是 PDF/网页知识库的证据。 | 借鉴本机索引、内容哈希和融合；Dolina 把文档切块、出处、知识库启停与记忆的确认/遗忘分开。 |

| magpie 的做法 | Dolina 自己的实现 |
|---|---|
| **统一管理，分发到各 Agent。** `library.json` 里每个 MCP 服务都带 `agents: [...]`；技能放进一个库，再为每个 Agent 生成一份「技能索引」SKILL.md，只写名称、描述和路径，Agent 需要时再读正文。 | 照做：Dolina 自己的库，分成插件、MCP 服务、技能三个设置页。技能索引也是 ACP Agent 没有技能入口时的兜底方案。 |
| **本机网关。** MCP 合并入口为 `/mcp/magpie/hub/<agent>`，有项目变体；不走合并路由的已登录 HTTP 服务可以经 `/mcp/<name>` 中转。 | 照做本机代理（第 5 节）：除了记录调用，还做工具白名单、只读映射、审批和停止。MCP 工具页可以看最近调用。 |
| **同步各 Agent 的配置。** Agent 不同，写入的文件格式也不同；记录已写入的项，只撤回自己的部分。 | Dolina 按对话注入，可按项目和对话开关，不写 Agent 的全局文件。 |
| **OAuth 独立保存。** 登录凭据进私有的 `mcp-signins.json`，不同于库里的静态请求头和环境变量。 | 两种凭据都持久化到钥匙串，不写进 Agent 配置。 |
| **记忆。** Markdown 的 frontmatter 保留范围、来源与状态；支持从对话提炼、定期整理和检索统计。 | 借鉴数据模型和流程（第 8 节）：自动提炼、候选确认、每天整理；统计设计见下文。 |
| **技能索引（skill router）。** 开启后每个 Agent 只装一个 `magpie-skills` 技能，正文逐条列出名称、描述和 SKILL.md 绝对路径；只能斜杠调用的技能另外生成一份带 `disable-model-invocation: true` 的副本。 | 照做，作为技能页的「技能索引」开关，默认开启（第 6 节）。斜杠技能改由 Dolina 自己的斜杠菜单展开，四类 Agent 一个做法。 |
| **MCP 合并（mcp router）。** 开启后 Agent 只看到一个 `magpie` 服务。 | 照做，作为 MCP 页的「合并成一个 dolina 服务」开关：只暴露 `tool_search` 和 `tool_call`，工具多时省上下文。默认关闭（第 5.3 节）。 |
| **插件导入。** `library plugin import <文件夹 \| owner/repo \| git>`，再 `update`、`on/off`。 | 照做，并加上市场：Claude 官方、Codex 官方和自己添加的市场；MCP 用官方注册表，技能用 skills.sh（第 9 节）。 |
| **会话检索。** 可选的 Magpie Sessions MCP 与长期记忆是不同的入口。 | 知识库内置的「以前的对话」也是可选入口，Dolina 用 SQLite FTS5 建索引（第 7 节）。 |
| **候选积压。** 自动提炼结果要有待确认、取代和整理的生命周期。 | 候选默认不注入，须先经用户确认；过期候选归档，仍可回看。 |

## 2. 概念

| 名称 | 是什么 | 怎么交给 Agent |
|---|---|---|
| 插件 | 分发单位：一个文件夹、zip 或 git 仓库，可以同时带技能、MCP 服务和知识库 | 安装后拆成下面几类 |
| MCP 服务 | 工具来源（本机命令或网址） | 经 Dolina 代理注入 |
| 技能 | 一个带 `SKILL.md` 的文件夹 | 按 Agent 支持的方式注入，不支持的用技能索引 |
| 知识库 | Dolina 建了索引的一组文档 | 内置只读 MCP 服务 `dolina-knowledge` |
| 以前的对话 | Dolina 自己的会话日志 | 作为一个内置知识库 |
| 记忆 | 跨对话沉淀的偏好、规则和事实 | 开场写进追加指令，其余通过 `memory_search` 按需查 |

每一项都标明来源，来源决定 Dolina 能做什么：

| 来源 | 谁管理 | Dolina 怎么处理 |
|---|---|---|
| Dolina | Dolina | 可以增删改，按对话注入 |
| Agent 自带（`~/.codex/config.toml`、`~/.claude.json`、`~/.pi/agent/mcp.json`、`~/.codex/skills` 等） | Agent 自己 | 只读展示。Agent 启动时自己会加载，Dolina 不重复注入；遇到同名项时提示 |
| 项目（`.agents/skills`、`.mcp.json`） | 仓库 | 项目被信任后才生效；命令有变化时需要重新确认 |
| 插件 | 插件作者 | 随插件启用、停用和更新 |

## 3. 作用范围

生效范围分三层：**全局默认 → 项目 → 本次对话**。对话开始（以及恢复）时，Dolina 按这三层算出一份生效清单，输入框上的扩展入口会显示数量。

- 在对话中改动开关，**从下一条消息起生效**：Dolina 用 Agent 的原生会话续聊，并带上新的清单。四类 Agent 都支持原生续聊。
- **授权不会自动带走：**
  - **群聊成员**只拿到只读工具：知识库、记忆和以前的对话。
  - **自动化**在保存时固定扩展清单；运行时需要审批的写入工具直接拒绝并记录，与现有的只读失败处理一致。
  - **交接**时，可用的扩展会跟着对话走，但「始终允许」这类授权要在新 Agent 里重新确认。电脑控制每次都需要重新授权。

### 从插件启动有明确范围的对话

声明式插件可在单条 `slashCommands` 上声明可选的 `session`。例如 Test Lab 的 `/test` 使用以下配置。

```json
{"skill":"testlab","server":"testlab","scope":"tests","placeholder":"想测试哪个功能？"}
```

插件页面通过 `Navigation::Draft` 在本项目新对话中填入该命令。宿主校验页面来源、命令归属和服务后显示可移除的行内引用。只有发送成功才记录会话选择，未发送的引用可以直接删除。手动选同一插件命令使用相同流程。普通对话里的同名文字不会启动插件任务。

`scope` 取 `plugin` 或 `tests`。两者均沿用用户已有权限，技能和服务必须属于同一插件，且对当前项目和智能体可用。恢复会话时重新校验。插件任务和普通项目使用同一套委派权限。主智能体可直接派临时成员，子任务沿用主会话权限和插件任务范围，保留角色已有的权限限制。pi 在 `project_inspect` 返回测试目录后检查 `write` 和 `edit`，范围外的审批遵循当前权限模式，完全访问不额外弹窗。命令行和其他智能体仍受各自的权限模式与任务指令约束，不能将会话声明当作完整的文件系统沙箱。

## 4. 每个 Agent 怎么注入和验收

2026-12-07 在本机实测。用一个最小的 echo MCP 服务和一个测试技能验证，测试目录是临时目录，没有改用户配置，也没有续写用户会话。

| Agent | MCP | 技能 | 实测结果 |
|---|---|---|---|
| Codex 0.171 | `thread/start` 的 `config.mcp_servers`（`driver.rs` 已经在传 `config`，见 `crates/agent_codex/src/driver.rs:1008`） | `skills/extraRoots/set` | **无模型：** 使用临时 `CODEX_HOME`。注入后 `skills/list` 里出现测试技能；`mcpServer/tool/call` 按线程调用返回 `ECHO:hi`。`mcpServerStatus/list` 只列全局配置里的服务，不能拿来检查注入是否生效 |
| Claude Code 2.1 | `--mcp-config <json>` | `--plugin-dir <本次对话的插件目录>` | **无模型：** 读到 `system/init` 就结束进程，没有发出模型请求。结果是 `pg-echo connected`，工具为 `mcp__pg-echo__pg_echo`，技能为 `pg-probe:pg-probe-skill`。注意：`--strict-mcp-config` 会连插件里的 `.mcp.json` 一起忽略，所以 MCP 一律通过 `--mcp-config` 传入 |
| Pi 1.7 | 由 Dolina 的 Pi 扩展接入当前会话 | `--skill <dir>`，可以重复 | **真实模型：** Text Tools 和 Magpie Calc 的 MCP 调用已通过，见 [插件验收记录](PLUGIN_PLATFORM.md#10-分期和验收)；这两次没有验收技能 |
| OpenCode / Gemini / Kimi（ACP） | `session/new`、`session/load`、`session/resume` 的 `mcpServers` 参数 | 没有统一入口，随首条消息附技能索引 | **真实模型：** OpenCode 已通过下文 M1 验收；不代表其他 ACP 客户端也已通过 |

另外发现：即使把 `CODEX_HOME` 设成临时目录，Codex 仍会读取 `~/.agents/skills`。这是各 Agent 共用的用户级技能目录，Dolina 把它列为「Agent 自带」。

### 跨 Agent 共享验收

2026-12-16 使用已配置的 Magpie 真实模型，分别启动 Codex、Claude Code、OpenCode 和 Gemini CLI。每次都新建临时项目、会话和配置目录，从临时配置纳管一个只读 MCP 服务。四个客户端均返回了对应的随机回执，Dolina 网关各记录一次成功调用。Gemini CLI 只对本次临时项目设置目录信任，并单次批准读取回执。未受信任的项目可能收不到 Gemini 的本机 MCP 工具。Pi 另用 QueryCraft 验证了测试连接的只读元数据调用。

复测入口为 `extensions::sharing::tests::live_shared_mcp_receipt`，默认忽略。指定 `DOLINA_QA_AGENT` 为 `codex`、`claude`、`opencode` 或 `gemini`，`DOLINA_PLUGIN_TEST_BINARY` 指向已构建的 Dolina。使用全新的临时 `DOLINA_DATA_DIR`，将 HOME、各 CLI 配置目录及 XDG 目录隔离到其下，只读接入已配置的 Magpie 网关。工具来自本地 Python 3 测试服务，无需数据库。

「生效情况」区分分配、连接、会话加载和实际调用。设置页的连接检测只读取工具清单。直连模式在当前会话的桥接进程成功写出清单后记录交付数量，合并入口按需查找。只有工具调用成功才显示调用记录。其他会话的记录不会沿用。

### M1：真实模型的 MCP 与技能验收

2026-12-07。使用 Dolina 的真实会话驱动与编译后的 MCP 桥接程序，GPUI 使用无头测试平台，不启动桌面验收实例。每个客户端分别用新对话测「技能索引」开、关两种配置；ACP 即使关闭开关，仍按协议能力使用索引说明回退。测试插件给每条对话生成不同的口令和回执：口令只写在技能正文里，回执只在 MCP 工具收到正确口令时返回。必须同时看到模型答出精确回执、网关记录该工具恰好一次成功调用，才判通过。测试使用隔离的 HOME、Agent 配置目录、项目和应用数据，不续写现有会话。

| 客户端 | 真实模型 | 索引开 | 索引关 | 停用 MCP 后续聊 |
|---|---|---|---|---|
| Codex 0.171.0-alpha.13.2 | `gpt-6.2-astra` | 通过 | 通过 | 原会话继续，工具不可用 |
| Claude Code 2.1.337 | `yyh/claude-opus-5-5` | 通过 | 通过 | 原会话继续，工具不可用 |
| OpenCode 通过 ACP（2.4.5） | `magpie/trae-cn/DeepSeek-V4-Flash` | 通过 | 通过（索引说明回退） | 原会话继续，工具不可用 |
| Pi 1.7.0 | `magpie/qoder/dfmodel` | 通过 | 通过 | 原会话继续，工具不可用 |

启用时每条对话各有一条成功调用记录。停用场景在索引关闭的对话里写入会话菜单使用的同一个 MCP 覆盖项，在同一 Dolina 对话继续发消息，检查启动了新阶段、原生会话身份不变、模型返回 `MCP_UNAVAILABLE`，且网关没有收到该服务的新调用。这是隔离的真实会话验收，不是菜单视觉验收。

复测入口为 `real_managed_mcp_and_skill`（默认忽略）。分别为每个 Agent 准备全新的临时目录和已配置的真实模型，设置 `DOLINA_M1_AGENT`（`codex`、`claude`、`opencode` 或 `pi`）、`DOLINA_M1_PROJECT`、`DOLINA_DATA_DIR`、隔离的 HOME / Codex / Claude / Pi（含会话目录）/ XDG 目录，以及指向构建产物的 `DOLINA_PLUGIN_TEST_BINARY`，然后运行：

```sh
cargo test --locked -p dolina --features ui-test real_managed_mcp_and_skill -- --ignored --nocapture
```

### 按对话关闭 Agent 自带的 MCP

单聊「扩展」面板里，「Agent 自己配置的」MCP 服务可以逐项关闭，只影响这条对话，不改 Agent 的配置文件。关闭后从下一条消息起重启 Agent 进程并续接原生会话。各 Agent 的做法：

| Agent | 关闭方式 | 效果 |
|---|---|---|
| Codex | `thread/start` 的 `config.mcp_servers.<名>.enabled = false` | 服务不启动 |
| Claude Code | `--disallowedTools=mcp__<名>`（必须用 `=`，否则会吞掉后面的提示词） | 工具不可用 |
| Pi | `--exclude-tools mcp__<归一化名>__*`，direct 和 codemode 都生效 | 工具不可用 |
| OpenCode（ACP） | 在 `OPENCODE_CONFIG_CONTENT` 里把同名服务设为 `enabled: false`，兼容 `mcp.servers` 新格式和旧格式 | 服务不启动 |
| Gemini CLI（ACP） | 在 `<数据目录>/gemini-policies/` 写一份 deny 策略（`mcpName` + `toolName="*"`），用 `--policy=` 传入；yolo 下同样生效 | 服务照常启动，调用被策略拒绝 |

服务名不合规（`extensions::valid_id` 不通过）的项不显示开关。对话里的开关（单聊的插件、Agent 自带 MCP，群聊的 MCP、知识库、记忆）保存在 `conversations/<id>/extension-overrides.json`，重启应用或重新打开对话后仍然生效，分叉时一起继承；全部回到默认时删除该文件。加载时丢掉已失效的授权：插件已卸载、安装目录变了或不再是「只在手动开启时」；群聊开启的 MCP 服务改了名字或启动方式。

**验收（真实模型，2026-12-08）：** 用 `real_agent_owned_mcp_off_survives_reopen`（默认忽略）在隔离目录里给每个 Agent 配一个自带的探针 MCP 服务。开启时调用一次并回复回执；在同一条对话里关掉后续聊，回复 `MCP_UNAVAILABLE`，探针日志没有新调用，原生会话不变，共 2 个阶段；重新打开对话后关闭状态还在。

| Agent | 真实模型 | 结果 |
|---|---|---|
| Codex 0.174.0 | `gpt-6.2-astra` | 通过 |
| Claude Code 2.1.339 | `yyh/claude-opus-5-5` | 通过 |
| Pi | `magpie/qoder/dfmodel` | 通过 |
| OpenCode 2.4.5（ACP） | `magpie/trae-cn/DeepSeek-V4-Flash` | 通过 |
| Gemini CLI 0.72.0（ACP） | `trae-cn/DeepSeek-V4-Flash` | 通过 |

环境变量：`DOLINA_OWNED_AGENT`、`DOLINA_OWNED_PROJECT`、`DOLINA_OWNED_LOG`（探针日志）、`DOLINA_DATA_DIR`、可选的 `DOLINA_OWNED_MODEL`，以及对应 Agent 的隔离配置目录（`CODEX_HOME`、`XDG_CONFIG_HOME`、`GEMINI_CLI_HOME` 等）。OpenCode 的 Magpie 模型来自 `~/.config/opencode/plugins/` 里的插件，隔离目录要一起带上；Gemini 只在受信任的目录里允许 yolo，隔离 home 里要写 `trustedFolders.json`。

```sh
cargo test -p dolina --bin dolina --features ui-test real_agent_owned_mcp_off -- --ignored --nocapture
```

### M1：群聊、检索与提炼

- **群聊（不调模型）：** 在群聊输入栏「成员只读」右侧点「扩展」。默认不注入普通 MCP 或技能；可以手动开启本群聊的 MCP 服务，仅让成员使用已启用且有只读标注的工具。变更从下一轮开始生效，重启应用后保留；服务改名或启动方式变化后需重新开启。不影响其他群聊或全局配置。桥接测试验证可查知识库、同项目历史索引和记忆，不能通过 MCP 或「记住：」改写记忆。已按 [批准原型](../design/dolina-prototype.html#session-ext-group-mcp) 在 macOS 本机验证默认状态、鼠标和键盘开关、窄窗和深浅主题。
- **知识检索（不调聊天模型）：** 仓库固定中文语料 14 篇、11 个查询，含不共享原文字词的改写和干扰文档。命中定义为对应文档进入前 6；纯全文 8/11（72.7%，门槛 70%），全文 + 本机 BGE 11/11（100%，门槛 85%）。全文走常规测试；真实 BGE 基准用 `m1_chinese_hybrid_benchmark -- --ignored --nocapture` 显式运行，可能下载模型。
- **自动提炼（真实模型）：** 使用隔离的供应商配置和 `qoder/dfmodel`，通过真实 `turn.end` 钩子生成延时 10 分钟的任务，并直接执行任务体，不实际干等 10 分钟。生成 2 条当前项目的候选；两段引用都能在用户原话找到，确认前没有进入开场召回，重复调度未新增候选。群聊不调度此任务。

每个对话阶段在阶段目录下生成 `ext/`，其中包括：

- `mcp.json`：桥接命令列表；
- `plugin/`：给 Claude 用的会话插件，技能以软链接放进去；
- `skills.md`：技能索引；
- 每个服务的 `*.ticket` 文件。

阶段结束后，`ext/` 留在阶段目录里，方便回放和排查问题。

## 5. MCP 中枢

### 5.1 进程模型

```
Agent ──stdio── Dolina --mcp-bridge --ticket T ──Unix socket── 中枢（Dolina 主进程内） ──stdio / HTTP── 真正的 MCP 服务
```

- **中枢**跑在 Dolina 主进程里，用独立的 tokio 运行时，不依赖 GPUI。监听 `<data_dir>/run/hub.sock`，文件权限 `0600`。
- **桥接**是同一个可执行文件的子命令 `--mcp-bridge`：不初始化 GPUI，连上 socket 后先发一帧 ticket，之后只做 stdio 和 socket 之间的逐帧转发。Dolina 没在运行时，桥接直接以 MCP 错误退出，不自己拉起服务。
- **ticket** 是阶段目录下的 JSON 文件，权限 `0600`：

  ```json
  { "v": 1, "stage": "st_01J…", "session": "s_01J…", "server": "zentao", "nonce": "64 位十六进制", "expires": 1796000000000 }
  ```

  中枢只认登记过的 nonce，阶段结束即作废。不用 magpie 那样的 `127.0.0.1:3425`：本机任何进程都能连 TCP 端口，而 socket 文件权限加 nonce 只让本次对话的 Agent 进来。
- **连上游**用 `rmcp`（官方 Rust SDK）的客户端：
  - 本机命令：`tokio::process::Command` 按 argv 启动，不经过 shell；密钥从钥匙串读出后写进环境变量。
  - 网址：streamable HTTP，密钥写进请求头。需要 OAuth 的，登录拿到的令牌存钥匙串 `dolina.mcp.<id>.oauth`。
- **复用和回收**：
  - 复用键是 `(服务 id, 项目根目录, 配置哈希)`；服务设成「每个对话单独启动」时，再加上对话 id。
  - 最后一个桥接断开后开始计空闲时间，到点关闭（默认 10 分钟，可选 5、10、30 分钟或一直开着）。
  - 退出 Dolina 时先发 SIGTERM，2 秒后还没退就 SIGKILL。
- **超时**：握手 10 秒；单次调用默认 120 秒，可按服务改。
- **崩溃**：上游进程退出时，在途调用返回错误；下次调用时重启。5 分钟内连续失败 3 次就不再自动重启，卡片显示最近一次错误和「重启」按钮。

#### 5.1.1 已落地：进程生命周期与 OAuth

- **进程池在桌面主进程**。Agent 仍通过 stdin/stdout 连起独立桥接；桥接用阶段随机票据调用本机网关。网关只认阶段允许的服务名，不接受 Agent 自带的命令、URL 或凭据。注册表按扩展库、规范化项目目录和服务启动配置隔离；选择单开时附加当前打开对话的 ID。托管的 HTTP 服务同样按项目或对话复用，项目文件声明的 HTTP 服务按桥接阶段隔离。
- **HTTP 工具清单**最长缓存 30 秒，最多 256 个工具、256 KiB。服务声明支持变更通知且 GET 事件流在线时启用。GET 或 POST 返回变更通知时缓存立即失效。断流期间每次重新列工具，恢复时携带最近的事件 ID。会话过期返回 404 时，列工具从头握手并再试一次，执行工具直接返回错误。
- **在「设置 → MCP 服务」展开本机命令卡片**，可选「同一项目共用」（默认）或「每个对话单独启动」。最后一个引用释放后开始计空闲，默认 10 分钟，可选 5、10、30 分钟或「一直开着」。退出 Dolina 时清理托管的本机进程。上游出错后释放连接，下次请求才会重连，不自动重放原调用。
- **手动添加的服务可在卡片上点「编辑」**，调整名称、连接、认证、项目范围、Agent 和工具。测试只读取工具列表，确认保存后才更新原条目。保持名称、连接和认证方式不变时，留空可沿用原有密钥。修改服务身份或替换认证后，写入权限及原有项目写入授权需要重新确认。从 Agent 纳管的副本使用「共享设置」，不改写来源配置。
- **审批留在对话边界**。同一个进程可被多条对话借用，但轮次票据、只读限制和写入确认不共用。审批期间不锁住上游；发出调用前重新核对轮次、当前服务配置及工具声明。停止后拒绝后续调用；对已发出的请求尽力取消，不能撤销已发生的副作用。
- **OAuth 从已确认的「测试并添加／测试并读取工具」触发**。远端返回 401 时发现 Protected Resource Metadata 和 OAuth 授权端点，通过公共客户端动态注册、PKCE S256 和随机 state 在系统浏览器登录；用随机端口的本机回调接收授权码。拿到令牌并成功读取工具后才保存。令牌按扩展库、服务名与 URL 绑定到 macOS 钥匙串；不会进 Agent 配置、扩展库 JSON 或调用日志。令牌到期前刷新，服务返回 401 后只标记失效，下次请求尝试刷新，绝不自动重放这次调用。可在「查看工具」中重新登录。更换客户端或改回自动注册后，下次使用该服务时会打开浏览器重新登录。不支持仅开放 CIMD 的服务；没有钥匙串的环境不会写明文。
- **自定义 OAuth 客户端**。添加网址服务可选「自动」「自己的 OAuth 客户端」或「请求头」。自动测试发现服务未提供动态注册端点时，转入自己的客户端表单。测试通过后可调整开放工具，再点「添加」保存。更换时，同一 ID 留空沿用已存的密钥，「不用密钥」可在保存前恢复。两个弹窗都可以输入、粘贴和复制服务方登记的完整回调地址。主机支持 `127.0.0.1`、`localhost` 和 `[::1]`，使用 HTTP，可自定义端口、路径和查询参数。公共客户端使用 `none`，有密钥的客户端优先使用 Basic，其次使用 Post，换码和刷新使用相同的方式。密钥与令牌分别写入钥匙串。更换客户端或删除服务时释放 HTTP 会话并清理旧凭证。旧版自动注册的客户端仍可刷新。
- **验收**：本机模拟 MCP 与 OAuth 服务覆盖项目和会话隔离、复用、回收、拒绝与停止、元数据发现、注册、回调 state、授权码交换、PKCE、令牌刷新和取消。不用聊天模型；模拟授权服务器不是商业服务兼容性证明。

### 5.2 一次调用怎么走

1. **`tools/list`**：取上游的工具列表，按顺序去掉：用户关掉的工具 → 只读模式下没标 `readOnlyHint: true` 的工具 → 服务本身没开启。工具的 annotations 原样保留。
2. **`tools/call`**：
   1. 不在白名单里，直接返回 `isError: true`。
   2. 会话选择完全访问时，Agent 调用已审核的插件执行类和设备类工具，以及用户已允许写操作的普通 MCP 写工具，都直接运行。新项目没有项目规则、交接过来的会话和继承主会话权限的临时成员同样适用。切回询问模式立即撤销此权限，不新增项目规则，也不代答等待中的请求。破坏性操作仍逐次确认，外部访问沿用目标环境授权，没有审核类别的插件工具和界面专属工具不放行。项目规则只在普通会话中保存和使用。
   3. 转发给上游，等结果。
   4. 记一条调用日志（5.4）。
3. **停止**：点停止后，中枢给这次对话所有在途调用的上游发 `notifications/cancelled`，同时立即给 Agent 返回错误；之后的调用全部拒绝，直到用户发下一条消息。

为避免审批两次，注入时把这些服务在 Agent 一侧设为放行：Codex 用 `default_tools_approval_mode = "approve"`（枚举 `AppToolApproval`：auto、prompt、writes、approve）；Claude 用 `--allowedTools mcp__<服务>`（放行这个服务的全部工具）；Pi 和 ACP 在实现时逐一核实。

### 5.3 合并成一个服务

对应 magpie 的 mcp router，MCP 页的开关，默认关闭。开启后每个对话只注入一个 `dolina` 服务，只有两个工具：

| 工具 | 参数 | 返回 |
|---|---|---|
| `tool_search` | `query`、`limit`（默认 8） | `[{ name: "zentao.zentao_bug", description, inputSchema, readOnly }]` |
| `tool_call` | `name`、`arguments` | 和直接调用一样，走 5.2 的全部检查 |

- `tool_search` 在内存里对「服务名 + 工具名 + 描述」做 BM25，中文按字的二元组切分；工具一共几百个，不需要外部索引。
- 服务说明（server instructions）写：「Tools from the user's Dolina library are not listed up front. Call tool_search with what you want to do, then tool_call with the exact name it returned.」
- 内置的 `dolina-knowledge` 和 `dolina-memory` 不参与合并，始终直接列出。
- 设置页显示省下的开场上下文：所有被合并工具的 `name + description + inputSchema` 的 JSON 字符数 ÷ 4，近似成 token。开放的工具超过 40 个时，在开关旁提示可以打开。

### 5.4 调用日志

- 路径：`<data_dir>/mcp/calls/YYYY-MM-DD.jsonl`，每行一条：

  ```json
  { "at": 1796000000000, "stage": "st_…", "session": "s_…", "agent": "codex", "server": "zentao", "tool": "zentao_bug", "ms": 412, "status": "ok", "args": { "id": 1024, "token": "•••" }, "bytes": 5230 }
  ```

  `status` 取 `ok`、`error`、`denied`、`stopped`。
- 打码：参数里名字是这个服务的密钥名，或匹配 `(?i)token|secret|password|passwd|api[_-]?key|authorization|cookie` 的字段，值换成 `•••`。
- 保留 30 天，7 天前的按天压成 `.gz`。设置页卡片的「最近调用」读最近 20 条；对话时间线照旧用阶段日志。

### 5.5 Agent 自己配置的服务

只读扫描下面这些位置，列在 MCP 页的「Agent 自己配置的」分组。同名时 Dolina 的那份不注入，卡片上提示。

| Agent | 位置 |
|---|---|
| Codex | `~/.codex/config.toml` 的 `[mcp_servers.*]` |
| Claude Code | `~/.claude.json` 的 `mcpServers`，项目里的 `.mcp.json` |
| Pi | `~/.pi/agent/mcp.json` |
| OpenCode | `~/.config/opencode/opencode.json` 的 `mcp` |
| Gemini CLI | `~/.gemini/settings.json` 的 `mcpServers` |

「添加 MCP 服务」里的「测试并读取工具」：启动一次、`initialize`、`tools/list`，然后关闭，不调用任何工具。

## 6. 技能

### 6.1 来源

- Dolina 库：`<data_dir>/library/skills/<名称>/`；
- 插件带来的：`<data_dir>/plugins/<id>/<sha>/skills/`；
- 项目里的 `.agents/skills`，项目被信任后才生效；
- Agent 自带：`~/.agents/skills`、`~/.codex/skills`、`~/.claude/skills`，只展示，不重复注入；同名时以 Agent 自带的为准。

扫描只读 `SKILL.md` 的 frontmatter：`name`、`description`、`disable-model-invocation`。结果缓存在 `library.json`，文件变了（`notify` 监听）再重读。

### 6.2 添加

「添加技能」弹窗的来源可以是文件夹、git 地址或 `owner/repo@技能名`：

| 放法 | 适用 | 做法 |
|---|---|---|
| 复制一份 | git、skills.sh；文件夹也可以选 | 复制进库；git 来源记下 `{ repo, path, sha }`，以后上游有新提交时在技能页提示更新 |
| 链接原文件夹 | 本机文件夹（默认） | 只记绝对路径，不复制；原文件夹改了立即生效 |

技能目录里带脚本的，列表上标「带 N 个脚本」。脚本不会自动运行，Agent 要运行时照常走命令审批。

### 6.3 交给 Agent

**技能索引开启（默认）**：每个阶段生成 `<阶段目录>/ext/skills/dolina-skills/SKILL.md`：

```markdown
---
name: dolina-skills
description: The user's skills managed by Dolina. Read this file when a task may fit one of: release-checklist, java-dev, zentao-bugs, splunk-logs, …
---

# Skills

Read the SKILL.md at the path before using a skill.

## zentao-bugs
查询禅道 Bug 与需求，结合源码和日志分析，确认后再写回
Path: /Users/…/Dolina/library/skills/zentao-bugs/SKILL.md
```

- `description` 超过 1000 字符时只列名称。
- 只能斜杠调用的技能不进索引。用户在 Dolina 的斜杠菜单里选中时，发送的消息前面加上「按 <SKILL.md 路径> 里的技能做：」。这样四类 Agent 用同一个做法，不依赖各家的斜杠实现。

**技能索引关闭**：每个技能单独交给 Agent。

| Agent | 做法 |
|---|---|
| Codex | `skills/extraRoots/set`，指向 `<阶段目录>/ext/skills`，里面是指向各技能的软链接 |
| Claude Code | `--plugin-dir <阶段目录>/ext/plugin`，`skills/` 下放软链接 |
| Pi | 每个技能一个 `--skill <dir>` |
| ACP | 没有技能入口，始终用技能索引，写进追加指令 |

### 6.4 技能市场（skills.sh）

- 搜索：`GET https://skills.sh/api/search?q=<关键词>`。返回 `{ query, searchType, skills: [{ id, source, skillId, name, installs }] }`，`id` 形如 `anthropics/skills/pdf`。查询**至少 2 个字**，否则返回 400，所以弹窗在输入前只显示几个推荐词，不显示列表。
- 输入防抖 300 毫秒；结果按 `installs` 排序；同名技能都列出来，用 `source` 区分。
- 安装时将技能目录复制到 Dolina 的扩展库，记录仓库、技能目录和提交。按 `skills/<id>/`、`<id>/`、`.claude/skills/<id>/` 的顺序查找，技能目录中必须有 `SKILL.md`。
- 「手动添加」也接受不含凭据的 HTTPS Git 地址或 `owner/repo@技能名`。仓库根目录有 `SKILL.md` 时可直接使用仓库地址。仓库有多个技能时，用 `@技能名` 指定一个。先读取来源，再确认复制安装。
- 后台按仓库检查更新，只在技能目录变化时提示。确认弹窗展示固定提交的差异，新增或修改的脚本要单独确认。确认更新保留现有的启用状态和生效范围。上游删除后，可以保留为本地技能或移除副本。

## 7. 知识库（RAG）

页面是「设置 → 知识库」：知识库列表和检索设置（嵌入模型、每次最多带出）。记忆单独一页（第 8 节），但底层共用这一节的检索和嵌入模型，检索设置只在知识库页改一处。

### 7.1 存储

每个知识库一个 SQLite 文件 `<data_dir>/kb/<id>.sqlite`，开 WAL。表结构：

```sql
CREATE TABLE doc (
  id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL, kind TEXT NOT NULL,  -- md|txt|pdf|docx|html|url
  mtime INTEGER, size INTEGER, hash BLOB NOT NULL, title TEXT, indexed_at INTEGER
);
CREATE TABLE chunk (
  id INTEGER PRIMARY KEY, doc_id INTEGER NOT NULL REFERENCES doc(id) ON DELETE CASCADE,
  ord INTEGER NOT NULL, heading TEXT, line_start INTEGER, line_end INTEGER, text TEXT NOT NULL
);
CREATE VIRTUAL TABLE chunk_fts USING fts5(text, heading, content='chunk', content_rowid='id', tokenize='trigram');
CREATE VIRTUAL TABLE chunk_vec USING vec0(embedding int8[512]);   -- 只在开启语义检索时建；维度按模型
CREATE TABLE meta (k TEXT PRIMARY KEY, v TEXT);                    -- schema、embed_model、embed_dim、ignore 规则
```

- 全文用 FTS5 的 `trigram` 分词，中文不用分词器。少于 3 个字的查询词改用 `LIKE` 兜底。
- 向量用 `sqlite-vec`。换嵌入模型时清空 `chunk_vec` 重算，`meta.embed_model` 不一致的库在检索时跳过向量部分。

### 7.2 解析和切块

- 解析：md、txt 直接读；html 去掉标签，保留标题层级；pdf 用 `pdf_oxide` 或 `lopdf` 抽文字，扫描件不做 OCR，标为「没有文字」；docx 解压后读 `word/document.xml`。网址用现有的 fetch 逻辑抓取一次，转成 Markdown 后当作 md 处理。
- 切块：先按标题分节，节内按段落合并到约 800 字，相邻块重叠 100 字；单段超过 1,600 字时按句号硬切。每块记下标题路径和起止行号，作为出处。
- 忽略：内置 `.git/`、`node_modules/`、`target/`、`dist/`、`*.min.js`，加上用户填的规则，可选遵守 `.gitignore`（用 `ignore` crate）。默认只收 md、txt、pdf、docx。单个文件超过 20 MB 跳过并列出。

### 7.3 增量更新

- `notify` 监听文件夹，事件合并 2 秒后处理。
- 先比 `mtime + size`，变了再算 BLAKE3；哈希相同只更新 `mtime`，不同就删掉这个文件的旧块重切。
- 建索引在后台线程跑，一次一个知识库；进度 = 已处理文件数 ÷ 总数，设置页显示。建索引期间检索照常可用，只是结果不全。

### 7.4 嵌入模型

| 选项 | 说明 |
|---|---|
| 不用，只做全文检索（默认） | 只建全文索引 |
| `bge-small-zh-v1.5 · 本机` | 512 维，fp32 ONNX 权重约 95 MB，选择后下载并校验 SHA-256 |
| `paraphrase-multilingual-MiniLM-L12-v2 · 本机` | 384 维，多语言 int8 ONNX 权重，用于跨语言检索 |
| 供应商接口 | 在「模型」页添加 OpenAI 兼容供应商，填写嵌入模型名，测试成功后保存接口地址和返回的向量维度 |

- 两个本机模型均在首次选用时下载到本机缓存。权重通过 SHA-256 校验和试算后才切换模型，切回已下载的模型可离线完成。安装包不包含模型权重。
- 使用远程接口前，用户需确认知识库内容、记忆和检索问题的发送范围。供应商地址变化后，下次请求需要重新确认地址。
- 知识库换模型后重建索引，原有全文索引继续提供检索。未算完的段落保留全文，普通资料和以前的对话都会在重试时间到达后由后台任务补算。
- 记忆在检索时按内容哈希复用 `memory/vectors.sqlite` 中同一模型的向量。


### 7.5 检索

1. 全文：`chunk_fts MATCH ?`，按 `bm25(chunk_fts, 1.0, 2.0)` 取前 40。
2. 向量：查询文本算向量，`chunk_vec` 取前 40。
3. 用 RRF 合并：`score = Σ 1 / (60 + rank)`。
4. 同一文件最多取 3 块；按分数取前 K 块（设置页的「每次最多带出」，默认 6）。
5. 返回 `{ base, path, heading, lines: [start, end], text, score }`。

多个知识库并行查，合并后再取前 K。

### 7.6 交给 Agent

- 内置只读服务 `dolina-knowledge`，任何权限模式下都开放：
  - `knowledge_search(query, base?, limit?)`；
  - `knowledge_read(path, lines?)`：只能读已收进知识库的文件，防止越界读文件。
- 用户在输入框里 `@` 一个知识库：发送前先检索，命中的片段作为引用附在消息上。
- 「以前的对话」是内置知识库，只索引用户消息和 Agent 的回答，不含工具输出，默认只查本项目；表结构相同，额外有 `session_id`、`at` 两列。
- 时间线上每轮显示一行「参考了 N 个片段」，点开看出处。

## 8. 记忆

在「设置 → 记忆」管理所有 Agent 共用的记忆。记忆总开关控制工具和开场摘要。重新开启后可继续使用已保存的条目。

### 8.1 活动与条目

活动卡可查看最近 7 或 30 天的创建、召回、更新和清洗情况。点指标展开每日图表，可切换柱状和折线。召回率是 Agent 搜索中至少命中一条的比例。没有搜索时显示「—」。管理页筛选不计入召回率。

条目可按状态和作用域筛选，在列表中展开编辑正文、类型、标签、原因和生效范围。归档后可以恢复，永久删除需要再次确认。选择模式可批量处理。重复出现在多个项目的记忆可以提升为全局记忆，常用流程可以做成技能。

### 8.2 记忆工具

| MCP 工具 | 用法 |
|---|---|
| `memory_search` | 在调用方可见的范围内检索，可按类型、标签、项目或全局过滤。默认返回 10 条，最多 50 条。 |
| `memory_save` | 新条目立即生效。同一作用域内重复保存会合并，传入 ID 可以更新已有条目。 |
| `memory_forget` | 按 ID 归档，在管理页可恢复。 |
| `memory_context` | 查看当前 Agent、项目和搜索范围。 |

群聊只开放查询和上下文工具。单聊可以保存项目、全局或专属 Agent 的记忆。开启开场摘要后，新对话在开始时收到适用的条目。按意思搜索复用知识库的嵌入模型设置，结合字词匹配与语义排名。

### 8.3 学习、整理与存储

「从对话中学习」使用所选兼容服务商的模型处理 Dolina 保存的用户摘录；可选择推理强度和回看天数，立即读取或停止。提炼结果必须有可核对的用户原话，默认进入待确认。确认、多段独立对话佐证，或开启「学到的立即生效」后才参与召回。

每晚整理合并同作用域的重复项，把长期未确认的候选归档。设置页可立即整理并撤销最近一次整理。记忆正文和元数据保存在数据目录的 `memory/*.md`，每日统计、学习记录和整理记录分别为 `memory/stats.json`、`memory/distill.json` 和 `memory/tidy.json`。每日 JSON 备份保留 14 天。

## 9. 插件和市场

### 9.1 安装

- 来源：文件夹、git 地址，或市场里的条目。
- 认两种格式：
  - Claude 插件：`.claude-plugin/plugin.json`、`skills/`、`commands/`、`agents/`、`.mcp.json`；
  - Codex 插件：`.codex-plugin/plugin.json`、`skills/`、`.mcp.json`、`.app.json`，展示信息在 `interface`（`displayName`、`brandColor`、`logo` 等）。
- Dolina 额外认可选的 `knowledge/` 目录，装好后建成知识库。
- **安装前的清单**：逐项列出技能、MCP 服务（每条的启动命令或网址）、知识库和需要的密钥。带本机命令的必须勾选「我知道它会在我的电脑上运行上面的命令」才能安装。
- 存放：`<data_dir>/plugins/<id>/<sha>/`，旧版本保留一份，方便回退。

### 9.2 市场

| 市场 | 目录文件 | 条目的 `source` |
|---|---|---|
| Claude 官方（`anthropics/claude-plugins-official`，约 316 个） | `.claude-plugin/marketplace.json` | 相对路径字符串；`{ source: "url", url, sha }`；`{ source: "git-subdir", url, path, ref, sha }` |
| Codex 官方（`openai/plugins`，65 个） | `.agents/plugins/marketplace.json` | `{ source: "local", path }`，另有 `policy`、`category` |
| 自己添加的 | 上面两种都认 | 同上 |

- **同步**：市场仓库浅克隆到 `<data_dir>/markets/<id>/`，每天 `git fetch` 一次，也可以手动同步。只读目录文件，不预先下载插件。
- **安装市场里的插件**：按 `source` 取代码，锁定到提交 sha（条目自带 sha 就用它，没有就取 `ref` 当前的提交）。
- **更新**：市场同步后，比较已装插件锁定的 sha 和目录里的最新 sha，不同就显示「更新到 x.y.z」。更新前重新生成清单，和旧版比较：
  - 新增或改动的本机命令、网址，标为「命令有变化」「新增」，必须重新确认；
  - 只有技能文字变化的，直接更新。
- **MCP 注册表**：`GET https://registry.modelcontextprotocol.io/v0/servers?search=<词>&limit=30&version=latest`，用 `metadata.nextCursor` 翻页。每条是 `server.json`：
  - `packages[]`：`registryType` 为 npm 或 pypi，`transport` 为 stdio，`environmentVariables` 列出需要的密钥。生成命令时把版本写死：`npx -y <包>@<版本>`、`uvx <包>==<版本>`。
  - `remotes[]`：`type: streamable-http` 和 `url`，`headers` 列出需要的请求头。
  - 跳过 `_meta["io.modelcontextprotocol.registry/official"].status` 不是 `active` 的条目。名称已按 GitHub 或域名验证，但谁都能发布，所以安装时一样要看清命令。
  - 选中后打开「添加 MCP 服务」弹窗，名称、命令或网址、密钥名都预先填好，仍要「测试并读取工具」才能添加。

## 10. 数据文件

都在 `agent_core::data_dir()` 下（macOS 是 `~/Library/Application Support/Dolina`）。写入一律先写临时文件再 rename，并保留上一版 `.bak`。

**`library.json`**：

```json
{
  "v": 1,
  "mcp": [{
    "id": "zentao", "name": "zentao", "source": { "kind": "user" },
    "transport": "stdio", "command": ["npx", "-y", "zentao-mcp"], "url": null,
    "secrets": [{ "name": "ZENTAO_TOKEN", "as": "env", "keychain": "dolina.mcp.zentao.ZENTAO_TOKEN" }],
    "agents": ["pi", "codex", "claude"], "scope": { "kind": "all" },
    "tools": { "zentao_resolve_bug": { "on": true, "readOnly": false } },
    "run": "shared", "idle": 600, "callTimeout": 120, "on": true
  }],
  "skills": [{ "id": "zentao-bugs", "source": { "kind": "folder", "dir": "/Users/…/skills/zentao-bugs" }, "how": "link", "scope": { "kind": "all" }, "on": true }],
  "knowledge": [{ "id": "api", "name": "接口文档", "source": { "kind": "folder", "dir": "…", "types": ["md", "pdf"], "ignore": ["dist/"], "gitignore": true }, "semantic": true, "scope": { "kind": "project", "root": "…" }, "on": true }],
  "settings": { "mcpMerge": false, "skillIndex": true, "embedModel": "bge-small-zh-v1.5", "topK": 6, "memory": true, "distill": true, "distillModel": "deepseek/DeepSeek-V4-Flash", "confirmInferred": true }
}
```

`scope.kind` 取 `all`、`project`（带 `root`）、`manual`（只在手动开启时）。

**`plugins/lock.json`**：

```json
{ "kit": { "market": "team", "name": "团队工具包", "version": "0.3.0", "source": { "kind": "git-subdir", "url": "…", "path": "kit" }, "sha": "e81c3d0…", "commands": ["uvx team-build-mcp --stdio"], "urls": ["https://devops.internal/mcp"], "installedAt": 1796000000000, "on": true, "scope": { "kind": "project", "root": "…" } } }
```

`commands` 和 `urls` 是安装时用户确认过的清单，更新时拿来比较。

**`markets.json`**：`[{ "id": "claude", "url": "https://github.com/anthropics/claude-plugins-official", "format": "claude", "syncedAt": …, "sha": "…" }]`。

**阶段目录下的 `ext/`**：`manifest.json`（这次交给 Agent 的完整清单，回放时用）、`mcp.json`、`*.ticket`、`skills/`、`plugin/`。阶段结束后保留，方便排查。

## 11. 代码落点

按 [ARCHITECTURE.md](ARCHITECTURE.md) 的原则：只在注册处认 Agent 的名字，运行层不依赖 GPUI。

- **`agent_core`**：
  - `Launch`（`crates/agent_core/src/agent.rs:71`）加 `extensions: ExtensionSet`：

    ```rust
    pub struct ExtensionSet {
        pub mcp: Vec<McpEntry>,          // 每项 { name, argv }，都是桥接命令
        pub skill_dirs: Vec<PathBuf>,    // 技能索引关闭时用
        pub skill_index: Option<PathBuf>,
        pub instructions: Option<String>, // 开场记忆，ACP 的技能索引
    }
    ```

  - `Record::Launch`（`crates/agent_core/src/stage.rs:175`）一并记下 `ext/manifest.json` 的路径。
  - `Capabilities` 加 `mcp_injection` 和 `skill_injection` 两个枚举，设置页和对话扩展面板据此显示每个 Agent 的支持情况。
- **各适配层**：
  - **Codex**：`open_thread`（`crates/agent_codex/src/driver.rs:1002`）里的 `config` 加 `mcp_servers` 和 `default_tools_approval_mode`；技能用 `skills/extraRoots/set`。
  - **Claude**：`command()`（`crates/agent_claude/src/lib.rs:331`）加 `--mcp-config`、`--plugin-dir`、`--allowedTools`。
  - **Pi**：`command()`（`crates/agent_pi/src/adapter.rs:159`）加 `--skill`；MCP 由 `assets/dolina-extension.ts` 读环境变量里的清单路径，调用 `pi.registerMcpServer`。
  - **ACP**：`session/new`、`session/load`、`session/resume` 的 `mcpServers`（现在是 `[]`，见 `crates/agent_acp/src/driver.rs:1443`）。
- **会话启动**：`crates/dolina/src/session.rs:1638` 组装 `Launch` 前，调用 `dolina_ext::resolve(project, session_overrides)` 算出生效清单，并生成 `ext/`。
- **新 crate**：

  | crate | 内容 | 依赖 |
  |---|---|---|
  | `dolina_ext` | 库的读写、扫描各来源、生效范围、插件安装和更新、市场同步、生成 `ext/` | `serde_json`、`toml`、`notify`、`ignore` |
  | `dolina_mcp` | 中枢、`--mcp-bridge`、合并模式、调用日志，内置的 `dolina-knowledge` 和 `dolina-memory` | `rmcp`、`tokio` |
  | `dolina_kb` | 解析、切块、索引、检索、嵌入模型下载；记忆的存储、召回、提炼和整理 | `rusqlite`（bundled，含 FTS5）、`sqlite-vec`、`fastembed`、`blake3` |

- **密钥**：沿用 `crates/dolina/src/model_config.rs` 里调用 `/usr/bin/security` 的钥匙串实现，服务名前缀 `dolina.`；挪到 `dolina_ext` 里供两边共用。
- **界面**：`settings.rs` 新增插件、MCP 服务、技能、知识库、记忆五个页面；对话输入框的扩展入口和时间线的「参考了…」放在 `pane/` 下。按原型 1:1 还原。

## 12. 分期和验收

| 期 | 内容 | 验收标准 |
|---|---|---|
| 1 | 库和三个设置页（插件、MCP 服务、技能）；直接注入 MCP 和技能（暂不经中枢）；技能索引；Agent 自己配置的只读展示；输入框扩展入口 | 四类 Agent 各开一个对话，用 echo 服务和测试技能都能用上；关掉开关后下一条消息起不再可用；不改任何 Agent 配置文件（对比前后哈希） |
| 2 | 中枢：桥接、白名单、只读、审批、钥匙串、停止、调用日志、合并模式、进程复用和回收 | 只读模式下 `tools/list` 不含写工具；点停止后第二步不执行；日志里密钥已打码；空闲到点进程退出；合并模式下 Agent 只看到两个工具且能调通 |
| 3 | 插件安装和更新；三个市场；MCP 注册表；skills.sh；电脑控制插件 | 从 Claude、Codex 官方市场各装一个插件，从注册表装一个 npm 服务，从 skills.sh 装一个技能；更新时命令变化必须重新确认，不确认继续用旧版 |
| 4 | 知识库：全文检索、增量更新、`@` 引用、以前的对话；嵌入模型下载和语义检索 | 固定中文语料上，前 6 条命中率全文 ≥ 0.7，加语义 ≥ 0.85；改一个文件 5 秒内能搜到新内容；模型校验失败会重下 |
| 5 | 记忆：保存、召回、提炼、候选确认、整理、备份 | 「记住」当场保存；开场带入不超过 800 token；提炼结果的 `quote` 都能在原话里找到；整理后取代关系正确 |

## 13. 测试

测试方式按 AGENTS.md 选择，验收记录里注明用了哪种。

- **不调模型**：
  - 用录制的消息帧，测各 Agent 的注入参数（Codex 的 `thread/start`、Claude 的命令行、Pi 的 `registerMcpServer`、ACP 的 `mcpServers`）；
  - 中枢的过滤、拒绝、停止、打码、空闲回收，用一个假的 MCP 服务；
  - 市场目录解析：Claude、Codex 两种 `marketplace.json`，以及三种 `source` 写法；注册表和 skills.sh 用录下来的响应；
  - 检索：固定中文语料，固定问题集，算命中率；
  - 记忆文件的读写、并发修改和备份。
- **模拟模型**：审批、停止和重连的时序；提炼输出不合格时的处理。
- **真实模型**：每类 Agent 做一次最小调用，确认模型真的用上了注入的 echo 工具、测试技能和知识库检索；提炼用设置里的便宜模型跑一次。

测试一律用临时的数据目录和临时的 Agent 配置目录，不动用户的库、配置和会话。

## 14. 已经定下的

- 插件市场首版就做：Claude 官方、Codex 官方、自己添加的市场；MCP 用官方注册表，技能用 skills.sh。
- 知识库首版就做语义检索：默认只做全文检索，用户选用 BGE 或 MiniLM 时才下载对应模型。
