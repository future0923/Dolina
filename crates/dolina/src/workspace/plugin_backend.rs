//! Service-backed native pages. A provider describes one installation in one
//! project. The page never receives transport settings, secrets or a raw broker.
use crate::{
    extensions::{self, Library, Mcp, Plugin, ReadMcp, Result},
    plugins::declarative::{CallContext, ToolCategory},
    store,
};
use dolina_gpui::surface::{Contribution, Conversation, Provider, Tools};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

/// Map a reviewed declaration into the operations available to a native surface.
/// The SDK sees only the declaration for this surface, not the plugin's settings.
struct Binding {
    service: String,
    declaration: Value,
    current: Box<dyn Fn(&Plugin) -> bool + Send + Sync>,
    reads: Vec<String>,
    progress: Option<(String, String)>,
    linked_buttons: &'static [&'static str],
}

impl Binding {
    /// A service can register GPUI views using its ordinary tool declarations.
    /// Older view contracts receive their own declaration unchanged.
    fn service(plugin: &Plugin, name: &str) -> Option<Self> {
        if plugin.desktop.is_some() {
            crate::plugins::desktop::get(&plugin.id, &plugin.dir)?;
        }
        Self::bind(
            plugin,
            name,
            super::linked::registered(&plugin.id, &plugin.dir, name),
        )
    }

    fn bind(plugin: &Plugin, name: &str, surface: Option<&Contribution>) -> Option<Self> {
        if plugin
            .declarations
            .test_reports
            .as_ref()
            .is_some_and(|page| page.server == name)
        {
            return Self::reports(plugin);
        }
        let declarations = &plugin.declarations;
        let tools = declarations.tools.get(name);
        let ui = declarations
            .ui
            .as_ref()
            .filter(|ui| ui.provider.server == name);
        let jobs = declarations.jobs.iter().filter(|job| {
            matches!(&job.provider, dolina_plugin_api::jobs::Provider::Mcp {server, ..} if server == name)
        }).collect::<Vec<_>>();
        if tools.is_none() && ui.is_none() && jobs.is_empty() {
            return None;
        }
        let declaration = json!({"server":name,"tools":tools,"ui":ui,"jobs":jobs});
        let surface = surface.filter(|surface| {
            surface.plugin == plugin.id && surface.server == name && (surface.accepts)(&declaration)
        });
        let reviewed = declarations.clone();
        Some(Self {
            service: name.to_owned(),
            declaration,
            current: Box::new(move |p| p.declarations == reviewed),
            reads: Vec::new(),
            progress: Self::shared_progress(plugin, name, surface),
            linked_buttons: surface.map_or(&[], |surface| surface.user_actions),
        })
    }

    fn shared_progress(
        plugin: &Plugin,
        server: &str,
        surface: Option<&Contribution>,
    ) -> Option<(String, String)> {
        let (start, status) = surface?.progress?;
        plugin.declarations.surface_job(server, start)?;
        let spec = plugin.declarations.tool(server, status)?;
        (spec.category == Some(ToolCategory::Read) && spec.destructive_when.is_empty())
            .then(|| (start.into(), status.into()))
    }

    /// Compatibility adapter for the original declarative report provider.
    fn reports(plugin: &Plugin) -> Option<Self> {
        let page = plugin.declarations.test_reports.as_ref()?;
        let reviewed = page.clone();
        let reads = [
            Some(&page.list),
            Some(&page.report),
            page.artifact.as_ref(),
            page.runs.as_ref(),
            page.status.as_ref(),
            page.projects.as_ref(),
            page.trace.as_ref(),
            page.export.as_ref(),
            page.inspect.as_ref(),
            page.health.as_ref(),
        ]
        .into_iter()
        .flatten()
        .cloned()
        .collect();
        Some(Self {
            service: page.server.clone(),
            declaration: serde_json::to_value(page).ok()?,
            current: Box::new(move |p| p.declarations.test_reports.as_ref() == Some(&reviewed)),
            reads,
            progress: page.start.clone().zip(page.status.clone()),
            linked_buttons: &[],
        })
    }
}

struct Backend {
    mount: Option<dolina_plugin_sdk::Lifetime>,
    root: PathBuf,
    plugin: String,
    snapshot: PathBuf,
    project: PathBuf,
    binding: Binding,
}

impl Backend {
    fn authorize<'a>(&self, library: &'a Library) -> Result<(&'a Plugin, &'a Mcp)> {
        if self.mount.as_ref().is_some_and(|mount| !mount.is_current()) {
            return Err("插件页面已关闭".into());
        }
        let plugin = library
            .plugins
            .iter()
            .find(|p| {
                p.id == self.plugin
                    && p.dir == self.snapshot
                    && p.active(&self.project, &Default::default())
                    && (p.desktop.is_none()
                        || crate::plugins::desktop::get(&p.id, &p.dir).is_some())
                    && (self.binding.current)(p)
            })
            .ok_or("插件已停用、更新或不适用于此项目")?;
        let server = library
            .mcp
            .iter()
            .find(|s| {
                s.on && !s.options.manual
                    && s.owner.as_ref() == Some(&plugin.id)
                    && s.name == self.binding.service
                    && s.scope.includes(&self.project)
            })
            .ok_or("插件服务不可用")?;
        Ok((plugin, server))
    }

    /// The shared job cache may satisfy a request without entering the broker.
    /// Check the live allow/block lists first, even on this fast path.
    fn check_read(&self, plugin: &Plugin, server: &Mcp, tool: &str) -> Result<()> {
        let read = match plugin.declarations.tool(&server.name, tool) {
            Some(spec) => {
                spec.category == Some(ToolCategory::Read) && spec.destructive_when.is_empty()
            }
            None => self.binding.reads.iter().any(|id| id == tool),
        };
        if !read
            || server.blocked.contains(tool)
            || server
                .allowed
                .as_ref()
                .is_some_and(|list| !list.iter().any(|id| id == tool))
        {
            return Err("此页面需要的查询工具不可用".into());
        }
        Ok(())
    }
}

impl Tools for Backend {
    fn active(&self) -> bool {
        Library::load(&self.root).is_ok_and(|library| self.authorize(&library).is_ok())
    }

    fn read(&self, tool: &str, args: &Value) -> Result<Value> {
        extensions::read_recovery::bounded(|| self.read_once(tool, args))
    }

    fn read_once(&self, tool: &str, args: &Value)
        -> std::result::Result<Value, dolina_gpui::read_recovery::ReadFailure>
    {
        let library = Library::load(&self.root)?;
        let (plugin, server) = self.authorize(&library)?;
        self.check_read(plugin, server, tool)?;
        ReadMcp::open_projection(&self.root, &self.project, server.clone(), self.binding.progress.is_some())?.call_once(
            &self.binding.service, tool, args,
        )
    }

    fn call(&self, tool: &str, args: Value) -> Result<Value> {
        let library = Library::load(&self.root)?;
        let (plugin, server) = self.authorize(&library)?;
        // Only declared buttons and separately approved jobs can execute.
        let result = extensions::service_action(
            &self.root,
            &self.project,
            plugin,
            server.clone(),
            tool,
            args,
            self.binding.linked_buttons,
        )?;
        if plugin
            .declarations
            .surface_job(&self.binding.service, tool)
            .is_some()
            && !plugin
                .declarations
                .tool(&self.binding.service, tool)
                .is_some_and(|s| s.notify_changes)
        {
            self.revision(true);
        }
        Ok(result)
    }

    fn revision(&self, notify: bool) -> u64 {
        if self.mount.as_ref().is_some_and(|mount| !mount.is_current()) {
            return 0;
        }
        extensions::jobs::changes(
            &self.root,
            &self.project,
            &self.plugin,
            &self.binding.service,
            notify,
        )
    }

    fn progress(&self, task: &str, tool: &str, id: &str) -> Result<Option<Value>> {
        if id.is_empty() {
            return Err("缺少任务编号".into());
        }
        let version = extensions::library_change();
        let library = Library::load(&self.root)?;
        let (plugin, server) = self.authorize(&library)?;
        self.check_read(plugin, server, tool)?;
        if server.blocked.contains(task)
            || server
                .allowed
                .as_ref()
                .is_some_and(|names| !names.iter().any(|name| name == task))
        {
            return Err("当前任务不可用".into());
        }
        let feed = match self.binding.progress.as_ref() {
            Some((action, status)) if action == task && status == tool => task.to_owned(),
            // Generic jobs can use several read-only progress projections.
            // Do not let two projection tools share a cached response.
            None if matches!(&server.transport, extensions::Transport::Stdio { .. })
                && plugin
                    .declarations
                    .surface_job(&server.name, task)
                    .is_some() =>
            {
                format!("{task}/{tool}")
            }
            _ => return Err("页面未声明此任务的进度查询".into()),
        };
        let key = extensions::jobs::FeedKey {
            root: self.root.clone(),
            project: self.project.clone(),
            plugin: self.plugin.clone(),
            snapshot: self.snapshot.clone(),
            service: self.binding.service.clone(),
            task: feed,
            run: id.into(),
            version,
        };
        key.read(|cursor| {
            ReadMcp::open_projection(&self.root, &self.project, server.clone(), self.binding.progress.is_some())?.call(
                &self.binding.service,
                tool,
                &json!({"runId":id,"afterSeq":cursor,"waitFor":"progress"}),
            )
        })
    }

    fn conversation(&self, id: agent_core::ConversationId) -> Option<Conversation> {
        let library = Library::load(&self.root).ok()?;
        let (plugin, _) = self.authorize(&library).ok()?;
        if !plugin.declarations.wants(CallContext::Conversation) {
            return None;
        }
        let meta = store::conversation_store().load(id).ok()?;
        if meta.id != id
            || extensions::canonical(&meta.project) != extensions::canonical(&self.project)
        {
            return None;
        }
        Some(Conversation {
            title: meta.display_title().to_owned(),
            agent: Some(meta.agent),
        })
    }
}

/// Data for the installation review. No service is started during review.
pub(super) fn declaration(plugin: &Plugin, server: &str) -> Option<Value> {
    Some(Binding::service(plugin, server)?.declaration)
}

// Fail a signed update before replacing the last working installation.
// No callback is looked up via the registry currently being replaced.
pub(crate) fn accepts_surface(plugin: &Plugin, surface: &Contribution) -> bool {
    Binding::bind(plugin, surface.server, None)
        .is_some_and(|binding| (surface.accepts)(&binding.declaration))
}

pub(super) fn providers(project: &Path) -> Vec<Provider> {
    scoped_providers(project, None)
}

pub(super) fn scoped_providers(
    project: &Path,
    mount: Option<dolina_plugin_sdk::Lifetime>,
) -> Vec<Provider> {
    providers_at(extensions::root(), project, mount)
}

fn providers_at(
    root: PathBuf,
    project: &Path,
    mount: Option<dolina_plugin_sdk::Lifetime>,
) -> Vec<Provider> {
    let Ok(library) = Library::load(&root) else {
        return vec![];
    };
    library
        .mcp
        .iter()
        .filter_map(|server| {
            let owner = server.owner.as_ref()?;
            let plugin = library.plugins.iter().find(|plugin| &plugin.id == owner)?;
            let binding = Binding::service(plugin, &server.name)?;
            let backend = Backend {
                mount: mount.clone(),
                root: root.clone(),
                plugin: plugin.id.clone(),
                project: project.into(),
                snapshot: plugin.dir.clone(),
                binding,
            };
            backend.authorize(&library).ok()?;
            Some(Provider {
                plugin: plugin.id.clone(),
                name: plugin.name.clone(),
                icon: crate::assets::plugin_icon_or_default(plugin.declarations.icon.as_deref()),
                snapshot: plugin.dir.clone(),
                project: project.into(),
                server: backend.binding.service.clone(),
                declaration: backend.binding.declaration.clone(),
                backend: Arc::new(backend),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(root: &Path) -> (Backend, Library) {
        let library: Library = serde_json::from_value(json!({
            "plugins": [{
                "id":"sample","name":"Sample","description":"","version":"1",
                "dir":root.join("install"),"scope":{"kind":"all"},"on":true,
                "declarations":{
                    "testReports":{
                        "title":"History","server":"local","list":"history","report":"detail",
                        "start":"begin","status":"poll"
                    },
                    "tools":{"local":{
                        "fetch":{"category":"read"},"write":{"category":"execute"},
                        "mixed":{"category":"read","destructiveWhen":{"action":"delete"}}
                    }}
                }
            }],
            "mcp": [{
                "name":"local","owner":"sample","transport":"stdio",
                "argv":["unused"],"on":true
            }]
        }))
        .unwrap();
        let plugin = &library.plugins[0];
        let backend = Backend {
            mount: None,
            root: root.into(),
            project: root.join("project"),
            plugin: plugin.id.clone(),
            snapshot: plugin.dir.clone(),
            binding: Binding::reports(plugin).unwrap(),
        };
        (backend, library)
    }

    #[test]
    fn ordinary_service_needs_no_report_contract_and_expires_with_its_mount() {
        let root = tempfile::tempdir().unwrap();
        let (backend, mut library) = fixture(root.path());
        let plugin = &mut library.plugins[0];
        plugin.declarations.test_reports = None;
        plugin
            .declarations
            .tools
            .insert("other".into(), Default::default());
        plugin.id = "example.reader".into();
        library.mcp[0].owner = Some(plugin.id.clone());
        let scope = dolina_plugin_sdk::Scope::default();
        std::fs::write(
            root.path().join("library.json"),
            serde_json::to_vec(&library).unwrap(),
        )
        .unwrap();
        let providers = providers_at(root.path().into(), &backend.project, Some(scope.lifetime()));
        assert_eq!(providers.len(), 1);
        let provider = &providers[0];
        assert_eq!(provider.plugin, "example.reader");
        assert_eq!(provider.server, "local");
        assert_eq!(provider.declaration["tools"]["fetch"]["category"], "read");
        assert!(provider.declaration.get("other").is_none());
        assert!(provider.declaration.get("report").is_none());
        assert!(provider.backend.active());
        assert!(provider.backend.progress("begin", "poll", "r").is_err());
        drop(scope);
        assert!(!provider.backend.active());
        assert!(provider.backend.read("fetch", &json!({})).is_err());
        assert!(provider.backend.call("write", json!({})).is_err());
        assert_eq!(provider.backend.revision(true), 0);
    }

    #[cfg(unix)]
    #[test]
    fn ordinary_service_jobs_require_permission_and_isolate_progress() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let project = root.join("docs");
        std::fs::create_dir(&project).unwrap();
        let log = root.join("operations");
        let tools = json!([
            {"name":"build"},
            {"name":"write"},
            {"name":"phase","annotations":{"readOnlyHint":true}},
            {"name":"count","annotations":{"readOnlyHint":true}}
        ]);
        let rpc = r#"
while IFS= read -r msg; do
  id=$(printf '%s' "$msg" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$msg" in
    *'"method":"initialize"'*) result='{"protocolVersion":"2025-03-26","capabilities":{"tools":{}}}' ;;
    *'"method":"tools/list"'*) result='{"tools":'"$1"'}' ;;
    *'"method":"tools/call"'*)
      printf '%s\n' "$msg" >> "$2"
      case "$msg" in
        *'"name":"phase"'*) result='{"runId":"sample","nextSeq":1,"progress":{"run":{"runId":"sample"},"phase":"publishing"}}' ;;
        *'"name":"count"'*) result='{"runId":"sample","nextSeq":1,"progress":{"run":{"runId":"sample"},"count":3}}' ;;
        *) result='{"runId":"sample"}' ;;
      esac ;;
    *) result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done"#;
        let library: Library = serde_json::from_value(json!({
            "plugins":[{
                "id":"example.docs","name":"Docs","description":"","version":"1",
                "dir":root.join("plugin"),"scope":{"kind":"all"},"on":true,
                "declarations":{
                    "tools":{"docs":{
                        "build":{"category":"execute"},"write":{"category":"execute","uiOnly":true,"userAction":true,"notifyChanges":true},
                        "phase":{"category":"read"},"count":{"category":"read"}
                    }},
                    "jobs":[{
                        "id":"publish","title":"Build docs","version":1,"schedule":false,
                        "provider":{"kind":"mcp","server":"docs","execute":"build"},
                        "input":{"type":"object","additionalProperties":false,
                            "properties":{"mode":{"type":"string","enum":["preview"]}},"required":["mode"]}
                    }]
                }
            }],
            "mcp":[{"name":"docs","owner":"example.docs","transport":"stdio",
                "argv":["/bin/sh","-c",rpc,"fixture",tools.to_string(),log],
                "allowed":["build","write","phase","count"],"on":true,"ask_writes":true}]
        })).unwrap();
        std::fs::write(
            root.join("library.json"),
            serde_json::to_vec(&library).unwrap(),
        )
        .unwrap();
        let provider = providers_at(root.clone(), &project, None).pop().unwrap();
        let backend = &provider.backend;
        let input = json!({"mode":"preview"});
        assert!(backend.call("build", input.clone()).is_err());
        assert!(!log.exists());
        let grant = extensions::mcp_rules::Rule::fixture_category(
            &project,
            &library,
            &library.mcp[0],
            tools.as_array().unwrap(),
        );
        grant.store(&root).unwrap();
        assert!(backend.call("write", input.clone()).is_err());
        assert!(backend.call("build", json!({"mode":"publish"})).is_err());
        assert!(
            backend
                .call("build", json!({"mode":"preview","extra":1}))
                .is_err()
        );
        assert!(!log.exists());
        let before = backend.revision(false);
        assert_eq!(
            backend.call("build", input.clone()).unwrap()["runId"],
            "sample"
        );
        assert_ne!(backend.revision(false), before);
        assert!(backend.progress("write", "phase", "sample").is_err());
        assert!(backend.progress("build", "write", "sample").is_err());
        assert_eq!(
            backend
                .progress("build", "phase", "sample")
                .unwrap()
                .unwrap()["phase"],
            "publishing"
        );
        assert_eq!(
            backend
                .progress("build", "count", "sample")
                .unwrap()
                .unwrap()["count"],
            3
        );
        grant.revoke(&root).unwrap();
        assert!(backend.call("build", input).is_err());
        Library::update(&root, |l| {
            l.mcp[0].blocked.insert("phase".into());
            Ok(())
        })
        .unwrap();
        assert!(backend.progress("build", "phase", "sample").is_err());
        let calls = std::fs::read_to_string(log).unwrap();
        assert_eq!(calls.lines().count(), 3);
        assert!(!calls.contains("dolina/userGesture"));

        // A declaration alone, a mismatched linked plugin and an incompatible
        // version of the linked plugin must all fail closed.
        let plugin = &library.plugins[0];
        let mut surface = Contribution {
            plugin: "another.docs",
            server: "docs",
            page: "preview",
            title: "Preview",
            user_actions: &["write", "undeclared"],
            progress: Some(("build", "count")),
            accepts: |_| true,
            review: None,
            mount: |_, _, _| unreachable!(),
            card: None,
            card_policy: None,
            indicator: None,
            settings: None,
        };
        let bind = |s: &Contribution| Binding::bind(plugin, "docs", Some(s)).unwrap();
        assert!(bind(&surface).linked_buttons.is_empty());
        surface.plugin = "example.docs";
        surface.accepts = |_| false;
        assert!(bind(&surface).linked_buttons.is_empty());
        surface.accepts = |d| d["tools"]["write"]["userAction"] == true;
        let paired = Backend {
            mount: None,
            root,
            project,
            plugin: plugin.id.clone(),
            snapshot: plugin.dir.clone(),
            binding: bind(&surface),
        };
        assert_eq!(
            paired.binding.progress,
            Some(("build".into(), "count".into()))
        );
        assert!(paired.call("undeclared", json!({})).is_err());
        let before = paired.revision(false);
        assert_eq!(paired.call("write", json!({})).unwrap()["runId"], "sample");
        assert_ne!(paired.revision(false), before);
        let calls = std::fs::read_to_string(paired.root.join("operations")).unwrap();
        assert_eq!(calls.lines().count(), 4);
        assert!(
            calls
                .lines()
                .last()
                .unwrap()
                .contains("dolina/userGesture")
        );
    }

    #[test]
    fn missing_desktop_companion_cannot_use_a_linked_page_or_its_tools() {
        let root = tempfile::tempdir().unwrap();
        let (backend, mut library) = fixture(root.path());
        let plugin = &mut library.plugins[0];
        plugin.desktop = Some("0".repeat(64));
        assert!(Binding::service(plugin, "local").is_none());
        assert!(backend.authorize(&library).is_err());
    }

    #[test]
    fn mounted_provider_rechecks_installation_and_project_before_access() {
        let root = tempfile::tempdir().unwrap();
        let (backend, library) = fixture(root.path());
        assert!(backend.authorize(&library).is_ok());
        let mut changed = library.clone();
        changed.plugins[0].dir = root.path().join("upgrade");
        assert!(backend.authorize(&changed).is_err());
        let mut changed = library.clone();
        changed.plugins[0]
            .declarations
            .test_reports
            .as_mut()
            .unwrap()
            .status = None;
        assert!(backend.authorize(&changed).is_err());
        let mut changed = library.clone();
        changed.plugins[0].scope = extensions::PluginScope::Project {
            root: root.path().join("other"),
        };
        assert!(backend.authorize(&changed).is_err());
        let mut changed = library.clone();
        changed.mcp[0].scope = extensions::Scope::Project {
            root: root.path().join("other"),
        };
        assert!(backend.authorize(&changed).is_err());
        let mut changed = library.clone();
        changed.mcp[0].options.manual = true;
        assert!(backend.authorize(&changed).is_err());
        let mut changed = library;
        changed.mcp[0].owner = None;
        assert!(backend.authorize(&changed).is_err());
    }

    #[test]
    fn page_and_progress_reads_respect_live_tool_permissions() {
        let root = tempfile::tempdir().unwrap();
        let (backend, mut library) = fixture(root.path());
        let plugin = &library.plugins[0];
        let server = &mut library.mcp[0];
        for name in ["fetch", "history", "poll"] {
            assert!(backend.check_read(plugin, server, name).is_ok());
        }
        for name in ["begin", "write", "mixed", "unknown"] {
            assert!(backend.check_read(plugin, server, name).is_err());
        }
        server.allowed = Some(vec!["poll".into()]);
        server.blocked.insert("poll".into());
        std::fs::write(
            root.path().join("library.json"),
            serde_json::to_vec(&library).unwrap(),
        )
        .unwrap();
        assert!(backend.active());
        assert!(backend.read("fetch", &json!({})).is_err());
        assert!(backend.call("write", json!({})).is_err());
        assert!(backend.progress("another", "poll", "r").is_err());
        assert!(backend.progress("begin", "poll", "r").is_err());
        library.plugins[0].on = false;
        std::fs::write(
            root.path().join("library.json"),
            serde_json::to_vec(&library).unwrap(),
        )
        .unwrap();
        assert!(!backend.active());
    }
}
