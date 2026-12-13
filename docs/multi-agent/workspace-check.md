# 主工作区未提交改动与编排库的合并检查

2026-12-13 · macOS · 共同基线 `0e82a1f` · [接入点复核](repository.md)

## 结论

主工作区的插件改造与编排库可以在同一 Cargo 工作区编译和测试。桌面应用还没有调用编排库。合并这份补丁只会增加独立库、示例、测试和文档，用户暂时看不到新入口。

取样时主目录有 71 个已跟踪文件修改、6 个删除和 222 个未跟踪文件。按磁盘内容复制，排除 Git 忽略项和 `.DS_Store`。保留另一个会话的删除、原型、开发约定、新插件包和 TypeScript SDK。复制前后核对源文件列表和内容摘要。没有向主目录写回，没有对任何一边进行暂存、提交或变基。

| 路径 | 处理 |
|---|---|
| 根 `Cargo.toml` | 在主目录版本的成员列表中加入 `agent_orchestration`。保留 `peregrine_gpui`、`peregrine_plugin_sdk` 和 `examples/rust` 排除项 |
| 根 `Cargo.lock` | 在主目录版本上增补编排库与 `nix` 两个包记录。所有构建都锁定版本 |
| `crates/agent_orchestration/` | 主目录原先没有这个包。只加入独立 worktree 的内容 |
| `docs/multi-agent/` | 主目录保留了早期调研。副本使用 worktree 后续修订，未删除主目录独有文档 |
| 其他路径 | 逐文件沿用主目录，包括尚未跟踪的 SDK、插件任务定义以及应用源码。编排库没有新增对桌面或插件 SDK 的依赖 |

合并补丁以此次未提交快照为基准，包含已有调研文件的增量。只在临时目录执行实际应用、逐文件比对和反向检查。主目录只做 `git apply --check`。另一会话提交或继续修改后应对新基线再检查，尤其要确认未跟踪的调研文件是否仍在。

## 接入时要保留的行为

1. 桌面 [Workspace::slot_available](../../crates/peregrine/src/workspace.rs#L862) 统计当前打开的会话，等待审批继续占用名额。未来统一调度时，同一用户配置下的窗口和项目要使用同一份私有调度库，按可信的项目、会话、阶段和回合区分归属。独立库只核算已登记的 Pi、Codex、Claude 和受管任务。接入前还要处理其他引擎和未登记的后台任务，不能把两个计数器相加或各自放行。
2. 桌面默认总数 8、每引擎 4，编排库新库默认总数 2。接入时由宿主统一设置并发上限，旧库未明确启用的 Claude 继续保持零额度。缩容后保留在途任务。等待审批、失联和停止请求都不能归还名额。
3. [插件任务](../../crates/peregrine/src/extensions/jobs.rs#L423)有针对本地服务的查询和补发规则。模型的中断或进程退出要按原生关联和尝试号核对。插件任务的启动授权、定时授权及服务安装凭据都不能用作模型派发授权。[会话桥接](../../crates/peregrine/src/extensions/bridge.rs#L37)中的定时计划和外部事项入口继续保持原用途。
4. [run_with_commands](../../crates/peregrine/src/lib.rs#L81) 注册受信原生插件命令与任务。编排生命周期要由宿主持有，模型只能选择已授权目录中的成员或流程。恢复时要先比对项目、会话代次、模型路由和输入摘要，再按尝试号对账。

## 复测

[新增两项跨项目测试](../../crates/agent_orchestration/tests/shared_host.rs)刻意让两个项目使用相同的会话号、阶段、回合和操作名。一个项目的 Claude 失联后重开数据库，即使队列优先权已过期，另一项目也不能伪造退出或占用最后一个名额。确认退出后 Pi 可领取。另一项验证撤销一个项目的授权不会取消另一个项目的任务，不能串读结果、替对方结束尝试或结算对方的预留。

本机开启系统代理时，首轮 Codex 边界检查无法访问回环服务。单独设置 `NO_PROXY` 或只关闭 CLI 的代理回退仍会失败。现在仅对边界测试与受管 Codex 到本机中继的子进程显式清空代理变量，保留只允许本机指定端口的沙箱规则。未修改系统代理、用户模型或真实上游连接。

| 检查 | 本次结果 |
|---|---|
| 全工作区 | 12 个包全部目标、全部特性通过 `cargo check`。桌面包保留未使用的 `Scope` 导入和 `Hit.score` 未读取两条告警。测试链接时另有 macOS 展开表尺寸告警 |
| 编排库 | 格式和 Clippy 检查通过。默认 253 项通过、2 项忽略。启用全部特性并包含忽略项后 263 项通过，两个数字不相加 |
| 桥接与边界 | 2 项示例测试、13 项 Python 测试和 20 组调研检查通过。三个本机 CLI 同时到达模拟端点，Claude 中断后只重跑该分支。另一次整组停止后重开数据库，三项都已取消，未产生报告 |
| 相关依赖 | 核心与四种引擎适配包 70 项、插件 API 与 SDK 23 项通过 |
| 桌面宿主 | 选取审批占位、撤销、交接、队列、自动化、插件身份及恢复相关测试，17 项通过。另有 1 项需要真实模型配置的自动化测试按原标记忽略 |

本次没有上游模型调用。测试通过表示独立库和既有宿主行为可在同一代码快照中复现。没有执行新功能的桌面端到端验收。

以下命令在合并副本根目录执行。编排验收需要已安装 `jsonschema` 4.x 的独立 Python 环境。宿主测试使用独立的数据目录和测试窗口环境，不启动桌面验收实例。

```sh
cargo check --offline --locked --workspace --all-targets --all-features
python3 -I -B docs/multi-agent/lab/check_orchestration.py
cargo test --offline --locked --lib -p agent_core -p agent_pi -p agent_codex \
  -p agent_claude -p agent_acp -p peregrine_plugin_sdk -p peregrine_plugin_api
PEREGRINE_DATA_DIR="$(mktemp -d)" cargo test --offline --locked -p peregrine --lib \
  --features ui-test -- approvals_keep_the_global_slot extensions::jobs::binding_tests:: \
  automation::tests:: extensions::approval::tests:: queue_journal::tests:: \
  handoff_does_not_grant_codex_automatic_commands_from_pi_prompt_mode \
  stages_only_reviewed_contributions_and_turns_off_changed_hooks \
  hooks_can_block_warn_or_be_cancelled_without_sending --test-threads=1
```
