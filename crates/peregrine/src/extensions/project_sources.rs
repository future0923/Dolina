//! Read-only discovery of repository-owned extensions and review identities.

use std::{fs, io::{self, Read as _}, path::{Path, PathBuf}};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{Library, Result, Scope, Skill, Transport, catalog, err};

const MAX_CONFIG: u64 = 256 * 1024;
const MAX_SKILL_BYTES: u64 = 8 * 1024 * 1024;
const MAX_ITEMS: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct Review {
    pub(crate) project: PathBuf,
    pub(crate) source: PathBuf,
    pub(crate) name: String,
    fingerprint: String,
}

#[derive(Clone)]
pub(crate) struct Candidate<T> {
    pub review: Review,
    pub value: T,
    pub scripts: usize,
}

#[derive(Clone, Default)]
pub(crate) struct Discovery {
    pub mcp: Vec<Candidate<Transport>>,
    pub skills: Vec<Candidate<Skill>>,
    pub errors: Vec<(PathBuf, String)>,
}

fn bounded(path: &Path, max: u64) -> Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path).map_err(err)?;
    if !meta.is_file() || meta.len() > max { return Err("来源须为大小受限的普通文件".into()); }
    let mut bytes = Vec::new();
    fs::File::open(path).map_err(err)?.take(max + 1).read_to_end(&mut bytes).map_err(err)?;
    if bytes.len() as u64 > max { return Err("来源超过大小限制".into()); }
    Ok(bytes)
}

fn local(root: &Path, path: &Path) -> Result<PathBuf> {
    let relative = path.strip_prefix(root).map_err(err)?;
    let mut resolved = root.to_path_buf();
    for part in relative.components() {
        let std::path::Component::Normal(part) = part else { return Err("路径必须位于项目内".into()); };
        resolved.push(part);
        if fs::symlink_metadata(&resolved).map_err(err)?.file_type().is_symlink() {
            return Err("项目来源不能使用符号链接".into());
        }
    }
    if resolved.canonicalize().map_err(err)? != resolved { return Err("来源路径已变更".into()); }
    Ok(resolved)
}

fn children(path: &Path, max: usize) -> Result<Vec<PathBuf>> {
    let mut out = fs::read_dir(path).map_err(err)?.take(max + 1)
        .map(|entry| entry.map(|entry| entry.path()).map_err(err)).collect::<Result<Vec<_>>>()?;
    if out.len() > max { return Err("项目来源条目过多".into()); }
    out.sort_unstable();
    Ok(out)
}

fn add_digest(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_be_bytes());
    hash.update(bytes);
}

fn reviewed(project: &Path, path: &Path, name: &str, hash: Sha256) -> Review {
    Review { project: project.to_path_buf(), source: path.to_path_buf(), name: name.to_owned(),
        fingerprint: format!("{:x}", hash.finalize()) }
}

fn snapshot_id(receipt: &Review) -> String {
    let mut hash = Sha256::new();
    for component in [receipt.project.as_os_str().as_encoded_bytes(), receipt.source.as_os_str().as_encoded_bytes(),
        receipt.name.as_bytes(), receipt.fingerprint.as_bytes()] { add_digest(&mut hash, component); }
    format!("{:x}", hash.finalize())
}

fn snapshot(data: &Path, receipt: &Review) -> PathBuf {
    data.join("project-approved").join(snapshot_id(receipt))
}

fn snapshot_program(dir: &Path, executable: &Path) -> Result<PathBuf> {
    let name = executable.file_name().ok_or("项目启动文件缺少文件名")?;
    Ok(dir.join("program").join(name))
}

fn project_executable(project: &Path, argv: &[String]) -> Result<Option<PathBuf>> {
    let exe = Path::new(&argv[0]);
    if exe.is_absolute() {
        return if exe.starts_with(project) { local(project, exe).map(Some) } else { Ok(None) };
    }
    if exe.components().count() > 1 || argv[0].contains(['/', '\\']) {
        let relative = exe.strip_prefix(".").unwrap_or(exe);
        return local(project, &project.join(relative)).map(Some);
    }
    Ok(None)
}

fn mcp(project: &Path, path: &Path, out: &mut Discovery) -> Result<()> {
    local(project, path)?;
    let bytes = bounded(path, MAX_CONFIG)?;
    let config: Value = serde_json::from_slice(&bytes).map_err(err)?;
    let servers = config.get("mcpServers").and_then(Value::as_object).ok_or("缺少 mcpServers 对象")?;
    if servers.len() > MAX_ITEMS { return Err("项目 MCP 服务条目过多".into()); }
    for (name, entry) in servers {
        let candidate: Result<Candidate<Transport>> = (|| {
            super::validate_server_name(name)?;
            let fields = entry.as_object().ok_or("项目 MCP 服务须为对象")?;
            if fields.keys().any(|key| !matches!(key.as_str(), "type" | "command" | "args" | "url")) {
                return Err("项目 MCP 需要单独配置环境、授权或工作目录".into());
            }
            let url = fields.contains_key("url");
            let cmd = fields.contains_key("command");
            if url == cmd || (url && fields.contains_key("args"))
                || fields.get("args").is_some_and(|args| !args.is_array())
                || fields.get("type").is_some_and(|kind| match kind.as_str() {
                    Some("stdio") => !cmd,
                    Some("http" | "streamable-http") => !url,
                    _ => true,
                }) {
                return Err("项目 MCP 必须声明一种匹配的连接方式".into());
            }
            let value = catalog::mcp_transport(entry)?;
            let mut hash = Sha256::new();
            add_digest(&mut hash, &bytes);
            if let Transport::Stdio { argv } = &value
                && let Some(script) = project_executable(project, argv)? {
                add_digest(&mut hash, &bounded(&script, MAX_SKILL_BYTES)?);
            }
            Ok(Candidate { review: reviewed(project, path, name, hash), value, scripts: 0 })
        })();
        match candidate {
            Ok(candidate) => out.mcp.push(candidate),
            Err(error) => out.errors.push((path.to_owned(), format!("{name}: {error}"))),
        }
    }
    Ok(())
}

fn skill(project: &Path, dir: &Path, copy: Option<&Path>) -> Result<Candidate<Skill>> {
    let mut pending = vec![local(project, dir)?];
    let mut visited = 0;
    let mut scripts = 0;
    let mut remaining = MAX_SKILL_BYTES;
    let mut hash = Sha256::new();
    while let Some(path) = pending.pop() {
        visited += 1;
        if visited > MAX_ITEMS { return Err("技能包含过多文件".into()); }
        let metadata = fs::symlink_metadata(&path).map_err(err)?;
        let relative = path.strip_prefix(dir).map_err(err)?;
        add_digest(&mut hash, relative.as_os_str().as_encoded_bytes());
        if metadata.is_dir() {
            add_digest(&mut hash, b"directory");
            if let Some(copy) = copy { fs::create_dir_all(copy.join(relative)).map_err(err)?; }
            pending.extend(children(&path, MAX_ITEMS)?.into_iter().rev());
        } else {
            if relative.starts_with("scripts") || relative.extension().and_then(|ext| ext.to_str()).is_some_and(|ext|
                matches!(ext.to_ascii_lowercase().as_str(), "sh" | "bash" | "zsh" | "py" | "js" | "mjs" | "ts" |
                    "rb" | "pl" | "ps1" | "cmd" | "bat")) {
                scripts += 1;
            }
            let bytes = bounded(&path, remaining)?;
            remaining -= bytes.len() as u64;
            add_digest(&mut hash, b"file");
            add_digest(&mut hash, &bytes);
            if let Some(copy) = copy {
                let destination = copy.join(relative);
                super::write_private(&destination, &bytes)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    if metadata.permissions().mode() & 0o100 != 0 {
                        fs::set_permissions(&destination, fs::Permissions::from_mode(0o700)).map_err(err)?;
                    }
                }
            }
        }
    }
    let mut value = catalog::inspect_skill(copy.unwrap_or(dir))?;
    value.scope = Scope::Project { root: project.to_path_buf() };
    let review = reviewed(project, &dir.join("SKILL.md"), &value.name, hash);
    Ok(Candidate { review, value, scripts })
}

pub(crate) fn discover(project: &Path) -> Result<Discovery> {
    let project = project.canonicalize().map_err(err)?;
    let mut found = Discovery::default();
    let mcp_path = project.join(".mcp.json");
    if !matches!(fs::symlink_metadata(&mcp_path), Err(error) if error.kind() == io::ErrorKind::NotFound)
        && let Err(error) = mcp(&project, &mcp_path, &mut found) {
        found.errors.push((mcp_path, error));
    }
    let skills_path = project.join(".agents/skills");
    if !matches!(fs::symlink_metadata(&skills_path), Err(error) if error.kind() == io::ErrorKind::NotFound) {
        match local(&project, &skills_path).and_then(|path| children(&path, MAX_ITEMS)) {
            Ok(dirs) => for dir in dirs {
                if !dir.is_dir() { continue; }
                match skill(&project, &dir, None) {
                    Ok(candidate) => found.skills.push(candidate),
                    Err(error) => found.errors.push((dir, error)),
                }
            },
            Err(error) => found.errors.push((skills_path, error)),
        }
    }
    Ok(found)
}

pub(crate) fn is_current(project: &Path, receipt: &Review) -> bool {
    if project.canonicalize().ok().as_ref() != Some(&receipt.project) { return false; }
    if receipt.source == receipt.project.join(".mcp.json") {
        let mut found = Discovery::default();
        return mcp(&receipt.project, &receipt.source, &mut found).is_ok()
            && found.mcp.iter().any(|item| item.review == *receipt);
    }
    receipt.source.parent().is_some_and(|dir| skill(&receipt.project, dir, None)
        .is_ok_and(|item| item.review == *receipt))
}

fn same_source(left: &Review, right: &Review) -> bool {
    left.project == right.project && left.source == right.source && left.name == right.name
}

pub(crate) fn approve(data: &Path, receipt: &Review) -> Result<()> {
    let found = discover(&receipt.project)?;
    let dest = snapshot(data, receipt);
    let parent = dest.parent().ok_or("无效快照路径")?;
    fs::create_dir_all(parent).map_err(err)?;
    let temp = tempfile::Builder::new().prefix("review-").tempdir_in(parent).map_err(err)?;
    if let Some(candidate) = found.skills.iter().find(|candidate| candidate.review == *receipt) {
        let copy = skill(&receipt.project, &candidate.value.dir, Some(&temp.path().join("skill")))?;
        if copy.review != *receipt { return Err("项目来源已变更，请重新审核".into()); }
    } else if let Some(Candidate { value: Transport::Stdio { argv }, .. }) =
        found.mcp.iter().find(|candidate| candidate.review == *receipt)
        && let Some(script) = project_executable(&receipt.project, argv)?
    {
        let bytes = bounded(&script, MAX_SKILL_BYTES)?;
        let config = bounded(&receipt.source, MAX_CONFIG)?;
        let mut hash = Sha256::new();
        add_digest(&mut hash, &config);
        add_digest(&mut hash, &bytes);
        if reviewed(&receipt.project, &receipt.source, &receipt.name, hash) != *receipt {
            return Err("项目来源已变更，请重新审核".into());
        }
        let path = snapshot_program(temp.path(), &script)?;
        super::write_private(&path, &bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(err)?;
        }
    } else if !found.mcp.iter().any(|candidate| candidate.review == *receipt) {
        return Err("项目来源已变更，请重新审核".into());
    }
    if !dest.is_dir() && let Err(error) = fs::rename(temp.path(), &dest) && !dest.is_dir() {
        return Err(err(error));
    }
    Library::update(data, |library| {
        library.project_reviews.retain(|other| !same_source(other, receipt));
        library.project_reviews.push(receipt.clone());
        Ok(())
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status { Pending, Approved, Changed }

pub(crate) fn status(library: &Library, receipt: &Review) -> Status {
    match library.project_reviews.iter().find(|other| same_source(other, receipt)) {
        Some(other) if other == receipt => Status::Approved,
        Some(_) => Status::Changed,
        None => Status::Pending,
    }
}

pub(crate) fn stamp(library: &Library, project: &Path) -> Vec<Review> {
    let mut valid = Vec::new();
    if library.project_reviews.iter().any(|review| review.project == project)
        && let Ok(found) = discover(project) {
        valid.extend(found.mcp.into_iter().map(|item| item.review)
            .chain(found.skills.into_iter().map(|item| item.review))
            .filter(|receipt| status(library, receipt) == Status::Approved));
        valid.sort();
    }
    valid
}

pub(super) fn sources(data: &Path, library: &Library, project: &Path) -> (Vec<(super::Mcp, Review)>, Vec<Skill>) {
    if !library.project_reviews.iter().any(|review| review.project == project) { return (vec![], vec![]); }
    let Ok(found) = discover(project) else { return (vec![], vec![]); };
    let mcp = found.mcp.into_iter().filter(|item| status(library, &item.review) == Status::Approved)
        .filter_map(|Candidate { review, mut value, .. }| {
            if let Transport::Stdio { argv } = &mut value
                && let Some(script) = project_executable(project, argv).ok()? {
                let program = snapshot_program(&snapshot(data, &review), &script).ok()?;
                if !program.is_file() { return None; }
                argv[0] = program.to_str()?.to_owned();
            }
            Some((super::Mcp {
                name: review.name.clone(), transport: value, owner: None, scope: Scope::Project { root: project.to_owned() },
                on: true, allowed: None, options: Default::default(), oauth_client: None, secret_name: None, ask_writes: false, blocked: Default::default(),
                per_session: true, idle_minutes: super::default_mcp_idle(),
            }, review))
        }).collect();
    let skills = found.skills.into_iter().filter(|item| status(library, &item.review) == Status::Approved)
        .filter_map(|Candidate { review, value, .. }| {
            let path = snapshot(data, &review).join("skill");
            let mut current = catalog::inspect_skill(&path).ok()?;
            current.scope = value.scope;
            Some(current)
        }).collect();
    (mcp, skills)
}

pub(crate) fn approved(data: &Path, project: &Path, receipt: &Review) -> bool {
    Library::load(data).is_ok_and(|library| library.project_reviews.contains(receipt))
        && is_current(project, receipt)
}

pub(crate) fn revoke(data: &Path, receipt: &Review) -> Result<()> {
    Library::update(data, |library| {
        library.project_reviews.retain(|other| !same_source(other, receipt));
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_source_reviews_are_scoped_to_root_and_content_and_never_execute() {
        let data = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let root = repo.path();
        let package = root.join(".agents/skills/release");
        fs::create_dir_all(&package).unwrap();
        fs::create_dir_all(root.join("scripts")).unwrap();
        fs::write(package.join("SKILL.md"), "---\nname: release\ndescription: checklist\n---\nRead this.").unwrap();
        fs::write(package.join("helper.sh"), "echo test").unwrap();
        let script = root.join("scripts/mcp.sh");
        fs::write(&script, "touch marker").unwrap();
        fs::write(root.join(".mcp.json"), r#"{"mcpServers":{"test":{"command":"./scripts/mcp.sh"},"blocked":{"command":"oops","env":{"TOKEN":"secret"}}}}"#).unwrap();
        let result = discover(root).unwrap();
        assert_eq!((result.mcp.len(), result.skills.len(), result.errors.len()), (1, 1, 1));
        assert_eq!(result.skills[0].scripts, 1);
        let srv = &result.mcp[0].review;
        let sk = &result.skills[0].review;
        assert!(is_current(root, srv) && is_current(root, sk));
        assert!(!is_current(other.path(), srv));
        assert!(!approved(data.path(), root, srv));
        approve(data.path(), srv).unwrap();
        approve(data.path(), sk).unwrap();
        assert!(approved(data.path(), root, srv) && approved(data.path(), root, sk));
        assert!(!approved(data.path(), other.path(), srv));
        assert!(!root.join("marker").exists());
        fs::write(&script, "echo changed").unwrap();
        assert!(!is_current(root, srv) && is_current(root, sk));
        assert!(!approved(data.path(), root, srv));
        assert!(approve(data.path(), srv).is_err());
        let reviewed = discover(root).unwrap().mcp.remove(0).review;
        approve(data.path(), &reviewed).unwrap();
        assert!(approved(data.path(), root, &reviewed));
        revoke(data.path(), &reviewed).unwrap();
        assert!(!approved(data.path(), root, &reviewed));
        fs::write(package.join("helper.sh"), "echo changed").unwrap();
        assert!(!is_current(root, sk));
        assert!(!approved(data.path(), root, sk));
    }

    #[cfg(unix)]
    #[test]
    fn project_source_rejects_symlink_in_skill_bundle_and_mcp_config() {
        use std::os::unix::fs::symlink;
        let repo = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        let package = repo.path().join(".agents/skills/example");
        fs::create_dir_all(&package).unwrap();
        fs::write(external.path().join("SKILL.md"), "not project content").unwrap();
        symlink(external.path().join("SKILL.md"), package.join("SKILL.md")).unwrap();
        symlink(external.path().join("SKILL.md"), repo.path().join(".mcp.json")).unwrap();
        let result = discover(repo.path()).unwrap();
        assert!(result.skills.is_empty() && result.mcp.is_empty());
        assert_eq!(result.errors.len(), 2);
    }
}
