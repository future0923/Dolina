//! The local developer console is deliberately independent of the extension
//! catalog and of the application session/agent runtime.

use std::collections::BTreeSet;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use gpui_kit::Subscription;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, button::ButtonVariants as _, checkbox::Checkbox,
};
use peregrine_plugin_api::{Capability, Command, WorkerManifest};

use super::*;
use crate::model_settings::{self as cards, State as Pill};
use crate::plugins::worker::development::{Consent, DeveloperSession, Review, Revision, Task};

const POLL: Duration = Duration::from_millis(350);
const WAKE: Duration = Duration::from_millis(30);

enum Event {
    StartFailed(String),
    Revision(Revision),
    Result(Result<String>),
}

struct Driver {
    input: mpsc::SyncSender<Task>,
    stopping: Arc<AtomicBool>,
    done: async_channel::Receiver<()>,
}

impl Drop for Driver {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
    }
}

impl Driver {
    fn start(
        review: Review,
        consent: Consent,
        after: Option<async_channel::Receiver<()>>,
    ) -> Result<(Self, async_channel::Receiver<Event>)> {
        let stopping = Arc::new(AtomicBool::new(false));
        let (input, inbox) = mpsc::sync_channel(1);
        let (output, events) = async_channel::bounded(16);
        let (done_tx, done) = async_channel::bounded(1);
        let canceled = stopping.clone();
        thread::Builder::new()
            .name("desktop plugin development".into())
            .spawn(move || {
                if let Some(after) = after {
                    let _ = after.recv_blocking();
                }
                if !canceled.load(Ordering::Acquire) {
                    drive(review, consent, inbox, &output, &canceled);
                }
                let _ = done_tx.try_send(());
            })
            .map_err(err)?;
        Ok((
            Self {
                input,
                stopping,
                done,
            },
            events,
        ))
    }

    fn stop(self) -> async_channel::Receiver<()> {
        let done = self.done.clone();
        drop(self);
        done
    }
}

fn drive(
    review: Review,
    consent: Consent,
    inbox: mpsc::Receiver<Task>,
    output: &async_channel::Sender<Event>,
    canceled: &AtomicBool,
) {
    let mut session = match DeveloperSession::start(review, consent) {
        Ok(session) => session,
        Err(error) => {
            let _ = output.try_send(Event::StartFailed(error));
            return;
        }
    };
    let mut next = Instant::now();
    while !canceled.load(Ordering::Acquire) && !output.is_closed() {
        if Instant::now() >= next {
            if let Some(revision) = session.poll()
                && output.try_send(Event::Revision(revision)).is_err()
            {
                return;
            }
            next = Instant::now() + POLL;
        }
        if let Some(result) = session.take_result()
            && output
                .try_send(Event::Result(result.map(format_result)))
                .is_err()
        {
            return;
        }
        match inbox.recv_timeout(WAKE) {
            Ok(_) if canceled.load(Ordering::Acquire) => return,
            Ok(task) => {
                if let Err(error) = session.invoke(&task)
                    && output.try_send(Event::Result(Err(error))).is_err()
                {
                    return;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

fn format_result(value: serde_json::Value) -> String {
    let mut text = String::new();
    if let Some(result) = value.get("result").filter(|result| !result.is_null()) {
        text = serde_json::to_string_pretty(result).unwrap_or_else(|_| "无法显示结果".into());
    }
    if let Some(notices) = value["notices"].as_array() {
        for notice in notices.iter().filter_map(serde_json::Value::as_str) {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str("通知：");
            text.push_str(notice);
        }
    }
    if text.is_empty() {
        return "运行完成，没有返回值。".into();
    }
    if let Some((end, _)) = text.char_indices().nth(8192) {
        text.truncate(end);
        text.push_str("\n…（省略其余输出）");
    }
    text
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Phase {
    Source,
    Review { recheck: bool },
    Console,
}

#[derive(Clone, PartialEq, Eq)]
enum Selected {
    Command(String),
    Hook,
}

enum Status {
    Waiting,
    Ready,
    Blocked(String),
    Invalid(String),
}

struct View {
    phase: Phase,
    review: Option<Review>,
    approved: Option<Review>,
    checked: BTreeSet<Capability>,
    hook: bool,
    driver: Option<Driver>,
    previous_shutdown: Option<async_channel::Receiver<()>>,
    epoch: u64,
    busy: bool,
    running: bool,
    status: Status,
    commands: Vec<Command>,
    selected: Option<Selected>,
    hook_allowed: bool,
    revision: usize,
    result: Option<String>,
    error: Option<String>,
    args: Entity<TextareaState>,
    text: Entity<TextareaState>,
    focus: FocusHandle,
    _quit: Subscription,
}

pub(super) fn open(window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    open_view(window, cx);
}

fn open_view(window: &mut Window, cx: &mut App) -> Entity<View> {
    let view = cx.new(|cx: &mut Context<View>| View {
        phase: Phase::Source,
        review: None,
        approved: None,
        checked: BTreeSet::new(),
        hook: false,
        driver: None,
        previous_shutdown: None,
        epoch: 0,
        busy: false,
        running: false,
        status: Status::Waiting,
        commands: vec![],
        selected: None,
        hook_allowed: false,
        revision: 0,
        result: None,
        error: None,
        args: cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 5)
                .submit_on_enter(false)
                .default_value("{}")
        }),
        text: cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 5)
                .submit_on_enter(false)
        }),
        focus: cx.focus_handle(),
        _quit: cx.on_app_quit(|this, _| {
            this.shutdown();
            let done = this.previous_shutdown.take();
            async move {
                if let Some(done) = done {
                    let _ = done.recv().await;
                }
            }
        }),
    });
    let closing = view.downgrade();
    let focus = view.read(cx).focus.clone();
    let dialog_view = view.clone();
    window.open_dialog(cx, move |dialog, window, _| {
        let closing = closing.clone();
        dialog
            .centered()
            .width((window.viewport_size().width - px(24.)).min(px(660.)))
            .entrance(DialogEntrance::FadeSlide)
            .close_button(false)
            .on_ok(|_, _, _| false)
            .on_close(move |_, _, cx| {
                let _ = closing.update(cx, |view, _| view.shutdown());
            })
            .bg(color(theme::DIALOG))
            .rounded(px(16.))
            .p(px(0.))
            .child(dialog_view.clone())
    });
    window.defer(cx, move |window, cx| window.focus(&focus, cx));
    view
}

impl View {
    fn shutdown(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if let Some(driver) = self.driver.take() {
            self.previous_shutdown = Some(driver.stop());
        }
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.phase != Phase::Source {
            return;
        }
        self.busy = true;
        self.error = None;
        cx.notify();
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择文件夹".into()),
        });
        let epoch = self.epoch;
        cx.spawn_in(window, async move |view, cx| {
            let result = match picker.await {
                Ok(Ok(Some(paths))) => match paths.into_iter().next() {
                    Some(path) => Some(
                        cx.background_spawn(async move { Review::read(&path) })
                            .await,
                    ),
                    None => None,
                },
                Ok(Ok(None)) => None,
                Ok(Err(error)) => Some(Err(error.to_string())),
                Err(_) => None,
            };
            let _ = view.update_in(cx, |this, window, cx| {
                if this.epoch != epoch {
                    return;
                }
                this.reviewed(result, false, window, cx);
            });
        })
        .detach();
    }

    fn recheck(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || !matches!(self.status, Status::Blocked(_)) {
            return;
        }
        let Some(path) = self.approved.as_ref().map(|r| r.description().0.to_owned()) else {
            return;
        };
        self.busy = true;
        self.error = None;
        let epoch = self.epoch;
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let review = cx
                .background_spawn(async move { Review::read(&path) })
                .await;
            let _ = view.update_in(cx, |this, window, cx| {
                if this.epoch == epoch {
                    this.reviewed(Some(review), true, window, cx);
                }
            });
        })
        .detach();
    }

    fn reviewed(
        &mut self,
        result: Option<Result<Review>>,
        recheck: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        match result {
            Some(Ok(review)) => {
                self.review = Some(review);
                self.phase = Phase::Review { recheck };
                self.checked.clear();
                self.hook = false;
                self.error = None;
                window.focus(&self.focus, cx);
            }
            Some(Err(error)) => self.error = Some(error),
            None => {}
        }
        cx.notify();
    }

    fn may_approve(&self) -> bool {
        !self.busy
            && self
                .review
                .as_ref()
                .is_some_and(|review| review.description().1.capabilities == self.checked)
    }

    fn approve(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.phase, Phase::Review { .. }) || !self.may_approve() {
            return;
        }
        let Some(review) = self.review.clone() else {
            return;
        };
        self.shutdown();
        self.busy = true;
        self.error = None;
        let consent = Consent {
            capabilities: self.checked.clone(),
            test_hook: self.hook,
        };
        let (driver, events) = match Driver::start(review, consent, self.previous_shutdown.take()) {
            Ok(parts) => parts,
            Err(error) => {
                self.error = Some(error);
                self.busy = false;
                cx.notify();
                return;
            }
        };
        self.driver = Some(driver);
        let epoch = self.epoch;
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            while let Ok(event) = events.recv().await {
                if !view
                    .update_in(cx, |this, window, cx| {
                        if this.epoch != epoch {
                            return false;
                        }
                        this.apply(event, window, cx);
                        true
                    })
                    .unwrap_or(false)
                {
                    return;
                }
            }
            let _ = view.update_in(cx, |this, _, cx| {
                if this.epoch != epoch || this.driver.is_none() {
                    return;
                }
                this.running = false;
                this.busy = false;
                this.driver = None;
                this.status = Status::Invalid("调试宿主已停止。请结束调试后重新打开。".into());
                cx.notify();
            });
        })
        .detach();
    }

    fn apply(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::StartFailed(error) => {
                self.driver = None;
                self.busy = false;
                self.error = Some(error);
            }
            Event::Revision(revision) => {
                if self.busy && matches!(self.phase, Phase::Review { .. }) {
                    self.approved = self.review.take();
                    self.phase = Phase::Console;
                    self.revision = 0;
                    self.selected = None;
                    self.args
                        .update(cx, |input, cx| input.set_value("{}", window, cx));
                    self.text
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    window.focus(&self.focus, cx);
                    self.busy = false;
                }
                self.running = false;
                self.result = None;
                self.error = None;
                match revision {
                    Revision::Ready {
                        commands,
                        test_hook,
                        ..
                    } => {
                        self.revision += 1;
                        self.status = Status::Ready;
                        self.hook_allowed = test_hook;
                        self.commands = commands;
                        if !self
                            .selected
                            .as_ref()
                            .is_some_and(|selected| match selected {
                                Selected::Command(id) => {
                                    self.commands.iter().any(|command| command.id == *id)
                                }
                                Selected::Hook => self.hook_allowed,
                            })
                        {
                            self.selected = self
                                .commands
                                .first()
                                .map(|command| Selected::Command(command.id.clone()))
                                .or(self.hook_allowed.then_some(Selected::Hook));
                        }
                    }
                    Revision::Blocked(manifest) => {
                        let previous = self
                            .approved
                            .as_ref()
                            .map(|review| &review.description().1.capabilities);
                        let added = manifest
                            .capabilities
                            .iter()
                            .filter(|cap| previous.is_none_or(|old| !old.contains(cap)))
                            .map(|cap| capability(*cap).1)
                            .collect::<Vec<_>>();
                        let change = if added.is_empty() {
                            "插件 ID、宿主权限或钩子声明已变化。".to_owned()
                        } else {
                            format!("插件新增了「{}」。", added.join("、"))
                        };
                        self.status = Status::Blocked(format!(
                            "{change}已停止旧进程且未执行新版；重新确认后会开启新的临时调试会话。"
                        ));
                    }
                    Revision::Invalid(error) => self.status = Status::Invalid(error),
                }
            }
            Event::Result(result) => {
                if !self.running {
                    return;
                }
                self.running = false;
                match result {
                    Ok(text) => self.result = Some(text),
                    Err(error) => self.error = Some(error),
                }
            }
        }
        cx.notify();
    }

    fn run(&mut self, cx: &mut Context<Self>) {
        if self.phase != Phase::Console || !matches!(self.status, Status::Ready) || self.running {
            return;
        }
        let Some(driver) = &self.driver else {
            return;
        };
        let task = match self.selected.as_ref() {
            Some(Selected::Command(id)) => {
                match serde_json::from_str(self.args.read(cx).value().as_str()) {
                    Ok(args) => Task::Command {
                        id: id.clone(),
                        args,
                    },
                    Err(_) => {
                        self.error = Some("参数不是有效的 JSON。".into());
                        cx.notify();
                        return;
                    }
                }
            }
            Some(Selected::Hook) if self.hook_allowed => {
                Task::Hook(self.text.read(cx).value().to_string())
            }
            _ => return,
        };
        self.error = None;
        self.result = None;
        match driver.input.try_send(task) {
            Ok(()) => self.running = true,
            Err(error) => self.error = Some(error.to_string()),
        }
        cx.notify();
    }

    fn finish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.phase == (Phase::Review { recheck: true }) && !self.busy {
            self.phase = Phase::Console;
            self.review = None;
            self.error = None;
            window.focus(&self.focus, cx);
            cx.notify();
            return;
        }
        self.shutdown();
        window.close_dialog(cx);
    }
}

fn capability(cap: Capability) -> (IconName, &'static str, &'static str) {
    match cap {
        Capability::Storage => (
            IconName::Folder,
            "读写临时插件数据",
            "不会使用已安装插件的数据。",
        ),
        Capability::Notifications => (
            IconName::MessageSquare,
            "显示调试通知",
            "通知只出现在下方的调试结果里。",
        ),
        Capability::Settings => (
            IconName::Settings,
            "读取临时插件设置",
            "不会读取已安装插件的设置。",
        ),
        Capability::Network => (IconName::Globe, "访问网络", "调试时同样在沙箱里运行。"),
        Capability::Process => (IconName::SquareTerminal, "运行本机程序", "调试时同样在沙箱里运行。"),
        Capability::ChangesRead => (IconName::GitBranch, "读取要提交的改动", "调试时只用样例改动。"),
        Capability::AutomationRead => (IconName::Clock, "读取自动化结果", "调试时只用样例结果。"),
    }
}

fn field(label: &str, child: impl IntoElement) -> Div {
    v_flex()
        .gap(px(6.))
        .child(paragraph(label.to_owned()))
        .child(child)
}

fn warning(text: impl Into<SharedString>) -> Div {
    h_flex()
        .items_start()
        .gap(px(8.))
        .p(px(10.))
        .rounded(px(10.))
        .border_1()
        .border_color(theme::alpha(theme::ACCENT_TEXT, 0.29))
        .bg(theme::alpha(theme::ACCENT, 0.08))
        .child(
            Icon::new(IconName::TriangleAlert)
                .size(px(14.))
                .text_color(color(theme::ACCENT_TEXT)),
        )
        .child(paragraph(text).flex_1().min_w_0())
}

fn source(review: &Review) -> Div {
    let (path, manifest, _) = review.description();
    field(
        "调试来源",
        list([row(
            Some(IconName::Grid2x2),
            manifest.name.clone(),
            path.display().to_string(),
            vec!["仅调试".into()],
            vec![],
        )]),
    )
}

impl View {
    fn approval_row(&self, cap: Capability, cx: &mut Context<Self>) -> AnyElement {
        let (icon, label, detail) = capability(cap);
        let is_new = matches!(self.phase, Phase::Review { recheck: true })
            && self
                .approved
                .as_ref()
                .is_some_and(|r| !r.description().1.capabilities.contains(&cap));
        let control = Checkbox::new(format!("dev-check-{}", cap.name()))
            .accessibility_label(format!("允许{label}"))
            .checked(self.checked.contains(&cap))
            .disabled(self.busy)
            .on_change(cx.listener(move |this, check, _, cx| {
                if *check {
                    this.checked.insert(cap);
                } else {
                    this.checked.remove(&cap);
                }
                cx.notify();
            }));
        row(
            Some(icon),
            label,
            detail,
            if is_new {
                vec!["新增".into()]
            } else {
                vec![]
            },
            vec![control.into_any_element()],
        )
    }

    fn editor(&self, cx: &mut Context<Self>) -> Div {
        let hook = self.selected == Some(Selected::Hook);
        let label = if hook {
            "测试文本"
        } else {
            "命令参数（JSON）"
        };
        let value = if hook { &self.text } else { &self.args };
        field(
            label,
            div()
                .id("dev-input-wrap")
                .test_support()
                .min_h(px(70.))
                .p(px(9.))
                .rounded(px(9.))
                .border_1()
                .border_color(color(theme::LINE))
                .bg(color(theme::FIELD))
                .when(!hook, |view| {
                    view.font_family(cx.theme().mono_font_family.clone())
                })
                .child(
                    Textarea::new(value)
                        .appearance(false)
                        .aria_label(label)
                        .disabled(self.running),
                ),
        )
    }

    fn selector(&self, cx: &mut Context<Self>) -> Div {
        let choices = self.commands.iter().map(|item| {
            (Selected::Command(item.id.clone()), format!("{} · 命令", item.title))
        }).chain(self.hook_allowed.then_some((Selected::Hook, "发送前 · 测试钩子".into()))).collect::<Vec<_>>();
        if choices.is_empty() {
            return field("运行项", paragraph("没有可运行项"));
        }
        field("运行项", h_flex().flex_wrap().gap(px(2.)).p(px(3.)).rounded(px(10.))
            .border_1().border_color(color(theme::LINE_SOFT)).bg(color(theme::FIELD))
            .children(choices.into_iter().enumerate().map(|(index, (choice, title))| {
                let checked = self.selected.as_ref() == Some(&choice);
                let button = Button::new(("dev-run-target", index)).small().disabled(self.running)
                    .accessibility_label(format!("运行项：{title}{}", if checked { "（已选）" } else { "" }))
                    .child(title)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.running && this.selected.as_ref() != Some(&choice) {
                            this.selected = Some(choice.clone());
                            this.error = None;
                            cx.notify();
                        }
                    }));
                if checked { button.outline() } else { button.ghost() }
            })))
    }

    fn output(&self, text: &str, cx: &App) -> Div {
        field(
            "运行结果",
            div()
                .id("dev-output")
                .test_support()
                .role(Role::Region)
                .aria_label("运行结果")
                .aria_description(text.chars().take(1024).collect::<String>())
                .min_h(px(84.))
                .max_h(px(144.))
                .overflow_y_scroll()
                .p(px(11.))
                .rounded(px(9.))
                .border_1()
                .border_color(color(theme::LINE))
                .bg(color(theme::RAISED))
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(px(12.))
                .text_color(color(theme::TEXT_2))
                .child(text.to_owned()),
        )
    }
}

impl Render for View {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = v_flex()
            .id("dev-dialog-body")
            .test_support()
            .overflow_y_scroll()
            .gap(px(12.))
            .px(px(18.))
            .pb(px(16.))
            .max_h((window.viewport_size().height - px(156.)).max(px(80.)));
        let (mut cancel, mut primary) = ("取消", None);
        let (title, icon) = match self.phase {
            Phase::Review { .. } => ("确认本地调试权限", IconName::Shield),
            _ => ("调试本地插件", IconName::Terminal),
        };
        match self.phase {
            Phase::Source => {
                let button = Button::new("dev-choose-folder")
                    .outline()
                    .h(px(28.))
                    .disabled(self.busy)
                    .label(if self.busy {
                        "正在读取…"
                    } else {
                        "选择文件夹"
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.choose(window, cx)));
                body = body
                    .child(field(
                        "插件来源",
                        list([row(
                            Some(IconName::Folder),
                            "选择插件文件夹",
                            "文件夹中要有 peregrine-plugin.json。",
                            vec![],
                            vec![button.into_any_element()],
                        )]),
                    ))
                    .child(paragraph(
                        "只在本次调试中使用。不安装，不修改已安装插件，也不会接入真实对话。",
                    ));
            }
            Phase::Review { recheck } => {
                if let Some(review) = self.review.as_ref() {
                    let manifest: &WorkerManifest = review.description().1;
                    body = body.child(source(review)).child(warning(if crate::plugins::sandbox::supported() { "保存文件后，新的代码会加载到调试会话。调试时插件同样在系统沙箱里运行，越权操作会直接报错。" } else { "保存文件后，新的代码会加载到调试会话。插件不受系统沙箱限制，请只选择自己信任的文件夹。" }));
                    if !manifest.capabilities.is_empty() {
                        let items = manifest
                            .capabilities
                            .iter()
                            .map(|cap| self.approval_row(*cap, cx))
                            .collect::<Vec<_>>();
                        body = body.child(field(
                            if recheck {
                                "权限已变化，重新确认"
                            } else {
                                "逐项确认本次调试的权限"
                            },
                            list(items),
                        ));
                    }
                    if !manifest.contributes.hooks.is_empty() {
                        let check = Checkbox::new("dev-check-hook")
                            .accessibility_label("允许测试发送前钩子")
                            .checked(self.hook)
                            .disabled(self.busy)
                            .on_change(cx.listener(|this, check, _, cx| {
                                this.hook = *check;
                                cx.notify();
                            }));
                        body = body.child(field(
                            "可选测试",
                            list([row(
                                Some(IconName::Zap),
                                "测试发送前钩子",
                                "只交给它你手动输入的测试文本，默认关闭。",
                                vec![],
                                vec![check.into_any_element()],
                            )]),
                        ));
                    }
                }
                primary = Some(
                    Button::new("dev-approve")
                        .label(if self.busy {
                            "正在核对…"
                        } else {
                            "开始调试"
                        })
                        .primary()
                        .h(px(28.))
                        .disabled(!self.may_approve())
                        .on_click(cx.listener(|this, _, window, cx| this.approve(window, cx))),
                );
            }
            Phase::Console => {
                cancel = "结束调试";
                if let Some(review) = self.approved.as_ref() {
                    body = body.child(source(review));
                }
                match &self.status {
                    Status::Ready => {
                        let label = if self.running {
                            "运行中…"
                        } else if self.selected == Some(Selected::Hook) {
                            "运行钩子测试"
                        } else {
                            "运行命令"
                        };
                        body = body
                            .child(
                                h_flex()
                                    .flex_wrap()
                                    .gap(px(8.))
                                    .child(cards::status(
                                        if self.revision > 1 {
                                            "已重载"
                                        } else {
                                            "已就绪"
                                        },
                                        Pill::Ok,
                                    ))
                                    .child(paragraph(format!(
                                        "第 {} 次快照 · 不安装 · 不接入真实对话",
                                        self.revision
                                    ))),
                            )
                            .child(self.selector(cx))
                            .child(self.editor(cx))
                            .child(self.output(
                                if self.running {
                                    "正在运行…"
                                } else {
                                    self.result
                                        .as_deref()
                                        .unwrap_or("尚未运行。保存文件只重载，点击运行才执行。")
                                },
                                cx,
                            ));
                        primary = Some(
                            Button::new("dev-run")
                                .label(label)
                                .primary()
                                .h(px(28.))
                                .disabled(self.running || self.selected.is_none())
                                .on_click(cx.listener(|this, _, _, cx| this.run(cx))),
                        );
                    }
                    Status::Blocked(message) => {
                        body = body
                            .child(cards::status("权限变化 · 已暂停", Pill::Warn))
                            .child(warning(message.clone()))
                            .child(self.output("上次运行结果已清除。", cx));
                        primary = Some(
                            Button::new("dev-recheck")
                                .primary()
                                .h(px(28.))
                                .disabled(self.busy)
                                .label(if self.busy {
                                    "正在读取…"
                                } else {
                                    "重新核对权限"
                                })
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.recheck(window, cx)),
                                ),
                        );
                    }
                    Status::Invalid(error) => {
                        body = body
                            .child(cards::status("文件暂不可用", Pill::Warn))
                            .child(warning(error.clone()))
                            .child(self.output("上次运行结果已清除。", cx));
                    }
                    Status::Waiting => body = body.child(paragraph("正在准备开发快照…")),
                }
            }
        }
        if let Some(error) = self.error.clone() {
            body = body.child(
                paragraph(error.clone())
                    .id("dev-error")
                    .test_support()
                    .role(Role::Alert)
                    .aria_label(error)
                    .text_color(color(theme::RED)),
            );
        }
        v_flex()
            .id("worker-dev-dialog")
            .test_support()
            .track_focus(&self.focus)
            .child(
                h_flex()
                    .px(px(18.))
                    .pt(px(18.))
                    .pb(px(14.))
                    .gap(px(8.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(Icon::new(icon).size(px(16.)))
                    .child(title),
            )
            .child(body)
            .child(
                h_flex()
                    .id("worker-dev-footer")
                    .test_support()
                    .justify_end()
                    .gap(px(8.))
                    .border_t_1()
                    .border_color(color(theme::LINE_SOFT))
                    .px(px(18.))
                    .pt(px(14.))
                    .pb(px(16.))
                    .when(
                        self.phase == Phase::Console && window.viewport_size().width > px(680.),
                        |foot| foot.child(paragraph("结束后清理本次调试数据").flex_1()),
                    )
                    .child(
                        Button::new("dev-cancel")
                            .outline()
                            .h(px(28.))
                            .label(cancel)
                            .on_click(cx.listener(|this, _, window, cx| this.finish(window, cx))),
                    )
                    .when_some(primary, |foot, button| foot.child(button)),
            )
    }
}

#[cfg(all(test, feature = "ui-test"))]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, VisualTestContext, test::TestWindowExt as _};

    struct Blank;
    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    #[gpui_kit::test]
    fn desktop_worker_review_has_no_default_action_and_fits(cx: &mut TestAppContext) {
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/trusted-worker");
        let review = Review::read(&source).unwrap();
        let (handle, _) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply_test(cx);
            gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |_, cx| {
                cx.new(|_| Blank)
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        let view = visual.update(open_view);
        visual.run_until_parked();
        visual.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.reviewed(Some(Ok(review)), false, window, cx)
            });
        });
        visual.executor().advance_clock(Duration::from_millis(300));
        for (width, height) in [(1440., 900.), (720., 520.), (600., 500.)] {
            visual.simulate_resize(gpui_kit::size(px(width), px(height)));
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.render_frame(cx);
                let bounds = window.find("worker-dev-footer").bounds();
                assert!(
                    bounds.origin.x >= px(0.) && bounds.origin.x + bounds.size.width <= px(width)
                );
                assert!(
                    bounds.origin.y >= px(0.) && bounds.origin.y + bounds.size.height <= px(height),
                    "{width}x{height} footer: {bounds:?}"
                );
                window.press("enter", cx);
                assert!(window.has_active_dialog(cx));
                assert!(!view.read(cx).busy && view.read(cx).driver.is_none());
                assert_eq!(view.read(cx).checked.len(), 0);
            });
        }
        visual.update(|window, cx| {
            window.press("tab", cx);
            window.press("space", cx);
            assert_eq!(view.read(cx).checked.len(), 1);
            assert!(!view.read(cx).may_approve());
            // Drive the console layout without starting Node in the GPUI test.
            view.update(cx, |view, cx| {
                view.busy = true;
                view.apply(
                    Event::Revision(Revision::Ready {
                        digest: "fixture-revision".into(),
                        commands: vec![Command {
                            id: "increment".into(),
                            title: "增加本地计数".into(),
                        }],
                        test_hook: true,
                    }),
                    window,
                    cx,
                );
                view.result = Some("line\n".repeat(100));
                cx.notify();
            });
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.render_frame(cx);
            let bounds = window.find("worker-dev-footer").bounds();
            assert!(
                bounds.origin.y >= px(0.) && bounds.origin.y + bounds.size.height <= px(500.),
                "narrow console footer: {bounds:?}"
            );
            window.press("enter", cx);
            assert!(!view.read(cx).running);
            assert!(window.find(("dev-run-target", 0usize)).visible());
            assert!(window.find(("dev-run-target", 1usize)).visible());
            window.click(("dev-run-target", 1usize), cx);
            assert!(matches!(view.read(cx).selected, Some(Selected::Hook)));
            assert!(!view.read(cx).running);
            window.click(("dev-run-target", 0usize), cx);
            assert!(matches!(view.read(cx).selected, Some(Selected::Command(_))));
            window.press("escape", cx);
            assert!(!window.has_active_dialog(cx));
        });
    }
}
