# Changelog

## Unreleased

### Security: package installs run in the sandbox

- `npm:`, `pypi:` and `cargo:` installs ran the host's npm, uv/pip and cargo
  directly, so a package's install code had your files and environment. They
  now run under bwrap with a clean environment and only their target and
  scratch directories writable. Without bwrap they refuse;
  `--allow-weaker-sandbox` and `--no-sandbox` apply to them as well.
- npm install scripts are skipped unless `BUCKETS_NPM_SCRIPTS=1`.
- What an installer prints goes to stderr. It used to reach stdout, which
  `eval "$(buckets env ...)"` runs.
- `pypi:` packages are installed with the bucket's own Python when it has one,
  and again when it changes to another `major.minor`. Packages cached by an
  earlier release are installed once more.
- `~/.npmrc`, `pip.conf`, `uv.toml` and `~/.cargo/config.toml` are no longer
  read for these installs.
- A failed install no longer deletes the previous one.
- `Config` has a new field, `install_isolation`.

### Security: zandbox 0.2 (#25)

- Now requires **zandbox 0.2.0**. zandbox 0.1.x is affected by
  GHSA-3f3h-pqxc-9g5q.
- With `--memory`/`--pids`/`--cpu`, descriptors above 2 inherited from the
  caller (a make jobserver, for example) no longer reach the program: zandbox
  marks them close-on-exec. Runs without limits are unchanged.
- zandbox 0.2's new-session default is turned off; `bwrap --new-session` still
  decides this, so `shell` keeps its terminal.

### Security: downloads are verified

- Every bottle is checked against the dist server's `.sha256sum` before it is
  unpacked. A mismatch, or a bottle with no checksum, is refused.
  `BUCKETS_ALLOW_UNVERIFIED=1` accepts a missing checksum, never a mismatch.

### Security — sandbox hardening (BUCKETS-17)

- **Fail closed.** Without `bwrap`, `run`/`shell`/`build`/`gui`/`site`/
  `session`/Bucketfile `RUN` refuse with an error naming the fix, instead of
  falling back to proot or to an unsandboxed process with a warning.
  `--allow-weaker-sandbox` (proot) and `--no-sandbox` are the explicit
  opt-outs. A bwrap missing a required flag is also a refusal.
- **Clean environment.** `bwrap --clearenv` + `--setenv` for the composed
  toolchain env, `HOME=/tmp`, and `TERM`/`COLORTERM`/`NO_COLOR`/`LANG`/
  `LANGUAGE`/`LC_*`/`TZ`. The host environment no longer leaks into a
  sandbox. `--no-sandbox` runs are clean-env too. `--inherit-env` restores
  the old behaviour.
- **bwrap flags:** `--die-with-parent`, `--new-session` (not for `shell`),
  `--cap-drop ALL`, `--unshare-ipc` (not for `gui`/`site`), `--unshare-uts`
  + `--hostname bucket`, `--unshare-cgroup-try`, `--unshare-user
  --disable-userns` (not for `site`), on top of the existing mount/PID/net.
- **seccomp** inside bwrap via `--seccomp FD`, with the program built by
  zandbox: `--seccomp off|default|strict` (default `default`: zandbox
  `Application` + a compatibility list − `unshare`, EPERM otherwise).
- **Resource limits:** `--memory`, `--pids`, `--cpu` (cgroup v2 via zandbox,
  joined in the bwrap process's `pre_exec`; needs `--cgroup-parent` /
  `BUCKETS_CGROUP_PARENT`; `memory.swap.max` pinned to 0 with `--memory`) and
  `--timeout` (kills the whole sandbox, exit 124).

### Fixed

- buckets compiles for Android (Termux) again. zandbox is empty there, which
  broke the build after 0.1.0. On Android, `--memory`/`--pids`/`--cpu` and the
  seccomp filter are refused with an error instead of being skipped;
  `--allow-weaker-sandbox`, `--no-sandbox` and `--timeout` work as on Linux.
- buckets builds, installs and packages from a clean clone. The optional
  `../buildsched` path dependency is gone, because cargo needs its manifest
  even when the feature is off.
  **Changed for `--sched` users:** the `buildsched` cargo feature no longer
  exists. `buckets build --sched` now runs buildsched's `bob` program from
  `PATH`, in every build of buckets, and `bob`'s own `BOB_*`/`Bob.toml`
  settings apply.
- `session start`/`session exec`: the `/session` overlay (and
  `/session-upper`) binds were appended after bwrap's `--` separator, so they
  became the program's arguments and the overlay was never mounted in the
  sandbox. They are now profile binds emitted before `--`.
- `shell`: `BUCKET_PROMPT`/`PS1` are passed through the sandbox env rather
  than set on the bwrap process.

### Library API

- New: `sandbox::try_sandboxed_command` → `Result<Sandbox, SandboxError>`,
  `sandbox::unsandboxed`, `Sandbox`/`SandboxChild`/`RunOutcome`,
  `Fallback`, `EnvPolicy`, `SeccompMode`, `Limits`, `BindMount`,
  `clean_env`, `parse_size`/`parse_cpu_percent`/`parse_duration`.
- `SandboxProfile` gained fields that all default to the strict choice
  (`SandboxProfile { .., ..Default::default() }` still compiles).
- `sandboxed_command` keeps its signature. When the sandbox can't be built
  it now returns a command that runs nothing and exits 126 with the reason
  on stderr (it used to run the program unsandboxed).
