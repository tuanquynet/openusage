//! The single place a number becomes display text (`Support/MetricFormatter.swift`).
//!
//! Every surface — popover rows, the menu-bar strip, hover details, the local API's legacy `text`
//! projection — formats through here, so a value can never read one way in the tray and another in
//! the popover, and there is exactly one definition of "compact" (12.9K / 3.4M / 1.2B).
//!
//! Number rendering is pinned to en_US, as it is in the Swift build: the values are USD-denominated,
//! so they must read identically regardless of the system locale.

use crate::metric::{MetricKind, MetricValue};

/// Three surfaces, three needs:
/// * [`Style::Tray`] — the menu-bar strip: shortest. Whole dollars under $1,000, abbreviated above.
/// * [`Style::Row`] — the popover row: abbreviated like the tray, but money keeps cents ("$40.76").
/// * [`Style::Full`] — tooltips and bounded headlines: every digit, grouped ("$2,059.07").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Style {
    Tray,
    Row,
    Full,
}

/// A bare number in the given kind and style (no unit label).
pub fn number(value: f64, kind: MetricKind, style: Style) -> String {
    match kind {
        // Percent is a bounded 0...100 domain, so clamp defensively: a bad sample (a provider
        // reporting negative or >100 utilization) can never print "-5%" or "105%" on any surface that
        // formats through here. Over-limit is conveyed by the meter's spent state and color.
        MetricKind::Percent => format!("{}%", clamp_percent(value).round() as i64),

        MetricKind::Dollars => {
            // Tray and row abbreviate four figures and up ("$1.2M", "$2.1K") so neither carries
            // "$2,059.07"; the full form (tooltips/headlines) always keeps grouped cents.
            if value.abs() >= 1000.0 && style != Style::Full {
                return signed_dollars(value, compact(value.abs()));
            }
            match style {
                // Shortest below $1k: whole dollars ("$130").
                Style::Tray => signed_dollars(value, grouped(value.abs(), 0, 0)),
                // Full cents below $1k; the row's token-count neighbor stays readable.
                Style::Row | Style::Full => currency(value, 2),
            }
        }

        MetricKind::Count => {
            // Tray and row abbreviate at the thousands (token counts run into the billions); the full
            // form keeps every digit for the tooltip. Below 1,000 keeps up to one decimal either way,
            // so a fractional balance (e.g. 820.6) survives.
            if style != Style::Full && value.abs() >= 1000.0 {
                let magnitude = compact(value.abs());
                return if value < 0.0 {
                    format!("-{magnitude}")
                } else {
                    magnitude
                };
            }
            let magnitude = grouped(value.abs(), 0, 1);
            if value < 0.0 {
                format!("-{magnitude}")
            } else {
                magnitude
            }
        }
    }
}

/// A value with its unit label appended, e.g. "772 credits". Token, dollar, and percent values carry
/// no label and render bare ("56.9M", "$4.08", "95%") — those rows show no unit, by design.
pub fn string(value: &MetricValue, style: Style) -> String {
    let text = number(value.number, value.kind, style);
    match value.label.as_deref() {
        Some(label) if !label.is_empty() => format!("{text} {label}"),
        _ => text,
    }
}

/// Dollars per million tokens for legends and tooltips — dollar formatting plus a fixed `/MTok`
/// suffix so those one-line surfaces never drift.
pub fn cost_per_mtok(value: f64, style: Style) -> String {
    format!("{}/MTok", number(value, MetricKind::Dollars, style))
}

/// USD with a fixed number of fraction digits, grouped: `$2,059.07`, `-$5.00`.
pub fn currency(amount: f64, fraction_digits: usize) -> String {
    let magnitude = grouped(amount.abs(), fraction_digits, fraction_digits);
    signed_dollars(amount, magnitude)
}

fn signed_dollars(value: f64, magnitude: String) -> String {
    if value < 0.0 {
        format!("-${magnitude}")
    } else {
        format!("${magnitude}")
    }
}

/// Percent inputs are clamped to the 0...100 domain (and NaN/∞ to 0), like `ProviderParse`.
pub fn clamp_percent(value: f64) -> f64 {
    if !value.is_finite() {
        return 0.0;
    }
    value.clamp(0.0, 100.0)
}

/// The one definition of "compact": scaled to K/M/B/T with up to one fraction digit and no trailing
/// zero — Foundation's `.notation(.compactName).precision(.fractionLength(0...1))`.
fn compact(magnitude: f64) -> String {
    const UNITS: [(f64, &str); 4] = [(1e12, "T"), (1e9, "B"), (1e6, "M"), (1e3, "K")];
    for (scale, suffix) in UNITS {
        if magnitude >= scale {
            return format!("{}{suffix}", trimmed(magnitude / scale, 1));
        }
    }
    trimmed(magnitude, 1)
}

/// A non-negative magnitude with thousands separators and `min...max` fraction digits, trailing
/// zeros dropped above the minimum.
fn grouped(magnitude: f64, min_fraction: usize, max_fraction: usize) -> String {
    let rendered = format!("{magnitude:.max_fraction$}");
    let (whole, fraction) = match rendered.split_once('.') {
        Some((whole, fraction)) => (whole, fraction.trim_end_matches('0')),
        None => (rendered.as_str(), ""),
    };

    let mut grouped_whole = String::with_capacity(whole.len() + whole.len() / 3);
    for (index, digit) in whole.chars().enumerate() {
        if index > 0 && (whole.len() - index) % 3 == 0 {
            grouped_whole.push(',');
        }
        grouped_whole.push(digit);
    }

    let fraction = pad_fraction(fraction, min_fraction);
    if fraction.is_empty() {
        grouped_whole
    } else {
        format!("{grouped_whole}.{fraction}")
    }
}

/// A magnitude with up to `max_fraction` digits and no trailing zeros, ungrouped (used for the
/// already-small compact mantissa).
fn trimmed(magnitude: f64, max_fraction: usize) -> String {
    let rendered = format!("{magnitude:.max_fraction$}");
    match rendered.split_once('.') {
        Some((whole, fraction)) => {
            let fraction = fraction.trim_end_matches('0');
            if fraction.is_empty() {
                whole.to_string()
            } else {
                format!("{whole}.{fraction}")
            }
        }
        None => rendered,
    }
}

fn pad_fraction(fraction: &str, min_fraction: usize) -> String {
    if fraction.len() >= min_fraction {
        return fraction.to_string();
    }
    let mut padded = fraction.to_string();
    while padded.len() < min_fraction {
        padded.push('0');
    }
    padded
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metric::MetricKind::{Count, Dollars, Percent};

    #[test]
    fn percent_is_clamped_and_whole() {
        assert_eq!(number(42.4, Percent, Style::Row), "42%");
        assert_eq!(number(42.6, Percent, Style::Row), "43%");
        assert_eq!(number(105.0, Percent, Style::Tray), "100%");
        assert_eq!(number(-5.0, Percent, Style::Full), "0%");
        assert_eq!(number(f64::NAN, Percent, Style::Full), "0%");
    }

    #[test]
    fn dollars_abbreviate_from_four_figures_except_in_full() {
        assert_eq!(number(130.4, Dollars, Style::Tray), "$130");
        assert_eq!(number(40.76, Dollars, Style::Row), "$40.76");
        assert_eq!(number(2059.07, Dollars, Style::Tray), "$2.1K");
        assert_eq!(number(2059.07, Dollars, Style::Full), "$2,059.07");
        assert_eq!(number(-5.0, Dollars, Style::Full), "-$5.00");
        assert_eq!(number(1_200_000.0, Dollars, Style::Row), "$1.2M");
    }

    #[test]
    fn counts_abbreviate_at_the_thousands_and_keep_a_fraction_below() {
        assert_eq!(number(12_900.0, Count, Style::Tray), "12.9K");
        assert_eq!(number(3_400_000.0, Count, Style::Row), "3.4M");
        assert_eq!(number(1_200_000_000.0, Count, Style::Tray), "1.2B");
        assert_eq!(number(1_000.0, Count, Style::Tray), "1K");
        assert_eq!(number(820.6, Count, Style::Row), "820.6");
        assert_eq!(number(56_904_995.0, Count, Style::Full), "56,904,995");
    }

    #[test]
    fn a_unit_label_is_appended_only_when_present() {
        let bare = MetricValue::new(56_900_000.0, Count);
        assert_eq!(string(&bare, Style::Tray), "56.9M");
        let credits = MetricValue::labeled(772.0, Count, "credits");
        assert_eq!(string(&credits, Style::Row), "772 credits");
        assert_eq!(cost_per_mtok(1.37, Style::Row), "$1.37/MTok");
    }
}
