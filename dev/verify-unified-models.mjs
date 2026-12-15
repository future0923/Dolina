// node dev/verify-unified-models.mjs [pi|codex|claude|opencode|gemini]
// Real agent processes, temporary homes, no application or provider credentials.
import { execFileSync, spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { endpoints as standardEndpoints, fixedReply } from "./search-protocols.mjs";
import { connect } from "../plugins/magpie-dolina/agent.js";

const endpoints = { ...standardEndpoints, gemini: "/v1beta/models/test/first:streamGenerateContent" };
const engines = process.argv.length > 2 ? process.argv.slice(2) : Object.keys(endpoints);
if (!engines.every(k => Object.hasOwn(endpoints, k))) throw Error("Unknown agent");
const build = execFileSync("cargo", ["test", "-p", "dolina", "--lib", "--features", "ui-test",
  "--no-run", "--message-format=json-render-diagnostics"], {
  cwd: new URL("../", import.meta.url), encoding: "utf8", maxBuffer: 32 << 20, stdio: ["ignore", "pipe", "inherit"],
});
const binary = build.trim().split("\n").map(line => JSON.parse(line))
  .find(x => x.target?.name === "dolina" && x.profile?.test && x.executable)?.executable;
if (!binary) throw Error("Dolina test binary missing");

for (const engine of engines) {
  const key = randomBytes(24).toString("hex");
  const id = "test/first";
  let hits = 0, resumed = false;
  const server = createServer(async (req, res) => {
    try {
      const path = req.url.split("?")[0];
      if (engine === "gemini" && req.method === "GET" && path === "/direct/v1beta/models") {
        return res.writeHead(200, { "Content-Type": "application/json" }).end(JSON.stringify({
          models: [{ name: "models/direct-second", displayName: "Direct fixture" }],
        }));
      }
      const direct = engine === "gemini" && path === "/direct/v1beta/models/direct-second:streamGenerateContent";
      if (req.method !== "POST" || !direct && (path !== endpoints[engine] ||
          (engine === "gemini" ? req.headers["x-goog-api-key"] !== key : req.headers.authorization !== "Bearer " + key))) return res.writeHead(403).end();
      const chunks = [];
      for await (const chunk of req) chunks.push(chunk);
      const body = JSON.parse(Buffer.concat(chunks));
      if (engine === "gemini") {
        if (!body.contents?.length) return res.writeHead(400).end();
        if (direct) {
          if (req.headers["x-goog-api-key"] !== "dolina-local" ||
              !body.contents.some(c => c.role === "model" && c.parts.some(p => p.text === "OK"))) return res.writeHead(400).end();
          resumed = true;
        } else hits++;
        const data = { candidates: [{ content: { role: "model", parts: [{ text: direct ? "RESUMED" : "OK" }] }, index: 0, finishReason: "STOP" }],
          usageMetadata: { promptTokenCount: 10, candidatesTokenCount: 1, totalTokenCount: 11 } };
        return res.writeHead(200, { "Content-Type": "text/event-stream" }).end("data: " + JSON.stringify(data) + "\n\n");
      }
      if (body.model !== id) return res.writeHead(400).end();
      hits++;
      fixedReply(res, engine, id);
    } catch {
      res.writeHead(400).end();
    }
  });
  const root = mkdtempSync(join(tmpdir(), "dolina-models-"));
  const dir = name => {
    const path = join(root, name);
    mkdirSync(path);
    return path;
  };
  try {
    server.listen(0, "127.0.0.1");
    await once(server, "listening");
    const url = "http://127.0.0.1:" + server.address().port;
    const bridge = connect({ gateway: { url, v1: url + "/v1", key }, models: [{
      id, name: "Fixture", context: 128000, output: 8192, efforts: ["none", "low", "medium", "high"],
      pricing: { prompt: "0.0000003", completion: "0.0000012", input_cache_read: "0.00000003" },
    }] });
    const home = dir("home"), data = dir("data");
    writeFileSync(join(data, "magpie.json"), JSON.stringify({ ...bridge, selected: id }), { mode: 0o600 });
    const child = spawn(binary, ["workspace::ui_tests::unified_model_without_native_account", "--exact", "--ignored", "--nocapture"], {
      cwd: dir("project"), stdio: "inherit", timeout: 90000,
      env: {
        PATH: process.env.PATH, USER: process.env.USER, LANG: "en_US.UTF-8", HOME: home, CFFIXED_USER_HOME: home,
        DOLINA_MODEL_QA: root, DOLINA_QA_AGENT: engine, DOLINA_NO_KEYCHAIN: "1", DOLINA_DATA_DIR: data,
        GEMINI_CLI_HOME: home, NO_BROWSER: "true",
        CODEX_HOME: dir("codex"), CLAUDE_CONFIG_DIR: dir("claude"), PI_CODING_AGENT_DIR: dir("pi"),
        XDG_CONFIG_HOME: dir("config"), XDG_DATA_HOME: dir("store"), XDG_CACHE_HOME: dir("cache"),
        OPENCODE_DISABLE_AUTOUPDATE: "1", PI_SKIP_VERSION_CHECK: "1", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
      },
    });
    const [code] = await once(child, "close");
    if (code !== 0 || !hits || (engine === "gemini" && !resumed)) throw Error(engine + " failed to use the mock gateway");
    console.log(engine, "passed", endpoints[engine], resumed ? "and direct Gemini session/load" : "");
  } finally {
    server.close();
    rmSync(root, { recursive: true, force: true });
  }
}
