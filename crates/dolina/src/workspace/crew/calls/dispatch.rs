//! Temporary delegations share the existing session launch and permission path.
//! Only the workspace holds the result stream. No bearer token or task contents
//! are persisted by this queue; the ordinary member transcript remains intact.
use super::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{sync::mpsc, time::Duration};
use uuid::Uuid;

type Answer = Result<String, String>;
const REVOKED: &str = "原会话已停止或权限、范围发生变化，请核实任务进度，勿重复派发";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    request_id: String,
    #[serde(default)]
    after: usize,
    wait_seconds: Option<u64>,
}

struct Waiter {
    after: usize,
    until: Instant,
    reply: mpsc::Sender<Answer>,
}

#[derive(Default)]
struct Stream {
    pending: Vec<(usize, mpsc::Receiver<Answer>)>,
    results: Vec<Value>,
}

impl Stream {
    fn collect(&mut self) {
        self.pending.retain(|(index, channel)| {
            let reply = match channel.try_recv() {
                Ok(answer) => answer,
                Err(mpsc::TryRecvError::Empty) => return true,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Err("成员已断开，请核实执行情况".to_owned())
                }
            };
            let seq = self.results.len() + 1;
            self.results.push(match reply {
                Ok(text) => json!({"seq":seq,"index":index,"result":text}),
                Err(error) => json!({"seq":seq,"index":index,"error":error}),
            });
            false
        });
    }

    fn read(&self, id: &str, after: usize) -> Answer {
        let results = self
            .results
            .get(after..)
            .ok_or("委派游标无效，请核对本轮编号和 next")?;
        let pending: Vec<_> = self.pending.iter().map(|(i, _)| i).collect();
        Ok(
            json!({"request_id":id,"results":results,"next":self.results.len(),"pending":pending})
                .to_string(),
        )
    }
}

pub(super) struct Scope {
    room: Uuid,
    agent: AgentKind,
    mode: PermissionMode,
    cwd: PathBuf,
    dirs: Vec<PathBuf>,
    scope: crate::extensions::Overrides,
}

impl Scope {
    pub(super) fn new(parent: &Session, room: Uuid) -> Self {
        Self {
            room,
            agent: parent.agent,
            mode: parent.mode(),
            cwd: parent.cwd.clone(),
            dirs: parent.extra_dirs.clone(),
            scope: parent.extension_overrides.clone(),
        }
    }

    pub(super) fn valid(&self, parent: &Session, temporary: bool) -> bool {
        parent.is_running()
            && parent.conversation_id() == Some(self.room)
            && parent.mode() == self.mode
            && std::ptr::eq(parent.descriptor(), self.agent.descriptor())
            && parent.cwd == self.cwd
            && !parent.extension_overrides.mcp_off.contains(call::SERVER)
            && (!temporary
                || (parent.may_delegate()
                    && parent.extra_dirs == self.dirs
                    && parent.extension_overrides == self.scope))
    }
}

pub(super) struct Batch {
    origin: WeakEntity<Session>,
    scope: Scope,
    request_id: String,
    // Keep the request ID reserved until the turn ends even after revocation.
    tasks: Option<Vec<String>>,
    stream: Stream,
    waiter: Option<Waiter>,
    _watch: Subscription,
}

impl Batch {
    fn refresh(&mut self, cx: &App) -> bool {
        let origin = self.origin.upgrade();
        let parent = origin.as_ref().map(|session| session.read(cx));
        if self.tasks.is_none() || !parent.is_some_and(|s| self.scope.valid(s, true)) {
            if let Some(w) = self.waiter.take() {
                let _ = w.reply.send(Err(REVOKED.into()));
            }
            self.tasks = None;
            self.stream = Stream::default();
            return parent
                .is_some_and(|s| s.is_running() && s.conversation_id() == Some(self.scope.room));
        }
        self.stream.collect();
        if let Some(w) = &self.waiter
            && (w.until <= Instant::now()
                || w.after != self.stream.results.len()
                || self.stream.pending.is_empty())
        {
            let _ = w.reply.send(self.stream.read(&self.request_id, w.after));
            self.waiter = None;
        }
        true
    }
}

impl Workspace {
    pub(super) fn refresh_dispatches(&mut self, cx: &App) {
        self.crew
            .calls
            .dispatches
            .retain_mut(|batch| batch.refresh(cx));
    }

    pub(super) fn dispatch_request(
        &mut self,
        origin: Entity<Session>,
        request: Request,
        cx: &mut Context<Self>,
    ) {
        self.refresh_dispatches(cx);
        if let Some(result) = self.dispatch(origin, &request, cx) {
            let _ = request.reply.send(result);
        }
    }

    fn dispatch(
        &mut self,
        origin: Entity<Session>,
        request: &Request,
        cx: &mut Context<Self>,
    ) -> Option<Answer> {
        let parent = origin.read(cx);
        let Some(room) = parent.conversation_id().filter(|_| parent.may_delegate()) else {
            return Some(Err("当前会话无法委派".into()));
        };
        let key = origin.downgrade();
        let batches = &mut self.crew.calls.dispatches;
        if request.tool == call::STATUS {
            let Ok(query) = Query::deserialize(&request.args) else {
                return Some(Err(
                    "请提供原 request_id 和可选的 after、wait_seconds".into()
                ));
            };
            let seconds = query.wait_seconds.unwrap_or(30);
            if seconds > 30 {
                return Some(Err("等待时间最多 30 秒".into()));
            }
            let Some(batch) = batches
                .iter_mut()
                .find(|b| b.origin == key && b.request_id == query.request_id)
            else {
                return Some(Err(
                    "本轮没有该委派记录，请核对原会话与编号，勿重复发起已执行的操作".into(),
                ));
            };
            if batch.tasks.is_none() {
                return Some(Err(REVOKED.into()));
            }
            if seconds == 0
                || batch.stream.results.len() != query.after
                || batch.stream.pending.is_empty()
                || batch.waiter.is_some()
            {
                return Some(batch.stream.read(&query.request_id, query.after));
            }
            let delay = Duration::from_secs(seconds);
            batch.waiter = Some(Waiter {
                after: query.after,
                until: Instant::now() + delay,
                reply: request.reply.clone(),
            });
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(delay).await;
                let _ = this.update(cx, |workspace, cx| workspace.refresh_dispatches(cx));
            })
            .detach();
            return None;
        }
        let call::Tasks {
            tasks,
            request_id: Some(request_id),
        } = (match call::tasks(&request.args) {
            Ok(parsed) => parsed,
            Err(error) => return Some(Err(error)),
        })
        else {
            return Some(Err("异步委派需要 request_id".into()));
        };
        if let Some(batch) = batches
            .iter()
            .find(|b| b.origin == key && b.request_id == request_id)
        {
            return Some(match &batch.tasks {
                None => Err(REVOKED.into()),
                Some(original) if *original == tasks => batch.stream.read(&request_id, 0),
                _ => Err("该委派编号已用于其他任务，请核对原任务".into()),
            });
        }
        // Do not evict a receipt then accidentally replay an earlier request.
        if batches.iter().filter(|b| b.origin == key).count() >= 32 {
            return Some(Err("本轮委派记录已满，请收齐已有结果".into()));
        }
        let mut batch = Batch {
            origin: key,
            scope: Scope::new(parent, room),
            request_id,
            tasks: None,
            stream: Stream::default(),
            waiter: None,
            _watch: cx.observe(&origin, |workspace, _, cx| workspace.refresh_dispatches(cx)),
        };
        let batch_id = Uuid::new_v4();
        for (offset, task) in tasks.iter().enumerate() {
            let index = offset + 1;
            let (reply, channel) = mpsc::channel();
            let member = Request {
                conversation: request.conversation.clone(),
                tool: call::DELEGATE.to_owned(),
                reply,
                args: json!({"index":index,"task":task,"batch":batch_id,"count":tasks.len(),"request_id":batch.request_id}),
            };
            if let Some(error) = self.crew_call_start(origin.clone(), &member, cx) {
                origin.update(cx, |s, cx| s.track_delegate(&member.args, None, cx));
                let _ = member.reply.send(error);
            }
            batch.stream.pending.push((index, channel));
        }
        batch.tasks = Some(tasks);
        batch.stream.collect();
        let receipt = batch.stream.read(&batch.request_id, 0);
        self.crew.calls.dispatches.push(batch);
        Some(receipt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "ui-test")]
    #[gpui_kit::test]
    fn retries_attach_to_the_original_batch_and_revocation_ends_waits(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use crate::workspace::ui_tests::{fixture_window, palette_host};
        use agent_core::Record;
        palette_host(cx);
        let dir = tempfile::tempdir().unwrap();
        let (mut window, workspace) = fixture_window(cx, dir.path());
        window.update(|_, cx| {
            let origin = workspace.read(cx).focused_session(cx).unwrap();
            origin.update(cx, |s, cx| {
                assert_eq!(s.agent, AgentKind::Pi);
                s.register_development_fixture();
                s.apply_records_for_test(
                    &[
                        Record::Out {
                            at: 1,
                            frame: json!({"type":"prompt","message":"check"}),
                        },
                        Record::In {
                            at: 2,
                            frame: json!({"type":"agent_start"}),
                        },
                    ],
                    false,
                    cx,
                );
                assert!(s.may_delegate());
            });
            let (slow, first) = mpsc::channel();
            let (fast, second) = mpsc::channel();
            workspace.update(cx, |w, cx| {
                let parent = origin.read(cx);
                w.crew.calls.dispatches.push(Batch {
                    origin: origin.downgrade(),
                    scope: Scope::new(parent, parent.conversation_id().unwrap()),
                    request_id: "check".into(),
                    tasks: Some(vec!["one".into(), "two".into()]),
                    stream: Stream {
                        pending: vec![(1, first), (2, second)],
                        ..Default::default()
                    },
                    waiter: None,
                    _watch: cx.observe(&origin, |w, _, cx| w.refresh_dispatches(cx)),
                });
            });
            let mut invoke = |tool: &str, args: Value| {
                let (reply, channel) = mpsc::channel();
                workspace.update(cx, |w, cx| {
                    w.crew_call(
                        Request {
                            conversation: format!("{:?}", origin.entity_id()),
                            tool: tool.to_owned(),
                            args,
                            reply,
                        },
                        cx,
                    )
                });
                channel
            };
            let retry = invoke(
                call::DELEGATE,
                json!({"request_id":"check","tasks":["one","two"]}),
            );
            let receipt =
                serde_json::from_str::<Value>(&retry.try_recv().unwrap().unwrap()).unwrap();
            assert_eq!(receipt["pending"], json!([1, 2]));
            let conflict = invoke(
                call::DELEGATE,
                json!({"request_id":"check","tasks":["other"]}),
            );
            assert!(conflict.try_recv().unwrap().is_err());
            let bad = invoke(call::STATUS, json!({"request_id":"check","mode":"full"}));
            assert!(bad.try_recv().unwrap().is_err());
            let waiting = invoke(call::STATUS, json!({"request_id":"check"}));
            assert!(matches!(waiting.try_recv(), Err(mpsc::TryRecvError::Empty)));
            fast.send(Ok("done".into())).unwrap();
            let next = invoke(call::STATUS, json!({"request_id":"check","after":1}));
            let partial =
                serde_json::from_str::<Value>(&waiting.try_recv().unwrap().unwrap()).unwrap();
            assert_eq!(partial["pending"], json!([1]));
            assert!(matches!(next.try_recv(), Err(mpsc::TryRecvError::Empty)));
            assert!(workspace.read(cx).crew.calls.live.is_empty());
            origin.update(cx, |s, _| s.extra_dirs.push(dir.path().join("changed")));
            slow.send(Ok("late".into())).unwrap();
            workspace.update(cx, |w, cx| w.refresh_dispatches(cx));
            assert!(next.try_recv().unwrap().is_err());
            origin.update(cx, |s, _| s.extra_dirs.clear());
            workspace.update(cx, |w, cx| {
                let (reply, channel) = mpsc::channel();
                w.crew_call(
                    Request {
                        conversation: format!("{:?}", origin.entity_id()),
                        tool: call::DELEGATE.into(),
                        args: json!({"request_id":"check","tasks":["one","two"]}),
                        reply,
                    },
                    cx,
                );
                assert_eq!(channel.try_recv().unwrap(), Err(REVOKED.into()));
                assert!(w.crew.calls.live.is_empty());
            });
        });
    }

    #[test]
    fn fast_member_is_available_before_the_first_without_consuming_the_receipt() {
        let (a, slow) = mpsc::channel();
        let (b, fast) = mpsc::channel();
        let mut stream = Stream {
            pending: vec![(1, slow), (2, fast)],
            ..Default::default()
        };
        let read = |s: &Stream, after| {
            serde_json::from_str::<Value>(&s.read("check", after).unwrap()).unwrap()
        };
        assert_eq!(read(&stream, 0)["pending"], json!([1, 2]));
        b.send(Ok("result".into())).unwrap();
        stream.collect();
        let first = read(&stream, 0);
        assert_eq!(
            first["results"],
            json!([{"seq":1,"index":2,"result":"result"}])
        );
        assert_eq!(first["pending"], json!([1]));
        assert_eq!(read(&stream, 0), first);
        assert!(stream.read("check", 2).is_err());
        drop(a);
        stream.collect();
        let last = read(&stream, 1);
        assert!(last["results"][0]["error"].is_string());
        assert_eq!(last["pending"], json!([]));
        assert_eq!(read(&stream, 0)["results"].as_array().unwrap().len(), 2);
    }

    #[cfg(all(test, feature = "ui-test"))]
    #[gpui_kit::test]
    fn same_tasks_in_different_async_batches_bind_to_their_own_calls(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use agent_core::Record;
        use serde_json::json;
        crate::workspace::ui_tests::palette_host(cx);
        let dir = tempfile::tempdir().unwrap();
        cx.update(|cx| {
        let parent = cx.new(|cx| Session::restored_update_draft(dir.path().into(), AgentKind::Pi, None, cx));
        let members = ["a","b"].map(|_| cx.new(|cx| Session::delegate(dir.path().into(), AgentKind::Pi, None, cx)));
        parent.update(cx, |s,cx| {
            let tool = |id:&str| Record::In { at:2, frame:json!({
                "type":"tool_execution_start","toolCallId":id,"toolName":"mcp__dolina_crew__delegate_tasks",
                "args":{"tasks":["check"],"request_id":id}
            })};
            s.apply_records_for_test(&[
                Record::Out { at:1, frame:json!({"type":"prompt","message":"检查项目"}) },
                Record::In { at:1, frame:json!({"type":"agent_start"}) },
                tool("a"),tool("b"),
            ],false,cx);
            for (i,id) in ["a","b"].into_iter().enumerate() {
                s.track_delegate(&json!({"batch":uuid::Uuid::new_v4(),"count":1,"index":1,"task":"check","request_id":id}),
                    Some(members[i].clone()),cx);
            }
            assert_eq!(s.development_log.len(),2);
            for (team, member) in s.development_log.values().zip(&members) {
                assert_eq!(team.members.as_slice(), std::slice::from_ref(member));
            }
        });
    });
    }
}
