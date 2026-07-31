//! The machine-facing limits serializer shared by the one-shot CLI and the local HTTP API
//! (`Services/LocalLimitsAPI.swift`).
//!
//! Provider refresh/mapping remains the single source of truth; this edge only selects scalar
//! resources explicitly declared on a [`WidgetDescriptor`] and gives them stable public names. Keys are
//! emitted sorted (the Swift encoder's `.sortedKeys`), so the body is byte-stable for a given state.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};
use openusage_core::descriptor::{LimitResourceKind, LimitResourceSource};
use openusage_core::{
    iso8601, LimitResourceDescriptor, MetricLine, ProgressFormat, ProviderSnapshot,
    WidgetDescriptor,
};
use serde_json::{json, Value};

use crate::api::ApiState;

pub const SCHEMA: &str = "openusage.limits.v1";

/// How long after `fetchedAt` a snapshot is considered fresh — the app's refresh interval
/// (`RefreshSetting.interval`: five minutes).
const FRESHNESS_SECONDS: i64 = 5 * 60;

pub fn encode(provider_ids: &[String], state: &ApiState) -> Vec<u8> {
    let mut providers: BTreeMap<String, Value> = BTreeMap::new();
    for provider_id in provider_ids {
        let Some(snapshot) = state.snapshots.get(provider_id) else {
            continue;
        };
        let descriptors = state
            .limit_descriptors
            .get(provider_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        providers.insert(
            provider_id.clone(),
            wire_provider(snapshot, descriptors, state.generated_at),
        );
    }

    let errors: Vec<Value> = provider_ids
        .iter()
        .filter_map(|provider_id| {
            state
                .errors
                .get(provider_id)
                .map(|message| json!({ "message": message, "providerId": provider_id }))
        })
        .collect();

    let envelope: BTreeMap<&str, Value> = BTreeMap::from([
        ("schema", json!(SCHEMA)),
        ("generatedAt", json!(iso8601::string(&state.generated_at))),
        ("providers", json!(providers)),
        ("errors", Value::Array(errors)),
    ]);
    serde_json::to_vec(&envelope).unwrap_or_else(|_| {
        br#"{"errors":[],"providers":{},"schema":"openusage.limits.v1"}"#.to_vec()
    })
}

fn wire_provider(
    snapshot: &ProviderSnapshot,
    descriptors: &[WidgetDescriptor],
    generated_at: DateTime<Utc>,
) -> Value {
    let expiry = snapshot.refreshed_at + Duration::seconds(FRESHNESS_SECONDS);

    let mut resources: BTreeMap<String, Value> = BTreeMap::new();
    for descriptor in descriptors {
        let Some(line) = snapshot.line(&descriptor.metric_label) else {
            continue;
        };
        for resource in &descriptor.limit_resources {
            if let Some(value) = wire_resource(resource, line) {
                resources.insert(resource.key.clone(), value);
            }
        }
    }

    let mut provider: BTreeMap<&str, Value> = BTreeMap::from([
        ("displayName", json!(snapshot.display_name)),
        ("fetchedAt", json!(iso8601::string(&snapshot.refreshed_at))),
        ("expiresAt", json!(iso8601::string(&expiry))),
        ("stale", json!(generated_at >= expiry)),
        ("resources", json!(resources)),
    ]);
    // Absent rather than null when the provider has no plan, matching `encodeIfPresent`.
    if let Some(plan) = &snapshot.plan {
        provider.insert("plan", json!(plan));
    }
    json!(provider)
}

/// One scalar, selected out of an already-normalized line. `None` when this line cannot supply the
/// resource the descriptor names — which is how presentation-only rows stay out of the contract.
fn wire_resource(resource: &LimitResourceDescriptor, line: &MetricLine) -> Option<Value> {
    let mut fields: BTreeMap<&str, Value> = BTreeMap::new();
    fields.insert("kind", serde_json::to_value(resource.kind).ok()?);
    // A descriptor names the stable resource and supplies a fallback unit for value rows. Progress rows
    // carry their actual runtime unit, which can vary by plan (for example Cursor Total Usage is percent
    // on individual plans and requests on request-based Enterprise plans).
    fields.insert(
        "unit",
        json!(progress_unit(line).unwrap_or_else(|| resource.unit.clone())),
    );

    match (&resource.source, line) {
        (
            LimitResourceSource::Progress | LimitResourceSource::ProgressOrValue { .. },
            MetricLine::Progress {
                used,
                limit,
                resets_at,
                period_duration_ms,
                ..
            },
        ) => {
            let bounded_limit = limit.max(0.0);
            let bounded_used = used.max(0.0);
            match resource.kind {
                LimitResourceKind::Consumption => fields.insert("used", json!(bounded_used)),
                LimitResourceKind::Balance => fields.insert("available", json!(bounded_used)),
            };
            fields.insert("limit", json!(bounded_limit));
            fields.insert("remaining", json!((bounded_limit - bounded_used).max(0.0)));
            if bounded_limit > 0.0 {
                fields.insert("utilization", json!(bounded_used / bounded_limit));
            }
            if let Some(resets_at) = resets_at {
                fields.insert("resetsAt", json!(iso8601::string(resets_at)));
            }
            if let Some(period_duration_ms) = period_duration_ms {
                fields.insert("windowSeconds", json!(*period_duration_ms as f64 / 1_000.0));
            }
            if resource.estimated {
                fields.insert("estimated", json!(true));
            }
        }

        (
            LimitResourceSource::Value { kind, label }
            | LimitResourceSource::ProgressOrValue { kind, label },
            MetricLine::Values {
                values,
                expiries_at,
                ..
            },
        ) => {
            let metric = values.iter().find(|value| {
                value.kind == *kind
                    && label
                        .as_deref()
                        .is_none_or(|label| value.label.as_deref() == Some(label))
            })?;
            match resource.kind {
                LimitResourceKind::Balance => fields.insert("available", json!(metric.number)),
                LimitResourceKind::Consumption => fields.insert("used", json!(metric.number)),
            };
            if !expiries_at.is_empty() {
                let mut expiries: Vec<DateTime<Utc>> = expiries_at.clone();
                expiries.sort();
                let expiries: Vec<String> = expiries.iter().map(iso8601::string).collect();
                fields.insert("expiresAt", json!(expiries));
            }
            if resource.estimated || metric.estimated {
                fields.insert("estimated", json!(true));
            }
        }

        _ => return None,
    }

    Some(json!(fields))
}

fn progress_unit(line: &MetricLine) -> Option<String> {
    let MetricLine::Progress { format, .. } = line else {
        return None;
    };
    match format {
        ProgressFormat::Percent => Some("percent".into()),
        ProgressFormat::Dollars => Some("usd".into()),
        ProgressFormat::Count { suffix } => {
            let suffix = suffix.trim();
            (!suffix.is_empty()).then(|| suffix.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openusage_core::metric::{MetricKind, MetricValue};
    use openusage_core::LimitResourceDescriptor;

    fn now() -> DateTime<Utc> {
        iso8601::parse("2026-07-31T09:14:02Z").unwrap()
    }

    fn state() -> ApiState {
        let mut state = ApiState::new(now());
        let snapshot = ProviderSnapshot::new(
            "claude",
            "Claude",
            vec![
                MetricLine::Progress {
                    label: "Session".into(),
                    used: 42.0,
                    limit: 100.0,
                    format: ProgressFormat::Percent,
                    resets_at: iso8601::parse("2026-07-31T14:00:00Z"),
                    period_duration_ms: Some(18_000_000),
                    color_hex: None,
                },
                MetricLine::values("Credits", vec![MetricValue::new(772.0, MetricKind::Count)]),
                // Presentation-only: no descriptor names it, so it cannot reach the contract.
                MetricLine::text("Note", "Re-login for live usage"),
            ],
            now(),
        );
        state.enabled_ordered_ids = vec!["claude".into()];
        state.known_ids = ["claude".into()].into();
        state.snapshots.insert("claude".into(), snapshot);
        state.limit_descriptors.insert(
            "claude".into(),
            vec![
                WidgetDescriptor::new("claude.session", "claude", "Session").exporting_limit(
                    LimitResourceDescriptor::new(
                        "session",
                        LimitResourceKind::Consumption,
                        "percent",
                        LimitResourceSource::Progress,
                    ),
                ),
                WidgetDescriptor::new("claude.credits", "claude", "Credits").exporting_limit(
                    LimitResourceDescriptor::new(
                        "credit_balance",
                        LimitResourceKind::Balance,
                        "credits",
                        LimitResourceSource::Value {
                            kind: MetricKind::Count,
                            label: None,
                        },
                    ),
                ),
                // A descriptor whose line does not exist contributes nothing.
                WidgetDescriptor::new("claude.absent", "claude", "Nope").exporting_limit(
                    LimitResourceDescriptor::new(
                        "absent",
                        LimitResourceKind::Consumption,
                        "percent",
                        LimitResourceSource::Progress,
                    ),
                ),
            ],
        );
        state
    }

    fn encoded(state: &ApiState) -> Value {
        serde_json::from_slice(&encode(&state.enabled_ordered_ids, state)).unwrap()
    }

    #[test]
    fn envelope_carries_the_schema_and_generation_time() {
        let body = encoded(&state());
        assert_eq!(body["schema"], SCHEMA);
        assert_eq!(body["generatedAt"], "2026-07-31T09:14:02.000Z");
        assert_eq!(body["errors"], json!([]));
    }

    #[test]
    fn a_progress_row_publishes_its_derived_scalars() {
        let body = encoded(&state());
        let session = &body["providers"]["claude"]["resources"]["session"];
        assert_eq!(session["kind"], "consumption");
        assert_eq!(session["unit"], "percent");
        assert_eq!(session["used"], 42.0);
        assert_eq!(session["limit"], 100.0);
        assert_eq!(session["remaining"], 58.0);
        assert_eq!(session["utilization"], 0.42);
        assert_eq!(session["resetsAt"], "2026-07-31T14:00:00.000Z");
        assert_eq!(session["windowSeconds"], 18_000.0);
        assert!(session.get("estimated").is_none());
    }

    #[test]
    fn a_balance_resource_reads_a_value_row() {
        let body = encoded(&state());
        let balance = &body["providers"]["claude"]["resources"]["credit_balance"];
        assert_eq!(balance["kind"], "balance");
        assert_eq!(balance["unit"], "credits");
        assert_eq!(balance["available"], 772.0);
        assert!(balance.get("used").is_none());
    }

    #[test]
    fn only_declared_resources_appear() {
        let body = encoded(&state());
        let resources = body["providers"]["claude"]["resources"]
            .as_object()
            .unwrap();
        assert_eq!(resources.len(), 2);
        assert!(!resources.contains_key("absent"));
        assert!(!resources.contains_key("Note"));
    }

    #[test]
    fn freshness_is_derived_from_the_refresh_interval() {
        let mut state = state();
        let body = encoded(&state);
        assert_eq!(
            body["providers"]["claude"]["expiresAt"],
            "2026-07-31T09:19:02.000Z"
        );
        assert_eq!(body["providers"]["claude"]["stale"], false);

        // Reading six minutes later: the same snapshot is now stale.
        state.generated_at = iso8601::parse("2026-07-31T09:20:02Z").unwrap();
        assert_eq!(encoded(&state)["providers"]["claude"]["stale"], true);
    }

    #[test]
    fn a_provider_error_rides_in_the_errors_array() {
        let mut state = state();
        state.errors.insert("claude".into(), "Not logged in".into());
        let body = encoded(&state);
        assert_eq!(body["errors"][0]["providerId"], "claude");
        assert_eq!(body["errors"][0]["message"], "Not logged in");
    }
}
