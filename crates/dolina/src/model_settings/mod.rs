//! Unified model settings and shared picker.
use gpui_kit::TestSupportExt as _;

pub(crate) mod dialogs;
pub(crate) mod menu;

use std::rc::Rc;
use std::time::{Duration, Instant};

use agent_core::{Effort, ModelInfo};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, ClipboardItem, Context, Div, ElementId, Entity, FocusHandle,
    Focusable as _, FontWeight, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Render, Role,
    ScrollHandle, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, StyledText, Subscription,
    Window, div, point, px, relative,
};

use crate::agents::{self, AgentKind};
use crate::host::{AgentHost, AgentStatus};
use crate::model_config::{self as config, Paths, Provider, ProviderModel};
use crate::pane::{self, PickerView};
use crate::theme::{self, Tone, alpha, color};
use crate::widgets::{Trigger, switch};
use crate::workspace::Workspace;

use menu::{Entry, Highlight, Item, action_menu};

pub(super) const CARD: Tone = Tone::new(0x1a1a1c, 0xffffff);
const CARD_LINE: Tone = Tone::new(0x242427, 0xdcdce2);
pub(super) const LIST: Tone = Tone::new(0x161618, 0xffffff);
/// Key context of this page's dialogs. It unbinds the dialog frame's bare-Enter confirm,
/// so Enter activates only the button the user tabbed to.
pub const DIALOG_CONTEXT: &str = "DolinaModelDialog";

const FOLD: Duration = Duration::from_millis(220);
fn compact_count(tokens: u64) -> String {
    pane::format_context_window(tokens)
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
    snapshot: config::UnifiedConfig,
    picker: Picker,
    open: Option<String>,
    changed: Option<Instant>,
    native: bool,
    filter: Entity<InputState>,
    busy: std::collections::BTreeSet<String>,
    menu_focus: FocusHandle,
    highlight: Highlight,
    focus: FocusHandle,
    _picker: Subscription,
    _filter: Subscription,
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

        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("搜索模型名称或 ID"));
        let sub = cx.subscribe(&filter, |_, _, _: &InputEvent, cx| cx.notify());
        let mut page = Self {
            paths,
            snapshot: Default::default(),
            open: None,
            changed: None,
            native: false,
            filter,
            busy: Default::default(),
            _filter: sub,
            picker: Picker {
                agent: None,
                search,
                group: None,
                scroll: ScrollHandle::new(),
                highlight: None,
                effort: None,
            },
            menu_focus: cx.focus_handle(),
            highlight: Highlight::default(),
            focus: cx.focus_handle(),
            _picker: subscription,
        };
        page.refresh(window, cx);
        page
    }
    fn provider(&self, id: &str) -> Option<&Provider> {
        self.snapshot.providers.iter().find(|provider| provider.id == id)
    }
    fn test(&mut self, id: &str, announce: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(provider) = self.provider(id).cloned() else {
            return;
        };
        if provider.pending() || !self.busy.insert(id.to_owned()) {
            return;
        }

        cx.notify();
        let paths = self.paths.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn({
                    let provider = provider.clone();
                    async move { config::test_provider(&paths, &provider) }
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.busy.remove(&provider.id);
                let success = result.is_ok()
                    || (!provider.managed && result.as_ref().is_err_and(|e| e.message.contains("（404）")));
                match result {
                    Ok(fetched) => {
                        if announce {
                            window.push_notification(
                                format!("{} 连接正常 · {} ms", provider.name, fetched.elapsed.as_millis()),
                                cx,
                            );
                        }
                    }
                    Err(error) => {
                        if announce {
                            window.push_notification(format!("{}：{}", provider.name, error.message), cx);
                        }
                    }
                }
                if this
                    .snapshot
                    .provider(&provider.id)
                    .is_some_and(|p| p.base_url == provider.base_url)
                {
                    if success {
                        this.snapshot.offline.remove(&provider.id);
                    } else {
                        this.snapshot.offline.insert(provider.id.clone());
                    }
                    cx.global_mut::<AgentHost>().catalog = this.snapshot.clone();
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
    fn set_picker(&mut self, agent: Option<AgentKind>, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.agent == agent {
            return;
        }
        self.picker.agent = agent;
        self.picker.effort = None;
        self.picker.highlight = None;
        if let Some(agent) = agent {
            let current = self.current_default(agent, cx);
            self.picker.group = None;
            self.picker
                .search
                .update(cx, |search, cx| search.set_value("", window, cx));
            let visible = pane::picker_models(&self.picker_models(agent, cx), self.picker.group.as_deref(), "");
            if let Some(position) = current
                .as_ref()
                .and_then(|model| pane::highlighted_position(&visible, Some(&pane::model_key(model))))
            {
                self.picker.scroll.scroll_to_item(pane::picker_row_index(
                    &visible,
                    position,
                    self.picker.group.is_none(),
                ));
            }
        }
        cx.notify();
    }

    fn picker_visible(&self, cx: &App) -> Vec<ModelInfo> {
        let Some(agent) = self.picker.agent else {
            return Vec::new();
        };
        let query = self.picker.search.read(cx).value();
        pane::picker_models(&self.picker_models(agent, cx), self.picker.group.as_deref(), &query)
            .into_iter()
            .filter(|m| self.snapshot.why(agent, m).is_none())
            .collect()
    }

    fn move_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        let visible = self.picker_visible(cx);
        if visible.is_empty() {
            return;
        }
        let position = pane::highlighted_position(&visible, self.picker.highlight.as_ref());
        let next = pane::move_selection(position, delta, visible.len());
        self.picker.highlight = Some(pane::model_key(&visible[next]));
        self.picker
            .scroll
            .scroll_to_item(pane::picker_row_index(&visible, next, self.picker.group.is_none()));
        cx.notify();
    }

    fn choose_highlighted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let visible = self.picker_visible(cx);
        let chosen = pane::highlighted_position(&visible, self.picker.highlight.as_ref())
            .and_then(|index| visible.get(index))
            .cloned();
        if let (Some(agent), Some(model)) = (self.picker.agent, chosen) {
            self.choose_default(agent, model, window, cx);
        }
    }

    fn current_default(&self, a: AgentKind, cx: &App) -> Option<ModelInfo> {
        cx.global::<AgentHost>().default_choice(a)
    }
    fn picker_models(&self, a: AgentKind, cx: &App) -> Vec<ModelInfo> {
        cx.global::<AgentHost>()
            .choices(a, self.snapshot.default_model.as_ref())
    }
    fn choose_default(&mut self, a: AgentKind, m: ModelInfo, w: &mut Window, cx: &mut Context<Self>) {
        self.choose(a, m, false, w, cx);
    }
    fn choose(&mut self, a: AgentKind, m: ModelInfo, follow: bool, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(reason) = self.snapshot.why(a, &m) {
            w.push_notification(reason, cx);
            return;
        }
        let r = pane::model_key(&m);
        self.edit(w, cx, |c| {
            c.hidden.remove(&r);
            c.default_model = Some(r.clone());
            c.follow_magpie = follow;
            c.last.insert(a.descriptor().id.into(), r);
            Ok(())
        });
        self.set_picker(None, w, cx);
    }
    fn edit(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut config::UnifiedConfig) -> Result<(), String>,
    ) {
        match config::change(&self.paths, f) {
            Ok(mut c) => {
                c.offline = self.snapshot.offline.clone();
                self.snapshot = c;
                cx.global_mut::<AgentHost>().catalog = self.snapshot.clone();
                cx.notify();
            }
            Err(e) => w.push_notification(e, cx),
        }
    }
    fn written(&mut self, open: Option<String>, w: &mut Window, cx: &mut Context<Self>) {
        self.open = open;
        self.filter.update(cx, |f, cx| f.set_value("", w, cx));
        self.refresh(w, cx)
    }
    pub fn catalog_changed(&mut self, c: config::UnifiedConfig, cx: &mut Context<Self>) {
        self.snapshot = c;
        cx.notify();
    }
    pub fn refresh(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.snapshot = config::read(&self.paths);
        if !self.snapshot.errors.is_empty() {
            w.push_notification(self.snapshot.errors.join("\n"), cx);
        }
        cx.global_mut::<AgentHost>().catalog = self.snapshot.clone();
        if self.provider("magpie").is_some() {
            self.test("magpie", false, w, cx)
        }
        cx.notify();
    }
    fn set_shown(&mut self, p: &str, id: &str, on: bool, w: &mut Window, cx: &mut Context<Self>) {
        let r = (format!("pg-{p}"), id.to_owned());
        self.edit(w, cx, |c| {
            if on {
                c.hidden.remove(&r);
            } else if c.default_model.as_ref() == Some(&r) {
                return Err("请先更换默认模型，再隐藏此模型".into());
            } else {
                c.hidden.insert(r);
            }
            Ok(())
        });
    }
    fn delete_provider(&self, id: &str, w: &mut Window, cx: &mut Context<Self>) {
        self.remove(id, None, w, cx)
    }
    fn delete_model(&self, id: &str, m: &str, w: &mut Window, cx: &mut Context<Self>) {
        self.remove(id, Some(m.into()), w, cx)
    }
    fn remove(&self, id: &str, m: Option<String>, w: &mut Window, cx: &mut Context<Self>) {
        let page = cx.entity().downgrade();
        let paths = self.paths.clone();
        let id = id.to_owned();
        let name = m
            .clone()
            .unwrap_or_else(|| self.provider(&id).map(|p| p.name.clone()).unwrap_or_default());
        let loses = self
            .snapshot
            .default_model
            .as_ref()
            .is_some_and(|r| r.0 == format!("pg-{id}") && m.as_ref().is_none_or(|s| *s == r.1));
        dialogs::confirm(
            dialogs::Confirm {
                title: format!("删除「{name}」？"),
                ok: "删除",
                icon: Lucide::Trash,
                lines: vec![vec![
                    Span::Text("仅从 ".into()),
                    Span::Mono("Dolina".into()),
                    Span::Text(format!(
                        " 移除，不会更改智能体配置。{}",
                        if loses {
                            "默认模型将清空，下次发送前需重新选择。"
                        } else {
                            ""
                        }
                    )),
                ]],
                on_ok: Rc::new(move |w, cx| match config::remove(&paths, &id, m.as_deref()) {
                    Ok(()) => {
                        page.update(cx, |p, cx| p.written(m.as_ref().map(|_| id.clone()), w, cx))
                            .ok();
                    }
                    Err(e) => w.push_notification(e, cx),
                }),
            },
            w,
            cx,
        )
    }
    pub(crate) fn open_add_provider(&self, window: &mut Window, cx: &mut Context<Self>) {
        let taken = crate::model_config::read(&self.paths)
            .providers
            .into_iter()
            .map(|p| p.id)
            .collect();
        dialogs::add_provider(cx.entity().downgrade(), self.paths.clone(), taken, window, cx);
    }

    fn taken(&self) -> Vec<String> {
        self.snapshot
            .providers
            .iter()
            .map(|provider| provider.id.clone())
            .collect()
    }

    fn default_row(&self, agent: AgentKind, viewport: f32, cx: &mut Context<Self>) -> AnyElement {
        let current = self.current_default(agent, cx);
        let name = current
            .as_ref()
            .map(pane::model_display_name)
            .unwrap_or_else(|| "选择默认模型".into());
        let icon = current
            .as_ref()
            .and_then(|m| m.provider.strip_prefix("pg-").map(str::to_owned));
        let source = current.as_ref().map(|m| self.source(m)).unwrap_or_default();
        let reason = current.as_ref().and_then(|m| self.snapshot.why(agent, m));
        let hint = if let Some(e) = reason {
            format!("{e}，请重新选择")
        } else if current.is_none() {
            "未设置时，开始对话前需选择模型".into()
        } else if self.snapshot.follow_magpie {
            "跟随 Magpie 的选择，仅影响新对话".into()
        } else if current.as_ref().is_some_and(|m| m.provider.starts_with("native:")) {
            format!("仅用于 {} 的新对话", agent.setup().name)
        } else {
            "所有内置智能体共用，已有对话保持原模型".into()
        };
        let control = {
            let page = cx.entity().downgrade();
            let open_page = page.clone();
            let width = (viewport - 16.).min(690.);
            let aria = format!("默认模型 {name}");
            Popover::new(("ms-default", agent.index()))
                .anchor(Anchor::TopRight)
                .appearance(false)
                .open(self.picker.agent == Some(agent))
                .track_focus(&self.picker.search.read(cx).focus_handle(cx))
                .on_open_change(move |open, window, cx| {
                    open_page
                        .update(cx, |page, cx| page.set_picker(open.then_some(agent), window, cx))
                        .ok();
                })
                .trigger(Trigger::new(move |open| {
                    h_flex()
                        .id(("ms-def-model", agent.index()))
                        .max_w(px(260.))
                        .h(px(30.))
                        .px(px(10.))
                        .gap(px(7.))
                        .rounded(px(9.))
                        .border_1()
                        .border_color(color(if open { theme::BORDER_HOVER } else { theme::LINE }))
                        .bg(color(theme::RAISED))
                        .hover(|style| style.bg(color(theme::RAISED_2)).border_color(color(0x3a3a40)))
                        .cursor_pointer()
                        .role(Role::Button)
                        .aria_label(aria)
                        .aria_expanded(open)
                        .tab_index(0)
                        .focus_visible(|style| style.border_color(color(theme::ACCENT_TEXT)))
                        .text_size(px(13.))
                        .whitespace_nowrap()
                        .when_some(icon, |r, id| r.child(logo(&id, 16.)))
                        .child(div().min_w_0().overflow_hidden().text_ellipsis().child(name))
                        .child(div().flex_none().text_color(color(theme::FAINT)).child(source))
                        .child(Icon::new(Lucide::ChevronDown).size(px(14.)))
                        .into_any_element()
                }))
                .content(move |_, window, cx| {
                    let Some(page) = page.upgrade() else {
                        return div().into_any_element();
                    };
                    let state = page.read(cx);
                    let view = PickerView {
                        agent,
                        swap: false,
                        settings: true,
                        follow: Some(Rc::new({
                            let page = page.clone();
                            move |w, cx| {
                                page.update(cx, |p, cx| {
                                    if let Some(m) = p.picker_models(agent, cx).into_iter().find(|m| {
                                        m.provider == "pg-magpie" && Some(&m.id) == p.snapshot.selected.as_ref()
                                    }) {
                                        p.choose(agent, m, true, w, cx)
                                    } else {
                                        w.push_notification("请先在 Magpie 选择模型", cx)
                                    }
                                })
                            }
                        })),
                        effort: Effort::Medium,
                        efforts: vec![],
                        note: None,
                        current: state.current_default(agent, cx).map(|model| pane::model_key(&model)),
                        models: state.picker_models(agent, cx),
                        search: state.picker.search.clone(),
                        search_focused: state.picker.search.read(cx).focus_handle(cx).is_focused(window),
                        group: state.picker.group.clone(),
                        scroll: state.picker.scroll.clone(),
                        highlight: state.picker.highlight.clone(),
                        width,
                        on_group: Rc::new({
                            let page = page.clone();
                            move |group, window, cx| {
                                page.update(cx, |page, cx| {
                                    page.picker.group = group;
                                    page.picker.highlight = None;
                                    page.picker.scroll.set_offset(point(px(0.), px(0.)));
                                    page.picker.search.update(cx, |search, cx| {
                                        search.set_value("", window, cx);
                                        search.focus(window, cx);
                                    });
                                    cx.notify();
                                })
                            }
                        }),
                        on_model: Rc::new({
                            let page = page.clone();
                            move |model, window, cx| {
                                page.update(cx, |page, cx| page.choose_default(agent, model, window, cx))
                            }
                        }),

                        on_effort: Rc::new(|_, _, _| {}),
                        on_move: Rc::new({
                            let page = page.clone();
                            move |delta, cx| page.update(cx, |page, cx| page.move_highlight(delta, cx))
                        }),
                    };
                    let _ = window;
                    pane::picker_panel(view, cx)
                })
                .into_any_element()
        };

        h_flex()
            .w_full()
            .gap(px(12.))
            .px(px(17.))
            .py(px(14.))
            .when(viewport < 910., |r| r.flex_col().items_start())
            .child(
                v_flex()
                    .min_w_0()
                    .when(viewport >= 910., |r| r.flex_1())
                    .child("默认模型")
                    .child(subtitle(hint)),
            )
            .child(control)
            .into_any_element()
    }
    fn source(&self, m: &ModelInfo) -> String {
        self.provider(m.provider.trim_start_matches("pg-"))
            .map(|p| p.name.clone())
            .unwrap_or_else(|| pane::model_source(m))
    }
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
pub(super) fn small_button(
    id: impl Into<ElementId>,
    glyph: Option<Lucide>,
    label: impl Into<SharedString>,
    kind: Kind,
) -> Stateful<Div> {
    let label = label.into();
    let base = h_flex()
        .id(id)
        .flex_none()
        .h(px(26.))
        .px(px(10.))
        .gap(px(8.))
        .rounded(px(7.))
        .border_1()
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .cursor_pointer()
        .role(Role::Button)
        .aria_label(label.clone())
        .tab_index(0)
        .focus_visible(|style| style.border_color(color(theme::ACCENT_TEXT)));
    let base = match kind {
        Kind::Plain => base
            .bg(color(theme::RAISED))
            .border_color(color(theme::LINE))
            .text_color(color(theme::TEXT_2))
            .hover(|style| style.bg(color(theme::RAISED_2)).border_color(color(0x3a3a40))),
        Kind::Primary => base
            .bg(color(theme::ACCENT))
            .border_color(color(theme::ACCENT))
            .text_color(color(theme::ACCENT_INK))
            .hover(|style| style.bg(color(0xf6c058))),
    };
    base.when_some(glyph, |button, glyph| button.child(Icon::new(glyph).size(px(13.))))
        .child(label)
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
    h_flex()
        .flex_none()
        .h(px(20.))
        .px(px(8.))
        .gap(px(5.))
        .rounded(px(10.))
        .text_size(px(11.5))
        .font_weight(FontWeight::NORMAL)
        .whitespace_nowrap()
        .text_color(ink)
        .bg(fill)
        .child(div().size(px(6.)).rounded_full().bg(ink))
        .child(label.into())
}

fn section(label: &str, count: Option<usize>, hint: &str) -> Div {
    h_flex()
        .mt(px(28.))
        .mb(px(8.))
        .mx(px(2.))
        .gap(px(8.))
        .text_size(px(12.5))
        .text_color(color(theme::MUTED))
        .child(label.to_owned())
        .when_some(count, |row, count| {
            row.child(div().text_color(color(theme::FAINT)).child(count.to_string()))
        })
        .child(div().flex_1())
        .when(!hint.is_empty(), |row| {
            row.child(div().text_color(color(theme::FAINT)).child(hint.to_owned()))
        })
}

fn list(rows: Vec<AnyElement>) -> Div {
    v_flex()
        .w_full()
        .overflow_hidden()
        .rounded(px(14.))
        .border_1()
        .border_color(color(CARD_LINE))
        .bg(color(CARD))
        .children(rows.into_iter().enumerate().map(|(index, row)| {
            div()
                .when(index > 0, |row| row.border_t_1().border_color(color(theme::LINE_SOFT)))
                .child(row)
        }))
}

pub(super) fn stop_mouse(element: impl IntoElement) -> Div {
    div()
        .flex_none()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(element)
}

/// The prototype's `.icon-btn`, with the icon at its own size (`svg.s` 14, `svg.xs` 12).
pub(super) fn glyph_button(id: impl Into<ElementId>, glyph: Lucide, size: f32, icon: f32) -> Stateful<Div> {
    bare_button(id, size).child(Icon::new(glyph).size(px(icon)))
}

pub(super) fn bare_button(id: impl Into<ElementId>, size: f32) -> Stateful<Div> {
    h_flex()
        .id(id)
        .flex_none()
        .size(px(size))
        .justify_center()
        .rounded(px(7.))
        .text_color(color(theme::MUTED))
        .cursor_pointer()
        .hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT)))
}

fn more_trigger(id: impl Into<ElementId>, label: String) -> impl FnOnce(bool) -> AnyElement {
    let id = id.into();
    move |open| {
        glyph_button(id, Lucide::Ellipsis, 28., 14.)
            .test_support()
            .role(Role::Button)
            .aria_label(label)
            .aria_expanded(open)
            .tab_index(0)
            .focus_visible(|style| style.border_1().border_color(color(theme::ACCENT_TEXT)))
            .when(open, |button| {
                button.bg(color(theme::HOVER)).text_color(color(theme::TEXT))
            })
            .into_any_element()
    }
}

/// Rows of a mixed sentence: plain text and mono spans.
pub(super) fn sentence(
    lines: &[Vec<Span>],
    mono: SharedString,
    base: gpui_kit::Hsla,
    strong: gpui_kit::Hsla,
    window: &Window,
) -> AnyElement {
    let style = window.text_style();
    v_flex()
        .children(lines.iter().map(|line| {
            let mut text = String::new();
            let mut runs = Vec::new();
            for span in line {
                let (content, font) = match span {
                    Span::Text(content) => (content, style.font()),
                    Span::Mono(content) => (
                        content,
                        gpui_kit::Font {
                            family: mono.clone(),
                            ..style.font()
                        },
                    ),
                };
                text.push_str(content);
                let ink = if matches!(span, Span::Mono(_)) { strong } else { base };
                runs.push(gpui_kit::TextRun {
                    len: content.len(),
                    font,
                    color: ink,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                });
            }
            div().child(StyledText::new(text).with_runs(runs))
        }))
        .into_any_element()
}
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
        if fold < 1. || fade < 1. {
            window.request_animation_frame();
        }
        let eased = crate::timeline::ease(fold, [0.2, 0.8, 0.2, 1.]);
        let faded = crate::timeline::ease(fade, [0.25, 0.1, 0.25, 1.]);
        if open {
            Self {
                height: eased,
                alpha: faded,
                turn: eased,
            }
        } else {
            Self {
                height: 1. - eased,
                alpha: 1. - faded,
                turn: 1. - eased,
            }
        }
    }
}

fn subtitle(text: impl Into<SharedString>) -> Div {
    div()
        .mt(px(4.))
        .text_size(px(12.5))
        .text_color(color(theme::MUTED))
        .min_w_0()
        .overflow_hidden()
        .text_ellipsis()
        .child(text.into())
}
fn link(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Stateful<Div> {
    let label = text.into();
    h_flex()
        .id(id)
        .gap(px(4.))
        .px(px(4.))
        .py(px(3.))
        .rounded(px(5.))
        .text_size(px(12.5))
        .text_color(color(theme::TEXT_2))
        .tab_index(0)
        .role(Role::Button)
        .aria_label(label.clone())
        .cursor_pointer()
        .hover(|s| s.bg(color(theme::HOVER)).text_color(color(theme::ACCENT_TEXT)))
        .focus_visible(|s| s.bg(alpha(theme::ACCENT, 0.15)))
        .child(label)
}

impl ModelsPage {
    fn run(&mut self, op: &str, id: &str, m: Option<&ProviderModel>, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.provider(id).cloned() else { return };
        let page = cx.entity().downgrade();
        match op {
            "link" => self.panel(Panel::Link, w, cx),
            "test" if p.managed => self.refresh(w, cx),
            "test" if !p.pending() => self.test(id, true, w, cx),
            "test" | "edit" => dialogs::edit_provider(page, self.paths.clone(), self.taken(), p, None, w, cx),
            "add" => dialogs::model_dialog(page, self.paths.clone(), p, m.cloned(), w, cx),
            "delete" => self.remove(id, m.map(|m| m.id.clone()), w, cx),
            "default" => {
                if let Some(m) = m {
                    self.choose_default(cx.global::<AgentHost>().draft_agent(), p.info(m), w, cx)
                }
            }
            "info" => {
                if let Some(m) = m {
                    self.panel(
                        Panel::Info(
                            m.name.clone(),
                            format!(
                                "{} · {}\n上下文 {} · {} · {}\n可用智能体　{}",
                                p.name,
                                m.id,
                                compact_count(m.context_window),
                                if m.image { "支持图片" } else { "仅文本" },
                                if m.reasoning { "支持推理" } else { "常规生成" },
                                compatible(&p, cx)
                            ),
                        ),
                        w,
                        cx,
                    )
                }
            }
            _ => {}
        }
    }
    fn actions(&self, p: &Provider, m: Option<&ProviderModel>, cx: &Context<Self>) -> Vec<Entry> {
        let item = |op: &'static str, name: &'static str, icon| {
            let page = cx.entity().downgrade();
            let id = p.id.clone();
            let model = m.cloned();
            let mut entry = Item::new(name, icon, move |w, cx| {
                page.update(cx, |v, cx| v.run(op, &id, model.as_ref(), w, cx)).ok();
            });
            if op == "delete" {
                entry = entry.danger()
            }
            Entry::Item(entry)
        };
        if let Some(model) = m {
            let mut entries = vec![
                if let Some(reason) = self
                    .snapshot
                    .why(cx.global::<AgentHost>().draft_agent(), &p.info(model))
                {
                    Entry::Item(Item::disabled("设为默认模型", Lucide::Sparkle, reason))
                } else {
                    item("default", "设为默认模型", Lucide::Sparkle)
                },
                item("info", "模型详情", Lucide::ListEnd),
            ];
            if !p.managed {
                entries.extend([
                    item("add", "编辑模型", Lucide::Pencil),
                    item("delete", "删除模型", Lucide::Trash),
                ])
            }
            entries
        } else if p.managed {
            vec![
                item("test", "立即同步", Lucide::RefreshCw),
                item("link", "接入设置", Lucide::Link),
            ]
        } else {
            let mut entries = vec![item("edit", "编辑供应商", Lucide::Pencil)];
            if !p.pending() {
                entries.push(item("test", "测试连接", Lucide::Zap))
            }
            entries.extend([
                item("add", "添加模型", Lucide::Plus),
                Entry::Sep,
                item("delete", "删除供应商", Lucide::Trash),
            ]);
            entries
        }
    }
    fn card(&self, p: &Provider, i: usize, narrow: bool, w: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let open = self.open.as_ref() == Some(&p.id);
        let offline = self.snapshot.offline.contains(&p.id);
        let busy = self.busy.contains(&p.id);
        let status = if p.pending() {
            "待配置"
        } else if busy {
            "正在检测…"
        } else if offline && p.managed {
            "网关离线"
        } else if offline {
            "连接失败"
        } else if p.managed {
            "已同步"
        } else {
            "已连接"
        };
        let id = p.id.clone();
        let label = if p.managed {
            "由 Magpie 自动同步".to_owned()
        } else {
            p.base_url.clone()
        };
        let mut card = v_flex().id(("ms-card", i)).test_support().child(
            h_flex()
                .px(px(17.))
                .gap(px(12.))
                .hover(|s| s.bg(color(theme::HOVER)))
                .child(
                    h_flex()
                        .id(("ms-expand", i))
                        .test_support()
                        .flex_1()
                        .min_w_0()
                        .gap(px(12.))
                        .py(px(14.))
                        .tab_index(0)
                        .cursor_pointer()
                        .role(Role::Button)
                        .aria_label(p.name.clone())
                        .aria_expanded(open)
                        .focus_visible(|s| s.bg(alpha(theme::ACCENT, 0.12)))
                        .child(logo(&p.id, 23.))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(px(14.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(p.name.clone()),
                                )
                                .child(subtitle(label)),
                        )
                        .when(!narrow, |r| r.child(subtitle(format!("{} 个模型", p.models.len()))))
                        .child(
                            h_flex()
                                .gap(px(6.))
                                .text_size(px(12.))
                                .text_color(color(if p.pending() || offline {
                                    theme::ACCENT_TEXT
                                } else {
                                    theme::MUTED
                                }))
                                .child(div().size(px(6.)).rounded_full().bg(color(if p.pending() || offline {
                                    theme::ACCENT
                                } else {
                                    theme::GREEN
                                })))
                                .child(status),
                        )
                        .child(
                            Icon::new(if open {
                                Lucide::ChevronDown
                            } else {
                                Lucide::ChevronRight
                            })
                            .size(px(14.)),
                        )
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.open = (!open).then(|| id.clone());
                            v.changed = (!cx.reduce_motion()).then(Instant::now);
                            v.filter.update(cx, |s, cx| s.set_value("", w, cx));
                            cx.notify()
                        })),
                )
                .child(action_menu(
                    ("ms-more", i),
                    &self.menu_focus,
                    &self.highlight,
                    more_trigger(("ms-more-btn", i), format!("{} 的更多操作", p.name)),
                    self.actions(p, None, cx),
                )),
        );
        if open {
            let action = |op: &'static str, title: &'static str| {
                let id = p.id.clone();
                link(op, title).on_click(cx.listener(move |v, _, w, cx| v.run(op, &id, None, w, cx)))
            };
            let q = self.filter.read(cx).value().trim().to_lowercase();
            let models: Vec<_> = p
                .models
                .iter()
                .enumerate()
                .filter(|(_, m)| format!("{} {}", m.name, m.id).to_lowercase().contains(&q))
                .map(|(j, m)| self.model_row(p, m, j, narrow, cx))
                .collect();
            let age = self.changed.map_or(1., |t| (t.elapsed().as_secs_f32() / 0.18).min(1.));
            if age < 1. {
                w.request_animation_frame()
            }
            let t = crate::timeline::ease(age, [0.2, 0.8, 0.2, 1.]);
            let id = p.id.clone();
            card = card.child(
                v_flex()
                    .px(px(16.))
                    .pb(px(14.))
                    .bg(color(LIST))
                    .border_t_1()
                    .border_color(color(theme::LINE_SOFT))
                    .opacity(t)
                    .relative()
                    .top(px(-4. * (1. - t)))
                    .child(
                        h_flex()
                            .flex_wrap()
                            .py(px(12.))
                            .gap(px(8.))
                            .text_size(px(12.))
                            .text_color(color(theme::MUTED))
                            .child("所有内置智能体共用")
                            .child(div().flex_1())
                            .child(action(
                                "test",
                                if offline {
                                    "重试"
                                } else if p.managed {
                                    "立即同步"
                                } else {
                                    "测试连接"
                                },
                            ))
                            .child(if p.managed {
                                action("link", "接入设置")
                            } else {
                                action("edit", "编辑供应商")
                            }),
                    )
                    .when(p.pending(), |r| {
                        r.child(
                            h_flex()
                                .p(px(9.))
                                .gap(px(10.))
                                .mb(px(10.))
                                .rounded(px(8.))
                                .bg(alpha(theme::ACCENT, 0.09))
                                .text_color(color(theme::ACCENT_TEXT))
                                .text_size(px(12.5))
                                .child(div().flex_1().child("已导入地址和模型，填写 API Key 后即可使用"))
                                .child(
                                    small_button("fill-key", None, "填写密钥", Kind::Primary)
                                        .on_click(cx.listener(move |v, _, w, cx| v.run("edit", &id, None, w, cx))),
                                ),
                        )
                    })
                    .when(offline, |r| {
                        r.child(
                            div()
                                .text_size(px(12.5))
                                .text_color(color(theme::ACCENT_TEXT))
                                .mb(px(8.))
                                .child("请检查连接。下方为上次同步的列表，恢复连接前无法调用。"),
                        )
                    })
                    .child(
                        h_flex()
                            .pb(px(12.))
                            .gap(px(8.))
                            .flex_wrap()
                            .child(
                                h_flex()
                                    .gap(px(6.))
                                    .px(px(9.))
                                    .w(px(if narrow { 180. } else { 260. }))
                                    .h(px(32.))
                                    .rounded(px(8.))
                                    .bg(color(theme::FIELD))
                                    .child(Icon::new(Lucide::Search).size(px(14.)))
                                    .child(div().flex_1().child(Input::new(&self.filter).appearance(false))),
                            )
                            .when(!p.managed, |r| r.child(action("add", "＋ 添加模型")))
                            .child(div().flex_1())
                            .child(subtitle("在对话中显示")),
                    )
                    .child(
                        v_flex()
                            .id(("ms-models", i))
                            .max_h(px(320.))
                            .overflow_y_scroll()
                            .when(models.is_empty(), |r| r.child(subtitle("没有匹配的模型")))
                            .children(models),
                    ),
            );
        }
        card.into_any_element()
    }
    fn model_row(&self, p: &Provider, m: &ProviderModel, j: usize, narrow: bool, cx: &Context<Self>) -> AnyElement {
        let r = pane::model_key(&p.info(m));
        let shown = !self.snapshot.hidden.contains(&r);
        let id = p.id.clone();
        let mid = m.id.clone();
        h_flex()
            .gap(px(13.))
            .py(px(9.))
            .flex_none()
            .hover(|s| s.bg(color(theme::HOVER)))
            .child(
                v_flex()
                    .min_w_0()
                    .flex_1()
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(m.name.clone()),
                            )
                            .when(self.snapshot.default_model.as_ref() == Some(&r), |v| {
                                v.child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(color(theme::ACCENT_TEXT))
                                        .child("默认"),
                                )
                            }),
                    )
                    .child(subtitle(m.id.clone())),
            )
            .when(!narrow, |v| {
                v.child(
                    h_flex()
                        .gap(px(6.))
                        .text_color(color(theme::MUTED))
                        .text_size(px(12.))
                        .when(m.image, |v| v.child(Icon::new(Lucide::Image).size(px(14.))))
                        .when(m.reasoning, |v| v.child(Icon::new(Lucide::Brain).size(px(14.))))
                        .child(compact_count(m.context_window)),
                )
            })
            .child(action_menu(
                ("ms-model-more", j),
                &self.menu_focus,
                &self.highlight,
                more_trigger(("ms-model-more-btn", j), format!("管理 {}", m.name)),
                self.actions(p, Some(m), cx),
            ))
            .child(
                div()
                    .id(("ms-show", j))
                    .test_support()
                    .tab_index(0)
                    .cursor_pointer()
                    .role(Role::Switch)
                    .aria_label(format!("显示 {}", m.name))
                    .focus_visible(|s| s.bg(alpha(theme::ACCENT, 0.2)))
                    .child(switch(shown))
                    .on_click(cx.listener(move |v, _, w, cx| v.set_shown(&id, &mid, !shown, w, cx))),
            )
            .into_any_element()
    }
    fn panel(&self, kind: Panel, w: &mut Window, cx: &mut Context<Self>) {
        let page = cx.entity().downgrade();
        let view = cx.new(|cx| PanelView {
            kind,
            page,
            focus: cx.focus_handle(),
            chosen: Default::default(),
        });
        let focus = view.read(cx).focus.clone();
        dialogs::show(view, 510., 18., Instant::now(), w, cx);
        w.defer(cx, move |w, cx| focus.focus(w, cx));
    }
}

fn compatible(p: &Provider, cx: &App) -> String {
    let names = AgentKind::all()
        .into_iter()
        .filter(|a| p.accepts(*a) && cx.global::<AgentHost>().usable(*a))
        .map(|a| a.setup().name)
        .collect::<Vec<_>>();
    if names.is_empty() {
        "暂无已就绪的兼容智能体".into()
    } else {
        names.join("、")
    }
}

pub(crate) fn logo(id: &str, size: f32) -> AnyElement {
    match id {
        "magpie" | "deepseek" | "openrouter" => gpui_kit::svg()
            .path(format!("agents/{id}.svg"))
            .size(px(size))
            .text_color(color(theme::TEXT))
            .into_any_element(),
        _ => Icon::new(if id == "ollama" {
            Lucide::Monitor
        } else {
            Lucide::Server
        })
        .size(px(size))
        .into_any_element(),
    }
}
impl Render for ModelsPage {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = f32::from(w.viewport_size().width);
        let narrow = viewport < 910.;
        let host = cx.global::<AgentHost>();
        let a = host.draft_agent();
        let trial = host.usable(a)
            && host
                .default_choice(a)
                .is_some_and(|m| self.snapshot.why(a, &m).is_none());
        let on = !self.snapshot.hide_native;
        let mut accounts = vec![
            h_flex()
                .gap(px(12.))
                .px(px(17.))
                .py(px(14.))
                .child(v_flex().flex_1().min_w_0()
                    .child(div().text_size(px(14.)).child("显示智能体自带账号"))
                    .child(subtitle("仅在使用自带订阅时需要登录，不影响统一模型")))
                .child(
                    link("native-show", "")
                        .child(switch(on))
                        .aria_label("显示原生账号")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.edit(w, cx, |c| {
                                if on && c.default_model.as_ref().is_some_and(|r| r.0.starts_with("native:")) {
                                    return Err("请先更换默认模型".into());
                                }
                                c.hide_native = on;
                                Ok(())
                            })
                        })),
                )
                .into_any_element(),
        ];
        if self.native {
            for k in AgentKind::all() {
                let runtime = cx.global::<AgentHost>().get(k);
                if runtime.binary.is_none() {
                    continue;
                }
                let label = match runtime.status {
                    AgentStatus::Ready => "已登录",
                    AgentStatus::NeedsLogin => "未登录",
                    other => runtime.probe_issue.unwrap_or_else(|| other.label()),
                };
                accounts.push(h_flex().px(px(17.)).py(px(14.)).gap(px(12.)).child(agents::mark(k.setup(),23.))
                    .child(div().flex_1().child(format!("{} · {}",k.setup().name,if k==AgentKind::Codex{"ChatGPT"}else{"原生登录"})))
                    .child(subtitle(label)).when(runtime.status == AgentStatus::NeedsLogin,|r|r.child(link(("login",k.index()),"登录说明").on_click(cx.listener(move|v,_,w,cx|v.panel(Panel::Info("使用原生账号".into(),format!("在 {} 中完成登录，再回到「智能体」页面重新检测。登录信息由智能体保管。",k.setup().name)),w,cx))))).into_any_element())
            }
        }
        let mut cards = self
            .snapshot
            .providers
            .iter()
            .enumerate()
            .map(|(i, p)| self.card(p, i, narrow, w, cx))
            .collect::<Vec<_>>();
        let add = |id| {
            small_button(id, Some(Lucide::Plus), "添加供应商", Kind::Primary)
                .test_support()
                .on_click(cx.listener(|v, _, w, cx| v.open_add_provider(w, cx)))
        };
        if cards.is_empty() {
            cards.push(
                v_flex()
                    .items_center()
                    .gap(px(10.))
                    .p(px(26.))
                    .child(Icon::new(Lucide::Server))
                    .child("还没有供应商")
                    .child(subtitle("添加 API、本地服务，或从已有配置导入。"))
                    .child(add("ms-empty-add"))
                    .into_any_element(),
            )
        }
        v_flex()
            .id("models-page")
            .test_support()
            .track_focus(&self.focus)
            .w_full()
            .text_color(color(theme::TEXT))
            .text_size(px(13.5))
            .child(
                h_flex()
                    .gap(px(10.))
                    .flex_wrap()
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(22.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("模型"),
                    )
                    .child(
                        small_button("ms-import", Some(Lucide::Download), "导入配置", Kind::Plain)
                            .test_support()
                            .on_click(
                                cx.listener(|v, _, w, cx| v.panel(Panel::Import(config::candidates(&v.paths)), w, cx)),
                            ),
                    )
                    .child(add("ms-add")),
            )
            .child(section("新对话", None, "").when(trial, |r| {
                r.child(
                    link("ms-try", format!("用 {} 试聊 ›", a.setup().name)).on_click(|_, w, cx| {
                        Workspace::with_global(w, cx, |ws, w, cx| {
                            ws.close_settings(w, cx);
                            ws.new_chat(None, w, cx)
                        })
                    }),
                )
            }))
            .child(list(vec![self.default_row(a, viewport, cx)]))
            .child(section(
                "供应商",
                Some(self.snapshot.providers.len()),
                if narrow {
                    ""
                } else {
                    "配置一次，所有内置智能体共用"
                },
            ))
            .child(list(cards))
            .when(self.provider("magpie").is_none(), |r| {
                r.child(
                    link("ms-link", "接入 Magpie ›")
                        .mt(px(14.))
                        .on_click(cx.listener(|v, _, w, cx| v.panel(Panel::Link, w, cx))),
                )
            })
            .child(h_flex().mt(px(20.)).child(link("native-expand", "").test_support()
                .aria_label("更多选项").aria_expanded(self.native)
                .child(Icon::new(if self.native { Lucide::ChevronDown } else { Lucide::ChevronRight }).size(px(14.)))
                .child("更多选项")
                .on_click(cx.listener(|v, _, _, cx| {v.native = !v.native;cx.notify()}))))
            .when(self.native, |page| page.child(div().mt(px(10.)).child(list(accounts))))
    }
}

enum Panel {
    Link,
    Import(Vec<(&'static str, Provider)>),
    Info(String, String),
}
struct PanelView {
    kind: Panel,
    page: gpui_kit::WeakEntity<ModelsPage>,
    focus: FocusHandle,
    chosen: std::collections::BTreeSet<usize>,
}
impl Render for PanelView {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = self.page.upgrade().unwrap();
        let state = page.read(cx);
        let mut body = v_flex()
            .gap(px(10.))
            .text_size(px(13.))
            .line_height(relative(1.6))
            .text_color(color(theme::MUTED));
        let mut save = None;
        let title = match &self.kind {
            Panel::Info(title, text) => {
                body = body.child(text.clone());
                title.clone()
            }
            Panel::Link => {
                let linked = state.provider("magpie");
                body=body.child("在 Magpie 的插件页添加本地插件，选择下面的目录。然后打开「Agent → Dolina」接入开关。")
                .child(link("bundle","复制插件目录").on_click(cx.listener(|v,_,w,cx|{
                    let Some(page)=v.page.upgrade() else{return};
                    match config::install_bundle(&page.read(cx).paths){
                        Ok(path)=>{cx.write_to_clipboard(ClipboardItem::new_string(path.display().to_string()));w.push_notification("已复制插件目录",cx)}
                        Err(e)=>w.push_notification(e,cx)
                    }
                })))
                .child(h_flex().gap(px(10.)).child(logo("magpie",23.)).child("Magpie").child(div().flex_1()).child(if state.snapshot.offline.contains("magpie"){"网关离线".into()}else{linked.map_or_else(||"等待接入".to_owned(),|p|format!("{} 个模型 · Pi / Codex / Claude / OpenCode / Gemini CLI",p.models.len()))}))
                .child("上游账号和密钥由 Magpie 管理。Dolina 只读取 ~/.dolina/magpie.json 中的网关目录和专用凭据，不改动各智能体的全局配置。");
                save = Some((
                    if linked.is_some() {
                        "重新同步"
                    } else {
                        "检测接入"
                    },
                    true,
                ));
                if linked.is_some() {
                    "Magpie 接入设置".into()
                } else {
                    "接入 Magpie".into()
                }
            }
            Panel::Import(list) => {
                body = body.child("只复制所选供应商的地址和模型。密钥需重新填写，登录凭据和原文件保持不变。");
                if list.is_empty() {
                    body = body.child("未找到可导入的配置")
                }
                for (i, (a, p)) in list.iter().enumerate() {
                    let dup = state
                        .snapshot
                        .providers
                        .iter()
                        .any(|x| x.id == p.id || x.base_url == p.base_url);
                    body = body.child(
                        h_flex()
                            .id(("import", i))
                            .test_support()
                            .py(px(10.))
                            .gap(px(10.))
                            .border_t_1()
                            .border_color(color(theme::LINE_SOFT))
                            .child(dialogs::check_box(self.chosen.contains(&i)))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(p.name.clone())
                                    .child(subtitle(format!("{a} · {}", p.base_url))),
                            )
                            .child(if dup {
                                "已添加".into()
                            } else {
                                format!("{} 个模型", p.models.len())
                            })
                            .when(dup, |r| r.opacity(0.5))
                            .when(!dup, |r| {
                                r.tab_index(0)
                                    .cursor_pointer()
                                    .focus_visible(|s| s.bg(color(theme::HOVER)))
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        if !v.chosen.remove(&i) {
                                            v.chosen.insert(i);
                                        }
                                        cx.notify()
                                    }))
                            }),
                    );
                }
                save = Some(("导入所选", !self.chosen.is_empty()));
                "从智能体导入配置".into()
            }
        };
        v_flex()
            .id("catalog-panel")
            .test_support()
            .key_context(DIALOG_CONTEXT)
            .track_focus(&self.focus)
            .role(Role::Dialog)
            .gap(px(14.))
            .max_h(w.viewport_size().height * 0.85)
            .child(
                h_flex()
                    .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child(title))
                    .child(
                        glyph_button("close-panel", Lucide::X, 24., 14.)
                            .tab_index(0)
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    ),
            )
            .child(body.id("panel-body").overflow_y_scroll())
            .child(
                h_flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        small_button(
                            "cancel",
                            None,
                            if matches!(self.kind, Panel::Import(_)) {
                                "取消"
                            } else {
                                "关闭"
                            },
                            Kind::Plain,
                        )
                        .on_click(|_, w, cx| w.close_dialog(cx)),
                    )
                    .when_some(save, |r, (label, enable)| {
                        r.child(
                            dialogs::button("save", dialogs::Look::Primary, enable)
                                .test_support()
                                .child(label)
                                .when(enable, |btn| {
                                    btn.on_click(cx.listener(move |v, _, w, cx| {
                                        let Some(page) = v.page.upgrade() else { return };
                                        page.update(cx, |p, cx| {
                                            let mut open = Some("magpie".to_string());
                                            if let Panel::Import(list) = &v.kind {
                                                open = None;
                                                let result = config::change(&p.paths, |c| {
                                                    for i in &v.chosen {
                                                        let provider = &list[*i].1;
                                                        if c.providers.iter().any(|x| {
                                                            x.id == provider.id || x.base_url == provider.base_url
                                                        }) {
                                                            return Err(format!("{} 重复，请重新选择", provider.name));
                                                        }
                                                        open.get_or_insert(provider.id.clone());
                                                        c.providers.push(provider.clone());
                                                    }
                                                    Ok(())
                                                });
                                                if let Err(e) = result {
                                                    w.push_notification(e, cx);
                                                    return;
                                                }
                                            }
                                            w.close_dialog(cx);
                                            p.written(open, w, cx);
                                            if matches!(v.kind, Panel::Link) && p.provider("magpie").is_none() {
                                                w.push_notification("尚未检测到 Magpie 接入", cx)
                                            }
                                        })
                                    }))
                                }),
                        )
                    }),
            )
    }
}
