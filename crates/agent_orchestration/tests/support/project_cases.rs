//! Host-only combination, approval and recovery on top of the simulated route.
use super::*;
use std::{os::unix::fs::DirBuilderExt, path::Path, thread};

pub(super) fn edit(key: &str, value: &str) -> String {
    json!({"changes":[{"input":key, "text":value}]}).to_string()
}

pub(super) fn proof(digest: [u8; 32]) -> PatchApproval {
    PatchApproval {
        id: Uuid::new_v4(),
        actor: "reviewer".into(),
        digest,
        expires_ms: EXPIRES,
    }
}

impl Case {
    pub(super) fn space(&self) -> Result<CandidateSpace> {
        let path = self.dir.path().join("private");
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&path)?;
        CandidateSpace::open(path)
    }

    fn second(&mut self, input: &str) {
        let mut second = self.plan.workflow.tasks[0].clone();
        second.id = "second".into();
        second.input[1] = input.into();
        self.ctx
            .routes
            .get_mut(&second.agent)
            .unwrap()
            .0
            .inputs
            .insert(input.into());
        self.plan.workflow.finish.after.push(second.id.clone());
        self.plan.workflow.tasks.push(second);
    }

    fn replies(&self, db: &mut Store, run: Uuid, texts: Vec<String>) -> Result<Vec<Ticket>> {
        let jobs = db.claim(&self.owner, run, &self.ctx, 2)?;
        assert_eq!(jobs.len(), texts.len());
        let mut tickets = vec![];
        for (job, text) in jobs.into_iter().zip(texts) {
            let mut trace = vec![];
            let mut worker = self.worker("edit", &mut trace);
            let Frame(frame) = &mut worker.events.as_mut_slice()[3] else {
                unreachable!()
            };
            frame["messages"][0]["content"][0]["text"] = text.into();
            let input = if job.request.inputs.contains_key("patch") {
                "patch"
            } else {
                "tests"
            };
            let permit = self.files.authorize(
                &self.owner,
                &job,
                ProjectApproval {
                    editable: [input.into()].into(),
                    ..approval()
                },
            )?;
            tickets.push(job.ticket);
            db.supervise_project(&self.owner, job, &self.ctx, permit, worker, || {
                self.now.get()
            })?;
            assert_eq!(trace, ["start", "permit"]);
        }
        Ok(tickets)
    }

    fn single(&self, db: &mut Store, space: &CandidateSpace) -> Result<(Uuid, Ticket)> {
        let run = db.start(&self.owner, "single", &self.plan, &self.ctx, 1)?;
        let tickets = self.replies(db, run, vec![edit("patch", "5")])?;
        Ok((
            space.stage(db, &self.owner, &self.files, &self.ctx, &tickets)?,
            tickets[0],
        ))
    }
}

#[test]
fn malformed_unapproved_and_repeated_edits_create_no_directory() -> Result<()> {
    let c = Case::new()?;
    let mut db = c.open()?;
    let space = c.space()?;
    for (i, text) in [
        edit("requirements", "rewrite read-only material"),
        edit("../escape", "outside"),
        edit("patch", "bad\0text"),
        edit("patch", &c.ctx.inputs["patch"]),
        json!({"changes":[{"input":"patch","text":"x","path":"other"}]}).to_string(),
        json!({"changes":[{"input":"patch","text":"x"},{"input":"patch","text":"z"}]}).to_string(),
        r#"{"changes":[],"changes":[]}"#.into(),
        "plain text".into(),
    ]
    .into_iter()
    .enumerate()
    {
        let run = db.start(&c.owner, &format!("bad-{i}"), &c.plan, &c.ctx, 1)?;
        let tickets = c.replies(&mut db, run, vec![text])?;
        assert!(
            space
                .stage(&mut db, &c.owner, &c.files, &c.ctx, &tickets)
                .is_err()
        );
    }
    assert!(space.cases(&db, &c.owner)?.is_empty());
    assert_eq!(fs::read_dir(c.dir.path().join("private"))?.count(), 0);
    Ok(())
}

#[test]
fn conflicting_paths_and_duplicate_attempts_are_not_last_writer_wins() -> Result<()> {
    let mut c = Case::new()?;
    c.second("patch");
    let mut db = c.open()?;
    let space = c.space()?;
    let run = db.start(&c.owner, "siblings", &c.plan, &c.ctx, 1)?;
    let pair = c.replies(&mut db, run, vec![edit("patch", "5"), edit("patch", "6")])?;
    for tickets in [[pair[0], pair[0]], [pair[1], pair[0]]] {
        assert!(matches!(
            space.stage(&mut db, &c.owner, &c.files, &c.ctx, &tickets),
            Err(Error::Conflict)
        ));
    }
    assert!(space.cases(&db, &c.owner)?.is_empty());
    Ok(())
}

#[test]
fn independently_valid_changes_can_fail_together_and_cannot_be_exported() -> Result<()> {
    let mut c = Case::new()?;
    c.second("tests");
    let mut db = c.open()?;
    let space = c.space()?;
    let run = db.start(&c.owner, "budget", &c.plan, &c.ctx, 1)?;
    let tickets = c.replies(&mut db, run, vec![edit("patch", "6"), edit("tests", "6")])?;
    let budget = |p: &Path| -> Result<bool> {
        let n =
            |name: &str| -> Result<u32> { Ok(fs::read_to_string(p.join(name))?.parse().unwrap()) };
        Ok(n("patch.txt")? + n("tests.txt")? <= 10)
    };
    for (i, ticket) in tickets.iter().enumerate() {
        let id = space.stage(&mut db, &c.owner, &c.files, &c.ctx, &[*ticket])?;
        space.review(&mut db, &c.owner, &c.files, &c.ctx, id, |p| {
            let name = if i == 0 { "patch.txt" } else { "tests.txt" };
            Ok(fs::read_to_string(p.join(name))? == "6"
                && !p
                    .join(if i == 0 { "tests.txt" } else { "patch.txt" })
                    .exists())
        })?;
        space.retire(&mut db, &c.owner, &c.files, id)?;
    }
    let id = space.stage(&mut db, &c.owner, &c.files, &c.ctx, &tickets)?;
    assert!(matches!(
        space.review(&mut db, &c.owner, &c.files, &c.ctx, id, budget),
        Err(Error::Invalid("candidate test"))
    ));
    assert!(
        space
            .release(
                &mut db,
                &c.owner,
                &c.files,
                &c.ctx,
                id,
                proof([0; 32]),
                || 4
            )
            .is_err()
    );
    assert_eq!(
        space.cases(&db, &c.owner)?.last().unwrap().state,
        CaseState::Staged
    );
    space.retire(&mut db, &c.owner, &c.files, id)
}

#[test]
fn exact_review_only_once_across_reopen_and_approval_namespaces() -> Result<()> {
    let c = Case::new()?;
    let mut db = c.open()?;
    let space = c.space()?;
    let (id, ticket) = c.single(&mut db, &space)?;
    let verify = |db: &mut Store| space.review(db, &c.owner, &c.files, &c.ctx, id, |_| Ok(true));
    let old = verify(&mut db)?;
    let review = verify(&mut db)?;
    assert_eq!(old.patch, review.patch);
    assert_ne!(old.digest, review.digest);
    drop(db);
    // Prior v2 manual reviews have no check field. Their existing digest,
    // receipt and one-shot release must survive a store upgrade.
    let raw = rusqlite::Connection::open(c.dir.path().join("queue.sqlite"))?;
    let body: String = raw.query_row("SELECT body FROM project_cases", [], |r| r.get(0))?;
    assert!(
        serde_json::from_str::<serde_json::Value>(&body)?["status"]
            .get("check")
            .is_none()
    );
    raw.execute_batch("PRAGMA user_version=2;")?;
    let mut db = c.open()?;
    assert_eq!(
        raw.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
        6
    );
    drop(raw);
    let dispatch_id = db.project_receipt(&c.owner, ticket)?.approval.id;
    let deliver = |db: &mut Store, p| space.release(db, &c.owner, &c.files, &c.ctx, id, p, || 5);
    assert!(deliver(&mut db, proof(old.digest)).is_err());
    assert!(
        deliver(
            &mut db,
            PatchApproval {
                id: dispatch_id,
                ..proof(review.digest)
            }
        )
        .is_err()
    );
    let auth = proof(review.digest);
    let delivery = auth.id;
    assert_eq!(deliver(&mut db, auth)?, review.patch);
    assert!(deliver(&mut db, proof(review.digest)).is_err());
    let job = c.claim(&mut db, "different")?;
    let gate = c.files.authorize(
        &c.owner,
        &job,
        ProjectApproval {
            id: delivery,
            ..approval()
        },
    )?;
    let mut trace = vec![];
    assert!(matches!(
        db.supervise_project(
            &c.owner,
            job,
            &c.ctx,
            gate,
            c.worker("again", &mut trace),
            || 6
        ),
        Err(Error::Unauthorized)
    ));
    assert!(trace.is_empty());
    space.retire(&mut db, &c.owner, &c.files, id)?;
    space.retire(&mut db, &c.owner, &c.files, id)?;
    assert!(matches!(
        space.stage(&mut db, &c.owner, &c.files, &c.ctx, &[ticket]),
        Err(Error::Conflict)
    ));
    Ok(())
}

#[test]
fn revoke_during_test_blocks_delivery_but_preserves_explicit_cleanup() -> Result<()> {
    let c = Case::new()?;
    let mut db = c.open()?;
    let mut other = c.open()?;
    let space = c.space()?;
    let (id, _) = c.single(&mut db, &space)?;
    let wrong = Owner {
        session: "wrong".into(),
        ..c.owner.clone()
    };
    assert!(space.cases(&db, &wrong)?.is_empty());
    assert!(matches!(
        space.retire(&mut db, &wrong, &c.files, id),
        Err(Error::NotFound)
    ));
    let outcome = space.review(&mut db, &c.owner, &c.files, &c.ctx, id, |_| {
        assert!(matches!(
            c.space()?.retire(&mut other, &c.owner, &c.files, id),
            Err(Error::Conflict)
        ));
        other.revoke_turn(&c.owner, 500)?;
        Ok(true)
    });
    assert!(matches!(outcome, Err(Error::Unauthorized)));
    assert_eq!(space.cases(&db, &c.owner)?[0].state, CaseState::Staged);
    space.retire(&mut db, &c.owner, &c.files, id)
}

#[test]
fn dirty_candidate_and_source_drift_block_old_proof_and_prevent_cleanup_loss() -> Result<()> {
    let c = Case::new()?;
    let mut db = c.open()?;
    let space = c.space()?;
    let (id, _) = c.single(&mut db, &space)?;
    let note = c
        .dir
        .path()
        .join("private")
        .join(id.to_string())
        .join("work/note");
    let verify = |db: &mut Store| space.review(db, &c.owner, &c.files, &c.ctx, id, |_| Ok(true));
    let r = verify(&mut db)?;
    fs::write(&note, "unowned")?;
    assert!(verify(&mut db).is_err());
    assert!(space.retire(&mut db, &c.owner, &c.files, id).is_err());
    assert_eq!(fs::read_to_string(&note)?, "unowned");
    fs::remove_file(&note)?;
    assert!(
        space
            .release(
                &mut db,
                &c.owner,
                &c.files,
                &c.ctx,
                id,
                proof(r.digest),
                || 5
            )
            .is_err()
    );
    let r = verify(&mut db)?;
    fs::write(c.dir.path().join("source/patch.txt"), "edited by user")?;
    assert!(
        space
            .release(
                &mut db,
                &c.owner,
                &c.files,
                &c.ctx,
                id,
                proof(r.digest),
                || 6
            )
            .is_err()
    );
    space.retire(&mut db, &c.owner, &c.files, id)?;
    assert_eq!(
        fs::read_to_string(c.dir.path().join("source/patch.txt"))?,
        "edited by user"
    );
    Ok(())
}

#[test]
fn writer_delay_cannot_extend_expiry_or_revive_an_expired_decision() -> Result<()> {
    let c = Case::new()?;
    let mut db = c.open()?;
    let space = c.space()?;
    let (id, _) = c.single(&mut db, &space)?;
    let r = space.review(&mut db, &c.owner, &c.files, &c.ctx, id, |_| Ok(true))?;
    let lock = rusqlite::Connection::open(c.dir.path().join("queue.sqlite"))?;
    lock.execute_batch("BEGIN IMMEDIATE")?;
    let calls = Cell::new(0);
    let result = thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::channel();
        scope.spawn(move || {
            let _ = rx.recv_timeout(Duration::from_secs(3));
            thread::sleep(Duration::from_millis(60));
            lock.execute_batch("ROLLBACK").unwrap();
        });
        space.release(
            &mut db,
            &c.owner,
            &c.files,
            &c.ctx,
            id,
            proof(r.digest),
            || {
                calls.set(calls.get() + 1);
                if calls.get() == 2 {
                    tx.send(()).unwrap();
                    EXPIRES - 1
                } else {
                    5
                }
            },
        )
    });
    assert_eq!(calls.get(), 2);
    assert!(matches!(result, Err(Error::Unauthorized)));
    assert!(
        space
            .release(
                &mut db,
                &c.owner,
                &c.files,
                &c.ctx,
                id,
                proof(r.digest),
                || 5
            )
            .is_err()
    );
    space.retire(&mut db, &c.owner, &c.files, id)
}

#[test]
fn comparison_cannot_materialize_a_runner_up_or_mix_both_answers() -> Result<()> {
    let mut c = Case::new()?;
    c.files = ProjectFiles::read(
        c.dir.path().join("source"),
        [
            ("baseline".into(), "requirements.txt".into()),
            ("patch".into(), "patch.txt".into()),
        ]
        .into(),
    )?;
    c.ctx.inputs = c.files.inputs();
    c.ctx
        .routes
        .get_mut("req-reviewer")
        .unwrap()
        .0
        .inputs
        .insert("baseline".into());
    c.plan.workflow.inputs.push("baseline".into());
    c.plan.workflow.tasks[0].input[0] = "baseline".into();
    c.second("patch");
    let mut db = c.open()?;
    let space = c.space()?;
    let run = db.start_comparison(&c.owner, "choose", &c.plan, &c.ctx, 1)?;
    let pair = c.replies(&mut db, run, vec![edit("patch", "5"), edit("patch", "6")])?;
    let prepare = |db: &mut Store, t: &[Ticket]| space.stage(db, &c.owner, &c.files, &c.ctx, t);
    assert!(matches!(
        prepare(&mut db, &pair[..1]),
        Err(Error::Unauthorized)
    ));
    let ballot = db.compare(&c.owner, run, &c.ctx)?;
    db.choose(&c.owner, &ballot, pair[1], &c.ctx)?;
    assert!(matches!(
        prepare(&mut db, &pair[..1]),
        Err(Error::Unauthorized)
    ));
    assert!(matches!(prepare(&mut db, &pair), Err(Error::Unauthorized)));
    let id = prepare(&mut db, &pair[1..])?;
    space.review(&mut db, &c.owner, &c.files, &c.ctx, id, |p| {
        Ok(fs::read_to_string(p.join("patch.txt"))? == "6")
    })?;
    space.retire(&mut db, &c.owner, &c.files, id)
}

#[test]
fn reopening_interrupted_steps_never_replays_tests_writes_or_delivery() -> Result<()> {
    let c = Case::new()?;
    let mut db = c.open()?;
    let space = c.space()?;
    let (id, ticket) = c.single(&mut db, &space)?;
    drop(db);

    // Recreate a crash after applying the edits but before marking Staged.
    // Only the disposable SQLite fixture is modified here.
    let transition = |id: Uuid, sql: &str| -> Result<()> {
        let conn = rusqlite::Connection::open(c.dir.path().join("queue.sqlite"))?;
        assert_eq!(conn.execute(sql, [id.to_string()])?, 1);
        Ok(())
    };
    transition(
        id,
        "UPDATE project_cases SET body=json_set(body,'$.status.state','Preparing') WHERE id=?1",
    )?;
    let mut db = c.open()?;
    assert_eq!(space.cases(&db, &c.owner)?[0].state, CaseState::Preparing);
    let r = space.review(&mut db, &c.owner, &c.files, &c.ctx, id, |p| {
        Ok(fs::read_to_string(p.join("patch.txt"))? == "5")
    })?;
    assert!(!r.patch.is_empty());
    // A failed retest invalidates the previous proof, even after a panic.
    let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = space.review(&mut db, &c.owner, &c.files, &c.ctx, id, |_| {
            panic!("interrupted host")
        });
    }));
    assert!(interrupted.is_err());
    drop(db);
    let mut db = c.open()?;
    assert_eq!(space.cases(&db, &c.owner)?[0].state, CaseState::Staged);
    space.retire(&mut db, &c.owner, &c.files, id)?;
    transition(
        id,
        "UPDATE project_cases SET body=json_set(body,'$.status.state','Retiring') WHERE id=?1",
    )?;
    space.retire(&mut db, &c.owner, &c.files, id)?;

    // A prepared but never-created directory may be explicitly abandoned.
    transition(
        id,
        "UPDATE project_cases SET body=json_set(body,'$.status.state','Preparing','$.seal',NULL) WHERE id=?1",
    )?;
    space.retire(&mut db, &c.owner, &c.files, id)?;
    let new = space.stage(&mut db, &c.owner, &c.files, &c.ctx, &[ticket])?;
    assert_ne!(id, new);
    assert_eq!(
        db.snapshot(&c.owner, ticket.run())?.tasks[0].attempts.len(),
        1
    );
    space.retire(&mut db, &c.owner, &c.files, new)
}

#[test]
fn invalid_edit_retries_only_the_rejected_branch_after_reopen() -> Result<()> {
    let mut c = Case::new()?;
    c.second("tests");
    let mut db = c.open()?;
    let run = db.start(&c.owner, "retry", &c.plan, &c.ctx, 1)?;
    let tickets = c.replies(
        &mut db,
        run,
        vec![
            edit("patch", "5"),
            edit("requirements", "private wrong target"),
        ],
    )?;
    drop(db);
    let mut db = c.open()?;
    let report = db.inbox(&c.owner, run, 0)?;
    assert_eq!(report.len(), 1);
    assert_eq!(report[0].entries[0].state, State::Succeeded);
    assert_eq!(report[0].entries[1].state, State::Failed);
    assert!(report[0].entries[1].output.is_none());
    let status = db.snapshot(&c.owner, run)?;
    assert_eq!(
        status.tasks[1].current().unwrap().failure,
        Some(Failure::InvalidOutput)
    );
    assert!(db.retry(&c.owner, tickets[0], &c.ctx, 5).is_err());
    db.retry(&c.owner, tickets[1], &c.ctx, 6)?;
    let new = c.replies(&mut db, run, vec![edit("tests", "5")])?;
    assert_eq!(new.len(), 1);
    assert_ne!(new[0], tickets[1]);
    let space = c.space()?;
    assert!(
        space
            .stage(&mut db, &c.owner, &c.files, &c.ctx, &tickets)
            .is_err()
    );
    let id = space.stage(&mut db, &c.owner, &c.files, &c.ctx, &[tickets[0], new[0]])?;
    let latest = db.inbox(&c.owner, run, 1)?;
    assert_eq!(latest.len(), 1);
    assert_eq!(latest[0].outcome, Outcome::Succeeded);
    assert_eq!(db.snapshot(&c.owner, run)?.tasks[0].attempts.len(), 1);
    space.retire(&mut db, &c.owner, &c.files, id)
}

#[test]
fn a_lost_worker_without_release_cannot_be_reconciled_as_success() -> Result<()> {
    let c = Case::new()?;
    let mut db = c.open()?;
    let job = c.claim(&mut db, "lost")?;
    let ticket = job.ticket;
    let permit = c.files.authorize(&c.owner, &job, approval())?;
    let mut trace = vec![];
    assert!(
        db.supervise_project(
            &c.owner,
            job,
            &c.ctx,
            permit,
            c.worker("switch", &mut trace),
            || 5
        )
        .is_err()
    );
    assert_eq!(trace, ["start", "interrupt"]);
    let mut db = c.open()?;
    assert!(matches!(
        db.complete(&c.owner, ticket, Completion::Success(edit("patch", "5")), 6),
        Err(Error::Unauthorized)
    ));
    assert_eq!(db.available()?.total, 1);
    assert!(db.inbox(&c.owner, ticket.run(), 0)?.is_empty());
    db.complete(&c.owner, ticket, Completion::Interrupted, 7)?;
    assert_eq!(db.available()?, Limits::default());
    Ok(())
}
