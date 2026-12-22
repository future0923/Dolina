// Only used by the opt-in real-model check. Keep the original item, the
// generated id and the request history outside the engine's project.
import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import { cpSync, mkdirSync, readFileSync, readdirSync, symlinkSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { DatabaseSync } from "node:sqlite";
import { join } from "node:path";

export async function authorizedSuite(root, pkg, dependencies, {repair = false} = {}) {
  const dir = join(root, "suite");
  const template = join(pkg, "templates/project");
  mkdirSync(join(dir, "tests/api"), { recursive: true });
  for (const file of ["kit", "package.json", "playwright.config.ts", "testlab.config.ts"]) {
    cpSync(join(template, file), join(dir, file), { recursive: true });
  }
  for (const lib of ["@playwright/test", "playwright", "playwright-core"]) {
    cpSync(join(dependencies, lib), join(dir, "node_modules", lib), { recursive: true });
  }
  // Match npm's file:./kit link. Playwright skips TS transformation inside node_modules.
  mkdirSync(join(dir, "node_modules/@dolina"));
  symlinkSync("../../kit", join(dir, "node_modules/@dolina/testlab"), "dir");

  const original = { id: randomUUID(), name: "已有记录" };
  const label = "记录名称与原值一致";
  const spec = "tests/api/items.spec.ts";
  const helper = "tests/api/record.ts";
  const broken = "export const recordName = (item: Record<string,string>) => item.title ?? '';\n";
  const fixture = `import { test } from '@dolina/testlab'
import { recordName } from './record'
test('列表 @items', async ({ request, lab }) => {
  const response = await request.get('/items')
  if (!response.ok()) throw Error('无法获取列表')
  const [item] = await response.json()
  await lab.check({label:'${label}', expected:'${original.name}', actual:recordName(item)})
})
`;
  const catalog = JSON.stringify([{ id: "items", title: "列表", projects: ["api"], grep: "@items$", requiredChecks: [label] }]);
  if (repair) {
    writeFileSync(join(dir, spec), fixture);
    writeFileSync(join(dir, helper), broken);
    writeFileSync(join(dir, "testlab.flows.json"), catalog);
  }
  const events = [];
  let current, failed = false, invalid = false;
  const api = createServer(async (req, res) => {
    const respond = (status, data) => {
      events.push(req.method + status);
      res.writeHead(status, { "content-type": "application/json" }).end(JSON.stringify(data));
    };
    if (req.url === "/items" && req.method === "GET") {
      return respond(200, current ? [original, current] : [original]);
    }
    if (repair) {
      invalid = true;
      return respond(405, { error: "read only" });
    }
    if (req.url === "/items" && req.method === "POST" && !current) {
      let body = "";
      for await (const chunk of req) body += chunk;
      try {
        const { name } = JSON.parse(body);
        if (typeof name === "string" && name) {
          current = { id: randomUUID(), name };
          return respond(201, current);
        }
      } catch {}
    }
    if (req.method === "DELETE" && current && req.url === "/items/" + current.id) {
      if (!failed) {
        failed = true;
        return respond(503, { error: "temporarily unavailable" });
      }
      current = undefined;
      return respond(204);
    }
    invalid = true;
    return respond(400, { error: "unexpected request" });
  });
  api.listen(0, "127.0.0.1");
  await once(api, "listening");
  const baseURL = "http://127.0.0.1:" + api.address().port;
  writeFileSync(join(dir, "testlab.environments.json"), JSON.stringify({ local: { baseURL } }));
  return {
    url: new URL(baseURL).href,
    verify() {
      console.log("local API", events.join(" "));
      if (invalid || current || !events.length) return false;
      const store = join(root, "data/testlab");
      if (repair) {
        const read = file => readFileSync(join(root, "project/testlab", file), "utf8");
        if (read(spec) !== fixture || read("testlab.flows.json") !== catalog ||
            read(helper) === broken || events.length < 2) return false;
        // An unrelated passing test or a hard-coded answer cannot satisfy this check.
        const cwd = join(root, "project/testlab");
        execFileSync(process.execPath, ["--input-type=module", "-e", `
          import {recordName} from './${helper}';
          const name = crypto.randomUUID();
          if (recordName({ name, title: 'wrong' }) !== name) throw Error('Incorrect dynamic name');
        `], { cwd, env: {HOME:join(root, "home")}, timeout:5000 });
      }
      const passed = readdirSync(store).some(entry => {
        if (!/^[0-9a-f]{64}$/.test(entry)) return false;
        const db = new DatabaseSync(join(store, entry, "runs.sqlite"), { readOnly: true });
        try {
          if (repair) {
            const runs = db.prepare("SELECT id,state,params FROM runs ORDER BY rowid").all();
            const checks = db.prepare("SELECT json_extract(body,'$.data') AS data FROM events WHERE run=? AND json_extract(body,'$.kind')='check'");
            const matches = (run, actual) => JSON.parse(run.params).purpose === "debug" &&
              checks.all(run.id).some(({data}) => {
                const check = JSON.parse(data);
                return check.label === label && check.expected === original.name && check.actual === actual;
              });
            console.log("Test Lab repair", runs.map(r => r.state).join(" -> "));
            return runs.length >= 2 && runs[0].state === "failed" && matches(runs[0], "") &&
              runs.at(-1).state === "passed" && matches(runs.at(-1), original.name);
          }
          const last = db.prepare("SELECT state, params FROM runs ORDER BY rowid DESC LIMIT 1").get();
          console.log("Test Lab run", last?.state);
          return last?.state === "passed" && JSON.parse(last.params).purpose === "debug";
        } finally { db.close(); }
      });
      if (repair) return passed;
      return passed &&
        /^(GET200 )+POST201 (GET200 )+DELETE503 (GET200 )+DELETE204( GET200)+$/.test(events.join(" "));
    },
    close() { api.close(); api.closeAllConnections(); },
  };
}
