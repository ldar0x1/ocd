//! The catalog half of the LiteLLM provider plugin (`opencode.provider.litellm`,
//! `packages/core/src/plugin/provider/litellm.ts`, 2.5.1 #68347; on in every build since 2.6.4): the deployments the
//! proxy's `/v1/model/info` lists, and the provider transform. Since 2.6.4 (#71652) the list is read by gateway
//! discovery's `litellm` format ([`super::gateway`]); the discovery itself (connection, key, refresh) runs in
//! `oc_core::litellm`, the browser sign-in in [`crate::credentials::flows::litellm`].

use serde_json::Value;

use super::gateway::Listed;
use super::registry::{CatalogPlugin, ProviderEditor};
use super::types::{Activation, Capabilities, ModelInfo};
use super::variant::{self, Support};
use crate::json::Object;

/// The provider, its integration and the plugin.
pub const PROVIDER_ID: &str = "litellm";
pub const INTEGRATION_ID: &str = "litellm";
pub const PLUGIN_ID: &str = "opencode.provider.litellm";
/// The provider's name, and the integration's.
pub const NAME: &str = "LiteLLM";
/// The package every discovered model uses.
pub const PACKAGE: &str = "@opencode/ai/providers/openai-compatible";
/// LiteLLM's dashboard documents `LITELLM_API_KEY`; its own CLI and SDK read the `LITELLM_PROXY_*` names.
pub const KEY_ENV: [&str; 2] = ["LITELLM_API_KEY", "LITELLM_PROXY_API_KEY"];
pub const BASE_URL_ENV: [&str; 2] = ["LITELLM_BASE_URL", "LITELLM_PROXY_URL"];

/// `gatewayURL(input, "/v1")`: LiteLLM serves its OpenAI routes with and without `/v1`, so both spellings of the URL
/// name the same proxy. An http(s) URL's origin and path without trailing slashes and one `/v1`.
pub fn resolve_root(input: Option<&Value>) -> Option<String> {
    super::gateway::gateway_url(input, "/v1")
}

/// [`resolve_root`] of a string.
pub fn resolve_root_str(input: Option<&str>) -> Option<String> {
    resolve_root(input.map(|s| Value::String(s.to_string())).as_ref())
}

/// The base URL the first of [`BASE_URL_ENV`] that is set and not empty names (`find(Boolean)`).
pub fn env_base_url(env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    BASE_URL_ENV.iter().find_map(|name| env(name).filter(|v| !v.is_empty()))
}

/// `Form.StringField` of the proxy URL, asked by the sign-in and the key method when neither config nor the
/// environment names one.
pub fn base_url_field() -> Value {
    serde_json::json!({
        "type": "string",
        "key": "baseURL",
        "title": "LiteLLM proxy URL",
        "placeholder": "e.g. http://localhost:4000",
        "pattern": "^https?://\\S+$",
        "required": true,
    })
}

/// One deployment as `/v1/model/info` lists it (the fields the plugin reads).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Deployment {
    pub model_name: String,
    /// `litellm_params.model`: what the proxy calls.
    pub model: Option<String>,
    /// `litellm_params.base_model` (2.6.7): the model a deployment with a custom name, such as an Azure one, runs.
    pub base_model: Option<String>,
    /// The deployment's own `model` and `base_model` (2.6.7).
    pub top_model: Option<String>,
    pub top_base_model: Option<String>,
    pub info: DeploymentInfo,
}

/// `model_info` of a deployment.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DeploymentInfo {
    /// 2.6.7: `model_info.base_model`.
    pub base_model: Option<String>,
    pub mode: Option<String>,
    pub max_input_tokens: Option<f64>,
    pub max_output_tokens: Option<f64>,
    pub supports_function_calling: Option<bool>,
    pub supports_vision: Option<bool>,
    pub supports_pdf_input: Option<bool>,
    pub supports_reasoning: Option<bool>,
    /// 2.6.7 (#69752): the efforts the deployment accepts, and the one it uses when none is asked for.
    pub reasoning_effort_levels: Option<Vec<String>>,
    pub default_reasoning_effort: Option<String>,
    pub input_cost_per_token: Option<f64>,
    pub output_cost_per_token: Option<f64>,
    pub cache_read_input_token_cost: Option<f64>,
    pub cache_creation_input_token_cost: Option<f64>,
}

/// `Schema.optional(Schema.NullOr(...))`: absent and `null` are `None`; a value of another type fails the entry.
fn optional<T>(object: &Object, key: &str, read: impl Fn(&Value) -> Option<T>) -> Result<Option<T>, ()> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => read(value).map(Some).ok_or(()),
    }
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64()
}

fn string(value: &Value) -> Option<String> {
    value.as_str().map(String::from)
}

fn strings(value: &Value) -> Option<Vec<String>> {
    value.as_array()?.iter().map(|v| v.as_str().map(String::from)).collect()
}

fn non_empty(object: &Object, key: &str) -> Option<String> {
    object.get(key)?.as_str().filter(|s| !s.is_empty()).map(String::from)
}

/// Decodes a `/v1/model/info` entry; `None` when it doesn't match the schema (no `model_name`, a limit that isn't a
/// number, ...).
pub fn decode_deployment(raw: &Value) -> Option<Deployment> {
    let object = raw.as_object()?;
    let model_name = non_empty(object, "model_name")?;
    let top_model = optional(object, "model", string).ok()?;
    let top_base_model = optional(object, "base_model", string).ok()?;
    let (model, base_model) = match object.get("litellm_params") {
        None | Some(Value::Null) => (None, None),
        Some(Value::Object(params)) => (optional(params, "model", string).ok()?, optional(params, "base_model", string).ok()?),
        Some(_) => return None,
    };
    let info = match object.get("model_info") {
        None | Some(Value::Null) => DeploymentInfo::default(),
        Some(Value::Object(info)) => DeploymentInfo {
            base_model: optional(info, "base_model", string).ok()?,
            reasoning_effort_levels: optional(info, "reasoning_effort_levels", strings).ok()?,
            default_reasoning_effort: optional(info, "default_reasoning_effort", string).ok()?,
            mode: optional(info, "mode", string).ok()?,
            max_input_tokens: optional(info, "max_input_tokens", number).ok()?,
            max_output_tokens: optional(info, "max_output_tokens", number).ok()?,
            supports_function_calling: optional(info, "supports_function_calling", Value::as_bool).ok()?,
            supports_vision: optional(info, "supports_vision", Value::as_bool).ok()?,
            supports_pdf_input: optional(info, "supports_pdf_input", Value::as_bool).ok()?,
            supports_reasoning: optional(info, "supports_reasoning", Value::as_bool).ok()?,
            input_cost_per_token: optional(info, "input_cost_per_token", number).ok()?,
            output_cost_per_token: optional(info, "output_cost_per_token", number).ok()?,
            cache_read_input_token_cost: optional(info, "cache_read_input_token_cost", number).ok()?,
            cache_creation_input_token_cost: optional(info, "cache_creation_input_token_cost", number).ok()?,
        },
        Some(_) => return None,
    };
    Some(Deployment { model_name, model, base_model, top_model, top_base_model, info })
}

/// What a discovery found at a proxy: the cache key it was loaded under, the provider's base URL (`<root>/v1`) and the
/// chat models.
#[derive(Debug, Clone, PartialEq)]
pub struct Discovery {
    pub key: String,
    /// 2.7.0 (#75096): what names the list a gateway's own `discovery` was read from ([`Gateway::catalog_key`]), when
    /// it has one.
    pub catalog_key: Option<String>,
    pub base_url: String,
    pub models: Vec<Listed>,
}

/// `ctx.provider.transform` of the plugin: a discovery with models makes the provider (enabled: it works without a
/// stored key, as a proxy without a master key does) and its models. `configured` names the models config writes, and
/// the ones they point at. Each provider config declares with `canonical: "litellm"` is a named gateway of its own, with
/// its own discovery, sign-in and catalog (2.6.7 #71623, in every build since 2.7.0 #75096); `id` names it.
pub struct LiteLlmProviders {
    pub gateways: Vec<Gateway>,
}

/// One gateway's part of the transform (`gateway.catalog`).
#[derive(Debug, Clone, PartialEq)]
pub struct Gateway {
    /// The provider and integration ID: `litellm`, or a named gateway's.
    pub id: String,
    pub discovery: Option<std::sync::Arc<Discovery>>,
    pub configured: std::collections::HashSet<String>,
    /// The configured `discovery` source with its base URL and TLS settings, fingerprinted; `None` without one. A list
    /// another source gave is not shown.
    pub catalog_key: Option<String>,
}

/// The provider's name, and its integration's: `LiteLLM` for the built-in one, the ID for a named gateway.
pub fn name(id: &str) -> String {
    if id == PROVIDER_ID { NAME.into() } else { id.into() }
}

/// `isLiteLLMProvider`: LiteLLM itself or a named gateway configured with `litellm` as its canonical provider.
pub fn is_litellm_provider(id: &str, canonical: Option<&str>) -> bool {
    id == PROVIDER_ID || canonical == Some(PROVIDER_ID)
}

/// The provider transform of the gateway `id`.
pub fn apply_gateway(editor: &mut ProviderEditor, id: &str, discovery: &Discovery, configured: &std::collections::HashSet<String>) {
    if discovery.models.is_empty() {
        return;
    }
    editor.update(id, |provider| {
        provider.name = name(id);
        provider.integration_id = Some(id.into());
        provider.package = PACKAGE.into();
        provider.activation = Activation::Enabled;
        let mut settings = provider.settings.clone().unwrap_or_default();
        settings.insert("baseURL".into(), Value::String(discovery.base_url.clone()));
        settings.insert("provider".into(), Value::String(id.into()));
        provider.settings = Some(settings);
    });
    // A gateway with its own `discovery` source lists what that source reports, by the generic rules.
    if discovery.catalog_key.is_some() {
        return super::gateway::apply(editor, id, &discovery.models);
    }
    for item in &discovery.models {
        // 2.6.7 (#74424): an exposed model name is often an alias, so the underlying target decides the catalog entry
        // first.
        let known: Option<ModelInfo> = item
            .upstream
            .iter()
            .chain(item.targets.iter().flatten())
            .chain(std::iter::once(&item.id))
            .filter(|candidate| !candidate.is_empty())
            .find_map(|candidate| super::gateway::catalog_model(editor, candidate, id))
            .cloned();
        if known.as_ref().and_then(|k| k.kind.as_deref()).is_some_and(|kind| kind != "chat") && !configured.contains(&item.id) {
            continue;
        }
        editor.update_model(id, &item.id, |model| {
            model.model_id = item.id.clone();
            // 2.7.0 (#75669): several exposed names can reach the same model, so one that isn't the model's own ID
            // follows its name.
            model.name = match &known {
                Some(k) if item.id != k.id && item.id != format!("{}/{}", k.provider_id, k.id) => format!("{} ({})", k.name, item.id),
                Some(k) => k.name.clone(),
                None => item.id.clone(),
            };
            // LiteLLM's tools and media win, and what it doesn't report comes from models.dev. Without anyone's word on
            // the model, tools stay off so a text-only model never receives an image. A model written in config keeps
            // its own when LiteLLM can't report any, as it did before LiteLLM was built in.
            if !item.plain || !configured.contains(&item.id) {
                let reported: Vec<String> = item.modalities.iter().flatten().filter(|input| input.as_str() != "text").cloned().collect();
                let package = model.package.clone().unwrap_or_else(|| PACKAGE.into());
                let input: Vec<String> = if item.modalities.is_some() {
                    std::iter::once("text".to_string()).chain(reported.iter().cloned()).collect()
                } else if let Some(known) = &known {
                    known
                        .capabilities
                        .input
                        .iter()
                        .filter(|input| {
                            !package.ends_with("openai-compatible")
                                || *input == "text"
                                || *input == "image"
                                || (*input == "pdf" && reported.iter().any(|r| r == "pdf"))
                        })
                        .cloned()
                        .collect()
                } else {
                    vec!["text".into()]
                };
                model.capabilities = Capabilities {
                    tools: item.tools.or(known.as_ref().map(|k| k.capabilities.tools)).unwrap_or(false),
                    freeform: None,
                    input,
                    output: vec!["text".into()],
                    temperature: known.as_ref().and_then(|k| k.capabilities.temperature),
                };
            }
            if let Some(known) = &known {
                if known.family.is_some() {
                    model.family = known.family.clone();
                }
                model.limit = known.limit;
                model.time = known.time.clone();
                model.status = known.status;
            }
            if let Some(context) = item.context.filter(|c| *c != 0) {
                model.limit.context = context;
            }
            if let Some(output) = item.output.filter(|o| *o != 0) {
                model.limit.output = output;
            }
            // Only LiteLLM's own prices, never models.dev's.
            if let Some(cost) = &item.cost {
                model.cost = vec![cost.clone()];
            }
            // LiteLLM forwards Claude's `cache_control` breakpoints to Anthropic, Bedrock and Vertex.
            if item.upstream.as_deref().unwrap_or(&item.id).to_lowercase().contains("claude") {
                let mut compatibility = model.compatibility.clone().unwrap_or_default();
                if compatibility.cache_format.is_none() {
                    compatibility.cache_format = Some("anthropic".into());
                }
                model.compatibility = Some(compatibility);
            }
            // 2.6.7 (#69752): the efforts LiteLLM declares, else the ones models.dev knows; declared efforts imply
            // reasoning support.
            let effort: Option<Vec<String>> = item.efforts.clone().or_else(|| {
                known.as_ref().filter(|k| !k.variants.is_empty()).map(|k| k.variants.iter().map(|v| v.id.clone()).collect())
            });
            let reasoning = item.reasoning.unwrap_or(effort.is_some());
            model.variants = if reasoning {
                let mut resolved: ModelInfo = model.clone();
                resolved.package = Some(PACKAGE.into());
                let support = match effort {
                    Some(values) => Support::Effort { values: Some(values.into_iter().filter(|v| v != "default").collect()) },
                    None => Support::effort(),
                };
                variant::resolve(&resolved, &[support])
            } else {
                vec![]
            };
            // The default only sticks when it names a variant that is offered, the generic ladder included.
            if let Some(default) = item.default_effort.as_ref().filter(|d| reasoning && model.variants.iter().any(|v| &v.id == *d)) {
                let mut settings = model.settings.clone().unwrap_or_default();
                settings.insert("reasoningEffort".into(), Value::String(default.clone()));
                model.settings = Some(settings);
            }
        });
    }
}

impl CatalogPlugin for LiteLlmProviders {
    fn providers(&mut self, editor: &mut ProviderEditor) {
        for gateway in &self.gateways {
            // A named gateway is LiteLLM under its own ID: its config can't point it at another package.
            if gateway.id != PROVIDER_ID {
                editor.update(&gateway.id, |provider| {
                    provider.canonical = Some(PROVIDER_ID.into());
                    provider.integration_id = Some(gateway.id.clone());
                    provider.package = PACKAGE.into();
                });
            }
            if let Some(discovery) = gateway.discovery.as_ref().filter(|d| d.catalog_key == gateway.catalog_key) {
                apply_gateway(editor, &gateway.id, discovery, &gateway.configured);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resolves_the_proxy_root() {
        let root = |s: &str| resolve_root_str(Some(s));
        assert_eq!(root("http://127.0.0.1:4000").as_deref(), Some("http://127.0.0.1:4000"));
        assert_eq!(root(" http://127.0.0.1:4000/v1/ ").as_deref(), Some("http://127.0.0.1:4000"));
        assert_eq!(root("https://proxy.example/litellm/v1").as_deref(), Some("https://proxy.example/litellm"));
        assert_eq!(root("https://proxy.example:443/x//").as_deref(), Some("https://proxy.example/x"));
        assert_eq!(root("http://h/v1/v1").as_deref(), Some("http://h/v1"));
        assert_eq!(root("http://h/a?b=1#c").as_deref(), Some("http://h/a"));
        assert_eq!(root("ftp://h"), None);
        assert_eq!(root("not a url"), None);
        assert_eq!(resolve_root(Some(&json!(4000))), None);
        assert_eq!(resolve_root(None), None);
    }

    #[test]
    fn decodes_deployments_like_the_schema() {
        assert!(decode_deployment(&json!({"litellm_params": {"model": "openai/nameless"}})).is_none());
        assert!(decode_deployment(&json!({"model_name": "bad-limit", "model_info": {"max_input_tokens": "lots"}})).is_none());
        assert!(decode_deployment(&json!({"model_name": ""})).is_none());
        let bare = decode_deployment(&json!({"model_name": "m", "litellm_params": null, "model_info": {"mode": null, "extra": 1}})).unwrap();
        assert_eq!(bare, Deployment { model_name: "m".into(), ..Default::default() });
    }
}
