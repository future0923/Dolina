//! User-created rules for one reviewed write tool in one ordinary chat project.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{Library, Mcp, Result, Transport, canonical};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Rule {
    pub project: PathBuf,
    pub server: String,
    #[serde(default, skip_serializing_if="Option::is_none")]
    pub category: Option<Category>,
    pub tool: String,
    service: String,
    descriptor: String,
    /// When the user approved it, in Unix milliseconds. Zero for rules saved before this was kept.
    #[serde(default)]
    pub approved_at: u64,
    /// Calls it has let through, including the one the user approved it on.
    #[serde(default)]
    pub uses: u64,
}

/// Two rules are the same approval when they cover the same tool, service and project;
/// when and how often it was used does not matter.
impl PartialEq for Rule {
    fn eq(&self, other: &Self) -> bool {
        self.project == other.project
            && self.server == other.server
            && self.category == other.category
            && self.tool == other.tool
            && self.service == other.service
            && self.descriptor == other.descriptor
    }
}

impl Eq for Rule {}

fn fingerprint(value: &Value) -> String {
    fn ordered(value: &Value) -> Value {
        match value {
            Value::Array(items) => Value::Array(items.iter().map(ordered).collect()),
            Value::Object(fields) => {
                let fields = fields.iter().collect::<std::collections::BTreeMap<_, _>>();
                Value::Object(
                    fields
                        .into_iter()
                        .map(|(key, value)| (key.clone(), ordered(value)))
                        .collect(),
                )
            }
            other => other.clone(),
        }
    }
    format!(
        "{:x}",
        Sha256::digest(ordered(value).to_string().as_bytes())
    )
}

fn identity(server: &Mcp) -> Option<String> {
    // Keep the first release away from shared/plugin tools and remote account
    // bindings. Their ability to write still requires an individual approval.
    if server.owner.is_some()
        || server.secret_name.is_some()
        || !matches!(server.transport, Transport::Stdio { .. })
    {
        return None;
    }
    serde_json::to_value((
        &server.name,
        &server.transport,
        &server.scope,
        server.per_session,
    ))
    .ok()
    .map(|value| fingerprint(&value))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Category { pub plugin:String, pub snapshot:PathBuf, pub kind:String, pub environment:Option<String>, #[serde(default)] pub destination:Option<String>, #[serde(default)] pub digest:Option<String> }
impl Category {
    pub(crate) fn label(&self)->String { match self.kind.as_str(){"device"=>"「设备」类操作".into(),"execute"=>"「执行」类操作".into(),"external"=>format!("访问 {}",self.environment.as_deref().unwrap_or("外部环境")),_=>"「破坏」类操作".into()} }
    pub(crate) fn explanation(&self) -> String {
        let detail = match self.kind.as_str() {
            "device" => "设备类：会租用设备并操作 App".to_owned(),
            "execute" => "执行类：会在本机运行代码".to_owned(),
            "external" => match self.environment.as_deref() {
                Some(env) => format!("外部类：会向环境 {env} 发请求"),
                None => "外部类：会向外部服务发请求".to_owned(),
            },
            _ => "破坏类：操作无法撤销 · 每次都会问你".to_owned(),
        };
        match &self.destination {
            Some(url) => format!("· {detail} · {url}"),
            None => format!("· {detail}"),
        }
    }
    pub(super) fn resolve(library:&Library, server:&Mcp, descriptor:&Value, args:&Value, project:&Path, profile:&Path)->Option<Self>{
        let plugin=library.plugins.iter().find(|p|Some(&p.id)==server.owner.as_ref() && p.active(project,&Default::default()))?;
        Self::from_active(plugin, server, descriptor, args, project, profile, false)
    }

    // The broker already checked this installation with the current turn's
    // grants. A manual grant still requires a bound destination for this call.
    pub(super) fn bound_external(
        plugin: &super::Plugin,
        server: &Mcp,
        descriptor: &Value,
        args: &Value,
        project: &Path,
        profile: &Path,
    ) -> Result<Self> {
        Self::from_active(plugin, server, descriptor, args, project, profile, true)
            .filter(|c| c.destination.is_some() && c.digest.is_some())
            .ok_or_else(|| "请配置有效的项目环境后重试".into())
    }

    fn from_active(
        plugin: &super::Plugin,
        server: &Mcp,
        descriptor: &Value,
        args: &Value,
        project: &Path,
        profile: &Path,
        require_binding: bool,
    ) -> Option<Self> {
        let tool=descriptor["name"].as_str()?;
        // The reviewed manifest decides the category. The live descriptor can only make a call more dangerous.
        let spec=plugin.declarations.tool(&server.name,tool)?;
        let reset=!spec.destructive_when.is_empty() && spec.destructive_when.iter().all(|(key,value)|args[key].as_str()==Some(value.as_str()));
        let kind=if descriptor["annotations"]["destructiveHint"]==true || reset {"destructive"}else{spec.category?.key()};
        if !matches!(kind,"execute"|"device"|"destructive"|"external"){return None;}
        // Escalating an external tool to destructive removes all saved
        // grants, but must not remove the original environment binding.
        let target = spec.target.as_ref().filter(|_| kind == "external" || require_binding);
        let environment=target.and_then(|t|args[t.argument.as_str()].as_str())
            .filter(|s|s.len()<=128 && !s.is_empty() && !s.chars().any(char::is_control)).map(str::to_owned);
        let binding=target.and_then(|target| {
            // A tool can select a reviewed location, never supply a path. No
            // fallback when an advertised workspace is missing or changed.
            let selection = descriptor["_meta"]["dolina/environmentRoot"].as_str();
            let (scope, base) = if selection == Some("plugin-data") {
                let storage = target.plugin_data.as_deref()?;
                let relative = descriptor["_meta"]["dolina/environmentDirectory"].as_str()?;
                let mut parts = relative.split('/');
                if parts.next() != Some(storage) || parts.any(|part|
                    part.is_empty() || part.len() > 128
                        || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
                { return None; }
                (profile, profile.join(relative))
            } else {
                let base = match target.subdirectory.as_deref() {
                    None => project.to_owned(),
                    Some(dir) if super::valid_id(dir) => match selection {
                        Some("project") => project.to_owned(),
                        Some("subdirectory") => project.join(dir),
                        _ => return None,
                    },
                    _ => return None,
                };
                (project, base)
            };
            let file = super::open_scoped(scope, &base.join(&target.file)).ok()?;
            let meta=file.metadata().ok()?;
            if !meta.is_file() || meta.len()>65536{return None;}
            let mut bytes=Vec::new();use std::io::Read;file.take(65537).read_to_end(&mut bytes).ok()?;if bytes.len()>65536{return None;}
            let entries:Value=serde_json::from_slice(&bytes).ok()?;let url=reqwest::Url::parse(entries.get(environment.as_deref()?)?.get(&target.url)?.as_str()?).ok()?;
            if !matches!(url.scheme(),"http"|"https") || !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some(){return None;}
            Some((url.to_string(),format!("{:x}",Sha256::digest(&bytes))))
        });
        let (destination,digest)=binding.unzip();
        Some(Self {
            plugin: plugin.id.clone(),
            snapshot: plugin.dir.clone(),
            kind: kind.into(),
            environment,
            destination,
            digest,
        })
    }
}

fn plugin_identity(server:&Mcp)->Option<String>{
    let mut identity=serde_json::to_value((&server.owner,&server.name,&server.transport,&server.scope,&server.options,&server.allowed,&server.blocked,server.per_session)).ok()?;
    if let Some(revision)=super::native_commands::linked_revision(server).ok()? {
        identity.as_array_mut()?.push(serde_json::json!({"nativeRevision":revision}));
    }
    Some(fingerprint(&identity))
}
impl Rule {
    pub(super) fn for_tool(project: &Path, server: &Mcp, descriptor: &Value) -> Option<Self> {
        if descriptor["annotations"]["readOnlyHint"] == true
            || !project.is_dir()
            || crate::store::is_chat_dir(project)
        {
            return None;
        }
        let rule = Self {
            project: canonical(project),
            category: None,
            server: server.name.clone(),
            service: identity(server)?,
            tool: descriptor["name"].as_str()?.to_owned(),
            descriptor: fingerprint(descriptor),
            approved_at: 0,
            uses: 0,
        };
        (!rule.tool.is_empty() && rule.applies_to(server)).then_some(rule)
    }

    pub(super) fn for_category(project:&Path,server:&Mcp,tools:&[Value],category:&Category)->Option<Self>{
        // An external destination also needs a reviewed environment binding before a grant can persist.
        if !(matches!(category.kind.as_str(),"device"|"execute") || category.kind=="external" && category.digest.is_some()) || !project.is_dir() || crate::store::is_chat_dir(project) || !server.ask_writes || server.secret_name.is_some() {return None;}
        let mut descriptors=tools.to_vec();descriptors.sort_by(|a,b|a["name"].as_str().cmp(&b["name"].as_str()));
        Some(Self{project:canonical(project),server:server.name.clone(),tool:category.label(),service:plugin_identity(server)?,descriptor:fingerprint(&Value::Array(descriptors)),category:Some(category.clone()),approved_at:0,uses:0})
    }
    fn applies_to(&self, server: &Mcp) -> bool {
        if let Some(category)=&self.category {return server.name==self.server && server.owner.as_ref()==Some(&category.plugin) && server.on && server.ask_writes && server.scope.includes(&self.project) && plugin_identity(server).as_deref()==Some(&self.service);}
        server.name == self.server
            && server.on
            && server.ask_writes
            && server.scope.includes(&self.project)
            && !server.blocked.contains(&self.tool)
            && server
                .allowed
                .as_ref()
                .is_some_and(|list| list.contains(&self.tool))
            && identity(server).is_some_and(|identity| identity == self.service)
    }

    #[cfg(test)]
    pub(crate) fn fixture(project: &Path, server: &Mcp, tool: &str) -> Self {
        Self::for_tool(project, server, &serde_json::json!({"name": tool})).expect("a reviewed write tool")
    }

    #[cfg(test)]
    pub(crate) fn fixture_category(project: &Path, library: &Library, server: &Mcp, tools: &[Value]) -> Self {
        let category = Category::resolve(library, server, &tools[0], &Value::Null, project, project).unwrap();
        Self::for_category(project, server, tools, &category).expect("a reviewed category")
    }

    pub(crate) fn store(&self, root: &Path) -> Result<()> {
        Library::update(root, |library| {
            if !self.plugin_active(library) || !library.mcp.iter().any(|server| self.applies_to(server)) {
                return Err("服务设置已变化，未保存项目批准".into());
            }
            library.mcp_write_rules.retain(|old| {
                old.project != self.project || old.server != self.server || old.tool != self.tool
            });
            if library.mcp_write_rules.len() >= 500 {
                return Err("项目批准规则已达到上限".into());
            }
            library.mcp_write_rules.push(Self { approved_at: agent_core::now_ms(), uses: 1, ..self.clone() });
            Ok(())
        })
    }

    /// Count a call the rule let through without asking.
    pub(super) fn used(&self, root: &Path) -> Result<()> {
        Library::update(root, |library| {
            if let Some(rule) = library.mcp_write_rules.iter_mut().find(|rule| **rule == *self) {
                rule.uses = rule.uses.saturating_add(1);
            }
            Ok(())
        })
    }

    fn plugin_active(&self,library:&Library)->bool{self.category.as_ref().is_none_or(|c|library.plugins.iter().any(|p|p.id==c.plugin && p.dir==c.snapshot && p.active(&self.project,&Default::default())))}
    pub(super) fn active(&self, root: &Path) -> Result<bool> {
        let library = Library::load(root)?;
        Ok(self.plugin_active(&library) && library.mcp_write_rules.contains(self)
            && library.mcp.iter().any(|server| self.applies_to(server)))
    }

    pub(crate) fn revoke(&self, root: &Path) -> Result<()> {
        Library::update(root, |library| {
            library.mcp_write_rules.retain(|rule| rule != self);
            Ok(())
        })
    }
}

pub(super) fn prune(library: &mut Library) {
    library
        .mcp_write_rules
        .retain(|rule| library.mcp.iter().any(|server| rule.applies_to(server)));
}

#[cfg(test)]
mod environment_tests {
    use super::*;
    use crate::extensions::catalog;
    use serde_json::json;
    use std::fs;

    #[test]
    fn external_target_uses_only_the_reviewed_directory_and_rechecks_the_digest() {
        let package = tempfile::tempdir().unwrap();
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let nested = root.join("suite");
        fs::create_dir(&nested).unwrap();
        let file = "environments.json";
        let root_bytes = r#"{"dev":{"baseURL":"https://root.example/"}}"#;
        let nested_bytes = r#"{"dev":{"baseURL":"https://suite.example/"}}"#;
        fs::write(root.join(file), root_bytes).unwrap();
        fs::write(nested.join(file), nested_bytes).unwrap();
        let mut doc = json!({
            "manifestVersion":1,"id":"example.env","name":"Env","version":"1.0.0",
            "execution":"declarative","api":"^1.6",
            "contributes":{
                "mcpServers":{"svc":{"command":"fixture"}},
                "tools":{"svc":{"get":{"category":"external","target":{
                    "argument":"environment", "url":"baseURL", "file":file
                }}}}
            }
        });
        let parse = |doc: &Value| {
            fs::write(package.path().join("dolina-plugin.json"), doc.to_string()).unwrap();
            catalog::read_plugin(package.path())
        };
        let args = json!({"environment":"dev", "directory":"../../secret"});
        let resolve = |draft: &catalog::PluginDraft, selection: &str| {
            let descriptor = json!({"name":"get","_meta":{"dolina/environmentRoot":selection}});
            Category::bound_external(&draft.plugin, &draft.mcp[0], &descriptor, &args, &root, &root)
        };
        let legacy = parse(&doc).unwrap();
        assert_eq!(resolve(&legacy, "subdirectory").unwrap().destination.as_deref(), Some("https://root.example/"));
        for invalid in ["", "..", "../other", "/tmp", "a/b", "a\\b"] {
            doc["contributes"]["tools"]["svc"]["get"]["target"]["subdirectory"] = json!(invalid);
            assert!(parse(&doc).is_err());
        }
        doc["contributes"]["tools"]["svc"]["get"]["target"]["subdirectory"] = json!("suite");
        let draft = parse(&doc).unwrap();
        assert_eq!(resolve(&draft, "project").unwrap().destination.as_deref(), Some("https://root.example/"));
        for invalid in ["", "other", "../suite", "unavailable"] {
            assert!(resolve(&draft, invalid).is_err());
        }
        let selected = || resolve(&draft, "subdirectory");
        let approved = selected().unwrap();
        assert_eq!(approved.destination.as_deref(), Some("https://suite.example/"));
        assert_eq!(approved.digest, Some(format!("{:x}", Sha256::digest(nested_bytes))));
        fs::write(nested.join(file), format!("{nested_bytes}\n")).unwrap();
        assert_ne!(selected().unwrap(), approved);
        fs::write(nested.join(file), "{}").unwrap();
        assert!(selected().is_err());
        fs::remove_file(nested.join(file)).unwrap();
        assert!(selected().is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(root.join(file), nested.join(file)).unwrap();
            assert!(selected().is_err());
            fs::remove_file(nested.join(file)).unwrap();
            fs::remove_dir(&nested).unwrap();
            symlink(&root, &nested).unwrap();
            assert!(selected().is_err());
        }
    }

    #[test]
    fn private_working_copy_uses_only_the_declared_plugin_data_root() {
        let package = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let profile = tempfile::tempdir().unwrap();
        let work = profile.path().join("testlab").join("project").join("teams").join("member").join("draft");
        fs::create_dir_all(&work).unwrap();
        let bytes = r#"{"dev":{"baseURL":"https://team.example/"}}"#;
        fs::write(work.join("environments.json"), bytes).unwrap();
        let mut doc = json!({
            "manifestVersion":1,"id":"example.env","name":"Env","version":"1.0.0",
            "execution":"declarative","api":"^1.6",
            "contributes":{
                "mcpServers":{"svc":{"command":"fixture"}},
                "tools":{"svc":{"publish":{"category":"external","target":{
                    "argument":"environment", "url":"baseURL", "file":"environments.json", "pluginData":"testlab"
                }}}}
            }
        });
        let read = |doc: &Value| {
            fs::write(package.path().join("dolina-plugin.json"), doc.to_string()).unwrap();
            catalog::read_plugin(package.path())
        };
        let legacy_project = json!({
            "name":"publish", "_meta":{"dolina/environmentRoot":"project"}
        });
        let bad = read(&doc).unwrap();
        assert!(Category::bound_external(
            &bad.plugin, &bad.mcp[0], &legacy_project, &json!({"environment":"dev"}),
            project.path(), profile.path()
        ).is_err(), "a project file must not stand in for a private working copy");
        let draft = read(&doc).unwrap();
        let directory = "testlab/project/teams/member/draft";
        let descriptor = |directory: &str| json!({
            "name":"publish", "_meta":{
                "dolina/environmentRoot":"plugin-data", "dolina/environmentDirectory":directory
            }
        });
        let approved = Category::bound_external(
            &draft.plugin, &draft.mcp[0], &descriptor(directory), &json!({"environment":"dev"}),
            project.path(), profile.path()
        ).unwrap();
        assert_eq!(approved.destination.as_deref(), Some("https://team.example/"));
        assert_eq!(approved.digest, Some(format!("{:x}", Sha256::digest(bytes))));
        for invalid in ["", "other/project", "testlab/../other", "/testlab/project", "testlab//project"] {
            assert!(Category::bound_external(
                &draft.plugin, &draft.mcp[0], &descriptor(invalid), &json!({"environment":"dev"}),
                project.path(), profile.path()
            ).is_err(), "accepted invalid private directory {invalid:?}");
        }
        fs::write(work.join("environments.json"), format!("{bytes}\n")).unwrap();
        let changed = Category::bound_external(
            &draft.plugin, &draft.mcp[0], &descriptor(directory), &json!({"environment":"dev"}),
            project.path(), profile.path()
        ).unwrap();
        assert_ne!(changed.digest, approved.digest);
        doc["contributes"]["tools"]["svc"]["publish"]["target"]["subdirectory"] = json!("testlab");
        assert!(read(&doc).is_ok(), "a reviewed tool may select its project or private working copy");
    }
}
