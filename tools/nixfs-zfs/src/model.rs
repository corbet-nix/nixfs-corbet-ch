// SPDX-License-Identifier: MIT OR Apache-2.0
//! The manifest: what Nix resolved for one machine. The tool trusts the resolution but checks
//! the shape again, because it runs as root and a malformed manifest must fail before any
//! `zfs` call, not in the middle of one.

use crate::json::{self, Json};
use crate::policy::Policy;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Filesystem,
    Volume,
}

impl Kind {
    pub fn zfs_type(self) -> &'static str {
        match self {
            Kind::Filesystem => "filesystem",
            Kind::Volume => "volume",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Report,
    Apply,
}

#[derive(Clone, Debug)]
pub struct Dataset {
    pub name: String,
    pub kind: Kind,
    pub sparse: bool,
    pub auto_create: bool,
    pub airbag: bool,
    /// A floor: this dataset may carry a refreservation (never a quota).
    pub guarantee: bool,
    /// True when a machine asked for it; false when it is only an ancestor of something asked for.
    pub demanded: bool,
    /// The properties the catalog states on this very entry.
    pub own: BTreeMap<String, String>,
    /// Every property after inheritance.
    pub effective: BTreeMap<String, String>,
}

impl Dataset {
    pub fn pool(&self) -> &str {
        self.name.split('/').next().unwrap_or("")
    }

    pub fn parent(&self) -> Option<&str> {
        self.name.rfind('/').map(|i| &self.name[..i])
    }

    pub fn is_volume(&self) -> bool {
        self.kind == Kind::Volume
    }
}

#[derive(Clone, Debug)]
pub struct Manifest {
    pub id: String,
    pub mode: Mode,
    pub create: bool,
    pub fail_on_drift: bool,
    /// Drift classes that apply mode may repair; empty = every mutable drift. Known: "floor" (refreservation of a guarantee dataset).
    pub apply_only: Vec<String>,
    pub pools: Vec<String>,
    pub datasets: Vec<Dataset>,
    /// Every dataset name the catalog knows, for the present-undemanded / unexpected split.
    pub catalog: BTreeSet<String>,
    /// Catalog subtrees whose descendants software creates.
    pub runtime: Vec<String>,
    /// The node documents by dataset name (README text and the allowed names of a layout node).
    pub docs: BTreeMap<String, Doc>,
    /// The catalog `note` of a dataset (the default purpose line of its README).
    pub notes: BTreeMap<String, String>,
    /// Whether a convergence run also compares the nodes with their declaration (report only).
    pub check_nodes: bool,
}

/// Where the README of a node lives.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ReadmeAt {
    /// In the dataset itself.
    #[default]
    Node,
    /// An application owns the directory: the text is a line in the parent's README.
    Parent,
    /// No README.
    None,
}

/// The declared document of one node. Every field is optional.
#[derive(Clone, Debug, Default)]
pub struct Doc {
    pub purpose: Option<String>,
    pub naming: Option<String>,
    pub backup: Option<String>,
    pub not_here: Option<String>,
    /// Extra names a layout node may hold besides its child datasets and README.md.
    pub allow: Vec<String>,
    /// Some(true) = the files are the content (never checked); Some(false) = layout; None = layout when the dataset has child datasets.
    pub free: Option<bool>,
    pub readme: ReadmeAt,
}

fn parse_doc(name: &str, v: &Json) -> Result<Doc, String> {
    let obj = v.as_obj().ok_or_else(|| format!("docs.{name} is not an object"))?;
    let mut d = Doc::default();
    for (k, val) in obj {
        let text = |what: &str| -> Result<String, String> {
            let s = val.as_str().ok_or_else(|| format!("docs.{name}.{what} is not a string"))?;
            if s.is_empty() || s.chars().any(|c| c.is_control()) {
                return Err(format!("docs.{name}.{what} must be a non-empty one-line string"));
            }
            Ok(s.to_string())
        };
        match k.as_str() {
            "purpose" => d.purpose = Some(text("purpose")?),
            "naming" => d.naming = Some(text("naming")?),
            "backup" => d.backup = Some(text("backup")?),
            "notHere" => d.not_here = Some(text("notHere")?),
            "allow" => {
                let l = string_list(Some(val), &format!("docs.{name}.allow"))?;
                if l.iter().any(|n| n.is_empty() || n.contains('/') || n == "." || n == "..") {
                    return Err(format!("docs.{name}.allow holds a name that is not a plain file name"));
                }
                d.allow = l;
            }
            "content" => {
                d.free = match val.as_str() {
                    Some("free") => Some(true),
                    Some("layout") => Some(false),
                    other => return Err(format!("docs.{name}.content: {other:?} (free or layout)")),
                }
            }
            "readme" => {
                d.readme = match val.as_str() {
                    Some("node") => ReadmeAt::Node,
                    Some("parent") => ReadmeAt::Parent,
                    Some("none") => ReadmeAt::None,
                    other => return Err(format!("docs.{name}.readme: {other:?} (node, parent or none)")),
                }
            }
            other => return Err(format!("docs.{name}: unknown key '{other}'")),
        }
    }
    Ok(d)
}

fn valid_component(c: &str) -> bool {
    !c.is_empty()
        && c != "."
        && c != ".."
        && c.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}

pub fn valid_dataset_name(name: &str) -> bool {
    !name.starts_with('-') && name.split('/').all(valid_component)
}

fn valid_property_name(p: &str) -> bool {
    !p.is_empty()
        && !p.starts_with('-')
        && p.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b':' | b'-')
        })
}

fn valid_property_value(v: &str) -> bool {
    !v.is_empty() && !v.chars().any(|c| c.is_control())
}

fn string_map(v: Option<&Json>, what: &str) -> Result<BTreeMap<String, String>, String> {
    let obj = v
        .and_then(Json::as_obj)
        .ok_or_else(|| format!("{what} is not an object"))?;
    let mut out = BTreeMap::new();
    for (k, val) in obj {
        let s = val
            .as_str()
            .ok_or_else(|| format!("{what}.{k} is not a string"))?;
        if !valid_property_name(k) {
            return Err(format!("{what}: invalid property name '{k}'"));
        }
        if !valid_property_value(s) {
            return Err(format!("{what}.{k}: invalid value"));
        }
        out.insert(k.clone(), s.to_string());
    }
    Ok(out)
}

fn string_list(v: Option<&Json>, what: &str) -> Result<Vec<String>, String> {
    v.and_then(Json::as_arr)
        .ok_or_else(|| format!("{what} is not a list"))?
        .iter()
        .map(|x| {
            x.as_str()
                .map(str::to_string)
                .ok_or_else(|| format!("{what} holds a non-string"))
        })
        .collect()
}

impl Manifest {
    pub fn parse(text: &str, policy: &Policy) -> Result<Manifest, String> {
        let root = json::parse(text)?;
        if root.get("schema").and_then(Json::as_i64) != Some(1) {
            return Err("manifest: unsupported schema (expected 1)".into());
        }
        let id = root
            .get("id")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string();
        let mode = match root.get("mode").and_then(Json::as_str) {
            Some("report") => Mode::Report,
            Some("apply") => Mode::Apply,
            other => return Err(format!("manifest: bad mode {other:?}")),
        };
        let create = root
            .get("create")
            .and_then(Json::as_bool)
            .ok_or("manifest: 'create' is not a bool")?;
        let fail_on_drift = root
            .get("failOnDrift")
            .and_then(Json::as_bool)
            .ok_or("manifest: 'failOnDrift' is not a bool")?;
        let apply_only = match root.get("applyOnly") {
            None => Vec::new(),
            some => string_list(some, "manifest.applyOnly")?,
        };
        if let Some(bad) = apply_only.iter().find(|c| c.as_str() != "floor") {
            return Err(format!("manifest: unknown applyOnly class {bad:?} (known: \"floor\")"));
        }
        let pools = string_list(root.get("pools"), "manifest.pools")?;
        if pools.is_empty() || pools.iter().any(|p| !valid_component(p)) {
            return Err("manifest: pools must be a non-empty list of pool names".into());
        }
        let catalog: BTreeSet<String> = string_list(root.get("catalog"), "manifest.catalog")?
            .into_iter()
            .collect();
        let runtime = string_list(root.get("runtime"), "manifest.runtime")?;

        let mut docs: BTreeMap<String, Doc> = BTreeMap::new();
        if let Some(o) = root.get("docs").and_then(Json::as_obj) {
            for (n, v) in o {
                if !catalog.contains(n) {
                    return Err(format!("docs.{n}: not a dataset of the catalog"));
                }
                docs.insert(n.clone(), parse_doc(n, v)?);
            }
        }
        let check_nodes = root
            .get("nodes")
            .and_then(|n| n.get("check"))
            .and_then(Json::as_bool)
            .unwrap_or(false);

        let mut notes: BTreeMap<String, String> = BTreeMap::new();
        let mut datasets: Vec<Dataset> = Vec::new();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for (i, d) in root
            .get("datasets")
            .and_then(Json::as_arr)
            .ok_or("manifest: datasets is not a list")?
            .iter()
            .enumerate()
        {
            let name = d
                .get("name")
                .and_then(Json::as_str)
                .ok_or_else(|| format!("dataset #{i}: no name"))?
                .to_string();
            if !valid_dataset_name(&name) {
                return Err(format!("dataset '{name}': invalid name"));
            }
            if !seen.insert(name.clone()) {
                return Err(format!("dataset '{name}' appears twice"));
            }
            let pool = name.split('/').next().unwrap_or("");
            if !pools.iter().any(|p| p == pool) {
                return Err(format!(
                    "dataset '{name}': pool '{pool}' is not in the manifest's pool list"
                ));
            }
            if let Some(i) = name.rfind('/') {
                if !seen.contains(&name[..i]) {
                    return Err(format!(
                        "dataset '{name}': parent '{}' does not precede it",
                        &name[..i]
                    ));
                }
            }
            if let Some(n) = d.get("note").and_then(Json::as_str) {
                notes.insert(name.clone(), n.to_string());
            }
            let kind = match d.get("type").and_then(Json::as_str) {
                Some("filesystem") => Kind::Filesystem,
                Some("volume") => Kind::Volume,
                other => return Err(format!("dataset '{name}': bad type {other:?}")),
            };
            let auto_create = match d.get("create").and_then(Json::as_str) {
                Some("auto") => true,
                Some("manual") => false,
                other => return Err(format!("dataset '{name}': bad create policy {other:?}")),
            };
            match d.get("children").and_then(Json::as_str) {
                Some("managed") | Some("runtime") => {}
                other => return Err(format!("dataset '{name}': bad children policy {other:?}")),
            }
            let airbag = d
                .get("airbag")
                .and_then(Json::as_bool)
                .ok_or_else(|| format!("dataset '{name}': airbag is not a bool"))?;
            let guarantee = match d.get("guarantee") {
                None => false,
                Some(v) => v
                    .as_bool()
                    .ok_or_else(|| format!("dataset '{name}': guarantee is not a bool"))?,
            };
            if guarantee && airbag {
                return Err(format!("dataset '{name}': airbag and guarantee exclude each other"));
            }
            let sparse = match d.get("sparse") {
                None => false,
                Some(v) => v
                    .as_bool()
                    .ok_or_else(|| format!("dataset '{name}': sparse is not a bool"))?,
            };
            if sparse && kind != Kind::Volume {
                return Err(format!("dataset '{name}': sparse is only for volumes"));
            }
            let demanded = d
                .get("demanded")
                .and_then(Json::as_bool)
                .ok_or_else(|| format!("dataset '{name}': demanded is not a bool"))?;
            let own = string_map(d.get("own"), &format!("dataset '{name}' own"))?;
            let effective = string_map(d.get("effective"), &format!("dataset '{name}' effective"))?;

            // Everything stated on the entry must also be in the resolved set, unchanged.
            for (k, v) in &own {
                if effective.get(k) != Some(v) {
                    return Err(format!(
                        "dataset '{name}': own property {k} is not reflected in the effective set"
                    ));
                }
            }
            // Creation-time properties must be fully specified, or the dataset could be created wrong.
            let required: &[String] = policy.explicit_at_create(kind == Kind::Volume);
            for r in required {
                if !effective.contains_key(r) {
                    return Err(format!(
                        "dataset '{name}': creation-time property {r} is not specified"
                    ));
                }
            }
            if kind == Kind::Volume && !effective.contains_key("volsize") {
                return Err(format!("dataset '{name}': a volume needs volsize"));
            }
            // House rule, enforced again here: no quotas; reservations only on the airbag.
            // A sparse volume takes no reservation: thick provisioning would defeat it.
            if sparse && kind == Kind::Volume {
                for k in ["reservation", "refreservation"] {
                    if let Some(v) = effective.get(k) {
                        if crate::canon::canon(k, v, policy) != "none" {
                            return Err(format!(
                                "dataset '{name}': sparse volume sets {k}={v}; a sparse volume takes no reservation"
                            ));
                        }
                    }
                }
            }
            for (k, v) in &effective {
                let c = crate::canon::canon(k, v, policy);
                if policy.never_set.contains(k) && c != "none" && c != "0" {
                    return Err(format!(
                        "dataset '{name}': {k} is forbidden (no quotas, ever)"
                    ));
                }
                if policy.reservation_only_on_airbag.contains(k)
                    && c != "none"
                    && !airbag
                    && !(guarantee && k == "refreservation")
                {
                    return Err(format!(
                        "dataset '{name}': {k}={v} is only allowed on an airbag dataset, or as a refreservation (a floor) on a guarantee dataset"
                    ));
                }
            }
            datasets.push(Dataset {
                name,
                kind,
                sparse,
                auto_create,
                airbag,
                guarantee,
                demanded,
                own,
                effective,
            });
        }
        if datasets.is_empty() {
            return Err("manifest: no datasets".into());
        }
        for pool in &pools {
            if !seen.contains(pool) {
                return Err(format!(
                    "manifest: pool root '{pool}' is not in the dataset list"
                ));
            }
        }
        Ok(Manifest {
            id,
            mode,
            create,
            fail_on_drift,
            apply_only,
            pools,
            datasets,
            catalog,
            runtime,
            docs,
            notes,
            check_nodes,
        })
    }

    pub fn is_under_runtime(&self, name: &str) -> bool {
        self.runtime.iter().any(|r| {
            name.len() > r.len() && name.starts_with(r.as_str()) && name.as_bytes()[r.len()] == b'/'
        })
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn sample_json() -> String {
        r#"{
          "schema": 1, "id": "abc", "mode": "report", "create": true, "failOnDrift": false,
          "pools": ["tank"],
          "catalog": ["tank","tank/a","tank/a/b"],
          "runtime": [],
          "datasets": [
            {"name":"tank","type":"filesystem","create":"auto","children":"managed","airbag":false,"demanded":false,
             "own":{"casesensitivity":"mixed","normalization":"formC","utf8only":"on","acltype":"nfsv4","recordsize":"1M"},
             "effective":{"casesensitivity":"mixed","normalization":"formC","utf8only":"on","acltype":"nfsv4","recordsize":"1M","mountpoint":"/tank"}},
            {"name":"tank/a","type":"filesystem","create":"auto","children":"managed","airbag":false,"demanded":false,
             "own":{},
             "effective":{"casesensitivity":"mixed","normalization":"formC","utf8only":"on","acltype":"nfsv4","recordsize":"1M","mountpoint":"/tank/a"}},
            {"name":"tank/a/b","type":"filesystem","create":"auto","children":"managed","airbag":false,"demanded":true,
             "own":{"recordsize":"128K"},
             "effective":{"casesensitivity":"mixed","normalization":"formC","utf8only":"on","acltype":"nfsv4","recordsize":"128K","mountpoint":"/tank/a/b"}}
          ]}"#
        .to_string()
    }

    #[test]
    fn apply_only_knows_floor_and_nothing_else() {
        let ok = mutated(|j| j.replacen("\"failOnDrift\": false,", "\"failOnDrift\": false, \"applyOnly\": [\"floor\"],", 1)).unwrap();
        assert_eq!(ok.apply_only, vec!["floor".to_string()]);
        assert!(mutated(|j| j.replacen("\"failOnDrift\": false,", "\"failOnDrift\": false, \"applyOnly\": [\"all\"],", 1)).is_err());
    }

    #[test]
    fn parses_sample() {
        let m = Manifest::parse(&sample_json(), &Policy::load().unwrap()).unwrap();
        assert_eq!(m.datasets.len(), 3);
        assert_eq!(m.datasets[2].parent(), Some("tank/a"));
        assert_eq!(m.datasets[2].pool(), "tank");
    }

    fn mutated(f: impl Fn(&str) -> String) -> Result<Manifest, String> {
        Manifest::parse(&f(&sample_json()), &Policy::load().unwrap())
    }

    #[test]
    fn rejects_child_before_parent() {
        let text = sample_json();
        let swapped = text.replacen("\"name\":\"tank/a\"", "\"name\":\"tank/a/b\"", 1);
        assert!(Manifest::parse(&swapped, &Policy::load().unwrap()).is_err());
    }

    #[test]
    fn rejects_missing_creation_time_property() {
        let r = mutated(|t| t.replace("\"utf8only\":\"on\",", ""));
        assert!(r.unwrap_err().contains("utf8only"));
    }

    #[test]
    fn rejects_quota_and_stray_reservation() {
        let r = mutated(|t| {
            t.replace(
                "\"mountpoint\":\"/tank/a/b\"",
                "\"mountpoint\":\"/tank/a/b\",\"quota\":\"10G\"",
            )
        });
        assert!(r.unwrap_err().contains("quota"));
        let r = mutated(|t| {
            t.replace(
                "\"mountpoint\":\"/tank/a/b\"",
                "\"mountpoint\":\"/tank/a/b\",\"refreservation\":\"10G\"",
            )
        });
        assert!(r.unwrap_err().contains("airbag"));
        // 'none' is fine.
        let ok = mutated(|t| {
            t.replace(
                "\"mountpoint\":\"/tank/a/b\"",
                "\"mountpoint\":\"/tank/a/b\",\"quota\":\"none\"",
            )
        });
        assert!(ok.is_ok());
    }

    fn guaranteed(extra: &str) -> Result<Manifest, String> {
        let extra = extra.to_string();
        mutated(move |t| {
            t.replace("\"airbag\":false,\"demanded\":true", "\"airbag\":false,\"guarantee\":true,\"demanded\":true")
                .replace("\"mountpoint\":\"/tank/a/b\"", &format!("\"mountpoint\":\"/tank/a/b\"{extra}"))
        })
    }

    #[test]
    fn a_guarantee_dataset_may_carry_a_refreservation_floor_and_nothing_else() {
        // the floor
        assert!(guaranteed(",\"refreservation\":\"5G\"").is_ok());
        // never a ceiling, never the other kinds of reservation
        assert!(guaranteed(",\"quota\":\"10G\"").unwrap_err().contains("quota"));
        assert!(guaranteed(",\"refquota\":\"10G\"").unwrap_err().contains("refquota"));
        assert!(guaranteed(",\"reservation\":\"5G\"").unwrap_err().contains("guarantee"));
        // and a refreservation without the kind is still refused
        let r = mutated(|t| t.replace("\"mountpoint\":\"/tank/a/b\"", "\"mountpoint\":\"/tank/a/b\",\"refreservation\":\"5G\""));
        assert!(r.unwrap_err().contains("guarantee"));
        // airbag and guarantee exclude each other
        let r = mutated(|t| t.replace("\"airbag\":false,\"demanded\":true", "\"airbag\":true,\"guarantee\":true,\"demanded\":true"));
        assert!(r.unwrap_err().contains("exclude each other"));
    }

    #[test]
    fn rejects_bad_names() {
        for bad in ["tank/../x", "-tank", "tank//a", "tank/a@snap", "tank/a b"] {
            assert!(!valid_dataset_name(bad), "{bad}");
        }
        assert!(valid_dataset_name("tank/a-b_c.d"));
    }

    fn volume_json(sparse: Option<&str>, refreservation: Option<&str>) -> String {
        let sparse_field = match sparse {
            None => String::new(),
            Some(v) => format!(r#","sparse":{v}"#),
        };
        let refres = match refreservation {
            None => String::new(),
            Some(v) => format!(r#","refreservation":"{v}""#),
        };
        format!(
            r#"{{
          "schema": 1, "id": "v", "mode": "report", "create": true, "failOnDrift": false,
          "pools": ["tank"],
          "catalog": ["tank","tank/v"],
          "runtime": [],
          "datasets": [
            {{"name":"tank","type":"filesystem","create":"auto","children":"managed","airbag":false,"demanded":false,
             "own":{{"casesensitivity":"mixed","normalization":"formC","utf8only":"on","acltype":"nfsv4"}},
             "effective":{{"casesensitivity":"mixed","normalization":"formC","utf8only":"on","acltype":"nfsv4","mountpoint":"/tank"}}}},
            {{"name":"tank/v","type":"volume","create":"auto","children":"managed","airbag":false,"demanded":true{sparse_field},
             "own":{{"volsize":"8M","volblocksize":"16K"}},
             "effective":{{"volsize":"8M","volblocksize":"16K","compression":"lz4"{refres}}}}}
          ]}}"#
        )
    }

    #[test]
    fn sparse_defaults_to_false_and_parses_when_true() {
        let p = Policy::load().unwrap();
        let m = Manifest::parse(&volume_json(None, None), &p).unwrap();
        assert!(!m.datasets[1].sparse);
        let m = Manifest::parse(&volume_json(Some("true"), None), &p).unwrap();
        assert!(m.datasets[1].sparse);
    }

    #[test]
    fn sparse_volume_with_a_reservation_fails() {
        let p = Policy::load().unwrap();
        let r = Manifest::parse(&volume_json(Some("true"), Some("8M")), &p);
        assert!(r.unwrap_err().contains("sparse"));
    }

    #[test]
    fn sparse_on_a_filesystem_fails() {
        let p = Policy::load().unwrap();
        let mut text = sample_json();
        text = text.replacen(
            "\"airbag\":false,\"demanded\":false,",
            "\"airbag\":false,\"sparse\":true,\"demanded\":false,",
            1,
        );
        assert!(Manifest::parse(&text, &p).unwrap_err().contains("sparse"));
    }
}
