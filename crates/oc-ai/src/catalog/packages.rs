//! What the bundled `@opencode/ai/providers/*` entrypoints are, and which of several a provider defaults to
//! (`packages/core/src/provider-packages.ts`, 2.7.0 #77052, #75357).

use super::inherit::package_provider;
use super::types::{CATALOG_PACKAGES, PACKAGE_ALIASES};
use std::cmp::Ordering;

/// The model kind a bundled entrypoint serves (`ProviderPackages.get(...).kind`): `language`, `image`, `video`,
/// `decision`, `embedding`, `speech` or `transcription`. `None` for a package that is not bundled. The generated
/// table names the kind per entrypoint; in all 133 it follows from the last path segment.
pub fn package_kind(specifier: &str) -> Option<&'static str> {
    let exact = PACKAGE_ALIASES.iter().find(|(from, _)| *from == specifier).map(|(_, to)| *to).unwrap_or(specifier);
    let known = CATALOG_PACKAGES.iter().find(|p| **p == exact)?;
    Some(match known.rsplit('/').next()? {
        "images" | "interactions-images" => "image",
        "videos" => "video",
        "decisions" => "decision",
        "embeddings" => "embedding",
        "speech" => "speech",
        "transcriptions" => "transcription",
        _ => "language",
    })
}

/// `a < b ? -1 : a > b ? 1 : 0` on JavaScript strings (UTF-16 code units).
fn js_compare(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// `ProviderPackages.comparePackage(owner, a, b, preferSet)`: a package in `prefer` first, then one that belongs to
/// `owner`, then by name.
pub fn compare_package(owner: Option<&str>, a: &str, b: &str, prefer: Option<&[&str]>) -> Ordering {
    if let Some(prefer) = prefer {
        let order = prefer.contains(&b).cmp(&prefer.contains(&a));
        if order != Ordering::Equal {
            return order;
        }
    }
    if let Some(owner) = owner.filter(|o| !o.is_empty()) {
        let own = |name: &str| package_provider(name) == Some(owner);
        let order = own(b).cmp(&own(a));
        if order != Ordering::Equal {
            return order;
        }
    }
    js_compare(a, b)
}

/// `ProviderPackages.mostCommon(values, compare)`: the most frequent value; among equally frequent ones, the one
/// `compare` puts first (by name when no order is given).
pub fn most_common<'a>(values: impl IntoIterator<Item = &'a str>, compare: impl Fn(&str, &str) -> Ordering) -> Option<&'a str> {
    let mut counts: indexmap::IndexMap<&str, usize> = indexmap::IndexMap::new();
    for value in values {
        *counts.entry(value).or_insert(0) += 1;
    }
    let mut best: Option<(&str, usize)> = None;
    for (value, count) in counts {
        let better = match best {
            None => true,
            Some((name, n)) => count > n || (count == n && compare(value, name) == Ordering::Less),
        };
        if better {
            best = Some((value, count));
        }
    }
    best.map(|(value, _)| value)
}

/// [`most_common`] with ties broken by name.
pub fn most_common_by_name<'a>(values: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    most_common(values, js_compare)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_follow_the_entrypoint() {
        assert_eq!(package_kind("@opencode/ai/providers/openai"), Some("language"));
        assert_eq!(package_kind("@opencode/ai/providers/google-vertex/mistral"), Some("language"));
        assert_eq!(package_kind("@opencode/ai/providers/google/interactions-images"), Some("image"));
        assert_eq!(package_kind("@opencode/ai/providers/openai-compatible/embeddings"), Some("embedding"));
        assert_eq!(package_kind("@opencode/ai/providers/openai/speech"), Some("speech"));
        assert_eq!(package_kind("@opencode/ai/providers/deepgram/transcriptions"), Some("transcription"));
        assert_eq!(package_kind("@opencode/ai/providers/byteplus/videos"), Some("video"));
        assert_eq!(package_kind("@opencode/ai/providers/typesafe-ai/decisions"), Some("decision"));
        // The legacy alias is its replacement; anything else is not bundled.
        assert_eq!(package_kind("@opencode/ai/providers/openai-compatible-responses"), Some("language"));
        assert_eq!(package_kind("aisdk:@ai-sdk/openai"), None);
        assert_eq!(package_kind("@opencode/ai/providers/nope/images"), None);
    }

    #[test]
    fn the_most_common_value_breaks_ties_in_order() {
        assert_eq!(most_common_by_name(["b", "a", "b", "a", "c"]), Some("a"));
        assert_eq!(most_common_by_name(["b", "a", "b"]), Some("b"));
        assert_eq!(most_common_by_name([]), None);
        let (own, other) = ("@opencode/ai/providers/openai-compatible", "@opencode/ai/providers/anthropic");
        let pick = |owner: Option<&str>, prefer: Option<&[&str]>| {
            most_common([own, other], |a, b| compare_package(owner, a, b, prefer))
        };
        // By name, then the owner's package, then the preferred set over both.
        assert_eq!(pick(None, None), Some(other));
        assert_eq!(pick(Some("openai-compatible"), None), Some(own));
        assert_eq!(pick(Some("anthropic"), Some(&[own])), Some(own));
        // An empty owner counts as none.
        assert_eq!(pick(Some(""), None), Some(other));
    }
}
