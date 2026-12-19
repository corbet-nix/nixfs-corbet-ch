// SPDX-License-Identifier: MIT OR Apache-2.0
//! nixfs-zfs: create-only convergence of ZFS datasets against a declared catalog.
//!
//!   nixfs-zfs converge --manifest FILE [options]    converge (or report on) the pools of a manifest
//!   nixfs-zfs catalog  --pool NAME --dump FILE ...  write a catalog from a recorded live pool
//!
//! The tool creates datasets. It never destroys, renames, unmounts, rolls back, promotes, sends or
//! receives anything: those operations have no code path here.

mod canon;
mod catalog;
mod exec;
mod json;
#[cfg(test)]
mod level_tests;
mod model;
mod nodes;
mod plan;
mod policy;
mod status;
mod zfs;

use model::{Manifest, Mode};
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

const USAGE: &str = "\
usage:
  nixfs-zfs converge --manifest FILE [--apply | --report] [--no-create] [--mount-created]
                     [--status FILE] [--prometheus FILE] [--stamp FILE] [--fail-on-drift] [--lock FILE] [--quiet]
                     [--zfs PATH] [--zpool PATH] [--read-only | --from-dump FILE]
  nixfs-zfs catalog  --pool NAME --dump FILE [--zpool-dump FILE] [--runtime-subtree DATASET]...
                     [--keep-user-prefix PREFIX]... [--notes FILE] [--out FILE]
  nixfs-zfs nodes    --manifest FILE [--root DIR] [--check] [--write [--replace-hand-written] [--dry-run]] [--show DATASET|all]...
  nixfs-zfs --version
";

fn die(msg: &str) -> ExitCode {
    eprintln!("nixfs-zfs: {msg}");
    ExitCode::from(3)
}

struct Args {
    rest: Vec<String>,
}

impl Args {
    fn flag(&mut self, name: &str) -> bool {
        match self.rest.iter().position(|a| a == name) {
            Some(i) => {
                self.rest.remove(i);
                true
            }
            None => false,
        }
    }

    fn value(&mut self, name: &str) -> Result<Option<String>, String> {
        match self.rest.iter().position(|a| a == name) {
            Some(i) => {
                if i + 1 >= self.rest.len() {
                    return Err(format!("{name} needs a value"));
                }
                let v = self.rest.remove(i + 1);
                self.rest.remove(i);
                Ok(Some(v))
            }
            None => Ok(None),
        }
    }

    fn finish(self) -> Result<(), String> {
        if self.rest.is_empty() {
            Ok(())
        } else {
            Err(format!("unexpected arguments: {}", self.rest.join(" ")))
        }
    }
}

fn main() -> ExitCode {
    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() {
        eprint!("{USAGE}");
        return ExitCode::from(3);
    }
    let cmd = argv.remove(0);
    let args = Args { rest: argv };
    let result = match cmd.as_str() {
        "converge" => converge(args),
        "catalog" => catalog::command(args_to_vec(args)),
        "nodes" => nodes_command(args),
        "--version" | "-V" => {
            println!("nixfs-zfs {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        "--help" | "-h" | "help" => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        _ => Err(format!("unknown command '{cmd}'\n{USAGE}")),
    };
    match result {
        Ok(code) => ExitCode::from(code),
        Err(e) => die(&e),
    }
}

fn args_to_vec(a: Args) -> Vec<String> {
    a.rest
}

fn converge(mut a: Args) -> Result<u8, String> {
    let manifest_path = a.value("--manifest")?.ok_or("--manifest is required")?;
    let force_apply = a.flag("--apply");
    let force_report = a.flag("--report");
    let no_create = a.flag("--no-create");
    let mount_created = a.flag("--mount-created");
    let fail_on_drift_flag = a.flag("--fail-on-drift");
    let read_only = a.flag("--read-only");
    let quiet = a.flag("--quiet");
    let status_path = a.value("--status")?;
    let prom_path = a.value("--prometheus")?;
    let stamp_path = a.value("--stamp")?;
    let lock_path = a.value("--lock")?;
    let zfs_bin = a.value("--zfs")?.unwrap_or_else(|| "zfs".into());
    let zpool_bin = a.value("--zpool")?.unwrap_or_else(|| "zpool".into());
    let dump = a.value("--from-dump")?;
    a.finish()?;
    if force_apply && force_report {
        return Err("--apply and --report exclude each other".into());
    }

    let policy = policy::Policy::load()?;
    let text = fs::read_to_string(&manifest_path)
        .map_err(|e| format!("cannot read {manifest_path}: {e}"))?;
    let manifest = Manifest::parse(&text, &policy)?;

    let mode = if force_apply {
        Mode::Apply
    } else if force_report {
        Mode::Report
    } else {
        manifest.mode
    };
    let create = manifest.create && !no_create;
    let fail_on_drift = manifest.fail_on_drift || fail_on_drift_flag;

    // One run at a time. The lock is held until the process ends.
    let _lock = match &lock_path {
        Some(p) => Some(take_lock(p)?),
        None => None,
    };

    let backend: Box<dyn zfs::Zfs> = match &dump {
        Some(path) => {
            let t = fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}"))?;
            Box::new(zfs::DumpZfs::from_text(&t)?)
        }
        None => Box::new(zfs::RealZfs {
            zfs: zfs_bin,
            zpool: zpool_bin,
            read_only,
            timeout: Duration::from_secs(300),
        }),
    };
    let ro = read_only || dump.is_some();
    if ro && mode == Mode::Apply {
        return Err("apply mode cannot run read-only".into());
    }

    let started = status::now_secs();
    let report = exec::run(
        &manifest,
        backend.as_ref(),
        &policy,
        exec::RunOptions {
            mode,
            create: create && !ro,
            mount_created: mount_created && !ro,
        },
    );
    let finished = status::now_secs();

    let info = status::RunInfo {
        started,
        finished,
        mode,
        create_enabled: create && !ro,
        read_only: ro,
        host: status::hostname(),
    };
    let mut doc = status::to_json(&report, &manifest, &info);
    // The node check is report only: it never changes the result, the stamp or the exit code.
    let node_report = if manifest.check_nodes && !ro_dump(&dump) {
        Some(nodes::check(&manifest, std::path::Path::new("/")))
    } else {
        None
    };
    if let (Some(nr), json::Json::Obj(m)) = (&node_report, &mut doc) {
        let mut o = json::Json::obj();
        for (k, v) in nodes::per_kind(nr) {
            o = o.with(k, v);
        }
        let strangers: Vec<json::Json> = nr
            .findings
            .iter()
            .map(|f| json::Json::str(f.line()))
            .collect();
        m.insert("nodes".into(), o.with("findings", strangers));
    }
    let mut write_errors = Vec::new();
    if let Some(p) = &status_path {
        if let Err(e) = status::write_atomic(&PathBuf::from(p), &doc.pretty()) {
            write_errors.push(e);
        }
    }
    if let Some(p) = &prom_path {
        if let Err(e) = status::write_atomic(&PathBuf::from(p), &status::to_prometheus(&doc)) {
            write_errors.push(e);
        }
    }
    // The stamp is a bare epoch, refreshed ONLY by a fully converged run (result "ok": nothing missing, no drift, no refusal, no error);
    // a watcher that sees it stale knows the plane has not been clean for that long (nixbackup.monitor `stampfile` reads this format).
    if let (Some(p), Some(text)) = (&stamp_path, status::stamp_contents(report.result(), finished)) {
        if let Err(e) = status::write_atomic(&PathBuf::from(p), &text) {
            write_errors.push(e);
        }
    }
    if !quiet {
        print_summary(&report, &doc);
        if let Some(nr) = &node_report {
            print_nodes(nr);
        }
    }
    for e in &write_errors {
        eprintln!("nixfs-zfs: {e}");
    }

    let result = report.result();
    let code = if result == "error" || result == "refused" || !write_errors.is_empty() {
        2
    } else if result == "drift" && fail_on_drift {
        1
    } else {
        0
    };
    Ok(code)
}

fn ro_dump(dump: &Option<String>) -> bool {
    // A recorded dump says nothing about the real directories: the node check only runs against the live host.
    dump.is_some()
}

fn print_nodes(r: &nodes::CheckReport) {
    println!(
        "nixfs-zfs nodes: checked={} absent={} strangers={} readme-missing={} readme-differs={} unreadable={} repository={}",
        r.counts.nodes,
        r.counts.absent,
        r.counts.strangers,
        r.counts.readme_missing,
        r.counts.readme_differs,
        r.counts.unreadable,
        r.counts.repository
    );
    for f in &r.findings {
        println!("{}", f.line());
    }
}

/// `nodes`: show, check or write the generated READMEs. The check exits 1 when it found a stranger or a README that
/// is missing or differs, 2 on a failure; it never deletes. `--write` only creates or replaces README.md.
fn nodes_command(mut a: Args) -> Result<u8, String> {
    let manifest_path = a.value("--manifest")?.ok_or("--manifest is required")?;
    let root = a.value("--root")?.unwrap_or_else(|| "/".into());
    let write = a.flag("--write");
    let replace_hand_written = a.flag("--replace-hand-written");
    let dry_run = a.flag("--dry-run");
    let mut check = a.flag("--check");
    let mut show = Vec::new();
    while let Some(v) = a.value("--show")? {
        show.push(v);
    }
    a.finish()?;
    let policy = policy::Policy::load()?;
    let text = fs::read_to_string(&manifest_path)
        .map_err(|e| format!("cannot read {manifest_path}: {e}"))?;
    let m = Manifest::parse(&text, &policy)?;
    let root = PathBuf::from(root);
    if !write && show.is_empty() {
        check = true;
    }
    for name in &show {
        for d in m.datasets.iter().filter(|d| name == "all" || &d.name == name) {
            if let Some(t) = nodes::render(&m, d) {
                println!("----- {}/{}", nodes::mountpoint(d, &root).map(|p| p.display().to_string()).unwrap_or_default(), nodes::README);
                print!("{t}");
            }
        }
    }
    let mut code = 0u8;
    if write {
        let w = nodes::write(&m, &root, replace_hand_written, dry_run);
        for l in w.done.iter().chain(&w.skipped).chain(&w.hand) {
            println!("{l}");
        }
        for l in &w.failed {
            eprintln!("nixfs-zfs: cannot write {l}");
        }
        if !w.failed.is_empty() {
            code = 2;
        }
    }
    if check {
        let r = nodes::check(&m, &root);
        print_nodes(&r);
        if code == 0 && (r.counts.strangers + r.counts.readme_missing + r.counts.readme_differs > 0) {
            code = 1;
        }
    }
    Ok(code)
}

fn take_lock(path: &str) -> Result<fs::File, String> {
    if let Some(dir) = std::path::Path::new(path).parent() {
        let _ = fs::create_dir_all(dir);
    }
    let f = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(|e| format!("cannot open lock {path}: {e}"))?;
    f.try_lock()
        .map_err(|_| format!("another run holds {path}; refusing to run concurrently"))?;
    Ok(f)
}

fn print_summary(r: &exec::Report, doc: &json::Json) {
    let c = |k: &str| {
        doc.get("counts")
            .and_then(|c| c.get(k))
            .and_then(json::Json::as_i64)
            .unwrap_or(0)
    };
    println!(
        "nixfs-zfs: result={} mode={} closure={} present={} missing={} created={} drift(mutable={} manual={} immutable={}) applied={} undemanded={} unexpected={} refusals={} errors={}",
        r.result(),
        doc.get("mode").and_then(json::Json::as_str).unwrap_or("?"),
        c("closure"),
        c("present"),
        c("missing"),
        c("created"),
        c("driftMutable"),
        c("driftManual"),
        c("driftImmutable"),
        c("applied"),
        c("presentUndemanded"),
        c("unexpected"),
        c("refusals"),
        c("errors"),
    );
    for x in &r.created {
        println!("CREATED {}", x.name);
    }
    for p in &r.plan.pools {
        for m in &p.missing {
            println!("MISSING {} ({})", m.name, m.reason);
        }
        for d in p.drift.iter().filter(|d| d.root) {
            println!(
                "DRIFT {} {} want={} have={} source={} class={} action={}",
                d.dataset,
                d.property,
                d.want,
                d.have,
                d.source,
                d.class.name(),
                match &d.action {
                    plan::Action::None => "none".to_string(),
                    plan::Action::Set(v) => format!("set:{v}"),
                    plan::Action::Inherit => "inherit".to_string(),
                }
            );
        }
        for u in &p.unexpected {
            println!("UNEXPECTED {u}");
        }
    }
    for x in &r.refusals {
        println!("REFUSED {} ({})", x.scope, x.reason);
    }
    for a in &r.applied {
        println!(
            "APPLIED {} {} {} verified={}{}",
            a.dataset,
            a.property,
            a.action,
            a.verified,
            a.error
                .as_ref()
                .map(|e| format!(" error={e}"))
                .unwrap_or_default()
        );
    }
    for e in &r.errors {
        println!("ERROR {e}");
    }
    for w in &r.warnings {
        println!("WARNING {w}");
    }
}
