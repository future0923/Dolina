use super::*;
use gpui_kit::TestSupportExt as _;

const FILTER_MENU_CONTEXT: &str = "PeregrineSessionFilter";
actions!(peregrine, [FilterPrevious, FilterNext, FilterConfirm]);

pub(super) fn key_bindings() -> [KeyBinding; 6] {
    let context = Some(FILTER_MENU_CONTEXT);
    [
        KeyBinding::new("up", FilterPrevious, context),
        KeyBinding::new("shift-tab", FilterPrevious, context),
        KeyBinding::new("down", FilterNext, context),
        KeyBinding::new("tab", FilterNext, context),
        KeyBinding::new("enter", FilterConfirm, context),
        KeyBinding::new("space", FilterConfirm, context),
    ]
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Scope {
    #[default]
    All,
    Running,
    Unread,
    Automation,
}

impl Scope {
    fn label(self) -> &'static str {
        match self { Self::All => "全部状态", Self::Running => "正在运行", Self::Unread => "未读", Self::Automation => "自动化" }
    }
}

#[derive(Default)]
pub(super) struct SessionFilter {
    status: Scope,
    project: Option<PathBuf>,
}

impl SessionFilter {
    pub(super) fn active(&self) -> bool { self.status != Scope::All || self.project.is_some() }

    pub(super) fn project_matches(&self, project: &Path) -> bool {
        self.project.as_deref().is_none_or(|selected| selected == project)
    }

    pub(super) fn accepts_saved(&self, summary: &SessionSummary) -> bool {
        self.status == Scope::All || self.status == Scope::Automation && summary.record.as_ref().is_some_and(|record| record.automation.is_some())
    }

    pub(super) fn accepts_live(&self, session: &Session) -> bool {
        match self.status { Scope::All => true, Scope::Running => session.is_running(), Scope::Unread => session.unread,
            Scope::Automation => session.automation_id().is_some() }
    }
}

impl Workspace {
    pub(super) fn session_filter_button(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let owner = cx.entity().downgrade();
        let focus = window.use_keyed_state("session-filter-focus", cx, |_, cx| cx.focus_handle()).read(cx).clone();
        let trigger_focus = window.use_keyed_state("session-filter-trigger", cx, |_, cx| cx.focus_handle().tab_index(0)).read(cx).clone();
        let button_focus = trigger_focus.clone();
        Popover::new("session-filter")
            .offset(px(6.))
            .appearance(false)
            .track_focus(&focus)
            .trigger(Trigger::new(move |open| {
                icon_button("sidebar-filter", Lucide::ListFilter, 28.)
                    .test_support().track_focus(&button_focus).role(Role::Button).aria_label("筛选对话").aria_expanded(open)
                    .when(open, |button| button.bg(color(theme::RAISED_2)).text_color(color(theme::TEXT)))
                    .focus_visible(|style| style.border_1().border_color(color(theme::ACCENT)))
                    .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("筛选对话").build(window, cx))
                    .into_any_element()
            }))
            .content(move |_, window, cx| render_session_filter(&owner, &focus, &trigger_focus, window, cx))
    }

    pub(super) fn session_filter_summary(&self, cx: &Context<Self>) -> AnyElement {
        let project = self.session_filter.project.as_deref()
            .map(|path| self.project_title(path)).unwrap_or_else(|| "所有项目".into());
        h_flex().pl(px(10.)).pr(px(6.)).min_w_0().gap(px(4.)).text_color(color(theme::ACCENT_TEXT))
            .child(div().flex_1().min_w_0().truncate().text_size(px(12.))
                .child(format!("{project} · {}", self.session_filter.status.label())))
            .child(icon_button("clear-session-filter", Lucide::X, 24.).role(Role::Button).tab_index(0)
                .aria_label("清除筛选").on_click(cx.listener(|this, _, _, cx| {
                    this.session_filter = SessionFilter::default();
                    cx.notify();
                })))
            .into_any_element()
    }
}

#[derive(Clone)]
enum FilterChoice {
    Status(Scope),
    Project(Option<PathBuf>),
}

fn render_session_filter(
    owner: &WeakEntity<Workspace>, focus: &FocusHandle, trigger: &FocusHandle, window: &mut Window,
    cx: &mut Context<PopoverState>,
) -> AnyElement {
    let Some(owner) = owner.upgrade() else { return div().into_any_element(); };
    let workspace = owner.read(cx);
    let scopes = [Scope::All, Scope::Running, Scope::Unread, Scope::Automation];
    let status_count = scopes.len();
    let options = Rc::new(scopes.into_iter()
        .map(|scope| (FilterChoice::Status(scope), scope.label().to_owned(), workspace.session_filter.status == scope))
        .chain(std::iter::once((FilterChoice::Project(None), "所有项目".to_owned(), workspace.session_filter.project.is_none())))
        .chain(workspace.projects.iter().map(|project| (
            FilterChoice::Project(Some(project.cwd.clone())), project.name(),
            workspace.session_filter.project.as_ref() == Some(&project.cwd),
        ))).collect::<Vec<_>>());
    let focus_rows = Rc::new((0..options.len()).map(|index| {
        window.use_keyed_state(("session-filter-row-focus", index), cx, |_, cx| cx.focus_handle()).read(cx).clone()
    }).collect::<Vec<_>>());
    let scroll = window.use_keyed_state("session-filter-scroll", cx, |_, _| ScrollHandle::new()).read(cx).clone();
    let popover = cx.entity();
    let trigger = trigger.clone();
    let select = Rc::new(move |choice: &FilterChoice, window: &mut Window, cx: &mut App| {
        popover.update(cx, |state, cx| state.dismiss(window, cx));
        owner.update(cx, |workspace, cx| {
            match choice {
                FilterChoice::Status(scope) => workspace.session_filter.status = *scope,
                FilterChoice::Project(path) => {
                    if let Some(path) = path { workspace.collapsed_projects.remove(path); }
                    workspace.session_filter.project = path.clone();
                }
            }
            cx.notify();
        });
        trigger.focus(window, cx);
    });
    let step = |step: isize| {
        let (rows, scroll) = (focus_rows.clone(), scroll.clone());
        move |window: &mut Window, cx: &mut App| {
            let next = rows.iter().position(|row| row.is_focused(window)).map_or_else(
                || if step > 0 { 0 } else { rows.len() - 1 },
                |index| (index as isize + step).rem_euclid(rows.len() as isize) as usize,
            );
            rows[next].focus(window, cx);
            let child = next + if next < status_count { 1 } else { 3 };
            if let Some(bounds) = scroll.bounds_for_item(child) {
                if bounds.top() < scroll.bounds().top() || bounds.bottom() > scroll.bounds().bottom() {
                    scroll.scroll_to_item(child);
                }
            }
            cx.stop_propagation();
        }
    };
    let (previous, next) = (step(-1), step(1));
    let header = |label| div().px(px(10.)).pt(px(8.)).pb(px(4.)).text_size(px(11.5)).line_height(px(16.))
        .text_color(color(theme::FAINT)).child(label);
    let mut list = v_flex().id("session-filter-rows").max_h((window.viewport_size().height - px(104.)).max(px(96.)))
        .overflow_y_scroll().track_scroll(&scroll).child(header("状态"));
    for (index, (choice, label, checked)) in options.iter().enumerate() {
        if index == status_count {
            list = list.child(div().mx(px(4.)).my(px(6.)).h(px(1.)).flex_none().bg(color(theme::MENU_RULE)))
                .child(header("项目"));
        }
        let (choice, select) = (choice.clone(), select.clone());
        list = list.child(h_flex().id(("session-filter-item", index)).test_support()
            .role(Role::MenuItem).aria_label(label.clone()).aria_toggled(if *checked {
                gpui_kit::accesskit::Toggled::True
            } else {
                gpui_kit::accesskit::Toggled::False
            }).track_focus(&focus_rows[index])
            .h(px(33.)).flex_none().px(px(10.)).gap(px(10.)).rounded(px(8.))
            .text_size(px(13.5)).text_color(color(theme::TEXT_2)).cursor_pointer()
            .hover(|row| row.bg(color(theme::MENU_HOVER)).text_color(color(theme::TEXT)))
            .focus(|row| row.bg(color(theme::MENU_HOVER)).text_color(color(theme::TEXT)))
            .child(div().flex_1().min_w_0().truncate().child(label.clone()))
            .when(*checked, |row| row.child(Icon::new(Lucide::Check).size(px(14.)).text_color(color(theme::ACCENT))))
            .on_click(move |_, window, cx| select(&choice, window, cx)));
    }
    v_flex().id("session-filter-menu").test_support().role(Role::Menu).aria_label("筛选对话")
        .key_context(FILTER_MENU_CONTEXT).track_focus(focus)
        .on_action(move |_: &FilterPrevious, window, cx| previous(window, cx))
        .on_action(move |_: &FilterNext, window, cx| next(window, cx))
        .on_action(move |_: &FilterConfirm, window, cx| {
            if let Some(index) = focus_rows.iter().position(|row| row.is_focused(window)) {
                select(&options[index].0, window, cx);
            }
            cx.stop_propagation();
        })
        .w(px(220.)).p(px(6.)).rounded(px(12.)).bg(color(theme::MENU)).border_1().border_color(color(theme::MENU_BORDER))
        .shadow(vec![BoxShadow { color: theme::shadow(0.45, 0.12), offset: point(px(0.), px(18.)),
            blur_radius: px(40.), spread_radius: px(0.), inset: false }])
        .child(list)
        .with_animation("session-filter-in", Animation::new(Duration::from_millis(160)).with_easing(|t| 1. - (1. - t).powi(4)), |menu, t| {
            menu.relative().top(px(-4. * (1. - t))).opacity(t)
        }).into_any_element()
}
