# Windows Worker 沙箱验收

使用 Windows 普通用户和 PATH 中的 Node.js 20 或更高版本。验收程序在临时目录里运行本地脚本，使用独立的测试容器和数据。测试不调用模型。

## 离线检查

解压验收包，选择对应的 `x64` 或 `arm64` 文件夹，保留两个 exe 在同一目录。在该目录的 PowerShell 中运行以下命令。

```powershell
node --version
.\confined.exe --test-threads=1
```

期望 3 项通过、2 项跳过。检查错误规则拒绝启动、严格权限和只允许执行程序。覆盖插件包只读、插件数据和临时文件可写、越界读写失败，以及 Node 从本次运行的私有副本启动。

## 完整检查

使用获准测试、能从本机访问的另一台机器上的 TCP 监听端口。测试只建立连接并断开。Windows 对[回环连接有单独限制](https://learn.microsoft.com/en-us/windows/apps/develop/communication/interprocess-communication#loopback)，因此不使用 localhost 验证网络授权，也不需要添加回环豁免。

```powershell
$env:PEREGRINE_SANDBOX_TEST_TCP = Read-Host 'TCP test endpoint (IP:port)'
.\confined.exe --include-ignored --test-threads=1
```

期望 5 项通过、0 跳过。同一个端点在禁止联网时必须连接失败，在单独授权网络或同时授权网络与进程时必须连接成功。记录系统版本、架构、Node 版本和完整测试输出。两个架构分别记录，离线检查通过不能代替联网验收。

从源码验收时，在仓库根目录设置同一环境变量并运行 `cargo test -p peregrine_sandbox --test confined -- --include-ignored --test-threads=1`。
