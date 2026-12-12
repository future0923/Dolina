//! The prototype's `.menu`: a header, items with an optional description, separators.
//! Nothing is highlighted when it opens, so Enter does nothing until an arrow key picks an item.
use gpui_kit::TestSupportExt as _;

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, Animation, AnimationExt as _, AnyElement, App, BoxShadow, Context, ElementId, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Role, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    point, px,
};

use crate::agents::{self, AgentKind};
use crate::theme::{self, alpha, color};
use crate::widgets::Trigger;

pub(super) type Run = Rc<dyn Fn(&mut Window, &mut App)>;

pub(crate) enum Entry {
    Header(SharedString),
    Sep,
    Item(Item),
}

pub(crate) enum Lead {
    Icon(Lucide),
    Agent(AgentKind),
}

pub(crate) struct Item {
    pub label: SharedString,
    pub lead: Option<Lead>,
    pub desc: Option<SharedString>,
    pub danger: bool,
    pub checked: bool,
    pub trailing_link: Option<SharedString>,
    pub run: Option<Run>,
    selected: Option<bool>,
}

impl Item {
    pub fn new(label: impl Into<SharedString>, icon: Lucide, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        Self { label: label.into(), lead: Some(Lead::Icon(icon)), desc: None, danger: false, checked: false, trailing_link: None, run: Some(Rc::new(run)), selected: None }
    }

    pub fn disabled(label: impl Into<SharedString>, icon: Lucide, desc: impl Into<SharedString>) -> Self {
        Self { label: label.into(), lead: Some(Lead::Icon(icon)), desc: Some(desc.into()), danger: false, checked: false, trailing_link: None, run: None, selected: None }
    }

    pub(crate) fn choice(label: impl Into<SharedString>, selected: bool, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        Self { label: label.into(), lead: None, desc: None, danger: false, checked: false, trailing_link: None, run: Some(Rc::new(run)), selected: Some(selected) }
    }

    pub fn desc(mut self, desc: impl Into<SharedString>) -> Self {
        self.desc = Some(desc.into());
        self
    }

    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    pub fn agent(mut self, agent: AgentKind) -> Self {
        self.lead = Some(Lead::Agent(agent));
        self
    }

    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }
}

/// Which item the arrow keys have reached in the open menu. Only one menu is open at a time.
#[derive(Clone, Default)]
pub(crate) struct Highlight(Rc<Cell<Option<usize>>>, bool);

impl Highlight {
    pub(crate) fn reset(&self) { self.0.set(None); }
    pub(crate) fn tabbable() -> Self { Self(Rc::new(Cell::new(None)), true) }
}

/// An icon button that opens `entries` below it, or above when there is no room.
pub(crate) fn action_menu(
    id: impl Into<ElementId>,
    focus: &FocusHandle,
    highlight: &Highlight,
    trigger: impl FnOnce(bool) -> AnyElement + 'static,
    entries: Vec<Entry>,
) -> Popover {
    let entries = Rc::new(entries);
    let focus = focus.clone();
    let reset = highlight.clone();
    let highlight = highlight.clone();
    Popover::new(id)
        .anchor(Anchor::TopLeft)
        .offset(px(6.))
        .appearance(false)
        .track_focus(&focus)
        .on_open_change(move |_, _, _| reset.0.set(None))
        .trigger(Trigger::new(trigger))
        .content(move |_, _, cx| render(&entries, &focus, &highlight, cx))
}

pub(crate) fn render(entries: &Rc<Vec<Entry>>, focus: &FocusHandle, highlight: &Highlight, cx: &mut Context<PopoverState>) -> AnyElement {
    let popover = cx.entity();
    let choices = entries.iter().all(|entry| matches!(entry, Entry::Item(item) if item.selected.is_some()));
    let selectable: Vec<usize> = entries.iter().enumerate()
        .filter_map(|(index, entry)| matches!(entry, Entry::Item(Item { run: Some(_), .. })).then_some(index)).collect();
    let current = highlight.0.get();
    let keys = {
        let entries = entries.clone();
        let highlight = highlight.clone();
        let popover = popover.clone();
        move |event: &KeyDownEvent, window: &mut Window, cx: &mut App| {
            let step = match event.keystroke.key.as_str() {
                "up" => -1,
                "tab" if highlight.1 => if event.keystroke.modifiers.shift { -1 } else { 1 },
                "down" => 1,
                "enter" | "space" => {
                    let Some(Entry::Item(Item { run: Some(run), .. })) = highlight.0.get().and_then(|index| entries.get(index)) else { return };
                    cx.stop_propagation();
                    let run = run.clone();
                    popover.update(cx, |state, cx| state.dismiss(window, cx));
                    run(window, cx);
                    return;
                }
                _ => return,
            };
            cx.stop_propagation();
            if selectable.is_empty() { return; }
            let current = highlight.0.get().or_else(|| {
                entries.iter().position(|entry| matches!(entry, Entry::Item(item) if item.selected == Some(true)))
            });
            let position = current.and_then(|index| selectable.iter().position(|item| *item == index));
            let next = match position {
                None if step > 0 => 0,
                None => selectable.len() - 1,
                Some(position) => (position as isize + step).rem_euclid(selectable.len() as isize) as usize,
            };
            highlight.0.set(Some(selectable[next]));
            popover.update(cx, |_, cx| cx.notify());
        }
    };
    let mut menu = v_flex()
        .id("ms-menu").test_support()
        .role(if choices { Role::ListBox } else { Role::Menu })
        .track_focus(focus)
        .min_w(px(220.))
        .max_w(px(320.))
        .p(px(6.))
        .rounded(px(12.))
        .bg(color(theme::MENU))
        .border_1()
        .border_color(color(theme::MENU_BORDER))
        .shadow(vec![BoxShadow { color: theme::shadow(0.45, 0.12), offset: point(px(0.), px(18.)), blur_radius: px(40.), spread_radius: px(0.), inset: false }])
        .on_key_down(keys);
    for (index, entry) in entries.iter().enumerate() {
        menu = match entry {
            Entry::Header(text) => menu.child(div().pt(px(8.)).pb(px(4.)).px(px(10.)).text_size(px(11.5)).text_color(color(theme::FAINT)).child(text.clone())),
            Entry::Sep => menu.child(div().mx(px(4.)).my(px(6.)).h(px(1.)).bg(color(theme::MENU_RULE))),
            Entry::Item(item) => {
                let enabled = item.run.is_some();
                let run = item.run.clone();
                let popover = popover.clone();
                let danger = item.danger;
                let selected = item.selected;
                let ink = if danger { theme::RED } else { theme::TEXT_2 };
                menu.child(h_flex()
                    .id(("ms-menu-item", index))
                    .role(if selected.is_some() { Role::ListBoxOption } else { Role::MenuItem })
                    .when_some(selected, |row, selected| row.aria_selected(selected)
                        .when(selected, |row| row.bg(alpha(theme::BLUE, 0.20)).text_color(color(theme::TEXT))))
                    .aria_label(item.label.clone())
                    .w_full()
                    .gap(px(10.))
                    .py(px(7.))
                    .px(px(10.))
                    .rounded(px(8.))
                    .text_size(px(13.5))
                    .text_color(color(ink))
                    .when(!enabled, |row| row.opacity(0.45))
                    .when(enabled, |row| row.cursor_pointer()
                        .when(current == Some(index), |row| row.bg(color(theme::MENU_HOVER)).when(!item.danger, |row| row.text_color(color(theme::TEXT))))
                        .hover(move |style| { let style = style.bg(if selected == Some(true) { alpha(theme::BLUE, 0.20) } else { color(theme::MENU_HOVER) }); if danger { style } else { style.text_color(color(theme::TEXT)) } })
                        .on_click(move |_, window, cx| {
                            if let Some(run) = &run {
                                popover.update(cx, |state, cx| state.dismiss(window, cx));
                                run(window, cx);
                            }
                        }))
                    .when_some(item.lead.as_ref(), |row, lead| row.child(match lead {
                        Lead::Icon(glyph) => Icon::new(glyph.clone()).size(px(14.)).text_color(color(theme::MUTED)).into_any_element(),
                        Lead::Agent(agent) => agents::mark(agent.setup(), 16.).mx(px(-1.)).into_any_element(),
                    }))
                    .child(v_flex().flex_1().min_w_0()
                        .child(div().line_height(px(19.5)).child(item.label.clone()))
                        .when_some(item.desc.clone(), |text, desc| text.child(
                            div().mt(px(1.)).text_size(px(12.)).line_height(px(16.)).text_color(color(theme::FAINT)).child(desc))))
                    .when_some(item.trailing_link.clone(), |row, label| row.child(h_flex().gap(px(2.)).text_size(px(12.)).text_color(color(theme::ACCENT_TEXT)).child(label).child(Icon::new(Lucide::ChevronRight).size(px(12.)))))
                    .when(item.checked, |row| row.child(Icon::new(Lucide::Check).size(px(14.)).text_color(color(theme::ACCENT)))))
            }
        };
    }
    menu.with_animation("ms-menu-in", Animation::new(Duration::from_millis(160)).with_easing(|t| 1. - (1. - t).powi(4)), |menu, t| {
        menu.relative().top(px(-4. * (1. - t))).opacity(t)
    }).into_any_element()
}
