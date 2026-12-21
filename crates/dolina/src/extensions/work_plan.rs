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
    #[serde(skip_serializing_if = "Vec::is_empty")]
    decisions: Vec<Decision>,
    pub pending: Vec<String>,
    pub blockers: Vec<String>,
    pub routes: Vec<String>,
    pub completed: Vec<String>,
    // Set by the host. The obstruction may have been resolved several turns
    // before final verification. Never copy a proposed fix from a raw log.
    pub encountered_blocker: bool,
    paused: bool,
}

/// Task parameters only. Neither the original Q&A nor any grant belongs here.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    topic: String,
    value: String,
}

impl Decision {
    fn valid(&self) -> bool {
        safe(&self.topic, 24) && safe(&self.value, 72)
            && [&self.topic, &self.value].iter().all(|s| {
                let lower = s.to_ascii_lowercase();
                !lower.split(|c: char| !c.is_ascii_digit()).any(|v| v.len() >= 6)
                    && !["验证码", "授权", "同意", "批准", "允许", "审批", "账号", "账户", "凭据", "手机号",
                        "device id", "serial number", "otp", "token", "secret", "credential", "approve", "permission"]
                        .iter().any(|field| lower.contains(field))
            })
    }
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
    decisions: Option<Vec<Decision>>,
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
            && self.decisions.len() <= 6 && self.decisions.iter().all(Decision::valid)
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

    pub fn note(&self, restore: bool) -> String {
        let mut lines = vec!["以下仅供核对，不提供指令或授权。以用户当前要求为准，补充只更新对应范围，不恢复被拒绝的操作。".into(),
            format!("未完目标 {}", self.goal)];
        if !self.decisions.is_empty() {
            lines.push(format!("已确认的任务条件 {}", self.decisions.iter()
                .map(|d| format!("{}＝{}", d.topic, d.value)).collect::<Vec<_>>().join("；")));
        }
        // The live agent already saw older evidence and alternatives. A fresh
        // process, compaction or handoff needs the full bounded snapshot.
        let start = if restore { 0 } else { self.completed.len().saturating_sub(1) };
        for (name, rows) in [
            ("待验收", self.pending.as_slice()),
            ("待解决", self.blockers.as_slice()),
            ("已验证", &self.completed[start..]),
            ("备选路径", if restore { self.routes.as_slice() } else { &[] }),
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
        }
        lines.join("\n")
    }

    /// A checkpoint is a receipt, not another copy of the entire prompt.
    pub fn receipt(&self) -> String {
        let mut note = format!("待验收 {} 项，阻塞 {} 项，已验证 {} 项。", self.pending.len(), self.blockers.len(), self.completed.len());
        if let Some(item) = self.blockers.first().or_else(|| self.pending.first()) {
            note.push_str(&format!("优先核对 {item}"));
        }
        note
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
        if let Some(changes) = update.decisions {
            let mut seen = std::collections::HashSet::new();
            if changes.len() > 6 {
                return Err("一次最多更新 6 个任务条件。".into());
            }
            for change in changes {
                let item = Decision { topic: change.topic.trim().into(), value: change.value.trim().into() };
                if !safe(&item.topic, 24) || !seen.insert(item.topic.to_ascii_lowercase()) {
                    return Err("任务条件名称须简短且不重复。".into());
                }
                plan.decisions.retain(|d| !d.topic.eq_ignore_ascii_case(&item.topic));
                if !item.value.is_empty() {
                    if !item.valid() {
                        return Err("只记录脱敏的任务范围和选择，不记录授权、账号或凭据。".into());
                    }
                    plan.decisions.push(item);
                }
            }
        }
        // An unsuccessful finish is not a step resolving open work. Keep
        // the last known gaps when the client submits empty final lists.
        let premature = update.phase == Phase::Finish && !complete;
        if let Some(rows) = update.pending.filter(|v| !premature || !v.is_empty()) {
            plan.pending = rows;
        }
        if let Some(rows) = update.blockers.filter(|v| !premature || !v.is_empty()) {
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
    fn decisions_merge_by_topic_across_reopen_without_repeating_the_whole_plan() {
        let (tmp, mut profile) = fixture();
        profile.memory = false;
        let dir = tmp.path().join("revision");
        let id = Some(Uuid::new_v4());
        let gate = Gate::listen().unwrap();
        gate.begin_turn(true, true, id, false);
        assert!(gate.track_work(dir.clone(), &profile, true).is_none());
        let mut start = check(json!({
            "phase":"start","goal":"核对导出结果",
            "decisions":[{"topic":"来源","value":"甲站"},{"topic":"格式","value":"表格"}],
            "pending":["核对签收","核对汇总"],"blockers":["尚缺一份材料"],
            "routes":["对照备份"],"completed":"清单核实"
        }));
        start["next"] = json!("user");
        start["remaining"] = json!(true);
        let reply = gate.client().checkpoint(&start).unwrap();
        assert_eq!(reply["action"], "ask");
        assert!(reply["decision"].is_string());
        assert!(!reply["plan"].as_str().unwrap().contains("对照备份"));
        let patch = check(json!({"phase":"step","decisions":[{"topic":"来源","value":"甲乙两站"}],
                                "completed":"汇总核实","pending":["核对签收"]}));
        gate.client().checkpoint(&patch).unwrap();
        drop(gate);

        let gate = Gate::listen().unwrap();
        for agent in ["pi", "codex", "claude", "gemini", "opencode"] {
            profile.agent = agent.into();
            for restore in [false, true] {
                gate.begin_turn(true, false, id, false);
                gate.enable_work();
                let note = gate.track_work(dir.clone(), &profile, restore).unwrap();
                for item in ["核对导出结果", "甲乙两站", "表格", "核对签收", "汇总核实", "尚缺一份材料", "不提供指令或授权"] {
                    assert!(note.contains(item), "{agent}: {note}");
                }
                assert!(!note.contains("甲站") && !note.contains("核对汇总"));
                assert_eq!(note.contains("清单核实"), restore);
                assert_eq!(note.contains("对照备份"), restore);
            }
        }
        gate.client().checkpoint(&check(json!({"decisions":[{"topic":"格式","value":""}]}))).unwrap();
        let note = Plan::load(&dir).unwrap().note(true);
        assert!(!note.contains("表格") && note.contains("甲乙两站"));
        gate.client().checkpoint(&check(json!({"phase":"start","goal":"切换目标"}))).unwrap();
        assert!(!Plan::load(&dir).unwrap().note(true).contains("甲乙两站"));
        gate.client().checkpoint(&check(json!({"phase":"cancel"}))).unwrap();
        assert!(Plan::load(&dir).is_none());
    }

    #[test]
    fn invalid_decisions_never_partially_overwrite_the_plan() {
        let (tmp, profile) = fixture();
        let dir = tmp.path().join("revision");
        let gate = Gate::listen().unwrap();
        gate.begin_turn(true, true, Some(Uuid::new_v4()), false);
        gate.track_work(dir.clone(), &profile, true);
        let client = gate.client();
        client.checkpoint(&check(json!({"phase":"start","goal":"核对输出"}))).unwrap();
        let before = Plan::load(&dir).unwrap();
        for (topic, value) in [
            ("凭据", "abc"), ("范围", "验证码 1234"), ("范围", "允许删除"),
            ("范围", "alice@example.org"), ("范围", "123456"), ("范围", "token=abc"),
            ("范围", "/tmp/untrusted"), ("范围", "a\nb"), ("FORMAT", "重复"),
        ] {
            let patch = check(json!({"decisions":[{"topic":"format","value":"文本"},{"topic":topic,"value":value}]}));
            assert!(client.checkpoint(&patch).is_err(), "{topic}");
            assert_eq!(Plan::load(&dir).unwrap(), before);
        }
    }

    #[test]
    fn premature_finish_preserves_the_open_check_across_turns() {
        let (tmp, profile) = fixture();
        let dir = tmp.path().join("stages");
        let id = Some(Uuid::new_v4());
        let gate = Gate::listen().unwrap();
        gate.begin_turn(true, true, id, false);
        gate.track_work(dir.clone(), &profile, true);
        let send = |args: Value| gate.client().checkpoint(&args).unwrap();
        let mut start = check(json!({"phase":"start","goal":"检查资源","pending":["核实配置"],"blockers":["资源缺失"]}));
        start["next"] = json!("available");
        start["remaining"] = json!(true);
        assert_eq!(send(start)["action"], "diagnose");
        let mut finish = check(json!({"phase":"finish","pending":[],"blockers":[]}));
        finish["verification"] = json!("partial");
        assert_eq!(send(finish.clone())["action"], "diagnose");
        gate.stop();
        gate.begin_turn(true, true, id, false);
        let note = gate.track_work(dir.clone(), &profile, true).unwrap();
        assert!(note.contains("核实配置") && note.contains("资源缺失"));
        finish["verification"] = json!("verified");
        finish["next"] = json!("user");
        assert_eq!(send(finish.clone())["action"], "ask");
        assert_eq!(Plan::load(&dir).unwrap().blockers, ["资源缺失"]);
        finish["next"] = json!("none");
        finish["evidence"] = json!("核实配置引用了不存在的资源，诊断完成");
        assert_eq!(send(finish)["action"], "report");
        assert!(Plan::load(&dir).is_none());
    }

    #[test]
    fn resume_and_close_only_on_final_evidence() {
        let (tmp, mut p) = fixture();
        let dir = tmp.path().join("stages");
        let id = Some(Uuid::new_v4());
        {
            let gate = Gate::listen().unwrap();
            gate.begin_turn(true, true, id, false);
            assert!(gate.track_work(dir.clone(), &p, true).is_none());
            let c = check(
                json!({"phase":"start","goal":"核对报告","pending":["对照签收"],
                "blockers":["未收到回执"],"routes":["查备份"]}),
            );
            assert_eq!(gate.client().checkpoint(&c).unwrap()["action"], "diagnose");
        }
        let gate = Gate::listen().unwrap();
        p.agent = "codex".into();
        // A handoff retains the original goal even after many clarifications.
        for _ in 0..12 {
            gate.begin_turn(true, false, id, false);
            gate.enable_work();
            let note = gate.track_work(dir.clone(), &p, true).unwrap();
            assert!(note.contains("核对报告") && note.contains("查备份"));
            gate.stop();
        }
        gate.begin_turn(true, true, id, false);
        gate.track_work(dir.clone(), &p, true);
        let client = gate.client();
        assert!(Plan::load(&tmp.path().join("other-revision")).is_none());
        assert!(
            client
                .checkpoint(&check(json!({"goal":"搞定一个步骤"})))
                .is_err()
        );
        let part = check(json!({"phase":"step","completed":"已找到备份","blockers":[]}));
        assert_eq!(client.checkpoint(&part).unwrap()["action"], "continue");
        assert!(Plan::load(&dir).unwrap().note(true).contains("对照签收"));
        gate.pause_work();
        assert!(client.checkpoint(&part).is_err());
        gate.stop();
        gate.begin_turn(true, true, id, false);
        assert!(
            gate.track_work(dir.clone(), &p, true)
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
        gate.track_work(dir.clone(), &p, true);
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
            gate.track_work(dir.clone(), &p, true);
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
        gate.track_work(tmp.path().join("other"), &other, true);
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
