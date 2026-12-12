import { createServer } from "node:http";
import { appendFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { mockScreenshot } from "./mock-screenshot.mjs";

const account = { account: "qa", realname: "验收账号" };
const reporter = { account: "reporter", realname: "李想" };
const bug = { id: 4812, product: 1, title: "导出 200 万行 CSV 超时", severity: 2, pri: 2, module: "导出",
  assignedTo: account, openedBy: reporter, openedBuild: "0.9.0", status: "active", lastEditedDate: "2026-12-08 09:40",
  steps: "<p>[步骤]导出 200 万行 CSV</p><p>[结果]3 分钟后超时，峰值内存 3 GB</p><p>[期望]导出完成，内存保持稳定</p>",
  files: [{ id: 612, title: "导出超时截图.png", extension: "png", url: "file-read-612.html" }],
  actions: [{ date: "12-06 18:20", actor: "李想", action: "指派给你" }] };
const task = { id: 311, execution: 7, name: "结果表改用虚拟滚动", assignedTo: account, status: "doing", desc: "只渲染可见行。" };
const story = { id: 58, product: 1, title: "导出支持 Parquet 格式", assignedTo: account, status: "active", spec: "支持直接导出。" };
const second = { ...bug, id: 4790, title: "窄窗下导出按钮被遮挡", severity: 3, steps: "<p>打开窄窗</p>", files: [] };
const other = { ...bug, id: 4800, title: "不属于当前账号", assignedTo: reporter };
let writes = 0;
let offline = false;
const server = createServer(async (request, response) => {
  const reply = (value, code = 200) => {
    response.writeHead(code, { "Content-Type": "application/json" });
    response.end(JSON.stringify(value));
  };
  const path = new URL(request.url, "http://127.0.0.1").pathname;
  if (path === "/__count") return reply({ writes });
  if (path === "/__offline" && request.method === "POST") {
    offline = !offline;
    return reply({ offline });
  }
  if (offline) return reply({ error: "offline" }, 503);
  const session = "mock-zentao-session";
  const legacy = data => reply({ status: "success", data: JSON.stringify(data) });
  if (path === "/api-getsessionid.json") return legacy({ sessionName: "zentaosid", sessionID: session });
  if (request.headers.cookie === `zentaosid=${session}`) {
    if (path === "/__writeback_fixture") {
      if (request.method === "GET") return reply({ protocol: "peregrine-mock-writeback-v1", builds: [["trunk","主干"],["8","0.9.1"]] });
      if (request.method !== "POST") return reply({}, 405);
      const data = new URLSearchParams((await read(request)).toString());
      const record = [bug, second, other].find(item => String(item.id) === data.get("id"));
      if (!record || data.get("updated") !== record.lastEditedDate || data.get("status") !== ({active:"激活", resolved:"已解决", closed:"已关闭"})[record.status]) return reply({ rejected: "记录已变更，请重新读取" });
      const op = data.get("operation");
      if (op === "resolve" && record.status === "active") {
        if (!["trunk", "8"].includes(data.get("build")) || !["fixed","bydesign","duplicate","notrepro","postponed","willnotfix"].includes(data.get("resolution"))
            || data.get("resolution") === "duplicate" && ![bug, second, other].some(item => item !== record && String(item.id) === data.get("duplicate"))) return reply({ rejected: "解决版本、方案或重复 Bug 编号无效" });
        record.status = "resolved";
        record.resolution = data.get("resolution");
        record.resolvedBuild = data.get("build");
      } else if (op === "activate" && record.status !== "active") record.status = "active";
      else if (op !== "comment") return reply({ rejected: "当前状态不支持此操作" });
      record.lastEditedDate = new Date().toISOString();
      record.actions = [...record.actions, { date: record.lastEditedDate, actor: account.account, action: op, comment: data.get("note") }];
      writes++;
      return reply({ applied: true });
    }
    if (path === "/user-refreshRandom.html") return response.end("12345");
    if (path === "/user-login.html" && request.method === "POST") {
      const body = new URLSearchParams((await read(request)).toString());
      const md5 = value => createHash("md5").update(value).digest("hex");
      return reply({ result: body.get("account") === "qa" && body.get("password") === md5(md5("qa-secret") + "12345") ? "success" : "fail" });
    }
    if (path.startsWith("/my-work-bug-")) return legacy({ bugs: [bug, second, other] });
    if (path.startsWith("/my-work-task-")) return legacy({ tasks: [task] });
    if (path.startsWith("/my-work-story-")) return legacy({ stories: [story] });
    if (path === "/bug-view-4812.json") return legacy({ bug, actions: bug.actions });
    if (path === "/bug-view-4790.json") return legacy({ bug: second });
    if (path === "/bug-view-588.json") return legacy({ bug: { ...other, id: 588, files: [], title: "已关闭的登录 Bug", status: "closed" } });
    if (path === "/task-view-588.json") return legacy({ task: { ...task, id: 588, name: "其他执行的已关闭任务", status: "closed" } });
    if (path === "/task-view-311.json") return legacy({ task });
    if (path === "/story-view-58.json") return legacy({ story });
    if (path === "/bug-view-701.json") return reply({}, 403);
    if (path === "/file-read-612.html") {
      response.writeHead(200, { "Content-Type": "image/png" });
      return response.end(mockScreenshot());
    }
    return reply({ error: "not found" }, 404);
  }
  if (path === "/api.php/v1/tokens" && request.method === "POST") {
    const body = JSON.parse(await read(request));
    return body.account === "qa" && body.password === "qa-secret" ? reply({ token: "qa-token" }) : reply({ error: "wrong credentials" }, 401);
  }
  if (request.headers.token !== "qa-token") return reply({ error: "unauthorized" }, 401);
  switch (path) {
    case "/file-read-612.html":
      response.writeHead(200, { "Content-Type": "image/png" });
      return response.end(mockScreenshot());
    case "/api.php/v1/products/1/bugs": return reply({ total: 3, bugs: [bug, second, other] });
    case "/api.php/v1/products/1/stories": return reply({ total: 1, stories: [story] });
    case "/api.php/v1/executions/7/tasks": return reply({ total: 1, tasks: [task] });
    case "/api.php/v1/bugs/4812": return reply(bug);
    case "/api.php/v1/bugs/4790": return reply(second);
    case "/api.php/v1/stories/58": return reply(story);
    case "/api.php/v1/tasks/311": return reply(task);
    case "/api.php/v1/bugs/4812/resolve": {
      if (request.method !== "POST" || bug.status !== "active") return reply({ error: "already resolved" }, 409);
      const body = JSON.parse(await read(request));
      if (body.resolution !== "fixed" || body.assignedTo !== "reporter" || !body.comment) return reply({ error: "bad payload" }, 400);
      if (process.argv[3]) appendFileSync(process.argv[3], JSON.stringify(body) + "\n", { mode: 0o600 });
      writes++;
      Object.assign(bug, { status: "resolved", resolution: body.resolution, assignedTo: reporter });
      return reply(bug);
    }
    default: return reply({ error: "not found" }, 404);
  }
});

async function read(request) {
  const chunks = [];
  for await (const chunk of request) chunks.push(chunk);
  return Buffer.concat(chunks);
}

server.listen(Number(process.argv[2] || 0), "127.0.0.1", () => console.log(server.address().port));
