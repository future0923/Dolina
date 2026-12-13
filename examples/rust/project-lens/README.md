# Rust 独立进程页面

这个示例使用 [Rust 服务 SDK](../../../crates/peregrine_plugin_api/src/service.rs) 通过标准输入输出接收页面请求。插件返回组件数据，宿主负责绘制。可以独立安装，无需安装 Node。直接使用 GPUI 编写控件请看 [native-project](../native-project/README.md)。

在仓库根目录执行以下命令，生成适用于当前系统和 CPU 的本机安装包。

```sh
cargo build --locked -p peregrine
work="$(mktemp -d)"
cargo build --locked --release --manifest-path examples/rust/project-lens/Cargo.toml --target-dir "$work/build"
mkdir "$work/plugin"
cp examples/rust/project-lens/plugin/peregrine-plugin.json "$work/plugin/"
cp "$work/build/release/project-lens" "$work/plugin/"
target/debug/peregrine --plugin-worker-dev validate "$work/plugin"
target/debug/peregrine --plugin-worker-dev pack "$work/plugin" "$work/project-lens.tar"
```

安装时审核本机代码及项目上下文授权。页面只检查项目目录下是否存在 `.git`，不会执行 Git 命令。

## 开发者离线验证换包与回退

在仓库根目录执行 `examples/rust/project-lens/check-update.sh`。脚本需要本机已缓存的 Rust 依赖，生成两个真实的本机程序和一份临时宿主配置。第二版程序 [updated.rs](examples/updated.rs) 只作为测试包使用，正常交付的 0.1.0 保持原样。

在同一个 Peregrine 测试进程中从本地文件夹安装 0.1.0，按已保存来源更新到 0.2.0，再移除来源，从已安装的历史快照回退，最后卸载。两个版本共享插件 ID、服务名、页面 ID 和刷新动作。验收检查标题、目录列表、筛选与折叠、项目授权，以及旧页面和旧动作失效。脚本通过真实标准流读取组件树，不打开桌面窗口，不调用模型，也不验证屏幕绘制或动画。
