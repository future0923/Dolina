//! Local Git, a disposable SQLite store and an offline Pi protocol simulation.
#![cfg(unix)]
#[path = "support/project_cases.rs"]
mod cases;
mod common;
#[cfg(target_os = "macos")]
#[path = "support/sandbox_review.rs"]
mod sandbox_review;
#[path = "support/signatures.rs"]
mod signatures;
use std::{cell::Cell, fs, process::Command, time::Duration, vec::IntoIter};

use agent_orchestration::{WorkerEvent::*, *};
use serde_json::json;
use tempfile::TempDir;
use uuid::Uuid;

const EXPIRES: u64 = 100_000;
const DEST: &str = "local-route";

struct Case {
    dir: TempDir,
    files: ProjectFiles,
    owner: Owner,
    plan: Bundle,
    ctx: Context,
    now: Cell<u64>,
}

impl Case {
    fn new() -> Result<Self> {
        Self::fixture(None)
    }

    fn fixture(script: Option<&str>) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("source");
        fs::create_dir(&root)?;
        let (owner, mut plan, mut ctx) = common::setup();
        plan.workflow.tasks.truncate(1);
        plan.workflow.finish.after = vec!["check-req".into()];
        if let Some(script) = script {
            ctx.inputs.insert("requirements".into(), script.into());
        }
        let mut paths = std::collections::BTreeMap::new();
        for name in ["requirements", "patch", "tests"] {
            let path = format!("{name}.txt");
            fs::write(root.join(&path), &ctx.inputs[name])?;
            paths.insert(name.to_owned(), path);
        }
        for args in [
            vec!["init", "-q", "--template="],
            vec!["add", "."],
            vec!["commit", "-qm", "base"],
        ] {
            let out = Command::new("/usr/bin/git")
                .current_dir(&root)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_ATTR_NOSYSTEM", "1")
                .env("GIT_CEILING_DIRECTORIES", dir.path().canonicalize()?)
                .args([
                    "-c",
                    "core.hooksPath=/dev/null",
                    "-c",
                    "user.name=test",
                    "-c",
                    "user.email=test@example.invalid",
                ])
                .args(args)
                .output()?;
            assert!(out.status.success());
        }
        let files = ProjectFiles::read(root, paths)?;
        ctx.inputs = files.inputs();
        Ok(Self {
            dir,
            files,
            owner,
            plan,
            ctx,
            now: Cell::new(3),
        })
    }

    fn open(&self) -> Result<Store> {
        Store::open(self.dir.path().join("queue.sqlite"))
    }

    fn claim(&self, db: &mut Store, op: &str) -> Result<Dispatch> {
        let run = db.start(&self.owner, op, &self.plan, &self.ctx, 1)?;
        db.claim(&self.owner, run, &self.ctx, 2)?
            .pop()
            .ok_or(Error::State)
    }

    fn worker<'a>(&'a self, scenario: &'a str, trace: &'a mut Vec<&'static str>) -> Worker<'a> {
        Worker {
            case: self, scenario, trace,
            destination: match scenario {
                "missing-route" => None,
                "wrong-route" => Some("other-route"),
                _ => Some(DEST),
            },
            events: vec![
                Pi { prompt: "go".into() }, Forward,
                Frame(json!({"type":"response","id":"go","command":"prompt","success":true,"data":{"disposition":"started"}})),
                Frame(json!({"type":"agent_end","messages":[{"role":"assistant","model":"loopback","stopReason":"stop","content":[{"type":"text","text":cases::edit("patch","review")}]}]})),
                Frame(json!({"type":"agent_settled","aborted":false})), Exited,
            ].into_iter()
        }
    }
}

struct Worker<'a> {
    case: &'a Case,
    scenario: &'a str,
    trace: &'a mut Vec<&'static str>,
    destination: Option<&'static str>,
    events: IntoIter<WorkerEvent>,
}

impl ManagedWorker for Worker<'_> {
    fn destination(&self) -> Option<&str> {
        self.destination
    }

    fn capabilities(&self) -> Result<Capabilities> {
        Ok(self.case.ctx.routes["req-reviewer"].1.clone())
    }

    fn start(&mut self, _: &str, req: &Request) -> Result<()> {
        self.trace.push("start");
        assert_eq!(req.inputs.len(), 2);
        assert_eq!(
            req.inputs.contains_key("tests"),
            req.task == "second" && !req.inputs.contains_key("patch")
        );
        Ok(())
    }

    fn poll(&mut self, _: Duration) -> Result<WorkerEvent> {
        let event = self.events.next().ok_or(Error::State)?;
        if matches!(event, Forward) {
            let root = self.case.dir.path().join("source");
            match self.scenario {
                "selected" => fs::write(root.join("patch.txt"), "drift")?,
                "unrelated" => fs::write(root.join("tests.txt"), "drift")?,
                "switch" => self.destination = Some("other-route"),
                "expire" => self.case.now.set(EXPIRES),
                _ => {}
            }
        }
        Ok(event)
    }

    fn permit(&mut self) -> Result<()> {
        self.trace.push("permit");
        if self.scenario == "lost" {
            return Err(Error::State);
        }
        Ok(())
    }

    fn interrupt(&mut self) -> Result<()> {
        self.trace.push("interrupt");
        Ok(())
    }
}

fn approval() -> ProjectApproval {
    ProjectApproval {
        id: Uuid::new_v4(),
        actor: "reviewer".into(),
        destination: DEST.into(),
        expires_ms: EXPIRES,
        editable: ["patch".into()].into(),
    }
}

#[test]
fn approval_requires_an_actor_id_and_the_selected_material() -> Result<()> {
    let case = Case::new()?;
    let mut db = case.open()?;
    let mut job = case.claim(&mut db, "input")?;
    for invalid in [
        ProjectApproval {
            actor: " ".into(),
            ..approval()
        },
        ProjectApproval {
            actor: "user\nother".into(),
            ..approval()
        },
        ProjectApproval {
            id: Uuid::nil(),
            ..approval()
        },
        ProjectApproval {
            destination: String::new(),
            ..approval()
        },
        ProjectApproval {
            editable: ["tests".into()].into(),
            ..approval()
        },
    ] {
        assert!(matches!(
            case.files.authorize(&case.owner, &job, invalid),
            Err(Error::Unauthorized)
        ));
    }
    job.request.inputs.insert("patch".into(), "changed".into());
    assert!(matches!(
        case.files.authorize(&case.owner, &job, approval()),
        Err(Error::Unauthorized)
    ));
    assert_eq!(db.available()?.total, 1);
    db.discard_unsent(&case.owner, job.ticket, 4)?;
    assert_eq!(db.available()?, Limits::default());
    Ok(())
}

#[test]
fn rejected_admissions_never_start_or_consume_a_receipt() -> Result<()> {
    let c = Case::new()?;
    let mut db = c.open()?;
    let other = Owner {
        project: "other".into(),
        ..c.owner.clone()
    };
    for cause in [
        "plain",
        "wrong-route",
        "missing-route",
        "owner",
        "ticket",
        "tamper",
        "expired",
    ] {
        let mut job = c.claim(&mut db, cause)?;
        let signer = if cause == "owner" { &other } else { &c.owner };
        let mut grant = approval();
        if cause == "expired" {
            grant.expires_ms = c.now.get();
        }
        let gate = c.files.authorize(signer, &job, grant)?;
        if cause == "tamper" {
            job.request.task_instructions.push('!');
        }
        if cause == "ticket" {
            db.discard_unsent(&c.owner, job.ticket, 3)?;
            job = c.claim(&mut db, "other-ticket")?;
        }
        let ticket = job.ticket;
        let mut trace = vec![];
        let worker = c.worker(cause, &mut trace);
        let result = if cause == "plain" {
            db.supervise(&c.owner, job, &c.ctx, worker, || c.now.get())
        } else {
            db.supervise_project(&c.owner, job, &c.ctx, gate, worker, || c.now.get())
        };
        assert!(matches!(result, Err(Error::Unauthorized)), "{cause}");
        assert!(trace.is_empty(), "{cause}");
        assert!(matches!(
            db.project_receipt(&c.owner, ticket),
            Err(Error::NotFound)
        ));
        assert_eq!(
            db.snapshot(&c.owner, ticket.run())?.tasks[0].state,
            State::Failed
        );
        assert_eq!(db.available()?, Limits::default());
    }
    Ok(())
}

#[test]
fn pre_send_drift_blocks_release_and_lost_permit_never_proves_delivery() -> Result<()> {
    for cause in ["selected", "switch", "expire", "lost"] {
        let c = Case::new()?;
        let mut db = c.open()?;
        let job = c.claim(&mut db, cause)?;
        let ticket = job.ticket;
        let gate = c.files.authorize(&c.owner, &job, approval())?;
        let mut trace = vec![];
        assert!(
            db.supervise_project(
                &c.owner,
                job,
                &c.ctx,
                gate,
                c.worker(cause, &mut trace),
                || c.now.get()
            )
            .is_err()
        );
        if cause == "lost" {
            assert_eq!(trace, ["start", "permit", "interrupt"]);
        } else {
            assert_eq!(trace, ["start", "interrupt"], "{cause}");
        }
        drop(db);
        let mut db = c.open()?;
        let receipt = db.project_receipt(&c.owner, ticket)?;
        assert_eq!(receipt.released_ms.is_some(), cause == "lost");
        assert_eq!(db.available()?.total, 1);
        assert_eq!(
            db.snapshot(&c.owner, ticket.run())?.tasks[0].state,
            State::Uncertain
        );
        assert!(db.inbox(&c.owner, ticket.run(), 0)?.is_empty());
        assert!(db.retry(&c.owner, ticket, &c.ctx, c.now.get()).is_err());
    }
    Ok(())
}

#[test]
fn one_release_survives_restart_and_prevents_approval_reuse() -> Result<()> {
    let c = Case::new()?;
    let mut db = c.open()?;
    let job = c.claim(&mut db, "first")?;
    let ticket = job.ticket;
    let grant = approval();
    let id = grant.id;
    let gate = c.files.authorize(&c.owner, &job, grant)?;
    let mut trace = vec![];
    db.supervise_project(
        &c.owner,
        job,
        &c.ctx,
        gate,
        c.worker("unrelated", &mut trace),
        || c.now.get(),
    )?;
    drop(db);
    let mut db = c.open()?;
    let other = Owner {
        session: "other".into(),
        ..c.owner.clone()
    };
    assert!(matches!(
        db.project_receipt(&other, ticket),
        Err(Error::NotFound)
    ));
    let receipt = db.project_receipt(&c.owner, ticket)?;
    assert_eq!(receipt.approval.id, id);
    assert_eq!(receipt.approval.actor, "reviewer");
    assert_eq!(receipt.approval.destination, DEST);
    assert!(
        receipt
            .released_ms
            .is_some_and(|t| t >= receipt.admitted_ms && t < EXPIRES)
    );
    assert_ne!(receipt.request_digest, receipt.source_digest);
    assert_eq!(
        db.snapshot(&c.owner, ticket.run())?.tasks[0].state,
        State::Succeeded
    );
    assert_eq!(db.available()?, Limits::default());

    let job = c.claim(&mut db, "again")?;
    let gate = c
        .files
        .authorize(&c.owner, &job, ProjectApproval { id, ..approval() })?;
    assert!(matches!(
        db.supervise_project(
            &c.owner,
            job,
            &c.ctx,
            gate,
            c.worker("again", &mut trace),
            || c.now.get()
        ),
        Err(Error::Unauthorized)
    ));
    assert_eq!(trace, ["start", "permit"]);
    assert_eq!(db.available()?, Limits::default());
    Ok(())
}

#[test]
fn read_only_approval_preserves_free_text_but_cannot_create_edits() -> Result<()> {
    let c = Case::new()?;
    let mut db = c.open()?;
    let job = c.claim(&mut db, "read")?;
    let ticket = job.ticket;
    let grant = ProjectApproval {
        editable: Default::default(),
        ..approval()
    };
    let signed = c.files.authorize(&c.owner, &job, grant)?;
    let mut trace = vec![];
    let mut worker = c.worker("read", &mut trace);
    let Frame(frame) = &mut worker.events.as_mut_slice()[3] else {
        unreachable!()
    };
    frame["messages"][0]["content"][0]["text"] = "No changes required.".into();
    db.supervise_project(&c.owner, job, &c.ctx, signed, worker, || 4)?;
    let report = db.inbox(&c.owner, ticket.run(), 0)?;
    assert_eq!(
        report[0].entries[0].output.as_deref(),
        Some("No changes required.")
    );
    assert!(
        c.space()?
            .stage(&mut db, &c.owner, &c.files, &c.ctx, &[ticket])
            .is_err()
    );
    Ok(())
}
