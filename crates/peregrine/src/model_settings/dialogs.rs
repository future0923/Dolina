//! The page's dialogs: add or edit a provider, add or edit one model, and confirm a deletion.
//! New dialogs focus their container (or the first field when adding); no button starts focused,
//! so Enter never confirms by itself. ⌘↵ saves.
use gpui_kit::TestSupportExt as _;

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, WindowExt as _, dialog::DialogEntrance, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, BoxShadow, Context, Div, ElementId, Entity, FocusHandle, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, Role, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window, div, point, px, relative,
};

use super::menu::{Entry, Highlight, Item, action_menu};
use super::{DIALOG_CONTEXT, ModelsPage, Span, compact_count, glyph_button, sentence};
use crate::agents::{self, AgentKind};
use crate::model_config::{self as config, Api, Field, KeyState, KeyStore, Paths, Provider, ProviderModel, ProviderSpec};
use crate::theme::{self, Tone, alpha, color};
use crate::widgets::running_label;

fn toggled(on: bool) -> gpui_kit::Toggled {
    if on { gpui_kit::Toggled::True } else { gpui_kit::Toggled::False }
}

const SELECTED: Tone = Tone::new(0x1d1a14, 0xfbefd6);
const CHECK_BORDER: Tone = Tone::new(0x55555c, 0xb1b1ba);

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Preset {
    pub label: String,
    pub name: String,
    pub url: String,
    pub api: Api,
    pub no_key: bool,
    /// The plugin that offers it; its models fill the list when chosen.
    pub plugin: Option<String>,
    pub models: Vec<ProviderModel>,
}

fn builtin(label: &str, name: &str, url: &str, api: Api, no_key: bool) -> Preset {
    Preset { label: label.into(), name: name.into(), url: url.into(), api, no_key, plugin: None, models: vec![] }
}

/// The five built-in presets, then those of enabled plugins.
pub(crate) fn presets(plugins: &[crate::extensions::Plugin]) -> Vec<Preset> {
    use crate::plugins::declarative::PresetApi;
    let mut presets = vec![
        builtin("OpenAI 兼容", "", "", Api::Completions, false),
        builtin("OpenRouter", "OpenRouter", "https://openrouter.ai/api/v1", Api::Completions, false),
        builtin("DeepSeek", "DeepSeek", "https://api.deepseek.com/v1", Api::Completions, false),
        builtin("Anthropic API", "Anthropic", "https://api.anthropic.com", Api::Anthropic, false),
        builtin("本机 Ollama", "Ollama", "http://127.0.0.1:11434/v1", Api::Completions, true),
    ];
    for plugin in plugins.iter().filter(|plugin| plugin.on) {
        presets.extend(plugin.declarations.models.iter().map(|preset| Preset {
            label: preset.name.clone(),
            name: preset.name.clone(),
            url: preset.base_url.clone(),
            api: match preset.api {
                PresetApi::Completions => Api::Completions,
                PresetApi::Responses => Api::Responses,
                PresetApi::Anthropic => Api::Anthropic,
                PresetApi::Google => Api::Google,
            },
            no_key: !preset.key_required,
            plugin: Some(plugin.name.clone()),
            models: preset.models.iter().map(|model| ProviderModel {
                id: model.id.clone(), name: model.name.clone(), context_window: model.context_window, max_tokens: model.max_tokens,
                image: model.image, reasoning: model.reasoning, price: None,
            }).collect(),
        }));
    }
    presets
}

fn installed_presets() -> Vec<Preset> {
    presets(&crate::extensions::Library::load(&crate::extensions::root()).map(|library| library.plugins).unwrap_or_default())
}

// ---------------------------------------------------------------------------
// Shared pieces
// ---------------------------------------------------------------------------

pub(crate) fn pop(opened: Instant, window: &Window, cx: &App) -> (f32, f32) {
    let t = if cx.reduce_motion() { 1. } else { (opened.elapsed().as_secs_f32() / Duration::from_millis(220).as_secs_f32()).min(1.) };
    if t < 1. { window.request_animation_frame(); }
    let eased = crate::timeline::ease(t, [0.2, 0.8, 0.2, 1.]);
    let scale = 0.96 + 0.04 * eased;
    (scale, 6. * scale * (1. - eased))
}

/// Opens `view` in the prototype's `.dialog` frame. `padding` is 0 for the provider dialog,
/// whose header, scrolling body and footer pad themselves.
fn show<V: Render>(view: Entity<V>, width: f32, padding: f32, opened: Instant, window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, move |dialog, window, cx| {
        let (scale, travel) = pop(opened, window, cx);
        let viewport = f32::from(window.viewport_size().width);
        let width = if viewport < 720. { (viewport - 24.).min(width) } else { width };
        let unit = |value: f32| px(value * scale);
        dialog.centered().width(unit(width)).entrance(DialogEntrance::Fade).relative().top(px(travel))
            .close_button(false).on_ok(|_, _, _| false).p(unit(padding)).rounded(unit(16.)).border_color(color(theme::MENU_BORDER))
            .bg(color(theme::DIALOG)).shadow(vec![BoxShadow { color: theme::shadow(0.5, 0.16), offset: point(px(0.), unit(24.)),
                blur_radius: unit(60.), spread_radius: px(0.), inset: false }])
            .child(view.clone())
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Look {
    Plain,
    Primary,
    Destroy,
    LinkDanger,
}

/// `.b`: 32px high, 14px sides, 9px corners, 13.5px medium text.
pub(crate) fn button(id: impl Into<ElementId>, look: Look, enabled: bool) -> Stateful<Div> {
    let base = h_flex().id(id).flex_none().h(px(32.)).px(px(14.)).gap(px(8.)).rounded(px(9.)).border_1().text_size(px(13.5))
        .font_weight(FontWeight::MEDIUM).whitespace_nowrap().role(Role::Button).tab_index(0)
        .focus_visible(|style| style.shadow(vec![BoxShadow { color: color(theme::ACCENT), offset: point(px(0.), px(0.)),
            blur_radius: px(0.), spread_radius: px(2.), inset: false }]));
    let base = match look {
        Look::Plain => base.bg(color(theme::RAISED)).border_color(color(theme::LINE)).text_color(color(theme::TEXT_2))
            .when(enabled, |button| button.hover(|style| style.bg(color(theme::RAISED_2)).border_color(color(0x3a3a40)))),
        Look::Primary => base.bg(color(theme::ACCENT)).border_color(color(theme::ACCENT)).text_color(color(theme::ACCENT_INK))
            .when(enabled, |button| button.hover(|style| style.bg(color(0xf6c058)))),
        Look::Destroy => base.bg(alpha(theme::RED, 0.14)).border_color(alpha(theme::RED, 0.4)).text_color(color(theme::RED))
            .when(enabled, |button| button.hover(|style| style.bg(alpha(theme::RED, 0.22)))),
        Look::LinkDanger => base.pl(px(2.)).border_color(gpui_kit::transparent_black()).text_color(color(theme::MUTED))
            .when(enabled, |button| button.hover(|style| style.text_color(color(theme::RED)))),
    };
    if enabled { base.cursor_pointer() } else { base.opacity(0.4) }
}

pub(crate) fn shortcut(label: &'static str) -> Div {
    h_flex().gap(px(8.)).child(label).child(div().text_size(px(11.)).opacity(0.65).child("⌘↵"))
}

fn title(glyph: Lucide, text: impl Into<SharedString>) -> Div {
    h_flex().gap(px(8.)).text_size(px(15.)).line_height(px(20.)).font_weight(FontWeight::SEMIBOLD).text_color(color(theme::TEXT))
        .child(Icon::new(glyph).size(px(16.))).child(text.into())
}

fn label(text: &'static str, aside: Option<String>) -> Div {
    h_flex().mb(px(6.)).text_size(px(12.5)).text_color(color(theme::MUTED)).child(text)
        .when_some(aside.filter(|aside| !aside.is_empty()), |label, aside| label.child(div().ml(px(6.)).text_color(color(theme::FAINT)).child(aside)))
}

/// `.box`: a 36px field. Red when `bad`, lighter border while focused.
pub(crate) fn field_box(focused: bool, bad: bool) -> Div {
    h_flex().h(px(36.)).px(px(12.)).gap(px(8.)).rounded(px(10.)).border_1().bg(color(theme::DIALOG_FIELD)).text_size(px(13.5))
        .text_color(color(theme::TEXT))
        .border_color(if bad { alpha(theme::RED, 0.55) } else if focused { color(theme::BORDER_HOVER) } else { color(theme::LINE) })
}

fn input(state: &Entity<InputState>, aria: impl Into<SharedString>) -> Div {
    div().flex_1().min_w_0().child(Input::new(state).appearance(false).h(px(34.)).px_0().aria_label(aria))
}

fn hint(text: impl IntoElement, bad: bool) -> Div {
    div().mt(px(6.)).text_size(px(12.)).text_color(color(if bad { theme::RED } else { theme::FAINT })).child(text)
}

/// `.box2`: the 15px checkbox square used by agent picks, found models and capabilities.
pub(crate) fn check_box(on: bool) -> Div {
    h_flex().size(px(15.)).flex_none().justify_center().rounded(px(4.)).border(px(1.5))
        .border_color(if on { color(theme::ACCENT) } else { color(CHECK_BORDER) })
        .when(on, |square| square.bg(color(theme::ACCENT)).child(Icon::new(Lucide::Check).size(px(11.)).text_color(color(theme::ACCENT_INK))))
}

pub(crate) fn agent_check(id: impl Into<ElementId>, agent: AgentKind, on: bool, enabled: bool, why: Option<&'static str>) -> Stateful<Div> {
    h_flex().id(id).h(px(34.)).pl(px(8.)).pr(px(11.))
            .gap(px(8.)).rounded(px(9.)).border_1().text_size(px(13.)).text_color(color(theme::TEXT_2))
            .role(Role::CheckBox).aria_toggled(toggled(on)).aria_label(agent.setup().name)
            .bg(color(if on { SELECTED } else { theme::DIALOG_FIELD }))
            .border_color(if on { alpha(theme::ACCENT, 0.5) } else { color(theme::LINE) })
            .when(enabled, |chip| chip.cursor_pointer().tab_index(0).focus_visible(|style| style.border_color(color(theme::ACCENT_TEXT))))
            .when(!enabled, |chip| chip.opacity(0.45))
            .child(check_box(on)).child(agents::mark(agent.setup(), 16.).size(px(16.)).rounded(px(4.)).text_size(px(9.5))).child(agent.setup().name)
            .when_some(why, |chip, why| chip.child(div().text_size(px(11.5)).text_color(color(theme::FAINT)).child(why)))
}

fn two(left: Div, right: Div, narrow: bool) -> Div {
    if narrow { v_flex().child(left).child(right) } else { h_flex().items_start().gap(px(12.)).child(left.flex_1().min_w_0()).child(right.flex_1().min_w_0()) }
}

fn is_key(event: &KeyDownEvent, keys: &[&str]) -> bool {
    keys.contains(&event.keystroke.key.as_str()) && !event.keystroke.modifiers.platform && !event.keystroke.modifiers.control
}

fn submit_key(event: &KeyDownEvent) -> bool {
    event.keystroke.key == "enter" && (event.keystroke.modifiers.platform || event.keystroke.modifiers.control)
}

fn new_input(window: &mut Window, cx: &mut App, value: &str, placeholder: &'static str) -> Entity<InputState> {
    let value = value.to_owned();
    cx.new(|cx| {
        let mut state = InputState::new(window, cx).placeholder(placeholder);
        state.set_value(value, window, cx);
        state
    })
}

fn files_of(paths: &Paths, pi: bool, codex: bool) -> String {
    let mut out = Vec::new();
    if pi { out.push(paths.show(&paths.pi_models())); }
    if codex { out.push(paths.show(&paths.codex_config())); }
    out.join("、")
}

// ---------------------------------------------------------------------------
// Confirm a deletion
// ---------------------------------------------------------------------------

pub(super) struct Confirm {
    pub title: String,
    pub lines: Vec<Vec<Span>>,
    pub ok: &'static str,
    pub icon: Lucide,
    pub on_ok: Rc<dyn Fn(&mut Window, &mut App)>,
}

struct ConfirmDialog {
    confirm: Confirm,
    opened: Instant,
    focus: FocusHandle,
}

pub(super) fn confirm(confirm: Confirm, window: &mut Window, cx: &mut App) {
    let opened = Instant::now();
    let view = cx.new(|cx| ConfirmDialog { confirm, opened, focus: cx.focus_handle() });
    let focus = view.read(cx).focus.clone();
    show(view, 440., 18., opened, window, cx);
    window.defer(cx, move |window, cx| focus.focus(window, cx));
}

impl Render for ConfirmDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = pop(self.opened, window, cx);
        let mono = cx.theme().mono_font_family.clone();
        let on_ok = self.confirm.on_ok.clone();
        v_flex().id("ms-confirm").test_support().key_context(DIALOG_CONTEXT).track_focus(&self.focus).role(Role::AlertDialog).aria_label(self.confirm.title.clone())
            .child(h_flex().gap(px(8.)).text_size(px(15.)).line_height(px(20.)).font_weight(FontWeight::SEMIBOLD).text_color(color(theme::TEXT))
                .child(Icon::new(self.confirm.icon.clone()).size(px(16.)).text_color(color(theme::RED))).child(self.confirm.title.clone()))
            .child(div().mt(px(8.)).text_size(px(13.)).line_height(relative(1.65))
                .child(sentence(&self.confirm.lines, mono, color(theme::MUTED), color(theme::TEXT_2), window)))
            .child(h_flex().mt(px(18.)).justify_end().gap(px(8.))
                .child(button("ms-confirm-cancel", Look::Plain, true).child("取消").on_click(|_, window, cx| window.close_dialog(cx)))
                .child(button("ms-confirm-ok", Look::Destroy, true).child(Icon::new(self.confirm.icon.clone()).size(px(14.))).child(self.confirm.ok)
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        on_ok(window, cx);
                    })))
    }
}

// ---------------------------------------------------------------------------
// One model
// ---------------------------------------------------------------------------

pub(super) type Hand = Rc<dyn Fn(ProviderModel, &mut Window, &mut App)>;

enum Target {
    /// Write straight into the provider's entry.
    Provider { page: WeakEntity<ModelsPage>, paths: Paths, provider: Provider },
    /// Hand the model back to the provider dialog, which writes everything on save.
    Back { hand: Hand, siblings: Vec<String> },
}

struct ModelDialog {
    target: Target,
    previous: Option<ProviderModel>,
    id: Entity<InputState>,
    name: Entity<InputState>,
    context: Entity<InputState>,
    output: Entity<InputState>,
    input_price: Entity<InputState>,
    output_price: Entity<InputState>,
    image: bool,
    reasoning: bool,
    opened: Instant,
    focus: FocusHandle,
    _inputs: Vec<Subscription>,
}

pub(super) fn model_dialog(page: WeakEntity<ModelsPage>, paths: Paths, provider: Provider, model: Option<ProviderModel>, window: &mut Window, cx: &mut App) {
    open_model(Target::Provider { page, paths, provider }, model, window, cx);
}

fn open_model(target: Target, model: Option<ProviderModel>, window: &mut Window, cx: &mut App) {
    let opened = Instant::now();
    let editing = model.is_some();
    let view = cx.new(|cx| ModelDialog::new(target, model, opened, window, cx));
    let focus = if editing { view.read(cx).focus.clone() } else { view.read(cx).id.focus_handle(cx) };
    show(view, 500., 18., opened, window, cx);
    window.defer(cx, move |window, cx| focus.focus(window, cx));
}

fn number(value: f64) -> String {
    if value == 0. { String::new() } else { format!("{value}") }
}

impl ModelDialog {
    fn new(target: Target, model: Option<ProviderModel>, opened: Instant, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let base = model.clone().unwrap_or(ProviderModel { context_window: 128_000, max_tokens: 8192, ..Default::default() });
        let id = new_input(window, cx, &base.id, "比如 deepseek-chat");
        let name = new_input(window, cx, if base.name == base.id { "" } else { &base.name }, "比如 DeepSeek V4");
        let context = new_input(window, cx, &base.context_window.to_string(), "");
        let output = new_input(window, cx, &if base.max_tokens > 0 { base.max_tokens.to_string() } else { String::new() }, "");
        let input_price = new_input(window, cx, &base.price.map_or(String::new(), |price| number(price.0)), "0.00");
        let output_price = new_input(window, cx, &base.price.map_or(String::new(), |price| number(price.1)), "0.00");
        let inputs = [&id, &name, &context, &output, &input_price, &output_price].into_iter().map(|state| {
            cx.subscribe_in(state, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { secondary: true, .. } => this.save(window, cx),
                InputEvent::Change | InputEvent::Focus | InputEvent::Blur => cx.notify(),
                _ => {}
            })
        }).collect();
        Self {
            target, image: base.image, reasoning: base.reasoning, previous: model, id, name, context, output, input_price, output_price,
            opened, focus: cx.focus_handle(), _inputs: inputs,
        }
    }

    fn duplicate(&self, cx: &App) -> bool {
        let id = self.id.read(cx).value().trim().to_owned();
        let previous = self.previous.as_ref().map(|model| model.id.as_str());
        let taken = |other: &str| other == id && Some(other) != previous;
        match &self.target {
            Target::Provider { provider, .. } => provider.models.iter().any(|model| taken(&model.id)),
            Target::Back { siblings, .. } => siblings.iter().any(|other| taken(other)),
        }
    }

    fn valid(&self, cx: &App) -> bool {
        !self.id.read(cx).value().trim().is_empty() && !self.duplicate(cx)
            && self.context.read(cx).value().trim().parse::<u64>().is_ok_and(|value| value > 0)
    }

    fn model(&self, cx: &App) -> ProviderModel {
        let text = |state: &Entity<InputState>| state.read(cx).value().trim().to_owned();
        let id = text(&self.id);
        let name = text(&self.name);
        let (input, output) = (text(&self.input_price), text(&self.output_price));
        ProviderModel {
            name: if name.is_empty() { id.clone() } else { name },
            context_window: text(&self.context).parse().unwrap_or(0),
            max_tokens: text(&self.output).parse().unwrap_or(0),
            image: self.image,
            reasoning: self.reasoning,
            price: (!input.is_empty() || !output.is_empty()).then(|| (input.parse().unwrap_or(0.), output.parse().unwrap_or(0.))),
            id,
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.valid(cx) { return; }
        let model = self.model(cx);
        match &self.target {
            Target::Back { hand, .. } => {
                let hand = hand.clone();
                window.close_dialog(cx);
                hand(model, window, cx);
            }
            Target::Provider { page, paths, provider } => {
                match config::save_model(paths, &provider.id, self.previous.as_ref().map(|model| model.id.as_str()), &model) {
                    Ok(()) => {
                        window.close_dialog(cx);
                        let files = files_of(paths, provider.pi, false);
                        window.push_notification(format!("{} {}，写入 {files}", if self.previous.is_some() { "已保存" } else { "已添加" }, model.name), cx);
                        let id = provider.id.clone();
                        page.update(cx, |page, cx| page.written(Some(id), window, cx)).ok();
                    }
                    Err(error) => window.push_notification(error, cx),
                }
            }
        }
    }
}

impl Render for ModelDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = pop(self.opened, window, cx);
        let narrow = f32::from(window.viewport_size().width) < 720.;
        let editing = self.previous.is_some();
        let duplicate = self.duplicate(cx);
        let valid = self.valid(cx);
        let mono = cx.theme().mono_font_family.clone();
        let focused = |state: &Entity<InputState>| state.read(cx).focus_handle(cx).is_focused(window);
        let unit = |text: &'static str| div().flex_none().text_size(px(12.)).text_color(color(theme::FAINT)).child(text);
        let mono_box = |state: &Entity<InputState>, aria: &'static str, bad: bool| field_box(focused(state), bad)
            .child(div().flex_1().min_w_0().font_family(mono.clone()).text_size(px(12.5)).child(Input::new(state).appearance(false).h(px(34.)).px_0().aria_label(aria)));
        let provider_name = match &self.target { Target::Provider { provider, .. } => Some(provider.name.clone()), Target::Back { .. } => None };
        let check = |key: &'static str, on: bool, glyph: Lucide, text: &'static str| h_flex().id(key).h(px(32.)).pl(px(8.)).pr(px(11.)).gap(px(8.))
            .rounded(px(9.)).border_1().text_size(px(13.)).text_color(color(theme::TEXT_2)).cursor_pointer()
            .role(Role::CheckBox).aria_toggled(toggled(on)).aria_label(text).tab_index(0)
            .bg(color(if on { SELECTED } else { theme::DIALOG_FIELD }))
            .border_color(if on { alpha(theme::ACCENT, 0.5) } else { color(theme::LINE) })
            .focus_visible(|style| style.border_color(color(theme::ACCENT_TEXT)))
            .child(check_box(on)).child(Icon::new(glyph).size(px(14.))).child(text);
        let page_delete = match &self.target {
            Target::Provider { page, provider, .. } if editing => Some((page.clone(), provider.id.clone())),
            _ => None,
        };
        let previous_id = self.previous.as_ref().map(|model| model.id.clone()).unwrap_or_default();
        v_flex().id("ms-model-dialog").test_support().key_context(DIALOG_CONTEXT).track_focus(&self.focus).role(Role::Dialog).aria_label(if editing { "编辑模型" } else { "添加模型" })
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| if submit_key(event) {
                cx.stop_propagation();
                this.save(window, cx);
            }))
            .child(title(if editing { Lucide::Pencil } else { Lucide::Plus }, if editing { "编辑模型" } else { "添加模型" })
                .when_some(provider_name, |title, name| title.child(div().font_weight(FontWeight::NORMAL).text_color(color(theme::MUTED)).child(format!("· {name}")))))
            .child(two(
                v_flex().mt(px(16.)).child(label("模型 ID", None)).child(mono_box(&self.id, "模型 ID", duplicate))
                    .child(hint(if duplicate { "这个供应商里已有同 ID 的模型" } else { "请求时发给供应商的名字" }, duplicate)),
                v_flex().mt(px(16.)).child(label("显示名称", Some("选填".into()))).child(field_box(focused(&self.name), false).child(input(&self.name, "显示名称"))),
                narrow))
            .child(two(
                v_flex().mt(px(16.)).child(label("上下文窗口", None)).child(mono_box(&self.context, "上下文窗口", false).child(unit("tokens"))),
                v_flex().mt(px(16.)).child(label("最大输出", None)).child(mono_box(&self.output, "最大输出", false).child(unit("tokens"))),
                narrow))
            .child(v_flex().mt(px(16.)).child(label("能力", None)).child(h_flex().flex_wrap().gap(px(6.))
                .child(check("ms-md-image", self.image, Lucide::Image, "能读图片").on_click(cx.listener(|this, _, _, cx| { this.image = !this.image; cx.notify(); }))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| if is_key(event, &["space", "enter"]) { cx.stop_propagation(); this.image = !this.image; cx.notify(); })))
                .child(check("ms-md-think", self.reasoning, Lucide::Brain, "支持思考强度").on_click(cx.listener(|this, _, _, cx| { this.reasoning = !this.reasoning; cx.notify(); }))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| if is_key(event, &["space", "enter"]) { cx.stop_propagation(); this.reasoning = !this.reasoning; cx.notify(); })))))
            .child(two(
                v_flex().mt(px(16.)).child(label("输入价格", Some("选填".into()))).child(field_box(focused(&self.input_price), false).child(unit("$"))
                    .child(div().flex_1().min_w_0().font_family(mono.clone()).text_size(px(12.5)).child(Input::new(&self.input_price).appearance(false).h(px(34.)).px_0().aria_label("输入价格")))
                    .child(unit("/ 百万 token"))),
                v_flex().mt(px(16.)).child(label("输出价格", Some("选填".into()))).child(field_box(focused(&self.output_price), false).child(unit("$"))
                    .child(div().flex_1().min_w_0().font_family(mono.clone()).text_size(px(12.5)).child(Input::new(&self.output_price).appearance(false).h(px(34.)).px_0().aria_label("输出价格")))
                    .child(unit("/ 百万 token"))),
                narrow))
            .child(h_flex().mt(px(18.)).gap(px(8.))
                .when_some(page_delete, |foot, (page, provider)| foot.child(button("ms-md-delete", Look::LinkDanger, true)
                    .child(Icon::new(Lucide::Trash).size(px(14.))).child("删除模型")
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        let (provider, id) = (provider.clone(), previous_id.clone());
                        page.update(cx, |page, cx| page.delete_model(&provider, &id, window, cx)).ok();
                    })))
                .child(div().flex_1())
                .child(button("ms-md-cancel", Look::Plain, true).child("取消").on_click(|_, window, cx| window.close_dialog(cx)))
                .child(button("ms-md-ok", Look::Primary, valid).child(shortcut(if editing { "保存" } else { "添加" }))
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx)))))
    }
}

// ---------------------------------------------------------------------------
// A provider
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq)]
enum Test {
    Idle,
    Testing,
    Ok,
    Bad(String, Option<Field>),
}

struct ProviderDialog {
    page: WeakEntity<ModelsPage>,
    paths: Paths,
    existing: Option<Provider>,
    taken: Vec<String>,
    preset: Option<usize>,
    presets: Vec<Preset>,
    name: Entity<InputState>,
    url: Entity<InputState>,
    key: Entity<InputState>,
    api: Api,
    show_key: bool,
    store: KeyStore,
    pi: bool,
    codex: bool,
    test: Test,
    refetched: bool,
    models: Vec<(ProviderModel, bool)>,
    opened: Instant,
    focus: FocusHandle,
    menu_focus: FocusHandle,
    highlight: Highlight,
    _inputs: Vec<Subscription>,
}

pub(super) fn add_provider(page: WeakEntity<ModelsPage>, paths: Paths, taken: Vec<String>, window: &mut Window, cx: &mut App) {
    open_provider(page, paths, None, taken, None, window, cx);
}

pub(super) fn edit_provider(page: WeakEntity<ModelsPage>, paths: Paths, taken: Vec<String>, provider: Provider, fetched: Option<Vec<ProviderModel>>,
    window: &mut Window, cx: &mut App) {
    open_provider(page, paths, Some(provider), taken, fetched, window, cx);
}

fn open_provider(page: WeakEntity<ModelsPage>, paths: Paths, existing: Option<Provider>, taken: Vec<String>, fetched: Option<Vec<ProviderModel>>,
    window: &mut Window, cx: &mut App) {
    let opened = Instant::now();
    let editing = existing.is_some();
    let view = cx.new(|cx| ProviderDialog::new(page, paths, existing, taken, fetched, opened, window, cx));
    let focus = if editing { view.read(cx).focus.clone() } else { view.read(cx).name.focus_handle(cx) };
    show(view, 580., 0., opened, window, cx);
    window.defer(cx, move |window, cx| focus.focus(window, cx));
}

impl ProviderDialog {
    #[allow(clippy::too_many_arguments)]
    fn new(page: WeakEntity<ModelsPage>, paths: Paths, existing: Option<Provider>, taken: Vec<String>, fetched: Option<Vec<ProviderModel>>,
        opened: Instant, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let presets = if existing.is_some() { vec![] } else { installed_presets() };
        let first = builtin("OpenAI 兼容", "", "", Api::Completions, false);
        let preset = presets.first().unwrap_or(&first);
        let name = new_input(window, cx, existing.as_ref().map_or(preset.name.as_str(), |provider| provider.name.as_str()), "比如 DeepSeek");
        let url = new_input(window, cx, existing.as_ref().map_or(preset.url.as_str(), |provider| provider.base_url.as_str()), "https://api.example.com/v1");
        let first_api = preset.api;
        let key_hint = existing.as_ref().map(|provider| match &provider.key {
            KeyState::Keychain => provider.key_hint.clone().unwrap_or_else(|| "存在钥匙串".into()),
            KeyState::File(masked) => masked.clone(),
            KeyState::Env(name) => format!("${name}"),
            KeyState::Command => "命令读取".into(),
            KeyState::None => "无需密钥".into(),
        });
        let key = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(key_hint.unwrap_or_else(|| "sk-…".into())));
        let inputs = vec![
            cx.subscribe_in(&name, window, |this, _, event, window, cx| this.input_event(event, None, window, cx)),
            cx.subscribe_in(&url, window, |this, _, event, window, cx| this.input_event(event, Some(Field::Url), window, cx)),
            cx.subscribe_in(&key, window, |this, _, event, window, cx| this.input_event(event, Some(Field::Key), window, cx)),
        ];
        let mut models: Vec<(ProviderModel, bool)> = existing.as_ref().map(|provider| provider.models.iter().cloned().map(|model| (model, true)).collect()).unwrap_or_default();
        let refetched = fetched.is_some();
        if let Some(fetched) = fetched {
            let prior: Vec<(String, bool)> = models.iter().map(|(model, on)| (model.id.clone(), *on)).collect();
            models = fetched.into_iter().map(|model| {
                let on = prior.iter().find(|(id, _)| *id == model.id).is_none_or(|(_, on)| *on);
                (model, on)
            }).collect();
        }
        Self {
            page, paths, taken,
            preset: existing.is_none().then_some(0),
            presets,
            api: existing.as_ref().map_or(first_api, |provider| provider.api),
            store: existing.as_ref().map_or(KeyStore::Keychain, |provider| provider.key.store()),
            pi: existing.as_ref().is_none_or(|provider| provider.pi),
            codex: existing.as_ref().is_some_and(|provider| provider.codex.is_some()),
            test: if existing.is_some() { Test::Ok } else { Test::Idle },
            refetched, models, existing, name, url, key, show_key: false, opened,
            focus: cx.focus_handle(), menu_focus: cx.focus_handle(), highlight: Highlight::default(), _inputs: inputs,
        }
    }

    fn input_event(&mut self, event: &InputEvent, field: Option<Field>, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            InputEvent::PressEnter { secondary: true, .. } => self.save(window, cx),
            InputEvent::Change => {
                if let Test::Bad(_, Some(at)) = &self.test && Some(*at) == field { self.test = Test::Idle; }
                cx.notify();
            }
            InputEvent::Focus | InputEvent::Blur => cx.notify(),
            _ => {}
        }
    }

    fn editing(&self) -> bool { self.existing.is_some() }

    fn chosen(&self) -> Option<&Preset> { self.preset.and_then(|index| self.presets.get(index)) }

    fn id(&self, cx: &App) -> String {
        if let Some(existing) = &self.existing { return existing.id.clone(); }
        let mut id = config::slug(&self.name.read(cx).value());
        while self.taken.contains(&id) { id.push_str("-2"); }
        id
    }

    fn host(&self, cx: &App) -> String {
        let url = self.url.read(cx).value().trim().to_owned();
        if url.is_empty() { "供应商".into() } else { config::host_of(&url) }
    }

    fn valid(&self, cx: &App) -> bool {
        let url = self.url.read(cx).value().trim().to_owned();
        !self.name.read(cx).value().trim().is_empty()
            && (url.starts_with("http://") || url.starts_with("https://")) && !url.contains(char::is_whitespace)
            && (self.pi || self.codex) && self.models.iter().any(|(_, on)| *on) && self.test != Test::Testing
    }

    fn choose_preset(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(preset) = self.presets.get(index).cloned() else { return };
        self.preset = Some(index);
        self.name.update(cx, |state, cx| state.set_value(preset.name.clone(), window, cx));
        self.url.update(cx, |state, cx| state.set_value(preset.url.clone(), window, cx));
        self.api = preset.api;
        if self.api != Api::Responses { self.codex = false; }
        self.test = Test::Idle;
        self.models = preset.models.into_iter().map(|model| (model, true)).collect();
        cx.notify();
    }

    fn set_api(&mut self, api: Api, cx: &mut Context<Self>) {
        self.api = api;
        if api != Api::Responses { self.codex = false; }
        cx.notify();
    }

    fn test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.test == Test::Testing { return; }
        self.test = Test::Testing;
        cx.notify();
        let url = self.url.read(cx).value().trim().to_owned();
        let typed = self.key.read(cx).value().trim().to_owned();
        let api = self.api;
        let needs_key = !self.editing() && !self.chosen().is_some_and(|preset| preset.no_key) && self.api != Api::Completions;
        let paths = self.paths.clone();
        let existing = self.existing.as_ref().map(|provider| provider.id.clone());
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move {
                let key = if typed.is_empty() { existing.and_then(|id| config::current_key(&paths, &id)) } else { Some(typed) };
                if needs_key && key.is_none() {
                    return Err(config::FetchError { message: "缺少 API Key。填好后再测试。".into(), field: Some(Field::Key) });
                }
                config::fetch_models(&url, api, key.as_deref())
            }).await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(fetched) => {
                        let prior: Vec<(String, bool)> = this.models.iter().map(|(model, on)| (model.id.clone(), *on)).collect();
                        let mut next: Vec<(ProviderModel, bool)> = fetched.models.into_iter().map(|model| {
                            let on = prior.iter().find(|(id, _)| *id == model.id).is_none_or(|(_, on)| *on);
                            (model, on)
                        }).collect();
                        for (model, on) in &this.models {
                            if !next.iter().any(|(candidate, _)| candidate.id == model.id) && *on { next.push((model.clone(), true)); }
                        }
                        this.models = next;
                        this.test = Test::Ok;
                        this.refetched = true;
                    }
                    Err(error) => this.test = Test::Bad(error.message, error.field),
                }
                cx.notify();
            }).ok();
        }).detach();
    }

    fn edit_found(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let dialog = cx.entity().downgrade();
        let siblings = self.models.iter().enumerate().filter(|(position, _)| Some(*position) != index).map(|(_, (model, _))| model.id.clone()).collect();
        let hand: Hand = Rc::new(move |model, _, cx| {
            dialog.update(cx, |this, cx| {
                match index.and_then(|index| this.models.get_mut(index)) {
                    Some(entry) => entry.0 = model,
                    None => {
                        this.models.push((model, true));
                        if this.test != Test::Ok { this.test = Test::Ok; }
                    }
                }
                cx.notify();
            }).ok();
        });
        let model = index.and_then(|index| self.models.get(index)).map(|(model, _)| model.clone());
        open_model(Target::Back { hand, siblings }, model, window, cx);
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.valid(cx) { return; }
        let chosen: Vec<ProviderModel> = self.models.iter().filter(|(_, on)| *on).map(|(model, _)| model.clone()).collect();
        let key = self.key.read(cx).value().trim().to_owned();
        let name = self.name.read(cx).value().trim().to_owned();
        let spec = ProviderSpec {
            id: self.id(cx),
            name: name.clone(),
            base_url: self.url.read(cx).value().trim().to_owned(),
            api: self.api,
            key: (!key.is_empty()).then_some(key),
            store: self.store,
            pi: self.pi,
            codex: self.codex,
            models: chosen.clone(),
        };
        match config::save_provider(&self.paths, &spec, self.editing()) {
            Ok(()) => {
                window.close_dialog(cx);
                let files = files_of(&self.paths, self.pi, self.codex);
                let text = if self.editing() { format!("已保存 {name}，写入 {files}") } else { format!("已添加 {name} 和 {} 个模型，写入 {files}", chosen.len()) };
                window.push_notification(text, cx);
                let id = spec.id.clone();
                self.page.update(cx, |page, cx| page.written(Some(id), window, cx)).ok();
            }
            Err(error) => {
                self.test = Test::Bad(error, None);
                cx.notify();
            }
        }
    }

    fn found(&self, cx: &mut Context<Self>) -> Div {
        let mono = cx.theme().mono_font_family.clone();
        let selected = self.models.iter().filter(|(_, on)| *on).count();
        let small = |id: &'static str, glyph: Option<Lucide>, text: &'static str| h_flex().id(id).test_support().flex_none().h(px(24.)).px(px(8.)).gap(px(8.))
            .rounded(px(9.)).border_1().border_color(color(theme::LINE)).bg(color(theme::RAISED)).text_size(px(12.)).font_weight(FontWeight::MEDIUM)
            .text_color(color(theme::TEXT_2)).cursor_pointer().role(Role::Button).tab_index(0)
            .hover(|style| style.bg(color(theme::RAISED_2)).border_color(color(0x3a3a40)))
            .focus_visible(|style| style.border_color(color(theme::ACCENT_TEXT)))
            .when_some(glyph, |button, glyph| button.child(Icon::new(glyph).size(px(13.)))).child(text)
            .on_click(cx.listener(|this, _, window, cx| {
                // The running_mark replaces this button, so keep focus (and Esc) inside the dialog.
                this.focus.focus(window, cx);
                this.test(window, cx);
            }));
        let head = h_flex().h(px(36.)).pl(px(12.)).pr(px(8.)).gap(px(8.)).text_size(px(12.5)).text_color(color(theme::MUTED))
            .border_b_1().border_color(color(theme::LINE_SOFT));
        let head = match &self.test {
            Test::Testing => head.child(running_label("provider-test-sweep", format!("正在连接 {}…", self.host(cx)))),
            Test::Bad(message, _) => head.h_auto().min_h(px(36.)).py(px(8.)).items_start().border_b_0().line_height(relative(1.5)).text_color(color(theme::RED))
                .child(Icon::new(Lucide::TriangleAlert).size(px(14.)).mt(px(2.)).flex_none()).child(div().flex_1().min_w_0().child(message.clone()))
                .child(small("ms-pv-retry", None, "重试")),
            Test::Ok if !self.models.is_empty() => head.text_color(color(theme::GREEN)).child(Icon::new(Lucide::CircleCheck).size(px(14.)))
                .child(div().flex_1().child(if self.editing() && !self.refetched { format!("{} 个模型 · 已选 {selected}", self.models.len()) }
                    else { format!("连接成功，找到 {} 个模型 · 已选 {selected}", self.models.len()) }))
                .child(small("ms-pv-refetch", Some(Lucide::RefreshCw), "重新获取")),
            _ => head.child(div().flex_1().child("填好地址和密钥后测试，会自动读取它的模型列表")).child(small("ms-pv-test", Some(Lucide::Zap), "测试并获取模型")),
        };
        let rows = matches!(self.test, Test::Ok | Test::Idle).then(|| self.models.iter().enumerate().map(|(index, (model, on))| {
            let on = *on;
            let name = if model.name.is_empty() { model.id.clone() } else { model.name.clone() };
            h_flex().id(("ms-fm", index)).w_full().min_h(px(38.)).py(px(4.)).pl(px(12.)).pr(px(6.)).gap(px(10.)).text_size(px(13.)).text_color(color(theme::TEXT))
                .when(index > 0, |row| row.border_t_1().border_color(color(theme::LINE_SOFT)))
                .cursor_pointer().role(Role::CheckBox).aria_toggled(toggled(on)).aria_label(name.clone()).tab_index(0)
                .hover(|style| style.bg(gpui_kit::hsla(0., 0., 1., 0.025)))
                .focus_visible(|style| style.border_1().border_color(color(theme::ACCENT_TEXT)))
                .on_click(cx.listener(move |this, _, _, cx| { if let Some(entry) = this.models.get_mut(index) { entry.1 = !entry.1; } cx.notify(); }))
                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| if is_key(event, &["space"]) {
                    cx.stop_propagation();
                    if let Some(entry) = this.models.get_mut(index) { entry.1 = !entry.1; }
                    cx.notify();
                }))
                .child(check_box(on))
                .child(h_flex().flex_1().min_w_0().overflow_hidden().whitespace_nowrap()
                    .child(div().flex_none().child(name))
                    .child(div().ml(px(6.)).min_w_0().overflow_hidden().text_ellipsis().font_family(mono.clone()).text_size(px(11.5)).text_color(color(theme::FAINT)).child(model.id.clone())))
                .child(h_flex().flex_none().gap(px(4.)).text_color(color(theme::FAINT))
                    .when(model.image, |caps| caps.child(Icon::new(Lucide::Image).size(px(13.))))
                    .when(model.reasoning, |caps| caps.child(Icon::new(Lucide::Brain).size(px(13.)))))
                .child(div().flex_none().font_family(mono.clone()).text_size(px(11.5)).text_color(color(theme::MUTED))
                    .child(if model.context_window > 0 { compact_count(model.context_window) } else { String::new() }))
                .child(glyph_button(("ms-fm-edit", index), Lucide::Pencil, 26., 12.).role(Role::Button).aria_label(format!("编辑 {}", model.id)).tab_index(0)
                    .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| { cx.stop_propagation(); this.edit_found(Some(index), window, cx); })))
                .into_any_element()
        }).collect::<Vec<_>>()).unwrap_or_default();
        let add = (self.test != Test::Testing).then(|| h_flex().id("ms-pv-add-model").w_full().h(px(36.)).px(px(12.)).gap(px(8.))
            .border_t_1().border_color(color(theme::LINE_SOFT))
            .text_size(px(12.5)).text_color(color(theme::MUTED)).cursor_pointer().role(Role::Button).tab_index(0)
            .hover(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT_2)))
            .focus_visible(|style| style.bg(color(theme::HOVER)).text_color(color(theme::TEXT_2)))
            .child(Icon::new(Lucide::Plus).size(px(14.))).child("手动添加模型")
            .on_click(cx.listener(|this, _, window, cx| this.edit_found(None, window, cx))));
        v_flex().mt(px(8.)).rounded(px(10.)).border_1().border_color(color(theme::LINE)).bg(color(theme::DIALOG_FIELD)).overflow_hidden()
            .child(head).children(rows).children(add)
    }
}

impl Render for ProviderDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = pop(self.opened, window, cx);
        let viewport = window.viewport_size();
        let narrow = f32::from(viewport.width) < 720.;
        let editing = self.editing();
        let mono = cx.theme().mono_font_family.clone();
        let focused = |state: &Entity<InputState>| state.read(cx).focus_handle(cx).is_focused(window);
        let bad_at = match &self.test { Test::Bad(_, field) => *field, _ => None };
        let codex_ok = self.api == Api::Responses;
        let seg_button = |id: &'static str, on: bool, text: &'static str| h_flex().id(id).h(px(26.)).px(px(10.)).rounded(px(7.)).text_size(px(12.5))
            .cursor_pointer().role(Role::RadioButton).aria_selected(on).aria_label(text).tab_index(0)
            .text_color(color(if on { theme::TEXT } else { theme::MUTED })).when(on, |button| button.bg(color(theme::RAISED_2)))
            .focus_visible(|style| style.border_1().border_color(color(theme::ACCENT_TEXT))).child(text);
        let presets = (!editing).then(|| v_flex().mt(px(16.)).child(label("从哪种开始", None))
            .child(h_flex().id("ms-presets").flex_wrap().gap(px(6.)).role(Role::RadioGroup).aria_label("供应商类型").children(self.presets.iter().enumerate().map(|(index, preset)| {
                let on = self.preset == Some(index);
                let aria = preset.plugin.as_ref().map_or_else(|| preset.label.clone(), |plugin| format!("{}，来自插件「{plugin}」", preset.label));
                h_flex().id(("ms-preset", index)).h(px(30.)).px(px(11.)).rounded(px(8.)).border_1().text_size(px(12.5)).cursor_pointer()
                    .role(Role::RadioButton).aria_selected(on).aria_label(aria).tab_index(0)
                    .bg(color(if on { SELECTED } else { theme::DIALOG_FIELD }))
                    .border_color(if on { alpha(theme::ACCENT, 0.6) } else { color(theme::LINE) })
                    .text_color(color(if on { theme::ACCENT_TEXT } else { theme::TEXT_2 }))
                    .when(!on, |chip| chip.hover(|style| style.border_color(color(theme::BORDER_HOVER))))
                    .focus_visible(|style| style.border_color(color(theme::ACCENT_TEXT)))
                    .child(preset.label.clone())
                    .when(preset.plugin.is_some(), |chip| chip.child(div().ml(px(6.)).text_size(px(11.)).text_color(color(theme::FAINT)).child("插件")))
                    .on_click(cx.listener(move |this, _, window, cx| this.choose_preset(index, window, cx)))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| if is_key(event, &["space", "enter"]) {
                        cx.stop_propagation();
                        this.choose_preset(index, window, cx);
                    }))
            })))
            .when_some(self.chosen().and_then(|preset| preset.plugin.clone()), |field, plugin| field.child(
                hint(format!("预设来自插件「{plugin}」。添加后供应商归你管理，停用或卸载插件不会删除它。"), false).id("ms-plugin-preset"))));
        let dialog = cx.entity().downgrade();
        let api_entries: Vec<Entry> = Api::ALL.into_iter().map(|api| {
            let dialog = dialog.clone();
            Entry::Item(Item::new(api.label(), Lucide::Server, move |_, cx| { dialog.update(cx, |this, cx| this.set_api(api, cx)).ok(); }).checked(api == self.api))
        }).collect();
        let api_label = self.api.label();
        let api_pick = action_menu("ms-pv-api", &self.menu_focus, &self.highlight, move |open| field_box(open, false).id("ms-pv-api-box").pr(px(4.)).cursor_pointer()
            .role(Role::ComboBox).aria_label("接口类型").aria_expanded(open).tab_index(0)
            .focus_visible(|style| style.border_color(color(theme::BORDER_HOVER)))
            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(api_label))
            .child(Icon::new(Lucide::ChevronDown).size(px(14.)).mr(px(6.)).text_color(color(theme::MUTED))).into_any_element(), api_entries);
        let id_hint = h_flex().child("配置里的 ID：").child(div().font_family(mono.clone()).child(self.id(cx))).when(editing, |hint| hint.child("（不能改）"));
        let key_aside = if editing { "留空表示不改" } else if self.chosen().is_some_and(|preset| preset.no_key && preset.plugin.is_none()) { "本机服务可以留空" } else if self.chosen().is_some_and(|preset| preset.no_key) { "这个服务可以留空" } else { "" };
        let show_key = self.show_key;
        let key_box = field_box(focused(&self.key), bad_at == Some(Field::Key)).pr(px(6.))
            .child(div().flex_1().min_w_0().font_family(mono.clone()).text_size(px(12.5)).child(Input::new(&self.key).appearance(false).h(px(34.)).px_0().aria_label("API Key")))
            .child(glyph_button("ms-pv-eye", if show_key { Lucide::EyeOff } else { Lucide::Eye }, 26., 14.).role(Role::Button)
                .aria_label(if show_key { "隐藏密钥" } else { "显示密钥" }).tab_index(0)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.show_key = !this.show_key;
                    let masked = !this.show_key;
                    this.key.update(cx, |state, cx| state.set_masked(masked, window, cx));
                    cx.notify();
                })));
        let store = self.store;
        let write = (self.pi || self.codex).then(|| h_flex().min_w_0().gap(px(6.)).text_size(px(12.)).text_color(color(theme::FAINT))
            .child(Icon::new(Lucide::File).size(px(14.)).flex_none()).child(div().flex_none().child("写入"))
            .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().font_family(mono.clone()).text_size(px(11.5)).text_color(color(theme::MUTED))
                .child(files_of(&self.paths, self.pi, self.codex))));
        let body = v_flex().id("ms-pv-body").flex_1().min_h_0().overflow_y_scroll().px(px(18.)).pb(px(2.))
            .children(presets)
            .child(two(
                v_flex().mt(px(16.)).child(label("名称", None)).child(field_box(focused(&self.name), false).child(input(&self.name, "名称")))
                    .child(hint(id_hint, false)),
                v_flex().mt(px(16.)).child(label("接口类型", None)).child(api_pick),
                narrow))
            .child(v_flex().mt(px(16.)).child(label("Base URL", None)).child(field_box(focused(&self.url), bad_at == Some(Field::Url))
                .child(div().flex_1().min_w_0().font_family(mono.clone()).text_size(px(12.5)).child(Input::new(&self.url).appearance(false).h(px(34.)).px_0().aria_label("Base URL")))))
            .child(v_flex().mt(px(16.)).child(label("API Key", Some(key_aside.into()))).child(key_box)
                .child(h_flex().mt(px(8.)).flex_wrap().gap(px(10.)).text_size(px(12.)).text_color(color(theme::FAINT))
                    .child("存放在")
                    .child(h_flex().id("ms-pv-store").p(px(2.)).rounded(px(9.)).border_1().border_color(color(theme::LINE)).bg(color(theme::DIALOG_FIELD)).role(Role::RadioGroup).aria_label("密钥存放位置")
                        .child(seg_button("ms-pv-keychain", store == KeyStore::Keychain, "macOS 钥匙串").on_click(cx.listener(|this, _, _, cx| { this.store = KeyStore::Keychain; cx.notify(); })))
                        .child(seg_button("ms-pv-file", store == KeyStore::File, "配置文件").on_click(cx.listener(|this, _, _, cx| { this.store = KeyStore::File; cx.notify(); }))))
                    .child(if store == KeyStore::Keychain { "配置里只写读取命令，不写明文" } else { "明文写进配置文件，注意别提交到仓库" })))
            .child(v_flex().mt(px(16.)).child(label("给哪些 Agent 用", None)).child(h_flex().flex_wrap().gap(px(6.))
                .child(agent_check("ms-pv-pi", AgentKind::Pi, self.pi, true, None).on_click(cx.listener(|this, _, _, cx| { this.pi = !this.pi; cx.notify(); })))
                .child(agent_check("ms-pv-codex", AgentKind::Codex, self.codex && codex_ok, codex_ok, (!codex_ok).then_some("需 OpenAI Responses 接口"))
                    .when(codex_ok, |chip| chip.on_click(cx.listener(|this, _, _, cx| { this.codex = !this.codex; cx.notify(); }))))
                .child(agent_check("ms-pv-opencode", AgentKind::OpenCode, false, false, Some("由它自己管理供应商")))))
            .child(v_flex().mt(px(16.)).mb(px(16.)).child(label("模型", Some("勾选的模型会写进配置并出现在选择器里".into()))).child(self.found(cx)));
        let valid = self.valid(cx);
        let page = self.page.clone();
        let existing_id = self.existing.as_ref().map(|provider| provider.id.clone());
        v_flex().id("ms-provider-dialog").test_support().key_context(DIALOG_CONTEXT).track_focus(&self.focus).role(Role::Dialog).aria_label(if editing { "编辑供应商" } else { "添加供应商" })
            .max_h(px(f32::from(viewport.height) - 40.))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| if submit_key(event) {
                cx.stop_propagation();
                this.save(window, cx);
            }))
            .child(div().pt(px(18.)).px(px(18.)).child(title(if editing { Lucide::Pencil } else { Lucide::Server },
                self.existing.as_ref().map_or_else(|| "添加供应商".to_owned(), |provider| format!("编辑「{}」", provider.name)))))
            .child(body)
            .child(h_flex().pt(px(14.)).px(px(18.)).pb(px(16.)).gap(px(8.)).border_t_1().border_color(color(theme::LINE_SOFT))
                .when_some(existing_id, |foot, id| foot.child(button("ms-pv-delete", Look::LinkDanger, true)
                    .child(Icon::new(Lucide::Trash).size(px(14.))).child("删除供应商")
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        let id = id.clone();
                        page.update(cx, |page, cx| page.delete_provider(&id, window, cx)).ok();
                    })))
                .children(write)
                .child(div().flex_1())
                .child(button("ms-pv-cancel", Look::Plain, true).child("取消").on_click(|_, window, cx| window.close_dialog(cx)))
                .child(button("ms-pv-ok", Look::Primary, valid).child(shortcut(if editing { "保存" } else { "添加" }))
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx)))))
    }
}

#[cfg(test)]
mod preset_tests {
    use super::*;

    #[test]
    fn plugin_presets_follow_the_builtins_and_bring_their_models() {
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/extra-models");
        let mut plugin = crate::extensions::catalog::read_plugin(&source).unwrap().plugin;
        plugin.on = false;
        assert_eq!(presets(std::slice::from_ref(&plugin)).len(), 5, "an off plugin offers nothing");
        plugin.on = true;
        let all = presets(&[plugin]);
        assert_eq!(all.len(), 6);
        assert!(all[..5].iter().all(|preset| preset.plugin.is_none() && preset.models.is_empty()));
        let moonshot = &all[5];
        assert_eq!((moonshot.label.as_str(), moonshot.url.as_str(), moonshot.api, moonshot.no_key), ("Moonshot", "https://api.moonshot.cn/v1", Api::Completions, false));
        assert_eq!(moonshot.plugin.as_deref(), Some("额外模型"));
        assert_eq!(moonshot.models.len(), 2);
        assert_eq!((moonshot.models[1].id.as_str(), moonshot.models[1].context_window, moonshot.models[1].reasoning), ("kimi-k2-thinking", 262144, true));
    }
}
