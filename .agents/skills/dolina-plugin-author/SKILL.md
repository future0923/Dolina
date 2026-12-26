---
name: dolina-plugin-author
description: 创建、修改、迁移、调试和打包 Dolina 插件，或改动宿主公开给插件的接口。涵盖声明式 MCP 服务、Worker、Rust 原生任务来源、GPUI 桌面模块、计划任务及插件权限。普通聊天、使用已安装插件做业务和无关的宿主开发无需此技能。
---

# 开发 Dolina 插件

定位目标插件，先查看所在仓库和插件目录的 `AGENTS.md`、README 与开发文档，再核对 `dolina-plugin.json`、构建入口和相关测试。下文命令从 Dolina 主仓根目录运行。

通用技能只维护宿主契约和可跨插件复用的开发方法。具体插件的业务规则、操作步骤、依赖和回归命令留在插件目录。

官方插件只在相邻仓库 `../dolina-plugins/plugins/` 下开发，测试和发行直接使用同一份源码。只改插件时在 `dolina-plugins` 提交。宿主接口有变化时，同时核对两边的实现、模板、示例和测试。安装快照、市场归档和当前源码分别核实。

通用插件的提示词、技能、工具说明、脚手架和默认规则只使用中性示例。不得嵌入真实项目名、业务约束、标识或设备信息。普通能力咨询不读取项目历史，不从历史推断用户当前需求。按明确任务查询经验，验证无条件预检、无关查询和跨项目隔离。

## 选择实现方式

遵循 [跨平台功能约定](../../../AGENTS.md#跨平台功能)。每项功能都要有 macOS、Windows 和 Linux 方案，分别核对系统接口、权限、路径、辅助程序、打包和依赖。通用文案适用于三个系统，特定设置路径按平台显示。分平台记录运行实测、交叉编译和待验证项。

分别判断业务进程、界面和分发方式。已有项目尽量沿用当前方式。文件扩展名无法说明它是不是 Worker。

| 需要做什么 | 从哪里开始 |
| --- | --- |
| 添加技能、菜单、模型、Agent、快捷键、草稿命令 | 查 [注册表](../../../crates/dolina/src/plugins/registry.rs) 和 [声明式清单](../../../docs/schemas/dolina-plugin-v1.json)。参考 [Release Kit](../../../examples/plugins/release-kit)。草稿命令只填入输入框。 |
| 提供 Agent 可调用的工具、项目服务或运行报告 | 用 `execution: declarative` 配合 `mcpServers` 和 `tools`。对照 [项目检查](../../../examples/plugins/project-check) 和 [宿主接口](../../../docs/PLUGIN_HOST_INTERFACES.md)。[Project Lens](../../../examples/rust/project-lens) 展示 Rust 子进程。 |
| 执行命令、观察发送前事件、贡献受控视图或自动化扩展点 | 采用 [Worker 开发指南](../../../docs/PLUGIN_WORKER_DEV.md)、[Worker Schema](../../../sdk/typescript/worker-manifest.schema.json) 和 [SDK 类型](../../../sdk/typescript/index.d.ts)。示例见 [计数器](../../../examples/plugins/trusted-worker)、[侧栏](../../../examples/plugins/project-board)、[输入框](../../../examples/plugins/screenshot)。 |
| 用 Rust 实现待办、登录、写回与相关输入入口 | 核对 [原生任务清单校验](../../../crates/dolina/src/plugins/review.rs)、[任务接口](../../../crates/dolina_gpui/src/task.rs) 和 [原生任务适配](../../../crates/dolina/src/task_sources/native.rs)。 |
| 自定义原生窗口内容、页面、消息卡或事项布局 | 查 [桌面导出](../../../crates/dolina_gpui/src/desktop.rs)、[服务视图](../../../crates/dolina_gpui/src/surface.rs)、[原生 SDK](../../../docs/PLUGIN_NATIVE_SDK.md) 和 [构建流程](../../../sdk/desktop/BUILD.md)。核对 `desktop-module.json` 的 `surfaces`、`tasks` 与实际导出。页面新增依赖时，同步检查 `crates.<模块>.deps`，SDK 未提供的依赖还要写入 `cargo`。用导出的 SDK 运行 `node "$sdk/module.mjs" --source "$plugin" --out "$build/desktop.dylib"` 验证独立构建。 |
| 计划、后台执行、取消与找回 | 查 [任务协议](../../../docs/PLUGIN_JOBS.md) 和 [Worker 任务示例](../../../examples/plugins/scheduled-check)。验证去重、重启找回、取消、终态与授权失效。后台执行不得等待对话回答。 |

### 关键区别

- 纯原生任务来源当前使用 `execution: native`、`api: ^1.9`、仅 `network`，源清单 `files: []`。仅支持 `taskSource` 及关联的 `composerSource`，不声明 Worker 的 `main` 或任务 MCP。发行包只含清单、原生模块和签名。未签名源码需匹配宿主链接的实现。Worker 使用独立的入口、能力与授权。不要给纯原生插件添加占位 Worker。
- 对话卡片的 `card_policy` 只能同步查看本轮同一服务的前后调用。宿主可以跨帧复用判断，策略仅依赖传入数据，实时进度由卡片视图更新。先按方法和任务标识筛选，按需读取摘要字段。用含大报告的长对话验证连续滚动、历史回放、原位完成和后续回执改变前序分组。宿主在交给卡片策略和工厂前会剥离工具文本末尾的宿主图片缓存标记，保留原始历史。含截图的回执也要覆盖实时显示、历史回放和图片缓存过期。无需立即操作的完成回执可用 `CardDisplay::Inline` 在工具行内按需展开，待操作事项用 `Append` 等直接显示。覆盖单条与分组、重复调用、键盘展开、卡片工厂返回空值、收起重开和窄窗。用 `CardDisplay::Group` 传展示摘要，使用 `Covered` 前核实对应回执、任务范围和结束状态。保留失败、拒绝、独立任务及仍在运行的卡片。列表会回收屏外行，按窗口、项目、安装和回执隔离有限缓存，验证滚回时不重复读取。声明 `progress` 的 stdio 任务服务需支持独立的只读客户端，验证长调用期间页面能读取。
- GPUI 会话卡片内的独立滚动区按[宿主命令输出](../../../crates/dolina/src/timeline.rs)的做法，用 `gpui_kit::base::ScrollBounce::new(id, &scroll, viewport).enabled(false)` 包裹绑定同一滚动句柄的视口。用 `MessageScroller` 作为外层验证鼠标和触控板。长内容滚到两端时会话保持原位，短内容允许会话滚动。仅用普通 div 作外层无法覆盖会话的手势处理。
- 批量看图优先使用 [服务视图](../../../crates/dolina_gpui/src/surface.rs) 的 `Navigation::Gallery`。提供每一帧的名称、说明、按需读取函数和可选操作。检查来源权限、切换后当前帧、缩放、方向键、Esc、清理和读取失败。避免把整组图片塞进历史或在渲染时同步读取。
- 签名 GPUI 模块可配合进程包。依赖 `dolina_gpui` 重导出的 GPUI 类型，避免引入第二份 GPUI 或宿主私有类型。核对平台、桌面 ABI、包内摘要、签名与用户授权。静态链接示例、开发构建和可安装签名包分开验收。
- Worker 通过 SDK 的 `serve` 注册实现，`prompt.before` 只观察。清单与入口外的依赖、资源列入 `files`。可选能力用 `host.has` 判断。能力、钩子或身份变化后重新核对授权。调试热重载不会自动更新已安装包。详见 [桌面调试](../../../docs/PLUGIN_DESKTOP_DEV.md) 和 [受控 UI](../../../docs/PLUGIN_UI_M4.md)。

## 宿主与插件的分工

- 宿主按能力和声明分发，插件负责业务语义。避免按插件 ID、工具名或聊天文案硬编码。对照 [声明解析](../../../crates/dolina/src/plugins/declarative.rs) 与 [工具桥](../../../crates/dolina/src/extensions/bridge.rs)，保持清单、工具列表、输入结构、读写类别和实际行为一致。仅声明所需的项目、会话及进程上下文，限制 UI 专用和用户手势操作。
- 声明 `conversation` 的 MCP 服务可从 `params._meta` 读取 `dolina/sourceConversation` 和可选的 `dolina/sourceTurn`。有来源对话的 Agent 调用在同一轮共享一个随机 UUID，开始下一轮时更换。结合业务目标检查重复提交，区分同轮独立操作，跨轮恢复按任务 ID 核实。轮次标识不授予权限，不采信同名工具参数。验证按钮、托管读取、后台任务及旧宿主缺少该字段时的行为。
- 工具审批跟随会话权限。完全访问时，已声明为执行类、设备类的插件工具和普通 MCP 写工具直接运行，新项目、交接会话和继承权限的临时成员同样适用，不依赖已保存的项目规则。破坏性操作按宿主审批，外部环境检查绑定及有效授权，仅限界面的操作不能从对话调用。技能、工具描述和报错里不要给检测、读取、运行、调用工具另加“获准后再用”这类门槛。用户明确要求的业务确认在技能里写清只问一次、问完后其余步骤按会话权限直接做。报错要点名出错参数和正确用法，避免模型反复试错。交互工具应同时提供可观察的状态和对应操作，避免多个控制端争用同一资源。插件自己启动的后台进程在插件升级或崩溃后要能被下一次调用识别并回收。
- 对所有操作核对同一任务的有效授权。对照命令、随包技能、工具描述、预检和失败建议，避免某个入口又按操作名称要求用户确认。主会话、续聊和子任务都在授权范围内直接执行、验证并清理本次残留。结果不明先查状态和归属，不能盲目重放。验收覆盖授权有效、缺少授权、用户要求先审及撤回。
- 任务完成通知可用[宿主接口](../../../docs/PLUGIN_HOST_INTERFACES.md#主动提问与人工操作)中的只读工具注解 `annotations.dolina.completionWait`。由服务订阅事件，按宿主的等待预算返回需处理的变化、终态或 `dolina/pending`。验证原会话、显式短查询、暂停、停止和旧宿主兼容，不能自动续调写入工具。并发验收用两个独立提供方，核实慢请求仍在等待时快请求能返回，撤权后迟到结果不能送达。同一服务内多项任务由提供方保证可独立查证。
- 遇到人工步骤，先看 [主动提问与人工操作](../../../docs/PLUGIN_HOST_INTERFACES.md#主动提问与人工操作)。只在原交互会话请求用户操作，后台读取静默。校验会话、运行、尝试及步骤，完成或失效及时撤回。只向用户询问必要信息。“需本人操作”“先确认”“不索取”只写成默认做法，用户同意、给出账号或要求代做时 Agent 直接用插件工具完成，含代为登录和切换测试账号，不要写成始终禁止。凭据不写进代码、记忆、日志和共享内容。回答不能替代权限审批或实际结果检查。普通状态读取不能发起提问。
- 插件升级后，宿主会在下一轮提醒已有会话重读新版技能。验证升级时核对运行中的任务、后台进程交接、启用范围和用户配置。技能变更也要检查包内文件与源码一致，区分已装配与已安装。
- [Node 运行时](../../../docs/PLUGIN_NODE_RUNTIME.md) 与业务工程依赖分开验证。修改 SDK、模板或清单时检查是否还存在被复制到新工程的副本，对照实际使用的工程与发布源码核实行为。改动宿主契约时同步核对解析器、对应 Schema、SDK、示例、文档和本技能中相关入口。以当前校验代码和可执行测试核实文档中的目标方案。

## 验证和交付

按影响范围选择检查。遵循仓库的版本和界面约定，开发期保持版本号。使用临时项目与独立数据目录，禁用真实钥匙串，测试凭据用模拟值。不要自动安装到日用配置、发布市场或操作生产数据。

```sh
export DOLINA_DATA_DIR="$(mktemp -d)" DOLINA_NO_KEYCHAIN=1
touch "$DOLINA_DATA_DIR/isolated-test"
cargo build --locked -p dolina --bin dolina
cargo test --locked -p dolina --lib plugins::
cargo test --locked -p dolina_plugin_api -p dolina_plugin_sdk
```

插件需要复核最终回答时，按[对话交付回执](../../../docs/PLUGIN_HOST_INTERFACES.md#对话交付回执)声明 `conversation`，在成功的 MCP 写入和终态读取结果的 `_meta["dolina/delivery"]` 分别返回 `start` 与 `result`，只传任务 UUID。下一次读取时检查原会话、原轮次的本地记录。验证跨轮读取、漏报编号、人工接手、换模型及无回执的旧宿主。业务结果、恢复与对话核验分别判断。

插件提供资源、依赖和冲突条件，宿主按用户要求和总耗时决定分工，独立工作优先委派，主会话同步推进。技能和工具回执不规定在哪个阶段派几个人或由谁写代码。插件任务涉及主会话委派时，沿用宿主的子智能体界面和权限继承，不在插件里另建角色、权限参数或进度面板。

声明工具和 `conversation` 后，成功回执可按[工作进展与协作建议](../../../docs/PLUGIN_HOST_INTERFACES.md#工作进展与协作建议)返回 `_meta["dolina/work"]`，仅用 `independent`、`running` 或 `failure`。首项用不超过 128 KiB 的 JSON 对象文本，若含 structuredContent 须一致。预留 `dolinaAdvice`，不自行注入派工指令。验收关闭协作、用户等待、轮询去重和实际成员开始后停止提醒。

改动委派流程后，在 macOS 上用已配置的 Magpie 模型运行 `PG_TEST_SECOND="<模型 ID>" node dev/verify-shared-models.mjs --live --delegation`，再将 `--delegation` 换成 `--async-delegation` 验证主会话还有独立工作的场景。可在末尾指定引擎，默认依次验证五种内置 Agent。脚本在临时的非 Git 项目中用测试范围插件检查成员并发、权限、插件范围、结果回传、成员图标和重开后的成员记录。异步场景另查宿主是否受理异步委派，以及主会话能否收齐两位成员和自己的结果。工具下发与调用记录仅提取可识别的标记，引擎经代理转发时结合宿主实际受理和运行记录判断。

插件声明的 ACP Agent 使用同一套普通委派工具。按[额外 Agent 示例](../../../examples/plugins/extra-agents/dolina-plugin.json)配置真实支持的模式映射，核实 CLI 接收 MCP 和首条指引、使用自己的原生模型，以及主子会话实际权限和范围一致。修改此路径后，在上述异步命令末尾指定 `opencode-acp`。该场景在隔离目录注册插件并使用临时原生配置。`opencode` 只测内置适配器。检查关闭协作、插件停用或更换后拒绝继续派发及迟到回执。核对委派工具的 readOnlyHint 与主会话实际权限相符，包括仅支持普通委派的客户端。普通委派不自动开放隔离副本开发工具。详见[任务协调](../../../docs/TASK_COORDINATION.md)。

随包技能可用相对链接指向按需读取的参考文档。将每个文件列入清单的 `files`，验证链接、装配包和实际启用的安装目录，防止只更新源码或漏装参考文件。

### 按插件能力选择检查

- Worker 可用 `node script/dolina-plugin.mjs new <新目录> <namespace.plugin>` 创建。用 `validate <目录>` 校验。仅对已获准的可信代码使用 `run <目录> --trust-local-code command <命令> '{}'` 或 `watch`，这些操作会执行本机代码。测试成功、拒绝和撤权。需要进程归档时用 `pack <目录> <新文件.tar>` 并解包复测。CLI 可通过 `DOLINA_BIN` 指定本次构建的宿主。
- 声明式服务覆盖真实 MCP 握手、列举和调用，另测项目隔离、取消或重试。原生模块按需运行 `bash script/test-native-plugins.sh` 及模块自己的测试。验证签名包时按 [安装与分发](../../../docs/PLUGIN_DISTRIBUTION.md) 检查匹配和不匹配的 SDK、篡改拦截及卸载。签名密钥保留在仓库外。
- 明确写出验证的是源码、开发宿主、归档还是实际安装，区分模拟和真实环境的结果。涉及会话时回归普通发送、权限、取消、停用插件和无插件场景。
