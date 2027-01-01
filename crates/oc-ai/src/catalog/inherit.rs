//! Connection settings and the packages they belong to (`packages/core/src/model/inherit.ts`, 2.6.7 #74896, 2.7.0).
//!
//! A provider's plugin or config sets these for the whole provider (Amazon Bedrock's AWS settings, Azure's
//! `resourceName`, a Cloudflare account…). A model on another provider's package would send them as options in the
//! request body, so it neither inherits them nor hands them to the package.

use super::native::{native, NativeContext};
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

/// Connection settings (`keys`) that only the packages of `owners` take.
struct Rule {
    keys: &'static [&'static str],
    owners: &'static [&'static str],
    /// Only the provider's own settings are withheld; a model or variant that sets one explicitly keeps it.
    inherit_only: bool,
}

const fn rule(keys: &'static [&'static str], owners: &'static [&'static str]) -> Rule {
    Rule { keys, owners, inherit_only: false }
}

// Includes legacy AWS settings, for an alias that switches packages before Bedrock can translate them.
const BEDROCK: &[&str] =
    &["profile", "credentials", "auth", "accessKeyId", "secretAccessKey", "sessionToken", "credentialProvider", "bearerToken", "endpoint"];
const ALIBABA_RULES: &[Rule] = &[
    rule(&["workspaceID"], &["alibaba"]),
    Rule { keys: &["region"], owners: &["alibaba", "amazon-bedrock"], inherit_only: true },
];
const BEDROCK_RULES: &[Rule] = &[
    rule(BEDROCK, &["amazon-bedrock"]),
    Rule { keys: &["region"], owners: &["amazon-bedrock", "alibaba"], inherit_only: true },
];
const AZURE_RULES: &[Rule] = &[rule(&["resourceName", "apiVersion", "useDeploymentBasedUrls"], &["azure"])];
const CLOUDFLARE_RULES: &[Rule] = &[rule(&["accountId", "gatewayId"], &["cloudflare-ai-gateway", "cloudflare-workers-ai"])];
const GITLAB_RULES: &[Rule] = &[rule(&["instanceUrl"], &["gitlab"])];
const VERTEX_RULES: &[Rule] = &[rule(&["location"], &["google-vertex"]), rule(&["project"], &["google-vertex", "openai"])];
const OPENAI_RULES: &[Rule] = &[rule(&["organization"], &["openai"]), rule(&["project"], &["openai", "google-vertex"])];
const SNOWFLAKE_RULES: &[Rule] = &[rule(&["account", "token"], &[])];

/// `CONNECTION_SETTINGS`, by the provider that sets them (2.7.0).
fn connection_settings(provider: &str) -> &'static [Rule] {
    match provider {
        "alibaba" => ALIBABA_RULES,
        "amazon-bedrock" => BEDROCK_RULES,
        "azure" => AZURE_RULES,
        "cloudflare-ai-gateway" | "cloudflare-workers-ai" => CLOUDFLARE_RULES,
        "gitlab" => GITLAB_RULES,
        "google-vertex" => VERTEX_RULES,
        "openai" => OPENAI_RULES,
        "snowflake-cortex" => SNOWFLAKE_RULES,
        _ => &[],
    }
}

/// `inheritedSettings(provider, specifier)`: the provider's settings a model on `specifier` (else the provider's
/// package) inherits. Filtered before both overlays, so a model's and a variant's own settings still win.
pub fn inherited_settings(provider: Option<&ProviderInfo>, specifier: Option<&str>) -> Option<Object> {
    let provider = provider?;
    let settings = provider.settings.as_ref()?;
    let id = provider.canonical.as_deref().unwrap_or(&provider.id);
    let owner = package_owner(&provider.package);
    let keys = omitted_keys(&[Some(id), owner.as_deref()], specifier.unwrap_or(&provider.package), true);
    Some(omit(settings, &keys))
}

/// `foreignConnectionKeys(model, specifier)`: the provider's connection settings a model on `specifier` doesn't hand to
/// its package. `provider` is the model's `canonical` provider, else its own: a provider declared with `canonical`
/// copies that one's settings, so it takes the same exclusions (2.6.7, #74596).
pub fn foreign_connection_keys(provider: &str, specifier: &str) -> Vec<&'static str> {
    omitted_keys(&[Some(provider)], specifier, false)
}

fn omitted_keys(sources: &[Option<&str>], specifier: &str, inherit: bool) -> Vec<&'static str> {
    // Custom third-party packages own their constructor and request settings.
    let Some(target) = package_owner(specifier) else { return vec![] };
    let mut out: Vec<&'static str> = vec![];
    for rule in sources.iter().flatten().flat_map(|id| connection_settings(id)) {
        if (rule.inherit_only && !inherit) || rule.owners.contains(&target.as_str()) {
            continue;
        }
        for key in rule.keys {
            if !out.contains(key) {
                out.push(key);
            }
        }
    }
    out
}

/// `packageOwner(specifier)`: the provider whose connection settings a package takes; `None` for a custom package.
fn package_owner(specifier: &str) -> Option<String> {
    let name = package_name(specifier);
    if name.is_empty() {
        return None;
    }
    let context = NativeContext { provider_id: "", canonical: None, model_id: None, shape: None, settings: None };
    let resolved = TRANSCRIPTION_ENTRYPOINTS
        .iter()
        .find(|(from, _)| *from == name)
        .map(|(_, to)| to.to_string())
        .or_else(|| native(&name, &context))
        .unwrap_or(name);
    if let Some(builtin) = package_provider(&resolved) {
        return Some(builtin.to_string());
    }
    match resolved.as_str() {
        "gitlab-ai-provider" => Some("gitlab".into()),
        "@jerome-benoit/sap-ai-provider-v2" | "@jerome-benoit/sap-ai-provider" => Some("sap-ai-core".into()),
        other => other.strip_prefix("@ai-sdk/").and_then(|rest| rest.split('/').next()).map(String::from),
    }
}
