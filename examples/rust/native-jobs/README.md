# 离线队列示例

[同一份 Rust 实现](src/lib.rs)提供两个命令。默认桌面通过[本机 stdio 服务](src/main.rs)调用。使用[示例桌面入口](desktop/src/main.rs)构建时，宿主可以在进程内调用已审核的同一插件。两种方式都要安装并启用插件，都需要执行授权。示例不启动 Node，不访问网络，不读取项目文件。

| 入口 | 输入与结果 |
|---|---|
| `queue_info` | 传 `{}`，只读返回待处理 3 项、可选上限 2 和 5 |
| `queue_check` | 传 `{"limit":5}` 通过，传 `{"limit":2}` 失败。拒绝其他值和多余字段 |
| 自动化 → 离线队列 → 检查待处理数量 | 选择「日常检查」或「严格检查」。每个计划需单独授权。执行结束后在历史中查看摘要与分项计数 |

## 离线验证和安装

在仓库根目录运行，依赖需已缓存在本机。测试使用临时项目和临时 HOME，直接调用原生处理器，并为每条 MCP 请求启动新的本机子进程，核对去重、找回、范围、终态和取消。测试不调用模型。

```sh
work="$(mktemp -d)"
example=examples/rust/native-jobs
cargo test --locked --offline --manifest-path "$example/Cargo.toml" --target-dir "$work/build"
cargo build --locked --offline --release --manifest-path "$example/Cargo.toml" --target-dir "$work/build" --bin queue-check
cargo run --locked --offline --release --manifest-path "$example/Cargo.toml" --target-dir "$work/build" --example stage -- "$work/plugin" > "$work/fingerprint"
cargo build --locked --offline -p peregrine
target/debug/peregrine --plugin-worker-dev validate "$work/plugin"
target/debug/peregrine --plugin-worker-dev pack "$work/plugin" "$work/queue.tar"
```

在「设置 → 插件 → 从文件夹或 git 安装」选择 `$work/plugin` 对应的实际目录。审核本机代码和项目上下文，确认后在项目对话中要求 Agent 查询离线队列，再按上限 5 检查一次。也可以在「自动化」选择同一项目和上述预设，按「立即运行」验证两种结果。服务二进制适用于构建时的系统和架构。

## 可选的原生桌面

[打包程序](examples/stage.rs)只复制清单和本次编译出的二进制，按宿主 `worker::fingerprint` 的目录顺序生成快照指纹。审核这份包后，将快照指纹编译进桌面。不要使用 `validate` 或 `pack` 输出的分发摘要，也不要从未审核的安装目录动态生成信任列表。

```sh
QUEUE_CHECK_FINGERPRINT="$(cat "$work/fingerprint")" cargo build --locked --offline \
  --manifest-path "$example/desktop/Cargo.toml" --target-dir "$work/desktop"
```

示例入口在 `$work/desktop/debug/queue-desktop`。[组合入口](desktop/src/main.rs)通过 `peregrine::run_with_commands` 注册受信任的 Rust 实现，桌面和后台运行器使用同一张静态注册表。安装相同快照后，宿主会匹配插件 ID、服务、指纹、命令和权限。已登记的服务遇到不同指纹会拒绝调用。更新快照后需要重新审核并构建组合桌面。未登记该服务的默认程序仍可通过 stdio 调用安装包里的 `bin/queue-check`。

## 复现后台恢复

沿用上面同一个终端中的 `work` 和 `example`。先生成并审核 `$work/plugin` 和 `$work/fingerprint`，无需在日常使用的桌面安装。下面的[恢复测试](desktop/tests/recovery.rs)需要显式指定受信任的包，所以默认跳过。`QUEUE_CHECK_FINGERPRINT` 在编译时读入，`QUEUE_CHECK_PACKAGE` 在测试时指定同一份已审核目录。

```sh
QUEUE_CHECK_FINGERPRINT="$(cat "$work/fingerprint")" \
QUEUE_CHECK_PACKAGE="$work/plugin" \
cargo test --locked --offline --manifest-path "$example/desktop/Cargo.toml" \
  --target-dir "$work/desktop" --test recovery -- \
  --ignored --exact runner_recovers_a_lost_reply_and_an_unstarted_slot
```

测试通过仅在 `ui-test` 构建中提供的 [`CommandFixture`](../../../crates/peregrine/src/extensions/native_commands/fixture.rs)创建临时配置档和项目，安装示例包并预留两个计划请求。随后启动刚构建的 `queue-desktop --automation-runner`，将子进程的 HOME 和数据目录指向临时配置档，关闭钥匙串访问。全程不打开窗口、不调用模型。

| 恢复前 | 测试断言 |
|---|---|
| 上限 5 的任务已受理，日志中还没有保存句柄 | 后台找回原句柄，运行完成，通过计数为 1 |
| 上限 2 的任务只登记了请求，尚未调用处理器 | 后台确认未受理，沿用原请求提交。业务检查失败，失败计数为 1，句柄与第一项不同 |

第二个计划的失败是预期业务结果。测试还要求临时配置档生成 `native-data/services`，且未生成 stdio 服务的 `.peregrine-native-jobs` 目录，最后请求后台交接并等待进程正常退出。

## 恢复边界

原生回执存到宿主给出的项目私有目录。进程版使用 `$HOME/.peregrine-native-jobs/<项目根目录摘要>`。两处回执独立，示例不清理旧回执。计划授权同时绑定安装快照和执行实现。切换 stdio 与静态链接版，或更新 `Registration.revision` 时，先核对在途请求，再重新选择预设并授权。原计划不能在不同实现间直接续跑。

任务只发布一次终态文件。计划的 `requestId` 相同且输入一致时返回原回执。更换项目目录、计划或上限会被拒绝。仅在查找未受理的请求时返回 `missing`。回执损坏、句柄错误或游标倒退均报错，不会自动补发。迟到的取消保留已完成结果。普通 MCP 工具调用没有计划请求键，每次调用都是一次新的用户意图。
