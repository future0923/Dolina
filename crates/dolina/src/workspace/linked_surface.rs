//! Trusted GPUI views bound to services installed in the user's plugin library.
//! The desktop module supplies callbacks only. It never creates a second plugin
//! installation, grants access, or selects a project on the plugin's behalf.
use super::*;
use crate::{
    attachments::{Attachment, PluginReference},
    extensions,
};
use dolina_gpui::surface::{
    CallState, CardDisplay, Contribution, File, Mount, Navigation, Provider, Service, ToolCall,
};
use serde_json::{Value, json};
use std::{cell::RefCell, sync::OnceLock};

static CONTRIBUTIONS: OnceLock<Vec<&'static Contribution>> = OnceLock::new();

pub(crate) fn install_surfaces(items: &'static [Contribution]) {
    if items.is_empty() {
        return;
    }
    let mut services = BTreeSet::new();
    let mut pages = BTreeSet::new();
    let valid = items
        .iter()
        .filter(|item| {
            let key = (item.plugin, item.server);
            let page = (item.plugin, item.page);
            if !(extensions::valid_id(item.plugin)
                || crate::plugins::manifest::namespace_id(item.plugin))
                || extensions::validate_server_name(item.server).is_err()
                || !extensions::valid_id(item.page)
                || item.title.trim().is_empty()
                || item
                    .user_actions
                    .iter()
                    .any(|name| !extensions::valid_id(name))
                || item.progress.is_some_and(|(start, read)| {
                    start == read || !extensions::valid_id(start) || !extensions::valid_id(read)
                })
                || services.contains(&key)
                || pages.contains(&page)
            {
                eprintln!("忽略无效或重复的插件页面 {} / {}", item.plugin, item.page);
                return false;
            }
            services.insert(key);
            pages.insert(page);
            true
        })
        .collect();
    assert!(
        CONTRIBUTIONS.set(valid).is_ok(),
        "service UI registry already installed"
    );
}

fn contribution(provider: &Provider) -> Option<&'static Contribution> {
    registered(&provider.plugin, &provider.snapshot, &provider.server)
}

// A package owns the entire set of pages for its installation. Never mix in an
// older built-in callback for a page that an upgraded package removed.
fn matching_surfaces<'a>(
    plugin: &'a str,
    installed: Option<&'static [Contribution]>,
    builtins: &'a [&'static Contribution],
) -> impl Iterator<Item = &'static Contribution> + 'a {
    let fallback = if installed.is_some() {
        &[][..]
    } else {
        builtins
    };
    installed
        .unwrap_or_default()
        .iter()
        .chain(fallback.iter().copied())
        .filter(move |item| item.plugin == plugin)
}

fn surfaces<'a>(
    plugin: &'a str,
    snapshot: &Path,
) -> impl Iterator<Item = &'static Contribution> + 'a {
    matching_surfaces(
        plugin,
        crate::plugins::desktop::get(plugin, snapshot).map(|exports| exports.surfaces),
        CONTRIBUTIONS.get().map_or(&[], Vec::as_slice),
    )
}

pub(super) fn registered(
    plugin: &str,
    snapshot: &Path,
    server: &str,
) -> Option<&'static Contribution> {
    surfaces(plugin, snapshot).find(|item| item.server == server)
}

#[derive(Default)]
struct Cache {
    root: PathBuf,
    revision: u64,
    projects: HashMap<PathBuf, Rc<Vec<Provider>>>,
}

// Sidebar, timeline and status can be rendered repeatedly during an animation.
// Only cache the lookup. The provider checks live permissions on every call.
fn providers(project: &Path) -> Rc<Vec<Provider>> {
    if CONTRIBUTIONS.get().is_none_or(Vec::is_empty) && !crate::plugins::desktop::has_surfaces() {
        return Rc::default();
    }
    thread_local! { static CACHE: RefCell<Cache> = RefCell::default(); }
    CACHE.with_borrow_mut(|cache| {
        let revision = extensions::library_change();
        let root = extensions::root();
        if cache.revision != revision || cache.root != root || cache.projects.len() >= 32 {
            *cache = Cache {
                revision,
                root,
                ..Cache::default()
            };
        }
        cache
            .projects
            .entry(project.to_owned())
            .or_insert_with(|| {
                Rc::new(
                    backend::providers(project)
                        .into_iter()
                        .filter(|p| contribution(p).is_some_and(|s| (s.accepts)(&p.declaration)))
                        .collect(),
                )
            })
            .clone()
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Target {
    pub plugin: &'static str,
    pub server: &'static str,
    pub name: String,
    pub icon: IconName,
    pub view: View,
    pub project: PathBuf,
    pub snapshot: PathBuf,
    declaration: Value,
}

impl Target {
    fn matches(&self, provider: &Provider) -> bool {
        self.plugin == provider.plugin
            && self.server == provider.server
            && self.project == provider.project
            && self.snapshot == provider.snapshot
            && self.declaration == provider.declaration
    }

    pub(super) fn active(&self) -> bool {
        providers(&self.project).iter().any(|p| self.matches(p))
    }

    pub(super) fn mount(
        &self,
        workspace: &Workspace,
        host: dolina_gpui::Host,
        route: Value,
        width: Rc<Cell<f32>>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<gpui_kit::AnyView> {
        let provider = backend::scoped_providers(&self.project, Some(host.lifetime.clone()))
            .into_iter()
            .find(|p| self.matches(p))?;
        let surface = contribution(&provider).filter(|s| (s.accepts)(&provider.declaration))?;
        let projects = workspace
            .project_choices()
            .into_iter()
            .map(|(name, path)| (path, name))
            .collect();
        let mount = Mount {
            host,
            service: Service { provider, navigate },
            route,
            focus: workspace.plugin_surface.focus.clone(),
            projects,
            width,
        };
        Some((surface.mount)(mount, window, cx))
    }
}

pub(super) fn available(project: Option<&Path>) -> Vec<Target> {
    let Some(project) = project else {
        return Vec::new();
    };
    providers(project)
        .iter()
        .filter_map(|provider| {
            let item = contribution(provider)?;
            Some(Target {
                plugin: item.plugin,
                server: item.server,
                name: provider.name.clone(),
                icon: provider.icon,
                view: View {
                    id: item.page.into(),
                    title: item.title.into(),
                    surface: dolina_plugin_api::ui::Surface::SidebarPage,
                    task_source: None,
                    task_mcp: None,
                    task_connection: None,
                    task: None,
                },
                project: provider.project.clone(),
                snapshot: provider.snapshot.clone(),
                declaration: provider.declaration.clone(),
            })
        })
        .collect()
}

pub(crate) fn card_display<'a>(
    project: &Path,
    server: &str,
    call: ToolCall<'a>,
    previous: &mut dyn Iterator<Item = ToolCall<'a>>,
    following: &mut dyn Iterator<Item = ToolCall<'a>>,
) -> CardDisplay {
    if call.state == CallState::Failed {
        return CardDisplay::Default;
    }
    let providers = providers(project);
    let Some(provider) = providers
        .iter()
        .find(|p| extensions::same_server(&p.server, server))
    else {
        return CardDisplay::Default;
    };
    let Some(surface) = contribution(provider).filter(|s| s.card.is_some()) else {
        return CardDisplay::Default;
    };
    surface.card_policy.map_or(CardDisplay::Append, |policy| {
        policy(provider, call, previous, following)
    })
}

pub(crate) fn conversation_card(
    key: String,
    project: &Path,
    server: &str,
    method: &str,
    output: &str,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    let providers = providers(project);
    let provider = providers
        .iter()
        .find(|p| extensions::same_server(&p.server, server))?;
    let card = contribution(provider)?.card?;
    card(
        Service {
            provider: provider.clone(),
            navigate,
        },
        key,
        method,
        output,
        window,
        cx,
    )
}

pub(crate) struct PageReview {
    pub title: &'static str,
    pub summary: String,
    pub details: Vec<String>,
}

/// Only consult the already-active registry. Inspecting an installation draft
/// must never load a candidate library to obtain its review text.
pub(crate) fn page_reviews(plugin: &extensions::Plugin) -> Vec<PageReview> {
    surfaces(&plugin.id, &plugin.dir)
        .filter_map(|surface| {
            let declaration = backend::declaration(plugin, surface.server)?;
            if !(surface.accepts)(&declaration) {
                return None;
            }
            let review = surface.review.and_then(|describe| describe(&declaration));
            Some(PageReview {
                title: surface.title,
                summary: review
                    .as_ref()
                    .map(|r| r.summary.clone())
                    .unwrap_or_else(|| format!("使用插件服务 {}", surface.server)),
                details: review.map(|r| r.details).unwrap_or_else(|| {
                    vec![format!("侧栏页面 · {} · {}", surface.title, surface.server)]
                }),
            })
        })
        .collect()
}

pub(crate) fn settings_panels(
    plugin: &extensions::Plugin,
    project: &Path,
    window: &mut Window,
    cx: &mut App,
) -> Vec<AnyElement> {
    providers(project)
        .iter()
        .filter(|p| p.plugin == plugin.id && p.snapshot == plugin.dir)
        .filter_map(|provider| {
            let draw = contribution(provider)?.settings?;
            draw(
                Service {
                    provider: provider.clone(),
                    navigate,
                },
                window,
                cx,
            )
        })
        .collect()
}

pub(crate) fn status_indicator(
    project: &Path,
    compact: bool,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    h_flex()
        .gap(px(4.))
        .children(providers(project).iter().filter_map(|provider| {
            let draw = contribution(provider)?.indicator?;
            Some(draw(
                Service {
                    provider: provider.clone(),
                    navigate,
                },
                compact,
                window,
                cx,
            ))
        }))
        .into_any_element()
}

fn source_session(provider: &Provider, id: agent_core::ConversationId) -> Option<SessionSummary> {
    provider.backend.conversation(id)?;
    let record = store::conversation_store().load(id).ok()?;
    (extensions::canonical(&record.project) == extensions::canonical(&provider.project))
        .then(|| SessionSummary::from_record(record))
}

fn attachments(provider: &Provider, files: Vec<File>) -> Result<Vec<Attachment>, String> {
    files
        .into_iter()
        .map(|file| match file {
            File::Image(image, name) => Attachment::plugin_image(image, name),
            File::Reference { resource, text } => {
                let link: PluginReference =
                    serde_json::from_value(resource).map_err(extensions::err)?;
                let link = link.bind(&provider.plugin, &provider.server, &provider.project)?;
                Ok(Attachment::plugin_reference(
                    provider.name.clone(),
                    link,
                    text,
                ))
            }
        })
        .collect()
}

fn navigate(provider: &Provider, action: Navigation, window: &mut Window, cx: &mut App) {
    let provider = provider.clone();
    Workspace::with_global(window, cx, move |ws, window, cx| {
        if !provider.backend.active()
            || contribution(&provider).is_none()
            || !ws.project_dirs().contains(&provider.project)
        {
            window.push_notification("插件页面已关闭或不可用", cx);
            return;
        }
        match action {
            Navigation::Gallery { images, index, origin } => {
                crate::attachments::preview_images(images, index, origin, window, cx);
            }
            Navigation::Page { project, route } => {
                ws.open_linked_page(
                    &provider.plugin,
                    Some(&provider.server),
                    &project,
                    route,
                    window,
                    cx,
                );
            }
            Navigation::Settings => {
                ws.plugin_pages_expanded.insert(format!("details:{}", provider.plugin));
                ws.show_settings(SettingsTab::Plugins, window, cx);
            }
            Navigation::Conversation(id) => {
                if let Some(origin) = source_session(&provider, id) {
                    ws.open_stored(&origin, window, cx);
                } else {
                    window.push_notification("来源对话已不可用", cx);
                }
            }
            Navigation::Draft {
                source,
                text,
                files,
            } => {
                let files = match attachments(&provider, files) {
                    Ok(files) => files,
                    Err(error) => {
                        window.push_notification(format!("无法添加引用：{error}"), cx);
                        return;
                    }
                };
                if let Some(origin) = source.and_then(|id| source_session(&provider, id)) {
                    let Some(session) = ws.stored_session(&origin, window, cx) else {
                        return;
                    };
                    ws.open_session(session, window, cx);
                } else {
                    ws.new_chat(Some(provider.project), window, cx);
                }
                if let Some(pane) = ws.panes.get(ws.focused) {
                    pane.update(cx, |pane, cx| {
                        for file in files {
                            pane.attach_to_draft(file, cx);
                        }
                        // A page can reference only its own session command. Keep normal drafts as text.
                        if let Some(alias) = text.trim().strip_prefix('/')
                            && let Some((task, _, _)) = extensions::plugin_task::reference(&provider.plugin, alias)
                            && task.spec.server == provider.server
                        {
                            pane.insert_plugin_command(alias, &provider.plugin, window, cx);
                        } else {
                            pane.restore_draft(&text, window, cx);
                        }
                    });
                }
            }
        }
    });
}

impl Workspace {
    fn open_linked_page(
        &mut self,
        plugin: &str,
        server: Option<&str>,
        project: &Path,
        route: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut targets = available(Some(project))
            .into_iter()
            .filter(|t| t.plugin == plugin && server.is_none_or(|s| s == t.server));
        let Some(target) = targets.next().filter(|_| {
            targets.next().is_none() && self.project_dirs().iter().any(|dir| dir == project)
        }) else {
            window.push_notification("插件页面不可用", cx);
            return;
        };
        self.leave_pages();
        self.sidebar_peek = false;
        self.close_project_card(cx);
        self.project_menu_open = None;
        self.enter_plugin_route(
            Entry::Linked(target),
            Some(project.into()),
            false,
            route,
            window,
            cx,
        );
    }

    pub(crate) fn open_job_report(
        &mut self,
        binding: &extensions::jobs::Binding,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let server = match &binding.job.provider {
            dolina_plugin_api::jobs::Provider::Mcp { server, .. } => Some(server.as_str()),
            dolina_plugin_api::jobs::Provider::Worker => None,
        };
        self.open_linked_page(
            &binding.plugin,
            server,
            &binding.project,
            json!({"run":id}),
            window,
            cx,
        );
    }

    pub(crate) fn open_plugin_reference(
        &mut self,
        mut link: PluginReference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.plugin_project(cx).as_ref() != Some(&link.project) {
            window.push_notification("此项目的引用不可用", cx);
            return;
        }
        let server = link.server.take();
        self.open_linked_page(
            &link.plugin,
            server.as_deref(),
            &link.project,
            json!(link),
            window,
            cx,
        );
    }
}

#[cfg(test)]
#[test]
fn installed_surfaces_replace_a_plugins_entire_builtin_set() {
    const PAGE: Contribution = Contribution {
        plugin: "example.reader",
        server: "legacy",
        page: "list",
        title: "Reader",
        user_actions: &[],
        progress: None,
        accepts: |_| true,
        mount: |_, _, _| panic!("discovery must not mount a page"),
        card: None,
        card_policy: None,
        review: None,
        indicator: None,
        settings: None,
    };
    static BUILTIN: &[&Contribution] = &[&PAGE];
    static INSTALLED: &[Contribution] = &[Contribution {
        server: "current",
        ..PAGE
    }];

    let servers = |plugin: &str, installed| {
        matching_surfaces(plugin, installed, BUILTIN)
            .map(|page| page.server)
            .collect::<Vec<_>>()
    };
    assert_eq!(servers(PAGE.plugin, None), ["legacy"]);
    assert_eq!(servers(PAGE.plugin, Some(INSTALLED)), ["current"]);
    assert!(servers(PAGE.plugin, Some(&[])).is_empty());
    assert!(servers("other.reader", Some(INSTALLED)).is_empty());
}

#[cfg(all(test, feature = "ui-test"))]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, VisualTestContext, test::TestWindowExt as _};
    use dolina_gpui::menu::{Entry as MenuItem, Line};

    struct Reader(Mount);
    impl Render for Reader {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let narrow = self.0.width.get() < 650.;
            v_flex()
                .w_full()
                .child(
                    div()
                        .id(if narrow {
                            "reader-small"
                        } else {
                            "reader-wide"
                        })
                        .test_support()
                        .child("Reader"),
                )
                .when(self.0.route["document"] == 2, |el| {
                    el.child(div().id("reader-second").test_support().child("Second"))
                })
                .child(
                    div()
                        .id("reader-menu")
                        .test_support()
                        .child("Open")
                        .on_click(cx.listener(|this, _, w, cx| {
                            let choice = MenuItem::<Reader>::new(
                                "Second",
                                IconName::FileText,
                                |reader, w, cx| {
                                    let provider = &reader.0.service.provider;
                                    (reader.0.service.navigate)(
                                        provider,
                                        Navigation::Page {
                                            project: provider.project.clone(),
                                            route: json!({"document":2}),
                                        },
                                        w,
                                        cx,
                                    );
                                },
                            );
                            this.0.host.menu.open(
                                vec![Line::Item(choice)],
                                "Documents",
                                None,
                                MenuPlace::Pointer(w.mouse_position()),
                                w,
                                cx,
                            );
                        })),
                )
        }
    }

    // The fixture has only an ordinary read tool. It must not depend on a
    // report declaration, a running service or any real model.
    static READER: &[Contribution] = &[Contribution {
        plugin: "example.reader",
        server: "documents",
        page: "list",
        title: "Documents",
        user_actions: &[],
        progress: None,
        accepts: |d| d["tools"]["current"]["category"] == "read",
        mount: |mount, _, cx| cx.new(|_| Reader(mount)).into(),
        card: None,
        card_policy: None,
        review: None,
        indicator: None,
        settings: None,
    }];

    #[gpui_kit::test]
    #[ignore = "requires a fresh pg-linked-* DOLINA_DATA_DIR; offline"]
    fn linked_service_mount_menu_routes_and_revocation(cx: &mut TestAppContext) {
        let root = extensions::root();
        assert!(
            root.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("pg-linked-")
        );
        assert!(!root.join("library.json").exists());
        let project = tempfile::tempdir().unwrap();
        let main = project.path().canonicalize().unwrap();
        extensions::Library::update(&root, |library| {
            library.plugins.push(
                serde_json::from_value(json!({
                    "id":"example.reader","name":"Reader","description":"","version":"1",
                    "dir":root.join("reader"),"scope":{"kind":"project","root":main},"on":true,
                    "declarations":{"tools":{"documents":{"current":{"category":"read"}}}}
                }))
                .unwrap(),
            );
            library.mcp.push(
                serde_json::from_value(json!({
                    "name":"documents","owner":"example.reader","transport":"stdio",
                    "argv":["unused"],"on":true
                }))
                .unwrap(),
            );
            Ok(())
        })
        .unwrap();
        install_surfaces(READER);
        assert!(available(Some(&root)).is_empty());
        assert_eq!(available(Some(&main)).len(), 1);
        let fixture = Project::new(main.clone());
        let (handle, workspace) = cx.update(|cx| {
            gpui_kit::init(cx);
            theme::apply_test(cx);
            cx.bind_keys(key_bindings());
            cx.set_global(AgentHost::fixture());
            gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| Workspace::new_with(window, cx, Some(main), Some(vec![fixture])))
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(gpui_kit::size(px(1440.), px(900.)));
        visual.run_until_parked();
        let sidebar = "plugin-sidebar:example.reader:list";
        let lifetime = visual.update(|w, cx| {
            w.render_frame(cx);
            w.click(sidebar, cx);
            w.render_frame(cx);
            assert!(w.find("reader-wide").visible());
            let Status::Native(_, _, scope) = &workspace
                .read(cx)
                .plugin_surface
                .open
                .as_ref()
                .unwrap()
                .status
            else {
                panic!()
            };
            let lifetime = scope.lifetime();
            w.click("reader-menu", cx);
            lifetime
        });
        visual.run_until_parked();
        visual.update(|w, cx| {
            w.render_frame(cx);
            assert!(workspace.read(cx).session_menu.is_some());
            assert!(w.find(("session-menu-item", 0usize)).visible());
            w.press("enter", cx);
            w.render_frame(cx);
            assert!(w.try_find("reader-second").is_none());
            assert!(lifetime.is_current());
            w.press("down", cx);
            w.press("enter", cx);
        });
        visual.run_until_parked();
        visual.update(|w, cx| {
            w.render_frame(cx);
            assert!(w.find("reader-second").visible());
            assert!(!lifetime.is_current());
        });
        visual.simulate_resize(gpui_kit::size(px(720.), px(560.)));
        visual.update(|w, cx| {
            w.render_frame(cx);
            assert!(w.find("reader-small").visible());
            assert!(w.find("reader-second").visible());
            let Status::Native(_, _, scope) = &workspace
                .read(cx)
                .plugin_surface
                .open
                .as_ref()
                .unwrap()
                .status
            else {
                panic!()
            };
            let lifetime = scope.lifetime();
            extensions::Library::update(&root, |library| {
                library.plugins[0].on = false;
                Ok(())
            })
            .unwrap();
            workspace.update(cx, |_, cx| cx.notify());
            w.render_frame(cx);
            assert!(w.try_find(sidebar).is_none());
            assert!(w.try_find("reader-second").is_none());
            assert!(!lifetime.is_current());
        });
    }
}
