//! A catalog build registers every integration again: first as models.dev lists it, then as the provider plugins
//! change it. Upstream's State applies a rebuild in one step, so a list read meanwhile never shows an integration
//! between the two.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use oc_config::schema::{Entry, Info};
use serde_json::json;

fn entries(name: &str) -> Vec<Entry> {
    let info = Info::from_value(&json!({"providers": {"mock": {
        "name": name,
        "package": "@opencode/ai/providers/openai-compatible",
        "settings": {"baseURL": "http://127.0.0.1:9/v1", "apiKey": "test"},
        "models": {"m1": {"name": "Mock One"}}
    }}}))
    .expect("config document");
    vec![Entry::document(None, info)]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rebuild_never_shows_an_integration_half_registered() {
    let home = tempfile::tempdir().unwrap();
    // SAFETY: this test binary runs only this test.
    unsafe {
        std::env::set_var("OPENCODE_DISABLE_MODELS_FETCH", "1");
        std::env::set_var("OPENCODE_TEST_HOME", home.path());
    }
    let db = oc_storage::Database::memory().unwrap();
    let bus = oc_core::bus::Bus::new(db.clone());
    let models = Arc::new(oc_core::models::Models::new(db, bus, "latest", "1.2.3"));
    let key = Some("/loc");
    models.catalog_at(&entries("first"), key).await.unwrap();

    let integrations = models.integrations_for(key);
    let done = Arc::new(AtomicBool::new(false));
    let readers: Vec<_> = (0..3)
        .map(|_| {
            let (integrations, done) = (integrations.clone(), done.clone());
            tokio::spawn(async move {
                let (mut reads, mut wrong) = (0, 0);
                while !done.load(Ordering::Relaxed) {
                    let list = integrations.list().await.unwrap();
                    let listed = list.iter().find(|i| i.id == "google").map(|i| i.name.clone());
                    let one = integrations.get("google").await.unwrap().map(|i| i.name);
                    reads += 2;
                    wrong += [listed, one].iter().filter(|name| name.as_deref() != Some("Gemini API key")).count();
                    tokio::task::yield_now().await;
                }
                (reads, wrong)
            })
        })
        .collect();
    for build in 0..8 {
        models.catalog_at(&entries(&format!("build {build}")), key).await.unwrap();
    }
    assert_eq!(models.catalog_builds(key), 9);
    done.store(true, Ordering::Relaxed);
    for reader in readers {
        let (reads, wrong) = reader.await.unwrap();
        assert!(reads > 0);
        assert_eq!(wrong, 0, "{wrong} of {reads} reads during a rebuild had another name");
    }
    // Reading a built location's integrations early registers nothing again, so config's name stays.
    let named = Info::from_value(&json!({"providers": {"google": {"name": "My Google"}}})).unwrap();
    models.catalog_at(&[Entry::document(None, named)], key).await.unwrap();
    let google = models.prepared_integrations("/loc").await.get("google").await.unwrap().unwrap();
    assert_eq!(google.name, "My Google");
}
