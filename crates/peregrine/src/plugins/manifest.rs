use std::collections::BTreeMap;
use std::path::{Component, Path};

use serde::Deserialize;
use serde_json::Value;

use super::declarative::Contributions;
use super::registry::{self, Bundled, Execution};
use crate::extensions::{self, Result, Transport};

pub(crate) const FILE: &str = "peregrine-plugin.json";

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
    engines: Option<Engines>,
    #[serde(default)]
    contributes: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Engines {
    peregrine: String,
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
        && !id.starts_with("peregrine.")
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
        if document.manifest_version != 1 {
            return Err(format!("{FILE} 的 manifestVersion 不受支持"));
        }
        if !namespace_id(&document.id) {
            return Err("插件 ID 必须是小写点分命名空间（如 acme.tools），且不能使用 peregrine.*".into());
        }
        if document.name.trim().is_empty() || document.name.chars().count() > 96 {
            return Err("插件名称须为 1–96 字符".into());
        }
        semver::Version::parse(&document.version).map_err(|error| format!("插件版本无效：{error}"))?;
        if !registry::compatible(&document.api) {
            return Err(format!("插件需要宿主 API {}，当前为 {}.{}", document.api, super::API.0, super::API.1));
        }
        if let Some(engines) = document.engines {
            let requirement = semver::VersionReq::parse(&engines.peregrine)
                .map_err(|error| format!("engines.peregrine 无效：{error}"))?;
            let version = semver::Version::parse(env!("CARGO_PKG_VERSION")).map_err(extensions::err)?;
            if !requirement.matches(&version) {
                return Err(format!("插件要求 Peregrine {}，当前为 {version}", engines.peregrine));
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
        if !manifest.declarations.is_empty() && minor < 1 {
            return Err("命令、快捷键、插件设置和斜杠命令要求 api: ^1.1 或更高".into());
        }
        if !manifest.declarations.menus.is_empty() && minor < 2 {
            return Err("插件菜单要求 api: ^1.2 或更高".into());
        }
        if (!manifest.declarations.agents.is_empty() || !manifest.declarations.models.is_empty()) && minor < 3 {
            return Err("插件 Agent 和服务商预设要求 api: ^1.3 或更高".into());
        }
        manifest.declarations.validate()?;
        Ok(manifest)
    }
}

/// Minor version of a `^1.x` requirement. `^1` means `^1.0`.
fn api_minor(api: &str) -> u32 {
    api.strip_prefix("^1.").and_then(|minor| minor.parse().ok()).unwrap_or(0)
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
