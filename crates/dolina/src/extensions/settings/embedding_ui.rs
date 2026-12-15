use super::super::embedding::{self, Remote};
use super::*;
use crate::model_config::Provider;
use crate::model_settings::{dialogs as style, menu};
use gpui_kit::Focusable as _;
use gpui_kit::base::Disableable as _;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::InputEvent;

// Downloads belong to the app so leaving Settings and returning keeps the same progress.
#[derive(Default)]
struct LocalDownload(Option<DownloadProgress>);
impl gpui_kit::Global for LocalDownload {}

struct DownloadProgress {
    message: String,
    from: f32,
    target: f32,
    changed: std::time::Instant,
}

impl DownloadProgress {
    fn new(message: String, fraction: f32) -> Self {
        Self {
            message,
            from: fraction,
            target: fraction,
            changed: std::time::Instant::now(),
        }
    }

    fn elapsed(&self) -> f32 {
        (self.changed.elapsed().as_secs_f32() / 0.4).min(1.)
    }

    fn shown(&self) -> f32 {
        self.target - (self.target - self.from) * (1. - self.elapsed()).powi(4)
    }

}

const OFF: &str = "不用，只做全文检索";
fn save(mode: embedding::Mode) -> Result<()> {
    Library::update(&root(), |state| {
        state.embedding = mode;
        Ok(())
    })
}

pub(super) fn warning(label: String) -> impl IntoElement {
    h_flex()
        .gap(px(5.))
        .rounded_full()
        .px(px(8.))
        .h(px(20.))
        .bg(theme::alpha(theme::ACCENT, 0.12))
        .text_color(color(theme::ACCENT_TEXT))
        .text_size(px(11.5))
        .child(
            div()
                .size(px(6.))
                .rounded_full()
                .bg(color(theme::ACCENT_TEXT)),
        )
        .child(label)
}

pub(super) fn semantic_row(
    state: &Library,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let busy = cx.default_global::<LocalDownload>().0.is_some();
    let picker = picker(state, busy, window, cx);
    if let Some(progress) = &cx.global::<LocalDownload>().0 {
        let fraction = progress.target;
        if !cx.reduce_motion() && progress.from != fraction && progress.elapsed() < 1. {
            window.request_animation_frame();
        }
        let shown = if cx.reduce_motion() { fraction } else { progress.shown() };
        let bar = div()
            .id("embedding-progress")
            .role(Role::ProgressIndicator)
            .aria_label("下载嵌入模型")
            .aria_min_numeric_value(0.)
            .aria_max_numeric_value(100.)
            .aria_numeric_value((fraction * 100.).round() as f64)
            .w_full()
            .max_w(px(320.))
            .h(px(4.))
            .mt(px(5.))
            .rounded_full()
            .bg(color(theme::RAISED_2))
            .child(
                div()
                    .h_full()
                    .w(relative(shown))
                    .rounded_full()
                    .bg(color(theme::ACCENT)),
            );
        return retrieval_row(
            "语义检索",
            progress.message.clone(),
            Some(bar.into_any_element()),
            picker,
        );
    }
    let changed = state.embedding.remote().and_then(|remote| {
        embedding::providers()
            .into_iter()
            .find(|p| {
                p.id == remote.provider
                    && embedding::endpoint(p).is_ok_and(|url| url != remote.endpoint)
            })
            .map(|provider| (remote.clone(), provider))
    });
    let Some((remote, provider)) = changed else {
        let detail = match state.embedding.remote() {
            Some(remote) => format!(
                "用 {} 的接口算向量，知识库和记忆的内容会发给它",
                remote.provider
            ),
            None if state.embedding.enabled() => {
                "用嵌入模型找意思相近的段落，和全文检索的结果合并排序".into()
            }
            None => "只做全文检索。中文按三个字一组建索引，不需要模型".into(),
        };
        return retrieval_row("语义检索", detail, None, picker);
    };
    let review = Button::new("review-embedding-address")
        .ghost()
        .label("重新确认")
        .text_color(color(theme::ACCENT_TEXT))
        .on_click(move |_, window, cx| {
            open_remote(
                vec![provider.clone()],
                Some(remote.clone()),
                true,
                window,
                cx,
            );
        });
    h_flex()
        .gap(px(14.))
        .px(px(16.))
        .py(px(13.))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(3.))
                .child(
                    h_flex()
                        .gap(px(8.))
                        .child("语义检索")
                        .child(warning("已暂停".into())),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .child(paragraph("供应商地址变了，期间用全文检索"))
                        .child(review),
                ),
        )
        .child(picker)
        .into_any_element()
}

fn picker(
    state: &Library,
    busy: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let enabled = state.embedding.enabled();
    let remote = state.embedding.remote().cloned();
    let label = if !enabled {
        OFF.into()
    } else if let Some(r) = &remote {
        format!("{} · {}", r.model, r.provider)
    } else {
        format!(
            "{} · 本机",
            if matches!(state.embedding, embedding::Mode::MiniLm) {
                knowledge::MINI.name
            } else {
                knowledge::BGE.name
            }
        )
    };
    let current = state.embedding.clone();

    let focus = window
        .use_keyed_state("embedding-menu-focus", cx, |_, cx| cx.focus_handle())
        .read(cx)
        .clone();
    let highlight = window
        .use_keyed_state("embedding-menu-keys", cx, |_, _| {
            menu::Highlight::tabbable()
        })
        .read(cx)
        .clone();
    let reset = highlight.clone();
    let trigger = move |open| {
        h_flex()
            .id("embedding-model")
            .test_support()
            .role(Role::Button)
            .tab_index(0)
            .aria_label(format!("嵌入模型 · {label}"))
            .aria_expanded(open)
            .h(px(30.))
            .px(px(10.))
            .gap(px(7.))
            .min_w_0()
            .rounded(px(9.))
            .border_1()
            .border_color(color(theme::LINE))
            .bg(color(theme::MAIN))
            .text_color(color(theme::TEXT_2))
            .text_size(px(13.))
            .when(!busy, |el| {
                el.cursor_pointer().hover(|el| el.bg(color(theme::RAISED)))
            })
            .focus_visible(|el| el.border_color(color(theme::ACCENT_TEXT)))
            .child(Icon::new(IconName::Brain).size(px(14.)).flex_none())
            .child(div().min_w_0().truncate().child(label.clone()))
            .child(Icon::new(IconName::ChevronDown).size(px(12.)).flex_none())
            .into_any_element()
    };
    if busy {
        return trigger(false);
    }
    Popover::new("embedding-menu")
        .appearance(false)
        .anchor(Anchor::TopRight)
        .offset(px(6.))
        .track_focus(&focus)
        .on_open_change(move |_, _, _| reset.reset())
        .trigger(crate::widgets::Trigger::new(trigger))
        .content(move |_, _, cx| {
            let choices = embedding::providers();
            let empty = choices.is_empty();
            let previous = remote.clone();
            let mut provider = menu::Item::new(
                if empty {
                    "供应商接口"
                } else {
                    "供应商接口…"
                },
                IconName::Brain,
                move |window, cx| {
                    if empty {
                        Workspace::with_global(window, cx, |workspace, window, cx| {
                            workspace.add_model_provider(window, cx)
                        });
                    } else {
                        open_remote(choices.clone(), previous.clone(), false, window, cx);
                    }
                },
            )
            .desc(if empty {
                "还没有 OpenAI 兼容供应商"
            } else {
                "用「模型」页里 OpenAI 兼容供应商的 /embeddings，内容会发给供应商"
            })
            .checked(enabled && remote.is_some() && !empty);
            provider.lead = None;
            if empty {
                provider.trailing_link = Some("去添加".into());
            }
            let mut off = menu::Item::new(OFF, IconName::Brain, move |window, cx| {
                if enabled {
                    if let Err(e) = save(embedding::Mode::Off) {
                        open(FormKind::Report("设置嵌入模型", vec![e]), window, cx);
                    }
                    with_workspace(window, cx);
                }
            })
            .desc("中文按三个字一组建索引，不需要模型")
            .checked(!enabled);
            off.lead = None;
            let mut rows = vec![
                menu::Entry::Header("嵌入模型".into()),
                menu::Entry::Item(off),
            ];
            for (spec, mode, description) in [
                (
                    &knowledge::BGE,
                    embedding::Mode::Local,
                    "中文够用，约 95 MB",
                ),
                (
                    &knowledge::MINI,
                    embedding::Mode::MiniLm,
                    "跨语言检索，约 135 MB",
                ),
            ] {
                let selected = current == mode;
                let cached = spec.downloaded(&root());
                let status = if cached {
                    "已下载"
                } else {
                    "首次选用时下载"
                };
                let mut item = menu::Item::new(
                    format!("{} · 本机", spec.name),
                    IconName::Brain,
                    move |window, cx| {
                        if selected || cx.global::<LocalDownload>().0.is_some() {
                            return;
                        }
                        let message = if cached {
                            format!("正在加载 {} · 本机，期间照常用全文检索", spec.name)
                        } else {
                            download_message(spec, 0)
                        };
                        cx.global_mut::<LocalDownload>().0 =
                            Some(DownloadProgress::new(message, if cached { 1. } else { 0. }));
                        with_workspace(window, cx);
                        let mode = mode.clone();
                        window
                            .spawn(cx, async move |cx| {
                                let (tx, rx) = async_channel::unbounded();
                                let loading = cx.background_spawn(async move {
                                    knowledge::prepare_model(&root(), spec, Some(&tx))
                                });
                                while let Ok(mb) = rx.recv().await {
                                    if cached {
                                        continue;
                                    }
                                    let total = spec.size_mb;
                                    let mb = mb.min(total);
                                    let message = download_message(spec, mb);
                                    let _ = cx.update(|window, cx| {
                                        let Some(progress) = &cx.global::<LocalDownload>().0 else {
                                            return;
                                        };
                                        let shown = progress.shown();
                                        cx.global_mut::<LocalDownload>().0 =
                                            Some(DownloadProgress {
                                                message,
                                                from: shown,
                                                target: mb as f32 / total as f32,
                                                changed: std::time::Instant::now(),
                                            });
                                        with_workspace(window, cx);
                                    });
                                }
                                let result = loading.await;
                                let _ = cx.update(|window, cx| {
                                    cx.global_mut::<LocalDownload>().0 = None;
                                    if let Err(e) = result.and_then(|_| save(mode)) {
                                        open(FormKind::Report("设置嵌入模型", vec![e]), window, cx);
                                    }
                                    with_workspace(window, cx);
                                });
                            })
                            .detach();
                    },
                )
                .desc(format!("{description}，内容不出本机 · {status}"))
                .checked(selected);
                item.lead = None;
                rows.push(menu::Entry::Item(item));
            }
            rows.push(menu::Entry::Item(provider));
            let rows = std::rc::Rc::new(rows);
            menu::render(&rows, &focus, &highlight, cx)
        })
        .into_any_element()
}

fn download_message(spec: &knowledge::LocalModel, mb: u64) -> String {
    if mb == spec.size_mb {
        return format!("已下载，正在验证 {} · 本机，期间照常用全文检索", spec.name);
    }
    format!(
        "正在下载 {} · 本机：{mb} / {} MB，下载完先校验 SHA-256，期间照常用全文检索",
        spec.name, spec.size_mb
    )
}

fn default_model(p: &Provider) -> &str {
    if p.base_url.trim_end_matches('/') == "https://api.openai.com/v1" {
        "text-embedding-3-small"
    } else {
        ""
    }
}

struct Dialog {
    choices: Vec<Provider>,
    old_address: Option<String>,
    index: usize,
    input: Entity<InputState>,
    ack: bool,
    busy: bool,
    closed: bool,
    error: Option<String>,
    focus: FocusHandle,
}

fn open_remote(
    choices: Vec<Provider>,
    current: Option<Remote>,
    review: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let index = current
        .as_ref()
        .and_then(|r| choices.iter().position(|p| p.id == r.provider))
        .unwrap_or(0);
    let model = current
        .as_ref()
        .filter(|r| r.provider == choices[index].id)
        .map_or(default_model(&choices[index]), |r| &r.model)
        .to_owned();
    let input = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("按供应商文档填写")
            .default_value(model)
    });
    let view = cx.new(|cx| {
        cx.subscribe(&input, |this: &mut Dialog, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.error = None;
                cx.notify();
            }
        })
        .detach();
        Dialog {
            old_address: current
                .filter(|_| review)
                .map(|r| r.endpoint.trim_end_matches("/embeddings").to_owned()),
            choices,
            index,
            input,
            ack: false,
            busy: false,
            closed: false,
            error: None,
            focus: cx.focus_handle(),
        }
    });
    let focus = view.read(cx).focus.clone();
    window.open_dialog(cx, move |d, window, _| {
        let weak = view.downgrade();
        d.centered()
            .width(px(580f32.min(f32::from(window.viewport_size().width) - 24.)))
            .rounded(px(16.))
            .bg(color(theme::DIALOG))
            .entrance(DialogEntrance::Fade)
            .close_button(false)
            .p_0()
            .on_ok(|_, _, _| false)
            .on_cancel(move |_, _, cx| {
                let _ = weak.update(cx, |s, _| s.closed = true);
                true
            })
            .child(view.clone())
    });
    window.defer(cx, move |window, cx| window.focus(&focus, cx));
}

impl Dialog {
    fn test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let p = &self.choices[self.index];
        let model = self.input.read(cx).value().trim().to_string();
        if self.busy
            || self.closed
            || model.is_empty()
            || !(self.ack || self.old_address.is_none() && embedding::local(&p.base_url))
        {
            return;
        }
        let Ok(endpoint) = embedding::endpoint(p) else {
            return;
        };
        let mut remote = Remote {
            provider: p.id.clone(),
            model,
            endpoint,
            dim: 0,
        };
        self.busy = true;
        self.error = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    remote.dim = remote.request(&["嵌入模型测试".into()], true)?[0].len();
                    Ok::<_, String>(remote)
                })
                .await;
            let _ = this.update_in(cx, |s, window, cx| {
                if s.closed {
                    return;
                }
                s.busy = false;
                match result.and_then(|r| save(embedding::Mode::Provider(r))) {
                    Ok(()) => {
                        s.closed = true;
                        window.close_dialog(cx);
                        with_workspace(window, cx);
                    }
                    Err(e) => {
                        s.error = Some(e);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }
}

impl Render for Dialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.choices[self.index];
        let local = embedding::local(&p.base_url);
        let review = self.old_address.is_some();
        let submit = if review {
            "测试并恢复"
        } else {
            "测试并启用"
        };
        let ready = !self.busy
            && (local && !review || self.ack)
            && !self.input.read(cx).value().trim().is_empty();
        let index = self.index;
        let entity = cx.entity().downgrade();
        let names = self
            .choices
            .iter()
            .map(|p| p.name.clone())
            .collect::<Vec<_>>();
        let select = Button::new("embed-provider")
            .outline()
            .disabled(self.busy)
            .accessibility_label(p.name.clone())
            .w_full()
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .child(p.name.clone())
                    .child(Icon::new(IconName::ChevronDown).size(px(14.))),
            )
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                for (i, n) in names.iter().enumerate() {
                    let entity = entity.clone();
                    let name = n.clone();
                    menu = menu.item(
                        PopupMenuItem::element(move |_, _| div().child(name.clone()))
                            .accessibility_label(n.clone())
                            .checked(i == index)
                            .on_click(move |_, window, cx| {
                                let _ = entity.update(cx, |s, cx| {
                                    if s.index == i {
                                        return;
                                    }
                                    s.index = i;
                                    s.ack = false;
                                    s.error = None;
                                    s.input.update(cx, |input, cx| {
                                        input.set_value(default_model(&s.choices[i]), window, cx)
                                    });
                                    cx.notify();
                                });
                            }),
                    );
                }
                menu
            });
        let count =
            Library::load(&root()).map_or(0, |s| s.knowledge.iter().filter(|b| b.on).count());
        let consent = if review {
            "我确认新地址可信".to_owned()
        } else {
            format!("我知道这些内容会发给 {}", p.name)
        };
        let title = if review {
            format!("确认 {} 的新地址", p.name)
        } else {
            "用供应商接口算向量".into()
        };
        let message = if review {
            let cost = if local { "" } else { "，按量计费" };
            format!(
                "之后知识库全文、记忆和每次检索的问题都会发到新地址{cost}。恢复后给 {count} 个知识库和记忆重新算向量，期间照常用全文检索"
            )
        } else if local {
            format!(
                "地址是本机，知识库和记忆的内容不出这台电脑。启用后给 {count} 个知识库和记忆重新算向量"
            )
        } else {
            format!(
                "知识库全文、记忆和每次检索的问题都会发给 {}，按量计费。启用后给 {count} 个知识库和记忆重新算向量，期间照常用全文检索",
                p.name
            )
        };
        let warning = review || !local;
        v_flex()
            .track_focus(&self.focus)
            .gap(px(14.))
            .text_size(px(13.))
            .text_color(color(theme::TEXT_2))
            .on_key_down(cx.listener(|s, e: &KeyDownEvent, window, cx| {
                if e.keystroke.key == "enter"
                    && (e.keystroke.modifiers.platform || e.keystroke.modifiers.control)
                {
                    s.test(window, cx);
                }
            }))
            .child(
                h_flex()
                    .px(px(18.))
                    .pt(px(18.))
                    .text_size(px(15.))
                    .gap(px(8.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(Icon::new(IconName::Brain))
                    .child(title),
            )
            .child(
                h_flex()
                    .px(px(18.))
                    .items_start()
                    .flex_wrap()
                    .gap(px(12.))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(150.))
                            .gap(px(5.))
                            .child("供应商")
                            .child(select)
                            .when_some(self.old_address.clone(), |r, old| {
                                r.child(paragraph(old).line_through())
                            })
                            .child(paragraph(p.base_url.clone())),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(150.))
                            .gap(px(5.))
                            .child("嵌入模型")
                            .child(
                                style::field_box(
                                    self.input.focus_handle(cx).is_focused(window),
                                    false,
                                )
                                .child(
                                    Input::new(&self.input)
                                        .appearance(false)
                                        .disabled(self.busy)
                                        .aria_label("嵌入模型"),
                                ),
                            ),
                    ),
            )
            .child(
                inline_note(
                    if warning {
                        IconName::TriangleAlert
                    } else {
                        IconName::Shield
                    },
                    message,
                    warning,
                )
                .mx(px(18.)),
            )
            .when(warning, |r| {
                r.child(
                    Checkbox::new("embed-consent")
                        .mx(px(18.))
                        .self_start()
                        .label(consent)
                        .disabled(self.busy)
                        .checked(self.ack)
                        .on_change(cx.listener(|s, checked, _, cx| {
                            s.ack = *checked;
                            cx.notify();
                        })),
                )
            })
            .when(self.busy, |r| {
                r.child(paragraph("正在发一段测试文本到 /embeddings…"))
            })
            .when_some(self.error.clone(), |r, e| {
                r.child(paragraph(e).text_color(color(theme::RED)))
            })
            .child(
                h_flex()
                    .border_t_1()
                    .border_color(color(theme::LINE_SOFT))
                    .px(px(18.))
                    .py(px(14.))
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        Button::new("embed-cancel")
                            .label("取消")
                            .on_click(cx.listener(|s, _, window, cx| {
                                s.closed = true;
                                window.close_dialog(cx);
                            })),
                    )
                    .child(
                        Button::new("embed-test")
                            .bg(color(theme::ACCENT))
                            .text_color(color(theme::ACCENT_INK))
                            .disabled(!ready)
                            .when(!ready, |b| b.opacity(0.45))
                            .accessibility_label(submit)
                            .child(style::shortcut(submit))
                            .on_click(cx.listener(|s, _, window, cx| s.test(window, cx))),
                    ),
            )
    }
}
