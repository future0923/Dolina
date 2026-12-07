use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use crate::{Config, Offer, Package, Progress, Result, io_result};

const HELPER: &str = "--peregrine-install-update";
const HEALTH: &str = "--peregrine-update-health";
#[cfg(not(target_os = "macos"))]
const STANDALONE: &str = "peregrine-standalone";
const PREFIX: &str = ".peregrine-update-";
const ACK_TIMEOUT: Duration = Duration::from_secs(8);
const EXIT_TIMEOUT: Duration = Duration::from_secs(35);
const HEALTH_TIMEOUT: Duration = Duration::from_secs(35);

pub struct Prepared {
    temp: tempfile::TempDir,
    receipt: Receipt,
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    target: PathBuf,
    exe_relative: PathBuf,
    restore_args: Vec<OsString>,
    outcome: PathBuf,
    version: String,
    predecessor: u32,
}

impl Receipt {
    fn executable(&self) -> PathBuf {
        if self.exe_relative.as_os_str().is_empty() {
            self.target.clone()
        } else {
            self.target.join(&self.exe_relative)
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct Outcome {
    pub installed: bool,
    pub version: String,
    pub message: String,
}

pub fn take_outcome(cache: &Path) -> Option<Outcome> {
    let file = cache.join("result.json");
    let bytes = fs::read(&file).ok()?;
    let outcome = serde_json::from_slice(&bytes).ok()?;
    let _ = fs::remove_file(file);
    Some(outcome)
}

fn executable_name() -> &'static str {
    if cfg!(windows) {
        "peregrine.exe"
    } else {
        "peregrine"
    }
}

fn installation(exe: &Path) -> Result<(PathBuf, PathBuf)> {
    if exe.file_name().and_then(|s| s.to_str()) != Some(executable_name()) {
        return Err("不能确定当前安装位置；请使用正式发行包".into());
    }
    let _parent = exe.parent().ok_or("不能确定当前安装位置")?;
    #[cfg(target_os = "macos")]
    {
        let bundle = _parent
            .parent()
            .and_then(Path::parent)
            .ok_or("请将 Peregrine.app 安装到可写目录")?;
        let relative = PathBuf::from("Contents/MacOS/peregrine");
        if bundle.extension().and_then(|s| s.to_str()) != Some("app")
            || bundle.join(&relative) != exe
        {
            return Err("请将 Peregrine.app 安装到可写目录".into());
        }
        if property(bundle, "CFBundleIdentifier")? != "com.peregrine.desktop" {
            return Err("应用标识不匹配".into());
        }
        Ok((bundle.into(), relative))
    }
    #[cfg(not(target_os = "macos"))]
    {
        if !_parent.join(STANDALONE).is_file() {
            return Err("此安装由原安装渠道管理，请通过该渠道更新".into());
        }
        Ok((exe.into(), PathBuf::new()))
    }
}

pub fn installed_version() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let executable = std::env::current_exe().ok()?;
        let (bundle, _) = installation(&executable).ok()?;
        property(&bundle, "CFBundleShortVersionString").ok()
    }
    #[cfg(not(target_os = "macos"))]
    None
}

pub fn available() -> Result<()> {
    let exe = io_result(std::env::current_exe())?;
    installation(&exe).map(|_| ())
}

pub fn prepare_with_progress(
    config: &Config,
    offer: &Offer,
    package: &Package,
    cache: &Path,
    progress: &impl Fn(Progress),
) -> Result<Prepared> {
    let current = io_result(std::env::current_exe())?;
    let (target, exe_relative) = installation(&current)?;
    let parent = target.parent().ok_or("不能确定安装目录")?;
    let temp = tempfile::Builder::new()
        .prefix(PREFIX)
        .tempdir_in(parent)
        .map_err(|_| "安装目录不可写；请把独立版放到你有写权限的目录".to_owned())?;
    let staged = temp.path().join("payload");
    stage(
        &target,
        package.path(),
        &staged,
        &offer.version.to_string(),
        config.fixture_mode(),
        progress,
    )?;
    let outcome = cache.join("result.json");
    let restore_args = arguments().1;
    let receipt = Receipt {
        target,
        exe_relative,
        restore_args,
        outcome,
        version: offer.version.to_string(),
        predecessor: std::process::id(),
    };
    Ok(Prepared { temp, receipt })
}

#[cfg(target_os = "macos")]
fn property(bundle: &Path, key: &str) -> Result<String> {
    let output = io_result(
        Command::new("/usr/bin/plutil")
            .args(["-extract", key, "raw", "-o", "-"])
            .arg(bundle.join("Contents/Info.plist"))
            .output(),
    )?;
    if !output.status.success() {
        return Err(format!("安装包缺少 {key}"));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(target_os = "macos")]
fn stage(
    old: &Path,
    archive: &Path,
    staged: &Path,
    version: &str,
    fixture: bool,
    progress: &impl Fn(Progress),
) -> Result<()> {
    // Archive bytes have already been authenticated, before any extraction.
    progress(Progress::Unpacking);
    let unpack = staged.with_file_name("unpack");
    let status = io_result(
        Command::new("/usr/bin/ditto")
            .args(["-x", "-k"])
            .arg(archive)
            .arg(&unpack)
            .status(),
    )?;
    if !status.success() {
        return Err("无法解压已验证的应用包".into());
    }
    progress(Progress::CheckingApplication);
    let app = unpack.join("Peregrine.app");
    if !app.symlink_metadata().is_ok_and(|m| m.is_dir())
        || !app
            .join("Contents/MacOS/peregrine")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
        || property(&app, "CFBundleIdentifier")? != "com.peregrine.desktop"
        || property(&app, "CFBundleShortVersionString")? != version
    {
        return Err("安装包应用标识或版本不匹配".into());
    }
    let signature = io_result(
        Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(&app)
            .output(),
    )?;
    if !signature.status.success() {
        return Err("macOS 应用签名无效".into());
    }
    if !fixture {
        let team = |bundle: &Path| -> Result<String> {
            let info = io_result(
                Command::new("/usr/bin/codesign")
                    .args(["-d", "--verbose=4"])
                    .arg(bundle)
                    .output(),
            )?;
            String::from_utf8_lossy(&info.stderr)
                .lines()
                .find_map(|line| line.strip_prefix("TeamIdentifier="))
                .filter(|id| {
                    id.len() == 10
                        && id
                            .bytes()
                            .all(|x| x.is_ascii_uppercase() || x.is_ascii_digit())
                })
                .map(str::to_owned)
                .ok_or_else(|| "应用未使用 Developer ID 签名".to_owned())
        };
        let old_team = team(old)?;
        if team(&app)? != old_team {
            return Err("更新包与现有应用的 Apple 开发者不符".into());
        }
        // codesign treats an unprefixed -R argument as a requirement file.
        let requirement = format!(
            "=anchor apple generic and identifier \"com.peregrine.desktop\" and certificate leaf[subject.OU] = \"{old_team}\" and certificate leaf[field.1.2.840.113635.100.6.1.13] exists"
        );
        let check = io_result(
            Command::new("/usr/bin/codesign")
                .args(["--verify", "-R", &requirement])
                .arg(&app)
                .output(),
        )?;
        if !check.status.success() {
            return Err("更新包不符合 Developer ID 签名要求".into());
        }
    }
    io_result(fs::rename(app, staged))
}

#[cfg(not(target_os = "macos"))]
fn stage(
    _old: &Path,
    archive: &Path,
    staged: &Path,
    _version: &str,
    _fixture: bool,
    progress: &impl Fn(Progress),
) -> Result<()> {
    progress(Progress::CheckingApplication);
    use std::io::Read as _;
    let mut file = io_result(fs::File::open(archive))?;
    let mut magic = [0; 4];
    io_result(file.read_exact(&mut magic))?;
    if !(cfg!(windows) && magic[..2] == *b"MZ" || cfg!(target_os = "linux") && magic == *b"\x7fELF")
    {
        return Err("更新包不是当前系统的程序文件".into());
    }
    io_result(fs::copy(archive, staged))?;
    make_executable(staged)?;
    io_result(
        fs::OpenOptions::new()
            .write(true)
            .open(staged)
            .and_then(|file| file.sync_all()),
    )
}

fn make_executable(_file: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        io_result(fs::set_permissions(
            _file,
            fs::Permissions::from_mode(0o700),
        ))?;
    }
    Ok(())
}

impl Prepared {
    /// Starts a detached, headless copy of the running binary; the app must
    /// only quit after this method confirms that the helper is waiting.
    pub fn launch(self) -> Result<()> {
        let dir = self.temp.path();
        io_result(write_json(&dir.join("receipt.json"), &self.receipt))?;
        let exe = self.receipt.executable();
        let runner = dir.join(if cfg!(windows) {
            "installer.exe"
        } else {
            "installer"
        });
        io_result(fs::copy(exe, &runner))?;
        make_executable(&runner)?;
        let log = io_result(fs::File::create(dir.join("installer.log")))?;
        let mut command = Command::new(&runner);
        command
            .arg(HELPER)
            .arg(dir)
            .stdin(Stdio::null())
            .stdout(io_result(log.try_clone())?)
            .stderr(log);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        let mut child = io_result(command.spawn())?;
        let start = Instant::now();
        while start.elapsed() < ACK_TIMEOUT {
            if dir.join("waiting").is_file() {
                let _ = self.temp.keep();
                return Ok(());
            }
            if io_result(child.try_wait())?.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        let _ = child.kill();
        let _ = child.wait();
        Err("更新助手未就绪，已保留当前版本".into())
    }
}

fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(
        path.parent()
            .ok_or_else(|| io::Error::other("missing parent"))?,
    )?;
    serde_json::to_writer(&mut temp, value)?;
    temp.flush()?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

fn receipt_in(dir: &Path) -> Result<Receipt> {
    let current = io_result(std::env::current_exe())?;
    if current.parent() != Some(dir)
        || !dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(PREFIX))
    {
        return Err("无效更新任务".into());
    }
    let receipt: Receipt = serde_json::from_slice(&io_result(fs::read(dir.join("receipt.json")))?)
        .map_err(|e| e.to_string())?;
    let (target, relative) = installation(&receipt.executable())?;
    if target != receipt.target
        || relative != receipt.exe_relative
        || dir.parent() != target.parent()
        || receipt.predecessor <= 1
    {
        return Err("无效安装路径".into());
    }
    Ok(receipt)
}

/// Run before GPUI is initialized. No window is opened in the helper process.
pub fn helper() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(HELPER.as_ref()) {
        return None;
    }
    let result = args
        .next()
        .ok_or_else(|| "安装路径缺失".into())
        .and_then(|d| install(Path::new(&d)));
    Some(match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{error}");
            1
        }
    })
}

fn install(dir: &Path) -> Result<()> {
    let receipt = receipt_in(dir)?;
    let predecessor = predecessor(receipt.predecessor)?;
    io_result(fs::write(dir.join("waiting"), b"1"))?;
    wait_for_exit(predecessor)?;
    let staged = dir.join("payload");
    let old = dir.join("previous");
    let health = dir.join("healthy");
    let exe = receipt.executable();
    let result = replace(&receipt.target, &staged, &old);
    if let Err(error) = &result {
        save_outcome(&receipt, false, error);
        if exe.is_file() {
            let _ = launch(&exe, &receipt.restore_args, None);
        }
        return result;
    }

    let result = launch(&exe, &receipt.restore_args, Some(&health))
        .and_then(|mut new| await_health(&mut new, &health));
    match result {
        Ok(()) => {
            save_outcome(&receipt, true, "已更新到新版");
            if let Some(cache) = receipt.outcome.parent() {
                let _ = fs::remove_file(cache.join("resume.json"));
            }
            let _ = remove_payload(&old);
            let _ = remove_payload(&staged);
            finish(dir);
            Ok(())
        }
        Err(error) => {
            let rollback = rollback(&receipt.target, &old, &staged);
            let message = match &rollback {
                Ok(()) => format!("新版没有正常打开，已恢复旧版：{error}"),
                Err(rollback_error) => format!(
                    "恢复旧版失败：{rollback_error}。旧包保留在 {}",
                    old.display()
                ),
            };
            save_outcome(&receipt, false, &message);
            if rollback.is_ok() {
                let _ = launch(&exe, &receipt.restore_args, None);
                let _ = remove_payload(&staged);
                finish(dir);
            }
            Err(message)
        }
    }
}

fn save_outcome(receipt: &Receipt, installed: bool, message: &str) {
    let outcome = Outcome {
        installed,
        version: receipt.version.clone(),
        message: message.into(),
    };
    if let Err(e) = write_json(&receipt.outcome, &outcome) {
        eprintln!("could not persist update result: {e}");
    }
    if let Some(dir) = receipt.outcome.parent() {
        let failed = dir.join("failed.json");
        if installed {
            let _ = fs::remove_file(failed);
        } else if let Err(e) = write_json(&failed, &outcome) {
            eprintln!("could not persist failed update: {e}");
        }
    }
}

fn finish(dir: &Path) {
    #[cfg(unix)]
    {
        let _ = fs::remove_dir_all(dir);
    } // An executing Unix helper may unlink itself.
    #[cfg(windows)]
    {
        // Delete our running helper after the process exits, at the next reboot.
        use std::os::windows::ffi::OsStrExt as _;
        use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW};
        if let Ok(exe) = std::env::current_exe() {
            let wide: Vec<_> = exe.as_os_str().encode_wide().chain([0]).collect();
            // Non-admin installs may not be able to schedule this; leaving the
            // private runner is safer than spawning a command interpreter.
            unsafe { MoveFileExW(wide.as_ptr(), std::ptr::null(), MOVEFILE_DELAY_UNTIL_REBOOT) };
        }
        for name in ["waiting", "receipt.json", "healthy"] {
            let _ = fs::remove_file(dir.join(name));
        }
    }
}

fn launch(exe: &Path, args: &[OsString], health: Option<&Path>) -> Result<Child> {
    let mut cmd = Command::new(exe);
    if let Some(health) = health {
        cmd.arg(HEALTH).arg(health);
    }
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    io_result(cmd.spawn()).map_err(|e| format!("无法启动应用：{e}"))
}

fn await_health(child: &mut Child, marker: &Path) -> Result<()> {
    let begin = Instant::now();
    while begin.elapsed() < HEALTH_TIMEOUT {
        if io_result(child.try_wait())?.is_some() {
            return Err("新版启动后退出".into());
        }
        if marker.is_file() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(80));
    }
    let _ = child.kill();
    let _ = child.wait();
    Err("新版启动超时".into())
}

pub struct Health(PathBuf);
impl Health {
    pub fn ready(self) {
        let _ = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.0);
    }
}

pub fn arguments() -> (Option<Health>, Vec<OsString>) {
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.first().is_none_or(|arg| arg != HEALTH) {
        return (None, args);
    }
    args.remove(0);
    let health = if args.is_empty() {
        None
    } else {
        let path = PathBuf::from(args.remove(0));
        path.parent()
            .filter(|dir| {
                dir.file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| n.starts_with(PREFIX))
            })
            .filter(|dir| dir.join("receipt.json").is_file())
            .filter(|_| path.file_name().is_some_and(|s| s == "healthy"))
            .map(|_| Health(path.clone()))
    };
    (health, args)
}

fn remove_payload(path: &Path) -> io::Result<()> {
    if path.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

#[cfg(target_os = "macos")]
fn exchange(a: &Path, b: &Path) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt as _};
    let a = CString::new(a.as_os_str().as_bytes())?;
    let b = CString::new(b.as_os_str().as_bytes())?;
    // SAFETY: both paths are valid nul-terminated strings.
    if unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_SWAP) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn replace(target: &Path, staged: &Path, old: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        // Never move the app out of place on a volume that cannot atomically swap.
        io_result(exchange(target, staged)).map_err(|e| format!("无法原子替换应用：{e}"))?;
        if let Err(e) = fs::rename(staged, old) {
            return match exchange(target, staged) {
                Ok(()) => Err(format!("无法保留旧版本：{e}")),
                Err(rollback) => Err(format!("无法保留旧版本：{e}；恢复失败：{rollback}")),
            };
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        io_result(fs::hard_link(target, old))?;
        io_result(fs::rename(staged, target))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        io_result(fs::rename(target, old))?;
        if let Err(error) = fs::rename(staged, target) {
            let restore = fs::rename(old, target);
            return Err(match restore {
                Ok(()) => format!("无法替换程序：{error}"),
                Err(e) => format!("无法替换程序：{error}；恢复失败：{e}"),
            });
        }
        Ok(())
    }
}

fn rollback(target: &Path, old: &Path, _staged: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        io_result(exchange(target, old))
    }
    #[cfg(target_os = "linux")]
    {
        io_result(fs::rename(old, target))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        io_result(fs::rename(target, _staged))?;
        io_result(fs::rename(old, target))
    }
}

#[cfg(unix)]
type Predecessor = libc::pid_t;
#[cfg(unix)]
fn predecessor(pid: u32) -> Result<Predecessor> {
    Ok(pid as libc::pid_t)
}
#[cfg(unix)]
fn wait_for_exit(pid: Predecessor) -> Result<()> {
    let start = Instant::now();
    while start.elapsed() < EXIT_TIMEOUT {
        // Signal zero checks identity without touching the process.
        if unsafe { libc::kill(pid, 0) } != 0
            && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(80));
    }
    Err("旧进程未退出，没有更改安装文件".into())
}

#[cfg(windows)]
type Predecessor = windows_sys::Win32::Foundation::HANDLE;
#[cfg(windows)]
fn predecessor(pid: u32) -> Result<Predecessor> {
    use windows_sys::Win32::System::Threading::OpenProcess;
    let handle = unsafe { OpenProcess(0x00100000, 0, pid) }; // SYNCHRONIZE
    if handle.is_null() {
        return Err(format!("不能等待旧进程：{}", io::Error::last_os_error()));
    }
    Ok(handle)
}
#[cfg(windows)]
fn wait_for_exit(handle: Predecessor) -> Result<()> {
    use windows_sys::Win32::{Foundation::CloseHandle, System::Threading::WaitForSingleObject};
    let result = unsafe { WaitForSingleObject(handle, EXIT_TIMEOUT.as_millis() as u32) };
    unsafe { CloseHandle(handle) };
    if result == 0 {
        Ok(())
    } else {
        Err("旧进程未退出，没有更改安装文件".into())
    }
}
