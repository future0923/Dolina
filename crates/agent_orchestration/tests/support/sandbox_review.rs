//! Real UID, signatures, Git, sandbox and Python. The proposal and host's
//! approval decisions are scripted. No provider, real project or keychain.
use super::*;
use ring::rand::{SecureRandom, SystemRandom};
use std::os::unix::net::UnixStream;
use zeroize::Zeroizing;

const SCRIPT: &str = "assert open('patch.txt').read() == 'review'\n";
fn enroll(c: &Case) -> Result<LocalSigner> {
    let mut master = Zeroizing::new([0; 32]);
    SystemRandom::new()
        .fill(&mut *master)
        .map_err(|_| Error::State)?;
    let (peer, _other) = UnixStream::pair()?;
    let (signer, sealed) = LocalSigner::create(&peer, &c.owner.project, &master)?;
    let path = c.dir.path().join(Uuid::new_v4().to_string());
    fs::write(&path, sealed)?;
    c.open()?.pin_local_approver(&signer)?;
    drop(signer);
    let (new_peer, _other) = UnixStream::pair()?;
    LocalSigner::open(&new_peer, &c.owner.project, &master, &fs::read(path)?)
}

fn stage(c: &Case, signer: &LocalSigner, allow_script: bool, op: &str) -> Result<Uuid> {
    let mut db = c.open()?;
    let job = c.claim(&mut db, op)?;
    let ticket = job.ticket;
    let mut grant = ProjectApproval {
        actor: signer.actor().into(),
        ..approval()
    };
    if allow_script {
        grant.editable.insert("requirements".into());
    }
    let id = grant.id;
    let gate = signer.sign_dispatch(c.files.authorize(&c.owner, &job, grant)?)?;
    let mut trace = vec![];
    db.supervise_project(
        &c.owner,
        job,
        &c.ctx,
        gate,
        c.worker("prepare", &mut trace),
        || 4,
    )?;
    assert_eq!(trace, ["start", "permit"]);
    assert_eq!(db.approval_audit(&c.owner, id)?.actor, signer.actor());
    c.space()?
        .stage(&mut db, &c.owner, &c.files, &c.ctx, &[ticket])
}

fn recipe(paths: &[&str]) -> Result<PythonCheck> {
    PythonCheck::new(
        "requirements.txt",
        paths.iter().map(|p| p.to_string()).collect(),
        Duration::from_secs(8),
    )
}
fn sign<'a>(
    c: &Case,
    id: Uuid,
    signer: &LocalSigner,
    check: &'a PythonCheck,
) -> Result<CheckPermission<'a>> {
    signer.sign_check(
        c.space()?
            .python_request(&c.open()?, &c.owner, &c.files, &c.ctx, id, check)?,
        EXPIRES,
    )
}
fn run(c: &Case, id: Uuid, permit: CheckPermission<'_>) -> Result<PatchReview> {
    c.space()?
        .review_python(&mut c.open()?, &c.owner, &c.files, &c.ctx, id, permit, || 5)
}
fn release(
    c: &Case,
    id: Uuid,
    signer: &LocalSigner,
    digest: [u8; 32],
    proof: Uuid,
) -> Result<Vec<u8>> {
    let auth = signer.sign_patch(
        &c.owner,
        id,
        PatchApproval {
            actor: signer.actor().into(),
            id: proof,
            ..cases::proof(digest)
        },
    )?;
    c.space()?
        .release(&mut c.open()?, &c.owner, &c.files, &c.ctx, id, auth, || 10)
}
fn status(c: &Case, id: Uuid) -> Result<CaseStatus> {
    c.space()?
        .cases(&c.open()?, &c.owner)?
        .into_iter()
        .find(|s| s.id == id)
        .ok_or(Error::NotFound)
}

#[test]
fn signed_sandbox_checks_survive_reopen_and_retirement_requires_reapproval() -> Result<()> {
    let c = Case::fixture(Some(SCRIPT))?;
    let host = enroll(&c)?;
    let tester = enroll(&c)?;
    let id = stage(&c, &host, false, "proposal")?;
    let check = recipe(&["patch.txt"])?;
    let permit = sign(&c, id, &tester, &check)?;
    let check_id = permit.approval().id;
    let first = run(&c, id, permit.clone())?;
    assert_eq!(status(&c, id)?.check.unwrap().passed, Some(true));
    assert_eq!(
        c.open()?.approval_audit(&c.owner, check_id)?.actor,
        tester.actor()
    );
    assert!(matches!(run(&c, id, permit), Err(Error::Unauthorized)));
    assert_eq!(status(&c, id)?.digest, Some(first.digest));
    assert!(matches!(
        release(&c, id, &host, first.digest, check_id),
        Err(Error::Unauthorized)
    ));
    c.open()?
        .revoke_approver(&c.owner.project, tester.actor(), 7)?;
    let export = Uuid::new_v4();
    assert!(matches!(
        release(&c, id, &host, first.digest, export),
        Err(Error::Unauthorized)
    ));
    let second = run(&c, id, sign(&c, id, &host, &check)?)?;
    assert_ne!(first.digest, second.digest);
    assert_eq!(first.patch, second.patch);
    assert!(matches!(
        release(&c, id, &host, first.digest, export),
        Err(Error::Unauthorized)
    ));
    assert_eq!(release(&c, id, &host, second.digest, export)?, second.patch);
    assert!(release(&c, id, &host, second.digest, export).is_err());
    assert_eq!(
        c.open()?.approval_audit(&c.owner, export)?.actor,
        host.actor()
    );
    assert_eq!(
        fs::read_to_string(c.dir.path().join("source/patch.txt"))?,
        c.ctx.inputs["patch"]
    );
    c.space()?.retire(&mut c.open()?, &c.owner, &c.files, id)
}

#[test]
fn check_rejects_additional_files_editable_scripts_and_swapped_cases() -> Result<()> {
    let c = Case::fixture(Some(SCRIPT))?;
    let host = enroll(&c)?;
    let check = recipe(&["patch.txt"])?;
    let first = stage(&c, &host, true, "editable")?;
    assert!(matches!(
        sign(&c, first, &host, &check),
        Err(Error::Unauthorized)
    ));
    let id = stage(&c, &host, false, "allowed")?;
    for extra in ["tests.txt", "missing.txt"] {
        assert!(matches!(
            sign(&c, id, &host, &recipe(&[extra])?),
            Err(Error::Unauthorized)
        ));
    }
    let other = stage(&c, &host, false, "duplicate")?;
    let permit = sign(&c, id, &host, &check)?;
    assert!(matches!(
        run(&c, other, permit.clone()),
        Err(Error::Unauthorized)
    ));
    assert!(status(&c, other)?.check.is_none());
    assert!(matches!(
        c.open()?.approval_audit(&c.owner, permit.approval().id),
        Err(Error::NotFound)
    ));
    let no_data = recipe(&[])?;
    assert!(matches!(
        run(&c, id, sign(&c, id, &host, &no_data)?),
        Err(Error::Invalid("candidate test"))
    ));
    let failed = status(&c, id)?;
    assert_eq!(failed.state, CaseState::Staged);
    assert_eq!(failed.check.unwrap().passed, Some(false));
    assert!(failed.digest.is_none());
    run(&c, id, permit)?;
    Ok(())
}

#[test]
fn failed_verdict_commit_keeps_the_grant_consumed_and_never_restores_an_old_digest() -> Result<()> {
    let c = Case::fixture(Some(SCRIPT))?;
    let host = enroll(&c)?;
    let id = stage(&c, &host, false, "recheck")?;
    let check = recipe(&["patch.txt"])?;
    let first = run(&c, id, sign(&c, id, &host, &check)?)?;
    let permit = sign(&c, id, &host, &check)?;
    let raw = rusqlite::Connection::open(c.dir.path().join("queue.sqlite"))?;
    raw.execute_batch(
        "CREATE TRIGGER simulated_loss BEFORE UPDATE ON project_cases
        WHEN json_extract(NEW.body, '$.status.state')='Verified'
        BEGIN SELECT RAISE(ABORT, 'lost final commit'); END;",
    )?;
    assert!(matches!(
        run(&c, id, permit.clone()),
        Err(Error::Storage(_))
    ));
    raw.execute_batch("DROP TRIGGER simulated_loss;")?;
    drop(raw);
    let pending = status(&c, id)?;
    assert_eq!(pending.state, CaseState::Staged);
    assert!(pending.digest.is_none());
    let evidence = pending.check.unwrap();
    assert_eq!(evidence.approval.id, permit.approval().id);
    assert!(evidence.passed.is_none());
    assert!(matches!(run(&c, id, permit), Err(Error::Unauthorized)));
    assert!(release(&c, id, &host, first.digest, Uuid::new_v4()).is_err());
    assert!(matches!(
        c.space()?
            .review(&mut c.open()?, &c.owner, &c.files, &c.ctx, id, |_| panic!(
                "cannot downgrade"
            )),
        Err(Error::Unauthorized)
    ));
    let again = run(&c, id, sign(&c, id, &host, &check)?)?;
    assert_ne!(first.digest, again.digest);
    Ok(())
}

#[test]
fn expiry_or_revocation_after_admission_prevents_launch() -> Result<()> {
    let c = Case::fixture(Some(SCRIPT))?;
    let host = enroll(&c)?;
    let check = recipe(&["patch.txt"])?;
    for scenario in ["clock", "revoke"] {
        let id = stage(&c, &host, false, scenario)?;
        let tester = enroll(&c)?;
        let permit = sign(&c, id, &tester, &check)?;
        let first = Cell::new(true);
        let result = c.space()?.review_python(
            &mut c.open()?,
            &c.owner,
            &c.files,
            &c.ctx,
            id,
            permit.clone(),
            || {
                if first.replace(false) {
                    return 5;
                }
                if scenario == "clock" {
                    return EXPIRES;
                }
                c.open()
                    .unwrap()
                    .revoke_approver(&c.owner.project, tester.actor(), 7)
                    .unwrap();
                8
            },
        );
        assert!(matches!(result, Err(Error::Unauthorized)));
        assert_eq!(status(&c, id)?.check.unwrap().passed, None);
        assert!(matches!(run(&c, id, permit), Err(Error::Unauthorized)));
        if scenario == "clock" {
            // A backwards clock must not make another expired approval usable.
            assert!(matches!(
                run(&c, id, sign(&c, id, &host, &check)?),
                Err(Error::Unauthorized)
            ));
        }
        c.space()?.retire(&mut c.open()?, &c.owner, &c.files, id)?;
    }
    Ok(())
}
