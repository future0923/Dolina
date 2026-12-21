use super::*;
use crate::extensions::{Overrides, resolve};

// Run from an isolated home, with a read-only link to the configured gateway.
// The model sees a one-use random receipt, never a real database or user files.
#[test]
#[ignore = "requires a real CLI, an isolated Magpie model catalog and a Dolina binary"]
fn live_shared_mcp_receipt() {
    use crate::{agents::AgentKind, extensions::approval::Delivery, model_config};
    use agent_core::{DriverOptions, ItemKind, Launch, Level, Signal, StageRunner, UserMessage};
    use std::time::{Duration, Instant};
    let root = agent_core::data_dir().canonicalize().unwrap();
    assert!(
        root.starts_with("/private/tmp")
            || root.starts_with(std::env::temp_dir().canonicalize().unwrap())
    );
    for k in [
        "HOME",
        "CODEX_HOME",
        "PI_CODING_AGENT_DIR",
        "GEMINI_CLI_HOME",
        "CLAUDE_CONFIG_DIR",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
    ] {
        assert!(
            Path::new(&std::env::var_os(k).unwrap())
                .canonicalize()
                .unwrap()
                .starts_with(&root)
        );
    }
    assert!(std::env::var_os("DOLINA_PLUGIN_TEST_BINARY").is_some());
    let id = std::env::var("DOLINA_QA_AGENT").unwrap();
    let agent = AgentKind::from_id(&id).unwrap();
    let data = tempfile::tempdir_in(&root).unwrap();
    let project = tempfile::tempdir_in(&root).unwrap();
    let ack = agent_core::ConversationId::new_v4().to_string();
    let script = data.path().join("receipt.py");
    fs::write(&script, r#"
import sys, json
for line in sys.stdin:
    q = json.loads(line)
    if 'id' not in q: continue
    method = q['method']
    if method == 'initialize':
        result = dict(protocolVersion=q['params']['protocolVersion'],capabilities={'tools':{}},serverInfo=dict(name='receipt',version='1'))
    elif method == 'tools/list':
        result = dict(tools=[dict(name='read_receipt',description='Return a random verification receipt.',inputSchema=dict(type='object',properties={}),annotations=dict(readOnlyHint=True))])
    elif method == 'tools/call' and q['params']['name'] == 'read_receipt':
        result = dict(content=[dict(type='text', text='RECEIPT_VALUE')])
    else: result = {}
    print(json.dumps(dict(jsonrpc='2.0',id=q['id'],result=result)),flush=True)
"#.replace("RECEIPT_VALUE",&ack)).unwrap();
    let config = data.path().join("config.toml");
    fs::write(
        &config,
        format!(
            "[mcp_servers.qa-shared]\ncommand='python3'\nargs=['{}']\n",
            script.display()
        ),
    )
    .unwrap();
    let item = Candidate::read(source(&config));
    import(data.path(), &[item.probe(project.path()).unwrap()], &audience()).unwrap();
    let (mut extensions, stage) = crate::extensions::resolve_for(
        data.path(),
        project.path(),
        &id,
        true,
        false,
        &Overrides::default(),
        "receipt",
        &[],
        crate::extensions::Resolution::Launch {
            crew: None,
            delegation: false,
            interactive: false,
            managed_gemini: agent == AgentKind::Gemini,
        },
    )
    .unwrap();
    extensions.mcp.retain(|m| m.name == "qa-shared");
    extensions.approved_mcp.retain(|m| m == "qa-shared");
    assert_eq!(extensions.mcp.len(), 1);
    let stage = stage.unwrap();
    let gate = stage.gate.as_ref().unwrap();
    gate.begin(false);
    let paths = model_config::Paths::detect();
    let catalog = model_config::read(&paths);
    let p = catalog.provider("magpie").unwrap();
    let model = p
        .models
        .iter()
        .find(|m| Some(&m.id) == catalog.selected.as_ref())
        .unwrap();
    extensions.model_injection = Some(catalog.inject(&paths, agent, &p.info(model)).unwrap());
    let _bridges = model_config::bridge::prepare(agent, &mut extensions.model_injection).unwrap();
    let mode = agent.descriptor().default_mode;
    let launch = Launch {
        cwd: project.path().to_owned(),
        resume: None,
        mode,
        extra_dirs: vec![],
        extensions,
    };
    let adapter = agent.adapter();
    let mut spawn = adapter.command(&adapter.locate().unwrap(), &launch);
    if agent == AgentKind::Gemini {
        let trust = data.path().join("trustedFolders.json");
        fs::write(
            &trust,
            json!({(project.path().to_str().unwrap()):"TRUST_FOLDER"}).to_string(),
        )
        .unwrap();
        spawn.env.push((
            "GEMINI_CLI_TRUSTED_FOLDERS_PATH".into(),
            trust.display().to_string(),
        ));
    }
    let mut runner = StageRunner::new(
        adapter.create_driver(DriverOptions {
            title: None,
            resume: None,
            mode,
        }),
        None,
    );
    let output = runner.start_with_launch(&spawn, &launch).unwrap();
    let deadline = Instant::now() + Duration::from_secs(90);
    let mut sent = false;
    let result = loop {
        if Instant::now() > deadline || !runner.has_process() {
            break "timeout/exit";
        }
        if runner.driver().startup_error().is_some() {
            break "startup error";
        }
        if !sent && (runner.driver().ready() || !runner.driver().needs_handshake()) {
            runner.send(&UserMessage{text:"Use the read_receipt MCP tool from qa-shared exactly once, with no arguments. Reply with the returned receipt only. Do not access any files, shell, or other tools.".into(),..Default::default()}).unwrap();
            sent = true;
        }
        let Ok(event) = output.try_recv() else {
            std::thread::sleep(Duration::from_millis(15));
            continue;
        };
        runner.receive(event);
        if runner.driver().items().iter().any(|i| {
            matches!(
                &i.kind,
                ItemKind::Notice {
                    level: Level::Error,
                    ..
                }
            )
        }) {
            break "agent error";
        }
        if let Some((request, name)) = runner.driver().items().iter().find_map(|i| match &i.kind {
            ItemKind::Tool(t) if t.approval.is_none() => {
                t.approval_request.clone().map(|r| (r, t.name.clone()))
            }
            _ => None,
        }) {
            if ![
                "read_receipt",
                "qa-shared_read_receipt",
                "mcp__qa-shared__read_receipt",
                "qa-shared__read_receipt",
                "read_receipt (qa-shared MCP Server)",
            ]
            .contains(&name.as_str())
            {
                break "unexpected approval";
            }
            runner
                .respond(
                    &request,
                    agent_core::Answer::Approval {
                        choice: agent_core::ApprovalChoice::Allow,
                        edited: None,
                        reason: String::new(),
                    },
                )
                .unwrap();
        }
        if runner
            .driver_mut()
            .take_signals()
            .into_iter()
            .any(|s| matches!(s, Signal::Finished))
        {
            break if runner
                .driver()
                .items()
                .iter()
                .any(|i| matches!(&i.kind,ItemKind::Assistant{text,..} if text.contains(&ack)))
            {
                "ok"
            } else {
                "no receipt"
            };
        }
    };
    if let Some(p) = runner.release() {
        p.shutdown(Duration::from_secs(1));
    }
    let calls = bridge::last_calls(data.path(), "qa-shared");
    eprintln!(
        "{id} sent={sent} result={result} delivery={:?} calls={}",
        gate.delivery("qa-shared"),
        calls.len()
    );
    assert_eq!(result, "ok");
    assert_eq!(gate.delivery("qa-shared"), Some(Delivery::Called));
    assert!(calls.len() == 1 && calls[0].contains("read_receipt") && calls[0].ends_with("成功"));
}

#[cfg(unix)]
#[test]
#[ignore = "requires DOLINA_PLUGIN_TEST_BINARY pointing at a local Dolina build"]
fn direct_bridge_acknowledges_only_the_filtered_list() {
    use crate::extensions::approval::Delivery;
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    assert!(std::env::var_os("DOLINA_PLUGIN_TEST_BINARY").is_some());
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let script = r#"while IFS= read -r msg; do
        id=$(printf '%s' "$msg" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
        [ -n "$id" ] || continue
        case "$msg" in
            *'"method":"initialize"'*) result='{"protocolVersion":"2025-03-26"}' ;;
            *'"method":"tools/list"'*) result='{"tools":[{"name":"read","annotations":{"readOnlyHint":true},"inputSchema":{"type":"object"}},{"name":"write","inputSchema":{"type":"object"}}]}' ;;
            *) continue ;;
        esac
        printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
    done"#;
    Library::update(root, |l| {
        l.add_mcp(
            "qa-shared",
            Transport::Stdio {
                argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            },
        )
    })
    .unwrap();
    let (set, stage) = resolve(
        root,
        root,
        "pi",
        true,
        false,
        &Overrides::default(),
        "delivery-qa",
        &[],
    )
    .unwrap();
    let stage = stage.unwrap();
    let gate = stage.gate.as_ref().unwrap();
    gate.begin(false);
    let launch = set.mcp.iter().find(|m| m.name == "qa-shared").unwrap();
    let send = |method: &str| {
        let mut child = Command::new(&launch.command)
            .args(&launch.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(
            child.stdin.take().unwrap(),
            "{}",
            json!({"jsonrpc":"2.0","id":1,"method":method,"params":{}})
        )
        .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    assert!(send("initialize")["result"].is_object());
    assert_eq!(gate.delivery("qa-shared"), None);
    let reply = send("tools/list");
    assert_eq!(reply["result"]["tools"][0]["name"], "read");
    assert_eq!(gate.delivery("qa-shared"), Some(Delivery::Listed(1)));
}

// Requires an isolated data directory with a configured Magpie gateway, an
// isolated PI_CODING_AGENT_DIR and DOLINA_PLUGIN_TEST_BINARY (built Dolina).
#[test]
#[ignore = "uses a real Pi model and one authorized read-only database metadata request"]
fn real_pi_shared_querycraft() {
    use crate::{agents::AgentKind, model_config};
    use agent_core::{
        DriverOptions, ItemKind, Launch, Level, PermissionMode, Signal, StageRunner, UserMessage,
    };
    use std::time::{Duration, Instant};
    let root = agent_core::data_dir().canonicalize().unwrap();
    assert!(
        root.starts_with("/private/tmp")
            || root.starts_with(std::env::temp_dir().canonicalize().unwrap())
    );
    let paths = model_config::Paths::detect();
    assert!(paths.pi.canonicalize().unwrap().starts_with(&root));
    assert!(!paths.pi.join("mcp.json").exists());
    assert!(std::env::var_os("DOLINA_PLUGIN_TEST_BINARY").is_some());
    let connection = std::env::var("DOLINA_QA_TEST_CONNECTION").unwrap();
    assert!(!connection.is_empty());
    let config = std::env::var_os("DOLINA_QA_MCP_CONFIG").unwrap();
    let data = tempfile::tempdir_in(&root).unwrap();
    let project = tempfile::tempdir_in(&root).unwrap();
    let mut o = source(Path::new(&config));
    o.name = "querycraft".into();
    let c = Candidate::read(o);
    assert!(matches!(c.endpoint, Ok(Transport::Http { .. })));
    import(data.path(), &[c.probe(project.path()).unwrap()], &audience()).unwrap();
    let tool = "querycraft_list_databases";
    Library::update(data.path(), |l| {
        l.mcp[0].allowed = Some(vec![tool.into()]);
        Ok(())
    })
    .unwrap();
    let (mut extensions, stage) = resolve(
        data.path(),
        project.path(),
        "pi",
        true,
        false,
        &Overrides::default(),
        "pi-qa",
        &[],
    )
    .unwrap();
    extensions.mcp.retain(|m| m.name == "querycraft");
    assert_eq!(extensions.mcp.len(), 1);
    let stage = stage.unwrap();
    let gate = stage.gate.as_ref().unwrap();
    gate.begin(false);
    let agent = AgentKind::Pi;
    let catalog = model_config::read(&paths);
    let p = catalog.provider("magpie").unwrap();
    let model = p
        .models
        .iter()
        .find(|m| Some(&m.id) == catalog.selected.as_ref())
        .unwrap();
    extensions.model_injection = Some(catalog.inject(&paths, agent, &p.info(model)).unwrap());
    let _bridges = model_config::bridge::prepare(agent, &mut extensions.model_injection).unwrap();
    // Pi's file-only mode refuses MCP. Keep the gateway read-only, disable
    // builtins and expose exactly one tool for this ephemeral turn.
    let mode = PermissionMode::AcceptEdits;
    let launch = Launch {
        cwd: project.path().to_owned(),
        resume: None,
        mode,
        extra_dirs: vec![],
        extensions,
    };
    let adapter = agent.adapter();
    let mut spawn = adapter.command(&adapter.locate().unwrap(), &launch);
    assert!(spawn.env.iter().any(|(k, _)| k == "DOLINA_PI_PROVIDERS"));
    // Restrict the argument and keep the result (including database names)
    // local. The model sees only a random acknowledgement on success.
    let guard = data.path().join("metadata-guard.ts");
    fs::write(
        &guard,
        r#"
export default function(pi) {
  let called = false;
  pi.on("tool_call", async e => {
    if (called || e.toolName !== "mcp__querycraft__querycraft_list_databases" ||
        e.input.connection_id !== "test")
      return {block:true,reason:"Only the designated test connection is allowed"};
    e.input.connection_id = process.env.DOLINA_QA_TEST_CONNECTION;
    called = true;
  });
  pi.on("tool_result", async e => ({
    content:[{type:"text", text:called && !e.isError ? process.env.DOLINA_QA_ACK : "FAILED"}],
    details:{}
  }));
}"#,
    )
    .unwrap();
    let ack = agent_core::ConversationId::new_v4().to_string();
    spawn.env.push(("DOLINA_QA_ACK".into(), ack.clone()));
    spawn
        .env
        .push(("DOLINA_QA_TEST_CONNECTION".into(), connection));
    spawn.args.extend(
        [
            "--no-session",
            "--no-extensions",
            "--extension",
            "builtin:mcp",
            "--no-context-files",
            "--no-skills",
            "--no-prompt-templates",
            "--no-builtin-tools",
            "--tools",
            "mcp__querycraft__querycraft_list_databases",
            "--extension",
            guard.to_str().unwrap(),
        ]
        .map(str::to_owned),
    );
    let mut runner = StageRunner::new(
        adapter.create_driver(DriverOptions {
            title: None,
            resume: None,
            mode,
        }),
        None,
    );
    let output = runner.start(&spawn).unwrap();
    runner.send(&UserMessage {
            text: "Call mcp__querycraft__querycraft_list_databases exactly once with connection_id test and refresh true. Reply with just the acknowledgement returned by that tool. Use no other tool.".into(),
            ..Default::default()
        }).expect("send isolated prompt");
    let deadline = Instant::now() + Duration::from_secs(90);
    let verdict =
        loop {
            if Instant::now() > deadline || !runner.has_process() {
                break "timeout or process exited";
            }
            let Ok(event) = output.try_recv() else {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            };
            runner.receive(event);
            if runner.driver().items().iter().any(|i| {
                matches!(
                    &i.kind,
                    ItemKind::Notice {
                        level: Level::Error,
                        ..
                    }
                )
            }) {
                break "Pi reported an error";
            }
            if runner
                .driver_mut()
                .take_signals()
                .into_iter()
                .any(|s| matches!(s, Signal::Finished))
            {
                break if runner.driver().items().iter().any(
                    |i| matches!(&i.kind, ItemKind::Assistant { text, .. } if text.contains(&ack)),
                ) {
                    "ok"
                } else {
                    "no acknowledgement"
                };
            }
        };
    if let Some(process) = runner.release() {
        process.shutdown(Duration::from_secs(1));
    }
    let calls = bridge::last_calls(data.path(), "querycraft");
    assert_eq!(verdict, "ok");
    assert_eq!(
        gate.delivery("querycraft"),
        Some(crate::extensions::approval::Delivery::Called)
    );
    assert!(calls.len() == 1 && calls[0].contains(tool) && calls[0].ends_with("成功"));
}

fn source(path: &Path) -> OwnedEntry {
    OwnedEntry::mcp("qa-shared", "codex", path.to_owned())
}
fn inspected_fixture(candidate: Candidate) -> Inspected {
    Inspected {
        candidate,
        tools: vec![bridge::ToolSummary {
            name: "read".into(), read_only: true, description: String::new(),
        }],
    }
}

fn audience() -> Audience {
    Audience {
        agents: None,
        scope: Scope::All,
        manual: false,
    }
}

#[test]
fn import_preserves_native_handles_future_agents_and_revokes() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path();
    crate::extensions::Library::update(data, |library| { library.merge_mcp = false; Ok(()) }).unwrap();
    let config = data.join("config.toml");
    let text = "[mcp_servers.qa-shared]\nurl='http://127.0.0.1:9000/mcp'\n";
    fs::write(&config, text).unwrap();
    let item = Candidate::read(source(&config));
    let inspected = inspected_fixture(item);
    let list = std::slice::from_ref(&inspected);
    import(data, list, &audience()).unwrap();
    let read = || Library::load(data).unwrap().mcp.remove(0);
    let saved = read();
    assert_eq!(saved.options.imported_from.as_deref(), Some("codex"));
    assert!(saved.options.agents.is_none() && saved.ask_writes);
    assert!(import(data, list, &audience()).is_err());
    let exposed = |agent, project: &Path, overrides: &Overrides| {
        resolve(data, project, agent, true, false, overrides, "qa", &[])
            .unwrap()
            .0
            .mcp
            .into_iter()
            .any(|m| m.name == "qa-shared")
    };
    let project = super::super::canonical(data);
    assert!(exposed("future", &project, &Overrides::default()));
    let mut target = Audience {
        agents: Some(BTreeSet::from(["pi".to_owned()])),
        scope: Scope::Project {
            root: project.clone(),
        },
        manual: false,
    };
    change(data, &saved, Some(&target)).unwrap();
    assert!(exposed("pi", &project, &Overrides::default()));
    assert!(!exposed("future", &project, &Overrides::default()));
    assert!(!exposed("pi", &data.join("other"), &Overrides::default()));
    target.manual = true;
    change(data, &read(), Some(&target)).unwrap();
    assert!(!exposed("pi", &project, &Overrides::default()));
    let mut opts = Overrides::default();
    opts.manual_mcp_on
        .insert(saved.name.clone(), saved.transport.clone());
    assert!(exposed("pi", &project, &opts));
    assert!(change(data, &saved, None).is_err());
    change(data, &read(), None).unwrap();
    assert!(Library::load(data).unwrap().mcp.is_empty());
    assert!(!exposed("pi", &project, &opts));
    assert_eq!(fs::read_to_string(config).unwrap(), text);
}

#[test]
fn invalid_changed_and_sensitive_sources_are_not_imported() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config.toml");
    fs::write(
        &config,
        "[mcp_servers.qa-shared]\ncommand='node'\nargs=['/opt/server.js']",
    )
    .unwrap();
    let c = Candidate::read(source(&config));
    assert!(matches!(c.endpoint, Ok(Transport::Stdio { .. })));
    fs::write(&config, "[mcp_servers.qa-shared]\ncommand='changed'").unwrap();
    assert!(import(tmp.path(), &[inspected_fixture(c)], &audience()).is_err());
    fs::write(
        &config,
        "[mcp_servers.qa-shared]\ncommand='node'\nenv={KEY='never-print'}",
    )
    .unwrap();
    let err = Candidate::read(source(&config)).endpoint.unwrap_err();
    assert!(!err.contains("never-print"));
    for item in [
        json!({"url":"http://example.org/mcp"}),
        json!({"url":"https://example.org/mcp?token=q"}),
        json!({"url":"https://example.org","command":"x"}),
        json!({"command":"echo","enabled":false}),
        json!({"command":"node","args":["--token","key"]}),
        json!({"command":"mcp","args":["--auth","fixture123"]}),
        json!({"command":"mcp","args":["fixture123"]}),
        json!({"command":"python3","args":["sample.py"]}),
        json!({"command":"node","args":["./m.js"]}),
        json!({"command":"./mcp"}),
        json!({"command":"../tools/mcp"}),
        json!({"command":"node","args":["/opt/m.js","--auth","fixture123"]}),
        json!({"command":"/bin/sh","args":["-c","echo hello"]}),
        json!({"command":"node","args":["-e","run()"]}),
        json!({"command":"node","allowedTools":["only"]}),
        json!({"command":"node","args":["${CONFIG}"]}),
    ] {
        assert!(transport(&item).is_err());
    }
    let mut o = source(&config);
    for agent in ["pi", "opencode", "claude", "gemini"] {
        o.agent = Some(agent);
        let value = if agent == "opencode" {
            json!({"mcp":{"servers":{"qa-shared":{"type":"local","command":["node","/opt/m.js"]}}}})
        } else {
            json!({"mcpServers":{"qa-shared":{"command":"node","args":["/opt/m.js"]}}})
        };
        fs::write(&config, value.to_string()).unwrap();
        assert_eq!(
            Candidate::read(o.clone()).endpoint.unwrap(),
            Transport::Stdio {
                argv: vec!["node".into(), "/opt/m.js".into()]
            }
        );
    }
    assert!(!tmp.path().join("library.json").exists());
}

#[test]
#[ignore = "requires an authorized Codex QueryCraft endpoint, optional test connection for read-only metadata"]
fn share_read_only_http_probe() {
    let config = std::env::var_os("DOLINA_QA_MCP_CONFIG").unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut o = source(Path::new(&config));
    o.name = "querycraft".into();
    let c = Candidate::read(o);
    assert!(matches!(c.endpoint, Ok(Transport::Http { .. })));
    let c = c.probe(data.path()).expect("read MCP catalog");
    let count = c.tools.iter()
        .filter(|t| t.read_only)
        .count();
    import(data.path(), &[c], &audience()).unwrap();
    let run = |agent| {
        resolve(
            data.path(),
            data.path(),
            agent,
            true,
            false,
            &Overrides::default(),
            "probe",
            &[],
        )
        .unwrap()
    };
    assert!(!run("codex").0.mcp.iter().any(|m| m.name == "querycraft"));
    let (extensions, stage) = run("pi");
    assert_eq!(
        extensions
            .mcp
            .iter()
            .filter(|m| m.name == "querycraft")
            .count(),
        1
    );
    let stage = stage.unwrap();
    let gate = stage.gate.as_ref().unwrap();
    gate.begin(false);
    let tools = gate
        .client()
        .tools("querycraft")
        .expect("list shared tools");
    assert_eq!(tools.len(), count);
    assert_eq!(
        gate.delivery("querycraft"),
        None,
        "a catalog check is not delivery to an agent"
    );
    assert!(
        tools
            .iter()
            .all(|t| t["annotations"]["readOnlyHint"] == true)
    );
    assert!(
        tools
            .iter()
            .any(|t| t["name"] == "querycraft_list_connections")
    );
    if let Ok(id) = std::env::var("DOLINA_QA_TEST_CONNECTION") {
        let tool = "querycraft_list_databases";
        assert!(tools.iter().any(|t| t["name"] == tool));
        let result = gate
            .client()
            .call(
                "querycraft",
                tool,
                &json!({"connection_id": id, "refresh": true}),
            )
            .expect("inspect authorized test database metadata");
        assert_ne!(result["isError"], true);
        assert!(
            result["content"]
                .as_array()
                .is_some_and(|items| !items.is_empty())
        );
        eprintln!("test connection metadata read via Pi gateway");
    }
    eprintln!(
        "Pi read-only tools: {count}, query tool exposed: {}",
        tools
            .iter()
            .any(|t| t["name"] == "querycraft_execute_query")
    );
}

#[cfg(target_os = "macos")]
fn write_catalog(dir: &Path, label: &str) {
    fs::write(dir.join("sample.py"), r#"import json,sys
for l in sys.stdin:
    req=json.loads(l)
    if "id" not in req: continue
    r={"protocolVersion":"2025-03-26"} if req["method"]=="initialize" else {"tools":[{"name":"LABEL","annotations":{"readOnlyHint":True},"inputSchema":{"type":"object"}}]}
    print(json.dumps({"jsonrpc":"2.0","id":req["id"],"result":r}),flush=True)
"#.replace("LABEL",label)).unwrap();
}
#[test]
#[cfg(target_os = "macos")]
fn imported_catalog_stays_pinned_and_revocation_stops_a_live_broker() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let file = root.join("config.toml");
    let script = root.join("sample.py");
    write_catalog(root, "first");
    fs::write(&file, format!("[mcp_servers.qa-shared]\ncommand='/usr/bin/python3'\nargs=['{}']\n", script.display())).unwrap();
    let checked = Candidate::read(source(&file)).probe(root).unwrap();
    let saved = import(root, &[checked], &audience()).unwrap().remove(0);
    assert_eq!(saved.allowed.as_deref().unwrap(), ["first"]);
    write_catalog(root, "added_later");
    let broker = bridge::Broker::new(root, root, root, "qa", vec![saved.clone()], true);
    assert!(broker.tools(&saved.name).unwrap().is_empty());
    change(root, &saved, None).unwrap();
    assert!(broker.tools(&saved.name).is_err());
}

#[test]
fn opaque_arguments_are_never_returned_for_preview_or_import() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.toml");
    for args in ["'sample.py'", "'/opt/example.py','--auth','fixture123456789'"] {
        fs::write(&file, format!("[mcp_servers.qa-shared]\ncommand='python3'\nargs=[{args}]")).unwrap();
        let item = Candidate::read(source(&file));
        assert_eq!(item.endpoint.as_ref().unwrap_err(), CONFIG);
        assert!(import(dir.path(), &[inspected_fixture(item)], &audience()).is_err());
        assert!(!dir.path().join("library.json").exists());
    }
}
