//! Command handlers for `drsg` (arch/05). Each takes an open `Database` (or a
//! path) and writes to a `&mut dyn Write`, so they are unit-testable without
//! spawning a process.

use std::io::{BufRead, Write};
use std::path::Path;
#[cfg(any(feature = "digest", feature = "replay"))]
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};
use dr_strange_core::{
    BulkEdgeById, BulkNode, CyclesOptions, Database, Dir, Language, LogicalPlan, LouvainOptions,
    Metric, NodeId, PageRankOptions, PlaneHandle, Properties, ShortestPathOptions, TopoOrder,
    TopoSortOptions,
};
// Only `vectorize` and the digest pipeline write property *descriptions*; the
// rest of the CLI reads and writes plain values.
#[cfg(feature = "digest")]
use dr_strange_core::{PropDesc, PropValue};
use serde_json::{Value, json};

use ahash::AHashMap;

use dr_strange_core::json as jsonio;

/// Opens (creating if needed) the database at `path` as the config says:
/// its history retention, and `--refuse-intact`.
pub fn open(path: &Path, cfg: &crate::config::Config) -> Result<Database> {
    open_store(path, cfg.refuse_intact, crate::config::retain_commits(cfg))
}

/// Opens (creating if needed) the database at `path`, refusing a WAL damaged
/// before its end when `refuse_intact` is set, with `retain_commits` as its
/// history retention (`None` keeps every version).
///
/// Retention is a property of the opened handle, not of the file, so every
/// command that writes has to set it — `serve` alone doing so meant a
/// database driven only by `import`, `cypher` and `digest` from the CLI kept
/// every version ever written and compacted all of them, forever. The value
/// comes from the same `[server] retain_commits` (and the same default) the
/// server uses, so one store sees one policy however it is reached.
pub fn open_store(
    path: &Path,
    refuse_intact: bool,
    retain_commits: Option<u64>,
) -> Result<Database> {
    #[cfg(feature = "native-backend")]
    let db = {
        let recovery = if refuse_intact {
            dr_strange_core::WalRecovery::RefuseIntact
        } else {
            dr_strange_core::WalRecovery::Truncate
        };
        let db = Database::open_with(path, recovery)
            .with_context(|| format!("opening database at {}", path.display()))?;
        db.set_retention(retain_commits);
        db
    };
    // The other engines keep no WAL to recover and no versions to bound.
    #[cfg(not(feature = "native-backend"))]
    let db = {
        let _ = (refuse_intact, retain_commits);
        Database::open(path).with_context(|| format!("opening database at {}", path.display()))?
    };
    Ok(db)
}

/// Marker file left in a `serve --follow` replica's directory (arch/01 §9)
/// after a successful resync, so the next resync knows it's safe to wipe.
const FOLLOWER_MARKER: &str = ".drsg-follower";

/// Prepares `path` for a fresh `serve --follow` resync: wipes it if empty,
/// absent, or already marked as a prior replica copy, then recreates it with
/// the marker in place. Refuses to touch a directory that holds something
/// else — a replica resyncs by deleting everything it has, so silently
/// wiping a real database would be exactly the wrong kind of convenient.
pub fn prepare_follower_dir(path: &Path) -> Result<()> {
    if path.exists() {
        let has_content = std::fs::read_dir(path)
            .map(|mut entries| entries.next().is_some())
            .unwrap_or(false);
        if has_content && !path.join(FOLLOWER_MARKER).exists() {
            bail!(
                "{} is not empty and not a previous `serve --follow` replica; \
                 refusing to wipe it. Point --db at an empty or dedicated \
                 directory for --follow.",
                path.display()
            );
        }
        std::fs::remove_dir_all(path)
            .with_context(|| format!("clearing the replica directory {}", path.display()))?;
    }
    std::fs::create_dir_all(path)?;
    std::fs::write(path.join(FOLLOWER_MARKER), b"")?;
    Ok(())
}

fn plane<'db>(db: &'db Database, name: &str) -> Result<PlaneHandle<'db>> {
    db.plane(name)
        .with_context(|| format!("no such plane '{name}'"))
}

/// Pin a plane handle to the snapshot a query's `AS OF` names (ROADMAP §4).
#[cfg(feature = "native-backend")]
fn pin(p: PlaneHandle<'_>, at: Option<dr_strange_parser::AsOfSpec>) -> Result<PlaneHandle<'_>> {
    use dr_strange_core::AsOf;
    use dr_strange_parser::AsOfSpec;
    Ok(match at {
        None => p,
        Some(AsOfSpec::Seq(seq)) => p.as_of(AsOf::Seq(seq))?,
        Some(AsOfSpec::Time(ms)) => p.as_of(AsOf::Time(ms))?,
    })
}

/// Other backends keep no history, so an `AS OF` query is refused outright
/// rather than silently reading the present.
#[cfg(not(feature = "native-backend"))]
fn pin(p: PlaneHandle<'_>, at: Option<dr_strange_parser::AsOfSpec>) -> Result<PlaneHandle<'_>> {
    if at.is_some() {
        bail!("AS OF (time-travel) requires the native backend");
    }
    Ok(p)
}

#[cfg(not(feature = "digest"))]
pub fn init(path: &Path, out: &mut dyn Write) -> Result<()> {
    // Created and closed again: retention belongs to the handle that writes,
    // and this one writes nothing.
    open_store(path, false, None)?;
    writeln!(out, "initialized dr-strange database at {}", path.display())?;
    Ok(())
}

// ---- init bootstrap (drsg init) -------------------------------------------

#[cfg(feature = "digest")]
const INIT_TOKEN_LEN: usize = 40;

#[cfg(feature = "digest")]
const INIT_HEALTH_CHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// One `/health` round trip while waiting for a spawned server: short, so a
/// stranger on the port that accepts and never answers does not eat the
/// whole wait, and long enough for a child that is just up to answer.
#[cfg(feature = "digest")]
const INIT_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);

/// The name every agent config gives the entry `init` writes. One constant
/// because `recorded_endpoint` reads back what `write_mcp_json_entry` wrote:
/// a restart that kept the old address and token depends on the two agreeing.
#[cfg(feature = "digest")]
const MCP_SERVER_NAME: &str = "drsg-watch";

#[cfg(feature = "digest")]
const GITIGNORE_PATTERNS: &[&str] = &[
    "*.drsg",
    "*.drsg.jsonl",
    "*.drsg.hnsw",
    "*.drsg.bm25",
    // Each sidecar is written to a `.tmp` beside itself and renamed into
    // place, so a running server leaves one in the tree for a moment — long
    // enough for `git status` to show it and for `git add -A` to take it.
    "*.drsg.hnsw.tmp",
    "*.drsg.bm25.tmp",
    "logs/",
    // The two files `init` writes a literal bearer token into. Cursor is a
    // desktop app: it is launched from a dock with no shell environment to
    // read a token out of, so its config has to carry the token itself —
    // and must therefore never be committed.
    ".mcp.json",
    ".cursor/mcp.json",
    // Trae is a desktop IDE too, so its config carries the token outright.
    ".trae/mcp.json",
];

/// What `init` was asked to bootstrap.
///
/// A struct rather than eight positional arguments, which is what the count
/// had already reached before `ignore_files` needed a place.
#[cfg(feature = "digest")]
pub struct InitArgs<'a> {
    pub db_path: &'a Path,
    /// How much to say about which files the walk read.
    pub verbose: Verbosity,
    pub dir: PathBuf,
    pub plane: Option<String>,
    pub addr: Option<std::net::SocketAddr>,
    pub token: Option<String>,
    pub rebuild: bool,
    /// Forwarded verbatim to the spawned `serve watch`, so the watcher reads
    /// the tree the way this command was told to (issue #36).
    pub ignore_files: Option<String>,
    /// Forwarded likewise (issue #38).
    pub tracked_only: bool,
    /// Forwarded likewise (issue #38).
    pub code_only: bool,
    /// `--refuse-intact`, for this command's own open and the watcher's.
    pub refuse_intact: bool,
}

/// Bootstraps `dir` for agent MCP access: ensures `.gitignore` covers the
/// artifacts this leaves behind, spawns `drsg serve watch` detached in the
/// background, waits for it to come up, and writes the connection details to
/// `dir`'s `.mcp.json`. Never blocks past the health check — the spawned
/// server keeps running after this returns, the same way this repo's own
/// `serve watch` instances do.
///
/// Safe to run again at any time, which is the point: the spawned server is
/// nobody's child (no client relaunches an MCP `http` entry, and nothing
/// survives a reboot), so "is drsg up for this repo?" has to be a question
/// `init` itself can answer. It reads the endpoint a previous run recorded
/// and probes it:
///
/// * **reachable** — nothing to do. The configs are rewritten (idempotent,
///   and a newly-present agent gets its file now) and the database is never
///   opened, so this cannot collide with the running server's lock.
/// * **recorded but dead** — respawn on the *same* address and token, so
///   every agent's config stays valid, and without `--force`, so the plane
///   resumes from its sync point instead of re-parsing the tree.
/// * **nothing recorded** — a first run: pick a free port and a fresh token,
///   and build the plane from scratch.
///
/// `rebuild` overrides all three: the plane is dropped and folded from the
/// whole tree whatever state it was in. A server already serving this
/// repository is stopped first — it holds the database, and it is also the
/// process holding the *old* copy of every plugin, which is the usual reason
/// to want this: a parser that has been upgraded changes what the tree means,
/// and nothing short of re-reading it says so.
#[cfg(feature = "digest")]
pub fn init_bootstrap(
    args: InitArgs<'_>,
    plugin_config: &dr_strange_llm::PluginConfig,
    out: &mut dyn Write,
) -> Result<()> {
    let InitArgs {
        db_path,
        verbose,
        dir,
        plane,
        addr,
        token,
        rebuild,
        ignore_files,
        tracked_only,
        code_only,
        refuse_intact,
    } = args;
    let db_path = if db_path.is_absolute() {
        db_path.to_path_buf()
    } else {
        dir.join(db_path)
    };
    ensure_gitignore_patterns(&dir)?;

    report_planned_walk(&dir, ignore_files.as_deref(), tracked_only, verbose, out)?;

    // What a previous run left behind, and whether it is still answering.
    let recorded = recorded_endpoint(&dir);
    let answered = recorded
        .as_ref()
        .and_then(|(a, t)| health_probe(*a, INIT_HEALTH_CHECK_TIMEOUT).map(|pid| (*a, t, pid)));

    // A rebuild wants the database, which that server is holding. Stop it here,
    // before anything opens the file; the respawn below comes back on the same
    // address and token, so every agent's config stays valid across it.
    if let Some((live_addr, _, pid)) = &answered
        && rebuild
    {
        let Some(pid) = pid else {
            bail!(
                "drsg is serving {} at http://{live_addr}/mcp but does not say which process it \
                 is, so --rebuild cannot stop it. Stop that server and run this again.",
                dir.display()
            );
        };
        writeln!(
            out,
            "stopping serve watch pid {pid} — the plane is about to be rebuilt"
        )?;
        stop_server(*pid, *live_addr)?;
    }

    let live = (!rebuild).then_some(()).and(answered.as_ref());

    if let Some((live_addr, live_token, _)) = live {
        // An explicit address asks for something this cannot deliver: the
        // running server holds the database, so a second one cannot bind.
        // Say that instead of pretending the flag was honoured.
        if let Some(wanted) = addr
            && wanted != *live_addr
        {
            bail!(
                "drsg is already serving {} at http://{live_addr}/mcp, and one process at a \
                 time may open {}. Stop that server before re-running with --addr {wanted}.",
                dir.display(),
                db_path.display()
            );
        }
        let (live_addr, live_token) = (*live_addr, (*live_token).clone());
        writeln!(
            out,
            "drsg is already serving {} at http://{live_addr}/mcp — reusing it, the plane is \
             untouched",
            dir.display()
        )?;
        write_agent_configs(&dir, &live_addr, &live_token, out)?;
        return Ok(());
    }

    // Created and closed again: retention belongs to the handle that writes,
    // and the `serve watch` spawned below sets its own.
    open_store(&db_path, refuse_intact, None)?;

    let Endpoint {
        addr,
        picked,
        token,
        mut force,
    } = endpoint_for_init(recorded, addr, token, out)?;
    // Whatever the plane's state, `--rebuild` re-reads the tree.
    force |= rebuild;
    let plane_name = plane.unwrap_or_else(|| default_plane(&dir.display().to_string()));

    let watch = Watch {
        dir: &dir,
        db_path: &db_path,
        plane: &plane_name,
        token: &token,
        force,
        ignore_files: ignore_files.as_deref(),
        tracked_only,
        code_only,
        refuse_intact,
    };
    let (pid, addr) = spawn_watcher(&watch, addr, picked, out)?;

    let what = match (rebuild, force) {
        (true, _) => "rebuilt",
        (false, true) => "bootstrapped",
        (false, false) => "restarted",
    };
    writeln!(
        out,
        "plane '{plane_name}' {what} — serve watch pid {pid}, http://{addr}/mcp"
    )?;
    say_history(&dir, &plane_name, plugin_config, out)?;
    write_agent_configs(&dir, &addr, &token, out)
}

/// Where an `init` will listen, with which token, and how it should come up.
#[cfg(feature = "digest")]
struct Endpoint {
    addr: std::net::SocketAddr,
    /// Nobody asked for this port — it came from `pick_free_port`, so losing a
    /// race for it is worth another pick.
    picked: bool,
    token: String,
    /// Re-read the tree rather than catch up from the plane's own mark.
    force: bool,
}

/// Resolve the endpoint an `init` comes up on, from what a previous run
/// recorded and what this one was asked for.
#[cfg(feature = "digest")]
fn endpoint_for_init(
    recorded: Option<(std::net::SocketAddr, String)>,
    addr: Option<std::net::SocketAddr>,
    token: Option<String>,
    out: &mut dyn Write,
) -> Result<Endpoint> {
    use rand::distr::{Alphanumeric, SampleString};

    // A recorded endpoint that stopped answering is the one worth restoring
    // verbatim: agents already hold that URL and token. An explicit flag
    // still wins over it.
    // `picked` records that nobody asked for this port — it came out of
    // `pick_free_port`, and if something else grabs it before the child
    // binds, another pick is as good as the first. An explicit `--addr` or
    // a recorded address is a promise to agents and is never swapped.
    let chosen = match recorded {
        Some((recorded_addr, recorded_token)) => {
            let (addr, picked) = match addr {
                Some(explicit) => (explicit, false),
                // The recorded port was an arbitrary one the OS handed out,
                // and after a reboot it may belong to something else — which
                // the health probe already ruled out as being drsg. Moving is
                // then the only way to come up at all; agents pick the new
                // address up from the rewritten configs.
                None if addr_bindable(recorded_addr) => (recorded_addr, false),
                None => {
                    let moved = pick_free_port()?;
                    writeln!(
                        out,
                        "note: {recorded_addr} is taken by another process — moving to {moved}"
                    )?;
                    (moved, true)
                }
            };
            Endpoint {
                addr,
                picked,
                token: token.unwrap_or(recorded_token),
                // The plane already exists and records where it left off;
                // `serve watch` catches it up from there. Re-parsing the
                // whole tree here would make every restart cost a full
                // digest.
                force: false,
            }
        }
        None => {
            let (addr, picked) = match addr {
                Some(addr) => (addr, false),
                None => (pick_free_port()?, true),
            };
            Endpoint {
                addr,
                picked,
                token: token.unwrap_or_else(|| {
                    Alphanumeric.sample_string(&mut rand::rng(), INIT_TOKEN_LEN)
                }),
                force: true,
            }
        }
    };
    Ok(chosen)
}

/// What a `serve watch` child is started for: the tree it follows, the
/// database and plane it writes, and how it should come up.
///
/// One value because a retry re-spawns the same watcher on another port —
/// only the address changes between attempts.
#[cfg(feature = "digest")]
struct Watch<'a> {
    dir: &'a Path,
    db_path: &'a Path,
    plane: &'a str,
    token: &'a str,
    force: bool,
    /// Passed on to the child so it reads the tree the way `init` was told to;
    /// `None` leaves the child to read the config itself (issue #36).
    ignore_files: Option<&'a str>,
    /// Likewise (issue #38); false leaves the child to read the config.
    tracked_only: bool,
    /// Likewise (issue #38).
    code_only: bool,
    /// Passed on as `--refuse-intact`.
    refuse_intact: bool,
}

/// A directory to read, and the rules deciding what in it counts as source.
///
/// One value rather than a second parameter beside every `dir`: the policy is
/// meaningless apart from the tree it applies to, and `fold_one_move` already
/// carries as many arguments as it should (issue #36).
#[cfg(feature = "digest")]
#[derive(Clone, Copy)]
struct TreeRead<'a> {
    dir: &'a Path,
    policy: &'a dr_strange_llm::IgnorePolicy,
    /// Leave the document reader's pile out of the fold (issue #38).
    code_only: bool,
}

#[cfg(feature = "digest")]
impl TreeRead<'_> {
    /// A host over the tree under these rules.
    fn host(&self) -> Result<dr_strange_llm::LocalFiles> {
        dr_strange_llm::LocalFiles::with_policy(self.dir, self.policy.clone())
    }
}

/// The owned form, for the public `watch` entry, so that entry point gains no
/// extra argument.
#[cfg(feature = "digest")]
pub struct WatchTree {
    pub dir: std::path::PathBuf,
    pub policy: dr_strange_llm::IgnorePolicy,
    pub code_only: bool,
}

/// Spawn `serve watch` detached, and wait until it is actually listening.
///
/// Detached in its own session so it outlives this process: `init` returns as
/// soon as the endpoint answers, and the watcher keeps folding commits after
/// the shell that started it has gone. Returns the address it settled on,
/// which is not the one asked for when a picked port was lost to a race.
#[cfg(feature = "digest")]
fn spawn_watcher(
    watch: &Watch<'_>,
    addr: std::net::SocketAddr,
    picked: bool,
    out: &mut dyn Write,
) -> Result<(u32, std::net::SocketAddr)> {
    let exe = std::env::current_exe().context("resolving the running drsg binary's path")?;
    // A picked port is free when picked and bound by the child some
    // milliseconds later; in between, anything may take it. When the child
    // dies before listening on a port that was only ever our pick, pick
    // again rather than report a failure the next try would not have.
    let mut addr = addr;
    let mut attempt = 1;
    loop {
        let mut child = spawn_serve_watch(&exe, watch, addr)?;
        let pid = child.id();
        match wait_for_listener(addr, &mut child, INIT_HEALTH_CHECK_TIMEOUT) {
            Listener::Up => return Ok((pid, addr)),
            Listener::ChildExited if picked && attempt < INIT_SPAWN_ATTEMPTS => {
                let next = pick_free_port()?;
                writeln!(
                    out,
                    "note: `drsg serve watch` exited before listening on {addr} — retrying on {next}"
                )?;
                addr = next;
                attempt += 1;
            }
            Listener::ChildExited | Listener::TimedOut => {
                let log_tail = tail_recent_log(watch.dir)
                    .unwrap_or_else(|| "(no log file found under logs/)".to_string());
                let _ = child.kill();
                bail!(
                    "`drsg serve watch` (pid {pid}) never started listening on {addr}\n{log_tail}"
                );
            }
        }
    }
}

/// Say what will become of this repository's history — one line, and only
/// where there is something to say.
///
/// A checkout whose history is being read should say so, because a second
/// plane appearing unannounced is exactly the kind of thing a reader later
/// finds by accident. A checkout whose history is *not* being read should
/// say that instead: the reason is always the same one, and it is fixable
/// in one command.
#[cfg(feature = "digest")]
fn say_history(
    dir: &Path,
    plane_name: &str,
    plugin_config: &dr_strange_llm::PluginConfig,
    out: &mut dyn Write,
) -> Result<()> {
    if !matches!(
        dr_strange_llm::git_dir(dir),
        dr_strange_llm::GitDir::Here(_)
    ) {
        return Ok(());
    }
    // The registry file, not the components: this asks which plugins are
    // installed, and compiling one to answer that would be absurd.
    let installed = plugin_store(plugin_config)
        .and_then(|s| s.list())
        .unwrap_or_default();
    let history = dr_strange_llm::git_plane_name(plane_name);
    if installed
        .iter()
        .any(|p| p.name == dr_strange_llm::REPO_PLUGIN)
    {
        writeln!(
            out,
            "  history → plane '{history}', current with every commit — \
             `drsg history --plane {plane_name}`"
        )?;
    } else {
        writeln!(
            out,
            "  note: no `{}` plugin installed, so this repository's history \
             (commits, branches, rebases) is not read — `drsg plugin install` \
             offers one",
            dr_strange_llm::REPO_PLUGIN
        )?;
    }
    Ok(())
}

/// Point every agent config in `dir` at `addr`, and say which files that
/// touched. Idempotent: rewriting the same endpoint changes nothing, so this
/// runs on a reused server too — a repo that grew a `.cursor/` since the last
/// `init` gets its file on the next one.
#[cfg(feature = "digest")]
fn write_agent_configs(
    dir: &Path,
    addr: &std::net::SocketAddr,
    token: &str,
    out: &mut dyn Write,
) -> Result<()> {
    write_agent_configs_with(dir, addr, token, &Machine::REAL, out)
}

/// What [`write_agent_configs`] asks about the machine it is running on: where
/// Claude Code's hook scripts go, and which markers `$HOME` carries. Behind one
/// type so a test can answer both without touching the real home directory.
#[cfg(feature = "digest")]
struct Machine<'a> {
    hooks_dir: &'a dyn Fn() -> Result<std::path::PathBuf>,
    user_has: &'a dyn Fn(&str) -> bool,
}

#[cfg(feature = "digest")]
impl Machine<'_> {
    /// This machine, as the command run by a person sees it.
    const REAL: Self = Self {
        hooks_dir: &default_hooks_dir,
        user_has: &user_has,
    };
}

/// [`write_agent_configs`] against a stated [`Machine`], so every probe can be
/// driven from a test.
#[cfg(feature = "digest")]
fn write_agent_configs_with(
    dir: &Path,
    addr: &std::net::SocketAddr,
    token: &str,
    machine: &Machine<'_>,
    out: &mut dyn Write,
) -> Result<()> {
    let (hooks_dir, user_has) = (machine.hooks_dir, machine.user_has);
    write_mcp_json_entry(dir, addr, token)?;
    writeln!(out, "  + wrote {}", dir.join(".mcp.json").display())?;
    if let Some(kept) = probe_and_write_claude_hooks(dir, &hooks_dir()?, user_has(".claude"))? {
        writeln!(
            out,
            "  + Claude Code: hooks in {} — a shell search or read on code is \
             redirected to the drsg tools (DRSG_RAW=git|outside|mine|logs|lag \
             <command> passes unremarked; bare DRSG_RAW=1 is counted)",
            dir.join(".claude/settings.local.json").display()
        )?;
        for backup in kept {
            writeln!(
                out,
                "  ! that replaced an edited hook — the version you had is {}",
                backup.display()
            )?;
        }
    }

    // Beyond Claude Code's `.mcp.json`, add a file for an agent this
    // repository already carries a marker for, or that this machine has
    // installed — a first `init` in a fresh checkout has only the second
    // signal, and configuring the agent the user actually runs is the whole
    // point of the command. A tool neither signal names is left alone rather
    // than cluttering the repository.
    if probe_and_write_cursor(dir, addr, token, user_has(".cursor"))? {
        writeln!(
            out,
            "  + Cursor: wrote {}",
            dir.join(".cursor/mcp.json").display()
        )?;
    }
    // The terminal clients' files predate `init` and are probably committed:
    // they get an environment reference, never the token itself.
    if probe_and_write_opencode(
        dir,
        addr,
        user_has(".config/opencode") || user_has(".opencode.json"),
    )? {
        writeln!(
            out,
            "  + OpenCode: wrote {} (no token inside it — {} before launching `opencode` here)",
            dir.join(".opencode.json").display(),
            token_export_hint(dir)
        )?;
    }
    if probe_and_write_gemini(dir, addr, user_has(".gemini"))? {
        writeln!(
            out,
            "  + Gemini CLI: wrote {} (no token inside it — {} before launching `gemini` here)",
            dir.join(".gemini/settings.json").display(),
            token_export_hint(dir)
        )?;
    }
    if probe_and_write_trae(dir, addr, token, user_has(".trae"))? {
        writeln!(
            out,
            "  + Trae: wrote {} (turn on Settings > Beta > Enable Project MCP, \
             or a project-scoped server is ignored)",
            dir.join(".trae/mcp.json").display()
        )?;
    }
    if probe_and_write_kimi(dir, addr, user_has(".kimi-code") || user_has(".kimi"))? {
        writeln!(
            out,
            "  + Kimi Code: wrote {} (no token inside it — {} before launching `kimi` here)",
            dir.join(".kimi-code/mcp.json").display(),
            token_export_hint(dir)
        )?;
    }
    // Qoder and CodeBuddy read the project's own `.mcp.json`, which is
    // already written above — so there is nothing to add for them, only
    // something to say. Reporting it is the point: otherwise `init` looks
    // like it skipped the agent the user actually runs.
    for (name, marker) in [("Qoder", ".qoder"), ("CodeBuddy", ".codebuddy")] {
        if dir.join(marker).is_dir() || user_has(marker) {
            writeln!(
                out,
                "  + {name}: reads {} — already written, nothing else needed",
                dir.join(".mcp.json").display()
            )?;
        }
    }
    if probe_and_write_codex(dir, addr, user_has(".codex"))? {
        writeln!(
            out,
            "  + Codex CLI: wrote {} (no token inside it — Codex reads the bearer from its \
             own process environment; {} before launching `codex` here, and mark this \
             project trusted, or its project-scoped MCP config is ignored)",
            dir.join(".codex/config.toml").display(),
            token_export_hint(dir)
        )?;
    }
    Ok(())
}

/// The address and token a previous `init` wrote into `dir`'s `.mcp.json`,
/// if one is still there and still parses. This is the only record of them —
/// the token is generated once and never stored anywhere else — so recovering
/// it here is what lets a restart keep every agent's config valid.
#[cfg(feature = "digest")]
fn recorded_endpoint(dir: &Path) -> Option<(std::net::SocketAddr, String)> {
    let raw = std::fs::read_to_string(dir.join(".mcp.json")).ok()?;
    let entry = serde_json::from_str::<serde_json::Value>(&raw)
        .ok()?
        .get("mcpServers")?
        .get(MCP_SERVER_NAME)?
        .clone();
    let url = entry.get("url")?.as_str()?;
    // `http://host:port/mcp` — take the authority, which is what a socket
    // address is. Anything else was not written by `init`.
    let addr = url
        .strip_prefix("http://")?
        .split('/')
        .next()?
        .parse()
        .ok()?;
    let token = entry
        .get("headers")?
        .get("Authorization")?
        .as_str()?
        .strip_prefix("Bearer ")?
        .to_string();
    Some((addr, token))
}

/// A token with its middle masked: enough to tell one from another, never
/// enough to use. A token too short for its ends to be given away cheaply is
/// masked whole, and the length is said either way because that is what tells
/// a generated token from a hand-written one.
#[cfg(feature = "digest")]
fn redacted(token: &str) -> String {
    let n = token.chars().count();
    if n < REDACT_FLOOR {
        return format!("<hidden, {n} characters>");
    }
    let head: String = token.chars().take(REDACT_ENDS).collect();
    let tail: String = token.chars().skip(n - REDACT_ENDS).collect();
    format!("{head}…{tail} <{n} characters>")
}

/// Shortest token whose ends may be shown. Below this, four characters at each
/// end is most of the secret.
#[cfg(feature = "digest")]
const REDACT_FLOOR: usize = 16;

/// How much of each end a redacted token keeps.
#[cfg(feature = "digest")]
const REDACT_ENDS: usize = 4;

/// Print the bearer token a previous `init` recorded for `dir`, masked unless
/// `unhide`.
///
/// Masked is the default because the common reason to run this is to check
/// which token a repository holds, and that answer does not need the secret on
/// screen. `--unhide` is for `export DRSG_TOKEN=$(drsg token --unhide)`, where
/// nothing is displayed at all — which is the line `init` prints, so the token
/// never passes through terminal scrollback, a CI log or an agent transcript.
#[cfg(feature = "digest")]
pub fn print_token(dir: &Path, unhide: bool, out: &mut dyn Write) -> Result<()> {
    let (_, token) = recorded_endpoint(dir).ok_or_else(|| {
        anyhow!(
            "no drsg endpoint recorded in {} — run `drsg init` here first",
            dir.join(".mcp.json").display()
        )
    })?;
    if unhide {
        writeln!(out, "{token}")?;
    } else {
        writeln!(out, "{}", redacted(&token))?;
    }
    Ok(())
}

/// Whether a drsg server is answering on `addr`, and which process it is —
/// `GET /health`, which the server leaves unauthenticated precisely for probes
/// like this one. `Some(pid)` when one answered and said, `Some(None)` when it
/// answered without saying (a server older than the field), `None` when
/// nothing did.
///
/// An HTTP round trip rather than a bare TCP connect, because the recorded
/// port is an arbitrary one the OS handed out: after a reboot some unrelated
/// process may well hold it, and accepting a connection from *that* would
/// make `init` report a healthy drsg that does not exist.
#[cfg(feature = "digest")]
fn health_probe(addr: std::net::SocketAddr, timeout: std::time::Duration) -> Option<Option<u32>> {
    use std::io::{Read, Write as _};

    let probe = || -> std::io::Result<String> {
        let mut sock = std::net::TcpStream::connect_timeout(&addr, timeout)?;
        sock.set_read_timeout(Some(timeout))?;
        sock.set_write_timeout(Some(timeout))?;
        write!(
            sock,
            "GET /health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAccept: application/json\r\n\r\n"
        )?;
        let mut body = Vec::new();
        // Bounded: a health response is a couple of hundred bytes, and this
        // must not hang on a socket that answers with a firehose.
        sock.take(4096).read_to_end(&mut body)?;
        Ok(String::from_utf8_lossy(&body).into_owned())
    };
    read_health(&probe().ok()?)
}

/// What a `GET /health` response says, given the raw bytes off the socket.
///
/// Split out from the round trip so it can be read against fixed text: what
/// is worth testing here is which answers count as drsg, and a test that has
/// to bind a port to ask that is a test racing every other test for the same
/// ephemeral ports.
#[cfg(feature = "digest")]
fn read_health(resp: &str) -> Option<Option<u32>> {
    if !(resp.starts_with("HTTP/1.1 200") && resp.contains("\"status\":\"ok\"")) {
        return None;
    }
    // The body is the tail of what was read, and small; parse it as JSON if it
    // is there, and treat anything unexpected as a server that did not say.
    let pid = resp
        .split_once("\r\n\r\n")
        .and_then(|(_, body)| serde_json::from_str::<serde_json::Value>(body.trim()).ok())
        .and_then(|v| v.get("pid")?.as_u64())
        .and_then(|n| u32::try_from(n).ok());
    Some(pid)
}

/// How long to wait for a server told to stop to actually let go of its port.
#[cfg(feature = "digest")]
const INIT_STOP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Ask process `pid` to stop, and wait for it to release `addr`.
///
/// A polite signal, not a kill: the server closes its database on the way out,
/// and a rebuild that began by corrupting what it is about to re-read would be
/// a poor trade. Waiting on the port rather than on the process is what a
/// caller actually needs to know — the next server has to bind it, and the
/// database lock goes at the same moment.
#[cfg(feature = "digest")]
fn stop_server(pid: u32, addr: std::net::SocketAddr) -> Result<()> {
    // The pid came out of an HTTP body. `/health` answered like drsg, but a
    // stale recorded port could be answering for anyone; before a signal
    // goes anywhere, the process is checked to be a drsg where the system
    // lets us look.
    if !process_is_drsg(pid) {
        bail!(
            "pid {pid} (from {addr}'s /health) is not a drsg process — refusing to stop it. \
             Stop the server holding {addr} by hand and run this again."
        );
    }
    terminate(pid)?;
    let deadline = std::time::Instant::now() + INIT_STOP_TIMEOUT;
    while std::time::Instant::now() < deadline {
        if addr_bindable(addr) {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    bail!(
        "drsg (pid {pid}) was asked to stop but still holds {addr} after {}s",
        INIT_STOP_TIMEOUT.as_secs()
    )
}

/// Whether `pid` runs a drsg binary, read from `/proc/<pid>/cmdline`: the
/// first argument's file name starts with `drsg`. Where there is no `/proc`
/// to read, or the entry cannot be read, the answer is "yes" — the check
/// refuses what it can see is wrong, it does not demand proof.
#[cfg(all(feature = "digest", target_os = "linux"))]
fn process_is_drsg(pid: u32) -> bool {
    let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
        return true;
    };
    let argv0 = cmdline.split(|b| *b == 0).next().unwrap_or_default();
    let name = Path::new(std::str::from_utf8(argv0).unwrap_or_default())
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or_default();
    name.starts_with("drsg")
}

#[cfg(all(feature = "digest", not(target_os = "linux")))]
fn process_is_drsg(_pid: u32) -> bool {
    true
}

#[cfg(all(feature = "digest", unix))]
fn terminate(pid: u32) -> Result<()> {
    // SAFETY: `kill` reads no memory and affects only the named process; an
    // invalid pid is reported as ESRCH rather than being undefined.
    if unsafe { libc::kill(pid as i32, libc::SIGTERM) } == -1 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("sending SIGTERM to pid {pid}"));
    }
    Ok(())
}

#[cfg(all(feature = "digest", windows))]
fn terminate(pid: u32) -> Result<()> {
    let status = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .with_context(|| format!("running taskkill on pid {pid}"))?;
    if !status.success() {
        bail!("taskkill could not stop pid {pid}");
    }
    Ok(())
}

#[cfg(all(feature = "digest", not(any(unix, windows))))]
fn terminate(pid: u32) -> Result<()> {
    bail!("stopping pid {pid} is not supported on this platform — stop it by hand")
}

/// Whether `addr` is free for the spawned server to bind. Racy by nature —
/// something could take it in between — but it is the difference between
/// reusing a recorded port and failing to start on one that is gone.
#[cfg(feature = "digest")]
fn addr_bindable(addr: std::net::SocketAddr) -> bool {
    std::net::TcpListener::bind(addr).is_ok()
}

#[cfg(feature = "digest")]
fn pick_free_port() -> Result<std::net::SocketAddr> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").context("picking a free port")?;
    listener.local_addr().context("reading the picked port")
}

/// How many ports `init` will pick before giving up on a child that dies
/// before listening. Losing one race is plausible; losing three in a row
/// means the child is dying for a reason a new port will not cure.
#[cfg(feature = "digest")]
const INIT_SPAWN_ATTEMPTS: usize = 3;

/// Start `drsg serve watch` for `dir` on `addr`, detached from this process.
#[cfg(feature = "digest")]
fn spawn_serve_watch(
    exe: &Path,
    watch: &Watch<'_>,
    addr: std::net::SocketAddr,
) -> Result<std::process::Child> {
    let mut cmd = serve_watch_command(exe, watch, addr);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setsid()` is async-signal-safe and touches only the
        // child's own process state; this runs in the forked child before
        // exec, per `pre_exec`'s contract.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    cmd.spawn().with_context(|| {
        format!(
            "spawning `{} serve watch` for {}",
            exe.display(),
            watch.dir.display()
        )
    })
}

/// The `drsg serve watch` invocation `watch` describes, on `addr`.
#[cfg(feature = "digest")]
fn serve_watch_command(
    exe: &Path,
    watch: &Watch<'_>,
    addr: std::net::SocketAddr,
) -> std::process::Command {
    let Watch {
        dir,
        db_path,
        plane,
        token,
        force,
        ignore_files,
        tracked_only,
        code_only,
        refuse_intact,
    } = *watch;
    let mut cmd = std::process::Command::new(exe);
    cmd.current_dir(dir)
        .arg("--db")
        .arg(db_path)
        .arg("serve")
        .arg("--addr")
        .arg(addr.to_string())
        .arg("watch")
        .arg("--dir")
        .arg(dir)
        .arg("--plane")
        .arg(plane)
        .env("DRSG_TOKEN", token)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if force {
        cmd.arg("--force");
    }
    // Forwarded even when empty: "" is how an operator says "no ignore files",
    // and dropping the flag would silently restore the default instead.
    if let Some(list) = ignore_files {
        cmd.arg("--ignore-files").arg(list);
    }
    if tracked_only {
        cmd.arg("--tracked-only");
    }
    if code_only {
        cmd.arg("--code-only");
    }
    if refuse_intact {
        cmd.arg("--refuse-intact");
    }
    cmd
}

/// How a wait for the spawned server ended.
#[cfg(feature = "digest")]
#[derive(Debug, PartialEq, Eq)]
enum Listener {
    /// The child itself answers `/health` on the address.
    Up,
    /// The child exited before anything listened — a port it could not
    /// bind, or a start-up failure of its own.
    ChildExited,
    /// The child is alive but nothing listens yet.
    TimedOut,
}

/// Polls `addr` until the child itself answers `/health` there, the child
/// exits first, or `timeout` elapses. The two failures are told apart because
/// only the first is worth retrying on another port.
///
/// "The child itself": a connection accepted on the address is not enough,
/// because a picked port can be taken by something that listens in the
/// moment before the child binds it. `/health` carries the answering
/// server's pid, and only the child's pid counts; anything else on the port
/// is a stranger, and the child — which could not bind — exits shortly after,
/// which is what sends `init` to another port.
#[cfg(feature = "digest")]
fn wait_for_listener(
    addr: std::net::SocketAddr,
    child: &mut std::process::Child,
    timeout: std::time::Duration,
) -> Listener {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if health_probe(addr, INIT_PROBE_TIMEOUT) == Some(Some(child.id())) {
            return Listener::Up;
        }
        if matches!(child.try_wait(), Ok(Some(_))) {
            return Listener::ChildExited;
        }
        if std::time::Instant::now() >= deadline {
            return Listener::TimedOut;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// The last few lines of the most recently modified file under `dir/logs`
/// (the same rolling log `dr_strange_log::init` already writes) — the best
/// available diagnostic when the spawned server never comes up.
#[cfg(feature = "digest")]
fn tail_recent_log(dir: &Path) -> Option<String> {
    let logs_dir = dir.join("logs");
    let newest = std::fs::read_dir(&logs_dir)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())?;
    let contents = std::fs::read_to_string(newest.path()).ok()?;
    let tail: Vec<&str> = contents.lines().rev().take(20).collect();
    Some(format!(
        "--- tail of {} ---\n{}",
        newest.path().display(),
        tail.into_iter().rev().collect::<Vec<_>>().join("\n")
    ))
}

/// Appends whichever of `GITIGNORE_PATTERNS` are missing from `dir`'s
/// `.gitignore` (creating it if absent) — idempotent, never duplicates, and
/// never touches unrelated lines.
#[cfg(feature = "digest")]
fn ensure_gitignore_patterns(dir: &Path) -> Result<()> {
    let path = dir.join(".gitignore");
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let have: ahash::AHashSet<&str> = existing.lines().map(str::trim).collect();
    let missing: Vec<&str> = GITIGNORE_PATTERNS
        .iter()
        .copied()
        .filter(|p| !have.contains(p))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let mut content = existing;
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    if !content.is_empty() {
        content.push('\n');
    }
    content.push_str(
        "# drsg — local database, logs, and the MCP configs carrying a live bearer token\n",
    );
    for p in missing {
        content.push_str(p);
        content.push('\n');
    }
    std::fs::write(&path, content).with_context(|| format!("writing {}", path.display()))
}

/// Upserts `entry` under `path`'s JSON `top_key.entry_name`, preserving
/// every other key untouched. Creates `path` fresh (as `{top_key: {}}`) if
/// it doesn't exist yet.
#[cfg(feature = "digest")]
fn upsert_json_mcp_entry(path: &Path, top_key: &str, entry_name: &str, entry: Value) -> Result<()> {
    let mut root: Value = match std::fs::read_to_string(path) {
        Ok(s) => serde_json::from_str(&s)
            .with_context(|| format!("{} exists but is not valid JSON", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let obj = root
        .as_object_mut()
        .ok_or_else(|| anyhow!("{} does not contain a JSON object", path.display()))?;
    let servers = obj.entry(top_key).or_insert_with(|| json!({}));
    let servers = servers
        .as_object_mut()
        .ok_or_else(|| anyhow!("{}'s '{top_key}' key is not an object", path.display()))?;
    servers.insert(entry_name.to_string(), entry);
    let pretty = serde_json::to_string_pretty(&root)?;
    create_parent(path)?;
    std::fs::write(path, pretty + "\n").with_context(|| format!("writing {}", path.display()))
}

/// Creates `path`'s parent directory. A machine-level probe fires in
/// checkouts where the agent's own directory does not exist yet, so the
/// marker can no longer be relied on to have made it.
#[cfg(feature = "digest")]
fn create_parent(path: &Path) -> Result<()> {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display())),
        _ => Ok(()),
    }
}

/// Upserts the `"drsg-watch"` entry under `dir`'s `.mcp.json`'s
/// `mcpServers` — Claude Code's own convention, also read as-is by GitHub
/// Copilot CLI (which walks from cwd up to the repo root looking for this
/// exact file).
#[cfg(feature = "digest")]
fn write_mcp_json_entry(dir: &Path, addr: &std::net::SocketAddr, token: &str) -> Result<()> {
    upsert_json_mcp_entry(
        &dir.join(".mcp.json"),
        "mcpServers",
        MCP_SERVER_NAME,
        json!({
            "type": "http",
            "url": format!("http://{addr}/mcp"),
            "headers": { "Authorization": format!("Bearer {token}") },
        }),
    )
}

/// Cursor reads the identical shape from its own path instead of
/// `.mcp.json`. Written when `.cursor/` is in the repository or `user`
/// says this machine has Cursor — that's
/// Cursor's own marker, created the first time someone opens this repo in
/// it, regardless of MCP use.
#[cfg(feature = "digest")]
fn probe_and_write_cursor(
    dir: &Path,
    addr: &std::net::SocketAddr,
    token: &str,
    user: bool,
) -> Result<bool> {
    if !dir.join(".cursor").is_dir() && !user {
        return Ok(false);
    }
    upsert_json_mcp_entry(
        &dir.join(".cursor").join("mcp.json"),
        "mcpServers",
        MCP_SERVER_NAME,
        json!({
            "type": "http",
            "url": format!("http://{addr}/mcp"),
            "headers": { "Authorization": format!("Bearer {token}") },
        }),
    )?;
    Ok(true)
}

/// Trae reads `mcpServers` from `.trae/mcp.json`, with no `type` field — a
/// `url` is what makes an entry remote. Written when `.trae/` is in the
/// repository or `user` says this machine has Trae.
///
/// A desktop IDE like Cursor: launched from a dock with no shell to read a
/// token out of, so the token goes in the file, which is why
/// [`GITIGNORE_PATTERNS`] covers it. Trae also gates project-scoped MCP
/// behind a setting, which the caller's line says to turn on.
#[cfg(feature = "digest")]
fn probe_and_write_trae(
    dir: &Path,
    addr: &std::net::SocketAddr,
    token: &str,
    user: bool,
) -> Result<bool> {
    if !dir.join(".trae").is_dir() && !user {
        return Ok(false);
    }
    upsert_json_mcp_entry(
        &dir.join(".trae").join("mcp.json"),
        "mcpServers",
        MCP_SERVER_NAME,
        json!({
            "url": format!("http://{addr}/mcp"),
            "headers": { "Authorization": format!("Bearer {token}") },
        }),
    )?;
    Ok(true)
}

/// Kimi Code reads `mcpServers` from `.kimi-code/mcp.json`, and takes the
/// bearer from an environment variable it is told the *name* of —
/// `bearerTokenEnvVar`, which is the one field here that keeps a token out of
/// a file without the client needing a substitution syntax.
///
/// So no token is written, and this file needs no gitignore entry: Kimi Code
/// is a terminal client, launched from a shell that can carry
/// [`CODEX_TOKEN_ENV_VAR`].
#[cfg(feature = "digest")]
fn probe_and_write_kimi(dir: &Path, addr: &std::net::SocketAddr, user: bool) -> Result<bool> {
    if !dir.join(".kimi-code").is_dir() && !user {
        return Ok(false);
    }
    upsert_json_mcp_entry(
        &dir.join(".kimi-code").join("mcp.json"),
        "mcpServers",
        MCP_SERVER_NAME,
        json!({
            "url": format!("http://{addr}/mcp"),
            "bearerTokenEnvVar": CODEX_TOKEN_ENV_VAR,
        }),
    )?;
    Ok(true)
}

/// OpenCode creates no marker directory inside a repository (it's
/// terminal-first), so the repository signal is a pre-existing
/// `.opencode.json`; the machine signal its caller passes is `~/.opencode.json`
/// or an XDG `~/.config/opencode`.
///
/// A pre-existing file was there before `init` and is very likely committed,
/// so no token goes into it: OpenCode substitutes `{env:NAME}` in its config, and
/// the entry names [`CODEX_TOKEN_ENV_VAR`] the way the Codex entry does.
/// The caller exports it before launching `opencode` here.
#[cfg(feature = "digest")]
fn probe_and_write_opencode(dir: &Path, addr: &std::net::SocketAddr, user: bool) -> Result<bool> {
    if !dir.join(".opencode.json").is_file() && !user {
        return Ok(false);
    }
    upsert_json_mcp_entry(
        &dir.join(".opencode.json"),
        "mcp",
        MCP_SERVER_NAME,
        json!({
            "type": "remote",
            "url": format!("http://{addr}/mcp"),
            "headers": { "Authorization": format!("Bearer {{env:{CODEX_TOKEN_ENV_VAR}}}") },
            "enabled": true,
        }),
    )?;
    Ok(true)
}

/// Gemini CLI shares Claude Code's `mcpServers` key but names the URL field
/// `httpUrl` instead of `url`, and has no `type` discriminator. Written when
/// `.gemini/` is in the repository or `user` says this machine has it.
///
/// `.gemini/settings.json` is a project's shared Gemini settings, committed
/// as often as not, so the token is not written into it: Gemini CLI resolves
/// `$NAME` in its settings from the environment, and the entry names
/// [`CODEX_TOKEN_ENV_VAR`] as the Codex and OpenCode entries do.
#[cfg(feature = "digest")]
fn probe_and_write_gemini(dir: &Path, addr: &std::net::SocketAddr, user: bool) -> Result<bool> {
    if !dir.join(".gemini").is_dir() && !user {
        return Ok(false);
    }
    upsert_json_mcp_entry(
        &dir.join(".gemini").join("settings.json"),
        "mcpServers",
        MCP_SERVER_NAME,
        json!({
            "httpUrl": format!("http://{addr}/mcp"),
            "headers": { "Authorization": format!("Bearer ${CODEX_TOKEN_ENV_VAR}") },
        }),
    )?;
    Ok(true)
}

/// The env var the terminal clients read the bearer token from at their own
/// launch time. Codex's schema takes `bearer_token_env_var` (a variable
/// name), never a literal; OpenCode and Gemini CLI substitute environment
/// references in their config files. In all three the secret stays out of a
/// file that is probably committed, and the caller exports it before running
/// the client here — `init` prints the line to paste.
#[cfg(feature = "digest")]
const CODEX_TOKEN_ENV_VAR: &str = "DRSG_TOKEN";

/// The command to run before launching a terminal client that reads the
/// bearer from [`CODEX_TOKEN_ENV_VAR`]. It names [`print_token`] rather than
/// the token itself: `init`'s output lands in terminals, CI logs and agent
/// transcripts, and the secret belongs only in the gitignored file that holds
/// it. Through drsg rather than a `jq` filter, so the line needs nothing the
/// reader may not have installed, and says so itself when there is no token.
/// `--unhide` because the substitution consumes the token rather than showing
/// it; without the flag the command masks what it prints.
#[cfg(feature = "digest")]
fn token_export_hint(dir: &Path) -> String {
    if dir == Path::new(".") {
        return format!("export {CODEX_TOKEN_ENV_VAR}=$(drsg token --unhide)");
    }
    format!(
        "export {CODEX_TOKEN_ENV_VAR}=$(drsg token --unhide --dir {})",
        dir.display()
    )
}

/// Codex CLI's project-scoped MCP config, `.codex/config.toml`, is TOML —
/// parsed and re-emitted as a generic table (like the JSON upserts above,
/// this preserves every other *key* but not hand-written comments or
/// formatting). Written when `.codex/` is in the repository or `user` says
/// this machine has it. Note this does
/// **not** set `trust_level = "trusted"`: Codex treats that as a deliberate
/// user decision and ignores project-scoped MCP config for untrusted
/// projects, so the caller still has to trust the project themselves.
#[cfg(feature = "digest")]
fn probe_and_write_codex(dir: &Path, addr: &std::net::SocketAddr, user: bool) -> Result<bool> {
    let path = dir.join(".codex").join("config.toml");
    if !dir.join(".codex").is_dir() && !user {
        return Ok(false);
    }
    let mut root: toml::Value = match std::fs::read_to_string(&path) {
        // `from_str`, not `parse`: toml 1's `FromStr` reads one bare value, so
        // a document ends at its first table header.
        Ok(s) => toml::from_str(&s)
            .with_context(|| format!("{} exists but is not valid TOML", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            toml::Value::Table(Default::default())
        }
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let root_table = root
        .as_table_mut()
        .ok_or_else(|| anyhow!("{} does not contain a TOML table", path.display()))?;
    let mcp_servers = root_table
        .entry("mcp_servers")
        .or_insert_with(|| toml::Value::Table(Default::default()));
    let mcp_servers = mcp_servers
        .as_table_mut()
        .ok_or_else(|| anyhow!("{}'s 'mcp_servers' key is not a table", path.display()))?;
    let mut entry = toml::value::Table::new();
    entry.insert(
        "url".to_string(),
        toml::Value::String(format!("http://{addr}/mcp")),
    );
    entry.insert(
        "bearer_token_env_var".to_string(),
        toml::Value::String(CODEX_TOKEN_ENV_VAR.to_string()),
    );
    mcp_servers.insert(MCP_SERVER_NAME.to_string(), toml::Value::Table(entry));
    let rendered = toml::to_string_pretty(&root)?;
    create_parent(&path)?;
    std::fs::write(&path, rendered).with_context(|| format!("writing {}", path.display()))?;
    Ok(true)
}

/// The hook scripts `init` installs for Claude Code, carried in the binary
/// and written afresh on every `init` — a newer drsg brings newer hooks —
/// into the per-user data directory, never into the repository.
///
/// The MCP config tells an agent where the graph is; these tell it *when*
/// to use it. `drsg-shell-guard` is a `PreToolUse` hook on `Bash` that meets
/// an `rg`/`grep`/`cat`/`sed -n` on code with the verb that answers instead
/// (a leading `DRSG_RAW=<reason>` runs it anyway); `drsg-session-brief` is a
/// `SessionStart` hook that puts the same rule in the agent's context, where
/// it survives a resume, a clear and a compaction. Claude Code is the host
/// with hooks; the other hosts get the rule from the server's own MCP
/// instructions, which every host places in the system prompt.
#[cfg(feature = "digest")]
const CLAUDE_HOOKS: &[(&str, &str)] = &[
    (
        "drsg-shell-guard",
        include_str!("../hooks/drsg-shell-guard"),
    ),
    (
        "drsg-session-brief",
        include_str!("../hooks/drsg-session-brief"),
    ),
];

/// `$XDG_DATA_HOME/drsg/hooks`, or `~/.local/share/drsg/hooks` — beside the
/// plugin store.
#[cfg(feature = "digest")]
fn default_hooks_dir() -> Result<std::path::PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return Ok(std::path::PathBuf::from(xdg).join("drsg").join("hooks"));
    }
    let home = std::env::home_dir()
        .context("neither $XDG_DATA_HOME nor a home directory — set XDG_DATA_HOME")?;
    Ok(home.join(".local").join("share").join("drsg").join("hooks"))
}

/// Whether `$HOME` carries `marker` — the signal that this machine has the
/// tool at all, as distinct from this repository already carrying its config.
///
/// Each agent probe accepts either signal. The repository marker says "the
/// people working here use it"; this one says "whoever ran `init` does", and
/// a first `init` in a fresh checkout has only the second to go on. `exists`
/// rather than `is_dir` because one of the markers is a file.
#[cfg(feature = "digest")]
fn user_has(marker: &str) -> bool {
    std::env::home_dir().is_some_and(|h| h.join(marker).exists())
}

/// Claude Code's hooks, in the repository's `.claude/settings.local.json` —
/// the per-user, uncommitted settings file, so nothing lands in the tree a
/// team shares. Written when Claude Code shows itself: a `.claude/` in the
/// repository, or (`user_has_claude`) the user's own `~/.claude`. Idempotent:
/// an entry already pointing at a script of ours is repointed, not repeated.
///
/// `None` when no Claude Code was found. Otherwise the `.bak` files kept for
/// hooks whose installed body had been edited — a newer drsg still brings its
/// own hooks, but it no longer takes someone's tuned guard with it.
#[cfg(feature = "digest")]
fn probe_and_write_claude_hooks(
    dir: &Path,
    hooks_dir: &Path,
    user_has_claude: bool,
) -> Result<Option<Vec<std::path::PathBuf>>> {
    if !dir.join(".claude").is_dir() && !user_has_claude {
        return Ok(None);
    }
    std::fs::create_dir_all(hooks_dir)
        .with_context(|| format!("creating {}", hooks_dir.display()))?;
    let mut scripts = Vec::with_capacity(CLAUDE_HOOKS.len());
    let mut kept = Vec::new();
    for (name, body) in CLAUDE_HOOKS {
        let path = hooks_dir.join(name);
        if let Some(backup) = keep_edited_hook(&path, body)? {
            kept.push(backup);
        }
        write_executable(&path, body)?;
        scripts.push(path);
    }
    let settings_dir = dir.join(".claude");
    std::fs::create_dir_all(&settings_dir)
        .with_context(|| format!("creating {}", settings_dir.display()))?;
    let settings = settings_dir.join("settings.local.json");
    upsert_claude_hook(&settings, "PreToolUse", Some("Bash"), &scripts[0])?;
    upsert_claude_hook(&settings, "SessionStart", None, &scripts[1])?;
    Ok(Some(kept))
}

/// Copy an installed hook aside when it differs from the body about to
/// replace it, returning where it went. Nothing to keep — absent, or already
/// what we would write — is `None`, so re-running `init` cannot overwrite a
/// backup with the copy it made itself.
#[cfg(feature = "digest")]
fn keep_edited_hook(path: &Path, body: &str) -> Result<Option<std::path::PathBuf>> {
    let Ok(installed) = std::fs::read_to_string(path) else {
        return Ok(None);
    };
    if installed == body {
        return Ok(None);
    }
    let backup = path.with_extension("bak");
    std::fs::write(&backup, installed).with_context(|| format!("writing {}", backup.display()))?;
    Ok(Some(backup))
}

/// Write-then-rename, executable — a hook the host runs must never be seen
/// half-written.
#[cfg(feature = "digest")]
fn write_executable(path: &Path, body: &str) -> Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, body).with_context(|| format!("writing {}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))
            .with_context(|| format!("marking {} executable", tmp.display()))?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("moving {} into place", path.display()))
}

/// Upsert one hook command under `hooks.<event>` of a Claude Code settings
/// file. An entry whose command is exactly a path to a script of this name
/// is repointed (the data directory may have moved); otherwise one is added,
/// with `matcher` when the event takes one. Every other key is untouched,
/// and a file that is not there yet is created.
///
/// "Exactly a path": the whole command, no arguments, and its last path
/// component equal to the name — not merely ending in it. A team's own
/// `/x/my-drsg-shell-guard`, or a wrapper that runs our script with
/// arguments, is somebody else's hook and stays as it is.
#[cfg(feature = "digest")]
fn upsert_claude_hook(
    path: &Path,
    event: &str,
    matcher: Option<&str>,
    script: &Path,
) -> Result<()> {
    let mut root: Value = match std::fs::read_to_string(path) {
        Ok(s) => serde_json::from_str(&s)
            .with_context(|| format!("{} exists but is not valid JSON", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let obj = root
        .as_object_mut()
        .ok_or_else(|| anyhow!("{} does not contain a JSON object", path.display()))?;
    let hooks = obj
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| anyhow!("{}'s 'hooks' key is not an object", path.display()))?;
    let entries = hooks
        .entry(event)
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| anyhow!("{}'s 'hooks.{event}' is not a list", path.display()))?;
    let name = script
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let raw = script.display().to_string();
    let command = hook_command(script);
    let mut found = false;
    for entry in entries.iter_mut() {
        let Some(list) = entry.get_mut("hooks").and_then(Value::as_array_mut) else {
            continue;
        };
        for hook in list.iter_mut() {
            // Ours: exactly what this `init` writes for this project (quoted
            // when the path needs it), the unquoted path an earlier `init`
            // wrote, or a bare path to a script of this name anywhere — a
            // moved data directory. A project directory holding a space is
            // why the first two are not covered by the third.
            let ours = hook
                .get("command")
                .and_then(Value::as_str)
                .is_some_and(|c| c == command || c == raw || is_our_hook_command(c, &name));
            if ours {
                hook["command"] = Value::String(command.clone());
                found = true;
            }
        }
    }
    if !found {
        let mut entry = json!({ "hooks": [{ "type": "command", "command": command }] });
        if let Some(m) = matcher {
            entry["matcher"] = Value::String(m.to_string());
        }
        entries.push(entry);
    }
    let pretty = serde_json::to_string_pretty(&root)?;
    std::fs::write(path, pretty + "\n").with_context(|| format!("writing {}", path.display()))
}

/// The hook command that runs `script`: its path, single-quoted when it
/// holds whitespace. Claude Code hands the command to a shell, so an
/// unquoted `/home/me/My Project/.drsg/hooks/drsg-shell-guard` would run
/// `/home/me/My` — and never guard anything.
#[cfg(feature = "digest")]
fn hook_command(script: &Path) -> String {
    let raw = script.display().to_string();
    if raw.chars().any(char::is_whitespace) {
        format!("'{}'", raw.replace('\'', "'\\''"))
    } else {
        raw
    }
}

/// Whether `command` is one of our hook scripts by that exact file name — a
/// bare path (no arguments, no shell syntax) whose last component is `name`.
#[cfg(feature = "digest")]
fn is_our_hook_command(command: &str, name: &str) -> bool {
    let bare = command.trim();
    !bare.is_empty()
        && !bare.chars().any(char::is_whitespace)
        && Path::new(bare).file_name().and_then(|f| f.to_str()) == Some(name)
}

/// `drsg history` — a repository's history at a glance, or the commits that
/// changed one symbol or path.
///
/// The plane argument is forgiving in both directions: `myrepo` and
/// `myrepo_git` name the same repository, and the pair is derived from
/// whichever was given, because `myrepo` is what a reader has in mind and
/// `myrepo_git` is an implementation detail of where the digest put it. A
/// plane that holds no commits and has no `_git` beside it says so.
pub fn history(
    db: &Database,
    asked: dr_strange_mcp::HistoryReq,
    parsers: &dyn dr_strange_mcp::Parsers,
    out: &mut dyn Write,
) -> Result<()> {
    let (history, _) = dr_strange_core::touched::planes(db, &asked.plane)?;
    writeln!(out, "plane '{}':", history.name()?)?;
    // The CLI runs as the user whose files these are, so a plane's own
    // recorded root is readable — the same policy `recall` and `snippet` use
    // here, and the reason `exact` can read a declaration at all.
    let access = dr_strange_mcp::TreeAccess {
        plane_roots: true,
        ..Default::default()
    };
    let rendered = dr_strange_mcp::history_logic(db, access, parsers, asked)?;
    let text = rendered
        .as_str()
        .map_or_else(|| rendered.to_string(), str::to_string);
    write!(out, "{text}")?;
    Ok(())
}

/// What built a running thing, or what runs a commit.
pub fn deployed(
    db: &Database,
    asked: &dr_strange_core::ops::Asked<'_>,
    target: Option<&str>,
    out: &mut dyn Write,
) -> Result<()> {
    let (ops, history) = dr_strange_core::ops::planes(db, asked)?;
    write!(
        out,
        "{}",
        dr_strange_core::ops::deployed(&ops, history.as_ref(), target)?
    )?;
    Ok(())
}

// ---- planes --------------------------------------------------------------

pub fn plane_list(db: &Database, out: &mut dyn Write) -> Result<()> {
    for (id, name) in db.planes()? {
        writeln!(out, "{}\t{}", id.0, name)?;
    }
    Ok(())
}

pub fn plane_create(db: &Database, name: &str, out: &mut dyn Write) -> Result<()> {
    let handle = db.create_plane(name, Properties::new())?;
    writeln!(out, "created plane '{name}' (id {})", handle.id().0)?;
    Ok(())
}

pub fn plane_drop(db: &Database, name: &str, out: &mut dyn Write) -> Result<()> {
    let id = plane(db, name)?.id();
    db.drop_plane(id)?;
    writeln!(out, "dropped plane '{name}'")?;
    Ok(())
}

pub fn plane_show(db: &Database, name: &str, out: &mut dyn Write) -> Result<()> {
    let p = plane(db, name)?;
    let props = p.properties()?;
    let cat = p.catalog()?;
    writeln!(
        out,
        "plane '{name}': {} nodes, {} edges",
        cat.node_count, cat.edge_count
    )?;
    if !props.is_empty() {
        writeln!(out, "  properties: {}", jsonio::properties_to_json(&props))?;
    }
    for (label, stats) in &cat.labels {
        writeln!(out, "  label {label}: {} nodes", stats.count)?;
    }
    for (ty, stats) in &cat.edge_types {
        writeln!(out, "  edge {ty}: {} edges", stats.count)?;
    }
    Ok(())
}

// ---- get / query / catalog -----------------------------------------------

/// Resolves a node reference: `@key` looks up an external key, otherwise a
/// numeric id.
fn resolve_node(p: &PlaneHandle, reference: &str) -> Result<Option<NodeId>> {
    if let Some(key) = reference.strip_prefix('@') {
        Ok(p.node_by_key(key)?.map(|n| n.id))
    } else {
        let id: u64 = reference
            .parse()
            .with_context(|| format!("'{reference}' is not a node id or @external-key"))?;
        Ok(Some(NodeId(id)))
    }
}

pub fn get(db: &Database, plane_name: &str, reference: &str, out: &mut dyn Write) -> Result<()> {
    let p = plane(db, plane_name)?;
    let Some(id) = resolve_node(&p, reference)? else {
        bail!("no node with external key {reference}");
    };
    match p.node(id)? {
        Some(node) => writeln!(out, "{}", jsonio::node_to_json(&node))?,
        None => bail!("no node with id {}", id.0),
    }
    Ok(())
}

pub fn query(db: &Database, plane_name: &str, plan_json: &str, out: &mut dyn Write) -> Result<()> {
    let plan: LogicalPlan =
        serde_json::from_str(plan_json).context("parsing the query plan JSON")?;
    run_plan(plane(db, plane_name)?, plan, out)
}

/// Run a statement written in the query language (arch/00 §5): a read compiles
/// to a `LogicalPlan` and runs like the JSON `query` path; a write (`CREATE`, …)
/// is applied to the plane and its change-counts are reported. `embed` names an
/// embedding provider for a text `SEARCH … NEAR "…"`.
pub fn cypher(
    db: &Database,
    plane_name: &str,
    query: &str,
    embed: Option<&str>,
    param: &[String],
    out: &mut dyn Write,
) -> Result<()> {
    let params = parse_params(param)?;
    match parse_stmt(query, embed, &params)? {
        dr_strange_parser::Statement::Read(read) => {
            run_plan(pin(plane(db, plane_name)?, read.as_of)?, read.plan, out)?;
        }
        dr_strange_parser::Statement::Write(w) => {
            let p = plane(db, plane_name)?;
            let summary = w.apply(&p).map_err(|e| anyhow!("{e}"))?;
            writeln!(out, "{}", write_summary_line(&summary))?;
        }
    }
    // Only now, with the rows out or the write applied: a history is of what
    // ran. Failing to record one is not a reason to fail the query that did.
    if let Err(e) = db.record_query(plane_name, query, Database::DEFAULT_HISTORY) {
        tracing::debug!(error = %e, "could not record the query");
    }
    Ok(())
}

/// `drsg queries` — the queries that ran, newest first, or one of them whole.
///
/// Not `drsg history`, which is a repository's commits: this is the database's
/// own record of what was asked of it.
///
/// The listing is one entry per line (tab-separated, like `plane list`), so a
/// query written across several lines is folded onto one; `drsg queries <id>`
/// prints that one back exactly as it was written, which is what to pipe into
/// an editor or into `drsg cypher -`.
pub fn queries(
    db: &Database,
    id: Option<u64>,
    limit: Option<usize>,
    out: &mut dyn Write,
) -> Result<()> {
    if let Some(id) = id {
        let saved = db
            .recorded_query(id)?
            .ok_or_else(|| anyhow!("no query #{id} in the history"))?;
        writeln!(out, "{}", saved.query)?;
        return Ok(());
    }
    for r in db.query_history(limit.unwrap_or(Database::DEFAULT_HISTORY))? {
        writeln!(
            out,
            "{}\t{}\t{}\t{}",
            r.id,
            stamp(r.at),
            r.plane,
            one_line(&r.query)
        )?;
    }
    Ok(())
}

/// A query folded onto one line: runs of whitespace become single spaces, so
/// a multi-line query still occupies one row of a listing.
fn one_line(query: &str) -> String {
    query.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Epoch milliseconds as `YYYY-MM-DD hh:mm:ssZ`.
///
/// UTC, and spelled out rather than pulled from a date crate: the CLI has no
/// datetime dependency and one timestamp is not worth acquiring one.
fn stamp(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    let tod = secs.rem_euclid(86_400);
    let (h, min, s) = (tod / 3600, (tod / 60) % 60, tod % 60);
    format!("{y:04}-{m:02}-{d:02} {h:02}:{min:02}:{s:02}Z")
}

/// Days since 1970-01-01 → a proleptic Gregorian date. Howard Hinnant's
/// `civil_from_days`, the inverse of the parser's date-literal arithmetic.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// A human-readable one-liner of a write's effect — the non-zero counts.
fn write_summary_line(s: &dr_strange_parser::WriteSummary) -> String {
    let mut parts = Vec::new();
    for (n, label) in [
        (s.nodes_created, "nodes created"),
        (s.edges_created, "edges created"),
        (s.props_set, "props set"),
        (s.labels_set, "labels set"),
        (s.nodes_deleted, "nodes deleted"),
        (s.edges_deleted, "edges deleted"),
    ] {
        if n > 0 {
            parts.push(format!("{n} {label}"));
        }
    }
    if parts.is_empty() {
        "no changes".to_string()
    } else {
        parts.join(", ")
    }
}

/// Build the `$param` map from `name=<json>` CLI args.
fn parse_params(param: &[String]) -> Result<dr_strange_parser::Params> {
    let mut params = dr_strange_parser::Params::new();
    for kv in param {
        let (k, v) = kv
            .split_once('=')
            .ok_or_else(|| anyhow!("--param must be NAME=<json>, got `{kv}`"))?;
        let json: Value = serde_json::from_str(v)
            .with_context(|| format!("--param `{k}`: value must be JSON"))?;
        let pv = jsonio::json_to_value(&json).map_err(|e| anyhow!("--param `{k}`: {e}"))?;
        params.insert(k.to_string(), pv);
    }
    Ok(params)
}

/// The plane a digest lands in when `--plane` is not given: the source
/// directory's own name, so `drsg digest` in a checkout writes a plane named
/// after the repo. Anything that doesn't yield one — a URL, a bare file, a
/// nameless path like `/` — stays `startup`.
#[cfg(feature = "digest")]
pub fn default_plane(source: &str) -> String {
    std::fs::canonicalize(source)
        .ok()
        .filter(|p| p.is_dir())
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "startup".to_string())
}

// ---- serve watch (ROADMAP §11) -------------------------------------------

/// How often the watcher asks the repository where HEAD is. Commits are
/// human-paced; two seconds is invisible latency and negligible cost.
#[cfg(feature = "digest")]
const WATCH_POLL: std::time::Duration = std::time::Duration::from_secs(2);

/// The run id stamped on facts parsed before the repository has a commit.
/// `_run` is free text, and saying "working-tree" is more honest than a
/// commit-shaped placeholder nothing could ever resolve.
#[cfg(feature = "digest")]
const UNBORN_RUN_ID: &str = "working-tree";

/// A number that changes when any ref does — so `git tag v1` on the commit
/// already folded, which moves no HEAD, still reaches the history plane.
///
/// Metadata only: the refs are *stated* by the filesystem, so a tick costs a
/// directory walk and a `stat` per ref and runs no git. That is what makes
/// this affordable at all — asking git would double the subprocess the poll
/// already spawns for HEAD, which is why this was left open. Git writes a ref
/// by renaming a fresh temp file over it, so size and mtime move together with
/// the content; `packed-refs` is one file and counted the same way. Deleting a
/// ref and recreating it at the same sha inside one mtime tick is the gap, and
/// it describes a plane that is already correct.
#[cfg(feature = "digest")]
fn refs_fingerprint(git_dir: &Path) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut facts: Vec<(String, u64, std::time::SystemTime)> = Vec::new();
    let mut note = |path: &Path, name: String| {
        if let Ok(m) = std::fs::metadata(path)
            && m.is_file()
        {
            facts.push((name, m.len(), m.modified().unwrap_or(std::time::UNIX_EPOCH)));
        }
    };
    note(&git_dir.join("packed-refs"), "packed-refs".into());
    // Loose refs win over packed ones, so both have to be seen. Depth is
    // whatever the repository uses (`refs/remotes/origin/main` is three).
    let mut dirs = vec![git_dir.join("refs")];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let path = e.path();
            match path.is_dir() {
                true => dirs.push(path),
                false => {
                    let name = path.strip_prefix(git_dir).unwrap_or(&path);
                    note(&path, name.display().to_string())
                }
            }
        }
    }
    // Sorted: a directory walk has no guaranteed order, and an unordered hash
    // would change on its own and refold history for nothing.
    facts.sort();
    let mut h = DefaultHasher::new();
    facts.hash(&mut h);
    h.finish()
}

/// Plane properties recording what the graph reflects: the commit the last
/// digest or fold left it at, and the directory the facts were parsed from.
/// Together they answer "is the graph in sync with the repository?" — and
/// which basis its `file` props are relative to.
#[cfg(feature = "digest")]
pub use dr_strange_core::compact::{SYNC_COMMIT_PROP, SYNC_ROOT_PROP};
/// How far the working tree had drifted from that commit (issue #38).
#[cfg(feature = "digest")]
pub const SYNC_MODIFIED_PROP: &str = "synced_modified";
#[cfg(feature = "digest")]
pub const SYNC_UNTRACKED_PROP: &str = "synced_untracked";

/// How far the working tree had drifted from the commit when it was parsed.
///
/// Counted as git counts it, which is the right basis for the question this
/// answers: a modified file was read in its modified form, so the graph holds
/// something that commit does not.
#[cfg(feature = "digest")]
struct Drift {
    modified: i64,
    untracked: i64,
}

/// `git status`'s view of the tree, or `None` outside a repository.
#[cfg(feature = "digest")]
fn working_tree_drift(dir: &Path) -> Option<Drift> {
    // `-z` because paths are data; `--porcelain=v1` because the format is
    // documented stable and this parses it.
    let out = git(dir, &["status", "--porcelain=v1", "-z"]).ok()?;
    let mut drift = Drift {
        modified: 0,
        untracked: 0,
    };
    for entry in out.split(|b| *b == 0) {
        // `XY <path>`: two status letters, a space, then the path.
        if entry.len() < 3 {
            continue;
        }
        match &entry[..2] {
            b"??" => drift.untracked += 1,
            // Anything else git reported is a tracked path that differs from
            // HEAD, staged or not.
            _ => drift.modified += 1,
        }
    }
    Some(drift)
}

/// Stamp the plane with the commit it was parsed at, the parse basis, and how
/// far the working tree had drifted from that commit. A quiet no-op outside a
/// git repository — there is no commit to speak of.
///
/// The drift is the point (issue #38). The facts come from the *working tree*,
/// so a plane can name a commit and hold a symbol from a file that commit never
/// contained; recording the drift is what lets every reader say so instead of
/// implying the two agree.
#[cfg(feature = "digest")]
fn record_sync_point(db: &Database, plane_name: &str, dir: &Path) -> Result<()> {
    let Ok(head) = git_head(dir) else {
        return Ok(());
    };
    let root = dir
        .canonicalize()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| dir.display().to_string());
    stamp_sync_point(db, plane_name, &head, &root, dir)?;
    // The ops plane beside it, when the tree left one. It is reconciled from
    // the same tree in the same pass, so it is at the same commit — and a
    // reader of `<name>_ops` that cannot see one has no way to tell how old
    // those manifests are. Unlike the plugin stamp, this moves on every fold,
    // because every fold does re-read the manifests.
    let ops = dr_strange_core::compact::ops_plane_name(plane_name);
    if db.plane(&ops).is_ok() {
        stamp_sync_point(db, &ops, &head, &root, dir)?;
    }
    Ok(())
}

/// Write one plane's sync point: the commit, the drift, and the directory.
#[cfg(feature = "digest")]
fn stamp_sync_point(
    db: &Database,
    plane_name: &str,
    head: &str,
    root: &str,
    dir: &Path,
) -> Result<()> {
    let plane = db.plane(plane_name)?;
    let mut props = plane.properties()?;
    props.insert(
        SYNC_COMMIT_PROP.into(),
        // Not "the commit the plane reflects": the parse read the working tree,
        // which that commit may not match. The drift below is how far.
        PropDesc::described(
            "commit HEAD was at when these facts were parsed",
            PropValue::Str(head.to_string()),
        ),
    );
    // Always written, both of them, so a plane that does not carry them is one
    // an older drsg wrote — unknown drift rather than a clean tree.
    if let Some(drift) = working_tree_drift(dir) {
        props.insert(
            SYNC_MODIFIED_PROP.into(),
            PropDesc::described(
                "tracked files differing from that commit when parsed",
                PropValue::Int(drift.modified),
            ),
        );
        props.insert(
            SYNC_UNTRACKED_PROP.into(),
            PropDesc::described(
                "untracked files present when parsed",
                PropValue::Int(drift.untracked),
            ),
        );
    }
    props.insert(
        SYNC_ROOT_PROP.into(),
        PropDesc::described(
            "directory the facts were parsed from",
            PropValue::Str(root.to_string()),
        ),
    );
    plane.set_properties(props)?;
    Ok(())
}

/// Account for the walk `serve watch` is about to do, before it is spawned.
///
/// Here rather than in the child because the child's stdout goes to /dev/null:
/// this is the only place an operator can be told that most of their tree was
/// withheld (issue #36), or that untracked files are being left out (#38).
#[cfg(feature = "digest")]
fn report_planned_walk(
    dir: &Path,
    ignore_files: Option<&str>,
    tracked_only: bool,
    verbose: Verbosity,
    out: &mut dyn Write,
) -> Result<()> {
    let mut policy = dr_strange_llm::IgnorePolicy::from_names(
        &ignore_files
            .unwrap_or("gitignore")
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>(),
    )?;
    policy.tracked_only = tracked_only;
    let walked = dr_strange_llm::LocalFiles::with_policy(dir, policy)?.report()?;
    report_files(&walked, None, None, verbose, out)
}

/// The recorded sync point, if any: `(commit, root)`.
#[cfg(feature = "digest")]
fn recorded_sync_point(db: &Database, plane_name: &str) -> (Option<String>, Option<String>) {
    let Ok(plane) = db.plane(plane_name) else {
        return (None, None);
    };
    let Ok(props) = plane.properties() else {
        return (None, None);
    };
    let get = |k: &str| match props.get(k).map(|d| &d.value) {
        Some(PropValue::Str(v)) => Some(v.clone()),
        _ => None,
    };
    (get(SYNC_COMMIT_PROP), get(SYNC_ROOT_PROP))
}

/// The database a watcher writes to, and who owns it.
///
/// The server's own database outlives every watcher, so that one holds it. A
/// mounted database belongs to the mount table instead: this watcher borrows
/// it, so `unmount` frees the store's lock when it drops the mount rather
/// than when a sleeping thread next wakes.
#[cfg(feature = "digest")]
pub enum WatchedDb {
    /// The server's own database, held for as long as the process runs.
    Held(std::sync::Arc<Database>),
    /// A mounted one, owned by the mount table that served it.
    Borrowed(std::sync::Weak<Database>),
}

#[cfg(feature = "digest")]
impl WatchedDb {
    /// A handle to write through, or `None` once a mounted database has been
    /// unmounted.
    fn get(&self) -> Option<std::sync::Arc<Database>> {
        match self {
            Self::Held(db) => Some(db.clone()),
            Self::Borrowed(db) => db.upgrade(),
        }
    }
}

/// The entry `drsg serve watch` hands to the server's `on_start` hook: run
/// the loop forever, and if it stops, say why — the server stays up either
/// way, and a watcher that died silently would just look like a quiet repo.
#[cfg(feature = "digest")]
#[allow(clippy::too_many_arguments)]
pub fn watch(
    db: WatchedDb,
    tree: WatchTree,
    plane_name: String,
    plugin_config: dr_strange_llm::PluginConfig,
    embed: Option<(String, Option<String>, Option<String>)>,
    force: bool,
    git: bool,
) {
    let tree = TreeRead {
        dir: &tree.dir,
        policy: &tree.policy,
        code_only: tree.code_only,
    };
    if let Err(e) = watch_loop(&db, tree, &plane_name, &plugin_config, embed, force, git) {
        tracing::error!(error = format!("{e:#}"), "repository watch stopped");
    }
}

#[cfg(feature = "digest")]
#[allow(clippy::too_many_arguments)]
/// The embedder a watched plane re-vectorizes through, if it has one.
///
/// The server's embed config keeps a watched plane searchable: after a fold
/// changes facts, the changed nodes re-embed (`_embedded_from` makes that pass
/// incremental). No config, or a provider that cannot be built (a missing
/// key), degrades to facts-only — said once here rather than once per fold.
fn watch_embedder(
    embed: Option<&(String, Option<String>, Option<String>)>,
) -> Option<Box<dyn dr_strange_llm::Embedder>> {
    let (provider, model, key_env) = embed?;
    match dr_strange_llm::build_provider(provider, model.as_deref(), None, key_env.as_deref(), true)
    {
        Ok(e) => Some(Box::new(e) as Box<dyn dr_strange_llm::Embedder>),
        Err(e) => {
            tracing::warn!(
                error = format!("{e:#}"),
                "embed provider unavailable — folds will update facts only"
            );
            None
        }
    }
}

/// Compare the installed plugins against the set this plane was built under and
/// record the answer on the plane (issue #39).
///
/// Called at startup and after each fold, which is what a warning needs to be
/// worth reading: a plugin installed while the server runs shows up on the next
/// commit, and one installed while it was down shows up when it comes back.
///
/// Best-effort. A failure here would be a warning about a warning, and the graph
/// is no less usable for the note being absent.
#[cfg(feature = "digest")]
fn note_plugin_drift(db: &Database, plane_name: &str, live: &mut dr_strange_llm::LivePlugins) {
    let installed = match live.current() {
        Ok(plugins) => plugins.manifests(),
        Err(e) => {
            tracing::debug!(
                error = format!("{e:#}"),
                "could not load plugins to check the plane against"
            );
            return;
        }
    };
    if let Err(e) = dr_strange_llm::note_plugin_drift(db, plane_name, &installed) {
        tracing::debug!(
            error = format!("{e:#}"),
            "could not record the plugin comparison"
        );
    }
}

/// Where to start folding from, for a plane that is neither brand-new nor
/// being rebuilt: the plane says which commit it reflects, and that answer
/// decides whether there is a gap to close.
#[cfg(feature = "digest")]
fn catch_up_from(
    db: &Database,
    dir: &Path,
    plane_name: &str,
    root: &str,
    head: String,
) -> Result<String> {
    if db.plane(plane_name).is_err() {
        db.create_plane(plane_name, Properties::new())?;
        tracing::info!(plane = plane_name, "created plane");
    }
    let (rec_commit, rec_root) = recorded_sync_point(db, plane_name);
    if let Some(r) = &rec_root
        && r != root
    {
        tracing::warn!(
            plane_root = %r,
            watch_root = %root,
            "the plane was parsed from a different directory — file \
             attribution will not line up; `--force` (or a re-digest \
             from this directory) puts them on one basis"
        );
    }
    match rec_commit {
        Some(rec) if rec == head => {
            tracing::info!(commit = %&rec[..12.min(rec.len())], "graph and repository are in sync");
        }
        Some(rec) if commit_known(dir, &rec) => {
            tracing::info!(
                from = %&rec[..12.min(rec.len())],
                to = %&head[..12.min(head.len())],
                "graph is behind the repository — catching up"
            );
            // The ordinary fold covers the gap: start from the recorded commit
            // and let the first poll diff it against HEAD.
            return Ok(rec);
        }
        Some(rec) => {
            tracing::warn!(
                recorded = %&rec[..12.min(rec.len())],
                "the plane's sync point is unknown to this repository \
                 (rewritten history, or another repo) — folding forward \
                 from the current HEAD; `--force` re-establishes exact sync"
            );
        }
        None => {
            tracing::warn!(
                "the plane records no sync point, so graph and repository \
                 cannot be compared — folding forward from the current \
                 HEAD; a digest of this directory (or `--force`) \
                 establishes one"
            );
        }
    }
    Ok(head)
}

/// Fold however far HEAD moved — several commits, a rebase, a branch switch —
/// as one delta. What matters is the file set between the two states.
///
/// Answers whether anything the plane holds actually changed, which is what
/// decides if a re-vectorize is worth its provider call.
#[allow(clippy::too_many_arguments)]
#[cfg(feature = "digest")]
fn fold_one_move(
    db: &Database,
    tree: TreeRead<'_>,
    plane_name: &str,
    live: &mut dr_strange_llm::LivePlugins,
    source: &str,
    git: bool,
    head: &str,
    now: &str,
) -> Result<bool> {
    let delta = git_changes(tree.dir, head, now)?;
    let touches_code = !(delta.changed.is_empty() && delta.deleted.is_empty());
    if !touches_code && !git {
        return Ok(false);
    }
    // From memory unless the store changed since the last load.
    let plugins = live.current()?;
    // History first, and regardless of the delta: a commit is a fact about the
    // repository even when it touched no file the code plane holds — an empty
    // commit, or one that moved only something ignored, still moved a branch.
    if git {
        fold_history(db, tree.dir, plane_name, plugins, "commit");
    }
    if !touches_code {
        return Ok(false);
    }
    let host = tree.host()?;
    let claimed = dr_strange_llm::ClaimedOnly::new(&host, None, plugins);
    let routed: &dyn dr_strange_llm::Host = if tree.code_only { &claimed } else { &host };
    let stats = dr_strange_llm::sync_paths(db, plane_name, routed, &delta, plugins, source, now)?;
    // After the fold, because this fold is exactly the event that leaves a plane
    // half-parsed by two plugin sets: the files this commit touched got the new
    // set, the rest still have the old one (issue #39).
    if let Err(e) = dr_strange_llm::note_plugin_drift(db, plane_name, &plugins.manifests()) {
        tracing::debug!(
            error = format!("{e:#}"),
            "could not record the plugin comparison"
        );
    }
    tracing::info!(
        commit = %&now[..12.min(now.len())],
        changed = delta.changed.len(),
        deleted = delta.deleted.len(),
        nodes_loaded = stats.nodes_loaded,
        nodes_patched = stats.nodes_patched,
        nodes_deleted = stats.nodes_deleted,
        edges_written = stats.edges_written,
        edges_deleted = stats.edges_deleted,
        edges_reattached = stats.edges_reattached,
        edges_dropped = stats.edges_dropped,
        prose_skipped_chars = stats.prose_chars,
        "commit folded into the graph"
    );
    for note in &stats.notes {
        tracing::info!(note, "sync note");
    }
    Ok(stats.nodes_loaded + stats.nodes_patched + stats.nodes_deleted > 0)
}

#[cfg(feature = "digest")]
fn watch_loop(
    held: &WatchedDb,
    tree: TreeRead<'_>,
    plane_name: &str,
    plugin_config: &dr_strange_llm::PluginConfig,
    embed: Option<(String, Option<String>, Option<String>)>,
    force: bool,
    git: bool,
) -> Result<()> {
    // The server's embed config, when it has one, keeps a watched plane
    // searchable: after a fold changes facts, the changed nodes re-embed
    // (`_embedded_from` makes that pass incremental). No config, or a
    // provider that cannot be built (missing key), degrades to facts-only —
    // said once here, not per fold.
    let embedder = watch_embedder(embed.as_ref());
    let revectorize = |db: &Database, why: &str| {
        let Some(e) = embedder.as_deref() else {
            return;
        };
        match dr_strange_llm::vectorize_plane(db, plane_name, e, dr_strange_core::Metric::Cosine) {
            Ok(v) if v.embedded > 0 => tracing::info!(
                embedded = v.embedded,
                current = v.current,
                tokens = v.tokens,
                why,
                "re-vectorized changed nodes"
            ),
            Ok(_) => {}
            Err(e) => tracing::warn!(
                error = format!("{e:#}"),
                "re-vectorizing after the fold failed; facts are current, vectors lag"
            ),
        }
    };
    let root = tree
        .dir
        .canonicalize()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| tree.dir.display().to_string());
    let source = tree
        .dir
        .canonicalize()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| tree.dir.display().to_string());

    // The plugins, loaded once and kept: every fold below asks `live` for
    // them, and it reloads only when the store changed — so a `drsg plugin
    // install` between commits is still picked up without a restart, but a
    // commit no longer pays for a load.
    let mut live = dr_strange_llm::LivePlugins::new(plugin_config.clone());

    // The startup phase's handle, dropped before the poll loop begins: from
    // there on a handle is taken per fold, so a mounted database is held only
    // while something is actually written to it.
    let Some(strong) = held.get() else {
        return Ok(());
    };
    let db = &*strong;

    // Where to start folding from — and, when the repository cannot say,
    // what to do instead of giving up. A brand-new project has no commit to
    // anchor on: `git rev-parse HEAD` fails both in a repository whose first
    // commit is still unborn and in a directory that is not a repository at
    // all. Neither is a reason to leave the tree unparsed.
    let (mut head, bootstrapped) = match git_head(tree.dir) {
        Ok(head) => (head, false),
        Err(e) => {
            match bootstrap_unborn(db, tree, plane_name, &mut live, &source, &e, &revectorize)? {
                Some(first) => (first, true),
                // Not a repository: the plane is built and current as of the
                // scan, but no commit will ever arrive to fold into it.
                None => return Ok(()),
            }
        }
    };

    if bootstrapped {
        // `bootstrap_unborn` already rebuilt the plane on this commit and
        // recorded the sync point — there is no staleness left for `--force`
        // to clear, and nothing to catch up on.
    } else if force {
        // Rebuild before serving anything stale: drop, re-create, fold the
        // whole tree as one delta. Facts only — embeddings return on the next
        // real digest.
        tracing::info!(
            plane = plane_name,
            "--force: rebuilding the plane from the tree"
        );
        let stats = rebuild_from_tree(db, tree, plane_name, live.current()?, &source, &head)?;
        record_sync_point(db, plane_name, tree.dir)?;
        tracing::info!(
            commit = %&head[..12.min(head.len())],
            nodes_loaded = stats.nodes_loaded,
            edges_written = stats.edges_written,
            prose_skipped_chars = stats.prose_chars,
            "plane rebuilt"
        );
        revectorize(db, "--force rebuild");
    } else {
        head = catch_up_from(db, tree.dir, plane_name, &root, head)?;
    }
    // History, once, before serving: a plane bootstrapped by `drsg init` has
    // never seen a digest, so this is where it first gains one.
    if git {
        match live.current() {
            Ok(plugins) => fold_history(db, tree.dir, plane_name, plugins, "startup"),
            Err(e) => tracing::warn!(
                error = format!("{e:#}"),
                "loading plugins for the history plane failed"
            ),
        }
    }

    settle_runs(db, plane_name, tree.dir);
    // Before serving, so an agent's first question already carries the note if
    // a plugin landed while this server was down.
    note_plugin_drift(db, plane_name, &mut live);
    drop(strong);

    tracing::info!(
        tree.dir = %tree.dir.display(),
        plane = plane_name,
        head = %head,
        history = git,
        "watching repository — each commit folds into the graph, and a \
         commit or a ref that moves without one into the history plane"
    );
    poll_commits(
        held,
        tree,
        plane_name,
        &mut live,
        &source,
        git,
        head,
        &revectorize,
    )
}

/// Wake on every HEAD move and fold it, forever.
///
/// A fold that fails advances the in-memory cursor so polling continues, but
/// leaves the recorded sync point behind — so a restart retries exactly the
/// gap that failed rather than skipping it.
#[allow(clippy::too_many_arguments)]
#[cfg(feature = "digest")]
fn poll_commits(
    held: &WatchedDb,
    tree: TreeRead<'_>,
    plane_name: &str,
    live: &mut dr_strange_llm::LivePlugins,
    source: &str,
    git: bool,
    mut head: String,
    revectorize: &dyn Fn(&Database, &str),
) -> Result<()> {
    // Only when history is being followed at all: with no `git` plugin there
    // is no plane for a ref to reach, so the walk is never made.
    let refs_dir = match git {
        true => match dr_strange_llm::git_dir(tree.dir) {
            dr_strange_llm::GitDir::Here(d) => Some(d),
            _ => None,
        },
        false => None,
    };
    let mut refs_seen = refs_dir.as_deref().map(refs_fingerprint);
    loop {
        std::thread::sleep(WATCH_POLL);
        // Taken per tick and never held across the sleep: a mounted database
        // is the mount table's, and unmounting it frees the store at once.
        let Some(strong) = held.get() else {
            tracing::info!(
                plane = plane_name,
                "the database this watcher folded into is no longer served — stopping"
            );
            return Ok(());
        };
        let db = &*strong;
        let now = match git_head(tree.dir) {
            Ok(h) => h,
            Err(e) => {
                tracing::warn!(error = format!("{e:#}"), "reading HEAD failed; will retry");
                continue;
            }
        };
        if now == head {
            // HEAD is where it was, but a ref may still have moved — a tag, or
            // a branch created or deleted on a commit already folded. History
            // only: no file changed, so the code plane has nothing to do.
            if let (Some(dir), Some(seen)) = (refs_dir.as_deref(), refs_seen) {
                let fresh = refs_fingerprint(dir);
                if fresh != seen {
                    refs_seen = Some(fresh);
                    match live.current() {
                        Ok(plugins) => fold_history(db, tree.dir, plane_name, plugins, "ref moved"),
                        Err(e) => tracing::warn!(
                            error = format!("{e:#}"),
                            "a ref moved but the plugin set could not be read; will retry"
                        ),
                    }
                }
            }
            continue;
        }
        match fold_one_move(db, tree, plane_name, live, source, git, &head, &now) {
            Ok(changed) => {
                // The plane now reflects `now`; say so durably, so the next
                // start knows where to catch up from.
                if let Err(e) = record_sync_point(db, plane_name, tree.dir) {
                    tracing::warn!(error = format!("{e:#}"), "recording the sync point failed");
                }
                if changed {
                    revectorize(db, "commit fold");
                }
                settle_runs(db, plane_name, tree.dir);
                // Folds are commit-paced, so keeping the sidecars fresh here
                // is cheap — and a hard kill then costs the next boot nothing.
                db.save_sidecars();
            }
            Err(e) => {
                tracing::warn!(
                    error = format!("{e:#}"),
                    from = %head, to = %now,
                    "folding the commit failed; watching continues from the new HEAD"
                );
            }
        }
        head = now;
        // The commit moved a branch, so these refs are current as of this
        // fold. Re-read rather than left stale, which would spend the next
        // tick refolding history that is already there.
        refs_seen = refs_dir.as_deref().map(refs_fingerprint);
    }
}

/// Bring `<plane>_git` up to date with the repository — commits, branches,
/// tags and rebases, facts only.
///
/// Logged rather than returned, and never fatal: the code plane is what a
/// watcher exists to keep current, and a history read that failed is not a
/// reason to stop following commits. A repository with no `git` plugin
/// installed is silent — [`route_repository`](dr_strange_llm::route_repository)
/// says so by returning nothing, and a warning per commit would be noise
/// about a choice the operator already made.
#[cfg(feature = "digest")]
fn fold_history(
    db: &Database,
    dir: &Path,
    plane_name: &str,
    plugins: &dr_strange_llm::Plugins,
    why: &str,
) {
    let plane = dr_strange_llm::git_plane_name(plane_name);
    let done = (|| -> Result<Option<dr_strange_llm::GitWriteStats>> {
        let Some(facts) = dr_strange_llm::route_repository(dir, plugins)? else {
            return Ok(None);
        };
        if db.plane(&plane).is_err() {
            db.create_plane(&plane, Properties::new())?;
            tracing::info!(plane = %plane, "created the history plane");
        }
        Ok(Some(dr_strange_llm::write_history(db, &plane, &facts)?))
    })();
    match done {
        // Nothing written is the ordinary state between commits that add no
        // history — said at debug, not info, so a quiet repository stays quiet.
        Ok(Some(stats)) if stats.nodes_created + stats.nodes_patched == 0 => {
            tracing::debug!(plane = %plane, why, "history already current")
        }
        Ok(Some(stats)) => tracing::info!(
            plane = %plane,
            why,
            nodes_created = stats.nodes_created,
            nodes_patched = stats.nodes_patched,
            edges_written = stats.edges_created,
            edges_deleted = stats.edges_deleted,
            "history folded"
        ),
        Ok(None) => {}
        Err(e) => tracing::warn!(
            error = format!("{e:#}"),
            plane = %plane,
            "reading the repository's history failed; the code plane is unaffected"
        ),
    }
}

/// Drop the plane and rebuild it from `dir`'s working tree as one delta,
/// stamping every fact with `run_id`. Facts only — embeddings are the
/// caller's to refresh.
#[cfg(feature = "digest")]
fn rebuild_from_tree(
    db: &Database,
    tree: TreeRead<'_>,
    plane_name: &str,
    plugins: &dr_strange_llm::Plugins,
    source: &str,
    run_id: &str,
) -> Result<dr_strange_llm::SyncStats> {
    let host = tree.host()?;
    let claimed = dr_strange_llm::ClaimedOnly::new(&host, None, plugins);
    let routed: &dyn dr_strange_llm::Host = if tree.code_only { &claimed } else { &host };
    // Through tracing rather than the `-v` report: this runs in the server,
    // whose stdout `init` sends to /dev/null, and whose levels already decide
    // what an operator sees. The walk is the whole tree here, so the account is
    // worth its second pass (issue #36).
    trace_walk(&host, tree.dir);
    dr_strange_llm::resync(db, plane_name, routed, plugins, source, run_id)
}

/// Start watching a directory that has no HEAD to anchor on.
///
/// The plane is built from the working tree straight away, so a brand-new
/// project is queryable the moment `drsg init` returns rather than only
/// after its first commit. What happens next depends on why HEAD was
/// missing: an unborn repository gets waited on, and the plane is rebuilt on
/// its first commit (the tree can have moved on in between, and only a real
/// commit can be recorded as a sync point) — that commit comes back as
/// `Some`. A directory that is not a repository at all has no second act:
/// `None` says so, and the caller stops watching.
#[cfg(feature = "digest")]
fn bootstrap_unborn(
    db: &Database,
    tree: TreeRead<'_>,
    plane_name: &str,
    live: &mut dr_strange_llm::LivePlugins,
    source: &str,
    why: &anyhow::Error,
    revectorize: &dyn Fn(&Database, &str),
) -> Result<Option<String>> {
    let is_repo = is_git_repo(tree.dir);
    tracing::info!(
        tree.dir = %tree.dir.display(),
        plane = plane_name,
        reason = format!("{why:#}"),
        "no commit to anchor on — building the plane from the working tree"
    );
    let stats = rebuild_from_tree(db, tree, plane_name, live.current()?, source, UNBORN_RUN_ID)?;
    tracing::info!(
        nodes_loaded = stats.nodes_loaded,
        edges_written = stats.edges_written,
        prose_skipped_chars = stats.prose_chars,
        "plane built from the working tree — no sync point until a commit exists"
    );
    revectorize(db, "working-tree scan");

    if !is_repo {
        tracing::warn!(
            tree.dir = %tree.dir.display(),
            "not a git repository — the plane reflects this scan and nothing will fold into it; `git init` here and restart `drsg serve watch` to follow commits"
        );
        return Ok(None);
    }

    tracing::info!("waiting for this repository's first commit");
    let first = loop {
        std::thread::sleep(WATCH_POLL);
        if let Ok(head) = git_head(tree.dir) {
            break head;
        }
    };
    // Rebuild rather than fold: there is no earlier commit to diff the first
    // one against, and the tree may have changed since the scan above.
    let stats = rebuild_from_tree(db, tree, plane_name, live.current()?, source, &first)?;
    record_sync_point(db, plane_name, tree.dir)?;
    tracing::info!(
        commit = %&first[..12.min(first.len())],
        nodes_loaded = stats.nodes_loaded,
        edges_written = stats.edges_written,
        prose_skipped_chars = stats.prose_chars,
        "first commit — plane rebuilt on it"
    );
    revectorize(db, "first commit");
    Ok(Some(first))
}

#[cfg(feature = "digest")]
fn git(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .context("running git — `serve watch` needs it on PATH")?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out.stdout)
}

/// Whether `dir` is inside a git repository at all — the question that
/// separates "no commit *yet*" from "no commits ever": an unborn HEAD and a
/// plain directory both fail `rev-parse HEAD`, but only the first is worth
/// waiting on.
#[cfg(feature = "digest")]
fn is_git_repo(dir: &Path) -> bool {
    git(dir, &["rev-parse", "--git-dir"]).is_ok()
}

/// Whether `sha` names a commit this repository knows.
#[cfg(feature = "digest")]
fn commit_known(dir: &Path, sha: &str) -> bool {
    git(dir, &["cat-file", "-e", &format!("{sha}^{{commit}}")]).is_ok()
}

#[cfg(feature = "digest")]
fn git_head(dir: &Path) -> Result<String> {
    let out = git(dir, &["rev-parse", "HEAD"])?;
    Ok(String::from_utf8(out)?.trim().to_string())
}

/// The files between two commits, rename-aware: `(changed, deleted)`, where
/// changed paths' current content should be believed and deleted ones no
/// longer exist (a rename contributes one of each).
#[cfg(feature = "digest")]
fn git_changes(dir: &Path, old: &str, new: &str) -> Result<dr_strange_llm::CommitDelta> {
    // `-z` because paths are data: NUL separators cannot collide with them.
    // `--relative` because the watched directory may be a subdirectory of the
    // repository: paths must be relative to what the host serves (and files
    // outside the watched directory are rightly excluded).
    let out = git(
        dir,
        &["diff", "--relative", "--name-status", "-M", "-z", old, new],
    )?;
    let (changed, deleted) = parse_name_status(&out);
    Ok(dr_strange_llm::CommitDelta { changed, deleted })
}

/// Parse `git diff --name-status -z` output. Statuses carry one path, except
/// renames/copies which carry two (source, then destination).
#[cfg(feature = "digest")]
fn parse_name_status(raw: &[u8]) -> (Vec<String>, Vec<String>) {
    let mut fields = raw
        .split(|b| *b == 0)
        .filter(|f| !f.is_empty())
        .map(|f| String::from_utf8_lossy(f).into_owned());
    let (mut changed, mut deleted) = (Vec::new(), Vec::new());
    while let Some(status) = fields.next() {
        let Some(path) = fields.next() else { break };
        match status.chars().next() {
            Some('D') => deleted.push(path),
            Some('R') | Some('C') => {
                let Some(target) = fields.next() else { break };
                // The source of a copy still exists; a rename's does not.
                if status.starts_with('R') {
                    deleted.push(path);
                }
                changed.push(target);
            }
            // A/M/T and anything exotic: believe the file's current content.
            _ => changed.push(path),
        }
    }
    (changed, deleted)
}

/// Parse a statement, embedding a text `SEARCH … NEAR "…"` when an `embed`
/// provider is given, and resolving `$name` placeholders from `params`.
/// Embedding lives behind the `digest` feature (which pulls in dr-strange-llm);
/// everything else parses without it.
#[cfg(feature = "digest")]
fn parse_stmt(
    query: &str,
    embed: Option<&str>,
    params: &dr_strange_parser::Params,
) -> Result<dr_strange_parser::Statement> {
    // Adapt the LLM provider to the parser's embedder seam (key from the env).
    struct LlmEmbedder(Box<dyn dr_strange_llm::Embedder>);
    impl dr_strange_parser::Embedder for LlmEmbedder {
        fn embed(&self, text: &str) -> std::result::Result<Vec<f32>, String> {
            let reply = self
                .0
                .embed(&[text.to_string()])
                .map_err(|e| e.to_string())?;
            reply
                .vectors
                .into_iter()
                .next()
                .ok_or_else(|| "embedder returned no vector".to_string())
        }
    }
    let embedder = match embed {
        Some(provider) => Some(LlmEmbedder(Box::new(dr_strange_llm::build_provider(
            provider, None, None, None, true,
        )?))),
        None => None,
    };
    dr_strange_parser::parse_statement_full(
        query,
        embedder
            .as_ref()
            .map(|e| e as &dyn dr_strange_parser::Embedder),
        params,
    )
    .map_err(|e| anyhow!("{e}"))
}

#[cfg(not(feature = "digest"))]
fn parse_stmt(
    query: &str,
    embed: Option<&str>,
    params: &dr_strange_parser::Params,
) -> Result<dr_strange_parser::Statement> {
    if embed.is_some() {
        bail!(
            "text SEARCH embedding needs the `digest` build feature \
             (this binary was built with --no-default-features)"
        );
    }
    dr_strange_parser::parse_statement_full(query, None, params).map_err(|e| anyhow!("{e}"))
}

/// Execute a `LogicalPlan` and print what it returns: each matched node as a
/// JSON line, tagged with its similarity score when the plan produced one, or
/// the whole table as one object when the plan projects.
///
/// One object rather than a line per row: a table's columns are part of its
/// answer, and a projection is a barrier, so nothing is left to stream.
fn run_plan(p: PlaneHandle<'_>, plan: LogicalPlan, out: &mut dyn Write) -> Result<()> {
    let q = p.query_from_plan(plan);
    if q.plan().project.is_some() {
        writeln!(out, "{}", jsonio::table_to_json(&q.table()?))?;
        return Ok(());
    }
    for (node, score) in q.scored_nodes()? {
        let mut obj = jsonio::node_to_json(&node);
        if let (Some(s), Value::Object(map)) = (score, &mut obj) {
            map.insert("score".into(), json!(s));
        }
        writeln!(out, "{obj}")?;
    }
    Ok(())
}

/// The compact agent verbs (`find`/`callers`/`callees`/`describe`): one
/// shared driver, the rendering shared with the MCP tools via
/// [`dr_strange_core::compact`].
pub fn compact(
    db: &Database,
    plane_name: &str,
    name: &str,
    render: fn(&PlaneHandle<'_>, &str) -> dr_strange_core::Result<String>,
    out: &mut dyn Write,
) -> Result<()> {
    let p = plane(db, plane_name)?;
    write!(out, "{}", render(&p, name)?)?;
    Ok(())
}

pub fn catalog(db: &Database, plane_name: Option<&str>, out: &mut dyn Write) -> Result<()> {
    let cat = match plane_name {
        Some(name) => plane(db, name)?.catalog()?,
        None => db.catalog()?,
    };
    writeln!(out, "{}", serde_json::to_string_pretty(&cat)?)?;
    Ok(())
}

// ---- graph algorithms (ROADMAP §1) ---------------------------------------

/// Scope an algorithm run to the whole plane, or one label if given.
fn algo_scoped<'db>(
    db: &'db Database,
    plane_name: &str,
    label: Option<&str>,
) -> Result<dr_strange_core::AlgoBuilder<'db>> {
    let mut b = plane(db, plane_name)?.algo();
    if let Some(l) = label {
        b = b.label(l);
    }
    Ok(b)
}

#[allow(clippy::too_many_arguments)]
pub fn algo_pagerank(
    db: &Database,
    plane_name: &str,
    label: Option<&str>,
    top: usize,
    damping: f64,
    max_iters: u32,
    out: &mut dyn Write,
) -> Result<()> {
    let opts = PageRankOptions {
        damping,
        max_iters,
        ..Default::default()
    };
    let scored = algo_scoped(db, plane_name, label)?.pagerank(opts)?;
    writeln!(out, "pagerank: {} nodes (top {top})", scored.len())?;
    for (id, s) in scored.iter().take(top) {
        writeln!(out, "  {}\t{s:.6}", id.0)?;
    }
    Ok(())
}

pub fn algo_components(
    db: &Database,
    plane_name: &str,
    label: Option<&str>,
    top: usize,
    out: &mut dyn Write,
) -> Result<()> {
    let (rows, count) = algo_scoped(db, plane_name, label)?.connected_components()?;
    writeln!(out, "components: {count} across {} nodes", rows.len())?;
    for (id, rep) in rows.iter().take(top) {
        writeln!(out, "  {}\tcomponent {}", id.0, rep.0)?;
    }
    if rows.len() > top {
        writeln!(out, "  … and {} more", rows.len() - top)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn algo_shortest_path(
    db: &Database,
    plane_name: &str,
    label: Option<&str>,
    src: u64,
    dst: u64,
    dir: Dir,
    weight: Option<String>,
    out: &mut dyn Write,
) -> Result<()> {
    let opts = ShortestPathOptions { dir, weight };
    match algo_scoped(db, plane_name, label)?.shortest_path(NodeId(src), NodeId(dst), &opts)? {
        Some(p) => {
            let chain = p
                .nodes
                .iter()
                .map(|n| n.0.to_string())
                .collect::<Vec<_>>()
                .join(" -> ");
            writeln!(
                out,
                "path (cost {}, {} hops): {chain}",
                p.cost,
                p.edges.len()
            )?;
        }
        None => writeln!(out, "no path from {src} to {dst}")?,
    }
    Ok(())
}

pub fn algo_louvain(
    db: &Database,
    plane_name: &str,
    label: Option<&str>,
    top: usize,
    out: &mut dyn Write,
) -> Result<()> {
    let (rows, count) = algo_scoped(db, plane_name, label)?.louvain(LouvainOptions::default())?;
    writeln!(out, "communities: {count} across {} nodes", rows.len())?;
    for (id, rep) in rows.iter().take(top) {
        writeln!(out, "  {}\tcommunity {}", id.0, rep.0)?;
    }
    if rows.len() > top {
        writeln!(out, "  … and {} more", rows.len() - top)?;
    }
    Ok(())
}

/// What `drsg algo toposort` was asked for.
pub struct ToposortArgs<'a> {
    /// Plane to read.
    pub plane: &'a str,
    /// Restrict to nodes carrying this label.
    pub label: Option<&'a str>,
    /// The one edge type that claims the order.
    pub edge_type: Option<&'a str>,
    /// Which way an edge points.
    pub dir: Dir,
    /// How many ordered nodes to print.
    pub top: usize,
}

/// Print the plane in dependency order, or name a node on the cycle that
/// denies one.
pub fn algo_toposort(db: &Database, args: &ToposortArgs<'_>, out: &mut dyn Write) -> Result<()> {
    let opts = TopoSortOptions {
        dir: args.dir,
        edge_type: args.edge_type.map(str::to_string),
    };
    let order = match algo_scoped(db, args.plane, args.label)?.toposort(&opts)? {
        TopoOrder::Sorted(order) => order,
        TopoOrder::Cyclic(node) => {
            bail!("no topological order: node {} is on a cycle", node.0)
        }
    };
    let generations = order.last().map_or(0, |t| t.generation + 1);
    writeln!(
        out,
        "order: {} nodes in {generations} generations",
        order.len()
    )?;
    for (i, t) in order.iter().take(args.top).enumerate() {
        writeln!(out, "  {i}\tgen {}\t{}", t.generation, t.node.0)?;
    }
    if order.len() > args.top {
        writeln!(out, "  … and {} more", order.len() - args.top)?;
    }
    Ok(())
}

/// Print the cycles in a plane, each as the node list closing it. Says so
/// plainly when there are none: that is the answer, not an empty report.
pub fn algo_cycles(
    db: &Database,
    plane_name: &str,
    label: Option<&str>,
    edge_type: Option<&str>,
    limit: usize,
    out: &mut dyn Write,
) -> Result<()> {
    let opts = CyclesOptions {
        edge_type: edge_type.map(str::to_string),
        limit,
    };
    let found = algo_scoped(db, plane_name, label)?.cycles(&opts)?;
    if found.is_empty() {
        writeln!(out, "cycles: none — this scope is a DAG")?;
        return Ok(());
    }
    writeln!(out, "cycles: {}", found.len())?;
    for cycle in &found {
        let path: Vec<String> = cycle.iter().map(|n| n.0.to_string()).collect();
        writeln!(out, "  {}", path.join(" -> "))?;
    }
    Ok(())
}

/// What a vector index is declared on, apart from its label: the property to
/// index, how similarity is measured, and the width every vector in it must
/// be when the caller knows it (#123).
///
/// The label is passed separately because `index ensure` derives it — one
/// index per label carrying the property — while `index vector` is told it.
pub struct VectorIndexSpec<'a> {
    pub property: &'a str,
    pub metric: Metric,
    pub dim: Option<usize>,
}

impl VectorIndexSpec<'_> {
    /// Declares the index on `label`, holding it to the declared width when
    /// one was given.
    fn declare(&self, plane: &PlaneHandle<'_>, label: &str) -> Result<()> {
        match self.dim {
            Some(dim) => plane.ensure_vector_index_of_width(label, self.property, self.metric, dim),
            None => plane.ensure_vector_index(label, self.property, self.metric),
        }?;
        Ok(())
    }

    /// What the index was declared as, for the line each command prints.
    fn described(&self, label: &str) -> String {
        let property = self.property;
        match self.dim {
            Some(dim) => format!("{label}.{property} ({dim}-wide)"),
            None => format!("{label}.{property}"),
        }
    }
}

pub fn index_ensure(
    db: &Database,
    plane_name: &str,
    label: &str,
    spec: &VectorIndexSpec<'_>,
    out: &mut dyn Write,
) -> Result<()> {
    spec.declare(&plane(db, plane_name)?, label)?;
    writeln!(out, "ensured vector index on {}", spec.described(label))?;
    Ok(())
}

/// The labels of `plane_name` whose nodes actually carry `property` — what
/// "ensure an index for every label" should mean. A label without the
/// property would only gain an empty index and a misleading line of output.
fn labels_carrying(db: &Database, plane_name: &str, property: &str) -> Result<Vec<String>> {
    let cat = plane(db, plane_name)?.catalog()?;
    Ok(cat
        .labels
        .iter()
        .filter(|(_, st)| st.properties.contains_key(property))
        .map(|(l, _)| l.clone())
        .collect())
}

/// `drsg index ensure <property>` — one vector index per label that carries
/// the property, so a freshly vectorized plane becomes searchable in one
/// command instead of one per label.
pub fn index_ensure_all(
    db: &Database,
    plane_name: &str,
    spec: &VectorIndexSpec<'_>,
    out: &mut dyn Write,
) -> Result<()> {
    let property = spec.property;
    let labels = labels_carrying(db, plane_name, property)?;
    if labels.is_empty() {
        writeln!(
            out,
            "no label in plane '{plane_name}' carries `{property}` — nothing to index"
        )?;
        return Ok(());
    }
    let p = plane(db, plane_name)?;
    for label in &labels {
        spec.declare(&p, label)?;
        writeln!(out, "ensured vector index on {}", spec.described(label))?;
    }
    writeln!(out, "{} label(s) indexed", labels.len())?;
    Ok(())
}

/// `drsg index keyword <property>` — the same sweep for BM25.
pub fn keyword_index_ensure_all(
    db: &Database,
    plane_name: &str,
    property: &str,
    language: Language,
    out: &mut dyn Write,
) -> Result<()> {
    let labels = labels_carrying(db, plane_name, property)?;
    if labels.is_empty() {
        writeln!(
            out,
            "no label in plane '{plane_name}' carries `{property}` — nothing to index"
        )?;
        return Ok(());
    }
    let p = plane(db, plane_name)?;
    for label in &labels {
        p.ensure_keyword_index(label, property, language)?;
        writeln!(
            out,
            "ensured keyword index on {label}.{property} ({language:?})"
        )?;
    }
    writeln!(out, "{} label(s) indexed", labels.len())?;
    Ok(())
}

pub fn keyword_index_ensure(
    db: &Database,
    plane_name: &str,
    label: &str,
    property: &str,
    language: Language,
    out: &mut dyn Write,
) -> Result<()> {
    plane(db, plane_name)?.ensure_keyword_index(label, property, language)?;
    writeln!(
        out,
        "ensured keyword index on {label}.{property} ({language:?})"
    )?;
    Ok(())
}

// ---- hybrid retrieval (ROADMAP §2) ---------------------------------------

fn fmt_channel(v: Option<f32>) -> String {
    v.map_or_else(|| "-".to_string(), |x| format!("{x:.3}"))
}

/// `drsg vectorize` — embed every node in a plane so it answers similarity
/// search, incrementally, then ensure the vector indexes. The engine lives
/// in [`dr_strange_llm::vectorize_plane`], shared with `plane.vectorize`
/// over RPC; this is its terminal voice.
#[cfg(feature = "digest")]
pub fn vectorize(
    db: &Database,
    plane_name: &str,
    embedder: &dyn dr_strange_llm::Embedder,
    metric: Metric,
    out: &mut dyn Write,
) -> Result<()> {
    let stats = dr_strange_llm::vectorize_plane(db, plane_name, embedder, metric)?;
    if stats.embedded == 0 {
        writeln!(
            out,
            "nothing to embed: {} node(s) already current, {} with no text",
            stats.current, stats.empty
        )?;
    } else {
        writeln!(
            out,
            "embedded {} node(s) ({} unique texts, {} tokens); {} already current, {} with no text",
            stats.embedded, stats.unique, stats.tokens, stats.current, stats.empty
        )?;
    }
    if !stats.labels.is_empty() {
        writeln!(
            out,
            "  vector indexes ensured ({metric:?}) on `embedding` for {} label(s): {}",
            stats.labels.len(),
            stats.labels.join(", ")
        )?;
    }
    Ok(())
}

/// Embed a query string for the vector channel. Needs the `digest` feature
/// (the LLM provider layer); otherwise a clear error.
#[cfg(feature = "digest")]
fn embed_query(query: &str, provider: &str, model: Option<&str>) -> Result<Vec<f32>> {
    use dr_strange_llm::Embedder;
    let embedder = dr_strange_llm::build_provider(provider, model, None, None, true)?;
    let reply = embedder.embed(std::slice::from_ref(&query.to_string()))?;
    reply
        .vectors
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("embedder returned no vector"))
}

#[cfg(not(feature = "digest"))]
fn embed_query(_query: &str, _provider: &str, _model: Option<&str>) -> Result<Vec<f32>> {
    bail!("the vector channel needs the `digest` build feature (LLM embedding)")
}

#[allow(clippy::too_many_arguments)]
pub fn hybrid(
    db: &Database,
    plane_name: &str,
    query: &str,
    label: Option<&str>,
    vector_prop: Option<&str>,
    keyword_prop: Option<&str>,
    metric: Metric,
    graph: Option<(u32, f32)>,
    k: usize,
    embed_provider: &str,
    embed_model: Option<&str>,
    out: &mut dyn Write,
) -> Result<()> {
    let p = plane(db, plane_name)?;
    let mut b = p.hybrid();
    if let Some(l) = label {
        b = b.label(l);
    }
    if let Some(prop) = vector_prop {
        let vec = embed_query(query, embed_provider, embed_model)?;
        b = b.vector(prop, vec, metric);
    }
    if let Some(prop) = keyword_prop {
        b = b.keyword(prop, query);
    }
    if let Some((hops, decay)) = graph {
        b = b.graph(hops, decay);
    }
    let hits = b.k(k).run()?;
    writeln!(out, "hybrid: {} results", hits.len())?;
    for h in &hits {
        let name = p
            .node(h.node)?
            .and_then(|n| n.external_key)
            .unwrap_or_else(|| format!("#{}", h.node.0));
        writeln!(
            out,
            "  {:.4}\t{name}\t[v={} k={} g={}]",
            h.score,
            fmt_channel(h.vector),
            fmt_channel(h.keyword),
            fmt_channel(h.graph),
        )?;
    }
    Ok(())
}

pub fn stats(db: &Database, out: &mut dyn Write) -> Result<()> {
    let planes = db.planes()?;
    // The maintained summary row, not the catalog scan — same numbers,
    // constant time (arch/03 §5).
    let counters = db.counters()?;
    writeln!(
        out,
        "{} planes, {} nodes, {} edges",
        planes.len(),
        counters.nodes,
        counters.edges
    )?;
    report_maintenance(db, out)?;
    Ok(())
}

/// The one storage fault a successful commit cannot report: a memtable flush
/// or compaction that failed after the batch was durable. The engine keeps
/// the latest such error until a later pass succeeds; `stats` and `check`
/// print it so an operator sees a disk that takes the log but refuses new
/// files before the WAL fills it.
fn report_maintenance(db: &Database, out: &mut dyn Write) -> Result<()> {
    if let Some(err) = db.last_maintenance_error() {
        writeln!(
            out,
            "warning: the last flush/compaction failed and will be retried on the next \
             commit: {err}"
        )?;
    }
    Ok(())
}

pub fn check(db: &Database, out: &mut dyn Write) -> Result<()> {
    // A full scan of every plane (via the catalog) exercises decode paths and
    // surfaces corruption as an error. arch/05 §2.
    let mut nodes = 0u64;
    for (_, name) in db.planes()? {
        nodes += db.plane(&name)?.catalog()?.node_count;
    }
    writeln!(out, "ok: {nodes} nodes readable across all planes")?;
    report_maintenance(db, out)?;
    report_legacy_runs(db, out)?;
    Ok(())
}

/// Runs still written in the format that has no block checksums.
///
/// A compaction rewrites what it merges, so a busy store upgrades itself and
/// this never fires; a store that settles below the compaction threshold keeps
/// unchecked blocks indefinitely, which is exactly the case an operator cannot
/// otherwise see. Named with the command that fixes it, since the count alone
/// would only be alarming.
fn report_legacy_runs(db: &Database, out: &mut dyn Write) -> Result<()> {
    let runs = db.legacy_runs();
    if runs > 0 {
        let s = if runs == 1 { "" } else { "s" };
        writeln!(
            out,
            "warning: {runs} storage run{s} predate block checksums, so corruption in them \
             reads as data rather than an error: run `drsg upgrade` to rewrite them"
        )?;
    }
    Ok(())
}

/// `drsg upgrade` — rewrite every run still in the old on-disk format.
///
/// Explicit rather than automatic on open: it rewrites files, and a startup
/// that silently rewrites a store is a surprise an operator cannot schedule.
pub fn upgrade(db: &Database, out: &mut dyn Write) -> Result<()> {
    let before = db.legacy_runs();
    if before == 0 {
        writeln!(out, "ok: every storage run already carries block checksums")?;
        return Ok(());
    }
    let done = db.upgrade_storage()?;
    let s = if done == 1 { "" } else { "s" };
    writeln!(
        out,
        "upgraded {done} storage run{s} to the checksummed format"
    )?;
    report_legacy_runs(db, out)?;
    Ok(())
}

// ---- digest (LLM ingest, arch/07) ----------------------------------------

/// Flags for [`digest`]. Chat and embeddings are configured separately so a
/// document can be extracted by one provider and embedded by another (e.g.
/// `--chat deepseek --embed qwen`, since DeepSeek has no embeddings endpoint).
#[cfg(feature = "digest")]
pub struct DigestArgs<'a> {
    /// A filesystem path, or an `http(s)://` URL to fetch (ROADMAP §9). The
    /// scheme is required for a URL: a bare `example.com` is a valid filename,
    /// and guessing which one a reader meant is worse than asking.
    pub source: &'a str,
    /// URL only: sharpens what the crawl counts as relevant.
    pub topic: Option<&'a str>,
    /// URL only: ceiling on pages kept, the root included.
    pub pages: usize,
    /// URL only: link-following depth.
    pub depth: usize,
    /// Path only: which of the project's ignore files decide what is source
    /// (issue #36).
    pub ignore: &'a dr_strange_llm::IgnorePolicy,
    /// How much to say about which files were read.
    pub verbose: Verbosity,
    /// Read only files a handler claims, leaving documents out (issue #38).
    pub code_only: bool,
    /// URL only: where the crawl's requests go. The operator named this URL on
    /// their own command line, so it goes through their proxy — unlike a URL a
    /// caller hands the server, which is address-guarded instead.
    pub net: &'a dr_strange_net::Network,
    pub plane: &'a str,
    pub apply: bool,
    pub chunk_chars: usize,
    /// Per-chunk extraction chat calls to run concurrently.
    pub concurrency: usize,
    pub embed: bool,
    /// Link extracted entities to existing plane nodes via vector retrieval.
    pub link: bool,
    /// How thoroughly to clean up the extraction: `coarse` / `fine` / `super`.
    pub mode: &'a str,
    /// Provider preset name (openai/deepseek/qwen/ollama) or a raw base URL.
    pub chat_provider: &'a str,
    pub embed_provider: &'a str,
    pub model: Option<&'a str>,
    pub embed_model: Option<&'a str>,
    pub chat_url: Option<&'a str>,
    pub embed_url: Option<&'a str>,
    pub chat_key_env: Option<&'a str>,
    pub embed_key_env: Option<&'a str>,
    /// Force a preprocessor by name instead of routing by extension
    /// (ROADMAP §11). A router that guesses is worse than one that asks.
    pub handler: Option<&'a str>,
    /// The `[plugins]` section, resolved: budgets, store, and each plugin's
    /// own settings.
    pub plugin_config: dr_strange_llm::PluginConfig,
    /// Also read the repository's history into its own plane, when the source
    /// is a git checkout and the `git` plugin is installed (ROADMAP §11).
    pub git: bool,
    /// Where that history lands. `None` means `<plane>_git`.
    pub git_plane: Option<&'a str>,
}

/// Natural-language query (ROADMAP §3): an LLM turns `question` into a
/// read-only plan grounded in the plane's schema, runs it (unless `dry_run`),
/// and prints the generated plan plus the matching nodes.
#[cfg(feature = "digest")]
#[allow(clippy::too_many_arguments)]
pub fn ask(
    db: &Database,
    plane_name: &str,
    question: &str,
    dry_run: bool,
    max_attempts: u32,
    limit: u64,
    chat_provider: &str,
    model: Option<&str>,
    embed_provider: Option<&str>,
    embed_model: Option<&str>,
    out: &mut dyn Write,
) -> Result<()> {
    let p = plane(db, plane_name)?;
    let chat = dr_strange_llm::build_provider(chat_provider, model, None, None, false)?;
    // Grounding tools are enabled when an embed provider is given.
    let embedder = embed_provider
        .and_then(|ep| dr_strange_llm::build_provider(ep, embed_model, None, None, true).ok());
    let opts = dr_strange_llm::AskOptions {
        max_attempts,
        dry_run,
        limit,
    };
    let res = dr_strange_llm::ask(
        &chat,
        embedder
            .as_ref()
            .map(|e| e as &dyn dr_strange_llm::Embedder),
        &p,
        question,
        &opts,
    )?;
    let plural = if res.attempts == 1 { "" } else { "s" };
    writeln!(
        out,
        "{} plan(s) ({} turn{plural}):",
        res.plans.len(),
        res.attempts
    )?;
    writeln!(out, "{}", serde_json::to_string_pretty(&res.plans)?)?;
    if res.ran {
        writeln!(
            out,
            "subgraph: {} nodes, {} edges",
            res.nodes.len(),
            res.edges.len()
        )?;
        for n in &res.nodes {
            writeln!(out, "{}", jsonio::node_to_json(n))?;
        }
        for e in &res.edges {
            writeln!(out, "  {} --{}--> {}", e.src.0, e.ty, e.dst.0)?;
        }
    } else {
        writeln!(out, "(dry run — not executed)")?;
    }
    Ok(())
}

/// Read what is to be digested: a file, or — when the argument carries an
/// `http(s)` scheme — a page and the pages it links to (ROADMAP §9).
///
/// The CLI has nowhere to show a selection list, so it keeps what cleared the
/// relevance floor and *says* what it kept and what it dropped. A crawl that
/// quietly read less than the reader expected would be worse than one that
/// read nothing.
/// The routing handlers for this invocation: built-ins plus every installed
/// plugin, loaded once. Built only on the branches that route — a URL digest
/// never needs them, and must not fail because an installed plugin is broken.
#[cfg(feature = "digest")]
fn load_plugins(args: &DigestArgs) -> Result<dr_strange_llm::Plugins> {
    dr_strange_llm::Plugins::load(&args.plugin_config)
}

// ---- plugins (ROADMAP §11) -----------------------------------------------

/// A plugin artifact is code this process will execute, so the download cap is
/// not a courtesy: nothing legitimate is near it, and an endless body should
/// stop mattering early.
#[cfg(feature = "digest")]
const PLUGIN_DOWNLOAD_CAP: usize = 256 << 20;

/// The official catalog, fetched from the extensions repository and cached in
/// the plugin store — the same list the dashboard's `plugin.catalog` serves.
///
/// The fetch goes through the ordinary network policy, as a plugin download
/// does: this is a file from the internet deciding what this process will be
/// asked to execute, and it gets no shortcut for being small.
#[cfg(feature = "digest")]
fn official_catalog(
    store: &dr_strange_llm::PluginStore,
    route: dr_strange_web::fetch::Route<'_>,
) -> Result<dr_strange_llm::Fetched> {
    dr_strange_llm::load_catalog(store, |url| {
        dr_strange_web::fetch::fetch_bytes(url, dr_strange_llm::CATALOG_DOWNLOAD_CAP, route)
    })
}

/// What each installed plugin hashes to, so a catalog entry can be tagged
/// against the store without instantiating anything.
#[cfg(feature = "digest")]
fn installed_hashes(
    store: &dr_strange_llm::PluginStore,
) -> Result<std::collections::BTreeMap<String, String>> {
    Ok(store
        .list()?
        .into_iter()
        .map(|p| (p.name, p.sha256))
        .collect())
}

/// One catalog entry's status against the local store: `[installed]` when
/// the stored hash matches the release artifact's, `[upgradable]` when a
/// plugin of that name is installed but its bytes differ (an older release,
/// or a local build), nothing when it is absent.
#[cfg(feature = "digest")]
fn official_status(
    installed: &std::collections::BTreeMap<String, String>,
    name: &str,
    release_sha: &str,
) -> &'static str {
    match installed.get(name) {
        Some(have) if have.eq_ignore_ascii_case(release_sha) => "[installed]",
        Some(_) => "[upgradable]",
        None => "",
    }
}

/// The catalog as a table, tagged against the store — shared by the
/// interactive chooser and `plugin list --available`, so the two cannot drift
/// into describing the same list differently.
///
/// `numbered` is what makes it a menu rather than a report. An entry this
/// build cannot run is printed either way, with the reason: hiding it would
/// leave an operator wondering why the plugin the README promises is not
/// there.
#[cfg(feature = "digest")]
fn print_catalog(
    picks: &[dr_strange_llm::Pick<'_>],
    installed: &std::collections::BTreeMap<String, String>,
    numbered: bool,
    out: &mut dyn Write,
) -> Result<()> {
    let ver_w = picks
        .iter()
        .map(|p| p.plugin.version.len())
        .max()
        .unwrap_or(0);
    let claims_w = picks
        .iter()
        .map(|p| p.plugin.claims.len())
        .max()
        .unwrap_or(0);
    let name_w = picks.iter().map(|p| p.plugin.name.len()).max().unwrap_or(0);
    for (i, pick) in picks.iter().enumerate() {
        let p = pick.plugin;
        let lead = if numbered {
            format!("  {}) ", i + 1)
        } else {
            "  ".to_string()
        };
        let mut tail = official_status(installed, &p.name, &p.sha256).to_string();
        if let Some(why) = pick.compat.note() {
            if !tail.is_empty() {
                tail.push(' ');
            }
            tail.push_str(&format!("[unsupported: {why}]"));
        }
        // Trimmed, not padded to the last column: an entry with no tag would
        // otherwise carry trailing spaces into whatever reads this.
        let row = format!(
            "{lead}{:name_w$}  {:ver_w$}  {:claims_w$}  {tail}",
            p.name, p.version, p.claims
        );
        writeln!(out, "{}", row.trim_end())?;
    }
    Ok(())
}

/// Where a plugin about to be installed comes from.
///
/// The distinction is the hash. An operator's path or URL is trusted because
/// they typed it, and the store pins whatever arrives; a catalog entry carries
/// the hash the extensions repository published, so what arrives is checked
/// against what was promised before anything is stored.
#[cfg(feature = "digest")]
enum PluginSource {
    /// A local `.wasm` or an `http(s)://` URL, exactly as given.
    Given(String),
    /// An official plugin, with the catalog's pin.
    Official(dr_strange_llm::OfficialPlugin),
}

#[cfg(feature = "digest")]
impl PluginSource {
    fn location(&self) -> &str {
        match self {
            PluginSource::Given(s) => s,
            PluginSource::Official(p) => &p.url,
        }
    }
}

/// The interactive chooser behind bare `drsg plugin install`: the official
/// catalog by number, `0` for all of it, a plugin's name, a pasted path/URL,
/// `q` to walk away. Returns the sources to install.
#[cfg(feature = "digest")]
fn choose_plugins(
    store: &dr_strange_llm::PluginStore,
    route: dr_strange_web::fetch::Route<'_>,
    out: &mut dyn Write,
) -> Result<Vec<PluginSource>> {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        anyhow::bail!(
            "no source given and stdin is not a terminal — pass a name, path or \
             URL, e.g. `drsg plugin install <name | file.wasm | url>`"
        );
    }
    let installed = installed_hashes(store)?;
    let fetched = official_catalog(store, route)?;
    let picks = fetched.catalog.current();

    writeln!(out, "official plugins:")?;
    if let Some(note) = fetched.source.note() {
        writeln!(out, "  ({note})")?;
    }
    if fetched.catalog.from_the_future() {
        writeln!(
            out,
            "  (this catalog is schema {} — newer than this drsg reads; \
             entries may say more than is shown)",
            fetched.catalog.schema
        )?;
    }
    writeln!(out, "  0) all of the below")?;
    print_catalog(&picks, &installed, true, out)?;
    write!(out, "install [number, name, path/URL, or q to cancel]: ")?;
    out.flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let answer = line.trim();
    if answer.is_empty() || answer.eq_ignore_ascii_case("q") || answer.eq_ignore_ascii_case("quit")
    {
        writeln!(out, "cancelled")?;
        return Ok(Vec::new());
    }
    if let Ok(n) = answer.parse::<usize>() {
        if n == 0 {
            // "All of the below" means all this host can run. An entry it
            // cannot is skipped *by name*, so the count never silently
            // disagrees with the list just printed.
            let mut sources = Vec::new();
            for pick in &picks {
                if pick.compat.is_ok() {
                    sources.push(PluginSource::Official(pick.plugin.clone()));
                } else {
                    writeln!(out, "skipping {} — unsupported here", pick.plugin.name)?;
                }
            }
            return Ok(sources);
        }
        return match picks.get(n - 1) {
            Some(pick) => Ok(vec![PluginSource::Official(pick.plugin.clone())]),
            None => anyhow::bail!("no option {n} — pick 0..={}", picks.len()),
        };
    }
    // A name from the list is the other thing an operator naturally types.
    if let Some(pick) = fetched.catalog.best(answer) {
        return Ok(vec![PluginSource::Official(pick.plugin.clone())]);
    }
    Ok(vec![PluginSource::Given(answer.to_string())])
}

/// Resolve one `drsg plugin install <arg>`: a path, a URL, or an official
/// plugin's name.
///
/// A bare word is looked up in the catalog rather than read as a filename,
/// because `drsg plugin install rust` is what an operator means by it — and a
/// name that is in neither the catalog nor the filesystem is worth an error
/// that lists what the catalog does have.
#[cfg(feature = "digest")]
fn resolve_source(
    store: &dr_strange_llm::PluginStore,
    route: dr_strange_web::fetch::Route<'_>,
    arg: &str,
    out: &mut dyn Write,
) -> Result<PluginSource> {
    if arg.starts_with("http://") || arg.starts_with("https://") || Path::new(arg).exists() {
        return Ok(PluginSource::Given(arg.to_string()));
    }
    let fetched = official_catalog(store, route)?;
    if let Some(note) = fetched.source.note() {
        writeln!(out, "{note}")?;
    }
    match fetched.catalog.best(arg) {
        Some(pick) => {
            if let Some(why) = pick.compat.note() {
                writeln!(
                    out,
                    "warning: {}@{} is unsupported here — {why}",
                    pick.plugin.name, pick.plugin.version
                )?;
            }
            Ok(PluginSource::Official(pick.plugin.clone()))
        }
        None => {
            let known: Vec<&str> = fetched
                .catalog
                .current()
                .iter()
                .map(|p| p.plugin.name.as_str())
                .collect();
            anyhow::bail!(
                "`{arg}` is not a file, not a URL, and not in the official \
                 catalog (which has: {})",
                known.join(", ")
            )
        }
    }
}

/// Installed plugins (other than `manifest`'s own name) that already claim
/// any of its extensions — the head-on collision `install` must not create
/// silently: the router routes each extension to exactly one handler.
#[cfg(feature = "digest")]
fn extension_conflicts(
    store: &dr_strange_llm::PluginStore,
    name: &str,
    extensions: &[String],
) -> Result<Vec<dr_strange_llm::InstalledPlugin>> {
    let mut out = Vec::new();
    for installed in store.list()? {
        if installed.name == name {
            continue; // same name is the upgrade path, not a conflict
        }
        if installed.extensions.iter().any(|e| extensions.contains(e)) {
            out.push(installed);
        }
    }
    Ok(out)
}

#[cfg(feature = "digest")]
fn plugin_store(cfg: &dr_strange_llm::PluginConfig) -> Result<dr_strange_llm::PluginStore> {
    match &cfg.store_dir {
        Some(dir) => dr_strange_llm::PluginStore::open(dir.clone()),
        None => dr_strange_llm::PluginStore::open_default(),
    }
}

/// Install a plugin from a local `.wasm` or a URL.
///
/// A URL goes through the same network policy as every other fetch (ROADMAP
/// §9): resolved-address checks, the private-range guard at every redirect
/// hop, a size cap. The artifact is then validated as a component, asked to
/// describe itself, hashed, and only then stored — nothing unloadable enters
/// the store to fail later at digest time.
#[cfg(feature = "digest")]
pub fn plugin_install(
    cfg: &dr_strange_llm::PluginConfig,
    route: dr_strange_web::fetch::Route<'_>,
    source: Option<&str>,
    out: &mut dyn Write,
) -> Result<()> {
    let store = plugin_store(cfg)?;
    let sources = match source {
        Some(s) => vec![resolve_source(&store, route, s, out)?],
        None => choose_plugins(&store, route, out)?,
    };
    for source in &sources {
        install_one(cfg, route, source, out)?;
    }
    Ok(())
}

#[cfg(feature = "digest")]
/// The router routes each extension to exactly one handler, so an install that
/// would create a second claimant is a decision, not a default: cancel, or
/// remove the incumbent and continue.
///
/// Answers whether the install should proceed. Non-interactively there is
/// nobody to ask, so it refuses with the remedy rather than picking one.
fn resolve_extension_conflicts(
    store: &dr_strange_llm::PluginStore,
    manifest: &dr_strange_llm::Manifest,
    out: &mut dyn Write,
) -> Result<bool> {
    use std::io::IsTerminal;
    let conflicts = extension_conflicts(store, &manifest.name, &manifest.extensions)?;
    if conflicts.is_empty() {
        return Ok(true);
    }
    let named = conflicts
        .iter()
        .map(|p| {
            format!(
                "{}@{} ({})",
                p.name,
                p.version,
                p.extensions
                    .iter()
                    .map(|e| format!(".{e}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    if !std::io::stdin().is_terminal() {
        anyhow::bail!(
            "{}@{} claims extensions already handled by {named} — remove \
             the incumbent first (`drsg plugin remove <name>`) or run \
             interactively to choose",
            manifest.name,
            manifest.version
        );
    }
    writeln!(
        out,
        "{}@{} claims extensions already handled by {named}",
        manifest.name, manifest.version
    )?;
    write!(
        out,
        "  c) cancel installation\n  r) remove and continue\nchoice [c/r]: "
    )?;
    out.flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    match line.trim() {
        "r" | "R" => {
            for p in &conflicts {
                let removed = store.remove(&p.name)?;
                writeln!(out, "removed {}@{}", removed.name, removed.version)?;
            }
            Ok(true)
        }
        _ => {
            writeln!(out, "cancelled")?;
            Ok(false)
        }
    }
}

#[cfg(feature = "digest")]
fn install_one(
    cfg: &dr_strange_llm::PluginConfig,
    route: dr_strange_web::fetch::Route<'_>,
    source: &PluginSource,
    out: &mut dyn Write,
) -> Result<()> {
    let location = source.location();
    let is_url = location.starts_with("http://") || location.starts_with("https://");
    let bytes = if is_url {
        writeln!(out, "downloading {location}")?;
        dr_strange_web::fetch::fetch_bytes(location, PLUGIN_DOWNLOAD_CAP, route)?
    } else {
        std::fs::read(location).with_context(|| format!("reading {location}"))?
    };

    // Before the bytes are looked at as a component, and long before they are
    // stored: an official plugin has to be the artifact the catalog named.
    if let PluginSource::Official(entry) = source {
        entry.verify(&bytes)?;
    }

    let store = plugin_store(cfg)?;

    // The router routes each extension to exactly one handler, so an
    // install that would create a second claimant is a decision, not a
    // default: cancel, or remove the incumbent and continue.
    let manifest = {
        use dr_strange_llm::preprocess::Preprocessor as _;
        dr_strange_llm::WasmPlugin::from_bytes(
            &bytes,
            Vec::new(),
            dr_strange_llm::Limits::default(),
        )?
        .manifest()
    };
    if !resolve_extension_conflicts(&store, &manifest, out)? {
        return Ok(());
    }

    let (entry, replaced) = store.install(&bytes, location)?;
    match replaced {
        Some(old) if old != entry.version => writeln!(
            out,
            "installed {}@{} (replacing {old})  sha256:{}",
            entry.name,
            entry.version,
            &entry.sha256[..12]
        )?,
        Some(_) => writeln!(
            out,
            "reinstalled {}@{}  sha256:{}",
            entry.name,
            entry.version,
            &entry.sha256[..12]
        )?,
        None => writeln!(
            out,
            "installed {}@{}  sha256:{}",
            entry.name,
            entry.version,
            &entry.sha256[..12]
        )?,
    }
    // A plugin claiming no extension is not a broken one: the `git` plugin is
    // dispatched by the source being a repository rather than by any file's
    // name, and printing an empty list would read as a failed install.
    let handles = entry
        .extensions
        .iter()
        .map(|e| format!(".{e}"))
        .collect::<Vec<_>>();
    if handles.is_empty() {
        writeln!(
            out,
            "  claims no file extension — the host dispatches it by what the \
             source is, not by what a file is called"
        )?;
    } else {
        writeln!(out, "  handles: {}", handles.join(", "))?;
    }
    Ok(())
}

/// `plugin list --available`: the official catalog rather than the store —
/// the same table the interactive installer shows, without the prompt, so the
/// list is readable from a script and from a pipe.
#[cfg(feature = "digest")]
fn plugin_list_available(
    cfg: &dr_strange_llm::PluginConfig,
    route: dr_strange_web::fetch::Route<'_>,
    json: bool,
    out: &mut dyn Write,
) -> Result<()> {
    let store = plugin_store(cfg)?;
    let fetched = official_catalog(&store, route)?;
    let picks = fetched.catalog.current();
    if json {
        // Shaped like `plugin.catalog` over RPC, staleness included: a script
        // that reads this should be able to tell a live answer from a cached
        // one without asking a second question.
        writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "source": fetched.source,
                "stale": fetched.source.is_stale(),
                "schema": fetched.catalog.schema,
                "plugins": picks,
            }))?
        )?;
        return Ok(());
    }
    if let Some(note) = fetched.source.note() {
        writeln!(out, "{note}")?;
    }
    print_catalog(&picks, &installed_hashes(&store)?, false, out)
}

#[cfg(feature = "digest")]
pub fn plugin_list(
    cfg: &dr_strange_llm::PluginConfig,
    route: dr_strange_web::fetch::Route<'_>,
    available: bool,
    json: bool,
    out: &mut dyn Write,
) -> Result<()> {
    if available {
        return plugin_list_available(cfg, route, json, out);
    }
    let store = plugin_store(cfg)?;
    let plugins = store.list()?;
    if json {
        // The same records `plugin.list` serves over RPC — one shape for
        // agents whichever surface they read.
        writeln!(out, "{}", serde_json::to_string_pretty(&plugins)?)?;
        return Ok(());
    }
    if plugins.is_empty() {
        writeln!(
            out,
            "no plugins installed — `drsg plugin install` offers the official \
             catalog, or `drsg plugin install <name | file.wasm | url>` adds one"
        )?;
        return Ok(());
    }
    // A terminal table: fixed columns sized to the content.
    let rows: Vec<[String; 5]> = plugins
        .iter()
        .map(|p| {
            [
                p.name.clone(),
                p.version.clone(),
                p.extensions
                    .iter()
                    .map(|e| format!(".{e}"))
                    .collect::<Vec<_>>()
                    .join(" "),
                p.sha256[..12].to_string(),
                p.source.clone(),
            ]
        })
        .collect();
    let header = ["NAME", "VERSION", "EXTENSIONS", "SHA256", "SOURCE"];
    let mut widths = header.map(str::len);
    for row in &rows {
        for (w, cell) in widths.iter_mut().zip(row) {
            *w = (*w).max(cell.len());
        }
    }
    let print_row = |out: &mut dyn Write, cells: [&str; 5]| -> Result<()> {
        let mut line = String::new();
        for (i, (cell, w)) in cells.iter().zip(widths).enumerate() {
            if i > 0 {
                line.push_str("  ");
            }
            line.push_str(&format!("{cell:<w$}"));
        }
        writeln!(out, "{}", line.trim_end())?;
        Ok(())
    };
    print_row(out, header)?;
    for row in &rows {
        print_row(out, [&row[0], &row[1], &row[2], &row[3], &row[4]])?;
    }
    Ok(())
}

#[cfg(feature = "digest")]
pub fn plugin_remove(
    cfg: &dr_strange_llm::PluginConfig,
    name: &str,
    out: &mut dyn Write,
) -> Result<()> {
    let store = plugin_store(cfg)?;
    let entry = store.remove(name)?;
    writeln!(out, "removed {}@{}", entry.name, entry.version)?;
    Ok(())
}

#[cfg(feature = "digest")]
fn read_source(
    args: &DigestArgs,
    plugins: &dr_strange_llm::Plugins,
    out: &mut dyn Write,
) -> Result<(dr_strange_llm::Preprocessed, String)> {
    let is_url = args.source.starts_with("http://") || args.source.starts_with("https://");
    if !is_url {
        let path = Path::new(args.source);
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());

        // A directory is a legal source since ROADMAP §11: a preprocessor pulls
        // the files it wants through the host, so "digest this project" needs
        // no file list from the caller.
        if path.is_dir() {
            let host = dr_strange_llm::LocalFiles::with_policy(path, args.ignore.clone())
                .with_context(|| format!("reading {}", path.display()))?;
            // Before the work, not after: the account is most useful to
            // someone about to wonder why so little was read.
            report_files(
                &host.report()?,
                Some(plugins),
                args.handler,
                args.verbose,
                out,
            )?;
            let claimed = dr_strange_llm::ClaimedOnly::new(&host, args.handler, plugins);
            let routed: &dyn dr_strange_llm::Host = if args.code_only { &claimed } else { &host };
            let facts = dr_strange_llm::route_tree(routed, args.handler, plugins)?;
            return Ok((facts, name));
        }

        // Bytes, not `read_to_string`: a PDF or .docx is not UTF-8, and the old
        // read failed on one before the user learned whether it was supported.
        // Markdown and plain text pass straight through the converter.
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        // The host is the file's own directory: a preprocessor handed one
        // source file may still need to follow an import beside it.
        let host = dr_strange_llm::LocalFiles::new(path.parent().unwrap_or(Path::new(".")))
            .with_context(|| format!("reading {}", path.display()))?;
        let facts = dr_strange_llm::route_document(&name, &bytes, args.handler, &host, plugins)
            .with_context(|| format!("reading {}", path.display()))?;
        return Ok((facts, name));
    }

    let opts = dr_strange_web::fetch::FetchOptions {
        topic: args.topic.map(str::to_string),
        max_pages: args.pages.max(1),
        max_depth: args.depth,
        net: args.net.clone(),
        ..Default::default()
    };
    // Progress goes to stderr so a piped `--dry-run` still yields clean stdout.
    let fetched = dr_strange_web::fetch::fetch_with_progress(args.source, &opts, &mut |p| {
        eprintln!("fetching {}/{} {}", p.done, p.total, p.url);
    })?;

    let kept = fetched.pages.iter().filter(|p| p.kept).count();
    writeln!(
        out,
        "fetched {} page(s) from {} — {kept} kept, {} dropped",
        fetched.pages.len(),
        args.source,
        fetched.pages.len() - kept + fetched.dropped.len()
    )?;
    for page in fetched.pages.iter().filter(|p| p.kept) {
        writeln!(
            out,
            "  {:.2}  {}  ({} chars){}",
            page.score,
            page.url,
            page.chars,
            if page.depth == 0 {
                "  [the page you named]"
            } else {
                ""
            }
        )?;
    }
    for d in &fetched.dropped {
        writeln!(out, "  ----  {}  — {}", d.url, d.reason)?;
    }
    for page in fetched.pages.iter().filter(|p| !p.kept) {
        writeln!(
            out,
            "  {:.2}  {}  — below the relevance floor",
            page.score, page.url
        )?;
    }
    writeln!(out)?;

    let doc = fetched.document();
    if doc.trim().is_empty() {
        bail!("{} yielded no readable text", args.source);
    }
    Ok((
        dr_strange_llm::Preprocessed::prose_only("fetch", doc),
        args.source.to_string(),
    ))
}

/// Digests a document into the plane: an LLM extracts entities/relations
/// (labels chosen purely from the document), they're embedded and stamped with
/// provenance, and — only with `apply` — written through the bulk path.
/// Dry-run by default (arch/07 §2: proposals, not mutations).
#[cfg(feature = "digest")]
/// Build the providers, extract from the prose, and fold the model's account
/// into the parser's.
///
/// Reached only when there is prose left to read: constructing the chat client
/// eagerly would defeat the §11 headline, since that is where a missing API
/// key turns into an error.
fn extract_with_model(
    facts: dr_strange_llm::Preprocessed,
    args: &DigestArgs,
    p: &dr_strange_core::PlaneHandle<'_>,
    source: String,
    run_id: String,
    mode: dr_strange_llm::DigestMode,
) -> Result<dr_strange_llm::DigestResult> {
    let chat = dr_strange_llm::build_provider(
        args.chat_provider,
        args.model,
        args.chat_url,
        args.chat_key_env,
        false,
    )?;
    let embedder = dr_strange_llm::build_provider(
        args.embed_provider,
        args.embed_model,
        args.embed_url,
        args.embed_key_env,
        args.embed,
    )?;
    let opts = dr_strange_llm::DigestOptions {
        source,
        model: chat.model().to_string(),
        run_id,
        chunk_chars: args.chunk_chars,
        embed: args.embed,
        concurrency: args.concurrency,
        mode,
        refine_max_entities: None,
        refine_max_context: None,
    };

    let cands = dr_strange_llm::PlaneCandidates::new(p);
    let plane_source = args
        .link
        .then_some(&cands as &dyn dr_strange_llm::CandidateSource);
    // Grounded whether or not `--link` is on: without this the model is told
    // the facts this very run parsed are new, and proposes a second `parse`
    // beside the one the AST just established.
    let grounded = dr_strange_llm::FactsAndPlane::new(&facts, plane_source);
    let extracted = dr_strange_llm::digest(&facts.prose, &chat, &embedder, Some(&grounded), &opts)?;
    Ok(dr_strange_llm::fold(facts, extracted))
}

#[cfg(feature = "digest")]
pub fn digest(db: &Database, args: &DigestArgs, out: &mut dyn Write) -> Result<()> {
    use std::time::{SystemTime, UNIX_EPOCH};

    // Mode is parsed before anything expensive: a typo should not cost a crawl.
    let mode = dr_strange_llm::DigestMode::parse(args.mode).ok_or_else(|| {
        anyhow!(
            "unknown digest mode `{}` — expected coarse, fine or super",
            args.mode
        )
    })?;
    // Loaded once and used twice: compiling the installed components is the
    // expensive part of a facts-only digest, and the history stage below runs
    // one of the same plugins.
    let plugins = load_plugins(args)?;
    let (mut facts, source) = read_source(args, &plugins, out)?;

    // Digest creates its target plane on demand: with the plane defaulting
    // to the source directory's name, `drsg digest` in a fresh checkout must
    // not fail over a plane nobody had a chance to create.
    let p = match db.plane(args.plane) {
        Ok(p) => p,
        Err(_) => {
            writeln!(out, "created plane '{}'", args.plane)?;
            db.create_plane(args.plane, Properties::new())?
        }
    };
    let run_id = format!(
        "{}-{}",
        source,
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    );
    dr_strange_llm::stamp_run(&mut facts, &source, &run_id);

    if !facts.report.handlers.is_empty() {
        let ran: Vec<String> = facts
            .report
            .handlers
            .iter()
            .map(|(n, c)| format!("{n} ({c} facts)"))
            .collect();
        writeln!(out, "preprocessed by {}", ran.join(", "))?;
    }
    // Kept before the drain below: printing and recording are two readers of
    // one account, and the plane's copy is the one that survives the terminal.
    let ingest_account = facts.report.clone();
    // Which builds ran, copied into the plane's account rather than looked up
    // later: the store is mutable and may by then describe a different build.
    let ran_plugins = plugins.manifests();
    // The preprocess notes print here — before any provider is built — because
    // the one that matters most ("no installed plugin claims `.rs`") must not
    // be lost behind a model-call failure that happens later. Drained, so the
    // folded report does not say everything twice.
    for note in facts.report.notes.drain(..) {
        writeln!(out, "  note: {note}")?;
    }

    // History first, and deliberately before anything that can reach for a
    // model: it needs none, so a digest that dies on a missing API key should
    // not take the repository's history down with it. Reported rather than
    // propagated, for the same reason in the other direction — an unreadable
    // repository is not a reason to throw away the code digest that was about
    // to succeed, and a line saying so is louder than a plane nobody looks at.
    if args.git
        && let Err(e) = digest_history(db, args, &plugins, out)
    {
        writeln!(out, "history: not read — {e:#}")?;
    }

    // The §11 headline: an input that yields only facts is digested with **no
    // model call at all** — no provider constructed, no key read, no request
    // made. Building the chat client eagerly would defeat it, since that is
    // where a missing API key turns into an error.
    let result = if facts.needs_model() {
        extract_with_model(facts, args, &p, source, run_id, mode)?
    } else {
        writeln!(out, "no prose left to read — digested without a model call")?;
        dr_strange_llm::fold(facts, dr_strange_llm::DigestResult::default())
    };

    let r = &result.report;
    writeln!(
        out,
        "digest: {} chunks → {} new entities ({} linked to existing), {} relations ({} dangling dropped)",
        r.chunks, r.entities, r.linked, r.relations, r.dropped_relations
    )?;
    writeln!(
        out,
        "  {} chat request(s); tokens {} in / {} out / {} embed",
        r.chat_requests, r.input_tokens, r.output_tokens, r.embed_tokens
    )?;
    for note in &r.notes {
        writeln!(out, "  note: {note}")?;
    }

    if !args.apply {
        for n in result.nodes.iter().take(12) {
            writeln!(out, "  [{}] {} ({} props)", n.label, n.key, n.props.len())?;
        }
        if result.nodes.len() > 12 {
            writeln!(out, "  … and {} more", result.nodes.len() - 12)?;
        }
        // Said before anything is written: the listing above does not show
        // which plane a fact is bound for.
        let (nodes, edges) = dr_strange_llm::ops_facts(&result);
        if nodes + edges > 0 {
            writeln!(
                out,
                "  of those, {nodes} node(s) and {edges} edge(s) would go to plane '{}'",
                dr_strange_llm::ops_plane_name(args.plane)
            )?;
        }
        writeln!(out, "dry run — re-run with --apply to write")?;
        return Ok(());
    }
    apply_digest(db, args, &p, result, &ingest_account, &ran_plugins, out)
}

/// Write the proposal, and record what this ingest could and could not read.
#[allow(clippy::too_many_arguments)]
#[cfg(feature = "digest")]
fn apply_digest(
    db: &Database,
    args: &DigestArgs,
    p: &dr_strange_core::PlaneHandle<'_>,
    result: dr_strange_llm::DigestResult,
    ingest_account: &dr_strange_llm::preprocess::PreprocessReport,
    ran_plugins: &[dr_strange_llm::Manifest],
    out: &mut dyn Write,
) -> Result<()> {
    let embed_tokens = result.report.embed_tokens;
    // The ops readers' facts leave first: a workload belongs beside the code,
    // not in it.
    let mut result = result;
    let mut ops = dr_strange_llm::take_ops(&mut result);
    let mut txn = p.write()?;
    let stats = result.apply(p, &mut txn)?;
    txn.commit()?;
    writeln!(
        out,
        "applied: wrote {} nodes, {} edges",
        stats.written.nodes, stats.written.edges
    )?;
    if !stats.skipped.is_empty() {
        writeln!(
            out,
            "  {} entit{} already in the plane, left untouched: {}",
            stats.skipped.len(),
            if stats.skipped.len() == 1 { "y" } else { "ies" },
            stats.skipped.join(", ")
        )?;
    }
    apply_ops(db, args.plane, &mut ops, out)?;
    // Only when something was actually embedded: a facts-only digest calls no
    // provider at all, and pointing at an `embedding` property nothing wrote
    // would send a reader to build an index over empty vectors.
    if args.embed && embed_tokens > 0 {
        writeln!(
            out,
            "  embeddings stored as `embedding`; `drsg index ensure <label> embedding` for indexed search"
        )?;
    }
    // A directory inside a git repository gets its sync point stamped, so
    // `serve watch` can later say whether the graph is current and catch up
    // from exactly here.
    if std::fs::metadata(args.source)
        .map(|m| m.is_dir())
        .unwrap_or(false)
    {
        record_sync_point(db, args.plane, Path::new(args.source))?;
    }
    // What this ingest could and could not read, kept where a later reader
    // will be: a miss in the graph is ambiguous until this says otherwise.
    dr_strange_llm::record_ledger(db, args.plane, ingest_account, ran_plugins)?;
    // And the set the graph was built under, which the ledger cannot answer:
    // it names only the handlers that produced facts (issue #39).
    dr_strange_llm::record_built_by(db, args.plane, ran_plugins)?;
    Ok(())
}

/// Where a trace fold reads its spans.
#[cfg(feature = "digest")]
pub enum TraceSource {
    /// An OTLP/JSON export on disk: whatever the exporter flushed.
    File(String),
    /// A window of an OpenObserve instance, which is a different claim — what
    /// a stated interval held, rather than what a file happens to contain.
    OpenObserve {
        /// What to ask for.
        query: dr_strange_llm::openobserve::Query,
        /// The environment variable holding the credential. The variable's
        /// *name*, because an argument is visible to every process on the
        /// machine and lands in the shell's history.
        token_env: String,
        /// The proxy policy for the request.
        net: dr_strange_net::Network,
    },
}

/// The window `--since` names, ending now.
#[cfg(feature = "digest")]
pub fn trace_window(
    base_url: String,
    org: String,
    stream: String,
    since: &str,
    limit: usize,
) -> Result<dr_strange_llm::openobserve::Query> {
    let window = dr_strange_llm::openobserve::window(since)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_micros() as i64);
    Ok(dr_strange_llm::openobserve::Query {
        base_url,
        org,
        stream,
        start_us: now - window.as_micros() as i64,
        end_us: now,
        limit,
    })
}

/// Read the spans a source holds, saying what was read and what was dropped.
#[cfg(feature = "digest")]
fn trace_spans(source: &TraceSource, out: &mut dyn Write) -> Result<Vec<dr_strange_llm::Span>> {
    match source {
        TraceSource::File(from) => {
            let text = std::fs::read_to_string(from).with_context(|| format!("reading {from}"))?;
            let read = dr_strange_llm::otlp::read(&text)?;
            writeln!(
                out,
                "traces: {} span(s) in {} document(s)",
                read.spans.len(),
                read.documents
            )?;
            if read.anonymous > 0 {
                writeln!(
                    out,
                    "  {} span(s) named no service and were dropped",
                    read.anonymous
                )?;
            }
            Ok(read.spans)
        }
        TraceSource::OpenObserve {
            query,
            token_env,
            net,
        } => {
            let secret = std::env::var(token_env).map_err(|_| {
                anyhow!(
                    "{token_env} is not set — put the instance's token, or `user:password`, \
                     in it rather than on the command line"
                )
            })?;
            let pulled = dr_strange_llm::openobserve::pull(
                query,
                &secret,
                net,
                std::time::Duration::from_secs(TRACE_PULL_TIMEOUT_SECS),
            )?;
            writeln!(
                out,
                "traces: {} span(s) in {} row(s) over the last {}s of stream '{}'",
                pulled.spans.len(),
                pulled.rows,
                (query.end_us - query.start_us) / 1_000_000,
                query.stream
            )?;
            if pulled.capped {
                writeln!(
                    out,
                    "  the {} row ceiling was reached: the window holds more than this \
                     — narrow --since or raise --limit",
                    query.limit
                )?;
            }
            if pulled.no_parent_column && pulled.rows > 0 {
                writeln!(
                    out,
                    "  no row carried `reference_parent_span_id` — either every span read \
                     is a root, or this stream's schema predates that column, in which case \
                     no edge can be drawn from it"
                )?;
            }
            Ok(pulled.spans)
        }
    }
}

/// How long one pull may take, connect through read. A window of a busy
/// stream is a scan, not a point lookup.
#[cfg(feature = "digest")]
const TRACE_PULL_TIMEOUT_SECS: u64 = 120;

/// Fold a trace export into the service dependencies its spans witness.
///
/// The ops plane is read before the fold and written after it: what the
/// manifests declare is what names a traced service, so the join needs the
/// plane in hand before any key is chosen. A plane that does not exist yet
/// declares nothing, and everything the spans name stays observed.
#[cfg(feature = "digest")]
pub fn ops_traces(
    db: &Database,
    source: TraceSource,
    code_plane: &str,
    apply: bool,
    out: &mut dyn Write,
) -> Result<()> {
    let spans = trace_spans(&source, out)?;
    let name = dr_strange_llm::ops_plane_name(code_plane);
    let plane = db.plane(&name).ok();
    let declared = dr_strange_llm::declared_services(plane.as_ref())?;
    let folded = dr_strange_llm::fold_traces(&spans, &declared);
    let report = &folded.report;
    writeln!(
        out,
        "ops: {} service(s) — {} declared by this tree, {} ambiguous, {} observed only",
        report.services,
        report.joined,
        report.ambiguous,
        report.services - report.joined - report.ambiguous
    )?;
    writeln!(
        out,
        "  {} CALLS edge(s), {} span(s) inside one service",
        folded.edges.len(),
        report.internal
    )?;
    if report.orphans > 0 {
        writeln!(
            out,
            "note: {} span(s) had no parent in what was read — sampling and per-batch \
             export both cause it, so these edges are a lower bound",
            report.orphans
        )?;
    }
    if !apply {
        writeln!(out, "dry run — pass --apply to write plane '{name}'")?;
        return Ok(());
    }
    let mut edges = folded.edges;
    let merged = merge_recorded(&mut edges, plane.as_ref())?;
    if merged > 0 {
        writeln!(
            out,
            "  {merged} CALLS edge(s) already recorded, updated to this read"
        )?;
    }
    let mut result = dr_strange_llm::DigestResult {
        nodes: folded.nodes,
        edges,
        ..Default::default()
    };
    apply_ops(db, code_plane, &mut result, out)
}

/// Folds each edge `plane` already holds into the one there — the latest
/// read's counts, the window widened — and drops it from `edges`.
#[cfg(feature = "digest")]
fn merge_recorded(
    edges: &mut Vec<dr_strange_llm::DigestEdge>,
    plane: Option<&dr_strange_core::PlaneHandle<'_>>,
) -> Result<usize> {
    let Some(plane) = plane else { return Ok(0) };
    let mut kept = Vec::with_capacity(edges.len());
    let mut updates = Vec::new();
    for e in edges.drain(..) {
        let Some(id) = dr_strange_llm::recorded_ops_edge(plane, &e)? else {
            kept.push(e);
            continue;
        };
        let held = plane.edge(id)?.map(|r| r.properties).unwrap_or_default();
        let changed: Vec<_> = dr_strange_llm::merge_calls(&held, &e.props)
            .into_iter()
            .filter(|(key, prop)| held.get(key) != Some(prop))
            .collect();
        updates.push((id, changed));
    }
    *edges = kept;
    if updates.iter().any(|(_, changed)| !changed.is_empty()) {
        let mut txn = plane.write()?;
        for (id, changed) in &updates {
            for (key, prop) in changed {
                txn.set_edge_prop(*id, key, prop.clone())?;
            }
        }
        txn.commit()?;
    }
    Ok(updates.len())
}

/// Whose rollout record `ops deploys` reads.
#[cfg(feature = "digest")]
pub use dr_strange_llm::DeployFormat;

/// What a deploy import reads, and what it is told that the record does not say.
#[cfg(feature = "digest")]
#[derive(Debug, Clone)]
pub struct DeployImport {
    /// The export to read; `-` for standard input.
    pub from: String,
    /// Whose record it is.
    pub format: DeployFormat,
    /// The environment a Kubernetes export was taken in, which it does not name.
    pub environment: Option<String>,
    /// The GitLab project the deployments belong to, which they do not name.
    pub project: Option<String>,
    /// The workload a forge deployment rolled out, which it does not name.
    pub workload: Option<String>,
}

/// Import rollouts into the ops plane beside the code one (`arch/10-ops.md` §6).
///
/// Pulled, never pushed: this reads an export someone took, and is safe to run
/// on a schedule because every event's key is its source's own identity.
#[cfg(feature = "digest")]
pub fn ops_deploys(
    db: &Database,
    import: &DeployImport,
    code_plane: &str,
    apply: bool,
    out: &mut dyn Write,
) -> Result<()> {
    let text = read_export(&import.from)?;
    let what = dr_strange_llm::DeployImport {
        format: import.format,
        environment: import.environment.clone(),
        project: import.project.clone(),
        workload: import.workload.clone(),
    };
    let imported = dr_strange_llm::import_deploys(db, code_plane, &what, &text, apply)?;
    out.write_all(imported.render().as_bytes())?;
    Ok(())
}

/// What wrote a recorded run export.
#[cfg(feature = "replay")]
#[derive(Debug, Clone, Copy)]
pub enum RunFormat {
    /// Claude Code's raw API body export (`OTEL_LOG_RAW_API_BODIES=file:<dir>`).
    ClaudeCode,
    /// Codex's rollout-trace bundles (`CODEX_ROLLOUT_TRACE_ROOT=<dir>`).
    Codex,
    /// CodeBuddy Code's raw API body export (`OTEL_LOG_RAW_API_BODIES=file:<dir>`).
    CodeBuddy,
    /// pi's session files (`~/.pi/agent/sessions`).
    Pi,
}

/// What `replay import` reads.
#[cfg(feature = "replay")]
#[derive(Debug, Clone)]
pub struct RunImport {
    /// The export: a directory, for every format.
    pub path: PathBuf,
    /// What wrote it.
    pub format: RunFormat,
    /// The `[replay]` section it is read under.
    pub config: dr_strange_replay::config::Config,
    /// The agent's commit the runs were made at, as the history resolves it.
    pub rev: Option<String>,
}

/// Import recorded agent runs into `<code_plane>_runs` (ROADMAP §19).
#[cfg(feature = "replay")]
pub fn replay_import(
    db: &Database,
    import: &RunImport,
    code_plane: &str,
    apply: bool,
    out: &mut dyn Write,
) -> Result<()> {
    use dr_strange_replay::{
        checks, claude_code, codebuddy, codex, fold, noise::Noise, pi, sig::Signatures,
    };
    let judges = checks::Checks::new(&import.config.check)?;
    let (export, source) = match import.format {
        RunFormat::ClaudeCode => (
            claude_code::read(
                &import.path,
                &claude_code::noise()?.with_rules(&import.config.normalise.replace)?,
            )?,
            fold::Source::CLAUDE_CODE,
        ),
        RunFormat::Codex => (
            codex::read(
                &import.path,
                &Noise::none().with_rules(&import.config.normalise.replace)?,
            )?,
            fold::Source::CODEX,
        ),
        RunFormat::CodeBuddy => (
            codebuddy::read(
                &import.path,
                &Noise::none().with_rules(&import.config.normalise.replace)?,
            )?,
            fold::Source::CODEBUDDY,
        ),
        RunFormat::Pi => (
            pi::read(
                &import.path,
                &Noise::none().with_rules(&import.config.normalise.replace)?,
            )?,
            fold::Source::PI,
        ),
    };
    let plane = fold::RunsPlane::of(code_plane);
    let mode = if apply {
        fold::Mode::Apply
    } else {
        fold::Mode::Preview
    };
    let signatures = Signatures::new(import.config.signature.clone());
    let rev = match &import.rev {
        Some(written) => Some(dr_strange_replay::rev::resolve(db, &plane, written)?),
        None => None,
    };
    let import = fold::Import {
        source,
        export: &export,
        signatures: &signatures,
        rev: rev.as_deref(),
    };
    let folded = fold::fold(db, &plane, &import, mode)?;
    out.write_all(folded.render(&plane, &export.skipped).as_bytes())?;
    if mode == fold::Mode::Apply {
        let checked = checks::check(db, &plane, &judges, mode)?;
        out.write_all(checked.render(&plane).as_bytes())?;
    }
    Ok(())
}

/// The runs in `plane` (a code plane or its runs plane) that `listing` and
/// the selector `select` keep, listed as `listing` says.
#[cfg(feature = "replay")]
pub fn replay_runs(
    db: &Database,
    plane: &str,
    listing: dr_strange_replay::runs::Listing<'_>,
    select: Option<&str>,
    out: &mut dyn Write,
) -> Result<()> {
    use dr_strange_replay::compare::Selector;
    let runs = dr_strange_replay::fold::RunsPlane::named(plane);
    let select = select
        .map(|s| Selector::parse(s)?.resolved(db, &runs))
        .transpose()?;
    let plane = runs.open(db)?;
    let listing = dr_strange_replay::runs::Listing {
        select: select.as_ref(),
        ..listing
    };
    out.write_all(dr_strange_replay::runs::runs(&plane, &listing)?.as_bytes())?;
    Ok(())
}

/// Where the runs of `task` in `plane` (a code plane or its runs plane)
/// split, each message quoted as `quote` says.
#[cfg(feature = "replay")]
pub fn replay_diverge(
    db: &Database,
    plane: &str,
    task: &str,
    quote: dr_strange_replay::diverge::Quote,
    out: &mut dyn Write,
) -> Result<()> {
    let plane = dr_strange_replay::fold::RunsPlane::named(plane).open(db)?;
    out.write_all(dr_strange_replay::diverge::diverge(&plane, task, quote)?.as_bytes())?;
    Ok(())
}

/// One run of `plane` (a code plane or its runs plane) whole, or its message `step`.
#[cfg(feature = "replay")]
pub fn replay_show(
    db: &Database,
    plane: &str,
    run: &str,
    step: Option<usize>,
    out: &mut dyn Write,
) -> Result<()> {
    let plane = dr_strange_replay::fold::RunsPlane::named(plane).open(db)?;
    out.write_all(dr_strange_replay::show::show(&plane, run, step)?.as_bytes())?;
    Ok(())
}

/// Two executions in `plane` (a code plane or its runs plane), task by task.
#[cfg(feature = "replay")]
pub fn replay_diff(
    db: &Database,
    plane: &str,
    sides: &dr_strange_replay::diff::Sides<'_>,
    out: &mut dyn Write,
) -> Result<()> {
    let plane = dr_strange_replay::fold::RunsPlane::named(plane).open(db)?;
    out.write_all(dr_strange_replay::diff::diff(&plane, sides)?.as_bytes())?;
    Ok(())
}

/// The two sides `replay compare` sets against each other, as selectors.
#[cfg(feature = "replay")]
#[derive(Debug, Clone, Copy)]
pub struct Sides<'a> {
    /// Side A.
    pub a: &'a str,
    /// Side B.
    pub vs: &'a str,
}

/// Compares two sets of a runs plane's runs (ROADMAP §19).
#[cfg(feature = "replay")]
pub fn replay_compare(
    db: &Database,
    plane: &str,
    sides: Sides<'_>,
    task: Option<&str>,
    out: &mut dyn Write,
) -> Result<()> {
    use dr_strange_replay::compare::{Selector, compare};
    let runs = dr_strange_replay::fold::RunsPlane::named(plane);
    let a = Selector::parse(sides.a)?.resolved(db, &runs)?;
    let b = Selector::parse(sides.vs)?.resolved(db, &runs)?;
    let plane = runs.open(db)?;
    out.write_all(compare(&plane, &a, &b, task)?.as_bytes())?;
    Ok(())
}

/// A chat provider asked a judge's prompts.
#[cfg(feature = "replay")]
struct ChatJudge(dr_strange_llm::OpenAiProvider);

#[cfg(feature = "replay")]
impl dr_strange_replay::judge::Model for ChatJudge {
    fn name(&self) -> String {
        self.0.model().to_string()
    }

    fn ask(&self, system: &str, user: &str) -> std::result::Result<String, String> {
        use dr_strange_llm::Chat;
        self.0
            .complete(system, user)
            .map(|r| r.text)
            .map_err(|e| e.to_string())
    }
}

/// Puts every run to every `[[replay.judge]]`: a preview tallies the cache and
/// asks nothing; apply asks each judge's model for what is missing.
#[cfg(feature = "replay")]
pub fn replay_judge(
    db: &Database,
    plane: &str,
    config: &dr_strange_replay::config::Config,
    apply: bool,
    out: &mut dyn Write,
) -> Result<()> {
    use dr_strange_replay::judge::Model;
    let mut models: ahash::AHashMap<String, Box<dyn Model>> = ahash::AHashMap::new();
    for rule in config.judge.iter().filter(|r| !r.is_empty()) {
        // Built even for a preview: the cache is keyed by the model's name, and building asks nothing.
        let provider = dr_strange_llm::build_provider(
            rule.provider.as_deref().unwrap_or("openai"),
            rule.model.as_deref(),
            None,
            None,
            false,
        )?;
        models.insert(rule.name.clone(), Box::new(ChatJudge(provider)));
    }
    replay_judge_with(db, plane, config, &models, apply, out)
}

/// [`replay_judge`] with the models given.
#[cfg(feature = "replay")]
fn replay_judge_with(
    db: &Database,
    plane: &str,
    config: &dr_strange_replay::config::Config,
    models: &ahash::AHashMap<String, Box<dyn dr_strange_replay::judge::Model>>,
    apply: bool,
    out: &mut dyn Write,
) -> Result<()> {
    use dr_strange_replay::{fold, judge};
    let judges = judge::Judges::new(&config.judge, &config.check)?;
    let plane = fold::RunsPlane::named(plane);
    let mode = if apply {
        fold::Mode::Apply
    } else {
        fold::Mode::Preview
    };
    let judged = judge::judge(db, &plane, &judges, models, mode)?;
    out.write_all(judged.render(&plane).as_bytes())?;
    Ok(())
}

/// Judges every run in a runs plane with `[[replay.check]]`, or the `outcome`
/// check when there is none, storing the verdicts on apply.
#[cfg(feature = "replay")]
pub fn replay_check(
    db: &Database,
    plane: &str,
    config: &dr_strange_replay::config::Config,
    apply: bool,
    out: &mut dyn Write,
) -> Result<()> {
    use dr_strange_replay::{checks, fold};
    let judges = checks::Checks::new(&config.check)?;
    let plane = fold::RunsPlane::named(plane);
    let mode = if apply {
        fold::Mode::Apply
    } else {
        fold::Mode::Preview
    };
    let checked = checks::check(db, &plane, &judges, mode)?;
    out.write_all(checked.render(&plane).as_bytes())?;
    Ok(())
}

/// `drsg replay forget`: removes runs, keeping what other runs share.
#[cfg(feature = "replay")]
pub fn replay_forget(
    db: &Database,
    plane: &str,
    runs: &[String],
    apply: bool,
    out: &mut dyn Write,
) -> Result<()> {
    use dr_strange_replay::{fold, forget};
    let plane = fold::RunsPlane::named(plane);
    let mode = if apply {
        fold::Mode::Apply
    } else {
        fold::Mode::Preview
    };
    let forgotten = forget::forget(db, &plane, runs, mode)?;
    out.write_all(forgotten.render(&plane).as_bytes())?;
    Ok(())
}

/// What `replay stamp` is asked to do.
#[cfg(feature = "replay")]
pub struct RunStamp<'a> {
    /// The code plane, or the runs plane beside it.
    pub plane: &'a str,
    /// The runs: names, keys, `tree:<prefix>` or `prefix:<name>`.
    pub runs: &'a [String],
    /// The commit, as written.
    pub rev: Option<&'a str>,
    /// Parameter values for their answers, each `path=value`.
    pub params: &'a [String],
    /// Whether to write it.
    pub apply: bool,
}

/// `replay stamp`: gives runs a commit, resolved through the history, or
/// their answers parameter values, by hand.
#[cfg(feature = "replay")]
pub fn replay_stamp(db: &Database, stamp: &RunStamp<'_>, out: &mut dyn Write) -> Result<()> {
    use dr_strange_replay::{fold, rev};
    let plane = fold::RunsPlane::named(stamp.plane);
    let by_hand = dr_strange_replay::stamp::ByHand {
        runs: stamp.runs.to_vec(),
        rev: stamp.rev.map(|r| rev::resolve(db, &plane, r)).transpose()?,
        params: stamp.params.to_vec(),
    };
    let mode = if stamp.apply {
        fold::Mode::Apply
    } else {
        fold::Mode::Preview
    };
    let stamped = dr_strange_replay::stamp::by_hand(db, &plane, &by_hand, mode)?;
    out.write_all(stamped.as_bytes())?;
    Ok(())
}

/// Gives the runs recorded beside `plane` on uncommitted code the commit
/// whose tree they ran, now that one may exist; a failure is logged.
#[cfg(all(feature = "digest", feature = "replay"))]
fn settle_runs(db: &Database, plane: &str, dir: &Path) {
    let runs = dr_strange_replay::fold::RunsPlane::of(plane);
    match dr_strange_replay::stamp::settle(db, &runs, dir) {
        Ok(settled) => {
            for (run, sha) in settled {
                tracing::info!(run, commit = %&sha[..12.min(sha.len())], "run settled on its commit");
            }
        }
        Err(e) => tracing::warn!(
            error = format!("{e:#}"),
            "settling runs on their commits failed"
        ),
    }
}

/// Nothing to settle in a build without replay.
#[cfg(all(feature = "digest", not(feature = "replay")))]
fn settle_runs(_: &Database, _: &str, _: &Path) {}

/// The export `--from` names, or standard input for `-`.
#[cfg(feature = "digest")]
fn read_export(from: &str) -> Result<String> {
    if from == "-" {
        std::io::read_to_string(std::io::stdin()).context("reading standard input")
    } else {
        std::fs::read_to_string(from).with_context(|| format!("reading {from}"))
    }
}

/// The running drsg `ops deploys --server` hands its import to.
#[cfg(feature = "digest")]
pub struct DeployServer<'a> {
    /// Where it is, as `http://host:port`.
    pub url: &'a str,
    /// The token it is called with.
    pub token: Option<&'a str>,
    /// How the call is routed: the proxy and address guard the config names.
    pub net: &'a dr_strange_web::fetch::Network,
}

/// [`ops_deploys`] run by a server through `ops.deploys`, for the database a
/// running drsg holds and the CLI cannot open; prints what the server read.
#[cfg(feature = "digest")]
pub fn ops_deploys_on(
    server: &DeployServer<'_>,
    import: &DeployImport,
    code_plane: &str,
    apply: bool,
    out: &mut dyn Write,
) -> Result<()> {
    let params = json!({
        "plane": code_plane,
        "format": import.format,
        "export": read_export(&import.from)?,
        "environment": import.environment,
        "project": import.project,
        "workload": import.workload,
        "apply": apply,
    });
    let answer =
        dr_strange_web::attach::call(server.net, server.url, server.token, "ops.deploys", params)
            .map_err(|e| anyhow!("{e}"))?;
    let text = answer["text"]
        .as_str()
        .ok_or_else(|| anyhow!("{} answered ops.deploys without its text", server.url))?;
    out.write_all(text.as_bytes())?;
    Ok(())
}

/// A loopback drsg that answers one call with `reply`, keeping the request
/// as it arrived — head and body — for the test to read.
#[cfg(all(test, feature = "digest"))]
pub(crate) fn one_call_server(reply: String) -> (String, std::thread::JoinHandle<String>) {
    use std::io::{BufReader, Read};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let served = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(&stream);
        let (mut request, mut len) = (String::new(), 0usize);
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                break;
            }
            if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                len = v.trim().parse().unwrap();
            }
            request.push_str(&line);
        }
        let mut body = vec![0u8; len];
        reader.read_exact(&mut body).unwrap();
        request.push_str(&String::from_utf8(body).unwrap());
        let mut stream = &stream;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
            reply.len()
        )
        .unwrap();
        request
    });
    (url, served)
}

/// The ops readers' facts, into the plane beside the code one.
///
/// Nothing asked for this plane, so it is created only when there is something
/// to put in it — a tree with no manifests leaves no empty `_ops` behind.
#[cfg(feature = "digest")]
fn apply_ops(
    db: &Database,
    code_plane: &str,
    ops: &mut dr_strange_llm::DigestResult,
    out: &mut dyn Write,
) -> Result<()> {
    if ops.nodes.is_empty() && ops.edges.is_empty() {
        return Ok(());
    }
    let name = dr_strange_llm::ops_plane_name(code_plane);
    if db.plane(&name).is_err() {
        db.create_plane(&name, Properties::new())?;
    }
    let plane = db.plane(&name)?;
    // An address that named no key is matched against what the plane holds —
    // before the write, so the edge it draws is written with the rest.
    let joined = dr_strange_llm::join_scrape_targets(&mut ops.nodes, &mut ops.edges, Some(&plane))?;
    if joined.any() {
        writeln!(
            out,
            "ops: {} scrape target(s) joined, {} ambiguous, {} unmatched",
            joined.matched, joined.ambiguous, joined.unmatched
        )?;
    }
    // What one reader named and no other declared, dropped the way a fold
    // drops it rather than failing the ingest over it.
    let dangling = dr_strange_llm::drop_dangling_ops(ops, &plane)?;
    if dangling > 0 {
        writeln!(
            out,
            "  {dangling} ops edge(s) named a key this tree does not declare, and were not written"
        )?;
    }
    let mut txn = plane.write()?;
    let stats = ops.apply(&plane, &mut txn)?;
    txn.commit()?;
    writeln!(
        out,
        "ops: wrote {} node(s), {} edge(s) → plane '{name}'",
        stats.written.nodes, stats.written.edges
    )?;
    if !stats.skipped.is_empty() {
        writeln!(
            out,
            "  {} already there, left untouched",
            stats.skipped.len()
        )?;
    }
    Ok(())
}

/// The second half of digesting a checkout: its **history**, into its own
/// plane (ROADMAP §11).
///
/// Separate from the code digest in every way that matters — a different
/// plugin, a different grant (the git directory, not the working tree), a
/// different plane, and never a model call — so it is a stage of its own
/// rather than a branch inside one. Its caller reports a failure here instead
/// of propagating it: losing the code digest because a repository could not be
/// read would be the wrong trade.
#[cfg(feature = "digest")]
fn digest_history(
    db: &Database,
    args: &DigestArgs,
    plugins: &dr_strange_llm::Plugins,
    out: &mut dyn Write,
) -> Result<()> {
    let dir = Path::new(args.source);
    if !dir.is_dir() {
        return Ok(()); // a document or a URL has no repository behind it
    }
    match dr_strange_llm::git_dir(dir) {
        dr_strange_llm::GitDir::Here(_) => {}
        dr_strange_llm::GitDir::Elsewhere(why) => {
            writeln!(out, "history: {why}")?;
            return Ok(());
        }
        dr_strange_llm::GitDir::None => return Ok(()),
    }

    let facts = match dr_strange_llm::route_repository(dir, plugins)? {
        Some(facts) => facts,
        // A repository, but nothing installed that reads one. Said plainly and
        // once: the digest that just succeeded is not diminished by it.
        None => {
            writeln!(
                out,
                "history: {} is a git repository, but no `{}` plugin is installed — \
                 `drsg plugin install {}` adds one",
                dir.display(),
                dr_strange_llm::REPO_PLUGIN,
                dr_strange_llm::REPO_PLUGIN
            )?;
            return Ok(());
        }
    };

    let plane = args
        .git_plane
        .map(str::to_string)
        .unwrap_or_else(|| dr_strange_llm::git_plane_name(args.plane));
    writeln!(
        out,
        "history: {} node(s), {} edge(s) → plane '{plane}'",
        facts.nodes.len(),
        facts.edges.len()
    )?;
    for note in &facts.report.notes {
        writeln!(out, "  note: {note}")?;
    }

    if !args.apply {
        for n in facts.nodes.iter().take(6) {
            writeln!(out, "  [{}] {}", n.label, n.key)?;
        }
        if facts.nodes.len() > 6 {
            writeln!(out, "  … and {} more", facts.nodes.len() - 6)?;
        }
        writeln!(out, "  dry run — re-run with --apply to write")?;
        return Ok(());
    }

    if db.plane(&plane).is_err() {
        db.create_plane(&plane, Properties::new())?;
        writeln!(out, "  created plane '{plane}'")?;
    }
    let stats = dr_strange_llm::write_history(db, &plane, &facts)?;
    writeln!(
        out,
        "  applied: {} new, {} updated, {} edge(s) written",
        stats.nodes_created, stats.nodes_patched, stats.edges_created
    )?;
    // Every one of these is a silence worth breaking: a key this plugin does
    // not own, an edge that resolved to nothing, a stale edge removed.
    if stats.nodes_skipped > 0 {
        writeln!(
            out,
            "  {} key(s) left alone — the plane holds them on nodes this plugin \
             does not own",
            stats.nodes_skipped
        )?;
    }
    if stats.edges_deleted > 0 || stats.edges_dropped > 0 {
        writeln!(
            out,
            "  {} stale edge(s) replaced, {} dropped for an endpoint outside the plane",
            stats.edges_deleted, stats.edges_dropped
        )?;
    }
    Ok(())
}

// ---- import / export -----------------------------------------------------

/// An edge endpoint reference in the JSONL: `{prefix}_key` (external key) or
/// `{prefix}` (numeric node id, as `export` emits).
enum Ref {
    Key(String),
    Id(u64),
}

/// What [`import`] does when an incoming node's external key already exists in
/// the target plane.
///
/// The clap surface over the engine's own [`dr_strange_core::OnConflict`],
/// which decides and applies all three. Kept separate only so `clap` stays
/// out of the engine's dependencies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum OnConflict {
    /// Write nothing and report the offending keys. The default: a colliding
    /// key usually means the same file was imported twice.
    Error,
    /// Keep the existing node as it is and drop the incoming one. Edges in the
    /// file still resolve to the node already in the plane.
    Skip,
    /// Overwrite the existing node's properties from the incoming line, and
    /// its labels when the line carries a non-empty `labels`. Properties the
    /// line omits are left alone — soft schema, so absence is not a deletion.
    Update,
}

impl From<OnConflict> for dr_strange_core::OnConflict {
    fn from(c: OnConflict) -> Self {
        match c {
            OnConflict::Error => Self::Error,
            OnConflict::Skip => Self::Skip,
            OnConflict::Update => Self::Update,
        }
    }
}

/// Imports JSONL: each line is a node `{"id"?, "labels":[…], "external_key"?,
/// "properties"?}` or an edge `{"src_key"|"src", "dst_key"|"dst", "type",
/// "properties"?}` (an edge line is one carrying `type`).
///
/// Uses the bulk-load fast path: the whole file is buffered, nodes are loaded
/// in one batch, then edge endpoints are resolved — by external key, or by
/// remapping the exported numeric `id` to the node's freshly-assigned one —
/// and edges are bulk-written. Endpoints must resolve within this batch or
/// already exist in the plane; keys are assumed fresh (as bulk load requires).
/// One JSONL import, buffered whole: `bulk_load` needs the batch up front, and
/// a node's id is only known after the load, so the edges wait for it.
struct Batch {
    old_ids: Vec<Option<u64>>,
    keys: Vec<Option<String>>,
    labels: Vec<Vec<String>>,
    node_props: Vec<Properties>,
    edges: Vec<(Ref, Ref, String, Properties)>,
}

/// Read the file into that batch. A line carrying `type` is an edge; anything
/// else is a node.
fn read_jsonl(reader: impl BufRead) -> Result<Batch> {
    let mut b = Batch {
        old_ids: Vec::new(),
        keys: Vec::new(),
        labels: Vec::new(),
        node_props: Vec::new(),
        edges: Vec::new(),
    };
    for (lineno, line) in reader.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let ctx = || format!("line {}", lineno + 1);
        let value: Value =
            serde_json::from_str(&line).with_context(|| format!("{}: bad JSON", ctx()))?;
        let obj = value
            .as_object()
            .ok_or_else(|| anyhow!("{}: expected a JSON object", ctx()))?;

        if obj.contains_key("type") {
            let src = parse_ref(obj, "src").with_context(ctx)?;
            let dst = parse_ref(obj, "dst").with_context(ctx)?;
            let ty = obj
                .get("type")
                .and_then(|t| t.as_str())
                .with_context(|| format!("{}: edge missing `type`", ctx()))?
                .to_string();
            b.edges.push((src, dst, ty, edge_props(obj)?));
        } else {
            b.old_ids.push(obj.get("id").and_then(Value::as_u64));
            b.keys.push(
                obj.get("external_key")
                    .and_then(|k| k.as_str())
                    .map(str::to_string),
            );
            b.labels.push(
                obj.get("labels")
                    .and_then(|l| l.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default(),
            );
            b.node_props.push(edge_props(obj)?);
        }
    }
    Ok(b)
}

/// The `--on-conflict error` refusal: nothing is written, and the message
/// names a few of the colliding keys rather than all of them — a doubled file
/// collides on every line, and a thousand-key error helps nobody.
fn refuse_conflicts(
    keys: &[Option<String>],
    conflicted: &[(usize, NodeId)],
    plane_name: &str,
) -> Result<()> {
    let mut names: Vec<&str> = conflicted
        .iter()
        .filter_map(|&(i, _)| keys[i].as_deref())
        .collect();
    names.sort_unstable();
    let shown = names.iter().take(5).copied().collect::<Vec<_>>().join(", ");
    let more = names.len().saturating_sub(5);
    let tail = if more > 0 {
        format!(" (and {more} more)")
    } else {
        String::new()
    };
    bail!(
        "{} external key(s) already exist in plane `{plane_name}`: {shown}{tail}. \
         Nothing was imported — re-run with `--on-conflict skip` to keep the \
         existing nodes, or `--on-conflict update` to overwrite them.",
        names.len()
    );
}

pub fn import(
    db: &Database,
    plane_name: &str,
    reader: impl BufRead,
    on_conflict: OnConflict,
    out: &mut dyn Write,
) -> Result<()> {
    let p = plane(db, plane_name)?;

    let Batch {
        old_ids,
        keys,
        labels,
        mut node_props,
        edges,
    } = read_jsonl(reader)?;

    let mut txn = p.write()?;

    // `Error` is settled before anything is written. The engine refuses on the
    // first collision it meets, which is the right answer but a poor message:
    // a refusal is far more use when it names every key the file would have
    // trodden on. Scanned under the open write transaction, so no other writer
    // can land between the check and the load.
    if on_conflict == OnConflict::Error {
        let mut conflicted: Vec<(usize, NodeId)> = Vec::new();
        for (i, key) in keys.iter().enumerate() {
            if let Some(key) = key
                && let Some(node) = p.node_by_key(key)?
            {
                conflicted.push((i, node.id));
            }
        }
        if !conflicted.is_empty() {
            refuse_conflicts(&keys, &conflicted, plane_name)?;
        }
    }

    // Node phase (fast path): one batch, the engine deciding what to do with a
    // key a live node already owns and reporting what each line resolved to.
    let label_refs: Vec<Vec<&str>> = labels
        .iter()
        .map(|ls| ls.iter().map(String::as_str).collect())
        .collect();
    let bnodes: Vec<BulkNode> = (0..keys.len())
        .map(|i| BulkNode {
            external_key: keys[i].as_deref(),
            labels: &label_refs[i],
            props: std::mem::take(&mut node_props[i]),
        })
        .collect();
    let stats = txn.bulk_upsert(bnodes, Vec::new(), on_conflict.into())?;
    let n_nodes = stats.nodes;

    // Maps from this batch's identifiers to the node ids edges must resolve to.
    // A skipped or updated line names a real node too, so edges in this file
    // reach the one already in the plane rather than failing — which is why
    // this reads the engine's positional resolution rather than a range.
    let mut old_to_new = AHashMap::new();
    let mut key_to_new = AHashMap::new();
    for (i, id) in stats.node_ids.iter().copied().enumerate() {
        if let Some(o) = old_ids[i] {
            old_to_new.insert(o, id);
        }
        if let Some(k) = &keys[i] {
            key_to_new.insert(k.clone(), id);
        }
    }

    // Resolve + validate every endpoint, then bulk-write the edges by id.
    let mut bedges: Vec<BulkEdgeById> = Vec::with_capacity(edges.len());
    for (src, dst, ty, props) in &edges {
        bedges.push(BulkEdgeById {
            src: resolve(src, &key_to_new, &old_to_new, &p)?,
            dst: resolve(dst, &key_to_new, &old_to_new, &p)?,
            ty,
            props: props.clone(),
        });
    }
    let n_edges = txn.bulk_load_edges(bedges)?;

    txn.commit()?;
    // Report the collisions rather than folding them into the node count: a
    // silent "imported 2 nodes" after skipping both is how you end up trusting
    // an import that did nothing.
    let (verb, n_conflicted) = match on_conflict {
        OnConflict::Skip => ("skipped", stats.existing.len()),
        OnConflict::Update => ("updated", stats.existing.len()),
        OnConflict::Error => ("skipped", 0),
    };
    tracing::info!(
        plane = plane_name,
        nodes = n_nodes,
        edges = n_edges,
        existing = n_conflicted,
        "imported JSONL into plane",
    );
    let tail = if n_conflicted > 0 {
        format!(", {n_conflicted} existing {verb}")
    } else {
        String::new()
    };
    writeln!(out, "imported {n_nodes} nodes, {n_edges} edges{tail}")?;
    Ok(())
}

fn edge_props(obj: &serde_json::Map<String, Value>) -> Result<Properties> {
    Ok(obj
        .get("properties")
        .map(jsonio::json_to_properties)
        .transpose()?
        .unwrap_or_default())
}

fn parse_ref(obj: &serde_json::Map<String, Value>, prefix: &str) -> Result<Ref> {
    if let Some(key) = obj.get(&format!("{prefix}_key")).and_then(|v| v.as_str()) {
        Ok(Ref::Key(key.to_string()))
    } else if let Some(id) = obj.get(prefix).and_then(|v| v.as_u64()) {
        Ok(Ref::Id(id))
    } else {
        bail!("edge missing `{prefix}_key` or `{prefix}`")
    }
}

/// Resolves a reference to a node id, validating existence: a batch key/id
/// maps to the freshly-assigned id; otherwise it must already exist in the
/// plane (a committed key, or a live node id).
fn resolve(
    r: &Ref,
    key_to_new: &AHashMap<String, NodeId>,
    old_to_new: &AHashMap<u64, NodeId>,
    p: &PlaneHandle,
) -> Result<NodeId> {
    match r {
        Ref::Key(k) => {
            if let Some(&id) = key_to_new.get(k) {
                return Ok(id);
            }
            p.node_by_key(k)?
                .map(|n| n.id)
                .ok_or_else(|| anyhow!("edge references unknown key '{k}'"))
        }
        Ref::Id(o) => {
            if let Some(&id) = old_to_new.get(o) {
                return Ok(id);
            }
            let id = NodeId(*o);
            if p.node(id)?.is_some() {
                Ok(id)
            } else {
                bail!("edge references unknown node id {o}")
            }
        }
    }
}

/// Exports a plane as JSONL: node lines then edge lines (id-based).
pub fn export(db: &Database, plane_name: &str, out: &mut dyn Write) -> Result<()> {
    let p = plane(db, plane_name)?;
    for node in p.query().scan_all().nodes()? {
        writeln!(out, "{}", jsonio::node_to_json(&node))?;
    }
    // Edges: walk every node's out-adjacency, emit each edge once.
    for node in p.query().scan_all().nodes()? {
        for n in p.neighbors(node.id, Dir::Out, None)? {
            if let Some(edge) = p.edge(n.edge)? {
                writeln!(
                    out,
                    "{}",
                    json!({
                        "id": edge.id.0,
                        "src": edge.src.0,
                        "dst": edge.dst.0,
                        "type": edge.ty,
                        "properties": jsonio::properties_to_json(&edge.properties),
                    })
                )?;
            }
        }
    }
    Ok(())
}

/// `drsg snapshot <out>` — write a consistent, whole-database snapshot bundle
/// (ROADMAP §6) to a file. Restore it into a fresh database with `drsg restore`.
pub fn snapshot(db: &Database, out_path: &Path, out: &mut dyn Write) -> Result<()> {
    let file = std::fs::File::create(out_path)
        .with_context(|| format!("creating snapshot at {}", out_path.display()))?;
    let stats = db
        .snapshot(std::io::BufWriter::new(file))
        .context("writing snapshot")?;
    writeln!(
        out,
        "snapshot: {} planes · {} nodes · {} edges @ seq {} -> {}",
        stats.planes,
        stats.nodes,
        stats.edges,
        stats.seq,
        out_path.display()
    )?;
    Ok(())
}

/// `drsg restore <in>` — restore a snapshot bundle into the `--db` database,
/// which must be empty (ROADMAP §6). Preserves ids, the commit sequence, and
/// the built search indexes.
pub fn restore(db: &Database, in_path: &Path, out: &mut dyn Write) -> Result<()> {
    let file = std::fs::File::open(in_path)
        .with_context(|| format!("opening snapshot at {}", in_path.display()))?;
    let stats = db
        .restore(std::io::BufReader::new(file))
        .context("restoring snapshot")?;
    writeln!(
        out,
        "restored: {} planes · {} nodes · {} edges @ seq {}",
        stats.planes, stats.nodes, stats.edges, stats.seq
    )?;
    Ok(())
}

/// How much a command says about the files it read (issue #36).
///
/// A newtype rather than a bare `u8` so the levels are named once here instead
/// of as `>= 2` at every call site.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Verbosity(u8);

impl Verbosity {
    /// From clap's repeat count.
    pub fn new(count: u8) -> Self {
        Self(count)
    }

    // The three levels are read only by `report_files`, which only a build
    // that can digest has.
    /// `-v`: how many files were read, of how many.
    #[cfg(feature = "digest")]
    fn counts(self) -> bool {
        self.0 >= 1
    }

    /// `-vv`: which files an ignore rule withheld, and which rule.
    #[cfg(feature = "digest")]
    fn withheld(self) -> bool {
        self.0 >= 2
    }

    /// `-vvv`: every file, and what read it.
    #[cfg(feature = "digest")]
    fn every_file(self) -> bool {
        self.0 >= 3
    }
}

/// What the walk read, for the server's log.
///
/// The daemon's counterpart to `report_files`: same numbers, same warning, but
/// as events rather than lines on a stdout nobody is reading. A walk that fails
/// here is not worth failing the rebuild for — the rebuild itself walks, and
/// will report the real error.
#[cfg(feature = "digest")]
fn trace_walk(host: &dr_strange_llm::LocalFiles, dir: &Path) {
    let report = match host.report() {
        Ok(r) => r,
        Err(e) => {
            tracing::debug!(error = format!("{e:#}"), "could not account for the walk");
            return;
        }
    };
    let (read, total) = (report.admitted.len(), report.total);
    tracing::info!(dir = %dir.display(), read, total, "walked the tree");
    if report.skipped_share() >= OVER_EXCLUDED && !report.skipped.is_empty() {
        let named = report
            .culprits()
            .iter()
            .map(|(f, n)| format!("{} ({n})", f.display()))
            .collect::<Vec<_>>()
            .join(", ");
        tracing::warn!(
            withheld = report.skipped.len(),
            total,
            by = %named,
            "most of the tree was withheld by ignore rules — `--ignore-files` chooses which apply"
        );
    }
}

/// The share of a tree that has to be withheld before it is said unasked.
///
/// Half. A repository that declares away most of itself is either doing
/// something deliberate — a vendored monorepo subtree — or has the bug this
/// threshold exists to catch, and both are worth one line.
#[cfg(feature = "digest")]
const OVER_EXCLUDED: f64 = 0.5;

/// Say what the walk read, at the level asked for, and warn when a tree is
/// mostly withheld whether or not anything was asked.
///
/// The warning is not gated on verbosity: nine nodes where six thousand were
/// expected is exactly the case where nobody thought to pass a flag.
#[cfg(feature = "digest")]
fn report_files(
    report: &dr_strange_llm::WalkReport,
    plugins: Option<&dr_strange_llm::Plugins>,
    handler: Option<&str>,
    v: Verbosity,
    out: &mut dyn Write,
) -> Result<()> {
    let read = report.admitted.len();
    let total = report.total;
    let pct = |n: usize| {
        if total == 0 {
            100.0
        } else {
            n as f64 * 100.0 / total as f64
        }
    };

    if v.counts() {
        writeln!(out, "read {read} of {total} files ({:.1}%)", pct(read))?;
    }

    if v.every_file() {
        for path in &report.admitted {
            let name = path.display().to_string();
            match plugins {
                Some(p) => {
                    let by = dr_strange_llm::owner_of(p, &name, handler)
                        .unwrap_or_else(|| "document reader".to_string());
                    writeln!(out, "  read     {name}  [{by}]")?;
                }
                // `init` has loaded no plugins yet, and loading them to name a
                // handler would cost more than the name is worth.
                None => writeln!(out, "  read     {name}")?,
            }
        }
    }
    if v.withheld() {
        for s in &report.skipped {
            writeln!(out, "  withheld {}  {}", s.path.display(), s.reason)?;
        }
    }

    // Named files, not just a count: the one thing the operator needs is which
    // file to go and edit.
    if report.skipped_share() >= OVER_EXCLUDED && !report.skipped.is_empty() {
        let culprits = report.culprits();
        let named = culprits
            .iter()
            .map(|(f, n)| format!("{} ({n})", f.display()))
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(
            out,
            "warning: {} of {total} files were withheld by ignore rules — {named}. \
             If that is not what you meant, `--ignore-files` chooses which of them apply.",
            report.skipped.len()
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(feature = "replay")]
    fn replay_forget_previews_then_removes_a_run_and_names_an_unknown_one() {
        let db = Database::in_memory().unwrap();
        let import = RunImport {
            path: Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../dr-strange-replay/tests/fixtures/claude-code"),
            format: RunFormat::ClaudeCode,
            config: Default::default(),
            rev: None,
        };
        cap(|o| replay_import(&db, &import, "code", true, o));
        let run = db
            .plane("code_runs")
            .unwrap()
            .query()
            .scan_label("Run")
            .nodes()
            .unwrap()[0]
            .external_key
            .clone()
            .unwrap();
        let names = [run.clone(), "nope".to_string()];
        let dry = cap(|o| replay_forget(&db, "code", &names, false, o));
        assert!(
            dry.starts_with("would forget 1 run(s) in `code_runs`"),
            "{dry}"
        );
        assert!(dry.contains("no run named `nope`"), "{dry}");
        let done = cap(|o| replay_forget(&db, "code", &names[..1], true, o));
        assert!(done.starts_with("forgot 1 run(s)"), "{done}");
        let listed = cap(|o| replay_runs(&db, "code", Default::default(), None, o));
        assert!(listed.contains("2 run(s)"), "{listed}");
    }

    #[test]
    #[cfg(feature = "replay")]
    fn replay_stamp_resolves_the_commit_then_marks_the_run_by_hand() {
        let db = Database::in_memory().unwrap();
        let import = RunImport {
            path: Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../dr-strange-replay/tests/fixtures/claude-code"),
            format: RunFormat::ClaudeCode,
            config: Default::default(),
            rev: None,
        };
        cap(|o| replay_import(&db, &import, "code", true, o));
        let run = db
            .plane("code_runs")
            .unwrap()
            .query()
            .scan_label("Run")
            .nodes()
            .unwrap()[0]
            .external_key
            .clone()
            .unwrap();
        let runs = [run];
        let mut stamp = RunStamp {
            plane: "code",
            runs: &runs,
            rev: Some("CAFE1234"),
            params: &[],
            apply: false,
        };
        let dry = cap(|o| replay_stamp(&db, &stamp, o));
        assert!(
            dry.starts_with("would stamp 1 run(s) in `code_runs` @ cafe1234"),
            "{dry}"
        );
        stamp.apply = true;
        cap(|o| replay_stamp(&db, &stamp, o));
        let listed = cap(|o| replay_runs(&db, "code", Default::default(), None, o));
        assert!(listed.contains("@ cafe1234 (by hand)"), "{listed}");
        stamp.rev = Some("main");
        let err = replay_stamp(&db, &stamp, &mut Vec::new()).unwrap_err();
        assert!(err.to_string().contains("code_git"), "{err}");
        stamp.rev = None;
        let err = replay_stamp(&db, &stamp, &mut Vec::new()).unwrap_err();
        assert!(err.to_string().contains("or both"), "{err}");
        let params = ["thinking.type=disabled".to_string()];
        stamp.params = &params;
        let none = cap(|o| replay_stamp(&db, &stamp, o));
        assert!(
            none.starts_with("stamped `thinking.type=\"disabled\"` on 0 answer(s) of 1 run(s)"),
            "an import kept no body to serve: {none}"
        );
    }

    #[test]
    #[cfg(feature = "replay")]
    fn replay_import_previews_then_writes_then_finds_every_run_present() {
        let db = Database::in_memory().unwrap();
        let import = RunImport {
            path: Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../dr-strange-replay/tests/fixtures/claude-code"),
            format: RunFormat::ClaudeCode,
            config: Default::default(),
            rev: None,
        };
        let dry = cap(|o| replay_import(&db, &import, "code", false, o));
        assert!(
            dry.starts_with("3 run(s) added, 0 already present"),
            "{dry}"
        );
        assert!(dry.contains("pass --apply"), "{dry}");
        assert!(
            db.plane("code_runs").is_err(),
            "a dry run created the plane"
        );

        let applied = cap(|o| replay_import(&db, &import, "code", true, o));
        assert!(applied.contains("into `code_runs`"), "{applied}");
        assert!(!applied.contains("dry run"), "{applied}");
        let again = cap(|o| replay_import(&db, &import, "code", true, o));
        assert!(
            again.starts_with("0 run(s) added, 3 already present: 0 node(s), 0 edge(s)"),
            "{again}"
        );
        let listed = cap(|o| replay_runs(&db, "code", Default::default(), None, o));
        assert!(
            listed.starts_with("`code_runs`: 3 run(s) of 1 task(s)"),
            "{listed}"
        );
        let split = cap(|o| replay_diverge(&db, "code", "data", Default::default(), o));
        assert!(split.contains("2 branches at the environment"), "{split}");
        let none = cap(|o| replay_runs(&db, "code", Default::default(), Some("served=replay"), o));
        assert!(none.contains(": 0 run(s) of 0 task(s)"), "{none}");
        assert!(
            replay_runs(
                &db,
                "code",
                Default::default(),
                Some("model"),
                &mut Vec::new()
            )
            .is_err(),
            "a selector without `=` is refused"
        );
        let shown = cap(|o| replay_show(&db, "code", "run:none", None, o));
        assert!(shown.contains("no run is keyed `run:none`"), "{shown}");
        let sides = dr_strange_replay::diff::Sides {
            a: "nope",
            b: "nope",
            ..Default::default()
        };
        let diffed = cap(|o| replay_diff(&db, "code", &sides, o));
        assert!(
            diffed.contains("no declared name is or begins `nope`"),
            "{diffed}"
        );
    }

    #[test]
    #[cfg(feature = "replay")]
    fn replay_runs_on_a_plane_with_none_says_how_to_import() {
        let db = Database::in_memory().unwrap();
        let err = replay_runs(&db, "code", Default::default(), None, &mut Vec::new()).unwrap_err();
        assert!(err.to_string().contains("drsg replay import"), "{err}");
    }

    /// Fails every prompt it is asked.
    #[cfg(feature = "replay")]
    struct Fails;

    #[cfg(feature = "replay")]
    impl dr_strange_replay::judge::Model for Fails {
        fn name(&self) -> String {
            "fails".into()
        }

        fn ask(&self, _: &str, _: &str) -> std::result::Result<String, String> {
            Ok("FAIL\nwrong region".into())
        }
    }

    #[test]
    #[cfg(feature = "replay")]
    fn replay_judge_previews_then_asks_and_refuses_a_bad_judge() {
        use dr_strange_replay::config::{CheckRule, Config, JudgeRule};
        use dr_strange_replay::judge::Model;
        let config = Config {
            check: vec![CheckRule {
                name: "south".into(),
                final_matches: Some("(?i)south".into()),
                grounded_numbers: false,
            }],
            judge: vec![JudgeRule {
                name: "right".into(),
                rubric: "Names the leading region.".into(),
                against: Some("south".into()),
                ..JudgeRule::default()
            }],
            ..Config::default()
        };
        let db = Database::in_memory().unwrap();
        let import = RunImport {
            path: Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../dr-strange-replay/tests/fixtures/claude-code"),
            format: RunFormat::ClaudeCode,
            config: config.clone(),
            rev: None,
        };
        cap(|o| replay_import(&db, &import, "code", true, o));

        let none = cap(|o| replay_judge(&db, "code", &Config::default(), true, o));
        assert!(
            none.contains("no judges: no run is put to a model"),
            "{none}"
        );
        let preview = cap(|o| replay_judge(&db, "code", &config, false, o));
        assert!(preview.contains("3 model call(s) needed"), "{preview}");

        let models: ahash::AHashMap<String, Box<dyn Model>> =
            ahash::AHashMap::from_iter([("right".to_string(), Box::new(Fails) as Box<dyn Model>)]);
        let applied = cap(|o| replay_judge_with(&db, "code", &config, &models, true, o));
        assert!(applied.contains("right: 0/3 passed"), "{applied}");
        assert!(
            applied.contains("uncalibrated against south: agreed on 0/3"),
            "{applied}"
        );
        assert!(applied.contains("3 model call(s) made"), "{applied}");
        let cached = cap(|o| replay_judge_with(&db, "code", &config, &models, false, o));
        assert!(cached.contains("right: 0/3 passed"), "{cached}");
        assert!(
            !cached.contains("needed"),
            "a preview reads the cache: {cached}"
        );

        let emptied = Config {
            judge: vec![JudgeRule::default()],
            ..config.clone()
        };
        let retired = cap(|o| replay_judge(&db, "code", &emptied, true, o));
        assert!(
            retired.contains("retired the verdicts of right"),
            "{retired}"
        );

        let clash = Config {
            judge: vec![JudgeRule {
                name: "south".into(),
                rubric: "x".into(),
                ..JudgeRule::default()
            }],
            ..config
        };
        let err = replay_judge(&db, "code", &clash, false, &mut Vec::new()).unwrap_err();
        assert!(err.to_string().contains("used by a check"), "{err}");
    }

    #[test]
    #[cfg(feature = "replay")]
    fn replay_checks_run_on_import_and_again_after_they_change() {
        use dr_strange_replay::config::{CheckRule, Config};
        let south = |pattern: &str| Config {
            check: vec![CheckRule {
                name: "south".into(),
                final_matches: Some(pattern.into()),
                grounded_numbers: false,
            }],
            ..Config::default()
        };
        let db = Database::in_memory().unwrap();
        let import = RunImport {
            path: Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../dr-strange-replay/tests/fixtures/claude-code"),
            format: RunFormat::ClaudeCode,
            config: south("(?i)south"),
            rev: None,
        };
        let dry = cap(|o| replay_import(&db, &import, "code", false, o));
        assert!(!dry.contains("judged"), "a dry run judges nothing: {dry}");
        let imported = cap(|o| replay_import(&db, &import, "code", true, o));
        assert!(imported.contains("south: 3/3 passed"), "{imported}");

        let none = cap(|o| replay_check(&db, "code", &Config::default(), false, o));
        assert!(none.contains("no checks: `outcome` reads"), "{none}");
        assert!(none.contains("outcome: "), "{none}");
        let preview = cap(|o| replay_check(&db, "code_runs", &south("West"), false, o));
        assert!(preview.contains("3 with changed verdicts"), "{preview}");
        assert!(preview.contains("pass --apply"), "{preview}");
        let applied = cap(|o| replay_check(&db, "code", &south("West"), true, o));
        assert!(applied.contains("south: 0/3 passed"), "{applied}");

        let sides = Sides {
            a: "",
            vs: "source=claude-code",
        };
        let compared = cap(|o| replay_compare(&db, "code", sides, None, o));
        assert!(compared.contains("south  A 0/3 0%  B 0/3 0%"), "{compared}");
        let bad = Sides { a: "fast", vs: "" };
        let err = replay_compare(&db, "code", bad, None, &mut Vec::new()).unwrap_err();
        assert!(err.to_string().contains("`fast`"), "{err}");
    }

    #[test]
    #[cfg(feature = "replay")]
    fn replay_import_refuses_a_bad_check_before_reading_anything() {
        let mut config = dr_strange_replay::config::Config::default();
        config.check.push(dr_strange_replay::config::CheckRule {
            name: "empty".into(),
            ..Default::default()
        });
        let import = RunImport {
            path: PathBuf::from("/nonexistent/export"),
            format: RunFormat::ClaudeCode,
            config,
            rev: None,
        };
        let db = Database::in_memory().unwrap();
        let err = replay_import(&db, &import, "code", true, &mut Vec::new()).unwrap_err();
        assert!(err.to_string().contains("check `empty`"), "{err}");
    }

    #[test]
    #[cfg(feature = "replay")]
    fn replay_import_names_a_directory_it_cannot_read() {
        let db = Database::in_memory().unwrap();
        for format in [
            RunFormat::ClaudeCode,
            RunFormat::Codex,
            RunFormat::CodeBuddy,
            RunFormat::Pi,
        ] {
            let import = RunImport {
                path: PathBuf::from("/nonexistent/export"),
                format,
                config: Default::default(),
                rev: None,
            };
            let err = replay_import(&db, &import, "code", true, &mut Vec::new()).unwrap_err();
            assert!(err.to_string().contains("/nonexistent/export"), "{err}");
        }
    }

    #[test]
    #[cfg(feature = "replay")]
    fn replay_import_refuses_a_rule_whose_pattern_does_not_compile() {
        let db = Database::in_memory().unwrap();
        let mut config = dr_strange_replay::config::Config::default();
        config
            .normalise
            .replace
            .push(dr_strange_replay::config::Rule {
                name: None,
                pattern: "(".into(),
                with: String::new(),
            });
        let import = RunImport {
            path: Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../dr-strange-replay/tests/fixtures/claude-code"),
            format: RunFormat::ClaudeCode,
            config,
            rev: None,
        };
        let err = replay_import(&db, &import, "code", true, &mut Vec::new()).unwrap_err();
        assert!(err.to_string().contains("`(`"), "{err}");
        assert!(db.plane("code_runs").is_err());
    }

    /// The watcher `init` spawns opens the database as `init` was told to:
    /// `--refuse-intact` is passed on, and absent when not asked for.
    #[cfg(feature = "digest")]
    #[test]
    fn the_watcher_is_passed_refuse_intact_only_when_init_was() {
        let args = |refuse_intact| {
            let watch = Watch {
                dir: Path::new("/repo"),
                db_path: Path::new("/repo/graph.drsg"),
                plane: "repo",
                token: "t",
                force: false,
                ignore_files: None,
                tracked_only: false,
                code_only: false,
                refuse_intact,
            };
            let addr = "127.0.0.1:7700".parse().unwrap();
            serve_watch_command(Path::new("drsg"), &watch, addr)
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        assert!(args(true).contains(&"--refuse-intact".to_string()));
        assert!(!args(false).contains(&"--refuse-intact".to_string()));
    }

    /// A report over a tree where one rule withheld most of it.
    #[cfg(feature = "digest")]
    fn withheld_report() -> dr_strange_llm::WalkReport {
        let rule = dr_strange_llm::IgnoreRule {
            file: std::path::PathBuf::from(".dockerignore"),
            pattern: "src/".to_string(),
        };
        dr_strange_llm::WalkReport {
            total: 4,
            admitted: vec![std::path::PathBuf::from("README.md")],
            skipped: (1..=3)
                .map(|i| dr_strange_llm::Skipped {
                    path: std::path::PathBuf::from(format!("src/f{i}.rs")),
                    reason: dr_strange_llm::SkipReason::Rule(rule.clone()),
                })
                .collect(),
        }
    }

    #[cfg(feature = "digest")]
    fn rendered(v: u8) -> String {
        cap(|o| report_files(&withheld_report(), None, None, Verbosity::new(v), o))
    }

    /// Each level says strictly more than the one below (issue #36).
    #[cfg(feature = "digest")]
    #[test]
    fn verbosity_adds_counts_then_withheld_files_then_every_file() {
        // Default: no accounting at all — only the warning, which this tree
        // earns because three of its four files were withheld.
        let quiet = rendered(0);
        assert!(!quiet.contains("read 1 of 4"), "{quiet}");
        assert!(quiet.contains("warning:"), "{quiet}");

        // -v: the count and the percentage.
        let one = rendered(1);
        assert!(one.contains("read 1 of 4 files (25.0%)"), "{one}");
        assert!(!one.contains("withheld src/"), "not yet: {one}");

        // -vv: which files, and the rule that withheld each.
        let two = rendered(2);
        assert!(two.contains("read 1 of 4 files"), "{two}");
        assert!(
            two.contains("withheld src/f1.rs  `src/` in .dockerignore"),
            "{two}"
        );
        assert!(!two.contains("read     README.md"), "not yet: {two}");

        // -vvv: every file, admitted ones included.
        let three = rendered(3);
        assert!(three.contains("read     README.md"), "{three}");
        assert!(three.contains("withheld src/f1.rs"), "{three}");
    }

    /// The warning is not gated on a flag: nine nodes where six thousand were
    /// expected is exactly when nobody thought to pass one. It names the file
    /// to go and edit, and the escape hatch.
    #[cfg(feature = "digest")]
    #[test]
    fn the_over_exclusion_warning_names_the_file_and_the_way_out() {
        let w = rendered(0);
        assert!(w.contains("3 of 4 files were withheld"), "{w}");
        assert!(w.contains(".dockerignore (3)"), "{w}");
        assert!(w.contains("--ignore-files"), "{w}");
    }

    /// A tree nothing withheld says nothing unasked, and a healthy one that
    /// withholds a little is not nagged about it.
    #[cfg(feature = "digest")]
    #[test]
    fn a_tree_that_is_mostly_read_is_not_warned_about() {
        let healthy = dr_strange_llm::WalkReport {
            total: 10,
            admitted: (1..=9)
                .map(|i| std::path::PathBuf::from(format!("src/f{i}.rs")))
                .collect(),
            skipped: vec![dr_strange_llm::Skipped {
                path: std::path::PathBuf::from("gen/g.rs"),
                reason: dr_strange_llm::SkipReason::Rule(dr_strange_llm::IgnoreRule {
                    file: std::path::PathBuf::from(".gitignore"),
                    pattern: "gen/".to_string(),
                }),
            }],
        };
        let quiet = cap(|o| report_files(&healthy, None, None, Verbosity::new(0), o));
        assert!(quiet.is_empty(), "silent by default: {quiet:?}");
        let counted = cap(|o| report_files(&healthy, None, None, Verbosity::new(1), o));
        assert!(counted.contains("read 9 of 10 files (90.0%)"), "{counted}");
        assert!(!counted.contains("warning:"), "{counted}");
    }

    /// The address guard and no proxy — what these tests exercise, and what an
    /// operator who has configured nothing gets.
    ///
    /// Only the plugin tests take a route, and those are `digest`-gated.
    #[cfg(feature = "digest")]
    fn guarded() -> dr_strange_web::fetch::Route<'static> {
        dr_strange_web::fetch::Route::guarded(&[])
    }

    /// Runs a handler that is expected to fail and returns the error text.
    fn cap_err(f: impl FnOnce(&mut dyn Write) -> Result<()>) -> String {
        let mut buf = Vec::new();
        f(&mut buf)
            .expect_err("the handler was expected to fail")
            .to_string()
    }

    /// Runs a handler and returns its captured stdout as a String.
    fn cap(f: impl FnOnce(&mut dyn Write) -> Result<()>) -> String {
        let mut buf = Vec::new();
        f(&mut buf).unwrap();
        String::from_utf8(buf).unwrap()
    }

    /// One OTLP/JSON document: a gateway span, a checkout span under it, and
    /// a span whose parent was exported in some other batch.
    #[cfg(feature = "digest")]
    const TRACES: &str = r#"{"resourceSpans":[{"resource":{"attributes":[{"key":"service.name",
        "value":{"stringValue":"gateway"}}]},"scopeSpans":[{"spans":[
        {"traceId":"AA","spanId":"01","startTimeUnixNano":"1763366400000000000"}]}]},
        {"resource":{"attributes":[{"key":"service.name",
        "value":{"stringValue":"checkout"}}]},"scopeSpans":[{"spans":[
        {"traceId":"AA","spanId":"02","parentSpanId":"01",
         "startTimeUnixNano":"1763366400010000000","status":{"code":2}},
        {"traceId":"BB","spanId":"03","parentSpanId":"ff",
         "startTimeUnixNano":"1763366400020000000"}]}]}]}"#;

    /// A file holding `text`, in a path nothing else in this run will use.
    #[cfg(feature = "digest")]
    fn temp_file(name: &str, text: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let path = std::env::temp_dir().join(format!("drsg-{name}-{}-{nanos}", std::process::id()));
        std::fs::write(&path, text).unwrap();
        path
    }

    /// The whole verb over a plane that declares one of the two services: the
    /// declared one is named as the topology names it, the other stays
    /// observed, and the parentless span is reported rather than dropped in
    /// silence.
    #[cfg(feature = "digest")]
    #[test]
    fn ops_traces_folds_an_export_into_the_plane_beside_the_code() {
        let db = Database::in_memory().unwrap();
        db.create_plane("code_ops", Properties::new()).unwrap();
        {
            let plane = db.plane("code_ops").unwrap();
            let mut txn = plane.write().unwrap();
            let mut props = Properties::new();
            props.insert(
                "name".into(),
                PropDesc::new(PropValue::Str("gateway".into())),
            );
            txn.create_node_with_key("prod/Service/gateway", &["Service"], props)
                .unwrap();
            txn.commit().unwrap();
        }
        let export = temp_file("traces", TRACES);

        let dry = cap(|o| {
            ops_traces(
                &db,
                TraceSource::File(export.display().to_string()),
                "code",
                false,
                o,
            )
        });
        assert!(dry.contains("3 span(s) in 1 document(s)"), "{dry}");
        assert!(
            dry.contains("2 service(s) — 1 declared by this tree, 0 ambiguous, 1 observed only"),
            "{dry}"
        );
        assert!(dry.contains("1 CALLS edge(s)"), "{dry}");
        assert!(dry.contains("1 span(s) had no parent"), "{dry}");
        assert!(dry.contains("dry run"), "{dry}");
        assert_eq!(
            db.plane("code_ops")
                .unwrap()
                .query()
                .scan_label("Service")
                .nodes()
                .unwrap()
                .len(),
            1,
            "a dry run wrote to the plane"
        );

        let applied = cap(|o| {
            ops_traces(
                &db,
                TraceSource::File(export.display().to_string()),
                "code",
                true,
                o,
            )
        });
        assert!(applied.contains("wrote 1 node(s), 1 edge(s)"), "{applied}");

        let plane = db.plane("code_ops").unwrap();
        let keys: Vec<String> = plane
            .query()
            .scan_label("Service")
            .nodes()
            .unwrap()
            .into_iter()
            .filter_map(|n| n.external_key)
            .collect();
        assert!(keys.contains(&"prod/Service/gateway".to_string()));
        assert!(keys.contains(&"observed/checkout".to_string()));

        let edges = edge_count(&db);
        let again = cap(|o| {
            ops_traces(
                &db,
                TraceSource::File(export.display().to_string()),
                "code",
                true,
                o,
            )
        });
        assert!(
            again.contains("1 CALLS edge(s) already recorded, updated to this read"),
            "{again}"
        );
        assert!(again.contains("wrote 0 node(s), 0 edge(s)"), "{again}");
        assert_eq!(
            edge_count(&db),
            edges,
            "a dependency read twice is one edge"
        );
        let _ = std::fs::remove_file(&export);
    }

    /// A Kubernetes export: two rollouts of one Deployment.
    #[cfg(feature = "digest")]
    const ROLLOUTS: &str = r#"{"kind": "List", "items": [
      {"kind": "ReplicaSet",
       "metadata": {"name": "api-b", "namespace": "shop",
         "annotations": {"deployment.kubernetes.io/revision": "2"},
         "labels": {"pod-template-hash": "b"},
         "ownerReferences": [{"kind": "Deployment", "name": "api", "controller": true}]},
       "spec": {"replicas": 1, "template": {"spec": {"containers": [{"image": "ghcr.io/acme/api:sha-2a2b2c2"}]}}},
       "status": {"readyReplicas": 1}},
      {"kind": "ReplicaSet",
       "metadata": {"name": "api-a", "namespace": "shop",
         "annotations": {"deployment.kubernetes.io/revision": "1"},
         "labels": {"pod-template-hash": "a"},
         "ownerReferences": [{"kind": "Deployment", "name": "api", "controller": true}]},
       "spec": {"replicas": 0, "template": {"spec": {"containers": [{"image": "ghcr.io/acme/api:sha-1a1b1c1"}]}}}}
    ]}"#;

    /// An ops plane declaring `shop/Deployment/api`.
    #[cfg(feature = "digest")]
    fn declaring_api() -> Database {
        let db = Database::in_memory().unwrap();
        db.create_plane("code", Properties::new()).unwrap();
        db.create_plane("code_ops", Properties::new()).unwrap();
        let plane = db.plane("code_ops").unwrap();
        let mut txn = plane.write().unwrap();
        txn.create_node_with_key("shop/Deployment/api", &["Workload"], Properties::new())
            .unwrap();
        txn.commit().unwrap();
        db
    }

    #[cfg(feature = "digest")]
    fn deploy_import(from: &std::path::Path, format: DeployFormat) -> DeployImport {
        DeployImport {
            from: from.display().to_string(),
            format,
            environment: None,
            project: None,
            workload: None,
        }
    }

    #[cfg(feature = "digest")]
    fn count(db: &Database, label: &str) -> usize {
        let plane = db.plane("code_ops").unwrap();
        plane.query().scan_label(label).nodes().unwrap().len()
    }

    #[cfg(feature = "digest")]
    fn edge_count(db: &Database) -> usize {
        let plane = db.plane("code_ops").unwrap();
        let nodes = plane.query().nodes().unwrap();
        nodes
            .iter()
            .map(|n| plane.neighbors(n.id, Dir::Out, None).unwrap().len())
            .sum()
    }

    #[test]
    #[cfg(feature = "digest")]
    fn ops_deploys_imports_a_kubernetes_export_and_a_second_import_changes_nothing() {
        let db = declaring_api();
        let export = temp_file("rollouts", ROLLOUTS);
        let k8s = DeployImport {
            environment: Some("prod".into()),
            ..deploy_import(&export, DeployFormat::Kubernetes)
        };

        let dry = cap(|o| ops_deploys(&db, &k8s, "code", false, o));
        assert!(
            dry.contains("2 rollout(s) in 2 object(s); 0 of another kind, 0 with no owner"),
            "{dry}"
        );
        assert!(
            dry.contains("2 rollout event(s) — 2 onto a workload this tree declares"),
            "{dry}"
        );
        assert!(
            dry.contains("0 stated by the source, 2 from an image tag, 0 none"),
            "{dry}"
        );
        assert!(
            dry.contains("1 SUPERSEDES edge(s), 2 image(s) no manifest declares"),
            "{dry}"
        );
        assert!(dry.contains("dry run"), "{dry}");
        assert_eq!(count(&db, "DeployEvent"), 0, "a dry run wrote to the plane");

        let applied = cap(|o| ops_deploys(&db, &k8s, "code", true, o));
        assert!(applied.contains("wrote 4 node(s), 5 edge(s)"), "{applied}");
        assert_eq!((count(&db, "DeployEvent"), count(&db, "Image")), (2, 2));

        let edges = edge_count(&db);
        let again = cap(|o| ops_deploys(&db, &k8s, "code", true, o));
        assert!(again.contains("0 image(s) no manifest declares"), "{again}");
        assert!(again.contains("5 edge(s) already recorded"), "{again}");
        assert!(
            again.contains("2 rollout(s) already recorded, 0 changed since and updated"),
            "{again}"
        );
        assert!(again.contains("ops: no new node or edge"), "{again}");
        assert_eq!(
            (
                count(&db, "DeployEvent"),
                count(&db, "Image"),
                edge_count(&db)
            ),
            (2, 2, edges),
            "the same export imported twice writes the same facts"
        );
        let _ = std::fs::remove_file(&export);
    }

    #[test]
    #[cfg(feature = "digest")]
    fn ops_deploys_joins_a_forge_deployment_to_the_workload_it_is_told() {
        let db = declaring_api();
        let rest = r#"[{"id": 7, "url": "https://api.github.com/repos/acme/shop/deployments/7",
            "sha": "c89b898c288e42dbd2a4c6250807b3b2b7044c3c", "environment": "production"}]"#;
        let export = temp_file("github", rest);
        let github = DeployImport {
            workload: Some("shop/Deployment/api".into()),
            ..deploy_import(&export, DeployFormat::GitHub)
        };

        let out = cap(|o| ops_deploys(&db, &github, "code", true, o));
        assert!(out.contains("1 GitHub deployment(s)"), "{out}");
        assert!(out.contains("the REST list carries no status"), "{out}");
        assert!(
            out.contains("1 onto a workload this tree declares"),
            "{out}"
        );
        assert!(out.contains("1 stated by the source"), "{out}");
        let _ = std::fs::remove_file(&export);
    }

    #[cfg(feature = "digest")]
    #[test]
    fn ops_deploys_on_a_server_sends_the_export_and_prints_what_it_read() {
        let printed = "deploys: 2 rollout(s) in 2 object(s)\nops: wrote 4 node(s), 5 edge(s)\n";
        let reply = json!({"jsonrpc": "2.0", "id": 1, "result": {"text": printed}});
        let (url, served) = one_call_server(reply.to_string());
        let export = temp_file("remote-rollouts", ROLLOUTS);
        let k8s = DeployImport {
            environment: Some("prod".into()),
            ..deploy_import(&export, DeployFormat::Kubernetes)
        };
        let net = dr_strange_web::fetch::Network::direct();
        let server = DeployServer {
            url: &url,
            token: Some("t0ken"),
            net: &net,
        };

        let out = cap(|o| ops_deploys_on(&server, &k8s, "code", true, o));
        assert_eq!(out, printed);
        let request = served.join().unwrap();
        assert!(request.starts_with("POST /rpc "), "{request}");
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer t0ken"),
            "{request}"
        );
        let body: Value = serde_json::from_str(&request[request.find('{').unwrap()..]).unwrap();
        assert_eq!(body["method"], "ops.deploys");
        let params = &body["params"];
        assert_eq!(
            (
                &params["plane"],
                &params["format"],
                &params["environment"],
                &params["apply"]
            ),
            (&json!("code"), &json!("k8s"), &json!("prod"), &json!(true))
        );
        assert_eq!(params["export"], ROLLOUTS, "the export is sent as read");
        let _ = std::fs::remove_file(&export);
    }

    #[cfg(feature = "digest")]
    #[test]
    fn ops_deploys_on_a_server_reports_its_refusal() {
        let reply = json!({"jsonrpc": "2.0", "id": 1,
            "error": {"code": -32000, "message": "no plane named 'code'"}});
        let (url, served) = one_call_server(reply.to_string());
        let export = temp_file("remote-refused", ROLLOUTS);
        let k8s = DeployImport {
            environment: Some("prod".into()),
            ..deploy_import(&export, DeployFormat::Kubernetes)
        };
        let net = dr_strange_web::fetch::Network::direct();
        let server = DeployServer {
            url: &url,
            token: None,
            net: &net,
        };

        let err = cap_err(|o| ops_deploys_on(&server, &k8s, "code", true, o));
        assert!(err.contains("no plane named 'code'"), "{err}");
        assert!(
            !served
                .join()
                .unwrap()
                .to_ascii_lowercase()
                .contains("authorization:"),
            "no token, no header"
        );
        let _ = std::fs::remove_file(&export);
    }

    #[test]
    #[cfg(feature = "digest")]
    fn ops_deploys_asks_for_what_an_export_does_not_say() {
        let db = declaring_api();
        let export = temp_file("rollouts-refused", ROLLOUTS);
        let refused = |i: DeployImport| {
            let mut sink = Vec::new();
            format!(
                "{:#}",
                ops_deploys(&db, &i, "code", false, &mut sink).unwrap_err()
            )
        };

        let k8s = deploy_import(&export, DeployFormat::Kubernetes);
        assert!(refused(k8s.clone()).contains("give the environment"));
        let told = DeployImport {
            environment: Some("prod".into()),
            workload: Some("shop/Deployment/api".into()),
            ..k8s
        };
        assert!(refused(told).contains("names its own workload"));
        assert!(refused(deploy_import(&export, DeployFormat::GitLab)).contains("give the project"));
        let _ = std::fs::remove_file(&export);
    }

    const SAMPLE: &str = concat!(
        r#"{"labels":["Paper"],"external_key":"p1","properties":{"year":2020,"emb":{"$vector":[0.0,0.0]}}}"#,
        "\n",
        r#"{"labels":["Paper"],"external_key":"p2","properties":{"year":2021,"emb":{"$vector":[1.0,0.0]}}}"#,
        "\n",
        r#"{"src_key":"p1","dst_key":"p2","type":"CITES"}"#,
        "\n",
    );

    fn loaded() -> Database {
        let db = Database::in_memory().unwrap();
        cap(|out| import(&db, "startup", SAMPLE.as_bytes(), OnConflict::Error, out));
        db
    }

    /// Re-importing used to write a second node under the same external key:
    /// `bulk_load` rejects in-batch duplicates but does not check the plane, so
    /// the copy was reachable by scan, invisible to `key(n) = …` (which
    /// resolves through the index to exactly one node), and `drsg check` called
    /// the database healthy. Failing loudly is the default.
    #[test]
    fn re_import_fails_instead_of_duplicating() {
        let db = loaded();
        let err = import(
            &db,
            "startup",
            SAMPLE.as_bytes(),
            OnConflict::Error,
            &mut Vec::new(),
        )
        .expect_err("a colliding key must not be written");
        let msg = err.to_string();
        assert!(msg.contains("already exist"), "unhelpful: {msg}");
        assert!(msg.contains("p1"), "should name the key: {msg}");
        assert!(
            msg.contains("--on-conflict"),
            "should say how to proceed: {msg}"
        );
        // And nothing was written: the count is unchanged.
        assert!(cap(|o| stats(&db, o)).contains("2 nodes"));
    }

    #[test]
    fn skip_keeps_the_existing_node_and_still_resolves_edges() {
        let db = loaded();
        let changed = SAMPLE.replace("\"year\":2020", "\"year\":1999");
        let out = cap(|o| import(&db, "startup", changed.as_bytes(), OnConflict::Skip, o));
        assert!(out.contains("0 nodes"), "no node should be written: {out}");
        assert!(out.contains("2 existing skipped"), "{out}");

        // The existing node is untouched...
        assert!(cap(|o| get(&db, "startup", "@p1", o)).contains("\"year\":2020"));
        // ...and the file's edge line still resolved against it rather than
        // failing to find its endpoints. Edges carry no external key, so there
        // is no identity to skip on and the CITES edge is written again: the
        // node conflict policy deliberately does not imply edge dedup.
        assert!(cap(|o| stats(&db, o)).contains("1 planes, 2 nodes, 2 edges"));
    }

    #[test]
    fn update_overwrites_properties_of_the_existing_node() {
        let db = loaded();
        let changed = SAMPLE
            .replace("\"year\":2020", "\"year\":1999")
            .replace(r#""labels":["Paper"]"#, r#""labels":["Paper","Retracted"]"#);
        let out = cap(|o| import(&db, "startup", changed.as_bytes(), OnConflict::Update, o));
        assert!(out.contains("2 existing updated"), "{out}");

        let got = cap(|o| get(&db, "startup", "@p1", o));
        assert!(got.contains("\"year\":1999"), "property not updated: {got}");
        assert!(got.contains("Retracted"), "labels not updated: {got}");
        // Still one node per key — an update must not fork the identity.
        assert!(cap(|o| stats(&db, o)).contains("2 nodes"));
    }

    /// A line with no external key cannot collide, so it is always inserted —
    /// including on a re-import under the default policy.
    #[test]
    fn keyless_lines_never_conflict() {
        let db = Database::in_memory().unwrap();
        let keyless = concat!(r#"{"labels":["Note"],"properties":{"n":1}}"#, "\n");
        for _ in 0..2 {
            cap(|o| import(&db, "startup", keyless.as_bytes(), OnConflict::Error, o));
        }
        assert!(cap(|o| stats(&db, o)).contains("2 nodes"));
    }

    #[test]
    fn plane_lifecycle() {
        let db = Database::in_memory().unwrap();
        assert!(cap(|o| plane_create(&db, "scratch", o)).contains("created plane 'scratch'"));
        let list = cap(|o| plane_list(&db, o));
        assert!(list.contains("startup") && list.contains("scratch"));
        assert!(cap(|o| plane_drop(&db, "scratch", o)).contains("dropped"));
        assert!(db.plane("scratch").is_err());
    }

    /// `history` with a name joins the code plane to the history beside it —
    /// the whole CLI path, from the symbol a reader types to the commit line.
    /// Without a name the same arm still prints the overview.
    #[test]
    fn history_with_a_name_reaches_the_commits_that_changed_a_symbols_file() {
        const CODE: &str = concat!(
            r#"{"external_key":"demo::alpha","labels":["Function"],"properties":{"file":"src/a.rs","line":10}}"#,
            "\n",
        );
        const GIT: &str = concat!(
            r#"{"external_key":"commit:aaa","labels":["Commit"],"properties":{"short":"aaa","#,
            r#""summary":"touch a","author_name":"Jane Roe","committed_at":"2026-10-12T10:00:00+00:00","#,
            r#""committed_ts":1760263200,"files":["src/a.rs"],"files_count":1}}"#,
            "\n",
            r#"{"external_key":"commit:bbb","labels":["Commit"],"properties":{"short":"bbb","#,
            r#""summary":"touch b","author_name":"Jane Roe","committed_at":"2026-10-11T10:00:00+00:00","#,
            r#""committed_ts":1760176800,"files":["src/b.rs"],"files_count":1}}"#,
            "\n",
        );

        let db = Database::in_memory().unwrap();
        db.create_plane("demo", Properties::new()).unwrap();
        db.create_plane("demo_git", Properties::new()).unwrap();
        cap(|o| import(&db, "demo", CODE.as_bytes(), OnConflict::Error, o));
        cap(|o| import(&db, "demo_git", GIT.as_bytes(), OnConflict::Error, o));

        // `default_parsers`, not the plugin host: this test wants the
        // listing, and reaching into `dr_strange_llm` would put the test
        // behind the `digest` feature that the verb it tests is not.
        let parsers = dr_strange_mcp::default_parsers();
        let asked = |name: Option<&str>| dr_strange_mcp::HistoryReq {
            plane: "demo".to_string(),
            name: name.map(str::to_string),
            exact: None,
            limit: Some(15),
        };
        let out = cap(|o| history(&db, asked(Some("demo::alpha")), &*parsers, o));
        assert!(out.starts_with("plane 'demo_git':\n"), "{out}");
        assert!(
            out.contains("src/a.rs — the file declaring `demo::alpha`"),
            "{out}"
        );
        assert!(out.contains("1 of 2 commit(s) changed it"), "{out}");
        assert!(out.contains("aaa") && !out.contains("bbb"), "{out}");
        assert!(
            out.contains("read the history plane `demo_git` against the code plane `demo`"),
            "{out}"
        );

        // The same arm, no name: the repository at a glance, as before.
        let glance = cap(|o| history(&db, asked(None), &*parsers, o));
        assert!(glance.contains("2 commit(s)"), "{glance}");
        assert!(
            glance.contains("touch a") && glance.contains("touch b"),
            "{glance}"
        );
    }

    /// A manifest tree's facts and a repository's history, as two planes the
    /// convention pairs — the whole CLI path for `deployed`, from the key a
    /// reader types to the commit line it prints.
    #[test]
    fn deployed_joins_the_ops_plane_to_the_history_beside_it() {
        const OPS: &str = concat!(
            r#"{"external_key":"ghcr.io/acme/api:sha-9f2c1b7","labels":["Image"],"properties":{"tag":"sha-9f2c1b7","revision":"9f2c1b7"}}"#,
            "\n",
            r#"{"external_key":"prod/Deployment/api","labels":["Workload"],"properties":{"kind":"Deployment"}}"#,
            "\n",
            r#"{"external_key":"prod/Deployment/api/api","labels":["Container"],"properties":{"role":"container"}}"#,
            "\n",
            r#"{"src_key":"prod/Deployment/api","dst_key":"prod/Deployment/api/api","type":"RUNS"}"#,
            "\n",
            r#"{"src_key":"prod/Deployment/api/api","dst_key":"ghcr.io/acme/api:sha-9f2c1b7","type":"USES_IMAGE"}"#,
            "\n",
        );
        const GIT: &str = concat!(
            r#"{"external_key":"commit:9f2c1b7d8e5a1122334455667788990011223344","labels":["Commit"],"#,
            r#""properties":{"sha":"9f2c1b7d8e5a1122334455667788990011223344","summary":"widen the retry window","#,
            r#""author_name":"Jane Roe","committed_at":"2026-10-12T10:00:00+00:00","committed_ts":1760263200}}"#,
            "\n",
        );

        let db = Database::in_memory().unwrap();
        db.create_plane("demo_ops", Properties::new()).unwrap();
        db.create_plane("demo_git", Properties::new()).unwrap();
        cap(|o| import(&db, "demo_ops", OPS.as_bytes(), OnConflict::Error, o));
        cap(|o| import(&db, "demo_git", GIT.as_bytes(), OnConflict::Error, o));

        let asked = dr_strange_core::ops::Asked {
            plane: "demo",
            ops: None,
            history: None,
        };
        let out = cap(|o| deployed(&db, &asked, Some("prod/Deployment/api"), o));
        assert!(out.starts_with("Deployment prod/Deployment/api\n"), "{out}");
        assert!(
            out.contains(
                r#"(api)  → 9f2c1b7d8e5a  2026-10-12  "widen the retry window"  (Jane Roe)"#
            ),
            "{out}"
        );
        assert!(
            out.contains("read the ops plane `demo_ops` against the history plane `demo_git`"),
            "{out}"
        );
    }

    #[test]
    fn import_then_get_and_stats() {
        let db = loaded();
        let got = cap(|o| get(&db, "startup", "@p1", o));
        assert!(got.contains("\"external_key\":\"p1\""));
        assert!(got.contains("\"year\":2020"));
        // get by numeric id works too
        assert!(cap(|o| get(&db, "startup", "1", o)).contains("\"id\":1"));
        assert!(cap(|o| stats(&db, o)).contains("1 planes, 2 nodes, 1 edges"));
        assert!(cap(|o| check(&db, o)).contains("ok: 2 nodes"));
    }

    #[test]
    fn algo_commands_report_over_the_loaded_graph() {
        let db = loaded(); // p1 (id 1) —CITES→ p2 (id 2)
        let pr = cap(|o| algo_pagerank(&db, "startup", None, 20, 0.85, 20, o));
        assert!(pr.contains("pagerank: 2 nodes"), "{pr}");

        let comp = cap(|o| algo_components(&db, "startup", None, 50, o));
        assert!(comp.contains("components: 1 across 2 nodes"), "{comp}");

        let sp = cap(|o| algo_shortest_path(&db, "startup", None, 1, 2, Dir::Out, None, o));
        assert!(sp.contains("cost 1") && sp.contains("1 -> 2"), "{sp}");

        // No forward path 2 -> 1 (edge is directed).
        let none = cap(|o| algo_shortest_path(&db, "startup", None, 2, 1, Dir::Out, None, o));
        assert!(none.contains("no path from 2 to 1"), "{none}");

        let lv = cap(|o| algo_louvain(&db, "startup", None, 50, o));
        assert!(lv.contains("communities: 1"), "{lv}");

        let args = ToposortArgs {
            plane: "startup",
            label: None,
            edge_type: Some("CITES"),
            dir: Dir::Out,
            top: 50,
        };
        // Nothing cites back, so the fixture is a DAG.
        let none = cap(|o| algo_cycles(&db, "startup", None, None, 50, o));
        assert!(none.contains("none — this scope is a DAG"), "{none}");

        let topo = cap(|o| algo_toposort(&db, &args, o));
        assert!(topo.contains("order: 2 nodes in 2 generations"), "{topo}");
        assert!(
            topo.contains("0\tgen 0\t1") && topo.contains("1\tgen 1\t2"),
            "{topo}"
        );

        // Close the loop: the order goes away and the cycle is named.
        {
            let plane = db.plane("startup").unwrap();
            let mut txn = plane.write().unwrap();
            txn.create_edge(NodeId(2), NodeId(1), "CITES", Properties::new())
                .unwrap();
            txn.commit().unwrap();
        }
        let found = cap(|o| algo_cycles(&db, "startup", None, Some("CITES"), 50, o));
        assert!(
            found.contains("cycles: 1") && found.contains("1 -> 2 -> 1"),
            "{found}"
        );
        // Looking for none must not read as there being none.
        let mut out = Vec::new();
        algo_cycles(&db, "startup", None, None, 0, &mut out).unwrap_err();
        assert!(out.is_empty());
        assert!(
            algo_toposort(&db, &args, &mut Vec::new())
                .unwrap_err()
                .to_string()
                .contains("is on a cycle")
        );
    }

    #[test]
    fn hybrid_keyword_channel_ranks_and_declares_index() {
        use dr_strange_core::{PropDesc, PropValue};

        let db = Database::in_memory().unwrap();
        {
            let plane = db.plane("startup").unwrap();
            let mut txn = plane.write().unwrap();
            let mk = |b: &str| -> Properties {
                [("body".to_string(), PropDesc::new(PropValue::Str(b.into())))]
                    .into_iter()
                    .collect()
            };
            txn.create_node_with_key("d0", &["Doc"], mk("graph databases store data"))
                .unwrap();
            txn.create_node_with_key("d1", &["Doc"], mk("graph graph graph queries"))
                .unwrap();
            txn.commit().unwrap();
        }
        let declared =
            cap(|o| keyword_index_ensure(&db, "startup", "Doc", "body", Language::English, o));
        assert!(declared.contains("ensured keyword index on Doc.body"));

        // Keyword-only hybrid (no vector ⇒ no embedding needed).
        let out = cap(|o| {
            hybrid(
                &db,
                "startup",
                "graph",
                Some("Doc"),
                None,
                Some("body"),
                Metric::Cosine,
                None,
                10,
                "openai",
                None,
                o,
            )
        });
        assert!(out.contains("hybrid: 2 results"), "{out}");
        assert!(out.contains("d1"), "graph-dense doc present: {out}");
    }

    #[test]
    fn import_remaps_exported_numeric_edge_ids() {
        // The file's node ids (5, 6) don't match the fresh db's assignments;
        // the numeric edge (src:5 → dst:6) must still connect a → b.
        let jsonl = concat!(
            r#"{"id":5,"external_key":"a","labels":["N"]}"#,
            "\n",
            r#"{"id":6,"external_key":"b","labels":["N"]}"#,
            "\n",
            r#"{"src":5,"dst":6,"type":"E"}"#,
            "\n",
        );
        let db = Database::in_memory().unwrap();
        cap(|o| import(&db, "startup", jsonl.as_bytes(), OnConflict::Error, o));
        let p = db.plane("startup").unwrap();
        let a = p.node_by_key("a").unwrap().unwrap();
        let b = p.node_by_key("b").unwrap().unwrap();
        assert_ne!(a.id.0, 5, "ids are reassigned, not copied from the file");
        let ns = p.neighbors(a.id, Dir::Out, None).unwrap();
        assert_eq!(ns.len(), 1);
        assert_eq!(ns[0].node, b.id, "numeric edge remapped to the right node");
    }

    #[test]
    fn query_plan_json() {
        let db = loaded();
        // scan Paper, filter year >= 2021 -> only p2
        let plan = r#"{"source":{"ScanLabel":"Paper"},"steps":[
            {"Filter":{"Compare":{"op":"Ge","lhs":{"Property":"year"},"rhs":{"Literal":{"Int":2021}}}}}]}"#;
        let out = cap(|o| query(&db, "startup", plan, o));
        assert_eq!(out.lines().count(), 1);
        assert!(out.contains("\"external_key\":\"p2\""));
    }

    #[test]
    fn cypher_query_over_the_graph() {
        let db = loaded();
        // WHERE pushdown: scan Paper, keep year >= 2021 → only p2.
        let out = cap(|o| {
            cypher(
                &db,
                "startup",
                "MATCH (n:Paper) WHERE n.year >= 2021 RETURN n",
                None,
                &[],
                o,
            )
        });
        assert_eq!(out.lines().count(), 1);
        assert!(out.contains("\"external_key\":\"p2\""));
        // Traversal over the CITES edge: p1 → p2.
        let out = cap(|o| {
            cypher(
                &db,
                "startup",
                "MATCH (a:Paper)-[:CITES]->(b:Paper) RETURN b",
                None,
                &[],
                o,
            )
        });
        assert_eq!(out.lines().count(), 1);
        assert!(out.contains("\"external_key\":\"p2\""));
        // A vector-literal SEARCH runs the top-k with no embedder: the fixture's
        // Papers carry an `emb` vector, so NEAR [1,0] (cosine) returns p2.
        let out = cap(|o| {
            cypher(
                &db,
                "startup",
                "SEARCH (n:Paper) ON emb NEAR [1.0, 0.0] TOPK 1 RETURN n",
                None,
                &[],
                o,
            )
        });
        assert_eq!(out.lines().count(), 1);
        assert!(out.contains("\"external_key\":\"p2\""));
        // An unsupported query surfaces the parser's error, not a panic.
        let mut sink = Vec::new();
        let err = cypher(&db, "startup", "MATCH (n)", None, &[], &mut sink).unwrap_err();
        assert!(err.to_string().contains("syntax error"), "{err}");
        // A text SEARCH with no --embed is a clear error, not a panic.
        let mut sink = Vec::new();
        let err = cypher(
            &db,
            "startup",
            "SEARCH (n:Paper) ON emb NEAR \"hi\" RETURN n",
            None,
            &[],
            &mut sink,
        )
        .unwrap_err();
        assert!(err.to_string().contains("embedding provider"), "{err}");
    }

    /// A projecting query prints the table, not the nodes: one JSON object
    /// carrying the columns beside the rows.
    #[test]
    fn cypher_projection_prints_one_table() {
        let db = loaded();
        let out = cap(|o| {
            cypher(
                &db,
                "startup",
                "MATCH (n:Paper) RETURN n.year AS year, count(*) AS papers ORDER BY year",
                None,
                &[],
                o,
            )
        });
        assert_eq!(out.lines().count(), 1, "one object, not a line per row");
        let table: Value = serde_json::from_str(out.trim()).unwrap();
        assert_eq!(table["columns"], json!(["year", "papers"]));
        assert_eq!(table["rows"], json!([[2020, 1], [2021, 1]]));
    }

    #[test]
    fn cypher_create_writes_and_summarizes() {
        let db = Database::in_memory().unwrap();
        let out = cap(|o| {
            cypher(
                &db,
                "startup",
                r#"CREATE (a:Person {key:"alice"})-[:KNOWS]->(b:Person {key:"bob"})"#,
                None,
                &[],
                o,
            )
        });
        assert!(out.contains("2 nodes created"), "{out}");
        assert!(out.contains("1 edges created"), "{out}");
        let p = db.plane("startup").unwrap();
        assert!(p.node_by_key("alice").unwrap().is_some());
        assert!(p.node_by_key("bob").unwrap().is_some());
    }

    #[test]
    fn cypher_with_params() {
        let db = loaded(); // Papers p1(2020), p2(2021)
        let out = cap(|o| {
            cypher(
                &db,
                "startup",
                "MATCH (n:Paper) WHERE n.year >= $min RETURN n",
                None,
                &["min=2021".to_string()],
                o,
            )
        });
        assert_eq!(out.lines().count(), 1);
        assert!(out.contains("\"external_key\":\"p2\""));
    }

    /// A declared width is worth printing: the line is the only confirmation
    /// the command gives, and "ensured vector index on Paper.emb" reads the
    /// same whether the width took or not.
    ///
    /// The width is the fixture's own: declaring one the vectors already
    /// there contradict is refused, so a command that printed `(16-wide)`
    /// over 2-wide vectors would be reporting a declaration that never
    /// happened.
    #[test]
    fn index_ensure_reports_and_enforces_a_declared_width() {
        let db = loaded();
        let out = cap(|o| {
            index_ensure(
                &db,
                "startup",
                "Paper",
                &VectorIndexSpec {
                    property: "emb",
                    metric: Metric::L2,
                    dim: Some(2),
                },
                o,
            )
        });
        assert!(out.contains("Paper.emb (2-wide)"), "{out}");

        let plane = db.plane("startup").unwrap();
        assert_eq!(plane.vector_index_widths()[0].declared, Some(2));
    }

    /// And the command surfaces the refusal rather than printing a width it
    /// did not declare.
    #[test]
    fn index_ensure_refuses_a_width_the_vectors_contradict() {
        let db = loaded();
        let err = cap_err(|o| {
            index_ensure(
                &db,
                "startup",
                "Paper",
                &VectorIndexSpec {
                    property: "emb",
                    metric: Metric::L2,
                    dim: Some(16),
                },
                o,
            )
        });
        assert!(err.contains("already holds 2-wide vectors"), "{err}");
    }

    #[test]
    fn vector_query_via_declared_index() {
        let db = loaded();
        cap(|o| {
            index_ensure(
                &db,
                "startup",
                "Paper",
                &VectorIndexSpec {
                    property: "emb",
                    metric: Metric::L2,
                    dim: None,
                },
                o,
            )
        });
        let plan = r#"{"source":{"VectorTopK":{"label":"Paper","property":"emb",
            "query":[0.0,0.0],"metric":"L2","k":1}},"steps":[]}"#;
        let out = cap(|o| query(&db, "startup", plan, o));
        assert!(out.contains("\"external_key\":\"p1\"")); // nearest [0,0]
        assert!(out.contains("\"score\":")); // score channel projected
    }

    #[test]
    fn catalog_and_show() {
        let db = loaded();
        let cat = cap(|o| catalog(&db, Some("startup"), o));
        assert!(cat.contains("\"Paper\""));
        assert!(cat.contains("\"node_count\": 2"));
        // whole-db roll-up too
        assert!(cap(|o| catalog(&db, None, o)).contains("\"node_count\": 2"));
        assert!(cap(|o| plane_show(&db, "startup", o)).contains("2 nodes, 1 edges"));
    }

    #[test]
    fn export_round_trips_into_a_second_db() {
        let db = loaded();
        let dumped = cap(|o| export(&db, "startup", o));
        // nodes carry keys; the re-import resolves the edge by src_key/dst_key
        let db2 = Database::in_memory().unwrap();
        cap(|o| import(&db2, "startup", dumped.as_bytes(), OnConflict::Error, o));
        assert!(cap(|o| stats(&db2, o)).contains("2 nodes, 1 edges"));
    }

    #[test]
    fn bad_plan_and_missing_node_error() {
        let db = loaded();
        assert!(query(&db, "startup", "not json", &mut Vec::new()).is_err());
        assert!(get(&db, "startup", "9999", &mut Vec::new()).is_err());
        assert!(get(&db, "startup", "@nope", &mut Vec::new()).is_err());
    }

    // ---- plugin management ------------------------------------------------

    /// The sandbox suite's committed fixture — a real component claiming
    /// `.fix` — so these tests exercise the actual validate/store path, not
    /// a mock of it.
    #[cfg(feature = "digest")]
    const FIXTURE_WASM: &[u8] = include_bytes!("../../dr-strange-llm/tests/fixtures/fixture.wasm");

    /// A throwaway store directory wired through `PluginConfig` — the same
    /// knob `[plugins] store_dir` sets, so nothing here touches the user's
    /// real per-user store.
    #[cfg(feature = "digest")]
    fn scratch_store(name: &str) -> (std::path::PathBuf, dr_strange_llm::PluginConfig) {
        let dir = unique_path(&format!("plug-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = dr_strange_llm::PluginConfig {
            store_dir: Some(dir.clone()),
            ..Default::default()
        };
        (dir, cfg)
    }

    #[cfg(feature = "digest")]
    #[test]
    fn plugin_list_reports_the_empty_store_in_both_shapes() {
        let (dir, cfg) = scratch_store("empty");
        // JSON stays machine-readable even when there is nothing to say —
        // an agent parsing it must never meet prose.
        let json = cap(|o| plugin_list(&cfg, guarded(), false, true, o));
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, serde_json::json!([]));
        // The human shape says what to do next instead.
        let table = cap(|o| plugin_list(&cfg, guarded(), false, false, o));
        assert!(table.contains("no plugins installed"), "{table}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "digest")]
    #[test]
    fn install_from_a_path_then_list_as_table_and_json() {
        let (dir, cfg) = scratch_store("list");
        let wasm = dir.join("fixture.wasm");
        std::fs::write(&wasm, FIXTURE_WASM).unwrap();

        let out = cap(|o| plugin_install(&cfg, guarded(), Some(wasm.to_str().unwrap()), o));
        assert!(out.contains("installed fixture@0"), "{out}");
        assert!(out.contains("handles: .fix"), "{out}");

        let table = cap(|o| plugin_list(&cfg, guarded(), false, false, o));
        assert!(
            table.contains("NAME") && table.contains("EXTENSIONS"),
            "{table}"
        );
        assert!(
            table.contains("fixture") && table.contains(".fix"),
            "{table}"
        );

        // `--json` is the agent surface: the same records `plugin.list`
        // serves over RPC, parseable without scraping the table.
        let json = cap(|o| plugin_list(&cfg, guarded(), false, true, o));
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed[0]["name"], "fixture");
        assert_eq!(parsed[0]["extensions"][0], "fix");
        assert_eq!(parsed[0]["sha256"].as_str().unwrap().len(), 64);
        // The fixture ships a manifest logo; the store records it and the
        // machine surface carries it to UIs.
        assert!(parsed[0]["logo"].as_str().unwrap().starts_with("<svg"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `vectorize` embeds once, skips what is current, and re-embeds only
    /// what changed — the whole point of the `_embedded_from` hash.
    #[cfg(feature = "digest")]
    #[test]
    fn vectorize_is_incremental() {
        use dr_strange_core::{PropDesc, PropValue};
        let db = Database::in_memory().unwrap();
        let p = db.create_plane("v", Properties::new()).unwrap();
        let mut txn = p.write().unwrap();
        // A parser fact (projection) and a document entity (full text).
        let mut fact = Properties::new();
        fact.insert(
            "_generated_by".into(),
            PropDesc::described("parser", PropValue::Str("rust@2".into())),
        );
        fact.insert(
            "signature".into(),
            PropDesc::described("sig", PropValue::Str("fn go()".into())),
        );
        fact.insert(
            "line".into(),
            PropDesc::described("line", PropValue::Int(9)),
        );
        let fact_id = txn
            .create_node_with_key("k::go", &["Function"], fact)
            .unwrap();
        let mut doc = Properties::new();
        doc.insert(
            "year".into(),
            PropDesc::described("year", PropValue::Int(2020)),
        );
        txn.create_node_with_key("paper", &["Paper"], doc).unwrap();
        txn.commit().unwrap();

        let mock = dr_strange_llm::MockProvider::new(Vec::new(), 4);
        let run = |out: &mut Vec<u8>| vectorize(&db, "v", &mock, Metric::Cosine, out).unwrap();

        let mut out = Vec::new();
        run(&mut out);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("embedded 2 node(s)"), "{text}");
        // The plane is searchable when vectorize returns: both labels indexed.
        assert!(text.contains("Function, Paper"), "{text}");
        let node = p.node(fact_id).unwrap().unwrap();
        assert!(matches!(
            node.properties.get("embedding").map(|d| &d.value),
            Some(PropValue::Vector(v)) if v.len() == 4
        ));

        // Nothing changed: nothing re-embeds.
        let mut out = Vec::new();
        run(&mut out);
        assert!(String::from_utf8(out).unwrap().contains("nothing to embed"));

        // A positional change on the fact: the projection is unchanged, so
        // still nothing to do — the stability the projection exists for.
        let mut txn = p.write().unwrap();
        txn.set_prop(
            fact_id,
            "line",
            PropDesc::described("line", PropValue::Int(99)),
        )
        .unwrap();
        txn.commit().unwrap();
        let mut out = Vec::new();
        run(&mut out);
        assert!(String::from_utf8(out).unwrap().contains("nothing to embed"));

        // A semantic change re-embeds exactly that node.
        let mut txn = p.write().unwrap();
        txn.set_prop(
            fact_id,
            "signature",
            PropDesc::described("sig", PropValue::Str("fn go(x: u8)".into())),
        )
        .unwrap();
        txn.commit().unwrap();
        let mut out = Vec::new();
        run(&mut out);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("embedded 1 node(s)"), "{text}");
    }

    /// `index ensure <property>` sweeps exactly the labels that carry it.
    #[cfg(feature = "digest")]
    #[test]
    fn index_ensure_all_targets_only_labels_with_the_property() {
        use dr_strange_core::{PropDesc, PropValue};
        let db = Database::in_memory().unwrap();
        let p = db.create_plane("v", Properties::new()).unwrap();
        let mut txn = p.write().unwrap();
        let mut with_vec = Properties::new();
        with_vec.insert(
            "embedding".into(),
            PropDesc::described("v", PropValue::Vector(vec![1.0, 0.0])),
        );
        txn.create_node(&["Function"], with_vec.clone()).unwrap();
        txn.create_node(&["Paper"], with_vec).unwrap();
        txn.create_node(&["Bare"], Properties::new()).unwrap();
        txn.commit().unwrap();

        let out = cap(|o| {
            index_ensure_all(
                &db,
                "v",
                &VectorIndexSpec {
                    property: "embedding",
                    metric: Metric::Cosine,
                    dim: None,
                },
                o,
            )
        });
        assert!(out.contains("Function.embedding"), "{out}");
        assert!(out.contains("Paper.embedding"), "{out}");
        assert!(
            !out.contains("Bare"),
            "a label without the property was indexed: {out}"
        );
        assert!(out.contains("2 label(s) indexed"), "{out}");

        // No label carries a made-up property: say so, index nothing.
        let none = cap(|o| {
            index_ensure_all(
                &db,
                "v",
                &VectorIndexSpec {
                    property: "nope",
                    metric: Metric::Cosine,
                    dim: None,
                },
                o,
            )
        });
        assert!(none.contains("no label"), "{none}");
    }

    /// The sync point round-trips through plane properties, and the watch
    /// startup can tell in-sync from behind from unknowable.
    #[cfg(feature = "digest")]
    #[test]
    fn sync_point_records_and_reads_back() {
        let dir = unique_path("syncpoint");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .arg("-C")
                    .arg(&dir)
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success(),
                "git {args:?}"
            );
        };
        run(&["init", "-q"]);
        run(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "c1",
        ]);

        let db = Database::in_memory().unwrap();
        db.create_plane("p", Properties::new()).unwrap();

        // Nothing recorded yet — the graph cannot be compared.
        assert_eq!(recorded_sync_point(&db, "p"), (None, None));

        record_sync_point(&db, "p", &dir).unwrap();
        let (commit, root) = recorded_sync_point(&db, "p");
        let head = git_head(&dir).unwrap();
        assert_eq!(commit.as_deref(), Some(head.as_str()));
        assert_eq!(
            root.as_deref(),
            Some(dir.canonicalize().unwrap().to_str().unwrap())
        );
        assert!(commit_known(&dir, &head));
        assert!(!commit_known(
            &dir,
            "0000000000000000000000000000000000000000"
        ));

        // A new commit: the recorded point is behind but known — the catch-up
        // case — and re-recording moves it forward.
        run(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "c2",
        ]);
        let new_head = git_head(&dir).unwrap();
        assert_ne!(commit.as_deref(), Some(new_head.as_str()));
        assert!(commit_known(&dir, commit.as_deref().unwrap()));
        record_sync_point(&db, "p", &dir).unwrap();
        assert_eq!(
            recorded_sync_point(&db, "p").0.as_deref(),
            Some(new_head.as_str())
        );

        // Outside a repository: recording is a quiet no-op.
        let plain = unique_path("syncpoint-plain");
        let _ = std::fs::remove_dir_all(&plain);
        std::fs::create_dir_all(&plain).unwrap();
        db.create_plane("q", Properties::new()).unwrap();
        record_sync_point(&db, "q", &plain).unwrap();
        assert_eq!(recorded_sync_point(&db, "q"), (None, None));

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&plain);
    }

    /// A repository whose first commit is unborn has no HEAD, exactly like a
    /// plain directory — but only one of them is worth waiting on, and
    /// `is_git_repo` is what tells `bootstrap_unborn` which it is looking at.
    #[cfg(feature = "digest")]
    #[test]
    fn an_unborn_repository_is_told_apart_from_a_plain_directory() {
        let base = unique_path("unborn");
        let _ = std::fs::remove_dir_all(&base);
        let unborn = base.join("repo");
        let plain = base.join("plain");
        std::fs::create_dir_all(&unborn).unwrap();
        std::fs::create_dir_all(&plain).unwrap();
        assert!(
            std::process::Command::new("git")
                .arg("-C")
                .arg(&unborn)
                .args(["init", "-q"])
                .output()
                .unwrap()
                .status
                .success()
        );

        // Neither can name a commit …
        assert!(git_head(&unborn).is_err());
        assert!(git_head(&plain).is_err());
        // … but the repository will have one, and the directory will not.
        assert!(is_git_repo(&unborn));
        assert!(!is_git_repo(&plain));

        let _ = std::fs::remove_dir_all(&base);
    }

    /// The fingerprint that lets a ref reach the history plane without a
    /// commit behind it (ROADMAP §11).
    ///
    /// Built against a real repository and the real `git` binary, because what
    /// is being relied on is how git *writes* a ref — the claim that a tag or a
    /// branch changes the file metadata the walk reads. A hand-made directory
    /// would only test the walk.
    #[cfg(feature = "digest")]
    #[test]
    fn a_ref_that_moves_without_a_commit_changes_the_fingerprint() {
        let dir = unique_path("refs");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?} failed");
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "user.email", "t@example.invalid"]);
        run(&["config", "user.name", "t"]);
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        run(&["add", "a.txt"]);
        run(&["commit", "-qm", "one"]);

        let git_dir = dir.join(".git");
        let head = git_head(&dir).unwrap();
        let first = refs_fingerprint(&git_dir);

        // Nothing happened: the same repository reads the same. Without this
        // the watcher would refold history every two seconds.
        assert_eq!(refs_fingerprint(&git_dir), first, "stable while idle");

        // A tag on the commit already folded. HEAD does not move — which is
        // exactly why this case was open — but the fingerprint does.
        run(&["tag", "v1"]);
        assert_eq!(git_head(&dir).unwrap(), head, "tagging moves no HEAD");
        let tagged = refs_fingerprint(&git_dir);
        assert_ne!(tagged, first, "a tag has to be noticed");

        // So does a branch created on it, and deleting one again.
        run(&["branch", "side"]);
        let branched = refs_fingerprint(&git_dir);
        assert_ne!(branched, tagged, "a branch has to be noticed");
        assert_eq!(git_head(&dir).unwrap(), head);
        run(&["branch", "-D", "side"]);
        assert_ne!(refs_fingerprint(&git_dir), branched, "so does removing it");

        // And packing the refs away is a change to the same answer: the
        // fingerprint has to follow refs out of loose files into `packed-refs`
        // rather than go blind when git tidies up.
        let loose = refs_fingerprint(&git_dir);
        run(&["pack-refs", "--all"]);
        assert!(
            git_dir.join("packed-refs").is_file(),
            "the test's premise: git packed the refs"
        );
        assert_ne!(refs_fingerprint(&git_dir), loose, "packing is a move too");

        // A directory that is not a repository answers rather than panicking:
        // the watcher calls this every tick and must not care.
        let _ = refs_fingerprint(Path::new("/nonexistent-git-dir"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `git diff --name-status -z` per status letter: one path each, except
    /// renames/copies which carry source then destination.
    #[cfg(feature = "digest")]
    #[test]
    fn name_status_parses_every_shape_the_diff_emits() {
        let raw =
            b"M src/lib.rs A src/new.rs D old.rs R100 from.rs to.rs C75 base.rs copy.rs T link.rs ";
        let (changed, deleted) = parse_name_status(raw);
        assert_eq!(
            changed,
            vec!["src/lib.rs", "src/new.rs", "to.rs", "copy.rs", "link.rs"]
        );
        // A rename's source is gone; a copy's still exists.
        assert_eq!(deleted, vec!["old.rs", "from.rs"]);
    }

    #[cfg(feature = "digest")]
    #[test]
    fn name_status_survives_truncated_input() {
        // A status with no path (defensive; git won't produce it).
        assert_eq!(parse_name_status(b"M "), (vec![], vec![]));
        assert_eq!(parse_name_status(b""), (vec![], vec![]));
    }

    #[cfg(feature = "digest")]
    #[test]
    fn the_chooser_tags_installed_and_upgradable_against_the_release_hash() {
        let installed: std::collections::BTreeMap<String, String> = [
            ("rust".to_string(), "aaaa".to_string()),
            ("go".to_string(), "bbbb".to_string()),
        ]
        .into();
        // Hash matches the release artifact → nothing to do.
        assert_eq!(official_status(&installed, "rust", "aaaa"), "[installed]");
        // A hash the catalog writes in a different case is the same hash.
        assert_eq!(official_status(&installed, "rust", "AAAA"), "[installed]");
        // Same name, different bytes — an older release or a local build.
        assert_eq!(official_status(&installed, "go", "cccc"), "[upgradable]");
        // Absent stays unmarked.
        assert_eq!(official_status(&installed, "ts", "dddd"), "");
    }

    /// The catalog is now data fetched from the extensions repository, so
    /// "are the pinned hashes well-formed" is that repository's CI to answer
    /// (`just check-catalog` there). What is still this binary's to get right
    /// is how it *renders* what it was handed — including an entry it cannot
    /// run, which must appear with its reason rather than quietly vanish.
    #[cfg(feature = "digest")]
    #[test]
    fn the_catalog_table_tags_each_entry_against_the_store() {
        let catalog: dr_strange_llm::Catalog = serde_json::from_str(
            r#"{"schema":1,"plugins":[
                 {"name":"rust","version":"1.4.1","claims":".rs",
                  "url":"https://example.invalid/rust.wasm","sha256":"aaaa"},
                 {"name":"go","version":"1.4.0","claims":".go",
                  "url":"https://example.invalid/go.wasm","sha256":"bbbb"},
                 {"name":"ts","version":"1.3.0","claims":".ts",
                  "url":"https://example.invalid/ts.wasm","sha256":"cccc"},
                 {"name":"zig","version":"0.1.0","claims":".zig",
                  "url":"https://example.invalid/zig.wasm","sha256":"dddd",
                  "min_drsg":"99.0.0"}]}"#,
        )
        .unwrap();
        let installed: std::collections::BTreeMap<String, String> = [
            // Installed and current.
            ("rust".to_string(), "aaaa".to_string()),
            // Installed, but not these bytes.
            ("go".to_string(), "0000".to_string()),
        ]
        .into();

        let picks = catalog.current();
        let mut buf: Vec<u8> = Vec::new();
        print_catalog(&picks, &installed, true, &mut buf).unwrap();
        let text = String::from_utf8(buf).unwrap();

        let line = |name: &str| {
            text.lines()
                .find(|l| l.contains(name))
                .unwrap_or_else(|| panic!("no row for {name} in:\n{text}"))
                .to_string()
        };
        assert!(line("rust").contains("1) "), "numbered: {text}");
        assert!(line("rust").contains("[installed]"), "{text}");
        assert!(line("go").contains("[upgradable]"), "{text}");
        // Absent: neither tag.
        assert!(!line("ts").contains('['), "{text}");
        // Unrunnable here, listed anyway, with the reason and the floor.
        let zig = line("zig");
        assert!(zig.contains("unsupported"), "{zig}");
        assert!(zig.contains("99.0.0"), "{zig}");

        // Unnumbered is the `plugin list --available` rendering.
        let mut plain: Vec<u8> = Vec::new();
        print_catalog(&picks, &installed, false, &mut plain).unwrap();
        assert!(!String::from_utf8(plain).unwrap().contains("1) "));
    }

    #[cfg(feature = "digest")]
    #[test]
    fn a_second_claimant_conflicts_but_a_reinstall_does_not() {
        let (dir, cfg) = scratch_store("conflict");
        let store = plugin_store(&cfg).unwrap();
        store.install(FIXTURE_WASM, "test").unwrap();

        // A different plugin claiming `.fix` collides with the incumbent…
        let hits =
            extension_conflicts(&store, "fixture2", std::slice::from_ref(&"fix".to_string()))
                .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "fixture");

        // …but the same name re-claiming its own extension is the upgrade
        // path, and a disjoint claim collides with nothing.
        assert!(
            extension_conflicts(&store, "fixture", std::slice::from_ref(&"fix".to_string()))
                .unwrap()
                .is_empty()
        );
        assert!(
            extension_conflicts(&store, "other", std::slice::from_ref(&"zig".to_string()))
                .unwrap()
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The retention a CLI command opens with is the one the store lives by:
    /// a commit below the window is refused, exactly as it would be under
    /// `serve`. Before, `open` ignored the setting and the CLI-only store
    /// kept every version ever written.
    #[cfg(feature = "native-backend")]
    #[test]
    fn open_applies_the_configured_retention() {
        let dir = unique_path("open-retain");
        remove_db(&dir);
        let db = open_store(&dir, false, Some(1)).unwrap();
        let plane = db.create_plane("p", Properties::new()).unwrap();
        let first = db.commit_seq().unwrap();
        for i in 0..3 {
            let mut w = plane.write().unwrap();
            w.create_node_with_key(&format!("n{i}"), &["N"], Properties::new())
                .unwrap();
            w.commit().unwrap();
        }
        assert!(
            plane.as_of(dr_strange_core::AsOf::Seq(first)).is_err(),
            "a commit outside the retained window must be refused"
        );
        drop(db);
        // `None` is unbounded: the same store, reopened without a bound,
        // reaches its first commit again (nothing was compacted away yet).
        let db = open_store(&dir, false, None).unwrap();
        let plane = db.plane("p").unwrap();
        assert!(plane.as_of(dr_strange_core::AsOf::Seq(first)).is_ok());
        drop(db);
        remove_db(&dir);
    }

    /// A temp path no other run can be using.
    ///
    /// The pid alone is not enough: a later process is given a pid an earlier
    /// one had, and whatever that run left behind is then in this run's way.
    /// What it leaves behind is not hypothetical — a database's index sidecars
    /// are written *beside* its directory, so `remove_dir_all` never removed
    /// them (`/tmp` collected a pair per run), and a `LOCK` the next run finds
    /// held is exactly how `open_applies_the_configured_retention` failed in
    /// CI while passing everywhere else.
    ///
    /// Gated to the features whose tests call it: a build with neither reaches
    /// no caller, and an unused helper is an error under `-D warnings`.
    #[cfg(any(feature = "digest", feature = "native-backend"))]
    fn unique_path(name: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        std::env::temp_dir().join(format!("drsg-cli-{name}-{}-{nanos}", std::process::id()))
    }

    /// Delete a test database: its directory *and* the `.hnsw` / `.bm25`
    /// sidecars beside it, which are siblings rather than children.
    ///
    /// Only the retention test opens a store on disk, so only that feature's
    /// build has a caller.
    #[cfg(feature = "native-backend")]
    fn remove_db(dir: &std::path::Path) {
        let _ = std::fs::remove_dir_all(dir);
        for ext in ["hnsw", "bm25"] {
            let mut path = dir.as_os_str().to_owned();
            path.push(format!(".{ext}"));
            let _ = std::fs::remove_file(std::path::PathBuf::from(path));
        }
    }

    /// Only the `init`/plugin-store tests need one, and both need the plugin
    /// host.
    #[cfg(feature = "digest")]
    fn scratch_dir(name: &str) -> std::path::PathBuf {
        let dir = unique_path(&format!("init-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(feature = "digest")]
    #[test]
    fn pick_free_port_returns_a_bindable_loopback_address() {
        let addr = pick_free_port().unwrap();
        assert_eq!(addr.ip(), std::net::IpAddr::from([127, 0, 0, 1]));
        assert_ne!(addr.port(), 0);
        // The picked port is actually free to bind again immediately after.
        std::net::TcpListener::bind(addr).unwrap();
    }

    /// The two ways a spawn fails are told apart, because only a child that
    /// died — a port lost to a race — is worth a second port.
    #[cfg(all(feature = "digest", unix))]
    #[test]
    fn wait_for_listener_tells_a_dead_child_from_a_slow_one() {
        let addr = pick_free_port().unwrap();
        let short = std::time::Duration::from_millis(300);
        let mut dead = std::process::Command::new("sh")
            .args(["-c", "exit 1"])
            .spawn()
            .unwrap();
        assert_eq!(
            wait_for_listener(addr, &mut dead, short),
            Listener::ChildExited
        );
        let mut slow = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        assert_eq!(
            wait_for_listener(addr, &mut slow, short),
            Listener::TimedOut
        );
        let _ = slow.kill();
        let _ = slow.wait();
    }

    /// A stranger that took the picked port and listens is not the child:
    /// the wait does not call a connection it accepts "up", it keeps
    /// waiting for the child's own `/health` — and reports the child's exit
    /// when the child, unable to bind, gives up.
    #[cfg(all(feature = "digest", unix))]
    #[test]
    fn wait_for_listener_is_not_fooled_by_a_stranger_on_the_port() {
        let stranger = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = stranger.local_addr().unwrap();
        // Accept and answer like a drsg would — with somebody else's pid.
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write as _};
            for conn in stranger.incoming() {
                let Ok(mut sock) = conn else { continue };
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf);
                let body = format!("{{\"status\":\"ok\",\"pid\":{}}}", u32::MAX - 7);
                let _ = write!(
                    sock,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        let short = std::time::Duration::from_millis(400);
        let mut slow = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        assert_eq!(
            wait_for_listener(addr, &mut slow, short),
            Listener::TimedOut
        );
        let _ = slow.kill();
        let _ = slow.wait();
        let mut dead = std::process::Command::new("sh")
            .args(["-c", "exit 1"])
            .spawn()
            .unwrap();
        assert_eq!(
            wait_for_listener(addr, &mut dead, short),
            Listener::ChildExited
        );
        drop(server);
    }

    /// A pid read out of an HTTP body is not signalled until the system
    /// confirms it is a drsg: this test binary is one, a `sleep` is not.
    #[cfg(all(feature = "digest", target_os = "linux"))]
    #[test]
    fn only_a_drsg_process_is_stopped() {
        assert!(process_is_drsg(std::process::id()));
        let mut other = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        // Between fork and exec the child still wears this binary's cmdline;
        // give it a moment to become `sleep`.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while process_is_drsg(other.id()) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!process_is_drsg(other.id()));
        let _ = other.kill();
        let _ = other.wait();
        // A pid nobody has: nothing to see, so nothing to refuse.
        assert!(process_is_drsg(u32::MAX - 1));
    }

    #[cfg(feature = "digest")]
    #[test]
    fn ensure_gitignore_patterns_is_idempotent_and_preserves_unrelated_lines() {
        let dir = scratch_dir("gitignore");
        std::fs::write(dir.join(".gitignore"), "node_modules/\n*.drsg\n").unwrap();

        ensure_gitignore_patterns(&dir).unwrap();
        let first = std::fs::read_to_string(dir.join(".gitignore")).unwrap();
        assert!(
            first.contains("node_modules/"),
            "kept unrelated line: {first}"
        );
        for pat in GITIGNORE_PATTERNS {
            assert!(first.contains(pat), "missing {pat}: {first}");
        }

        ensure_gitignore_patterns(&dir).unwrap();
        let second = std::fs::read_to_string(dir.join(".gitignore")).unwrap();
        assert_eq!(first, second, "a second run must not duplicate lines");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "digest")]
    #[test]
    fn mcp_json_upsert_adds_overwrites_and_preserves_other_entries() {
        let dir = scratch_dir("mcpjson");
        let addr: std::net::SocketAddr = "127.0.0.1:12345".parse().unwrap();

        // Fresh file: creates `mcpServers` and the entry.
        write_mcp_json_entry(&dir, &addr, "tok1").unwrap();
        let v: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(".mcp.json")).unwrap()).unwrap();
        assert_eq!(
            v["mcpServers"]["drsg-watch"]["url"],
            "http://127.0.0.1:12345/mcp"
        );
        assert_eq!(
            v["mcpServers"]["drsg-watch"]["headers"]["Authorization"],
            "Bearer tok1"
        );

        // An existing, unrelated server entry survives an overwrite.
        let mut v = v;
        v["mcpServers"]["other"] = json!({"type": "stdio", "command": "foo"});
        std::fs::write(
            dir.join(".mcp.json"),
            serde_json::to_string_pretty(&v).unwrap(),
        )
        .unwrap();

        write_mcp_json_entry(&dir, &addr, "tok2").unwrap();
        let v: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(".mcp.json")).unwrap()).unwrap();
        assert_eq!(
            v["mcpServers"]["drsg-watch"]["headers"]["Authorization"], "Bearer tok2",
            "must overwrite in place, not duplicate"
        );
        assert_eq!(
            v["mcpServers"]["other"]["command"], "foo",
            "unrelated entry preserved"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `.mcp.json` is the only place the generated token is ever written, so
    /// a restart that keeps agents' configs valid depends on reading back
    /// exactly what was written — and on declining to guess at anything else.
    #[cfg(feature = "digest")]
    #[test]
    fn the_recorded_endpoint_round_trips_and_rejects_what_init_did_not_write() {
        let dir = scratch_dir("recorded-endpoint");
        let addr: std::net::SocketAddr = "127.0.0.1:41111".parse().unwrap();

        // Nothing written yet: a first run, not a restart.
        assert_eq!(recorded_endpoint(&dir), None);

        write_mcp_json_entry(&dir, &addr, "tok-1").unwrap();
        assert_eq!(
            recorded_endpoint(&dir),
            Some((addr, "tok-1".to_string())),
            "the address and token must survive the round trip verbatim"
        );

        // A file that exists but says nothing `init` would recognise — a
        // hand-written stdio entry, a different server — is not an endpoint
        // to restart, and must not be read as one.
        let write = |v: Value| {
            std::fs::write(dir.join(".mcp.json"), serde_json::to_string(&v).unwrap()).unwrap()
        };
        write(json!({ "mcpServers": { "other": { "type": "stdio", "command": "foo" } } }));
        assert_eq!(recorded_endpoint(&dir), None, "another server's entry");
        write(json!({ "mcpServers": { "drsg-watch": { "type": "stdio", "command": "drsg" } } }));
        assert_eq!(recorded_endpoint(&dir), None, "no url to connect to");
        write(json!({ "mcpServers": { "drsg-watch": {
            "url": "http://127.0.0.1:41111/mcp", "headers": { "Authorization": "Basic nope" },
        } } }));
        assert_eq!(recorded_endpoint(&dir), None, "not a bearer token");
        std::fs::write(dir.join(".mcp.json"), "{ not json").unwrap();
        assert_eq!(recorded_endpoint(&dir), None, "unparseable file");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The probe must answer "no drsg here" for silence *and* for a stranger
    /// on the port — after a reboot the OS may well have handed that
    /// arbitrary port to something else.
    #[cfg(feature = "digest")]
    #[test]
    fn health_says_no_for_a_dead_port_and_for_a_process_that_is_not_drsg() {
        use std::io::{Read, Write as _};
        let quick = std::time::Duration::from_millis(500);

        // Bound and drop: nothing is listening on that port any more.
        let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_addr = dead.local_addr().unwrap();
        drop(dead);
        assert!(health_probe(dead_addr, quick).is_none());

        // A listener that accepts and answers, but is not drsg.
        let stranger = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let stranger_addr = stranger.local_addr().unwrap();
        let t = std::thread::spawn(move || {
            if let Ok((mut sock, _)) = stranger.accept() {
                let mut buf = [0u8; 512];
                let _ = sock.read(&mut buf);
                let _ = sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi");
            }
        });
        assert!(
            health_probe(stranger_addr, quick).is_none(),
            "200 OK is not enough"
        );
        t.join().unwrap();
    }

    /// `--rebuild` has to stop the server holding the database, and the only
    /// portable way to learn which process that is, is to ask it. A server
    /// that answers without saying is not an error — it is one from before
    /// the field existed, and `init` says so rather than killing a guess.
    #[cfg(feature = "digest")]
    #[test]
    fn health_reports_which_process_answered() {
        let ok = |body: &str| {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\n\r\n{body}",
                body.len()
            )
        };
        assert_eq!(
            read_health(&ok(r#"{"status":"ok","pid":4242}"#)),
            Some(Some(4242))
        );
        assert_eq!(
            read_health(&ok(r#"{"status":"ok"}"#)),
            Some(None),
            "a server from before the field is answering, not misbehaving"
        );
        // Not drsg, whatever it is.
        assert_eq!(read_health(&ok("hi")), None);
        assert_eq!(read_health("HTTP/1.1 404 Not Found\r\n\r\n"), None);
        assert_eq!(read_health(""), None);
    }

    #[cfg(feature = "digest")]
    #[test]
    fn agent_probes_skip_when_their_marker_is_absent() {
        let dir = scratch_dir("no-markers");
        let addr: std::net::SocketAddr = "127.0.0.1:12345".parse().unwrap();

        assert!(!probe_and_write_cursor(&dir, &addr, "tok", false).unwrap());
        assert!(!probe_and_write_opencode(&dir, &addr, false).unwrap());
        assert!(!probe_and_write_gemini(&dir, &addr, false).unwrap());
        assert!(!probe_and_write_codex(&dir, &addr, false).unwrap());
        assert!(!dir.join(".cursor").exists());
        assert!(!dir.join(".opencode.json").exists());
        assert!(!dir.join(".gemini").exists());
        assert!(!dir.join(".codex").exists());
        assert!(
            probe_and_write_claude_hooks(&dir, &dir.join("hooks"), false)
                .unwrap()
                .is_none()
        );
        assert!(!dir.join(".claude").exists());
        assert!(!dir.join("hooks").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "digest")]
    #[test]
    fn claude_hooks_are_installed_once_and_repointed_not_repeated() {
        let dir = scratch_dir("claude-hooks");
        std::fs::create_dir_all(dir.join(".claude")).unwrap();
        let hooks = dir.join("data").join("hooks");
        let installed = |at: &Path, user_has_claude: bool| {
            probe_and_write_claude_hooks(&dir, at, user_has_claude)
                .unwrap()
                .is_some()
        };

        assert!(installed(&hooks, false));
        for (name, _) in CLAUDE_HOOKS {
            let script = hooks.join(name);
            assert!(script.is_file(), "{name} written");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_ne!(
                    std::fs::metadata(&script).unwrap().permissions().mode() & 0o111,
                    0,
                    "{name} executable"
                );
            }
        }
        let settings = dir.join(".claude/settings.local.json");
        let read = || -> Value {
            serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap()
        };
        let v = read();
        assert_eq!(v["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);
        assert_eq!(v["hooks"]["PreToolUse"][0]["matcher"], "Bash");
        assert_eq!(
            v["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
            hooks.join("drsg-shell-guard").display().to_string()
        );
        assert_eq!(v["hooks"]["SessionStart"].as_array().unwrap().len(), 1);
        assert!(v["hooks"]["SessionStart"][0].get("matcher").is_none());

        // Again, from a moved data directory: repointed, and still one each.
        let moved = dir.join("elsewhere").join("hooks");
        assert!(installed(&moved, true));
        let v = read();
        assert_eq!(v["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);
        assert_eq!(
            v["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
            moved.join("drsg-shell-guard").display().to_string()
        );
        assert_eq!(v["hooks"]["SessionStart"].as_array().unwrap().len(), 1);

        // Someone else's hooks and settings survive untouched — including a
        // hook whose command merely *ends in* our script's name, or runs our
        // script with arguments of its own. Only an exact path is ours.
        std::fs::write(
            &settings,
            r#"{"permissions": {"allow": ["Bash(git:*)"]}, "hooks": {"PreToolUse": [
                {"matcher": "Write", "hooks": [{"type": "command", "command": "/x/lint"}]},
                {"matcher": "Bash", "hooks": [
                    {"type": "command", "command": "/x/my-drsg-shell-guard"},
                    {"type": "command", "command": "/x/wrap drsg-shell-guard"}
                ]}
            ]}}"#,
        )
        .unwrap();
        assert!(installed(&hooks, true));
        let v = read();
        assert_eq!(v["permissions"]["allow"][0], "Bash(git:*)");
        assert_eq!(v["hooks"]["PreToolUse"].as_array().unwrap().len(), 3);
        assert_eq!(
            v["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
            "/x/lint"
        );
        assert_eq!(
            v["hooks"]["PreToolUse"][1]["hooks"][0]["command"],
            "/x/my-drsg-shell-guard"
        );
        assert_eq!(
            v["hooks"]["PreToolUse"][1]["hooks"][1]["command"],
            "/x/wrap drsg-shell-guard"
        );
        assert_eq!(
            v["hooks"]["PreToolUse"][2]["hooks"][0]["command"],
            hooks.join("drsg-shell-guard").display().to_string()
        );

        // A data directory with a space in its path: the command is written
        // quoted so the shell runs the script, and a second `init` still
        // recognises it as ours — once, not once per run. An unquoted spaced
        // path an earlier init wrote is repointed rather than duplicated.
        let spaced = dir.join("my data").join("hooks");
        let unquoted = spaced.join("drsg-shell-guard").display().to_string();
        std::fs::write(
            &settings,
            serde_json::to_string(&json!({"hooks": {"PreToolUse": [
                {"matcher": "Bash", "hooks": [{"type": "command", "command": unquoted}]}
            ]}}))
            .unwrap(),
        )
        .unwrap();
        assert!(installed(&spaced, true));
        assert!(installed(&spaced, true));
        let v = read();
        assert_eq!(v["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);
        assert_eq!(
            v["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
            format!("'{}'", spaced.join("drsg-shell-guard").display())
        );
        assert_eq!(v["hooks"]["SessionStart"].as_array().unwrap().len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A hook someone has edited is copied aside before `init` replaces it,
    /// and the path is reported. A hook that is already what the binary would
    /// write is left alone, so a second `init` cannot overwrite that backup
    /// with a copy of its own output.
    #[cfg(feature = "digest")]
    #[test]
    fn an_edited_hook_is_kept_when_init_replaces_it() {
        let dir = scratch_dir("claude-hooks-edited");
        std::fs::create_dir_all(dir.join(".claude")).unwrap();
        let hooks = dir.join("data").join("hooks");
        let install = || {
            probe_and_write_claude_hooks(&dir, &hooks, false)
                .unwrap()
                .unwrap()
        };
        let (name, shipped) = CLAUDE_HOOKS[0];
        let guard = hooks.join(name);
        let backup = guard.with_extension("bak");

        // A first install, and a re-run over untouched hooks, keep nothing.
        assert!(install().is_empty());
        assert!(!backup.exists());
        assert!(install().is_empty());
        assert!(!backup.exists());

        // A tuned guard survives as a `.bak`, and the hook in place is the
        // one this binary carries.
        let mine = format!("{shipped}# a rule of my own\n");
        std::fs::write(&guard, &mine).unwrap();
        assert_eq!(install(), vec![backup.clone()]);
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), mine);
        assert_eq!(std::fs::read_to_string(&guard).unwrap(), shipped);

        // The next `init` has nothing to keep, so the backup is still theirs.
        assert!(install().is_empty());
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), mine);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Shell commands the guard must redirect: a search or a read of code,
    /// however it is spelled.
    #[cfg(feature = "digest")]
    const GUARD_REDIRECTS: &[&str] = &[
        "rg 'fn main' crates/",
        "grep -rn needle src",
        "cat src/lib.rs",
        "sed -n '10,40p' src/lib.rs",
        "head -50 src/lib.rs",
        "RUST_LOG=debug rg needle",
        "rtk grep needle src",
        "/usr/bin/grep needle x",
        "rg needle | head",
        "git show HEAD~3:src/lib.rs",
        "rtk git show v1:README.md",
        "git grep needle v1",
        "git log -p src/a.rs",
        "git log -L 10,20:src/a.rs",
        "git log --patch -3",
        // A redirect *inside a pattern* is a search, not a write: the guard
        // used to wave anything with a `>` through.
        "rg '>' src",
        "grep -rn \"a -> b\" src",
        "rg 'impl<T> Foo' src",
        "rg \\> src",
        "grep -rn 'x << 1' src",
        // stderr to /dev/null is still a read.
        "rg needle src 2>/dev/null",
        // The hatch is an env assignment, not a substring. Searching for it,
        // or naming it in a comment, used to turn the guard off — which made
        // auditing this hook a way of disabling it.
        "grep -n DRSG_RAW=1 foo.rs",
        "rg 'DRSG_RAW=1' crates/",
        "cat notes.md # mentions DRSG_RAW=1",
    ];

    /// Shell commands the guard must leave alone: a write, a build, a prefixed
    /// read, and every `git` subcommand that is not a read of old code.
    #[cfg(feature = "digest")]
    const GUARD_PASSES: &[&str] = &[
        "git status",
        "git log --oneline -5",
        "git log --pretty=oneline",
        "git show --stat HEAD",
        "git commit -m 'fix: the thing'",
        "git diff HEAD~1",
        "cargo test -p x",
        "DRSG_RAW=1 rg needle src",
        "RUST_LOG=debug DRSG_RAW=1 rg needle src",
        "cat > out.txt <<'EOF'\nhello\nEOF",
        "cat a.txt > b.txt",
        "grep -v junk in.txt >> out.txt",
        "cat <<EOF > notes.md\nx\nEOF",
        "sed -i 's/a/b/' src/lib.rs",
        "echo hi | grep h",
        "ls -la",
    ];

    /// Whether the guard can be driven here at all — it is a bash script that
    /// parses its payload with jq or python3.
    #[cfg(feature = "digest")]
    fn guard_runnable() -> bool {
        let has = |tool: &str| {
            std::process::Command::new("sh")
                .args(["-c", &format!("command -v {tool}")])
                .output()
                .is_ok_and(|o| o.status.success())
        };
        has("bash") && (has("jq") || has("python3"))
    }

    /// Drive the installed guard with one `PreToolUse` payload, returning its
    /// exit code and what it wrote to stderr.
    #[cfg(feature = "digest")]
    fn run_guard(
        script: &Path,
        command: &str,
        session: Option<&str>,
        env: &[(&str, &str)],
    ) -> (i32, String) {
        use std::io::Write as _;
        let mut cmd = std::process::Command::new("bash");
        cmd.arg(script);
        for (key, value) in env {
            cmd.env(key, value);
        }
        let mut child = cmd
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut input = json!({ "tool_name": "Bash", "tool_input": { "command": command } });
        if let Some(id) = session {
            input["session_id"] = Value::String(id.to_string());
        }
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    /// The guard blocks a shell search or read on code and lets everything
    /// else through, by the host's exit-code protocol. Runs the real script,
    /// so it needs bash and a JSON parser (jq or python3) — skipped without.
    #[cfg(feature = "digest")]
    #[test]
    fn the_shell_guard_redirects_searches_and_reads_and_nothing_else() {
        if !guard_runnable() {
            eprintln!("bash and jq/python3 are needed to run the guard — skipping");
            return;
        }
        let dir = scratch_dir("guard");
        let script = dir.join("drsg-shell-guard");
        write_executable(&script, CLAUDE_HOOKS[0].1).unwrap();
        let run = |command: &str| run_guard(&script, command, None, &[]);

        for blocked in GUARD_REDIRECTS {
            let (code, err) = run(blocked);
            assert_eq!(code, 2, "`{blocked}` should be redirected");
            assert!(err.contains("snippet(name | path:start-end)"), "{err}");
            assert!(err.contains("recall(name | pattern, at, vs?)"), "{err}");
            assert!(err.contains("DRSG_RAW=1"), "{err}");
            // The vocabulary comes before the blunt bypass: the first thing
            // the message teaches is how to say why the shell is right.
            assert!(err.contains("DRSG_RAW=outside <command>"), "{err}");
            assert!(err.contains("DRSG_RAW=git <command>"), "{err}");
        }
        for allowed in GUARD_PASSES {
            let (code, _) = run(allowed);
            assert_eq!(code, 0, "`{allowed}` should pass");
        }
        // Unparseable input is let through, never blocked.
        let mut child = std::process::Command::new("bash")
            .arg(&script)
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        {
            use std::io::Write as _;
            child.stdin.take().unwrap().write_all(b"not json").unwrap();
        }
        assert_eq!(child.wait().unwrap().code(), Some(0));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The escape hatch: a named reason passes unremarked however often it is
    /// leaned on, a reasonless one is counted, and every `DRSG_NAG_EVERY` uses
    /// print the verbs once and reset the tally — so the retry the message
    /// promises always goes through.
    #[cfg(feature = "digest")]
    #[test]
    fn the_shell_guard_counts_the_reasonless_escape_hatch() {
        if !guard_runnable() {
            eprintln!("bash and jq/python3 are needed to run the guard — skipping");
            return;
        }
        let dir = scratch_dir("guard-hatch");
        let script = dir.join("drsg-shell-guard");
        write_executable(&script, CLAUDE_HOOKS[0].1).unwrap();
        let tally = dir.join("tally");
        std::fs::create_dir_all(&tally).unwrap();
        let home = tally.to_string_lossy().into_owned();
        let env = [("TMPDIR", home.as_str()), ("DRSG_NAG_EVERY", "3")];
        let run = |command: &str, session: Option<&str>| run_guard(&script, command, session, &env);

        // A stated reason is never counted, however long it is leaned on.
        for i in 0..100 {
            let (code, _) = run("DRSG_RAW=git git log -p src/a.rs", Some("named"));
            assert_eq!(code, 0, "use {i} of a reasoned hatch should pass");
        }
        for reason in ["outside", "mine", "logs", "lag"] {
            for _ in 0..3 {
                let (code, _) = run(&format!("DRSG_RAW={reason} cat notes.md"), Some("named"));
                assert_eq!(code, 0, "`{reason}` should pass unremarked");
            }
        }

        // A reasonless one passes twice, is answered on the third, and the
        // retry that answer promises goes through.
        let mut nagged = 0;
        for (i, expected) in [0, 0, 2, 0, 0, 2, 0].into_iter().enumerate() {
            let (code, err) = run("DRSG_RAW=1 rg needle src", Some("bare"));
            assert_eq!(code, expected, "use {i} of a reasonless hatch");
            if code == 2 {
                nagged += 1;
                assert!(err.contains("3 shell reads past the graph"), "{err}");
                assert!(err.contains("impact(name)"), "{err}");
                assert!(err.contains("DRSG_RAW=outside"), "{err}");
            }
        }
        assert_eq!(nagged, 2);

        // `=notcode` is retired, so it is corrected rather than counted: the
        // word said docs were the shell's, and the plane holds them.
        for _ in 0..4 {
            let (code, err) = run("DRSG_RAW=notcode cat notes.md", Some("retired"));
            assert_eq!(code, 2, "a retired reason should be corrected");
            assert!(err.contains("`=notcode` is retired"), "{err}");
            assert!(err.contains("`=outside` is the reason"), "{err}");
        }
        assert!(!tally.join("drsg-guard-retired.count").exists());

        // An unrecognised word is a reasonless hatch, not a free one — or the
        // prefix would be as cheap as before with one more character.
        for (i, expected) in [0, 0, 2].into_iter().enumerate() {
            let (code, _) = run("DRSG_RAW=whatever rg needle src", Some("unknown"));
            assert_eq!(code, expected, "use {i} of an unnamed reason");
        }

        // Only a command the guard would have blocked is counted: the prefix
        // on a build, or on a write, says nothing about reading code.
        for _ in 0..6 {
            assert_eq!(run("DRSG_RAW=1 cargo build", Some("neither")).0, 0);
            assert_eq!(run("DRSG_RAW=1 cat a.txt > b.txt", Some("neither")).0, 0);
        }
        assert!(!tally.join("drsg-guard-neither.count").exists());

        // A payload with no session id falls back to the parent pid rather
        // than crashing, and counts the same way.
        for (i, expected) in [0, 0, 2].into_iter().enumerate() {
            let (code, _) = run("DRSG_RAW=1 rg needle src", None);
            assert_eq!(code, expected, "use {i} without a session id");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "digest")]
    #[test]
    fn cursor_probe_writes_the_mcp_shape_when_dot_cursor_exists() {
        let dir = scratch_dir("cursor");
        std::fs::create_dir_all(dir.join(".cursor")).unwrap();
        let addr: std::net::SocketAddr = "127.0.0.1:12345".parse().unwrap();

        assert!(probe_and_write_cursor(&dir, &addr, "tok", false).unwrap());
        let v: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(".cursor/mcp.json")).unwrap())
                .unwrap();
        assert_eq!(
            v["mcpServers"]["drsg-watch"]["url"],
            "http://127.0.0.1:12345/mcp"
        );
        // Cursor's file carries the token itself (a desktop app has no shell
        // environment to read one from), so `init`'s .gitignore block covers
        // it — every file written with a literal token is in that block.
        assert!(GITIGNORE_PATTERNS.contains(&".cursor/mcp.json"));
        assert!(GITIGNORE_PATTERNS.contains(&".mcp.json"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The machine signal alone configures an agent, which is what a first
    /// `init` in a fresh checkout has to go on: no repository marker exists
    /// yet, and the user still wants the agent they run to be set up.
    #[cfg(feature = "digest")]
    #[test]
    fn the_machine_signal_alone_configures_each_agent() {
        let dir = scratch_dir("machine-signal");
        std::fs::create_dir_all(&dir).unwrap();
        let addr: std::net::SocketAddr = "127.0.0.1:12345".parse().unwrap();

        assert!(probe_and_write_cursor(&dir, &addr, "tok", true).unwrap());
        assert!(probe_and_write_opencode(&dir, &addr, true).unwrap());
        assert!(probe_and_write_gemini(&dir, &addr, true).unwrap());
        assert!(probe_and_write_codex(&dir, &addr, true).unwrap());

        for rel in [
            ".cursor/mcp.json",
            ".opencode.json",
            ".gemini/settings.json",
        ] {
            let v: Value =
                serde_json::from_str(&std::fs::read_to_string(dir.join(rel)).unwrap()).unwrap();
            let entry = v
                .get("mcpServers")
                .or_else(|| v.get("mcp"))
                .and_then(|m| m.get(MCP_SERVER_NAME))
                .unwrap_or_else(|| panic!("{rel} has no {MCP_SERVER_NAME} entry"));
            let url = entry.get("url").or_else(|| entry.get("httpUrl")).unwrap();
            assert_eq!(url, "http://127.0.0.1:12345/mcp", "{rel}");
        }
        let codex = std::fs::read_to_string(dir.join(".codex/config.toml")).unwrap();
        assert!(codex.contains("127.0.0.1:12345"), "{codex}");

        // Only Cursor's file carries the literal token, and only that one is
        // in the .gitignore block — the terminal clients name the env var.
        let cursor = std::fs::read_to_string(dir.join(".cursor/mcp.json")).unwrap();
        assert!(cursor.contains("Bearer tok"));
        for rel in [
            ".opencode.json",
            ".gemini/settings.json",
            ".codex/config.toml",
        ] {
            let written = std::fs::read_to_string(dir.join(rel)).unwrap();
            assert!(!written.contains("Bearer tok"), "{rel} leaked the token");
            assert!(written.contains(CODEX_TOKEN_ENV_VAR), "{rel}");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Trae takes the token outright — a desktop IDE has no shell to read one
    /// from — and Kimi Code takes only the *name* of an environment variable,
    /// which is the field that keeps a token out of a terminal client's file.
    #[cfg(feature = "digest")]
    #[test]
    fn the_cn_agents_each_get_their_own_shape() {
        let dir = scratch_dir("cn-agents");
        let addr: std::net::SocketAddr = "127.0.0.1:12345".parse().unwrap();

        // Neither signal: nothing is created for either.
        assert!(!probe_and_write_trae(&dir, &addr, "tok", false).unwrap());
        assert!(!probe_and_write_kimi(&dir, &addr, false).unwrap());
        assert!(!dir.join(".trae").exists());
        assert!(!dir.join(".kimi-code").exists());

        // The machine signal alone is enough, as it is for every other agent.
        assert!(probe_and_write_trae(&dir, &addr, "tok", true).unwrap());
        let v: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(".trae/mcp.json")).unwrap())
                .unwrap();
        assert_eq!(
            v["mcpServers"]["drsg-watch"]["url"],
            "http://127.0.0.1:12345/mcp"
        );
        // No `type`: a url is what makes a Trae entry remote.
        assert!(v["mcpServers"]["drsg-watch"]["type"].is_null());
        assert_eq!(
            v["mcpServers"]["drsg-watch"]["headers"]["Authorization"],
            "Bearer tok"
        );

        assert!(probe_and_write_kimi(&dir, &addr, true).unwrap());
        let v: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join(".kimi-code/mcp.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            v["mcpServers"]["drsg-watch"]["bearerTokenEnvVar"],
            CODEX_TOKEN_ENV_VAR
        );
        // The token itself must not be anywhere in that file.
        let raw = std::fs::read_to_string(dir.join(".kimi-code/mcp.json")).unwrap();
        assert!(!raw.contains("tok"), "{raw}");

        // A repository marker works without the machine signal.
        let fresh = scratch_dir("cn-agents-repo");
        std::fs::create_dir_all(fresh.join(".trae")).unwrap();
        assert!(probe_and_write_trae(&fresh, &addr, "tok", false).unwrap());
        let _ = std::fs::remove_dir_all(&fresh);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "digest")]
    #[test]
    fn opencode_probe_only_fires_on_an_existing_opencode_json() {
        let dir = scratch_dir("opencode");
        let addr: std::net::SocketAddr = "127.0.0.1:12345".parse().unwrap();

        // No pre-existing `.opencode.json`: nothing is created.
        assert!(!probe_and_write_opencode(&dir, &addr, false).unwrap());
        assert!(!dir.join(".opencode.json").exists());

        // Once it exists, the entry is upserted under `mcp`, not `mcpServers`.
        std::fs::write(dir.join(".opencode.json"), "{}").unwrap();
        assert!(probe_and_write_opencode(&dir, &addr, false).unwrap());
        let v: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(".opencode.json")).unwrap())
                .unwrap();
        assert_eq!(v["mcp"]["drsg-watch"]["type"], "remote");
        assert_eq!(v["mcp"]["drsg-watch"]["url"], "http://127.0.0.1:12345/mcp");
        // A file that predates `init` is probably committed: it carries an
        // environment reference in OpenCode's own syntax, never the token.
        assert_eq!(
            v["mcp"]["drsg-watch"]["headers"]["Authorization"],
            "Bearer {env:DRSG_TOKEN}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "digest")]
    #[test]
    fn gemini_probe_uses_http_url_field_not_url() {
        let dir = scratch_dir("gemini");
        std::fs::create_dir_all(dir.join(".gemini")).unwrap();
        let addr: std::net::SocketAddr = "127.0.0.1:12345".parse().unwrap();

        assert!(probe_and_write_gemini(&dir, &addr, false).unwrap());
        let v: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join(".gemini/settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            v["mcpServers"]["drsg-watch"]["httpUrl"],
            "http://127.0.0.1:12345/mcp"
        );
        // Gemini resolves `$NAME` from the environment; the shared settings
        // file never holds the token itself.
        assert_eq!(
            v["mcpServers"]["drsg-watch"]["headers"]["Authorization"],
            "Bearer $DRSG_TOKEN"
        );
        assert!(
            v["mcpServers"]["drsg-watch"]["url"].is_null(),
            "must use httpUrl, not url"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "digest")]
    #[test]
    fn codex_probe_writes_toml_with_env_var_name_never_the_raw_token() {
        let dir = scratch_dir("codex");
        std::fs::create_dir_all(dir.join(".codex")).unwrap();
        let addr: std::net::SocketAddr = "127.0.0.1:12345".parse().unwrap();

        assert!(probe_and_write_codex(&dir, &addr, false).unwrap());
        let rendered = std::fs::read_to_string(dir.join(".codex/config.toml")).unwrap();
        let v: toml::Value = toml::from_str(&rendered).unwrap();
        assert_eq!(
            v["mcp_servers"]["drsg-watch"]["url"].as_str().unwrap(),
            "http://127.0.0.1:12345/mcp"
        );
        assert_eq!(
            v["mcp_servers"]["drsg-watch"]["bearer_token_env_var"]
                .as_str()
                .unwrap(),
            CODEX_TOKEN_ENV_VAR
        );
        assert!(
            !rendered.contains("Bearer"),
            "the raw token must never land in this file: {rendered}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `init`'s output lands in terminals, CI logs and agent transcripts, so
    /// the lines it prints for the terminal clients say where the token is,
    /// never what it is.
    #[cfg(feature = "digest")]
    #[test]
    fn init_output_never_spells_the_token() {
        let dir = scratch_dir("token-output");
        let addr: std::net::SocketAddr = "127.0.0.1:12345".parse().unwrap();
        let token = "tok-must-stay-in-mcp-json";
        let hooks = dir.join("hooks");
        let mut out = Vec::new();

        // Every marker present, so every client's line is written and the
        // assertion below sees all of them.
        let machine = Machine {
            hooks_dir: &|| Ok(hooks.clone()),
            user_has: &|_| true,
        };
        write_agent_configs_with(&dir, &addr, token, &machine, &mut out).unwrap();
        let printed = String::from_utf8(out).unwrap();

        for client in ["OpenCode", "Gemini CLI", "Kimi Code", "Codex CLI"] {
            assert!(
                printed.contains(&format!("+ {client}: wrote")),
                "no {client} line:\n{printed}"
            );
        }
        assert!(
            !printed.contains(token),
            "init printed the token:\n{printed}"
        );
        // `--unhide` and not merely `drsg token`: the bare command masks what
        // it prints, so a hint without the flag would export the mask and meet
        // a 401.
        assert!(
            printed.contains(&format!(
                "export {CODEX_TOKEN_ENV_VAR}=$(drsg token --unhide"
            )),
            "{printed}"
        );
        // And it must need nothing but drsg: a reader without `jq` would
        // otherwise export an empty token and meet a 401 instead of an error.
        assert!(!printed.contains("jq"), "the hint needs jq:\n{printed}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `--unhide` reads the token back out of `.mcp.json` exactly, so
    /// `export DRSG_TOKEN=$(drsg token --unhide)` lands the secret `init`
    /// wrote — and the default shows no usable part of it.
    #[cfg(feature = "digest")]
    #[test]
    fn token_round_trips_only_when_unhidden() {
        let dir = scratch_dir("token-cmd");
        let addr: std::net::SocketAddr = "127.0.0.1:12345".parse().unwrap();
        // A generated token's length, since that is what the mask is sized for.
        let token = "A".repeat(INIT_TOKEN_LEN - 8) + "zZ9qLmXw";

        // Nothing written yet: the command says what to do, rather than
        // printing an empty line a shell would export as an empty token.
        let mut missing = Vec::new();
        let err = print_token(&dir, true, &mut missing).expect_err("no .mcp.json yet");
        assert!(missing.is_empty(), "nothing may reach stdout: {missing:?}");
        assert!(err.to_string().contains("drsg init"), "{err:#}");

        write_mcp_json_entry(&dir, &addr, &token).unwrap();

        let mut unhidden = Vec::new();
        print_token(&dir, true, &mut unhidden).unwrap();
        assert_eq!(
            String::from_utf8(unhidden).unwrap(),
            format!("{token}\n"),
            "`--unhide` is what the export line substitutes"
        );

        let mut masked = Vec::new();
        print_token(&dir, false, &mut masked).unwrap();
        let shown = String::from_utf8(masked).unwrap();
        assert!(
            !shown.contains(&token),
            "the default printed the token: {shown}"
        );
        assert_eq!(shown.trim(), "AAAA…LmXw <40 characters>");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The printed line is a command a reader pastes, so both shapes of it
    /// have to be exactly right: `--unhide`, or the shell exports the mask,
    /// and `--dir` whenever the repository is not the working directory.
    #[cfg(feature = "digest")]
    #[test]
    fn the_export_hint_asks_for_the_token_and_the_right_directory() {
        assert_eq!(
            token_export_hint(Path::new(".")),
            "export DRSG_TOKEN=$(drsg token --unhide)"
        );
        assert_eq!(
            token_export_hint(Path::new("/srv/repo")),
            "export DRSG_TOKEN=$(drsg token --unhide --dir /srv/repo)"
        );
    }

    /// The mask keeps four characters at each end to tell one token from
    /// another — but only where that is a small share of it. A short token,
    /// which a caller may have set by hand, is covered completely.
    #[cfg(feature = "digest")]
    #[test]
    fn the_mask_never_gives_away_a_short_token() {
        assert_eq!(redacted("abcdefghijklmnop"), "abcd…mnop <16 characters>");
        // One character below the floor: nothing of it is shown.
        assert_eq!(redacted("abcdefghijklmno"), "<hidden, 15 characters>");
        assert_eq!(redacted("hunter2"), "<hidden, 7 characters>");
        assert_eq!(redacted(""), "<hidden, 0 characters>");
        // Multi-byte characters are counted, not sliced through.
        let wide = "字".repeat(20);
        assert_eq!(redacted(&wide), "字字字字…字字字字 <20 characters>");
    }
}
