# buckets

Throwaway runtime environments for AI agents — resolve, fetch, and run any
CLI tool in an isolated ephemeral environment without installing it
globally. Standalone binary + lib crate (not a workspace), sync throughout.

## Lineage

Third in a pkgx-derived provisioning lineage built in this order:
exosphere's `exo-hydra` (original, async, daemon-manifest output) →
exo-light's `exo-hydra` (ported, same async/manifest shape) → **buckets**
(here — deliberately separate, sync, no manifest/daemon handoff, doesn't
touch exosphere). Also borrows directly from `pkgx` itself
(`/workspace/external/pkgx`) for the bottle format and distribution
protocol — see the README's "Features borrowed from pkgx" section.

## Modules

`types` (spec/package/installation types) → `index` (alias resolution) →
`resolve` (top-level pipeline, transitive companion expansion) → `cellar`
(cache inspection) → `inventory` (remote version lookup) → `install`
(download/extract; both send requests through `http`, which applies the
proxy, `NO_PROXY` and certificate settings) → `lang_install` (`npm:`/`pypi:`/`cargo:` installs, run
under `sandbox` because they run package code) → `launcher` (rewrites the
start scripts of pkgx's Python tools, which can't run read-only) → `env` (compose PATH/etc.) → `sandbox` (bwrap process
isolation — real containment, not just an isolated toolchain version) →
`project` (git-clone/local-path source resolution + build-system
detection for `buckets build`) → `worktree` (ephemeral git worktrees for
`buckets worktree` — a thin wrapper over `git worktree`/`git branch -d`;
produces a path `buckets build`/`run`/`shell` can target directly, no
separate build machinery) → `gui` (Xvfb X-server session lifecycle for
`buckets gui` — a fresh, isolated display + session-scoped Xauthority
cookie per session, concept borrowed from x11docker; needed zero changes
to `sandbox.rs` itself, since `extra_ro_binds`/`env` were already
generic enough to carry the socket/cookie/DISPLAY through) → `site`
(per-origin storage isolation for `buckets site` — persistent
host-keyed dir, or a tempdir for `--incognito`; the real enforcement is
`sandbox.rs`'s bwrap bind, not this module — revives exosphere-apps'
site-capsulizer intent, whose original in-process VFS was found
unenforced) → `main` (the `buckets` CLI, the only consumer of all of
the above). Full pipeline description in `src/lib.rs`'s crate doc.

`worktree`'s default worktree location is a SIBLING of the source repo,
not a fixed cache dir — found live that a fixed location breaks any
relative sibling path-dependency (`../other-repo`, this workspace's own
convention) since the worktree is no longer sitting next to its
siblings. `BUCKETS_WORKTREE_DIR` overrides this default.

Live-testing this project against real dist-server requests and real
builds has repeatedly found bugs `cargo test`'s pure-unit-level suite
can't see (wrong URL formats, missing/unpinned companions, non-semver
versions, DNS/sandbox binding gaps) — see `.dejavue/decisions.md` for the
full trail. Trust a green `cargo test` for logic, not for "does this
actually work against the real network/filesystem."

## Build

```bash
cargo build
cargo test    # lib: 134 (+3 cgroup tests ignored without BUCKETS_CGROUP_PARENT); live bwrap tests included — see the live-testing note above
cargo doc --no-deps    # should produce zero warnings
```

`bwrap` (bubblewrap) must be installed: since BUCKETS-17 `buckets` refuses
to run without it unless the user explicitly passes `--allow-weaker-sandbox`
(proot) or `--no-sandbox`. The sandbox uses `zandbox` (crates.io) for cgroup
limits (joined in the bwrap process's `pre_exec`) and for the seccomp BPF
handed to `bwrap --seccomp`. Live sandbox tests run when bwrap is installed;
the cgroup ones are `#[ignore]`d unless `BUCKETS_CGROUP_PARENT` names a
delegated cgroup v2 dir (README "Resource limits" has the systemd recipe).
`buckets gui` additionally needs `Xvfb`, `xauth`, `mcookie` (util-linux),
and (only if `--screenshot` is used) ImageMagick's `import` — checked
lazily, with clear errors, not required for any other subcommand.

No `CARGO_TARGET_DIR` redirection needed — standalone crate, no path-deps
on any peer project, and there must be none: cargo reads even an optional
path dep's manifest with its feature off, so one breaks `cargo build`,
`cargo install` and `cargo publish` from a clean clone
(`manifest_has_no_path_dependencies` guards this). `buckets build --sched`
(BUCKETS-16) therefore runs buildsched's `bob` program from `PATH`, with the
bucket's toolchain env, instead of linking the library. Without `bob`,
`--sched` fails fast; with it, non-cargo projects and virtual workspaces fall
back to the normal path, and sched builds always run unsandboxed (the
pipeline spawns its own cargo subprocess tree, outside the per-command bwrap
wrap).

## Claude Code plugin

`.claude-plugin/plugin.json` + `.claude-plugin/marketplace.json` make this
repo a self-referencing single-plugin marketplace (`source: "."`) — install
via `/plugin marketplace add nixpt/buckets` then `/plugin install
buckets@buckets`. Ships one skill, `skills/buckets-usage/SKILL.md`, teaching
a model when to reach for a bucket instead of a global install/version
switch. Deliberately does not vendor a compiled `buckets` binary (public
repo, arch-specific blobs don't belong in git history) — the skill tells
the model to check `command -v buckets` and fall back to `cargo install
crush-buckets` / `cargo install --path .` if missing.

## Task IDs

`BUCKETS-XX`, branch `agent/<name>/BUCKETS-XX`, per `projects/CLAUDE.md`.

## Project memory

This repo uses [dejavue](https://github.com/nixpt/dejavue) for persistent architectural context.
Run `dejavue context` before making changes.
Fallback if not on PATH: `python3 .dejavue/dejavue context`

<!-- dejavue:discovery -->
