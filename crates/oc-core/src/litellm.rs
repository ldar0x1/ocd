//! The runtime half of the LiteLLM provider plugin (`opencode.provider.litellm`, 2.5.1 #68347; 2.6.4 drops the
//! `litellm` flag, so it is on in every build): its integration in `/connect` and the discovery of the models a proxy
//! allows. The provider transform is `oc_ai::catalog::litellm`, the browser sign-in
//! `oc_ai::credentials::flows::litellm`.
//!
//! `/connect` offers "Sign in with LiteLLM" (the proxy's browser sign-in), a LiteLLM API key, and LiteLLM's own env
//! variables (`LITELLM_API_KEY`, `LITELLM_PROXY_API_KEY`). Both forms ask for the proxy URL unless the provider's
//! configured `baseURL` or `LITELLM_BASE_URL`/`LITELLM_PROXY_URL` names it.
//!
//! Discovery ([`crate::provider_refresh`]) loads in the background when the location's catalog is first built, every
//! 10 minutes measured from when the previous load finished, on every `credential.switched` of the integration (the
//! cached list at once, then a forced load), when the provider's identity signs in or out, and when what it
//! authenticates with changes. It authenticates as chat requests do: a provider that names an identity sends what
//! `Identity.requestHeaders` gives chat (#71244); otherwise the integration's active connection, which renews a
//! sign-in about to expire, else a configured env variable or `apiKey`; with the provider's headers under the key's
//! `Authorization`. The proxy is the configured `baseURL`, else the connection's, else the env variable's. Since 2.6.4
//! the list is read by gateway discovery's `litellm` format (#71652). A renewal LiteLLM refused marks the connection
//! `needs_auth`; a key it refuses (401 or 403) does too, and its models go (#71237); an identity nobody signed in to
//! drops them until someone does (#69623); any other failure keeps the models it had. Lists are shared across
//! locations through the process-wide [`SharedCache`].
//!
//! Since 2.7.0 (#75096) every provider config declares with `canonical: "litellm"` is a named gateway with its own
//! sign-in, discovery and catalog, without a flag, and one with a `discovery` source of its own reads its models there
//! (with the provider's client certificate) by the generic gateway rules.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use oc_ai::catalog::gateway::{list_url, Format, Source};
use oc_ai::catalog::litellm::{self as catalog, Discovery, BASE_URL_ENV, KEY_ENV};
use oc_ai::catalog::types::{HeaderMap, ProviderInfo};
use oc_ai::credentials::flows::litellm::{accepts_token, other_proxy_message, renewal_refused, LiteLlmBrowser, KEY_LABEL, METHOD_ID};
use oc_ai::credentials::http::FlowContext;
use oc_ai::credentials::integration::{ConnectionInfo, ConnectionStatus};
use oc_ai::credentials::{CredentialValue, EnvSource, Integrations, Method};
use oc_config::schema::Entry;
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};

use crate::bus::Bus;
use crate::gateway::{configured_api_key, fingerprint, fold_provider, signed_out};
use crate::provider_refresh::{Load, Loaded, Location, Refresher};
use crate::shared_cache::SharedCache;

pub use oc_ai::catalog::litellm::{INTEGRATION_ID, PLUGIN_ID, PROVIDER_ID};

/// What the plugin reads from config (`readConfigured`) and the catalog's provider (`requestAuth`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Inputs {
    /// The configured provider's `settings.baseURL`, whatever it is (only an http(s) URL counts).
    pub configured_base_url: Option<Value>,
    /// The identity whose token discovery sends instead of a key.
    pub identity: Option<String>,
    /// The provider's headers, under the key's `Authorization`.
    pub headers: HeaderMap,
    /// A configured env variable's value, else the provider's or the configured `settings.apiKey`.
    pub api_key: Option<String>,
    /// The models config names, and the ones they point at.
    pub models: HashSet<String>,
    /// A named gateway's own model list (2.7.0, #75096).
    pub catalog: Option<CustomCatalog>,
}

/// The `discovery` source a named gateway's config gives: its models are read from there, with the provider's client
/// certificate, instead of from LiteLLM's model info. The built-in `litellm` ignores one.
#[derive(Debug, Clone, PartialEq)]
pub struct CustomCatalog {
    pub source: Source,
    pub tls: Option<oc_util::http::ClientTls>,
    /// `catalogKey`: the source, the configured base URL and the certificate, fingerprinted.
    pub key: String,
}

impl CustomCatalog {
    /// The source the gateway `id` is configured with.
    pub fn read(id: &str, folded: &crate::gateway::Folded) -> Option<CustomCatalog> {
        let source = folded.discovery.clone().filter(|_| id != PROVIDER_ID)?;
        let setting = |name: &str| folded.settings.as_ref().and_then(|s| s.get(name));
        let tls = oc_util::http::ClientTls::from_settings(setting("tls"));
        let key = json!([source.to_json(), setting("baseURL"), crate::gateway::tls_json(tls.as_ref())]).to_string();
        Some(CustomCatalog { source, tls, key: fingerprint(Some(&key)) })
    }
}

impl Inputs {
    /// Chat requests send the catalog provider's headers and fall back to its `settings.apiKey` without a connection;
    /// until the catalog has the provider they come from config directly. A provider names an identity through
    /// `experimental.identity`, or its configured `identity` (2.6.4: no `identities` flag any more).
    pub fn read(entries: &[Entry], provider: Option<&ProviderInfo>, env: &dyn Fn(&str) -> Option<String>) -> Inputs {
        Inputs::read_for(PROVIDER_ID, entries, provider, env)
    }

    /// [`Inputs::read`] for the gateway `id`.
    pub fn read_for(id: &str, entries: &[Entry], provider: Option<&ProviderInfo>, env: &dyn Fn(&str) -> Option<String>) -> Inputs {
        let folded = fold_provider(entries, id);
        Inputs {
            catalog: CustomCatalog::read(id, &folded),
            configured_base_url: folded.settings.as_ref().and_then(|s| s.get("baseURL")).cloned(),
            identity: provider.and_then(|p| p.experimental.as_ref()).and_then(|e| e.identity.clone()).or(folded.identity.clone()),
            headers: provider.and_then(|p| p.headers.clone()).or(folded.headers.clone()).unwrap_or_default(),
            api_key: folded
                .env
                .iter()
                .find_map(|name| env(name).filter(|v| !v.is_empty()))
                .or_else(|| configured_api_key(provider.and_then(|p| p.settings.as_ref())))
                .or_else(|| configured_api_key(folded.settings.as_ref())),
            models: folded.models.iter().flat_map(|(id, target)| [id.clone(), target.clone()]).collect(),
        }
    }

    /// What discovery authenticates with (`inputs`), to refresh when it changes.
    pub fn watched(&self, connection: Option<&ConnectionInfo>) -> String {
        [
            catalog::resolve_root(self.configured_base_url.as_ref()).unwrap_or_default(),
            self.catalog.as_ref().map(|c| c.key.clone()).unwrap_or_default(),
            self.identity.clone().unwrap_or_default(),
            connection.map(|c| c.key()).unwrap_or_default(),
            fingerprint(self.api_key.as_deref()),
            self.headers_key(),
        ]
        .join(":")
    }

    fn headers_key(&self) -> String {
        fingerprint(Some(&serde_json::to_string(&self.headers).unwrap_or_default()))
    }
}

// ------------------------------------------------------------------------------------------------ integration

/// The gateways the plugin runs (2.6.7 #71623, without a flag since 2.7.0 #75096): the built-in `litellm`, and every
/// provider config declares with `canonical: "litellm"`. A later document that gives one another canonical provider
/// takes it away again.
pub fn gateway_ids(entries: &[Entry]) -> Vec<String> {
    let mut ids = vec![PROVIDER_ID.to_string()];
    for entry in entries {
        let Entry::Document { info, .. } = entry else { continue };
        for (id, item) in info.providers.iter().flatten() {
            let Some(canonical) = item.canonical.as_deref() else { continue };
            if id == PROVIDER_ID {
                continue;
            }
            if canonical == PROVIDER_ID {
                if !ids.contains(id) {
                    ids.push(id.clone());
                }
            } else {
                ids.retain(|known| known != id);
            }
        }
    }
    ids
}

/// Each gateway's integration: its browser sign-in and key method, and for the built-in one LiteLLM's env variables.
/// Registered on every catalog build while the plugin runs, with what config and the environment say then;
/// `registered` records which gateways did, so a gateway config no longer declares (or the plugin turned off) takes
/// them away again and config's own key method comes back. `configured` gives a gateway's configured `baseURL`.
pub fn register_gateways(
    integrations: &Integrations,
    ctx: FlowContext,
    env: EnvSource,
    configured: &dyn Fn(&str) -> Option<Value>,
    ids: &[String],
    registered: &Mutex<HashSet<String>>,
) {
    let key = |form: Option<Vec<Value>>| Method::Key { label: Some(KEY_LABEL.into()), form };
    let mut registered = registered.lock();
    let gone: Vec<String> = registered.iter().filter(|id| !ids.contains(id)).cloned().collect();
    for id in gone {
        registered.remove(&id);
        integrations.remove_method(&id, &Method::Oauth { id: METHOD_ID.into(), label: String::new(), form: None });
        integrations.remove_method(&id, &key(None));
        integrations.remove_method(&id, &Method::Env { names: vec![] });
        // A named gateway's integration closes with it.
        if id != INTEGRATION_ID || integrations.methods(&id).is_empty() {
            integrations.remove(&id);
        }
    }
    for id in ids {
        // The plugin's methods come first, as when it starts before config's own plugin.
        if registered.insert(id.clone()) {
            integrations.remove_method(id, &key(None));
            integrations.remove_method(id, &Method::Env { names: vec![] });
        }
        let browser = LiteLlmBrowser::for_gateway(id, ctx.clone(), env.clone(), configured(id));
        let form = browser.form();
        integrations.update(id, |r| r.name = catalog::name(id));
        integrations.register_oauth(Arc::new(browser));
        // A URL from config or the environment is used instead, so the form would only collect an ignored value.
        integrations.register_method(id, key(form));
        if id == INTEGRATION_ID {
            integrations.register_method(id, Method::Env { names: KEY_ENV.iter().map(|n| n.to_string()).collect() });
        }
    }
}

// ------------------------------------------------------------------------------------------------ discovery

/// `LiteLLMPlugin.load`.
pub struct LiteLlmLoad {
    /// The gateway: `litellm`, or a named one's provider and integration ID.
    id: String,
    http: reqwest::Client,
    user_agent: String,
    cache: Arc<SharedCache>,
    env: RwLock<EnvSource>,
}

/// The plugin across locations.
pub type LiteLlm = Refresher<LiteLlmLoad>;

impl LiteLlmLoad {
    pub fn new(version: &str) -> Self {
        LiteLlmLoad::for_gateway(PROVIDER_ID, version)
    }

    /// The load of the gateway `id`.
    pub fn for_gateway(id: &str, version: &str) -> Self {
        LiteLlmLoad {
            id: id.to_string(),
            http: oc_util::http::client(),
            user_agent: crate::copilot::user_agent(version),
            cache: crate::shared_cache::GLOBAL.clone(),
            env: RwLock::new(oc_ai::credentials::process_env()),
        }
    }
}

/// The plugin, with a refresher for each gateway.
pub fn new(bus: Bus, version: &str) -> Arc<Gateways> {
    Arc::new(Gateways { bus, version: version.to_string(), gateways: Mutex::new(HashMap::new()), interval: RwLock::new(None) })
}

/// The plugin's gateways (2.6.7, #71623), each with its own discovery: the built-in `litellm` and the named ones.
pub struct Gateways {
    bus: Bus,
    version: String,
    gateways: Mutex<HashMap<String, Arc<LiteLlm>>>,
    interval: RwLock<Option<Duration>>,
}

impl Gateways {
    /// The gateway's refresher, made the first time.
    pub fn gateway(&self, id: &str) -> Arc<LiteLlm> {
        let mut gateways = self.gateways.lock();
        gateways
            .entry(id.to_string())
            .or_insert_with(|| {
                let refresher = Refresher::new(LiteLlmLoad::for_gateway(id, &self.version), self.bus.clone());
                if let Some(interval) = *self.interval.read() {
                    refresher.set_interval(interval);
                }
                refresher
            })
            .clone()
    }

    /// Test-only: every gateway's refresh interval (10 minutes).
    pub fn set_interval(&self, interval: Duration) {
        *self.interval.write() = Some(interval);
        for gateway in self.gateways.lock().values() {
            gateway.set_interval(interval);
        }
    }

    /// The plugin stops at a location: every gateway's discovery there ends.
    pub fn close(&self, key: &str) {
        for gateway in self.gateways.lock().values() {
            gateway.close(key);
        }
    }

    /// The location's gateways are now `ids`: the discovery of any other ends there.
    pub fn retain(&self, key: &str, ids: &[String]) {
        for (id, gateway) in self.gateways.lock().iter() {
            if !ids.contains(id) {
                gateway.close(key);
            }
        }
    }
}

/// The location's discovery, starting it the first time (`None` until a load found models).
pub async fn discovery(plugin: &LiteLlm, key: &str, integrations: &Arc<Integrations>, identities: &Arc<crate::identity::Identities>, inputs: Inputs) -> Option<Arc<Discovery>> {
    let connection = integrations.active(&plugin.plugin.id).await.ok().flatten();
    let watched = inputs.watched(connection.as_ref());
    plugin.discovery(key, integrations, identities, inputs, watched).await
}

#[async_trait::async_trait]
impl Load for LiteLlmLoad {
    type Inputs = Inputs;
    type Value = Discovery;

    fn integration_id(&self) -> &str {
        &self.id
    }

    fn identity(inputs: &Inputs) -> Option<String> {
        inputs.identity.clone()
    }

    async fn load(&self, location: &Location<Self>, current: Option<Arc<Discovery>>, interval: Duration, force: bool) -> Loaded<Discovery> {
        let integrations = &location.integrations;
        // The connection is the one requests use: a saved key or sign-in first, then the integration's env variables.
        // Resolving it renews a sign-in that is about to expire.
        let id = self.id.as_str();
        let connection = integrations.active(id).await.ok().flatten();
        let connection_key = connection.as_ref().map(ConnectionInfo::key);
        let request = location.inputs.read().clone();
        // A provider that names an identity sends that identity's token instead, as chat does.
        let named = request.identity.clone();
        let resolved: Result<Option<CredentialValue>, ResolveError> = match (&named, &connection) {
            (Some(named), _) => location.identities.token(named).await.map(|token| Some(CredentialValue::key(token))).map_err(ResolveError::Identity),
            (None, Some(connection)) => integrations.resolve(connection).await.map_err(|e| ResolveError::Other(e.to_string())),
            (None, None) => Ok(None),
        };
        // Cleared once the connection's models load again.
        if let (Some(connection), None, Err(ResolveError::Other(message))) = (&connection, &named, &resolved)
            && renewal_refused(message)
        {
            integrations.set_status(id, connection, Some(ConnectionStatus::needs_auth(message.clone(), None)));
        }
        // Without a sign-in for the identity, chat asks for one, so the discovered models go until it signs in again.
        if let Err(ResolveError::Identity(error)) = &resolved
            && signed_out(error)
        {
            return Loaded { connection: connection_key, value: None, poll: true };
        }
        // Its requests will fail too, so the list stays as it was rather than showing an empty provider. Chat also
        // fills `{identity:<id>}` in header values with that identity's token.
        let headers = location.identities.headers(Some(&request.headers)).await;
        let (credential, filled) = match (resolved, headers) {
            (Ok(credential), Ok(headers)) => (credential, headers.unwrap_or_default()),
            _ => return Loaded { connection: connection_key, value: current, poll: true },
        };
        // Config overlays the provider's settings after this plugin, so it also wins for discovery.
        // Only the built-in gateway reads LiteLLM's env variables for its URL (2.6.7).
        let env = self.env.read().clone();
        let from_env =
            BASE_URL_ENV.iter().find_map(|name| env(name).filter(|v| !v.is_empty())).map(Value::String).filter(|_| id == PROVIDER_ID);
        let metadata = credential.as_ref().and_then(CredentialValue::metadata).and_then(|m| m.get("baseURL")).cloned();
        let Some(root) = catalog::resolve_root(request.configured_base_url.clone().or(metadata).or(from_env).as_ref()) else {
            return Loaded { connection: connection_key, value: None, poll: false };
        };
        // 2.6.7 (#71623): a browser sign-in belongs to the proxy that issued it, so a changed URL asks to sign in again
        // rather than sending its token elsewhere.
        if !accepts_token(credential.as_ref(), Some(&root), id, Some(PROVIDER_ID)) {
            if let Some(connection) = &connection {
                integrations.set_status(id, connection, Some(ConnectionStatus::needs_auth(other_proxy_message(id), None)));
            }
            return Loaded { connection: connection_key, value: None, poll: false };
        }
        let (api_key, signed_in) = match &credential {
            Some(CredentialValue::Key { key, .. }) => (Some(key.clone()), false),
            Some(CredentialValue::Oauth { access, .. }) => (Some(access.clone()), true),
            _ => (request.api_key.clone(), false),
        };
        // A sign-in's or identity's token changes on every renewal, but the user it names stays the same.
        let secret = match &named {
            Some(named) => format!("identity:{named}"),
            None if signed_in => "sign-in".into(),
            None => fingerprint(api_key.as_deref()),
        };
        // 2.7.0 (#75096): a gateway's own list resolves its path against the configured URL, before LiteLLM's `/v1`
        // suffix is normalized.
        let configured_url = request.configured_base_url.as_ref().and_then(Value::as_str).filter(|_| request.catalog.is_some());
        let base = configured_url.map(|url| url.trim().to_string()).unwrap_or_else(|| format!("{root}/v1"));
        let Ok(base) = url::Url::parse(&base) else { return Loaded { connection: connection_key, value: None, poll: false } };
        let (format, url) = match &request.catalog {
            Some(catalog) => (catalog.source.format, list_url(&catalog.source, &base)),
            None => (Format::Litellm, Some(format!("{root}/v1/model/info"))),
        };
        // A path that would leave the proxy's host names no list.
        let Some(url) = url else { return Loaded { connection: connection_key, value: None, poll: false } };
        let catalog_key = request.catalog.as_ref().map(|c| c.key.clone());
        let mut key = format!("litellm:{id}:{}:{secret}:{}:{root}", connection_key.as_deref().unwrap_or("settings"), request.headers_key());
        if let Some(catalog_key) = &catalog_key {
            key = format!("{key}:{catalog_key}");
        }
        // Like a chat request: the provider's headers, then the key's Authorization over them.
        let sent: HeaderMap = match (&named, &credential, api_key.as_deref().filter(|k| !k.is_empty())) {
            (Some(named), Some(CredentialValue::Key { key: token, .. }), _) => {
                crate::identity::request_headers(named, token, Some(&request.headers), Some(&filled)).unwrap_or_default()
            }
            (_, _, Some(api_key)) => crate::identity::bearer(Some(&filled), api_key),
            _ => filled,
        };
        let previous = current.filter(|c| c.key == key);
        let http = match request.catalog.as_ref().and_then(|c| c.tls.as_ref()) {
            Some(tls) => match oc_util::http::certified_client(tls) {
                Ok(client) => client,
                Err(error) => {
                    tracing::warn!(provider = %id, %error, "gateway client certificate");
                    return Loaded { connection: connection_key, value: previous, poll: true };
                }
            },
            None => self.http.clone(),
        };
        let user_agent = self.user_agent.clone();
        let loaded = self
            .cache
            .get_keeping(
                &key,
                interval,
                force,
                move || {
                    let (http, user_agent, url, base, sent) = (http.clone(), user_agent.clone(), url.clone(), base.clone(), sent.clone());
                    async move { crate::gateway::fetch_models(&http, format, &url, &base, &sent, &user_agent).await }
                },
                |error: &crate::shared_cache::LoadError| error.rejected.is_none(),
            )
            .await;
        // A rejected key asks for a new one in /connect; an unreachable proxy leaves the connection as it was.
        let rejected = loaded.as_ref().err().and_then(|e| e.rejected.clone());
        if let Some(connection) = &connection
            && named.is_none()
            && (loaded.is_ok() || rejected.is_some())
        {
            let status = rejected.as_ref().map(|r| {
                let reason = r.reason.as_deref().map(|reason| format!(": {reason}")).unwrap_or_default();
                ConnectionStatus::needs_auth(format!("LiteLLM rejected the credential (HTTP {}){reason}", r.status), None)
            });
            integrations.set_status(id, connection, status);
        }
        match loaded {
            // A rejected key's models go until a new one works.
            Err(_) => Loaded { connection: connection_key, value: if rejected.is_some() { None } else { previous }, poll: true },
            Ok(models) => Loaded {
                connection: connection_key,
                value: Some(Arc::new(Discovery {
                    key,
                    catalog_key,
                    base_url: format!("{root}/v1"),
                    models: models.into_iter().filter(|item| item.chat != Some(false)).collect(),
                })),
                poll: true,
            },
        }
    }
}

enum ResolveError {
    Identity(crate::identity::IdentityError),
    Other(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_config::schema::Info;

    fn entries(config: Value) -> Vec<Entry> {
        vec![Entry::document(None, Info::from_value(&config).unwrap())]
    }

    #[test]
    fn reads_what_discovery_authenticates_with() {
        let config = entries(json!({"providers": {"litellm": {
            "settings": {"baseURL": "http://127.0.0.1:9", "apiKey": "sk-config"},
            "headers": {"X-Tenant": "engineering"},
            "env": ["MY_LITELLM_KEY"],
            "identity": "corp",
        }}}));
        let none = |_: &str| None::<String>;
        let inputs = Inputs::read(&config, None, &none);
        assert_eq!(inputs.configured_base_url, Some(json!("http://127.0.0.1:9")));
        assert_eq!(inputs.identity.as_deref(), Some("corp"));
        assert_eq!(inputs.headers.get("X-Tenant").map(String::as_str), Some("engineering"));
        assert_eq!(inputs.api_key.as_deref(), Some("sk-config"));
        let env = |name: &str| (name == "MY_LITELLM_KEY").then(|| "sk-env".to_string());
        assert_eq!(Inputs::read(&config, None, &env).api_key.as_deref(), Some("sk-env"));
        // The catalog's provider wins for headers, key and identity.
        let mut provider = ProviderInfo::empty(PROVIDER_ID);
        provider.headers = Some([("X-Other".to_string(), "1".to_string())].into_iter().collect());
        provider.settings = Some(json!({"apiKey": "sk-provider"}).as_object().cloned().unwrap());
        provider.experimental = Some(oc_ai::catalog::ProviderExperimental { identity: Some("other".into()) });
        let inputs = Inputs::read(&config, Some(&provider), &none);
        assert_eq!(inputs.headers.keys().collect::<Vec<_>>(), ["X-Other"]);
        assert_eq!(inputs.api_key.as_deref(), Some("sk-provider"));
        assert_eq!(inputs.identity.as_deref(), Some("other"));
    }
}
