# 可信 Worker 插件

建议新 Worker 在清单根部声明 `"runtime": {"node": ">=24 <27"}`，按实际兼容范围填写。宿主可以自动补齐匹配版本。开发者使用下文的 Node 命令行脚手架时仍需自己的开发环境。详见[插件 Node 运行时](PLUGIN_NODE_RUNTIME.md)。

Worker 是运行在独立 Node 进程里的插件。与 M2 只能按清单填草稿的扩展不同，Worker 能执行开发者写的逻辑。可以在 **设置 → 插件 → 从文件夹或 git 安装**里选本地 Worker 文件夹，核对权限后安装。首版 Worker 不从 Git 或市场直接安装。

## 在应用里使用

1. 选择 [本地计数器示例](../examples/plugins/trusted-worker/) 的文件夹。它包含入口和 SDK，不需要 `npm install`；确认权限不会启动插件。
2. 回到单聊，打开命令面板，搜索「增加本地计数」并明确选中。命令在本机执行，结果通过应用通知显示，不会为你发送对话。
3. 如在安装时勾选了「读取即将发送的消息」，该插件才会在可用的普通单聊里收到用户本次输入的正文。不传知识库片段、附件内容、Agent 提示词或上述正文以外的上下文；不在群聊、关联会话和自动化中运行。观察型钩子失败不阻止发送。
4. 生效范围可使用已有的「仅手动开启」。授权绑定当前对话、插件和审核快照；更新替换快照后，旧对话要重新开启。停用、切换生效范围、更新和卸载会停止旧 Worker；旧命令会再次做授权检查，不能靠已打开的面板继续调用。
5. 从原安装文件夹检查更新，只需要确认新增能力；不批准就保留旧版本。旧快照不会被原文件夹改动影响；若应用内快照发生变动，宿主拒绝继续调用。更新保留本次安装的插件数据；卸载会撤回授权，原文件夹、既有聊天和旧数据不删除，再次全新安装不会沿用旧授权或数据目录。连续三次异常后，列表可「重试」，进程在下次用到时才启动。

## 从模板开始

在仓库根目录运行以下命令。需要 Node 20 或以上；构建 Peregrine 后，CLI 默认使用 `target/debug/peregrine`，也可用 `PEREGRINE_BIN` 指定二进制。以下示例不会修改现有对话或设置。

```sh
cargo build -p peregrine
work=$(mktemp -d)
node script/peregrine-plugin.mjs new "$work/hello" example.hello
node script/peregrine-plugin.mjs validate "$work/hello"
node script/peregrine-plugin.mjs run "$work/hello" --trust-local-code command hello '{}'
node script/peregrine-plugin.mjs pack "$work/hello" "$work/hello.tar"
```

`new` 的模板带本地 SDK，无需下载 npm 包。`validate` 和 `pack` 不执行插件：清单、主入口和 `files` 中列出的模块、资源一起校验，输出文件清单和内容摘要。`pack` 可在命令后追加文件，只用于这次打包；不带额外参数时，校验与打包得到相同摘要。同一份内容可重复打出相同 `.tar`，不会自动收录 `.env` 或其他未列出的文件，也不会覆盖旧包。应用当前从文件夹安装，可把发行包解开到独立目录，再选择那个目录。

`run` 必须显式写 `--trust-local-code`；它使用临时宿主数据目录，每次运行不会复用上一次 CLI 的计数。仓库中的 [本地计数器](../examples/plugins/trusted-worker/) 自带 SDK，适合就地运行或复制到目标目录后安装：

```sh
node script/peregrine-plugin.mjs run examples/plugins/trusted-worker --trust-local-code command increment '{"amount":2}'
node script/peregrine-plugin.mjs run examples/plugins/trusted-worker --trust-local-code hook '一条合成测试消息'
```

## 改一行，自动再跑一次

```sh
node script/peregrine-plugin.mjs watch "$work/hello" --trust-local-code command hello '{}'
```

`watch` 会运行一次指定命令（也可改为 `hook '测试消息'`），随后只监听**清单、主入口和 `files` 所列文件**。两次扫描内容一致才换到新进程，未声明文件的改动不会触发。终端用 JSON 行报告 `watching`、`reload`、`result`、`error` 或 `blocked`。保存坏代码只报告错误，修好会重跑；若提示入口无效，也可先用 `node --check` 检查对应 `.mjs`。

同一轮 `watch` 内，插件自己的临时存储在重载中保留，退出后删除。插件 ID、能力或钩子声明变更时不会执行该版本；撤回变更可继续，确实需要变更就先核对再重开 `watch`。按 Ctrl+C 退出。**它不注册到应用，不读取真实对话，也不改已安装的插件**；普通安装仍用审批过的快照更新。

桌面侧已经复用同一开发宿主。打开「设置 → 插件 → 调试本地插件」；桌面只在你明确点击后才运行，保存文件仅重载。见 [桌面调试与验收记录](PLUGIN_DESKTOP_DEV.md)。

Worker 清单由宿主提供 [JSON Schema](../sdk/typescript/worker-manifest.schema.json) 和 [TypeScript 类型](../sdk/typescript/index.d.ts)。若让 Agent 帮忙写插件，可用仓库里的 [Peregrine 插件编写技能](../.agents/skills/peregrine-plugin-author/SKILL.md)。

## 能力与限制

| 清单能力 | 宿主方法 |
|---|---|
| `storage:own` | `storage.get`、`storage.set`，按插件 ID 隔离宿主数据 |
| `settings:own` | `settings.get`，只读本插件设置 |
| `notifications` | `notifications.show`，从应用运行时显示通知；从开发命令运行时在 JSON 结果里回传 |

- `host.has(method)` 适合判断某项功能能不能用：返回 `true` 需要宿主实现、插件声明、宿主实际授予三项同时满足。调用了已实现但未授权的接口返回 `capability_denied`；未实现的方法返回 `method_not_found`。本地 `run` 明确授信后使用清单声明的能力；应用中必须确认全部申请的宿主能力，观察型钩子的授权独立、默认关闭。程序不会运行安装脚本，但 Worker 自身仍是你信任的本机代码。
- 第一批扩展点只有命令与观察型 `prompt.before`。钩子只收到这次传入的纯文本，不能改写或拦截。没有文件、网络、密钥、Agent、电脑控制等**宿主 API**。权限只管这些宿主接口，不限制插件直接调用 Node/操作系统；**不是系统沙箱，只运行信任的本机代码**。
- 宿主按需启动进程，单插件串行执行，含排队最多 4 个调用；命令 60 秒，发送前处理所有 Worker 观察钩子的总时限最多 2 秒，单帧 8 MiB，空闲 10 分钟停止进程。传输故障结束该进程，等待退避后才会在下次使用时重建；连续三次异常停止重试。
- stdio 逐行传输 JSON-RPC，stdout 留给协议，宿主不转发插件 stderr。SDK 本地 npm 包已验证安装和导入，尚未发布到注册表。Worker 仅支持本地安装。
- Worker API `^1.7` 按 `network`、`process` 授权控制联网和运行程序。为兼容旧插件，`^1.6` 及更早版本默认具备这两项权限。macOS 和 Linux arm64 已实测，Windows 尚待运行验收。详见[平台与权限说明](M6_DESIGN.md#4-p-11worker-系统级沙箱)。

## 离线验收

```sh
cargo test -p peregrine_plugin_api
cargo test -p peregrine --features ui-test
cargo test -p peregrine --features ui-test real_worker_ -- --ignored
target/debug/peregrine --plugin-worker-types | cmp - sdk/typescript/index.d.ts
target/debug/peregrine --plugin-worker-schema | cmp - sdk/typescript/worker-manifest.schema.json
node script/test-plugin-dev.mjs
```

`real_worker_` 使用实际 Node 进程验证命令、钩子、能力拒绝、崩溃隔离和协议限额。CLI 测试覆盖打包后解包运行、改代码重载、权限变更暂停和退出清理。不调用模型。
