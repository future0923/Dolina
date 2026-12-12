// Loaded into every pi process Peregrine starts (`pi --mode rpc --extension <this file>`).
//
// pi runs tools without asking. This extension applies Peregrine's permission
// mode and asks the Peregrine window through `ctx.ui.select`, which RPC mode
// turns into an `extension_ui_request`.
//
// The select title is `peregrine-approval:<toolCallId>` so the window can attach
// the request to the tool call it already shows from `tool_execution_start`.
//
// The window answers with a JSON string:
//   {"choice": "allow" | "allow-session" | "deny", "command"?: string, "reason"?: string}
// `command` replaces a bash command the user edited before allowing it.
// `reason` is passed back to the model when the user declines.
//
// PEREGRINE_APPROVED_MCP lists MCP servers whose write calls the Peregrine window
// already approves at its bridge. Their tools skip pi's own prompt so the user is
// asked once; read-only mode still blocks them.

const READ_ONLY_TOOLS = new Set(["read", "grep", "find", "ls", "tool_search"]);
const EDIT_TOOLS = new Set(["edit", "write"]);
const MODES = ["read", "ask", "full"];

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

export default function (pi: any) {
  const servers = process.env.PEREGRINE_SESSION_MCP;
  const approvedPrefixes: string[] = [];
  try {
    for (const name of JSON.parse(process.env.PEREGRINE_APPROVED_MCP ?? "[]")) {
      approvedPrefixes.push(`mcp__${String(name).replace(/[^A-Za-z0-9_]/g, "_")}__`);
    }
  } catch {}
  if (servers && typeof pi.registerMcpServer === "function") {
    for (const [name, config] of Object.entries(JSON.parse(servers))) {
      try {
        // Peregrine already applies tool filtering/merging at the bridge.
        // Direct exposure uses Pi's normal tool-call approval, not code mode.
        pi.registerMcpServer(name, { ...(config as object), exposure: "direct" });
      } catch (error) {
        console.error(`Peregrine could not register MCP server ${name}: ${error}`);
      }
    }
  }
  // read: block everything but reading. ask: confirm commands. full: never ask.
  let mode = MODES.includes(process.env.PEREGRINE_APPROVAL ?? "") ? process.env.PEREGRINE_APPROVAL : "ask";
  const allowedForSession = new Set<string>();

  pi.registerCommand("peregrine-approval", {
    description: "Set Peregrine permission mode: read, ask, or full",
    handler: async (args: string) => {
      const next = (args ?? "").trim();
      if (MODES.includes(next)) mode = next;
    },
  });

  pi.on("tool_call", async (event: any, ctx: any) => {
    if (ctx.mode !== "rpc" || mode === "full") return;
    const tool = event.toolName as string;
    if (READ_ONLY_TOOLS.has(tool)) return;
    if (tool === "mcp__peregrine_images__view_image" && approvedPrefixes.includes("mcp__peregrine_images__")) return;
    if (mode === "read") {
      return { block: true, reason: "Peregrine is in read-only mode. Only read and search tools are allowed." };
    }
    if (EDIT_TOOLS.has(tool) || allowedForSession.has(tool)) return;
    if (approvedPrefixes.some((prefix) => tool.startsWith(prefix))) return;

    const answer = parseAnswer(await ctx.ui.select(`peregrine-approval:${event.toolCallId}`, [ALLOW, ALLOW_SESSION, DENY]));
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
