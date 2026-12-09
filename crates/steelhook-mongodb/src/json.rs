use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::Value;

/// Turns MongoDB's extended JSON into plain values, in place:
/// `{"$oid": "..."}` becomes the hex string and `{"$date": ...}` an RFC 3339
/// string with milliseconds (`2026-12-09T11:51:37.000Z`).
///
/// Serde writes `ObjectId` and `bson::DateTime` as extended JSON. Pass this to
/// `AppBuilder::transform_results` so clients get plain strings.
pub fn plain_json(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if map.len() == 1 {
                let replacement = match map.iter().next() {
                    Some((key, Value::String(hex))) if key == "$oid" => Some(Value::String(hex.clone())),
                    Some((key, Value::String(dec))) if key == "$numberDecimal" => Some(Value::String(dec.clone())),
                    Some((key, date)) if key == "$date" => date_string(date).map(Value::String),
                    _ => None,
                };
                if let Some(replacement) = replacement {
                    *value = replacement;
                    return;
                }
            }
            map.values_mut().for_each(plain_json);
        }
        Value::Array(items) => items.iter_mut().for_each(plain_json),
        _ => {}
    }
}

fn date_string(date: &Value) -> Option<String> {
    let millis = match date {
        Value::Object(inner) => inner.get("$numberLong")?.as_str()?.parse::<i64>().ok()?,
        Value::Number(n) => n.as_i64()?,
        Value::String(s) => {
            return Some(
                DateTime::parse_from_rfc3339(s).ok()?.with_timezone(&Utc).to_rfc3339_opts(SecondsFormat::Millis, true),
            );
        }
        _ => return None,
    };
    Some(DateTime::<Utc>::from_timestamp_millis(millis)?.to_rfc3339_opts(SecondsFormat::Millis, true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bson::oid::ObjectId;
    use serde::Serialize;
    use serde_json::json;

    #[derive(Serialize)]
    struct Doc {
        #[serde(rename = "_id")]
        id: ObjectId,
        user_ids: Vec<ObjectId>,
        created_at: bson::DateTime,
        name: String,
        nested: serde_json::Value,
    }

    #[test]
    fn ids_and_dates_become_strings() {
        let id = ObjectId::parse_str("64b7f0c2a1b2c3d4e5f60718").unwrap();
        let doc = Doc {
            id,
            user_ids: vec![id],
            created_at: bson::DateTime::from_millis(1_796_817_097_000),
            name: "Alice".into(),
            nested: json!({ "$oid": "x", "other": 1 }),
        };
        let mut value = serde_json::to_value(&doc).unwrap();
        plain_json(&mut value);
        assert_eq!(
            value,
            json!({
                "_id": "64b7f0c2a1b2c3d4e5f60718",
                "user_ids": ["64b7f0c2a1b2c3d4e5f60718"],
                "created_at": "2026-12-09T11:51:37.000Z",
                "name": "Alice",
                "nested": { "$oid": "x", "other": 1 }
            })
        );
    }

    #[test]
    fn date_forms() {
        for (input, expected) in [
            (json!({ "$date": 0 }), json!("1970-01-01T00:00:00.000Z")),
            (json!({ "$date": "2026-12-09T17:21:37+05:30" }), json!("2026-12-09T11:51:37.000Z")),
            (json!({ "$date": "soon" }), json!({ "$date": "soon" })),
        ] {
            let mut value = input;
            plain_json(&mut value);
            assert_eq!(value, expected);
        }
    }
}
