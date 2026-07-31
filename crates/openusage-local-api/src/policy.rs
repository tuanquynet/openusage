//! Who may read the loopback usage API cross-origin (`Services/LocalAPIAccessPolicy.swift`).
//!
//! The API listens on `127.0.0.1` only, but a listener is not a trust boundary for a browser: any web
//! page the user happens to have open can `fetch("http://127.0.0.1:6736/v1/limits")`, and the response
//! used to carry `Access-Control-Allow-Origin: *`, which told the browser to hand that page the body.
//! The data is not nothing — installed AI tools, plan tiers, per-window utilization, daily and 30-day
//! dollar spend, and (for extra account cards) an account label derived from the login's email and
//! organization. None of that should be readable by an arbitrary site the user visits.
//!
//! So there is no wildcard, and access is decided by the request's `Origin`:
//!
//! * **No `Origin` header** — a native client (the `openusage` CLI, curl, another Mac app). Served;
//!   browsers always send `Origin` on cross-origin fetches, so this cannot be a web page.
//! * **An allowlisted `Origin`** — served, with `Access-Control-Allow-Origin` echoing that one origin
//!   (never `*`) plus `Vary: Origin`, so intermediaries can't cross-serve the answer.
//! * **Any other `Origin`** — `403 {"error":"origin_not_allowed"}` with no CORS headers, so the
//!   browser rejects the response even if a future bug returned a body.
//!
//! Genuine browser integrations opt in through the same `~/.openusage/config.json` the proxy uses:
//!
//! ```json
//! { "localAPI": { "allowedOrigins": ["http://localhost:3000"] } }
//! ```
//!
//! Read once at first use — restart the app after editing the file.

use std::collections::BTreeSet;
use std::sync::OnceLock;

/// The config file shared with the proxy settings.
pub const CONFIG_PATH: &str = "~/.openusage/config.json";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalApiAccessPolicy {
    /// Exact, normalized origins (scheme + host + optional port, no trailing slash) allowed to read
    /// the API from a browser. Empty by default: no web page reads usage data unless the user says so.
    allowed_origins: BTreeSet<String>,
}

/// The decision for one request's `Origin` header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// No `Origin`: a native client. Serve, emit no CORS headers.
    AllowedWithoutCors,
    /// An allowlisted browser origin. Serve, echo exactly this origin back.
    Allowed(String),
    /// A browser origin that is not allowlisted. Refuse.
    Denied,
}

impl LocalApiAccessPolicy {
    /// The closed default: every browser origin refused.
    pub fn closed() -> Self {
        Self::default()
    }

    pub fn with_origins<I, S>(origins: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self {
            allowed_origins: origins
                .into_iter()
                .map(|origin| normalize(origin.as_ref()))
                .filter(|origin| !origin.is_empty())
                .collect(),
        }
    }

    /// The app-wide policy, read from disk exactly once (first use).
    pub fn current() -> &'static Self {
        static CURRENT: OnceLock<LocalApiAccessPolicy> = OnceLock::new();
        CURRENT.get_or_init(|| Self::load(read_config_file().as_deref()))
    }

    /// Parses config-file text. Missing, malformed, or empty configuration yields the closed default.
    pub fn load(text: Option<&str>) -> Self {
        let root = text.and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok());
        let Some(origins) = root
            .as_ref()
            .and_then(|root| root.get("localAPI"))
            .and_then(|local_api| local_api.get("allowedOrigins"))
            .and_then(|origins| origins.as_array())
            .map(|origins| {
                origins
                    .iter()
                    .filter_map(|origin| origin.as_str())
                    .collect::<Vec<_>>()
            })
        else {
            return Self::closed();
        };
        Self::with_origins(origins)
    }

    pub fn allowed_origins(&self) -> &BTreeSet<String> {
        &self.allowed_origins
    }

    pub fn decide(&self, origin: Option<&str>) -> Decision {
        let Some(origin) = origin.map(str::trim).filter(|origin| !origin.is_empty()) else {
            return Decision::AllowedWithoutCors;
        };
        // `Origin: null` is what a browser sends from a sandboxed iframe or a `file://` page. It names
        // no origin that could ever be allowlisted meaningfully, so it is always refused.
        if origin == "null" || !self.allowed_origins.contains(&normalize(origin)) {
            return Decision::Denied;
        }
        Decision::Allowed(origin.to_string())
    }
}

/// Case-fold the scheme/host and drop a trailing slash so `HTTPS://Example.com/` and
/// `https://example.com` compare equal. Anything else is left alone — an origin is compared whole,
/// never by suffix, so `evil-example.com` can never match an allowlisted `example.com`.
fn normalize(origin: &str) -> String {
    origin.trim().trim_end_matches('/').to_lowercase()
}

fn read_config_file() -> Option<String> {
    let home = std::env::var_os("HOME")?;
    let path = std::path::Path::new(&home).join(CONFIG_PATH.trim_start_matches("~/"));
    std::fs::read_to_string(path).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_malformed_config_is_closed() {
        assert!(LocalApiAccessPolicy::load(None)
            .allowed_origins()
            .is_empty());
        assert!(LocalApiAccessPolicy::load(Some("not json at all"))
            .allowed_origins()
            .is_empty());
        // A config that only configures the proxy leaves the API closed.
        assert!(LocalApiAccessPolicy::load(Some(
            r#"{"proxy":{"enabled":true,"url":"socks5://127.0.0.1:1080"}}"#
        ))
        .allowed_origins()
        .is_empty());
        // A wildcard is not a special value: it is just an origin no browser will ever send.
        assert_eq!(
            LocalApiAccessPolicy::load(Some(r#"{"localAPI":{"allowedOrigins":["*"]}}"#))
                .decide(Some("https://evil.example")),
            Decision::Denied
        );
    }

    #[test]
    fn native_clients_are_served_without_cors_headers() {
        let policy = LocalApiAccessPolicy::closed();
        assert_eq!(policy.decide(None), Decision::AllowedWithoutCors);
        assert_eq!(policy.decide(Some("   ")), Decision::AllowedWithoutCors);
    }

    #[test]
    fn a_closed_policy_refuses_every_browser_origin() {
        let policy = LocalApiAccessPolicy::closed();
        assert_eq!(
            policy.decide(Some("https://evil.example")),
            Decision::Denied
        );
        assert_eq!(policy.decide(Some("null")), Decision::Denied);
    }

    #[test]
    fn allowlisted_origins_are_echoed_exactly_as_sent() {
        let policy = LocalApiAccessPolicy::load(Some(
            r#"{"localAPI":{"allowedOrigins":["http://localhost:3000","HTTPS://Dash.Example.com/"]}}"#,
        ));
        assert_eq!(
            policy.decide(Some("http://localhost:3000")),
            Decision::Allowed("http://localhost:3000".into())
        );
        // Scheme/host case and a trailing slash are normalized on both sides.
        assert_eq!(
            policy.decide(Some("https://dash.example.com")),
            Decision::Allowed("https://dash.example.com".into())
        );
        // A suffix is not a match, and the port is part of the origin.
        assert_eq!(
            policy.decide(Some("https://dash.example.com.evil.net")),
            Decision::Denied
        );
        assert_eq!(
            policy.decide(Some("http://localhost:3001")),
            Decision::Denied
        );
        // `null` is refused even when something in the allowlist normalizes oddly.
        assert_eq!(policy.decide(Some("null")), Decision::Denied);
    }
}
