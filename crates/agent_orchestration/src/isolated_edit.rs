use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, atomic::AtomicBool},
};

use rustix::fs::{self as sys, AtFlags, Mode, OFlags, RenameFlags};
use sha2::{Digest, Sha256};

use crate::{Error, Result, project_source::valid_path};

mod pi;
mod runner;
pub use pi::PiMember;
pub use runner::TestCommand;

/// Test an independently edited copy. The host checks the user's command
/// permission against the detected command before calling run_member_test.
pub fn member_test(
    project: &Path,
    work: &Path,
    tracked: &BTreeSet<String>,
    changed: &[String],
    path: &OsStr,
) -> Result<TestCommand> {
    runner::Project {
        root: project,
        tracked,
        read: &|name| {
            let file = work.join(name);
            (file.metadata().ok()?.len() <= MAX_EDITABLE_FILE)
                .then(|| fs::read_to_string(file).ok())
                .flatten()
        },
        path,
    }
    .member_command(changed)
}

pub fn run_member_test(
    command: &TestCommand,
    project: &Path,
    work: &Path,
    scratch: &Path,
    path: &OsStr,
    cancel: &AtomicBool,
) -> Result<(Option<bool>, String)> {
    let (status, log) =
        runner::run_cancellable(command, project, work, scratch, path, Some(cancel))?;
    Ok((status, clean_output(&log)))
}

pub const MAX_MEMBERS: usize = 2;
const MAX_TRACKED: usize = 50_000;
const MAX_EDITABLE_FILE: u64 = 512 * 1024;
const MAX_MEMBER_FILES: usize = 16;
const MAX_PLAN_PATHS: usize = 1500;
const MAX_CHANGED: usize = 64;
const MAX_PATCH: usize = 8 * 1024 * 1024;

const SOURCE_EXTENSIONS: &[&str] = &[
    "rs", "py", "go", "js", "jsx", "ts", "tsx", "mjs", "cjs", "mts", "cts", "vue", "svelte",
    "java", "kt", "kts", "swift", "c", "h", "cc", "cpp", "cxx", "hpp", "m", "mm", "rb", "php",
    "cs", "scala", "sh", "bash", "zsh", "sql", "html", "htm", "css", "scss", "sass", "less",
    "json", "toml", "yaml", "yml", "md", "txt", "xml", "gradle", "proto", "graphql", "lua", "dart",
    "ex", "exs", "erl", "hs", "ml", "clj", "r", "jl", "zig",
];

/// One planned member: the files it may change and its part of the task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assignment {
    pub files: Vec<String>,
    pub task: String,
}

/// New contents of the files one member changed in its own copy.
pub struct MemberEdit(BTreeMap<String, Vec<u8>>);

/// A checkout of one committed revision. Every member copy and the final
/// candidate are clonefile copies of it; the project itself is never written.
pub struct Baseline {
    project: PathBuf,
    head: String,
    tracked: BTreeSet<String>,
    path: OsString,
    scratch: tempfile::TempDir,
}

/// The committed revision of a project whose tests Peregrine can find and run.
pub fn inspect(project: &Path, path: &OsStr) -> Result<String> {
    let baseline = Baseline::capture(project, &head(&project.canonicalize()?)?, path)?;
    Ok(baseline.head)
}

impl Baseline {
    /// `path` is the user's login-shell PATH, used to find the test tools.
    pub fn capture(project: &Path, revision: &str, path: &OsStr) -> Result<Self> {
        let project = project.canonicalize()?;
        if head(&project)? != revision {
            return Err(Error::Stale);
        }
        let tracked = tracked(&project, revision)?;
        let scratch = tempfile::Builder::new()
            .prefix("peregrine-isolated-")
            .tempdir_in("/private/tmp")?;
        let index = scratch.path().join("index");
        let base = scratch.path().join("base");
        let prefix = format!("--prefix={}/", base.to_str().ok_or(Error::State)?);
        git(
            &project,
            &[("GIT_INDEX_FILE", index.as_os_str())],
            &["read-tree", revision],
        )?;
        git(
            &project,
            &[("GIT_INDEX_FILE", index.as_os_str())],
            &["checkout-index", "-a", "-f", &prefix],
        )?;
        let baseline = Self {
            project,
            head: revision.to_owned(),
            tracked,
            path: path.to_owned(),
            scratch,
        };
        baseline.test_command(&[])?;
        Ok(baseline)
    }

    pub fn revision(&self) -> &str {
        &self.head
    }

    fn base(&self) -> PathBuf {
        self.scratch.path().join("base")
    }

    /// Committed source files a member may be asked to change. Tests are fixed checks.
    pub fn editable(&self) -> Vec<String> {
        let base = self.base();
        self.tracked
            .iter()
            .filter(|path| editable_path(path))
            .filter(|path| {
                fs::symlink_metadata(base.join(path))
                    .is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_EDITABLE_FILE)
            })
            .cloned()
            .collect()
    }

    /// The project's own test command for a change to `files`.
    pub fn test_command(&self, files: &[String]) -> Result<TestCommand> {
        let base = self.base();
        let read = |file: &str| {
            self.tracked
                .contains(file)
                .then(|| fs::read_to_string(base.join(file)).ok())
                .flatten()
        };
        runner::Project {
            root: &self.project,
            tracked: &self.tracked,
            read: &read,
            path: &self.path,
        }
        .detect(files)
    }

    /// Lets a read-only Pi split the task into at most two single-file assignments.
    pub fn plan(&self, member: &PiMember, task: &str) -> Result<Vec<Assignment>> {
        check_task(task)?;
        let editable = self.editable();
        let whole = || Assignment {
            files: editable.clone(),
            task: task.to_owned(),
        };
        match editable.len() {
            0 => return Err(Error::Invalid("editable source files")),
            1 => return Ok(vec![whole()]),
            _ => {}
        }
        let (scratch, work) = self.copy()?;
        let listed = &editable[..editable.len().min(MAX_PLAN_PATHS)];
        let reply = member.plan(
            scratch.path(),
            &work,
            task,
            listed,
            listed.len() < editable.len(),
        )?;
        match parse_plan(&reply, &editable) {
            Some(plan) => Ok(plan),
            None if editable.len() <= MAX_MEMBER_FILES => Ok(vec![whole()]),
            None => Err(Error::Invalid("isolated plan")),
        }
    }

    /// Runs one Pi in a fresh copy; the sandbox lets it write only `files`.
    pub fn edit(
        &self,
        member: &PiMember,
        task: &str,
        files: &[String],
        cancel: &AtomicBool,
    ) -> Result<MemberEdit> {
        check_task(task)?;
        let editable: BTreeSet<String> = self.editable().into_iter().collect();
        if files.is_empty()
            || files.len() > MAX_MEMBER_FILES
            || files.iter().any(|name| !editable.contains(name))
        {
            return Err(Error::Invalid("editable source files"));
        }
        let (scratch, work) = self.copy()?;
        let allowed: Vec<_> = files.iter().collect();
        member.edit(scratch.path(), &work, task, &allowed, cancel)?;
        let base = self.base();
        let mut changed = BTreeMap::new();
        for name in files {
            let path = work.join(name);
            if !fs::symlink_metadata(&path)?.is_file() {
                return Err(Error::Conflict);
            }
            let data = fs::read(&path)?;
            if data != fs::read(base.join(name))? {
                changed.insert(name.clone(), data);
            }
        }
        if changed.is_empty() {
            return Err(Error::Invalid("empty isolated patch"));
        }
        Ok(MemberEdit(changed))
    }

    /// Combines member edits on a clean copy, checks the patch applies and runs the tests.
    pub fn verify(&self, parts: &[MemberEdit]) -> Result<Verdict> {
        let mut changed = BTreeMap::new();
        for MemberEdit(part) in parts {
            for (name, data) in part {
                if changed.insert(name.clone(), data).is_some() {
                    return Err(Error::Conflict);
                }
            }
        }
        if changed.is_empty() {
            return Err(Error::Invalid("empty isolated patch"));
        }
        if changed.len() > MAX_CHANGED {
            return Err(Error::Conflict);
        }
        let (scratch, work) = self.copy()?;
        for (name, data) in &changed {
            let path = work.join(name);
            if !fs::symlink_metadata(&path)?.is_file() {
                return Err(Error::Conflict);
            }
            fs::write(&path, data)?;
        }
        let paths: Vec<String> = changed.keys().cloned().collect();
        let patch = self.diff(&work, &paths)?;
        if patch.is_empty() {
            return Err(Error::Invalid("empty isolated patch"));
        }
        if patch.len() > MAX_PATCH {
            return Err(Error::Conflict);
        }
        self.check_applies(&patch)?;
        let command = self.test_command(&paths)?;
        let (passed, output) =
            runner::run(&command, &self.project, &work, scratch.path(), &self.path)?;
        let diff = String::from_utf8(patch).map_err(|_| Error::Conflict)?;
        if passed != Some(true) {
            return Ok(Verdict::Failed(FailedCheck {
                revision: self.head.clone(),
                command: command.display().to_owned(),
                diff: diff.into(),
                changed_paths: paths.into(),
                output: clean_output(&output).into(),
                timed_out: passed.is_none(),
            }));
        }
        let fingerprint = format!("{:x}", Sha256::digest(diff.as_bytes()));
        Ok(Verdict::Passed(ReviewedPatch {
            revision: self.head.clone(),
            command: command.display().to_owned(),
            patch: diff.into(),
            fingerprint,
            changed_paths: paths.into(),
        }))
    }

    fn diff(&self, work: &Path, paths: &[String]) -> Result<Vec<u8>> {
        let index = self.scratch.path().join("index");
        let tree = format!("--work-tree={}", work.to_str().ok_or(Error::State)?);
        let mut args = vec![
            tree.as_str(),
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--full-index",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--",
        ];
        args.extend(paths.iter().map(String::as_str));
        git(
            &self.project,
            &[("GIT_INDEX_FILE", index.as_os_str())],
            &args,
        )
    }

    fn check_applies(&self, patch: &[u8]) -> Result<()> {
        let (scratch, pristine) = self.copy()?;
        let file = scratch.path().join("check.patch");
        fs::write(&file, patch)?;
        git(
            &pristine,
            &[],
            &["apply", "--check", "--", file.to_str().ok_or(Error::State)?],
        )
        .map(drop)
        .map_err(|_| Error::Conflict)
    }

    fn copy(&self) -> Result<(tempfile::TempDir, PathBuf)> {
        let scratch = tempfile::Builder::new()
            .prefix("peregrine-isolated-")
            .tempdir_in("/private/tmp")?;
        let work = scratch.path().join("work");
        let base = self.base();
        let cloned = |flags: &[&str]| {
            Command::new("/bin/cp")
                .args(flags)
                .arg(&base)
                .arg(&work)
                .env_clear()
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        };
        if !cloned(&["-c", "-R"]) {
            let _ = fs::remove_dir_all(&work);
            if !cloned(&["-R", "-p"]) {
                return Err(Error::State);
            }
        }
        Ok((scratch, work))
    }
}

/// Runs git in `dir` without global or system configuration, hooks or prompts.
fn git(dir: &Path, envs: &[(&str, &OsStr)], args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new("/usr/bin/git")
        .current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("GIT_CEILING_DIRECTORIES", dir.parent().ok_or(Error::State)?)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .envs(envs.iter().copied())
        .args([
            "--no-optional-locks",
            "--literal-pathspecs",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.quotePath=false",
        ])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err(Error::Invalid("isolated git"));
    }
    Ok(output.stdout)
}

fn head(project: &Path) -> Result<String> {
    let top = git(project, &[], &["rev-parse", "--show-toplevel"])
        .map_err(|_| Error::Invalid("isolated project root"))?;
    let top = String::from_utf8(top).map_err(|_| Error::State)?;
    if Path::new(top.trim()).canonicalize()? != project {
        return Err(Error::Invalid("isolated project root"));
    }
    let head = git(project, &[], &["rev-parse", "--verify", "HEAD^{commit}"])
        .map_err(|_| Error::Invalid("isolated project root"))?;
    let head = String::from_utf8(head).map_err(|_| Error::State)?;
    let head = head.trim();
    if !matches!(head.len(), 40 | 64) || !head.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(Error::State);
    }
    Ok(head.to_owned())
}

/// Committed regular files and symlinks; submodules are skipped.
fn tracked(project: &Path, revision: &str) -> Result<BTreeSet<String>> {
    let listing = git(
        project,
        &[],
        &["ls-tree", "-r", "-z", "--full-tree", revision],
    )?;
    let mut paths = BTreeSet::new();
    for entry in listing
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
    {
        let entry =
            std::str::from_utf8(entry).map_err(|_| Error::Invalid("isolated project files"))?;
        let (meta, path) = entry.split_once('\t').ok_or(Error::State)?;
        if meta.split(' ').nth(1) == Some("blob") && valid_path(path) {
            paths.insert(path.to_owned());
        }
    }
    if paths.is_empty() || paths.len() > MAX_TRACKED {
        return Err(Error::Invalid("isolated project files"));
    }
    Ok(paths)
}

fn check_task(task: &str) -> Result<()> {
    if task.trim().is_empty() || task.len() > 16_384 || task.contains('\0') {
        return Err(Error::Invalid("isolated edit instructions"));
    }
    Ok(())
}

fn parse_plan(reply: &str, editable: &[String]) -> Option<Vec<Assignment>> {
    #[derive(serde::Deserialize)]
    struct Plan {
        members: Vec<Entry>,
    }
    #[derive(serde::Deserialize)]
    struct Entry {
        path: String,
        task: String,
    }
    let json = &reply[reply.find('{')?..=reply.rfind('}')?];
    let plan: Plan = serde_json::from_str(json).ok()?;
    if plan.members.is_empty() || plan.members.len() > MAX_MEMBERS {
        return None;
    }
    let mut seen = BTreeSet::new();
    plan.members
        .into_iter()
        .map(|entry| {
            let path = entry.path.trim().trim_start_matches("./").to_owned();
            let task = entry.task.trim().to_owned();
            (editable.binary_search(&path).is_ok()
                && seen.insert(path.clone())
                && !task.is_empty()
                && task.chars().count() <= 400
                && !task.contains('\0'))
            .then(|| Assignment {
                files: vec![path],
                task,
            })
        })
        .collect()
}

/// The result of running the project's tests on the combined copy.
pub enum Verdict {
    Passed(ReviewedPatch),
    Failed(FailedCheck),
}

impl Verdict {
    /// The patch, or the failed-tests error when the tests did not pass.
    pub fn passed(self) -> Result<ReviewedPatch> {
        match self {
            Self::Passed(patch) => Ok(patch),
            Self::Failed(check) if check.timed_out => Err(Error::Invalid("isolated test timeout")),
            Self::Failed(_) => Err(Error::Invalid("isolated candidate failed tests")),
        }
    }
}

/// A combined change whose tests failed. It can be read, never exported or applied.
#[derive(Clone)]
pub struct FailedCheck {
    revision: String,
    command: String,
    diff: Arc<str>,
    changed_paths: Arc<[String]>,
    output: Arc<str>,
    timed_out: bool,
}

impl FailedCheck {
    pub fn restore(
        revision: String,
        command: String,
        diff: String,
        changed_paths: Vec<String>,
        output: String,
        timed_out: bool,
    ) -> Result<Self> {
        if !valid_revision(&revision)
            || !valid_command(&command)
            || diff.len() > MAX_PATCH
            || !diff.starts_with("diff --git ")
            || output.len() > 2 * runner::OUTPUT_TAIL as usize
            || !valid_changed(&changed_paths)
        {
            return Err(Error::Conflict);
        }
        Ok(Self {
            revision,
            command,
            diff: diff.into(),
            changed_paths: changed_paths.into(),
            output: output.into(),
            timed_out,
        })
    }

    pub fn revision(&self) -> &str {
        &self.revision
    }

    pub fn command(&self) -> &str {
        &self.command
    }

    pub fn diff(&self) -> &str {
        &self.diff
    }

    pub fn changed_paths(&self) -> &[String] {
        &self.changed_paths
    }

    /// The end of the test output, without terminal control sequences.
    pub fn output(&self) -> &str {
        &self.output
    }

    pub fn timed_out(&self) -> bool {
        self.timed_out
    }
}

/// The files `ReviewedPatch::apply` wrote, with hashes of their contents right after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Applied {
    hashes: Vec<(String, String)>,
}

impl Applied {
    pub fn restore(hashes: Vec<(String, String)>) -> Result<Self> {
        let paths: Vec<String> = hashes.iter().map(|(path, _)| path.clone()).collect();
        if !valid_changed(&paths)
            || hashes
                .iter()
                .any(|(_, hash)| hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(Error::Conflict);
        }
        Ok(Self { hashes })
    }

    pub fn hashes(&self) -> &[(String, String)] {
        &self.hashes
    }
}

#[derive(Clone)]
pub struct ReviewedPatch {
    revision: String,
    command: String,
    patch: Arc<str>,
    fingerprint: String,
    changed_paths: Arc<[String]>,
}

impl ReviewedPatch {
    pub fn restore(
        revision: String,
        command: String,
        patch: String,
        fingerprint: String,
        changed_paths: Vec<String>,
    ) -> Result<Self> {
        if !valid_revision(&revision)
            || !valid_command(&command)
            || patch.len() > MAX_PATCH
            || !patch.starts_with("diff --git ")
            || !valid_changed(&changed_paths)
            || format!("{:x}", Sha256::digest(patch.as_bytes())) != fingerprint
        {
            return Err(Error::Conflict);
        }
        Ok(Self {
            revision,
            command,
            patch: patch.into(),
            fingerprint,
            changed_paths: changed_paths.into(),
        })
    }

    pub fn revision(&self) -> &str {
        &self.revision
    }

    /// The test command that passed on the combined copy.
    pub fn command(&self) -> &str {
        &self.command
    }

    pub fn diff(&self) -> &str {
        &self.patch
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn changed_paths(&self) -> &[String] {
        &self.changed_paths
    }

    /// Changed files whose project copy differs from the baseline commit,
    /// whether the difference is staged, unstaged or committed since.
    pub fn apply_conflicts(&self, project: &Path) -> Result<Vec<String>> {
        let project = project.canonicalize()?;
        head(&project)?;
        let mut args = vec![
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            &self.revision,
            "--",
        ];
        args.extend(self.changed_paths.iter().map(String::as_str));
        let listing = git(&project, &[], &args)?;
        listing
            .split(|byte| *byte == 0)
            .filter(|name| !name.is_empty())
            .map(|name| String::from_utf8(name.to_vec()).map_err(|_| Error::Conflict))
            .collect()
    }

    /// Writes the change into the project's working tree. Nothing is staged or committed.
    pub fn apply(&self, project: &Path) -> Result<Applied> {
        let project = project.canonicalize()?;
        if !self.apply_conflicts(&project)?.is_empty() {
            return Err(Error::Conflict);
        }
        self.git_apply(&project, false)?;
        Ok(Applied {
            hashes: self
                .changed_paths
                .iter()
                .map(|path| Ok((path.clone(), file_hash(&project, path)?)))
                .collect::<Result<_>>()?,
        })
    }

    /// Reverses `apply` when none of the files changed after it.
    pub fn unapply(&self, project: &Path, applied: &Applied) -> Result<()> {
        let project = project.canonicalize()?;
        head(&project)?;
        let same = applied.hashes.len() == self.changed_paths.len()
            && applied.hashes.iter().zip(self.changed_paths.iter()).all(
                |((path, hash), changed)| {
                    path == changed && file_hash(&project, path).is_ok_and(|now| &now == hash)
                },
            );
        if !same {
            return Err(Error::Conflict);
        }
        self.git_apply(&project, true)
    }

    fn git_apply(&self, project: &Path, reverse: bool) -> Result<()> {
        let scratch = tempfile::Builder::new()
            .prefix("peregrine-apply-")
            .tempdir_in("/private/tmp")?;
        let file = scratch.path().join("reviewed.patch");
        fs::write(&file, self.patch.as_bytes())?;
        let file = file.to_str().ok_or(Error::State)?;
        let mut args = vec!["apply", "--whitespace=nowarn"];
        if reverse {
            args.push("--reverse");
        }
        let mut check = args.clone();
        check.extend(["--check", "--", file]);
        git(project, &[], &check).map_err(|_| Error::Conflict)?;
        args.extend(["--", file]);
        git(project, &[], &args)
            .map(drop)
            .map_err(|_| Error::Conflict)
    }

    pub fn prepare_export(&self, destination: &Path) -> Result<PatchExport> {
        if !destination.is_absolute() || destination.extension().is_none_or(|ext| ext != "patch") {
            return Err(Error::Invalid("patch destination"));
        }
        let parent = destination
            .parent()
            .ok_or(Error::Invalid("patch destination"))?;
        let name = destination
            .file_name()
            .ok_or(Error::Invalid("patch destination"))?;
        let parent = parent.canonicalize()?;
        let path = parent.join(name);
        if path.symlink_metadata().is_ok() {
            return Err(Error::Conflict);
        }
        Ok(PatchExport {
            patch: self.clone(),
            path,
            parent: File::open(parent)?,
        })
    }
}

pub struct PatchExport {
    patch: ReviewedPatch,
    path: PathBuf,
    parent: File,
}

impl PatchExport {
    pub fn destination(&self) -> &Path {
        &self.path
    }

    pub fn patch(&self) -> &ReviewedPatch {
        &self.patch
    }

    pub fn confirm(self) -> Result<PathBuf> {
        let parent = self.path.parent().ok_or(Error::State)?;
        let destination = self.path.file_name().ok_or(Error::State)?;
        let original = self.parent.metadata()?;
        let current = parent.symlink_metadata()?;
        if !current.is_dir() || (original.dev(), original.ino()) != (current.dev(), current.ino()) {
            return Err(Error::Conflict);
        }
        let scratch = format!(".peregrine-{}.tmp", uuid::Uuid::new_v4());
        let mut output = File::from(
            sys::openat(
                &self.parent,
                scratch.as_str(),
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )
            .map_err(std::io::Error::from)?,
        );
        let result = (|| -> Result<()> {
            output.write_all(self.patch.patch.as_bytes())?;
            output.sync_all()?;
            sys::renameat_with(
                &self.parent,
                scratch.as_str(),
                &self.parent,
                destination,
                RenameFlags::NOREPLACE,
            )
            .map_err(std::io::Error::from)?;
            let published = File::from(
                sys::openat(
                    &self.parent,
                    destination,
                    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(std::io::Error::from)?,
            );
            let (written, read) = (output.metadata()?, published.metadata()?);
            if (written.dev(), written.ino()) != (read.dev(), read.ino()) {
                return Err(Error::Conflict);
            }
            let mut bytes = Vec::new();
            published
                .take(self.patch.patch.len() as u64 + 1)
                .read_to_end(&mut bytes)?;
            if bytes != self.patch.patch.as_bytes() {
                return Err(Error::Conflict);
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = sys::unlinkat(&self.parent, scratch.as_str(), AtFlags::empty());
        }
        result?;
        Ok(self.path)
    }
}

fn valid_revision(revision: &str) -> bool {
    matches!(revision.len(), 40 | 64) && revision.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_command(command: &str) -> bool {
    !command.is_empty() && command.len() <= 256 && !command.chars().any(char::is_control)
}

fn valid_changed(paths: &[String]) -> bool {
    !paths.is_empty()
        && paths.len() <= MAX_CHANGED
        && paths.iter().all(|path| patch_path(path))
        && paths.windows(2).all(|pair| pair[0] < pair[1])
}

fn file_hash(project: &Path, path: &str) -> Result<String> {
    let full = project.join(path);
    if !fs::symlink_metadata(&full)?.is_file() {
        return Err(Error::Conflict);
    }
    Ok(format!("{:x}", Sha256::digest(fs::read(full)?)))
}

/// Test output for display: no terminal escapes or carriage-return redraws.
fn clean_output(output: &str) -> String {
    let mut text = String::with_capacity(output.len());
    let mut chars = output.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\u{1b}' => {
                if chars.peek() == Some(&'[') {
                    chars.next();
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                } else {
                    chars.next();
                }
            }
            '\r' if chars.peek() == Some(&'\n') => {}
            '\r' => {
                let start = text.rfind('\n').map_or(0, |at| at + 1);
                text.truncate(start);
            }
            '\n' | '\t' => text.push(ch),
            ch if ch.is_control() => {}
            ch => text.push(ch),
        }
    }
    text.trim_end().to_owned()
}

fn editable_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or_default();
    path.split('/').all(|part| !part.starts_with('.'))
        && !unit_test_input(path)
        && !name.ends_with("-lock.json")
        && !name.ends_with(".lock.json")
        && name
            .rsplit_once('.')
            .is_some_and(|(_, ext)| SOURCE_EXTENSIONS.contains(&ext))
}

fn patch_path(path: &str) -> bool {
    valid_path(path) && path.split('/').all(|part| part != ".git")
}

fn unit_test_input(path: &str) -> bool {
    let mut parts = path.split('/');
    let name = parts.next_back().unwrap_or_default();
    let stem = name.split('.').next().unwrap_or_default();
    name.starts_with("test")
        || stem.ends_with("_test")
        || stem.ends_with("_spec")
        || name.contains(".test.")
        || name.contains(".spec.")
        || parts.any(|part| {
            matches!(
                part.to_ascii_lowercase().as_str(),
                "test" | "tests" | "__tests__" | "spec" | "testdata"
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    const PAGINATION: &str = "def page(items, offset, size):\n    end = min(offset + size, len(items) - 1)\n    return items[offset:end]\n";
    const NORMALIZE: &str = "def normalize(name):\n    return name.lower()\n";
    const TESTS: &str = "import unittest\nfrom normalize import normalize\nfrom pagination import page\nclass T(unittest.TestCase):\n    def test_page(self):\n        self.assertEqual(page([1, 2, 3], 1, 3), [2, 3])\n    def test_name(self):\n        self.assertEqual(normalize(' A '), 'a')\n";

    fn run_git(root: &Path, project: &Path, args: &[&str]) -> String {
        let output = Command::new("/usr/bin/git")
            .current_dir(project)
            .env_clear()
            .env("HOME", root)
            .env("PATH", "/usr/bin:/bin")
            .args([
                "-c",
                "user.name=Peregrine QA",
                "-c",
                "user.email=qa@example.invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    /// A committed project in a temp dir; returns the dir, the project and HEAD.
    fn repository(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf, String) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let project = root.join("project");
        for (name, text) in files {
            let path = project.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        run_git(&root, &project, &["init", "--template="]);
        run_git(&root, &project, &["add", "."]);
        run_git(&root, &project, &["commit", "-m", "fixture"]);
        let head = run_git(&root, &project, &["rev-parse", "HEAD"])
            .trim()
            .to_owned();
        (temp, project, head)
    }

    fn python() -> (tempfile::TempDir, PathBuf, String) {
        repository(&[
            ("normalize.py", NORMALIZE),
            ("pagination.py", PAGINATION),
            ("test_all.py", TESTS),
        ])
    }

    fn system_path() -> &'static OsStr {
        OsStr::new("/usr/bin:/bin")
    }

    fn part(name: &str, text: String) -> MemberEdit {
        MemberEdit(BTreeMap::from([(name.to_owned(), text.into_bytes())]))
    }

    #[test]
    fn plans_keep_at_most_two_distinct_source_files() {
        let editable = vec!["normalize.py".to_owned(), "pagination.py".to_owned()];
        let reply = "```json\n{\"members\":[{\"path\":\"./pagination.py\",\"task\":\"修复分页。\"},{\"path\":\"normalize.py\",\"task\":\"忽略空格。\"}]}\n```";
        let plan = parse_plan(reply, &editable).unwrap();
        assert_eq!(plan[0].files, ["pagination.py"]);
        assert_eq!(plan[1].task, "忽略空格。");
        for bad in [
            "{\"members\":[]}",
            "{\"members\":[{\"path\":\"test_all.py\",\"task\":\"x\"}]}",
            "{\"members\":[{\"path\":\"pagination.py\",\"task\":\"a\"},{\"path\":\"pagination.py\",\"task\":\"b\"}]}",
            "{\"members\":[{\"path\":\"pagination.py\",\"task\":\" \"}]}",
            "{\"members\":[{\"path\":\"a.py\",\"task\":\"a\"},{\"path\":\"b.py\",\"task\":\"b\"},{\"path\":\"c.py\",\"task\":\"c\"}]}",
            "no json",
        ] {
            assert_eq!(parse_plan(bad, &editable), None, "{bad}");
        }
    }

    #[test]
    fn editable_files_skip_tests_hidden_files_and_lockfiles() {
        for path in [
            "src/lib.rs",
            "web/src/App.tsx",
            "pagination.py",
            "Cargo.toml",
            "README.md",
        ] {
            assert!(editable_path(path), "{path}");
        }
        for path in [
            "test_all.py",
            "tests/api.rs",
            "src/a.test.ts",
            "pkg/db_test.go",
            "web/__tests__/x.js",
            ".github/workflows/ci.yml",
            "package-lock.json",
            "Cargo.lock",
            "logo.png",
        ] {
            assert!(!editable_path(path), "{path}");
        }
    }

    #[test]
    fn inspect_needs_a_repository_root_with_tests() {
        let (_temp, project, head) = python();
        assert_eq!(inspect(&project, system_path()).unwrap(), head);
        let nested = project.join("sub");
        fs::create_dir(&nested).unwrap();
        assert!(matches!(
            inspect(&nested, system_path()),
            Err(Error::Invalid("isolated project root"))
        ));
        let (_temp, bare, _) = repository(&[("pagination.py", PAGINATION)]);
        assert!(matches!(
            inspect(&bare, system_path()),
            Err(Error::Invalid("isolated test command"))
        ));
    }

    #[test]
    fn member_edits_combine_on_a_clean_copy_before_tests() {
        let (_temp, project, head) = python();
        fs::write(project.join("normalize.py"), "# uncommitted sentinel\n").unwrap();
        fs::write(project.join("scratch.py"), "# untracked sentinel\n").unwrap();
        let base = Baseline::capture(&project, &head, system_path()).unwrap();
        assert_eq!(base.editable(), ["normalize.py", "pagination.py"]);
        assert_eq!(
            base.test_command(&["pagination.py".into()])
                .unwrap()
                .display(),
            "python3 -m unittest"
        );
        let paging = || {
            part(
                "pagination.py",
                PAGINATION.replace("len(items) - 1", "len(items)"),
            )
        };
        let naming = || {
            part(
                "normalize.py",
                NORMALIZE.replace("name.lower()", "name.strip().lower()"),
            )
        };
        let patch = base
            .verify(&[paging(), naming()])
            .and_then(Verdict::passed)
            .unwrap();
        assert_eq!(patch.revision(), head);
        assert_eq!(patch.changed_paths(), ["normalize.py", "pagination.py"]);
        assert!(patch.diff().contains("name.strip().lower()"));
        assert!(!patch.diff().contains("sentinel"));
        assert_eq!(
            fs::read_to_string(project.join("normalize.py")).unwrap(),
            "# uncommitted sentinel\n"
        );
        let Verdict::Failed(failed) = base.verify(&[paging()]).unwrap() else {
            panic!("the name test must fail");
        };
        assert_eq!(failed.command(), "python3 -m unittest");
        assert_eq!(failed.changed_paths(), ["pagination.py"]);
        assert!(failed.diff().contains("len(items))"));
        assert!(failed.output().contains("test_name"), "{}", failed.output());
        assert!(failed.output().contains("FAILED"), "{}", failed.output());
        assert!(!failed.timed_out());
        let other = part(
            "pagination.py",
            PAGINATION.replace("len(items) - 1", "len(items) + 0"),
        );
        assert!(matches!(
            base.verify(&[paging(), other]),
            Err(Error::Conflict)
        ));
        assert!(matches!(
            base.verify(&[MemberEdit(BTreeMap::new())]),
            Err(Error::Invalid("empty isolated patch"))
        ));
        assert!(matches!(
            base.verify(&[part("pagination.py", PAGINATION.to_owned())]),
            Err(Error::Invalid("empty isolated patch"))
        ));
        let restored = ReviewedPatch::restore(
            patch.revision().to_owned(),
            patch.command().to_owned(),
            patch.diff().to_owned(),
            patch.fingerprint().to_owned(),
            patch.changed_paths().to_vec(),
        )
        .unwrap();
        assert_eq!(restored.fingerprint(), patch.fingerprint());
        assert_eq!(restored.command(), "python3 -m unittest");
    }

    #[test]
    fn applies_to_a_clean_working_tree_and_undoes_only_untouched_files() {
        let (temp, project, head) = python();
        let root = temp.path().canonicalize().unwrap();
        let base = Baseline::capture(&project, &head, system_path()).unwrap();
        let fixed = PAGINATION.replace("len(items) - 1", "len(items)");
        let named = NORMALIZE.replace("name.lower()", "name.strip().lower()");
        let patch = base
            .verify(&[
                part("pagination.py", fixed.clone()),
                part("normalize.py", named.clone()),
            ])
            .and_then(Verdict::passed)
            .unwrap();
        let index = run_git(&root, &project, &["ls-files", "--stage"]);

        fs::write(project.join("normalize.py"), "# local edit\n").unwrap();
        assert_eq!(patch.apply_conflicts(&project).unwrap(), ["normalize.py"]);
        assert!(matches!(patch.apply(&project), Err(Error::Conflict)));
        assert_eq!(
            fs::read_to_string(project.join("pagination.py")).unwrap(),
            PAGINATION
        );
        fs::write(project.join("normalize.py"), NORMALIZE).unwrap();
        fs::write(project.join("scratch.txt"), "untracked\n").unwrap();
        assert!(patch.apply_conflicts(&project).unwrap().is_empty());

        let applied = patch.apply(&project).unwrap();
        assert_eq!(
            fs::read_to_string(project.join("pagination.py")).unwrap(),
            fixed
        );
        assert_eq!(
            fs::read_to_string(project.join("normalize.py")).unwrap(),
            named
        );
        assert_eq!(run_git(&root, &project, &["ls-files", "--stage"]), index);
        assert_eq!(
            run_git(&root, &project, &["rev-parse", "HEAD"]).trim(),
            head
        );
        let restored = Applied::restore(applied.hashes().to_vec()).unwrap();
        assert_eq!(restored, applied);

        fs::write(project.join("normalize.py"), format!("{named}# more\n")).unwrap();
        assert!(matches!(
            patch.unapply(&project, &applied),
            Err(Error::Conflict)
        ));
        assert_eq!(
            fs::read_to_string(project.join("pagination.py")).unwrap(),
            fixed
        );
        fs::write(project.join("normalize.py"), &named).unwrap();
        patch.unapply(&project, &applied).unwrap();
        assert_eq!(
            fs::read_to_string(project.join("pagination.py")).unwrap(),
            PAGINATION
        );
        assert_eq!(
            fs::read_to_string(project.join("normalize.py")).unwrap(),
            NORMALIZE
        );
        assert_eq!(
            fs::read_to_string(project.join("scratch.txt")).unwrap(),
            "untracked\n"
        );
    }

    #[test]
    fn test_output_drops_terminal_control_sequences() {
        assert_eq!(
            clean_output(
                "\u{1b}[1m\u{1b}[32mok\u{1b}[0m\r\nCompiling 1/3\rCompiling 3/3\nbell\u{7}\n\n"
            ),
            "ok\nCompiling 3/3\nbell"
        );
    }

    #[test]
    fn cargo_projects_test_the_crate_that_changed() {
        let Some(path) = std::env::var_os("PATH") else {
            return;
        };
        if runner::find(&path, "cargo").is_none() {
            eprintln!("cargo is not on PATH; skipped");
            return;
        }
        let (_temp, project, head) = repository(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"core\"]\nresolver = \"2\"\n",
            ),
            (
                "core/Cargo.toml",
                "[package]\nname = \"qa-core\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            (
                "core/src/lib.rs",
                "pub fn last(items: &[u8]) -> Option<u8> {\n    items.first().copied()\n}\n\n#[test]\nfn last_item() {\n    assert_eq!(last(&[1, 2, 3]), Some(3));\n}\n",
            ),
        ]);
        let base = Baseline::capture(&project, &head, &path).unwrap();
        assert_eq!(
            base.test_command(&["core/src/lib.rs".into()])
                .unwrap()
                .display(),
            "cargo test -p qa-core"
        );
        let source = fs::read_to_string(project.join("core/src/lib.rs")).unwrap();
        let Verdict::Failed(failed) = base
            .verify(&[part(
                "core/src/lib.rs",
                source.replace("first()", "first().or(None)"),
            )])
            .unwrap()
        else {
            panic!("the cargo test must fail");
        };
        assert!(failed.output().contains("last_item"), "{}", failed.output());
        assert!(!failed.output().contains('\u{1b}'));
        let patch = base
            .verify(&[part("core/src/lib.rs", source.replace("first()", "last()"))])
            .and_then(Verdict::passed)
            .unwrap();
        assert_eq!(patch.changed_paths(), ["core/src/lib.rs"]);
        assert!(!project.join("target").exists());
        assert!(!project.join("Cargo.lock").exists());
    }

    fn real_member() -> PiMember {
        let config = std::env::var_os("PEREGRINE_ISOLATED_PI_CONFIG").unwrap();
        let pi = std::env::var_os("PEREGRINE_PI_BIN").unwrap();
        PiMember::configured(Path::new(&pi), Path::new(&config)).unwrap()
    }

    #[test]
    #[ignore = "requires PEREGRINE_PARALLEL_QA and a configured real Pi loopback provider"]
    fn real_pi_plans_and_edits_two_files_at_once() {
        let project = PathBuf::from(std::env::var_os("PEREGRINE_PARALLEL_QA").unwrap());
        let path = std::env::var_os("PATH").unwrap();
        let revision = inspect(&project, &path).unwrap();
        let base = Baseline::capture(&project, &revision, &path).unwrap();
        let task = std::env::var("PEREGRINE_PARALLEL_TASK")
            .unwrap_or_else(|_| "修复分页末尾少一条记录，并让名称匹配忽略首尾空格。".to_owned());
        let plan = base.plan(&real_member(), &task).unwrap();
        eprintln!("plan: {plan:?}");
        let started = Instant::now();
        let edits: Vec<_> = std::thread::scope(|scope| {
            let workers: Vec<_> = plan
                .iter()
                .map(|part| {
                    let base = &base;
                    scope.spawn(move || {
                        let result = base.edit(
                            &real_member(),
                            &part.task,
                            &part.files,
                            &AtomicBool::new(false),
                        );
                        (result, started.elapsed())
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .collect()
        });
        for (result, elapsed) in &edits {
            eprintln!(
                "member finished after {elapsed:?}: {:?}",
                result.as_ref().err()
            );
        }
        let parts: Vec<_> = edits
            .into_iter()
            .map(|(result, _)| result.unwrap())
            .collect();
        let command = base
            .test_command(
                &parts
                    .iter()
                    .flat_map(|MemberEdit(files)| files.keys().cloned())
                    .collect::<Vec<_>>(),
            )
            .unwrap();
        eprintln!("test command: {}", command.display());
        let patch = match base.verify(&parts).unwrap() {
            Verdict::Passed(patch) => patch,
            Verdict::Failed(failed) => panic!("tests failed:\n{}", failed.output()),
        };
        eprintln!(
            "changed {:?} in {:?}\n{}",
            patch.changed_paths(),
            started.elapsed(),
            patch.diff()
        );
    }

    #[test]
    #[ignore = "requires a configured real Pi loopback provider"]
    fn real_pi_isolates_edits_tests_and_exports() {
        let (temp, project, revision) = repository(&[
            ("pagination.py", PAGINATION),
            (
                "test_pagination.py",
                "import unittest\nfrom pagination import page\nclass TestPage(unittest.TestCase):\n    def test_last_page(self):\n        self.assertEqual(page([1, 2, 3], 1, 3), [2, 3])\n",
            ),
        ]);
        let root = temp.path().canonicalize().unwrap();
        let source = project.join("pagination.py");
        fs::write(&source, "# Staged private sentinel\n").unwrap();
        run_git(&root, &project, &["add", "pagination.py"]);
        fs::write(&source, "# Unstaged private sentinel\n").unwrap();
        fs::write(project.join(".project-local"), "Untracked private sentinel").unwrap();
        let index = fs::read(project.join(".git/index")).unwrap();

        let base = Baseline::capture(&project, &revision, system_path()).unwrap();
        let edit = base
            .edit(
                &real_member(),
                "Fix the off-by-one in pagination.py where a final page omits the last item. Use the edit tool on pagination.py and preserve the other behavior.",
                &["pagination.py".into()],
                &AtomicBool::new(false),
            )
            .unwrap();
        let verified = base.verify(&[edit]).and_then(Verdict::passed).unwrap();
        assert_eq!(verified.revision(), revision);
        assert_eq!(verified.fingerprint().len(), 64);
        assert!(verified.diff().contains("a/pagination.py"));
        assert!(!verified.diff().contains("sentinel"));
        assert!(!verified.diff().contains("test_pagination.py"));
        assert_eq!(fs::read(&source).unwrap(), b"# Unstaged private sentinel\n");
        assert_eq!(fs::read(project.join(".git/index")).unwrap(), index);
        assert_eq!(
            run_git(&root, &project, &["rev-parse", "HEAD"]).trim(),
            revision
        );

        let target = root.join("reviewed.patch");
        let cancelled = verified.prepare_export(&target).unwrap();
        assert_eq!(cancelled.patch().fingerprint(), verified.fingerprint());
        assert_eq!(cancelled.destination(), target);
        drop(cancelled);
        assert!(!target.exists());
        let confirmation = verified.prepare_export(&target).unwrap();
        assert_eq!(confirmation.confirm().unwrap(), target);
        assert_eq!(fs::read(&target).unwrap(), verified.diff().as_bytes());
        assert!(verified.prepare_export(&target).is_err());
    }
}
