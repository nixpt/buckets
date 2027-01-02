//! Environment composition: given a set of [`Installation`]s, scan their
//! standard subdirectories (`bin/`, `lib/`, `include/`, `share/`, ...) into
//! the shell variables a runtime needs (`PATH`, `LD_LIBRARY_PATH`, ...).
//! The last step of the resolve pipeline, and what `buckets env`/`buckets
//! shell` expose directly.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::types::{Installation, Package, ResolvedEnvironment};

/// Compose environment variables for a set of installations.
///
/// For each installation, scans standard subdirectories and maps them to
/// the corresponding environment variables:
/// - `bin/`, `sbin/` → `PATH`
/// - `lib/`, `lib64/` → `LD_LIBRARY_PATH` (Linux) / `DYLD_FALLBACK_LIBRARY_PATH` (macOS)
/// - `include/` → `CPATH`
/// - `man/`, `share/man/` → `MANPATH`
/// - `share/` → `XDG_DATA_DIRS`
/// - `share/pkgconfig/`, `lib/pkgconfig/` → `PKG_CONFIG_PATH`
///
/// Values are prepended to the current environment (if any).
pub fn compose_env(installations: &[Installation]) -> HashMap<String, String> {
    let mut env = HashMap::new();

    let mut path_entries: Vec<PathBuf> = Vec::new();
    let mut ld_library_path: Vec<PathBuf> = Vec::new();
    let mut cpath: Vec<PathBuf> = Vec::new();
    let mut manpath: Vec<PathBuf> = Vec::new();
    let mut xdg_data_dirs: Vec<PathBuf> = Vec::new();
    let mut pkg_config_path: Vec<PathBuf> = Vec::new();
    let mut pythonpath: Vec<PathBuf> = Vec::new();
    let mut node_path: Vec<PathBuf> = Vec::new();
    #[cfg(target_os = "macos")]
    let mut dyld_fallback_path: Vec<PathBuf> = Vec::new();

    for inst in installations {
        let base = &inst.path;

        // bin/ — PATH
        let bin_dir = base.join("bin");
        if bin_dir.exists() {
            path_entries.push(bin_dir);
        }
        let sbin_dir = base.join("sbin");
        if sbin_dir.exists() {
            path_entries.push(sbin_dir);
        }

        // lib/ + lib64/ — LD_LIBRARY_PATH
        let lib_dir = base.join("lib");
        let spare = inst.pkg.project == "github.com/besser82/libxcrypt" && system_has("libcrypt.so.1");
        if lib_dir.exists() && !spare {
            ld_library_path.push(lib_dir);
        }
        let lib64_dir = base.join("lib64");
        if lib64_dir.exists() {
            ld_library_path.push(lib64_dir);
        }

        // include/ — CPATH
        let include_dir = base.join("include");
        if include_dir.exists() {
            cpath.push(include_dir);
        }

        // man/ — MANPATH
        let man_dir = base.join("man");
        if man_dir.exists() {
            manpath.push(man_dir);
        }
        let share_man_dir = base.join("share").join("man");
        if share_man_dir.exists() {
            manpath.push(share_man_dir);
        }

        // share/ — XDG_DATA_DIRS
        let share_dir = base.join("share");
        if share_dir.exists() {
            xdg_data_dirs.push(share_dir);
        }

        // share/pkgconfig/ + lib/pkgconfig/ — PKG_CONFIG_PATH
        let share_pc = base.join("share").join("pkgconfig");
        if share_pc.exists() {
            pkg_config_path.push(share_pc);
        }
        let lib_pc = base.join("lib").join("pkgconfig");
        if lib_pc.exists() {
            pkg_config_path.push(lib_pc);
        }

        // Lang-registry installs: pip --target puts modules at the cellar
        // root; npm --prefix puts them under node_modules/.
        if inst.pkg.project.starts_with("pypi:") {
            pythonpath.push(base.clone());
        }
        // hg is a script for Python, with its modules in its own lib/.
        if inst.pkg.project == "mercurial-scm.org" {
            let versions = std::fs::read_dir(base.join("lib")).into_iter().flatten().flatten();
            pythonpath.extend(versions.map(|dir| dir.path().join("site-packages")).filter(|dir| dir.exists()));
        }
        if inst.pkg.project.starts_with("npm:") {
            let nm = base.join("node_modules");
            if nm.exists() {
                node_path.push(nm);
            }
            let nm_bin = base.join("node_modules").join(".bin");
            if nm_bin.exists() {
                path_entries.push(nm_bin);
            }
        }

        #[cfg(target_os = "macos")]
        {
            let lib_dir = base.join("lib");
            if lib_dir.exists() {
                dyld_fallback_path.push(lib_dir);
            }
        }
    }

    prepend_path(&mut env, "PATH", &dedup_ordered(&path_entries));
    prepend_path(&mut env, "LD_LIBRARY_PATH", &dedup_ordered(&ld_library_path));
    prepend_path(&mut env, "CPATH", &dedup_ordered(&cpath));
    prepend_path(&mut env, "MANPATH", &dedup_ordered(&manpath));
    prepend_path(&mut env, "XDG_DATA_DIRS", &dedup_ordered(&xdg_data_dirs));
    prepend_path(&mut env, "PKG_CONFIG_PATH", &dedup_ordered(&pkg_config_path));
    prepend_path(&mut env, "PYTHONPATH", &dedup_ordered(&pythonpath));
    prepend_path(&mut env, "NODE_PATH", &dedup_ordered(&node_path));

    #[cfg(target_os = "macos")]
    prepend_path(&mut env, "DYLD_FALLBACK_LIBRARY_PATH", &dedup_ordered(&dyld_fallback_path));

    // In reverse, so that the first of two versions wins, as on PATH.
    for inst in installations.iter().rev() {
        env.extend(project_env(inst));
    }

    env
}

/// Whether the system has a library of this name for this processor in the
/// directories the sandbox shows. Used for libcrypt.so.1, which Debian and
/// Ubuntu have and Fedora and Arch don't: pkgx's copy works, but every program
/// that loads it prints "no version information available" first.
fn system_has(library: &str) -> bool {
    // e_machine in the ELF header; /usr/lib can hold 32-bit libraries.
    let machine: u16 = match std::env::consts::ARCH {
        "x86_64" => 62,
        "aarch64" => 183,
        _ => return false,
    };
    let multiarch = format!("/usr/lib/{}-linux-gnu", std::env::consts::ARCH);
    ["/lib64", "/usr/lib64", "/lib", "/usr/lib", &multiarch].iter().any(|dir| {
        let mut header = [0u8; 20];
        std::fs::File::open(std::path::Path::new(dir).join(library))
            .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut header))
            .is_ok_and(|()| header.starts_with(b"\x7fELF") && header[18..] == machine.to_le_bytes())
    })
}

/// Variables that point a tool at its own files, for the ones with the path
/// of pkgx's build machine compiled in. Without them zsh has no modules or
/// completion, `git init` warns about missing templates, htop doesn't know the
/// terminal, vim has no defaults or help, and emacs stops at the start.
fn project_env(inst: &Installation) -> Vec<(String, String)> {
    let under = |dir: &str| inst.path.join(dir).to_string_lossy().into_owned();
    let vars = match inst.pkg.project.as_str() {
        "git-scm.org" => vec![("GIT_TEMPLATE_DIR", under("share/git-core/templates"))],
        "zsh.sourceforge.io" => {
            let modules = format!("lib/zsh/{}", crate::types::dist_version_string(&inst.pkg.version));
            vec![("FPATH", under("functions")), ("MODULE_PATH", under(&modules))]
        }
        // The machine's own entries first: they include its terminal's.
        "invisible-island.net/ncurses" => {
            vec![("TERMINFO_DIRS", format!("/usr/share/terminfo:/lib/terminfo:{}", under("share/terminfo")))]
        }
        // irb, and every installed gem, need RubyGems, which pkgx splits off.
        "rubygems.org" => vec![("RUBYLIB", under("lib"))],
        "vim.org" => vec![("VIM", under("share/vim"))],
        "gnu.org/emacs" => {
            let libexec = format!("libexec/emacs/{}.{}", inst.pkg.version.major, inst.pkg.version.minor);
            vec![
                ("EMACSLOADPATH", under("share/emacs/lisp")),
                ("EMACSDATA", under("share/emacs/etc")),
                ("EMACSDOC", under("share/emacs/etc")),
                ("EMACSPATH", under(&libexec)),
            ]
        }
        _ => vec![],
    };
    vars.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

/// Prepend new entries to an existing env var (or set if not present).
fn prepend_path(env: &mut HashMap<String, String>, key: &str, new_entries: &[String]) {
    if new_entries.is_empty() {
        return;
    }

    let new_part = new_entries.join(":");
    let old_val = std::env::var(key).ok();

    let value = match old_val {
        Some(existing) if !existing.is_empty() => format!("{new_part}:{existing}"),
        _ => new_part,
    };

    env.insert(key.to_string(), value);
}

/// Deduplicate while preserving order.
fn dedup_ordered(items: &[PathBuf]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut result = Vec::new();
    for item in items {
        let s = item.to_string_lossy().to_string();
        if seen.insert(s.clone()) {
            result.push(s);
        }
    }
    result
}

/// Build a `ResolvedEnvironment` from installations + entry + all packages.
#[allow(dead_code)]
pub fn build_resolved_env(
    installations: Vec<Installation>,
    entry: Package,
    all_packages: Vec<Package>,
) -> ResolvedEnvironment {
    let env = compose_env(&installations);
    ResolvedEnvironment {
        installations,
        env,
        entry,
        all_packages,
    }
}

/// Format a ResolvedEnvironment as shell export statements.
///
/// ```sh
/// export PATH="/home/user/.buckets/nodejs.org/v20.11.0/bin:$PATH"
/// export LD_LIBRARY_PATH="..."
/// ```
pub fn format_shell_exports(env: &ResolvedEnvironment) -> String {
    let mut out = String::new();

    // Comment header
    out.push_str("# buckets environment\n");

    for (key, value) in &env.env {
        out.push_str(&format!("export {}=\"{}\"\n", key, value));
    }

    // Also emit PATH additions as individual components for easy inspection
    if let Some(path) = env.env.get("PATH") {
        out.push_str("\n# PATH components:\n");
        for (i, component) in path.split(':').enumerate() {
            out.push_str(&format!("#   [{i}] {component}\n"));
        }
    }

    out
}

/// Format a ResolvedEnvironment as JSON.
pub fn format_json(env: &ResolvedEnvironment) -> Result<String, serde_json::Error> {
    #[derive(serde::Serialize)]
    struct JsonOutput<'a> {
        version: u32,
        environment: &'a HashMap<String, String>,
        packages: Vec<JsonPackage>,
    }

    #[derive(serde::Serialize)]
    struct JsonPackage {
        project: String,
        version: String,
        path: String,
    }

    let packages: Vec<JsonPackage> = env.installations.iter().map(|inst| JsonPackage {
        project: inst.pkg.project.clone(),
        version: crate::types::dist_version_string(&inst.pkg.version),
        path: inst.path.to_string_lossy().to_string(),
    }).collect();

    let output = JsonOutput {
        version: 2,
        environment: &env.env,
        packages,
    };

    serde_json::to_string_pretty(&output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compose_env_no_installations() {
        let env = compose_env(&[]);
        assert!(env.is_empty());
    }

    #[test]
    fn test_dedup_ordered() {
        let paths = vec![
            PathBuf::from("/a"),
            PathBuf::from("/b"),
            PathBuf::from("/a"),
            PathBuf::from("/c"),
        ];
        let result = dedup_ordered(&paths);
        assert_eq!(result, vec!["/a", "/b", "/c"]);
    }

    #[test]
    fn test_prepend_path_preserves_existing() {
        let mut env = HashMap::new();
        prepend_path(&mut env, "TEST_PATH", &["/new".to_string()]);
        assert_eq!(env.get("TEST_PATH").unwrap(), "/new");
    }

    #[test]
    fn test_format_shell_exports() {
        let env = ResolvedEnvironment {
            installations: vec![],
            env: HashMap::from([("PATH".into(), "/a:/b".into())]),
            entry: Package { project: "test".into(), version: semver::Version::new(1, 0, 0) },
            all_packages: vec![],
        };
        let output = format_shell_exports(&env);
        assert!(output.contains("export PATH=\"/a:/b\""));
    }

    #[test]
    fn zsh_and_git_are_pointed_at_their_own_files() {
        let env = compose_env(&["git-scm.org", "zsh.sourceforge.io"].map(|project| Installation {
            pkg: Package { project: project.into(), version: semver::Version::new(5, 9, 3) },
            path: PathBuf::from("/b").join(project),
        }));
        assert_eq!(env["GIT_TEMPLATE_DIR"], "/b/git-scm.org/share/git-core/templates");
        assert_eq!(env["FPATH"], "/b/zsh.sourceforge.io/functions");
        assert_eq!(env["MODULE_PATH"], "/b/zsh.sourceforge.io/lib/zsh/5.9.3");
    }

    #[test]
    fn tools_find_their_runtime_files() {
        let at = |project: &str, major, minor| Installation {
            pkg: Package { project: project.into(), version: semver::Version::new(major, minor, 0) },
            path: PathBuf::from("/b").join(project),
        };
        let env = compose_env(&[at("gnu.org/emacs", 31, 1), at("vim.org", 9, 2), at("invisible-island.net/ncurses", 6, 6)]);
        assert_eq!(env["EMACSPATH"], "/b/gnu.org/emacs/libexec/emacs/31.1");
        assert_eq!(env["VIM"], "/b/vim.org/share/vim");
        assert!(env["TERMINFO_DIRS"].ends_with(":/b/invisible-island.net/ncurses/share/terminfo"));

        // Two versions in one bucket: the first one's files, as on PATH.
        let mut older = at("vim.org", 8, 0);
        older.path = "/old".into();
        assert_eq!(compose_env(&[at("vim.org", 9, 2), older])["VIM"], "/b/vim.org/share/vim");
    }

    #[test]
    fn hg_modules_are_on_pythonpath() {
        let dir = tempfile::tempdir().unwrap();
        let modules = dir.path().join("lib/python3.13/site-packages");
        std::fs::create_dir_all(&modules).unwrap();
        let pkg = Package { project: "mercurial-scm.org".into(), version: semver::Version::new(7, 2, 6) };
        let env = compose_env(&[Installation { pkg, path: dir.path().to_path_buf() }]);
        assert!(env["PYTHONPATH"].split(':').any(|p| p == modules.to_str().unwrap()), "{}", env["PYTHONPATH"]);
    }

    #[test]
    fn system_library_check_reads_the_processor() {
        #[cfg(all(target_os = "linux", target_env = "gnu", target_arch = "x86_64"))]
        assert!(system_has("libc.so.6"));
        assert!(!system_has("libno-such-thing.so.1"));
    }

    #[test]
    fn test_compose_env_pypi_sets_pythonpath() {
        let dir = tempfile::tempdir().unwrap();
        let inst = Installation {
            pkg: Package {
                project: "pypi:six".into(),
                version: semver::Version::new(1, 16, 0),
            },
            path: dir.path().to_path_buf(),
        };
        let env = compose_env(&[inst]);
        assert_eq!(
            env.get("PYTHONPATH").map(String::as_str),
            Some(dir.path().to_str().unwrap())
        );
    }

    #[test]
    fn test_compose_env_npm_sets_node_path_and_bin() {
        let dir = tempfile::tempdir().unwrap();
        let nm = dir.path().join("node_modules");
        let bin = nm.join(".bin");
        std::fs::create_dir_all(&bin).unwrap();
        let inst = Installation {
            pkg: Package {
                project: "npm:is-number".into(),
                version: semver::Version::new(7, 0, 0),
            },
            path: dir.path().to_path_buf(),
        };
        let env = compose_env(&[inst]);
        assert_eq!(
            env.get("NODE_PATH").map(String::as_str),
            Some(nm.to_str().unwrap())
        );
        assert!(
            env.get("PATH").unwrap().split(':').any(|p| p == bin.to_str().unwrap()),
            "PATH should include node_modules/.bin, got {:?}",
            env.get("PATH")
        );
    }
}
