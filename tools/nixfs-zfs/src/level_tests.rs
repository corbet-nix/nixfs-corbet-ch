// SPDX-License-Identifier: MIT OR Apache-2.0
//! The pools are read level by level, never recursively: a fixture shaped like a busy host (454 declared datasets, one `children = "runtime"`
//! row with 20,000 children of software's own below it, strangers at several depths) must cost a handful of depth-1 listings, find the
//! same strangers a full recursive listing finds, and report a missing declared dataset as before.

use crate::exec::fake::FakeZfs;
use crate::exec::{run, RunOptions};
use crate::model::{Manifest, Mode};
use crate::plan::{gather, plan, Options, Snapshot, LIST_BATCH};
use crate::policy::Policy;
use crate::zfs::{RealZfs, Zfs};
use std::time::Duration;

const POOL: &str = "tank";
const RUNTIME_KIDS: usize = 20_000;

/// The declared names: a tree of 3-way fan-out (the heap shape), 451 nodes, plus a chain of three below the last one: 454 in all,
/// nine levels deep like the real catalog.
fn declared_names() -> Vec<String> {
    let mut names = vec![POOL.to_string()];
    for i in 1..451 {
        let parent = &names[(i - 1) / 3];
        names.push(format!("{parent}/n{i}"));
    }
    let mut last = names.last().unwrap().clone();
    for k in 0..3 {
        last = format!("{last}/deep{k}");
        names.push(last.clone());
    }
    names
}

/// A declared leaf that carries the `children = "runtime"` row.
fn runtime_row(names: &[String]) -> String {
    names[400].clone()
}

const EFFECTIVE: &str = r#""casesensitivity":"mixed","normalization":"formC","utf8only":"on","acltype":"nfsv4","recordsize":"1M""#;

fn manifest(names: &[String], undemanded: &str, extra_declared: &[String]) -> Manifest {
    let rt = runtime_row(names);
    let mut all: Vec<String> = names.to_vec();
    all.extend(extra_declared.iter().cloned());
    let rows: Vec<String> = all
        .iter()
        .map(|n| {
            let children = if *n == rt { "runtime" } else { "managed" };
            format!(
                r#"{{"name":"{n}","type":"filesystem","create":"auto","children":"{children}","airbag":false,"demanded":true,"own":{{}},"effective":{{{EFFECTIVE}}}}}"#
            )
        })
        .collect();
    let catalog: Vec<String> = all.iter().chain(std::iter::once(&undemanded.to_string())).map(|n| format!("\"{n}\"")).collect();
    let json = format!(
        r#"{{"schema":1,"id":"x","mode":"report","create":false,"failOnDrift":false,"pools":["{POOL}"],"catalog":[{}],"runtime":["{rt}"],"datasets":[{}]}}"#,
        catalog.join(","),
        rows.join(",")
    );
    Manifest::parse(&json, &Policy::load().unwrap()).unwrap()
}

/// What `zfs list -r` of the whole pool would show: every declared dataset except the missing ones, the runtime row's children, the
/// undemanded catalog name and the strangers.
fn pool(names: &[String], missing: &str, strangers: &[String], undemanded: &str) -> FakeZfs {
    let z = FakeZfs::new(POOL, &[]);
    for n in names.iter().skip(1).filter(|n| n.as_str() != missing) {
        z.add(n, "filesystem", &[]);
    }
    let rt = runtime_row(names);
    for i in 0..RUNTIME_KIDS {
        z.add(&format!("{rt}/{i}"), "filesystem", &[]);
    }
    for s in strangers {
        z.add(s, "filesystem", &[]);
    }
    z.add(undemanded, "filesystem", &[]);
    z
}

fn ro() -> RunOptions {
    RunOptions { mode: Mode::Report, create: false, mount_created: false }
}

/// The old read, kept here as the yardstick: the planner is handed a recursive listing of the whole pool.
fn old_plan(m: &Manifest, z: &FakeZfs, p: &Policy, snap: &Snapshot) -> crate::plan::Plan {
    let all: std::collections::BTreeMap<String, String> =
        z.datasets.borrow().iter().map(|(n, (t, _))| (n.clone(), t.clone())).collect();
    let old = Snapshot {
        health: snap.health.clone(),
        live: [(POOL.to_string(), all)].into(),
        props: snap.props.clone(),
        unsupported: snap.unsupported.clone(),
    };
    plan(m, &old, p, &Options { create: false })
}

#[test]
fn the_read_is_bounded_by_the_declared_tree_and_finds_what_a_recursive_listing_finds() {
    let names = declared_names();
    assert_eq!(names.len(), 454);
    let rt = runtime_row(&names);
    let undem = "tank/undemanded".to_string();
    // strangers at depth 1, inside a declared dataset, three levels deep, below a stranger, and inside the deepest declared dataset
    let strangers: Vec<String> = vec![
        "tank/stranger".into(),
        format!("{}/stranger", names[2]),
        format!("{}/a", names[7]),
        format!("{}/a/b", names[7]),
        format!("{}/a/b/c", names[7]),
        "tank/stranger/child".into(),
        format!("{}/stranger", names.last().unwrap()),
    ];
    let missing = names[300].clone();
    let m = manifest(&names, &undem, &[]);
    let z = pool(&names, &missing, &strangers, &undem);
    assert!(z.datasets.borrow().len() > RUNTIME_KIDS + 400);
    let p = Policy::load().unwrap();

    let snap = gather(&m, &z).unwrap();
    let new = plan(&m, &snap, &p, &Options { create: false });
    let old = old_plan(&m, &z, &p, &snap);
    let (n, o) = (&new.pools[0], &old.pools[0]);

    // the same findings as the old read
    let mut want: Vec<String> = strangers.clone();
    want.sort();
    assert_eq!(n.unexpected, want, "the strangers");
    assert_eq!(n.unexpected, o.unexpected);
    assert_eq!(n.present_undemanded, vec![undem.clone()]);
    assert_eq!(n.present_undemanded, o.present_undemanded);
    assert_eq!(n.present, o.present);
    assert_eq!(n.present, 453);
    assert_eq!(n.missing.iter().map(|x| (&x.name, &x.reason)).collect::<Vec<_>>(), o.missing.iter().map(|x| (&x.name, &x.reason)).collect::<Vec<_>>());
    assert_eq!(n.missing.len(), 1);
    assert_eq!(n.missing[0].name, missing);

    // nothing below the runtime row was read
    assert!(snap.live[POOL].keys().all(|k| !k.starts_with(&format!("{rt}/"))));
    assert!(snap.live[POOL].contains_key(&rt));

    // the cost: depth-1 listings only, none of the runtime row, a handful in all
    let listings = z.listings.borrow();
    let names_listed: usize = listings.iter().map(Vec::len).sum();
    assert!(listings.iter().all(|l| l.len() <= LIST_BATCH));
    assert!(listings.iter().flatten().all(|p| p != &rt && !p.starts_with(&format!("{rt}/"))), "a listing reached the runtime row");
    assert!(!listings.iter().any(|l| l == &vec![POOL.to_string()] && listings.len() == 1), "one listing cannot be a whole-pool read");
    assert!(z.lookups.borrow().is_empty());
    eprintln!("listings={} names listed={} (declared 454, runtime children {RUNTIME_KIDS})", listings.len(), names_listed);
    assert!(listings.len() <= 16, "{} listings", listings.len());
    assert!(names_listed <= 470, "{names_listed} names");
}

#[test]
fn a_whole_run_reports_the_same_and_a_missing_dataset_is_still_missing() {
    let names = declared_names();
    let undem = "tank/undemanded".to_string();
    let missing = names[300].clone();
    let m = manifest(&names, &undem, &[]);
    let z = pool(&names, &missing, &["tank/stranger".into()], &undem);
    let r = run(&m, &z, &Policy::load().unwrap(), ro());
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(r.plan.pools[0].unexpected, vec!["tank/stranger".to_string()]);
    assert_eq!(r.missing_count(), 1);
    assert_eq!(r.result(), "drift");
}

#[test]
fn a_declared_dataset_below_a_runtime_row_is_looked_up_by_name() {
    let names = declared_names();
    let rt = runtime_row(&names);
    let undem = "tank/undemanded".to_string();
    let here = format!("{rt}/declared-here");
    let gone = format!("{rt}/declared-gone");
    let m = manifest(&names, &undem, &[here.clone(), gone.clone()]);
    let z = pool(&names, "none", &[], &undem);
    z.add(&here, "filesystem", &[]);
    let snap = gather(&m, &z).unwrap();
    assert!(snap.live[POOL].contains_key(&here));
    assert!(!snap.live[POOL].contains_key(&gone));
    assert_eq!(z.lookups.borrow().as_slice(), [here, gone.clone()].as_slice());
    let new = plan(&m, &snap, &Policy::load().unwrap(), &Options { create: false });
    assert!(new.pools[0].missing.iter().any(|x| x.name == gone));
    assert!(new.pools[0].unexpected.is_empty());
}

fn script(name: &str, body: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("level-tests");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_string_lossy().into_owned()
}

fn real(zfs: String, secs_ms: u64) -> RealZfs {
    RealZfs { zfs, zpool: "false".into(), read_only: true, timeout: Duration::from_millis(secs_ms) }
}

#[test]
fn a_timeout_names_the_listing_by_dataset_and_depth() {
    let z = real(script("slow", "sleep 5"), 300);
    let e = z.list_level(&["tank/a".into(), "tank/b".into(), "tank/c".into()]).unwrap_err();
    assert!(e.contains("listing tank/a and 2 more at depth 1") && e.contains("timed out"), "{e}");
    let e = z.list_level(&["tank/a".into()]).unwrap_err();
    assert!(e.contains("listing tank/a at depth 1") && e.contains("timed out"), "{e}");
}

#[test]
fn every_listing_the_real_backend_runs_is_depth_limited_and_never_recursive() {
    let log = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("level-tests").join("argv.log");
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    let _ = std::fs::remove_file(&log);
    let z = real(
        script("echo", &format!("echo \"$@\" >> {}\nfor a; do case \"$a\" in tank*) printf '%s\\tfilesystem\\n' \"$a\";; esac; done", log.display())),
        5000,
    );
    let got = z.list_level(&["tank".into(), "tank/x".into()]).unwrap();
    assert_eq!(got.len(), 2);
    assert_eq!(z.lookup("tank/x").unwrap().as_deref(), Some("filesystem"));
    let text = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert!(lines[0].contains("-d 1 tank tank/x") && !lines[0].contains(" -r"), "{text}");
    assert!(!lines[1].contains("-d") && !lines[1].contains(" -r"), "{text}");
}

#[test]
fn a_dataset_that_vanishes_between_two_levels_is_left_out_not_an_error() {
    let z = real(
        script("gone", "case \"$*\" in *gone*) echo \"cannot open 'tank/gone': dataset does not exist\" >&2; exit 1;; esac\nfor a; do case \"$a\" in tank*) printf '%s\\tfilesystem\\n' \"$a\";; esac; done"),
        5000,
    );
    let got = z.list_level(&["tank/a".into(), "tank/gone".into()]).unwrap();
    assert_eq!(got.keys().collect::<Vec<_>>(), ["tank/a"]);
    assert_eq!(z.lookup("tank/gone").unwrap(), None);
    // a batch of one vanished name is left out too, not a failed run
    assert!(z.list_level(&["tank/gone".into()]).unwrap().is_empty());
}
