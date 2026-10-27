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

    let mut changed = false;
    let by_name: BTreeMap<&str, &Dataset> =
        m.datasets.iter().map(|d| (d.name.as_str(), d)).collect();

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
            let mut mounted = None;
            if opts.mount_created && should_mount(d) {
                match zfs.mount(&spec.name) {
                    Ok(()) => mounted = Some(true),
                    Err(e) => {
                        mounted = Some(false);
                        report
                            .warnings
                            .push(format!("created {} but could not mount it: {e}", spec.name));
                    }
                }
            }
            report.created.push(Created {
                name: spec.name.clone(),
                props: spec.props.clone(),
                mounted,
            });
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
        pub fail_create: Option<String>,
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
                fail_create: None,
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
        fn list(&self, pool: &str) -> Result<BTreeMap<String, String>, String> {
            Ok(self
                .datasets
                .borrow()
                .iter()
                .filter(|(n, _)| *n == pool || n.starts_with(&format!("{pool}/")))
                .map(|(n, (t, _))| (n.clone(), t.clone()))
                .collect())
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
}
