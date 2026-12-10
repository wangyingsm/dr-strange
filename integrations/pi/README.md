# drsg-replay for pi

A [pi](https://github.com/earendil-works/pi) extension that records each model
call into a dr-strange runs plane, for `drsg replay`.

pi's session files are a record of the conversation, not of the requests:
`drsg replay import --from pi` rebuilds each context the way pi builds it, but
without the tool definitions, and with answers that cannot be served. This
extension pushes what was sent instead — the request body and the provider's
stream events — to `drsg serve`, which assembles the answer as its proxy does.
Runs recorded this way can be replayed.

## Use

```sh
drsg serve                                   # serves /replay/ beside the plane
export DRSG_REPLAY_URL=http://127.0.0.1:7700/replay/<plane>
pi -e integrations/pi/drsg-replay.ts
```

Or copy `drsg-replay.ts` into `~/.pi/agent/extensions/` (every project) or a
project's `.pi/extensions/`. With `DRSG_REPLAY_URL` unset it does nothing.

Calls are recorded under the source `pi`; name the run with
`POST /replay/<plane>/run/<name>` before starting, as for the proxy.

## What is recorded

- The body from `before_provider_request`, as the last extension before this
  one left it: load it after any extension that rewrites the payload.
- The parsed events from `provider_stream_event`. Each retry resets the call,
  so only the attempt that answered is kept.
- Nothing for a turn that failed or was aborted.

The APIs replay reads are Anthropic Messages, OpenAI Chat Completions, OpenAI
Responses (Codex included) and Gemini; a call in another API is refused, and
the refusal is printed to pi's console.
