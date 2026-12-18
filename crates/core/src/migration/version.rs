//! Minimal semver-like version comparison for the migration readiness gate.
//!
//! # Parsing rules
//!
//! A `min_version` value is treated as a **product version** only when it
//! parses as a dotted numeric version (`major[.minor[.patch]]`, optional
//! pre-release after `-`, optional build metadata after `+`). Otherwise it
//! falls back to the legacy exact match against the migration id or product
//! version, so timestamp / free-form ids keep their previous behavior.
//!
//! - A leading `v`/`V` is ignored.
//! - Core components are compared numerically; missing trailing components
//!   are treated as zero.
//! - A release (no pre-release) ranks above any pre-release of the same core.
//! - Pre-release identifiers compare element-wise: numeric identifiers by
//!   value, alphanumeric identifiers lexically; `Numeric` sorts before
//!   `Alphanumeric`.
//! - Build metadata (`+…`) is ignored, per semver.
//! - An empty value, or a value with no leading digit in a core component,
//!   does not parse as a version.

use std::cmp::Ordering;

/// One pre-release identifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreRelease {
    /// Numeric pre-release identifier (e.g. `1` in `2.0.0-rc.1`).
    Numeric(u64),
    /// Alphanumeric pre-release identifier (e.g. `rc` in `2.0.0-rc.1`).
    Alphanumeric(String),
}

/// A parsed product version: numeric core components and an optional
/// pre-release. `None` pre-release means a stable release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// Numeric core components (`major`, `minor`, `patch`, …).
    pub components: Vec<u64>,
    /// Pre-release identifiers; `None` is a release and sorts above a
    /// pre-release of the same core.
    pub pre_release: Option<Vec<PreRelease>>,
}

/// Splits a version string into `(core, pre, metadata)`.
fn split_parts(raw: &str) -> Option<(&str, Option<&str>, &str)> {
    let trimmed = raw.trim();
    let without_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'));
    let core_and_rest = without_v.unwrap_or(trimmed);
    let (core_and_pre, metadata) = match core_and_rest.split_once('+') {
        Some((core_pre, meta)) => (core_pre, meta),
        None => (core_and_rest, ""),
    };
    let (core, pre) = match core_and_pre.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (core_and_pre, None),
    };
    if core.is_empty() {
        return None;
    }
    Some((core, pre, metadata))
}

fn parse_pre_release(pre: &str) -> Option<Vec<PreRelease>> {
    let mut ids = Vec::new();
    for id in pre.split('.') {
        if id.is_empty() {
            return None;
        }
        if let Ok(n) = id.parse::<u64>() {
            ids.push(PreRelease::Numeric(n));
        } else {
            ids.push(PreRelease::Alphanumeric(id.to_string()));
        }
    }
    Some(ids)
}

/// Parses a product version. Returns `None` when the value is empty or does
/// not contain a leading numeric core component.
pub fn parse_version(raw: &str) -> Option<Version> {
    let (core, pre, _metadata) = split_parts(raw)?;
    let mut components = Vec::new();
    for part in core.split('.') {
        let digits: String = part.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            return None;
        }
        let number: u64 = digits.parse().ok()?;
        components.push(number);
    }
    if components.is_empty() {
        return None;
    }
    let pre_release = match pre {
        Some(pre) => parse_pre_release(pre),
        None => None,
    };
    Some(Version {
        components,
        pre_release,
    })
}

fn compare_pre_release(a: &[PreRelease], b: &[PreRelease]) -> Ordering {
    for (x, y) in a.iter().zip(b.iter()) {
        let ord = match (x, y) {
            (PreRelease::Numeric(x), PreRelease::Numeric(y)) => x.cmp(y),
            (PreRelease::Numeric(_), PreRelease::Alphanumeric(_)) => Ordering::Less,
            (PreRelease::Alphanumeric(_), PreRelease::Numeric(_)) => Ordering::Greater,
            (PreRelease::Alphanumeric(x), PreRelease::Alphanumeric(y)) => x.cmp(y),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    a.len().cmp(&b.len())
}

/// Compares two parsed versions according to the semver-like rules above.
pub fn compare_version(a: &Version, b: &Version) -> Ordering {
    let max = a.components.len().max(b.components.len());
    for i in 0..max {
        let x = a.components.get(i).copied().unwrap_or(0);
        let y = b.components.get(i).copied().unwrap_or(0);
        match x.cmp(&y) {
            Ordering::Equal => continue,
            ord => return ord,
        }
    }
    // Release (None) ranks above pre-release (Some).
    match (&a.pre_release, &b.pre_release) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a_pre), Some(b_pre)) => compare_pre_release(a_pre, b_pre),
    }
}

/// Whether an applied migration satisfies the requested minimum version.
///
/// Rules:
/// - An empty `min_version` never satisfies (the gate skips the check when the
///   option is `None`).
/// - When `min_version` parses as a product version, the gate is satisfied if
///   any applied entry's `product_version` parses and compares `>=` the
///   requested version. Unparseable product versions are skipped rather than
///   counted as satisfied.
/// - When `min_version` does not parse as a version, legacy exact match
///   against the migration id or product version applies unchanged.
pub fn min_version_satisfied(
    applied_id: &str,
    applied_product_version: &str,
    min_version: &str,
) -> bool {
    if min_version.trim().is_empty() {
        return false;
    }
    match parse_version(min_version) {
        Some(req) => match parse_version(applied_product_version) {
            Some(actual) => compare_version(&actual, &req) != Ordering::Less,
            None => false,
        },
        None => applied_id == min_version || applied_product_version == min_version,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_version_is_not_satisfied() {
        assert!(!min_version_satisfied("m001", "2.11.0", "2.12.0"));
    }

    #[test]
    fn equal_version_is_satisfied() {
        assert!(min_version_satisfied("m001", "2.12.0", "2.12.0"));
    }

    #[test]
    fn newer_version_is_satisfied() {
        assert!(min_version_satisfied("m001", "2.13.1", "2.12.0"));
    }

    #[test]
    fn missing_patch_component_is_padded_to_zero() {
        assert!(min_version_satisfied("m001", "2.12", "2.12.0"));
        assert!(min_version_satisfied("m001", "2.12.0", "2.12"));
        assert!(!min_version_satisfied("m001", "2.11", "2.12.0"));
    }

    #[test]
    fn v_prefix_is_ignored() {
        assert!(min_version_satisfied("m001", "v2.12.0", "2.12.0"));
        assert!(min_version_satisfied("m001", "2.12.0", "v2.12.0"));
    }

    #[test]
    fn pre_release_ranks_below_release() {
        assert!(parse_version("2.12.0-alpha").is_some());
        let release = parse_version("2.12.0").unwrap();
        let pre = parse_version("2.12.0-alpha").unwrap();
        assert_eq!(compare_version(&release, &pre), Ordering::Greater);
        // A pre-release database does not satisfy a release minimum.
        assert!(!min_version_satisfied("m001", "2.12.0-alpha", "2.12.0"));
        // But it satisfies the matching pre-release minimum.
        assert!(min_version_satisfied(
            "m001",
            "2.12.0-alpha",
            "2.12.0-alpha"
        ));
    }

    #[test]
    fn invalid_version_falls_back_to_exact_match() {
        // Non-version minimum: legacy exact match against id or product version.
        assert!(min_version_satisfied("m001", "test", "m001"));
        assert!(min_version_satisfied("m001", "test", "test"));
        assert!(!min_version_satisfied("m001", "test", "missing"));
        // Unparseable applied product version never satisfies a version minimum.
        assert!(!min_version_satisfied("m001", "not-a-version", "2.12.0"));
    }

    #[test]
    fn empty_version_never_satisfies() {
        assert!(!min_version_satisfied("m001", "2.12.0", ""));
        assert!(!min_version_satisfied("", "", ""));
    }

    #[test]
    fn build_metadata_is_ignored() {
        assert!(min_version_satisfied("m001", "2.12.0+build.42", "2.12.0"));
    }
}
