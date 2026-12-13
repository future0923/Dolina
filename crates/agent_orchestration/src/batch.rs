use std::{sync::mpsc, thread};

use crate::{Completion, Context, Dispatch, Error, Owner, Result, Store};
use uuid::Uuid;

impl Store {
    /// Run one ready batch concurrently with a trusted, blocking executor.
    /// The executor must enforce its own deadline, interrupt handling and
    /// isolation. Return a terminal outcome only after the worker has exited.
    /// A panic or spawn failure holds the reservation for reconciliation.
    ///
    /// Each result is persisted on arrival while other workers may still run.
    /// The callback runs without any transaction or database handle. Hosts
    /// with their own event loop can use claim/bind/complete directly instead.
    pub fn run_batch(
        &mut self,
        owner: &Owner,
        run: Uuid,
        context: &Context,
        now: impl Fn() -> u64,
        execute: impl Fn(Dispatch) -> Completion + Sync,
    ) -> Result<usize> {
        // The legacy closure has no enforceable budget handshake. An
        // existing run cannot acquire a new budget after this check.
        if self.execution_budget(owner)?.is_some() {
            return Err(Error::Budget);
        }
        let claims = self.claim(owner, run, context, now())?;
        let count = claims.len();
        thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
            let mut workers = vec![];
            for job in claims {
                let ticket = job.ticket;
                let sender = tx.clone();
                let executor = &execute;
                let worker = thread::Builder::new().spawn_scoped(scope, move || {
                    let result = executor(job);
                    let _ = sender.send((ticket, result));
                });
                workers.push((ticket, worker));
            }
            drop(tx);
            let mut failure = None;
            for (ticket, result) in rx {
                if let Err(e) = self.complete(owner, ticket, result, now()) {
                    failure.get_or_insert(e);
                }
            }
            for (ticket, handle) in workers {
                if !handle.is_ok_and(|h| h.join().is_ok()) {
                    self.complete(owner, ticket, Completion::Unknown, now())?;
                }
            }
            if let Some(e) = failure {
                return Err(e);
            }
            Ok(count)
        })
    }
}
