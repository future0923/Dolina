use super::*;
use crate::plugins::worker::pages::{self, StatusTarget};
use peregrine_plugin_api::ui::{StatusValue, Tone};

const INTERVAL: Duration = Duration::from_secs(30);

type Reading = (StatusTarget, Result<Option<StatusValue>, String>);

#[derive(Default)]
pub(super) struct State {
    project: Option<PathBuf>,
    revision: u64,
    targets: Vec<StatusTarget>,
    readings: Vec<Reading>,
    generation: u64,
    next: Option<Instant>,
    pending: bool,
}

impl Pane {
    pub(super) fn render_plugin_status(
        &mut self,
        project: &Path,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let project = if self.focused && self.width > 320. {
            self.workspace
                .upgrade()
                .and_then(|workspace| workspace.read(cx).plugin_project_for(project))
        } else {
            None
        };
        let state = &mut self.plugin_status;
        let revision = crate::extensions::library_change();
        if state.project != project || state.revision != revision {
            let root = crate::extensions::root();
            let targets = project
                .as_deref()
                .map_or_else(Vec::new, |project| pages::status_targets(&root, project));
            if targets != state.targets {
                // Never show cached data or accept a result from the old grant/scope.
                state.generation = state.generation.wrapping_add(1);
                state.targets = targets;
                state.readings.clear();
                state.next = None;
                state.pending = false;
            }
            state.project = project;
            state.revision = revision;
        }
        if !state.targets.is_empty()
            && !state.pending
            && state.next.is_none_or(|at| at <= Instant::now())
        {
            state.pending = true;
            let generation = state.generation;
            let targets = state.targets.clone();
            let root = crate::extensions::root();
            cx.spawn(async move |pane, cx| {
                let readings = cx
                    .background_spawn(async move {
                        std::thread::scope(|scope| {
                            let jobs = targets
                                .into_iter()
                                .map(|target| {
                                    let root = &root;
                                    scope.spawn(move || {
                                        let value = target.snapshot(root);
                                        (target, value)
                                    })
                                })
                                .collect::<Vec<_>>();
                            jobs.into_iter()
                                .filter_map(|job| job.join().ok())
                                .collect::<Vec<_>>()
                        })
                    })
                    .await;
                let current = pane
                    .update(cx, |pane, cx| {
                        let state = &mut pane.plugin_status;
                        if state.generation != generation {
                            return false;
                        }
                        state.pending = false;
                        state.next = Some(Instant::now() + INTERVAL);
                        state.readings = readings;
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if current {
                    cx.background_executor().timer(INTERVAL).await;
                    let _ = pane.update(cx, |pane, cx| {
                        if pane.plugin_status.generation == generation {
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
        }
        // A revoked grant hides the item; the old reading must not linger.
        let rows = state
            .readings
            .iter()
            .filter(|(_, reading)| match reading {
                Ok(value) => value.is_some(),
                Err(error) => !error.contains("授权已撤回"),
            })
            .cloned()
            .collect::<Vec<_>>();
        if rows.is_empty() {
            return None;
        }
        let entries = rows.iter().map(Entry::new).collect::<Vec<_>>();
        let bad = entries.iter().filter(|entry| entry.bad).count();
        let pane = cx.entity().downgrade();
        let menu_entries = entries.clone();
        let menu = move |mut menu: gpui_kit::component::menu::PopupMenu, _: &mut Window, _: &mut Context<gpui_kit::component::menu::PopupMenu>| {
            for entry in &menu_entries {
                let label = entry.label.clone();
                let detail = entry.detail.clone();
                let bad = entry.bad;
                let page = entry.page.clone();
                let pane = pane.clone();
                menu = menu.item(
                    PopupMenuItem::element(move |_, _| {
                        h_flex()
                            .w(px(288.))
                            .items_start()
                            .gap(px(8.))
                            .child(
                                Icon::new(if bad { Lucide::TriangleAlert } else { Lucide::Check })
                                    .size(px(14.))
                                    .mt(px(1.))
                                    .flex_none()
                                    .text_color(color(if bad { theme::RED } else { theme::MUTED })),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().overflow_hidden().text_ellipsis().child(label.clone()))
                                    .when_some(detail.clone(), |body, detail| {
                                        body.child(
                                            div()
                                                .w_full()
                                                .mt(px(1.))
                                                .whitespace_normal()
                                                .line_clamp(3)
                                                .overflow_hidden()
                                                .line_height(px(16.))
                                                .text_color(color(theme::FAINT))
                                                .text_size(px(12.))
                                                .child(detail),
                                        )
                                    }),
                            )
                    })
                    .accessibility_label(entry.label.clone())
                    .on_click(move |_, window, cx| {
                        if bad {
                            retry(&pane, window, cx);
                        } else {
                            open(page.clone(), window, cx);
                        }
                    }),
                );
            }
            if menu_entries.iter().any(|entry| entry.bad) {
                let pane = pane.clone();
                menu = menu.separator().item(
                    PopupMenuItem::element(|_, _| {
                        h_flex()
                            .gap(px(8.))
                            .child(Icon::new(Lucide::RefreshCw).size(px(14.)).text_color(color(theme::MUTED)))
                            .child("立即重试出错的状态")
                    })
                    .accessibility_label("立即重试出错的状态")
                    .on_click(move |_, window, cx| retry(&pane, window, cx)),
                );
            }
            menu.min_w(px(220.)).max_w(px(320.))
        };
        // Session metrics have priority. A single item gets an inline label; a
        // crowded or compact pane can still reach every item via the overflow.
        if self.width > 790. && let [entry] = entries.as_slice() {
            let page = entry.page.clone();
            let tooltip = entry.detail.as_ref().map_or_else(|| entry.label.clone(), |detail| format!("{} · {detail}", entry.label));
            let tint = if entry.bad { theme::RED } else { theme::MUTED };
            let inline = button("worker-status-inline")
                .accessibility_label(entry.label.clone())
                .tooltip(tooltip)
                .text_color(color(tint))
                .child(
                    h_flex()
                        .gap(px(6.))
                        .min_w_0()
                        .child(div().size(px(6.)).flex_none().rounded_full().bg(entry.dot))
                        .child(
                            div()
                                .max_w(px(120.))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(entry.label.clone()),
                        ),
                );
            return Some(if entry.bad {
                inline.dropdown_menu_with_anchor(Anchor::BottomLeft, menu).into_any_element()
            } else {
                inline.on_click(move |_, window, cx| open(page.clone(), window, cx)).into_any_element()
            });
        }
        let summary = if bad > 0 { format!("{bad} 个插件状态出错") } else { format!("{} 个插件状态", entries.len()) };
        Some(
            button("worker-status-overflow")
                .accessibility_label(summary.clone())
                .tooltip(summary)
                .when(bad > 0, |button| button.text_color(color(theme::RED)))
                .child(
                    h_flex()
                        .gap(px(6.))
                        .child(Icon::new(Lucide::Grid2x2).size(px(12.)))
                        .when(bad == 0, |row| row.child(div().child(entries.len().to_string())))
                        .when(bad > 0, |row| {
                            row.child(
                                div()
                                    .min_w(px(14.))
                                    .h(px(14.))
                                    .px(px(4.))
                                    .rounded(px(7.))
                                    .bg(color(theme::RED))
                                    .text_color(gpui_kit::white())
                                    .text_size(px(10.))
                                    .line_height(px(14.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .flex()
                                    .justify_center()
                                    .child(bad.to_string()),
                            )
                        }),
                )
                .dropdown_menu_with_anchor(Anchor::BottomLeft, menu)
                .into_any_element(),
        )
    }
}

/// One status item as the status bar and its menu show it.
#[derive(Clone)]
struct Entry {
    page: pages::Target,
    label: String,
    detail: Option<String>,
    dot: Hsla,
    bad: bool,
}

impl Entry {
    fn new((target, reading): &Reading) -> Self {
        let title = target.item.title.clone();
        let (label, detail, dot, bad) = match reading {
            Ok(Some(value)) => (format!("{title} · {}", value.text), value.detail.clone(), status_color(value.tone), false),
            Ok(None) => (title.clone(), None, color(theme::MUTED), false),
            Err(error) => {
                let detail = if error.contains("超时") {
                    format!("{:.1} 秒内没有返回，{} 秒后自动重试", pages::STATUS_LIMIT.as_secs_f32(), INTERVAL.as_secs())
                } else {
                    format!("{error}，{} 秒后自动重试", INTERVAL.as_secs())
                };
                (format!("{title} · 出错"), Some(detail), color(theme::RED), true)
            }
        };
        Self { page: target.page.clone(), label, detail, dot, bad }
    }
}

/// Read every status again now, instead of waiting for the next interval.
fn retry(pane: &gpui_kit::WeakEntity<Pane>, window: &mut Window, cx: &mut App) {
    let Some(pane) = pane.upgrade() else { return };
    let titles = pane.read(cx).plugin_status.readings.iter()
        .filter(|(_, reading)| reading.as_ref().is_err_and(|error| !error.contains("授权已撤回")))
        .map(|(target, _)| format!("「{}」", target.item.title))
        .collect::<Vec<_>>();
    pane.update(cx, |pane, cx| {
        if !pane.plugin_status.pending {
            pane.plugin_status.next = None;
        }
        cx.notify();
    });
    if !titles.is_empty() {
        window.push_notification(format!("正在重新读取{}状态", titles.join("、")), cx);
    }
}

fn open(page: pages::Target, window: &mut Window, cx: &mut App) {
    Workspace::with_global(window, cx, move |workspace, window, cx| {
        workspace.open_worker_status_page(page, window, cx)
    });
}

fn button(id: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .h(px(22.))
        .min_w(px(0.))
        .px(px(6.))
        .rounded(px(7.))
        .text_size(px(12.))
        .text_color(color(theme::MUTED))
        .tab_stop(true)
}

fn status_color(tone: Tone) -> Hsla {
    color(match tone {
        Tone::Neutral => theme::MUTED,
        Tone::Success => theme::GREEN,
        Tone::Warning => theme::ACCENT,
        Tone::Danger => theme::RED,
    })
}
