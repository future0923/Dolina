#!/usr/bin/env node
// Publisher-side tool. Build a relocatable developer kit from a successful
// desktop release. Only the runtime and its dependency closure are public.
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { parseArgs } from "node:util";

const sdkName = "dolina_desktop_sdk";
const publicCrates = new Set([sdkName, "dolina_gpui", "dolina_plugin_sdk"]);
const digest = file => createHash("sha256").update(readFileSync(file)).digest("hex");
const run = (command, ...args) => execFileSync(command, args, { encoding: "utf8", maxBuffer: 32 << 20 }).trim();

function sdkClosure(manifest, root) {
  const graph = JSON.parse(run("cargo", "metadata", "--locked", "--offline", "--format-version", "1",
    "--manifest-path", manifest, "--filter-platform", run("rustc", "--print", "host-tuple")));
  const nodes = new Map(graph.resolve.nodes.map(n => [n.id, n]));
  const included = new Set();
  function visit(id) {
    if (included.has(id)) return;
    included.add(id);
    for (const dep of nodes.get(id).deps) {
      if (dep.dep_kinds.some(k => k.kind === null)) visit(dep.pkg);
    }
  }
  visit(root);
  for (const pkg of graph.packages) {
    if (included.has(pkg.id) && !pkg.source && !publicCrates.has(pkg.name)) {
      throw new Error("Unexpected local dependency in the public SDK: " + pkg.name);
    }
  }
  return included;
}

export function collectArtifacts(log) {
  const messages = readFileSync(log, "utf8").split("\n").filter(Boolean).map(line => JSON.parse(line));
  if (messages.at(-1)?.reason !== "build-finished" || !messages.at(-1).success) {
    throw new Error("Incomplete Cargo build");
  }
  const records = messages.filter(r => r.reason === "compiler-artifact" && !r.profile.test);
  const host = records.find(r => r.executable && r.target.kind.includes("bin"));
  const sdk = records.find(r => r.target.name === sdkName && r.target.kind.includes("dylib"));
  if (!host || !sdk || sdk.profile.opt_level !== "3") throw new Error("Missing release desktop or SDK");
  const ids = sdkClosure(host.manifest_path, sdk.package_id);
  const files = new Map();
  for (const r of records) {
    if (!ids.has(r.package_id)) continue;
    // GPUI is already linked into the shared runtime. The compiler only
    // needs its transitive metadata and build-time proc macros, not rlibs.
    const file = r.filenames.find(f => /\.(rmeta|dylib|dll|so)$/.test(f));
    if (!file) continue;
    const name = basename(file);
    if (files.has(name) && files.get(name).file !== file) throw new Error("Artifact collision: " + name);
    files.set(name, { name: r.target.name, version: r.package_id.split(/[@#]/).at(-1), file,
      release: r.profile.opt_level === "3" });
  }
  if (process.platform === "win32") {
    // MSVC needs the SDK import library and GPUI's manifest resource.
    // Cargo reports the latter via its build script, not compiler-artifact.
    const dll = sdk.filenames.find(f => f.endsWith(".dll"));
    const gpui = records.find(r => r.target.name === "gpui" && ids.has(r.package_id));
    const resource = messages.filter(m => m.reason === "build-script-executed" &&
      m.package_id === gpui?.package_id).map(m => join(m.out_dir, "gpui.lib")).find(existsSync);
    for (const file of [dll && dll + ".lib", resource]) {
      if (!file || !existsSync(file)) throw new Error("Missing Windows SDK import library or gpui.lib");
      files.set(basename(file), { name: basename(file), version: "", file, release: false });
    }
  }
  return [...files.values()];
}

function exportKit(log, out) {
  const files = collectArtifacts(log);
  mkdirSync(dirname(out), { recursive: true });
  mkdirSync(out);
  try {
    const lib = join(out, "lib");
    mkdirSync(lib);
    const artifacts = [];
    for (const record of files) {
      const name = basename(record.file);
      const dest = join(lib, name);
      copyFileSync(record.file, dest);
      artifacts.push({ ...record, file: name, sha256: digest(dest) });
    }
    const index = { format: 1, compiler: run("rustc", "-vV"), artifacts };
    writeFileSync(join(out, "sdk.json"), JSON.stringify(index, null, 2) + "\n");
    for (const tool of ["module.mjs", "pack.mjs", "new.mjs", "view.rs.in", "market.mjs", "BUILD.md"]) {
      copyFileSync(new URL(tool, import.meta.url), join(out, tool));
    }
    console.log(JSON.stringify({ sdk: out, sdkSha256: artifacts.find(r => r.name === sdkName).sha256,
      files: artifacts.length }));
  } catch (e) {
    rmSync(out, { recursive: true, force: true });
    throw e;
  }
}

if (process.argv[1] && realpathSync(process.argv[1]) === import.meta.filename) {
  try {
    const { values } = parseArgs({ options: { artifacts: { type: "string" }, out: { type: "string" } } });
    if (!values.artifacts || !values.out) throw new Error("node export.mjs --artifacts <release.jsonl> --out <new-sdk-directory>");
    exportKit(values.artifacts, resolve(values.out));
  } catch (e) {
    console.error(e.message);
    process.exitCode = 1;
  }
}
