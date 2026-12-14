import assert from "node:assert/strict"
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join } from "node:path"
import test from "node:test"

// Only the plugin loader is supplied by the CLI. Exercise the installed source
// with a real filesystem and a stub session, without requiring an npm install.
const source = (await readFile(new URL("../src/opencode_stream.mjs", import.meta.url), "utf8"))
  .replace('import { Plugin } from "@opencode/plugin"', "const Plugin = { define: value => value }")
const { default: plugin } = await import("data:text/javascript;base64," + Buffer.from(source).toString("base64"))

async function setup(t, enabled = true) {
  const dir = await mkdtemp(join(tmpdir(), "search fixture "))
  t.after(() => rm(dir, { recursive: true, force: true }))
  let context
  const env = process.env
  const patch = { PEREGRINE_OPENCODE_STREAM_DIR: dir, PEREGRINE_OPENCODE_RUNTIME: enabled ? "1" : "0" }
  const saved = Object.keys(patch).map(key => [key, env[key]])
  Object.assign(env, patch)
  try {
    const close = await plugin.setup({
      session: { hook(name, callback) { assert.equal(name, "context"); context = callback } },
      event: { async *subscribe() {} },
    })
    t.after(close)
  } finally {
    for (const [k, v] of saved) if (v === undefined) delete env[k]; else env[k] = v
  }
  const file = join(dir, "runtime.json")
  const publish = changes => writeFile(file, JSON.stringify({
    generation: 2, session: "main", expires: Date.now() + 28000,
    os: { darwin: "macos", win32: "windows", linux: "linux" }[process.platform],
    tools: { rg: "not_found", grep: "candidate", git: "unknown", extra: "secret" },
    ...changes,
  }))
  return { context, file, publish }
}

test("only the current session and fixed status values reach system context", async t => {
  const { context, publish, file } = await setup(t)
  async function prompt() {
    const event = { sessionID: "main", system: ["base"], messages: [{ role: "user", content: "hello" }] }
    await context(event)
    assert.deepEqual(event.messages, [{ role: "user", content: "hello" }])
    assert.equal(event.system[0], "base")
    return event.system.slice(1)
  }
  assert.deepEqual(await prompt(), [])
  await publish()
  const first = await prompt()
  assert.equal(first.length, 1)
  assert.match(first[0].text, /No rg was found/)
  const { revision, ...tools } = JSON.parse(first[0].text.split("\n")[1])
  assert.match(revision, /^[a-f0-9]{8}$/)
  assert.deepEqual(tools, { rg: "not_found", grep: "candidate" })
  assert.deepEqual(await prompt(), first)
  for (const patch of [
    { session: "child" }, { os: "other" }, { generation: 1 }, { generation: "3" },
    { expires: Date.now() - 100 }, { expires: Date.now() + 600000 },
    { tools: { rg: "untrusted", grep: ["candidate"], any: "candidate" } },
    { padding: "x".repeat(2048) },
  ]) {
    await publish(patch)
    assert.deepEqual(await prompt(), [])
  }
  await writeFile(file, "{")
  assert.deepEqual(await prompt(), [])
  await publish({ generation: 3, tools: { rg: "candidate" } })
  const updated = (await prompt())[0].text
  assert.match(updated, /"rg":"candidate"/)
  assert.notEqual(JSON.parse(updated.split("\n")[1]).revision, revision)
  assert.match(updated, /environment changed/)
  assert.match(updated, /An rg candidate was found/)
  assert.doesNotMatch((await prompt())[0].text, /environment changed/)
  assert.doesNotMatch(updated, /not_found|已提供 rg/)
  await publish({ generation: 4, tools: { rg: "candidate" }, bundled_rg: true })
  const bundled = (await prompt())[0].text
  assert.match(bundled, /已提供 rg.*rg -a -F -b -o/)
  assert.notEqual(JSON.parse(bundled.split("\n")[1]).revision, JSON.parse(updated.split("\n")[1]).revision)
  await publish({ generation: 5, bundled_rg: true })
  assert.doesNotMatch((await prompt())[0].text, /已提供 rg/)
  await publish({ generation: 6, tools: { rg: "candidate" }, bundled_rg: "inject" })
  assert.doesNotMatch((await prompt())[0].text, /已提供 rg|inject/)
})

test("legacy conversations register no context callback", async t => {
  assert.equal((await setup(t, false)).context, undefined)
})
