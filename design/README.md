# Peregrine 设计稿

[打开统一原型](./peregrine-prototype.html)。直接用浏览器打开 HTML 即可，无需编译或联网。默认进入「新对话」，待审批示例仍可从原有标签页打开。原型里的项目、会话和用量均为演示数据。

| 页面或状态 | 入口 |
| --- | --- |
| 斜杠命令（已审核，已实现并完成原生验收） | [Pi 命令列表](./peregrine-prototype.html#slash-commands-pi) · [没有匹配的命令](./peregrine-prototype.html#slash-commands-pi-empty) · [选中命令后的草稿标签](./peregrine-prototype.html#slash-command-picked) |
| Gemini CLI（已审核、已接入） | [新对话与权限](./peregrine-prototype.html#gemini-ready) · [需要登录（对话）](./peregrine-prototype.html#gemini-login) · [需要登录（设置）](./peregrine-prototype.html#gemini-settings-login) · [版本过旧（对话）](./peregrine-prototype.html#gemini-outdated) · [版本过旧（设置）](./peregrine-prototype.html#gemini-settings-outdated) |
| 自动化（已审核，已实现并完成原生验收；原型仍是演示数据） | [任务列表](./peregrine-prototype.html#automation) · [新建自动化](./peregrine-prototype.html#automation-new) · [失败的运行记录](./peregrine-prototype.html#automation-history) · [总览里的失败提醒](./peregrine-prototype.html#automation-failure) · [空状态](./peregrine-prototype.html#automation-empty) |
| 本批功能（已审核） | [统一审核入口](./peregrine-prototype.html#next-review) · [截图直贴](./peregrine-prototype.html#next-paste) · [重命名和归档](./peregrine-prototype.html#next-rename) · [正文搜索](./peregrine-prototype.html#next-search) · [恢复未发送队列](./peregrine-prototype.html#next-recover) · [异常任务](./peregrine-prototype.html#next-failure) · [Codex 分叉](./peregrine-prototype.html#next-fork) · [侧栏筛选](./peregrine-prototype.html#next-filter) · [快捷键](./peregrine-prototype.html#next-shortcuts) · [交接边界](./peregrine-prototype.html#next-handoff) |
| 审批或提问时的交接入口（已审核） | [输入区卡片右下角「交给其他 Agent…」](./peregrine-prototype.html#next-handoff-entry) |
| 设置 → 模型（已审核，已实现并原生验收） | [供应商与账号](./peregrine-prototype.html#settings-models) · [添加供应商](./peregrine-prototype.html#settings-models-add) · [测试成功](./peregrine-prototype.html#settings-models-add-found) · [测试失败](./peregrine-prototype.html#settings-models-add-error) · [编辑供应商](./peregrine-prototype.html#settings-models-edit) · [编辑模型](./peregrine-prototype.html#settings-models-model) · [删除确认](./peregrine-prototype.html#settings-models-delete) · [新对话默认](./peregrine-prototype.html#settings-models-default) · [magpie 连不上](./peregrine-prototype.html#settings-models-offline) · [没有供应商](./peregrine-prototype.html#settings-models-empty) · [Codex 需登录](./peregrine-prototype.html#settings-models-unavailable) |
| 左侧项目与会话 | [项目列表](./peregrine-prototype.html#sidebar) · [空状态](./peregrine-prototype.html#sidebar-empty) |
| 新建、编辑项目 | [新建并选目录](./peregrine-prototype.html#project-add) · [编辑项目](./peregrine-prototype.html#project-edit) |
| 跨目录文件引用 | [输入 @ 的文件列表](./peregrine-prototype.html#mention) · [行内文件标签（亮）](./peregrine-prototype.html?theme=light#mention-inline) · [两个同名文件（暗）](./peregrine-prototype.html?theme=dark#mention-inline-dupe) |
| Codex 第三阶段改稿（已审核，已实现） | [权限模式](./peregrine-prototype.html#agent-modes) · [命令审批](./peregrine-prototype.html#codex-approval) · [支持会话内许可时](./peregrine-prototype.html#codex-approval-session) · [文件修改](./peregrine-prototype.html#codex-file-approval) · [额外权限](./peregrine-prototype.html#codex-permission-approval) |
| OpenCode 第四阶段（已审核） | [需要登录（对话）](./peregrine-prototype.html#opencode-login) · [需要登录（设置）](./peregrine-prototype.html#agents-login) · [版本过旧（对话）](./peregrine-prototype.html#opencode-outdated) · [版本过旧（设置）](./peregrine-prototype.html#agents-outdated) · [斜杠命令列表](./peregrine-prototype.html#slash-commands) · [计划进度条](./peregrine-prototype.html#plan-bar) |
| 总览与主题 | [总览](./peregrine-prototype.html#overview) · [亮色总览](./peregrine-prototype.html?theme=light#overview) |
| 对话分屏、模型和用量 | [分屏](./peregrine-prototype.html#split) · [模型选择](./peregrine-prototype.html#model-picker) · [固定底栏与上下文详情](./peregrine-prototype.html#status-aligned) |
| 语音输入（已审核） | [权限说明](./peregrine-prototype.html#voice-permission) · [录音](./peregrine-prototype.html#voice-recording) · [权限拒绝](./peregrine-prototype.html#voice-denied) · [失败](./peregrine-prototype.html#voice-failed) |
| 附件分类展示（已审核） | [输入框里的附件](./peregrine-prototype.html#attachments-review) · [图片放大](./peregrine-prototype.html#attachments-preview) · [视频预览](./peregrine-prototype.html#attachments-video) · [文本预览](./peregrine-prototype.html#attachments-text) · [已发送的消息](./peregrine-prototype.html#attachments-sent) · [模型不读图片](./peregrine-prototype.html#attachments-unsupported) |
| 提交与 AI 生成说明（已审核） | [默认只在本地提交](./peregrine-prototype.html#commit-safety-review) · [AI 生成说明](./peregrine-prototype.html#commit-ai) · [生成失败](./peregrine-prototype.html#commit-ai-failed) |

此 HTML 是唯一设计稿。也可以在原型里点击对话输入框底部的模型按钮打开选择器。原型只用于设计和验收，应用继续使用 Rust + GPUI。
