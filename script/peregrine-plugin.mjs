#!/usr/bin/env node
import { spawn, spawnSync } from "node:child_process";
import { copyFileSync, mkdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../", import.meta.url));
const [verb, directory, ...args] = process.argv.slice(2);
const usage = `Usage:
  node script/peregrine-plugin.mjs new <directory> <namespace.plugin>
  node script/peregrine-plugin.mjs validate <directory>
  node script/peregrine-plugin.mjs pack <directory> <output.tar> [package-relative-file ...]
  node script/peregrine-plugin.mjs run <directory> --trust-local-code command <id> <json>
  node script/peregrine-plugin.mjs run <directory> --trust-local-code hook <test text>
  node script/peregrine-plugin.mjs run <directory> --trust-local-code view <id> [action-id]
  node script/peregrine-plugin.mjs run <directory> --trust-local-code status <id>
  node script/peregrine-plugin.mjs run <directory> --trust-local-code message <id> [action-id]
  node script/peregrine-plugin.mjs watch <directory> --trust-local-code command <id> <json>
  node script/peregrine-plugin.mjs watch <directory> --trust-local-code hook <test text>

run and watch execute trusted local code. This is not an OS sandbox.`;

function watch(bin, invocation, env) {
  return new Promise((resolveWatch, reject) => {
    const child = spawn(bin, ["--plugin-worker-watch", ...invocation], {
      env, stdio: ["pipe", "inherit", "inherit"],
      // Let the Rust host see EOF and clean up, rather than sending SIGINT to
      // the entire development group on Unix.
      detached: process.platform !== "win32",
    });
    let interruption;
    const stop = (code) => {
      interruption ??= code;
      child.stdin.end();
    };
    const ctrlC = () => stop(130);
    const terminate = () => stop(143);
    process.on("SIGINT", ctrlC);
    process.on("SIGTERM", terminate);
    const cleanup = () => {
      process.off("SIGINT", ctrlC);
      process.off("SIGTERM", terminate);
    };
    child.stdin.on("error", () => { /* child exit supplies the final status */ });
    child.once("error", (error) => { cleanup(); reject(error); });
    child.once("close", (code) => { cleanup(); resolveWatch(interruption ?? code ?? 1); });
  });
}

try {
  if (!directory) throw new Error(usage);
  const target = resolve(directory);
  if (verb === "new" && args.length === 1) {
    const [id] = args;
    if (id.length > 64 || id.startsWith("peregrine.") || !/^[a-z][a-z0-9-]*(?:\.[a-z][a-z0-9-]*)+$/.test(id)) {
      throw new Error("Use a lowercase namespace.plugin ID outside peregrine.*.");
    }
    mkdirSync(target);
    const sdk = join(root, "sdk", "typescript");
    copyFileSync(join(sdk, "index.mjs"), join(target, "sdk.mjs"));
    copyFileSync(join(sdk, "index.d.ts"), join(target, "sdk.d.mts"));
    const manifest = {
      manifestVersion: 1, id, name: id, version: "0.1.0", api: "^1.3",
      execution: "worker", main: "main.mjs",
      files: ["sdk.mjs", "sdk.d.mts"],
      contributes: { commands: [{ id: "hello", title: "Say hello" }] },
    };
    writeFileSync(join(target, "peregrine-plugin.json"), JSON.stringify(manifest, null, 2) + "\n", { flag: "wx" });
    writeFileSync(join(target, "main.mjs"), 'import { serve } from "./sdk.mjs";\n\nserve({ commands: { hello: () => ({ message: "Hello, Peregrine" }) } });\n', { flag: "wx" });
    console.log(target);
  } else {
    const bin = process.env.PEREGRINE_BIN || join(root, "target", "debug", process.platform === "win32" ? "peregrine.exe" : "peregrine");
    const env = { ...process.env, PEREGRINE_PLUGIN_NODE: process.env.PEREGRINE_PLUGIN_NODE || process.execPath };
    let invocation;
    if (verb === "validate" && args.length === 0) invocation = ["validate", target];
    else if (verb === "pack" && args.length >= 1) invocation = ["pack", target, resolve(args[0]), ...args.slice(1)];
    else if ((verb === "run" || verb === "watch") && args[0] === "--trust-local-code") invocation = [args[0], target, ...args.slice(1)];
    else throw new Error(usage);
    if (verb === "watch") process.exitCode = await watch(bin, invocation, env);
    else {
      const value = spawnSync(bin, ["--plugin-worker-dev", ...invocation], { stdio: "inherit", env });
      if (value.error) throw value.error;
      process.exitCode = value.status ?? 1;
    }
  }
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
