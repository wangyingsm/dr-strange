# 附录 D：HTTP 端点

`drsg serve` 在一个端口上应答。它的大部分功能经由 `/rpc` 上的 JSON-RPC 访问，其方法见
[附录 A](./appendix-a.md)；另有 `/mcp` 上的 MCP 工具集（[第 8 章](./mcp.md)）。本附录列出
全部路由，包括那些因 JSON-RPC 信封不适合调用方而存在的路由：原始上传、流式应答、文件
下载、WebSocket，以及部署任务中的一条 `curl`。

## 所有路由的共同约定

**认证。** 客户端以 `Authorization: Bearer <令牌>` 提交令牌；WebSocket 也可以改用
`?token=` 携带，因为浏览器无法为 WebSocket 设置请求头；两者同时出现时以请求头为准。未配置
令牌时，绑定在回环地址上的服务器只信任它自己的浏览器界面——即同源且不带代理头的请求——
此外一概拒绝，因此即使是只读请求，`curl` 也会被拒。`Origin` 不在允许之列的请求以 **403**
拒绝；凭据缺失或错误以 **401** 拒绝，响应体为 `unauthorized`。令牌、允许的来源与页面令牌
的说明见[第 2 章](./getting-started.md)与[第 5 章](./web-ui.md)。

**访问级别。** 下文每个路由都注明它检查的访问级别：*read*、*write* 或 *none*。在单一共享
令牌下，一个令牌可以通过所有检查；这一区分在 `serve --follow` 副本上才有意义——副本无论
令牌如何，都拒绝一切 *write*。

**认证失败。** 某个客户端提交错误令牌五次后，下一次尝试之前须等待一段时间，此后每多失败
一次，等待时间加倍，上限为五分钟。等待期间的请求以 **429** 应答，并附带 `Retry-After`。
只有提交了令牌的请求才被计数，一次正确的令牌即清零计数。

**限制。** 请求体至多 64 MiB，超过则为 **413**。超出服务器并发上限的请求会排队等待，而不是
失败。一个 JSON-RPC 批量请求至多包含 64 个请求。

**错误。** `/rpc` 与 `/ws` 以 JSON-RPC 错误对象应答错误，错误码见
[附录 A](./appendix-a.md#错误码)。其他路由一律以纯文本应答错误——内容即原因本身——并附带
HTTP 状态码，因此使用 `curl -f` 的脚本会失败并在日志中记下原因。

## 路由一览

| 方法 | 路径 | 访问级别 | 请求体 | 应答 |
|---|---|---|---|---|
| POST | `/rpc` | 按方法 | JSON-RPC 请求或批量请求 | JSON-RPC |
| GET | `/ws` | read，此后按方法 | — | WebSocket：JSON-RPC 与变更推送 |
| 任意 | `/mcp` | write | MCP Streamable HTTP | MCP |
| POST | `/cypher` | write | 查询语句文本 | JSON |
| POST | `/cypher/complete` | read | 光标之前的查询语句文本 | JSON |
| GET、POST | `/cypher/history` | read | — | JSON |
| GET、POST | `/cypher/history/{id}` | read | — | JSON |
| POST | `/ops/deploys` | write | 一份发布记录导出 | JSON |
| POST | `/replay/{plane}/run/{name}`、`/replay/{plane}/run` | 回环 | — | JSON |
| 任意 | `/replay/{plane}/{policy}/{format}/…` | 回环 | 一次模型 API 调用 | 提供方的应答 |
| POST | `/export` | read | — | JSON lines，作为下载文件 |
| POST | `/digest/extract` | read | 一个文件 | JSON lines |
| POST | `/digest/fetch` | read | — | JSON lines |
| GET | `/snapshot` | read | — | 数据库，二进制 |
| GET | `/ws/wal` | read | — | WebSocket：预写日志 |
| GET | `/health` | none | — | JSON |
| GET | 其他任意路径 | none | — | 仪表盘 |

浏览器界面调用的路由即使只读也采用 POST：浏览器在同源 GET 请求中不发送 `Origin` 头，而
未配置令牌的回环服务器正是凭这个请求头识别它自己的界面。

### `POST /rpc`

JSON-RPC 2.0 接口（[附录 A](./appendix-a.md)）——单个请求，或至多 64 个请求的批量请求。
每个方法各自检查访问级别。通知（不带 `id`）以 **204** 应答，不带响应体。

### `GET /ws`

经由 WebSocket 提供同样的 JSON-RPC 方法，每个请求为一个文本帧；此外还提供只有套接字才能
做到的功能：`plane.watch {plane, label?}` 订阅某个平面已提交的变更，以 `plane.change`
消息推送；`plane.unwatch` 取消订阅。服务器还每两秒推送一次 `db.stats` 通知。升级本身需要
read 访问级别，此后每个方法各自检查。

### `/mcp`

经由 MCP 的 Streamable HTTP 传输提供 `drsg-mcp` 工具集，供跨网络访问服务器的智能体使用
（[第 8 章](./mcp.md)）。它需要 write 访问级别，因此副本从不提供它。`Host` 既非回环地址、
亦非绑定地址、也不在已配置的允许主机之列的请求会被拒绝。

### `POST /cypher`

执行一条 openCypher 子集语句（[第 4 章](./query-language.md)），语句即请求体。

| 参数 | 默认值 | |
|---|---|---|
| `plane` | — | 要执行的平面 |
| `offset`、`limit` | `0`、`200` | 要返回的那一页行 |
| `lean` | `true` | 向量以 `$vector(N dims, omitted)` 标记代替其数值 |
| `embed` | `openai` | 文本形式 `SEARCH … NEAR "…"` 所用的嵌入服务提供方 |

读查询应答 `{nodes, edges, count, total}`——该页结果、其间的边，以及总共匹配的行数；投影
查询则应答 `{columns, rows}`。写查询应答其变更计数。无法解析或编译的语句为 **400**，并附带
解析器给出的信息。即使只读也需要 write 访问级别，因为这门语言可以写入。

### `POST /cypher/complete`

编辑器提供的补全：请求体是光标之前的语句，`plane` 指定从哪个平面的标签、属性与边类型中
补全。

### `GET|POST /cypher/history`、`GET|POST /cypher/history/{id}`

本服务器执行过的语句，按时间倒序，每条带有其平面与时间；`limit` 限制条数。带 id 时返回
单条，若历史中已不再保存该条则为 **404**。GET 与 POST 应答相同；POST 是浏览器界面能够
自行授权的形式。

### `POST /ops/deploys`

把一份发布记录导入 `<plane>_ops`：与 `ops.deploys` 和 `drsg ops deploys` 是同一个导入，
只是以原始请求体接收导出内容，使部署任务可以用 `curl --data-binary @-` 发送 `kubectl` 或
`gh api` 的输出。

| 参数 | |
|---|---|
| `plane` | 必需：代码平面 |
| `format` | 必需：`k8s`、`github`、`gitlab` 或 `generic` |
| `environment` | 仅 `k8s`，且为必需 |
| `project` | 仅 `gitlab`，且为必需 |
| `workload` | 仅 `github` 与 `gitlab` |
| `apply` | 为 `true` 时写入；否则为 dry-run |

应答即该方法的结果——`{plane, read, folded, written, text}`。与其他路由不同，它不定义的
参数会被拒绝，而不是被忽略。**400** 表示请求本身有误（缺少参数、请求体不是该格式或不是
UTF-8），**401** 表示令牌有误，**422** 表示存储方面的原因（数据库中不存在该代码平面）。
仓库中的 `ci/README.md` 给出了 Kubernetes、GitHub、GitLab、Jenkins 以及流水线自行写出
记录时的步骤。

### `/replay/{plane}/{policy}/{format}/…`

中继并录制一次模型 API 调用（[第 11 章](./agent-runs.md)）。路径的其余部分即提供方
自己的路径：智能体的 base URL 止于 `{format}`，取值为 `anthropic`、`openai`（Chat
Completions）、`responses`（OpenAI Responses）或 `gemini`；`{policy}` 为 `record`、`replay`、`strict`、`pin:<run>` 或 `pin-prefix:<name>`。查询串与一组固定
的请求头——提供方的密钥与版本请求头、`content-type`、`accept`、`user-agent`——会发往
`[replay.upstream]` 指定的提供方；返回的是 `content-type`、`request-id`、
`x-request-id` 与 `retry-after`，另加 `x-drsg-served`（`live` 或 `replay`）、
已知时的 `x-drsg-run`，以及重放的回答所带的 `x-drsg-replayed-from`（提供该回答的运行）、`x-drsg-model`（其应答所报告的模型）与 `x-drsg-params`（录制时 `[replay] match` 所列参数的取值，JSON）。任何格式都不读取的调用（例如 `count_tokens`）照样中继，但不录制。
提供方自己的状态码原样中继；**422** 表示 `strict` 或固定运行的调用没有录制的回答，以该格式自身的
错误形状返回（不用 409，因为每个官方 SDK 都会重试 409）；**502** 表示提供方没有应答；**504** 表示提供方未在
`[replay] upstream_timeout_secs`（未设定时为 600 秒）内应答，消息会指明该配置项。

`POST /replay/{plane}/run/{name}` 为该平面上其后的运行命名；`POST /replay/{plane}/run`
清除该名称。两者都应答 `{plane, run}`。

`POST /replay/{plane}/otlp/v1/logs` 与 `…/v1/traces` 接受智能体自身的 OTLP/HTTP 导出，
JSON 或 protobuf 编码，可经 gzip 压缩；无法折叠的内容以 OTLP 的 `partial_success` 应答。

`POST /replay/{plane}/tool/{server}` 供 `drsg replay mcp` 与各 SDK 的工具包装询问一次
工具调用，每个请求一个 JSON 操作，按该平面上智能体最近一次模型调用所用的策略决定：

| `op` | 请求体 | 应答 |
|---|---|---|
| `call` | `tool`、`args` | `{action: "serve", result, recorded, run, derived}`、`{action: "forward", ticket}` 或 `{action: "refuse", why}` |
| `result` | `ticket`、`tool`、`args`、`result` | 服务器的结果，保存在 ticket 所指的回答之下 |
| `server` | `initialize`、`tools` | 服务器的握手，予以保存 |
| `handshake` | — | 已保存的握手，或 `null` |

`serve` 应答中的 `result` 为 MCP 客户端带有 `_meta.drsg`；`recorded` 是与保存时完全
相同的结果。`derived` 为真表示该结果是智能体自己的副本，读自下一次模型调用，而非服务器
给出的结果。

所有 replay 路由都不经令牌：只应答来自回环对端、`Host` 为回环且不带 `Origin` 的请求，
对其他任何请求一律 **403**，无论出示什么令牌。

### `POST /runs/compare`

Web 界面 Runs 视图对照两组运行（[第 11 章](./agent-runs.md)）。请求体为
`{plane, a, vs, task?}`：`plane` 为代码平面或其 `_runs` 平面，`a` 与 `vs` 为两侧的
选择器，写法与 `replay compare` 相同，`task` 为任务键或任务所含的文本。应答为
`{report}`，即以数据形式给出的对照结果——两侧、各检查行及其计数、`p` 与结论、被排除的
评判者及其校准、轨迹，以及带区间的成本——或在任务匹配不到或匹配到多个时应答
`{note}`。无法解析的选择器返回 **400**。与 `/replay/` 路由不同，它与 `/cypher` 一样
需要令牌，也与 `/cypher` 一样不进入 `/rpc`。

### `POST /export`

以 JSON lines 流式输出 `plane`，作为名为 `<plane>.jsonl` 的下载文件——即 `drsg import`
所读取的格式（[第 7 章](./embedded-cli.md#数据进出)）。无法导出的平面为 **400**。

### `POST /digest/extract`

摘要页面的上传：请求体是一个文件，`name` 是其文件名，由扩展名选择提取器（PDF、Word、
Markdown、纯文本……）。应答为 JSON lines：进度，然后是 `{chars, text}` 或 `{error}`。流一旦
开始，状态码即为 200，失败作为最后一行到达。

### `POST /digest/fetch`

为摘要页面读取一个网页及其链接到的页面：`url`；可选的 `topic`，用于收紧"相关"的判定；
以及 `pages` 与 `depth` 两项预算，二者都受服务器自身上限的约束。应答为 `{progress}` 组成
的 JSON lines，然后是 `{pages, dropped}` 或 `{error}`。运维者关闭抓取功能时为 **403**。

### `GET /snapshot`、`GET /ws/wal`

`serve --follow` 副本从主服务器读取的内容：某一次提交时的整个数据库，以及此后预写日志的
WebSocket。副本先订阅日志、再获取快照，因此两者之间提交的内容不会丢失；落后过多的副本会
被断开并重新开始。二者都不面向其他客户端。

### `GET /health`

`{"status": "ok", "pid": <进程 id>}`，无需认证，也不访问数据库，供负载均衡器或编排系统
使用。`drsg init --rebuild` 正是凭这个进程 id 找到持有某个仓库数据库的服务器。

### 其他路径

仪表盘（[第 5 章](./web-ui.md)）。不对应任何文件的路径一律应答仪表盘页面，因此指向仪表盘
内部的链接在刷新后依然有效。
