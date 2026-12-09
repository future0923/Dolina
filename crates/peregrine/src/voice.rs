use std::{
    ops::Range,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{
    Icon, WindowExt as _,
    button::{Button, ButtonVariants as _},
    dialog::DialogEntrance,
    h_flex, v_flex,
};
use gpui_kit::{
    App, AppContext as _, Context, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, Styled as _, Task, TestSupportExt as _, Window, div, px, relative,
};

use crate::theme::{self, color};

const RECORD_LIMIT: Duration = Duration::from_secs(60);
const FINISH_LIMIT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Unavailable,
    Denied,
    Consent,
    Ready,
}

enum Event {
    Waiting,
    Authorized,
    Denied,
    Failed,
    Complete(String),
}

trait Dictation {
    fn access(&self) -> Access;
    fn authorize(&mut self);
    fn start(&mut self);
    fn finish(&mut self);
    fn cancel(&mut self);
    fn poll(&mut self) -> Event;
    fn settings(&self);
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{Access, Dictation, Event};
    use std::{
        ffi::{CStr, c_char, c_int, c_void},
        ptr::NonNull,
    };

    unsafe extern "C" {
        fn peregrine_voice_access() -> c_int;
        fn peregrine_voice_open() -> *mut c_void;
        fn peregrine_voice_close(handle: *mut c_void);
        fn peregrine_voice_authorize(handle: *mut c_void);
        fn peregrine_voice_start(handle: *mut c_void);
        fn peregrine_voice_finish(handle: *mut c_void);
        fn peregrine_voice_phase(handle: *mut c_void) -> c_int;
        fn peregrine_voice_transcript(handle: *mut c_void) -> *const c_char;
        fn peregrine_voice_settings();
    }

    #[derive(Default)]
    pub struct Native(Option<NonNull<c_void>>);

    impl Native {
        fn command(&mut self, command: unsafe extern "C" fn(*mut c_void)) {
            if let Some(handle) = self
                .0
                .or_else(|| NonNull::new(unsafe { peregrine_voice_open() }))
            {
                self.0 = Some(handle);
                unsafe { command(handle.as_ptr()) };
            }
        }
    }

    impl Dictation for Native {
        fn access(&self) -> Access {
            match unsafe { peregrine_voice_access() } {
                1 => Access::Ready,
                0 => Access::Consent,
                -1 => Access::Denied,
                _ => Access::Unavailable,
            }
        }
        fn authorize(&mut self) {
            self.command(peregrine_voice_authorize);
        }
        fn start(&mut self) {
            self.command(peregrine_voice_start);
        }
        fn finish(&mut self) {
            self.command(peregrine_voice_finish);
        }
        fn cancel(&mut self) {
            if let Some(handle) = self.0.take() {
                unsafe { peregrine_voice_close(handle.as_ptr()) };
            }
        }
        fn poll(&mut self) -> Event {
            let Some(handle) = self.0 else {
                return Event::Waiting;
            };
            match unsafe { peregrine_voice_phase(handle.as_ptr()) } {
                2 => Event::Authorized,
                5 => {
                    let text = unsafe { peregrine_voice_transcript(handle.as_ptr()) };
                    if text.is_null() {
                        Event::Failed
                    } else {
                        Event::Complete(
                            unsafe { CStr::from_ptr(text) }
                                .to_string_lossy()
                                .into_owned(),
                        )
                    }
                }
                6 => Event::Denied,
                7 => Event::Failed,
                _ => Event::Waiting,
            }
        }
        fn settings(&self) {
            unsafe { peregrine_voice_settings() };
        }
    }

    impl Drop for Native {
        fn drop(&mut self) {
            self.cancel();
        }
    }
}

#[cfg(not(target_os = "macos"))]
#[derive(Default)]
struct Unavailable;

#[cfg(not(target_os = "macos"))]
impl Dictation for Unavailable {
    fn access(&self) -> Access {
        Access::Unavailable
    }
    fn authorize(&mut self) {}
    fn start(&mut self) {}
    fn finish(&mut self) {}
    fn cancel(&mut self) {}
    fn poll(&mut self) -> Event {
        Event::Waiting
    }
    fn settings(&self) {}
}

fn backend() -> Box<dyn Dictation> {
    #[cfg(feature = "ui-test")]
    if let Ok(mode) = std::env::var("PEREGRINE_QA_VOICE") {
        if let Some(mock) = fixture::Mock::new(&mode) {
            return Box::new(mock);
        }
    }
    #[cfg(target_os = "macos")]
    return Box::new(macos::Native::default());
    #[cfg(not(target_os = "macos"))]
    return Box::new(Unavailable);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Consent,
    Authorizing,
    Recording,
    Transcribing,
    Denied,
    Failed,
    Unavailable,
}

struct Capture {
    driver: Box<dyn Dictation>,
    phase: Phase,
    started: Instant,
}

impl Capture {
    fn new(driver: Box<dyn Dictation>) -> Self {
        let mut capture = Self {
            driver,
            phase: Phase::Consent,
            started: Instant::now(),
        };
        capture.retry();
        capture
    }
    fn enter(&mut self, phase: Phase) {
        self.phase = phase;
        self.started = Instant::now();
    }
    fn retry(&mut self) {
        self.driver.cancel();
        match self.driver.access() {
            Access::Ready => self.start(),
            Access::Denied => self.enter(Phase::Denied),
            Access::Consent => self.enter(Phase::Consent),
            Access::Unavailable => self.enter(Phase::Unavailable),
        }
    }
    fn start(&mut self) {
        self.driver.start();
        self.enter(Phase::Recording);
    }
    fn act(&mut self) -> bool {
        match self.phase {
            Phase::Consent => {
                self.enter(Phase::Authorizing);
                self.driver.authorize();
            }
            Phase::Recording => {
                self.enter(Phase::Transcribing);
                self.driver.finish();
            }
            Phase::Failed => self.retry(),
            Phase::Denied => {
                self.driver.settings();
                return true;
            }
            _ => {}
        }
        false
    }
    fn fail(&mut self, phase: Phase) {
        self.driver.cancel();
        self.enter(phase);
    }
    fn poll(&mut self) -> Option<String> {
        if !matches!(
            self.phase,
            Phase::Authorizing | Phase::Recording | Phase::Transcribing
        ) {
            return None;
        }
        match self.driver.poll() {
            Event::Authorized if self.phase == Phase::Authorizing => self.start(),
            Event::Complete(text) if self.phase == Phase::Transcribing => {
                let text = text.trim();
                if !text.is_empty() {
                    return Some(text.to_owned());
                }
                self.fail(Phase::Failed);
            }
            Event::Denied => self.fail(Phase::Denied),
            Event::Failed => self.fail(Phase::Failed),
            _ => {
                let elapsed = self.started.elapsed();
                if (self.phase == Phase::Recording && elapsed >= RECORD_LIMIT)
                    || (self.phase == Phase::Transcribing && elapsed >= FINISH_LIMIT)
                {
                    self.fail(Phase::Failed);
                }
            }
        }
        None
    }
}

pub struct DraftAnchor {
    text: String,
    cursor: usize,
}

impl DraftAnchor {
    pub fn new(text: String, cursor: usize) -> Self {
        Self { text, cursor }
    }
    pub fn insertion(&self, text: &str, caret: usize) -> Range<usize> {
        let offset = if self.text == text {
            self.cursor
        } else {
            caret
        };
        let offset = text.floor_char_boundary(offset.min(text.len()));
        offset..offset
    }
}

type IsCurrent = dyn Fn(&App) -> bool;
type Insert = dyn Fn(&str, &mut Window, &mut App);

pub fn open(
    window: &mut Window,
    cx: &mut App,
    current: impl Fn(&App) -> bool + 'static,
    insert: impl Fn(&str, &mut Window, &mut App) + 'static,
) {
    let dialog =
        cx.new(|cx| VoiceDialog::new(backend(), Rc::new(current), Rc::new(insert), window, cx));
    let focus = dialog.read(cx).focus.clone();
    let close = dialog.downgrade();
    let opened = Instant::now();
    window.open_dialog(cx, move |modal, window, cx| {
        let close = close.clone();
        let rise = crate::widgets::entrance(Some(opened), Duration::from_millis(220), window, cx);
        modal
            .centered()
            .width(px(460.))
            .entrance(DialogEntrance::Fade)
            .close_button(false)
            .keyboard(false)
            .relative()
            .top(px(6. * (1. - rise)))
            .rounded(px(16.))
            .bg(color(theme::DIALOG))
            .on_close(move |_, _, cx| {
                close.update(cx, |view, _| view.cancel()).ok();
            })
            .child(dialog.clone())
    });
    focus.focus(window, cx);
}

struct VoiceDialog {
    capture: Capture,
    focus: FocusHandle,
    current: Rc<IsCurrent>,
    insert: Rc<Insert>,
    polling: Option<Task<()>>,
}

impl VoiceDialog {
    fn new(
        driver: Box<dyn Dictation>,
        current: Rc<IsCurrent>,
        insert: Rc<Insert>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let polling = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
                if !this
                    .update_in(cx, |this, window, cx| this.tick(window, cx))
                    .unwrap_or(false)
                {
                    break;
                }
            }
        });
        Self {
            capture: Capture::new(driver),
            focus: cx.focus_handle(),
            current,
            insert,
            polling: Some(polling),
        }
    }

    fn cancel(&mut self) {
        self.polling.take();
        self.capture.driver.cancel();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel();
        window.close_dialog(cx);
    }

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !(self.current)(cx) {
            self.close(window, cx);
            return false;
        }
        let previous = self.capture.phase;
        if let Some(text) = self.capture.poll() {
            let insert = self.insert.clone();
            self.close(window, cx);
            window.defer(cx, move |window, cx| insert(&text, window, cx));
            return false;
        }
        if previous != self.capture.phase {
            self.focus.focus(window, cx);
            cx.notify();
        }
        true
    }
}

impl Render for VoiceDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, hint, action) = match self.capture.phase {
            Phase::Consent => (
                "语音输入",
                "仅在此设备上转写，不上传音频。转写会插到当前草稿，不会自动发送。首次使用需要麦克风和语音识别权限。",
                Some("继续"),
            ),
            Phase::Authorizing => (
                "等待系统授权…",
                "请在系统提示中允许麦克风和语音识别。授权前不会录音。",
                None,
            ),
            Phase::Recording => (
                "录音中",
                "点击「完成」后转写到当前光标；按 Esc 或点「取消」不会改动草稿。",
                Some("完成"),
            ),
            Phase::Transcribing => (
                "正在转写…",
                "内容留在此设备上。可以取消并保留原草稿。",
                None,
            ),
            Phase::Denied => (
                "无法使用麦克风",
                "请在系统设置中开启 Peregrine 的麦克风和语音识别权限，回来后再重试。",
                Some("打开系统设置"),
            ),
            Phase::Failed => (
                "未能完成转写",
                "原草稿没有变化。如果此语言不支持设备端识别，不会自动改用云端。",
                Some("重试"),
            ),
            Phase::Unavailable => (
                "无法使用语音输入",
                "原草稿没有变化。语音输入需要从打包好的 macOS Peregrine 应用启动。",
                None,
            ),
        };
        let working = matches!(self.capture.phase, Phase::Authorizing | Phase::Transcribing);
        v_flex()
            .id("voice-dialog")
            .test_support()
            .track_focus(&self.focus)
            .gap(px(8.))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.close(window, cx);
                }
            }))
            .child(
                h_flex()
                    .gap(px(8.))
                    .text_size(px(15.))
                    .font_semibold()
                    .child(Icon::new(Lucide::Mic).size(px(16.)))
                    .child(title)
                    .children(working.then(|| crate::widgets::running_mark(13.))),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .line_height(relative(1.5))
                    .text_color(color(theme::MUTED))
                    .child(hint),
            )
            .child(
                h_flex()
                    .mt(px(10.))
                    .gap(px(8.))
                    .justify_end()
                    .child(
                        Button::new("voice-cancel")
                            .ghost()
                            .label("取消")
                            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
                    )
                    .children(action.map(|label| {
                        Button::new("voice-action")
                            .primary()
                            .label(label)
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.capture.act() {
                                    this.close(window, cx);
                                } else {
                                    this.focus.focus(window, cx);
                                    cx.notify();
                                }
                            }))
                    })),
            )
    }
}

#[cfg(feature = "ui-test")]
mod fixture {
    use super::*;

    pub struct Mock {
        mode: String,
        access: Access,
        event: Option<(Instant, Event)>,
    }

    impl Mock {
        pub fn new(mode: &str) -> Option<Self> {
            let access = match mode {
                "success" | "failure" | "denial" => Access::Consent,
                "ready" => Access::Ready,
                "denied" => Access::Denied,
                _ => return None,
            };
            Some(Self {
                mode: mode.into(),
                access,
                event: None,
            })
        }
        fn schedule(&mut self, event: Event, delay: u64) {
            self.event = Some((Instant::now() + Duration::from_millis(delay), event));
        }
    }

    impl Dictation for Mock {
        fn access(&self) -> Access {
            self.access
        }
        fn authorize(&mut self) {
            self.access = if self.mode == "denial" {
                Access::Denied
            } else {
                Access::Ready
            };
            self.schedule(
                if self.access == Access::Ready {
                    Event::Authorized
                } else {
                    Event::Denied
                },
                250,
            );
        }
        fn start(&mut self) {}
        fn finish(&mut self) {
            self.schedule(
                if self.mode == "failure" {
                    Event::Failed
                } else {
                    Event::Complete("设备端转写验收".into())
                },
                850,
            );
        }
        fn cancel(&mut self) {
            self.event = None;
        }
        fn poll(&mut self) -> Event {
            if self
                .event
                .as_ref()
                .is_some_and(|(when, _)| Instant::now() >= *when)
                && let Some((_, event)) = self.event.take()
            {
                return event;
            }
            Event::Waiting
        }
        fn settings(&self) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Fake {
        event: Rc<RefCell<Option<Event>>>,
        stopped: Rc<RefCell<bool>>,
    }

    impl Dictation for Fake {
        fn access(&self) -> Access {
            Access::Consent
        }
        fn authorize(&mut self) {
            self.event.replace(Some(Event::Authorized));
        }
        fn start(&mut self) {
            self.stopped.replace(false);
        }
        fn finish(&mut self) {}
        fn cancel(&mut self) {
            self.stopped.replace(true);
            self.event.take();
        }
        fn poll(&mut self) -> Event {
            self.event.take().unwrap_or(Event::Waiting)
        }
        fn settings(&self) {}
    }

    #[test]
    fn only_explicit_completion_can_insert_and_failure_discards_the_capture() {
        let event = Rc::new(RefCell::new(None));
        let stopped = Rc::new(RefCell::new(false));
        let mut capture = Capture::new(Box::new(Fake {
            event: event.clone(),
            stopped: stopped.clone(),
        }));
        assert!(capture.phase == Phase::Consent && *stopped.borrow());
        capture.act();
        assert!(
            capture.poll().is_none() && capture.phase == Phase::Recording && !*stopped.borrow()
        );
        event.replace(Some(Event::Complete("early result".into())));
        assert!(capture.poll().is_none());
        capture.act();
        assert!(capture.phase == Phase::Transcribing);
        event.replace(Some(Event::Complete("  dictated text  ".into())));
        assert_eq!(capture.poll().as_deref(), Some("dictated text"));
        event.replace(Some(Event::Failed));
        assert!(capture.poll().is_none() && capture.phase == Phase::Failed && *stopped.borrow());
    }

    #[test]
    fn insertion_preserves_the_draft_and_respects_utf8_and_new_edits() {
        let anchor = DraftAnchor::new("甲乙".into(), "甲".len());
        assert_eq!(anchor.insertion("甲乙", 0), 3..3);
        assert_eq!(anchor.insertion("甲乙丙", "甲乙丙".len()), 9..9);
        assert_eq!(anchor.insertion("丙", 2), 0..0);
    }
}
