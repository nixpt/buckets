//! Launchers for the Python tools that pkgx packages as a virtual environment
//! (httpie, scons, meson). Their `bin/` scripts rewrite the environment for
//! the Python they find, every time they start, and a bucket's files are
//! read-only in the sandbox. meson's also starts through the `pkgx` program.
//! [`repair`] replaces such a script with one that only reads. hg needs one
//! line changed: its script takes any Python, its modules just one.

use anyhow::{Context, Result};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use crate::types::Installation;

/// Make the scripts in an installed package's `bin/` start in a bucket. Other
/// packages, and ones already repaired, are left alone. Runs on cached
/// packages too, since an older buckets may have installed them.
pub fn repair(installed: &Installation) -> Result<()> {
    let package = &installed.path;
    if let Some(python) = python_of(&package.join("venv/lib")) {
        let bin = package.join("bin");
        for entry in fs::read_dir(&bin).with_context(|| format!("Failed to read {}", bin.display()))? {
            let script = entry?.path();
            let Some(name) = script.file_name() else { continue };
            let is_pkgx_launcher = package.join("venv/bin").join(name).is_file()
                && fs::read_to_string(&script).is_ok_and(|text| text.contains("pyvenv.cfg"));
            if is_pkgx_launcher {
                replace(&script, &launcher(&python))?;
            }
        }
    } else if installed.pkg.project == "mercurial-scm.org" {
        let script = package.join("bin/hg");
        let text = fs::read_to_string(&script).unwrap_or_default();
        let code = text.strip_prefix("#!/usr/bin/env python3\n");
        if let (Some(python), Some(code)) = (python_of(&package.join("lib")), code) {
            replace(&script, &format!("#!/usr/bin/env {python}\n{code}"))?;
        }
    }
    Ok(())
}

/// The Python that the packages in `lib` were installed for, such as
/// `python3.11`. They only work with that one.
fn python_of(lib: &Path) -> Option<String> {
    let mut names = fs::read_dir(lib).ok()?.flatten().filter_map(|e| e.file_name().into_string().ok());
    names.find(|name| name.starts_with("python3."))
}

/// A script that runs its namesake in `../venv/bin` with the environment's
/// packages. It keeps its own path in `sys.argv[0]`, because meson writes that
/// into the build files it generates.
fn launcher(python: &str) -> String {
    format!(
        r#"#!/usr/bin/env {python}
# Written by buckets: pkgx's own launcher rewrites files on every start.
import os, site, sys
sys.argv[0] = os.path.realpath(__file__)
venv = os.path.join(os.path.dirname(os.path.dirname(sys.argv[0])), "venv")
site.addsitedir(os.path.join(venv, "lib", "{python}", "site-packages"))
script = os.path.join(venv, "bin", os.path.basename(sys.argv[0]))
with open(script, "rb") as f:
    code = compile(f.read(), script, "exec")
exec(code)
"#
    )
}

/// Write beside `script` and rename, so that a tool starting at the same time
/// never sees half a file.
fn replace(script: &Path, text: &str) -> Result<()> {
    let write = || -> Result<()> {
        let dir = script.parent().context("script has no directory")?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        std::io::Write::write_all(&mut file, text.as_bytes())?;
        file.as_file().set_permissions(fs::Permissions::from_mode(0o755))?;
        file.persist(script)?;
        Ok(())
    };
    write().with_context(|| format!("Failed to rewrite {}", script.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed(project: &str, files: &[(&str, &str)]) -> (tempfile::TempDir, Installation) {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let pkg = crate::types::Package { project: project.into(), version: semver::Version::new(1, 0, 0) };
        let path = dir.path().to_path_buf();
        (dir, Installation { pkg, path })
    }

    #[test]
    fn pkgx_launcher_is_replaced_once() {
        let (dir, tool) = installed(
            "scons.org",
            &[
                ("bin/scons", "#!/usr/bin/env python\npyvenv_cfg_path = os.path.join(virtual_env, 'pyvenv.cfg')\n"),
                ("bin/other", "#!/bin/sh\necho hi\n"),
                ("venv/bin/scons", "#!/gone/python\n"),
                ("venv/lib/python3.11/site-packages/x.py", ""),
            ],
        );
        let script = dir.path().join("bin/scons");
        repair(&tool).unwrap();
        let text = fs::read_to_string(&script).unwrap();
        assert!(text.starts_with("#!/usr/bin/env python3.11\n") && !text.contains("pyvenv.cfg"), "{text}");
        assert_eq!(fs::metadata(&script).unwrap().permissions().mode() & 0o777, 0o755);
        assert_eq!(fs::read_to_string(dir.path().join("bin/other")).unwrap(), "#!/bin/sh\necho hi\n");

        // Repaired already: nothing is written, so a read-only cache is fine.
        let before = fs::metadata(&script).unwrap().modified().unwrap();
        repair(&tool).unwrap();
        assert_eq!(fs::metadata(&script).unwrap().modified().unwrap(), before);
        assert_eq!(fs::read_dir(dir.path().join("bin")).unwrap().count(), 2);
    }

    #[test]
    fn hg_keeps_the_python_its_modules_are_for() {
        let files = [("bin/hg", "#!/usr/bin/env python3\nimport os\n"), ("lib/python3.13/site-packages/x.py", "")];
        let (dir, hg) = installed("mercurial-scm.org", &files);
        repair(&hg).unwrap();
        let text = fs::read_to_string(dir.path().join("bin/hg")).unwrap();
        assert_eq!(text, "#!/usr/bin/env python3.13\nimport os\n");

        // Any other package's script is its own business.
        let (dir, other) = installed("example.com/tool", &files);
        repair(&other).unwrap();
        assert_eq!(fs::read_to_string(dir.path().join("bin/hg")).unwrap(), files[0].1);
    }

    /// The launcher really runs, from a read-only place and through a symlink.
    #[test]
    fn launcher_runs_the_tool_with_its_packages() {
        let Ok(out) = std::process::Command::new("python3").args(["-c", "import sys; print('python3.%d' % sys.version_info[1])"]).output() else { return };
        let python = String::from_utf8(out.stdout).unwrap().trim().to_string();
        let (dir, tool) = installed(
            "mesonbuild.com",
            &[
                ("bin/meson", "#!/usr/bin/env -S pkgx python@3.12\n'pyvenv.cfg'\n"),
                ("venv/bin/meson", "#!/gone/python\nimport sys\nfrom inside import name\nif __name__ == '__main__':\n    print(name, *sys.argv)\n"),
                (&format!("venv/lib/{python}/site-packages/inside.py"), "name = 'ok'\n"),
            ],
        );
        repair(&tool).unwrap();
        let script = dir.path().join("bin/meson");
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&script, &link).unwrap();
        let out = std::process::Command::new("python3").arg(&link).arg("a b").output().unwrap();
        let expected = format!("ok {} a b\n", script.canonicalize().unwrap().display());
        assert_eq!(String::from_utf8_lossy(&out.stdout), expected, "{}", String::from_utf8_lossy(&out.stderr));
    }
}
