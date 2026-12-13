import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";

// PEREGRINE_DESKTOP_SDK=/path/to/sdk node --test sdk/desktop/module.test.mjs
const kit = process.env.PEREGRINE_DESKTOP_SDK;
const run = (program, args, cwd) => execFileSync(program, args, { cwd, encoding: "utf8", stdio: "pipe" }).trim();

test("the independent SDK loads both native GPUI revisions in one process", {
  skip: !kit && "Set PEREGRINE_DESKTOP_SDK to a release kit",
}, t => {
  const root = mkdtempSync(join(tmpdir(), "independent developer "));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const source = join(root, "plugin");
  mkdirSync(source);
  const sdk = resolve(kit);
  const lib = join(sdk, "lib");
  const records = JSON.parse(readFileSync(join(sdk, "sdk.json"), "utf8")).artifacts;
  assert.deepEqual(records.map(r => r.name).filter(n => n.startsWith("peregrine")).sort(),
    ["peregrine_desktop_sdk", "peregrine_gpui", "peregrine_plugin_sdk"]);
  const runtime = records.find(r => r.name === "peregrine_desktop_sdk");
  const entry = join(sdk, "module.mjs");
  writeFileSync(join(source, "desktop-module.json"), JSON.stringify({
    name: "sample_desktop",
    crates: { sample_view: { path: "view.rs", deps: ["gpui_kit", "peregrine_gpui"] } },
    surfaces: ["sample_view::PAGE"],
  }));
  const view = readFileSync(new URL("./tests/view.rs", import.meta.url), "utf8");
  const builds = ["one", "two"].map(version => {
    writeFileSync(join(source, "view.rs"), view.replace("Revision one", "Revision " + version));
    const module = join(root, version + ".dylib");
    const receipt = JSON.parse(run(process.execPath, [entry, "--source", source, "--out", module], root));
    assert.equal(receipt.sdkSha256, runtime.sha256);
    return receipt;
  });
  assert.notEqual(builds[0].sha256, builds[1].sha256);
  assert.throws(() => run(process.execPath, [entry, "--source", source, "--out", "wrong.dylib",
    "--sdk", builds[0].module], root), /SDK does not match/);

  const probe = join(root, "probe");
  const stdlib = run("rustc", ["--print", "target-libdir"], root);
  run("rustc", ["--edition=2024", "-Cprefer-dynamic", "-Copt-level=3",
    "-Ldependency=" + lib, "--extern", runtime.name + "=" + join(lib, runtime.file),
    "-Clink-arg=-Wl,-rpath," + lib, "-Clink-arg=-Wl,-rpath," + stdlib,
    join(import.meta.dirname, "tests/probe.rs"), "-o", probe], root);
  run(probe, builds.map(b => b.module), root);
});
