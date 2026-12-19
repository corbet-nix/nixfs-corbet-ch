// SPDX-License-Identifier: MIT OR Apache-2.0
//! Carrying out a plan: create what is missing (always), change mutable drift (only when told to),
//! then read the pools again so the report describes the state that is actually there.

use crate::canon::canon;
use crate::model::{Dataset, Manifest, Mode};
use crate::plan::{gather, plan, Action, Drift, DriftClass, Options, Plan};
use crate::policy::Policy;
use crate::zfs::Zfs;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug)]
pub struct RunOptions {
    pub mode: Mode,
    pub create: bool,
    pub mount_created: bool,
}

#[derive(Debug, Clone)]
pub struct Created {
    pub name: String,
    pub props: Vec<(String, String)>,
    pub mounted: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct Applied {
    pub dataset: String,
    pub property: String,
    pub action: String,
    pub want: String,
    pub error: Option<String>,
    pub verified: bool,
}

#[derive(Debug, Clone)]
pub struct Refusal {
    pub scope: String,
    pub reason: String,
}

pub struct Report {
    pub plan: Plan,
    pub created: Vec<Created>,
    pub applied: Vec<Applied>,
    pub refusals: Vec<Refusal>,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

impl Report {
    pub fn drift_roots(&self) -> impl Iterator<Item = &Drift> {
        self.plan
            .pools
            .iter()
            .flat_map(|p| p.drift.iter())
            .filter(|d| d.root)
    }

    pub fn missing_count(&self) -> usize {
        self.plan.pools.iter().map(|p| p.missing.len()).sum()
    }

    /// error > refused > drift > ok
    pub fn result(&self) -> &'static str {
        if !self.errors.is_empty() {
            "error"
        } else if !self.refusals.is_empty() {
            "refused"
        } else if self.drift_roots().next().is_some() || self.missing_count() > 0 {
            "drift"
        } else {
            "ok"
        }
    }
}

fn refusals_of(plan: &Plan) -> Vec<Refusal> {
    let mut r = Vec::new();
    for p in &plan.pools {
        if let Some(why) = &p.refusal {
            r.push(Refusal {
                scope: p.pool.clone(),
                reason: why.clone(),
            });
        }
        for d in &p.refused_datasets {
            r.push(Refusal {
                scope: d.name.clone(),
                reason: d.reason.clone(),
            });
        }
    }
    r
}

/// Is the parent of this dataset mounted (so the host's mount pass has run)? A parent that is declared unmountable (canmount not
/// on) cannot tell, and counts as mounted: its children are mounted independently.
fn parent_is_mounted(zfs: &dyn Zfs, name: &str) -> bool {
    let Some((parent, _)) = name.rsplit_once('/') else {
        return false;
    };
    let want = ["canmount".to_string(), "mounted".to_string()];
    match zfs.get(&[parent.to_string()], &want) {
        Ok(got) => match got.get(parent) {
            Some(r) => {
                let v = |k: &str| r.get(k).map(|x| x.value.as_str()).unwrap_or("-");
                // A missing or unreadable canmount is "unknown", which never opens the mount door.
                match v("canmount") {
                    "on" => v("mounted") == "yes",
                    "off" | "noauto" => true,
                    _ => false,
                }
            }
            None => false,
        },
        Err(_) => false,
    }
}

/// How many entries lie in `path`, when it exists and is not empty.
fn non_empty(path: &str) -> Option<usize> {
    let n = std::fs::read_dir(path).ok()?.count();
    (n > 0).then_some(n)
}

/// Findings about the space that reservations claim in a pool. Sizes come from the pool root (`used` + `available`); an unreadable pool
/// is skipped, never guessed at.
///   - oversubscribed: the declared floors and the airbag add up to more than a FIFTH of the pool (ZFS keeps 10-20% free as headroom
///     anyway), so they cannot all be held without the pool living on its slop; the rule holds on any pool size.
///   - unmanaged reservations: live reservations on datasets the catalog does not declare as airbag or guarantee (a hand-set reservation of
///     an old dataset): not counted in the rule above, reported by name so they are not forgotten.
fn oversubscription(m: &Manifest, zfs: &dyn Zfs, snap: &crate::plan::Snapshot) -> Vec<String> {
    let mut out = Vec::new();
    for pool in &m.pools {
        let mut held: u128 = 0;
        for d in m.datasets.iter().filter(|d| d.pool() == pool.as_str() && (d.airbag || d.guarantee)) {
            if let Some(v) = d.own.get("refreservation").and_then(|v| crate::canon::parse_size(v)) {
                held += v;
            }
        }
        let root = zfs.get(std::slice::from_ref(pool), &["used".to_string(), "available".to_string()]);
        if let Ok(got) = &root {
            let num = |k: &str| -> Option<u128> { got.get(pool)?.get(k)?.value.trim().parse().ok() };
            if let (Some(used), Some(avail)) = (num("used"), num("available")) {
                let size = used + avail;
                if held > size / 5 {
                    out.push(format!(
                        "oversubscribed: the floors and the airbag of pool {pool} add up to {held} bytes, more than a fifth of its {size} bytes"
                    ));
                }
            }
        }
        // live reservations outside the declared floors: filesystems only (a thick volume carries refreservation = volsize by default and is
        // not a hand-set floor), both reservation properties, up to five names with the property and value, sorted
        let declared: std::collections::BTreeSet<&str> = m
            .datasets
            .iter()
            .filter(|d| d.airbag || d.guarantee)
            .map(|d| d.name.as_str())
            .collect();
        // the live datasets are the ones the run already read (never below a runtime row: those are neither listed nor reported)
        if let Some(all) = snap.live.get(pool) {
            let names: Vec<String> = all
                .iter()
                .filter(|(n, t)| t.as_str() == "filesystem" && !declared.contains(n.as_str()))
                .map(|(n, _)| n.clone())
                .collect();
            let props = ["reservation".to_string(), "refreservation".to_string()];
            if let Ok(got) = zfs.get(&names, &props) {
                let mut loose: Vec<(String, &str, u128)> = Vec::new();
                for n in &names {
                    for prop in ["reservation", "refreservation"] {
                        let v = got
                            .get(n)
                            .and_then(|r| r.get(prop))
                            .and_then(|r| r.value.trim().parse::<u128>().ok())
                            .unwrap_or(0);
                        if v > 0 {
                            loose.push((n.clone(), prop, v));
                        }
                    }
                }
                if !loose.is_empty() {
                    let total: u128 = loose.iter().map(|(_, _, v)| v).sum();
                    let shown: Vec<String> = loose.iter().take(5).map(|(n, p, v)| format!("{n} {p}={v}")).collect();
                    let more = if loose.len() > 5 { format!(" and {} more", loose.len() - 5) } else { String::new() };
                    out.push(format!(
                        "unmanaged reservations in pool {pool}: {} setting(s) hold {total} bytes outside the catalog's floors ({}{more})",
                        loose.len(),
                        shown.join(", ")
                    ));
                }
            }
        }
    }
    out
}

fn mountpoint_of(d: &Dataset) -> &str {
    d.effective.get("mountpoint").map(String::as_str).unwrap_or("")
}

/// A declared filesystem whose mountpoint is a path ancestor of `d`'s and that is not mounted (a missing dataset counts as not mounted).
fn unmounted_path_ancestor(m: &Manifest, zfs: &dyn Zfs, d: &Dataset) -> Option<String> {
    let mine = mountpoint_of(d);
    for x in &m.datasets {
        if x.name == d.name || !should_mount(x) {
            continue;
        }
        let theirs = mountpoint_of(x);
        if !mine.starts_with(&format!("{theirs}/")) {
            continue;
        }
        // Held back only on a definite "no" or when the ancestor cannot be read at all (it does not exist): an ancestor whose state
        // this ZFS does not report is not guessed at.
        let down = match zfs.get(std::slice::from_ref(&x.name), &["mounted".to_string()]) {
            Ok(g) => g.get(&x.name).and_then(|r| r.get("mounted")).is_some_and(|r| r.value == "no"),
            Err(_) => true,
        };
        if down {
            return Some(x.name.clone());
        }
    }
    None
}

fn should_mount(d: &Dataset) -> bool {
    if d.is_volume() {
        return false;
    }
    let canmount = d
        .effective
        .get("canmount")
        .map(String::as_str)
        .unwrap_or("on");
    let mp = d
        .effective
        .get("mountpoint")
        .map(String::as_str)
        .unwrap_or("");
    canmount == "on" && mp.starts_with('/') && mp != "/"
}

pub fn run(m: &Manifest, zfs: &dyn Zfs, policy: &Policy, opts: RunOptions) -> Report {
    let mut report = Report {
        plan: Plan::default(),
        created: vec![],
        applied: vec![],
        refusals: vec![],
        errors: vec![],
        warnings: vec![],
    };
    let popts = Options {
        create: opts.create,
    };

    let snap = match gather(m, zfs) {
        Ok(s) => s,
        Err(e) => {
            report.errors.push(format!("cannot read the pools: {e}"));
            return report;
        }
    };
    let first = plan(m, &snap, policy, &popts);
    report.warnings.extend(oversubscription(m, zfs, &snap));

    let mut changed = false;
    let by_name: BTreeMap<&str, &Dataset> =
        m.datasets.iter().map(|d| (d.name.as_str(), d)).collect();

    let mut mount_refusals: Vec<Refusal> = Vec::new();
    // 1. Create. Parent first, stop a pool at its first failure.
    for pp in &first.pools {
        if pp.refusal.is_some() {
            continue;
        }
        for spec in &pp.creates {
            if let Err(e) = zfs.create(spec) {
                report
                    .errors
                    .push(format!("zfs create {} failed: {e}", spec.name));
                break;
            }
            changed = true;
            let d = by_name[spec.name.as_str()];
            // The properties that cannot be fixed later must now be what the catalog says.
            let check: Vec<String> = policy.explicit_at_create(d.is_volume()).to_vec();
            match zfs.get(std::slice::from_ref(&spec.name), &check) {
                Ok(got) => {
                    for k in &check {
                        let want = d.effective.get(k).map(String::as_str).unwrap_or("");
                        let have = got
                            .get(&spec.name)
                            .and_then(|r| r.get(k))
                            .map(|r| r.value.as_str())
                            .unwrap_or("?");
                        if canon(k, want, policy) != canon(k, have, policy) {
                            report.errors.push(format!(
                                "created-wrong: {} has {k}={have}, the catalog says {want}; it cannot be fixed without recreating the dataset",
                                spec.name
                            ));
                        }
                    }
                }
                Err(e) => report.errors.push(format!(
                    "cannot verify {} after creating it: {e}",
                    spec.name
                )),
            }
            report.created.push(Created {
                name: spec.name.clone(),
                props: spec.props.clone(),
                mounted: None,
            });
        }
    }

    // 1b. Mount what was just created, by MOUNTPOINT PATH (shortest first), after every creation: a dataset is mounted when told to
    // (mountCreated) or when the host's mount pass has evidently run (its parent is mounted), a run after boot would otherwise leave it
    // unmounted until the next reboot and whatever writes to its path fills the parent. Never over files (a refusal), and never before a
    // dataset whose mountpoint is a path ancestor of its own: mounting Y first would create the path on the parent filesystem, where
    // the later mount of X hides it. In early boot the parent is not mounted yet and the mount pass does all of it in its own order.
    let mut todo: Vec<usize> = (0..report.created.len()).collect();
    todo.sort_by_key(|&k| {
        let d = by_name[report.created[k].name.as_str()];
        (mountpoint_of(d).split('/').count(), d.name.clone())
    });
    for k in todo {
        let name = report.created[k].name.clone();
        let d = by_name[name.as_str()];
        if !should_mount(d) || !(opts.mount_created || parent_is_mounted(zfs, &name)) {
            continue;
        }
        let mp = mountpoint_of(d).to_string();
        if let Some(x) = unmounted_path_ancestor(m, zfs, d) {
            report.created[k].mounted = Some(false);
            report.warnings.push(format!("created {name}; not mounted now: {x}, whose mountpoint is above {mp}, is not mounted (left for the mount pass)"));
            continue;
        }
        match non_empty(&mp) {
            Some(n) => {
                report.created[k].mounted = Some(false);
                mount_refusals.push(Refusal {
                    scope: name.clone(),
                    reason: format!("created, but not mounted: {mp} holds {n} entries that a mount would hide"),
                });
            }
            None => match zfs.mount(&name) {
                Ok(()) => report.created[k].mounted = Some(true),
                Err(e) => {
                    report.created[k].mounted = Some(false);
                    report.warnings.push(format!("created {name} but could not mount it: {e}"));
                }
            },
        }
    }

    // 2. Apply, only in apply mode, only what the planner marked safe, parent first.
    if opts.mode == Mode::Apply {
        let after_create = if changed {
            match gather(m, zfs) {
                Ok(s) => Some(plan(m, &s, policy, &popts)),
                Err(e) => {
                    report
                        .errors
                        .push(format!("cannot re-read the pools after creating: {e}"));
                    None
                }
            }
        } else {
            None
        };
        let source = after_create.as_ref().unwrap_or(&first);
        for pp in &source.pools {
            if pp.refusal.is_some() {
                continue;
            }
            for d in pp
                .drift
                .iter()
                .filter(|d| d.class == DriftClass::Mutable && d.root)
                .filter(|d| {
                    m.apply_only.is_empty()
                        || (m.apply_only.iter().any(|c| c == "floor")
                            && d.property == "refreservation"
                            && by_name.get(d.dataset.as_str()).is_some_and(|x| x.guarantee))
                })
            {
                let (label, res) = match &d.action {
                    Action::Set(v) => ("set", zfs.set(&d.dataset, &d.property, v)),
                    Action::Inherit => ("inherit", zfs.inherit(&d.dataset, &d.property)),
                    Action::None => continue,
                };
                changed = true;
                report.applied.push(Applied {
                    dataset: d.dataset.clone(),
                    property: d.property.clone(),
                    action: label.to_string(),
                    want: d.want.clone(),
                    error: res.err(),
                    verified: false,
                });
            }
        }
        for a in report.applied.iter().filter(|a| a.error.is_some()) {
            report.errors.push(format!(
                "{} {} {} failed: {}",
                a.action,
                a.dataset,
                a.property,
                a.error.clone().unwrap_or_default()
            ));
        }
    }

    // 3. Report the state that is really there now.
    let final_plan = if changed {
        match gather(m, zfs) {
            Ok(s) => plan(m, &s, policy, &popts),
            Err(e) => {
                report.errors.push(format!("cannot re-read the pools: {e}"));
                first
            }
        }
    } else {
        first
    };
    // An applied change counts as verified when the dataset no longer drifts on that property.
    for a in report.applied.iter_mut().filter(|a| a.error.is_none()) {
        a.verified = !final_plan
            .pools
            .iter()
            .flat_map(|p| p.drift.iter())
            .any(|d| d.dataset == a.dataset && d.property == a.property);
        if !a.verified {
            report.errors.push(format!(
                "{} {}: still differs after {}",
                a.dataset, a.property, a.action
            ));
        }
    }
    report.refusals = refusals_of(&final_plan);
    report.refusals.extend(mount_refusals);
    report.plan = final_plan;
    report
}

#[cfg(test)]
pub mod fake {
    //! An in-memory pool that behaves like ZFS for the few things the tool depends on.
    use crate::model::Kind;
    use crate::zfs::{CreateSpec, PropRow, Props, Zfs};
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    #[derive(Default)]
    pub struct Calls {
        pub creates: Vec<String>,
        pub sets: Vec<(String, String, String)>,
        pub inherits: Vec<(String, String)>,
        pub mounts: Vec<String>,
    }

    type Local = BTreeMap<String, String>;

    pub struct FakeZfs {
        pub health: BTreeMap<String, String>,
        /// name -> (type, local properties)
        pub datasets: RefCell<BTreeMap<String, (String, Local)>>,
        pub calls: RefCell<Calls>,
        /// Every `list_level` call (its parents), in order.
        pub listings: RefCell<Vec<Vec<String>>>,
        /// Every `lookup` call.
        pub lookups: RefCell<Vec<String>>,
        pub fail_create: Option<String>,
        /// Make `zfs set` of this (dataset, property) fail the way a full pool does.
        pub fail_set: Option<(String, String)>,
        /// Make `zfs create` ignore one creation-time property (to prove created-wrong is caught).
        pub corrupt_on_create: Option<(String, String)>,
    }

    const NON_INHERITED: &[&str] = &[
        "canmount",
        "quota",
        "refquota",
        "reservation",
        "refreservation",
        "volsize",
        "volblocksize",
    ];

    impl FakeZfs {
        pub fn new(pool: &str, root_props: &[(&str, &str)]) -> FakeZfs {
            let mut ds = BTreeMap::new();
            ds.insert(
                pool.to_string(),
                (
                    "filesystem".to_string(),
                    root_props
                        .iter()
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect(),
                ),
            );
            FakeZfs {
                health: [(pool.to_string(), "ONLINE".to_string())].into(),
                datasets: RefCell::new(ds),
                calls: RefCell::new(Calls::default()),
                listings: RefCell::new(Vec::new()),
                lookups: RefCell::new(Vec::new()),
                fail_create: None,
                fail_set: None,
                corrupt_on_create: None,
            }
        }

        pub fn add(&self, name: &str, ty: &str, props: &[(&str, &str)]) {
            self.datasets.borrow_mut().insert(
                name.to_string(),
                (
                    ty.to_string(),
                    props
                        .iter()
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect(),
                ),
            );
        }

        fn resolve(&self, name: &str, prop: &str) -> PropRow {
            let ds = self.datasets.borrow();
            if let Some((_, local)) = ds.get(name) {
                if let Some(v) = local.get(prop) {
                    let src = if ["casesensitivity", "normalization", "utf8only"].contains(&prop) {
                        "-"
                    } else {
                        "local"
                    };
                    return PropRow {
                        value: v.clone(),
                        source: src.into(),
                    };
                }
            }
            if !NON_INHERITED.contains(&prop)
                && prop != "casesensitivity"
                && prop != "normalization"
                && prop != "utf8only"
            {
                let mut cur = name.to_string();
                while let Some(i) = cur.rfind('/') {
                    cur.truncate(i);
                    if let Some((_, l)) = ds.get(&cur) {
                        if let Some(v) = l.get(prop) {
                            return PropRow {
                                value: v.clone(),
                                source: format!("inherited from {cur}"),
                            };
                        }
                    }
                }
            }
            let default = match prop {
                "canmount" => "on",
                "quota" | "refquota" | "reservation" | "refreservation" => "0",
                _ => "-",
            };
            PropRow {
                value: default.into(),
                source: "default".into(),
            }
        }
    }

    impl Zfs for FakeZfs {
        fn pool_health(&self, pool: &str) -> Result<Option<String>, String> {
            Ok(self.health.get(pool).cloned())
        }
        fn list_level(&self, parents: &[String]) -> Result<BTreeMap<String, String>, String> {
            self.listings.borrow_mut().push(parents.to_vec());
            let ds = self.datasets.borrow();
            for p in parents {
                if !ds.contains_key(p) {
                    return Err(format!("dataset does not exist: {p}"));
                }
            }
            Ok(ds
                .iter()
                .filter(|(n, _)| {
                    parents.iter().any(|p| p == *n)
                        || n.rsplit_once('/').is_some_and(|(up, _)| parents.iter().any(|p| p == up))
                })
                .map(|(n, (t, _))| (n.clone(), t.clone()))
                .collect())
        }
        fn lookup(&self, name: &str) -> Result<Option<String>, String> {
            self.lookups.borrow_mut().push(name.to_string());
            Ok(self.datasets.borrow().get(name).map(|(t, _)| t.clone()))
        }
        fn supported(&self, _: &str, _: &str) -> Result<bool, String> {
            Ok(true)
        }
        fn get(&self, names: &[String], props: &[String]) -> Result<Props, String> {
            let mut out = Props::new();
            for n in names {
                if !self.datasets.borrow().contains_key(n) {
                    return Err(format!("dataset does not exist: {n}"));
                }
                for p in props {
                    out.entry(n.clone())
                        .or_default()
                        .insert(p.clone(), self.resolve(n, p));
                }
            }
            Ok(out)
        }
        fn create(&self, spec: &CreateSpec) -> Result<(), String> {
            if self.fail_create.as_deref() == Some(spec.name.as_str()) {
                return Err("simulated failure".into());
            }
            let parent = spec.name.rsplit_once('/').map(|x| x.0).ok_or("no parent")?;
            if !self.datasets.borrow().contains_key(parent) {
                return Err(format!("parent does not exist: {parent}"));
            }
            if self.datasets.borrow().contains_key(&spec.name) {
                return Err("dataset already exists".into());
            }
            let mut local: BTreeMap<String, String> = spec.props.iter().cloned().collect();
            if let Some((k, v)) = &self.corrupt_on_create {
                local.insert(k.clone(), v.clone());
            }
            if let Some(v) = &spec.volsize {
                local.insert("volsize".into(), v.clone());
                // Real ZFS reserves the whole volume unless `-s` is passed.
                if spec.kind == Kind::Volume && !local.contains_key("refreservation") {
                    if spec.sparse {
                        local.insert("refreservation".into(), "none".into());
                    } else {
                        local.insert("refreservation".into(), v.clone());
                    }
                }
            }
            // Creation-time properties not given explicitly are taken from the parent, as in ZFS.
            for k in ["casesensitivity", "normalization", "utf8only"] {
                if !local.contains_key(k) {
                    let v = self.resolve_creation(parent, k);
                    local.insert(k.into(), v);
                }
            }
            let ty = if spec.kind == Kind::Volume {
                "volume"
            } else {
                "filesystem"
            };
            self.datasets
                .borrow_mut()
                .insert(spec.name.clone(), (ty.into(), local));
            self.calls.borrow_mut().creates.push(spec.name.clone());
            Ok(())
        }
        fn set(&self, name: &str, prop: &str, value: &str) -> Result<(), String> {
            if self.fail_set.as_ref().is_some_and(|(n, p)| n == name && p == prop) {
                return Err("size is greater than available space".into());
            }
            let mut ds = self.datasets.borrow_mut();
            let e = ds.get_mut(name).ok_or("no such dataset")?;
            e.1.insert(prop.into(), value.into());
            self.calls
                .borrow_mut()
                .sets
                .push((name.into(), prop.into(), value.into()));
            Ok(())
        }
        fn inherit(&self, name: &str, prop: &str) -> Result<(), String> {
            let mut ds = self.datasets.borrow_mut();
            let e = ds.get_mut(name).ok_or("no such dataset")?;
            e.1.remove(prop);
            self.calls
                .borrow_mut()
                .inherits
                .push((name.into(), prop.into()));
            Ok(())
        }
        fn mount(&self, name: &str) -> Result<(), String> {
            self.calls.borrow_mut().mounts.push(name.into());
            if let Some((_, local)) = self.datasets.borrow_mut().get_mut(name) {
                local.insert("mounted".into(), "yes".into());
            }
            Ok(())
        }
    }

    impl FakeZfs {
        fn resolve_creation(&self, parent: &str, prop: &str) -> String {
            let ds = self.datasets.borrow();
            ds.get(parent)
                .and_then(|(_, l)| l.get(prop).cloned())
                .unwrap_or_default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeZfs;
    use super::*;
    use crate::model::tests::sample_json;

    const ROOT: &[(&str, &str)] = &[
        ("casesensitivity", "mixed"),
        ("normalization", "formC"),
        ("utf8only", "on"),
        ("acltype", "nfsv4"),
        ("recordsize", "1M"),
        ("mountpoint", "/tank"),
    ];

    fn setup() -> (Manifest, Policy) {
        let p = Policy::load().unwrap();
        (Manifest::parse(&sample_json(), &p).unwrap(), p)
    }

    fn opts(mode: Mode) -> RunOptions {
        RunOptions {
            mode,
            create: true,
            mount_created: true,
        }
    }

    #[test]
    fn creates_missing_datasets_parent_first_with_explicit_creation_props() {
        let (m, p) = setup();
        let z = FakeZfs::new("tank", ROOT);
        let r = run(&m, &z, &p, opts(Mode::Report));
        assert_eq!(z.calls.borrow().creates, ["tank/a", "tank/a/b"]);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.result(), "ok");
        assert_eq!(r.created.len(), 2);
        // Mounted exactly the datasets it created.
        assert_eq!(z.calls.borrow().mounts, ["tank/a", "tank/a/b"]);
        // Nothing but create and mount was called.
        assert!(z.calls.borrow().sets.is_empty() && z.calls.borrow().inherits.is_empty());
    }

    #[test]
    fn second_run_changes_nothing() {
        let (m, p) = setup();
        let z = FakeZfs::new("tank", ROOT);
        run(&m, &z, &p, opts(Mode::Report));
        let before = z.calls.borrow().creates.len();
        let r = run(&m, &z, &p, opts(Mode::Report));
        assert_eq!(z.calls.borrow().creates.len(), before);
        assert!(r.created.is_empty());
        assert_eq!(r.result(), "ok");
    }

    #[test]
    fn report_mode_reports_drift_and_changes_nothing() {
        let (m, p) = setup();
        let z = FakeZfs::new("tank", ROOT);
        run(&m, &z, &p, opts(Mode::Report));
        z.set("tank/a/b", "recordsize", "4K").unwrap();
        z.calls.borrow_mut().sets.clear();
        let r = run(&m, &z, &p, opts(Mode::Report));
        assert_eq!(r.result(), "drift");
        assert!(z.calls.borrow().sets.is_empty());
        assert_eq!(r.drift_roots().count(), 1);
        assert!(r.applied.is_empty());
        let live = z
            .get(&["tank/a/b".to_string()], &["recordsize".to_string()])
            .unwrap();
        assert_eq!(live["tank/a/b"]["recordsize"].value, "4K");
    }

    #[test]
    fn apply_mode_fixes_only_safe_drift_and_verifies() {
        let (m, p) = setup();
        let z = FakeZfs::new("tank", ROOT);
        run(&m, &z, &p, opts(Mode::Report));
        z.set("tank/a/b", "recordsize", "4K").unwrap(); // safe, declared by the catalog
        z.set("tank/a", "recordsize", "8K").unwrap(); // safe, the catalog inherits -> inherit
        z.set("tank/a/b", "mountpoint", "/x").unwrap(); // unsafe -> reported only
        z.calls.borrow_mut().sets.clear();
        let r = run(&m, &z, &p, opts(Mode::Apply));
        let c = z.calls.borrow();
        assert_eq!(
            c.sets,
            [(
                "tank/a/b".to_string(),
                "recordsize".to_string(),
                "128K".to_string()
            )]
        );
        assert_eq!(
            c.inherits,
            [("tank/a".to_string(), "recordsize".to_string())]
        );
        assert!(r.applied.iter().all(|a| a.verified), "{:?}", r.applied);
        // The mountpoint drift stays, as a manual item.
        let left: Vec<_> = r.drift_roots().collect();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].property, "mountpoint");
        assert_eq!(left[0].class, DriftClass::Manual);
        assert_eq!(r.result(), "drift");
    }

    #[test]
    fn immutable_drift_is_never_touched_even_in_apply_mode() {
        let (m, p) = setup();
        let z = FakeZfs::new("tank", ROOT);
        z.add(
            "tank/a",
            "filesystem",
            &[
                ("casesensitivity", "sensitive"),
                ("normalization", "none"),
                ("utf8only", "off"),
                ("acltype", "nfsv4"),
            ],
        );
        let r = run(&m, &z, &p, opts(Mode::Apply));
        let c = z.calls.borrow();
        assert!(c.sets.is_empty() && c.inherits.is_empty());
        assert!(r.drift_roots().any(|d| d.class == DriftClass::Immutable));
    }

    #[test]
    fn a_failed_create_stops_the_pool_and_is_an_error() {
        let (m, p) = setup();
        let mut z = FakeZfs::new("tank", ROOT);
        z.fail_create = Some("tank/a".into());
        let r = run(&m, &z, &p, opts(Mode::Report));
        assert_eq!(r.result(), "error");
        assert!(z.calls.borrow().creates.is_empty());
    }

    #[test]
    fn wrong_creation_time_property_after_create_is_flagged() {
        let (m, p) = setup();
        let mut z = FakeZfs::new("tank", ROOT);
        z.corrupt_on_create = Some(("utf8only".into(), "off".into()));
        let r = run(&m, &z, &p, opts(Mode::Report));
        assert!(r.errors.iter().any(|e| e.contains("created-wrong")));
        assert_eq!(r.result(), "error");
    }

    #[test]
    fn missing_pool_is_a_refusal_and_creates_nothing() {
        let (m, p) = setup();
        let mut z = FakeZfs::new("tank", ROOT);
        z.health.clear();
        let r = run(&m, &z, &p, opts(Mode::Apply));
        assert_eq!(r.result(), "refused");
        assert!(z.calls.borrow().creates.is_empty());
    }

    #[test]
    fn create_disabled_only_reports() {
        let (m, p) = setup();
        let z = FakeZfs::new("tank", ROOT);
        let r = run(
            &m,
            &z,
            &p,
            RunOptions {
                mode: Mode::Report,
                create: false,
                mount_created: false,
            },
        );
        assert!(z.calls.borrow().creates.is_empty());
        assert_eq!(r.missing_count(), 2);
        assert_eq!(r.result(), "drift");
    }

    #[test]
    fn sparse_volumes_take_no_reservation_thick_ones_do() {
        use crate::model::Kind;
        use crate::zfs::CreateSpec;
        let thin = CreateSpec {
            name: "tank/thin".into(),
            kind: Kind::Volume,
            sparse: true,
            volsize: Some("8M".into()),
            props: vec![("volblocksize".into(), "16K".into())],
        };
        let thick = CreateSpec {
            name: "tank/thick".into(),
            kind: Kind::Volume,
            sparse: false,
            volsize: Some("8M".into()),
            props: vec![("volblocksize".into(), "16K".into())],
        };
        let z = FakeZfs::new("tank", ROOT);
        z.create(&thin).unwrap();
        z.create(&thick).unwrap();
        let got = |n: &str| {
            z.get(&[n.to_string()], &["refreservation".to_string()])
                .unwrap()[n]["refreservation"]
                .value
                .clone()
        };
        assert_eq!(got("tank/thin"), "none");
        assert_eq!(got("tank/thick"), "8M");
    }

    fn rooted(mounted: &str) -> Vec<(&'static str, String)> {
        let mut v: Vec<(&'static str, String)> = ROOT.iter().map(|(k, v)| (*k, v.to_string())).collect();
        v.push(("mounted", mounted.to_string()));
        v
    }

    fn zfs_with_root(mounted: &str) -> FakeZfs {
        let props = rooted(mounted);
        let refs: Vec<(&str, &str)> = props.iter().map(|(k, v)| (*k, v.as_str())).collect();
        FakeZfs::new("tank", &refs)
    }

    fn late(mode: Mode) -> RunOptions {
        RunOptions { mode, create: true, mount_created: false }
    }

    #[test]
    fn a_run_after_the_mount_pass_mounts_what_it_creates_even_without_mount_created() {
        let (m, p) = setup();
        let z = zfs_with_root("yes");
        let r = run(&m, &z, &p, late(Mode::Report));
        assert!(r.errors.is_empty() && r.refusals.is_empty(), "{:?} {:?}", r.errors, r.refusals);
        assert_eq!(z.calls.borrow().mounts, ["tank/a", "tank/a/b"], "parent first");
    }

    #[test]
    fn a_run_in_early_boot_leaves_the_mounting_to_the_mount_pass() {
        let (m, p) = setup();
        let z = zfs_with_root("no");
        let r = run(&m, &z, &p, late(Mode::Report));
        assert!(r.errors.is_empty());
        assert!(z.calls.borrow().mounts.is_empty());
        assert_eq!(r.drift_roots().count(), 0, "nothing is expected to be mounted before the pass");
    }

    #[test]
    fn a_mountpoint_that_holds_files_is_refused_not_hidden() {
        let dir = std::env::temp_dir().join(format!("nixfs-zfs-mp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("data"), "x").unwrap();
        let text = sample_json().replace("\"mountpoint\":\"/tank/a/b\"", &format!("\"mountpoint\":\"{}\"", dir.display()));
        let p = Policy::load().unwrap();
        let m = Manifest::parse(&text, &p).unwrap();
        let z = zfs_with_root("yes");
        let r = run(&m, &z, &p, late(Mode::Report));
        assert_eq!(z.calls.borrow().mounts, ["tank/a"], "the dataset with files under its mountpoint is not mounted");
        assert_eq!(r.refusals.len(), 1);
        assert!(r.refusals[0].reason.contains("would hide"), "{}", r.refusals[0].reason);
        assert_eq!(r.result(), "refused");
        let _ = std::fs::remove_file(dir.join("data"));
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn a_declared_mounted_dataset_that_is_not_mounted_is_drift() {
        let (m, p) = setup();
        let z = zfs_with_root("yes");
        run(&m, &z, &p, opts(Mode::Report)); // creates and mounts everything
        z.datasets.borrow_mut().get_mut("tank/a/b").unwrap().1.insert("mounted".into(), "no".into());
        let r = run(&m, &z, &p, late(Mode::Report));
        let d: Vec<_> = r.drift_roots().filter(|d| d.property == "mounted").collect();
        assert_eq!(d.len(), 1);
        assert_eq!((d[0].dataset.as_str(), d[0].want.as_str(), d[0].have.as_str()), ("tank/a/b", "yes", "no"));
        assert_eq!(r.result(), "drift", "so a stamp is not refreshed");
    }


    #[test]
    fn a_dataset_is_not_mounted_before_the_dataset_whose_mountpoint_is_above_it() {
        // tank/c (mountpoint /tank/a/c, ZFS parent tank) is created while tank/a (mountpoint /tank/a) exists but is NOT mounted:
        // mounting tank/c first would put /tank/a/c on the parent filesystem, where the later mount of tank/a hides it.
        let text = sample_json().replace("tank/a/b", "tank/c").replace("\"mountpoint\":\"/tank/c\"", "\"mountpoint\":\"/tank/a/c\"");
        let p = Policy::load().unwrap();
        let m = Manifest::parse(&text, &p).unwrap();
        let z = zfs_with_root("yes");
        z.datasets.borrow_mut().insert(
            "tank/a".into(),
            ("filesystem".into(), [("mounted".to_string(), "no".to_string())].into()),
        );
        let r = run(&m, &z, &p, late(Mode::Report));
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert!(z.calls.borrow().creates.contains(&"tank/c".to_string()));
        assert!(z.calls.borrow().mounts.is_empty(), "{:?}", z.calls.borrow().mounts);
        assert!(r.warnings.iter().any(|w| w.contains("left for the mount pass")), "{:?}", r.warnings);
    }

    #[test]
    fn creations_are_mounted_shortest_mountpoint_first() {
        let (m, p) = setup();
        let z = zfs_with_root("yes");
        run(&m, &z, &p, late(Mode::Report));
        assert_eq!(z.calls.borrow().mounts, ["tank/a", "tank/a/b"]);
    }


    fn with_floor(gib: u32) -> Manifest {
        let text = sample_json()
            .replace("\"airbag\":false,\"demanded\":true", "\"airbag\":false,\"guarantee\":true,\"demanded\":true")
            .replace("\"own\":{\"recordsize\":\"128K\"}", &format!("\"own\":{{\"recordsize\":\"128K\",\"refreservation\":\"{gib}G\"}}"))
            .replace("\"mountpoint\":\"/tank/a/b\"", &format!("\"mountpoint\":\"/tank/a/b\",\"refreservation\":\"{gib}G\""));
        Manifest::parse(&text, &Policy::load().unwrap()).unwrap()
    }

    #[test]
    fn a_floor_that_cannot_be_raised_is_one_reported_failure_and_the_rest_still_applies() {
        let p = Policy::load().unwrap();
        let m = with_floor(5);
        let mut z = zfs_with_root("yes");
        run(&m, &z, &p, opts(Mode::Report)); // creates everything
        {
            let mut ds = z.datasets.borrow_mut();
            let live = &mut ds.get_mut("tank/a/b").unwrap().1;
            live.insert("refreservation".into(), "1G".into()); // the floor drifted down
            live.insert("recordsize".into(), "64K".into()); // and another mutable property drifted
        }
        z.fail_set = Some(("tank/a/b".into(), "refreservation".into()));
        let r = run(&m, &z, &p, late(Mode::Apply));
        let floor_errors: Vec<_> = r.errors.iter().filter(|e| e.contains("refreservation")).collect();
        assert_eq!(floor_errors.len(), 1, "{:?}", r.errors);
        assert!(floor_errors[0].contains("size is greater than available space"));
        assert!(
            z.calls.borrow().sets.iter().any(|(n, k, v)| n == "tank/a/b" && k == "recordsize" && v == "128K"),
            "the other property is still repaired: {:?}",
            z.calls.borrow().sets
        );
        assert_eq!(r.result(), "error");
    }

    #[test]
    fn floors_that_add_up_to_more_than_a_fifth_of_a_pool_are_a_finding() {
        let p = Policy::load().unwrap();
        // a pool of 20 GiB (used + available) and a floor of 15 GiB; a 1000 GiB pool holds 15 GiB well under a fifth
        let small = FakeZfs::new(
            "tank",
            &[("casesensitivity", "mixed"), ("normalization", "formC"), ("utf8only", "on"), ("acltype", "nfsv4"), ("recordsize", "1M"), ("mounted", "yes"), ("used", "5368709120"), ("available", "16106127360")],
        );
        let r = run(&with_floor(15), &small, &p, late(Mode::Report));
        assert!(r.warnings.iter().any(|w| w.contains("oversubscribed")), "{:?}", r.warnings);
        // the same floor on a 1000 GiB pool is fine
        let big = FakeZfs::new(
            "tank",
            &[("casesensitivity", "mixed"), ("normalization", "formC"), ("utf8only", "on"), ("acltype", "nfsv4"), ("recordsize", "1M"), ("mounted", "yes"), ("used", "5368709120"), ("available", "1073741824000")],
        );
        let r = run(&with_floor(15), &big, &p, late(Mode::Report));
        assert!(!r.warnings.iter().any(|w| w.contains("oversubscribed")), "{:?}", r.warnings);
    }


    #[test]
    fn a_hand_set_reservation_outside_the_floors_is_reported_by_name() {
        let p = Policy::load().unwrap();
        let z = zfs_with_root("yes");
        run(&with_floor(1), &z, &p, opts(Mode::Report)); // creates the declared datasets
        z.add("tank/old", "filesystem", &[("refreservation", "10737418240")]);
        let r = run(&with_floor(1), &z, &p, late(Mode::Report));
        let w: Vec<_> = r.warnings.iter().filter(|w| w.contains("unmanaged reservations")).collect();
        assert_eq!(w.len(), 1, "{:?}", r.warnings);
        assert!(w[0].contains("tank/old") && w[0].contains("10737418240"), "{}", w[0]);
        // the declared floor of tank/a/b is not "unmanaged"
        assert!(!w[0].contains("tank/a/b"), "{}", w[0]);
    }

    #[test]
    fn apply_only_floor_repairs_the_floor_and_leaves_other_drift_reported() {
        let p = Policy::load().unwrap();
        let mut m = with_floor(5);
        m.apply_only = vec!["floor".into()];
        let z = zfs_with_root("yes");
        run(&m, &z, &p, opts(Mode::Report)); // creates everything
        {
            let mut ds = z.datasets.borrow_mut();
            let live = &mut ds.get_mut("tank/a/b").unwrap().1;
            live.insert("refreservation".into(), "1G".into());
            live.insert("recordsize".into(), "64K".into());
        }
        let r = run(&m, &z, &p, late(Mode::Apply));
        let sets = z.calls.borrow().sets.clone();
        assert!(sets.iter().any(|(n, k, _)| n == "tank/a/b" && k == "refreservation"), "{sets:?}");
        assert!(!sets.iter().any(|(_, k, _)| k == "recordsize"), "{sets:?}");
        assert!(r.plan.pools.iter().flat_map(|p| p.drift.iter()).any(|d| d.property == "recordsize"), "other drift stays reported");
    }

    #[test]
    fn a_thick_volume_is_not_an_unmanaged_reservation_and_plain_reservation_is_found() {
        let p = Policy::load().unwrap();
        let z = zfs_with_root("yes");
        run(&with_floor(1), &z, &p, opts(Mode::Report));
        z.add("tank/vol", "volume", &[("refreservation", "10737418240")]);
        let r = run(&with_floor(1), &z, &p, late(Mode::Report));
        assert!(!r.warnings.iter().any(|w| w.contains("unmanaged reservations")), "{:?}", r.warnings);
        z.add("tank/old", "filesystem", &[("reservation", "4096")]);
        let r = run(&with_floor(1), &z, &p, late(Mode::Report));
        let w: Vec<_> = r.warnings.iter().filter(|w| w.contains("unmanaged reservations")).collect();
        assert_eq!(w.len(), 1, "{:?}", r.warnings);
        assert!(w[0].contains("tank/old reservation=4096") && !w[0].contains("tank/vol"), "{}", w[0]);
    }

    #[test]
    fn the_unmanaged_list_shows_five_names_and_counts_the_rest() {
        let p = Policy::load().unwrap();
        let z = zfs_with_root("yes");
        run(&with_floor(1), &z, &p, opts(Mode::Report));
        for i in 0..7 {
            z.add(&format!("tank/old{i}"), "filesystem", &[("refreservation", "4096")]);
        }
        let r = run(&with_floor(1), &z, &p, late(Mode::Report));
        let w = r.warnings.iter().find(|w| w.contains("unmanaged reservations")).unwrap();
        assert!(w.contains("and 2 more") && w.contains("tank/old0 refreservation=4096"), "{}", w);
    }

}
