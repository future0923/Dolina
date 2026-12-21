# 插件 Node 运行时

**普通用户安装成品，Dolina 准备 Node 和 npm。** Test Lab 和禅道可以共享一份程序文件，进程、权限和项目数据各自管理。用户无需下载 Node、编辑配置、构建插件或调整系统 PATH。

## 谁负责什么

| 负责方 | 职责 |
|---|---|
| 发行方 | 提供已构建的客户端、随包 Node 和 npm、许可证、插件成品及受支持的其他发行包摘要。发布前在没有开发工具的环境验证安装 |
| 宿主 | 解析插件声明、选择版本、下载校验、并发复用、启动和回收。通过原有授权路径启动 Worker 或本机服务 |
| 插件 | 声明兼容范围，交付可执行脚本和运行所需的依赖。仍按插件权限和生命周期执行。插件不能指定运行时下载来源 |
| Test Lab | 用选定的 Node 启动项目服务和 Playwright。项目依赖按工程隔离。agent-device单独锁定，按需授权准备，同一配置档的项目可复用。见[移动端运行](../../dolina-plugins/plugins/testlab/docs/TEST_LAB_DEVICE.md) |
| 用户 | 安装、审核权限，配置业务账号、设备和被测 App 的平台环境。纯接口用例无需 agent-device |

## 清单

原生 Worker 和以小写 `node` 为命令的本机 stdio MCP 插件都可使用同一项根字段。以下片段合入 `dolina-plugin.json`。

```json
{
  "runtime": { "node": ">=24 <27" }
}
```

- 支持稳定版本。裸写 `24` 匹配 24 系列，`24.2` 匹配 24.2 系列，`24.2.3` 匹配精确版本。可使用 `^`、`~`、`=`、`<`、`<=`、`>`、`>=`。空格或逗号连接的条件取交集。最多 96 字节、4 个条件。
- 不接受空值、任意路径、URL、额外字段、预发布、通配符、互斥范围或逻辑或。声明式插件至少有一个符合条件的本地服务。用户自行配置的 MCP、项目服务、HTTP、其他程序和绝对路径保持原调用方式。
- 旧客户端可能拒绝新清单，先升级客户端，再更新插件。未声明运行时的旧 Worker 仍使用显式的 `DOLINA_PLUGIN_NODE`，未设置时按随包、系统路径的顺序查找。旧本机插件服务的 `node` 仍优先选择随包版本。已有 `dolina.runtime` JS 工具协议不变。
- 参考[版本语法](../crates/dolina_plugin_api/src/runtime.rs)、[清单 schema](schemas/dolina-plugin-v1.json)、[Test Lab 服务](../../dolina-plugins/plugins/testlab/packages/plugin/dolina-plugin.json)和[禅道 Worker](../../dolina-plugins/plugins/zentao/plugin/dolina-plugin.json)。

## 安装、激活和离线

1. 列表、解析和预览不拉取运行时。用户确认安装后，后台在写入扩展库前准备运行时，下载期间不持有扩展库写锁。Worker 先检查同意项。安装只运行宿主验证过的解释器和 npm 版本探测，不执行插件安装脚本。
2. 优先选择符合要求的客户端内置版本，其次选择符合要求且校验通过的缓存版本，最后取当前平台受信任列表里满足条件的最高版本。每层独立匹配，已声明的插件不会回退到系统 PATH、用户 Node 或其他插件的目录。可离线复用现有版本。
3. 新安装或升级时，若没有匹配项、网络不可用、下载失败、内容损坏或校验失败，报告原因并保留原安装。若旧应用的缓存丢失且没有合适的内置版本，下一次激活会重新准备，离线时不能启动该插件。恢复网络后重试，无需编译。
4. 本机服务启动前从已安装插件和已登记命令读取声明，准备完成后再次核对快照、服务、启用状态和范围。用绝对路径启动 Node，优先选择相邻 npm，明确传递当前配置档，清除继承的 `NODE_OPTIONS`、`NODE_PATH`。Worker 沿用沙箱和原有授权，不因选择 Node 而额外获得权限。
5. Worker 按需创建，空闲 10 分钟退出。MCP 沿用各服务的连接池和空闲配置。Test Lab 项目服务在连接断开、任务、探索、驱动准备和同步均空闲后约 1.5 秒退出。进程占用的内存仍分别计算。后台测试不会因为用户离开页面立即终止。

同一插件声明的多个 Node 服务使用该插件的范围。不同插件可分别运行 Node 22 和 24。宿主不为被测项目自动切换 Node，项目依赖也不会合并到运行时目录。静态 GPUI 代码的更新仍按[成品分发说明](PLUGIN_DISTRIBUTION.md)处理。

## 下载与缓存

- [发行列表](../crates/dolina/src/plugins/node_runtime/artifacts/SHASUMS256.txt)锁定官方 22.24.0、24.24.0、26.15.0，覆盖 macOS、GNU Linux、Windows 的 x64 和 arm64。这里的覆盖指有可核对的发行包。实际进程测试范围见[验收记录](PLUGIN_INTEGRATION_REVIEW.md)。只从固定的 Node 官方 HTTPS 地址下载，禁止重定向。连接中断、响应提前结束或网关临时出错时，最多重新下载一次。两次请求共用 180 秒的下载时限，摘要不符直接失败。包体最多 96 MiB，解压最多 512 MiB，最多 12,000 个条目。
- 校验下载长度和内置 SHA-256 后才解包。只取解释器、npm 和许可，拒绝越界路径，宿主自行生成 npm 启动器。启动探测在暂存目录完成。发布者升级时需复核官方摘要及来源，更新对应平台的锁定记录，再分别跑安装、离线和回归测试。移除锁定记录后，缓存里的版本失去候选资格。
- 目录为 `<配置档>/plugin-runtimes/node/<系统>-<架构>/<完整版本>`。同一版本的准备和发布使用跨进程锁。暂存通过验证后才切换。缓存命中会核对本地文件树摘要和内置发行包摘要。Unix 进程对大文件按设备、inode、变更时间和大小复用散列。缓存记录用于识别意外损坏，不能防御已具备同一用户文件写权限的恶意程序。
- 宿主为使用中的版本保留共享文件锁。启动时后台检查，卸载后再检查。最后使用未满 7 天、有使用锁、被现有插件或上一版声明引用的版本均保留。已禁用插件也算引用。只清理带有可识别记录的自管目录，不删除安装包内文件、用户自装 Node 或其他未知目录。锁文件保留，避免并发删除和重建时产生两把互不相识的锁。
- 相关代码见[选择](../crates/dolina/src/plugins/node_runtime/mod.rs)、[下载](../crates/dolina/src/plugins/node_runtime/artifacts.rs)、[缓存](../crates/dolina/src/plugins/node_runtime/cache.rs)、[安装](../crates/dolina/src/extensions/catalog.rs)和[本机服务启动](../crates/dolina/src/extensions/bridge.rs)。

## 发行方复验

使用全新临时配置档，禁用钥匙串和真实账号。以下操作由开发或发行环境完成。第三条会实际下载两个官方发行包，使用临时目录和本机测试插件，无需模型。

```sh
export DOLINA_DATA_DIR="$(mktemp -d)" DOLINA_NO_KEYCHAIN=1
cargo test --locked --offline -p dolina -p dolina_plugin_api
cargo test --locked -p dolina --lib extensions::bridge::runtime_tests -- --ignored --nocapture
```

双插件版另执行[版本矩阵](../../dolina-plugins/plugins/zentao/script/check-runtime-matrix.sh)和[组合打包](../../dolina-plugins/plugins/zentao/script/package-combined-macos.sh)。当前两份清单均要求 `>=24 <27`，组合包还须满足移动驱动要求。Node 22 可用于其他插件，不能用来制作这份双插件发行包。
