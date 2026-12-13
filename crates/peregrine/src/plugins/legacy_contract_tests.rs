//! The kernel accepts legacy packages without mounting a UI or starting a service.
use super::{manifest, worker};
use crate::extensions::{Library, PluginScope, catalog};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

fn fixture(name: &str) -> String {
    fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/fixtures/native-baseline")
            .join(name),
    )
    .unwrap()
}

#[test]
fn legacy_packages_and_scheduled_input_still_validate() {
    let hashes: Value = serde_json::from_str(&fixture("baseline.json")).unwrap();
    for name in ["test", "issues", "second"] {
        let dir = tempfile::tempdir().unwrap();
        let content = fixture(&format!("{name}.json"));
        assert_eq!(
            format!("{:x}", Sha256::digest(content.as_bytes())),
            hashes["sha256"][name]
        );
        let raw: Value = serde_json::from_str(&content).unwrap();
        fs::write(dir.path().join(manifest::FILE), &content).unwrap();
        for file in raw["files"]
            .as_array()
            .unwrap()
            .iter()
            .chain([&raw["main"]])
        {
            let Some(file) = file.as_str() else { continue };
            let path = dir.path().join(file);
            assert!(
                Path::new(file)
                    .components()
                    .all(|p| matches!(p, std::path::Component::Normal(_)))
            );
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let stub = if file.ends_with("SKILL.md") {
                "---\nname: fixture\ndescription: Isolated fixture\n---\nFixture."
            } else {
                "// stub"
            };
            fs::write(path, stub).unwrap();
        }
        if name == "test" {
            let pkg = manifest::Manifest::load(&dir.path().canonicalize().unwrap())
                .unwrap()
                .unwrap();
            assert_eq!(pkg.id, raw["id"]);
            let job = &pkg.declarations.jobs[0];
            assert!(job.schedule);
            assert_eq!(job.version, 1);
            let requests: Value = serde_json::from_str(&fixture("requests.json")).unwrap();
            let mut input = requests[1]["request"].clone();
            input.as_object_mut().unwrap().remove("requestId");
            assert!(peregrine_plugin_api::jobs::accepts(&job.input, &input));
            let peregrine_plugin_api::jobs::Provider::Mcp { server, execute } = &job.provider
            else {
                panic!("expected a service-backed job")
            };
            let profile = tempfile::tempdir().unwrap();
            let project = tempfile::tempdir().unwrap();
            let root = project.path().canonicalize().unwrap();
            let mut draft = catalog::plugin_source(dir.path().to_str().unwrap()).unwrap();
            draft.plugin.scope = PluginScope::Project { root: root.clone() };
            catalog::install_plugin(profile.path(), draft).unwrap();
            let library = Library::load(profile.path()).unwrap();
            let installed = &library.plugins[0];
            assert!(installed.active(&root, &Default::default()));
            assert!(!installed.active(profile.path(), &Default::default()));
            let service = library.mcp.iter().find(|s| &s.name == server).unwrap();
            assert_eq!(service.owner.as_ref(), Some(&installed.id));
            assert!(service.ask_writes);
            assert!(service.allowed.as_ref().unwrap().contains(execute));
        } else {
            let review = worker::inspect(dir.path()).unwrap().unwrap();
            assert_eq!(review.manifest.id, raw["id"]);
            assert!(!review.manifest.contributes.views.is_empty());
            assert!(review.approved_views.is_empty());
        }
    }
}
