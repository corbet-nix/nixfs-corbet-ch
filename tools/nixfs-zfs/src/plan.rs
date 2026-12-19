// SPDX-License-Identifier: MIT OR Apache-2.0
//! Reading the live pools (`gather`) and deciding what to do about them (`plan`). The planner is
//! a pure function of the manifest and the snapshot, so every rule is unit-testable without ZFS.

use crate::canon::{canon, parse_size};
use crate::model::{Dataset, Manifest};
use crate::policy::Policy;
use crate::zfs::{CreateSpec, Props, Zfs};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DriftClass {
    /// Safe to change in apply mode.
    Mutable,
    /// Changing it live is unsafe or needs a human; never applied.
    Manual,
    /// Fixed at creation; only recreating the dataset can change it. Never touched.
    Immutable,
}

impl DriftClass {
    pub fn name(self) -> &'static str {
        match self {
            DriftClass::Mutable => "mutable",
            DriftClass::Manual => "manual",
            DriftClass::Immutable => "immutable",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Action {
    None,
    Set(String),
    Inherit,
}

#[derive(Clone, Debug)]
pub struct Drift {
    pub dataset: String,
    pub property: String,
    pub want: String,
    pub have: String,
    pub source: String,
    pub class: DriftClass,
    /// False when the live value is only inherited from an ancestor that is reported itself.
    pub root: bool,
    pub action: Action,
}

#[derive(Clone, Debug)]
pub struct Missing {
    pub name: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default)]
pub struct PoolPlan {
    pub pool: String,
    pub health: Option<String>,
    pub refusal: Option<String>,
    pub creates: Vec<CreateSpec>,
    pub missing: Vec<Missing>,
    pub drift: Vec<Drift>,
    pub present: usize,
    pub present_undemanded: Vec<String>,
    pub unexpected: Vec<String>,
    pub refused_datasets: Vec<Missing>,
    pub notes: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Plan {
    pub pools: Vec<PoolPlan>,
}

pub struct Snapshot {
    pub health: BTreeMap<String, Option<String>>,
    pub live: BTreeMap<String, BTreeMap<String, String>>,
    pub props: Props,
    pub unsupported: BTreeSet<String>,
}

pub struct Options {
    pub create: bool,
}

/// How many datasets one `zfs list -d 1` names at most (the command line stays short; a level wider than this takes several listings).
pub const LIST_BATCH: usize = 100;

/// The live datasets of one pool that the catalog's `children = "runtime"` rows do not hide, read LEVEL BY LEVEL: one `zfs list -d 1`
/// (batched, `LIST_BATCH` names) per level of the tree, listing each dataset of the level with its direct children. A dataset that is
/// a runtime row is recorded but never listed below, so what software made under it (tens of thousands of container-runtime layers) costs nothing.
/// The cost is bounded by the declared tree: about one listing per level and 100 datasets, never a walk of the whole pool.
/// A declared dataset below a runtime row (a hand-written catalog may have one) is looked up by name, one listing each.
/// The result is what a recursive listing would give, minus everything below a runtime row that no row declares.
pub fn read_live(m: &Manifest, zfs: &dyn Zfs, pool: &str) -> Result<BTreeMap<String, String>, String> {
    let mut live: BTreeMap<String, String> = BTreeMap::new();
    let mut listed: BTreeSet<String> = BTreeSet::new();
    let mut level: Vec<String> = vec![pool.to_string()];
    while !level.is_empty() {
        let mut next: Vec<String> = Vec::new();
        for batch in level.chunks(LIST_BATCH) {
            for name in batch {
                listed.insert(name.clone());
            }
            for (name, ty) in zfs.list_level(batch)? {
                if ty == "filesystem" && !listed.contains(&name) && !m.runtime.iter().any(|r| r == &name) {
                    next.push(name.clone());
                }
                live.insert(name, ty);
            }
        }
        next.sort();
        next.dedup();
        level = next;
    }
    for d in m.datasets.iter().filter(|d| d.pool() == pool) {
        if !live.contains_key(&d.name) && m.is_under_runtime(&d.name) {
            if let Some(ty) = zfs.lookup(&d.name)? {
                live.insert(d.name.clone(), ty);
            }
        }
    }
    Ok(live)
}

/// Read everything the planner needs. Read-only. A pool that is missing or unhealthy is recorded
/// and not read further.
pub fn gather(m: &Manifest, zfs: &dyn Zfs) -> Result<Snapshot, String> {
    let mut health = BTreeMap::new();
    let mut live = BTreeMap::new();
    let mut ok_pools: Vec<&String> = Vec::new();
    for pool in &m.pools {
        let h = zfs.pool_health(pool)?;
        let usable = matches!(h.as_deref(), Some("ONLINE") | Some("DEGRADED"));
        health.insert(pool.clone(), h);
        if usable {
            live.insert(pool.clone(), read_live(m, zfs, pool)?);
            ok_pools.push(pool);
        }
    }

    // Which of the wanted properties does this OpenZFS know? One cheap probe per property.
    let wanted: BTreeSet<&String> = m.datasets.iter().flat_map(|d| d.effective.keys()).collect();
    let mut unsupported = BTreeSet::new();
    if let Some(first) = ok_pools.first() {
        for p in wanted {
            if !zfs.supported(first, p)? {
                unsupported.insert(p.clone());
            }
        }
    }

    // Read the wanted properties of every wanted dataset that exists.
    let mut props_wanted: Vec<String> = m
        .datasets
        .iter()
        .flat_map(|d| d.effective.keys().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|p| !unsupported.contains(p))
        .collect();
    // The mount state is read for every wanted filesystem, so a declared-mounted dataset that is not mounted shows as drift.
    for extra in ["mounted", "canmount", "mountpoint"] {
        if !props_wanted.iter().any(|p| p == extra) {
            props_wanted.push(extra.to_string());
        }
    }
    // A sparse volume wants no reservation, but a thick live one shows it as refreservation;
    // read it so the plan can report that drift even though the catalog states nothing.
    if m.datasets.iter().any(|d| d.sparse && d.is_volume())
        && !unsupported.contains("refreservation")
    {
        if !props_wanted.iter().any(|p| p == "refreservation") {
            props_wanted.push("refreservation".to_string());
        }
    }
    let mut names: Vec<String> = Vec::new();
    for d in &m.datasets {
        if live.get(d.pool()).is_some_and(|l| l.contains_key(&d.name)) {
            names.push(d.name.clone());
        }
    }
    let props = if names.is_empty() || props_wanted.is_empty() {
        Props::new()
    } else {
        zfs.get(&names, &props_wanted)?
    };
    Ok(Snapshot {
        health,
        live,
        props,
        unsupported,
    })
}

fn drift_class(p: &Policy, d: &Dataset, prop: &str, want: &str, have: &str) -> DriftClass {
    if p.is_creation_only(prop) {
        return DriftClass::Immutable;
    }
    if prop == "volsize" {
        // Growing is safe; shrinking can destroy data.
        let (w, h) = (parse_size(want), parse_size(have));
        return match (w, h) {
            (Some(w), Some(h)) if w > h => DriftClass::Mutable,
            _ => DriftClass::Manual,
        };
    }
    if p.reservation_only_on_airbag.contains(prop) && (d.airbag || (d.guarantee && prop == "refreservation")) {
        return DriftClass::Mutable;
    }
    if p.is_apply_safe(prop) {
        DriftClass::Mutable
    } else {
        DriftClass::Manual
    }
}

pub fn plan(m: &Manifest, snap: &Snapshot, policy: &Policy, opts: &Options) -> Plan {
    let mut out = Plan::default();
    for pool in &m.pools {
        let mut pp = PoolPlan {
            pool: pool.clone(),
            health: snap.health.get(pool).cloned().flatten(),
            ..Default::default()
        };
        match pp.health.as_deref() {
            None => pp.refusal = Some(format!("pool '{pool}' is not imported or does not exist")),
            Some("ONLINE") | Some("DEGRADED") => {}
            Some(h) => pp.refusal = Some(format!("pool '{pool}' is {h}; refusing to touch it")),
        }
        if pp.refusal.is_some() {
            out.pools.push(pp);
            continue;
        }
        let live = &snap.live[pool];
        // Datasets that exist or are about to exist; children of anything else are blocked.
        let mut available: BTreeSet<String> = BTreeSet::new();
        let closure: BTreeSet<&str> = m
            .datasets
            .iter()
            .filter(|d| d.pool() == pool)
            .map(|d| d.name.as_str())
            .collect();

        for d in m.datasets.iter().filter(|d| d.pool() == pool) {
            if let Some(bad) = d.effective.keys().find(|k| snap.unsupported.contains(*k)) {
                pp.notes.push(format!(
                    "{}: property {bad} is not known to this OpenZFS and is not compared",
                    d.name
                ));
            }
            match live.get(&d.name) {
                Some(t) if t != d.kind.zfs_type() => {
                    pp.refused_datasets.push(Missing {
                        name: d.name.clone(),
                        reason: format!("exists as a {t}, the catalog says {}", d.kind.zfs_type()),
                    });
                }
                Some(_) => {
                    available.insert(d.name.clone());
                    pp.present += 1;
                    compare(d, snap, policy, &mut pp);
                }
                None => {
                    let parent_ok = d.parent().is_none_or(|p| available.contains(p));
                    if !parent_ok {
                        pp.missing.push(Missing {
                            name: d.name.clone(),
                            reason: "its parent is missing and cannot be created".into(),
                        });
                    } else if !d.auto_create {
                        pp.missing.push(Missing {
                            name: d.name.clone(),
                            reason: "create=manual: a human or another mechanism creates it".into(),
                        });
                    } else if !opts.create {
                        pp.missing.push(Missing {
                            name: d.name.clone(),
                            reason: "creation is disabled".into(),
                        });
                    } else if let Some(bad) =
                        d.effective.keys().find(|k| snap.unsupported.contains(*k))
                    {
                        pp.refused_datasets.push(Missing {
                            name: d.name.clone(),
                            reason: format!("this OpenZFS does not know property {bad}; refusing to create it without"),
                        });
                    } else {
                        available.insert(d.name.clone());
                        pp.creates.push(create_spec(d, policy));
                    }
                }
            }
        }

        // Datasets nobody asked for: reported, never touched.
        for name in live.keys() {
            if closure.contains(name.as_str()) {
                continue;
            }
            if m.is_under_runtime(name) {
                continue;
            }
            if m.catalog.contains(name) {
                pp.present_undemanded.push(name.clone());
            } else {
                pp.unexpected.push(name.clone());
            }
        }
        out.pools.push(pp);
    }
    out
}

/// Has the host's mount pass run for this pool? Judged by the pool's root dataset: when it is declared mounted and is not, the
/// service runs in early boot (before `zfs-mount`), and nothing below it can be expected to be mounted yet.
fn mount_pass_done(snap: &Snapshot, pool: &str) -> bool {
    let Some(r) = snap.props.get(pool) else {
        return true;
    };
    let get = |k: &str| r.get(k).map(|x| x.value.as_str()).unwrap_or("-");
    !(get("canmount") == "on" && get("mountpoint").starts_with('/') && get("mounted") == "no")
}

/// A filesystem that the catalog declares mounted (canmount on, a path as mountpoint) but that is not mounted. Created datasets that
/// the service could not or would not mount end up here, and a dataset written to while unmounted silently fills its parent.
fn unmounted_drift(d: &Dataset, snap: &Snapshot) -> Option<Drift> {
    if d.is_volume() {
        return None;
    }
    let eff = |k: &str| d.effective.get(k).map(String::as_str);
    let mp = eff("mountpoint").unwrap_or("");
    if eff("canmount").unwrap_or("on") != "on" || !mp.starts_with('/') || mp == "/" {
        return None;
    }
    let mounted = snap.props.get(&d.name)?.get("mounted")?;
    if mounted.value != "no" || !mount_pass_done(snap, d.pool()) {
        return None;
    }
    Some(Drift {
        dataset: d.name.clone(),
        property: "mounted".to_string(),
        want: "yes".to_string(),
        have: "no".to_string(),
        source: "-".to_string(),
        class: DriftClass::Manual,
        root: true,
        action: Action::None,
    })
}

fn compare(d: &Dataset, snap: &Snapshot, policy: &Policy, pp: &mut PoolPlan) {
    if let Some(x) = unmounted_drift(d, snap) {
        pp.drift.push(x);
    }
    let rows = snap.props.get(&d.name);
    for (prop, want) in &d.effective {
        if snap.unsupported.contains(prop) {
            continue;
        }
        let row = rows.and_then(|r| r.get(prop));
        let (have, source) = match row {
            Some(r) => (r.value.clone(), r.source.clone()),
            None => ("-".to_string(), "-".to_string()),
        };
        if canon(prop, want, policy) == canon(prop, &have, policy) {
            continue;
        }
        let class = drift_class(policy, d, prop, want, &have);
        let declared = d.own.contains_key(prop);
        let inherited_here = source.starts_with("inherited");
        let root = declared || !inherited_here;
        let action = if class == DriftClass::Mutable && root {
            if declared {
                Action::Set(want.clone())
            } else if source == "local" || source == "received" {
                Action::Inherit
            } else {
                Action::None
            }
        } else {
            Action::None
        };
        pp.drift.push(Drift {
            dataset: d.name.clone(),
            property: prop.clone(),
            want: want.clone(),
            have,
            source,
            class,
            root,
            action,
        });
    }
    // A declared sparse volume states no reservation; a live one holding one drifts.
    if d.sparse && d.is_volume() && !d.effective.contains_key("refreservation") {
        if let Some(r) = rows.and_then(|r| r.get("refreservation")) {
            if canon("refreservation", "none", policy) != canon("refreservation", &r.value, policy)
            {
                let class = drift_class(policy, d, "refreservation", "none", &r.value);
                pp.drift.push(Drift {
                    dataset: d.name.clone(),
                    property: "refreservation".to_string(),
                    want: "none".to_string(),
                    have: r.value.clone(),
                    source: r.source.clone(),
                    class,
                    root: true,
                    action: Action::None,
                });
            }
        }
    }
}

/// What `zfs create` needs: the catalog's own properties for this entry plus the creation-time
/// properties and the ACL type, set explicitly from their effective values.
pub fn create_spec(d: &Dataset, policy: &Policy) -> CreateSpec {
    let mut props: BTreeMap<String, String> = d.own.clone();
    for k in policy.explicit_at_create(d.is_volume()) {
        if let Some(v) = d.effective.get(k) {
            props.insert(k.clone(), v.clone());
        }
    }
    let volsize = if d.is_volume() {
        props
            .remove("volsize")
            .or_else(|| d.effective.get("volsize").cloned())
    } else {
        None
    };
    CreateSpec {
        name: d.name.clone(),
        kind: d.kind,
        sparse: d.sparse && d.is_volume(),
        volsize,
        props: props.into_iter().collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tests::sample_json;
    use crate::zfs::PropRow;

    fn fixture() -> (Manifest, Policy) {
        let p = Policy::load().unwrap();
        (Manifest::parse(&sample_json(), &p).unwrap(), p)
    }

    fn row(v: &str, s: &str) -> PropRow {
        PropRow {
            value: v.into(),
            source: s.into(),
        }
    }

    fn live_props(name: &str, rs: &str, src: &str) -> BTreeMap<String, PropRow> {
        let mut m = BTreeMap::new();
        for (k, v) in [
            ("casesensitivity", "mixed"),
            ("normalization", "formC"),
            ("utf8only", "on"),
            ("acltype", "nfsv4"),
        ] {
            m.insert(k.to_string(), row(v, "-"));
        }
        m.insert("recordsize".into(), row(rs, src));
        m.insert(
            "mountpoint".into(),
            row(&format!("/{name}"), "inherited from tank"),
        );
        m
    }

    fn snap(live: &[(&str, &str)], props: Props) -> Snapshot {
        let mut l = BTreeMap::new();
        for (n, t) in live {
            l.insert(n.to_string(), t.to_string());
        }
        Snapshot {
            health: [("tank".to_string(), Some("ONLINE".to_string()))].into(),
            live: [("tank".to_string(), l)].into(),
            props,
            unsupported: BTreeSet::new(),
        }
    }

    #[test]
    fn missing_child_under_missing_parent_creates_the_parent_first() {
        let (m, p) = fixture();
        let s = snap(
            &[("tank", "filesystem")],
            [("tank".to_string(), live_props("tank", "1048576", "local"))].into(),
        );
        let plan = plan(&m, &s, &p, &Options { create: true });
        let pp = &plan.pools[0];
        let names: Vec<&str> = pp.creates.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["tank/a", "tank/a/b"]);
        // Creation-time properties are explicit on every created dataset, even where they only inherit.
        let a = &pp.creates[0];
        for k in ["casesensitivity", "normalization", "utf8only", "acltype"] {
            assert!(a.props.iter().any(|(n, _)| n == k), "{k} missing on tank/a");
        }
        let b = &pp.creates[1];
        assert!(b
            .props
            .contains(&("recordsize".to_string(), "128K".to_string())));
        assert!(
            !b.props.iter().any(|(n, _)| n == "mountpoint"),
            "inherited mountpoint must not be passed"
        );
    }

    #[test]
    fn drift_is_classified_and_actions_are_planned() {
        let (m, p) = fixture();
        let mut props = Props::new();
        props.insert("tank".into(), live_props("tank", "1048576", "local"));
        props.insert(
            "tank/a".into(),
            live_props("tank/a", "1048576", "inherited from tank"),
        );
        let mut b = live_props("tank/a/b", "4096", "local"); // declared 128K, live 4K
        b.insert("utf8only".into(), row("off", "-")); // creation-time drift
        b.insert("mountpoint".into(), row("/elsewhere", "local")); // unsafe to change
        props.insert("tank/a/b".into(), b);
        let s = snap(
            &[
                ("tank", "filesystem"),
                ("tank/a", "filesystem"),
                ("tank/a/b", "filesystem"),
            ],
            props,
        );
        let plan = plan(&m, &s, &p, &Options { create: true });
        let pp = &plan.pools[0];
        assert!(pp.creates.is_empty());
        let by = |prop: &str| pp.drift.iter().find(|d| d.property == prop).unwrap();
        assert_eq!(by("recordsize").class, DriftClass::Mutable);
        assert_eq!(by("recordsize").action, Action::Set("128K".into()));
        assert_eq!(by("utf8only").class, DriftClass::Immutable);
        assert_eq!(by("utf8only").action, Action::None);
        assert_eq!(by("mountpoint").class, DriftClass::Manual);
        assert_eq!(by("mountpoint").action, Action::None);
    }

    #[test]
    fn local_value_that_the_catalog_inherits_is_planned_as_inherit() {
        let (m, p) = fixture();
        let mut props = Props::new();
        props.insert("tank".into(), live_props("tank", "1048576", "local"));
        props.insert("tank/a".into(), live_props("tank/a", "8192", "local")); // catalog: inherits 1M
        props.insert("tank/a/b".into(), live_props("tank/a/b", "131072", "local"));
        let s = snap(
            &[
                ("tank", "filesystem"),
                ("tank/a", "filesystem"),
                ("tank/a/b", "filesystem"),
            ],
            props,
        );
        let plan = plan(&m, &s, &p, &Options { create: true });
        let d = plan.pools[0]
            .drift
            .iter()
            .find(|d| d.dataset == "tank/a" && d.property == "recordsize")
            .unwrap();
        assert_eq!(d.action, Action::Inherit);
        assert!(d.root);
    }

    #[test]
    fn inherited_consequence_is_not_a_root() {
        let (m, p) = fixture();
        let mut props = Props::new();
        props.insert("tank".into(), live_props("tank", "65536", "local")); // root drifted
        props.insert(
            "tank/a".into(),
            live_props("tank/a", "65536", "inherited from tank"),
        );
        props.insert("tank/a/b".into(), live_props("tank/a/b", "131072", "local"));
        let s = snap(
            &[
                ("tank", "filesystem"),
                ("tank/a", "filesystem"),
                ("tank/a/b", "filesystem"),
            ],
            props,
        );
        let plan = plan(&m, &s, &p, &Options { create: true });
        let pp = &plan.pools[0];
        let a = pp
            .drift
            .iter()
            .find(|d| d.dataset == "tank/a" && d.property == "recordsize")
            .unwrap();
        assert!(!a.root);
        assert_eq!(a.action, Action::None);
        let r = pp
            .drift
            .iter()
            .find(|d| d.dataset == "tank" && d.property == "recordsize")
            .unwrap();
        assert!(r.root);
    }

    #[test]
    fn refuses_a_pool_that_is_not_there_or_not_healthy() {
        let (m, p) = fixture();
        let mut s = snap(&[], Props::new());
        s.health.insert("tank".into(), None);
        let pl = plan(&m, &s, &p, &Options { create: true });
        assert!(pl.pools[0].refusal.is_some());
        assert!(pl.pools[0].creates.is_empty());
        s.health.insert("tank".into(), Some("FAULTED".into()));
        let pl = plan(&m, &s, &p, &Options { create: true });
        assert!(pl.pools[0].refusal.as_ref().unwrap().contains("FAULTED"));
    }

    #[test]
    fn type_mismatch_is_refused_not_recreated() {
        let (m, p) = fixture();
        let mut props = Props::new();
        props.insert("tank".into(), live_props("tank", "1048576", "local"));
        let s = snap(&[("tank", "filesystem"), ("tank/a", "volume")], props);
        let pl = plan(&m, &s, &p, &Options { create: true });
        let pp = &pl.pools[0];
        assert_eq!(pp.refused_datasets.len(), 1);
        assert!(
            pp.creates.is_empty(),
            "children of a refused dataset must not be created"
        );
        assert_eq!(pp.missing.len(), 1);
    }

    #[test]
    fn extras_are_reported_not_touched() {
        let (m, p) = fixture();
        let mut props = Props::new();
        props.insert("tank".into(), live_props("tank", "1048576", "local"));
        props.insert(
            "tank/a".into(),
            live_props("tank/a", "1048576", "inherited from tank"),
        );
        props.insert("tank/a/b".into(), live_props("tank/a/b", "131072", "local"));
        let mut s = snap(
            &[
                ("tank", "filesystem"),
                ("tank/a", "filesystem"),
                ("tank/a/b", "filesystem"),
                ("tank/stray", "filesystem"),
            ],
            props,
        );
        let pl = plan(&m, &s, &p, &Options { create: true });
        assert_eq!(pl.pools[0].unexpected, ["tank/stray"]);
        assert!(pl.pools[0].drift.is_empty());
        // In the catalog but not demanded:
        let mut m2 = m.clone();
        m2.catalog.insert("tank/stray".into());
        let pl = plan(&m2, &s, &p, &Options { create: true });
        assert_eq!(pl.pools[0].present_undemanded, ["tank/stray"]);
        // Under a runtime subtree: ignored.
        m2.runtime.push("tank/a/b".into());
        s.live
            .get_mut("tank")
            .unwrap()
            .insert("tank/a/b/layer1".into(), "filesystem".into());
        let pl = plan(&m2, &s, &p, &Options { create: true });
        assert!(pl.pools[0].unexpected.is_empty());
    }

    #[test]
    fn creation_disabled_reports_missing() {
        let (m, p) = fixture();
        let s = snap(
            &[("tank", "filesystem")],
            [("tank".to_string(), live_props("tank", "1048576", "local"))].into(),
        );
        let pl = plan(&m, &s, &p, &Options { create: false });
        assert!(pl.pools[0].creates.is_empty());
        assert_eq!(pl.pools[0].missing.len(), 2);
    }

    #[test]
    fn volsize_may_grow_but_never_shrink() {
        let p = Policy::load().unwrap();
        let d = Dataset {
            name: "tank/v".into(),
            kind: crate::model::Kind::Volume,
            sparse: false,
            auto_create: true,
            airbag: false,
            guarantee: false,
            demanded: true,
            own: BTreeMap::new(),
            effective: BTreeMap::new(),
        };
        assert_eq!(
            drift_class(&p, &d, "volsize", "2G", "1G"),
            DriftClass::Mutable
        );
        assert_eq!(
            drift_class(&p, &d, "volsize", "1G", "2G"),
            DriftClass::Manual
        );
    }

    #[test]
    fn a_guarantee_floor_is_repairable_a_reservation_on_it_is_not_a_floor() {
        let p = Policy::load().unwrap();
        let mut d = sparse_volume("tank/v");
        d.sparse = false;
        d.guarantee = true;
        assert_eq!(drift_class(&p, &d, "refreservation", "5G", "none"), DriftClass::Mutable);
        let plain = Dataset { guarantee: false, ..d.clone() };
        assert_ne!(drift_class(&p, &plain, "refreservation", "5G", "none"), DriftClass::Mutable);
    }

    fn sparse_volume(name: &str) -> Dataset {
        Dataset {
            name: name.into(),
            kind: crate::model::Kind::Volume,
            sparse: true,
            auto_create: true,
            airbag: false,
            guarantee: false,
            demanded: true,
            own: [("volsize".to_string(), "8M".to_string())].into(),
            effective: [
                ("volsize".to_string(), "8M".to_string()),
                ("volblocksize".to_string(), "16K".to_string()),
            ]
            .into(),
        }
    }

    #[test]
    fn sparse_volume_create_spec_carries_the_flag() {
        let p = Policy::load().unwrap();
        let spec = create_spec(&sparse_volume("tank/v"), &p);
        assert!(spec.sparse);
        assert_eq!(spec.volsize.as_deref(), Some("8M"));
        let mut plain = sparse_volume("tank/v");
        plain.sparse = false;
        assert!(!create_spec(&plain, &p).sparse);
    }

    #[test]
    fn live_thick_reservation_on_a_sparse_volume_is_drift() {
        let p = Policy::load().unwrap();
        let mut m = Manifest::parse(&sample_json(), &p).unwrap();
        m.datasets.push(sparse_volume("tank/v"));
        m.pools = vec!["tank".to_string()];
        let live_types: BTreeMap<String, String> = [
            ("tank".to_string(), "filesystem".to_string()),
            ("tank/a".to_string(), "filesystem".to_string()),
            ("tank/a/b".to_string(), "filesystem".to_string()),
            ("tank/v".to_string(), "volume".to_string()),
        ]
        .into();
        let mut props = Props::new();
        props.insert("tank".into(), live_props("tank", "1048576", "local"));
        props.insert(
            "tank/a".into(),
            live_props("tank/a", "1048576", "inherited from tank"),
        );
        props.insert("tank/a/b".into(), live_props("tank/a/b", "131072", "local"));
        let mut v = BTreeMap::new();
        v.insert("volsize".into(), row("8388608", "local"));
        v.insert("volblocksize".into(), row("16384", "-"));
        v.insert("refreservation".into(), row("8388608", "local"));
        props.insert("tank/v".into(), v);
        let s = Snapshot {
            health: [("tank".to_string(), Some("ONLINE".to_string()))].into(),
            live: [("tank".to_string(), live_types)].into(),
            props,
            unsupported: BTreeSet::new(),
        };
        let pl = plan(&m, &s, &p, &Options { create: true });
        let d = pl.pools[0]
            .drift
            .iter()
            .find(|d| d.dataset == "tank/v" && d.property == "refreservation")
            .expect("expected refreservation drift");
        assert_eq!(d.want, "none");
        assert_eq!(d.action, Action::None);
    }

    #[test]
    fn live_sparse_volume_without_reservation_does_not_drift() {
        let p = Policy::load().unwrap();
        let mut m = Manifest::parse(&sample_json(), &p).unwrap();
        m.datasets.push(sparse_volume("tank/v"));
        let live_types: BTreeMap<String, String> = [
            ("tank".to_string(), "filesystem".to_string()),
            ("tank/a".to_string(), "filesystem".to_string()),
            ("tank/a/b".to_string(), "filesystem".to_string()),
            ("tank/v".to_string(), "volume".to_string()),
        ]
        .into();
        let mut props = Props::new();
        props.insert("tank".into(), live_props("tank", "1048576", "local"));
        props.insert(
            "tank/a".into(),
            live_props("tank/a", "1048576", "inherited from tank"),
        );
        props.insert("tank/a/b".into(), live_props("tank/a/b", "131072", "local"));
        let mut v = BTreeMap::new();
        v.insert("volsize".into(), row("8388608", "local"));
        v.insert("volblocksize".into(), row("16384", "-"));
        v.insert("refreservation".into(), row("none", "local"));
        props.insert("tank/v".into(), v);
        let s = Snapshot {
            health: [("tank".to_string(), Some("ONLINE".to_string()))].into(),
            live: [("tank".to_string(), live_types)].into(),
            props,
            unsupported: BTreeSet::new(),
        };
        let pl = plan(&m, &s, &p, &Options { create: true });
        assert!(
            pl.pools[0]
                .drift
                .iter()
                .all(|d| !(d.dataset == "tank/v" && d.property == "refreservation")),
            "no refreservation drift expected"
        );
    }
}
