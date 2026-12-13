//! Native v1 tools use `invoke(name, arguments)`; reviewed Magpie/OpenCode
//! tool profiles use their original `tool` hook. MCP metadata is static.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, BufRead, BufReader, Read as _, Write as _};
use std::path::{Component, Path};
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use rquickjs::{
    Context, Ctx, Error as JsError, Function, Module, Object, Runtime, Value as JsValue,
    loader::{ImportAttributes, Loader, Resolver},
    module::Declared,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256, Sha512};

use super::{Result, err, valid_id};

const MAX_MANIFEST: usize = 512 * 1024;
const MAX_SOURCE: usize = 256 * 1024;
const MAX_ARCHIVE: usize = 256 * 1024;
const MAX_INPUT: usize = 1024 * 1024;
const MAX_OUTPUT: usize = 128 * 1024;
const BUDGET: Duration = Duration::from_secs(1);
pub(super) const SUPERVISOR_BUDGET: Duration = Duration::from_secs(3);
pub(super) const MAGPIE_CALC: &str = "@magpie-community/tools-calc";
pub(super) const MAGPIE_CALC_ID: &str = "magpie-calc";
const MAGPIE_CALC_SPEC: &str = "npm:@magpie-community/tools-calc@0.1.0";
const MAGPIE_CALC_URL: &str =
    "https://registry.npmjs.org/@magpie-community/tools-calc/-/tools-calc-0.1.0.tgz";
const MAGPIE_CALC_SRI: &str =
    "9qTkmGQcckIfnQSXMxAJsL7L2hvBCJ+eBhMCrOqKnR88EPSS8QiiRgCJJAABX78jSnlAXFsbnjXre+vILz5B0w==";

pub(super) fn download_magpie(spec: &str) -> Result<tempfile::TempDir> {
    if spec != MAGPIE_CALC_SPEC {
        return Err(format!(
            "当前只支持导入 {MAGPIE_CALC_SPEC}，不安装任意 npm 包"
        ));
    }
    let response = super::catalog::client()?
        .get(MAGPIE_CALC_URL)
        .send()
        .and_then(|response| response.error_for_status())
        .map_err(err)?;
    let mut data = Vec::new();
    response
        .take((MAX_ARCHIVE + 1) as u64)
        .read_to_end(&mut data)
        .map_err(err)?;
    if data.len() > MAX_ARCHIVE || STANDARD.encode(Sha512::digest(&data)) != MAGPIE_CALC_SRI {
        return Err("Magpie npm 压缩包与锁定版本不符".into());
    }
    let temp = tempfile::tempdir().map_err(err)?;
    let decoded = flate2::read::GzDecoder::new(data.as_slice());
    let mut archive = tar::Archive::new(decoded.take(1024 * 1024));
    let mut seen = BTreeSet::new();
    for entry in archive.entries().map_err(err)? {
        let mut entry = entry.map_err(err)?;
        let path = entry.path().map_err(err)?;
        let name = match path.to_str() {
            Some("package/package.json") => "package.json",
            Some("package/index.mjs") => "index.mjs",
            Some("package/calc.mjs") => "calc.mjs",
            Some("package/README.md") => "README.md",
            _ => return Err("Magpie npm 包含未知文件".into()),
        };
        if !entry.header().entry_type().is_file()
            || entry.size() > MAX_SOURCE as u64
            || !seen.insert(name)
        {
            return Err("Magpie npm 包含无效文件".into());
        }
        let mut file = fs::File::create(temp.path().join(name)).map_err(err)?;
        io::copy(&mut entry, &mut file).map_err(err)?;
    }
    if !["package.json", "index.mjs", "calc.mjs"]
        .iter()
        .all(|name| seen.contains(name))
    {
        return Err("Magpie npm 包缺少必要文件".into());
    }
    Ok(temp)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Definition {
    api: u32,
    entry: String,
    tools: Vec<Tool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Tool {
    name: String,
    #[serde(default)]
    description: String,
    input_schema: Value,
    #[serde(default)]
    read_only: bool,
}

pub(super) struct Package {
    definition: Definition,
    manifest: Vec<u8>,
    source: Vec<u8>,
    abi: Abi,
}

enum Abi {
    Native,
    MagpieTools {
        factory: &'static str,
        modules: BTreeMap<String, Vec<u8>>,
    },
}

// Only preloaded and digest-checked package modules may be resolved. This
// loader never opens paths, downloads modules or grants native imports.
struct SnapshotResolver;

impl Resolver for SnapshotResolver {
    fn resolve<'js>(
        &mut self,
        _: &Ctx<'js>,
        base: &str,
        name: &str,
        attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        if attributes.is_none() && base == "index.mjs" && name == "./calc.mjs" {
            Ok("calc.mjs".into())
        } else {
            Err(JsError::new_resolving(base, name))
        }
    }
}

struct SnapshotModules(BTreeMap<String, Vec<u8>>);

impl Loader for SnapshotModules {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js, Declared>> {
        let source = self
            .0
            .get(name)
            .filter(|_| attributes.is_none())
            .ok_or_else(|| JsError::new_loading(name))?;
        Module::declare(ctx.clone(), name, source.as_slice())
    }
}

fn read_bounded(path: &Path, max: usize) -> Result<Vec<u8>> {
    if !fs::symlink_metadata(path).map_err(err)?.is_file() {
        return Err("插件只能读取快照里的普通文件".into());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(err)?
        .take((max + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(err)?;
    if bytes.len() > max {
        return Err("插件运行时文件超过大小限制".into());
    }
    Ok(bytes)
}

impl Package {
    pub(super) fn load(manifest_path: &Path) -> Result<Option<Self>> {
        let manifest = read_bounded(manifest_path, MAX_MANIFEST)?;
        let metadata: Value = serde_json::from_slice(&manifest).map_err(err)?;
        if manifest_path
            .file_name()
            .is_some_and(|name| name == "package.json")
        {
            return Self::load_magpie(manifest_path, manifest, &metadata).map(Some);
        }
        let Some(runtime) = metadata.pointer("/peregrine/runtime") else {
            return Ok(None);
        };
        let definition: Definition = serde_json::from_value(runtime.clone())
            .map_err(|error| format!("Peregrine 插件运行时清单无效：{error}"))?;
        if definition.api != 1 {
            return Err("不支持的 Peregrine 插件 API 版本".into());
        }
        if definition.tools.is_empty() || definition.tools.len() > 32 {
            return Err("脚本插件必须声明 1 到 32 个工具".into());
        }
        let mut names = BTreeSet::new();
        for tool in &definition.tools {
            if !valid_id(&tool.name)
                || !names.insert(tool.name.to_ascii_lowercase())
                || tool.description.len() > 2048
                || tool.input_schema["type"].as_str() != Some("object")
                || serde_json::to_vec(&tool.input_schema).map_err(err)?.len() > 8192
            {
                return Err("插件工具名称不能重复，且必须声明有效的 object 参数结构".into());
            }
        }
        let entry = Path::new(&definition.entry);
        if definition.entry.len() > 240
            || definition.entry.contains(['\\', ':', '\0'])
            || entry
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
            || !matches!(
                entry.extension().and_then(|value| value.to_str()),
                Some("js" | "mjs")
            )
        {
            return Err("插件入口必须是插件目录内的 .js 或 .mjs 相对路径".into());
        }
        // Both supported manifests are in their plugin-format subdirectory.
        let format_dir = manifest_path.parent().ok_or("缺少插件格式目录")?;
        if !matches!(
            format_dir.file_name().and_then(|name| name.to_str()),
            Some(".codex-plugin" | ".claude-plugin")
        ) || manifest_path.file_name().and_then(|name| name.to_str()) != Some("plugin.json")
        {
            return Err("插件运行时必须声明在插件清单中".into());
        }
        let base = format_dir
            .parent()
            .ok_or("缺少插件根目录")?
            .canonicalize()
            .map_err(err)?;
        let path = base.join(entry);
        if path.canonicalize().map_err(err)? != path {
            return Err("插件入口不能使用链接或跳出快照".into());
        }
        let source = read_bounded(&path, MAX_SOURCE)?;
        std::str::from_utf8(&source).map_err(|_| "插件入口必须是 UTF-8")?;
        Ok(Some(Self {
            definition,
            manifest,
            source,
            abi: Abi::Native,
        }))
    }

    fn load_magpie(path: &Path, manifest: Vec<u8>, metadata: &Value) -> Result<Self> {
        if metadata["name"] != MAGPIE_CALC
            || metadata["version"] != "0.1.0"
            || metadata["main"] != "./index.mjs"
            || metadata["type"] != "module"
            || ["dependencies", "optionalDependencies", "peerDependencies"]
                .iter()
                .any(|key| {
                    metadata.get(*key).is_some_and(|value| {
                        !value.as_object().is_some_and(|object| object.is_empty())
                    })
                })
        {
            return Err("当前只兼容原版 @magpie-community/tools-calc@0.1.0 工具包".into());
        }
        let base = path
            .parent()
            .ok_or("缺少 Magpie 插件目录")?
            .canonicalize()
            .map_err(err)?;
        let verified = |name: &str, expected: &str| -> Result<Vec<u8>> {
            let file = base.join(name);
            if file.canonicalize().map_err(err)? != file {
                return Err("Magpie 插件模块不能是链接".into());
            }
            let bytes = read_bounded(&file, MAX_SOURCE)?;
            if format!("{:x}", Sha256::digest(&bytes)) != expected {
                return Err(format!("Magpie 插件 {name} 与 npm 原版不符"));
            }
            Ok(bytes)
        };
        let source = verified(
            "index.mjs",
            "32b10d6029869c18a44ae265cc2998eae54135815d56d335f9a43423498b93c5",
        )?;
        let calc = verified(
            "calc.mjs",
            "ff3c48bd631cd19ddead642016be004cc93f9ff358e8949876b9a1dfba309320",
        )?;
        // The known profile previews tools without evaluating the plugin. The
        // original date hook needs Intl time-zone support and is not exposed.
        let tools = vec![
            Tool {
                name: "eval".into(), description: "Evaluate an arithmetic expression exactly and return its fraction and decimal.".into(),
                read_only: true, input_schema: json!({"type":"object","properties":{
                    "expression":{"type":"string"},"places":{"type":"number"}},"required":["expression"]}),
            },
            Tool {
                name: "convert".into(), description: "Convert values between supported units exactly, returning a fraction and decimal.".into(),
                read_only: true, input_schema: json!({"type":"object","properties":{
                    "value":{"type":"string"},"from":{"type":"string"},"to":{"type":"string"},"places":{"type":"number"}},
                    "required":["value","from","to"]}),
            },
        ];
        Ok(Self {
            definition: Definition {
                api: 1,
                entry: "index.mjs".into(),
                tools,
            },
            manifest,
            source,
            abi: Abi::MagpieTools {
                factory: "CalcTools",
                modules: BTreeMap::from([("calc.mjs".into(), calc)]),
            },
        })
    }

    pub(super) fn digest(&self) -> String {
        let mut hash = Sha256::new();
        hash.update((self.manifest.len() as u64).to_be_bytes());
        hash.update(&self.manifest);
        hash.update(&self.source);
        if let Abi::MagpieTools { modules, .. } = &self.abi {
            hash.update(b"\0magpie-tools");
            for (name, bytes) in modules {
                hash.update((name.len() as u64).to_be_bytes());
                hash.update(name.as_bytes());
                hash.update((bytes.len() as u64).to_be_bytes());
                hash.update(bytes);
            }
        }
        format!("{:x}", hash.finalize())
    }

    pub(super) fn tool_names(&self) -> Vec<String> {
        self.definition
            .tools
            .iter()
            .map(|tool| tool.name.clone())
            .collect()
    }

    pub(super) fn entry(&self) -> &str {
        &self.definition.entry
    }

    fn tools(&self) -> Vec<Value> {
        self.definition
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "name":tool.name, "description":tool.description,
                    "inputSchema":tool.input_schema,
                    "annotations":{"readOnlyHint":tool.read_only},
                })
            })
            .collect()
    }

    fn run(&self, tool: &str, arguments: &Value, budget: Duration) -> Result<Value> {
        if !self.definition.tools.iter().any(|item| item.name == tool) {
            return Err("插件未声明此工具".into());
        }
        if !arguments.is_object() {
            return Err("插件工具参数必须是 JSON 对象".into());
        }
        let input = serde_json::to_vec(arguments).map_err(err)?;
        if input.len() > MAX_INPUT {
            return Err("插件工具参数过大".into());
        }
        let started = Instant::now();
        let runtime = Runtime::new().map_err(err)?;
        if let Abi::MagpieTools { modules, .. } = &self.abi {
            runtime.set_loader(SnapshotResolver, SnapshotModules(modules.clone()));
        }
        runtime.set_memory_limit(32 * 1024 * 1024);
        runtime.set_max_stack_size(512 * 1024);
        runtime.set_interrupt_handler(Some(Box::new(move || started.elapsed() >= budget)));
        let context = Context::full(&runtime).map_err(err)?;
        let result = context.with(|ctx| -> Result<Value> {
            // No filesystem loader or native modules. Disable the standard shared-memory
            // primitives too: blocking Atomics.wait isn't a useful plugin capability.
            ctx.eval::<(), _>("delete globalThis.Atomics; delete globalThis.SharedArrayBuffer;")
                .map_err(|_| "无法初始化插件环境")?;
            let module = Module::declare(ctx.clone(), self.entry(), self.source.as_slice())
                .map_err(|_| "插件入口无法编译，或尝试导入模块（v1 必须是单文件）")?;
            let (module, initialized) = module.eval().map_err(|_| "插件初始化失败")?;
            initialized.finish::<()>().map_err(|_| "插件初始化失败")?;
            let args = ctx.json_parse(input).map_err(|_| "无法读取插件参数")?;
            let value: JsValue = match &self.abi {
                Abi::Native => {
                    let handler: Function = module
                        .get("invoke")
                        .map_err(|_| "插件没有导出 invoke(name, arguments)")?;
                    handler.call((tool, args))
                }
                Abi::MagpieTools { factory, .. } => {
                    let plugin: Function =
                        module.get(*factory).map_err(|_| "找不到 Magpie 插件入口")?;
                    let hook: JsValue = plugin.call(()).map_err(|_| "Magpie 工具注册失败")?;
                    let hook = match hook.as_promise() {
                        Some(promise) => promise
                            .finish::<JsValue>()
                            .map_err(|_| "Magpie 工具注册失败")?,
                        None => hook,
                    };
                    let tools: Object = hook
                        .as_object()
                        .ok_or("Magpie 插件未返回钩子")?
                        .get("tool")
                        .map_err(|_| "Magpie 插件未返回 tool 钩子")?;
                    let tool: Object = tools.get(tool).map_err(|_| "Magpie 插件未注册该工具")?;
                    let execute: Function = tool
                        .get("execute")
                        .map_err(|_| "Magpie 工具未提供 execute")?;
                    execute.call((args,))
                }
            }
            .map_err(|_| "插件工具执行失败")?;
            let value = match value.as_promise() {
                Some(promise) => promise
                    .finish::<JsValue>()
                    .map_err(|_| "插件异步工具失败或无法完成")?,
                None => value,
            };
            let encoded = ctx
                .json_stringify(value)
                .map_err(|_| "插件结果不能序列化为 JSON")?
                .ok_or("插件工具必须返回 JSON 值")?;
            let text = encoded.to_string().map_err(|_| "插件结果不是有效 UTF-8")?;
            if text.len() > MAX_OUTPUT {
                return Err("插件工具结果超过 128 KiB".into());
            }
            serde_json::from_str(&text).map_err(|_| "插件结果不是有效 JSON".into())
        });
        if started.elapsed() >= budget {
            return Err("插件工具执行超时".into());
        }
        result
    }
}

fn dispatch(package: &Package, frame: &Value) -> Option<Value> {
    let id = frame.get("id")?;
    let result = match frame["method"].as_str() {
        Some("initialize") => json!({"protocolVersion":"2025-03-26","capabilities":{"tools":{}},
            "serverInfo":{"name":"Peregrine Plugin Host","version":env!("CARGO_PKG_VERSION")}}),
        Some("ping") => json!({}),
        Some("tools/list") => json!({"tools":package.tools()}),
        Some("tools/call") => {
            let params = &frame["params"];
            let outcome = params["name"]
                .as_str()
                .ok_or_else(|| "缺少插件工具名".to_owned())
                .and_then(|tool| {
                    package.run(tool, params.get("arguments").unwrap_or(&json!({})), BUDGET)
                });
            match outcome {
                Ok(value) => {
                    let text = value
                        .as_str()
                        .map_or_else(|| value.to_string(), str::to_owned);
                    json!({"content":[{"type":"text","text":text}],"structuredContent":{"value":value}})
                }
                Err(error) => json!({"content":[{"type":"text","text":error}],"isError":true}),
            }
        }
        _ => {
            return Some(
                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}}),
            );
        }
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}

pub(crate) fn run_host(manifest: &Path, digest: &str) -> Result<()> {
    let package = Package::load(manifest)?.ok_or("插件没有声明运行时")?;
    if package.digest() != digest {
        return Err("插件快照已变化，请重新确认安装".into());
    }
    let mut input = BufReader::new(io::stdin().lock());
    let mut output = io::stdout().lock();
    loop {
        let mut line = Vec::new();
        let size = (&mut input)
            .take((MAX_INPUT + 1) as u64)
            .read_until(b'\n', &mut line)
            .map_err(err)?;
        if size == 0 {
            return Ok(());
        }
        if size > MAX_INPUT {
            return Err("插件运行时请求超过大小限制".into());
        }
        let frame: Value = serde_json::from_slice(&line).map_err(|_| "插件运行时收到无效 JSON")?;
        if let Some(reply) = dispatch(&package, &frame) {
            serde_json::to_writer(&mut output, &reply).map_err(err)?;
            output
                .write_all(b"\n")
                .and_then(|_| output.flush())
                .map_err(err)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions::{Library, Overrides, Transport, catalog, resolve};

    fn sample() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/text-tools")
    }

    fn fixture(source: &str, entry: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let manifest = root.path().join(".codex-plugin/plugin.json");
        let value = json!({"name":"runtime-test","peregrine":{"runtime":{
            "api":1,"entry":entry,"tools":[{"name":"test","inputSchema":{"type":"object"}}]
        }}});
        super::super::write_json(&manifest, &value).unwrap();
        fs::write(root.path().join("index.mjs"), source).unwrap();
        (root, manifest)
    }

    #[test]
    fn pure_tool_executes_async_with_no_host_apis_or_cross_call_state() {
        let package = Package::load(&sample().join(".codex-plugin/plugin.json"))
            .unwrap()
            .unwrap();
        let value = package
            .run(
                "make_slug",
                &json!({"title":"  发布说明 · Build ＃４２ "}),
                BUDGET,
            )
            .unwrap();
        assert_eq!(value, json!({"slug":"发布说明-build-42"}));
        assert!(package.run("not_declared", &json!({}), BUDGET).is_err());
        let (_root, manifest) = fixture(
            r#"
            let counter = 0;
            export function invoke() {
              return {
                n: ++counter, fetch: typeof fetch, process: typeof process,
                require: typeof require, std: typeof std, os: typeof os,
                atomics: typeof Atomics, sharedMemory: typeof SharedArrayBuffer
              };
            }
        "#,
            "index.mjs",
        );
        let package = Package::load(&manifest).unwrap().unwrap();
        for _ in 0..2 {
            assert_eq!(
                package.run("test", &json!({}), BUDGET).unwrap(),
                json!({
                    "n":1, "fetch":"undefined", "process":"undefined", "require":"undefined",
                    "std":"undefined", "os":"undefined", "atomics":"undefined", "sharedMemory":"undefined"
                })
            );
        }
    }

    #[test]
    fn rejects_path_escape_imports_unbounded_work_and_oversized_results() {
        for entry in [
            "../index.mjs",
            "/index.mjs",
            "dir\\index.mjs",
            "file:main.mjs",
        ] {
            let (_root, manifest) = fixture("", entry);
            assert!(Package::load(&manifest).is_err(), "{entry}");
        }
        let (_root, manifest) = fixture(
            r#"import os from "os"; export function invoke() { return os.cwd(); }"#,
            "index.mjs",
        );
        assert!(
            Package::load(&manifest)
                .unwrap()
                .unwrap()
                .run("test", &json!({}), BUDGET)
                .unwrap_err()
                .contains("尝试导入模块")
        );
        let (_root, manifest) =
            fixture("export function invoke() { while (true) {} }", "index.mjs");
        let package = Package::load(&manifest).unwrap().unwrap();
        let started = Instant::now();
        let result = package.run("test", &json!({}), Duration::from_millis(25));
        assert_eq!(result.unwrap_err(), "插件工具执行超时");
        assert!(started.elapsed() < Duration::from_secs(2));
        for script in [
            "export function invoke() { return 'x'.repeat(131073); }",
            "export function invoke() { return new ArrayBuffer(40 * 1024 * 1024); }",
        ] {
            let (_root, manifest) = fixture(script, "index.mjs");
            assert!(
                Package::load(&manifest)
                    .unwrap()
                    .unwrap()
                    .run("test", &json!({}), BUDGET)
                    .is_err()
            );
        }
    }

    #[test]
    fn inspection_lists_static_tools_without_executing_module_and_tampering_changes_digest() {
        let (root, manifest) = fixture("throw new Error('top-level side effect');", "index.mjs");
        let package = Package::load(&manifest).unwrap().unwrap();
        assert_eq!(package.tools()[0]["name"], "test");
        assert_eq!(package.tools()[0]["annotations"]["readOnlyHint"], false);
        let data = tempfile::tempdir().unwrap();
        catalog::install_plugin(data.path(), catalog::read_plugin(root.path()).unwrap()).unwrap();
        let library = Library::load(data.path()).unwrap();
        let Transport::Plugin {
            manifest, sha256, ..
        } = &library.mcp[0].transport
        else {
            panic!("no runtime");
        };
        assert!(manifest.starts_with(&library.plugins[0].dir));
        assert_eq!(sha256, &package.digest());
        fs::write(
            library.plugins[0].dir.join("index.mjs"),
            "export function invoke() {return 'modified';}",
        )
        .unwrap();
        assert!(
            run_host(manifest, sha256)
                .unwrap_err()
                .contains("快照已变化")
        );
    }

    #[test]
    fn magpie_compatibility_rejects_unknown_packages_and_same_name_spoofs() {
        assert!(download_magpie("npm:unrelated@1.0.0").is_err());
        let root = tempfile::tempdir().unwrap();
        let manifest = root.path().join("package.json");
        super::super::write_json(&manifest, &json!({
            "name": MAGPIE_CALC, "version": "0.1.0", "type": "module", "main": "./index.mjs"
        })).unwrap();
        fs::write(root.path().join("index.mjs"), "export const CalcTools = () => ({});").unwrap();
        let error = Package::load(&manifest).err().unwrap();
        assert!(error.contains("与 npm 原版不符"));
        let runtime = Runtime::new().unwrap();
        runtime.set_loader(SnapshotResolver, SnapshotModules(BTreeMap::new()));
        Context::full(&runtime).unwrap().with(|ctx| {
            for import in ["node:fs", "../../../calc.mjs", "./unlisted.mjs", "https://example.org"] {
                assert!(Module::declare(ctx.clone(), "index.mjs", format!("import {import:?};")).is_err());
            }
        });
    }

    #[test]
    #[ignore = "set PEREGRINE_PLUGIN_TEST_BINARY to the packaged executable"]
    fn installed_plugin_runs_through_packaged_mcp_bridge_and_worker() {
        use agent_core::{McpLaunch, Output, Process, Spawn};
        assert!(std::env::var_os("PEREGRINE_PLUGIN_TEST_BINARY").is_some());
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        fs::create_dir(&project).unwrap();
        catalog::install_plugin(
            root.path(),
            catalog::plugin_source(sample().to_str().unwrap()).unwrap(),
        )
        .unwrap();
        Library::update(root.path(), |library| {
            library.memory = false;
            Ok(())
        })
        .unwrap();
        for merged in [false, true] {
            Library::update(root.path(), |library| {
                library.merge_mcp = merged;
                library.plugins[0].on = true;
                Ok(())
            })
            .unwrap();
            let (set, stage) = resolve(
                root.path(),
                &project,
                "plugin-smoke",
                true,
                false,
                &Overrides::default(),
                "plugin-smoke", &[]
            )
            .unwrap();
            let stage = stage.unwrap();
            stage.gate.as_ref().unwrap().begin(false);
            let McpLaunch {
                name,
                command,
                args,
            } = &set.mcp[0];
            assert_eq!(name, if merged { "peregrine" } else { "pg-text-tools" });
            let (process, replies) = Process::spawn_clean(&Spawn {
                program: command.clone(),
                args: args.clone(),
                cwd: project.clone(),
                env: vec![],
            })
            .unwrap();
            let ask = |id, method: &str, params: Value| {
                process
                    .write(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
                    .unwrap();
                let until = Instant::now() + Duration::from_secs(15);
                while Instant::now() < until {
                    match replies.try_recv() {
                        Ok(Output::Frame { frame, .. }) if frame["id"] == id => return frame,
                        Ok(Output::Exit(exit)) => panic!("bridge died: {exit:?}"),
                        Ok(Output::Stderr(line)) => eprintln!("{line}"),
                        _ => std::thread::sleep(Duration::from_millis(8)),
                    }
                }
                panic!("no bridge response for {method}");
            };
            assert!(ask(1, "initialize", json!({})).get("result").is_some());
            let list = ask(2, "tools/list", json!({}));
            if merged {
                assert_eq!(list["result"]["tools"][0]["name"], "tool_search");
                let found = ask(
                    3,
                    "tools/call",
                    json!({"name":"tool_search","arguments":{"query":"make_slug"}}),
                );
                assert!(
                    found["result"]["content"][0]["text"]
                        .as_str()
                        .unwrap()
                        .contains("pg-text-tools.make_slug")
                );
            } else {
                assert_eq!(list["result"]["tools"][0]["name"], "make_slug");
            }
            let arguments = json!({"title":"  发布说明 · Build ＃４２ "});
            let params = if merged {
                json!({"name":"tool_call","arguments":{"name":"pg-text-tools.make_slug","arguments":arguments}})
            } else {
                json!({"name":"make_slug","arguments":arguments})
            };
            let result = ask(4, "tools/call", params.clone());
            assert_eq!(
                result["result"]["structuredContent"]["value"],
                json!({"slug":"发布说明-build-42"}),
                "{result}"
            );
            println!("{name}: {}", result["result"]["structuredContent"]["value"]);
            Library::update(root.path(), |library| {
                library.plugins[0].on = false;
                Ok(())
            })
            .unwrap();
            assert_eq!(ask(5, "tools/call", params)["result"]["isError"], true);
            drop(process);
            drop(stage);
        }
    }
}
