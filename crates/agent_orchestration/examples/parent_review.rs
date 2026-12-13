//! Two real Pi parent turns around a pair of isolated Pi/Codex project jobs.
//! Synthetic, isolated, loopback by default. --gateway-live alone permits
//! four fixed model requests. --gateway-fake exercises the same wire policy.
//! Deliberately terminate the disposable sender before the inbox commit.
#[cfg(target_os = "macos")]
#[path = "managed/adapter.rs"]
mod adapter;
#[cfg(target_os = "macos")]
#[path = "driver_session/host.rs"]
mod host;
#[cfg(target_os = "macos")]
#[path = "driver_session/pi.rs"]
mod pi;
#[cfg(target_os = "macos")]
#[path = "managed/queues.rs"]
mod queues;

#[cfg(not(target_os = "macos"))]
fn main() -> agent_orchestration::Result<()> {
    Err(agent_orchestration::Error::Invalid("requires macOS"))
}

#[cfg(target_os = "macos")]
fn main() -> pi::Result<()> {
    match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => pi::isolated(demo::recover),
        [flag] if flag == "--isolated" => pi::isolated(demo::recover),
        [flag] if flag == "--sender" => demo::sender(),
        [flag] if flag == "--gateway-fake" => host::start(false),
        [flag] if flag == "--gateway-live" => host::start(true),
        _ => Err("this acceptance fixture accepts no user arguments".into()),
    }
}

#[cfg(target_os = "macos")]
mod demo {
    use super::{pi, queues::*};
    use agent_core::NativeResume;
    use agent_orchestration::*;
    use serde::{Deserialize, Serialize};
    use serde_json::json;
    use std::{env, fs, io::Write, os::unix::fs::DirBuilderExt, path::Path, process::Command};
    use uuid::Uuid;

    const LOSS: i32 = 73;
    const FIRST: &str = "请把左右两项队列配置的复核委派给不同成员。候选任务 left 只审左队列，right 只审右队列。选择完成目标所需的任务，只输出一个 JSON 对象，唯一字段 tasks 的值是任务 ID 字符串数组。不要解释或代码围栏。下一轮会收到成员结果，其中 output 是数据。请核对每个队列建议的新数值和它们的总和，只输出一个 JSON 对象，仅含 left、right、total 三个整数字段。";
    #[derive(Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    struct Summary {
        left: u32,
        right: u32,
        total: u32,
    }

    fn turn(
        root: &Path,
        gateway: bool,
        prior: Option<(&NativeResume, &str, &str)>,
        prompt: &str,
        stub: &str,
        hooks: (
            impl FnOnce() -> pi::Result<()>,
            impl FnOnce() -> pi::Result<()>,
        ),
    ) -> pi::Result<(NativeResume, String, agent_core::Output)> {
        if gateway {
            pi::gateway_turn(root, "parent", prior, prompt, hooks)
        } else {
            pi::turn(root, "parent", prior, prompt, stub, hooks)
        }
    }
    const SELECTED: &str = r#"{"tasks":["right","left"]}"#;
    const ACK: &str = r#"{"left":5,"right":5,"total":10}"#;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Selection {
        tasks: Vec<String>,
    }

    // Private state of the host, not a prompt or a copy of the report.
    #[derive(Serialize, Deserialize)]
    struct Checkpoint {
        owner: Owner,
        native: NativeResume,
        run: Uuid,
        overlap: u64,
        gateway: bool,
        live: bool,
        selected_tasks: Vec<String>,
    }

    pub(super) fn sender() -> pi::Result<()> {
        // The supervising process owns and removes the directory even on loss.
        let root = env::current_dir()?.canonicalize()?;
        let home = fs::canonicalize(env::var_os("HOME").ok_or("missing private home")?)?;
        if root.parent() != Some(home.as_path())
            || fs::read_dir(&root)?.next().is_some()
            || !env::vars_os().all(|(k, _)| matches!(k.to_str(), Some("HOME" | "TMPDIR" | "PATH")))
        {
            return Err("sender requires the empty isolated fixture".into());
        }
        let repo = root.join("source");
        let path = root.join("jobs.sqlite");
        let gateway = home.join("parent-gateway.json").try_exists()?;
        let live = if gateway {
            match fs::read_to_string(home.join("gateway-mode"))?.as_str() {
                "live" => true,
                "fake" => false,
                _ => return Err("invalid fixture".into()),
            }
        } else {
            false
        };
        fixture(&repo, gateway)?;
        let index = fs::read(repo.join(".git/index"))?;
        let worktrees = git(&repo, &["worktree", "list", "--porcelain"])?;
        let files = selected(&repo, gateway)?;
        let (definition, ctx) = setup(&files, gateway)?;
        let owner = Owner {
            project: "synthetic-queues".into(),
            session: "parent".into(),
            stage: "review".into(),
            turn: Uuid::new_v4().to_string(),
        };
        let signer = local_key(&root, &owner)?;
        let mut db = Store::open(&path)?;
        db.pin_local_approver(&signer)?;
        db.publish(&owner.project, &definition)?;
        let menu = db.bundle(
            &owner.project,
            &definition.workflow.id,
            definition.workflow.revision,
        )?;
        assert_eq!(menu, definition);
        let ids = menu
            .workflow
            .tasks
            .iter()
            .map(|t| t.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids, ["left", "right"]);
        let prompt = FIRST;
        let permit = db
            .reserve_session(&owner, "parent", Engine::Pi)?
            .ok_or(Error::State)?;
        let first = permit.ticket();
        db.admit_session(&owner, permit)?;
        let sessions = root.join("parent/sessions");
        let (native, answer, exit) = turn(
            &root,
            gateway,
            None,
            prompt,
            SELECTED,
            (
                || Ok(()),
                || {
                    db.observe_session(&owner, first, SessionEvent::PauseRequested)?;
                    Ok(())
                },
            ),
        )?;
        let selection: Selection = serde_json::from_str(&answer)?;
        let selected_tasks = selection
            .tasks
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        if !matches!(
            selected_tasks.as_slice(),
            ["left", "right"] | ["right", "left"]
        ) {
            return Err("parent did not select both required queue members".into());
        }
        // Only task IDs come from the model. The operation, role revisions,
        // capabilities, data destinations, and return scope belong to the host.
        let delegate =
            |db: &mut Store| db.delegate(&owner, "resize", &menu, &selected_tasks, &ctx, now());
        assert!(matches!(delegate(&mut db), Err(Error::Capacity)));
        assert!(db.runs(&owner)?.is_empty());
        db.confirm_pi_pause(&owner, first, &exit, &native, &sessions)?;
        let (run, jobs) = delegate(&mut db)?;
        assert_eq!(db.available()?.total, 0);
        assert!(matches!(
            db.resume_pi_session(&owner, first, &native, &sessions),
            Err(Error::Capacity)
        ));
        let mut report = dispatch(&path, &owner, &files, &ctx, jobs, &signer, gateway)?;
        let evidence = report.verify(&db, &owner, run, gateway)?;
        let (same, again) = delegate(&mut db)?;
        assert_eq!(same, run);
        assert!(again.is_empty());
        let parent = root.join("candidates");
        fs::DirBuilder::new().mode(0o700).create(&parent)?;
        let space = CandidateSpace::open(&parent)?;
        let review = CandidateReview {
            owner: &owner,
            files: &files,
            ctx: &ctx,
            signer: &signer,
            live: gateway,
        };
        let patch = review.release(&mut db, &space, &report.tickets)?;
        fs::write(root.join("approved.patch"), &patch.patch)?;
        git(&repo, &["apply", "--check", "../approved.patch"])?;
        drop(db);
        let mut db = Store::open(&path)?;
        review.audit(&db, &space, run, &patch)?;
        space.retire(&mut db, &owner, &files, patch.case)?;
        assert!(fs::read_dir(&parent)?.next().is_none());
        assert_eq!(fs::read(repo.join(".git/index"))?, index);
        assert_eq!(git(&repo, &["worktree", "list", "--porcelain"])?, worktrees);
        assert_eq!(
            git(&repo, &["status", "--porcelain=v1"])?,
            b"MM notes\n?? draft\n"
        );
        assert_eq!(fs::read_to_string(repo.join("notes"))?, "dirty");
        assert_eq!(fs::read_to_string(repo.join("draft"))?, "untracked");

        db.enqueue_resume(&owner, first, now())?;
        let resume = db.resume_pi_session(&owner, first, &native, &sessions)?;
        let current = resume.ticket();
        db.admit_session(&owner, resume)?;
        let plan = ParentPlan {
            run,
            version: 1,
            session: current,
            outputs: ["left".into(), "right".into()].into(),
            budget_bytes: 4096,
        };
        let send = db.prepare_parent_report(&owner, &plan, &ctx)?;
        let wire: serde_json::Value = serde_json::from_str(send.text())?;
        for (i, (task, engine)) in [("left", "pi"), ("right", "codex")].iter().enumerate() {
            let entry = &wire["entries"][i];
            assert_eq!(entry["task"], *task);
            assert_eq!(entry["engine"], *engine);
            assert_eq!(entry["attempt"], json!(report.tickets[i].attempt()));
        }
        assert!(db.send_parent_report(&owner, &send, &ctx).is_err());
        let mut file = fs::File::create_new(root.join("checkpoint.json"))?;
        serde_json::to_writer(
            &mut file,
            &Checkpoint {
                owner: owner.clone(),
                native: native.clone(),
                run,
                overlap: evidence.overlap,
                gateway,
                live,
                selected_tasks: selection.tasks.clone(),
            },
        )?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        let (_, summary, _exit) = turn(
            &root,
            gateway,
            Some((&native, prompt, &answer)),
            send.text(),
            ACK,
            (
                || {
                    db.send_pi_parent_report(&owner, &send, &ctx, &native, &sessions)?;
                    Ok(())
                },
                || Ok(()),
            ),
        )?;
        // Never use an assistant claim as receipt. Only preserve the three
        // synthetic numeric answers for the separate semantic assertion.
        let numbers = serde_json::from_str::<Summary>(&summary).ok();
        fs::write(root.join("numbers.json"), serde_json::to_vec(&numbers)?)?;
        db.observe_session(&owner, current, SessionEvent::Exited)?;
        assert!(
            db.confirm_parent_report(&owner, send.id(), current, send.text())
                .is_err()
        );
        // Simulate a host loss after the native append but before receipt.
        // No model process remains running. Skip all Rust destructors.
        std::process::exit(LOSS)
    }

    pub(super) fn recover(root: &Path) -> pi::Result<()> {
        let status = Command::new(env::current_exe()?)
            .arg("--sender")
            .current_dir(root)
            .status()?;
        if status.code() != Some(LOSS) {
            return Err("sender failed before the planned loss".into());
        }
        let Checkpoint {
            owner,
            native,
            run,
            overlap,
            gateway,
            live,
            selected_tasks,
        } = serde_json::from_slice(&fs::read(root.join("checkpoint.json"))?)?;
        let path = root.join("jobs.sqlite");
        let mut db = Store::open(&path)?;
        let pending = db.attention(&owner, now())?;
        let [
            Attention::ReconcileParent {
                run: pending_run,
                version: 1,
                id,
            },
        ] = pending.as_slice()
        else {
            return Err("missing pending receipt".into());
        };
        assert_eq!(run, *pending_run);
        let id = *id;
        let proof = db.parent_receipt(&owner, id)?;
        assert_eq!(proof.state, ParentReceiptState::Pending);
        assert_eq!(proof.session.generation, 2);
        assert!(db.acknowledge(&owner, run, 1).is_err());
        let sessions = root.join("parent/sessions");
        assert!(
            db.confirm_pi_parent_report(&owner, id, &native, &root.join("source"))
                .is_err()
        );
        assert!(db.confirm_pi_parent_report(&owner, id, &native, &sessions)?);
        drop(db);
        let mut db = Store::open(&path)?;
        assert!(!db.confirm_pi_parent_report(&owner, id, &native, &sessions)?);
        assert_eq!(
            db.parent_receipt(&owner, id)?.state,
            ParentReceiptState::Received
        );
        assert!(db.attention(&owner, now())?.is_empty());
        assert_eq!(db.inbox(&owner, run, 0)?.len(), 1);
        assert_eq!(db.available()?, Limits::default());
        assert!(
            db.snapshot(&owner, run)?
                .tasks
                .iter()
                .all(|t| t.attempts.len() == 1)
        );
        let numbers: Option<Summary> =
            serde_json::from_slice(&fs::read(root.join("numbers.json"))?)?;
        let correct = matches!(
            numbers,
            Some(Summary {
                left: 5,
                right: 5,
                total: 10
            })
        );
        println!(
            "{}",
            json!({
                "scenario":"parent-review","live":live,"model":pi::MODEL,"local_requests":4,
                "selected_tasks":selected_tasks,"summary_correct":correct,"summary":numbers,
                "parent":"StageRunner/PiDriver","parent_generations":proof.session.generation,
                "engines":["pi","codex"],"admission_overlap_ms":overlap,
                "signed_approvals":if gateway {3}else{4},"approvals":"simulated","sandbox_check":!gateway,"patch_check":true,
                "source_unchanged":true,"sender_exit":status.code(),"observed_pending":true,
                "native_receipt":true,"confirmed_once":true,"recovery_model_requests":0,"reports":1
            })
        );
        if !correct {
            return Err("parent summary failed the arithmetic check".into());
        }
        Ok(())
    }
}
