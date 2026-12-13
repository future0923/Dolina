// Run with examples/rust/project-lens/check-update.sh. All package changes are
// made in an isolated source folder; the catalog copies the snapshots itself.
use super::*;
use crate::extensions::{Plugin, PluginScope, catalog};
use serde_json::Value;
use std::fs;

fn installed(root: &Path) -> Plugin {
    let mut library = Library::load(root).unwrap();
    assert_eq!(library.plugins.len(), 1);
    library.plugins.pop().unwrap()
}

fn open(root: &Path, project: &Path, title: &str) -> Page {
    assert!(available(root, None).is_empty());
    assert!(available(root, Some(root)).is_empty());
    let mut entries = available(root, Some(project));
    assert_eq!(entries.len(), 1);
    let target = entries.pop().unwrap();
    assert_eq!(target.plugin, "example.project-lens");
    assert_eq!(target.view.id, "overview");
    assert_eq!(target.view.title, title);
    Page::new(root.to_owned(), target).unwrap()
}

fn document(tree: &Tree) -> Value {
    serde_json::to_value(&tree.root).unwrap()
}

#[test]
#[ignore = "requires both built Project Lens packages and a fresh isolated profile"]
fn installed_service_page_follows_package_update_rollback_and_removal() {
    // rollback_source reads the host profile. Never use a real configuration.
    let root = crate::extensions::root();
    assert!(root.join("isolated-test").is_file() && !root.join("library.json").exists());
    let project = root.join("demo");
    fs::create_dir(&project).unwrap();
    let source = tempfile::tempdir().unwrap();
    let v1 = PathBuf::from(std::env::var_os("PEREGRINE_RUST_PAGE_FIXTURE").unwrap());
    catalog::copy_tree(&v1, source.path()).unwrap();
    let mut draft = catalog::plugin_source(source.path().to_str().unwrap()).unwrap();
    draft.plugin.scope = PluginScope::Project {
        root: project.clone(),
    };
    catalog::install_plugin(&root, draft).unwrap();
    let original = installed(&root);
    assert_eq!(original.version, "0.1.0");
    let page1 = open(&root, &project, "项目概览");
    let first = page1.render(None).unwrap();
    let data1 = document(&first);
    let table = &data1["left"]["children"][0]["children"][0];
    assert_eq!(table["headers"], json!(["项目目录", "类型"]));
    assert_eq!(table["rows"][0][0]["text"], "demo");
    assert!(first.actions.contains("close") && first.actions.contains("refresh"));

    // Replace the publisher's local package. This must not mutate the installed copy.
    let manifest = source.path().join("peregrine-plugin.json");
    let mut spec: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    spec["version"] = json!("0.2.0");
    spec["contributes"]["ui"]["views"][0]["title"] = json!("目录筛选");
    fs::write(&manifest, serde_json::to_vec(&spec).unwrap()).unwrap();
    fs::copy(
        std::env::var_os("PEREGRINE_RUST_PAGE_V2").unwrap(),
        source.path().join("project-lens"),
    )
    .unwrap();
    assert!(page1.target.active(&root));
    let update = catalog::update_source(&original).unwrap();
    catalog::install_plugin(&root, update).unwrap();
    let updated = installed(&root);
    assert_eq!(updated.version, "0.2.0");
    assert_ne!(updated.dir, original.dir);
    assert!(page1.render(Some((&first, "refresh"))).is_err());
    assert!(Page::new(root.clone(), page1.target.clone()).is_err());
    let page2 = open(&root, &project, "目录筛选");
    let second = page2.render(None).unwrap();
    assert_eq!(first.revision, second.revision);
    assert_eq!(
        document(&second)["children"][0]["headers"],
        json!(["授权目录"])
    );
    assert_eq!(
        document(&second)["children"][0]["rows"][0][0]["text"],
        "demo"
    );
    assert!(!second.actions.contains("close") && second.actions.contains("only-git"));
    assert!(second.actions.contains("refresh"));
    assert!(
        page2.render(Some((&first, "refresh"))).is_err(),
        "old v1 action reached v2"
    );
    let filtered = page2.render(Some((&second, "only-git"))).unwrap();
    assert_eq!(document(&filtered)["children"][0]["rows"], json!([]));
    assert!(!filtered.actions.contains("only-git"));
    let refreshed = page2.render(Some((&filtered, "refresh"))).unwrap();
    assert_eq!(document(&refreshed), document(&second));

    // No new host binary or provider types are introduced. The previous
    // package is recovered from catalog history even without its source.
    drop(source);
    let previous = catalog::rollback_source(&updated).unwrap();
    catalog::install_plugin(&root, previous).unwrap();
    let restored = installed(&root);
    assert_eq!(restored.version, "0.1.0");
    assert_ne!(restored.dir, original.dir);
    assert_ne!(restored.dir, updated.dir);
    assert!(page2.render(Some((&refreshed, "refresh"))).is_err());
    assert!(page1.render(Some((&first, "refresh"))).is_err());
    let page3 = open(&root, &project, "项目概览");
    let third = page3.render(None).unwrap();
    assert_eq!(third.revision, first.revision);
    assert_eq!(document(&third), data1);
    assert_eq!(third.actions, first.actions);
    assert!(page3.render(Some((&second, "refresh"))).is_err());
    assert!(
        page3.render(Some((&first, "refresh"))).is_err(),
        "restored package reused v1 session"
    );
    let collapsed = page3.render(Some((&third, "close"))).unwrap();
    assert!(collapsed.actions.contains("open"));
    catalog::uninstall_plugin(&root, &restored).unwrap();
    assert!(available(&root, Some(&project)).is_empty());
    assert!(page3.render(Some((&collapsed, "open"))).is_err());
    assert!(catalog::rollback_source(&restored).is_err());
}
