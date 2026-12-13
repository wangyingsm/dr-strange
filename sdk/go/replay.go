package drsg

// Record and replay an agent's model and tool calls through `drsg serve`, for
// an agent's own tests. Point the agent's provider client at
// Replay.ProviderURL, name each test's run with Replay.Run, and wrap each tool
// function with Tool:
//
//	replay := drsg.NewReplay("myagent")
//	client := openai.NewClient(option.WithBaseURL(replay.ProviderURL("replay", "openai") + "/v1"))
//	read := drsg.Tool(replay, "fs", "read", readFile)
//	err := replay.Run(ctx, "reads-a-file", func() error { return agent(client, read).Run(ctx, "read a") })
//
// Under `record` each tool runs and its result is kept under the model answer
// that asked for it. Under `replay` a kept result is returned without running
// the tool, else the tool runs and is recorded; under `strict` a call with no
// kept result fails with a *ToolRefused. The policy is the one the agent's
// last model call went through. These routes answer this machine only and
// carry no token.

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strings"
	"time"
)

// ToolRefused is a strict or pinned replay's answer to a tool call it has no
// recorded result for.
type ToolRefused struct {
	// Why is the server's reason.
	Why string
}

func (e *ToolRefused) Error() string { return "tool call refused: " + e.Why }

// Replay is the replay routes of one `drsg serve`, for the runs of one plane.
type Replay struct {
	// Plane is the plane whose runs the calls belong to.
	Plane string
	// BaseURL is the running drsg; it must be on this machine.
	BaseURL string
	// HTTP is the client the routes are called with.
	HTTP *http.Client
}

// NewReplay returns a Replay for plane on the drsg at DefaultBaseURL.
func NewReplay(plane string) *Replay {
	return &Replay{Plane: plane, BaseURL: DefaultBaseURL, HTTP: &http.Client{Timeout: 30 * time.Second}}
}

// ProviderURL is the URL to give a provider client: policy is `record`,
// `replay`, `strict`, `pin:<run>` or `pin-prefix:<name>`; api is `openai`, `responses`,
// `anthropic` or `gemini`. Append the provider's own path prefix (`/v1`) where
// its client expects one in the base URL.
func (r *Replay) ProviderURL(policy, api string) string {
	return r.root() + "/" + strings.ReplaceAll(url.PathEscape(policy), "%3A", ":") + "/" + url.PathEscape(api)
}

// Run names the runs body's model calls start, then goes back to telling them
// apart by conversation.
func (r *Replay) Run(ctx context.Context, name string, body func() error) error {
	if _, err := r.post(ctx, r.root()+"/run/"+url.PathEscape(name), struct{}{}); err != nil {
		return err
	}
	ran := body()
	if _, err := r.post(ctx, r.root()+"/run", struct{}{}); err != nil && ran == nil {
		return err
	}
	return ran
}

// decided is what the tool route answers a call with.
type decided struct {
	Action   string          `json:"action"`
	Recorded json.RawMessage `json:"recorded"`
	Derived  bool            `json:"derived"`
	Why      string          `json:"why"`
	Ticket   json.RawMessage `json:"ticket"`
}

// Tool wraps fn as the tool name of server, recorded or replayed. Its
// arguments and result must be JSON. A result read back from a conversation
// rather than recorded is the text the model was shown: decoded into R when it
// is JSON, else given as a string where R is one.
func Tool[A, R any](r *Replay, server, name string, fn func(context.Context, A) (R, error)) func(context.Context, A) (R, error) {
	return func(ctx context.Context, args A) (R, error) {
		var out R
		raw, err := r.post(ctx, r.toolURL(server), map[string]any{"op": "call", "tool": name, "arguments": args})
		if err != nil {
			return out, err
		}
		var d decided
		if err := json.Unmarshal(raw, &d); err != nil {
			return out, fmt.Errorf("the tool route's answer: %w", err)
		}
		switch d.Action {
		case "serve":
			return served[R](d)
		case "refuse":
			return out, &ToolRefused{Why: d.Why}
		}
		out, err = fn(ctx, args)
		if err != nil || len(d.Ticket) == 0 || string(d.Ticket) == "null" {
			return out, err
		}
		_, err = r.post(ctx, r.toolURL(server), map[string]any{
			"op": "result", "ticket": d.Ticket, "tool": name, "arguments": args, "result": out,
		})
		return out, err
	}
}

// served decodes a served result into R.
func served[R any](d decided) (R, error) {
	var out R
	if !d.Derived {
		err := json.Unmarshal(d.Recorded, &out)
		return out, err
	}
	var mcp struct {
		Content []struct {
			Type string `json:"type"`
			Text string `json:"text"`
		} `json:"content"`
	}
	if err := json.Unmarshal(d.Recorded, &mcp); err != nil {
		return out, err
	}
	var parts []string
	for _, c := range mcp.Content {
		if c.Type == "text" {
			parts = append(parts, c.Text)
		}
	}
	text := strings.Join(parts, "\n")
	if json.Unmarshal([]byte(text), &out) == nil {
		return out, nil
	}
	quoted, _ := json.Marshal(text)
	if err := json.Unmarshal(quoted, &out); err != nil {
		return out, fmt.Errorf("a result read back from the conversation is text, not this tool's result type: %w", err)
	}
	return out, nil
}

func (r *Replay) root() string {
	return strings.TrimRight(r.BaseURL, "/") + "/replay/" + url.PathEscape(r.Plane)
}

func (r *Replay) toolURL(server string) string {
	return r.root() + "/tool/" + url.PathEscape(server)
}

func (r *Replay) post(ctx context.Context, to string, body any) (json.RawMessage, error) {
	data, err := json.Marshal(body)
	if err != nil {
		return nil, err
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, to, bytes.NewReader(data))
	if err != nil {
		return nil, err
	}
	req.Header.Set("content-type", "application/json")
	client := r.HTTP
	if client == nil {
		client = http.DefaultClient
	}
	resp, err := client.Do(req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	answer, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, err
	}
	if resp.StatusCode/100 != 2 {
		return nil, fmt.Errorf("%s answered HTTP %d: %s", to, resp.StatusCode, answer)
	}
	return answer, nil
}
