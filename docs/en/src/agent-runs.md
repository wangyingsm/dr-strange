# Agent Runs

An agent built on a model API — one that writes code, automates a workflow,
drafts text, or orchestrates other agents — changes by its prompt, its tools and
its model. Such a change is usually judged by running the agent once and
reading the result, and one run cannot tell a regression from the model's
jitter: the same agent, asked the same thing, answers differently from run to
run. This chapter is about telling the two apart.

`drsg replay` records an agent's runs — every model call, and the tool results
between them — into a `<name>_runs` plane, one conversation tree per task. It
shows where runs diverge and whether they pass the checks you define; it
compares two groups of runs with the statistics that separate a change from
noise; and it serves a recording back in place of the model and the tools, so a
test can show that a changed agent still takes a recorded path.

Nothing here depends on what the agent does. It needs only to reach its model
through `drsg serve` — by its base URL, or the `replay` helper in the
[SDKs](./sdk.md#recording-and-replaying-an-agent) — or to report its own calls,
or to be one whose recordings `replay import` reads. `<name>` is any plane
name: beside a repository's code plane ([Chapter 10](./coding-agent.md)) runs
are also placed in that repository's history, and a plane of its own works the
same way without it.

## The runs plane

`drsg replay import` folds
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
then lists a plane's runs task by task, with how many distinct endings
each task reached, and `diverge` walks one task's runs together and names the
first step where they split and what each branch said there. A split at the
environment names the tool whose definition changed, because a harness that
served a different tool is not the model answering differently — the
distinction this plane exists to draw, since a change to an agent is judged
against the spread of its runs, not against one of them.

### Pictures, sound and video

A picture, a sound, a video or a file in a message is read the same way in
every wire format: Anthropic `image` and `document`, OpenAI `image_url`,
`input_audio` and `file`, Responses `input_image` and `input_file`, and Gemini
`inlineData` and `fileData`. It is kept with its media type, and with its bytes
when the message carries them or its URL or file id when it names them. The
bytes are part of the message's key, so a run shown a different screenshot is a
different conversation and replay does not serve it the first one's answer. A
picture a tool returned, such as a computer-use screenshot or an MCP image
result, is kept beside the tool's text rather than written into it. A replayed
tool result serves it back as an image. `show`, `diverge`, `diff`, `runs` and
the Runs view name each part by its type, size and digest, as
`[image/png 412 KB sha:3f9a…]`, or by its link, and never print its bytes. An
answer is served as the body that was recorded, so a picture or a sound the
model produced is served back byte for byte.

## Checks

What makes a run good is yours to say, in `[[replay.check]]`. `final_matches`
passes when the final answer matches a regular expression; `grounded_numbers`
passes when every number in the final answer appears in a tool result or in
what the user said, written either way (`1,234.50` and `1234.5` are one
number), and an answer with no numbers passes it. Checks are evaluated from the
plane, along each run's own path, and each run's verdicts are stored on its
`Run` node as `checks`; `replay import --apply` judges the runs it imports, and
`replay check --apply` judges every run again after a check changes.

With no `[[replay.check]]`, or only ones left empty, each run gets the built-in
`outcome` check instead. It reads the final answer for signs of failure (error,
failed, could not, 失败, 无法, …) and of success (done, fixed, passed, 完成,
通过, ✅, …), and does not count a sign that a negation precedes in the same
clause, so "no errors" is not a failure and "could not finish" is not a success.
An answer fails only when it shows a failure and no success; one that shows
neither, and a run with no answer, passes. It is a fallback, not a judgement of
the task: writing a check of your own replaces it.

## Comparing runs

`compare` sets two groups of runs against each other, each picked by filters
over the runs' own properties: `model=…`, `session=…`, `source=…`, and
`since=`/`until=` on the start time, joined by `,`, so a group never has to be
labelled when it is imported. A run the relay replayed is left out of both
groups, and counted, unless a group selects it with `served=replay`
([Recording through the relay](#recording-through-the-relay)). For each check it gives both pass rates and
Fisher's exact test, and when the difference is undecided, about how many runs a
side would decide it at that size. It lists the trajectories — each run's
sequence of step signatures — with how often each side took each, tested one by
one and corrected for how many were tested; trajectories that call the same
tools are told apart by the first step where they differ. Model calls, input and
output tokens get a bootstrap interval of the difference in means, drawn only
when each side has at least five runs. These are the numbers that separate a
change from jitter: in the runs this plane was designed on, seven of ten
against two of five looked like a regression and was not (p = 0.33).

Between the checks and the trajectories, `compare` lists the *first forks*: for
each task with runs on both sides, the step where those runs first differ, what
changed there — an excerpt of the message, or, at the environment, the tools
defined differently, the JSON path where the two definitions first part and the
text there — and, for each branch, its runs on side A and side B and the pass
rate of every check over the runs that took it. A check whose rate differs
between the branches is marked `≠`, and forks whose branches lead to different
outcomes come first, at most five. This is the section that answers what changed
and what it led to; it describes the recorded runs and is not a test, since a
branch is often too few runs to decide anything.

## Reading a pipeline's runs

A pipeline that declares a name, `POST /replay/<plane>/run/<name>`, has its
conversations recorded as `<name>`, `<name>~2`, … ([Recording through the
relay](#recording-through-the-relay)), and is read under that name as one unit.
`runs --session <name>` lists the runs of that name alone, or, when no run
bears it, of every declared name it begins; `--select` narrows a listing by a
`compare` side, `@thinking.type=disabled` included, and `--limit` caps how many
tasks are listed. `runs --summary` prints one line per declared name instead of
every run: its conversations and tasks, its calls and how many were served from
recordings, its tokens and those of the served answers, its models, and its
first and last start, then where its served answers came from, counted by the
declared name of the run each was recorded in, the model and the request
parameters. In `compare`, `session=<name>` selects every conversation of a
declared name, and `session=<name>~2` still names one.

`diff <A> <B>` sets two executions against each other, each a declared name or
a prefix. A task both sides asked either ends the same on both, and is counted,
or does not, and is listed with its key, both run keys and the step where the
two first part, for `diverge` and `show` to read on. Follow-ups are part of a
run's path, so a conversation that differs only in its second turn differs. A
task one side ran several times is listed apart with its runs' keys unless every
run on both sides ends the same, since picking one would hide the others. Tasks
only one side asked are counted, and listed with `--unmatched`.

`diverge` cuts each block to 80 characters; `--chars <n>` sets another width,
and `--full` prints each block whole. `show <run>` prints one run whole — its
environment by tool names and system prompt size, then every message with its
text, tool calls and tool results in full — and `--step <n>` only message `n`,
counted as `diverge` counts them. `--no-text` on `runs`, `diverge` and `diff`
leaves out every character of every message: a task is shown by its key and
size, a message by its role, block kinds, sizes and node key, and a tool call by
the tool's name, so a listing of a plane recorded from production prompts can
go into a log or an issue. The MCP verbs take the same options, and `runs`
through MCP lists at most 50 tasks unless `limit` says otherwise.

## Forgetting runs

`replay forget <run>…` removes runs, named as `runs` lists them or by key: each
run's own steps and its `Run` node go, and so does every message on its path
that no other run reaches. The task, the environment and every message another
run passes through are kept, so forgetting a run never changes what the runs
left behind say. Like `import` and `check`, it reports what it would remove —
steps, nodes, and the shared nodes it keeps — until `--apply`; the MCP `forget`
verb takes `apply` the same way.

## Recording through the relay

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
branch. `strict` refuses a call it has no answer for, naming what was
recorded where the conversation left the tree, which is how a test shows that a
change to an agent did not take a new path. Both keep to the model the call
names: each answer records the model its request named, so a call naming
model B is served only answers recorded for calls that named B, the most
frequent of those, and a state only other models answered is a miss there,
asked live by `replay` and refused by `strict`. A plane can therefore hold a
baseline from one model and runs of another on the same prompts without either
being served the other's answers. A call that names no model is served from
every recording, and so is an answer recorded before drsg 3.1, which kept only
the model the response reported: a plane recorded earlier still mixes models
until it is recorded again. `pin:<run>` serves only the
answers of one run, named or keyed as `runs` lists it, and `pin-prefix:<name>`
those of every run whose name starts with `<name>`: an agent that holds many
conversations at once, a pipeline working on the parts of a document say, is
recorded under one declared name as `<name>`, `<name>~2`, … in whatever order
they started, and `pin-prefix:<name>` replays all of them. Where several of
those runs answered the same state, it serves as `replay` does, the answer most
gave and its latest recording. A prefix is plain text, so `opus` also covers
`opus-b`: name the runs of different recordings so that no name starts with
another. A pin serves its runs whatever model the call names, and refuses what
it has no answer for, as `strict` does, so a pinned replay never asks the model
or runs a tool. A replayed answer carries `x-drsg-replayed-from`, the run it
was served from, and `x-drsg-model`, the model that answered as its response
reported it; `x-drsg-run` names the run the call itself is recorded as.

A recording is matched on the request's parameters too. Each answer keeps the
fields of its request body other than the conversation — `thinking`,
`reasoning_effort`, `temperature`, `max_tokens` and the rest, but not `stream`,
`metadata` or `user` — and `replay` and `strict` serve an answer only to a call
that sets each parameter `[replay] match` lists as the recording did, or leaves
it unset alike. By default that is the thinking switch and the effort
(`thinking`, `reasoning_effort`, `reasoning.effort`, `output_config.effort`,
`generationConfig.thinkingConfig`), since each changes an answer as much as the
model does: a call with thinking off is never served an answer recorded with it
on, and a state where only answers under other values stand is a miss, its
refusal naming the values that were recorded. `match = ["temperature", …]`
names others, a `.` stepping into an object; a parameter not listed never
splits the answers, and a pin crosses parameters as it crosses models. An
answer recorded before drsg 3.2 kept none and is served under any values;
`replay stamp <run>… --param thinking.type=disabled --apply` gives the answers
of the runs it names the values they were asked with, so a plane recorded
earlier can be put right without recording it again, and `prefix:<name>` names
every run of one declared name. A replayed answer carries `x-drsg-params`, the
matched values it was recorded under, as JSON, and in `compare`
`@thinking.type=disabled` selects the runs whose every answer was asked with
that value.

A replayed call is recorded too, so that `diverge` shows where a replayed agent
left the recording, but as a copy: its answer, and its run, are marked
`served: replay`. A copy is never served and never counted at a state, under
any policy or pin, so replaying a recording does not strengthen the answer it
served, and a state that only copies reached is a miss. `compare`, `check` and
`judge` leave replayed runs out, since what they were served was never in
question, and say how many they left out; in `compare`, `served=replay`
selects them, to set what a replay was served against the recording. A run is
a replay once any of its answers was served from the recording. A run recorded
before drsg 3.1 carries no mark of its own and is read from its answers'.

A run counts its replayed answers apart. `replay runs` and the Runs view give
each run's calls and how many of them were served from recordings, and its
tokens and how many of them those replayed answers report: they are what the
recording spent, not this run, so the rest is what the run cost. Each replayed
answer keeps `replayed_from`, the run it was served from. A replayed answer's
body reports the recorded usage, which an agent that adds up `usage` over its
calls counts as its own; an agent built on an SDK does not see the
`x-drsg-served` header that tells them apart, so `[replay] replayed_usage =
"zero"` serves every count in a replayed answer's usage as zero, streamed or
whole. The recording keeps the counts either way. A run recorded before drsg
3.2 says only that some of its calls were replayed.

A state is exact: another system prompt or tool list is another input,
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
loopback `Host`, no browser `Origin`, no header a proxy adds (`Forwarded`,
`X-Forwarded-*`, `X-Real-IP`, `Via`) — and no token opens them from elsewhere:
a query-string credential in a base URL is mangled by most official SDKs, and
an agent that sent a header only a test needs would no longer be the agent in
production. `[replay.upstream]` moves a provider, to a local OpenAI-compatible
server for instance.

A provider has 600 s to answer one call. A reasoning model at its deepest
effort, or a stand-in that answers from a queue worked by people, can take
longer: `[replay] upstream_timeout_secs` raises the limit for every provider,
and `anthropic_timeout_secs`, `openai_timeout_secs` or `gemini_timeout_secs`
under `[replay.upstream]` for one. A call that runs out of time is answered
**504**, naming the limit and the setting that sets it.

A threaded call names an earlier answer and carries only what is new since:
OpenAI Responses by `previous_response_id`, Anthropic's thread form by a
`thread` of type `continue`. The relay keeps the calls it has answered, so it
records and looks up such a call as the whole conversation it stands for. A
replayed answer is given an id the relay issues, because no provider ever saw
it; a continue of that id resolves here, and if it misses and goes to the
model it is sent as the whole conversation, without the id. A continue of an
answer this server never saw — one from before a restart, say — is refused by
`strict`, `pin:` and `pin-prefix:`, and relayed unrecorded by `record` and
`replay`.

## Agents that report their own calls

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

## Tool calls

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
`drsg serve` under the policy of the model answer that asked for it: the latest
answer through `/replay` with that call still open, and otherwise the latest
answer of all. Under `record` the server answers, and its result is kept as a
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

## Several agents on one plane

A task that several agents share — an orchestrator and its workers, two
reviewers given one diff — is recorded through one base URL into one plane,
under one declared name, and replayed as a group with `pin-prefix:<name>`.
Nothing in the agents' configuration tells them apart: the relay works it out
from the traffic.

- **Model calls.** A call continues the run whose last answer its conversation
  extends, and two agents that say the same thing extend the same answer. A
  provider names each tool call an answer makes, and the agent sends that id
  back with the result, so a call carrying an id continues the run whose answer
  issued it.
- **Replaying the group.** Under `pin-prefix:` each recorded run is served to
  one live conversation. A conversation's first call is served a run no other
  conversation holds — the answer most runs gave, from its earliest run — so
  two agents asking the same thing are served two recordings, not one twice;
  its later calls keep to that run.
- **Tool calls.** A `tools/call` names neither its agent nor its conversation.
  It goes to the latest answer with that tool and those arguments open, and
  each `drsg replay mcp` session keeps to the run its first call went to; the
  HTTP MCP route goes by the `mcp-session-id` the server issued. An agent that
  starts its own server is therefore told apart from the others after its
  first call.
- **Identical calls at the same moment.** When agents in different
  conversations ask for the same tool with the same arguments at once, nothing
  tells the first calls apart. Recording may keep a result under the other
  agent's answer; that agent's next model call sends back the result it got,
  and the relay moves it to the agent's own run. On replay the relay holds back
  an answer that opens the same call as one it served another run while this
  call waited, until that call is made or 3 s pass, so the first call is the
  first agent's. If an agent is still served another's result, a strict or
  pinned replay's refusal says so.

Answers that carry no call ids, as Gemini's may not, leave the relay only the
tool calls to go by, and an id that answers of two runs both issued, as a
server numbering its calls `call_0`, `call_1`, … does, is not used to tell them
apart; nor is a call that sends back ids from the answers of two runs held to
either. The hold applies only on a plane whose tools reach the relay through
`drsg replay mcp` or the HTTP MCP route.

## Runs and commits

When an agent's code is kept in git, a run is a measurement of that code as it
stood, so each run is placed in the repository's history. At its first call it
is stamped from the repository the code plane beside it was digested from, or
the one `serve watch --dir` (or `[server].source_root`) names; a runs plane with
neither is not stamped. `base` is the commit the working tree sat on, `tree`
the git tree the working tree would commit as, and `rev` the commit whose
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

## Judges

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

Judges are optional. Some outcomes are too involved for a rubric a model can
apply reliably, and those are better left to the people who read the runs. With
no `[[replay.judge]]`, or only one left empty, no run is put to a model:
`replay judge` says so, and `compare` tests the checks alone. A judge's verdicts
stay on the plane after it leaves `drsg.toml`; `replay judge --apply` retires
the verdicts of every judge the config no longer names, so `compare` stops
testing them, and without `--apply` it lists which it would retire.

## In the web UI

The web UI's [Runs](./web-ui.md#runs) view draws a task's runs as this chapter
describes them: one tree, each shared turn once, a fork where runs first differ.
