//! The memory page, laid out as Magpie's Library › Memory: the activity
//! counts, the settings, then the memories by status, scope and search.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use chrono::Datelike as _;
use gpui_kit::Focusable as _;
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::{BoxShadow, ClickEvent, PathBuilder, Subscription, WeakEntity, canvas, point};

use super::super::memory::{self, Memory, MemoryScope, MemoryStatus};
use super::super::memory_stats::{self, Day, StatDay};
use super::super::{distill, embedding};
use super::*;
use crate::agents::AgentKind;
use crate::model_settings::menu;
use crate::widgets::Trigger;

const DESCRIPTION: &str = "Agent 们对你和你的项目的了解，所有 Agent 共用。它们用记忆工具搜索和保存；开启「开场带上记忆摘要」后，新对话开场还会读到摘要。";
const OFF_NOTE: &str = "记忆已关闭：新对话不带记忆，Agent 也搜不到、存不了。已存的记忆都还在，重新打开就能接着用。";
const DISTILL_OFF: &str = "读每段结束的对话，找出值得记住的。Agent 会用你确认的，或另一个对话也说过的";
const TIDY_OFF: &str = "合并重复的记忆，把过时的放到一边。你写的或置顶的不动";
const CANDIDATE_INTRO: &str = "Agent 不会用这些，直到你确认，或另一个对话也说了同样的话。";
const WEEK: [&str; 7] = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"];
/// The detail being written is a new memory, not one already kept.
const NEW: &str = "";
/// How long the page shows what it read before reading the files again.
const FRESH: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Metric {
    Created,
    Recall,
    Updated,
    Cleaned,
}

impl Metric {
    const ALL: [Self; 4] = [Self::Created, Self::Recall, Self::Updated, Self::Cleaned];

    fn name(self) -> &'static str {
        match self {
            Self::Created => "创建率",
            Self::Recall => "召回率",
            Self::Updated => "更新率",
            Self::Cleaned => "清洗率",
        }
    }

    fn about(self) -> &'static str {
        match self {
            Self::Created => "每天新加的记忆：你写的、Agent 存的、从对话里学到的。同一句话再存一次算更新。",
            Self::Recall => "Agent 搜记忆时，至少找到一条的比例。这一页里的搜索不算。",
            Self::Updated => "每天的更新次数：改了内容、类型、范围、原因、标签或置顶，同一句话再存一次，或整理时合并。",
            Self::Cleaned => "这些天里使用中或待确认的记忆，有多少不再使用：你或 Agent 归档、删除，整理时合并或放到一边，或者没人及时确认。",
        }
    }

    fn percent(self) -> bool {
        self == Self::Recall
    }

    /// The day's value; a day without searches has no recall.
    fn day(self, day: &Day) -> Option<f64> {
        match self {
            Self::Created => Some(day.created_total() as f64),
            Self::Recall => (day.searches > 0).then(|| percent(day.found, day.searches)),
            Self::Updated => Some(day.updated as f64),
            Self::Cleaned => Some(day.cleaned_total() as f64),
        }
    }

    fn parts(self, day: &Day) -> Vec<(&'static str, u64)> {
        let count = |counts: &BTreeMap<String, u64>, key: &str| counts.get(key).copied().unwrap_or(0);
        match self {
            Self::Created => vec![
                ("你写的", count(&day.created, memory::FROM_USER)),
                ("Agent 存的", count(&day.created, memory::FROM_AGENT)),
                ("从对话里学到的", count(&day.created, memory::FROM_INFERRED)),
            ],
            Self::Recall => vec![("Agent 搜索", day.searches), ("找到了", day.found), ("带出的记忆", day.recalled)],
            Self::Updated => vec![("更新的记忆", day.updated)],
            Self::Cleaned => vec![
                ("你", count(&day.cleaned, memory_stats::BY_YOU)),
                ("Agent", count(&day.cleaned, memory_stats::BY_AGENT)),
                ("整理", count(&day.cleaned, memory_stats::BY_TIDY)),
                ("没及时确认", count(&day.cleaned, memory_stats::BY_EXPIRY)),
            ],
        }
    }

    /// The tile's value, its unit and the line under it. `live` is how many
    /// memories are in use or waiting now.
    fn tile(self, days: &[StatDay], live: usize) -> (String, &'static str, String) {
        let span = days.len().max(1) as f64;
        let sum = |value: fn(&Day) -> u64| days.iter().map(|day| value(&day.day)).sum::<u64>();
        let per_day = |total: u64| num((total as f64 / span * 10.).round() / 10.);
        match self {
            Self::Created => {
                let total = sum(Day::created_total);
                (per_day(total), "条/天", format!("新加的 {} 个", num(total as f64)))
            }
            Self::Recall => {
                let searches = sum(|day| day.searches);
                let found = sum(|day| day.found);
                if searches == 0 {
                    return ("—".into(), "", "还没有搜索".into());
                }
                let sub = format!("{} 次搜索中找到 {} 次", num(searches as f64), num(found as f64));
                (num(percent(found, searches)), "%", sub)
            }
            Self::Updated => {
                let total = sum(|day| day.updated);
                (per_day(total), "次/天", format!("更新 {} 次", num(total as f64)))
            }
            Self::Cleaned => {
                let cleaned = sum(Day::cleaned_total);
                let of = live as u64 + cleaned;
                let sub = format!("清洗 {} 条", num(cleaned as f64));
                if of == 0 {
                    return ("—".into(), "", sub);
                }
                (num(percent(cleaned, of)), "%", sub)
            }
        }
    }
}

fn percent(part: u64, of: u64) -> f64 {
    (part as f64 / of as f64 * 1000.).round() / 10.
}

/// A count as the page writes it: thousands grouped, at most one decimal.
fn num(value: f64) -> String {
    let tenths = (value * 10.).round() as i64;
    let whole = (tenths / 10).to_string();
    let mut grouped = String::new();
    for (index, digit) in whole.chars().enumerate() {
        if index > 0 && (whole.len() - index) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    match tenths % 10 {
        0 => grouped,
        tenth => format!("{grouped}.{tenth}"),
    }
}

/// The chart's top: the smallest round number at or above `value`.
fn nice(value: f64) -> f64 {
    if value <= 2. {
        return 2.;
    }
    let power = 10f64.powf(value.log10().floor());
    [1., 2., 2.5, 5., 10.].into_iter().map(|step| step * power).find(|step| *step >= value).unwrap_or(10. * power)
}

fn date_name(date: chrono::NaiveDate) -> String {
    format!("{} 月 {} 日", date.month(), date.day())
}

fn weekday(date: chrono::NaiveDate) -> &'static str {
    WEEK[date.weekday().num_days_from_sunday() as usize]
}

/// When something ran: today's and yesterday's by the time, older by the date.
fn when(ms: u64) -> String {
    let Some(at) = chrono::DateTime::from_timestamp_millis(ms as i64) else { return String::new() };
    let at = at.with_timezone(&chrono::Local);
    let days = (chrono::Local::now().date_naive() - at.date_naive()).num_days();
    let time = at.format("%H:%M");
    match days {
        0 => format!("今天 {time}"),
        1 => format!("昨天 {time}"),
        _ => format!("{} {time}", date_name(at.date_naive())),
    }
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Active,
    Candidate,
    Archived,
}

impl Tab {
    fn of(status: MemoryStatus) -> Self {
        match status {
            MemoryStatus::Active => Self::Active,
            MemoryStatus::Candidate => Self::Candidate,
            MemoryStatus::Archived | MemoryStatus::Superseded => Self::Archived,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Active => "使用中",
            Self::Candidate => "待确认",
            Self::Archived => "已归档",
        }
    }
}

/// What the page shows, read from the memory files.
struct Data {
    items: Vec<Memory>,
    /// The last 30 days' counts, today last.
    days: Vec<StatDay>,
    suggestions: Vec<memory::Suggestion>,
    journal: distill::Journal,
    tidy: Option<memory::TidyRun>,
    /// How many characters the opening digest has in the current project.
    digest: usize,
}

impl Data {
    fn load(project: Option<&Path>) -> Self {
        let root = root();
        let items = memory::memories(&root).unwrap_or_default();
        let made = items.iter().map(|item| (item.created, item.origin.as_str())).collect::<Vec<_>>();
        let days = memory_stats::report(&root, 30, &made).unwrap_or_default();
        let suggestions = memory::suggestions(&root, &items);
        let digest = memory::digest(&root, project, None).ok().flatten().map_or(0, |text| text.chars().count());
        Self { days, suggestions, journal: distill::journal(&root), tidy: memory::last_tidy(&root), digest, items }
    }
}

/// The kind and scope picked for the memory being written.
struct Draft {
    kind: String,
    scope: MemoryScope,
    /// The user picked the scope, so changing the kind keeps it.
    scope_picked: bool,
}

struct Page {
    workspace: WeakEntity<Workspace>,
    days: usize,
    chart: Option<Metric>,
    line: bool,
    /// Counts the bar/line switches, so the new style fades in.
    restyled: usize,
    /// The day under the pointer, and the one the arrow keys reached.
    hot: Option<usize>,
    key_hot: Option<usize>,
    advanced: bool,
    scope: Option<MemoryScope>,
    tab: Tab,
    picking: bool,
    picked: BTreeSet<String>,
    anchor: Option<String>,
    /// The next delete of the picked memories is for good.
    sure: bool,
    /// The memory whose detail is open, or NEW.
    open: Option<String>,
    /// The chevron that last turned, and how many turns came before.
    turned: Option<(String, usize)>,
    turns: usize,
    /// The memory whose next delete is for good.
    removing: Option<String>,
    draft: Draft,
    data: Option<(Instant, Rc<Data>)>,
    query: Entity<InputState>,
    text: Entity<TextareaState>,
    tags: Entity<InputState>,
    why: Entity<InputState>,
    plot: FocusHandle,
    add: FocusHandle,
    select: FocusHandle,
    rows: HashMap<String, FocusHandle>,
    boxes: HashMap<String, FocusHandle>,
    _subscriptions: Vec<Subscription>,
}

impl Page {
    fn new(workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("搜索记忆"));
        let text = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 8)
                .submit_on_enter(false)
                .placeholder("一句话写下要记住的，比如：这个仓库用 pnpm，不用 npm")
        });
        let tags = cx.new(|cx| InputState::new(window, cx).placeholder("标签，用逗号分隔"));
        let why = cx.new(|cx| InputState::new(window, cx).placeholder("为什么（可不填）"));
        let searched = workspace.clone();
        let mut subscriptions = vec![cx.subscribe(&query, move |page: &mut Page, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                page.sure = false;
                let _ = searched.update(cx, |_, cx| cx.notify());
            }
        })];
        subscriptions.push(cx.subscribe_in(&text, window, |page: &mut Page, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { secondary: true, .. }) {
                page.save(window, cx);
                page.refresh(cx);
            }
        }));
        for field in [&tags, &why] {
            subscriptions.push(cx.subscribe_in(field, window, |page: &mut Page, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    page.save(window, cx);
                    page.refresh(cx);
                }
            }));
        }
        Self {
            workspace,
            days: 7,
            chart: None,
            line: false,
            restyled: 0,
            hot: None,
            key_hot: None,
            advanced: false,
            scope: None,
            tab: Tab::Active,
            picking: false,
            picked: BTreeSet::new(),
            anchor: None,
            sure: false,
            open: None,
            turned: None,
            turns: 0,
            removing: None,
            draft: Draft { kind: "fact".into(), scope: MemoryScope::All, scope_picked: false },
            data: None,
            query,
            text,
            tags,
            why,
            plot: cx.focus_handle().tab_index(0),
            add: cx.focus_handle().tab_index(0),
            select: cx.focus_handle().tab_index(0),
            rows: HashMap::new(),
            boxes: HashMap::new(),
            _subscriptions: subscriptions,
        }
    }

    fn refresh(&self, cx: &mut App) {
        let _ = self.workspace.update(cx, |_, cx| cx.notify());
    }

    fn data(&mut self, project: Option<&Path>) -> Rc<Data> {
        if let Some((read, data)) = &self.data
            && read.elapsed() < FRESH
        {
            return data.clone();
        }
        let data = Rc::new(Data::load(project));
        self.data = Some((Instant::now(), data.clone()));
        data
    }

    fn row_focus(&mut self, id: &str, cx: &mut App) -> FocusHandle {
        self.rows.entry(id.to_owned()).or_insert_with(|| cx.focus_handle().tab_index(0)).clone()
    }

    fn box_focus(&mut self, id: &str, cx: &mut App) -> FocusHandle {
        self.boxes.entry(id.to_owned()).or_insert_with(|| cx.focus_handle().tab_index(0)).clone()
    }

    fn turn(&mut self, key: &str) {
        self.turns += 1;
        self.turned = Some((key.to_owned(), self.turns));
    }

    /// Opens `item`'s detail, or a new memory's with `item` None.
    fn open(&mut self, item: Option<&Memory>, project: Option<&Path>, window: &mut Window, cx: &mut App) {
        self.removing = None;
        let (text, tags, why) = match item {
            Some(item) => {
                self.open = Some(item.id.clone());
                self.draft = Draft { kind: item.kind.clone(), scope: item.scope.clone(), scope_picked: true };
                (item.text.clone(), item.tags.join(", "), item.why.clone())
            }
            None => {
                self.open = Some(NEW.into());
                self.draft = Draft { kind: "fact".into(), scope: memory::default_scope("fact", project), scope_picked: false };
                (String::new(), String::new(), String::new())
            }
        };
        self.text.update(cx, |input, cx| input.set_value(text, window, cx));
        self.tags.update(cx, |input, cx| input.set_value(tags, window, cx));
        self.why.update(cx, |input, cx| input.set_value(why, window, cx));
    }

    fn close(&mut self) {
        self.open = None;
        self.removing = None;
    }

    /// Moves focus back to the row the detail was open on, or to 添加.
    fn focus_back(&mut self, id: &str, window: &mut Window, cx: &mut App) {
        let handle = if id == NEW { self.add.clone() } else { self.row_focus(id, cx) };
        handle.focus(window, cx);
    }

    fn save(&mut self, window: &mut Window, cx: &mut App) {
        let Some(open) = self.open.clone() else { return };
        let text = self.text.read(cx).value().trim().to_owned();
        if text.is_empty() {
            self.text.focus_handle(cx).focus(window, cx);
            return;
        }
        let tags = self
            .tags
            .read(cx)
            .value()
            .split([',', '，'])
            .map(|tag| tag.trim().to_owned())
            .filter(|tag| !tag.is_empty())
            .collect::<Vec<_>>();
        let input = memory::Input {
            text: Some(text),
            kind: Some(self.draft.kind.clone()),
            scope: Some(self.draft.scope.clone()),
            tags: Some(tags),
            why: Some(self.why.read(cx).value().trim().to_owned()),
            ..memory::Input::default()
        };
        let result = if open == NEW {
            memory::save(&root(), input, memory::FROM_USER, None).map(|_| "已记住")
        } else {
            memory::edit(&root(), &open, input, true).map(|_| "已保存")
        };
        match result {
            Ok(message) => {
                if open == NEW {
                    self.tab = Tab::Active;
                }
                self.close();
                self.data = None;
                self.focus_back(&open, window, cx);
                window.push_notification(message, cx);
            }
            Err(error) => window.push_notification(error, cx),
        }
    }

    /// Picks or unpicks `id`; with `range`, everything from the last one
    /// picked takes that one's state.
    fn pick(&mut self, id: &str, range: bool, ids: &[String]) {
        let to = ids.iter().position(|item| item == id);
        let from = self.anchor.as_ref().filter(|_| range).and_then(|anchor| ids.iter().position(|item| item == anchor));
        if let (Some(from), Some(to)) = (from, to) {
            let on = self.anchor.as_ref().is_some_and(|anchor| self.picked.contains(anchor));
            for item in &ids[from.min(to)..=from.max(to)] {
                if on {
                    self.picked.insert(item.clone());
                } else {
                    self.picked.remove(item);
                }
            }
        } else if !self.picked.remove(id) {
            self.picked.insert(id.to_owned());
        }
        self.anchor = Some(id.to_owned());
        self.sure = false;
    }

    fn pick_all(&mut self, ids: &[String]) {
        if ids.iter().all(|id| self.picked.contains(id)) {
            for id in ids {
                self.picked.remove(id);
            }
        } else {
            self.picked.extend(ids.iter().cloned());
        }
        self.sure = false;
    }

    fn stop_picking(&mut self) {
        self.picking = false;
        self.picked.clear();
        self.anchor = None;
        self.sure = false;
    }
}

/// The background jobs, kept by the app so leaving Settings doesn't lose them.
#[derive(Default)]
struct Jobs {
    /// How many conversations 立即读取 has read, of how many.
    reading: Option<(usize, usize)>,
    stop: Arc<AtomicBool>,
    tidying: bool,
}
impl gpui_kit::Global for Jobs {}

/// A click on the page that changes its state and draws it again.
fn tap(
    page: &Entity<Page>,
    cx: &mut Context<Workspace>,
    run: impl Fn(&mut Page, &ClickEvent, &mut Window, &mut Context<Page>) + 'static,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let page = page.clone();
    cx.listener(move |_, event: &ClickEvent, window, cx| {
        page.update(cx, |page, cx| run(page, event, window, cx));
        cx.notify();
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Look {
    Plain,
    Primary,
    Danger,
    DangerFill,
}

/// The prototype's small button.
fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, look: Look) -> gpui_kit::base::ObservedElement<gpui_kit::Stateful<Div>> {
    let label = label.into();
    let (fill, line, ink, hover) = match look {
        Look::Plain => (color(theme::RAISED), color(theme::LINE), color(theme::TEXT_2), color(theme::RAISED_2)),
        Look::Primary => (color(theme::ACCENT), color(theme::ACCENT), color(theme::ACCENT_INK), theme::alpha(theme::ACCENT, 0.86)),
        Look::Danger => (color(theme::RAISED), color(theme::LINE), color(theme::RED), color(theme::RAISED_2)),
        Look::DangerFill => (color(theme::RED), color(theme::RED), gpui_kit::white(), theme::alpha(theme::RED, 0.86)),
    };
    h_flex()
        .id(id)
        .test_support()
        .role(Role::Button)
        .aria_label(label.clone())
        .tab_index(0)
        .flex_none()
        .h(px(26.))
        .px(px(10.))
        .gap(px(5.))
        .rounded(px(7.))
        .border_1()
        .border_color(line)
        .bg(fill)
        .text_color(ink)
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(move |item| item.bg(hover))
        .focus_visible(|item| item.border_color(color(theme::ACCENT_TEXT)))
        .child(div().min_w_0().truncate().child(label))
}

/// Match the background transition on the prototype's metric tiles and memory rows.
fn hover_fill(
    id: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> (gpui_kit::Hsla, impl Fn(&bool, &mut Window, &mut App) + 'static) {
    use gpui_kit::base::motion::{Transition, transition};
    let hovered = window.use_keyed_state(id.clone(), cx, |_, _| false);
    let progress = transition(format!("{id}-fade"), if *hovered.read(cx) { 1. } else { 0. },
        Transition::new(Duration::from_millis(150)).ease(|t| crate::timeline::ease(t, [0.25, 0.1, 0.25, 1.])), window, cx);
    (theme::alpha(theme::HOVER, progress), cx.listener(move |_, over: &bool, _, cx| {
        hovered.update(cx, |value, _| *value = *over);
        cx.notify();
    }))
}

fn ring() -> Vec<BoxShadow> {
    vec![BoxShadow { color: color(theme::ACCENT), offset: point(px(0.), px(0.)), blur_radius: px(0.), spread_radius: px(2.), inset: false }]
}

/// The prototype's small segmented control.
fn segments(id: &'static str, label: &'static str, items: Vec<AnyElement>) -> AnyElement {
    h_flex()
        .id(id)
        .role(Role::RadioGroup)
        .aria_label(label)
        .flex_none()
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(8.))
        .bg(color(theme::FIELD))
        .border_1()
        .border_color(color(theme::LINE_SOFT))
        .children(items)
        .into_any_element()
}

fn segment(id: impl Into<ElementId>, label: impl Into<SharedString>, on: bool) -> gpui_kit::base::ObservedElement<gpui_kit::Stateful<Div>> {
    let label = label.into();
    h_flex()
        .id(id)
        .test_support()
        .role(Role::RadioButton)
        .aria_label(label)
        .aria_selected(on)
        .tab_index(0)
        .h(px(22.))
        .px(px(9.))
        .gap(px(4.))
        .rounded(px(6.))
        .text_size(px(12.))
        .whitespace_nowrap()
        .cursor_pointer()
        .text_color(color(if on { theme::TEXT } else { theme::MUTED }))
        .when(on, |item| item.bg(color(theme::Tone::new(0x2a2a2d, 0xffffff))).shadow_sm())
        .hover(|item| item.text_color(color(theme::TEXT)))
        .focus_visible(|item| item.border_1().border_color(color(theme::ACCENT_TEXT)))
}

/// A right chevron that turns down as `key` opens, over 150ms when it was
/// the last to turn.
fn chevron(key: &str, open: bool, turned: &Option<(String, usize)>, size: f32, cx: &App) -> AnyElement {
    let icon = Icon::new(IconName::ChevronRight).size(px(size)).flex_none().text_color(color(theme::FAINT));
    let quarter = std::f32::consts::FRAC_PI_2;
    match turned {
        Some((last, turns)) if last == key && !cx.reduce_motion() => icon
            .rotate(gpui_kit::radians(if open { 0. } else { quarter }))
            .with_animation(
                ElementId::NamedInteger(SharedString::from(format!("km-turn-{key}")), *turns as u64),
                Animation::new(Duration::from_millis(150)).with_easing(|t| crate::timeline::ease(t, [0.2, 0.8, 0.2, 1.])),
                move |icon, progress| icon.rotate(gpui_kit::radians(quarter * if open { progress } else { 1. - progress })),
            )
            .into_any_element(),
        _ => icon.rotate(gpui_kit::radians(if open { quarter } else { 0. })).into_any_element(),
    }
}

type Run = Rc<dyn Fn(&mut Window, &mut App)>;

/// A button that opens a menu of `choices`, one checked.
fn picker(
    id: &str,
    label: String,
    aria: &'static str,
    header: &'static str,
    choices: Vec<(String, bool, Run)>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let focus = window
        .use_keyed_state(ElementId::Name(format!("{id}-focus").into()), cx, |_, cx| cx.focus_handle())
        .read(cx)
        .clone();
    let highlight = window
        .use_keyed_state(ElementId::Name(format!("{id}-keys").into()), cx, |_, _| menu::Highlight::tabbable())
        .read(cx)
        .clone();
    let reset = highlight.clone();
    let trigger_id = SharedString::from(id.to_owned());
    let choices = Rc::new(choices);
    Popover::new(ElementId::Name(format!("{id}-menu").into()))
        .appearance(false)
        .anchor(Anchor::TopLeft)
        .offset(px(6.))
        .track_focus(&focus)
        .on_open_change(move |_, _, _| reset.reset())
        .trigger(Trigger::new(move |open| {
            button(ElementId::Name(trigger_id), label.clone(), Look::Plain)
                .aria_label(format!("{aria}：{label}"))
                .aria_expanded(open)
                .max_w(px(200.))
                .when(open, |item| item.bg(color(theme::RAISED_2)))
                .child(Icon::new(IconName::ChevronDown).size(px(12.)).flex_none())
                .into_any_element()
        }))
        .content(move |_, _, cx| {
            let mut rows = vec![menu::Entry::Header(header.into())];
            for (label, selected, run) in choices.iter() {
                let run = run.clone();
                rows.push(menu::Entry::Item(menu::Item::choice(label.clone(), *selected, move |window, cx| run(window, cx))));
            }
            menu::render(&Rc::new(rows), &focus, &highlight, cx)
        })
        .into_any_element()
}

fn update_library(change: impl FnOnce(&mut Library) -> Result<()>, window: &mut Window, cx: &mut App) {
    if let Err(error) = Library::update(&root(), change) {
        window.push_notification(error, cx);
    }
    with_workspace(window, cx);
}

/// A switch that runs `toggle` instead of flipping a library flag.
fn toggle(
    id: &'static str,
    label: &'static str,
    on: bool,
    cx: &mut Context<Workspace>,
    toggle: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) -> AnyElement {
    h_flex()
        .id(id)
        .test_support()
        .role(Role::Switch)
        .aria_label(label)
        .aria_toggled(if on { gpui_kit::Toggled::True } else { gpui_kit::Toggled::False })
        .tab_index(0)
        .cursor_pointer()
        .rounded_full()
        .focus_visible(|item| item.opacity(0.68))
        .child(crate::widgets::switch(on))
        .on_click(cx.listener(move |workspace, _, window, cx| toggle(workspace, window, cx)))
        .into_any_element()
}

fn flag_switch(id: &'static str, label: &'static str, on: bool, change: fn(&mut Library), cx: &mut Context<Workspace>) -> AnyElement {
    switch_control(id.into(), label.into(), on, change, cx).into_any_element()
}

fn icon_tile(icon: IconName) -> Div {
    h_flex()
        .size(px(32.))
        .flex_none()
        .justify_center()
        .rounded(px(9.))
        .bg(color(theme::RAISED))
        .text_color(color(theme::TEXT_2))
        .child(Icon::new(icon).size(px(16.)))
}

/// One row of the settings card: icon, title, the line under it, controls.
fn setting(icon: IconName, title: &'static str, detail: Option<String>, controls: Vec<AnyElement>) -> AnyElement {
    h_flex()
        .flex_wrap()
        .gap_x(px(12.))
        .gap_y(px(8.))
        .min_h(px(58.))
        .pl(px(16.))
        .pr(px(14.))
        .py(px(11.))
        .child(icon_tile(icon))
        .child(
            v_flex()
                .flex_grow(1.)
                .flex_basis(px(240.))
                .min_w_0()
                .child(div().text_size(px(13.5)).text_color(color(theme::TEXT)).child(title))
                .when_some(detail, |body, detail| {
                    body.child(div().mt(px(3.)).text_size(px(12.5)).line_height(relative(1.45)).text_color(color(theme::MUTED)).child(detail))
                }),
        )
        .child(h_flex().flex_wrap().justify_end().ml_auto().gap(px(8.)).children(controls))
        .into_any_element()
}

fn note(text: &'static str) -> AnyElement {
    div().px(px(16.)).py(px(14.)).text_size(px(13.)).line_height(relative(1.6)).text_color(color(theme::FAINT)).child(text).into_any_element()
}

fn page(window: &mut Window, cx: &mut Context<Workspace>) -> Entity<Page> {
    let workspace = cx.entity().downgrade();
    window.use_keyed_state("memory-page", cx, |window, cx| Page::new(workspace, window, cx))
}

pub(crate) fn memory_page(view: crate::plugins::settings_pages::View<'_, '_>) -> AnyElement {
    let crate::plugins::settings_pages::View { state, viewport, workspace, window, cx, .. } = view;
    let page = page(window, cx);
    let memory_on = state.memory;
    let reveal = action("km-reveal", Some(IconName::Folder), "在访达中显示", false)
        .on_click(|_, window, cx| {
            let dir = root().join("memory");
            if let Err(error) = std::fs::create_dir_all(&dir) {
                window.push_notification(error.to_string(), cx);
                return;
            }
            cx.reveal_path(&dir);
        })
        .into_any_element();
    let master = flag_switch("km-source", "跨对话记忆", memory_on, |state| state.memory = !state.memory, cx);
    let head = heading("记忆", DESCRIPTION, vec![reveal, master]);
    if !memory_on {
        return v_flex().child(head).child(list([note(OFF_NOTE)]).mt(px(22.))).into_any_element();
    }
    let project = workspace.plugin_project(cx);
    let data = page.update(cx, |page, _| page.data(project.as_deref()));
    let narrow = viewport <= 760.;
    v_flex()
        .line_height(relative(1.4))
        .child(head)
        .child(activity(&page, &data, narrow, window, cx))
        .child(settings_card(state, &data, window, cx))
        .children(advanced(&page, state, cx))
        .child(toolbar(&page, &data, narrow, project.clone(), window, cx))
        .child(memories(&page, &data, project, workspace, window, cx))
        .into_any_element()
}

fn activity(page: &Entity<Page>, data: &Data, narrow: bool, window: &mut Window, cx: &mut Context<Workspace>) -> AnyElement {
    let (span, chart, line) = {
        let page = page.read(cx);
        (page.days, page.chart, page.line)
    };
    let days = &data.days[data.days.len().saturating_sub(span)..];
    let live = data.items.iter().filter(|item| item.status.live()).count();
    let span_choice = [7, 30].into_iter().map(|n| {
        segment(("km-days", n), format!("{n} 天"), span == n)
            .child(format!("{n} 天"))
            .on_click(tap(page, cx, move |page, _, _, _| {
                page.days = n;
                page.hot = None;
                page.key_hot = None;
            }))
            .into_any_element()
    }).collect();
    let style = chart.map(|_| {
        let marks = [(false, crate::assets::CHART_BARS, "柱状图"), (true, crate::assets::CHART_LINE, "折线图")].map(|(as_line, path, label)| {
            segment(("km-mark", as_line as usize), label, line == as_line)
                .px(px(6.))
                .child(gpui_kit::svg().path(path).size(px(14.)).text_color(color(if line == as_line { theme::TEXT } else { theme::MUTED })))
                .on_click(tap(page, cx, move |page, _, _, _| {
                    if page.line != as_line {
                        page.line = as_line;
                        page.restyled += 1;
                    }
                }))
                .into_any_element()
        });
        segments("km-style", "图表样式", marks.into())
    });
    // The segment's label is its accessible name; the icon shows instead.
    let header = h_flex()
        .justify_between()
        .gap(px(12.))
        .pt(px(10.))
        .pr(px(12.))
        .pb(px(2.))
        .pl(px(16.))
        .child(div().min_w_0().truncate().text_size(px(12.5)).text_color(color(theme::TEXT_2)).child("记忆活动"))
        .child(h_flex().flex_none().gap(px(6.)).children(style).child(segments("km-span", "统计范围", span_choice)));
    let tiles = Metric::ALL
        .iter()
        .enumerate()
        .map(|(index, metric)| tile(page, *metric, index, days, live, chart == Some(*metric), window, cx))
        .collect::<Vec<_>>();
    let columns = if narrow { 2 } else { 4 };
    let mut grid = v_flex().gap(px(2.)).px(px(6.)).pt(px(4.)).pb(px(6.));
    let mut tiles = tiles.into_iter();
    loop {
        let row = tiles.by_ref().take(columns).collect::<Vec<_>>();
        if row.is_empty() {
            break;
        }
        grid = grid.child(h_flex().gap(px(2.)).children(row));
    }
    let body = v_flex()
        .id("memory-usage-stats")
        .test_support()
        .aria_label("记忆活动")
        .child(header)
        .child(grid)
        .when_some(chart, |body, metric| body.child(chart_view(page, metric, days, window, cx)));
    list([body.into_any_element()]).mt(px(22.)).mb(px(12.)).into_any_element()
}

fn tile(page: &Entity<Page>, metric: Metric, index: usize, days: &[StatDay], live: usize, on: bool, window: &mut Window, cx: &mut Context<Workspace>) -> AnyElement {
    let (value, unit, sub) = metric.tile(days, live);
    let values = days.iter().map(|day| metric.day(&day.day)).collect::<Vec<_>>();
    let max = if metric.percent() { 100. } else { values.iter().flatten().fold(0f64, |max, value| max.max(*value)) };
    let last = values.len().saturating_sub(1);
    let spark = h_flex().items_end().gap(px(2.)).h(px(22.)).mt(px(9.)).border_b_1().border_color(color(theme::LINE)).children(
        values.iter().enumerate().map(|(day, value)| {
            let height = match value {
                Some(value) if max > 0. && *value > 0. => (value / max).max(0.12) as f32,
                _ => 0.,
            };
            h_flex().flex_1().min_w(px(1.)).h_full().items_end().justify_center().when(value.is_some(), |column| {
                column.child(
                    div()
                        .w_full()
                        .max_w(px(10.))
                        .h(relative(height))
                        .rounded_t(px(1.5))
                        .bg(if day == last { color(theme::ACCENT) } else { theme::alpha(theme::FAINT, 0.55) }),
                )
            })
        }),
    );
    let tint = theme::alpha(theme::ACCENT, 0.1);
    let (hover, track) = hover_fill(format!("km-tile-hover-{index}"), window, cx);
    v_flex()
        .id(("km-chart", index))
        .test_support()
        .role(Role::Button)
        .aria_label(format!("{}：{value}{unit}", metric.name()))
        .aria_expanded(on)
        .tab_index(0)
        .flex_1()
        .min_w_0()
        .px(px(10.))
        .pt(px(8.))
        .pb(px(10.))
        .rounded(px(9.))
        .cursor_pointer()
        .bg(if on { tint } else { hover }).on_hover(track)
        .focus_visible(|item| item.shadow(ring()))
        .child(div().truncate().text_size(px(11.5)).text_color(color(theme::MUTED)).child(metric.name()))
        .child(
            h_flex()
                .items_baseline()
                .gap(px(3.))
                .mt(px(3.))
                .whitespace_nowrap()
                .child(div().text_size(px(22.)).font_weight(FontWeight::SEMIBOLD).line_height(relative(1.15)).text_color(color(theme::TEXT)).child(value))
                .when(!unit.is_empty(), |item| {
                    item.child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(color(theme::MUTED)).child(unit))
                }),
        )
        .child(div().mt(px(1.)).truncate().text_size(px(11.)).text_color(color(theme::MUTED)).child(sub))
        .child(spark)
        .on_click(tap(page, cx, move |page, _, _, _| {
            page.chart = if page.chart == Some(metric) { None } else { Some(metric) };
            page.hot = None;
            page.key_hot = None;
        }))
        .into_any_element()
}

fn chart_view(page: &Entity<Page>, metric: Metric, days: &[StatDay], window: &mut Window, cx: &mut Context<Workspace>) -> AnyElement {
    let (line, restyled, hot, key_hot, plot) = {
        let page = page.read(cx);
        (page.line, page.restyled, page.hot, page.key_hot, page.plot.clone())
    };
    let n = days.len().max(1);
    let values = days.iter().map(|day| metric.day(&day.day)).collect::<Vec<_>>();
    let top = if metric.percent() { 100. } else { nice(values.iter().flatten().fold(0f64, |max, value| max.max(*value))) };
    let dense = n > 14;
    let shown = hot.or_else(|| plot.is_focused(window).then(|| key_hot.unwrap_or(n - 1)));
    let suffix = if metric.percent() { "%" } else { "" };
    let read_out = match shown.and_then(|index| days.get(index).map(|day| (index, day))) {
        None => h_flex().child(metric.about()),
        Some((index, day)) => {
            let head = div().font_weight(FontWeight::MEDIUM).text_color(color(theme::TEXT_2)).child(format!("{} {}", weekday(day.date), date_name(day.date)));
            match values[index] {
                None => h_flex().child(head).child("没有搜索"),
                Some(value) => h_flex()
                    .child(head)
                    .child(div().font_weight(FontWeight::SEMIBOLD).text_color(color(theme::TEXT)).child(format!("{}{suffix}", num(value))))
                    .children(metric.parts(&day.day).into_iter().filter(|(_, count)| *count > 0 || metric == Metric::Recall).map(|(name, count)| {
                        h_flex().gap(px(4.)).child(name).child(div().text_color(color(theme::TEXT_2)).child(num(count as f64)))
                    })),
            }
        }
    };
    let read_out = read_out
        .flex_wrap()
        .items_baseline()
        .gap_x(px(12.))
        .gap_y(px(4.))
        .min_h(px(18.))
        .text_size(px(12.))
        .text_color(color(theme::MUTED));
    let grid = [1., 0.5].map(|share: f32| {
        div().absolute().left_0().right_0().bottom(relative(share)).h(px(1.)).bg(color(theme::LINE_SOFT)).child(
            div()
                .absolute()
                .right_0()
                .bottom(px(3.))
                .text_size(px(10.5))
                .text_color(color(theme::MUTED))
                .child(format!("{}{suffix}", num(top * share as f64))),
        )
    });
    let columns = h_flex().absolute().inset_0().items_stretch().border_b_1().border_color(color(theme::LINE)).children((0..n).map(|index| {
        let value = values.get(index).copied().flatten();
        let is_hot = shown == Some(index);
        let target = page.clone();
        div()
            .id(("km-col", index))
            .relative()
            .flex_1()
            .min_w_0()
            .flex()
            .items_end()
            .justify_center()
            .px(px(if dense { 1. } else { 2. }))
            .rounded_t(px(6.))
            .when(is_hot && !line, |column| column.bg(color(theme::HOVER)))
            .on_hover(cx.listener(move |_, hovered: &bool, _, cx| {
                if *hovered {
                    target.update(cx, |page, _| page.hot = Some(index));
                    cx.notify();
                }
            }))
            .when(!line, |column| {
                column.when_some(value, |column, value| {
                    let height = if value > 0. { (value / top * 100.).max(1.5) / 100. } else { 0. };
                    column.child(div().w_full().max_w(px(24.)).h(relative(height.min(1.) as f32)).rounded_t(px(if dense { 2. } else { 4. })).bg(color(theme::ACCENT)))
                })
            })
            .when(line && is_hot, |column| column.child(div().absolute().top_0().bottom_0().left(relative(0.5)).w(px(1.)).bg(color(theme::LINE))))
    }));
    let reduce = cx.reduce_motion();
    let fade = move |element: AnyElement, key: &'static str| -> AnyElement {
        if reduce || restyled == 0 {
            return element;
        }
        div()
            .absolute()
            .inset_0()
            .child(element)
            .with_animation(
                (key, restyled),
                Animation::new(Duration::from_millis(160)).with_easing(|t| crate::timeline::ease(t, [0.23, 1., 0.32, 1.])),
                |element, progress| element.opacity(progress),
            )
            .into_any_element()
    };
    let marks = line.then(|| {
        let points = values.iter().map(|value| (value.unwrap_or(0.) / top).min(1.) as f32).collect::<Vec<_>>();
        let drawing = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let count = points.len().max(1) as f32;
                let at = |index: usize, share: f32| {
                    point(
                        bounds.origin.x + bounds.size.width * ((index as f32 + 0.5) / count),
                        bounds.origin.y + bounds.size.height * (1. - share),
                    )
                };
                let bottom = bounds.origin.y + bounds.size.height;
                let mut area = PathBuilder::fill();
                area.move_to(point(at(0, 0.).x, bottom));
                for (index, share) in points.iter().enumerate() {
                    area.line_to(at(index, *share));
                }
                area.line_to(point(at(points.len().saturating_sub(1), 0.).x, bottom));
                area.close();
                if let Ok(path) = area.build() {
                    window.paint_path(path, theme::alpha(theme::ACCENT, 0.06));
                }
                let mut stroke = PathBuilder::stroke(px(2.));
                for (index, share) in points.iter().enumerate() {
                    if index == 0 {
                        stroke.move_to(at(index, *share));
                    } else {
                        stroke.line_to(at(index, *share));
                    }
                }
                if let Ok(path) = stroke.build() {
                    window.paint_path(path, color(theme::ACCENT));
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .bottom(px(1.))
        .into_any_element();
        fade(drawing, "km-line-in")
    });
    let dot = shown.filter(|_| line).and_then(|index| values.get(index).copied().flatten().map(|value| (index, value))).map(|(index, value)| {
        div()
            .absolute()
            .left(relative((index as f32 + 0.5) / n as f32))
            .top(relative(1. - (value / top).min(1.) as f32))
            .ml(px(-6.))
            .mt(px(-6.))
            .size(px(12.))
            .rounded_full()
            .border_2()
            .border_color(color(theme::LANE))
            .bg(color(theme::ACCENT))
    });
    let columns = if line { columns.into_any_element() } else { fade(columns.into_any_element(), "km-bars-in") };
    let leave = page.clone();
    let keys = page.clone();
    let plot_area = div()
        .id("km-plot")
        .test_support()
        .role(Role::List)
        .aria_label(metric.name())
        .track_focus(&plot)
        .relative()
        .h(px(148.))
        .mt(px(20.))
        .rounded(px(4.))
        .focus_visible(|item| item.shadow(ring()))
        .children(grid)
        .child(columns)
        .children(marks)
        .children(dot)
        .on_hover(cx.listener(move |_, hovered: &bool, _, cx| {
            if !*hovered {
                leave.update(cx, |page, _| page.hot = None);
                cx.notify();
            }
        }))
        .on_key_down(cx.listener(move |_, event: &KeyDownEvent, _, cx| {
            let step: isize = match event.keystroke.key.as_str() {
                "left" => -1,
                "right" => 1,
                _ => return,
            };
            cx.stop_propagation();
            keys.update(cx, |page, _| {
                let from = page.hot.or(page.key_hot).unwrap_or(n - 1) as isize;
                page.key_hot = Some((from + step).clamp(0, n as isize - 1) as usize);
                page.hot = None;
            });
            cx.notify();
        }));
    let label = |index: usize| -> String {
        let date = days.get(index).map(|day| day.date).unwrap_or_default();
        if index == n - 1 {
            "今天".into()
        } else if dense {
            date_name(date)
        } else {
            weekday(date).into()
        }
    };
    let axis_text = |text: String| div().text_size(px(10.5)).text_color(color(theme::MUTED)).whitespace_nowrap().child(text);
    let axis = if dense {
        let middle = (n - 1) / 2;
        div()
            .relative()
            .h(px(14.))
            .mt(px(6.))
            .child(div().absolute().left_0().child(axis_text(label(0))))
            .child(h_flex().absolute().left_0().w(relative((middle as f32 + 0.5) / n as f32 * 2.)).justify_center().child(axis_text(label(middle))))
            .child(div().absolute().right_0().child(axis_text(label(n - 1))))
    } else {
        h_flex().mt(px(6.)).children((0..n).map(|index| h_flex().flex_1().min_w_0().justify_center().child(axis_text(label(index)))))
    };
    v_flex()
        .mx(px(12.))
        .py(px(12.))
        .border_t_1()
        .border_color(color(theme::LINE_SOFT))
        .child(read_out)
        .child(plot_area)
        .child(axis)
        .into_any_element()
}

fn settings_card(state: &Library, data: &Data, window: &mut Window, cx: &mut Context<Workspace>) -> AnyElement {
    let (reading, tidying) = {
        let jobs = cx.default_global::<Jobs>();
        (jobs.reading, jobs.tidying)
    };
    let digest = if state.memory_digest {
        let length = if data.digest > 0 { format!(" · 约 {} 字", num(data.digest as f64)) } else { String::new() };
        format!("pi、Codex、OpenCode、Claude Code、Gemini CLI 新对话开场都会读到{length}")
    } else {
        "新对话开场不带摘要，Agent 仍可以搜索记忆".into()
    };
    let digest_row = setting(
        IconName::FileText,
        "开场带上记忆摘要",
        Some(digest),
        vec![flag_switch("km-digest", "开场带上记忆摘要", state.memory_digest, |state| state.memory_digest = !state.memory_digest, cx)],
    );

    let distill_line = match (&state.distill, reading) {
        (None, _) => DISTILL_OFF.to_owned(),
        (Some(_), Some((done, total))) if total > 0 => format!("正在读对话… {done} / {total}"),
        (Some(_), Some(_)) => "正在读对话…".into(),
        (Some(_), None) if data.journal.read_at > 0 => format!(
            "{}读过 · {} 条新的{}",
            crate::workspace::relative_time(SystemTime::UNIX_EPOCH + Duration::from_millis(data.journal.read_at)),
            data.journal.found,
            if state.memory_keep { "已生效" } else { "待确认" }
        ),
        (Some(_), None) => "还没读过对话".into(),
    };
    let mut distill_controls = Vec::new();
    if let Some(current) = &state.distill {
        let models = distill::eligible_models()
            .into_iter()
            .filter_map(|choice| {
                let (provider, model) = choice.split_once(" · ")?;
                let (provider, model) = (provider.to_owned(), model.to_owned());
                let label = format!("{model} · {provider}");
                let selected = current.provider == provider && current.model == model;
                let run: Run = Rc::new(move |window, cx| {
                    let (provider, model) = (provider.clone(), model.clone());
                    update_library(
                        move |state| {
                            state.distill = Some(distill::configure(&provider, &model)?);
                            Ok(())
                        },
                        window,
                        cx,
                    );
                });
                Some((label, selected, run))
            })
            .collect();
        distill_controls.push(picker("km-distill-model", format!("{} · {}", current.model, current.provider), "用的模型", "整理和学习用的模型", models, window, cx));
        let efforts = [("默认", ""), ("低", "low"), ("中", "medium"), ("高", "high")];
        let effort = efforts.iter().find(|(_, value)| *value == state.distill_effort).map_or("默认", |(label, _)| label);
        let effort_choices = efforts
            .into_iter()
            .map(|(label, value)| {
                let run: Run = Rc::new(move |window, cx| {
                    update_library(
                        move |state| {
                            state.distill_effort = value.into();
                            Ok(())
                        },
                        window,
                        cx,
                    )
                });
                (label.to_owned(), label == effort, run)
            })
            .collect();
        distill_controls.push(picker("km-distill-effort", effort.into(), "推理强度", "推理强度", effort_choices, window, cx));
        let day_choices = [1u32, 7, 30]
            .into_iter()
            .map(|days| {
                let run: Run = Rc::new(move |window, cx| {
                    update_library(
                        move |state| {
                            state.distill_days = days;
                            Ok(())
                        },
                        window,
                        cx,
                    )
                });
                (format!("{days} 天"), state.distill_days == days, run)
            })
            .collect();
        distill_controls.push(picker("km-distill-days", format!("{} 天", state.distill_days), "往回读多久的对话", "往回读多久的对话", day_choices, window, cx));
        distill_controls.push(if reading.is_some() {
            button("km-read-stop", "停止", Look::Plain)
                .on_click(cx.listener(|_, _, _, cx| {
                    cx.default_global::<Jobs>().stop.store(true, Ordering::Relaxed);
                }))
                .into_any_element()
        } else {
            button("km-read-now", "立即读取", Look::Plain).on_click(cx.listener(|_, _, window, cx| read_now(window, cx))).into_any_element()
        });
    }
    distill_controls.push(toggle("km-distill", "从对话中学习", state.distill.is_some(), cx, |_, window, cx| {
        update_library(
            |state| {
                if state.distill.take().is_some() {
                    return Ok(());
                }
                let first = distill::eligible_models().into_iter().next().ok_or("先在「模型」页添加一个 OpenAI 兼容供应商，再打开从对话中学习")?;
                let (provider, model) = first.split_once(" · ").ok_or("模型名称无效")?;
                state.distill = Some(distill::configure(provider, model)?);
                Ok(())
            },
            window,
            cx,
        );
    }));
    let distill_row = setting(IconName::MessageCircle, "从对话中学习", Some(distill_line), distill_controls);

    let tidy_line = match (&data.tidy, tidying) {
        _ if !state.memory_tidy => TIDY_OFF.to_owned(),
        (_, true) => "正在整理…".into(),
        (Some(run), false) if run.undone => format!("{}整理过 · 已撤销", when(run.at)),
        (Some(run), false) => format!("{}整理过 · 合并 {} 条，放到一边 {} 条", when(run.at), run.merged, run.archived),
        (None, false) => TIDY_OFF.to_owned(),
    };
    let mut tidy_controls = Vec::new();
    if state.memory_tidy && !tidying && data.tidy.as_ref().is_some_and(|run| !run.undone) {
        tidy_controls.push(button("km-tidy-undo", "撤销", Look::Plain).on_click(cx.listener(|_, _, window, cx| {
            match memory::untidy(&root()) {
                Ok(count) => window.push_notification(format!("已撤销这次整理，{count} 条记忆恢复原样"), cx),
                Err(error) => window.push_notification(error, cx),
            }
            cx.notify();
        })).into_any_element());
    }
    if state.memory_tidy && !tidying && reading.is_none() {
        tidy_controls.push(button("km-tidy", "立即整理", Look::Plain).on_click(cx.listener(|_, _, window, cx| tidy_now(window, cx))).into_any_element());
    }
    tidy_controls.push(flag_switch("km-tidy-on", "每晚整理", state.memory_tidy, |state| state.memory_tidy = !state.memory_tidy, cx));
    let tidy_row = setting(IconName::Moon, "每晚整理", Some(tidy_line), tidy_controls);

    let semantic = match &state.embedding {
        embedding::Mode::Off => "现在只按字词搜索。在知识库设置里选一个嵌入模型后，也能按意思找记忆".to_owned(),
        embedding::Mode::Provider(remote) => format!("按意思找到相关的记忆，不限语言，用 {} 的接口算向量", remote.provider),
        embedding::Mode::MiniLm => format!("按意思找到相关的记忆，不限语言，用 {} 在这台电脑上运行", knowledge::MINI.name),
        embedding::Mode::Local => format!("按意思找到相关的记忆，不限语言，用 {} 在这台电脑上运行", knowledge::BGE.name),
    };
    let go = button("km-go-knowledge", "去知识库设置", Look::Plain)
        .child(Icon::new(IconName::ChevronRight).size(px(12.)))
        .on_click(cx.listener(|workspace, _, window, cx| workspace.show_settings(SettingsTab::Knowledge, window, cx)))
        .into_any_element();
    let semantic_row = setting(IconName::Search, "按意思搜索", Some(semantic), vec![go]);
    list([digest_row, distill_row, tidy_row, semantic_row]).into_any_element()
}

/// 「立即读取」: reads the recent conversations in the background.
fn read_now(window: &mut Window, cx: &mut Context<Workspace>) {
    let library = Library::load(&root()).unwrap_or_default();
    let stop = Arc::new(AtomicBool::new(false));
    {
        let jobs = cx.default_global::<Jobs>();
        jobs.reading = Some((0, 0));
        jobs.stop = stop.clone();
    }
    cx.notify();
    let keep = library.memory_keep;
    let days = library.distill_days;
    let (sender, receiver) = async_channel::unbounded::<(usize, usize)>();
    cx.spawn_in(window, async move |workspace, cx| {
        let flag = stop.clone();
        let reading = cx.background_spawn(async move {
            distill::read_now(&root(), days, &flag, move |done, total| {
                let _ = sender.try_send((done, total));
            })
        });
        let mut total = 0;
        while let Ok((done, of)) = receiver.recv().await {
            total = of;
            let _ = workspace.update(cx, |_, cx| {
                cx.default_global::<Jobs>().reading = Some((done, of));
                cx.notify();
            });
        }
        let result = reading.await;
        let _ = workspace.update_in(cx, |_, window, cx| {
            cx.default_global::<Jobs>().reading = None;
            let message = match result {
                Err(error) => error,
                Ok(_) if stop.load(Ordering::Relaxed) => "已停止，剩下的对话下次再读".into(),
                Ok(0) => format!("读完 {total} 段对话，没有新的记忆"),
                Ok(found) => format!("读完 {total} 段对话：{found} 条新记忆{}", if keep { "已生效" } else { "待确认" }),
            };
            window.push_notification(message, cx);
            cx.notify();
        });
    })
    .detach();
}

/// 「立即整理」: tidies in the background.
fn tidy_now(window: &mut Window, cx: &mut Context<Workspace>) {
    cx.default_global::<Jobs>().tidying = true;
    cx.notify();
    cx.spawn_in(window, async move |workspace, cx| {
        let result = cx.background_spawn(async move { memory::tidy(&root()) }).await;
        let _ = workspace.update_in(cx, |_, window, cx| {
            cx.default_global::<Jobs>().tidying = false;
            let message = match result {
                Ok(run) => format!("整理完成：合并 {} 条，放到一边 {} 条", run.merged, run.archived),
                Err(error) => error,
            };
            window.push_notification(message, cx);
            cx.notify();
        });
    })
    .detach();
}

fn advanced(page: &Entity<Page>, state: &Library, cx: &mut Context<Workspace>) -> Option<AnyElement> {
    if !state.memory_digest && state.distill.is_none() {
        return None;
    }
    let (chosen, turned) = {
        let page = page.read(cx);
        (page.advanced, page.turned.clone())
    };
    let open = chosen || (state.memory_digest && !state.memory_digest_why) || (state.distill.is_some() && state.memory_keep);
    let more = h_flex()
        .id("km-adv")
        .test_support()
        .role(Role::Button)
        .aria_label("高级")
        .aria_expanded(open)
        .tab_index(0)
        .self_start()
        .h(px(22.))
        .px(px(4.))
        .mx(px(2.))
        .mt(px(18.))
        .mb(px(8.))
        .gap(px(4.))
        .rounded(px(6.))
        .text_size(px(12.5))
        .text_color(color(theme::MUTED))
        .cursor_pointer()
        .hover(|item| item.text_color(color(theme::TEXT_2)))
        .focus_visible(|item| item.border_1().border_color(color(theme::ACCENT_TEXT)))
        .child("高级")
        .child(chevron("adv", open, &turned, 12., cx))
        .on_click(tap(page, cx, move |page, _, _, _| {
            page.advanced = !open;
            page.turn("adv");
        }));
    let mut rows = Vec::new();
    if open && state.memory_digest {
        rows.push(setting(
            IconName::Rows3,
            "摘要里带上原因",
            None,
            vec![flag_switch("km-digest-why", "摘要里带上原因", state.memory_digest_why, |state| state.memory_digest_why = !state.memory_digest_why, cx)],
        ));
    }
    if open && state.distill.is_some() {
        rows.push(setting(
            IconName::CircleCheck,
            "学到的立即生效",
            None,
            vec![flag_switch("km-keep", "学到的立即生效", state.memory_keep, |state| state.memory_keep = !state.memory_keep, cx)],
        ));
    }
    Some(v_flex().child(more).when(!rows.is_empty(), |body| body.child(list(rows).id("km-adv-rows"))).into_any_element())
}

fn shown(page: &Page, data: &Data, query: &str) -> Vec<Memory> {
    let pool = data
        .items
        .iter()
        .filter(|item| Tab::of(item.status) == page.tab && page.scope.as_ref().is_none_or(|scope| &item.scope == scope))
        .cloned()
        .collect();
    if query.is_empty() {
        let mut items: Vec<Memory> = pool;
        items.sort_by_key(|m| (std::cmp::Reverse(m.pinned), std::cmp::Reverse(m.updated)));
        items
    } else {
        memory::find(pool, query)
    }
}

fn toolbar(page: &Entity<Page>, data: &Data, narrow: bool, project: Option<PathBuf>, window: &mut Window, cx: &mut Context<Workspace>) -> AnyElement {
    let (tab, picking, scope, query_state, add, select) = {
        let page = page.read(cx);
        (page.tab, page.picking, page.scope.clone(), page.query.clone(), page.add.clone(), page.select.clone())
    };
    let query = query_state.read(cx).value().trim().to_owned();
    let count = |tab: Tab| data.items.iter().filter(|item| Tab::of(item.status) == tab).count();
    let mut tabs = vec![Tab::Active];
    if count(Tab::Candidate) > 0 || tab == Tab::Candidate {
        tabs.push(Tab::Candidate);
    }
    tabs.push(Tab::Archived);
    let status = tabs
        .into_iter()
        .map(|choice| {
            let n = count(choice);
            segment(SharedString::from(format!("km-status-{}", choice.label())), choice.label(), tab == choice)
                .child(choice.label())
                .when(n > 0, |item| {
                    item.child(div().text_color(color(if tab == choice { theme::MUTED } else { theme::FAINT })).child(format!("· {n}")))
                })
                .on_click(tap(page, cx, move |page, _, _, _| {
                    page.tab = choice;
                    page.close();
                    page.picked.clear();
                    page.sure = false;
                }))
                .into_any_element()
        })
        .collect();
    let mut scopes = Vec::<MemoryScope>::new();
    for item in &data.items {
        if !scopes.contains(&item.scope) {
            scopes.push(item.scope.clone());
        }
    }
    let scope_label = scope.as_ref().map_or_else(|| "全部".to_owned(), MemoryScope::label);
    let mut choices = Vec::new();
    for choice in std::iter::once(None).chain(scopes.into_iter().map(Some)) {
        let target = page.clone();
        let label = choice.as_ref().map_or_else(|| "所有地方和项目".to_owned(), MemoryScope::label);
        let selected = choice == scope;
        let run: Run = Rc::new(move |window, cx| {
            target.update(cx, |page, _| {
                page.scope = choice.clone();
                page.picked.clear();
            });
            with_workspace(window, cx);
        });
        choices.push((label, selected, run));
    }
    let scope_menu = scope_picker(scope_label, choices, cx);
    let shown_count = shown(page.read(cx), data, &query).len();
    let search = h_flex()
        .id("km-q")
        .when(narrow, |item| item.w_full())
        .when(!narrow, |item| item.flex_shrink(1.).flex_basis(px(260.)))
        .min_w(px(160.))
        .h(px(30.)).rounded(px(8.)).border_1()
        .border_color(color(if query_state.focus_handle(cx).is_focused(window) { theme::BORDER_HOVER } else { theme::LINE }))
        .bg(color(theme::DIALOG_FIELD))
        .child(Input::new(&query_state).appearance(false).prefix(Icon::new(IconName::Search).size(px(13.))).h(px(30.)).aria_label("搜索记忆"));
    h_flex()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .mt(px(22.))
        .mb(px(10.))
        .child(search)
        .child(scope_menu)
        .child(segments("km-status", "记忆状态", status))
        .child(div().flex_1())
        .when(picking || shown_count > 1, |bar| {
            bar.child(
                button("km-select", if picking { "完成" } else { "选择" }, Look::Plain)
                    .track_focus(&select)
                    .on_click(tap(page, cx, move |page, _, window, cx| {
                        let on = !page.picking;
                        page.stop_picking();
                        page.picking = on;
                        page.close();
                        if !on {
                            page.select.focus(window, cx);
                        }
                    })),
            )
        })
        .child(
            button("km-new", "添加", Look::Plain)
                .flex_row_reverse()
                .track_focus(&add)
                .child(Icon::new(IconName::Plus).size(px(13.)))
                .on_click({
                    tap(page, cx, move |page, _, window, cx| {
                        page.stop_picking();
                        page.open(None, project.as_deref(), window, cx);
                        let text = page.text.clone();
                        window.on_next_frame(move |window, cx| text.focus_handle(cx).focus(window, cx));
                    })
                }),
        )
        .into_any_element()
}

/// The scope filter, drawn as the prototype's `.ex-scope`.
fn scope_picker(label: String, choices: Vec<(String, bool, Run)>, cx: &mut Context<Workspace>) -> AnyElement {
    let _ = cx;
    let choices = Rc::new(choices);
    Popover::new("km-scope-menu")
        .appearance(false)
        .anchor(Anchor::TopLeft)
        .offset(px(6.))
        .trigger(Trigger::new(move |open| {
            h_flex()
                .id("km-scope")
                .test_support()
                .role(Role::Button)
                .aria_label(format!("在哪里生效：{label}"))
                .aria_expanded(open)
                .tab_index(0)
                .h(px(28.))
                .px(px(9.))
                .gap(px(6.))
                .rounded(px(8.))
                .border_1()
                .border_color(color(if open { theme::BORDER_HOVER } else { theme::LINE }))
                .bg(color(theme::DIALOG_FIELD))
                .text_size(px(12.5))
                .text_color(color(theme::TEXT_2))
                .whitespace_nowrap()
                .cursor_pointer()
                .hover(|item| item.border_color(color(theme::BORDER_HOVER)))
                .focus_visible(|item| item.border_color(color(theme::ACCENT_TEXT)))
                .child(label.clone())
                .child(Icon::new(IconName::ChevronDown).size(px(12.)).text_color(color(theme::FAINT)))
                .into_any_element()
        }))
        .content(move |_, window, cx| {
            let focus = window.use_keyed_state("km-scope-focus", cx, |_, cx| cx.focus_handle()).read(cx).clone();
            let highlight = window.use_keyed_state("km-scope-keys", cx, |_, _| menu::Highlight::tabbable()).read(cx).clone();
            let mut rows = vec![menu::Entry::Header("在哪里生效".into())];
            for (label, selected, run) in choices.iter() {
                let run = run.clone();
                rows.push(menu::Entry::Item(menu::Item::choice(label.clone(), *selected, move |window, cx| run(window, cx))));
            }
            menu::render(&Rc::new(rows), &focus, &highlight, cx)
        })
        .into_any_element()
}

fn memories(
    page: &Entity<Page>,
    data: &Data,
    project: Option<PathBuf>,
    workspace: &Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let query = page.read(cx).query.read(cx).value().trim().to_owned();
    let items = shown(page.read(cx), data, &query);
    let ids = Rc::new(items.iter().map(|item| item.id.clone()).collect::<Vec<_>>());
    page.update(cx, |page, _| {
        if page.picking && ids.is_empty() {
            page.stop_picking();
        }
        page.picked.retain(|id| ids.contains(id));
    });
    let (tab, picking, scope_set, open) = {
        let page = page.read(cx);
        (page.tab, page.picking, page.scope.is_some(), page.open.clone())
    };
    let mut body = v_flex();
    if tab == Tab::Active && query.is_empty() && !scope_set && !picking && !data.suggestions.is_empty() {
        body = body.child(suggestions(page, data, cx));
    }
    if tab == Tab::Candidate && !items.is_empty() {
        body = body.child(div().mx(px(2.)).mb(px(10.)).text_size(px(12.5)).text_color(color(theme::MUTED)).child(CANDIDATE_INTRO));
    }
    let projects = workspace.project_dirs();
    let mut rows = Vec::new();
    if open.as_deref() == Some(NEW) {
        rows.push(detail(page, None, &projects, project.clone(), window, cx));
    }
    for item in &items {
        rows.push(memory_row(page, item, &ids, &projects, project.clone(), window, cx));
    }
    if items.is_empty() && open.as_deref() != Some(NEW) {
        rows.push(note(if !query.is_empty() || scope_set {
            "没有匹配的记忆。"
        } else {
            match tab {
                Tab::Candidate => "没有要确认的。",
                Tab::Archived => "没有归档的记忆。",
                Tab::Active => "还没有记忆。对 Agent 说「记住：…」，或在这里添加。",
            }
        }));
    }
    body = body.child(list(rows));
    if picking {
        body = body.child(pick_bar(page, &ids, cx));
    }
    body.into_any_element()
}

/// What 「做成技能」 says: who the new skill goes to, when not every agent.
fn skill_made(name: &str) -> String {
    let agents = super::super::Library::load(&root()).ok()
        .and_then(|library| library.skills.into_iter().find(|skill| skill.name == name))
        .and_then(|skill| skill.agents)
        .filter(|agents| !agents.is_empty());
    match agents {
        Some(agents) => format!(
            "已做成技能，只交给 {}，在「技能」页可以看到",
            agents.iter().map(|agent| memory::agent_name(agent)).collect::<Vec<_>>().join("、"),
        ),
        None => "已做成技能，在「技能」页可以看到".into(),
    }
}

fn suggestions(page: &Entity<Page>, data: &Data, cx: &mut Context<Workspace>) -> AnyElement {
    let rows = data.suggestions.iter().enumerate().map(|(index, suggestion)| {
        let global = suggestion.to == memory::Promote::Global;
        let detail = if global {
            format!("在 {} 里都学到了", suggestion.projects.join("、"))
        } else {
            format!("被搜到 {} 次", suggestion.uses)
        };
        let take = suggestion.clone();
        let key = suggestion.key.clone();
        let accept = button(("km-sugg", index), if global { "到处都用" } else { "做成技能" }, Look::Plain)
            .on_click(tap(page, cx, move |page, _, window, cx| {
                let result = match take.to {
                    memory::Promote::Global => memory::promote(&root(), &take.ids).map(|_| "现在到处都用这条".to_owned()),
                    memory::Promote::Skill => memory::make_skill(&root(), &take.ids[0]).map(|name| skill_made(&name)),
                };
                match result {
                    Ok(message) => window.push_notification(message, cx),
                    Err(error) => window.push_notification(error, cx),
                }
                page.data = None;
                page.add.focus(window, cx);
            }))
            .into_any_element();
        let later = button(("km-sugg-no", index), "暂不", Look::Plain)
            .on_click(tap(page, cx, move |page, _, window, cx| {
                if let Err(error) = memory::decline(&root(), &key) {
                    window.push_notification(error, cx);
                }
                page.data = None;
                page.add.focus(window, cx);
            }))
            .into_any_element();
        h_flex()
            .min_h(px(58.))
            .pl(px(16.))
            .pr(px(14.))
            .py(px(11.))
            .gap(px(12.))
            .child(icon_tile(if global { IconName::LayoutDashboard } else { IconName::Wand }))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().text_size(px(13.5)).text_color(color(theme::TEXT)).child(first_line(&suggestion.text).to_owned()))
                    .child(div().mt(px(3.)).truncate().text_size(px(12.5)).text_color(color(theme::MUTED)).child(detail)),
            )
            .child(h_flex().flex_none().gap(px(8.)).child(accept).child(later))
            .into_any_element()
    });
    list(rows.collect::<Vec<_>>()).mb(px(10.)).into_any_element()
}

fn memory_row(
    page: &Entity<Page>,
    item: &Memory,
    ids: &Rc<Vec<String>>,
    projects: &[PathBuf],
    project: Option<PathBuf>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let id = item.id.clone();
    let (picking, picked, open, turned) = {
        let page = page.read(cx);
        (page.picking, page.picked.contains(&id), !page.picking && page.open.as_deref() == Some(id.as_str()), page.turned.clone())
    };
    let focus = page.update(cx, |page, cx| page.row_focus(&id, cx));
    let from = item
        .sources
        .iter()
        .rev()
        .find(|source| !source.agent.is_empty())
        .filter(|_| item.origin == memory::FROM_AGENT || item.origin == memory::FROM_INFERRED)
        .map(|source| format!("来自 {}", memory::agent_name(&source.agent)));
    let sub = std::iter::once(item.scope.label())
        .chain(item.tags.iter().map(|tag| format!("#{tag}")))
        .chain(from)
        .collect::<Vec<_>>()
        .join(" · ");
    let tag = |text: &'static str| {
        h_flex().h(px(18.)).px(px(6.)).rounded(px(5.)).bg(color(theme::RAISED)).text_size(px(11.)).text_color(color(theme::MUTED)).child(text)
    };
    let name = if open { item.text.clone() } else { first_line(&item.text).to_owned() };
    let main_id = id.clone();
    let keyed = item.clone();
    let range_ids = ids.clone();
    let draft_project = project.clone();
    let (hover, track) = hover_fill(format!("km-row-hover-{id}"), window, cx);
    let main = h_flex()
        .id(SharedString::from(format!("km-open-{id}")))
        .test_support()
        .role(Role::Button)
        .aria_label(first_line(&item.text).to_owned())
        .when(!picking, |row| row.aria_expanded(open).track_focus(&focus))
        .flex_1()
        .min_w_0()
        .gap(px(12.))
        .pl(px(16.))
        .pr(px(14.))
        .py(px(11.))
        .cursor_pointer()
        .bg(hover).on_hover(track)
        .focus_visible(|row| row.shadow(ring()))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(13.5))
                        .line_height(relative(1.5))
                        .text_color(color(theme::TEXT))
                        .when(!open, |text| text.truncate())
                        .child(name),
                )
                .child(div().mt(px(2.)).truncate().text_size(px(12.)).text_color(color(theme::FAINT)).child(sub)),
        )
        .child(
            h_flex()
                .flex_none()
                .gap(px(5.))
                .when(item.pinned, |tags| tags.child(tag("置顶")))
                .child(tag(memory::kind_name(&item.kind))),
        )
        .when(!picking, |row| row.child(chevron(&id, open, &turned, 12., cx)))
        .on_click(tap(page, cx, move |page, event, window, cx| {
            if page.picking {
                page.pick(&main_id, event.modifiers().shift, &range_ids);
                return;
            }
            page.turn(&main_id);
            if page.open.as_deref() == Some(main_id.as_str()) {
                page.close();
            } else {
                page.open(Some(&keyed), project.as_deref(), window, cx);
            }
        }));
    let row = h_flex()
        .items_center()
        .when(picked, |row| row.bg(theme::alpha(theme::ACCENT, 0.06)))
        .when(picking, |row| row.child(pick_box(page, &id, picked, first_line(&item.text).to_owned(), ids, cx)))
        .child(main);
    v_flex()
        .child(row)
        .when(open, |body| body.child(detail(page, Some(item), projects, draft_project, window, cx)))
        .into_any_element()
}

fn pick_box(page: &Entity<Page>, id: &str, picked: bool, label: String, ids: &Rc<Vec<String>>, cx: &mut Context<Workspace>) -> AnyElement {
    let focus = page.update(cx, |page, cx| page.box_focus(id, cx));
    let click_id = id.to_owned();
    let key_id = id.to_owned();
    let click_ids = ids.clone();
    let key_ids = ids.clone();
    let keys = page.clone();
    h_flex()
        .id(SharedString::from(format!("km-pick-{id}")))
        .test_support()
        .role(Role::CheckBox)
        .aria_label(label)
        .aria_toggled(if picked { gpui_kit::Toggled::True } else { gpui_kit::Toggled::False })
        .track_focus(&focus)
        .flex_none()
        .size(px(15.))
        .ml(px(16.))
        .mr(px(-4.))
        .justify_center()
        .rounded(px(4.))
        .border_1()
        .border_color(color(if picked { theme::ACCENT } else { theme::BORDER_HOVER }))
        .bg(color(if picked { theme::ACCENT } else { theme::FIELD }))
        .cursor_pointer()
        .focus_visible(|item| item.shadow(ring()))
        .when(picked, |item| item.child(Icon::new(IconName::Check).size(px(11.)).text_color(color(theme::ACCENT_INK))))
        .on_click(tap(page, cx, move |page, event, _, _| page.pick(&click_id, event.modifiers().shift, &click_ids)))
        .on_key_down(cx.listener(move |_, event: &KeyDownEvent, window, cx| {
            let key = event.keystroke.key.as_str();
            let modifiers = &event.keystroke.modifiers;
            let handled = keys.update(cx, |page, cx| {
                match key {
                    "escape" => {
                        page.stop_picking();
                        page.select.focus(window, cx);
                    }
                    "a" if modifiers.platform || modifiers.control => page.pick_all(&key_ids),
                    "up" | "down" => {
                        let Some(at) = key_ids.iter().position(|item| *item == key_id) else { return false };
                        let next = if key == "down" { at + 1 } else { at.wrapping_sub(1) };
                        let Some(next) = key_ids.get(next).cloned() else { return true };
                        if modifiers.shift {
                            if page.anchor.is_none() {
                                page.anchor = Some(key_id.clone());
                            }
                            page.pick(&next, true, &key_ids);
                        }
                        page.box_focus(&next, cx).focus(window, cx);
                    }
                    _ => return false,
                }
                true
            });
            if handled {
                cx.stop_propagation();
                cx.notify();
            }
        }))
        .into_any_element()
}

fn pick_bar(page: &Entity<Page>, ids: &Rc<Vec<String>>, cx: &mut Context<Workspace>) -> AnyElement {
    let (tab, picked, sure) = {
        let page = page.read(cx);
        (page.tab, ids.iter().filter(|id| page.picked.contains(*id)).cloned().collect::<Vec<_>>(), page.sure)
    };
    let n = picked.len();
    let all = n > 0 && n == ids.len();
    let all_ids = ids.clone();
    let pick_all = h_flex()
        .id("km-pick-all")
        .test_support()
        .role(Role::CheckBox)
        .aria_label("全选")
        .aria_toggled(if all { gpui_kit::Toggled::True } else { gpui_kit::Toggled::False })
        .tab_index(0)
        .gap(px(8.))
        .cursor_pointer()
        .text_size(px(12.5))
        .text_color(color(theme::TEXT_2))
        .focus_visible(|item| item.text_color(color(theme::TEXT)))
        .child(
            h_flex()
                .size(px(15.))
                .justify_center()
                .rounded(px(4.))
                .border_1()
                .border_color(color(if all { theme::ACCENT } else { theme::BORDER_HOVER }))
                .bg(color(if all { theme::ACCENT } else { theme::FIELD }))
                .when(all, |item| item.child(Icon::new(IconName::Check).size(px(11.)).text_color(color(theme::ACCENT_INK)))),
        )
        .child(format!("全部 {} 条", ids.len()))
        .on_click(tap(page, cx, move |page, _, _, _| page.pick_all(&all_ids)));
    let mut actions = Vec::new();
    if n > 0 {
        let (label, status) = match tab {
            Tab::Candidate => ("确认使用", MemoryStatus::Active),
            Tab::Active => ("归档", MemoryStatus::Archived),
            Tab::Archived => ("恢复", MemoryStatus::Active),
        };
        let chosen = picked.clone();
        actions.push(
            button("km-pick-status", label, Look::Plain)
                .on_click(tap(page, cx, move |page, _, window, cx| {
                    match memory::set_status(&root(), status, &chosen) {
                        Ok(count) => window.push_notification(
                            match status {
                                MemoryStatus::Archived => format!("已归档 {count} 条"),
                                _ => format!("{count} 条已在使用"),
                            },
                            cx,
                        ),
                        Err(error) => window.push_notification(error, cx),
                    }
                    page.picked.clear();
                    page.anchor = None;
                    page.sure = false;
                    page.data = None;
                    page.select.focus(window, cx);
                }))
                .into_any_element(),
        );
        let chosen = picked.clone();
        actions.push(
            button("km-pick-remove", if sure { format!("永久删除 {n} 条") } else { "删除".into() }, if sure { Look::DangerFill } else { Look::Danger })
                .on_click(tap(page, cx, move |page, _, window, cx| {
                    if !page.sure {
                        page.sure = true;
                        return;
                    }
                    match memory::remove(&root(), &chosen) {
                        Ok(()) => window.push_notification(format!("已删除 {} 条", chosen.len()), cx),
                        Err(error) => window.push_notification(error, cx),
                    }
                    page.picked.clear();
                    page.anchor = None;
                    page.sure = false;
                    page.data = None;
                    page.select.focus(window, cx);
                }))
                .into_any_element(),
        );
    }
    list([h_flex()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .pl(px(16.))
        .pr(px(14.))
        .py(px(8.))
        .child(pick_all)
        .child(
            div()
                .text_size(px(12.5))
                .text_color(color(if n > 0 { theme::TEXT_2 } else { theme::FAINT }))
                .child(if n > 0 { format!("已选 {n} 条") } else { "按住 Shift 点选可以连选".into() }),
        )
        .child(div().flex_1())
        .children(actions)
        .into_any_element()])
    .mt(px(10.))
    .into_any_element()
}

/// The editor under a memory, or for a new one when `item` is None.
fn detail(
    page: &Entity<Page>,
    item: Option<&Memory>,
    projects: &[PathBuf],
    project: Option<PathBuf>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let (kind, scope, removing, text, tags, why) = {
        let page = page.read(cx);
        (page.draft.kind.clone(), page.draft.scope.clone(), page.removing.clone(), page.text.clone(), page.tags.clone(), page.why.clone())
    };
    let field = |focused: bool| {
        div()
            .px(px(10.))
            .rounded(px(8.))
            .border_1()
            .border_color(color(if focused { theme::BORDER_HOVER } else { theme::LINE }))
            .bg(color(theme::FIELD))
            .text_size(px(13.))
    };
    let kinds = memory::KINDS
        .iter()
        .map(|choice| {
            let target = page.clone();
            let project = project.clone();
            let run: Run = Rc::new(move |window, cx| {
                target.update(cx, |page, _| {
                    page.draft.kind = (*choice).into();
                    if page.open.as_deref() == Some(NEW) && !page.draft.scope_picked {
                        page.draft.scope = memory::default_scope(choice, project.as_deref());
                    }
                });
                with_workspace(window, cx);
            });
            (memory::kind_name(choice).to_owned(), *choice == kind, run)
        })
        .collect();
    let mut places = vec![MemoryScope::All];
    places.extend(projects.iter().map(|dir| MemoryScope::project(dir)));
    places.extend(AgentKind::BUILTIN.iter().map(|agent| MemoryScope::Agent { id: agent.descriptor().id.to_owned() }));
    if !places.contains(&scope) {
        places.insert(1, scope.clone());
    }
    let scopes = places
        .into_iter()
        .map(|choice| {
            let target = page.clone();
            let label = choice.label();
            let selected = choice == scope;
            let run: Run = Rc::new(move |window, cx| {
                target.update(cx, |page, _| {
                    page.draft.scope = choice.clone();
                    page.draft.scope_picked = true;
                });
                with_workspace(window, cx);
            });
            (label, selected, run)
        })
        .collect();
    let text_focused = text.focus_handle(cx).is_focused(window);
    let tags_focused = tags.focus_handle(cx).is_focused(window);
    let why_focused = why.focus_handle(cx).is_focused(window);
    let mut acts = Vec::new();
    if let Some(item) = item {
        let id = item.id.clone();
        let pinned = item.pinned;
        acts.push(
            button("km-pin", if pinned { "取消置顶" } else { "置顶" }, Look::Plain)
                .on_click(tap(page, cx, move |page, _, window, cx| {
                    let input = memory::Input { pinned: Some(!pinned), ..memory::Input::default() };
                    match memory::edit(&root(), &id, input, true) {
                        Ok(_) => window.push_notification(if pinned { "已取消置顶" } else { "已置顶，最先交给 Agent" }, cx),
                        Err(error) => window.push_notification(error, cx),
                    }
                    page.data = None;
                }))
                .into_any_element(),
        );
        let (label, status, done) = match item.status {
            MemoryStatus::Candidate => ("确认使用", MemoryStatus::Active, "已确认使用"),
            MemoryStatus::Active => ("归档", MemoryStatus::Archived, "已归档"),
            MemoryStatus::Archived | MemoryStatus::Superseded => ("恢复", MemoryStatus::Active, "已恢复"),
        };
        let id = item.id.clone();
        acts.push(
            button("km-status", label, Look::Plain)
                .on_click(tap(page, cx, move |page, _, window, cx| {
                    match memory::set_status(&root(), status, std::slice::from_ref(&id)) {
                        Ok(_) => window.push_notification(done, cx),
                        Err(error) => window.push_notification(error, cx),
                    }
                    page.close();
                    page.data = None;
                    page.add.focus(window, cx);
                }))
                .into_any_element(),
        );
        let id = item.id.clone();
        let sure = removing.as_deref() == Some(id.as_str());
        acts.push(
            button("km-remove", if sure { "永久删除" } else { "删除" }, if sure { Look::DangerFill } else { Look::Danger })
                .on_click(tap(page, cx, move |page, _, window, cx| {
                    if page.removing.as_deref() != Some(id.as_str()) {
                        page.removing = Some(id.clone());
                        return;
                    }
                    match memory::remove(&root(), std::slice::from_ref(&id)) {
                        Ok(()) => window.push_notification("已删除", cx),
                        Err(error) => window.push_notification(error, cx),
                    }
                    page.close();
                    page.data = None;
                    page.add.focus(window, cx);
                }))
                .into_any_element(),
        );
    }
    let is_new = item.is_none();
    let detail_id = item.map_or_else(|| "new".to_owned(), |item| item.id.clone());
    let saver = page.clone();
    v_flex()
        .id(SharedString::from(format!("km-detail-{detail_id}")))
        .gap(px(8.))
        .px(px(16.))
        .pb(px(14.))
        .pt(px(if is_new { 14. } else { 4. }))
        .when(!is_new, |body| body.border_t_1().border_color(color(theme::LINE_SOFT)))
        .bg(color(theme::QUEUE))
        .on_key_down(cx.listener(move |_, event: &KeyDownEvent, window, cx| {
            let modifiers = &event.keystroke.modifiers;
            if event.keystroke.key == "s" && (modifiers.platform || modifiers.control) {
                cx.stop_propagation();
                saver.update(cx, |page, cx| page.save(window, cx));
                cx.notify();
            }
        }))
        .child(
            field(text_focused)
                .mt(px(if is_new { 0. } else { 10. }))
                .py(px(7.))
                .min_h(px(52.))
                .line_height(relative(1.5))
                .child(Textarea::new(&text).appearance(false).aria_label("记忆内容")),
        )
        .child(
            h_flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(picker("km-draft-kind", memory::kind_name(&kind).into(), "类型", "类型", kinds, window, cx))
                .child(picker("km-draft-scope", scope.label(), "在哪里生效", "在哪里生效", scopes, window, cx))
                .child(field(tags_focused).flex_grow(1.).flex_basis(px(160.)).child(Input::new(&tags).appearance(false).h(px(33.)).px_0().aria_label("标签"))),
        )
        .child(field(why_focused).child(Input::new(&why).appearance(false).h(px(33.)).px_0().aria_label("原因")))
        .child(
            h_flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .mt(px(2.))
                .children(acts)
                .child(div().flex_1())
                .child(button("km-cancel", "取消", Look::Plain).on_click(tap(page, cx, |page, _, window, cx| {
                    let Some(open) = page.open.clone() else { return };
                    page.turn(&open);
                    page.close();
                    page.focus_back(&open, window, cx);
                })))
                .child(
                    button("km-save", if is_new { "记住" } else { "保存" }, Look::Primary)
                        .on_click(tap(page, cx, |page, _, window, cx| page.save(window, cx))),
                ),
        )
        .into_any_element()
}
