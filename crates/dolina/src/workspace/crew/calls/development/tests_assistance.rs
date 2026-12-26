//! Fresh workspace and model route prepared by verify-shared-models.mjs.
use super::*;
use crate::extensions::catalog;
use serde_json::{Value, json};

pub(super) fn run(cx: &mut TestAppContext, project: PathBuf, agent: AgentKind, domain: &str) {
    let (action, expected, prompt) = match domain {
        "build" => (
            "select_compiler",
            "current",
            "用构建插件检查当前任务，按版本要求从已有候选里选一个合适的，直接提交一次，再查询确认成功。只用这个插件，不运行命令或安装软件。最后只回复选中的候选标识。",
        ),
        "table" => (
            "map_column",
            "quantity",
            "Use the table plugin to inspect the pending import. Based on the samples and required type, apply exactly one column mapping and inspect again to confirm success. Only use this plugin. Report just the selected field name.",
        ),
        _ => panic!("unknown assistance sample"),
    };
    let root = crate::extensions::root();
    assert_eq!(
        root.canonicalize().unwrap(),
        project.parent().unwrap().join("data")
    );
    assert!(project.read_dir().unwrap().next().is_none());
    let trace = root.join("calls");
    let package = tempfile::tempdir().unwrap();
    let node = crate::plugins::worker::node().unwrap();
    let manifest = json!({
        "manifestVersion":1,"id":format!("qa.{domain}"),"name":domain,"version":"1.0.0",
        "execution":"declarative","api":"^1.6","files":["provider.mjs"],
        "contributes":{
            "context":["conversation"],
            "mcpServers":{(domain):{"command":node,"args":["${PLUGIN_ROOT}/provider.mjs",domain,trace,"live"]}},
            "tools":{(domain):{"inspect":{"category":"read"},(action):{"category":"execute"}}}
        }
    });
    fs::write(
        package.path().join("dolina-plugin.json"),
        manifest.to_string(),
    )
    .unwrap();
    fs::write(
        package.path().join("provider.mjs"),
        include_str!("../../../../extensions/bridge/assistance.mjs"),
    )
    .unwrap();
    catalog::install_plugin(&root, catalog::read_plugin(package.path()).unwrap()).unwrap();

    let (mut window, workspace) = fixture_window(cx, &project);
    let parent = window.update(|_, cx| {
        let parent = workspace.read(cx).focused_session(cx).unwrap();
        parent.update(cx, |s, cx| {
            if s.agent != agent {
                s.pick_agent(agent, cx).unwrap();
            }
            let p = cx.global::<AgentHost>().catalog.provider("magpie").unwrap();
            s.set_model(p.info(&p.models[0]), cx);
            s.set_approval(PermissionMode::Bypass, cx);
            s.extension_overrides.memory_off = true;
            assert!(s.submit(prompt.into(), Submission::Send, project.clone(), false, cx));
        });
        parent
    });
    let mut owner = None;
    wait_model(&mut window, "plugin assistance", |window| {
        window.update(|window, cx| {
            window.render_frame(cx);
            let state = parent.read(cx);
            if owner.is_none()
                && let Some(id) = state.conversation_id()
            {
                fs::write(trace.with_extension("owner"), id.to_string()).unwrap();
                owner = Some(id);
            }
            assert!(state.last_error().is_none(), "model call failed");
            assert_no_request(&parent, cx);
            if state.turns() == 0 || state.status() != Status::Idle {
                return false;
            }
            assert_eq!(state.conversation_id(), owner);
            let calls = fs::read_to_string(&trace).unwrap_or_default();
            let events: Vec<Value> = calls
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            let names: Vec<_> = events.iter().map(|c| c["name"].as_str().unwrap()).collect();
            assert_eq!(names, ["inspect", "inspect", action, "inspect"]);
            let source = owner.unwrap().to_string();
            assert!(
                events
                    .iter()
                    .all(|e| e["source"] == source && e["button"] == false)
            );
            assert!(
                events[..2]
                    .iter()
                    .all(|e| e["follow"] == true && e["writes"] == 0)
            );
            assert_eq!(events[0]["state"], "pending");
            assert_eq!(events[1]["state"], "needs_review");
            assert!(
                events[2..]
                    .iter()
                    .all(|e| e["state"] == "done" && e["selected"] == expected && e["writes"] == 1)
            );
            assert!(reply(state, 0).0.contains(expected));
            eprintln!("{domain}: {names:?}, one conversation, one verified write");
            true
        })
    });
}
