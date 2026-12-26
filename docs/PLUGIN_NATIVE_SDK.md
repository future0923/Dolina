# Dolina 原生插件 SDK 设计

2026-12-13 · 面向插件作者、发行方和宿主维护者。**签名桌面模块可以与服务或 Worker 一起独立发布，更新同一 ABI 的插件无需重启 Dolina。** 当前验证范围是 macOS arm64。用户在应用中安装成品文件，无需 Rust、Node、插件源码或打包工具。参见[构建桌面 SDK](../sdk/desktop/BUILD.md)、[安装与分发](PLUGIN_DISTRIBUTION.md)及[独立桌面插件验收记录](DESKTOP_PLUGIN_ACCEPTANCE.md)。

§1 说明当前签名模块的导出接口和旧式静态示例。§2–§3 说明依赖、注册和生命周期。§4.3 为已实现的只读接口。标为目标或伪代码的契约仍在开发。

先看 [Test Lab 的调用路径](../../dolina-plugins/plugins/testlab/docs/TEST_LAB_DESIGN.md#3-总体架构)，再看 [分批交付与回退](PLUGIN_INTEGRATION_REVIEW.md)。原生接口以本文为准，进程安装包格式见 [插件平台](PLUGIN_PLATFORM.md)，调度状态与授权见 [任务协议](PLUGIN_JOBS.md)，视觉以 [统一原型](../design/dolina-prototype.html) 为准。

| 开发需求 | 使用的能力 | 当前进度 |
|---|---|---|
| 在项目里打开自定义原生页面 | `surface::Contribution`、GPUI 实体、页面工厂 | 可作为签名桌面模块发布，见 §1.1。`Plugin` 和 `Page` 示例保留静态入口 |
| 读取当前对话项目、使用主题 | `Host.projects`、`Host.palette` | 挂载时的项目、主目录与附加目录、六个颜色。保留 `Host.project` 兼容现有页面 |
| 识别多个 Git 仓库并锁定版本 | `Host.git.inspect / resolve` | 可读已选目录的本地工作树，支持分支、标签和完整提交号 |
| 读取历史数据、定位旧资源 | `Host.storage`、`Host.references` | 独立快照、分项目版本化引用可用。服务页面的消息附件与旧引用回跳见 §1.1 |
| 让 Agent、按钮和计划共用同一项操作 | 工具桥、任务提供方、原生按钮 | 本机 stdio 服务和静态链接的 Rust 命令可用，见 §1.2 和 §1.4 |
| 注册卡片、打开原对话、插入引用 | 消息扩展、路由、草稿接口 | 已可用。由原生视图生成卡片、引用和草稿，宿主校验项目、打开对话、插入草稿 |
| 提供待办、登录和写回 | 注册受信任的事项适配器、布局 | 可用，安装快照、连接和确认由宿主控制，见 §1.3 |
| 独立发布第三方包 | 声明式、Worker、本机服务或发行方签发的原生模块 | 普通进程包使用协议。原生模块还需严格匹配桌面 ABI、发行公钥及用户授权 |

## 1. 今天能写的插件

[SDK](../crates/dolina_gpui/src/lib.rs) 重导出 `gpui_kit`。插件依赖 `dolina_gpui`，不引用 `Workspace`、宿主私有模块或另一业务插件。当前签名桌面模块通过 [`desktop::Exports`](../crates/dolina_gpui/src/desktop.rs) 导出下列两种贡献，至少提供一项。

| 构建描述字段 | Rust 类型 | 配对方式 |
|---|---|---|
| `surfaces` | `surface::Contribution` | 同包清单中的本地服务。可提供侧栏页面、对话卡片、底栏、设置和导航。见 [Test Lab](../../dolina-plugins/plugins/testlab/desktop-module.json) |
| `tasks` | `task::Contribution` | 原生清单或兼容 Worker 清单声明的 `taskSource`，提供事项适配器和 GPUI 布局。见[禅道](../../dolina-plugins/plugins/zentao/desktop-module.json) |

**信任要求。** 原生扩展与应用同进程，拥有应用的完整权限，无法用 Worker 沙箱约束。签名确认发行者和包内容，不能保证模块行为安全。发行方须审核代码、依赖和权限，用户须明确批准原生扩展。适合隔离执行的第三方逻辑可使用[进程页面协议](PLUGIN_UI_ARCHITECTURE.md)。

### 从独立仓库生成模块

插件仓库在根目录放 `desktop-module.json`，用 `name` 指定模块名，`crates` 按依赖顺序列出各 crate 的 `path` 和 `deps`。依赖可选定版本，例如 `base64@0.22`，另需的私有依赖在 `cargo` 指定。`surfaces` 或 `tasks` 填写公开的贡献常量路径。以下结构对应以 `example_ui::SURFACE` 提供服务视图的插件。

```json
{
  "name": "example_desktop",
  "crates": {
    "example_ui": {
      "path": "src/lib.rs",
      "deps": ["dolina_gpui", "gpui_kit"]
    }
  },
  "surfaces": ["example_ui::SURFACE"]
}
```

作者取得目标客户端配套的完整 `sdk/` 目录，在插件仓库执行以下命令。

```bash
sdk="/path/to/release/sdk"
mkdir -p build
node "$sdk/module.mjs" --source "$PWD" --out "$PWD/build/desktop.dylib" > build/module.json
```

[构建器](../sdk/desktop/module.mjs)核对 `rustc -vV` 与 SDK 制品摘要，复用发行方的 GPUI 和共享类型。它生成 `export_desktop!` 入口，检查模块依赖和导出符号，输出 `module`、`sdkSha256`、`sha256` 三项构建回执。`--cache` 可指向私有依赖构建缓存。仅向发行方交付审核所需的模块、回执和服务文件。发布方使用 [`pack.mjs`](../sdk/desktop/pack.mjs) 将已核验的文件和清单签成 `.dolina`，命令见[分发说明](PLUGIN_DISTRIBUTION.md#按插件单独编译与签发)。签名私钥只在受控发布环境使用。

### 旧式静态页面示例

[项目笔记](../examples/rust/native-project/src/lib.rs)与[构建命令](../examples/rust/native-project/README.md)演示 `Plugin` 和 `Page` 工厂。以下示例可单独编译为库，由组合程序静态登记。签名模块需要使用上表中的贡献类型。

```rust
use dolina_gpui::{Host, Page, Plugin, gpui};
use gpui::{AppContext as _, Context, IntoElement, ParentElement as _, Render,
           Styled as _, Window, assets::IconName, div};

pub static PLUGIN: Plugin = Plugin {
    id: "sample.notes",
    name: "项目笔记",
    about: "显示当前项目",
    icon: IconName::Folder,
    pages: &[Page {
        id: "home",
        title: "项目笔记",
        mount: |host, _, cx| cx.new(|_| Notes(host)).into(),
    }],
};

struct Notes(Host);
impl Render for Notes {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let name = self.0.project.as_ref().map(|p| p.name.clone())
            .unwrap_or_else(|| "当前对话没有项目".into());
        div().text_color((self.0.palette)().text).child(name)
    }
}
```

1. 将可信库作为应用组合层的 Cargo 依赖，在[组合入口](../examples/rust/desktop/src/main.rs)登记一个静态描述符。[原生适配器](../crates/dolina/src/plugins/native.rs) 接入现有内置开关。这类静态页面使用侧栏入口。
2. 用户打开页面后，[工作区](../crates/dolina/src/workspace/plugin_surface.rs) 调用一次 `mount(Host, &mut Window, &mut App) -> AnyView`。实体拥有内容区、布局、滚动、事件和状态。重绘仅复用实体。初始焦点在容器，已聚焦的 GPUI 按钮用一次点击处理键盘激活。
3. 项目快照包含 `name/root/extra_dirs`，全局对话可能为空。关闭、禁用或上下文失效时宿主释放视图引用。插件自行保留的强引用和线程不会随之自动消失。当前示例没有启动后台服务。
4. 静态链接的插件可即时启停。更换此示例编入客户端的 Rust 代码需要构建并启动新版。仅凭同名清单、MCP 服务或文件不能替换该静态入口。

### 1.1 给已安装的服务提供原生视图

[服务视图接口](../crates/dolina_gpui/src/surface.rs)使用已安装的服务、项目范围和权限。签名模块将视图导出到 `surfaces`。例如 [Test Lab 视图](../../dolina-plugins/plugins/testlab/crates/testlab-ui/src/lib.rs)提供 `testlab_ui::SURFACE`，其 `plugin`、`server`、`page` 分别是 `testlab.mobile`、`testlab`、`reports`。模块中每个服务名及页面 ID 必须唯一。启用时，宿主核对同包清单并执行 `accepts` 检查。签名安装包声明的视图集完整覆盖此安装的服务视图，避免旧静态回调补回新版已移除的入口。

1. [配对与挂载](../crates/dolina/src/workspace/linked_surface.rs) 按插件 ID 和服务名精确匹配。一个配对提供一个侧栏入口，同一插件内页面 ID 唯一。未安装、已停用、手动服务、项目不匹配及 `accepts` 拒绝的配对不会发布页面。进程页面和原生入口的插件、服务、页面 ID 三者相同，则仅显示原生入口。
2. [服务适配器](../crates/dolina/src/workspace/plugin_backend.rs) 向 `accepts` 传入按本服务筛选的 `{ server, tools, ui, jobs }`。旧 `testReports` 服务仍传入该声明的原始字段，不泄漏其他服务的传输配置、凭据和命令。页面打开时再次读安装库，核对快照目录、声明与权限。
3. `mount` 创建 GPUI 实体。宿主提供容器焦点、可用内容宽度、项目名和目录、入口路由、主题及[菜单](../crates/dolina_gpui/src/menu.rs)。当前页面的子菜单在容器上接焦点，只有主动导航后 Enter 才确认。旧页面关闭、切换或失效后，菜单的弱回调失效，页面的旧服务句柄拒绝新读取和操作。
4. `Provider.backend` 通过宿主代理工作。`read` 返回只读工具的 JSON 数据。`call` 返回原 MCP 包，只能执行声明的界面操作或已有项目批准的任务。普通任务详见 §1.2。环境设置及旧清单的显式按钮沿用单次点击授权。`progress` 复用已绑定任务的进度缓存，`revision` 传递同一项目与服务的更新标记。除内存更新标记外，服务调用在后台执行。
5. `card_policy` 接收本次调用和本轮同一服务的两个迭代器。之前的调用按从近到远排列，之后的调用按时间顺序排列。宿主传给策略及卡片工厂的工具文本不带末尾的宿主图片缓存标记，历史回放也遵循这一约定。原始回执和图片记录保留，工厂无法生成卡片时仍可从工具行看图。回调不做 I/O。宿主可能在滚动和重绘时复用策略结果。策略只依赖传入的服务声明和调用记录，不依赖时间、外部状态或调用次数。实时进度在卡片视图内刷新。优先用调用参数筛选同一任务，再读取必要的回执字段，避免为分组展开完整报告。可保留原行、替换、追加、在行内展开或由其他卡片覆盖。`CardDisplay::Group(String)` 将插件生成的摘要传给卡片工厂，只影响显示，不改变模型历史。宿主保留失败和拒绝的工具行。普通服务没有策略时默认追加，卡片工厂返回空值时保留原行。插件还可挂载 `indicator` 和 `settings`，分别提供底栏状态和已安装插件卡片里的内容。

   对已完成且无需立即操作的回执，返回 `CardDisplay::Inline`。工具行默认收起，单条调用和步骤组内的调用都能原位展开，连续调用各自保存展开状态。展开后宿主才请求卡片，收起动画结束后卸载。卡片工厂可以重复调用，不能在渲染时提交操作。工厂返回空值时在原位显示工具文本。需要用户决定的事项和重要提示应直接显示，可用 `Append` 保留工具行并在下方显示卡片。
6. `Navigation::Gallery { images, index, origin }` 复用宿主图片弹框。索引从零开始，来源位置用窗口坐标。`GalleryImage.load` 在后台按需读取并返回 `Arc<Image>`。仅点击时执行当前帧的 `GalleryAction.invoke`。切换或关闭后丢弃过期结果。
7. `Navigation::Page` 在自己的服务中打开指定项目和路由。`Conversation` 检查同项目和会话上下文授权。`Draft` 只填草稿并附上 `Image` 或 `Reference`，不会自动发送。引用对象带 `plugin`、`project`、`title`、`summary` 和自定义路由字段。宿主核对身份并保留服务名，回跳时移除内部的 `_service` 键。旧记录没有服务名时，仅在能够唯一确定页面时打开。当前兼容附件格式与 §6 的目标路由分开管理。
8. 可选的 `review` 回调根据当前服务声明返回 `Review { summary, details }`。安装预览仅查询已激活的注册项，不加载候选模块获取文案。首次安装的权限说明应写入清单。回调只负责显示说明，禁止在审批前启动服务。

服务视图的 `surface::Contribution` 还有两个字段。未使用时填 `user_actions: &[]` 和 `progress: None`。

| 字段 | 配对要求 |
|---|---|
| `user_actions: &'static [&'static str]` | 受信任视图实现的按钮工具名列表。每一项还需在同一插件同一服务的已审核清单中声明 `userAction: true`。建议在 `accepts` 中校验工具名、类别和条件，避免挂载不兼容的页面 |
| `progress: Option<(&'static str, &'static str)>` | 与计划回执共用进度时填 `Some(("build", "phase"))`。前者必须对应一个可执行页面任务，后者必须为不含破坏性分支的纯只读工具。配对后的 stdio 服务要能让额外的界面只读连接访问相同任务，避免长调用阻塞界面。未配对时普通任务可使用分别缓存的只读查询 |

接口可参照 [Reader 离线测试](../crates/dolina/src/workspace/linked_surface.rs)。旧式 [Test Lab 组合入口](../../dolina-plugins/plugins/testlab/desktop/src/main.rs)使用 `dolina::run_with_surfaces(&[], &[my_ui::SURFACE])` 静态登记，第一组为普通原生插件，第二组为服务视图。独立插件包由宿主加载模块，无需向客户端入口添加业务依赖。

#### 只读请求断线恢复

宿主对已授权的插件只读调用发送 `params._meta["dolina/managedRead"] = true`。服务收到后只尝试一次。遇到可恢复的故障时返回 `isError: true`，并在结果的 `_meta["dolina/readError"]` 填写 `network`（网络连接中断）、`team_database`（团队数据库连接中断）或 `busy`（服务繁忙）。不要把原始异常、地址、SQL 或凭据放入元数据。权限、登录、证书、参数错误和写入操作都不应标为可重试。

- `Provider.backend.read` 在后台执行，第一次失败后等待 1 秒，第二次失败后等待 2 秒，最多尝试三次。
- 需要持续恢复的页面用 `dolina_gpui::read_recovery::read_while_open`。它通过 `read_once` 每次只发出一个请求，等待时间从 1 秒起逐次翻倍，最长 30 秒。回调在发生临时故障和再次请求前检查页面生命周期与请求编号，若页面关闭、切换项目或用户手动刷新，返回 `false` 取消旧请求。应用结果前仍须检查请求编号。
- 未声明故障类别时，宿主不会根据错误文案推测重试条件。按钮、任务提交和模型调用不参与此重试机制。

### 1.2 普通服务的任务按钮与进度

在插件自己的本地 stdio 服务上使用既有 `contributes.tools` 和 `contributes.jobs`，无需声明报告页面。下面是文档预览插件的贡献片段。服务名为 `docs`，任务仅供交互运行。

```json
{
  "tools": {
    "docs": {
      "build": { "category": "execute" },
      "phase": { "category": "read" }
    }
  },
  "jobs": [{
    "id": "preview",
    "title": "生成文档预览",
    "version": 1,
    "schedule": false,
    "provider": { "kind": "mcp", "server": "docs", "execute": "build" },
    "input": {
      "type": "object", "additionalProperties": false,
      "properties": { "mode": { "type": "string", "enum": ["preview"] } },
      "required": ["mode"]
    }
  }]
}
```

- 上例使用已有的项目授权。按钮在后台调用 `backend.call("build", json!({"mode":"preview"}))`。执行工具必须只对应本服务的一个任务，参数须满足 `input` 且序列化后最多 8192 字节。拒绝未声明的写操作、外部访问、破坏类和可切换为破坏类的工具。
- 宿主检查服务开关、写权限、允许列表、拒绝列表和项目范围。普通任务还必须有用户在该项目的对话中授予的有效执行类批准。宿主通过 Broker 再查服务实时工具和授权，缺少批准就拒绝。调用不会伪造点击元数据，也不能复用会话批准或计划批准。服务升级、工具变化或撤权后重新审核。
- 收到运行编号后调用 `backend.progress("build", "phase", run_id)`。第一个参数是 `provider.execute` 的工具名，第二个是同一服务已声明的纯只读工具名。宿主传入 `{runId, afterSeq, waitFor:"progress"}`，接收 `{runId, nextSeq, progress:{run:{runId}, ...}}`。两个编号都需匹配，游标不能倒退。宿主按项目、安装快照、服务、执行工具、进度工具、运行编号和权限代次区分缓存，命中缓存前重新核对权限。
- 见 [普通服务的 stdio 回归](../crates/dolina/src/workspace/plugin_backend.rs) 中的 `ordinary_service_jobs_require_permission_and_isolate_progress`。宿主不持有业务状态机，任务执行和进度数据由服务提供。

**只授权当前点击。** 若要支持用户主动执行一次，将上例的 `build` 工具改为 `{"category":"execute","userAction":true,"notifyChanges":true}`，并在配对的原生视图填写 `user_actions: &["build"]`。在用户确认对应动作后才可调用 `backend.call`。不得在渲染、初始化、后台刷新或收到模型消息时触发。宿主复查服务、写权限、项目范围、安装快照与工具限制。一次点击只覆盖当前调用，Agent 和定时计划仍按各自的授权流程运行。

工具成功后，`notifyChanges` 使当前项目的同一服务观察者收到更新标记。拒绝和错误不触发该通知。仅供界面使用的操作可另设 `uiOnly: true`，Agent 无法枚举或直接调用，也不能用作计划执行入口。完整限制见[服务工具声明](PLUGIN_PLATFORM.md#32-本机服务的工具与界面按钮)。

### 1.3 已审核事项来源的适配器与 GPUI 布局

[事项 SDK](../crates/dolina_plugin_sdk/src/tasks.rs)负责请求和会话接口。[GPUI SDK](../crates/dolina_gpui/src/task.rs)的 `task::Contribution` 将 `adapter: Registration` 与 `layout: &'static dyn Layout` 配对。签名模块导出 `tasks`，例如 [`dolina_zentao_ui::LAYOUT`](../../dolina-plugins/plugins/zentao/ui/src/lib.rs)。模块的插件 ID、来源 ID 必须与清单相符。快照指纹包含模块文件，宿主会在验签并复核快照后用实际获批的指纹填充 `Registration.fingerprints`，避免循环计算。无窗口 MCP 辅助进程只为本次绑定的事项来源激活对应的签名模块。

**纯 Rust 任务来源。** 参考[禅道清单](../../dolina-plugins/plugins/zentao/plugin/dolina-plugin.json)。使用 `manifestVersion: 1`、`api: "^1.9"`、`execution: "native"`、`capabilities: ["network"]` 和空的 `files`。省略 `main` 与 `runtime`。在 `contributes.views` 中声明至少一个带 `task` 与 `sharedPassword` 的 `taskSource`，可通过 `composerSource.taskSource` 引用同包来源。每个任务来源都须对应一个模块导出项。此模式不接收 Worker 命令、脚本、进程钩子或额外的 MCP 映射。

构建时可用 `--plugin-worker-dev validate` 检查源码声明。`sourceOnly` 仅表示声明校验通过。签发后包内只有 `dolina-plugin.json`、`native/desktop.dylib` 和 `native/desktop.json`。通用客户端要求整个包验签通过，仍需用户确认原生权限、网络和入口。安装记录中的 `native_tasks` 与 `worker` 分开存放，共用快照、授权代次和连接存储标识。原生来源不会准备 Node 或启动 Worker。已有 `execution: "worker"` 包继续使用原入口和协议。

**旧式静态组合示例。** [禅道和 Test Lab 的组合](../../dolina-plugins/plugins/zentao/tests/combined/src/main.rs)将布局及适配器分别静态登记，须预先提供获批的快照指纹。

```rust
fn main() {
    dolina_gpui::task::install(&[dolina_zentao_ui::LAYOUT]);
    dolina::run_with_adapters(&[], &[testlab_ui::SURFACE], &[dolina_zentao::ADAPTER]);
}
```

1. 插件发布 `taskSource`，声明连接字段、事项类型、详情字段和操作。宿主先校验已审核、已启用的安装快照及项目范围。签名包更新会切换活动注册项。只有上面的旧式静态注册在进程启动时装入一次。
2. [宿主选择适配器](../crates/dolina/src/task_sources/native.rs) 时匹配插件、来源和经审阅的快照指纹，注册项另带认证修订。签名原生来源缺少适配器、出现重复、无效或快照不符时拒绝请求，不将凭据转给其他实现。普通 Worker 来源未配对静态适配器时使用 Worker。布局也必须与获准的实现匹配，单独注册布局不能取得连接权限。
3. `Registration.create` 生成按连接隔离的 `Session`。宿主按调用借出 `Transport`，控制目的站点、登录路径、请求时限和响应上限。受信任的适配器仅在认证时读取凭据，禁止把密码和 Cookie 传回界面、Agent 或日志。变更安装、授权代次或认证实现时不沿用旧连接。同一进程里的原生代码仍需在编译前审查。
4. 对逐次授权的来源，事项 API `^1.9` 的 `task.writeAuthorization` 填 `perAction`，同时声明非空 `operations`。连接不含写入开关和固定编号。保留老式开关的来源继续按既有范围限制。没有操作的来源只读。
5. 通过 [宿主确认流程](../crates/dolina/src/task_sources/writeback.rs) 才能提交。Agent 仅能制作草稿。用户确认后复验当前项目、连接、事项和操作，只有该次写入拿到临时范围。失效、撤权、内容冲突或已消费的确认均不可提交。结果未知时保留待核对状态，不自动重试。

[独立示例与回归命令](../../dolina-plugins/plugins/zentao/README.md)包含同一个来源在两个实现之间的转换、与另一来源共存以及逐次授权的异常流程。

### 1.4 无窗口原生命令与计划任务

本节的 `commands::Registration` 仍通过旧式静态表注册。当前 `desktop::Exports` 没有命令表，独立插件包可使用已声明的 stdio 工具及任务接口。

一个插件可以同时提供 [stdio 可执行文件](../examples/rust/native-jobs/src/main.rs)和[可静态链接的 Rust 库](../examples/rust/native-jobs/src/lib.rs)。二者共用同一份[服务清单](../examples/rust/native-jobs/plugin/dolina-plugin.json)。默认桌面按既有 stdio 协议调用服务。发行方审核 Rust 源码与安装包后，可将实现链接到组合程序。工具和任务通过 [`dolina_plugin_sdk::commands`](../crates/dolina_plugin_sdk/src/commands.rs) 定义，业务库无需 GPUI。

**注册和分派**

[示例入口](../examples/rust/native-jobs/desktop/src/main.rs)在编译时固定受信任的快照指纹。[`run_with_commands`](../crates/dolina/src/lib.rs) 的参数依次为独立 GPUI 插件、配套视图、事项适配器和命令服务。桌面与 `--automation-runner` 在分派启动模式之前装入同一张静态表。前三组可为空。

```rust
const APPROVED: &[&str] = &[env!("QUEUE_CHECK_FINGERPRINT")];

fn main() {
    let commands = const { &[native_jobs::registration(APPROVED)] };
    dolina::run_with_commands(&[], &[], &[], commands);
}
```

1. 在 `execution: declarative` 清单中声明本地 `mcpServers`、同服务的 `tools`、需要的 `context` 和可选 `jobs`。项目仍需安装、启用和授权。注册表不会自动安装服务或授予写权限。
2. 声明 `commands::Registration { plugin, server, revision, fingerprints, commands }`。`plugin` 为安装包 ID，`server` 为清单里的服务名。`revision` 标识受信任实现，变更执行语义或兼容性时更新。`fingerprints` 使用审核过的目录快照的 [`worker::fingerprint`](../crates/dolina/src/plugins/worker.rs)。生成方法见[示例构建步骤](../examples/rust/native-jobs/README.md)。分发压缩包摘要和当前用户目录现场计算出的指纹均不能充当信任列表。
3. [宿主](../crates/dolina/src/extensions/native_commands.rs)按安装归属和服务名配对。未登记该组合时继续使用原传输。已有配对却重名、快照不符、服务命令或声明有变化时拒绝调用，不向另一个进程重试。当前适用于声明式包自己的本地 stdio 服务，服务不能配置密钥、凭据包、OAuth 客户端，也不能同时作为 `contributes.ui` 的进程页面来源。§1.1 的独立 GPUI 视图可以单独配对。
4. 每个 `Command { name, description, input, category, handler }` 对应这个服务中的一个声明工具，工具集合和类别须完整一致。`Category` 支持 `Read`、`Device`、`Execute`、`Destructive` 和 `External`。`input` 是静态 JSON 字符串，使用[宿主支持的对象 schema 子集](../crates/dolina_plugin_api/src/jobs.rs)。对象要有 `properties` 和 `additionalProperties: false`。宿主拒绝未声明字段、顶层 `_meta` 和不符合定义的输入。控制按钮、普通工具和计划的各自授权规则继续生效。

| 处理器 | 使用方式 |
|---|---|
| `Handler::Call(fn(&Context, Value) -> Result<Value, String>)` | 普通工具返回业务 JSON。宿主包装成 MCP 的 `structuredContent` 和 `content` 文本。这个工具不能再绑定计划任务 |
| `Handler::Job(&'static dyn JobProvider)` | 绑定本服务唯一对应的 `jobs[].provider.execute`。执行类工具的 `input` 解析后必须与任务的 `input` 相同。普通调用和计划共用 `start`。预设发现、按请求找回和终态核对见[任务协议 §4.1](PLUGIN_JOBS.md#41-原生任务适配) |

**一次调用的上下文**

[工具桥](../crates/dolina/src/extensions/bridge.rs)负责工具发现、按项目检查权限、审批和执行前复核。由宿主构造下列字段，插件不要从业务参数推断来源。

| `Context` 字段 | 约定 |
|---|---|
| `origin` | `Agent` 表示普通工具调用，`Button` 表示宿主确认的单次手势，`Host` 用于宿主只读请求和任务描述。`Plan { id, title }` 用于已登记计划的启动与跟踪，标题可能缺省。授权归属取决于计划 ID |
| `request_id` | 普通调用每次生成新键。计划保存原键，恢复时沿用。提供方按项目、计划及请求核对已受理输入 |
| `project`、`conversation` | 声明 `project` 后可读 `Project { name, root, dirs }`。主目录在前，附加目录随后。声明 `conversation` 后，只有带真实来源的 Agent 轮次才收到原对话 ID |
| `storage` | 宿主为配置档、插件、服务和项目主目录确定的私有路径。插件首次写入时按需建目录，实现事务、并发控制与迁移。此路径与 §4.3 的只读快照接口分开 |
| `environment_digest` | 外部访问获批时可带环境摘要。处理器在实际发请求前复查目标，禁止将摘要当作密钥或扩大批准范围 |
| `deadline`、`cancelled` | 每次调用的截止时间和协作取消标志。副作用前及分段处理之间调用 `cx.check()?`，阻塞 IO 也要设置时限 |

原生处理器运行在宿主进程的工作线程上，可能同时服务多个项目。宿主限制并发、返回大小和等待时间，并捕获可展开的 panic。取消调用不会强制终止线程，也不代表已受理的任务已停止。超时或异常后先查证结果，避免重复写入。受信任代码本身必须遵守项目和数据访问范围，禁止持有窗口对象、泄露凭据或绕过宿主授权。

更换本节静态命令表需要重新构建并启动相应的组合程序。安装包与实现修订分别校验。原生与进程提供方的计划绑定不可互换，切换前先处理在途任务，再为所选实现重新获取预设并授权。离线复现见[队列示例](../examples/rust/native-jobs/README.md)。

## 2. 代码归属与依赖方向

```mermaid
flowchart TB
    A[独立桌面启动器] --> H[Dolina 主程序]
    A --> R[共享桌面运行库]
    R --> U[dolina_gpui]
    U --> S[dolina_plugin_sdk]
    H -. 授权后加载 .-> P[签名插件模块]
    P --> R
    P --> C[插件领域库]
    D[无窗口任务进程] --> C
    D --> S
    H --> S
    H --> U
    H --> B[进程插件适配器]
    B --> W[dolina_plugin_api]
```

| 位置 | 应公开的内容 | 不承担的职责 |
|---|---|---|
| [`dolina_plugin_sdk`](../crates/dolina_plugin_sdk/src/lib.rs)（无 GPUI） | 标识、上下文、错误、取消、服务句柄、任务及事件 trait | 不创建窗口，不启动模型，不依赖桌面程序 |
| `dolina_gpui`（已有，扩展） | GPUI、主题与控件、页面和卡片工厂、导航与焦点接口 | 不解释业务状态，不提供裸工作区引用 |
| `dolina_plugin_api`（已有） | 可序列化的协议、校验、版本化 DTO | 不序列化 GPUI 对象、回调或密钥 |
| 主程序 | 注册、项目选择、授权、用户确认、路由、计划、运行记录、系统适配 | 不解析业务文件、协议、表结构或平台名 |
| 业务插件仓库 | 自有 Rust 视图、领域逻辑、数据库迁移、服务、技能、测试和可选执行器 | 不依赖宿主内部模块，不控制授权结论 |

**构建与 ABI。** [构建脚本](../script/build-desktop-macos.sh)在主仓库外生成临时 Cargo 工程，只依赖[应用库](../crates/dolina/src/lib.rs)和[共享桌面运行库](../sdk/desktop/runtime/src/lib.rs)，以主仓库锁文件为基础。第一次构建得到 `libdolina_desktop_sdk.dylib`。将签名前原始库的 SHA-256 作为 `DOLINA_DESKTOP_ABI` 写入第二次编译的客户端，核对两次构建及导出 SDK 的摘要一致。另以 `DOLINA_DESKTOP_PUBLISHER` 指定发行方的 Ed25519 原始公钥。客户端不依赖业务仓库，也不读取签名私钥。

**加载边界。** `dolina_desktop_v1` 仅用 C 调用约定引导。模块比较 `desktop::runtime()` 的实例地址，确认与宿主共用同一份运行库，再返回 Rust `Exports` 指针。GPUI 类型、回调和对象仍遵循这次构建的 Rust ABI。不能靠入口名或 SDK 语义版本跨 ABI 加载。运行库变化后，发行方须基于新的 SDK 重新编译并签发插件。直接运行[默认启动器](../crates/dolina/src/main.rs)也不会自动获得配套公钥和共享运行库。

## 3. 注册、启用与卸载

### 3.1 插件描述与版本

**签名桌面模块。** 安装库分别保存业务清单版本、快照目录和审核通过的 `desktop` 摘要。`native/desktop.json` 保存 `sdk` 与 `signature`。签发器与[宿主验证器](../crates/dolina/src/plugins/desktop.rs)对域标识、原始 SDK 摘要及按路径排序的文件集合计算 SHA-256，再对结果执行 Ed25519 签名与验证。路径与文件内容都带长度。签名覆盖清单、`native/desktop.dylib`、配套 Worker 或服务和所有列出的资源，排除签名记录自身。清单 API 版本和桌面 ABI 需分别校验。

**旧式静态页面。** 保留 §1 的 `Plugin`、`Page` 字面量。[`Registration`](../crates/dolina_gpui/src/lib.rs) 由 `plugin` 和 `core` 组成。旧页面通过 `Registration::from_pages(&PLUGIN)` 注册，缺省插件版本为 `0.0.0`，SDK 要求为 `^0.1`，没有服务依赖。要声明真实版本和服务关系，可写成下面的形式。

```rust
use dolina_gpui::{Registration, sdk::CoreRegistration};
static PLUGINS: &[Registration] = &[Registration {
    plugin: &native_project::PLUGIN,
    core: CoreRegistration {
        version: "0.1.0",
        requires: &["settings"],
        ..CoreRegistration::pages(native_project::PLUGIN.id)
    },
}];
```

宿主先校验插件命名空间、页面局部标识和已有安装，再按 SDK 版本及服务关系筛选可用声明。冲突的原生提供方全部拒绝，依赖方也不会发布入口。已有安装优先，已链接的原生标识即使停用也拒绝同名进程包覆盖。无法读取安装库时跳过原生扩展。拒绝原因输出到标准错误。服务名目前只用于依赖和启停判定，还没有跨插件对象调用。上述冲突规则针对静态插件标识。签名服务视图与事项来源沿用其安装包身份，升级条件按[本地包更新规则](PLUGIN_DISTRIBUTION.md#3-更新换目录与回退)处理。

**后续目标。** 以下类型用于说明完整激活和贡献注册契约，当前不能按此签名编译。

```rust
struct CoreRegistration {
    id: PluginId, version: Version, sdk: VersionReq,
    requires: Vec<ServiceRequirement>, provides: Vec<ServiceSpec>,
    capabilities: Vec<Capability>, contributions: Contributions,
    activate: fn(CoreHost, Lifetime) -> Result<Box<dyn Instance>, PluginError>,
}
struct Registration {
    core: CoreRegistration,
    desktop: fn(&mut DesktopRegistry) -> Result<(), PluginError>,
}
```

- 身份键为 `plugin_id`。资源键为 `(plugin_id, kind, local_id, major)`。项目授权和历史另带安装身份、来源、修订和项目。标题、翻译、排序、文件路径不能充当主键。
- `version` 表示插件版本，`sdk` 约束源码 API。任务输入版本、引用格式、存储版本及进程协议版本各自演进。新增可选字段应有缺省行为。删除字段、改变含义或扩大副作用需新主版本和迁移。禁用未知必需能力，可选能力缺失时隐藏相应入口并说明原因。
- 收集静态描述阶段禁止登录、启动服务、扫描目录和打开数据库。依次校验版本、冲突、能力、必需依赖和环。任一插件注册失败应撤销该插件全部贡献，给出依赖链，保留无关插件。
- 同 ID 的新原生实现与旧安装快照只能有一个活动提供方。切换须由发行层明确标明迁移关系，核对原插件身份和数据版本。普通同名包拒绝接管。迁移只复用已核对的记录，旧授权不自动继承。为防旧模板与新页面同时注册，按同一代注册表一次发布页面、路由、工具和任务绑定。

### 3.2 生命周期

**签名模块的生命周期。**

1. [安装器](../crates/dolina/src/extensions/catalog.rs)预览时检查发行签名、ABI 和文件集合。用户明确确认后，将内容复制到新快照再验签。两次摘要不同即拒装。
2. [安装库](../crates/dolina/src/extensions/mod.rs)保存前准备已启用插件的注册项。首次激活该快照时重验批准摘要、插件 ID、版本与适用的 Worker 指纹，仅加载经过校验的模块字节。注册失败会中止本次变更。保存成功才发布新表。启动时失效的快照会被隔离，避免影响其他插件。
3. 派发按插件 ID 和活动快照目录查询，项目范围及调用权限单独校验。同 ABI 的更新与回退都须重新审核，无需重启应用。停用和卸载会移除活动项。已打开的页面可能需要重新进入，任务与未保存状态的跨版本迁移须由插件处理。
4. 模块按批准摘要缓存。GPUI 对象、异步回调和虚函数表可能继续引用旧代码，因此已加载的旧映像要到进程退出才回收。频繁换版可能增加内存占用。停用不能强制终止插件线程或撤销既有副作用。

**视图作用域。** 内核为每次启用创建一个 `Scope`，每次挂载从该代次派生视图作用域。插件可将 `Host.lifetime` 克隆到后台，回到 UI 线程时用 `is_current()` 检查结果能否应用。关页、项目快照变化和停用会使旧令牌失效。重新启用不会恢复旧令牌。取消是协作式的，插件仍负责结束自己启动的线程。

**目标状态机。** 项目级共享实例、首次调用合并及任务交接按下表继续实现。

| 状态 | 进入方式 | 允许的行为 | 离开条件 |
|---|---|---|---|
| 已登记 | 构建并校验描述 | 显示信息、开关、能力 | 开启且依赖就绪 |
| 已启用 | 发布贡献索引 | 路由发现、读取描述 | 首次调用激活或停用 |
| 激活中 | 按插件和作用域合并首次请求 | 建立最小服务，绑定生命周期 | 成功或回滚所有资源 |
| 活跃 | 激活完成 | 接受已授权操作和订阅 | 停用、更新、退出 |
| 停止中 | 冻结新请求并提升代次 | 取消订阅、处理在途工作、刷盘 | 已交接、已结束或转待核对 |
| 已停用或故障 | 移除可操作入口 | 只读历史摘要、诊断、重新启用 | 修复后新代次 |

生命周期由应用、插件、项目、视图四级令牌管理。关闭页面只取消视图订阅。持久任务属于执行器。停用时先阻止新操作，使用已持有的清理句柄请求停止并归还租约。无法确认时保留未核实记录，禁用新任务，不为查询状态偷偷重启已撤权的插件。正常退出允许经授权的外部任务进程继续。所有异步结果携带代次，旧回调晚到时丢弃。释放顺序为视图、订阅、短任务、项目实例、插件实例。

## 4. 宿主接口目录

下列是目标名称及建议签名。规划中的通用异步调用返回 `Result<T, PluginError>`。当前 §1.4 的处理器使用 `Result<T, String>`，§4.3 的只读代码使用 `ReadError`。禁止在 GPUI 渲染函数内发起 IO。具有副作用的调用由宿主绑定身份和授权。插件不能自行构造可信点击或审批令牌。

| 接口 | 输入与返回 | 关键约束 |
|---|---|---|
| `registry.page / settings / panel` | 局部 ID、位置、图标、工厂 → 注册句柄 | 仅主线程挂载，关闭释放。设置页可无项目 |
| `registry.card / status` | 消息类型、格式版本、工厂或聚合订阅 → 句柄 | 历史重放只读，无插件显示已保存的摘要 |
| `registry.command / menu / shortcut` | 命令 ID、允许位置、可用条件 → 句柄 | 菜单点击和快捷键使用同一路由，冲突可查 |
| `registry.tool / skill` | 名称、输入输出约束、能力、风险分类、处理器或资源 → 句柄 | 工具发现按项目过滤。技能不授予执行权限 |
| `registry.job` | 描述、输入版本、可调度性、提供方 → 任务键 | 交互和计划共享同一业务执行器 |
| `registry.task_source` | 类型、字段、操作、连接和查询提供方 → 来源键 | 写回预览和提交分离 |
| `projects.current / roots` | 宿主上下文 → 可空项目与目录快照 | 无项目时禁止回退到进程工作目录 |
| `git.inspect / resolve` | 目录句柄、可选 ref → 仓库根、分支、标签、提交、工作区状态 | 只读本地，分支和标签同名要消歧 |
| `files.pick_directory / open_location` | 真实操作、约束或文件引用 → 目录授权或导航结果 | 用户取消无副作用，按真实路径复验 |
| `commands.invoke / jobs.start` | 操作键、输入、调用上下文 → 结果或回执 | 宿主校验后分派，支持取消、超时和审计 |
| `jobs.observe / cancel / lookup` | 运行键、游标或请求键 → 流、停止回执或已知状态 | 同一次运行合并订阅，终态停止刷新 |
| `conversation.prepare_draft` | 目标对话、文本、引用数组 → 草稿变更 | 保留现有草稿，只能由用户发送 |
| `references.resolve / open` | 所有者、项目、版本、资源标识 → 只读目标或错误 | 重验访问权，附件不内嵌路径 |
| `storage.open / blobs.open` | 命名空间、作用域、版本或附件引用 → 存储句柄或流 | 配额、分页、迁移和清理分离 |
| `secrets.put / with_secret / remove` | 连接句柄和用途 → 凭据引用或限时使用 | 真实值只交给获准的连接适配器 |
| `http.send` | 已登记的连接、请求、超时和体积上限 → 响应流 | 按连接校验目标，跨域重定向不携带认证 |
| `events.subscribe / services.resolve` | 主题或服务 ID、主版本、范围 → 订阅或代理 | 只向已授权消费者公开，撤销即失效 |

### 4.1 把接口接到业务代码（目标伪代码）

以运行列表为例，页面和工具共享 `Runs` 服务，但页面不需要伪造 MCP 消息。列表查询不能隐含启动一次运行。下面的动态注册写法仅说明依赖方向，现有 Rust 接口使用 §1.4 的静态注册表。

```text
core.register_query("runs.list", read, Runs.list)
core.register_job("run", version=1, provider=Runs)
core.register_tool("run_start", execute, dispatch_to_job="run")
desktop.register_page("dashboard", Dashboard.mount)
desktop.register_card("run", version=1, RunCard.mount)
desktop.register_reference("step", version=1, Report.open_step)

Dashboard.on_open
  snapshot = await host.query("runs.list", filter, current_context)
  if still_current(snapshot) then update_visible_rows(snapshot)

Dashboard.on_run(user_action)
  receipt = await host.jobs.start("run", input, user_action)
  subscribe(receipt.key, receipt.cursor, view_lifetime)
```

`register_tool` 的适配器负责将输入解析为规范参数，不得跳过任务授权。用于对外显示的标题可以重名，注册键不能重名。`still_current` 核对插件代次、项目、窗口、路由和请求序号，不能只比较最后一次返回时间。受控查询失败保留上一份快照并标明过期。

### 4.2 第一批需要共用的 GPUI 组件

| 组件族 | 宿主提供 | 插件负责 |
|---|---|---|
| 表面与导航 | 页面容器、返回栈、分栏、标签、可定位的菜单、停靠位置 | 业务路由、主从选择、宽窄优先级 |
| 列表与树 | 虚拟行、稳定键、缩进、焦点移动、展开动画 | 行渲染、层级、展开条件、过滤和检索 |
| 表单与动作 | 按钮、输入、选择、错误提示、加载态和取消 | 字段意义、校验、联动与影响范围 |
| 证据与媒体 | 图片异步解码、缩放、预留比例、日志与代码导航 | 证据关联、遮罩、对比逻辑、过期说明 |
| 状态与无障碍 | 语义色、文字级别、图标、进度、减少动效、Tab 顺序 | 文案、状态转换、读屏标签及替代操作 |

优先从已有页面提取无业务依赖的组件。只有一个业务使用的绘制留在插件。每个公共组件至少提供键盘、窄窗、焦点、禁用、明暗主题和减少动效示例。组件库的存在不限制可信插件编写自己的 GPUI 控件。

### 4.3 已实现的只读接口

GPUI 页面在挂载时拿到 [Host](../crates/dolina_gpui/src/lib.rs)。领域库依赖无窗口 SDK 的 [project](../crates/dolina_plugin_sdk/src/project.rs)、[storage](../crates/dolina_plugin_sdk/src/storage.rs) 和 [references](../crates/dolina_plugin_sdk/src/references.rs)。下例按选定的目录键查询标签。界面先枚举目录，把选择保存在本项目中。每次打开页面都重新取目录句柄。

```rust
use dolina_gpui::{Host, sdk::project::{ReadError, ResolvedRevision, Revision}};

pub async fn tag_at(host: &Host, key: &str, tag: String)
    -> Result<ResolvedRevision, ReadError>
{
    host.projects.current().ok_or(ReadError::NoProject)?;
    let roots = host.projects.roots().await?;
    let root = roots.iter().find(|r| r.id.key() == key).ok_or(ReadError::OutsideScope)?;
    let repo = host.git.inspect(&root.id).await?;
    let pinned = host.git.resolve(&root.id, Revision::Tag(tag)).await?;
    if !host.lifetime.is_current() || pinned.repository_id != repo.repository_id {
        return Err(ReadError::Revoked);
    }
    Ok(pinned)
}
```

**项目与 Git。** 由宿主提供当前对话的上下文。全局对话的 `current()` 返回空，`roots()` 返回 `NoProject`。按主目录、附加目录的顺序规范化并去重，保留不可用目录的状态。只检查这些工作树，不向父级查找，也不递归扫描。普通目录返回 `NotRepository`。链接工作树需有对应的反向指针。标准子模块要求上级仓库与子模块均被选中，元数据位于上级的 `.git/modules` 且 `core.worktree` 指回子目录。通用的外部目录选择与授权仍待接入。

- `inspect` 返回本地分支、标签、工作区改动、当前分支及提交。分支与标签分别最多列出 256 项，超过时有截断标记。分离头和空仓库分别缺少分支和提交。当前实现遇到本机仓库的外部 clean/process 过滤器会拒绝读状态。
- `resolve` 接受 `Head`、`Branch`、`Tag`、`Name` 或完整 40/64 位十六进制 `Commit`。短名同时匹配分支和标签时返回 `AmbiguousRevision`。无匹配时返回 `RevisionNotFound`。接口不拉取、不切换工作树。单条 Git 输出限 1 MiB，一次 Git 查询预算 5 秒。
- 目录句柄绑定插件、项目、挂载代次及目录身份。项目路径被另一目录取代后，重新挂载也不会继承原快照。项目目录移动或重新克隆后需要重新建立映射。句柄的文本键用于记忆选择，不能代替当前授权。

**快照。** `host.storage.read_snapshot("notes.db", move |file, project_root| ...).await` 在后台给读者提供已核对的文件路径及项目根目录。命名空间为当前配置档下的 `native-data/<插件>/projects/<主目录键>/snapshots/<名字>`。名字使用 SDK 的 `valid_id`。宿主拒绝目录穿越和链接，Unix 下也拒绝硬链接。缺失返回 `SnapshotMissing`，读取中被替换返回 `SnapshotChanged`。宿主不建空库。插件使用只读连接、验证库内项目归属，只返回拥有所有权的数据，不能保留路径或连接。

**引用。** 插件用 `references.issue(Kind { name, version }, resource, summary)` 生成引用。宿主填入插件身份及限定到配置档和项目的标识。读取时 `resolve` 比对身份、种类和版本。`references.read_snapshot` 在同一挂载下完成核对和读取。定位串和展示摘要分别限 4096 和 1024 字节。摘要只用来展示。业务插件仍需验证资源 ID、所属记录和附件，不能把定位串当成操作指令。此处提供 Rust 只读接口，§6 的持久化消息与用户点击路由待接入。

**撤销与超时。** 页面渲染只读内存。挂载时及后台查询前后复查插件启用代次。另一进程停用再启用后，旧请求返回 `Revoked`，没有常驻轮询。一次后台读取最多等待 6 秒，超时丢弃结果。宿主可停止 Git 子进程，无法强制中止同进程插件闭包。可信插件仍须限制读取量，并在更新视图前再次核对 `lifetime` 和当前请求序号。

**验证。** 仅测试构建开启 `ui-test` 后可用 [NativeFixture](../crates/dolina/src/plugins/project_read/fixture.rs)。每个实例创建专用临时配置档，测试代码可通过 `snapshot_path` 放入一个独立副本。释放实例会撤销句柄。生产构建不提供这个写入口。

## 5. 一次调用怎样到达插件

```text
用户点击 → 命令键 ──────────┐
Agent 工具 → 工具桥 → 操作键 ├→ 范围与参数校验 → 授权 → 唯一处理器 → 结果或运行句柄
计划到点 → 任务键 ──────────┘                                  ↓
                                        运行记录 → 进度流 → 页面、卡片、底栏
```

1. 注册时把每个外部名字映射到限定键。工具桥维护对外名称和限定键的双向表，重名不覆盖。窗口按页面键查工厂。任务按插件、任务名和输入版本查提供方。界面重排不改变分派。
2. 宿主校验安装身份与项目授权，构造 §1.4 的 `commands::Context`。来源、请求键、可见项目和对话、截止时间及取消信号均由宿主提供。计划的时间槽由调度器保存。只读服务调用不能伪装成用户操作。
3. 原生命令在申请审批前校验输入，拒绝未声明字段和伪造的元数据。宿主可按实际参数提高风险类别，例如设备管理中的重置。审批后执行前再核对安装快照、实时工具描述和授权范围。
4. 进程内调用 Rust 处理器。Agent 需要 MCP 时由桥把协议转成同一处理器调用。独立 Worker、本机服务通过适配器收发协议。GPUI 的每次滚动和点击都无需经过模型。可重试只读失败遵守截止时间，写操作丢失回执时先查证。
5. 返回只读数据、草稿、领域引用或长任务回执。任务查询按原始请求 ID 恢复，用户主动重跑使用新 ID。工具成功表示请求被接受，任务结论由终态给出。详见 [任务协议](PLUGIN_JOBS.md)。

### 5.1 项目与多仓库

以发起对话的项目为准。全局聊天只提供不依赖项目的操作，选择项目后重新生成上下文。宿主只枚举项目主目录、附加目录及用户明确授权的外部目录。规范化、解析符号链接并去重，返回目录句柄和所属仓库信息。禁止无边界扫描上级或相邻项目。

Git 接口返回独立的 `rootId/repositoryId/head/branch?/tags/dirty`。工作树分别保留路径身份。仓库不可用、无提交、分离头、同名引用和非仓库均有明确状态。业务插件根据工程特征决定目录角色。用户选择按插件、项目、角色记忆，变更后重验。选择目录只放行该次授权的用途。计划冻结版本选择策略，执行时写入每个仓库的完整提交。重连使用原快照。

## 6. 页面、卡片和引用

原生控件由插件直接组合。宿主提供同版本的字体、颜色、图标、按钮、表格、列表、分栏、菜单、焦点与动效工具。先复用已有控件，业务特有布局保留在插件。桌面注册对象只在 UI 线程使用，后台服务不能持有 GPUI 的 `Window` 或 `Context<T>`。异步读取返回不可变快照，只有目标实体仍存活且版本匹配才能应用。

| 交互 | 状态所有者 | 验收条件 |
|---|---|---|
| 页面挂载与返回 | 宿主保留路由和来源，插件保留选中键、滚动位置及展开项 | 宽窄切换和返回不丢选择，不重复启动任务 |
| 运行卡片 | 时间线持有消息 ID 和摘要，插件按运行引用渲染 | 重放不执行，终态不订阅，工具错误可展开 |
| 工具审批 | 宿主持有真实目标和授权结果，插件可提供摘要和预览 | 预览不能改目标，取消后无写入 |
| 引用追问 | 宿主持有草稿与来源对话 ID，插件解析业务资源 | 两个同名对话按 ID 定位，多引用分别可打开 |
| 禁用与卸载 | 宿主保留可读摘要与插件标识 | 提示来源不可用，重新启用仍需校验项目与版本 |

统一路由建议使用如下持久化值。`resource` 对宿主不透明，必须经所属插件校验。禁止在 URL、日志或时间线明文嵌入凭据和附件内容。

```json
{
  "owner": "sample.notes",
  "kind": "note",
  "version": 1,
  "projectId": "p1",
  "resource": {"id": "n7", "revision": 3},
  "summary": "项目笔记第 3 版"
}
```

宿主解析路由时先校验插件身份、项目权限和格式版本，插件再核对资源归属。缺失附件返回有原因的占位，禁止用最近一张图替代。来自外部或历史记录的链接仅可导航，执行、删除、提交须重新发起命令。对话已归档或不可用时允许用户选择新目标，禁止按名称猜测或静默发送。

## 7. 存储、数据库与凭据

### 7.1 存储边界

| 作用域 | 所有者与索引 | 内容与生命周期 |
|---|---|---|
| 主程序 | 配置档、插件身份、项目、计划 | 注册代次、能力授权、任务日志、引用和用户配置。停用后保留历史 |
| 插件全局 | 配置档、插件身份 | 模式版本、共享连接元数据、设备索引。不得跨配置档复用 |
| 插件项目 | 以上再加项目 ID | 工程映射、运行与领域数据。忘记映射和删除数据是不同操作 |
| 附件 | 项目、所属资源、附件 ID | 类型、大小、校验值、到期时间和内容位置。过期仍保留必要元数据 |
| 凭据 | 系统凭据服务、连接 ID、修订 | 只保存密钥引用，断开后删除。隔离测试用模拟凭据 |

目标 `Storage` 提供命名空间、事务、只读快照、游标分页、配额与迁移锁。业务表由插件定义。宿主不读取插件表，不把数据库连接暴露给 Agent。界面只持有模型快照。查询以稳定排序键加唯一 ID 翻页，附件按需流式读取。未来改用服务端数据库时在插件内部替换仓储实现，保持资源 ID、权限和分页行为。

### 7.2 迁移与回滚

1. 检查活动写者、模式版本、空间、附件位置和兼容范围。读取比本端新的未知模式时拒绝写入。建立只读清单，记录表计数、关键 ID、抽样摘要与附件校验值。
2. 暂停新写入，等待活动任务结束或经协议交接。拿到独占写锁后使用数据库一致性备份，连同外部附件索引留存。SQLite 使用支持 WAL 的备份流程。
3. 先扩展结构，再按批复制、校验和切换。批次记录高水位，可断点续传。迁移日志含来源、目标版本、批次、校验结果和完成时间。禁止两个版本同时写同一库。
4. 开放新写入前失败可丢弃候选库并恢复旧路由。已产生新记录时须先通过反向兼容或增量回放验证。无法无损回退时保持只读并保留两份数据。删除旧字段、备份和过期附件需要独立清理策略。

### 7.3 请求与会话

连接修订变更时清除旧会话、登录合并任务与缓存。登录状态按配置档、插件、连接、目标和修订隔离。凭据从系统服务临时取用，连接页面只显示已配置状态。默认校验 HTTPS 证书，限制连接、总耗时、响应大小和重定向。日志只记来源、操作、状态、耗时与关联号，禁止记录认证头、Cookie、裸请求体及未脱敏附件。具体策略见 [禅道迁移](../../dolina-plugins/plugins/zentao/docs/ZENTAO_PLUGIN_IMPLEMENTATION.md)。

## 8. 事件、跨插件协作与任务

**事件**使用 `owner/topic/version/scope/aggregateId/seq/payload`。范围由宿主签发，载荷按版本校验。序号在同一聚合内递增。相同序号只应用一次，出现缺口时先请求补段，超出保留窗口则读取完整快照及其游标。实时进度允许合并，终态、审批和写入回执必须保留。订阅句柄释放时解绑，最后一个观察者离开后停止页面刷新，任务持久化继续。

**服务**按 `serviceId + major` 查找，选定后绑定提供方及代次。没有提供方时禁用入口，多个候选遵循用户配置，禁止未确认自动换服务。消费者与提供方分别校验权限，跨插件传 DTO 和引用，禁止互传连接、窗口、数据库句柄或用户手势。单次调用传播截止时间及调用链，遇到循环则终止。

**实例**。测试插件可以把一条脱敏失败摘要交给通用事项服务生成草稿。用户检查目标连接、项目、正文与附件，确认后由事项提供方提交。缺少授权时仅保留草稿。历史回放、自动化失败及模型回复都不能代替确认。

**长任务**通过无窗口服务运行。原生页面关闭、模型切换、MCP 连接空闲回收都不应影响任务。到点执行需要运行中的宿主调度器。退出后继续执行要求有独立持有任务的进程和用户授权。没有该能力时在退出前说明并让用户处理运行。详细状态机见 [定时任务](PLUGIN_JOBS.md)。

## 9. 错误、资源和观测

| 错误码（目标） | 发生条件 | 调用方动作 |
|---|---|---|
| `UNAVAILABLE / VERSION_MISMATCH` | 缺功能、插件停用、版本不兼容 | 保留草稿与摘要，提示启用或升级 |
| `SCOPE_CHANGED / STALE_CONTEXT` | 目录、安装代次、连接修订变化 | 作废旧响应，重建上下文并复核 |
| `DENIED / APPROVAL_REQUIRED` | 明确拒绝或无授权 | 前者停止，后者仅在交互入口申请 |
| `INVALID_INPUT / CONFLICT` | 不合法参数、同一请求不同内容、对象版本变化 | 显示字段错误或重建预览 |
| `TIMEOUT / OUTCOME_UNKNOWN` | 截止时间到、提交回执丢失 | 只读可受限重试，写入先核对 |
| `CANCELED / BUSY` | 已确认取消或资源被占用 | 前者终止，后者按任务队列策略处理 |
| `DATA_UNAVAILABLE / MIGRATION_REQUIRED` | 附件过期、迁移不兼容 | 保留可读信息，禁止破坏性降级 |

错误返回 `code/message/retryable/requestId` 和可选的安全详情。记录调用次数、延迟分位数、活跃订阅、挂起任务、进程数、缓存用量、内存和掉帧。对照组依次为无插件、已启用未打开、浏览本地报告、执行、任务结束并关页。进程内插件不能承诺崩溃隔离，按风险将外部工具、耗时任务和易失败解析移出 UI 线程或主进程。预算与方法见 [界面设计 §10](PLUGIN_UI_ARCHITECTURE.md#10-渲染性能故障与可观察性提案)。

## 10. 发布与退场

- 发布记录应注明目标平台、宿主构建、SDK 原始库摘要、插件源码修订、签发摘要、数据兼容范围与可回滚版本。签名模块和服务文件更新时一起审核。旧式静态表里的代码变动仍需更换客户端。
- 同 ABI 升级可直接切换签名快照。上一份快照存在且仍可信时，可复核授权后回退。跨 ABI 的旧快照无法直接恢复，需发行方提供匹配的版本。卸载移除活动入口和回退记录，不能作为清除业务数据或还原凭据的手段。
- 插件发布前应核对数据兼容性、交接在途操作，并对授权变化重新申请。数据回滚须另行按 §7.2 演练。应用不会自动撤销已提交的外部操作。

## 11. 首次可交付的验证顺序

| 编号 | 增量 | 通过条件 |
|---|---|---|
| N0 | 固化接口与样本 | 两类 Rust 示例可复现，旧报告、旧引用、任务和事项样本可回放 |
| N1 | 注册、生命周期、作用域、组合层 | 空组合、单插件和双插件构建。重名、依赖环、停用、切项目均无旧回调 |
| N2 | 项目、存储、授权、只读命令、路由 | 项目笔记与测试概览使用同一接口，非项目对话不带目录。未授权跨项目访问被拒 |
| N3 | 任务、工具、卡片、状态和草稿 | 三入口同一处理器，回执丢失无重复执行，终态无轮询，引用能回到指定资源 |
| N4 | Test Lab 业务迁出 | 同一库回放、双端与接口运行、27 个场景逐项验收，应用关闭后的任务可核对 |
| N5 | 禅道与第二事项来源 | 隔离连接、字段、审批、超时和写回测试通过，不产生真实外部写入 |
| N6 | 清理与发行 | 主程序独立构建，固定客户端摘要后分别安装、更新、回退和卸载签名包，核对错误签名、错误 ABI、旧引用与数据兼容 |

N0–N6 是本文的执行顺序。[集成核对](PLUGIN_INTEGRATION_REVIEW.md)记录业务验收，[独立桌面插件验收记录](DESKTOP_PLUGIN_ACCEPTANCE.md)单列 macOS arm64 发布验证。目标和测试计划都不能作为已通过证明。
