# Dolina 架构：多智能体

Dolina 是一个桌面控制台：在同一个界面里驱动多种编程 Agent（pi、Codex、Claude Code，以及说 ACP 的 OpenCode、Gemini CLI、Kimi Code 等），管理它们的会话、审批、改动和并发。

这份文档定下目标架构和落地顺序。界面另见[统一原型](../design/dolina-prototype.html)和[页面索引](../design/README.md)，按 AGENTS.md 的流程先审后做。

后续开发从[功能总清单与实施顺序](DELIVERY_PLAN.md)进入。详细方案见[代码变更与独立工作区](WORKSPACE_CHANGES.md)、[桌面协作与恢复](multi-agent/desktop-collaboration.md)和[工作区验收矩阵](WORKSPACE_ROADMAP.md)。

**技术栈不变：** 应用全部用 Rust 实现，界面用 GPUI（`gpui-kit`）。Agent 运行层也是 Rust crate。统一原型（HTML）只用来设计和审核界面，不是实现。唯一的非 Rust 部分是加载进 pi 的扩展（pi 只接受 TypeScript 扩展），现在就是这样。

设计参考了 [Antumi](https://github.com/flyhero/antumi) 的 core 架构（注册表、无 IO 的协议驱动、按阶段记日志、权限模式按语义统一），按 Dolina 的规模做了取舍，见文末「不照搬的部分」。

## 1. 原则

- **界面只认一套聊天模型。** 不管背后是哪个 Agent，界面拿到的都是同一种 `ChatItem`。Agent 之间的差别只在驱动和适配层里。
- **只在注册处认名字。** 除了 Agent 注册表，代码里不出现 `if agent == Pi`。需要不同行为时，在 Agent 的说明数据里加字段，或在适配层里加方法，其余代码只问它们。
- **协议驱动不做 IO。** 驱动只把收到的帧算成聊天条目，并告诉外层要发什么帧。进程、读写、日志都在外层。于是实时运行和从日志重放得到同样的界面，驱动可以用录好的帧做单元测试。
- **会话归 Dolina 管。** Dolina 记下会话用了哪个 Agent、哪些项目、Agent 自己的会话 id。Agent 的原生会话只是会话的一个阶段，可以换 Agent、可以恢复、可以分叉。
- **启动命令是 argv 数组，从不经过 shell。**
- **先单进程，留好拆分的边界。** Agent 运行层不依赖 GPUI，接口是「命令进、事件出」，以后可以原样搬进独立的后台进程。

## 2. 总体结构

```
┌──────────────── dolina（GPUI 界面）────────────────┐
│ 侧栏 / 分屏会话 / 总览 / 设置 → 智能体 / 审查面板          │
│ Session 实体：持有一个 StageHandle，只渲染 ChatItem       │
└──────────────────────┬────────────────────────────────┘
                       │ HostCommand ↓   HostEvent ↑（async channel）
┌──────────────────────▼────────────────────────────────┐
│ agent_core（不依赖 GPUI）                                │
│  Host：会话与阶段、并发上限、移交、环境检测                 │
│  StageRunner：起进程、按行收发、写阶段日志、重放            │
│  Store：会话索引、阶段日志、交接文件                        │
│  模型：ChatItem / PermissionMode / AgentDescriptor        │
│  trait AgentAdapter / trait ChatDriver                   │
└───────┬──────────────┬──────────────┬──────────────────┘
        │              │              │
   agent_pi       agent_codex     agent_acp ── 方言：opencode / gemini / kimi
  pi --mode rpc  codex app-server  xxx acp     claude -p stream-json
```

### crate 划分

| crate | 职责 |
|---|---|
| `agent_core` | 共用模型、两个 trait、Host、StageRunner、Store、环境检测、交接。不依赖 GPUI，也不依赖任何具体 Agent。 |
| `agent_pi` | 由现在的 `pi_rpc` 演变：保留协议类型，`PiClient` 换成 `PiDriver`（无 IO）和 `PiAdapter`。Dolina 的 pi 扩展也搬到这里。 |
| `agent_codex` | `codex app-server` 的 JSON-RPC 驱动和适配层。 |
| `agent_acp` | 通用 ACP 驱动。每个说 ACP 的 Agent 写一份 `AcpDialect` 和一个适配层。 |
| `agent_claude` | `claude -p --input-format stream-json --output-format stream-json --permission-prompt-tool stdio`；从 CLI 握手读取模型和命令，使用 `--resume <uuid>` 续聊。 |
| `dolina` | 界面和注册表（`agents.rs`）。只通过 `agent_core` 的接口和 Agent 打交道。 |

注册表用一个枚举 `AgentKind` 加穷尽的 `match`：新增一种 Agent，漏写说明数据、适配层或图标的地方都过不了编译。

## 3. 一个 Agent 的三部分

### 3.1 说明数据 `AgentDescriptor`（纯数据）

界面和 Host 都读它，不含任何逻辑。

```rust
pub struct AgentDescriptor {
    pub kind: AgentKind,
    pub label: &'static str,              // 「pi」「Codex」「Claude Code」
    pub cli: &'static str,                // 用户在终端里运行的命令
    pub protocol: ProtocolKind,           // PiRpc / CodexAppServer / Acp / ClaudeStream
    pub modes: &'static [ModeEntry],      // 它有哪些权限模式，以及在它这里叫什么
    pub default_mode: PermissionMode,
    pub read_only_mode: Option<PermissionMode>,
    pub capabilities: Capabilities,       // 能否插话、能否全部放行、多目录、图片、原生分叉……
    pub setup: SetupHints,                // 作用说明、安装命令、登录命令
}

pub struct ModeEntry { pub mode: PermissionMode, pub label: &'static str, pub description: &'static str }
```

### 3.2 适配层 `AgentAdapter`

管「怎么找到它、怎么启动它、它的会话怎么恢复」。

```rust
pub trait AgentAdapter: Send + Sync {
    fn descriptor(&self) -> &'static AgentDescriptor;
    /// 在登录 shell 的 PATH 里找可执行文件，问版本。
    fn detect(&self, env: &ProbeEnv) -> BoxFuture<'static, Detection>;
    /// 读本机凭据判断是否已登录；None 表示判断不了。
    fn signed_in(&self, env: &ProbeEnv) -> BoxFuture<'static, Option<bool>>;
    /// 模型列表。没有会话时也能问（pi 的 get_available_models、Codex 的 model/list）。
    fn catalog(&self, env: &ProbeEnv) -> BoxFuture<'static, Option<Catalog>>;
    /// 把一次启动的要求翻译成它的命令行。
    fn command(&self, launch: &Launch) -> Command;
    /// 启动前的准备，比如写出 pi 扩展、生成临时配置。
    fn prepare(&self, stage: &StageDir, launch: &Launch) -> BoxFuture<'static, Result<Prepared>>;
    fn session_policy(&self) -> SessionPolicy;
    fn create_driver(&self, options: DriverOptions) -> Box<dyn ChatDriver>;
}

pub struct SessionPolicy {
    pub native_resume: bool,     // 能否用它自己的会话 id 恢复
    pub folder_bound: bool,      // 它的会话是否绑定启动目录
    pub native_fork: NativeFork, // Any（任意一轮）/ Latest（只能整份复制）/ None
}

pub struct Launch {
    pub cwd: PathBuf,                 // 主项目
    pub extra_dirs: Vec<PathBuf>,     // 其余项目，可写
    pub references: Vec<PathBuf>,     // 只读参考
    pub resume: Option<String>,       // Agent 自己的会话 id
    pub fork_at: Option<String>,
    pub mode: PermissionMode,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub instructions: Option<String>, // 追加的系统提示：多目录说明、交接说明
}
```

### 3.3 协议驱动 `ChatDriver`（无 IO）

驱动是一个状态机。外层把每一帧交给 `apply`，驱动更新条目；用户的操作由驱动翻译成要发出去的帧，外层负责写进进程并记日志。

```rust
pub trait ChatDriver: Send {
    fn apply(&mut self, record: &Record);           // 收到的帧、发出的帧、Dolina 的备注、进程退出
    fn due(&mut self) -> Vec<Frame>;                // 现在该发的帧：握手、对未处理请求的默认回答
    fn ready(&self) -> bool;                        // 握手完成，可以发消息
    fn items(&self) -> &[ChatItem];
    fn take_changes(&mut self) -> Vec<ItemChange>;  // 自上次以来变了哪些条目，界面按条目增量刷新
    fn activity(&self) -> Activity;                 // 空闲 / 运行中 / 等你处理
    fn provider_session_id(&self) -> Option<String>;

    fn send(&mut self, message: &UserMessage) -> Result<Vec<Frame>, Rejection>;
    fn steer(&mut self, message: &UserMessage) -> Result<Vec<Frame>, Rejection>;
    fn respond(&mut self, request_id: &str, answer: Answer) -> Result<Vec<Frame>, Rejection>;
    fn interrupt(&mut self) -> Vec<Frame>;
    fn set_option(&mut self, option: ChatOption) -> Result<Vec<Frame>, Rejection>; // 模式、模型、思考强度

    /// 写进日志的样子。保留影响界面状态的增量，去掉重复的完整快照。
    fn logged(&self, frame: &Frame) -> Option<Frame>;
}
```

说 ACP 的 Agent 共用 `AcpDriver`，各自的不同写成方言。能力（恢复方式、附加目录、图片）以 `initialize` 的回答为准，不写进方言；方言只放协议之外的叫法和怪癖，接一个 Agent 加一点。各家差异和接入顺序见[实现步骤第四阶段](IMPLEMENTATION_PLAN.md#第四阶段通用-acp先接一个再用方言扩展)。

```rust
pub struct AcpDialect {
    pub name: &'static str,
    pub id_prefix: &'static str,                          // 写进请求 id 和日志，定下后不改
    pub modes: &'static [(PermissionMode, &'static str)], // Dolina 的模式 → 它的模式 id
    pub auth_method: Option<&'static str>,                // 启动后 authenticate 用的方法 id
    // 之后按需加：模式通知、工具命名、借权限请求发来的提问和计划、用量口径、会话丢失的错误……
}
```

## 4. 统一聊天模型

```rust
pub enum ChatItem {
    User { id, text, images, references, steer: bool },
    Assistant { id, text, streaming: bool },
    Reasoning { id, text, streaming: bool },
    Tool { id, name, title, input, output, status, diffs, background: bool },
    Approval { id, request_id, tool, title, detail, tool_item: Option<ItemId>, choices, resolution },
    Question { id, request_id, questions, answers, resolution },
    Turn { id, state, error, duration, usage, provider_ref },  // 一轮结束；provider_ref 供分叉
    Notice { id, level, text, action },
    Todos { id, todos },
    State { mode, modes, model, models, effort, context, activity, queue, steerable, commands },
}
```

- 每个条目有稳定 id 和 revision，界面按 id 增量替换。
- `State` 每个阶段一个，不进对话流。输入框的权限、模型、上下文占用、队列都读它。
- 现在 `session.rs` 里的 `Item`、`ToolCard`、`Pending` 都换成这套。pi 的扩展弹窗（select、confirm、input、editor）归为 `Question`，审批归为 `Approval`。

## 5. 权限模式

普通会话使用以下权限模式。只读和规划还用于特定工作流，菜单只列出当前引擎支持的会话选项。

| 模式 | Pi | Codex | Claude Code | OpenCode | Gemini CLI |
|---|---|---|---|---|---|
| `ReadOnly` | 只读 | 只读 | — | 只读 | — |
| `Plan` | — | — | 规划 | — | — |
| `Ask` | 请求审批 | 请求审批 | 请求审批 | 请求审批 | 请求审批 |
| `AcceptEdits` | 自动接受编辑 | 自动接受编辑 | 自动接受编辑 | 自动接受编辑 | 自动接受编辑 |
| `Auto` | — | 自动审批 | 自动审批 | — | — |
| `Bypass` | `full` | `danger-full-access` + `never` | `bypassPermissions` | `dolina-bypass` | `yolo` |

- 选择「完全访问」后，Dolina 不再对 Agent 原生文件编辑和命令追加审批。引擎自身的工具范围、系统权限和[插件授权规则](EXTENSIONS.md)仍然生效。Gemini CLI 原生文件工具只处理其工作区和项目临时目录，额外项目目录通过 `--include-directories` 传入。
- Pi 扩展在完全访问下跳过测试工程外的文件确认，继续跟踪 `project_inspect` 返回的目录。切回自动接受编辑时，测试任务只自动放行已核实的测试范围，范围外逐次询问。请求审批和只读沿用各自的规则。测试任务默认保持业务源码只读，修改业务代码仍需用户明确指定目标。
- Codex 的自动接受编辑允许在工作区内直接改文件和执行命令，越界时请求审批。Pi 自动接受编辑时执行命令仍会询问。
- 切换 Agent 时，新 Agent 没有当前模式就退回它的默认模式，并在切换前显示出来。
- 全局默认模式在设置里选；某个 Agent 没有这个模式时，新会话用它的默认模式并给出提示。

## 6. 会话、阶段和日志

### 数据

```rust
pub struct Conversation {
    pub id: ConversationId,
    pub title: String,
    pub projects: Vec<PathBuf>,     // 第一个是主项目；创建后不再改
    pub references: Vec<PathBuf>,   // 只读参考
    pub agent: AgentKind,           // 当前的 Agent
    pub stages: Vec<StageMeta>,
    pub created_at, pub updated_at,
    pub pinned: bool, pub archived: bool,
}

pub struct StageMeta {
    pub id: StageId,
    pub agent: AgentKind,
    pub provider_session_id: Option<String>, // pi 的会话文件、Codex 的 thread id……
    pub started_by: StageStart,              // New / Resume / Handoff / Fork / Restart
    pub mode, pub model, pub effort,
    pub started_at, pub ended_at,
}
```

一个会话可以有多个阶段。每次起进程就是一个新阶段：新建、关掉再打开（恢复）、换 Agent、分叉、崩溃后重启。阶段的条目由驱动重放它的日志得到，界面把各阶段的条目按顺序接起来显示。

### 存储

放在 `~/Library/Application Support/Dolina/`：

```
projects.json                       项目和它们的目录（第一个是主目录）
settings.json                       默认 Agent、默认模式、并发上限、停用的 Agent
conversations/<id>/meta.json        Conversation
conversations/<id>/group.json       群聊配置、讨论轮次、总结和单独对话
conversations/<id>/stages/<stage>.jsonl   阶段日志，每行一条 Record
conversations/<id>/handoffs/<n>.md  交接文件
```

`Record` 有这几种：`start`（进程启动）、`import`（原会话历史）、`in`（收到的帧）、`out`（发出的帧）、`note`（Dolina 的备注）、`option`（切换了模式或模型）、`answer`（用户的审批和回答）、`exit`（进程退出码和 stderr 末尾）。

临时启动日志写在应用数据目录的 `stages/` 下；用户发消息后，该运行阶段的记录放进会话自己的 `stages/`，不受临时清理影响。Pi 的文本及思考增量、实时 token 数、工具输出尾部随原事件时间记录。恢复时优先读 Pi 原生活动分支，按工具调用 ID 补回审批，只为匹配的未完成回合补本地流式尾段；原生文件缺失时可读本地记录但不能续聊。原 Pi 会话文件不受索引和重放影响。

- 会话数在几千以内，启动时读所有 `meta.json` 足够快。以后需要全文搜索再加 SQLite 索引，日志格式不变。
- 已有的 pi 会话（`~/.pi/agent/sessions/...`）在第一次扫描时导入：建一条会话，第一个阶段的 `provider_session_id` 指向原文件，历史由 pi 适配层从原文件读出。原文件不动。
- 顺带修掉现在的问题：设置了 `PI_CODING_AGENT_SESSION_DIR` 时会话文件直接放在该目录，扫描要同时认平铺和按项目分子目录两种布局。

### 恢复、移交、分叉

- **恢复**：适配层支持原生恢复时，用 `provider_session_id` 让 Agent 接着它自己的会话；不支持，或会话绑定目录而目录变了，就按移交的方式开新阶段。
- **移交（换 Agent）**：在 Agent 工作中先确认停止；把此前各段的可见用户消息、Agent 回复、问答和这次的补充说明写成 `handoffs/<n>.md`。用接手 Agent 开新阶段，首次发送时把历史和补充说明一起附上；长对话只内联最近片段，同时提供完整交接文件的读取路径。即使切回之前用过的 Agent，也通过这份记录衔接。隐藏推理、原生私有提示和工具流水不传递，历史审批不是新的授权。
- **分叉**：`NativeFork::Any` 从任意一轮分；`Latest` 只能从最新一轮整份复制；`None` 按移交的方式开新会话。原会话不变。

## 7. 多项目

- 不关联项目的聊天用独立工作目录，在侧栏「聊天」下显示；关联项目的对话继续归项目。两种位置都支持单聊和群聊。
- 群聊分别配置主持人和 2–5 位答题成员。答题成员用各自的受限会话独立回答和互评；主持人仅用单独的总结会话汇总，不参加回答或互评。历史回答仍按原记录展示。单独回复只有用户选择「更新总结」才纳入。转成单聊或交给 Agent 执行时创建独立对话，并记录群聊来源。
- 回答区按群聊面板的实际宽高均分和换行。长回复在各自卡片内滚动，生成期间只有读者留在末尾时才跟随。阅读位置按会话内的回答编号维护，不写入历史文件；「查看全文」另开更宽的成员阅读区，不发送消息。
- 主持总结使用普通回复的 Markdown 渲染，保存主持的完整正文，不解析固定栏目。交接和后续讨论沿用同一份正文；旧版结构化记录只在读取时换成正文显示，保留其内容和归属。
- 答题成员首次、续聊、互评和单独回复均不设置应用层正文格式或字数；新答复保留正文，即使第一行有明确立场也只用于展示标签，不会从正文摘除。

- 主项目是工作目录（`cwd`），其余项目按 Agent 自己的方式交给它：
  - pi：`--append-system-prompt` 列出其余目录的绝对路径，扩展允许在这些目录里编辑。
  - Codex：加进沙箱的可写目录。
  - Claude Code：`--add-dir`。
  - ACP：按优先顺序，Agent 声明 `additionalDirectories` 时放进会话；否则用它的启动参数（Gemini `--include-directories`、Cursor `--add-dir`）；都没有时在首条消息前列出其余目录的绝对路径，这时不提供只读参考。
- 只读参考项目由能拦截的驱动或扩展拒绝在其中编辑；拦不住的 Agent 不提供只读参考。
- `@` 引用文件由 Dolina 自己在所有目录里建索引：主目录的文件插入相对路径，其余插入绝对路径。

## 8. 环境检测

- 图形界面启动的程序拿不到用户 shell 的 PATH。启动时用登录 shell 读一次 PATH（`$SHELL -lc 'printf %s "$PATH"'`，限时），检测和启动 Agent 都用它。
- 每个适配层负责：找可执行文件、限时问 `--version`、判断是否登录。
  - pi：`DOLINA_PI_BIN`、程序旁边打包的 pi、PATH；登录看 pi 的 `auth.json` 或服务商的环境变量。
  - Codex：PATH，再找 ChatGPT.app 里带的 codex；登录读 `~/.codex/auth.json` 和 `config.toml`（ChatGPT 登录、API Key 或自定义服务商都算已登录）。
  - Claude Code：`claude auth status`。
- 结果分三组：**已安装**（已就绪 / 需登录 / 需检查，可停用）、**可安装**（给出安装命令，可在终端里安装）、**暂未支持**（找到了命令但 Dolina 还不能驱动）。
- 启动时检测一次；设置页里可以「重新检测」。版本过旧时给出最低版本要求。

## 9. 并发和总览

- 并发上限：总数（默认 8）和每种 Agent（默认 4）。等你审批的进程也占名额，终端不占。超出时新消息排队，有进程结束再启动。
- 空闲的进程在一段时间后释放（现在的 `release_if_idle`），会话保留，下次发消息时恢复。
- 总览是一块三列看板，每个会话一张卡片，按进度从左往右挪：**等你处理**（审批、提问、异常退出）→ **正在干活** → **做完了**（有新回复、还没看，看过就移走）。顶部一句话汇总各有几个。审批卡片上直接允许或不允许，允许后卡片挪到「正在干活」。

## 10. 测试

- **驱动**：把真实 CLI 的收发帧录成 fixture（`fixtures/*.jsonl`，替换掉本机路径和 token），测试逐帧 `apply`，对比得到的条目；同时验证「实时」和「重放」结果一致。
- **注册表**：每个适配层的权限模式和说明数据里写的一致；每种 `AgentKind` 都有说明数据、适配层和图标。
- **按测试目标选模型**：存储、协议和重放测试优先离线；可用 `dev/mock-openai.mjs` 或录制帧复现审批、错误和时序边界；真实服务商兼容性和原生会话续聊用已配置的真实模型短测。隔离测试环境，不改用户配置或续写现有用户会话，验收结果注明测试方式。
- **手动验收**：每接一个 Agent，在应用里走一遍新建、审批、拒绝、切换模式和模型、停止后恢复、移交。

## 11. 落地顺序

当前会话存储与 Codex 接入的执行清单、验收门槛见[实现步骤](IMPLEMENTATION_PLAN.md)。

1. **抽出 `agent_core`，把 pi 迁过去。** 定义 `ChatItem`、两个 trait、StageRunner 和阶段日志；`pi_rpc` 改成 `agent_pi`；`Session` 改为只渲染 `ChatItem`。用户看到的行为不变，验收标准是 pi 的现有功能全部照旧，重放和实时一致。
2. **会话归 Dolina 管。** Store、导入已有 pi 会话、项目持久化、多目录项目、环境检测。
3. **接 Codex。**
4. **通用 ACP**，依次接 OpenCode、Gemini CLI、Kimi Code；再接 Claude Code。
5. **移交、并发上限、总览。**
6. **以后再说：** 把 Host 搬进独立后台进程，让 Agent 在界面重启后继续运行。

### 第一阶段验收

- Rust + GPUI 维持现有对话布局及交互。Pi 通过 `agent_pi` 接入，`agent_core` 独立于 GPUI；会话仍由 Pi 保存。
- 在隔离测试会话中验证新建、重开、审批、扩展提问、停止并恢复草稿、切换模型和思考强度、压缩、复制及导出。按目标选择真实或模拟；真实回复及续聊用已配置的 Pi 模型短测。会话内允许不会传给新会话，只读仍优先生效。
- `cargo test --workspace` 覆盖未完成的流式回放；`cargo run -p agent_pi --example smoke -- <cwd> "<prompt>"` 比较真实 Pi 的实时与重放结果（聊天条目和完整会话状态）。

### 第二阶段：多目录项目

- 命名项目和目录顺序保存到 Dolina 应用数据目录的 `projects.json`；第一个目录是新对话的工作目录。额外目录由 Pi 启动时的附加系统说明传入，不改变权限策略。已有会话仍使用创建时的工作目录，不移动原始记录。
- 会话索引统一登记、打开和恢复 Pi 对话，也只读导入平铺与按目录分组的旧历史。按索引选择原生 Pi 会话并加载持久阶段日志；缺失或不匹配的恢复目标不自动切到新会话。
- `@` 搜索是在本地后台建立的文件名索引，不读取文件内容。索引尊重忽略规则，并避免遍历隐藏文件、依赖目录和符号链接。主目录用相对引用，其他目录用绝对引用。

## 12. 不照搬的部分

- **三层进程**（界面 / core 服务 / 后台进程，中间走 WebSocket 和 Unix socket）：单人用的 Rust 桌面应用先不需要。保留「命令进、事件出」的边界，需要时再拆。
- **协议版本协商、手机端、团队、任务看板、额度追踪、宠物**：和现在的目标无关。
- **Antumi 的界面**：只借思路（Agent 选择锁定后改为移交、按 Agent 显示各自的模式名、环境检测分三组、有一个汇总所有会话的总览），视觉沿用 Dolina 自己的统一原型。总览做成按进度排的看板，是 Dolina 自己的设计。
