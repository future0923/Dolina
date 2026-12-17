//! The bridge waits for at most one short poll. The workspace owns the job.
use super::*;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{fs, io};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Scope {
    room: agent_core::ConversationId,
    agent: String,
    cwd: PathBuf,
    mode: PermissionMode,
}

impl Scope {
    pub(super) fn new(
        room: agent_core::ConversationId,
        agent: AgentKind,
        cwd: PathBuf,
        mode: PermissionMode,
    ) -> Self {
        Self {
            room,
            agent: agent.descriptor().id.into(),
            cwd,
            mode,
        }
    }

    fn matches(&self, s: &Session) -> bool {
        s.conversation_id() == Some(self.room)
            && s.agent.descriptor().id == self.agent
            && s.cwd == self.cwd
            && s.mode() == self.mode
            && s.may_continue_development()
    }

    fn dir(&self) -> PathBuf {
        crate::store::conversation_store()
            .stages(self.room)
            .with_file_name("development-results")
    }

    fn save(&self, id: Uuid, body: String, partial: bool) -> io::Result<()> {
        self.save_in(&self.dir(), id, body, partial)
    }

    fn save_in(
        &self,
        dir: &std::path::Path,
        id: Uuid,
        body: String,
        partial: bool,
    ) -> io::Result<()> {
        // A late write must never recreate a deleted conversation directory.
        if let Err(error) = fs::create_dir(dir)
            && error.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(error);
        }
        let file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(file.as_file(), &(self, id, body))?;
        file.as_file().sync_all()?;
        file.persist(dir.join(format!("{id}.{}", if partial { "partial" } else { "json" })))?;
        Ok(())
    }

    fn read(&self, id: Uuid) -> Result<String, String> {
        self.read_in(&self.dir(), id)
    }

    fn read_in(&self, dir: &std::path::Path, id: Uuid) -> Result<String, String> {
        let file = fs::File::open(dir.join(format!("{id}.json")))
            .or_else(|e| {
                if e.kind() == io::ErrorKind::NotFound {
                    fs::File::open(dir.join(format!("{id}.partial")))
                } else {
                    Err(e)
                }
            })
            .map_err(|_| "未找到本对话的任务结果，任务可能已中断")?;
        let (scope, saved, body): (Self, Uuid, String) =
            serde_json::from_reader(file).map_err(|_| "无法读取任务结果")?;
        if scope != *self || saved != id {
            return Err("任务与当前对话、目录、引擎或权限不匹配".into());
        }
        Ok(body)
    }
}

fn terminal(id: Uuid, result: Result<String, String>) -> String {
    let (status, report) = match result {
        Ok(body) => ("completed", body),
        Err(e) => (
            "incomplete",
            format!("未写入项目。请复核已返回的草稿，只接手未完成部分。\n{e}"),
        ),
    };
    format!("{}\n{report}", json!({"task_id":id,"status":status}))
}

impl Batch {
    pub(super) fn snapshot(&self) -> String {
        let members = (0..self.members.len())
            .map(|i| {
                json!({
                    "member":i+1, "phase":self.progress.last(i).unwrap_or("准备中")
                })
            })
            .collect::<Vec<_>>();
        json!({"task_id":self.id,"status":"running","elapsed_seconds":self.started.elapsed().as_secs(),
            "members":members, "received":self.returned.len(), "drafts":self.proposals.len()+self.format_retry.held.len()}).to_string()
    }

    pub(super) fn checkpoint(&mut self, cx: &mut Context<Workspace>) {
        let (scope, id, mut drafts) = (self.scope.clone(), self.id, self.proposals.clone());
        drafts.extend(self.format_retry.held.clone());
        for (&index, text) in &self.returned {
            if let Ok(proposal) = Proposal::parse(text) {
                drafts.insert(index, proposal);
            }
        }
        if drafts.is_empty() {
            return;
        }
        let previous = self.saving.take();
        self.saving = Some(cx.background_spawn(async move {
            if let Some(previous) = previous {
                previous.await;
            }
            let report = dev::partial_report(&scope.cwd, &drafts);
            if let Err(e) = scope.save(
                id,
                terminal(id, Err(format!("任务中断，仅保留未审查的初稿。{report}"))),
                true,
            ) {
                log::warn!("无法保存开发草稿：{e}");
            }
        }));
    }

    pub(super) fn finish(mut self, result: Result<String, String>, cx: &mut Context<Workspace>) {
        let id = self.id;
        let origin = self.origin.upgrade();
        let valid = origin.as_ref().is_some_and(|s| self.valid(s.read(cx)));
        let waiter = self.waiter.take();
        let saving = self.saving.take();
        let scope = self.scope.clone();
        self.release(valid && result.is_ok(), cx);
        if !valid {
            if let Some((_, reply)) = waiter {
                let _ = reply.send(Err("开发已停止或权限、目录已改变".into()));
            }
            if let Some(origin) = origin {
                origin.update(cx, |s, cx| {
                    if s.development_job == Some(id) {
                        s.development_job = None;
                        cx.notify();
                    }
                });
            }
            return;
        }
        let body = terminal(id, result);
        let saved = body.clone();
        cx.background_spawn(async move {
            if let Some(saving) = saving {
                saving.await;
            }
            if let Err(e) = scope.save(id, saved, false) {
                log::warn!("无法保存开发结果：{e}");
            } else {
                let _ = fs::remove_file(scope.dir().join(format!("{id}.partial")));
            }
        })
        .detach();
        origin.unwrap().update(cx, |s, cx| {
            let delivered = waiter.is_some_and(|(_, reply)| reply.send(Ok(body.clone())).is_ok());
            s.development_result = Some((id, s.agent, s.cwd.clone(), s.mode(), body));
            if delivered && s.state().running {
                s.development_job = None;
            } else {
                s.wake_development(id, cx);
            }
            cx.notify();
        });
    }
}

fn query(args: &serde_json::Value) -> Result<(Uuid, u64), String> {
    let id = args["task_id"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
        .ok_or("无效的 task_id")?;
    let wait = match args.get("wait_seconds") {
        None => 0,
        Some(value) => value
            .as_u64()
            .filter(|w| *w <= 30)
            .ok_or("wait_seconds 必须是 0–30 的整数")?,
    };
    Ok((id, wait))
}

impl Workspace {
    pub(in crate::workspace::crew::calls) fn development_status(
        &mut self,
        origin: Entity<Session>,
        request: &Request,
        cx: &mut Context<Self>,
    ) -> Option<Result<String, String>> {
        let (id, wait) = match query(&request.args) {
            Ok(query) => query,
            Err(e) => return Some(Err(e)),
        };
        let s = origin.read(cx);
        if !s.may_continue_development() {
            return Some(Err("当前会话不支持开发".into()));
        }
        if let Some(batch) = self
            .crew
            .calls
            .teams
            .iter_mut()
            .find(|b| b.id == id && b.origin == origin.downgrade())
        {
            if !batch.valid(s) {
                return Some(Err("开发已停止或权限、目录已改变".into()));
            }
            if wait > 0 && batch.waiter.is_none() {
                batch.waiter = Some((
                    Instant::now() + Duration::from_secs(wait),
                    request.reply.clone(),
                ));
                return None;
            }
            return Some(Ok(batch.snapshot()));
        }
        if let Some((job, agent, cwd, mode, body)) = &s.development_result
            && *job == id
            && *agent == s.agent
            && *cwd == s.cwd
            && *mode == s.mode()
        {
            let result = body.clone();
            if s.development_job == Some(id) {
                origin.update(cx, |s, _| s.development_job = None);
            }
            return Some(Ok(result));
        }
        let Some(room) = s.conversation_id() else {
            return Some(Err("对话尚未就绪".into()));
        };
        let scope = Scope::new(room, s.agent, s.cwd.clone(), s.mode());
        let reader = scope.clone();
        let reply = request.reply.clone();
        let work = cx.background_spawn(async move { reader.read(id) });
        let key = origin.downgrade();
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |_, cx| {
                let valid = key.upgrade().is_some_and(|s| scope.matches(s.read(cx)));
                let _ = reply.send(if valid {
                    result
                } else {
                    Err("对话环境已改变".into())
                });
            });
        })
        .detach();
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recover_only_scoped_drafts_and_prefer_terminal_results() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("results");
        let scope = Scope::new(
            Uuid::new_v4(),
            AgentKind::Codex,
            root.path().into(),
            PermissionMode::AcceptEdits,
        );
        let id = Uuid::new_v4();
        scope
            .save_in(&dir, id, terminal(id, Err("draft".into())), true)
            .unwrap();
        assert!(scope.read_in(&dir, id).unwrap().contains("incomplete"));
        scope
            .save_in(&dir, id, terminal(id, Ok("ready".into())), false)
            .unwrap();
        assert!(scope.read_in(&dir, id).unwrap().contains("completed"));
        for other in [
            Scope {
                room: Uuid::new_v4(),
                ..scope.clone()
            },
            Scope {
                mode: PermissionMode::Bypass,
                ..scope.clone()
            },
            Scope {
                agent: "pi".into(),
                ..scope.clone()
            },
            Scope {
                cwd: dir.clone(),
                ..scope.clone()
            },
        ] {
            assert!(other.read_in(&dir, id).is_err());
        }
        assert!(scope.read_in(&dir, Uuid::new_v4()).is_err());
    }

    #[test]
    fn poll_is_bounded_and_must_name_one_job() {
        let id = Uuid::new_v4();
        assert_eq!(query(&json!({"task_id":id})).unwrap(), (id, 0));
        assert_eq!(
            query(&json!({"task_id":id,"wait_seconds":30})).unwrap(),
            (id, 30)
        );
        for bad in [json!(-1), json!(31), json!(1.1), json!("1"), json!(null)] {
            assert!(query(&json!({"task_id":id,"wait_seconds":bad})).is_err());
        }
        assert!(query(&json!({"task_id":"../../x"})).is_err());
    }
}
