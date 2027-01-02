//! Top-level resolution pipeline: parse a spec → resolve its alias → collect
//! companion packages → pick a version (cached, else best remote match) →
//! install → compose a runnable environment. [`resolve`] handles one spec;
//! [`resolve_multi`] does the same for several at once, deduplicating shared
//! dependencies and composing one unified environment (what `buckets run
//! node@20 python@3.11 -- ...` uses).

use anyhow::{bail, Context, Result};

use crate::cellar;
use crate::config::Config;
use crate::index::Index;
use crate::install;
use crate::inventory;
use crate::lang_install;
use crate::types::{Installation, Package, PackageReq, ResolvedEnvironment};

/// Resolve a single spec into a runnable environment.
///
/// Pipeline: parse → alias → resolve version → install → compose env
#[allow(dead_code)]
pub fn resolve(spec: &str, config: &Config, index: &Index) -> Result<ResolvedEnvironment> {
    resolve_multi(&[spec.to_string()], config, index)
}

/// Resolve multiple specs into a unified runnable environment.
///
/// Unlike single-package resolution, this:
/// 1. Resolves all specs + their companions, transitively (a companion
///    can itself have companions) and deduplicated across specs
/// 2. Installs all packages
/// 3. Composes a unified environment with all installations
pub fn resolve_multi(specs: &[String], config: &Config, index: &Index) -> Result<ResolvedEnvironment> {
    if specs.is_empty() {
        bail!("At least one spec is required");
    }

    // Phase 1: Parse + alias + collect companions, transitively.
    let all_reqs = collect_transitive_reqs(specs, index)?;
    for req in &all_reqs {
        check_available(config, index, &req.project)?;
    }

    // Phase 2: Resolve all packages to concrete versions. A project can be
    // asked for more than once (see `collect_transitive_reqs`): it gets a
    // second version only when the first doesn't fit the later constraint.
    let mut packages: Vec<Package> = Vec::new();
    for req in &all_reqs {
        if satisfied(config, &packages, req) {
            continue;
        }
        let version = resolve_version(config, &req.project, &req.constraint)
            .with_context(|| format!("Failed to resolve version for '{}'", req.project))?;

        // Print resolution info
        if req.constraint == semver::VersionReq::STAR {
            eprintln!("✓ resolved {}@latest → v{version}", req.project);
        } else {
            eprintln!("�� resolved {}@{} → v{version}", req.project, req.constraint);
        }

        packages.push(Package {
            project: req.project.clone(),
            version,
        });
    }

    // Phase 3: Install all packages (parallel if multiple)
    let installations = install_all(config, &packages)?;

    // Phase 4: Compose unified environment
    let env = crate::env::compose_env(&installations);

    // The entry package is the first spec's resolved package
    let entry_project = index.resolve_alias(
        &PackageReq::parse(&specs[0])
            .context("Failed to re-parse first spec")?
            .project
    ).to_string();

    let entry_pkg = packages.iter()
        .find(|p| p.project == entry_project)
        .cloned()
        .unwrap_or_else(|| packages[0].clone());

    Ok(ResolvedEnvironment {
        installations,
        env,
        entry: entry_pkg,
        all_packages: packages,
    })
}

/// Stop with the reason for a well-known tool that buckets can't provide,
/// instead of a 404. A pantry override can still provide it.
fn check_available(config: &Config, index: &Index, project: &str) -> Result<()> {
    match index.unavailable(project) {
        Some(reason) if !config.pantry_overrides.contains_key(project) => {
            bail!("'{project}' isn't available in buckets: {reason}")
        }
        _ => Ok(()),
    }
}

/// Whether `packages` already holds a version of `req`'s project that fits. A
/// pantry override is one directory, so it always does.
fn satisfied(config: &Config, packages: &[Package], req: &PackageReq) -> bool {
    packages.iter().any(|p| {
        p.project == req.project
            && (req.constraint.matches(&p.version) || config.pantry_overrides.contains_key(&p.project))
    })
}

/// Parse `specs`, alias-resolve each, and expand companions TRANSITIVELY —
/// a companion can itself have companions (e.g. rust's `cargo` companion
/// itself needs `openssl@^1.1`). The specs come first, in the order given, so
/// their programs win on PATH over ones that are only companions.
///
/// Each spec's companions are collected as if it were alone, because tools
/// link different versions of one library: node needs icu 73 and mysql icu 71.
/// `node mysql` then lists both, and both are installed side by side (the
/// library names carry the version). Within one spec the first to name a
/// project decides: php, which needs postgresql for libpq alone, doesn't get
/// what only the postgresql server links.
fn collect_transitive_reqs(specs: &[String], index: &Index) -> Result<Vec<PackageReq>> {
    let mut named: Vec<PackageReq> = Vec::new();
    for spec in specs {
        let mut req = PackageReq::parse(spec).with_context(|| format!("Failed to parse spec: {spec}"))?;
        req.project = index.resolve_alias(&req.project).to_string();
        if !named.iter().any(|r| r.project == req.project) {
            named.push(req);
        }
    }

    let mut all_reqs = named.clone();
    for req in &named {
        for companion in companions_of(&req.project, index)? {
            if !all_reqs.iter().any(|r| r.project == companion.project && r.constraint == companion.constraint) {
                all_reqs.push(companion);
            }
        }
    }
    Ok(all_reqs)
}

/// Every companion `project` needs, breadth-first. The first parent to name a
/// companion decides its version, and may name two: pkgx built some versions of
/// php against icu 71 and others against 73. A project is expanded only once,
/// which also guards against a cycle in the index.
fn companions_of(project: &str, index: &Index) -> Result<Vec<PackageReq>> {
    let mut found: Vec<PackageReq> = Vec::new();
    let mut worklist = std::collections::VecDeque::from([project.to_string()]);
    while let Some(parent) = worklist.pop_front() {
        let decided: Vec<String> = found.iter().map(|r| r.project.clone()).collect();
        // Companion entries are full specs ("openssl@^1.1", not bare
        // "openssl") so a companion can pin an exact version range — some
        // packages dynamically link a SPECIFIC major of a shared companion
        // (e.g. node needs openssl 1.1's libcrypto.so.1.1, not the latest
        // 3.x's libcrypto.so.3), so defaulting to STAR/latest here would
        // silently install a version that doesn't satisfy the actual
        // runtime dependency.
        for companion in index.companions(&parent) {
            let mut req = PackageReq::parse(companion)
                .with_context(|| format!("Failed to parse companion spec: {companion}"))?;
            req.project = index.resolve_alias(&req.project).to_string();
            if req.project == project || decided.contains(&req.project) {
                continue;
            }
            if !found.iter().any(|r| r.project == req.project) {
                worklist.push_back(req.project.clone());
            }
            found.push(req);
        }
    }
    Ok(found)
}

/// Install a list of packages, caching already-installed ones.
fn install_all(config: &Config, packages: &[Package]) -> Result<Vec<Installation>> {
    let mut installations = Vec::with_capacity(packages.len());
    let mut to_install: Vec<Package> = Vec::new();

    for pkg in packages {
        if cellar::is_installed(config, &pkg.project, &pkg.version)
            && !lang_install::built_for_other_python(config, pkg, packages)
        {
            installations.push(cellar::get_installation(config, pkg));
        } else {
            to_install.push(pkg.clone());
        }
    }

    // Install remaining packages in parallel
    if !to_install.is_empty() {
        eprintln!("↓ installing {} package(s)...", to_install.len());
        let new_installs = install::install_multi_with(config, &to_install, &installations)?;
        installations.extend(new_installs);
    }

    for installation in &installations {
        crate::launcher::repair(installation)?;
    }

    // Preserve original order
    installations.sort_by_key(|i| {
        packages.iter().position(|p| p.project == i.pkg.project && p.version == i.pkg.version).unwrap_or(0)
    });

    Ok(installations)
}

/// Resolve the best matching version for a project: cache first, then remote.
fn resolve_version(config: &Config, project: &str, constraint: &semver::VersionReq) -> Result<semver::Version> {
    // 1. Check local cache for a matching version
    if let Some(cached) = cellar::best_installed(config, project, constraint) {
        return Ok(cached);
    }

    // 2. If constraint is STAR (`*` or `latest`), get the latest remote version
    if constraint == &semver::VersionReq::STAR || constraint.to_string() == "*" {
        match inventory::latest_version(config, project)? {
            Some(v) => return Ok(v),
            None => bail!(
                "No versions found for '{}' on dist server ({})",
                project, config.dist_url
            ),
        }
    }

    // 3. Find best remote match
    match inventory::best_match(config, project, constraint)? {
        Some(v) => Ok(v),
        None => {
            let available = match inventory::list_remote_versions(config, project) {
                Ok(list) => {
                    let mut strs: Vec<String> = list.iter().map(|v| v.to_string()).collect();
                    strs.truncate(10);
                    if strs.is_empty() {
                        "none".to_string()
                    } else {
                        strs.join(", ")
                    }
                }
                Err(_) => "unknown".to_string(),
            };
            bail!(
                "No version of '{}' matches constraint '{}' on dist server.\n\
                 Available versions: {}",
                project, constraint, available
            )
        }
    }
}

/// Show info about what a spec would resolve to (without installing).
pub fn info(spec: &str, config: &Config, index: &Index) -> Result<()> {
    let req = PackageReq::parse(spec)
        .with_context(|| format!("Failed to parse spec: {spec}"))?;
    let project = index.resolve_alias(&req.project);

    println!("spec:        {spec}");
    println!("project:     {project}");
    println!("constraint:  {}", req.constraint);

    // Check cache
    let cached = cellar::best_installed(config, project, &req.constraint);
    println!("cached:      {}", cached.as_ref().map(|v| v.to_string()).unwrap_or_else(|| "none".into()));

    // Check remote
    let remote = check_available(config, index, project)
        .and_then(|()| inventory::best_match(config, project, &req.constraint));
    match remote {
        Ok(Some(v)) => println!("remote:      v{v}"),
        Ok(None) => println!("remote:      no match"),
        Err(e) => println!("remote:      error — {e}"),
    }

    // Show companions
    let companions = index.companions(project);
    if !companions.is_empty() {
        println!("companions:  {}", companions.join(", "));
    }

    // Show binaries provided
    let index_bins = index.provides(project);
    if !index_bins.is_empty() {
        println!("provides:    {}", index_bins.join(", "));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression test for a real bug: "rust" -> companion "rust-lang.org/
    /// cargo" -> companion "openssl@^1.1" is a TWO-level chain. The
    /// original single-pass companion loop only expanded one level, so
    /// `buckets build` on a real Rust project resolved rustc+cargo but
    /// silently dropped openssl — cargo then failed at runtime with
    /// "libssl.so.1.1: cannot open shared object file".
    #[test]
    fn transitive_companion_of_companion_is_included() {
        let index = Index::builtin();
        let reqs = collect_transitive_reqs(&["rust".to_string()], &index).unwrap();
        let projects: Vec<&str> = reqs.iter().map(|r| r.project.as_str()).collect();
        assert!(projects.contains(&"rust-lang.org"), "{projects:?}");
        assert!(projects.contains(&"rust-lang.org/cargo"), "{projects:?}");
        assert!(projects.contains(&"openssl.org"), "{projects:?}");
    }

    /// node -> openssl/icu4c (one level) still works after the rewrite.
    #[test]
    fn single_level_companions_still_included() {
        let index = Index::builtin();
        let reqs = collect_transitive_reqs(&["node".to_string()], &index).unwrap();
        let projects: Vec<&str> = reqs.iter().map(|r| r.project.as_str()).collect();
        assert!(projects.contains(&"nodejs.org"), "{projects:?}");
        assert!(projects.contains(&"openssl.org"), "{projects:?}");
        assert!(projects.contains(&"unicode.org"), "{projects:?}");
    }

    /// A name pkgx doesn't have gets the reason, unless an override provides it.
    #[test]
    fn unavailable_tools_say_why() {
        let index = Index::builtin();
        let mut config = Config::default();
        let e = resolve_multi(&["less".to_string()], &config, &index).unwrap_err().to_string();
        assert!(e.contains("'less' isn't available") && e.contains("no package"), "{e}");
        let ovr = crate::config::PantryOverride { path: "/x".into(), version: None, provides: None };
        config.pantry_overrides = [("less".to_string(), ovr)].into();
        assert!(check_available(&config, &index, "less").is_ok());
    }

    /// A project pulled in as a companion from two different top-level
    /// specs (or two branches of the companion graph) is only queued once.
    #[test]
    fn shared_companion_deduplicated() {
        let index = Index::builtin();
        // Both "rust" (via cargo) and "curl" need openssl ^1.1.
        let reqs = collect_transitive_reqs(&["rust".to_string(), "curl".to_string()], &index).unwrap();
        let openssl_count = reqs.iter().filter(|r| r.project == "openssl.org").count();
        assert_eq!(openssl_count, 1, "{reqs:?}");
    }

    /// node links icu 73 and mysql icu 71, so a bucket with both gets each
    /// one's, in either order. What each pins stays what it is alone.
    #[test]
    fn two_tools_each_get_the_library_version_they_link() {
        let index = Index::builtin();
        let icu = |specs: &[&str]| {
            let specs: Vec<String> = specs.iter().map(|s| s.to_string()).collect();
            let reqs = collect_transitive_reqs(&specs, &index).unwrap();
            reqs.iter().filter(|r| r.project == "unicode.org").map(|r| r.constraint.to_string()).collect::<Vec<_>>()
        };
        let (node, mysql) = (icu(&["node"]), icu(&["mysql"]));
        assert_eq!((node.as_slice(), mysql.as_slice()), (["^73".to_string()].as_slice(), ["^71".to_string()].as_slice()));
        assert_eq!(icu(&["node", "mysql"]), ["^73", "^71"]);
        assert_eq!(icu(&["mysql", "node"]), ["^71", "^73"]);
        assert_eq!(icu(&["php"]), ["^71", "^73"], "php's builds differ");
    }

    /// `python@3.12 yarn node@20`: what the user names comes first, and a
    /// companion that fits it adds nothing.
    #[test]
    fn named_versions_win_over_companions() {
        let index = Index::builtin();
        let specs = ["yarn", "scons", "node@20", "python@3.12"].map(String::from);
        let reqs = collect_transitive_reqs(&specs, &index).unwrap();
        let first: Vec<&str> = reqs.iter().take(4).map(|r| r.project.as_str()).collect();
        assert_eq!(first, ["yarnpkg.com", "scons.org", "nodejs.org", "python.org"]);

        let config = Config::default();
        let have = |project: &str, major, minor| Package { project: project.into(), version: semver::Version::new(major, minor, 1) };
        let packages = [have("nodejs.org", 20, 1), have("python.org", 3, 12)];
        let left: Vec<String> = reqs
            .iter()
            .filter(|r| ["nodejs.org", "python.org"].contains(&r.project.as_str()) && !satisfied(&config, &packages, r))
            .map(|r| format!("{}@{}", r.project, r.constraint))
            .collect();
        assert_eq!(left, ["python.org@~3.11"], "scons needs its own Python, yarn is fine with node 20");
    }

    #[test]
    fn no_companions_is_just_the_spec_itself() {
        let index = Index::builtin();
        // "deno" — a project with an empty companions table (python.org
        // gained an openssl companion in BUCKETS-8, so it no longer
        // illustrates the no-companion case).
        let reqs = collect_transitive_reqs(&["deno".to_string()], &index).unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].project, "deno.land");
    }

    /// BUCKETS-8: the python.org bottle's `_ssl`/`_hashlib` extension
    /// modules dynamically link OpenSSL 1.1 (verified via `ldd` against a
    /// real v3.15.0 bottle — libssl.so.1.1/libcrypto.so.1.1 "not found"
    /// without it; the same gap node hit). A python-only bucket must pull
    /// `openssl.org@^1.1` as a companion, or `import ssl` dies with
    /// `ImportError: libssl.so.1.1`.
    #[test]
    fn python_only_bucket_pulls_openssl_companion() {
        let index = Index::builtin();
        let reqs = collect_transitive_reqs(&["python@3.11".to_string()], &index).unwrap();
        let openssl = reqs
            .iter()
            .find(|r| r.project == "openssl.org")
            .expect("python.org must resolve openssl.org as a companion");
        // Pinned ^1.1, not bare latest: openssl 3.x ships .so.3, not .so.1.1
        // (same reasoning as the nodejs.org companion).
        assert_eq!(openssl.constraint.to_string(), "^1.1");
    }

    /// BUCKETS-19: _curses (libtinfow.so.6), _decimal (libmpdec.so.3) and
    /// _tkinter (libtk8.6.so + libtcl8.6.so, then X11 + zlib) resolve in a
    /// python-only bucket, each pinned to the major that ships the soname.
    #[test]
    fn python_only_bucket_pulls_curses_decimal_tk_companions() {
        let index = Index::builtin();
        let reqs = collect_transitive_reqs(&["python@3.11".to_string()], &index).unwrap();
        for (project, constraint) in [
            ("invisible-island.net/ncurses", "^6"),
            ("bytereef.org/mpdecimal", "^2.5"),
            ("tcl-lang.org", "~8.6"),
            ("x.org/x11", "^1"),
            ("x.org/xcb", "^1"),
            ("x.org/xau", "^1"),
            ("x.org/xdmcp", "^1"),
            ("zlib.net", "^1"),
        ] {
            let r = reqs
                .iter()
                .find(|r| r.project == project)
                .unwrap_or_else(|| panic!("python.org must resolve {project} as a companion"));
            assert_eq!(r.constraint.to_string(), constraint, "{project}");
        }
    }

    #[test]
    fn test_resolve_version_constraint_mismatch() {
        let config = Config::default();
        let req = semver::VersionReq::parse("^99.0").unwrap();
        let err = resolve_version(&config, "python.org", &req).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("No version of 'python.org' matches constraint '^99.0'"));
        assert!(msg.contains("Available versions:"));
    }
}
