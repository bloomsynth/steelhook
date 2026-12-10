use std::collections::{BTreeMap, HashMap};

use percent_encoding::percent_decode_str;
use serde_json::{Map, Value};

use crate::error::{Error, Result};

/// Limits for [`parse_query_string_with`].
///
/// ```
/// use steelhook::query::QueryStringLimits;
///
/// let limits = QueryStringLimits::default().max_pairs(200).max_index(20);
/// assert_eq!((limits.max_pairs, limits.max_depth, limits.max_index), (200, 5, 20));
/// ```
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct QueryStringLimits {
    /// Most `key=value` pairs read.
    pub max_pairs: usize,
    /// Most bracket segments in one key (`a[b][c]` has 2).
    pub max_depth: usize,
    /// Highest array index accepted in `a[3]=x`.
    pub max_index: usize,
}

impl Default for QueryStringLimits {
    /// 1000 pairs, depth 5, indexes up to 100.
    fn default() -> Self {
        Self { max_pairs: 1000, max_depth: 5, max_index: 100 }
    }
}

impl QueryStringLimits {
    pub fn max_pairs(mut self, pairs: usize) -> Self {
        self.max_pairs = pairs;
        self
    }

    pub fn max_depth(mut self, depth: usize) -> Self {
        self.max_depth = depth;
        self
    }

    pub fn max_index(mut self, index: usize) -> Self {
        self.max_index = index;
        self
    }
}

/// Parses a URL query string in bracket notation into a JSON object whose
/// leaves are strings.
///
/// `a=1&b[c]=2&d[]=3&d[]=4&e[0]=5` becomes
/// `{"a":"1","b":{"c":"2"},"d":["3","4"],"e":["5"]}`. A repeated plain key
/// becomes an array. Keys keep their order.
///
/// Array elements are ordered by index, not by arrival: `a[1]=x&a[0]=y` is
/// `["y","x"]`, and gaps close up (`a[0]=x&a[5]=y` is `["x","y"]`). The same
/// index twice names the same element, so `$or[0][a]=1&$or[0][b]=2` is one
/// branch; a second plain value for the same index is refused. `a[]` and a
/// repeated plain key take the index after the highest one so far, so
/// `a[]=x&a[5]=y&a[]=z` is `["x","y","z"]` and `a[3]=x&a[]=y&a[0]=z` is
/// `["z","x","y"]`.
pub fn parse_query_string(raw: &str) -> Result<Value> {
    parse_query_string_with(raw, QueryStringLimits::default())
}

/// [`parse_query_string`] with explicit limits.
pub fn parse_query_string_with(raw: &str, limits: QueryStringLimits) -> Result<Value> {
    let mut root = Node::Object(Object::default());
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
    Ok(root.into_value())
}

/// The parsed tree before it becomes JSON: arrays keep their elements by
/// index, so they can be put in index order at the end.
enum Node {
    String(String),
    Object(Object),
    Array(BTreeMap<usize, Node>),
}

/// An object that keeps its keys in order.
#[derive(Default)]
struct Object {
    entries: Vec<(String, Node)>,
    index: HashMap<String, usize>,
}

impl Object {
    fn get_mut(&mut self, key: &str) -> Option<&mut Node> {
        self.index.get(key).map(|&i| &mut self.entries[i].1)
    }

    fn get_or_insert(&mut self, key: &str, make: impl FnOnce() -> Node) -> &mut Node {
        let i = match self.index.get(key) {
            Some(&i) => i,
            None => {
                self.entries.push((key.to_owned(), make()));
                self.index.insert(key.to_owned(), self.entries.len() - 1);
                self.entries.len() - 1
            }
        };
        &mut self.entries[i].1
    }
}

impl Node {
    fn is_string(&self) -> bool {
        matches!(self, Node::String(_))
    }

    fn into_value(self) -> Value {
        match self {
            Node::String(s) => Value::String(s),
            Node::Object(object) => {
                Value::Object(object.entries.into_iter().map(|(k, v)| (k, v.into_value())).collect::<Map<_, _>>())
            }
            Node::Array(items) => Value::Array(items.into_values().map(Node::into_value).collect()),
        }
    }
}

/// The index after the highest one so far, for `a[]` and repeated keys.
fn next_index(items: &BTreeMap<usize, Node>, key: &str) -> Result<usize> {
    match items.last_key_value() {
        None => Ok(0),
        Some((last, _)) => last.checked_add(1).ok_or_else(|| invalid_key(key)),
    }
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

fn insert(node: &mut Node, segments: &[&str], value: String, limits: QueryStringLimits) -> Result<()> {
    let (head, rest) = segments.split_first().expect("at least one segment");
    let leaf = rest.is_empty();
    match node {
        Node::Object(object) => {
            if leaf {
                match object.get_mut(head) {
                    None => {
                        object.get_or_insert(head, || Node::String(value));
                    }
                    Some(Node::Array(items)) => {
                        let index = next_index(items, head)?;
                        items.insert(index, Node::String(value));
                    }
                    Some(existing @ Node::String(_)) => {
                        let first = std::mem::replace(existing, Node::Array(BTreeMap::new()));
                        *existing = Node::Array(BTreeMap::from([(0, first), (1, Node::String(value))]));
                    }
                    Some(Node::Object(_)) => return Err(invalid_key(head)),
                }
                return Ok(());
            }
            let child = object.get_or_insert(head, || empty_container(rest[0]));
            if child.is_string() {
                return Err(invalid_key(head));
            }
            insert(child, rest, value, limits)
        }
        Node::Array(items) => {
            let index = if head.is_empty() {
                next_index(items, head)?
            } else {
                match head.parse::<usize>() {
                    Ok(i) if i <= limits.max_index && is_index(head) => i,
                    _ => return Err(invalid_key(head)),
                }
            };
            if leaf {
                if items.contains_key(&index) {
                    return Err(invalid_key(head));
                }
                items.insert(index, Node::String(value));
                return Ok(());
            }
            let child = items.entry(index).or_insert_with(|| empty_container(rest[0]));
            if child.is_string() {
                return Err(invalid_key(head));
            }
            insert(child, rest, value, limits)
        }
        Node::String(_) => Err(invalid_key(head)),
    }
}

/// Digits only: `+1` is an object key, as [`empty_container`] decides.
fn is_index(segment: &str) -> bool {
    !segment.is_empty() && segment.bytes().all(|b| b.is_ascii_digit())
}

fn empty_container(next_segment: &str) -> Node {
    if next_segment.is_empty() || is_index(next_segment) {
        Node::Array(BTreeMap::new())
    } else {
        Node::Object(Object::default())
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
    fn orders_array_elements_by_index() {
        let cases = [
            ("$or[1][a]=1&$or[0][b]=2", json!({ "$or": [{ "b": "2" }, { "a": "1" }] })),
            ("a[1]=x&a[0]=y", json!({ "a": ["y", "x"] })),
            ("$or[0][a]=1&$or[5][b]=2&$or[1][c]=3", json!({ "$or": [{ "a": "1" }, { "c": "3" }, { "b": "2" }] })),
            ("$or[1][a]=1&$or[0][b]=2&$or[1][c]=3", json!({ "$or": [{ "b": "2" }, { "a": "1", "c": "3" }] })),
            ("a[5]=x", json!({ "a": ["x"] })),
            ("a[100]=x&a[0]=y", json!({ "a": ["y", "x"] })),
            // `[]` takes the index after the highest one so far.
            ("a[]=x&a[]=y", json!({ "a": ["x", "y"] })),
            ("a[]=x&a[5]=y&a[]=z", json!({ "a": ["x", "y", "z"] })),
            ("a[3]=x&a[]=y&a[0]=z", json!({ "a": ["z", "x", "y"] })),
            ("$or[][a]=1&$or[0][b]=2&$or[][c]=3", json!({ "$or": [{ "a": "1", "b": "2" }, { "c": "3" }] })),
            ("a=1&a=2&a[0]=3", json!(null)),
            ("a[0]=x&a[0]=y", json!(null)),
            ("a[0]=x&a[%2B1]=y", json!(null)),
        ];
        for (raw, expected) in cases {
            match parse_query_string(raw) {
                Ok(parsed) => assert_eq!(parsed, expected, "{raw}"),
                Err(err) => assert!(expected.is_null(), "{raw}: {err}"),
            }
        }
    }

    #[test]
    fn index_limits_still_apply() {
        let limits = QueryStringLimits::default().max_pairs(3).max_depth(2).max_index(10);
        assert!(parse_query_string_with("a[10]=x", limits).is_ok());
        assert!(parse_query_string_with("a[11]=x", limits).is_err());
        assert!(parse_query_string_with("a[0][b]=x", limits).is_ok());
        assert!(parse_query_string_with("a[0][b][c]=x", limits).is_err());
        assert!(parse_query_string_with("a[]=1&a[]=2&a[]=3&a[]=4", limits).is_err());
        // A huge index takes no more room than a small one.
        let wide = QueryStringLimits::default().max_index(usize::MAX);
        let parsed = parse_query_string_with(&format!("a[{}]=x&a[0]=y", usize::MAX), wide).unwrap();
        assert_eq!(parsed, json!({ "a": ["y", "x"] }));
        assert!(parse_query_string_with(&format!("a[{}]=x&a[]=y", usize::MAX), wide).is_err());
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
