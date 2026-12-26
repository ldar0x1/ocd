//! A named LiteLLM gateway and LiteLLM's env variables (2.6.7, `litellm_gateways`, #71623; `provider-litellm.test.ts`
//! "only uses the default LiteLLM environment for the built-in gateway"): `LITELLM_BASE_URL` and
//! `LITELLM_PROXY_API_KEY` belong to the built-in `litellm` provider, so a named gateway neither offers them in
//! /connect nor sends the key to its own proxy. Its own binary, since the variables are the process's; the proxies are
//! stand-ins on 127.0.0.1 whose model routes answer 401 without the key.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use oc_config::schema::{Entry, Info};
use oc_core::models::Models;
use oc_core::plugins::Plugins;
use parking_lot::Mutex;
use serde_json::{Value, json};

const KEY: &str = "/loc";

#[derive(Default)]
struct Proxy {
    requests: Mutex<Vec<(String, Option<String>)>>,
}

async fn answer(State(proxy): State<Arc<Proxy>>, uri: OriginalUri, headers: HeaderMap) -> Response {
    let path = uri.0.path().to_string();
    let authorization = headers.get("authorization").and_then(|v| v.to_str().ok()).map(str::to_string);
    proxy.requests.lock().push((path.clone(), authorization.clone()));
    if authorization.as_deref() != Some("Bearer sk-key") {
        return (StatusCode::UNAUTHORIZED, Json(json!({"error": {"message": "No api key passed in."}}))).into_response();
    }
    let captured: Value = serde_json::from_str(include_str!("fixtures/litellm.json")).unwrap();
    match path.as_str() {
        "/v1/model/info" => Json(captured["model_info"].clone()).into_response(),
        "/v1/models" => Json(captured["models"].clone()).into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn proxy() -> (Arc<Proxy>, String) {
    let proxy = Arc::new(Proxy::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().fallback(answer).with_state(proxy.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (proxy, origin)
}

fn config(gateways: bool, origin: &str) -> Vec<Entry> {
    let info = json!({
        "providers": {"staging": {"canonical": "litellm", "settings": {"baseURL": origin}}},
        "experimental": {"litellm_gateways": gateways},
    });
    vec![Entry::document(None, Info::from_value(&info).unwrap())]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_uses_the_default_litellm_environment_for_the_built_in_gateway() {
    let (primary, primary_origin) = proxy().await;
    let (other, other_origin) = proxy().await;
    let home = tempfile::tempdir().unwrap();
    // SAFETY: this binary's only test sets them before anything reads the environment.
    unsafe {
        std::env::set_var("OPENCODE_DISABLE_MODELS_FETCH", "1");
        std::env::set_var("OPENCODE_TEST_HOME", home.path());
        std::env::remove_var("LITELLM_API_KEY");
        std::env::remove_var("LITELLM_PROXY_URL");
        std::env::remove_var("OPENCODE_FLAGS");
        std::env::set_var("LITELLM_BASE_URL", &primary_origin);
        std::env::set_var("LITELLM_PROXY_API_KEY", "sk-key");
    }
    let root = home.path();
    let global = Arc::new(oc_util::Global {
        home: root.to_path_buf(),
        data: root.join("data"),
        cache: root.join("cache"),
        config: root.join("config"),
        state: root.join("state"),
        tmp: root.join("tmp"),
        bin: root.join("cache/bin"),
        log: root.join("data/log"),
        repos: root.join("data/repos"),
    });
    let db = oc_storage::Database::memory().unwrap();
    let bus = oc_core::bus::Bus::new(db.clone());
    let models = Arc::new(Models::new(db.clone(), bus.clone(), "latest", "1.2.3"));
    let plugins = Plugins::new(global, db, bus, "1.2.3");
    models.set_plugins(plugins.clone());
    let integrations = models.integrations_for(Some(KEY));
    let types = async |id: &str| -> Vec<Value> {
        integrations.get(id).await.unwrap().unwrap().methods.iter().map(|m| m.to_json()["type"].clone()).collect()
    };

    // Off, the provider is config's: its own key method.
    models.catalog_at(&config(false, &other_origin), Some(KEY)).await.unwrap();
    assert_eq!(types("staging").await, [json!("key")]);

    let config = config(true, &other_origin);
    models.catalog_at(&config, Some(KEY)).await.unwrap();
    assert_eq!(types("staging").await, [json!("oauth"), json!("key")]);
    assert!(types("litellm").await.contains(&json!("env")));
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let catalog = models.catalog_at(&config, Some(KEY)).await.unwrap();
        if catalog.model("litellm", "claude-sonnet").is_some() && !other.requests.lock().is_empty() {
            break;
        }
        assert!(Instant::now() < deadline, "the gateways never loaded");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // The env key never reaches the named gateway's proxy, and the env URL is the built-in gateway's alone.
    assert!(other.requests.lock().iter().all(|(_, authorization)| authorization.is_none()), "{:?}", other.requests.lock());
    assert!(primary.requests.lock().iter().any(|(_, authorization)| authorization.as_deref() == Some("Bearer sk-key")));
    plugins.close(KEY).await;
}
