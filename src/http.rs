//! GET requests that follow the environment's proxy and certificate settings.
//!
//! The proxy comes from `HTTPS_PROXY` or `HTTP_PROXY` by the address's scheme,
//! then `ALL_PROXY`, in lower or upper case. `NO_PROXY` and loopback addresses
//! go direct. ureq 2 can read a proxy from the environment by itself, but it
//! has no `NO_PROXY`, so the choice is made here.
//!
//! A company proxy often re-signs HTTPS with its own certificate authority.
//! The system's store, or the file in `SSL_CERT_FILE`, is therefore trusted
//! next to the built-in Mozilla list. Certificates are always checked.

use anyhow::{bail, Context, Result};
use std::net::IpAddr;
use std::sync::{Arc, OnceLock};
use url::{Host, Url};

/// Start a GET request for `url`. A redirect keeps the first address's proxy.
pub(crate) fn get(url: &str) -> Result<ureq::Request> {
    let mut agent = ureq::AgentBuilder::new().try_proxy_from_env(false).tls_config(tls_config());
    if let Some((var, value)) = proxy_for(url, env_var) {
        agent = agent.proxy(parse_proxy(&var, &value)?);
    }
    Ok(agent.build().get(url))
}

/// Ends a connection error with where the request went, when that was a proxy.
/// Names the variable only: its value can hold a password.
pub(crate) fn proxy_note(url: &str) -> String {
    proxy_for(url, env_var)
        .map(|(var, _)| format!(" The request went through the proxy in {var}."))
        .unwrap_or_default()
}

fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// The variable that names the proxy for `url`, and its value.
fn proxy_for(url: &str, env: impl Fn(&str) -> Option<String>) -> Option<(String, String)> {
    let url = Url::parse(url).ok()?;
    let no_proxy = env("no_proxy").or_else(|| env("NO_PROXY")).unwrap_or_default();
    if goes_direct(&url, &no_proxy) {
        return None;
    }
    [format!("{}_proxy", url.scheme()), "all_proxy".to_string()]
        .into_iter()
        .flat_map(|name| [name.to_uppercase(), name].into_iter().rev())
        .find_map(|name| env(&name).map(|value| (name, value)))
}

/// Whether `url` skips the proxy: a loopback address, or one in `no_proxy`.
///
/// `no_proxy` is a list of `*`, host names (which cover their subdomains, with
/// or without a leading `.` or `*.`), IP addresses and CIDR ranges. A name or
/// address can end in `:port`.
fn goes_direct(url: &Url, no_proxy: &str) -> bool {
    let (host, ip) = match url.host() {
        Some(Host::Domain(d)) => (d.trim_end_matches('.').to_ascii_lowercase(), None),
        Some(Host::Ipv4(ip)) => (ip.to_string(), Some(IpAddr::V4(ip))),
        Some(Host::Ipv6(ip)) => (ip.to_string(), Some(IpAddr::V6(ip))),
        None => return true,
    };
    if host == "localhost" || ip.is_some_and(|ip| ip.is_loopback()) {
        return true;
    }
    no_proxy.split([',', ' ']).map(str::trim).filter(|e| !e.is_empty()).any(|entry| {
        if entry == "*" {
            return true;
        }
        if let Some((net, bits)) = entry.split_once('/') {
            return ip.zip(net.parse().ok()).zip(bits.parse().ok()).is_some_and(|((ip, net), bits)| in_net(ip, net, bits));
        }
        // `name:port`, `1.2.3.4:port` or `[::1]:port`, but not a bare `::1`.
        let (name, port) = match entry.rsplit_once(':') {
            Some((name, port)) if !name.contains(':') || name.ends_with(']') => (name, Some(port)),
            _ => (entry, None),
        };
        if port.is_some_and(|p| p.parse().ok() != url.port_or_known_default()) {
            return false;
        }
        let name = name.trim_start_matches('[').trim_end_matches(']');
        if let Some(ip) = ip {
            return name.parse() == Ok(ip);
        }
        let name = name.trim_start_matches('*').trim_start_matches('.').to_ascii_lowercase();
        !name.is_empty() && (host == name || host.strip_suffix(&name).is_some_and(|rest| rest.ends_with('.')))
    })
}

fn in_net(ip: IpAddr, net: IpAddr, bits: u32) -> bool {
    let (ip, net, width) = match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(b)) => (u32::from(a) as u128, u32::from(b) as u128, 32),
        (IpAddr::V6(a), IpAddr::V6(b)) => (u128::from(a), u128::from(b), 128),
        _ => return false,
    };
    bits <= width && (ip ^ net).checked_shr(width - bits).unwrap_or(0) == 0
}

/// The errors name `var` and never its value, which can hold a password.
fn parse_proxy(var: &str, value: &str) -> Result<ureq::Proxy> {
    let value = if value.contains("://") { value.to_string() } else { format!("http://{value}") };
    let url = Url::parse(&value).ok().with_context(|| format!("{var} is not a proxy address"))?;
    let scheme = match url.scheme() {
        "http" => "http",
        // The proxy looks the name up for both, as `socks5h` asks.
        "socks" | "socks5" | "socks5h" => "socks5",
        "socks4" => "socks4",
        "socks4a" => "socks4a",
        other => bail!("{var} names an {other}:// proxy. buckets can use http://, socks4:// and socks5:// proxies"),
    };
    let host = match url.host() {
        Some(Host::Ipv6(_)) => bail!("{var} names its proxy by IPv6 address. buckets needs a host name or IPv4 address"),
        Some(host) => host.to_string(),
        None => bail!("{var} is not a proxy address"),
    };
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    let login = if url.username().is_empty() {
        String::new()
    } else {
        format!("{}:{}@", percent_decode(url.username()), percent_decode(url.password().unwrap_or_default()))
    };
    ureq::Proxy::new(format!("{scheme}://{login}{host}{port}")).ok().with_context(|| format!("{var} is not a proxy address"))
}

fn percent_decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned()
}

fn tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let mut roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
            // Reads `SSL_CERT_FILE` and `SSL_CERT_DIR` when set, the system's
            // store otherwise. With neither, the built-in list still works.
            roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
            // Named rather than left to rustls, which can't choose when a
            // program using this crate turns on a second provider. Marked
            // deprecated for lacking post-quantum key exchange: the one that
            // has it needs a C build, and ureq uses this one too.
            #[allow(deprecated)]
            let ring = rustls::crypto::ring::default_provider();
            let config = rustls::ClientConfig::builder_with_provider(ring.into())
                .with_safe_default_protocol_versions()
                .expect("ring supports the default TLS versions")
                .with_root_certificates(roots)
                .with_no_client_auth();
            Arc::new(config)
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const DIST: &str = "https://dist.pkgx.dev/x/versions.txt";

    fn chosen(url: &str, env: &[(&str, &str)]) -> Option<String> {
        let env: HashMap<_, _> = env.iter().map(|(k, v)| (*k, v.to_string())).collect();
        proxy_for(url, |k| env.get(k).cloned()).map(|(var, _)| var)
    }

    #[test]
    fn the_scheme_picks_the_proxy_variable() {
        let all = [("HTTPS_PROXY", "s"), ("http_proxy", "p"), ("HTTP_PROXY", "p"), ("ALL_PROXY", "a")];
        assert_eq!(chosen(DIST, &all).unwrap(), "HTTPS_PROXY");
        assert_eq!(chosen("http://mirror.example/x", &all).unwrap(), "http_proxy");
        assert_eq!(chosen(DIST, &all[1..]).unwrap(), "ALL_PROXY");
        assert_eq!(chosen(DIST, &all[1..3]), None);
        assert_eq!(chosen(DIST, &[]), None);
    }

    #[test]
    fn no_proxy_and_loopback_go_direct() {
        let direct = |url: &str, list: &str| goes_direct(&Url::parse(url).unwrap(), list);
        for list in ["*", "dist.pkgx.dev", "a.b, .pkgx.dev", "*.pkgx.dev", "PKGX.dev", "pkgx.dev:443", "a.b pkgx.dev"] {
            assert!(direct(DIST, list), "{list}");
        }
        for list in ["", ",", ".", "kgx.dev", "dist.pkgx.dev.evil.example", "pkgx.dev:80", "10.0.0.0/8"] {
            assert!(!direct(DIST, list), "{list}");
        }
        for list in ["10.1.2.3", "10.0.0.0/8", "0.0.0.0/0", "10.1.2.3:8080"] {
            assert!(direct("http://10.1.2.3:8080/", list), "{list}");
        }
        for list in ["10.1.2.4", "10.2.0.0/16", "10.0.0.0/33", "::/0", "10.1.2.3:80", "2.3"] {
            assert!(!direct("http://10.1.2.3:8080/", list), "{list}");
        }
        for list in ["fd00::1", "[fd00::1]:80", "fd00::/8"] {
            assert!(direct("http://[fd00::1]/", list), "{list}");
        }
        for url in ["http://localhost:1/", "http://127.0.0.9/", "http://[::1]/"] {
            assert!(direct(url, ""), "{url}");
        }
    }

    #[test]
    fn proxy_addresses_parse() {
        for (value, expect) in [
            ("http://proxy.example:3128/", "http://proxy.example:3128"),
            ("proxy.example:3128", "http://proxy.example:3128"),
            ("http://me:p%40ss@10.0.0.1:3128", "http://me:p@ss@10.0.0.1:3128"),
            ("socks5h://proxy.example", "socks5://proxy.example"),
        ] {
            assert_eq!(parse_proxy("X", value).unwrap(), ureq::Proxy::new(expect).unwrap(), "{value}");
        }
        for value in ["https://me:secret@proxy.example", "http://me:secret@[fd00::1]:1", "http://me:secret@", "me:secret@a b"] {
            let e = format!("{:#}", parse_proxy("HTTPS_PROXY", value).unwrap_err());
            assert!(e.contains("HTTPS_PROXY") && !e.contains("secret"), "{e}");
        }
    }
}
