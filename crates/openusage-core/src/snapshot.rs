//! The latest normalized output for one provider refresh (`Models/ProviderSnapshot.swift`).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::iso8601::swift_reference_date;
use crate::metric::{MetricLine, ERROR_BADGE_LABEL};

/// A stable, non-PII bucket for a failure, read by telemetry on the failure path
/// (`Providers/ErrorCategory.swift`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCategory {
    NotLoggedIn,
    /// A previously-valid credential went bad (expired / revoked / conflicting session).
    AuthExpired,
    /// Auth is structurally wrong rather than stale (bad payload, misconfigured OAuth URL).
    AuthInvalid,
    /// Local credential material exists, but its file, database, or Keychain entry could not be read.
    CredentialAccess,
    /// The request never completed (transport / connection failure).
    Network,
    /// A response came back but could not be parsed / a required field was missing.
    Decoding,
    #[serde(rename = "http_4xx")]
    Http4xx,
    #[serde(rename = "http_5xx")]
    Http5xx,
    RateLimited,
    /// Usage data is legitimately unavailable for this account/plan — not a malfunction.
    NotAvailable,
    Other,
}

impl ErrorCategory {
    /// Classify a non-2xx HTTP status. 429 is called out as rate limiting; everything else splits on
    /// the 4xx/5xx boundary.
    pub fn http(status_code: u16) -> Self {
        match status_code {
            429 => Self::RateLimited,
            400..=499 => Self::Http4xx,
            500..=599 => Self::Http5xx,
            _ => Self::Other,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSnapshot {
    /// The card id this snapshot belongs to (`claude`, `claude@ab12cd34`).
    #[serde(rename = "providerID")]
    pub provider_id: String,
    /// The card title at refresh time — always the baked DERIVED name (renames never reach the cache
    /// or iCloud). The CLI/API boundary re-resolves it against the account registry at respond time,
    /// so human-facing output carries renames without persisting them.
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    pub lines: Vec<MetricLine>,
    #[serde(with = "swift_reference_date")]
    pub refreshed_at: DateTime<Utc>,
    /// Raw normalized daily history used to build spend rows. This always belongs to this Mac; peer
    /// history is combined only in the in-memory rendered view and is never written into the cache.
    /// Untyped until `UsageHistoryDocument` is ported, so a cache round-trip preserves it verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_history: Option<serde_json::Value>,
    /// A soft, non-blocking notice carried on a *successful* snapshot — e.g. Claude's "Re-login for
    /// live usage". Distinct from `error_category`: the refresh succeeded and partial data still
    /// loads, so this surfaces as the header's amber triangle rather than blanking the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// Set only on error snapshots. Always `None` on success (and error snapshots aren't cached), so
    /// it never persists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_category: Option<ErrorCategory>,
}

impl ProviderSnapshot {
    pub fn new(
        provider_id: impl Into<String>,
        display_name: impl Into<String>,
        lines: Vec<MetricLine>,
        refreshed_at: DateTime<Utc>,
    ) -> Self {
        Self {
            provider_id: provider_id.into(),
            display_name: display_name.into(),
            plan: None,
            lines,
            refreshed_at,
            usage_history: None,
            warning: None,
            error_category: None,
        }
    }

    pub fn line(&self, label: &str) -> Option<&MetricLine> {
        self.lines.iter().find(|line| line.label() == label)
    }

    /// Build an error snapshot: the badge text is the error's user-facing message and the telemetry
    /// category is the caller's classification (`Other` when nothing classifies itself).
    pub fn error(
        provider_id: impl Into<String>,
        display_name: impl Into<String>,
        message: impl Into<String>,
        category: ErrorCategory,
        refreshed_at: DateTime<Utc>,
    ) -> Self {
        Self {
            error_category: Some(category),
            ..Self::new(
                provider_id,
                display_name,
                vec![MetricLine::Badge {
                    label: ERROR_BADGE_LABEL.into(),
                    text: message.into(),
                    color_hex: Some("#EF4444".into()),
                    subtitle: None,
                }],
                refreshed_at,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iso8601;

    fn now() -> DateTime<Utc> {
        iso8601::parse("2026-07-31T09:14:02Z").unwrap()
    }

    #[test]
    fn an_error_snapshot_carries_one_error_badge_and_a_category() {
        let snapshot = ProviderSnapshot::error(
            "claude",
            "Claude",
            "Not logged in",
            ErrorCategory::NotLoggedIn,
            now(),
        );
        assert_eq!(snapshot.error_category, Some(ErrorCategory::NotLoggedIn));
        assert!(snapshot.lines[0].is_error());
        assert_eq!(
            snapshot.line(ERROR_BADGE_LABEL).map(MetricLine::label),
            Some("Error")
        );
    }

    #[test]
    fn round_trips_through_the_cache_encoding() {
        let mut snapshot = ProviderSnapshot::new(
            "claude@ab12cd34",
            "Claude — Acme",
            vec![MetricLine::text("Note", "hi")],
            now(),
        );
        snapshot.plan = Some("Max".into());
        let json = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(json["providerID"], "claude@ab12cd34");
        assert!(json.get("errorCategory").is_none());
        assert_eq!(
            serde_json::from_value::<ProviderSnapshot>(json).unwrap(),
            snapshot
        );
    }

    #[test]
    fn http_statuses_bucket_the_way_telemetry_expects() {
        assert_eq!(ErrorCategory::http(429), ErrorCategory::RateLimited);
        assert_eq!(ErrorCategory::http(403), ErrorCategory::Http4xx);
        assert_eq!(ErrorCategory::http(502), ErrorCategory::Http5xx);
        assert_eq!(ErrorCategory::http(302), ErrorCategory::Other);
        assert_eq!(
            serde_json::to_value(ErrorCategory::Http4xx).unwrap(),
            "http_4xx"
        );
    }
}
