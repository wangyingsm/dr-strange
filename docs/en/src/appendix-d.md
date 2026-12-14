# Appendix D: HTTP Endpoints

`drsg serve` answers on one port. Most of what it does is reached through
JSON-RPC at `/rpc`, whose methods [Appendix A](./appendix-a.md) lists, and
through the MCP tool set at `/mcp` ([Chapter 8](./mcp.md)). This appendix lists
every route, including the ones that exist because a JSON-RPC envelope does
not fit the caller: a raw upload, a streamed answer, a file download, a
WebSocket, a `curl` in a deploy job.

## What every route shares

**Authentication.** A client presents the token as `Authorization: Bearer
<token>`; a WebSocket may instead carry it as `?token=`, since a browser
cannot set headers on one, and the header wins when both are present. With no
token configured, a server bound to loopback trusts its own browser UI — a
same-origin request with no proxy headers — and nothing else, so `curl` is
refused even for a read. A request whose `Origin` is not allowed is refused
with **403**; a missing or wrong credential with **401** and the body
`unauthorized`. [Chapter 2](./getting-started.md) and [Chapter
5](./web-ui.md) explain the token, the allowed origins and the page token.

**Access.** Each route below names the access it checks: *read*, *write* or
*none*. Under the single shared token one token passes every check; the
distinction matters on a `serve --follow` replica, which refuses every
*write* whatever the token.

**Failed attempts.** A client that presents a wrong token five times is made
to wait before the next attempt, the wait doubling with each further failure
up to five minutes. A request during the wait is answered **429** with
`Retry-After`. Only requests that present a token are counted, and a correct
one clears the count.

**Limits.** A request body is at most 64 MiB (**413** past it). Requests past
the server's concurrency limit queue rather than fail. A JSON-RPC batch holds
at most 64 requests.

**Errors.** `/rpc` and `/ws` answer errors as JSON-RPC error objects with the
codes in [Appendix A](./appendix-a.md#error-codes). Every other route answers
an error as plain text, the reason itself, with an HTTP status — so a script
using `curl -f` fails and logs why.

## The routes

| Method | Path | Access | Body | Answer |
|---|---|---|---|---|
| POST | `/rpc` | per method | JSON-RPC request or batch | JSON-RPC |
| GET | `/ws` | read, then per method | — | WebSocket: JSON-RPC and the change feed |
| any | `/mcp` | write | MCP Streamable HTTP | MCP |
| POST | `/cypher` | write | query text | JSON |
| POST | `/cypher/complete` | read | query text up to the caret | JSON |
| GET, POST | `/cypher/history` | read | — | JSON |
| GET, POST | `/cypher/history/{id}` | read | — | JSON |
| POST | `/ops/deploys` | write | a rollout export | JSON |
| POST | `/replay/{plane}/run/{name}`, `/replay/{plane}/run` | loopback | — | JSON |
| any | `/replay/{plane}/{policy}/{format}/…` | loopback | a model API call | the provider's answer |
| POST | `/export` | read | — | JSON lines, as a download |
| POST | `/digest/extract` | read | a file | JSON lines |
| POST | `/digest/fetch` | read | — | JSON lines |
| GET | `/snapshot` | read | — | the database, binary |
| GET | `/ws/wal` | read | — | WebSocket: the write-ahead log |
| GET | `/health` | none | — | JSON |
| GET | anything else | none | — | the dashboard |

Routes the browser UI calls take POST even where they only read: a browser
omits the `Origin` header on a same-origin GET, and that header is how a
tokenless loopback server recognises its own UI.

### `POST /rpc`

The JSON-RPC 2.0 API ([Appendix A](./appendix-a.md)) — one request, or a batch
of up to 64. Each method checks its own access. A notification (no `id`) is
answered **204** with no body.

### `GET /ws`

The same JSON-RPC methods over a WebSocket, each request a text frame, plus
what only a socket can do: `plane.watch {plane, label?}` subscribes to a
plane's committed changes, pushed as `plane.change` messages, and
`plane.unwatch` stops them. The server also pushes a `db.stats` notification
every two seconds. The upgrade itself needs read access; each method then
checks its own.

### `/mcp`

The `drsg-mcp` tool set over MCP's Streamable HTTP transport, for an agent
that reaches the server across a network ([Chapter 8](./mcp.md)). It needs
write access, so a replica never serves it. A request whose `Host` is not
loopback, the bind address or a configured allowed host is refused.

### `POST /cypher`

Runs one openCypher-subset statement ([Chapter 4](./query-language.md)), the
statement as the body.

| Parameter | Default | |
|---|---|---|
| `plane` | — | the plane to run against |
| `offset`, `limit` | `0`, `200` | the page of rows to return |
| `lean` | `true` | vectors as a `$vector(N dims, omitted)` marker rather than their numbers |
| `embed` | `openai` | the embedding provider for a text `SEARCH … NEAR "…"` |

A read answers `{nodes, edges, count, total}` — the page, the edges among it,
and how many rows matched in all — or `{columns, rows}` when it projects. A
write answers its change counts. A statement that does not parse or compile is
**400** with the parser's message. It needs write access even to read, because
the language can write.

### `POST /cypher/complete`

The completions the editor offers: the body is the statement up to the caret,
`plane` the plane whose labels, properties and edge types to complete from.

### `GET|POST /cypher/history`, `GET|POST /cypher/history/{id}`

The statements this server has run, newest first, each with its plane and
time; `limit` caps the list. With an id, one entry, or **404** when the
history no longer holds it. GET and POST answer the same; POST is the form
the browser UI can authorise.

### `POST /ops/deploys`

Imports a rollout record into `<plane>_ops`: the same import as
`ops.deploys` and `drsg ops deploys`, taking the export as the raw body so a
deploy job can send `kubectl` or `gh api` output with `curl --data-binary @-`.

| Parameter | |
|---|---|
| `plane` | required: the code plane |
| `format` | required: `k8s`, `github`, `gitlab` or `generic` |
| `environment` | `k8s` only, and required there |
| `project` | `gitlab` only, and required there |
| `workload` | `github` and `gitlab` only |
| `apply` | `true` to write; a dry run otherwise |

The answer is the method's result — `{plane, read, folded, written, text}`.
Unlike the other routes, a parameter it does not define is refused rather
than ignored. **400** is the request (a missing parameter, a body not in that
format or not UTF-8), **401** the token, **422** the store (a code plane the
database does not hold). `ci/README.md` in the repository has the step for
Kubernetes, GitHub, GitLab, Jenkins and a pipeline's own records.

### `/replay/{plane}/{policy}/{format}/…`

A model API relayed and recorded ([Chapter 11](./agent-runs.md)). The rest of
the path is the provider's own: an agent's base URL ends at `{format}`, which is
`anthropic`, `openai` (Chat Completions), `responses` (OpenAI Responses) or
`gemini`, and `{policy}` is `record`, `replay`,
`strict`, `pin:<run>` or `pin-prefix:<name>`. The query string and a fixed set of headers — the
provider's key and version headers, `content-type`, `accept`, `user-agent` —
go to the provider named in `[replay.upstream]`; `content-type`,
`request-id`, `x-request-id` and `retry-after` come back, with
`x-drsg-served` (`live` or `replay`), where it is known `x-drsg-run`, and on
a replayed answer `x-drsg-replayed-from`, the run it was served from, and
`x-drsg-model`, the model its response reported, and `x-drsg-params`, the
parameters `[replay] match` lists as it was recorded under them, as JSON.
A call no format reads, such as `count_tokens`, is relayed and not recorded.
The provider's own status is relayed as it is; **422** is a `strict` or pinned call
with no recorded answer, in the format's own error shape (not 409, which every
official SDK retries); **502** a provider that did not answer; **504** one
that did not answer within `[replay] upstream_timeout_secs` (600 s unless set),
the message naming the setting.

`POST /replay/{plane}/run/{name}` names the runs that follow on that plane;
`POST /replay/{plane}/run` clears the name. Each answers `{plane, run}`.

`POST /replay/{plane}/otlp/v1/logs` and `…/v1/traces` take an agent's own
OTLP/HTTP export, JSON or protobuf, gzipped or not; what they cannot fold is
answered as OTLP's `partial_success`.

`POST /replay/{plane}/tool/{server}` is what `drsg replay mcp` and the SDKs'
tool wrappers ask about a tool call, one JSON op per request, decided under the
policy of the model call the plane's agent last made:

| `op` | Body | Answer |
|---|---|---|
| `call` | `tool`, `args` | `{action: "serve", result, recorded, run, derived}`, `{action: "forward", ticket}` or `{action: "refuse", why}` |
| `result` | `ticket`, `tool`, `args`, `result` | the server's result, kept under the answer the ticket names |
| `server` | `initialize`, `tools` | the server's handshake, kept |
| `handshake` | — | the kept handshake, or `null` |

`result` in a `serve` answer carries `_meta.drsg` for an MCP client;
`recorded` is the result exactly as kept. `derived` is true when the result is
the agent's own copy, read from the next model call, and not the server's.

Every replay route is outside the token: it answers a loopback peer with a
loopback `Host` and no `Origin`, and is **403** to anything else, whatever
token it presents.

### `POST /runs/compare`

The web UI's Runs view comparing two groups of runs ([Chapter
11](./agent-runs.md)). The body is `{plane, a, vs, task?}`: `plane` the code
plane or its `_runs` plane, `a` and `vs` each side's selector as `replay
compare` takes it, `task` a task key or text it contains. The answer is
`{report}`, the comparison as data — sides, check rows with their tallies, `p`
and verdict, the judges left out with their calibration, trajectories, and
costs with their intervals — or `{note}` when the task matches none or several.
A selector that does not parse is **400**. Unlike the `/replay/` routes it
takes the token like `/cypher`, and like `/cypher` it is kept off `/rpc`.

### `POST /export`

Streams `plane` as JSON lines, as a download named `<plane>.jsonl` — the
format `drsg import` reads ([Chapter 7](./embedded-cli.md#data-in-and-out)).
A plane that cannot be exported is **400**.

### `POST /digest/extract`

The digest page's upload: the body is a file, `name` its file name, whose
extension chooses the extractor (PDF, Word, Markdown, plain text …). The
answer is JSON lines: progress, then `{chars, text}`, or `{error}`. Once the
stream has begun the status is 200, and a failure arrives as its last line.

### `POST /digest/fetch`

Reads a web page and the pages it links to, for the digest page: `url`, an
optional `topic` that sharpens what counts as relevant, and `pages` and
`depth` budgets the server's own ceilings cap. The answer is JSON lines of
`{progress}`, then `{pages, dropped}` or `{error}`. **403** when the operator
has turned fetching off.

### `GET /snapshot`, `GET /ws/wal`

What a `serve --follow` replica reads from its master: the whole database at
one commit, then a WebSocket of the write-ahead log from there on. A follower
subscribes to the log before it takes the snapshot, so nothing committed in
between is lost; a follower that falls too far behind is disconnected and
starts again. Neither is meant for any other client.

### `GET /health`

`{"status": "ok", "pid": <process id>}`, with no authentication and no
database work, for a load balancer or an orchestrator. The process id is how
`drsg init --rebuild` finds the server holding a repository's database.

### Everything else

The dashboard ([Chapter 5](./web-ui.md)). A path that names no file answers
the dashboard's page, so a link into it survives a reload.
