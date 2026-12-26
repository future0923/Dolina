# 宿主给插件的通用接口：核对与改造

2026-12-12 · 本文用于把旧宿主接口逐项映射到 [原生 SDK](PLUGIN_NATIVE_SDK.md)。§2 保留历史问题编号，§3 记录进程兼容方案。原生插件可以直接绘制 GPUI，受控业务操作统一走宿主接口。

[Test Lab](../../dolina-plugins/plugins/testlab/README.md) 和[禅道](../../dolina-plugins/plugins/zentao/README.md) 在同一个插件仓库维护。本文按 `Dolina` 和 `dolina-plugins` 并列放置给出相对路径，命令从 Dolina 根目录执行。两者需要的宿主服务必须公开给所有符合版本、能力和授权范围的提供方。声明式包只能使用已开放的进程接口。

相关文档：[插件平台](PLUGIN_PLATFORM.md)、[Test Lab 总体设计](../../dolina-plugins/plugins/testlab/docs/TEST_LAB_DESIGN.md)、[Test Lab 实施规格](../../dolina-plugins/plugins/testlab/docs/TEST_LAB_IMPLEMENTATION.md)。

[插件任务运行中请求协助](PLUGIN_TASK_ASSISTANCE.md)记录通用能力的分步验证计划。先复用已有通路，新增接口以验证结果为准。

## 实现进度（2026-12-12）

原生页面已接入[服务视图、对话卡片、状态、设置和导航](PLUGIN_NATIVE_SDK.md#11-给已安装的服务提供原生视图)以及[项目目录、Git、本地快照和只读引用](PLUGIN_NATIVE_SDK.md#43-已实现的只读接口)。宿主只管目录、授权与资源身份，版本选择策略、数据库模式、断言和截图归属由插件决定。声明式 1.4 已有报告与环境声明，1.5 增加本机进程页面，Worker 1.9 已有扩展事项能力。见 [第二个声明式插件](../examples/plugins/project-check/dolina-plugin.json)。下表迁移项均须独立验收。

## 1. 规则

1. 只有发行组合层和兼容性测试可列出具体插件。通用内核、UI 容器、自动化和服务分派不得按产品 ID、名字、平台名或业务 URI 写分支。
2. Rust 静态注册与进程清单经各自适配器生成统一索引。原生插件提供自己的视图实体，进程页面提供组件数据。两者的操作都要校验真实调用来源。
3. 插件特有的文字（审批标题、参数摘要、平台名、服务名、设备归属说明）由清单或返回数据提供。宿主只提供通用兜底文案，兜底文案里用插件的 `name`。
4. 公共 Rust 接口写入 SDK 与编译样例。跨进程字段才同步版本、Schema、校验和安装审核。纯 Rust 注册不会给普通安装包增加新权限。
5. 组件、卡片和页面的外观仍以 [统一原型](../design/dolina-prototype.html) 为准。把写死的插件改成走通用接口时，界面保持不变。新增的可见内容先进原型审核。

### 1.1 逐项迁移表

| 迁移前的代码或数据 | 新公共接口（目标） | 业务插件保留的逻辑 | 可删除宿主分支的条件 |
|---|---|---|---|
| `extensions/bridge.rs` 和 `approval.rs` | `CallContext`、操作注册、分类器与审批 | 工具名称、参数、影响对象说明 | 三种来源越权测试通过，插件禁用后无法调用旧句柄 |
| `workspace/plugin_surface.rs` 的报告、事项分支 | 页面工厂、导航、设置入口 | 页面选择、列表、详情及空态 | 两个产品由注册表挂载，旧链接仍可打开 |
| `timeline.rs`、报告和事项卡片 | 消息类型、`CardRef`、卡片工厂、进度订阅 | 报告摘要、附件预览、动作布局 | 关闭插件可读摘要，重启不重放写入 |
| `pane/composer_plugins.rs` | 连接选择、候选、草稿、引用解析 | 搜索语义、编号解析、业务引用载荷 | 多来源同编号正确消歧，已发引用能回跳 |
| `task_sources.rs` 与 `task_spec.rs` | 事项来源、连接修订、凭据和预览提交 | 登录、类型与字段、具体 HTTP 行为 | 第二事项来源通过，宿主没有产品 URL 和动作分支 |
| `extensions/settings/test_*` | 设置工厂、健康检查与任务进度 | 环境依赖、工程记忆、修复和忘记 | 关闭视图可恢复状态，忘记不删报告 |
| `extensions/jobs.rs`、`automation.rs` | 计划、任务路由、订阅、恢复 | 预设、执行、业务终态与报告解析 | Worker、本地服务和原生提供方共用恢复测试 |
| `test_status.rs` | 状态项注册与聚合 | 当前项目的运行分组、展示文案 | 两个插件并存，停用其一不影响另一个 |

### 1.2 交互来源与授权

| 来源 | 由宿主注入 | 不能复用的权限 |
|---|---|---|
| Agent 工具 | 真实项目与会话、轮次、工具来源 | 需要用户挑目录、确认写回或启用计划的手势 |
| 窗口动作 | 目标页面、当前项目、一次性输入事件 | 页面之外的写入、下一次点击或别的项目 |
| 只读订阅 | 资源所有者、版本及查询范围 | 启动新运行、自动修复、删除、扩大目录范围 |
| 计划 | 计划和授权版本、时间槽、绑定输入 | 普通聊天、凭据导出、模型调用与额外外部写入 |

宿主校验对经接口发起的请求生效。可信原生代码具有进程权限，必须在发布前审查，不宣称 Rust 接口能隔离恶意本机代码。

## 2. 核对结果

「位置」是改造前的代码位置。「接口」一列对应 §3 的小节。

### 2.1 Test Lab

| # | 位置 | 改造前写死的内容 | 改成 | 接口 |
|---|---|---|---|---|
| T1 | `timeline.rs` `mcp_title` | 服务名 `testlab` 显示为「Test Lab」 | 按服务的 `owner` 找到插件，用插件 `name` | §3.1 |
| T2 | `timeline.rs` `status_covered_by_card` | 只折叠 `testlab` 的 `run_status`，按 `run_start`、`run_retry` 和 `runId` 认领 | 读 `testReports.status` 和 `runs` 卡片声明的工具与 ID 字段 | §3.5 |
| T3 | `timeline.rs` 工具行 | 只给 `testlab` 的 `run_start`、`run_retry`、`explore_start` 画卡片 | 按插件声明的对话卡片找工具 | §3.5 |
| T4 | `pane.rs` 审批标题 | 按插件 ID `testlab.mobile` 和工具名拼「允许 Test Lab 运行测试？」等 6 种标题，来源写死「插件 Test Lab 的工具」 | 工具声明里的 `approval.title`，兜底「允许 {插件名} 执行 {工具}？」 | §3.2 |
| T5 | `approval.rs` `test_lab_preview` | 按插件 ID 和 `run_start`、`http_request`、`device_manage` 的参数拼摘要 | 工具声明里的 `approval.preview` 模板 | §3.2 |
| T6 | `mcp_rules.rs` `Category::resolve` | 工具类别只认 `testReports.toolCategories`，`device_manage` 加 `action=reset` 判为破坏 | 顶层 `tools` 声明，`destructiveWhen` 判定 | §3.2 |
| T7 | `mcp_rules.rs` 外部目标 | 只对 `http_request` 读项目里的 `testlab.environments.json` 的 `baseURL` | 工具声明里的 `target`：参数名、项目内文件、地址字段 | §3.2 |
| T8 | `bridge.rs` 外部目标校验 | 按插件 ID 和 `http_request` 要求环境摘要 | 所有声明了 `target` 的外部类工具 | §3.2 |
| T9 | `bridge.rs` `_meta` | 只给 `testReports` 列出的 5 个工具传来源对话，只给 `run_start`、`run_retry` 传宿主进程号 | 清单 `context` 声明，按插件全部工具传 | §3.3 |
| T10 | `extensions/mod.rs` `report_call` | 用户在页面上点按钮能调用的工具，写死为 `testReports` 的 8 个字段 | 页面和卡片声明里引用到的工具 | §3.6 |
| T11 | `catalog.rs`、`settings.rs` 安装 | 只有 `testReports.toolCategories` 能开启按类别授权，安装说明写死「运行菜单」「设备管理」 | 顶层 `tools` 声明，说明由各扩展点生成 | §3.8 |
| T12 | `claude_ui.rs` `test_review` | 安装审核单独一套：烧瓶图标、「常驻服务」、「WebDriverAgent 和 Android 系统镜像」、技能说明「教 Agent 设计用例…」、测试仓库警告 | 通用安装审核，按扩展点列行，说明文字取清单 | §3.8 |
| T13 | `plugin_page.rs` | 烧瓶图标、「本地代码插件」、「侧栏页面 · 测试」只给 `testReports` | 清单 `icon`，按扩展点列能力 | §3.8 |
| T14 | `test_environment.rs` | 环境检查挂在 `testReports.health`，后台运行写「testlabd 跑完进行中的运行再停止」，修复 ID 前缀 `testlab-repair-` | 独立的 `environment` 扩展点，服务说明取清单 | §3.7 |
| T15 | `test_status.rs` | 底栏状态写死调 `run_list` | `testReports.runs` | §3.6 |
| T16 | `test_explore_card.rs` | 写死 `explore_start`，标题去掉「Test Lab · 」前缀，脚注「轨迹保存在 testlabd」 | 声明的工具，文字取插件名和返回数据 | §3.5 |
| T17 | `test_run_card.rs`、`test_explore_card.rs` 卡片头 | 写死「Test Lab」 | 插件名 | §3.5 |
| T18 | `test_dashboard.rs` | 「agent-device {版本}」「Test Lab 创建的模拟器和登记的真机」「正在从 testlabd 读取运行记录…」 | 返回数据的 `service` 摘要，固定文案去掉产品名 | §3.6 |
| T19 | `test_dashboard.rs`、`test_reports.rs`、`test_evidence.rs`、`test_comparison.rs` | 平台写死 `ios`、`android`、`api` 及其中文名和排序，运行菜单写死「只跑接口」「iOS、Android、接口」 | 返回数据的 `platforms` 列表：ID、名称、类型、顺序 | §3.6 |
| T20 | `test_fleet.rs` | 「仅可重置 Test Lab 管理的…」「恢复到 Test Lab 创建时的样子」、新建设备菜单写死 iOS 和 Android | 设备数据的 `managedBy` 和 `platforms[].devices` | §3.6 |
| T21 | `test_report_menu.rs`、`test_evidence.rs` | 引用写死 `testlab://`，导出文件名前缀 `testlab-` | `testReports.referenceScheme` | §3.6 |
| T22 | `test_reports.rs` | 「让 Agent 写用例」的草稿写死「用 Test Lab 为当前项目…」 | `testReports.writePrompt` | §3.6 |
| T23 | `assets.rs` | 资源名 `testlab-empty-glow.svg` | 改名为通用的 `plugin-empty-glow.svg` | — |
| T24 | `plugin_surface.rs` | 测试页图标写死烧瓶 | 清单 `icon` | §3.8 |
| T25 | `manifest.rs` | `testReports` 要求 `api: ^1.2`，类别只能在 `testReports` 里写 | 新接口要求 `api: ^1.4`，旧写法读入时转换 | §3.9 |
| T26 | 插件 `runs.mjs`、`source-config.mjs` | 记录和源码绑定按服务启动时的目录保存，多个项目共用一份 | 用宿主传来的对话项目，按项目分开保存 | §3.3、§4 |
| T27 | 插件 `source-config.mjs` | 只识别一个 Git 仓库 | 逐个识别对话项目的全部目录 | §4 |
| T28 | 插件 `protocol.mjs` `source_bind` | 报错写「请从测试页的源码菜单选择目录」，目录只能由页面菜单传入 | 宿主选目录动作 | §3.4 |

### 2.2 禅道（任务来源）

下表记录改造前的专用逻辑。现在 [禅道](../../dolina-plugins/plugins/zentao/plugin) 和 [事件工单](../examples/plugins/incident-desk) 共用 `taskSource` 声明与宿主确认流程。禅道使用逐次确认，事件工单保留连接级编号限制。当前接口与兼容规则见 §3.10。

| # | 位置 | 改造前写死的内容 | 改成 | 接口 |
|---|---|---|---|---|
| Z1 | `dolina_plugin_api` `TaskConnection`、`task_sources.rs` `Config`、`task_page.rs` 连接表单 | 连接字段固定为地址、账号、产品 ID、执行 ID、密码或 API Token、允许写回、允许写回的 Bug 编号，表单标签写死「禅道地址」「产品 ID」「执行 ID（可选）」 | 插件声明连接字段，宿主按声明画表单、保存、把密钥放进钥匙串 | §3.10 |
| Z2 | `dolina_plugin_api` `tasks::Kind`、`task_sources.rs` `Lookup::parse` | 事项类型固定为 `bug`、`task`、`story`，中文名和编号前缀（「研发需求」「t-」「s-」）写死 | 插件声明事项类型、名称和编号前缀 | §3.10 |
| Z3 | `task_sources.rs` `Operation`、`task_card.rs` | 写回操作固定为解决、加备注、重新激活，可用条件写死禅道状态「激活」「已解决」「已关闭」，解决表单固定为解决方案、版本、重复 Bug | 插件声明写回操作、适用类型和状态、表单字段 | §3.10 |
| Z4 | `task_sources.rs` `can_write_bug`、`validate` | 写回白名单写死为「允许写回的 Bug 编号」，本机地址放行规则写死 | 由 `task.writeAuthorization` 声明逐次确认，未声明的插件保持既有范围限制 | §3.10 |
| Z5 | `task_sources.rs` `LOGIN_FAILED`、`request`、`Unavailable::text` | 「禅道登录失败」「连不上禅道」「这个地址未返回有效的禅道数据」「禅道里没有这个编号」「你的禅道账号没有查看权限」 | 文案模板用服务商名，服务商名取视图标题 | §3.10 |
| Z6 | `task_sources.rs:749` | 把错误里的「禅道」替换成服务商名 | 文案本身用服务商名，删掉替换 | §3.10 |
| Z7 | `task_page.rs`、`pane/composer_plugins.rs` | 「搜索我的待办，或输入编号直达：588、Bug 588、任务 311」「查了 Bug、任务和需求」「没有指派给你的 Bug、任务或需求」「每个 Dolina 项目可以连接不同的产品」「产品 {id} · 只读同步」「请先连接禅道」「还没连接禅道」 | 由声明的事项类型和连接字段生成 | §3.10 |
| Z8 | `task_page.rs:425` | 「交给 Agent」的草稿按 Bug 写死「处理这个 Bug：先找原因，改完跑测试。」 | 事项类型声明里的 `prompt` | §3.10 |
| Z9 | `session.rs` `manual_task_card` | 只给 Bug 生成写回卡片，默认解决方案 `fixed`、版本 `trunk` | 按声明找第一个适用的写回操作，默认值取字段声明 | §3.10 |
| Z10 | `task_sources.rs` Agent 工具说明 | `find_task` 说明写死「588, Bug 588, 任务 311 or 需求 58」，`propose_writeback` 只收 Bug | 由声明的类型和写回操作生成 | §3.10 |
| Z11 | `plugin_surface.rs` | 预览页 `zentao`、`build`、`release`、`deps` 的名称和图标写死 | 预览数据带 `icon` 和提供方名称 | §3.8 |

`extensions/overrides.rs:51` 的 `zentao` 只出现在单元测试里，不用改。

## 3. 通用接口

本节保留声明式与 Worker 协议。新增原生接口先看 §1.1 和 SDK。以下模板约束只适用于对应的进程适配器。

以下是兼容路径。声明式贡献放在 `contributes`，`review` 等安装元数据位于清单根部。§3.2–§3.8 主要对应 1.4，服务页面对应 1.5。§3.10 涵盖原生和 Worker 任务来源。

### 3.1 工具来源名

时间线、审批和卡片里显示的来源，一律按 MCP 服务的 `owner` 找到插件，用插件的 `name`。没有 owner 的服务显示服务名。宿主内置服务（记忆、知识库、电脑控制、图像）由内置插件的 `name` 提供。

### 3.2 工具声明 `tools`

```json
"tools": {
  "testlab": {
    "run_start": {
      "category": "execute",
      "approval": {
        "title": "运行测试",
        "preview": {
          "allow": ["projects", "select", "environment", "repeat", "retries", "requestId", "source"],
          "parts": ["{projects}", "筛选 {select.grep}", "环境 {environment}",
                    "源码 {source.app} · {source.revision}", "重复 {repeat} 次", "重试 {retries} 次"],
          "values": {"projects": {"ios": "iOS", "android": "Android", "api": "接口"}}
        }
      }
    },
    "device_manage": {
      "category": "device",
      "destructiveWhen": {"action": "reset"},
      "approval": {"title": {"default": "管理设备", "destructive": "重置设备"}}
    },
    "http_request": {
      "category": "external",
      "target": {"argument": "environment", "file": "testlab.environments.json", "url": "baseURL"},
      "approval": {"preview": {"allow": ["environment", "method", "path"], "parts": ["{method=GET} {@target}{path}"]}}
    }
  }
}
```

- 外层键是插件自己声明的 MCP 服务名，内层键是工具名。
- `category` 取 `read`、`device`、`execute`、`external`、`destructive`。工具描述里的 `destructiveHint` 仍然直接判为破坏。`destructiveWhen` 里的参数全部相等时也判为破坏。
- 审批标题为「允许 {插件名}{title}？」。`title` 可以是字符串，也可以按 `default`、`destructive` 分别写。外部类工具的默认标题为「允许 {插件名}访问 {环境}？」。
- `preview.parts` 里每段按 `{参数路径}` 取值。段里任何一个值缺失，整段省略。`{名=默认值}` 在缺参数时用默认值。数组用「、」连接。`values` 把参数值换成显示名。`{@target}` 是宿主从 `target` 读出的地址。参数里出现 `allow` 之外的字段，或者取到的值不是字符串、数字或字符串数组，就不用摘要，改为显示完整的脱敏参数。
- `target` 让宿主自己从项目目录读出目标地址并绑定摘要。宿主默认按 `file` 在对话项目根目录读文件，按 `argument` 的值找到条目，取 `url` 字段，只接受 http 和 https、无账号、无查询串的地址。摘要随调用放进 `_meta["dolina/environmentDigest"]`，插件据此拒绝被改过的环境。没有有效目标时不执行，提示「请配置有效的项目环境后重试」。
- 兼容独立工程和子目录时，清单可以在 `target.subdirectory` 声明一个目录名（1 到 64 个英文字母、数字、下划线或连字符）。此时 MCP 的 `tools/list` 必须在该工具的 `_meta["dolina/environmentRoot"]` 返回 `project` 或 `subdirectory`，分别选择项目根或已声明的子目录。工具参数不能提供路径。选择缺失、目录不受支持、文件无效时拒绝请求，不尝试其他位置。审批后重新检查工具描述和文件摘要。插件发请求前还须核对实际文件的内容摘要。未声明 `subdirectory` 的工具仍只使用项目根。
- 工具需要从插件自己的私有数据目录读取环境时，清单可以在 `target.pluginData` 声明一个数据目录名（规则同 `subdirectory`）。此时 `tools/list` 在该工具的 `_meta` 返回 `dolina/environmentRoot: "plugin-data"` 和 `dolina/environmentDirectory`，后者是相对于宿主配置目录的路径，首段必须等于清单声明的数据目录名，后续各段只能是 1–128 位英文字母、数字、下划线或连字符。宿主不接受参数提供的路径、绝对路径、`..`、空段或符号链接，也不能用项目内的同名文件代替。文件仍只接受常规文件、64 KiB 以内、合法的 HTTP 或 HTTPS 地址，并同样把内容摘要绑定到审批。声明 `pluginData` 后，宿主只在上述声明和返回都匹配时读取私有副本，不改变项目根或 `subdirectory` 的原有选择规则。
- 声明了 `tools` 的服务在安装时开启写入审批，可用工具设为声明的全部工具。项目内授权按类别保存，规则不变。

### 3.3 调用上下文 `context`

```json
"context": ["conversation", "project", "hostProcess"]
```

插件声明后，宿主按调用来源在 MCP 的 `tools/call` 请求 `params._meta` 中提供可用的上下文。

| 值 | `_meta` 字段 | 内容 |
|---|---|---|
| `conversation` | `dolina/sourceConversation` | 发起调用的对话 ID。用户在页面上点按钮时不带 |
| `conversation` | `dolina/sourceTurn` | 有来源对话的 Agent 调用所在轮次的随机 UUID v4。同一轮内保持一致，同一对话开始下一轮时更换 |
| `project` | `dolina/project` | `{"root": "/abs/project", "name": "示例项目", "dirs": ["/abs/project", "/abs/extra"]}`。`dirs` 是对话项目的全部目录，第一个是根目录 |
| `hostProcess` | `dolina/hostProcess` | Dolina 主进程号，插件据此判断宿主是否还在 |

宿主在 `begin_turn` 时为有来源对话的轮次生成标识。轮次停止或被替换后，旧调用不能读取新轮次的标识。按钮、宿主托管读取（`dolina/managedRead`）和后台任务均不带 `dolina/sourceTurn`。旧宿主可能只传对话 ID，插件须兼容缺少轮次标识的请求。

插件可以结合来源对话、轮次和业务目标识别同一轮中的重复提交。同一轮可以包含多个独立操作，仍需逐项标识请求和核实结果。轮次标识不授予权限，也不能替代跨轮恢复所需的任务 ID。只读取宿主提供的 `params._meta`，忽略同名工具参数。

`dolina/userGesture` 不需要声明，用户点击触发的调用一律带上。

同时，宿主作为 MCP 客户端声明 `roots` 能力，对声明了 `project` 的插件服务和所有用户自己添加的本机 MCP 服务，在 `roots/list` 里返回同一组目录，目录变化时发送 `notifications/roots/list_changed`。

安装审核为 `project` 列一行「读取对话所在项目的目录」，为 `conversation` 列一行「识别发起调用的对话」。

#### 对话交付回执

声明了 `conversation` 的插件可以在 Agent 的成功 MCP 调用结果顶层返回 `_meta["dolina/delivery"]`。写工具在新任务已登记时返回 `{"phase":"start","ids":["<任务 UUID>"]}`。只读工具在拿到终态证据后返回 `{"phase":"result","ids":["<任务 UUID>"]}`。一次开始只登记一个编号，一次读取最多 32 个。只认同一插件、来源对话及来源轮次内已登记的任务，重复登记不会清除已读状态。宿主消费这个字段，不把它作为模型指令。回执不提供授权或任务所有权。

宿主结束本轮后向应用数据目录下的 `turn-receipts/<key>.json` 原子写入结果。键为对 `[pluginId,sourceConversation,sourceTurn]` 的紧凑 UTF-8 JSON 求 SHA-256 后的小写十六进制。记录包含 `key`、是否正常结束 `clean`、最后一次工具调用后有无完整回答 `answer`、选择的引擎与模型是否一致 `sameRoute`、本轮是否发生人工介入 `intervened` 和 `results`。每项含 `id`、是否读到结果 `reported`、回答是否引用编号 `referenced`。允许完整编号或本组唯一的前八位。记录不含回答原文、模型名、工具参数和项目内容。保存时尽力清理超过 365 天的旧记录。

插件在后续读取时检查记录、所需编号和自身业务证据。当前轮尚未结束、旧宿主、记录缺失或不一致均须保留待核实状态。该接口只能核验对话内的交付过程，不能认定自然语言结论正确、设备未被外部操作或第三方实际执行的是指定构建。

#### 工作进展与协作建议

已在清单声明工具和 `conversation` 的插件，可以在成功的 MCP 回执顶层附带 `_meta["dolina/work"]`。取值 `independent` 表示发现独立工作，`running` 表示工作已在后台运行，`failure` 表示出现可查的失败。插件只报告事实，不指定成员、权限或分工。等待用户输入、桌面刷新、重复提交和无变化轮询不发信号。

宿主只在已开放协作的交互主会话评估。首个 content 项须为不超过 128 KiB 的 JSON 对象文本，同时返回的 structuredContent 须与它一致。保留 `dolinaAdvice` 字段供宿主按需追加建议。已有同名字段或格式不合时跳过。每轮与普通任务的检查点共享提醒次数，早期一次、首次失败一次，实际开始委派后停止提醒。仅凭建议、工具声明或多端运行不能判断委派成功，核对成员生命周期、权限及结果回传。

#### 主动提问与人工操作

交互主会话通过独立的 `dolina_input` 使用 `dolina_ask_user`。输入 `question` 和可选的 `options`（2 到 5 项）。省略选项时使用自由输入。选择「其他回答」保留原截止时间。回答经当前工具调用返回，不进入普通消息队列。只读与计划模式也可提问，禁用 `dolina_work` 不影响提问。群聊、子任务、自动化均不启用。一次只显示一个问题，最多 5 分钟。停止、换轮和断线使旧请求失效。跳过、超时和回答均不替代审批。

多步任务需要续接时，主 Agent 在已有 `dolina_work.task_checkpoint` 的 `plan` 中维护目标与验收缺口。用户明确补充条件后，仅提炼变更项，例如 `{"phase":"step","decisions":[{"topic":"输出格式","value":"表格"}]}`。同主题更新，不同主题保留，空字符串删除对应条件。最多保存 6 项，主题最多 24 字，值最多 72 字。不保存问答原文、个人标识、凭据或审批，不把决定写成项目经验。用户改口时以最新要求为准，历史摘要不能代替授权或实际验证。

条件和进度保存在当前会话修订内，续聊提供目标、条件、待验收项、阻塞和最近实证，重新打开或交接时补回已存的其他实证与备选路径。仅在用户换目标时重新使用 `start`。停止后等待用户明确继续，`cancel` 或最终验收成功的 `finish` 会清除计划。提问不会自动创建计划，禁用检查点不影响回答。允许协作时由主 Agent 分派独立任务、串行协调共享资源的冲突写入并汇总结果。

同一任务的授权仍有效时，直接执行范围内的操作并核验结果，主动清理本次残留。命令、技能、工具说明和失败建议遵循同一规则，避免按动作类型重复询问。先审、暂停、撤回和工具审批仍然生效。前置条件未满足时，先排查原因并推进独立步骤。

任务服务可为清单中声明的只读状态工具设置 `annotations.dolina.completionWait = true`，并声明 conversation 上下文。Agent 调用时，宿主通过 `_meta["dolina/completionWaitMs"]` 提供本次事件等待预算。只有主动等终态、发起会话匹配且没有显式短等待时，服务才按该预算订阅任务事件。预算用完仍在运行可返回普通状态和 `_meta["dolina/pending"] = true`。终态、错误、人工步骤、暂停和立即查询不带 pending。未收到预算时按原约定返回。

宿主释放每段读取的连接锁，在同一工具调用中用相同参数续等，逐次检查会话、安装和工具授权。当前每段 10 秒，最多 27 段，达到上限将最新状态交给 Agent。任务启动后可先做其他工作，需要结果再等候。该机制不主动续写已结束的会话，也不重放启动或写入动作。进度展示继续走独立的只读客户端。

合并 MCP 代理收到并发请求时，经宿主确认符合上述条件的只读等待可以延后回传。独立提供方的请求可先返回，调用方按 JSON-RPC 请求编号配对。当前每个桥接进程最多有四个此类等待，超限返回错误，普通操作仍按原路径处理。撤权后丢弃在途的受限结果。同一上游连接的单次交换仍串行。提供方有多项任务时，可用一个只读入口在任一任务有可处理变化时返回，分别保留各任务的续读位置。此时不要附带 pending。

人工步骤只是默认做法。用户在对话里给出账号、验证码等信息，或要求 Agent 代做时，Agent 直接用插件工具完成，插件提示不能写成始终禁止。仍需等待本人操作时，把人工步骤绑定到已授权的只读状态查询。宿主只传控制信号，不向插件转发自由文本或凭据。

1. 清单声明 `conversation` 和只读工具，工具描述设置 `annotations.dolina.userInput = true`。宿主在交互主会话的 Agent 调用中发送 `_meta["dolina/userInput"]`。字段 `probe` 表示立即读取，`handled` 是本轮已经回答的请求 ID 列表或 null。前台卡片刷新、后台任务和其他会话不能弹出问题。
2. 插件核对 `dolina/sourceConversation` 与运行发起者。人工步骤开始时立即结束长轮询，正常结果之外返回以下元数据。示例中的 `deadlineAt` 应替换为实际的 Unix 毫秒时间戳，取步骤和所属任务的较早截止点。

```json
{"_meta":{"dolina/userInput":{"id":"run-attempt-step-revision","question":"请在手机上完成登录","deadlineAt":1800000000000,"paused":false}}}
```

3. 等待中宿主约每秒复查同一个工具。步骤未变化时保持元数据稳定。操作自动完成、任务结束或取消时不再返回该请求，宿主撤回问题。步骤结束也应唤醒等待中的查询。
4. 用户选择后，宿主以同一只读工具、参数和原会话发起复查，元数据内带 `probe: true` 和 `signal: {"id":"原请求 ID","action":"recheck"}`。只接受当前且尚未过期的 ID。信号只能控制等待检查，不能执行写入、同意授权、跳过断言或任意调用工具。

| 用户选择 | action | 插件行为 |
|---|---|---|
| 已完成 | `recheck` | 立即检查真实条件，未满足时继续等待 |
| 遇到问题 | `pause` | 暂停后续检查，返回状态供 Agent 排查 |
| 继续检查 | `resume` | 恢复并立即检查，沿用原截止时间 |
| 保持暂停、其他回答、跳过、超时 | 无 | 不向插件发送控制信号 |

5. 每次接受信号后变更请求 ID，拒绝重复、跨步骤和跨会话信号。宿主把最新状态和 `userAnswer` 一起返回给 Agent。暂停期间仍计时。Test Lab 使用 `lab.waitForUser(question, check, options)` 发出结构化事件，只有只读检查返回 true 才能完成。普通步骤标题不触发问题。操作成功后使用独立的 `lab.precondition({label, actual, expected})` 检查已加载的非敏感数量或状态。条件不满足时在依赖它的操作前停止，在报告中记录实际值与期望值。前置条件不计入业务断言。禅道缺少事项信息时由 Agent 提问，连接与写回仍用专用的连接和确认流程。

### 3.4 请用户选目录

插件需要本机目录时，不让 Agent 或插件自己编路径，由用户在宿主的系统选择框里选。插件在卡片数据里放一个动作：

```json
{"action": {"kind": "pickDirectory", "label": "选择源码目录…", "tool": "source_bind", "arguments": {"project": "/abs/project"}}}
```

用户点击后宿主打开系统目录选择框，把选中的目录作为 `directory` 参数加到 `arguments` 里，带 `dolina/userGesture` 调用 `tool`。`tool` 必须是同一插件服务里声明过的工具。用户取消时什么都不调用。

### 3.5 对话卡片

对话卡片由 `testReports` 里已声明的工具决定，宿主不认具体工具名。

| 卡片 | 触发的工具 | 卡片用到的工具 | 结果里的 ID |
|---|---|---|---|
| 运行卡片 | `start`、`retry` | `status`（新增）、`cancel`、`retry` | `runId` |
| 探索卡片 | `explore` | `trace`、`control`、`export` | `sessionId` |
| 项目源码卡片 | `inspect`（新增） | `bind`（新增） | 无 |

- 运行卡片：触发工具成功返回后，宿主把这次运行画成卡片并自己刷新状态。本轮里对同一 `runId` 调 `status` 的记录并入卡片，不再逐条显示。
- 探索卡片：租用设备的实时会话，包括画面、动作列表、租约倒计时和结束按钮。
- 项目源码卡片：列出对话项目的各个目录、识别到的 Git 仓库、分支、提交和用途，需要用户选择时带 §3.4 的动作。工具结果的 `card` 包含 `title`、`status: {text, tone}`（`pending` 或 `done`）、`note` 和可选的 `action`。单仓用 `rows: [{label, text}]`，多目录用 `dirs: [{name, role, detail, muted?, action?}]`。反引号内用等宽字体。动作限于 `pickDirectory` 和 `call`，工具必须等于本页的 `bind`。成功后返回新卡片，可带 `notice`。
- 卡片头显示插件 `icon` 和 `name`，其余文字来自返回数据。

### 3.6 测试报告页 `testReports`

`testReports` 是现有声明式报告模板的兼容入口。原生 Test Lab 直接注册页面、任务、卡片和资源解析器。迁移时按注册代次选择唯一入口。旧模板字段如下。

- `toolCategories` 改由 §3.2 的 `tools` 声明，`health`、`repair`、`configure` 移到 §3.7 的 `environment`。
- 新增 `runs`：底栏和侧栏状态读取运行列表的工具，替代写死的 `run_list`。新增 `status`、`inspect`、`bind`，见 §3.5。
- 页面和卡片上的按钮只能调用 `testReports` 和 `environment` 里声明的工具，替代写死的 8 个字段。
- 新增 `writePrompt`：点「让 Agent 写用例」时放进输入框的草稿。
- 新增 `referenceScheme`：引用和导出用的 URI 前缀。只能是小写字母和连字符，同一台机器上不能和别的插件重复。
- `projects` 返回 `{projects:[{root,name,brief,source,runs,tag,detail,forget}],note}`。测试页按已登记的项目目录过滤，页面切换不会改变原对话的项目。设置页确认后通过 `forget` 传入 `{root}`。宿主不向 Agent 暴露 `projects`、`forget`、`bind` 三个工具。
- `platforms` 在清单里声明，例如 `[{"id":"ios","label":"iOS","kind":"device","create":"选机型和系统版本","register":"需要签名","installFolders":true},{"id":"api","label":"接口","kind":"service"}]`。声明顺序决定排序，作用域为本插件的报告服务。
- `list` 返回的数据新增：
  - `service`：`{"label": "testlabd", "detail": "agent-device 0.22.4"}`，替代页面上写死的服务名和 agent-device 版本。
  - `reset: {unavailable, warning}` 提供禁用和重置提示。每台设备可返回 `model`、`os`、`frame`。
  - 探索的返回值包含 `deviceLabel`、`appLabel`、`frame` 和 `savedIn`。

### 3.7 环境检查 `environment`

```json
"environment": {"server": "testlab", "check": "environment_check", "repair": "environment_repair",
                "configure": "runtime_configure", "background": "Dolina 退出后，testlabd 跑完进行中的运行再停止"}
```

环境检查结果 `items[]` 中的 `fix` 是可选按钮文字，`fixIcon` 可选 `download` 或 `wrench`，省略或未知值显示纯文字。修复中用进度替代缺失标记。

从 `testReports` 拆出来，任何插件都能在自己的插件卡片里显示环境检查、一键修复和后台运行开关。`background` 是开关旁的说明，不写就不显示开关。

### 3.8 安装审核和插件卡片

- 清单根级新增 `icon`，取 Lucide 图标名，插件卡片、侧栏页面和对话卡片头都用它。默认 `grid-2x2`。
- 安装审核统一一套，按扩展点逐行列出，不再按是否有 `testReports` 分支：
  - 常驻服务：服务名和启动命令，声明了 `environment.background` 时加「后台运行」标签。
  - 工具：按类别计数，加授权方式说明。
  - 调用上下文：§3.3 的两行。
  - 技能、斜杠命令、侧栏页面、对话卡片、环境检查、命令、快捷键、设置、菜单。
  - 每行说明文字可在清单里用 `review` 覆盖，例如 `"environment": {"review": "在环境检查中查看 WebDriverAgent 和 Android 系统镜像，按需修复或安装"}`，技能用 `skills` 条目的 `description`。
  - 底部警告由插件用清单根级的 `review.warning` 提供，`review` 是对象，还可提供 `service`、`skills` 和 `acknowledge`，各项为 1–300 字，宿主在声明了执行类工具时给通用兜底「执行类工具会在你的电脑上运行代码，首次使用时会询问授权」。
- 插件卡片的「本地代码插件」标签改为按来源判断，所有从本地文件夹安装且带本机命令的插件都显示。

### 3.9 版本和兼容

- 宿主 API 升到 1.4。§3.2 到 §3.8 的新字段要求 `api: ^1.4`，`^1.4` 的清单不能再写 `toolCategories`、`health`、`repair`、`configure`。
- 已安装的 `api: ^1.2` 清单仍按原语义读取：`toolCategories` 当作工具类别，`devices` 工具的 `action=reset` 当作破坏，`health`、`repair`、`configure` 当作环境检查，并按 `conversation` 和 `hostProcess` 传调用上下文。外部类工具没有 `target` 声明，更新插件前不能执行。用户磁盘上的文件不改。

### 3.10 任务来源 `taskSource`

Worker `^1.8` 的任务来源声明 `taskConnection: "sharedPassword"` 和 `task`。它允许给既有类型、连接字段和操作配置名称、编号前缀、状态限制及提示词。Worker `^1.9` 进一步支持自定义类型、字段、操作和可选的会话复用。低版本清单使用扩展字段会被拒绝。

[禅道](../../dolina-plugins/plugins/zentao/plugin/dolina-plugin.json) 使用纯 Rust 任务来源，遵循[原生清单校验](../crates/dolina/src/plugins/review.rs)。Worker 示例见[离线事件工单](../examples/plugins/incident-desk/dolina-plugin.json)和 [Worker Schema](../sdk/typescript/worker-manifest.schema.json)。两类都使用[事项字段校验](../crates/dolina_plugin_api/src/task_spec.rs)。

| 声明 | 宿主与任务来源分工 |
|---|---|
| `task.kinds` | 1–16 个，每个声明稳定的 `id`、展示名 `label`、编号别名 `aliases` 和可选的 `prompt`。宿主生成筛选、编号查询和 Agent 交接。任务来源按声明返回 `kind`，展示名由宿主快照保存。 |
| `task.connection` | 必须有 `url`、`account`、`secret`。最多再加 8 项普通字段，值通过 `connection.fields` 传递。是否需要写回开关和编号由授权模式决定。 |
| `task.writeAuthorization` | 可选，唯一可填值为 `"perAction"`，要求 `^1.9` 和至少一个操作。此时连接字段中不得出现 `allowWrite`、`writeId` 或 `writeBug`。缺省时使用原有规则。 |
| `task.operations` | 最多 16 个。每项声明 `id`、`label`、可用的 `kinds`、可选的 `statuses` 及最多 8 个 `fields`。Worker 在 `tasks.write` 的 `task.operation` 和 `task.fields` 收到操作及字符串值。既有 `resolve` 操作保留专用的 `task.resolve` 选项、版本和重复编号。 |
| `task.reuseSession` | 默认关闭。开启后，同一进程按安装、权限、作用域和连接版本复用 Worker，最多保留 16 个连接，空闲退出。变更凭据或断开时终止旧连接。插件自行处理过期、重登和终止，不能把 Cookie 交给 Agent。 |

自定义标识符以小写英文字母起头，后续允许大小写英文字母、数字、下划线和连字符，最长 32 个字符。字段可声明 `label`、`placeholder`、`help`、`required` 和 `numeric`。自定义输入最多 512 字节，数字模式仅收 ASCII 数字。普通字段会保存在配置或草稿，不能承载口令、验证码或 Token。只有专用 `secret` 进入凭据存储。详情的只读 `Task.fields` 仍是展示用的键值对列表。

**授权模式**

| 场景 | 清单 | 宿主行为 |
|---|---|---|
| 只读 | 无操作，不声明写回授权或控制字段 | 无可用写回操作 |
| 逐次确认，如禅道 | `task.writeAuthorization: "perAction"` 与非空 `operations` | 连接不保存写权限。卡片确认后，只给本次 `tasks.write` 临时传入已确认的编号。读取、提议和后续请求都不继承这个授权 |
| 兼容已有范围限制，如事件工单 | 有操作，省略 `writeAuthorization`，声明 `allowWrite` 和 `writeId` 或其旧名 `writeBug`，编号字段二选一 | 先检查连接开关和允许的编号，再进入卡片确认。既有 `^1.8` 清单沿用 `writeBug`，`writeId` 要求 `^1.9` |

宿主按声明生成 Agent 工具参数和确认卡。例如事件工单可通过 `inc-42` 查询，`handoff` 仅适用于待处理事件，用户填写接手人工号 `ownerId` 后确认。该示例仅返回模拟回执。两种可写模式都要求明确的用户动作。Agent 只能起草。提交前宿主复验来源、连接修订、事项身份与版本、操作及输入。重复点击无法消费同一份确认。提交后回执丢失或无法判断时保留待核对记录，重启也不自动重发。

**连接与适配器**

同一来源只选择一条请求路径。未注册静态适配器时，获授权的 Worker 通过本机标准输入接收凭据。桌面组合可以静态链接 Rust 适配器，按插件 ID 和来源 ID 注册，绑定允许的安装快照指纹。重复注册、版本不匹配和无效注册会拒绝请求。切换适配器、快照或入口授权代次不能直接认领旧凭据。授权、凭据和最终确认由宿主执行，业务提交和回执核验由选中的实现负责。

密码首尾空格保留，持久化使用系统钥匙串。测试文件凭据仅用于显式隔离的本机模拟环境。变更连接先验证再替换。断开会撤权、关闭旧会话、清除活动缓存，保留历史对话中已发送的副本。系统凭据删除失败会留下无密码的待处理记录，后续保存或断开时按当前修订复核。详细规则见[凭据和会话](../../dolina-plugins/plugins/zentao/docs/ZENTAO_PLUGIN_IMPLEMENTATION.md#44-凭据和会话)。

## 4. Test Lab 插件侧

- 当前外部插件使用 `api: ^1.4`。`contributes` 下已声明 `jobs`、`testReports`、`tools`、`context`、`environment`、`skills`、`mcpServers` 和 `slashCommands`。报告模板从 `testReports` 取卡片和引用信息。原生接口另行注册。
- 运行记录和源码绑定按 `dolina/project.root` 隔离。旧进程有启动目录回退逻辑。新原生入口缺少项目时禁止用 cwd 补全，设备排他锁需要跨项目共享。
- 多目录项目：`project_inspect` 逐个识别 `dolina/project.dirs` 里的 Git 仓库，按构建配置和工程特征（Xcode 工程、Gradle 工程、package.json）对应到平台。同一平台有多个候选时返回 `pickDirectory` 以外的选择动作，让用户在卡片上点「用于 Android」。
- 测试工程和源码分仓时，卡片带「选择源码目录…」动作，由 §3.4 调 `source_bind`，按项目记住。
- 旧交互路径可让单个 revision 仅作用于包含该版本的仓库。原生路径逐仓记录策略和实际提交，缺失引用或角色歧义须显式处理。计划不得静默回退 HEAD。
- 更新 `source_bind` 报错和 `SKILL.md`：在发起测试的对话里先调 `project_inspect`，需要用户选择时让用户点卡片上的按钮。

## 5. 改造顺序

以下为进程接口的原始顺序。原生迁移使用 [N0–N6](PLUGIN_INTEGRATION_REVIEW.md)，不要求重新执行已完成的模板开发。

| 阶段 | 内容 | 可见变化 |
|---|---|---|
| 1 | §3.1、§3.2、§3.3 的 `conversation` 和 `hostProcess`、§3.5 卡片声明、§3.6 去掉写死工具和文案、§3.7、§3.8 的 `icon`、§3.9 兼容转换。T1–T25 | 无。Test Lab 走通用接口后界面和改造前一致 |
| 2 | §3.3 的 `project` 和 MCP roots、§3.4 选目录、§3.5 `projectSources` 卡片、安装审核新增两行 | 有。原型里已有项目卡片、多目录卡片、项目切换和「记住的项目」，安装审核两行先补原型再审核 |
| 3 | Test Lab 插件按 §4 改造。T26–T28 | 随阶段 2 |
| 4 | §3.10 任务来源声明，宿主改为按声明画连接表单、解析编号和写回卡片，禅道插件升级清单。Z1–Z11 | 无。禅道走通用接口后界面和改造前一致 |

## 6. 验收

- 代码检查：`rg -n -i 'testlab|test lab|testlabd|agent-device|zentao|禅道' crates/dolina/src` 在非测试代码里没有结果。测试夹具和单元测试里的示例数据除外。
- 第二个插件验证：用 `examples/` 下新建的最小测试插件（不是 Test Lab），只写清单和一个检查本地目录的 MCP 服务，确认它能出现在侧栏、按类别审批、拿到 `dolina/project`、显示运行卡片。
- Test Lab 回归：在隔离的验收实例里，用真实模型从对话发起一次 iOS 运行、一次 Android 运行、一次探索，确认审批标题、参数摘要、运行卡片、报告页、设备页、两次对比、环境检查和改造前一致。
- 多项目：用单仓库项目和多目录项目各发起一次对话，确认各自识别、各自记住、互不影响。分仓时在卡片上选目录，宽窗和窄窗都走一遍。
- 验收记录注明用了真实模型、模拟模型还是离线。

### 6.1 第一轮验收记录（2026-12-12）

所有窗口操作使用隔离的 Dolina 数据目录和测试会话，宽窗 1440 × 900，窄窗 900 × 760。没有使用用户的业务项目、真实禅道或已有用户对话。

| 验证方式 | 操作 | 结果 |
|---|---|---|
| 真实 Codex 对话 | 在五目录项目 `mall` 调用检查工具，两个 Android 工程中选择一个，再开同项目对话 | 选择按项目复用，另一候选目录显示为不参与构建 |
| 真实 Codex 对话和系统目录选择框 | 在 `suite` 选择单独的源码目录，在 `single-app` 识别同仓项目 | 不要求 Git URL 或手写配置，显示各自的分支、提交和标签数 |
| 实际宿主界面，离线数据 | 设置页忘记 `suite`，测试页在 `mall` 和 `single-app` 之间切换 | 首次 Enter 没有代选，取消保留数据。确认后只删除目标项目绑定。支持鼠标切换、方向键选中再回车、Esc 取消 |
| 实际宿主和真实 Codex 对话 | 安装 `example.project-check`，核对两项上下文权限，执行类工具允许一次 | 单次工具调用检查 5 个目录，运行卡片显示 5/5。打开报告可查看目录名和来源对话 |
| 实际宿主和本机模拟服务 | 连接禅道，查看待办和截图，输入 `t-311`，升级 0.8.0 后输入「研发需求 58」 | 显示正确任务、需求。更新后重新审核变动的任务入口，保留原输入框授权。结束后已断开模拟连接 |
| 离线自动化 | `cargo test -p dolina -p dolina_plugin_api`、`npm --prefix ../dolina-plugins/plugins/testlab test`、`node --test ../dolina-plugins/plugins/zentao/tests/legacy-worker/worker.test.mjs` | Rust 222 + 11 项通过，23 项忽略。Test Lab 5 组、禅道 2 组通过。三个示例清单均通过对应的 JSON Schema 校验 |

**边界**  本轮未跑真实 iOS、Android 构建和探索全链路，没有重新验收全部测试报告场景或逐帧核验动画，没有向真实禅道提交数据。项目切换只调整报告页上下文，重新从侧栏进入仍按对话项目定位。非当前项目展示上次识别的摘要，打开该项目后再刷新。源码识别只扫描本机项目已选目录，不自动克隆远程仓库。Git 识别成功与具备完整构建配置是两个独立条件。

### 6.2 Worker 1.9 和双端回归（2026-12-12）

以下记录对应禅道 0.9.0 和当时的隔离安装。使用独立数据目录、虚构口令和回环服务，没有调用模型，没有连接或写入真实禅道。0.9.1 的逐次授权另行验证。

- [事件工单](../examples/plugins/incident-desk)在宿主中完成安装、连接、列表、按别名读取、自定义操作草稿、校验接手人工号、模拟回执和断开。Agent 工具通过协议直接调用，未向模型发送事项。
- 禅道 0.9.0 通过宿主连接测试。当前版本的复验入口见[原生联测](../../dolina-plugins/plugins/zentao/script/check-sources.sh)。仅测试连接不保存，保存时重新验证一次。保存后的列表、详情、同号查询和图片读取未增加登录次数。模拟失效后下一次读取仅增加一次登录，输错口令不覆盖已保存连接，断开后禁止继续读取。宿主测试写入次数为零。
- Worker 独立模拟服务测试覆盖登录后 Cookie 轮换、并发读取、模拟时钟超过五分钟、换账号、403、服务离线、写回前失效和提交后丢失回执。丢失回执用例只收到一次提交。测试用例中写入仅发生在本地模拟服务内。
- 两个 Worker 示例均通过 CLI 和生成的 JSON Schema 校验。Rust 默认测试宿主 223 项和插件 API 11 项通过，26 项默认忽略。另行运行了上述两项隔离 Worker 集成测试和 [Test Lab 回归](../../dolina-plugins/plugins/testlab/docs/TEST_LAB_UI_ACCEPTANCE.md)。凭据和请求边界见[禅道实现](../../dolina-plugins/plugins/zentao/docs/ZENTAO_PLUGIN_IMPLEMENTATION.md#44-凭据和会话)。

### 6.3 逐次确认的清单校验（2026-12-12）

离线执行 `cargo test --offline -p dolina_plugin_api`，15 项通过，包括 SDK 类型与 Schema 一致性、旧模式兼容和新模式拒绝混用。另用 Ajv 按 JSON Schema 2020-12 校验 12 组输入，覆盖 0.9.1 清单、旧 API、未知模式、缺失或空操作、三种冲突字段、只读及旧版授权组合。未调用模型或连接正式站点。这组结果只覆盖声明与校验，不作为实际窗口、系统钥匙串或线上写回的验收记录。
