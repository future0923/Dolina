import assert from "node:assert/strict";
import test from "node:test";
import { assess, inspectRequest } from "./opencode-search.mjs";

const phases = ["Initial launch", "Same process", "After a PATH contents change", "After CLI restart with changed PATH contents"];
const states = ["11111111", "11111111", "22222222", "33333333"].map((revision, i) => ({
  revision, rg: i === 2 ? "candidate" : "not_found", git: "candidate", grep: "candidate",
}));
const hint = i => "Peregrine local launch PATH (macos) for the current request\n" + JSON.stringify(states[i]);
function request(i, context = hint(i)) {
  return {
    tools: [{ type: "function" }],
    messages: [
      { role: "system", content: [{ type: "text", text: context }] },
      { role: "assistant", content: JSON.stringify(states[0]) },
      { role: "user", content: phases[i] + ". Read the current Peregrine local launch PATH snapshot." },
    ],
  };
}
const captured = states.map((_, i) => inspectRequest(request(i)));

test("a fixed stub never counts as a model pass; real replies are scored independently", () => {
  const offline = assess(captured, [], false, true);
  assert.equal(offline.injection, "pass");
  assert.equal(offline.adoption, "not-run");
  assert.equal(offline.checked, 0);
  assert.equal(offline.exit, 0);
  const real = assess(captured, states, true, true);
  assert.equal(real.adoption, "pass");
  assert.equal(real.exact, 4);
});

test("inventing a valid new revision fails exact comparison despite correct tools", () => {
  const replies = structuredClone(states);
  replies[2].revision = "25739751";
  const report = assess(captured, replies, true, true);
  assert.equal(report.injection, "pass");
  assert.equal(report.adoption, "mismatch");
  assert.deepEqual(report.rows[2].mismatch, ["revision"]);
  assert.equal(report.fields, 4);
  assert.equal(report.exact, 3);
  assert.equal(report.exit, 3);
});

test("a stale answer after resume, extra content and invalid JSON cannot invalidate a good request", () => {
  const report = assess(captured, [null, { ...states[1], extra: true }, states[2], states[2]], true, true);
  assert.equal(report.injection, "pass");
  assert.equal(report.checked, 4);
  assert.equal(report.exact, 1);
  assert.deepEqual(report.rows[3].mismatch, ["rg", "revision"]);
});

test("even perfect answers cannot hide missing, stale, repeated or misplaced system facts", () => {
  const leaked = request(2);
  leaked.messages.at(-1).content += hint(2);
  const wrong = { ...states[2], rg: "not_found" };
  for (const bad of [
    request(2, ""), request(2, hint(2) + "\n" + hint(2)), leaked, request(2, hint(0)),
    request(2, hint(2).replace(states[2].revision, states[0].revision)),
    request(2, hint(2).replace(JSON.stringify(states[2]), JSON.stringify(wrong))),
  ]) {
    const rows = [...captured];
    rows[2] = inspectRequest(bad);
    const report = assess(rows, states, true, true);
    assert.equal(report.injection, "fail");
    assert.equal(report.adoption, "not-evaluable");
    assert.equal(report.exit, 1);
  }
});

test("title requests must have no hint; missing evidence and provider failures are incomplete", () => {
  const title = request(0, "");
  delete title.tools;
  assert.equal(assess([inspectRequest(title), ...captured], states, true, true).exit, 0);
  title.messages[0].content = hint(0);
  assert.equal(assess([inspectRequest(title), ...captured], states, true, true).injection, "fail");
  assert.equal(assess(captured.slice(0, 2), states, true, false).injection, "incomplete");
  assert.equal(assess(captured, states.slice(0, 3), true, false).adoption, "incomplete");
  assert.equal(assess(captured, states.slice(0, 3), true, false).exit, 2);
});

test("provider retries never become extra turns or model mismatches", () => {
  const retry = { ...captured[2], httpError: 429 };
  const before = [...captured.slice(0, 2), retry, retry];
  const partial = assess(before, states.slice(0, 2), true, false);
  assert.equal(partial.injection, "incomplete");
  assert.equal(partial.exit, 2);
  assert.equal(partial.httpErrors.length, 2);
  const recovered = assess([...before, ...captured.slice(2)], states, true, true);
  assert.equal(recovered.exit, 0);
  assert.equal(recovered.checked, 4);
});

test("revision must remain stable until a change, then be fresh even when a state returns", () => {
  for (const [turn, revision] of [[1, "ffaafafa"], [3, states[0].revision]]) {
    const rows = [...captured];
    rows[turn] = inspectRequest(request(turn, hint(turn).replace(states[turn].revision, revision)));
    const result = assess(rows, [], false, true);
    assert.equal(result.injection, "fail");
    assert.deepEqual(result.issues, [(turn + 1) + "/revision"]);
  }
});
