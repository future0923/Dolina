//! Settings → 插件 → 内置: one card per plugin the kernel loads, drawn only
//! from its manifest's `Card`, so this page never names a plugin.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, Div, FocusHandle, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, relative,
};

use super::{Library, root};
use crate::settings::SettingsTab;
use crate::model_settings::{self as cards, Kind, Motion, State as Pill};
use crate::plugins::{self, Card, Fix, Manifest, State, Switch, Tint, Warning};
use crate::theme::{self, alpha, color};
use crate::workspace::Workspace;

/// Below this the settings buttons and the lock label give way (`max-width: 900px`).
const ROOMY: f32 = 900.;
/// Below this the chips lose their indent and descriptions drop under their key (`max-width: 760px`).
const NARROW: f32 = 760.;

/// The last answer of a card's `check`, which runs off the UI thread.
#[derive(Default)]
struct Checked {
    warning: Option<Warning>,
    at: Option<Instant>,
    epoch: u64,
    running: bool,
}

struct Fold {
    open: bool,
    changed: Option<Instant>,
    height: Rc<Cell<f32>>,
}

pub(super) fn section(
    library: &Library,
    viewport: f32,
    workspace: &Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Div {
    let plugins = plugins::plugins(&root());
    v_flex().child(
        v_flex()
            .id("builtin-plugins")
            .test_support()
            .w_full()
            .gap(px(10.))
            .children(
                plugins
                    .into_iter()
                    .enumerate()
                    .map(|(index, (manifest, state))| {
                        let content = card(index, manifest, state, library, viewport, window, cx);
                        super::settings::navigation::target(workspace, SettingsTab::Plugins, manifest.id, content, window, cx)
                    }),
            ),
    )
}

/// The card's warning as last checked; asks again in the background once the
/// answer is older than [`plugins::CHECK_EVERY`].
pub(super) fn warning<T: 'static>(
    index: usize,
    card: &Card,
    window: &mut Window,
    cx: &mut Context<T>,
) -> Option<Warning> {
    let check = card.check?;
    let state = window.use_keyed_state(("builtin-plugin-check", index), cx, |_, _| {
        Checked::default()
    });
    let (warning, stale) = {
        let checked = state.read(cx);
        let stale = !checked.running
            && (checked.epoch != plugins::check_epoch()
                || checked
                    .at
                    .is_none_or(|at| at.elapsed() >= plugins::CHECK_EVERY));
        (checked.warning, stale)
    };
    if stale {
        state.update(cx, |checked, _| checked.running = true);
        let epoch = plugins::check_epoch();
        cx.spawn(async move |workspace, cx| {
            let warning = cx.background_spawn(async move { check() }).await;
            state.update(cx, |checked, _| {
                *checked = Checked {
                    warning,
                    at: Some(Instant::now()),
                    epoch,
                    running: false,
                }
            });
            let _ = workspace.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }
    warning
}

fn tint(tint: Tint) -> (Hsla, Hsla) {
    match tint {
        Tint::Amber => (alpha(theme::ACCENT, 0.12), color(theme::ACCENT_TEXT)),
        Tint::Green => (alpha(theme::GREEN, 0.11), color(theme::GREEN)),
        Tint::Slate => (alpha(theme::SLATE, 0.12), color(theme::SLATE)),
    }
}

fn is_hook(key: &str) -> bool {
    key.contains('.')
}

/// What switching the plugin off takes away, built from the points it registers.
fn note(manifest: &Manifest) -> String {
    let card = &manifest.card;
    let has = |key: &str| card.points.iter().any(|(point, ..)| *point == key);
    let hooks = card.points.iter().any(|(point, ..)| is_hook(point));
    let mut text = if let Switch::Locked(reason) = card.switch {
        format!("{reason}。")
    } else if has("mentions") && has("contextProviders") {
        "关闭立即拒绝现有对话的新检索；正带有知识库引用的未发送草稿会保留。资料、索引和历史引用都不删除。".into()
    } else {
        let gone = [
            has("agentContext").then_some("新对话不再注入"),
            has("composerActions").then_some("输入框里的入口隐藏"),
            hooks.then_some("钩子不再运行"),
            has("backgroundTasks").then_some("后台任务停下"),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("、");
        format!("关闭后，它在对话里的入口一起消失：{gone}。存下的数据不删。")
    };
    if hooks {
        text.push_str("钩子每个最多等 2 秒，超时或出错时消息照常发送。");
    }
    text
}

fn shown_on(manifest: &Manifest, state: &State, library: &Library) -> bool {
    let loaded = *state != State::Off;
    match manifest.card.switch {
        Switch::Setting { on, .. } => loaded && on(library),
        Switch::Plugin | Switch::Locked(_) => loaded,
    }
}

fn flip(
    manifest: &'static Manifest,
    was_on: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let data = root();
    let name = manifest.name;
    let result = match manifest.card.switch {
        Switch::Locked(_) => return,
        Switch::Plugin => plugins::set_enabled(&data, manifest.id, !was_on).map(|()| {
            if manifest.card.points.iter().any(|(point, ..)| *point == "contextProviders") {
                return if was_on { format!("{name}已关闭，资料和索引保留") } else { format!("{name}已开启") };
            }
            format!(
                "{}「{name}」，从下一次对话启动起生效",
                if was_on { "已停用" } else { "已启用" }
            )
        }),
        Switch::Setting { on, flip, kept } => Library::update(&data, |library| {
            if on(library) == was_on {
                flip(library);
            }
            Ok(())
        })
        .and_then(|()| {
            let loaded = plugins::plugins(&data)
                .into_iter()
                .any(|(plugin, state)| plugin.id == manifest.id && state != State::Off);
            if was_on || loaded {
                Ok(())
            } else {
                plugins::set_enabled(&data, manifest.id, true)
            }
        })
        .map(|()| {
            if was_on {
                format!("已关闭「{name}」，{kept}")
            } else {
                format!("已打开「{name}」，从下一次对话启动起生效")
            }
        }),
    };
    match result {
        Ok(message) | Err(message) => window.push_notification(message, cx),
    }
    cx.notify();
}

fn retry(
    manifest: &'static Manifest,
    chevron: &FocusHandle,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let data = root();
    plugins::retry(&data);
    let state = plugins::plugins(&data)
        .into_iter()
        .find_map(|(plugin, state)| (plugin.id == manifest.id).then_some(state));
    let message = match state {
        Some(State::Failed(error)) => format!("「{}」还是没能启动：{error}", manifest.name),
        _ => {
            window.focus(chevron, cx);
            format!("「{}」已重新启动", manifest.name)
        }
    };
    window.push_notification(message, cx);
    cx.notify();
}

#[allow(clippy::too_many_arguments)]
fn card(
    index: usize,
    manifest: &'static Manifest,
    state: State,
    library: &Library,
    viewport: f32,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let card = &manifest.card;
    let roomy = viewport > ROOMY;
    let narrow = viewport <= NARROW;
    let fold = window.use_keyed_state(("builtin-plugin-fold", index), cx, |_, _| Fold {
        open: false,
        changed: None,
        height: Rc::new(Cell::new(0.)),
    });
    let chevron = window
        .use_keyed_state(("builtin-plugin-chev-focus", index), cx, |_, cx| {
            cx.focus_handle().tab_index(0).tab_stop(true)
        })
        .read(cx)
        .clone();
    let (open, changed, height) = {
        let fold = fold.read(cx);
        (fold.open, fold.changed, fold.height.clone())
    };
    let on = shown_on(manifest, &state, library);
    let warning = warning(index, card, window, cx);
    let failed = match &state {
        State::Failed(error) => Some(error.clone()),
        _ => None,
    };
    let pill = match (&state, &warning) {
        (State::Failed(_), _) => Some(cards::status("出错", Pill::Bad)),
        (State::Pending(_), _) => Some(cards::status("等待中", Pill::Warn)),
        (_, Some(warning)) => Some(cards::status(warning.label, Pill::Warn)),
        _ => None,
    };
    let about: SharedString = match &state {
        State::Failed(error) => format!("启动失败：{error}。其他插件照常运行。").into(),
        State::Pending(reason) => reason.clone().into(),
        _ if !on && card.off_about.is_some() => card.off_about.unwrap_or_default().into(),
        _ => card.about.into(),
    };
    let motion = Motion::new(open, changed.filter(|_| !cx.reduce_motion()), window);
    let toggle = {
        let fold = fold.clone();
        move |_: &mut Workspace,
              _: &gpui_kit::ClickEvent,
              _: &mut Window,
              cx: &mut Context<Workspace>| {
            fold.update(cx, |fold, _| {
                fold.open = !fold.open;
                fold.changed = Some(Instant::now());
            });
            cx.notify();
        }
    };

    let mut controls = h_flex().flex_none().h(px(32.)).gap(px(4.));
    if failed.is_some() {
        let chevron = chevron.clone();
        controls = controls.child(cards::stop_mouse(
            cards::small_button(
                ("builtin-plugin-retry", index),
                Some(IconName::RefreshCw),
                "重试",
                Kind::Plain,
            )
            .test_support()
            .on_click(cx.listener(move |_, _, window, cx| retry(manifest, &chevron, window, cx))),
        ));
    }
    if let Some(warning) = warning {
        controls = controls.child(cards::stop_mouse(
            cards::small_button(
                ("builtin-plugin-fix", index),
                Some(warning.icon),
                warning.action,
                Kind::Plain,
            )
            .test_support()
            .on_click(move |_, window, cx| {
                let started = match warning.fix {
                    Fix::Open(url) => {
                        cx.open_url(url);
                        Ok(())
                    }
                    Fix::Run(run) => run(),
                };
                match started {
                    Ok(()) => window.push_notification(warning.done, cx),
                    Err(error) => window.push_notification(error, cx),
                }
            }),
        ));
    }
    if let Some((tab, label)) = card.settings.filter(|_| roomy) {
        controls = controls.child(cards::stop_mouse(
            cards::small_button(("builtin-plugin-settings", index), None, label, Kind::Plain)
                .test_support()
                .child(Icon::new(IconName::ChevronRight).size(px(13.)))
                .on_click(cx.listener(move |workspace, _, window, cx| {
                    workspace.show_settings(tab, window, cx)
                })),
        ));
    }
    controls = controls.child(cards::stop_mouse(match card.switch {
        Switch::Locked(reason) => h_flex()
            .id(("builtin-plugin-lock", index))
            .h(px(26.))
            .px(px(8.))
            .gap(px(5.))
            .whitespace_nowrap()
            .text_size(px(12.))
            .text_color(color(theme::FAINT))
            .aria_label(format!("暂不能关：{reason}"))
            .child(Icon::new(IconName::Lock).size(px(12.)))
            .when(roomy, |lock| lock.child("暂不能关"))
            .tooltip(move |window, cx| Tooltip::new(reason).build(window, cx))
            .into_any_element(),
        Switch::Plugin | Switch::Setting { .. } => h_flex()
            .id(("builtin-plugin-switch", index))
            .test_support()
            .role(Role::Switch)
            .aria_label(format!("启用内置插件 {}", manifest.name))
            .aria_toggled(if on {
                gpui_kit::accesskit::Toggled::True
            } else {
                gpui_kit::accesskit::Toggled::False
            })
            .tab_index(0)
            .mx(px(4.))
            .cursor_pointer()
            .rounded_full()
            .focus_visible(|item| item.opacity(0.68))
            .child(crate::widgets::switch(on))
            .tooltip(move |window, cx| {
                Tooltip::new(if on { "关闭" } else { "打开" }).build(window, cx)
            })
            .on_key_down(cx.listener(move |_, event: &gpui_kit::KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    cx.stop_propagation();
                    flip(manifest, on, window, cx);
                }
            }))
            .on_click(cx.listener(move |_, _, window, cx| flip(manifest, on, window, cx)))
            .into_any_element(),
    }));
    let toggle_label = format!(
        "{} {} 的详情",
        if open { "收起" } else { "展开" },
        manifest.name
    );
    controls = controls.child(cards::stop_mouse(
        cards::bare_button(("builtin-plugin-chev", index), 28.)
            .test_support()
            .track_focus(&chevron)
            .role(Role::Button)
            .aria_label(toggle_label)
            .aria_expanded(open)
            .focus_visible(|style| style.border_1().border_color(color(theme::ACCENT_TEXT)))
            .tooltip(move |window, cx| {
                Tooltip::new(if open { "收起详情" } else { "展开详情" }).build(window, cx)
            })
            .on_click(cx.listener(toggle.clone()))
            .child(
                Icon::new(IconName::ChevronDown)
                    .size(px(14.))
                    .rotate(gpui_kit::radians(motion.turn * std::f32::consts::PI)),
            ),
    ));

    let (fill, ink) = tint(card.tint);
    let top = v_flex()
        .id(("builtin-plugin-top", index))
        .test_support()
        .pt(px(14.))
        .pb(px(14.))
        .pl(px(16.))
        .pr(px(12.))
        .cursor_pointer()
        .on_click(cx.listener(toggle))
        .child(
            h_flex()
                .items_start()
                .gap(px(14.))
                .child(
                    h_flex()
                        .size(px(32.))
                        .flex_none()
                        .justify_center()
                        .rounded(px(9.))
                        .bg(fill)
                        .text_color(ink)
                        .child(Icon::new(card.icon).size(px(16.))),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            h_flex()
                                .min_h(px(22.))
                                .flex_wrap()
                                .gap(px(8.))
                                .text_size(px(14.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(color(theme::TEXT))
                                .child(manifest.name)
                                .children(pill),
                        )
                        .child(
                            div()
                                .mt(px(3.))
                                .text_size(px(12.5))
                                .line_height(relative(1.55))
                                .text_color(color(if failed.is_some() {
                                    theme::RED
                                } else {
                                    theme::MUTED
                                }))
                                .child(about),
                        ),
                )
                .child(controls),
        );
    let body = (motion.height > 0.).then(|| {
        let inner = inner(manifest, narrow, cx)
            .id(("builtin-plugin-fold", index))
            .test_support()
            .opacity(motion.alpha);
        let measure = height.clone();
        let measured = div().on_children_prepainted(move |children, _, _| {
            if let Some(child) = children.first() {
                measure.set(f32::from(child.size.height));
            }
        });
        if motion.height >= 1. {
            measured.child(inner).into_any_element()
        } else {
            measured
                .h(px(height.get() * motion.height))
                .overflow_hidden()
                .child(inner.flex_none())
                .into_any_element()
        }
    });
    v_flex()
        .id(("builtin-plugin", index))
        .test_support()
        .w_full()
        .rounded(px(14.))
        .border_1()
        .border_color(color(theme::LINE_SOFT))
        .bg(color(cards::CARD))
        .child(top)
        .children(body)
        .into_any_element()
}

fn inner(manifest: &Manifest, narrow: bool, cx: &mut Context<Workspace>) -> Div {
    let card = &manifest.card;
    let mono = cx.theme().mono_font_family.clone();
    let locked = matches!(card.switch, Switch::Locked(_));
    let rows = card
        .points
        .iter()
        .enumerate()
        .map(|(position, (key, label, detail))| {
            let key = div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .font_family(mono.clone())
                .text_size(px(12.5))
                .text_color(color(theme::TEXT))
                .child(*key);
            let label = div()
                .w(px(116.))
                .flex_none()
                .whitespace_nowrap()
                .text_size(px(12.))
                .text_color(color(theme::TEXT_2))
                .child(if is_hook(card.points[position].0) {
                    format!("钩子 · {label}")
                } else {
                    (*label).to_owned()
                });
            let detail = div()
                .min_w_0()
                .text_size(px(12.5))
                .line_height(relative(1.5))
                .text_color(color(theme::MUTED))
                .child(*detail);
            let row = if narrow {
                v_flex()
                    .gap(px(8.))
                    .child(h_flex().gap(px(12.)).child(key.flex_1()).child(label))
                    .child(detail)
            } else {
                h_flex()
                    .gap(px(12.))
                    .child(key.w(px(150.)).flex_none())
                    .child(label)
                    .child(detail.flex_1())
            };
            row.min_h(px(42.))
                .py(px(6.))
                .px(px(12.))
                .justify_center()
                .when(position > 0, |row| {
                    row.border_t_1().border_color(color(theme::LINE_SOFT))
                })
        });
    let id_part = |label: &'static str, values: Vec<&'static str>| {
        h_flex()
            .flex_none()
            .gap(px(4.))
            .child(label)
            .when(values.is_empty(), |part| part.child("无"))
            .children(values.into_iter().enumerate().map(|(position, value)| {
                h_flex().when(position > 0, |part| part.child("、")).child(
                    div()
                        .font_family(mono.clone())
                        .text_size(px(11.5))
                        .text_color(color(theme::TEXT_2))
                        .child(value),
                )
            }))
    };
    v_flex()
        .w_full()
        .border_t_1()
        .border_color(color(theme::LINE_SOFT))
        .p(px(12.))
        .child(
            h_flex()
                .items_start()
                .gap(px(8.))
                .mx(px(4.))
                .mb(px(12.))
                .text_size(px(12.5))
                .line_height(relative(1.6))
                .text_color(color(theme::MUTED))
                .child(
                    Icon::new(if locked {
                        IconName::Lock
                    } else {
                        IconName::Shield
                    })
                    .size(px(14.))
                    .mt(px(3.))
                    .flex_none()
                    .text_color(color(theme::FAINT)),
                )
                .child(div().flex_1().min_w_0().child(note(manifest))),
        )
        .child(
            v_flex()
                .w_full()
                .rounded(px(10.))
                .border_1()
                .border_color(color(theme::LINE_SOFT))
                .bg(color(cards::LIST))
                .overflow_hidden()
                .children(rows),
        )
        .child(
            h_flex()
                .flex_wrap()
                .gap_x(px(16.))
                .gap_y(px(6.))
                .mt(px(10.))
                .mx(px(4.))
                .text_size(px(12.))
                .text_color(color(theme::MUTED))
                .child(id_part("ID", vec![manifest.id]))
                .child(id_part("提供", manifest.provides.to_vec()))
                .child(id_part("依赖", manifest.requires.to_vec()))
                .child(id_part("宿主 API", vec![manifest.api])),
        )
}
