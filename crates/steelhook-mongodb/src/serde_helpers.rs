//! Serde helpers for request bodies.
//!
//! `bson::DateTime` only deserializes from BSON or extended JSON. For a date in
//! a JSON request body (an RFC 3339 string or milliseconds), use
//! `#[serde(deserialize_with = "steelhook_mongodb::serde_helpers::datetime")]`.

use bson::Bson;
use serde::de::{Deserialize, Deserializer, Error};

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
        Bson::String(s) => chrono::DateTime::parse_from_rfc3339(&s)
            .map(|dt| bson::DateTime::from_millis(dt.timestamp_millis()))
            .map_err(|_| format!("invalid date-time `{s}`")),
        Bson::Int64(ms) => Ok(bson::DateTime::from_millis(ms)),
        Bson::Int32(ms) => Ok(bson::DateTime::from_millis(ms.into())),
        _ => Err("expected a date-time".to_owned()),
    }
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
    }
}
