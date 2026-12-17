//! Lossless packing of closed logs. Keep every timestamp and delta boundary
//! so replay, message editing and timing statistics see the original records.
use super::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, io};

#[derive(Serialize, Deserialize)]
enum Packed {
    Deltas {
        frame: Value,
        parts: Vec<(u64, String)>,
    },
    Images {
        record: Value,
        refs: Vec<(String, String)>,
    },
}

fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

pub(super) fn decode(path: &Path, line: &[u8], records: &mut Vec<Record>) -> io::Result<()> {
    match serde_json::from_slice::<Packed>(line)? {
        Packed::Deltas { mut frame, parts } => {
            let slot = frame
                .pointer_mut("/params/delta")
                .ok_or(io::ErrorKind::InvalidData)?;
            if !slot.is_null() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            for (at, delta) in parts {
                let mut frame = frame.clone();
                frame["params"]["delta"] = Value::String(delta);
                records.push(Record::In { at, frame });
            }
        }
        Packed::Images { mut record, refs } => {
            for (pointer, hash) in refs {
                if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                let slot = record
                    .pointer_mut(&pointer)
                    .ok_or(io::ErrorKind::InvalidData)?;
                if !slot.is_null() {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                let blob = path.with_extension("images").join(&hash);
                *slot = match fs::read_to_string(blob) {
                    Ok(text) if digest(&text) == hash => Value::String(text),
                    _ => {
                        // Keep the surrounding prompt and tool output even if a
                        // separate image file was lost or corrupted.
                        log::warn!("missing or damaged stage image {hash}");
                        Value::String(String::new())
                    }
                }
            }
            records.push(serde_json::from_value(record)?);
        }
    }
    Ok(())
}

fn extract(
    dir: &Path,
    v: &mut Value,
    pointer: &str,
    refs: &mut Vec<(String, String)>,
) -> io::Result<()> {
    match v {
        Value::Array(values) => {
            for (i, value) in values.iter_mut().enumerate() {
                extract(dir, value, &format!("{pointer}/{i}"), refs)?;
            }
        }
        Value::Object(values) => {
            for (key, value) in values {
                let key = key.replace('~', "~0").replace('/', "~1");
                extract(dir, value, &format!("{pointer}/{key}"), refs)?;
            }
        }
        Value::String(s)
            if s.len() >= 16384
                && (s.starts_with("data:image/") && s.contains(";base64,")
                    || pointer.ends_with("/data")
                        && ["iVBORw0KGgo", "/9j/", "R0lGOD", "UklGR"]
                            .iter()
                            .any(|p| s.starts_with(p))) =>
        {
            let hash = digest(s);
            let path = dir.join(&hash);
            fs::create_dir_all(dir)?;
            if !path.try_exists()? {
                let mut file = tempfile::NamedTempFile::new_in(dir)?;
                file.write_all(s.as_bytes())?;
                file.as_file().sync_all()?;
                file.persist_noclobber(&path)?;
            } else if fs::read(&path)? != s.as_bytes() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            refs.push((pointer.into(), hash));
            *v = Value::Null;
        }
        _ => {}
    }
    Ok(())
}

fn flush(file: &mut impl Write, pending: &mut Option<Packed>) -> io::Result<()> {
    if let Some(group) = pending.take() {
        serde_json::to_writer(&mut *file, &group)?;
        file.write_all(b"\n")?;
    }
    Ok(())
}

fn compact(path: &Path) -> io::Result<()> {
    let source = File::open(path)?;
    let before = source.metadata()?;
    let mut output = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    let mut writer = io::BufWriter::new(output.as_file_mut());
    let mut pending = None;
    let mut changed = false;
    let mut reader = BufReader::new(source);
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        if line.last() != Some(&b'\n') {
            return Ok(());
        }
        if line.len() < 16384
            && line
                .windows(b"item/agentMessage/delta".len())
                .any(|s| s == b"item/agentMessage/delta")
            && let Record::In { at, mut frame } = serde_json::from_slice(&line)?
            && frame["method"] == "item/agentMessage/delta"
            && frame["params"]["delta"].is_string()
        {
            let Value::String(text) = frame["params"]["delta"].take() else {
                unreachable!()
            };
            if let Some(Packed::Deltas { frame: base, parts }) = &mut pending
                && *base == frame
                && parts.len() < 512
            {
                parts.push((at, text));
                changed = true;
                continue;
            }
            flush(&mut writer, &mut pending)?;
            pending = Some(Packed::Deltas {
                frame,
                parts: vec![(at, text)],
            });
            continue;
        }
        flush(&mut writer, &mut pending)?;
        if line.len() >= 16384 {
            let mut record: Value = serde_json::from_slice(&line)?;
            let mut refs = vec![];
            extract(&path.with_extension("images"), &mut record, "", &mut refs)?;
            if !refs.is_empty() {
                serde_json::to_writer(&mut writer, &Packed::Images { record, refs })?;
                writer.write_all(b"\n")?;
                changed = true;
                continue;
            }
        }
        writer.write_all(&line)?;
    }
    flush(&mut writer, &mut pending)?;
    writer.flush()?;
    drop(writer);
    let current = path.metadata()?;
    if changed && current.len() == before.len() && current.modified()? == before.modified()? {
        output.as_file().sync_all()?;
        output.persist(path)?;
    }
    Ok(())
}

pub(super) fn schedule(path: PathBuf) {
    if !path.metadata().is_ok_and(|m| m.len() >= 65536) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("stage-pack".into())
        .spawn(move || {
            if let Err(e) = compact(&path) {
                log::warn!("keeping original stage log: {e}");
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn closed_stage_round_trips_deltas_images_and_forged_references() {
        let tmp = tempfile::tempdir().unwrap();
        let mut log = StageLog::create(tmp.path()).unwrap();
        let data = format!("data:image/png;base64,{}", "a".repeat(80000));
        let mut records = vec![Record::Out {
            at: 1,
            frame: json!({"a/~b":[data,data],"Images":{"refs":[["/x","../secret"]]}}),
        }];
        for at in 2..1200 {
            records.push(Record::In{at,frame:json!({"method":"item/agentMessage/delta","params":{"itemId":at/71,"delta":"测试"}})});
        }
        records.push(Record::In {
            at: 1201,
            frame: json!({"image":data}),
        });
        for r in &records {
            log.append(r).unwrap();
        }
        let path = log.path().to_owned();
        drop(log);
        let size = path.metadata().unwrap().len();
        compact(&path).unwrap();
        assert!(path.metadata().unwrap().len() < size / 3);
        assert_eq!(
            fs::read_dir(path.with_extension("images")).unwrap().count(),
            1
        );
        assert_eq!(StageLog::read(&path).unwrap(), records);
        let mut out = vec![];
        assert!(
            decode(
                &path,
                br#"{"Images":{"record":{"x":null},"refs":[["/x","../secret"]]}}"#,
                &mut out
            )
            .is_err()
        );
    }
}
