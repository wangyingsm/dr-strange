# Embedded CLI

`drsg` is the command-line interface. It opens the database **directly** — it is
embedded, not a client of a running server — which makes it suited to local
scripting, bulk ingestion, inspection, backup, and operations. Every invocation
takes a global `--db <path>` (default `graph.drsg`); most commands also take a
`--plane` (default `startup`).

Because it opens the database in-process, `drsg` cannot operate on a database
that a `drsg serve` — or another `drsg` — currently holds open: the database
takes an exclusive lock, and a second open fails with a clear error rather than
corrupting it. Use the SDKs or the RPC API against the server for concurrent
access, and the CLI for offline operations.

## Command reference

| Command | Purpose |
|---|---|
| `init [--dir] [--rebuild]` | bootstrap this repository for agents: digest it, spawn `serve watch` detached, write `.mcp.json` ([Chapter 10](./coding-agent.md)). In a `--no-default-features` build without `digest`, it creates an empty database instead — as most commands do on first use |
| `plane list \| create \| drop \| show` | plane lifecycle |
| `import <file> --plane` | load JSONL nodes/edges |
| `export --plane` | dump a plane as JSONL |
| `get <node> --plane` | fetch one node by id or `@external-key` |
| `query <plan> --plane` | run a serialized logical plan (JSON, or `-`) |
| `cypher <query> --plane` | run an openCypher-subset statement (or `-`) |
| `catalog [--plane]` | print the soft schema (one plane or the whole database) |
| `algo <name> --plane` | run a graph algorithm |
| `hybrid <query> --plane` | fused vector + keyword + graph-proximity search |
| `index ensure \| keyword` | declare a vector or keyword index |
| `ask <question> --plane` | natural-language query |
| `digest <file\|dir\|url> --plane [--mode]` | ingest a document, a repository, or a page and its links |
| `ops traces --from <export> \| --url <instance> --plane [--apply]` | fold OpenTelemetry spans into the service dependencies they witness: `CALLS` in `<plane>_ops`, marked `origin: observed`. `--from` reads an OTLP/JSON export, `--url` pulls a window from OpenObserve (`--org`, `--stream`, `--since 1h`, `--limit`, credential from `--token-env`, default `DRSG_OTEL_TOKEN`). Dry-run by default, as `digest` is |
| `ops deploys --from <export\|-> --format k8s\|github\|gitlab\|generic --plane [--env] [--project] [--workload] [--apply]` | import rollouts into `<plane>_ops`: one `DeployEvent` per rollout, `DEPLOYED` to its workload, `USES_IMAGE` to the images it shipped, `SUPERSEDES` to the rollout it replaced. `k8s` reads `kubectl get rs,controllerrevisions -o json` and needs `--env`; `github` reads `gh api` (REST or the documented GraphQL query) and `gitlab` reads `glab api`, which needs `--project`; a forge names no workload, so `--workload` says which it was. `generic` reads records a pipeline writes itself — `{id, workload, environment, commit, status, at}`, one object, an array or one per line — for a target that keeps no record of its own, and mints the workload it names when no manifest declares it (`origin: reported`). Idempotent, and dry-run by default. `--server <url>` imports through a running `drsg serve` instead of `--db`, which that server holds locked; the token is `DRSG_TOKEN` |
| `replay import <export> --from claude-code --plane [--apply]` | fold recorded agent runs into `<plane>_runs`: each run a path `Task → Env → Msg…` whose nodes are keyed by content and parent, so runs that said the same thing share nodes and the tree forks where they first differ; each call's model, tokens and request id ride on the run's own `NEXT` edge. `claude-code` reads the directory Claude Code's `OTEL_LOG_RAW_API_BODIES=file:<dir>` writes; a call the export cannot place is skipped and listed. Idempotent per run, and dry-run by default |
| `replay runs --plane [--task] [--session <name>] [--select <filters>] [--limit <n>] [--summary] [--no-text]` | the imported runs, task by task: how many runs, environments and distinct endings each task has, and each run's calls, model and tokens. `--plane` takes the code plane or its `_runs` plane. `--session` keeps the runs of one declared name, or of every name it begins; `--select` the runs a `compare` side keeps; `--summary` prints one line per declared name — conversations, calls live and served, tokens, models, first and last start, and where its served answers came from; `--no-text` leaves out every message's text |
| `replay diverge <task> --plane` | where one task's runs split, and what each branch said there — the shared steps counted, each branch named with its runs and an excerpt of its message; a split at the environment names the tools whose definitions differ. `<task>` is a key from `replay runs` or text the task contains. `--chars <n>` cuts each block to `n` characters instead of 80, `--full` prints it whole, and `--no-text` shows roles, block kinds, sizes and node keys only |
| `replay show <run> [--step <n>] --plane` | one run whole: its environment, then every message with its text, tool calls and tool results in full; `--step` only message `n`, counted as `diverge` counts them |
| `replay diff <a> <b> [--unmatched] [--no-text] --plane` | two executions task by task, each a declared name or a prefix: tasks that end the same on both sides counted, those that do not listed with both run keys and the step where they part, a task a side ran several times listed apart, and tasks only one side asked counted, or listed with `--unmatched` |
| `replay compare <a> --vs <b> [--task] --plane` | two sets of runs against each other, each a `key=value` filter over run properties joined by `,` (`model=…`, `session=…`, `since=`/`until=` on the start time, `rev=`/`base=` a commit as the history plane resolves it, `dirty=true` the runs on uncommitted code; `""` is every run): each check's pass rate with Fisher's exact test, the trajectories each side took, and calls and tokens with a bootstrap interval of the difference; an undecided pass rate says about how many runs a side would decide it |
| `replay check --plane [--apply]` | judge every imported run with the `[[replay.check]]` entries in `drsg.toml` and store each run's verdicts on its `Run` node; run it again after changing a check. `replay import --apply` runs the same checks on the runs it imports |
| `replay judge --plane [--apply]` | ask a model whether each run meets each `[[replay.judge]]` rubric, and report each judge's agreement with its check (runs, agreed, Cohen's κ, and the flip rate of repeated asks); `compare` uses a judge once it is calibrated. Samples are cached per model and prompt, so only what is missing is asked for; a dry run asks nothing and counts the calls `--apply` would make |
| `replay forget <run>… --plane [--apply]` | remove runs: each one's own steps and `Run` node, and every message on its path no other run reaches; what other runs share is kept |
| `replay stamp <run>… [--rev <rev>] [--param <path=value>]… --plane [--apply]` | stamp runs made on uncommitted code with a commit by hand, marked `rev_by: hand`, or give the answers of runs recorded before parameters were kept the values they were asked with; `tree:<prefix>` names every run made on one working tree, `prefix:<name>` every run whose name starts with it. A run whose tree a commit has is settled on it unasked, by `serve` |
| `replay mcp --plane --name <server> [--stand-in] -- <command>…` | the stdio MCP shim an agent's config names in place of a tool server: each `tools/call` is recorded through the running `drsg serve`, or served from the recording, under the policy of the agent's last model call. `--stand-in` answers the handshake from the plane and starts the server only for a call with no recorded result |
| `search <query> --plane` | semantic lookup: embeds the query, returns the nearest nodes |
| `context \| describe \| trace \| impact \| fathom <name> --plane` | the agent verbs over a digested code plane |
| `impact <name> --plane [--depth] [--across [attached\|all]] [--report]` | `--across` widens the radius past this repository: the planes this one attaches, or every plane this instance holds. `--report` renders it as Markdown for a pull request, and prints nothing where nothing reaches the symbol |
| `snippet <name \| path:start-end> --plane` | a symbol's source text, or a range of any file in the parsed tree |
| `grep <pattern> --plane [--regex] [--path] [--all-files]` | text search over that tree, ignored files excluded unless `--all-files`; each hit names the symbol it falls in |
| `traverse <key> --plane [--edge-type]` | the neighbours a hop (or several) away |
| `history [<name>] --plane [--exact] [--limit]` | the repository behind a plane: HEAD, branch and tag tips, rebases, newest commits. With a symbol, a path or a directory, the commits that changed what it holds — the code plane joined to the history beside it through the paths each commit records. `--exact` reads the declarations at each of those commits and its first parent: for a symbol, whether that commit moved it or only the file around it; for a path, which of the file's declarations moved; for a directory, how many moved beneath it, with the declarations named one line per file |
| `deployed [<target>] --plane [--ops] [--history]` | what commit a running thing was built from, and what runs a commit: the ops plane joined to the history beside it through the revision an image's tag carries. With rollouts imported, a workload lists them with the commits each shipped, a revision names the first rollout per environment that carried it, and a `deploy/…` key answers as that rollout |
| `recall <name> --at <rev> --plane [--vs <rev>] [--pattern]` | code as it was at a revision: a file, a range, a directory or a symbol; a search of that tree; or a diff from an older revision |
| `affected --plane [--vs <rev>] [--safe] [--depth] [--report\|--seeds]` | the tests a change reaches, grouped by the file that holds them: what is uncommitted in the working tree, or `<rev>..HEAD` with `--vs`. A lower bound — `--safe` adds every test under the packages the change touched. `--report` is Markdown for a pull request, `--seeds` the changed declarations' keys alone ([`ci/`](https://github.com/wangyingsm/dr-strange/tree/master/ci)) |
| `wire <path \| name> --plane [--verb] [--report]` | what serves an HTTP path and what asks for it, across every language in the plane and across the planes it attaches. `--report` renders it as Markdown, and prints nothing where the name states no route |
| `attach <name> --plane [--url] [--as] [--both]` | record a plane this one may ask: one here, or one another drsg serves |
| `detach <name> --plane` | forget an attachment (an absent name is reported, not an error) |
| `attachments --plane [--probe]` | what a plane attaches; `--probe` asks each remote one whether it answers now |
| `mount <path> [--as] [--url]` | serve another database's planes on a **running** drsg, now — these three speak its RPC rather than opening a file, since the server holds the store's lock |
| `unmount <name> [--url]` | stop serving a mount, releasing its store's lock — said when a fold in flight still holds it (an absent name is reported, not an error) |
| `mounts [--url]` | what that server serves: each mount with its directory and planes, and every plane with the tree it records |
| `queries [<id>] [--limit]` | the Cypher queries that have run; `cypher --history <id>` runs one again |
| `vectorize --plane` | embed a plane's nodes for similarity search |
| `plugin install \| list \| remove` | manage preprocessor plugins (sandboxed wasm parsers) |
| `snapshot <out>` / `restore <in>` | whole-database backup and restore |
| `stats` / `check` | summary counts / integrity scan |
| `serve [--addr]` | run the web dashboard + JSON-RPC API + MCP endpoint |
| `serve watch [--dir]` | serve, and keep a code plane synced to every commit |
| `update [--bin] [--dir]` | replace this binary with a newer release, if there is one |

A digested file may be Markdown or plain text, or any of Word, PowerPoint,
Excel, OpenDocument, RTF, EPUB, CSV and PDF — those are converted to Markdown
first, so the model reads headings, tables and lists rather than loose
characters. The format is detected from the file's contents, so a wrong
extension still works. A directory is walked and routed per file: source code
goes through the installed parser plugins as facts, documents go to the model
as prose.

Global options are `--db <path>`, `--config <path>` (the configuration file,
[Chapter 2](./getting-started.md#configuration-file)) and `--refuse-intact`.

`--refuse-intact` decides what opening the database does with a write-ahead log
that is damaged before its end. A crash can tear only the last record of the
log, and that torn tail is always cut away silently. A bad record followed by
intact commits is damage instead, from the disk or a copy, not a crash. By
default the open keeps every commit before the damage, discards the intact ones
after it, and logs a warning with the offset and the count. With
`--refuse-intact` the open fails, the log is left untouched, and the file can be
copied aside before a plain open truncates it. `drsg init` passes the flag on to
the `serve watch` process it starts. It is a flag only, never a configuration
key, and it does not reach `drsg-mcp` or databases mounted at runtime.

## Planes

```console
$ drsg --db graph.drsg plane create social
$ drsg --db graph.drsg plane list
$ drsg --db graph.drsg plane show social
$ drsg --db graph.drsg plane drop social
```

## Data in and out

Import and export use JSONL — one node or edge per line — so a plane round-trips
through the file system and integrates with other tooling:

```console
$ drsg --db graph.drsg import nodes.jsonl --plane social
$ drsg --db graph.drsg export --plane social > social.jsonl
$ drsg --db graph.drsg get @ada --plane social
```

A node's `external_key` is its identity within a plane, so `--on-conflict`
decides what happens when an imported key is already there:

| Policy | Effect |
|---|---|
| `error` *(default)* | Import nothing and name the colliding keys |
| `skip` | Keep the existing node; drop the incoming one |
| `update` | Overwrite the existing node's properties, and its labels when the line carries them |

```console
$ drsg --db graph.drsg import nodes.jsonl --on-conflict update
imported 0 nodes, 0 edges, 2 existing updated
```

Under `skip` and `update`, edges in the file still resolve to the node already
in the plane, so relationships load against existing data. Edges themselves
carry no key, so they are always appended — the policy governs node identity,
not edge deduplication. Lines without an `external_key` cannot collide and are
always inserted.

## Querying

A statement may be the openCypher subset or a serialized plan; either accepts `-`
to read from standard input. `--param` binds a `$name` placeholder to a JSON
value:

```console
$ drsg --db graph.drsg cypher --plane social \
    'MATCH (p:Person) WHERE p.age >= $min RETURN p' --param min=18

$ drsg --db graph.drsg query - --plane social < plan.json

$ drsg --db graph.drsg catalog --plane social
```

Every query that runs — from the CLI, the dashboard, or an agent over MCP — is
recorded. `queries` lists what has run, newest first, as id, time, plane and
the query folded onto one line; with an id it prints that one query's text
alone. `cypher --history` runs a recorded query again, against the plane it was
written for unless `--plane` says otherwise:

```console
$ drsg --db graph.drsg queries --limit 5
4	2026-09-05 08:14:02Z	social	MATCH (p:Person) WHERE p.age >= $min RETURN p
3	2026-09-05 08:11:47Z	social	MATCH (p:Person) RETURN count(*) AS people

$ drsg --db graph.drsg queries 3 > last.cypher
$ drsg --db graph.drsg cypher --history 3
```

The history is capped — two hundred entries by default — and the oldest is
dropped as a new one arrives. Re-running the query most recently recorded
restamps its entry rather than adding a second copy. Note that `drsg history`
is a different command: that one is a repository's commits.

## Graph algorithms

```console
$ drsg --db graph.drsg algo pagerank      --plane social --top 10
$ drsg --db graph.drsg algo components    --plane social
$ drsg --db graph.drsg algo shortest-path --plane social --src 1 --dst 42
$ drsg --db graph.drsg algo louvain       --plane social
$ drsg --db graph.drsg algo toposort      --plane social --edge-type FEEDS
$ drsg --db graph.drsg algo cycles        --plane social --edge-type FEEDS --top 1
```

`toposort` prints the plane in dependency order, each node with a generation —
its depth, so one generation has no path within it and can be processed in
parallel. Name the relation that claims the order with `--edge-type`: left
unset every edge counts, and an edge that means something else can deny the
order altogether. `--dir in` reads edges as "depends on" rather than "feeds".
A cyclic scope is an error naming a node on the cycle, never a partial order.

`cycles` is the other half of that answer: it prints each cycle as the node
list that closes it, `1 -> 2 -> 1`, and says plainly when there are none —
which is how you check that a plane is a DAG. `--top 1` stops at the first
one, the usual question before a write that must not create a loop. Note that
`components` cannot answer this: a DAG and a cyclic graph are both a single
weakly connected component.

## Retrieval and ingestion

Declare indexes, run fused search, ask in natural language, and ingest documents
([Chapter 3](./ai-native.md)). The LLM-backed commands read provider keys from
the environment:

```console
$ drsg --db graph.drsg index ensure  Doc embedding --plane social
$ drsg --db graph.drsg index keyword Doc body      --plane social --lang english

$ drsg --db graph.drsg hybrid "how does time-travel work" \
    --plane social --label Doc --vector embedding --keyword body --graph-hops 1

$ drsg --db graph.drsg ask "which companies does Ada work for?" \
    --plane social --chat deepseek --embed qwen

$ drsg --db graph.drsg digest notes.md --plane social --apply

$ drsg --db graph.drsg digest paper.md --plane papers --mode super --apply

$ drsg --db graph.drsg digest https://example.com/paper --plane papers \
    --topic "attention mechanism" --pages 6 --apply
```

An `http(s)://` argument is fetched rather than read from disk: the page is
converted to Markdown and its links followed under `--pages` / `--depth`, keeping
what is relevant to the page's own subject and to `--topic` if given ([Chapter
3](./ai-native.md#reading-from-a-url)). The scheme is required — a bare
`example.com` is a valid filename, and guessing which was meant would be worse
than asking. The command prints what it kept and what it dropped; there is no
selection prompt, which is what the dashboard's page list is for.

`--mode` selects how thoroughly the extraction is cleaned up: `coarse`
reconciles the label and edge-type vocabularies, `fine` (the default) also
merges entities that name the same thing, and `super` also re-reads every entity
against all of its passages — the most accurate, at roughly 15× the input token
usage ([Chapter 3](./ai-native.md#extraction-precision)).

## Backup and integrity

`snapshot` writes a consistent whole-database bundle at one commit sequence;
`restore` rebuilds it into an empty database, preserving ids, the commit
sequence, and the built search indexes ([Chapter 12](./architecture.md)).
`stats` and `check` report counts and scan every plane for readability:

```console
$ drsg --db graph.drsg snapshot backup.drsgsnap
$ drsg --db fresh.drsg  restore  backup.drsgsnap
$ drsg --db graph.drsg stats
$ drsg --db graph.drsg check
```

`check` also names storage runs written before block checksums existed. A
compaction rewrites what it merges, so a store written to often upgrades
itself, but one that settles below the compaction threshold keeps unchecked
blocks for good — and corruption in them reads as data rather than an error.
`upgrade` rewrites those runs, entry for entry, so nothing is reclaimed and
the store holds what it held:

```console
$ drsg --db graph.drsg upgrade
upgraded 2 storage runs to the checksummed format
```

## Serving

`serve` is the exception to the embedded model: it opens the database and then
exposes it over the network for the dashboard, the SDKs, and the MCP server.

```console
$ DRSG_TOKEN=please-change-me drsg --db graph.drsg serve --addr 0.0.0.0:7700
```

See [Chapter 2](./getting-started.md#running-the-server) for the server and its
configuration, [Chapter 5](./web-ui.md) for the dashboard, and [Chapter
6](./sdk.md) for the clients.

One setting from that configuration is not the server's alone: `[server]
retain_commits` — how many commits of history time-travel can reach — is
applied by every command above that opens the database, so a store fed by
`import` or `cypher` from the shell keeps the same window (20 by default, `0`
for unbounded) as it would under `serve`.
