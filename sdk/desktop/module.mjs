#!/usr/bin/env node
// Developer tool. Never run this (or Cargo) during installation.
// The Rust ABI includes the identities of *all* upstream crates. Use the
// publisher's actual release artifacts instead of resolving GPUI a second time.
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { parseArgs } from "node:util";

const usage = "node module.mjs --source <plugin-root> --out <module.dylib> [--cache <private-target-dir>] [--artifacts <release.jsonl> --sdk <SDK.dylib>]";
const sdkName = "dolina_desktop_sdk";
const runtime = "@rpath/lib" + sdkName + ".dylib";
const ident = /^[a-zA-Z_][a-zA-Z0-9_]*$/;
const digest = path => createHash("sha256").update(readFileSync(path)).digest("hex");

function run(program, args, options = {}) {
  return execFileSync(program, args, {
    stdio: ["ignore", "pipe", "inherit"], encoding: "utf8", maxBuffer: 32 << 20, ...options,
  });
}

// Cargo emits separate build-script, proc-macro and release records. Keep
// the search paths for transitive dependencies, select direct deps by profile.
function artifacts(json) {
  return json.split("\n").filter(Boolean).map(line => JSON.parse(line))
    .filter(r => r.reason === "compiler-artifact" && !r.profile.test)
    .flatMap(r => r.filenames.filter(f => /\.(rlib|dylib|dll|so)$/.test(f)).map(file => ({
      name: r.target.name, version: r.package_id.split(/[@#]/).at(-1),
      file, release: r.profile.opt_level === "3",
    })));
}

function developerKit() {
  const index = JSON.parse(readFileSync(join(import.meta.dirname, "sdk.json"), "utf8"));
  if (index.format !== 1 || index.compiler !== run("rustc", ["-vV"]).trim()) {
    throw new Error("Use the SDK's matching Rust compiler and target: " + index.compiler);
  }
  return index.artifacts.map(r => {
    const file = join(import.meta.dirname, "lib", basename(r.file));
    if (digest(file) !== r.sha256) throw new Error("Invalid SDK file: " + file);
    return { ...r, file };
  });
}

function lookup(records, selector) {
  const [name, version] = selector.split("@");
  const match = records.filter(r => r.name === name && r.release &&
    (!version || r.version === version || r.version.startsWith(version + ".")));
  if (match.length !== 1) {
    throw new Error("Expected one release artifact for " + selector + ", found " + match.length);
  }
  return match[0].file;
}

// Only private dependencies are resolved locally. Reuse the plugin's lock
// file as a seed, without ever modifying that file or the app's Cargo target.
function privateDeps(cargo, root, dir, cache) {
  if (!cargo) return [];
  const deps = Object.entries(cargo).map(([name, version]) => {
    if (!/^[\w-]+$/.test(name) || typeof version !== "string") throw new Error("Invalid Cargo dependency");
    return name + " = " + JSON.stringify(version);
  });
  writeFileSync(join(dir, "Cargo.toml"), [
    '[package]', 'name = "desktop-module-deps"', 'version = "0.0.0"', 'edition = "2024"',
    '[workspace]', '[lib]', 'path = "deps.rs"', '[lints.cargo]', 'unused_dependencies = "allow"',
    '[dependencies]', ...deps, "",
  ].join("\n"));
  writeFileSync(join(dir, "deps.rs"), "");
  if (existsSync(join(root, "Cargo.lock"))) copyFileSync(join(root, "Cargo.lock"), join(dir, "Cargo.lock"));
  return artifacts(run("cargo", ["build", "--release", "--quiet", "--message-format=json",
    "--target-dir", cache || join(dir, "target")], { cwd: dir }));
}

// Live generations of a module can coexist until the app exits. Give
// plugin-defined entity types distinct Rust TypeIds across source revisions.
function crateIdentity(root, recipe, sdkHash) {
  const hash = createHash("sha256").update(sdkHash).update(JSON.stringify(recipe));
  for (const { path } of Object.values(recipe.crates)) {
    const src = dirname(resolve(root, path));
    const sources = readdirSync(src, { recursive: true }).filter(f => f.endsWith(".rs")).sort();
    for (const file of sources) hash.update(file).update(digest(join(src, file)));
  }
  return hash.digest("hex");
}

async function build(args, dir) {
  const root = resolve(args.source);
  const recipe = JSON.parse(readFileSync(join(root, "desktop-module.json"), "utf8"));
  const records = args.artifacts
    ? (await import("./export.mjs")).collectArtifacts(args.artifacts)
    : developerKit();
  const original = lookup(records, sdkName);
  const sdk = args.sdk ? resolve(args.sdk) : original;
  const hash = digest(sdk);
  if (hash !== digest(original)) throw new Error("SDK does not match the supplied release artifacts");
  const { name, crates, surfaces = [], tasks = [] } = recipe;
  if (typeof name !== "string" || !ident.test(name) || !crates || ![...surfaces, ...tasks].length ||
    ![...surfaces, ...tasks].every(x => x.split("::").every(part => ident.test(part)))) {
    throw new Error("Invalid module name, crates or contribution paths");
  }
  const extra = privateDeps(recipe.cargo, root, dir, args.cache && resolve(args.cache));
  for (const dep of extra) {
    if (!records.some(r => r.name === dep.name && r.version === dep.version && r.release === dep.release)) {
      records.push(dep);
    }
  }
  // An indirect dependency may share its name and version with an SDK
  // dependency but enable different features. Keep both search paths so
  // rustc can match their distinct crate disambiguators.
  const paths = new Set([dir, ...records.concat(extra).map(r => dirname(r.file))]);
  const native = new Set(records.filter(r => r.file.endsWith(".lib")).map(r => dirname(r.file)));
  const common = ["--edition=2024", "-Cprefer-dynamic", "-Copt-level=3",
    "-Cmetadata=" + crateIdentity(root, recipe, hash),
    "--remap-path-prefix=" + root + "=.", "--remap-path-prefix=" + dir + "=.",
    ...Array.from(native, path => "-Lnative=" + path),
    ...Array.from(paths, path => "-Ldependency=" + path)];
  // Windows limits CreateProcess command lines to 32K UTF-16 units.
  // rustc reads one literal argument per line, including spaces in paths.
  function compile(argv) {
    if (argv.some(arg => /[\r\n]/.test(arg))) throw new Error("Invalid newline in compiler argument");
    const response = join(dir, "rustc.args");
    writeFileSync(response, argv.join("\n") + "\n");
    run("rustc", ["@" + response], { cwd: root });
  }
  const libraries = new Map();
  for (const [id, { path, deps }] of Object.entries(crates)) {
    if (!ident.test(id) || records.some(r => r.name === id)) throw new Error("Invalid or reserved crate " + id);
    const imports = deps.flatMap(dep => ["--extern",
      dep.split("@")[0] + "=" + (libraries.get(dep) ?? lookup(records, dep))]);
    const lib = join(dir, "lib" + id + ".rlib");
    compile([...common, "--crate-type=rlib", "--crate-name", id,
      ...imports, resolve(root, path), "-o", lib]);
    libraries.set(id, lib);
  }
  const entry = join(dir, "module.rs");
  writeFileSync(entry, sdkName + "::export_desktop! { surfaces: [" + surfaces.join(",") +
    "], tasks: [" + tasks.join(",") + "] }\n");
  const module = join(dir, "module.dylib");
  compile([...common, "--crate-type=cdylib", "--crate-name", name,
    ...(process.platform === "darwin" ? ["-Clink-arg=-Wl,-install_name,@rpath/lib" + name + ".dylib"] : []),
    "--extern", sdkName + "=" + sdk,
    ...Array.from(libraries, ([id, lib]) => ["--extern", id + "=" + lib]).flat(),
    entry, "-o", module]);
  if (process.platform === "darwin" && (!run("otool", ["-L", module]).includes(runtime + " ") ||
    !run("nm", ["-gU", module]).includes(" _dolina_desktop_v1"))) {
    throw new Error("Missing shared GPUI runtime or desktop entry");
  }
  if (digest(sdk) !== hash) throw new Error("SDK changed during build");
  mkdirSync(dirname(args.out), { recursive: true });
  copyFileSync(module, args.out);
  console.log(JSON.stringify({ module: resolve(args.out), sdkSha256: hash, sha256: digest(module) }));
}

try {
  const options = Object.fromEntries(["artifacts", "source", "out", "sdk", "cache"]
    .map(name => [name, { type: "string" }]));
  const { values } = parseArgs({ options });
  if (!values.source || !values.out) throw new Error(usage);
  const dir = mkdtempSync(join(tmpdir(), "dolina-module-"));
  try { await build(values, dir); }
  finally { rmSync(dir, { recursive: true, force: true }); }
} catch (e) {
  console.error(e.status ? "Build command failed with exit code " + e.status : e.message);
  process.exitCode = 1;
}
