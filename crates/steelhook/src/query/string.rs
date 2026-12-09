use percent_encoding::percent_decode_str;
use serde_json::{Map, Value};

use crate::error::{Error, Result};

/// Limits for [`parse_query_string_with`].
#[derive(Clone, Copy, Debug)]
pub struct QueryStringLimits {
    /// Most `key=value` pairs read.
    pub max_pairs: usize,
    /// Most bracket segments in one key (`a[b][c]` has 2).
    pub max_depth: usize,
    /// Highest array index accepted in `a[3]=x`.
    pub max_index: usize,
}

impl Default for QueryStringLimits {
    fn default() -> Self {
        Self { max_pairs: 1000, max_depth: 5, max_index: 100 }
    }
}

/// Parses a URL query string in bracket notation into a JSON object whose
/// leaves are strings.
///
/// `a=1&b[c]=2&d[]=3&d[]=4&e[0]=5` becomes
/// `{"a":"1","b":{"c":"2"},"d":["3","4"],"e":["5"]}`. A repeated plain key
/// becomes an array. Keys keep their order.
pub fn parse_query_string(raw: &str) -> Result<Value> {
    parse_query_string_with(raw, QueryStringLimits::default())
}

/// [`parse_query_string`] with explicit limits.
pub fn parse_query_string_with(raw: &str, limits: QueryStringLimits) -> Result<Value> {
    let mut root = Value::Object(Map::new());
    for (n, pair) in raw.split('&').filter(|p| !p.is_empty()).enumerate() {
        if n >= limits.max_pairs {
            return Err(Error::bad_request("Too many query parameters"));
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = decode(key)?;
        let value = decode(value)?;
        let segments = split_key(&key, limits.max_depth)?;
        insert(&mut root, &segments, value, limits)?;
    }
    Ok(root)
}

fn decode(part: &str) -> Result<String> {
    let spaced = part.replace('+', " ");
    percent_decode_str(&spaced)
        .decode_utf8()
        .map(|s| s.into_owned())
        .map_err(|_| Error::bad_request("Query string is not valid UTF-8"))
}

fn split_key(key: &str, max_depth: usize) -> Result<Vec<&str>> {
    let Some(open) = key.find('[') else {
        return Ok(vec![key]);
    };
    if open == 0 || !key.ends_with(']') {
        return Ok(vec![key]);
    }
    let mut segments = vec![&key[..open]];
    let mut rest = &key[open..];
    while !rest.is_empty() {
        let Some(inner) = rest.strip_prefix('[') else {
            return Err(invalid_key(key));
        };
        let close = inner.find(']').ok_or_else(|| invalid_key(key))?;
        segments.push(&inner[..close]);
        rest = &inner[close + 1..];
        if segments.len() - 1 > max_depth {
            return Err(Error::bad_request(format!("Query parameter `{key}` is nested too deeply")));
        }
    }
    Ok(segments)
}

fn invalid_key(key: &str) -> Error {
    Error::bad_request(format!("Invalid query parameter `{key}`"))
}

fn insert(node: &mut Value, segments: &[&str], value: String, limits: QueryStringLimits) -> Result<()> {
    let (head, rest) = segments.split_first().expect("at least one segment");
    let leaf = rest.is_empty();
    match node {
        Value::Object(map) => {
            if leaf {
                match map.get_mut(*head) {
                    None => {
                        map.insert((*head).to_owned(), Value::String(value));
                    }
                    Some(Value::Array(items)) => items.push(Value::String(value)),
                    Some(existing @ Value::String(_)) => {
                        let first = existing.take();
                        *existing = Value::Array(vec![first, Value::String(value)]);
                    }
                    Some(_) => return Err(invalid_key(head)),
                }
                return Ok(());
            }
            let child = map.entry((*head).to_owned()).or_insert_with(|| empty_container(rest[0]));
            if child.is_string() {
                return Err(invalid_key(head));
            }
            insert(child, rest, value, limits)
        }
        Value::Array(items) => {
            let index = if head.is_empty() {
                None
            } else {
                match head.parse::<usize>() {
                    Ok(i) if i <= limits.max_index => Some(i),
                    _ => return Err(invalid_key(head)),
                }
            };
            if leaf {
                items.push(Value::String(value));
                return Ok(());
            }
            let existing = index.filter(|i| *i < items.len());
            let child = match existing {
                Some(i) => &mut items[i],
                None => {
                    items.push(empty_container(rest[0]));
                    items.last_mut().expect("just pushed")
                }
            };
            if child.is_string() {
                return Err(invalid_key(head));
            }
            insert(child, rest, value, limits)
        }
        _ => Err(invalid_key(head)),
    }
}

fn empty_container(next_segment: &str) -> Value {
    if next_segment.is_empty() || next_segment.bytes().all(|b| b.is_ascii_digit()) {
        Value::Array(Vec::new())
    } else {
        Value::Object(Map::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_bracket_notation() {
        let cases = [
            ("", json!({})),
            ("a=1&b=two", json!({ "a": "1", "b": "two" })),
            ("a=1&a=2", json!({ "a": ["1", "2"] })),
            ("name=Jo%20Do+e&x=%26", json!({ "name": "Jo Do e", "x": "&" })),
            (
                "$limit=5&$sort[createdAt]=-1&$sort[name]=1",
                json!({ "$limit": "5", "$sort": { "createdAt": "-1", "name": "1" } }),
            ),
            ("status[$in][]=a&status[$in][]=b", json!({ "status": { "$in": ["a", "b"] } })),
            ("status[$in][0]=a&status[$in][1]=b", json!({ "status": { "$in": ["a", "b"] } })),
            ("$or[0][a]=1&$or[1][b]=2", json!({ "$or": [{ "a": "1" }, { "b": "2" }] })),
            ("$or[0][a]=1&$or[0][b]=2", json!({ "$or": [{ "a": "1", "b": "2" }] })),
            ("age[$gt]=3&age[$lte]=9", json!({ "age": { "$gt": "3", "$lte": "9" } })),
            ("flag", json!({ "flag": "" })),
            ("a%5Bb%5D=1", json!({ "a": { "b": "1" } })),
            ("weird]=1", json!({ "weird]": "1" })),
            ("a[b=1", json!({ "a[b": "1" })),
        ];
        for (raw, expected) in cases {
            assert_eq!(parse_query_string(raw).unwrap(), expected, "{raw}");
        }
    }

    #[test]
    fn keeps_key_order() {
        let parsed = parse_query_string("$sort[z]=1&$sort[a]=1&$sort[m]=1").unwrap();
        let keys: Vec<_> = parsed["$sort"].as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["z", "a", "m"]);
    }

    #[test]
    fn rejects_conflicts_and_abuse() {
        for raw in ["a=1&a[b]=2", "a[b]=1&a=2", "a[0]=1&a[x]=2", "a[1000]=1", "a[b][c][d][e][f][g]=1", "%FF=1"] {
            assert!(parse_query_string(raw).is_err(), "{raw}");
        }
        let many = (0..1001).map(|i| format!("k{i}=1")).collect::<Vec<_>>().join("&");
        assert!(parse_query_string(&many).is_err());
    }
}
