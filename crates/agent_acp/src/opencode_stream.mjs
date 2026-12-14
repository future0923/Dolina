import { Plugin } from "@opencode/plugin"
import { readFileSync, renameSync, writeFileSync } from "node:fs"
import { join } from "node:path"
import { open } from "node:fs/promises"
import { randomBytes } from "node:crypto"

// The file is a data source only. In particular, never forward strings from
// the project, config, command output or an arbitrary extra field.
async function searchContext(directory, event) {
  const file = await open(join(directory, "runtime.json"), "r")
  try {
    const bytes = Buffer.alloc(2049)
    const { bytesRead } = await file.read(bytes)
    if (bytesRead > 2048) return
    const data = JSON.parse(bytes.toString("utf8", 0, bytesRead))
    const os = { darwin: "macos", linux: "linux", win32: "windows" }[process.platform]
    if (!os || data.os !== os || typeof event.sessionID !== "string" || data.session !== event.sessionID ||
        !Number.isSafeInteger(data.expires) || Date.now() >= data.expires || data.expires > Date.now() + 300000) return
    const tools = {}
    for (const name of ["rg", "grep", "git"]) {
      const value = data.tools?.[name]
      if (value === "candidate" || value === "not_found") tools[name] = value
    }
    if (!Object.keys(tools).length) return
    return { generation: data.generation, os, tools, bundled: data.bundled_rg === true && tools.rg === "candidate" }
  } finally { await file.close() }
}

async function registerSearch(ctx, directory) {
  let latest = 0
  let previous
  let revision
  await ctx.session.hook("context", async (event) => {
    let timer
    try {
      const hint = await Promise.race([searchContext(directory, event),
        new Promise(resolve => { timer = setTimeout(() => resolve(undefined), 60) })])
      if (!hint || !Number.isSafeInteger(hint.generation) || hint.generation <= 0 || hint.generation < latest) return
      latest = hint.generation
      const state = JSON.stringify([hint.tools, hint.bundled])
      // Version the facts, not each request. Never expose a host, session,
      // path fingerprint or wall-clock identifier to distinguish revisions.
      if (previous !== state) revision = randomBytes(4).toString("hex")
      const update = previous && previous !== state ? "The environment changed. " : ""
      const advice = hint.tools.rg === "not_found" ? "No rg was found on this launch PATH. Prefer another search method. "
        : hint.bundled ? "Peregrine 已提供 rg，启动路径已命中随包版本。以实际执行端权限为准。除非用户另有指定，Shell 默认用 rg -F 搜字面量、rg --files 找文件。查二进制先用 rg -a -F -b -o 定位，再限量读取附近字节。 "
        : hint.tools.rg === "candidate" ? "An rg candidate was found on this launch PATH. " : ""
      const text = "Peregrine local launch PATH (" + hint.os + ") for the current request\n" +
        JSON.stringify({ revision, ...hint.tools }) + "\n" + update +
        "Use only this revision. It supersedes earlier answers, including after resume. " + advice +
        "Only the launcher PATH was checked. Candidates are unverified. Respect actual tool permissions and prefer native search."
      event.system.push({ type: "text", text })
      previous = state
    } catch {
      // Missing, stale, malformed or unsupported context leaves the request unchanged.
    } finally { clearTimeout(timer) }
  })
}

const maxBlocks = 128
const maxCharacters = 128 * 1024

export default Plugin.define({
  id: "peregrine-command-stream",
  async setup(ctx) {
    const directory = process.env.PEREGRINE_OPENCODE_STREAM_DIR
    if (!directory) return
    if (process.env.PEREGRINE_OPENCODE_RUNTIME === "1" && typeof ctx.session?.hook === "function") {
      try { await registerSearch(ctx, directory) } catch { /* keep the live event feed */ }
    }
    const request = join(directory, "request.json")
    const output = join(directory, "reply.json")
    const temp = join(directory, "reply.tmp")
    const controller = new AbortController()
    const sessions = new Map()
    let last = ""
    let watchedCall, watchedInbox, timer

    function publish() {
      try {
        const watch = JSON.parse(readFileSync(request, "utf8"))
        const turn = sessions.get(watch.session)
        if (!turn || turn.started < watch.sent_at || turn.overflow) return
        if (watchedCall !== watch.call) {
          watchedCall = watch.call
          watchedInbox = turn.inbox
        }
        if (watchedInbox !== turn.inbox) return
        const text = [...turn.blocks.values()].filter(Boolean).join("\n\n")
        const next = JSON.stringify({
          call: watch.call, session: watch.session, started_at: turn.started,
          inbox_at: turn.inboxAt, inbox: turn.inbox, text,
        })
        if (last === next) return
        writeFileSync(temp, next, { mode: 0o600 })
        renameSync(temp, output)
        last = next
      } catch {
        // The host has not requested a stream, or has already closed it.
      }
    }

    void (async () => {
      for await (const event of ctx.event.subscribe({
        types: ["session.inbox.enqueued", "session.execution.started", "session.text.started",
          "session.text.delta", "session.text.ended"],
        signal: controller.signal,
      })) {
        const data = event.data
        const session = data.sessionID
        if (typeof session !== "string" || !Number.isSafeInteger(event.created)) continue
        if (event.type === "session.inbox.enqueued" && data.item?.type === "user") {
          if (sessions.size >= 16 && !sessions.has(session)) sessions.delete(sessions.keys().next().value)
          sessions.set(session, { inboxAt: event.created, inbox: data.inboxID, started: 0,
            blocks: new Map(), size: 0, overflow: false })
          continue
        }
        const turn = sessions.get(session)
        if (!turn || event.created < turn.inboxAt) continue
        if (event.type === "session.execution.started") {
          if (!turn.started) turn.started = event.created
          continue
        }
        if (!turn.started || turn.overflow) continue
        const key = `${data.assistantMessageID}:${data.ordinal}`
        const old = turn.blocks.get(key) ?? ""
        const text = event.type === "session.text.ended" ? data.text
          : event.type === "session.text.delta" ? old + data.delta : old
        if (typeof text !== "string") continue
        turn.size += text.length - old.length
        if (turn.size > maxCharacters || (!turn.blocks.has(key) && turn.blocks.size >= maxBlocks)) {
          turn.blocks.clear()
          turn.overflow = true
        } else {
          turn.blocks.set(key, text)
          if (!timer && text) timer = setTimeout(() => { timer = undefined; publish() }, 65)
        }
      }
    })().catch(() => {})
    return () => { controller.abort(); clearTimeout(timer) }
  },
})
