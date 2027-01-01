//! While a catalog build registers the integrations again, readers see them as the last build left them: upstream's
//! State applies a rebuild in one step.

use oc_ai::credentials::integration::{Integrations, Method};
use oc_ai::credentials::map_env;
use oc_ai::credentials::store::MemoryCredentialStore;
use serde_json::json;

fn key(label: &str) -> Method {
    Method::Key { label: Some(label.into()), form: None }
}

/// What `list` and `get` show of each integration: the ID, the name and the methods' labels. Both must agree.
async fn shown(integrations: &Integrations) -> Vec<(String, String, Vec<String>)> {
    let mut out = vec![];
    for info in integrations.list().await.unwrap() {
        let one = integrations.get(&info.id).await.unwrap().expect("a listed integration can be read");
        assert_eq!((&one.name, &one.methods), (&info.name, &info.methods));
        let labels = info.methods.iter().map(|m| m.to_json()["label"].as_str().unwrap_or_default().to_string()).collect();
        out.push((info.id, info.name, labels));
    }
    out
}

fn row(id: &str, name: &str, label: &str) -> (String, String, Vec<String>) {
    (id.into(), name.into(), vec![label.into()])
}

#[tokio::test]
async fn readers_see_a_rebuild_once_it_is_done() {
    let env = map_env(std::iter::empty::<(String, String)>());
    let integrations = Integrations::with(MemoryCredentialStore::shared(), env, std::sync::Arc::new(|| 1_000));
    for (id, name) in [("google", "Gemini API key"), ("plugin", "From a plugin")] {
        integrations.update(id, |r| r.name = name.into());
        integrations.register_method(id, key(name));
    }
    let before = vec![row("plugin", "From a plugin", "From a plugin"), row("google", "Gemini API key", "Gemini API key")];
    assert_eq!(shown(&integrations).await, before);

    let rebuild = integrations.rebuild();
    integrations.update("google", |r| r.name = "Google".into());
    integrations.register_method("google", key("API key"));
    integrations.remove("plugin");
    assert_eq!(shown(&integrations).await, before);
    // The rebuild itself works on what it registered.
    assert_eq!(integrations.refs().into_iter().map(|r| r.name).collect::<Vec<_>>(), ["Google"]);

    // An MCP server's integration comes and goes on its own.
    integrations.update("mcp_1", |r| {
        r.name = "Zed".into();
        r.metadata = json!({"source": "mcp"}).as_object().cloned();
    });
    integrations.register_method("mcp_1", key("Zed"));
    assert_eq!(shown(&integrations).await, [before.clone(), vec![row("mcp_1", "Zed", "Zed")]].concat());

    // A second rebuild meanwhile keeps showing the same, until both are done.
    let second = integrations.rebuild();
    drop(rebuild);
    integrations.remove("mcp_1");
    assert_eq!(shown(&integrations).await, before);
    integrations.update("google", |r| r.name = "My Google".into());
    drop(second);
    assert_eq!(shown(&integrations).await, [row("google", "My Google", "API key")]);

    // An MCP integration there before a rebuild isn't held back either.
    integrations.update("mcp_2", |r| {
        r.name = "Zulu".into();
        r.metadata = json!({"source": "mcp"}).as_object().cloned();
    });
    let _rebuild = integrations.rebuild();
    integrations.remove("mcp_2");
    assert!(integrations.get("mcp_2").await.unwrap().is_none());
}
