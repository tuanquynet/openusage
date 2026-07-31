//! Routing + JSON for the read-only local usage API, kept pure so it's unit-testable —
//! [`crate::server`] is just the transport. The wire format follows `docs/local-http-api.md`
//! (camelCase `providerId`, `color`, `fetchedAt`, type-tagged `lines`, `{"error": code}` bodies).
//!
//! One deliberate break from the original app, made before multi-account shipped: `/v1/usage/:token`
//! returns an array, and both single-token routes answer by plain string matching (exact card id or
//! family id) — never by resolving state.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use openusage_core::format::{self, Style};
use openusage_core::metric::{MetricLine, MetricValue};
use openusage_core::{account_id, iso8601, ProviderSnapshot, WidgetDescriptor};
use serde_json::{json, Map, Value};

use crate::limits;
use crate::policy::{Decision, LocalApiAccessPolicy};

/// Everything one request needs, captured from the app's stores into an owned value.
#[derive(Debug, Clone)]
pub struct ApiState {
    /// Provider IDs the collection endpoint serves: enablement-filtered, in the user's order.
    pub enabled_ordered_ids: Vec<String>,
    /// Every provider the registry knows — single-provider lookups work for disabled ones too.
    pub known_ids: BTreeSet<String>,
    /// The rendered snapshot set shared by both routes. `/v1/usage` and `/v1/limits` only differ in
    /// how they project this data onto their legacy and normalized wire formats.
    pub snapshots: BTreeMap<String, ProviderSnapshot>,
    /// Only descriptors explicitly opted into the stable limits contract.
    pub limit_descriptors: BTreeMap<String, Vec<WidgetDescriptor>>,
    pub errors: BTreeMap<String, String>,
    pub generated_at: DateTime<Utc>,
}

impl ApiState {
    pub fn new(generated_at: DateTime<Utc>) -> Self {
        Self {
            enabled_ordered_ids: Vec::new(),
            known_ids: BTreeSet::new(),
            snapshots: BTreeMap::new(),
            limit_descriptors: BTreeMap::new(),
            errors: BTreeMap::new(),
            generated_at,
        }
    }

    /// Every known card the request token names — an exact card id, or a family id naming all of that
    /// family's cards. Pure string matching, deliberately: the answer never depends on which account is
    /// logged in, what's enabled, or any other runtime state. Sorted for stable output. Empty means the
    /// token names nothing (404).
    pub fn matching_card_ids(&self, token: &str) -> Vec<String> {
        self.known_ids
            .iter()
            .filter(|id| id.as_str() == token || account_id::family(id) == token)
            .cloned()
            .collect()
    }

    /// A copy whose snapshots carry live card titles: `titles` maps card id → resolved title (from the
    /// account registry, so renames show). Applied where the state is captured — the snapshots
    /// themselves always store the derived name, so a rename never persists into the cache or iCloud.
    /// Cards without an entry keep their baked name.
    ///
    /// Email addresses are stripped on the way out (see [`without_email_address`]): an extra account
    /// card's derived title is built from the login's `email (Organization)` label, so the raw title
    /// would publish the user's address to every reader of this machine-facing surface. The dashboard
    /// and menu bar render the account store directly and still show the full address.
    pub fn resolving_display_names(mut self, titles: &BTreeMap<String, String>) -> Self {
        if titles.is_empty() {
            return self;
        }
        for (card_id, snapshot) in self.snapshots.iter_mut() {
            if let Some(title) = titles.get(card_id) {
                snapshot.display_name = without_email_address(title, card_id);
            }
        }
        self
    }
}

/// `title` with any email address replaced by the card's own short account hash — which the reader
/// already has, since it is part of the card id this snapshot is keyed by. A title with no address (the
/// stock family name, an organization, or a user's rename) is returned unchanged, so the common case
/// still reads exactly as it does in the app.
pub fn without_email_address(title: &str, card_id: &str) -> String {
    let replacement = account_id::account_hash(card_id).unwrap_or("account");
    title
        .split(' ')
        .map(|token| {
            // An address is recognized the same minimal way the labels are built: a bare
            // `local@domain` token. Trailing punctuation from the "email (Org)" format is kept.
            let trimmed = token.trim_matches(|character| "(),;<>".contains(character));
            let mut halves = trimmed.split('@');
            let looks_like_address = match (halves.next(), halves.next(), halves.next()) {
                (Some(local), Some(domain), None) => {
                    !local.is_empty() && !domain.is_empty() && domain.contains('.')
                }
                _ => false,
            };
            if looks_like_address {
                token.replace(trimmed, replacement)
            } else {
                token.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: Option<Vec<u8>>,
    /// The single origin to echo in `Access-Control-Allow-Origin`, or `None` to emit no CORS headers at
    /// all (a native client, or a refused browser origin). Never `*` — see [`LocalApiAccessPolicy`].
    pub allowed_origin: Option<String>,
}

impl Response {
    fn json(status: u16, body: Vec<u8>, allowed_origin: Option<String>) -> Self {
        Self {
            status,
            body: Some(body),
            allowed_origin,
        }
    }

    /// Sent before any request line is parsed, so there is no `Origin` to echo — and nothing to leak
    /// either, since the body is a fixed error code.
    pub fn busy() -> Self {
        error(503, "server_busy", None)
    }

    pub fn body_str(&self) -> &str {
        self.body
            .as_deref()
            .map(|body| std::str::from_utf8(body).unwrap_or_default())
            .unwrap_or("")
    }
}

fn error(status: u16, code: &str, allowed_origin: Option<String>) -> Response {
    Response::json(
        status,
        format!(r#"{{"error":"{code}"}}"#).into_bytes(),
        allowed_origin,
    )
}

pub fn respond(
    method: &str,
    path: &str,
    origin: Option<&str>,
    policy: &LocalApiAccessPolicy,
    state: &ApiState,
) -> Response {
    // Access is decided before routing, so a refused browser origin can't reach a handler at all.
    let allowed_origin = match policy.decide(origin) {
        Decision::AllowedWithoutCors => None,
        Decision::Allowed(origin) => Some(origin),
        Decision::Denied => return error(403, "origin_not_allowed", None),
    };

    // Preflight support: OPTIONS anywhere is 204 + the CORS headers for an allowed origin.
    if method == "OPTIONS" {
        return Response {
            status: 204,
            body: None,
            allowed_origin,
        };
    }

    let segments: Vec<&str> = path
        .split('?')
        .next()
        .unwrap_or("")
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();

    match segments.as_slice() {
        ["v1", "limits"] => {
            if method != "GET" {
                return error(405, "method_not_allowed", allowed_origin);
            }
            Response::json(
                200,
                limits::encode(&state.enabled_ordered_ids, state),
                allowed_origin,
            )
        }

        // The token names cards by plain string matching (see `matching_card_ids`). The envelope is
        // already keyed by card id, so one card and a whole family serialize identically; a matched
        // card with no data yet simply has no entry. Only a token naming nothing is 404.
        ["v1", "limits", token] => {
            if method != "GET" {
                return error(405, "method_not_allowed", allowed_origin);
            }
            let provider_ids = state.matching_card_ids(token);
            if provider_ids.is_empty() {
                return error(404, "provider_not_found", allowed_origin);
            }
            Response::json(200, limits::encode(&provider_ids, state), allowed_origin)
        }

        ["v1", "usage"] => {
            if method != "GET" {
                return error(405, "method_not_allowed", allowed_origin);
            }
            Response::json(
                200,
                encode_usage(&state.enabled_ordered_ids, state),
                allowed_origin,
            )
        }

        // Same matching as `/v1/limits/:token`, same always-an-array shape as the collection route:
        // every matched card with a snapshot, `[]` when the matches have no data yet. (A breaking
        // change from the original single-object shape, made before multi-account shipped so the shape
        // never has to fork on how many cards a token names.)
        ["v1", "usage", token] => {
            if method != "GET" {
                return error(405, "method_not_allowed", allowed_origin);
            }
            let provider_ids = state.matching_card_ids(token);
            if provider_ids.is_empty() {
                return error(404, "provider_not_found", allowed_origin);
            }
            Response::json(200, encode_usage(&provider_ids, state), allowed_origin)
        }

        _ => error(404, "not_found", allowed_origin),
    }
}

fn encode_usage(provider_ids: &[String], state: &ApiState) -> Vec<u8> {
    let snapshots: Vec<Value> = provider_ids
        .iter()
        .filter_map(|id| state.snapshots.get(id))
        .map(wire_snapshot)
        .collect();
    serde_json::to_vec(&Value::Array(snapshots)).unwrap_or_else(|_| b"[]".to_vec())
}

// MARK: - Wire types (the documented public shape, distinct from the internal cache encoding)

fn wire_snapshot(snapshot: &ProviderSnapshot) -> Value {
    let mut object = Map::new();
    object.insert("providerId".into(), json!(snapshot.provider_id));
    object.insert("displayName".into(), json!(snapshot.display_name));
    object.insert("plan".into(), json!(snapshot.plan));
    object.insert(
        "lines".into(),
        Value::Array(snapshot.lines.iter().map(wire_line).collect()),
    );
    object.insert(
        "fetchedAt".into(),
        json!(iso8601::string(&snapshot.refreshed_at)),
    );
    Value::Object(object)
}

fn wire_line(line: &MetricLine) -> Value {
    let mut object = Map::new();
    match line {
        MetricLine::Text {
            label,
            value,
            color_hex,
            subtitle,
        } => {
            object.insert("type".into(), json!("text"));
            object.insert("label".into(), json!(label));
            object.insert("value".into(), json!(value));
            // Explicit null, like the original.
            object.insert("color".into(), json!(color_hex));
            object.insert("subtitle".into(), json!(subtitle));
        }

        // Serialized as the original `text` shape (one combined `value` string) so existing local-API
        // integrations keep working: dollars in full, counts compact — exactly the string the mapper
        // used to produce (e.g. "$5.17 · 9.2M tokens"). Per-model hover details are UI-only for now and
        // are intentionally omitted from this documented public wire shape.
        MetricLine::Values {
            label,
            values,
            color_hex,
            expiries_at,
            ..
        } => {
            object.insert("type".into(), json!("text"));
            object.insert("label".into(), json!(label));
            object.insert("value".into(), json!(legacy_value_string(values)));
            object.insert("color".into(), json!(color_hex));
            object.insert("subtitle".into(), Value::Null);
            // Expose the soonest expiry (Codex reset credits) as ISO-8601 so consumers get the next one
            // without us baking a display string — the same `resetsAt` field a progress row uses.
            if let Some(soonest) = expiries_at.iter().min() {
                object.insert("resetsAt".into(), json!(iso8601::string(soonest)));
            }
        }

        MetricLine::Progress {
            label,
            used,
            limit,
            format: progress_format,
            resets_at,
            period_duration_ms,
            color_hex,
        } => {
            object.insert("type".into(), json!("progress"));
            object.insert("label".into(), json!(label));
            object.insert("used".into(), json!(used));
            object.insert("limit".into(), json!(limit));
            // {"kind": ...} (+ "suffix" for counts)
            object.insert(
                "format".into(),
                serde_json::to_value(progress_format).unwrap_or(Value::Null),
            );
            if let Some(resets_at) = resets_at {
                object.insert("resetsAt".into(), json!(iso8601::string(resets_at)));
            }
            if let Some(period_duration_ms) = period_duration_ms {
                object.insert("periodDurationMs".into(), json!(period_duration_ms));
            }
            object.insert("color".into(), json!(color_hex));
        }

        MetricLine::Badge {
            label,
            text,
            color_hex,
            subtitle,
        } => {
            object.insert("type".into(), json!("badge"));
            object.insert("label".into(), json!(label));
            object.insert("text".into(), json!(text));
            object.insert("color".into(), json!(color_hex));
            object.insert("subtitle".into(), json!(subtitle));
        }

        // The original app's `barChart` line shape: per-day {label, value, valueLabel} points plus an
        // optional source note, so existing local-API integrations read the trend too.
        MetricLine::Chart {
            label,
            points,
            note,
        } => {
            object.insert("type".into(), json!("barChart"));
            object.insert("label".into(), json!(label));
            object.insert(
                "points".into(),
                serde_json::to_value(points).unwrap_or(Value::Null),
            );
            if let Some(note) = note {
                object.insert("note".into(), json!(note));
            }
            object.insert("color".into(), Value::Null);
        }
    }
    Value::Object(object)
}

/// The legacy combined string for a `Values` row: each value formatted (dollars full so cents survive,
/// counts compact like the mapper's old `formatTokens`) and joined with " · ".
fn legacy_value_string(values: &[MetricValue]) -> String {
    values
        .iter()
        .map(|value| {
            let style = match value.kind {
                openusage_core::MetricKind::Count => Style::Tray,
                _ => Style::Full,
            };
            format::string(value, style)
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use openusage_core::metric::{MetricKind, ProgressFormat};

    fn now() -> DateTime<Utc> {
        iso8601::parse("2026-07-31T09:14:02Z").unwrap()
    }

    fn state_with_claude() -> ApiState {
        let mut state = ApiState::new(now());
        let mut snapshot = ProviderSnapshot::new(
            "claude",
            "Claude",
            vec![
                MetricLine::progress("Session", 42.0, 100.0, ProgressFormat::Percent),
                MetricLine::values(
                    "Today",
                    vec![
                        MetricValue::new(5.17, MetricKind::Dollars),
                        MetricValue::new(9_200_000.0, MetricKind::Count),
                    ],
                ),
            ],
            now(),
        );
        snapshot.plan = Some("Max".into());
        state.enabled_ordered_ids = vec!["claude".into()];
        state.known_ids = ["claude".into(), "claude@ab12cd34".into(), "codex".into()].into();
        state.snapshots.insert("claude".into(), snapshot);
        state
    }

    fn get(path: &str, state: &ApiState) -> Response {
        respond("GET", path, None, &LocalApiAccessPolicy::closed(), state)
    }

    #[test]
    fn a_refused_origin_never_reaches_a_handler() {
        let state = state_with_claude();
        let response = respond(
            "GET",
            "/v1/limits",
            Some("https://evil.example"),
            &LocalApiAccessPolicy::closed(),
            &state,
        );
        assert_eq!(response.status, 403);
        assert_eq!(response.body_str(), r#"{"error":"origin_not_allowed"}"#);
        assert_eq!(response.allowed_origin, None);
    }

    #[test]
    fn an_allowlisted_origin_is_echoed_on_every_route_including_preflight() {
        let state = state_with_claude();
        let policy = LocalApiAccessPolicy::with_origins(["http://localhost:3000"]);
        let preflight = respond(
            "OPTIONS",
            "/v1/usage",
            Some("http://localhost:3000"),
            &policy,
            &state,
        );
        assert_eq!(preflight.status, 204);
        assert_eq!(preflight.body, None);
        assert_eq!(
            preflight.allowed_origin.as_deref(),
            Some("http://localhost:3000")
        );

        let usage = respond(
            "GET",
            "/v1/usage",
            Some("http://localhost:3000"),
            &policy,
            &state,
        );
        assert_eq!(
            usage.allowed_origin.as_deref(),
            Some("http://localhost:3000")
        );
    }

    #[test]
    fn usage_serves_the_legacy_wire_shape() {
        let state = state_with_claude();
        let response = get("/v1/usage", &state);
        assert_eq!(response.status, 200);
        let body: Value = serde_json::from_str(response.body_str()).unwrap();
        assert_eq!(body[0]["providerId"], "claude");
        assert_eq!(body[0]["plan"], "Max");
        assert_eq!(body[0]["fetchedAt"], "2026-07-31T09:14:02.000Z");
        assert_eq!(body[0]["lines"][0]["type"], "progress");
        assert_eq!(body[0]["lines"][0]["format"]["kind"], "percent");
        assert_eq!(body[0]["lines"][0]["color"], Value::Null);
        // A `values` row still projects onto the original combined `text` shape.
        assert_eq!(body[0]["lines"][1]["type"], "text");
        assert_eq!(body[0]["lines"][1]["value"], "$5.17 · 9.2M");
    }

    #[test]
    fn a_token_matches_a_card_or_a_whole_family_by_string() {
        let state = state_with_claude();
        assert_eq!(
            state.matching_card_ids("claude"),
            vec!["claude", "claude@ab12cd34"]
        );
        assert_eq!(
            state.matching_card_ids("claude@ab12cd34"),
            vec!["claude@ab12cd34"]
        );
        assert!(state.matching_card_ids("gemini").is_empty());

        // A matched card with no snapshot yet is an empty array, not a 404.
        let matched_without_data = get("/v1/usage/codex", &state);
        assert_eq!(matched_without_data.status, 200);
        assert_eq!(matched_without_data.body_str(), "[]");

        let unknown = get("/v1/usage/gemini", &state);
        assert_eq!(unknown.status, 404);
        assert_eq!(unknown.body_str(), r#"{"error":"provider_not_found"}"#);
    }

    #[test]
    fn only_get_and_options_are_routed() {
        let state = state_with_claude();
        let policy = LocalApiAccessPolicy::closed();
        assert_eq!(
            respond("POST", "/v1/usage", None, &policy, &state).status,
            405
        );
        assert_eq!(
            respond("DELETE", "/v1/limits/claude", None, &policy, &state).status,
            405
        );
        assert_eq!(get("/v2/usage", &state).status, 404);
        assert_eq!(get("/", &state).status, 404);
        assert_eq!(Response::busy().status, 503);
    }

    #[test]
    fn a_query_string_does_not_change_routing() {
        let state = state_with_claude();
        assert_eq!(get("/v1/usage?pretty=1", &state).status, 200);
    }

    #[test]
    fn display_names_resolve_at_respond_time_without_publishing_an_email() {
        let mut state = ApiState::new(now());
        state.enabled_ordered_ids = vec!["claude@ab12cd34".into()];
        state.known_ids = ["claude@ab12cd34".into()].into();
        state.snapshots.insert(
            "claude@ab12cd34".into(),
            ProviderSnapshot::new("claude@ab12cd34", "Claude — ab12cd34", vec![], now()),
        );

        let titles = BTreeMap::from([(
            "claude@ab12cd34".to_string(),
            "Claude — person@work.example (Acme Inc)".to_string(),
        )]);
        let state = state.resolving_display_names(&titles);
        let body: Value = serde_json::from_str(get("/v1/usage", &state).body_str()).unwrap();
        assert_eq!(body[0]["displayName"], "Claude — ab12cd34 (Acme Inc)");
    }

    #[test]
    fn masking_leaves_titles_without_an_address_alone() {
        assert_eq!(without_email_address("Claude", "claude"), "Claude");
        assert_eq!(
            without_email_address("Claude — Acme Inc", "claude@ab12cd34"),
            "Claude — Acme Inc"
        );
        // A bare card id has no hash to substitute, so the generic stand-in is used.
        assert_eq!(without_email_address("me@a.test", "claude"), "account");
        // Punctuation around the address survives.
        assert_eq!(
            without_email_address("(me@a.test)", "claude@ab12cd34"),
            "(ab12cd34)"
        );
        // Not addresses: no dot in the domain, no local part, more than one `@`.
        assert_eq!(
            without_email_address("me@localhost", "claude@ab12cd34"),
            "me@localhost"
        );
        assert_eq!(
            without_email_address("@handle", "claude@ab12cd34"),
            "@handle"
        );
        assert_eq!(
            without_email_address("a@b@c.test", "claude@ab12cd34"),
            "a@b@c.test"
        );
    }
}
