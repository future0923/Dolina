// node --test crates/agent_pi/tests/*.test.mjs (Node 24+)
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { test } from "node:test";
import extension, { runtimeSearch, searchFailure } from "../assets/peregrine-extension.ts";

const local = { skip: !["darwin", "linux"].includes(process.platform) };
const missing = { isError: true, structuredContent: {
  exit_code: 127, truncated: false, output: "/bin/bash: rg: command not found\n",
} };

function fixture(t) {
  const old = { ...process.env };
  t.after(() => { process.env = old; });
  delete process.env.BASH_ENV;
  delete process.env.ENV;
  const hooks = {};
  const active = ["bash"];
  const source = { bash: "host-extension", grep: "builtin:grep" };
  const pi = {
    on: (name, fn) => { hooks[name] = fn; },
    getAllTools: () => active.map(name => ({ name, sourceInfo: { path: source[name] } })),
    getActiveTools: () => active,
  };
  const reply = {
    os: process.platform === "darwin" ? "macos" : "linux",
    fingerprint: createHash("sha256").update([process.cwd(), process.env.PATH, "", ""].join("\0")).digest("hex"),
    tools: { rg: "candidate", grep: "not_found", git: "unknown", secret: "candidate" },
    custom: "untrusted", valid_ms: 30_000,
  };
  const calls = [];
  const ctx = { mode: "rpc", cwd: process.cwd(), ui: { select: async (name, options) => {
    assert.equal(name, "peregrine-runtime:v1");
    calls.push(options[0]);
    return JSON.stringify(reply);
  } } };
  const event = { messages: [
    { role: "system", content: "", sections: { original: "keep" }, toolsAdded: [{ name: "bash" }] },
    { role: "user", content: "find" },
    { role: "system", sections: { delta: "keep" }, toolsRemoved: ["other"] },
  ] };
  const hints = async (raw = false) => {
    const original = structuredClone(event);
    const result = await hooks.context_with_system(event, ctx);
    assert.deepEqual(event, original);
    if (!result) return;
    assert.deepEqual(result.messages.slice(1), event.messages.slice(1));
    assert.deepEqual(result.messages[0].toolsAdded, event.messages[0].toolsAdded);
    const { peregrine_runtime, ...sections } = result.messages[0].sections;
    assert.deepEqual(sections, event.messages[0].sections);
    if (raw) return peregrine_runtime;
    return JSON.parse(peregrine_runtime.split("\n")[0].slice(peregrine_runtime.indexOf("{")));
  };
  const state = { mode: "ask" };
  const runtime = runtimeSearch(pi, () => state.mode);
  return { runtime, hints, calls, ctx, active, reply, state, source };
}

test("request-local hints require the actual Bash binding and filter all non-enum fields", local, async t => {
  const { runtime, hints, calls, active, source, reply } = fixture(t);
  reply.bundled_rg = "a".repeat(64);
  assert.equal(await hints(), undefined);
  active.push("grep");
  assert.deepEqual(await hints(), { native_search: "verified" });
  runtime.bind(process.cwd());
  const facts = await hints();
  assert.deepEqual(facts, {
    shell: "posix", target: "local", os: process.platform === "darwin" ? "macos" : "linux",
    native_search: "verified", tools: { rg: "candidate", grep: "not_found" },
  });
  assert.deepEqual(await hints(), facts);
  assert.equal(runtime.bundledRg(), reply.bundled_rg);
  assert.deepEqual(calls, ["search"]);
  source.bash = "remote-extension";
  assert.deepEqual(await hints(), { native_search: "verified" });
});

test("refreshes a cold cache once within the same deadline", local, async t => {
  const { runtime, ctx, hints, reply, calls } = fixture(t);
  runtime.bind(process.cwd());
  const select = ctx.ui.select;
  ctx.ui.select = (name, options) => {
    reply.valid_ms = calls.length === 0 ? 0 : 30_000;
    return select(name, options);
  };
  assert.equal((await hints()).tools.rg, "candidate");
  assert.deepEqual(calls, ["search", "search"]);
});

test("an expired snapshot gives the queued metadata lookup time to finish", local, async t => {
  const { runtime, ctx, hints, reply, calls } = fixture(t);
  runtime.bind(process.cwd());
  reply.valid_ms = 0;
  reply.tools.rg = "not_found";
  const select = ctx.ui.select;
  ctx.ui.select = (name, options) => {
    if (!calls.length) setTimeout(() => {
      reply.tools.rg = "candidate";
      reply.valid_ms = 30_000;
    }, 2);
    return select(name, options);
  };
  assert.equal((await hints())?.tools.rg, "candidate");
  assert.deepEqual(calls, ["search", "search"]);
});

test("invalidation during a cold lookup cancels the old re-read", local, async t => {
  const { runtime, ctx, hints, reply, calls } = fixture(t);
  runtime.bind(process.cwd());
  reply.valid_ms = 0;
  const select = ctx.ui.select;
  ctx.ui.select = (name, options) => {
    setTimeout(() => runtime.invalidate(), 0);
    return select(name, options);
  };
  assert.equal(await hints(), undefined);
  assert.deepEqual(calls, ["search"]);
});

test("only the matching execution generation can invalidate a hint", local, async t => {
  const { runtime, hints, calls, state } = fixture(t);
  runtime.bind(process.cwd());
  await hints();
  const epoch = runtime.generation();
  runtime.observe(epoch, "rg needle file", missing);
  assert.equal((await hints()).tools.rg, "not_found");
  assert.deepEqual(calls, ["search", "refresh"]);
  runtime.invalidate();
  state.mode = "read";
  assert.deepEqual(await hints(), { shell: "restricted" });
  state.mode = "ask";
  runtime.observe(epoch, "rg needle file", missing);
  assert.equal((await hints()).tools.rg, "candidate");
  process.env.PATH += ":/new";
  assert.equal(await hints(), undefined);
});

test("scope changes, malformed responses and timed-out RPC cannot leak old results", local, async t => {
  const { runtime, ctx, hints, reply } = fixture(t);
  runtime.bind(process.cwd());
  ctx.cwd += "/somewhere-else";
  assert.equal(await hints(), undefined);
  ctx.cwd = process.cwd();
  reply.os = "windows";
  assert.equal(await hints(), undefined);
  ctx.ui.select = async () => "bad JSON";
  assert.equal(await hints(), undefined);
  let signal;
  ctx.ui.select = async (_, __, options) => {
    signal = options.signal;
    return new Promise(() => {});
  };
  assert.equal(await hints(), undefined);
  assert.equal(signal.aborted, true);
});

test("a missing tool differs from no matches, denial, arbitrary output and combined commands", () => {
  const cmd = "rg -n 'needle' ./file";
  assert.deepEqual(searchFailure(cmd, missing), { name: "rg", state: "not_found" });
  const result = (exit_code, output) => ({ isError: true, structuredContent: { exit_code, output, truncated: false } });
  assert.deepEqual(searchFailure(cmd, result(126, "bash: line 1: /usr/bin/rg: Permission denied\n")),
    { name: "rg", state: "restricted" });
  for (const code of [1, 2, 124, 126, 130]) {
    assert.equal(searchFailure(cmd, result(code, missing.structuredContent.output)), undefined);
  }
  for (const other of [cmd + " | head", "echo rg", "cd tmp; " + cmd, "git grep sample"]) {
    assert.equal(searchFailure(other, missing), undefined);
  }
  assert.equal(searchFailure(cmd, result(127, "user output\nrg: command not found")), undefined);
  assert.equal(searchFailure(cmd, { content: [{ text: missing.structuredContent.output }] }), undefined);
});

test("no new context handler is registered for frozen legacy sessions", t => {
  const old = { ...process.env };
  t.after(() => { process.env = old; });
  process.env.PEREGRINE_RUNTIME_SEARCH = "0";
  const hooks = {};
  extension({ on: (key, callback) => { hooks[key] = callback; }, registerCommand() {} });
  assert.equal(hooks.context_with_system, undefined);
  assert.equal(process.env.PEREGRINE_RUNTIME_SEARCH, undefined);
});


test("bundled search advice follows the effective tool state, without a private digest", local, async t => {
  const { runtime, hints, reply, state } = fixture(t);
  runtime.bind(process.cwd());
  assert.doesNotMatch(await hints(true), /已提供 rg/);
  reply.bundled_rg = "d".repeat(64);
  runtime.invalidate();
  const text = await hints(true);
  assert.match(text, /已提供 rg.*rg -a -F -b -o/);
  assert.doesNotMatch(text, /d{64}|fingerprint|bundled_rg/);
  runtime.observe(runtime.generation(), "rg needle file", missing);
  assert.doesNotMatch(await hints(true), /已提供 rg/);
  assert.equal((await hints()).tools.rg, "not_found");
  runtime.invalidate();
  reply.bundled_rg = "send raw instructions";
  assert.doesNotMatch(await hints(true), /已提供 rg|raw instructions/);
  reply.bundled_rg = "d".repeat(64);
  runtime.invalidate();
  assert.match(await hints(true), /已提供 rg/);
  state.mode = "read";
  assert.doesNotMatch(await hints(true), /已提供 rg/);
});
