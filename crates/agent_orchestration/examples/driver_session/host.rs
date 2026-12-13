//! Launch a fixed four-call gateway in a separate process. Only that
//! process has a path to the real profile, and only in explicit live mode.
use super::{demo, pi};
use serde::Deserialize;
use serde_json::json;
use std::{
    env, fs,
    io::{BufRead, BufReader},
    path::Path,
    process::{Command, Stdio},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Endpoint {
    port: u16,
    token: String,
}

fn configure(home: &Path, endpoint: &Endpoint, live: bool) -> pi::Result<()> {
    if endpoint.port == 0
        || endpoint.token.len() != 48
        || !endpoint.token.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("invalid local endpoint".into());
    }
    let profile = home.join(".pi/agent");
    fs::create_dir_all(&profile)?;
    fs::write(
        profile.join("settings.json"),
        br#"{"defaultProvider":"gate"}"#,
    )?;
    fs::write(
        profile.join("models.json"),
        serde_json::to_vec(&json!({
            "providers":{"gate":{"api":"openai-completions",
            "baseUrl":format!("http://127.0.0.1:{}/v1",endpoint.port),
            "apiKey":endpoint.token,"models":[{"id":pi::MODEL}]}}
        }))?,
    )?;
    fs::write(
        home.join("parent-gateway.json"),
        serde_json::to_vec(&json!({"port":endpoint.port,"token":endpoint.token}))?,
    )?;
    fs::write(
        home.join("gateway-mode"),
        if live { "live" } else { "fake" },
    )?;
    Ok(())
}

pub(super) fn start(live: bool) -> pi::Result<()> {
    let temp = tempfile::tempdir()?;
    let mut command = Command::new("/usr/bin/python3");
    command
        .args([
            "-I",
            "-B",
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/examples/driver_session/gateway.py"
            ),
            if live { "--live" } else { "--fake" },
        ])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .current_dir(temp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    if live {
        command.env("HOME", env::var_os("HOME").ok_or("missing profile home")?);
    } else {
        command.env("HOME", temp.path());
    }
    let mut child = command.spawn()?;
    let mut reader = BufReader::new(child.stdout.take().ok_or("gateway not started")?);
    let result = (|| {
        let mut hello = String::new();
        reader.read_line(&mut hello)?;
        let endpoint: Endpoint = serde_json::from_str(&hello)?;
        pi::isolated_with_setup(demo::recover, |home| configure(home, &endpoint, live))
    })();
    drop(child.stdin.take());
    let status = child.wait()?;
    let mut line = String::new();
    reader.read_line(&mut line)?;
    if !line.is_empty() {
        let proof: serde_json::Value = serde_json::from_str(&line)?;
        println!(
            "{}",
            json!({"gateway":if live{"live"}else{"fixture"},"requests":proof["requests"],
            "forwarded":proof["forwarded"],"worker_overlap_ms":proof["worker_overlap_ms"],
            "redacted":proof["redacted"],"completed":proof["completed"]})
        );
        if !status.success()
            || proof["requests"] != 4
            || proof["completed"] != json!(["select", "pi", "codex", "sum"])
            || proof["forwarded"] != if live { 4 } else { 0 }
            || proof["redacted"] != true
        {
            return Err("incomplete gateway evidence".into());
        }
    } else {
        return Err("missing gateway evidence".into());
    }
    result
}
