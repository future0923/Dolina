# 应用内更新：GitHub 优先，服务器备用

主窗口右上角、分屏按钮左侧出现「有更新」后，点击原地弹出版本说明：当前版本、更新目标，以及期间按固定分类合并的改动。空分类不显示；每条改动末尾标明来自哪个版本，同组的改动按版本从新到旧排列。点「稍后」或 Esc 关闭，初始焦点不在「更新」按钮。点「更新」，弹框关闭、停留在原来的页面，右上角显示下载百分比、切备用源（需要时）、校验、解压、应用签名检查、安装重启等实际阶段；包已下载则不重复下载。若有正在执行、排队或等待审批的任务，显示「等待更新」，等当前工作安全结束再继续，等待中可以取消。成功后回到原页面、标签和草稿，顶部显示新版号约 8 秒后自动消失。

「设置 → 关于」保留手动检查和自动下载开关，也可打开同一个更新说明弹框。后台下载本身不会自动重启。

## 正式发行配置

| 构建环境变量 | 内容 |
| --- | --- |
| `PEREGRINE_UPDATE_GITHUB` | 主源 GitHub 分发仓库根 URL，例如 `https://github.com/OWNER/RELEASES`。不要求把源码放在这个仓库。 |
| `PEREGRINE_UPDATE_SERVER` | 备用 HTTPS 根 URL，例如 `https://download.example.org/peregrine/`。 |
| `PEREGRINE_UPDATE_PUBLIC_KEY` | 一行 Base64 的 Ed25519 公钥。会嵌入应用。 |
| `PEREGRINE_UPDATE_SIGNING_KEY_FILE` | 只在签名机器设置的 Ed25519 PKCS#8 私钥文件路径。不进入应用、仓库或服务器。CI 也可通过受保护的 `PEREGRINE_UPDATE_SIGNING_KEY` 提供 Base64 私钥。 |

发布仓库和备用域名必须在**正式客户端编译之前**指定。没有生产配置时，不会从临时仓库或测试源检查更新。正式构建不要启用 `ui-test`。客户端不携带 GitHub 登录凭据，主下载资产须对客户端可读。

### 每次发版本

1. 先更新应用版本（`crates/peregrine/Cargo.toml`），分平台构建。macOS 首装可以用 DMG；应用内更新使用含 `Peregrine.app` 的 ZIP，打包时指定版本和递增的 build 号。使用 Developer ID 签名并完成公证；QA 的临时签名不可用于生产。

   ```sh
   PEREGRINE_PACKAGE_VERSION=0.2.0 PEREGRINE_PACKAGE_BUILD=2 \
     PEREGRINE_CODESIGN_IDENTITY='Developer ID Application: ...' \
     script/package-macos.sh target/release/peregrine
   # 完成公证后再打 ZIP 和计算哈希：
   ditto -c -k --keepParent target/Peregrine.app assets/peregrine-macos-aarch64.zip
   ```

   自更新产物名：`peregrine-macos-{aarch64,x86_64}.zip`、`peregrine-windows-{aarch64,x86_64}.exe`、`peregrine-linux-{aarch64,x86_64}.bin`。Windows / Linux 的独立版初始安装目录须包含 `peregrine-standalone` 标记文件，应用分别命名为 `peregrine.exe` / `peregrine`。原生包管理器安装不放此标记，不由应用覆盖。不是分发矩阵中的平台不必上传，但不要宣称该平台已支持更新。
2. 编辑本版的 `notes.md`，并在 `release-notes/` 保留此前的 `vMAJOR.MINOR.PATCH.md`。签名清单附带这些历史，客户端只显示当前版本之后、目标之前的历史，再加上目标版说明。旧清单没有历史时只显示目标版本。写说明时可使用「新功能、改进、性能优化、问题修复、安全、供应商变更、其他变更、文档」作为 Markdown 标题（常见英文标题也可）；没有标题或无法识别的标题归入「其他变更」。签名工具在第一次发行前生成密钥；后续用同一个密钥签名。保留密钥的离线备份，当前协议没有远程换钥。
   ```sh
   # 仅第一次；把打印的公钥设成正式构建环境变量。
   cargo run -q -p peregrine_update --bin peregrine-update-release -- keygen /安全目录/update-key.der
   # 每次发布；assets 内是最终要上传的文件，签完后不要再改变包。
   PEREGRINE_UPDATE_SIGNING_KEY_FILE=/安全目录/update-key.der \
     cargo run -q -p peregrine_update --bin peregrine-update-release -- \
       manifest 0.2.0 notes.md assets release-notes/ > latest.json
   ```
3. 在 GitHub 发布 `v0.2.0`：正文使用同一份 `notes.md`；先把包和已签名的 `latest.json` 上传到草稿，传齐再发布成 Latest（不是 pre-release）。客户端查 `/releases/latest/download/latest.json`；文件按固定版本下载：`/releases/download/v0.2.0/<文件名>`。
4. 备用站保留相同字节的包及清单：`<备用根>/releases/v0.2.0/<文件名>`，确认都能下载之后，原子替换 `<备用根>/latest.json`（同目录临时文件再 rename，不原地改写）。它是签名信封，无需再传单独的签名文件。清单应短缓存，带版本号的资源可长缓存。同一版本不可替换内容；修正时发新版本。
5. GitHub 清单失效、连接失败或此平台的文件缺失时才查备用清单。下载文件也独立按 GitHub → 备用站顺序重试，始终使用已验证清单的同一个版本、大小与 SHA-256。GitHub 正常回答「没有新版本」时不会另找备用站升级。清单有一年有效期；发布停更超过一年时需刷新签名清单。

### 备用站同步工具

可以直接用 `mirror`，在服务器上或部署机器运行。只需要 GitHub 发布地址和**公钥**，不需要 GitHub 登录或签名私钥。它从 GitHub 验签、校验并复制所有签名清单里的资源，任何一个失败都保留已有镜像；只有资源齐了才切换最新清单。定时任务应串行执行，例如 Linux 上用 `flock` 避免两次同步重叠：

```sh
PEREGRINE_UPDATE_GITHUB=https://github.com/OWNER/RELEASES \
PEREGRINE_UPDATE_PUBLIC_KEY='发布公钥' \
flock -n /var/lock/peregrine-mirror.lock /usr/local/bin/peregrine-update-release mirror /srv/peregrine
```

用 Web 服务器把 `/srv/peregrine` 映射到备用 HTTPS 根地址即可。首次安装用的 DMG 等未列在自更新清单里的附件，可以单独同步。

## 隔离验收（不调用模型）

先退出上一份验收窗口。运行：

```sh
script/run-update-qa-macos.sh interactive
```

它启动临时的 0.1.0、关闭后台预下载，并对本地备用源限速，让进度可见。输入一条不发送的草稿，再点右上角「有更新」：弹框应显示当前 0.1.0，以及「新功能」「改进」「问题修复」三个分类。同一分类可同时有来自 0.2.0、0.1.2、0.1.1 的条目，每条后面显示自己的版本号（不展示当前版本的旧变化）。按 Enter 不应开始更新；点「更新」后应立刻回到原页面，头部显示真实进度。重启后草稿仍在，顶部显示已更新到 0.2.0。两个测试源都在本机，不读取现有工作区或模型配置。

其他模式：`fallback` 为主源不可用、默认后台下载；`github` 为主源正常；`bad-payload` 为 GitHub 有清单但包损坏；`rollback` 为新应用在启动时失败，应恢复到 0.1.0。只在 `ui-test` 且隔离夹具启用时，可在打印出的目录里创建 `data/updates/qa-restart`，自动从同一安装入口执行，`data/updates/qa-events.log` 记录版本和草稿恢复结果，`http.log` 记录请求顺序。此验收不替代 Developer ID、公证、真实服务器、Windows 或 Linux 实机验收。
