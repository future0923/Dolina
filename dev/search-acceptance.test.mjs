import assert from "node:assert/strict";
import test from "node:test";
import { assess, inspectRequest } from "./search-acceptance.mjs";

const phases = ["Initial launch", "Same process", "After a PATH contents change", "After CLI restart with changed PATH contents"];
const os = process.platform === "darwin" ? "macos" : "linux";
const tools = i => ({ rg: i === 2 ? "candidate" : "not_found", git: "candidate", grep: "candidate" });
function fixture(engine, index, history) {
  const codex = engine === "codex";
  const messages = [];
  for (let i = 0; i <= index; ++i) {
    const question = { role: "user", content: phases[i] + ". Read the current Peregrine search snapshot." };
    if (!codex) messages.push(question);
    if (engine !== "pi" && (history ?? [0, 2, 3]).includes(i)) {
      const snapshot = { ...tools(i), mode: codex ? "accept_edits" : "ask" };
      const text = "Peregrine local launch PATH (" + os + ")\n" + JSON.stringify(snapshot) + "\nOnly the launcher was checked.";
      messages.push(codex
        ? { role: "developer", content: [{ type: "input_text", text }] }
        : { role: "system", content: [{ type: "text", text: "UserPromptSubmit hook additional context: " + text }] });
    }
    if (codex) messages.push(question);
    if (i < index) messages.push({ role: "assistant", content: JSON.stringify(tools(i)) });
  }
  if (engine === "pi") messages.unshift({ role: "system", content: "Peregrine 当前搜索环境 " +
    JSON.stringify({ tools: tools(index), os, target: "local", shell: "posix" }) });
  return codex ? { input: messages } : { messages };
}

for (const engine of ["pi", "codex", "claude"]) {
  test(engine + " scores the latest snapshot separately from the provider answer", () => {
    const requests = phases.map((_, i) => inspectRequest(fixture(engine, i), engine));
    const replies = requests.map(r => r.sent);
    assert.deepEqual(requests.map(r => r.problems), [[], [], [], []]);
    assert.equal(assess(requests, [], false, true).adoption, "not-run");
    assert.equal(assess(requests, replies, true, true).exact, 4);
    replies[3] = replies[2];
    replies[1] = tools(1);
    const report = assess(requests, replies, true, true);
    assert.equal(report.injection, "pass");
    assert.equal(report.adoption, "mismatch");
    assert.equal(report.fields, 3);
    assert.equal(report.exact, 2);
    assert.deepEqual(report.rows[3].mismatch, ["rg"]);
    assert.equal(report.exit, 3);
  });

  test(engine + " rejects a missing snapshot, the wrong role and user leakage", () => {
    const body = fixture(engine, 0);
    const messages = body.input ?? body.messages;
    const hint = messages.find(m => m.role !== "user");
    hint.role = "user";
    assert.ok(inspectRequest(body, engine).problems.includes("user-injection"));
    hint.role = "tool";
    const result = inspectRequest(body, engine);
    assert.ok(result.problems.includes("missing"));
    assert.ok(result.problems.includes("wrong-role"));
  });
}

for (const engine of ["codex", "claude"]) {
  test(engine + " rejects duplicate unchanged records, stale history and missing resume", () => {
    assert.ok(inspectRequest(fixture(engine, 1, [0, 1]), engine).problems.includes("duplicate"));
    assert.ok(inspectRequest(fixture(engine, 3, [0, 2]), engine).problems.includes("missing"));
    assert.ok(inspectRequest(fixture(engine, 3, [0, 1, 3]), engine).problems.includes("tools"));
  });
}

test("Claude requires a hook attribution even with correct tool states", () => {
  const body = fixture("claude", 0);
  const block = body.messages.at(-1).content[0];
  block.text = block.text.replace("UserPromptSubmit hook additional context: ", "");
  assert.ok(inspectRequest(body, "claude").problems.includes("hook"));
});

test("Pi rejects untrusted extras without copying them into the report", () => {
  const body = fixture("pi", 3);
  body.messages[0].content = body.messages[0].content.replace('"rg":', '"path":"PRIVATE","rg":');
  const record = inspectRequest(body, "pi");
  assert.ok(record.problems.includes("schema"));
  assert.ok(!JSON.stringify(record).includes("PRIVATE"));
});

test("bundle advice is separate from candidate state and static search instructions", () => {
  const body = fixture("pi", 2);
  const advice = "Peregrine 已提供 rg，查二进制先用 rg -a -F -b -o";
  const system = body.messages[0];
  system.content = advice + "\n" + system.content;
  const first = inspectRequest(body, "pi", "binary");
  assert.equal(first.sent.rg, "candidate");
  assert.equal(first.advice, false);
  system.content += "\n" + advice;
  assert.equal(inspectRequest(body, "pi", "binary").advice, true);
  const missing = inspectRequest(fixture("pi", 0), "pi", "missing");
  assert.equal(missing.sent.rg, "not_found");
  assert.equal(missing.advice, false);
});
