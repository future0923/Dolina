//! Native counterpart to the approved `#m3-worker-*` prototype.

use super::*;
use gpui_kit::component::{Disableable as _, button::ButtonVariants as _, checkbox::Checkbox};
use dolina_plugin_api::Capability;
use dolina_plugin_api::ui::{Surface, View};

pub(super) const COMPOSER_NOTE: &str = "通过此入口，Dolina 只接收草稿内容，不会把你正在写的内容交给插件，也不会代发。点了入口才运行。";

pub(super) fn composer_detail(view: &View) -> &'static str {
    if view.surface == Surface::ComposerButton {
        "输入框底栏按钮，空间不够时收进「添加」菜单"
    } else {
        "「添加」菜单里的来源，选一条放进草稿"
    }
}

pub(super) fn view_icon(view: &View) -> IconName {
    match view.surface {
        Surface::ComposerButton => IconName::Camera,
        Surface::ComposerSource if view.task_source.is_some() => IconName::Target,
        Surface::ComposerSource => IconName::FolderOpen,
        _ => IconName::PanelLeft,
    }
}

pub(super) fn sidebar_scope(scope: &crate::extensions::PluginScope) -> String {
    use crate::extensions::PluginScope;
    match scope {
        PluginScope::All => "在所有项目的工作区侧栏显示入口".into(),
        PluginScope::Project { root } => format!(
            "在 {} 的工作区侧栏显示入口",
            crate::store::project_name(root)
        ),
        PluginScope::Manual => "插件仅对手动授权的对话生效，不在工作区侧栏显示".into(),
    }
}

fn sidebar_status(description: String, items: &[dolina_plugin_api::ui::StatusItem], view: &str) -> String {
    let names = items.iter().filter(|item| item.view == view).map(|item| item.title.as_str()).collect::<Vec<_>>();
    if names.is_empty() { description } else { format!("{description} · 同时允许在底栏显示：{}", names.join("、")) }
}

fn block_permissions(blocks: &[dolina_plugin_api::blocks::Block], view: &str) -> String {
    let titles = blocks.iter().filter(|block| block.view == view).map(|block| block.title.as_str()).collect::<Vec<_>>();
    if titles.is_empty() { String::new() } else {
        format!(" · 同时允许在单聊回答后显示卡片：{}（不读取对话正文）", titles.join("、"))
    }
}

pub(super) fn review(root: &Path, mut draft: catalog::PluginDraft) -> Result<FormKind> {
    catalog::prepare_worker_review(root, &mut draft)?;
    let update = draft
        .worker_review
        .as_ref()
        .map(|review| review.previous.is_some());
    let draft = Arc::new(std::sync::Mutex::new(Some(draft)));
    Ok(match update {
        Some(update) => FormKind::WorkerConfirm(draft, update),
        None => FormKind::PluginConfirm(draft),
    })
}

pub(super) fn initial_consent(kind: &FormKind) -> catalog::WorkerConsent {
    let FormKind::WorkerConfirm(draft, _) = kind else {
        return Default::default();
    };
    let observe = draft.lock().ok().is_some_and(|draft| {
        draft.as_ref().is_some_and(|draft| {
            draft
                .plugin
                .worker
                .as_ref()
                .is_some_and(|worker| !worker.manifest.contributes.hooks.is_empty())
                && draft
                    .worker_review
                    .as_ref()
                    .and_then(|r| r.previous.as_ref())
                    .and_then(|p| p.worker.as_ref())
                    .is_some_and(|r| r.observe)
        })
    });
    catalog::WorkerConsent {
        observe,
        ..Default::default()
    }
}

fn preview(kind: &FormKind) -> Option<(crate::plugins::worker::Review, catalog::WorkerReview, bool)> {
    let FormKind::WorkerConfirm(draft, _) = kind else {
        return None;
    };
    let draft = draft.lock().ok()?;
    let draft = draft.as_ref()?;
    Some((draft.plugin.worker.clone()?, draft.worker_review.clone()?, draft.desktop.is_some()))
}

fn permission(cap: Capability) -> (IconName, &'static str, &'static str) {
    match cap {
        Capability::Storage => (
            IconName::Folder,
            "读写自己的插件数据",
            "保存插件自己的数据，不通过宿主读取其他插件的数据。",
        ),
        Capability::Settings => (
            IconName::Settings,
            "读取自己的插件设置",
            "读取自己的设置，不通过宿主读取其他插件的设置。",
        ),
        Capability::Notifications => (
            IconName::MessageSquare,
            "显示通知",
            "在应用里显示通知，不会发送消息给 Agent。",
        ),
        Capability::Network => (
            IconName::Globe,
            "访问网络",
            "可以连接任何网址。系统沙箱不能按网址放行，所以是整体允许。",
        ),
        Capability::Process => (
            IconName::SquareTerminal,
            "运行本机程序",
            "可以调用系统自带的程序。程序同样在沙箱里运行。",
        ),
        Capability::ChangesRead => (
            IconName::GitBranch,
            "读取要提交的改动",
            "生成提交说明或审查时，读取暂存区的文件列表和差异。",
        ),
        Capability::AutomationRead => (
            IconName::Clock,
            "读取自动化结果",
            "计划跑完后，读取计划名、成功或失败和 Agent 的最后一条回复。",
        ),
    }
}

#[derive(Clone, Copy)]
enum Choice {
    Desktop,
    Capability(Capability),
    Hook,
}

impl Form {
    pub(super) fn confirm_worker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let FormKind::WorkerConfirm(draft, update) = self.kind.clone() else {
            return;
        };
        let Some((_, review, desktop)) = preview(&self.kind) else {
            return;
        };
        if self.worker_consent.checked != review.required || (desktop && !self.worker_consent.desktop) {
            return;
        }
        let consent = self.worker_consent.clone();
        self.run(window, cx, move || {
            let mut slot = draft.lock().map_err(err)?;
            let draft = slot.take().ok_or("安装清单已用过，请重新预览")?;
            drop(slot);
            let name = draft.plugin.name.clone();
            catalog::install_reviewed_worker(&root(), draft, consent)?;
            Ok(Outcome::WorkerSaved(name, update, desktop))
        });
    }

    fn choose_worker(&mut self, choice: Choice, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        match choice {
            Choice::Desktop => self.worker_consent.desktop = !self.worker_consent.desktop,
            Choice::Capability(cap) => {
                if !self.worker_consent.checked.remove(&cap) {
                    self.worker_consent.checked.insert(cap);
                }
            }
            Choice::Hook => self.worker_consent.observe = !self.worker_consent.observe,
        }
        cx.notify();
    }

    fn worker_choice(
        &self,
        id: &'static str,
        label: &'static str,
        choice: Choice,
        checked: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The square is the actual keyboard/accessibility target; no operation
        // or approval receives initial focus.
        h_flex()
            .id(id)
            .test_support()
            .flex_none()
            .child(
                Checkbox::new(format!("worker-checkbox-{id}"))
                    .accessibility_label(format!("允许{label}"))
                    .checked(checked)
                    .disabled(self.busy)
                    .flex_none()
                    .on_change(cx.listener(move |this, _, _, cx| this.choose_worker(choice, cx))),
            )
            .into_any_element()
    }

    pub(super) fn render_worker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let FormKind::WorkerConfirm(_, update) = &self.kind else {
            unreachable!();
        };
        let update = *update;
        let possible = preview(&self.kind);
        let allowed = !self.busy
            && possible
                .as_ref()
                .is_some_and(|(_, review, desktop)| review.required == self.worker_consent.checked
                    && (!desktop || self.worker_consent.desktop));
        let mut body = v_flex()
            .id("worker-review-body")
            .test_support()
            .overflow_y_scroll()
            .px(px(18.))
            .pb(px(14.))
            .gap(px(12.))
            .max_h((window.viewport_size().height - px(132.)).max(px(90.)));
        if let Some((worker, review, desktop)) = possible {
            let previous = review.previous.as_ref();
            let sidebar = !worker.manifest.contributes.views.is_empty()
                || previous
                    .and_then(|plugin| plugin.worker.as_ref())
                    .is_some_and(|old| !old.manifest.contributes.views.is_empty());
            let source = if let FormKind::WorkerConfirm(draft, _) = &self.kind
                && let Ok(locked) = draft.lock()
                && let Some(super::super::PluginSource::Market { market, .. }) =
                    locked.as_ref().and_then(|d| d.plugin.source.as_ref()) {
                market.name.clone()
            } else if desktop { "本地原生插件".into() } else { "本地文件夹".into() };
            let version = previous.map_or_else(
                || format!("{} · {source}", worker.manifest.version),
                |old| {
                    format!(
                        "{} → {} · {source}",
                        old.version, worker.manifest.version
                    )
                },
            );
            let card = list([row(
                Some(IconName::Grid2x2),
                worker.manifest.name.clone(),
                version,
                vec!["本地代码插件".into()],
                vec![],
            )]);
            let warning = if crate::plugins::sandbox::supported() && !sidebar && !desktop {
                h_flex().id("worker-sandbox-note").test_support().items_start().gap(px(8.)).mx(px(4.))
                    .text_size(px(12.5)).line_height(relative(1.6)).text_color(color(theme::MUTED))
                    .child(Icon::new(IconName::Shield).size(px(14.)).mt(px(3.)).flex_none().text_color(color(theme::FAINT)))
                    .child(div().flex_1().min_w_0().child("插件在系统沙箱里运行：只能读写自己的数据和临时文件，读不到你的其他文件；联网和运行本机程序需要下方权限。"))
            } else { h_flex().id("worker-trust-warning").test_support().items_start().gap(px(8.))
                .p(px(10.)).rounded(px(10.)).border_1().border_color(theme::alpha(theme::ACCENT_TEXT, 0.29))
                .bg(theme::alpha(theme::ACCENT, 0.08))
                .child(Icon::new(IconName::TriangleAlert).size(px(14.)).text_color(color(theme::ACCENT_TEXT)))
                .child(paragraph(if desktop {
                    super::DESKTOP_WARNING
                } else if sidebar && crate::plugins::sandbox::supported() {
                    "插件在系统沙箱里运行，读不到你的其他文件。入口权限只决定它能否在 Dolina 侧栏显示页面。"
                } else if sidebar {
                    "插件代码在这台电脑上运行，不受系统沙箱限制。入口权限只决定它能否在 Dolina 侧栏显示页面；只安装你信任的来源。"
                } else {
                    "插件代码在你的电脑上运行，不受系统沙箱限制。下方权限只管它能调用哪些 Dolina 接口。只安装你信任的来源。"
                }).flex_1().min_w_0()) };
            let field = |title: &'static str, content: Div| {
                v_flex().gap(px(5.)).child(paragraph(title)).child(content)
            };
            body = body
                .child(field(
                    if update {
                        "当前版本 → 新版本"
                    } else {
                        "插件与来源"
                    },
                    card,
                ))
                .child(warning);

            let mut permissions = Vec::new();
            if desktop {
                let label = "运行原生扩展";
                let checkbox = self.worker_choice("desktop", label, Choice::Desktop, self.worker_consent.desktop, cx);
                permissions.push(row(Some(IconName::Shield), label, "在应用进程内运行，拥有 Dolina 的权限。",
                    vec![], vec![checkbox]));
            }
            for cap in Capability::ALL {
                if !worker.manifest.capabilities.contains(&cap) {
                    continue;
                }
                let (icon, label, description) = permission(cap);
                let required = review.required.contains(&cap);
                let controls = if required {
                    vec![self.worker_choice(
                        cap.name(),
                        label,
                        Choice::Capability(cap),
                        self.worker_consent.checked.contains(&cap),
                        cx,
                    )]
                } else {
                    vec![badge("未变化").into_any_element()]
                };
                let tags = if required && update {
                    vec!["新增".into()]
                } else {
                    vec![]
                };
                permissions.push(row(Some(icon), label, description, tags, controls));
            }
            if let Some(old) = previous.and_then(|plugin| plugin.worker.as_ref()) {
                for cap in old
                    .manifest
                    .capabilities
                    .difference(&worker.manifest.capabilities)
                {
                    let (icon, label, _) = permission(*cap);
                    permissions.push(row(
                        Some(icon),
                        label,
                        "更新后不再授予此权限。",
                        vec!["已移除".into()],
                        vec![],
                    ));
                }
            }
            if !permissions.is_empty() {
                body = body.child(field(
                    if update {
                        "只需重新确认变化的权限"
                    } else {
                        "逐项确认宿主权限"
                    },
                    list(permissions),
                ));
            }
            if !worker.manifest.contributes.hooks.is_empty() {
                let tag = if self.worker_consent.observe {
                    "已开启"
                } else {
                    "默认关闭"
                };
                let checkbox = self.worker_choice(
                    "worker-hook",
                    "读取即将发送的消息",
                    Choice::Hook,
                    self.worker_consent.observe,
                    cx,
                );
                body = body.child(field(
                    "对话钩子 · 可单独关闭",
                    list([row(
                        Some(IconName::Zap),
                        "读取即将发送的消息",
                        "开启后，发送前会把当条消息交给插件。它不能改写或拦截消息。",
                        vec![tag.into()],
                        vec![checkbox],
                    )]),
                ));
            }
            if sidebar {
                let old = previous.and_then(|old| old.worker.as_ref());
                let description = if let Some(old) = previous {
                    sidebar_scope(&old.scope)
                } else if let FormKind::WorkerConfirm(draft, _) = &self.kind {
                    draft
                        .lock()
                        .ok()
                        .and_then(|draft| {
                            draft
                                .as_ref()
                                .map(|draft| sidebar_scope(&draft.plugin.scope))
                        })
                        .unwrap_or_else(|| sidebar_scope(&Default::default()))
                } else {
                    sidebar_scope(&Default::default())
                };
                let mut pages = Vec::new();
                let mut composer = Vec::new();
                for view in &worker.manifest.contributes.views {
                    let input = view.surface.composer();
                    let status = &worker.manifest.contributes.status_bar_items;
                    let blocks = &worker.manifest.contributes.message_blocks;
                    let change = catalog::view_change_label(old, view, status, blocks);
                    let stable = update && change.is_none();
                    let granted =
                        old.is_some_and(|old| old.approved_views.get(&view.id) == Some(view));
                    let controls = if stable {
                        vec![badge(if granted { "已允许" } else { "未允许" }).into_any_element()]
                    } else {
                        let key = view.id.clone();
                        let checked = self.worker_consent.sidebar.contains(&key);
                        vec![
                            h_flex()
                                .id(format!("worker-page-check-{key}"))
                                .test_support()
                                .child(
                                    Checkbox::new(format!("worker-checkbox-view-{key}"))
                                        .accessibility_label(format!("允许{}显示{}", if input { "输入框" } else { "侧栏" }, view.title))
                                        .checked(checked)
                                        .disabled(self.busy)
                                        .on_change(cx.listener(move |form, next: &bool, _, cx| {
                                            if form.busy {
                                                return;
                                            }
                                            if *next {
                                                form.worker_consent.sidebar.insert(key.clone());
                                            } else {
                                                form.worker_consent.sidebar.remove(&key);
                                            }
                                            cx.notify();
                                        })),
                                )
                                .into_any_element(),
                        ]
                    };
                    let tags = change
                        .filter(|_| update)
                        .into_iter()
                        .map(str::to_owned)
                        .chain((view.surface == dolina_plugin_api::ui::Surface::TaskSource).then_some(
                            if crate::task_sources::shared(view) { "任务来源 · 只读" } else { "任务来源 · 写回需逐次确认" }.into()))
                        .collect();
                    let section = if input { &mut composer } else { &mut pages };
                    section.push(row(
                        Some(view_icon(view)),
                        view.title.clone(),
                        sidebar_status(if stable {
                            "保留当前设置".into()
                        } else if input {
                            composer_detail(view).into()
                        } else {
                            description.clone()
                        }, status, &view.id) + &block_permissions(blocks, &view.id),
                        tags,
                        controls,
                    ));
                }
                if let Some(old) = old {
                    for view in &old.manifest.contributes.views {
                        if !worker
                            .manifest
                            .contributes
                            .views
                            .iter()
                            .any(|next| next.id == view.id)
                        {
                            let section = if view.surface.composer() { &mut composer } else { &mut pages };
                            section.push(row(
                                Some(view_icon(view)),
                                view.title.clone(),
                                "更新后移除此入口。",
                                vec!["已移除".into()],
                                vec![],
                            ));
                        }
                    }
                }
                if !pages.is_empty() {
                    body = body.child(field("侧栏页面 · 可选", list(pages)))
                        .child(paragraph("不勾选也能继续，之后可以在插件卡片的「页面权限」里修改。"));
                }
                if !composer.is_empty() {
                    body = body.child(field("输入框入口 · 可选", list(composer)))
                        .child(paragraph(format!("{COMPOSER_NOTE} 不勾选也能继续，之后可在「输入框入口」里修改。")));
                }
            }
        }
        let title = if update
            && preview(&self.kind)
                .is_some_and(|(worker, _, _)| !worker.manifest.contributes.views.is_empty())
        {
            "更新插件前，核对新增入口"
        } else {
            self.kind.title()
        };
        v_flex()
            .id("worker-permission-dialog")
            .test_support()
            .track_focus(&self.focus)
            .child(
                h_flex()
                    .px(px(18.))
                    .pt(px(18.))
                    .pb(px(12.))
                    .gap(px(8.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(Icon::new(IconName::Shield).size(px(16.)))
                    .child(title),
            )
            .child(body)
            .when_some(self.error.clone(), |view, error| {
                view.child(paragraph(error).px(px(18.)).text_color(color(theme::RED)))
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap(px(8.))
                    .border_t_1()
                    .border_color(color(theme::LINE_SOFT))
                    .px(px(18.))
                    .pt(px(14.))
                    .pb(px(16.))
                    .child(
                        h_flex().id("worker-review-cancel").test_support().child(
                            Button::new("worker-cancel")
                                .outline()
                                .h(px(28.))
                                .label(if update { "保留旧版" } else { "取消" })
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        ),
                    )
                    .child(
                        h_flex().id("worker-review-confirm").test_support().child(
                            Button::new("worker-confirm")
                                .primary()
                                .h(px(28.))
                                .disabled(!allowed)
                                .label(if self.busy {
                                    "正在处理…"
                                } else {
                                    self.kind.submit_label().unwrap()
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.confirm_worker(window, cx)
                                })),
                        ),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn render_worker_sidebar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let FormKind::WorkerSidebar(plugin, view) = &self.kind else {
            unreachable!();
        };
        let composer = view.surface.composer();
        v_flex()
            .id("worker-page-enable-dialog")
            .test_support()
            .track_focus(&self.focus)
            .child(
                h_flex()
                    .px(px(18.))
                    .pt(px(18.))
                    .pb(px(12.))
                    .gap(px(8.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(Icon::new(IconName::Shield).size(px(16.)))
                    .child(if composer { "显示插件输入框入口？" } else { "显示插件页面入口？" }),
            )
            .child(
                v_flex()
                    .id("worker-page-enable-body")
                    .overflow_y_scroll()
                    .px(px(18.))
                    .pb(px(14.))
                    .gap(px(8.))
                    .max_h((window.viewport_size().height - px(132.)).max(px(90.)))
                    .child(paragraph("插件与来源"))
                    .child(list([row(
                        Some(IconName::Grid2x2),
                        plugin.name.clone(),
                        format!("{} · {}", plugin.version, if plugin.desktop.is_some() { "本地原生插件" } else { "本地文件夹" }),
                        vec!["本地代码插件".into()],
                        vec![],
                    )]))
                    .child(paragraph(if composer { "输入框入口" } else { "侧栏页面" }))
                    .child(list([row(
                        Some(view_icon(view)),
                        view.title.clone(),
                        if composer { composer_detail(view).into() } else {
                            sidebar_status(sidebar_scope(&plugin.scope), plugin.worker.as_ref().map_or(&[], |worker| worker.manifest.contributes.status_bar_items.as_slice()), &view.id)
                            + &block_permissions(plugin.worker.as_ref().map_or(&[], |worker| worker.manifest.contributes.message_blocks.as_slice()), &view.id)
                        },
                        vec![],
                        vec![],
                    )]))
                    .child(paragraph("只开启这一个入口，不改变插件的其他权限。"))
                    .when(composer, |body| body.child(paragraph(COMPOSER_NOTE)))
                    .when_some(self.error.clone(), |body, error| {
                        body.child(paragraph(error).text_color(color(theme::RED)))
                    }),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap(px(8.))
                    .border_t_1()
                    .border_color(color(theme::LINE_SOFT))
                    .px(px(18.))
                    .pt(px(14.))
                    .pb(px(16.))
                    .child(
                        Button::new("worker-page-enable-cancel")
                            .outline()
                            .h(px(28.))
                            .label("取消")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("worker-page-enable-confirm")
                            .primary()
                            .h(px(28.))
                            .label("允许显示")
                            .disabled(self.busy)
                            .on_click(cx.listener(|form, _, window, cx| form.go(window, cx))),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(all(test, feature = "ui-test"))]
mod tests {

    #[gpui_kit::test]
    #[ignore = "requires real Node and a fresh isolated DOLINA_DATA_DIR"]
    fn real_worker_native_installed_sidebar_permissions(cx: &mut TestAppContext) {
        let data = root().canonicalize().expect("isolated data directory");
        assert!(
            data.starts_with(std::env::temp_dir().canonicalize().unwrap())
                || data.starts_with("/private/tmp")
        );
        assert!(Library::load(&data).unwrap().plugins.is_empty());
        let source = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let project_path = project.path().canonicalize().unwrap();
        let sample =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/project-board");
        catalog::copy_tree(&sample, source.path()).unwrap();
        let manifest = source.path().join("dolina-plugin.json");
        let mut revised: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
        let pages = revised["contributes"]["views"].as_array().unwrap().clone();
        revised["contributes"]["views"] = serde_json::json!([pages[0].clone()]);
        std::fs::write(&manifest, revised.to_string()).unwrap();
        let make_review = || {
            review(
                &data,
                catalog::plugin_source(source.path().to_str().unwrap()).unwrap(),
            )
            .unwrap()
        };
        let (handle, workspace) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply_test(cx);
            cx.bind_keys(crate::workspace::key_bindings());
            cx.set_global(crate::host::AgentHost::fixture());
            gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    Workspace::new_for_test(window, cx, project_path.clone())
                })
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(gpui_kit::size(px(1440.), px(900.)));
        let wait = |visual: &mut VisualTestContext, finished: &dyn Fn() -> bool| {
            for _ in 0..180 {
                visual.run_until_parked();
                if finished() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("review operation did not finish");
        };
        let installed = || Library::load(&data).unwrap().plugins.into_iter().next();
        let count = || installed().map_or(0, |plugin| plugin.worker.unwrap().approved_views.len());
        visual.update(|window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.show_settings(SettingsTab::Plugins, window, cx)
            });
            open(make_review(), window, cx);
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.find("worker-page-check-board").visible());
            window.press("enter", cx);
            assert!(window.has_active_dialog(cx));
            assert!(installed().is_none());
            window.click("worker-review-confirm", cx);
        });
        wait(&mut visual, &|| installed().is_some());
        visual.run_until_parked();
        visual.update(|window, cx| {
            assert_eq!(count(), 0);
            assert!(
                crate::plugins::worker::pages::available(&data, Some(&project_path)).is_empty()
            );
            window.render_frame(cx);
            window.click("plugin-page-settings-example.project-board", cx);
            window.render_frame(cx);
            window.click("plugin-page-toggle-example.project-board-board", cx);
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.find("worker-page-enable-dialog").visible());
            window.press("enter", cx);
            assert_eq!(count(), 0);
            window.click("worker-page-enable-confirm", cx);
        });
        wait(&mut visual, &|| count() == 1);
        revised["version"] = serde_json::json!("0.2.0");
        revised["contributes"]["views"] = serde_json::json!([pages[0].clone(), pages[2].clone()]);
        std::fs::write(&manifest, revised.to_string()).unwrap();
        visual.run_until_parked();
        visual.update(|window, cx| open(make_review(), window, cx));
        visual.run_until_parked();
        visual.simulate_resize(gpui_kit::size(px(720.), px(560.)));
        visual.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.find("worker-review-confirm").visible());
            assert!(window.find("worker-page-check-build").visible());
            assert!(window.try_find("worker-page-check-board").is_none());
            window.click("worker-review-cancel", cx);
            assert_eq!(installed().unwrap().version, "0.1.0");
            open(make_review(), window, cx);
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.render_frame(cx);
            window.click("worker-page-check-build", cx);
            window.click("worker-review-confirm", cx);
        });
        wait(&mut visual, &|| {
            installed().is_some_and(|plugin| plugin.version == "0.2.0")
        });
        assert_eq!(count(), 2);
        visual.simulate_resize(gpui_kit::size(px(1440.), px(900.)));
        visual.run_until_parked();
        visual.update(|window, cx| {
            workspace.update(cx, |workspace, cx| workspace.close_settings(window, cx));
            window.render_frame(cx);
            assert!(
                window
                    .find("plugin-sidebar:example.project-board:build")
                    .visible()
            );
            window.click("plugin-sidebar:example.project-board:build", cx);
        });
        let mut ready = false;
        for _ in 0..180 {
            visual.run_until_parked();
            ready = visual.update(|window, cx| {
                window.render_frame(cx);
                window.try_find("plugin-page-action-refresh").is_some()
            });
            if ready {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(ready, "installed Worker page renders in workspace");
        visual.update(|window, cx| {
            window.click("plugin-page-permissions", cx);
            window.render_frame(cx);
            window.click("plugin-page-toggle-example.project-board-build", cx);
            workspace.update(cx, |workspace, cx| workspace.close_settings(window, cx));
            window.render_frame(cx);
            assert!(window.find("plugin-page-manage").visible());
            assert!(window.try_find("plugin-page-action-refresh").is_none());
            assert!(
                window
                    .try_find("plugin-sidebar:example.project-board:build")
                    .is_none()
            );
            assert!(
                window
                    .find("plugin-sidebar:example.project-board:board")
                    .visible()
            );
        });
        let final_plugin = installed().unwrap();
        catalog::uninstall_plugin(&data, &final_plugin).unwrap();
        assert!(installed().is_none());
    }
    use super::*;
    use gpui_kit::{TestAppContext, VisualTestContext, test::TestWindowExt as _};

    struct Blank;
    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    #[gpui_kit::test]
    fn worker_permission_dialog_fits_and_does_not_confirm_by_default(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/trusted-worker");
        let kind = review(
            data.path(),
            catalog::plugin_source(source.to_str().unwrap()).unwrap(),
        )
        .unwrap();
        let (handle, _) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply_test(cx);
            gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
                window.defer(cx, move |window, cx| open(kind, window, cx));
                cx.new(|_| Blank)
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        for (width, height) in [(1440., 900.), (760., 620.), (720., 500.)] {
            visual.simulate_resize(gpui_kit::size(px(width), px(height)));
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.render_frame(cx);
                for id in [
                    "worker-permission-dialog",
                    "worker-review-body",
                    "worker-review-confirm",
                    "worker-review-cancel",
                ] {
                    let bounds = window.find(id).bounds();
                    assert!(
                        bounds.origin.x >= px(0.) && bounds.origin.y >= px(0.),
                        "{id} begins inside the window"
                    );
                    assert!(
                        bounds.origin.x + bounds.size.width <= px(width),
                        "{id} fits at width {width}"
                    );
                    assert!(
                        bounds.origin.y + bounds.size.height <= px(height),
                        "{id} fits at height {height}"
                    );
                }
                window.press("enter", cx);
                window.click("worker-review-confirm", cx);
            });
            visual.run_until_parked();
            visual.update(|window, cx| assert!(window.has_active_dialog(cx)));
        }
        visual.update(|window, cx| {
            window.press("escape", cx);
            assert!(!window.has_active_dialog(cx));
        });
    }
}
