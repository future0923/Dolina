---
name: peregrine-plugin-author
description: Build or edit a plugin that runs in the Peregrine editor, including its peregrine-plugin.json, Worker SDK command or hook, file packaging, local tests, and capability declarations. Not for building Codex plugins or configuring an unrelated MCP server.
---

# Build a Peregrine plugin

- Choose **declarative** when skills, MCP declarations, menus, settings or prompt templates are enough. Start from [Release Kit](../../../examples/plugins/release-kit/peregrine-plugin.json) and its [schema](../../../docs/schemas/peregrine-plugin-v1.json). A declarative command fills a draft; it doesn't run arbitrary code.
- Choose **Worker** for a JavaScript command or an observation-only `prompt.before`. Read the [Worker guide](../../../docs/PLUGIN_WORKER_DEV.md), use the [Worker manifest schema](../../../sdk/typescript/worker-manifest.schema.json), and start from `node script/peregrine-plugin.mjs new <new-dir> <namespace.plugin>`. For a working command and hook, see [Local Counter](../../../examples/plugins/trusted-worker/main.mjs).
- For a **sidebar page**, use the [M4 UI protocol](../../../docs/PLUGIN_UI_M4.md) and [Project Board](../../../examples/plugins/project-board/main.mjs). `^1.4` supports desktop installation from an explicit local folder, with individual page approval. Return a semantic tree, keeping navigation, project scope, and approval handling out of plugin code. CLI `run … view` is available for testing without installation.
- For a **composer button or attachment source**, use [Worker API ^1.6](../../../docs/PLUGIN_UI_M4.md#第五批输入框入口) and the [screenshot example](../../../examples/plugins/screenshot/). Declare the entry separately from pages and only return draft content.

For a Worker:

1. Keep the package self-contained. The `.mjs` entry and manifest are implicit; list any local modules and assets it needs in `files`. Request only the host capabilities actually used. Use `await host.has(method)` for optional paths; do not substitute direct OS APIs to work around a refused capability.
2. Use the SDK's `serve` to bind declared command IDs and hooks. Hooks may observe typed text, not alter, block or resend it. Keep stdout for the protocol. Existing app installs must be reviewed again after source changes; the watcher is not the installed plugin.
3. `validate` before execution. Run `run` or `watch` with `--trust-local-code` only for approved local code; exercise an allowed path and a missing/disabled permission with synthetic data. `watch` refuses changed capabilities or hook declarations until the developer reviews them and restarts it. Don't grant permissions, install in the user's active project, or publish unless separately asked.
4. Pack to a new `.tar`, extract it into a temporary directory, and run the extracted copy if the workflow calls for a distributable artifact. Check the archive contains the imported files and no secrets or development state. Report separately what ran on the CLI and what was actually installed and tested in the app.
