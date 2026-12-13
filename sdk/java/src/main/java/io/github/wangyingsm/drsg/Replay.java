// Record and replay an agent's model and tool calls through `drsg serve`, for
// an agent's own tests.
package io.github.wangyingsm.drsg;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import com.fasterxml.jackson.databind.node.ObjectNode;
import java.io.IOException;
import java.net.URI;
import java.net.URLEncoder;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.Callable;

/**
 * The replay routes of one {@code drsg serve}, for the runs of one plane.
 *
 * <p>Point the agent's provider client at {@link #baseUrl(String, String)},
 * name each test's run with {@link #run(String, Callable)}, and wrap each tool
 * with {@link #tool(String, String, Class, ToolFn)}. Under {@code record} each
 * tool runs and its result is kept under the model answer that asked for it.
 * Under {@code replay} a kept result is returned without running the tool,
 * else the tool runs and is recorded; under {@code strict} a call with no kept
 * result throws {@link ToolRefused}. The policy is the one the agent's last
 * model call went through. These routes answer this machine only and carry no
 * token.
 */
public final class Replay {

    private static final ObjectMapper MAPPER = new ObjectMapper();

    /** A tool function: the call's arguments in, a JSON-serialisable result out. */
    @FunctionalInterface
    public interface ToolFn<A, R> {
        /** Runs the tool. */
        R call(A args) throws Exception;
    }

    private final String plane;
    private final String server;
    private final HttpClient http;
    private final Duration timeout;

    /** Replay for {@code plane} on the drsg at {@link Client#DEFAULT_BASE_URL}. */
    public Replay(String plane) {
        this(plane, Client.DEFAULT_BASE_URL);
    }

    /** Replay for {@code plane} on the drsg at {@code baseUrl}. */
    public Replay(String plane, String baseUrl) {
        this.plane = plane;
        this.server = baseUrl.replaceAll("/+$", "");
        this.timeout = Client.DEFAULT_TIMEOUT;
        this.http = HttpClient.newBuilder().connectTimeout(timeout).build();
    }

    /**
     * The URL to give a provider client: {@code policy} is {@code record},
     * {@code replay}, {@code strict}, {@code pin:<run>} or {@code pin-prefix:<name>}; {@code api} is
     * {@code openai}, {@code responses}, {@code anthropic} or {@code gemini}.
     * Append the provider's own path prefix ({@code /v1}) where its client
     * expects one in the base URL.
     */
    public String baseUrl(String policy, String api) {
        return root() + "/" + segment(policy).replace("%3A", ":") + "/" + segment(api);
    }

    /** Names the runs {@code body}'s model calls start, then goes back to telling them apart by conversation. */
    public <T> T run(String name, Callable<T> body) throws Exception {
        post(root() + "/run/" + segment(name), MAPPER.createObjectNode());
        try {
            return body.call();
        } finally {
            post(root() + "/run", MAPPER.createObjectNode());
        }
    }

    /**
     * {@code fn}, recorded or replayed as the tool {@code name} of
     * {@code server}, its result read back as {@code type}. A result read back
     * from a conversation rather than recorded is the text the model was
     * shown: decoded as {@code type} when it is JSON, else given as a string
     * where {@code type} is {@code String}.
     */
    public <A, R> ToolFn<A, R> tool(String server, String name, Class<R> type, ToolFn<A, R> fn) {
        String url = root() + "/tool/" + segment(server);
        return args -> {
            ObjectNode call = MAPPER.createObjectNode().put("op", "call").put("tool", name);
            call.set("arguments", MAPPER.valueToTree(args));
            JsonNode decided = post(url, call);
            switch (decided.path("action").asText()) {
                case "serve":
                    return served(decided, type);
                case "refuse":
                    throw new ToolRefused(decided.path("why").asText("refused"));
                default:
                    break;
            }
            R result = fn.call(args);
            JsonNode ticket = decided.path("ticket");
            if (!ticket.isMissingNode() && !ticket.isNull()) {
                ObjectNode kept = MAPPER.createObjectNode().put("op", "result").put("tool", name);
                kept.set("ticket", ticket);
                kept.set("arguments", call.get("arguments"));
                kept.set("result", MAPPER.valueToTree(result));
                post(url, kept);
            }
            return result;
        };
    }

    private static <R> R served(JsonNode decided, Class<R> type) throws IOException {
        JsonNode recorded = decided.path("recorded");
        if (!decided.path("derived").asBoolean()) {
            return MAPPER.treeToValue(recorded, type);
        }
        List<String> parts = new ArrayList<>();
        for (JsonNode part : recorded.path("content")) {
            if ("text".equals(part.path("type").asText())) {
                parts.add(part.path("text").asText());
            }
        }
        String text = String.join("\n", parts);
        if (type == String.class) {
            return type.cast(text);
        }
        try {
            return MAPPER.readValue(text, type);
        } catch (IOException e) {
            throw new IOException("a result read back from the conversation is text, not " + type.getSimpleName(), e);
        }
    }

    private String root() {
        return server + "/replay/" + segment(plane);
    }

    private static String segment(String s) {
        return URLEncoder.encode(s, StandardCharsets.UTF_8).replace("+", "%20");
    }

    private JsonNode post(String url, JsonNode body) throws IOException, InterruptedException {
        HttpRequest req = HttpRequest.newBuilder(URI.create(url))
                .timeout(timeout)
                .header("content-type", "application/json")
                .POST(HttpRequest.BodyPublishers.ofString(MAPPER.writeValueAsString(body)))
                .build();
        HttpResponse<String> resp = http.send(req, HttpResponse.BodyHandlers.ofString());
        if (resp.statusCode() / 100 != 2) {
            throw new IOException(url + " answered HTTP " + resp.statusCode() + ": " + resp.body());
        }
        return resp.body().isEmpty() ? MAPPER.nullNode() : MAPPER.readTree(resp.body());
    }
}
