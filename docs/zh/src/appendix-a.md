# 附录 A：JSON-RPC 接口清单

本附录是 `drsg serve` 所暴露 JSON-RPC 2.0 方法的参考。位于
`crates/dr-strange-web/openrpc.json` 的 `OpenRPC` schema 是权威来源：服务端会从
`rpc.discover` 返回它，各 SDK 也由它生成。
服务器应答的其他路由——原始上传、流式输出、下载与 WebSocket 等——见[附录 D](./appendix-d.md)。

每一条目都列出方法名、**访问**层级（`read` / `write` / `admin`；在单一共享令牌下，
三者用的是同一个令牌）、一行摘要及其参数。参数写作 `name` 类型，类型一律是 JSON
值；**`!` 标记必填参数**。`Properties` 是属性映射的方言（`{"$vector":[…]}`、
`{"$desc":…,"$value":…}`、`{"$bytes":[…]}`，以及用于自身键以 `$` 开头的嵌套映射的
`{"$map":{…}}`；整数必须能放进有符号 64 位），`NodeRef` 则指一个节点 id 或一个外部键。

**方法无从处理的参数值读作 `-32602`，而不是 `-32000`**，写方法与读方法一视同仁：
宽度与索引矛盾的向量、与该属性已有向量矛盾的声明宽度、以不同度量/语言/宽度做的重
复声明、无法解析的 `$expires_at`，以及标签字典或平面 id 已耗尽的平面。此前这些返回
`-32000`，而那个码表示的是存储的状态，而非这次调用本身的问题。外部键重复不在其列：
冲突**正是**存储的一种状态。

**方法未定义的参数会被拒绝**，返回 `-32602` 并指明该参数名，而不是默默忽略：拼错
是一个错误，调用方应当在犯下它的那一次调用上就看到。例外是接受时间旅行参数
（`as_of` / `as_of_ms`）的五个方法 —— `plane.query`、`plane.neighbors`、`plane.find`、
`graph.seed` 与 `graph.expand` —— 它们仍会忽略自己不认识的字段：serde 无法把一组
被 flatten 的参数与"拒绝未知字段"结合起来，这是反序列化器的限制，而非一个决定。

## 发现与数据库

- **`rpc.discover`** · read —— OpenRPC 服务描述。参数：无。
- **`db.stats`** · read —— 平面/节点/边计数、标签、边类型、索引、提交数、磁盘占用、内存占用（进程常驻集，以及已加载插件持有的字节数）。参数：无。
- **`db.catalog`** · read —— 跨所有平面的软 schema 目录。参数：无。
- **`db.mount`** · admin —— 把另一个数据库的平面与本数据库的一同提供服务（issue #44）。该目录必须已经是一个数据库，且必须位于 `[server] mount_root` 之下；被其他进程持有的存储会被拒绝。参数：`path`、`as?`（为该挂载的平面名加前缀）。
- **`db.unmount`** · admin —— 停止提供某个挂载，并释放其存储的锁。`freed` 说明该锁在调用返回之前是否已经释放：仍在进行中的折叠会持有它直到完成。名称不存在时如实报告，而不是报错。参数：`name`。
- **`db.mounts`** · read —— 本实例提供了什么：每个挂载及其目录与平面，以及每个平面所记录的源码树。参数：无。

## 平面

- **`plane.list`** · read —— 每个平面及其 id、名称、计数、属性。参数：无。
- **`plane.catalog`** · read —— 单个平面的软 schema。参数：`plane` string!。
- **`plane.indexes`** · read —— 某个平面上已声明的检索索引；每个向量索引行以 `dim` 给出它所持有向量的宽度（宽度不一时为 `null` 并附 `"mixed": true`），并以 `declared_dim` 给出其声明所固定的宽度（没有声明宽度时为 `null`）。参数：`plane` string!。
- **`plane.history`** · read —— 时间旅行窗口（仅原生后端）。参数：无。
- **`plane.create`** · admin —— 创建一个空平面。参数：`name` string!, `properties` Properties。
- **`plane.rename`** · admin —— 重命名一个平面。参数：`plane` string!, `to` string!。
- **`plane.set_props`** · admin —— 替换一个平面的属性映射。参数：`plane` string!, `properties` Properties!。
- **`plane.delete`** · admin —— 删除一个平面及其内容。参数：`plane` string!。
- **`plane.attach`** · admin —— 记录本平面可以询问的平面：本实例上的平面，或由另一个 drsg 提供服务的平面（`url`）。参数：`plane` string!, `name` string!, `url` string, `as` string, `both` boolean。
- **`plane.detach`** · admin —— 按名称移除一个附着；名称不存在时为空操作。参数：`plane` string!, `name` string!。
- **`plane.attachments`** · read —— 本平面记录的附着；不会联系任何一方。参数：`plane` string!。

## 节点与边

- **`node.get`** · read —— 按 id 或外部键获取一个节点。参数：`plane` string!, `id` integer, `key` string。
- **`node.create`** · write —— 新增一个节点（可选键与标签）。保留属性 `$expires_at`（纪元毫秒）会让该节点在那一刻之后对所有读取都不可见（见[第 3 章](./ai-native.md#把平面当作缓存expires_at)）。参数：`plane` string!, `key` string, `labels` array, `properties` Properties。
- **`node.update`** · write —— 修补属性（`set`/`unset`）与标签。参数：`plane` string!, `id` integer, `key` string, `set` Properties, `unset` array, `labels` array。
- **`node.delete`** · write —— 删除一个节点，并级联其边。参数：`plane` string!, `id` integer, `key` string。
- **`edge.create`** · write —— 在两个节点间新增一条有向边。参数：`plane` string!, `src` NodeRef!, `dst` NodeRef!, `type` string!, `properties` Properties。
- **`edge.update`** · write —— 修补属性（`set`/`unset`）或类型。参数：`plane` string!, `edge` integer!, `set` Properties, `unset` array, `type` string。
- **`edge.delete`** · write —— 删除一条边。参数：`plane` string!, `edge` integer!。

## 查询与检索

- **`plane.neighbors`** · read —— 一跳扩展，以 `{node, edge}` id 对返回。参数：`plane` string!, `id` integer!, `direction` string, `type` string, `as_of` integer, `as_of_ms` integer。
- **`plane.query`** · read —— 运行一个序列化的逻辑计划。参数：`plane` string!, `plan` object!, `as_of` integer, `as_of_ms` integer。
- **`plane.cypher`** · write —— 运行一条 openCypher 子集语句（写门控）。参数：`plane` string!, `query` string!, `embed` string, `params` object。
- **`plane.find`** · read —— 对一个平面的文本或语义搜索。参数：`plane` string!, `q` string!, `limit` integer, `semantic` boolean, `provider` string, `embed_model` string, `as_of` integer, `as_of_ms` integer。
- **`plane.search`** · read —— 在某个属性上的向量 top-*k*；若查询向量的宽度与已声明索引自身的宽度矛盾，会以 `-32602` 拒绝并同时说明两个宽度（见[第 3 章](./ai-native.md#索引自身的宽度)）。省略 `metric` 时采用该属性上各索引声明的度量，只有在没有任何声明可依据时才取 cosine，服务端不认识的名字会被拒绝；`min_score` 只作答分值不低于该值的命中，与每个命中自身的 `score` 同标度比较，且在凑满 `k` 之前就已剔除（见[第 3 章](./ai-native.md#不只是排序还有阈值min_score)）。参数：`plane` string!, `property` string!, `query` array!, `label` string, `k` integer, `metric` string, `min_score` number。
- **`plane.hybrid`** · read —— 融合的向量 + 关键词 + 图邻近度检索。其 `metric` 遵循与 `plane.search` 相同的规则；它不接受 `min_score`，因为各通道融合的是归一化后的分值。参数：`plane` string!, `q` string!, `label` string, `vector_prop` string, `keyword_prop` string, `metric` string, `graph_hops` integer, `graph_decay` number, `w_vector` number, `w_keyword` number, `w_graph` number, `k` integer, `candidates` integer, `provider` string, `embed_model` string。
- **`plane.algo`** · read —— 作用于一个平面或某个标签子集的图算法（`pagerank` \| `components` \| `shortest_path` \| `louvain` \| `toposort` \| `cycles`）。参数：`plane` string!, `algo` string!, `label` string, `limit` integer, `damping` number, `max_iters` integer, `tolerance` number, `src` integer, `dst` integer, `dir` string, `weight` string, `max_levels` integer, `min_gain` number, `edge_type` string。
- **`plane.ask`** · read —— 自然语言查询 → 计划 → 执行。参数：`plane` string!, `question` string!, `dry_run` boolean, `max_attempts` integer, `limit` integer, `provider` string, `model` string, `embed_provider` string, `embed_model` string。
- **`graph.seed`** · read —— 一块由若干节点及其诱导边构成的初始画布。参数：`plane` string!, `label` string, `limit` integer, `order` string（`scan` \| `degree` \| `pagerank`，默认 `scan`）, `as_of` integer, `as_of_ms` integer。指定排序时，返回的是得分最高的节点而非扫描时最先遇到的那些，并附带其 `scores`。若要取骨架，建议用 `degree`：PageRank 会把权重汇聚到汇点，不适合这个用途。
- **`graph.expand`** · read —— 围绕某个节点的、防枢纽的一跳邻域。参数：`plane` string!, `id` integer!, `direction` string, `type` string, `limit` integer, `as_of` integer, `as_of_ms` integer。

## 索引与导入

- **`index.ensure`** · admin —— 在 `(标签, 属性)` 上声明一个向量或关键词索引。向量索引可以固定 `dim`，即其中每个向量必须具有的宽度；该宽度自第一次写入起即被强制执行，并由 `plane.indexes` 以 `declared_dim` 报告。与该属性上已有向量相矛盾的宽度会被拒绝，不认识的 `metric` 同样会被拒绝。参数：`plane` string!, `label` string!, `property` string!, `kind` string, `metric` string, `language` string, `dim` integer。
- **`digest.run`** · write —— 经由 LLM 从文本抽取节点/边方案（dry-run）。参数：`plane` string!, `text` string!, `chat` string, `embed` string, `model` string, `embed_model` string, `source` string, `no_embed` boolean, `link` boolean, `concurrency` integer, `chunk_chars` integer, `mode` string（`coarse` \| `fine` \| `super`，默认 `fine`——见[第 3 章](./ai-native.md#抽取精度)；`super` 的输入 token 用量约为 15 倍）。
- **`digest.write`** · write —— 写入一个先前算得的方案（不调用 LLM）。方案中已被本平面占用的键默认跳过——蒸馏把每个实体都当作新的提出，因此提到已知的东西是常态。参数：`plane` string!, `nodes` array!, `edges` array, `on_conflict` string（`error` / `skip` / `update`，默认 `skip`）。每个节点形如 `{key string!, label string, labels array, extra_labels array, properties Properties}` —— **三种标签写法都接受，并取并集**，因此从 `digest.run` 评审而来的方案能保留它原有的标签；一个没有指明任何标签的节点落在 `Entity` 下。每条边形如 `{src string!, dst string!, type string!, properties Properties}`。
- **`plane.vectorize`** · write —— 为平面中的每个节点生成向量嵌入（文本未变的节点会跳过），并按标签确保 `embedding` 上的向量索引。提供方密钥来自服务端环境。参数：`plane` string!, `embed` string, `embed_model` string, `metric` string。
- **`ops.deploys`** · write —— 把一份发布记录导出导入 `<plane>_ops`，与 `drsg ops deploys` 的做法相同，使部署任务能够向一个正在服务的图报告。除非给出 `apply`，否则为 dry-run；同一份导出导入两次不会写入任何新内容，已记录的发布会更新为其来源所改变的状态。若该树尚未声明任何运维事实，则创建该运维平面。参数：`plane` string!（代码平面）, `format` string!（`k8s` \| `github` \| `gitlab` \| `generic`——流水线自行写出的记录，`{id, workload, environment, commit, status, at}`）, `export` string!（导出的文本）, `environment` string（仅 `k8s`，且为必需）, `project` string（仅 `gitlab`，且为必需）, `workload` string（仅 `github`/`gitlab`）, `apply` boolean。返回 `{plane, read, folded, written, text}`，其中 dry-run 时 `written` 为 null，`text` 即 CLI 所打印的内容。数据库中不存在的代码平面会以 `-32000` 拒绝，而不会为其创建 `_ops` 平面。同一导入也在 `POST /ops/deploys` 上提供，供流水线以 `curl` 调用：导出内容即原始请求体，其余参数放在查询字符串中；应答为上述 `result`，出错时以文本返回错误信息，状态码为 400（`-32602`）、401（`-32001`）或 422（`-32000`）——参见 `ci/README.md`。

## 插件

- **`plugin.list`** · read —— 已安装的预处理插件，与 `drsg plugin list --json` 输出同一种记录。参数：无。
- **`plugin.catalog`** · read —— 官方目录，读取自 extensions 仓库的 `catalog.json` 而非编译进二进制，因此插件发布不需要 drsg 发布。返回 `{stale, schema, source, plugins}`；每个条目带有 `name`、`version`、`claims`、`url`、`sha256` 与 `compat`（`ok`、`needs_host`、`other_contract`），可与 `plugin.list` 关联比对。缓存一小时；`stale: true` 表示抓取失败，返回的是服务端保留的最后一份副本。参数：无。
- **`plugin.install`** · write —— 从 `http(s)` URL 下载、校验、固定哈希并存入插件（RPC 上拒绝服务器本地路径）。参数：`url` string!。
- **`plugin.remove`** · write —— 按名称卸载插件。参数：`name` string!。

## WebSocket 订阅

`/ws` 端点应答上述相同的请求/响应方法，并额外支持变更流（以下为 WebSocket 专有）：

- **`plane.watch`** · 客户端 → 服务端 —— 订阅某个平面的变更。参数：`plane` string!, `label` string。
- **`plane.unwatch`** · 客户端 → 服务端 —— 停止订阅。参数：无。
- **`plane.change`** · 服务端 → 客户端 —— 一个已提交的变更集。字段：`plane`, `seq`, `truncated`, `changes`。

## 错误码

| 码 | 含义 |
|---|---|
| `-32700` | 解析错误 |
| `-32600` | 无效请求 |
| `-32601` | 方法未找到 |
| `-32602` | 无效参数 |
| `-32000` | 应用错误（错误平面、悬挂端点、冲突……） |
| `-32001` | 未授权（凭据缺失或无效） |
