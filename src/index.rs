//! The built-in alias index: shorthand names (`node`) to their pkgx pantry
//! project names (`nodejs.org`), the binaries each project provides, and
//! companion packages to auto-include (e.g. `openssl` alongside `curl`).
//! [`crate::resolve` module](mod@crate::resolve) consults this before doing any network/cache work.

use std::collections::HashMap;

/// A curated index of commonly-used tools, mapping shorthand names
/// to their pkgx pantry project names and the binaries they provide.
///
/// This allows writing `node@20` instead of `nodejs.org@20`.
pub struct Index {
    /// Shorthand alias ��� project name (e.g. "node" → "nodejs.org")
    aliases: HashMap<&'static str, &'static str>,
    // Project name → list of provided binaries
    provides: HashMap<&'static str, Vec<&'static str>>,
    /// Project name �� companion packages (auto-included deps)
    companions: HashMap<&'static str, Vec<&'static str>>,
    /// Well-known name → why buckets can't provide it
    unavailable: HashMap<&'static str, &'static str>,
}

const NOT_PACKAGED: &str = "pkgx, where buckets gets its tools, has no package for it";
const NEEDS_PKGX: &str = "pkgx's package for it only starts through the pkgx program, which buckets doesn't use";

impl Index {
    /// Create the built-in index with curated entries
    /// borrowing heavily from pkgx's pantry knowledge.
    pub fn builtin() -> Self {
        let mut aliases = HashMap::new();
        let mut provides = HashMap::new();
        let mut companions = HashMap::new();

        // ═══════════════════════════════════════════════════════════
        // Languages & Runtimes
        // ═══════════════════════════════════════════════════════════

        aliases.insert("node",    "nodejs.org");
        provides.insert("nodejs.org", vec!["node", "npm", "npx", "corepack"]);
        // node itself dynamically links openssl 1.1 + icu4c 73 (verified via
        // `ldd` against a real v20.20.2 bottle — libcrypto.so.1.1/libssl.so.1.1/
        // libicu{i18n,uc,data}.so.73 all "not found" without these). Pinned,
        // not bare "openssl"/"icu4c" latest — 3.x openssl ships .so.3, not
        // .so.1.1, so an unpinned companion would still leave node broken.
        companions.insert("nodejs.org", vec!["openssl@^1.1", "icu4c@^73", "zlib.net@^1"]);

        aliases.insert("python",  "python.org");
        provides.insert("python.org", vec!["python3", "python", "pip3", "pip", "venv"]);
        // python's _ssl/_hashlib extension modules dynamically link openssl
        // 1.1 (verified via `ldd` against a real v3.15.0 bottle —
        // libssl.so.1.1/libcrypto.so.1.1 both "not found" without it, so
        // `import ssl` dies with ImportError; the same gap node hit, see
        // the nodejs.org companions comment above). Pinned, not bare
        // "openssl" latest — 3.x openssl ships .so.3, not .so.1.1, so an
        // unpinned companion would still leave python broken.
        //
        // The rest of the BUCKETS-8 ldd sweep (all 75 lib-dynload modules),
        // closed in BUCKETS-19 against the real pkgx bottles. Each pin is
        // the line that ships the soname python links, and matches the
        // RPATH pkgx built python with (`invisible-island.net/ncurses/v6`,
        // `bytereef.org/mpdecimal/v2`, `tcl-lang.org/v8`):
        // - _curses/_curses_panel: libncursesw/libpanelw/libtinfow.so.6,
        //   ncurses ^6 (every 6.x ships .so.6);
        // - _decimal: libmpdec.so.3, mpdecimal ^2.5. Not latest: 4.x ships
        //   libmpdec.so.4 (and 2.4 ships .so.2), and without it CPython
        //   silently falls back to the slow pure-Python _pydecimal;
        // - _tkinter: libtk8.6.so + libtcl8.6.so, tcl-lang.org ~8.6 (one
        //   bottle ships both). Not ^8 / latest: 9.x ships libtcl9.0.
        //   tk's own links (X11, zlib) are tcl-lang.org's companions below.
        companions.insert(
            "python.org",
            vec![
                "openssl@^1.1",
                "invisible-island.net/ncurses@^6",
                "bytereef.org/mpdecimal@^2.5",
                "tcl-lang.org@~8.6",
                "zlib.net@^1",
                "sourceware.org/bzip2@^1",
                "tukaani.org/xz@^5",
                "facebook.com/zstd@^1",
                "libexpat.github.io@^2",
                "sourceware.org/libffi@^3",
                "sqlite.org@^3",
                "gnu.org/readline@^8",
                "github.com/besser82/libxcrypt@^4",
            ],
        );

        // rust-lang.org's bottle ships rustc/rustfmt/clippy/rust-analyzer/
        // rustdoc — but NOT cargo (or rustup). Verified live: `bin/` has no
        // `cargo` at all. pkgx models cargo as a separate nested project
        // (`rust-lang.org/cargo`), so it's a companion, not bundled.
        aliases.insert("rust",    "rust-lang.org");
        provides.insert("rust-lang.org", vec!["rustc", "rustfmt", "rustdoc", "rust-analyzer"]);
        companions.insert("rust-lang.org", vec!["rust-lang.org/cargo", "zlib.net@^1", "facebook.com/zstd@^1"]);
        // cargo itself dynamically links openssl 1.1 (verified via ldd on a
        // real downloaded bottle, the same libcrypto/libssl.so.1.1 gap node
        // hit — see the nodejs.org companions comment above).
        companions.insert("rust-lang.org/cargo", vec!["openssl@^1.1", "curl.se@^8", "libssh2.org@^1", "zlib.net@^1"]);
        provides.insert("rust-lang.org/cargo", vec!["cargo"]);

        aliases.insert("go",      "go.dev");
        provides.insert("go.dev", vec!["go", "gofmt"]);
        companions.insert("go.dev", vec![]);

        aliases.insert("deno",    "deno.land");
        provides.insert("deno.land", vec!["deno"]);
        companions.insert("deno.land", vec![]);

        aliases.insert("bun",     "bun.sh");
        provides.insert("bun.sh", vec!["bun"]);
        companions.insert("bun.sh", vec![]);

        aliases.insert("php",     "php.net");
        provides.insert("php.net", vec!["php", "phar", "phpize"]);
        // Some of pkgx's php builds link icu 71, others 73. postgresql is for
        // libpq, and kerberos for php 8.2 and 8.3.
        companions.insert(
            "php.net",
            vec![
                "openssl@^1.1",
                "icu4c@^71",
                "icu4c@^73",
                "curl.se@^8",
                "nghttp2.org@^1",
                "zlib.net@^1",
                "facebook.com/zstd@^1",
                "sqlite.org@^3",
                "gnome.org/libxml2@~2.13",
                "gnome.org/libxslt@=1.1.43",
                "gnu.org/libiconv@^1",
                "thrysoee.dk/editline@^3",
                "postgresql.org@^18",
                "github.com/kkos/oniguruma@^6",
                "gnu.org/gmp@^6",
                "libpng.org@^1",
                "libsodium.org@=1.0.18",
                "pcre.org/v2@^10",
                "kerberos.org@^1",
                "sourceware.org/libffi@^3",
            ],
        );

        aliases.insert("ruby",    "ruby-lang.org");
        provides.insert("ruby-lang.org", vec!["ruby", "gem", "bundler", "irb"]);
        companions.insert(
            "ruby-lang.org",
            vec![
                "rubygems.org@^4",
                "openssl@^1.1",
                "pyyaml.org@^0.2",
                "zlib.net@^1",
                "github.com/besser82/libxcrypt@^4",
            ],
        );

        aliases.insert("perl",    "perl.org");
        provides.insert("perl.org", vec!["perl", "cpan"]);
        companions.insert("perl.org", vec![]);

        // ═══════════════════════════════════════════════════════════
        // Shells
        // ��══════════════════════════════════════════════════════════

        aliases.insert("bash",    "gnu.org/bash");
        provides.insert("gnu.org/bash", vec!["bash"]);

        aliases.insert("zsh",     "zsh.sourceforge.io");
        provides.insert("zsh.sourceforge.io", vec!["zsh"]);
        companions.insert("zsh.sourceforge.io", vec!["invisible-island.net/ncurses@^6"]);

        aliases.insert("fish",    "fishshell.com");
        provides.insert("fishshell.com", vec!["fish"]);

        aliases.insert("sh",      "gnu.org/bash"); // symlink alias

        // ═══════════════════════════════════════════════════════════
        // VCS / Source Control
        // ═══════════════════════════════════════════════════════════

        aliases.insert("git",     "git-scm.org");
        provides.insert("git-scm.org", vec!["git"]);
        // git's own programs link zlib and iconv; its https:// helper links curl
        // and expat, and git-imap-send openssl 1.1.
        companions.insert(
            "git-scm.org",
            vec!["curl.se@^8", "zlib.net@^1", "libexpat.github.io@^2", "gnu.org/libiconv@^1", "openssl@^1.1"],
        );

        aliases.insert("hg",      "mercurial-scm.org");
        provides.insert("mercurial-scm.org", vec!["hg"]);
        companions.insert("mercurial-scm.org", vec!["python.org@~3.13"]);

        aliases.insert("svn",     "apache.org/subversion");
        provides.insert("apache.org/subversion", vec!["svn"]);
        companions.insert(
            "apache.org/subversion",
            vec![
                "apache.org/serf@^1",
                "apache.org/apr@^1",
                "apache.org/apr-util@^1",
                "sqlite.org@^3",
                "lz4.org@^1",
                "github.com/JuliaStrings/utf8proc@^2",
                "libexpat.github.io@^2",
                "zlib.net@^1",
                "github.com/besser82/libxcrypt@^4",
            ],
        );

        // ═══════════════════════════════════════════════════════════
        // Networking
        // ═══════════════════════════════════════════════════════════

        aliases.insert("curl",    "curl.se");
        provides.insert("curl.se", vec!["curl"]);
        // openssl 1.1, not the latest: libcurl links libssl.so.1.1.
        companions.insert("curl.se", vec!["openssl@^1.1", "zlib.net@^1", "nghttp2.org@^1", "facebook.com/zstd@^1"]);

        aliases.insert("wget",    "gnu.org/wget");
        provides.insert("gnu.org/wget", vec!["wget"]);
        companions.insert("gnu.org/wget", vec!["openssl@^1.1", "zlib.net@^1"]);

        aliases.insert("httpie",  "httpie.io");
        provides.insert("httpie.io", vec!["http"]);
        companions.insert("httpie.io", vec!["python.org@~3.11"]);

        aliases.insert("websocat","crates.io/websocat");
        provides.insert("crates.io/websocat", vec!["websocat"]);
        companions.insert("crates.io/websocat", vec!["openssl@^1.1"]);

        // ═══════════════════════════════════════════════════════════
        // Text Processing
        // ═══════════════════════════════════════════════════════════

        // pkgx's real dist-server project name is "stedolan.github.io/jq"
        // (jq's original author's domain) — verified live, "jqlang.org" 404s.
        aliases.insert("jq",      "stedolan.github.io/jq");
        provides.insert("stedolan.github.io/jq", vec!["jq"]);
        companions.insert("stedolan.github.io/jq", vec!["github.com/kkos/oniguruma@^6"]);

        aliases.insert("yq",      "github.com/mikefarah/yq");
        provides.insert("github.com/mikefarah/yq", vec!["yq"]);

        aliases.insert("ripgrep", "crates.io/ripgrep");
        provides.insert("crates.io/ripgrep", vec!["rg"]);

        aliases.insert("rg",      "crates.io/ripgrep");

        aliases.insert("fd",      "crates.io/fd-find");
        provides.insert("crates.io/fd-find", vec!["fd"]);

        aliases.insert("bat",     "crates.io/bat");
        provides.insert("crates.io/bat", vec!["bat"]);

        aliases.insert("delta",   "crates.io/git-delta");
        provides.insert("crates.io/git-delta", vec!["delta"]);
        companions.insert("crates.io/git-delta", vec!["zlib.net@^1"]);

        aliases.insert("sd",      "crates.io/sd");
        provides.insert("crates.io/sd", vec!["sd"]);

        aliases.insert("fzf",     "github.com/junegunn/fzf");
        provides.insert("github.com/junegunn/fzf", vec!["fzf"]);

        aliases.insert("zoxide",  "crates.io/zoxide");
        provides.insert("crates.io/zoxide", vec!["zoxide"]);

        // ═══════════════════════════════════════════════════════════
        // File System
        // ═══════════════════════════════════════════════════════════

        aliases.insert("eza",     "crates.io/eza");
        provides.insert("crates.io/eza", vec!["eza"]);
        companions.insert("crates.io/eza", vec!["zlib.net@^1"]);

        aliases.insert("lsd",     "github.com/peltoche/lsd");
        provides.insert("github.com/peltoche/lsd", vec!["lsd"]);
        companions.insert("github.com/peltoche/lsd", vec!["zlib.net@^1"]);

        aliases.insert("tree",    "gitlab.com/OldManProgrammer/unix-tree");
        provides.insert("gitlab.com/OldManProgrammer/unix-tree", vec!["tree"]);

        aliases.insert("duf",     "github.com/muesli/duf");
        provides.insert("github.com/muesli/duf", vec!["duf"]);

        aliases.insert("dust",    "crates.io/du-dust");
        provides.insert("crates.io/du-dust", vec!["dust"]);

        aliases.insert("procs",   "crates.io/procs");
        provides.insert("crates.io/procs", vec!["procs"]);

        aliases.insert("bottom",  "crates.io/bottom");
        provides.insert("crates.io/bottom", vec!["btm"]);

        aliases.insert("htop",    "htop.dev");
        provides.insert("htop.dev", vec!["htop"]);
        companions.insert("htop.dev", vec!["invisible-island.net/ncurses@^6"]);

        // ══════════════════════════════════════════════���════════════
        // Build Tools
        // ════���══════════════════════════════════════════════════════

        aliases.insert("make",    "gnu.org/make");
        provides.insert("gnu.org/make", vec!["make"]);

        aliases.insert("cmake",   "cmake.org");
        provides.insert("cmake.org", vec!["cmake", "ctest", "cpack"]);
        companions.insert("cmake.org", vec!["curl.se@^8", "zlib.net@^1", "sourceware.org/bzip2@^1"]);

        aliases.insert("ninja",   "ninja-build.org");
        provides.insert("ninja-build.org", vec!["ninja"]);

        aliases.insert("maven",   "maven.apache.org");
        provides.insert("maven.apache.org", vec!["mvn"]);
        companions.insert("maven.apache.org", vec!["openjdk.org"]); // mvn is a script that starts java

        aliases.insert("gradle",  "gradle.org");
        provides.insert("gradle.org", vec!["gradle"]);
        companions.insert("gradle.org", vec!["openjdk.org"]);

        aliases.insert("bazel",   "github.com/bazelbuild/bazelisk");
        provides.insert("github.com/bazelbuild/bazelisk", vec!["bazel"]);

        aliases.insert("just",    "just.systems");
        provides.insert("just.systems", vec!["just"]);

        aliases.insert("task",    "taskfile.dev");
        provides.insert("taskfile.dev", vec!["task"]);

        aliases.insert("scons",   "scons.org");
        provides.insert("scons.org", vec!["scons"]);
        companions.insert("scons.org", vec!["python.org@~3.11"]);

        aliases.insert("meson",   "mesonbuild.com");
        provides.insert("mesonbuild.com", vec!["meson"]);
        companions.insert("mesonbuild.com", vec!["python.org@~3.12"]);

        // ═══════════════════════════════════════════════════════════
        // Package Managers
        // ═══════════════════════════════════════════════════════════

        aliases.insert("pnpm",    "pnpm.io");
        provides.insert("pnpm.io", vec!["pnpm"]);

        aliases.insert("yarn",    "yarnpkg.com");
        provides.insert("yarnpkg.com", vec!["yarn"]);
        companions.insert("yarnpkg.com", vec!["nodejs.org"]);

        aliases.insert("uv",      "astral.sh/uv");
        provides.insert("astral.sh/uv", vec!["uv", "uvx"]);

        aliases.insert("cargo-binstall", "crates.io/cargo-binstall");
        provides.insert("crates.io/cargo-binstall", vec!["cargo-binstall"]);

        // ═══════════════════════════════════════════════════════════
        // Databases
        // ═══════════════════════════════════════════════════════════

        aliases.insert("sqlite",  "sqlite.org");
        provides.insert("sqlite.org", vec!["sqlite3"]);
        companions.insert("sqlite.org", vec!["zlib.net@^1", "gnu.org/readline@^8"]);

        aliases.insert("postgres","postgresql.org");
        provides.insert("postgresql.org", vec!["psql", "pg_dump", "pg_restore", "createdb"]);
        companions.insert(
            "postgresql.org",
            vec![
                "openssl@^1.1",
                "icu4c@^73",
                "zlib.net@^1",
                "lz4.org@^1",
                "gnu.org/readline@^8",
                "gnome.org/libxml2@~2.13",
                "gnome.org/libxslt@=1.1.43",
            ],
        );

        aliases.insert("mysql",   "mysql.com");
        provides.insert("mysql.com", vec!["mysql", "mysqldump"]);
        companions.insert(
            "mysql.com",
            vec![
                "openssl@^1.1",
                "icu4c@^71",
                "zlib.net@^1",
                "facebook.com/zstd@^1",
                "lz4.org@^1",
                "curl.se@^8",
                "protobuf.dev@^21",
                "thrysoee.dk/editline@^3",
            ],
        );

        aliases.insert("redis",   "redis.io");
        provides.insert("redis.io", vec!["redis-cli", "redis-server"]);
        companions.insert("redis.io", vec!["openssl@^1.1"]);

        aliases.insert("sqlite3", "sqlite.org");

        // ═══════════════════════════════════════════════════════════
        // Cloud / Infrastructure
        // ═══════════���═══════════════════════════════════════════════

        aliases.insert("docker",  "docker.com/cli");
        provides.insert("docker.com/cli", vec!["docker"]);

        aliases.insert("kubectl", "kubernetes.io/kubectl");
        provides.insert("kubernetes.io/kubectl", vec!["kubectl"]);

        aliases.insert("helm",    "helm.sh");
        provides.insert("helm.sh", vec!["helm"]);

        aliases.insert("terraform", "terraform.io");
        provides.insert("terraform.io", vec!["terraform"]);

        aliases.insert("gcloud",  "google.com/gcloud");
        provides.insert("google.com/gcloud", vec!["gcloud", "gsutil", "bq"]);

        aliases.insert("gh",      "cli.github.com");
        provides.insert("cli.github.com", vec!["gh"]);

        aliases.insert("doctl",   "digitalocean.com/doctl");
        provides.insert("digitalocean.com/doctl", vec!["doctl"]);

        // ═══════════════════════════════════════════════════════════
        // Compression / Archival
        // ═══════════════════════════════════════════════════════════

        aliases.insert("tar",     "gnu.org/tar");
        provides.insert("gnu.org/tar", vec!["tar"]);

        aliases.insert("gzip",    "gnu.org/gzip");
        provides.insert("gnu.org/gzip", vec!["gzip"]);

        aliases.insert("zstd",    "facebook.com/zstd");
        provides.insert("facebook.com/zstd", vec!["zstd"]);
        companions.insert("facebook.com/zstd", vec!["zlib.net@^1", "lz4.org@^1", "tukaani.org/xz@^5"]);

        aliases.insert("unzip",   "info-zip.org/unzip");
        provides.insert("info-zip.org/unzip", vec!["unzip"]);

        aliases.insert("xz",      "tukaani.org/xz");
        provides.insert("tukaani.org/xz", vec!["xz"]);

        aliases.insert("brotli",  "github.com/google/brotli");
        provides.insert("github.com/google/brotli", vec!["brotli"]);

        // ═══════════════════════════════════════════════════════════
        // System / Utils
        // ═══════════════════════════════════════════════════════════

        aliases.insert("tmux",    "github.com/tmux/tmux");
        provides.insert("github.com/tmux/tmux", vec!["tmux"]);
        companions.insert("github.com/tmux/tmux", vec!["libevent.org@^2", "invisible-island.net/ncurses@^6"]);

        aliases.insert("neovim",  "neovim.io");
        provides.insert("neovim.io", vec!["nvim"]);
        companions.insert("neovim.io", vec!["gnu.org/libiconv@^1"]);

        aliases.insert("vim",     "vim.org");
        provides.insert("vim.org", vec!["vim"]);
        companions.insert(
            "vim.org",
            vec![
                "invisible-island.net/ncurses@^6",
                "zlib.net@^1",
                "github.com/besser82/libxcrypt@^4",
            ],
        );

        aliases.insert("emacs",   "gnu.org/emacs");
        provides.insert("gnu.org/emacs", vec!["emacs"]);
        companions.insert(
            "gnu.org/emacs",
            vec![
                "invisible-island.net/ncurses@^6",
                "zlib.net@^1",
                "gnome.org/libxml2@~2.13",
                "gnutls.org@^3",
                "gnu.org/gmp@^6",
                "tree-sitter.github.io@~0.25",
                "gnu.org/gcc/libgccjit@^13",
            ],
        );

        aliases.insert("ssh",     "openssh.com");
        provides.insert("openssh.com", vec!["ssh", "scp", "sshd"]);
        companions.insert("openssh.com", vec!["openssl@^1.1", "zlib.net@^1", "github.com/besser82/libxcrypt@^4"]);

        aliases.insert("rsync",   "rsync.samba.org");
        provides.insert("rsync.samba.org", vec!["rsync"]);
        companions.insert("rsync.samba.org", vec!["zlib.net@^1", "facebook.com/zstd@^1", "lz4.org@^1"]);

        aliases.insert("strace",  "strace.io");
        provides.insert("strace.io", vec!["strace"]);

        // ═══════════════════════════════════════════════════════════
        // Companion-only packages (no alias entry needed)
        // ═══════════════════════════════════════════════════════════

        companions.insert("openssl",  vec![]);
        companions.insert("icu4c",    vec![]);
        // Provide aliases for companion packages too
        aliases.insert("openssl", "openssl.org");
        provides.insert("openssl.org", vec!["openssl"]);
        aliases.insert("icu4c", "unicode.org");
        provides.insert("unicode.org", vec!["icu4c"]);

        // Subversion's own libraries (readelf NEEDED on the pkgx bottles).
        companions.insert("apache.org/apr", vec!["github.com/besser82/libxcrypt@^4"]);
        companions.insert("apache.org/apr-util", vec!["apache.org/apr@^1", "libexpat.github.io@^2"]);
        companions.insert(
            "apache.org/serf",
            vec!["apache.org/apr-util@^1", "openssl@^1.1", "zlib.net@^1", "kerberos.org@^1"],
        );

        // Libraries that the tools above link, and what those link in turn
        // (readelf NEEDED on the newest x86-64 and aarch64 bottles). The tight
        // pins are for the library names: libxml2.so.2 ends with 2.13, and
        // libsodium.so.23 with 1.0.18. Every libgccjit is libgccjit.so.0, and
        // 13 is the smallest download that is new enough for emacs 31.
        companions.insert("gnu.org/readline", vec!["invisible-island.net/ncurses@^6"]);
        companions.insert("thrysoee.dk/editline", vec!["invisible-island.net/ncurses@^6"]);
        companions.insert("gnome.org/libxml2", vec!["zlib.net@^1"]);
        companions.insert("gnome.org/libxslt", vec!["gnome.org/libxml2@~2.13"]);
        companions.insert("libssh2.org", vec!["openssl@^1.1", "zlib.net@^1"]);
        companions.insert("libpng.org", vec!["zlib.net@^1"]);
        companions.insert(
            "gnutls.org",
            vec![
                "freedesktop.org/p11-kit@^0",
                "gnu.org/libidn2@^2",
                "gnu.org/libunistring@^1",
                "gnu.org/libtasn1@^4",
                "gnu.org/nettle@^3",
                "gnu.org/gmp@^6",
            ],
        );
        companions.insert("freedesktop.org/p11-kit", vec!["sourceware.org/libffi@^3"]);
        companions.insert("openjdk.org", vec!["zlib.net@^1"]);
        companions.insert(
            "gnu.org/gcc/libgccjit",
            vec!["gnu.org/gmp@^6", "gnu.org/mpfr@^4", "gnu.org/mpc@^1", "zlib.net@^1"],
        );

        // tk's link chain (readelf NEEDED on the pkgx bottles, BUCKETS-19):
        // libtk8.6.so -> libX11.so.6 + libz.so.1; libX11 -> libxcb.so.1;
        // libxcb -> libXau.so.6 + libXdmcp.so.6; those two need only libc.
        // Every soname is stable across the pinned major. These are the
        // X11 *client* libraries only: `import tkinter` loads with them,
        // and opening a Tk window still needs a display (an X server or
        // Xwayland), which buckets does not provide.
        companions.insert("tcl-lang.org", vec!["x.org/x11@^1", "zlib.net@^1"]);
        companions.insert("x.org/x11", vec!["x.org/xcb@^1"]);
        companions.insert("x.org/xcb", vec!["x.org/xau@^1", "x.org/xdmcp@^1"]);

        // ═══════════════════════════════════════════════════════════
        // Names buckets used to list that it can't provide
        // ═══════════════════════════════════════════════════════════

        let unavailable = HashMap::from([
            ("dash", NOT_PACKAGED),
            ("less", NOT_PACKAGED),
            ("screen", NOT_PACKAGED),
            ("aws", NEEDS_PKGX),
            ("pipx", NEEDS_PKGX),
        ]);

        Self { aliases, provides, companions, unavailable }
    }

    /// Resolve a shorthand alias to the full project name.
    /// If no alias is found, returns the input as-is.
    pub fn resolve_alias<'a>(&'a self, name: &'a str) -> &'a str {
        self.aliases.get(name).copied().unwrap_or(name)
    }

    /// List the binaries provided by a project.
    pub fn provides(&self, project: &str) -> &[&str] {
        self.provides.get(project).map(|v| v.as_slice()).unwrap_or(&[])
    }

    /// List companion packages for a project (auto-included deps).
    pub fn companions(&self, project: &str) -> &[&str] {
        // Check both the raw project name and the alias-resolved name
        // (companions are stored by project name, not alias)
        self.companions.get(project).map(|v| v.as_slice()).unwrap_or(&[])
    }

    /// Why a well-known tool can't be provided, if `name` is one of those.
    pub fn unavailable(&self, name: &str) -> Option<&str> {
        self.unavailable.get(name).copied()
    }

    /// Check if a project is known to the index (has an alias or provides entry).
    #[allow(dead_code)]
    pub fn is_known(&self, project: &str) -> bool {
        // Resolve alias first, then check if we have provides or companions info
        let resolved = self.resolve_alias(project);
        self.provides.contains_key(resolved) || self.companions.contains_key(resolved)
    }

    /// Iterate over all alias entries.
    #[allow(dead_code)]
    pub fn iter_aliases(&self) -> impl Iterator<Item = (&str, &str)> {
        self.aliases.iter().map(|(k, v)| (*k, *v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_known_alias() {
        let idx = Index::builtin();
        assert_eq!(idx.resolve_alias("node"), "nodejs.org");
        assert_eq!(idx.resolve_alias("python"), "python.org");
        assert_eq!(idx.resolve_alias("rg"), "crates.io/ripgrep");
    }

    #[test]
    fn test_resolve_unknown_alias() {
        let idx = Index::builtin();
        assert_eq!(idx.resolve_alias("nodejs.org"), "nodejs.org");
        assert_eq!(idx.resolve_alias("some-random-tool"), "some-random-tool");
    }

    #[test]
    fn test_provides_known() {
        let idx = Index::builtin();
        let bins = idx.provides("nodejs.org");
        assert!(bins.contains(&"node"));
        assert!(bins.contains(&"npm"));
    }

    #[test]
    fn test_provides_unknown() {
        let idx = Index::builtin();
        assert!(idx.provides("nonexistent").is_empty());
    }

    #[test]
    fn test_companions_git() {
        let idx = Index::builtin();
        let comps = idx.companions("git-scm.org");
        assert!(comps.contains(&"openssl@^1.1"));
        assert!(comps.contains(&"curl.se@^8"));
    }

    /// BUCKETS-8: python.org's bottle links OpenSSL 1.1 from its _ssl and
    /// _hashlib extension modules — pinned ^1.1, like nodejs.org's, because
    /// openssl 3.x ships .so.3 which _ssl cannot load. The table is keyed
    /// by project name; alias resolution happens in collect_transitive_reqs
    /// (covered by resolve::tests::python_only_bucket_pulls_openssl_companion).
    #[test]
    fn test_companions_python() {
        let idx = Index::builtin();
        assert_eq!(
            idx.companions("python.org"),
            &[
                "openssl@^1.1",
                "invisible-island.net/ncurses@^6",
                "bytereef.org/mpdecimal@^2.5",
                "tcl-lang.org@~8.6",
                "zlib.net@^1",
                "sourceware.org/bzip2@^1",
                "tukaani.org/xz@^5",
                "facebook.com/zstd@^1",
                "libexpat.github.io@^2",
                "sourceware.org/libffi@^3",
                "sqlite.org@^3",
                "gnu.org/readline@^8",
                "github.com/besser82/libxcrypt@^4",
            ]
        );
    }

    /// BUCKETS-19: tk links libX11 + libz, libX11 links libxcb, libxcb links
    /// libXau + libXdmcp (readelf NEEDED on the real bottles).
    #[test]
    fn test_companions_tk_x11_chain() {
        let idx = Index::builtin();
        assert_eq!(idx.companions("tcl-lang.org"), &["x.org/x11@^1", "zlib.net@^1"]);
        assert_eq!(idx.companions("x.org/x11"), &["x.org/xcb@^1"]);
        assert_eq!(idx.companions("x.org/xcb"), &["x.org/xau@^1", "x.org/xdmcp@^1"]);
    }

    #[test]
    fn test_companions_unknown() {
        let idx = Index::builtin();
        assert!(idx.companions("nonexistent").is_empty());
    }

    /// Every pkgx project name starts with a domain. Names such as `zlib`,
    /// `lsd` or `BurntSushi/ripgrep` were in this table and never resolved.
    /// `tests/pkgx_names.rs` asks the real server.
    #[test]
    fn project_names_start_with_a_domain() {
        let idx = Index::builtin();
        let companions = idx.companions.values().flatten().map(|spec| spec.split('@').next().unwrap());
        for name in idx.aliases.values().copied().chain(companions) {
            let project = idx.resolve_alias(name);
            assert!(project.split('/').next().unwrap().contains('.'), "{name} -> {project}");
        }
    }

    #[test]
    fn test_is_known() {
        let idx = Index::builtin();
        assert!(idx.is_known("node"));
        assert!(idx.is_known("nodejs.org"));
        assert!(!idx.is_known("nonexistent"));
    }
}
