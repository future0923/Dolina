// Loaded into every pi process Dolina starts (`pi --mode rpc --extension <this file>`).
//
// pi runs tools without asking. This extension applies Dolina's permission
// mode and asks the Dolina window through `ctx.ui.select`, which RPC mode
// turns into an `extension_ui_request`.
//
// The select title is `dolina-approval:<toolCallId>` so the window can attach
// the request to the tool call it already shows from `tool_execution_start`.
//
// The window answers with a JSON string:
//   {"choice": "allow" | "allow-session" | "deny", "command"?: string, "reason"?: string}
// `command` replaces a bash command the user edited before allowing it.
// `reason` is passed back to the model when the user declines.
//
// DOLINA_APPROVED_MCP lists MCP servers whose write calls the Dolina window
// already approves at its bridge. Their tools skip pi's own prompt so the user is
// asked once; read-only mode still blocks them.

const READ_ONLY_TOOLS = new Set(["read", "grep", "find", "ls", "tool_search"]);
const EDIT_TOOLS = new Set(["edit", "write"]);
const MODES = ["read", "ask", "edits", "full"];

export const ALLOW = "allow";
export const ALLOW_SESSION = "allow-session";
export const DENY = "deny";

function parseAnswer(raw: string | undefined): { choice?: string; command?: string; reason?: string } {
  if (!raw) return {};
  try {
    const value = JSON.parse(raw);
    return typeof value === "object" && value ? value : { choice: String(value) };
  } catch {
    return { choice: raw };
  }
}

// Deliberately narrower than a shell parser. Never impose a limit on an
// ambiguous invocation, a pipeline, stdin, or an explicit timeout.
import { existsSync, lstatSync, readFileSync, realpathSync } from "node:fs";
import { homedir } from "node:os";
import { delimiter, isAbsolute, join, relative, resolve, sep } from "node:path";

function customShell(cwd: string): boolean {
  const agent = process.env.PI_CODING_AGENT_DIR || join(homedir(), ".pi", "agent");
  for (const path of [join(agent, "settings.json"), join(cwd, ".pi", "settings.json")]) {
    if (!existsSync(path)) continue;
    const settings = JSON.parse(readFileSync(path, "utf8"));
    if (settings.shellPath || settings.shellCommandPrefix) return true;
  }
  return false;
}

function knownSearch(name: string, bundled?: string): boolean {
  if (process.env.BASH_ENV || process.env.ENV || process.env["BASH_FUNC_" + name + "%%"]) return false;
  for (const dir of (process.env.PATH ?? "").split(delimiter)) {
    if (!isAbsolute(dir)) return false;
    const file = join(dir, name);
    if (!existsSync(file)) continue;
    const resolved = realpathSync(file);
    if (name === "rg" && bundled && /^[a-f0-9]{64}$/.test(bundled) &&
        dir.endsWith("/dolina-path") && resolved === file) {
      const stat = lstatSync(file);
      if (!stat.isFile() || !(stat.mode & 0o111) || stat.size > 8 * 1024 * 1024) return false;
      return createHash("sha256").update(readFileSync(file)).digest("hex") === bundled;
    }
    return ["/bin", "/usr/bin", "/usr/local/bin", "/opt/homebrew/bin"].some(d => resolved === join(d, name)) ||
      /^\/(?:opt\/homebrew|usr\/local)\/Cellar\/(?:grep|ripgrep)\/[^/]+\/bin\/(?:grep|rg)$/.test(resolved);
  }
  return false;
}

function simpleSearch(command: string, cwd: string, bundled?: string): boolean {
  const match = /^(rg|grep)(?: +-(?:n|F|i|in|ni|nF|Fn))* +(?:'[A-Za-z0-9_ .-]+'|[A-Za-z0-9_][A-Za-z0-9_.-]*) +(?:\.\/)?([A-Za-z0-9_][A-Za-z0-9_.-]*(?:\/[A-Za-z0-9_][A-Za-z0-9_.-]*)*)$/.exec(command);
  if (!match || command.includes("\n") || command.includes(" '-") || process.env.RIPGREP_CONFIG_PATH) return false;
  try {
    if (!knownSearch(match[1], bundled)) return false;
    let path = cwd;
    const parts = match[2].split("/");
    for (const part of parts) {
      path = join(path, part);
      const stat = lstatSync(path);
      if (stat.isSymbolicLink()) return false;
      if (stat.isFile()) return path === join(cwd, match[2]);
      if (!stat.isDirectory()) return false;
    }
    return match[1] === "rg" && ["src", "crates", "lib", "test", "tests"].includes(parts[0]);
  } catch { return false; }
}

function wantsLongRun(ctx: any): boolean {
  const entries = ctx.sessionManager?.getBranch?.() ?? [];
  for (let i = entries.length - 1; i >= 0; --i) {
    const message = entries[i].message;
    if (message?.role !== "user") continue;
    if (typeof message.content !== "string" && !Array.isArray(message.content)) return true;
    const text = typeof message.content === "string" ? message.content :
      message.content.filter((c: any) => c.type === "text").map((c: any) => c.text).join("\n");
    return /限时|超时|等到|等它|等完|等待|不限|别停|不要停|一直|跑完|慢慢|分钟|小时|秒|timeout|wait|until|long.running|no limit|\d+\s*(s|m|h)\b/i.test(text);
  }
  return true;
}

export function needsSearchLimit(input: any, context: any, bundled?: string): boolean {
  if (process.platform === "win32") return false;
  if (input.timeout != null || !simpleSearch(input.command, context.cwd, bundled)) return false;
  try { return !wantsLongRun(context); } catch { return false; }
}

// Private, request-only hints. Never interpolate environment strings, tool output,
// paths, RPC payloads or extension-supplied tool names into system instructions.
import { createHash } from "node:crypto";

function pathKey(): string {
  const ext = process.platform === "win32" ? process.env.PATHEXT : "";
  return createHash("sha256").update([process.cwd(), process.env.PATH, ext, ""].join("\0")).digest("hex");
}

const SEARCH = ["rg", "git", "grep"];

export function searchFailure(command: string, result: any) {
  // Only a single literal invocation of the built-in Bash tool, with both
  // structured status and a precise shell diagnostic. Exit 1 is often no match.
  const name = /^(rg|grep|git grep)(?: +(?:[A-Za-z0-9_./-]+|'[A-Za-z0-9_ ./-]+'))+$/.exec(command)?.[1].split(" ")[0];
  const detail = result?.structuredContent;
  if (!name || !result.isError || !detail || detail.truncated !== false) return;
  if (detail.exit_code === 127 &&
      new RegExp("^(?:/bin/|/usr/bin/)?bash: (?:line [0-9]+: )?" + name + ": command not found\\n?$").test(detail.output)) {
    return { name, state: "not_found" };
  }
  if (detail.exit_code === 126 &&
      new RegExp("^(?:/bin/|/usr/bin/)?bash: (?:line [0-9]+: )?(?:/[^\\n:]+/)?" + name + ": Permission denied\\n?$").test(detail.output)) {
    return { name, state: "restricted" };
  }
}

export function runtimeSearch(pi: any, permission: () => string) {
  let localCwd: string | undefined;
  let localBash: string | undefined;
  const bashSource = () => pi.getAllTools().find((t: any) => t.name === "bash")?.sourceInfo?.path;
  let generation = 0;
  let path = "";
  let expires = 0;
  let hints: Record<string, string> = {};
  let bundled: string | undefined;
  let refresh = false;
  const failures = new Map<string, { state: string; until: number }>();
  function invalidate() {
    generation++;
    expires = 0;
    hints = {};
    bundled = undefined;
    refresh = true;
    failures.clear();
  }

  async function update(ctx: any, key: string) {
    const epoch = generation;
    hints = {};
    bundled = undefined;
    const started = Date.now();
    const abort = new AbortController();
    const timer = setTimeout(() => abort.abort(), 80);
    try {
      const cancelled = new Promise<undefined>(resolve =>
        abort.signal.addEventListener("abort", () => resolve(undefined), { once: true }));
      // One re-read when the first request queued a background refresh. Both
      // share the same deadline. No command or model request is retried.
      for (let attempt = 0; attempt < 2; attempt++) {
        const raw = await Promise.race([cancelled, ctx.ui.select("dolina-runtime:v1",
          [refresh ? "refresh" : "search"], { signal: abort.signal })]);
        if (!raw || epoch !== generation || abort.signal.aborted) return;
        const data = JSON.parse(raw);
        const os = ({ darwin: "macos", linux: "linux" } as Record<string, string>)[process.platform];
        if (!os || data.os !== os || data.fingerprint !== key) return;
        refresh = false;
        if (data.valid_ms === 0 && !attempt) {
          // The host just queued a filesystem lookup. An immediate second
          // RPC can beat that worker. Keep the retry within the same 80 ms.
          await Promise.race([cancelled, new Promise<void>(resolve => setTimeout(resolve, 10))]);
          if (abort.signal.aborted || epoch !== generation) return;
          continue;
        }
        for (const name of SEARCH) {
          const state = data.tools?.[name];
          if (state === "candidate" || state === "not_found") hints[name] = state;
        }
        // Private RPC only. Never put the binary digest in the model context.
        if (hints.rg === "candidate" && typeof data.bundled_rg === "string" && /^[0-9a-f]{64}$/.test(data.bundled_rg)) bundled = data.bundled_rg;
        expires = started + Math.min(300_000, Math.max(0, Number(data.valid_ms) || 0));
        break;
      }
    } finally {
      clearTimeout(timer);
      abort.abort();
    }
  }

  pi.on("context_with_system", async (event: any, ctx: any) => {
    const [head, ...rest] = event.messages;
    if (ctx.mode !== "rpc" || head?.role !== "system" || !head.sections) return;
    try {
      const active = pi.getActiveTools();
      const native = pi.getAllTools().some((t: any) =>
        t.name === "grep" && active.includes("grep") && t.sourceInfo?.path === "builtin:grep");
      const facts: Record<string, any> = {};
      if (native) facts.native_search = "verified";
      if (permission() === "read") {
        facts.shell = "restricted";
      } else if (localBash && localBash === bashSource() &&
          localCwd === ctx.cwd && ctx.cwd === process.cwd() && active.includes("bash") &&
          ["darwin", "linux"].includes(process.platform) && !process.env.BASH_ENV && !process.env.ENV) {
        const key = pathKey();
        if (path && path !== key) invalidate();
        path = key;
        const epoch = generation;
        if (Date.now() >= expires) await update(ctx, key);
        if (epoch !== generation || key !== pathKey() || localBash !== bashSource()) return;
        const tools: Record<string, string> = {};
        for (const name of SEARCH) {
          if (process.env["BASH_FUNC_" + name + "%%"]) continue;
          const failure = failures.get(name);
          if (failure && failure.until > Date.now()) tools[name] = failure.state;
          else if (Date.now() < expires && hints[name]) tools[name] = hints[name];
        }
        if (Object.keys(tools).length) {
          facts.target = "local";
          facts.os = process.platform === "darwin" ? "macos" : "linux";
          facts.shell = "posix";
          facts.tools = tools;
        }
      }
      if (!Object.keys(facts).length) return;
      const advice = bundled && facts.tools?.rg === "candidate"
        ? "\nDolina 已提供 rg，启动路径已命中随包版本。以实际执行端权限为准。除非用户另有指定，Shell 默认用 rg -F 搜字面量、rg --files 找文件。查二进制先用 rg -a -F -b -o 定位，再限量读取附近字节。" : "";
      const sections = { ...head.sections, dolina_runtime: "Dolina 当前搜索环境 " + JSON.stringify(facts) + advice };
      return { messages: [{ ...head, sections }, ...rest] };
    } catch {
      // Older RPC implementations and missing metadata retain the stable policy.
    }
  });

  return {
    bind(cwd: string) {
      localCwd = cwd;
      localBash = bashSource();
    },
    invalidate,
    generation: () => generation,
    bundledRg: () => Date.now() < expires && pathKey() === path ? bundled : undefined,
    observe(epoch: number, command: string, result: any) {
      if (epoch !== generation || !path || pathKey() !== path) return;
      const failure = searchFailure(command, result);
      if (!failure) return;
      failures.set(failure.name, { state: failure.state, until: Date.now() + 30_000 });
      refresh = true;
      expires = 0;
    },
  };
}

function commandControl(pi: any, runtime?: ReturnType<typeof runtimeSearch>) {
  pi.on("session_start", async (_event: any, ctx: any) => {
    if (ctx.mode !== "rpc") return;
    try {
      const installed = pi.getAllTools().find((t: any) => t.name === "bash");
      if (installed?.sourceInfo?.path !== "builtin:bash" || !pi.getActiveTools().includes("bash") ||
          typeof AbortSignal.any !== "function" || customShell(ctx.cwd)) return;
      const { createBashTool } = await import("@earendil-works/pi-coding-agent");
      const bash = createBashTool(ctx.cwd);
      pi.registerTool({
        ...bash,
        async execute(id: string, input: any, signal: AbortSignal | undefined, update: any, context: any) {
          const epoch = runtime?.generation();
          const stop = new AbortController();
          const finished = new AbortController();
          const combined = signal ? AbortSignal.any([signal, stop.signal]) : stop.signal;
          // The pending select is a one-shot return channel on Pi's own private
          // RPC pipe. It is never presented as a question or kept in history.
          void context.ui.select("dolina-command:" + id, ["stop"], { signal: finished.signal })
            .then((value: string | undefined) => {
              if (value === "stop" && !finished.signal.aborted) stop.abort("stopped");
            }).catch(() => {});
          let timer: ReturnType<typeof setTimeout> | undefined;
          let partial = "";
          try {
            // execute sees the final input after approval edits and all hooks.
            if (needsSearchLimit(input, context, runtime?.bundledRg())) {
              timer = setTimeout(() => stop.abort("timeout"), 30_000);
            }
            const result = await bash.execute(id, input, combined, (result: any) => {
              partial = result.content?.find((c: any) => c.type === "text")?.text?.slice(-4096) ?? partial;
              update?.(result);
            }, context);
            // Losing the cwd (for example after a directory rename) must not
            // turn a completed command into a failed one.
            if (epoch !== undefined && !combined.aborted) {
              try { runtime?.observe(epoch, input.command, result); } catch { runtime?.invalidate(); }
            }
            return result;
          } catch (error) {
            if (stop.signal.aborted && combined.reason === stop.signal.reason &&
                error instanceof Error && error.message.endsWith("Command aborted")) {
              context.ui.setStatus("dolina-result:" + id, stop.signal.reason);
              const reason = stop.signal.reason === "timeout"
                ? "Search timed out after 30 seconds. Use partial output or narrow the search; do not repeat the same command."
                : "The user stopped this command. Continue without repeating it.";
              throw new Error(partial ? reason + "\nPartial command output:\n" + partial : reason);
            }
            throw error;
          } finally {
            clearTimeout(timer);
            finished.abort();
          }
        },
      });
      runtime?.bind(ctx.cwd);
    } catch {
      // Older Pi builds retain their native Bash and approval flow.
    }
  });
}

// The MCP response is authoritative. A model-supplied path, a cached root
// from another launch or a similarly named tool must never grant write access.
function testWorkspace(pi: any, service: string) {
  const merged = service.startsWith("dolina__");
  const name = merged ? service.slice("dolina__".length) : service;
  let root: string | undefined;
  pi.on("tool_result", (event: any, ctx: any) => {
    if (merged ? event.toolName !== "mcp__dolina__tool_call" || event.input?.name !== name + ".project_inspect"
               : event.toolName !== "mcp__" + name.replace(/[^A-Za-z0-9_]/g, "_") + "__project_inspect") return;
    root = undefined;
    if (event.isError) return;
    try {
      const { project, tests } = JSON.parse(event.content.find((part: any) => part.type === "text").text);
      if (realpathSync(project) !== realpathSync(ctx.cwd) || !isAbsolute(tests)) return;
      const dir = resolve(tests);
      if (dir === resolve(project) || dir === join(project, "testlab") ||
          /[/\\]teams[/\\][^/\\]+[/\\][^/\\]+$/.test(dir)) root = dir;
    } catch { /* A failed or malformed inspection cannot establish a writable root. */ }
  });
  return (cwd: string, file: unknown) => {
    if (!root || typeof file !== "string" || !file || /^(~|@|file:)/.test(file)) return false;
    const path = resolve(cwd, file);
    const local = relative(root, path);
    if (!local || isAbsolute(local) || local.split(sep).some(x => x === ".." || x === ".git")) return false;
    // A Playwright config can coexist with a product at the repo root.
    if (resolve(cwd) === root && !/^(tests|rules|kit|fixtures|flows|helpers|pages)([/\\]|$)|^(playwright\.config\.[cm]?[jt]s|testlab\.[\w.-]+|package(-lock)?\.json|tsconfig\.json|\.gitignore)$/.test(local)) return false;
    let part = root;
    try {
      if (lstatSync(root, {throwIfNoEntry:false})?.isSymbolicLink()) return false;
      for (const segment of local.split(sep)) {
        part = join(part, segment);
        const stat = lstatSync(part, {throwIfNoEntry:false});
        if (!stat) break;
        if (stat.isSymbolicLink() || (!stat.isDirectory() && (!stat.isFile() || stat.nlink > 1))) return false;
      }
      return true;
    } catch { return false; }
  };
}

// Do not let "accept edits" implicitly authorize editing outside the checkout.
function workspaceEdit(cwd: string, file: unknown): boolean {
  if (typeof file !== "string" || !file || /^(~|@|file:)/.test(file)) return false;
  const local = relative(cwd, resolve(cwd, file));
  if (!local || isAbsolute(local) || local.split(sep).some(x => x === ".." || x === ".git")) return false;
  try {
    let part = cwd;
    for (const segment of local.split(sep)) {
      part = join(part, segment);
      const stat = lstatSync(part, {throwIfNoEntry:false});
      if (!stat) break;
      if (stat.isSymbolicLink() || (!stat.isDirectory() && (!stat.isFile() || stat.nlink > 1))) return false;
    }
    return true;
  } catch { return false; }
}

export default function (pi: any) {
  const withinTests = process.env.DOLINA_TEST_SERVICE ? testWorkspace(pi, process.env.DOLINA_TEST_SERVICE) : undefined;
  delete process.env.DOLINA_TEST_SERVICE;
  let mode = MODES.includes(process.env.DOLINA_APPROVAL ?? "") ? process.env.DOLINA_APPROVAL : "ask";
  const injectedProviders = process.env.DOLINA_PI_PROVIDERS;
  delete process.env.DOLINA_PI_PROVIDERS;
  if (injectedProviders && typeof pi.registerProvider === "function") {
    try {
      const providers = JSON.parse(injectedProviders);
      if (Array.isArray(providers)) {
        for (const p of providers) {
          if (!p || typeof p.id !== "string" || !p.id) continue;
          try {
            pi.registerProvider(p.id, {
              baseUrl: p.baseUrl,
              api: p.api,
              apiKey: p.apiKeyEnv ? `$${p.apiKeyEnv}` : "no-key",
              models: Array.isArray(p.models)
                ? p.models.map((m: any) => ({
                    id: m.id,
                    name: m.name || m.id,
                    reasoning: Boolean(m.reasoning),
                    input: Array.isArray(m.input) ? m.input : ["text"],
                    contextWindow: Number(m.contextWindow) || 128000,
                    maxTokens: Number(m.maxTokens) || 8192,
                    cost: m.cost ?? { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
                  }))
                : [],
            });
          } catch (error) {
            console.error(`Dolina could not register provider ${p.id}: ${error}`);
          }
        }
      }
    } catch (error) {
      console.error(`Dolina could not parse DOLINA_PI_PROVIDERS: ${error}`);
    }
  }
  const runtime = process.env.DOLINA_RUNTIME_SEARCH === "1" ? runtimeSearch(pi, () => mode) : undefined;
  delete process.env.DOLINA_RUNTIME_SEARCH;
  if (process.env.DOLINA_COMMAND_CONTROL === "1") commandControl(pi, runtime);
  delete process.env.DOLINA_COMMAND_CONTROL;
  const preferences = process.env.DOLINA_USER_PREFERENCES;
  delete process.env.DOLINA_USER_PREFERENCES;
  if (preferences) {
    pi.on("context", (event: any) => {
      const messages = event.messages.slice();
      const index = messages.findIndex((message: any) => message.role === "user");
      if (index < 0) return;
      const message = messages[index];
      const content = typeof message.content === "string" ? [{ type: "text", text: message.content }] : message.content;
      messages[index] = { ...message, content: [...content, { type: "text", text: preferences }] };
      return { messages };
    });
  }
  const servers = process.env.DOLINA_SESSION_MCP;
  const approvedPrefixes: string[] = [];
  try {
    for (const name of JSON.parse(process.env.DOLINA_APPROVED_MCP ?? "[]")) {
      approvedPrefixes.push(`mcp__${String(name).replace(/[^A-Za-z0-9_]/g, "_")}__`);
    }
  } catch {}
  // Native errors never pass through the MCP bridge. Keep only per-turn
  // digests, and leave the tool's own evidence and status intact.
  if (approvedPrefixes.includes("mcp__dolina_work__")) {
    const failures = new Set<string>();
    let warned = false;
    pi.on("agent_start", () => { failures.clear(); warned = false; });
    pi.on("tool_result", (event: any, ctx: any) => {
      if (ctx.mode !== "rpc" || mode === "read" || warned || !event.isError ||
          !["read", "ls", "grep", "find", "bash"].includes(event.toolName) ||
          !Array.isArray(event.content)) return;
      const message = event.content.find((part: any) => part.type === "text")?.text;
      if (typeof message !== "string" || !message || /cancel|abort|denied|declined|reject|interrupt|拒绝|停止|取消/i.test(message)) return;
      const digest = createHash("sha256").update(event.toolName).update(message.slice(0, 4096)).digest("hex");
      if (!failures.has(digest)) {
        if (failures.size < 12) failures.add(digest);
        return;
      }
      warned = true;
      return {content: [...event.content, {type:"text", text:"Dolina · 同类失败已重复。核对条件和首个错误，按授权范围换方法验证，保留待办。"}]};
    });
  }
  if (servers && typeof pi.registerMcpServer === "function") {
    for (const [name, config] of Object.entries(JSON.parse(servers))) {
      try {
        // Dolina already applies tool filtering/merging at the bridge.
        // Direct exposure uses Pi's normal tool-call approval, not code mode.
        pi.registerMcpServer(name, { ...(config as object), exposure: "direct" });
      } catch (error) {
        console.error(`Dolina could not register MCP server ${name}: ${error}`);
      }
    }
  }
  // Session grants belong to one mode only.
  const allowedForSession = new Set<string>();
  const builtin = (name: string) => {
    const info = pi.getAllTools?.().find((item: any) => item.name === name);
    return !info?.sourceInfo || info.sourceInfo.path === `builtin:${name}`;
  };

  pi.registerCommand("dolina-approval", {
    description: "Set Dolina permission mode: read, ask, edits, or full",
    handler: async (args: string) => {
      const next = (args ?? "").trim();
      if (MODES.includes(next) && next !== mode) {
        allowedForSession.clear();
        mode = next;
        runtime?.invalidate();
      }
    },
  });

  pi.on("tool_call", async (event: any, ctx: any) => {
    // Full access applies to native edits even when Test Lab is enabled.
    // Keep tracking inspections so switching back restores the current scope.
    if (ctx.mode !== "rpc" || mode === "full") return;
    const tool = event.toolName as string;
    if (withinTests && mode !== "read" && EDIT_TOOLS.has(tool) && !withinTests(ctx.cwd, event.input?.path)) {
      const file = String(event.input?.path ?? "");
      const allowed = file && await ctx.ui.confirm("允许本次修改测试工程以外的文件？", file);
      if (!allowed) return {block:true, reason:"仅允许在 project_inspect 确认的测试工程内编写用例。业务工程不能修改，请勿通过命令绕过。"};
      return;
    }
    if (READ_ONLY_TOOLS.has(tool) && builtin(tool)) return;
    if (tool === "mcp__dolina_images__view_image" && approvedPrefixes.includes("mcp__dolina_images__")) return;
    // Dolina caps each delegate at the calling session’s permissions.
    if (tool.startsWith("mcp__dolina_crew__") && approvedPrefixes.includes("mcp__dolina_crew__")) return;
    if (mode === "read") {
      return { block: true, reason: "Dolina is in read-only mode. Only read and search tools are allowed." };
    }
    if (mode === "edits" && builtin(tool) && EDIT_TOOLS.has(tool) &&
        (withinTests || workspaceEdit(ctx.cwd, event.input?.path))) return;
    if (allowedForSession.has(tool)) return;
    if (approvedPrefixes.some((prefix) => tool.startsWith(prefix))) return;

    const answer = parseAnswer(await ctx.ui.select(`dolina-approval:${event.toolCallId}`, [ALLOW, ALLOW_SESSION, DENY]));
    if (answer.choice === ALLOW || answer.choice === ALLOW_SESSION) {
      if (answer.choice === ALLOW_SESSION) allowedForSession.add(tool);
      if (tool === "bash" && typeof answer.command === "string" && answer.command.trim()) {
        event.input.command = answer.command;
      }
      return;
    }
    const reason = answer.reason?.trim();
    return {
      block: true,
      reason: reason ? `The user declined this tool call and said: ${reason}` : "The user declined this tool call.",
    };
  });
}
