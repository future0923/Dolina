# macOS 构建与语音输入验收

安装 Xcode 命令行工具和 Rust 后，在仓库根目录执行：

```sh
script/package-macos.sh
open target/Peregrine.app
```

脚本默认构建 release 版本并进行本地签名。已有产物可用 `script/package-macos.sh target/debug/peregrine target/Peregrine.app` 打包。
直接运行 Cargo 产物可以使用其他功能，但不会申请录音权限。

## 验收

1. 在草稿里输入一段文字，把光标移到中间，点击麦克风。首次点击「继续」后，按 macOS 提示允许麦克风和语音识别。若之前拒绝，可在「系统设置 → 隐私与安全性」中分别开启两项权限。
2. 说一句短句后点击「完成」。转写应插到原光标处，前后文字保留，消息不自动发送。
3. 再次录音并按 Esc，或在转写时点击「取消」。草稿保持不变。
4. 若系统首选语言不支持端侧识别，显示失败状态，不回退到云端。录音最多等待 60 秒，转写最多等待 15 秒。

语音由 Apple Speech 在设备上处理，不调用聊天模型，不把录音写入会话或文件。
带 `ui-test` 功能构建的测试包可通过 `PEREGRINE_QA_VOICE=success`、`failure` 或 `denial` 验证界面状态；这些模拟模式不访问麦克风、不触发系统授权，不能代替端侧识别实测。
