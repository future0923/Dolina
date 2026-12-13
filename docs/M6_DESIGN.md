# M6 平台完善技术设计

> 实现与验收记录见 [EXTENSION_ROADMAP.md §6.8](EXTENSION_ROADMAP.md#68-测试和验收)。Linux Worker 已在 Ubuntu 验证，Windows 已通过交叉编译检查，待运行验收。`agents` 的真实验证使用 OpenCode ACP。

本文记录 `agents` 和 `models` 两个扩展点、P-11 Worker 系统级沙箱、B-6 自动化与改动、提交、交接的插件化，以及取消 WebView 的决定。验收范围见 [EXTENSION_ROADMAP.md](EXTENSION_ROADMAP.md)，使用说明见 [EXTENSIONS.md](EXTENSIONS.md)。

依据：2026-12-12 的工作区代码（未提交），macOS 27.2.1，Node 26.14.0，以及当天的 `sandbox-exec` 实测。用户已授权本期界面改动不单独审核：先改统一原型，再按原型实现。

## 1. 范围和顺序

| 项 | 改造前 | 本文结论 | 界面 |
|---|---|---|---|
| `agents` | 清单能解析和校验，运行时不读 | §2：只支持 ACP，按 `AgentKind::Plugin` 接入，首版只进单聊 | Agent 选择、设置的 Agent 列表 |
| `models` | 同上，格式是平铺的模型列表 | §3：改为「服务商预设」，出现在添加供应商弹窗；写入仍由用户确认 | 添加供应商弹窗的预设 |
| P-11 | Worker 是普通 Node 进程 | §4 按平台使用 macOS `sandbox-exec`、Linux Landlock 和 seccomp、Windows AppContainer 和 Job 对象，新增 `network`、`process` 权限 | 插件卡片、安装确认的权限行 |
| B-6 | 四个功能写死在内核，不能关，第三方不能接入 | §5 挂成三个可关的内置插件，开放五个 Worker 扩展点 | 提交弹窗、改动面板、交接弹窗、自动化编辑器、插件页 |
| WebView | 待评估 | §6：不做 | 无 |

顺序：`agents`/`models` → P-11 → B-6。P-11 先于 B-6，因为 B-6 会把改动内容交给第三方 Worker，沙箱先到位。

## 2. `agents`：插件提供的 Agent

### 2.1 清单

```json
"contributes": {
  "agents": [{
    "id": "kimi",
    "name": "Kimi CLI",
    "protocol": "acp",
    "command": "kimi",
    "args": ["acp"],
    "mark": "K",
    "modes": [
      { "mode": "ask", "value": "default" },
      { "mode": "bypass", "value": "yolo" }
    ]
  }]
}
```

- `protocol` 只接受 `acp`。pi、Codex、Claude 是各自的私有协议，不能用数据描述，已有内置适配。
- `command` 是裸命令名，按 `PATH` 查找，和内置 Agent 一样也可以用 `PEREGRINE_AGENT_<ID>_BIN` 覆盖。不能指向包内文件：声明式插件不带可执行代码。
- `modes` 可省略，省略时只有「询问」。`mode` 取 `ask`、`acceptEdits`、`bypass`，`value` 是 Agent 在 `session/setMode` 里用的值。不支持原生只读；只读对话沿用驱动现有做法：保持询问模式，拒绝所有写入。
- `mark` 是列表里显示的一个字符，省略时取名称首字。颜色统一用中性色，不让插件自选。
- 上限 8 个。ID 在已安装插件之间不能重复，也不能和内置 Agent 重名。
- 清单要求 `api: ^1.3`。这是声明式清单的版本号，与 Worker 清单的 `^1.3`–`^1.6` 是两套编号，互不通用。

### 2.2 运行时

- `AgentKind` 新增 `Plugin(&'static PluginAgent)`。`PluginAgent` 由安装快照里的声明生成，按「插件 ID + 快照 + Agent ID」驻留一次，仍然是 `Copy`。
- 适配器是通用的 `agent_acp::GenericAdapter`：方言由声明生成（`id`、`name`、`modes`），其余取标准 ACP 行为：`session/load` 恢复、无重试元数据、拒绝不终止本轮。模型目录用一次短进程 `session/new` 读取 `configOptions` 或 `availableModels`，与 Gemini 的探测相同。
- `AgentKind::ALL` 改为 `AgentKind::all()`：五个内置加上当前启用插件的 Agent。`AgentHost` 的定长数组改成按 Agent 存的表。
- 会话里记下的 Agent ID 为 `plugin:<插件 ID>/<Agent ID>`。插件停用或卸载后，旧会话照常显示，但不能继续发送，提示「提供它的插件已停用」。重新启用即可继续。
- MCP、技能和记忆按标准 ACP 的 `session/new.mcpServers` 注入，和 OpenCode、Gemini 相同；Agent 自己管理的配置不改。
- 首版只进单聊：不出现在群聊成员、交接目标和自动化执行者里。这几处都依赖各 Agent 的专门处理，以后按需要逐个开放。

### 2.3 安装与安全

- 安装确认和 MCP 本机命令一样，列出「会启动本机命令 `kimi acp`」。读取清单和安装都不运行它。
- 第一次在对话里选它时才探测是否已安装；找不到命令时提示「找不到 kimi，请先安装」，不给安装命令。

### 2.4 界面

- 新对话的 Agent 选择和设置里的 Agent 列表，在内置项之后加「插件提供」分组；每行副标题是「来自 <插件名>」。
- 未安装命令的插件 Agent 显示在「未安装」里，和内置的缺失 Agent 一样。

## 3. `models`：服务商预设

把平铺的模型列表改成服务商预设。用户在「添加供应商」里选中它，填好密钥后保存。保存仍走现有的 `save_provider`，写入 pi 或 Codex 的配置；插件本身从不写 Agent 配置。

```json
"contributes": {
  "models": [{
    "id": "moonshot",
    "name": "Moonshot",
    "baseUrl": "https://api.moonshot.cn/v1",
    "api": "openai-completions",
    "keyRequired": true,
    "models": [
      { "id": "kimi-k2", "name": "Kimi K2", "contextWindow": 131072, "maxTokens": 8192, "reasoning": true }
    ]
  }]
}
```

- `api` 取 `openai-completions`、`openai-responses`、`anthropic-messages`、`google-generative-ai`。`baseUrl` 必须是 `https://`，只有回环地址允许 `http://`。
- 每个插件最多 8 个预设，每个预设最多 64 个模型。
- 预设排在内置 5 个之后，标签旁注明来源插件。选中后自动填好名称、地址、接口和模型列表，用户仍可修改。
- 插件停用或卸载只是让预设消失，已经保存的供应商属于用户，不删除。
- 清单要求 `api: ^1.3`。上一轮按平铺模型列表做的格式还没发布，直接替换。

## 4. P-11：Worker 系统级沙箱

### 4.1 实测

2026-12-12 在本机用 `sandbox-exec` 跑 Node 26：只允许读系统库、Node 安装目录和包快照，只允许写插件数据目录。结果 Node 正常启动，读 `~/.zshrc` 被拒，写数据目录成功，`fetch` 被拒。注意要点：

- 配置里的路径必须是真实路径。`/var/folders` 是指向 `/private/var/folders` 的符号链接，按链接写会匹配不上。
- 当前目录也必须在允许读取的范围内，所以 Worker 以包快照为当前目录启动（现状如此）。

### 4.2 权限

Worker 新增两项权限，和现有三项一样在安装时逐项确认，更新多出来时重新确认：

| 权限 | 清单写法 | 允许什么 |
|---|---|---|
| 网络 | `network` | 对外 TCP 连接和 DNS。`sandbox-exec` 不能按域名放行，所以是整体放行；界面照实写「可以访问网络」 |
| 运行本机程序 | `process` | 执行 `/usr/bin`、`/usr/sbin`、`/bin` 下的系统程序。子进程继承同一个沙箱 |

### 4.3 沙箱规则

- 默认全部拒绝。
- 读：系统库和框架、Node 安装目录、包快照、插件数据目录、本次的临时目录。
- 写：插件数据目录和本次的临时目录。Worker 的 `TMPDIR` 指向这个临时目录，`os.tmpdir()` 因此也落在沙箱里。
- 网络：有 `network` 才放行。
- 执行：只能执行 Node；有 `process` 时再加系统程序目录。

### 4.4 兼容旧插件

已经发布的 Worker API（`^1.3`–`^1.6`）没有网络和进程权限，示例里的禅道要联网，截图要调用 `screencapture`。直接收紧会让它们失效，所以：

- 声明 `^1.7` 的 Worker 严格按 §4.2 授权。
- `^1.6` 及更早的 Worker 视为已获网络和进程权限，但文件读写同样受沙箱限制。读不到用户主目录，这是沙箱最主要的保护。
- 新版示例插件升到 `^1.7`，并显式声明需要的权限。

### 4.5 失败与平台

- `sandbox-exec` 不存在或沙箱启动失败时，Worker 不启动，插件卡片显示「无法启动沙箱」。不静默退回无沙箱运行。
- 开发宿主（`peregrine-plugin run`/`watch`）同样在沙箱里运行，开发时就能发现越权。
- 苹果已把 `sandbox-exec` 标为弃用，但系统仍自带且可用。将来被移除时会落入上一条，插件停止运行而不是失去保护。
- Linux、Windows 同样不退回：内核或系统不支持时，Worker 不启动并显示「无法启动沙箱」及原因。

### 4.6 界面

插件卡片和安装确认里，原来的「可信插件」标识改为「沙箱运行」，权限行增加「可以访问网络」「可以运行本机程序」。

### 4.7 Linux

Peregrine 以 `--plugin-sandbox <规则>` 重新启动自己，在这个进程里收紧权限，然后直接 `exec` Node。Worker 进程号不变，停止和退出照旧。

- Landlock 要求 ABI v3 或以上。系统运行库和配置、插件包、Node 可读，数据目录、临时目录和空设备可写。Node 和 ELF 加载器可执行，授权 `process` 后额外允许执行系统程序。
- **网络：seccomp。** 没有 `network` 时，`socket()` 只允许 Unix 域，其余返回「权限不足」；Landlock 的网络规则要 6.7 内核，seccomp 在所有支持的内核上都能挡住 TCP、UDP 和 DNS。
- `io_uring_setup` 一律返回「不支持」：`io_uring` 的建连不经过 seccomp。Node 的 libuv 会自动退回 epoll。
- 先设 `no_new_privs`，再加 Landlock、seccomp，规则对之后的子进程同样有效。
- 宿主和启动助手均检查 Landlock 版本。文件访问规则必须完整应用才能运行 Node。

### 4.8 Windows

Peregrine 同样以 `--plugin-sandbox <规则>` 启动一个守护进程，由它在 **AppContainer** 里启动 Node 并等待退出。

- **文件** 每次启动将 `node.exe` 复制到本次运行的私有目录，保留系统安装目录原有权限。容器对包快照和 Node 副本有读取和执行权限，对插件数据目录和独立的 `scratch` 子目录有读写权限。`TEMP`、`TMP`、`TMPDIR` 均指向 `scratch`。
- **网络：** 有 `network` 时给容器 `internetClient` 和 `privateNetworkClientServer` 能力，否则不给，连不出去。
- **运行程序：** AppContainer 挡不住执行系统目录里的程序，所以用 Job 对象：没有 `process` 时进程数上限为 1，Node 起不了子进程。
- Job 对象设为「关闭即结束」：守护进程被宿主停止时，Node 一起结束。
- 标准输入输出由守护进程原样交给 Node；退出码原样返回。
- 容器名按插件 ID 和数据目录生成，同一插件复用一个容器身份。

### 4.9 验收方式

- macOS：本机真实 `sandbox-exec`。
- Linux arm64 测试程序在宿主交叉编译，通过 Lima 在 Ubuntu 24.04 内核 6.8 上使用真实 Node 22.16 执行。
- Windows x64 和 arm64 已链接独立测试程序，尚未在 Windows 运行。[验收说明](../crates/peregrine_sandbox/WINDOWS_QA.md)区分离线检查和联网检查。

## 5. B-6：自动化、改动与提交、交接

### 5.1 内置插件，可以关

| 内置插件 | 包含 | 关掉后 |
|---|---|---|
| `peregrine.automation` 自动化 | 侧栏「自动化」、计划调度 | 入口隐藏，计划不再触发，已有计划和记录保留 |
| `peregrine.changes` 改动与提交 | 「改动」面板、提交弹窗、AI 生成提交说明 | 面板和提交按钮隐藏；Git 本身不受影响 |
| `peregrine.handoff` 交接 | 会话菜单的「交接给…」 | 菜单项隐藏，已有交接记录照常显示 |

开关在插件页，和其他内置插件一样。第三方扩展点挂在对应内置插件上：内置插件关掉时，相关第三方入口一起隐藏。

### 5.2 `pages`

已由 Worker 视图的 `sidebarPage` 覆盖（M4 已验收）。不再另设 `pages` 扩展点，从预留名里移除。

### 5.3 Worker 扩展点

都要求 Worker API `^1.7`。宿主按「插件启用、在当前项目范围内」筛出目标再调用，与现有任务来源相同。每次调用限时 30 秒，用户可在界面上停止；超时或出错只在界面上报错，不影响内置功能。

| 扩展点 | 清单 | 宿主调用 | 返回 | 需要的权限 |
|---|---|---|---|---|
| `commitMessage` | `{ "title": "按团队规范生成" }`，每个插件最多一个 | `commitMessage.generate`：项目、要提交的文件列表、差异（最多 64 KB） | `{ message }` | `changes:read` |
| `reviewProviders` | `[{ id, title }]`，最多 4 个 | `review.run`：同上 | `{ comments: [{ path, line?, severity, text }] }`，最多 100 条 | `changes:read` |
| `handoffTargets` | `[{ id, title, description? }]`，最多 4 个 | `handoff.send`：标题、用户在交接弹窗里确认过的摘要、项目路径 | `{ message, url? }` | 无，内容由用户确认后才发出 |
| `automationActions` | `[{ id, title }]`，最多 4 个 | `automation.after`：计划名、结果（成功/失败）、Agent 最后一条回复（最多 16 KB） | `{ message? }` | `automation:read` |
| `automationTriggers` | `[{ id, title, minutes }]`，`minutes` 不小于 5，最多 4 个 | 计划启用时每隔 `minutes` 调用 `automation.check` | `{ fire: bool, note? }`；`note` 追加到本次提示词末尾 | 无 |

- `changes:read`、`automation:read` 是新的 Worker 权限，安装时确认。
- 差异只含暂存区要提交的内容；包含被 `.gitignore` 排除的文件、二进制文件时只给路径不给内容。
- `automation.check` 只在应用运行且计划启用时调用；错过的不补，与时间计划一致。同一计划同一时刻只跑一次。

### 5.4 界面

- **提交弹窗**：「AI 生成」按钮右侧加下拉，列出插件生成器，例如「用 <插件名> 生成」。默认仍是当前 Agent 生成。
- **改动面板**：顶部工具栏加「审查」菜单，列出审查插件。结果显示在文件列表上方的「<插件名> 的审查意见」区，可按文件跳转，可收起。
- **交接弹窗**：Agent 列表下方加「交给外部」分组，列出交接目标。选中后发送按钮变成「发送到 <目标>」，完成后显示返回的消息和链接。
- **自动化编辑器**：「重复」旁增加「由插件触发」；新增「完成后」一行，可选一个插件动作。
- **插件页**：三个新内置插件的卡片和开关。

## 6. WebView：不做

用户决定不做。理由：现有组件树已覆盖禅道、Test Lab、项目看板等全部 Worker 页面，没有组件树画不出的实际需求。嵌网页还要单独解决 GPUI 嵌入、焦点和键盘规则、主题一致和隔离等问题。从预留扩展点和待决定表中移除。

## 7. 测试

| 项 | 离线 | 模拟 | 真实 |
|---|---|---|---|
| `agents` | 清单校验、ID 冲突、`AgentKind::all()`、停用后旧会话不可发送 | 仓库内的模拟 ACP Agent（Python 单文件）走完新建、发消息、MCP 注入、恢复 | 本机没有 Kimi；用 OpenCode 的 `opencode acp` 写一个插件声明，验证通用适配器能驱动真实 ACP Agent，模型用已配置的最小调用 |
| `models` | 预设校验；选中预设后保存，与手填等价 | — | 不调用模型 |
| P-11 | 沙箱规则生成；越权读主目录、无权限联网、无权限起进程均失败；有权限时成功；旧 API 的兼容授权 | — | 禅道示例连模拟服务、截图示例在隔离实例里截图 |
| B-6 | 各扩展点的参数、上限、超时、范围筛选；内置插件关掉后入口与调度都停 | 每个扩展点各一个示例 Worker，在隔离实例里走通 | 不调用模型（提交说明的内置 AI 生成不在本期改动范围） |

界面按统一原型在隔离实例里逐项对照，宽窗 1440×900、窄窗 900×720。
