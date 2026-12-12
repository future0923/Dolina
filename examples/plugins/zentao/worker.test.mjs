import { spawn } from "node:child_process";
import { once } from "node:events";
import { createInterface } from "node:readline";
import { test } from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { createHash } from "node:crypto";
import { createServer } from "node:http";

const here = file => fileURLToPath(new URL(file, import.meta.url));

test("Independent ZenTao connection scopes only My Work and reads closed records by kind and ID", async t => {
  const { zentao } = await import("./main.mjs");
  const pending = { id: 41, title: "指派给我", status: "active", assignedTo: "qa" };
  const bug = { id: 42, title: "已关闭的 Bug", status: "closed", assignedTo: "someone-else", steps: "<p>复现步骤</p>" };
  const task = { id: 42, name: "编号相同的任务", status: "closed", execution: 19, assignedTo: "someone-else", desc: "任务内容" };
  const story = { id: 42, title: "编号相同的需求", type: "story", status: "closed", product: 20, spec: "需求内容", verify: "验收要求" };
  const cookie = "zentaosid=fixture_session_123";
  const session = cookie.replaceAll("_", "-");
  const methods = [];
  const server = createServer(async (request, response) => {
    methods.push([request.method, request.url]);
    const reply = data => response.end(JSON.stringify({ status: "success", data: JSON.stringify(data) }));
    if (request.url === "/zentao/api-getsessionid.json") return reply({ sessionName: "zentaosid", sessionID: session.split("=")[1] });
    if (request.headers.cookie !== session) { response.writeHead(401); return response.end(); }
    if (request.url === "/zentao/user-refreshRandom.html") return response.end("12345");
    if (request.url === "/zentao/user-login.html" && request.method === "POST") {
      const parts = [];
      for await (const chunk of request) parts.push(chunk);
      const form = new URLSearchParams(Buffer.concat(parts).toString());
      const hash = text => createHash("md5").update(text).digest("hex");
      const valid = form.get("account") === "qa" && form.get("password") === hash(hash("secret") + "12345");
      return response.end(JSON.stringify({ result: valid ? "success" : "fail" }));
    }
    if (request.url.startsWith("/zentao/my-work-bug-")) return reply({ bugs: { 41: pending, 42: bug } });
    if (request.url.startsWith("/zentao/my-work-task-")) return reply({ tasks: [] });
    if (request.url.startsWith("/zentao/my-work-story-")) return reply({ stories: [] });
    if (request.url === "/zentao/bug-view-42.json") return reply({ bug });
    if (request.url === "/zentao/task-view-42.json") return reply({ task });
    if (request.url === "/zentao/story-view-42.json") return reply({ story });
    response.writeHead(404);
    return response.end();
  });
  server.listen(0, "127.0.0.1");
  t.after(() => server.close());
  await once(server, "listening");
  const connection = { url: `http://127.0.0.1:${server.address().port}`, account: "qa", secret: "secret" };
  await assert.rejects(zentao.list({ ...connection, secret: "wrong" }), /zentao_login_failed/);
  assert.deepEqual((await zentao.list(connection)).map(item => item.id), ["41"]);
  for (const [kind, expected] of [["bug", "复现步骤"], ["task", "任务内容"], ["story", "需求内容"]]) {
    const detail = await zentao.get(connection, { kind, id: "42" });
    assert.equal(detail.kind, kind);
    assert.equal(detail.status, "已关闭");
    assert.equal(detail.sections[0][1], expected);
    assert.equal(detail.resolve, undefined);
    assert.equal(detail.path, `/zentao/${kind}-view-42.html`);
  }
  await assert.rejects(zentao.get(connection, { kind: "task", id: "99" }), /zentao_request_failed/);
  await assert.rejects(zentao.write(connection, {}), /read_only/);
  await assert.rejects(zentao.write({ ...connection, allowWrite:true, writeBug:"42" }, { kind:"bug", id:"41" }), /read_only/);
  assert.ok(methods.every(([method, url]) => method === "GET" || url === "/zentao/user-login.html"));
});

test("ZenTao Worker looks up same-number items, reports permissions, reads images and offers no writes", { timeout: 15000 }, async t => {
  const server = spawn(process.execPath, [here("./mock-server.mjs")], { stdio: ["ignore", "pipe", "inherit"] });
  t.after(() => server.kill());
  const listen = createInterface({ input: server.stdout });
  const [port] = await once(listen, "line");
  listen.close();
  const url = `http://127.0.0.1:${port}`;
  const worker = spawn(process.execPath, [here("./main.mjs")], { stdio: ["pipe", "pipe", "inherit"] });
  t.after(() => worker.kill());
  const lines = createInterface({ input: worker.stdout })[Symbol.asyncIterator]();
  const connection = { url, account: "qa", secret: "qa-secret" };
  let next = 0;
  const rpc = async (method, params) => {
    const id = next++;
    worker.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
    const frame = JSON.parse((await lines.next()).value);
    assert.equal(frame.id, id);
    return frame;
  };
  const call = (method, task, options = connection) => rpc(method, { source: "zentao", connection: options, task });
  const count = async () => (await (await fetch(url + "/__count")).json()).writes;
  const bug = { id: "4812", kind: "bug" };
  await rpc("initialize", { protocolVersion: 1, api: "1.5" });
  assert.equal((await call("tasks.list", null, { ...connection, secret: "wrong" })).result.connectionError, "login");
  const list = (await call("tasks.list")).result;
  assert.deepEqual(new Set(list.map(issue => issue.kind)), new Set(["bug", "task", "story"]));
  assert.equal(list.length, 4);
  assert.ok(!list.some(issue => issue.id === "4800"));
  const detail = (await call("tasks.get", bug)).result;
  assert.equal(detail.sections[1][1], "3 分钟后超时，峰值内存 3 GB");
  assert.equal(detail.resolve, undefined);
  assert.deepEqual(detail.screenshots, [{ id: "612", name: "导出超时截图.png" }]);
  const picture = (await call("tasks.image", { ...bug, image: "612" })).result;
  assert.equal(Buffer.from(picture.data, "base64").subarray(1, 4).toString(), "PNG");
  assert.ok((await call("tasks.image", { ...bug, image: "613" })).error);
  const sameNumber = (await call("tasks.lookup", { id: "588", kinds: ["bug", "task", "story"] })).result;
  assert.deepEqual(sameNumber.map(item => item.kind || item.issue), ["bug", "task", "missing"]);
  assert.ok(sameNumber.slice(0, 2).every(item => item.status === "已关闭"));
  assert.deepEqual((await call("tasks.lookup", { id: "701", kinds: ["bug"] })).result, [{ issue: "denied" }]);
  assert.equal(await count(), 0);
  await fetch(url + "/__offline", { method: "POST" });
  assert.equal((await call("tasks.list")).result.connectionError, "network");
  await fetch(url + "/__offline", { method: "POST" });
  assert.ok((await call("tasks.write", { ...bug, assignedTo: "reporter", note: "拒绝写回" })).error);
  assert.equal(await count(), 0);
  const enabled = { ...connection, allowWrite: true };
  const current = async () => (await call("tasks.get", bug, enabled)).result;
  const draft = { ...bug, status: detail.status, updated: detail.updated, note: "验证完成", operation: "comment" };
  assert.deepEqual((await current()).resolve.builds, [["trunk","主干"],["8","0.9.1"]]);
  assert.equal((await call("tasks.write", draft, enabled)).result.applied, true);
  assert.match((await call("tasks.write", draft, enabled)).result.rejected, /变更/);
  const resolve = { ...draft, updated: (await current()).updated, operation: "resolve", resolution: "duplicate", build: "8" };
  assert.match((await call("tasks.write", resolve, enabled)).result.rejected, /编号/);
  assert.equal((await call("tasks.write", { ...resolve, duplicate: "4790" }, enabled)).result.applied, true);
  const resolved = await current();
  assert.equal(resolved.status, "已解决");
  assert.equal((await call("tasks.write", { ...draft, status: resolved.status, updated: resolved.updated, operation: "activate" }, enabled)).result.applied, true);
  assert.equal((await current()).status, "激活");
  assert.equal(await count(), 3);
});
