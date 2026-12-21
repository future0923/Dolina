# Dolina 插件平台：内核 + 插件

新 Worker 与使用 `command: "node"` 的本机服务可以在清单根部声明 `"runtime": {"node": ">=24 <27"}`。版本匹配、安装、隔离和旧插件行为见[插件 Node 运行时](PLUGIN_NODE_RUNTIME.md)。

可信自研插件优先用 [Rust + GPUI SDK](../crates/dolina_gpui/src/lib.rs) 直接编写界面。[完整示例](../examples/rust/native-project/README.md) 演示了如何在独立 crate 内注册页面、读取对话项目并响应点击。原生代码随宿主链接，已编译进应用的插件可直接启停。独立分发的进程插件通过协议组合组件。接入边界和迁移顺序见[插件自定义界面设计](PLUGIN_UI_ARCHITECTURE.md)。

**定位。** 主程序提供扩展点、GPUI 组件、项目与对话上下文、任务调度、权限和存储。业务插件实现自身页面与业务行为。原生插件以 Rust 注册，安装包按各自的 JSON 协议注册。两者在宿主内部映射为相同的资源身份和调用来源，能力集合可以不同。

本文是目标设计和落地顺序。已经实现的部分见 §10；插件、MCP、技能、知识库、记忆的现有行为见 [EXTENSIONS.md](EXTENSIONS.md)，JS 工具运行时见 [PLUGIN_RUNTIME.md](PLUGIN_RUNTIME.md)。涉及界面的扩展点，按 AGENTS.md 先出原型审核再实现。五块的现状、剩余工作、路线图和规范统一见 [EXTENSION_ROADMAP.md](EXTENSION_ROADMAP.md)，排期以它为准。

## 1. 同类产品怎么做

只比较和 Dolina 同类的编辑器、Agent 工作台。源码检出：Orca `cacfbbac`、Antumi `e1b83a27`（`/tmp/dolina-runtimes-compare.3lKpMK/`）。

| | 插件能做什么 | 代码在哪跑 | 内置功能是不是插件 | 界面扩展 |
|---|---|---|---|---|
| **T3 Code** | 没有自己的插件系统，直接用各 Agent 自带的插件、技能、MCP；插件只在社区讨论和原型里 | — | 否 | 无 |
| **Orca** | 17 个扩展点：侧栏面板、命令、事件、钩子、语言包、快捷键、虚拟机配方、主题、终端主题、图标主题、字体、语法、自定义编辑器、新建文件模板、设置、状态栏、MCP 服务。另外预留 `agentHarnesses`、`skills`、`taskSources`、`connections`、`sidebarCards`，先占名字再定格式 | 按清单分四档：`data` → `declarative` → `sandboxed-ui` → `trusted-worker`（独立 Node 进程）；超出声明档位的贡献校验不过 | 部分：主题、配方随应用一起发，放在 `resources/plugins/launch/` | `components` 面板：插件写 JSX，只能用 Orca 给的约 40 个语义组件，由宿主绘制；也可以用 `html` 隔离 iframe |
| **Antumi** | 任务来源（GitHub、Jira、禅道等 8 个）和整页页面；不能接入 Agent | 每次调用起一个 Node 进程，NDJSON 协议 v1，环境变量白名单；不限制文件和网络 | **把原来写死的 Jira 挪成了独立插件**，旧配置和凭据原样接续 | 隔离 iframe + 严格 CSP，数据经后台取 |
| **Zed**（和我们一样用 GPUI） | 语言、主题、图标主题、斜杠命令、MCP 服务、调试器、代码片段 | Rust 编译成 WASM，在沙箱里跑；运行命令、下载要声明能力 | 不少语言支持做成扩展 | **不开放**，扩展不能画自己的界面 |
| VS Code（只作对照） | 几十个贡献点 + 激活事件 | 独立扩展宿主进程 | Git、Markdown、TypeScript 都是内置扩展，用同一套 API | Webview |

**对 Dolina 的启发：**

1. **内置功能做成插件是可行的**：VS Code 一直这样做，Antumi 也把 Jira 挪成了插件。前提是扩展点先给内置功能用、用顺了再开放给外部，不是反过来。
2. **界面能力按信任边界开放。** 可信原生插件可以实现 GPUI 视图，普通安装包由宿主解释受支持的组件树。两种方式共用主题和侧栏，普通安装包不能向主程序加载动态库。
3. **扩展点要有版本、有预留。** Orca 用 `api` 的主次版本号、`host.has()`，加上预留的扩展点名，加新扩展点时不用换清单格式。
4. **按档位授权，进程隔离。** 声明越少，能做的越少，也越不用打扰用户；要跑代码的插件起独立进程，Dolina 宿主再按能力逐项放行。
5. **钩子要限时、要能降级。** Orca 的钩子每个等 2 秒，超时或出错默认放行，插件也可以声明 `onError: deny`，出错时拒绝。

## 2. 总体结构

```
┌───────────────────────── Dolina 内核 ─────────────────────────┐
│ 窗口骨架、侧栏、分屏、会话时间线、Agent 驱动（agent_core 及各适配层）   │
│ 存储、审批、模型配置、更新                                            │
│ 插件运行时：注册、启停、依赖、出错隔离                                  │
│ 扩展点注册表：每个扩展点的格式、版本、档位、谁在用                        │
└───────────────┬──────────────────────────────┬───────────────────┘
                │ 统一索引 / 分类型适配        │
     ┌──────────▼──────────┐        ┌──────────▼───────────────────┐
     │ 内置插件（Rust，编进应用）│        │ 第三方插件（安装包）               │
     │ 记忆、知识库、操控电脑、    │        │ data / declarative：只有文件     │
     │ 技能、MCP、自动化、语音…   │        │ worker：独立进程，JSON-RPC       │
     └─────────────────────┘        └──────────────────────────────┘
```

发行组合层可以列出所含插件，通用内核不引用具体业务库。现在的 [组合入口](../crates/dolina/src/builtin/mod.rs) 仍位于应用工程。目标构建需支持完全移除可选插件源码。开发规范、代码依赖和运行模型以 [原生 SDK](PLUGIN_NATIVE_SDK.md) 为准。

### 2.1 如何选择开发路径

| 需求 | 开发入口 | 分发与故障边界 |
|---|---|---|
| 自研工作台、复杂交互、GPUI 自定义绘制 | [可信 Rust 库](../examples/rust/native-project/README.md) | 编译进宿主，已链接的代码可开关。共享主进程故障风险 |
| 独立发布的 Rust 数据服务与组件页面 | [独立 Rust 服务](../examples/rust/project-lens/README.md) | 声明式本机服务，进程内外走标准输入输出。须审核本地代码 |
| 已使用 Worker SDK 的扩展 | [Worker](PLUGIN_WORKER_DEV.md) | 保留现有生命周期与受支持的沙箱能力 |
| 只需技能、菜单、模板、MCP | [声明式清单](schemas/dolina-plugin-v1.json) | 静态登记，按需启动已确认的服务 |

对 Test Lab 和禅道，复杂桌面界面的目标为第一行。现有进程实现保留兼容。静态组合可独立接入 Rust 事项适配器，负责已审核任务来源的请求和业务协议。宿主统一提供计划调度、凭据、项目和授权。测试运行器可留在进程外，桌面插件作者无需使用 TS。

## 3. 插件清单

以下适用于安装包。声明式 API 1.4 支持报告和环境，1.5 增加服务页面，1.6 允许本机服务随包携带可执行的辅助程序。Worker 使用单独的 [清单约束](../sdk/typescript/worker-manifest.schema.json)。原生注册见 [SDK §3](PLUGIN_NATIVE_SDK.md)，不能在 JSON 中声明加载动态库。

- 清单中的点分 ID 是安装快照和授权的主键，`dolina.*` 留给内置功能。子资源名称将插件 ID 的点转成横线再拼接；冲突时报错。原生清单不会修改 Agent 的全局配置。
- 同一包可以保留 `.codex-plugin/` 或 `.claude-plugin/`；原生清单的元数据优先。某类贡献没声明时，走原有目录或旧格式；显式声明空列表或对象则不回退。旧格式的子 Agent 仍不加载。
- 技能和知识库只允许包内相对目录，从安装快照读取。MCP 本机命令仍要在现有安装清单中确认，读取清单和安装都不运行它。已装版本的 ID 不会因另一种格式的包而自动改名。
- `commands` 通过 `slash` 引用同一包内的 `slashCommands[].name`，不能指定宿主动作或工具。命令面板和 `keybindings` 入口只在符合插件范围的单聊里填草稿，保留原有内容，不提交。斜杠模板在用户显式发送时展开，命令后手填的文字追加到模板末尾。
- `menus` 形如 `[{"location":"composer","command":"release-check"}]`。位置：`composer`（输入框「扩展」）、`session`（会话行右键）、`project`（项目行更多）、`message`（消息更多）、`toolbar`（工具栏更多）。只能引用本包命令，仍然只填当前单聊草稿：不会打开其他会话、读取该条消息、发送或调用工具。打开菜单与选择时都核对对话、来源快照和范围。
- 快捷键格式是 `mod-shift-字母`（macOS 为 ⌘⇧，其他平台为 Ctrl+Shift）；`O` 保留给宿主。两款生效插件使用同一快捷键时，两者都不响应这组键，但仍能在命令面板手动选择。斜杠别名在已安装插件间不能重名，和当前 Agent 的原生命令同名时原生命令优先。
- `settings` 字段目前只接受单选枚举。提示词里的 `${settings.键名}` 替换成选项的展示文字，不求值、不读取环境变量。设置对这个插件的所有生效会话共享，不修改 Agent 配置；更新保留仍有效的值，无效值回到默认项；卸载移除设置及入口，不删除已有对话。

**仅内置（未向第三方清单开放）：** 管理页通过 `settingsPages` 式的静态注册表提供，不由具体页面名写死渲染，也不依赖功能当前是否运行。知识库的输入建议和发送前检索由内置输入上下文提供；关闭时，旧草稿的引用仍能识别，但不能检索或提交，已发消息上的引用不删除。已有桥接连接的工具列表和调用均重新检查知识服务状态。

**项目来源：** 设置的 MCP 服务和技能页各有「项目里的」分组。项目明确审核通过前，Dolina 不会加载它发现的配置。审核绑定项目路径和内容指纹；项目内的直接启动文件及技能包使用私有快照。新对话准备和已开 MCP 连接调用前重新复核，旧记录不批准新的内容。项目 MCP 初版经宿主只暴露标为只读的工具，不继承模型密钥环境，不沿用手动配置服务的 OAuth；需登录的服务请在 MCP 管理页单独配置。授权不跨项目或进群聊。此约束适用于 Dolina 注入的扩展，不更改 Agent 自己管理的配置。

**目标设计（下例的 Worker 字段尚不可安装）：** 内置插件在 Rust 里注册清单，第三方扩展逐期向同一组扩展点开放。

```json
{
  "manifestVersion": 1,
  "id": "acme.zentao",
  "name": "禅道",
  "version": "1.2.0",
  "engines": { "dolina": ">=0.4.0" },
  "api": "^1.0",
  "execution": "worker",
  "main": "dist/main.mjs",
  "requires": ["tasks"],
  "provides": ["taskSource/zentao"],
  "activation": ["onTaskSource:zentao", "onCommand:zentao.sync"],
  "capabilities": [
    { "kind": "network", "origins": ["https://zentao.example.com"] },
    { "kind": "secrets:own" },
    { "kind": "agent:prompt" }
  ],
  "contributes": {
    "taskSources": [{ "id": "zentao", "name": "禅道", "settings": [] }],
    "commands": [{ "id": "zentao.sync", "title": "同步禅道" }],
    "settings": [{ "key": "project", "title": "默认项目", "type": "string" }]
  }
}
```

| 字段 | 规则 |
|---|---|
| `id` | 点分命名空间。`dolina.*` 留给内置插件 |
| `api` | 宿主 API 的范围，`^1.2` 表示主版本 1、次版本不高于宿主。不兼容的插件标为「出错」并写明原因，其余照常运行 |
| `execution` | `data`、`declarative`、`worker` 三档（§5），必须能覆盖 `contributes` 和 `capabilities` 需要的最低档；内置插件是第四档 `native` |
| `activation` | worker 什么时候启动；不写就在第一次用到它的扩展点时启动 |
| `contributes` | 只能用已开放的扩展点；预留的扩展点必须为空 |
| `capabilities` | 安装时逐项列给用户确认；更新后多出来的要重新确认 |

### 3.1 本机服务的辅助程序

有本机 stdio 服务的声明式插件可以在清单根级列出 `executables`。下面的插件由 Node 启动服务，服务按需调用包内的 `bin/indexer`。

```json
{
  "manifestVersion": 1,
  "id": "acme.index",
  "name": "项目索引",
  "version": "1.0.0",
  "api": "^1.6",
  "execution": "declarative",
  "files": ["dist/server.mjs", "bin/indexer"],
  "executables": ["bin/indexer"],
  "contributes": {
    "mcpServers": {
      "index": { "command": "node", "args": ["${PLUGIN_ROOT}/dist/server.mjs"] }
    }
  }
}
```

- 非空的 `executables` 需要 `^1.6` 和至少一个在本清单中声明了 `command` 的服务。仅有 HTTP 服务的包不能声明辅助程序。Worker 清单不接受这个字段。
- 最多声明 16 个不同的包内相对路径。每项都要以 `bin/` 开头，逐字列在 `files` 中，指向现有普通文件。宿主拒绝目录、隐藏路径、符号链接和越界路径。校验和打包时不会执行程序。
- `node script/dolina-plugin.mjs pack <目录> <输出.tar>` 将这些程序和由 `command` 直接引用的 `${PLUGIN_ROOT}/…` 文件归档为 `0755`，其他文件为 `0644`。归档最多 127 个文件（含清单），普通文件最大 8 MiB，清单最大 256 KiB，总大小不超过 32 MiB。直接从目录安装会保留源文件权限，发布者需预先给辅助程序设置执行位。
- 安装后服务应从自己的安装目录解析固定路径，检查文件和执行权限，缺失时提示重新安装。声明只控制归档权限，宿主不会自动启动辅助程序或单独授予它新的权限。安装审核仍按本机服务处理。

### 3.2 本机服务的工具与界面按钮

在 `contributes.tools.<服务名>.<工具名>` 下可以分别声明三个布尔字段。它们默认关闭，宿主持久化时省略值为 `false` 的字段。开启其中任一项都需要声明式 API `^1.6`、本插件清单中同名的本机 stdio 服务，以及明确的 `category`。下面是项目索引服务的 `contributes.tools` 示例。

```json
{
  "index": {
    "list_roots": { "category": "read", "uiOnly": true },
    "rebuild": { "category": "execute", "notifyChanges": true },
    "unbind": { "category": "execute", "uiOnly": true, "userAction": true, "notifyChanges": true }
  }
}
```

| 字段 | 宿主行为 |
|---|---|
| `uiOnly` | Agent 的工具列表隐藏该工具，按名称直接调用也会被拒。宿主只读入口和经审核的界面操作仍须满足原有权限。不能作为 `jobs[].provider.execute`。 |
| `notifyChanges` | MCP 工具成功后通知当前项目中该插件、该服务的观察者更新。审批被拒、协议错误和工具返回 `isError: true` 都不通知。 |
| `userAction` | 声明希望绑定宿主界面按钮。仅接受 `device`、`execute`、`destructive`，不能用于旧 `testReports` 绑定的同一服务。须与宿主编入的对应界面按钮许可列表匹配，且由按钮实际发起。该字段本身不授权、不隐藏工具，也不改变定时任务的审批要求。 |

旧 `testReports` 的 `projects`、`bind`、`forget` 仍限宿主界面使用，`start`、`retry`、`cancel` 成功后仍会通知观察者。工具声明不能覆盖这些限制。

## 4. 扩展点

声明式 API 1.3 开放 `agents` 和 `models`。1.4 开放清单根级 `icon`、`review` 和 `contributes.tools/context/environment`，扩充 `testReports` 的平台、项目卡片、运行状态和来源引用。详见 [接口字段与协议](PLUGIN_HOST_INTERFACES.md#3-通用接口) 和 [项目检查插件](../examples/plugins/project-check/)。1.4 的平台声明按插件隔离。

Worker API 1.8 在 `taskSource` 上新增 `task`，可配置共享连接字段、事项类型别名、交接提示词和写回条件。Worker API 1.9 支持自定义事项类型、普通连接字段、带参数的写回操作及按连接复用 Worker。

**写回授权。** [禅道 0.9.1](../../dolina-plugins/plugins/zentao/plugin/dolina-plugin.json) 在 API `^1.9` 中声明 `task.writeAuthorization: "perAction"` 和可用操作。连接时只填地址、账号和密码。Agent 可以起草提议，用户在卡片上逐次确认，明确授权本次目标和操作。未知回执进入待核对，不自动重发。[事件工单](../examples/plugins/incident-desk/dolina-plugin.json) 等未声明此模式的可写来源仍需连接开关和编号限制。无操作的来源保持只读。详细约束见[任务来源](PLUGIN_HOST_INTERFACES.md#310-任务来源-tasksource)。

**请求与凭据。** 纯原生任务来源使用签名模块或静态宿主明确登记的清单。缺少适配器、重复注册或快照指纹不匹配时拒绝请求。只有声明 Worker 且没有配对原生适配器的来源走 Worker。宿主按安装身份、来源、连接修订与授权隔离凭据。正常连接使用系统钥匙串，密码首尾空格保留。禅道网页登录会话仅驻留内存。改连或断开会撤销旧会话并清理对应缓存，已发送到对话的附件保留。参见[登录与清理规则](../../dolina-plugins/plugins/zentao/docs/ZENTAO_PLUGIN_IMPLEMENTATION.md#44-凭据和会话)。

**格式：** 「档位」指插件至少要哪一档才能用这个扩展点，「首个使用者」是先用它的内置插件，「期」对应 §10。

### 4.1 对话与 Agent

| 扩展点 | 用来做什么 | 档位 | 首个使用者 | 期 |
|---|---|---|---|---|
| `agentContext` | 每次对话启动时加给 Agent 的东西：开场说明、MCP 服务、技能 | native（P2 开放 declarative） | 记忆、知识库、电脑控制 | **P0 已实现** |
| `mcpServers`、`skills` | 包里带的 MCP、技能，兼容 Codex / Claude 插件格式 | declarative | 插件安装 | 已有 |
| `subagents` | 包里带的子 Agent | declarative | Claude 插件兼容（P-10） | **原生清单保留**。Claude 格式插件可从 `agents/` 导入，在 Claude Code、OpenCode、Codex、Gemini 对话中使用。见 [CLAUDE_PLUGIN_COMPAT.md](CLAUDE_PLUGIN_COMPAT.md#6-子-agent) |
| `contextProviders` | 发送前检索并附上参考资料 | worker | 知识库 | P1 |
| `mentions` | 输入框里 `@` 可以引用的对象 | worker | 知识库、文件 | P2 |
| `slashCommands` | `/` 命令：展开成提示词模板，或交给插件执行 | declarative / worker | 手动技能 | P1 |
| `hooks` | 拦截或改写：`prompt.before`、`tool.before`、`tool.after`、`turn.end`、`session.start`、`session.archive` | worker | 记忆提炼（`turn.end`、`session.archive`）、「记住：」直存（`prompt.before`） | **P1 已实现** `prompt.before`、`turn.end`、`session.archive`（native） |
| `messageBlocks` | 在时间线里用组件画某类工具结果 | worker | 操控电脑截图、知识库出处 | P2 |
| `approvalPolicies` | 工具调用的自动批准或拒绝规则 | worker | MCP 写审批 | P3 |
| `agents` | 新增 Agent：ACP 方言、启动参数、状态识别，纯数据描述 | declarative | OpenCode、Gemini、Kimi 方言 | P3 |
| `models` | 模型服务商和模型列表 | declarative | 模型设置 | P3 |

### 4.2 工作台界面

| 扩展点 | 用来做什么 | 档位 | 首个使用者 | 期 |
|---|---|---|---|---|
| `commands` + `keybindings` | 命令面板条目、快捷键；可以只指向内核已有动作 | declarative | 各内置插件的动作 | P1 |
| `menus` | 会话行、项目行、消息、输入框「+」、工具栏菜单 | declarative | 操控电脑（输入框）、归档 | P1 |
| `settings` | 插件自己的设置项，按 schema 自动画表单 | declarative | 记忆提炼模型、知识库检索条数 | P1 |
| `settingsPages` | 设置里的整页 | native（P2 开放组件） | 插件、MCP、技能、知识库、记忆五页 | P1 |
| `sidebarPanels` | 侧栏入口，用组件树绘制 | worker | 任务来源 | P2。`pages`（主区域整页）不做：B-6 的页面仍由内置插件提供，见 [M6_DESIGN.md §5.2](M6_DESIGN.md#52-pages) |
| `statusBarItems` | 状态栏项，worker 可以更新 | declarative / worker | 上下文用量、MCP 进程 | P2 |
| `composerActions` | 输入框按钮、附件来源 | native / worker | 语音、快速截图、禅道待办 | **已实现**：内置插件可注册底栏按钮；本地 Worker `^1.6` 可声明底栏按钮和附件来源，按入口授权，只交付草稿内容。见 [M4 输入框入口](PLUGIN_UI_M4.md#第五批输入框入口) |
| `themes`、`iconThemes`、`languagePacks` | 颜色、图标、界面语言 | data | 内置主题 | P2 |

桌面通知不是扩展点，是宿主 API（§4.4）。

### 4.3 项目与任务

| 扩展点 | 用来做什么 | 档位 | 首个使用者 | 期 |
|---|---|---|---|---|
| `views[].surface = "taskSource"` | 事项列表、详情、截图、提议和经确认的写回 | 原生 Rust 任务来源或 Worker | 禅道、事件工单 | [任务来源与授权](PLUGIN_HOST_INTERFACES.md#310-任务来源-tasksource) |
| `automationTriggers` / `automationActions` | 自动化的触发条件和完成后动作 | worker `^1.7` | 自动化 | **已实现**（M6） |
| `jobs` | [插件任务作为计划主体](PLUGIN_JOBS.md)，支持启动、进度、取消、接续和结果引用 | 本地 MCP 服务 / Worker | Test Lab 和通用示例 | **提案** |
| `reviewProviders`、`commitMessage` | 审查意见、提交说明生成，需要 `changes:read` | worker `^1.7` | 改动页、提交弹窗 | **已实现**（M6） |
| `handoffTargets` | 把交接说明发到外部目标 | worker `^1.7` | 交接 | **已实现**（M6） |
| `fileViewers` | 某类文件的预览和查看 | worker | 附件预览 | P3 |
| `backgroundTasks` | 定时后台任务，插件停用时一起停 | native | 知识库增量索引、记忆备份和整理 | **P0 已实现** |

### 4.4 宿主 API（worker 能调用的）

和贡献点不同，宿主 API 是插件运行时主动调用的方法。每个方法都要求对应能力，没有就返回 `capability_denied`。

| 方法组 | 能力 |
|---|---|
| `storage.*`、`settings.*` | `storage:own`、`settings:own`：只能读写自己的数据 |
| `secrets.*` | `secrets:own`：存钥匙串，插件看不到别人的密钥 |
| `http.fetch` | `network`：只能访问清单列出的源 |
| `process.spawn` | `process`：只能运行清单列出的命令，参数是 argv，不经过 shell |
| `project.readFile` / `project.writeFile` | `project:read`、`project:write`：只限当前项目，写入要审批 |
| `sessions.list` / `sessions.read` | `agent:read` |
| `sessions.prompt` / `sessions.create` | `agent:prompt`、`agent:launch`：每次显示来源插件 |
| `notifications.show` | `notifications` |
| `ui.quickPick` / `ui.confirm` / `ui.form` | 无：弹出宿主自己画的选择、确认、表单 |
| `events.subscribe` | 按事件所属领域要对应的 `*:read` |
| `services.call` | 调别的插件提供的服务，见 §6 |

操控电脑不对第三方开放成通用 API；仍走现有的「选窗授权 + 逐次确认」。

## 5. 运行方式三档（第三方）+ 内置

| 档位 | 包里有什么 | 能做什么 | 安装时 |
|---|---|---|---|
| `data` | 只有 JSON、图片、翻译 | 主题、图标、语言包 | 直接装 |
| `declarative` | 加上命令绑定、菜单、设置、MCP、技能、提示词模板 | 不跑插件代码；MCP 命令按现有清单确认 | 列出命令和网址 |
| `worker` | 加上 `main` 入口 | 用到需要代码的扩展点和宿主 API | 列出全部能力，逐项确认 |
| `native` | 受信任的独立 Rust 库或内置代码 | 直接实现 GPUI，由组合层链接并通过注册表启用 | 随应用交付，无普通安装包入口 |

**worker 的运行方式：**

- **当前状态**：第一批 [可信 Worker](PLUGIN_WORKER_DEV.md) 支持从本地文件夹明确授权后安装，也支持本地开发模式。本节其余描述是平台设计目标，不代表都已开放。
- **协议**：标准输入输出上的 JSON-RPC，每行一条（NDJSON），和现有 MCP 桥一样。协议与语言无关，任何可执行程序都能实现。
- Worker 的现有作者 SDK 使用 TypeScript。该运行环境仅适用于选择此入口的插件。原生页使用 Rust SDK，进程服务也可使用 Rust 二进制。
- **生命周期**：按 `activation` 懒启动；空闲 10 分钟停止；崩溃后按 1、5、30 秒退避重启，连续 3 次失败就标为「出错」，等用户手动重试。
- **隔离**：Worker 使用独立进程和环境变量白名单。macOS 使用 `sandbox-exec`，Linux 使用 Landlock ABI v3 和 seccomp，Windows 使用 AppContainer 和 Job 对象。`^1.7` 插件需要声明 `network`、`process` 才能联网、执行系统程序。各平台验收情况见 [扩展路线图 §6.8](EXTENSION_ROADMAP.md#68-测试和验收)。
- **限额**：单次调用 60 秒，钩子 2 秒，单条消息 8 MiB，每个插件最多 4 个并发调用。
- **QuickJS 工具运行时**保留为 `declarative` 档里的「纯计算工具」，不再扩展。

**钩子规则**（照 Orca）：按插件安装顺序依次执行，每个最多 2 秒；超时、出错或崩溃默认放行，清单里写 `onError: "deny"` 就改为拒绝。能改提示词或拦工具的钩子，安装时单独标出来，也可以在设置里单独关掉。

**已实现的部分**（`plugins/hooks.rs`）：
- `Ctx::before_prompt(OnError, f)`：`prompt.before`。返回 `Pass`、`Notify`（照常发送并提示）、`Done { notice, note }`（钩子已经办完这件事：提示用户 `notice`，并给 Agent 附一句 `note`，免得它再做一遍）、`Rewrite`（换掉正文，后面的钩子看到新正文）或 `Deny`（不发送，草稿保留）。`note` 跟着消息发给 Agent，但时间线、编辑和标题里都不显示（`plugins::attach_notes` / `strip_notes`，由 `knowledge::split_context` 统一去掉）。
- `Ctx::on_turn(Moment::TurnEnd | Moment::Archive, f)`：`turn.end` 和 `session.archive`。拿到的是用户消息原文（已去掉附带的参考资料），可以返回一个带延迟的 `Job`。`turn.end` 的 Job 在用户再发消息时取消；归档的 Job 一定会跑。
- 钩子只拿纯数据（`Conversation`：数据目录、项目、对话 ID、是否群聊 / 关联 / 自动化、本对话的扩展开关），碰不到界面。每个钩子在单独线程上跑，2 秒后不再等；崩溃按出错处理。
- 会话一侧只调 `plugins::before_prompt`、`plugins::listens`、`plugins::after_turn`，不提任何具体功能。

## 6. 生命周期、依赖和出错

- **状态**：未启用 → 等待依赖 → 运行中 / 出错。停用时按启用的反顺序释放它注册的一切，包括后台任务、贡献和服务。
- **依赖**：`requires` / `provides` 用服务名表达，比如 `tasks`、`knowledge`、`taskSource/zentao`。内核本身提供的服务列在 `plugins::CORE`。缺服务的插件停在「等待依赖」；提供方被停用，依赖它的插件一起停。
- **出错隔离**：一个插件启动失败、贡献报错或崩溃，只影响它自己。对话启动时某个插件的 `agentContext` 出错，就记日志并跳过它，对话照常开始。界面贡献出错时，在它的位置显示「这个插件出错了」和「重试」。
- **内置插件的开关**：只有当一个功能的所有部分都已经挪进插件，设置里才给它显示开关，避免「关了但还有一半在工作」。正在被使用的插件（比如已有知识库）停用时只隐藏入口，不删数据。
- **配置**：`<数据目录>/plugins.json`，只记录用户改过的项：`{"v":1,"builtin":{"dolina.memory":{"enabled":false}}}`。文件读不出来时保留原样、所有插件按默认启用，不覆盖用户文件。文件修改后，下一次对话启动时生效，不用重启应用。

### 6.1 签名事项插件升级后的登录

宿主在安装发布成功后核对相邻的两份扩展库记录，冷启动也会补做一次。实现见 [登录迁移](../crates/dolina/src/task_sources/upgrade.rs)。此处仅适用于提供原生事项适配器的签名桌面包。未签名的目录、仅 Worker 的来源、MCP OAuth 和其他类型的秘密仍按各自原有规则处理。

- 两个包都必须通过宿主内置的同一发行公钥验签，插件 ID、安装存储标识、作用范围和已批准的页面相同。只接受语义版本升高的更新。旧版可以使用旧 SDK，迁移不加载旧代码。
- 事项 API、能力集、扩展点声明、观察权限、事项来源和原生认证协议版本必须一致。已签名的 Worker 配套桌面包可以按同一规则升级为纯原生任务包。源文件指纹可以变化。变更认证方法或凭据用途时，适配器开发者必须更新 `Registration.revision`。
- 旧连接必须精确绑定上次安装快照和当时的页面授权代次。当前页面授权必须来自这次升级。停用再启用、撤权重授、回退、同版本替换、连接已断开或无法证明连续升级时均不继承。普通插件安装审核仍然执行。
- 宿主加锁重读 `connection.json`，原子更新适配器绑定，清除历史常驻写权限。账号、站点、项目隔离以及钥匙串引用保持不变。迁移不读取或复制密码。新适配器用原有凭据建立自己的服务会话。旧进程、Agent 工具授权和待执行的写回确认仍受原快照约束。
- 若旧客户端刚做过一次升级，仍有对应的 `library.json.bak` 与前一版签名包，新客户端首次启动也能核对。若期间已有其他扩展库写入覆盖该记录，需重新连接。不会扫描历史版本猜测应恢复哪个登录。

## 7. 界面扩展怎么画

M4 第一批开发档的组件、动作边界及审核状态见 [侧栏入口和插件页](PLUGIN_UI_M4.md)。下面较长的组件清单是后续目标，不代表已开放。

**可信原生插件优先直接实现 GPUI。** 插件持有视图实体和交互状态，按需使用宿主设计系统和受控操作。原生页面布局不经过 JSON。普通进程插件走以下组件协议。

- worker 返回一棵 JSON 组件树，例如 `{"type":"list","items":[…]}`；Dolina 用 `gpui-kit` 和统一原型里的样式绘制。
- **第一批组件**：`Stack`、`Row`、`Text`、`Heading`、`Markdown`、`Badge`、`Button`、`IconButton`、`Input`、`Textarea`、`Select`、`Switch`、`Checkbox`、`List`/`ListItem`、`Table`、`KeyValue`、`CodeView`、`Diff`、`Image`、`Progress`、`Spinner`、`EmptyState`、`Callout`、`Tabs`、`Form`（由 JSON Schema 生成）。
- 组件对应 Orca 的 `components` 面板，但只收语义属性，不收颜色、像素或类名，这样插件自动跟随主题和统一原型。
- **交互**：点击、修改、提交作为事件发回 worker，worker 返回新的组件树或只返回改动的部分。宿主做 100 毫秒节流，单棵树最多 2000 个节点。
- **焦点**：遵守 AGENTS.md。新打开的插件面板和弹窗，焦点放在容器上；裸回车不触发按钮。
- **能力探测**：`ui.has("Table", "selectionMode")`，旧版本 Dolina 不认识的组件显示占位，不让整页出错。
- 自由网页面板（wry WebView）放到 P3 评估，前提是 GPUI 能稳定嵌入，并且隔离方式比照 Antumi 的 iframe + CSP。

两条路径都遵循统一原型、键盘、焦点和性能约定。原生插件可私有实现领域组件。需要跨插件共享时再提取通用控件。

## 8. 权限总表

安装时单列项目目录和来源对话权限。插件显式声明 `context` 后，宿主按当前对话传递项目名、根目录、额外目录或对话 ID。已授权的本地 stdio 服务可通过 MCP roots 读取项目目录。项目列表、选目录、忘记项目只通过宿主界面操作。审批类别包括读取、设备、执行、外部访问和破坏性操作，破坏性操作每次确认。Worker 的网络和进程权限由沙箱独立控制。

| 能力 | 意味着 | 确认方式 |
|---|---|---|
| `storage:own`、`settings:own`、`secrets:own` | 只碰自己的数据 | 安装时列出，不单独弹窗 |
| `network`（带源列表） | 访问这些网站 | 安装时列出源 |
| `process`（带命令列表） | 在电脑上运行这些命令 | 安装时必须勾选「我知道它会运行这些命令」 |
| `project:read` / `project:write` | 读写当前项目文件 | 读：安装时列出；写：逐次审批 |
| `agent:read` | 读会话列表和状态 | 安装时列出 |
| `agent:prompt`、`agent:launch` | 替你给 Agent 发消息、开新对话 | 安装时列出，消息上标出来源插件 |
| `hooks`（`prompt.before`、`tool.before`） | 能改写提示词、拦截工具 | 安装时单独标出，设置里可以单独关 |

内置插件也声明能力，在「插件 → 内置」的展开详情中显示。

## 9. 内置功能的迁移顺序

原则：一次挪一个功能，先挪「往 Agent 注入」这类没有界面的部分，再随着界面扩展点开放挪界面部分。挪完的部分要删掉内核里的特判。

| 内置插件 | 现在的代码 | 用到的扩展点 | 期 |
|---|---|---|---|
| `dolina.knowledge` 知识库 | `builtin/knowledge.rs`；检索在 `extensions/knowledge.rs`、`history.rs`；`@` 引用在 `pane.rs` | agentContext ✓、backgroundTasks ✓、contextProviders、mentions、settingsPages | P0 / P1 / P2 |
| `dolina.memory` 记忆 | `builtin/memory.rs`，包括「记住：」和提炼的触发；存储和提炼在 `knowledge.rs`、`distill.rs` | agentContext ✓、backgroundTasks ✓、hooks ✓、settingsPages | P0 / P1；除设置页外可以整体开关 |
| `dolina.computer` 电脑控制 | `builtin/computer.rs`；驱动在 `extensions/computer.rs`；输入框「扩展」里的选窗口 / 停止控制由插件注册，插件关闭时入口隐藏；卡片检查驱动是否安装、macOS 是否给了驱动「辅助功能」和「屏幕录制」 | agentContext ✓、composerActions ✓（部分）、messageBlocks | P0 / P2 |
| `dolina.skills`、`dolina.mcp`、`dolina.market` | `catalog.rs`、`bridge.rs`、`extensions/settings.rs` | agentContext、settingsPages、slashCommands | P1 |
| `dolina.voice` 语音 | `builtin/voice.rs` 注册底栏按钮，`voice.rs` 负责听写 | composerActions ✓ | P2 |
| `dolina.automation` 自动化 | `builtin/features.rs` 注册；`automation.rs`、`workspace/automation.rs` | automationTriggers/Actions ✓ | **已实现**（M6），可以关 |
| `dolina.changes` 改动与提交 | `builtin/features.rs` 注册；`review.rs`、`commit_dialog.rs` | reviewProviders ✓、commitMessage ✓ | **已实现**（M6），可以关 |
| `dolina.handoff` 交接 | `builtin/features.rs` 注册；`handoff.rs` | handoffTargets ✓ | **已实现**（M6），可以关 |

**留在内核：** 窗口、分屏、会话和时间线、Agent 驱动、存储、审批界面、模型配置、更新、插件运行时本身。

### 9.1 移除业务插件后的核心约束

宿主可以拥有通用的任务记录、资源引用和事项协议。平台名称、规则、断言、设备租约、业务系统 URL、认证流程和状态映射均在插件内。旧页面通过兼容适配器保留到迁移通过，清理时移出默认宿主。代码审查同时检查依赖图、注册表与真实调用路径，不能只查产品名称。

## 10. 分期和验收

本轮执行 [N0–N6 交付表](PLUGIN_INTEGRATION_REVIEW.md)。以下历史阶段用于理解已存在的 Worker、市场与内置功能，不决定新原生插件的开发顺序。

| 期 | 内容 | 验收 |
|---|---|---|
| **P0（已实现）** | 内核：清单、注册、启停、依赖、API 版本检查、`plugins.json`、出错隔离；`agentContext` 和 `backgroundTasks` 两个扩展点；知识库、记忆、操控电脑的注入和后台任务改走内置插件；边界测试 | 离线测试：在 `plugins.json` 里停用记忆后，对话不再注入记忆说明和 `dolina-memory`；一个插件出错不影响其他插件；内核源码不引用 `builtin::<id>` |
| P1 | `commands`、`keybindings`、`menus`、`settings`、`slashCommands`、`hooks`（已实现 `prompt.before`、`turn.end`、`session.archive`）、`contextProviders`；五个设置页挪进内置插件；设置里加「插件 → 内置」列表（**已实现**，原型 `design/dolina-prototype.html#settings-plugins-builtin-open`） | 已通过（离线）：记忆的提炼和「记住：」改走钩子，在 `plugins.json` 里停用记忆后，「记住：」不保存、不安排提炼；钩子超时、出错、崩溃放行，`OnError::Deny` 时拒绝。内置列表（离线 + 实机，2026-12-07）：卡片只读清单里的 `card`，测试保证列出的扩展点和 `apply` 实际注册的一致；记忆开关就是记忆页总开关；电脑控制开关写 `plugins.json`（保留文件里其他字段，读不了的文件不动），关闭后输入框「扩展」里的电脑控制入口消失；1440 / 900 宽度下按原型折叠、隐藏设置按钮。真实模型：隔离数据目录里用 Pi（DeepSeek-Flash）发「记住：…」，当场提示「已记住，范围为当前项目」，记忆文件写入隔离目录。跟进（2026-12-07）：离线测试覆盖 `Done` 决定、备注不进时间线、`memory_save` 遇到已存在的同义记忆直接返回「已经记住了」、`cua-driver permissions status --json` 的解析和超时；实机里卡片后台检查显示「未安装驱动」，打开电脑控制后输入框「扩展」里的「当前窗口 / 选择窗口」由插件注册、外观不变。真实模型：Pi（DeepSeek-Flash）收到「记住：QA 第二个暗号是 DOLINA-8842…」，提示已记住、时间线只显示原话，会话文件里带着备注，Pi 只回复 OK，没有再调用 `memory_save`，记忆只存了一份。「需要系统授权」本机没装驱动，只做了离线解析测试 |
| P2 | worker 宿主 + TypeScript SDK + 组件树；`sidebarPanels`、`statusBarItems`、`composerActions`、`messageBlocks`、`taskSources`、主题和语言包；第一个外部插件：禅道任务来源 | 从文件夹安装禅道插件，确认能力，侧栏出现页面，同步到任务，Pi 在对话里引用一条 Bug |
| **P3（已实现，M6）** | `agents`、`models`、自动化、审查、提交、交接扩展点；系统级沙箱（macOS）；WebView 不做 | 每个扩展点各有示例插件并通过测试，验收见 [EXTENSION_ROADMAP.md §6.8](EXTENSION_ROADMAP.md#68-测试和验收) |

插件三标签原生验收（2026-12-07，隔离数据，**未调用模型**）：

- 已安装：默认页、空状态、文件夹安装清单；实际安装仓库自带的 Text Tools，确认卡片、启停和项目范围切换。
- 内置：知识库锁定、记忆启停和折叠、电脑控制未安装驱动。未给操作系统授权，也未制造知识库启动故障。
- 市场：Claude 和 Codex 官方目录实际加载；切换来源、搜索及无结果、连续输入保留焦点、添加来源表单、从市场打开真实安装清单。应用只显示目录实际提供的元数据；无版本信息时不猜测更新版本，仍可在已安装插件的菜单里检查更新。
- 交互：1440 / 900 宽度对照原型，窄窗市场控件自动换行；检查深浅主题、方向键及 Home / End、安装弹窗裸按 Enter 不会提交。离线 GPUI 测试覆盖标签与详情切换、720 / 900 / 1440 尺寸和初始焦点。
- 原生界面已接入「只在手动开启时」和「卸载插件」。隔离数据、未调用模型：将 Text Tools 设为手动，第一条对话打开后出现 `pg-text-tools`，第二条对话默认关闭且没有这个服务；900 宽度确认弹窗裸按 Enter 不提交，取消不卸载，明确确认后从已安装列表和对话扩展移除。离线测试同时覆盖卸载清除插件带来的技能、服务及知识库，保留原始文件和无关扩展。

手动开启和卸载的行为：

- 「只在手动开启时」不自动加载插件；单聊的「扩展」面板提供按插件开关。选中的是本对话里的本次插件安装快照，只对这条对话生效，重启应用后保留（存在 `conversations/<id>/extension-overrides.json`）；更新、回退或重装后需重新开启。插件全局停用优先；插件的技能、MCP 和知识库仍受各自的开关、作用范围和现有权限约束。下一条空闲消息刷新扩展清单；不会撤回已发送的内容，也不会中断正在进行的调用。
- 「卸载插件」须二次确认；一次写入移除插件、其拥有的技能、MCP 服务、知识库、索引来源和回退记录。不删除原始文件、安装来源、既有对话或无主的功能；本机快照和旧索引暂作为不可用的缓存保留。卸载后，下次调用旧桥接服务也无法通过当前注册校验。

Pi 真实会话复测（2026-12-07，隔离目录，模型 `magpie/qoder/dfmodel`）：新对话 A 手动开启 Text Tools 并单次批准 `make_slug`，Pi 的工具结果为 `{"slug":"pi-qa-alpha-1417-手动开启"}`，MCP 日志记为成功。新对话 B 未开启，清单不含 `pg-text-tools`，Pi 返回 `PLUGIN_UNAVAILABLE`，未调用工具。卸载后继续原来的 A（同一个 Pi 原生会话文件），下一轮清单不含 `pg-text-tools`；Pi 通过历史记得工具名并尝试调用，实际返回 `Tool … not found`，随后回复 `PLUGIN_UNAVAILABLE`。整轮复测 MCP 日志只有第一次工具调用成功。

用第三方原包重复同一流程（2026-12-07，同一隔离目录，真实 Pi 模型 `magpie/qoder/dfmodel`）：通过 `npm:@magpie-community/tools-calc@0.1.0` 导入 Magpie Calc，安装快照与之前保留的发行包内容逐文件一致。A 手动开启且单次批准后，`eval` 对 `(2^127+1419)/97` 返回精确分数 `170141183460469231731687303715884107147/97`；B 未开启，工具清单不含 Calc，回复 `PLUGIN_UNAVAILABLE`，未调用。卸载后继续同一条 A，Pi 请求 `eval` 时收到 `Tool mcp__pg_magpie_calc__eval not found`；卸载后的清单不含 Calc，MCP 日志只有第一次调用成功。

开发者体验和扩展点一起做：每开放一个扩展点，同时提供示例插件、类型定义和文档。像 Orca 一样，再附一份「写 Dolina 插件」的技能，让 Agent 也能帮开发者写插件。

## 11. 代码落点

- `crates/dolina/src/plugins/`：内核，包括清单、运行时、配置和扩展点类型。等 worker 宿主出现，再拆出 `dolina_plugin_api`（协议和类型，给 SDK 生成定义用）。
- `crates/dolina/src/builtin/`：内置插件，一个插件一个文件，`builtin/mod.rs` 是唯一的注册清单。
- 边界测试 `plugins::tests::core_does_not_name_builtins`：`builtin/` 以外的源码不得引用具体的内置插件，内置插件之间也不互相引用。
- `crates/dolina/src/extensions/plugin_cards.rs`：「插件 → 内置」卡片，只读 `plugins::plugins()` 和清单里的 `card`（图标、说明、扩展点、开关方式、设置页、外部检查），不认识任何具体插件。测试 `builtin::tests::cards_list_exactly_the_extension_points_each_plugin_registers` 保证卡片列出的扩展点和插件实际注册的一致。
- 边界测试同时检查 `builtin/` 以外的源码不出现 `"dolina.<id>"` 字符串，不能按 ID 判断某个内置插件开没开。输入框「扩展」菜单只调 `plugins::composer_rows`。
- 卡片的外部检查（`Card.check`）可能要问别的程序，比如 `cua-driver permissions status --json`，所以卡片页在后台线程跑它，结果缓存 `plugins::CHECK_EVERY`（30 秒）。检查返回的 `Warning` 带修复动作：`Fix::Open(url)` 打开网页，`Fix::Run(f)` 启动外部程序（比如 `cua-driver permissions grant` 授权向导）。
