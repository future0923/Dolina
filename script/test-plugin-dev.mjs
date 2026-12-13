#!/usr/bin/env node
// End-to-end smoke for the local authoring CLI and the actual Rust/Node watcher.
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { mkdtemp, mkdir, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";

const qa = await mkdtemp(join(tmpdir(), "peregrine-plugin-dev-test-"));
const scratch = join(qa, "scratch");
const source = join(qa, "package with spaces");
const cli = fileURLToPath(new URL("./peregrine-plugin.mjs", import.meta.url));
const env = { ...process.env, TMPDIR: scratch, TMP: scratch, TEMP: scratch, PEREGRINE_DATA_DIR: join(qa, "app-data") };
let watcher, closed, events = [], stderr = "";

function command(args, ok = true) {
  const result = spawnSync(process.execPath, [cli, ...args], { env, encoding: "utf8", timeout: 25_000 });
  if (result.error) throw result.error;
  assert.equal(result.status === 0, ok, `${args.join(" ")}\n${result.stdout}\n${result.stderr}`);
  return result.stdout.trim();
}

async function until(check, context) {
  const deadline = Date.now() + 12_000;
  do {
    const found = await check();
    if (found) return found;
    await delay(45);
  } while (Date.now() < deadline);
  throw Error(`${context}\n${stderr}\n${JSON.stringify(events)}`);
}

const waits = (cursor, event, where = () => true) => until(() => events.slice(cursor).find((e) => e.event === event && where(e)), `waiting for ${event}`);

try {
  await mkdir(scratch);
  command(["new", source, "qa.local-worker"]);
  const validated = JSON.parse(command(["validate", source]));
  assert(validated.valid);
  await writeFile(join(source, ".env"), "FIXTURE_SECRET=do-not-pack\n");
  command(["pack", source, join(qa, "bad.tar"), ".env"], false);
  command(["watch", source, "command", "hello", "{}"], false);
  const bundle = join(qa, "worker.tar");
  const bundleAgain = join(qa, "worker-again.tar");
  const packed = JSON.parse(command(["pack", source, bundle]));
  assert.deepEqual(packed.files, ["main.mjs", "peregrine-plugin.json", "sdk.d.mts", "sdk.mjs"]);
  assert.deepEqual(packed.files, validated.files);
  assert.equal(packed.digest, validated.digest);
  command(["pack", source, bundleAgain]);
  assert.deepEqual(await readFile(bundle), await readFile(bundleAgain));
  const unpack = join(qa, "unpacked");
  await mkdir(unpack);
  const extracted = spawnSync("tar", ["-xf", bundle, "-C", unpack], { encoding: "utf8" });
  assert.equal(extracted.status, 0, extracted.stderr);
  assert.deepEqual(JSON.parse(command(["run", unpack, "--trust-local-code", "command", "hello", "{}"])).result, { message: "Hello, Peregrine" });
  console.log("OK scaffold, validation, deterministic allowlisted pack, and execution of the extracted Worker");

  const manifestFile = join(source, "peregrine-plugin.json");
  const entry = join(source, "main.mjs");
  const helper = join(source, "greeting.mjs");
  const manifest = JSON.parse(await readFile(manifestFile, "utf8"));
  manifest.files.push("greeting.mjs");
  manifest.capabilities = ["storage:own"];
  const writeManifest = () => writeFile(manifestFile, JSON.stringify(manifest));
  const main = `import { serve } from './sdk.mjs'; import { greeting } from './greeting.mjs';
serve({commands:{async hello(_,host){
  const count = (await host.storage.get('count') ?? 0) + 1;
  await host.storage.set('count', count); return {greeting, count};
}}});`;
  await writeManifest();
  await writeFile(helper, "export const greeting = 'v1';\n");
  await writeFile(entry, main);
  watcher = spawn(process.execPath, [cli, "watch", source, "--trust-local-code", "command", "hello", "{}"], { env, stdio: ["ignore", "pipe", "pipe"] });
  closed = new Promise((resolve) => watcher.once("close", (code, signal) => resolve({ code, signal })));
  watcher.stderr.on("data", (data) => { stderr += data; });
  createInterface({ input: watcher.stdout }).on("line", (line) => events.push(JSON.parse(line)));
  assert.deepEqual((await waits(0, "result")).result, { greeting: "v1", count: 1 });
  let cursor = events.length;
  await writeFile(join(source, "notes.txt"), "not a declared package input");
  await delay(850);
  assert.equal(events.length, cursor, "an unrelated edit must not reload the Worker");
  await writeFile(helper, "export const greeting = 'v2';\n");
  assert.deepEqual((await waits(cursor, "result")).result, { greeting: "v2", count: 2 });
  console.log("OK reloading a declared module preserves temporary state and ignores unrelated files");

  cursor = events.length;
  manifest.capabilities.push("notifications");
  await writeManifest();
  await waits(cursor, "blocked", (e) => e.reason === "permission_changed");
  assert(!events.slice(cursor).some((e) => e.event === "reload"));
  cursor = events.length;
  manifest.capabilities.pop();
  await writeManifest();
  assert.deepEqual((await waits(cursor, "result")).result, { greeting: "v2", count: 3 });

  cursor = events.length;
  await writeFile(entry, "this is not valid JavaScript (");
  await waits(cursor, "error", (e) => e.stage === "invoke");
  cursor = events.length;
  await writeFile(entry, main);
  assert.deepEqual((await waits(cursor, "result")).result, { greeting: "v2", count: 4 });
  console.log("OK no silent permission changes; fixing a broken entry resumes execution");

  // Announce readiness through the existing storage grant. No filesystem
  // permission outside the watcher's private state is required.
  const states = (await readdir(scratch)).filter(name => name.startsWith("peregrine-worker-watch-"));
  assert.equal(states.length, 1);
  const storage = join(scratch, states[0], manifest.id, "storage.json");
  await writeFile(entry, `import { serve } from './sdk.mjs';
serve({commands:{async hello(_,host){await host.storage.set("workerPid", process.pid);
return new Promise(() => { setInterval(() => {}, 1000); });}}});`);
  const pid = await until(async () => JSON.parse(await readFile(storage, "utf8")).workerPid, "running Worker PID");
  assert(Number.isSafeInteger(pid) && pid > 0);
  process.kill(pid, 0);
  watcher.kill("SIGINT");
  assert.deepEqual(await Promise.race([closed, delay(4000, "shutdown timeout", { ref: false })]), { code: 130, signal: null });
  await until(() => { try { process.kill(pid, 0); return false; } catch (error) { return error.code === "ESRCH"; } }, "Worker was not reaped");
  assert.deepEqual(await readdir(scratch), []);
  console.log("OK Ctrl-C stops a running Worker and removes its isolated scratch state");
} finally {
  if (watcher?.exitCode === null) {
    watcher.kill("SIGTERM");
    await Promise.race([closed, delay(4000, null, { ref: false })]);
  }
  await rm(qa, { recursive: true, force: true });
}
