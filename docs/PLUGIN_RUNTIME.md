# Peregrine JavaScript 工具插件（API v1）

本文记录旧 JS 工具协议。原生清单 `peregrine-plugin.json` 的顶层 `runtime.node` 用于选择 Worker 和本机 MCP 服务的解释器，见[宿主运行时管理](PLUGIN_NODE_RUNTIME.md)。

## 从 Magpie 借哪些机制

参考 Magpie `v0.1.5860`：[`host.go:startOn`](https://github.com/yetone/magpie/blob/v0.1.5860/internal/plugin/host.go#L1187) 启动 Bun 宿主；[`host.js:loadPlugins`](https://github.com/yetone/magpie/blob/v0.1.5860/internal/plugin/host.js#L1674) 并行加载插件、收集 hooks 和工具；[`tools.go:RunTool`](https://github.com/yetone/magpie/blob/v0.1.5860/internal/plugin/tools.go#L63) 用插件标识和工具名转发调用；[`library/plugin_tools.go`](https://github.com/yetone/magpie/blob/v0.1.5860/internal/library/plugin_tools.go#L170) 将它们接进 MCP。

Peregrine 同样把宿主和 Agent 分开，也复用自己的 MCP 路由。但 **安装和列工具时不执行 JS；只有获准的工具调用才执行代码**。除自有 API v1，也支持下文的 Magpie 工具包受限兼容；不是通用 Bun/npm/OpenCode 宿主，不加载 provider/auth/search/gateway hooks、子 Agent 或任意模块。已有 Claude/Codex 插件导入方式不变；其可执行的本机 MCP 命令仍是另一类能力，不受这里的 JS API 限制。

## 写一个工具

在 `.codex-plugin/plugin.json` 或 `.claude-plugin/plugin.json` 已有清单上，加一个 `peregrine.runtime`：

```json
{
  "name": "hello-tools",
  "version": "1.0.0",
  "peregrine": {
    "runtime": {
      "api": 1,
      "entry": "index.mjs",
      "tools": [
        {
          "name": "hello",
          "description": "Return a greeting",
          "readOnly": true,
          "inputSchema": { "type": "object", "properties": { "name": { "type": "string" } } }
        }
      ]
    }
  }
}
```

把入口文件放在插件根目录（与格式目录同级）。可以返回 JSON 值或者一个最终产出 JSON 值的 Promise；需要在 `invoke` 手动验证参数，`inputSchema` 用来描述 MCP 工具参数。

```js
export function invoke(tool, { name = "Peregrine" }) {
  if (tool !== "hello" || typeof name !== "string") throw new TypeError("Invalid input");
  return { greeting: `Hello, ${name}` };
}
```

可安装的完整示例：[Text Tools](../examples/plugins/text-tools/)。设置里的「插件 → 从文件夹或 git 安装」读清单、确认安装。之后在「MCP 服务」看到 `pg-text-tools`，或在开启合并时经 `tool_search` 找到 `pg-text-tools.make_slug`。不需要单独安装运行时。已启动的 Agent 下次安全重启阶段时按新的扩展清单加载。

## 安装 Magpie Calc 原包

在插件页现有的安装来源框填 `npm:@magpie-community/tools-calc@0.1.0`，检查清单后确认；也可以选择同一 npm 发行包解包后的本地目录。该包是 [Magpie 社区面向 Agent 发布的 Calc 插件](https://github.com/magpie-community/plugins#tools-for-every-agent)，不是 Peregrine 重写的样例。它的工具工厂和两个 JS 文件均按原版执行。

- 来源固定到 npm 的 0.1.0 压缩包，校验 SHA-512；只读出指定的普通文件，不跑 npm scripts，不安装依赖。加载本地包时也检查版本与两个 JS 文件的 SHA-256。
- 宿主调用原版 `CalcTools()`，取其 `tool[name].execute(args)`。静态预览只开放 `eval` 和 `convert`；`date` 依赖 Intl 时区功能，未开放。运行时只在内存里解析锁定的 `./calc.mjs` 导入，不给插件文件、网络、Shell 或 Node/Bun API。
- 安装后服务名为 `pg-magpie-calc`；Pi 直接看到 `mcp__pg_magpie_calc__eval` 和 `mcp__pg_magpie_calc__convert`，在询问模式仍按普通调用确认，不走代码模式。修改、停用和作用域由 Peregrine 的原有 MCP 网关控制。

## 边界和生命周期

- 安装只读取依赖项与源码，不执行入口、不跑安装脚本。确认后复制版本快照，为清单和入口计算并保存 SHA-256；宿主启动时核对快照。更新、回退通过现有清单确认流程。停用插件后，MCP 网关拒绝该插件的新调用。
- 清单给每个插件生成一个自己的 MCP 服务 `pg-<name>`，按项目隔离宿主。最多声明 32 个工具；工具名冲突会被拒绝。出错不重放；空闲回收复用 MCP 进程池。限制工具、项目范围、只读模式、逐次写审批和停止都沿用 MCP 网关；未标 `readOnly` 的工具默认不开放。
- 宿主是 Peregrine 自己的子进程，启动时不继承环境变量。JS 没有宿主提供的文件、网络、系统命令、密钥、模块加载或后台持久状态 API。每次调用新建 QuickJS 实例，不能从上一个调用或同项目另一条对话读取 JS 全局变量。这个边界不是 OS 级沙箱；不要把任意来源的程序当成可信插件。
- JS 内存 32 MiB、栈 512 KiB、执行预算 1 秒，MCP 父进程 3 秒后兜底终止失去响应的宿主；入口最大 256 KiB，单次结果最大 128 KiB。JS 抛错、超时或结果无法序列化均作为 MCP 工具失败返回，不记录工具参数。

## 复现验收

常规测试覆盖实际 JS 执行、Promise、隔离、超时、资源边界和快照篡改。以下测试用真实应用二进制，经桥接子进程和独立插件宿主跑示例插件；不会调用聊天模型：

```sh
cargo build --locked -p peregrine
PEREGRINE_PLUGIN_TEST_BINARY="$PWD/target/debug/peregrine" \
  cargo test --locked -p peregrine installed_plugin_runs_through_packaged_mcp_bridge_and_worker \
  -- --ignored --nocapture
```

macOS 验收中，在独立的应用数据目录里从界面安装了 Text Tools 1.0.0，并用安装后快照通过宿主的 `tools/call` 把 `发布说明 · Build ＃４２` 转成 `{"slug":"发布说明-build-42"}`。通过由主工作区最终构建的 MCP 桥接和插件子进程复测：独立服务、合并路由都返回同一结果，停用后拒绝调用。主工作区常规测试 173 项通过、11 项跳过（其中插件进程级用例单独显式执行并通过）。全程没有调用聊天模型或改动用户的 Agent 配置。

Magpie 兼容验收另用 **真实 Pi 1.7.0 + 当前配置的 `magpie/qoder/dfmodel`**。安装来自 npm 的 Calc 原包，在隔离的 Peregrine 对话里只批准了指定的计算工具调用。Peregrine 的网关日志有一条成功的 `pg-magpie-calc/eval`（29 ms），工具和 Pi 的最终回答都返回 `170141183460469231731687303715884105745/97`（表达式 `(2^127+17)/97`）。可选回归用例为 `real_pi_calls_magpie_calc`，用原生 Pi RPC 和真实模型，不是模拟。单位转换 `0.1 °C → 32.18 °F` 与拒绝 `date` 另用本地宿主离线验证。未改动 Magpie 或用户的 Pi 配置。
