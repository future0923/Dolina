use super::*;

use gpui_kit::TestSupportExt as _;
use gpui_kit::base::{Scrollbar, ScrollbarMode};
use gpui_kit::component::input::{Enter as InputEnter, Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::ScrollHandle;

const PALETTE_CONTEXT: &str = "PeregrinePalette";
const SEARCH_CONTEXT: &str = "PeregrinePalette > Input";
const CHAT_LIMIT: usize = 6;
const DISMISS_TIME: Duration = Duration::from_millis(150);
const PROMPT: &str = "搜索对话或命令";
pub(super) const SEARCH_HINT: &str = if cfg!(target_os = "macos") { "搜索 ⌘K" } else { "搜索 Ctrl+K" };

actions!(peregrine_palette, [DismissPalette, PaletteTab, PaletteBackTab]);

pub(super) fn key_bindings() -> [KeyBinding; 3] {
    [
        KeyBinding::new("escape", DismissPalette, Some(SEARCH_CONTEXT)),
        KeyBinding::new("tab", PaletteTab, Some(SEARCH_CONTEXT)),
        KeyBinding::new("shift-tab", PaletteBackTab, Some(SEARCH_CONTEXT)),
    ]
}

pub(super) struct Palette {
    query: Entity<InputState>,
    selection: Option<Target>,
    scroll: ScrollHandle,
    opened: Instant,
    closing: Option<Instant>,
    previous_focus: Option<FocusHandle>,
    _input_events: Subscription,
}

impl Palette {
    pub(super) fn is_open(&self) -> bool { self.closing.is_none() }

    #[cfg(all(test, feature = "ui-test"))]
    pub(super) fn has_selection(&self) -> bool { self.selection.is_some() }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Command {
    NewChat,
    CloseTab,
    SplitRight,
    ToggleReview,
    ToggleSidebar,
    CommandLog,
}

impl Command {
    const ALL: [Self; 6] = [
        Self::NewChat, Self::CloseTab, Self::SplitRight, Self::ToggleReview, Self::ToggleSidebar, Self::CommandLog,
    ];

    fn display(self) -> (&'static str, Lucide, &'static str) {
        let (label, icon, mac, other) = match self {
            Self::NewChat => ("新对话", Lucide::SquarePen, "⌘T", "Ctrl+T"),
            Self::CloseTab => ("关闭标签", Lucide::X, "⌘W", "Ctrl+W"),
            Self::SplitRight => ("向右拆分", Lucide::Columns2, "⌘D", "Ctrl+D"),
            Self::ToggleReview => ("切换审查面板", Lucide::PanelRight, "⌘\\", "Ctrl+\\"),
            Self::ToggleSidebar => ("切换侧栏", Lucide::PanelLeft, "⌘B", "Ctrl+B"),
            Self::CommandLog => ("打开终端", Lucide::Terminal, "", ""),
        };
        (label, icon, if cfg!(target_os = "macos") { mac } else { other })
    }
}

#[derive(Clone)]
enum Target {
    Live(Entity<Session>),
    Saved(SessionSummary),
    Command(Command),
}

impl Target {
    fn matches(&self, other: &Self, cx: &App) -> bool {
        match (self, other) {
            (Self::Live(left), Self::Live(right)) => left == right,
            (Self::Saved(left), Self::Saved(right)) => left.same_conversation(right),
            (Self::Live(session), Self::Saved(summary)) | (Self::Saved(summary), Self::Live(session)) => session.read(cx).matches(summary),
            (Self::Command(left), Self::Command(right)) => left == right,
            _ => false,
        }
    }
}

struct Match {
    target: Target,
    label: SharedString,
    project: Option<String>,
    icon: Lucide,
    shortcut: &'static str,
}

#[derive(Default)]
struct Matches {
    chats: Vec<Match>,
    commands: Vec<Match>,
}

impl Matches {
    fn rows(&self) -> impl Iterator<Item = &Match> {
        self.chats.iter().chain(self.commands.iter())
    }

    fn row_for_scroll(&self, index: usize) -> usize {
        index + 1 + usize::from(!self.chats.is_empty() && index >= self.chats.len())
    }
}

impl Workspace {
    pub(super) fn show_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(palette) = self.palette.as_ref().filter(|palette| palette.is_open()) {
            window.focus(&palette.query.read(cx).focus_handle(cx), cx);
            return;
        }
        let previous_focus = window.focused(cx);
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(PROMPT));
        let input_events = cx.subscribe_in(&query, window, |this, input, event, _, cx| {
            let Some(palette) = this.palette.as_mut().filter(|palette| palette.is_open() && palette.query == *input) else { return; };
            if let InputEvent::Change = event {
                palette.selection = None;
                palette.scroll.set_offset(point(px(0.), px(0.)));
                cx.notify();
            }
        });
        self.close_project_card(cx);
        self.project_menu_open = None;
        if let Some(pane) = self.panes.get(self.focused) {
            pane.update(cx, |pane, _| pane.focused = false);
        }
        window.focus(&query.read(cx).focus_handle(cx), cx);
        self.palette = Some(Palette {
            query, selection: None, scroll: ScrollHandle::new(), opened: Instant::now(),
            closing: None, previous_focus, _input_events: input_events,
        });
        cx.notify();
    }

    fn dismiss_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(palette) = self.palette.as_mut().filter(|palette| palette.is_open()) else { return; };
        palette.closing = Some(Instant::now());
        let query = palette.query.entity_id();
        let previous_focus = palette.previous_focus.take();
        if self.settings.is_none() && !self.overview.is_open() {
            self.focus_pane(self.focused, true, window, cx);
        } else if let Some(previous_focus) = previous_focus {
            window.focus(&previous_focus, cx);
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DISMISS_TIME).await;
            this.update(cx, |this, cx| {
                if this.palette.as_ref().is_some_and(|palette| palette.query.entity_id() == query) {
                    this.palette = None;
                    cx.notify();
                }
            }).ok();
        }).detach();
        cx.notify();
    }

    fn palette_matches(&self, text: &str, cx: &App) -> Matches {
        let query = text.trim().to_lowercase();
        let matches = |label: &str, project: &str| {
            query.is_empty() || label.to_lowercase().contains(&query) || project.to_lowercase().contains(&query)
        };
        let mut conversations = Vec::new();
        for session in &self.open_sessions {
            let view = session.read(cx);
            if !view.has_history() && view.turns() == 0 && view.status() == Status::Idle { continue; }
            let project = store::owning_project(&self.projects, view.project()).map(Project::name).unwrap_or_else(|| "最近".into());
            let title = view.title();
            if matches(&title, &project) {
                conversations.push((view.modified.unwrap_or(SystemTime::UNIX_EPOCH), project, SidebarConversation::Open(session)));
            }
        }
        let home = store::home_dir();
        for project in &self.projects {
            let name = if project.cwd == home && project.config.name.is_none() { "最近".into() } else { project.name() };
            for summary in &project.sessions {
                if matches(&summary.title, &name) && !self.open_sessions.iter().any(|session| session.read(cx).matches(summary)) {
                    conversations.push((summary.modified, name.clone(), SidebarConversation::Stored(summary)));
                }
            }
        }
        conversations.sort_by_key(|entry| std::cmp::Reverse(entry.0));
        let chats = conversations.into_iter().take(CHAT_LIMIT).map(|(_, project, entry)| {
            let (target, label, icon) = match entry {
                SidebarConversation::Open(session) => {
                    let state = session.read(cx);
                    let icon = if state.status() == Status::NeedsApproval { Lucide::ShieldCheck } else { Lucide::Folder };
                    (Target::Live(session.clone()), state.title(), icon)
                }
                SidebarConversation::Stored(summary) => (Target::Saved(summary.clone()), summary.title.clone().into(), Lucide::Folder),
            };
            Match { target, label, project: Some(project), icon, shortcut: "" }
        }).collect();
        let commands = Command::ALL.into_iter().filter_map(|command| {
            let (label, icon, shortcut) = command.display();
            matches(label, "").then(|| Match { target: Target::Command(command), label: label.into(), project: None, icon, shortcut })
        }).collect();
        Matches { chats, commands }
    }

    fn navigate_palette(&mut self, step: isize, tab: bool, cx: &mut Context<Self>) {
        let Some(palette) = self.palette.as_ref().filter(|palette| palette.is_open()) else { return; };
        if palette.query.read(cx).is_composing() { cx.propagate(); return; }
        let matches = self.palette_matches(&palette.query.read(cx).value(), cx);
        let count = matches.chats.len() + matches.commands.len();
        if count == 0 { return; }
        let selected = palette.selection.as_ref().and_then(|target| matches.rows().position(|row| row.target.matches(target, cx)));
        let next = match selected {
            Some(index) if tab => (0..count as isize).contains(&(index as isize + step)).then_some((index as isize + step) as usize),
            Some(index) => Some((index as isize + step).clamp(0, count as isize - 1) as usize),
            None if tab && step < 0 => Some(count - 1),
            None => Some(0),
        };
        let palette = self.palette.as_mut().unwrap();
        palette.selection = next.and_then(|next| matches.rows().nth(next)).map(|row| row.target.clone());
        if let Some(next) = next {
            palette.scroll.scroll_to_item(matches.row_for_scroll(next));
        }
        cx.notify();
    }

    fn confirm_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(palette) = self.palette.as_ref().filter(|palette| palette.is_open()) else { return; };
        let Some(selection) = &palette.selection else { return; };
        let matches = self.palette_matches(&palette.query.read(cx).value(), cx);
        if let Some(row) = matches.rows().find(|row| row.target.matches(selection, cx)) {
            self.run_palette_target(row.target.clone(), window, cx);
        }
    }

    fn run_palette_target(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        if !self.palette.as_ref().is_some_and(Palette::is_open) { return; }
        self.dismiss_palette(window, cx);
        match target {
            Target::Live(session) => self.open_session(session, window, cx),
            Target::Saved(summary) => self.open_stored(&summary, window, cx),
            Target::Command(command) => {
                self.close_overview(window, cx);
                self.close_settings(window, cx);
                match command {
                    Command::NewChat => self.new_chat(None, window, cx),
                    Command::CloseTab => self.close_active_tab(window, cx),
                    Command::SplitRight => self.split_focused(window, cx),
                    Command::ToggleReview => self.toggle_review(cx),
                    Command::ToggleSidebar => self.toggle_sidebar(window, cx),
                    Command::CommandLog => self.open_review(true, cx),
                }
            }
        }
    }

    pub(super) fn render_palette(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let palette = self.palette.as_ref()?;
        let visible = palette.closing.map_or(1., |closing| {
            window.request_animation_frame();
            let progress = (closing.elapsed().as_secs_f32() / DISMISS_TIME.as_secs_f32()).min(1.);
            (1. - progress).powi(2)
        });
        let backdrop = entrance(Some(palette.opened), Duration::from_millis(180), window);
        let panel = entrance(Some(palette.opened), Duration::from_millis(200), window);
        let viewport = window.viewport_size();
        let top = viewport.height * 0.14;
        let width = px(580.).min(viewport.width - px(32.)) * (0.96 + 0.04 * panel);
        let max_list = px(380.).min(viewport.height - top - px(68.)).max(px(0.));
        let matches = self.palette_matches(&palette.query.read(cx).value(), cx);
        let body = if matches.chats.is_empty() && matches.commands.is_empty() {
            vec![div().id("palette-empty").text_center().test_support().p(px(18.)).text_size(px(13.5))
                .text_color(color(theme::FAINT)).child("没有匹配的结果").into_any_element()]
        } else {
            let mut body = Vec::new();
            let mut index = 0;
            for (label, rows) in [("对话", matches.chats), ("命令", matches.commands)] {
                if rows.is_empty() { continue; }
                body.push(div().px(px(10.)).pt(px(8.)).pb(px(4.)).text_size(px(11.5)).line_height(px(16.))
                    .text_color(color(theme::FAINT)).child(label).into_any_element());
                for row in rows {
                    let selected = palette.selection.as_ref().is_some_and(|target| row.target.matches(target, cx));
                    body.push(render_match(index, row, selected, cx));
                    index += 1;
                }
            }
            body
        };
        Some(div().id("palette-overlay").test_support().key_context(PALETTE_CONTEXT).absolute().size_full().top_0().left_0()
            .on_action(cx.listener(|this, _: &DismissPalette, window, cx| {
                if this.palette.as_ref().is_some_and(|palette| palette.query.read(cx).is_composing()) {
                    cx.propagate();
                } else {
                    this.dismiss_palette(window, cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| this.navigate_palette(-1, false, cx)))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| this.navigate_palette(1, false, cx)))
            .capture_action(cx.listener(|this, _: &InputEnter, window, cx| {
                if this.palette.as_ref().is_some_and(|palette| palette.query.read(cx).is_composing()) {
                    cx.propagate();
                } else {
                    this.confirm_palette(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &PaletteTab, _, cx| this.navigate_palette(1, true, cx)))
            .on_action(cx.listener(|this, _: &PaletteBackTab, _, cx| this.navigate_palette(-1, true, cx)))
            .child(div().id("palette-backdrop").absolute().size_full().occlude().bg(alpha(0_u32, 0.45 * backdrop * visible))
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.dismiss_palette(window, cx))))
            .child(
                v_flex().id("command-palette").test_support().role(Role::Dialog).aria_label(PROMPT)
                    .absolute().left((viewport.width - width) / 2.).top(top + px(6. * (1. - panel))).w(width)
                    .opacity(panel * visible).occlude().overflow_hidden().rounded(px(16.)).bg(color(theme::DIALOG))
                    .border_1().border_color(color(theme::MENU_BORDER))
                    .shadow(vec![BoxShadow { color: theme::shadow(0.5, 0.16), offset: point(px(0.), px(24.)),
                        blur_radius: px(60.), spread_radius: px(0.), inset: false }])
                    .child(
                        h_flex().h(px(50.)).flex_none().px(px(16.)).gap(px(10.)).border_b_1().border_color(color(theme::BADGE_TILE))
                            .child(Icon::new(Lucide::Search).size(px(16.)).text_color(color(theme::MUTED)))
                            .child(div().flex_1().min_w_0().child(Input::new(&palette.query).appearance(false).aria_label(PROMPT)
                                .px_0().text_size(px(15.)).text_color(color(theme::TEXT)))),
                    )
                    .child(div().id("palette-results").test_support().max_h(max_list).overflow_y_scroll()
                        .track_scroll(&palette.scroll).p(px(6.)).children(body))
                    .child(Scrollbar::vertical(&palette.scroll).mode(ScrollbarMode::Always).styles(|styles| {
                        styles.track(|style| style.width(px(10.)).bg(gpui_kit::transparent_black()))
                            .thumb(|style| style.width(px(4.)).inset(px(3.)).radius(px(10.))
                                .bg(color(theme::Tone::new(0x333338, 0xcfcfd6))))
                    })),
            ).into_any_element())
    }
}

fn render_match(index: usize, row: Match, selected: bool, cx: &mut Context<Workspace>) -> AnyElement {
    let target = row.target;
    h_flex().id(("palette-result", index)).test_support().role(Role::Button).aria_selected(selected)
        .w_full().px(px(10.)).py(px(7.)).gap(px(10.)).rounded(px(8.))
        .text_size(px(13.5)).line_height(px(18.)).text_color(color(theme::TEXT_2)).cursor_pointer()
        .when(selected, |row| row.bg(color(theme::MENU_HOVER)).text_color(color(theme::TEXT)))
        .hover(|style| style.bg(color(theme::MENU_HOVER)).text_color(color(theme::TEXT)))
        .on_click(cx.listener(move |this, _, window, cx| this.run_palette_target(target.clone(), window, cx)))
        .child(div().flex_none().size(px(16.)).child(Icon::new(row.icon).size(px(16.)).text_color(color(theme::MUTED))))
        .child(v_flex().flex_1().min_w_0()
            .child(div().whitespace_nowrap().overflow_hidden().text_ellipsis().child(row.label))
            .children(row.project.map(|project| div().mt(px(1.)).text_size(px(12.)).line_height(px(16.))
                .text_color(color(theme::FAINT)).whitespace_nowrap().overflow_hidden().text_ellipsis().child(project))))
        .when(!row.shortcut.is_empty(), |item| item.child(div().flex_none().text_size(px(12.)).text_color(color(theme::FAINT)).child(row.shortcut)))
        .into_any_element()
}
