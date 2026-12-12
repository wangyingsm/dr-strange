package drsg

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"strconv"
	"strings"
	"testing"
	"time"
)

var asksToRead = map[string]any{
	"id": "chatcmpl-t", "model": "m",
	"choices": []any{map[string]any{
		"finish_reason": "tool_calls",
		"message": map[string]any{
			"role": "assistant", "content": nil,
			"tool_calls": []any{map[string]any{
				"id": "call_1", "type": "function",
				"function": map[string]any{"name": "read", "arguments": `{"path": "a"}`},
			}},
		},
	}},
}

// replayServer starts `drsg serve` relaying OpenAI calls to a stub provider
// that always asks to read `a`, and returns its base URL.
func replayServer(t *testing.T) string {
	t.Helper()
	bin := findBinary()
	if bin == "" {
		t.Skip("drsg binary not found; run `cargo build -p drsg`")
	}
	provider := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = io.Copy(io.Discard, r.Body)
		w.Header().Set("content-type", "application/json")
		_ = json.NewEncoder(w).Encode(asksToRead)
	}))
	t.Cleanup(provider.Close)
	dir := t.TempDir()
	config := filepath.Join(dir, "drsg.toml")
	if err := os.WriteFile(config, []byte("[replay.upstream]\nopenai = \""+provider.URL+"\"\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	addr := "127.0.0.1:" + strconv.Itoa(freePort(t))
	cmd := exec.Command(bin, "--config", config, "--db", filepath.Join(dir, "replay.drsg"), "serve", "--addr", addr)
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		_ = cmd.Process.Kill()
		_, _ = cmd.Process.Wait()
	})
	deadline := time.Now().Add(10 * time.Second)
	for time.Now().Before(deadline) {
		if c, err := net.DialTimeout("tcp", addr, 100*time.Millisecond); err == nil {
			_ = c.Close()
			return "http://" + addr
		}
		time.Sleep(50 * time.Millisecond)
	}
	t.Fatal("server never started listening")
	return ""
}

func ask(t *testing.T, base string, messages ...any) {
	t.Helper()
	if len(messages) == 0 {
		messages = []any{map[string]any{"role": "user", "content": "read a"}}
	}
	body, _ := json.Marshal(map[string]any{"model": "m", "messages": messages})
	resp, err := http.Post(base+"/v1/chat/completions", "application/json", strings.NewReader(string(body)))
	if err != nil {
		t.Fatal(err)
	}
	_, _ = io.Copy(io.Discard, resp.Body)
	resp.Body.Close()
}

type readArgs struct {
	Path string `json:"path"`
}

type file struct {
	Path string `json:"path"`
	Text string `json:"text"`
}

func TestReplayRecordsThenReplaysATool(t *testing.T) {
	server := replayServer(t)
	ctx := context.Background()
	replay := NewReplay("sdk-go")
	replay.BaseURL = server
	var ran []string
	read := Tool(replay, "fs", "read", func(_ context.Context, a readArgs) (file, error) {
		ran = append(ran, a.Path)
		return file{a.Path, "A!"}, nil
	})

	err := replay.Run(ctx, "reads-a", func() error {
		ask(t, replay.ProviderURL("record", "openai"))
		got, err := read(ctx, readArgs{"a"})
		if err != nil || got != (file{"a", "A!"}) {
			t.Fatalf("recorded: %v %v", got, err)
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}

	ask(t, replay.ProviderURL("replay", "openai"))
	if got, err := read(ctx, readArgs{"a"}); err != nil || got != (file{"a", "A!"}) {
		t.Fatalf("replayed: %v %v", got, err)
	}
	if !reflect.DeepEqual(ran, []string{"a"}) {
		t.Fatalf("a replay ran the tool: %v", ran)
	}

	ask(t, replay.ProviderURL("strict", "openai"))
	var refused *ToolRefused
	if _, err := read(ctx, readArgs{"b"}); !errors.As(err, &refused) {
		t.Fatalf("want ToolRefused, got %v", err)
	}

	ask(t, replay.ProviderURL("replay", "openai"))
	if got, _ := read(ctx, readArgs{"b"}); got != (file{"b", "A!"}) || len(ran) != 2 {
		t.Fatalf("a replay runs what it never recorded: %v %v", got, ran)
	}
}

func TestReplayReadsAnUnwrappedResultFromTheConversation(t *testing.T) {
	server := replayServer(t)
	ctx := context.Background()
	replay := NewReplay("sdk-go-derived")
	replay.BaseURL = server
	record := replay.ProviderURL("record", "openai")
	ask(t, record)
	msg := asksToRead["choices"].([]any)[0].(map[string]any)["message"]
	ask(t, record,
		map[string]any{"role": "user", "content": "read a"}, msg,
		map[string]any{"role": "tool", "tool_call_id": "call_1", "content": "A, as shown"})
	ask(t, replay.ProviderURL("replay", "openai"))
	read := Tool(replay, "fs", "read", func(context.Context, readArgs) (string, error) {
		t.Fatal("ran")
		return "", nil
	})
	if got, err := read(ctx, readArgs{"a"}); err != nil || got != "A, as shown" {
		t.Fatalf("derived: %q %v", got, err)
	}
	asFile := Tool(replay, "fs", "read", func(context.Context, readArgs) (file, error) { return file{}, nil })
	if _, err := asFile(ctx, readArgs{"a"}); err == nil || !strings.Contains(err.Error(), "is text") {
		t.Fatalf("want a text error, got %v", err)
	}
}

func TestReplayProviderURL(t *testing.T) {
	replay := NewReplay("my agent")
	replay.BaseURL = "http://127.0.0.1:7700/"
	want := "http://127.0.0.1:7700/replay/my%20agent/pin:run%201/anthropic"
	if got := replay.ProviderURL("pin:run 1", "anthropic"); got != want {
		t.Fatalf("got %s", got)
	}
}
