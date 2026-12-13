import { createInterface } from "node:readline";

const VERSION = 1;
const MAX_FRAME = 8 * 1024 * 1024;

/** Start the protocol; stdout is reserved for JSON-RPC. Log on stderr. */
export function serve({ commands = {}, hooks = {}, views = {}, statusBarItems = {}, taskSources = {}, messageBlocks = {}, composerActions = {},
  commitMessage, reviewProviders = {}, handoffTargets = {}, automationActions = {}, automationTriggers = {}, jobs = {} }) {
  const pending = new Map();
  let next = 1;
  let initialized = false;
  const write = (frame) => {
    const line = JSON.stringify({ jsonrpc: "2.0", ...frame });
    if (Buffer.byteLength(line) > MAX_FRAME) throw new RangeError("frame_too_large");
    process.stdout.write(line + "\n");
  };
  const call = (method, params) => new Promise((resolve, reject) => {
    if (pending.size >= 32) return reject(new Error("too_many_host_requests"));
    const id = "w:" + next++;
    pending.set(id, { resolve, reject });
    try { write({ id, method, params }); } catch (error) { pending.delete(id); reject(error); }
  });
  const host = Object.freeze({
    has: (name) => call("host.has", { name }),
    storage: Object.freeze({
      get: (key) => call("storage.get", { key }),
      set: (key, value) => call("storage.set", { key, value }),
    }),
    settings: Object.freeze({ get: (key) => call("settings.get", { key }) }),
    notifications: Object.freeze({ show: (text) => call("notifications.show", { text }) }),
  });
  const sendError = (id, code, message) => write({ id, error: { code, message } });
  const input = createInterface({ input: process.stdin, crlfDelay: Infinity, terminal: false });
  input.on("line", async (line) => {
    let frame;
    try {
      if (Buffer.byteLength(line) > MAX_FRAME) throw new Error();
      frame = JSON.parse(line);
      if (frame?.jsonrpc !== "2.0") throw new Error();
    } catch {
      process.exit(78);
    }
    if (typeof frame.id === "string") {
      const waiting = pending.get(frame.id);
      if (!waiting) return;
      pending.delete(frame.id);
      if (frame.error) waiting.reject(Object.assign(new Error(frame.error.message), { code: frame.error.code }));
      else waiting.resolve(frame.result);
      return;
    }
    const { id, method, params = {} } = frame;
    if (!Number.isSafeInteger(id) || typeof method !== "string") process.exit(78);
    if (method === "initialize" && id === 0 && !initialized && params.protocolVersion === VERSION) {
      initialized = true;
      write({ id, result: { protocolVersion: VERSION } });
      return;
    }
    if (!initialized) return sendError(id, -32004, "not_initialized");
    try {
      if (method === "commands.run" && Object.hasOwn(commands, params.id)) {
        write({ id, result: (await commands[params.id](params.args, host)) ?? null });
      } else if (method === "hooks.run" && Object.hasOwn(hooks, params.name)) {
        await hooks[params.name](params.event, host);
        write({ id, result: null });
      } else if (method === "ui.render" && Object.hasOwn(views, params.view)) {
        write({ id, result: await views[params.view].render(host) });
      } else if (method === "ui.action" && Object.hasOwn(views, params.view) && typeof views[params.view].action === "function") {
        write({ id, result: await views[params.view].action(params.action, host) });
      } else if (method === "status.render" && Object.hasOwn(statusBarItems, params.id)) {
        write({ id, result: (await statusBarItems[params.id](host)) ?? null });
      } else if (["message.render", "message.action"].includes(method) && Object.hasOwn(messageBlocks, params.block)) {
        const block = messageBlocks[params.block];
        if (method === "message.render") {
          write({ id, result: (await block.render(params.event, host)) ?? null });
        } else if (typeof block.action === "function") {
          write({ id, result: await block.action(params.action, params.event, host) });
        } else {
          sendError(id, -32601, "method_not_found");
        }
      } else if (["composer.run", "composer.list", "composer.select"].includes(method) && Object.hasOwn(composerActions, params.id)) {
        const handler = composerActions[params.id][method.slice("composer.".length)];
        if (typeof handler !== "function") return sendError(id, -32601, "method_not_found");
        const result = method === "composer.select" ? await handler(params.choice, host) : await handler(host);
        write({ id, result: result ?? null });
      } else if (["tasks.list", "tasks.get", "tasks.write", "tasks.image", "tasks.lookup"].includes(method) && Object.hasOwn(taskSources, params.source)) {
        const source = taskSources[params.source];
        const handler = source[method.slice(6)];
        if (typeof handler !== "function") return sendError(id, -32601, "method_not_found");
        const result = await handler.call(source, params.connection, params.task);
        write({ id, result: result ?? null });
      } else if (method === "commitMessage.generate" && typeof commitMessage === "function") {
        write({ id, result: await commitMessage(params.changes, host) });
      } else if (method === "review.run" && Object.hasOwn(reviewProviders, params.provider)) {
        write({ id, result: await reviewProviders[params.provider](params.changes, host) });
      } else if (method === "handoff.send" && Object.hasOwn(handoffTargets, params.target)) {
        write({ id, result: await handoffTargets[params.target](params.handoff, host) });
      } else if (method.startsWith("jobs.") && Object.hasOwn(jobs, params.job) &&
          ["describe", "start", "lookup", "status", "cancel", "result"].includes(method.slice(5))) {
        write({ id, result: await jobs[params.job][method.slice(5)](params, host) });
      } else if (method === "automation.after" && Object.hasOwn(automationActions, params.action)) {
        write({ id, result: (await automationActions[params.action](params.run, host)) ?? {} });
      } else if (method === "automation.check" && Object.hasOwn(automationTriggers, params.trigger)) {
        write({ id, result: await automationTriggers[params.trigger](params.check, host) });
      } else {
        sendError(id, -32601, "method_not_found");
      }
    } catch (error) {
      sendError(id, Number.isSafeInteger(error?.code) ? error.code : -32000, "handler_failed");
    }
  });
  input.once("close", () => {
    for (const waiting of pending.values()) waiting.reject(new Error("host_closed"));
    pending.clear();
  });
}
