//! Bottle download + extraction: fetch a `.tar.xz` bottle from the dist
//! server, check it against the server's `.sha256sum`, decompress it into a
//! temp directory, then atomically rename it into the cache (crash-safe — a killed download never leaves a
//! half-extracted directory `is_installed` would mistake for complete).

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::fs;

use crate::cellar;
use crate::config::Config;
use crate::types::{dist_version_string, Installation, Package};

fn read_package_json_bin(source_dir: &Path) -> Option<Vec<(String, String)>> {
    let pkg_json = source_dir.join("package.json");
    let text = std::fs::read_to_string(pkg_json).ok()?;
    let val: serde_json::Value = serde_json::from_str(&text).ok()?;
    let bin = val.get("bin")?;
    if let Some(s) = bin.as_str() {
        let name = val.get("name")?.as_str()?.to_string();
        return Some(vec![(name, s.to_string())]);
    }
    if let Some(obj) = bin.as_object() {
        let mut res = Vec::new();
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                res.push((k.clone(), s.to_string()));
            }
        }
        return Some(res);
    }
    None
}

fn install_local_dir(
    config: &Config,
    pkg: &Package,
    source_dir: &Path,
    provides: Option<&[String]>,
) -> Result<Installation> {
    let version_str = dist_version_string(&pkg.version);
    let target_dir = config.version_dir(&pkg.project, &version_str);

    eprintln!("▶ building local source path: {}", source_dir.display());

    let plan = crate::project::detect(source_dir).ok();

    // Resolve build toolchain if build system is detected
    let resolved = if let Some(ref p) = plan {
        crate::resolve::resolve_multi(&p.toolchain_specs, config, &crate::index::Index::builtin())
            .ok()
    } else {
        None
    };

    // Create the target cellar directory structures
    let bin_dir = target_dir.join("bin");
    if target_dir.exists() {
        fs::remove_dir_all(&target_dir)?;
    }
    fs::create_dir_all(&bin_dir)?;

    if let Some(resolved) = resolved {
        if source_dir.join("Cargo.toml").exists() {
            eprintln!("↓ compiling cargo project via path...");
            let mut cmd = std::process::Command::new("cargo");
            cmd.arg("install")
                .arg("--path")
                .arg(source_dir)
                .arg("--root")
                .arg(&target_dir)
                .arg("--force");
            for (key, value) in &resolved.env {
                cmd.env(key, value);
            }
            let status = cmd.status()?;
            if !status.success() {
                anyhow::bail!("cargo install failed for {}", source_dir.display());
            }
        } else if source_dir.join("go.mod").exists() {
            eprintln!("↓ compiling go project via path...");
            let bin_name = source_dir.file_name().unwrap().to_string_lossy().to_string();
            let mut cmd = std::process::Command::new("go");
            cmd.arg("build")
                .arg("-o")
                .arg(bin_dir.join(&bin_name))
                .arg(".")
                .current_dir(source_dir);
            for (key, value) in &resolved.env {
                cmd.env(key, value);
            }
            let status = cmd.status()?;
            if !status.success() {
                anyhow::bail!("go build failed for {}", source_dir.display());
            }
        } else if let Some(ref p) = plan {
            if !p.build_cmd.is_empty() {
                let (program, args) = p.build_cmd.split_first().context("empty build command")?;
                eprintln!("↓ running build command: {}", p.build_cmd.join(" "));
                let mut cmd = std::process::Command::new(program);
                cmd.args(args).current_dir(source_dir);
                for (key, value) in &resolved.env {
                    cmd.env(key, value);
                }
                let status = cmd.status()?;
                if !status.success() {
                    anyhow::bail!("Build command failed for {}", source_dir.display());
                }
            }
        }
    }

    // Symlink or wrap binaries/scripts
    if let Some(explicit_provides) = provides {
        for bin_name in explicit_provides {
            let src_in_bin = source_dir.join("bin").join(bin_name);
            let src_in_root = source_dir.join(bin_name);
            let src_file = if src_in_bin.exists() {
                src_in_bin
            } else if src_in_root.exists() {
                src_in_root
            } else {
                continue;
            };
            let dest = bin_dir.join(bin_name);
            if dest.exists() || dest.is_symlink() {
                let _ = fs::remove_file(&dest);
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(&src_file, &dest)?;
        }
    } else if source_dir.join("bin").exists() {
        for entry in fs::read_dir(source_dir.join("bin"))? {
            let entry = entry?;
            let name = entry.file_name();
            let dest = bin_dir.join(name);
            if dest.exists() || dest.is_symlink() {
                let _ = fs::remove_file(&dest);
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(entry.path(), dest)?;
        }
    } else if source_dir.join("package.json").exists() {
        if let Some(bins) = read_package_json_bin(source_dir) {
            for (name, rel_path) in bins {
                let src_file = source_dir.join(rel_path);
                let dest = bin_dir.join(name);
                if dest.exists() || dest.is_symlink() {
                    let _ = fs::remove_file(&dest);
                }
                let wrapper_content = format!(
                    "#!/usr/bin/env node\nrequire('{}');\n",
                    src_file.to_string_lossy()
                );
                fs::write(&dest, wrapper_content)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&dest, fs::Permissions::from_mode(0o755))?;
                }
            }
        }
    }

    cellar::update_version_symlinks(config, &pkg.project, &pkg.version)?;
    eprintln!("✓ successfully built local path {} → v{}", pkg.project, version_str);

    Ok(Installation {
        pkg: pkg.clone(),
        path: target_dir,
    })
}

fn install_path(config: &Config, pkg: &Package) -> Result<Installation> {
    let source_path_str = pkg.project.strip_prefix("path:")
        .context("Missing path: prefix")?;
    let source_dir = PathBuf::from(source_path_str).canonicalize()
        .with_context(|| format!("Local path does not exist: {source_path_str}"))?;
    install_local_dir(config, pkg, &source_dir, None)
}

fn install_pantry_override(
    config: &Config,
    pkg: &Package,
    ovr: &crate::config::PantryOverride,
) -> Result<Installation> {
    let source_dir = PathBuf::from(&ovr.path).canonicalize()
        .with_context(|| format!("Pantry override path does not exist: {}", ovr.path))?;
    install_local_dir(config, pkg, &source_dir, ovr.provides.as_deref())
}

fn install_cargo(config: &Config, pkg: &Package) -> Result<Installation> {
    let version_str = dist_version_string(&pkg.version);
    let target_dir = config.version_dir(&pkg.project, &version_str);
    let crate_name = pkg.project.strip_prefix("cargo:")
        .context("Missing cargo: prefix")?;

    eprintln!("↓ compiling cargo package {crate_name} v{version_str}...");

    let status = std::process::Command::new("cargo")
        .arg("install")
        .arg(crate_name)
        .arg("--version")
        .arg(&version_str)
        .arg("--root")
        .arg(&target_dir)
        .status()
        .context("Failed to run 'cargo install'. Is cargo installed on the host?")?;

    if !status.success() {
        bail!("'cargo install' failed for {crate_name} v{version_str}");
    }

    // Create version symlinks (v*, v<major>, v<major.minor>)
    cellar::update_version_symlinks(config, &pkg.project, &pkg.version)?;

    eprintln!("✓ cached cargo package {} v{}", pkg.project, version_str);

    Ok(Installation {
        pkg: pkg.clone(),
        path: target_dir,
    })
}

fn which_bin(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|paths| {
        for dir in std::env::split_paths(&paths) {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
        None
    })
}

fn write_installed_marker(target_dir: &Path, source: &str, name: &str, version: &str) -> Result<()> {
    fs::write(
        target_dir.join(cellar::INSTALLED_MARKER),
        format!("source={source}\npkg={name}\nver={version}\n"),
    )
    .with_context(|| format!("Failed to write install marker in {}", target_dir.display()))
}

/// Install a PyPI package via `uv pip install --target` (preferred) or
/// `python -m pip install --target`. Layout matches Flame's historical
/// lang cellar so a later flame thin-adapter can bind the same tree.
fn install_pypi(config: &Config, pkg: &Package) -> Result<Installation> {
    let version_str = dist_version_string(&pkg.version);
    let target_dir = config.version_dir(&pkg.project, &version_str);
    let name = pkg
        .project
        .strip_prefix("pypi:")
        .context("Missing pypi: prefix")?;

    eprintln!("↓ installing pypi package {name}=={version_str}...");

    if target_dir.exists() {
        fs::remove_dir_all(&target_dir)
            .with_context(|| format!("Failed to clean {}", target_dir.display()))?;
    }
    fs::create_dir_all(&target_dir)
        .with_context(|| format!("Failed to create {}", target_dir.display()))?;

    let requirement = format!("{name}=={version_str}");
    pypi_install_target(&requirement, &target_dir)?;
    write_installed_marker(&target_dir, "pypi", name, &version_str)?;
    cellar::update_version_symlinks(config, &pkg.project, &pkg.version)?;

    eprintln!("✓ cached pypi package {} v{}", pkg.project, version_str);
    Ok(Installation {
        pkg: pkg.clone(),
        path: target_dir,
    })
}

fn pypi_install_target(requirement: &str, target: &Path) -> Result<()> {
    if which_bin("uv").is_some() {
        let status = std::process::Command::new("uv")
            .args(["pip", "install", "--target"])
            .arg(target)
            .arg("--python")
            .arg("python3")
            .arg(requirement)
            .status()
            .context("Failed to spawn uv")?;
        if status.success() {
            return Ok(());
        }
        bail!("uv pip install exited {status}");
    }

    let py = if which_bin("python3").is_some() {
        "python3"
    } else if which_bin("python").is_some() {
        "python"
    } else {
        bail!("need `uv` or `python3`/`pip` on PATH for pypi: packages");
    };
    let status = std::process::Command::new(py)
        .args(["-m", "pip", "install", "--target"])
        .arg(target)
        .arg(requirement)
        .status()
        .with_context(|| format!("Failed to spawn {py} -m pip"))?;
    if status.success() {
        Ok(())
    } else {
        bail!("pip install exited {status}");
    }
}

/// Install an npm package via `npm install --prefix`.
fn install_npm(config: &Config, pkg: &Package) -> Result<Installation> {
    let version_str = dist_version_string(&pkg.version);
    let target_dir = config.version_dir(&pkg.project, &version_str);
    let name = pkg
        .project
        .strip_prefix("npm:")
        .context("Missing npm: prefix")?;

    if which_bin("npm").is_none() {
        bail!("npm not on PATH — required for npm: packages");
    }

    eprintln!("↓ installing npm package {name}@{version_str}...");

    if target_dir.exists() {
        fs::remove_dir_all(&target_dir)
            .with_context(|| format!("Failed to clean {}", target_dir.display()))?;
    }
    fs::create_dir_all(&target_dir)
        .with_context(|| format!("Failed to create {}", target_dir.display()))?;

    let req = format!("{name}@{version_str}");
    let status = std::process::Command::new("npm")
        .args(["install", "--prefix"])
        .arg(&target_dir)
        .arg(&req)
        .status()
        .context("Failed to spawn npm")?;
    if !status.success() {
        bail!("npm install exited {status}");
    }

    write_installed_marker(&target_dir, "npm", name, &version_str)?;
    cellar::update_version_symlinks(config, &pkg.project, &pkg.version)?;

    eprintln!("✓ cached npm package {} v{}", pkg.project, version_str);
    Ok(Installation {
        pkg: pkg.clone(),
        path: target_dir,
    })
}

fn map_download_ureq_error(err: ureq::Error, url: &str, project: &str) -> anyhow::Error {
    match err {
        ureq::Error::Status(404, _) => {
            anyhow::anyhow!(
                "Bottle for package '{}' not found (HTTP 404 at {})",
                project, url
            )
        }
        ureq::Error::Status(code, _) => {
            anyhow::anyhow!(
                "Failed to download bottle for package '{}' (HTTP {} at {})",
                project, code, url
            )
        }
        ureq::Error::Transport(transport) => {
            anyhow::anyhow!(
                "Network connection failed while downloading bottle for package '{}' (Error: {:?})\n\
                 Please check your internet connection.",
                project, transport.kind()
            )
        }
    }
}

/// Set to `1` to install a bottle whose checksum file the server doesn't have,
/// e.g. from a private mirror. A bottle that doesn't match its checksum is
/// refused either way.
pub const ALLOW_UNVERIFIED_ENV: &str = "BUCKETS_ALLOW_UNVERIFIED";

/// The sha256 (lowercase hex) that the server publishes for the bottle at
/// `url`, or `None` when it has no checksum file. S3-style servers answer 403
/// for a missing file.
fn published_sha256(url: &str) -> Result<Option<String>> {
    use std::io::Read;
    let url = format!("{url}.sha256sum");
    let response = match ureq::get(&url).call() {
        Ok(res) => res,
        Err(ureq::Error::Status(403 | 404, _)) => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("Failed to fetch the checksum {url}")),
    };
    let mut text = String::new();
    response
        .into_reader()
        .take(4096)
        .read_to_string(&mut text)
        .with_context(|| format!("Failed to read the checksum {url}"))?;
    parse_sha256sum(&text)
        .map(Some)
        .with_context(|| format!("{url} does not hold a sha256 checksum"))
}

/// `<64 hex digits>`, alone or followed by a file name as `sha256sum` prints it.
fn parse_sha256sum(text: &str) -> Option<String> {
    let hash = text.split_whitespace().next()?;
    (hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hash.to_ascii_lowercase())
}

/// Copy `from` into `to` and return the sha256 of what was copied.
fn copy_hashed(mut from: impl std::io::Read, to: &mut impl std::io::Write) -> std::io::Result<String> {
    let mut hasher = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = from.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        to.write_all(&buf[..n])?;
    }
    Ok(hasher.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect())
}

/// Download the bottle at `url` into a temporary file in `dir` and check it
/// against the checksum the server publishes. Nothing is unpacked before that.
///
/// This catches a damaged or cut-off download. It can't catch a server that
/// was taken over, since the checksum comes from the same place.
fn download_verified(url: &str, project: &str, dir: &Path, allow_unverified: bool) -> Result<fs::File> {
    use std::io::Seek;
    let response = ureq::get(url).call().map_err(|e| map_download_ureq_error(e, url, project))?;
    let expected = published_sha256(url)?;
    if expected.is_none() {
        if !allow_unverified {
            anyhow::bail!(
                "The server has no checksum for '{project}' ({url}.sha256sum), so the download can't \
                 be verified. Set {ALLOW_UNVERIFIED_ENV}=1 to install it anyway."
            );
        }
        eprintln!("⚠ no checksum for {project} — installing it unverified ({ALLOW_UNVERIFIED_ENV}=1)");
    }

    let mut file = tempfile::tempfile_in(dir).context("Failed to create a temp file for the download")?;
    let actual = copy_hashed(response.into_reader(), &mut file)
        .with_context(|| format!("Download of {url} was interrupted"))?;
    if let Some(expected) = expected {
        if actual != expected {
            anyhow::bail!(
                "Checksum mismatch for '{project}' ({url}): the server lists sha256 {expected}, the \
                 download has {actual}. Nothing was installed. Try again; if it stays, don't trust \
                 this download."
            );
        }
    }
    file.rewind()?;
    Ok(file)
}

/// Install a package: download, verify, extract, and cache it.
///
/// Returns the `Installation` pointing to the cached directory.
/// Uses a temp dir + atomic rename pattern for crash safety.
pub fn install(config: &Config, pkg: &Package) -> Result<Installation> {
    if let Some(ovr) = config.pantry_overrides.get(&pkg.project) {
        return install_pantry_override(config, pkg, ovr);
    }
    if pkg.project.starts_with("path:") {
        return install_path(config, pkg);
    }
    if pkg.project.starts_with("cargo:") {
        return install_cargo(config, pkg);
    }
    if pkg.project.starts_with("pypi:") {
        return install_pypi(config, pkg);
    }
    if pkg.project.starts_with("npm:") {
        return install_npm(config, pkg);
    }
    let version_str = dist_version_string(&pkg.version);
    let project_dir = config.project_dir(&pkg.project);
    let target_dir = config.version_dir(&pkg.project, &version_str);

    // Fast path: already installed
    if target_dir.join("bin").exists() {
        // Still update symlinks in case they're stale
        cellar::update_version_symlinks(config, &pkg.project, &pkg.version)?;
        return Ok(Installation {
            pkg: pkg.clone(),
            path: target_dir,
        });
    }

    // Ensure project directory exists
    fs::create_dir_all(&project_dir)
        .with_context(|| format!("Failed to create cache dir: {}", project_dir.display()))?;

    // Acquire exclusive write lock on this version's lock file
    let lock_path = project_dir.join(format!(".install-v{version_str}.lock"));
    let lock_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("Failed to open lock file: {}", lock_path.display()))?;

    let mut lock = fd_lock::RwLock::new(lock_file);
    let _guard = lock.write().with_context(|| format!("Failed to acquire write lock on: {}", lock_path.display()))?;

    // Double-check under lock
    if target_dir.join("bin").exists() {
        cellar::update_version_symlinks(config, &pkg.project, &pkg.version)?;
        return Ok(Installation {
            pkg: pkg.clone(),
            path: target_dir,
        });
    }

    // Download the bottle
    let url = config.bottle_url(&pkg.project, &version_str);
    eprintln!("↓ fetching {url}");

    let allow_unverified = std::env::var(ALLOW_UNVERIFIED_ENV).is_ok_and(|v| v == "1");
    let bottle = download_verified(&url, &pkg.project, &project_dir, allow_unverified)?;

    // Stream decompression: XZ → tar → extract to temp dir
    let tempdir = tempfile::tempdir_in(&project_dir)
        .context("Failed to create temp directory for extraction")?;

    let xz_decoder = xz2::read::XzDecoder::new(bottle);
    let mut archive = tar::Archive::new(xz_decoder);

    archive.unpack(tempdir.path())
        .with_context(|| format!("Failed to extract bottle for {url}"))?;

    place_extracted_bottle(tempdir.path(), &pkg.project, &version_str, &target_dir)?;

    // Create version symlinks (v*, v<major>, v<major.minor>)
    cellar::update_version_symlinks(config, &pkg.project, &pkg.version)?;

    eprintln!("��� cached {} v{}", pkg.project, version_str);

    Ok(Installation {
        pkg: pkg.clone(),
        path: target_dir,
    })
}

/// Install multiple packages concurrently using a thread pool.
///
/// Returns installations in the same order as the input packages.
pub fn install_multi(config: &Config, packages: &[Package]) -> Result<Vec<Installation>> {
    if packages.is_empty() {
        return Ok(Vec::new());
    }

    // Use std::thread::scope for safe concurrent downloads
    let results = std::thread::scope(|s| {
        let mut handles = Vec::with_capacity(packages.len());
        for pkg in packages {
            let config_ref = &*config;
            handles.push(s.spawn(move || {
                install(config_ref, pkg)
            }));
        }
        handles.into_iter().map(|h| h.join().expect("thread panicked")).collect::<Vec<_>>()
    });

    // Collect results, returning first error if any
    let mut installations = Vec::with_capacity(packages.len());
    for result in results {
        installations.push(result?);
    }

    Ok(installations)
}

/// Find the actual root of the extracted content.
/// pkgx bottles have `{project}/v{version}/bin/...` structure,
/// so we need to descend into that to find the real content root.
fn find_extraction_root(temp_dir: &Path, project: &str, version: &str) -> PathBuf {
    let nested = temp_dir.join(project).join(format!("v{version}"));
    // The pkgx layout itself, with or without bin/: library-only bottles
    // (mpdecimal, x.org/*, zlib.net) have none (BUCKETS-19).
    if nested.is_dir() {
        return nested;
    }
    let nested2 = temp_dir.join(project);
    if nested2.join("bin").exists() {
        return nested2;
    }
    temp_dir.to_path_buf()
}

/// Move an unpacked bottle from `temp_dir` into `target_dir`.
pub(crate) fn place_extracted_bottle(temp_dir: &Path, project: &str, version: &str, target_dir: &Path) -> Result<()> {
    let extracted_root = find_extraction_root(temp_dir, project, version);
    if target_dir.exists() {
        fs::remove_dir_all(target_dir)?;
    }
    if extracted_root != temp_dir {
        rename_contents(&extracted_root, target_dir)?;
    } else {
        fs::rename(&extracted_root, target_dir)?;
    }
    // Mark it installed: `cellar::is_installed` otherwise keys on bin/,
    // which library-only bottles lack, so they would re-download every run.
    fs::write(target_dir.join(cellar::INSTALLED_MARKER), b"")
        .with_context(|| format!("Failed to mark {project} v{version} installed"))?;
    Ok(())
}

/// Rename contents of `src` into `dst`, creating dst if needed.
fn rename_contents(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let dest_path = dst.join(&name);
        if dest_path.exists() {
            fs::remove_dir_all(&dest_path).or_else(|_| fs::remove_file(&dest_path))?;
        }
        fs::rename(entry.path(), dest_path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pkgx bottle unpacks as `{project}/v{version}/...`. BUCKETS-19:
    /// library-only bottles (mpdecimal, x.org/*, zlib.net) have no `bin/`;
    /// they must land flat in the version dir (where RPATHs point) and
    /// count as installed, or every run nests and re-downloads them.
    fn fake_bottle(project: &str, version: &str, with_bin: bool) -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join(project).join(format!("v{version}"));
        fs::create_dir_all(root.join("lib")).unwrap();
        fs::write(root.join("lib/libmpdec.so.3"), b"elf").unwrap();
        if with_bin {
            fs::create_dir_all(root.join("bin")).unwrap();
        }
        t
    }

    #[test]
    fn library_only_bottle_lands_flat_and_counts_as_installed() {
        let unpacked = fake_bottle("bytereef.org/mpdecimal", "2.5.1", false);
        let cache = tempfile::tempdir().unwrap();
        let config = Config { cache_dir: cache.path().to_path_buf(), ..Config::default() };
        let target = config.version_dir("bytereef.org/mpdecimal", "2.5.1");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        place_extracted_bottle(unpacked.path(), "bytereef.org/mpdecimal", "2.5.1", &target).unwrap();
        assert!(target.join("lib/libmpdec.so.3").is_file(), "library must sit at <version dir>/lib");
        assert!(!target.join("bytereef.org").exists(), "no nested project dir");
        let v = semver::Version::parse("2.5.1").unwrap();
        assert!(cellar::is_installed(&config, "bytereef.org/mpdecimal", &v), "library-only bottle must count as installed");
    }

    #[test]
    fn bottle_with_bin_still_lands_flat() {
        let unpacked = fake_bottle("tcl-lang.org", "8.6.18", true);
        let cache = tempfile::tempdir().unwrap();
        let config = Config { cache_dir: cache.path().to_path_buf(), ..Config::default() };
        let target = config.version_dir("tcl-lang.org", "8.6.18");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        place_extracted_bottle(unpacked.path(), "tcl-lang.org", "8.6.18", &target).unwrap();
        assert!(target.join("bin").is_dir() && target.join("lib/libmpdec.so.3").is_file());
        let v = semver::Version::parse("8.6.18").unwrap();
        assert!(cellar::is_installed(&config, "tcl-lang.org", &v));
    }

    #[test]
    fn test_install_path_cargo() {
        let tempdir = tempfile::tempdir().unwrap();
        let src_dir = tempdir.path().join("my-test-bin");
        fs::create_dir_all(src_dir.join("src")).unwrap();
        
        // Write Cargo.toml
        fs::write(
            src_dir.join("Cargo.toml"),
            r#"[package]
name = "my-test-bin"
version = "0.1.0"
edition = "2021"
"#
        ).unwrap();
        
        // Write main.rs
        fs::write(
            src_dir.join("src").join("main.rs"),
            r#"fn main() {
    println!("hello from local path!");
}
"#
        ).unwrap();
        
        let config = Config::default();
        let pkg = Package {
            project: format!("path:{}", src_dir.to_string_lossy()),
            version: semver::Version::new(0, 0, 0),
        };
        
        let inst = install(&config, &pkg).unwrap();
        let bin_path = inst.path.join("bin").join("my-test-bin");
        assert!(bin_path.exists());
        
        let output = std::process::Command::new(bin_path)
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(stdout.trim(), "hello from local path!");
    }

    #[test]
    fn test_process_concurrency_lock() {
        if std::env::var("BUCKETS_TEST_LOCK_CHILD").is_ok() {
            let lock_path = PathBuf::from(std::env::var("LOCK_FILE_PATH").unwrap());
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&lock_path)
                .unwrap();
            let mut lock = fd_lock::RwLock::new(file);
            let _guard = lock.write().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(150));
            return;
        }

        let tempdir = tempfile::tempdir().unwrap();
        let lock_path = tempdir.path().join("test.lock");

        // Spawn a child process using the same test binary
        let current_exe = std::env::current_exe().unwrap();
        let mut child = std::process::Command::new(current_exe)
            .arg("test_process_concurrency_lock") // run this test in child
            .env("BUCKETS_TEST_LOCK_CHILD", "1")
            .env("LOCK_FILE_PATH", &lock_path)
            .spawn()
            .unwrap();

        // Give the child a moment to start and acquire lock
        std::thread::sleep(std::time::Duration::from_millis(40));

        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        let mut lock = fd_lock::RwLock::new(file);

        let start = std::time::Instant::now();
        let _guard = lock.write().unwrap();
        let elapsed = start.elapsed();

        assert!(elapsed >= std::time::Duration::from_millis(80), "elapsed was {:?}", elapsed);
        child.wait().unwrap();
    }

    #[test]
    fn test_pantry_override_prebuilt() {
        let tempdir = tempfile::tempdir().unwrap();
        let src_dir = tempdir.path().join("my-custom-src");
        fs::create_dir_all(src_dir.join("bin")).unwrap();
        
        // Write a mock script inside bin/
        let script_path = src_dir.join("bin").join("my-test-tool");
        fs::write(
            &script_path,
            "#!/bin/sh\necho 'hello from pantry override!'\n"
        ).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();
        }

        // Setup Config manually with overrides
        let mut config = Config::default();
        let mut overrides = std::collections::HashMap::new();
        overrides.insert(
            "my-custom-override".to_string(),
            crate::config::PantryOverride {
                path: src_dir.to_string_lossy().to_string(),
                version: Some("2.3.4".to_string()),
                provides: Some(vec!["my-test-tool".to_string()]),
            }
        );
        config.pantry_overrides = overrides;

        // Resolve version
        let resolved_versions = crate::inventory::list_remote_versions(&config, "my-custom-override").unwrap();
        assert_eq!(resolved_versions, vec![semver::Version::new(2, 3, 4)]);

        // Install
        let pkg = Package {
            project: "my-custom-override".to_string(),
            version: semver::Version::new(2, 3, 4),
        };
        let inst = install(&config, &pkg).unwrap();
        
        // Assert symlink created
        let bin_path = inst.path.join("bin").join("my-test-tool");
        assert!(bin_path.exists());

        // Execute and verify
        let output = std::process::Command::new(bin_path)
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(stdout.trim(), "hello from pantry override!");
    }

    #[test]
    fn test_install_pypi_six() {
        if which_bin("uv").is_none() && which_bin("python3").is_none() {
            eprintln!("skip pypi install: no uv/python3");
            return;
        }
        let tempdir = tempfile::tempdir().unwrap();
        let config = Config {
            cache_dir: tempdir.path().to_path_buf(),
            ..Config::default()
        };

        let pkg = Package {
            project: "pypi:six".into(),
            version: semver::Version::new(1, 16, 0),
        };
        let inst = install(&config, &pkg).expect("install pypi:six");
        assert!(inst.path.join(cellar::INSTALLED_MARKER).is_file());
        assert!(
            cellar::is_installed(&config, "pypi:six", &pkg.version),
            "marker should count as installed"
        );
        // pip --target lays out the package module at the root
        assert!(
            inst.path.join("six.py").is_file() || inst.path.join("six").is_dir(),
            "expected six module under {}",
            inst.path.display()
        );

        let env = crate::env::compose_env(&[inst]);
        assert!(
            env.get("PYTHONPATH").is_some_and(|p| p.contains(tempdir.path().to_str().unwrap())),
            "PYTHONPATH should include cellar, got {:?}",
            env.get("PYTHONPATH")
        );
    }

    #[test]
    fn test_install_npm_is_number() {
        if which_bin("npm").is_none() {
            eprintln!("skip npm install: no npm");
            return;
        }
        let tempdir = tempfile::tempdir().unwrap();
        let config = Config {
            cache_dir: tempdir.path().to_path_buf(),
            ..Config::default()
        };

        let pkg = Package {
            project: "npm:is-number".into(),
            version: semver::Version::new(7, 0, 0),
        };
        let inst = install(&config, &pkg).expect("install npm:is-number");
        assert!(inst.path.join(cellar::INSTALLED_MARKER).is_file());
        assert!(inst.path.join("node_modules").join("is-number").is_dir());

        let env = crate::env::compose_env(&[inst]);
        assert!(
            env.get("NODE_PATH").is_some_and(|p| p.contains("node_modules")),
            "NODE_PATH should include node_modules, got {:?}",
            env.get("NODE_PATH")
        );
    }

    #[test]
    fn test_resolve_multi_pypi_and_npm() {
        if which_bin("uv").is_none() && which_bin("python3").is_none() {
            return;
        }
        if which_bin("npm").is_none() {
            return;
        }
        let tempdir = tempfile::tempdir().unwrap();
        let config = Config {
            cache_dir: tempdir.path().to_path_buf(),
            ..Config::default()
        };
        let index = crate::index::Index::builtin();

        let specs = vec!["pypi:six@1.16.0".into(), "npm:is-number@7.0.0".into()];
        let resolved = crate::resolve::resolve_multi(&specs, &config, &index)
            .expect("resolve_multi lang specs");
        assert_eq!(resolved.installations.len(), 2);
        assert!(resolved.env.contains_key("PYTHONPATH"));
        assert!(resolved.env.contains_key("NODE_PATH"));
    }

    #[test]
    fn sha256sum_files_parse() {
        let hex = "E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855";
        for text in [hex.to_string(), format!("{hex}\n"), format!("{hex}  v1.2.3.tar.xz\n")] {
            assert_eq!(parse_sha256sum(&text).as_deref(), Some(hex.to_lowercase().as_str()), "{text:?}");
        }
        for text in ["", "\n", "<html>not found</html>", &hex[1..], &format!("{hex}0"), &hex.replace('E', "g")] {
            assert_eq!(parse_sha256sum(text), None, "{text:?}");
        }
        assert_eq!(copy_hashed(&b""[..], &mut Vec::new()).unwrap(), hex.to_lowercase());
    }
}
