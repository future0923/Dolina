# Dolina

Choose a model in Magpie and use it in Dolina with Pi, Codex, Claude Code, OpenCode or Gemini CLI. You can use these models without signing in to each agent separately.

## Get started

1. Install a Dolina build with unified model support and open it once. On Windows, macOS and Linux this creates the `.dolina` directory in your home folder.
2. Install and enable this plugin in Magpie. Skip this step if it is already installed. The ZIP installers below also register the plugin.
3. In Magpie, open **Agent → Dolina**, turn on the connection and choose a model. In Dolina, open **设置 → 模型** and select **跟随 Magpie** to follow that choice for new conversations. Existing conversations keep their model. You can also pin a different default.

While Dolina is running, it picks up Magpie's catalog updates automatically. These include added and removed models, context and output limits, image support and available reasoning levels. To override reasoning effort, choose a level for Dolina in Magpie. Its gateway applies that setting. Leave it unset to use the request's own setting. Magpie supplies base input, output and cache rates when known. Your provider determines the actual charge.

## Data and disconnection

Magpie writes the local gateway address, a dedicated credential, the model catalog and the current selection to `.dolina/magpie.json` in your home directory. Keep this file private. Requests consume the selected provider's quota.

Turn off the connection under **Agent → Dolina** to restore the previous configuration. To uninstall, then remove the plugin from **Plugins**.

## Installing from a ZIP

Extract the whole ZIP and run the installer as the same user who runs Magpie. No administrator privileges are needed.

| System | Installer | Permanent directory |
| --- | --- | --- |
| Windows | Double-click `install.cmd` | `%USERPROFILE%\.dolina\magpie-agent-dolina` |
| macOS | Double-click `安装到 Magpie.command` | `~/.dolina/magpie-agent-dolina` |
| Linux | Run `sh ./install.sh` in the extracted directory | `~/.dolina/magpie-agent-dolina` |

After successful installation, you can delete the ZIP and extracted download. Keep the permanent directory and Dolina itself.

## Troubleshooting

- **Previously registered a download folder?** Disconnect Dolina in Magpie and remove the old plugin before running the installer. Keep the old folder until the new installation succeeds.
- **Magpie missing?** Set `MAGPIE_BIN` to the full path of the Magpie executable and run the installer again.
- **Scripts blocked?** Open Dolina and use **设置 → 模型 → 接入 Magpie → 复制插件目录**. Paste that permanent path in **Plugins → Add plugin** in Magpie.
- **Dolina missing?** Open Dolina once, check that the plugin is enabled and refresh Magpie. Acceptance builds use a separate profile.
