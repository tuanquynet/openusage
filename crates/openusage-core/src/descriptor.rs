//! Stable, machine-facing metadata for the resources exported by `/v1/limits`
//! (`Models/LimitResourceDescriptor.swift`, `Models/WidgetDescriptor.swift`).
//!
//! Providers still produce a `MetricLine` once. This metadata only names the subset that is useful to
//! programs and says how to select a scalar from an already-normalized line, so a presentation-only
//! row simply has no descriptor and therefore cannot leak into the limits contract.
//!
//! The Swift `WidgetDescriptor` also carries a `sample: WidgetData` used purely for presentation
//! (title, icon, display mode). That half arrives with the widget/UI port; what is here is exactly
//! what the machine-facing edges read.

use serde::Serialize;

use crate::metric::MetricKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LimitResourceKind {
    Consumption,
    Balance,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LimitResourceSource {
    Progress,
    Value {
        kind: MetricKind,
        label: Option<String>,
    },
    /// A provider may report the same consumption as bounded progress or as an uncapped scalar.
    ProgressOrValue {
        kind: MetricKind,
        label: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LimitResourceDescriptor {
    /// The stable public name of the resource (`session`, `credit_balance`).
    pub key: String,
    pub kind: LimitResourceKind,
    /// Fallback unit for value rows; a progress row's runtime unit wins over it.
    pub unit: String,
    pub source: LimitResourceSource,
    pub estimated: bool,
}

impl LimitResourceDescriptor {
    pub fn new(
        key: impl Into<String>,
        kind: LimitResourceKind,
        unit: impl Into<String>,
        source: LimitResourceSource,
    ) -> Self {
        Self {
            key: key.into(),
            kind,
            unit: unit.into(),
            source,
            estimated: false,
        }
    }

    pub fn estimated(mut self) -> Self {
        self.estimated = true;
        self
    }
}

/// A provider metric's identity, plus the scalars it publishes. Live provider lines supply the values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WidgetDescriptor {
    /// `"claude.session"`.
    pub id: String,
    pub provider_id: String,
    /// The `MetricLine` label this widget reads — the join between descriptor and live data.
    pub metric_label: String,
    /// Whether this widget can be pinned to the menu-bar strip. False for tiles the tray can't render
    /// as a value (the Usage Trend chart), so the pin affordance never offers a pin reading "0".
    pub pinnable: bool,
    /// True only for the spend-history tiles. The Total Spend card keys on this to decide which
    /// providers feed the ring — a title match would wrongly rope in look-alike rows.
    pub is_spend_tile: bool,
    /// Stable scalar resources exported by `/v1/limits`. Empty for UI-only/history widgets.
    pub limit_resources: Vec<LimitResourceDescriptor>,
}

impl WidgetDescriptor {
    pub fn new(
        id: impl Into<String>,
        provider_id: impl Into<String>,
        metric_label: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            provider_id: provider_id.into(),
            metric_label: metric_label.into(),
            pinnable: true,
            is_spend_tile: false,
            limit_resources: Vec::new(),
        }
    }

    /// Adds one scalar to the public limits contract without changing the widget or provider mapper.
    pub fn exporting_limit(mut self, resource: LimitResourceDescriptor) -> Self {
        self.limit_resources.push(resource);
        self
    }
}
