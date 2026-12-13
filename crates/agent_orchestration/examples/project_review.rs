//! End-to-end project review in a disposable Git repository. Real Pi and
//! Codex transports, ephemeral signing keys and simulated host approvals.
//! --queue-live admits only two fixed synthetic prompts to a real gateway.
//! No caller-supplied path, credential, upstream route or writeback.
#[cfg(target_os = "macos")]
#[path = "managed/adapter.rs"]
mod adapter;
#[cfg(target_os = "macos")]
#[path = "managed/queues.rs"]
mod queues;

#[cfg(not(target_os = "macos"))]
fn main() -> agent_orchestration::Result<()> {
    Err(agent_orchestration::Error::Invalid("requires macOS"))
}

#[cfg(target_os = "macos")]
fn main() -> agent_orchestration::Result<()> {
    demo::run()
}

#[cfg(target_os = "macos")]
mod demo {
    use super::queues::*;
    use agent_orchestration::*;
    use serde_json::json;
    use std::{fs, os::unix::fs::DirBuilderExt};
    use uuid::Uuid;

    pub(super) fn run() -> Result<()> {
        let live = match std::env::args_os().skip(1).collect::<Vec<_>>().as_slice() {
            [] => false,
            [arg] if arg == "--queue-live" => true,
            _ => {
                return Err(Error::Invalid(
                    "expected only the optional --queue-live switch",
                ));
            }
        };
        let temp = tempfile::tempdir_in("/tmp")?;
        let root = temp.path().canonicalize()?;
        let repo = root.join("source");
        let path = root.join("jobs.sqlite");
        fixture(&repo, live)?;
        let index = fs::read(repo.join(".git/index"))?;
        let worktrees = git(&repo, &["worktree", "list", "--porcelain"])?;
        let files = selected(&repo, live)?;
        let (plan, ctx) = setup(&files, live)?;
        let owner = Owner {
            project: "synthetic-queues".into(),
            session: "review".into(),
            stage: "resize".into(),
            turn: Uuid::new_v4().to_string(),
        };
        let signer = local_key(&root, &owner)?;
        let mut db = Store::open(&path)?;
        db.pin_local_approver(&signer)?;
        // The ordinary host driver is simulated. Its lease is shared with
        // both real CLI transports, and the host must confirm a safe pause.
        let parent_permit = db
            .reserve_session(&owner, "parent", Engine::Codex)?
            .ok_or(Error::State)?;
        let parent_ticket = parent_permit.ticket();
        db.admit_session(&owner, parent_permit)?;
        let run = db.start(&owner, "project", &plan, &ctx, now())?;
        db.observe_session(&owner, parent_ticket, SessionEvent::PauseRequested)?;
        assert_eq!(db.available()?.total, 1);
        db.observe_session(&owner, parent_ticket, SessionEvent::PauseConfirmed)?;
        assert_eq!(db.available()?.total, 2);
        let jobs = db.claim(&owner, run, &ctx, now())?;
        assert_eq!(db.available()?.total, 0);
        assert!(matches!(
            db.resume_session(&owner, parent_ticket),
            Err(Error::Capacity)
        ));

        let mut report = dispatch(&path, &owner, &files, &ctx, jobs, &signer, live)?;
        let resumed = db.resume_session(&owner, parent_ticket)?;
        let next = resumed.ticket();
        assert_eq!(next.generation, parent_ticket.generation + 1);
        db.admit_session(&owner, resumed)?;
        assert!(matches!(
            db.observe_session(&owner, parent_ticket, SessionEvent::Exited),
            Err(Error::Stale)
        ));
        assert_eq!(db.available()?.total, 1);
        db.observe_session(&owner, next, SessionEvent::Exited)?;

        let DispatchEvidence {
            overlap,
            waiting_overlap,
            checks,
            reply_digests,
            completions,
        } = report.verify(&db, &owner, run, live)?;
        let timing = &report.timing;
        assert_eq!(db.available()?, Limits::default());
        let parent = root.join("candidates");
        fs::DirBuilder::new().mode(0o700).create(&parent)?;
        let review = CandidateReview {
            owner: &owner,
            files: &files,
            ctx: &ctx,
            signer: &signer,
            live,
        };
        let proof = {
            let space = CandidateSpace::open(&parent)?;
            let proof = review.release(&mut db, &space, &report.tickets)?;
            fs::write(root.join("approved.patch"), &proof.patch)?;
            git(&repo, &["apply", "--check", "../approved.patch"])?;
            proof
        };
        drop(db);
        // Reconstruct the inputs after a restart. No CLI attempt is repeated.
        let mut db = Store::open(&path)?;
        let refreshed = selected(&repo, live)?;
        assert_eq!(refreshed.head(), files.head());
        assert_eq!(refreshed.inputs(), ctx.inputs);
        let space = CandidateSpace::open(&parent)?;
        review.audit(&db, &space, run, &proof)?;
        assert_eq!(db.session_leases(&owner)?[0].state, SessionState::Exited);
        space.retire(&mut db, &owner, &refreshed, proof.case)?;
        assert_eq!(space.cases(&db, &owner)?[0].state, CaseState::Retired);
        assert!(fs::read_dir(&parent)?.next().is_none());
        assert_eq!(fs::read(repo.join(".git/index"))?, index);
        assert_eq!(git(&repo, &["worktree", "list", "--porcelain"])?, worktrees);
        assert_eq!(fs::read_to_string(repo.join("notes"))?, "dirty");
        assert_eq!(fs::read_to_string(repo.join("draft"))?, "untracked");
        assert_eq!(
            git(&repo, &["status", "--porcelain=v1"])?,
            b"MM notes\n?? draft\n"
        );
        drop(db);
        temp.close()?;
        println!(
            "{}",
            json!({
                "scenario":"project-review", "engines":["pi","codex"], "live":live,
                "approvals":"simulated", "signed_approvals":if live {3} else {4},
                "identity":"local-uid-ephemeral-key","sandbox_check": !live, "parent_driver":"simulated", "parent_generations":2,
                "requests":2, "provider_requests":if live {2} else {0}, "destination":destination(live),
                "model":ctx.routes["left"].1.model, "attempt_duration_ms":completions, "reply_sha256":reply_digests,
                "admission_overlap_ms":overlap, "gateway_to_first_text_ms":timing,
                "gateway_wait_overlap_ms":waiting_overlap, "reports":1, "proposal_checks":checks, "combined":10, "limit":10,
                "patch_check":true, "source_unchanged":true, "retired_after_restart":true
            })
        );
        Ok(())
    }
}
