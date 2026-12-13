//! Immutable, project-scoped revisions. An imported workflow retains the exact
//! bundle, including role and team snapshots, even as newer revisions appear.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{Agent, Bundle, Error, Flow, Result, Store, Team};

pub(crate) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS catalog_definitions (
            project TEXT NOT NULL,
            kind TEXT NOT NULL CHECK(kind IN ('agent', 'team', 'workflow')),
            id TEXT NOT NULL,
            revision INTEGER NOT NULL CHECK(revision BETWEEN 1 AND 999999),
            payload TEXT NOT NULL,
            PRIMARY KEY(project, kind, id, revision)
        ) WITHOUT ROWID;",
    )?;
    Ok(())
}

fn check_project(project: &str) -> Result<()> {
    if project.trim().is_empty() || project.len() > 4096 || project.contains('\0') {
        return Err(Error::Invalid("project identity"));
    }
    Ok(())
}

trait Document: Serialize + DeserializeOwned + Eq {
    const KIND: &'static str;
    fn checked_key(&self) -> Result<(&str, u32)>;
}

impl Document for Agent {
    const KIND: &'static str = "agent";
    fn checked_key(&self) -> Result<(&str, u32)> {
        self.validate()?;
        Ok((&self.id, self.revision))
    }
}

impl Document for Team {
    const KIND: &'static str = "team";
    fn checked_key(&self) -> Result<(&str, u32)> {
        self.validate()?;
        Ok((&self.id, self.revision))
    }
}

// Keep the existing on-disk v0.1 JSON representation. Both formats occupy
// the same primary key, so no project can accidentally publish a second,
// ungated workflow with the same identity as a flow containing rules.
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
enum WorkflowRevision {
    Plain(Bundle),
    Governed(Flow),
}

impl Document for WorkflowRevision {
    const KIND: &'static str = "workflow";

    fn checked_key(&self) -> Result<(&str, u32)> {
        let workflow = match self {
            Self::Plain(bundle) => {
                bundle.validate()?;
                &bundle.workflow
            }
            Self::Governed(flow) => {
                flow.validate()?;
                &flow.bundle.workflow
            }
        };
        Ok((&workflow.id, workflow.revision))
    }
}

fn insert<T: Document>(db: &Connection, project: &str, doc: &T) -> Result<()> {
    let (id, revision) = doc.checked_key()?;
    let payload = serde_json::to_string(doc)?;
    let added = db.execute(
        "INSERT INTO catalog_definitions(project, kind, id, revision, payload)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(project, kind, id, revision) DO NOTHING",
        params![project, T::KIND, id, revision, payload],
    )?;
    if added == 0 && &get::<T>(db, project, id, revision)? != doc {
        return Err(Error::Conflict);
    }
    Ok(())
}

fn decode<T: Document>(id: &str, revision: u32, payload: &str) -> Result<T> {
    let doc: T = serde_json::from_str(payload)?;
    if doc.checked_key()? != (id, revision) {
        return Err(Error::Invalid("catalog identity mismatch"));
    }
    Ok(doc)
}

fn get<T: Document>(db: &Connection, project: &str, id: &str, revision: u32) -> Result<T> {
    check_project(project)?;
    let payload: String = db
        .query_row(
            "SELECT payload FROM catalog_definitions
             WHERE project=?1 AND kind=?2 AND id=?3 AND revision=?4",
            params![project, T::KIND, id, revision],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    decode(id, revision, &payload)
}

// One snapshot per id, in stable id order. Older revisions stay addressable
// directly and are never implicitly upgraded when resolving a saved workflow.
fn latest<T: Document>(db: &Connection, project: &str) -> Result<Vec<T>> {
    check_project(project)?;
    let mut statement = db.prepare(
        "SELECT id, revision, payload FROM catalog_definitions AS d
         WHERE project=?1 AND kind=?2
           AND revision = (SELECT MAX(revision) FROM catalog_definitions
                           WHERE project=?1 AND kind=?2 AND id=d.id)
         ORDER BY id",
    )?;
    let mut rows = statement.query(params![project, T::KIND])?;
    let mut docs = Vec::new();
    while let Some(row) = rows.next()? {
        docs.push(decode(
            &row.get::<_, String>(0)?,
            row.get(1)?,
            &row.get::<_, String>(2)?,
        )?);
    }
    Ok(docs)
}

/// An existing revision cannot be launched with a different definition
/// or without its outer rules. Unpublished, host-supplied drafts are allowed.
pub(crate) fn check_submission(
    db: &Connection,
    project: &str,
    bundle: &Bundle,
    flow: Option<&Flow>,
) -> Result<()> {
    // A draft with a new workflow ID can still reference an already
    // published role or team. Its definition must match the pinned revision.
    fn check_reference<T: Document>(db: &Connection, project: &str, doc: &T) -> Result<()> {
        let (id, rev) = doc.checked_key()?;
        match get::<T>(db, project, id, rev) {
            Err(Error::NotFound) => Ok(()),
            Ok(stored) if &stored == doc => Ok(()),
            Ok(_) => Err(Error::Conflict),
            Err(e) => Err(e),
        }
    }
    let key = &bundle.workflow;
    match get::<WorkflowRevision>(db, project, &key.id, key.revision) {
        Err(Error::NotFound) => {
            check_reference(db, project, &bundle.team)?;
            for agent in &bundle.agents {
                check_reference(db, project, agent)?;
            }
            Ok(())
        }
        Err(e) => Err(e),
        Ok(WorkflowRevision::Plain(stored)) if flow.is_none() && stored == *bundle => Ok(()),
        Ok(WorkflowRevision::Governed(stored)) if Some(&stored) == flow => Ok(()),
        _ => Err(Error::Conflict),
    }
}

impl Store {
    /// Publish a complete, validated snapshot or leave the catalog unchanged.
    /// Identical imports are idempotent. A changed document needs a new revision.
    pub fn publish(&mut self, project: &str, bundle: &Bundle) -> Result<()> {
        self.publish_revision(project, WorkflowRevision::Plain(bundle.clone()))
    }

    /// Install a flow and its pinned role/team definitions in one transaction.
    pub fn publish_flow(&mut self, project: &str, flow: &Flow) -> Result<()> {
        self.publish_revision(project, WorkflowRevision::Governed(flow.clone()))
    }

    fn publish_revision(&mut self, project: &str, document: WorkflowRevision) -> Result<()> {
        check_project(project)?;
        document.checked_key()?;
        let bundle = match &document {
            WorkflowRevision::Plain(bundle) => bundle,
            WorkflowRevision::Governed(flow) => &flow.bundle,
        };
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for agent in &bundle.agents {
            insert(&tx, project, agent)?;
        }
        insert(&tx, project, &bundle.team)?;
        insert(&tx, project, &document)?;
        tx.commit()?;
        Ok(())
    }

    pub fn publish_agent(&mut self, project: &str, agent: &Agent) -> Result<()> {
        check_project(project)?;
        insert(&self.db, project, agent)
    }

    /// All pinned member revisions must already belong to this project.
    pub fn publish_team(&mut self, project: &str, team: &Team) -> Result<()> {
        check_project(project)?;
        team.validate()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for member in &team.members {
            get::<Agent>(&tx, project, &member.agent, member.revision)?;
        }
        insert(&tx, project, team)?;
        tx.commit()?;
        Ok(())
    }

    pub fn agent(&self, project: &str, id: &str, revision: u32) -> Result<Agent> {
        get(&self.db, project, id, revision)
    }

    pub fn team(&self, project: &str, id: &str, revision: u32) -> Result<Team> {
        get(&self.db, project, id, revision)
    }

    /// An advanced flow is never projected into a plain bundle. That would
    /// discard its approval gates, conditions and mappings.
    pub fn bundle(&self, project: &str, workflow: &str, revision: u32) -> Result<Bundle> {
        match get(&self.db, project, workflow, revision)? {
            WorkflowRevision::Plain(bundle) => Ok(bundle),
            WorkflowRevision::Governed(_) => Err(Error::NotFound),
        }
    }

    pub fn flow(&self, project: &str, workflow: &str, revision: u32) -> Result<Flow> {
        match get(&self.db, project, workflow, revision)? {
            WorkflowRevision::Governed(flow) => Ok(flow),
            WorkflowRevision::Plain(_) => Err(Error::NotFound),
        }
    }

    /// Highest published revision of each role, ordered by id.
    pub fn agents(&self, project: &str) -> Result<Vec<Agent>> {
        latest(&self.db, project)
    }

    /// Highest published revision of each team, ordered by id.
    pub fn teams(&self, project: &str) -> Result<Vec<Team>> {
        latest(&self.db, project)
    }

    /// Only workflows whose highest published revision is a plain bundle.
    /// Select the latest revision across formats before filtering to avoid
    /// silently offering an earlier version without newer rules.
    pub fn bundles(&self, project: &str) -> Result<Vec<Bundle>> {
        Ok(latest(&self.db, project)?
            .into_iter()
            .filter_map(|revision| match revision {
                WorkflowRevision::Plain(bundle) => Some(bundle),
                WorkflowRevision::Governed(_) => None,
            })
            .collect())
    }

    /// Only workflows whose highest published revision is an advanced flow.
    pub fn flows(&self, project: &str) -> Result<Vec<Flow>> {
        Ok(latest(&self.db, project)?
            .into_iter()
            .filter_map(|revision| match revision {
                WorkflowRevision::Governed(flow) => Some(flow),
                WorkflowRevision::Plain(_) => None,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Bundle {
        Bundle::parse(include_str!("../../../docs/multi-agent/review.json")).unwrap()
    }

    fn next_revision(old: &Bundle) -> Bundle {
        let mut next = old.clone();
        next.agents[0].name.push('乙');
        next.agents[0].revision += 1;
        next.team.members[0].revision += 1;
        next.team.revision += 1;
        next.workflow.team_revision += 1;
        next.workflow.revision += 1;
        next
    }

    #[test]
    fn catalog_pins_old_snapshots_and_lists_only_the_highest_revision() {
        let mut store = Store::memory().unwrap();
        let old = example();
        let new = next_revision(&old);
        let p = "/project A/项目";
        store.publish(p, &new).unwrap();
        store.publish(p, &old).unwrap();
        store.publish(p, &new).unwrap();
        assert_eq!(store.agents(p).unwrap(), new.agents);
        assert_eq!(store.teams(p).unwrap(), vec![new.team.clone()]);
        assert_eq!(store.bundles(p).unwrap(), vec![new]);
        assert_eq!(
            store
                .bundle(p, &old.workflow.id, old.workflow.revision)
                .unwrap(),
            old
        );
        assert_eq!(
            store.team(p, &old.team.id, old.team.revision).unwrap(),
            old.team
        );
        assert_eq!(
            store
                .agent(p, &old.agents[0].id, old.agents[0].revision)
                .unwrap(),
            old.agents[0]
        );
    }

    #[test]
    fn member_resolution_and_revision_conflicts_are_project_local() {
        let mut store = Store::memory().unwrap();
        let b = example();
        store.publish("a", &b).unwrap();
        assert!(store.agents("b").unwrap().is_empty());
        assert!(matches!(
            store.publish_team("b", &b.team),
            Err(Error::NotFound)
        ));
        assert!(matches!(store.publish(" ", &b), Err(Error::Invalid(_))));
        let mut different = b.agents[0].clone();
        different.instructions.push('。');
        assert!(matches!(
            store.publish_agent("a", &different),
            Err(Error::Conflict)
        ));
        store.publish_agent("b", &different).unwrap();
        store.publish_agent("b", &different).unwrap();
        assert!(matches!(
            store.publish_team("b", &b.team),
            Err(Error::NotFound)
        ));
        assert!(store.teams("b").unwrap().is_empty());
        store.publish_agent("b", &b.agents[1]).unwrap();
        store.publish_team("b", &b.team).unwrap();
        assert_eq!(store.agents("b").unwrap()[0], different);
        assert!(store.bundles("b").unwrap().is_empty());
        assert_eq!(store.agents("a").unwrap(), b.agents);
    }

    #[test]
    fn workflow_conflict_rolls_back_new_role_and_team_revisions() {
        let mut store = Store::memory().unwrap();
        let old = example();
        store.publish("p", &old).unwrap();
        let mut changed = next_revision(&old);
        changed.workflow.revision = old.workflow.revision;
        assert!(matches!(store.publish("p", &changed), Err(Error::Conflict)));
        assert_eq!(store.agents("p").unwrap(), old.agents);
        assert_eq!(store.teams("p").unwrap(), vec![old.team.clone()]);
        assert_eq!(store.bundles("p").unwrap(), vec![old]);
    }

    #[test]
    fn invalid_imports_and_database_errors_do_not_install_partial_bundles() {
        let mut store = Store::memory().unwrap();
        let mut bad = example();
        bad.workflow.tasks[0].input.clear();
        assert!(store.publish("p", &bad).is_err());
        store
            .db
            .execute_batch(
                "CREATE TEMP TRIGGER stop_publish BEFORE INSERT ON catalog_definitions
             WHEN NEW.kind='workflow' BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
            )
            .unwrap();
        assert!(store.publish("p", &example()).is_err());
        assert!(store.agents("p").unwrap().is_empty());
        assert!(store.teams("p").unwrap().is_empty());
        assert!(store.bundles("p").unwrap().is_empty());
    }

    fn flow_example() -> Flow {
        Flow::parse(include_str!("../../../docs/multi-agent/flow-review.json")).unwrap()
    }

    #[test]
    fn flow_reopens_with_rules_and_templates_but_never_as_a_plain_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.sqlite");
        let mut store = Store::open(&path).unwrap();
        let flow = flow_example();
        let id = &flow.bundle.workflow.id;
        store.publish_flow("p", &flow).unwrap();
        store.publish_flow("p", &flow).unwrap();
        drop(store);

        let store = Store::open(&path).unwrap();
        assert_eq!(store.flow("p", id, 1).unwrap(), flow);
        assert_eq!(store.agents("p").unwrap(), flow.bundle.agents);
        assert_eq!(store.teams("p").unwrap(), vec![flow.bundle.team.clone()]);
        assert!(matches!(store.bundle("p", id, 1), Err(Error::NotFound)));
        assert!(matches!(store.flow("other", id, 1), Err(Error::NotFound)));
        assert!(store.bundles("p").unwrap().is_empty());
        assert_eq!(store.flows("p").unwrap(), vec![flow]);
    }

    #[test]
    fn cross_format_conflicts_and_same_revision_rule_changes_are_atomic() {
        let mut store = Store::memory().unwrap();
        let flow = flow_example();
        let id = &flow.bundle.workflow.id;
        store.publish_flow("a", &flow).unwrap();
        assert!(matches!(
            store.publish("a", &flow.bundle),
            Err(Error::Conflict)
        ));
        store.publish("b", &flow.bundle).unwrap();
        assert!(matches!(
            store.publish_flow("b", &flow),
            Err(Error::Conflict)
        ));
        assert!(matches!(store.flow("b", id, 1), Err(Error::NotFound)));

        let mut changed = flow.clone();
        changed.rules.get_mut("fix-plan").unwrap().gate = None;
        assert!(matches!(
            store.publish_flow("a", &changed),
            Err(Error::Conflict)
        ));

        changed.bundle = next_revision(&flow.bundle);
        changed.bundle.workflow.revision = 1;
        assert!(matches!(
            store.publish_flow("a", &changed),
            Err(Error::Conflict)
        ));
        assert_eq!(store.agents("a").unwrap(), flow.bundle.agents);
        assert_eq!(store.teams("a").unwrap(), vec![flow.bundle.team.clone()]);
        assert_eq!(store.flow("a", id, 1).unwrap(), flow);
    }

    #[test]
    fn catalog_lists_only_the_current_format_but_can_load_historical_revisions() {
        let mut store = Store::memory().unwrap();
        let mut flow = flow_example();
        let id = flow.bundle.workflow.id.clone();
        let plain = flow.bundle.clone();
        store.publish("p", &plain).unwrap();
        flow.bundle.workflow.revision = 2;
        store.publish_flow("p", &flow).unwrap();
        assert!(store.bundles("p").unwrap().is_empty());
        assert_eq!(store.flows("p").unwrap(), vec![flow.clone()]);
        assert_eq!(store.bundle("p", &id, 1).unwrap(), plain);

        let mut replacement = plain;
        replacement.workflow.revision = 3;
        store.publish("p", &replacement).unwrap();
        assert!(store.flows("p").unwrap().is_empty());
        assert_eq!(store.bundles("p").unwrap(), vec![replacement]);
        assert_eq!(store.flow("p", &id, 2).unwrap(), flow);
    }
}
