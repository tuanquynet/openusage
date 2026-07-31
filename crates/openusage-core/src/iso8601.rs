//! Timestamp handling, split the same two ways the Swift app splits it.
//!
//! * [`string`] / [`parse`] are the *wire* format — ISO-8601 with milliseconds, what the local HTTP
//!   API and CLI emit, and what providers hand us in JSON (`resets_at`, …). [`parse`] is deliberately
//!   forgiving in exactly the ways `OpenUsageISO8601.normalizeTimestamp` is: a space instead of `T`,
//!   a trailing ` UTC`, a missing zone, any fractional precision.
//! * [`swift_reference_date`] is the *cache* format: seconds since 2001-01-01, which is what
//!   Swift's `JSONEncoder` writes for a `Date` by default. Reading it keeps caches written by the
//!   Swift build loadable by this one.

use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};

/// The wire spelling of an instant: `2026-07-31T09:14:02.517Z`, always UTC, always milliseconds.
pub fn string(date: &DateTime<Utc>) -> String {
    date.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Parses a provider- or config-supplied timestamp, normalizing the shapes seen in the wild.
/// Returns `None` rather than erroring: a bad `resets_at` degrades one row, it does not fail a refresh.
pub fn parse(value: &str) -> Option<DateTime<Utc>> {
    let normalized = normalize(value);
    if normalized.is_empty() {
        return None;
    }

    // Offset-bearing forms first (`Z` or `±HH:MM`), then a bare local-looking stamp, which the Swift
    // formatter also reads as UTC.
    if let Ok(parsed) = DateTime::parse_from_rfc3339(&normalized) {
        return Some(parsed.with_timezone(&Utc));
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(&normalized, format) {
            return Some(Utc.from_utc_datetime(&naive));
        }
    }
    None
}

/// Aligns with the JavaScript plugin's `ctx.util.toIso` normalization (Claude `resets_at`, etc.).
fn normalize(raw: &str) -> String {
    let mut value = raw.trim().to_string();
    if value.is_empty() {
        return value;
    }

    // `2026-07-31 09:14:02` → `2026-07-31T09:14:02`, but only the date/time separator: a ` UTC`
    // suffix is handled below and any other space is left alone so a junk value stays junk.
    if let Some(space) = value.find(' ') {
        let (head, tail) = value.split_at(space);
        if head.len() == 10 && head.as_bytes()[4] == b'-' && head.as_bytes()[7] == b'-' {
            value = format!("{head}T{}", &tail[1..]);
        }
    }
    if let Some(stripped) = value.strip_suffix(" UTC") {
        value = format!("{stripped}Z");
    }
    value
}

/// `Date` as Swift's `JSONEncoder` writes it: a `Double` count of seconds since the reference date.
pub mod swift_reference_date {
    use chrono::{DateTime, TimeZone, Utc};
    use serde::{Deserialize, Deserializer, Serializer};

    /// 2001-01-01T00:00:00Z as a Unix timestamp — Foundation's `timeIntervalSinceReferenceDate` origin.
    const REFERENCE_EPOCH: i64 = 978_307_200;

    pub fn serialize<S: Serializer>(
        date: &DateTime<Utc>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let seconds = date.timestamp_millis() as f64 / 1_000.0 - REFERENCE_EPOCH as f64;
        serializer.serialize_f64(seconds)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<DateTime<Utc>, D::Error> {
        let seconds = f64::deserialize(deserializer)?;
        Ok(from_reference_seconds(seconds))
    }

    pub fn from_reference_seconds(seconds: f64) -> DateTime<Utc> {
        let millis = ((seconds + REFERENCE_EPOCH as f64) * 1_000.0).round() as i64;
        Utc.timestamp_millis_opt(millis)
            .single()
            .unwrap_or_else(Utc::now)
    }

    /// The `Optional<Date>` and `[Date]` spellings of the same encoding, for `#[serde(with = ...)]`.
    pub mod option {
        use super::*;

        pub fn serialize<S: Serializer>(
            date: &Option<DateTime<Utc>>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            match date {
                Some(date) => super::serialize(date, serializer),
                None => serializer.serialize_none(),
            }
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Option<DateTime<Utc>>, D::Error> {
            Ok(Option::<f64>::deserialize(deserializer)?.map(from_reference_seconds))
        }
    }

    pub mod vec {
        use super::*;

        pub fn serialize<S: Serializer>(
            dates: &[DateTime<Utc>],
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            use serde::ser::SerializeSeq;
            let mut seq = serializer.serialize_seq(Some(dates.len()))?;
            for date in dates {
                let seconds = date.timestamp_millis() as f64 / 1_000.0 - REFERENCE_EPOCH as f64;
                seq.serialize_element(&seconds)?;
            }
            seq.end()
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Vec<DateTime<Utc>>, D::Error> {
            Ok(Vec::<f64>::deserialize(deserializer)?
                .into_iter()
                .map(from_reference_seconds)
                .collect())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_with_milliseconds_in_utc() {
        let date = parse("2026-07-31T09:14:02.517Z").unwrap();
        assert_eq!(string(&date), "2026-07-31T09:14:02.517Z");
    }

    #[test]
    fn parses_the_shapes_providers_actually_send() {
        let expected = parse("2026-07-31T09:14:02Z").unwrap();
        assert_eq!(parse("2026-07-31 09:14:02 UTC"), Some(expected));
        assert_eq!(parse("2026-07-31T09:14:02"), Some(expected));
        assert_eq!(parse("2026-07-31T11:14:02+02:00"), Some(expected));
        assert_eq!(parse("  2026-07-31T09:14:02.000Z "), Some(expected));
        assert_eq!(parse("not a date"), None);
        assert_eq!(parse(""), None);
    }

    #[test]
    fn reads_swift_reference_date_doubles() {
        // 0 is the reference date itself; the Swift cache is full of values like this.
        let date = swift_reference_date::from_reference_seconds(0.0);
        assert_eq!(string(&date), "2001-01-01T00:00:00.000Z");
    }
}
