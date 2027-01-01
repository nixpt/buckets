//! Asks the real dist server whether it still has every project the built-in
//! index names, for both Linux platforms. Needs the network, so it only runs
//! when asked:
//!
//! ```bash
//! cargo test --test pkgx_names -- --ignored
//! ```

use crush_buckets::inventory::best_match;
use crush_buckets::{Config, Index, PackageReq};
use std::collections::BTreeSet;
use std::sync::Mutex;

#[test]
#[ignore = "asks dist.pkgx.dev"]
fn every_built_in_project_is_on_the_dist_server() {
    // Every alias, then every companion with its version pin, transitively.
    let index = Index::builtin();
    let mut todo: Vec<String> = index.iter_aliases().map(|(alias, _)| alias.to_string()).collect();
    let mut specs = BTreeSet::new();
    while let Some(spec) = todo.pop() {
        let req = PackageReq::parse(&spec).unwrap();
        let project = index.resolve_alias(&req.project).to_string();
        if specs.insert((project.clone(), req.constraint.to_string())) {
            todo.extend(index.companions(&project).iter().map(|c| c.to_string()));
        }
    }

    let jobs: Vec<_> =
        ["linux/x86-64", "linux/aarch64"].iter().flat_map(|p| specs.iter().map(move |s| (*p, s))).collect();
    let jobs = Mutex::new(jobs);
    let problems = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| loop {
                let Some((platform, (project, constraint))) = jobs.lock().unwrap().pop() else { break };
                let config = Config { platform: platform.into(), ..Config::default() };
                let ask = || best_match(&config, project, &constraint.parse().unwrap());
                // One dropped connection in 200 is no news about a name.
                match ask().or_else(|_| ask()).or_else(|_| ask()) {
                    Ok(Some(_)) => {}
                    Ok(None) => problems.lock().unwrap().push(format!("{platform}: no {project} {constraint}")),
                    Err(e) => problems.lock().unwrap().push(format!("{platform}: {e:#}")),
                }
            });
        }
    });
    let problems = problems.into_inner().unwrap();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
