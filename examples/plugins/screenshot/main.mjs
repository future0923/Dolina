import { execFile } from "node:child_process";
import { mkdtemp, readFile, rm, stat } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { serve } from "./sdk.mjs";

const run = promisify(execFile);
const options = { timeout: 2400, maxBuffer: 16384 };
const maxImage = 2 * 1024 * 1024;

async function capture() {
  if (process.platform !== "darwin") throw Object.assign(new Error(), { code: -32061 });
  const script = fileURLToPath(new URL("./window.js", import.meta.url));
  const { stdout } = await run("/usr/bin/osascript", ["-l", "JavaScript", script, String(process.ppid)], options)
    .catch(() => { throw Object.assign(new Error(), { code: -32062 }); });
  const window = stdout.trim();
  if (!/^\d+$/.test(window)) throw Object.assign(new Error(), { code: -32062 });
  const directory = await mkdtemp(join(tmpdir(), "peregrine-capture-"));
  const image = join(directory, "current.png");
  try {
    await run("/usr/sbin/screencapture", ["-x", "-o", "-t", "png", "-l", window, image], options)
      .catch(() => { throw Object.assign(new Error(), { code: -32063 }); });
    if ((await stat(image)).size > maxImage) {
      await run("/usr/bin/sips", ["-Z", "1050", image], options);
    }
    if ((await stat(image)).size > maxImage) throw Object.assign(new Error(), { code: -32064 });
    return { kind: "image", name: "当前窗口.png", data: (await readFile(image)).toString("base64") };
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
}

serve({ composerActions: { capture: { run: capture } } });
