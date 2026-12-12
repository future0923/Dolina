//! Settings → 模型. A provider is an endpoint plus a key, with the models it serves. Agents read
//! providers from their own config files, and this page edits those files in place through
//! `model_config`. Official sign-ins (ChatGPT, pi `/login`, OpenCode) stay with the agents.
use gpui_kit::TestSupportExt as _;

pub(crate) mod dialogs;
pub(crate) mod menu;

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use agent_core::{Effort, ModelInfo};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{ActiveTheme as _, Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, ClipboardItem, Context, Div, ElementId, Entity, FocusHandle, Focusable as _, FontWeight,
    HighlightStyle, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Render, Role, ScrollHandle, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled as _, StyledText, Subscription, Task, Window, div, point, px, relative,
};

use crate::agents::{self, AgentKind};
use crate::host::{AgentHost, AgentStatus};
use crate::model_config::{self as config, Api, CodexRoute, KeyState, Paths, Provider, ProviderModel, Snapshot};
use crate::pane::{self, PickerView, effort_label};
use crate::theme::{self, Tone, alpha, color};
use crate::widgets::{Trigger, running_label, switch};
use crate::workspace::Workspace;

use menu::{Entry, Highlight, Item, action_menu};

pub(super) const CARD: Tone = Tone::new(0x1a1a1c, 0xffffff);
const CARD_LINE: Tone = Tone::new(0x242427, 0xdcdce2);
pub(super) const LIST: Tone = Tone::new(0x161618, 0xffffff);
const GROUP_HEAD: Tone = Tone::new(0x1c1c1f, 0xf6f6f8);
const MAGPIE_MARK: (u32, u32) = (0x3d3322, 0xf2c66d);
const MARKS: [(u32, u32); 5] = [(0x28344a, 0x9fb8ef), (0x3b2d45, 0xd6b3ef), (0x2d3f3a, 0xa7dcc7), (0x45322b, 0xf0b99b), (0x3a3a2a, 0xe2dc9a)];
const HEAD_HEIGHT: f32 = 32.;
const ROW_HEIGHT: f32 = 48.;
/// Key context of this page's dialogs. It unbinds the dialog frame's bare-Enter confirm,
/// so Enter activates only the button the user tabbed to.
pub const DIALOG_CONTEXT: &str = "PeregrineModelDialog";
const LIST_MAX: f32 = 392.;
const FOLD: Duration = Duration::from_millis(220);
const PI_EFFORTS: [Effort; 5] = [Effort::Off, Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh];

// ---------------------------------------------------------------------------
// What the snapshot looks like on screen
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub(super) struct Badge {
    pub letter: SharedString,
    pub bg: Tone,
    pub fg: Tone,
}

impl Badge {
    fn pair(letter: impl Into<SharedString>, (bg, fg): (u32, u32)) -> Self {
        Self { letter: letter.into(), bg: Tone::new(bg, fg), fg: Tone::new(fg, bg) }
    }

    /// `.pm`: 16px with a 5px corner, 32px with 9px for a card.
    pub fn render(&self, size: f32) -> Div {
        let (radius, text) = match size as u32 {
            32.. => (9., 15.),
            16.. => (5., 10.5),
            _ => (3., 8.),
        };
        div().size(px(size)).flex_none().rounded(px(radius)).flex().items_center().justify_center().bg(color(self.bg))
            .text_color(color(self.fg)).text_size(px(text)).font_weight(FontWeight::SEMIBOLD).line_height(px(text)).child(self.letter.clone())
    }
}

#[derive(Clone)]
struct Group {
    key: String,
    label: String,
    badge: Badge,
}

/// One agent reading a provider: which API it speaks and, for a gateway, which group it uses.
struct Use {
    agent: AgentKind,
    api: Api,
    only: Option<String>,
}

fn info(provider: &Provider, model: &ProviderModel) -> ModelInfo {
    ModelInfo {
        id: model.id.clone(),
        name: model.name.clone(),
        provider: provider.id.clone(),
        input_modalities: if model.image { vec!["text".into(), "image".into()] } else { vec!["text".into()] },
        reasoning: model.reasoning,
        context_window: model.context_window,
        ..Default::default()
    }
}

fn display_name(provider: &Provider, model: &ProviderModel) -> String {
    pane::model_display_name(&info(provider, model))
}

fn is_free(provider: &Provider, model: &ProviderModel) -> bool {
    pane::is_free_model(&info(provider, model)) || model.price == Some((0., 0.))
}

fn group_key(provider: &Provider, model: &ProviderModel) -> String {
    match model.id.split_once('/') {
        Some((prefix, _)) if provider.managed => prefix.to_owned(),
        _ => provider.id.clone(),
    }
}

fn first_letter(name: &str) -> String {
    name.trim().chars().next().map(|letter| letter.to_uppercase().to_string()).unwrap_or_else(|| "·".into())
}

/// Custom providers take the next color in line; the gateway keeps magpie's amber.
fn provider_badge(snapshot: &Snapshot, provider: &Provider) -> Badge {
    if provider.managed {
        return Badge::pair(first_letter(&provider.name), MAGPIE_MARK);
    }
    let index = snapshot.providers.iter().filter(|other| !other.managed).position(|other| other.id == provider.id).unwrap_or(0);
    Badge::pair(first_letter(&provider.name), MARKS[index % MARKS.len()])
}

fn groups(snapshot: &Snapshot, provider: &Provider) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for model in &provider.models {
        let key = group_key(provider, model);
        if groups.iter().any(|group| group.key == key) { continue; }
        let group = if key == provider.id {
            Group { label: provider.name.clone(), badge: provider_badge(snapshot, provider), key }
        } else {
            let label = pane::model_source(&info(provider, model));
            let (letter, bg, fg) = pane::group_badge(&key, &label);
            Group { badge: Badge { letter: letter.into(), bg, fg }, label, key }
        };
        groups.push(group);
    }
    groups
}

fn uses(provider: &Provider) -> Vec<Use> {
    let mut uses = Vec::new();
    if provider.pi { uses.push(Use { agent: AgentKind::Pi, api: provider.api, only: None }); }
    if let Some(route) = provider.codex {
        let codex_group = provider.managed && route == CodexRoute::BaseUrl
            && provider.models.iter().any(|model| group_key(provider, model) == "codex");
        uses.push(Use { agent: AgentKind::Codex, api: Api::Responses, only: codex_group.then(|| "codex".into()) });
    }
    uses
}

fn files(paths: &Paths, agents: impl IntoIterator<Item = AgentKind>) -> String {
    let mut out: Vec<String> = Vec::new();
    for agent in agents {
        let file = match agent {
            AgentKind::Pi => paths.show(&paths.pi_models()),
            AgentKind::Codex => paths.show(&paths.codex_config()),
            AgentKind::OpenCode | AgentKind::Claude | AgentKind::Gemini | AgentKind::Plugin(_) => continue,
        };
        if !out.contains(&file) { out.push(file); }
    }
    out.join("、")
}

fn default_file(paths: &Paths, agent: AgentKind) -> String {
    match agent {
        AgentKind::Pi => paths.show(&paths.pi_settings()),
        AgentKind::Codex => paths.show(&paths.codex_config()),
        AgentKind::OpenCode => paths.show(&paths.opencode_config()),
        AgentKind::Claude => paths.show(&paths.claude_settings()),
        AgentKind::Gemini => "Gemini CLI 设置".into(),
        AgentKind::Plugin(entry) => format!("{} 自己的设置", entry.setup.name),
    }
}

fn compact_count(tokens: u64) -> String {
    pane::format_context_window(tokens)
}

fn money(value: f64) -> String {
    if value >= 10. { return format!("${}", value.round()); }
    let text = format!("{value:.2}");
    format!("${}", text.trim_end_matches('0').trim_end_matches('.'))
}

fn price(provider: &Provider, model: &ProviderModel) -> Option<String> {
    if is_free(provider, model) { return None; }
    Some(model.price.map_or_else(|| "—".into(), |(input, output)| format!("{} / {}", money(input), money(output))))
}

fn when_read(time: SystemTime) -> String {
    let local: chrono::DateTime<chrono::Local> = time.into();
    if local.date_naive() == chrono::Local::now().date_naive() { local.format("今天 %H:%M").to_string() } else { local.format("%-m 月 %-d 日 %H:%M").to_string() }
}

// ---------------------------------------------------------------------------
// Page state
// ---------------------------------------------------------------------------

enum Probe {
    Testing,
    Ok,
    Failed(String),
}

struct Card {
    open: bool,
    changed: Option<Instant>,
    height: Rc<Cell<f32>>,
    group: Option<String>,
    search: Entity<InputState>,
    scroll: ScrollHandle,
    _search: Subscription,
}

struct Picker {
    agent: Option<AgentKind>,
    search: Entity<InputState>,
    group: Option<String>,
    scroll: ScrollHandle,
    highlight: Option<(String, String)>,
    effort: Option<Effort>,
}

pub struct ModelsPage {
    paths: Paths,
    snapshot: Snapshot,
    opencode_default: Option<String>,
    loaded: bool,
    reading: bool,
    read_at: Option<Instant>,
    how: bool,
    cards: HashMap<String, Card>,
    probes: HashMap<String, Probe>,
    picker: Picker,
    menu_focus: FocusHandle,
    highlight: Highlight,
    focus: FocusHandle,
    watch: Option<Task<()>>,
    opening: Option<String>,
    _picker: Subscription,
}

impl ModelsPage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::with_paths(Paths::detect(), window, cx)
    }

    pub fn with_paths(paths: Paths, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索模型名称或 ID…"));
        let subscription = cx.subscribe_in(&search, window, |this, _, event, window, cx| match event {
            InputEvent::PressEnter { .. } => this.choose_highlighted(window, cx),
            InputEvent::Change => {
                this.picker.highlight = None;
                this.picker.scroll.set_offset(point(px(0.), px(0.)));
                cx.notify();
            }
            _ => {}
        });
        let mut page = Self {
            paths,
            snapshot: Snapshot::default(),
            opencode_default: None,
            loaded: false,
            reading: false,
            read_at: None,
            how: true,
            cards: HashMap::new(),
            probes: HashMap::new(),
            picker: Picker { agent: None, search, group: None, scroll: ScrollHandle::new(), highlight: None, effort: None },
            menu_focus: cx.focus_handle(),
            highlight: Highlight::default(),
            focus: cx.focus_handle(),
            watch: None,
            opening: None,
            _picker: subscription,
        };
        page.reload(true, false, window, cx);
        page
    }

    /// Reads every config file again. `test` also checks each provider's connection.
    fn reload(&mut self, test: bool, announce: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.reading = true;
        cx.notify();
        let paths = self.paths.clone();
        cx.spawn_in(window, async move |this, cx| {
            let (snapshot, opencode) = cx.background_spawn(async move {
                let snapshot = config::read(&paths);
                let opencode = config::opencode_default(&paths);
                (snapshot, opencode)
            }).await;
            this.update_in(cx, |this, window, cx| {
                this.apply(snapshot, opencode, window, cx);
                if test {
                    let ids: Vec<String> = this.snapshot.providers.iter().map(|provider| provider.id.clone()).collect();
                    for id in ids { this.test(&id, false, window, cx); }
                }
                if announce { window.push_notification("已重新读取 Pi、Codex 和 OpenCode 的配置", cx); }
            }).ok();
        }).detach();
    }

    fn apply(&mut self, snapshot: Snapshot, opencode: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let first = !self.loaded;
        for provider in &snapshot.providers {
            if self.cards.contains_key(&provider.id) { continue; }
            let search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索模型名或 ID"));
            let subscription = cx.subscribe(&search, |_, _, event: &InputEvent, cx| if matches!(event, InputEvent::Change) { cx.notify() });
            let open = (first && (provider.managed || snapshot.providers.len() == 1)) || self.opening.as_deref() == Some(provider.id.as_str());
            self.cards.insert(provider.id.clone(), Card {
                open, changed: None, height: Rc::new(Cell::new(0.)), group: None, search, scroll: ScrollHandle::new(), _search: subscription,
            });
        }
        self.opening = None;
        self.cards.retain(|id, _| snapshot.providers.iter().any(|provider| &provider.id == id));
        self.probes.retain(|id, _| snapshot.providers.iter().any(|provider| &provider.id == id));
        if !snapshot.errors.is_empty() { window.push_notification(snapshot.errors.join("\n"), cx); }
        self.snapshot = snapshot;
        self.opencode_default = opencode;
        self.loaded = true;
        self.reading = false;
        self.read_at = Some(Instant::now());
        cx.notify();
    }

    fn provider(&self, id: &str) -> Option<&Provider> {
        self.snapshot.providers.iter().find(|provider| provider.id == id)
    }

    fn test(&mut self, id: &str, announce: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(provider) = self.provider(id).cloned() else { return };
        if matches!(self.probes.get(id), Some(Probe::Testing)) && announce { return; }
        self.probes.insert(provider.id.clone(), Probe::Testing);
        cx.notify();
        let paths = self.paths.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn({
                let provider = provider.clone();
                async move { config::test_provider(&paths, &provider) }
            }).await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(fetched) => {
                        this.probes.insert(provider.id.clone(), Probe::Ok);
                        if announce { window.push_notification(format!("{} 连接正常 · {} ms", provider.name, fetched.elapsed.as_millis()), cx); }
                    }
                    Err(error) => {
                        if announce { window.push_notification(format!("{}：{}", provider.name, error.message), cx); }
                        this.probes.insert(provider.id.clone(), Probe::Failed(error.message));
                    }
                }
                cx.notify();
            }).ok();
        }).detach();
    }

    /// After any write: read the files again and let the agents reload their catalogs.
    pub(super) fn written(&mut self, open: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = open {
            if let Some(card) = self.cards.get_mut(&id) { card.open = true; }
            else { self.pending_open(id); }
        }
        self.reload(false, false, window, cx);
        Workspace::with_global(window, cx, |workspace, window, cx| workspace.probe_agents(window, cx));
    }

    fn pending_open(&mut self, id: String) {
        // Cards are created when the next read lands; remember to open this one.
        self.cards.retain(|key, _| *key != id);
        self.opening = Some(id);
    }

    fn toggle(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(card) = self.cards.get_mut(id) {
            card.open = !card.open;
            card.changed = (!cx.reduce_motion()).then(Instant::now);
            cx.notify();
        }
    }

    fn default_agents(&self, provider: &Provider, model: &ProviderModel) -> Vec<AgentKind> {
        let mut agents = Vec::new();
        let pi = &self.snapshot.pi_default;
        if provider.pi && pi.provider.as_deref() == Some(provider.id.as_str()) && pi.model.as_deref() == Some(model.id.as_str()) {
            agents.push(AgentKind::Pi);
        }
        if let (Some(codex), Some(route)) = (self.snapshot.codex_default.model.as_deref(), uses(provider).into_iter().find(|entry| entry.agent == AgentKind::Codex)) {
            let in_group = route.only.as_ref().is_none_or(|group| *group == group_key(provider, model));
            if in_group && (model.id == codex || model.id == format!("codex/{codex}")) { agents.push(AgentKind::Codex); }
        }
        agents
    }

    fn every_default(&self) -> Vec<String> {
        let mut ids = Vec::new();
        for provider in &self.snapshot.providers {
            for model in &provider.models {
                if !self.default_agents(provider, model).is_empty() { ids.push(model.id.clone()); }
            }
        }
        ids
    }

    fn set_shown(&mut self, provider: &str, id: &str, shown: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !shown && let Some(provider) = self.provider(provider) && let Some(model) = provider.models.iter().find(|model| model.id == id) {
            let agents = self.default_agents(provider, model);
            if !agents.is_empty() {
                let names: Vec<&str> = agents.iter().map(|agent| agent.setup().name).collect();
                window.push_notification(format!("{} 是 {} 的新对话默认，先换一个默认再隐藏", display_name(provider, model), names.join("、")), cx);
                return;
            }
        }
        let result = cx.global_mut::<AgentHost>().set_hidden([id], !shown);
        if let Err(error) = result { window.push_notification(error, cx); }
        cx.notify();
    }

    fn set_group_shown(&mut self, provider: &str, group: &str, show: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(provider) = self.provider(provider) else { return };
        let keep = self.every_default();
        let label = groups(&self.snapshot, provider).into_iter().find(|entry| entry.key == group).map(|entry| entry.label).unwrap_or_default();
        let ids: Vec<String> = provider.models.iter().filter(|model| group_key(provider, model) == group)
            .filter(|model| show || !keep.contains(&model.id)).map(|model| model.id.clone()).collect();
        let result = cx.global_mut::<AgentHost>().set_hidden(ids.iter().map(String::as_str), !show);
        match result {
            Ok(()) => window.push_notification(format!("{label}：{}", if show { "全部显示在选择器里" } else { "已隐藏（新对话默认的模型保留）" }), cx),
            Err(error) => window.push_notification(error, cx),
        }
        cx.notify();
    }

    // --- New-chat defaults -------------------------------------------------

    fn current_default(&self, agent: AgentKind, cx: &App) -> Option<ModelInfo> {
        let runtime = cx.global::<AgentHost>().get(agent);
        let found = match agent {
            AgentKind::Pi => {
                let wanted = &self.snapshot.pi_default;
                runtime.models.iter().find(|model| Some(&model.provider) == wanted.provider.as_ref() && Some(&model.id) == wanted.model.as_ref())
            }
            AgentKind::Codex => runtime.models.iter().find(|model| Some(&model.id) == self.snapshot.codex_default.model.as_ref()),
            AgentKind::OpenCode => self.opencode_default.as_ref().and_then(|wanted| runtime.models.iter()
                .find(|model| format!("{}/{}", model.provider, model.id) == *wanted || model.id == *wanted)),
            AgentKind::Claude | AgentKind::Gemini | AgentKind::Plugin(_) => None,
        };
        found.cloned().or_else(|| runtime.default_model.clone())
    }

    fn current_effort(&self, agent: AgentKind, cx: &App) -> Effort {
        let saved = match agent {
            AgentKind::Pi => self.snapshot.pi_default.effort,
            AgentKind::Codex => self.snapshot.codex_default.effort,
            AgentKind::OpenCode | AgentKind::Claude | AgentKind::Gemini | AgentKind::Plugin(_) => None,
        };
        self.picker.effort.filter(|_| self.picker.agent == Some(agent)).or(saved)
            .or(cx.global::<AgentHost>().get(agent).default_effort).unwrap_or(Effort::Medium)
    }

    fn efforts(&self, agent: AgentKind, cx: &App) -> Vec<Effort> {
        if agent == AgentKind::Pi { return PI_EFFORTS.to_vec(); }
        self.current_default(agent, cx).map(|model| model.supported_efforts).filter(|efforts| !efforts.is_empty())
            .unwrap_or_else(|| if agent == AgentKind::Codex { vec![Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh] } else { Vec::new() })
    }

    fn picker_models(&self, agent: AgentKind, cx: &App) -> Vec<ModelInfo> {
        let current = self.current_default(agent, cx).map(|model| pane::model_key(&model));
        let host = cx.global::<AgentHost>();
        pane::listed_models(&host.get(agent).models, host.hidden_models(), current.as_ref())
    }

    fn set_picker(&mut self, agent: Option<AgentKind>, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.agent == agent { return; }
        self.picker.agent = agent;
        self.picker.effort = None;
        self.picker.highlight = None;
        if let Some(agent) = agent {
            let current = self.current_default(agent, cx);
            self.picker.group = current.as_ref().map(pane::model_group);
            self.picker.search.update(cx, |search, cx| search.set_value("", window, cx));
            let visible = pane::picker_models(&self.picker_models(agent, cx), self.picker.group.as_deref(), "");
            if let Some(position) = current.as_ref().and_then(|model| pane::highlighted_position(&visible, Some(&pane::model_key(model)))) {
                self.picker.scroll.scroll_to_item(pane::picker_row_index(&visible, position, self.picker.group.is_none()));
            }
        }
        cx.notify();
    }

    fn picker_visible(&self, cx: &App) -> Vec<ModelInfo> {
        let Some(agent) = self.picker.agent else { return Vec::new() };
        let query = self.picker.search.read(cx).value();
        pane::picker_models(&self.picker_models(agent, cx), self.picker.group.as_deref(), &query)
    }

    fn move_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        let visible = self.picker_visible(cx);
        if visible.is_empty() { return; }
        let position = pane::highlighted_position(&visible, self.picker.highlight.as_ref());
        let next = pane::move_selection(position, delta, visible.len());
        self.picker.highlight = Some(pane::model_key(&visible[next]));
        self.picker.scroll.scroll_to_item(pane::picker_row_index(&visible, next, self.picker.group.is_none()));
        cx.notify();
    }

    fn choose_highlighted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let visible = self.picker_visible(cx);
        let chosen = pane::highlighted_position(&visible, self.picker.highlight.as_ref()).and_then(|index| visible.get(index)).cloned();
        if let (Some(agent), Some(model)) = (self.picker.agent, chosen) { self.choose_default(agent, model, window, cx); }
    }

    fn choose_default(&mut self, agent: AgentKind, model: ModelInfo, window: &mut Window, cx: &mut Context<Self>) {
        let effort = self.picker.effort.filter(|_| self.picker.agent == Some(agent));
        let result = match agent {
            AgentKind::Pi => config::set_pi_default(&self.paths, Some((&model.provider, &model.id)), effort),
            AgentKind::Codex => config::set_codex_default(&self.paths, &model.id, effort, None),
            AgentKind::OpenCode => config::set_opencode_default(&self.paths, &if model.id.contains('/') { model.id.clone() } else { format!("{}/{}", model.provider, model.id) }),
            AgentKind::Claude => config::set_claude_default(&self.paths, &model.id),
            AgentKind::Gemini => Err("请在 Gemini CLI 中设置默认模型".into()),
            AgentKind::Plugin(entry) => Err(format!("请在 {} 中设置默认模型", entry.setup.name)),
        };
        self.picker.agent = None;
        match result {
            Ok(()) => {
                let _ = cx.global_mut::<AgentHost>().set_hidden([model.id.as_str()], false);
                let name = pane::model_display_name(&model);
                window.push_notification(format!("{} 新对话默认：{name}，已写入 {}", agent.setup().name, default_file(&self.paths, agent)), cx);
                self.written(None, window, cx);
            }
            Err(error) => window.push_notification(error, cx),
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn choose_effort(&mut self, agent: AgentKind, effort: Effort, window: &mut Window, cx: &mut Context<Self>) {
        self.picker.effort = Some(effort);
        let result = match (agent, self.current_default(agent, cx)) {
            (AgentKind::Pi, Some(model)) => config::set_pi_default(&self.paths, Some((&model.provider, &model.id)), Some(effort)),
            (AgentKind::Codex, Some(model)) => config::set_codex_default(&self.paths, &model.id, Some(effort), None),
            _ => Ok(()),
        };
        match result {
            Ok(()) => {
                match agent {
                    AgentKind::Pi => self.snapshot.pi_default.effort = Some(effort),
                    AgentKind::Codex => self.snapshot.codex_default.effort = Some(effort),
                    AgentKind::OpenCode | AgentKind::Claude | AgentKind::Gemini | AgentKind::Plugin(_) => {}
                }
                Workspace::with_global(window, cx, |workspace, window, cx| workspace.probe_agents(window, cx));
            }
            Err(error) => window.push_notification(error, cx),
        }
        cx.notify();
    }

    // --- Accounts and outside apps -----------------------------------------

    fn open_magpie(&self, window: &mut Window, cx: &mut App) {
        let opened = std::process::Command::new("/usr/bin/open").args(["-a", "magpie"]).status().map(|status| status.success()).unwrap_or(false);
        window.push_notification(if opened { "已打开 magpie.app，上游账号在它的「账号」页里加" } else { "没找到 magpie.app" }, cx);
    }

    fn login(&mut self, account: Account, window: &mut Window, cx: &mut Context<Self>) {
        let (command, done) = match account {
            Account::ChatGpt => ("codex login", "已在终端里运行 codex login，浏览器会打开 ChatGPT 登录页；登录完成后这里会自动刷新"),
            Account::Pi => ("pi", "已在终端里打开 Pi，输入 /login 选择服务"),
            Account::OpenCode => ("opencode auth login", "已在终端里运行 opencode auth login"),
            Account::Claude => ("claude auth login", "已在终端里运行 claude auth login"),
            Account::Gemini => ("gemini", "已在终端里打开 Gemini CLI"),
        };
        match crate::settings::install_in_terminal(command) {
            Ok(()) => {
                window.push_notification(done, cx);
                self.watch_accounts(window, cx);
            }
            Err(error) => window.push_notification(error, cx),
        }
    }

    /// After a sign-in starts in Terminal, notice when the agent saves it and refresh.
    fn watch_accounts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.snapshot.accounts.clone();
        let paths = self.paths.clone();
        self.watch = Some(cx.spawn_in(window, async move |this, cx| {
            for _ in 0..200 {
                cx.background_executor().timer(Duration::from_secs(3)).await;
                let paths = paths.clone();
                let now = cx.background_spawn(async move { config::read(&paths).accounts }).await;
                if now != before {
                    this.update_in(cx, |this, window, cx| this.written(None, window, cx)).ok();
                    return;
                }
            }
        }));
    }

    fn logout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let binary = cx.global::<AgentHost>().get(AgentKind::Codex).binary.clone();
        let Some(binary) = binary else {
            window.push_notification("没找到 codex 命令", cx);
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move {
                std::process::Command::new(binary).arg("logout").output().map_err(|error| error.to_string())
                    .and_then(|output| if output.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()) })
            }).await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(()) => window.push_notification("已退出 ChatGPT 账号", cx),
                    Err(error) => window.push_notification(format!("退出登录失败：{error}"), cx),
                }
                this.written(None, window, cx);
            }).ok();
        }).detach();
    }

    /// "Re-fetch models": a gateway is just read again; a custom provider is asked for its list,
    /// and any difference opens the editor so the user picks what to keep.
    fn sync(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(provider) = self.provider(id).cloned() else { return };
        if provider.managed {
            let before = provider.models.len();
            let paths = self.paths.clone();
            cx.spawn_in(window, async move |this, cx| {
                let snapshot = cx.background_spawn(async move { config::read(&paths) }).await;
                this.update_in(cx, |this, window, cx| {
                    let now = snapshot.providers.iter().find(|entry| entry.id == provider.id).map_or(0, |entry| entry.models.len());
                    let opencode = this.opencode_default.clone();
                    this.apply(snapshot, opencode, window, cx);
                    window.push_notification(format!("已重新读取 {}：{now} 个模型{}", provider.name, if now == before { "，没有变化".into() } else { format!("（原来 {before} 个）") }), cx);
                }).ok();
            }).detach();
            return;
        }
        self.probes.insert(provider.id.clone(), Probe::Testing);
        cx.notify();
        let paths = self.paths.clone();
        let page = cx.entity().downgrade();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn({
                let provider = provider.clone();
                async move { config::test_provider(&paths, &provider) }
            }).await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(fetched) => {
                        this.probes.insert(provider.id.clone(), Probe::Ok);
                        let mut found: Vec<&str> = fetched.models.iter().map(|model| model.id.as_str()).collect();
                        let mut have: Vec<&str> = provider.models.iter().map(|model| model.id.as_str()).collect();
                        found.sort_unstable();
                        have.sort_unstable();
                        if found == have {
                            window.push_notification(format!("已重新读取 {}：{} 个模型，没有变化", provider.name, have.len()), cx);
                        } else {
                            dialogs::edit_provider(page.clone(), this.paths.clone(), this.taken(), provider.clone(), Some(fetched.models), window, cx);
                        }
                    }
                    Err(error) => {
                        window.push_notification(format!("{}：{}", provider.name, error.message), cx);
                        this.probes.insert(provider.id.clone(), Probe::Failed(error.message));
                    }
                }
                cx.notify();
            }).ok();
        }).detach();
    }

    fn delete_provider(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(provider) = self.provider(id).cloned() else { return };
        let agents: Vec<AgentKind> = uses(&provider).into_iter().map(|entry| entry.agent).collect();
        let file_list = files(&self.paths, agents.iter().copied());
        let mut lines = vec![vec![
            Span::Text("会从 ".into()), Span::Mono(file_list.clone()),
            Span::Text(format!(" 移除它和 {} 个模型{}。改之前会先备份一份。", provider.models.len(),
                if provider.key == KeyState::Keychain { "，并删除钥匙串里的密钥" } else { "" })),
        ]];
        let fallback = self.fallbacks(&provider, None, cx);
        for (agent, from, to) in &fallback.lines {
            lines.push(vec![Span::Text(format!("{} 的新对话默认是 {from}，删除后改用 {}。", agent.setup().name, to.as_deref().unwrap_or("（无）")))]);
        }
        lines.push(vec![Span::Text("已有对话不受影响，下次发送前需要换个模型。".into())]);
        let page = cx.entity().downgrade();
        let paths = self.paths.clone();
        let first_file = file_list.split('、').next().unwrap_or_default().to_owned();
        dialogs::confirm(dialogs::Confirm {
            title: format!("删除供应商「{}」？", provider.name),
            lines,
            ok: "删除供应商",
            icon: Lucide::Trash,
            on_ok: Rc::new(move |window, cx| {
                let pi = fallback.pi.as_ref().map(|(provider, model)| (provider.as_str(), model.as_str()));
                match config::delete_provider(&paths, &provider.id, pi, fallback.codex.as_deref()) {
                    Ok(()) => {
                        let _ = cx.global_mut::<AgentHost>().set_hidden(provider.models.iter().map(|model| model.id.as_str()), false);
                        window.push_notification(format!("已删除 {}，备份在 {first_file}.bak", provider.name), cx);
                        page.update(cx, |page, cx| {
                            window.focus(&page.focus, cx);
                            page.written(None, window, cx);
                        }).ok();
                    }
                    Err(error) => window.push_notification(error, cx),
                }
            }),
        }, window, cx);
    }

    fn delete_model(&mut self, provider: &str, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(provider) = self.provider(provider).cloned() else { return };
        let Some(model) = provider.models.iter().find(|model| model.id == id).cloned() else { return };
        let agents: Vec<AgentKind> = uses(&provider).into_iter().map(|entry| entry.agent).collect();
        let fallback = self.fallbacks(&provider, Some(&model.id), cx);
        let mut lines = vec![vec![
            Span::Text("会从 ".into()), Span::Mono(files(&self.paths, agents)),
            Span::Text(format!(" 的 {} 里移除 ", provider.name)), Span::Mono(model.id.clone()), Span::Text("。".into()),
        ]];
        for (agent, _, to) in &fallback.lines {
            lines.push(vec![Span::Text(format!("{} 的新对话默认会改用 {}。", agent.setup().name, to.as_deref().unwrap_or("（无）")))]);
        }
        lines.push(vec![Span::Text("只是暂时不想看到的话，关掉它的开关就行。".into())]);
        let page = cx.entity().downgrade();
        let paths = self.paths.clone();
        let name = display_name(&provider, &model);
        dialogs::confirm(dialogs::Confirm {
            title: format!("删除模型「{name}」？"),
            lines,
            ok: "删除模型",
            icon: Lucide::Trash,
            on_ok: Rc::new(move |window, cx| {
                let pi = fallback.pi.as_ref().map(|(provider, model)| (provider.as_str(), model.as_str()));
                match config::delete_model(&paths, &provider.id, &model.id, pi) {
                    Ok(()) => {
                        let _ = cx.global_mut::<AgentHost>().set_hidden([model.id.as_str()], false);
                        window.push_notification(format!("已删除 {name}"), cx);
                        page.update(cx, |page, cx| page.written(None, window, cx)).ok();
                    }
                    Err(error) => window.push_notification(error, cx),
                }
            }),
        }, window, cx);
    }

    /// Where the new-chat defaults go when `provider` (or one of its models) disappears.
    fn fallbacks(&self, provider: &Provider, only: Option<&str>, cx: &App) -> Fallbacks {
        let mut out = Fallbacks::default();
        let hidden = cx.global::<AgentHost>().hidden_models();
        let leaving = |candidate: &ModelInfo, agent: AgentKind| match agent {
            AgentKind::Pi => candidate.provider == provider.id && only.is_none_or(|id| candidate.id == id),
            _ => only.is_some_and(|id| candidate.id == id || format!("codex/{}", candidate.id) == id),
        };
        for agent in [AgentKind::Pi, AgentKind::Codex] {
            let Some(current) = self.current_default(agent, cx) else { continue };
            let affected = match agent {
                AgentKind::Pi => self.snapshot.pi_default.provider.as_deref() == Some(provider.id.as_str()) && only.is_none_or(|id| current.id == id),
                _ => provider.models.iter().any(|model| self.default_agents(provider, model).contains(&agent) && only.is_none_or(|id| model.id == id)),
            };
            if !affected { continue; }
            let next = cx.global::<AgentHost>().get(agent).models.iter()
                .find(|candidate| !leaving(candidate, agent) && !hidden.contains(&candidate.id) && pane::model_key(candidate) != pane::model_key(&current)).cloned();
            match agent {
                AgentKind::Pi => out.pi = next.as_ref().map(|model| (model.provider.clone(), model.id.clone())),
                _ => out.codex = next.as_ref().map(|model| model.id.clone()),
            }
            out.lines.push((agent, pane::model_display_name(&current), next.as_ref().map(pane::model_display_name)));
        }
        out
    }
}

#[derive(Default, Clone)]
struct Fallbacks {
    pi: Option<(String, String)>,
    codex: Option<String>,
    lines: Vec<(AgentKind, String, Option<String>)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Account {
    ChatGpt,
    Pi,
    OpenCode,
    Claude,
    Gemini,
}

#[derive(Clone)]
pub(super) enum Span {
    Text(String),
    Mono(String),
}

// ---------------------------------------------------------------------------
// Small pieces in the prototype's vocabulary
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Plain,
    Primary,
}

/// `.b.sm`: 26px high, 12px text, 7px corners.
pub(super) fn small_button(id: impl Into<ElementId>, glyph: Option<Lucide>, label: impl Into<SharedString>, kind: Kind) -> Stateful<Div> {
    let label = label.into();
    let base = h_flex().id(id).flex_none().h(px(26.)).px(px(10.)).gap(px(8.)).rounded(px(7.)).border_1().text_size(px(12.))
        .font_weight(FontWeight::MEDIUM).whitespace_nowrap().cursor_pointer().role(Role::Button).aria_label(label.clone()).tab_index(0)
        .focus_visible(|style| style.border_color(color(theme::ACCENT_TEXT)));
    let base = match kind {
        Kind::Plain => base.bg(color(theme::RAISED)).border_color(color(theme::LINE)).text_color(color(theme::TEXT_2))
            .hover(|style| style.bg(color(theme::RAISED_2)).border_color(color(0x3a3a40))),
        Kind::Primary => base.bg(color(theme::ACCENT)).border_color(color(theme::ACCENT)).text_color(color(theme::ACCENT_INK))
            .hover(|style| style.bg(color(0xf6c058))),
    };
    base.when_some(glyph, |button, glyph| button.child(Icon::new(glyph).size(px(13.)))).child(label)
}

#[derive(Clone, Copy)]
pub(super) enum State {
    Ok,
    Warn,
    Off,
    Bad,
}

/// `.st`: a 20px pill with a dot.
pub(super) fn status(label: impl Into<SharedString>, state: State) -> Div {
    let (ink, fill) = match state {
        State::Ok => (color(theme::GREEN), alpha(theme::GREEN, 0.11)),
        State::Warn => (color(theme::ACCENT_TEXT), alpha(theme::ACCENT, 0.12)),
        State::Off => (color(theme::MUTED), color(theme::RAISED)),
        State::Bad => (color(theme::RED), alpha(theme::RED, 0.12)),
    };
    h_flex().flex_none().h(px(20.)).px(px(8.)).gap(px(5.)).rounded(px(10.)).text_size(px(11.5)).font_weight(FontWeight::NORMAL)
        .whitespace_nowrap().text_color(ink).bg(fill).child(div().size(px(6.)).rounded_full().bg(ink)).child(label.into())
}

fn section(label: &str, count: Option<usize>, hint: &str) -> Div {
    h_flex().mt(px(28.)).mb(px(8.)).mx(px(2.)).gap(px(8.)).text_size(px(12.5)).text_color(color(theme::MUTED))
        .child(label.to_owned())
        .when_some(count, |row, count| row.child(div().text_color(color(theme::FAINT)).child(count.to_string())))
        .child(div().flex_1())
        .when(!hint.is_empty(), |row| row.child(div().text_color(color(theme::FAINT)).child(hint.to_owned())))
}

fn list(rows: Vec<AnyElement>) -> Div {
    v_flex().w_full().overflow_hidden().rounded(px(14.)).border_1().border_color(color(CARD_LINE)).bg(color(CARD))
        .children(rows.into_iter().enumerate().map(|(index, row)| div().when(index > 0, |row| row.border_t_1().border_color(color(theme::LINE_SOFT))).child(row)))
}

fn dot() -> Div {
    div().flex_none().text_color(color(theme::FAINT)).child("·")
}

pub(super) fn stop_mouse(element: impl IntoElement) -> Div {
    div().flex_none().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).child(element)
}

/// The prototype's `.icon-btn`, with the icon at its own size (`svg.s` 14, `svg.xs` 12).
pub(super) fn glyph_button(id: impl Into<ElementId>, glyph: Lucide, size: f32, icon: f32) -> Stateful<Div> {
    bare_button(id, size).child(Icon::new(glyph).size(px(icon)))
}

pub(super) fn bare_button(id: impl Into<ElementId>, size: f32) -> Stateful<Div> {
    h_flex().id(id).flex_none().size(px(size)).justify_center().rounded(px(7.)).text_color(color(theme::MUTED)).cursor_pointer()
        .hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT)))
}

fn more_trigger(id: impl Into<ElementId>, label: String) -> impl FnOnce(bool) -> AnyElement {
    let id = id.into();
    move |open| glyph_button(id, Lucide::Ellipsis, 28., 14.).test_support().role(Role::Button).aria_label(label).aria_expanded(open).tab_index(0)
        .focus_visible(|style| style.border_1().border_color(color(theme::ACCENT_TEXT)))
        .when(open, |button| button.bg(color(theme::HOVER)).text_color(color(theme::TEXT))).into_any_element()
}

/// Rows of a mixed sentence: plain text and mono spans.
pub(super) fn sentence(lines: &[Vec<Span>], mono: SharedString, base: gpui_kit::Hsla, strong: gpui_kit::Hsla, window: &Window) -> AnyElement {
    let style = window.text_style();
    v_flex().children(lines.iter().map(|line| {
        let mut text = String::new();
        let mut runs = Vec::new();
        for span in line {
            let (content, font) = match span {
                Span::Text(content) => (content, style.font()),
                Span::Mono(content) => (content, gpui_kit::Font { family: mono.clone(), ..style.font() }),
            };
            text.push_str(content);
            let ink = if matches!(span, Span::Mono(_)) { strong } else { base };
            runs.push(gpui_kit::TextRun { len: content.len(), font, color: ink, background_color: None, underline: None, strikethrough: None });
        }
        div().child(StyledText::new(text).with_runs(runs))
    })).into_any_element()
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

impl Render for ModelsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = f32::from(window.viewport_size().width);
        let narrow = viewport < 720.;
        let mut page = v_flex().id("models-page").test_support().track_focus(&self.focus).w_full().child(self.head(cx));
        if self.how { page = page.child(self.explainer(cx)); }
        if !self.loaded { return page; }
        let installed: Vec<AgentKind> = AgentKind::BUILTIN.into_iter().filter(|agent| *agent != AgentKind::Gemini && cx.global::<AgentHost>().get(*agent).binary.is_some()).collect();
        let defaults: Vec<AnyElement> = installed.into_iter().map(|agent| self.default_row(agent, viewport, cx)).collect();
        let providers = self.snapshot.providers.clone();
        let cards: Vec<AnyElement> = providers.iter().enumerate().map(|(index, provider)| div().when(index > 0, |card| card.mt(px(10.)))
            .child(self.card(provider, narrow, window, cx)).into_any_element()).collect();
        let empty = providers.is_empty().then(|| self.empty(cx));
        let accounts = self.accounts(cx);
        page.child(section("新对话默认", None, ""))
            .child(list(defaults))
            .child(section("供应商", Some(providers.len()), "点开看模型，开关决定是否出现在模型选择器里"))
            .children(empty)
            .children(cards)
            .child(section("官方账号", Some(3), "由各 Agent 自己登录和保存"))
            .child(list(accounts))
    }
}

impl ModelsPage {
    fn head(&self, cx: &mut Context<Self>) -> AnyElement {
        let read = if self.reading {
            h_flex().gap(px(10.)).child(running_label("models-reading-sweep", "正在读取…"))
        } else {
            let seconds = self.read_at.map_or(0, |at| at.elapsed().as_secs());
            h_flex().child(if seconds < 60 { "上次读取：刚刚".to_owned() } else { format!("上次读取：{} 分钟前", seconds / 60) })
        };
        h_flex().items_start().flex_wrap().gap(px(16.))
            .child(v_flex().flex_grow(1.).flex_basis(px(360.)).min_w_0().gap(px(6.))
                .child(div().text_size(px(22.)).font_weight(FontWeight::SEMIBOLD).child("模型"))
                .child(div().max_w(px(crate::settings::HEADING_DESCRIPTION_MAX_WIDTH))
                    .text_size(px(13.5)).line_height(relative(1.55)).text_color(color(theme::MUTED))
                    .child("供应商提供模型，Agent 从自己的配置文件读取供应商。这里直接改那些文件，不另存一份。")))
            .child(h_flex().ml_auto().self_center().flex_none().gap(px(10.)).text_size(px(12.)).text_color(color(theme::FAINT)).whitespace_nowrap()
                .child(read)
                .child(small_button("ms-refresh", Some(Lucide::RefreshCw), "重新读取", Kind::Plain)
                    .when(self.reading, |button| button.opacity(0.45).cursor_default())
                    .on_click(cx.listener(|this, _, window, cx| if !this.reading {
                        this.reload(true, true, window, cx);
                        Workspace::with_global(window, cx, |workspace, window, cx| workspace.probe_agents(window, cx));
                    })))
                .child(small_button("ms-add", Some(Lucide::Plus), "添加供应商", Kind::Primary).test_support()
                    .on_click(cx.listener(|this, _, window, cx| dialogs::add_provider(cx.entity().downgrade(), this.paths.clone(), this.taken(), window, cx)))))
            .into_any_element()
    }

    fn explainer(&self, cx: &mut Context<Self>) -> AnyElement {
        let chip = |text: &'static str| h_flex().h(px(22.)).px(px(8.)).rounded(px(6.)).bg(color(theme::RAISED)).text_size(px(12.)).child(text);
        let arrow = || Icon::new(Lucide::ChevronRight).size(px(12.)).text_color(color(theme::FAINT));
        let magpie = self.snapshot.providers.iter().find(|provider| provider.managed).map(|provider| provider.name.clone());
        let (text, strong) = match &magpie {
            Some(name) => (format!("{name} 是你本机的网关：它把 WorkBuddy、Qoder、Trae CN 等上游账号汇成一个供应商，再写进 Pi 和 Codex 的配置。上游账号在 {name} 里加；要直连其他服务（比如 DeepSeek 官方 API），点「添加供应商」。"), name.len()),
            None => ("供应商是一个地址加一把密钥，提供一组模型；Pi 和 Codex 从自己的配置文件读取它们。要直连其他服务（比如 DeepSeek 官方 API），点「添加供应商」。".to_owned(), 0),
        };
        let strong_style = HighlightStyle { color: Some(color(theme::TEXT_2)), font_weight: Some(FontWeight::MEDIUM), ..Default::default() };
        h_flex().mt(px(20.)).items_start().gap(px(12.)).py(px(13.)).px(px(14.)).rounded(px(12.)).border_1().border_color(color(theme::LINE_SOFT))
            .bg(color(theme::LANE)).text_size(px(12.5)).line_height(relative(1.65)).text_color(color(theme::MUTED))
            .child(h_flex().flex_none().gap(px(6.)).text_color(color(theme::TEXT_2)).whitespace_nowrap()
                .child(chip("账号 / 密钥")).child(arrow()).child(chip("供应商")).child(arrow()).child(chip("模型")).child(arrow()).child(chip("Agent")))
            .child(h_flex().flex_1().min_w_0().items_start().gap(px(8.))
                .child(div().flex_1().min_w_0().child(StyledText::new(text).with_highlights([(0..strong, strong_style)])))
                .child(glyph_button("ms-how-close", Lucide::X, 22., 12.).ml(px(4.)).role(Role::Button).aria_label("关闭说明").tab_index(0)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.how = false;
                        window.focus(&this.focus, cx);
                        cx.notify();
                    }))))
            .into_any_element()
    }

    fn empty(&self, cx: &mut Context<Self>) -> AnyElement {
        v_flex().items_center().gap(px(10.)).py(px(30.)).px(px(20.)).rounded(px(14.)).border_1().border_color(color(CARD_LINE)).bg(color(CARD))
            .text_size(px(13.)).line_height(relative(1.6)).text_color(color(theme::MUTED)).text_center()
            .child(h_flex().size(px(40.)).justify_center().rounded(px(12.)).bg(color(theme::RAISED)).child(Icon::new(Lucide::Server).size(px(16.))))
            .child(div().text_size(px(14.5)).font_weight(FontWeight::MEDIUM).text_color(color(theme::TEXT)).child("还没有供应商"))
            .child(v_flex().child("加一个 OpenAI 兼容、Anthropic 或本机 Ollama 的地址和密钥，Pi 就能用上它的模型。").child("用官方账号的话，在下面「官方账号」里登录。"))
            .child(h_flex().mt(px(6.)).gap(px(8.)).child(crate::widgets::primary_button("ms-add-empty", "添加供应商")
                .on_click(cx.listener(|this, _, window, cx| dialogs::add_provider(cx.entity().downgrade(), this.paths.clone(), this.taken(), window, cx)))))
            .into_any_element()
    }

    fn from_text(&self, agent: AgentKind) -> String {
        let mut sources: Vec<String> = self.snapshot.providers.iter().filter_map(|provider| {
            let entry = uses(provider).into_iter().find(|entry| entry.agent == agent)?;
            Some(match entry.only {
                Some(group) => {
                    let label = groups(&self.snapshot, provider).into_iter().find(|candidate| candidate.key == group).map_or(group, |group| group.label);
                    format!("{}（{label} 分组）", provider.name)
                }
                None => provider.name.clone(),
            })
        }).collect();
        match agent {
            AgentKind::Pi => sources.extend(self.snapshot.accounts.pi.iter().cloned()),
            AgentKind::Codex if sources.is_empty() => sources.push("ChatGPT 账号".into()),
            AgentKind::OpenCode => sources = vec!["OpenCode Zen".into()],
            AgentKind::Claude => sources = vec!["Claude Code 原生配置".into()],
            _ => {}
        }
        if sources.is_empty() { "还没有能用的供应商".into() } else { format!("模型来自 {}", sources.join("、")) }
    }

    fn default_row(&self, agent: AgentKind, viewport: f32, cx: &mut Context<Self>) -> AnyElement {
        let host = cx.global::<AgentHost>();
        let runtime = host.get(agent);
        let login = runtime.status == AgentStatus::NeedsLogin || (agent == AgentKind::Codex && self.snapshot.accounts.chatgpt.is_none());
        let current = self.current_default(agent, cx);
        let usable = host.usable(agent) && !runtime.models.is_empty();
        let mono = cx.theme().mono_font_family.clone();
        let control: AnyElement = if login {
            let account = match agent { AgentKind::Codex => Account::ChatGpt, AgentKind::Pi => Account::Pi, AgentKind::OpenCode => Account::OpenCode, AgentKind::Claude => Account::Claude, AgentKind::Gemini | AgentKind::Plugin(_) => Account::Gemini };
            small_button(("ms-def-login", agent.index()), Some(Lucide::SquareTerminal), if agent == AgentKind::Codex { "登录 ChatGPT" } else { "去登录" }, Kind::Plain)
                .on_click(cx.listener(move |this, _, window, cx| this.login(account, window, cx))).into_any_element()
        } else if !usable || current.is_none() {
            h_flex().h(px(30.)).px(px(10.)).rounded(px(9.)).border_1().border_color(color(theme::LINE)).bg(color(theme::RAISED)).opacity(0.45)
                .text_size(px(13.)).text_color(color(theme::TEXT_2)).child("没有可用模型").into_any_element()
        } else {
            let model = current.clone().unwrap_or_default();
            let group = pane::model_group(&model);
            let source = pane::model_source(&model);
            let (letter, bg, fg) = pane::group_badge(&group, &source);
            let name = pane::model_display_name(&model);
            let effort = self.current_effort(agent, cx);
            let page = cx.entity().downgrade();
            let open_page = page.clone();
            let width = (viewport - 16.).min(690.);
            let file = default_file(&self.paths, agent);
            let aria = format!("{} 新对话默认模型：{name}，思考 {}", agent.setup().name, effort_label(effort));
            Popover::new(("ms-default", agent.index()))
                .anchor(Anchor::TopRight)
                .appearance(false)
                .open(self.picker.agent == Some(agent))
                .track_focus(&self.picker.search.read(cx).focus_handle(cx))
                .on_open_change(move |open, window, cx| {
                    open_page.update(cx, |page, cx| page.set_picker(open.then_some(agent), window, cx)).ok();
                })
                .trigger(Trigger::new(move |open| h_flex().id(("ms-def-model", agent.index())).max_w(px(260.)).h(px(30.)).px(px(10.)).gap(px(7.))
                    .rounded(px(9.)).border_1().border_color(color(if open { theme::BORDER_HOVER } else { theme::LINE })).bg(color(theme::RAISED))
                    .hover(|style| style.bg(color(theme::RAISED_2)).border_color(color(0x3a3a40))).cursor_pointer()
                    .role(Role::Button).aria_label(aria).aria_expanded(open).tab_index(0)
                    .focus_visible(|style| style.border_color(color(theme::ACCENT_TEXT)))
                    .text_size(px(13.)).whitespace_nowrap()
                    .child(Badge { letter: letter.into(), bg, fg }.render(16.).rounded(px(4.)).text_size(px(9.5)))
                    .child(div().min_w_0().overflow_hidden().text_ellipsis().text_color(color(theme::TEXT)).child(name))
                    .child(div().flex_none().text_color(color(theme::FAINT)).child(source))
                    .child(div().flex_none().text_color(color(theme::FAINT)).child(format!("· {}", effort_label(effort))))
                    .child(Icon::new(Lucide::ChevronDown).size(px(14.)).flex_none().text_color(color(theme::MUTED)))
                    .into_any_element()))
                .content(move |_, window, cx| {
                    let Some(page) = page.upgrade() else { return div().into_any_element() };
                    let state = page.read(cx);
                    let note = h_flex().gap(px(6.)).min_w_0().text_size(px(12.5)).text_color(color(theme::MUTED))
                        .child(agents::mark(agent.setup(), 16.))
                        .child(div().flex_none().child(format!("{} 新对话默认 · 写入", agent.setup().name)))
                        .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().font_family(mono.clone()).text_size(px(11.5)).child(file.clone()))
                        .into_any_element();
                    let view = PickerView {
                        models: state.picker_models(agent, cx),
                        current: state.current_default(agent, cx).map(|model| pane::model_key(&model)),
                        effort: state.current_effort(agent, cx),
                        efforts: state.efforts(agent, cx),
                        note: Some(note),
                        search: state.picker.search.clone(),
                        search_focused: state.picker.search.read(cx).focus_handle(cx).is_focused(window),
                        group: state.picker.group.clone(),
                        scroll: state.picker.scroll.clone(),
                        highlight: state.picker.highlight.clone(),
                        width,
                        on_group: Rc::new({ let page = page.clone(); move |group, window, cx| page.update(cx, |page, cx| {
                            page.picker.group = group;
                            page.picker.highlight = None;
                            page.picker.scroll.set_offset(point(px(0.), px(0.)));
                            page.picker.search.update(cx, |search, cx| { search.set_value("", window, cx); search.focus(window, cx); });
                            cx.notify();
                        }) }),
                        on_model: Rc::new({ let page = page.clone(); move |model, window, cx| page.update(cx, |page, cx| page.choose_default(agent, model, window, cx)) }),
                        on_effort: Rc::new({ let page = page.clone(); move |effort, window, cx| page.update(cx, |page, cx| page.choose_effort(agent, effort, window, cx)) }),
                        on_move: Rc::new({ let page = page.clone(); move |delta, cx| page.update(cx, |page, cx| page.move_highlight(delta, cx)) }),
                    };
                    let _ = window;
                    pane::picker_panel(view, cx)
                })
                .into_any_element()
        };
        h_flex().w_full().gap(px(14.)).px(px(16.)).py(px(13.)).when(viewport < 720., |row| row.flex_wrap())
            .child(agents::mark(agent.setup(), 22.))
            .child(v_flex().flex_1().min_w_0().when(viewport < 720., |body| body.flex_basis(relative(1.)))
                .child(div().text_size(px(14.)).text_color(color(theme::TEXT)).child(agent.setup().name))
                .child(h_flex().mt(px(3.)).min_w_0().flex_wrap().text_size(px(12.5)).text_color(color(theme::MUTED))
                    .child(format!("{} · 写入 ", self.from_text(agent)))
                    .child(div().font_family(cx.theme().mono_font_family.clone()).text_size(px(11.5)).child(default_file(&self.paths, agent)))))
            .child(control)
            .into_any_element()
    }
}

// ---------------------------------------------------------------------------
// Provider cards
// ---------------------------------------------------------------------------

/// How far a card's fold has travelled: height, inner opacity and chevron turn.
pub(super) struct Motion {
    pub(super) height: f32,
    pub(super) alpha: f32,
    pub(super) turn: f32,
}

impl Motion {
    pub(super) fn new(open: bool, changed: Option<Instant>, window: &mut Window) -> Self {
        let elapsed = changed.map_or(f32::MAX, |at| at.elapsed().as_secs_f32());
        let fold = (elapsed / FOLD.as_secs_f32()).min(1.);
        let fade_from = if open { 0.04 } else { 0. };
        let fade = ((elapsed - fade_from).max(0.) / 0.18).min(1.);
        if fold < 1. || fade < 1. { window.request_animation_frame(); }
        let eased = crate::timeline::ease(fold, [0.2, 0.8, 0.2, 1.]);
        let faded = crate::timeline::ease(fade, [0.25, 0.1, 0.25, 1.]);
        if open {
            Self { height: eased, alpha: faded, turn: eased }
        } else {
            Self { height: 1. - eased, alpha: 1. - faded, turn: 1. - eased }
        }
    }
}

pub(super) fn kind_tag(glyph: Option<Lucide>, text: &'static str) -> Div {
    h_flex().flex_none().h(px(20.)).px(px(7.)).gap(px(4.)).rounded(px(6.)).bg(color(theme::RAISED)).text_size(px(11.5))
        .font_weight(FontWeight::NORMAL).text_color(color(theme::MUTED))
        .when_some(glyph, |tag, glyph| tag.child(Icon::new(glyph).size(px(11.))))
        .child(text)
}

fn default_tag(agent: AgentKind) -> Div {
    h_flex().flex_none().h(px(18.)).px(px(6.)).gap(px(4.)).rounded(px(5.)).text_size(px(11.)).text_color(color(theme::GREEN))
        .bg(alpha(theme::GREEN, 0.11))
        .child(agents::mark(agent.setup(), 12.).size(px(12.)).rounded(px(3.)).text_size(px(8.)))
        .child("默认")
}

impl ModelsPage {
    fn card(&self, provider: &Provider, narrow: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(card) = self.cards.get(&provider.id) else { return div().into_any_element() };
        let id = provider.id.clone();
        let mono = cx.theme().mono_font_family.clone();
        let managed = provider.managed;
        let probe = self.probes.get(&provider.id);
        let failed = matches!(probe, Some(Probe::Failed(_)));
        let pill = match probe {
            Some(Probe::Testing) => status("正在测试…", State::Off),
            Some(Probe::Failed(_)) => status("连不上", State::Bad),
            _ => status("已连接", State::Ok),
        };
        let groups = groups(&self.snapshot, provider);
        let url = div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().font_family(mono.clone()).text_size(px(11.5))
            .child(provider.base_url.clone());
        let mut meta = h_flex().mt(px(3.)).min_w_0().gap(px(6.)).text_size(px(12.5)).text_color(color(theme::MUTED)).child(url).child(dot());
        if managed {
            meta = meta.child(div().min_w_0().child(format!("{} 个模型 · {} 个上游账号", provider.models.len(), groups.len())));
        } else {
            let key = match &provider.key {
                KeyState::None => None,
                KeyState::Keychain => Some(format!("{} · 存在钥匙串", provider.key_hint.clone().unwrap_or_else(|| "密钥".into()))),
                KeyState::File(masked) => Some(format!("{masked} · 存在配置文件")),
                KeyState::Env(name) => Some(format!("${name} · 环境变量")),
                KeyState::Command => Some("命令读取 · 配置文件".into()),
            };
            meta = match key {
                Some(key) => meta.child(h_flex().flex_none().gap(px(4.)).whitespace_nowrap()
                    .child(Icon::new(Lucide::Key).size(px(12.)).text_color(color(theme::FAINT))).child(key)),
                None => meta.child(div().min_w_0().child("无需密钥")),
            };
            meta = meta.child(dot()).child(div().min_w_0().child(format!("{} 个模型", provider.models.len())));
        }
        let motion = Motion::new(card.open, card.changed.filter(|_| !cx.reduce_motion()), window);
        let toggle_label = format!("{} {} 的模型", if card.open { "收起" } else { "展开" }, provider.name);
        let page = cx.entity().downgrade();
        let controls = h_flex().flex_none().h(px(32.)).gap(px(4.))
            .when(!narrow, |controls| controls.child(stop_mouse(if managed {
                small_button(("ms-magpie", 0usize), Some(Lucide::ExternalLink), "在 magpie 里管理账号", Kind::Plain)
                    .on_click(cx.listener(|this, _, window, cx| { cx.stop_propagation(); this.open_magpie(window, cx); }))
            } else {
                let id = id.clone();
                small_button(("ms-edit", self.index_of(&id)), Some(Lucide::Pencil), "编辑", Kind::Plain)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        if let Some(provider) = this.provider(&id).cloned() {
                            dialogs::edit_provider(cx.entity().downgrade(), this.paths.clone(), this.taken(), provider, None, window, cx);
                        }
                    }))
            })))
            .child(stop_mouse(action_menu(("ms-more", self.index_of(&id)), &self.menu_focus, &self.highlight,
                more_trigger(("ms-more-btn", self.index_of(&id)), format!("{} 的更多操作", provider.name)),
                self.provider_menu(provider, page.clone()))))
            .child(stop_mouse(bare_button(("ms-chev", self.index_of(&id)), 28.)
                .role(Role::Button).aria_label(toggle_label).aria_expanded(card.open).tab_index(0)
                .focus_visible(|style| style.border_1().border_color(color(theme::ACCENT_TEXT)))
                .on_click(cx.listener({ let id = id.clone(); move |this, _, _, cx| this.toggle(&id, cx) }))
                .child(Icon::new(Lucide::ChevronDown).size(px(14.)).rotate(gpui_kit::radians(motion.turn * std::f32::consts::PI)))));
        let uses = uses(provider);
        let chips = h_flex().w_full().flex_wrap().gap(px(4.)).mt(px(9.)).pl(px(46.)).children(uses.iter().map(|entry| {
            let count = entry.only.as_ref().map_or(provider.models.len(), |group| provider.models.iter().filter(|model| group_key(provider, model) == *group).count());
            h_flex().flex_none().h(px(24.)).pl(px(4.)).pr(px(8.)).gap(px(6.)).rounded(px(7.)).bg(color(theme::RAISED))
                .text_size(px(12.)).text_color(color(theme::TEXT_2))
                .child(agents::mark(entry.agent.setup(), 16.).size(px(16.)).rounded(px(4.)).text_size(px(9.5)))
                .child(entry.agent.setup().name)
                .child(div().text_color(color(theme::FAINT)).child(format!("{} · {count} 个模型", entry.api.label())))
        }));
        let top = v_flex().id(("ms-top", self.index_of(&id))).pt(px(14.)).pb(px(14.)).pl(px(16.)).pr(px(12.)).cursor_pointer()
            .on_click(cx.listener({ let id = id.clone(); move |this, _, _, cx| this.toggle(&id, cx) }))
            .child(h_flex().items_start().gap(px(14.))
                .child(provider_badge(&self.snapshot, provider).render(32.))
                .child(v_flex().flex_1().min_w_0()
                    .child(h_flex().min_h(px(22.)).flex_wrap().gap(px(8.)).text_size(px(14.5)).font_weight(FontWeight::MEDIUM).text_color(color(theme::TEXT))
                        .child(provider.name.clone())
                        .when(managed, |name| name.child(kind_tag(None, "本机网关")).child(kind_tag(Some(Lucide::Lock), "magpie 托管")))
                        .when(!managed, |name| name.child(kind_tag(None, "自定义")))
                        .child(pill))
                    .child(meta))
                .child(controls))
            .when(!uses.is_empty(), |top| top.child(chips));
        let body = (motion.height > 0.).then(|| {
            let inner = self.card_inner(provider, &groups, narrow, window, cx).opacity(motion.alpha);
            if motion.height >= 1. {
                let height = card.height.clone();
                div().on_children_prepainted(move |children, _, _| if let Some(child) = children.first() { height.set(f32::from(child.size.height)) })
                    .child(inner).into_any_element()
            } else {
                let height = card.height.clone();
                let measured = card.height.get();
                div().h(px(measured * motion.height)).overflow_hidden()
                    .on_children_prepainted(move |children, _, _| if let Some(child) = children.first() { height.set(f32::from(child.size.height)) })
                    .child(inner.flex_none()).into_any_element()
            }
        });
        v_flex().id(("ms-card", self.index_of(&id))).test_support().w_full().rounded(px(14.)).border_1().bg(color(CARD))
            .border_color(if failed && managed { alpha(theme::RED, 0.32) } else { color(theme::LINE_SOFT) })
            .child(top)
            .children(body)
            .into_any_element()
    }

    fn index_of(&self, id: &str) -> usize {
        self.snapshot.providers.iter().position(|provider| provider.id == id).unwrap_or(usize::MAX)
    }

    fn card_inner(&self, provider: &Provider, groups: &[Group], narrow: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let card = &self.cards[&provider.id];
        let index = self.index_of(&provider.id);
        let managed = provider.managed;
        let failure = match self.probes.get(&provider.id) { Some(Probe::Failed(message)) => Some(message.clone()), _ => None };
        let note_text = |glyph: Lucide, ink: Tone| Icon::new(glyph).size(px(14.)).mt(px(3.)).flex_none().text_color(color(ink));
        let note = if let Some(message) = &failure {
            let text = if managed {
                let at = self.snapshot.models_modified.map(when_read).map_or(String::new(), |when| format!("（{when}）"));
                format!("连不上 {}，magpie 可能没在运行。下面是上次{at}读到的模型，Pi 和 Codex 的新对话暂时用不了。", provider.host())
            } else {
                format!("连不上 {}：{message}", provider.host())
            };
            let id = provider.id.clone();
            Some(h_flex().items_start().gap(px(8.)).mx(px(4.)).mb(px(12.)).text_size(px(12.5)).line_height(relative(1.6)).text_color(color(theme::RED))
                .child(note_text(Lucide::TriangleAlert, theme::RED))
                .child(div().flex_1().min_w_0().child(text))
                .child(h_flex().flex_none().gap(px(6.))
                    .when(managed, |acts| acts.child(small_button(("ms-note-magpie", index), Some(Lucide::ExternalLink), "打开 magpie", Kind::Plain)
                        .on_click(cx.listener(|this, _, window, cx| this.open_magpie(window, cx)))))
                    .child(small_button(("ms-note-test", index), Some(Lucide::RefreshCw), "重新测试", Kind::Plain)
                        .on_click(cx.listener(move |this, _, window, cx| this.test(&id, true, window, cx))))))
        } else if managed {
            Some(h_flex().items_start().gap(px(8.)).mx(px(4.)).mb(px(12.)).text_size(px(12.5)).line_height(relative(1.6)).text_color(color(theme::MUTED))
                .child(note_text(Lucide::Lock, theme::FAINT))
                .child(div().flex_1().min_w_0().child("上游账号和模型由 magpie 写入，这里只读：改了也会在它下次同步时被覆盖。哪些模型出现在选择器里、新对话默认用哪个，由你在这里决定。")))
        } else { None };
        let tools = (groups.len() > 1 || provider.models.len() > 8).then(|| {
            let search = h_flex().flex_none().when(!narrow, |search| search.w(px(220.))).h(px(30.)).px(px(10.)).gap(px(7.)).rounded(px(8.)).border_1()
                .border_color(color(if card.search.read(cx).focus_handle(cx).is_focused(window) { theme::BORDER_HOVER } else { theme::LINE }))
                .bg(color(theme::DIALOG_FIELD)).text_color(color(theme::MUTED))
                .child(Icon::new(Lucide::Search).size(px(13.)))
                .child(div().flex_1().min_w_0().text_size(px(12.5)).child(Input::new(&card.search).appearance(false).h(px(28.)).px_0()
                    .aria_label(format!("在 {} 里搜索模型", provider.name))));
            let chips = (groups.len() > 1).then(|| {
                let mut all: Vec<(Option<Group>, usize)> = vec![(None, provider.models.len())];
                all.extend(groups.iter().map(|group| (Some(group.clone()), provider.models.iter().filter(|model| group_key(provider, model) == group.key).count())));
                h_flex().id(("ms-chips", index)).min_w_0().flex_1().gap(px(4.)).overflow_x_scroll().role(Role::TabList).aria_label("上游账号")
                    .children(all.into_iter().enumerate().map(|(position, (group, count))| {
                        let key = group.as_ref().map(|group| group.key.clone());
                        let on = card.group == key;
                        let id = provider.id.clone();
                        h_flex().id(("ms-chip", index * 100 + position)).flex_none().h(px(26.)).pl(px(if group.is_none() { 9. } else { 5. })).pr(px(9.))
                            .gap(px(6.)).rounded(px(7.)).border_1().text_size(px(12.)).cursor_pointer().role(Role::Tab).aria_selected(on).tab_index(0)
                            .when(on, |chip| chip.bg(alpha(theme::ACCENT, 0.1)).border_color(alpha(theme::ACCENT, 0.28)).text_color(color(theme::ACCENT_TEXT)))
                            .when(!on, |chip| chip.border_color(gpui_kit::transparent_black()).text_color(color(theme::MUTED))
                                .hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT_2))))
                            .focus_visible(|style| style.border_color(color(theme::ACCENT_TEXT)))
                            .when_some(group.as_ref(), |chip, group| chip.child(group.badge.render(16.)))
                            .child(group.as_ref().map_or_else(|| "全部".to_owned(), |group| group.label.clone()))
                            .child(div().text_size(px(11.)).text_color(color(theme::FAINT)).when(on, |count| count.text_color(color(theme::ACCENT_TEXT)).opacity(0.7)).child(count.to_string()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(card) = this.cards.get_mut(&id) {
                                    card.group = key.clone();
                                    card.scroll.set_offset(point(px(0.), px(0.)));
                                }
                                cx.notify();
                            }))
                    }))
            });
            let row = if narrow { v_flex().items_stretch() } else { h_flex() };
            row.gap(px(8.)).mx(px(4.)).mb(px(8.)).min_w_0().child(search).children(chips)
        });
        v_flex().w_full().border_t_1().border_color(color(theme::LINE_SOFT)).p(px(12.))
            .children(note)
            .children(tools)
            .child(self.model_list(provider, groups, narrow, failure.is_some() && managed, cx))
    }

    fn model_list(&self, provider: &Provider, groups: &[Group], narrow: bool, stale: bool, cx: &mut Context<Self>) -> Div {
        let card = &self.cards[&provider.id];
        let index = self.index_of(&provider.id);
        let query = card.search.read(cx).value().trim().to_lowercase();
        let host = cx.global::<AgentHost>();
        let hidden = host.hidden_models().clone();
        let mut sections: Vec<(Option<&Group>, usize, usize, Vec<&ProviderModel>)> = Vec::new();
        for group in groups {
            if card.group.as_ref().is_some_and(|only| *only != group.key) { continue; }
            let all: Vec<&ProviderModel> = provider.models.iter().filter(|model| group_key(provider, model) == group.key).collect();
            let shown = all.iter().filter(|model| !hidden.contains(&model.id)).count();
            let hits: Vec<&ProviderModel> = all.iter().copied().filter(|model| query.is_empty()
                || format!("{} {}", display_name(provider, model), model.id).to_lowercase().contains(&query)).collect();
            if hits.is_empty() { continue; }
            sections.push(((groups.len() > 1).then_some(group), shown, all.len(), hits));
        }
        let mono = cx.theme().mono_font_family.clone();
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut row_index = 0usize;
        for (group, shown, total, hits) in &sections {
            if let Some(group) = group {
                rows.push(self.group_head(provider, group, *shown, *total, index, cx).into_any_element());
            }
            for (position, model) in hits.iter().enumerate() {
                rows.push(self.model_row(provider, model, !hidden.contains(&model.id), position > 0, narrow, index * 10_000 + row_index, &mono, cx));
                row_index += 1;
            }
        }
        let empty = rows.is_empty();
        let shown_query = card.search.read(cx).value().trim().to_owned();
        let sticky = self.sticky_head(provider, &sections, card, index, cx);
        let add = (!managed_of(provider)).then(|| {
            let id = provider.id.clone();
            h_flex().id(("ms-add-model", index)).w_full().h(px(40.)).px(px(12.)).gap(px(8.)).border_t_1().border_color(color(theme::LINE_SOFT))
                .text_size(px(13.)).text_color(color(theme::MUTED)).cursor_pointer().role(Role::Button).tab_index(0)
                .hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT_2)))
                .focus_visible(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT_2)))
                .child(Icon::new(Lucide::Plus).size(px(14.))).child("添加模型")
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(provider) = this.provider(&id).cloned() {
                        dialogs::model_dialog(cx.entity().downgrade(), this.paths.clone(), provider, None, window, cx);
                    }
                }))
        });
        v_flex().w_full().rounded(px(10.)).border_1().border_color(color(theme::LINE_SOFT)).bg(color(LIST)).overflow_hidden()
            .when(stale, |list| list.opacity(0.55))
            .child(div().relative().w_full()
                .child(v_flex().id(("ms-models", index)).w_full().max_h(px(LIST_MAX)).overflow_y_scroll().track_scroll(&card.scroll)
                    .children(rows)
                    .when(empty, |list| list.child(div().py(px(18.)).px(px(14.)).text_size(px(12.5)).text_color(color(theme::FAINT))
                        .child(if shown_query.is_empty() { "这个供应商还没有模型。".to_owned() } else { format!("没有匹配「{shown_query}」的模型。试试模型名或 ID。") }))))
                .children(sticky))
            .children(add)
    }

    /// The prototype's group headers stick to the top of the list while it scrolls. Rows have fixed
    /// heights, so the group at the top is found from the scroll offset.
    fn sticky_head(&self, provider: &Provider, sections: &[(Option<&Group>, usize, usize, Vec<&ProviderModel>)], card: &Card, index: usize, cx: &mut Context<Self>) -> Option<Div> {
        let offset = -f32::from(card.scroll.offset().y);
        if offset <= 0. { return None; }
        let mut top = 0.;
        let mut current = None;
        for (number, (group, shown, total, hits)) in sections.iter().enumerate() {
            let group = (*group)?;
            let height = HEAD_HEIGHT + ROW_HEIGHT * hits.len() as f32;
            if offset >= top && offset < top + height {
                let next = sections.get(number + 1).map(|_| top + height);
                current = Some((group, *shown, *total, next));
                break;
            }
            top += height;
        }
        let (group, shown, total, next) = current?;
        let push = next.map_or(0., |next| (next - offset - HEAD_HEIGHT).min(0.));
        Some(div().absolute().top(px(push)).left_0().right_0().child(self.group_head(provider, group, shown, total, index + 5_000, cx)))
    }

    fn group_head(&self, provider: &Provider, group: &Group, shown: usize, total: usize, index: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let show = shown < total;
        let id = provider.id.clone();
        let key = group.key.clone();
        h_flex().id(SharedString::from(format!("ms-gh-{index}-{}", group.key))).w_full().h(px(HEAD_HEIGHT)).flex_none().px(px(12.)).gap(px(8.))
            .bg(color(GROUP_HEAD)).border_b_1().border_color(color(theme::LINE_SOFT)).text_size(px(12.)).text_color(color(theme::MUTED))
            .child(group.badge.render(16.))
            .child(group.label.clone())
            .child(div().text_color(color(theme::FAINT)).child(total.to_string()))
            .child(div().flex_1())
            .child(div().text_color(color(theme::FAINT)).child(format!("选择器里显示 {shown}/{total}")))
            .child(div().id(SharedString::from(format!("ms-gh-vis-{index}-{}", group.key))).px(px(6.)).py(px(2.)).rounded(px(5.)).cursor_pointer()
                .role(Role::Button).tab_index(0).text_color(color(theme::MUTED))
                .hover(|style| style.text_color(color(theme::TEXT_2)).bg(color(theme::HOVER)))
                .focus_visible(|style| style.border_1().border_color(color(theme::ACCENT_TEXT)))
                .child(if show { "全部显示" } else { "全部隐藏" })
                .on_click(cx.listener(move |this, _, window, cx| this.set_group_shown(&id, &key, show, window, cx))))
    }

    #[allow(clippy::too_many_arguments)]
    fn model_row(&self, provider: &Provider, model: &ProviderModel, shown: bool, divided: bool, narrow: bool, index: usize, mono: &SharedString, cx: &mut Context<Self>) -> AnyElement {
        let name = display_name(provider, model);
        let defaults = self.default_agents(provider, model);
        let dim = |element: Div| if shown { element } else { element.opacity(0.4) };
        let badge = groups(&self.snapshot, provider).into_iter().find(|group| group.key == group_key(provider, model))
            .map(|group| group.badge).unwrap_or_else(|| provider_badge(&self.snapshot, provider));
        let price = price(provider, model);
        let (provider_id, model_id) = (provider.id.clone(), model.id.clone());
        let page = cx.entity().downgrade();
        h_flex().id(("ms-model", index)).w_full().h(px(ROW_HEIGHT)).flex_none().pl(px(12.)).pr(px(6.)).gap(px(12.))
            .when(divided, |row| row.border_t_1().border_color(color(theme::LINE_SOFT)))
            .hover(|style| style.bg(gpui_kit::hsla(0., 0., 1., 0.02)))
            .child(dim(badge.render(16.)))
            .child(dim(v_flex().flex_1().min_w_0()
                .child(h_flex().min_w_0().gap(px(6.)).text_size(px(13.)).line_height(px(18.)).text_color(color(theme::TEXT))
                    .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(name.clone()))
                    .children(defaults.iter().map(|agent| default_tag(*agent))))
                .child(div().mt(px(1.)).font_family(mono.clone()).text_size(px(11.5)).line_height(px(16.)).text_color(color(theme::FAINT))
                    .overflow_hidden().whitespace_nowrap().text_ellipsis().child(model.id.clone()))))
            .child(dim(div().w(px(if narrow { 44. } else { 52. })).flex_none().text_right().font_family(mono.clone()).text_size(px(11.5))
                .text_color(color(theme::MUTED)).whitespace_nowrap().child(if model.context_window > 0 { compact_count(model.context_window) } else { "—".into() })))
            .when(!narrow, |row| row
                .child(dim(h_flex().w(px(40.)).flex_none().justify_end().gap(px(4.)).text_color(color(theme::FAINT))
                    .when(model.image, |caps| caps.child(Icon::new(Lucide::Image).size(px(13.))))
                    .when(model.reasoning, |caps| caps.child(Icon::new(Lucide::Brain).size(px(13.))))))
                .child(dim(div().w(px(96.)).flex_none().text_right().whitespace_nowrap().text_size(px(11.5)).map(|cell| match &price {
                    None => cell.text_color(color(theme::GREEN)).child("免费"),
                    Some(text) => cell.font_family(mono.clone()).text_color(color(theme::MUTED)).child(text.clone()),
                }))))
            .child(h_flex().w(px(30.)).flex_none().justify_end().child(div().id(("ms-show", index)).test_support().rounded(px(9.)).cursor_pointer()
                .role(Role::Switch).aria_toggled(if shown { gpui_kit::Toggled::True } else { gpui_kit::Toggled::False }).aria_label(format!("在模型选择器里显示 {name}")).tab_index(0)
                .focus_visible(|style| style.border_1().border_color(color(theme::ACCENT_TEXT)))
                .child(switch(shown))
                .on_click(cx.listener({ let provider_id = provider_id.clone(); let model_id = model_id.clone();
                    move |this, _, window, cx| this.set_shown(&provider_id, &model_id, !shown, window, cx) }))))
            .child(action_menu(("ms-model-more", index), &self.menu_focus, &self.highlight,
                more_trigger(("ms-model-more-btn", index), format!("{name} 的更多操作")),
                self.model_menu(provider, model, page)))
            .into_any_element()
    }

    fn provider_menu(&self, provider: &Provider, page: gpui_kit::WeakEntity<Self>) -> Vec<Entry> {
        let managed = provider.managed;
        let id = provider.id.clone();
        let agents: Vec<AgentKind> = uses(provider).into_iter().map(|entry| entry.agent).collect();
        let file_list = files(&self.paths, agents.iter().copied());
        let first = match agents.first() {
            Some(AgentKind::Codex) => self.paths.codex_config(),
            _ => self.paths.pi_models(),
        };
        let mut entries = vec![
            Entry::Header(provider.name.clone().into()),
            Entry::Item(Item::new("测试连接", Lucide::Zap, { let page = page.clone(); let id = id.clone();
                move |window, cx| { page.update(cx, |page, cx| page.test(&id, true, window, cx)).ok(); } })),
            Entry::Item(Item::new(if managed { "重新读取模型" } else { "从供应商重新获取模型" }, Lucide::RefreshCw, { let page = page.clone(); let id = id.clone();
                move |window, cx| { page.update(cx, |page, cx| page.sync(&id, window, cx)).ok(); } })
                .desc(if managed { "读 magpie 最新写入的列表".to_owned() } else { format!("请求 {}/models", provider.base_url.trim_end_matches('/')) })),
            Entry::Item(Item::new("在访达中显示配置文件", Lucide::File, { let shown = self.paths.show(&first);
                move |window, cx| match config::reveal(&first) {
                    Ok(()) => window.push_notification(format!("已在访达中显示 {shown}"), cx),
                    Err(error) => window.push_notification(error, cx),
                } }).desc(file_list)),
            Entry::Sep,
        ];
        if managed {
            entries.push(Entry::Item(Item::disabled("从 Pi / Codex 断开", Lucide::Link, "由 magpie 写入，请在 magpie 里断开")));
        } else {
            entries.push(Entry::Item(Item::new("编辑供应商…", Lucide::Pencil, { let page = page.clone(); let id = id.clone();
                move |window, cx| { page.update(cx, |page, cx| if let Some(provider) = page.provider(&id).cloned() {
                    dialogs::edit_provider(cx.entity().downgrade(), page.paths.clone(), page.taken(), provider, None, window, cx);
                }).ok(); } })));
            entries.push(Entry::Item(Item::new("删除供应商…", Lucide::Trash, move |window, cx| {
                page.update(cx, |page, cx| page.delete_provider(&id, window, cx)).ok();
            }).danger()));
        }
        entries
    }

    fn model_menu(&self, provider: &Provider, model: &ProviderModel, page: gpui_kit::WeakEntity<Self>) -> Vec<Entry> {
        let name = display_name(provider, model);
        let defaults = self.default_agents(provider, model);
        let mut entries = vec![Entry::Header(name.into())];
        for entry in uses(provider) {
            if entry.only.as_ref().is_some_and(|group| *group != group_key(provider, model)) { continue; }
            let agent = entry.agent;
            let wanted = match agent {
                AgentKind::Codex => model.id.strip_prefix("codex/").filter(|_| entry.only.is_some()).unwrap_or(&model.id).to_owned(),
                _ => model.id.clone(),
            };
            let provider_id = provider.id.clone();
            let page = page.clone();
            entries.push(Entry::Item(Item::new(format!("设为 {} 新对话默认", agent.setup().name), Lucide::Check, move |window, cx| {
                page.update(cx, |page, cx| {
                    let info = ModelInfo { id: wanted.clone(), provider: provider_id.clone(), ..Default::default() };
                    let found = cx.global::<AgentHost>().get(agent).models.iter()
                        .find(|candidate| candidate.id == info.id && (agent != AgentKind::Pi || candidate.provider == info.provider)).cloned();
                    page.picker.effort = None;
                    page.choose_default(agent, found.unwrap_or(info), window, cx);
                }).ok();
            }).agent(agent).checked(defaults.contains(&agent))));
        }
        let id = model.id.clone();
        entries.push(Entry::Item(Item::new("复制模型 ID", Lucide::Copy, { let id = id.clone(); move |window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(id.clone()));
            window.push_notification(format!("已复制 {id}"), cx);
        } }).desc(id.clone())));
        entries.push(Entry::Sep);
        if provider.managed {
            entries.push(Entry::Item(Item::disabled("编辑模型", Lucide::Pencil, "由 magpie 写入，请在 magpie 里改")));
            entries.push(Entry::Item(Item::disabled("删除模型", Lucide::Trash, "不想看到可以关掉右侧开关")));
        } else {
            let provider_id = provider.id.clone();
            entries.push(Entry::Item(Item::new("编辑模型…", Lucide::Pencil, { let page = page.clone(); let provider_id = provider_id.clone(); let id = id.clone();
                move |window, cx| { page.update(cx, |page, cx| if let Some(provider) = page.provider(&provider_id).cloned() {
                    let model = provider.models.iter().find(|model| model.id == id).cloned();
                    dialogs::model_dialog(cx.entity().downgrade(), page.paths.clone(), provider, model, window, cx);
                }).ok(); } })));
            entries.push(Entry::Item(Item::new("删除模型…", Lucide::Trash, move |window, cx| {
                page.update(cx, |page, cx| page.delete_model(&provider_id, &id, window, cx)).ok();
            }).danger()));
        }
        entries
    }

    // --- Official sign-ins ---------------------------------------------------

    fn accounts(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mono = cx.theme().mono_font_family.clone();
        let host = cx.global::<AgentHost>();
        let codex_in = self.snapshot.accounts.chatgpt.is_some() && host.get(AgentKind::Codex).status != AgentStatus::NeedsLogin;
        let plan = self.snapshot.accounts.chatgpt.clone().flatten();
        let opencode_installed = host.get(AgentKind::OpenCode).binary.is_some();
        let opencode_in = self.snapshot.accounts.opencode;
        let pi = self.snapshot.accounts.pi.clone();
        let via_magpie = self.snapshot.providers.iter().any(|provider| provider.managed && provider.codex.is_some());
        let file = |path: String| div().font_family(mono.clone()).text_size(px(11.5)).child(path);
        let row = |mark: AnyElement, name: &'static str, pill: Div, meta: Vec<AnyElement>, extra: Option<AnyElement>, controls: AnyElement| {
            h_flex().id(name).w_full().items_start().gap(px(14.)).px(px(16.)).py(px(14.))
                .child(mark)
                .child(v_flex().flex_1().min_w_0()
                    .child(h_flex().h(px(22.)).gap(px(8.)).text_size(px(14.5)).font_weight(FontWeight::MEDIUM).text_color(color(theme::TEXT)).child(name).child(pill))
                    .child(h_flex().mt(px(3.)).flex_wrap().gap_x(px(6.)).gap_y(px(2.)).text_size(px(12.5)).text_color(color(theme::MUTED)).children(meta))
                    .children(extra))
                .child(h_flex().flex_none().gap(px(4.)).child(controls))
                .into_any_element()
        };
        let fix = |text: String, command: Option<&'static str>| v_flex().mt(px(9.)).gap(px(8.)).text_size(px(12.5)).line_height(relative(1.55)).text_color(color(theme::MUTED))
            .child(text).when_some(command, |fix, command| fix.child(h_flex().child(crate::settings::fix_command(command, cx)))).into_any_element();
        let (letter, bg, fg) = pane::group_badge("codex", "Codex");
        let chatgpt_controls = if codex_in {
            let page = cx.entity().downgrade();
            h_flex().gap(px(4.))
                .child(small_button("ms-acc-switch", None, "切换账号", Kind::Plain).on_click(cx.listener(|this, _, window, cx| this.login(Account::ChatGpt, window, cx))))
                .child(action_menu("ms-acc-more", &self.menu_focus, &self.highlight, more_trigger("ms-acc-more-btn", "ChatGPT 账号的更多操作".into()), vec![
                    Entry::Header("ChatGPT 账号".into()),
                    Entry::Item(Item::new("退出登录", Lucide::LogOut, move |window, cx| {
                        let page = page.clone();
                        dialogs::confirm(dialogs::Confirm {
                            title: "退出 ChatGPT 账号？".into(),
                            lines: vec![vec![Span::Text("会运行 ".into()), Span::Mono("codex logout".into()), Span::Text("，删除 ".into()),
                                Span::Mono("~/.codex/auth.json".into()), Span::Text(" 里的登录。".into())],
                                vec![Span::Text("经 magpie 的请求不受影响；Codex 需要官方账号时要重新登录。".into())]],
                            ok: "退出登录",
                            icon: Lucide::LogOut,
                            on_ok: Rc::new(move |window, cx| { page.update(cx, |page, cx| page.logout(window, cx)).ok(); }),
                        }, window, cx);
                    }).danger()),
                ]))
                .into_any_element()
        } else {
            small_button("ms-acc-login", Some(Lucide::ExternalLink), "登录 ChatGPT", Kind::Primary)
                .on_click(cx.listener(|this, _, window, cx| this.login(Account::ChatGpt, window, cx))).into_any_element()
        };
        let chatgpt = row(
            Badge { letter: letter.into(), bg, fg }.render(32.).into_any_element(),
            "ChatGPT 账号",
            if codex_in { status("已登录", State::Ok) } else { status("需登录", State::Warn) },
            vec![agents::mark(AgentKind::Codex.setup(), 16.).into_any_element(),
                div().child(format!("Codex 的官方登录{}", plan.map(|plan| format!(" · {plan}")).unwrap_or_default())).into_any_element(),
                dot().into_any_element(), file(self.paths.show(&self.paths.codex_auth())).into_any_element()],
            Some(fix(if codex_in {
                if via_magpie { "Codex 现在经 magpie 网关请求（config.toml 里的 openai_base_url），这个账号仍用于身份校验。".into() }
                else { "Codex 用这个账号直接请求 OpenAI，模型列表也来自它。".into() }
            } else { "登录后 Codex 才能列出模型和开始对话。会在浏览器里打开 ChatGPT 登录页。".into() }, None)),
            chatgpt_controls,
        );
        let pi_row = row(
            agents::mark(AgentKind::Pi.setup(), 32.).into_any_element(),
            "Pi 官方登录",
            if pi.is_empty() { status("未登录", State::Off) } else { status(format!("已登录 {}", pi.join("、")), State::Ok) },
            vec![div().child("Anthropic、OpenAI、GitHub Copilot 等官方服务，用订阅或 API Key 登录").into_any_element(),
                dot().into_any_element(), file(self.paths.show(&self.paths.pi_auth())).into_any_element()],
            Some(fix("在终端里打开 Pi，输入 /login 选服务。登录后回来点「重新读取」。".into(), Some("pi  # 然后输入 /login"))),
            small_button("ms-acc-pi", Some(Lucide::SquareTerminal), "在终端里登录", Kind::Plain)
                .on_click(cx.listener(|this, _, window, cx| this.login(Account::Pi, window, cx))).into_any_element(),
        );
        let opencode = row(
            agents::mark(AgentKind::OpenCode.setup(), 32.).into_any_element(),
            "OpenCode Zen",
            if !opencode_installed { status("未安装", State::Off) } else if opencode_in { status("已登录", State::Ok) } else { status("需登录", State::Warn) },
            vec![div().child("OpenCode 的模型和密钥由它自己管理").into_any_element(),
                dot().into_any_element(), file(self.paths.show(&self.paths.opencode_auth())).into_any_element()],
            if !opencode_installed { Some(fix("先在「智能体」里安装 OpenCode，再回来登录。".into(), None)) }
            else if opencode_in { None } else { Some(fix("登录后才能列出模型。".into(), Some("opencode auth login"))) },
            if opencode_installed {
                small_button("ms-acc-opencode", Some(Lucide::SquareTerminal), if opencode_in { "换账号" } else { "在终端里登录" }, Kind::Plain)
                    .on_click(cx.listener(|this, _, window, cx| this.login(Account::OpenCode, window, cx))).into_any_element()
            } else {
                small_button("ms-acc-opencode", None, "去安装", Kind::Plain)
                    .on_click(|_, window, cx| Workspace::with_global(window, cx, |workspace, window, cx| workspace.open_agent_settings(window, cx)))
                    .into_any_element()
            },
        );
        vec![chatgpt, pi_row, opencode]
    }
}

fn managed_of(provider: &Provider) -> bool {
    provider.managed
}

impl ModelsPage {
    /// Opening the page again reads the files again, so edits made elsewhere show up.
    pub(crate) fn open_add_provider(&self, window: &mut Window, cx: &mut Context<Self>) {
        let taken = crate::model_config::read(&self.paths).providers.into_iter().map(|p| p.id).collect();
        dialogs::add_provider(cx.entity().downgrade(), self.paths.clone(), taken, window, cx);
    }

    fn taken(&self) -> Vec<String> {
        self.snapshot.providers.iter().map(|provider| provider.id.clone()).collect()
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loaded && !self.reading { self.reload(true, false, window, cx); }
    }
}
