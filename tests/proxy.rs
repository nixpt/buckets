//! Downloads go through the proxy in the environment. A local server plays the
//! proxy for a dist server whose name doesn't exist, so only a request that
//! went through the proxy can succeed.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Command;

/// A proxy that answers every request with one version, if it asks for the
/// dist server below.
fn proxy() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let request = lines.next().unwrap().unwrap();
            while lines.next().is_some_and(|l| !l.unwrap().is_empty()) {}
            let status = if request.starts_with("GET http://dist.invalid/") { "200 OK" } else { "400 Bad" };
            let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: 6\r\nConnection: close\r\n\r\n1.2.3\n");
        }
    });
    address
}

fn info(env: &[(&str, &str)]) -> String {
    let cache = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_buckets"));
    for var in ["http_proxy", "https_proxy", "all_proxy", "no_proxy"] {
        cmd.env_remove(var).env_remove(var.to_uppercase());
    }
    let out = cmd
        .args(["info", "example.org/tool"])
        .env("BUCKETS_DIST_URL", "http://dist.invalid")
        .env("BUCKETS_CACHE_DIR", cache.path())
        .envs(env.iter().copied())
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn downloads_use_the_proxy_unless_no_proxy_says_otherwise() {
    let proxy = proxy();
    for var in ["http_proxy", "HTTP_PROXY", "ALL_PROXY"] {
        let out = info(&[(var, &proxy)]);
        assert!(out.contains("remote:      v1.2.3"), "{var}: {out}");
    }
    for env in [vec![], vec![("HTTPS_PROXY", &*proxy)], vec![("HTTP_PROXY", &*proxy), ("NO_PROXY", ".invalid")]] {
        let out = info(&env);
        assert!(out.contains("Network connection failed") && !out.contains("through the proxy"), "{env:?}: {out}");
    }
}

#[test]
fn a_failing_proxy_is_named_without_its_password() {
    let out = info(&[("HTTP_PROXY", "http://me:secret@127.0.0.1:1")]);
    assert!(out.contains("went through the proxy in HTTP_PROXY") && !out.contains("secret"), "{out}");
}
