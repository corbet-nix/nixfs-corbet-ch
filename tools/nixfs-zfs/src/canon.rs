// SPDX-License-Identifier: MIT OR Apache-2.0
//! Canonical forms of property values, so that the catalog's human spelling and the parsable
//! (`zfs get -p`) spelling of the live pool compare equal.

use crate::policy::Policy;

/// `128K`, `1M`, `16m`, `4096`: an integer with an optional binary unit. Anything else (decimals,
/// words) is not a size this tool can compare exactly, so it returns None.
pub fn parse_size(s: &str) -> Option<u128> {
    let s = s.trim();
    let (digits, unit) = match s.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((i, _)) => (&s[..i], &s[i..]),
        None => (s, ""),
    };
    if digits.is_empty() {
        return None;
    }
    let n: u128 = digits.parse().ok()?;
    let shift = match unit {
        "" | "B" => 0,
        "K" | "k" | "KB" | "KiB" => 10,
        "M" | "m" | "MB" | "MiB" => 20,
        "G" | "g" | "GB" | "GiB" => 30,
        "T" | "t" | "TB" | "TiB" => 40,
        "P" | "p" | "PB" | "PiB" => 50,
        "E" | "e" | "EB" | "EiB" => 60,
        _ => return None,
    };
    n.checked_mul(1u128 << shift)
}

/// Format a byte count the way a catalog should spell it: the largest unit that divides exactly.
pub fn format_size(bytes: u128) -> String {
    if bytes == 0 {
        return "0".to_string();
    }
    let units = [
        ("E", 60),
        ("P", 50),
        ("T", 40),
        ("G", 30),
        ("M", 20),
        ("K", 10),
    ];
    for (name, shift) in units {
        if bytes.is_multiple_of(1u128 << shift) {
            return format!("{}{}", bytes >> shift, name);
        }
    }
    bytes.to_string()
}

pub fn canon(prop: &str, value: &str, policy: &Policy) -> String {
    let v = value.trim();
    if policy.size_properties.contains(prop) {
        let zero_means_none = matches!(
            prop,
            "quota" | "refquota" | "reservation" | "refreservation"
        );
        if v == "none" || (zero_means_none && v == "0") {
            return if zero_means_none {
                "none".to_string()
            } else {
                v.to_string()
            };
        }
        return match parse_size(v) {
            Some(b) => b.to_string(),
            None => v.to_string(),
        };
    }
    match prop {
        "acltype" if v == "posixacl" => "posix".to_string(),
        "compression" if v == "on" => "lz4".to_string(),
        "compression" if v == "zstd-3" => "zstd".to_string(),
        "xattr" if v == "on" => "sa".to_string(),
        _ => v.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p() -> Policy {
        Policy::load().unwrap()
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("128K"), Some(131072));
        assert_eq!(parse_size("1M"), Some(1 << 20));
        assert_eq!(parse_size("16m"), Some(16 << 20));
        assert_eq!(parse_size("10G"), Some(10u128 << 30));
        assert_eq!(parse_size("3.45T"), None);
        assert_eq!(parse_size("none"), None);
        assert_eq!(format_size(131072), "128K");
        assert_eq!(format_size(3793315119104), "3704409296K");
        assert_eq!(format_size(1 << 40), "1T");
    }

    #[test]
    fn canonical_values_match_between_spellings() {
        let p = p();
        assert_eq!(
            canon("recordsize", "1M", &p),
            canon("recordsize", "1048576", &p)
        );
        assert_eq!(canon("quota", "none", &p), canon("quota", "0", &p));
        assert_eq!(canon("refreservation", "10G", &p), "10737418240");
        assert_eq!(canon("special_small_blocks", "0", &p), "0");
        assert_eq!(
            canon("acltype", "posixacl", &p),
            canon("acltype", "posix", &p)
        );
        assert_eq!(
            canon("compression", "zstd-3", &p),
            canon("compression", "zstd", &p)
        );
        assert_eq!(canon("compression", "zstd-19", &p), "zstd-19");
        assert_eq!(canon("xattr", "on", &p), canon("xattr", "sa", &p));
        assert_ne!(
            canon("compression", "lz4", &p),
            canon("compression", "zstd", &p)
        );
    }
}
