//! Bottles are checked against the dist server's `.sha256sum` before they are
//! unpacked. A local HTTP server stands in for the dist server.

use crush_buckets::install::install;
use crush_buckets::{Config, Package};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;

const PROJECT: &str = "example.org/tool";

/// Serve `files` (path → status and body) until the test process ends.
fn serve(files: HashMap<String, (u16, Vec<u8>)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let request = lines.next().unwrap().unwrap();
            while lines.next().is_some_and(|l| !l.unwrap().is_empty()) {}
            let path = request.split(' ').nth(1).unwrap();
            let (status, body) = files.get(path).cloned().unwrap_or((404, Vec::new()));
            let head = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(head.as_bytes()).and_then(|_| stream.write_all(&body));
        }
    });
    url
}

fn bottle(content: &[u8]) -> Vec<u8> {
    let mut tar = tar::Builder::new(xz2::write::XzEncoder::new(Vec::new(), 1));
    let mut header = tar::Header::new_gnu();
    header.set_size(content.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    tar.append_data(&mut header, format!("{PROJECT}/v1.2.3/bin/tool"), content).unwrap();
    tar.into_inner().unwrap().finish().unwrap()
}

fn sha256(data: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, data);
    digest.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

struct Outcome {
    /// What was installed, or the error.
    result: Result<Vec<u8>, String>,
    /// Files left in the project's cache directory.
    left: Vec<String>,
}

fn try_install(bottle: Vec<u8>, checksum: (u16, String)) -> Outcome {
    let cache = tempfile::tempdir().unwrap();
    let mut config = Config { cache_dir: cache.path().to_path_buf(), ..Config::default() };
    let path = format!("/{PROJECT}/{}/v1.2.3.tar.xz", config.platform);
    config.dist_url = serve(HashMap::from([
        (format!("{path}.sha256sum"), (checksum.0, checksum.1.into_bytes())),
        (path, (200, bottle)),
    ]));
    let pkg = Package { project: PROJECT.into(), version: "1.2.3".parse().unwrap() };
    let result = install(&config, &pkg)
        .map(|i| std::fs::read(i.path.join("bin/tool")).unwrap())
        .map_err(|e| format!("{e:#}"));
    let left = std::fs::read_dir(config.project_dir(PROJECT))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| !n.ends_with(".lock"))
        .collect();
    Outcome { result, left }
}

#[test]
fn a_matching_bottle_installs() {
    let b = bottle(b"good");
    for sum in [sha256(&b), format!("{}  v1.2.3.tar.xz\n", sha256(&b)), sha256(&b).to_uppercase()] {
        assert_eq!(try_install(b.clone(), (200, sum)).result.unwrap(), b"good");
    }
}

#[test]
fn a_swapped_bottle_is_refused_and_leaves_nothing() {
    // A valid archive, so only the checksum can tell.
    let got = try_install(bottle(b"evil"), (200, sha256(&bottle(b"good"))));
    let e = got.result.unwrap_err();
    assert!(e.contains("Checksum mismatch") && e.contains(&sha256(&bottle(b"evil"))), "{e}");
    assert!(got.left.is_empty(), "{:?}", got.left);
}

#[test]
fn a_missing_or_unreadable_checksum_is_refused() {
    let b = bottle(b"good");
    for (status, body, expect) in [
        (404, "", "BUCKETS_ALLOW_UNVERIFIED"),
        (403, "", "BUCKETS_ALLOW_UNVERIFIED"),
        (500, "", "Failed to fetch the checksum"),
        (200, "<html>hello</html>", "does not hold a sha256"),
    ] {
        let got = try_install(b.clone(), (status, body.into()));
        let e = got.result.unwrap_err();
        assert!(e.contains(expect), "{status}: {e}");
        assert!(got.left.is_empty(), "{:?}", got.left);
    }
}

/// The opt-out covers a missing checksum only. It is an environment variable,
/// so it is set in a child process running this same test.
#[test]
fn the_opt_out_accepts_a_missing_checksum_but_never_a_mismatch() {
    if std::env::var_os("BUCKETS_ALLOW_UNVERIFIED").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "the_opt_out_accepts_a_missing_checksum_but_never_a_mismatch"])
            .env("BUCKETS_ALLOW_UNVERIFIED", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    assert_eq!(try_install(bottle(b"good"), (404, String::new())).result.unwrap(), b"good");
    let e = try_install(bottle(b"evil"), (200, sha256(&bottle(b"good")))).result.unwrap_err();
    assert!(e.contains("Checksum mismatch"), "{e}");
}
