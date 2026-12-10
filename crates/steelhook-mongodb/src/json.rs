use serde_json::Value;
use steelhook::Timestamp;

/// Turns MongoDB's extended JSON into plain values, in place:
///
/// - `{"$oid": "<24 hex digits>"}` becomes the hex string;
/// - `{"$date": ...}` (milliseconds, `{"$numberLong": "..."}` or an RFC 3339
///   string) becomes an RFC 3339 string with milliseconds
///   (`2026-12-09T11:51:37.000Z`), for dates in the years 0 to 9999; other
///   dates are left as they are;
/// - `{"$numberDecimal": "<decimal>"}` becomes the decimal string (digits
///   with an optional sign, point and exponent, or `NaN`, `Infinity`,
///   `-Infinity`).
///
/// Serde writes `ObjectId`, `bson::DateTime` and `Decimal128` as extended
/// JSON. Pass this to `AppBuilder::transform_results` so clients get plain
/// strings.
///
/// Only objects with exactly that one key and a value of that shape are
/// rewritten, so `{"$oid": "x"}` or `{"$oid": "...", "other": 1}` stay. Stored
/// free-form JSON that is exactly one of those shapes is still rewritten: the
/// serialized form can't tell it from a real ObjectId, date or decimal.
pub fn plain_json(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if map.len() == 1 {
                let replacement = match map.iter().next() {
                    Some((key, Value::String(hex))) if key == "$oid" && is_object_id(hex) => {
                        Some(Value::String(hex.clone()))
                    }
                    Some((key, Value::String(dec))) if key == "$numberDecimal" && is_decimal(dec) => {
                        Some(Value::String(dec.clone()))
                    }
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

fn is_object_id(s: &str) -> bool {
    s.len() == 24 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The strings `Decimal128` writes: `[sign] digits [. digits] [e [sign] digits]`
/// (digits on at least one side of the point), `NaN`, `Infinity`, `-Infinity`.
fn is_decimal(s: &str) -> bool {
    if matches!(s, "NaN" | "Infinity" | "-Infinity") {
        return true;
    }
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    fn unsigned(s: &str) -> &str {
        s.strip_prefix(['+', '-']).unwrap_or(s)
    }
    let (mantissa, exponent) = match s.split_once(['e', 'E']) {
        Some((m, e)) => (m, Some(unsigned(e))),
        None => (s, None),
    };
    let (whole, fraction) = unsigned(mantissa).split_once('.').unwrap_or((unsigned(mantissa), ""));
    digits(whole)
        && digits(fraction)
        && !(whole.is_empty() && fraction.is_empty())
        && exponent.is_none_or(|e| !e.is_empty() && digits(e))
}

fn date_string(date: &Value) -> Option<String> {
    let millis = match date {
        Value::Object(inner) if inner.len() == 1 => inner.get("$numberLong")?.as_str()?.parse::<i64>().ok()?,
        Value::Number(n) => n.as_i64()?,
        Value::String(s) => return Some(Timestamp::parse_rfc3339(s)?.to_rfc3339()),
        _ => return None,
    };
    Some(Timestamp::from_millis(millis)?.to_rfc3339())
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
            (json!({ "$date": { "$numberLong": "1796817097000" } }), json!("2026-12-09T11:51:37.000Z")),
            (json!({ "$date": "soon" }), json!({ "$date": "soon" })),
            (json!({ "$date": -62_167_219_200_001_i64 }), json!({ "$date": -62_167_219_200_001_i64 })),
            (json!({ "$date": "+10000-01-01T00:00:00Z" }), json!({ "$date": "+10000-01-01T00:00:00Z" })),
            (json!({ "$date": true }), json!({ "$date": true })),
        ] {
            let mut value = input;
            plain_json(&mut value);
            assert_eq!(value, expected);
        }
    }

    #[test]
    fn object_ids_must_be_24_hex_digits() {
        for (input, expected) in [
            (json!({ "$oid": "64b7f0c2a1b2c3d4e5f60718" }), json!("64b7f0c2a1b2c3d4e5f60718")),
            (json!({ "$oid": "64B7F0C2A1B2C3D4E5F60718" }), json!("64B7F0C2A1B2C3D4E5F60718")),
            (json!({ "$oid": "x" }), json!({ "$oid": "x" })),
            (json!({ "$oid": "64b7f0c2a1b2c3d4e5f6071" }), json!({ "$oid": "64b7f0c2a1b2c3d4e5f6071" })),
            (json!({ "$oid": "64b7f0c2a1b2c3d4e5f6071g" }), json!({ "$oid": "64b7f0c2a1b2c3d4e5f6071g" })),
            (json!({ "$oid": 7 }), json!({ "$oid": 7 })),
        ] {
            let mut value = input;
            plain_json(&mut value);
            assert_eq!(value, expected);
        }
    }

    #[test]
    fn decimals_must_be_numbers() {
        for accepted in
            ["0", "-0", "+1", "1.5", "-1.50", ".5", "5.", "1E+3", "1.5e-10", "-2.5E6", "NaN", "Infinity", "-Infinity"]
        {
            let mut value = json!({ "$numberDecimal": accepted });
            plain_json(&mut value);
            assert_eq!(value, json!(accepted), "{accepted}");
        }
        for refused in ["", "-", ".", "1.2.3", "1e", "1e+", "e5", "abc", "1,5", " 1", "nan", "+Infinity", "0x10"] {
            let mut value = json!({ "$numberDecimal": refused });
            plain_json(&mut value);
            assert_eq!(value, json!({ "$numberDecimal": refused }), "{refused}");
        }
        let real = bson::Decimal128::from_bytes([0; 16]);
        let mut value =
            serde_json::to_value(json!({ "d": bson::to_bson(&real).unwrap().into_relaxed_extjson() })).unwrap();
        plain_json(&mut value);
        assert!(value["d"].is_string(), "a real Decimal128 becomes a string: {value}");
    }
}
