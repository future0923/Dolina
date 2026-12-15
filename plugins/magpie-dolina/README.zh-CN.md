# Dolina

在 Magpie 里选好模型，Dolina 的 Pi、Codex、Claude Code、OpenCode 和 Gemini CLI 就能共用这份配置。使用这些模型时无需分别登录各个智能体。

## 开始使用

1. 安装并打开一次支持统一模型的 Dolina。Windows、macOS 和 Linux 都会自动创建用户目录下的 `.dolina` 文件夹。
2. 在 Magpie 安装并启用这个插件。如果插件已安装，跳过安装步骤。使用下方 ZIP 安装方式时，无需再手动添加插件。
3. 在 Magpie 的「Agent → Dolina」打开接入并选择模型。回到 Dolina 的「设置 → 模型」，选择「跟随 Magpie」让新对话沿用这个选择。已有对话保留原来的模型，手动指定的默认模型也会保留。

Magpie 写入新目录后，运行中的 Dolina 会自动同步模型的增删、上下文长度、输出上限和图片支持。支持推理的模型会同步可用档位。可以在 Magpie 为 Dolina 指定推理强度，由网关应用。没有指定时，沿用请求中的设置。价格由 Magpie 提供，包含已知的输入、输出和缓存基础单价，实际扣费以上游账单为准。

## 数据与断开

Magpie 将本机网关地址、专用凭据、模型列表和当前选择写入用户主目录下的 `.dolina/magpie.json`。请勿分享此文件。调用模型会消耗所选上游账号的额度。

在「Agent → Dolina」关闭接入，Magpie 会恢复接入前的配置。需要卸载时，再从「插件」页移除。

## 从 ZIP 安装

先安装 Magpie，把 ZIP 完整解压到任意位置。用日常使用 Magpie 的账号运行对应的安装程序，无需管理员权限。

| 系统 | 安装方式 | 插件固定目录 |
| --- | --- | --- |
| Windows | 双击 `install.cmd` | `%USERPROFILE%\.dolina\magpie-agent-dolina` |
| macOS | 双击「安装到 Magpie.command」 | `~/.dolina/magpie-agent-dolina` |
| Linux | 在解压后的插件目录打开终端，执行 `sh ./install.sh` | `~/.dolina/magpie-agent-dolina` |

安装程序将插件复制到固定目录，再向 Magpie 注册该目录。看到「可以删除插件 ZIP 和解压目录」后，就可以删除下载的插件压缩包和解压文件夹。请保留固定目录和 Dolina 应用。

## 安装遇到问题

- **曾经手动添加过下载目录**。先在 Magpie 断开 Dolina，移除旧插件，再运行安装程序并重新接入。安装成功前保留旧目录。
- **找不到 Magpie**。可用环境变量 `MAGPIE_BIN` 指定 Magpie 可执行文件的完整路径，再运行安装程序。
- **系统限制执行脚本**。打开一次 Dolina，在「设置 → 模型 → 接入 Magpie」点击「复制插件目录」，然后在 Magpie「插件 → 添加插件」粘贴这个固定路径。请勿直接填下载目录。
- **找不到 Dolina**。确认插件已经启用，再刷新 Magpie。名称含「验收实例」的应用使用隔离配置，无法读取日常 Magpie 的接入信息。
