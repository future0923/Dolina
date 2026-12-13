//! Disposable signing identities. The worker never has access to a signing key.
use super::cases::{edit, proof};
use super::*;
use ring::signature::{Ed25519KeyPair, KeyPair, Signature};
use sha2::{Digest, Sha256};

fn key(seed: u8) -> Ed25519KeyPair {
    Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap()
}

fn pin(c: &Case) -> Result<Ed25519KeyPair> {
    let key = key(17);
    let public = key.public_key().as_ref().try_into().unwrap();
    c.open()?
        .pin_approver(&c.owner.project, "reviewer", public)?;
    Ok(key)
}

#[test]
fn only_the_exact_signed_project_request_can_start() -> Result<()> {
    let c = Case::new()?;
    let signer = pin(&c)?;
    let mut db = c.open()?;
    // Same content at a different filesystem root must not inherit approval.
    let other = Case::new()?;
    for changed in [
        "unsigned",
        "project",
        "source",
        "actor",
        "ticket",
        "request",
        "editable",
        "expiry",
        "approval-id",
        "destination",
        "key",
        "signature",
    ] {
        let mut job = c.claim(&mut db, changed)?;
        let mut owner = c.owner.clone();
        let grant = approval();
        let mut original = ProjectApproval {
            id: grant.id,
            ..approval()
        };
        match changed {
            "project" => owner.project.push_str("-other"),
            "actor" => original.actor = "different-user".into(),
            "request" => job.request.task_instructions.push('!'),
            "editable" => original.editable.clear(),
            "expiry" => original.expires_ms -= 1,
            "approval-id" => original.id = Uuid::new_v4(),
            "destination" => original.destination = "other-route".into(),
            _ => {}
        }
        let files = if changed == "source" {
            &other.files
        } else {
            &c.files
        };
        let bytes = files.authorize(&owner, &job, original)?.signing_bytes()?;
        let mut sig = if changed == "key" {
            key(18).sign(&bytes)
        } else {
            signer.sign(&bytes)
        }
        .as_ref()
        .to_vec();
        match changed {
            "signature" => sig[0] ^= 1,
            "request" => {
                job.request.task_instructions.pop();
            }
            "ticket" => {
                db.discard_unsent(&c.owner, job.ticket, 3)?;
                job = c.claim(&mut db, "new-ticket")?;
            }
            _ => {}
        }
        let ticket = job.ticket;
        let gate = c.files.authorize(&c.owner, &job, grant)?;
        let gate = if changed == "unsigned" {
            gate
        } else {
            gate.with_signature(&sig)
        };
        let mut trace = vec![];
        let worker = c.worker(changed, &mut trace);
        let result = db.supervise_project(&c.owner, job, &c.ctx, gate, worker, || 4);
        assert!(matches!(result, Err(Error::Unauthorized)), "{changed}");
        assert!(trace.is_empty(), "{changed}");
        assert!(matches!(
            db.project_receipt(&c.owner, ticket),
            Err(Error::NotFound)
        ));
        assert_eq!(db.available()?, Limits::default());
    }
    Ok(())
}

#[test]
fn revocation_survives_reopen_without_unsigned_fallback_or_cross_project_effects() -> Result<()> {
    let mut c = Case::new()?;
    let signer = pin(&c)?;
    let mut db = c.open()?;
    let public = signer.public_key().as_ref().try_into().unwrap();
    let other = key(18).public_key().as_ref().try_into().unwrap();
    db.pin_approver(&c.owner.project, "reviewer", public)?;
    assert!(matches!(
        db.pin_approver(&c.owner.project, "reviewer", other),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        db.pin_approver(&c.owner.project, "alias", public),
        Err(Error::Conflict)
    ));
    let job = c.claim(&mut db, "signed")?;
    let gate = c.files.authorize(&c.owner, &job, approval())?;
    let sig = signer.sign(&gate.signing_bytes()?);
    db.revoke_approver(&c.owner.project, "reviewer", 8)?;
    drop(db);
    let mut db = c.open()?;
    let mut trace = vec![];
    assert!(matches!(
        db.pin_approver(&c.owner.project, "reviewer", public),
        Err(Error::Conflict)
    ));
    let worker = c.worker("signed", &mut trace);
    let signed = gate.with_signature(sig.as_ref());
    assert!(
        db.supervise_project(&c.owner, job, &c.ctx, signed, worker, || 9)
            .is_err()
    );
    let job = c.claim(&mut db, "unsigned")?;
    let gate = c.files.authorize(&c.owner, &job, approval())?;
    let worker = c.worker("unsigned", &mut trace);
    assert!(
        db.supervise_project(&c.owner, job, &c.ctx, gate, worker, || 9)
            .is_err()
    );
    assert!(trace.is_empty());
    c.owner.project.push_str("-another");
    let job = c.claim(&mut db, "other-project")?;
    let gate = c.files.authorize(&c.owner, &job, approval())?;
    let worker = c.worker("unsigned", &mut trace);
    db.supervise_project(&c.owner, job, &c.ctx, gate, worker, || 9)?;
    assert_eq!(trace, ["start", "permit"]);
    Ok(())
}

struct PolicyRoute<'a>(Worker<'a>);

impl ManagedWorker for PolicyRoute<'_> {
    fn requires_signed_approval(&self) -> bool {
        self.0.scenario != "first-pin"
    }
    fn capabilities(&self) -> Result<Capabilities> {
        self.0.capabilities()
    }
    fn destination(&self) -> Option<&str> {
        self.0.destination()
    }
    fn start(&mut self, key: &str, req: &Request) -> Result<()> {
        self.0.start(key, req)
    }
    fn permit(&mut self) -> Result<()> {
        self.0.permit()?;
        if self.0.scenario == "first-pin" {
            pin(self.0.case)?;
            self.0.trace.push("enrolled");
        }
        Ok(())
    }
    fn interrupt(&mut self) -> Result<()> {
        self.0.interrupt()
    }

    fn poll(&mut self, wait: Duration) -> Result<WorkerEvent> {
        let event = self.0.poll(wait)?;
        if self.0.scenario == "in-flight" && matches!(event, Forward) {
            let c = self.0.case;
            let stopped = c.open()?.revoke_approver(&c.owner.project, "reviewer", 8)?;
            assert_eq!(stopped.len(), 1);
            self.0.trace.push("revoked");
            let started = self.0.events.next().ok_or(Error::State)?;
            self.0.events = vec![
                started, Interrupt(json!("stop")),
                Frame(json!({"type":"response","id":"stop","command":"abort","success":true})),
                Frame(json!({"type":"agent_end","messages":[{"role":"assistant","model":"loopback","stopReason":"aborted"}]})),
                Frame(json!({"type":"agent_settled","aborted":true})), Exited,
            ].into_iter();
        }
        Ok(event)
    }
}

#[test]
fn strict_routes_cannot_use_an_unsigned_project_or_a_self_selected_key() -> Result<()> {
    let c = Case::new()?;
    let mut db = c.open()?;
    for mode in ["unsigned", "self-signed"] {
        let job = c.claim(&mut db, mode)?;
        let gate = c.files.authorize(&c.owner, &job, approval())?;
        let gate = if mode == "self-signed" {
            let signature = key(17).sign(&gate.signing_bytes()?);
            gate.with_signature(signature.as_ref())
        } else {
            gate
        };
        let mut trace = vec![];
        let worker = PolicyRoute(c.worker(mode, &mut trace));
        assert!(matches!(
            db.supervise_project(&c.owner, job, &c.ctx, gate, worker, || 4),
            Err(Error::Unauthorized)
        ));
        assert!(trace.is_empty());
    }
    Ok(())
}

#[test]
fn signed_admission_still_checks_the_key_at_forward() -> Result<()> {
    let c = Case::new()?;
    let signer = pin(&c)?;
    let mut db = c.open()?;
    let job = c.claim(&mut db, "in-flight")?;
    let ticket = job.ticket;
    let gate = c.files.authorize(&c.owner, &job, approval())?;
    let sig = signer.sign(&gate.signing_bytes()?);
    let mut trace = vec![];
    let worker = PolicyRoute(c.worker("in-flight", &mut trace));
    let signed = gate.with_signature(sig.as_ref());
    db.supervise_project(&c.owner, job, &c.ctx, signed, worker, || 9)?;
    assert_eq!(db.available()?, Limits::default());
    assert_eq!(
        db.snapshot(&c.owner, ticket.run())?.tasks[0].state,
        State::Cancelled
    );
    assert_eq!(trace, ["start", "revoked", "interrupt"]);
    assert!(db.project_receipt(&c.owner, ticket)?.released_ms.is_none());
    let reports = db.inbox(&c.owner, ticket.run(), 0)?;
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].entries[0].state, State::Cancelled);
    assert!(reports[0].entries[0].output.is_none());
    Ok(())
}

fn assert_unsigned_result_discarded(c: &Case, ticket: Ticket) -> Result<()> {
    let mut db = c.open()?;
    assert_eq!(db.available()?, Limits::default());
    let receipt = db.project_receipt(&c.owner, ticket)?;
    assert!(receipt.released_ms.is_some());
    assert!(matches!(
        db.approval_audit(&c.owner, receipt.approval.id),
        Err(Error::NotFound)
    ));
    let snapshot = db.snapshot(&c.owner, ticket.run())?;
    let attempt = snapshot.tasks[0].current().unwrap();
    assert_eq!(attempt.state, State::Failed);
    assert_eq!(attempt.failure, Some(Failure::InvalidOutput));
    assert!(attempt.finished_ms.is_some() && attempt.output.is_none());
    let reports = db.inbox(&c.owner, ticket.run(), 0)?;
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].entries[0].state, State::Failed);
    assert!(reports[0].entries[0].output.is_none());
    assert!(matches!(
        db.complete(
            &c.owner,
            ticket,
            Completion::Success(edit("patch", "replayed")),
            10
        ),
        Err(Error::Stale)
    ));
    Ok(())
}

#[test]
fn first_pin_after_forward_discards_the_reply_and_releases_the_exited_worker() -> Result<()> {
    let c = Case::new()?;
    let mut db = c.open()?;
    let job = c.claim(&mut db, "first-pin")?;
    let ticket = job.ticket;
    let gate = c.files.authorize(&c.owner, &job, approval())?;
    let mut trace = vec![];
    let worker = PolicyRoute(c.worker("first-pin", &mut trace));
    db.supervise_project(&c.owner, job, &c.ctx, gate, worker, || 4)?;
    assert_eq!(trace, ["start", "permit", "enrolled"]);
    drop(db);
    assert_unsigned_result_discarded(&c, ticket)
}

#[test]
fn first_pin_keeps_uncertain_workers_counted_until_reconciliation() -> Result<()> {
    for scenario in ["lost", "switch"] {
        let c = Case::new()?;
        let mut db = c.open()?;
        let job = c.claim(&mut db, scenario)?;
        let ticket = job.ticket;
        let gate = c.files.authorize(&c.owner, &job, approval())?;
        let mut trace = vec![];
        let worker = c.worker(scenario, &mut trace);
        assert!(
            db.supervise_project(&c.owner, job, &c.ctx, gate, worker, || 4)
                .is_err()
        );
        pin(&c)?;
        drop(db);
        let mut db = c.open()?;
        db.complete(&c.owner, ticket, Completion::Unknown, 6)?;
        assert_eq!(db.available()?.total, 1);
        assert_eq!(
            db.snapshot(&c.owner, ticket.run())?.tasks[0].state,
            State::Uncertain
        );
        assert!(db.inbox(&c.owner, ticket.run(), 0)?.is_empty());
        let result = db.complete(&c.owner, ticket, Completion::Success(edit("patch", "5")), 8);
        if scenario == "switch" {
            // The host never authorized forwarding on the changed route.
            assert!(matches!(result, Err(Error::Unauthorized)));
            assert!(db.project_receipt(&c.owner, ticket)?.released_ms.is_none());
            assert_eq!(db.available()?.total, 1);
            db.complete(&c.owner, ticket, Completion::Interrupted, 9)?;
            assert_eq!(db.available()?, Limits::default());
        } else {
            result?;
            drop(db);
            assert_unsigned_result_discarded(&c, ticket)?;
        }
    }
    Ok(())
}

fn signed_result(c: &Case, signer: &Ed25519KeyPair) -> Result<(Ticket, Uuid, Signature)> {
    let mut db = c.open()?;
    let job = c.claim(&mut db, "prepare")?;
    let ticket = job.ticket;
    let approval = approval();
    let id = approval.id;
    let gate = c.files.authorize(&c.owner, &job, approval)?;
    let sig = signer.sign(&gate.signing_bytes()?);
    let mut trace = vec![];
    let mut worker = c.worker("prepare", &mut trace);
    let Frame(frame) = &mut worker.events.as_mut_slice()[3] else {
        unreachable!()
    };
    frame["messages"][0]["content"][0]["text"] = edit("patch", "5").into();
    let signed = gate.with_signature(sig.as_ref());
    db.supervise_project(&c.owner, job, &c.ctx, signed, worker, || 4)?;
    assert_eq!(trace, ["start", "permit"]);
    Ok((ticket, id, sig))
}

#[test]
fn export_requires_its_own_signature_over_the_reviewed_candidate() -> Result<()> {
    let c = Case::new()?;
    let signer = pin(&c)?;
    let (ticket, _, sig) = signed_result(&c, &signer)?;
    let mut db = c.open()?;
    let space = c.space()?;
    let id = space.stage(&mut db, &c.owner, &c.files, &c.ctx, &[ticket])?;
    let review = space.review(&mut db, &c.owner, &c.files, &c.ctx, id, |p| {
        Ok(fs::read_to_string(p.join("patch.txt"))? == "5")
    })?;
    let auth = proof(review.digest);
    let same = || PatchApproval {
        id: auth.id,
        ..proof(review.digest)
    };
    assert!(
        space
            .release(&mut db, &c.owner, &c.files, &c.ctx, id, same(), || 6)
            .is_err()
    );
    let altered = PatchApproval {
        expires_ms: EXPIRES - 1,
        ..same()
    };
    for wrong in [
        sig,
        signer.sign(&auth.signing_bytes(&c.owner, Uuid::new_v4())?),
        signer.sign(&altered.signing_bytes(&c.owner, id)?),
        key(18).sign(&auth.signing_bytes(&c.owner, id)?),
    ] {
        let bad = same().with_signature(wrong.as_ref());
        assert!(
            space
                .release(&mut db, &c.owner, &c.files, &c.ctx, id, bad, || 6)
                .is_err()
        );
        assert_eq!(space.cases(&db, &c.owner)?[0].state, CaseState::Verified);
    }
    let signed = signer.sign(&auth.signing_bytes(&c.owner, id)?);
    let valid = same().with_signature(signed.as_ref());
    assert_eq!(
        space.release(&mut db, &c.owner, &c.files, &c.ctx, id, valid, || 7)?,
        review.patch
    );
    drop(db);
    let mut db = c.open()?;
    let replay = same().with_signature(signed.as_ref());
    assert!(
        space
            .release(&mut db, &c.owner, &c.files, &c.ctx, id, replay, || 8)
            .is_err()
    );
    space.retire(&mut db, &c.owner, &c.files, id)
}

#[test]
fn revoked_success_keeps_audit_and_cleanup_but_withdraws_output() -> Result<()> {
    let c = Case::new()?;
    let signer = pin(&c)?;
    let (ticket, approval, _) = signed_result(&c, &signer)?;
    let mut db = c.open()?;
    let space = c.space()?;
    let id = space.stage(&mut db, &c.owner, &c.files, &c.ctx, &[ticket])?;
    let review = space.review(&mut db, &c.owner, &c.files, &c.ctx, id, |_| Ok(true))?;
    let auth = proof(review.digest);
    let sig = signer.sign(&auth.signing_bytes(&c.owner, id)?);
    assert!(
        db.inbox(&c.owner, ticket.run(), 0)?[0].entries[0]
            .output
            .is_some()
    );
    let audit = db.approval_audit(&c.owner, approval)?;
    assert_eq!(audit.actor, "reviewer");
    assert_eq!(audit.retired_ms, None);
    assert_eq!(
        audit.key_fingerprint,
        <[u8; 32]>::from(Sha256::digest(signer.public_key().as_ref()))
    );
    let wrong = Owner {
        turn: "another".into(),
        ..c.owner.clone()
    };
    assert!(matches!(
        db.approval_audit(&wrong, approval),
        Err(Error::NotFound)
    ));
    assert!(
        c.open()?
            .revoke_approver(&c.owner.project, "reviewer", 1000)?
            .is_empty()
    );
    drop(db);
    let mut db = c.open()?;
    assert_eq!(
        db.approval_audit(&c.owner, approval)?.retired_ms,
        Some(1000)
    );
    let reports = db.inbox(&c.owner, ticket.run(), 0)?;
    assert!(
        reports
            .iter()
            .flat_map(|r| &r.entries)
            .all(|e| e.output.is_none())
    );
    let signed = auth.with_signature(sig.as_ref());
    assert!(
        space
            .release(&mut db, &c.owner, &c.files, &c.ctx, id, signed, || 1001)
            .is_err()
    );
    assert!(
        space
            .review(&mut db, &c.owner, &c.files, &c.ctx, id, |_| panic!(
                "must not re-open the candidate"
            ))
            .is_err()
    );
    space.retire(&mut db, &c.owner, &c.files, id)?;
    assert_eq!(space.cases(&db, &c.owner)?[0].state, CaseState::Retired);
    Ok(())
}

#[test]
fn trust_cannot_be_rebound_by_key_substitution_rename_or_restart() -> Result<()> {
    let c = Case::new()?;
    let signer = pin(&c)?;
    let public = signer.public_key().as_ref().try_into().unwrap();
    let new_key = key(38).public_key().as_ref().try_into().unwrap();
    let project = &c.owner.project;
    let mut db = c.open()?;
    db.pin_approver(project, "reviewer", public)?;
    assert!(matches!(
        db.pin_approver(project, "reviewer", new_key),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        db.pin_approver(project, "alias", public),
        Err(Error::Conflict)
    ));
    db.revoke_approver(project, "reviewer", 8)?;
    drop(db);
    let mut db = c.open()?;
    assert!(matches!(
        db.pin_approver(project, "reviewer", public),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        db.pin_approver(project, "reviewer", new_key),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        db.pin_approver(project, "alias", public),
        Err(Error::Conflict)
    ));
    db.pin_approver(project, "reviewer-v2", new_key)?;
    Ok(())
}
