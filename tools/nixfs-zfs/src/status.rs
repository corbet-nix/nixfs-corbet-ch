// SPDX-License-Identifier: MIT OR Apache-2.0
//! The machine-readable result of a run: a JSON status file (schema 1) and an optional
//! Prometheus textfile. Both are written atomically, so a reader never sees half a file.

use crate::exec::Report;
use crate::json::Json;
use crate::model::{Manifest, Mode};
use crate::plan::{Action, DriftClass};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub const SCHEMA: i64 = 1;

/// Seconds since the epoch to `YYYY-MM-DDTHH:MM:SSZ` (civil-from-days, proleptic Gregorian).
pub fn rfc3339(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn hostname() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

pub struct RunInfo {
    pub started: u64,
    pub finished: u64,
    pub mode: Mode,
    pub create_enabled: bool,
    pub read_only: bool,
    pub host: String,
}

fn strs(v: &[String]) -> Json {
    Json::Arr(v.iter().map(|s| Json::str(s.as_str())).collect())
}

pub fn to_json(r: &Report, m: &Manifest, info: &RunInfo) -> Json {
    let mut pools = Json::obj();
    let mut missing = Vec::new();
    let mut drift = Vec::new();
    let mut undemanded = Vec::new();
    let mut unexpected = Vec::new();
    let mut notes = Vec::new();
    let (mut mutable, mut manual, mut immutable, mut inherited) = (0usize, 0usize, 0usize, 0usize);
    let mut present = 0usize;
    for p in &r.plan.pools {
        let result = if p.refusal.is_some() || !p.refused_datasets.is_empty() {
            "refused"
        } else if p.drift.iter().any(|d| d.root) || !p.missing.is_empty() {
            "drift"
        } else {
            "ok"
        };
        pools = pools.with(
            p.pool.as_str(),
            Json::obj()
                .with(
                    "health",
                    p.health.clone().map(Json::Str).unwrap_or(Json::Null),
                )
                .with("result", result)
                .with("present", p.present),
        );
        present += p.present;
        for x in &p.missing {
            missing.push(
                Json::obj()
                    .with("name", x.name.as_str())
                    .with("reason", x.reason.as_str()),
            );
        }
        for d in &p.drift {
            if d.root {
                match d.class {
                    DriftClass::Mutable => mutable += 1,
                    DriftClass::Manual => manual += 1,
                    DriftClass::Immutable => immutable += 1,
                }
            } else {
                inherited += 1;
            }
            let (action, to) = match &d.action {
                Action::None => ("none", Json::Null),
                Action::Set(v) => ("set", Json::str(v.as_str())),
                Action::Inherit => ("inherit", Json::Null),
            };
            drift.push(
                Json::obj()
                    .with("dataset", d.dataset.as_str())
                    .with("property", d.property.as_str())
                    .with("want", d.want.as_str())
                    .with("have", d.have.as_str())
                    .with("source", d.source.as_str())
                    .with("class", d.class.name())
                    .with("root", d.root)
                    .with("action", action)
                    .with("to", to),
            );
        }
        undemanded.extend(p.present_undemanded.iter().cloned());
        unexpected.extend(p.unexpected.iter().cloned());
        notes.extend(p.notes.iter().cloned());
    }
    let created: Vec<Json> = r
        .created
        .iter()
        .map(|c| {
            let props: Vec<Json> = c
                .props
                .iter()
                .map(|(k, v)| {
                    Json::obj()
                        .with("property", k.as_str())
                        .with("value", v.as_str())
                })
                .collect();
            Json::obj()
                .with("name", c.name.as_str())
                .with("properties", Json::Arr(props))
                .with("mounted", c.mounted.map(Json::Bool).unwrap_or(Json::Null))
        })
        .collect();
    let applied: Vec<Json> = r
        .applied
        .iter()
        .map(|a| {
            Json::obj()
                .with("dataset", a.dataset.as_str())
                .with("property", a.property.as_str())
                .with("action", a.action.as_str())
                .with("want", a.want.as_str())
                .with("ok", a.error.is_none())
                .with("verified", a.verified)
                .with(
                    "error",
                    a.error.clone().map(Json::Str).unwrap_or(Json::Null),
                )
        })
        .collect();
    let refusals: Vec<Json> = r
        .refusals
        .iter()
        .map(|x| {
            Json::obj()
                .with("scope", x.scope.as_str())
                .with("reason", x.reason.as_str())
        })
        .collect();

    let counts = Json::obj()
        .with("closure", m.datasets.len())
        .with("demanded", m.datasets.iter().filter(|d| d.demanded).count())
        .with("present", present)
        .with("missing", missing.len())
        .with("created", r.created.len())
        .with("driftMutable", mutable)
        .with("driftManual", manual)
        .with("driftImmutable", immutable)
        .with("driftInherited", inherited)
        .with("applied", r.applied.iter().filter(|a| a.verified).count())
        .with("presentUndemanded", undemanded.len())
        .with("unexpected", unexpected.len())
        .with("refusals", r.refusals.len())
        .with("errors", r.errors.len());

    Json::obj()
        .with("schema", SCHEMA)
        .with("tool", "nixfs-zfs")
        .with("version", env!("CARGO_PKG_VERSION"))
        .with("host", info.host.as_str())
        .with(
            "mode",
            if info.mode == Mode::Apply {
                "apply"
            } else {
                "report"
            },
        )
        .with("createEnabled", info.create_enabled)
        .with("readOnly", info.read_only)
        .with("manifestId", m.id.as_str())
        .with("startedAt", rfc3339(info.started))
        .with("finishedAt", rfc3339(info.finished))
        .with("startedAtUnix", info.started as i64)
        .with("finishedAtUnix", info.finished as i64)
        .with("result", r.result())
        .with("counts", counts)
        .with("pools", pools)
        .with("created", Json::Arr(created))
        .with("applied", Json::Arr(applied))
        .with("missing", Json::Arr(missing))
        .with("drift", Json::Arr(drift))
        .with("presentUndemanded", strs(&undemanded))
        .with("unexpected", strs(&unexpected))
        .with("refusals", Json::Arr(refusals))
        .with("errors", strs(&r.errors))
        .with("warnings", strs(&r.warnings))
        .with("notes", strs(&notes))
}

/// Prometheus textfile-collector format.
pub fn to_prometheus(status: &Json) -> String {
    let count = |k: &str| {
        status
            .get("counts")
            .and_then(|c| c.get(k))
            .and_then(Json::as_i64)
            .unwrap_or(0)
    };
    let result = status
        .get("result")
        .and_then(Json::as_str)
        .unwrap_or("error");
    let mut o = String::new();
    o.push_str("# HELP nixfs_zfs_last_run_timestamp_seconds Unix time the last convergence run finished.\n# TYPE nixfs_zfs_last_run_timestamp_seconds gauge\n");
    o.push_str(&format!(
        "nixfs_zfs_last_run_timestamp_seconds {}\n",
        status
            .get("finishedAtUnix")
            .and_then(Json::as_i64)
            .unwrap_or(0)
    ));
    o.push_str("# HELP nixfs_zfs_result 1 for the result of the last run (ok, drift, refused, error).\n# TYPE nixfs_zfs_result gauge\n");
    for r in ["ok", "drift", "refused", "error"] {
        o.push_str(&format!(
            "nixfs_zfs_result{{result=\"{r}\"}} {}\n",
            i32::from(r == result)
        ));
    }
    o.push_str("# HELP nixfs_zfs_drift Datasets properties that differ from the catalog, by class.\n# TYPE nixfs_zfs_drift gauge\n");
    for (label, key) in [
        ("mutable", "driftMutable"),
        ("manual", "driftManual"),
        ("immutable", "driftImmutable"),
    ] {
        o.push_str(&format!(
            "nixfs_zfs_drift{{class=\"{label}\"}} {}\n",
            count(key)
        ));
    }
    o.push_str("# HELP nixfs_zfs_datasets Datasets by state in the last run.\n# TYPE nixfs_zfs_datasets gauge\n");
    for (label, key) in [
        ("present", "present"),
        ("missing", "missing"),
        ("created", "created"),
        ("present_undemanded", "presentUndemanded"),
        ("unexpected", "unexpected"),
    ] {
        o.push_str(&format!(
            "nixfs_zfs_datasets{{state=\"{label}\"}} {}\n",
            count(key)
        ));
    }
    o.push_str("# HELP nixfs_zfs_refusals Pools or datasets the run refused to touch.\n# TYPE nixfs_zfs_refusals gauge\n");
    o.push_str(&format!("nixfs_zfs_refusals {}\n", count("refusals")));
    o.push_str("# HELP nixfs_zfs_errors Errors in the last run.\n# TYPE nixfs_zfs_errors gauge\n");
    o.push_str(&format!("nixfs_zfs_errors {}\n", count("errors")));
    o
}

/// Write `contents` to `path` via a temporary file in the same directory and a rename.
/// What the stamp file holds after a run: the finish time as a bare epoch, but only when the whole run is clean.
pub fn stamp_contents(result: &str, finished: u64) -> Option<String> {
    (result == "ok").then(|| format!("{finished}\n"))
}

pub fn write_atomic(path: &Path, contents: &str) -> Result<(), String> {
    let dir = path.parent().ok_or("status path has no directory")?;
    fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let tmp = dir.join(format!(
        ".{}.tmp",
        path.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("status")
    ));
    {
        let mut f =
            fs::File::create(&tmp).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
        f.write_all(contents.as_bytes())
            .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
        f.sync_all()
            .map_err(|e| format!("cannot sync {}: {e}", tmp.display()))?;
    }
    fs::rename(&tmp, path).map_err(|e| format!("cannot rename onto {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamp_only_for_a_clean_run() {
        assert_eq!(stamp_contents("ok", 1_791_626_096).as_deref(), Some("1791626096\n"));
        for r in ["drift", "refused", "error"] {
            assert_eq!(stamp_contents(r, 1), None, "{r}");
        }
    }

    #[test]
    fn dates() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(rfc3339(1_791_626_096), "2026-10-10T09:54:56Z");
    }

    #[test]
    fn atomic_write_replaces_the_file() {
        let dir = std::env::temp_dir().join(format!("nixfs-zfs-test-{}", std::process::id()));
        let p = dir.join("sub").join("status.json");
        write_atomic(&p, "one").unwrap();
        write_atomic(&p, "two").unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), "two");
        let _ = fs::remove_file(&p);
        let _ = fs::remove_dir(dir.join("sub"));
        let _ = fs::remove_dir(&dir);
    }
}
