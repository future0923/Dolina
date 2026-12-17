//! An approval stays on the session that owns the provider request. The
//! parent only queues references, since different workers reuse request IDs.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestKey {
    Plugin(u64),
    Approval(u64),
    Dialog(u64),
}

pub(super) struct MemberRequest {
    owner: (String, Entity<Session>),
    key: RequestKey,
}

impl Session {
    fn request_key(&self) -> Option<RequestKey> {
        if let Some(prompt) = self.extension_prompt() {
            return Some(RequestKey::Plugin(prompt.id));
        }
        Some(match self.pending()? {
            Pending::Approval { item_id, .. } => RequestKey::Approval(item_id),
            Pending::Dialog { item_id, .. } => RequestKey::Dialog(item_id),
        })
    }

    pub(crate) fn has_request(&self) -> bool {
        self.request_key().is_some()
    }

    pub(crate) fn request_owner(&self) -> Option<&(String, Entity<Session>)> {
        if self.has_request() {
            None
        } else {
            self.member_requests.front().map(|request| &request.owner)
        }
    }

    pub(crate) fn relay_request(
        &mut self,
        member: &Entity<Session>,
        name: &str,
        pending: bool,
        cx: &mut Context<Self>,
    ) {
        let mut key = pending.then(|| member.read(cx).request_key()).flatten();
        // A read-only delegate may use an engine with only an ask mode.
        // Never turn that fallback into an interactive write grant.
        if !member.read(cx).inherited && let Some(RequestKey::Approval(id)) = key {
            member.update(cx, |s, cx| {
                s.answer_approval(id, ApprovalChoice::Deny, None, "本次委派为只读任务。".into(), cx);
            });
            key = None;
        }
        let index = self.member_requests.iter().position(|r| r.owner.1 == *member);
        match (index, key) {
            (Some(index), Some(key)) if self.member_requests[index].key == key => return,
            (None, None) => return,
            _ => {}
        }
        // A second request can replace the first without an intervening
        // idle frame. Give other waiting members their turn first.
        if let Some(index) = index {
            self.member_requests.remove(index);
        }
        if let Some(key) = key {
            self.member_requests.push_back(MemberRequest {
                owner: (name.to_owned(), member.clone()),
                key,
            });
        }
        cx.emit(SessionEvent::Updated);
        cx.notify();
    }

    pub(crate) fn inherit_permissions(&mut self, parent: &Entity<Session>, cx: &mut Context<Self>) {
        let source = parent.read(cx);
        let Some(mode) = self
            .descriptor()
            .inherited_mode(source.descriptor(), source.mode())
        else {
            return;
        };
        self.inherited = !matches!(mode, PermissionMode::Plan | PermissionMode::ReadOnly);
        let memory_off = self.extension_overrides.memory_off;
        self.extension_overrides = source.extension_overrides.clone();
        self.extension_overrides.memory_off |= memory_off;
        self.set_approval(mode, cx);
    }

    pub(super) fn cancel_member_requests(&mut self, cx: &mut Context<Self>) {
        for request in self.member_requests.drain(..) {
            request.owner.1.update(cx, |s, cx| s.stop(cx));
        }
    }
}
