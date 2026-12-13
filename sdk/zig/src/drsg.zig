//! dr-strange Zig client — a thin idiomatic binding over the C client
//! (sdk/c), which is generated from the OpenRPC schema. The generated typed
//! functions and json-c helpers are re-exported as `drsg.c`; this module adds
//! a small `Client` wrapper (RAII init/deinit, Zig error unions).
//!
//! HTTP is libcurl and JSON is json-c, both linked from the C library.
const std = @import("std");

pub const c = @import("c");

/// Error code for a missing/invalid credential.
pub const AUTH_ERROR_CODE = c.DRSG_AUTH_ERROR_CODE;

pub const CallError = error{
    /// The server rejected the credential (code -32001).
    Unauthorized,
    /// Any other JSON-RPC or transport failure (see `lastError`).
    RpcFailed,
};

/// A dr-strange server client. Wraps the C `drsg_client`; call the generated
/// `drsg.c.drsg_<method>` functions with `.handle` and `&.err`, or the generic
/// `call` below. Every returned `*c.json_object` is owned by the caller
/// (`c.json_object_put`).
pub const Client = struct {
    handle: *c.drsg_client,
    err: c.drsg_error = std.mem.zeroes(c.drsg_error),

    /// base_url null -> http://127.0.0.1:7700; token null -> $DRSG_TOKEN.
    pub fn init(base_url: [*c]const u8, token: [*c]const u8) error{InitFailed}!Client {
        const handle = c.drsg_client_new(base_url, token) orelse return error.InitFailed;
        return .{ .handle = handle };
    }

    pub fn deinit(self: *Client) void {
        c.drsg_client_free(self.handle);
    }

    /// Low-level JSON-RPC call. `params` is borrowed (may be null). Returns an
    /// owned json_object (may be null for a JSON null result).
    pub fn call(self: *Client, method: [*c]const u8, params: ?*c.json_object) CallError!?*c.json_object {
        var result: ?*c.json_object = null;
        const rc = c.drsg_call(self.handle, method, params, &result, &self.err);
        if (rc != 0) {
            return if (c.drsg_is_auth_error(&self.err) != 0) error.Unauthorized else error.RpcFailed;
        }
        return result;
    }

    /// Details of the last failed call.
    pub fn lastError(self: *const Client) c.drsg_error {
        return self.err;
    }
};

pub const ReplayError = error{
    /// A strict or pinned replay had no recorded result for the call.
    Refused,
    /// The tool failed, or the replay route could not be reached (see `lastError`).
    RpcFailed,
    OutOfMemory,
};

/// Record and replay an agent's model and tool calls through `drsg serve`'s
/// replay routes, for the agent's own tests. Wraps the C `drsg_replay`; see
/// its header for the policies.
pub const Replay = struct {
    handle: *c.drsg_replay,
    err: c.drsg_error = std.mem.zeroes(c.drsg_error),

    /// base_url null -> http://127.0.0.1:7700.
    pub fn init(base_url: [*c]const u8, plane: [*c]const u8) error{InitFailed}!Replay {
        const handle = c.drsg_replay_new(base_url, plane) orelse return error.InitFailed;
        return .{ .handle = handle };
    }

    pub fn deinit(self: *Replay) void {
        c.drsg_replay_free(self.handle);
    }

    /// The URL to give a provider client; free it with `c.free`.
    pub fn baseUrl(self: *const Replay, policy: [*c]const u8, api: [*c]const u8) error{OutOfMemory}![*:0]u8 {
        return c.drsg_replay_base_url(self.handle, policy, api) orelse error.OutOfMemory;
    }

    /// Names the runs the model calls that follow start, until `runEnd`.
    pub fn runBegin(self: *Replay, name: [*c]const u8) ReplayError!void {
        if (c.drsg_replay_run_begin(self.handle, name, &self.err) != 0) return error.RpcFailed;
    }

    pub fn runEnd(self: *Replay) ReplayError!void {
        if (c.drsg_replay_run_end(self.handle, &self.err) != 0) return error.RpcFailed;
    }

    /// Calls `tool` with borrowed `args`, recorded or replayed. The result is
    /// owned (`c.json_object_put`).
    pub fn tool(self: *Replay, t: *const c.drsg_tool, args: ?*c.json_object) ReplayError!*c.json_object {
        if (c.drsg_replay_tool(self.handle, t, args, &self.err)) |result| return result;
        return if (self.err.code == c.DRSG_TOOL_REFUSED_CODE) error.Refused else error.RpcFailed;
    }

    /// Details of the last failed call.
    pub fn lastError(self: *const Replay) c.drsg_error {
        return self.err;
    }
};
