//! The app-owned vocabulary every provider normalizes into, ported from `Sources/OpenUsage/Models`.
//!
//! Nothing here talks to the network, the filesystem, or the UI: a provider produces
//! [`ProviderSnapshot`]s, the display edge formats them ([`format`]), and the machine-facing edges
//! (CLI, loopback HTTP API) serialize them. Keeping the vocabulary in its own crate is what lets the
//! Rust port grow one subsystem at a time.

pub mod account_id;
pub mod descriptor;
pub mod format;
pub mod iso8601;
pub mod metric;
pub mod snapshot;

pub use descriptor::{
    LimitResourceDescriptor, LimitResourceKind, LimitResourceSource, WidgetDescriptor,
};
pub use metric::{
    MetricChartPoint, MetricKind, MetricLine, MetricValue, ProgressFormat, ValueSelection,
};
pub use snapshot::{ErrorCategory, ProviderSnapshot};
