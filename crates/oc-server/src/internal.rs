//! Code Mode's `opencode://` requests (2.7.0 #76688, `routes.ts`): they go straight to this server's router, with its own
//! credential, which the script never sees, and reach only the routes the curated list has.

use std::sync::Arc;

use axum::Router;
use axum::extract::Request;
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::from_fn_with_state;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use serde_json::json;
use tower::ServiceExt;

use crate::app::App;
use crate::error::json_response;

/// The curated list, as the server asks it.
#[derive(Clone, Copy)]
pub struct Allowlist {
    /// Whether a route, given by its method and template (`/api/session/{sessionID}`), is on the list.
    pub allows: fn(&str, &str) -> bool,
    /// The refusal of a route that isn't.
    pub disallowed: fn(&str, &str) -> String,
}

/// `InternalRequest`: marks a request that came through [`InternalApi`]. A request over the network never has it.
#[derive(Clone, Copy)]
struct InternalRequest(Allowlist);

/// The server's router as a script's requests reach it, without the layers of an answer to a browser or a client
/// (compression, CORS, `ETag`s, the web UI).
#[derive(Clone)]
pub struct InternalApi {
    router: Router,
    credential: Option<HeaderValue>,
    allowlist: Allowlist,
}

impl InternalApi {
    pub(crate) fn new(app: Arc<App>, allowlist: Allowlist) -> InternalApi {
        let credential = app.auth.password.as_ref().and_then(|password| {
            let pair = format!("{}:{password}", crate::auth::USERNAME);
            let mut value = HeaderValue::from_str(&format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(pair))).ok()?;
            value.set_sensitive(true);
            Some(value)
        });
        let router = crate::router::api_router(app.clone())
            .layer(axum::middleware::from_fn(crate::error::catch_panic))
            .layer(from_fn_with_state(app, crate::app::gate));
        InternalApi { router, credential, allowlist }
    }

    pub async fn handle(&self, mut request: Request) -> Response {
        request.headers_mut().remove(header::AUTHORIZATION);
        if let Some(credential) = &self.credential {
            request.headers_mut().insert(header::AUTHORIZATION, credential.clone());
        }
        request.extensions_mut().insert(InternalRequest(self.allowlist));
        self.router.clone().oneshot(request).await.into_response()
    }
}

/// `internalAllowlist`: the gate for a script's request, checked against the route the router resolved, so that nothing
/// the router folds (an escape, a slash, HEAD to GET) passes it. Any other request is left alone.
pub(crate) fn refused(request: &Request, route: &str) -> Option<Response> {
    let InternalRequest(allowlist) = request.extensions().get::<InternalRequest>()?;
    let method = request.method().as_str();
    if (allowlist.allows)(method, route) && canonical_static_segments(request.uri().path(), route) {
        return None;
    }
    // As Effect's router names a parameter.
    let shown: Vec<String> = route
        .split('/')
        .map(|segment| match segment.strip_prefix('{').and_then(|name| name.strip_suffix('}')) {
            Some(name) if name.starts_with('*') => "*".to_string(),
            Some(name) => format!(":{name}"),
            None => segment.to_string(),
        })
        .collect();
    let message = (allowlist.disallowed)(method, &shown.join("/"));
    Some(json_response(StatusCode::FORBIDDEN, &json!({ "_tag": "ForbiddenError", "message": message })))
}

fn canonical_static_segments(path: &str, route: &str) -> bool {
    let (actual, expected): (Vec<&str>, Vec<&str>) = (path.split('/').collect(), route.split('/').collect());
    actual.len() == expected.len() && expected.iter().zip(&actual).all(|(expected, actual)| expected.starts_with('{') || expected == actual)
}

#[cfg(test)]
mod tests {
    use super::canonical_static_segments;

    #[test]
    fn static_segments_must_be_as_the_route_spells_them() {
        assert!(canonical_static_segments("/api/session/ses_1", "/api/session/{sessionID}"));
        assert!(!canonical_static_segments("/api/%73ession/ses_1", "/api/session/{sessionID}"));
        assert!(!canonical_static_segments("/api/SESSION", "/api/session"));
        assert!(!canonical_static_segments("/api/session/", "/api/session"));
    }
}
