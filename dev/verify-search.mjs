import { execFileSync, spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { createServer, request } from "node:http";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { configure, endpoints, fixedReply } from "./search-protocols.mjs";
import { inspectRequest, assess } from "./search-acceptance.mjs";

const [engine, ...args] = process.argv.slice(2);
const bundle = args[0] === "--bundle" ? args.splice(0, 2)[1] : null;
if ((bundle !== null && (!["choice", "execute", "binary", "binary-run", "files", "literal", "missing", "explicit"].includes(bundle) || !args.length)) || !Object.hasOwn(endpoints, engine) || args.length && (args.length !== 2 || args[0] !== "--model" || !/^[\w./-]+$/.test(args[1]))) {
  throw new Error("Usage: node dev/verify-search.mjs <pi|codex|claude|opencode> [--bundle choice|execute|binary|binary-run|files|literal|missing|explicit] [--model <Magpie model ID>]");
}
const live = args.length > 0;
const model = args[1] ?? "qoder/offline";
const token = randomBytes(24).toString("hex");
const requests = [];
const read = file => JSON.parse(readFileSync(file, "utf8"));
function magpie() {
  const path = join(homedir(), ".config/opencode/opencode.json");
  if (existsSync(path)) {
    const settings = read(path).providers?.magpie?.settings;
    if (settings?.apiKey) return settings;
  }
  const provider = read(join(homedir(), ".pi/agent/models.json")).providers.magpie;
  return { baseURL: provider.baseUrl, apiKey: provider.apiKey };
}
const config = live ? magpie() : null;
const gateway = live ? new URL(config.baseURL) : null;
if (live && (gateway.protocol !== "http:" || !["127.0.0.1", "localhost"].includes(gateway.hostname)
    || !config.apiKey || gateway.username || gateway.password || !/^\/v1\/?$/.test(gateway.pathname))) {
  throw new Error("Expected a local Magpie gateway with a configured key.");
}

// Only the parent has the real key. The test process receives a temporary
// loopback credential; the relay accepts only this model and this endpoint.
const server = createServer(async (req, res) => {
  try {
    if (req.url === "/v1/models" && req.method === "GET") {
      res.setHeader("content-type", "application/json");
      return res.end(JSON.stringify({ object: "list", data: [{ id: model, object: "model" }] }));
    }
    const url = new URL(req.url, "http://127.0.0.1");
    if (url.pathname !== endpoints[engine] || req.method !== "POST" || req.headers.authorization !== "Bearer " + token) {
      return res.writeHead(403).end();
    }
    const parts = [];
    for await (const bytes of req) parts.push(bytes);
    const raw = Buffer.concat(parts);
    const body = JSON.parse(raw);
    if (body.model !== model) return res.writeHead(400).end();
    const record = inspectRequest(body, engine, bundle);
    requests.push(record);
    if (record.problems.length) console.error("request", record.index + 1, record.problems);
    if (!live) return fixedReply(res, engine, model);
    const headers = { ...req.headers, authorization: "Bearer " + config.apiKey };
    for (const key of ["host", "connection", "transfer-encoding", "accept-encoding"]) delete headers[key];
    if (engine === "codex") headers["x-openai-actor-authorization"] = config.apiKey;
    const upstream = request(gateway.origin + endpoints[engine] + url.search, { method: "POST", headers }, reply => {
      if (reply.statusCode !== 200) record.httpError = reply.statusCode;
      res.writeHead(reply.statusCode, { "content-type": reply.headers["content-type"] ?? "text/event-stream" });
      reply.pipe(res);
    });
    upstream.setTimeout(50000, () => upstream.destroy());
    upstream.on("error", () => {
      record.httpError = 502;
      if (res.headersSent) res.destroy();
      else res.writeHead(502).end();
    });
    res.on("close", () => upstream.destroy());
    upstream.end(raw);
  } catch {
    res.writeHead(400).end();
  }
});

function testBinary() {
  const output = execFileSync("cargo", ["test", "-p", "peregrine", "--features", "ui-test", "--lib",
    "--no-run", "--message-format=json-render-diagnostics"], {
    cwd: fileURLToPath(new URL("..", import.meta.url)), encoding: "utf8", maxBuffer: 16 << 20,
    stdio: ["ignore", "pipe", "inherit"],
  });
  const binary = output.trim().split("\n").map(line => JSON.parse(line))
    .find(row => row.target?.name === "peregrine" && row.profile?.test && row.executable)?.executable;
  if (!binary) throw new Error("Missing Peregrine test binary");
  return binary;
}

function isolate(home, cli) {
  const env = {
    HOME: home, CFFIXED_USER_HOME: home, TMPDIR: join(home, "tmp"), LANG: "en_US.UTF-8",
    PATH: join(home, "bin") + ":/usr/bin:/bin:/usr/sbin:/sbin",
    PEREGRINE_DATA_DIR: join(home, "data"), ["PEREGRINE_" + engine.toUpperCase() + "_BIN"]: cli,
    COMMAND_AGENT: engine, PEREGRINE_SEARCH_CAPTURE: "1",
    XDG_CONFIG_HOME: join(home, ".config"), XDG_CACHE_HOME: join(home, ".cache"),
    XDG_DATA_HOME: join(home, ".local/share"), XDG_STATE_HOME: join(home, ".local/state"),
  };
  for (const dir of ["project/src", "bin", "tmp", "data", ".config/opencode", ".cache", ".local/share", ".local/state"]) {
    mkdirSync(join(home, dir), { recursive: true });
  }
  writeFileSync(join(home, ".isolated-smoke"), "");
  if (bundle) {
    env.PEREGRINE_BUNDLE_TEST = bundle;
    // No background plugin repository clones in the temporary Codex home.
    if (engine === "codex") env.GIT_ALLOW_PROTOCOL = "file";
    const needle = "case_" + randomBytes(8).toString("hex");
    writeFileSync(join(home, "needle"), needle);
    if (bundle === "binary" || bundle === "binary-run") {
      mkdirSync(join(home, "project/sample"));
      writeFileSync(join(home, "project/sample/engine.bin"), Buffer.concat([
        Buffer.alloc(16 << 20), Buffer.from("Allow WebSearch\0" + needle + "\0"),
      ]));
    } else if (bundle === "literal") {
      writeFileSync(join(home, "project/src/check.txt"), "api.v2[beta]=" + needle + "\napiXv2b=decoy\n");
    } else writeFileSync(join(home, "project/src/check.rs"), 'pub const ProbeNeedle: &str = "' + needle + '";\n');
  }
  configure(engine, env, model, token, server.address().port);
  return env;
}

const cli = process.env["PEREGRINE_" + engine.toUpperCase() + "_BIN"] ?? execFileSync("which", [engine], { encoding: "utf8" }).trim();
let binary = testBinary();
const home = realpathSync(mkdtempSync(join(tmpdir(), "pg-search-")));
try {
  if (bundle) {
    const mac = process.platform === "darwin";
    const target = ({arm64:"aarch64", x64:"x86_64"})[process.arch] + (mac ? "-apple-darwin" : "-unknown-linux-musl");
    const root = join(home, "Peregrine Test.app");
    const staged = join(root, mac ? "Contents/MacOS" : "bin");
    mkdirSync(staged, { recursive: true });
    const stage = fileURLToPath(new URL("../script/package-rg.py", import.meta.url));
    if (bundle !== "missing") execFileSync("python3", [stage, target, root]);
    copyFileSync(binary, join(staged, "peregrine"));
    binary = join(staged, "peregrine");
  }
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const child = spawn(binary, ["workspace::ui_tests::commands::real_search_environment", "--exact", "--ignored", "--nocapture"], {
    cwd: join(home, "project"), env: isolate(home, cli), stdio: ["ignore", "ignore", "inherit"], detached: true,
  });
  const timeout = setTimeout(() => { if (child.pid) process.kill(-child.pid, "SIGTERM"); }, 290000);
  let code;
  try { [code] = await once(child, "close"); } finally { clearTimeout(timeout); }
  if (bundle) {
    const path = join(home, "bundle-result.json");
    const result = existsSync(path) ? read(path) : {};
    const main = requests.filter(r => r.index === 0 && !r.httpError);
    const injection = main.length > 0 && requests.every(r => !r.problems.length) &&
      main.every(r => r.sent?.rg === (bundle === "missing" ? "not_found" : "candidate"));
    const adviceMatches = main.length > 0 && main.every(r => r.advice === (bundle !== "missing"));
    const run = bundle === "execute" || bundle === "binary-run";
    const execution = result.tools?.some(t => t.status === "Done" && t.match && t.version &&
      (bundle !== "binary-run" || t.located) && (t.bundled || (engine === "codex" && t.engine))) ?? false;
    const selected = result.tools?.find(t => !["metadata", "other"].includes(t.action))?.action ?? "other";
    console.log(JSON.stringify({engine, model, bundle, injection, adviceMatches, requests:main.length, ...result,
      ...(run ? {execution} : {selected})}));
    process.exitCode = code !== 0 || !injection || !adviceMatches || !result.tools?.length || (run && !execution) ? 1 : 0;
  } else {
    const replies = Array.from({ length: 4 }, (_, i) => {
      const path = join(home, "reply-" + i + ".json");
      return existsSync(path) ? read(path) : undefined;
    });
    const result = assess(requests, replies, live, code === 0 && replies.every(r => r !== undefined));
    console.log(JSON.stringify({ engine, model: live ? model : "offline", ...result }, null, 2));
    process.exitCode = result.exit;
  }
} finally {
  server.close();
  server.closeAllConnections();
  for (let attempt = 0; ; attempt++) {
    try {
      rmSync(home, { recursive: true, force: true });
      break;
    } catch (error) {
      if (error.code !== "ENOTEMPTY" || attempt >= 5) throw error;
      await new Promise(resolve => setTimeout(resolve, 250 * (attempt + 1)));
    }
  }
}
