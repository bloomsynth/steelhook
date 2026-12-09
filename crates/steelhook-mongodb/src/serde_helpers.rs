//! Serde helpers for request bodies.
//!
//! `bson::DateTime` only deserializes from BSON or extended JSON. For a date in
//! a JSON request body (an RFC 3339 string or milliseconds), use
//! `#[serde(deserialize_with = "steelhook_mongodb::serde_helpers::datetime")]`.
//!
//! Strings and milliseconds must fall in the years 0 to 9999 (see
//! [`steelhook::Timestamp`]); others are refused. BSON dates and extended
//! JSON (`{"$date": ...}`) are passed through as they are, whatever their
//! value and even from a request body, so that reading a stored date never
//! fails; a service that must refuse dates outside the range checks the
//! value itself.

use bson::Bson;
use serde::de::{Deserialize, Deserializer, Error};
use steelhook::Timestamp;

/// A `bson::DateTime` from an RFC 3339 string, milliseconds or BSON.
pub fn datetime<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bson::DateTime, D::Error> {
    from_bson(Bson::deserialize(deserializer)?).map_err(D::Error::custom)
}

/// An optional `bson::DateTime`; `null` and a missing field are `None` (with `#[serde(default)]`).
pub fn option_datetime<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<bson::DateTime>, D::Error> {
    match Bson::deserialize(deserializer)? {
        Bson::Null => Ok(None),
        other => from_bson(other).map(Some).map_err(D::Error::custom),
    }
}

fn from_bson(value: Bson) -> Result<bson::DateTime, String> {
    match value {
        Bson::DateTime(dt) => Ok(dt),
        Bson::String(s) => Timestamp::parse_rfc3339(&s)
            .map(|t| bson::DateTime::from_millis(t.as_millis()))
            .ok_or_else(|| format!("invalid date-time `{s}`")),
        Bson::Int64(ms) => from_millis(ms),
        Bson::Int32(ms) => from_millis(ms.into()),
        _ => Err("expected a date-time".to_owned()),
    }
}

fn from_millis(ms: i64) -> Result<bson::DateTime, String> {
    Timestamp::from_millis(ms)
        .map(|t| bson::DateTime::from_millis(t.as_millis()))
        .ok_or_else(|| format!("date-time {ms} is outside the years 0 to 9999"))
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use serde_json::json;

    #[derive(Deserialize)]
    struct Body {
        #[serde(deserialize_with = "super::datetime")]
        at: bson::DateTime,
        #[serde(default, deserialize_with = "super::option_datetime")]
        until: Option<bson::DateTime>,
    }

    #[test]
    fn reads_json_dates() {
        let body: Body = serde_json::from_value(json!({ "at": "2026-12-09T11:51:37.000Z" })).unwrap();
        assert_eq!(body.at.timestamp_millis(), 1_796_817_097_000);
        assert!(body.until.is_none());
        let body: Body = serde_json::from_value(json!({ "at": 5, "until": null })).unwrap();
        assert_eq!(body.at.timestamp_millis(), 5);
        assert!(serde_json::from_value::<Body>(json!({ "at": "tomorrow" })).is_err());
        let body: Body = serde_json::from_value(json!({ "at": "2026-12-09T12:51:37+01:00" })).unwrap();
        assert_eq!(body.at.timestamp_millis(), 1_796_817_097_000, "offsets are applied");
        assert!(serde_json::from_value::<Body>(json!({ "at": "+10000-01-01T00:00:00Z" })).is_err());
        assert!(serde_json::from_value::<Body>(json!({ "at": i64::MAX })).is_err(), "outside the years 0 to 9999");
    }
}
