// Offline Pi history for the real Test Lab desktop. With a fresh isolated
// DOLINA_DATA_DIR containing isolated-test, install the staged plugin, run
// node dev/inspect-card-fixture.mjs, then open mall > 更新收藏用例.
// Only replay data is generated. No model, service or shell command is run.
import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync, realpathSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const data = realpathSync(process.env.DOLINA_DATA_DIR);
if (!statSync(join(data, "isolated-test"), { throwIfNoEntry: false })?.isFile()
    || existsSync(join(data, "projects.json")) || existsSync(join(data, "conversations"))) {
  throw Error("请使用包含 isolated-test 标记且没有项目与会话的隔离目录");
}
const save = (path, body) => writeFileSync(path, body, { flag: "wx" });
const [cwd, ios, android, legacy] = ["mall", "mall-ios", "mall-android", "mall-legacy"].map(name => {
  const dir = join(data, name);
  mkdirSync(dir);
  return dir;
});
save(join(data, "projects.json"), JSON.stringify([[cwd, { extra_dirs: [ios, android, legacy] }]]));

const dirs = [
  { name: "mall", role: "主目录 · 测试代码 `testlab/`", detail: "main · `5f0c2e1`" },
  { name: "mall-ios", role: "iOS · `MallApp.xcworkspace`", detail: "main · `a1b2c3d`" },
  { name: "mall-android", role: "Android · `app`", detail: "测试 release/2.1 · `3018ec4`\n本地 develop · `9e8f7a6`" }
];
const ready = {
  title: "项目 · mall · 3 个目录", status: { tone: "done", text: "已记住" },
  dirs, note: "测试分支按项目和平台记住，本地分支不变"
};
const pending = {
  title: "项目 · mall · 4 个目录", status: { tone: "pending", text: "Android 有 2 个工程" },
  dirs: [...dirs.slice(0, 2), ...[android, legacy].map((directory, i) => ({
    name: i ? "mall-legacy" : "mall-android", role: "Android · `app`", detail: i ? "legacy · `77c3a10`" : "develop · `9e8f7a6`",
    action: { kind: "call", tool: "source_bind", label: "用于 Android", arguments: { platform: "android", directory } }
  }))], note: "选一次，按项目记住"
};

const id = randomUUID(), native = randomUUID(), start = Date.now() - 20_000;
const folder = join(data, "conversations", id), path = join(folder, "history.jsonl");
const rows = [{ type: "session", version: 3, id: native, cwd, timestamp: new Date(start).toISOString() }];
function message(role, content, details = {}) {
  const timestamp = start + rows.length * 500;
  rows.push({
    type: "message", id: randomUUID(), parentId: rows.length === 1 ? null : rows.at(-1).id,
    timestamp: new Date(timestamp).toISOString(),
    message: { role, timestamp, content: typeof content === "string" ? [{ type: "text", text: content }] : content, ...details }
  });
}
function call(name, args, output, durationMs) {
  const toolCallId = randomUUID();
  message("assistant", [{ type: "toolCall", name, id: toolCallId, arguments: args }], { stopReason: "toolUse" });
  message("toolResult", output, { toolName: name, toolCallId, durationMs, isError: false });
}
const inspect = card => call("mcp__testlab__project_inspect", { draft: true }, JSON.stringify({ project: cwd, card }), 70);
message("user", "这次有哪些 Android 工程可以选？");
inspect(pending);
message("assistant", "有两个 Android 工程可选。");
message("user", "去掉旧工程后，帮我查一下当前项目。");
inspect(ready);
message("assistant", "已识别三个目录，Android 使用 mall-android。");
message("user", "帮我更新 Android 收藏用例，改完再核对一下测试分支。");
inspect(ready);
call("bash", { command: "cd testlab && node --check support/favorites.mjs" }, "", 82);
call("edit", {
  path: "testlab/tests/shared/androidFavorites.ts",
  oldText: "await openList();\nawait removeItem();",
  newText: "await openList();\nawait chooseItem();\nawait removeItem();\nawait verifyList();\nawait restoreItem();"
}, "已更新收藏用例", 100);
call("bash", { command: "cd testlab && node support/favorites.mjs" }, "收藏列表校验通过", 1200);
inspect(ready);
message("assistant", "已更新 Android 收藏用例。测试分支仍是 `release/2.1`，本地分支保持 `develop`。");
mkdirSync(folder, { recursive: true });
save(path, rows.map(row => JSON.stringify(row)).join("\n") + "\n");
save(join(folder, "meta.json"), JSON.stringify({
  version: 1, id, title: "更新收藏用例", cwd, project: cwd, agent: "pi",
  resume: { kind: "provider", id: native, path }, created_at: start, updated_at: rows.at(-1).message.timestamp
}));
console.log(path);
