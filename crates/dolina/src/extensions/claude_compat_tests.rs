use std::{collections::BTreeSet, fs, path::Path};

use serde_json::{Value, json};

use super::{
    Library, Plugin,
    catalog::{self, PluginDraft},
    claude_commands, claude_plugin,
};

const UPSTREAM_REV: &str = "97d48671a0c2549d39b604f82d76fbd4e73e9d6a";

fn write(dir: &Path, path: &str, content: &str) {
    let path = dir.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn package(name: &str, files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        ".claude-plugin/plugin.json",
        &json!({"name":name,"version":"1.0.0"}).to_string(),
    );
    for (path, content) in files {
        write(dir.path(), path, content);
    }
    dir
}

fn install(root: &Path, draft: PluginDraft) -> Plugin {
    let id = draft.plugin.id.clone();
    catalog::install_plugin(root, draft).unwrap_or_else(|e| panic!("{id}: {e}"));
    let plugin = Library::load(root)
        .unwrap()
        .plugins
        .into_iter()
        .find(|plugin| plugin.id == id)
        .unwrap();
    assert!(plugin.claude.imported);
    assert!(
        !plugin.claude.hooks_on,
        "{id}: hooks must be off after install"
    );
    plugin
}

fn command<'a>(plugin: &'a Plugin, name: &str) -> &'a claude_commands::Command {
    plugin
        .claude_commands
        .iter()
        .find(|command| command.name == name)
        .unwrap_or_else(|| panic!("{} lacks command {name}", plugin.id))
}

fn assert_events(plugin: &Plugin, expected: &[&str]) {
    let events: BTreeSet<_> = plugin
        .claude
        .hooks
        .iter()
        .map(|hook| hook.event.as_str())
        .collect();
    assert_eq!(events, expected.iter().copied().collect(), "{}", plugin.id);
}

fn assert_ignored(draft: &PluginDraft, value: &str) {
    assert!(
        draft.ignored.iter().any(|warning| warning.contains(value)),
        "{}: missing warning {value}: {:?}",
        draft.plugin.id,
        draft.ignored
    );
}

fn stage_with_hooks(root: &Path, plugin: &Plugin) -> Option<Value> {
    let stage_dir = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    assert!(
        claude_plugin::stage(plugin, stage_dir.path(), root, project.path(), false, super::work_context::MEMBER)
            .unwrap()
            .is_none(),
        "a hook-only package must not be staged before approval"
    );
    claude_plugin::set_hooks(root, plugin, true).unwrap();
    let approved = Library::load(root)
        .unwrap()
        .plugins
        .into_iter()
        .find(|item| item.id == plugin.id)
        .unwrap();
    claude_plugin::stage(&approved, stage_dir.path(), root, project.path(), false, super::work_context::MEMBER)
        .unwrap()
        .map(|path| {
            serde_json::from_str(
                &fs::read_to_string(path.join(".claude-plugin/plugin.json")).unwrap(),
            )
            .unwrap()
        })
}

// plugins/commit-commands/commands/{commit.md,clean_gone.md}
#[test]
fn commit_commands() {
    let dir = package(
        "commit-commands",
        &[
            (
                "commands/commit.md",
                "---\nallowed-tools: Bash(printf:*)\n---\nContext: !`printf report`\nReview.",
            ),
            ("commands/clean_gone.md", "Explain stale branches."),
        ],
    );
    let root = tempfile::tempdir().unwrap();
    let draft = catalog::read_plugin(dir.path()).unwrap();
    assert_ignored(&draft, "allowed-tools");
    let plugin = install(root.path(), draft);
    assert_eq!(command(&plugin, "clean_gone").name, "clean_gone");
    let cmd = command(&plugin, "commit");
    assert_eq!(cmd.inline, ["printf report"]);
    assert!(claude_commands::expand(root.path(), dir.path(), &plugin, cmd, "").is_err());
    let text = claude_commands::expand_with_output(
        root.path(),
        dir.path(),
        &plugin,
        cmd,
        "",
        &["report".into()],
    )
    .unwrap();
    assert_eq!(text, "Context: report\nReview.");
}

// plugins/pr-review-toolkit/{commands/review-pr.md,agents/*.md}
#[test]
fn pr_review_toolkit() {
    let dir = package(
        "pr-review-toolkit",
        &[(
            "commands/review-pr.md",
            "---\ndescription: Review PR\nargument-hint: '[scope]'\nallowed-tools: Read, Grep\n---\nAsk code-reviewer to review $ARGUMENTS.",
        )],
    );
    for name in [
        "code-reviewer",
        "silent-failure-hunter",
        "code-simplifier",
        "comment-analyzer",
        "pr-test-analyzer",
        "type-design-analyzer",
    ] {
        write(
            dir.path(),
            &format!("agents/{name}.md"),
            &format!(
                "---\nname: {name}\ndescription: Review the patch. Example: missing tests\nmodel: inherit\n---\nReview the patch.\n"
            ),
        );
    }
    let root = tempfile::tempdir().unwrap();
    let draft = catalog::read_plugin(dir.path()).unwrap();
    assert_ignored(&draft, "allowed-tools");
    let plugin = install(root.path(), draft);
    assert_eq!(plugin.claude.agents.len(), 6);
    let staged = claude_plugin::stage(&plugin, root.path(), root.path(), dir.path(), true, super::work_context::MEMBER)
        .unwrap()
        .unwrap();
    let text = fs::read_to_string(staged.join("agents/code-reviewer.md")).unwrap();
    assert!(text.contains("tools: Read, Glob, Grep"));
    assert!(
        claude_commands::expand(
            root.path(),
            dir.path(),
            &plugin,
            command(&plugin, "review-pr"),
            "tests"
        )
        .unwrap()
        .contains("review tests")
    );
}

// plugins/feature-dev/{commands/feature-dev.md,agents/code-explorer.md}
#[test]
fn feature_dev() {
    let dir = package(
        "feature-dev",
        &[
            (
                "commands/feature-dev.md",
                "Ask code-explorer to inspect $ARGUMENTS.",
            ),
            (
                "agents/code-explorer.md",
                "---\nname: code-explorer\ndescription: Explore files\ntools: Read, Grep, Glob\ncolor: yellow\n---\nInspect files.\n",
            ),
        ],
    );
    let root = tempfile::tempdir().unwrap();
    let plugin = install(root.path(), catalog::read_plugin(dir.path()).unwrap());
    let text = claude_commands::expand(
        root.path(),
        dir.path(),
        &plugin,
        command(&plugin, "feature-dev"),
        "settings",
    )
    .unwrap();
    let agents = claude_plugin::opencode(&plugin, root.path(), dir.path(), super::work_context::MEMBER).unwrap();
    assert!(text.contains("code-explorer"));
    assert_eq!(agents[0].0, "feature-dev-code-explorer");
    assert_eq!(agents[0].1["mode"], "subagent");
    for action in ["edit", "shell"] {
        assert!(
            agents[0].1["permissions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["action"] == action && entry["effect"] == "deny")
        );
    }
}

// plugins/code-modernization/{commands/modernize-preflight.md,hooks/hooks.json}
#[test]
fn code_modernization() {
    let dir = package("code-modernization", &[]);
    let doc = format!(
        "---\nargument-hint: [system] [--source <path>]\narguments: system target_stack\n---\nInspect $system for $target_stack in ${{CLAUDE_PLUGIN_ROOT}}.\n{}",
        "Sample background.\n".repeat(600)
    );
    write(dir.path(), "commands/modernize-preflight.md", &doc);
    let definition = json!([{"hooks":[{"type":"command","command":"exit 0","asyncRewake":true}]}]);
    write(
        dir.path(),
        "hooks/hooks.json",
        &json!({"hooks":{
        "UserPromptSubmit":definition, "Stop":definition, "SessionStart":definition,
        "PostToolUseFailure":definition, "StopFailure":definition,
    }, "modules":["./register.ts"]})
        .to_string(),
    );
    let root = tempfile::tempdir().unwrap();
    let draft = catalog::read_plugin(dir.path()).unwrap();
    assert_eq!(
        draft
            .ignored
            .iter()
            .filter(|note| note.contains("asyncRewake"))
            .count(),
        5
    );
    assert_ignored(&draft, "modules");
    let plugin = install(root.path(), draft);
    assert_events(&plugin, &[]);
    assert!(
        claude_commands::entries(
            &Library::load(root.path()).unwrap(),
            dir.path(),
            &Default::default()
        )
        .iter()
        .any(|entry| entry.name == "modernize-preflight"
            && entry.hint.as_deref() == Some("[system] [--source <path>]"))
    );
    let text = claude_commands::expand(
        root.path(),
        dir.path(),
        &plugin,
        command(&plugin, "modernize-preflight"),
        "ledger 'target stack'",
    )
    .unwrap();
    assert!(text.len() > 8192);
    assert!(text.contains(&format!(
        "Inspect ledger for target stack in {}",
        plugin.dir.canonicalize().unwrap().display()
    )));
}

// plugins/hookify/hooks/hooks.json
#[test]
fn hookify() {
    let hooks = json!([{"hooks":[{"type":"command","command":"exit 0","timeout":10}]}]);
    let definition = json!({"hooks":{"PreToolUse":hooks,"PostToolUse":hooks,"Stop":hooks,"UserPromptSubmit":hooks}}).to_string();
    let dir = package("hookify", &[("hooks/hooks.json", &definition)]);
    let root = tempfile::tempdir().unwrap();
    let plugin = install(root.path(), catalog::read_plugin(dir.path()).unwrap());
    assert_events(
        &plugin,
        &["PreToolUse", "PostToolUse", "Stop", "UserPromptSubmit"],
    );
    let native = stage_with_hooks(root.path(), &plugin).unwrap();
    let events = native["hooks"].as_object().unwrap();
    assert_eq!(
        events.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        ["PostToolUse", "PreToolUse", "Stop"].into_iter().collect()
    );
}

// plugins/ralph-loop/{commands/ralph-loop.md,hooks/hooks.json}
#[test]
fn ralph_loop() {
    let dir = package(
        "ralph-loop",
        &[
            (
                "commands/ralph-loop.md",
                "!`bash \"${CLAUDE_PLUGIN_ROOT}/scripts/setup-ralph-loop.sh\"`\nExplain the setup.",
            ),
            ("scripts/setup-ralph-loop.sh", "printf setup"),
            (
                "hooks/hooks.json",
                r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"exit 0"}]}]}}"#,
            ),
        ],
    );
    let root = tempfile::tempdir().unwrap();
    let plugin = install(root.path(), catalog::read_plugin(dir.path()).unwrap());
    assert!(plugin.dir.join("scripts/setup-ralph-loop.sh").is_file());
    assert!(
        command(&plugin, "ralph-loop").inline[0]
            .contains("${CLAUDE_PLUGIN_ROOT}/scripts/setup-ralph-loop.sh")
    );
    assert!(!plugin.claude.hooks[0].host_runs());
    assert!(stage_with_hooks(root.path(), &plugin).unwrap()["hooks"]["Stop"].is_array());
}

// plugins/security-guidance/hooks/hooks.json
#[test]
fn security_guidance() {
    let dir = package(
        "security-guidance",
        &[(
            "hooks/hooks.json",
            r#"{"hooks":{
        "SessionStart":[{"hooks":[{"type":"command","command":"exit 0","timeout":180}]}],
        "UserPromptSubmit":[{"hooks":[{"type":"command","command":"exit 0","holdsTools":true}]}],
        "PostToolUse":[{"matcher":"Edit|Write","hooks":[{"type":"command","command":"exit 0"}]},
          {"matcher":"Bash","hooks":[{"type":"command","command":"exit 0","if":"Bash(example *)"}]}],
        "Stop":[{"hooks":[{"type":"command","command":"exit 0","asyncRewake":true}]}]
    }}"#,
        )],
    );
    let root = tempfile::tempdir().unwrap();
    let draft = catalog::read_plugin(dir.path()).unwrap();
    for field in ["holdsTools", "if，已跳过", "asyncRewake"] {
        assert_ignored(&draft, field);
    }
    let plugin = install(root.path(), draft);
    assert_events(&plugin, &["PostToolUse", "SessionStart"]);
    let start = plugin
        .claude
        .hooks
        .iter()
        .find(|hook| hook.host_runs())
        .unwrap();
    assert_eq!(start.timeout, 180);
    let native = stage_with_hooks(root.path(), &plugin).unwrap();
    let post = native["hooks"]["PostToolUse"].as_array().unwrap();
    assert_eq!(post.len(), 1);
    assert_eq!(post[0]["matcher"], "Edit|Write");
}

// plugins/learning-output-style/{hooks/hooks.json,hooks-handlers/session-start.sh}
#[test]
fn learning_output_style() {
    let dir = package(
        "learning-output-style",
        &[
            (
                "hooks/hooks.json",
                r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"bash \"${CLAUDE_PLUGIN_ROOT}/hooks-handlers/session-start.sh\""}]}]}}"#,
            ),
            ("hooks-handlers/session-start.sh", "printf learning"),
        ],
    );
    let root = tempfile::tempdir().unwrap();
    let plugin = install(root.path(), catalog::read_plugin(dir.path()).unwrap());
    assert_events(&plugin, &["SessionStart"]);
    assert!(plugin.dir.join("hooks-handlers/session-start.sh").is_file());
    assert!(stage_with_hooks(root.path(), &plugin).is_none());
}

#[test]
#[ignore = "requires a clean local checkout of the pinned official repository"]
fn official_packages() {
    let input = std::env::var_os("DOLINA_CLAUDE_PLUGIN_FIXTURES")
        .expect("set DOLINA_CLAUDE_PLUGIN_FIXTURES to the official Git checkout");
    let repo = Path::new(&input);
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output);
        String::from_utf8(output.stdout).unwrap()
    };
    assert_eq!(git(&["rev-parse", "HEAD"]).trim(), UPSTREAM_REV);
    assert!(
        git(&[
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignored"
        ])
        .is_empty()
    );
    let root = tempfile::tempdir().unwrap();
    for (name, commands, agents, events) in [
        ("commit-commands", 3, 0, &[][..]),
        ("pr-review-toolkit", 1, 6, &[]),
        ("feature-dev", 1, 3, &[]),
        ("code-modernization", 13, 8, &[]),
        (
            "hookify",
            4,
            1,
            &["PreToolUse", "PostToolUse", "Stop", "UserPromptSubmit"],
        ),
        ("ralph-loop", 3, 0, &["Stop"]),
        ("security-guidance", 0, 0, &["PostToolUse", "SessionStart"]),
        ("learning-output-style", 0, 0, &["SessionStart"]),
    ] {
        let source = repo.join("plugins").join(name);
        let draft = catalog::read_plugin(&source).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(
            draft.plugin.claude_commands.len(),
            commands,
            "{name}: {:?}",
            draft.ignored
        );
        assert_eq!(
            draft.plugin.claude.agents.len(),
            agents,
            "{name}: {:?}",
            draft.ignored
        );
        match name {
            "commit-commands" | "pr-review-toolkit" => assert_ignored(&draft, "allowed-tools"),
            "code-modernization" => {
                for field in ["asyncRewake", "modules", "userConfig"] {
                    assert_ignored(&draft, field);
                }
            }
            "security-guidance" => {
                assert_ignored(&draft, "holdsTools");
                assert_eq!(
                    draft
                        .plugin
                        .claude
                        .hooks
                        .iter()
                        .find(|hook| hook.event == "SessionStart")
                        .unwrap()
                        .timeout,
                    180
                );
            }
            _ => {}
        }
        let plugin = install(root.path(), draft);
        assert_events(&plugin, events);
        match name {
            "commit-commands" => {
                command(&plugin, "clean_gone");
                assert!(!command(&plugin, "commit").inline.is_empty());
            }
            "feature-dev" => {
                let configs = claude_plugin::opencode(&plugin, root.path(), &source, super::work_context::MEMBER).unwrap();
                assert!(
                    configs
                        .iter()
                        .any(|(name, _)| name == "feature-dev-code-explorer")
                );
                let text = claude_commands::expand(
                    root.path(),
                    &source,
                    &plugin,
                    command(&plugin, "feature-dev"),
                    "fixture task",
                )
                .unwrap();
                assert!(text.contains("code-explorer"));
            }
            "code-modernization" => {
                let text = claude_commands::expand(
                    root.path(),
                    &source,
                    &plugin,
                    command(&plugin, "modernize-preflight"),
                    "fixture-system python",
                )
                .unwrap();
                assert!(text.len() > 8192);
                assert!(text.contains("legacy/fixture-system"));
                assert!(text.contains(plugin.dir.canonicalize().unwrap().to_str().unwrap()));
            }
            "ralph-loop" => {
                assert!(command(&plugin, "ralph-loop").inline[0].contains("setup-ralph-loop.sh"));
                assert!(plugin.dir.join("scripts/setup-ralph-loop.sh").is_file());
            }
            _ => {}
        }
        eprintln!(
            "{name}: installed ({commands} commands, {agents} agents, {} supported hook entries)",
            plugin.claude.hooks.len()
        );
    }
}
