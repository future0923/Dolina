import { Plugin } from "@opencode/plugin"
import { readFileSync, renameSync, writeFileSync } from "node:fs"
import { join } from "node:path"

const maxBlocks = 128
const maxCharacters = 128 * 1024

export default Plugin.define({
  id: "peregrine-command-stream",
  setup(ctx) {
    const directory = process.env.PEREGRINE_OPENCODE_STREAM_DIR
    if (!directory) return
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
