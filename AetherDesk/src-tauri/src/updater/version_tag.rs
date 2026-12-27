//! Release tag prefix classification, normalization, and version comparison.

pub(super) const DLL_TAG_PREFIXES: &[&str] = &["dll-", "dll-v"];
pub(super) const DESK_TAG_PREFIXES: &[&str] = &["desk-", "desk-v"];
pub(super) const TDLL_TAG_PREFIXES: &[&str] = &["tdll-", "tdll-v"];
pub(super) const TDESK_TAG_PREFIXES: &[&str] = &["tdesk-", "tdesk-v"];

pub(super) fn tag_has_prefix(tag: &str, prefixes: &[&str]) -> bool {
    let lower = tag.to_lowercase();
    prefixes.iter().any(|prefix| lower.starts_with(prefix))
}

/// Returns the version portion of a tag, stripping the component and
/// optional `v` prefix. Handles both stable (`desk-`, `dll-`) and test
/// (`tdesk-`, `tdll-`) streams.
pub(super) fn component_version_from_tag(tag: &str) -> String {
    let lower = tag.to_lowercase();
    let without_component = if let Some(rest) = lower.strip_prefix("tdesk-") {
        rest
    } else if let Some(rest) = lower.strip_prefix("tdll-") {
        rest
    } else if let Some(rest) = lower.strip_prefix("desk-") {
        rest
    } else if let Some(rest) = lower.strip_prefix("dll-") {
        rest
    } else {
        lower.as_str()
    };
    without_component
        .strip_prefix('v')
        .unwrap_or(without_component)
        .to_string()
}

pub(super) fn is_test_tag(tag: &str) -> bool {
    tag_has_prefix(tag, TDESK_TAG_PREFIXES) || tag_has_prefix(tag, TDLL_TAG_PREFIXES)
}

pub(super) fn display_version_from_tag(tag_or_version: &str) -> String {
    let version = component_version_from_tag(tag_or_version);
    if version.trim().is_empty() || version == "n/a" {
        "N/A".to_string()
    } else {
        format!("v{}", version)
    }
}

/// True only when the GitHub tag represents a version NEWER than the
/// installed one.
pub(super) fn latest_is_newer_than(installed: &str, latest_tag: &str) -> bool {
    let installed_norm = normalize_version(installed);
    let latest_norm = component_version_from_tag(latest_tag);
    if installed_norm.is_empty()
        || latest_norm.is_empty()
        || installed_norm.eq_ignore_ascii_case("n/a")
        || latest_norm.eq_ignore_ascii_case("n/a")
    {
        return false;
    }
    compare_version_tags(&latest_norm, &installed_norm) == std::cmp::Ordering::Greater
}

fn normalize_version(version: &str) -> String {
    let lower = version.trim().to_ascii_lowercase();
    lower
        .trim_start_matches("tdesk-")
        .trim_start_matches("tdll-")
        .trim_start_matches("desk-")
        .trim_start_matches("dll-")
        .trim_start_matches('v')
        .to_string()
}

fn version_sort_key_from_tag(tag: &str) -> Vec<u64> {
    component_version_from_tag(tag)
        .split('.')
        .map(|part| {
            part.chars()
                .take_while(|ch| ch.is_ascii_digit())
                .collect::<String>()
                .parse::<u64>()
                .unwrap_or(0)
        })
        .collect()
}

pub(super) fn compare_version_tags(a: &str, b: &str) -> std::cmp::Ordering {
    let a_key = version_sort_key_from_tag(a);
    let b_key = version_sort_key_from_tag(b);
    let max_len = a_key.len().max(b_key.len());

    for index in 0..max_len {
        let a_part = *a_key.get(index).unwrap_or(&0);
        let b_part = *b_key.get(index).unwrap_or(&0);
        match a_part.cmp(&b_part) {
            std::cmp::Ordering::Equal => continue,
            ordering => return ordering,
        }
    }

    std::cmp::Ordering::Equal
}
