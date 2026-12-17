use super::*;
use crate::extensions::{Mcp, same_server};
use crate::model_settings::dialogs::{self as dialog_style, Look};
use crate::{agents::AgentKind, host::AgentHost};
use gpui_kit::base::Disableable as _;
use gpui_kit::component::{button::ButtonVariants as _, input::InputEvent};
use gpui_kit::{BoxShadow, point};
use gpui_kit::{ClipboardItem, Focusable as _, Subscription};
use std::collections::BTreeSet;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Auth {
    Auto,
    Own,
    Header,
}

pub(super) struct Edit {
    pub original: Mcp,
    pub keep_auth: bool,
}

pub(super) fn check_target(
    state: &Library,
    name: &str,
    edit: Option<&Edit>,
) -> Result<Option<usize>> {
    super::super::validate_server_name(name)?;
    let index = if let Some(edit) = edit {
        let m = &edit.original;
        if m.owner.is_some()
            || m.options.imported_from.is_some()
            || matches!(m.transport, Transport::Plugin { .. })
        {
            return Err("请从来源管理此服务".into());
        }
        Some(
            state
                .mcp
                .iter()
                .position(|s| s == m)
                .ok_or("服务已变化，请重新打开编辑窗口")?,
        )
    } else {
        None
    };
    if state
        .mcp
        .iter()
        .enumerate()
        .any(|(i, m)| Some(i) != index && same_server(&m.name, name))
    {
        return Err("已有同名 MCP 服务".into());
    }
    Ok(index)
}

pub(super) fn upsert<'a>(
    state: &'a mut Library,
    name: &str,
    transport: Transport,
    edit: Option<&Edit>,
) -> Result<&'a mut Mcp> {
    let index = check_target(state, name, edit)?;
    let (Some(i), Some(edit)) = (index, edit) else {
        state.add_mcp(name, transport)?;
        return state.mcp.last_mut().ok_or_else(|| "未添加 MCP 服务".into());
    };
    let m = &mut state.mcp[i];
    let changed = m.transport != transport || m.name != name;
    if changed && edit.keep_auth {
        return Err("名称或连接已改变，请重新填写认证信息".into());
    }
    if !edit.keep_auth {
        m.secret_name = None;
        m.options.secret_bundle = None;
        m.options.dynamic_registration = None;
        m.options.relogin = None;
        m.oauth_client = None;
    }
    if changed || !edit.keep_auth {
        m.ask_writes = false;
        state.mcp_write_rules.retain(|r| r.server != m.name);
    }
    m.name = name.to_owned();
    m.transport = transport;
    Ok(m)
}

#[cfg(test)]
mod edit_tests {
    use super::*;

    fn server() -> (tempfile::TempDir, Mcp) {
        let d = tempfile::tempdir().unwrap();
        let m = Library::update(d.path(), |s| {
            s.add_mcp("manual", Transport::parse("sample --arg 'two words'")?)?;
            s.add_mcp("already-used", Transport::parse("second")?)?;
            let m = &mut s.mcp[0];
            m.per_session = true;
            m.on = false;
            m.idle_minutes = 30;
            m.ask_writes = true;
            m.blocked.insert("disabled".into());
            Ok(m.clone())
        })
        .unwrap();
        (d, m)
    }

    #[test]
    fn saves_in_place_and_refuses_stale_edits() {
        let (d, m) = server();
        let draft = || McpTest::Add {
            name: m.name.clone(),
            transport: m.transport.clone(),
            scope: m.scope.clone(),
            edit: Some(Box::new(Edit {
                original: m.clone(),
                keep_auth: true,
            })),
            secrets: vec![],
            oauth_client: None,
        };
        let save = || {
            draft().save(
                d.path(),
                vec![bridge::ToolSummary {
                    name: "disabled".into(),
                    description: "Example".into(),
                    read_only: true,
                }],
                None,
                Some((
                    super::super::super::McpOptions {
                        agents: Some(["pi".to_owned()].into()),
                        manual: true,
                        ..Default::default()
                    },
                    m.blocked.clone(),
                )),
                &AtomicBool::new(false),
            )
        };
        assert!(save().is_ok());
        let saved = Library::load(d.path()).unwrap().mcp;
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[0].name, m.name);
        assert!(saved[0].options.manual && saved[0].ask_writes && !saved[0].on);
        assert_eq!(saved[0].options.agents, Some(["pi".to_owned()].into()));
        assert_eq!(saved[0].blocked, m.blocked);
        assert!(saved[0].per_session && saved[0].idle_minutes == 30);
        assert!(save().is_err());
        assert_eq!(Library::load(d.path()).unwrap().mcp, saved);
    }

    #[test]
    fn changed_identity_never_reuses_secrets_or_write_grants() {
        let (d, mut m) = server();
        let mut l = Library::load(d.path()).unwrap();
        m.secret_name = Some("EXAMPLE_KEY".into());
        m.options.secret_bundle = Some("fixture".into());
        l.mcp[0] = m.clone();
        let mut edit = Edit {
            original: m.clone(),
            keep_auth: true,
        };
        assert!(upsert(&mut l, "ALREADY_used", m.transport.clone(), Some(&edit)).is_err());
        let changed = Transport::parse("another").unwrap();
        assert!(upsert(&mut l, "renamed", changed.clone(), Some(&edit)).is_err());
        assert_eq!(
            upsert(&mut l, &m.name, m.transport.clone(), Some(&edit)).unwrap(),
            &m
        );
        edit.keep_auth = false;
        let saved = upsert(&mut l, "renamed", changed, Some(&edit)).unwrap();
        assert_eq!(saved.name, "renamed");
        assert!(
            saved.secret_name.is_none()
                && saved.options.secret_bundle.is_none()
                && !saved.ask_writes
        );
        assert_eq!(l.mcp.len(), 2);
        for plugin in [true, false] {
            let mut other = m.clone();
            if plugin {
                other.owner = Some("plugin".into())
            } else {
                other.options.imported_from = Some("codex".into())
            }
            l.mcp[0] = other.clone();
            edit.original = other;
            assert!(check_target(&l, "manual", Some(&edit)).is_err());
        }
    }
}

pub(super) fn login_row(
    server: &super::super::Mcp,
    cx: &mut Context<Workspace>,
) -> Option<AnyElement> {
    if !matches!(server.transport, Transport::Http { .. })
        || server.secret_name.is_some()
        || server.options.dynamic_registration.is_none() && server.oauth_client.is_none()
    {
        return None;
    }
    let client = server.oauth_client.as_ref();
    let label = client.map_or_else(
        || "自动注册的 OAuth 客户端".to_owned(),
        |config| {
            format!(
                "自己的 OAuth 客户端 · {}{}",
                config.client_id.chars().take(8).collect::<String>(),
                if config.has_secret {
                    " · 密钥在钥匙串"
                } else {
                    ""
                }
            )
        },
    );
    Some(
        h_flex()
            .flex_wrap()
            .gap(px(8.))
            .px(px(14.))
            .py(px(8.))
            .border_t_1()
            .border_color(color(theme::LINE_SOFT))
            .text_size(px(12.5))
            .child(dim("登录"))
            .child(label)
            .child(command(
                format!("client-{}", server.name),
                IconName::Key,
                if client.is_some() {
                    "更换"
                } else {
                    "使用自己的客户端"
                },
                false,
                FormKind::McpClient(server.clone()),
                cx,
            ))
            .when(
                client.is_some() && server.options.dynamic_registration == Some(true),
                |row| {
                    row.child(command(
                        format!("auto-{}", server.name),
                        IconName::RefreshCw,
                        "改回自动注册",
                        false,
                        FormKind::McpAuto(server.clone()),
                        cx,
                    ))
                },
            )
            .into_any_element(),
    )
}

fn dim(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(12.))
        .text_color(color(theme::MUTED))
        .child(text.into())
}
fn line(label: impl Into<SharedString>, body: impl IntoElement) -> Div {
    labeled(label, None, body)
}
fn labeled(
    label: impl Into<SharedString>,
    aside: Option<&'static str>,
    body: impl IntoElement,
) -> Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .gap(px(6.))
        .child(
            h_flex()
                .flex_wrap()
                .gap(px(6.))
                .text_size(px(12.5))
                .line_height(px(17.5))
                .text_color(color(theme::MUTED))
                .child(label.into())
                .when_some(aside, |row, aside| {
                    row.child(div().text_color(color(theme::FAINT)).child(aside))
                }),
        )
        .child(body)
}
fn text(state: &Entity<InputState>, cx: &App) -> String {
    state.read(cx).value().to_string()
}
fn field(
    value: String,
    hint: &'static str,
    masked: bool,
    window: &mut Window,
    cx: &mut Context<McpDialog>,
) -> Entity<InputState> {
    cx.new(|cx| {
        InputState::new(window, cx)
            .default_value(value)
            .placeholder(hint)
            .masked(masked)
    })
}

pub(super) fn open(
    kind: FormKind,
    projects: Vec<(String, PathBuf)>,
    window: &mut Window,
    cx: &mut App,
) {
    let revert = matches!(kind, FormKind::McpAuto(_));
    let view = cx.new(|cx| McpDialog::new(kind, projects, window, cx));
    let focus = view.read(cx).initial_focus(cx);
    let child = view.clone();
    let opened = std::time::Instant::now();
    window.open_dialog(cx, move |dialog, window, cx| {
        let (scale, travel) = dialog_style::pop(opened, window, cx);
        let viewport = f32::from(window.viewport_size().width);
        let width = if revert {
            440f32.min(viewport - 24.)
        } else if viewport <= 720. {
            viewport - 24.
        } else {
            580.
        };
        let close = child.downgrade();
        dialog
            .centered()
            .width(px(width * scale))
            .relative()
            .top(px(travel))
            .border_color(color(theme::MENU_BORDER))
            .shadow(vec![BoxShadow {
                color: theme::shadow(0.5, 0.16),
                offset: point(px(0.), px(24.)),
                blur_radius: px(60.),
                spread_radius: px(0.),
                inset: false,
            }])
            .entrance(DialogEntrance::Fade)
            .close_button(false)
            .p_0()
            .rounded(px(16.))
            .bg(color(theme::DIALOG))
            .on_ok(|_, _, _| false)
            .on_cancel(move |_, _, cx| close.update(cx, |this, _| this.cancel()).unwrap_or(true))
            .child(child.clone())
    });
    window.defer(cx, move |window, cx| window.focus(&focus, cx));
}

struct McpDialog {
    kind: FormKind,
    projects: Vec<(String, PathBuf)>,
    scope_index: usize,
    all_agents: bool,
    agents: BTreeSet<String>,
    name: Entity<InputState>,
    command: Entity<InputState>,
    url: Entity<InputState>,
    id: Entity<InputState>,
    secret: Entity<InputState>,
    redirect: Entity<InputState>,
    pairs: Vec<(Entity<InputState>, Entity<InputState>)>,
    subscriptions: Vec<Subscription>,
    pair_subscriptions: Vec<Subscription>,
    http: bool,
    auth: Auth,
    drop_key: bool,
    needs_client: bool,
    known_url: Option<String>,
    focus: FocusHandle,
    busy: bool,
    saving: bool,
    waiting: bool,
    closed: bool,
    cancel_token: Arc<AtomicBool>,
    tested: Option<Box<TestedMcp>>,
    blocked: BTreeSet<String>,
    error: Option<String>,
}
impl McpDialog {
    fn new(
        kind: FormKind,
        projects: Vec<(String, PathBuf)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (name, target) = match &kind {
            FormKind::Mcp { name, transport } => (name.clone(), transport.clone()),
            FormKind::McpAuto(s) | FormKind::McpClient(s) | FormKind::McpEdit(s) => {
                (s.name.clone(), s.transport.label())
            }
            _ => unreachable!(),
        };
        let old = match &kind {
            FormKind::McpClient(s) | FormKind::McpEdit(s) => s.oauth_client.as_ref(),
            _ => None,
        };
        let http = target.starts_with("https://") || target.starts_with("http://");
        let redirect = old
            .map(oauth::OAuthClient::redirect)
            .or_else(|| {
                std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                    .ok()?
                    .local_addr()
                    .ok()
                    .map(|a| oauth::default_redirect(a.port()))
            })
            .unwrap_or_default();
        let agents = AgentKind::all()
            .into_iter()
            .filter(|a| cx.global::<AgentHost>().usable(*a))
            .map(|a| a.descriptor().id.to_owned())
            .collect();
        let mut dialog = Self {
            name: field(name, "比如 github", false, window, cx),
            command: field(
                if http { String::new() } else { target.clone() },
                "npx -y @modelcontextprotocol/server-github",
                false,
                window,
                cx,
            ),
            url: field(
                if http { target } else { String::new() },
                "https://example.com/mcp",
                false,
                window,
                cx,
            ),
            id: field(
                old.map(|c| c.client_id.clone()).unwrap_or_default(),
                "在服务方的应用设置里查看",
                false,
                window,
                cx,
            ),
            secret: field(
                String::new(),
                if old.is_some_and(|c| c.has_secret) {
                    "留空沿用已存的密钥"
                } else {
                    "可选"
                },
                true,
                window,
                cx,
            ),
            redirect: field(
                redirect,
                "http://localhost:53682/callback",
                false,
                window,
                cx,
            ),
            pairs: vec![],
            subscriptions: vec![],
            pair_subscriptions: vec![],
            auth: Auth::Auto,
            kind,
            http,
            projects,
            scope_index: 0,
            all_agents: true,
            agents,
            focus: cx.focus_handle(),
            drop_key: false,
            needs_client: false,
            known_url: None,
            busy: false,
            saving: false,
            waiting: false,
            closed: false,
            cancel_token: Default::default(),
            tested: None,
            blocked: Default::default(),
            error: None,
        };
        if let FormKind::McpEdit(m) = &dialog.kind {
            dialog.scope_index = if m.options.manual {
                dialog.projects.len() + 1
            } else if let Scope::Project { root } = &m.scope {
                dialog
                    .projects
                    .iter()
                    .position(|(_, path)| path == root)
                    .map(|i| i + 1)
                    .unwrap_or_else(|| {
                        dialog
                            .projects
                            .push((crate::store::project_name(root), root.clone()));
                        dialog.projects.len()
                    })
            } else {
                0
            };
            if let Some(ids) = &m.options.agents {
                dialog.all_agents = false;
                dialog.agents = ids.clone();
            }
            dialog.blocked = m.blocked.clone();
            dialog.auth = if http && m.secret_name.is_some() {
                Auth::Header
            } else if m.oauth_client.is_some() {
                Auth::Own
            } else {
                Auth::Auto
            };
        }
        for field in [
            &dialog.name,
            &dialog.command,
            &dialog.url,
            &dialog.id,
            &dialog.secret,
            &dialog.redirect,
        ] {
            dialog.subscriptions.push(Self::watch(field, window, cx));
        }
        dialog.add_pair(window, cx);
        dialog
    }
    fn watch(
        field: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe_in(
            field,
            window,
            |this, field, event, window, cx| match event {
                InputEvent::Change => {
                    if this.saving {
                        return;
                    }
                    this.reset();
                    if *field == this.url {
                        this.needs_client = false;
                        this.known_url = None;
                    }
                    if *field == this.id
                        || *field == this.url
                        || *field == this.name
                        || *field == this.redirect
                    {
                        this.drop_key = false;
                        this.update_hint(window, cx);
                    }
                    cx.notify();
                }
                InputEvent::PressEnter {
                    secondary: true, ..
                } => this.submit(window, cx),
                _ => {}
            },
        )
    }
    fn add_pair(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = field(
            String::new(),
            if self.http {
                "Authorization"
            } else {
                "GITHUB_TOKEN"
            },
            false,
            window,
            cx,
        );
        let value = field(String::new(), "值", true, window, cx);
        self.pair_subscriptions.push(Self::watch(&key, window, cx));
        self.pair_subscriptions
            .push(Self::watch(&value, window, cx));
        self.pairs.push((key, value));
    }
    fn initial_focus(&self, cx: &App) -> FocusHandle {
        match self.kind {
            FormKind::Mcp { .. } | FormKind::McpEdit(_) => self.name.focus_handle(cx),
            FormKind::McpClient(_) => self.id.focus_handle(cx),
            _ => self.focus.clone(),
        }
    }
    fn old(&self) -> Option<&oauth::OAuthClient> {
        match &self.kind {
            FormKind::McpClient(s) | FormKind::McpEdit(s) => s.oauth_client.as_ref(),
            _ => None,
        }
    }
    fn keepable(&self, cx: &App) -> bool {
        if let FormKind::McpEdit(m) = &self.kind
            && (m.name != text(&self.name, cx).trim()
                || m.transport.label() != text(&self.url, cx).trim()
                || self
                    .old()
                    .is_some_and(|c| c.redirect() != text(&self.redirect, cx)))
        {
            return false;
        }
        self.old()
            .is_some_and(|old| old.has_secret && old.client_id == text(&self.id, cx).trim())
    }
    fn update_hint(&self, window: &mut Window, cx: &mut Context<Self>) {
        let hint = if self.drop_key {
            "不用密钥"
        } else if self.keepable(cx) {
            "留空沿用已存的密钥"
        } else {
            "可选"
        };
        self.secret
            .update(cx, |s, cx| s.set_placeholder(hint, window, cx));
    }
    fn cancel(&mut self) -> bool {
        if self.saving {
            return false;
        }
        self.closed = true;
        self.cancel_token.store(true, Ordering::Release);
        true
    }
    fn reset(&mut self) {
        self.cancel_token.store(true, Ordering::Release);
        self.cancel_token = Default::default();
        self.tested = None;
        self.busy = false;
        self.waiting = false;
        self.error = None;
    }
    fn scope(&self) -> Scope {
        self.scope_index
            .checked_sub(1)
            .and_then(|i| self.projects.get(i))
            .map(|(_, root)| Scope::Project { root: root.clone() })
            .unwrap_or(Scope::All)
    }
    fn can_save(&self, cx: &App) -> bool {
        if self.busy || self.saving {
            return false;
        }
        match &self.kind {
            FormKind::Mcp { .. } | FormKind::McpEdit(_) => {
                self.tested.is_some() && (self.all_agents || !self.agents.is_empty())
            }
            FormKind::McpAuto(server) => server.options.dynamic_registration == Some(true),
            FormKind::McpClient(_) => {
                !text(&self.id, cx).trim().is_empty()
                    && oauth::callback_url(&text(&self.redirect, cx)).is_ok()
                    && (self.drop_key
                        || !text(&self.secret, cx).is_empty()
                        || self.old().is_none_or(|c| {
                            c.client_id != text(&self.id, cx).trim()
                                || c.redirect() != text(&self.redirect, cx)
                        }))
            }
            _ => false,
        }
    }
    fn draft(&self, cx: &App) -> Result<McpTest> {
        let name = text(&self.name, cx).trim().to_owned();
        super::super::validate_server_name(&name)?;
        let target = text(if self.http { &self.url } else { &self.command }, cx);
        let transport = Transport::parse(&target)?;
        if self.http != matches!(transport, Transport::Http { .. }) {
            return Err("请检查连接方式和地址".into());
        }
        let mut secrets = vec![];
        let mut keys = BTreeSet::new();
        if !self.http || self.auth == Auth::Header {
            for (k, v) in &self.pairs {
                let key = text(k, cx).trim().to_owned();
                let value = text(v, cx);
                if key.is_empty() && value.is_empty() {
                    continue;
                }
                let valid = super::super::valid_id(&key)
                    && !value.is_empty()
                    && !value.chars().any(char::is_control);
                let reserved = if self.http {
                    matches!(
                        key.to_ascii_lowercase().as_str(),
                        "host"
                            | "accept"
                            | "content-type"
                            | "content-length"
                            | "mcp-session-id"
                            | "mcp-protocol-version"
                    )
                } else {
                    key.contains('-')
                        || matches!(key.as_str(), "PATH" | "HOME" | "DOLINA_DATA_DIR")
                        || key.starts_with("DYLD_")
                        || key.starts_with("LD_")
                };
                if !valid
                    || reserved
                    || !keys.insert(if self.http {
                        key.to_ascii_lowercase()
                    } else {
                        key.clone()
                    })
                {
                    return Err("请填写有效且不重复的密钥名和值".into());
                }
                secrets.push((key, value));
            }
        }
        let edit = if let FormKind::McpEdit(m) = &self.kind {
            let keep_auth = m.name == name
                && m.transport == transport
                && secrets.is_empty()
                && (!self.http
                    || match self.auth {
                        Auth::Header => m.secret_name.is_some(),
                        Auth::Auto => m.secret_name.is_none() && m.oauth_client.is_none(),
                        Auth::Own => {
                            !self.drop_key
                                && text(&self.secret, cx).is_empty()
                                && m.oauth_client.as_ref().is_some_and(|old| {
                                    old.client_id == text(&self.id, cx).trim()
                                        && old.redirect() == text(&self.redirect, cx)
                                })
                        }
                    });
            if !keep_auth
                && self.http
                && self.auth == Auth::Own
                && !self.drop_key
                && self
                    .old()
                    .is_some_and(|c| c.has_secret && c.client_id == text(&self.id, cx).trim())
                && text(&self.secret, cx).is_empty()
            {
                return Err("连接或客户端已变化，请重新输入密钥".into());
            }
            Some(Box::new(Edit {
                original: m.clone(),
                keep_auth,
            }))
        } else {
            None
        };
        let reuse = edit.as_ref().is_some_and(|e| e.keep_auth);
        if self.http && self.auth == Auth::Header && secrets.is_empty() && !reuse {
            return Err("请至少填写一组请求头名称和值".into());
        }
        let oauth_client = if self.http && self.auth == Auth::Own && !reuse {
            let value = text(&self.secret, cx);
            Some((
                oauth::OAuthClient::new(
                    &text(&self.id, cx),
                    &text(&self.redirect, cx),
                    !value.is_empty(),
                )?,
                (!value.is_empty()).then_some(value),
            ))
        } else {
            None
        };
        Ok(McpTest::Add {
            edit,
            name,
            transport,
            scope: self.scope(),
            secrets,
            oauth_client,
        })
    }
    fn test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset();
        match self.draft(cx) {
            Ok(test) => self.job(false, window, cx, move || test.run(&root())),
            Err(error) => {
                self.error = Some(error);
                cx.notify();
            }
        }
    }
    fn job(
        &mut self,
        save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        job: impl FnOnce() -> Result<Outcome> + Send + 'static,
    ) {
        self.run_job(save, window, cx, Box::new(job));
    }
    fn run_job(
        &mut self,
        save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        job: Box<dyn FnOnce() -> Result<Outcome> + Send>,
    ) {
        self.busy = true;
        self.saving = save;
        self.error = None;
        let token = self.cancel_token.clone();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { job() }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.closed || token.load(Ordering::Acquire) {
                    return;
                }
                this.busy = false;
                this.saving = false;
                this.waiting = false;
                match result {
                    Ok(Outcome::Authorize(flow)) => {
                        let (pending, test) = *flow;
                        cx.open_url(pending.url());
                        this.waiting = true;
                        this.job(false, window, cx, move || test.finish(pending, &token));
                    }
                    Ok(Outcome::Tested(result)) => {
                        if let FormKind::McpEdit(m) = &this.kind
                            && let Some(allowed) = &m.allowed
                        {
                            this.blocked.extend(
                                result
                                    .tools
                                    .iter()
                                    .filter(|t| !allowed.contains(&t.name))
                                    .map(|t| t.name.clone()),
                            );
                        }
                        this.tested = Some(result);
                        this.needs_client = false;
                    }
                    Ok(Outcome::Next(next)) => {
                        McpChecks::from_form(&next, window, cx);
                        this.closed = true;
                        window.close_dialog(cx);
                        with_workspace(window, cx);
                    }
                    Ok(_) => {
                        this.closed = true;
                        window.close_dialog(cx);
                        with_workspace(window, cx);
                    }
                    Err(e) if e == oauth::NEEDS_CLIENT => {
                        this.known_url = Some(text(&this.url, cx));
                        this.needs_client = true;
                        this.auth = Auth::Own;
                        this.id.focus_handle(cx).focus(window, cx);
                    }
                    Err(e) => this.error = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_save(cx) {
            return;
        }
        match self.kind.clone() {
            FormKind::Mcp { .. } | FormKind::McpEdit(_) => {
                let Some(tested) = self.tested.take() else {
                    return;
                };
                let options = super::super::McpOptions {
                    agents: (!self.all_agents).then(|| self.agents.clone()),
                    manual: self.scope_index > self.projects.len(),
                    ..Default::default()
                };
                let blocked = self.blocked.clone();
                let cancel = self.cancel_token.clone();
                self.job(true, window, cx, move || {
                    tested.test.save(
                        &root(),
                        tested.tools,
                        tested.credential,
                        Some((options, blocked)),
                        &cancel,
                    )
                });
            }
            FormKind::McpClient(server) => {
                let id = text(&self.id, cx).trim().to_owned();
                let redirect = text(&self.redirect, cx);
                let value = text(&self.secret, cx);
                let keep = self.keepable(cx) && !self.drop_key && value.is_empty();
                self.job(true, window, cx, move || {
                    let value = if keep {
                        let Transport::Http { url } = &server.transport else {
                            return Err("OAuth 需要网址".into());
                        };
                        oauth::Binding::new(
                            &root(),
                            &server.name,
                            url,
                            server.oauth_client.as_ref(),
                        )?
                        .secret()?
                    } else {
                        (!value.is_empty()).then_some(value)
                    };
                    oauth::replace_client(
                        &root(),
                        &server,
                        Some((&id, &redirect, value.as_deref())),
                    )?;
                    Ok(Outcome::Done)
                });
            }
            FormKind::McpAuto(server) => self.job(true, window, cx, move || {
                oauth::replace_client(&root(), &server, None)?;
                Ok(Outcome::Done)
            }),
            _ => {}
        }
    }
}

fn small(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id)
        .outline()
        .h(px(28.))
        .px(px(9.))
        .rounded(px(7.))
        .text_size(px(12.5))
        .label(label)
}
fn segment(id: &'static str, label: &'static str, selected: bool) -> Button {
    Button::new(id)
        .ghost()
        .h(px(26.))
        .px(px(9.))
        .rounded(px(7.))
        .text_size(px(12.5))
        .when(selected, |b| b.bg(color(theme::RAISED_2)))
        .label(label)
}
pub(super) fn rail() -> Div {
    h_flex()
        .flex_none()
        .self_start()
        .p(px(2.))
        .rounded(px(9.))
        .bg(color(theme::DIALOG_FIELD))
        .border_1()
        .border_color(color(theme::LINE))
}
impl McpDialog {
    fn client_fields(&self, window: &Window, cx: &Context<Self>) -> Div {
        let keep = self.keepable(cx);
        let redirect = text(&self.redirect, cx);
        let redirect_error = oauth::callback_url(&redirect).err();
        let mono = crate::timeline::mono(cx);
        let focused = |field: &Entity<InputState>| field.focus_handle(cx).is_focused(window);
        let edit = |state: &Entity<InputState>, name: &'static str| {
            Input::new(state)
                .appearance(false)
                .h(px(34.))
                .px_0()
                .font_family(mono.clone())
                .text_size(px(12.5))
                .aria_label(name)
        };
        let label = |name: &'static str, aside: Option<&'static str>| {
            h_flex()
                .flex_wrap()
                .gap(px(6.))
                .text_size(px(12.5))
                .line_height(px(17.5))
                .text_color(color(theme::MUTED))
                .child(name)
                .when_some(aside, |row, aside| {
                    row.child(div().text_color(color(theme::FAINT)).child(aside))
                })
        };
        let col = || v_flex().flex_1().min_w_0().gap(px(6.));
        let id = col().child(label("客户端 ID", None)).child(
            dialog_style::field_box(focused(&self.id), false).child(edit(&self.id, "客户端 ID")),
        );
        let secret = col()
            .child(label("客户端密钥", (!keep).then_some("公共客户端留空")))
            .child(
                dialog_style::field_box(focused(&self.secret), false)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(edit(&self.secret, "客户端密钥").disabled(self.drop_key)),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .gap(px(4.))
                            .text_size(px(11.5))
                            .text_color(color(theme::FAINT))
                            .child(Icon::new(IconName::Lock).size(px(11.)))
                            .child("钥匙串"),
                    ),
            )
            .when(keep, |col| {
                col.child(
                    h_flex()
                        .flex_wrap()
                        .gap(px(8.))
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .text_color(color(theme::FAINT))
                        .child(if self.drop_key {
                            "保存后删除已存的密钥，按公共客户端登录"
                        } else {
                            "密钥已存在钥匙串"
                        })
                        .child(
                            Button::new("mcp-clear-key")
                                .ghost()
                                .p_0()
                                .h(px(17.))
                                .text_size(px(12.))
                                .text_color(color(theme::ACCENT_TEXT))
                                .label(if self.drop_key {
                                    "恢复"
                                } else {
                                    "不用密钥"
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.reset();
                                    this.drop_key = !this.drop_key;
                                    this.secret.update(cx, |s, cx| s.set_value("", window, cx));
                                    this.update_hint(window, cx);
                                    cx.notify();
                                })),
                        ),
                )
            })
            .when(!keep && self.old().is_some_and(|c| c.has_secret), |col| {
                col.child(dim("换了客户端 ID，原来的密钥不会沿用").text_color(color(theme::FAINT)))
            });
        let narrow = window.viewport_size().width <= px(720.);
        let fields = if narrow {
            v_flex().gap(px(16.))
        } else {
            h_flex().items_start().gap(px(12.))
        };
        let callback = dialog_style::field_box(focused(&self.redirect), false)
            .flex_1()
            .min_w_0()
            .child(edit(&self.redirect, "回调地址").w_full());
        v_flex()
            .gap(px(16.))
            .child(fields.child(id).child(secret))
            .child(
                v_flex()
                    .gap(px(6.))
                    .child(label(
                        "回调地址",
                        Some("填写在服务方登记的完整本机 HTTP 地址"),
                    ))
                    .child(
                        h_flex().gap(px(8.)).child(callback).child(
                            small("mcp-copy-callback", "复制")
                                .h(px(26.))
                                .icon(IconName::Copy)
                                .disabled(redirect_error.is_some())
                                .on_click(cx.listener(move |_, _, window, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        redirect.clone(),
                                    ));
                                    window.push_notification("已复制回调地址", cx);
                                })),
                        ),
                    )
                    .when_some(redirect_error, |col, error| {
                        col.child(dim(error).text_color(color(theme::RED)))
                    }),
            )
    }
    fn choose_auth(&mut self, auth: Auth, window: &mut Window, cx: &mut Context<Self>) {
        self.reset();
        self.auth = auth;
        self.needs_client =
            auth != Auth::Header && self.known_url.as_deref() == Some(text(&self.url, cx).as_str());
        if auth == Auth::Own && self.needs_client {
            self.id.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }
    fn add_fields(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let input = |state: &Entity<InputState>, label: &'static str| {
            dialog_style::field_box(state.focus_handle(cx).is_focused(window), false)
                .min_w_0()
                .child(
                    Input::new(state)
                        .appearance(false)
                        .px_0()
                        .aria_label(label)
                        .when(label != "名称", |e| {
                            e.font_family(crate::timeline::mono(cx)).text_size(px(12.5))
                        }),
                )
        };
        let mut modes = rail();
        for (http, label, id) in [(false, "本机命令", "mcp-stdio"), (true, "网址", "mcp-http")]
        {
            modes = modes.child(segment(id, label, http == self.http).on_click(cx.listener(
                move |this, _, window, cx| {
                    if this.http != http {
                        this.reset();
                        this.http = http;
                        this.pair_subscriptions.clear();
                        this.pairs.clear();
                        this.add_pair(window, cx);
                        this.needs_client = false;
                        cx.notify();
                    }
                },
            )));
        }
        let mut choices = vec!["所有项目".to_owned()];
        choices.extend(self.projects.iter().map(|(name, _)| name.clone()));
        choices.push("只在手动开启时".into());
        let current = self.scope_index;
        let view = cx.entity().downgrade();
        let scope = Button::new("mcp-scope")
            .outline()
            .w_full()
            .h(px(36.))
            .rounded(px(10.))
            .px(px(12.))
            .bg(color(theme::DIALOG_FIELD))
            .text_size(px(13.5))
            .label(choices[current].clone())
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                for (i, label) in choices.iter().enumerate() {
                    let view = view.clone();
                    let label = label.clone();
                    menu = menu.item(
                        PopupMenuItem::element({
                            let label = label.clone();
                            move |_, _| div().child(label.clone())
                        })
                        .accessibility_label(label)
                        .checked(i == current)
                        .on_click(move |_, _, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.scope_index = i;
                                this.reset();
                                cx.notify();
                            });
                        }),
                    );
                }
                menu
            });
        let mut body = v_flex().gap(px(16.)).child(line("怎么连接", modes)).child(
            (if window.viewport_size().width <= px(720.) {
                v_flex()
            } else {
                h_flex()
            })
            .gap(px(12.))
            .child(line("名称", input(&self.name, "名称")))
            .child(line("默认在哪些项目里开启", scope)),
        );
        if self.http {
            let mut auth = rail();
            for (method, label, id) in [
                (Auth::Auto, "自动", "mcp-auth-auto"),
                (Auth::Own, "自己的 OAuth 客户端", "mcp-auth-own"),
                (Auth::Header, "请求头", "mcp-auth-header"),
            ] {
                auth = auth.child(segment(id, label, self.auth == method).on_click(
                    cx.listener(move |this, _, window, cx| this.choose_auth(method, window, cx)),
                ));
            }
            body = body
                .child(line("网址", input(&self.url, "网址")))
                .child(line(
                    "认证方式",
                    v_flex().gap(px(5.)).child(auth).child(dim(match self.auth {
                        Auth::Auto => "需要 OAuth 时，测试会打开浏览器登录，并自动注册客户端",
                        Auth::Own => "服务不支持自动注册，或组织要求用登记过的客户端时选这项",
                        Auth::Header => "适合固定的 API 令牌，不走 OAuth 登录",
                    })),
                ));
            if self.auth == Auth::Own {
                body = body.child(self.client_fields(window, cx));
            }
        } else {
            body = body.child(line(
                "命令",
                v_flex()
                    .gap(px(6.))
                    .child(input(&self.command, "命令"))
                    .child(
                        dim("按空格拆成参数直接启动，不经过 shell").text_color(color(theme::FAINT)),
                    ),
            ));
        }
        if !self.http || self.auth == Auth::Header {
            let label = if self.http {
                "请求头"
            } else {
                "环境变量"
            };
            let mut pairs = v_flex().gap(px(6.));
            for (k, v) in &self.pairs {
                pairs = pairs.child(
                    h_flex()
                        .gap(px(6.))
                        .child(input(k, label).flex_none().w(px(150.)))
                        .child(input(v, "值").flex_1())
                        .child(
                            h_flex()
                                .flex_none()
                                .gap(px(4.))
                                .text_color(color(theme::FAINT))
                                .text_size(px(11.5))
                                .child(Icon::new(IconName::Lock).size(px(11.)))
                                .child("钥匙串"),
                        ),
                );
            }
            body = body.child(labeled(
                label,
                Some(
                    if matches!(&self.kind, FormKind::McpEdit(m) if m.secret_name.is_some()) {
                        "原连接留空沿用已存密钥，填写后整组替换"
                    } else {
                        "值存进钥匙串，Agent 看不到"
                    },
                ),
                pairs.child(
                    Button::new("mcp-add-kv")
                        .ghost()
                        .w_full()
                        .h(px(40.))
                        .rounded(px(0.))
                        .px(px(12.))
                        .border_t_1()
                        .border_color(color(theme::LINE_SOFT))
                        .accessibility_label("再加一个")
                        .child(
                            h_flex()
                                .w_full()
                                .gap(px(8.))
                                .text_size(px(13.))
                                .text_color(color(theme::MUTED))
                                .child(Icon::new(IconName::Plus).size(px(14.)))
                                .child("再加一个"),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.add_pair(window, cx);
                            if let Some((key, _)) = this.pairs.last() {
                                key.focus_handle(cx).focus(window, cx);
                            }
                            cx.notify();
                        })),
                ),
            ));
        }
        let mut agents = h_flex().flex_wrap().gap(px(6.));
        for agent in AgentKind::all() {
            let host = cx.global::<AgentHost>();
            if host.get(agent).binary.is_none() {
                continue;
            }
            let id = agent.descriptor().id;
            let checked = self.agents.contains(id);
            let enabled = host.usable(agent);
            let why = (!enabled).then_some(host.get(agent).status.label());
            let toggle = move |this: &mut Self, cx: &mut Context<Self>| {
                if !this.agents.remove(id) {
                    this.agents.insert(id.into());
                }
                cx.notify();
            };
            agents = agents.child(
                dialog_style::agent_check(format!("mcp-agent-{id}"), agent, checked, enabled, why)
                    .when(enabled, |chip| {
                        chip.on_click(cx.listener(move |this, _, _, cx| toggle(this, cx)))
                    }),
            );
        }
        let mut agent_scope = rail();
        for (all, label, id) in [
            (true, "所有 Agent", "mcp-agent-all"),
            (false, "指定 Agent", "mcp-agent-some"),
        ] {
            agent_scope = agent_scope.child(segment(id, label, self.all_agents == all).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.all_agents = all;
                    cx.notify();
                }),
            ));
        }
        let agent_field = v_flex().gap(px(8.)).child(agent_scope);
        let slot = v_flex()
            .id("mcp-agent-choices")
            .flex_none()
            .h(px(74.))
            .overflow_y_scroll();
        let agent_field =
            if self.all_agents {
                agent_field.child(slot.child(
                    dim("以后新接入的 Agent 也会使用这个服务").text_color(color(theme::FAINT)),
                ))
            } else {
                agent_field.child(slot.child(agents.flex_none()))
            };
        let needs = self.needs_client && self.auth == Auth::Auto;
        let (hint, label) = if self.waiting {
            ("等待浏览器完成 OAuth 登录…".to_owned(), "测试并登录")
        } else if self.busy {
            ("正在启动并读取工具列表…".into(), "测试并读取工具")
        } else if let Some(error) = &self.error {
            (error.clone(), "重试")
        } else if let Some(t) = &self.tested {
            (
                format!(
                    "找到 {} 个工具 · {} 个只读 · 已开放 {} 个",
                    t.tools.len(),
                    t.tools.iter().filter(|tool| tool.read_only).count(),
                    t.tools
                        .iter()
                        .filter(|tool| !self.blocked.contains(&tool.name))
                        .count()
                ),
                "重新读取",
            )
        } else if needs {
            (
                "这个服务不支持自动注册客户端，需要改用你在服务方创建的 OAuth 客户端".into(),
                "改用自己的客户端",
            )
        } else if self.needs_client {
            (
                "这个服务不支持自动注册客户端。在上方填好你在服务方创建的 OAuth 客户端，再测试"
                    .into(),
                "测试并登录",
            )
        } else {
            (
                "测试会启动一次服务并读取工具列表，不调用任何工具".into(),
                "测试并读取工具",
            )
        };
        let mut results = v_flex()
            .rounded(px(9.))
            .border_1()
            .border_color(color(theme::LINE))
            .bg(color(theme::DIALOG_FIELD))
            .child(
                h_flex()
                    .gap(px(8.))
                    .px(px(9.))
                    .py(px(6.))
                    .child(
                        dim(hint)
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.5))
                            .when(self.error.is_some(), |v| v.text_color(color(theme::RED)))
                            .when(self.needs_client, |v| {
                                v.text_color(color(theme::ACCENT_TEXT))
                            })
                            .when(self.tested.is_some(), |v| v.text_color(color(theme::GREEN))),
                    )
                    .when(!self.busy, |row| {
                        row.child(
                            small("mcp-test", label)
                                .h(px(26.))
                                .when(self.tested.is_some(), |b| b.icon(IconName::RefreshCw))
                                .when(
                                    !self.needs_client
                                        && self.tested.is_none()
                                        && self.error.is_none(),
                                    |b| b.icon(IconName::Zap),
                                )
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if needs {
                                        this.choose_auth(Auth::Own, window, cx)
                                    } else {
                                        this.test(window, cx)
                                    }
                                })),
                        )
                    }),
            );
        if let Some(tested) = &self.tested {
            for tool in &tested.tools {
                let name = &tool.name;
                let key = name.clone();
                let enabled = !self.blocked.contains(name);
                results = results.child(
                    h_flex()
                        .border_t_1()
                        .border_color(color(theme::LINE))
                        .px(px(12.))
                        .min_h(px(42.))
                        .py(px(6.))
                        .gap(px(12.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .font_family(crate::timeline::mono(cx))
                                .when(!enabled, |t| t.opacity(0.5))
                                .child(name.clone()),
                        )
                        .when(window.viewport_size().width > px(720.), |row| {
                            row.child(
                                dim(tool.description.clone())
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .when(!enabled, |t| t.opacity(0.5)),
                            )
                        })
                        .child(
                            dim(if tool.read_only {
                                "只读"
                            } else {
                                "会改动"
                            })
                            .h(px(20.))
                            .px(px(7.))
                            .rounded(px(6.))
                            .line_height(px(20.))
                            .text_size(px(11.5))
                            .bg(theme::alpha(
                                if tool.read_only {
                                    theme::GREEN
                                } else {
                                    theme::ORANGE
                                },
                                0.1,
                            ))
                            .text_color(color(if tool.read_only {
                                theme::GREEN
                            } else {
                                theme::ORANGE
                            })),
                        )
                        .child(
                            Button::new(format!("mcp-tool-{name}"))
                                .ghost()
                                .p_0()
                                .accessibility_label(format!("开放工具 {name}"))
                                .child(crate::widgets::switch(enabled))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if !this.blocked.remove(&key) {
                                        this.blocked.insert(key.clone());
                                    }
                                    cx.notify();
                                })),
                        ),
                );
            }
        }
        body.child(line("给哪些 Agent 用", agent_field))
            .child(labeled(
                "工具",
                Some("没标只读的按会改动处理，只读模式下不开放"),
                results,
            ))
    }
}
impl Render for McpDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let add = matches!(self.kind, FormKind::Mcp { .. } | FormKind::McpEdit(_));
        let revert = matches!(self.kind, FormKind::McpAuto(_));
        let (title, icon, label, body) = match &self.kind {
            FormKind::McpEdit(_) => (
                "编辑 MCP 服务".into(),
                IconName::Server,
                "保存",
                self.add_fields(window, cx),
            ),
            FormKind::Mcp { .. } => (
                "添加 MCP 服务".into(),
                IconName::Server,
                "添加",
                self.add_fields(window, cx),
            ),
            FormKind::McpClient(server) => {
                let action = if self.old().is_some() {
                    "更换"
                } else {
                    "使用自己的"
                };
                let hint = format!(
                    "保存后，已保存的登录失效，下次用到 {} 时会打开浏览器重新登录",
                    server.name
                );
                let body = v_flex()
                    .gap(px(6.))
                    .child(self.client_fields(window, cx))
                    .child(
                        dim(hint)
                            .line_height(px(17.))
                            .text_color(color(theme::FAINT)),
                    );
                (
                    format!("{action} OAuth 客户端 · {}", server.name),
                    IconName::Key,
                    "保存",
                    body,
                )
            }
            FormKind::McpAuto(server) => {
                let client = server.oauth_client.as_ref();
                let key = if client.is_some_and(|c| c.has_secret) {
                    "客户端密钥和"
                } else {
                    ""
                };
                let id = client
                    .map(|c| c.client_id.chars().take(8).collect::<String>())
                    .unwrap_or_default();
                let detail = format!(
                    "会删除钥匙串里的{key}已保存的登录，不再保留客户端 ID {id}。下次用到 {} 时会打开浏览器重新登录。",
                    server.name
                );
                let body = v_flex().child(dim(detail).text_size(px(13.)).line_height(px(21.5)));
                (
                    format!("把 {} 改回自动注册？", server.name),
                    IconName::Trash,
                    "改回自动注册",
                    body,
                )
            }
            _ => unreachable!(),
        };
        let valid = self.can_save(cx);
        let save = dialog_style::button(
            "mcp-submit",
            if revert { Look::Destroy } else { Look::Primary },
            valid,
        )
        .aria_label(label)
        .tab_stop(valid)
        .when(!valid && !revert, |b| {
            b.opacity(1.)
                .border_color(gpui_kit::transparent_black())
                .bg(theme::alpha(theme::ACCENT, 0.4))
                .text_color(color(theme::ACCENT_INK))
        })
        .when(revert, |b| b.child(label))
        .when(!revert, |b| b.child(dialog_style::shortcut(label)))
        .when(valid, |b| {
            b.on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)))
                .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                    if matches!(e.keystroke.key.as_str(), "enter" | "space") {
                        cx.stop_propagation();
                        this.submit(window, cx);
                    }
                }))
        });
        v_flex()
            .id("mcp-auth-dialog")
            .test_support()
            .role(if revert {
                Role::AlertDialog
            } else {
                Role::Dialog
            })
            .aria_label(title.clone())
            .track_focus(&self.focus)
            .text_color(color(theme::TEXT))
            .on_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| {
                if !revert && e.keystroke.modifiers.platform && e.keystroke.key == "enter" {
                    cx.stop_propagation();
                    this.submit(window, cx);
                }
            }))
            .child(
                h_flex()
                    .px(px(18.))
                    .pt(px(18.))
                    .pb(px(if revert { 8. } else { 16. }))
                    .line_height(px(20.))
                    .gap(px(8.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(15.))
                    .child(
                        Icon::new(icon)
                            .size(px(16.))
                            .when(revert, |i| i.text_color(color(theme::RED))),
                    )
                    .child(title),
            )
            .child(
                v_flex()
                    .id("mcp-body")
                    .max_h((window.viewport_size().height - px(152.)).max(px(80.)))
                    .overflow_y_scroll()
                    .px(px(18.))
                    .pb(px(if revert { 0. } else { 2. }))
                    .child(body)
                    .when(!add, |v| {
                        v.children(
                            self.error
                                .clone()
                                .map(|s| dim(s).text_color(color(theme::RED))),
                        )
                    }),
            )
            .child(
                h_flex()
                    .justify_end()
                    .flex_wrap()
                    .gap(px(8.))
                    .px(px(18.))
                    .pt(px(14.))
                    .pb(px(16.))
                    .when(!revert, |f| {
                        f.border_t_1().border_color(color(theme::LINE_SOFT))
                    })
                    .when(add, |f| {
                        f.child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(6.))
                                .text_size(px(12.))
                                .text_color(color(theme::FAINT))
                                .child(Icon::new(IconName::ShieldCheck).size(px(14.)))
                                .child("不写 Agent 的配置文件 · 密钥存进钥匙串"),
                        )
                    })
                    .child(
                        dialog_style::button("mcp-cancel", Look::Plain, !self.saving)
                            .child("取消")
                            .aria_label("取消")
                            .tab_stop(!self.saving)
                            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                                if matches!(e.keystroke.key.as_str(), "enter" | "space") {
                                    cx.stop_propagation();
                                    if this.cancel() {
                                        window.close_dialog(cx);
                                    }
                                }
                            }))
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.cancel() {
                                    window.close_dialog(cx);
                                }
                            })),
                    )
                    .child(save),
            )
    }
}
