// Local by default. --live uses only the configured loopback Magpie endpoint,
// never writes its key to the fixture, and runs in a fresh empty project.
import { execFileSync, spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { fixedReply } from "./search-protocols.mjs";
import { connect } from "../plugins/magpie-dolina/agent.js";

const live = process.argv.includes("--live");
// PG_TEST_SECOND=<model> node dev/verify-shared-models.mjs --live --development [engine ...]
// --delegation exercises temporary members in a non-Git plugin project.
const delegation = process.argv.includes("--delegation");
const roles = process.argv.includes("--roles");
// --review asks a tests-scoped plugin for a new automation and declines
// its design. The isolated project must be unchanged before and after.
const accept = process.argv.includes("--review-accept");
// --authorized uses the same plugin, a disposable API and real Playwright.
// --repair requires a real failed report, an autonomous edit and a passing rerun.
const repair = process.argv.includes("--repair");
const authorizedRun = repair || process.argv.includes("--authorized");
const review = authorizedRun || accept || process.argv.includes("--review");
if (repair && process.argv.includes("--authorized")) throw Error("Select one Test Lab scenario");
if (authorizedRun && (accept || process.argv.includes("--review"))) throw Error("Select one authorization scenario");
if (review && !process.env.TESTLAB_QA_PACKAGE) throw Error("Provide TESTLAB_QA_PACKAGE (staged plugin)");
const development = review || roles || delegation || process.argv.includes("--development");
if (development && (!live || process.platform !== "darwin")) throw Error("Crew verification requires --live and macOS");
const all = ["pi", "codex", "claude", "opencode", "gemini"];
const engines = process.argv.slice(2).filter(x => x !== "--live" && x !== "--development" && x !== "--delegation" && x !== "--roles" && x !== "--review" && x !== "--review-accept" && x !== "--authorized" && x !== "--repair");
if (!engines.length) engines.push(...all);
if (!engines.every(k => all.includes(k))) throw Error("Unknown CLI");
const repo = fileURLToPath(new URL("../", import.meta.url));
if (development) execFileSync("cargo", ["build","-p","dolina","--target-dir","target"], {cwd:repo,stdio:"inherit"});
const build = execFileSync("cargo", ["test", "-p", "dolina", "--lib", "--features", "ui-test",
  "--no-run", "--message-format=json-render-diagnostics"], {
  cwd: new URL("../", import.meta.url), encoding: "utf8", maxBuffer: 32 << 20, stdio: ["ignore", "pipe", "inherit"],
});
const binary = build.trim().split("\n").map(line => JSON.parse(line))
  .find(x => x.target?.name === "dolina" && x.profile?.test && x.executable)?.executable;
if (!binary) throw Error("Dolina test binary missing");
const first = live ? process.env.PG_TEST_FIRST : "test/first";
const second = live ? process.env.PG_TEST_SECOND : "test/second";
const gateway = "http://127.0.0.1:3425";
let secret;
if (live) {
  const configured = JSON.parse(readFileSync(join(homedir(), ".pi/agent/models.json"))).providers.magpie;
  const required = development ? [second] : [first,second];
  if (configured.baseUrl !== gateway + "/v1" || (!development && first === second) ||
      !required.every(id => id && configured.models.some(m => m.id === id))) {
    throw Error(development ? "Set PG_TEST_SECOND to a configured Magpie model" : "Set PG_TEST_FIRST and PG_TEST_SECOND to two configured Magpie models");
  }
  secret = configured.apiKey;
}

for (const engine of engines) {
  const root = mkdtempSync(join(development ? "/private/tmp" : tmpdir(), "dolina-shared-"));
  const dir = name => { const path = join(root, name); mkdirSync(path); return path; };
  const token = randomBytes(24).toString("hex");
  const expected = live ? randomBytes(5).toString("hex") : "OK";
  const hits = [0,0], streams = [0,0];
  let resumed = false;
  const server = createServer(async (req, res) => {
    try {
      const path = req.url.split("?")[0];
      const direct = !development && path === "/direct/v1/chat/completions";
      const authorized = req.headers.authorization === "Bearer " + token || req.headers["x-goog-api-key"] === token;
      if (req.method !== "POST" || (!direct && !authorized)) return res.writeHead(403).end();
      const chunks = [];
      for await (const chunk of req) chunks.push(chunk);
      const raw = Buffer.concat(chunks);
      const body = JSON.parse(raw);
      const model = direct ? first : second;
      if (body.model !== model && !path.includes("/models/" + model + ":")) {
        console.error("unexpected model", body.model, path);
        return res.writeHead(400).end();
      }
      const index = Number(!direct);
      if (raw.includes("Repeat the exact code you just returned")) {
        if (direct) return res.writeHead(400).end();
        resumed = true;
      }
      if (++hits[index] > (development ? 55 : 6)) return res.writeHead(400).end();
      if (!live && !direct && engine === "gemini") {
        const data = {candidates:[{content:{role:"model",parts:[{text:"OK"}]},index:0,finishReason:"STOP"}]};
        return res.writeHead(200, {"Content-Type":"text/event-stream"}).end("data: "+JSON.stringify(data)+"\n\n");
      }
      if (!live) return fixedReply(res, direct ? "pi" : engine, model);
      const headers = {"content-type":"application/json", authorization:"Bearer " + secret};
      if (req.headers["anthropic-version"]) headers["anthropic-version"]=req.headers["anthropic-version"];
      const upstream = await fetch(gateway + (direct ? "/v1/chat/completions" : req.url), {
        method:"POST",headers,body:raw,redirect:"error",signal:AbortSignal.timeout(95000)
      });
      console.log(engine, path, upstream.status, "tools", body.tools?.length ?? 0);
      if(!upstream.ok) return res.writeHead(upstream.status).end();
      const mime = upstream.headers.get("content-type") || "";
      res.writeHead(200,{"Content-Type":mime});
      for await(const chunk of upstream.body) {
        if (mime.includes("text/event-stream")) streams[index]++;
        res.write(chunk);
      }
      res.end();
    } catch { res.destroy(); }
  });
  let suite;
  try {
    server.listen(0,"127.0.0.1");
    await once(server,"listening");
    const url = "http://127.0.0.1:" + server.address().port;
    const home = dir("home"),data = dir("data"),cwd = dir("project");
    const extra = {};
    if (development) {
      if (authorizedRun) {
        const { authorizedSuite } = await import("./authorized-testlab.mjs");
        suite = await authorizedSuite(root, process.env.TESTLAB_QA_PACKAGE,
          join(repo, "../dolina-plugins/plugins/testlab/node_modules"), {repair});
        if (repair) extra.DOLINA_QA_REPAIR = "1";
        extra.DOLINA_QA_AUTHORIZED = suite.url;
      }
      if (accept) extra.DOLINA_QA_ACCEPT = "1";
      if (review) extra.DOLINA_QA_REVIEW = process.env.TESTLAB_QA_PACKAGE;
      else if (roles) extra.DOLINA_QA_ROLES = "1";
      else if (delegation) extra.DOLINA_QA_DELEGATION = "1";
      else execFileSync("git", ["init","-q"], {cwd});
      extra.DOLINA_PLUGIN_TEST_BINARY = join(repo,"target/debug/dolina");
      extra.TMPDIR = dir("tmp");
      extra.GEMINI_CLI_TRUSTED_FOLDERS_PATH = join(home,"trust.json");
      writeFileSync(extra.GEMINI_CLI_TRUSTED_FOLDERS_PATH, JSON.stringify({[root]:"TRUST_FOLDER"}));
    } else {
      writeFileSync(join(cwd,"probe.txt"),expected);
      const direct = {id:"direct",name:"Direct",base_url:url+"/direct/v1",api:"Completions",
        key:"None",managed:false,models:[{id:first,name:first,context_window:128000,max_tokens:8192}]};
      writeFileSync(join(data,"models.json"),JSON.stringify({providers:[direct],default_model:["pg-direct",first]}));
    }
    const bridge = connect({gateway:{url,v1:url+"/v1",key:token},models:[{id:second,name:second,context:128000,output:8192}]});
    writeFileSync(join(data,"magpie.json"),JSON.stringify({...bridge,selected:second}),{mode:0o600});
    const test = development ? "workspace::crew::calls::development::tests::live::real_builtin_development"
      : "workspace::ui_tests::shared_models_across_sessions";
    const child = spawn(binary,[test,"--exact","--ignored","--nocapture"],{
      cwd,stdio:"inherit",timeout:development?450000:live?240000:60000,
      env:{
        ...extra,
        PATH:process.env.PATH, USER:process.env.USER, LANG:"en_US.UTF-8", HOME:home, CFFIXED_USER_HOME:home,
        DOLINA_MODEL_QA:root,DOLINA_QA_AGENT:engine,DOLINA_NO_KEYCHAIN:"1",DOLINA_DATA_DIR:data,
        ...(live?{DOLINA_MODELS_LIVE:"1"}:{}),
        GEMINI_CLI_HOME:home, NO_BROWSER:"true", CODEX_HOME:dir("codex"),CLAUDE_CONFIG_DIR:dir("claude"),
        PI_CODING_AGENT_DIR:dir("pi"),XDG_CONFIG_HOME:dir("config"),XDG_DATA_HOME:dir("store"),XDG_CACHE_HOME:dir("cache"),
        OPENCODE_DISABLE_AUTOUPDATE:"1",PI_SKIP_VERSION_CHECK:"1",CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC:"1",
      },
    });
    const [code] = await once(child,"close");
    const verified = development ? hits[1] >= 3 && streams[1] > 0
      : resumed && hits.every(n=>n>0) && (!live || streams.every(n=>n>0));
    const restored = suite?.verify() ?? true;
    if(code!==0 || !verified || !restored) {
      console.error(engine,"failed",hits,streams);process.exitCode=1;
    }else console.log(engine,"passed",hits,streams);
  } finally {
    suite?.close();
    server.closeAllConnections();
    server.close();
    rmSync(root,{recursive:true,force:true});
  }
}
