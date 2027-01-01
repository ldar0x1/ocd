//! `opencode:///api/...` URLs in `fetch` (core's `codemode/api.ts` and the `opencode://` half of `codemode/fetch.ts`,
//! opencode 2.7.0 #76688, #76081): the curated routes a script may call, the canonical spelling a URL is checked and
//! sent in, and the checks a call goes through before the host is asked and the server's own router gets it.

use std::sync::{Arc, LazyLock};

use futures::future::BoxFuture;

use crate::host::{HostSignal, HostValue, HttpClient, HttpRequest};

/// The origin a request is sent under (`CodeModeApi.origin`); nothing listens there.
pub const ORIGIN: &str = "http://opencode.local";

/// `CodeModeApi.unavailable`: an `opencode://` request where no OpenCode API is provided (an automation's script, a
/// session that isn't on this server).
pub const UNAVAILABLE: &str = "opencode:// URLs are unavailable in this environment.";

/// The OpenCode API endpoints `opencode://` reaches, as `METHOD /path` (`CodeModeApi.allowed`, in its order). A
/// trailing `*` matches the path itself or any child segment, `/*` only child segments, `{name}` one segment that
/// isn't empty. Anything not listed, including a new route, stays out until it is added here.
/// `skill://opencode/api.md` documents the same list.
pub const ALLOWED: &[&str] = &[
    // Sessions: hand work to other sessions, follow it and answer what they ask.
    "GET /api/session",
    "POST /api/session",
    "GET /api/session/active",
    "GET /api/session/{sessionID}",
    "PATCH /api/session/{sessionID}",
    "DELETE /api/session/{sessionID}",
    "POST /api/session/{sessionID}/fork",
    "POST /api/session/{sessionID}/agent",
    "POST /api/session/{sessionID}/model",
    "POST /api/session/{sessionID}/prompt",
    "POST /api/session/{sessionID}/command",
    "POST /api/session/{sessionID}/synthetic",
    "POST /api/session/{sessionID}/compact",
    "POST /api/session/{sessionID}/interrupt",
    "POST /api/session/{sessionID}/generate",
    "POST /api/experimental/session/{sessionID}/wait",
    "GET /api/session/{sessionID}/context",
    "GET /api/session/{sessionID}/diff",
    "* /api/session/{sessionID}/inbox*",
    "GET /api/session/{sessionID}/message*",
    "GET /api/session/{sessionID}/form*",
    "POST /api/session/{sessionID}/form/{formID}/reply",
    "GET /api/session/{sessionID}/permission*",
    "GET /api/form",
    "GET /api/permission/request",
    // Scheduling and background jobs.
    "* /api/experimental/automation*",
    "GET /api/experimental/job",
    "POST /api/experimental/job/{id}/cancel",
    // Where the session is: location, projects, worktrees and version control.
    "* /api/location*",
    "* /api/project*",
    "* /api/worktree*",
    "* /api/vcs*",
    // What's available.
    "GET /api/info",
    "GET /api/agent*",
    "GET /api/command",
    "GET /api/skill",
    "GET /api/model*",
    "GET /api/provider*",
    "GET /api/reference",
    "GET /api/experimental/usage/limits",
    "GET /api/mcp",
    "GET /api/mcp/resource",
    "POST /api/experimental/mcp/{server}/connect",
    "POST /api/experimental/mcp/{server}/disconnect",
    "GET /api/plugin",
    "POST /api/plugin/check",
    // Generation (without the deprecated `POST /api/experimental/generate`), and the stored blobs it returns.
    "* /api/experimental/generate/*",
    "* /api/experimental/blob*",
];

/// HEAD and OPTIONS are left out: no route declares them, and a router that answers HEAD with GET would bypass a deny
/// of `GET ...`.
const ALLOWED_METHODS: [&str; 5] = ["GET", "POST", "PUT", "PATCH", "DELETE"];

/// The methods `fetch` takes for an `opencode:` URL at all.
const METHODS: [&str; 7] = ["DELETE", "GET", "HEAD", "OPTIONS", "PATCH", "POST", "PUT"];

/// The headers a script can't set: the server's own credential goes on after the checks.
const STRIPPED_HEADERS: [&str; 4] = ["authorization", "cookie", "host", "origin"];

const DIRECTORY_HEADER: &str = "x-opencode-directory";

struct Entry {
    method: &'static str,
    raw: &'static str,
    segments: Vec<&'static str>,
    prefix: bool,
    child_only: bool,
}

static PARSED: LazyLock<Vec<Entry>> = LazyLock::new(|| {
    ALLOWED
        .iter()
        .map(|pattern| {
            let (method, raw) = pattern.split_once(' ').expect("METHOD /path");
            let child_only = raw.ends_with("/*");
            let prefix = raw.ends_with('*');
            let base = if child_only { &raw[..raw.len() - 2] } else { raw.strip_suffix('*').unwrap_or(raw) };
            Entry { method, raw, segments: base.split('/').collect(), prefix, child_only }
        })
        .collect()
});

fn find(method: &str, target: &str, template: bool) -> Option<&'static Entry> {
    if !ALLOWED_METHODS.contains(&method) {
        return None;
    }
    let actual: Vec<&str> = target.split('/').collect();
    PARSED.iter().find(|entry| {
        if entry.method != "*" && entry.method != method {
            return false;
        }
        let min = entry.segments.len() + usize::from(entry.child_only);
        if if entry.prefix { actual.len() < min } else { actual.len() != entry.segments.len() } {
            return false;
        }
        entry.segments.iter().zip(&actual).all(|(expected, segment)| {
            if !expected.starts_with('{') || template { segment == expected } else { !segment.is_empty() }
        })
    })
}

/// The `opencode_api` pattern "Allow always" saves for a request: the list's entry for it, its parameters as `*` and
/// the request's own method (`POST /api/session/*/prompt`, `GET /api/session/*/message*`). `None` for a request the
/// list doesn't have.
pub fn matched_pattern(method: &str, pathname: &str) -> Option<String> {
    let entry = find(method, pathname, false)?;
    let mut path = String::new();
    let mut rest = entry.raw;
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}') else { break };
        path.push_str(&rest[..open]);
        path.push('*');
        rest = &rest[open + close + 1..];
    }
    Some(format!("{method} {path}{rest}"))
}

/// Whether the list has a request for this path (without its query).
pub fn allows(method: &str, pathname: &str) -> bool {
    matched_pattern(method, pathname).is_some()
}

/// Whether the list has a route, given as its template (`/api/session/{sessionID}`).
pub fn allows_route(method: &str, route: &str) -> bool {
    find(method, route, true).is_some()
}

/// Why a request the list doesn't have is refused, to a script and by the server.
pub fn disallowed(method: &str, route: &str) -> String {
    format!(
        "opencode:// does not expose {method} {route}. It only exposes a curated subset of the OpenCode API (see \
         skill://opencode/api.md); use a built-in tool instead."
    )
}

/// The RFC 3986 sub-delimiters (but `;`) and `:`, `@`, `[`, `]` and `|`, which a URL may hold as they are: an escaped
/// one is decoded, so each path has one spelling, whether or not a caller used `encodeURIComponent`.
const SAFE_ESCAPES: [u8; 15] = [0x21, 0x24, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x2B, 0x2C, 0x3A, 0x3D, 0x40, 0x5B, 0x5D, 0x7C];

/// The byte a `%XX` at `at` stands for.
fn escape_at(path: &[u8], at: usize) -> Option<u8> {
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    (path.get(at) == Some(&b'%')).then_some(())?;
    Some(hex(*path.get(at + 1)?)? << 4 | hex(*path.get(at + 2)?)?)
}

/// `CodeModeApi.path(raw)`: the API path and query an `opencode:///api/...` URL names, in their one canonical
/// spelling. Refused (`None`): a host, anything outside `/api/`, and any spelling a router would fold another way than
/// a permission rule reads it: `\` and `;` in the path, an empty segment or one at the end, an escaped unreserved
/// character, an escape that doesn't decode.
pub fn path(raw: &str) -> Option<String> {
    let rest = raw.strip_prefix("opencode://")?;
    let written = rest.split(['?', '#']).next().unwrap_or_default();
    if !rest.starts_with('/') || written.contains(['\\', ';']) {
        return None;
    }
    // Parsed under `http:`, so `..` and the like are resolved as in the request the server gets.
    let parsed = url::Url::parse(&format!("{ORIGIN}{rest}")).ok()?;
    let pathname = parsed.path();
    if parsed.origin().ascii_serialization() != ORIGIN
        || !pathname.starts_with("/api/")
        || pathname.contains("//")
        || pathname.ends_with('/')
    {
        return None;
    }
    let bytes = pathname.as_bytes();
    let mut canonical = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] != b'%' {
            canonical.push(bytes[at]);
            at += 1;
            continue;
        }
        let byte = escape_at(bytes, at)?;
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            return None;
        }
        if SAFE_ESCAPES.contains(&byte) {
            canonical.push(byte);
        } else {
            canonical.extend(format!("%{byte:02X}").bytes());
        }
        at += 3;
    }
    percent_encoding::percent_decode(bytes).decode_utf8().ok()?;
    let canonical = String::from_utf8(canonical).ok()?;
    Some(match parsed.query() {
        Some(query) if !query.is_empty() => format!("{canonical}?{query}"),
        _ => canonical,
    })
}

/// A call that passed `fetch`'s own checks, as the host authorizes it.
#[derive(Clone, Debug, PartialEq)]
pub struct ApiCall {
    pub method: String,
    /// The canonical path, without the query: what rules match, after the method.
    pub pathname: String,
    /// `opencode://` and the canonical path and query.
    pub url: String,
    /// What "Allow always" saves.
    pub pattern: String,
    /// The directory the server will answer for, where the request names one in its query or header.
    pub directory: Option<String>,
    /// Every directory the request names, in its query, its header or its body: each is checked, so a second one can't
    /// pass unseen.
    pub directories: Vec<String>,
    /// The beginning of the body, for the permission prompt.
    pub body: Option<String>,
}

/// Checks a call before it is sent: the directories it names, then its permission. An `Err` is the rejection the
/// program sees.
pub type Authorize = Arc<dyn Fn(ApiCall) -> BoxFuture<'static, Result<(), HostValue>> + Send + Sync>;

/// A process's OpenCode API as a script's `opencode://` requests reach it.
#[derive(Clone)]
pub struct Api {
    /// Hands a request to the server's own router, with the server's credential. Its errors reach the program as an
    /// `Error` with that message.
    pub client: Arc<dyn HttpClient>,
    pub authorize: Authorize,
    /// The session's directory, which a request that names none is answered for.
    pub directory: Option<String>,
}

/// `string.slice(0, 500)`, with an ellipsis where it cut something.
fn preview(text: &str) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    Some(if units.len() > 500 { format!("{}…", String::from_utf16_lossy(&units[..500])) } else { text.to_string() })
}

fn body_preview(body: Option<&HostValue>) -> Option<String> {
    match body? {
        HostValue::String(text) => preview(text),
        HostValue::SearchParams(pairs) => preview(&crate::web::search_params(pairs)),
        HostValue::Bytes(bytes) | HostValue::Buffer(bytes) | HostValue::ArrayBuffer(bytes) => {
            (!bytes.is_empty()).then(|| format!("<{} bytes>", bytes.len()))
        }
        _ => None,
    }
}

/// `readJsonRecord`: the JSON object a body holds, after one leading byte order mark.
fn json_record(body: Option<&HostValue>) -> Option<serde_json::Map<String, serde_json::Value>> {
    let text = match body? {
        HostValue::String(text) => text.strip_prefix('\u{FEFF}').unwrap_or(text).to_string(),
        HostValue::Bytes(bytes) | HostValue::Buffer(bytes) | HostValue::ArrayBuffer(bytes) => {
            String::from_utf8_lossy(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes)).into_owned()
        }
        _ => return None,
    };
    match serde_json::from_str(&text) {
        Ok(serde_json::Value::Object(record)) => Some(record),
        _ => None,
    }
}

/// `decodeURIComponent(value)`, or the value as it is where that fails.
fn decoded(value: &str) -> String {
    let bytes = value.as_bytes();
    let valid = (0..bytes.len()).all(|at| bytes[at] != b'%' || escape_at(bytes, at).is_some());
    if !valid {
        return value.to_string();
    }
    percent_encoding::percent_decode(bytes).decode_utf8().map_or_else(|_| value.to_string(), |text| text.into_owned())
}

/// `encodeURIComponent(value)`.
fn encoded(value: &str) -> String {
    const KEPT: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'!')
        .remove(b'~')
        .remove(b'*')
        .remove(b'\'')
        .remove(b'(')
        .remove(b')');
    percent_encoding::utf8_percent_encode(value, KEPT).to_string()
}

/// Why a signal's call is given up: its reason where that is an error, else an `AbortError`.
fn aborted(reason: HostValue) -> HostValue {
    match reason {
        HostValue::Error { .. } | HostValue::DomException { .. } => reason,
        _ => HostValue::dom_exception("AbortError", "The operation was aborted."),
    }
}

fn type_error(message: impl Into<String>) -> HostValue {
    HostValue::error("TypeError", message.into())
}

/// A call ready to be authorized and sent.
struct Prepared {
    call: ApiCall,
    request: HttpRequest,
}

/// The single segment after `prefix` in `pathname`, as `/^<prefix>[^/]+$/`.
fn names_one(pathname: &str, prefix: &str) -> bool {
    pathname.strip_prefix(prefix).is_some_and(|id| !id.is_empty() && !id.contains('/'))
}

/// `fetchOpencode` up to the host's checks. `url` is the call's URL without its fragment.
fn prepare(url: &str, args: &[HostValue], signal: Option<&HostSignal>, api: Option<&Api>) -> Result<Prepared, HostValue> {
    let Some(path) = path(url) else {
        return Err(type_error(format!(
            "Invalid opencode URI \"{url}\": use opencode:///api/..., for example \"opencode:///api/session\"."
        )));
    };
    let (pathname, query) = path.split_once('?').unwrap_or((path.as_str(), ""));
    let query: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes()).into_owned().collect();
    // The server lets `?auth_token=` override the credential it is given.
    if query.iter().any(|(name, _)| name == "auth_token") {
        return Err(type_error("opencode:// URLs cannot include the auth_token query parameter."));
    }
    let init = args.get(1);
    let given = init.and_then(|init| init.field("method")).filter(|method| !matches!(method, HostValue::Undefined));
    let method = match given {
        None => "GET".to_string(),
        Some(HostValue::String(method)) => method.to_uppercase(),
        Some(_) => String::new(),
    };
    if !METHODS.contains(&method.as_str()) {
        let shown = given.map(crate::execute_tool::js_string).unwrap_or_default();
        return Err(type_error(format!("Unsupported HTTP method \"{shown}\" for opencode:// URLs.")));
    }
    let Some(api) = api else { return Err(HostValue::error("Error", UNAVAILABLE)) };
    if let Some(reason) = signal.and_then(HostSignal::reason) {
        return Err(aborted(reason));
    }
    let Some(pattern) = matched_pattern(&method, pathname) else {
        return Err(HostValue::error("Error", disallowed(&method, pathname)));
    };
    let mut headers = crate::stdlib::headers::checked(crate::web::header_pairs(init)?).map_err(type_error)?;
    headers.retain(|(name, _)| !STRIPPED_HEADERS.contains(&name.as_str()));
    // A GET's body is never looked at.
    let body = init.and_then(|init| init.field("body")).filter(|_| method != "GET" && method != "HEAD");
    if body.is_some_and(crate::web::refused_body) {
        return Err(type_error(crate::web::BODY_REFUSED));
    }
    let body = body.filter(|body| !matches!(body, HostValue::Undefined | HostValue::Null));
    let creates = method == "POST" && pathname == "/api/session";
    let session_write = creates || (method == "PATCH" && names_one(pathname, "/api/session/"));
    let worktree_write = (method == "POST" || method == "DELETE") && pathname == "/api/worktree";
    let project_update = method == "PATCH" && names_one(pathname, "/api/project/");
    let json = if session_write || worktree_write || project_update { json_record(body) } else { None };
    if session_write && json.as_ref().is_some_and(|json| json.contains_key("permissions")) {
        return Err(HostValue::error("Error", "opencode:// cannot set session permissions."));
    }
    let named = json.as_ref().and_then(|json| match () {
        _ if creates => json.get("location")?.get("directory"),
        _ if worktree_write => json.get("directory"),
        _ if project_update => json.get("canonical"),
        _ => None,
    });
    let header = |name: &str, headers: &[(String, String)]| {
        headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone()).filter(|value| !value.is_empty())
    };
    let header_directory = header(DIRECTORY_HEADER, &headers).map(|value| decoded(&value));
    let located: Vec<&String> = query.iter().filter(|(name, _)| name == "location[directory]").map(|(_, value)| value).collect();
    let first = located.first().filter(|value| !value.is_empty()).map(|value| value.to_string());
    let mut directories: Vec<String> = Vec::new();
    let all = located
        .iter()
        .map(|value| value.to_string())
        .chain(header_directory.clone())
        .chain(named.and_then(|value| value.as_str()).map(String::from));
    for directory in all.filter(|value| !value.is_empty()) {
        if !directories.contains(&directory) {
            directories.push(directory);
        }
    }
    let call = ApiCall {
        method: method.clone(),
        pathname: pathname.to_string(),
        url: format!("opencode://{path}"),
        pattern,
        directory: first.clone().or(header_directory.clone()),
        directories,
        body: body_preview(body),
    };
    let has_type = headers.iter().any(|(name, _)| name == "content-type");
    if !has_type {
        match body {
            Some(HostValue::String(_)) => headers.push(("content-type".into(), "application/json".into())),
            Some(HostValue::SearchParams(_)) => {
                headers.push(("content-type".into(), "application/x-www-form-urlencoded;charset=UTF-8".into()));
            }
            _ => {}
        }
    }
    // Without a directory the server would answer for its own default Location, not the session's.
    if let Some(directory) = &api.directory
        && header_directory.is_none()
        && first.is_none()
    {
        headers.retain(|(name, _)| name != DIRECTORY_HEADER);
        headers.push((DIRECTORY_HEADER.into(), encoded(directory)));
    }
    let request = HttpRequest {
        method,
        url: format!("{ORIGIN}{path}"),
        headers,
        body: body.map(crate::web::body_bytes),
        // No limit of its own: the request runs in this process and ends with the `execute` call.
        timeout: None,
    };
    Ok(Prepared { call, request })
}

/// `fetchOpencode(url, init)`.
pub(crate) async fn fetch(
    url: String,
    args: Vec<HostValue>,
    signal: Option<HostSignal>,
    api: Option<Api>,
) -> Result<HostValue, HostValue> {
    let Prepared { call, request } = prepare(&url, &args, signal.as_ref(), api.as_ref())?;
    let Some(api) = api else { return Err(HostValue::error("Error", UNAVAILABLE)) };
    (api.authorize)(call).await?;
    let method = request.method.clone();
    let sent = match &signal {
        None => api.client.send_streaming(request).await,
        Some(signal) => {
            if let Some(reason) = signal.reason() {
                return Err(aborted(reason));
            }
            tokio::select! {
                biased;
                // The server's handler answers a request given up while it runs, and the script gets that answer: 499,
                // with nothing in it (the 2.7.0 binary).
                _ = signal.cancelled() => return Ok(crate::web::empty_response(499)),
                sent = api.client.send_streaming(request) => sent,
            }
        }
    };
    let response = sent.map_err(|message| HostValue::error("Error", message))?;
    let redirects = args.get(1).and_then(|init| init.field("redirect")).and_then(HostValue::as_str) == Some("error");
    if redirects && crate::web::redirect_location(&response).is_some() {
        return Err(type_error(format!("fetch got a redirect from {url} with redirect: \"error\".")));
    }
    Ok(crate::web::response_value(response, &method, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// fetch.test.ts "saves the matched allowlist pattern instead of a method-wide wildcard", and the matcher's other
    /// forms.
    #[test]
    fn saves_the_pattern_of_the_route() {
        for (method, pathname, expected) in [
            ("GET", "/api/session", "GET /api/session"),
            ("GET", "/api/session/active", "GET /api/session/active"),
            ("GET", "/api/session/ses_1", "GET /api/session/*"),
            ("POST", "/api/session/abc/compact", "POST /api/session/*/compact"),
            ("DELETE", "/api/session/abc", "DELETE /api/session/*"),
            ("POST", "/api/session/a/form/b/reply", "POST /api/session/*/form/*/reply"),
            ("GET", "/api/session/a/message/b", "GET /api/session/*/message*"),
            ("POST", "/api/worktree", "POST /api/worktree*"),
            ("DELETE", "/api/experimental/blob/b1", "DELETE /api/experimental/blob*"),
            ("POST", "/api/experimental/generate/image", "POST /api/experimental/generate/*"),
        ] {
            assert_eq!(matched_pattern(method, pathname).as_deref(), Some(expected));
        }
        for (method, pathname) in [
            ("GET", "/api/credential"),
            ("POST", "/api/experimental/generate"),
            ("GET", "/api/vcs-extra"),
            ("GET", "/api/SESSION"),
            ("HEAD", "/api/session"),
            ("OPTIONS", "/api/info"),
            ("GET", "/api/session//message"),
            ("DELETE", "/api/session"),
        ] {
            assert!(!allows(method, pathname), "{method} {pathname}");
        }
        assert_eq!(ALLOWED.len(), 48);
    }

    #[test]
    fn a_route_is_allowed_by_its_template() {
        assert!(allows_route("GET", "/api/session/{sessionID}"));
        assert!(allows_route("PATCH", "/api/session/{sessionID}/inbox/{inboxID}"));
        assert!(allows_route("GET", "/api/experimental/blob/{blobID}/content"));
        assert!(allows_route("GET", "/api/session/active"));
        // A concrete path is no template, and a route whose parameter has another name is another route.
        assert!(!allows_route("GET", "/api/session/ses_1"));
        assert!(!allows_route("GET", "/api/session/{id}"));
        assert!(!allows_route("HEAD", "/api/info"));
        assert!(!allows_route("GET", "/api/credential"));
        assert!(!allows_route("POST", "/api/experimental/generate"));
    }

    /// fetch.test.ts "checks permission on the exact normalized path sent ...".
    #[test]
    fn a_path_has_one_spelling() {
        for (url, expected) in [
            ("opencode:///api/session/../permission/request", "/api/permission/request"),
            ("opencode:///api/session/ses_AbC", "/api/session/ses_AbC"),
            ("opencode:///api/agent/foo%2Fbar", "/api/agent/foo%2Fbar"),
            ("opencode:///api/agent/foo%2fbar", "/api/agent/foo%2Fbar"),
            ("opencode:///api/agent/a%3ab%40c", "/api/agent/a:b@c"),
            ("opencode:///api/agent/a:b@c", "/api/agent/a:b@c"),
            ("opencode:///api/agent/my%21agent", "/api/agent/my!agent"),
            ("opencode:///api/agent/a%3bb", "/api/agent/a%3Bb"),
            ("opencode:///api/agent/foo%2521bar", "/api/agent/foo%2521bar"),
            ("opencode:///api/agent/a%5Bb", "/api/agent/a[b"),
            ("opencode:///api/agent/a[b", "/api/agent/a[b"),
            ("opencode:///api/agent/a%5Db", "/api/agent/a]b"),
            ("opencode:///api/agent/a%7Cb", "/api/agent/a|b"),
            ("opencode:///api/agent/my%20agent", "/api/agent/my%20agent"),
            ("opencode:///api/agent/é", "/api/agent/%C3%A9"),
            ("opencode:///api/info?", "/api/info"),
            (
                "opencode:///api/vcs/status?location[directory]=C:\\Users\\dev\\repo",
                "/api/vcs/status?location[directory]=C:\\Users\\dev\\repo",
            ),
        ] {
            assert_eq!(path(url).as_deref(), Some(expected), "{url}");
        }
    }

    /// fetch.test.ts "rejects backslashes in the path, ..." and "rejects non-canonical paths ...".
    #[test]
    fn a_path_spelled_another_way_is_refused() {
        for url in [
            "opencode:///api/session\\..\\permission/request",
            "opencode:///\\evil.com/api/info",
            "opencode:///api/%2e%2e/openapi.json",
            "opencode:///api/session/../../openapi.json",
            "opencode:////api/info",
            "opencode:////evil.com/api/info",
            "opencode:////opencode.local/api/info",
            "opencode:////user:pass@opencode.local/api/info",
            "opencode:x@evil.com/api/info",
            "opencode://api/session",
            "opencode:///openapi.json",
            "OPENCODE:///api/info",
            "opencode:///api/credential;foo",
            "opencode:///api//credential",
            "opencode:///api/credential/",
            "opencode:///api/%63redential",
            "opencode:///api/agent/a%7Eb",
            "opencode:///api/agent/bad%zz",
            "opencode:///api/agent/bad%",
            "opencode:///api/agent/bad%FF",
            "opencode://u:p@/api/session",
            "opencode://a b/api/session",
        ] {
            assert_eq!(path(url), None, "{url}");
        }
    }

    #[test]
    fn a_preview_is_cut_by_utf_16_units() {
        assert_eq!(preview(""), None);
        assert_eq!(preview(&"a".repeat(500)), Some("a".repeat(500)));
        assert_eq!(preview(&"a".repeat(501)), Some(format!("{}…", "a".repeat(500))));
        assert_eq!(body_preview(Some(&HostValue::Bytes(vec![0; 3]))).as_deref(), Some("<3 bytes>"));
        assert_eq!(body_preview(Some(&HostValue::Number(1.0))), None);
    }
}
