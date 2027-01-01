//! Provider settings that stay with their own packages (2.6.7): a provider declared with `canonical` takes its
//! canonical provider's connection-setting exclusions (#74596, model-resolver.test.ts), and a provider on Amazon Bedrock
//! keeps its AWS settings off models on other packages (#74896, provider-amazon-bedrock.test.ts). The models are built
//! by the real native packages; nothing is sent.

use oc_ai::catalog::registry::effective_model;
use oc_ai::catalog::resolve::{from_catalog_model, resolve_media, resolve_model, MediaModel, MediaType, ResolveOptions};
use oc_ai::catalog::types::{Activation, ModelInfo, ProviderInfo, Variant};
use oc_ai::credentials::CredentialValue;
use oc_ai::json::Object;
use oc_ai::testing::compile_body;
use oc_ai::{Client, LLMRequest};
use serde_json::{json, Value};

fn obj(v: Value) -> Object {
    v.as_object().unwrap().clone()
}

// model-resolver.test.ts: "keeps Vertex's connection settings out of a canonical google-vertex provider's other
// packages"
#[tokio::test]
async fn keeps_vertex_connection_settings_out_of_a_canonical_google_vertex_providers_other_packages() {
    let mut model = ModelInfo::default_for("model-garden", "claude-sonnet-4-5");
    model.canonical = Some("google-vertex".into());
    model.package = Some("@opencode/ai/providers/anthropic".into());
    model.settings = Some(obj(json!({"baseURL": "https://proxy.example.com/v1", "project": "my-project", "location": "global"})));
    model.body = Some(Object::new());
    let credential = CredentialValue::Key { key: "secret".into(), metadata: None };
    let resolved = from_catalog_model(&model, Some(&credential), &ResolveOptions::default()).unwrap();
    let body = compile_body(&LLMRequest::new(resolved).prompt("Hello")).await.unwrap();
    assert!(body.get("location").is_none(), "{body}");
    assert!(body.get("project").is_none(), "{body}");
}

fn bedrock_alias() -> ProviderInfo {
    let mut provider = ProviderInfo::empty("proxy");
    provider.canonical = Some("amazon-bedrock".into());
    provider.package = "@opencode/ai/providers/openai-compatible".into();
    provider.activation = Activation::Enabled;
    provider.settings = Some(obj(json!({
        "region": "us-east-1",
        "profile": "work",
        "auth": "sigv4",
        "credentials": {"accessKeyId": "fixture", "secretAccessKey": "fixture"},
        "custom_option": "keep",
    })));
    provider
}

fn raw(id: &str, package: Option<&str>, settings: Value) -> ModelInfo {
    let mut model = ModelInfo::default_for("proxy", id);
    model.package = package.map(String::from);
    model.settings = Some(obj(settings));
    model
}

// provider-amazon-bedrock.test.ts: "keeps inherited AWS settings out of other packages on a Bedrock alias"
#[tokio::test]
async fn keeps_inherited_aws_settings_out_of_other_packages_on_a_bedrock_alias() {
    let provider = bedrock_alias();
    let options = ResolveOptions::default();
    let effective = |model: &ModelInfo| effective_model(model, Some(&provider));

    // A custom package owns its settings.
    let custom = effective(&raw("custom", Some("custom-provider"), json!({})));
    let settings = custom.settings.unwrap();
    assert_eq!((settings["region"].clone(), settings["profile"].clone()), (json!("us-east-1"), json!("work")));

    // The chat model on the compatible package: no AWS settings in the body, the region still in its URL.
    let chat = effective(&raw("chat", None, json!({"baseURL": "https://proxy.${AWS_REGION}.example.com/v1"})));
    let resolved = resolve_model(Some(&provider), &chat, None, None, &options).unwrap();
    let request = LLMRequest::new(resolved.language_model).prompt("Hello");
    let compiled = Client::new().compile(&request).await.unwrap();
    assert!(compiled.prepared.url.starts_with("https://proxy.us-east-1.example.com/v1/"), "{}", compiled.prepared.url);
    let body = compile_body(&request).await.unwrap();
    for key in ["region", "profile", "auth", "credentials"] {
        assert!(body.get(key).is_none(), "{key}: {body}");
    }
    assert_eq!(body["custom_option"], "keep");

    // A model's and a variant's own region still win.
    let mut overridden = raw("override", None, json!({"baseURL": "https://proxy.example.com/v1", "region": "model-region"}));
    overridden.variants = vec![Variant { id: "local".into(), settings: Some(obj(json!({"region": "variant-region"}))), headers: None, body: None }];
    let overridden = effective(&overridden);
    for (variant, region) in [(None, "model-region"), (Some("local"), "variant-region")] {
        let resolved = resolve_model(Some(&provider), &overridden, variant, None, &options).unwrap();
        let body = compile_body(&LLMRequest::new(resolved.language_model).prompt("Hello")).await.unwrap();
        assert_eq!(body["region"], region, "{variant:?}");
    }

    // A transcription model named by its protocol (the generation service gives it the compatible entrypoint).
    let mut audio = raw("audio", Some("@opencode/ai/providers/openai-compatible/transcriptions"), json!({"baseURL": "https://proxy.${AWS_REGION}.example.com/v1"}));
    audio.kind = Some("transcription".into());
    let audio = effective(&audio);
    let MediaModel::Transcription(audio) = resolve_media(Some(&provider), &audio, MediaType::Transcription, None, None, &options).unwrap() else {
        panic!("a transcription model")
    };
    assert_eq!(audio.route.base_url.as_deref(), Some("https://proxy.us-east-1.example.com/v1"));
    assert_eq!(audio.provider_options.map(Value::Object), Some(json!({"custom_option": "keep"})));
    let protocol = raw("audio", Some("@opencode/ai/protocols/openai-transcription"), json!({}));
    assert_eq!(effective(&protocol).settings.unwrap().get("region"), None);

    // Alibaba keeps the region, which picks its endpoint.
    let alibaba = effective(&raw("alibaba", Some("@opencode/ai/providers/alibaba/chat"), json!({})));
    let key = CredentialValue::Key { key: "alibaba-key".into(), metadata: None };
    let resolved = resolve_model(Some(&provider), &alibaba, None, Some(&key), &options).unwrap();
    let request = LLMRequest::new(resolved.language_model).prompt("Hello");
    let compiled = Client::new().compile(&request).await.unwrap();
    assert!(compiled.prepared.url.contains("dashscope-us.aliyuncs.com"), "{}", compiled.prepared.url);
    let body = compile_body(&request).await.unwrap();
    assert!(body.get("profile").is_none(), "{body}");
}

// 2.7.0's rules (`model/inherit.ts` `CONNECTION_SETTINGS`): whose packages take a provider's connection settings.
#[test]
fn connection_settings_stay_with_their_own_providers_packages() {
    use oc_ai::catalog::inherit::{foreign_connection_keys, inherited_settings};
    let none: Vec<&str> = vec![];
    let compatible = "@opencode/ai/providers/openai-compatible";
    let keys = |provider: &str, package: &str| foreign_connection_keys(provider, package);
    assert_eq!(keys("azure", compatible), ["resourceName", "apiVersion", "useDeploymentBasedUrls"]);
    // The AI SDK's own Azure package is Azure's, whichever way it is named.
    for package in ["@opencode/ai/providers/azure/chat", "aisdk:@ai-sdk/azure", "@ai-sdk/azure"] {
        assert_eq!(keys("azure", package), none, "{package}");
    }
    assert_eq!(keys("cloudflare-ai-gateway", compatible), ["accountId", "gatewayId"]);
    assert_eq!(keys("cloudflare-workers-ai", "@opencode/ai/providers/cloudflare-ai-gateway"), none);
    assert_eq!(keys("gitlab", compatible), ["instanceUrl"]);
    assert_eq!(keys("gitlab", "aisdk:gitlab-ai-provider"), none);
    assert_eq!(keys("google-vertex", "aisdk:@ai-sdk/anthropic"), ["location", "project"]);
    assert_eq!(keys("google-vertex", "@opencode/ai/providers/openai"), ["location"]);
    assert_eq!(keys("google-vertex", "@opencode/ai/providers/google-vertex/messages"), none);
    assert_eq!(keys("openai", compatible), ["organization", "project"]);
    assert_eq!(keys("openai", "@opencode/ai/providers/google-vertex"), ["organization"]);
    assert_eq!(keys("snowflake-cortex", compatible), ["account", "token"]);
    assert_eq!(keys("alibaba", compatible), ["workspaceID"]);
    assert_eq!(keys("sap-ai-core", "aisdk:@jerome-benoit/sap-ai-provider-v2"), none);
    // `region` is withheld only when it is inherited: a model that sets it keeps it.
    assert!(!keys("amazon-bedrock", compatible).contains(&"region"));
    // A custom package owns its settings, and other providers have no such rules.
    assert_eq!(keys("azure", "custom-provider"), none);
    assert_eq!(keys("acme", compatible), none);

    // A provider on another one's package is held to both providers' rules.
    let mut provider = ProviderInfo::empty("openai");
    provider.package = "@opencode/ai/providers/azure".into();
    provider.settings = Some(obj(json!({"resourceName": "r", "organization": "o", "project": "p", "store": true})));
    assert_eq!(inherited_settings(Some(&provider), Some(compatible)), Some(obj(json!({"store": true}))));
    assert_eq!(inherited_settings(Some(&provider), Some("@opencode/ai/providers/openai")), Some(obj(json!({"organization": "o", "project": "p", "store": true}))));
    assert_eq!(inherited_settings(Some(&provider), Some("custom-provider")), provider.settings);
}

// 2.7.0: every OpenAI-compatible entrypoint runs without a key; AI SDK packages keep reading their own environment.
#[test]
fn keyless_packages() {
    use oc_ai::catalog::resolve::uses_api_key_auth;
    for path in ["", "/responses", "/decisions", "/embeddings", "/images", "/speech", "/transcriptions", "-responses"] {
        assert!(uses_api_key_auth(Some(&format!("@opencode/ai/providers/openai-compatible{path}"))), "{path}");
    }
    for package in ["openai/images", "azure/chat", "anthropic", "google/interactions", "xai"] {
        assert!(uses_api_key_auth(Some(&format!("@opencode/ai/providers/{package}"))), "{package}");
    }
    for package in ["@opencode/ai/providers/google/images", "@opencode/ai/providers/amazon-bedrock", "aisdk:@ai-sdk/openai", "custom-provider"] {
        assert!(!uses_api_key_auth(Some(package)), "{package}");
    }
    assert!(!uses_api_key_auth(None));
}

// A provider that isn't on Bedrock passes every setting on, and a Bedrock provider's own models keep theirs.
#[test]
fn other_providers_and_bedrock_packages_keep_their_settings() {
    use oc_ai::catalog::inherit::{inherited_settings, package_provider};
    let mut plain = ProviderInfo::empty("acme");
    plain.package = "@opencode/ai/providers/openai-compatible".into();
    plain.settings = Some(obj(json!({"region": "eu", "profile": "p"})));
    assert_eq!(inherited_settings(Some(&plain), Some("@opencode/ai/providers/anthropic")), plain.settings);

    let mut bedrock = ProviderInfo::empty("amazon-bedrock");
    bedrock.package = "@opencode/ai/providers/amazon-bedrock".into();
    bedrock.settings = Some(obj(json!({"region": "eu-west-1", "profile": "p", "endpoint": "https://e"})));
    assert_eq!(inherited_settings(Some(&bedrock), None), bedrock.settings);
    assert_eq!(inherited_settings(Some(&bedrock), Some("@opencode/ai/providers/amazon-bedrock/mantle/chat")), bedrock.settings);
    assert_eq!(inherited_settings(Some(&bedrock), Some("@opencode/ai/providers/anthropic")), Some(Object::new()));
    assert_eq!(inherited_settings(Some(&bedrock), Some("aisdk:@opencode/ai/providers/alibaba")), Some(obj(json!({"region": "eu-west-1"}))));

    // Detected by package too, whatever the provider's ID.
    let mut by_package = bedrock.clone();
    by_package.id = "corp-bedrock".into();
    assert_eq!(inherited_settings(Some(&by_package), Some("@opencode/ai/providers/openai")), Some(Object::new()));

    assert_eq!(package_provider("@opencode/ai/providers/moonshot/chat"), Some("moonshotai"));
    assert_eq!(package_provider("@opencode/ai/providers/google-vertex-messages"), Some("google-vertex"));
    assert_eq!(package_provider("@opencode/ai/providers/openai-compatible-responses"), Some("openai-compatible"));
    assert_eq!(package_provider("@opencode/ai/providers/azure/decisions"), Some("azure"));
    assert_eq!(package_provider("custom-provider"), None);
}
