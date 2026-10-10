// SPDX-License-Identifier: MIT OR Apache-2.0
//! The property policy, shared with the Nix side through `lib/zfs-policy.json` (one source).

use crate::json::{self, Json};
use std::collections::BTreeSet;

const POLICY_JSON: &str = include_str!("../../../lib/zfs-policy.json");

pub struct Policy {
    pub creation_only: BTreeSet<String>,
    pub explicit_at_create_fs: Vec<String>,
    pub explicit_at_create_vol: Vec<String>,
    pub non_inherited: BTreeSet<String>,
    pub never_set: BTreeSet<String>,
    pub reservation_only_on_airbag: BTreeSet<String>,
    pub apply_safe: BTreeSet<String>,
    pub size_properties: BTreeSet<String>,
}

fn strings(v: &Json, what: &str) -> Result<Vec<String>, String> {
    v.as_arr()
        .ok_or_else(|| format!("policy: {what} is not a list"))?
        .iter()
        .map(|x| {
            x.as_str()
                .map(str::to_string)
                .ok_or_else(|| format!("policy: {what} holds a non-string"))
        })
        .collect()
}

impl Policy {
    pub fn load() -> Result<Policy, String> {
        let v = json::parse(POLICY_JSON)?;
        let field = |k: &str| v.get(k).ok_or_else(|| format!("policy: missing '{k}'"));
        let nested = |k: &str, sub: &str| -> Result<Vec<String>, String> {
            let o = field(k)?;
            strings(
                o.get(sub)
                    .ok_or_else(|| format!("policy: missing '{k}.{sub}'"))?,
                k,
            )
        };
        Ok(Policy {
            creation_only: strings(field("creationOnly")?, "creationOnly")?
                .into_iter()
                .collect(),
            explicit_at_create_fs: nested("explicitAtCreate", "filesystem")?,
            explicit_at_create_vol: nested("explicitAtCreate", "volume")?,
            non_inherited: strings(field("nonInherited")?, "nonInherited")?
                .into_iter()
                .collect(),
            never_set: strings(field("neverSet")?, "neverSet")?
                .into_iter()
                .collect(),
            reservation_only_on_airbag: strings(
                field("reservationOnlyOnAirbag")?,
                "reservationOnlyOnAirbag",
            )?
            .into_iter()
            .collect(),
            apply_safe: strings(field("applySafe")?, "applySafe")?
                .into_iter()
                .collect(),
            size_properties: strings(field("sizeProperties")?, "sizeProperties")?
                .into_iter()
                .collect(),
        })
    }

    /// A user property (`namespace:name`) is safe to set; it cannot change how data behaves.
    pub fn is_user_property(name: &str) -> bool {
        name.contains(':')
    }

    pub fn is_creation_only(&self, prop: &str) -> bool {
        self.creation_only.contains(prop)
    }

    /// May apply mode change this property on a live dataset? `volsize` (grow only) and the
    /// airbag's reservation are decided by the planner, which knows the dataset and the values.
    pub fn is_apply_safe(&self, prop: &str) -> bool {
        self.apply_safe.contains(prop) || Policy::is_user_property(prop)
    }

    pub fn explicit_at_create(&self, volume: bool) -> &[String] {
        if volume {
            &self.explicit_at_create_vol
        } else {
            &self.explicit_at_create_fs
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_loads_and_is_consistent() {
        let p = Policy::load().unwrap();
        for must in [
            "casesensitivity",
            "normalization",
            "utf8only",
            "encryption",
            "volblocksize",
        ] {
            assert!(p.is_creation_only(must), "{must} must be creation-only");
        }
        // Nothing creation-only may be apply-safe.
        for c in &p.creation_only {
            assert!(!p.apply_safe.contains(c));
        }
        // The dangerous ones are not on the allow-list.
        for d in [
            "mountpoint",
            "canmount",
            "acltype",
            "readonly",
            "longname",
            "quota",
            "refquota",
        ] {
            assert!(!p.is_apply_safe(d), "{d} must not be apply-safe");
        }
        assert!(p.is_apply_safe("recordsize"));
        assert!(p.is_apply_safe("org.example:tag"));
    }
}
