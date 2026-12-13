//! One offline queue shared by the linked provider and the stdio executable.
use peregrine_plugin_sdk::commands::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{ErrorKind, Read, Write},
    path::PathBuf,
};
use tempfile::NamedTempFile;

pub const fn registration(fingerprints: &'static [&'static str]) -> Registration {
    Registration {
        plugin: "example.native-jobs",
        server: "queue-check",
        revision: "queue-v1",
        fingerprints,
        commands: &COMMANDS,
    }
}

pub static COMMANDS: [Command; 2] = [
    Command {
        name: "queue_info",
        description: "查看离线队列的模拟数量和可选上限。",
        input: r#"{"type":"object","additionalProperties":false,"properties":{}}"#,
        category: Category::Read,
        handler: Handler::Call(|cx, args| {
            cx.check()?;
            if args != json!({}) {
                return Err("查询不接受参数".into());
            }
            Ok(json!({"pending":PENDING,"limits":[2,5]}))
        }),
    },
    Command {
        name: "queue_check",
        description: "按上限 2 或 5 检查三项模拟队列，保存本次回执。",
        input: r#"{"type":"object","additionalProperties":false,"required":["limit"],"properties":{"limit":{"type":"integer","enum":[2,5]}}}"#,
        category: Category::Execute,
        handler: Handler::Job(&Queue),
    },
];

pub struct Queue;
const PENDING: u32 = 3;

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn scope(cx: &Context) -> Result<String, String> {
    cx.check()?;
    let p = cx.project.as_ref().ok_or("请在项目里运行")?;
    if !p.root.is_absolute()
        || p.dirs.first() != Some(&p.root)
        || !p.dirs.iter().all(|d| d.is_absolute())
    {
        return Err("项目目录无效".into());
    }
    let bytes = serde_json::to_vec(&(&p.root, &p.dirs)).map_err(|_| "项目路径无法编码")?;
    Ok(format!("离线队列 v1 · {}", digest(&bytes)))
}

fn io_error(_: std::io::Error) -> String {
    "无法确认已保存的任务，请核对本机回执".into()
}

// The filename is a digest, never an untrusted path. The receipt itself also
// binds the request to its origin and full project scope, including extra dirs.
struct Request {
    path: PathBuf,
    handle: String,
}

impl Request {
    fn new(cx: &Context) -> Result<Self, String> {
        let id = &cx.request_id;
        if id.trim().is_empty() || id.len() > 160 || id.chars().any(char::is_control) {
            return Err("请求标识无效".into());
        }
        let origin = match cx.origin {
            Origin::Plan { id: 0, .. } => return Err("计划编号无效".into()),
            Origin::Plan { id, .. } => format!("plan-{id}"),
            Origin::Agent => "agent".into(),
            Origin::Button => "button".into(),
            Origin::Host => "host".into(),
        };
        Ok(Self {
            path: cx.storage.join(format!("{}.json", digest(id.as_bytes()))),
            handle: digest(json!([scope(cx)?, origin, id]).to_string().as_bytes()),
        })
    }

    fn receipt(&self, limit: u32) -> Receipt {
        let pass = PENDING <= limit;
        let mut receipt = Receipt::new(
            if pass { State::Passed } else { State::Failed },
            self.handle.clone(),
        );
        receipt.summary = Some(format!("离线队列待处理 {PENDING} 项，上限 {limit} 项"));
        receipt.cursor = 1;
        receipt.counts.push(Counts {
            passed: pass as u32,
            failed: (!pass) as u32,
            skipped: 0,
        });
        receipt
    }

    // Both possible receipts are deterministic. Corruption or another scope
    // is an error, never evidence that the request was not accepted.
    fn load(&self) -> Result<Option<Receipt>, String> {
        match fs::symlink_metadata(&self.path) {
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Ok(meta) if meta.is_file() && meta.len() <= 4096 => {}
            _ => return Err("无法确认任务回执".into()),
        }
        let file = fs::File::open(&self.path).map_err(io_error)?;
        let data: Value = serde_json::from_reader(file.take(4096)).map_err(|_| "任务回执损坏")?;
        [2, 5]
            .into_iter()
            .map(|limit| self.receipt(limit))
            .find(|receipt| receipt.clone().into_value() == data)
            .map(Some)
            .ok_or_else(|| "回执与当前项目、计划或请求不符".into())
    }

    fn save(&self, cx: &Context, receipt: Receipt) -> Result<Receipt, String> {
        let replay = |old| {
            if old == receipt {
                Ok(old)
            } else {
                Err("同一请求的参数发生了变化".to_owned())
            }
        };
        if let Some(old) = self.load()? {
            return replay(old);
        }
        fs::create_dir_all(&cx.storage).map_err(io_error)?;
        let mut file = NamedTempFile::new_in(&cx.storage).map_err(io_error)?;
        file.write_all(receipt.clone().into_value().to_string().as_bytes())
            .map_err(io_error)?;
        file.as_file().sync_all().map_err(io_error)?;
        cx.check()?;
        // Publication is the only effect of this job. No process can overwrite
        // a winner, including a concurrent start using different arguments.
        match file.persist_noclobber(&self.path) {
            Ok(_) => Ok(receipt),
            Err(e) if e.error.kind() == ErrorKind::AlreadyExists => {
                replay(self.load()?.ok_or("回执状态未知")?)
            }
            Err(e) => Err(io_error(e.error)),
        }
    }

    fn read(cx: &Context, cursor: Cursor, lookup: bool) -> Result<Receipt, String> {
        let key = Self::new(cx)?;
        if cursor.cursor > 1
            || !lookup && cursor.handle.is_none()
            || cursor.handle.as_ref().is_some_and(|h| h != &key.handle)
        {
            return Err("任务标识或游标不符".into());
        }
        match key.load()? {
            Some(receipt) => Ok(receipt),
            None if lookup && cursor == Cursor::default() => Ok(Receipt::missing()),
            None => Err("无法确认先前的运行结果".into()),
        }
    }
}

impl JobProvider for Queue {
    fn describe(&self, cx: &Context) -> Result<Offer, String> {
        Ok(Offer::new(
            scope(cx)?,
            vec![
                Preset::new("日常检查", json!({"limit":5})),
                Preset::new("严格检查", json!({"limit":2})),
            ],
        ))
    }

    fn start(&self, cx: &Context, start: Start) -> Result<Receipt, String> {
        let offer = self.describe(cx)?;
        let expected = matches!(cx.origin, Origin::Plan { .. }).then_some(offer.scope);
        if start.scope != expected || !offer.presets.iter().any(|p| p.input == start.input) {
            return Err("检查范围或上限不符合预设".into());
        }
        let key = Request::new(cx)?;
        let receipt = key.receipt(start.input["limit"].as_u64().ok_or("上限无效")? as u32);
        cx.check()?;
        key.save(cx, receipt)
    }

    fn lookup(&self, cx: &Context, cursor: Cursor) -> Result<Receipt, String> {
        if cursor.handle.is_some() {
            return Err("找回请求时无需传入任务标识".into());
        }
        Request::read(cx, cursor, true)
    }
    fn status(&self, cx: &Context, cursor: Cursor) -> Result<Receipt, String> {
        Request::read(cx, cursor, false)
    }
    fn result(&self, cx: &Context, cursor: Cursor) -> Result<Receipt, String> {
        self.status(cx, cursor)
    }
    fn cancel(&self, cx: &Context, cursor: Cursor) -> Result<Receipt, String> {
        // Every accepted job is already terminal. A late cancel changes nothing.
        self.status(cx, cursor)
    }
}
