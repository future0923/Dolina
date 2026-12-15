use super::*;
use agent_core::CommandEnd;
use gpui_kit::{FocusHandle, Window};

const QUIET: Duration = Duration::from_secs(60);
const SNOOZE: Duration = Duration::from_secs(120);
const ACK: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Live,
    Late,
    Wait,
    Confirm,
    Stopping,
    Unknown,
    Stopped,
    Timeout,
    Ending,
    Ended,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Wait,
    Stop,
    Ask,
    Back,
    Turn,
}

pub(crate) struct Watch {
    pub start: Instant,
    pub phase: Phase,
    pub changed: Instant,
    pub focus: FocusHandle,
    pub elapsed: Option<Duration>,
    handle: Option<String>,
    last_output: Instant,
    remind: Option<Instant>,
    waiting: bool,
    requested: Option<Instant>,
}

impl Watch {
    #[cfg(all(test, feature = "ui-test"))]
    pub(crate) fn simulate_silence(&mut self) {
        self.last_output = Instant::now() - QUIET;
        self.remind = None;
        self.show(self.next(Instant::now()), Instant::now());
    }

    pub fn single(&self) -> bool {
        self.handle.is_some()
    }

    fn next(&self, now: Instant) -> Phase {
        if let Some(requested) = self.requested {
            return if now.duration_since(requested) >= ACK {
                Phase::Unknown
            } else {
                Phase::Stopping
            };
        }
        if self.remind.is_some_and(|until| now < until) {
            return if self.waiting { Phase::Wait } else { Phase::Live };
        }
        if now.duration_since(self.last_output) >= QUIET {
            Phase::Late
        } else {
            Phase::Live
        }
    }

    fn show(&mut self, phase: Phase, now: Instant) {
        if self.phase != phase {
            self.phase = phase;
            self.changed = now;
        }
    }
}

impl Session {
    pub(crate) fn watch(&self, id: u64) -> Option<&Watch> {
        self.row(id)?.watch.as_deref()
    }

    pub(super) fn sync_command(&mut self, index: usize, live: bool, output_changed: bool, cx: &mut Context<Self>) {
        let row = &mut self.items[index];
        let ItemKind::Tool(tool) = &row.kind else { return };
        if !is_shell_command(tool) {
            return;
        }
        let id = row.id;
        let now = Instant::now();
        let end = self.runner.driver().command_end(id);
        let running = tool.status == ToolStatus::Running && live;
        if !running && end.is_none() && (tool.status != ToolStatus::Stopped || row.watch.is_none()) {
            row.watch = None;
            return;
        }
        let fresh = row.watch.is_none();
        let watch = row.watch.get_or_insert_with(|| {
            Box::new(Watch {
                start: now,
                changed: now,
                last_output: now,
                focus: cx.focus_handle(),
                phase: Phase::Live,
                handle: None,
                remind: None,
                waiting: false,
                requested: None,
                elapsed: None,
            })
        });
        if !running {
            watch.handle = None;
            watch.elapsed = Some(
                tool.duration_ms
                    .map(Duration::from_millis)
                    .unwrap_or_else(|| now.duration_since(watch.start)),
            );
            watch.show(
                match end {
                    Some(CommandEnd::Stopped) => Phase::Stopped,
                    Some(CommandEnd::TimedOut) => Phase::Timeout,
                    None if watch.requested.is_some() && watch.phase != Phase::Ending => Phase::Unknown,
                    None => Phase::Ended,
                },
                now,
            );
            return;
        }
        if output_changed {
            watch.last_output = now;
            watch.waiting = false;
            if row.toggled.is_none() && !tool.output.is_empty() {
                row.expanded = true;
            }
        }
        if watch.phase == Phase::Ending {
            return;
        }
        if watch.requested.is_none() {
            watch.handle = self.runner.driver().command_handle(id).map(str::to_owned);
        }
        if watch.phase != Phase::Confirm {
            watch.show(watch.next(now), now);
        }
        if !fresh {
            return;
        }
        let start = watch.start;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let active = this.update(cx, |s, cx| {
                    let Some(index) = s.index_of(id) else { return false };
                    let Some(watch) = s.items[index].watch.as_deref_mut() else {
                        return false;
                    };
                    if watch.start != start || watch.elapsed.is_some() {
                        return false;
                    }
                    if !matches!(watch.phase, Phase::Confirm | Phase::Ending) {
                        let now = Instant::now();
                        watch.show(watch.next(now), now);
                    }
                    s.refresh_command(index, cx);
                    true
                });
                if !matches!(active, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn refresh_command(&mut self, index: usize, cx: &mut Context<Self>) {
        self.scroller
            .update(cx, |scroller, cx| scroller.remeasure_items(index..index + 1, cx));
        cx.notify();
    }

    pub(crate) fn command_action(&mut self, id: u64, start: Instant, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.index_of(id) else { return };
        let Some(watch) = self.items[index].watch.as_deref_mut() else {
            return;
        };
        if watch.start != start || watch.elapsed.is_some() {
            return;
        }
        let now = Instant::now();
        let phase = match action {
            Action::Wait if watch.phase == Phase::Late => {
                watch.remind = Some(now + SNOOZE);
                watch.waiting = true;
                Phase::Wait
            }
            Action::Ask if !watch.single() && matches!(watch.phase, Phase::Late | Phase::Wait | Phase::Unknown) => Phase::Confirm,
            Action::Back if watch.phase == Phase::Confirm => watch.next(now),
            Action::Turn if watch.phase == Phase::Confirm => {
                watch.show(Phase::Ending, now);
                self.stop(cx);
                self.refresh_command(index, cx);
                return;
            }
            Action::Stop if matches!(watch.phase, Phase::Live | Phase::Late | Phase::Wait) => {
                let Some(handle) = watch.handle.take() else { return };
                let sent = self.runner.stop_command(id, &handle).is_ok();
                watch.requested = Some(if sent { now } else { now - ACK });
                watch.next(now)
            }
            _ => return,
        };
        watch.show(phase, now);
        window.focus(&watch.focus, cx);
        self.refresh_command(index, cx);
    }

    pub(crate) fn dismiss_command(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((id, start)) = self.items.iter().find_map(|item| {
            let watch = item.watch.as_ref()?;
            (watch.phase == Phase::Confirm).then_some((item.id, watch.start))
        }) else {
            return false;
        };
        self.command_action(id, start, Action::Back, window, cx);
        true
    }
}
