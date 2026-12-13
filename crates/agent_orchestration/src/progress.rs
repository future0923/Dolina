//! Private notes between an active worker and its parent. The trusted host
//! supplies owner, ticket and stable message IDs from its connection binding.
//! Never accept routing fields from model output or forward these bodies to
//! an engine. Replies have no link to approvals, inputs or dispatch.

use rusqlite::{Connection, OptionalExtension, Row, params};
use uuid::Uuid;

use crate::scheduler::Run;
use crate::store::{load, revoked};
use crate::{Attention, Error, Owner, Result, State, Store, Ticket};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberUpdateKind {
    Progress,
    Question,
}

/// Private, untrusted text for the host. Kept out of snapshots and deliveries.
#[derive(Clone, PartialEq, Eq)]
pub struct MemberUpdate {
    pub id: Uuid,
    pub kind: MemberUpdateKind,
    pub text: String,
    pub reply: Option<String>,
    pub posted_ms: u64,
}

impl std::fmt::Debug for MemberUpdate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemberUpdate")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("posted_ms", &self.posted_ms)
            .finish_non_exhaustive()
    }
}

pub(crate) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS member_updates(
             run TEXT NOT NULL REFERENCES runs(run),
             attempt TEXT NOT NULL,
             id TEXT NOT NULL,
             question INTEGER NOT NULL CHECK(question IN (0,1)),
             body TEXT NOT NULL,
             posted_ms INTEGER NOT NULL,
             reply TEXT CHECK(reply IS NULL OR question=1),
             PRIMARY KEY(run,id)
         );
         CREATE INDEX IF NOT EXISTS member_history ON member_updates(run,attempt);
         CREATE INDEX IF NOT EXISTS member_pending ON member_updates(run)
             WHERE question=1 AND reply IS NULL;",
    )?;
    Ok(())
}

fn running(run: &Run, ticket: Ticket) -> bool {
    !run.should_interrupt(ticket)
        && run.active().any(|t| {
            t.state == State::Running
                && t.current().is_some_and(|a| {
                    a.ticket == ticket && a.state == State::Running && a.stop.is_none()
                })
        })
}

fn check(db: &Connection, owner: &Owner, run: &Run, ticket: Ticket) -> Result<()> {
    if revoked(db, &owner.key()?)? {
        return Err(Error::NotFound);
    }
    if !running(run, ticket) {
        return Err(Error::Stale);
    }
    Ok(())
}

fn validate(id: Uuid, text: &str, kind: MemberUpdateKind) -> Result<()> {
    let limit = match kind {
        MemberUpdateKind::Progress => 512,
        MemberUpdateKind::Question => 4096,
    };
    if id.is_nil() || text.len() > limit || text.trim().is_empty() || text.contains('\0') {
        return Err(Error::Invalid("member update"));
    }
    Ok(())
}

fn uuid(row: &Row, index: usize) -> Result<Uuid> {
    Uuid::parse_str(&row.get::<_, String>(index)?).map_err(|_| Error::Invalid("member identity"))
}

/// Called inside the owner's attention transaction. Load each relevant run
/// once, including runs where all unanswered questions may now be stale.
pub(crate) fn pending(db: &Connection, owner: &Owner, now: u64) -> Result<Vec<Attention>> {
    let mut stmt = db.prepare(
        "SELECT m.run,m.attempt,m.id FROM runs r JOIN member_updates m ON m.run=r.run
         WHERE r.owner=?1 AND m.question=1 AND m.reply IS NULL
           AND NOT EXISTS(SELECT 1 FROM revoked_turns WHERE owner=r.owner)
           AND json_extract(r.body,'$.status.outcome') IS NULL
         ORDER BY r.rowid,m.rowid",
    )?;
    let mut rows = stmt.query([owner.key()?])?;
    let mut items = Vec::new();
    let mut current: Option<Run> = None;
    while let Some(row) = rows.next()? {
        let ticket = Ticket {
            run: uuid(row, 0)?,
            attempt: uuid(row, 1)?,
        };
        if current.as_ref().is_none_or(|r| r.status.run != ticket.run) {
            let mut run = load(db, owner, ticket.run)?;
            run.advance(now);
            current = Some(run);
        }
        if current.as_ref().is_some_and(|r| running(r, ticket)) {
            items.push(Attention::Question {
                ticket,
                question: uuid(row, 2)?,
            });
        }
    }
    Ok(items)
}

fn reply(db: &Connection, ticket: Ticket, id: Uuid) -> Result<Option<String>> {
    db.query_row(
        "SELECT reply FROM member_updates
         WHERE run=?1 AND attempt=?2 AND id=?3 AND question=1",
        params![
            ticket.run.to_string(),
            ticket.attempt.to_string(),
            id.to_string()
        ],
        |r| r.get(0),
    )
    .optional()?
    .ok_or(Error::NotFound)
}

impl Store {
    /// Record up to 512 UTF-8 bytes. Never adds an attention item. Replaying
    /// the same ID with identical content returns false on this active attempt.
    pub fn report_progress(
        &mut self,
        owner: &Owner,
        ticket: Ticket,
        id: Uuid,
        text: &str,
        now: u64,
    ) -> Result<bool> {
        self.post(owner, ticket, id, MemberUpdateKind::Progress, text, now)
    }

    /// Record a question of up to 4096 UTF-8 bytes. Only its reference is
    /// visible in attention, while unanswered and this attempt is running.
    pub fn ask_member_question(
        &mut self,
        owner: &Owner,
        ticket: Ticket,
        id: Uuid,
        text: &str,
        now: u64,
    ) -> Result<bool> {
        self.post(owner, ticket, id, MemberUpdateKind::Question, text, now)
    }

    fn post(
        &mut self,
        owner: &Owner,
        ticket: Ticket,
        id: Uuid,
        kind: MemberUpdateKind,
        text: &str,
        now: u64,
    ) -> Result<bool> {
        validate(id, text, kind)?;
        self.update(owner, ticket.run, now, |db, run| {
            check(db, owner, run, ticket)?;
            let fields = params![
                ticket.run.to_string(),
                ticket.attempt.to_string(),
                id.to_string(),
                kind == MemberUpdateKind::Question,
                text,
                run.last_ms
            ];
            if db.execute(
                "INSERT INTO member_updates(run,attempt,id,question,body,posted_ms)
                 VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(run,id) DO NOTHING",
                fields,
            )? == 1
            {
                return Ok(true);
            }
            // An ID cannot move to a sibling, retry or different message kind.
            let replay: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM member_updates
                 WHERE run=?1 AND attempt=?2 AND id=?3 AND question=?4 AND body=?5)",
                &fields[..5],
                |r| r.get(0),
            )?;
            if !replay {
                return Err(Error::Conflict);
            }
            Ok(false)
        })
    }

    /// Store a single local answer of up to 4096 UTF-8 bytes. An identical
    /// replay returns false. A different second answer is a conflict.
    pub fn answer_member_question(
        &mut self,
        owner: &Owner,
        ticket: Ticket,
        id: Uuid,
        text: &str,
        now: u64,
    ) -> Result<bool> {
        validate(id, text, MemberUpdateKind::Question)?;
        self.update(owner, ticket.run, now, |db, run| {
            check(db, owner, run, ticket)?;
            // The immediate write transaction serializes hosts answering
            // concurrently with another reply, a stop, or revocation.
            if db.execute(
                "UPDATE member_updates SET reply=?4
                 WHERE run=?1 AND attempt=?2 AND id=?3 AND question=1 AND reply IS NULL",
                params![
                    ticket.run.to_string(),
                    ticket.attempt.to_string(),
                    id.to_string(),
                    text
                ],
            )? == 1
            {
                return Ok(true);
            }
            if reply(db, ticket, id)?.as_deref() != Some(text) {
                return Err(Error::Conflict);
            }
            Ok(false)
        })
    }

    fn read_member<T>(
        &self,
        owner: &Owner,
        ticket: Ticket,
        now: u64,
        read: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        let tx = self.db.unchecked_transaction()?;
        let mut run = load(&tx, owner, ticket.run)?;
        run.advance(now);
        check(&tx, owner, &run, ticket)?;
        let value = read(&tx)?;
        tx.commit()?;
        Ok(value)
    }

    /// Return only the answer for the originating worker's question.
    /// None means the question exists and is still unanswered.
    pub fn member_reply(
        &self,
        owner: &Owner,
        ticket: Ticket,
        id: Uuid,
        now: u64,
    ) -> Result<Option<String>> {
        self.read_member(owner, ticket, now, |db| reply(db, ticket, id))
    }

    /// Host-only history for one current attempt, in insertion order.
    pub fn member_updates(
        &self,
        owner: &Owner,
        ticket: Ticket,
        now: u64,
    ) -> Result<Vec<MemberUpdate>> {
        self.read_member(owner, ticket, now, |db| {
            let mut stmt = db.prepare(
                "SELECT id,question,body,reply,posted_ms FROM member_updates
                 WHERE run=?1 AND attempt=?2 ORDER BY rowid",
            )?;
            let mut rows =
                stmt.query(params![ticket.run.to_string(), ticket.attempt.to_string()])?;
            let mut updates = Vec::new();
            while let Some(row) = rows.next()? {
                updates.push(MemberUpdate {
                    id: uuid(row, 0)?,
                    kind: if row.get(1)? {
                        MemberUpdateKind::Question
                    } else {
                        MemberUpdateKind::Progress
                    },
                    text: row.get(2)?,
                    reply: row.get(3)?,
                    posted_ms: row.get(4)?,
                });
            }
            Ok(updates)
        })
    }
}
