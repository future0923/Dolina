//! Contract harness for independently built providers. The test binary has
//! to opt into the ui-test feature, a fresh profile and loopback credentials.
use super::*;
use crate::extensions::{Library, catalog};
use peregrine_plugin_api::Capability;
use peregrine_plugin_sdk::tasks::Registration;

pub struct TaskFixture {
    root: PathBuf,
    project: PathBuf,
}

impl TaskFixture {
    pub fn open(adapters: &'static [Registration]) -> Result<Self> {
        let root = extensions::root().canonicalize().map_err(extensions::err)?;
        if !root.starts_with("/private/tmp")
            || !root.join("isolated-test").is_file()
            || model_config::Paths::detect().keychain
            || std::env::var("PEREGRINE_NO_KEYCHAIN").as_deref() != Ok("1")
        {
            return Err("expected isolated task fixture".into());
        }
        let project = root.join("project");
        fs::create_dir_all(&project).map_err(extensions::err)?;
        if project.canonicalize().map_err(extensions::err)? != project {
            return Err("invalid fixture project".into());
        }
        native::install(adapters);
        store(&root.join("projects.json"), &json!([[project, {}]]))?;
        Ok(Self { root, project })
    }
    pub fn install(&self, package: &Path, network: bool, views: &[&str]) -> Result<()> {
        let mut draft = catalog::plugin_source(
            package
                .canonicalize()
                .map_err(extensions::err)?
                .to_str()
                .ok_or("bad package")?,
        )?;
        catalog::prepare_worker_review(&self.root, &mut draft)?;
        let checked = network.then_some(Capability::Network).into_iter().collect();
        catalog::install_reviewed_worker(
            &self.root,
            draft,
            catalog::WorkerConsent {
                checked,
                sidebar: views.iter().map(|id| id.to_string()).collect(),
                ..Default::default()
            },
        )
    }
    fn target(&self, view: &str) -> Result<Target> {
        let mut matches = pages::available(&self.root, Some(&self.project))
            .into_iter()
            .filter(|t| t.view.id == view && t.view.surface == Surface::TaskSource);
        let target = matches.next().ok_or("task source unavailable")?;
        if matches.next().is_some() {
            return Err("ambiguous task source".into());
        }
        Ok(target)
    }
    fn checked(&self, view: &str) -> Result<(Target, Config)> {
        let t = self.target(view)?;
        let c = config(&t, &self.project)
            .filter(isolated_credentials)
            .ok_or("not connected to loopback")?;
        Ok((t, c))
    }
    pub fn enable(&self, plugin: &str, view: &str, on: bool) -> Result<()> {
        let saved = Library::load(&self.root)?
            .plugins
            .into_iter()
            .find(|p| p.id == plugin)
            .ok_or("missing plugin")?;
        let v = saved
            .worker
            .as_ref()
            .ok_or("missing provider")?
            .manifest
            .contributes
            .views
            .iter()
            .find(|v| v.id == view)
            .ok_or("missing source")?;
        catalog::set_worker_page(&self.root, &saved, v, on)
    }
    pub fn connect(&self, view: &str, settings: Value, secret: &str) -> Result<usize> {
        let cfg: Config = serde_json::from_value(settings).map_err(extensions::err)?;
        if !isolated_credentials(&cfg) {
            return Err("expected a local mock".into());
        }
        Ok(connect(
            &self.target(view)?,
            &self.project,
            cfg,
            secret.to_owned(),
            true,
        )?
        .tasks
        .len())
    }
    pub fn revision(&self, view: &str) -> Result<(String, bool)> {
        let (t, c) = self.checked(view)?;
        if confirm_each(&t.view) {
            let raw: Config = read(
                &directory(&t, &self.project)?.join("connection.json"),
                65536,
            )
            .ok_or("missing stored connection")?;
            assert!(!raw.allow_write && raw.write_id.is_empty());
        }
        Ok((c.revision, native::binding(&t)?.is_some()))
    }
    pub fn disconnect(&self, view: &str) -> Result<()> {
        let (t, c) = self.checked(view)?;
        disconnect(&t, &self.project, &c.revision)
    }
    pub fn detail(&self, view: &str, kind: &str, id: &str) -> Result<Value> {
        let (t, c) = self.checked(view)?;
        let kind = serde_json::from_value(json!(kind)).map_err(extensions::err)?;
        let task = detail_by_id(&t, &self.project, &c.revision, kind, id)?;
        let loaded = images(&t, &self.project, &c.revision, &task, false)
            .into_iter()
            .flatten()
            .count();
        Ok(json!({"task":task,"loaded":loaded}))
    }
    pub fn agent(&self, view: &str, name: &str, args: Value) -> Result<Value> {
        let (t, cfg) = self.checked(view)?;
        let source = AgentSource {
            grant: TaskGrant::issued(&t, cfg.revision),
            root: self.root.clone(),
            project: self.project.clone(),
            plugin: t.plugin,
            view: view.into(),
            provider: t.view.title.clone(),
            node: None,
            keychain: false,
            proposal_path: Some(self.root.join("fixture-proposal.json")),
        };
        if !source.tools().iter().any(|tool| tool["name"] == name) {
            return Err("tool not offered".into());
        }
        source.call(name, &args)
    }
    fn take_draft(&self, view: &str) -> Result<(Target, Card)> {
        let (t, c) = self.checked(view)?;
        let proposal: Proposal =
            read(&self.root.join("fixture-proposal.json"), 160 * 1024).ok_or("missing proposal")?;
        if proposal.link.revision != c.revision || proposal.link.source != view {
            return Err("stale proposal".into());
        }
        fs::remove_file(self.root.join("fixture-proposal.json")).map_err(extensions::err)?;
        let (resolution, build) = defaults(&t);
        let card = Card {
            anchor: 0,
            answer_digest: answer_digest("fixture"),
            link: proposal.link,
            note: proposal.note,
            decision: Decision::Ask,
            operation: proposal.operation,
            fields: proposal.fields,
            resolution,
            build,
            duplicate: String::new(),
            feedback: String::new(),
        };
        Ok((t, card))
    }

    /// Replay a local two-message file with no external provider identifier.
    /// Only the actual desktop can confirm the resulting draft.
    pub fn stage_draft(&self, view: &str, title: &str, answer: &str) -> Result<()> {
        use agent_core::{ConversationMeta, ConversationStore, NativeResume};
        let (_, mut card) = self.take_draft(view)?;
        let store = ConversationStore::new(&self.root);
        let at = agent_core::now_ms();
        let mut meta = ConversationMeta::new(
            title.into(),
            self.project.clone(),
            self.project.clone(),
            "pi".into(),
            at,
        );
        let file = self.root.join(format!("{}.jsonl", meta.id));
        let rows = [
            json!({"type":"session","version":3,"id":meta.id,"cwd":self.project}),
            json!({"type":"message","id":"request","message":{
                "role":"user","content":title,"timestamp":at.saturating_sub(500)
            }}),
            json!({"type":"message","id":"answer","parentId":"request","message":{
                "role":"assistant","timestamp":at,"content":[{"type":"text","text":answer}]
            }}),
        ];
        let data = rows.map(|row| row.to_string()).join("\n") + "\n";
        extensions::write_private(&file, data.as_bytes())?;
        meta.resume = Some(NativeResume::File { path: file });
        store.create(&meta).map_err(extensions::err)?;
        card.anchor = 1;
        card.answer_digest = answer_digest(answer);
        save_card(meta.id, &card)
    }

    /// Simulate the host card click only for this isolated loopback fixture.
    pub fn confirm(&self, view: &str) -> Result<String> {
        let (t, card) = self.take_draft(view)?;
        let id = agent_core::ConversationId::new_v4();
        save_card(id, &card)?;
        let a = begin_write(id, &self.project, &t, &card, card.clone())?;
        let b = begin_write(id, &self.project, &t, &card, card.clone())?;
        let (done, _) = a.commit();
        assert!(b.commit().1.is_err());
        Ok(format!("{:?}", done.decision))
    }
}
