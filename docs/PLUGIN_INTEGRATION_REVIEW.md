# 本地 main 与插件改造集成核对

### 2026-12-15 Dolina 独立插件适配

主仓库、`../dolina-plugins/plugins/testlab` 和 `../dolina-plugins/plugins/zentao` 使用 `dolina-plugin.json`、`.dolina` 包和 `dolina_desktop_v1` 入口。开发时把 `Dolina` 和 `dolina-plugins` 放在同一父目录。发行时先[构建配套客户端与 SDK](../sdk/desktop/BUILD.md)，再分别运行两个插件的 `script/package-desktop.sh`。普通 Cargo 构建不包含原生插件所需的共享运行库或验签公钥。

- macOS arm64 本地签名构建。客户端校验两个包，未确认权限时拒绝安装，修改 Worker 后拒绝签名。隔离测试程序使用客户端的共享运行库同时加载两个原生模块，确认禅道会话适配器可创建、Test Lab 页面接受包中的服务声明，两个模块均拒绝不匹配的运行库实例。
- 禅道 0.9.3 使用本机模拟站点测试会话、读取、单次确认写回、回执丢失和撤权。Test Lab 0.2.6 使用临时项目、真实 Playwright 和本机测试数据验证回放、报告和调度恢复。
- 未调用模型、连接真实禅道或运行移动设备。本次未在用户配置中授权安装插件或逐页验收。下方记录只描述各自日期的构建。

**2026-12-13 独立桌面版更新**　[客户端和两个外部插件的验收记录](DESKTOP_PLUGIN_ACCEPTANCE.md)以实际安装和升级结果为准。当前 macOS arm64 客户端只带共享运行库，Test Lab 和禅道的界面与各自的服务一起签发为独立插件包。下文按日期保留早期组合构建和随包安装的结果。

### 2026-12-13 本地提交检查点

| 范围 | 已验证 | 待验证 |
| --- | --- | --- |
| P0 功能 | Test Lab 0.2.6（`79439f4`）接口和双端 6/6，按订单号回查并核对两端截图。禅道 0.9.3（`d05573e`）真实站点读取、模拟站点授权和写回 | 真实写回未在本轮执行。未切换生产数据库 |
| P1 发行 | macOS arm64 客户端和两个独立插件已签名，空配置安装、原生页面热加载、重启恢复、回环市场升级和离线回退通过 | 直接分发，暂缓远端市场和 Apple 公证。未验证带下载隔离标记的首次启动 |
| 界面 | 回放版已保留 27 个场景宽窄窗记录。签名版复验安装、工作区、禅道连接页和双端报告。审批复验使用模拟请求 | 未在签名版逐场景复验全部动画，未做整夜资源观察 |

提交前从暂存区导出三个独立源码目录，离线复验宿主 333 项、桌面 SDK 3 项、Test Lab 服务 56 项及 Rust 插件与存储 26 项、禅道 Worker 2 项及 Rust 17 项。宿主默认忽略 32 项，单独执行的专项见验收记录。以上复验没有调用模型。

2026-12-12 · 基线 `0e82a1f`，实际测试对象为该提交加本机工作区。已在工作区改造，未切换分支或提交应用改动。

**成品验收入口**　[安装、升级和回退](PLUGIN_DISTRIBUTION.md) · [Test Lab 团队共享](../../dolina-plugins/plugins/testlab/docs/TEST_LAB_MYSQL.md) · [禅道连接、授权与写回](../../dolina-plugins/plugins/zentao/docs/ZENTAO_PLUGIN_IMPLEMENTATION.md)。本节和下方按日期记录的实测优先于文末改造前的缺口清单。两个插件现有独立本地 Git 仓库，未设置远端。宿主的协议样例、冻结数据、组合测试与统一设计稿继续留在主仓库。

## 本轮实施顺序

**Test Lab 的 GPUI 页面已移入相邻 Rust 工作区。** 带 Test Lab 的发行入口使用 [服务视图接口](PLUGIN_NATIVE_SDK.md#11-给已安装的服务提供原生视图) 连接用户已安装的服务。主仓库的普通构建不链接测试页面。执行器仍用 Node 和 Playwright。旧项目默认由 Node 写库，已交接的项目由独立 Rust 进程写入，禅道由独立 Rust 适配器和 GPUI 布局提供，未链接适配器的桌面保留 Worker 路径。原生界面、运行服务、库迁移和正式发布分别验收。

| 阶段 | 现有依据 | 下一份可核验的交付 | 当前缺口 |
|---|---|---|---|
| N0 兼容基线 | [冻结清单、SQL、报告和引用](fixtures/native-baseline/README.md) | 两个项目和两种 Rust 插件可离线重放 | 样本是合成数据，未迁移真实用户库 |
| N1 注册与组合 | [无窗口 SDK](../crates/dolina_plugin_sdk/src/lib.rs)、[独立组合包](../examples/rust/desktop/src/main.rs) | 空组合、单插件、双插件构建，注册校验和视图失效测试通过 | 后台服务首次激活与同 ID 数据切换仍待实现 |
| N2 只读公共接口 | [项目、Git、快照与引用](PLUGIN_NATIVE_SDK.md#43-已实现的只读接口) 和独立插件读取器 | 已验证多仓库锁定、同次断言、截图与对比两侧的定位 | 在线一致快照已在隔离库验证。待做外部目录授权和读命令注册。视图通过服务读取报告，独立 Rust 读库路径另验 |
| N3 执行公共接口 | Worker、MCP 和[受信任的 Rust 命令](PLUGIN_NATIVE_SDK.md#14-无窗口原生命令与计划任务) | 已接通原生命令、任务、菜单、卡片、草稿、设置、状态和事项凭据。独立示例验证来源、授权和后台恢复 | 原生服务须随发行组合编译，启用前还要审核安装快照。现有进程服务按原协议运行，迁移业务执行器需逐个验证 |
| N4 Test Lab | 现有设备与报告功能、旧桌面验收 | 独立 testlab-ui 与现有服务组合。按 L4–L6 交接写者，核对 27 个场景及真实双端计划 | 独立 GPUI 插件已接入组合包，[桌面验收记录](../../dolina-plugins/plugins/testlab/docs/TEST_LAB_UI_ACCEPTANCE.md)包括 27 个场景、前台系统交互和 Appium 双端模拟器运行。隔离库已接入 Rust 写入，桌面退出后双端计划到点执行、前台接管及调度进程重启均已验证。正式库未切换 |
| N5 禅道 | Worker 1.9、模拟站点及第二来源 | 按 Z-A–Z-F 交付两个来源的互操作、凭据与写回回放 | 独立适配器与 GPUI 布局通过本机模拟站点和第二来源验证。未连接线上站点，未使用真实凭据 |
| N6 清理与发布 | 已有 CLI 和进程包校验 | L7 移除专属路径，空组合构建、版本和数据回退演练 | 四种组合、服务包解包运行、冻结报告回放和旧库保护已验证。仍有旧清单兼容分支、增量逆向迁移和发布工作 |

### 文档入口与优先级

| 需要决定的问题 | 唯一主文档 |
|---|---|
| 选择哪种插件、保留哪些安装包 | [平台](PLUGIN_PLATFORM.md) |
| 成品安装、升级、权限复核与验收 | [分发与更新](PLUGIN_DISTRIBUTION.md) |
| Node 版本选择、离线使用、下载与缓存 | [插件 Node 运行时](PLUGIN_NODE_RUNTIME.md) |
| 团队用例、代码和编排的存储、权限和离线同步 | [团队共享](../../dolina-plugins/plugins/testlab/docs/TEST_LAB_MYSQL.md) |
| Rust 源码 API、生命周期、能力与跨插件边界 | [原生 SDK](PLUGIN_NATIVE_SDK.md) |
| 旧分支如何映射到公共能力 | [宿主核对表](PLUGIN_HOST_INTERFACES.md) |
| GPUI 状态、进程组件协议、性能预算 | [界面架构](PLUGIN_UI_ARCHITECTURE.md) |
| 计划授权、任务恢复、跨入口状态 | [任务协议](PLUGIN_JOBS.md) |
| Test Lab 的业务决策与模块拆分 | [总体设计](../../dolina-plugins/plugins/testlab/docs/TEST_LAB_DESIGN.md) 与 [实施规格](../../dolina-plugins/plugins/testlab/docs/TEST_LAB_IMPLEMENTATION.md) |
| 禅道的登录、事项和写回 | [禅道实现说明](../../dolina-plugins/plugins/zentao/docs/ZENTAO_PLUGIN_IMPLEMENTATION.md) |

发生冲突时，现状以对应版本的源码、清单和可复现结果为准。未来行为按上表归口修订。早期 P、A–G、H、T、Z 编号为历史追溯依据，新增交付按 N0–N6 管理。每轮记录构建摘要、配置档、插件版本、模型方式、操作、实际结果与未覆盖范围。

### 发布门槛

1. 分别构建空组合、只带 Test Lab、只带禅道、两者并存。空组合的检出目录不包含业务仓库。另用独立进程样例验证兼容。
2. 旧库和历史消息回放、只读迁移、真实注册代次切换、撤权与回退均通过。比较记录总量、关键标识与附件摘要。旧版不得写入未知新模式。
3. 使用新构建的实际 Dolina 核对界面与交互。离线、模拟与真实模型分别记账。运行卡片无刷屏、测试回归不调用模型、定时任务不扩大授权。
4. 回滚方案记录最后兼容版本、切换前检查点和新增数据回放结果。任何结果未知的写操作均不得因切换被重复执行。

## 2026-12-13 随包插件桌面补验

在 macOS arm64 上只打开一个验收窗口，使用临时项目、配置档和本机模拟站点。未调用模型，未连接线上禅道、团队库或实体手机。首次安装时 PATH 仅放系统目录，禁用 Xcode 和 Android SDK。进入移动测试阶段后单独提供本机 SDK、Java、预编译 WDA、临时模拟器标识及离线 npm 缓存。一次提供真实 HOME 时隔离档自动发现了本机的会话索引。已移除本轮临时生成的 43 份元数据，恢复隔离 HOME 后复测，未进入或续写这些会话。

| 项目 | 桌面实测 |
|---|---|
| 全新安装 | 设置 → 插件 → 市场 → Dolina 随包插件。确认 Test Lab 本机执行权限、禅道网络及可选入口后，同一进程内即可打开两页。Test Lab 0.2.3 与禅道 0.9.2 的 42 和 3 个文件分别对比随包源，内容及执行位一致。无额外 Node 下载 |
| 升级与恢复 | 旧验收档从界面执行 Test Lab 0.2.2 → 0.2.3 → 0.2.2 → 0.2.3，禅道 0.9.1 → 0.9.2。开关和生效范围保留，Worker 存储身份及已允许入口保留。禅道本地 Worker 无菜单回退 |
| 禅道 | 回环模拟账号首次登录、普通刷新、强制会话失效后刷新，累计登录分别为 1、1、2 次。宽窗 4 条本人待办，窄窗打开任务 311 再返回。断开后无临时连接或凭据文件，没有提交写回。未验证真实站点及系统钥匙串 |
| 测试 | 通过已安装服务的 MCP 接口执行 project_init 和 appium_prepare。在工作区点「全部回归」两轮，均为 4/4。Appium 进程使用客户端内置 Node 26.15.0，结束后两组进程和监听端口均已释放。详见[双端和报告复测](../../dolina-plugins/plugins/testlab/docs/TEST_LAB_UI_ACCEPTANCE.md#2026-12-13-随包运行时和报告宽度) |

两轮运行使用相同的服务包，末次调整仅影响原生截图布局。重新打包后，挂载复制、卸载映像、深度签名、发行预检和三个 SHA-256 校验均通过。成品复开两轮报告，逐项检查第二轮截图与断点。最终本机签名 DMG 摘要为 `938d7b57297178641c0031dffecac6a1dde0b7baf3a4d6e48f3c6a97554c9d3a`。未发布或公证，未包含可选电脑控制驱动。

## 2026-12-12 宿主管理 Node 和插件分发回归

本次使用主仓库工作区与相邻插件工作区，未向远程发布。使用隔离配置、临时项目、临时密钥和本机回环模拟站点，未调用模型、未登录实际禅道、未连接团队业务库、未操作真实移动设备。测试包为 macOS arm64 本机签名构建，未附可选电脑控制驱动。Mac 锁屏期间通过宿主接口与成品命令行验收，本轮未在实际桌面点击市场，旧版截图不计入本次结果。

| 验收项 | 结果 |
|---|---|
| 双插件成品 | Test Lab 0.2.3、禅道 0.9.2、Node 26.15.0、npm 11.21.3。只读挂载，复制至含空格路径，卸载映像后通过深度签名校验、三个产物 SHA-256 和[发行预检](../../dolina-plugins/plugins/zentao/script/check-distribution.mjs)。PATH 仅含系统目录，找不到 node、npm、cargo、rustc |
| 安装和升级 | 成品 CLI 完成 Test Lab 0.2.2 → 0.2.3，上一版仍可读。故意要求 Node 99 被拒绝，当前和上一版均未改变。禅道无人确认安装被拒绝。独立 Worker 实际报告包内 Node 的绝对路径，没有新增下载缓存。用随包程序检查 MCP、36 个工具、团队配置绑定和解除 |
| 宿主与协议 | 默认测试 316 项宿主、19 项插件协议通过，宿主另有 30 项默认忽略。单独运行 11 项真实 Worker 测试。Clippy 完成，仓库仍有告警。见[Node 选择与缓存](PLUGIN_NODE_RUNTIME.md) |
| 多版本与恢复 | 真实下载官方 22.24.0 与 24.24.0，验证 npm、进程 PATH、配置档和可执行文件。两个 24 服务和沙箱 Worker 共用同一份程序，进程隔离。22 与 24 并存。不支持的升级失败后重开旧服务可用，升级和回退成功。成品命令行依次按 `24`、`>=24 <27`、`24` 启动三个 Worker，实际选中 24.24.0、随包 26.15.0、原缓存 24.24.0。首轮实测遇到一次传输中断，随后增加有时限的一次自动重试。单测模拟了中断后成功、连续两次失败和摘要不符不重试。缓存单测覆盖并发、损坏、未知目录、运行锁、停用、回退引用和回收。Linux 和 Windows 发行包仅验证提取，未在目标系统运行 |
| 双插件矩阵 | [矩阵脚本](../../dolina-plugins/plugins/zentao/script/check-runtime-matrix.sh)在官方 Node 24.24.0、26.15.0 下分别通过 Test Lab 53 项、禅道 2 项，均无跳过，含真实写入程序交接。Node 22 不满足这两个插件的声明。禅道登录复用、过期重登、断开、写回结果丢失和另一事项来源使用本机模拟站点 |
| 计划和驱动 | 用 DMG 中的 Node、Test Lab 和宿主测试入口执行真实本地 Playwright 接口任务，恢复后复用同一任务，确认 Worker 取消和范围撤销。成品内安装脚本使用隔离的离线 npm 缓存，验证 Appium 4.1.0、XCUITest 13.9.1、UiAutomator2 10.7.1、跨项目复用、启动和退出。另用模拟设备标识和真实 Playwright 并行访问两个 Appium 服务的状态接口，检查端口释放。[移动测试范围](../../dolina-plugins/plugins/testlab/docs/TEST_LAB_DEVICE.md) |
| 签名和独立更新 | [签名市场首轮](PLUGIN_MARKET_DESIGN.md#0-当前实现和复验)31 项通过，覆盖两种输入、授权、撤回、数据连续性与回退。仅测试构建有临时信任入口。另运行 [Project Lens 两项真实服务测试](../examples/rust/project-lens/README.md)，修复了不同实例版本号相同时旧动作被接受的问题。未改变现有原生 GPUI 插件的链接方式 |

**升级顺序**　使用团队共享的部署先更新团队服务及其套件校验器，再安装新客户端、更新插件。旧工程不自动改写。新工程可按需授权准备驱动。旧客户端可能拒绝新的运行时字段。公开签名市场、正式签名公证及未完成的业务功能各自按对应设计继续验收。

## 2026-12-12 成品安装与团队使用验收

发行组合由两个全新本地克隆和宿主工作区构建。Test Lab 为 `1d25ac1`，服务 0.2.2，禅道为 `600e2c4`，Worker 0.9.1。生产界面由组合入口静态注册。开发者执行构建，普通用户只拿一份 `Dolina.dmg`。安装过程不下载 Git 仓库、不调用系统 Node 或编译器，也不用编辑插件。macOS arm64 验收映像的 SHA-256 为 `85796993863271469d0653b34134aaaf154ca292ea217870bcd35b3eeb9199d1`。

| 检查 | 实际结果 |
|---|---|
| 安装和启动 | 从只读映像复制应用，校验签名后卸载映像。从独立空配置启动，PATH 只含系统目录，禁用钥匙串、Xcode、npm 联网。实际点击市场的两个安装入口并按需审核。两项均显示已安装，侧栏当场出现。测试服务进程使用包内 Node。重启后再次打开测试页及禅道连接表单 |
| 原路径升级 | 退出后以新包替换隔离目录中的客户端，在设置里检查来源、审核版本和权限。0.2.0 → 0.2.1 → 0.2.2 两次成功，禅道保持启用。升级后安装快照与封装目录逐文件一致。未更改用户当前应用或项目 |
| 真实服务路径 | 使用升级后的安装快照、随包 Node 26.14.0 与 npm 11.21.3，通过 stdio MCP 查询历史、预览和取回另一成员的版本 1。按摘要准备依赖，使用已有隔离离线缓存。计划发现返回 checkout 编排，以该预设参数调用 run_start。服务将结果自动传回独立的本地 MySQL 8.4.13，另一成员读取并核对摘要和结构化断言 |
| 实际报告 | 在升级后的 Dolina 打开运行 `6bc99f71-7647-4d95-9787-69ebd922c383`。两条模板 API 用例均通过。点击恰好满足门槛的「试算优惠」与「订单实付」，预期和实际各为 1000 分和 4000 分。业务接口为回环模拟服务，没有修改 Demo Shop |
| 升级中发现的问题 | 随包 Node 载入模板 JSON 需要导入属性。已修正并补测试。旧的非空副本缺少准备依赖的路径，已通过 project_init 的摘要参数解决。取回本身不执行代码。不同宿主配置档的团队凭据、套件和运行库按配置隔离 |
| 独立仓库回归 | 宿主 274 项通过，26 项默认忽略。Test Lab 全新克隆用 check-desktop.sh 执行 Rust 63 项及 Node 40 项，全部通过，包括另行运行的 Playwright 回放。MySQL 服务 14 项通过。check-package.sh 复验安装包、历史快照和计划恢复。禅道 Worker 和原生适配器使用隔离站点，包含凭据失效、逐次写回和切换测试 |
| 测试边界 | 本组离线安装、模拟业务接口、真实 MySQL 与 Playwright 测试未调用模型或使用线上凭据。远端测试库另见[SQL 复验记录](../../dolina-plugins/plugins/testlab/docs/TEST_LAB_MYSQL.md#6-2026-12-12-验收)。双端、27 场景、桌面切换和禅道逐次确认保留各自历史构建的记录。本次未重跑移动设备或线上禅道 |

该磁盘映像是本机签名验收版，未公证，未捆绑可选电脑控制驱动。公网插件市场、正式签名和公证、线上团队服务及真实用户数据库迁移均不在本次试装结果中。

## 2026-12-12 N3 原生命令、授权与后台恢复

[服务注册](../crates/dolina/src/extensions/native_commands.rs)将受信任的 Rust 处理器静态链接到组合程序。安装、启用、项目范围、快照指纹、服务与工具声明均须匹配。没有注册的服务继续走原传输。已注册但不匹配时拒绝调用，不会在另一个进程补发。切换进程版与原生版或变更实现修订后，需先核对在途请求，再为新实现重新授权计划。

[宿主集成测试](../crates/dolina/src/extensions/native_commands/tests.rs)使用隔离目录和无法执行工具的进程入口，核对以下行为。

| 调用场景 | 实际结果 |
|---|---|
| 对话和只读请求 | 普通调用来源为 `Agent`。有项目时按声明提供主目录和附加目录。无项目聊天不传项目，仍按聊天隔离存储。宿主只读请求和任务预设查询标为 `Host` |
| 页面任务和按钮 | 普通页面任务标为 `Host`，缺少对应项目授权或撤权后均拒绝。只有清单声明且配套界面绑定的手势标为 `Button`。工具参数不能伪造手势 |
| 外部命令 | 使用本地模拟环境文件，不发网络请求。缺失或无效的目标在审批前拒绝。审批期间目标被替换时拒绝执行。手动启用及破坏性操作逐次确认，仍核对环境文件摘要 |
| 计划与恢复 | 对话、页面和计划共用同一个 `start`。计划带 `Plan` 来源和持久请求标识。已受理但未记下句柄时先找回原任务，旧计划不能跨执行实现复用授权 |

离线验证包括无窗口 SDK 4 项、插件 API 15 项、[独立队列示例](../examples/rust/native-jobs/README.md) 3 项，均通过。宿主库测试 272 项通过，26 项按默认配置忽略，0 项失败。另按[后台恢复复现步骤](../examples/rust/native-jobs/README.md#复现后台恢复)运行 1 项真实调度进程测试，通过。进程找回已受理请求的原句柄，并对仅登记、尚未受理的时槽沿用原请求启动。第二项业务检查按预期失败，失败计数与句柄均符合断言。全程使用临时配置档，禁用钥匙串，未调用模型或启动桌面窗口。

并行回归时，事项写回草稿的锁偶发延迟释放。Unix 子进程在 `fork` 和 `exec` 之间可能短暂持有复制的文件描述符。[写回锁](../crates/dolina/src/task_sources/writeback.rs)现在在临界区结束时显式调用 `unlock`。[Unix 回归](../crates/dolina/src/task_sources/writeback/tests.rs)保留一份复制的描述符，验证原持有者释放后可立即重新加锁，关闭旧副本也不会解除新持有者的锁。此项已计入宿主库测试。

## 2026-12-12 服务配套的原生界面

[宿主适配器](../crates/dolina/src/workspace/linked_surface.rs) 只发布注册且已安装、启用、范围匹配的界面。安装身份、服务名、项目和声明匹配后，[服务代理](../crates/dolina/src/workspace/plugin_backend.rs) 提供只读调用、清单中的用户操作、运行进度和来源对话查询。独立界面提供原生 GPUI 视图、路由解码和同一次工具调用的卡片覆盖策略。旧引用仍可在唯一匹配时回跳，宿主保留调用失败和拒绝的记录。

隔离配置档，不调用模型。宿主常规库测试 234 项通过，24 项按默认配置忽略。GPUI SDK 6 项通过。单独运行的 Reader 示例没有测试报告声明，已在同一个 GPUI 测试窗口切换 1440 × 900 和 720 × 560，验证挂载、菜单初始 Enter 无动作、方向键后 Enter、导航和停用撤权。独立于报告插件的[文档预览任务](PLUGIN_NATIVE_SDK.md#12-普通服务的任务按钮与进度)通过本地模拟 stdio 服务验证。普通执行工具需要作业声明与匹配的项目授权，输入越界、未授权和撤权均不能写入。相邻工作区的 testlab-ui 开启 ui-test 后 24 项通过，独立发行组合构建成功。以下命令在两个仓库并列时执行。

```sh
export DOLINA_NO_KEYCHAIN=1
export DOLINA_DATA_DIR="$(mktemp -d /tmp/pg-linked-XXXXXXXX)"
cargo test --offline -p dolina -p dolina_gpui --lib
cargo test --offline -p dolina --lib --features ui-test -- linked_service_mount_menu_routes --ignored
cargo test --offline -p dolina --lib --features ui-test -- service_review_space_toggles_acknowledgment_once --ignored
(
  cd ../dolina-plugins/plugins/testlab
  CARGO_TARGET_DIR=../../../Dolina/target cargo test --offline -p testlab-ui --features ui-test
  CARGO_TARGET_DIR=../../../Dolina/target cargo build --offline --locked --manifest-path desktop/Cargo.toml
)
```

界面范围以[27 个场景](../../dolina-plugins/plugins/testlab/docs/TEST_LAB_IMPLEMENTATION.md#102-原型逐项对照)为准。[逐项记录](../../dolina-plugins/plugins/testlab/docs/TEST_LAB_UI_ACCEPTANCE.md)包含宽窄窗、动作、动效采样和验收边界。第一轮在离屏 NSWindow 验收，解锁后用可见的原生测试窗口复验。两轮均使用独立配置目录和隔离样本。安装和更新审核实测发现空格触发两次，移除了容器对确认框的重复按键处理。独立的确认框回归与宽窄窗口操作均已通过。

普通桌面组合另验了系统选择器、保存面板和双端报告。由 Test Lab 的 MCP 服务使用预编译应用，在模拟器上运行两条用例。普通窗口打开当次数据库，核对接口、金额和截图，导出的两张原图和原始附件一致。此验收不涉及模型续聊、重新构建业务应用、切换写库进程或后台定时触发。

### 2026-12-12 N4 定时任务和数据库交接

[双端定时回归实测](../../dolina-plugins/plugins/testlab/docs/TEST_LAB_UI_ACCEPTANCE.md#2026-12-12-后台调度与前台接管)单独记录两轮结果。测试使用隔离目录和本地预编译应用，未调用模型。19:34 在取得运行 ID 后停止并重启后台调度，19:44 在实际窗口内授权、启用、退出、重开，并从自动化历史跳入报告。每个时槽各 1 次运行、163 条事件、2 张原图。每个平台各创建一笔订单并回查成功。两个计划都已暂停。

- 宿主保存请求键、时间槽、授权与回执。前台异步取得调度锁，后台和前台使用同一份执行记录。启动前检查项目、插件和权限。任务标题随 MCP 启动请求传出，显示用的名称与计划身份分开。
- Test Lab 保存名称快照、报告和附件。Rust 在项目锁内执行预定义写入操作，Node 子进程从只读连接查询。脚本 `../dolina-plugins/plugins/testlab/script/check-desktop.sh` 在临时库验证旧报告、进程中断、重连、请求去重和保护性回退。见[存储说明](../../dolina-plugins/plugins/testlab/crates/testlab-storage/README.md)。
- N4 验收时使用源目录和专用的本机写入程序。N6 增加了包内程序和版本检查。未迁移真实用户数据或验证新写入向旧格式逆向迁移。原生 UI 仍由桌面组合包链接。

## 2026-12-12 N5 事项来源与逐次写回

[本机桌面验收图集与动效采样](../target/testlab-acceptance/n6/zentao-native/index.html)

[独立禅道模块](../../dolina-plugins/plugins/zentao/README.md)提供适配器、会话和 GPUI 布局。宿主负责通用连接、草稿、视图授权、写回确认和导航。注册和边界见 [SDK §1.3](PLUGIN_NATIVE_SDK.md#13-已审核事项来源的适配器与-gpui-布局)。

**升级行为。** 禅道 0.9.1 的连接表单只有地址、账号和密码。已安装的副本不会随工作区文件改变，需要更新并审核快照。缺少可信绑定的旧连接、切换适配器或失效的授权都需要重新连接，包括使用旧连接记录的其他来源。旧开关不会转换成永久批准。保留旧清单协议的其他来源继续执行各自的授权范围。

**实测方式。** 本机 macOS arm64，使用临时项目、独立配置目录、本机回环模拟站点和离线合成对话，禁用钥匙串，没有调用模型、改业务工程或访问线上禅道。一次只开一个验收实例。对照 Ego 中的统一原型，实际操作双插件组合包。表单、待办和引用用构建摘要前缀 `ffe8449508`，最终确认卡用 `b9405f7c66`。数据、侧栏历史和静态样例不同，未对全部像素或所有主题作一致性断言。

| 检查 | 结果 |
|---|---|
| 1440 × 900 与 950 × 760 | 新建连接、已连接设置、宽窗列表与详情、窄窗列表与返回。编号 588 同时命中 Bug 和任务，选择后回到对应来源。同一引用更新，跨类型同号各自保留。第二个事件工单来源仍有独立字段、连接范围和详情 |
| 实际窗口交互 | 确认卡用分段选择，解决方案与版本用下拉菜单。打开后直接回车没有提交，方向键可选择，Esc 可返回。另在离线 GPUI 测试中以 1360 × 850、900 × 700 两档核对卡片、分段和确认按钮边界 |
| 动效 | 采集列表悬停、打开事项、连接、窄窗、输入框来源选择、操作切换。悬停采样区域第 5 至 11 帧有渐变，选择器切换第 19 至 25 帧有连续变化。记录用于复看交互时机 |
| 逐次确认 | Bug 4812 点击先不写并重新打开后站点收到 0 次提交。确认后累计 1 次。Bug 4790 独立等待确认，模拟服务收到后丢失回执，应用显示结果待核对。切换、按回车和重启后累计仍为 2 次，未重发 |
| 会话与回放 | 独立插件 13 项单测、3 项 Worker 对照、6 项 UI 测试通过。四阶段宿主联测覆盖原生、Worker、原生重新连接，六路并发过期只刷新一次，权限拒绝、已发送附件、撤权和断开。模拟站点核对不同编号的加备注、解决和激活 |

## 2026-12-12 N6 本机服务包与兼容回归

[本机桌面验收图集与动效回放](../target/testlab-acceptance/n6/testlab-service/index.html) · [操作与采样记录](../../dolina-plugins/plugins/testlab/docs/TEST_LAB_UI_ACCEPTANCE.md#2026-12-12-通用服务按钮与接口报告)

- 宿主普通库测试 262 项通过、26 项默认忽略。另定向运行了写回丢失回执、自定义事项来源、会话生命周期、卡片切换和计划恢复。空组合、只带 Test Lab、只带禅道和双插件均可离线构建。另复制宿主必需源码到不含业务仓库的隔离目录验证了空组合构建。
- [声明式 API 1.6](PLUGIN_PLATFORM.md) 允许本机服务通过根级 `executables` 列出 `bin/` 下的已声明程序。Worker 不接受该字段。宿主归档保留程序执行位，其他资源保持普通文件。作者工具的打包、解包、热重载、权限变更、异常恢复和退出清理测试通过。测试 Worker 用已授权的私有存储标记就绪，不在沙箱外写进程号。
- [Test Lab 本机服务包](../../dolina-plugins/plugins/testlab/README.md#本地服务包) 的写入器与执行器在启动时核对协议 2、所有权代次和操作表摘要。SQLite 版本和应用标记不受支持时阻止交接和写入。只读兼容内容可查。回滚遇到新增数据会保护性停止，禁止直接恢复旧快照。
- Test Lab 离线脚本通过 63 项 Rust 和 21 项 Node 测试，含真实本机 Playwright 进程和临时用例。另用 release 写入器在 macOS arm64 打包、解包，校验执行位和二进制内容，重新运行定时接口测试。交接前手动报告不变，计划重试复用同一运行，合计两条报告。冻结样本按原会话、原计划回放，错误计划和参数冲突被拒。独立安装目录的测试工程显式提供 Playwright 依赖。
- [新版服务清单](../../dolina-plugins/plugins/testlab/packages/plugin/dolina-plugin.json)使用 `^1.6` 的通用工具和任务声明。GPUI 插件自行维护[平台和页面参数](../../dolina-plugins/plugins/testlab/crates/testlab-ui/src/test-reports.json)，并检查 18 个工具和任务契约。[受信任的按钮和共享进度](PLUGIN_NATIVE_SDK.md#12-普通服务的任务按钮与进度)需要与已审核的同一插件服务配对。新包不声明 `testReports`，宿主保留旧包兼容分支。
- 本轮未重新运行 Appium 或真实模型，双端验收见 N4。未替换生产快照、分发签名安装包或迁移用户库。原生视图更新仍需重建桌面。新增行的无损反向回放和正式分发需另验。

以下命令假设三个工作区并列、依赖已经下载，工作目录为 Dolina。

```sh
export DOLINA_NO_KEYCHAIN=1
export CARGO_TARGET_DIR="$PWD/target"
export DOLINA_DATA_DIR="$(mktemp -d /private/tmp/pg-verify-XXXXXXXX)"
touch "$DOLINA_DATA_DIR/isolated-test"
cargo test --offline --locked -p dolina --lib
cargo build --offline --locked -p dolina --bin dolina
node script/test-plugin-dev.mjs
(cd ../dolina-plugins/plugins/zentao && script/check-sources.sh)
(cd ../dolina-plugins/plugins/testlab && npm ci && npm ci --prefix team --include=dev && script/check-desktop.sh && script/check-package.sh)
cargo build --offline --locked --manifest-path ../dolina-plugins/plugins/zentao/desktop/Cargo.toml
cargo build --offline --locked --manifest-path ../dolina-plugins/plugins/zentao/tests/combined/Cargo.toml
```

## 2026-12-12 N2 第一批只读接口

以下结果使用隔离配置档、本地临时仓库、冻结的 SQL 样本及临时 Playwright 工程。没有调用模型、连接设备、写业务库或访问线上禅道。宿主单独构建不依赖相邻仓库。以下复验命令从 `Dolina` 根目录执行，要求 `dolina-plugins` 与其并列，且本机已装 Node 与相应工作区依赖。迁出后的 Python 脚本只验证 Test Lab，禅道 Worker 由禅道目录的脚本验证。下表保留迁出前的实测结果。

```sh
script/test-native-plugins.sh
python3 ../dolina-plugins/plugins/testlab/script/test-plugin-compat.py ../dolina-plugins/plugins/testlab/packages/plugin
(cd ../dolina-plugins/plugins/zentao && script/check-worker.sh)
export CARGO_TARGET_DIR="$PWD/target" DOLINA_NO_KEYCHAIN=1
export DOLINA_DATA_DIR="$(mktemp -d /tmp/pg-native-XXXXXX)"
cargo test --offline --locked --manifest-path ../dolina-plugins/plugins/testlab/Cargo.toml
cargo test --offline --locked --manifest-path ../dolina-plugins/plugins/testlab/tests/native-host/Cargo.toml
cargo test --offline --locked --manifest-path ../dolina-plugins/plugins/testlab/tests/native-host/Cargo.toml --test playwright -- --ignored
env -i PATH="$PATH" HOME="$DOLINA_DATA_DIR" TMPDIR="$DOLINA_DATA_DIR" GIT_CONFIG_NOSYSTEM=1 npm_config_offline=true npm --prefix ../dolina-plugins/plugins/testlab test
```

| 核验对象 | 本轮结果 |
|---|---|
| 组合与生命周期 | 宿主 243、进程 API 13、无窗口 SDK 2，共 258 项常规测试通过。默认忽略 28 项。独立运行 Rust 进程页和双原生插件 GPUI 两项。GPUI 测试窗口按 1440 × 900、720 × 560 切换，页面读到两个仓库及各自分支。插件停用、重新启用和项目目录变化后旧视图失效 |
| 权限与目录 | 无项目不回退工作目录。临时 Git 测试覆盖分支和标签同名、非仓库、子模块、目录链接改向、同一路径换项目、跨配置档与跨插件。另一个进程关闭或重新启用插件后，旧 Git 请求和进行中的快照读取失效 |
| 兼容回放 | 重放两个冻结的旧报告。旧进程路径另跑三个宿主专项测试，覆盖计划恢复、模拟禅道会话和第二个事项来源。禅道 Worker 两项本地测试通过 |
| Test Lab 独立库 | 12 项测试通过。按旧列表最近 100 条计算分页和筛选，趋势取其中最近 14 次完成记录。用例重试覆盖前次结果。截图只取同一尝试的当前步骤或最近带图祖先，区分清理、到期和无图 |
| 宿主与业务库联测 | 3 项通过。两个独立项目分别回放，另将两次运行放进一个合成项目测试旧引用和对比。交换顺序后，900 分与已清理截图、1000 分与保留的 68 字节 PNG 始终归属原运行。缺失尝试不回退。多仓库用例中仅 iOS 有标签，Android 拒绝缺少的标签，显式选 HEAD 后分别锁定完整提交 |
| 运行器与旧服务 | 旧 Test Lab 的 6 项 Node 测试通过。另显式执行 1 项原生兼容测试。现场用 Playwright 执行临时用例，首次失败后重试通过。旧服务仍开着 WAL 数据库时使用 SQLite 备份接口生成临时副本，Rust 从中读取到 1 条不稳定用例、两次独立断言和各自的附件 ID。图片为 1 像素样本，未抓取真实屏幕 |
| 接口示例 | 从 [SDK §4.3](PLUGIN_NATIVE_SDK.md#43-已实现的只读接口) 提取按目录查询提交的示例，在独立临时 crate 中离线编译通过。Test Lab 两个 Rust 库的 Clippy 检查通过 |

这里验证的是 Rust 的读取路径。GPUI 测试窗口使用通用插件示例，不能计为 Test Lab 的实际桌面场景验收。服务视图的后续接线见上节。从在用库生成只读副本的回放结果见 N4。旧 Node 服务原有的多仓库版本回退行为尚未切换。

## 2026-12-12 N0 与 N1 复跑

本轮未调用模型。以下按迁出后的目录列出复验命令，从 Dolina 根目录执行。各脚本使用隔离的临时数据目录，禁用系统钥匙串。下表保留当时的结果。

```sh
script/test-native-plugins.sh
python3 ../dolina-plugins/plugins/testlab/script/test-plugin-compat.py ../dolina-plugins/plugins/testlab/packages/plugin
(cd ../dolina-plugins/plugins/zentao && script/check-worker.sh)
```

| 核验对象 | 实测结果 |
|---|---|
| 依赖和组合 | 临时工作区仅复制根 Cargo 文件、crates 和 docs/schemas。移除全部 examples 后普通宿主构建成功。发行示例分别链接一个与两个原生插件，校验依赖图中 GPUI 和 SDK 来源唯一。无窗口 SDK 只依赖 semver |
| 常规测试 | 宿主 228、进程 API 13、无窗口 SDK 2，共 243 项通过。默认跳过 28 项，下列 4 项单独运行。另有 1 项仅在 ui-test 开启时编译的 GPUI 测试 |
| 原生页面 | GPUI 测试窗口在 1440 × 900 和 720 × 560 验证鼠标、Enter、空格以及初始焦点。两个插件复用同一页面 ID。关闭目录插件后仍可打开概况插件，重新启用时旧目标和旧回调失效，改动附加目录后当前视图令牌失效 |
| 独立 Rust 进程 | 编译并校验 project-lens，隔离安装后验证项目范围、页面修订和撤销 |
| Test Lab | 旧服务回放两个独立 SQLite 样本，重复请求找回原运行，冲突参数被拒。宿主解析引用、金额断言、父步骤截图和已清理状态。另用临时 Playwright 用例和示例 Worker 验证计划草稿默认停用、恢复同一任务句柄、取消及版本摘要失效 |
| 事项来源 | 禅道 Worker 两项 Node 测试及宿主的会话复用、过期重登测试通过。第二来源模拟写回、断开通过。只连接本机模拟站，未请求线上禅道 |

以上不包含真实桌面验收、iOS 或 Android 设备运行、真实模型、真实业务写回或业务数据库切换。测试构建有已有未使用代码及 macOS 调试链接器展开表警告。

## Rust 插件接入复核

2026-12-12，本机工作区，离线隔离测试，未调用模型。

- [可信原生页面](../examples/rust/native-project/README.md) 直接使用 GPUI。已在 Dolina 的 GPUI 测试窗口从侧栏打开页面，确认没有创建进程页面后端。初始 Enter 不触发操作。1440 × 900 点击展开后，切到 720 × 560 保留展开，Enter 收起，空格展开。关闭插件移除入口，重新启用后创建新视图。移除项目附加目录后旧页失效。
- [Rust 进程页面](../examples/rust/project-lens/README.md) 已用宿主工具校验、打包、解包，检查可执行权限。在临时目录安装后发起打开和折叠请求，核验项目范围、隐藏动作、旧版本事件与停用后的拒绝处理。
- Mac 锁屏，未在真实桌面窗口验收这一轮的原生示例。以上结果不涵盖 Test Lab 和禅道的原生迁移或双端回归。

### 2026-12-12 文档契约复查

本次只改文档，使用本机离线检查，未调用模型或真实服务。

- 将 [SDK §1 的 Rust 示例](PLUGIN_NATIVE_SDK.md#1-今天能写的插件) 提取到独立临时 crate，使用工作区锁定的依赖与本地 `dolina_gpui` 执行 `cargo check --offline`，编译通过。设计伪代码不参与编译。
- 从 [统一原型](../design/dolina-prototype.html) 的 `TL_SCENES` 读取键和顺序，与 [实施规格 §10.2](../../dolina-plugins/plugins/testlab/docs/TEST_LAB_IMPLEMENTATION.md#102-原型逐项对照) 逐项对照，共 27 个入口。此检查只验证清单覆盖。
- 与本机相邻的 `dolina-plugins/plugins/testlab/packages/plugin/dolina-plugin.json` 0.1.0 对照，核对 28 项工具分类及 `contributes.jobs` 任务示例。后续更改插件版本需重做对照。

本次未复测应用窗口、模拟器或真实站点，未运行数据库迁移。下节起为之前的工作区记录。

## 可复现性

本机无远端。最新提交只有一个父提交 `694bf55`，没有待解决的 Git 冲突。核对时已有 50 个被修改的跟踪文件，其中 45 个在最新提交中也发生过变更。这个数字说明两批工作涉及大量相同文件，不能据此认定发生覆盖。

| 接口 | 仅取本地 main 提交 | 加上当前工作区 |
|---|---|---|
| 声明式插件 | 宿主 API 1.3 | 1.5，保留 1.4 的报告、工具、上下文和环境声明，增加进程页面入口 |
| Worker 事项来源 | 禅道示例 0.7.0、API ^1.7 | 新版示例使用 ^1.9，支持自定义字段、操作与连接会话 |
| 定时运行 | 只读 Agent 执行，Worker 可提供触发器与完成回调 | 已接入[直接执行插件任务](PLUGIN_JOBS.md)的本地实现，验收范围见下文 |

[事项协议](../crates/dolina_plugin_api/src/task_spec.rs)、[现有服务视图入口](../crates/dolina/src/workspace/linked_surface.rs)及相关模块在核对时属于未跟踪文件。单独取修改过的已跟踪文件会漏掉模块。Test Lab 包在相邻目录，须独立保留版本和内容摘要。交付前应在干净目录用明确文件清单构建、安装两个插件并验证升级和旧数据读取。此次没有验证干净副本。

## 结构调整建议

以下四项记录进程插件阶段的调整，原生交付按页首 N0–N6 执行。

| 顺序 | 改哪里 | 通过标准 |
|---|---|---|
| 1 | 对齐安装器、[CLI](../crates/dolina/src/plugins/worker.rs)、清单和 SDK。按 execution 选择现有解析器，统一输出安装身份、版本、能力和权限信息 | Worker 与声明式包均可独立校验、打包、解包和复验。保留各自的权限限制。新 Worker 支持不自动等于市场已放行 |
| 2 | 统一调用来源、项目和权限校验。将 [Broker](../crates/dolina/src/extensions/bridge.rs) 的页面专用限制做成通用入口限制，保留用户点击、对话、计划各自的授权边界 | 两个不同项目运行同一插件，主目录与额外 Git 目录互不串用。计划不能调用只允许点击的动作 |
| 3 | 把[底栏](../../dolina-plugins/plugins/testlab/crates/testlab-ui/src/status.rs)、[运行卡](../../dolina-plugins/plugins/testlab/crates/testlab-ui/src/run_card.rs)和计划历史接到同一个运行状态源 | 同时安装 Test Lab 与项目检查，按项目、安装身份、任务和运行 ID 区分。第二个插件也能显示。活动任务增量更新，多个界面共享订阅，终态停止，详情按需读取 |
| 4 | 迁移期间维护旧报告及事项兼容读取，原生业务页面移到插件 | 旧报告仍能定位，新增来源无须使用已有业务的专属字段 |

[市场签名与审核](PLUGIN_MARKET_DESIGN.md)可独立推进。首批 Worker ^1.7 试点不覆盖禅道 ^1.9 和携带本地可执行服务的 Test Lab。保留 Worker 沙箱和本地 MCP 服务各自的执行边界。

## 四项改造进展

| 项目 | 本轮已有代码与证据 | 尚需验证或继续改造 |
|---|---|---|
| 1 分发 | 14 个本地插件包经过 CLI 校验、打包、解包和复验，文件摘要一致。包括外部 Test Lab 和禅道 | 干净副本、升级回滚和市场签名另验 |
| 2 调用入口 | 用户点击、只读、对话、计划有不同校验。隔离安装 Worker 和 Test Lab 后验证项目范围、无权限草稿、找回回执、取消和摘要变化 | 真实模型多轮草稿、两项目同时撤权、全部写操作与升级期间的授权变化 |
| 3 状态 | 底栏支持多个声明运行列表的提供方。运行卡可读轻量进度，计划可发布进度到带项目和安装身份的共享缓存 | 底栏列表发现与报告详情仍有独立读取，统一订阅、终态清理与桌面性能验收待完成 |
| 4 业务解耦 | 支持 `semantic`、`logicalCaseId`、`fileName` 和自定义事项标签，保留旧格式回退 | 当前仍有宿主模板。按[插件自定义界面设计](PLUGIN_UI_ARCHITECTURE.md)将业务布局迁入插件 |

### 本次增量验证

- 无模型。默认 Rust 测试宿主 225 项、协议 12 项通过，默认忽略 27 项。另单独运行 `installed_job_providers_recover_and_respect_scope` 通过，实际使用本机 Node、示例 Worker 和本地 Playwright 用例。通过宿主内部方法验证草稿，未使用真实 Agent 发起。
- 无模型。Test Lab 的 Node 测试 6 项、禅道模拟测试 2 项通过。队列示例的 CLI 页面树在切换前后分别只允许 `rules` 和 `inbox`，初始页的重复选中操作被拒绝。
- 无模型。在隔离数据目录启动独立调度进程，加载一条已授权且允许后台执行的示例计划。到点后记录一条完成结果，接收前台接管信号后退出。该测试手工构造隔离计划文件。后续 N4 已在桌面窗口验证授权、退出和接管。
- 无模型。单独运行 `real_worker_native_page_switch_retry_and_revocation` 通过，使用真实 Node Worker 和 GPUI 测试窗口，覆盖既有页面切换、重试和撤权。没有验证新增的值班队列页在实际桌面上的像素与动效。
- 本轮没有重新验收 27 个桌面场景、双端真机、真实禅道写入或完整热更新流程。

## 改造前验证

- 离线运行 `cargo test --locked --offline -p dolina -p dolina_plugin_api`，宿主 225 项通过，协议 11 项通过。默认忽略 26 项。
- 额外执行上述忽略项中的 13 项，全部通过。11 项使用真实 Node Worker，覆盖安装更新、项目范围、撤权、卡片、扩展点、故障隔离等。2 项为独立临时数据目录中的事项来源测试，使用本机模拟禅道服务及示例插件，覆盖连接复用、过期重登、断开和自定义写回。使用模拟凭据，未连接真实禅道。
- Test Lab 的 `npm test` 通过 6 项，含真实 Playwright 本地测试、队列取消、版本锁定及多 Git 目录选择。禅道 Node 测试 2 项通过。
- 共 257 项通过，另有 13 项 Rust 测试本轮未执行。未调用真实模型、未做原生窗口及 iOS 和 Android 双端回归。离线结果不能证明这些链路已经通过。
