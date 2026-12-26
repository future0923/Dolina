use super::*;
use agent_core::Record;
use gpui_kit::component::input::{InputEvent, Position, TextareaState};
use gpui_kit::{FocusHandle, Window};
use serde_json::Value;

pub(crate) struct MessageEdit {
    pub row: u64,
    pub input: Entity<TextareaState>,
    pub pending: bool,
    pub shown: Instant,
    pub leaving: Option<Instant>,
    return_focus: FocusHandle,
    _subscription: Subscription,
}

struct Revision {
    meta: ConversationMeta,
    native: Value,
    stages: Vec<Vec<Record>>,
}

impl Session {
    pub(crate) fn revising_message(&self) -> bool {
        self.message_edit.as_ref().is_some_and(|edit| edit.pending)
    }

    pub(crate) fn can_edit_message(&self, row: u64, cx: &App) -> bool {
        !self.loading && !self.reading_state && !self.awaiting_fork && !self.revising_message()
            && self.status() == Status::Idle && self.pending_handoff.is_none() && !self.archived()
            && self.group.is_none() && self.record.as_ref().is_some_and(|meta| meta.automation.is_none() && meta.group.is_none())
            && self.follow_ups.is_empty() && self.dispatched.is_empty() && self.state().queue.follow_up.is_empty()
            && self.state().queue.steering.is_empty() && cx.global::<AgentHost>().usable(self.agent)
            && self.has_forkable_row(row)
            && self.row(row).is_some_and(|item| matches!(&item.kind, ItemKind::User { text } if !text.trim().is_empty()))
    }

    pub(crate) fn start_message_edit(&mut self, row: u64, return_focus: FocusHandle, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_edit_message(row, cx) { return; }
        let Some(ItemKind::User { text }) = self.row(row).map(|item| &item.kind) else { return; };
        let text = crate::group::display_text(crate::extensions::knowledge::split_context(text).0);
        let text = if self.agent == AgentKind::Pi { agent_pi::display_skill_prompt(text).unwrap_or_else(|| text.to_owned()) } else { text.to_owned() };
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 11).submit_on_enter(true));
        input.update(cx, |input, cx| {
            let line = text.rsplit('\n').next().unwrap_or_default();
            let position = Position::new((text.split('\n').count() - 1) as u32, line.encode_utf16().count() as u32);
            input.set_value(text, window, cx);
            input.focus(window, cx);
            input.set_cursor_position(position, window, cx);
        });
        let subscription = cx.subscribe_in(&input, window, |session, _, event, window, cx| {
            match event {
                InputEvent::PressEnter { shift: false, .. } => session.send_message_edit(window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            }
        });
        let previous = self.message_edit.replace(MessageEdit { row, input, pending: false, shown: Instant::now(), leaving: None, return_focus, _subscription: subscription });
        self.refresh_message_rows(previous.map(|edit| edit.row), row, cx);
    }

    pub(crate) fn cancel_message_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.revising_message() { return; }
        if let Some(edit) = self.message_edit.take() {
            window.focus(&edit.return_focus, cx);
            self.refresh_message_rows(None, edit.row, cx);
        }
    }

    fn refresh_message_rows(&self, previous: Option<u64>, row: u64, cx: &mut Context<Self>) {
        let indices = previous.into_iter().chain([row]).filter_map(|row| self.index_of(row)).collect::<Vec<_>>();
        self.scroller.update(cx, |scroller, cx| {
            for index in indices { scroller.remeasure_items(index..index + 1, cx); }
        });
        cx.notify();
    }

    pub(crate) fn send_message_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &self.message_edit else { return; };
        let row = edit.row;
        let input = edit.input.read(cx);
        if input.is_composing() || !self.can_edit_message(row, cx) { return; }
        let text = input.value().trim().to_owned();
        if text.is_empty() { return; }
        let Some(item) = self.row(row) else { return; };
        let files = item.attachments.clone();
        let project = self.project().to_path_buf();
        let supports = attachments::supports_images(self.agent, self.model(cx).as_ref());
        if files.iter().any(|file| file.blocked(supports)) {
            cx.emit(SessionEvent::Notify("当前模型无法发送原消息中的附件".into()));
            return;
        }
        if let Err(error) = attachments::prepare(&text, &files).and_then(|(body, _)| {
            crate::slash::expand_managed(&body, &project, self, cx).map(|_| ())
        }) {
            cx.emit(SessionEvent::Notify(format!("无法发送编辑后的消息：{error}").into()));
            return;
        }
        let Some(mut meta) = self.record.clone() else { return; };
        let (Some(reference), Some(prompts)) = (self.fork_source(), self.fork_prompt_prefix(row)) else { return; };
        let turn = self.codex_fork_turn(row);
        let binary = cx.global::<AgentHost>().get(self.agent).binary.clone();
        let at = item.sent_at;
        let agent = self.agent;
        let mode = self.mode();
        let model = self.model(cx);
        let effort = self.effort(cx);
        let old_stages = store::conversation_store().active_stages(&meta);
        let revision = agent_core::ConversationId::new_v4();
        meta.history_revision = Some(revision);
        meta.fork_mode = Some(mode);
        if let Some(origin) = &mut meta.fork_origin { origin.inherited_turns = origin.inherited_turns.min(prompts.len() - 1); }
        self.message_edit.as_mut().unwrap().pending = true;
        let reduce = cx.reduce_motion();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move {
                let store = store::conversation_store();
                let path = store.active_stages(&meta);
                let (resume, native) = if let Some(turn) = &turn {
                    let program = binary.ok_or_else(|| std::io::Error::other("没有可用的 Codex"))?;
                    agent_codex::fork_before_with_history(&program, &reference, turn, mode)?
                } else {
                    let id = revision.to_string();
                    let destination = path.with_file_name("pi-history.jsonl");
                    let timestamp = chrono::Utc::now().to_rfc3339();
                    let native_prompts = prompts.into_iter().map(|p| p.native.unwrap_or(p.text)).collect::<Vec<_>>();
                    agent_pi::fork_before(&reference, &native_prompts, &destination, &id, &timestamp)?;
                    let resume = NativeResume::Provider { id, path: Some(destination) };
                    let native = agent.adapter().load_history(&resume)?;
                    (resume, native)
                };
                meta.resume = Some(resume);
                meta.updated_at = agent_core::now_ms();
                let mut stages = prefix_stages(StageLog::read_stages(&old_stages), at, turn.as_deref());
                if agent == AgentKind::Codex {
                    stages.push(vec![Record::Import { at: 0, frame: native.clone() }]);
                }
                for records in &stages {
                    if records.is_empty() { continue; }
                    let mut log = StageLog::create(&path)?;
                    for record in records { log.append(record)?; }
                }
                Ok::<_, std::io::Error>(Revision { meta, native, stages })
            }).await;
            let revision = match result {
                Ok(revision) => revision,
                Err(error) => {
                    this.update_in(cx, |session, _, cx| session.fail_message_edit(error, cx)).ok();
                    return;
                }
            };
            if !reduce {
                this.update_in(cx, |session, _, cx| {
                    if let Some(edit) = &mut session.message_edit { edit.leaving = Some(Instant::now()); }
                    cx.notify();
                }).ok();
                cx.background_executor().timer(Duration::from_millis(180)).await;
            }
            this.update_in(cx, |session, _, cx| {
                if let Err(error) = store::conversation_store().update(&revision.meta) {
                    session.fail_message_edit(error, cx);
                    return;
                }
                session.apply_message_revision(revision, mode, model, effort, cx);
                let queue = crate::workspace::Workspace::should_queue_edit(session, cx);
                let draft_files = std::mem::replace(&mut session.draft_attachments, files.clone());
                let accepted = session.submit(text.clone(), Submission::Send, project, queue, cx);
                session.draft_attachments = draft_files;
                if !accepted {
                    cx.emit(SessionEvent::RestoreDraft(attachments::prepare(&text, &files).map_or(text, |(body, _)| body)));
                }
                cx.emit(SessionEvent::Updated);
                cx.notify();
            }).ok();
        }).detach();
    }

    fn fail_message_edit(&mut self, error: std::io::Error, cx: &mut Context<Self>) {
        if let Some(edit) = &mut self.message_edit { edit.pending = false; edit.leaving = None; }
        cx.emit(SessionEvent::Notify(format!("无法编辑重发，原对话未改动：{error}").into()));
        cx.notify();
    }

    fn apply_message_revision(&mut self, revision: Revision, mode: PermissionMode, model: Option<ModelInfo>, effort: Effort, cx: &mut Context<Self>) {
        self.release_if_idle(cx);
        self.resume.clone_from(&revision.meta.resume);
        self.record = Some(revision.meta);
        self.native_observed = true;
        self.modified = Some(SystemTime::now());
        self.message_edit = None;
        self.failures.clear();
        self.plan = None;
        self.pending_plan = None;
        self.search_hit = None;
        self.changed_rows.clear();
        self.appended_rows = 0;
        self.rows.clear();
        self._subscriptions.clear();
        let old_turns = self.team_turns();
        let old_count = self.items.len() + usize::from(self.gate);
        self.grants = Default::default();
        self.card_cache.get_mut().clear();
        self.items.clear();
        self.gate = false;
        self.scroller.update(cx, |scroller, cx| scroller.splice(0..old_count, 0, cx));
        let options = DriverOptions { title: Some(self.title().to_string()), resume: None, mode };
        let mut driver = self.agent.adapter().create_driver(options);
        driver.restore(Some(revision.native), &revision.stages);
        driver.apply(&Record::Setting { at: agent_core::now_ms(), option: ChatOption::Mode(mode) });
        if let Some(model) = model {
            driver.apply(&Record::Setting { at: agent_core::now_ms(), option: ChatOption::Model(model) });
        }
        driver.apply(&Record::Setting { at: agent_core::now_ms(), option: ChatOption::Effort(effort) });
        self.runner = StageRunner::new(driver, self.record.as_ref().map(|meta| store::conversation_store().active_stages(meta)));
        self.sync_rows(None, cx);
        let turns = self.team_turns();
        let mut teams = std::mem::take(&mut self.development_log);
        for (call, old) in old_turns {
            if let Some(&user) = turns.get(&call) && let Some(team) = teams.remove(&old) {
                self.development_log.insert(user, team);
            }
        }
        self.scroller.update(cx, |scroller, cx| scroller.scroll_to_end(cx));
    }
}

fn prefix_stages(mut stages: Vec<Vec<Record>>, at: Option<u64>, turn: Option<&str>) -> Vec<Vec<Record>> {
    for (stage_index, stage) in stages.iter_mut().enumerate() {
        for (record_index, record) in stage.iter_mut().enumerate() {
            match record {
                Record::Import { frame, .. } if turn.is_some() => {
                    if let Some(turns) = frame["turns"].as_array_mut()
                        && let Some(index) = turns.iter().position(|item| item["id"].as_str() == turn)
                    {
                        turns.truncate(index);
                        stage.truncate(record_index + 1);
                        stages.truncate(stage_index + 1);
                        return stages;
                    }
                }
                Record::Out { at: sent, frame } if turn.is_some() && Some(*sent) == at && frame["method"] == "turn/start" => {
                    stage.truncate(record_index);
                    stages.truncate(stage_index + 1);
                    return stages;
                }
                Record::In { frame, .. } if turn.is_none() && at.is_some() && frame["type"] == "message_start"
                    && frame["message"]["role"] == "user" && frame["message"]["timestamp"].as_u64() == at =>
                {
                    stage.truncate(record_index);
                    stages.truncate(stage_index + 1);
                    return stages;
                }
                _ => {}
            }
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pi_revision_cuts_at_timestamp_even_for_repeated_prompts() {
        let user = |at| Record::In { at, frame: json!({"type":"message_start","message":{"role":"user","timestamp":at,"content":"same"}}) };
        let stages = vec![vec![user(1)], vec![user(2), user(3)]];
        assert_eq!(prefix_stages(stages, Some(3), None), vec![vec![user(1)], vec![user(2)]]);
    }

    #[test]
    fn codex_can_edit_an_inherited_turn_after_a_previous_revision() {
        let stage = vec![Record::Import { at: 0, frame: json!({"turns":[{"id":"one"},{"id":"two"},{"id":"three"}]}) }];
        let revised = prefix_stages(vec![stage, vec![Record::Start { at: 3 }]], None, Some("two"));
        assert_eq!(revised, vec![vec![Record::Import { at: 0, frame: json!({"turns":[{"id":"one"}]}) }]]);
    }
}
