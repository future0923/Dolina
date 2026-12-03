// Loaded into every pi process Peregrine starts (`pi --mode rpc --extension <this file>`).
//
// pi runs tools without asking. This extension pauses tool calls that change
// files or run commands and asks the Peregrine window through
// `ctx.ui.select`, which RPC mode turns into an `extension_ui_request`.
//
// The select title is `peregrine-approval:<toolCallId>` so the window can attach
// the request to the tool card it already shows from `tool_execution_start`.

const READ_ONLY_TOOLS = new Set(["read", "grep", "find", "ls", "tool_search"]);
const EDIT_TOOLS = new Set(["edit", "write"]);
const MODES = ["ask", "auto-edit", "full"];

export const ALLOW = "allow";
export const ALLOW_SESSION = "allow-session";
export const DENY = "deny";

export default function (pi: any) {
  // ask: confirm edits and commands. auto-edit: confirm commands only. full: never ask.
  let mode = MODES.includes(process.env.PEREGRINE_APPROVAL ?? "") ? process.env.PEREGRINE_APPROVAL : "ask";
  const allowedForSession = new Set<string>();

  pi.registerCommand("peregrine-approval", {
    description: "Set Peregrine approval mode: ask, auto-edit, or full",
    handler: async (args: string) => {
      const next = (args ?? "").trim();
      if (MODES.includes(next)) mode = next;
    },
  });

  pi.on("tool_call", async (event: any, ctx: any) => {
    if (ctx.mode !== "rpc" || mode === "full") return;
    const tool = event.toolName as string;
    if (READ_ONLY_TOOLS.has(tool) || allowedForSession.has(tool)) return;
    if (mode === "auto-edit" && EDIT_TOOLS.has(tool)) return;

    const choice = await ctx.ui.select(`peregrine-approval:${event.toolCallId}`, [ALLOW, ALLOW_SESSION, DENY]);
    if (choice === ALLOW) return;
    if (choice === ALLOW_SESSION) {
      allowedForSession.add(tool);
      return;
    }
    return { block: true, reason: "The user declined this tool call." };
  });
}
