# 编码智能体

[上一章](./plugins.md)讲了解析器插件如何把一个代码仓库变成事实。这一章讲这些
事实能为编码智能体带来什么，以及如何为官方目录尚未覆盖的语言构建你自己的插件。

四条命令，就能把一个代码仓库变成可查询、随提交同步的图：

```console
# 安装解析器插件：可以给出官方目录中的名字；不带参数时打开该目录的交互式
# 选择器（0 = 全部）；也可以直接给出任意 .wasm 路径或 URL。
$ drsg plugin install

# 将一个代码仓库图化为一个以其命名的平面
$ drsg --db codes.drsg digest ~/src/myrepo --apply --no-embed

# 启动 API + MCP 服务，并让平面随每次提交保持同步
$ drsg --db codes.drsg serve watch --dir ~/src/myrepo

# 一个符号的完整邻域，一次调用
$ drsg --db codes.drsg context 'WriteTxn::delete_node' --plane myrepo
```

`--no-embed` 跳过向量嵌入，因为解析本身不需要任何模型。之后运行 `drsg vectorize`，
平面就能支持语义检索。

**`drsg init`** 把图化和启动服务这两步合并成一条命令。用它之前插件要先装好；在
代码仓库自身目录下运行后，它会把工作目录图化为一个以其命名的平面，在后台启动一个
`serve watch` 进程（监听地址随机选定，令牌也随机生成），并写入 `.mcp.json`。这是
Claude Code 自己的约定，GitHub Copilot 也会原样读取它。随后，它还会为 Cursor、
OpenCode、Gemini CLI、Codex CLI、Trae 或 Kimi Code 各自写入一份匹配的 MCP
配置——但只有这个工具自己的标记（它会创建的目录，或者已经拥有的配置文件）已经
出现在这个仓库里、或者出现在这台机器上，才会写入。Qoder 与 CodeBuddy 不需要
额外的文件：两者都读取项目自己的 `.mcp.json`，所以 `init` 只把这一点说出来，
而不是再写一份。

令牌写在哪里，取决于每个客户端能做什么。`.mcp.json`、`.cursor/mcp.json` 和
`.trae/mcp.json` 直接携带令牌——Cursor 和 Trae 都是从桌面启动的 IDE，没有
shell 环境可供读取——这三个文件都会进入 `init` 维护的 `.gitignore` 段落。
`.opencode.json` 与 `.gemini/settings.json` 在 `init` 之前就存在，很可能已被
提交，因此它们改为按各自客户端的语法写入一个环境变量引用（`{env:DRSG_TOKEN}`、
`$DRSG_TOKEN`），正如 Codex 条目一直采用的 `bearer_token_env_var`，以及
Kimi Code 通过写下变量名的 `bearerTokenEnvVar`；`init` 会打印出在这里启动这些
客户端之前需要执行的 `export DRSG_TOKEN=$(drsg token --unhide)`。这一行从
`.mcp.json` 里读出令牌，而不是把令牌本身打印出来，因为 `init` 的输出会留在终端回滚、
CI 日志和智能体的对话记录里。负责读回令牌的是 `drsg token`，因此这一行不依赖任何额外
安装的工具；当这个目录尚未运行过 `init` 时，它也会直接说明该怎么做。

**`drsg token` 默认只打印遮蔽后的形式**——`AAAA…LmXw <40 characters>`，足以分辨不同
仓库持有的是哪一个令牌，又不足以拿去使用。`--unhide` 才会打印令牌本身，专供上面那种
命令替换使用：此时令牌直接进入环境变量，不会出现在屏幕上。若令牌太短，两端字符就会
泄露过多，这时会被整体遮蔽。

Trae 把项目级 MCP 放在 **Settings > Beta > Enable Project MCP** 之后，没有打开
这个开关时，`init` 写入的文件不会生效；`init` 打印的那一行会提醒这一点。

对 Claude Code，它还会安装两个钩子：写在仓库的 `.claude/settings.local.json`
（每个用户自己的文件，不会进入团队共享的代码树）里，脚本放在插件库旁边。配置
告诉智能体图在哪里；钩子告诉它*何时*去用。`SessionStart` 钩子把规则放进智能体
的上下文——每个代码问题先问 drsg，shell 是最后手段——恢复会话和压缩上下文之后
它仍然在。`PreToolUse` 钩子在智能体对代码执行 `rg`、`grep`、`cat` 或 `sed -n`
的那一刻，改为指出能回答这个问题的动词。命令前加一个 `DRSG_RAW=<理由>` 即可原样
执行，而说出理由就是它全部的代价：`git` 指历史，`outside` 指任何 plane 都不持有
的文件，`mine` 指自己的日志，`logs` 指程序输出，`lag` 指本次会话刚改过的文件。
文档与配置没有对应的理由：plane 挂载的代码树持有其中的每一个文本文件，`grep` 和
`snippet` 回答 markdown 或 TOML 的问题与回答 Rust 的问题一样直接，而曾经声称相反
的 `=notcode` 已经废弃——它会在被输入的那一刻得到纠正，而不是被放行。不带理由的
`DRSG_RAW=1` 留给以上都叫不出名字的那一种情况，并且会被计数而不是默许——每第
二十五次重新打印一遍动词表，随后紧接着的重试照常通过（间隔由 `DRSG_NAG_EVERY`
决定）。重定向和 heredoc 是写入，直接放行；而*模式*里带箭头（`rg '>'`）或带这个
逃生口本身（`grep -n DRSG_RAW=1 x.rs`）的搜索仍然是搜索，照样会被改道——只有真正
位于命令开头的环境变量赋值才算逃生口。其他宿主没有钩子机制，它们从服务端自身的
MCP instructions 里得到同一条规则——每个宿主都会把它放进系统提示。

```console
$ drsg init
plane 'myrepo' bootstrapped — serve watch pid 48213, http://127.0.0.1:51900/mcp
  + wrote ./.mcp.json
  + Claude Code: hooks in ./.claude/settings.local.json — a shell search or read on code is redirected to the drsg tools (DRSG_RAW=git|outside|mine|logs|lag <command> passes unremarked; bare DRSG_RAW=1 is counted)
  + Cursor: wrote ./.cursor/mcp.json
  + Gemini CLI: wrote ./.gemini/settings.json (no token inside it — export DRSG_TOKEN=$(drsg token --unhide) before launching `gemini` here)
```

令牌的去向取决于各客户端能做什么：`.mcp.json` 与 `.cursor/mcp.json` 直接写入令牌
（Cursor 是桌面应用，启动时没有可读取的 shell 环境），并被加入 `init` 维护的
`.gitignore` 块；`.opencode.json` 与 `.gemini/settings.json` 在 `init` 之前就已存在、
多半已提交，因此只写入该客户端自身语法的环境变量引用（`{env:DRSG_TOKEN}`、
`$DRSG_TOKEN`），与 Codex 条目一样——`init` 会打印启动这些客户端前要执行的
`export DRSG_TOKEN=…`。

**服务进程没了，就再运行一次 `drsg init`。** 它在后台启动 `serve watch`，并把这个
进程的地址与令牌记录在 `.mcp.json` 里；但没有任何东西会重启它——MCP 的 `http` 条目
告诉客户端去哪里连接，而不是去启动什么，所以没有哪个智能体会把它拉起来，它也不会在
重启、崩溃或被杀掉之后存活。重新运行 `init` 就是恢复的办法，而且任何时候运行都是
安全的：它会先探测记录下来的端点（`GET /health`，服务端正是为此让这个端点免鉴权），
服务还活着就原样保留、连数据库都不打开，服务已经死了则用**同一个**地址和令牌重启，
并且不重新解析源码树——平面会从它记录的提交继续。

```console
$ drsg init                       # 已在运行：无事可做
drsg is already serving . at http://127.0.0.1:51900/mcp — reusing it, the plane is untouched

$ drsg init                       # 重启机器之后：地址与令牌都不变
plane 'myrepo' restarted — serve watch pid 51002, http://127.0.0.1:51900/mcp
```

复用这条路径上不打开数据库，正是它可以安全地对着一个已在运行的服务执行的原因：一个
平面同一时刻只允许一个进程打开，若 `init` 为了检查而去打开它，那本身就成了它要避免的
那次冲突。重启前后每个智能体的配置都依然有效，因为地址和令牌是从 `.mcp.json` 里恢复
的，而不是重新生成的；如果那个记录下来的端口此时已被别的进程占用，`init` 会换一个空闲
端口并明确说明。想让端点彻底固定下来，就在 `drsg.toml` 的 `[server]` 下写死 `addr`
与 `token`。

**`--rebuild` 会丢弃平面并重新读取整棵源码树。** 一个源文件意味着什么，是由解析器
插件决定的；因此升级过的插件只有在平面重新经它折叠之后才会体现出来——续跑的平面对
那些此前已经看过的文件，保留的仍是旧解析器的理解。`--rebuild` 会先停掉持有数据库的
服务进程（它同时也持有每个插件的旧副本），从整棵树重建，然后在同一地址、同一令牌上
回来，因此任何智能体的配置都不会在脚下发生变化：

```console
$ drsg plugin install rust        # 更新版本的解析器
$ drsg init --rebuild
stopping serve watch pid 51002 — the plane is about to be rebuilt
plane 'myrepo' rebuilt — serve watch pid 51188, http://127.0.0.1:51900/mcp
```

一如既往，只重建事实：嵌入向量会在下一次 `drsg digest` 时回来。

所以：每个仓库运行一次，此后只要服务没了就再运行一次；而当某个插件改变了源码树的
含义时，就带上 `--rebuild` 再运行一次。

## 事实为智能体带来什么

依赖 grep 工作的智能体，每个问题都要重建一遍结构：搜索、打开文件、阅读、推断谁
调用了什么，再来一遍。已图化的平面把这份工作提前做完了，只做一次，由解析器完成。
于是结构性问题就变成了**一次往返**，而不是一轮搜索加阅读的循环。

十三个动词承担主要工作，在 MCP（[第 8 章](./mcp.md)）与 CLI（[第 7 章](./embedded-cli.md)）
上完全一致——`grep`、`snippet` 与 `recall` 读取平面被解析自的那棵源码树，平面若未
记录，则由 `--root` 指明：

| 动词 | 它回答的问题 |
|---|---|
| `context` | 关于一个符号的一切——定义、带调用位置的调用者、被调用者、引用，以及在没有任何边相连时按跨度包住它或被它包住的那些节点——首选动词 |
| `search` | “我不知道名字”：在平面的向量嵌入上做语义 top-k |
| `describe` | 一个符号的属性——只看节点的轻量视图 |
| `grep` | 在被监视的源码树上做文本检索，文档与配置和代码一样在内——字面或正则，可按路径限定、带上下文行，每个命中标出所在符号；该树的 ignore 文件排除掉的内容除非指定 `all_files` 否则不在搜索范围内；有界且带计数 |
| `trace` | 一个符号如何到达另一个：图中记录的最短调用路径 |
| `impact` | 影响范围：所有能到达该符号的东西，按距离分组，解析无法确定绑定的那些只计在总数旁边、不计入总数——加上 `--across` 后，还包括这个半径触及了哪些其他仓库 |
| `fathom` | 一个符号身处怎样的地方：几跳之内的区域，按标签与边类型计数，并给出枢纽 |
| `snippet` | 一个符号的源码文本，或文件的某个行区间（`path:start-end`）——智能体不再需要的那条 `sed -n` |
| `recall` | 某次提交时代码的样子——一个文件、一个符号当时的声明、那棵树上的检索，或两个修订版本之间的差异——智能体不再需要的那条 `git show` 与 `git log -p` |
| `history` | 代码背后的仓库：HEAD 在哪里、分支与标签指向什么、哪些被变基过，以及最新的提交 |
| `deployed` | 某个运行中的东西是由哪次提交构建的，以及哪些东西在跑某次提交——把清单构成的运维平面连到它旁边的历史平面 |
| `runs` | 针对这个仓库录制的智能体运行，按任务列出——有多少次、在多少个环境中、到达了多少种不同的结局 |
| `diverge` | 某个任务的各次运行在哪里分开，以及每个分支在那里说了什么 |
| `compare` | 两组运行相互对照——每项检查的通过率、各自走过的轨迹、调用数与令牌数——并说明每处差异是否已有定论 |
| `affected` | 一次改动所波及的测试——工作区中尚未提交的改动，或 `<修订>..HEAD`——于是一次运行的范围由改动决定，而不是整个测试套件；它会自陈这是一个下界，而 `--safe` 把省下的时间换回确定性 |
| `wire` | 什么在提供某个 HTTP 路径、什么在请求它——跨平面内的每种语言匹配，也跨它所附着的平面 |

`grep` 与 `snippet` 只打开它们所属那棵树之内的文件——服务端所监视的目录，或某个
平面被摄取时所依据的那个目录——并拒绝任何离开它的路径（`..`、绝对路径、指向检出
之外的符号链接）；stdio 与共享服务端在这一点上的差别见[第 8 章](./mcp.md)。

每个回答都是紧凑的、每行一条事实的文本，尺寸是按模型的上下文窗口定的，而不是按
终端。`context` 会收紧各分组的条数上限，把自己保持在固定预算之内，并写明省略了
什么。

在 `serve watch` 之下，图会跟踪每一次提交。变更过的文件重新经过插件，平面随之
就地更新：新符号被创建，消失的符号被删除，边被改写，最终收敛到和一次全量重新
图化完全相同的结果。每个回答都以 `synced: commit <sha>` 开头，智能体因此知道
自己推理的是*哪一版*代码。工作区里未提交的修改，在真正提交之前都不可见，而回答
会通过注明提交号把这一点说清楚。

历史是另一半。对 git 检出目录的图化还会写入 `<name>_git`，而 `recall` 能读出该
平面所记录的任意一次提交时的代码——按 sha、分支、标签、日期或 `HEAD~n` 指定——
于是“重构之前这个函数是什么样子”只需一次调用，无需检出旧版本。符号的位置由当时
的文件重新解析得出，而不是沿用今天的行号；那次提交中并未声明的符号会被如实报告为
不存在，并列出该文件当时声明了什么。

运维是第三个平面。对 Compose 文件、Kubernetes 清单或 Terraform 配置的图化会写入
`<name>_ops`——工作负载、容器、它们运行的镜像，以及底下那一层基础设施——而
`deployed` 通过两端都会指名的那一个字符串，也就是镜像的标签，把它连到历史上。
只要流水线把修订号写进了那个标签，**“这个服务跑的是哪次提交”**就只是一次调用。
若没有写进去，答案会说清是哪一种原因——浮动标签、只锁定字节而不说明来历的
digest、这里的历史并不持有的修订号——因为一个对这三种情况都回答“什么都没有”的
动词，会让读者无法区分缺口与事实。平面是硬命名空间，所以这是对两个平面的一次
读取，而不是它们之间的一条边。

清单说不出的是：到底谁在调用谁。`ops traces` 把一份 OpenTelemetry 导出折叠成
这个答案——一个 span 与它位于另一个服务中的父 span，就是一条 `CALLS` 边，边上
带着见证它的 span 数量，并标注 `origin: observed`，因为这是这个平面里唯一一条
没有任何文件声明过的边。清单声明过的服务会按清单的叫法命名，边落在 Kubernetes
或 Compose 读取器铸出的那个键上；而调用链里出现、这里却无人声明的服务，会在
`observed/` 下获得属于它自己的节点——**“有什么东西在跑，而我们从未把它写下来”**
由此成为一次查询。父 span 落在此次读取范围之外的那些 span 会被计数并明确说出，
因此得到的依赖集合是一个明说的下界，而不是一份完整性声明。

清单同样说不出某个东西是何时发布的，以及在它之前跑的是什么。`ops deploys` 从
执行发布的那个系统导入这份记录——Kubernetes 中 ReplicaSet 与 ControllerRevision
的导出，或 GitHub、GitLab 项目所列出的部署——每次发布记为一个 `DeployEvent`，
并按环境与工作负载从新到旧串成链。记录是拉取的，而非推送的：drsg 不持有任何
集群或代码托管平台的凭据；导入是幂等的，因此可以在每个部署任务之后运行，之后的
导入会更新已记录发布的状态。一次
发布的修订号取其来源所声明的那个，否则取其镜像标签所携带的那个，从不根据时间
推断。`deployed` 随后从两个方向读取这份记录。对一个工作负载，它列出各次发布及
每次发布带上线的提交——即从被它取代的那次发布的提交到它自己的提交之间的范围；
若发布是向后或向旁走的，则标为回滚或分叉。对一个修订号，它指出每个环境中第一次
带上它的发布，以及最新一次发布是否仍然带着它，于是**“这个修复上生产了没有”**
只是一次调用。一份 Kubernetes 导出只保留最近几个 ReplicaSet，因此一条从某份导出
起始处开始的链，会被明说为一个下界。

在代码上工作的智能体是第四个平面。`drsg replay import` 把录制的运行折叠进
`<name>_runs`：每次模型调用被问了什么、答了什么，记为一条从任务经过环境（系统
提示词与工具）到每条消息的路径。节点的键是它的内容加上父节点的键，因此说了相同
内容的两次运行是同一条路径，树恰好在它们第一次不同处分叉；每次运行各不相同的
东西——令牌数、模型、请求 id、时间戳——记在该运行自己的边上。设置
`CLAUDE_CODE_ENABLE_TELEMETRY=1` 与 `OTEL_LOG_RAW_API_BODIES=file:<dir>` 后，
Claude Code 会录下运行（导入所读取的 `index.jsonl` 需要 2.1.274 或更高版本）；
这些请求体包含整段对话，因此该目录与对话记录同样敏感。在模型看到的对话并未不同的
情况下却在各次运行之间变化的文本——计费头、剩余令牌提示、每个会话各自的临时目录
路径、工具调用 id——会在取键之前被规范化。只有你知道的噪声，例如智能体写进提示词的
日期，写在 `drsg.toml` 的 `[replay.normalise]` 中：每条 `replace` 规则把匹配处替换为
它的 `with`，按字面取值。这样的规则会改变键，因此过宽的规则会把模型看到的不同状态
合并；每次运行都记下导入时所用的规则集，每一跳记下改动了其消息的规则。每个回答还
在该运行通向它的那一跳上带有一个签名 `sig`：它按顺序调用的工具及其参数，未调用工具
时为 `answer`，其中的文字叙述不计入。两次运行即使精确状态从未相遇，也能据此逐步对齐。
`[replay.signature.<tool>]` 可把某个工具的参数排除在签名之外或加以改写；它从不改变键。
随后 `runs`
按任务列出一个仓库的运行，
以及每个任务到达了多少种不同的结局；`diverge` 把一个任务的各次运行放在一起走，
指出它们第一次分开的步骤，以及每个分支在那里说了什么。在环境处分开时，会指名定义
发生了变化的工具，因为提供了不同工具的框架，并不是模型给出了不同的回答——这正是
这个平面要划出的区分：对智能体的一次改动，要拿它各次运行的离散程度来评判，而不是
拿其中某一次。

一次运行是否合格，由你在 `[[replay.check]]` 中规定。`final_matches` 在最终回答匹配
某个正则表达式时通过；`grounded_numbers` 在最终回答中的每个数字都出现在某个工具结果
或用户的话里时通过，两种写法视为同一个数（`1,234.50` 与 `1234.5`），不含数字的回答
也算通过。检查从平面中沿每次运行自己的路径求值，每次运行的结论以 `checks` 存在它的
`Run` 节点上；`replay import --apply` 评判它导入的运行，检查变更后用
`replay check --apply` 重新评判每一次运行。

`compare` 把两组运行相互对照，每组由针对运行自身属性的过滤条件选出：`model=…`、
`session=…`、`source=…`，以及作用于开始时间的 `since=`/`until=`，用 `,` 连接，
因此导入时从不需要给一组运行打标签。对每项检查，它给出两侧的通过率和 Fisher 精确
检验；差异尚无定论时，还给出在该差异大小下每侧大约需要多少次运行才能得出定论。它
列出各条轨迹——每次运行的步骤签名序列——以及每侧走过每条轨迹的次数，逐条检验并按
检验条数做校正；调用相同工具的轨迹以它们第一个不同的步骤加以区分。模型调用数、输入
与输出令牌数给出均值之差的 bootstrap 区间，且仅在每侧至少有五次运行时才计算。正是
这些数字把一次改动与抖动区分开：在设计这个平面所依据的运行中，十次中七次对五次中
两次看起来像是退化，实际并不是（p = 0.33）。

`replay forget <run>…` 删除运行，运行按 `runs` 列出的名称或键指定：每次运行自身的各步
与其 `Run` 节点被删除，其路径上没有其他运行到达的消息也一并删除。任务、环境以及其他运行
经过的每条消息都会保留，因此遗忘一次运行不会改变其余运行所记录的内容。与 `import`、
`check` 相同，在给出 `--apply` 之前它只报告将删除的内容——步数、节点数，以及保留的共享
节点数；MCP 动词 `forget` 以同样方式接受 `apply`。

运行不必等待导出。`drsg serve` 在 `/replay/` 下中继模型 API，智能体只需把 base URL
指向那里，其余一概不变：它发出的内容与生产环境中完全相同，每一次调用在得到应答时
即折叠进 `<plane>_runs`。可读取的格式为 Anthropic Messages、OpenAI Chat Completions、
OpenAI Responses 与 Gemini `generateContent`，流式与非流式均可。

```console
$ ANTHROPIC_BASE_URL=http://127.0.0.1:7700/replay/myrepo/replay/anthropic claude
$ OPENAI_BASE_URL=http://127.0.0.1:7700/replay/myrepo/strict/openai/v1 python agent.py
$ GOOGLE_GEMINI_BASE_URL=http://127.0.0.1:7700/replay/myrepo/record/gemini python gemini_agent.py
```

策略写在 base URL 中。`record` 每次都询问模型。`replay` 在完全相同的状态下返回多数
已录制运行给出的回答；对话一旦离开已录制的树，便询问模型并把新分支录制下来；
`pin:<run>` 则改为返回某一次运行的回答。`strict` 拒绝没有录制回答的调用，并指出对话
离开树的位置上录制了什么，测试正是借此证明对智能体的改动没有走上新的路径。状态必须
完全相同：不同的系统提示或工具列表就是不同的输入，绝不会得到录制的回答。每个回答都
记下其所属调用的系统提示与工具，因此运行中途加载工具的智能体（如 Claude Code 通过
`ToolSearch` 加载）只要加载的是同一个工具，此后的调用仍能得到录制的回答。一份录制
同时服务两类客户端——回答以完整形式保存，调用要求流式时再以流的形式回放。若一次调用
的对话延续了某次运行的最后一个回答，它便延续那次运行，否则开始一次新运行；
`POST /replay/<plane>/run/<name>` 为其后的运行命名，供自行标注运行的测试框架使用，
`POST /replay/<plane>/run` 则恢复为按对话区分运行。这些路由会把调用方自己的 API 密钥
转发给提供方，录制的只有请求体与应答体，从不包括请求头。也正因如此，它们只应答本机——
回环地址的对端、回环的 `Host`、不带浏览器 `Origin`——任何令牌都无法从别处打开它们：
base URL 中的查询串凭据会被多数官方 SDK 拼坏，而一个为了测试才发送某个请求头的智能体，
也就不再是生产环境中的那个智能体。`[replay.upstream]` 可以改变提供方的地址，例如指向
本地一个兼容 OpenAI 的服务。

线程式调用指明此前的某个回答，只携带此后新增的内容：OpenAI Responses 通过
`previous_response_id`，Anthropic 的线程形式通过类型为 `continue` 的 `thread`。中继
保存它已应答的调用，因此会把这类调用按其所代表的完整对话来录制与查找。重放的回答会
得到一个由中继签发的 id，因为没有任何提供方见过它；对该 id 的延续在此处解析，若未命中
而转向模型，则以完整对话发送，不带该 id。延续的若是本服务从未见过的回答——例如重启之前
的回答——`strict` 与 `pin:` 会拒绝它，`record` 与 `replay` 则不加录制地转发。

能够自行上报调用的智能体，无需改动 base URL 即可被记录。每个智能体的运行以其名称作为
`source`，实时运行只会延续同一来源的运行。

| 智能体 | 方式 | 来源 | 可由 `replay`/`strict` 提供 |
|---|---|---|---|
| Claude Code | OTLP 日志，`OTEL_LOG_RAW_API_BODIES=1` | `claude-code` | 是 |
| CodeBuddy Code | OTLP 追踪，`OTEL_LOG_RAW_API_BODIES=1` | `codebuddy` | 否 |
| OpenCode（任意 AI SDK 应用） | OTLP 追踪，`experimental.openTelemetry` | `ai-sdk` | 否 |
| pi | `integrations/pi/drsg-replay.ts` | `pi` | 是 |
| Codex | 对 `CODEX_ROLLOUT_TRACE_ROOT` 执行 `replay import --from codex` | `codex` | 否 |
| CodeBuddy Code、pi | `replay import --from codebuddy` / `--from pi` | `codebuddy` / `pi` | 否 |

将导出器指向 `http://127.0.0.1:7700/replay/<plane>/otlp`
（`OTEL_EXPORTER_OTLP_ENDPOINT`）：`/v1/logs` 与 `/v1/traces` 接受 JSON 或 protobuf
编码的 OTLP/HTTP，可经 gzip 压缩；被拒绝的内容——在智能体内容上限处被截断的请求体、
本服务从未见到其开端的线程化调用——以 OTLP 的 `partial_success` 应答，由导出器报告。
只有当记录下的内容正是客户端收到的请求体时，应答才会被提供：Claude Code 导出响应体，
pi 的扩展导出提供方自身的流事件，后者按代理组装中继流的方式组装。CodeBuddy Code、
AI SDK、Codex 以及 pi 的会话文件保存的是智能体对应答的记述；这些运行与其他运行一样
可以比较和分叉，但不会被重放。pi 的会话文件也不含工具定义，因此从中导入的运行以空的
工具列表作为键。

有两处限制来自智能体本身。CodeBuddy Code 在 60 KB 处截断内联请求体，且没有设置可以
提高这一上限；较长的对话请使用 `OTEL_LOG_RAW_API_BODIES=file:<dir>` 记录，再执行
`replay import --from codebuddy`。`opencode run` 在最后一个 span 导出之前即退出，因此
每个任务的最后一次调用都会丢失；请改用代理模式记录 OpenCode，即把其提供方的 `baseURL`
指向 `/replay/<plane>/record/openai/v1`（或 `…/anthropic`），这样每一次调用都会保留，
且各自带有可供重放的请求体。

重放的模型会请求调用工具，而一次真正去运行工具的重放就不再是重放：同一个文件读两次，
读到的是两次各自当时的内容。`drsg replay mcp` 放在智能体配置中 stdio MCP 服务器命令
所在的位置，服务器自己的命令写在 `--` 之后：

```json
{ "mcpServers": { "fs": {
    "command": "drsg",
    "args": ["replay", "mcp", "--plane", "myrepo", "--name", "fs",
             "--", "npx", "@modelcontextprotocol/server-filesystem", "."] } } }
```

除 `tools/call` 之外，每条消息都原样通过；`tools/call` 则交给 `drsg serve`，按智能体
最近一次经 `/replay` 发出的模型调用所用的策略处理。在 `record` 下由服务器应答，其结果
作为 `ToolResult` 节点保存在请求它的那个模型回答之下，经一条注明运行的 `CALLED` 边
相连。在 `replay` 下，已保存的结果不经服务器直接返回，并以 `_meta.drsg.replayed_from`
标明它来自哪次运行；录制中从未发生过的调用则交给服务器并录制下来。在 `strict` 下，
这样的调用被拒绝，以一个指出工具与服务器的 MCP 错误应答。在开始录制工具调用之前录下的
运行，仍以智能体回传给模型的 `tool_result` 保存每个结果；重放时返回这段文本并标为
`derived`，因为它是智能体手中的副本，而不是服务器给出的结果。服务器的握手
（`initialize` 与 `tools/list`）同样会保存，因此加上 `--stand-in` 时，垫片直接从平面
应答握手，仅当某次调用没有已保存的结果时才启动服务器——从不触及该工具的重放也就从不
启动它。不属于 MCP 服务器的工具——智能体自身代码调用的函数——由
[SDK](./sdk.md#录制与重放智能体) 录制与重放，它们以同样的方式包装每个函数。

一次运行是对智能体代码在当时状态下的一次测量，因此每次运行都被放到仓库的历史中。它在
第一次调用时，依据平面所图化的那个仓库打上戳记：`base` 是工作树所在的提交，`tree` 是
该工作树若提交会得到的 git 树，`rev` 是实际运行的代码所属的提交——仅在能精确确定时
才设置，因此在未提交代码上的运行有 `base` 而没有 `rev`。当后来某个提交的树恰好就是
一次运行自己的树时，该运行无需请求即被归位到这个提交上：`drsg serve` 每同步一个提交
都会检查一次。与实际运行的代码并不完全相同的提交——部分提交、运行之后又做的修改——
不会归位任何运行，此时由 `replay stamp <run>… --rev <rev> --apply` 手工指定，并把该
运行标为 `rev_by: hand`；`tree:<prefix>` 指定在同一个工作树上做出的全部运行。超过
8 MiB 的未跟踪文件不计入树，该树随即被标为不完整。`compare` 可以据此选择：`rev=` 为
代码精确所属的提交，`base=` 为运行所基于的提交，`dirty=true` 为在未提交代码上的运行；
每一项都经 `<name>_git` 解析，因此分支、标签或 `HEAD~3` 都可以指定一侧：

```console
$ drsg replay compare rev=v2.3.0 --vs dirty=true --plane myrepo
```

有些结果无法用正则表达式评判。`[[replay.judge]]` 改为把一条评分标准交给模型：

```toml
[[replay.judge]]
name = "region"
rubric = "The answer names the region with the highest revenue."
provider = "ollama"        # `drsg ask` 接受的任意提供方；默认 openai
model = "gemma4:e4b"
against = "south"          # 用于校准它的检查；默认为全部检查
samples = 3                # 每次运行询问的次数；以多数为结论
min_runs = 20              # 校准需要双方都评判过的运行数
min_kappa = 0.6
```

`replay judge --plane myrepo --apply` 向模型展示每次运行的任务、智能体得到的内容——
它的用户轮次与工具结果，优先保留最新的，每条 2,000 字符、总计 20,000 字符——它的最终
回答以及评分标准，并从回复的第一行读出 PASS 或 FAIL。每个样本缓存在该运行的最后一条
消息上，键为模型名与提示的哈希，因此结局相同的运行共享样本，再次运行只请求尚缺的样本，
改写评分标准则从头开始。失败或两者都未给出的回复会被报告，但不缓存。样本多于一个时，
以多数为结论；票数持平则没有结论，报告还给出重复询问时结论翻转的比例。不带 `--apply`
时它不询问模型，只报告应用时需要发出多少次调用。

评判者可信的程度，仅限于它与已被信任之物一致的程度。每份报告给出它在双方都评判过的
运行上与所对照检查的一致情况，以及 Cohen's κ——后者扣除了仅凭偶然就会出现的一致；
任一方对所有运行都给出同一结论时，κ 为 `n/a`，因为此时没有可度量的东西。两个阈值都
满足后，评判者即为*已校准*，只有此时 `compare` 才检验它的结论，作为名为
`<judge> (judge)` 的一行；未校准的评判者连同其数字一并列出，但不参与比较。这个阈值并非
形式：在三次录制的 Claude Code 运行上，一个 4B 本地模型被问到回答是否给出了美元金额时，
对一个以 `$2,744.50` 开头的回答每次都答“否”，与检查在三次运行中只有一次一致（κ 0.00）；
同一个模型被问到第一句话是否含有 `$` 时，则在每次运行上都一致（κ 1.00）。评判之前请先
运行 `replay check --apply`，因为校准读取的是检查已存储的结论。

Web 界面的 [Runs](./web-ui.md#runs运行) 视图按本章所述绘制一个任务的各次运行：一棵树，
每个共享的轮次只出现一次，运行第一次出现差异处即为分叉。

## 路由：图不再止于一个仓库的地方

一条调用边需要解析器看得见的被调用方，而一次 HTTP 请求没有：页面调用
`/api/v1/orders/42`，处理它的却是另一种语言写的控制器，往往还在另一个仓库里，
两者之间只有一个字符串。这样的图里两个文件都在，却没有任何连接。

每种语言声明路由的写法各不相同——带路径的注解（`@GetMapping`、`@app.get`、
`#[get]`）、以方法名表示动词的注册调用（`app.get('/x', h)`、`r.GET`、
`http.HandleFunc`），或是带路径参数的客户端调用。插件把这三种写法统一记录到
本就存在的那个符号上：声明记为 **`serves`**，调用记为 **`requests`**，都是
`VERB /path/{}` 的形式，每个可变段都归约为 `{}`。目前 Go、Java、Python、Rust
与 TypeScript 插件会写入它们。

图中不会新画任何东西。没有 `Route` 节点，也没有 `SERVES` 边——合成出来的边会把
一个猜测固化下来，而运行时拼出的路径正是猜测。`wire` 在每次调用时计算这一对应
关系，并报告它无法匹配的部分：到不了任何声明的请求、没有人请求的声明（一个死端点，
这本身就有价值），以及源码中从未声明的前缀。未写出动词的一侧会匹配该路径上的
所有动词，**并且会把这一点说出来**。

`attach` 是另一半。前端与后端是分开的仓库，因此也是分开的平面；一条附着记录下
把它们连起来的那一条事实——*本平面可以询问那个平面*。它自身不携带任何词汇：问题
是什么、两侧按什么键匹配，都属于提问的那个动词——因此任何需要跨图的动词读的都是
同一条记录。

```console
$ drsg attach fe --plane be --both     # 本实例上的两个平面，双向
$ drsg attach front --plane be --url http://127.0.0.1:36500 --as fe
$ drsg attachments --plane be --probe  # 它们现在各自是否应答？
```

本实例上的平面直接读取。由另一个 drsg 提供服务的平面通过 `plane.query` 读取——
那是每个 drsg 早已提供的读取方法——因此跨实例既不新增协议，也不新增 SDK 方法；
联系不上的附着会连同原因一起列出，而不是被跳过。每一行都会标明它来自哪张图，
因此跨越两个仓库的回答仍然说得清每条事实住在哪里。

> **“附着”的两种含义。** 源码树处于同步状态的平面也被称为已附着
> （`serve watch`、`synced_root`），那指的是一个平面背后的那棵树；而这里的附着
> 指的是本平面可以询问的另一个平面。两者互不相关。

## 一个公共库，以及依赖它的那些仓库

「改这个类会影响哪些业务仓？」问的正是 `impact` 早已回答的那个问题，只是往外
挪了一个仓库。公共库里一个类的改动是局部的，它的后果却不是；而在单个平面里走
出来的半径看不见那些后果。

`impact --across` 把这个问题也在其他图里回答，依据的是**两侧本就已经陈述了的
两个键**——没有新提取任何东西，也没有任何插件需要改动：

| 连接 | 本平面持有 | 依赖方持有 |
|---|---|---|
| **构建** | `Manifest.declares`——它自己的 manifest 所发布的坐标 | 一个以该坐标为键的节点，`version` 与 `scope` 记在 `DEPENDS_ON` 边上 |
| **代码** | 被改动的符号，以及它半径内的每一个键 | 同一个键的替身，带 `External` 标签 |

坐标是*从本平面读出来*的，绝不是映射上去的。一个 Maven 坐标
（`com.acme:common-base`）与一个 Java 包（`com.acme.common…`）之间，不猜就无法
互相映射——这正是 `deps` 插件记录构建依赖、却拒绝把它和任何 import 连起来的原因。
而站在这个库里就无需去猜：它自己的 `pom.xml` 说明了它发布哪个坐标，而依赖方的
`pom.xml` 给它的声明用的是同一个键。

```console
$ drsg impact com.acme.common.BaseEntity --plane commonlib --across all
com.acme.common.BaseEntity  Class  src/main/java/com/acme/common/BaseEntity.java:3-6
depth 1 (1):
  com.acme.common.Dated  Class  src/main/java/com/acme/common/Dated.java:3-5  [EXTENDS]
total affected within depth 3: 1
note: recorded call edges only — calls the parser could not resolve (dynamic dispatch, untyped receivers) are absent, so this is a lower bound.

across  commonlib, svcorders, svcbilling
in svcorders
  declares  com.acme:common-base  2.4.1  [runtime]  pom.xml
  com.acme.common.Dated  ← 1
    com.acme.orders.Order  Class  src/main/java/com/acme/orders/Order.java:5-8  [EXTENDS]
in svcbilling
  declares  com.acme:common-base  2.3.0  [runtime]  pom.xml
2 graph(s) read, 2 hold(s) something: 2 declare(s) a dependency, 1 reach(es) it in code
1 of the 2 key(s) offered are referenced elsewhere
```

`svcorders` 是经由 `Dated` 而非被改动的那个类本身被触及的——那是半径所持有的一
个键，而不只是它的种子。`svcbilling` 声明的依赖停在一个更旧的版本上，并且完全
没有用到它，这同样是一个值得拿到的回答。

两种范围，因为有两种环境以不同方式提出这个问题。只写 `--across` 读的是本平面所
附着的那些平面：显式，而且这是唯一能到达另一个 drsg 的范围。`--across all` 读的
是本实例持有的每一个平面——于是一台被交付了三十个仓库的机器无需任何配置就能被跨
仓追问；空平面与 `…_git` 历史平面不在其中。两种范围都会说明自己读了哪些图，以及
哪些读不到。

不写 `--across` 时，回答逐字节不变。`wire` 无需被要求就跨图，因为一条路由的两半
天然住在不同的仓库里；而一个半径在单个仓库之内**本就是完整的**——加入更多图会改
变那个总数的含义，所以由调用方来说要看多远。

由另一个 drsg 提供服务的图回答的是节点，因为 `plane.query` 返回的就是节点，而版本
是一条关于边的事实。于是它报告自己持有哪些键——这本身就是「它内部有东西引用了这些
键」这句陈述，因为替身只会在有引用把它铸出来的地方存在——并指出读取其余部分的那次
调用：

```console
across  commonlib, far
in far  at http://127.0.0.1:36600
  declares  com.acme:common-base  (the manifest and its version are read there)
  com.acme.common.Dated  ← referenced; what references it is read there
  ask that drsg for the rest: `impact <key> --plane svcorders`
```

它还守住了另一条区分：持有某个键却**不带** `External` 的图并不是依赖方，而是同一份
代码的又一份——被 vendor 进来，或者被图化了两次——它会被报告为 `holds its own`，而
不是被算作一个使用者。

## 在 CI 中：PR 影响面报告

同样这几个动词也能回答评审者的问题——他手上只有一份 diff，没有图。一个合并请求
只得到一条评论：这次改动波及哪些测试、哪些代码在调用它改过的声明、这些声明位于
哪些路由之下——既问每个种子自身，也问包含它的那个类型：Spring MVC 把路由标在
handler 方法上，而 Dubbo 标在导出服务的类型上，而一次改动触及的声明通常是方法。

什么都不缓存，因为什么都不需要缓存。图化本仓库——八种语言、11.1 万行——耗时不到
三秒，不构建这里的回答所需之外的任何索引，也不调用任何模型，因此每次运行都在
head 提交上重新建图。这比维持一份热图更省，也正是这个回答不可能过期的原因。

```console
$ drsg digest . --apply --code-only --no-embed --no-git --plane ci
$ drsg affected --plane ci --vs "$BASE" --report
$ drsg affected --plane ci --vs "$BASE" --seeds |
    while read -r sym; do drsg impact "$sym" --plane ci --report; done
```

`--report` 把一个动词的回答渲染为 Markdown；而当它**无事可报**时，则一个字都不
输出：没有任何东西到达的符号、不在任何路由上的声明、根本没有点到任何声明的改动。
于是模板只要判断一个文件是否为空，就能决定某个小节该不该出现，而不必去匹配可能
被改写的文字。`--seeds` 只打印改动所触及的声明键名，一行一个，别无他物——正是上面
那个循环所读取的东西。

这三个动词在 MCP 上也接受同样的 `report` 参数，于是被要求亲自写这条评论的智能体
产出的是同一份 Markdown。`--seeds` 则只留在命令行：一串裸键名是循环的输入，而不是
一个回答。

各种注记沿用紧凑输出的原话，只是改为引用块。智能体得到的提醒，评审者同样有权
得到——记录下来的边只是一个下界；一个仅通过动态分发到达改动的测试，没有可供查找
的边——所以报告里写的是同一句话，而不是一句更缓和的话。

drsg 随发布一并提供一个 GitHub Action 与一个 GitLab CI 模板，位于
[`ci/`](https://github.com/wangyingsm/dr-strange/tree/master/ci)：Action 写入
job summary，并让同一条评论保持最新；模板产出一份构件以及一条合并请求备注。两者
都只是围绕上面这几个调用的几行 shell，每个输入项都记录在 `ci/README.md` 中。

## 诚实是基石

智能体会依据工具的回答直接行动，所以这个家族的规则——*错误的边比缺失的边更糟*——
塑造了每一个回答：

- **歧义的名字从不猜测。** 两个符号都叫 `delete_node`？回答是候选清单，用精确键
  重试只多花一次调用——比一个被信心十足地采纳的错误答案便宜得多。
- **调用清单是一个明示的下界。** 解析器没能解析的调用，会变成带原因的
  `UnresolvedRef` 条目，直接呈现在 `context` 里。于是"谁调用了它"这个问题，回答
  会带着未解析的残余一起返回，而不是被悄悄缩短。
- **图在回答之内点明自己的盲区**：诚实脚注、`synced:` 行、省略计数。智能体可以
  自行决定何时回落到 `grep`；`grep` 动词就在同一套工具里，回落只是多一次往返，
  不用换工具。

在与 ripgrep 工作流、以及两款开源代码图 MCP 工具的基准对比中，条件是一致的：
同样的语料、同样的任务，每个智能体只用一种工具。结果是，这套组合完成了每一种
任务形态（调用者、影响面、调用链、复合审计），每项任务只需 2–4 次工具调用，
边际 token 开销最低，而且是唯一一个会在回答中明示自身边界的工具。方法与完整
表格见
[AGENT-BENCHMARKS.md](https://github.com/wangyingsm/dr-strange/blob/master/AGENT-BENCHMARKS.md)。

## 为新语言构建插件

插件系统是开放的：依照 SDK 构建的社区解析器，与官方插件以完全相同的方式安装、在
完全相同的沙箱中运行，遵循同一份[契约](./plugins.md#契约)与同一条
[不得调用 LLM 的规则](./plugins.md#插件不得调用-llm这是规则)。每个官方插件都
遵循同一种模式，也是给新插件最值得借鉴的建议：包装一个**成熟的、最好是该语言
公认的解析器**（syn、swc、ruff、tree-sitter），而不是自己动手写一个；把解析器
保持成普通的原生库，外面只套一层薄薄的组件封装，这样它的测试完全不需要 wasm
工具链。

### Rust

依赖 SDK，实现两阶段契约；没有跨文件工作的格式也可以只实现单函数的简化接口：

```toml
[dependencies]
dr-strange-ext = { git = "https://github.com/wangyingsm/dr-strange-extension" }

[lib]
crate-type = ["cdylib"]
```

```rust
use dr_strange_ext::{Input, Manifest, Output, OutputExt, Simple, host, node, output, simple_plugin};

struct MyPlugin;

impl Simple for MyPlugin {
    fn describe() -> Manifest {
        Manifest { name: "mine".into(), version: "1".into(), extensions: vec!["xyz".into()] }
    }

    /// One subject at a time; the SDK derives parse/assemble from this.
    fn process(subject: Input, _options: &[(String, String)]) -> Result<Output, String> {
        let mut out = output();
        if let Input::Files(paths) = subject {
            for path in paths {
                let bytes = host::read(&path)?;
                out.nodes
                    .push(node(&path, "Thing").prop("bytes", bytes.len() as i64).build());
            }
        }
        Ok(out.finish())
    }
}

simple_plugin!(MyPlugin);
```

```console
$ cargo build --release --target wasm32-wasip2
$ drsg plugin install target/wasm32-wasip2/release/my_plugin.wasm
```

真正的语言解析器会直接实现生成出来的 `Guest` trait：`parse` 每块返回一个序列化
的部分结果，`assemble` 在全部部分结果之上做跨文件解析，还会通过宿主绑定拉取
相邻文件。官方的 `plugins/rust` 就是一个现成的完整范例。

### Go

实现 `ext.Plugin` 接口，用 TinyGo 构建（≥ 0.41，`wasm-tools` 需在 `PATH` 上）：

```go
package main

import ext "github.com/wangyingsm/dr-strange-extension/sdk/go"

type mine struct{}

func (mine) Describe() ext.Manifest {
    return ext.Manifest{Name: "mine", Version: "1", Extensions: []string{"xyz"}}
}

func (mine) Parse(subject ext.Subject, options map[string]string) ([]byte, error) {
    // Pull files via ext.List / ext.Read; serialize your partial.
    return []byte{}, nil
}

func (mine) Assemble(partials [][]byte, options map[string]string) (ext.Output, error) {
    return ext.Output{Nodes: []ext.Node{{Key: "k", Label: "Thing"}}}, nil
}

func init() { ext.Register(mine{}) }
func main() {}
```

```console
$ tinygo build -target=wasip2 -scheduler=none -gc=leaking \
    --wit-package ./wit --wit-world drsg:preprocess-build/plugin-go -o mine.wasm .
```

这些构建参数每一个都有各自的作用（扩展仓库的 `justfile` 解释了原因）。Go SDK
里贯穿一条规则：凡是从 ABI 里取出来的数据，要先复制再使用，因为 `cm` 切片只是
一个视图，垃圾回收器可能在你使用的时候把底下的数据挪走。

### 好解析器要保持什么

[家族承诺](./plugins.md#每个官方解析器的承诺)虽是约定，但智能体的信任建立在
它们之上，新插件应当逐条保持：用语言自己的全限定名作键、每条事实带 `file`/`line`、
每条边带解析印记、用未解析台账代替猜测、树外代码用 `External` 替身。用该语言
生态中的真实源码对解析器做原生测试。构建前运行 `just check-wit`，确保契约的受控
副本与规范副本一致。

想把它提供给所有人：贡献先从在[扩展仓库](https://github.com/wangyingsm/dr-strange-extension)
开一个 issue 开始，写明你打算包装的解析器，再以 `plugins/<名称>/{parser,component}`
的形式落地，并附带原生测试套件。CI 会在每次推送时构建所有组件、运行所有测试。
