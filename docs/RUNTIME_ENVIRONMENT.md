# Peregrine 跨平台运行环境探测方案

2026-12-14 · [v1.1 首版实现与验收](#8-实现与验收记录) · [v1.2 新增 OpenCode、Claude Code、Codex 动态更新](RUNTIME_INJECTION_RESEARCH.md#v12)

**目标**　让智能体在当前执行环境里选择合适的搜索方式。没有安装 rg 也能正常工作。Peregrine 随包提供 [rg 16.0.0](#9-随包提供-rg)，不静默安装、不改系统 PATH，也不从其他应用的安装目录借用工具。

下文第 1 至 8 节保留首版设计和当时的验收记录。随包工具的行为以第 9 节为准。

## 1. 首版范围

优先解决代码搜索。先识别执行环境、Shell、引擎原生搜索能力，以及 rg、git、grep。PowerShell 的 Select-String 按 Shell 能力处理。Python、Node 复用相同的数据结构，等有明确的任务需要时再探测。首版不做工具管理页、常驻扫描或每轮全量检查。

| 用户场景 | 建议行为 |
| --- | --- |
| macOS 只在某个编辑器里能运行 rg | 以本次引擎的环境为准。其他应用附带的程序即使出现在继承的 PATH 中，也不作为稳定依赖 |
| Windows + PowerShell，未发现 rg.exe | 有原生搜索就优先用。查指定文本文件可用 Select-String，已跟踪源码可用 git grep |
| Windows + Git Bash，未发现 rg | 只推荐在这套 Bash 环境里有依据的工具，不发 PowerShell 指令 |
| Windows 主机装有 rg.exe，命令实际在 WSL 执行 | 单独判断该发行版内的工具。拿不到目标端信息时保留未知 |
| Linux、容器或远程环境缺少常用工具 | 先用引擎自身的搜索、列目录、读文件能力。只搜索目标范围，避免反复尝试不存在的命令 |
| 查数百 MB 的程序文件 | 先判断大小和类型。有合适工具时用固定字符串定位，再读命中附近。不能因为缺 rg 就切回大范围正则扫描 |

## 2. 可复用代码和接入位置

- [agent_core/environment.rs](../crates/agent_core/src/environment.rs) 已有 agent_path、locate_command 和有界子进程探针。agent_path 在进程内缓存继承路径与登录 Shell 路径的合并结果。现有 locate_command 在 Windows 为命令名追加 .exe，适合寻找 CLI 入口，无法证明引擎内部的 Shell 会执行哪个文件。
- [agent_core/process.rs](../crates/agent_core/src/process.rs) 启动时会区分继承环境和清空环境，最后应用 Spawn.env 覆盖。探测和启动应共用同一份环境计算结果。避免探测时使用主程序 PATH，执行时却换成适配器 PATH。
- [Session 启动流程](../crates/peregrine/src/session.rs) 先组装静态指令，再生成一次 Spawn。[探测器](../crates/agent_core/src/runtime.rs) 读取启动成功的同一份 Command，复用最终覆盖值。引擎内部的路径与启动环境不一致时省略候选。
- [系统指令快照](../crates/peregrine/src/extensions/base_prompt.rs) 已有七段来源。保留来源顺序、已发送记录、分叉继承和旧会话规则。[新对话预览](../crates/peregrine/src/instructions.rs) 可读取相同上下文的缓存，预览本身不启动引擎、Shell、模型或安装程序。
- [Pi 命令控制](../crates/agent_pi/assets/peregrine-extension.ts) 的 knownSearch 当前主要识别 Unix 路径。增加 Windows 能力时，发现候选工具与给命令增加 30 秒限时要分别判定。

## 3. 分清三个问题

| 问题 | 可靠依据 | 可以做什么 |
| --- | --- | --- |
| 进程能找到哪个程序 | 本次启动计划中的路径、工作目录、系统文件规则 | 生成候选，针对可疑覆盖或多个解释保留不确定性 |
| 引擎实际能用什么 | 适配器明确声明的执行端和工具列表，或同一执行端的结构化调用结果 | 按可信程度推荐工具，失败后切换方案 |
| 当前命令能否自动停止 | 受控调用句柄、审批后的最终命令、执行端现场校验 | 仅在全部满足时施加默认限时 |

**数据模型。** 下表描述各项职责。实现按进程实例隔离缓存，执行端证据只保留在对应的引擎扩展里。

| 对象 | 内容 |
| --- | --- |
| ExecutionContext | 引擎类型及实例代次、执行目标、目标 OS 与架构、实际 Shell 类型、工作目录标识、启动环境指纹、沙箱或权限代次 |
| ToolObservation | 固定工具标识、状态、证据来源、上下文标识、观测时间、失效原因。可执行路径只在本机内存中保存 |
| SearchAdvice | 根据任务范围得出的首选方法、备选方法、适用条件。只使用白名单枚举和内置文案 |
| CommandPolicy | 由执行端独立判断是否允许单条停止及默认限时。探测模块无权改变审批结果或扩大权限 |

执行目标可取本机、WSL、容器、远程或未知。Shell 可取 POSIX、PowerShell、cmd 或未知。不能从用户登录 Shell 推断所有工具的执行 Shell。一个引擎同时提供 Bash 和 PowerShell 时，按工具分别建上下文。

| 工具状态 | 含义与处理 |
| --- | --- |
| 未知 | 没有可靠证据、探测超时、执行端不可见或解析冲突。省略断言，允许安全回退 |
| 候选 | 只在启动路径中发现。可给出条件式建议，不能宣称已经可用 |
| 已验证 | 在同一执行上下文中有可信调用证据或适配器的明确能力声明。仅在该上下文有效 |
| 未找到 | 当前已知范围完整查找无结果，或执行端明确报告命令不存在。结论仅适用于该范围 |
| 受限 | 权限、沙箱或引擎策略禁止调用。保留限制，不能用另一条命令绕过，也不提示安装 |

路径来源与状态分开记录。发现项目同名程序、别名冲突或其他应用私有副本时，不自动提升为推荐项。普通工具的无匹配结果、命令超时和非零退出码都不能直接解释为工具缺失。不要从任意终端输出里的文字更新长期状态。

## 4. 探测流程和平台差异

1. **准备。** 在后台生成启动计划。保留路径顺序，按目标平台处理分隔符、空格、非 ASCII 和大小写。首版只检查固定名称的文件元数据，不遍历磁盘，不为发现工具执行项目文件或运行全套 --version。
2. **消除歧义。** 如果更靠前的路径可能遮蔽后面的程序，不跳过它再宣称找到确定版本。相对路径、空路径段、项目目录、不可读目录、来源不明的包装脚本和网络共享均保守处理。遇到无法界定的解析范围时返回未知。
3. **确认。** 适配器能够明确提供执行端信息时使用该信息。复用用户任务中已获许可的实际调用结果。不给每个会话额外发送探测消息，不在审批界面插入一组探测命令。没有目标端信息时，宿主探测仅作候选。
4. **纠正。** 收到同一上下文内明确的找不到命令或权限拒绝后，立即使相关建议失效。优先保留引擎原有错误反馈。可通过受支持的工具结果通道给出下一种方法，不伪造用户消息、不自动重跑。

| 平台 | 处理规则 |
| --- | --- |
| macOS / Linux | 沿用启动计划中的路径顺序，检查普通文件、执行位和符号链接目标。兼容常见安装目录，但不扫描 PATH 之外的安装位置。不要假定 GNU grep 参数在各系统通用 |
| Windows 原生 | 使用 Windows 路径语义。按不区分大小写的环境变量名处理 Path/PATH。识别 rg.exe、git.exe 等候选，结合目标 Shell 和 PATHEXT 处理扩展名。区分 .exe、.cmd、.bat、.ps1、别名与函数。未知包装器、执行别名或当前目录遮蔽时不自动运行 |
| PowerShell | Select-String 是命令能力，不查找 Select-String.exe。已知是 PowerShell 时才推荐。模块受限时保留未知。已知文本文件可用 `Select-String -LiteralPath .\src\config.rs -SimpleMatch -Pattern web_search` |
| WSL / Git Bash / 容器 / SSH | 区分目标实例、Shell 和路径语法。WSL 按发行版区分。宿主和目标端不得共享工具结论。首版不主动唤醒发行版、启动容器或连接远程主机 |

Windows 解析参考 [PowerShell 命令优先级](https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.core/about/about_command_precedence?view=powershell-7.5)、[where 的 PATHEXT 行为](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/where)、[Select-String](https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.utility/select-string?view=powershell-7.5) 和 [WSL 路径及命令边界](https://learn.microsoft.com/en-us/windows/wsl/filesystems)。where 的查找结果只提供候选，不能替所有 Shell 作决定。

## 5. 如何指导模型

**按搜索范围选择。** 优先使用当前已开放且适合该任务的原生工具。其次考虑目标端的 rg。仅查 Git 已跟踪源码时可用 [git grep](https://git-scm.com/docs/git-grep)，需要包含未跟踪文件时不能默默缩小范围。普通文本可按 Shell 选择 grep 或 Select-String。未知 Shell 或工具都不可靠时，先列目录并读取少量目标文件。无法安全完成时说明缺少哪项能力。

**首发与续聊分开。** 沿用[系统指令的快照约定](SYSTEM_PROMPT.md)。Pi、Claude Code、Codex 符合条件的新单聊使用固定的条件式搜索规则。运行环境段保留现有稳定字段，仅在执行目标及 Shell 已经明确时增加相应的启动上下文。工具存在性属于易变信息，不能把「rg 已安装」写进长期生效的静态段。只有经实测支持更新、替换且不污染用户历史的通道，才提供实时工具状态。缺少该通道的引擎只发条件式规则，保留实际错误反馈。OpenCode 继续遵守现有系统指令支持范围。

**按引擎接入**

| 引擎 | 首版如何使用探测结果 | 继续验证什么 |
| --- | --- | --- |
| Pi | 通过现有指令段提供搜索策略。在 Bash 扩展里按审批后的实际输入核对工具。出现明确的命令缺失时，在原有工具错误中保留原因并给出适用的备选方法 | 验证扩展能否按每次模型请求替换环境信息，检查压缩、续聊和并发调用 |
| Codex | 沿用开发者指令合并逻辑，保留用户已有配置。执行端不明确时只提供条件式策略 | 检查 App Server 是否能在不改变原生会话历史的前提下刷新环境信息 |
| Claude Code | 延续启动时的追加指令。只有已确认工具对应的 Shell 时才给出具体语法 | 核实工具事件能否区分命令缺失、权限拒绝和无匹配 |
| OpenCode | 复用本地探测与状态记录，不追加到 ACP 用户消息里 | 待有经验证的独立指令通道后再启用模型侧建议 |

四个引擎的原有指令通道依据[系统指令验收记录](SYSTEM_PROMPT_VALIDATION.md)。本次实测范围见文末。

**建议的通用规则**

> 优先使用当前可用的专用搜索工具。调用命令前考虑实际执行环境。rg 不可用时，根据文件范围和 Shell 改用其他搜索方式。无匹配与命令缺失要分开判断。查大型二进制时先确认大小和类型，按固定字符串定位，只读取命中附近的片段。不要原样反复尝试已失败的命令。

**实时上下文示例**　仅在目标端已确认且支持动态更新时按需追加。

```json
{
  "target": "local",
  "os": "windows",
  "shell": "powershell",
  "tools": { "rg": "not_found", "select_string": "verified" }
}
```

只从固定字段和枚举生成，不传 PATH、用户名、实际目录、原始命令输出、密钥或完整软件清单。旧会话、重启恢复、分叉继续复用原始已发送记录。新事实不得覆盖旧预览或写入原生用户消息。首版无新增界面，已有运行环境预览沿用原结构。后续若需要安装入口或实时诊断页面，先更新统一原型并单独审核。

**安装建议。** 缺少 rg 时先完成可完成的工作。只有用户主动询问，或现有能力确实无法满足任务时，才按目标平台给出可选安装方式。若无法确认目标平台或包管理器，提供 [ripgrep 官方说明](https://github.com/BurntSushi/ripgrep#installation)。不后台下载，不默认给 Windows 用户安装到 WSL，也不反向操作。

## 6. 缓存、性能和命令控制

- 缓存按引擎、执行目标、Shell、项目、有效 PATH/PATHEXT 指纹及权限范围分开。路径指纹只用于进程内比较。每次启动重新校验计划，实际执行结果只对当前实例代次有效。相同请求合并，迟到结果先核对代次。
- 建议首版用 5 分钟候选缓存和 30 秒未找到缓存。目标或权限变化、收到命令解析失败的确切证据时立即失效。现有 agent_path 使用 OnceLock，单独清缓存无法刷新父进程继承的环境。已在原有路径内新增的文件可重新发现。外部修改 PATH 后可能需要重新启动应用。启动计划和探测必须使用同一来源。
- 建议性能目标为新增探测不阻塞界面，首次发送最多额外等待 100 毫秒，未完成就按未知继续。已存在的引擎初始化时间另计。限制后台并发和候选数量，禁止在渲染线程检查文件系统。超时后不堆积重复任务。
- 继续遵守[慢命令控制方案](COMMAND_CONTROL.md)。仅当 Pi 的执行端能确认最终可执行文件、参数、目标和调用身份时才允许默认限时。用户指定的时长优先。Windows 的路径验证与子进程退出需要单独验收，在此之前 Windows 搜索默认只提醒。PowerShell 管道、脚本、编译、测试和任意组合命令不自动中止。

## 7. 实施顺序与验收

| 阶段 | 工作 | 验收条件 |
| --- | --- | --- |
| P0 | 抽取启动环境计算，建立目标端标识和只读搜索探测，先接条件式规则 | 不改变已有启动 PATH、审批或模型配置。缺少 rg 和未知 Shell 均可正常发消息 |
| P1 | 分引擎验证动态上下文或工具结果通道，接入失效和更新 | 不增加用户历史条目，不改旧快照。实测不支持的引擎明确保留条件式策略 |
| P2 | 验证 Windows 原生、Git Bash、WSL 的命令控制边界。按需求扩展 Python、Node | Windows 真实机器通过后再开启对应限时。不得由发现 python.exe 直接推断解释器版本或虚拟环境 |

**验收矩阵**

- 离线覆盖 PATH 顺序和覆盖、大小写、空格与中文目录、失效链接、同名程序、项目遮蔽、不可读路径、未配置 Shell、缓存过期、权限切换、首发和历史恢复。验证没有执行放入项目目录的探测诱饵。
- macOS 和 Linux 分别在有 rg、无 rg 下搜索含空格路径的仓库。结果包含已跟踪和未跟踪两个样本，另测空结果、大型二进制和命令不可用。
- Windows 真机覆盖 PowerShell、cmd、Git Bash 及 WSL。至少验证 Windows 有 rg 而 WSL 没有，以及相反的情形。验证 .cmd 同名遮蔽、PATH 变更和 PowerShell 模块受限。
- 真实模型使用隔离目录与新会话，分别记录引擎、执行端、建议内容、实际调用及结果。验证工具缺失后不反复执行同一命令，收到结果后能续聊。命令控制额外检查手动停止、超时、并发隔离和残留子进程。离线模拟不代替目标平台实测。

## 8. 实现与验收记录

2026-12-14 · 首版 · macOS arm64

**已接入**

- [启动命令](../crates/agent_core/src/process.rs)一次组装，启动成功后从同一份 Command 提取工作目录和最终路径。仅会话进程建立[搜索缓存](../crates/agent_core/src/runtime.rs)，清空环境的独立子进程不参与。每次启动一个新实例，关闭或释放时丢弃缓存。候选有效 5 分钟，未发现和无法确认的结果有效 30 秒。
- 后台最多 2 个工作线程，队列最多 8 项。只查 rg、git、grep 的固定候选名称，最多检查 64 个目录位置。100 毫秒后完成的探测一律丢弃结果。文件系统阻塞时任务可能仍占用工作线程，界面和模型不会等它完成。
- [系统指令](SYSTEM_PROMPT.md) v1.1 在新建的 Pi、Codex、Claude Code 普通单聊中说明搜索范围、可选命令和失败回退。原有快照继续按其版本生效，预览不触发探测。OpenCode 沿用 ACP 原有消息，不写入提示。
- [Pi 扩展](../crates/agent_pi/assets/peregrine-extension.ts)用 context_with_system 给单次请求补充可变信息。已启用的原生 grep 与命令行 grep 独立判断。仅绑定本地内置 Bash、执行目录及路径指纹一致的 macOS 和 Linux 才提供命令候选。只读时只声明 Shell 受限及可确认的原生能力。工具被接管、路径不一致或请求超时都不沿用已过期的候选。
- [私有 RPC](../crates/agent_pi/src/driver.rs)与[阶段日志](../crates/agent_core/src/stage.rs)分开。缓存刚刷新时允许再读一次，两次合计等待上限为 80 毫秒。指纹只在本机核对，新增的请求段只含固定字段和枚举。权限改变后丢弃旧证据。对审批后实际执行的单条简单命令，只有结构化状态和精确的 Bash 诊断同时符合才会短期纠正建议。原错误照常返回，由模型决定下一步。没有自动重跑、安装或新增审批。

**实测结果**

| 验收方式 | 结果 |
| --- | --- |
| 真实模型，Pi 1.7.0，magpie / qoder/dfmodel | 在隔离 HOME 与新会话中，仅保留系统命令路径，无 rg。模型用 grep 搜索含空格目录，读到已跟踪和未跟踪样本，答出 Jade17/Amber29。同一原生会话续聊得到 Amber29/Jade17。两次独立运行均通过。未改用户配置或已有会话 |
| 真实 Pi、本机模拟服务、真实 StageRunner | 5 次请求逐次检查，均只有一份临时提示。首发 rg 未找到，git 与 grep 为候选。指定调用 rg 返回 127，grep 无匹配返回 1，随后 grep 命中两个文件。无匹配没有清空 grep 候选。用户消息数依次为 1、1、1、1、2，宿主与原生 JSONL 都没有私有交互或动态提示 |
| 真实 Pi、本机模拟服务、模拟候选 | 故意把缺失的 rg 报成候选。实际 Bash 返回 127 后，下一次请求变为 not_found。此项验证纠正逻辑，未调用真实服务商 |
| 离线回归 | Peregrine 415 项通过，72 项按原标记跳过。核心库及四个适配器 81 项通过。Node 扩展 8 项通过。覆盖历史快照、权限变化、路径冲突、失效链接、同名程序、Windows 扩展名、超时和失效回写 |
| 交叉编译 | agent_core 与 agent_pi 连同测试在 x86_64-pc-windows-msvc 和 x86_64-unknown-linux-gnu 上通过 cargo check。Windows 文件查找测试使用本机样本模拟扩展名与遮蔽顺序 |

**尚未覆盖**　未在 Windows 或 Linux 真机执行。Windows 原生、PowerShell、Git Bash、WSL、容器和远程 Shell 继续使用条件式建议，不将主机路径结果当作执行端事实。Windows 搜索默认限时保持关闭。当前机器没有可单独使用的 rg，本轮有 rg 的路径只做了候选样本测试。Codex 与 Claude Code 本轮做了离线回归，原有真实服务商结果见[此前记录](SYSTEM_PROMPT_VALIDATION.md)。Python、Node 等按需探测留待对应任务接入。

**可复跑的测试入口**

```sh
cargo test -p agent_core -p agent_pi -p agent_acp -p agent_claude -p agent_codex --lib
cargo test -p peregrine --features ui-test --lib -- --test-threads=3
node --test crates/agent_pi/tests/*.test.mjs
cargo check -p agent_core -p agent_pi --tests --target x86_64-pc-windows-msvc
cargo check -p agent_core -p agent_pi --tests --target x86_64-unknown-linux-gnu
```

[真实模型用例](../crates/agent_pi/tests/runtime_search.rs)需隔离 HOME、Pi 配置、数据目录和含 project/src 的临时目录，设置 .isolated-smoke 标志，并在隔离环境里直接运行编译出的测试程序，参数为 `--ignored --nocapture real_runtime_search`。用例会在临时项目里初始化 Git、创建样本并以完全访问模式调用模型。

## 9. 随包提供 rg

普通会话沿用已有的运行环境开关。应用从自身可执行文件定位固定目录，只给启用搜索环境的 Agent 子进程追加该目录。显式设置 PATH 的启动请求保持原样。系统同名程序仍在前面，Codex 可以继续把自己的目录放在最前面。没有新增设置，不在运行时下载，没有修改终端、插件或系统的环境变量。

[构建脚本](../script/package-rg.py) 只处理 [清单](../crates/agent_core/rg.json) 中锁定的 [ripgrep 16.0.0 发行包](https://github.com/BurntSushi/ripgrep/releases/tag/16.0.0)。构建先按大小和 SHA-256 验证压缩包，再验证程序文件。缓存默认在 `target/rg-cache`，可用 `PEREGRINE_RG_CACHE` 指向预先下载的发行包目录。缓存校验失败时构建失败。升级需一起审查清单、发行包、LICENSE-MIT、COPYING、UNLICENSE 和 [第三方声明](../script/licenses/rg-notices.txt)。声明来自上游锁文件对应的依赖包与 PCRE2 许可证。

| 目标，每项均支持 aarch64 和 x86_64 | 应用程序 | 随包程序 |
| --- | --- | --- |
| apple-darwin | Contents/MacOS/peregrine | Contents/Resources/peregrine-path/rg |
| pc-windows-msvc | peregrine.exe | peregrine-path/rg.exe |
| unknown-linux-musl | bin/peregrine | libexec/peregrine/peregrine-path/rg |

macOS 使用现有 `script/package-macos.sh`，按客户端架构选包。Developer ID 发行构建使用 `script/build-desktop-macos.sh` 先签 rg，再把签名后文件的 SHA-256 和大小编入宿主，最后签应用。公证仍由发行者显式执行。其他平台使用同一个独立打包入口，传入目标和干净的安装根目录。Windows 的签名流水线如果对 rg.exe 重新签名，需在编译宿主前设置 `PEREGRINE_SIGNED_RG_SHA256` 和 `PEREGRINE_SIGNED_RG_SIZE`，交付同一份签名文件。运行时不从外部配置接受校验值。

```sh
python3 script/package-rg.py x86_64-pc-windows-msvc target/stage-win-x64
python3 script/package-rg.py aarch64-unknown-linux-musl target/stage-linux-arm64
python3 -B script/test-package-rg.py
```

[运行时校验](../crates/agent_core/src/bundled_rg.rs) 拒绝缺失、损坏、不可执行、符号链接和混放其他程序的目录。原有路径顺序和冲突判断继续生效。探测器只允许已核验的本应用 rg 通过私有目录过滤，模型收到的 JSON 中仍使用候选状态。只有启动路径实际命中已校验的随包 rg，且当前模式允许时，另外附加固定搜索建议。Pi 在私有 RPC 里接收摘要，限时判断还要核对实际解析到的程序。Windows、复杂命令和用户自定超时仍沿用原有限制。宿主候选不代表 WSL、容器、远程或沙箱已经可用。

### 真实模型验收方法

`dev/verify-search.mjs` 通过隔离的 HOME、临时项目、全新会话和本机 Magpie 转发验证实际发给模型的请求。测试宿主从临时安装布局启动，初始 PATH 没有 rg。每次仅选择一个引擎。普通搜索和二进制搜索均不在问题中指定工具。二进制用例只允许固定的文件元数据查询。遇到待审批的自主搜索命令时只记录选择。指定执行用例只批准预定的只读命令，检查真实工具输出中的路径、版本、随机匹配值，并单列模型回答。

```sh
node dev/verify-search.mjs pi --bundle choice --model qoder/dfmodel
node dev/verify-search.mjs pi --bundle binary --model qoder/dfmodel
node dev/verify-search.mjs pi --bundle execute --model qoder/dfmodel
```

### v1.3 搜索策略与实测记录

2026-12-14，macOS ARM64。新会话的基础规则见 [base.md](../crates/peregrine/src/extensions/prompts/base.md)。v1.2 续聊保留已保存的正文及原有动态通道，v1.1 仍只在 Pi 启用。OpenCode 继续通过临时上下文获得建议。普通系统安装的 rg 与内置版本在发给模型的 JSON 中均为 `candidate`，内部单独记录来源。若系统工具排在前面、目标未知、工具受限或观察到执行失败，不宣称已命中随包程序。没有更改审批、计时、停止或超时条件。

Pi 通过 Magpie 使用 `qoder/dfmodel`。各轮都新建隔离会话，记录模型提出的命令，审批未通过的命令不计为已执行。自主选择样本量小，结果只表示本次观测。

| 对照题 | 旧提示 | 新提示 |
| --- | --- | --- |
| 已给出文件类型与大小，第一条命令直接定位二进制字符串 | 3 次中 2 次 rg、1 次 grep，均未同时用齐 -a -F -b -o | 3 次都提出 rg，且同时使用 4 个参数 |
| src 下按字符串查源码 | 2 次 grep | 3 次 rg，首个搜索命令均使用 -F |
| 按扩展名找文件 | find | rg --files |
| 含正则元字符的字面量 | grep | 首轮停在文件信息审批，复测提出 rg -F |
| 已知文本文件、环境缺少 rg | grep | grep -F，未附加内置工具建议 |
| 用户明确指定 grep | grep | grep |

最初让模型自行确认文件信息时，旧提示下的 3 次二进制任务都停在信息查询审批，没有可判定的搜索命令。表中采用了统一补充元数据的问法。未对原始大文件执行耗时正则。

另用指定只读命令验证实际执行。Pi 在 16 MiB 零字节后匹配到 `Allow WebSearch`，报告偏移 16777216，并从固定 4 KiB 范围读出随机键名。独立的源码执行题中，Claude Code、OpenCode 命中 Peregrine 随包 rg，Codex 使用引擎自身的 rg。四者均在真实请求中收到条件提示，返回了预期随机值。Codex 与 Claude Code 使用 `qoder/dfmodel`，OpenCode 使用 `qoder/gmodel_latest`。这些测试未覆盖 Windows 或 Linux 真实模型执行。

```sh
for scenario in binary choice files literal missing explicit binary-run; do
    node dev/verify-search.mjs pi --bundle "$scenario" --model qoder/dfmodel
done
node dev/verify-search.mjs codex --bundle execute --model qoder/dfmodel
node dev/verify-search.mjs claude --bundle execute --model qoder/dfmodel
node dev/verify-search.mjs opencode --bundle execute --model qoder/gmodel_latest
```

`injection` 检查上下文位置、字段及工具状态，`adviceMatches` 检查是否按预期附加建议。自主题查看 `selected`、`tools` 和审批状态，无可识别搜索时记为 `other`。指定执行题分别输出 `execution` 与 `answered`，模型回复与执行结论分别记录。
