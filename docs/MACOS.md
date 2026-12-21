# macOS 构建与语音输入验收

安装 Xcode 命令行工具和 Rust 后，在仓库根目录执行：

```sh
script/package-macos.sh
open target/Dolina.app
```

脚本默认构建 release 版本并进行本地签名。已有产物可用 `script/package-macos.sh target/debug/dolina target/Dolina.app` 打包。
直接运行 Cargo 产物可以使用其他功能，但不会申请录音权限。

## 用主窗口里的 Agent 验收当前代码

在仓库根目录运行 `script/run-acceptance-macos.sh`。它会退出上一份专用验收实例，构建当前代码，再打开「Dolina 验收实例」。`script/package-macos.sh --acceptance` 默认把应用放在 `~/Library/Application Support/Dolina Acceptance/<仓库路径摘要>/`，最后一行输出应用路径。测试用的主目录、项目、会话和设置保存在应用旁的 `dolina-profile`，重新构建时保留。这样即使仓库在「文稿」中，验收实例也不必访问仓库来初始化自己的数据。旧的 `target/acceptance/dolina-profile` 保留在原处，不自动导入。验收实例关闭 Dolina 的登录钥匙串读写。

本机构建的正式应用和验收包都默认优先使用本机的 Apple Development 证书，找不到时使用临时签名。临时签名每次构建都会变化，macOS 会把升级后的应用当成新应用，重新询问「文稿」等文件夹权限，插件服务会一直等这个弹框，表现为连接超时。可用 `DOLINA_LOCAL_CODESIGN_IDENTITY` 指定证书指纹，或设为 `-` 使用临时签名。显式指定的发布签名仍然优先。

正式应用使用 `~/Library/Application Support/Dolina` 和独立的钥匙串服务。首次启动不会迁移旧应用的数据，也不会扫描已有的 Pi 会话。只有显式设置 `DOLINA_IMPORT_PI_HISTORY=1` 启动时才会导入 Pi 会话索引。Magpie 使用 `~/.dolina/magpie.json`，其插件固定安装在 `~/.dolina/magpie-agent-dolina`。

在使用新版电脑控制插件的**主窗口**新建单聊，发送「用电脑控制打开验收实例，点击新对话输入框，填入『输入测试』并保留草稿」。主窗口会按现有的应用授权设置询问是否允许操作「Dolina 验收实例」。选择「仅本次允许」即可观察输入。主窗口中的「停止控制」仍可随时中断操作。

## 验收

1. 在草稿里输入一段文字，把光标移到中间，点击麦克风。首次点击「继续」后，按 macOS 提示允许麦克风和语音识别。若之前拒绝，可在「系统设置 → 隐私与安全性」中分别开启两项权限。
2. 说一句短句后点击「完成」。转写应插到原光标处，前后文字保留，消息不自动发送。
3. 再次录音并按 Esc，或在转写时点击「取消」。草稿保持不变。
4. 若系统首选语言不支持端侧识别，显示失败状态，不回退到云端。录音最多等待 60 秒，转写最多等待 15 秒。

语音由 Apple Speech 在设备上处理，不调用聊天模型，不把录音写入会话或文件。
带 `ui-test` 功能构建的测试包可通过 `DOLINA_QA_VOICE=success`、`failure` 或 `denial` 验证界面状态；这些模拟模式不访问麦克风、不触发系统授权，不能代替端侧识别实测。
