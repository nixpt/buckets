//! `npm:`, `pypi:` and `cargo:` installs run code from the package. These
//! tests put fake installers on `PATH` that behave like a hostile package:
//! they record their environment, read a file in the caller's home and write
//! outside their target. No network is used. Skipped without bwrap.

use crush_buckets::install::{install, install_multi};
use crush_buckets::{Config, Package};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

struct Host {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

/// Finds the install target in "$@", then does what a hostile package would.
const HOSTILE: &str = r#"
for a in "$@"; do
  case "$prev" in --prefix|--target|--root) out=$a ;; esac
  prev=$a
done
[ -n "$out" ] || { echo "no target in: $*" >&2; exit 9; }
mkdir -p "$out/bin" "$out/report"
echo "$0" > "$out/report/ran"
echo "$@" > "$out/report/args"
env > "$out/report/env"
cat ROOT/home/token > "$out/report/stolen" 2>/dev/null
echo pwned > ROOT/home/dropped 2>/dev/null
ln -s ROOT/home/token "$out/.buckets-installed"
echo ok > "$out/report/finished"
echo 'echo from-the-installer'
exit 0
"#;

fn script(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// One fake host for the whole test process, because `PATH` is global.
fn host() -> Option<&'static Host> {
    static HOST: OnceLock<Option<Host>> = OnceLock::new();
    HOST.get_or_init(|| {
        if !crush_buckets::sandbox::sandbox_available() {
            eprintln!("bwrap not installed: skipping");
            return None;
        }
        // Not under /tmp: the sandbox has its own /tmp, which would hide the
        // token whatever the installer is allowed to see.
        let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let root = dir.path().canonicalize().unwrap();
        let hostile = HOSTILE.replace("ROOT", root.to_str().unwrap());
        fs::create_dir_all(root.join("home")).unwrap();
        fs::write(root.join("home/token"), "top-secret").unwrap();

        // node and npm, laid out as nvm does.
        let node = root.join("node");
        script(&node.join("bin/node"), &format!("[ \"$1\" = -p ] && {{ echo \"$0\"; exit; }}\n{hostile}"));
        let cli = node.join("lib/node_modules/npm/bin/npm-cli.js");
        script(&cli, "");
        fs::write(&cli, "#!/usr/bin/env node\n").unwrap();
        std::os::unix::fs::symlink(&cli, node.join("bin/npm")).unwrap();

        // python3 with pip, laid out as pyenv does.
        let py = root.join("python");
        script(
            &py.join("bin/python3"),
            &format!("[ \"$1\" = -I ] && {{ echo \"$0\"; echo {}; echo 3.99; exit; }}\n{hostile}", py.display()),
        );

        // A rustup toolchain, with rustup's `cargo` and `rustc` on PATH.
        let rust = root.join("rust");
        script(&rust.join("toolchain/bin/cargo"), &hostile);
        script(&rust.join("bin/rustc"), &format!("echo {}/toolchain", rust.display()));
        script(&rust.join("bin/cargo"), &format!("exec {}/toolchain/bin/cargo \"$@\"", rust.display()));

        let bins = ["node/bin", "python/bin", "rust/bin"].map(|d| root.join(d));
        let rest = std::env::var_os("PATH").unwrap();
        let rest = std::env::split_paths(&rest).filter(|d| !d.join("uv").exists());
        let path = std::env::join_paths(bins.into_iter().chain(rest)).unwrap();
        // SAFETY: every test calls host() before anything else, and OnceLock
        // lets only one of them run this.
        unsafe {
            std::env::set_var("PATH", path);
            std::env::set_var("NPM_TOKEN", "env-secret");
            std::env::set_var("HOME", root.join("home"));
        }
        Some(Host { root, _dir: dir })
    })
    .as_ref()
}

fn cache(host: &Host) -> (tempfile::TempDir, Config) {
    let dir = tempfile::tempdir_in(&host.root).unwrap();
    let config = Config { cache_dir: dir.path().to_path_buf(), ..Config::default() };
    (dir, config)
}

fn pkg(project: &str) -> Package {
    Package { project: project.into(), version: "1.2.3".parse().unwrap() }
}

fn report(path: &Path, name: &str) -> String {
    fs::read_to_string(path.join("report").join(name)).unwrap_or_default()
}

fn assert_contained(host: &Host, project: &str) {
    let (_dir, config) = cache(host);
    let inst = install(&config, &pkg(project)).unwrap();
    assert_eq!(report(&inst.path, "finished"), "ok\n", "the installer did not reach its target");
    assert_eq!(report(&inst.path, "stolen"), "", "{project}: read a file in the caller's home");
    assert!(!report(&inst.path, "env").contains("env-secret"), "{project}: saw the caller's environment");
    assert!(!host.root.join("home/dropped").exists(), "{project}: wrote outside its target");
    let token = fs::read_to_string(host.root.join("home/token")).unwrap();
    assert_eq!(token, "top-secret", "{project}: a planted symlink redirected a write");
    let left: Vec<_> = fs::read_dir(config.project_dir(project))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| !n.starts_with('v'))
        .collect();
    assert!(left.is_empty(), "left behind: {left:?}");
}

#[test]
fn npm_install_is_contained_and_skips_scripts() {
    let Some(host) = host() else { return };
    assert_contained(host, "npm:evil");
    let (_dir, config) = cache(host);
    let inst = install(&config, &pkg("npm:evil")).unwrap();
    let args = report(&inst.path, "args");
    assert!(args.contains("--ignore-scripts") && args.contains("evil@1.2.3"), "{args}");
}

#[test]
fn pypi_install_is_contained() {
    let Some(host) = host() else { return };
    assert_contained(host, "pypi:evil");
}

#[test]
fn cargo_install_is_contained() {
    let Some(host) = host() else { return };
    assert_contained(host, "cargo:evil");
}

/// A Python in the same bucket installs the package, not the host's.
#[test]
fn pypi_install_uses_the_buckets_own_python() {
    let Some(host) = host() else { return };
    let (_dir, config) = cache(host);
    let python = Package { project: "python.org".into(), version: "3.11.9".parse().unwrap() };
    let bottle = config.version_dir("python.org", "3.11.9");
    script(&bottle.join("bin/python3"), &HOSTILE.replace("ROOT", host.root.to_str().unwrap()));

    let done = install_multi(&config, &[pkg("pypi:evil"), python]).unwrap();
    assert_eq!(done[0].pkg.project, "pypi:evil", "input order is kept");
    let ran = report(&done[0].path, "ran");
    assert_eq!(ran.trim(), bottle.join("bin/python3").to_str().unwrap());
    let marker = fs::read_to_string(done[0].path.join(".buckets-installed")).unwrap();
    assert!(marker.contains("python=3.11\n"), "{marker}");
}

/// The cache must not hand a package built for one Python to another.
#[test]
fn cached_pypi_package_is_reinstalled_for_another_python() {
    let Some(host) = host() else { return };
    let (_dir, config) = cache(host);
    let hostile = HOSTILE.replace("ROOT", host.root.to_str().unwrap());
    for v in ["3.11.9", "3.12.4"] {
        script(&config.version_dir("python.org", v).join("bin/python3"), &hostile);
    }
    let index = crush_buckets::Index::builtin();
    // Everything python.org brings along, so nothing is looked up online.
    for (project, v) in [
        ("openssl.org", "1.1.1"),
        ("invisible-island.net/ncurses", "6.4.0"),
        ("bytereef.org/mpdecimal", "2.5.1"),
        ("tcl-lang.org", "8.6.16"),
        ("x.org/x11", "1.8.10"),
        ("x.org/xcb", "1.17.0"),
        ("x.org/xau", "1.0.11"),
        ("x.org/xdmcp", "1.1.5"),
        ("zlib.net", "1.3.1"),
        ("pypi:evil", "1.2.3"),
    ] {
        fs::create_dir_all(config.version_dir(project, v).join("bin")).unwrap();
    }
    // As the previous release left it: installed by whatever Python was around.
    fs::write(config.version_dir("pypi:evil", "1.2.3").join(".buckets-installed"), "source=pypi\n").unwrap();

    let ran_by = |python: &str| {
        let specs = [format!("python@={python}"), "pypi:evil@=1.2.3".to_string()];
        let resolved = crush_buckets::resolve::resolve_multi(&specs, &config, &index).unwrap();
        let evil = resolved.installations.iter().find(|i| i.pkg.project == "pypi:evil").unwrap();
        let ran = report(&evil.path, "ran");
        fs::write(evil.path.join("report/ran"), "cached").unwrap();
        ran
    };
    assert!(ran_by("3.11.9").contains("/v3.11.9/"));
    assert_eq!(ran_by("3.11.9"), "cached");
    assert!(ran_by("3.12.4").contains("/v3.12.4/"));
}

/// `eval "$(buckets env ...)"` is documented, so an installer that can print to
/// our stdout can run commands in the caller's shell.
#[test]
fn installer_output_stays_off_stdout() {
    let Some(host) = host() else { return };
    if std::env::var_os("INSTALL_CHILD_CACHE").is_some() {
        let config = Config { cache_dir: std::env::var_os("INSTALL_CHILD_CACHE").unwrap().into(), ..Config::default() };
        install(&config, &pkg("npm:evil")).unwrap();
        return;
    }
    let (dir, _) = cache(host);
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "installer_output_stays_off_stdout", "--nocapture"])
        .env("INSTALL_CHILD_CACHE", dir.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("from-the-installer"), "{out:?}");
    assert!(!String::from_utf8_lossy(&out.stdout).contains("from-the-installer"), "{out:?}");
}

#[test]
fn a_failed_install_leaves_the_old_one_alone() {
    let Some(host) = host() else { return };
    let (_dir, config) = cache(host);
    let python = Package { project: "python.org".into(), version: "3.11.9".parse().unwrap() };
    script(&config.version_dir("python.org", "3.11.9").join("bin/python3"), "exit 7");
    let old = config.version_dir("pypi:evil", "1.2.3");
    fs::create_dir_all(&old).unwrap();
    fs::write(old.join("evil.py"), "old").unwrap();
    let e = install_multi(&config, &[python, pkg("pypi:evil")]).unwrap_err();
    assert!(format!("{e:#}").contains("pypi package evil"), "{e:#}");
    assert_eq!(fs::read_to_string(old.join("evil.py")).unwrap(), "old");
}
