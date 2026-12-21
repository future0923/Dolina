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
                s.answer_approval(id, ApprovalChoice::Deny, None, "本次委派的角色不能改动内容。".into(), cx);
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

    /// Ordinary delegates work in the parent's project. Development members
    /// call inherit_permissions directly and keep only their isolated checkout.
    pub(crate) fn configure_delegate(
        &mut self, parent: &Entity<Session>, role: &crate::crew::Role, cx: &mut Context<Self>,
    ) {
        use crate::crew::Access;
        let source = parent.read(cx);
        if role.access != Access::Input && self.cwd == source.cwd {
            self.extra_dirs.clone_from(&source.extra_dirs);
        }
        if role.access == Access::Inherit {
            self.inherit_permissions(parent, cx);
        }
        self.extension_overrides.memory_off |= !role.memory || parent.read(cx).extension_overrides.memory_off;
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

#[cfg(all(test, feature = "ui-test"))]
#[gpui_kit::test]
fn project_delegation_follows_all_builtin_modes_and_plugin_scope(cx: &mut gpui_kit::TestAppContext) {
    use crate::crew::{Access, Role, call};
    use crate::extensions::plugin_task::{Binding, Scope, Spec};
    let project = tempfile::tempdir().unwrap();
    let cwd = project.path().to_owned();
    let binding = Binding {
        owner: "fixture".into(), alias: "qa".into(),
        spec: Spec { scope: Scope::Tests, server: "service".into(), skill: "qa".into(), placeholder: String::new() },
    };
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(AgentHost::fixture());
        for agent in AgentKind::BUILTIN {
            for mode in agent.descriptor().conversation_modes().map(|entry| entry.mode) {
                let parent = cx.new(|cx| Session::restored_update_draft(cwd.clone(), agent, Some(mode), cx));
                parent.update(cx, |s, _| {
                    assert!(s.supports_delegation());
                    s.extension_overrides.task = Some(binding.clone());
                    s.extension_overrides.memory_off = true;
                    s.extra_dirs = vec![cwd.join("one"), cwd.join("two")];
                    assert!(s.supports_delegation());
                    assert!(!s.may_delegate()); // an idle parent cannot start a call
                });
                for access in [Access::Inherit, Access::Snapshot, Access::Input] {
                    let child = cx.new(|cx| Session::delegate(cwd.clone(), agent, Some(uuid::Uuid::new_v4()), cx));
                    child.update(cx, |s, cx| {
                        s.configure_delegate(&parent, &Role { access, memory: true, ..Role::default() }, cx);
                        assert!(!s.supports_delegation());
                        assert!(s.extension_overrides.memory_off);
                        assert_eq!(s.extra_dirs.is_empty(), access == Access::Input);
                        assert_eq!(s.inherited, access == Access::Inherit);
                        if access == Access::Inherit {
                            assert_eq!(s.mode(), mode);
                            assert_eq!(s.extension_overrides.task.as_ref(), Some(&binding));
                        } else {
                            assert_eq!(s.mode(), crate::group::member_mode(agent));
                        }
                    });
                }
                parent.update(cx, |s, _| {
                    s.extension_overrides.mcp_off.insert(call::SERVER.into());
                    assert!(!s.supports_delegation());
                    s.extension_overrides.mcp_off.clear();
                    s.cwd = store::chats_root().join("chat");
                    assert!(!s.supports_delegation());
                });
            }
        }
    });
}
