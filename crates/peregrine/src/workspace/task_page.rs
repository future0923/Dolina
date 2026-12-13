use gpui_kit::{KeyDownEvent, Styled, component::input::{Input, InputEvent, InputState}};
use peregrine_gpui::task as ui;
use peregrine_plugin_api::tasks::{Kind, Task as Issue};

use super::*;
use crate::{attachments::Attachment, task_sources::{self as tasks, Cache, Config, Link, Lookup, LookupResults}};

type Key = (Kind, String);

fn needs_login(error: &str, provider: &str) -> bool {
    error == tasks::login_failed(provider) || matches!(error, "连接凭据不可用" | "请输入连接凭据")
}

fn key(issue: &Issue) -> Key { (issue.kind, issue.id.clone()) }

fn entry<'a>(issue: &'a Issue, page: &'a Page, cx: &App) -> ui::Entry<'a> {
    let kind = match &issue.kind {
        Kind::Bug => "bug", Kind::Task => "task", Kind::Story => "story", Kind::Custom(id) => id.as_str(),
    };
    ui::Entry {
        mono: theme::mono(cx), id: &issue.id, kind, kind_label: tasks::kind_label(page.spec.as_ref(), issue.kind),
        title: &issue.title, status: &issue.status, severity: &issue.severity, updated: &issue.updated,
        outside_inbox: page.lookup.is_some() && page.cache.as_ref().is_some_and(|cache|
            !cache.tasks.iter().any(|other| other.kind == issue.kind && other.id == issue.id)),
    }
}

struct Form {
    url: Entity<InputState>,
    account: Entity<InputState>,
    product: Entity<InputState>,
    execution: Entity<InputState>,
    secret: Entity<InputState>,
    token: bool,
    allow_write: bool,
    write_id: Entity<InputState>,
    extra: Vec<(String,Entity<InputState>)>,
    _submit: Subscription,
    _url_change: Subscription,
}

impl Form {
    fn new(target: &pages::Target, config: Option<Config>, expired: bool, window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let view = &target.view;
        let layout = tasks::native::layout(target);
        let saved = config.is_some() && !expired;
        let config = config.unwrap_or_default();
        let placeholder = |id: &str, fallback: &str| {
            let text = view.task.as_ref().and_then(|s| s.field(id))
                .map(|f| f.placeholder.as_str()).filter(|s| !s.is_empty()).unwrap_or(fallback).to_owned();
            if let Some(layout) = layout { layout.field_placeholder(id, text) } else { text }
        };
        let mut input = |value: String, placeholder: String, masked| cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder(placeholder).masked(masked);
            input.set_value(value, window, cx);
            input
        });
        let url = input(config.url, placeholder("url","https://example.com/"), false);
        let secret = input(String::new(), if saved { "已保存，不改就留空".into() } else { placeholder("secret","请输入密码") }, true);
        let account = input(config.account, placeholder("account",&format!("{}登录账号", view.title)), false);
        let product = input(config.product, "产品 ID".into(), false);
        let execution = input(config.execution, "执行 ID（可选，用于读取任务）".into(), false);
        let write_id = input(config.write_id, placeholder(if view.task.as_ref().is_some_and(|s|s.field("writeId").is_some()) {"writeId"}else{"writeBug"},view.task.as_ref().and_then(|s| s.field("writeId").or_else(||s.field("writeBug"))).map_or("允许写回的 Bug 编号",|f| &f.label)), false);
        let extra=view.task.as_ref().into_iter().flat_map(|s|s.extra()).map(|f|
            (f.id.clone(),input(config.fields.get(&f.id).cloned().unwrap_or_default(), f.placeholder.clone(),false))).collect();
        let submit = cx.subscribe_in(&secret, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { secondary: false, shift: false }) {
                this.connect_tasks(true, window, cx);
            }
        });
        let url_change = cx.subscribe_in(&url, window, |_, _, event, _, cx| {
            if matches!(event, InputEvent::Change) { cx.notify(); }
        });
        Self {
            url, account, product, execution, secret,
            token: config.token,
            allow_write: config.allow_write,
            write_id,
            extra, _submit: submit,
            _url_change: url_change,
        }
    }
}

pub(super) struct Page {
    spec: Option<peregrine_plugin_api::task_spec::Spec>,
    connection: Option<Form>,
    cache: Option<Cache>,
    filter: Option<Kind>,
    selected: Option<Key>,
    detail: Option<Issue>,
    images: Vec<Option<Attachment>>,
    images_pending: bool,
    detail_pending: bool,
    request_id: u64,
    detail_error: bool,
    showing_detail: bool,
    syncing: bool,
    connected_at: Option<u64>,
    offline: Option<String>,
    feedback: Option<(String, bool)>,
    detail_focus: FocusHandle,
    settings_focus: FocusHandle,
    hovered: Option<Key>,
    rows: HashMap<Key, FocusHandle>,
    search: Option<Entity<InputState>>,
    query: String,
    lookup: Option<Result<LookupResults, String>>,
    lookup_id: u64,
    _search: Option<Subscription>,
}

impl Page {
    pub(super) fn new(target: &pages::Target, project: Option<&Path>, window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let project = project.or_else(|| tasks::shared(&target.view).then_some(Path::new("")));
        let config = project.and_then(|project| tasks::config(target, project));
        // Do not show a previous login's data before the first online check.
        let connection = (project.is_some() && config.is_none()).then(|| Form::new(target, None, false, window, cx));
        let search = tasks::shared(&target.view).then(|| cx.new(|cx| InputState::new(window, cx)
            .placeholder(format!("搜索我的待办，或输入编号直达：{}",tasks::examples(target.view.task.as_ref(),2)))));
        let subscription = search.as_ref().map(|input| cx.subscribe_in(input, window, |this, input, event, window, cx| {
            if !this.plugin_surface.open.as_ref().and_then(|open| open.tasks.as_ref()).and_then(|page| page.search.as_ref())
                .is_some_and(|search| search == input) { return; }
            match event {
                InputEvent::Change => this.update_task_search(input.read(cx).value().to_string(), false, window, cx),
                InputEvent::PressEnter { secondary: false, shift: false } => this.update_task_search(input.read(cx).value().to_string(), true, window, cx),
                InputEvent::Focus | InputEvent::Blur => cx.notify(),
                _ => {}
            }
        }));
        Self { spec: target.view.task.clone(), connection, cache: None, filter: None, selected: None, detail: None, images: Vec::new(), images_pending: false,
            detail_pending: false, request_id: 0, detail_error: false,
            showing_detail: false, syncing: false, connected_at: None, offline: None, feedback: None,
            detail_focus: cx.focus_handle(), settings_focus: cx.focus_handle(), hovered: None, rows: HashMap::new(), search, query: String::new(), lookup: None, lookup_id: 0, _search: subscription }
    }

    fn issues(&self) -> impl Iterator<Item = &Issue> {
        let numbered = Lookup::parse_for(&self.query,self.spec.as_ref()).is_some();
        let title = self.query.trim().to_lowercase();
        let issues = if numbered {
            self.lookup.as_ref().and_then(|result| result.as_ref().ok()).map(|result| &result.tasks)
        } else { self.cache.as_ref().map(|cache| &cache.tasks) };
        issues.into_iter().flatten().filter(move |issue| numbered ||
            self.filter.is_none_or(|kind| issue.kind == kind) && issue.title.to_lowercase().contains(&title))
    }

    fn reject(&mut self, error: String) {
        self.offline = Some(error);
        self.cache = None;
        self.rows.clear();
        self.lookup_id += 1;
        self.lookup = None;
        self.clear_detail();
    }

    fn clear_detail(&mut self) {
        self.hovered = None;
        self.request_id += 1;
        self.selected = None;
        self.detail = None;
        self.detail_pending = false;
        self.images_pending = false;
        self.detail_error = false;
        self.showing_detail = false;
        self.images.clear();
    }
}

impl Workspace {
    fn task_target(&self) -> Option<(u64, pages::Target, PathBuf)> {
        let page = self.plugin_surface.open.as_ref()?;
        page.tasks.as_ref()?;
        let target = page.entry.installed()?;
        let project = page.project.clone().or_else(|| tasks::shared(&target.view).then(PathBuf::new))?;
        Some((page.generation, target.clone(), project))
    }

    fn task_page(&mut self, generation: u64) -> Option<&mut Page> {
        self.plugin_surface.open.as_mut().filter(|page| page.generation == generation)?.tasks.as_mut()
    }

    fn update_task_search(&mut self, query: String, immediate: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((generation, target, project)) = self.task_target() else { return; };
        let Some(page) = self.task_page(generation) else { return; };
        if page.connection.is_some() || page.query == query && page.lookup.as_ref().is_some_and(Result::is_ok) { return; }
        if page.offline.as_deref().is_some_and(|error| needs_login(error, &target.view.title)) { return; }
        let lookup = Lookup::parse_for(&query,page.spec.as_ref());
        page.rows.retain(|id, _| page.cache.as_ref().is_some_and(|cache| cache.tasks.iter().any(|task| &key(task) == id)));
        page.query = query;
        page.lookup = None;
        page.lookup_id += 1;
        let lookup_id = page.lookup_id;
        page.clear_detail();
        cx.notify();
        let Some(lookup) = lookup else {
            let first = page.issues().next().map(key);
            if let Some(first) = first { self.select_task(generation, first, false, window, cx); }
            return;
        };
        let Some(revision) = tasks::config(&target, &project).map(|cfg| cfg.revision) else {
            page.lookup = Some(Err(format!("请先连接{}",target.view.title)));
            return;
        };
        cx.spawn_in(window, async move |workspace, cx| {
            if !immediate { cx.background_executor().timer(Duration::from_millis(300)).await; }
            if !workspace.update(cx, |this, _| this.task_page(generation).is_some_and(|page| page.lookup_id == lookup_id)).unwrap_or(false) { return; }
            let provider = target.view.title.clone();
            let result = cx.background_spawn(async move { tasks::lookup(&target, &project, &revision, &lookup) }).await;
            let _ = workspace.update_in(cx, |this, window, cx| {
                this.recheck_plugin_page(cx);
                let Some(page) = this.task_page(generation).filter(|page| page.lookup_id == lookup_id) else { return; };
                if let Err(error) = &result && needs_login(error, &provider) {
                    page.reject(error.clone());
                    cx.notify();
                    return;
                }
                if let Ok(results) = &result {
                    for issue in &results.tasks { page.rows.entry(key(issue)).or_insert_with(|| cx.focus_handle()); }
                    if let Some(cache) = page.cache.as_mut() && let Some(lookup) = Lookup::parse_for(&page.query, page.spec.as_ref()) {
                        cache.tasks.retain(|item| item.id != lookup.id || !results.unavailable.iter().any(|(kind, _)| *kind == item.kind));
                    }
                }
                page.lookup = Some(result);
                let first = page.issues().next().map(key);
                let open = page.showing_detail;
                if let Some(first) = first { this.select_task(generation, first, open, window, cx); }
                else { page.showing_detail = false; }
                cx.notify();
            });
        }).detach();
    }

    fn clear_task_search(&mut self, generation: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = self.task_page(generation).and_then(|page| page.search.clone()) {
            input.update(cx, |input, cx| { input.set_value("", window, cx); input.focus(window, cx); });
            if self.task_page(generation).is_some_and(|page| !page.query.is_empty()) {
                self.update_task_search(String::new(), false, window, cx);
            }
        }
    }

    pub(super) fn show_attached_task(&mut self, link: &Link, window: &mut Window, cx: &mut Context<Self>) {
        let Some((generation, _, _)) = self.task_target() else { return; };
        let Some(page) = self.task_page(generation) else { return; };
        // A chat attachment is historical content, not a fresh authorization.
        let label = link.task.label();
        if let Some(search) = &page.search { search.update(cx, |input, cx| input.set_value(label.clone(), window, cx)); }
        self.update_task_search(label, true, window, cx);
        if let Some(page) = self.task_page(generation) { page.showing_detail = true; }
    }

    pub(super) fn refresh_task_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((generation, target, project)) = self.task_target() else { return; };
        let Some(page) = self.task_page(generation) else { return; };
        if page.syncing || page.connection.is_some() { return; }
        if page.offline.as_deref().is_some_and(|error| needs_login(error, &target.view.title)) {
            self.edit_task_connection(window, cx);
            return;
        }
        page.syncing = true;
        cx.notify();
        cx.spawn_in(window, async move |workspace, cx| {
            let result = cx.background_spawn(async move { tasks::list(&target, &project) }).await;
            let _ = workspace.update_in(cx, |this, window, cx| this.finish_task_list(generation, result, window, cx));
        }).detach();
    }

    pub(super) fn maybe_refresh_task_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let due = self.plugin_surface.open.as_ref().and_then(|page| page.tasks.as_ref()).is_some_and(|page|
            page.offline.is_none() && page.cache.as_ref().is_some_and(|cache|
                agent_core::now_ms().saturating_sub(cache.synced) >= 300_000));
        if due { self.refresh_task_page(window, cx); }
    }

    fn finish_task_list(&mut self, generation: u64, result: Result<Cache, String>, window: &mut Window, cx: &mut Context<Self>) {
        self.recheck_plugin_page(cx);
        let Some((_, target, project)) = self.task_target() else { return; };
        let Some(page) = self.task_page(generation) else { return; };
        page.syncing = false;
        match result {
            Ok(cache) => {
                let retry = page.offline.take().is_some();
                page.rows.retain(|id, _| cache.tasks.iter().any(|task| &key(task) == id)
                    || page.lookup.as_ref().and_then(|result| result.as_ref().ok()).is_some_and(|results| results.tasks.iter().any(|task| &key(task) == id)));
                for task in &cache.tasks { page.rows.entry(key(task)).or_insert_with(|| cx.focus_handle()); }
                page.cache = Some(cache);
                if Lookup::parse_for(&page.query, page.spec.as_ref()).is_some() {
                    if page.lookup.as_ref().is_some_and(Result::is_err) || retry && page.lookup.is_none() {
                        let query = page.query.clone();
                        self.update_task_search(query, true, window, cx);
                    }
                    cx.notify();
                    return;
                }
                let selected = page.issues().find(|issue| Some(key(issue)) == page.selected)
                    .or_else(|| page.issues().next()).map(key);
                if let Some(selected) = selected {
                    self.select_task(generation, selected, false, window, cx);
                } else {
                    page.clear_detail();
                }
            }
            Err(error) => {
                if error != tasks::network_failure(&target) {
                    page.reject(error);
                    cx.notify();
                    return;
                }
                // A denied or expired connection cannot be converted into an
                // offline grant by retrying while the site is unreachable.
                if page.offline.as_ref().is_some_and(|prior| prior != &error) { cx.notify(); return; }
                page.offline = Some(error);
                if page.cache.is_none() { page.cache = tasks::cache(&target, &project); }
                if Lookup::parse_for(&page.query, page.spec.as_ref()).is_some() { cx.notify(); return; }
                if let Some(cache) = &page.cache {
                    for issue in &cache.tasks {
                        page.rows.entry(key(issue)).or_insert_with(|| cx.focus_handle());
                    }
                }
                let selected = page.selected.clone().or_else(|| page.issues().next().map(key));
                if let Some(selected) = selected { self.select_task(generation, selected, false, window, cx); }
            }
        }
        cx.notify();
    }

    pub(super) fn edit_task_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((generation, target, project)) = self.task_target() else { return; };
        let Some(page) = self.task_page(generation) else { return; };
        if page.syncing || page.connection.is_some() { return; }
        let expired = page.offline.as_deref().is_some_and(|error| needs_login(error, &target.view.title));
        let form = Form::new(&target, tasks::config(&target, &project), expired, window, cx);
        if expired { form.secret.focus_handle(cx).focus(window, cx); }
        else { window.focus(&self.plugin_surface.focus, cx); }
        let Some(page) = self.task_page(generation) else { return; };
        page.connection = Some(form);
        page.feedback = None;
        cx.notify();
    }

    fn connect_tasks(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((generation, target, project)) = self.task_target() else { return; };
        let Some(page) = self.task_page(generation) else { return; };
        if page.syncing { return; }
        let Some(form) = &page.connection else { return; };
        let field = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let config = Config { url: field(&form.url), account: field(&form.account),
            product: field(&form.product), execution: field(&form.execution), token: form.token,
            fields:form.extra.iter().map(|(id,v)|(id.clone(),field(v))).collect(),
            allow_write: form.allow_write, write_id: field(&form.write_id), ..Config::default() };
        let secret = form.secret.read(cx).value().to_string();
        let authenticating = !secret.is_empty();
        if secret.is_empty() && page.offline.as_deref().is_some_and(|error| needs_login(error, &target.view.title)) {
            page.feedback = Some(("登录已失效，请重新输入密码。".into(), false));
            form.secret.focus_handle(cx).focus(window, cx);
            cx.notify();
            return;
        }
        page.syncing = true;
        page.feedback = None;
        cx.notify();
        cx.spawn_in(window, async move |workspace, cx| {
            let result = cx.background_spawn(async move { tasks::connect(&target, &project, config, secret, save) }).await;
            let _ = workspace.update_in(cx, |this, window, cx| {
                this.recheck_plugin_page(cx);
                let Some(page) = this.task_page(generation) else { return; };
                page.syncing = false;
                match result {
                    Ok(cache) if save => {
                        if authenticating { page.connected_at = Some(cache.synced); }
                        page.connection = None;
                        page.lookup_id += 1;
                        page.query.clear();
                        page.lookup = None;
                        page.clear_detail();
                        if let Some(input) = &page.search { input.update(cx, |input, cx| input.set_value("", window, cx)); }
                        window.focus(&this.plugin_surface.focus, cx);
                        this.finish_task_list(generation, Ok(cache), window, cx);
                    }
                    Ok(cache) => page.feedback = Some((format!("连接成功 · {} 条指派给你", cache.tasks.len()), true)),
                    Err(error) => page.feedback = Some((error, false)),
                }
                cx.notify();
            });
        }).detach();
    }

    fn disconnect_task_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((generation, target, project)) = self.task_target() else { return; };
        let Some(config) = tasks::config(&target, &project) else { return; };
        let Some(page) = self.task_page(generation).filter(|page| !page.syncing) else { return; };
        page.syncing = true;
        cx.notify();
        cx.spawn_in(window, async move |workspace, cx| {
            let disconnected = target.clone();
            let result = cx.background_spawn(async move { tasks::disconnect(&disconnected, &project, &config.revision) }).await;
            let _ = workspace.update_in(cx, |this, window, cx| {
                let Some(page) = this.task_page(generation) else { return; };
                page.syncing = false;
                match result {
                    Ok(()) => {
                        page.cache = None;
                        page.connected_at = None;
                        page.offline = None;
                        page.lookup_id += 1;
                        page.lookup = None;
                        page.query.clear();
                        page.rows.clear();
                        page.clear_detail();
                        page.connection = Some(Form::new(&target, None, false, window, cx));
                        page.feedback = None;
                        if let Some(input) = &page.search { input.update(cx, |input, cx| input.set_value("", window, cx)); }
                        window.focus(&this.plugin_surface.focus, cx);
                        window.push_notification(format!("已断开{}连接，草稿和对话里的事项仍可查看",target.view.title), cx);
                    }
                    Err(error) => page.feedback = Some((error, false)),
                }
                cx.notify();
            });
        }).detach();
    }

    fn select_task(&mut self, generation: u64, selected: Key, explicit: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((current, target, project)) = self.task_target() else { return; };
        if current != generation { return; }
        let Some(page) = self.task_page(generation) else { return; };
        let Some(brief) = page.issues().find(|issue| key(issue) == selected).cloned() else { return; };
        let Some(revision) = tasks::config(&target, &project).map(|cfg| cfg.revision) else { return; };
        let from_lookup = Lookup::parse_for(&page.query, page.spec.as_ref()).is_some();
        page.selected = Some(selected.clone());
        page.request_id += 1;
        let request_id = page.request_id;
        page.showing_detail |= explicit;
        page.detail_error = false;
        page.detail = None;
        page.images.clear();
        page.images_pending = false;
        page.detail_pending = true;
        let offline = page.offline.as_ref() == Some(&tasks::network_failure(&target));
        if explicit && narrow_page(self, window) {
            if let Some(page) = self.task_page(generation) { window.focus(&page.detail_focus, cx); }
        }
        cx.notify();
        cx.spawn_in(window, async move |workspace, cx| {
            let result = if from_lookup {
                Ok((Some(brief), false))
            } else {
                let (target, project, revision) = (target.clone(), project.clone(), revision.clone());
                cx.background_spawn(async move {
                    let cached = || tasks::cached_detail(&target, &project, &revision, &brief);
                    if offline { return Ok((cached(), true)); }
                    match tasks::detail(&target, &project, &revision, &brief) {
                        Ok(detail) => Ok((Some(detail), false)),
                        Err(error) if error == tasks::network_failure(&target) => Ok((cached(), true)),
                        Err(error) => Err(error),
                    }
                }).await
            };
            let (issue, loaded_offline) = match result {
                Ok(value) => value,
                Err(error) => {
                    let _ = workspace.update_in(cx, |this, _, cx| {
                        this.recheck_plugin_page(cx);
                        if let Some(page) = this.task_page(generation).filter(|page| page.request_id == request_id) {
                            page.reject(error);
                            cx.notify();
                        }
                    });
                    return;
                }
            };
            let pending = issue.as_ref().is_some_and(|issue| !issue.screenshots.is_empty());
            let accepted = workspace.update_in(cx, |this, _, cx| {
                this.recheck_plugin_page(cx);
                let Some(page) = this.task_page(generation).filter(|page| page.request_id == request_id && page.selected.as_ref() == Some(&selected)) else { return false; };
                page.detail_pending = false;
                page.detail = issue.clone();
                page.images_pending = pending;
                page.detail_error = loaded_offline && (!offline || issue.is_none());
                cx.notify();
                true
            }).unwrap_or(false);
            if !accepted || !pending { return; }
            let Some(issue) = issue else { return; };
            let images = cx.background_spawn(async move { tasks::checked_images(&target, &project, &revision, &issue, loaded_offline) }).await;
            let _ = workspace.update_in(cx, |this, _, cx| {
                this.recheck_plugin_page(cx);
                let Some(page) = this.task_page(generation).filter(|page| page.request_id == request_id) else { return; };
                match images {
                    Ok(images) => { page.images = images; page.images_pending = false; }
                    Err(error) => page.reject(error),
                }
                cx.notify();
            });
        }).detach();
    }

    fn task_draft(&mut self, link: Link, window: &mut Window, cx: &mut Context<Self>) {
        let Some((generation, target, project)) = self.task_target() else { return; };
        if target.plugin != link.plugin || target.view.id != link.source
            || tasks::config(&target, &project).is_none_or(|config| config.revision != link.revision) { return; }
        let Some(page) = self.task_page(generation).filter(|page| !page.images_pending && !page.detail_pending
            && page.detail.as_ref().is_some_and(|issue| key(issue) == key(&link.task))) else { return; };
        let images = page.images.iter().flatten().cloned().collect::<Vec<_>>();
        let count = images.len();
        let missing = count < link.task.screenshots.len();
        let url = tasks::external(&target, &project, &link.revision, &link.task.path);
        let cwd = if project.as_os_str().is_empty() {
            let Some(session) = self.focused_session(cx) else { return; };
            session.read(cx).project().to_owned()
        } else { project };
        let next = cx.new(|cx| self.session_for(cwd, cx));
        next.update(cx, |session, cx| {
            Attachment::merge_task_draft(&mut session.draft_attachments,
                std::iter::once(Attachment::task(link.clone(), url.clone())).chain(images).collect());
            cx.notify();
        });
        self.open_session(next.clone(), window, cx);
        if let Some(pane) = self.panes.get(self.focused) {
            let draft = if let Some(spec) = &target.view.task { spec.item(link.task.kind).map(|k| k.prompt.as_str()).filter(|s| !s.is_empty()).unwrap_or("请先读这条事项，给出处理方案。") } else if link.task.kind == Kind::Bug { "处理这个 Bug：先找原因，改完跑测试。" }
                else { "请先读这条事项，给出处理方案。" };
            pane.update(cx, |pane, cx| pane.restore_draft(draft, window, cx));
        }
        let summary = if count > 0 { format!(" 和 {count} 张截图") } else { String::new() };
        let warning = if missing { "（部分截图不可用）" } else { "" };
        self.notify_session(&next, format!("已附上 {}{summary}{warning}，确认后再发送", link.task.label()), Lucide::Check, window, cx);
    }

    pub(super) fn render_task_page(&self, open: &OpenPage, page: &Page, width: f32, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let target = open.entry.installed().unwrap();
        let shared = tasks::shared(&target.view);
        let provider = target.view.title.as_str();
        let login_failed = page.offline.as_deref().is_some_and(|error| needs_login(error, provider));
        let spec = page.spec.as_ref();
        let type_list = |last: &str| {
            let mut labels = tasks::kinds(spec).into_iter().map(|k| tasks::kind_label(spec,k)).collect::<Vec<_>>();
            let end = labels.pop().unwrap_or_default();
            if labels.is_empty() { end.to_string() } else { format!("{}{last}{end}", labels.join("、")) }
        };
        let generation = open.generation;
        let pad = if width < 600. { 22. } else { 40. };
        let narrow = width - 2. * pad <= 720.;
        let project = open.project.as_ref().map(|project| self.project_title(project));
        let connection_project = open.project.as_deref().or_else(|| shared.then_some(Path::new("")));
        let config = connection_project.and_then(|project| tasks::config(target, project));
        let lookup = Lookup::parse_for(&page.query, page.spec.as_ref());
        let subtitle = match (project.as_deref(), config.as_ref()) {
            (_, Some(config)) if shared => {
                let address = reqwest::Url::parse(&config.url).ok().map(|url| {
                    let host = url.host_str().unwrap_or_default();
                    url.port().map_or_else(|| host.to_owned(), |port| format!("{host}:{port}"))
                }).unwrap_or_else(|| config.url.clone());
                format!("{} · {address}", config.account)
            }
            (_, None) if shared => "还没连接".into(),
            (Some(project), Some(config)) => format!("{project} · 产品 {} · 只读同步，写回前都会问你", config.product),
            (Some(project), None) => format!("{project} · 连接后查看指派给你的事项"),
            _ => "先打开一个项目，再配置任务来源".into(),
        };
        let layout = tasks::native::layout(target);
        let confirm_each = tasks::confirm_each(&target.view);
        let writable = !confirm_each && config.as_ref().is_some_and(|cfg| cfg.allow_write);
        let actions = if connection_project.is_some() && page.connection.is_none() {
            vec![
                task_button("task-refresh", Some(Lucide::RefreshCw), if page.syncing { "正在刷新…" } else { "刷新" }, false, |this, window, cx| this.refresh_task_page(window, cx), cx),
                task_control("task-connection", Some(Lucide::Settings), "连接设置", false, |this, window, cx| this.edit_task_connection(window, cx), cx)
                    .track_focus(&page.settings_focus).into_any_element(),
            ]
        } else { Vec::new() };
        let subtitle = detail(subtitle).into_any_element();
        let header = if let Some(layout) = layout {
            layout.header(ui::Header {
                plugin: &target.name, title: provider, shared, connected: config.is_some(),
                writable,
                offline: page.offline.is_some(), subtitle, actions,
            })
        } else {
            h_flex().min_w_0().flex_wrap().items_start().gap(px(12.))
            .child(v_flex().flex_1().min_w(px(220.)).gap(px(5.))
                .child(detail(if shared { format!("插件「{}」 · {}", target.name, if writable { "确认后写回" } else { "只读" }) } else { format!("任务来源 · 由「{}」插件提供", target.name) }))
                .child(div().text_size(px(22.)).font_weight(FontWeight::SEMIBOLD).child(target.view.title.clone()))
                .child(h_flex().gap(px(6.)).when(shared && config.is_some(), |row| row.child(div().size(px(7.)).rounded_full()
                    .bg(color(if page.offline.is_some() { theme::ORANGE } else { theme::GREEN })))).child(subtitle)))
            .children(actions).into_any_element()
        };
        let body = if connection_project.is_none() {
            panel_message(Lucide::FolderOpen, "先选择项目", "每个 Peregrine 项目可以连接不同的产品。", None)
        } else if let Some(form) = &page.connection {
            self.render_task_connection(form, page, generation, target, config.as_ref(), layout, cx)
        } else if let Some(error) = page.offline.as_ref().filter(|error| **error != tasks::network_failure(target)) {
            let title = if login_failed { "登录已失效" } else { "无法读取事项" };
            panel_message(Lucide::TriangleAlert, title, error, Some(task_button("task-retry", Some(Lucide::RefreshCw),
                if login_failed { "重新登录" } else { "重试" }, false, |this, window, cx| this.refresh_task_page(window, cx), cx)))
        } else {
            let all = page.cache.as_ref().map_or(&[][..], |cache| cache.tasks.as_slice());
            let mut filters = h_flex().gap(px(6.)).flex_wrap()
                .when(shared, |row| row.child(div().mr(px(4.)).text_size(px(13.)).font_weight(FontWeight::SEMIBOLD)
                    .child(lookup.as_ref().map_or_else(|| "我的待办".into(), |query| query.label(spec)))));
            for (index,filter) in std::iter::once(None).chain(tasks::kinds(spec).into_iter().map(Some)).enumerate() {
                let count = all.iter().filter(|task| filter.is_none_or(|kind| task.kind == kind)).count();
                if lookup.is_some() { break; }
                filters = filters.child(filter_button(("task-filter", index),
                    filter.map_or("全部", |kind| tasks::kind_label(spec,kind)).to_owned(), count, page.filter == filter,
                    move |this, window, cx| {
                        let Some(page) = this.task_page(generation) else { return; };
                        page.filter = filter;
                        page.clear_detail();
                        let first = page.issues().next().map(key);
                        if let Some(first) = first { this.select_task(generation, first, false, window, cx); }
                        cx.notify();
                    }, cx));
            }
            filters = if let Some(lookup) = &lookup {
                let summary = match &page.lookup {
                    None => "正在查…".into(),
                    Some(Err(_)) => "查询未完成".into(),
                    Some(Ok(result)) if lookup.kind.is_none() => format!("查了{} · 找到 {} 条", type_list("和"), result.tasks.len()),
                    Some(Ok(_)) => "按编号查，不限于你的待办".into(),
                };
                filters.child(detail(summary).text_color(color(theme::FAINT))).child(div().flex_1()).child(task_button("task-clear-search", Some(Lucide::X),
                    "回到我的待办", false, move |this, window, cx| this.clear_task_search(generation, window, cx), cx))
            } else { filters.child(div().flex_1()).child(detail(if page.syncing { "正在同步…".into() }
                else if let Some((time, _)) = page.cache.as_ref().and_then(|cache| crate::timeline::message_time(cache.synced)) { format!("{time} 同步") }
                else { String::new() }).text_color(color(theme::FAINT))) };
            let visible = page.issues().collect::<Vec<_>>();
            let misses = page.lookup.as_ref().and_then(|result| result.as_ref().ok()).map(|result| result.unavailable.as_slice()).unwrap_or_default();
            let list = v_flex().min_w_0().border_1().border_color(color(theme::LINE)).rounded(px(12.))
                .overflow_hidden().bg(layout.map_or_else(|| color(theme::LANE), ui::Layout::surface))
                .when(visible.is_empty() && misses.is_empty(), |list| list.child(match (&lookup, &page.lookup) {
                    (Some(_), Some(Err(error))) => v_flex().id("task-lookup-error").test_support().gap(px(8.)).p(px(14.)).child(detail(error.clone()))
                        .child(h_flex().child(task_button("task-lookup-retry", Some(Lucide::RefreshCw), "重试", false, |this, window, cx| {
                            let query = this.plugin_surface.open.as_ref().and_then(|page| page.tasks.as_ref()).map(|page| page.query.clone());
                            if let Some(query) = query { this.update_task_search(query, true, window, cx); }
                        }, cx))).into_any_element(),
                    (Some(lookup), None) => h_flex().id("task-lookup-loading").test_support().gap(px(8.)).p(px(14.)).child(running_mark(13.))
                        .child(detail(format!("正在从{provider}查{}…", lookup.label(spec)))).into_any_element(),
                    _ => v_flex().id("task-list-empty").test_support().gap(px(6.)).p(px(18.))
                        .child(div().text_size(px(13.5)).child(if page.syncing { "正在同步…".into() } else if all.is_empty() { format!("没有指派给你的 {}",type_list("或")) }
                            else { "我的待办里没有匹配的事项".into() }))
                        .when(shared && !page.syncing, |box_| box_.child(detail(format!("输入编号可以查{provider}事项，包括已关闭的。")))).into_any_element(),
                }))
                .children(visible.iter().enumerate().map(|(index, issue)| {
                    let row = key(issue);
                    let chosen = page.selected.as_ref() == Some(&row);
                    let focus = page.rows.get(&row).cloned().unwrap_or_else(|| cx.focus_handle());
                    let up = index.checked_sub(1).and_then(|index| page.rows.get(&key(visible[index]))).cloned()
                        .or_else(|| page.search.as_ref().map(|input| input.focus_handle(cx)));
                    let down = visible.get(index + 1).and_then(|issue| page.rows.get(&key(issue))).cloned();
                    let click = row.clone();
                    let hover = row.clone();
                    let fill = if chosen { color(theme::RAISED_2) }
                        else if page.hovered.as_ref() == Some(&row) { color(theme::HOVER) }
                        else { layout.map_or_else(|| color(theme::LANE), ui::Layout::surface) };
                    use gpui_kit::base::motion::{Transition, transition};
                    let fill = transition(format!("task-fill-{generation}-{:?}-{}", row.0, row.1), fill,
                        Transition::new(Duration::from_millis(120)).ease(|t| theme::ease(t, [0.25, 0.1, 0.25, 1.])), window, cx);
                    let last = index + 1 == visible.len() && misses.is_empty();
                    v_flex().id(("task-row", index)).test_support().track_focus(&focus).tab_index(0).role(Role::Button)
                        .aria_selected(chosen).aria_label(format!("{} {}", issue.label(), issue.title)).gap(px(4.)).relative()
                        .when(layout.is_some(), |row| row.pl(px(16.)).pr(px(14.)).py(px(12.)))
                        .when(layout.is_none(), |row| row.p(px(13.)))
                        .when(index > 0, |row| row.border_t_1().border_color(color(theme::LINE_SOFT)))
                        .bg(fill)
                        .when(index == 0, |row| row.rounded_t(px(11.)))
                        .when(last, |row| row.rounded_b(px(11.)))
                        .when(chosen, |row| row.child(div().absolute().left_0()
                            .top(px(if index == 0 { 6. } else { 0. })).bottom(px(if last { 6. } else { 0. }))
                            .w(px(2.)).bg(color(theme::ACCENT))))
                        .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                            let Some(page) = this.task_page(generation) else { return; };
                            if *over {
                                if page.hovered.as_ref() == Some(&hover) { return; }
                                page.hovered = Some(hover.clone());
                            }
                            else if page.hovered.as_ref() == Some(&hover) { page.hovered = None; }
                            else { return; }
                            cx.notify();
                        }))
                        .focus_visible(|row| row.shadow(vec![BoxShadow { color: color(theme::ACCENT_TEXT),
                            offset: point(px(0.), px(0.)), blur_radius: px(0.), spread_radius: px(1.), inset: true }])).cursor_pointer()
                        .children(if let Some(layout) = layout {
                            layout.row(entry(issue, page, cx))
                        } else { vec![
                            h_flex().gap(px(8.)).child(div().flex_1().truncate().text_size(px(13.5)).child(issue.title.clone())).child(pill(&issue.status)).into_any_element(),
                            h_flex().gap(px(6.)).child(kind_tag(issue.kind, page.spec.as_ref())).child(detail(issue.id.clone()))
                                .child(detail([issue.severity.clone(), issue.updated.clone()].into_iter()
                                    .filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · "))).into_any_element(),
                        ] })
                        .on_click(cx.listener(move |this, _, window, cx| this.select_task(generation, click.clone(), true, window, cx)))
                        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| match event.keystroke.key.as_str() {
                            "up" | "down" => {
                                if let Some(focus) = if event.keystroke.key == "up" { &up } else { &down } {
                                    window.focus(focus, cx);
                                }
                                cx.stop_propagation();
                            }
                            "enter" | "space" => {
                                cx.stop_propagation();
                                this.select_task(generation, row.clone(), true, window, cx);
                            }
                            _ => {}
                        }))
                }))
                .children(misses.iter().enumerate().map(|(index, (kind, issue))| h_flex()
                    .id(("task-lookup-unavailable", index)).test_support().gap(px(8.)).px(px(14.)).py(px(10.))
                    .when(!visible.is_empty() || index > 0, |row| row.border_t_1().border_color(color(theme::LINE_SOFT)))
                    .child(Icon::new(if matches!(issue, tasks::LookupIssue::Denied) { Lucide::Lock } else { Lucide::Minus }).size(px(13.)).text_color(color(theme::FAINT)))
                    .child(detail(format!("{} {}", tasks::kind_label(spec,*kind), lookup.as_ref().map_or("", |lookup| lookup.id.as_str()))))
                    .child(detail(issue.text(provider)))));
            let inner_width = width.min(1120.) - 2. * pad;
            let details = self.render_task_detail(open, page, narrow, inner_width, layout, cx);
            let content = if let Some(layout) = layout {
                layout.columns(ui::Columns {
                    width: inner_width, narrow, showing_detail: page.showing_detail,
                    list: list.into_any_element(), detail: details,
                })
            } else if narrow {
                if page.showing_detail { details } else { list.into_any_element() }
            } else {
                h_flex().items_start().gap(px(16.)).child(div().w(px((width * 0.38).clamp(300., 420.))).child(list))
                    .child(div().flex_1().min_w_0().child(details)).into_any_element()
            };
            v_flex().gap(px(12.))
                .when_some(page.offline.as_ref(), |body, error| body.child(
                    h_flex().flex_wrap().gap(px(10.)).p(px(12.)).rounded(px(10.)).border_1().border_color(alpha(theme::ORANGE, 0.45))
                        .bg(alpha(theme::ORANGE, 0.08)).child(Icon::new(Lucide::TriangleAlert).size(px(15.)))
                        .child(div().flex_1().min_w(px(180.)).text_size(px(13.)).child(format!("{error}。{}",
                            if lookup.is_some() { "回到我的待办可查看上次同步的内容。" }
                            else if page.cache.is_some() { "下方显示上次同步的待办。" } else { "还没有可用的待办缓存。" })))
                        .child(task_button("task-retry", Some(Lucide::RefreshCw), "重试", false,
                            |this, window, cx| this.refresh_task_page(window, cx), cx))
                ))
                .when_some(page.search.as_ref(), |body, input| {
                    let first = visible.first().and_then(|issue| page.rows.get(&key(issue))).cloned();
                    let focus = input.focus_handle(cx);
                    let border = if focus.is_focused(window) { alpha(theme::ACCENT, 0.55) } else { color(theme::LINE) };
                    body.child(h_flex().id("task-search").test_support().w_full().h(px(38.)).mb(px(2.)).px(px(12.)).gap(px(8.))
                        .rounded(px(10.)).border_1().border_color(border).bg(color(theme::LANE))
                        .child(div().flex_none().child(Icon::new(Lucide::Search).size(px(14.)).text_color(color(theme::MUTED))))
                        .child(div().flex_1().min_w_0().h_full().child(Styled::h_full(Input::new(input))
                            .appearance(false).aria_label(format!("搜索待办或输入{provider}编号")).px_0().py_0().text_size(px(13.5))))
                        .when(width.min(1120.) - 2. * pad > 560., |search| search.child(div().flex_none().text_size(px(11.5))
                            .text_color(color(theme::FAINT)).child("编号可查任何事项，含已关闭")))
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            if !window.default_prevented() && !focus.is_focused(window) { window.focus(&focus, cx); }
                        })
                        .capture_action(cx.listener(move |this, _: &gpui_kit::component::input::Escape, window, cx| {
                            cx.stop_propagation();
                            if this.task_page(generation).is_some_and(|page| !page.query.is_empty()) {
                                this.clear_task_search(generation, window, cx);
                            } else { this.close_plugin_page(window, cx); }
                        }))
                        .capture_action(cx.listener(move |_, _: &gpui_kit::component::input::MoveDown, window, cx| {
                            if let Some(focus) = &first { cx.stop_propagation(); window.focus(focus, cx); }
                        })))
                })
                .child(filters).child(content).into_any_element()
        };
        div().id("native-task-page").test_support().key_context("PeregrinePluginPage")
            .track_focus(&self.plugin_surface.focus).flex_1().min_w_0().h_full().overflow_y_scroll()
            .on_action(cx.listener(move |this, _: &CloseSettings, window, cx| {
                let search_active = this.task_page(generation).is_some_and(|page| !page.query.is_empty()
                    && page.search.as_ref().is_some_and(|input| input.focus_handle(cx).is_focused(window)));
                if search_active { this.clear_task_search(generation, window, cx); }
                else { this.close_plugin_page(window, cx); }
            }))
            .child(v_flex().w_full().max_w(px(1120.)).mx_auto().px(px(pad)).pt(px(60.)).pb(px(64.))
                .gap(px(22.)).child(header).child(body)).into_any_element()
    }

    fn render_task_connection(&self, form: &Form, page: &Page, generation: u64, target: &pages::Target,
        config: Option<&Config>, layout: Option<&dyn ui::Layout>, cx: &mut Context<Self>) -> AnyElement {
        let provider = target.view.title.as_str();
        let shared = tasks::shared(&target.view);
        let spec = page.spec.as_ref();
        let show_write_config = !tasks::confirm_each(&target.view) && spec.is_none_or(|s| !s.operations.is_empty());
        let label_for = |id: &str, default: &str| spec.and_then(|s| s.field(id)).map_or_else(|| default.to_owned(), |f| f.label.clone());
        let field = |label: &str, input: &Entity<InputState>| {
            v_flex().id(format!("task-connection-field-{label}")).test_support().gap(px(6.)).child(detail(label.to_owned()))
                .child(Styled::h(Input::new(input), px(34.)).text_size(px(13.)).rounded(px(8.)).aria_label(label.to_owned()).disabled(page.syncing))
        };
        if shared {
            // Only field identifiers cross the layout boundary. The host builds
            // the live controls, warnings and every permission/submit action.
            let help = spec.and_then(|s| s.field("url")).map(|f| f.help.clone()).filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("填浏览器里打开{provider}的地址，支持 HTTP 和 HTTPS。"));
            let help = if let Some(layout) = layout { layout.field_help("url", help) } else { help };
            let mut fields = vec![
                ("url", field(&label_for("url",&format!("{provider}地址")), &form.url)
                    .child(detail(help).text_color(color(theme::FAINT)).text_size(px(11.5))).into_any_element()),
                ("account", field(&label_for("account","账号"), &form.account).into_any_element()),
                ("secret", field(&label_for("secret","密码"), &form.secret).into_any_element()),
            ];
            fields.extend(form.extra.iter().filter_map(|(id, input)| {
                let f = spec?.field(id)?;
                Some((id.as_str(), field(&f.label,input).when(!f.help.is_empty(),|row|row.child(detail(f.help.clone()))).into_any_element()))
            }));
            let intro = if let Some(layout) = layout {
                let ids = fields.iter().map(|(id, _)| *id).collect::<Vec<_>>();
                let form = layout.connection(ui::Connection { title: provider, editing: config.is_some(), keychain: crate::model_config::Paths::detect().keychain, field_ids: &ids });
                fields.sort_by_key(|(id, _)| form.order.iter().position(|field| field == id).unwrap_or(usize::MAX));
                form.intro
            } else { vec![
                div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child(if config.is_some() { "连接设置".into() } else { format!("连接{provider}") }).into_any_element(),
                detail(if config.is_some() { "改了地址、账号或密码会重新登录。所有项目共用这个连接。".to_owned() }
                    else { format!("填你登录{provider}网页用的地址、账号和密码。所有项目共用这个连接。") }).into_any_element(),
            ] };
            return v_flex().id("task-connection-form").test_support().max_w(px(560.)).gap(px(12.)).p(px(20.))
                .rounded(px(12.)).border_1().border_color(color(theme::LINE)).bg(layout.map_or_else(|| color(theme::LANE), ui::Layout::surface))
                .children(intro)
                .when_some(config, |form, config| {
                    let status = if page.offline.as_deref().is_some_and(|error| needs_login(error, provider)) {
                        "登录已失效 · 重新输入密码".into()
                    } else if page.offline.is_some() { format!("暂时无法连接 · {}", config.account) }
                    else if let Some((time, _)) = page.connected_at.and_then(crate::timeline::message_time) {
                        let day = if time.len() == 5 { "今天 " } else { "" };
                        format!("已连接 · {} · {day}{time} 登录", config.account)
                    } else { format!("已连接 · {}", config.account) };
                    form.child(h_flex().gap(px(6.)).mb(px(4.)).child(div().size(px(7.)).rounded_full()
                        .bg(color(if page.offline.is_some() { theme::ORANGE } else { theme::GREEN })))
                        .child(detail(status).text_size(px(12.5)).text_color(color(theme::TEXT_2))))
                })
                .children(fields.into_iter().map(|(_, input)| input))
                .when(show_write_config, |body| body.child(task_button("task-write-permission", None,
                    format!("{}：{}",label_for("allowWrite","允许写回"),if form.allow_write { "开" } else { "关" }), false,
                    move |this, _, cx| {
                        if let Some(form) = this.task_page(generation).and_then(|page| page.connection.as_mut()) {
                            form.allow_write = !form.allow_write;
                            cx.notify();
                        }
                    }, cx)))
                .when(show_write_config && form.allow_write, |body| body.child(field(&label_for(if spec.is_some_and(|s| s.field("writeId").is_some()) {"writeId"} else {"writeBug"},"允许写回的 Bug 编号"), &form.write_id)))
                .when(form.url.read(cx).value().trim().to_ascii_lowercase().starts_with("http://"), |body| body.child(
                    h_flex().gap(px(8.)).items_start().rounded(px(8.)).px(px(12.)).py(px(9.)).bg(color(theme::HOVER))
                        .child(Icon::new(Lucide::Lock).size(px(13.)).text_color(color(theme::MUTED)))
                        .child(detail(format!("这是 HTTP 地址，{provider}内容和登录会话通过未加密的连接传输。")).text_size(px(12.5)).line_height(relative(1.55)).min_w_0())))
                .when(page.syncing, |body| body.child(h_flex().gap(px(8.)).child(running_mark(13.)).child(detail(format!("正在登录{provider}…")))))
                .when(!page.syncing, |body| body.child(h_flex().mt(px(6.)).gap(px(8.)).flex_wrap()
                    .child(task_button("task-save-connection", None, if config.is_some() { "保存" } else { "连接" }, true,
                        |this, window, cx| this.connect_tasks(true, window, cx), cx))
                    .when(config.is_some(), |row| row.child(task_button("task-cancel-connection", None, "取消", false,
                        move |this, window, cx| {
                            if let Some(page) = this.task_page(generation) {
                                page.connection = None;
                                page.feedback = None;
                                window.focus(&page.settings_focus, cx);
                            }
                            cx.notify();
                        }, cx)).child(div().flex_1())
                        .child(task_control("task-disconnect", None, "断开连接", false,
                            |this, window, cx| this.disconnect_task_source(window, cx), cx).text_color(color(theme::RED))))))
                .when(!page.syncing && page.feedback.is_none(), |body| body.child(div().h(px(18.))))
                .when_some(page.feedback.as_ref(), |body, (message, ok)| body.child(div().id("task-connection-feedback").test_support()
                    .child(detail(message.clone()).text_color(color(if *ok { theme::GREEN } else { theme::RED })))))
                .into_any_element();
        }
        v_flex().max_w(px(560.)).gap(px(12.)).p(px(20.)).rounded(px(12.)).border_1().border_color(color(theme::LINE)).bg(color(theme::LANE))
            .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child(format!("连接{provider}")))
            .child(detail("按项目配置连接。凭据单独保存，只在调用此任务来源时提供给插件。只安装你信任的本机插件。"))
            .child(field(&label_for("url",&format!("{provider}地址")), &form.url)).child(field("账号", &form.account))
            .child(h_flex().gap(px(10.)).flex_wrap().child(div().flex_1().min_w(px(130.)).child(field("产品 ID", &form.product)))
                .child(div().flex_1().min_w(px(130.)).child(field("执行 ID（可选）", &form.execution))))
            .child(field(if form.token { "API Token" } else { "密码" }, &form.secret))
            .when(page.syncing, |body| body.child(running_mark(14.)).child(detail("正在连接…")))
            .when(!page.syncing, |body| body.child(h_flex().gap(px(8.)).flex_wrap()
                .child(task_button("task-secret-mode", None, if form.token { "改用密码" } else { "改用 API Token" }, false,
                    move |this, window, cx| {
                        if let Some(form) = this.task_page(generation).and_then(|page| page.connection.as_mut()) {
                            form.token = !form.token;
                            form.secret.update(cx, |input, cx| { input.set_value("", window, cx); input.focus(window, cx); });
                            cx.notify();
                        }
                    }, cx))
                .child(task_button("task-test-connection", None, "测试连接", false, |this, window, cx| this.connect_tasks(false, window, cx), cx))
                .child(task_button("task-save-connection", None, "保存并同步", true, |this, window, cx| this.connect_tasks(true, window, cx), cx))))
            .when_some(page.feedback.as_ref(), |body, (message, ok)| body.child(detail(message.clone())
                .text_color(color(if *ok { theme::GREEN } else { theme::RED }))))
            .into_any_element()
    }

    fn render_task_detail(&self, open: &OpenPage, page: &Page, narrow: bool, width: f32, layout: Option<&dyn ui::Layout>, cx: &mut Context<Self>) -> AnyElement {
        let generation = open.generation;
        let mut detail_panel = v_flex().id("task-detail").test_support().track_focus(&page.detail_focus)
            .min_w_0().gap(px(12.)).rounded(px(12.)).border_1().border_color(color(theme::LINE))
            .when(layout.is_some(), |body| body.px(px(20.)).pt(px(18.)).pb(px(16.)))
            .when(layout.is_none(), |body| body.p(px(18.)))
            .bg(layout.map_or_else(|| color(theme::LANE), ui::Layout::surface));
        if narrow {
            detail_panel = detail_panel.child(h_flex().child(task_button("task-back", Some(Lucide::ArrowLeft), "返回列表", false,
                move |this, window, cx| {
                    if let Some(page) = this.task_page(generation) {
                        page.showing_detail = false;
                        let focus = page.selected.as_ref().and_then(|key| page.rows.get(key)).cloned().unwrap_or_else(|| this.plugin_surface.focus.clone());
                        window.focus(&focus, cx);
                        cx.notify();
                    }
                }, cx)));
        }
        let Some(issue) = &page.detail else {
            return detail_panel.child(detail(if page.detail_pending { "正在读取事项详情…" } else if page.detail_error {
                "无法读取详情，刷新后重试。"
            } else if page.lookup.as_ref().and_then(|result| result.as_ref().ok()).is_some_and(|result| result.tasks.is_empty()) {
                "没有可以查看的事项。请核对编号或换一种类型。"
            } else { "选一条查看详情。" })).into_any_element();
        };
        let target = open.entry.installed().unwrap();
        let shared = tasks::shared(&target.view);
        let project = open.project.as_deref().or_else(|| shared.then_some(Path::new("")));
        let revision = project.and_then(|project| tasks::config(target, project)).map(|cfg| cfg.revision).unwrap_or_default();
        let link = Link { plugin: target.plugin.clone(), provider: target.name.clone(), source: target.view.id.clone(), revision: revision.clone(), task: issue.clone() };
        let external = project.and_then(|project| tasks::external(target, project, &revision, &issue.path));
        let provider = target.name.clone();
        let actions = h_flex().gap(px(8.)).flex_wrap()
                .when(!page.images_pending && !page.detail_pending, |row| row
                    .child(task_button("task-handoff", Some(Lucide::Bot), "交给 Agent", true,
                        move |this, window, cx| this.task_draft(link.clone(), window, cx), cx)))
                .when_some(external, |row, url| row.child(task_button("task-external", Some(Lucide::ExternalLink), format!("在{provider}打开"), false,
                    move |_, _, cx| cx.open_url(&url), cx))).into_any_element();
        let screenshots = (!issue.screenshots.is_empty()).then(|| screenshot_slots(page, issue, &target.view.title));
        if let Some(layout) = layout {
            return detail_panel.children(layout.detail(ui::Detail {
                entry: entry(issue, page, cx), cached: page.detail_error, width, narrow,
                in_project: open.project.is_some(), actions, fields: &issue.fields,
                sections: &issue.sections, history: &issue.history, screenshots,
            })).into_any_element();
        }
        detail_panel
            .child(h_flex().gap(px(8.)).flex_wrap().child(kind_tag(issue.kind, page.spec.as_ref())).child(detail(issue.id.clone())).child(pill(&issue.status)).child(detail(issue.updated.clone())))
            .child(div().text_size(px(17.)).font_weight(FontWeight::SEMIBOLD).child(issue.title.clone()))
            .child(actions)
            .child(detail(if shared { if issue.screenshots.is_empty() { "新建对话，附上事项详情，你确认后再发送。" }
                else { "新建对话，附上事项详情和可用的截图，你确认后再发送。" } }
                else { "新建项目对话并附上事项详情，你确认后再发送。写回前会再问你。" }))
            .when(page.detail_error, |body| body.child(detail("暂时无法更新详情，显示已缓存的内容。")))
            .when_some(issue.fields.iter().find(|(label, _)| label == "关闭信息"), |body, (_, value)| body.child(
                detail(format!("已关闭 · {value}")).rounded(px(8.)).px(px(12.)).py(px(8.)).bg(color(theme::HOVER))))
            .child(h_flex().py(px(10.)).gap(px(14.)).flex_wrap().border_y_1().border_color(color(theme::LINE_SOFT))
                .children(issue.fields.iter().filter(|(label, _)| label != "关闭信息").map(|(label, value)| v_flex().w(px(125.)).gap(px(3.))
                    .child(detail(label.clone())).child(div().text_size(px(13.)).child(value.clone())))))
            .children(issue.sections.iter().map(|(label, value)| v_flex().gap(px(5.))
                .child(detail(label.clone())).child(div().text_size(px(13.)).line_height(relative(1.6)).child(value.clone()))))
            .when_some(screenshots, |body, images| body.child(v_flex().gap(px(6.))
                .child(detail(format!("截图 {}", images.count)))
                .when(images.loading.is_none() && images.missing, |body| body.child(detail(format!("部分截图不可用，可在{}原事项中查看。",images.provider))))
                .when_some(images.loading, |body, spinner| body.child(h_flex().gap(px(8.)).child(spinner).child(detail("正在读取截图…"))))
                .child(h_flex().gap(px(8.)).flex_wrap().children(images.thumbnails))))
            .when(!issue.history.is_empty(), |body| body.child(v_flex().gap(px(5.)).child(detail("最近动态"))
                .children(issue.history.iter().map(|entry| detail(entry.clone())))))
            .into_any_element()
    }
}

fn screenshot_slots<'a>(page: &Page, issue: &Issue, provider: &'a str) -> ui::Screenshots<'a> {
    use gpui_kit::{ObjectFit, StyledImage as _, img};
    let images = page.images.iter().flatten().cloned().collect::<Vec<_>>();
    let missing = images.len() < issue.screenshots.len();
    let thumbnails = images.iter().enumerate().filter_map(|(index, image)| {
            let source = image.full_image_source()?;
            let gallery = images.clone();
            let keyboard_gallery = images.clone();
            let bounds = ScrollHandle::new();
            let pointer = bounds.clone();
            let keyboard = bounds.clone();
            Some(div().id(("task-screenshot", index)).test_support().role(Role::Button).tab_index(0)
                .aria_label(format!("预览 {}", image.name())).track_scroll(&bounds).cursor_pointer()
                .w(px(120.)).h(px(72.)).rounded(px(8.)).overflow_hidden().border_1().border_color(color(theme::LINE))
                .focus_visible(|button| button.border_color(color(theme::ACCENT)))
                .child(img(source).size_full().object_fit(ObjectFit::Contain))
                .on_click(move |_, window, cx| crate::attachments::preview(gallery.clone(), index, pointer.bounds(), window, cx))
                .on_key_down(move |event, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        cx.stop_propagation();
                        crate::attachments::preview(keyboard_gallery.clone(), index, keyboard.bounds(), window, cx);
                    }
                }).into_any_element())
        }).collect();
    ui::Screenshots { provider, count: issue.screenshots.len(), missing, loading: page.images_pending.then(|| running_mark(12.)), thumbnails }
}

fn narrow_page(workspace: &Workspace, window: &Window) -> bool {
    let room = workspace.pane_room(f32::from(window.viewport_size().width));
    room - 80. - if workspace.sidebar_open && workspace.sidebar_fits(room) { SIDEBAR_WIDTH } else { 0. } <= 720.
}

fn pill(text: &str) -> gpui_kit::Div {
    let tone = if matches!(text, "已关闭" | "已取消" | "草稿") { theme::MUTED } else { theme::ACCENT_TEXT };
    h_flex().gap(px(4.)).px(px(8.)).py(px(2.)).rounded(px(10.)).bg(alpha(tone, 0.11))
        .child(div().size(px(5.)).rounded_full().bg(color(tone)))
        .text_size(px(11.5)).text_color(color(tone)).child(text.to_owned())
}

fn kind_tag(kind: Kind, spec: Option<&peregrine_plugin_api::task_spec::Spec>) -> gpui_kit::Div {
    let tone = match kind { Kind::Bug => theme::RED, Kind::Task => theme::BLUE, Kind::Story => theme::GREEN, Kind::Custom(_) => theme::BLUE };
    div().px(px(5.)).rounded(px(4.)).bg(alpha(tone, 0.11)).text_color(color(tone))
        .text_size(px(11.)).child(tasks::kind_label(spec,kind).to_owned())
}

fn filter_button(id: impl Into<ElementId>, label: String, count: usize, selected: bool,
    run: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static, cx: &mut Context<Workspace>) -> AnyElement {
    let run = Rc::new(run);
    let keyboard = run.clone();
    h_flex().id(id).test_support().role(Role::Button).tab_index(0).aria_selected(selected).aria_label(format!("{label} {count}"))
        .gap(px(6.)).px(px(10.)).h(px(30.)).rounded(px(7.)).border_1().border_color(alpha(theme::ACCENT, if selected { 0.25 } else { 0. }))
        .when(selected, |row| row.bg(alpha(theme::ACCENT, 0.1)))
        .text_size(px(12.5)).text_color(color(if selected { theme::ACCENT_TEXT } else { theme::MUTED }))
        .child(label).child(div().text_size(px(11.5)).opacity(0.75).child(count.to_string()))
        .hover(|row| row.bg(color(theme::HOVER))).focus_visible(|row| row.border_color(color(theme::ACCENT))).cursor_pointer()
        .on_click(cx.listener(move |this, _, window, cx| run(this, window, cx)))
        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") { cx.stop_propagation(); keyboard(this, window, cx); }
        })).into_any_element()
}

fn task_button(id: impl Into<ElementId>, icon: Option<Lucide>, title: impl Into<SharedString>, primary: bool,
    run: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    task_control(id, icon, title, primary, run, cx).into_any_element()
}

fn task_control(id: impl Into<ElementId>, icon: Option<Lucide>, title: impl Into<SharedString>, primary: bool,
    run: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    cx: &mut Context<Workspace>,
) -> impl IntoElement + gpui_kit::StatefulInteractiveElement + Styled {
    let run = Rc::new(run);
    let key = run.clone();
    action(id, icon, title, primary).h(px(26.)).rounded(px(7.)).text_size(px(12.))
        .on_click(cx.listener(move |this, _, window, cx| run(this, window, cx)))
        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                key(this, window, cx);
            }
        }))
}
