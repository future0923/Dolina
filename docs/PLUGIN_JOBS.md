# Dolina 定时运行插件任务

2026-12-12 · 目标方案与本地实现记录。第一批用 Test Lab 和一个无设备依赖的 Worker 示例验证。

**本地实现边界**。计划通过可选 `Plan.job` 选择执行分支。计划授权、仅运行一次、草稿和本地后台执行已接入工作区代码。Worker、本机 stdio 服务和发行方静态链接的 Rust 服务共用 `jobs.*` 语义。对话仅能按可见的预设创建待确认草稿。失败诊断默认关闭，当前只提供分组计数，后台模式不调用模型。终态报告引用暂按与运行句柄相同的 ID 处理。后文的完整设计包括未交付能力，具体进度见[集成核对](PLUGIN_INTEGRATION_REVIEW.md)和[页面架构](PLUGIN_UI_ARCHITECTURE.md)。

关于无会话、失联或需要额外协助的任务，见[通用任务协助提案](PLUGIN_TASK_ASSISTANCE.md)。现有后台插件计划继续按无模型路径执行。

## 1. 用户怎么用

在「自动化」新建「夜间回归」，选择项目、每天 22:00、执行「Test Lab · 运行测试」。按插件提供的选项选择测试集、环境、平台和源码版本。保存时展示实际目录、会执行的代码与设备范围，单独确认允许这个计划无人值守运行。也可以先点「立即运行」试跑一次，单次同意不产生定时授权。

从对话说「以后工作日晚上十点跑这套回归」时，Agent 可以生成同一份计划草稿，继承发起对话的项目和本次测试参数。用户确认后才启用。到点执行已经写好的测试代码，可以在没有登录任何模型的情况下运行。历史记录显示各端结果，点进同一次报告看断言和截图。失败诊断单独开关，默认关。

## 2. 改造前的边界

- [自动化执行器](../crates/dolina/src/automation.rs) 的 Plan 必填 agent 和 prompt。execute 隔离运行只读 Pi 或 Codex。Pi 禁用 MCP，Codex 遇到 mcpToolCall 会中止。普通对话的插件权限不会带入定时运行。
- [工作区调度](../crates/dolina/src/workspace/automation.rs) 已有到点检查、跨窗口独占、防重入和运行记录。start_automation 必须创建对话，finish_automation 以对话为索引，重启把所有未结束记录标为失败。
- [Worker 扩展点](../crates/dolina/src/plugins/worker_points.rs) 已有 automationTriggers 决定何时触发、automationActions 接收完成后的结果。保留现有语义和权限。把测试放在完成回调里会先启动 Agent，测试失败也无法决定原计划的结果。
- Test Lab 当前使用声明式清单和本地 MCP 服务，已提供启动、状态、取消、报告和请求去重。原型中出现「夜间回归」只说明有展示设计。

## 3. 宿主如何调度

```mermaid
flowchart LR
    A["定时 / 手动 / 插件触发"] --> P["宿主计划与项目校验"]
    P --> R["原有只读 Agent"]
    P --> G["插件任务授权"]
    C["普通对话工具 / 插件页面"] --> I["本次工具或界面授权"]
    I --> J
    G --> J["通用任务执行器"]
    J --> N["静态链接的 Rust 提供方"]
    J --> M["插件本地服务"]
    J --> W["Worker"]
    J --> H["结果与报告引用"]
    R --> H
    H --> F["计划记录、通知、可选后续动作"]
```

1. **触发**。沿用时间规则和插件触发器。触发器只能报告命中和备注，不能覆盖项目、参数、权限或指定另一个工具。交互入口复用同一任务执行器，只有计划来源写自动化历史和执行计划回调。
2. **执行**。当前 `Plan.job` 有值时走插件任务，缺省时读取原只读 Agent 计划。目标用互斥的执行类型封装两种分支。反序列化遇到未知提供方或版本时暂停，不能变成提示词执行。不开对话也能执行已授权的测试计划。
3. **完成**。按宿主运行 ID 落盘，再发送通知。任务结果决定计划成败，诊断和通知分别记状态，失败不重跑主任务。已有 Worker 完成回调仍按原协议处理旧计划。新任务只交付经授权的简短摘要，详细报告按引用另行鉴权。

## 4. 插件接口

`contributes.jobs` 用于声明任务、输入版本和提供方。下面是当前 Test Lab 的任务声明节选，省略了工具授权及服务声明，单独保存不能安装。§4.1 说明同样的本地服务声明怎样接入 Rust 处理器。

```json
{
  "contributes": {
    "jobs": [{
      "id": "run",
      "title": "运行测试",
      "version": 1,
      "schedule": true,
      "provider": { "kind": "mcp", "server": "testlab", "execute": "run_start" },
      "input": {
        "type": "object",
        "required": ["projects", "environment"],
        "properties": {
          "projects": { "type": "array", "items": { "type": "string" }, "minItems": 1 },
          "environment": { "type": "string" },
          "select": { "type": "object", "properties": { "grep": { "type": "string" } }, "additionalProperties": false },
          "source": { "type": "object", "required": ["app", "revision"], "properties": { "app": { "type": "string" }, "revision": { "type": "string" } }, "additionalProperties": false }
        },
        "additionalProperties": false
      }
    }]
  }
}
```

宿主只注册已启用、兼容且明确允许定时的任务。服务须属于声明插件。Worker 使用同一语义，通过 SDK 注册处理器。每次调用短时返回，长任务由提供方维护。无法恢复的提供方首版不开放无人值守长任务。原始 MCP 工具、脚本和命令行均不作为计划编辑器的任意输入。

| 任务协议 | 宿主与插件的约定 | Test Lab 插件内部复用 |
|---|---|---|
| jobs.describe | 只读返回该项目的选项、可用性和待解决的冲突 | 读取测试工程、各平台仓库和设备范围 |
| jobs.start | 提交 requestId、输入、宿主签发的来源与范围，立即返回 handle 和状态 | run_start，handle 对应 runId |
| jobs.lookup | 按 requestId 找回已提交任务，区分未找到和暂时不可用 | 补充按请求查找，复用 runs 的 request 唯一键 |
| jobs.status | 按 handle 和游标增量读取进度与终态，可限时等待 | run_status 的 afterSeq、waitMs |
| jobs.cancel | 幂等请求停止，返回当前状态 | run_cancel，确认清理和设备释放 |
| jobs.result | 获取终态摘要、分项和可打开的引用 | 从 run_report 提取摘要，报告详情与附件按需加载 |

以上是逻辑操作。MCP 服务通过固定的任务适配接口路由，Worker 通过 SDK 分派。Test Lab 在插件侧把原有方法转成协议回执，其他插件无须实现测试报告。宿主只识别通用状态、分项、进度和经过校验的引用，不解析 Playwright 事件。对话和测试页现有入口继续可用，接入同一套请求去重和进度订阅，避免每个入口独立刷新整份报告。

### 4.1 原生任务适配

[清单协议](../crates/dolina_plugin_api/src/jobs.rs)支持 `Worker` 和 `Mcp { server, execute }`。Rust 服务使用 `kind: "mcp"`，在组合程序入口静态登记 `commands::Registration`。给 `provider.execute` 对应的命令填 `Handler::Job(&PROVIDER)`，声明 `Category::Execute`，并使输入 schema 与 `jobs[].input` 完全一致。任务需声明 `schedule: true` 才可列入自动化预设。注册与身份校验见[无窗口 SDK](PLUGIN_NATIVE_SDK.md#14-无窗口原生命令与计划任务)，可运行代码见[离线队列](../examples/rust/native-jobs/src/lib.rs)。

[`JobProvider`](../crates/dolina_plugin_sdk/src/commands.rs) 的方法同步返回。宿主在工作线程调用，提供方可以并发服务不同项目。长任务先可靠记录受理结果，再迅速返回句柄。服务自行持久化后续执行与进度，后台线程不要访问 GPUI。

```rust
pub trait JobProvider: Send + Sync {
    fn describe(&self, ctx: &Context) -> Result<Offer, String>;
    fn start(&self, ctx: &Context, request: Start) -> Result<Receipt, String>;
    fn lookup(&self, ctx: &Context, cursor: Cursor) -> Result<Receipt, String>;
    fn status(&self, ctx: &Context, cursor: Cursor) -> Result<Receipt, String>;
    fn cancel(&self, ctx: &Context, cursor: Cursor) -> Result<Receipt, String>;
    fn result(&self, ctx: &Context, cursor: Cursor) -> Result<Receipt, String>;
}
```

| 调用 | 提供方应处理的内容 |
|---|---|
| `describe` | 宿主用 `Origin::Host` 查询。返回 `Offer { scope, presets }`，`scope` 是随有效执行范围变化的非空标识，`Preset { title, input }` 限定可选配置。预设输入必须满足任务 schema |
| `start` | 普通工具调用与用户按钮传 `Start { input, scope: None }`。调度器启动传已批准的 `Some(scope)`，且 `ctx.origin` 为 `Plan { id, title }`。使用 `ctx.request_id` 去重，复核范围和参数。新请求返回 `Receipt::new(state, handle)`，重复请求返回原回执 |
| `lookup` | 未记录句柄时，按项目、计划和原请求键找回已受理的任务。只有确定从未受理时才能返回 `Receipt::missing()`。存储损坏、超时或结果不明时返回 `Err` |
| `status`、`cancel` | `Cursor { handle, cursor }` 带已知句柄与最近的游标。先验证归属，再查进度或幂等请求取消。已经结束的任务返回原终态 |
| `result` | 调度器观察到终态后读取最终回执，状态和句柄必须与之前一致。可返回 `summary`、`report` 和 `counts: Vec<Counts>`。每组计数含 `passed`、`failed`、`skipped`。当前历史仅保留与句柄相同的报告 ID |

`Receipt::into_value()` 输出既有协议的 JSON。进行中状态为 `queued`、`building`、`running`、`cancelling`，终态为 `passed`、`failed`、`cancelled`、`interrupted`、`error`。`missing` 仅用于 `lookup`，不得带句柄或进度。普通回执的句柄须非空且稳定。返回 `progress` 时，`progress.run.runId` 必须等于句柄，`progress.run.state` 必须等于本次状态。游标只能前进或保持不变。若不更新进度，`cursor: 0` 且 `progress: None` 会省略游标，避免取消或终态回执覆盖已保存的游标。

**执行实现也属于计划授权范围**

[`Binding`](../crates/dolina/src/extensions/jobs.rs)保存安装快照路径及内容摘要、任务定义、项目目录、输入、范围和授权。静态链接的服务还记录 `native_revision`，其值来自 `Registration.revision`。`Execution` 记录本次计划、请求、句柄、取消意图和游标。调度器在描述、启动、查询、取消和取结果前核对绑定。

| 保存计划时 | 此次启动或恢复时 | 处理 |
|---|---|---|
| 未登记原生实现的本机服务 | 仍未登记 | 按既有 stdio 任务协议调用 |
| 已登记的 Rust 服务 | 同一实现修订，安装包和授权仍匹配 | 通过宿主调用 Rust 提供方 |
| stdio 服务 | 换成注册了对应命令的程序 | 暂停，重新选择预设并授权 |
| Rust 服务 | 注册被移除、实现修订变化或快照不匹配 | 暂停，不把旧请求交给进程或新实现 |

已登记的服务若出现重复注册、指纹不匹配或命令契约变更，宿主拒绝分派。升级前应先核对在途任务，尤其要确认原提供方是否已经受理写操作。未注册服务仍按原协议运行，Worker 走独立的 Worker 分派路径。

### 4.2 示例与恢复规则

同一项目的夜间测试绑定 `testlab.mobile/run@1`。预设必须来自 `describe`，例如 `{"projects":["ios","android","api"],"environment":"local"}`。到点先登记并持久化计划和时间槽对应的请求，再重新读取 `describe` 核对范围及输入，复查计划和权限后调用 `start`。主动重跑会获得新请求 ID。两个独立意图不能因参数相同被合并。

| 故障注入点 | 恢复动作 | 必须观察到的结果 |
|---|---|---|
| 同一时间槽两个窗口同时唤醒 | 持久层对计划和时间槽原子认领 | 一个请求，另一个读已有记录 |
| 提交后未收到回执 | 原请求键 `lookup`，已受理则补句柄 | 设备只分配一次，未知不再提交 |
| 已确认未受理 | 重验授权、时限和取消标志，在仍允许执行时沿用原请求键 | 不产生第二个逻辑请求 |
| 取消早于句柄 | 先写取消意图，再找回已有执行并停止 | 不再发 start，归还租约后确认取消 |
| 完成和取消同时到达 | 已持久化的执行终态优先，单独记录迟到取消 | 不覆盖成功，不重复运行完成动作 |
| 主程序重启或插件更新 | 读旧绑定，兼容且获授权才接续查询 | 不用新输入覆写旧运行 |
| 授权撤回 | 阻止新执行，按已有清理能力收尾 | 无确认则标待核对，不自动恢复任务 |
| 结果可读但附件过期 | 保留摘要和断言，只标记具体附件 | 不重跑，不伪造缺失证据 |

原生视图可声明 `Contribution.progress`，将任务命令与只读进度工具配对。调度器和页面通过 [`FeedKey`](../crates/dolina/src/extensions/jobs.rs)共享该任务的进度快照。缓存按配置档、项目、插件、安装快照、服务、任务、句柄和授权代次区分。只有运行身份和状态一致、游标未倒退的进度才参与更新。未配对的进度工具独立缓存。底栏发现、计划状态及报告读取尚未全部合并。

## 5. 无人值守的边界

- 宿主保存独立授权，绑定插件安装身份与内容、任务版本、计划、项目根及额外目录、参数和允许的操作。每次启动前重验。安装同意、市场签名、普通工具授权和单次点击均不能代替计划授权。禁止伪造 userGesture 或原对话身份。服务收到宿主生成的计划来源与项目上下文，普通对话才带来源对话 ID。
- 多 Git 项目按平台固定仓库映射，明确选择固定提交或跟随指定分支。跟随分支要明确同意会执行后续版本，每次启动解析并记录各仓库实际提交。同一次重连沿用已解析版本。未绑定、歧义、分支消失、目录变更时阻止启动，禁止改用其他仓库的 HEAD。测试代码也要记录版本，本地修改未获授权时停止。
- 默认只开放事先批准的测试环境和设备。安装依赖、重置设备、发布和禅道写入不随回归获批。测试和构建脚本会在本机执行，授权限制宿主代调范围，本地服务仍有本地代码的风险。插件升级、权限扩大、改项目或改输入后暂停并重新确认。密钥只存凭据引用。
- 失败诊断可由宿主按单独授权开新会话，只提供脱敏摘要及限定到这次运行的只读证据。不得无提示扩大原有只读 Agent 权限。禅道只生成草稿，用户确认后才写入。

## 6. 可靠性与存储

- 宿主在分发前持久化运行 ID、计划版本、到点时间、requestId、参数快照和授权引用。定时按计划和时间槽去重，手动每次生成新 ID。插件保留请求去重记录，相同 ID 不同输入拒绝。保存 handle、游标、终态摘要和报告引用。完整步骤、截图和日志由插件管理。存储通过独立接口读写，首版沿用宿主 Journal 和插件 SQLite。
- 准备中 → 排队 → 运行中 → 成功或失败。停止先进入取消中，收到确认才标已取消。失联标待核对，继续占用防重入名额。重启先按 handle 接续，没有回执先 lookup。状态不明时禁止盲目重发。已撤权时禁止重新启动插件，保留未核实记录。超时进入取消流程。跳过、权限阻止、测试失败和基础环境失败分开记录。
- 同一计划运行中再次到点记跳过，设备冲突由插件排队并限制等待时间。每次运行共享一条增量订阅，合并界面更新，断线按游标恢复。终态落盘之后不再轮询。附件过期仍保留摘要。
- MCP 的 jobs.start 可携带 `planTitle`。提供方可把它作为报告的显示名称，归属仍由计划标识和请求键判断。Test Lab 保存首次启动时的名称，旧记录缺少名称时显示计划编号。

### 6.1 前台退出与后台恢复

1. [前台调度器](../crates/dolina/src/automation.rs)检查已授权的后台计划和仍需跟踪的后台运行。有符合条件的工作时，用当前程序的 `--automation-runner` 模式启动无窗口进程。组合程序须在进入这个模式之前注册与桌面一致的命令。进程间只共享持久化数据，插件的内存对象会重新创建。
2. 后台接手同一配置档的独占调度锁，加载 `automations.json`。新到点的计划须已启用，项目与任务绑定一致，已勾选后台运行并获授权。当前后台调度不触发插件自定义时间规则，也不接带完成回调的计划。电脑须保持清醒，关机或长时间休眠错过的时间槽不会排队补跑。
3. 已持久化的运行若有句柄，按原游标调用 `status`，有取消意图则调用 `cancel`。没有句柄时先执行 `lookup`。若已受理，保存原句柄并接续查询或核对终态。只有提供方明确返回 `missing`、没有取消意图、请求来自定时时间槽且距登记不超过 `LATE_MS`（当前为 10 秒），才允许重验授权、范围和参数后用原键补发。手动任务不自动补发。连接中断、回执损坏和调用超时均不能当作 `missing`。
4. 桌面重新打开时异步请求交接。后台保存检查位置，释放锁后前台再读取记录。仅允许前台运行的计划不会补跑退出期间的时间槽。

可按[离线队列的后台恢复步骤](../examples/rust/native-jobs/README.md#复现后台恢复)分别复现已受理但句柄尚未写入日志，以及仅登记、尚未提交的情况。普通工具调用不进入这个计划恢复流程。

## 7. 实施与验收顺序

N3 的提供方与恢复测试见[原生命令集成测试](../crates/dolina/src/extensions/native_commands/tests.rs)、[绑定修订测试](../crates/dolina/src/extensions/jobs/binding_tests.rs)和[独立组合程序的恢复测试](../examples/rust/native-jobs/desktop/tests/recovery.rs)。N4 使用 Test Lab 验证设备、接口和流程。

| 顺序 | 改动 | 验收 |
|---|---|---|
| 1 | 插件注册表、两类清单、SDK、校验工具和通用任务执行器 | 离线用无测试语义的 Worker 示例和 MCP 示例走相同协议，拒绝未声明任务及越权参数 |
| 2 | automation.rs、workspace/automation.rs 按 target 分派，拆出与对话无关的运行记录、授权和恢复 | 离线回放旧计划，模拟并发到点、睡眠、回执丢失、重启、取消、撤权、更新。确认只执行一次 |
| 3 | 外部 Test Lab 插件接任务适配器、来源和多仓版本回执 | 关闭模型服务，实际到点跑接口、双端 UI 和流程测试。核对无模型调用、报告、提交号、截图与取消后的设备释放 |
| 4 | 统一原型补计划编辑、授权、历史和报告跳转，Ego 审核后实现 | 在一个隔离的 Dolina 窗口走宽窄布局、键盘、焦点、动效和失败路径。对话生成草稿、可选失败诊断单独用真实模型验收 |

以上为完整验收条件。已通过[本机双端定时回归](../../dolina-plugins/plugins/testlab/docs/TEST_LAB_UI_ACCEPTANCE.md#2026-12-12-后台调度与前台接管)。测试通过本地工具创建未授权的计划草稿，再由桌面窗口授权。真实模型提议、失败诊断和定时构建指定版本仍须分开验收。市场分发可独立推进，本地任务能力不依赖市场先上线。
