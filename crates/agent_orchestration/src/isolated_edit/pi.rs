use std::{
    fs::{self, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use rustix::fs::{OFlags, fcntl_setfl};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::{Error, Result};

const CONFIG_KEY: &str = "PEREGRINE_ISOLATED_PI_KEY";
const MAX_OUTPUT: u64 = 4 * 1024 * 1024;

const PROFILE: &str = r#"
(version 1)
(deny default)
(allow process-exec (literal (param "PI")))
(allow file-read*
  (literal (param "PI")) (literal (param "RUNTIME")) (literal (param "PACKAGE"))
  (subpath (param "ASSETS")) (subpath (param "NATIVE"))
  (subpath (param "HOME")) (subpath (param "WORK"))
  (subpath "/usr/lib") (subpath "/usr/share") (subpath "/System") (subpath "/Library/Apple")
  (subpath "/private/var/db/dyld") (subpath "/private/var/db/timezone")
  (literal "/") (literal "/private") (literal "/private/tmp")
  (literal "/dev/null") (literal "/dev/urandom") (literal "/dev/random"))
(allow file-read-metadata)
(allow file-write* (subpath (param "HOME")) (literal "/dev/null"))
(allow sysctl-read)
(allow mach-lookup (global-name "com.apple.system.opendirectoryd.libinfo") (global-name "com.apple.system.notification_center"))
(allow ipc-posix-shm-read-data)
(allow network-outbound (remote tcp (param "GATEWAY")))
"#;

pub struct PiMember {
    executable: PathBuf,
    model: String,
    provider: Value,
    identifier: String,
    port: u16,
    key: Zeroizing<String>,
}

impl PiMember {
    pub fn configured(executable: &Path, config: &Path) -> Result<Self> {
        let settings = read_config(&config.join("settings.json"))?;
        let models = read_config(&config.join("models.json"))?;
        let identifier = setting(&settings["defaultProvider"])?;
        let model = setting(&settings["defaultModel"])?;
        let provider = &models["providers"][identifier];
        let url = setting(&provider["baseUrl"])?;
        let address = url
            .strip_prefix("http://127.0.0.1:")
            .or_else(|| url.strip_prefix("http://localhost:"))
            .ok_or(Error::Invalid("isolated Pi loopback gateway"))?;
        let (port, route) = address
            .split_once('/')
            .ok_or(Error::Invalid("isolated Pi gateway path"))?;
        let port: u16 = port
            .parse()
            .ok()
            .filter(|port| *port > 0)
            .ok_or(Error::Invalid("isolated Pi gateway port"))?;
        if !route
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_'))
        {
            return Err(Error::Invalid("isolated Pi gateway path"));
        }
        let api = setting(&provider["api"])?;
        if !matches!(api, "openai-completions" | "openai-responses") {
            return Err(Error::Invalid("isolated Pi gateway API"));
        }
        let configured = setting(&provider["apiKey"])?;
        let key = if let Some(reference) = configured.strip_prefix('$') {
            let name = reference
                .strip_prefix('{')
                .and_then(|name| name.strip_suffix('}'))
                .unwrap_or(reference);
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                return Err(Error::Invalid("isolated Pi credential"));
            }
            std::env::var(name).map_err(|_| Error::Invalid("isolated Pi credential"))?
        } else if configured.starts_with('!') {
            return Err(Error::Invalid("isolated Pi credential"));
        } else {
            configured.to_owned()
        };
        let entry = provider["models"]
            .as_array()
            .and_then(|entries| entries.iter().find(|entry| entry["id"] == model))
            .ok_or(Error::Invalid("isolated Pi model"))?;
        let mut selected = json!({ "id": model });
        for name in [
            "name",
            "contextWindow",
            "maxTokens",
            "input",
            "reasoning",
            "thinkingLevelMap",
        ] {
            if let Some(value) = entry.get(name) {
                selected[name] = value.clone();
            }
        }
        let mut options = json!({
            "baseUrl": format!("http://127.0.0.1:{port}/{route}"),
            "api": api,
            "apiKey": format!("${CONFIG_KEY}"),
            "models": [selected]
        });
        if let Some(compat) = provider.get("compat") {
            options["compat"] = compat.clone();
        }
        Ok(Self {
            executable: executable.canonicalize()?,
            identifier: identifier.into(),
            model: model.into(),
            provider: options,
            port,
            key: Zeroizing::new(key),
        })
    }

    pub(super) fn plan(
        &self,
        scratch: &Path,
        work: &Path,
        task: &str,
        paths: &[String],
        truncated: bool,
    ) -> Result<String> {
        let listing = if truncated {
            "The list is truncated; use the ls tool to find other source files, and choose only existing committed files that are not tests."
        } else {
            "Choose paths only from this list."
        };
        let prompt = format!(
            "You are planning a change in this read-only copy of a project. \
             Use only the read and ls tools to look at the relevant files. Do not change anything. \
             Decide which existing source files must change. Use one member per file, at most two members, \
             and use two members only when the work splits into independent changes in two different files. \
             Editable source files: {}. {listing} \
             Test files are fixed checks and are never assigned. \
             Reply with only this JSON and nothing else: \
             {{\"members\":[{{\"path\":\"<file>\",\"task\":\"<one short sentence in the user's language describing this member's part>\"}}]}}\n\n\
             Task:\n{task}",
            serde_json::to_string(paths)?,
        );
        let never = AtomicBool::new(false);
        self.launch(
            scratch,
            work,
            &[],
            "read,ls",
            &prompt,
            &never,
            Duration::from_secs(180),
        )
    }

    pub(super) fn edit(
        &self,
        scratch: &Path,
        work: &Path,
        task: &str,
        paths: &[&String],
        cancel: &AtomicBool,
    ) -> Result<()> {
        let prompt = format!(
            "Edit the files in this isolated copy for the task below. Use only the read, ls and edit tools. \
             You may read any file, but modify only these existing files: {}. Do not create, rename or delete files. \
             Test files are committed checks; leave them intact. \
             When you are done, summarize briefly. The host will run the project's tests.\n\n{task}",
            serde_json::to_string(paths)?,
        );
        self.launch(
            scratch,
            work,
            paths,
            "read,edit,ls",
            &prompt,
            cancel,
            Duration::from_secs(300),
        )
        .map(drop)
    }

    #[allow(clippy::too_many_arguments)]
    fn launch(
        &self,
        scratch: &Path,
        work: &Path,
        paths: &[&String],
        tools: &str,
        prompt: &str,
        cancel: &AtomicBool,
        limit: Duration,
    ) -> Result<String> {
        let home = scratch.join("home");
        let config = home.join("agent");
        fs::create_dir_all(&config)?;
        let runtime = self.executable.parent().ok_or(Error::State)?;
        let options = json!({ "providers": { self.identifier.clone(): self.provider.clone() } });
        let mut file = OpenOptions::new()
            .mode(0o600)
            .write(true)
            .create_new(true)
            .open(config.join("models.json"))?;
        serde_json::to_writer(&mut file, &options)?;
        file.flush()?;

        let mut command = Command::new("/usr/bin/sandbox-exec");
        let mut profile = PROFILE.to_owned();
        for (name, path) in [
            ("PI", self.executable.as_path()),
            ("RUNTIME", runtime),
            ("PACKAGE", runtime.join("package.json").as_path()),
            ("ASSETS", runtime.join("assets").as_path()),
            ("NATIVE", runtime.join("native").as_path()),
            ("HOME", &home),
            ("WORK", work),
        ] {
            command.args([
                "-D",
                &format!("{name}={}", path.to_str().ok_or(Error::State)?),
            ]);
        }
        for (index, path) in paths.iter().enumerate() {
            let name = format!("EDIT_{index}");
            let path = work.join(path);
            command.args([
                "-D",
                &format!("{name}={}", path.to_str().ok_or(Error::State)?),
            ]);
            profile.push_str(&format!(
                "\n(allow file-write-data (literal (param \"{name}\")))"
            ));
        }
        let model = format!("{}/{}", self.identifier, self.model);
        command
            .args([
                "-D",
                &format!("GATEWAY=localhost:{}", self.port),
                "-p",
                &profile,
            ])
            .arg(&self.executable)
            .args([
                "--mode",
                "json",
                "--no-session",
                "--no-extensions",
                "--no-skills",
                "--no-prompt-templates",
                "--no-themes",
                "--no-context-files",
                "--tools",
                tools,
                "--model",
                &model,
                "-p",
                prompt,
            ])
            .current_dir(work)
            .env_clear()
            .env("HOME", &home)
            .env("TMPDIR", &home)
            .env("PATH", "/usr/bin:/bin")
            .env("PI_CODING_AGENT_DIR", &config)
            .env(CONFIG_KEY, &*self.key)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0);
        run(&mut command, &self.identifier, &self.model, cancel, limit)
    }
}

fn setting(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control))
        .ok_or(Error::Invalid("isolated Pi configuration"))
}

fn read_config(path: &Path) -> Result<Value> {
    let mut file = fs::File::open(path)?.take(1024 * 1024 + 1);
    let mut bytes = Zeroizing::new(Vec::new());
    file.read_to_end(&mut bytes)?;
    if bytes.len() > 1024 * 1024 {
        return Err(Error::Invalid("isolated Pi configuration"));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn run(
    command: &mut Command,
    provider: &str,
    model: &str,
    cancel: &AtomicBool,
    limit: Duration,
) -> Result<String> {
    let mut child = command.spawn()?;
    let result = (|| -> Result<String> {
        let stdout = child.stdout.take().ok_or(Error::State)?;
        fcntl_setfl(&stdout, OFlags::NONBLOCK).map_err(|_| Error::State)?;
        let mut stream = stdout.take(MAX_OUTPUT + 1);
        let mut output = Vec::new();
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Invalid("isolated Pi cancelled"));
            }
            match stream.read_to_end(&mut output) {
                _ if stream.limit() == 0 => return Err(Error::Invalid("isolated Pi output size")),
                Ok(_) => {
                    if let Some(status) = child.try_wait()? {
                        if !status.success() {
                            return Err(Error::Invalid("isolated Pi execution"));
                        }
                        return read_result(&output, provider, model);
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => return Err(error.into()),
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Err(Error::Invalid("isolated Pi timeout"))
    })();
    if result.is_err() {
        let _ = Command::new("/bin/kill")
            .args(["-KILL", "--", &format!("-{}", child.id())])
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn read_result(output: &[u8], provider: &str, model: &str) -> Result<String> {
    let mut events = output
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok());
    let end = events
        .find(|event| event["type"] == "agent_end")
        .ok_or(Error::Invalid("isolated Pi completion"))?;
    let assistant = end["messages"].as_array().and_then(|messages| {
        messages
            .iter()
            .rev()
            .find(|message| message["role"] == "assistant")
    });
    let Some(message) = assistant.filter(|message| {
        message["stopReason"] == "stop"
            && message["provider"] == provider
            && message["model"] == model
    }) else {
        return Err(Error::Invalid("isolated Pi response"));
    };
    let text = match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|part| part["type"] == "text")
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    };
    Ok(text)
}
