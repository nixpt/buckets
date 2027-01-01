//! `npm:`, `pypi:` and `cargo:` installs, run inside the sandbox.
//!
//! These installs run code from the package: Python source builds, cargo
//! build scripts, npm install scripts (skipped unless
//! [`NPM_SCRIPTS_ENV`] is set). So the installer gets the same bwrap
//! containment as `buckets build`: network on, a clean environment, and only
//! its own staging directory writable. The caller's home, project and
//! environment are not there to be read.
//!
//! **Which tools run.** A toolchain resolved in the same bucket wins, so
//! `python@3.11 pypi:numpy` gets a numpy built for that Python. Otherwise the
//! host's own tool is used, as before, with just that tool's directory bound
//! read-only when it lives outside the base OS directories (nvm, pyenv,
//! rustup).
//!
//! **Staging.** An install fills a temporary directory beside the final one,
//! which is renamed into place only on success. Inside the sandbox it is
//! mounted at the final path, so a path a package embeds stays right.

use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::fs;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::cellar;
use crate::config::{Config, InstallIsolation};
use crate::sandbox::{self, BindMount, Fallback, SandboxProfile};
use crate::types::{dist_version_string, Installation, Package};

/// Set to `1` to let npm packages run their install scripts. They still run
/// inside the sandbox.
pub const NPM_SCRIPTS_ENV: &str = "BUCKETS_NPM_SCRIPTS";

/// Host variables naming a CA bundle. The file is bound read-only.
const CA_FILE_VARS: &[&str] = &[
    "SSL_CERT_FILE",
    "NODE_EXTRA_CA_CERTS",
    "PIP_CERT",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "CARGO_HTTP_CAINFO",
];

/// Host proxy settings. One with a user name or password in it is not passed
/// on: package code could read it.
const PROXY_VARS: &[&str] = &[
    "HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy", "NO_PROXY", "no_proxy",
];

/// Where the installer's scratch space (home, temp files, build output)
/// appears inside the sandbox. It is on disk, not in the `/tmp` tmpfs: a cargo
/// build can be larger than memory.
const SANDBOX_WORK: &str = "/build";

/// Whether `project` comes from a language registry.
pub(crate) fn is_lang_package(project: &str) -> bool {
    ["npm:", "pypi:", "cargo:"].iter().any(|p| project.starts_with(p))
}

/// One installer invocation, before it is wrapped in the sandbox.
#[derive(Debug, Default)]
struct Installer {
    program: PathBuf,
    args: Vec<String>,
    env: Vec<(String, String)>,
    /// Host files and directories the tool needs (read-only).
    binds: Vec<PathBuf>,
    /// Put in front of `PATH`.
    path: Vec<PathBuf>,
    /// `major.minor` of the interpreter, for `pypi:`.
    python: Option<String>,
}

/// The staging directories as the installer sees them.
struct Seen {
    out: PathBuf,
    work: PathBuf,
}

/// Install one registry package. `toolchain` is what else is in the bucket.
pub(crate) fn install(config: &Config, pkg: &Package, toolchain: &[Installation]) -> Result<Installation> {
    let version = dist_version_string(&pkg.version);
    let (kind, name) = pkg.project.split_once(':').context("Missing registry prefix")?;
    let project_dir = std::path::absolute(config.project_dir(&pkg.project))?;
    let target = std::path::absolute(config.version_dir(&pkg.project, &version))?;
    fs::create_dir_all(&project_dir)
        .with_context(|| format!("Failed to create cache dir: {}", project_dir.display()))?;

    let staging = tempfile::Builder::new()
        .prefix(".staging-")
        .tempdir_in(&project_dir)
        .context("Failed to create a staging directory")?;
    let (out, work) = (staging.path().join("out"), staging.path().join("work"));
    for dir in [&out, &work.join("home"), &work.join("tmp")] {
        fs::create_dir_all(dir).with_context(|| format!("Failed to create {}", dir.display()))?;
    }
    let seen = match config.install_isolation {
        InstallIsolation::None => Seen { out: out.clone(), work: work.clone() },
        _ => Seen { out: target.clone(), work: PathBuf::from(SANDBOX_WORK) },
    };

    eprintln!("↓ installing {kind} package {name} v{version}...");
    let installer = match kind {
        "npm" => npm(name, &version, &seen, toolchain)?,
        "pypi" => pypi(name, &version, &seen, toolchain)?,
        "cargo" => cargo(name, &version, &seen, toolchain)?,
        other => bail!("unknown package registry '{other}'"),
    };
    run(config.install_isolation, &installer, &out, &work, &seen, toolchain)
        .with_context(|| format!("Failed to install {kind} package {name} v{version}"))?;

    if kind == "npm" && !npm_scripts_allowed() {
        let skipped = npm_packages_with_scripts(&out);
        if !skipped.is_empty() {
            eprintln!(
                "⚠ skipped npm install scripts of: {} (set {NPM_SCRIPTS_ENV}=1 to run them in the sandbox)",
                skipped.join(", ")
            );
        }
    }

    let mut marker = format!("source={kind}\npkg={name}\nver={version}\n");
    if let Some(python) = &installer.python {
        marker.push_str(&format!("python={python}\n"));
    }
    write_new(&out.join(cellar::INSTALLED_MARKER), &marker)
        .with_context(|| format!("Failed to write install marker in {}", out.display()))?;
    place(&out, &target)?;
    cellar::update_version_symlinks(config, &pkg.project, &pkg.version)?;

    eprintln!("✓ cached {kind} package {name} v{version}");
    Ok(Installation { pkg: pkg.clone(), path: config.version_dir(&pkg.project, &version) })
}

/// Create a file in a directory the package could write to. A package can leave
/// a symlink under this name, and following it would overwrite one of the
/// caller's own files.
fn write_new(path: &Path, content: &str) -> std::io::Result<()> {
    use std::io::Write;
    if path.is_symlink() || path.exists() {
        fs::remove_file(path)?;
    }
    fs::File::create_new(path)?.write_all(content.as_bytes())
}

/// Rename a finished install into place, replacing an older one.
fn place(out: &Path, target: &Path) -> Result<()> {
    if target.exists() {
        fs::remove_dir_all(target).with_context(|| format!("Failed to clean {}", target.display()))?;
    }
    match fs::rename(out, target) {
        // Another process finished the same install in between.
        Err(_) if target.join(cellar::INSTALLED_MARKER).is_file() => Ok(()),
        r => r.with_context(|| format!("Failed to move the install to {}", target.display())),
    }
}

/// Run the installer, sandboxed unless the caller opted out.
fn run(
    isolation: InstallIsolation,
    tool: &Installer,
    out: &Path,
    work: &Path,
    seen: &Seen,
    toolchain: &[Installation],
) -> Result<()> {
    let mut env: HashMap<String, String> = crate::env::compose_env(toolchain);
    let mut binds: Vec<PathBuf> = toolchain.iter().map(|i| i.path.clone()).collect();
    binds.extend(tool.binds.iter().cloned());
    // Debian and Ubuntu reach `cc` and often `python3` through these links.
    binds.extend(Some(PathBuf::from("/etc/alternatives")).filter(|d| d.is_dir()));
    pass_network_settings(&mut env, &mut binds, |k| std::env::var(k).ok());

    let rest = env.remove("PATH").unwrap_or_else(|| sandbox::DEFAULT_PATH.to_string());
    let path = std::env::join_paths(tool.path.iter().cloned().chain(std::env::split_paths(&rest)))?;
    env.insert("PATH".into(), path.to_string_lossy().into_owned());
    env.insert("HOME".into(), path_str(&seen.work.join("home")));
    env.insert("TMPDIR".into(), path_str(&seen.work.join("tmp")));
    env.extend(tool.env.iter().cloned());

    let profile = SandboxProfile {
        extra_ro_binds: binds,
        binds: vec![BindMount::rw(out, &seen.out), BindMount::rw(work, &seen.work)],
        allow_network: true,
        fallback: match isolation {
            InstallIsolation::AllowWeaker => Fallback::Proot,
            _ => Fallback::Refuse,
        },
        ..Default::default()
    };
    let program = path_str(&tool.program);
    let mut sandbox = match isolation {
        InstallIsolation::None => sandbox::unsandboxed(&program, &tool.args, Some(&seen.work), &env, &profile)?,
        _ => sandbox::try_sandboxed_command(&program, &tool.args, &seen.work, &env, &profile)?,
    };
    // `eval "$(buckets env npm:x)"` runs our stdout in the caller's shell, so
    // nothing an installer prints may reach it.
    let stderr = std::io::stderr().as_fd().try_clone_to_owned().context("Failed to duplicate stderr")?;
    sandbox.command_mut().stdin(Stdio::null()).stdout(stderr);
    let status = sandbox.status().with_context(|| format!("Failed to run {program}"))?.status;
    if !status.success() {
        bail!("{program} exited with {status}");
    }
    Ok(())
}

/// Add the host's CA bundle and proxy variables, which an installer behind a
/// company network needs.
fn pass_network_settings(
    env: &mut HashMap<String, String>,
    binds: &mut Vec<PathBuf>,
    host: impl Fn(&str) -> Option<String>,
) {
    for var in CA_FILE_VARS {
        let Some(value) = host(var) else { continue };
        let file = PathBuf::from(&value);
        if file.is_absolute() && file.is_file() {
            if !binds.contains(&file) {
                binds.push(file);
            }
            env.insert(var.to_string(), value);
        }
    }
    for var in PROXY_VARS {
        match host(var) {
            Some(value) if value.contains('@') => {
                eprintln!("⚠ not passing {var} to the package install: it holds a user name or password");
            }
            Some(value) => {
                env.insert(var.to_string(), value);
            }
            None => {}
        }
    }
}

// ── npm ──────────────────────────────────────────────────────────────────────

fn npm_scripts_allowed() -> bool {
    std::env::var(NPM_SCRIPTS_ENV).is_ok_and(|v| v == "1")
}

fn npm(name: &str, version: &str, seen: &Seen, toolchain: &[Installation]) -> Result<Installer> {
    let mut tool = Installer::default();
    let host_node = || {
        host_output("node", &["-p", "process.execPath"]).and_then(|s| PathBuf::from(s.trim()).canonicalize().ok())
    };
    tool.program = match in_toolchain(toolchain, "node").or_else(host_node) {
        Some(node) => node,
        None => bail!("node not on PATH: npm: packages need it (or add `node` to the bucket)"),
    };
    // Run npm's own script with that node. pkgx's node bottle has no npm, so
    // this is usually the host's npm: plain JavaScript, any node runs it.
    let cli = in_toolchain(toolchain, "npm")
        .or_else(|| which_bin("npm"))
        .and_then(|p| p.canonicalize().ok())
        .filter(|p| p.ends_with("bin/npm-cli.js"))
        .or_else(|| {
            // `npm` can be a version manager's shim; npm itself sits beside node.
            let prefix = host_node()?.parent()?.parent()?.to_path_buf();
            prefix.join("lib/node_modules/npm/bin/npm-cli.js").canonicalize().ok()
        })
        .context("npm not on PATH: npm: packages need it")?;
    tool.binds.push(tool.program.clone());
    tool.binds.extend(cli.parent().and_then(Path::parent).map(Path::to_path_buf));
    tool.path.extend(tool.program.parent().map(Path::to_path_buf));

    tool.args = vec![path_str(&cli), "install".into(), "--prefix".into(), path_str(&seen.out)];
    if !npm_scripts_allowed() {
        tool.args.push("--ignore-scripts".into());
    }
    tool.args.push(format!("{name}@{version}"));
    // Its once-a-day check would run every time: the home is new each time.
    tool.env = vec![("NPM_CONFIG_UPDATE_NOTIFIER".into(), "false".into())];
    tool.hide_visible_binds();
    Ok(tool)
}

/// Packages in an npm install tree that declare install scripts.
fn npm_packages_with_scripts(prefix: &Path) -> Vec<String> {
    let lock = fs::read_to_string(prefix.join("node_modules/.package-lock.json")).unwrap_or_default();
    let lock: serde_json::Value = serde_json::from_str(&lock).unwrap_or_default();
    let mut names: Vec<String> = lock
        .get("packages")
        .and_then(|p| p.as_object())
        .into_iter()
        .flatten()
        .filter(|(_, p)| p.get("hasInstallScript").and_then(|v| v.as_bool()) == Some(true))
        .map(|(path, _)| path.rsplit("node_modules/").next().unwrap_or(path).to_string())
        .collect();
    names.sort();
    names.dedup();
    names
}

// ── PyPI ─────────────────────────────────────────────────────────────────────

/// A Python interpreter on the host, looked through any virtualenv.
#[derive(Debug, Clone)]
struct HostPython {
    exe: PathBuf,
    prefix: PathBuf,
    version: String,
}

fn host_python() -> Option<HostPython> {
    let probe = "import sys; print(getattr(sys, '_base_executable', '') or sys.executable); \
                 print(sys.base_prefix); print('%d.%d' % sys.version_info[:2])";
    ["python3", "python"].iter().find_map(|name| {
        let out = host_output(name, &["-I", "-c", probe])?;
        let mut lines = out.lines();
        Some(HostPython {
            // Resolved: /usr/bin/python3 can lead through /etc/alternatives,
            // which is not in the sandbox.
            exe: PathBuf::from(lines.next()?).canonicalize().ok()?,
            prefix: PathBuf::from(lines.next()?).canonicalize().ok()?,
            version: lines.next()?.to_string(),
        })
    })
}

fn python_tag(version: &semver::Version) -> String {
    format!("{}.{}", version.major, version.minor)
}

fn pypi(name: &str, version: &str, seen: &Seen, toolchain: &[Installation]) -> Result<Installer> {
    let mut tool = Installer::default();
    let bucket = toolchain.iter().find(|i| i.pkg.project == "python.org");
    let python = if let Some(inst) = bucket {
        tool.python = Some(python_tag(&inst.pkg.version));
        ["python3", "python"]
            .iter()
            .map(|n| inst.path.join("bin").join(n))
            .find(|p| p.exists())
            .with_context(|| format!("no python3 in {}", inst.path.display()))?
    } else {
        let host = host_python()
            .context("python3 not on PATH: pypi: packages need it (or add `python` to the bucket)")?;
        tool.binds = vec![host.prefix, host.exe.clone()];
        tool.python = Some(host.version);
        host.exe
    };

    let requirement = format!("{name}=={version}");
    let uv = in_toolchain(toolchain, "uv").or_else(|| which_bin("uv")?.canonicalize().ok()).filter(|p| is_elf(p));
    if let Some(uv) = uv {
        // One static program, so binding the file alone is enough.
        tool.binds.push(uv.clone());
        tool.program = uv;
        tool.args = vec!["pip".into(), "install".into(), "--target".into(), path_str(&seen.out)];
        tool.args.extend(["--python".into(), path_str(&python), requirement]);
        tool.env = vec![
            ("UV_LINK_MODE".into(), "copy".into()),
            ("UV_PYTHON_DOWNLOADS".into(), "never".into()),
        ];
    } else {
        tool.program = python;
        tool.args = vec!["-m".into(), "pip".into(), "install".into(), "--target".into(), path_str(&seen.out)];
        tool.args.extend(["--disable-pip-version-check".into(), requirement]);
        // No config file: a distro's or bottle's `user = true` clashes with --target.
        tool.env = vec![("PIP_CONFIG_FILE".into(), "/dev/null".into())];
    }
    tool.hide_visible_binds();
    Ok(tool)
}

/// Whether a cached `pypi:` package was installed for another Python than the
/// one this bucket runs (`packages` is the whole bucket). Compiled modules
/// work with one Python version only. Installs from before the version was
/// recorded count as another one.
pub(crate) fn built_for_other_python(config: &Config, pkg: &Package, packages: &[Package]) -> bool {
    if !pkg.project.starts_with("pypi:") {
        return false;
    }
    let dir = config.version_dir(&pkg.project, &dist_version_string(&pkg.version));
    let Ok(marker) = fs::read_to_string(dir.join(cellar::INSTALLED_MARKER)) else { return false };
    let wanted = match packages.iter().find(|p| p.project == "python.org") {
        Some(python) => Some(python_tag(&python.version)),
        None => host_python().map(|h| h.version),
    };
    // With no Python at all there is nothing to reinstall it with.
    let Some(wanted) = wanted else { return false };
    let built = marker.lines().find_map(|l| l.strip_prefix("python="));
    if built == Some(wanted.as_str()) {
        return false;
    }
    eprintln!(
        "↻ {} v{} was installed for Python {}, this bucket has {wanted}: installing it again",
        pkg.project,
        pkg.version,
        built.unwrap_or("(unknown)")
    );
    true
}

// ── cargo ────────────────────────────────────────────────────────────────────

fn cargo(name: &str, version: &str, seen: &Seen, toolchain: &[Installation]) -> Result<Installer> {
    let mut tool = Installer::default();
    if let Some(cargo) = in_toolchain(toolchain, "cargo") {
        tool.program = cargo;
    } else {
        // The toolchain itself, not rustup's proxies: those need ~/.rustup,
        // and ~/.cargo beside them can hold a registry token.
        let sysroot = host_output("rustc", &["--print", "sysroot"])
            .and_then(|s| PathBuf::from(s.trim()).canonicalize().ok())
            .filter(|s| s.join("bin/cargo").is_file());
        match sysroot {
            Some(sysroot) => {
                tool.program = sysroot.join("bin/cargo");
                tool.path = vec![sysroot.join("bin")];
                tool.binds = vec![sysroot];
            }
            None => {
                tool.program = which_bin("cargo")
                    .and_then(|p| p.canonicalize().ok())
                    .filter(|p| in_base_dirs(p))
                    .context("cargo not on PATH: cargo: packages need it (or add `rust` to the bucket)")?;
            }
        }
    }
    tool.args = vec!["install".into(), name.into(), "--version".into(), version.into()];
    tool.args.extend(["--root".into(), path_str(&seen.out)]);
    tool.env = vec![
        ("CARGO_HOME".into(), path_str(&seen.work.join("cargo"))),
        ("CARGO_TARGET_DIR".into(), path_str(&seen.work.join("target"))),
    ];
    tool.hide_visible_binds();
    Ok(tool)
}

// ── Finding tools ────────────────────────────────────────────────────────────

impl Installer {
    /// Drop binds the sandbox already has through its base directories.
    fn hide_visible_binds(&mut self) {
        self.binds.retain(|p| !in_base_dirs(p));
    }
}

fn in_base_dirs(path: &Path) -> bool {
    sandbox::BASE_RO_DIRS.iter().any(|d| path.starts_with(d))
}

/// `bin/<name>` in one of the bucket's own packages.
fn in_toolchain(toolchain: &[Installation], name: &str) -> Option<PathBuf> {
    toolchain
        .iter()
        .filter(|i| !is_lang_package(&i.pkg.project))
        .map(|i| i.path.join("bin").join(name))
        .find(|p| p.is_file())
}

pub(crate) fn which_bin(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths).map(|dir| dir.join(name)).find(|p| p.is_file())
}

/// stdout of a host tool asked where it lives. Runs in `/`, so a project's
/// version file or config in the current directory has no say.
fn host_output(name: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(which_bin(name)?)
        .args(args)
        .current_dir("/")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn is_elf(path: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 4];
    fs::File::open(path).and_then(|mut f| f.read_exact(&mut magic)).is_ok() && &magic == b"\x7fELF"
}

fn path_str(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_settings_pass_ca_files_and_plain_proxies_only() {
        let ca = tempfile::NamedTempFile::new().unwrap();
        let ca_path = path_str(ca.path());
        let host = HashMap::from([
            ("SSL_CERT_FILE", ca_path.clone()),
            ("PIP_CERT", "/no/such/file".to_string()),
            ("HTTPS_PROXY", "http://proxy.example:3128".to_string()),
            ("http_proxy", "http://me:secret@proxy.example:3128".to_string()),
            ("NPM_TOKEN", "secret".to_string()),
        ]);
        let (mut env, mut binds) = (HashMap::new(), Vec::new());
        pass_network_settings(&mut env, &mut binds, |k| host.get(k).cloned());
        assert_eq!(
            env,
            HashMap::from([
                ("SSL_CERT_FILE".to_string(), ca_path),
                ("HTTPS_PROXY".to_string(), "http://proxy.example:3128".to_string()),
            ])
        );
        assert_eq!(binds, [ca.path()]);
    }

    #[test]
    fn npm_install_scripts_are_reported_by_package() {
        let dir = tempfile::tempdir().unwrap();
        assert!(npm_packages_with_scripts(dir.path()).is_empty());
        fs::create_dir(dir.path().join("node_modules")).unwrap();
        fs::write(
            dir.path().join("node_modules/.package-lock.json"),
            r#"{"packages": {
                "node_modules/plain": {},
                "node_modules/a/node_modules/@s/native": {"hasInstallScript": true},
                "node_modules/esbuild": {"hasInstallScript": true}}}"#,
        )
        .unwrap();
        assert_eq!(npm_packages_with_scripts(dir.path()), ["@s/native", "esbuild"]);
    }
}
