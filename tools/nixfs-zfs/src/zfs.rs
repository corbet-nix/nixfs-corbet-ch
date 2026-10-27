// SPDX-License-Identifier: MIT OR Apache-2.0
//! The only module that talks to ZFS. It knows how to list, read, create, set, inherit and mount,
//! and nothing else: there is no code path for destroy, rename, unmount, rollback, promote, send
//! or receive, so none can be reached.

use crate::model::Kind;
use std::collections::BTreeMap;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub struct PropRow {
    pub value: String,
    pub source: String,
}

/// dataset name -> property -> row
pub type Props = BTreeMap<String, BTreeMap<String, PropRow>>;

#[derive(Clone, Debug)]
pub struct CreateSpec {
    pub name: String,
    pub kind: Kind,
    /// Only for volumes: thin-provisioned (`zfs create -s`). Immutable at creation.
    pub sparse: bool,
    /// Only for volumes: the size in the catalog's spelling.
    pub volsize: Option<String>,
    /// `-o` properties, sorted.
    pub props: Vec<(String, String)>,
}

pub trait Zfs {
    /// `Ok(None)` when the pool does not exist or is not imported.
    fn pool_health(&self, pool: &str) -> Result<Option<String>, String>;
    /// name -> "filesystem" | "volume", for the pool and everything below it.
    fn list(&self, pool: &str) -> Result<BTreeMap<String, String>, String>;
    /// Does this OpenZFS know the property?
    fn supported(&self, pool: &str, prop: &str) -> Result<bool, String>;
    fn get(&self, names: &[String], props: &[String]) -> Result<Props, String>;
    fn create(&self, spec: &CreateSpec) -> Result<(), String>;
    fn set(&self, name: &str, prop: &str, value: &str) -> Result<(), String>;
    fn inherit(&self, name: &str, prop: &str) -> Result<(), String>;
    fn mount(&self, name: &str) -> Result<(), String>;
}

// ---------------------------------------------------------------------------------------------
// The real thing
// ---------------------------------------------------------------------------------------------

pub struct RealZfs {
    pub zfs: String,
    pub zpool: String,
    /// Refuse every mutating call (dry runs against a production pool).
    pub read_only: bool,
    pub timeout: Duration,
}

struct Output {
    ok: bool,
    stdout: String,
    stderr: String,
}

impl RealZfs {
    fn run(&self, bin: &str, args: &[String]) -> Result<Output, String> {
        let mut child = Command::new(bin)
            .args(args)
            .env("LC_ALL", "C")
            .env("LANG", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run {bin}: {e}"))?;
        let mut out = child.stdout.take().ok_or("no stdout")?;
        let mut err = child.stderr.take().ok_or("no stderr")?;
        let t_out = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = out.read_to_end(&mut b);
            b
        });
        let t_err = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = err.read_to_end(&mut b);
            b
        });
        let deadline = Instant::now() + self.timeout;
        let status = loop {
            match child
                .try_wait()
                .map_err(|e| format!("waiting for {bin}: {e}"))?
            {
                Some(s) => break s,
                None => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(format!(
                            "{bin} {} timed out after {:?}",
                            args.join(" "),
                            self.timeout
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        };
        let so = t_out.join().unwrap_or_default();
        let se = t_err.join().unwrap_or_default();
        Ok(Output {
            ok: status.success(),
            stdout: String::from_utf8_lossy(&so).into_owned(),
            stderr: String::from_utf8_lossy(&se).trim().to_string(),
        })
    }

    fn zfs_ok(&self, args: &[String]) -> Result<String, String> {
        let o = self.run(&self.zfs, args)?;
        if o.ok {
            Ok(o.stdout)
        } else {
            Err(format!("zfs {}: {}", args.join(" "), o.stderr))
        }
    }

    fn guard(&self) -> Result<(), String> {
        if self.read_only {
            Err("read-only mode: refusing to change anything".into())
        } else {
            Ok(())
        }
    }
}

fn s(x: &str) -> String {
    x.to_string()
}

pub fn parse_get_output(text: &str) -> Result<Props, String> {
    let mut props: Props = BTreeMap::new();
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() != 4 {
            return Err(format!("unparsable zfs get line: {line:?}"));
        }
        props.entry(f[0].to_string()).or_default().insert(
            f[1].to_string(),
            PropRow {
                value: f[2].to_string(),
                source: f[3].to_string(),
            },
        );
    }
    Ok(props)
}

impl Zfs for RealZfs {
    fn pool_health(&self, pool: &str) -> Result<Option<String>, String> {
        let o = self.run(
            &self.zpool,
            &[
                s("list"),
                s("-H"),
                s("-o"),
                s("name,health"),
                pool.to_string(),
            ],
        )?;
        if !o.ok {
            if o.stderr.contains("no such pool") {
                return Ok(None);
            }
            return Err(format!("zpool list {pool}: {}", o.stderr));
        }
        let line = o
            .stdout
            .lines()
            .next()
            .ok_or("zpool list returned nothing")?;
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() != 2 || f[0] != pool {
            return Err(format!("unparsable zpool list line: {line:?}"));
        }
        Ok(Some(f[1].to_string()))
    }

    fn list(&self, pool: &str) -> Result<BTreeMap<String, String>, String> {
        let out = self.zfs_ok(&[
            s("list"),
            s("-H"),
            s("-p"),
            s("-t"),
            s("filesystem,volume"),
            s("-o"),
            s("name,type"),
            s("-r"),
            pool.to_string(),
        ])?;
        let mut m = BTreeMap::new();
        for line in out.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() != 2 || !(f[1] == "filesystem" || f[1] == "volume") {
                return Err(format!("unparsable zfs list line: {line:?}"));
            }
            m.insert(f[0].to_string(), f[1].to_string());
        }
        Ok(m)
    }

    fn supported(&self, pool: &str, prop: &str) -> Result<bool, String> {
        let o = self.run(
            &self.zfs,
            &[
                s("get"),
                s("-H"),
                s("-o"),
                s("value"),
                prop.to_string(),
                pool.to_string(),
            ],
        )?;
        if o.ok {
            return Ok(true);
        }
        if o.stderr.contains("invalid property") || o.stderr.contains("bad property list") {
            return Ok(false);
        }
        Err(format!("zfs get {prop} {pool}: {}", o.stderr))
    }

    fn get(&self, names: &[String], props: &[String]) -> Result<Props, String> {
        let mut all: Props = BTreeMap::new();
        for chunk in names.chunks(40) {
            let mut args = vec![
                s("get"),
                s("-H"),
                s("-p"),
                s("-o"),
                s("name,property,value,source"),
                s("-t"),
                s("filesystem,volume"),
                props.join(","),
            ];
            args.extend(chunk.iter().cloned());
            let out = self.zfs_ok(&args)?;
            for (k, v) in parse_get_output(&out)? {
                all.entry(k).or_default().extend(v);
            }
        }
        Ok(all)
    }

    fn create(&self, spec: &CreateSpec) -> Result<(), String> {
        self.guard()?;
        let mut args = vec![s("create")];
        if spec.sparse && spec.kind == Kind::Volume {
            args.push(s("-s"));
        }
        match spec.kind {
            Kind::Filesystem => args.push(s("-u")),
            Kind::Volume => {
                let size = spec.volsize.as_ref().ok_or("a volume needs a size")?;
                args.push(s("-V"));
                args.push(size.clone());
            }
        }
        for (k, v) in &spec.props {
            args.push(s("-o"));
            args.push(format!("{k}={v}"));
        }
        args.push(spec.name.clone());
        self.zfs_ok(&args).map(|_| ())
    }

    fn set(&self, name: &str, prop: &str, value: &str) -> Result<(), String> {
        self.guard()?;
        self.zfs_ok(&[s("set"), format!("{prop}={value}"), name.to_string()])
            .map(|_| ())
    }

    fn inherit(&self, name: &str, prop: &str) -> Result<(), String> {
        self.guard()?;
        self.zfs_ok(&[s("inherit"), prop.to_string(), name.to_string()])
            .map(|_| ())
    }

    fn mount(&self, name: &str) -> Result<(), String> {
        self.guard()?;
        self.zfs_ok(&[s("mount"), name.to_string()]).map(|_| ())
    }
}

// ---------------------------------------------------------------------------------------------
// A recorded pool: `zfs get -H -p -o name,property,value,source all -r <pool>` read from a file.
// Read-only by construction; used for offline dry runs and for the catalog round-trip check.
// ---------------------------------------------------------------------------------------------

pub struct DumpZfs {
    props: Props,
}

impl DumpZfs {
    pub fn from_text(text: &str) -> Result<DumpZfs, String> {
        let mut props = parse_get_output(text)?;
        props.retain(|name, _| !name.contains('@') && !name.contains('#'));
        Ok(DumpZfs { props })
    }
}

impl Zfs for DumpZfs {
    fn pool_health(&self, pool: &str) -> Result<Option<String>, String> {
        Ok(self.props.contains_key(pool).then(|| "ONLINE".to_string()))
    }

    fn list(&self, pool: &str) -> Result<BTreeMap<String, String>, String> {
        let mut m = BTreeMap::new();
        for (name, rows) in &self.props {
            if name == pool || name.starts_with(&format!("{pool}/")) {
                let t = rows
                    .get("type")
                    .map(|r| r.value.as_str())
                    .unwrap_or("filesystem");
                m.insert(name.clone(), t.to_string());
            }
        }
        Ok(m)
    }

    fn supported(&self, _pool: &str, prop: &str) -> Result<bool, String> {
        Ok(self.props.values().any(|rows| rows.contains_key(prop)))
    }

    fn get(&self, names: &[String], props: &[String]) -> Result<Props, String> {
        let mut out: Props = BTreeMap::new();
        for n in names {
            let rows = self
                .props
                .get(n)
                .ok_or_else(|| format!("dataset does not exist: {n}"))?;
            let entry = out.entry(n.clone()).or_default();
            for p in props {
                if let Some(r) = rows.get(p) {
                    entry.insert(p.clone(), r.clone());
                }
            }
        }
        Ok(out)
    }

    fn create(&self, _: &CreateSpec) -> Result<(), String> {
        Err("a recorded pool is read-only".into())
    }
    fn set(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
        Err("a recorded pool is read-only".into())
    }
    fn inherit(&self, _: &str, _: &str) -> Result<(), String> {
        Err("a recorded pool is read-only".into())
    }
    fn mount(&self, _: &str) -> Result<(), String> {
        Err("a recorded pool is read-only".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_get_output() {
        let p = parse_get_output(
            "tank\trecordsize\t131072\tdefault\ntank/a\tcompression\tzstd\tlocal\n",
        )
        .unwrap();
        assert_eq!(p["tank"]["recordsize"].value, "131072");
        assert_eq!(p["tank/a"]["compression"].source, "local");
        assert!(parse_get_output("only\ttwo\n").is_err());
    }

    #[test]
    fn dump_ignores_snapshots_and_refuses_changes() {
        let d = DumpZfs::from_text(
            "tank\ttype\tfilesystem\t-\ntank@s\ttype\tsnapshot\t-\ntank/v\ttype\tvolume\t-\n",
        )
        .unwrap();
        let l = d.list("tank").unwrap();
        assert_eq!(l.len(), 2);
        assert_eq!(l["tank/v"], "volume");
        assert!(d.set("tank", "x", "y").is_err());
        assert_eq!(d.pool_health("tank").unwrap().as_deref(), Some("ONLINE"));
        assert_eq!(d.pool_health("other").unwrap(), None);
    }
}
