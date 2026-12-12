// End-to-end tests of `Replay`: a real `drsg serve` relaying to a stub
// provider, with a tool recorded and then replayed.
import { afterAll, beforeAll, expect, test } from "bun:test";
import { type ChildProcess, spawn } from "node:child_process";
import { existsSync, mkdtempSync, writeFileSync } from "node:fs";
import { createServer, type Server } from "node:http";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { Replay, ToolRefused } from "../src/index";

const ROOT = resolve(import.meta.dir, "..", "..", "..");

function findBinary(): string | null {
  const env = process.env.DRSG_BIN;
  if (env) return existsSync(env) ? env : null;
  for (const profile of ["debug", "release"]) {
    const cand = join(ROOT, "target", profile, "drsg");
    if (existsSync(cand)) return cand;
  }
  return null;
}

const ASKS_TO_READ = {
  id: "chatcmpl-t",
  model: "m",
  choices: [
    {
      finish_reason: "tool_calls",
      message: {
        role: "assistant",
        content: null,
        tool_calls: [{ id: "call_1", type: "function", function: { name: "read", arguments: '{"path": "a"}' } }],
      },
    },
  ],
};

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const binary = findBinary();
let proc: ChildProcess | undefined;
let provider: Server | undefined;
let server = "";

function listen(srv: Server): Promise<number> {
  return new Promise((res) => srv.listen(0, "127.0.0.1", () => res((srv.address() as { port: number }).port)));
}

beforeAll(async () => {
  if (!binary) return;
  provider = createServer((req, res) => {
    req.resume();
    req.on("end", () => {
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify(ASKS_TO_READ));
    });
  });
  const upstream = await listen(provider);
  const probe = createServer();
  const port = await listen(probe);
  await new Promise((r) => probe.close(r));
  const tmp = mkdtempSync(join(tmpdir(), "drsg-ts-replay-"));
  const config = join(tmp, "drsg.toml");
  writeFileSync(config, `[replay.upstream]\nopenai = "http://127.0.0.1:${upstream}"\n`);
  proc = spawn(binary, ["--config", config, "--db", join(tmp, "replay.drsg"), "serve", "--addr", `127.0.0.1:${port}`], {
    env: { ...process.env, DRSG_TOKEN: "" },
    stdio: "ignore",
  });
  server = `http://127.0.0.1:${port}`;
  for (let i = 0; i < 100; i++) {
    try {
      await fetch(`${server}/health`);
      return;
    } catch {
      await sleep(50);
    }
  }
});

afterAll(() => {
  proc?.kill();
  provider?.close();
});

const t = binary ? test : test.skip;

async function ask(base: string, messages: unknown[] = [{ role: "user", content: "read a" }]): Promise<void> {
  const resp = await fetch(`${base}/v1/chat/completions`, {
    method: "POST",
    headers: { "content-type": "application/json", authorization: "Bearer sk-test" },
    body: JSON.stringify({ model: "m", messages }),
  });
  await resp.text();
}

t("a tool is recorded then replayed without running", async () => {
  const replay = new Replay({ plane: "sdk-ts", baseUrl: server });
  const ran: string[] = [];
  const read = replay.tool("fs", "read", ({ path }: { path: string }) => {
    ran.push(path);
    return { path, text: "A!" };
  });

  await replay.run("reads-a", async () => {
    await ask(replay.baseUrl("record", "openai"));
    expect(await read({ path: "a" })).toEqual({ path: "a", text: "A!" });
  });
  expect(ran).toEqual(["a"]);

  await ask(replay.baseUrl("replay", "openai"));
  expect(await read({ path: "a" })).toEqual({ path: "a", text: "A!" });
  expect(ran).toEqual(["a"]);

  await ask(replay.baseUrl("strict", "openai"));
  await expect(read({ path: "b" })).rejects.toBeInstanceOf(ToolRefused);

  await ask(replay.baseUrl("replay", "openai"));
  expect(await read({ path: "b" })).toEqual({ path: "b", text: "A!" });
  expect(ran).toEqual(["a", "b"]);
});

t("a result no wrapper saw is the text the model was shown", async () => {
  const replay = new Replay({ plane: "sdk-ts-derived", baseUrl: server });
  const record = replay.baseUrl("record", "openai");
  await ask(record);
  await ask(record, [
    { role: "user", content: "read a" },
    ASKS_TO_READ.choices[0]!.message,
    { role: "tool", tool_call_id: "call_1", content: "A, as shown" },
  ]);
  await ask(replay.baseUrl("replay", "openai"));
  const read = replay.tool("fs", "read", () => {
    throw new Error("ran");
  });
  expect(await read({ path: "a" })).toBe("A, as shown");
});

test("baseUrl names plane, policy and api", () => {
  const replay = new Replay({ plane: "my agent", baseUrl: "http://127.0.0.1:7700/" });
  expect(replay.baseUrl("pin:run 1", "anthropic")).toBe("http://127.0.0.1:7700/replay/my%20agent/pin:run%201/anthropic");
});
