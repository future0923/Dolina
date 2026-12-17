use std::collections::BTreeMap;
use std::path::{Component, Path};

use serde::Deserialize;
use serde_json::Value;

use super::declarative::Contributions;
use super::registry::{self, Bundled, Execution};
use crate::extensions::{self, Result, Transport};

pub(crate) const FILE: &str = "dolina-plugin.json";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Document {
    manifest_version: u32,
    id: String,
    name: String,
    version: String,
    #[serde(default)]
    description: String,
    api: String,
    execution: Execution,
    #[serde(default, deserialize_with = "dolina_plugin_api::runtime::optional")]
    runtime: Option<dolina_plugin_api::runtime::NodeRuntime>,
    engines: Option<Engines>,
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    executables: Vec<String>,
    icon: Option<String>,
    review: Option<super::declarative::Review>,
    #[serde(default)]
    contributes: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Engines {
    dolina: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct KnowledgeBase {
    pub id: String,
    pub name: String,
    pub path: Option<String>,
    pub url: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Service {
    Stdio(Stdio),
    Http(Http),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stdio {
    command: String,
    #[serde(default)]
    args: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Http {
    url: String,
}

pub(crate) struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub skills: Option<Vec<String>>,
    pub mcp: Option<BTreeMap<String, Transport>>,
    pub knowledge: Option<Vec<KnowledgeBase>>,
    pub declarations: Contributions,
}

pub(crate) fn namespace_id(id: &str) -> bool {
    id.len() <= 64
        && !id.starts_with("dolina.")
        && id.contains('.')
        && id.split('.').all(|part| {
            part.starts_with(|ch: char| ch.is_ascii_lowercase())
                && part.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        })
}

impl Manifest {
    pub(crate) fn load(root: &Path) -> Result<Option<Self>> {
        extensions::read_json::<Document>(&root.join(FILE))?
            .map(|document| Self::validate(document, root))
            .transpose()
    }

    fn validate(document: Document, root: &Path) -> Result<Self> {
        if document.files.len() > 126 || document.files.iter().any(|file| super::worker::package_file(root, file).is_err()) {
            return Err("files 必须列出包内已有的普通文件".into());
        }
        if document.manifest_version != 1 {
            return Err(format!("{FILE} 的 manifestVersion 不受支持"));
        }
        if !namespace_id(&document.id) {
            return Err("插件 ID 必须是小写点分命名空间（如 acme.tools），且不能使用 dolina.*".into());
        }
        if document.name.trim().is_empty() || document.name.chars().count() > 96 {
            return Err("插件名称须为 1–96 字符".into());
        }
        semver::Version::parse(&document.version).map_err(|error| format!("插件版本无效：{error}"))?;
        if !registry::compatible(&document.api) {
            return Err(format!("插件需要宿主 API {}，当前为 {}.{}", document.api, super::API.0, super::API.1));
        }
        if let Some(engines) = document.engines {
            let requirement = semver::VersionReq::parse(&engines.dolina)
                .map_err(|error| format!("engines.dolina 无效：{error}"))?;
            let version = semver::Version::parse(env!("CARGO_PKG_VERSION")).map_err(extensions::err)?;
            if !requirement.matches(&version) {
                return Err(format!("插件要求 Dolina {}，当前为 {version}", engines.dolina));
            }
        }
        if document.execution != Execution::Declarative {
            return Err("当前外部清单只支持 declarative 档位，不会安装或执行插件代码".into());
        }
        let mut manifest = Self {
            id: document.id,
            name: document.name,
            version: document.version,
            description: document.description,
            skills: None,
            mcp: None,
            knowledge: None,
            declarations: Contributions::default(),
        };
        for (name, value) in document.contributes {
            match registry::bundled(&name, document.execution)? {
                Bundled::Skills => manifest.skills = Some(parse(value, &name)?),
                Bundled::KnowledgeBases => manifest.knowledge = Some(parse(value, &name)?),
                Bundled::Ui => manifest.declarations.ui = Some(parse(value,&name)?),
                Bundled::Jobs => manifest.declarations.jobs = parse(value, &name)?,
                Bundled::TestReports => manifest.declarations.test_reports = Some(parse(value, &name)?),
                Bundled::Tools => manifest.declarations.tools = parse(value, &name)?,
                Bundled::Context => manifest.declarations.context = parse(value, &name)?,
                Bundled::Environment => manifest.declarations.environment = Some(parse(value, &name)?),
                Bundled::Commands => manifest.declarations.commands = parse(value, &name)?,
                Bundled::Keybindings => manifest.declarations.keybindings = parse(value, &name)?,
                Bundled::Settings => manifest.declarations.settings = parse(value, &name)?,
                Bundled::SlashCommands => manifest.declarations.slash_commands = parse(value, &name)?,
                Bundled::Menus => {
                    if api_minor(&document.api) < 2 { return Err("插件菜单要求 api: ^1.2 或更高".into()); }
                    manifest.declarations.menus = parse(value, &name)?;
                }
                Bundled::Agents => {
                    if api_minor(&document.api) < 3 { return Err("插件 Agent 要求 api: ^1.3 或更高".into()); }
                    manifest.declarations.agents = parse(value, &name)?;
                }
                Bundled::Models => {
                    if api_minor(&document.api) < 3 { return Err("插件服务商预设要求 api: ^1.3 或更高".into()); }
                    manifest.declarations.models = parse(value, &name)?;
                }
                Bundled::McpServers => {
                    let services: BTreeMap<String, Service> = parse(value, &name)?;
                    manifest.mcp = Some(services.into_iter().map(|(name, service)| {
                        extensions::validate_server_name(&name)?;
                        let transport = match service {
                            Service::Stdio(stdio) => {
                                let argv: Vec<_> = std::iter::once(stdio.command).chain(stdio.args).collect();
                                if argv[0].trim().is_empty() || argv.iter().any(|part| part.contains('\0')) {
                                    return Err(format!("{name} 包含无效命令或未配置的变量"));
                                }
                                validate_package_argv(&argv, root)?;
                                Transport::Stdio { argv }
                            }
                            Service::Http(http) => match Transport::parse(&http.url)? {
                                transport @ Transport::Http { .. } => transport,
                                _ => return Err(format!("{name} 的 url 不是 HTTP 地址")),
                            },
                        };
                        Ok((name, transport))
                    }).collect::<Result<_>>()?);
                }
            }
        }
        let minor = api_minor(&document.api);
        if !document.executables.is_empty() {
            let local_service = manifest.mcp.as_ref().is_some_and(|servers| {
                servers.values().any(|transport| matches!(transport, Transport::Stdio { .. }))
            });
            if minor < 6 || !local_service {
                return Err("executables 需要声明式 API ^1.6 和本插件声明的本地 stdio 服务".into());
            }
            // Every entry in files was already checked by package_file, including
            // canonical paths, regular file types and the absence of symlinks.
            let mut seen = std::collections::HashSet::new();
            if document.executables.len() > 16 || document.executables.iter().any(|path| {
                !path.starts_with("bin/") || !document.files.contains(path) || !seen.insert(path)
            }) {
                return Err("executables 最多列出 16 个不重复的 bin/ 下的文件，且必须同时列在 files 中".into());
            }
        }
        if let Some(ui)=&manifest.declarations.ui {
            use dolina_plugin_api::ui::{Surface,validate_views};
            validate_views(&ui.views)?;
            if minor<5 || ui.protocol!=2 || ui.provider.kind!="service" || ui.views.is_empty()
                || ui.views.iter().any(|v|v.surface!=Surface::SidebarPage || v.task.is_some() || v.task_source.is_some() || v.task_connection.is_some() || v.task_mcp.is_some() || v.id=="reports")
                || !matches!(manifest.mcp.as_ref().and_then(|m|m.get(&ui.provider.server)),Some(Transport::Stdio{..})) {
                return Err("服务页面需要 ^1.5、协议 2、本插件的本地服务和独立侧栏页".into());
            }
            if let Some(component)=ui.requires.iter().find(|c|!matches!(c.as_str(),"layout.split@1"|"data.tree@1"|"data.table@1"|"layout.tabs@1"|"ui.patch@1")){
                return Err(format!("宿主缺少页面能力 {component}，请升级 Dolina"));
            }
        }
        dolina_plugin_api::jobs::validate(&manifest.declarations.jobs, false)?;
        for job in &manifest.declarations.jobs {
            let dolina_plugin_api::jobs::Provider::Mcp { server, execute } = &job.provider else { return Err("需要 MCP 提供方".into()); };
            if minor < 4 || !matches!(manifest.mcp.as_ref().and_then(|servers|servers.get(server)),Some(Transport::Stdio{..}))
                || (manifest.declarations.user_actions(server).contains(&execute.as_str())
                    && manifest.declarations.test_reports.as_ref().and_then(|t|t.start.as_ref())!=Some(execute))
                || manifest.declarations.tool(server,execute).is_none_or(|tool| {
                    tool.ui_only || tool.category != Some(super::declarative::ToolCategory::Execute)
                }) {
                return Err("定时任务需要 ^1.4、本插件的本地服务和已声明的执行工具".into());
            }
        }
        manifest.declarations.icon = document.icon;
        manifest.declarations.review = document.review;
        if !manifest.declarations.is_empty() && minor < 1 {
            return Err("命令、快捷键、插件设置和斜杠命令要求 api: ^1.1 或更高".into());
        }
        if !manifest.declarations.menus.is_empty() && minor < 2 {
            return Err("插件菜单要求 api: ^1.2 或更高".into());
        }
        if (!manifest.declarations.agents.is_empty() || !manifest.declarations.models.is_empty()) && minor < 3 {
            return Err("插件 Agent 和服务商预设要求 api: ^1.3 或更高".into());
        }
        if let Some(runtime) = document.runtime {
            let node_service = manifest.mcp.as_ref().is_some_and(|servers| servers.values().any(|service| {
                matches!(service, Transport::Stdio { argv } if argv.first().is_some_and(|command| command == "node"))
            }));
            if !node_service {
                return Err("runtime.node 需要本插件至少一个使用 node 命令的本地 stdio 服务".into());
            }
            manifest.declarations.runtime = Some(runtime);
        }
        let generic = &manifest.declarations;
        if (!generic.tools.is_empty() || !generic.context.is_empty() || generic.environment.is_some()
            || generic.icon.is_some() || generic.review.is_some()) && minor < 4
        {
            return Err("工具声明、调用上下文、环境检查、图标和安装提示要求 api: ^1.4".into());
        }
        let empty = BTreeMap::new();
        let servers = manifest.mcp.as_ref().unwrap_or(&empty);
        validate_generic(generic, servers, minor)?;
        if let Some(page) = &manifest.declarations.test_reports {
            let methods = [Some(page.list.as_str()), Some(page.report.as_str()),page.start.as_deref(),page.devices.as_deref(),page.artifact.as_deref(),page.purge.as_deref(),page.health.as_deref(),page.repair.as_deref(),page.cancel.as_deref(),page.retry.as_deref(),page.explore.as_deref(),page.trace.as_deref(),page.control.as_deref(),page.export.as_deref(),page.configure.as_deref(),page.runs.as_deref(),page.status.as_deref(),page.inspect.as_deref(),page.bind.as_deref(),page.projects.as_deref(),page.forget.as_deref()];
            let mut unique = std::collections::HashSet::new();
            let legacy = !page.tool_categories.is_empty() || page.health.is_some() || page.repair.is_some() || page.configure.is_some();
            let newer = page.runs.is_some() || page.status.is_some() || page.inspect.is_some() || page.bind.is_some()
                || page.projects.is_some() || page.forget.is_some()
                || page.write_prompt.is_some() || page.reference_scheme.is_some() || !page.platforms.is_empty();
            let mut platform_ids = std::collections::HashSet::new();
            let bad_platforms = page.platforms.len() > 16 || page.platforms.iter().any(|platform|
                !dolina_plugin_api::ui::valid_id(&platform.id) || !platform_ids.insert(platform.id.as_str())
                    || !text(&platform.label, 24)
                    || [&platform.create, &platform.register].into_iter().flatten().any(|caption| !text(caption, 64)));
            if minor < 2 || minor < 4 && newer || minor >= 4 && legacy
                || page.title.trim().is_empty() || page.title.chars().count() > 64 || page.title.chars().any(char::is_control)
                || methods.into_iter().flatten().any(|m| !dolina_plugin_api::ui::valid_id(m) || !unique.insert(m))
                || page.tool_categories.len() > 256 || page.tool_categories.iter().any(|(name,category)|
                    !dolina_plugin_api::ui::valid_id(name) || !matches!(category.as_str(), "read"|"device"|"execute"|"external"|"destructive"))
                || page.explore.is_some() != page.trace.is_some() || (page.control.is_some() || page.export.is_some()) && page.trace.is_none()
                || page.repair.is_some() && page.health.is_none() || page.bind.is_some() && page.inspect.is_none()
                || page.forget.is_some() && page.projects.is_none()
                || page.write_prompt.as_ref().is_some_and(|text| text.trim().is_empty() || text.len() > 4096)
                || page.reference_scheme.as_ref().is_some_and(|scheme| !reference_scheme(scheme)) || bad_platforms
                || !servers.contains_key(&page.server) {
                return Err("测试页面需要标题及由当前插件声明的报告服务和工具".into());
            }
        }
        manifest.declarations.validate()?;
        for task in manifest.declarations.slash_commands.iter().filter_map(|command| command.session.as_ref()) {
            if !servers.contains_key(&task.server) || manifest.skills.as_ref().is_none_or(Vec::is_empty) {
                return Err("插件会话必须使用本插件声明的技能和 MCP 服务".into());
            }
        }
        Ok(manifest)
    }
}

/// Minor version of a `^1.x` requirement. `^1` means `^1.0`.
fn api_minor(api: &str) -> u32 {
    api.strip_prefix("^1.").and_then(|minor| minor.parse().ok()).unwrap_or(0)
}

fn reference_scheme(scheme: &str) -> bool {
    (2..=32).contains(&scheme.len()) && scheme.starts_with(|c: char| c.is_ascii_lowercase())
        && scheme.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
        && !matches!(scheme, "http" | "https" | "file" | "dolina" | "mailto" | "data" | "javascript")
}

fn text(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.chars().count() <= max && !value.chars().any(char::is_control)
}

/// Checks declarations that name tools of the plugin's own MCP servers.
fn validate_generic(contributions: &Contributions, servers: &BTreeMap<String, Transport>, minor: u32) -> Result<()> {
    use super::declarative::{ApprovalTitle, ToolCategory};
    let valid_id = dolina_plugin_api::ui::valid_id;
    if contributions.icon.as_ref().is_some_and(|icon| crate::assets::plugin_icon(icon).is_none()) {
        return Err("icon 须为宿主支持的 Lucide 图标名，例如 flask-conical".into());
    }
    if contributions.review.as_ref().is_some_and(|review| [&review.service, &review.skills, &review.warning, &review.acknowledge]
        .into_iter().flatten().any(|caption| !text(caption, 300)))
    {
        return Err("review 的每项说明须为 1–300 字的单行文字".into());
    }
    let mut count = 0;
    for (server, tools) in &contributions.tools {
        let Some(transport) = servers.get(server) else {
            return Err(format!("tools 引用了未声明的 MCP 服务 {server}"));
        };
        count += tools.len();
        for (name, spec) in tools {
            let category = spec.category.ok_or_else(|| format!("工具 {name} 缺少 category"))?;
            if (spec.ui_only || spec.notify_changes || spec.user_action)
                && (minor < 6 || !matches!(transport, Transport::Stdio { .. }))
            {
                return Err(format!("{server}.{name} 的界面和变更标记需要 ^1.6 和本插件声明的本地 stdio 服务"));
            }
            if spec.user_action && (matches!(category, ToolCategory::Read | ToolCategory::External)
                || contributions.test_reports.as_ref().is_some_and(|page| page.server == *server))
            {
                return Err(format!("{server}.{name} 的 userAction 仅支持未绑定旧报告页的设备、执行或破坏性工具"));
            }
            let bad_title = |title: &str| !text(title, 32);
            let invalid = !valid_id(name)
                || spec.destructive_when.len() > 4
                || spec.destructive_when.iter().any(|(key, value)| !valid_id(key) || !text(value, 64))
                || (category == ToolCategory::External) != spec.target.is_some()
                || spec.target.as_ref().is_some_and(|target| !valid_id(&target.argument) || !valid_id(&target.url)
                    || target.subdirectory.as_deref().is_some_and(|dir| !extensions::valid_id(dir))
                    || target.plugin_data.as_deref().is_some_and(|dir| !extensions::valid_id(dir))
                    || target.file.contains('\\') || target.file.contains(':')
                    || target.file.len() > 128 || target.file.starts_with('/') || target.file.contains("..")
                    || !target.file.ends_with(".json") || target.file.chars().any(char::is_control))
                || spec.approval.as_ref().and_then(|a| a.title.as_ref()).is_some_and(|title| match title {
                    ApprovalTitle::Plain(title) => bad_title(title),
                    ApprovalTitle::ByEffect { default, destructive } => bad_title(default) || bad_title(destructive),
                })
                || spec.approval.as_ref().and_then(|a| a.preview.as_ref()).is_some_and(|preview|
                    preview.allow.is_empty() || preview.allow.len() > 16 || preview.parts.is_empty() || preview.parts.len() > 12
                    || preview.allow.iter().any(|arg| !valid_id(arg))
                    || preview.parts.iter().any(|part| !text(part, 128) || !part.contains('{'))
                    || preview.values.len() > 8 || preview.values.values().any(|map| map.len() > 32
                        || map.iter().any(|(key, value)| key.len() > 64 || !text(value, 32))));
            if invalid {
                return Err(format!("工具声明无效：{server}.{name}"));
            }
        }
    }
    if count > 256 {
        return Err("tools 最多声明 256 个工具".into());
    }
    if let Some(environment) = &contributions.environment {
        let names = [Some(&environment.check), environment.repair.as_ref(), environment.configure.as_ref()];
        if !servers.contains_key(&environment.server)
            || names.into_iter().flatten().any(|name| !valid_id(name))
            || environment.background.as_ref().is_some_and(|text_| !text(text_, 120)) || environment.background.is_some() && environment.configure.is_none()
            || environment.review.as_ref().is_some_and(|text_| !text(text_, 120))
        {
            return Err("环境检查需要由当前插件声明的服务和工具".into());
        }
    }
    Ok(())
}

fn parse<T: serde::de::DeserializeOwned>(value: Value, name: &str) -> Result<T> {
    serde_json::from_value(value).map_err(|error| format!("{name}：{error}"))
}

/// Only a whole path argument may reference a file from the reviewed package.
/// Leave the token intact during inspection. Installation binds it to the final snapshot.
pub(crate) fn package_arg<'a>(arg: &'a str, root: &Path) -> Result<Option<&'a Path>> {
    if !arg.contains("${") {
        return Ok(None);
    }
    let relative = arg.strip_prefix("${PLUGIN_ROOT}/")
        .filter(|path| !path.is_empty() && !path.contains("${"))
        .map(Path::new)
        .ok_or("命令需要未配置的变量")?;
    if !relative.components().all(|part| matches!(part, Component::Normal(_))) {
        return Err("插件命令路径不能离开安装快照".into());
    }
    let file = root.join(relative).canonicalize().map_err(extensions::err)?;
    if !file.starts_with(root.canonicalize().map_err(extensions::err)?) || !file.is_file() {
        return Err("插件命令文件不在安装快照中".into());
    }
    Ok(Some(relative))
}

fn validate_package_argv(argv: &[String], root: &Path) -> Result<()> {
    for arg in argv {
        package_arg(arg, root)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn local_service() -> Value {
        json!({
            "manifestVersion":1,"id":"example.tools","name":"Tools","version":"1.0.0",
            "execution":"declarative","api":"^1.6",
            "contributes":{
                "mcpServers":{"local":{"command":"fixture"},"remote":{"url":"https://example.invalid"}},
                "tools":{"local":{"process":{"category":"execute"}}}
            }
        })
    }

    fn parse_manifest(value: &Value) -> Result<Contributions> {
        let document = serde_json::from_value(value.clone()).map_err(extensions::err)?;
        Manifest::validate(document, Path::new(".")).map(|m| m.declarations)
    }

    #[test]
    fn node_runtime_is_root_only_and_requires_a_matching_service() {
        let mut doc = local_service();
        assert!(parse_manifest(&doc).unwrap().runtime.is_none());
        doc["runtime"] = json!({"node": ">=24 <27"});
        for command in ["fixture", "nodejs", "./node", "/usr/local/bin/node"] {
            doc["contributes"]["mcpServers"]["local"]["command"] = json!(command);
            assert!(parse_manifest(&doc).unwrap_err().contains("runtime.node"));
        }
        doc["contributes"]["mcpServers"]["local"]["command"] = json!("node");
        let parsed = parse_manifest(&doc).unwrap();
        assert_eq!(serde_json::to_value(&parsed).unwrap()["runtime"], doc["runtime"]);
        assert_eq!(serde_json::from_value::<Contributions>(serde_json::to_value(&parsed).unwrap()).unwrap(), parsed);
        doc["contributes"]["runtime"] = doc["runtime"].take();
        doc.as_object_mut().unwrap().remove("runtime");
        assert!(parse_manifest(&doc).is_err());
        doc["contributes"].as_object_mut().unwrap().remove("runtime");
        for runtime in [json!(null), json!({"node": ">=27 <24"}), json!({"node":"22","url":"x"})] {
            doc["runtime"] = runtime;
            assert!(parse_manifest(&doc).is_err());
        }
    }

    #[test]
    fn tool_flags_require_a_local_categorized_service_and_do_not_change_old_manifests() {
        for flag in ["uiOnly", "notifyChanges", "userAction"] {
            let mut doc = local_service();
            doc["contributes"]["tools"]["local"]["process"][flag] = json!(true);
            let parsed = parse_manifest(&doc).unwrap();
            assert_eq!(serde_json::to_value(&parsed.tools).unwrap(), doc["contributes"]["tools"]);
            let mut remote = doc.clone();
            let tools = remote["contributes"]["tools"]["local"].take();
            remote["contributes"]["tools"] = json!({"remote":tools});
            assert!(parse_manifest(&remote).is_err());
            let mut unclassified = doc.clone();
            unclassified["contributes"]["tools"]["local"]["process"].as_object_mut().unwrap().remove("category");
            assert!(parse_manifest(&unclassified).is_err());
            doc["api"] = json!("^1.5");
            assert!(parse_manifest(&doc).is_err());
            doc["contributes"]["tools"]["local"]["process"][flag] = json!(false);
            assert_eq!(serde_json::to_value(parse_manifest(&doc).unwrap().tools).unwrap(),
                json!({"local":{"process":{"category":"execute"}}}));
        }
    }

    #[test]
    fn user_action_requests_never_grant_approval_and_ui_only_tools_cannot_run_as_jobs() {
        let mut doc = local_service();
        doc["contributes"]["tools"]["local"]["process"]["userAction"] = json!(true);
        let mut invalid = doc.clone();
        invalid["contributes"]["tools"]["local"]["process"]["category"] = json!("read");
        assert!(parse_manifest(&invalid).is_err());
        invalid["contributes"]["tools"]["local"]["process"] = json!({
            "category":"external","target":{"argument":"site","file":"targets.json","url":"url"},"userAction":true
        });
        assert!(parse_manifest(&invalid).is_err());
        doc["contributes"]["testReports"] = json!({"server":"local","title":"History","list":"read","report":"details"});
        assert!(parse_manifest(&doc).is_err());
        doc["contributes"]["testReports"]["server"] = json!("remote");
        parse_manifest(&doc).unwrap();
        doc["contributes"]["jobs"] = json!([{
            "id":"process","title":"Process","version":1,"schedule":true,
            "input":{"type":"object","properties":{},"additionalProperties":false},
            "provider":{"kind":"mcp","server":"local","execute":"process"}
        }]);
        let contributions = parse_manifest(&doc).unwrap();
        assert!(contributions.user_actions("local").is_empty());
        assert!(contributions.surface_job("local", "process").is_some());
        doc["contributes"]["tools"]["local"]["process"]["uiOnly"] = json!(true);
        assert!(parse_manifest(&doc).is_err());
    }
}
