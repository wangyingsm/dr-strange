import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

/**
 * Records pi's model calls into a dr-strange runs plane.
 *
 * Each call is pushed as its assistant message ends: the request body pi sent,
 * as `before_provider_request` saw it, and the provider's stream events, as
 * `provider_stream_event` saw them. `drsg serve` assembles the answer from
 * those events, so a replay serves it as the proxy would. A turn that failed
 * or was aborted is not pushed.
 *
 * Set `DRSG_REPLAY_URL` to `http://127.0.0.1:<port>/replay/<plane>`; unset,
 * the extension does nothing. Load it after any extension that rewrites the
 * payload, so the body recorded is the one sent.
 */

/** The call in flight: the last attempt's body and its stream events. */
interface Call {
	api: string;
	request: unknown;
	events: unknown[];
}

export default function (pi: ExtensionAPI) {
	const base = process.env.DRSG_REPLAY_URL?.replace(/\/+$/, "");
	if (!base) return;
	let call: Call | undefined;

	pi.on("before_provider_request", (event, ctx) => {
		call = { api: ctx.model?.api ?? "", request: event.payload, events: [] };
	});

	pi.on("provider_stream_event", (event) => {
		if (!call) return;
		call.api = event.api;
		call.events.push(event.data);
	});

	pi.on("message_end", async (event) => {
		const message = event.message as { role?: string; stopReason?: string };
		if (message.role !== "assistant" || !call) return;
		const done = call;
		call = undefined;
		if (message.stopReason === "error" || message.stopReason === "aborted") return;
		try {
			const response = await fetch(`${base}/pi/v1/calls`, {
				method: "POST",
				headers: { "content-type": "application/json" },
				body: JSON.stringify({ ...done, at: Date.now() }),
			});
			if (!response.ok) console.error(`drsg-replay: ${response.status} ${await response.text()}`);
		} catch (error) {
			console.error(`drsg-replay: ${error}`);
		}
	});
}
