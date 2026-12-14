// node --test crates/agent_pi/tests/command-control.test.mjs (Node 24+)
import assert from "node:assert/strict";
import { test } from "node:test";
import { mkdtempSync, mkdirSync, writeFileSync, symlinkSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import extension, { needsSearchLimit } from "../assets/peregrine-extension.ts";

test("default deadline needs a plain local search and no user or tool deadline", { skip: process.platform === "win32" }, t => {
  const cwd = mkdtempSync(join(tmpdir(), "command-policy-"));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  const env = { ...process.env };
  t.after(() => { process.env = env; });
  process.env.PATH = "/usr/bin:/bin";
  for (const key of ["BASH_ENV", "ENV", "RIPGREP_CONFIG_PATH", "BASH_FUNC_grep%%"]) delete process.env[key];
  mkdirSync(join(cwd, "src"));
  writeFileSync(join(cwd, "src/data.txt"), "sample");
  symlinkSync("src/data.txt", join(cwd, "link"));
  const command = "grep -n 'needle' ./src/data.txt";
  const ctx = (text = "查一下配置") => ({ cwd, sessionManager: { getBranch: () => [{ message: { role: "user", content: text } }] } });
  assert.equal(needsSearchLimit({ command }, ctx()), true);
  for (const timeout of [1, 90]) assert.equal(needsSearchLimit({ command, timeout }, ctx()), false);
  for (const text of ["一直等它跑完", "Wait until finished", "限时 120 秒"]) {
    assert.equal(needsSearchLimit({ command }, ctx(text)), false);
  }
  for (const candidate of [
    "grep needle", "grep needle link", "grep needle ../data.txt", "grep -n needle /tmp/sample",
    "grep -aoE '.{80}Allow WebSearch.{80}' ./src/data.txt", "cargo test", "npm install",
    "LC_ALL=C " + command, command + " | head", command + " && echo x", command + " > result",
    "grep $(echo hi) ./src/data.txt", command + "\necho hello",
  ]) assert.equal(needsSearchLimit({ command: candidate }, ctx()), false, candidate);
  const edited = { command: "cargo test" };
  assert.equal(needsSearchLimit(edited, ctx()), false);
  edited.command = command;
  assert.equal(needsSearchLimit(edited, ctx()), true);
  writeFileSync(join(cwd, "grep"), "custom");
  process.env.PATH = cwd + ":/usr/bin";
  assert.equal(needsSearchLimit({ command }, ctx()), false);
});

test("an existing Bash override is preserved and approval still edits the final input", async () => {
  const hooks = {};
  const pi = {
    on: (name, callback) => { hooks[name] = callback; },
    registerCommand: () => {},
    getAllTools: () => [{ name: "bash", sourceInfo: { path: "user-extension" } }],
    registerTool: () => assert.fail("overwrote custom bash"),
  };
  process.env.PEREGRINE_COMMAND_CONTROL = "1";
  process.env.PEREGRINE_APPROVAL = "ask";
  extension(pi);
  const ctx = { mode: "rpc", ui: { select: async () => JSON.stringify({ choice: "allow", command: "echo edited" }) } };
  await hooks.session_start({}, ctx);
  const event = { toolCallId: "a", toolName: "bash", input: { command: "echo initial" } };
  await hooks.tool_call(event, ctx);
  assert.equal(event.input.command, "echo edited");
  assert.equal(process.env.PEREGRINE_COMMAND_CONTROL, undefined);
});

test("only a matching private rg digest extends the simple search deadline policy", { skip: process.platform === "win32" }, async t => {
  const { createHash } = await import("node:crypto");
  const cwd = mkdtempSync(join(tmpdir(), "command-policy-"));
  const env = { ...process.env };
  t.after(() => { process.env = env; rmSync(cwd, { recursive: true, force: true }); });
  const bin = join(cwd, "peregrine-path");
  mkdirSync(bin);
  mkdirSync(join(cwd, "src"));
  const bytes = "fixture";
  const digest = createHash("sha256").update(bytes).digest("hex");
  writeFileSync(join(bin, "rg"), bytes, { mode: 0o755 });
  const { realpathSync } = await import("node:fs");
  process.env.PATH = realpathSync(bin);
  for (const key of ["BASH_ENV", "ENV", "RIPGREP_CONFIG_PATH", "BASH_FUNC_rg%%"]) delete process.env[key];
  const input = { command: "rg -n needle src" };
  const ctx = { cwd, sessionManager: { getBranch: () => [{ message: { role: "user", content: "查一下配置" } }] } };
  assert.equal(needsSearchLimit(input, ctx), false);
  assert.equal(needsSearchLimit(input, ctx, digest), true);
  assert.equal(needsSearchLimit({ ...input, timeout: 60 }, ctx, digest), false);
  assert.equal(needsSearchLimit({ command: input.command + " | head" }, ctx, digest), false);
  writeFileSync(join(bin, "rg"), "changed");
  assert.equal(needsSearchLimit(input, ctx, digest), false);
});
