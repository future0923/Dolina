# 团队流程（B-6 示例）

一个 Worker 插件覆盖 Worker API 1.7 的五个扩展点，全部离线运行，不需要网络或子进程权限：

| 扩展点 | 挂在哪 | 做什么 |
|---|---|---|
| `commitMessage` | 改动 · 提交弹窗「用什么生成」 | 按路径推断 `feat`/`docs`/`test`/`chore` 和范围，列出改动文件 |
| `reviewProviders` | 改动 · 审查 | 在新增行里找 `dbg!`、`console.log`、`TODO`、被跳过的测试 |
| `handoffTargets` | 交给其他 Agent · 交给外部 | 把交接说明记进插件自己的数据 |
| `automationTriggers` | 自动化 · 由插件触发 | 每 5 分钟看一次交接清单，有本项目的新条目就触发，并把交接说明带给 Agent |
| `automationActions` | 自动化 · 完成后 | 把运行结果记进团队日志 |

安装：设置 → 插件 → 从文件夹安装，选这个目录。需要「自动化」「改动」「交接」三个内置插件开着；关掉哪个，对应的入口就不显示。

权限：`storage:own`（交接清单和日志）、`changes:read`（提交说明和审查要看暂存的改动）、`automation:read`（完成后动作要看运行结果）。macOS 上在系统沙箱里运行，读不到项目文件，也连不了网。
