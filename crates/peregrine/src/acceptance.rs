//! Set up the isolated UI process even when Launch Services starts it from Finder.
use std::{env, fs, io, os::unix::process::CommandExt, process::Command};

pub(super) fn enter() -> io::Result<()> {
    let exe = env::current_exe()?;
    if exe.file_name().and_then(|n| n.to_str()) != Some("peregrine-acceptance") {
        return Ok(());
    }
    // Helper subprocesses inherit the profile. Never open the ordinary profile
    // when the dedicated bundle is relaunched by the OS.
    if env::var_os("PEREGRINE_ACCEPTANCE_PROFILE").is_some() {
        return Ok(());
    }
    let bundle_dir = exe
        .ancestors()
        .nth(4)
        .ok_or_else(|| io::Error::other("找不到验收应用目录"))?;
    let profile = bundle_dir.join("profile");
    let home = profile.join("home");
    let project = profile.join("project");
    fs::create_dir_all(&home)?;
    fs::create_dir_all(&project)?;
    let mut cmd = Command::new(exe);
    cmd.args(env::args_os().skip(1))
        .env_clear()
        .current_dir(project);
    for key in [
        "PATH",
        "TMPDIR",
        "LANG",
        "LC_ALL",
        "PEREGRINE_QA_RESIZE",
        "USER",
        "LOGNAME",
        "__CF_USER_TEXT_ENCODING",
    ] {
        if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.env("HOME", &home)
        .env("CFFIXED_USER_HOME", &home)
        .env("PEREGRINE_DATA_DIR", profile.join("data"))
        .env("PEREGRINE_NO_KEYCHAIN", "1")
        .env("PEREGRINE_ACCEPTANCE_PROFILE", &profile);
    Err(cmd.exec())
}
