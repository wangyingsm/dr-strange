// Record and replay an agent's model and tool calls through `drsg serve`.
//
// For an agent's own tests. Point the agent's provider client at
// `replay.baseUrl(policy, api)`, name each test's run with `replay.run`, and
// wrap each tool function with `replay.tool`:
//
//   const replay = new Replay({ plane: "myagent" });
//   const client = new OpenAI({ baseURL: replay.baseUrl("replay", "openai") + "/v1" });
//   const read = replay.tool("fs", "read", readFile);
//   await replay.run("reads-a-file", () => agent(client, [read]).run("read a"));
//
// Under `record` each tool runs and its result is kept under the model answer
// that asked for it. Under `replay` a kept result is returned without running
// the tool, else the tool runs and is recorded; under `strict` a call with no
// kept result throws `ToolRefused`. The policy is the one the agent's last
// model call went through. These routes answer this machine only and carry no
// token.

import { DEFAULT_BASE_URL, type FetchLike } from "./client";

/** A strict or pinned replay had no recorded result for a tool call. */
export class ToolRefused extends Error {
  constructor(message: string) {
    super(message);
    this.name = "ToolRefused";
  }
}

/** Options for {@link Replay}. */
export interface ReplayOptions {
  /** The plane whose runs the calls belong to. */
  plane: string;
  /** The running drsg; defaults to `http://127.0.0.1:7700`. */
  baseUrl?: string;
  /** The `fetch` to call it with; defaults to the platform's. */
  fetch?: FetchLike;
  /** How long one call to it may take; defaults to 30 s. */
  timeoutMs?: number;
}

/** A tool function: the call's arguments in, a JSON result out. */
export type ToolFn<A extends Record<string, unknown>, R> = (args: A) => R | Promise<R>;

/** The replay routes of one `drsg serve`, for the runs of one plane. */
export class Replay {
  readonly plane: string;
  readonly server: string;
  private readonly fetchImpl: FetchLike;
  private readonly timeoutMs: number;

  constructor(opts: ReplayOptions) {
    this.plane = opts.plane;
    this.server = (opts.baseUrl ?? DEFAULT_BASE_URL).replace(/\/+$/, "");
    this.fetchImpl = opts.fetch ?? (fetch as unknown as FetchLike);
    this.timeoutMs = opts.timeoutMs ?? 30_000;
  }

  /**
   * The URL to give a provider client: `policy` is `record`, `replay`,
   * `strict`, `pin:<run>` or `pin-prefix:<name>`; `api` is `openai`, `responses`, `anthropic` or
   * `gemini`. Append the provider's own path prefix (`/v1`) where its client
   * expects one in the base URL.
   */
  baseUrl(policy: string, api: string): string {
    return `${this.root()}/${encodeURIComponent(policy).replace(/%3A/g, ":")}/${encodeURIComponent(api)}`;
  }

  /** Names the runs `body`'s model calls start, then goes back to telling them apart by conversation. */
  async run<T>(name: string, body: () => T | Promise<T>): Promise<T> {
    await this.post(`${this.root()}/run/${encodeURIComponent(name)}`, {});
    try {
      return await body();
    } finally {
      await this.post(`${this.root()}/run`, {});
    }
  }

  /**
   * `fn`, recorded or replayed as the tool `name` of `server`. A result read
   * back from a conversation rather than recorded is the text the model was
   * shown.
   */
  tool<A extends Record<string, unknown>, R>(
    server: string,
    name: string,
    fn: ToolFn<A, R>,
  ): (args: A) => Promise<R | string> {
    return async (args: A) => {
      const decided = await this.toolOp(server, { op: "call", tool: name, arguments: args });
      if (decided.action === "serve") {
        return decided.derived ? text(decided.recorded) : (decided.recorded as R);
      }
      if (decided.action === "refuse") {
        throw new ToolRefused(String(decided.why ?? "refused"));
      }
      const result = await fn(args);
      if (decided.ticket) {
        await this.toolOp(server, {
          op: "result",
          ticket: decided.ticket,
          tool: name,
          arguments: args,
          result,
        });
      }
      return result;
    };
  }

  private root(): string {
    return `${this.server}/replay/${encodeURIComponent(this.plane)}`;
  }

  private toolOp(server: string, op: Record<string, unknown>): Promise<Decided> {
    return this.post(`${this.root()}/tool/${encodeURIComponent(server)}`, op) as Promise<Decided>;
  }

  private async post(url: string, body: unknown): Promise<unknown> {
    const resp = await this.fetchImpl(url, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(this.timeoutMs),
    });
    const answer = await resp.json().catch(() => null);
    if (!resp.ok) throw new Error(`${url} answered HTTP ${resp.status}: ${JSON.stringify(answer)}`);
    return answer;
  }
}

/** What the tool route decided for a call. */
interface Decided {
  action?: string;
  recorded?: unknown;
  derived?: boolean;
  why?: string;
  ticket?: unknown;
}

/** The text of an MCP result's text parts. */
function text(result: unknown): string {
  const content = (result as { content?: { type?: string; text?: string }[] } | null)?.content ?? [];
  return content
    .filter((p) => p.type === "text")
    .map((p) => p.text ?? "")
    .join("\n");
}
