// SPDX-License-Identifier: MIT OR Apache-2.0
//! Catalog generator: turns a recorded live pool (`zfs get -H -p -o name,property,value,source all
//! -r POOL`) into a catalog in Nix, once. After that the catalog is the source and the pool is
//! checked against it, never the other way round.
//!
//! "Children only state what differs": a property is written on a dataset only when its effective
//! value differs from what the parent's effective value gives the child. Properties that are local
//! on the pool but equal to the inherited value (redundant locals) are not carried over; the
//! effective values are the same, so nothing observable changes.

use crate::canon::{canon, format_size, parse_size};
use crate::policy::Policy;
use crate::status::{now_secs, rfc3339};
use crate::zfs::{parse_get_output, PropRow, Props};
use std::collections::BTreeMap;
use std::fs;

/// Properties that are never copied from a live pool: they are stamped by other tools (sharing)
/// or are read-only facts.
const EXTERNALLY_OWNED: &[&str] = &["sharenfs", "sharesmb", "nixos:shutdown-time"];

/// Properties that are meaningful on a pool even though ZFS reports them without a source.
const CREATION_PROPS: &[&str] = &[
    "casesensitivity",
    "normalization",
    "utf8only",
    "encryption",
    "keyformat",
];

/// Values ZFS reports for "this was never set" on creation-time properties.
fn is_unset_default(prop: &str, value: &str) -> bool {
    matches!((prop, value), ("encryption", "off") | ("keyformat", "none"))
}

#[derive(Default)]
struct Note {
    comments: Vec<String>,
    note: Option<String>,
    manual: bool,
    runtime: bool,
}

struct Notes {
    exact: BTreeMap<String, Note>,
    prefix: Vec<(String, Note)>,
}

fn parse_notes(text: &str) -> Result<Notes, String> {
    let mut exact: BTreeMap<String, Note> = BTreeMap::new();
    let mut prefix: Vec<(String, Note)> = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = line.splitn(3, '\t').collect();
        if f.len() < 2 {
            return Err(format!(
                "notes line {}: expected pattern<TAB>kind[<TAB>text]",
                i + 1
            ));
        }
        let text = f.get(2).copied().unwrap_or("").to_string();
        let mut n = Note::default();
        match f[1] {
            "comment" => n.comments.push(text),
            "note" => n.note = Some(text),
            "manual" => {
                n.manual = true;
                if !text.is_empty() {
                    n.note = Some(text);
                }
            }
            "runtime" => n.runtime = true,
            other => return Err(format!("notes line {}: unknown kind '{other}'", i + 1)),
        }
        if let Some(p) = f[0].strip_suffix("/*") {
            prefix.push((p.to_string(), n));
        } else {
            let e = exact.entry(f[0].to_string()).or_default();
            e.comments.extend(n.comments);
            if n.note.is_some() {
                e.note = n.note;
            }
            e.manual |= n.manual;
            e.runtime |= n.runtime;
        }
    }
    Ok(Notes { exact, prefix })
}

impl Notes {
    fn for_dataset(&self, name: &str) -> Note {
        let mut out = Note::default();
        if let Some(e) = self.exact.get(name) {
            out.comments = e.comments.clone();
            out.note = e.note.clone();
            out.manual = e.manual;
            out.runtime = e.runtime;
        }
        for (p, n) in &self.prefix {
            if name.len() > p.len()
                && name.starts_with(p.as_str())
                && name.as_bytes()[p.len()] == b'/'
            {
                out.comments.extend(n.comments.iter().cloned());
                if out.note.is_none() {
                    out.note = n.note.clone();
                }
                out.manual |= n.manual;
            }
        }
        out
    }
}

fn nix_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\t' => o.push_str("\\t"),
            '$' => o.push_str("\\$"),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn nix_attr(name: &str) -> String {
    let plain = !name.is_empty()
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '\'');
    if plain {
        name.to_string()
    } else {
        nix_str(name)
    }
}

/// Greedy word wrap; a word longer than the width stays whole.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    for w in text.split_whitespace() {
        if !cur.is_empty() && cur.len() + 1 + w.len() > width {
            lines.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(w);
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

fn parent_of(name: &str) -> Option<&str> {
    name.rfind('/').map(|i| &name[..i])
}

fn base_of(name: &str) -> &str {
    name.rsplit('/').next().unwrap_or(name)
}

/// The mountpoint ZFS derives for a child that does not set one.
fn derived_mountpoint(parent_mp: &str, name: &str) -> String {
    if parent_mp.starts_with('/') {
        if parent_mp == "/" {
            format!("/{}", base_of(name))
        } else {
            format!("{}/{}", parent_mp.trim_end_matches('/'), base_of(name))
        }
    } else {
        parent_mp.to_string()
    }
}

/// How a live value is spelled in the catalog.
fn spell(prop: &str, value: &str, policy: &Policy) -> String {
    if policy.size_properties.contains(prop) {
        if matches!(
            prop,
            "quota" | "refquota" | "reservation" | "refreservation"
        ) && (value == "0" || value == "none")
        {
            return "none".to_string();
        }
        if prop == "volsize" {
            return value.to_string();
        }
        return match parse_size(value) {
            Some(b) => format_size(b),
            None => value.to_string(),
        };
    }
    match (prop, value) {
        ("acltype", "posix") => "posixacl".to_string(),
        _ => value.to_string(),
    }
}

struct Entry {
    name: String,
    volume: bool,
    own: BTreeMap<String, String>,
    manual: bool,
    runtime: bool,
    note: Note,
}

pub struct Generated {
    pub text: String,
    pub datasets: usize,
    pub warnings: Vec<String>,
}

pub struct Input<'a> {
    pub pool: &'a str,
    pub dump: &'a str,
    pub zpool_dump: Option<&'a str>,
    pub runtime: &'a [String],
    pub keep_user_prefix: &'a [String],
    pub notes: &'a str,
    pub stamp: &'a str,
}

pub fn generate(input: &Input, policy: &Policy) -> Result<Generated, String> {
    let Input {
        pool,
        dump,
        zpool_dump,
        runtime,
        keep_user_prefix,
        notes: notes_text,
        stamp,
    } = *input;
    let mut props: Props = parse_get_output(dump)?;
    props.retain(|n, _| {
        !n.contains('@') && !n.contains('#') && (n == pool || n.starts_with(&format!("{pool}/")))
    });
    if !props.contains_key(pool) {
        return Err(format!("the dump holds no dataset named '{pool}'"));
    }
    let notes = parse_notes(notes_text)?;
    let runtime_abs: Vec<String> = runtime
        .iter()
        .map(|r| {
            if r.starts_with(&format!("{pool}/")) {
                r.clone()
            } else {
                format!("{pool}/{r}")
            }
        })
        .collect();
    let under_runtime = |n: &str| {
        runtime_abs.iter().any(|r| {
            n.len() > r.len() && n.starts_with(r.as_str()) && n.as_bytes()[r.len()] == b'/'
        })
    };

    let ignored = |prop: &str| -> bool {
        if EXTERNALLY_OWNED.contains(&prop) {
            return true;
        }
        if Policy::is_user_property(prop) {
            return !keep_user_prefix
                .iter()
                .any(|p| prop.starts_with(p.as_str()));
        }
        false
    };

    let mut entries: Vec<Entry> = Vec::new();
    let mut warnings = Vec::new();
    let names: Vec<String> = props.keys().cloned().collect();
    for name in &names {
        if under_runtime(name) {
            continue;
        }
        let rows = &props[name];
        let ty = rows
            .get("type")
            .map(|r| r.value.as_str())
            .unwrap_or("filesystem");
        if ty != "filesystem" && ty != "volume" {
            continue;
        }
        let volume = ty == "volume";
        let parent_rows: Option<&BTreeMap<String, PropRow>> =
            parent_of(name).and_then(|p| props.get(p));
        let parent_mp = parent_rows
            .and_then(|r| r.get("mountpoint"))
            .map(|r| r.value.clone());
        let mut own: BTreeMap<String, String> = BTreeMap::new();

        for (prop, row) in rows {
            if ignored(prop) {
                continue;
            }
            let local = row.source == "local" || row.source == "received";
            let creation = CREATION_PROPS.contains(&prop.as_str());
            let non_inherited = policy.non_inherited.contains(prop.as_str());
            let parent_value = parent_rows
                .and_then(|r| r.get(prop))
                .map(|r| r.value.as_str());

            if prop == "type"
                || (!local && !creation && prop != "acltype" && !(volume && prop == "volblocksize"))
            {
                continue;
            }
            if volume
                && matches!(
                    prop.as_str(),
                    "acltype"
                        | "casesensitivity"
                        | "normalization"
                        | "utf8only"
                        | "encryption"
                        | "keyformat"
                )
            {
                // zvols have no namespace; ZFS shows "-".
                continue;
            }
            if !volume && matches!(prop.as_str(), "volsize" | "volblocksize") {
                continue;
            }
            let value = row.value.as_str();
            if value == "-" {
                continue;
            }

            if creation
                && is_unset_default(prop, value)
                && parent_value.is_none_or(|p| is_unset_default(prop, p))
            {
                continue;
            }

            let keep = if prop == "mountpoint" {
                match &parent_mp {
                    // Root: the default is /<pool>.
                    None => value != format!("/{pool}"),
                    Some(pm) => value != derived_mountpoint(pm, name),
                }
            } else if prop == "volsize" || (volume && prop == "volblocksize") {
                true
            } else if non_inherited {
                // Not inherited by ZFS itself, so every local value is a statement about this dataset.
                true
            } else {
                match parent_value {
                    None => true,
                    Some(pv) => canon(prop, pv, policy) != canon(prop, value, policy),
                }
            };
            if keep {
                own.insert(prop.clone(), spell(prop, value, policy));
            }
        }

        let encrypted = rows
            .get("encryption")
            .is_some_and(|r| r.value != "off" && r.value != "-");
        let readonly_replica = rows
            .get("readonly")
            .is_some_and(|r| r.value == "on" && (r.source == "local" || r.source == "received"));
        let mut note = notes.for_dataset(name);
        let mut manual = note.manual;
        if encrypted {
            manual = true;
            if note.note.is_none() {
                note.note =
                    Some("encrypted: needs a key, never created by the convergence service".into());
            }
        } else if readonly_replica {
            manual = true;
            if note.note.is_none() {
                note.note = Some("read-only replication target: created by zfs receive, not by the convergence service".into());
            }
        }
        let runtime_root = note.runtime || runtime_abs.iter().any(|r| r == name);
        entries.push(Entry {
            name: name.clone(),
            volume,
            own,
            manual,
            runtime: runtime_root,
            note,
        });
    }

    // Self-check: resolving the generated catalog must give the live effective values.
    let by_name: BTreeMap<&str, &Entry> = entries.iter().map(|e| (e.name.as_str(), e)).collect();
    for e in &entries {
        let eff = simulate(&e.name, &by_name, pool, policy);
        let rows = &props[&e.name];
        for (k, v) in &eff {
            if let Some(live) = rows.get(k) {
                if live.value != "-" && canon(k, v, policy) != canon(k, &live.value, policy) {
                    warnings.push(format!(
                        "{}: {k} resolves to {v} but the pool has {}",
                        e.name, live.value
                    ));
                }
            }
        }
        for k in ["casesensitivity", "normalization", "utf8only", "acltype"] {
            if !e.volume && !eff.contains_key(k) {
                warnings.push(format!(
                    "{}: creation-time property {k} is not specified after resolution",
                    e.name
                ));
            }
        }
    }

    // Pool options.
    let mut pool_opts: BTreeMap<String, String> = BTreeMap::new();
    if let Some(z) = zpool_dump {
        for line in z.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() == 4
                && f[0] == pool
                && f[3] == "local"
                && !f[1].starts_with("feature@")
                && f[1] != "cachefile"
            {
                pool_opts.insert(f[1].to_string(), f[2].to_string());
            }
        }
    }

    let mut o = String::new();
    o.push_str(&format!(
        "# Catalog of the ZFS pool `{pool}`.\n#\n# Generated ONCE from a live pool survey ({stamp}). From now on this file is the authority for\n# every dataset's properties; the pool is checked against it, never the other way round. A child\n# states only the properties that differ from its parent. Where the live pool was inconsistent, the\n# inconsistency is kept as it was and marked with its number; fixing it is a separate decision.\n#\n# Format: see docs/zfs-datasets.md in the nixfs repository.\n{{\n"
    ));
    if !pool_opts.is_empty() {
        o.push_str(&format!("  pools.{}.options = {{\n", nix_attr(pool)));
        for (k, v) in &pool_opts {
            o.push_str(&format!("    {} = {};\n", nix_attr(k), nix_str(v)));
        }
        o.push_str("  };\n\n");
    }
    o.push_str("  datasets = {\n");
    let mut last_branch = String::new();
    for e in &entries {
        let branch: String = e.name.split('/').take(2).collect::<Vec<_>>().join("/");
        if e.name.contains('/') && branch != last_branch {
            o.push_str(&format!("\n    # ---- {branch}\n"));
            last_branch = branch;
        }
        for c in &e.note.comments {
            for line in wrap(c, 100 - 6) {
                o.push_str(&format!("    # {line}\n"));
            }
        }
        let mut meta: Vec<String> = Vec::new();
        if e.volume {
            meta.push("type = \"volume\";".into());
        }
        if e.manual {
            meta.push("create = \"manual\";".into());
        }
        if e.runtime {
            meta.push("children = \"runtime\";".into());
        }
        // A note repeated verbatim from the parent is noise: say it once, at the top of the subtree.
        let parent_note = parent_of(&e.name)
            .and_then(|p| by_name.get(p))
            .and_then(|p| p.note.note.as_ref());
        if let Some(n) = e.note.note.as_ref().filter(|n| parent_note != Some(*n)) {
            meta.push(format!("note = {};", nix_str(n)));
        }
        let props_text: Vec<String> = e
            .own
            .iter()
            .map(|(k, v)| format!("{} = {};", nix_attr(k), nix_str(v)))
            .collect();
        let mut parts: Vec<String> = meta.clone();
        if !props_text.is_empty() {
            parts.push(format!("properties = {{ {} }};", props_text.join(" ")));
        }
        let key = nix_str(&e.name);
        if parts.is_empty() {
            o.push_str(&format!("    {key} = {{ }};\n"));
        } else {
            let one = format!("    {key} = {{ {} }};\n", parts.join(" "));
            if one.len() <= 110 {
                o.push_str(&one);
            } else {
                o.push_str(&format!("    {key} = {{\n"));
                for m in &meta {
                    o.push_str(&format!("      {m}\n"));
                }
                if !props_text.is_empty() {
                    if props_text.join(" ").len() + 20 <= 100 {
                        o.push_str(&format!(
                            "      properties = {{ {} }};\n",
                            props_text.join(" ")
                        ));
                    } else {
                        o.push_str("      properties = {\n");
                        for p in &props_text {
                            o.push_str(&format!("        {p}\n"));
                        }
                        o.push_str("      };\n");
                    }
                }
                o.push_str("    };\n");
            }
        }
    }
    o.push_str("  };\n}\n");
    Ok(Generated {
        text: o,
        datasets: entries.len(),
        warnings,
    })
}

/// Resolve the effective properties of `name` from the generated entries, the way the Nix side
/// does it (inheritance, except the non-inherited properties; derived mountpoint).
fn simulate(
    name: &str,
    by_name: &BTreeMap<&str, &Entry>,
    pool: &str,
    policy: &Policy,
) -> BTreeMap<String, String> {
    let mut eff: BTreeMap<String, String> = match parent_of(name) {
        Some(p) => simulate(p, by_name, pool, policy),
        None => BTreeMap::new(),
    };
    let parent_mp = eff.get("mountpoint").cloned();
    eff.retain(|k, _| !policy.non_inherited.contains(k.as_str()));
    if let Some(e) = by_name.get(name) {
        for (k, v) in &e.own {
            eff.insert(k.clone(), v.clone());
        }
        if !e.own.contains_key("mountpoint") {
            let mp = match parent_mp {
                Some(pm) => derived_mountpoint(&pm, name),
                None => format!("/{pool}"),
            };
            eff.insert("mountpoint".into(), mp);
        }
    }
    eff
}

pub fn command(mut args: Vec<String>) -> Result<u8, String> {
    fn take(args: &mut Vec<String>, name: &str) -> Result<Option<String>, String> {
        match args.iter().position(|a| a == name) {
            Some(i) => {
                if i + 1 >= args.len() {
                    return Err(format!("{name} needs a value"));
                }
                let v = args.remove(i + 1);
                args.remove(i);
                Ok(Some(v))
            }
            None => Ok(None),
        }
    }
    fn take_all(args: &mut Vec<String>, name: &str) -> Result<Vec<String>, String> {
        let mut v = Vec::new();
        while let Some(x) = take(args, name)? {
            v.push(x);
        }
        Ok(v)
    }
    let pool = take(&mut args, "--pool")?.ok_or("--pool is required")?;
    let dump_path = take(&mut args, "--dump")?.ok_or("--dump is required")?;
    let zpool_path = take(&mut args, "--zpool-dump")?;
    let notes_path = take(&mut args, "--notes")?;
    let out_path = take(&mut args, "--out")?;
    let runtime = take_all(&mut args, "--runtime-subtree")?;
    let keep_user = take_all(&mut args, "--keep-user-prefix")?;
    if !args.is_empty() {
        return Err(format!("unexpected arguments: {}", args.join(" ")));
    }
    let policy = Policy::load()?;
    let dump =
        fs::read_to_string(&dump_path).map_err(|e| format!("cannot read {dump_path}: {e}"))?;
    let zdump = match &zpool_path {
        Some(p) => Some(fs::read_to_string(p).map_err(|e| format!("cannot read {p}: {e}"))?),
        None => None,
    };
    let notes = match &notes_path {
        Some(p) => fs::read_to_string(p).map_err(|e| format!("cannot read {p}: {e}"))?,
        None => String::new(),
    };
    let stamp = rfc3339(now_secs())[..10].to_string();
    let input = Input {
        pool: &pool,
        dump: &dump,
        zpool_dump: zdump.as_deref(),
        runtime: &runtime,
        keep_user_prefix: &keep_user,
        notes: &notes,
        stamp: &stamp,
    };
    let g = generate(&input, &policy)?;
    for w in &g.warnings {
        eprintln!("nixfs-zfs catalog: WARNING {w}");
    }
    match out_path {
        Some(p) => fs::write(&p, &g.text).map_err(|e| format!("cannot write {p}: {e}"))?,
        None => print!("{}", g.text),
    }
    eprintln!(
        "nixfs-zfs catalog: {} datasets, {} warnings",
        g.datasets,
        g.warnings.len()
    );
    Ok(if g.warnings.is_empty() { 0 } else { 2 })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whitespace-normalised, so assertions do not depend on how entries are wrapped.
    fn flat(text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn run(dump: &str, runtime: &[String], notes: &str) -> Generated {
        let input = Input {
            pool: "tank",
            dump,
            zpool_dump: None,
            runtime,
            keep_user_prefix: &[],
            notes,
            stamp: "2026-01-01",
        };
        generate(&input, &Policy::load().unwrap()).unwrap()
    }

    fn dump() -> String {
        let rows = [
            ("tank", "type", "filesystem", "-"),
            ("tank", "casesensitivity", "mixed", "-"),
            ("tank", "normalization", "formC", "-"),
            ("tank", "utf8only", "on", "-"),
            ("tank", "acltype", "nfsv4", "local"),
            ("tank", "recordsize", "1048576", "local"),
            ("tank", "compression", "zstd", "local"),
            ("tank", "mountpoint", "/tank", "local"),
            ("tank", "sharenfs", "off", "local"),
            ("tank", "org.znapzend:enabled", "on", "local"),
            ("tank/a", "type", "filesystem", "-"),
            ("tank/a", "casesensitivity", "sensitive", "-"),
            ("tank/a", "normalization", "none", "-"),
            ("tank/a", "utf8only", "off", "-"),
            ("tank/a", "acltype", "posix", "local"),
            ("tank/a", "recordsize", "1048576", "local"), // redundant local
            ("tank/a", "compression", "zstd", "inherited from tank"),
            ("tank/a", "mountpoint", "/tank/a", "inherited from tank"),
            ("tank/a", "canmount", "off", "local"),
            ("tank/a/b", "type", "filesystem", "-"),
            ("tank/a/b", "casesensitivity", "sensitive", "-"),
            ("tank/a/b", "normalization", "none", "-"),
            ("tank/a/b", "utf8only", "off", "-"),
            ("tank/a/b", "acltype", "posix", "inherited from tank/a"),
            ("tank/a/b", "recordsize", "16384", "local"),
            ("tank/a/b", "mountpoint", "/tank/a/b", "local"), // redundant local
            ("tank/a/b", "canmount", "on", "default"),
            ("tank/v", "type", "volume", "-"),
            ("tank/v", "volsize", "1073741824", "local"),
            ("tank/v", "volblocksize", "16384", "default"),
            ("tank/v", "refreservation", "0", "local"),
            ("tank/a@snap", "type", "snapshot", "-"),
            ("tank/enc", "type", "filesystem", "-"),
            ("tank/enc", "casesensitivity", "mixed", "-"),
            ("tank/enc", "normalization", "formC", "-"),
            ("tank/enc", "utf8only", "on", "-"),
            ("tank/enc", "acltype", "nfsv4", "inherited from tank"),
            ("tank/enc", "encryption", "aes-256-gcm", "-"),
        ];
        let mut o = String::new();
        for (n, p, v, s) in rows {
            o.push_str(&format!("{n}\t{p}\t{v}\t{s}\n"));
        }
        // Defaults for tank and friends that the generator must treat as "unset".
        for n in ["tank", "tank/a", "tank/a/b", "tank/enc"] {
            if n != "tank/enc" {
                o.push_str(&format!("{n}\tencryption\toff\t-\n"));
            }
        }
        o
    }

    #[test]
    fn children_state_only_differences() {
        let g = run(&dump(), &[], "");
        assert!(g.warnings.is_empty(), "{:?}", g.warnings);
        let t = &flat(&g.text);
        // Root states everything, including the creation quartet.
        assert!(t.contains("\"tank\" = { properties = { acltype = \"nfsv4\"; casesensitivity = \"mixed\"; compression = \"zstd\";"), "{t}");
        // Redundant locals are gone; real differences stay.
        assert!(t.contains("\"tank/a\" = { properties = { acltype = \"posixacl\"; canmount = \"off\"; casesensitivity = \"sensitive\";"), "{t}");
        let a = t
            .split("\"tank/a\" = {")
            .nth(1)
            .unwrap()
            .split("};")
            .next()
            .unwrap();
        assert!(
            !a.contains("recordsize"),
            "redundant local recordsize leaked: {a}"
        );
        assert!(
            t.contains("\"tank/a/b\" = { properties = { recordsize = \"16K\"; }; };"),
            "{t}"
        );
        // Externally owned properties are not copied.
        assert!(!t.contains("sharenfs") && !t.contains("znapzend"));
        // Snapshots are not datasets.
        assert!(!t.contains("snap"));
    }

    #[test]
    fn volumes_and_encrypted_datasets() {
        let g = run(&dump(), &[], "");
        let t = &flat(&g.text);
        assert!(t.contains("type = \"volume\";"));
        assert!(t.contains("volblocksize = \"16K\"") && t.contains("volsize = \"1073741824\""));
        assert!(t.contains("refreservation = \"none\""));
        let enc = t.split("\"tank/enc\" = {").nth(1).unwrap();
        assert!(
            enc.contains("create = \"manual\";") && enc.contains("encryption = \"aes-256-gcm\""),
            "{enc}"
        );
    }

    #[test]
    fn runtime_subtree_and_notes() {
        let mut d = dump();
        d.push_str("tank/a/b/layer1\ttype\tfilesystem\t-\n");
        let notes = "tank/a\tcomment\tI7: deliberate\ntank/a/b\truntime\n";
        let g = run(&d, &["tank/a/b".to_string()], notes);
        assert!(g.text.contains("# I7: deliberate"));
        assert!(g.text.contains("children = \"runtime\";"));
        assert!(!g.text.contains("layer1"));
    }

    #[test]
    fn long_comments_wrap() {
        let lines = wrap(&"word ".repeat(40), 40);
        assert!(lines.len() > 4 && lines.iter().all(|l| l.len() <= 40));
    }

    #[test]
    fn mountpoint_defaults_are_derived() {
        let mut d = dump();
        d.push_str("tank/a/c\ttype\tfilesystem\t-\ntank/a/c\tcasesensitivity\tsensitive\t-\ntank/a/c\tnormalization\tnone\t-\ntank/a/c\tutf8only\toff\t-\ntank/a/c\tacltype\tposix\tinherited from tank/a\ntank/a/c\tmountpoint\t/srv/c\tlocal\n");
        let g = run(&d, &[], "");
        assert!(
            flat(&g.text)
                .contains("\"tank/a/c\" = { properties = { mountpoint = \"/srv/c\"; }; };"),
            "{}",
            g.text
        );
        assert!(g.warnings.is_empty(), "{:?}", g.warnings);
    }
}
