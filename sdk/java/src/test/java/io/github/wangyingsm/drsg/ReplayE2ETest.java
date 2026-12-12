// End-to-end tests of Replay: a real `drsg serve` relaying to a stub
// provider, with a tool recorded and then replayed.
package io.github.wangyingsm.drsg;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;
import static org.junit.jupiter.api.Assumptions.assumeTrue;

import com.fasterxml.jackson.databind.ObjectMapper;
import com.sun.net.httpserver.HttpServer;
import java.io.File;
import java.io.IOException;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;

class ReplayE2ETest {

    private static final ObjectMapper MAPPER = new ObjectMapper();
    private static final Map<String, Object> ASKS_TO_READ = Map.of(
            "id", "chatcmpl-t", "model", "m",
            "choices", List.of(Map.of(
                    "finish_reason", "tool_calls",
                    "message", message())));

    private static Map<String, Object> message() {
        Map<String, Object> m = new java.util.HashMap<>();
        m.put("role", "assistant");
        m.put("content", null);
        m.put("tool_calls", List.of(Map.of(
                "id", "call_1", "type", "function",
                "function", Map.of("name", "read", "arguments", "{\"path\": \"a\"}"))));
        return m;
    }

    private static HttpServer provider;
    private static Process server;
    private static String baseUrl;

    /** The tool's arguments. */
    public record ReadArgs(String path) {}

    /** The tool's result. */
    public record FileText(String path, String text) {}

    @BeforeAll
    static void start() throws Exception {
        String bin = findBinary();
        if (bin == null) {
            return;
        }
        provider = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        byte[] answer = MAPPER.writeValueAsBytes(ASKS_TO_READ);
        provider.createContext("/", ex -> {
            ex.getRequestBody().readAllBytes();
            ex.getResponseHeaders().add("content-type", "application/json");
            ex.sendResponseHeaders(200, answer.length);
            ex.getResponseBody().write(answer);
            ex.close();
        });
        provider.start();
        Path dir = Files.createTempDirectory("drsg-java-replay-");
        Path config = dir.resolve("drsg.toml");
        Files.writeString(config, "[replay.upstream]\nopenai = \"http://127.0.0.1:"
                + provider.getAddress().getPort() + "\"\n");
        int port;
        try (ServerSocket s = new ServerSocket(0)) {
            port = s.getLocalPort();
        }
        ProcessBuilder pb = new ProcessBuilder(bin, "--config", config.toString(),
                "--db", dir.resolve("replay.drsg").toString(), "serve", "--addr", "127.0.0.1:" + port);
        pb.environment().remove("DRSG_TOKEN");
        pb.redirectOutput(ProcessBuilder.Redirect.DISCARD);
        pb.redirectError(ProcessBuilder.Redirect.DISCARD);
        server = pb.start();
        long deadline = System.currentTimeMillis() + 10_000;
        while (System.currentTimeMillis() < deadline) {
            try (Socket probe = new Socket()) {
                probe.connect(new InetSocketAddress("127.0.0.1", port), 100);
                baseUrl = "http://127.0.0.1:" + port;
                return;
            } catch (IOException retry) {
                Thread.sleep(50);
            }
        }
        throw new IllegalStateException("server never started listening");
    }

    @AfterAll
    static void stop() {
        if (server != null) {
            server.destroy();
        }
        if (provider != null) {
            provider.stop(0);
        }
    }

    private static String findBinary() {
        String env = System.getenv("DRSG_BIN");
        if (env != null && !env.isEmpty()) {
            return new File(env).exists() ? env : null;
        }
        Path root = Path.of(System.getProperty("user.dir")).resolve("../../").normalize();
        for (String profile : List.of("debug", "release")) {
            File cand = root.resolve("target/" + profile + "/drsg").toFile();
            if (cand.exists()) {
                return cand.getPath();
            }
        }
        return null;
    }

    private static void ask(String base, List<?> messages) throws Exception {
        String body = MAPPER.writeValueAsString(Map.of("model", "m", "messages", messages));
        HttpRequest req = HttpRequest.newBuilder(URI.create(base + "/v1/chat/completions"))
                .header("content-type", "application/json")
                .POST(HttpRequest.BodyPublishers.ofString(body, StandardCharsets.UTF_8))
                .build();
        HttpClient.newHttpClient().send(req, HttpResponse.BodyHandlers.discarding());
    }

    private static void ask(String base) throws Exception {
        ask(base, List.of(Map.of("role", "user", "content", "read a")));
    }

    @Test
    void aToolIsRecordedThenReplayedWithoutRunning() throws Exception {
        assumeTrue(baseUrl != null, "drsg binary not found");
        Replay replay = new Replay("sdk-java", baseUrl);
        List<String> ran = new ArrayList<>();
        Replay.ToolFn<ReadArgs, FileText> read = replay.tool("fs", "read", FileText.class, a -> {
            ran.add(a.path());
            return new FileText(a.path(), "A!");
        });

        replay.run("reads-a", () -> {
            ask(replay.baseUrl("record", "openai"));
            assertEquals(new FileText("a", "A!"), read.call(new ReadArgs("a")));
            return null;
        });
        assertEquals(List.of("a"), ran);

        ask(replay.baseUrl("replay", "openai"));
        assertEquals(new FileText("a", "A!"), read.call(new ReadArgs("a")));
        assertEquals(List.of("a"), ran, "a replay did not run the tool");

        ask(replay.baseUrl("strict", "openai"));
        assertThrows(ToolRefused.class, () -> read.call(new ReadArgs("b")));

        ask(replay.baseUrl("replay", "openai"));
        assertEquals(new FileText("b", "A!"), read.call(new ReadArgs("b")));
        assertEquals(List.of("a", "b"), ran);
    }

    @Test
    void aResultNoWrapperSawIsTheTextTheModelWasShown() throws Exception {
        assumeTrue(baseUrl != null, "drsg binary not found");
        Replay replay = new Replay("sdk-java-derived", baseUrl);
        String record = replay.baseUrl("record", "openai");
        ask(record);
        ask(record, List.of(
                Map.of("role", "user", "content", "read a"),
                message(),
                Map.of("role", "tool", "tool_call_id", "call_1", "content", "A, as shown")));
        ask(replay.baseUrl("replay", "openai"));
        Replay.ToolFn<ReadArgs, String> read = replay.tool("fs", "read", String.class, a -> {
            throw new AssertionError("ran");
        });
        assertEquals("A, as shown", read.call(new ReadArgs("a")));
        Replay.ToolFn<ReadArgs, FileText> asFile = replay.tool("fs", "read", FileText.class, a -> null);
        IOException e = assertThrows(IOException.class, () -> asFile.call(new ReadArgs("a")));
        assertTrue(e.getMessage().contains("is text"));
    }

    @Test
    void baseUrlNamesPlanePolicyAndApi() {
        Replay replay = new Replay("my agent", "http://127.0.0.1:7700/");
        assertEquals("http://127.0.0.1:7700/replay/my%20agent/pin:run%201/anthropic",
                replay.baseUrl("pin:run 1", "anthropic"));
    }
}
