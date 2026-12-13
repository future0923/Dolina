# 示例记忆服务

一个单文件的 `memory` MCP 服务，用来演示 [可替换记忆后端](../../../docs/MEMORY_BACKEND_DESIGN.md)。它实现了 Peregrine 要求的三个工具：

- `memory_search`：每条记忆一行 `[id] kind, 位置, 日期: 正文`，最后一行 `(looked in: …)`。
- `memory_save`：保存，或合并同一条；带 `id` 时修改那条。
- `memory_forget`：按 id 忘掉。

`memory_context` 由 Peregrine 回答，服务不用实现。

## 安装

1. 「设置 → 插件 → 从文件夹或 git 安装」，选择本目录。
2. 确认安装清单里的 `memory` 服务（`python3 server.py`）。
3. 到「设置 → MCP 服务」给 `memory` 打开写操作，保存和忘记才会出现。

启用后，覆盖范围内的内置记忆整块让位：不注入摘要、不挂 `peregrine-memory`、「记住：」和自动提炼都停。关掉服务，下一条消息起回到内置记忆，内置数据一直在。

## 存储

默认写到 `~/.peregrine-memory-example.json`。Peregrine 以当前项目的文件夹作为服务的工作目录，所以 `scope: project` 的记忆按这个目录区分。测试时用 `python3 server.py --store /tmp/…/memories.json` 换一个文件。

服务只支持 `project` 和 `global` 两种范围，不支持只给某个 Agent 的记忆。
