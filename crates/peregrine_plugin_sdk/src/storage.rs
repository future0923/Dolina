//! Project-scoped, read-only offline snapshots. No database engine in the SDK.
use crate::project::{Read, ReadError};
use std::{
    path::Path,
    sync::{Arc, OnceLock},
};

pub type SnapshotReader = Box<dyn FnOnce(&Path, &Path) + Send>;

/// Implemented by the host. Invoke the reader once off the UI thread, with a
/// validated snapshot and the owning project's canonical root. Recheck on return.
pub trait SnapshotSource: Send + Sync {
    fn visit(&self, name: &str, reader: SnapshotReader) -> Read<()>;
}

#[derive(Clone)]
pub struct Storage(Arc<dyn SnapshotSource>);

impl Storage {
    pub fn new(source: Arc<dyn SnapshotSource>) -> Self {
        Self(source)
    }

    /// Return an owned projection, never retain the borrowed paths or connections.
    /// The plugin owns its schema and must use a read-only adapter.
    pub fn read_snapshot<T: Send + Sync + 'static>(
        &self,
        name: &str,
        read: impl FnOnce(&Path, &Path) -> T + Send + 'static,
    ) -> Read<T> {
        let result = Arc::new(OnceLock::new());
        let slot = result.clone();
        let request = self.0.visit(
            name,
            Box::new(move |snapshot, root| {
                let _ = slot.set(read(snapshot, root));
            }),
        );
        Box::pin(async move {
            request.await?;
            Arc::into_inner(result)
                .and_then(OnceLock::into_inner)
                .ok_or(ReadError::ReaderFailed)
        })
    }
}
