# Coding Agent

The [previous chapter](./plugins.md) described how parser plugins turn a
repository into facts. This chapter is about what those facts buy a coding
agent — and, for the languages the official catalog does not cover, how to
build a plugin of your own.

Four commands take a repository to a queryable, commit-synced graph:

```console
# Install parser plugins: a name from the official catalog, no argument for
# an interactive chooser over it (0 = all), or any .wasm path or URL.
$ drsg plugin install

# Digest a repository into a plane named after it
$ drsg --db codes.drsg digest ~/src/myrepo --apply --no-embed

# Serve the API + MCP surface and keep the plane synced to every commit
$ drsg --db codes.drsg serve watch --dir ~/src/myrepo

# One symbol's whole neighborhood, one call
$ drsg --db codes.drsg context 'WriteTxn::delete_node' --plane myrepo
```

`--no-embed` skips embeddings — parsing needs no model. Run `drsg vectorize`
later to make the plane semantically searchable.

**`drsg init`** collapses the digest-and-serve steps into one command, run
from the repository itself once its plugins are installed: it digests the
working directory into a plane named after it, spawns `serve watch` detached
on a freshly-picked address and bearer token, and writes `.mcp.json` — Claude
Code's own convention, also read as-is by GitHub Copilot. It then writes a
matching MCP config for Cursor, OpenCode, Gemini CLI, Codex CLI, Trae or
Kimi Code, but only for a tool whose own marker (a directory it creates, or a
config file it already owns) is already present in the repository or on this
machine. Qoder and CodeBuddy need nothing extra — both read the project's own
`.mcp.json` — so `init` says so rather than writing a second file.

Where the token goes follows what each client can do. `.mcp.json` and
`.cursor/mcp.json` carry it literally — Cursor is a desktop app launched with
no shell environment to read one from — and both are added to the
`.gitignore` block `init` maintains (with the database, its sidecars and
`logs/`). `.trae/mcp.json` is the same case — Trae is a desktop IDE
too — and is gitignored with them. `.opencode.json` and
`.gemini/settings.json` existed before `init` and are as likely as not
committed, so they get an environment reference in the client's own syntax
(`{env:DRSG_TOKEN}`, `$DRSG_TOKEN`) instead, as the Codex entry always has
(`bearer_token_env_var`) and as Kimi Code does by naming the variable
(`bearerTokenEnvVar`); `init` prints the
`export DRSG_TOKEN=$(drsg token --unhide)` line to run before launching those
clients here. That line reads the token out of `.mcp.json` rather than spelling
it, because `init`'s output ends up in terminal scrollback, CI logs and agent
transcripts. `drsg token` is what reads it back, so the line needs nothing else
installed and says what to do when no `init` has run here yet.

**`drsg token` masks what it prints** — `AAAA…LmXw <40 characters>`, enough to
tell one repository's token from another's and not enough to use. `--unhide`
prints the token itself, for the command substitution above, where it goes
straight into the environment without reaching the screen. A token too short
for its ends to give it away is masked whole.

Trae gates project-scoped MCP behind **Settings > Beta > Enable Project MCP**,
so the file `init` writes is ignored until that is on; `init` says so on the
line it prints.

For Claude Code it also installs two hooks, in the repository's
`.claude/settings.local.json` (the per-user file, so nothing lands in the
tree a team shares) with the scripts beside the plugin store. A config tells
an agent where the graph is; the hooks tell it *when* to use it. The
`SessionStart` hook puts the rule in the agent's context — drsg first for
every code question, shell last — where it survives a resume and a
compaction. The `PreToolUse` hook meets an `rg`, `grep`, `cat` or `sed -n`
on code with the verb that answers instead. A leading `DRSG_RAW=<reason>`
runs the command untouched, and naming the reason is the whole of its cost:
`git` for history, `outside` for a file no plane holds, `mine` for one's own
logs, `logs` for program output, `lag` for a file this session has edited.
There is no reason for docs or config: the tree a plane attaches holds every
text file in it, so `grep` and `snippet` answer a markdown or TOML question as
readily as a Rust one, and the retired `=notcode` — which said otherwise — is
corrected where it is typed rather than honoured. Bare
`DRSG_RAW=1` is there for the case none of those names, and is counted rather
than silent — every twenty-fifth use reprints the verbs once, then lets the
immediate retry through (`DRSG_NAG_EVERY` sets the interval). A redirect or
heredoc is a write and passes; a search whose *pattern* holds an arrow
(`rg '>'`) or the hatch itself (`grep -n DRSG_RAW=1 x.rs`) is still a search
and is redirected — only a real leading assignment is a hatch. Re-running
`init` after the scripts' directory moved repoints the entries — only entries
whose command is exactly one of drsg's scripts; a team's own hooks, even one named
`my-drsg-shell-guard`, are left alone. The other hosts have no hooks; they get the same rule from the server's own MCP instructions, which
every host places in the system prompt.

```console
$ drsg init
plane 'myrepo' bootstrapped — serve watch pid 48213, http://127.0.0.1:51900/mcp
  + wrote ./.mcp.json
  + Claude Code: hooks in ./.claude/settings.local.json — a shell search or read on code is redirected to the drsg tools (DRSG_RAW=git|outside|mine|logs|lag <command> passes unremarked; bare DRSG_RAW=1 is counted)
  + Cursor: wrote ./.cursor/mcp.json
  + Gemini CLI: wrote ./.gemini/settings.json (no token inside it — export DRSG_TOKEN=$(drsg token --unhide) before launching `gemini` here)
```

**Run `drsg init` again whenever the server is gone.** It spawns `serve
watch` detached and records that process's address and bearer token in
`.mcp.json`, but nothing ever restarts it: an MCP `http` entry tells a client
where to connect, not what to launch, so no agent relaunches it and it does
not survive a reboot, a crash, or a kill. Re-running `init` is the way back,
and it is safe at any time — it probes the recorded endpoint first (`GET
/health`, which the server leaves unauthenticated for exactly this), leaves a
live server alone without opening the database, and restarts a dead one on
the *same* address and token, skipping the re-parse because the plane resumes
from its recorded commit.

```console
$ drsg init                       # already up: nothing to do
drsg is already serving . at http://127.0.0.1:51900/mcp — reusing it, the plane is untouched

$ drsg init                       # after a reboot: same address, same token
plane 'myrepo' restarted — serve watch pid 51002, http://127.0.0.1:51900/mcp
```

Leaving the database closed on the reuse path is what makes this safe to run
against a server that is already up: one process at a time may open the
plane, so an `init` that opened it to check would be the very collision it is
meant to avoid. Every agent's configuration stays valid across a restart,
because the address and token are recovered from `.mcp.json` rather than
generated afresh — and if that recorded port has since been taken by another
process, `init` moves to a free one and says so. Pinning `addr` and `token`
under `[server]` in `drsg.toml` fixes the endpoint outright.

**`--rebuild` drops the plane and reads the tree again.** The parser plugins
decide what a source file means, so an upgraded plugin only shows up in a
plane that has been folded through the new one — a resumed plane keeps
whatever the old parser made of the files it had already seen. `--rebuild`
stops the server that holds the database (it also holds the old copy of every
plugin), rebuilds from the whole tree, and comes back on the same address and
token, so no agent's configuration changes underneath it:

```console
$ drsg plugin install rust        # a newer parser
$ drsg init --rebuild
stopping serve watch pid 51002 — the plane is about to be rebuilt
plane 'myrepo' rebuilt — serve watch pid 51188, http://127.0.0.1:51900/mcp
```

Facts only, as ever: embeddings come back on the next `drsg digest`.

So: once per repository, then again whenever the server is gone, and with
`--rebuild` when a plugin has changed what the tree means.

## What the facts buy an agent

An agent working from grep reconstructs structure on every question: search,
open files, read, infer who calls what, repeat. A digested plane has already
done that work, once, with a parser — so structural questions become **one
round trip** instead of a search-and-read loop.

Thirteen verbs carry the workload, identical over MCP
([Chapter 8](./mcp.md)) and the CLI ([Chapter 7](./embedded-cli.md); `grep`,
`snippet` and `recall` read the tree the plane was parsed from, which `--root`
names when the plane records none of its own):

| Verb | The question it answers |
|---|---|
| `context` | everything about one symbol — definition, callers with call sites, callees, references, and what encloses it by span where no edge relates them — the primary verb |
| `search` | "I don't know the name": semantic top-k over the plane's embeddings |
| `describe` | one symbol's properties — the lightweight node-only view |
| `grep` | text over the watched source tree, docs and config as much as code — literal or regex, path-scoped, with context lines; each hit names the symbol it falls in; what the tree's ignore files exclude is left out unless `all_files`; bounded and counted |
| `trace` | how one symbol reaches another: the shortest recorded call path |
| `impact` | blast radius: everything reaching a symbol, grouped by distance, with what the parse could not bind counted beside the total rather than in it — and, asked `--across`, which other repositories the radius reaches |
| `fathom` | what kind of place a symbol sits in: the region within a few hops, by label and edge type, with its hubs |
| `snippet` | a symbol's source text, or a range of a file (`path:start-end`) — the `sed -n` an agent no longer needs |
| `recall` | the code as it was at a commit — a file, a symbol's declaration then, a search of that tree, or a diff between two revisions — the `git show` and `git log -p` an agent no longer needs |
| `history` | the repository behind the code: where HEAD is, what the branches and tags point at, what was rebased, and the newest commits |
| `deployed` | what commit a running thing was built from, and what runs a commit — the manifests' ops plane joined to the history beside it |
| `runs` | the agent runs recorded against this repository, task by task — how many, in how many environments, reaching how many distinct endings |
| `diverge` | where one task's runs split, and what each branch said there |
| `compare` | two sets of runs against each other — pass rate per check, the trajectories each took, calls and tokens — with whether each difference is decided |
| `affected` | the tests a change reaches — the uncommitted working tree, or `<rev>..HEAD` — so a run is scoped to the change rather than the suite; says that it is a lower bound, and `--safe` trades the saving back for certainty |
| `wire` | what serves an HTTP path and what asks for it, matched across every language in the plane — and across the planes it attaches |

`grep` and `snippet` open files only inside the tree they belong to — the
directory the server watches, or the one a plane was digested from — and refuse
a path that leaves it (`..`, an absolute path, a symlink out of the checkout);
see [Chapter 8](./mcp.md) for how that differs between the stdio and the shared
server.

Every answer is compact one-fact-per-line text, sized for a model's context
window rather than a terminal, and `context` keeps itself within a fixed
budget by tightening its per-group caps and saying what it elided.

Under `serve watch`, the graph tracks every commit: changed files re-run
through the plugins and the plane is updated in place — new symbols created,
gone ones deleted, edges rewritten — converging on exactly what a full
re-digest would build. Each answer opens with `synced: commit <sha>`, so an
agent knows *which* code it is reasoning about; the working tree's uncommitted
edits are invisible until committed, and the answer says so by naming the
commit.

History is the other half. A digest of a git checkout also writes
`<name>_git`, and `recall` reads the code as it was at any commit that plane
names — by sha, branch, tag, date or `HEAD~n` — so "what did this function look
like before the refactor" is one call rather than a checkout. A symbol is
located by parsing its file as it was at that commit, not by today's line
numbers, and a symbol the commit did not declare is reported as absent, with
what its file did declare.

Operations are the third plane. A digest of Compose files, Kubernetes
manifests or Terraform configuration writes `<name>_ops` — the workloads, the
containers, the images they run, the infrastructure underneath — and
`deployed` joins it to the history through the one string both ends name: the
image's tag. Where a pipeline wrote a revision into that tag, *"which commit
is this service running"* is one call. Where it did not, the answer says which
of the reasons applies — a floating tag, a digest that pins bytes rather than
provenance, a revision no commit here holds — because a verb that answered
all three with nothing would leave a reader unable to tell a gap from a fact.
Planes are hard namespaces, so this is a read of two of them rather than an
edge between them.

What the manifests cannot say is who actually calls whom. `ops traces` folds
an OpenTelemetry export into that: a span and its parent in another service
are one `CALLS` edge, carrying the spans that witnessed it and marked
`origin: observed`, because it is the one edge in the plane that no file
declared. A service the manifests declare is named as they name it — the edge
lands on the key the Kubernetes or Compose reader minted — and a service
traces show that nothing here declares gets a node of its own under
`observed/`, which is how *"what is running that we never wrote down"*
becomes a query. Spans whose parent fell outside what was read are counted
and said, so the dependency set is a stated lower bound rather than a claim
of completeness.

Nor can the manifests say when something was rolled out, or what ran before
it. `ops deploys` imports that record from the system that performed the
rollout — a Kubernetes export of ReplicaSets and ControllerRevisions, or the
deployments a GitHub or GitLab project lists — as one `DeployEvent` per
rollout, chained newest to oldest per environment and workload. It is pulled,
never pushed: drsg holds no credential to a cluster or a forge, and the
import is idempotent, so it can run after every deploy job; a later import
updates the status of a rollout already recorded. A rollout's
revision is the one its source stated, else the one its image tag carries,
and never one inferred from time. `deployed` then reads the record in both
directions. A workload lists its rollouts with the commits each shipped —
the range from the commit of the rollout it replaced, marked as a rollback
or a divergence where it went backwards or sideways. A revision names the
first rollout in each environment that carried it, and whether the newest
still does, which is *"is this fix in production"* as one call. A Kubernetes
export holds the last few ReplicaSets only, so a chain that begins where an
export did is said to be a lower bound.

The agents working on the code are the fourth. `drsg replay import` folds
recorded runs into `<name>_runs`: what each model call was asked and what it
answered, as a path from the task through the environment (system prompt and
tools) to every message. A node's key is its content and its parent's key, so
two runs that said the same thing are one path, and the tree forks exactly
where they first differed; what differs per run — tokens, model, request ids,
timestamps — rides on that run's own edges. Claude Code records a run when
`CLAUDE_CODE_ENABLE_TELEMETRY=1` and `OTEL_LOG_RAW_API_BODIES=file:<dir>` are
set (version 2.1.274 or later, for the `index.jsonl` the import reads); the
bodies hold the whole conversation, so the directory is as sensitive as the
transcript. Text that changes between runs without the model seeing a different
conversation — a billing header, a remaining-token note, a per-session
scratchpad path, tool-call ids — is normalised before keys are taken. Noise
only you know of, such as a date your agent writes into its prompt, goes in
`[replay.normalise]` in `drsg.toml`: each `replace` rule's matches become its
`with`, taken literally. Such a rule changes keys, so one too broad merges
states the model saw differently; each run records the rule set it was
imported under, and each hop the rules that changed its message. Each answer
also gets a signature, `sig`, on the run's hop into it: the tools it called with
their arguments, in order, or `answer` when it called none, its prose left out.
Two runs whose exact states never meet can still be aligned step by step on it.
`[replay.signature.<tool>]` leaves arguments out of one tool's signature or
rewrites them; it never changes a key. `runs`
then lists a repository's runs task by task, with how many distinct endings
each task reached, and `diverge` walks one task's runs together and names the
first step where they split and what each branch said there. A split at the
environment names the tool whose definition changed, because a harness that
served a different tool is not the model answering differently — the
distinction this plane exists to draw, since a change to an agent is judged
against the spread of its runs, not against one of them.

What makes a run good is yours to say, in `[[replay.check]]`. `final_matches`
passes when the final answer matches a regular expression; `grounded_numbers`
passes when every number in the final answer appears in a tool result or in
what the user said, written either way (`1,234.50` and `1234.5` are one
number), and an answer with no numbers passes it. Checks are evaluated from the
plane, along each run's own path, and each run's verdicts are stored on its
`Run` node as `checks`; `replay import --apply` judges the runs it imports, and
`replay check --apply` judges every run again after a check changes.

`compare` sets two groups of runs against each other, each picked by filters
over the runs' own properties: `model=…`, `session=…`, `source=…`, and
`since=`/`until=` on the start time, joined by `,`, so a group never has to be
labelled when it is imported. For each check it gives both pass rates and
Fisher's exact test, and when the difference is undecided, about how many runs a
side would decide it at that size. It lists the trajectories — each run's
sequence of step signatures — with how often each side took each, tested one by
one and corrected for how many were tested; trajectories that call the same
tools are told apart by the first step where they differ. Model calls, input and
output tokens get a bootstrap interval of the difference in means, drawn only
when each side has at least five runs. These are the numbers that separate a
change from jitter: in the runs this plane was designed on, seven of ten
against two of five looked like a regression and was not (p = 0.33).

`replay forget <run>…` removes runs, named as `runs` lists them or by key: each
run's own steps and its `Run` node go, and so does every message on its path
that no other run reaches. The task, the environment and every message another
run passes through are kept, so forgetting a run never changes what the runs
left behind say. Like `import` and `check`, it reports what it would remove —
steps, nodes, and the shared nodes it keeps — until `--apply`; the MCP `forget`
verb takes `apply` the same way.

Runs need not wait for an export. `drsg serve` relays a model API under
`/replay/`, and an agent whose base URL points there runs unchanged: it sends
nothing it would not send in production, and each call it makes is folded into
`<plane>_runs` as it is answered. Anthropic Messages, OpenAI Chat Completions,
OpenAI Responses and Gemini `generateContent` are read, streamed or not.

```console
$ ANTHROPIC_BASE_URL=http://127.0.0.1:7700/replay/myrepo/replay/anthropic claude
$ OPENAI_BASE_URL=http://127.0.0.1:7700/replay/myrepo/strict/openai/v1 python agent.py
$ GOOGLE_GEMINI_BASE_URL=http://127.0.0.1:7700/replay/myrepo/record/gemini python gemini_agent.py
```

The base URL carries the policy. `record` asks the model every time. `replay`
serves the answer most recorded runs gave at that exact state, and asks the
model where the conversation leaves the recorded tree, recording the new
branch; `pin:<run>` serves one run's answers instead. `strict` refuses a call it
has no answer for, naming what was recorded where the conversation left the
tree, which is how a test shows that a change to an agent did not take a new
path. A state is exact: another system prompt or tool list is another input,
and is never served a recorded answer. Each answer keeps the system prompt and
tools of its own call, so an agent that loads a tool mid-run, as Claude Code
does through `ToolSearch`, is served from there on when it loads the same one.
One recording serves both kinds of
client — an answer is kept whole, and played back as a stream when the call
asks for one. A call continues the run whose last answer its conversation
extends, and otherwise starts a run; `POST /replay/<plane>/run/<name>` names
the runs that follow, for a harness that labels its own, and
`POST /replay/<plane>/run` returns to telling them apart by conversation.
The routes forward the caller's own API key and record bodies only, never
headers. For that reason they answer this machine alone — a loopback peer, a
loopback `Host`, no browser `Origin` — and no token opens them from elsewhere:
a query-string credential in a base URL is mangled by most official SDKs, and
an agent that sent a header only a test needs would no longer be the agent in
production. `[replay.upstream]` moves a provider, to a local OpenAI-compatible
server for instance.

A threaded call names an earlier answer and carries only what is new since:
OpenAI Responses by `previous_response_id`, Anthropic's thread form by a
`thread` of type `continue`. The relay keeps the calls it has answered, so it
records and looks up such a call as the whole conversation it stands for. A
replayed answer is given an id the relay issues, because no provider ever saw
it; a continue of that id resolves here, and if it misses and goes to the
model it is sent as the whole conversation, without the id. A continue of an
answer this server never saw — one from before a restart, say — is refused by
`strict` and `pin:`, and relayed unrecorded by `record` and `replay`.

An agent that reports its own calls is recorded without moving its base URL.
Each agent's runs carry its name as their `source`, and a live run continues
only runs of the same source.

| Agent | How | Source | Served by `replay`/`strict` |
|---|---|---|---|
| Claude Code | OTLP logs, `OTEL_LOG_RAW_API_BODIES=1` | `claude-code` | yes |
| CodeBuddy Code | OTLP traces, `OTEL_LOG_RAW_API_BODIES=1` | `codebuddy` | no |
| OpenCode (any AI SDK app) | OTLP traces, `experimental.openTelemetry` | `ai-sdk` | no |
| pi | `integrations/pi/drsg-replay.ts` | `pi` | yes |
| Codex | `replay import --from codex` on `CODEX_ROLLOUT_TRACE_ROOT` | `codex` | no |
| CodeBuddy Code, pi | `replay import --from codebuddy` / `--from pi` | `codebuddy` / `pi` | no |

Point an exporter at `http://127.0.0.1:7700/replay/<plane>/otlp`
(`OTEL_EXPORTER_OTLP_ENDPOINT`): `/v1/logs` and `/v1/traces` take OTLP/HTTP in
JSON or protobuf, gzipped or not, and what they refuse — a body cut at the
agent's content limit, a threaded call whose start this server never saw — is
answered as OTLP's `partial_success`, which the exporter reports. An answer is
served only when what was recorded is the body a client received: Claude Code
exports the response body, and pi's extension the provider's own stream
events, which are assembled as the proxy assembles a relayed stream. CodeBuddy
Code, the AI SDK, Codex and pi's session files keep the agent's account of an
answer instead; those runs are compared and diverged like any other, but never
replayed. pi's session files also lack the tool definitions, so a run imported
from them keys on an empty tool list.

Two limits come from the agents. CodeBuddy Code cuts an inline body at 60 KB,
with no setting to raise it; record a long conversation with
`OTEL_LOG_RAW_API_BODIES=file:<dir>` and `replay import --from codebuddy`.
`opencode run` exits before its last span is exported, so the final call of
every task is lost; record OpenCode through the proxy instead, by pointing its
provider's `baseURL` at `/replay/<plane>/record/openai/v1` (or `…/anthropic`),
which keeps every call, each with a body a replay can serve.

A replayed model asks for tools, and a replay that ran them would not be one:
a file read twice is two reads of whatever is there now. `drsg replay mcp`
stands where the agent's config names a stdio MCP server's command, with the
server's own command after `--`:

```json
{ "mcpServers": { "fs": {
    "command": "drsg",
    "args": ["replay", "mcp", "--plane", "myrepo", "--name", "fs",
             "--", "npx", "@modelcontextprotocol/server-filesystem", "."] } } }
```

Every message passes through unread except a `tools/call`, which it puts to
`drsg serve` under the policy of the model call the agent last made through
`/replay`. Under `record` the server answers, and its result is kept as a
`ToolResult` node under the model answer that asked for it, by a `CALLED` edge
naming the run. Under `replay` a kept result is served without the server,
marked `_meta.drsg.replayed_from` with the run it came from; a call the
recording never made goes to the server and is recorded. Under `strict` such a
call is refused, as an MCP error naming the tool and the server. A run recorded before any tool
call was still holds each result as the `tool_result` the agent sent back to the
model; a replay serves that text and marks it `derived`, because it is the
agent's copy of the result and not the server's. The server's handshake
(`initialize` and `tools/list`) is kept too, so with `--stand-in` the shim
answers it from the plane and starts the server only when a call has no kept
result — a replay that never touches the tool never starts it. Tools that are
not an MCP server — functions an agent's own code calls — are recorded and
replayed by the [SDKs](./sdk.md#recording-and-replaying-an-agent), which wrap
each function the same way.

A run is a measurement of the agent's code as it stood, so each run is placed in
the repository's history. At its first call it is stamped from the repository
the plane was digested from: `base` is the commit the working tree sat on,
`tree` the git tree the working tree would commit as, and `rev` the commit whose
code ran — set only when that is exact, so a run on uncommitted code has a
`base` and no `rev`. When a later commit's tree is a run's own tree, the run is
settled on it without being asked: `drsg serve` looks each time it syncs a
commit. A commit that is not exactly what ran — a partial commit, an edit made
after the run — settles nothing, and `replay stamp <run>… --rev <rev> --apply`
says so by hand, marking the run `rev_by: hand`; `tree:<prefix>` names every
run made on one working tree. An untracked file over 8 MiB is left out of the
tree, which is then marked partial. `compare` selects on these: `rev=` the
commit the code was exactly, `base=` the one it was made on, and `dirty=true`
the runs on uncommitted code, each resolved through `<name>_git`, so a branch,
a tag or `HEAD~3` names a side:

```console
$ drsg replay compare rev=v2.3.0 --vs dirty=true --plane myrepo
```

Some outcomes a regular expression cannot judge. A `[[replay.judge]]` puts a
rubric to a model instead:

```toml
[[replay.judge]]
name = "region"
rubric = "The answer names the region with the highest revenue."
provider = "ollama"        # any provider `drsg ask` takes; default openai
model = "gemma4:e4b"
against = "south"          # the check it is calibrated against; default: all of them
samples = 3                # asks per run; the majority is the verdict
min_runs = 20              # calibration needs this many runs judged by both
min_kappa = 0.6
```

`replay judge --plane myrepo --apply` shows the model each run's task, what the
agent was given — its user turns and tool results, the newest kept first, 2,000
characters each and 20,000 in all — its final answer and the rubric, and reads
PASS or FAIL off the first line of the reply. Each sample is cached on the run's
last message, under the model's name and a hash of the prompt, so runs that end
alike share it, a second run asks only for the samples still missing, and a
rewritten rubric starts over. A reply that fails or says neither is reported
and not cached. With more than one sample, the majority is the verdict; an even
split is no verdict, and the report gives how often repeated asks flipped.
Without `--apply` it asks nothing and says how many calls applying would make.

A judge is trusted only as far as it agrees with what is already trusted. Each
report gives its agreement with its check over the runs both judged, and
Cohen's κ, which discounts the agreement chance alone would give; κ is `n/a`
when either side gave one verdict to every run, since there is then nothing to
measure. A judge is *calibrated* once both thresholds are met, and only then
does `compare` test its verdicts, as a row named `<judge> (judge)`; an
uncalibrated one is listed with its numbers and left out. The threshold is not
a formality: on three recorded Claude Code runs, a 4B local model asked
whether an answer stated a dollar amount said no to one that opened with
`$2,744.50`, every time, agreeing with the check on one run in three (κ 0.00);
the same model, asked whether the first sentence contained a `$`, agreed on
every run (κ 1.00). Run `replay check --apply` before judging, since
calibration reads the checks' stored verdicts.

The web UI's [Runs](./web-ui.md#runs) view draws a task's runs as this chapter
describes them: one tree, each shared turn once, a fork where runs first differ.

## Routes: where the graph stops being one repository

A call edge needs a callee the parser can see. An HTTP request has none: a page
calls `/api/v1/orders/42` and the handler is a controller in another language,
often in another repository, with nothing between them but a string. Such a
graph holds both files and no connection.

Each language states its routes in its own way — an annotation carrying a path
(`@GetMapping`, `@app.get`, `#[get]`), a registration call whose name is the
verb (`app.get('/x', h)`, `r.GET`, `http.HandleFunc`), or a client call with a
path argument. The plugins record all three in one vocabulary, on the symbol
that already exists: **`serves`** for a declaration, **`requests`** for a call,
each a `VERB /path/{}` with every variable segment reduced to `{}`. The Go,
Java, Python, Rust and TypeScript plugins write them today.

Nothing new is drawn in the graph. No `Route` node, no `SERVES` edge — a
synthesised edge would freeze a guess, and a path assembled at runtime is a
guess. `wire` computes the correspondence per call and reports what it could
not match: a request reaching no declaration, a declaration nothing asks for
(a dead endpoint, useful in itself), and a prefix the source never states. A
side that writes no verb matches every verb on the path **and says so**.

`attach` is the second half. Frontend and backend are separate repositories,
so they are separate planes, and an attachment records the one fact that joins
them — *this plane may ask that one*. It carries no vocabulary of its own:
what the question is, and what key the two sides match on, belongs to the verb
asking it — so any verb that needs to cross graphs reads the same record.

```console
$ drsg attach fe --plane be --both     # two planes on this drsg, both ways
$ drsg attach front --plane be --url http://127.0.0.1:36500 --as fe
$ drsg attachments --plane be --probe  # does each one answer right now?
```

A plane on this drsg is read directly. One another drsg serves is read over
`plane.query`, the read method every drsg already serves — so crossing
instances adds no protocol and no SDK method, and an attachment that cannot be
reached is named with the reason rather than skipped. Every row names the graph
it came from, so an answer spanning two repositories still says where each
fact lives.

> **Two senses of "attached".** A plane whose *source tree* is synced is also
> called attached (`serve watch`, `synced_root`). That is the tree behind one
> plane; an attachment here is another plane this one may ask. The two are
> unrelated.

## A shared library, and the repositories that depend on it

"Which business repositories would this change break?" is the same question
`impact` already answers, asked one repository out. A change to a class in a
common library is local; its consequences are not, and a radius walked in one
plane cannot see them.

`impact --across` answers it in the other graphs too, by **two keys both sides
already state** — nothing new is extracted, and no plugin needed changing:

| join | this plane holds | a dependent holds |
|---|---|---|
| **build** | `Manifest.declares` — the coordinate its own manifest publishes | a node keyed by that coordinate, with `version` and `scope` on the `DEPENDS_ON` edge |
| **code** | the changed symbol, and every key in its radius | the same key as a stand-in, labelled `External` |

The coordinate is *read from this plane*, never mapped onto it. A Maven
coordinate (`com.acme:common-base`) and a Java package (`com.acme.common…`)
cannot be mapped to one another without a guess — which is why the `deps`
plugin records a build dependency and declines to join it to any import.
Standing in the library there is nothing to guess: its own `pom.xml` says
which coordinate it publishes, and a dependent's `pom.xml` keys its
declaration the same way.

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

`svcorders` is reached through `Dated` rather than through the changed class
itself — a key the radius holds, not only its seed. `svcbilling` declares the
dependency at an older version and touches none of it, which is an answer
worth having.

Two scopes, because two environments ask this differently. `--across` alone
reads the planes this one attaches: explicit, and the only scope that can
reach another drsg. `--across all` reads every plane this instance holds, so a
machine that was handed thirty repositories needs no setup to be asked across
them; an empty plane and a `…_git` history plane are not among them. Either
way the answer names the graphs it read, and the ones it could not.

Without `--across` the answer is unchanged, byte for byte. Unlike `wire`,
which crosses graphs unasked because a route's two halves live in different
repositories by nature, a radius *is* complete within one repository — adding
graphs changes what the total counts, so a caller says how far to look.

A graph another drsg serves answers with nodes, since that is what
`plane.query` returns and a version is a fact about an edge. It therefore
reports which keys it holds — itself the statement that something in it
references them, a stand-in existing only where a reference minted one — and
names the call that reads the rest:

```console
across  commonlib, far
in far  at http://127.0.0.1:36600
  declares  com.acme:common-base  (the manifest and its version are read there)
  com.acme.common.Dated  ← referenced; what references it is read there
  ask that drsg for the rest: `impact <key> --plane svcorders`
```

One more distinction it keeps: a graph holding a key *without* `External` is
not a dependent but the same code again — vendored, or digested twice — and is
reported as `holds its own` rather than counted as a user.

## In CI: the pull-request impact report

The same verbs answer for a reviewer, who has a diff and no graph. A pull
request gets one comment: the tests the change reaches, what calls the
declarations it touched, and the routes they are on — each seed's own, and
those of the type that contains it, because Spring MVC states a route on the
handler method while Dubbo states one on the type, and a changed declaration
is usually a method.

Nothing is cached, because nothing needs to be. A digest of this repository —
111k lines of eight languages — takes under three seconds, builds no index an
answer here needs, and calls no model, so the graph is rebuilt at the head
commit of every run. That is cheaper than keeping one warm, and it is the
reason the answer cannot be stale.

```console
$ drsg digest . --apply --code-only --no-embed --no-git --plane ci
$ drsg affected --plane ci --vs "$BASE" --report
$ drsg affected --plane ci --vs "$BASE" --seeds |
    while read -r sym; do drsg impact "$sym" --plane ci --report; done
```

`--report` renders a verb's answer as Markdown, and prints **nothing at all**
when it has nothing to report: a symbol nothing reaches, a declaration on no
route, a change that named no declaration at all. A template then decides
whether a section belongs by testing a file for emptiness, instead of matching
prose that may be reworded. `--seeds` prints the changed declarations' keys,
one per line and nothing else, which is what the loop above reads.

The three verbs take the same thing as a `report` parameter over MCP, so an
agent asked to write the comment itself produces the same Markdown. `--seeds`
stays on the CLI: a stream of bare keys is a loop's input, not an answer.

The notes are the compact ones, quoted. A reviewer is owed the caveat an agent
gets — that a recorded edge is a lower bound, and that a test reaching the
change through dynamic dispatch has no edge to be found by — so the report
carries the same sentence rather than a softer one.

A GitHub Action and a GitLab CI template are published with drsg, in
[`ci/`](https://github.com/wangyingsm/dr-strange/tree/master/ci): the action
writes the job summary and keeps one comment up to date, the template writes an
artifact and a merge-request note. Both are a few lines of shell around the
calls above, and `ci/README.md` documents every input.

## Honesty is the load-bearing feature

An agent acts on what a tool tells it, so the family rule — *a wrong edge is
worse than a missing one* — shapes every answer:

- **An ambiguous name is never guessed at.** Two symbols named `delete_node`?
  The reply is the candidate list, and the exact-key retry costs one call —
  cheaper than one wrong answer confidently followed.
- **A call listing is a stated lower bound.** What the parser could not
  resolve is present as `UnresolvedRef` entries with reasons, rendered right
  in `context` — so "who calls this" comes back with the unresolved residue
  attached instead of silently shortened.
- **The graph names its blind spots in-band**: the honesty footer, the
  `synced:` line, elision counts. An agent can decide for itself when to fall
  back to `grep` — and the `grep` verb is on the same surface, so the
  fallback is one more round trip, not a change of tools.

In benchmarks against a ripgrep workflow and two open-source code-graph MCP
tools — same corpora, same tasks, one tool per agent — this combination
completed every task shape (callers, impact, flow, a compound audit) in 2–4
tool calls at the lowest marginal token cost, and was the only tool whose
answers state their own bounds. Methodology and full tables:
[AGENT-BENCHMARKS.md](https://github.com/wangyingsm/dr-strange/blob/master/AGENT-BENCHMARKS.md).

## Building a plugin for a new language

The plugin system is open: a community parser built against the SDK installs
and runs in the same sandbox as an official one, under the same
[contract](./plugins.md#the-contract) and the same
[no-LLM rule](./plugins.md#no-llm-in-a-plugin--the-rule). The pattern every
official plugin follows — and the strongest advice for a new one — is to wrap
a **mature, ideally canonical parser** (syn, swc, ruff, tree-sitter) rather
than write one, and to keep the parser a plain native library under a thin
component wrapper, so its tests need no wasm toolchain at all.

### Rust

Depend on the SDK and implement either the two-phase contract or, for a
format without cross-file work, the one-function facade:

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

A real language parser implements the generated `Guest` trait directly —
`parse` returns a serialized partial per chunk, `assemble` resolves across
all of them — and pulls neighbouring files through the host bindings. The
official `plugins/rust` is the worked example.

### Go

Implement the `ext.Plugin` interface and build with TinyGo (≥ 0.41, with
`wasm-tools` on the `PATH`):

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

The flags are load-bearing (the extensions repository's `justfile` explains
why), and one rule runs through the Go SDK: copy everything lifted from the
ABI before use — a `cm` slice is a view the collector can move out from under
you.

### What a good parser keeps

The [family promises](./plugins.md#what-every-official-parser-promises) are
conventions, but an agent's trust rests on them, so a new plugin should keep
every one: the language's own qualified names as keys, `file`/`line` on every
fact, resolution stamps on every edge, the unresolved ledger instead of
guesses, `External` stand-ins for code outside the tree. Test the parser
natively against real source from the language's ecosystem; run
`just check-wit` before building, so the vendored contract copies match the
canonical one.

To offer it to everyone: contributions start as an issue on the
[extensions repository](https://github.com/wangyingsm/dr-strange-extension)
naming the parser you would build on, and land as
`plugins/<name>/{parser,component}` with a native test suite — CI builds
every component and runs every suite on each push.
