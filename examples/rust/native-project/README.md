# Rust + GPUI 项目目录插件

这是随 Peregrine 链接的可信原生插件。它只依赖 [peregrine_gpui](../../../crates/peregrine_gpui/src/lib.rs)。[页面代码](src/lib.rs) 在 GPUI 的 `Render` 中绘制整块内容区域，控制滚动、窄窗边距、目录折叠和键盘焦点。页面打开时才创建实体。它不启动 Worker、Node 或 MCP 服务。

在仓库根目录构建带示例的桌面应用。

```sh
cargo build --locked --manifest-path examples/rust/desktop/Cargo.toml
cargo build --locked --manifest-path examples/rust/desktop/Cargo.toml --features pair
```

第一条构建只带目录插件，第二条还会链接[项目概况](../native-summary/src/lib.rs)。两个插件故意复用局部页面 ID，靠插件 ID 区分。

从项目中的对话打开侧栏「插件 → 项目目录」。点击项目名称可以展开主目录与附加目录。按钮获得焦点后也可用 Enter 或空格。设置中的内置插件开关可以立即移除入口。默认构建不启用示例。

## 开发新插件

1. 创建独立 Rust 库，声明对 `peregrine_gpui` 的依赖。通过 `peregrine_gpui::gpui` 使用与宿主相同版本的控件。
2. 导出静态 `Plugin`，为每个页面提供唯一 ID 和 `mount`。跨项目复用数据时以项目路径为键。全局聊天没有项目。
3. 将库加入[发行组合包](../desktop/Cargo.toml)的依赖，在[入口](../desktop/src/main.rs)中登记一项 `Registration::from_pages(&my_plugin::PLUGIN)`。主仓库的默认入口传空表。宿主内核会生成内置插件卡片和开关。新增或修改原生代码后需要重新构建并启动新版。
4. 在视图中维护交互状态。把耗时工作放到后台，视图释放时停止订阅与任务。异步回调在 UI 线程应用结果前检查 `host.lifetime.is_current()`。插件与宿主共用进程权限，只有经过审核的代码才适合这样集成。

## 离线验证

从仓库根目录执行 `script/test-native-plugins.sh`。需要本机已缓存构建依赖。脚本会构建去掉示例目录的宿主，再构建带一个和两个原生插件的应用。GPUI 测试窗口使用临时数据目录，不调用模型。独立分发的 Rust 服务示例见 [project-lens](../project-lens/README.md)。

测试构建通过 `PEREGRINE_NATIVE_TEST_SOURCE` 指定[测试组合](../desktop/src/fixture.rs)，只在 `ui-test` 且编译单元测试时引入。只能指定可信本机 Rust 源码。正式构建使用独立组合包及其锁文件。
