//! Provider settings a model inherits (`packages/core/src/model/inherit.ts`, 2.6.7 #74896).
//!
//! A provider declared on Amazon Bedrock (its ID, `canonical` or package) keeps its AWS settings (`profile`,
//! `credentials`, `auth`, the legacy key names and `region`) away from models on another provider's package, where
//! they would go out as provider options in the request body. Alibaba keeps `region`, which picks its endpoint.

use super::types::{omit, package_name, ProviderInfo, CATALOG_PACKAGES, PACKAGE_ALIASES};
use crate::json::Object;

/// models.dev and Console name a transcription model's wire protocol instead of a provider package; the generic
/// entrypoint serves that protocol on any host at the model's base URL (`transcriptionEntrypoints`).
pub const TRANSCRIPTION_ENTRYPOINTS: &[(&str, &str)] =
    &[("@opencode/ai/protocols/openai-transcription", "@opencode/ai/providers/openai-compatible/transcriptions")];

/// The provider a bundled `@opencode/ai/providers/*` entrypoint belongs to (`ProviderPackages.get(...).provider`):
/// `None` for a custom package.
pub fn package_provider(specifier: &str) -> Option<&'static str> {
    let exact = PACKAGE_ALIASES.iter().find(|(from, _)| *from == specifier).map(|(_, to)| *to).unwrap_or(specifier);
    let known = CATALOG_PACKAGES.iter().find(|p| **p == exact)?;
    let first = known.strip_prefix("@opencode/ai/providers/")?.split('/').next()?;
    Some(match first {
        "moonshot" => "moonshotai",
        "google-vertex-messages" => "google-vertex",
        other => other,
    })
}

// Includes legacy AWS settings, for an alias that switches packages before Bedrock can translate them.
const BEDROCK: &[&str] =
    &["profile", "credentials", "auth", "accessKeyId", "secretAccessKey", "sessionToken", "credentialProvider", "bearerToken", "endpoint"];
const REGIONAL: &[&str] = &[
    "profile",
    "credentials",
    "auth",
    "accessKeyId",
    "secretAccessKey",
    "sessionToken",
    "credentialProvider",
    "bearerToken",
    "endpoint",
    "region",
];

/// `inheritedSettings(provider, specifier)`: the provider's settings a model on `specifier` (else the provider's
/// package) inherits. Filtered before both overlays, so a model's and a variant's own settings still win.
pub fn inherited_settings(provider: Option<&ProviderInfo>, specifier: Option<&str>) -> Option<Object> {
    let provider = provider?;
    let settings = provider.settings.as_ref()?;
    let bedrock = "amazon-bedrock";
    if provider.canonical.as_deref().unwrap_or(&provider.id) != bedrock
        && package_provider(&package_name(&provider.package)) != Some(bedrock)
    {
        return Some(settings.clone());
    }
    let name = package_name(specifier.unwrap_or(&provider.package));
    let name = TRANSCRIPTION_ENTRYPOINTS.iter().find(|(from, _)| *from == name).map(|(_, to)| to.to_string()).unwrap_or(name);
    // Custom packages own their settings.
    match package_provider(&name) {
        None => Some(settings.clone()),
        Some(target) if target == bedrock => Some(settings.clone()),
        Some("alibaba") => Some(omit(settings, BEDROCK)),
        Some(_) => Some(omit(settings, REGIONAL)),
    }
}
