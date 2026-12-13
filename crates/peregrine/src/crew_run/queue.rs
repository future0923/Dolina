//! Conversation turns in the shared queue, and the inbox each run's result
//! goes through on its way back to the conversation it came from.
//!
//! A conversation on Pi, Codex or Claude Code takes a session lease in the
//! same database as delegated members, so both count against one set of
//! slots and take turns by project. A turn that cannot start yet waits as a
//! registered entry that is renewed every tick; it takes its slot when the
//! rotation reaches it, and lets go once the conversation is idle again.
//!
//! A run's result is posted as a version. Handing it to the conversation's
//! next message marks it possibly sent; the message going out confirms it.
//! After a restart a possibly sent result is checked against what the
//! conversation actually sent or queued before it is ever handed over again.

use std::path::Path;

use agent_orchestration::{Error, HostReportMove, HostReportState};

use super::*;

/// The owner stage of a conversation's own turns.
pub const CHAT_STAGE: &str = "chat";

/// One conversation's turn: waiting for a slot, or holding one.
#[derive(Clone, Debug)]
pub(super) struct Chat {
    owner: Owner,
    ticket: SessionTicket,
    engine: Engine,
    holding: bool,
}

/// One result version handed to a conversation, with the text it was posted with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportRef {
    pub run: String,
    pub version: u32,
    pub text: String,
}

/// Who a conversation's turn belongs to. A conversation that has no id yet
/// uses the workspace's key, fixed for the turn.
fn chat_owner(key: &str, project: &Path, conversation: Option<String>) -> Owner {
    let project = project.to_string_lossy();
    Owner {
        project: if project.trim().is_empty() { "none".into() } else { project.into_owned() },
        session: conversation.unwrap_or_else(|| format!("draft-{key}")),
        stage: CHAT_STAGE.into(),
        turn: "chat".into(),
    }
}

impl Journal {
    /// Whether a conversation may start a turn now. Read only. A turn that is
    /// waiting must be next in the rotation; others only use what is left
    /// after everyone waiting. Without the database the app's own count decides.
    pub fn chat_can_start(&self, key: &str, project: &Path, conversation: Option<String>, engine: Engine) -> bool {
        let Some(store) = &self.store else { return true };
        let result = match self.chats.get(key) {
            Some(chat) if chat.holding => return true,
            Some(chat) if chat.engine == engine => store.session_can_start(&chat.owner, Some(chat.ticket), engine),
            _ => store.session_can_start(&chat_owner(key, project, conversation), None, engine),
        };
        result.unwrap_or_else(|error| {
            log::warn!("shared queue check failed: {error}");
            !matches!(error, Error::Unauthorized)
        })
    }

    /// Joins the queue for a conversation whose turn is waiting, or renews its place.
    pub fn chat_wait(&mut self, key: &str, project: &Path, conversation: Option<String>, engine: Engine) -> Result<(), Error> {
        let Some(store) = &mut self.store else { return Ok(()) };
        if let Some(chat) = self.chats.get(key) {
            if chat.holding { return Ok(()); }
            if chat.engine == engine {
                return store.enqueue_resume(&chat.owner, chat.ticket, agent_core::now_ms());
            }
            self.chat_end(key)?;
            let Some(store) = &mut self.store else { return Ok(()) };
            return Self::queue_chat(store, &mut self.chats, &mut self.chat_turns, key, project, conversation, engine);
        }
        Self::queue_chat(store, &mut self.chats, &mut self.chat_turns, key, project, conversation, engine)
    }

    fn queue_chat(store: &mut Store, chats: &mut HashMap<String, Chat>, turns: &mut u64, key: &str, project: &Path,
        conversation: Option<String>, engine: Engine) -> Result<(), Error> {
        let owner = chat_owner(key, project, conversation);
        *turns += 1;
        let ticket = store.prepare_session(&owner, &format!("turn-{turns}"), engine)?;
        let chat = Chat { owner, ticket, engine, holding: false };
        if let Err(error) = store.enqueue_resume(&chat.owner, ticket, agent_core::now_ms()) {
            let _ = store.forget_session(&chat.owner, ticket);
            return Err(error);
        }
        chats.insert(key.to_owned(), chat);
        Ok(())
    }

    /// Takes a slot for a conversation that started a turn: its waiting entry
    /// when it had one, otherwise a fresh lease. `Capacity` means the
    /// database has no slot for it; the caller keeps it waiting.
    pub fn chat_begin(&mut self, key: &str, project: &Path, conversation: Option<String>, engine: Engine) -> Result<(), Error> {
        let Some(store) = &mut self.store else { return Ok(()) };
        let now = agent_core::now_ms();
        let waiting = self.chats.get(key).filter(|chat| !chat.holding && chat.engine == engine).cloned();
        if self.chats.get(key).is_some_and(|chat| chat.holding) { return Ok(()); }
        let (owner, permit) = match waiting {
            Some(chat) => {
                let permit = store.resume_session_at(&chat.owner, chat.ticket, now)?;
                (chat.owner, permit)
            }
            None => {
                if self.chats.contains_key(key) { self.chat_end(key)?; }
                let Some(store) = &mut self.store else { return Ok(()) };
                let owner = chat_owner(key, project, conversation);
                self.chat_turns += 1;
                let permit = store.reserve_session_at(&owner, &format!("turn-{}", self.chat_turns), engine, now)?.ok_or(Error::Conflict)?;
                (owner, permit)
            }
        };
        let Some(store) = &mut self.store else { return Ok(()) };
        let ticket = permit.ticket();
        if let Err(error) = store.admit_session(&owner, permit) {
            let _ = store.observe_session(&owner, ticket, SessionEvent::Exited);
            let _ = store.forget_session(&owner, ticket);
            self.chats.remove(key);
            return Err(error);
        }
        self.chats.insert(key.to_owned(), Chat { owner, ticket, engine, holding: true });
        Ok(())
    }

    /// The conversation is idle again, or gone: give the slot back and leave the queue.
    pub fn chat_end(&mut self, key: &str) -> Result<(), Error> {
        let Some(chat) = self.chats.remove(key) else { return Ok(()) };
        let Some(store) = &mut self.store else { return Ok(()) };
        if chat.holding { store.observe_session(&chat.owner, chat.ticket, SessionEvent::Exited)?; }
        store.forget_session(&chat.owner, chat.ticket)
    }

    /// Conversations holding or waiting for a slot.
    pub fn chat_keys(&self) -> Vec<String> { self.chats.keys().cloned().collect() }

    #[cfg(test)]
    pub fn chat_holding(&self, key: &str) -> bool { self.chats.get(key).is_some_and(|chat| chat.holding) }

    /// After a restart no conversation's process is running: every turn lets go.
    pub(super) fn reconcile_chats(&mut self) -> Result<(), String> {
        let Some(store) = &mut self.store else { return Ok(()) };
        let leases = store.stage_leases(CHAT_STAGE).map_err(|error| error.to_string())?;
        for (owner, lease) in leases {
            if !matches!(lease.state, SessionState::Paused | SessionState::Exited) {
                store.observe_session(&owner, lease.ticket, SessionEvent::Exited).map_err(|error| error.to_string())?;
            }
            store.forget_session(&owner, lease.ticket).map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    /// Reads every run's result versions.
    pub(super) fn reconcile_reports(&mut self) -> Result<(), String> {
        let Some(store) = &self.store else { return Ok(()) };
        let mut owners: Vec<Owner> = vec![];
        for owner in self.runs.iter().map(Run::owner) {
            if !owners.contains(&owner) { owners.push(owner); }
        }
        self.reports.clear();
        for owner in owners {
            for report in store.host_reports(&owner).map_err(|error| error.to_string())? {
                self.reports.entry(report.run.clone()).or_default().push(report);
            }
        }
        Ok(())
    }

    /// The latest version of a run's result, as known here.
    pub fn report(&self, id: &str) -> Option<&HostReport> { self.reports.get(id).and_then(|versions| versions.last()) }

    /// Posts the run's current result when it differs from the latest version.
    /// Returns the latest version and its text, or `None` while there is no result.
    pub fn post_report(&mut self, id: &str) -> Result<Option<ReportRef>, Error> {
        let Some(text) = self.run(id).and_then(Run::carry) else { return Ok(None) };
        if let Some(latest) = self.report(id) && latest.matches(&text) {
            return Ok(Some(ReportRef { run: id.to_owned(), version: latest.version, text }));
        }
        // The run's record must be in the database before its result.
        self.save()?;
        let (Some(store), Some(run)) = (&mut self.store, self.runs.iter().find(|run| run.id == id)) else { return Ok(None) };
        let report = store.post_host_report(&run.owner(), id, &text)?;
        let versions = self.reports.entry(id.to_owned()).or_default();
        for older in versions.iter_mut().filter(|older| older.state == HostReportState::Ready) { older.state = HostReportState::Replaced; }
        let version = report.version;
        versions.retain(|known| known.version != version);
        versions.push(report);
        Ok(Some(ReportRef { run: id.to_owned(), version, text }))
    }

    /// Hands a ready version to the conversation's next message.
    pub fn attach(&mut self, report: &ReportRef) -> Result<(), Error> { self.move_report(report, HostReportMove::Attach) }

    /// The message carrying the version went out.
    pub fn confirm(&mut self, report: &ReportRef) -> Result<(), Error> { self.move_report(report, HostReportMove::Confirm) }

    /// The version certainly did not go out: it waits for the conversation again.
    pub fn return_report(&mut self, report: &ReportRef) -> Result<(), Error> { self.move_report(report, HostReportMove::Return) }

    fn move_report(&mut self, report: &ReportRef, step: HostReportMove) -> Result<(), Error> {
        let (Some(store), Some(run)) = (&mut self.store, self.runs.iter().find(|run| run.id == report.run)) else { return Ok(()) };
        let state = store.move_host_report(&run.owner(), &report.run, report.version, &report.text, step)?;
        if let Some(known) = self.reports.get_mut(&report.run).and_then(|versions| versions.iter_mut().find(|known| known.version == report.version)) {
            known.state = state;
        }
        Ok(())
    }
}
