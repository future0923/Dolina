# Dolina 统一模型管理

[打开交互原型](./dolina-prototype.html#settings-models)

在「设置 → 模型」选供应商，填写一次密钥，获取并勾选模型。未设置默认模型时，首次添加供应商会把第一个勾选的模型设为新对话默认值。Pi、Codex、Claude Code、OpenCode 和 Gemini CLI 共用这份配置。选择 DeepSeek 后，可以带着草稿在五个智能体之间切换。直连供应商和 Magpie 都可以独立使用。

原型使用内存中的示例数据，刷新页面会重置更改。同步、登录状态、测试连接和模型兼容性均为交互演示。

## 什么时候需要登录

- 选择 Magpie 或直连模型后，Pi、Codex、Claude Code、OpenCode 和 Gemini CLI 使用所选供应商的凭据。只要智能体已安装、版本受支持且已启用，就可使用该模型。即使没有原生订阅，也可以先选择智能体，再选模型。
- 如果想使用 ChatGPT 等原生订阅，请在对应智能体中登录。账号状态在「设置 → 模型 → 更多选项」中查看。
- 第一次接入 Magpie 时，在「设置 → 模型 → 接入 Magpie」复制插件目录，在 Magpie 插件页加载该本地目录，再打开「Agent → Dolina」。可选择跟随 Magpie 或固定一个模型。
- 供应商离线、密钥缺失或模型不兼容时，保留草稿。切换账号或供应商需要用户明确选择。

## 用户会看到什么

| 任务 | 入口与结果 |
| --- | --- |
| 管理智能体 | 「设置 → 智能体」负责安装、更新、启用和选择默认智能体，不再设置供应商。 |
| [设置新对话默认模型](./dolina-prototype.html#settings-models-default) | 只设一个默认值。从锚点浮层中固定某个供应商的模型，或一键切换「跟随 Magpie」。选好后可直接点「用 Pi 试聊」开启空白草稿。 |
| [查看供应商](./dolina-prototype.html#settings-models-magpie) | 每家一行，默认折叠。展开一家时收起上一家，在供应商头部说明所有内置智能体共用，模型行只保留名称、ID、上下文、能力图标和显示开关。 |
| [添加供应商](./dolina-prototype.html#settings-models-simple-add) | 常用预设只需填密钥，服务地址与接口类型放在「高级设置」。自定义地址默认展开该区域。测试后勾选模型。服务无法列出模型时允许手动添加。 |
| [导入旧配置](./dolina-prototype.html#settings-models-import) | 主动点击后才扫描，只复制勾选供应商的地址和模型，不迁移原密钥或登录令牌。导入后自动展开首项并给出「填写密钥」入口。 |
| [使用原生订阅](./dolina-prototype.html#settings-models-unavailable) | 单独控制是否在模型列表中展示智能体自带账号（如 Codex 的 ChatGPT 订阅），仅限对应智能体使用，关闭展示不会登出。 |
| [第一次使用](./dolina-prototype.html#settings-models-empty) | 支持手动添加、导入、接入 Magpie 或继续使用原生账号。无可用模型时保留草稿，发送前在底部锚点浮层中提示选择。 |

## 聊天选择与智能体切换规则

1. **底部锚点浮层**：聊天输入框和设置页默认模型共用双栏锚点浮层（左侧按供应商筛选、右侧搜索并选择模型，聊天内底部直接切换思考强度），避免全屏遮罩打断输入。打开时焦点在搜索框，空回车不自动替用户选择。
2. **默认只列可用项，按需查看原因**：「全部供应商」下默认隐藏不兼容模型；输入搜索词或点击左侧具体供应商时，不兼容项会以灰态展示具体原因（如「仅限原生账号所属智能体」「需填写密钥」）。
3. **草稿切换智能体**：[切换内置智能体](./dolina-prototype.html#settings-models-switch)时保留统一模型。若所选原生账号仅限原智能体，在输入框上方弹出锚点选择器，并给目标智能体上次使用的兼容模型标出「上次使用」提示，由用户点击确认后一起切换，按 Esc 保留原组合与草稿。
4. **会话中途切换**：Pi 和 OpenCode 支持同进程热切换；Codex 和 Claude Code 在跨供应商切换时保存会话 ID 并无感重连（`thread/resume` / `--resume`），Gemini CLI 切换模型时用独立会话目录恢复。所有注入仅作用于当前进程。
5. **不静默切换计费来源**：断网、离线、鉴权失效或删除供应商时，不会自动切换到其他付费账号或重发请求。

## Magpie 与 Dolina 的边界

[接入设置](./dolina-prototype.html#settings-models-link)　·　[网关离线](./dolina-prototype.html#settings-models-offline)

- Magpie 负责上游账号、路由和多协议网关，通过 Magpie 的 Agent 插件机制注册 Dolina。Magpie 可通过 `~/.dolina` 目录或 macOS 标准安装位置的应用程序识别 Dolina。应用首次启动时会自动准备目录和插件。已安装到「应用程序」的 Mac 也可直接从 Magpie 接入，首次接入时由 Magpie 创建目录。
- 运行 `python3 script/package-magpie-plugin.py` 生成 [独立插件包](../plugins/magpie-dolina/README.md)。解压后，Windows 双击 `install.cmd`，macOS 双击「安装到 Magpie.command」，Linux 在解压目录运行 `sh ./install.sh`。安装程序把三个运行文件复制到用户主目录下的 `.dolina/magpie-agent-dolina`，调用 Magpie 注册并复核路径。安装成功后可以删除下载包。曾经手动添加过下载目录的用户需先断开并移除旧插件。
- 插件声明独立文件 `~/.dolina/magpie.json`，写入网关根地址 `url`（供 Claude Code 和 Gemini CLI 使用）、`/v1` 地址（供 OpenAI / Responses 协议使用）、Dolina 专用凭据、模型目录及 Magpie 当前选中模型 ID。
- Magpie 自行处理多协议翻译。直连时 Dolina 优先使用智能体原生接口，遇到接口差异时仅在当前会话内启动本机转换服务。
- **跟随 Magpie** 跟踪其选中模型 ID；**固定模型** 仅同步目录而不覆盖本地默认。网关离线时保留上次目录只读展示并禁止发起新请求。

## 直连接口转换

支持 OpenAI Chat Completions、OpenAI Responses、Anthropic Messages 和 Google Gemini 四种供应商接口。下表列出智能体原生接收的协议。需要转换时，智能体访问带有独立临时凭据的 127.0.0.1 端口。上游地址、密钥和可用模型由启动时的配置决定，接口拒绝其他模型和重定向。释放会话进程时关闭对应端口。

转换覆盖系统指令、历史消息、内嵌图片、流式文本、函数调用和工具结果。模型本身需支持相应能力。供应商专有的内置工具、推理选项及精确的上下文计数没有通用等价形式。CLI 请求预估长度时，本地按请求大小估算。会话结束后不会保留转换用的推理片段与签名缓存。

## 智能体进程级注入方案

基于本机隔离环境与多协议模拟网关实测（零写入全局 CLI 配置文件）：

| 智能体（实测版本） | 进程级注入方式 | 原生接收协议 | 续聊与中途切换 |
| --- | --- | --- | --- |
| **Pi** (`1.7.0`) | 复用 `--extension` 调用 `pi.registerProvider` + `$ENV_KEY` | Chat / Responses / Anthropic / Gemini / Magpie | `--session` 续聊；支持跨供应商热切换，保留用户原有 skills 与 `models.json` |
| **Codex** (`0.177.3`) | `app-server` 的 `thread/start` 与 `thread/resume` 传 `config.model_providers` + `env_key` | Responses / Magpie（`wire_api="chat"` 已移除） | 使用固定槽位名 `modelProvider = "dolina"`，跨供应商时按同槽位重启续聊 |
| **Claude Code** (`2.1.339`) | 环境变量 `ANTHROPIC_BASE_URL`（根地址）+ `ANTHROPIC_AUTH_TOKEN` + `--model` | Anthropic / Magpie | `--resume` 续聊；同供应商走 `set_model`，跨供应商重启续聊 |
| **OpenCode** (`v2.4.5`) | 环境变量 `OPENCODE_CONFIG_CONTENT` 注入 `provider` 与 `model` | Chat / Responses / Anthropic / Magpie | `session/load` 续聊；中途切换走 `session/set_config_option` (`configId = "model"`) |
| **Gemini CLI** (`0.72.0`) | 环境变量 `GOOGLE_GEMINI_BASE_URL` + `GEMINI_API_KEY` + `-m` | Google Gemini / Magpie | 使用独立的 `GEMINI_CLI_HOME` 保留会话，切换模型后通过 `session/load` 续聊，不读写原生登录配置 |

## 存储与迁移边界

- Dolina 维护统一供应商表、协议类型、模型能力、隐藏偏好、全局默认与各智能体上次兼容模型。模型由稳定的 `(provider_id, model_id)` 共同标识。
- 用户手动添加的 API Key 存系统凭据库，配置文件仅存引用；凭据库不可用时明确提示，不降级明文。
- 历史会话记录保存来源标识，先按原生方式恢复，不用同名模型自动替换。团队成员的明确选择会在执行前校验。新建只读自动化计划时记录当时的统一供应商默认模型。旧计划保留原生来源，不自动改用新账号。


## 隔离验收

运行 `node dev/verify-unified-models.mjs`，也可在命令后指定 `pi`、`codex`、`claude`、`opencode` 或 `gemini`。测试为每个智能体新建临时用户目录，从 Magpie 插件生成测试配置，校验协议端点、临时凭据、请求模型、流式回复和会话保存的来源。测试使用真实 CLI 和本机模拟网关，无需登录或配置付费服务。Gemini CLI 还会验证从 Magpie 切到模拟 Google Gemini 直连后能继续同一段对话，并确认原生设置未改动。该测试不验证真实上游服务和原生订阅。

运行 `node dev/verify-shared-models.mjs` 可用模拟接口验证五个真实 CLI 从同一个 Chat Completions 供应商切换到 Magpie 后的原生续聊。默认不使用付费服务。执行 `cargo test -p dolina --lib --features ui-test model_config::bridge` 可离线验证协议转换、鉴权、流式工具调用及中断处理。

真实验收需显式指定 `PG_TEST_FIRST` 和 `PG_TEST_SECOND` 为本机 Magpie 已配置的两个不同模型 ID，再运行 `node dev/verify-shared-models.mjs --live`。仅此测试脚本读取本机 Pi 的 Magpie 配置用于向网关转发测试请求。第一轮只开放 Chat Completions 接口，让智能体读取临时项目内的随机码。第二轮释放进程，切换供应商并恢复同一会话，核对随机码与实际请求去向。两轮均经过真实 Magpie 上游，会产生用量，不能据此认定所有供应商的官方直连接口都已实测。
