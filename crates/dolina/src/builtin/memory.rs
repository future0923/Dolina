use std::time::Duration;

use gpui_kit::assets::IconName;

use crate::extensions::{BridgeTarget, Library, Result, distill, memory};
use crate::plugins::{
    AgentContext, Card, Contribution, Conversation, Ctx, Decision, Job, Manifest, Moment, OnError,
    Prompt, Scope, Server, Switch, Tint, Turn,
};
use crate::settings::SettingsTab;

pub(super) const PAGE: crate::plugins::settings_pages::Page = crate::plugins::settings_pages::Page {
    tab: SettingsTab::Memory,
    render: crate::extensions::settings::memory_page,
};

pub(super) static MANIFEST: Manifest = Manifest {
    id: "dolina.memory",
    name: "记忆",
    api: "^1",
    requires: &[],
    provides: &["memory"],
    apply,
    card: Card {
        icon: IconName::Brain,
        tint: Tint::Green,
        about: "跨对话记住你的偏好、规则和事实。说「记住：…」当场保存，其余在回答结束后提炼。",
        off_about: Some(
            "已关闭：新对话不带记忆，「记住：」不再保存，也不再提炼。已存的记忆都还在，重新打开就能接着用。",
        ),
        points: &[
            (
                "agentContext",
                "注入对话",
                "开场带上已记住的内容和 dolina-memory 工具",
            ),
            (
                "prompt.before",
                "发送前",
                "消息以「记住：」开头时当场保存，消息照常发出",
            ),
            (
                "turn.end",
                "回答结束后",
                "空闲 10 分钟后提炼候选记忆；这期间再发消息就取消",
            ),
            ("session.archive", "归档时", "立刻提炼一次"),
            ("backgroundTasks", "后台任务", "每 30 秒备份，每天整理一次"),
        ],
        switch: Switch::Setting {
            on: |library| library.memory,
            flip: |library| library.memory = !library.memory,
            kept: "已存的记忆都还在",
        },
        settings: Some((SettingsTab::Memory, "记忆设置")),
        check: None,
    },
};

const FIRST: Duration = Duration::from_secs(3);
const PERIOD: Duration = Duration::from_secs(30);
/// How long a finished conversation waits before it is distilled, so a
/// quick follow-up doesn't distill half a discussion.
const QUIET: Duration = Duration::from_secs(600);
const PREFIXES: [&str; 4] = ["记住：", "记住:", "请记住：", "请记住:"];
/// Sent with the prompt so the agent doesn't save the same memory again.
const SAVED_NOTE: &str =
    "Dolina 已把这条「记住：」存为当前项目的记忆，不需要再调用 memory_save。";

fn apply(ctx: &mut Ctx) -> Result<()> {
    ctx.agent_context(Memory);
    ctx.before_prompt(OnError::Pass, remember);
    ctx.on_turn(Moment::TurnEnd, |turn| distill_later(turn, QUIET));
    ctx.on_turn(Moment::Archive, |turn| distill_later(turn, Duration::ZERO));
    ctx.every("backup", FIRST, PERIOD, |root| {
        if let Err(error) = distill::backup(root) {
            log::debug!("skipping memory backup: {error}");
        }
    });
    ctx.every("tidy", FIRST, PERIOD, |root| {
        if let Err(error) = memory::daily(root) {
            log::debug!("skipping memory tidy: {error}");
        }
    });
    Ok(())
}

/// 「记住：……」 saves the rest as a project memory; the prompt is still sent.
fn remember(prompt: &Prompt) -> Result<Decision> {
    let conversation = &prompt.conversation;
    let Some(body) = PREFIXES
        .into_iter()
        .find_map(|prefix| prompt.text.trim().strip_prefix(prefix))
        .map(str::trim)
        .filter(|body| !body.is_empty())
    else {
        return Ok(Decision::Pass);
    };
    if conversation.group || conversation.overrides.memory_off {
        return Ok(Decision::Pass);
    }
    let library = Library::load(&conversation.root)?;
    if !library.memory
        || crate::extensions::memory_provider(
            &conversation.root,
            &library,
            &conversation.project,
            &conversation.agent,
            conversation.group,
            &conversation.overrides,
        )
    {
        return Ok(Decision::Pass);
    }
    let input = memory::Input {
        text: Some(body.to_owned()),
        scope: Some(memory::MemoryScope::project(&conversation.project)),
        ..memory::Input::default()
    };
    let source = memory::Source {
        agent: conversation.agent.clone(),
        session: conversation.id.clone().unwrap_or_default(),
        dir: conversation.project.display().to_string(),
        ..memory::Source::default()
    };
    let saved = memory::save(&conversation.root, input, memory::FROM_USER, Some(source));
    Ok(match saved {
        Ok(_) => Decision::Done {
            notice: "已记住，范围为当前项目".into(),
            note: SAVED_NOTE.into(),
        },
        Err(error) => Decision::Deny(format!("保存记忆失败：{error}")),
    })
}

fn distill_later(turn: &Turn, delay: Duration) -> Result<Option<Job>> {
    let Conversation {
        root,
        project,
        id,
        group,
        linked,
        automation,
        overrides,
        ..
    } = &turn.conversation;
    let Some(id) = id else { return Ok(None) };
    if *group || *linked || *automation || overrides.memory_off {
        return Ok(None);
    }
    let library = Library::load(root)?;
    if !library.memory
        || library.distill.is_none()
        || crate::extensions::memory_provider(root, &library, project, &turn.conversation.agent, *group, overrides)
    {
        return Ok(None);
    }
    let user = distill::excerpts(&turn.user);
    if user.is_empty() {
        return Ok(None);
    }
    let root = root.clone();
    let snapshot = distill::Snapshot {
        id: id.clone(),
        project: project.clone(),
        agent: turn.conversation.agent.clone(),
        user,
    };
    Ok(Some(Job::new(delay, move || {
        if let Err(error) = distill::run(&root, snapshot) {
            log::debug!("memory distillation skipped: {error}");
        }
    })))
}

struct Memory;

impl AgentContext for Memory {
    fn contribute(&self, scope: &Scope<'_>, out: &mut Contribution) -> Result<()> {
        if !scope.library.memory || scope.overrides.memory_off || scope.external_memory {
            return Ok(());
        }
        if scope.library.memory_digest {
            out.instructions
                .extend(memory::digest(scope.root, Some(scope.project), Some(scope.agent))?);
        }
        let root = scope.root.to_owned();
        let project = scope.project.to_owned();
        let agent = scope.agent.to_owned();
        let read_only = scope.read_only;
        out.servers.push(Server {
            name: "dolina-memory".into(),
            gated: false,
            target: Box::new(move |_| {
                Ok(BridgeTarget::Memory {
                    extra: Vec::new(),
                    root,
                    project,
                    agent,
                    read_only,
                })
            }),
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::extensions::{Overrides, resolve};
    use crate::plugins::{self, Outcome};

    fn servers(root: &std::path::Path, project: &std::path::Path) -> (Vec<String>, Option<String>) {
        let (set, _stage) = resolve(
            root,
            project,
            "pi",
            false,
            false,
            &Overrides::default(),
            "memory-test", &[]
        )
        .unwrap();
        (
            set.mcp.iter().map(|server| server.name.clone()).collect(),
            set.instructions,
        )
    }

    fn has(names: &[String], server: &str) -> bool {
        names.iter().any(|name| name == server)
    }

    fn add_memory_service(root: &Path) {
        Library::update(root, |library| {
            library.add_mcp(
                "memory",
                crate::extensions::Transport::Stdio { argv: vec!["/usr/bin/true".into()] },
            )?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn turning_the_plugin_off_drops_memory_from_new_conversations() {
        let root = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        assert!(has(&servers(root.path(), project.path()).0, "dolina-memory"));

        std::fs::write(
            root.path().join("plugins.json"),
            r#"{"v":1,"builtin":{"dolina.memory":{"enabled":false}}}"#,
        )
        .unwrap();
        let (names, instructions) = servers(root.path(), project.path());
        assert!(!has(&names, "dolina-memory"));
        assert_eq!(instructions, None);

        std::fs::write(root.path().join("plugins.json"), r#"{"v":1,"builtin":{}}"#).unwrap();
        assert!(has(&servers(root.path(), project.path()).0, "dolina-memory"));
    }

    #[test]
    fn an_external_memory_service_takes_over_the_whole_scope() {
        let root = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        memory::save(
            root.path(),
            memory::Input { text: Some("以后都用 pnpm".into()), ..Default::default() },
            memory::FROM_USER,
            None,
        )
        .unwrap();
        let (names, instructions) = servers(root.path(), project.path());
        assert!(has(&names, "dolina-memory"));
        assert!(instructions.is_some(), "the built-in memory is in the conversation");

        add_memory_service(root.path());
        let (names, instructions) = servers(root.path(), project.path());
        assert!(has(&names, "dolina") && !has(&names, "dolina-memory"), "the merged server carries the service");
        assert_eq!(instructions, None, "the built-in digest steps aside when merged");
        crate::extensions::Library::update(root.path(), |library| { library.merge_mcp = false; Ok(()) }).unwrap();
        let (names, instructions) = servers(root.path(), project.path());
        assert!(has(&names, "memory"), "the service is what the agent gets");
        assert!(!has(&names, "dolina-memory"), "the built-in server steps aside");
        assert_eq!(instructions, None, "the built-in digest steps aside too");

        let saved = memory::memories(root.path()).unwrap().len();
        let outcome = send(root.path(), project.path(), "记住：别用 npm");
        assert!(outcome.notices.is_empty(), "「记住：」 no longer writes built-in memory");
        assert_eq!(memory::memories(root.path()).unwrap().len(), saved);
        assert!(
            distill_jobs(root.path(), project.path(), Moment::TurnEnd).is_empty(),
            "distillation no longer writes built-in memory"
        );

        Library::update(root.path(), |library| {
            library.mcp[0].on = false;
            Ok(())
        })
        .unwrap();
        let (names, instructions) = servers(root.path(), project.path());
        assert!(has(&names, "dolina-memory"));
        assert!(instructions.is_some(), "turning the service off returns to the built-in one");
        let outcome = send(root.path(), project.path(), "记住：别用 npm");
        assert_eq!(outcome.notices, ["已记住，范围为当前项目"]);
    }

    #[test]
    fn a_memory_service_out_of_scope_or_for_another_agent_does_not_take_over() {
        let root = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        add_memory_service(root.path());
        Library::update(root.path(), |library| {
            library.mcp[0].scope = crate::extensions::Scope::Project { root: other.path().into() };
            Ok(())
        })
        .unwrap();
        assert!(has(&servers(root.path(), project.path()).0, "dolina-memory"));

        Library::update(root.path(), |library| {
            library.mcp[0].scope = crate::extensions::Scope::All;
            library.mcp[0].options.agents = Some(["claude".to_owned()].into());
            Ok(())
        })
        .unwrap();
        assert!(has(&servers(root.path(), project.path()).0, "dolina-memory"));
    }

    #[test]
    fn memory_off_hides_every_provider() {
        let root = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        add_memory_service(root.path());
        let mut overrides = Overrides::default();
        overrides.memory_off = true;
        let (set, _stage) = resolve(
            root.path(),
            project.path(),
            "pi",
            false,
            false,
            &overrides,
            "memory-test", &[]
        )
        .unwrap();
        let names = set.mcp.iter().map(|server| server.name.as_str()).collect::<Vec<_>>();
        assert!(!names.contains(&"memory"));
        assert!(!names.contains(&"dolina-memory"));
    }

    #[test]
    fn a_second_memory_provider_is_refused() {
        let root = tempfile::tempdir().unwrap();
        Library::update(root.path(), |library| {
            library.add_mcp(
                "memory",
                crate::extensions::Transport::Stdio { argv: vec!["/usr/bin/true".into()] },
            )?;
            assert!(library
                .add_mcp(
                    "memory",
                    crate::extensions::Transport::Stdio { argv: vec!["/usr/bin/true".into()] },
                )
                .is_err());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn the_example_plugin_provides_a_memory_service_that_takes_over() {
        use crate::extensions::catalog;

        let root = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let example = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/plugins/memory-service");
        catalog::install_plugin(root.path(), catalog::read_plugin(&example).unwrap()).unwrap();
        let (names, _) = servers(root.path(), project.path());
        assert!(has(&names, "dolina") && !has(&names, "dolina-memory"), "the merged server carries the plugin's service");
        crate::extensions::Library::update(root.path(), |library| { library.merge_mcp = false; Ok(()) }).unwrap();
        let (names, instructions) = servers(root.path(), project.path());
        assert!(has(&names, "memory"), "the plugin's declared service is in the conversation");
        assert!(!has(&names, "dolina-memory"), "the built-in server steps aside");
        assert_eq!(instructions, None, "the built-in digest steps aside too");
    }

    fn conversation(root: &Path, project: &Path) -> Conversation {
        Conversation {
            root: root.to_owned(),
            project: project.to_owned(),
            id: Some("c1".into()),
            ..Default::default()
        }
    }

    fn send(root: &Path, project: &Path, text: &str) -> Outcome {
        plugins::before_prompt(Prompt {
            conversation: conversation(root, project),
            text: text.into(),
        })
    }

    fn distill_jobs(root: &Path, project: &Path, moment: Moment) -> Vec<Duration> {
        plugins::after_turn(Turn {
            conversation: conversation(root, project),
            moment,
            user: vec!["以后都用 pnpm".into()],
        })
        .into_iter()
        .map(|job| job.delay)
        .collect()
    }

    #[test]
    #[ignore = "requires an isolated provider profile for a real model request"]
    fn real_m1_idle_memory_distillation_keeps_confirmable_quotes() {
        let _ = env_logger::builder().is_test(true).try_init();
        let root = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let provider = std::env::var("DOLINA_M1_DISTILL_PROVIDER").unwrap();
        let model = std::env::var("DOLINA_M1_DISTILL_MODEL").unwrap();
        let pi_home = std::path::PathBuf::from(std::env::var_os("PI_CODING_AGENT_DIR").unwrap())
            .canonicalize().unwrap();
        assert!(pi_home.starts_with(std::env::temp_dir().canonicalize().unwrap())
            || pi_home.starts_with("/private/tmp"));
        let settings = distill::configure(&provider, &model).unwrap();
        Library::update(root.path(), |library| {
            library.distill = Some(settings);
            Ok(())
        }).unwrap();
        let messages = vec![
            "我主要写 Rust 和 Java，平时是独立开发。".into(),
            "不管在哪个项目，我都希望你用中文回复，先告诉我结论。".into(),
        ];
        let project = project.path().canonicalize().unwrap();
        let turn = |group| {
            let mut conversation = conversation(root.path(), &project);
            conversation.group = group;
            Turn { conversation, moment: Moment::TurnEnd, user: messages.clone() }
        };
        assert!(plugins::after_turn(turn(true)).is_empty());
        let mut jobs = plugins::after_turn(turn(false));
        assert_eq!(jobs.len(), 1);
        let job = jobs.pop().unwrap();
        assert_eq!(job.delay, QUIET);
        job.run();
        let memories = memory::memories(root.path()).unwrap();
        assert!(!memories.is_empty(), "real model did not produce a verifiable candidate");
        assert!(memories.iter().all(|item| {
            item.status == memory::MemoryStatus::Candidate
                && item.sources.iter().any(|source| messages.iter().any(|message| message.contains(&source.quote)))
        }));
        assert!(memory::digest(root.path(), Some(&project), None).unwrap().is_none());
        plugins::after_turn(turn(false)).pop().unwrap().run();
        assert_eq!(memory::memories(root.path()).unwrap().len(), memories.len());
        println!("{provider}/{model}: {} verifiable candidates; none recalled before confirmation", memories.len());
    }

    #[test]
    fn remembering_and_distilling_follow_the_plugin_switch() {
        let root = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        Library::update(root.path(), |library| {
            library.distill = Some(distill::Settings {
                provider: "p".into(),
                model: "m".into(),
                endpoint: "http://127.0.0.1:9".into(),
            });
            Ok(())
        })
        .unwrap();

        let outcome = send(root.path(), project.path(), "记住：以后都用 pnpm");
        assert_eq!(outcome.notices, ["已记住，范围为当前项目"]);
        assert_eq!(outcome.notes, [SAVED_NOTE], "the agent is told it is saved");
        assert_eq!(
            outcome.text, "记住：以后都用 pnpm",
            "the prompt is still sent"
        );
        let saved = memory::memories(root.path()).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].origin, memory::FROM_USER);
        assert_eq!(saved[0].scope, memory::MemoryScope::project(project.path()));
        send(root.path(), project.path(), "记住：以后都用 PNPM。");
        assert_eq!(memory::memories(root.path()).unwrap().len(), 1, "the same text merges");
        assert_eq!(
            distill_jobs(root.path(), project.path(), Moment::TurnEnd),
            [QUIET]
        );
        assert_eq!(
            distill_jobs(root.path(), project.path(), Moment::Archive),
            [Duration::ZERO]
        );

        std::fs::write(
            root.path().join("plugins.json"),
            r#"{"v":1,"builtin":{"dolina.memory":{"enabled":false}}}"#,
        )
        .unwrap();
        let outcome = send(root.path(), project.path(), "记住：别用 npm");
        assert!(outcome.notices.is_empty());
        assert_eq!(memory::memories(root.path()).unwrap().len(), 1);
        assert!(!plugins::listens(root.path(), Moment::TurnEnd));
        assert!(distill_jobs(root.path(), project.path(), Moment::TurnEnd).is_empty());
    }

    #[test]
    fn excerpts_skip_secrets_and_keep_the_newest_messages() {
        let mut user = vec!["第一条".to_owned(), "我的密码是 hunter2".to_owned()];
        user.extend((0..30).map(|index| format!("消息 {index}")));
        let picked = distill::excerpts(&user);
        assert_eq!(picked.len(), 20);
        assert_eq!(picked.first().unwrap(), "消息 10");
        assert_eq!(picked.last().unwrap(), "消息 29");
        assert!(distill::excerpts(&["Bearer abc".into()]).is_empty());
        assert_eq!(distill::excerpts(&["长".repeat(4000)])[0].chars().count(), 1500);
    }
}
