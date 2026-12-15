# macOS 受限执行与逐轮差异探针

2026-12-13 · 本机实测。环境为 macOS 27.2.1（26B131）与系统自带 `sandbox-exec`。只启动版本查询和短命子进程，未调用任何模型，未运行桌面应用，未修改用户仓库。所有实验在 `mktemp -d` 目录内完成。

**结论先说。文件写入可以限制在一个目录内，越界写入、软链接和硬链接绕行都被内核拒绝。网络只能按 IP 和端口限制，不能按域名，且模型通道本身就是一条合法外发路径。linked worktree 放进这个限制后 Git 无法暂存，整目录 APFS 克隆可以完整工作。逐轮差异的稳定下限是文件级归属，有逐次编辑证据的驱动可以定位到行，已有脏文件仍要分开标记。**

## 1. 文件写入

探针 profile 使用默认拒绝，只允许写入指定目录、`/dev`，进程和读取放开：

```scheme
(version 1)
(deny default)
(allow process*)
(allow sysctl-read)
(allow file-read*)
(allow file-write* (subpath "<canonical-workdir>"))
(allow file-write* (subpath "/dev"))
(allow network*)
```

| 尝试 | 结果 |
|---|---|
| 写允许目录 | 成功 |
| 写同级的 `outside/secret.txt` | `Operation not permitted`，文件保持原样 |
| 子进程（`sh` 启动 `python3`）写允许目录外 | 同样被拒绝，限制覆盖整个进程树 |
| 在允许目录内建软链接指向外部目录再写 | 被拒绝，按解析后的真实路径判断 |
| 在允许目录内建硬链接指向外部文件再写 | `ln` 即被拒绝 |
| 向 Finder 发 AppleEvent | 默认拒绝 mach lookup，返回 `Connection invalid`，无法借桌面应用代写 |

**路径必须先规范化。** macOS 的 `/tmp` 是指向 `/private/tmp` 的软链接。profile 写 `/tmp/...` 时，允许目录和实际写入路径对不上，连允许目录内的写入也会被拒绝。实现必须先 `canonicalize` 工作目录，再生成 profile。

## 2. 读取范围

默认允许读取，再对敏感子树单独拒绝，可以生效：

```scheme
(allow file-read*)
(deny file-read* (subpath "/Users/<user>/.ssh"))
(deny file-read* (subpath "/Users/<user>/.aws"))
```

拒绝后 `ls ~/.ssh` 返回 `Operation not permitted`。同一 profile 下 `codex --version` 和 `claude --version` 都能正常启动，说明限制敏感目录不会直接打断 CLI 的启动路径。

**限制不覆盖全部 HOME。** Agent CLI 需要读取自己的认证文件和配置，也必须写会话日志与缓存。可行的做法是只放行引擎自己的配置目录和缓存目录，拒绝凭据目录、文稿目录和其他项目。不能用“只允许读工作副本”来描述这种配置。

## 3. 网络

| 规则 | 结果 |
|---|---|
| 默认拒绝网络 | `connect` 返回 `Operation not permitted` |
| `(allow network-outbound (remote tcp "*:443"))` | 443 成功，80 被拒绝 |
| `(allow network-outbound (remote tcp "api.openai.com:443"))` | profile 无法编译，`remote tcp` 只接受 IP 和端口 |

因此 `sandbox-exec` 做不到“只允许模型服务商域名”。按解析后的 IP 放行会随 CDN 变化而失效，不能作为产品策略。

**这带来一个无法回避的边界。** 模型 Agent 必须持续向服务商发送上下文，这条连接本身就是外发通道。沙箱可以阻止写文件、读敏感目录和连接任意主机，但不能同时做到“允许模型工作”和“保证数据不外发”。要收紧外发，只剩两种选择：在宿主前面加按域名放行的代理，或者明确接受模型通道并把它写进风险说明。B0 的验收不能声称已经隔离外发。

## 4. Git 与工作副本

### linked worktree 在限制内不可用

在沙箱内只允许写 worktree 目录时，`git status` 可以读，`git add` 失败：

```
fatal: Unable to create '<repo>/.git/worktrees/wt/index.lock': Operation not permitted
```

linked worktree 的索引和锁放在主仓库的 `.git/worktrees/<name>/`，天然越过副本边界。放宽到允许写该目录，就等于允许 Agent 改主仓库的 Git 管理信息。

### 整目录克隆可以完整工作

用 `cp -cR` 复制仓库目录（APFS 写时复制），在只允许写克隆目录的沙箱内，`git add`、`git commit`、`git diff` 全部成功，源仓库的 HEAD、索引、文件和状态保持不变。写时复制保证副本内原地修改不会回写源文件。

**克隆要包含 `.git` 和构建缓存。** Dolina 仓库实测 `.git` 14 MB，`target/` 61 GB、约 33.9 万个文件。只克隆 Git 对象很快，但冷构建成本高。复制整个目录可以同时带走构建缓存，代价是对 33.9 万个文件做元数据遍历。首批应支持排除构建目录，并如实显示冷启动成本。

### 每轮基线快照

只要两个树对象，不必写提交或引用。对象写到应用私有目录，仓库原对象通过 alternates 读取：

```sh
GIT_OBJECT_DIRECTORY=<private>/objects \
GIT_ALTERNATE_OBJECT_DIRECTORIES=<repo>/.git/objects \
GIT_INDEX_FILE=<temp> sh -c 'git read-tree HEAD && git add -A && git write-tree'
```

开始和结束各得到一个树对象 B、E，直接 `git diff B E` 就是净变化。这个比较不依赖工作区索引，未跟踪文件在新旧两侧都存在时才正确出现。不要用 `git diff <commit>` 对工作区，未跟踪文件会被显示成删除。

在 61 GB 的 Dolina 仓库上，单次快照首次 0.20 秒，重复执行 0.07～0.09 秒。私有对象目录只新增 7 个对象、64 KB，仓库自身对象数前后都是 22。把整个仓库设为只读后同样成功，说明这条路径不需要写用户仓库。`git stash create` 只包含已跟踪文件，未跟踪草稿会丢失，不能用于这个目的。

若需要提交图或按提交归属，可以另建 `commit-tree` 和 `refs/dolina/...`，但普通逐轮 Diff 不需要。复制带 linked worktree 的仓库后，应在副本内执行 `git worktree prune`，清掉指向原目录的登记。

## 5. 逐轮归属的真实精度

T3 Code 的 Diff 面板把来源分成 Turn changes、Uncommitted、Changes、Commits，并明确说明 Turn changes 排除 `git pull`、merge 和 rebase 带进来的文件。这说明行业实现不是简单比较两次快照，而是先判断哪些文件由这一轮编辑。

源码里的做法是检查点提交加作者路径过滤。每轮建立 checkpoint 提交，把 HEAD 作为第一父提交、轮次起点作为第二父提交，再用 `listAuthoredPaths` 读取这一轮 HEAD 移动和提交产生的路径，减去来自已有分支的导入。基线采集预算为 5 秒，工作区太慢时该轮不带基线继续，不阻塞模型回合。Dolina 的树快照更简单，但仍需要同样的超时降级和“无基线”标记。

两次快照相减会把三类内容混进“本轮”。

1. 轮次期间其他编辑器或另一个会话写入的文件。
2. 轮次期间执行的 `git pull`、切换分支、合并和变基。
3. 本轮开始前已经存在的脏改动，尤其是同一个文件被本轮继续修改时。

可行的精度分两层。

| 层级 | 依据 | 可以声称的 |
|---|---|---|
| 事件归属 | Codex 的 `fileChange` 事件（已带路径和逐文件 diff），Claude 的编辑工具事件或 hooks，其他引擎按能力 | 这个文件被本轮编辑过，多数情况能定位到本次改动的行。文件内旧脏块仍要和本次改动分开标记 |
| 区间归属 | 发送前后快照相减 | 这个区间内工作区发生了什么。必须标注混合来源，不能称为本轮编辑 |

同一个文件在基线时已有未提交改动，本轮又改了它，文件级归属只能显示整份差异，并标记“包含本轮前改动”。有逐次编辑补丁的驱动可以把本次改动和旧脏块分开显示。没有这类证据的驱动，首版不承诺行级归属。

## 6. 对计划的修订

- B0 的工作副本从 linked worktree 改为整目录克隆，或者私有仓库加独立检出。验收增加“克隆内 `git add`/`commit` 成功、源仓库逐字节不变”。
- B0 的网络验收改为“默认拒绝，按端口或代理白名单放行”。明确记录模型通道未被隔离，不再把“关闭外部连接”写成已达成。
- A0 增加两个测量项：每轮快照耗时，以及带大量未跟踪文件时的耗时。前者在 Dolina 上是 0.1～0.2 秒。基线采集设超时，超时就发送并在结果里标“无基线”，不能卡住聊天。
- A0/A2 的逐轮来源增加归属等级，界面区分“本轮编辑”“区间内变化”“包含轮前改动”。
- T03 的通过标准从“原有差异不会全算到本轮”改为文件级归属加显式标记，不再要求行级精确。

仍未验证的事项：

- 真实模型回合在限制内能否完成，包括流式输出、工具调用和会话续聊。
- 构建、测试、包管理器在限制内需要哪些额外写路径。
- Pi、OpenCode 等引擎的文件编辑事件是否足以做事件归属。
- `sandbox-exec` 属于未公开接口，系统升级后可能变化。启动时应探测，失败则关闭可写成员。
- 严格外发限制需要代理方案，尚未设计和实测。

## 7. 复现

以下命令都在临时目录执行，不改用户仓库：

```sh
d=$(mktemp -d /tmp/sbx.XXXXXX); d=$(cd "$d" && pwd -P)
mkdir -p "$d/allowed" "$d/outside"
printf '%s\n' '(version 1)' '(deny default)' '(allow process*)' \
  '(allow sysctl-read)' '(allow file-read*)' \
  '(allow file-write* (subpath "'"$d"'/allowed"))' \
  '(allow file-write* (subpath "/dev"))' '(allow network*)' > "$d/p.sb"
sandbox-exec -f "$d/p.sb" /bin/sh -c "echo ok > '$d/allowed/a'; echo bad > '$d/outside/b'"
```

预期允许目录写入成功，外部写入报 `Operation not permitted`。网络和 Git 探针可按第 3、4 节规则替换 profile 与目录复现。
