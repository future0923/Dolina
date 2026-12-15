#!/bin/sh
# Shared by Linux and the Finder launcher. Only the runtime files
# belong in the permanent directory. Magpie owns the adjacent magpie.json.
set -eu
umask 077

fail() { printf '%s\n' "$1" >&2; exit 1; }
: "${HOME:?HOME is required}"
case "$HOME" in /*) ;; *) fail "请在当前用户的终端中运行安装脚本。" ;; esac
src=$(CDPATH='' cd -P "$(dirname "$0")" && pwd)
dest="$HOME/.dolina/magpie-agent-dolina"
for file in package.json agent.js README.md README.zh-CN.md; do
    [ -f "$src/$file" ] || fail "请先完整解压 Dolina 插件，再运行安装程序。"
done

magpie=${MAGPIE_BIN:-}
if [ -z "$magpie" ]; then
    for candidate in /Applications/magpie.app/Contents/MacOS/magpie \
        "$HOME/Applications/magpie.app/Contents/MacOS/magpie" \
        "$(command -v magpie || true)" "$HOME/.local/bin/magpie" \
        "$HOME/bin/magpie" "$HOME/.local/opt/magpie/magpie" /opt/magpie/magpie \
        /opt/homebrew/bin/magpie /usr/local/bin/magpie /usr/bin/magpie /snap/bin/magpie; do
        if [ -f "$candidate" ] && [ -x "$candidate" ]; then magpie=$candidate; break; fi
    done
fi
[ -f "$magpie" ] && [ -x "$magpie" ] || fail "未找到 Magpie。请安装 Magpie，或用 MAGPIE_BIN 指定可执行文件的完整路径。"

# The CLI prints one absolute path, two spaces and on/off per local plugin.
# Match the whole path, including spaces. Do not silently disconnect an
# existing installation: removing a wired plugin also resets its model.
read_plugins() {
    listing=$(NO_COLOR=1 "$magpie" plugin list) || fail "无法读取 Magpie 插件列表。"
    state=''
    while IFS= read -r row; do
        case "$row" in
            /*"  on"|/*"  off") path=${row%  *} ;;
            *) continue ;;
        esac
        if [ "$path" = "$dest" ]; then
            state=${row##*  }
        elif [ "$path" = "$src" ] || [ "${path##*/}" = magpie-agent-dolina ] ||
             [ "${path##*/}" = magpie-dolina ]; then
            fail "Magpie 仍引用旧目录 $path。请先在 Magpie 断开 Dolina 并移除旧插件，然后重新安装。暂时保留旧目录。"
        fi
    done <<LIST
$listing
LIST
}
read_plugins
[ ! -L "$dest" ] || fail "插件目标是符号链接，请检查 $dest"
mkdir -p "$dest"
stage=$(mktemp -d "$dest/.install.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
for file in package.json agent.js README.md README.zh-CN.md; do
    [ ! -d "$dest/$file" ] && [ ! -L "$dest/$file" ] || fail "目标文件异常 $dest/$file"
    cp "$src/$file" "$stage/$file"
done
for file in package.json agent.js README.md README.zh-CN.md; do
    if ! cmp -s "$stage/$file" "$dest/$file"; then
        mv -f "$stage/$file" "$dest/$file"
    fi
done
if [ -z "$state" ]; then
    "$magpie" plugin add "$dest" >/dev/null || fail "Magpie 添加插件失败，请检查上方错误。"
fi
read_plugins
[ -n "$state" ] || fail "未能确认 Magpie 的注册路径，请保留下载目录。"
printf '已安装到 %s\n' "$dest"
if [ "$src" = "$(CDPATH='' cd -P "$dest" && pwd)" ]; then
    echo "请保留此固定目录，只删除 ZIP。"
else
    echo "可以删除插件 ZIP 和解压目录。"
fi
if [ "$state" = off ]; then echo "插件处于停用状态，请先在 Magpie 中启用。"; fi
echo "打开 Magpie 的「Agent → Dolina」选择模型。"
