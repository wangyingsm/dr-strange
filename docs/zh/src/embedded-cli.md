# 嵌入式命令行

`drsg` 是命令行界面。它**直接**打开数据库，属于嵌入式访问，而不是连到某个正在运行的
服务，因此适合本地脚本化、批量导入、检视、备份与运维。每次调用都接受一个全局的
`--db <路径>`（默认 `graph.drsg`）；多数命令还接受一个 `--plane`（默认 `startup`）。

由于它在进程内打开数据库，`drsg` 无法操作一个已经被 `drsg serve`（或另一个 `drsg`）
打开的数据库：数据库会取得一把排他锁，第二次打开会直接报错，而不会把数据库弄坏。并发
访问请改用面向该服务的 SDK 或 RPC 接口，命令行只用于离线操作。

## 命令参考

| 命令 | 用途 |
|---|---|
| `init [--dir] [--rebuild]` | 为智能体引导本仓库：图化、以分离方式拉起 `serve watch`、写出 `.mcp.json`（见[第 10 章](./coding-agent.md)）。在不含 `digest` 特性的 `--no-default-features` 构建中，它退化为创建一个空数据库——多数命令也会在首次使用时创建 |
| `plane list \| create \| drop \| show` | 平面生命周期 |
| `import <文件> --plane` | 加载 JSONL 节点/边 |
| `export --plane` | 将一个平面导出为 JSONL |
| `get <节点> --plane` | 按 id 或 `@外部键` 获取一个节点 |
| `query <计划> --plane` | 运行一个序列化的逻辑计划（JSON，或 `-`） |
| `cypher <查询> --plane` | 运行一条 openCypher 子集语句（或 `-`） |
| `catalog [--plane]` | 打印软 schema（单个平面或整个数据库） |
| `algo <名称> --plane` | 运行一个图算法 |
| `hybrid <查询> --plane` | 融合的向量 + 关键词 + 图邻近度检索 |
| `index ensure \| keyword` | 声明一个向量或关键词索引 |
| `ask <问题> --plane` | 自然语言查询 |
| `digest <文件\|目录\|url> --plane [--mode]` | 导入一篇文档、一个代码仓库，或一个页面及其链接 |
| `ops traces --from <导出文件> \| --url <实例> --plane [--apply]` | 把 OpenTelemetry 的 span 折叠成它们所见证的服务依赖：写入 `<plane>_ops` 中的 `CALLS`，并标注 `origin: observed`。`--from` 读一份 OTLP/JSON 导出，`--url` 从 OpenObserve 拉取一个时间窗（`--org`、`--stream`、`--since 1h`、`--limit`，凭据由 `--token-env` 指定的环境变量提供，默认 `DRSG_OTEL_TOKEN`）。与 `digest` 一样，默认只做预演 |
| `ops deploys --from <导出文件\|-> --format k8s\|github\|gitlab\|generic --plane [--env] [--project] [--workload] [--apply]` | 把发布记录导入 `<plane>_ops`：每次发布一个 `DeployEvent`，以 `DEPLOYED` 连到其工作负载，以 `USES_IMAGE` 连到它发布的镜像，以 `SUPERSEDES` 连到被它取代的那次发布。`k8s` 读取 `kubectl get rs,controllerrevisions -o json`，并需要 `--env`；`github` 读取 `gh api`（REST，或文档给出的 GraphQL 查询）；`gitlab` 读取 `glab api`，并需要 `--project`；代码托管平台的部署不指名工作负载，因此由 `--workload` 说明是哪一个。`generic` 读取流水线自行写出的记录——`{id, workload, environment, commit, status, at}`，可以是单个对象、数组或每行一个——用于自身不保留发布记录的目标；当没有清单声明其指名的工作负载时，会创建该工作负载（`origin: reported`）。导入是幂等的，默认只做预演。`--server <url>` 经由正在运行的 `drsg serve` 导入，而不写 `--db`——该数据库已被服务器锁定；令牌取自 `DRSG_TOKEN` |
| `replay import <导出目录> --from claude-code --plane [--apply]` | 把录制的智能体运行折叠进 `<plane>_runs`：每次运行是一条 `Task → Env → Msg…` 路径，节点以内容和父节点为键，因此说了相同内容的运行共享节点，树在它们第一次不同处分叉；每次调用的模型、令牌数和请求 id 记在该运行自己的 `NEXT` 边上。`claude-code` 读取 Claude Code 的 `OTEL_LOG_RAW_API_BODIES=file:<dir>` 写出的目录；导出中无法归位的调用会被跳过并列出。按运行幂等，默认只做预演 |
| `replay runs --plane [--task] [--session <name>] [--select <filters>] [--limit <n>] [--summary] [--no-text]` | 已导入的运行，按任务列出：每个任务有多少次运行、多少个环境、多少种不同的结局，以及每次运行的调用数、模型和令牌数。`--plane` 可以是代码平面，也可以是它的 `_runs` 平面。`--session` 只保留一个声明名称的运行，或以它开头的每个名称的运行；`--select` 只保留 `compare` 的一侧所选中的运行；`--summary` 每个声明名称打印一行——对话数、实时与来自录制的调用数、令牌数、模型、最早与最晚开始时间，以及来自录制的回答出自何处；`--no-text` 不输出任何消息文本 |
| `replay diverge <任务> --plane` | 某个任务的各次运行在哪里分开，以及每个分支在那里说了什么——共享的步骤计数，每个分支列出走它的运行和其消息摘录；在环境处分开时，会指名定义不同的工具。`<任务>` 是 `replay runs` 给出的键，或任务文本中包含的文字。`--chars <n>` 把每个块截到 `n` 个字符而不是 80，`--full` 完整打印，`--no-text` 只给出角色、块类型、长度和节点键 |
| `replay show <run> [--step <n>] --plane` | 完整打印一次运行：先是环境，然后是每条消息的完整文本、工具调用与工具结果；`--step` 只打印第 `n` 条消息，计数方式与 `diverge` 相同 |
| `replay diff <a> <b> [--unmatched] [--no-text] --plane` | 按任务对照两次执行，每侧是一个声明名称或一个前缀：两侧结局相同的任务只计数，不同的列出两侧的运行键和分开的步骤，某侧运行了多次的任务单独列出，只有一侧问过的任务只计数，加 `--unmatched` 时列出 |
| `replay compare <a> --vs <b> [--task] --plane` | 两组运行相互对照，每组是针对运行属性、用 `,` 连接的 `key=value` 过滤条件（`model=…`、`session=…`，以及作用于开始时间的 `since=`/`until=`，经历史平面解析为提交的 `rev=`/`base=`，以及表示未提交代码上运行的 `dirty=true`；`""` 为全部运行）：每项检查的通过率与 Fisher 精确检验、各侧走过的轨迹，以及调用数与令牌数及其差值的 bootstrap 区间；通过率尚无定论时，给出每侧大约需要多少次运行才能定论 |
| `replay check --plane [--apply]` | 用 `drsg.toml` 中的 `[[replay.check]]` 评判每一次已导入的运行，并把每次运行的结论存到它的 `Run` 节点上；修改检查后再运行一次即可。`replay import --apply` 会对它导入的运行执行同样的检查 |
| `replay judge --plane [--apply]` | 询问模型每次运行是否满足每条 `[[replay.judge]]` 评分标准，并报告每个评判者与其检查的一致情况（运行数、一致数、Cohen's κ，以及重复询问时的翻转比例）；评判者校准后 `compare` 才使用它。样本按模型与提示缓存，只请求尚缺的部分；试运行不询问模型，只统计 `--apply` 需要发出的调用数 |
| `replay forget <run>… --plane [--apply]` | 删除运行：每次运行自身的各步与 `Run` 节点，以及其路径上没有其他运行到达的每条消息；其他运行共享的内容保留 |
| `replay stamp <run>… [--rev <rev>] [--param <path=value>]… --plane [--apply]` | 为在未提交代码上做出的运行手工打上提交戳记，标为 `rev_by: hand`，或为保存参数之前录制的运行的回答补上当时请求的取值；`tree:<prefix>` 指定在同一个工作树上做出的全部运行，`prefix:<name>` 指定名称以其开头的全部运行。若某个提交的树就是一次运行的树，`serve` 会无需请求地将其归位 |
| `replay mcp --plane --name <server> [--stand-in] -- <command>…` | 智能体配置中代替工具服务器的 stdio MCP 垫片：每个 `tools/call` 经正在运行的 `drsg serve` 录制，或从录制中返回，按智能体最近一次模型调用的策略决定。`--stand-in` 从平面应答握手，仅当某次调用没有录制结果时才启动服务器 |
| `search <查询> --plane` | 语义查找：嵌入查询文本，返回最近的节点 |
| `context \| describe \| trace \| impact \| fathom <名称> --plane` | 已图化代码平面上的智能体动词 |
| `impact <名称> --plane [--depth] [--across [attached\|all]] [--report]` | `--across` 把半径扩到本仓库之外：本平面所附着的那些平面，或本实例持有的每一个平面。`--report` 渲染为可直接贴进合并请求的 Markdown；没有任何东西到达该符号时，什么都不输出 |
| `snippet <名称 \| path:start-end> --plane` | 一个符号的源码文本，或被解析树中任一文件的某个行区间 |
| `grep <模式> --plane [--regex] [--path] [--all-files]` | 在该树上做文本检索，被 ignore 的文件除非指定 `--all-files` 否则不在范围内；每个命中都标出所在的符号 |
| `traverse <键> --plane [--edge-type]` | 一跳（或数跳）之外的邻居 |
| `history [<名称>] --plane [--exact] [--limit]` | 平面背后的代码仓库：HEAD、分支与标签指向、变基、最新的提交。给出符号、路径或目录时，则是改动过它所辖范围的那些提交——通过每次提交所记录的路径，把代码平面连到它旁边的历史平面。加上 `--exact`，则在这些提交各自的修订版本及其第一父提交处读取声明：给出符号时，说明这次提交动的是符号本身还是只动了它周围的文件；给出路径时，则列出该文件中有哪些声明发生了变动；给出目录时，则统计其下共有多少声明发生变动，并按每个文件一行列出这些声明 |
| `deployed [<目标>] --plane [--ops] [--history]` | 某个运行中的东西是由哪次提交构建的，以及哪些东西在跑某次提交：通过镜像标签所携带的修订号，把运维平面连到它旁边的历史平面。导入发布记录后，工作负载会列出各次发布及每次带上线的提交，修订号会指出每个环境中第一次带上它的发布，而一个 `deploy/…` 键则作为那一次发布来回答 |
| `recall <名称> --at <修订> --plane [--vs <修订>] [--pattern]` | 某个修订版本时的代码：文件、行区间、目录或符号；在那棵树上检索；或相对更早修订版本的差异 |
| `affected --plane [--vs <修订>] [--safe] [--depth] [--report\|--seeds]` | 一次改动所波及的测试，按所在文件分组：默认是工作区中尚未提交的改动，给出 `--vs` 则是 `<修订>..HEAD`。这是一个下界——加上 `--safe`，会把改动所触及的包之下的每一个测试都纳入。`--report` 输出可贴进合并请求的 Markdown，`--seeds` 只输出改动所触及的声明键名（见 [`ci/`](https://github.com/wangyingsm/dr-strange/tree/master/ci)） |
| `wire <路径 \| 名称> --plane [--verb] [--report]` | 什么在提供某个 HTTP 路径、什么在请求它；跨平面内的每种语言，也跨它所附着的平面。`--report` 渲染为 Markdown；该名称不声明任何路由时，什么都不输出 |
| `attach <名称> --plane [--url] [--as] [--both]` | 记录本平面可以询问的平面：本实例上的，或由另一个 drsg 提供服务的 |
| `detach <名称> --plane` | 移除一条附着（名称不存在时只做报告，不算错误） |
| `attachments --plane [--probe]` | 本平面附着了什么；`--probe` 会逐个询问远端的附着现在是否应答 |
| `mount <路径> [--as] [--url]` | 立即在一个**正在运行**的 drsg 上提供另一个数据库的平面——这三个动词说的是它的 RPC，而不是打开某个文件，因为存储的锁在服务器手里 |
| `unmount <名称> [--url]` | 停止提供某个挂载，并释放其存储的锁——若有折叠仍在进行中并持有它，会如实说明（名称不存在时如实报告，而不是报错） |
| `mounts [--url]` | 那台服务器提供了什么：每个挂载及其目录与平面，以及每个平面所记录的树 |
| `queries [<id>] [--limit]` | 已经运行过的 Cypher 查询；`cypher --history <id>` 可再跑一次 |
| `vectorize --plane` | 为一个平面的节点生成向量嵌入，以供相似度检索 |
| `plugin install \| list \| remove` | 管理预处理插件（沙箱化的 wasm 解析器） |
| `snapshot <out>` / `restore <in>` | 整库备份与恢复 |
| `stats` / `check` | 汇总计数 / 完整性扫描 |
| `serve [--addr]` | 运行 Web 仪表盘 + JSON-RPC 接口 + MCP 端点 |
| `serve watch [--dir]` | 对外服务，并让代码平面随每次提交保持同步 |
| `update [--bin] [--dir]` | 若有更新的发行版，就把本二进制替换掉 |

被导入的文件可以是 Markdown 或纯文本，也可以是 Word、PowerPoint、Excel、
OpenDocument、RTF、EPUB、CSV 与 PDF；后一类会先转换为 Markdown，让模型读到的是标题、
表格与列表，而不是一堆散乱的字符。格式依据文件内容判断，扩展名写错也不影响。目录会
被逐文件遍历、分发：源码经已安装的解析器插件变成事实，文档则作为散文交给模型。

全局选项为 `--db <路径>`、`--config <路径>`（配置文件，见
[第 2 章](./getting-started.md#配置文件)）与 `--refuse-intact`。

`--refuse-intact` 决定打开数据库时如何处理在末尾之前就已损坏的预写日志。崩溃只会撕裂
日志的最后一条记录，这种撕裂的尾部总是被静默截去。若损坏的记录之后仍有完整的提交，
则属于损坏而非崩溃，来源是磁盘或一次拷贝。默认情况下，打开操作保留损坏之前的全部
提交，丢弃其后完整的提交，并记录一条包含偏移量与条数的警告。加上 `--refuse-intact`
时打开失败、日志保持原样，可以先把文件另行拷贝，再由一次普通打开截断它。`drsg init`
会把该标志传给它启动的 `serve watch` 进程。它只是命令行标志，不是配置项，也不作用于
`drsg-mcp` 或运行时挂载的数据库。

## 平面

```console
$ drsg --db graph.drsg plane create social
$ drsg --db graph.drsg plane list
$ drsg --db graph.drsg plane show social
$ drsg --db graph.drsg plane drop social
```

## 数据进出

导入与导出都用 JSONL：每行一个节点或边，一个平面因此可以经由文件系统往返，也便于跟
其它工具集成：

```console
$ drsg --db graph.drsg import nodes.jsonl --plane social
$ drsg --db graph.drsg export --plane social > social.jsonl
$ drsg --db graph.drsg get @ada --plane social
```

节点的 `external_key` 是它在平面内的身份标识，因此 `--on-conflict` 决定了当导入的键
已经存在时的处理方式：

| 策略 | 效果 |
|---|---|
| `error`（默认） | 不导入任何内容，并列出发生冲突的键 |
| `skip` | 保留已有节点，丢弃传入的那一行 |
| `update` | 覆盖已有节点的属性；若该行带有 `labels`，一并覆盖标签 |

```console
$ drsg --db graph.drsg import nodes.jsonl --on-conflict update
imported 0 nodes, 0 edges, 2 existing updated
```

在 `skip` 与 `update` 下，文件中的边仍会解析到平面中已存在的节点，因此关系可以挂载到
既有数据上。边本身不带键，所以总是追加写入。这一策略约束的是节点身份，而不是边的
去重。没有 `external_key` 的行不可能发生冲突，始终会被插入。

## 查询

一条语句既可以是 openCypher 子集，也可以是一个序列化的计划；两者均接受 `-` 以从标准
输入读取。`--param` 将一个 `$name` 占位符绑定到一个 JSON 值：

```console
$ drsg --db graph.drsg cypher --plane social \
    'MATCH (p:Person) WHERE p.age >= $min RETURN p' --param min=18

$ drsg --db graph.drsg query - --plane social < plan.json

$ drsg --db graph.drsg catalog --plane social
```

每一条成功执行的查询都会被记录下来——无论它来自 CLI、仪表盘，还是通过 MCP 发起的
智能体。`queries` 按时间倒序列出已执行的查询，每行包含 id、时间、平面以及折叠为单行
的查询文本；带上 id 则单独打印该条查询的原文。`cypher --history` 会重新执行一条已
记录的查询，并默认使用它当初所针对的平面，除非 `--plane` 另有指定：

```console
$ drsg --db graph.drsg queries --limit 5
4	2026-09-05 08:14:02Z	social	MATCH (p:Person) WHERE p.age >= $min RETURN p
3	2026-09-05 08:11:47Z	social	MATCH (p:Person) RETURN count(*) AS people

$ drsg --db graph.drsg queries 3 > last.cypher
$ drsg --db graph.drsg cypher --history 3
```

历史记录有容量上限——默认为两百条——新记录到来时最旧的一条会被清除。重新执行最近
一条已记录的查询只会更新它的时间戳，而不会再添加一份副本。请注意 `drsg history`
是另一条命令：它列出的是某个仓库的提交历史。

## 图算法

```console
$ drsg --db graph.drsg algo pagerank      --plane social --top 10
$ drsg --db graph.drsg algo components    --plane social
$ drsg --db graph.drsg algo shortest-path --plane social --src 1 --dst 42
$ drsg --db graph.drsg algo louvain       --plane social
$ drsg --db graph.drsg algo toposort      --plane social --edge-type FEEDS
$ drsg --db graph.drsg algo cycles        --plane social --edge-type FEEDS --top 1
```

`toposort` 按依赖顺序打印整个平面，并为每个节点给出一个 generation——即它的深度，
因此同一 generation 内的节点之间没有通路，可以并行处理。用 `--edge-type` 指明是哪
一种关系决定了这个顺序：不指定时每条边都参与计算，一条含义无关的边就足以让顺序不
成立。`--dir in` 把边读作“依赖于”而非“流向”。若作用范围内存在环，命令会报错并指
出环上的某个节点，绝不会给出一个看起来完整的局部顺序。

`cycles` 是这个答案的另一半：它把每一个环打印为闭合的节点列表，形如 `1 -> 2 -> 1`，
没有环时也会明确说出来——要确认一个平面是 DAG，就看它。`--top 1` 在找到第一个环时
即停止，这正是“写入之前确认不会造出环”所要问的问题。注意 `components` 回答不了这
个问题：DAG 与有环图同样都是一个弱连通分量。

## 检索与导入

声明索引、运行融合检索、以自然语言提问，并导入文档（[第 3 章](./ai-native.md)）。
由 LLM 支撑的命令从环境读取提供方密钥：

```console
$ drsg --db graph.drsg index ensure  Doc embedding --plane social
$ drsg --db graph.drsg index keyword Doc body      --plane social --lang english

$ drsg --db graph.drsg hybrid "how does time-travel work" \
    --plane social --label Doc --vector embedding --keyword body --graph-hops 1

$ drsg --db graph.drsg ask "which companies does Ada work for?" \
    --plane social --chat deepseek --embed qwen

$ drsg --db graph.drsg digest notes.md --plane social --apply

$ drsg --db graph.drsg digest paper.md --plane papers --mode super --apply

$ drsg --db graph.drsg digest https://example.com/paper --plane papers \\
    --topic "attention mechanism" --pages 6 --apply
```

以 `http(s)://` 开头的参数会被抓取，而不是从磁盘读取：页面会被转换为 Markdown，并在
`--pages`/`--depth` 范围内沿链接继续抓取，只保留与页面自身主题（以及给出的
`--topic`，如果有）相关的内容（[第 3 章](./ai-native.md#从-url-读取)）。协议头是
必需的：裸的 `example.com` 也可能是一个合法的文件名，与其去猜使用者的本意，不如
要求写明。命令会打印保留了什么、丢弃了什么，但不提供交互式挑选，那是仪表盘页面
列表要做的事。

`--mode` 决定抽取结果会被清理到何种程度：`coarse` 归一标签与边类型的词表，`fine`
（默认）在此之上合并指称同一事物的实体，`super` 再把每个实体连同其全部段落一并
重读，结果最准确，但输入 token 用量约为 15 倍（[第 3 章](./ai-native.md#抽取精度)）。

## 备份与完整性

`snapshot` 在单一提交序号上写出一个一致的整库快照包；`restore` 将其重建进一个空
数据库，并保留 id、提交序号与已构建的检索索引（[第 12 章](./architecture.md)）。
`stats` 与 `check` 报告计数，并扫描每个平面的可读性：

```console
$ drsg --db graph.drsg snapshot backup.drsgsnap
$ drsg --db fresh.drsg  restore  backup.drsgsnap
$ drsg --db graph.drsg stats
$ drsg --db graph.drsg check
```

`check` 还会指出仍为旧格式、其数据块没有校验和的存储段。压缩会重写它所合并的段，
因此写入频繁的库会自行升级；而稳定在压缩阈值以下的库则会一直保留未校验的块——这些
块中的损坏会被当作数据读出，而不是报错。`upgrade` 逐条重写这些段，不回收任何版本，
库中内容保持原样：

```console
$ drsg --db graph.drsg upgrade
upgraded 2 storage runs to the checksummed format
```

## 提供服务

`serve` 是嵌入式模型的例外：它打开数据库，随后将其通过网络暴露给仪表盘、各 SDK 与
MCP 服务。

```console
$ DRSG_TOKEN=please-change-me drsg --db graph.drsg serve --addr 0.0.0.0:7700
```

服务及其配置见[第 2 章](./getting-started.md#运行服务)，仪表盘见
[第 5 章](./web-ui.md)，客户端见[第 6 章](./sdk.md)。
