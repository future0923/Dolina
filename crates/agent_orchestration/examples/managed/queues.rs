//! Shared disposable queue fixtures for project and parent-session reviews.
//! Only the fixed, numeric queue case can ever select a live worker.
use super::adapter::{Bridge, QUEUE_AGENT, queue_task};
use agent_orchestration::*;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::os::unix::net::UnixStream;
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;
use zeroize::Zeroizing;

const MEMBERS: [(&str, Engine, &str); 2] = [
    ("left", Engine::Pi, "patch"),
    ("right", Engine::Codex, "tests"),
];
pub(crate) const LEFT: &str = "queues/left.txt";
pub(crate) const RIGHT: &str = "queues/right.txt";
const LIMIT: &str = "limit.txt";

pub(crate) fn destination(live: bool) -> &'static str {
    if live {
        "fixture:queue-live"
    } else {
        "local:project-loopback"
    }
}

// The executable specification is only a loopback fixture. The real
// gateway preflight still pins its two original, numeric-only inputs.
pub(crate) const SCRIPT: &str = "budget.py";
const BUDGET: &str = r#"import os
limit = 10
assert sorted(os.listdir()) == ["budget.py", "queues"]
paths = sorted(os.listdir("queues"))
assert len(paths) == 2
values = [int(open("queues/" + path).read()) for path in paths]
assert all(v == limit // 2 for v in values) and sum(values) <= limit
"#;

fn requirement(live: bool) -> (&'static str, &'static str) {
    if live {
        (LIMIT, "10\n")
    } else {
        (SCRIPT, BUDGET)
    }
}

pub(crate) fn local_key(root: &Path, owner: &Owner) -> Result<LocalSigner> {
    let mut master = Zeroizing::new([0u8; 32]);
    SystemRandom::new()
        .fill(&mut *master)
        .map_err(|_| Error::State)?;
    let (peer, _other) = UnixStream::pair()?;
    let (signer, sealed) = LocalSigner::create(&peer, &owner.project, &master)?;
    let path = root.join("demo-key.sealed");
    fs::write(&path, sealed)?;
    let public = signer.public_key();
    drop(signer);
    let (peer, _new_other) = UnixStream::pair()?;
    let reopened = LocalSigner::open(&peer, &owner.project, &master, &fs::read(path)?)?;
    assert_eq!(public, reopened.public_key());
    Ok(reopened)
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

pub(crate) fn git(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let root = dir.parent().ok_or(Error::State)?;
    let output = Command::new("/usr/bin/git")
        .current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root)
        .env("GIT_CEILING_DIRECTORIES", root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_ALLOW_PROTOCOL", "")
        .stdin(Stdio::null())
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "user.name=Demo",
            "-c",
            "user.email=demo@example.invalid",
        ])
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(Error::Invalid("fixture git operation"));
    }
    Ok(output.stdout)
}

pub(crate) fn fixture(repo: &Path, live: bool) -> Result<()> {
    fs::create_dir(repo)?;
    git(repo, &["init", "--quiet", "--template="])?;
    fs::create_dir(repo.join("queues"))?;
    for (path, text) in [
        requirement(live),
        (LEFT, "4\n"),
        (RIGHT, "4\n"),
        ("notes", "committed"),
    ] {
        fs::write(repo.join(path), text)?;
    }
    git(repo, &["add", "--all"])?;
    git(
        repo,
        &["commit", "--quiet", "--no-gpg-sign", "-m", "queue limits"],
    )?;
    fs::write(repo.join("notes"), "staged")?;
    git(repo, &["add", "--", "notes"])?;
    fs::write(repo.join("notes"), "dirty")?;
    fs::write(repo.join("draft"), "untracked")?;
    Ok(())
}

pub(crate) fn selected(repo: &Path, live: bool) -> Result<ProjectFiles> {
    ProjectFiles::read(
        repo,
        [
            ("requirements".into(), requirement(live).0.into()),
            ("patch".into(), LEFT.into()),
            ("tests".into(), RIGHT.into()),
        ]
        .into(),
    )
}

fn worker(engine: Engine, key: &str, live: bool) -> Bridge {
    if live {
        return Bridge::queue_live(engine);
    }
    let reply = json!({"changes":[{"input":key, "text":"5\n"}]});
    Bridge::project(engine, reply.to_string())
}

pub(crate) fn setup(files: &ProjectFiles, live: bool) -> Result<(Bundle, Context)> {
    let mut ctx = Context {
        inputs: files.inputs(),
        ..Context::default()
    };
    let mut agents = vec![];
    let mut tasks = vec![];
    for (id, engine, key) in MEMBERS {
        let caps = worker(engine, key, live).capabilities()?;
        let grant = Grant {
            agent: id.into(),
            revision: 1,
            engine,
            model: caps.model.clone(),
            access: Access::InputOnly,
            scope: None,
            tools: Default::default(),
            inputs: ["requirements".into(), key.into()].into(),
        };
        ctx.routes.insert(id.into(), (grant, caps));
        agents.push(json!({
            "id":id,"revision":1,"name":id,"description":"单队列并发预算调整",
            "engine":engine,"model":"engine-default","access":"input_only",
            "tools":[],"memory":"off","delegation":"none",
            "instructions":QUEUE_AGENT
        }));
        tasks.push(json!({
            "id":id,"agent":id,"input":["requirements",key],"after":[],"timeoutSeconds":60,
            "instructions":queue_task(key)
        }));
    }
    let plan = Bundle::parse(&json!({
            "schemaVersion":"0.1","agents":agents,
            "team":{"id":"queues","revision":1,"leader":"current","maxTasks":2,"maxParallel":2,"timeoutSeconds":120,
                    "members":[{"agent":"left","revision":1},{"agent":"right","revision":1}]},
            "workflow":{"id":"resize","revision":1,"team":"queues","teamRevision":1,
                        "inputs":["requirements","patch","tests"],"tasks":tasks,
                        "finish":{"after":["left","right"],"join":"all_success","target":"parent_inbox"}}
        }).to_string())?;
    Ok((plan, ctx))
}

pub(crate) struct DispatchReport {
    pub(crate) tickets: Vec<Ticket>,
    pub(crate) timing: Vec<[u64; 2]>,
}

pub(crate) fn dispatch(
    path: &Path,
    owner: &Owner,
    files: &ProjectFiles,
    ctx: &Context,
    jobs: Vec<Dispatch>,
    signer: &LocalSigner,
    live: bool,
) -> Result<DispatchReport> {
    assert_eq!(jobs.len(), MEMBERS.len());
    thread::scope(|scope| {
        let mut handles = vec![];
        for (job, (agent, engine, key)) in jobs.into_iter().zip(MEMBERS) {
            assert_eq!(job.request.agent, agent);
            assert_eq!(job.request.engine, engine);
            assert_eq!(
                job.request.inputs,
                Inputs::from([
                    ("requirements".into(), requirement(live).1.into()),
                    (key.into(), "4\n".into())
                ])
            );
            let ticket = job.ticket;
            let id = Uuid::new_v4();
            let permit = files.authorize(
                owner,
                &job,
                ProjectApproval {
                    id,
                    actor: signer.actor().into(),
                    destination: destination(live).into(),
                    editable: [key.into()].into(),
                    expires_ms: now() + 60_000,
                },
            )?;
            let bytes = permit.signing_bytes()?;
            let digest: [u8; 32] = Sha256::digest(&bytes).into();
            let permit = signer.sign_dispatch(permit)?;
            handles.push(scope.spawn(move || -> Result<(Ticket, Option<[u64; 2]>)> {
                let mut db = Store::open(path)?;
                let worker = worker(engine, key, live);
                let timing = worker.interval();
                db.supervise_project(owner, job, ctx, permit, worker, now)?;
                let receipt = db.project_receipt(owner, ticket)?;
                assert_eq!(receipt.approval.id, id);
                assert_eq!(receipt.approval.destination, destination(live));
                let audit = db.approval_audit(owner, id)?;
                assert_eq!(audit.actor, signer.actor());
                assert_eq!(audit.message_digest, digest);
                assert_eq!(audit.retired_ms, None);
                assert!(receipt.released_ms.is_some());
                Ok((ticket, timing.get().copied()))
            }));
        }
        let mut tickets = vec![];
        let mut timing = vec![];
        for handle in handles {
            let (ticket, interval) = handle.join().map_err(|_| Error::State)??;
            tickets.push(ticket);
            timing.extend(interval);
        }
        Ok(DispatchReport { tickets, timing })
    })
}

// The fixed live scenario accepts numeric inputs only.
fn check_budget(tree: &Path) -> Result<bool> {
    let read = |path: &str| -> Result<u16> {
        fs::read_to_string(tree.join(path))?
            .trim()
            .parse()
            .map_err(|_| Error::Invalid("queue budget"))
    };
    let (left, right, limit) = (read(LEFT)?, read(RIGHT)?, read(LIMIT)?);
    Ok((left, right, limit) == (5, 5, 10)
        && left + right <= limit
        && !tree.join("notes").try_exists()?
        && !tree.join("draft").try_exists()?)
}

#[derive(serde::Serialize)]
pub(crate) struct DispatchEvidence {
    pub(crate) overlap: u64,
    pub(crate) waiting_overlap: Option<u64>,
    pub(crate) checks: Vec<&'static str>,
    pub(crate) reply_digests: Vec<String>,
    pub(crate) completions: Vec<u64>,
}

impl DispatchReport {
    pub(crate) fn verify(
        &mut self,
        db: &Store,
        owner: &Owner,
        run: Uuid,
        live: bool,
    ) -> Result<DispatchEvidence> {
        let Self { tickets, timing } = self;
        assert_eq!(tickets.len(), MEMBERS.len());
        assert!(tickets.iter().all(|t| t.run() == run));
        // Record relative times only. The two independent relays measure
        // from HTTP request sent to first provider text, not CLI completion.
        let waiting_overlap = match timing.as_mut_slice() {
            [a, b] if live => {
                let base = a[0].min(b[0]);
                for v in a.iter_mut().chain(b.iter_mut()) {
                    *v -= base;
                }
                Some(a[1].min(b[1]).saturating_sub(a[0].max(b[0])))
            }
            [] if !live => None,
            _ => return Err(Error::Invalid("relay evidence")),
        };
        let a = db.project_receipt(owner, tickets[0])?;
        let b = db.project_receipt(owner, tickets[1])?;
        let overlap = a
            .released_ms
            .unwrap()
            .min(b.released_ms.unwrap())
            .saturating_sub(a.admitted_ms.max(b.admitted_ms));
        assert!(overlap > 0);
        assert_ne!(a.source_digest, b.source_digest);
        let reports = db.inbox(owner, run, 0)?;
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].outcome, Outcome::Succeeded);
        assert_eq!(reports[0].entries.len(), MEMBERS.len());
        let mut completions = vec![];
        let mut reply_digests = vec![];
        let mut checks = vec![];
        for (entry, (id, _, key)) in reports[0].entries.iter().zip(MEMBERS) {
            let text = entry.output.as_deref().ok_or(Error::State)?;
            let value = serde_json::from_str::<serde_json::Value>(text).ok();
            let status = match value {
                _ if entry.task != id => "wrong-task",
                None => "invalid-json",
                Some(v) if v == json!({"changes":[{"input":key,"text":"5\n"}]}) => "valid",
                Some(v) if v.pointer("/changes/0/input").and_then(|s| s.as_str()) != Some(key) => {
                    "missing-or-wrong-input"
                }
                Some(v)
                    if v.pointer("/changes/0/text")
                        .and_then(|s| s.as_str())
                        .is_some_and(|s| s.trim() == "5" || s == "5\\n") =>
                {
                    "format-or-extra-fields"
                }
                _ => "wrong-value-or-type",
            };
            checks.push(status);
            reply_digests.push(format!("{:x}", Sha256::digest(text)));
        }
        if checks != ["valid", "valid"] {
            eprintln!(
                "{}",
                json!({"proposal_checks":checks,"live":live,"gateway_to_first_text_ms":timing,
                "gateway_wait_overlap_ms":waiting_overlap,"reply_sha256":reply_digests,"patch_released":false})
            );
            return Err(Error::Invalid("unexpected queue proposal"));
        }
        for task in db.snapshot(owner, run)?.tasks {
            let attempt = task.current().ok_or(Error::State)?;
            completions.push(
                attempt
                    .finished_ms
                    .ok_or(Error::State)?
                    .saturating_sub(attempt.started_ms),
            );
        }
        assert_eq!(reply_digests.len(), 2);

        Ok(DispatchEvidence {
            overlap,
            waiting_overlap,
            checks,
            reply_digests,
            completions,
        })
    }
}

/// The host signs the selected check and the resulting patch separately.
/// Acquiring or releasing the parent session remains the caller's decision.
pub(crate) struct CandidateReview<'a> {
    pub(crate) owner: &'a Owner,
    pub(crate) files: &'a ProjectFiles,
    pub(crate) ctx: &'a Context,
    pub(crate) signer: &'a LocalSigner,
    pub(crate) live: bool,
}

pub(crate) struct ReleasedPatch {
    pub(crate) case: Uuid,
    pub(crate) patch: Vec<u8>,
    digest: [u8; 32],
    patch_id: Uuid,
}

impl CandidateReview<'_> {
    pub(crate) fn release(
        &self,
        db: &mut Store,
        space: &CandidateSpace,
        tickets: &[Ticket],
    ) -> Result<ReleasedPatch> {
        let Self {
            owner,
            files,
            ctx,
            signer,
            live,
        } = *self;
        let patch_id = Uuid::new_v4();
        let case = space.stage(db, owner, files, ctx, tickets)?;
        let review = if live {
            space.review(db, owner, files, ctx, case, check_budget)?
        } else {
            let check = PythonCheck::new(
                SCRIPT,
                [LEFT.into(), RIGHT.into()].into(),
                std::time::Duration::from_secs(8),
            )?;
            let request = space.python_request(db, owner, files, ctx, case, &check)?;
            let permit = signer.sign_check(request, now() + 60_000)?;
            space.review_python(db, owner, files, ctx, case, permit, now)?
        };
        let proof = PatchApproval {
            id: patch_id,
            actor: signer.actor().into(),
            digest: review.digest,
            expires_ms: now() + 60_000,
        };
        let permission = signer.sign_patch(owner, case, proof)?;
        let patch = space.release(db, owner, files, ctx, case, permission, now)?;
        assert_eq!(patch, review.patch);
        let text = std::str::from_utf8(&patch).map_err(|_| Error::Invalid("patch"))?;
        assert_eq!(text.matches("diff --git ").count(), 2);
        for path in [LEFT, RIGHT] {
            assert!(text.contains(&format!("diff --git a/{path} b/{path}\n")));
        }

        Ok(ReleasedPatch {
            case,
            patch,
            digest: review.digest,
            patch_id,
        })
    }

    /// Check the persisted release and its signing key before retiring the worktree.
    pub(crate) fn audit(
        &self,
        db: &Store,
        space: &CandidateSpace,
        run: Uuid,
        proof: &ReleasedPatch,
    ) -> Result<()> {
        let owner = self.owner;
        let signer = self.signer;
        let live = self.live;
        let public_key = signer.public_key();
        let ReleasedPatch {
            case,
            patch_id,
            digest,
            ..
        } = *proof;
        let cases = space.cases(db, owner)?;
        let [record] = cases.as_slice() else {
            return Err(Error::Invalid("recovered case"));
        };
        assert_eq!(record.id, case);
        assert_eq!(record.run, run);
        assert_eq!(record.state, CaseState::Released);
        assert_eq!(record.digest, Some(digest));
        let approval = record.approval.as_ref().ok_or(Error::State)?;
        assert_eq!(approval.id, patch_id);
        assert_eq!(approval.digest, digest);
        assert_eq!(approval.actor, signer.actor());
        let audit = db.approval_audit(owner, patch_id)?;
        let expected: [u8; 32] = Sha256::digest(public_key).into();
        assert_eq!(audit.key_fingerprint, expected);
        if live {
            assert!(record.check.is_none());
        } else {
            let evidence = record.check.as_ref().ok_or(Error::State)?;
            assert_eq!(evidence.passed, Some(true));
            let check_audit = db.approval_audit(owner, evidence.approval.id)?;
            assert_eq!(check_audit.key_fingerprint, expected);
            let signed: [u8; 32] =
                Sha256::digest(evidence.approval.signing_bytes(owner, case)?).into();
            assert_eq!(check_audit.message_digest, signed);
        }

        Ok(())
    }
}
