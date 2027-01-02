# Changelog

## Unreleased

### Changed: `python@3.12` means 3.12

- A version without an operator now keeps the numbers it gives, as in pkgx:
  `node@20` is still the newest 20.x, `python@3.12` is the newest 3.12.x, and
  `rust@1.75.0` is exactly 1.75.0. Until now all three meant "this or newer
  within the same major version", so `python@3.12` installed 3.15.
- **To keep the old meaning, add `^`:** `python@^3.12`.
- It applies to `npm:`, `pypi:` and `cargo:` packages too, and to versions in
  a `rust-toolchain` file or a `package.json`.
- An exact version that pkgx doesn't have is now an error that lists the
  newest ones, where a newer version was installed before.
- `buckets build` reads the `go` line in `go.mod` as a minimum, which is what
  Go means by it.

### Fixed: cargo, php, ruby and 14 other tools start on a bare Linux machine

- These installed but didn't start, or only partly worked, unless the machine
  happened to have their libraries or a matching Python, Java or Node: rust
  (cargo), php, ruby, wget, htop, postgres, mysql, redis, neovim, vim, emacs,
  gradle, hg, httpie, scons, yarn and meson. Each now brings what it needs, so
  its first install downloads more: 45 to 70 MB for php, emacs, hg, httpie,
  scons, meson and yarn (280 MB for emacs on ARM), 175 MB for gradle's Java,
  less than 30 MB for the others.
- node, python, sqlite, zstd, rsync and jq no longer count on the machine's
  zlib, readline and similar libraries. In `python`, the `sqlite3`, `ctypes`,
  `lzma`, `bz2` and `readline` modules always load.
- ruby comes with `gem`, `bundle` and `irb`.
- vim and emacs find their own runtime files, and terminal programs their
  terminal descriptions.
- httpie, scons and meson start from a read-only bucket: buckets replaces
  pkgx's launcher for them, also in ones you already have. They and hg run with
  the Python they were made for, even next to another one (`python@3.12 scons`).
- Two tools in one bucket that link different versions of a library, such as
  `node mysql`, each get their own. Until now the second tool lost.
- Still open: the postgres server (`initdb`, `postgres`) needs `--no-sandbox`,
  because the sandbox has no list of users. `psql` works, with `-U`.

### Fixed: git, go, ripgrep and 27 other tools install again

- 30 of the built-in tools pointed at pkgx projects that don't exist, so
  installing them ended in a 404: bat, bazel, brotli, cargo-binstall, delta,
  docker, duf, dust, eza, fd, fzf, gcloud, gh, git, go, lsd, maven, procs,
  ripgrep (rg), sd, ssh, svn, task, tmux, tree, websocat, yq, zoxide, zsh and
  bottom. They now point at pkgx's current names.
- Each of them brings the libraries it links. `curl` and `cmake` asked for
  three helpers under names that don't exist, and didn't install either.
- `dash`, `less`, `screen`, `aws` and `pipx` are no longer listed, and give the
  reason. pkgx doesn't package the first three, and its packages for the other
  two only start through the `pkgx` program. A pantry override can still
  provide them.
- Versions with a fourth number, such as openjdk's `21.0.14.6`, are recognised.
- git finds its templates, and zsh its modules and completion functions.
- **If you use full project names:** a pantry override or spec with an old name,
  such as `golang.org`, needs the new one (`go.dev`).
- New test, off by default because it needs the network:
  `cargo test --test pkgx_names -- --ignored` asks the server about every name.

### Fixed: downloads use your proxy

- buckets' own downloads and version lookups follow `HTTPS_PROXY`,
  `HTTP_PROXY`, `ALL_PROXY` and `NO_PROXY`. They ignored all four, so a machine
  that only reaches the internet through a proxy couldn't install anything.
  `http://`, `socks4://` and `socks5://` proxies work, with a user name and
  password if it has one.
- Certificates in the system's store, or in `SSL_CERT_FILE`, are trusted for
  those downloads next to the built-in list, because many company proxies
  re-sign HTTPS. Certificates are still always checked.
- A failed connection says why, and names the proxy variable it went through.

## 0.2.0 - 2027-01-01

### Breaking

- No sandbox, no run: without `bwrap`, buckets refuses instead of running the
  command unsandboxed. See "sandbox hardening" below for the opt-outs.
- A sandboxed command no longer sees your environment. `--inherit-env` brings
  it back.
- `npm:`, `pypi:` and `cargo:` installs need `bwrap` too, and a download with
  no checksum is refused.
- `gui --web` and `session start --zram` are gone. Neither did anything.
- Library: `Config` and `SandboxProfile` have new public fields, so code that
  builds them without `..Default::default()` needs a change.

### Added

- Specs: `npm:`, `pypi:` and `cargo:` packages, `path:` for local source, and
  local pantry overrides.
- `buckets eval`: one command in a fresh sandbox with no network, and one JSON
  result.
- `buckets net`: private networks for buckets, with port forwarding.
- `buckets herd`: deploy, scale and stop several replicas of a bucket.
- `buckets clean`: remove cached tools.
- `buckets build` reads a Bucketfile, and `--sched` builds through buildsched's
  `bob`.
- `buckets worktree create --path`. In a repository with a `.jagent/` folder,
  worktrees go inside it by default.
- A Claude Code plugin with one skill, `buckets-usage`.
- `sandbox::sandbox_available()`, for callers that must fail closed.
- The license is now MIT or Apache-2.0. 0.1.0 was MIT only.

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

- `--memory` refuses to run when swap is active and the kernel has no
  `memory.swap.max`, because the limit would leak into swap (#14).
- Two runs that install the same pkgx tool at once wait for each other.
- A bucket with only `python` gets the libraries that `ssl`, `curses`,
  `decimal` and `tkinter` need.
- Library-only bottles install correctly.
- `herd stop` checks that a recorded process is still the herd's own before it
  signals it.
- Locked dependencies updated for the open RustSec advisories.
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
