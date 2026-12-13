use super::*;
use std::fs;

fn project_board() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/project-board")
}

#[test]
#[ignore = "requires real Node.js 20+, no model calls"]
fn composer_worker_requires_review_and_revokes_old_snapshot() {
    use crate::extensions::{Library, PluginScope, catalog};
    let root = tempfile::tempdir().unwrap();
    let project_dir = tempfile::tempdir().unwrap();
    let project = project_dir.path().to_owned();
    let local = tempfile::tempdir().unwrap();
    let source = local.path().canonicalize().unwrap();
    fs::write(source.join("sdk.mjs"), include_str!("../../../../sdk/typescript/index.mjs")).unwrap();
    fs::write(source.join("main.mjs"), r#"import { serve } from "./sdk.mjs";
        serve({composerActions: {
          insert: {run: () => ({kind:"text",text:"draft only"})},
          choose: {list: () => [{id:"one",title:"Only choice"}], select: (id) => ({kind:"text",text:id})}
        }});"#).unwrap();
    fs::write(source.join("peregrine-plugin.json"), json!({
        "manifestVersion":1,"id":"example.composer-test","name":"Composer test","version":"1.0.0",
        "api":"^1.6","execution":"worker","main":"main.mjs","files":["sdk.mjs"],
        "contributes":{"views":[
            {"id":"insert","title":"Insert","surface":"composerButton"},
            {"id":"choose","title":"Choose","surface":"composerSource"}
        ]}
    }).to_string()).unwrap();
    let mut draft = catalog::plugin_source(source.to_str().unwrap()).unwrap();
    draft.plugin.scope = PluginScope::Project { root: project.clone() };
    catalog::prepare_worker_review(root.path(), &mut draft).unwrap();
    catalog::install_reviewed_worker(root.path(), draft, Default::default()).unwrap();
    let get = || pages::composer_targets(root.path(), &project, &Default::default());
    let plugin = || Library::load(root.path()).unwrap().plugins.remove(0);
    assert!(get().is_empty());
    for id in ["insert", "choose"] {
        let installed = plugin();
        let view = installed.worker.as_ref().unwrap().manifest.contributes.views.iter().find(|view| view.id == id).unwrap();
        catalog::set_worker_page(root.path(), &installed, view, true).unwrap();
    }
    let targets = get();
    assert_eq!(targets.len(), 2);
    assert!(pages::available(root.path(), Some(&project)).is_empty(), "not a sidebar page");
    assert!(pages::composer_targets(root.path(), &source, &Default::default()).is_empty());
    let cancel = || Arc::new(AtomicBool::new(false));
    let insert = targets.iter().find(|target| target.view.id == "insert").unwrap();
    let choose = targets.iter().find(|target| target.view.id == "choose").unwrap();
    assert_eq!(insert.composer_request(root.path(), "composer.run", None, cancel()).unwrap()["text"], "draft only");
    let list = api::composer::choices(choose.composer_request(root.path(), "composer.list", None, cancel()).unwrap()).unwrap();
    assert_eq!(choose.composer_request(root.path(), "composer.select", Some(&list[0].id), cancel()).unwrap()["text"], "one");
    assert!(insert.composer_request(root.path(), "composer.list", None, cancel()).is_err());
    assert!(insert.composer_request(root.path(), "composer.run", None, Arc::new(AtomicBool::new(true))).is_err());
    catalog::set_worker_page(root.path(), &plugin(), &insert.view, false).unwrap();
    assert!(insert.composer_request(root.path(), "composer.run", None, cancel()).is_err());
    catalog::set_worker_page(root.path(), &plugin(), &insert.view, true).unwrap();
    assert!(!get().contains(insert));
    catalog::uninstall_plugin(root.path(), &plugin()).unwrap();
    assert!(get().is_empty());
}

#[test]
#[ignore = "requires real Node.js 20+, no model calls"]
fn real_worker_message_blocks_require_explicit_review_and_visible_actions() {
    use crate::extensions::{Library, PluginScope, catalog};
    let root = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let project = project.path().canonicalize().unwrap();
    let source = tempfile::tempdir().unwrap();
    let source = source.path().canonicalize().unwrap();
    catalog::copy_tree(&project_board().with_file_name("build-status"), &source).unwrap();
    let file = source.join("peregrine-plugin.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let blocks = manifest["contributes"].as_object_mut().unwrap().remove("messageBlocks").unwrap();
    fs::write(&file, manifest.to_string()).unwrap();
    let draft = || {
        let mut draft = catalog::plugin_source(source.to_str().unwrap()).unwrap();
        draft.plugin.scope = PluginScope::Project { root: project.clone() };
        catalog::prepare_worker_review(root.path(), &mut draft).unwrap();
        draft
    };
    let targets = || pages::block_targets(root.path(), &project);
    let consent = catalog::WorkerConsent { sidebar: ["build".into()].into(), ..Default::default() };
    catalog::install_reviewed_worker(root.path(), draft(), consent).unwrap();
    assert!(targets().is_empty());
    manifest["version"] = json!("0.2.1");
    manifest["contributes"]["messageBlocks"] = blocks;
    fs::write(&file, manifest.to_string()).unwrap();
    catalog::install_reviewed_worker(root.path(), draft(), Default::default()).unwrap();
    assert!(targets().is_empty());
    let library = Library::load(root.path()).unwrap();
    let plugin = &library.plugins[0];
    let view = &plugin.worker.as_ref().unwrap().manifest.contributes.views[0];
    catalog::set_worker_page(root.path(), plugin, view, true).unwrap();
    assert!(pages::block_targets(root.path(), &source).is_empty());
    let target = targets().remove(0);
    let event = api::blocks::TurnEnd { agent: "pi".into(), turn: 2 };
    let content = target.render(root.path(), &event, None).unwrap().unwrap();
    assert!(target.render(root.path(), &event, Some((&content, "not-visible"))).is_err());
    let updated = target.render(root.path(), &event, Some((&content, "details"))).unwrap().unwrap();
    assert!(updated.text.contains("pi · 第 2 轮"));
    assert!(target.render(root.path(), &event, Some((&updated, "details"))).is_err());
    let latest = Library::load(root.path()).unwrap();
    catalog::set_worker_page(root.path(), &latest.plugins[0], view, false).unwrap();
    assert!(targets().is_empty());
    assert!(target.render(root.path(), &event, Some((&content, "details"))).is_err());
}

#[test]
#[ignore = "requires real Node.js 20+, no model calls"]
fn real_worker_status_requires_matching_project_and_page_consent_even_after_update() {
    use crate::extensions::{Library, PluginScope, catalog};
    let root = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let project = project.path().canonicalize().unwrap();
    let source = tempfile::tempdir().unwrap();
    let source = source.path().canonicalize().unwrap();
    let sample = project_board().with_file_name("build-status");
    catalog::copy_tree(&sample, &source).unwrap();
    let file = source.join("peregrine-plugin.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let declared = manifest["contributes"]["statusBarItems"].take();
    manifest["contributes"].as_object_mut().unwrap().remove("statusBarItems");
    // The page was installed and reviewed before it had a bottom-bar item.
    fs::write(&file, manifest.to_string()).unwrap();
    let draft = || {
        let mut draft = catalog::plugin_source(source.to_str().unwrap()).unwrap();
        draft.plugin.scope = PluginScope::Project { root: project.clone() };
        catalog::prepare_worker_review(root.path(), &mut draft).unwrap();
        draft
    };
    let approval = || catalog::WorkerConsent { sidebar: ["build".into()].into(), ..Default::default() };
    let latest = || Library::load(root.path()).unwrap().plugins.remove(0);
    let status = || pages::status_targets(root.path(), &project);
    catalog::install_reviewed_worker(root.path(), draft(), approval()).unwrap();
    assert_eq!(pages::available(root.path(), Some(&project)).len(), 1);
    assert!(status().is_empty());

    manifest["version"] = json!("0.2.0");
    manifest["contributes"]["statusBarItems"] = declared;
    fs::write(&file, manifest.to_string()).unwrap();
    catalog::install_reviewed_worker(root.path(), draft(), Default::default()).unwrap();
    assert!(pages::available(root.path(), Some(&project)).is_empty());
    assert!(status().is_empty());
    let plugin = latest();
    let view = plugin.worker.as_ref().unwrap().manifest.contributes.views[0].clone();
    catalog::set_worker_page(root.path(), &plugin, &view, true).unwrap();
    assert!(pages::status_targets(root.path(), &source).is_empty());
    let first = status().remove(0);
    let value = first.snapshot(root.path()).unwrap().unwrap();
    assert_eq!(value.text, "通过");
    assert_eq!(value.tone, api::ui::Tone::Success);
    assert!(format!("{:?}", pages::InstalledPage::new(root.path().into(), first.page.clone()).unwrap().render(None).unwrap()).contains("最近一次构建"));

    catalog::set_worker_page(root.path(), &latest(), &view, false).unwrap();
    assert!(status().is_empty());
    assert!(first.snapshot(root.path()).unwrap_err().contains("撤回"));
    catalog::set_worker_page(root.path(), &latest(), &view, true).unwrap();
    let next = status().remove(0);
    assert_ne!(first, next);
    assert!(first.snapshot(root.path()).is_err());
    catalog::uninstall_plugin(root.path(), &latest()).unwrap();
    assert!(status().is_empty());
    assert!(next.snapshot(root.path()).is_err());
}

#[test]
fn m4_page_requires_local_snapshot_review() {
    let path = project_board();
    let package = Package::load(&path).unwrap();
    assert_eq!(package.manifest.contributes.views[0].id, "board");
    let data = tempfile::tempdir().unwrap();
    let root = data.path();
    let draft = crate::extensions::catalog::read_plugin(&path).unwrap();
    assert!(crate::extensions::catalog::install_reviewed_worker(root, draft, Default::default()).is_err());
    let draft = crate::extensions::catalog::plugin_source(path.canonicalize().unwrap().to_str().unwrap()).unwrap();
    assert!(crate::extensions::catalog::install_plugin(root, draft).is_err());
    assert!(development::Review::read(&path).err().unwrap().contains("暂不进桌面调试"));
}

#[test]
#[ignore = "requires real Node.js 20+, no model calls"]
fn real_worker_installed_pages_update_revoke_and_reopen() {
    use crate::extensions::{Library, PluginScope, catalog};
    let data = tempfile::tempdir().unwrap();
    let root = data.path();
    let source = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let project = project.path().canonicalize().unwrap();
    let source_path = source.path().canonicalize().unwrap();
    catalog::copy_tree(&project_board(), &source_path).unwrap();
    let manifest_path = source_path.join("peregrine-plugin.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let all = manifest["contributes"]["views"].as_array().unwrap().clone();
    manifest["contributes"]["views"] = json!([all[0].clone()]);
    fs::write(&manifest_path, manifest.to_string()).unwrap();
    let review = || {
        let mut draft = catalog::plugin_source(source_path.to_str().unwrap()).unwrap();
        draft.plugin.scope = PluginScope::Project { root: project.clone() };
        catalog::prepare_worker_review(root, &mut draft).unwrap();
        draft
    };
    let library_plugin = || Library::load(root).unwrap().plugins.remove(0);
    let entries = || pages::available(root, Some(&project));
    catalog::install_reviewed_worker(root, review(), Default::default()).unwrap();
    assert!(entries().is_empty());
    assert!(!root.join("worker-data").exists());
    let plugin = library_plugin();
    let view = plugin.worker.as_ref().unwrap().manifest.contributes.views[0].clone();
    catalog::set_worker_page(root, &plugin, &view, true).unwrap();
    assert!(pages::available(root, None).is_empty());
    assert!(pages::available(root, Some(&source_path)).is_empty());
    let original = entries().remove(0);
    let runtime = pages::InstalledPage::new(root.to_owned(), original.clone()).unwrap();
    let tree = runtime.render(None).unwrap();
    assert!(runtime.render(Some((&tree, "never-shown"))).is_err());
    let toggle = runtime.render(Some((&tree, "toggle-open"))).unwrap();
    assert!(format!("{:?}", toggle.root).contains("2 条任务"));

    manifest["version"] = json!("0.2.0");
    manifest["contributes"]["views"] = json!([all[0].clone(), all[2].clone()]);
    fs::write(&manifest_path, manifest.to_string()).unwrap();
    assert_eq!(local_update_version(&library_plugin()).as_deref(), Some("0.2.0"));
    drop(review());
    assert!(original.active(root));
    let stale = review();
    catalog::set_worker_page(root, &library_plugin(), &view, false).unwrap();
    catalog::set_worker_page(root, &library_plugin(), &view, true).unwrap();
    assert!(!original.active(root));
    assert!(runtime.render(None).is_err());
    assert!(catalog::install_reviewed_worker(root, stale, Default::default()).is_err());
    catalog::install_reviewed_worker(root, review(), catalog::WorkerConsent { sidebar: ["build".into()].into(), ..Default::default() }).unwrap();
    let matches = entries();
    assert_eq!(matches.iter().map(|target| target.view.id.as_str()).collect::<Vec<_>>(), ["board", "build"]);
    let first = pages::InstalledPage::new(root.into(), matches[0].clone()).unwrap();
    let second = pages::InstalledPage::new(root.into(), matches[1].clone()).unwrap();
    let board_tree = first.render(None).unwrap();
    assert!(format!("{:?}", second.render(None).unwrap().root).contains("2 次构建"));
    catalog::set_worker_page(root, &library_plugin(), &matches[0].view, false).unwrap();
    assert!(first.render(Some((&board_tree, "refresh"))).is_err());
    assert!(second.render(None).is_ok());
    assert_eq!(entries(), vec![matches[1].clone()]);
    catalog::uninstall_plugin(root, &library_plugin()).unwrap();
    assert!(entries().is_empty());
    assert!(second.render(None).is_err());
}

#[test]
#[ignore = "requires real Node.js 20+, no model calls"]
fn real_worker_m4_page_renders_and_only_dispatches_an_enabled_button() {
    let data = tempfile::tempdir().unwrap();
    let worker = Worker::new(node().unwrap(), Package::load(&project_board()).unwrap(), data.path(), BTreeSet::new());
    let index = |v: &Value| v["tree"]["root"]["children"][2]["items"].as_array().unwrap().len();
    assert_eq!(index(&worker.dev_view("board", None).unwrap()), 3);
    assert_eq!(index(&worker.dev_view("board", Some("toggle-open")).unwrap()), 2);
    assert!(worker.dev_view("board", Some("hidden-control")).unwrap_err().contains("未在当前组件树中启用"));
    assert!(worker.dev_view("other-panel", Some("refresh")).unwrap_err().contains("未声明"));
}

fn example() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/trusted-worker")
}

fn fixture(id: &str, javascript: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(crate::plugins::manifest::FILE), json!({
        "manifestVersion":1,"id":id,"name":"Worker fixture","version":"1.0.0","api":"^1.3",
        "execution":"worker","main":"main.mjs","capabilities":["storage:own"],
        "contributes":{"commands":[{"id":"run","title":"Fixture"}]}
    }).to_string()).unwrap();
    fs::write(dir.path().join("main.mjs"), javascript).unwrap();
    dir
}

#[test]
fn package_validation_does_not_execute_and_main_cannot_escape() {
    let package = fixture("example.unsafe", "throw Error('must not run during validation');");
    let file = package.path().join(crate::plugins::manifest::FILE);
    assert!(Package::load(package.path()).is_ok());
    assert!(crate::plugins::manifest::Manifest::load(package.path()).is_err(), "normal installer stays closed");
    assert!(dev([package.path().as_os_str().to_owned(), "command".into(), "run".into()].into_iter()).is_err());
    let mut contents: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    contents["main"] = json!("../main.mjs");
    fs::write(&file, contents.to_string()).unwrap();
    assert!(Package::load(package.path()).is_err());
}

#[test]
fn host_grants_and_namespace_are_enforced() {
    let data = tempfile::tempdir().unwrap();
    let make = |id, grants| Host { directory: data.path().join(id), grants, notices: Mutex::default(), observe: false };
    let first = make("example.first", [Capability::Storage].into());
    let second = make("example.second", [Capability::Storage].into());
    assert!(!first.has("settings.get"));
    assert!(first.has("storage.get"));
    assert_eq!(first.call("settings.get", &json!({"key":"token"})).unwrap_err().message, "capability_denied");
    assert_eq!(first.call("http.fetch", &json!({"url":"https://example.invalid"})).unwrap_err().code, api::METHOD_NOT_FOUND);
    first.call("storage.set", &json!({"key":"count","value":2,"plugin":"example.second"})).unwrap();
    assert_eq!(first.call("storage.get", &json!({"key":"count"})).unwrap(), 2);
    assert_eq!(second.call("storage.get", &json!({"key":"count"})).unwrap(), Value::Null);
    assert_eq!(first.call("storage.get", &json!({"key":"../settings"})).unwrap_err().code, api::INVALID_PARAMS);
}

#[test]
fn declarative_executables_are_limited_to_local_service_files() {
    let source = tempfile::tempdir().unwrap();
    let root = source.path().canonicalize().unwrap();
    fs::create_dir(root.join("bin")).unwrap();
    let names = (0..17).map(|i| format!("bin/helper-{i}")).collect::<Vec<_>>();
    for file in &names {
        fs::write(root.join(file), "fixture").unwrap();
    }
    fs::write(root.join("outside"), "fixture").unwrap();
    let manifest = json!({
        "manifestVersion":1,"id":"example.helpers","name":"Local helpers","version":"1.0.0",
        "api":"^1.6","execution":"declarative","files":names,"executables":&names[..16],
        "contributes":{"mcpServers":{"local":{"command":"node"}}}
    });
    let check = |doc: &Value| {
        fs::write(root.join(crate::plugins::manifest::FILE), doc.to_string()).unwrap();
        crate::plugins::manifest::Manifest::load(&root).map(|_| ())
    };
    check(&manifest).unwrap();
    for (key, invalid) in [
        ("api", json!("^1.5")),
        ("contributes", json!({})),
        ("contributes", json!({"mcpServers":{"remote":{"url":"https://example.invalid/"}}})),
        ("executables", json!(names)),
        ("executables", json!(["bin/helper-1","bin/helper-1"])),
        ("executables", json!(["outside"])),
        ("files", json!(["bin/helper-0"])),
    ] {
        let mut doc = manifest.clone();
        doc[key] = invalid;
        if key == "executables" && doc[key] == json!(["outside"]) {
            doc["files"] = json!(["outside"]);
        }
        assert!(check(&doc).unwrap_err().contains("executables"), "{doc}");
    }
    for path in ["bin/../outside", "bin/absent", "bin/", "bin/.hidden"] {
        let mut doc = manifest.clone();
        doc["files"] = json!([path]);
        doc["executables"] = json!([path]);
        assert!(check(&doc).is_err(), "{path}");
    }
    #[cfg(unix)]
    {
        let mut doc = manifest.clone();
        std::os::unix::fs::symlink(root.join("outside"), root.join("bin/link")).unwrap();
        doc["files"] = json!(["bin/link"]);
        doc["executables"] = json!(["bin/link"]);
        assert!(check(&doc).is_err());
    }
}

#[test]
fn pack_marks_only_declarative_executables_and_local_commands() {
    let source = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    let root = source.path();
    fs::create_dir(root.join("bin")).unwrap();
    for path in ["service", "bin/tool", "bin/data"] {
        fs::write(root.join(path), "never execute").unwrap();
    }
    let manifest = json!({
        "manifestVersion":1,"id":"example.archive","name":"Archive","version":"1.0.0",
        "api":"^1.6","execution":"declarative","files":["service","bin/tool","bin/data"],
        "executables":["bin/tool"],
        "contributes":{"mcpServers":{"local":{"command":"${PLUGIN_ROOT}/service","args":["${PLUGIN_ROOT}/bin/data"]}}}
    });
    fs::write(root.join(crate::plugins::manifest::FILE), manifest.to_string()).unwrap();
    let archive = output.path().join("plugin.tar");
    dev(["pack".into(), root.as_os_str().to_owned(), archive.as_os_str().to_owned()].into_iter()).unwrap();
    let modes = tar::Archive::new(fs::File::open(archive).unwrap()).entries().unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (entry.path().unwrap().to_str().unwrap().to_owned(), entry.header().mode().unwrap())
        }).collect::<BTreeMap<_,_>>();
    assert_eq!(modes["service"], 0o755);
    assert_eq!(modes["bin/tool"], 0o755);
    assert_eq!(modes["bin/data"], 0o644);
    assert_eq!(modes[crate::plugins::manifest::FILE], 0o644);
}

#[test]
fn worker_cannot_declare_executables() {
    let package = fixture("example.denied", "throw Error('must not start');");
    let path = package.path().join(crate::plugins::manifest::FILE);
    let mut doc: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    doc["api"] = json!("^1.6");
    doc["executables"] = json!([]);
    fs::write(path, doc.to_string()).unwrap();
    let error = distribution(package.path(), &[]).err().unwrap();
    assert!(error.contains("executables"), "{error}");
}

#[test]
fn developer_pack_uses_an_explicit_allowlist_and_never_overwrites() {
    let package = fixture("example.archive", "throw Error('packing must not execute');");
    let output = tempfile::tempdir().unwrap();
    fs::write(package.path().join(".env"), "FAKE_TOKEN=DO_NOT_PACKAGE").unwrap();
    let package = Package::load(package.path()).unwrap();
    let archive = output.path().join("sample.tar");
    assert!(pack(&package, &archive, &[]).is_ok());
    let names = tar::Archive::new(fs::File::open(&archive).unwrap()).entries().unwrap()
        .map(|entry| entry.unwrap().path().unwrap().into_owned()).collect::<Vec<_>>();
    assert_eq!(names, ["main.mjs", "peregrine-plugin.json"].map(PathBuf::from));
    assert!(pack(&package, &archive, &[]).is_err());
    assert!(pack(&package, &output.path().join("secret.tar"), &[".env".into()]).is_err());
    assert!(pack(&package, &output.path().join("outside.tar"), &["../main.mjs".into()]).is_err());
    assert!(pack(&package, &output.path().join("alias.tar"), &["MAIN.mjs".into()]).is_err());
}

#[test]
fn full_worker_queue_rejects_without_starting_a_process() {
    let data = tempfile::tempdir().unwrap();
    let package = Package::load(&example()).unwrap();
    let worker = Worker::new(data.path().join("no-node"), package, data.path(), BTreeSet::new());
    worker.slots.store(api::MAX_IN_FLIGHT, Ordering::Release);
    assert!(worker.command("increment", Value::Null).unwrap_err().contains("Worker 正忙"));
    assert_eq!(worker.slots.load(Ordering::Acquire), api::MAX_IN_FLIGHT);
    assert!(worker.state.lock().unwrap().child.is_none());
}

#[test]
#[ignore = "requires a real Node.js 20+ executable (no model calls)"]
fn real_worker_install_update_scope_and_uninstall() {
    use crate::extensions::{Library, PluginScope, catalog};
    let data = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let root = data.path();
    let path = source.path().to_str().unwrap();
    catalog::copy_tree(&example(), source.path()).unwrap();
    assert_eq!(fs::read(example().join("sdk.mjs")).unwrap(), fs::read(example().join("../../../sdk/typescript/index.mjs")).unwrap());
    let manifest_path = source.path().join(super::super::manifest::FILE);
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["capabilities"] = json!(["storage:own"]);
    fs::write(&manifest_path, manifest.to_string()).unwrap();
    let review = || {
        let mut draft = catalog::plugin_source(path).unwrap();
        catalog::prepare_worker_review(root, &mut draft).unwrap();
        draft
    };
    let library_plugin = || Library::load(root).unwrap().plugins.into_iter().next().unwrap();
    let mut conversation = super::super::Conversation { root: root.into(), project: project.path().into(), ..Default::default() };
    let execute = |target, conversation: &super::super::Conversation| run(root, project.path(), &conversation.overrides.plugin_on, target);
    assert!(catalog::install_plugin(root, review()).is_err());
    assert!(catalog::install_reviewed_worker(root, review(), Default::default()).is_err());
    let approval = |cap, observe| catalog::WorkerConsent { checked: [cap].into(), observe, ..Default::default() };
    catalog::install_reviewed_worker(root, review(), approval(Capability::Storage, false)).unwrap();
    let first = library_plugin();
    assert_eq!(status(root, &first), Status::Idle);
    assert!(!root.join("worker-data").exists());
    let first_target = commands(root, project.path(), &conversation.overrides.plugin_on)[0].0.clone();
    assert_eq!(execute(&first_target, &conversation).unwrap().0["count"], 1);
    assert!(observe(&conversation, "not yet shared").is_empty());
    assert!(!first.worker.as_ref().unwrap().observe);
    Library::update(root, |state| { state.plugins[0].scope = PluginScope::Manual; Ok(()) }).unwrap();
    assert!(commands(root, project.path(), &conversation.overrides.plugin_on).is_empty());
    assert!(execute(&first_target, &conversation).is_err());
    conversation.overrides.plugin_on.insert(first.id.clone(), first.dir.clone());
    assert_eq!(execute(&first_target, &conversation).unwrap().0["count"], 2);
    let live = acquire(root, project.path(), &conversation.overrides.plugin_on, &first.id, &first.dir, false).unwrap();

    manifest["version"] = json!("0.2.0");
    manifest["capabilities"] = json!(["storage:own", "notifications"]);
    fs::write(&manifest_path, manifest.to_string()).unwrap();
    let rejected = review();
    assert_eq!(rejected.worker_review.as_ref().unwrap().required, [Capability::Notifications].into());
    drop(rejected); // Keep old version.
    assert_eq!(library_plugin().version, "0.1.0");
    assert!(catalog::install_reviewed_worker(root, review(), Default::default()).is_err());
    assert_eq!(execute(&first_target, &conversation).unwrap().0["count"], 3);
    let accepted = review();
    let stale = review();
    // A mutable source is never executed or reread at commit time.
    fs::write(source.path().join("main.mjs"), "throw Error('source changed');").unwrap();
    catalog::install_reviewed_worker(root, accepted, approval(Capability::Notifications, true)).unwrap();
    assert!(live.revoked.load(Ordering::Acquire));
    assert!(catalog::install_reviewed_worker(root, stale, approval(Capability::Notifications, true)).is_err());
    let next = library_plugin();
    assert_eq!(next.version, "0.2.0");
    assert_eq!(first.worker.unwrap().storage, next.worker.as_ref().unwrap().storage);
    assert!(commands(root, project.path(), &conversation.overrides.plugin_on).is_empty());
    conversation.overrides.plugin_on.insert(next.id.clone(), next.dir.clone());
    let next_target = commands(root, project.path(), &conversation.overrides.plugin_on)[0].0.clone();
    assert_eq!(execute(&next_target, &conversation).unwrap().0["count"], 4);
    assert_eq!(observe(&conversation, "hello"), ["示例钩子收到了 5 个字符"]);
    let mut other = conversation.clone();
    other.overrides.plugin_on.clear();
    assert!(observe(&other, "not authorized").is_empty());
    assert!(execute(&next_target, &other).is_err());
    other.overrides = conversation.overrides.clone();
    other.group = true;
    assert!(observe(&other, "group message").is_empty());

    fs::write(next.dir.join("sdk.mjs"), "// mutated snapshot").unwrap();
    assert!(execute(&next_target, &conversation).unwrap_err().contains("文件已改变"));
    assert!(observe(&conversation, "not sent to a changed plugin").is_empty());
    catalog::uninstall_plugin(root, &next).unwrap();
    assert!(commands(root, project.path(), &conversation.overrides.plugin_on).is_empty());
    assert!(execute(&next_target, &conversation).is_err());
    assert!(observe(&conversation, "still not shared").is_empty());
    assert!(source.path().is_dir());
}

#[test]
#[ignore = "requires a real Node.js 20+ executable (no model calls)"]
fn real_worker_sdk_command_hook_and_crash_isolation() {
    let node = node().unwrap();
    let data = tempfile::tempdir().unwrap();
    let healthy = Package::load(&example()).unwrap();
    let grant = healthy.manifest.capabilities.clone();
    let healthy = Worker::new(node.clone(), healthy, data.path(), grant);
    assert!(healthy.state.lock().unwrap().child.is_none());
    assert_eq!(healthy.command("increment", json!({"amount":2})).unwrap(), json!({"count":2,"storage":true,"network":false}));
    assert_eq!(healthy.command("increment", json!({"amount":3})).unwrap()["count"], 5);
    healthy.prompt("fixture").unwrap();
    assert_eq!(healthy.host.notices.lock().unwrap().as_slice(), ["示例钩子收到了 7 个字符"]);

    let denied = Worker::new(node.clone(), Package::load(&example()).unwrap(), data.path(), BTreeSet::new());
    assert!(denied.command("increment", Value::Null).unwrap_err().contains("-32001"));
    assert_eq!(healthy.command("increment", Value::Null).unwrap()["count"], 6);

    let crash = fixture("example.crashes", r#"
import { createInterface } from "node:readline";
createInterface({ input: process.stdin }).on("line", line => {
  const frame = JSON.parse(line);
  if (frame.method === "initialize") console.log(JSON.stringify({jsonrpc:"2.0",id:0,result:{protocolVersion:1}}));
  else process.exit(69);
});"#);
    let backoff = [Duration::from_millis(18); 3];
    let broken = Worker::with_policy(node.clone(), Package::load(crash.path()).unwrap(), data.path(), BTreeSet::new(), IDLE_LIMIT, backoff);
    for _ in 0..3 {
        assert!(broken.command("run", Value::Null).unwrap_err().contains("已退出"));
        thread::sleep(Duration::from_millis(20));
    }
    assert!(broken.command("run", Value::Null).unwrap_err().contains("连续 3 次"));
    assert_eq!(healthy.command("increment", Value::Null).unwrap()["count"], 7);
    broken.retry();
    assert!(broken.command("run", Value::Null).unwrap_err().contains("已退出"));

    let env_probe = fixture("example.environment", r#"
import { createInterface } from "node:readline";
createInterface({ input: process.stdin }).on("line", line => {
  const frame = JSON.parse(line);
  const result = frame.method === "initialize" ? {protocolVersion:1} : Object.keys(process.env);
  console.log(JSON.stringify({jsonrpc:"2.0",id:frame.id,result}));
});"#);
    let short = Worker::with_policy(node, Package::load(env_probe.path()).unwrap(), data.path(), BTreeSet::new(), Duration::from_millis(25), backoff);
    let mut allowed = safe_env().into_iter().map(|(name, _)| name).collect::<Vec<_>>();
    if cfg!(target_os = "macos") { allowed.push("__CF_USER_TEXT_ENCODING".into()); }
    if crate::plugins::sandbox::supported() { allowed.push("TMPDIR".into()); }
    if cfg!(windows) { allowed.extend(["TEMP", "TMP"].map(str::to_owned)); }
    let actual = short.command("run", Value::Null).unwrap();
    assert!(actual.as_array().unwrap().iter().all(|name| name.as_str().is_some_and(|name| allowed.iter().any(|entry| entry == name))), "{actual}");
    let until = Instant::now() + Duration::from_secs(2);
    while short.state.lock().unwrap().child.is_some() {
        assert!(Instant::now() < until, "idle worker was not stopped");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "requires a real Node.js 20+ executable (no model calls)"]
fn real_worker_oversized_frame_and_stuck_reader_are_bounded() {
    let node = node().unwrap();
    let data = tempfile::tempdir().unwrap();
    let too_big = fixture("example.oversized", r#"
import { createInterface } from "node:readline";
createInterface({ input: process.stdin }).on("line", line => {
  const frame = JSON.parse(line);
  if (frame.method === "initialize") console.log(JSON.stringify({jsonrpc:"2.0",id:0,result:{protocolVersion:1}}));
  else process.stdout.write("x".repeat(8 * 1024 * 1024 + 1));
});"#);
    let worker = Worker::new(node.clone(), Package::load(too_big.path()).unwrap(), data.path(), BTreeSet::new());
    assert!(worker.invoke("commands.run", json!({}), Duration::from_secs(2)).unwrap_err().contains("协议格式无效"));
    assert!(worker.state.lock().unwrap().child.is_none());

    let silent = fixture("example.silent", "setInterval(() => {}, 10_000);");
    let worker = Worker::new(node, Package::load(silent.path()).unwrap(), data.path(), BTreeSet::new());
    let start = Instant::now();
    let args = json!({"blob":"x".repeat(1024 * 1024)});
    assert!(worker.invoke("commands.run", args, Duration::from_millis(300)).unwrap_err().contains("超时"));
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
#[ignore = "requires a real Node.js 20+ executable (no model calls)"]
fn real_worker_points_follow_builtins_scope_and_limits() {
    use crate::extensions::{Library, PluginScope, catalog};
    use super::points::{self, Point};
    let data = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let (root, project) = (data.path(), project.path());
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/team-workflow");
    assert_eq!(fs::read(example.join("sdk.mjs")).unwrap(), fs::read(example.join("../../../sdk/typescript/index.mjs")).unwrap());
    let install = |dir: &Path, checked: &[Capability]| {
        let mut draft = catalog::plugin_source(dir.to_str().unwrap()).unwrap();
        catalog::prepare_worker_review(root, &mut draft).unwrap();
        catalog::install_reviewed_worker(root, draft, catalog::WorkerConsent { checked: checked.iter().copied().collect(), ..Default::default() }).unwrap();
    };
    install(&example, &[Capability::Storage, Capability::ChangesRead, Capability::AutomationRead]);
    let point = |id: &str| Point { plugin: "example.team-workflow".into(), id: id.into() };
    let counts = || [points::commit_generators(root, project).len(), points::review_providers(root, project).len(),
        points::handoff_targets(root, project).len(), points::automation_actions(root, project).len(), points::automation_triggers(root, project).len()];
    assert_eq!(counts(), [1; 5]);

    let diff = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,3 @@\n fn a() {}\n+    dbg!(value);\n fn b() {}\n";
    let changes = points::changes(project, diff);
    let message = points::generate_commit(root, project, &point("generate"), changes.clone()).unwrap();
    assert!(message.starts_with("feat(src): 更新 lib.rs"), "{message}");
    let comments = points::review(root, project, &point("leftovers"), changes.clone()).unwrap();
    assert_eq!((comments.len(), comments[0].path.as_str(), comments[0].line), (1, "src/lib.rs", Some(2)));
    let sent = points::send_handoff(root, project, &point("queue"), "修登录", "目标：修登录\n补充：").unwrap();
    assert_eq!(sent.message, "已记进交接清单，待处理 1 条");
    assert_eq!(points::trigger_minutes(root, project, &point("new-handoff")), Some(5));
    let check = points::check_trigger(root, project, &point("new-handoff"), "plan").unwrap();
    assert!(check.fire && check.note.unwrap().contains("修登录"));
    assert!(!points::check_trigger(root, project, &point("new-handoff"), "plan").unwrap().fire);
    assert_eq!(points::after_automation(root, project, &point("log"), "plan", true, "done").unwrap().as_deref(), Some("已记进团队日志（共 1 条）"));

    crate::plugins::set_enabled(root, points::CHANGES, false).unwrap();
    assert_eq!(counts(), [0, 0, 1, 1, 1]);
    assert!(points::generate_commit(root, project, &point("generate"), changes.clone()).is_err());
    crate::plugins::set_enabled(root, points::HANDOFF, false).unwrap();
    crate::plugins::set_enabled(root, points::AUTOMATION, false).unwrap();
    assert_eq!(counts(), [0; 5]);
    assert!(points::send_handoff(root, project, &point("queue"), "x", "y").is_err());
    for feature in [points::CHANGES, points::HANDOFF, points::AUTOMATION] { crate::plugins::set_enabled(root, feature, true).unwrap(); }
    assert_eq!(counts(), [1; 5]);
    Library::update(root, |state| { state.plugins[0].scope = PluginScope::Manual; Ok(()) }).unwrap();
    assert_eq!(counts(), [0; 5]);
    assert!(points::check_trigger(root, project, &point("new-handoff"), "plan").is_err());
    Library::update(root, |state| { state.plugins[0].scope = PluginScope::default(); Ok(()) }).unwrap();
    assert_eq!(counts(), [1; 5]);

    let slow = tempfile::tempdir().unwrap();
    fs::copy(example.join("sdk.mjs"), slow.path().join("sdk.mjs")).unwrap();
    fs::write(slow.path().join(crate::plugins::manifest::FILE), json!({
        "manifestVersion":1,"id":"example.slow-points","name":"慢插件","version":"1.0.0","api":"^1.7",
        "execution":"worker","main":"main.mjs","files":["sdk.mjs"],
        "contributes":{"handoffTargets":[{"id":"slow","title":"不回"},{"id":"empty","title":"空结果"},{"id":"link","title":"坏链接"}]}
    }).to_string()).unwrap();
    fs::write(slow.path().join("main.mjs"), r#"import { serve } from "./sdk.mjs";
serve({ handoffTargets: {
  slow: () => new Promise(() => {}),
  empty: async () => ({ message: "" }),
  link: async () => ({ message: "好了", url: "file:///etc/passwd" }),
} });"#).unwrap();
    install(slow.path(), &[]);
    let slow_point = |id: &str| Point { plugin: "example.slow-points".into(), id: id.into() };
    assert_eq!(points::handoff_targets(root, project).len(), 4);
    assert!(points::send_handoff(root, project, &slow_point("empty"), "x", "y").unwrap_err().contains("没有返回"));
    assert!(points::send_handoff(root, project, &slow_point("link"), "x", "y").unwrap_err().contains("链接无效"));
    let started = std::time::Instant::now();
    assert!(points::send_handoff(root, project, &slow_point("slow"), "x", "y").unwrap_err().contains("30 秒内没有完成"));
    assert!(started.elapsed() < std::time::Duration::from_secs(40));
    assert_eq!(points::send_handoff(root, project, &point("queue"), "再交一次", "y").unwrap().message, "已记进交接清单，待处理 1 条");
}
