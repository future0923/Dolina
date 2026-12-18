//! Snapshot identity and user consent shared by native task sources and Workers.
//! Only the Worker loader can turn a Worker manifest into an executable package.
use crate::extensions::{self, Result};
use dolina_plugin_api as api;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io::Read as _, path::Path};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Review {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market: Option<extensions::catalog::market_worker::Receipt>,
    pub manifest: api::CodeManifest,
    pub digest: String,
    pub observe: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub approved_views: BTreeMap<String, api::ui::View>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub view_epochs: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<String>,
}

pub(super) fn read_file(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let metadata = std::fs::symlink_metadata(path).map_err(extensions::err)?;
    if !metadata.is_file() || metadata.len() > limit as u64 {
        return Err("必须使用大小受限的普通文件".into());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(extensions::err)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(extensions::err)?;
    if bytes.len() > limit {
        return Err("文件超出大小限制".into());
    }
    Ok(bytes)
}

pub(crate) fn fingerprint(dir: &Path) -> Result<String> {
    fn visit(
        root: &Path,
        dir: &Path,
        depth: usize,
        hash: &mut Sha256,
        count: &mut usize,
        size: &mut usize,
    ) -> Result<()> {
        if depth > 16 {
            return Err("插件目录层级超过限制".into());
        }
        let mut files = std::fs::read_dir(dir)
            .map_err(extensions::err)?
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(extensions::err)?;
        files.sort_by_key(|entry| entry.file_name());
        for entry in files {
            *count += 1;
            if *count > 5000 {
                return Err("插件文件数量超过限制".into());
            }
            let path = entry.path();
            let relative = path
                .strip_prefix(root)
                .map_err(extensions::err)?
                .to_str()
                .ok_or("插件文件名必须为 UTF-8")?;
            // The signed archive always uses forward slashes, including on Windows.
            #[cfg(windows)]
            let relative = relative.replace('\\', "/");
            let kind = entry.file_type().map_err(extensions::err)?;
            hash.update((relative.len() as u64).to_le_bytes());
            hash.update(relative.as_bytes());
            if kind.is_dir() {
                hash.update([0]);
                visit(root, &path, depth + 1, hash, count, size)?;
            } else if kind.is_file() {
                hash.update([1]);
                let module = relative == super::desktop::MODULE;
                let bytes = read_file(
                    &path,
                    if module {
                        64 * 1024 * 1024
                    } else {
                        api::MAX_FRAME
                    },
                )?;
                if !module {
                    *size += bytes.len();
                }
                if *size > 32 * 1024 * 1024 {
                    return Err("插件快照超过 32 MiB".into());
                }
                hash.update((bytes.len() as u64).to_le_bytes());
                hash.update(&bytes);
            } else {
                return Err("插件快照含符号链接或特殊文件".into());
            }
        }
        Ok(())
    }
    let mut hash = Sha256::new();
    if !std::fs::symlink_metadata(dir)
        .map_err(extensions::err)?
        .is_dir()
    {
        return Err("插件快照不是普通目录".into());
    }
    visit(dir, dir, 0, &mut hash, &mut 0, &mut 0)?;
    Ok(format!("{:x}", hash.finalize()))
}

/// Native manifests have no program entry, runtime or Worker extension points.
/// Normalize only the data needed by the common permission and upgrade paths.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NativeTasks {
    manifest_version: u32,
    id: String,
    name: String,
    #[serde(default)]
    description: String,
    version: String,
    api: String,
    execution: String,
    capabilities: Vec<api::Capability>,
    #[serde(default)]
    files: Vec<String>,
    contributes: TaskViews,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskViews {
    views: Vec<api::ui::View>,
}

pub(super) fn native_manifest(bytes: &[u8], signed: bool) -> Result<api::CodeManifest> {
    use api::ui::Surface;
    let doc: NativeTasks =
        serde_json::from_slice(bytes).map_err(|e| format!("原生任务来源清单无效：{e}"))?;
    let label = |s: &str, max| {
        !s.trim().is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control)
    };
    if doc.manifest_version != 1
        || doc.execution != "native"
        || doc.api.strip_prefix('^') != Some(api::task_spec::EXTENDED_API)
        || !super::manifest::namespace_id(&doc.id)
        || !label(&doc.name, 96)
        || (!doc.description.is_empty() && !label(&doc.description, 300))
        || semver::Version::parse(&doc.version).is_err()
        || doc.capabilities != [api::Capability::Network]
    {
        return Err("原生任务来源需要有效的插件标识、版本、API ^1.9 和网络权限".into());
    }
    let mut expected = if signed {
        vec![super::desktop::MODULE, super::desktop::PROOF]
    } else {
        vec![]
    };
    expected.sort_unstable();
    let mut files = doc.files.iter().map(String::as_str).collect::<Vec<_>>();
    files.sort_unstable();
    if files != expected {
        return Err("纯原生任务包只能包含清单、原生模块和签名".into());
    }
    let views = doc.contributes.views;
    api::ui::validate_views(&views)?;
    api::composer::validate(&views)?;
    if views.is_empty()
        || views.iter().any(|v| {
            v.task_mcp.is_some()
                || match v.surface {
                    Surface::TaskSource => v.task.is_none(),
                    Surface::ComposerSource => v.task_source.is_none() || v.task.is_some(),
                    _ => true,
                }
        })
    {
        return Err("原生任务来源只支持事项页面和关联的输入框入口".into());
    }
    Ok(api::CodeManifest {
        manifest_version: doc.manifest_version,
        id: doc.id,
        name: doc.name,
        description: doc.description,
        version: doc.version,
        api: doc.api,
        execution: doc.execution,
        runtime: None,
        main: String::new(),
        files: doc.files,
        capabilities: doc.capabilities.into_iter().collect(),
        contributes: api::Contributions {
            views,
            ..Default::default()
        },
    })
}

/// Dynamic packages require the publisher/SDK check. A data-only declaration
/// for a statically linked host must match the exact built-in fingerprint.
pub(crate) fn inspect(dir: &Path, signed: bool) -> Result<Option<Review>> {
    let path = dir.join(super::manifest::FILE);
    if !path.exists() {
        return Ok(None);
    }
    let bytes = read_file(&path, 256 * 1024)?;
    let raw: serde_json::Value = serde_json::from_slice(&bytes).map_err(extensions::err)?;
    match raw["execution"].as_str() {
        Some("worker") => super::worker::inspect(dir),
        Some("native") => {
            let manifest = native_manifest(&bytes, signed)?;
            let digest = fingerprint(dir)?;
            if !signed && !crate::task_sources::native::linked(&manifest, &digest) {
                return Err("原生任务来源必须使用已签名的桌面插件包或已登记的静态声明".into());
            }
            Ok(Some(Review {
                manifest,
                digest,
                market: None,
                observe: false,
                approved_views: BTreeMap::new(),
                view_epochs: BTreeMap::new(),
                storage: None,
            }))
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions::{Library, catalog};
    use crate::plugins::{desktop, node_runtime, worker};
    use serde_json::{Value, json};
    use std::fs;

    fn source() -> Value {
        let mut doc: Value = serde_json::from_str(include_str!(
            "../../../../examples/plugins/incident-desk/dolina-plugin.json"
        ))
        .unwrap();
        doc["execution"] = json!("native");
        doc["capabilities"] = json!(["network"]);
        doc["files"] = json!([]);
        doc.as_object_mut().unwrap().remove("main");
        doc
    }

    #[test]
    fn native_declarations_cannot_start_a_worker_or_hide_extra_permissions() {
        let valid = |doc: &Value| native_manifest(&serde_json::to_vec(doc).unwrap(), false).is_ok();
        assert!(valid(&source()));
        for (name, value) in [
            ("main", json!("main.mjs")),
            ("runtime", json!({"node":">=24 <27"})),
            ("files", json!(["sdk.mjs"])),
            ("capabilities", json!([])),
            ("capabilities", json!(["network", "network"])),
            ("capabilities", json!(["network", "process"])),
            ("execution", json!("worker")),
            ("api", json!("^1.6")),
        ] {
            let mut doc = source();
            doc[name] = value;
            assert!(!valid(&doc), "{name}");
        }
        for addition in [
            json!({"commands":[]}),
            json!({"hooks":[]}),
            json!({"views":[]}),
            json!({"views":[{"surface":"sidebarPage","id":"view","title":"Page"}]}),
            json!({"views":[{"surface":"composerSource","id":"pick","title":"Pick","taskSource":"absent"}]}),
        ] {
            let mut doc = source();
            doc["contributes"]
                .as_object_mut()
                .unwrap()
                .extend(addition.as_object().unwrap().clone());
            assert!(!valid(&doc));
        }
    }

    #[test]
    fn signed_task_install_requires_consent_has_no_worker_and_fails_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let folder = root.join("package");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("dolina-plugin.json"), source().to_string()).unwrap();
        let archive = root.join("fixture.dolina");
        let load = || catalog::plugin_source(archive.to_str().unwrap());
        let pack = || {
            worker::dev(
                [
                    "pack".into(),
                    folder.as_os_str().into(),
                    archive.as_os_str().into(),
                ]
                .into_iter(),
            )
        };
        assert!(catalog::plugin_source(folder.to_str().unwrap()).is_err());
        assert!(pack().is_err());
        desktop::sign_fixture(&folder);
        let packed = pack().unwrap();
        assert_eq!(
            packed["files"],
            json!([
                "dolina-plugin.json",
                "native/desktop.dylib",
                "native/desktop.json"
            ])
        );
        assert!(worker::inspect(&folder).unwrap().is_none());
        assert!(catalog::install_plugin(&root, load().unwrap()).is_err());
        let install = |allow_native, network: bool| {
            let mut draft = load().unwrap();
            catalog::prepare_worker_review(&root, &mut draft).unwrap();
            catalog::install_reviewed_worker(
                &root,
                draft,
                catalog::WorkerConsent {
                    desktop: allow_native,
                    checked: network
                        .then_some(api::Capability::Network)
                        .into_iter()
                        .collect(),
                    sidebar: ["incidents".into(), "pickIncident".into()]
                        .into_iter()
                        .collect(),
                    ..Default::default()
                },
            )
        };
        assert!(install(false, true).is_err());
        assert!(install(true, false).is_err());
        install(true, true).unwrap();
        let saved = || Library::load(&root).unwrap().plugins.remove(0);
        let plugin = saved();
        assert!(plugin.worker.is_none());
        assert!(node_runtime::requirement(&plugin).is_none());
        assert!(!root.join("plugin-runtimes").exists());
        let review = plugin.native_tasks.as_ref().unwrap();
        let view = &review.approved_views["incidents"];
        assert_eq!(review.approved_views.len(), 2);
        desktop::verify_snapshot(&plugin).unwrap();
        // The fixture has a signed but unloaded image. No fallback to JS.
        assert!(worker::pages::available(&root, Some(&root)).is_empty());
        catalog::set_worker_page(&root, &plugin, view, false).unwrap();
        let revoked = saved();
        assert!(
            !revoked
                .review()
                .unwrap()
                .approved_views
                .contains_key("incidents")
        );
        catalog::set_worker_page(&root, &revoked, view, true).unwrap();
        assert_ne!(
            saved().review().unwrap().view_epochs["incidents"],
            review.view_epochs["incidents"]
        );
        fs::write(plugin.dir.join("main.mjs"), "").unwrap();
        assert!(desktop::verify_snapshot(&plugin).is_err());
    }
}
