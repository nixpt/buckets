//! CLI entry point: `run`/`shell`/`env`/`info`/`list` subcommands (clap),
//! each driving [`resolve::resolve_multi`] then either exec'ing a command,
//! opening a shell, or printing the composed environment. See the
//! top-level README for the full command reference and spec format.

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::path::{Path, PathBuf};

mod cellar;
mod config;
mod env;
mod eval;
mod gui;
mod http;
mod index;
mod install;
mod inventory;
mod lang_install;
mod launcher;
mod project;
mod resolve;
// Library API (sandboxed_command, Sandbox::backend, ...) the CLI itself
// doesn't call; consumers such as crush-vm do.
#[allow(dead_code)]
mod sandbox;
mod session;
mod site;
mod types;
mod worktree;
mod bucketfile;
mod net;
mod herd;

use config::Config;
use index::Index;

/// Set by `herd_signal_handler` on SIGINT/SIGTERM; polled by `herd deploy`'s
/// wait loop. A plain atomic store is async-signal-safe, unlike the
/// `stdin().read_line()` this replaces (which only ever unblocked on stdin
/// EOF, not on an actual signal — every non-interactive invocation of
/// `herd deploy` shut itself down within ~1s of starting, and even in a
/// real terminal Ctrl-C bypassed this cleanup path entirely via the default
/// SIGINT action).
static HERD_STOP_SIGNAL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn herd_signal_handler(_sig: libc::c_int) {
    HERD_STOP_SIGNAL.store(true, std::sync::atomic::Ordering::SeqCst);
}

#[derive(Parser)]
#[command(name = "buckets", version, about = "Throwaway runtime buckets for AI agents")]
struct Cli {
    /// Use a zram-backed cache dir instead of host disk — requires an
    /// already-running `flare-up` session (see `squadron/bin/flare-up`).
    /// This flag does NOT provision one itself: flare sessions are
    /// deliberately session-scoped (a zram device's contents don't survive
    /// reboot on their own, so per-command provisioning would just add
    /// mount/unmount latency for no real ephemerality gain — see
    /// /workspace/projects/FLARE_FIREFLY_DESIGN.md). Run `sudo flare-up`
    /// once per session/agent, then pass `--flare` to any buckets
    /// invocation to use it. Errors clearly if no session is live rather
    /// than silently falling back to host disk.
    #[arg(long, global = true)]
    flare: bool,

    #[command(subcommand)]
    command: Command,
}

/// Resolve `--flare` into a `BUCKETS_CACHE_DIR` override by asking
/// `flare-status` (no root needed — it only reads state, doesn't
/// provision) for the mount path of an already-live session. Errors with
/// a pointer to `flare-up` rather than silently falling back to the
/// host-disk default, since a caller that explicitly asked for `--flare`
/// almost certainly doesn't want a silent downgrade.
fn resolve_flare_cache_dir() -> Result<String> {
    let output = std::process::Command::new("flare-status")
        .arg("--quiet")
        .output()
        .context("--flare: failed to run flare-status (is squadron/bin on PATH?)")?;

    if !output.status.success() {
        anyhow::bail!(
            "--flare: no live flare session — run 'sudo flare-up' first \
             (see squadron/bin/flare-up --help)"
        );
    }

    let mount = String::from_utf8(output.stdout)
        .context("--flare: flare-status printed non-UTF8 output")?
        .trim()
        .to_string();
    if mount.is_empty() {
        anyhow::bail!("--flare: flare-status succeeded but printed no mount path");
    }
    Ok(mount)
}

#[derive(Subcommand)]
enum Command {
    /// Run a command in an ephemeral runtime environment.
    ///
    /// Usage: buckets run node@20 -- script.js [args...]
    Run {
        /// Runtime spec(s) — can specify multiple like "node@20" "python@3.11"
        specs: Vec<String>,

        /// Command and arguments to run
        #[arg(last = true)]
        command: Vec<String>,

        /// Join a named buck-net virtual network instead of the default
        /// isolated (--unshare-net) mode. Multiple buckets on the same net
        /// can reach each other over loopback (127.0.0.1).
        #[arg(long)]
        net: Option<String>,

        /// Run unsandboxed (plain subprocess, no bwrap containment). The
        /// environment is still clean unless --inherit-env is given; cgroup
        /// limits and --timeout still apply; seccomp does not.
        #[arg(long)]
        no_sandbox: bool,

        #[command(flatten)]
        sandbox: SandboxOpts,
    },

    /// Open an interactive shell with the runtime in PATH.
    Shell {
        /// Runtime spec(s)
        specs: Vec<String>,

        /// Shell to use (default: current SHELL)
        #[arg(short, long)]
        shell: Option<String>,

        /// Run unsandboxed (plain subprocess, no bwrap containment).
        #[arg(long)]
        no_sandbox: bool,

        #[command(flatten)]
        sandbox: SandboxOpts,
    },

    /// Print the composed environment as shell exports or JSON.
    ///
    /// Usage:
    ///   buckets env node@20
    ///   buckets env node@20 python@3.11 --json
    ///   eval "$(buckets env node@20)"
    Env {
        /// Runtime spec(s)
        specs: Vec<String>,

        /// Output as JSON instead of shell exports
        #[arg(short, long)]
        json: bool,
    },

    /// Run a practice evaluation in a fresh, network-disabled sandbox.
    ///
    /// Usage: buckets eval --project ./work rust@latest -- cargo test
    Eval {
        /// Writable project directory visible inside the sandbox.
        #[arg(long)]
        project: String,

        /// Hard wall-clock limit in seconds.
        #[arg(long, default_value_t = 30)]
        timeout: u64,

        /// Runtime spec(s), for example `rust@latest` or `python@3.11`.
        specs: Vec<String>,

        /// Command to evaluate, after `--`.
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },

    /// Show resolution info for a spec (no installation).
    Info {
        /// Runtime spec(s)
        specs: Vec<String>,
    },

    /// List cached installations.
    List,

    /// Remove cached installations to reclaim disk space.
    ///
    /// The cache under $BUCKETS_CACHE_DIR only grows over time (by design —
    /// it's what makes the shared-cache concurrency model work); this is
    /// how you reclaim it.
    ///
    /// Usage:
    ///   buckets clean node@18                 # remove one version
    ///   buckets clean node                    # remove all versions of a project
    ///   buckets clean --all                   # remove the entire cache
    ///   buckets clean --all --older-than 30d  # ...only entries older than 30 days
    ///   buckets clean --all --dry-run         # preview without deleting
    Clean {
        /// Project (and optional @version) to remove, e.g. "node" or "node@18".
        /// Mutually exclusive with --all.
        spec: Option<String>,

        /// Remove the entire cache (or everything matching --older-than)
        /// instead of a single project. Required when no spec is given —
        /// a bare `buckets clean` with no target is refused rather than
        /// silently wiping a cache other agents may share.
        #[arg(long)]
        all: bool,

        /// Only remove entries whose version directory is older than this
        /// duration, e.g. "30d" (days) or "12h" (hours). Age is the
        /// directory's filesystem mtime (set at install time) — not a
        /// tracked last-used timestamp, since buckets doesn't record
        /// per-use access times today.
        #[arg(long)]
        older_than: Option<String>,

        /// Show what would be removed without actually removing it.
        #[arg(long)]
        dry_run: bool,
    },

    /// Clone (if a git URL) or use (if a local path) a source repo, detect
    /// its build system, resolve the toolchain it needs, and build it in a
    /// sandboxed bucket — without touching the host.
    ///
    /// Usage:
    ///   buckets build /path/to/repo
    ///   buckets build https://github.com/owner/repo
    ///   buckets build . --test --run
    Build {
        /// Git URL or local path.
        path_or_url: String,

        /// Path to Bucketfile. If provided, builds a Bucketfile spec instead of a standard source directory.
        #[arg(short = 'f', long)]
        bucketfile: Option<String>,

        /// Name/tag for the built local bucket (required when building a Bucketfile).
        #[arg(short = 't', long)]
        tag: Option<String>,

        /// Also run the detected test command after a successful build.
        #[arg(long)]
        test: bool,

        /// Also run the detected run command after a successful build
        /// (and after tests, if --test was also given).
        #[arg(long)]
        run: bool,

        /// Build/test/run unsandboxed (plain subprocess, no bwrap containment).
        #[arg(long)]
        no_sandbox: bool,

        /// Route the cargo build through buildsched's admission-controlled
        /// pipeline (memory/PSI/disk gating). Needs buildsched's `bob`
        /// program on PATH; cargo projects with a single `[package]` only
        /// (others fall back to the normal path). Sched builds always run
        /// unsandboxed — the pipeline spawns its own cargo subprocess tree,
        /// which can't live inside the per-command bwrap wrap.
        #[arg(long)]
        sched: bool,
    },

    /// Ephemeral git worktrees — a task gets its own working copy at a
    /// fresh branch (cheap: shares the repo's object store, not a full
    /// clone), buildable via `buckets build <worktree path>` like any
    /// other local path. "Destroyed once you merge": `remove` uses `git
    /// branch -d`, which git itself refuses on an unmerged branch — pass
    /// --force to discard anyway.
    #[command(subcommand)]
    Worktree(WorktreeCommand),

    /// Run a GUI command against a fresh, isolated Xvfb X server — the
    /// sandboxed process gets its own X display, not the host's real one.
    ///
    /// Usage:
    ///   buckets gui -- glxgears --screenshot /tmp/out.png --timeout 5
    ///   buckets gui node@20 -- node gui-script.js
    Gui {
        /// Runtime spec(s) — may be empty (a GUI test often just needs a
        /// system binary already on PATH, no resolved toolchain).
        specs: Vec<String>,

        /// Command and arguments to run
        #[arg(last = true, required = true)]
        command: Vec<String>,

        /// Save a screenshot of the virtual display (root window) to this
        /// path after the command exits or is killed by --timeout.
        #[arg(long)]
        screenshot: Option<String>,

        /// Kill the command after this many seconds if it hasn't exited
        /// (GUI apps often have no natural exit).
        #[arg(long)]
        timeout: Option<u64>,

        /// Virtual display width.
        #[arg(long, default_value_t = 1024)]
        width: u32,

        /// Virtual display height.
        #[arg(long, default_value_t = 768)]
        height: u32,

        /// Run unsandboxed (plain subprocess, no bwrap containment).
        #[arg(long)]
        no_sandbox: bool,

        /// Start x11vnc on this port for remote viewing of the virtual display.
        #[arg(long)]
        vnc_port: Option<u16>,

        /// VNC password (default: no password).
        #[arg(long)]
        vnc_password: Option<String>,
    },

    /// Run a browser against a URL with a real, OS-enforced per-origin
    /// storage sandbox — reviving the intent behind exosphere-apps'
    /// site-capsulizer (storage/net/worker isolation), which was found
    /// unenforced scaffolding, using bwrap for actual enforcement instead.
    /// Defaults to a headless browser binary (e.g. `surfer`); pass --gui
    /// for a windowed one (e.g. `super-surfer`) inside a fresh Xvfb.
    ///
    /// Usage:
    ///   buckets site https://example.com
    ///   buckets site https://example.com --gui --screenshot /tmp/out.png
    Site {
        /// URL to open.
        url: String,

        /// Path to the browser binary. Defaults to `surfer` on PATH
        /// (headless), or `super-surfer` on PATH with --gui.
        #[arg(long)]
        browser_bin: Option<String>,

        /// Extra arguments passed through to the browser binary.
        #[arg(last = true)]
        extra_args: Vec<String>,

        /// Launch a windowed browser in a fresh Xvfb instead of headless.
        #[arg(long)]
        gui: bool,

        /// Ephemeral storage: a fresh directory removed on exit, instead
        /// of the default persistent per-host directory.
        #[arg(long)]
        incognito: bool,

        /// Virtual display width (--gui only).
        #[arg(long, default_value_t = 1024)]
        width: u32,

        /// Virtual display height (--gui only).
        #[arg(long, default_value_t = 768)]
        height: u32,

        /// Save a screenshot of the virtual display after exit (--gui only).
        #[arg(long)]
        screenshot: Option<String>,

        /// Kill the browser after this many seconds if it hasn't exited.
        #[arg(long)]
        timeout: Option<u64>,

        /// Disable network access inside the sandbox (on by default —
        /// fetching a page needs it).
        #[arg(long)]
        no_network: bool,

        /// Run unsandboxed (plain subprocess, no bwrap containment).
        #[arg(long)]
        no_sandbox: bool,
    },

    /// Manage persistent sessions with OverlayFS isolation.
    ///
    /// Sessions share a writable overlay filesystem across multiple
    /// `session exec` calls — files written by one command survive
    /// into the next. Backed by disk (default) or tmpfs (--tmpfs).
    #[command(subcommand)]
    Session(SessionCommand),

    /// Isolated virtual networks for buckets — create private networks,
    /// run buckets inside them, and forward ports to the host.
    ///
    /// Usage:
    ///   buckets net create dev-net
    ///   buckets net run dev-net node@20 -- node server.js
    ///   buckets net expose dev-net 8080:3000
    ///   buckets net ls
    ///   buckets net rm dev-net
    ///
    /// Multiple buckets in the same net share an isolated loopback — they
    /// can talk to each other at 127.0.0.1 without any host network access.
    #[command(subcommand)]
    Net(NetSubcommand),

    /// Orchestrate a fleet of bucket replicas — deploy, scale, and health-
    /// reconcile multiple bucket instances as a named herd.
    ///
    /// Usage:
    ///   buckets herd deploy worker --spec node@20 --replicas 5 --net herd-net -- node worker.js
    ///   buckets herd ls
    ///   buckets herd status worker
    ///   buckets herd scale worker --replicas 8
    ///   buckets herd stop worker
    ///
    /// Each replica gets HERD_NAME and HERD_REPLICA_INDEX env vars so
    /// application code can self-identify within the fleet.
    #[command(subcommand)]
    Herd(HerdSubcommand),
}

#[derive(Subcommand)]
enum HerdSubcommand {
    /// Deploy a named herd: spawn N bucket replicas with a shared configuration.
    Deploy {
        /// Name for this herd (e.g. workers, api-fleet).
        name: String,
        /// Bucket spec to run (e.g. node@20, python@3.11, local/my-app).
        #[arg(long)]
        spec: String,
        /// Number of replicas to run.
        #[arg(long, short = 'n', default_value_t = 1)]
        replicas: u32,
        /// Join a named buck-net virtual network (all replicas share it).
        #[arg(long)]
        net: Option<String>,
        /// Restart policy: on_failure (default), always, never.
        #[arg(long, default_value = "on_failure")]
        restart: String,
        /// Maximum restart attempts per replica before giving up.
        #[arg(long, default_value_t = 10)]
        max_restarts: u32,
        /// Health check interval in seconds.
        #[arg(long, default_value_t = 5)]
        check_interval: u64,
        /// Command to run inside each bucket.
        #[arg(last = true)]
        command: Vec<String>,
    },

    /// List all running herds.
    Ls,

    /// Show the status of each replica in a herd.
    Status {
        /// Name of the herd.
        name: String,
    },

    /// Scale a running herd to a new replica count.
    Scale {
        /// Name of the herd.
        name: String,
        /// Desired replica count.
        #[arg(long, short = 'n')]
        replicas: u32,
    },

    /// Stop all replicas in a herd and remove it.
    Stop {
        /// Name of the herd.
        name: String,
    },
}


/// Sandbox hardening options shared by `run`, `net run` and `shell`
/// (BUCKETS-17). See the README's "Real process isolation" section.
#[derive(clap::Args, Debug, Clone, Default)]
struct SandboxOpts {
    /// If bwrap is missing, accept proot instead of refusing (mount view
    /// only: no network/PID/IPC isolation, no seccomp).
    #[arg(long)]
    allow_weaker_sandbox: bool,

    /// Pass the host environment through (default: only the composed
    /// toolchain env + TERM/LANG/LC_*/TZ + HOME + PATH).
    #[arg(long)]
    inherit_env: bool,

    /// seccomp filter inside the sandbox: off, default (EPERM on anything
    /// outside the allowlist) or strict (no sockets; violations kill).
    #[arg(long, value_name = "MODE", default_value = "default", value_parser = parse_seccomp)]
    seccomp: sandbox::SeccompMode,

    /// cgroup memory.max for the whole sandbox, e.g. 512M, 2G.
    #[arg(long, value_name = "SIZE", value_parser = sandbox::parse_size)]
    memory: Option<u64>,

    /// cgroup pids.max (bwrap itself uses 2).
    #[arg(long, value_name = "N")]
    pids: Option<u64>,

    /// cgroup cpu.max as a percentage of one CPU, e.g. 50%, 200%.
    #[arg(long, value_name = "PERCENT", value_parser = sandbox::parse_cpu_percent)]
    cpu: Option<u32>,

    /// Wall-clock limit; the whole sandbox is killed when it expires
    /// (exit status 124). E.g. 30s, 2m, 500ms.
    #[arg(long, value_name = "DURATION", value_parser = sandbox::parse_duration)]
    timeout: Option<std::time::Duration>,

    /// Delegated cgroup v2 directory for --memory/--pids/--cpu
    /// (default: $BUCKETS_CGROUP_PARENT).
    #[arg(long, value_name = "DIR")]
    cgroup_parent: Option<PathBuf>,
}

fn parse_seccomp(s: &str) -> std::result::Result<sandbox::SeccompMode, String> {
    s.parse()
}

impl SandboxOpts {
    /// Apply these options to a base profile.
    fn apply(&self, mut p: sandbox::SandboxProfile) -> sandbox::SandboxProfile {
        if self.allow_weaker_sandbox {
            p.fallback = sandbox::Fallback::Proot;
        }
        if self.inherit_env {
            p.env_policy = sandbox::EnvPolicy::Inherit;
        }
        p.seccomp = self.seccomp;
        p.limits = sandbox::Limits {
            memory_bytes: self.memory,
            pids: self.pids,
            cpu_percent: self.cpu,
            cgroup_parent: self.cgroup_parent.clone(),
            timeout: self.timeout,
        };
        p
    }
}

/// How package installs (`npm:`, `pypi:`, `cargo:`) are isolated: like the
/// command they are for, so `--no-sandbox` and `--allow-weaker-sandbox` cover
/// both. Commands without those flags always sandbox.
fn install_isolation(command: &Command) -> config::InstallIsolation {
    use config::InstallIsolation::{AllowWeaker, None, Sandbox};
    let (no_sandbox, weaker) = match command {
        Command::Run { no_sandbox, sandbox, .. }
        | Command::Shell { no_sandbox, sandbox, .. }
        | Command::Net(NetSubcommand::Run { no_sandbox, sandbox, .. }) => (*no_sandbox, sandbox.allow_weaker_sandbox),
        Command::Build { no_sandbox, .. } | Command::Gui { no_sandbox, .. } => (*no_sandbox, false),
        _ => (false, false),
    };
    match (no_sandbox, weaker) {
        (true, _) => None,
        (false, true) => AllowWeaker,
        (false, false) => Sandbox,
    }
}

/// Wait for a sandbox, report a timeout, and exit with the child's status.
fn finish_sandboxed(sb: sandbox::Sandbox, what: &str) -> Result<()> {
    let outcome = sb.status().with_context(|| format!("Failed to execute {what}"))?;
    if outcome.timed_out {
        eprintln!("▶ timeout reached — sandbox killed");
        std::process::exit(124);
    }
    if !outcome.status.success() {
        use std::os::unix::process::ExitStatusExt;
        let code = outcome
            .status
            .code()
            .unwrap_or_else(|| 128 + outcome.status.signal().unwrap_or(1));
        std::process::exit(code);
    }
    Ok(())
}

#[derive(Subcommand)]
enum NetSubcommand {
    /// Create a named virtual network (persists until 'buckets net rm').
    Create {
        /// Name for the network (e.g. dev-net, api-net).
        name: String,
    },

    /// Remove a named virtual network and kill its keeper process.
    Rm {
        /// Name of the network to remove.
        name: String,
    },

    /// List all active virtual networks.
    Ls,

    /// Run a bucket inside a named virtual network.
    ///
    /// Equivalent to 'buckets run --net <name> <spec> -- <cmd>'.
    Run {
        /// Name of the buck-net to join.
        name: String,
        /// Runtime spec(s) (e.g. node@20 python@3.11).
        specs: Vec<String>,
        /// Command and arguments to run.
        #[arg(last = true)]
        command: Vec<String>,
        /// Run unsandboxed.
        #[arg(long)]
        no_sandbox: bool,
        #[command(flatten)]
        sandbox: SandboxOpts,
    },

    /// Forward a port from the host loopback into the virtual network.
    ///
    /// Usage: buckets net expose dev-net 8080:3000
    /// (forwards 127.0.0.1:8080 on the host → 127.0.0.1:3000 inside the net)
    Expose {
        /// Name of the buck-net to expose into.
        name: String,
        /// Port mapping: host_port:bucket_port (e.g. 8080:3000).
        mapping: String,
    },
}


#[derive(Subcommand)]
enum WorktreeCommand {
    /// Create a worktree at a fresh (or existing) branch. Prints the
    /// worktree's path on success (the argument to hand to `buckets
    /// build`/`run`/`shell` next).
    Create {
        /// Path to the git repo to branch off of.
        repo: String,
        /// Branch name for the new worktree.
        branch: String,
        /// Base branch/commit to branch from (default: repo's current HEAD).
        #[arg(long)]
        from: Option<String>,
        /// Create the worktree exactly here (BUCKETS-17). Default: inside the
        /// repo at `.jagent/worktrees/<branch>` when the repo has `.jagent/`,
        /// else `$BUCKETS_WORKTREE_DIR/<repo>-<branch>`, else a sibling.
        #[arg(long)]
        path: Option<PathBuf>,
    },

    /// Remove a worktree, and its branch if it's merged (git's own `git
    /// branch -d` refusal is the safety check — not reimplemented here).
    Remove {
        /// Path to the git repo the worktree belongs to.
        repo: String,
        /// Path to the worktree to remove.
        worktree_path: String,
        /// Branch name to also try deleting.
        branch: String,
        /// Discard even if unmerged/dirty (git worktree remove --force + git branch -D).
        #[arg(long)]
        force: bool,
    },

    /// List existing worktrees for a repo.
    List {
        /// Path to the git repo.
        repo: String,
    },
}

#[derive(Subcommand)]
enum SessionCommand {
    /// Start a new persistent session.
    ///
    /// Resolves toolchains, creates an OverlayFS mount, and optionally
    /// runs a command under bwrap with the overlay bound at /session/.
    ///
    /// Usage:
    ///   buckets session start node@20
    ///   buckets session start --tmpfs python@3.11
    ///   buckets session start node@20 python@3.11 -- node script.js
    Start {
        /// Runtime spec(s) — can specify multiple like "node@20" "python@3.11"
        specs: Vec<String>,

        /// Command and arguments to run inside the session (optional)
        #[arg(last = true)]
        command: Vec<String>,

        /// Use tmpfs for the overlay upper dir (faster, ephemeral, default 4G)
        #[arg(long)]
        tmpfs: bool,

        /// Size for tmpfs backing (e.g. "2G", "512M"). Default: "4G"
        #[arg(long)]
        size: Option<String>,
    },

    /// Execute a command in an existing session.
    ///
    /// The command runs under bwrap with the session's overlay mount
    /// bound at /session/. Files written by previous exec calls are
    /// visible.
    ///
    /// Usage:
    ///   buckets session exec <session-id> -- node another-script.js
    Exec {
        /// Session ID
        session_id: String,

        /// Command and arguments to run in the session
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },

    /// Stop and optionally destroy a session.
    ///
    /// Unmounts the overlay. Without --purge, the session state (upper
    /// dir) is preserved but unmounted.
    ///
    /// Usage:
    ///   buckets session stop <session-id>
    ///   buckets session stop --purge <session-id>
    Stop {
        /// Session ID to stop
        session_id: String,

        /// Also remove the session upper/work dirs
        #[arg(long)]
        purge: bool,
    },

    /// List active sessions.
    ///
    /// Shows session ID, specs, backing type, age, and PID.
    List {
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    if cli.flare {
        let mount = resolve_flare_cache_dir()?;
        eprintln!("buckets: --flare active, cache dir = {mount}");
        // SAFETY: single-threaded at this point (no other threads spawned
        // yet — Config::new() below is the first consumer of this env var).
        unsafe { std::env::set_var("BUCKETS_CACHE_DIR", &mount) };
    }

    let config = Config { install_isolation: install_isolation(&cli.command), ..Config::new() };
    let index = Index::builtin();

    match cli.command {
        Command::Run { specs, command, no_sandbox, net, sandbox } => {
            let nets_dir = config.cache_dir.join("nets");
            let net_ns = if let Some(ref name) = net {
                let session = net::NetSession::load(name, &nets_dir)?;
                Some(session.ns_path())
            } else {
                None
            };
            cmd_run(&specs, &command, no_sandbox, net_ns, &sandbox, &config, &index)
        }
        Command::Shell { specs, shell, no_sandbox, sandbox } => {
            cmd_shell(&specs, shell.as_deref(), no_sandbox, &sandbox, &config, &index)
        }
        Command::Env { specs, json } => cmd_env(&specs, json, &config, &index),
        Command::Eval { project, timeout, specs, command } => {
            let result = eval::run(
                Path::new(&project),
                &specs,
                &command,
                timeout,
                &config,
                &index,
            )?;
            println!("{}", serde_json::to_string(&result)?);
            if result.passed {
                Ok(())
            } else {
                anyhow::bail!("evaluation failed")
            }
        }
        Command::Info { specs } => cmd_info(&specs, &config, &index),
        Command::List => cmd_list(&config),
        Command::Clean { spec, all, older_than, dry_run } => {
            cmd_clean(&config, spec.as_deref(), all, older_than.as_deref(), dry_run)
        }
        Command::Build { path_or_url, bucketfile, tag, test, run, no_sandbox, sched } => {
            cmd_build(&path_or_url, bucketfile.as_deref(), tag.as_deref(), test, run, no_sandbox, sched, &config, &index)
        }
        Command::Worktree(cmd) => cmd_worktree(cmd, &config),
        Command::Gui { specs, command, screenshot, timeout, width, height, no_sandbox, vnc_port, vnc_password } => {
            cmd_gui(&specs, &command, screenshot.as_deref(), timeout, width, height, no_sandbox, vnc_port, vnc_password.as_deref(), &config, &index)
        }
        Command::Site { url, browser_bin, extra_args, gui, incognito, width, height, screenshot, timeout, no_network, no_sandbox } => {
            cmd_site(&url, browser_bin.as_deref(), &extra_args, gui, incognito, width, height, screenshot.as_deref(), timeout, no_network, no_sandbox, &config)
        }
        Command::Session(cmd) => cmd_session(cmd, &config, &index),
        Command::Net(cmd) => cmd_net(cmd, &config),
        Command::Herd(cmd) => cmd_herd(cmd, &config),
    }
}

fn cmd_run(
    specs: &[String],
    command: &[String],
    no_sandbox: bool,
    net_ns: Option<String>,
    opts: &SandboxOpts,
    config: &Config,
    index: &Index,
) -> Result<()> {
    if specs.is_empty() {
        anyhow::bail!("At least one spec is required (e.g. 'node@20')");
    }

    let resolved = resolve::resolve_multi(specs, config, index)
        .with_context(|| format!("Failed to resolve specs: {}", specs.join(", ")))?;

    let mut metadata: Option<crate::bucketfile::BucketMetadata> = None;
    let mut bucket_workspace_path = None;

    for inst in &resolved.installations {
        if inst.pkg.project.starts_with("local/") {
            let meta_path = inst.path.join("metadata.json");
            if meta_path.exists() {
                if let Ok(content) = std::fs::read_to_string(&meta_path) {
                    if let Ok(meta) = serde_json::from_str::<crate::bucketfile::BucketMetadata>(&content) {
                        bucket_workspace_path = Some(inst.path.join("workspace"));
                        metadata = Some(meta);
                        break;
                    }
                }
            }
        }
    }

    let (program_str, args_vec) = if !command.is_empty() {
        let (p, a) = command.split_first().context("No command specified")?;
        (p.clone(), a.to_vec())
    } else if let Some(ref meta) = metadata {
        // Use shell-quote-aware splitting so ENTRYPOINT with quoted
        // strings (e.g. `node -e "console.log(1)"`) preserves the
        // quotes as part of the actual arguments rather than passing
        // literal quote characters through to the runtime.
        let entrypoint_parts: Vec<String> = shlex::split(&meta.entrypoint)
            .ok_or_else(|| anyhow::anyhow!(
                "Failed to shell-split ENTRYPOINT in bucket metadata: '{}'",
                meta.entrypoint
            ))?;
        let (ep_program, ep_args) = entrypoint_parts.split_first()
            .context("Empty entrypoint in local bucket metadata")?;
        (ep_program.clone(), ep_args.to_vec())
    } else {
        anyhow::bail!("No command specified. Use 'buckets run <spec> -- <command>' or 'buckets shell <spec>'");
    };

    let program = &program_str;
    let args = &args_vec;

    let mut final_env = resolved.env.clone();
    if let Some(ref meta) = metadata {
        for (k, v) in &meta.env {
            final_env.insert(k.clone(), v.clone());
        }
    }

    let cwd = if let Some(ref meta) = metadata {
        let base_ws = bucket_workspace_path.clone().unwrap();
        if let Some(ref wd) = meta.workdir {
            base_ws.join(wd)
        } else {
            base_ws
        }
    } else {
        std::env::current_dir()?
    };
    let profile = opts.apply(sandbox::SandboxProfile {
        project_dir: Some(cwd.clone()),
        extra_ro_binds: resolved.installations.iter().map(|i| i.path.clone()).collect(),
        net_ns: net_ns.clone(),
        ..Default::default()
    });
    let mut sb = if no_sandbox {
        sandbox::unsandboxed(program, args, None, &final_env, &profile)?
    } else {
        sandbox::try_sandboxed_command(program, args, &cwd, &final_env, &profile)?
    };

    let cmd = sb.command_mut();
    cmd.stdin(std::process::Stdio::inherit());
    cmd.stdout(std::process::Stdio::inherit());
    cmd.stderr(std::process::Stdio::inherit());

    let bucket_name = specs.join("+");
    if let Some(ref ns) = net_ns {
        eprintln!("▶ running in {bucket_name} bucket [buck-net {ns}]");
    } else {
        eprintln!("▶ running in {bucket_name} bucket");
    }
    finish_sandboxed(sb, program)
}

/// Manage buck-net virtual networks.
fn cmd_net(cmd: NetSubcommand, config: &Config) -> Result<()> {
    let nets_dir = config.cache_dir.join("nets");

    match cmd {
        NetSubcommand::Create { name } => {
            net::NetSession::create(&name, &nets_dir)?;
            Ok(())
        }

        NetSubcommand::Rm { name } => {
            let session = net::NetSession::load(&name, &nets_dir)?;
            session.destroy()
        }

        NetSubcommand::Ls => {
            let sessions = net::NetSession::list_all(&nets_dir);
            if sessions.is_empty() {
                println!("No active buck-nets.");
                println!("  Create one with: buckets net create <name>");
            } else {
                println!("{:<20} {:<10} NAMESPACE", "NAME", "KEEPER PID");
                println!("{}", "─".repeat(60));
                for info in sessions {
                    println!(
                        "{:<20} {:<10} /proc/{}/ns/net",
                        info.name, info.keeper_pid, info.keeper_pid
                    );
                }
            }
            Ok(())
        }

        NetSubcommand::Run { name, specs, command, no_sandbox, sandbox } => {
            let session = net::NetSession::load(&name, &nets_dir)?;
            let net_ns = if no_sandbox { None } else { Some(session.ns_path()) };
            // Re-use cmd_run; we need a fake Index so pull it here
            let index = crate::index::Index::builtin();
            cmd_run(&specs, &command, no_sandbox, net_ns, &sandbox, config, &index)
        }

        NetSubcommand::Expose { name, mapping } => {
            let session = net::NetSession::load(&name, &nets_dir)?;
            let (host_port, bucket_port) = parse_port_mapping(&mapping)?;
            let mut child = session.expose_port(host_port, bucket_port)?;
            eprintln!("  (press Ctrl-C to stop forwarding)");
            child.wait().context("socat port-forward process failed")?;
            Ok(())
        }
    }
}

/// Parse a "host_port:bucket_port" port mapping string.
fn parse_port_mapping(s: &str) -> Result<(u16, u16)> {
    let parts: Vec<&str> = s.splitn(2, ':').collect();
    if parts.len() != 2 {
        anyhow::bail!("Invalid port mapping '{s}': expected host_port:bucket_port (e.g. 8080:3000)");
    }
    let host_port: u16 = parts[0]
        .parse()
        .with_context(|| format!("Invalid host port '{}'", parts[0]))?;
    let bucket_port: u16 = parts[1]
        .parse()
        .with_context(|| format!("Invalid bucket port '{}'", parts[1]))?;
    Ok((host_port, bucket_port))
}

fn cmd_shell(
    specs: &[String],
    shell: Option<&str>,
    no_sandbox: bool,
    opts: &SandboxOpts,
    config: &Config,
    index: &Index,
) -> Result<()> {
    if specs.is_empty() {

        anyhow::bail!("At least one spec is required (e.g. 'node@20')");
    }

    let resolved = resolve::resolve_multi(specs, config, index)?;

    let shell_program = shell
        .map(|s| s.to_string())
        .or_else(|| std::env::var("SHELL").ok())
        .unwrap_or_else(|| "/bin/sh".to_string());

    let bucket_name = specs.join("+");
    let bucket_prompt = format!("[{}] ", bucket_name);

    let mut env = resolved.env.clone();
    env.insert("BUCKET_PROMPT".to_string(), bucket_prompt.clone());
    if shell_program.contains("bash") || shell_program.contains("zsh") {
        env.insert("PS1".to_string(), format!("\\[\\e[1;34m\\]{bucket_prompt}\\[\\e[0m\\]\\w \\$ "));
    }
    let cwd = std::env::current_dir()?;
    let profile = opts.apply(sandbox::SandboxProfile {
        project_dir: Some(cwd.clone()),
        extra_ro_binds: resolved.installations.iter().map(|i| i.path.clone()).collect(),
        // Interactive job control needs the caller's terminal session.
        keep_terminal_session: true,
        ..Default::default()
    });
    let mut sb = if no_sandbox {
        sandbox::unsandboxed(&shell_program, &[], None, &env, &profile)?
    } else {
        sandbox::try_sandboxed_command(&shell_program, &[], &cwd, &env, &profile)?
    };

    let cmd = sb.command_mut();
    cmd.stdin(std::process::Stdio::inherit());
    cmd.stdout(std::process::Stdio::inherit());
    cmd.stderr(std::process::Stdio::inherit());

    eprintln!("▶ starting {bucket_name} bucket shell ({})", shell_program);
    finish_sandboxed(sb, &shell_program)
}

/// Print the composed environment.
fn cmd_env(specs: &[String], json: bool, config: &Config, index: &Index) -> Result<()> {
    if specs.is_empty() {
        anyhow::bail!("At least one spec is required (e.g. 'node@20')");
    }

    let resolved = resolve::resolve_multi(specs, config, index)?;

    if json {
        let output = env::format_json(&resolved)?;
        println!("{output}");
    } else {
        let output = env::format_shell_exports(&resolved);
        print!("{output}");
    }

    Ok(())
}

/// Show resolution info.
fn cmd_info(specs: &[String], config: &Config, index: &Index) -> Result<()> {
    if specs.is_empty() {
        anyhow::bail!("At least one spec is required (e.g. 'node@20')");
    }

    for spec in specs {
        if specs.len() > 1 {
            println!("═══ {spec} ═══");
        }
        resolve::info(spec, config, index)?;
        println!();
    }

    Ok(())
}

/// List cached installations.
fn cmd_list(config: &Config) -> Result<()> {
    let cache_dir = &config.cache_dir;
    if !cache_dir.exists() {
        println!("No cached installations (cache dir: {})", cache_dir.display());
        return Ok(());
    }

    let mut any = false;
    for entry in std::fs::read_dir(cache_dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let project = entry.file_name();
        let project_str = project.to_string_lossy();

        if project_str.starts_with('.') {
            continue;
        }

        let versions = cellar::list_installed(config, &project_str);
        if versions.is_empty() {
            continue;
        }

        any = true;
        let ver_strs: Vec<String> = versions.iter().map(types::dist_version_string).collect();
        println!("  {}  [{}]", project_str, ver_strs.join(", "));

        // Show symlink aliases
        for alias in &["v*", &format!("v{}", versions[0].major)] {
            if let Some(resolved) = cellar::resolve_symlink(config, &project_str, alias) {
                let resolved_str = types::dist_version_string(&resolved);
                if resolved != versions[0] {
                    println!("    {alias} → v{resolved_str}");
                } else {
                    println!("    {alias} → v{resolved_str} (latest)");
                }
            }
        }
    }

    if !any {
        println!("No cached installations.");
        println!("  Cache dir: {}", cache_dir.display());
    }

    Ok(())
}

/// Remove cached installations to reclaim disk space (see `Command::Clean`
/// doc comment for the usage shapes).
fn cmd_clean(config: &Config, spec: Option<&str>, all: bool, older_than: Option<&str>, dry_run: bool) -> Result<()> {
    if spec.is_some() && all {
        anyhow::bail!("--all and a spec are mutually exclusive — pass one or the other");
    }
    if spec.is_none() && !all {
        anyhow::bail!(
            "refusing to clean with no target — pass a spec (e.g. `buckets clean node@18`) \
             or --all to clean the whole cache. A bare `buckets clean` isn't the default \
             because $BUCKETS_CACHE_DIR is often shared across concurrent agents."
        );
    }

    let max_age = older_than.map(parse_duration).transpose()?;

    let cache_dir = &config.cache_dir;
    if !cache_dir.exists() {
        println!("No cached installations (cache dir: {}).", cache_dir.display());
        return Ok(());
    }

    let (target_project, target_version) = match spec {
        Some(s) => {
            let mut parts = s.splitn(2, '@');
            let project = parts.next().unwrap_or(s).to_string();
            let version = parts.next().map(|v| v.to_string());
            (Some(project), version)
        }
        None => (None, None),
    };
    if let Some(want) = &target_project {
        if !config.project_dir(want).exists() {
            anyhow::bail!("no cached installations found for project '{want}'");
        }
    }

    // (project, version string, path, size in bytes)
    let mut candidates: Vec<(String, String, std::path::PathBuf, u64)> = Vec::new();

    for entry in std::fs::read_dir(cache_dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let project = entry.file_name().to_string_lossy().to_string();
        if project.starts_with('.') {
            continue;
        }
        if let Some(want) = &target_project {
            if &project != want {
                continue;
            }
        }

        for version in cellar::list_installed(config, &project) {
            let ver_str = types::dist_version_string(&version);
            if let Some(want_ver) = &target_version {
                if want_ver != &ver_str {
                    continue;
                }
            }

            let path = config.version_dir(&project, &ver_str);
            if let Some(max_age) = max_age {
                let mtime = std::fs::metadata(&path)?.modified()?;
                let age = std::time::SystemTime::now().duration_since(mtime).unwrap_or_default();
                if age < max_age {
                    continue;
                }
            }

            let size = dir_size(&path).unwrap_or(0);
            candidates.push((project.clone(), ver_str, path, size));
        }
    }

    if candidates.is_empty() {
        println!("Nothing to clean{}.", older_than.map(|d| format!(" older than {d}")).unwrap_or_default());
        return Ok(());
    }

    let total: u64 = candidates.iter().map(|(_, _, _, s)| *s).sum();
    let verb = if dry_run { "Would remove" } else { "Removing" };
    for (project, ver, path, size) in &candidates {
        println!("  {verb} {project}@{ver}  ({})  {}", human_size(*size), path.display());
    }
    println!("{verb} {} total across {} version(s).", human_size(total), candidates.len());

    if dry_run {
        return Ok(());
    }

    let mut touched_projects: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (project, _, path, _) in &candidates {
        std::fs::remove_dir_all(path).with_context(|| format!("failed to remove {}", path.display()))?;
        touched_projects.insert(project.clone());
    }

    // Repair or remove the project dir's v*/v<major>/v<major.minor> symlinks
    // now that some version dirs are gone — otherwise they dangle.
    for project in touched_projects {
        let remaining = cellar::list_installed(config, &project);
        if let Some(newest) = remaining.first() {
            cellar::update_version_symlinks(config, &project, newest)?;
            // update_version_symlinks only refreshes v*/v<major>/v<major.minor>
            // aliases for majors that still HAVE a version — it doesn't sweep
            // aliases for a major/minor line that was removed entirely (e.g.
            // deleting the only v20.x leaves `v20`/`v20.20` pointing at
            // nothing). Sweep those explicitly.
            remove_dangling_symlinks(&config.project_dir(&project))?;
        } else {
            let _ = std::fs::remove_dir_all(config.project_dir(&project));
        }
    }

    Ok(())
}

/// Remove any symlinks directly under `dir` whose target no longer exists.
fn remove_dangling_symlinks(dir: &Path) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_symlink() && !path.exists() {
            let _ = std::fs::remove_file(&path);
        }
    }
    Ok(())
}

/// Recursively sum file sizes under `path` (skips symlinks — they don't own
/// the bytes they point at).
fn dir_size(path: &Path) -> Result<u64> {
    if path.is_symlink() {
        return Ok(0);
    }
    if path.is_file() {
        return Ok(path.metadata()?.len());
    }
    let mut total = 0u64;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let p = entry.path();
        if p.is_symlink() {
            continue;
        } else if p.is_dir() {
            total += dir_size(&p)?;
        } else {
            total += entry.metadata()?.len();
        }
    }
    Ok(total)
}

/// Human-readable byte size (B/K/M/G/T), matching common `du -h` shape.
fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes}B")
    } else {
        format!("{size:.1}{}", UNITS[unit])
    }
}

/// Parse a simple duration string like "30d" (days), "12h" (hours), or "2w"
/// (weeks) into a [`std::time::Duration`].
fn parse_duration(s: &str) -> Result<std::time::Duration> {
    let s = s.trim();
    if s.is_empty() {
        anyhow::bail!("empty --older-than value — expected e.g. '30d', '12h', '2w'");
    }
    let (num_str, unit) = s.split_at(s.len() - 1);
    let num: u64 = num_str
        .parse()
        .with_context(|| format!("invalid --older-than value '{s}' — expected e.g. '30d', '12h', '2w'"))?;
    let secs = match unit {
        "h" => num * 3600,
        "d" => num * 86400,
        "w" => num * 86400 * 7,
        _ => anyhow::bail!("invalid --older-than unit '{unit}' in '{s}' — use h (hours), d (days), or w (weeks)"),
    };
    Ok(std::time::Duration::from_secs(secs))
}

/// Clone/use a source repo, detect its build system, resolve the toolchain
/// it needs, and run build (+ optionally test, run) sandboxed against it.
#[allow(clippy::too_many_arguments)]
fn cmd_build(
    path_or_url: &str,
    bucketfile: Option<&str>,
    tag: Option<&str>,
    test: bool,
    run: bool,
    no_sandbox: bool,
    sched: bool,
    config: &Config,
    index: &Index,
) -> Result<()> {
    // Fail fast, before any clone/resolve work: without `bob` there is no
    // pipeline to route to, and silently ignoring the flag would lie.
    let bob = if sched { Some(find_bob(std::env::var_os("PATH"))?) } else { None };

    let (source_dir, is_temp) = project::resolve_source(path_or_url)?;

    // Check if we should build a Bucketfile
    let bucketfile_path = if let Some(bf) = bucketfile {
        Some(std::path::PathBuf::from(bf))
    } else {
        let default_bf = source_dir.join("Bucketfile");
        if default_bf.exists() {
            Some(default_bf)
        } else {
            None
        }
    };

    if let Some(bf_path) = bucketfile_path {
        let tag_name = tag.ok_or_else(|| {
            anyhow::anyhow!("Please specify a name/tag for the built bucket using --tag or -t (e.g. -t my-bucket)")
        })?;

        crate::bucketfile::build_bucketfile(config, &bf_path, tag_name)?;
        return Ok(());
    }

    let mut plan = project::detect(&source_dir)
        .with_context(|| format!("Failed to detect a build system in {}", source_dir.display()))?;
    plan.is_temp = is_temp;

    eprintln!(
        "▶ detected {} project — toolchain: {}",
        source_dir.display(),
        plan.toolchain_specs.join(", ")
    );

    let resolved = resolve::resolve_multi(&plan.toolchain_specs, config, index)
        .with_context(|| format!("Failed to resolve toolchain: {}", plan.toolchain_specs.join(", ")))?;

    let outcome = (|| -> Result<()> {
        let sched_handled = match &bob {
            Some(bob) => sched_build(bob, &plan, no_sandbox, &resolved)?,
            None => false,
        };

        if !sched_handled {
            run_project_step("build", &plan.build_cmd, &plan.source_dir, no_sandbox, &resolved)?;
        }

        if test {
            match &plan.test_cmd {
                Some(cmd) => run_project_step("test", cmd, &plan.source_dir, no_sandbox, &resolved)?,
                None => eprintln!("⚠ --test requested but no test command was detected for this project"),
            }
        }

        if run {
            match &plan.run_cmd {
                Some(cmd) => run_project_step("run", cmd, &plan.source_dir, no_sandbox, &resolved)?,
                None => eprintln!("⚠ --run requested but no run command was detected for this project"),
            }
        }

        Ok(())
    })();

    if plan.is_temp {
        match &outcome {
            Ok(()) => {
                let _ = std::fs::remove_dir_all(&plan.source_dir);
            }
            Err(_) => {
                eprintln!("⚠ build failed — leaving the clone at {} for inspection", plan.source_dir.display());
            }
        }
    }

    outcome
}

/// Run one step (build/test/run) of a `ProjectPlan`, sandboxed unless
/// `no_sandbox`. Network is allowed — build commands need their package
/// registries (crates.io, npm, ...), unlike plain `run`/`shell`.
fn run_project_step(
    label: &str,
    command: &[String],
    project_dir: &Path,
    no_sandbox: bool,
    resolved: &types::ResolvedEnvironment,
) -> Result<()> {
    let (program, args) = command.split_first().context("empty command")?;

    let mut cmd = if no_sandbox {
        let mut c = std::process::Command::new(program);
        c.args(args).current_dir(project_dir);
        for (key, value) in &resolved.env {
            c.env(key, value);
        }
        c
    } else {
        let profile = sandbox::SandboxProfile {
            project_dir: Some(project_dir.to_path_buf()),
            extra_ro_binds: resolved.installations.iter().map(|i| i.path.clone()).collect(),
            allow_network: true,
            ..Default::default()
        };
        sandbox::try_sandboxed_command(program, args, project_dir, &resolved.env, &profile)?.into_command()
    };

    cmd.stdin(std::process::Stdio::inherit());
    cmd.stdout(std::process::Stdio::inherit());
    cmd.stderr(std::process::Stdio::inherit());

    eprintln!("▶ {label}: {}", command.join(" "));
    let status = cmd.status().with_context(|| format!("Failed to execute {program}"))?;
    if !status.success() {
        anyhow::bail!("{label} failed (exit {})", status.code().unwrap_or(1));
    }
    Ok(())
}

/// Locate buildsched's `bob` program. buckets runs it instead of linking the
/// buildsched library: a path dependency on a sibling repo, even an optional
/// one, stops buckets itself from being built, installed or published from a
/// clean clone.
fn find_bob(path: Option<std::ffi::OsString>) -> Result<std::path::PathBuf> {
    path.iter()
        .flat_map(std::env::split_paths)
        .map(|dir| dir.join("bob"))
        .find(|p| p.is_file())
        .context(
            "--sched needs buildsched's `bob` program on PATH. Install it from a buildsched \
             checkout (`cargo install --path <buildsched>`), or build without --sched",
        )
}

/// Route the build step through buildsched's admission-controlled pipeline
/// (BUCKETS-16 / buildsched's BSC-5) by running its `bob` program. Returns
/// `Ok(true)` when the pipeline handled the build, `Ok(false)` to fall back to
/// the normal `run_project_step` path (non-cargo project, or a virtual
/// workspace with no single `[package]` to target).
///
/// Sched builds are always unsandboxed: the pipeline spawns its own `cargo`
/// subprocess tree (metadata + `cargo build -p`), which can't run inside the
/// existing per-command bwrap wrap. The bucket toolchain still applies: `bob`
/// gets the same composed env the normal unsandboxed path sets on its child
/// and hands it on to every cargo it starts (its own
/// CARGO_TARGET_DIR/CARGO_BUILD_JOBS win on a key conflict).
///
/// Target dir stays cargo's default (`<source_dir>/target`) on purpose —
/// tiered/zram target-dir wiring is bob's own business, not buckets'. The
/// other knobs come from bob's own configuration (`BOB_*`, `Bob.toml`).
fn sched_build(
    bob: &Path,
    plan: &project::ProjectPlan,
    no_sandbox: bool,
    resolved: &types::ResolvedEnvironment,
) -> Result<bool> {
    let manifest_path = plan.source_dir.join("Cargo.toml");
    if !manifest_path.exists() {
        eprintln!("⚠ --sched only supports cargo projects — falling back to the normal build path");
        return Ok(false);
    }
    let manifest = std::fs::read_to_string(&manifest_path)
        .with_context(|| format!("Failed to read {}", manifest_path.display()))?;
    let package = match cargo_package_name(&manifest) {
        Some(name) => name,
        None => {
            eprintln!("⚠ virtual workspace — --sched needs a single target package, falling back to cargo build");
            return Ok(false);
        }
    };

    if !no_sandbox {
        eprintln!("▶ --sched builds run unsandboxed (the pipeline spawns its own cargo subprocess tree, outside bwrap)");
    }

    eprintln!("▶ build (sched): {} for package '{package}'", bob.display());
    let status = std::process::Command::new(bob)
        .arg("--manifest-path")
        .arg(&manifest_path)
        .arg("--package")
        .arg(&package)
        .arg("--target-dir")
        .arg(plan.source_dir.join("target"))
        .envs(&resolved.env)
        .status()
        .with_context(|| format!("Failed to run {}", bob.display()))?;
    if !status.success() {
        anyhow::bail!("buildsched pipeline failed for package '{package}' ({status})");
    }
    Ok(true)
}

/// Extract `[package] name` from a Cargo.toml's contents. `None` for a
/// virtual workspace manifest (no `[package]` table) or unparseable input.
fn cargo_package_name(manifest: &str) -> Option<String> {
    let doc: toml::Value = toml::from_str(manifest).ok()?;
    Some(doc.get("package")?.get("name")?.as_str()?.to_string())
}

/// Run a GUI command against a fresh Xvfb X server, sandboxed via `bwrap`
/// unless `no_sandbox` is set. See `gui.rs` for the Xvfb session lifecycle
/// and why the sandboxing core (`sandbox.rs`) needed zero changes for this.
#[allow(clippy::too_many_arguments)]
fn cmd_gui(
    specs: &[String],
    command: &[String],
    screenshot: Option<&str>,
    timeout: Option<u64>,
    width: u32,
    height: u32,
    no_sandbox: bool,
    vnc_port: Option<u16>,
    vnc_password: Option<&str>,
    config: &Config,
    index: &Index,
) -> Result<()> {
    let session = gui::XvfbSession::start(width, height, 24)?;
    eprintln!("▶ gui bucket on {} ({width}x{height})", session.display);

    let (resolved_env, resolved_installations) = if specs.is_empty() {
        (std::collections::HashMap::new(), Vec::new())
    } else {
        let resolved = resolve::resolve_multi(specs, config, index)
            .with_context(|| format!("Failed to resolve specs: {}", specs.join(", ")))?;
        (resolved.env, resolved.installations)
    };

    let (program, args) = command.split_first().context("No command specified")?;

    let mut cmd = if no_sandbox {
        let mut c = std::process::Command::new(program);
        c.args(args);
        for (key, value) in &resolved_env {
            c.env(key, value);
        }
        c.env("DISPLAY", &session.display);
        c.env("XAUTHORITY", &session.xauthority);
        c
    } else {
        let cwd = std::env::current_dir()?;
        let mut env = resolved_env.clone();
        env.insert("DISPLAY".to_string(), session.display.clone());
        env.insert("XAUTHORITY".to_string(), session.xauthority.display().to_string());

        let mut extra_ro_binds: Vec<std::path::PathBuf> =
            resolved_installations.iter().map(|i| i.path.clone()).collect();
        extra_ro_binds.push(session.socket_path());
        extra_ro_binds.push(session.xauthority.clone());

        let profile = sandbox::SandboxProfile {
            project_dir: Some(cwd.clone()),
            extra_ro_binds,
            // X11 MIT-SHM against the outside Xvfb needs the host IPC ns;
            // GUI toolkits make syscalls the runtime-oriented seccomp
            // profile doesn't cover.
            share_ipc: true,
            seccomp: sandbox::SeccompMode::Off,
            ..Default::default()
        };
        sandbox::try_sandboxed_command(program, args, &cwd, &env, &profile)?.into_command()
    };

    cmd.stdin(std::process::Stdio::inherit());
    cmd.stdout(std::process::Stdio::inherit());
    cmd.stderr(std::process::Stdio::inherit());

    eprintln!("▶ running: {}", command.join(" "));
    let mut child = cmd.spawn().with_context(|| format!("Failed to execute {program}"))?;

    // Start VNC server if requested
    if let Some(port) = vnc_port {
        let _ = session.start_vnc(port, vnc_password);
    }

    let status = match timeout {
        None => child.wait()?,
        Some(secs) => {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
            loop {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
                if std::time::Instant::now() >= deadline {
                    eprintln!("▶ timeout reached — killing");
                    let _ = child.kill();
                    break child.wait()?;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    };

    if let Some(path) = screenshot {
        eprintln!("▶ screenshot -> {path}");
        session.screenshot(Path::new(path))?;
    }

    if !status.success() && timeout.is_none() {
        std::process::exit(status.code().unwrap_or(1));
    }

    Ok(())
}

/// Run a browser against a URL with a real, OS-enforced per-origin storage
/// sandbox (see `site.rs`), sandboxed via `bwrap` unless `no_sandbox`.
#[allow(clippy::too_many_arguments)]
fn cmd_site(
    url: &str,
    browser_bin: Option<&str>,
    extra_args: &[String],
    gui: bool,
    incognito: bool,
    width: u32,
    height: u32,
    screenshot: Option<&str>,
    timeout: Option<u64>,
    no_network: bool,
    no_sandbox: bool,
    config: &Config,
) -> Result<()> {
    let target = site::SiteTarget::resolve(url, config, incognito)?;

    let default_bin_name = if gui { "super-surfer" } else { "surfer" };
    let browser_path = match browser_bin {
        Some(p) => std::path::PathBuf::from(p),
        None => which(default_bin_name).with_context(|| {
            format!(
                "'{default_bin_name}' not found on PATH. Build it first: {}",
                if gui {
                    "cargo build --release -p super-surfer --features bliss (in surfer-browser)"
                } else {
                    "cargo build --release -p surfer --features cli (in surfer-browser)"
                }
            )
        })?,
    };
    let browser_dir = browser_path
        .parent()
        .map(|p| p.to_path_buf())
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::PathBuf::from("."));

    let session = if gui { Some(gui::XvfbSession::start(width, height, 24)?) } else { None };
    if let Some(s) = &session {
        eprintln!("▶ site bucket for {} on {} ({width}x{height})", target.host, s.display);
    } else {
        eprintln!("▶ site bucket for {}", target.host);
    }

    let mut args = vec![url.to_string()];
    args.extend(extra_args.iter().cloned());

    let mut cmd = if no_sandbox {
        let mut c = std::process::Command::new(&browser_path);
        c.args(&args);
        if let Some(s) = &session {
            c.env("DISPLAY", &s.display);
            c.env("XAUTHORITY", &s.xauthority);
        }
        c
    } else {
        let mut env = std::collections::HashMap::new();
        let mut extra_ro_binds = vec![browser_dir];
        if let Some(s) = &session {
            env.insert("DISPLAY".to_string(), s.display.clone());
            env.insert("XAUTHORITY".to_string(), s.xauthority.display().to_string());
            extra_ro_binds.push(s.socket_path());
            extra_ro_binds.push(s.xauthority.clone());
        }
        let profile = sandbox::SandboxProfile {
            project_dir: Some(target.storage_dir.clone()),
            extra_ro_binds,
            allow_network: !no_network,
            // Browsers run their own sandbox (user namespaces + their own
            // seccomp) and need X11 MIT-SHM.
            share_ipc: true,
            allow_nested_userns: true,
            seccomp: sandbox::SeccompMode::Off,
            ..Default::default()
        };
        let args_rest = &args[..];
        sandbox::try_sandboxed_command(browser_path.to_string_lossy().as_ref(), args_rest, &target.storage_dir, &env, &profile)?
            .into_command()
    };

    cmd.stdin(std::process::Stdio::inherit());
    cmd.stdout(std::process::Stdio::inherit());
    cmd.stderr(std::process::Stdio::inherit());

    eprintln!("▶ running: {} {}", browser_path.display(), args.join(" "));
    let mut child = cmd.spawn().with_context(|| format!("Failed to execute {}", browser_path.display()))?;

    let status = match timeout {
        None => child.wait()?,
        Some(secs) => {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
            loop {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
                if std::time::Instant::now() >= deadline {
                    eprintln!("▶ timeout reached — killing");
                    let _ = child.kill();
                    break child.wait()?;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    };

    if let Some(path) = screenshot {
        match &session {
            Some(s) => {
                eprintln!("▶ screenshot -> {path}");
                s.screenshot(Path::new(path))?;
            }
            None => eprintln!("⚠ --screenshot requires --gui — skipped"),
        }
    }

    if !status.success() && timeout.is_none() {
        std::process::exit(status.code().unwrap_or(1));
    }

    Ok(())
}

fn which(bin: &str) -> Option<std::path::PathBuf> {
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths).map(|dir| dir.join(bin)).find(|p| p.is_file())
    })
}

/// Manage persistent sessions: start, exec, stop, list.
fn cmd_session(cmd: SessionCommand, config: &Config, index: &Index) -> Result<()> {
    match cmd {
        SessionCommand::Start { specs, command, tmpfs, size } => {
            if specs.is_empty() {
                anyhow::bail!("At least one spec is required (e.g. 'node@20')");
            }
            let session_id = session::session_start(
                &specs, &command, tmpfs, size.as_deref(), config, index
            )?;
            println!("{session_id}");
            Ok(())
        }
        SessionCommand::Exec { session_id, command } => {
            let output = session::session_exec(&session_id, &command, config)?;
            print!("{output}");
            Ok(())
        }
        SessionCommand::Stop { session_id, purge } => {
            let msg = session::session_stop(&session_id, purge, config)?;
            eprintln!("{msg}");
            Ok(())
        }
        SessionCommand::List { json } => {
            let sessions = session::list_sessions(config)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&sessions)?);
            } else {
                if sessions.is_empty() {
                    println!("No active sessions.");
                    return Ok(());
                }
                for s in &sessions {
                    let backing = if s.upper_is_zram {
                        "zram"
                    } else if s.upper_is_tmpfs {
                        "tmpfs"
                    } else {
                        "disk"
                    };
                    let mounted = std::path::Path::new(&s.mount_point).exists();
                    let pid_str = s.pid.map(|p| p.to_string()).unwrap_or_else(|| "-".to_string());
                    println!("  {}  specs={}  backing={backing}  mounted={mounted}  pid={pid_str}",
                        s.session_id, s.specs.join("+"));
                }
            }
            Ok(())
        }
    }
}

fn cmd_worktree(cmd: WorktreeCommand, config: &Config) -> Result<()> {
    match cmd {
        WorktreeCommand::Create { repo, branch, from, path } => {
            let path = worktree::create_at(
                Path::new(&repo),
                &branch,
                from.as_deref(),
                config.worktree_dir.as_deref(),
                path.as_deref(),
            )?;
            println!("{}", path.display());
            Ok(())
        }
        WorktreeCommand::Remove { repo, worktree_path, branch, force } => {
            worktree::remove(Path::new(&repo), Path::new(&worktree_path), &branch, force)
        }
        WorktreeCommand::List { repo } => {
            print!("{}", worktree::list(Path::new(&repo))?);
            Ok(())
        }
    }
}

/// Manage bucket herds: deploy, scale, and health-reconcile replica fleets.
fn cmd_herd(cmd: HerdSubcommand, config: &Config) -> Result<()> {
    let herds_dir = config.cache_dir.join("herds");

    match cmd {
        HerdSubcommand::Deploy {
            name,
            spec,
            replicas,
            net,
            restart,
            max_restarts,
            check_interval,
            command,
        } => {
            let restart_policy = match restart.as_str() {
                "always" => herd::RestartPolicy::Always,
                "never"  => herd::RestartPolicy::Never,
                _        => herd::RestartPolicy::OnFailure,
            };

            let herd_spec = herd::HerdSpec {
                name: name.clone(),
                bucket: spec,
                command,
                env: std::collections::HashMap::new(),
                replicas,
                net: net.clone(),
                check_interval_secs: check_interval,
                restart: restart_policy,
                max_restarts,
            };

            // Verify buck-net exists before spawning
            if let Some(ref net_name) = net {
                let nets_dir = config.cache_dir.join("nets");
                net::NetSession::load(net_name, &nets_dir)
                    .with_context(|| format!(
                        "Buck-net '{net_name}' not found — create it first with: buckets net create {net_name}"
                    ))?;
            }

            let ctrl = herd::HerdController::create(herd_spec, &herds_dir)?;
            let ctrl = std::sync::Arc::new(ctrl);

            // Run the reconciler + IPC control server in background threads;
            // block main on Ctrl-C or an IPC Stop request.
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stop2 = stop.clone();
            let ctrl2 = ctrl.clone();

            let reconciler = std::thread::spawn(move || {
                ctrl2.run_reconciler(stop2);
            });

            let stop_ipc = stop.clone();
            let ctrl_ipc = ctrl.clone();
            let ipc = std::thread::spawn(move || {
                herd::serve_control(ctrl_ipc, stop_ipc);
            });

            // Wait for a real SIGINT/SIGTERM (not stdin EOF — see HERD_STOP_SIGNAL's doc)
            // or for `buckets herd stop` via the control socket.
            unsafe {
                if libc::signal(libc::SIGINT, herd_signal_handler as *const () as usize) == libc::SIG_ERR {
                    eprintln!("  warning: could not install SIGINT handler for herd deploy");
                }
                if libc::signal(libc::SIGTERM, herd_signal_handler as *const () as usize) == libc::SIG_ERR {
                    eprintln!("  warning: could not install SIGTERM handler for herd deploy");
                }
            }
            eprintln!("  Herd running. Press Ctrl-C to stop (or: buckets herd stop {name}).");
            while !HERD_STOP_SIGNAL.load(std::sync::atomic::Ordering::SeqCst)
                && !stop.load(std::sync::atomic::Ordering::SeqCst)
            {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            stop.store(true, std::sync::atomic::Ordering::SeqCst);

            eprintln!("▶ shutting down herd '{name}'...");
            let _ = reconciler.join();
            let _ = ipc.join();

            // Log live instance status before cleanup
            for inst in ctrl.snapshot() {
                eprintln!(
                    "  instance {}: pid={:?} status={:?} restarts={}",
                    inst.index, inst.pid, inst.status, inst.restart_count
                );
            }

            // Stop all replicas and clean up (drains Children, kills PIDs, removes state dir).
            // Both background threads have been joined so only this Arc handle remains.
            let ctrl = std::sync::Arc::try_unwrap(ctrl)
                .expect("background threads should have released their Arc clones");
            ctrl.stop()?;
            Ok(())
        }

        HerdSubcommand::Ls => {
            let herds = herd::list_all(&herds_dir);
            if herds.is_empty() {
                println!("No active herds.");
                println!("  Create one with: buckets herd deploy <name> --spec <spec> --replicas N -- <cmd>");
            } else {
                println!(
                    "{:<20} {:<20} {:<8} {:<14} NET",
                    "NAME", "SPEC", "REPLICAS", "RUNNING/FAIL"
                );
                println!("{}", "─".repeat(80));
                for s in herds {
                    let running = s
                        .instances
                        .iter()
                        .filter(|i| i.status == herd::InstanceStatus::Running)
                        .count();
                    let failed = s
                        .instances
                        .iter()
                        .filter(|i| i.status == herd::InstanceStatus::Failed)
                        .count();
                    let health = format!("{}/{}", running, failed);
                    println!(
                        "{:<20} {:<20} {:<8} {:<14} {}",
                        s.name, s.bucket, s.replicas, health,
                        s.net.as_deref().unwrap_or("—")
                    );
                }
            }
            Ok(())
        }

        HerdSubcommand::Status { name } => {
            // Prefer live IPC snapshot when the deploy process is up; fall back
            // to persisted state.json (stale but still useful after a crash).
            if herd::control_sock_path(&herds_dir, &name).exists() {
                let resp = herd::send_control(&herds_dir, &name, herd::HerdRequest::Status)?;
                let instances = resp.instances.unwrap_or_default();
                let replicas = resp.replicas.unwrap_or(0);
                let running = instances
                    .iter()
                    .filter(|i| i.status == herd::InstanceStatus::Running)
                    .count();
                println!("Herd:    {}", resp.name.as_deref().unwrap_or(&name));
                println!("Spec:     {}", resp.bucket.as_deref().unwrap_or("—"));
                println!("Replicas: {running}/{replicas}");
                if let Some(ref net) = resp.net {
                    println!("Network:  {net}");
                }
                println!();
                println!("{:<6} {:<10} {:<12} RESTARTS", "IDX", "PID", "STATUS");
                println!("{}", "─".repeat(45));
                for inst in &instances {
                    println!(
                        "{:<6} {:<10} {:<12} {}",
                        inst.index,
                        inst.pid.map(|p| p.to_string()).unwrap_or_else(|| "—".into()),
                        format!("{:?}", inst.status).to_lowercase(),
                        inst.restart_count,
                    );
                }
                return Ok(());
            }

            let state_path = herds_dir.join(&name).join("state.json");
            if !state_path.exists() {
                anyhow::bail!("Herd '{name}' not found — is it running?");
            }
            let state: herd::HerdState =
                serde_json::from_str(&std::fs::read_to_string(&state_path)?)?;
            let running = state.instances.iter()
                .filter(|i| i.status == herd::InstanceStatus::Running)
                .count();
            println!("Herd:    {}", state.spec.name);
            println!("Spec:     {}", state.spec.bucket);
            println!("Replicas: {}/{}", running, state.spec.replicas);
            if let Some(ref net) = state.spec.net {
                println!("Network:  {net}");
            }
            println!();
            println!("{:<6} {:<10} {:<12} RESTARTS", "IDX", "PID", "STATUS");
            println!("{}", "─".repeat(45));
            for inst in &state.instances {
                println!(
                    "{:<6} {:<10} {:<12} {}",
                    inst.index,
                    inst.pid.map(|p| p.to_string()).unwrap_or_else(|| "—".into()),
                    format!("{:?}", inst.status).to_lowercase(),
                    inst.restart_count,
                );
            }
            Ok(())
        }

        HerdSubcommand::Scale { name, replicas } => {
            let state_path = herds_dir.join(&name).join("state.json");
            if !state_path.exists() {
                anyhow::bail!("Herd '{name}' not found");
            }
            let resp = herd::send_control(
                &herds_dir,
                &name,
                herd::HerdRequest::Scale { replicas },
            )?;
            let running = resp
                .instances
                .as_ref()
                .map(|is| {
                    is.iter()
                        .filter(|i| i.status == herd::InstanceStatus::Running)
                        .count()
                })
                .unwrap_or(0);
            eprintln!(
                "✓ herd '{name}' scaled to {replicas} ({running} running)"
            );
            Ok(())
        }

        HerdSubcommand::Stop { name } => {
            let state_path = herds_dir.join(&name).join("state.json");
            if !state_path.exists() {
                anyhow::bail!("Herd '{name}' not found");
            }

            // Prefer IPC so the deploy process tears down cleanly (kills
            // children it owns + removes state). Fall back to SIGTERM from
            // state.json if the control socket is gone (orphaned herd).
            if herd::control_sock_path(&herds_dir, &name).exists() {
                eprintln!("▶ stopping herd '{name}' via control socket");
                let _ = herd::send_control(&herds_dir, &name, herd::HerdRequest::Stop)?;
                // Deploy process owns cleanup; wait briefly for state dir to go.
                for _ in 0..50 {
                    if !state_path.exists() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                if state_path.exists() {
                    eprintln!("  note: deploy process is shutting down; state may linger briefly");
                } else {
                    eprintln!("✓ herd '{name}' stopped");
                }
                return Ok(());
            }

            let state: herd::HerdState =
                serde_json::from_str(&std::fs::read_to_string(&state_path)?)?;
            eprintln!("▶ stopping herd '{name}' (no control socket — killing from state.json)");
            herd::orphan_stop_from_state(&herds_dir, &name, &state)?;
            eprintln!("✓ herd '{name}' stopped");
            Ok(())
        }
    }
}

#[cfg(test)]
mod sched_tests {
    use super::*;

    #[test]
    fn package_manifest_yields_name() {
        assert_eq!(
            cargo_package_name("[package]\nname = \"demo\"\nversion = \"0.1.0\"\n"),
            Some("demo".to_string())
        );
    }

    #[test]
    fn virtual_workspace_yields_none() {
        assert_eq!(cargo_package_name("[workspace]\nmembers = [\"a\", \"b\"]\n"), None);
    }

    #[test]
    fn garbage_yields_none() {
        assert_eq!(cargo_package_name("not toml {{{"), None);
    }

    /// Cargo reads a path dependency's manifest even when it is optional and
    /// its feature is off, and refuses to publish one without a version. So a
    /// clean clone builds and publishes only while there are none.
    #[test]
    fn manifest_has_no_path_dependencies() {
        let doc: toml::Value = toml::from_str(include_str!("../Cargo.toml")).unwrap();
        for table in ["dependencies", "dev-dependencies", "build-dependencies"] {
            for (name, dep) in doc.get(table).and_then(|t| t.as_table()).into_iter().flatten() {
                assert!(dep.get("path").is_none(), "[{table}] {name} is a path dependency");
            }
        }
    }

    #[test]
    fn missing_bob_is_an_error_naming_it() {
        let empty = tempfile::tempdir().unwrap();
        for path in [None, Some(empty.path().as_os_str().to_owned())] {
            let e = find_bob(path).unwrap_err().to_string();
            assert!(e.contains("`bob`"), "{e}");
        }
    }

    fn plan(dir: &Path) -> project::ProjectPlan {
        project::detect(dir).unwrap()
    }

    fn env(pairs: &[(&str, &str)]) -> types::ResolvedEnvironment {
        types::ResolvedEnvironment {
            installations: Vec::new(),
            env: pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            entry: types::Package { project: "x".into(), version: semver::Version::new(0, 0, 0) },
            all_packages: Vec::new(),
        }
    }

    fn fake_bob(dir: &Path, script: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let bob = dir.join("bob");
        std::fs::write(&bob, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&bob, std::fs::Permissions::from_mode(0o755)).unwrap();
        bob
    }

    #[test]
    fn sched_build_runs_bob_with_the_package_and_bucket_env() {
        let bin = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        std::fs::write(src.path().join("Cargo.toml"), "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n").unwrap();
        let bob = fake_bob(bin.path(), r#"printf '%s\n' "$@" "$BUCKET_MARK" > "$(dirname "$0")/log""#);
        assert_eq!(find_bob(Some(bin.path().as_os_str().to_owned())).unwrap(), bob);

        assert!(sched_build(&bob, &plan(src.path()), true, &env(&[("BUCKET_MARK", "from-bucket")])).unwrap());

        let log = std::fs::read_to_string(bin.path().join("log")).unwrap();
        let dir = src.path().display();
        assert_eq!(
            log.lines().collect::<Vec<_>>(),
            [
                "--manifest-path",
                &format!("{dir}/Cargo.toml"),
                "--package",
                "demo",
                "--target-dir",
                &format!("{dir}/target"),
                "from-bucket",
            ]
        );
    }

    #[test]
    fn sched_build_reports_a_failed_bob_and_skips_virtual_workspaces() {
        let bin = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        let bob = fake_bob(bin.path(), "exit 3");
        std::fs::write(src.path().join("Cargo.toml"), "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n").unwrap();
        let e = sched_build(&bob, &plan(src.path()), true, &env(&[])).unwrap_err().to_string();
        assert!(e.contains("demo") && e.contains('3'), "{e}");
        std::fs::write(src.path().join("Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
        assert!(!sched_build(&bob, &plan(src.path()), true, &env(&[])).unwrap());
    }
}
