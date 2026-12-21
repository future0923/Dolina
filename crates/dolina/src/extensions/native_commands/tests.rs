//! One isolated linked registration exercises the real catalogue, broker,
//! approval gate and journal. There is no working process fallback.
use super::{Binding, Caller, dispatch, entry, install, receipt};
use crate::{
    automation::{Journal, Plan, Repeat},
    extensions::{
        Library, PluginScope, ReadMcp,
        approval::{Gate, Prompt},
        bridge::Broker,
        catalog, jobs, service_action,
    },
    plugins::{manifest, worker},
};
use dolina_plugin_sdk::commands::{
    Category, Command, Context, Counts, Cursor, Handler, JobProvider, Offer, Origin, Preset,
    Project, Receipt, Registration, Start, State,
};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    sync::{Mutex, atomic::Ordering, mpsc},
    thread,
    time::{Duration, Instant},
};

const PLUGIN: &str = "qa.native.commands.canary";
const SERVER: &str = "qa_native_jobs";
const READ: &str = "inspect_native";
const START: &str = "launch_native";
const DEVICE: &str = "manage_native";
const BUTTON: &str = "button_native";
const EXTERNAL: &str = "bind_native";
const EMPTY: &str = r#"{"type":"object","additionalProperties":false,"properties":{}}"#;
const INPUT: &str = r#"{"type":"object","additionalProperties":false,"required":["kind"],"properties":{"kind":{"type":"string"}}}"#;
const SCOPE: &str = "canary-policy-1";
const PLAN: u64 = 73;

fn inspect(ctx: &Context, _: Value) -> Result<Value, String> {
    ctx.check()?;
    Ok(json!({
        "agent": ctx.origin == Origin::Agent,
        "button": ctx.origin == Origin::Button,
        "host": ctx.origin == Origin::Host,
        "conversation": ctx.conversation,
        "name": ctx.project.as_ref().map(|project| &project.name),
        "dirs": ctx.project.as_ref().map(|project| &project.dirs),
        "storage": ctx.storage,
        "digest": ctx.environment_digest
    }))
}

#[derive(Default)]
struct Canary {
    starts: Mutex<Vec<(Origin, String, Option<String>)>>,
    operations: Mutex<Vec<&'static str>>,
}

impl JobProvider for Canary {
    fn describe(&self, ctx: &Context) -> Result<Offer, String> {
        ctx.check()?;
        if ctx.origin != Origin::Host || ctx.conversation.is_some() {
            return Err("unexpected discovery context".into());
        }
        Ok(Offer::new(
            SCOPE,
            vec![Preset::new("local", json!({"kind":"local"}))],
        ))
    }

    fn start(&self, ctx: &Context, request: Start) -> Result<Receipt, String> {
        ctx.check()?;
        if request.input != json!({"kind":"local"}) || ctx.request_id.is_empty() {
            return Err("unexpected command input".into());
        }
        self.starts.lock().unwrap().push((
            ctx.origin.clone(),
            ctx.request_id.clone(),
            request.scope,
        ));
        Ok(Receipt::new(State::Running, ctx.request_id.clone()))
    }

    fn lookup(&self, ctx: &Context, cursor: Cursor) -> Result<Receipt, String> {
        self.operations.lock().unwrap().push("lookup");
        if !matches!(ctx.origin, Origin::Plan { id: PLAN, .. }) || cursor.handle.is_some() {
            return Err("unexpected recovery context".into());
        }
        if !self
            .starts
            .lock()
            .unwrap()
            .iter()
            .any(|(_, id, _)| id == &ctx.request_id)
        {
            return Ok(Receipt::missing());
        }
        Ok(Receipt::new(State::Running, ctx.request_id.clone()))
    }

    fn status(&self, ctx: &Context, cursor: Cursor) -> Result<Receipt, String> {
        self.operations.lock().unwrap().push("status");
        if cursor.handle.as_ref() != Some(&ctx.request_id) {
            return Err("wrong handle".into());
        }
        Ok(Receipt::new(State::Passed, ctx.request_id.clone()))
    }

    fn cancel(&self, _: &Context, _: Cursor) -> Result<Receipt, String> {
        Err("unexpected cancellation".into())
    }

    fn result(&self, ctx: &Context, cursor: Cursor) -> Result<Receipt, String> {
        self.operations.lock().unwrap().push("result");
        Ok(Receipt {
            summary: Some("complete".into()),
            report: cursor.handle,
            counts: vec![Counts {
                passed: 1,
                ..Default::default()
            }],
            ..Receipt::new(State::Passed, ctx.request_id.clone())
        })
    }
}

fn registration(release: &Path) -> (&'static Canary, Registration) {
    let canary: &'static Canary = Box::leak(Box::default());
    let fingerprint: &'static str = worker::fingerprint(release).unwrap().leak();
    let commands = Box::leak(Box::new([
        Command {
            name: READ,
            description: "Inspect the host context",
            input: EMPTY,
            category: Category::Read,
            handler: Handler::Call(inspect),
        },
        Command {
            name: START,
            description: "Start the canary",
            input: INPUT,
            category: Category::Execute,
            handler: Handler::Job(canary),
        },
        Command {
            name: DEVICE,
            description: "Manage a simulated device",
            input: INPUT,
            category: Category::Device,
            handler: Handler::Call(inspect),
        },
        Command {
            name: BUTTON,
            description: "Inspect a linked gesture",
            input: EMPTY,
            category: Category::Device,
            handler: Handler::Call(inspect),
        },
        Command {
            name: EXTERNAL,
            description: "Inspect an environment binding without making a request",
            input: r#"{"type":"object","additionalProperties":false,"required":["site"],"properties":{"site":{"type":"string"},"mode":{"type":"string"}}}"#,
            category: Category::External,
            handler: Handler::Call(inspect),
        },
    ]));
    (
        canary,
        Registration {
            plugin: PLUGIN,
            server: SERVER,
            revision: "1",
            fingerprints: Box::leak(Box::new([fingerprint])),
            commands,
        },
    )
}

fn fixture(base: &Path) -> Library {
    let root = base.join("profile");
    let project = base.join("suite");
    let extra = base.join("extra");
    let package = base.join("package");
    for path in [&root, &project, &extra, &package] {
        fs::create_dir(path).unwrap();
    }
    fs::write(
        root.join("projects.json"),
        json!([[project,{"name":"Canary","extra_dirs":[extra]}]]).to_string(),
    )
    .unwrap();
    let manifest = json!({
        "manifestVersion":1,"id":PLUGIN,"name":"Native canary","version":"1.0.0",
        "api":"^1.6","execution":"declarative",
        "contributes":{
            "context":["project","conversation"],
            "mcpServers":{(SERVER):{"command":"/usr/bin/false"}},
            "tools":{(SERVER):{
                (READ): {"category":"read"},
                (START): {"category":"execute","notifyChanges":true},
                (DEVICE): {"category":"device","destructiveWhen":{"kind":"reset"}},
                (BUTTON): {"category":"device","userAction":true,"uiOnly":true},
                (EXTERNAL): {
                    "category":"external",
                    "target":{"argument":"site","file":"targets.json","url":"url"},
                    "destructiveWhen":{"mode":"reset"}
                }
            }},
            "jobs":[{"id":"batch","title":"Batch","version":1,"schedule":true,
                "provider":{"kind":"mcp","server":SERVER,"execute":START},
                "input":serde_json::from_str::<Value>(INPUT).unwrap()}]
        }
    });
    fs::write(package.join(manifest::FILE), manifest.to_string()).unwrap();
    let mut draft = catalog::read_plugin(&package).unwrap();
    draft.plugin.scope = PluginScope::Project {
        root: project.clone(),
    };
    catalog::install_plugin(&root, draft).unwrap();
    Library::load(&root).unwrap()
}

fn invoke(
    gate: &Gate,
    tool: &'static str,
    args: Value,
    mut approval: Option<&dyn Fn(&Prompt)>,
) -> Result<Value, String> {
    let client = gate.client();
    let task = thread::spawn(move || client.call(SERVER, tool, &args));
    let deadline = Instant::now() + Duration::from_secs(6);
    while !task.is_finished() {
        if let Some(prompt) = gate.pending() {
            assert_eq!(prompt.server, SERVER);
            assert_eq!(prompt.tool, tool);
            approval.take().expect("unexpected approval")(&prompt);
        }
        assert!(Instant::now() < deadline, "approval did not finish");
        thread::sleep(Duration::from_millis(5));
    }
    assert!(approval.is_none(), "expected approval");
    task.join().unwrap()
}

#[test]
fn installed_native_service_uses_one_approved_start_and_recovers_by_lookup() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let library = fixture(&base);
    let root = base.join("profile");
    let project = base.join("suite");
    let extra = base.join("extra");
    let release = &library.plugins[0].dir;
    let (canary, reg) = registration(release);
    install(Box::leak(Box::new([reg])));
    let conversation = agent_core::ConversationId::new_v4();
    let gate = Gate::with_broker(Some(Broker::new(
        &root,
        &project,
        &root.join("canary-session"),
        &conversation.to_string(),
        library.mcp.clone(),
        false,
    )))
    .unwrap();
    gate.begin_turn(true, false, Some(conversation), false);
    let client = gate.client();
    assert_eq!(client.tools(SERVER).unwrap().len(), 4);
    let response = client.call(SERVER, READ, &json!({})).unwrap();
    let data = &response["structuredContent"];
    assert_eq!(
        serde_json::from_str::<Value>(response["content"][0]["text"].as_str().unwrap()).unwrap(),
        *data
    );
    assert_eq!(data["agent"], true);
    assert_eq!(data["conversation"], conversation.to_string());
    assert_eq!(data["name"], "Canary");
    assert_eq!(data["dirs"], json!([project, extra]));
    assert!(Path::new(data["storage"].as_str().unwrap()).starts_with(&root));
    assert!(gate.pending().is_none());

    let enabled = |on: bool| {
        Library::update(&root, |state| {
            state.mcp[0].on = on;
            Ok(())
        })
        .unwrap()
    };
    let input = json!({"kind":"local"});
    assert!(
        invoke(
            &gate,
            START,
            json!({"kind":"local","_meta":{"dolina/userGesture":true}}),
            None,
        )
        .is_err()
    );
    let approve = |prompt: &Prompt| {
        assert!(canary.starts.lock().unwrap().is_empty());
        assert!(gate.decide(prompt.id, true));
    };
    assert!(
        invoke(
            &gate,
            START,
            input.clone(),
            Some(&|prompt| {
                enabled(false);
                approve(prompt);
            })
        )
        .is_err()
    );
    assert!(canary.starts.lock().unwrap().is_empty());
    enabled(true);
    let receipt = invoke(&gate, START, input.clone(), Some(&approve)).unwrap();
    assert_eq!(receipt["structuredContent"]["state"], "running");
    {
        let starts = canary.starts.lock().unwrap();
        assert_eq!(starts.len(), 1);
        assert_eq!(starts[0].0, Origin::Agent);
        assert_eq!(receipt["structuredContent"]["handle"], starts[0].1);
        assert_eq!(starts[0].2, None);
    }
    assert!(jobs::changes(&root, &project, PLUGIN, SERVER, false) > 0);

    assert!(jobs::choices(&root, &extra).unwrap().is_empty());
    let mut choices = jobs::choices(&root, &project).unwrap();
    assert_eq!(choices.len(), 1);
    let binding = choices.pop().unwrap();
    assert_eq!(binding.input, input);
    let mut plan = Plan {
        model_route: None,
        id: PLAN,
        name: "Scheduled canary".into(),
        project: project.clone(),
        agent: "plugin".into(),
        job: Some(binding),
        repeat: Repeat::Daily,
        weekday: 0,
        time: Default::default(),
        prompt: String::new(),
        enabled: true,
        since: 0,
        trigger: None,
        after: None,
    };
    let mut journal = Journal::default();
    let at = agent_core::now_ms();
    assert!(journal.register_plugin(&plan, at, true).is_none());
    plan.job.as_mut().unwrap().approved = true;
    journal.plans.push(plan.clone());
    let job = journal.register_plugin(&plan, at, true).unwrap();
    assert!(journal.register_plugin(&plan, at, true).is_none());
    journal.save(&root).unwrap();
    let accepted = job.step(&root, true).unwrap();
    assert_eq!(accepted.handle.as_ref(), Some(&job.request));

    // Simulate losing the first reply before it reaches the on-disk journal.
    let mut restored = Journal::load(&root).unwrap().runs.remove(0).job.unwrap();
    assert!(restored.handle.is_none());
    // Plans from before the linked provider existed only approved the process.
    // Matching command names and package bytes cannot transfer that approval.
    let mut legacy = serde_json::to_value(&restored).unwrap();
    assert!(
        legacy["binding"]
            .as_object_mut()
            .unwrap()
            .remove("native_revision")
            .is_some()
    );
    let legacy: jobs::Execution = serde_json::from_value(legacy).unwrap();
    assert!(
        legacy
            .step(&root, false)
            .unwrap_err()
            .contains("任务执行程序已切换或更新")
    );
    assert!(canary.operations.lock().unwrap().is_empty());
    let recovered = restored.step(&root, false).unwrap();
    assert_eq!(recovered.handle, accepted.handle);
    restored.handle = recovered.handle;
    enabled(false);
    assert!(restored.step(&root, false).is_err());
    enabled(true);
    let result = restored.step(&root, false).unwrap();
    assert_eq!(result.state, "passed");
    assert_eq!(result.report, accepted.handle);
    assert_eq!(result.counts[0].passed, 1);
    assert_eq!(
        *canary.operations.lock().unwrap(),
        ["lookup", "status", "result"]
    );
    let starts = canary.starts.lock().unwrap().clone();
    assert_eq!(starts.len(), 2);
    assert_eq!(
        starts[1],
        (
            Origin::Plan {
                id: PLAN,
                title: Some(plan.name)
            },
            job.request,
            Some(SCOPE.into())
        )
    );

    host_tools_require_a_linked_gesture_or_a_project_approval(
        &root, &project, &library, &gate, canary,
    );
    gate.begin_turn(true, true, Some(conversation), true);
    invoke(&gate, START, input.clone(), None).unwrap();
    assert!(gate.take_events().is_empty());
    assert!(Library::load(&root).unwrap().mcp_write_rules.is_empty());
    assert!(invoke(&gate, BUTTON, json!({}), None).is_err());
    invoke(&gate, DEVICE, json!({"kind":"boot"}), None).unwrap();
    let deny = |prompt: &Prompt| assert!(gate.decide(prompt.id, false));
    assert!(invoke(&gate, DEVICE, json!({"kind":"reset"}), Some(&deny)).is_err());
    gate.set_full_access(false);
    assert!(invoke(&gate, DEVICE, json!({"kind":"boot"}), Some(&|prompt| {
        gate.set_full_access(true);
        assert_eq!(gate.pending().unwrap().id, prompt.id);
        deny(prompt);
    })).is_err());
    gate.set_full_access(false);
    assert!(invoke(&gate, START, input.clone(), Some(&deny)).is_err());
    gate.set_full_access(true);
    invoke(&gate, START, input.clone(), None).unwrap();
    // A handoff keeps the receiving conversation's full access.
    gate.begin_turn(true, false, Some(conversation), true);
    invoke(&gate, START, input.clone(), None).unwrap();
    assert!(invoke(&gate, DEVICE, json!({"kind":"reset"}), Some(&deny)).is_err());
    gate.begin_turn(true, true, Some(conversation), true);
    external_tools_bind_and_recheck_the_reviewed_destination(&root, &project, &library, &gate);

    // A matching service name and a previously valid descriptor are not a
    // substitute for the exact installed snapshot.
    fs::write(release.join("changed"), "unreviewed").unwrap();
    assert!(client.call(SERVER, READ, &json!({})).is_err());
    assert!(restored.step(&root, false).is_err());
}

fn host_tools_require_a_linked_gesture_or_a_project_approval(
    root: &Path,
    project: &Path,
    library: &Library,
    gate: &Gate,
    canary: &Canary,
) {
    let server = library.mcp[0].clone();
    let read = ReadMcp::open(root, project, server.clone()).unwrap();
    let info = read.call(SERVER, READ, &json!({})).unwrap();
    assert_eq!(info["host"], true);
    assert!(info["conversation"].is_null());
    assert!(read.call(SERVER, START, &json!({"kind":"local"})).is_err());

    let action = |tool, args, buttons| {
        service_action(
            root,
            project,
            &library.plugins[0],
            server.clone(),
            tool,
            args,
            buttons,
        )
    };
    assert!(invoke(gate, BUTTON, json!({}), None).is_err());
    assert!(action(BUTTON, json!({}), &[]).is_err());
    let button = action(BUTTON, json!({}), &[BUTTON]).unwrap();
    assert_eq!(button["structuredContent"]["button"], true);
    assert!(button["structuredContent"]["conversation"].is_null());

    // A linked surface cannot turn an ordinary job into a gesture by listing
    // its name. The project's existing execute grant is the only authority.
    let start = || action(START, json!({"kind":"local"}), &[START]);
    assert!(start().unwrap_err().contains("项目授权"));
    assert_eq!(canary.starts.lock().unwrap().len(), 2);
    gate.begin_with_project_rules(true, true);
    invoke(
        gate,
        START,
        json!({"kind":"local"}),
        Some(&|prompt| {
            assert!(gate.remember(prompt.id));
        }),
    )
    .unwrap();
    start().unwrap();
    {
        let starts = canary.starts.lock().unwrap();
        assert_eq!(starts.len(), 4);
        assert_eq!(starts[2].0, Origin::Agent);
        assert_eq!(starts[3].0, Origin::Host);
        assert!(starts[3].2.is_none());
    }
    Library::load(root).unwrap().mcp_write_rules[0]
        .revoke(root)
        .unwrap();
    assert!(start().unwrap_err().contains("项目授权"));
    assert_eq!(canary.starts.lock().unwrap().len(), 4);
}

fn external_tools_bind_and_recheck_the_reviewed_destination(
    root: &Path,
    project: &Path,
    library: &Library,
    gate: &Gate,
) {
    use sha2::{Digest, Sha256};
    let path = project.join("targets.json");
    let input = json!({"site":"local"});
    let call = |approve: Option<&dyn Fn(&Prompt)>| invoke(gate, EXTERNAL, input.clone(), approve);
    assert!(call(None).is_err());
    fs::write(
        &path,
        r#"{"local":{"url":"https://example.invalid/?query=1"}}"#,
    )
    .unwrap();
    assert!(call(None).is_err());
    let reviewed = r#"{"local":{"url":"https://example.invalid/"}}"#;
    let digest = format!("{:x}", Sha256::digest(reviewed.as_bytes()));
    fs::write(&path, reviewed).unwrap();
    assert!(
        call(Some(&|prompt| {
            assert_eq!(
                prompt.category.as_ref().unwrap().digest.as_ref(),
                Some(&digest)
            );
            fs::write(&path, r#"{"local":{"url":"https://other.invalid/"}}"#).unwrap();
            assert!(gate.decide(prompt.id, true));
        }))
        .is_err()
    );

    fs::write(&path, reviewed).unwrap();
    let result = call(Some(&|prompt| assert!(gate.remember(prompt.id)))).unwrap();
    assert_eq!(result["structuredContent"]["digest"], digest);
    assert_eq!(call(None).unwrap()["structuredContent"]["digest"], digest);
    let destructive = invoke(
        gate,
        EXTERNAL,
        json!({"site":"local","mode":"reset"}),
        Some(&|prompt| {
            let category = prompt.category.as_ref().unwrap();
            assert_eq!(category.kind, "destructive");
            assert_eq!(category.digest.as_ref(), Some(&digest));
            assert!(prompt.project_rule.is_none());
            assert!(gate.decide(prompt.id, true));
        }),
    )
    .unwrap();
    assert_eq!(destructive["structuredContent"]["digest"], digest);

    // Manual activation grants the turn access to the tool, not the project's
    // pre-existing authorization. A reviewed destination is still mandatory.
    Library::update(root, |state| {
        state.plugins[0].scope = PluginScope::Manual;
        Ok(())
    })
    .unwrap();
    let broker = Broker::new(
        root,
        project,
        &root.join("manual"),
        "manual",
        library.mcp.clone(),
        false,
    )
    .with_plugin_grants([(PLUGIN.to_owned(), library.plugins[0].dir.clone())].into());
    let manual = Gate::with_broker(Some(broker)).unwrap();
    manual.begin_with_project_rules(true, true);
    let response = invoke(
        &manual,
        EXTERNAL,
        input.clone(),
        Some(&|prompt| {
            assert!(prompt.project_rule.is_none());
            assert!(manual.decide(prompt.id, true));
        }),
    )
    .unwrap();
    assert_eq!(response["structuredContent"]["digest"], digest);
    fs::remove_file(&path).unwrap();
    assert!(invoke(&manual, EXTERNAL, input, None).is_err());
    Library::update(root, |state| {
        state.plugins[0].scope = library.plugins[0].scope.clone();
        Ok(())
    })
    .unwrap();
}

#[test]
fn projectless_chats_omit_the_project_and_keep_separate_storage() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let library = fixture(&base);
    let root = base.join("profile");
    let (_, reg) = registration(&library.plugins[0].dir);
    let binding = Binding::review(&reg, &library.plugins[0], &library.mcp[0]).unwrap();
    let read = |chat: &str| {
        let dir = root.join("chats").join(chat);
        let project = Project {
            name: "Chat".into(),
            root: dir.clone(),
            dirs: vec![dir],
        };
        let caller = Caller {
            root: &root,
            project: &project,
            origin: Origin::Agent,
        };
        let params = json!({"name":READ, "arguments":{}, "_meta":{
            "dolina/sourceConversation":chat,
            "dolina/environmentDigest":"0".repeat(64)
        }});
        let result = binding
            .call(&caller, params, Duration::from_secs(2), &|| Ok(()))
            .unwrap();
        let data = &result["structuredContent"];
        assert_eq!(data["conversation"], chat);
        assert!(data["name"].is_null() && data["dirs"].is_null() && data["digest"].is_null());
        data["storage"].clone()
    };
    assert_ne!(read("a"), read("b"));
}

#[test]
fn external_registration_and_calls_require_a_host_binding() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let library = fixture(&base);
    let (plugin, server) = (&library.plugins[0], &library.mcp[0]);
    let (_, reg) = registration(&plugin.dir);
    let mut commands = reg.commands.to_vec();
    commands
        .iter_mut()
        .find(|cmd| cmd.name == EXTERNAL)
        .unwrap()
        .input = EMPTY;
    let invalid = Registration {
        commands: commands.leak(),
        ..reg
    };
    assert!(Binding::review(&invalid, plugin, server).is_err());
    let binding = Binding::review(&reg, plugin, server).unwrap();
    let project = Project {
        name: "Canary".into(),
        root: base.join("suite"),
        dirs: vec![],
    };
    let root = base.join("profile");
    let caller = Caller {
        root: &root,
        project: &project,
        origin: Origin::Agent,
    };
    for digest in [Value::Null, json!("bad"), json!("G".repeat(64))] {
        let params = json!({"name":EXTERNAL, "arguments":{"site":"local"},
            "_meta":{"dolina/environmentDigest":digest}});
        assert!(
            binding
                .call(&caller, params, Duration::from_secs(2), &|| Ok(()))
                .is_err()
        );
    }
}

#[test]
fn local_review_rejects_ambiguous_or_misdeclared_commands() {
    // Check candidates directly. The process-wide registry belongs exclusively
    // to the installation test, which may be running at the same time.
    let tmp = tempfile::tempdir().unwrap();
    let library = fixture(&tmp.path().canonicalize().unwrap());
    let (plugin, server) = (&library.plugins[0], &library.mcp[0]);
    let (_, reg) = registration(&plugin.dir);
    assert!(entry(&[reg], server).unwrap().is_some());
    assert!(entry(&[reg, reg], server).is_err());
    assert!(Binding::review(&reg, plugin, server).is_ok());

    let [read, start] = [reg.commands[0], reg.commands[1]];
    for commands in [
        [read, read],
        [
            Command {
                category: Category::Execute,
                ..read
            },
            start,
        ],
        [
            read,
            Command {
                category: Category::Read,
                ..start
            },
        ],
        [Command { input: "{", ..read }, start],
        [
            Command {
                input: r#"{"type":"object","additionalProperties":true,"properties":{}}"#,
                ..read
            },
            start,
        ],
        [
            read,
            Command {
                input: read.input,
                ..start
            },
        ],
        [
            read,
            Command {
                handler: read.handler,
                ..start
            },
        ],
        [
            Command {
                handler: start.handler,
                ..read
            },
            start,
        ],
    ] {
        let invalid = Registration {
            commands: [commands.as_slice(), &reg.commands[2..]].concat().leak(),
            ..reg
        };
        assert!(matches!(Binding::review(&invalid, plugin, server), Err(e) if e == super::INVALID));
    }
}

fn context(timeout: Duration) -> Context {
    Context {
        origin: Origin::Host,
        request_id: "canary".into(),
        project: None,
        conversation: None,
        storage: "unused".into(),
        environment_digest: None,
        deadline: Instant::now() + timeout,
        cancelled: Default::default(),
    }
}

#[test]
fn dispatch_cancels_in_flight_work_on_revocation_or_timeout() {
    let bound = Duration::from_secs(5);
    for revoke in [true, false] {
        let ctx = context(if revoke {
            bound
        } else {
            Duration::from_millis(250)
        });
        let flag = ctx.cancelled.clone();
        let (started, running) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let (done, ended) = mpsc::channel();
        // The revocation takes place after dispatch, not during preflight.
        let check = || {
            if revoke && running.try_recv().is_ok() {
                Err("revoked".into())
            } else {
                Ok(())
            }
        };
        let error = dispatch(ctx, &check, move |cx| {
            started.send(()).unwrap();
            blocked.recv_timeout(bound).unwrap();
            done.send(cx.check().is_err()).unwrap();
            Ok(json!({"late":true}))
        })
        .unwrap_err();
        if revoke {
            assert_eq!(error, "revoked");
        } else {
            assert!(error.contains("超时"));
        }
        assert!(flag.load(Ordering::Acquire));
        release.send(()).unwrap();
        assert!(ended.recv_timeout(bound).unwrap());
    }
}

#[test]
fn dispatch_contains_panics_and_rejects_expired_calls_before_execution() {
    let live = || context(Duration::from_secs(5));
    let error = dispatch(context(Duration::ZERO), &|| Ok(()), |_| {
        panic!("must not start")
    })
    .unwrap_err();
    assert!(error.contains("超时"));
    let error = dispatch(live(), &|| Ok(()), |_| panic!("handler detail")).unwrap_err();
    assert!(error.contains("异常退出") && !error.contains("handler detail"));
    assert_eq!(dispatch(live(), &|| Ok(()), |_| Ok(json!(42))).unwrap(), 42);
}

#[test]
fn invalid_receipts_cannot_change_identity_rewind_progress_or_finish_early() {
    let empty = Cursor::default();
    let current = Cursor {
        handle: Some("owned".into()),
        cursor: 5,
    };
    let running = || Receipt::new(State::Running, "owned");
    assert_eq!(
        receipt(Receipt::missing(), "lookup", &empty).unwrap(),
        json!({"state":"missing"})
    );
    assert!(receipt(Receipt::missing(), "start", &empty).is_err());
    assert!(
        receipt(
            Receipt {
                handle: Some("owned".into()),
                ..Receipt::missing()
            },
            "lookup",
            &empty
        )
        .is_err()
    );
    for handle in [String::new(), "bad\nhandle".into(), "a".repeat(161)] {
        assert!(receipt(Receipt::new(State::Queued, handle), "start", &empty).is_err());
    }
    for reply in [
        Receipt {
            handle: None,
            ..running()
        },
        Receipt::new(State::Running, "foreign"),
        Receipt {
            cursor: 4,
            ..running()
        },
        Receipt {
            cursor: 0,
            progress: Some(json!({"run":{"runId":"owned","state":"running"}})),
            ..running()
        },
        Receipt {
            cursor: 6,
            progress: Some(json!({"run":{"runId":"foreign","state":"running"}})),
            ..running()
        },
        Receipt {
            cursor: 6,
            progress: Some(json!({"run":{"runId":"owned","state":"passed"}})),
            ..running()
        },
    ] {
        assert_eq!(
            receipt(reply, "status", &current).unwrap_err(),
            super::BAD_REPLY
        );
    }
    assert!(receipt(running(), "result", &current).is_err());
    let done = receipt(Receipt::new(State::Passed, "owned"), "result", &current).unwrap();
    assert_eq!(done, json!({"state":"passed","handle":"owned"}));
}
