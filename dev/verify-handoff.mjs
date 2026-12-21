// Opt-in live GPUI tests. All scenarios use new native sessions and real model quota.
import { execFileSync, spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const repo = fileURLToPath(new URL("../", import.meta.url));
const args = process.argv.slice(2);
const route = process.env.HANDOFF_ROUTE;
const readAt = process.env.HANDOFF_READ_AT;
const long = args.includes("--hundred");
const fullAccess = args.includes("--full-access");
if (!["--live", "--live --hundred", "--live --full-access"].includes(args.join(" ")) ||
    (route && long) || (fullAccess && !route)) {
  throw Error("Use --live (5 turns or HANDOFF_ROUTE), --live --hundred (104 turns), or --live --full-access with HANDOFF_ROUTE");
}
const agents = route ? route.split(",") : ["codex", "claude"];
if (agents.length < 2 || agents.length > 10 || agents.some((a,i) =>
    !["pi", "codex", "claude", "opencode", "gemini"].includes(a) ||
    a === agents[i-1])) throw Error("Invalid HANDOFF_ROUTE");
if (readAt && (!route || !/^([2-9]|10)$/.test(readAt) || Number(readAt) > agents.length)) {
  throw Error("HANDOFF_READ_AT must identify a receiving phase in HANDOFF_ROUTE");
}
const models = {};
for (const agent of agents) {
  const key = "HANDOFF_" + agent.toUpperCase() + "_MODEL";
  if (!process.env[key]) throw Error("Set " + key + " to a configured model ID");
  models[key] = process.env[key];
}
const scenario = fullAccess ? "real_handoff_full_access_runs_mcp_writes" : route ? "real_handoff_route" : long ? "real_hundred_turn_handoff" : "real_codex_claude_roundtrip";
const test = "workspace::ui_tests::handoff_tests::" + scenario;
const config = JSON.parse(readFileSync(join(homedir(), ".dolina/magpie.json"), "utf8"));
if (!config.key) throw Error("Missing configured Magpie route");
execFileSync("cargo", ["build", "-p", "dolina", "--bin", "dolina", "--target-dir", "target"],
  { cwd: repo, stdio: "inherit" });
const build = execFileSync("cargo", ["test", "-p", "dolina", "--lib", "--features", "ui-test",
  "--no-run", "--message-format=json-render-diagnostics"], {
  cwd: repo, encoding: "utf8", maxBuffer: 32 << 20, stdio: ["ignore", "pipe", "inherit"],
});
const binary = build.trim().split("\n").map(line => JSON.parse(line))
  .find(x => x.target?.name === "dolina" && x.profile?.test && x.executable)?.executable;
if (!binary) throw Error("Dolina test binary missing");

const root = mkdtempSync(join(process.platform === "darwin" ? "/private/tmp" : tmpdir(), "dolina-handoff-"));
try {
  const dir = name => {
    const path = join(root, name);
    mkdirSync(path, { mode: 0o700 });
    return path;
  };
  const home = dir("home");
  const data = dir("data");
  writeFileSync(join(data, "magpie.json"), JSON.stringify(config), { mode: 0o600 });
  // Gemini only discovers the local MCP server for trusted projects.
  // This file belongs to the disposable home and covers just this fixture.
  const trust = join(home, "trust.json");
  if (agents.includes("gemini")) {
    writeFileSync(trust, JSON.stringify({ [join(root, "project")]: "TRUST_FOLDER" }), { mode: 0o600 });
  }
  const result = spawnSync(binary, [test, "--exact", "--ignored", "--nocapture"], {
    cwd: root, encoding: "utf8", timeout: long ? 1800000 : route ? 900000 : 300000,
    env: {
      PATH: process.env.PATH, USER: process.env.USER, LANG: "en_US.UTF-8",
      HOME: home, CFFIXED_USER_HOME: home, TMPDIR: dir("tmp"),
      XDG_CACHE_HOME: dir("cache"), XDG_CONFIG_HOME: dir("config"),
      XDG_DATA_HOME: dir("store"), XDG_STATE_HOME: dir("state"),
      CODEX_HOME: dir("codex"), CLAUDE_CONFIG_DIR: dir("claude"),
      PI_CODING_AGENT_DIR: dir("pi"), PI_CODING_AGENT_SESSION_DIR: dir("sessions"),
      DOLINA_PLUGIN_TEST_BINARY: join(repo, "target/debug/dolina"),
      DOLINA_NO_KEYCHAIN: "1", DOLINA_DATA_DIR: data, DOLINA_HANDOFF_ROOT: root,
      GEMINI_CLI_HOME: home, GEMINI_CLI_TRUSTED_FOLDERS_PATH: trust, OPENCODE_DISABLE_AUTOUPDATE: "1", PI_SKIP_VERSION_CHECK: "1",
      ...models, ...(route ? { HANDOFF_ROUTE: route } : {}), ...(readAt ? { HANDOFF_READ_AT: readAt } : {}),
    },
  });
  if (result.error) throw result.error;
  console.log((result.stdout + result.stderr).replaceAll(config.key, "[redacted]"));
  if (result.status !== 0 || !result.stdout.includes("1 passed; 0 failed")) process.exitCode = 1;
} finally {
  // A CLI can finish a cache write as its parent exits.
  rmSync(root, { recursive: true, force: true, maxRetries: 8, retryDelay: 150 });
}
