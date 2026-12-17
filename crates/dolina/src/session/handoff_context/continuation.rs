//! Native identity and Dolina phase boundaries are independent. A native
//! transcript may span several phases, but a phase log never spans two.
use super::{Entry, SWITCH, Session};
use crate::agents::AgentKind;
use agent_core::{ConversationMeta, Handoff, HandoffCheckpoint, NativeResume};

pub(in crate::session) fn shared_phase(handoffs: &[Handoff], index: usize) -> bool {
    index
        .checked_sub(1)
        .is_some_and(|i| handoffs[i].resumed_from.is_some())
        || handoffs.iter().any(|h| h.resumed_from == Some(index + 1))
}

impl Session {
    pub(in crate::session) fn handoff_checkpoint(
        &self,
        record: &ConversationMeta,
    ) -> Option<HandoffCheckpoint> {
        if self.recovery_error.is_some()
            || !self.native_observed
            // Imported Pi files and forks may contain turns that have never
            // appeared in a local phase log. Keep native replay for those.
            || (record.handoffs.is_empty() && (record.fork_origin.is_some()
                || record.resume.as_ref()?.import_id(&record.agent) == record.id))
            || self.link.is_some()
            || self.origin_group.is_some()
            || !self.resume.as_ref()?.same_session(record.resume.as_ref()?)
            || record.agent != self.descriptor().id
            || record
                .handoffs
                .last()
                .is_some_and(|h| !h.delivery.as_ref().is_some_and(|d| d.accepted))
        {
            return None;
        }
        let usage = self
            .context_stats()
            .and_then(|s| s.context_usage)
            .unwrap_or_default();
        Some(HandoffCheckpoint {
            revision: record.history_revision,
            tokens: usage.tokens,
            window: usage.context_window,
        })
    }
}

pub(in crate::session) fn returning(
    record: &ConversationMeta,
    target: AgentKind,
) -> Option<(usize, NativeResume)> {
    if record.group.is_some()
        || record.from_group.is_some()
        || record.automation.is_some()
        || !AgentKind::BUILTIN.contains(&target)
    {
        return None;
    }
    // Never reach past an unverified, newer occurrence of the same agent.
    let i = record
        .handoffs
        .iter()
        .rposition(|h| h.from == target.descriptor().id)?;
    let h = &record.handoffs[i];
    let reference = h.resume.as_ref()?;
    if h.checkpoint.as_ref()?.revision != record.history_revision
        || h.archive_hash.is_none()
        || reference.path().is_some_and(|p| !p.is_file())
        || target.adapter().resume_argument(reference).is_err()
    {
        return None;
    }
    Some((i + 1, reference.clone()))
}

pub(super) fn checkpoint(record: &ConversationMeta) -> Result<Option<&HandoffCheckpoint>, String> {
    let Some(phase) = record.handoffs.last().and_then(|h| h.resumed_from) else {
        return Ok(None);
    };
    let verified = phase
        .checked_sub(1)
        .filter(|_| phase < record.handoffs.len())
        .and_then(|i| record.handoffs.get(i))
        .filter(|h| {
            h.from == record.agent
                && h.archive_hash.is_some()
                && h.resume
                    .as_ref()
                    .zip(record.resume.as_ref())
                    .is_some_and(|(a, b)| a.same_session(b))
        })
        .and_then(|h| h.checkpoint.as_ref())
        .filter(|c| c.revision == record.history_revision);
    verified
        .map(Some)
        .ok_or_else(|| "之前的原生会话或分支已变化，未发送交接内容".into())
}

pub(super) fn offset(history: &[Entry], phase: Option<usize>) -> Result<usize, String> {
    match phase {
        None => Ok(0),
        Some(phase) => history
            .iter()
            .position(|e| e.stage == phase && e.kind == SWITCH)
            .ok_or_else(|| "无法确认原生会话的交接边界".into()),
    }
}
