//! keyless-auth.test.ts (2.6.7, #70736): "Amazon Bedrock leaves the caller's Authorization header and does not sign".
//! `apiKey: false` sends no credential, neither the environment's bearer token nor a SigV4 signature, on Converse and
//! on Mantle. Its own test binary, since it sets process environment variables.

use oc_ai::*;
use serde_json::json;

#[tokio::test]
async fn bedrock_leaves_the_callers_authorization_header_and_does_not_sign() {
    let scratch = std::env::temp_dir().join(format!("ocd-bedrock-keyless-{}", std::process::id()));
    // SAFETY: this binary has this one test, so nothing reads the environment concurrently.
    unsafe {
        for name in ["AWS_PROFILE", "AWS_DEFAULT_PROFILE", "AWS_SESSION_TOKEN", "AWS_REGION", "AWS_DEFAULT_REGION"] {
            std::env::remove_var(name);
        }
        // Nothing should be read, but no shared file could be anyway.
        std::env::set_var("AWS_CONFIG_FILE", scratch.join("config"));
        std::env::set_var("AWS_SHARED_CREDENTIALS_FILE", scratch.join("credentials"));
        std::env::set_var("AWS_BEARER_TOKEN_BEDROCK", "ambient");
        std::env::set_var("AWS_ACCESS_KEY_ID", "AKIAAMBIENTEXAMPLE");
        std::env::set_var("AWS_SECRET_ACCESS_KEY", "ambient-secret");
    }
    let settings = json!({
        "apiKey": false,
        "baseURL": "http://127.0.0.1:9",
        "region": "us-west-2",
        "headers": {"authorization": "Bearer identity-token"},
    });
    for package in ["amazon-bedrock", "amazon-bedrock/mantle/chat", "amazon-bedrock/mantle/responses", "amazon-bedrock/mantle/messages"] {
        let model = oc_ai::providers::language_model(&format!("@opencode/ai/providers/{package}"), "anthropic.claude-local", settings.as_object().unwrap())
            .unwrap();
        let compiled = Client::new().compile(&LLMRequest::new(model).prompt("hi")).await.unwrap();
        let headers = &compiled.prepared.headers;
        assert_eq!(headers.get("authorization").map(String::as_str), Some("Bearer identity-token"), "{package}");
        assert_eq!(headers.get("x-amz-date"), None, "{package}");
        assert_eq!(headers.get("x-amz-security-token"), None, "{package}");
        assert!(compiled.prepared.url.starts_with("http://127.0.0.1:9/"), "{package} {}", compiled.prepared.url);
    }
    // Without `apiKey: false` the environment's token is the credential.
    let settings = json!({"baseURL": "http://127.0.0.1:9", "region": "us-west-2"});
    let model = oc_ai::providers::language_model("@opencode/ai/providers/amazon-bedrock", "anthropic.claude-local", settings.as_object().unwrap()).unwrap();
    let compiled = Client::new().compile(&LLMRequest::new(model).prompt("hi")).await.unwrap();
    assert_eq!(compiled.prepared.headers.get("authorization").map(String::as_str), Some("Bearer ambient"));
}
