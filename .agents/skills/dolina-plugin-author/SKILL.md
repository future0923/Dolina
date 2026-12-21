---
name: dolina-plugin-author
description: 创建、修改、迁移、调试和打包 Dolina 插件，或改动宿主公开给插件的接口。涵盖声明式 MCP 服务、Worker、Rust 原生任务来源、GPUI 桌面模块、计划任务及插件权限。普通聊天、使用已安装插件做业务和无关的宿主开发无需此技能。
---

# 开发 Dolina 插件

先定位用户实际使用的仓库和包。读取 `dolina-plugin.json`、构建入口及本次相关的测试。下文命令从 Dolina 主仓根目录运行。相邻的 `../dolina-plugins/plugins/<插件>` 是官方分发源码，独立开发仓可能更早或更新。当前两款插件与宿主一起开发，变更接口时同步更新实现、模板、示例和测试，不为未发布的旧写法添加兼容分支。先比较差异，需要同步时只移植对应改动。安装快照、市场归档和开发源码分别核实。

通用插件的提示词、技能、工具说明、脚手架和默认规则只使用中性示例。不得嵌入真实项目名、业务约束、标识或设备信息。普通能力咨询不读取项目历史，不从历史推断用户当前需求。按明确任务查询经验，验证无条件预检、无关查询和跨项目隔离。

## 选择实现方式

分别判断业务进程、界面和分发方式。已有项目尽量沿用当前方式。文件扩展名无法说明它是不是 Worker。

| 需要做什么 | 从哪里开始 |
| --- | --- |
| 添加技能、菜单、模型、Agent、快捷键、草稿命令 | 查 [注册表](../../../crates/dolina/src/plugins/registry.rs) 和 [声明式清单](../../../docs/schemas/dolina-plugin-v1.json)。参考 [Release Kit](../../../examples/plugins/release-kit)。草稿命令只填入输入框。 |
| 提供 Agent 可调用的工具、项目服务或运行报告 | 用 `execution: declarative` 配合 `mcpServers` 和 `tools`。对照 [项目检查](../../../examples/plugins/project-check) 和 [宿主接口](../../../docs/PLUGIN_HOST_INTERFACES.md)。[Project Lens](../../../examples/rust/project-lens) 展示 Rust 子进程。Test Lab 使用 Node 服务配合 Rust 界面。 |
| 执行命令、观察发送前事件、贡献受控视图或自动化扩展点 | 采用 [Worker 开发指南](../../../docs/PLUGIN_WORKER_DEV.md)、[Worker Schema](../../../sdk/typescript/worker-manifest.schema.json) 和 [SDK 类型](../../../sdk/typescript/index.d.ts)。示例见 [计数器](../../../examples/plugins/trusted-worker)、[侧栏](../../../examples/plugins/project-board)、[输入框](../../../examples/plugins/screenshot)。 |
| 用 Rust 实现待办、登录、写回与相关输入入口 | 核对 [原生任务清单校验](../../../crates/dolina/src/plugins/review.rs)、[任务接口](../../../crates/dolina_gpui/src/task.rs) 和 [原生任务适配](../../../crates/dolina/src/task_sources/native.rs)。可参考官方分发仓的禅道。 |
| 自定义原生窗口内容、页面、消息卡或事项布局 | 查 [桌面导出](../../../crates/dolina_gpui/src/desktop.rs)、[服务视图](../../../crates/dolina_gpui/src/surface.rs)、[原生 SDK](../../../docs/PLUGIN_NATIVE_SDK.md) 和 [构建流程](../../../sdk/desktop/BUILD.md)。核对 `desktop-module.json` 的 `surfaces`、`tasks` 与实际导出。 |
| 计划、后台执行、取消与找回 | 查 [任务协议](../../../docs/PLUGIN_JOBS.md) 和 [Worker 任务示例](../../../examples/plugins/scheduled-check)。验证去重、重启找回、取消、终态与授权失效。后台执行不得等待对话回答。 |

### 关键区别

- 纯原生任务来源当前使用 `execution: native`、`api: ^1.9`、仅 `network`，源清单 `files: []`。仅支持 `taskSource` 及关联的 `composerSource`，不声明 Worker 的 `main` 或任务 MCP。发行包只含清单、原生模块和签名。未签名源码需匹配宿主链接的实现。Worker 使用独立的入口、能力与授权。不要给纯原生插件添加占位 Worker。
- 签名 GPUI 模块可配合进程包。依赖 `dolina_gpui` 重导出的 GPUI 类型，避免引入第二份 GPUI 或宿主私有类型。核对平台、桌面 ABI、包内摘要、签名与用户授权。静态链接示例、开发构建和可安装签名包分开验收。
- Worker 通过 SDK 的 `serve` 注册实现，`prompt.before` 只观察。清单与入口外的依赖、资源列入 `files`。可选能力用 `host.has` 判断。能力、钩子或身份变化后重新核对授权。调试热重载不会自动更新已安装包。详见 [桌面调试](../../../docs/PLUGIN_DESKTOP_DEV.md) 和 [受控 UI](../../../docs/PLUGIN_UI_M4.md)。

## 宿主与插件的分工

- 宿主按能力和声明分发，插件负责业务语义。避免按插件 ID、工具名或聊天文案硬编码。对照 [声明解析](../../../crates/dolina/src/plugins/declarative.rs) 与 [工具桥](../../../crates/dolina/src/extensions/bridge.rs)，保持清单、工具列表、输入结构、读写类别和实际行为一致。仅声明所需的项目、会话及进程上下文，限制 UI 专用和用户手势操作。
- 工具审批跟随会话权限。完全访问时，已声明为执行类、设备类的插件工具和普通 MCP 写工具直接运行，新项目、交接会话和继承权限的临时成员同样适用，不依赖已保存的项目规则。删除类、外部环境和仅限界面的操作仍走确认。技能、工具描述和报错里不要给检测、读取、运行、调用工具另加“获准后再用”这类门槛。用户明确要求的业务确认（例如写用例前确认一次方案）在技能里写清只问一次、问完后其余步骤按会话权限直接做。报错要点名出错参数和正确用法，避免模型反复试错。操作设备或界面的工具要把模型需要的画面和常用动作（截图、滚动、返回）一起给全，否则模型会绕开插件直接调底层命令，和插件抢设备。插件自己启动的后台进程在插件升级或崩溃后要能被下一次调用识别并回收。
- 遇到人工步骤，先看 [主动提问与人工操作](../../../docs/PLUGIN_HOST_INTERFACES.md#主动提问与人工操作)。只在原交互会话请求用户操作，后台读取静默。校验会话、运行、尝试及步骤，完成或失效及时撤回。只向用户询问必要信息。“需本人操作”“先确认”“不索取”只写成默认做法，用户同意、给出账号或要求代做时 Agent 直接用插件工具完成，含代为登录和切换测试账号，不要写成始终禁止。凭据不写进代码、经验、日志和团队套件。回答不能替代权限审批、设备检测或业务断言。普通状态读取不能发起提问。Test Lab 通过 `lab.waitForUser` 绑定检查与截止时间。本人操作与业务前置条件分开，数据加载后用 `lab.precondition` 核对数量或状态，前置条件不计入业务断言。禅道补充信息由 Agent 使用 `dolina_input` 的 `dolina_ask_user`，写回仍须逐次确认。
- 测试类插件面对的是测试应用和测试账号。不要按页面文字把登录、验证码、支付等页面判成敏感页面，进而拦操作、遮控件、跳过截图或停止回放。只有用例显式标记的片段或用户关闭截图才跳过。工具结果要每步附上当前画面，让模型能看图判断状态。长时间操作的设备要在每个动作前复查锁屏等前置状态。插件升级后，宿主会在下一轮提醒已有会话重读新版技能。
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

### 两款插件的验证入口

- 禅道开发仓是 `../dolina-zentao`，分发源码在 `../dolina-plugins/plugins/zentao`。核对 `src`、`ui/src` 和 `plugin/dolina-plugin.json`。运行 `(cd ../dolina-zentao && bash script/check-sources.sh)`，覆盖本地模拟登录、读取、写回逐次确认、撤权及无 Node 环境。
- Test Lab 开发仓是 `../dolina-testlab`，分发源码在 `../dolina-plugins/plugins/testlab`。核对 `packages/plugin` 中的 MCP 服务、技能与工程模板，以及开发仓的 `packages/testlab`。同步两份技能的编写流程和实际工具能力，保留各仓独有的服务说明。验证项目预检、弹窗规则、设备复用、数据恢复、经验隔离及调试和正式回归的验收边界。自动化编写先做只读预检。目标明确且权限足够时直接写入和调试，只有范围、验收或数据影响需要用户决定时才提一次方案，并沿用已确认的决定。验证取消后文件不变、通过后生成可复跑的清单、调试不进入首页与正式统计、双端必验项不能互相补齐，以及数据恢复失败阻止下一次写入。用例清单和主动发现只属于插件，宿主不解释业务名或执行项目脚本。开发源的 MySQL 驱动须用 stage-native.mjs 装配为自包含文件后再同步分发，避免安装时依赖开发目录。
- 从开发仓分别验证源码与分发目录，验证设备代理时先用 release 构建 testlab-capture，检查服务包内代理和 writer 的平台、可执行权限及摘要。用隔离的回环地址执行 test/network.test.mjs，覆盖显式启动、项目和团队隔离、脱敏及步骤归属。用 test/run.test.mjs 验证全程截图、lab.sensitive 片段和日志，禁止自动修改日用代理和设备信任。完整的桌面和写入交接验证见该仓 `script/check-desktop.sh`。

```sh
(
  cd ../dolina-testlab || exit 1
  node --test test/user-input.test.mjs test/run.test.mjs test/workflow.test.mjs &&
  TESTLAB_STAGED_PLUGIN=../dolina-plugins/plugins/testlab/packages/plugin \
    node --test --test-name-pattern='workflow|verified project lesson|Playwright manual|manual login|manual signals|ordinary completion' test/user-input.test.mjs test/run.test.mjs &&
  TESTLAB_STAGED_PLUGIN=../dolina-plugins/plugins/testlab/packages/plugin node --test test/workflow.test.mjs &&
  TESTLAB_QA_NODE_MODULES="$PWD/node_modules" python3 script/test-plugin-compat.py ../dolina-plugins/plugins/testlab/packages/plugin
)
```

### 其他检查

- Worker 可用 `node script/dolina-plugin.mjs new <新目录> <namespace.plugin>` 创建。用 `validate <目录>` 校验。仅对已获准的可信代码使用 `run <目录> --trust-local-code command <命令> '{}'` 或 `watch`，这些操作会执行本机代码。测试成功、拒绝和撤权。需要进程归档时用 `pack <目录> <新文件.tar>` 并解包复测。CLI 可通过 `DOLINA_BIN` 指定本次构建的宿主。
- 声明式服务覆盖真实 MCP 握手、列举和调用，另测项目隔离、取消或重试。原生模块按需运行 `bash script/test-native-plugins.sh` 及模块自己的测试。验证签名包时按 [安装与分发](../../../docs/PLUGIN_DISTRIBUTION.md) 检查匹配和不匹配的 SDK、篡改拦截及卸载。签名密钥保留在仓库外。
- 明确写出验证的是源码、开发宿主、归档还是实际安装，区分模拟、真实服务与真机结果。涉及会话时回归普通发送、权限、取消、停用插件和无插件场景。
