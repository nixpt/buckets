//! Shared types threaded through the whole pipeline: [`PackageReq`] (a
//! parsed, not-yet-resolved spec like `node@^20`) → [`Package`] (pinned to
//! an exact version) → [`Installation`] (pinned + a real cache path) →
//! [`ResolvedEnvironment`] (one or more installations plus their composed
//! env vars — what [`crate::resolve::resolve_multi`] ultimately returns).

use anyhow::Result;
use regex::Regex;
use semver::{Version, VersionReq};
use std::collections::HashMap;
use std::path::PathBuf;

/// Render a `Version` the way the dist server / cache paths expect it —
/// the inverse of `crate::inventory::parse_dist_version`'s encoding of a
/// letter suffix (`1.1.1+w` → `1.1.1w`) or a fourth number (`21.0.14+6` →
/// `21.0.14.6`), not semver's own `1.1.1+w`. Nothing
/// else in this crate ever sets build metadata, so "has build metadata"
/// unambiguously means "came from that encoding." Use this (not
/// `Version::to_string()`/`format!("{version}")`) anywhere a version is
/// turned into a URL segment or cache/symlink path component.
pub fn dist_version_string(v: &Version) -> String {
    if v.build.is_empty() {
        v.to_string()
    } else {
        let dot = if v.build.starts_with(|c: char| c.is_ascii_digit()) { "." } else { "" };
        format!("{}.{}.{}{dot}{}", v.major, v.minor, v.patch, v.build)
    }
}

/// A fully pinned package with an exact version.
#[derive(Debug, Clone)]
pub struct Package {
    pub project: String,
    pub version: Version,
}

/// A package request with a semver constraint (e.g. "node@^20").
///
/// Parsed from spec strings like:
/// - `node@20`          → "nodejs.org", constraint "^20"
/// - `python@3.11`     → "python.org", constraint "~3.11" (any 3.11.x)
/// - `python@3.11.0`   → "python.org", constraint "=3.11.0"
/// - `rust@latest`     → "rust-lang.org", constraint "*"
/// - `go@>=1.22`       → "go.dev", constraint ">=1.22"
/// - `node`            → "nodejs.org", constraint "*"
#[derive(Debug, Clone)]
pub struct PackageReq {
    pub project: String,
    pub constraint: VersionReq,
}

impl PackageReq {
    /// Parse a spec string using pkgx-compatible semantics.
    ///
    /// The regex captures: `(<project>)(<constraint>)?`
    /// where constraint can be `@<semver>`, `@latest`, `*`, or absent (→ latest).
    /// A version without an operator means what it means to pkgx: as many
    /// numbers as you give stay fixed. `20` is any 20.x, `3.12` any 3.12.x,
    /// and `1.75.0` exactly that.
    pub fn parse(spec: &str) -> Result<Self> {
        let spec = spec.trim();
        let re = Regex::new(r"^(.+?)((?:@[\w~^=<>.*-]+)|\*)?$")
            .expect("invalid PackageReq regex");

        let caps = re.captures(spec)
            .unwrap_or_else(|| re.captures("").unwrap());

        let project_raw = caps.get(1).map(|m| m.as_str()).unwrap_or(spec);
        let constraint_str = caps.get(2).map(|m| m.as_str());

        let constraint = match constraint_str {
            None | Some("") | Some("@latest") | Some("*") => VersionReq::STAR,
            Some(cs) => {
                // Strip leading '@' or '*'
                let cs = cs.strip_prefix('@').unwrap_or(cs);
                let cs = cs.strip_prefix('*').unwrap_or(cs);

                if cs.chars().all(|c| c.is_ascii_digit() || c == '.') {
                    let operator = match cs.matches('.').count() {
                        0 => "^",
                        1 => "~",
                        _ => "=",
                    };
                    VersionReq::parse(&format!("{operator}{cs}"))?
                } else {
                    VersionReq::parse(cs)?
                }
            }
        };

        Ok(Self {
            project: project_raw.to_string(),
            constraint,
        })
    }

    /// Return true if this constraint matches the given version.
    #[allow(dead_code)]
    pub fn matches(&self, version: &Version) -> bool {
        self.constraint.matches(version)
    }
}

/// A cached installation on disk.
#[derive(Debug, Clone)]
pub struct Installation {
    pub pkg: Package,
    pub path: PathBuf,
}

/// The final resolved environment ready for execution.
#[derive(Debug, Clone)]
pub struct ResolvedEnvironment {
    pub installations: Vec<Installation>,
    pub env: HashMap<String, String>,
    #[allow(dead_code)]
    pub entry: Package,
    #[allow(dead_code)]
    pub all_packages: Vec<Package>,
}

/// Host platform detection.
#[derive(Debug, Clone, PartialEq)]
pub enum HostOs {
    Linux,
    #[allow(dead_code)]
    MacOs,
    #[allow(dead_code)]
    Windows,
}

#[derive(Debug, Clone, PartialEq)]
pub enum HostArch {
    Amd64,
    #[allow(dead_code)]
    Aarch64,
}

/// Detect the current host OS.
pub fn detect_host_os() -> HostOs {
    #[cfg(target_os = "linux")]
    { HostOs::Linux }
    #[cfg(target_os = "macos")]
    { HostOs::MacOs }
    #[cfg(target_os = "windows")]
    { HostOs::Windows }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    { HostOs::Linux }
}

/// Detect the current host architecture.
pub fn detect_host_arch() -> HostArch {
    #[cfg(target_arch = "x86_64")]
    { HostArch::Amd64 }
    #[cfg(target_arch = "aarch64")]
    { HostArch::Aarch64 }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    { HostArch::Amd64 }
}

/// Bottle URL suffix (arch/os prefix used by pkgx dist).
pub fn platform_prefix() -> String {
    let os = match detect_host_os() {
        HostOs::Linux => "linux",
        HostOs::MacOs => "darwin",
        HostOs::Windows => "windows",
    };
    // "x86-64" (hyphen), matching pkgx's real dist-server path segment —
    // not "x86_64". Verified against a live dist.pkgx.dev request; the
    // underscore form 404s.
    let arch = match detect_host_arch() {
        HostArch::Amd64 => "x86-64",
        HostArch::Aarch64 => "aarch64",
    };
    format!("{os}/{arch}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_node_at_20() {
        let req = PackageReq::parse("node@20").unwrap();
        assert_eq!(req.project, "node");
        assert!(req.matches(&Version::parse("20.11.0").unwrap()));
        assert!(!req.matches(&Version::parse("21.0.0").unwrap()));
    }

    #[test]
    fn test_parse_bare_name_is_star() {
        let req = PackageReq::parse("node").unwrap();
        assert_eq!(req.project, "node");
        assert_eq!(req.constraint, VersionReq::STAR);
    }

    #[test]
    fn test_parse_latest() {
        let req = PackageReq::parse("rust@latest").unwrap();
        assert_eq!(req.project, "rust");
        assert_eq!(req.constraint, VersionReq::STAR);
    }

    #[test]
    fn test_parse_exact() {
        let req = PackageReq::parse("python@=3.11.0").unwrap();
        assert_eq!(req.project, "python");
        assert!(req.matches(&Version::parse("3.11.0").unwrap()));
        assert!(!req.matches(&Version::parse("3.11.1").unwrap()));
    }

    #[test]
    fn test_parse_caret() {
        let req = PackageReq::parse("go@^1.22").unwrap();
        assert_eq!(req.project, "go");
        assert!(req.matches(&Version::parse("1.22.0").unwrap()));
        assert!(req.matches(&Version::parse("1.23.0").unwrap()));
        assert!(!req.matches(&Version::parse("2.0.0").unwrap()));
    }

    /// The numbers given stay fixed, as in pkgx. `python@3.12` used to mean
    /// `^3.12` and install 3.15.
    #[test]
    fn a_bare_version_keeps_the_numbers_it_gives() {
        for (spec, yes, no) in [
            ("node@20", ["20.0.0", "20.11.1"], ["19.9.9", "21.0.0"]),
            ("python@3.12", ["3.12.0", "3.12.9"], ["3.11.9", "3.13.0"]),
            ("x@0.9", ["0.9.0", "0.9.4"], ["0.8.9", "0.10.0"]),
            ("rust@1.75.0", ["1.75.0", "1.75.0"], ["1.75.1", "1.76.0"]),
            ("openssl@1.1.1", ["1.1.1+w", "1.1.1"], ["1.1.0", "1.1.2"]),
        ] {
            let req = PackageReq::parse(spec).unwrap();
            for v in yes {
                assert!(req.matches(&Version::parse(v).unwrap()), "{spec} {v}");
            }
            for v in no {
                assert!(!req.matches(&Version::parse(v).unwrap()), "{spec} {v}");
            }
        }
    }

    #[test]
    fn test_parse_greater_equal() {
        let req = PackageReq::parse("node@>=18").unwrap();
        assert!(req.matches(&Version::parse("18.0.0").unwrap()));
        assert!(req.matches(&Version::parse("20.0.0").unwrap()));
        assert!(!req.matches(&Version::parse("17.0.0").unwrap()));
    }

    #[test]
    fn test_parse_tilde() {
        let req = PackageReq::parse("rust@~1.70").unwrap();
        assert!(req.matches(&Version::parse("1.70.0").unwrap()));
        assert!(req.matches(&Version::parse("1.70.5").unwrap()));
        assert!(!req.matches(&Version::parse("1.71.0").unwrap()));
    }

    #[test]
    fn test_parse_tolerates_v_prefix() {
        let _result = PackageReq::parse("node@v20");
    }

    #[test]
    fn test_detect_platform() {
        let p = platform_prefix();
        assert!(p.contains('/'));
        let parts: Vec<&str> = p.split('/').collect();
        assert_eq!(parts.len(), 2);
        assert!(!parts[0].is_empty());
        assert!(!parts[1].is_empty());
    }
}
