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
// --live --async-delegation opencode-acp uses the plugin-declared ACP adapter.
const asyncDelegation = process.argv.includes("--async-delegation");
const delegation = asyncDelegation || process.argv.includes("--delegation");
const roles = process.argv.includes("--roles");
// Run one unrelated, local MCP provider in a fresh conversation per engine.
const assistance = process.argv.find(x => x.startsWith("--assistance="));
if (assistance && !["--assistance=build", "--assistance=table"].includes(assistance))
  throw Error("Choose --assistance=build or --assistance=table");
// --review asks a tests-scoped plugin for a new automation and declines
// its design. The isolated project must be unchanged before and after.
const accept = process.argv.includes("--review-accept");
// --authorized uses the same plugin, a disposable API and real Playwright.
// --repair requires a real failed report, an autonomous edit and a passing rerun.
// The paired user request specifies the outcome, with no delegation instructions or failure diagnosis.
const learning = process.argv.includes("--learning");
// These independent tests run without real devices.
// Solo disables the host crew server with no change to the business request.
const independentFlag = process.argv.find(x=>x.startsWith("--independent="));
const independent = independentFlag?.slice("--independent=".length);
if (independentFlag && (!["auto","solo","explicit","locators","adaptive","author","recovery","stability","accounts","integration"].includes(independent) ||
    process.argv.some(x=>x.startsWith("--") && ![independentFlag,"--live"].includes(x))))
  throw Error("Choose one --independent=auto|solo|explicit|locators|adaptive|author|recovery|stability|accounts|integration scenario");
const paired = !!independent || process.argv.includes("--paired");
if (learning && process.argv.some(x=>x.startsWith("--") && !["--learning","--live"].includes(x)))
  throw Error("Select one learning scenario");
const repair = paired || learning || process.argv.includes("--repair");
if (paired && (delegation || roles || process.argv.includes("--repair") || process.argv.includes("--development")))
  throw Error("Select one paired scenario");
const authorizedRun = repair || process.argv.includes("--authorized");
const review = authorizedRun || accept || process.argv.includes("--review");
if (repair && process.argv.includes("--authorized")) throw Error("Select one Test Lab scenario");
if (authorizedRun && (accept || process.argv.includes("--review"))) throw Error("Select one authorization scenario");
if (review && !process.env.TESTLAB_QA_PACKAGE) throw Error("Provide TESTLAB_QA_PACKAGE (staged plugin)");
if (assistance && (review || roles || delegation || process.argv.includes("--development")))
  throw Error("Select one live scenario");
const development = assistance || review || roles || delegation || process.argv.includes("--development");
if (development && (!live || process.platform !== "darwin")) throw Error("Crew verification requires --live and macOS");
const all = ["pi", "codex", "claude", "opencode", "gemini"];
const engines = process.argv.slice(2).filter(x => x !== assistance && x !== independentFlag && x !== "--live" && x !== "--development" && x !== "--delegation" && x !== "--async-delegation" && x !== "--roles" && x !== "--review" && x !== "--review-accept" && x !== "--authorized" && x !== "--repair" && x !== "--paired" && x !== "--learning");
if (!engines.length) engines.push(...all);
if (!engines.every(k => all.includes(k) || k === "opencode-acp")) throw Error("Unknown CLI");
if (engines.includes("opencode-acp") && (delegation === repair || roles || (review && !repair) || assistance || process.argv.includes("--development")))
  throw Error("Use opencode-acp with --live and one of --delegation, --async-delegation, --repair, --paired, --learning");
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
  const crew = {tasks:false, status:false, instructions:false, asyncRequest:false, statusRequest:false,
    scriptTasks:false, scriptStatus:false};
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
      if (delegation || roles || paired) {
        // Inspect the actual provider request, not just the launch configuration.
        // Keep only flags. Some CLIs expose a gateway instead of individual tools.
        const tools = (body.tools ?? []).flatMap(x=>x.functionDeclarations ?? [x.function ?? x]);
        crew.tasks ||= tools.some(t=>t.name?.endsWith("delegate_tasks"));
        crew.status ||= tools.some(t=>t.name?.endsWith("delegate_status"));
        const input = JSON.stringify([body.system,body.instructions,body.systemInstruction,body.messages,body.input,body.contents]);
        suite?.observeInput?.(input);
        // Distinguish instructions, gateway tools and actual calls. Avoid
        // persisting any messages, tool arguments or private project state.
        crew.workAdvice ||= input.includes("dolinaAdvice") && input.includes("协作建议");
        crew.namedInContext ||= input.includes("delegate_tasks") && input.includes("delegate_status");
        crew.nativeRestriction ||= /do not spawn sub-?agents|only spawn (?:sub-?)?agents|only (?:use|delegate to) sub-?agents/i.test(input);
        crew.directSpawn ||= tools.some(t=>t.name?.endsWith("spawn_agent"));
        crew.gateway ||= tools.some(t=>["execute","exec","tool_search"].includes(t.name));
        crew.instructions ||= input.includes("长等待前") && input.includes("预计能节省时间就直接委派");
        crew.priority ||= input.includes("有独立工作就优先委派");
        crew.early ||= input.includes("能独立开工的现在就派");
        crew.overlap ||= input.includes("执行器并发时仍可分工");
        const calls = [
          ...(body.messages ?? []).flatMap(m => m.tool_calls?.map(c => c.function)
            ?? (Array.isArray(m.content) ? m.content.filter(x => x.type === "tool_use") : [])),
          ...(Array.isArray(body.input) ? body.input.filter(x =>
            x.type === "function_call" || x.type === "custom_tool_call") : []),
          ...(body.contents ?? []).flatMap(m => (m.parts ?? []).map(x => x.functionCall)),
        ];
        for (const call of calls) {
          // A wrapper may publish only the code sent by the model. It is not
          // proof that any nested call ran. Keep this separate from direct calls.
          if (call?.name === "execute" || call?.type === "custom_tool_call") {
            const script = JSON.stringify(call.arguments ?? call.input ?? "");
            crew.scriptTasks ||= script.includes("delegate_tasks");
            crew.scriptStatus ||= script.includes("delegate_status");
          }
          if (call?.name?.endsWith("delegate_status")) crew.statusRequest = true;
          if (!call?.name?.endsWith("delegate_tasks")) continue;
          let args = call.arguments ?? call.args ?? call.input;
          if (typeof args === "string") {
            try { args = JSON.parse(args); } catch { continue; }
          }
          crew.asyncRequest ||= Boolean(args?.request_id);
        }
      }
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
      if (++hits[index] > (assistance ? 8 : paired ? 100 : learning ? 165 : development ? 55 : 6)) return res.writeHead(400).end();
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
          join(repo, "../dolina-plugins/plugins/testlab/node_modules"), {repair,paired,learning,independent});
        if (paired) extra.DOLINA_QA_PAIRED = suite.requirements;
        if (independent) extra.DOLINA_QA_INDEPENDENT = independent==="accounts"?"stability":independent;
        if (repair) extra.DOLINA_QA_REPAIR = "1";
        extra.DOLINA_QA_AUTHORIZED = suite.url;
      }
      if (accept) extra.DOLINA_QA_ACCEPT = "1";
      if (review) extra.DOLINA_QA_REVIEW = suite?.plugin ?? process.env.TESTLAB_QA_PACKAGE;
      else if (assistance) extra.DOLINA_QA_ASSISTANCE = assistance.split("=")[1];
      else if (roles) extra.DOLINA_QA_ROLES = "1";
      else if (delegation) extra.DOLINA_QA_DELEGATION = asyncDelegation ? "async" : "1";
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
    if (engine === "opencode-acp") {
      // Generic ACP uses the CLI's own provider. Only the disposable process
      // gets the loopback token and the mode declared by the fixture plugin.
      extra.DOLINA_QA_NATIVE_MODEL = "qa-loopback/" + second;
      extra.OPENCODE_DISABLE_MODELS_FETCH = "1";
      extra.OPENCODE_CONFIG_CONTENT = JSON.stringify({
        model:extra.DOLINA_QA_NATIVE_MODEL,
        provider:{"qa-loopback":{
          name:"QA Loopback", npm:"@ai-sdk/openai-compatible",
          options:{baseURL:url+"/v1",apiKey:token},
          models:{[second]:{name:second,limit:{context:128000,output:8192}}},
        }},
        agents:{"qa-full":{
          mode:"primary",description:"Full access in the disposable test project",
          permissions:[{action:"*",resource:"*",effect:"allow"}],
        }},
      });
    } else {
      const bridge = connect({gateway:{url,v1:url+"/v1",key:token},models:[{id:second,name:second,context:128000,output:8192}]});
      writeFileSync(join(data,"magpie.json"),JSON.stringify({...bridge,selected:second}),{mode:0o600});
    }
    const test = development ? "workspace::crew::calls::development::tests::live::real_builtin_development"
      : "workspace::ui_tests::shared_models_across_sessions";
    const command = [test,"--exact","--ignored","--nocapture"];
    const options = {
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
    };
    let code;
    // New host and model session per task. Only the disposable project's
    // installed dependencies, test files and Test Lab history carry over.
    for (const stage of suite?.stages ?? [null]) {
      if (stage) options.env.DOLINA_QA_LEARNING = stage;
      const before=hits[1], chunks=streams[1];
      const child=spawn(binary,command,options);
      [code]=await once(child,"close");
      if(code!==0 || !stage)break;
      if(hits[1]===before || streams[1]===chunks)throw Error("No model response in "+stage);
      suite.afterStage(stage);
    }
    if (delegation || roles || paired) console.log(engine,"crew wire metadata",crew);
    const verified = development ? hits[1] >= 3 && streams[1] > 0
      : resumed && hits.every(n=>n>0) && (!live || streams.every(n=>n>0));
    const restored = code===0 && (suite?.verify({requireDelivery:["stability","accounts"].includes(independent)}) ?? true);
    // Installation or startup may fail before the provider sees any prompt.
    // Keep that failure visible instead of misdiagnosing missing instructions.
    if (independent && code===0 && verified &&
        (independent==="solo" ? crew.early || crew.overlap : !crew.early || !crew.overlap))
      throw Error("Unexpected cooperation instructions in "+independent);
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
