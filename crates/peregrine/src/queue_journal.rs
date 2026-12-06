use std::{fs, io::{self, Write as _}, path::{Path, PathBuf}};

use agent_core::ConversationId;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub text: String,
    pub project: PathBuf,
    pub uncertain: bool,
    pub images: usize,
}

pub(crate) fn enabled() -> bool {
    !cfg!(test) || std::env::var_os("PEREGRINE_DATA_DIR").is_some()
}

fn path(root: &Path, id: ConversationId) -> PathBuf {
    root.join("conversations").join(id.to_string()).join("pending-messages.json")
}

pub fn load(root: &Path, id: ConversationId) -> io::Result<Vec<Entry>> {
    match fs::File::open(path(root, id)) {
        Ok(file) => Ok(serde_json::from_reader(io::BufReader::new(file))?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

pub fn save(root: &Path, id: ConversationId, entries: &[Entry]) -> io::Result<()> {
    let path = path(root, id);
    if entries.is_empty() {
        return match fs::remove_file(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        };
    }
    let mut temporary = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    serde_json::to_writer(&mut temporary, entries)?;
    temporary.write_all(b"\n")?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_core::{ConversationMeta, ConversationStore};

    #[test]
    fn queue_round_trips_pending_order_and_uncertain_delivery_separately() {
        let temp = tempfile::tempdir().unwrap();
        let store = ConversationStore::new(temp.path());
        let record = ConversationMeta::new("Fixture".into(), temp.path().into(), temp.path().into(), "pi".into(), 1);
        store.create(&record).unwrap();
        let first = Entry { text: "@src/main.rs".into(), project: temp.path().into(), uncertain: true, images: 0 };
        let next = Entry { text: "第二条".into(), project: temp.path().into(), uncertain: false, images: 1 };
        save(temp.path(), record.id, &[first.clone(), next.clone()]).unwrap();
        assert_eq!(load(temp.path(), record.id).unwrap(), [first, next]);
        save(temp.path(), record.id, &[]).unwrap();
        assert!(load(temp.path(), record.id).unwrap().is_empty());
        assert_eq!(store.load(record.id).unwrap(), record);
    }
}
