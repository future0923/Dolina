// Identify each main request by its user question, even if the entire snapshot is missing.
const phases = ["Initial launch", "Same process", "After a PATH contents change", "After CLI restart with changed PATH contents"];
const expected = ["not_found", "not_found", "candidate", "not_found"];
const tools = ["rg", "grep", "git"];
const marker = "Peregrine local launch PATH (";
const piMarker = "Peregrine 当前搜索环境 ";
const version = /^[0-9a-f]{8}$/;

function text({ content }) {
  if (typeof content === "string") return content;
  return (content ?? []).filter(p => ["text", "input_text"].includes(p.type)).map(p => p.text).join("\n");
}

function keysMatch(data, names) {
  return !!data && Object.keys(data).length === names.length && names.every(k => Object.hasOwn(data, k));
}

// Compare the full native envelope, then normalize only the fields the model
// was asked to copy. Drop malformed payloads instead of logging their values.
function normalize(data, engine, state, problems) {
  let facts = data;
  if (engine === "pi") {
    const native = data?.native_search === "verified";
    const names = ["tools", "os", "target", "shell", ...(native ? ["native_search"] : [])];
    if (!keysMatch(data, names) || !keysMatch(data.tools, tools) ||
        data.target !== "local" || data.os !== (process.platform === "darwin" ? "macos" : "linux") || data.shell !== "posix") {
      problems.push("schema");
    }
    const { tools: values, ...other } = data ?? {};
    facts = { ...values, ...other };
  } else if (engine === "opencode") {
    if (!keysMatch(data, [...tools, "revision"]) || typeof data.revision !== "string" || !version.test(data.revision)) {
      problems.push("schema");
    }
  } else if (!keysMatch(data, [...tools, "mode"]) || data.mode !== (engine === "claude" ? "ask" : "accept_edits")) {
    problems.push("schema");
  }
  if (facts?.rg !== state || facts?.grep !== "candidate" || facts?.git !== "candidate") problems.push("tools");
  return facts;
}

export function inspectRequest(body, engine = "opencode", bundle = false) {
  const messages = engine === "codex" ? body.input : body.messages;
  const role = engine === "codex" ? "developer" : "system";
  const users = messages.filter(m => m.role === "user").map(text);
  // OpenCode also copies the question into a separate tool-less title request.
  const index = engine === "opencode" && !body.tools?.length ? -1 : bundle ? 0
    : phases.findIndex(phase => users.at(-1)?.includes(phase + ". Read the current Peregrine"));
  const problems = [];
  const hasHint = s => s.includes(marker) || s.includes(piMarker);
  if (users.some(s => hasHint(s) || /"(?:revision|rg)"\s*:/.test(s))) problems.push("user-injection");
  const outside = messages.filter(m => m.role !== role && !["user", "assistant"].includes(m.role)).map(text);
  if (outside.some(hasHint) || hasHint(text({ content: body.system })) || hasHint(body.instructions ?? "")) {
    problems.push("wrong-role");
  }
  const context = messages.filter(m => m.role === role).map(text).join("\n");
  const pi = engine === "pi";
  const chunks = context.split(pi ? piMarker : marker);
  if (context.includes(pi ? marker : piMarker)) problems.push("wrong-format");
  if (index < 0) {
    if (chunks.length > 1) problems.push("auxiliary-injection");
    return { index, problems };
  }

  // Native developer/hook records persist in history. The second question
  // reuses the first record. A state change and a resume each append one.
  const history = engine === "codex" || engine === "claude";
  const sequence = history ? [0, 2, 3].filter(turn => turn <= index) : [index];
  if (chunks.length - 1 !== sequence.length) problems.push(chunks.length - 1 > sequence.length ? "duplicate" : "missing");
  if (engine === "opencode" && (context.match(/"revision"\s*:/g) ?? []).length > 1) problems.push("duplicate");
  let sent;
  for (const [i, chunk] of chunks.slice(1).entries()) {
    if (engine === "claude" && !chunks[i].endsWith("UserPromptSubmit hook additional context: ")) problems.push("hook");
    const line = chunk.split("\n")[pi ? 0 : 1];
    let data;
    try { data = JSON.parse(line); } catch { /* normalize reports bad schema */ }
    sent = normalize(data, engine, bundle === "missing" ? "not_found" : bundle ? "candidate" : expected[sequence[i]], problems);
  }
  // The stable prompt also names these flags. Only score the fixed advice
  // following the current runtime snapshot, not text elsewhere in context.
  const advice = chunks.length > 1 && /Peregrine 已提供 rg[^\n]*rg -a -F -b -o/.test(chunks.at(-1));
  return { index, problems, sent: problems.length ? null : sent, ...(bundle ? { advice } : {}) };
}

export function assess(requests, replies, live, completed) {
  const issues = requests.flatMap(r => r.problems.map(p => (r.index + 1) + "/" + p));
  // An HTTP retry has its own request, but no assistant reply of its own.
  const httpErrors = requests.filter(r => r.httpError).map(r => ({ turn: r.index + 1, status: r.httpError }));
  const main = requests.filter(r => r.index >= 0 && !r.httpError);
  const rows = expected.map((_, i) => {
    const req = main[i];
    if (!req) return { turn: i + 1, injection: "incomplete" };
    if (req.index !== i) issues.push((i + 1) + "/order");
    const sent = req.sent;
    const rev = sent?.revision;
    if (rev && ((i === 1 && main[0]?.sent && rev !== main[0].sent.revision) ||
        (i > 1 && main.slice(0, i).some(prev => prev.sent?.revision === rev)))) {
      issues.push((i + 1) + "/revision");
    }
    const row = { turn: i + 1, sent, injection: issues.some(p => p.startsWith((i + 1) + "/")) || !sent ? "fail" : "pass" };
    if (!live || row.injection !== "pass" || replies[i] === undefined) return row;
    const reply = replies[i];
    const keys = [...tools, ...Object.keys(sent).filter(k => !tools.includes(k))];
    row.mismatch = keys.filter(key => sent[key] !== reply?.[key]);
    if (reply?.extra || Object.keys(reply ?? {}).some(k => k !== "extra" && !Object.hasOwn(sent, k))) row.mismatch.push("extra");
    return row;
  });
  if (main.length > expected.length) issues.push("extra-request");
  const injection = issues.length ? "fail" : main.length === expected.length ? "pass" : "incomplete";
  const checked = rows.filter(row => row.mismatch);
  const fields = checked.filter(row => !row.mismatch.some(key => tools.includes(key))).length;
  const exact = checked.filter(row => !row.mismatch.length).length;
  const adoption = !live ? "not-run" : injection !== "pass" ? "not-evaluable"
    : checked.length < expected.length || !completed ? "incomplete" : exact === expected.length ? "pass" : "mismatch";
  return { injection, issues, httpErrors, adoption, checked: checked.length, fields, exact, rows,
    exit: injection === "fail" ? 1 : !completed || injection === "incomplete" || adoption === "incomplete" ? 2
      : adoption === "mismatch" ? 3 : 0 };
}
