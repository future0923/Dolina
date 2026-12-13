# 构建独立的 macOS 客户端与桌面 SDK

这份说明供客户端发行方和 Rust 插件作者使用。普通用户安装 `Peregrine.app` 后，在插件设置里选取发行方提供的 `.peregrine` 文件，核对权限并安装。用户机器上无需 Rust、Cargo 或插件源码。

## 发行方构建客户端

只需 Peregrine 主仓库。准备本机架构的 Rust 工具链、macOS SDK 和命令行工具，以及主仓库 `Cargo.lock` 对应的本地依赖缓存。构建脚本使用 Cargo 离线模式。首次构建若缺包，可在联网的构建机上先运行 `cargo fetch --locked`。不要让其他构建同时写同一个 `CARGO_TARGET_DIR`。

- `PEREGRINE_DESKTOP_PUBLISHER` 填发行方提供的 Ed25519 原始公钥，32 字节用 64 位小写十六进制表示。客户端构建只接收公钥。签发插件在单独的发布步骤完成。
- `PEREGRINE_PACKAGE_NODE_HOME` 指向已解压的官方 Node 发行目录，需含 `bin/node`、`lib/node_modules/npm` 和 `LICENSE`。脚本要求 Node 24 以上。为兼容当前移动测试驱动，可选 Node 24.15 以上的 24 系列或 26 系列。
- `PEREGRINE_CODESIGN_IDENTITY` 由 [macOS 打包脚本](../../script/package-macos.sh) 使用，默认仅做本机 ad hoc 签名。对外发行还要完成正式 macOS 签名、公证和隔离下载验收。插件发布公钥与 macOS 代码签名身份分别管理。

从主仓库根目录执行，输出目录须为新路径。示例中的 `publisher-public.hex` 仅含上述公钥。

```bash
export PEREGRINE_DESKTOP_PUBLISHER="$(cat /path/to/publisher-public.hex)"
export PEREGRINE_PACKAGE_NODE_HOME="/path/to/official-node"
export CARGO_TARGET_DIR="$PWD/target"
release="$PWD/dist/desktop-$(date +%Y%m%d-%H%M%S)"
script/build-desktop-macos.sh --dmg "$release"
```

省略 `--dmg` 可只打包应用和开发套件。脚本会覆盖当前构建子进程里的 `PEREGRINE_PACKAGED_PLUGINS`、`PEREGRINE_DESKTOP_RUNTIME` 与 `PEREGRINE_DESKTOP_ABI`。插件资源目录固定为空。

从首次构建到导出 SDK、封装应用和磁盘映像，脚本独占 `CARGO_TARGET_DIR/.peregrine-desktop-build`。同时跑验收版和发行版时请分别指定目标目录。普通 Cargo 命令不会检查这个目录锁。脚本成功退出且写出 `desktop-abi.txt` 后，才可使用这批产物签发插件。

设置 Developer ID Application 身份并传入 `--dmg` 时，脚本也会给 DMG 签名、加时间戳并校验。直接分发不需要在 Mac App Store 上架。脚本不会自动提交公证。保管好与客户端公钥配对的插件签发私钥，勿将私钥放入 SDK、插件或下载包。

## 构建结果

| 产物 | 给谁使用 |
| --- | --- |
| `Peregrine.app` | 客户端用户，内含共享 GPUI 运行库、Rust 标准库、Node 与 npm |
| `Peregrine.dmg` | 可选的安装磁盘映像，只放应用和「应用程序」快捷方式 |
| `sdk/` | 插件作者，整个目录一起分发，含 `module.mjs`、`pack.mjs`、`sdk.json` 和 `lib/` |
| `libperegrine_desktop_sdk.dylib`、`desktop-abi.txt` | 发行方留档的原始运行库及其 SHA-256，供开发套件和发布记录比对 |
| `host.jsonl` | 第二次构建的 Cargo 原始记录，含构建机本地路径，保留在发行方内部 |

[构建脚本](../../script/build-desktop-macos.sh) 在仓库外新建临时 Cargo 工程，入口只依赖 `peregrine` 与 [共享运行库](runtime/Cargo.toml)。它复制主仓库的锁文件，首次构建解析新增本地包，第二次锁定解析结果。第一次得到的运行库 SHA-256 会写入第二次编译的客户端，作为当前原生插件的 ABI 标识。两次构建以及导出的 SDK 运行库摘要必须一致。macOS 打包阶段对应用内部的副本另行签名，判断插件兼容性时应使用原始运行库摘要。

[导出器](export.mjs) 在临时工程清理前调用 Cargo 读取依赖图。构建结束后 `host.jsonl` 中的临时清单路径会失效，作者直接使用本次导出的 `sdk/`。不要把另一次构建的依赖元数据混入当前 SDK。

## 插件作者单独更新页面

在与 `sdk/sdk.json` 中 `compiler` 一致的 Rust 工具链和目标架构上，使用对应客户端导出的 SDK。插件项目根目录提供 `desktop-module.json`，其中声明需要编译的 crate、依赖和注册入口。以下命令可在独立的插件仓库执行。

```bash
sdk="/path/to/release/sdk"
mkdir -p build
node "$sdk/module.mjs" --source "$PWD" --out "$PWD/build/desktop.dylib" > build/module.json
```

将模块、构建回执 `module.json` 和可独立运行的插件服务目录交由发行方审核。回执记录模块绝对路径，移到另一台构建机时，发行方需定位到同一份已校验模块。发行方用 [插件打包器](pack.mjs) 签发 `.peregrine`，其中包含页面模块、服务文件、插件清单及审核签名。只修改已有 SDK 支持的页面或交互时，更新插件包即可。客户端升级共享运行库导致 ABI 摘要变化时，发行方需要提供匹配新 SDK 的插件包。

## 交付核验

1. 确认 `Peregrine.app/Contents/Resources/plugins` 为空，`Contents/Frameworks` 中包含共享 SDK 与匹配的 `libstd-*.dylib`。
2. 在全新隔离配置中打开客户端，记录可执行文件摘要。分别安装独立插件包，确认页面和操作可用，拒绝未授权安装。
3. 保持客户端不变，仅替换插件包，检查更新并确认权限。核验实际页面变化、回退与卸载，并复核客户端可执行文件摘要。

## 从零创建独立插件

安装与发行客户端配套的 SDK，开发机使用与 sdk.json 一致的编译器。以下示例只在开发者机器上运行。输出目录必须不存在，项目名使用小写点分 ID。

```bash
export SDK="/path/to/release/sdk"
node "$SDK/new.mjs" acme.notes ./notes
cd notes
mkdir build
node "$SDK/module.mjs" --source . --out "$PWD/build/page.dylib" > build/module.json
```

在 view.rs 里实现 GPUI 页面。页面的 plugin 与清单 id 一致，server 与 mcpServers 和 tools 的键一致。service/main.mjs 用标准输入输出提供只读 ping。宿主先检查清单中的 `category: "read"`，再检查 MCP `tools/list` 返回的 `annotations.readOnlyHint: true`，不能同时声明破坏性操作。安装后打开侧栏页面，点「检查连接」，正常会显示「服务已响应 · pong」。将业务代码换成自己的实现时，同时更新工具参数、权限、服务端检查和版本。页面代码在宿主进程内执行，必须由发行方审核。只把实际需要发布的资源写入 files，不要把密钥、开发环境或本地数据库放进 service 目录。

发行方从审核过的源码重新构建，检查生成的模块和服务，保管私钥。下例使用临时环境变量传入密钥文件路径。打包器检查目标客户端的公钥及 SDK 摘要，签名覆盖清单、服务和原生模块。

```bash
node "$SDK/pack.mjs" --client "$RELEASE/Peregrine.app" --service service \
  --build build/module.json --key "$PUBLISHER_KEY_FILE" \
  --out "$PWD/build/Notes.peregrine" > build/Notes.json
node "$SDK/market.mjs" "$PWD/build/catalog" build/Notes.json
```

market.mjs 接受一次发布的全部回执，输出新目录。发布前检查其中的隐藏目录 .peregrine-plugin 和 packages 目录，二者应进入同一个 Git 提交。回执保存本机构建路径，只在发行环境使用。脚本不会执行 Git 操作或上传。需要更新时提高插件的语义版本，重新打包并重建完整目录。用户点击市场条目或已安装插件的检查更新后仍需审核，安装失败时保留原快照。选本地文件安装的版本继续使用本地来源。切换到市场需要从该市场明确安装更高版本的同 ID 签名包。

若校验失败，先对比客户端 Info.plist 中的 PeregrineDesktopABI、PeregrineDesktopPublisher 与构建回执、发行公钥。旧客户端没有这两个元数据时请使用其原配打包器。不要更改已经签名的客户端或安装目录。签发后还应在全新隔离配置验证安装、拒绝授权、更新、回退与卸载。
