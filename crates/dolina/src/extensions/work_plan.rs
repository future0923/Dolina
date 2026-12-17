//! Host-owned continuity. An agent supplies short descriptions, never a path,
//! permission, command to run, or a conversation/project identifier.
use super::{Result, memory, work_context};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub(crate) struct Profile {
    pub root: PathBuf,
    pub project: PathBuf,
    pub agent: String,
    pub memory: bool,
    pub extra: Vec<PathBuf>,
}

#[derive(Default, Deserialize, Serialize, Clone, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Plan {
    pub goal: String,
    pub pending: Vec<String>,
    pub blockers: Vec<String>,
    pub routes: Vec<String>,
    pub completed: Vec<String>,
    // Set by the host. The obstruction may have been resolved several turns
    // before final verification. Never copy a proposed fix from a raw log.
    pub encountered_blocker: bool,
    paused: bool,
}

#[derive(Deserialize, Default, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Phase {
    Start,
    #[default]
    Step,
    Finish,
    Cancel,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Lesson {
    category: Category,
    condition: String,
    method: String,
    pub(super) proof: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Category {
    Environment,
    Run,
    Test,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct Update {
    #[serde(default)]
    pub phase: Phase,
    goal: Option<String>,
    pending: Option<Vec<String>>,
    blockers: Option<Vec<String>>,
    routes: Option<Vec<String>>,
    completed: Option<String>,
}

fn safe(s: &str, limit: usize) -> bool {
    let lower = s.to_ascii_lowercase();
    let opaque = s
        .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '/' | '=')))
        .any(|w| {
            w.len() >= 32 && (w.chars().any(|c| c.is_ascii_digit()) || w.contains(['+', '/', '=']))
        });
    if opaque || s.contains(['\\', '`', '|', '$', ';']) {
        return false;
    }
    !s.trim().is_empty()
        && s.chars().count() <= limit
        && !s.chars().any(char::is_control)
        && !super::distill::looks_sensitive(s)
        && ![
            "token=",
            "token:",
            "secret=",
            "secret:",
            "authorization:",
            "://",
            ".p12",
            "sk-",
            "-----begin",
            "/users/",
            "/home/",
            "/private/",
            "/tmp/",
            "cookie:",
            "private key",
            "ssh-",
            "udid=",
            "udid:",
            "cookie：",
            "secret：",
            "token：",
            "authorization=",
            "authorization：",
            "私钥：",
            "私钥=",
            "token ",
            "api-key",
            "secret ",
            "cookie=",
            "私钥内容",
            "口令",
            "@",
        ]
        .iter()
        .any(|v| lower.contains(v))
}

impl Plan {
    fn valid(&self) -> bool {
        safe(&self.goal, 180)
            && [&self.pending, &self.blockers, &self.routes, &self.completed]
                .into_iter()
                .all(|rows| rows.len() <= 6 && rows.iter().all(|s| safe(s, 100)))
    }

    pub fn load(dir: &Path) -> Option<Self> {
        let path = dir.join("work.json");
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file() || meta.len() > 16 * 1024 {
            return None;
        }
        super::read_json::<Option<Self>>(&path)
            .ok()??
            .filter(Self::valid)
    }

    pub fn note(&self) -> String {
        let mut lines = vec![format!("未完目标 {}", self.goal)];
        for (name, rows) in [
            ("待验收", &self.pending),
            ("待解决", &self.blockers),
            ("备选路径", &self.routes),
            ("已验证", &self.completed),
        ] {
            if !rows.is_empty() {
                lines.push(format!("{name} {}", rows.join("；")));
            }
        }
        if self.paused {
            lines.insert(
                0,
                "用户已停止此任务。只有用户明确要求继续时才恢复，先重新核对操作权限。".into(),
            );
        } else if self.encountered_blocker {
            lines.push("若解决了上述阻塞，复核哪种方法在本项目下次还能用。".into());
        }
        lines.push("以上只供核对，当前用户要求优先。若仍在继续，条件改变后复查阻塞，解决子步骤后回到待验收项。不要恢复已拒绝或暂停的操作。".into());
        lines.join("\n")
    }
}

pub(super) struct Journal {
    pub dir: PathBuf,
    pub plan: Option<Plan>,
    pub profile: Profile,
    pub session: String,
}

impl Journal {
    pub fn pause(&mut self) -> Result<()> {
        if let Some(plan) = &mut self.plan
            && !plan.paused
        {
            plan.paused = true;
            super::write_json(&self.dir.join("work.json"), plan)?;
        }
        Ok(())
    }

    pub fn update(&mut self, update: Update, complete: bool, verified: bool) -> Result<()> {
        let mut plan = if update.phase == Phase::Start {
            Plan::default()
        } else {
            self.plan.clone().unwrap_or_default()
        };
        if update.phase == Phase::Cancel {
            return self.clear();
        }
        // A one-shot delivery may report its final result without a preceding start.
        if self.plan.is_none()
            && update.phase == Phase::Finish
            && update.goal.is_none()
            && complete
            && update.pending.as_ref().is_none_or(Vec::is_empty)
            && update.blockers.as_ref().is_none_or(Vec::is_empty)
        {
            return Ok(());
        }
        plan.paused = false;
        if let Some(goal) = update.goal {
            if !plan.goal.is_empty() && plan.goal != goal {
                return Err("子步骤不能改写未完目标。用户明确换任务时再用 start。".into());
            }
            plan.goal = goal;
        }
        if let Some(rows) = update.pending {
            plan.pending = rows;
        }
        if let Some(rows) = update.blockers {
            plan.encountered_blocker |= !rows.is_empty();
            plan.blockers = rows;
        }
        if let Some(rows) = update.routes {
            plan.routes = rows;
        }
        if !plan.valid() {
            return Err("需要简短、脱敏的最终目标和步骤，不要写入凭据或路径。".into());
        }
        if let Some(item) = update.completed {
            if !verified || !safe(&item, 100) {
                return Err("已完成项必须提供简短的实际验证证据".into());
            }
            if !plan.completed.contains(&item) {
                plan.completed.push(item);
            }
            if plan.completed.len() > 6 {
                plan.completed.remove(0);
            }
        }
        if update.phase == Phase::Finish
            && complete
            && plan.pending.is_empty()
            && plan.blockers.is_empty()
        {
            return self.clear();
        }
        if self.plan.as_ref() != Some(&plan) {
            super::write_json(&self.dir.join("work.json"), &plan)?;
            self.plan = Some(plan);
        }
        Ok(())
    }

    fn clear(&mut self) -> Result<()> {
        super::write_json(&self.dir.join("work.json"), &Option::<Plan>::None)?;
        self.plan = None;
        Ok(())
    }
}

pub(super) struct Save {
    pub profile: Profile,
    pub session: String,
    pub lesson: Lesson,
}

impl Save {
    // The agent supplies the proof. Free-form tool output is never promoted.
    pub fn remember(self, active: impl FnOnce() -> bool) -> Result<&'static str> {
        let p = &self.profile;
        let lesson = self.lesson;
        if !p.memory || !super::Library::load(&p.root)?.memory {
            return Ok("本次未启用项目记忆");
        }
        let parts = [&lesson.condition, &lesson.method, &lesson.proof];
        if !parts
            .iter()
            .all(|s| safe(s, 120) && !s.split_whitespace().any(|w| w.len() > 24 && w.is_ascii()))
        {
            return Err("项目经验仅接受脱敏条件、方法和验证结果".into());
        }
        let (tag, kind) = match lesson.category {
            Category::Environment => ("environment", "环境"),
            Category::Run => ("run", "运行"),
            Category::Test => ("test", "测试"),
        };
        let input = memory::Input {
            text: Some(format!(
                "{kind} · {}。{}。验证结果 {}",
                lesson.condition, lesson.method, lesson.proof
            )),
            kind: Some("procedure".into()),
            scope: Some(memory::MemoryScope::project(&p.project)),
            tags: Some(vec!["project-lesson".into(), tag.into()]),
            ..Default::default()
        };
        let source = memory::Source {
            session: self.session,
            agent: p.agent.clone(),
            dir: p.project.display().to_string(),
            environment: work_context::workspace_fingerprint(&p.project, &p.extra),
            ..Default::default()
        };
        Ok(
            match memory::save_guarded(&p.root, input, memory::FROM_AGENT, Some(source), active)? {
                memory::Saved::Skipped => "已忽略，不恢复已移除的经验",
                _ => "已保存到当前项目，复用前需重验",
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions::approval::Gate;
    use serde_json::{Value, json};
    use uuid::Uuid;

    fn fixture() -> (tempfile::TempDir, Profile) {
        let tmp = tempfile::tempdir().unwrap();
        let profile = Profile {
            root: tmp.path().join("host"),
            project: tmp.path().join("project"),
            extra: vec![tmp.path().join("side")],
            agent: "pi".into(),
            memory: true,
        };
        for path in [&profile.root, &profile.project, &profile.extra[0]] {
            std::fs::create_dir(path).unwrap();
        }
        (tmp, profile)
    }

    fn check(plan: Value) -> Value {
        json!({"attempt":"查看输出", "verification":"verified","evidence":"实测一致",
            "remaining":false,"next":"none","plan":plan})
    }

    #[test]
    fn resume_and_close_only_on_final_evidence() {
        let (tmp, mut p) = fixture();
        let dir = tmp.path().join("stages");
        let id = Some(Uuid::new_v4());
        {
            let gate = Gate::listen().unwrap();
            gate.begin_turn(true, true, id, false);
            assert!(gate.track_work(dir.clone(), &p).is_none());
            let c = check(
                json!({"phase":"start","goal":"核对报告","pending":["对照签收"],
                "blockers":["未收到回执"],"routes":["查备份"]}),
            );
            assert_eq!(gate.client().checkpoint(&c).unwrap()["action"], "continue");
        }
        let gate = Gate::listen().unwrap();
        p.agent = "codex".into();
        // A handoff retains the original goal even after many clarifications.
        for _ in 0..12 {
            gate.begin_turn(true, false, id, false);
            gate.enable_work();
            let note = gate.track_work(dir.clone(), &p).unwrap();
            assert!(note.contains("核对报告") && note.contains("查备份"));
            gate.stop();
        }
        gate.begin_turn(true, true, id, false);
        gate.track_work(dir.clone(), &p);
        let client = gate.client();
        assert!(Plan::load(&tmp.path().join("other-revision")).is_none());
        assert!(
            client
                .checkpoint(&check(json!({"goal":"搞定一个步骤"})))
                .is_err()
        );
        let part = check(json!({"phase":"step","completed":"已找到备份","blockers":[]}));
        assert_eq!(client.checkpoint(&part).unwrap()["action"], "continue");
        assert!(Plan::load(&dir).unwrap().note().contains("对照签收"));
        gate.pause_work();
        assert!(client.checkpoint(&part).is_err());
        gate.stop();
        gate.begin_turn(true, true, id, false);
        assert!(
            gate.track_work(dir.clone(), &p)
                .unwrap()
                .contains("用户已停止")
        );
        let mut finish = check(json!({"phase":"finish"}));
        assert_ne!(client.checkpoint(&finish).unwrap()["action"], "report");
        finish["plan"]["pending"] = json!([]);
        for state in ["not_required", "failed", "partial", "not_run"] {
            finish["verification"] = json!(state);
            assert_ne!(client.checkpoint(&finish).unwrap()["action"], "report");
            assert!(Plan::load(&dir).is_some());
        }
        finish["verification"] = json!("verified");
        let reply = client.checkpoint(&finish).unwrap();
        assert_eq!(reply["action"], "report");
        assert!(reply["experience"].is_string());
        assert!(Plan::load(&dir).is_none());
    }

    #[test]
    fn cancel_replace_and_sensitive_plans() {
        let (tmp, p) = fixture();
        let dir = tmp.path().join("stages");
        let gate = Gate::listen().unwrap();
        gate.begin_turn(true, true, Some(Uuid::new_v4()), false);
        gate.track_work(dir.clone(), &p);
        let client = gate.client();
        for goal in ["检查材料", "归档报告"] {
            client
                .checkpoint(&check(json!({"phase":"start","goal":goal})))
                .unwrap();
            assert_eq!(Plan::load(&dir).unwrap().goal, goal);
        }
        for plan in [
            json!({"phase":"step","routes":["token=secret"]}),
            json!({"pending":["/Users/example/key.p12"]}),
            json!({"phase":"start","goal":"新目标","project":"outside"}),
            json!({"blockers":vec!["a";7]}),
        ] {
            assert!(client.checkpoint(&check(plan)).is_err());
        }
        assert_eq!(Plan::load(&dir).unwrap().goal, "归档报告");
        assert_eq!(
            client
                .checkpoint(&check(json!({"phase":"cancel"})))
                .unwrap()["action"],
            "stop"
        );
        assert!(Plan::load(&dir).is_none());
    }

    #[test]
    fn lessons_require_proof_and_respect_scope_disabled_and_deletion() {
        let (tmp, mut p) = fixture();
        let gate = Gate::listen().unwrap();
        let id = Some(Uuid::new_v4());
        let dir = tmp.path().join("stages");
        let client = gate.client();
        let mut c = check(Value::Null);
        c["lesson"] = json!({"category":"run","condition":"主入口缺失","method":"查询备用发布目录","proof":"实测一致"});
        for enabled in [false, true] {
            p.memory = enabled;
            gate.begin_turn(true, true, id, false);
            gate.track_work(dir.clone(), &p);
            if !enabled {
                client.checkpoint(&c).unwrap();
            }
        }
        for v in ["failed", "not_run", "not_required", "partial"] {
            let mut bad = c.clone();
            bad["verification"] = json!(v);
            bad["remaining"] = json!(true);
            bad["evidence"] = json!("未执行");
            client.checkpoint(&bad).unwrap();
        }
        let mut bad = c.clone();
        bad["lesson"]["method"] = json!("password=do-not-store");
        client.checkpoint(&bad).unwrap();
        assert!(memory::memories(&p.root).unwrap().is_empty());
        for category in ["run", "environment", "test"] {
            c["lesson"]["category"] = json!(category);
            if category == "test" {
                c["verification"] = json!("partial");
                c["remaining"] = json!(true);
            }
            client.checkpoint(&c).unwrap();
        }
        let all = memory::memories(&p.root).unwrap();
        assert_eq!(all.len(), 3);
        assert!(work_context::lessons(&p.root, &p.extra[0]).is_none());
        let read = || work_context::workspace_lessons(&p.root, &p.project, &p.extra).unwrap();
        assert!(read().contains("核对当前工具链"));
        std::fs::write(p.extra[0].join("Cargo.lock"), "changed").unwrap();
        assert!(read().contains("环境已变"));
        let test = all
            .iter()
            .find(|m| m.tags.iter().any(|t| t == "test"))
            .unwrap();
        memory::remove(&p.root, std::slice::from_ref(&test.id)).unwrap();
        assert!(
            client.checkpoint(&c).unwrap()["lesson"]
                .as_str()
                .unwrap()
                .contains("已忽略")
        );
        let mut other = p.clone();
        other.project = tmp.path().join("another/project");
        std::fs::create_dir_all(&other.project).unwrap();
        gate.begin_turn(true, true, id, false);
        gate.track_work(tmp.path().join("other"), &other);
        assert!(
            client.checkpoint(&c).unwrap()["lesson"]
                .as_str()
                .unwrap()
                .contains("已保存")
        );
        assert!(!read().contains("测试 ·"));
    }

    #[test]
    fn preflight_is_bounded_to_authorized_roots_and_never_copies_content() {
        let (_tmp, p) = fixture();
        std::fs::write(p.project.join("pyproject.toml"), "private-value").unwrap();
        std::fs::write(p.extra[0].join("package.json"), "private-value").unwrap();
        std::fs::create_dir(p.extra[0].join("Hidden.xcworkspace")).unwrap();
        let note = work_context::preflight(&p.project, &p.extra).unwrap();
        for kind in ["Python", "Node", "Xcode Workspace"] {
            assert!(note.contains(kind));
        }
        assert!(!note.contains("private-value") && !note.contains("Hidden"));
        assert!(
            !work_context::preflight(&p.project, &[])
                .unwrap()
                .contains("Node")
        );
    }
}
