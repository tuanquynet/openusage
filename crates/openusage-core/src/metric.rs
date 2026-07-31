//! Provider output normalized into the small app-owned vocabulary.
//!
//! Ported from `Models/MetricKind.swift`, `Models/MetricValue.swift`, and `Models/MetricLine.swift`.
//! The serde representation matches the Swift `Codable` one field for field, so a cache file written
//! by either build is readable by the other: `type`-tagged lines, camelCase keys, absent (not null)
//! optionals, and `Date`s as Swift reference-date doubles.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::iso8601::swift_reference_date;

/// How a metric's number is formatted. Mirrors OpenUsage's `format.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MetricKind {
    /// `number` is 0...100.
    Percent,
    /// `number` is an amount in USD.
    Dollars,
    /// `number` is an absolute count (with an optional suffix).
    Count,
}

/// One measured number on a metric row, carried raw so formatting happens only at the display edge
/// (see [`crate::format`]) instead of being baked into a string the way `text` rows used to.
///
/// A single row can hold several values — a daily-spend row carries dollars *and* tokens — and each
/// widget chooses which to render via [`ValueSelection`]. That is what lets one row back a cost-only
/// tile, a tokens-only tile, and a combined tile without the mapper emitting the data three times.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricValue {
    /// The raw magnitude: USD for `Dollars`, 0...100 for `Percent`, an absolute count otherwise.
    pub number: f64,
    /// How this number prints ($ / % / plain count). Distinct per value within a row, which is what
    /// lets a widget pick "the dollars one" or "the count one" by kind.
    pub kind: MetricKind,
    /// Unit noun shown after the number ("tokens", "credits"). `None` renders the number bare.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// True when the number is imputed locally rather than measured or billed — it drives the ⓘ note.
    /// Per value, because a spend row's dollars are an estimate while its token count is real.
    pub estimated: bool,
}

impl MetricValue {
    pub fn new(number: f64, kind: MetricKind) -> Self {
        Self {
            number,
            kind,
            label: None,
            estimated: false,
        }
    }

    pub fn labeled(number: f64, kind: MetricKind, label: impl Into<String>) -> Self {
        Self {
            number,
            kind,
            label: Some(label.into()),
            estimated: false,
        }
    }

    pub fn estimated(mut self) -> Self {
        self.estimated = true;
        self
    }
}

/// Which of a row's values a widget renders — the seam that lets one `Values` row back several tiles
/// (cost-only, tokens-only, both) while the data is produced exactly once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValueSelection {
    /// Every value, in order — the combined reading, e.g. "$4.08 · 1.2M tokens".
    All,
    /// Only the values of one kind: `Dollars` for a cost-only tile, `Count` for a tokens-only tile.
    Kind(MetricKind),
}

impl ValueSelection {
    pub fn apply(self, values: &[MetricValue]) -> Vec<MetricValue> {
        match self {
            Self::All => values.to_vec(),
            Self::Kind(kind) => values
                .iter()
                .filter(|value| value.kind == kind)
                .cloned()
                .collect(),
        }
    }
}

/// How a bounded row's numbers print. Encoded as `{"kind": ...}` (+ `"suffix"` for counts), which is
/// also the shape the public limits/usage API exposes.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ProgressFormat {
    Percent,
    Dollars,
    Count { suffix: String },
}

impl ProgressFormat {
    pub fn metric_kind(&self) -> MetricKind {
        match self {
            Self::Percent => MetricKind::Percent,
            Self::Dollars => MetricKind::Dollars,
            Self::Count { .. } => MetricKind::Count,
        }
    }

    pub fn count_suffix(&self) -> Option<&str> {
        match self {
            Self::Count { suffix } => Some(suffix),
            _ => None,
        }
    }
}

/// One column of a `Chart` line: a day's value, its axis label ("Jun 21"), and the pre-formatted
/// readout shown on hover ("222M tokens"). The producer formats `value_label` so the chart stays a
/// dumb renderer of already-priced numbers, the same split the spend tiles use.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricChartPoint {
    pub value: f64,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_label: Option<String>,
}

impl MetricChartPoint {
    /// The hover readout for this day: the producer's pre-formatted label, or a compact token count
    /// as a fallback. One definition, so the inline sparkline and the detail popover never differ.
    pub fn readout(&self) -> String {
        self.value_label.clone().unwrap_or_else(|| {
            format!(
                "{} tokens",
                crate::format::number(self.value, MetricKind::Count, crate::format::Style::Row)
            )
        })
    }
}

/// The badge label that marks a provider-level error line (produced by [`crate::ProviderSnapshot`]'s
/// error constructors). Shared so the producer and [`MetricLine::is_error`] cannot drift apart — a
/// silent drift would let a failed provider render as a normal pill and cache stale data.
pub const ERROR_BADGE_LABEL: &str = "Error";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum MetricLine {
    /// A genuinely string-valued provider notice. Kept only for those; widgets do not parse it.
    #[serde(rename_all = "camelCase")]
    Text {
        label: String,
        value: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color_hex: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subtitle: Option<String>,
    },

    /// An unbounded row carrying one or more raw numbers — the preferred shape for numeric rows. The
    /// number is the source of truth; formatting and which value(s) to show happen at the display
    /// edge, so the menu bar never has to re-parse a finished string.
    ///
    /// `expiries_at` carries future expiry instants the row surfaces in its hover tooltip (Codex
    /// reset credits), raw rather than baked so they count down on the popover's clock tick.
    /// `unknown_models` names models this period's spend used that the pricing sources don't know —
    /// their usage is left out of the total, so the row shows a warning triangle. `model_breakdown`
    /// is internal UI data and is not part of the public wire shape; it rides along untyped until the
    /// widget layer is ported.
    #[serde(rename_all = "camelCase")]
    Values {
        label: String,
        values: Vec<MetricValue>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color_hex: Option<String>,
        #[serde(
            default,
            skip_serializing_if = "Vec::is_empty",
            with = "swift_reference_date::vec"
        )]
        expiries_at: Vec<DateTime<Utc>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        unknown_models: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_breakdown: Option<serde_json::Value>,
    },

    /// A bounded row: used against a limit, optionally with a reset instant and window length.
    #[serde(rename_all = "camelCase")]
    Progress {
        label: String,
        used: f64,
        limit: f64,
        format: ProgressFormat,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            with = "swift_reference_date::option"
        )]
        resets_at: Option<DateTime<Utc>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        period_duration_ms: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color_hex: Option<String>,
    },

    /// A status pill: plan tier, "No usage data", or a provider-level error.
    #[serde(rename_all = "camelCase")]
    Badge {
        label: String,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color_hex: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subtitle: Option<String>,
    },

    /// A small day-by-day bar chart (the Usage Trend row). Carries the raw per-day points plus an
    /// optional source note; the view formats and draws them. Unbounded, never pinned to the menu bar.
    #[serde(rename_all = "camelCase")]
    Chart {
        label: String,
        points: Vec<MetricChartPoint>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
}

impl MetricLine {
    pub fn label(&self) -> &str {
        match self {
            Self::Text { label, .. }
            | Self::Values { label, .. }
            | Self::Progress { label, .. }
            | Self::Badge { label, .. }
            | Self::Chart { label, .. } => label,
        }
    }

    pub fn is_error(&self) -> bool {
        matches!(self, Self::Badge { label, .. } if label == ERROR_BADGE_LABEL)
    }

    /// The shared "no usage data" placeholder badge, shown when a provider returns no metric lines.
    pub fn no_usage_data() -> Self {
        Self::Badge {
            label: "Status".into(),
            text: "No usage data".into(),
            color_hex: Some("#A3A3A3".into()),
            subtitle: None,
        }
    }

    /// Append [`MetricLine::no_usage_data`] when nothing was produced, so an empty result reads as a
    /// clear status instead of a blank tile.
    pub fn append_no_data_if_needed(lines: &mut Vec<MetricLine>) {
        if lines.is_empty() {
            lines.push(Self::no_usage_data());
        }
    }

    pub fn text(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self::Text {
            label: label.into(),
            value: value.into(),
            color_hex: None,
            subtitle: None,
        }
    }

    pub fn values(label: impl Into<String>, values: Vec<MetricValue>) -> Self {
        Self::Values {
            label: label.into(),
            values,
            color_hex: None,
            expiries_at: Vec::new(),
            unknown_models: Vec::new(),
            model_breakdown: None,
        }
    }

    pub fn progress(
        label: impl Into<String>,
        used: f64,
        limit: f64,
        format: ProgressFormat,
    ) -> Self {
        Self::Progress {
            label: label.into(),
            used,
            limit,
            format,
            resets_at: None,
            period_duration_ms: None,
            color_hex: None,
        }
    }

    pub fn badge(label: impl Into<String>, text: impl Into<String>) -> Self {
        Self::Badge {
            label: label.into(),
            text: text.into(),
            color_hex: None,
            subtitle: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_lines_the_way_the_swift_cache_does() {
        let line = MetricLine::Progress {
            label: "Session".into(),
            used: 42.0,
            limit: 100.0,
            format: ProgressFormat::Percent,
            resets_at: crate::iso8601::parse("2026-07-31T09:00:00Z"),
            period_duration_ms: Some(18_000_000),
            color_hex: None,
        };
        let json: serde_json::Value = serde_json::to_value(&line).unwrap();
        assert_eq!(json["type"], "progress");
        assert_eq!(json["format"]["kind"], "percent");
        assert_eq!(json["periodDurationMs"], 18_000_000);
        // Absent, not null — `encodeIfPresent` in the Swift original.
        assert!(json.get("colorHex").is_none());
        // Reference-date seconds, like `JSONEncoder`'s default `Date` strategy.
        assert_eq!(json["resetsAt"], serde_json::json!(807_181_200.0));
        assert_eq!(serde_json::from_value::<MetricLine>(json).unwrap(), line);
    }

    #[test]
    fn empty_collections_stay_out_of_the_encoding() {
        let line = MetricLine::values("Today", vec![MetricValue::new(4.08, MetricKind::Dollars)]);
        let json = serde_json::to_value(&line).unwrap();
        assert!(json.get("expiriesAt").is_none());
        assert!(json.get("unknownModels").is_none());
    }

    #[test]
    fn only_the_error_badge_label_marks_a_failure() {
        assert!(MetricLine::badge(ERROR_BADGE_LABEL, "offline").is_error());
        assert!(!MetricLine::badge("Status", "No usage data").is_error());
        assert!(!MetricLine::no_usage_data().is_error());
    }
}
