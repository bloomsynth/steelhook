use serde_json::{Map, Value};

use crate::error::{Error, Result};
use crate::timestamp::Timestamp;

/// The type of a field a list query may use. URL values arrive as strings and
/// are converted to this type, so a query can't compare a number field with a
/// string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FieldType {
    String,
    Integer,
    Number,
    Boolean,
    /// A record id. Kept as a string here; the database helpers convert it
    /// (for MongoDB, to an `ObjectId`).
    Id,
    /// An RFC 3339 date-time with any offset, or milliseconds since the Unix
    /// epoch, read as a [`Timestamp`]. In a URL the `+` of an offset must be
    /// sent as `%2B`: a bare `+` is a space in a query string, and the value
    /// is then refused with `400`.
    DateTime,
}

/// What one field may be used for.
#[derive(Clone, Debug)]
struct Grant {
    name: String,
    /// The type, for fields that may be filtered on.
    filter: Option<FieldType>,
    sort: bool,
    select: bool,
}

/// What a service lets clients filter, sort and select on, and its page sizes.
///
/// Anything not declared here is refused with `400 Bad Request`. Each use is
/// granted on its own: [`QuerySpec::field`] for filtering and sorting,
/// [`QuerySpec::filterable`] and [`QuerySpec::sortable`] for one of them, and
/// [`QuerySpec::selectable`] for `$select`.
///
/// Build a spec once, in the service's constructor or a `LazyLock`, not on
/// every request:
///
/// ```
/// use std::sync::LazyLock;
/// use steelhook::{FieldType, QuerySpec};
///
/// static SPEC: LazyLock<QuerySpec> = LazyLock::new(|| {
///     QuerySpec::new()
///         .field("createdAt", FieldType::DateTime)
///         .filterable("ownerId", FieldType::Id)
///         .sortable("title")
///         .selectable(["title", "createdAt"])
///         .max_limit(50)
/// });
/// ```
#[derive(Clone, Debug)]
pub struct QuerySpec {
    fields: Vec<Grant>,
    extras: Vec<String>,
    default_limit: u64,
    max_limit: u64,
    max_skip: u64,
    max_nesting: usize,
    count_total: bool,
}

impl Default for QuerySpec {
    fn default() -> Self {
        Self::new()
    }
}

impl QuerySpec {
    /// No fields, pages of 10, at most 50, `$skip` up to 10 000, totals
    /// counted.
    pub fn new() -> Self {
        Self {
            fields: Vec::new(),
            extras: Vec::new(),
            default_limit: 10,
            max_limit: 50,
            max_skip: 10_000,
            max_nesting: 3,
            count_total: true,
        }
    }

    /// A field clients may filter and sort on. Dotted paths such as
    /// `profile.country` are allowed.
    pub fn field(self, name: impl Into<String>, ty: FieldType) -> Self {
        self.grant(name.into(), |g| {
            g.set_type(ty);
            g.sort = true;
        })
    }

    /// A field clients may filter on but not sort on.
    pub fn filterable(self, name: impl Into<String>, ty: FieldType) -> Self {
        self.grant(name.into(), |g| g.set_type(ty))
    }

    /// A field clients may sort on but not filter on.
    pub fn sortable(self, name: impl Into<String>) -> Self {
        self.grant(name.into(), |g| g.sort = true)
    }

    /// Fields clients may name in `$select`. Without any, `$select` is
    /// refused: partial results only work with an item type whose fields are
    /// optional.
    pub fn selectable<N: Into<String>>(mut self, names: impl IntoIterator<Item = N>) -> Self {
        for name in names {
            self = self.grant(name.into(), |g| g.select = true);
        }
        self
    }

    /// A plain parameter the service reads itself (for example `search`),
    /// passed through in [`ListQuery::extra`] without being a filter.
    pub fn extra(mut self, name: impl Into<String>) -> Self {
        self.extras.push(name.into());
        self
    }

    /// Page size when the query has no `$limit`.
    pub fn default_limit(mut self, limit: u64) -> Self {
        self.default_limit = limit;
        self
    }

    /// Largest page; a larger `$limit` is lowered to it.
    pub fn max_limit(mut self, limit: u64) -> Self {
        self.max_limit = limit;
        self
    }

    /// Largest `$skip` (default 10 000). A larger one is refused with `400`
    /// rather than lowered, which would answer with the wrong page.
    pub fn max_skip(mut self, skip: u64) -> Self {
        self.max_skip = skip;
        self
    }

    /// How deeply `$or` and `$and` may nest.
    pub fn max_nesting(mut self, depth: usize) -> Self {
        self.max_nesting = depth;
        self
    }

    /// Whether list pages carry a total (default `true`). Passed on in
    /// [`ListQuery::count_total`], so a database helper can skip the count.
    pub fn count_total(mut self, count: bool) -> Self {
        self.count_total = count;
        self
    }

    /// The type of a field clients may filter on.
    pub fn field_type(&self, name: &str) -> Option<FieldType> {
        self.find(name).and_then(|g| g.filter)
    }

    fn grant(mut self, name: String, f: impl FnOnce(&mut Grant)) -> Self {
        let index = match self.fields.iter().position(|g| g.name == name) {
            Some(index) => index,
            None => {
                self.fields.push(Grant { name, filter: None, sort: false, select: false });
                self.fields.len() - 1
            }
        };
        f(&mut self.fields[index]);
        self
    }

    fn find(&self, name: &str) -> Option<&Grant> {
        self.fields.iter().find(|g| g.name == name)
    }

    fn filter_type(&self, name: &str) -> Result<FieldType> {
        self.field_type(name).ok_or_else(|| Error::bad_request(format!("Field `{name}` can't be used in a query")))
    }

    fn require_sort(&self, name: &str) -> Result<()> {
        match self.find(name) {
            Some(g) if g.sort => Ok(()),
            _ => Err(Error::bad_request(format!("Field `{name}` can't be used to sort"))),
        }
    }

    fn require_select(&self, name: &str) -> Result<()> {
        match self.find(name) {
            Some(g) if g.select => Ok(()),
            _ => Err(Error::bad_request(format!("Field `{name}` can't be selected"))),
        }
    }
}

impl Grant {
    fn set_type(&mut self, ty: FieldType) {
        assert!(self.filter.is_none_or(|t| t == ty), "query field `{}` is declared with two types", self.name);
        self.filter = Some(ty);
    }
}

/// A comparison operator.
///
/// More may be added, so a `match` on it needs a wildcard arm. Code that turns
/// filters into database queries should refuse an operator it doesn't know,
/// never skip it.
///
/// ```compile_fail
/// use steelhook::Op;
///
/// fn name(op: Op) -> &'static str {
///     match op {
///         Op::Eq => "eq",
///         Op::Ne => "ne",
///         Op::Lt => "lt",
///         Op::Lte => "lte",
///         Op::Gt => "gt",
///         Op::Gte => "gte",
///         Op::In => "in",
///         Op::Nin => "nin",
///     }
/// }
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Op {
    Eq,
    Ne,
    Lt,
    Lte,
    Gt,
    Gte,
    In,
    Nin,
}

impl Op {
    fn parse(key: &str) -> Option<Op> {
        Some(match key {
            "$ne" => Op::Ne,
            "$lt" => Op::Lt,
            "$lte" => Op::Lte,
            "$gt" => Op::Gt,
            "$gte" => Op::Gte,
            "$in" => Op::In,
            "$nin" => Op::Nin,
            _ => return None,
        })
    }
}

/// A typed value from a query.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum QueryValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    Id(String),
    DateTime(Timestamp),
    /// The values of `$in` and `$nin`.
    List(Vec<QueryValue>),
}

/// A filter tree. The top level of a query is an `And`.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Filter {
    And(Vec<Filter>),
    Or(Vec<Filter>),
    Condition { field: String, op: Op, value: QueryValue },
}

impl Filter {
    /// True for a filter that matches everything.
    pub fn is_empty(&self) -> bool {
        matches!(self, Filter::And(items) if items.is_empty())
    }
}

/// One sort key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sort {
    pub field: String,
    pub descending: bool,
}

/// A validated list query: filters, sort, page and selected fields, plus the
/// server's scope.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ListQuery {
    /// The client's filter.
    pub filter: Filter,
    /// Server-made restrictions from [`Params::restrict`](crate::Params::restrict),
    /// ANDed with `filter`. Empty from [`ListQuery::parse`]; filled by
    /// [`Params::list_query`](crate::Params::list_query).
    pub scope: Vec<Filter>,
    pub sort: Vec<Sort>,
    /// Page size, never above the spec's maximum. `0` asks for the total only.
    pub limit: u64,
    pub skip: u64,
    /// Fields to return, if the client named some.
    pub select: Option<Vec<String>>,
    /// The spec's extra parameters, as sent.
    pub extra: Map<String, Value>,
    /// Whether the page should carry a total; see [`QuerySpec::count_total`].
    pub count_total: bool,
}

impl ListQuery {
    /// Parses a raw query (from the URL or from JSON) against `spec`.
    ///
    /// Understands `$limit`, `$skip`, `$sort`, `$select`, `$or`, `$and`, and per
    /// field a value (equality) or an object of `$ne`, `$lt`, `$lte`, `$gt`,
    /// `$gte`, `$in` and `$nin`.
    pub fn parse(raw: &Value, spec: &QuerySpec) -> Result<Self> {
        let empty = Map::new();
        let map = match raw {
            Value::Object(map) => map,
            Value::Null => &empty,
            _ => return Err(Error::bad_request("Query must be an object")),
        };
        let mut query = ListQuery {
            filter: Filter::And(Vec::new()),
            scope: Vec::new(),
            count_total: spec.count_total,
            sort: Vec::new(),
            limit: spec.default_limit.min(spec.max_limit),
            skip: 0,
            select: None,
            extra: Map::new(),
        };
        let mut conditions = Vec::new();
        for (key, value) in map {
            match key.as_str() {
                "$limit" => query.limit = parse_count(key, value)?.min(spec.max_limit),
                "$skip" => {
                    query.skip = parse_count(key, value)?;
                    if query.skip > spec.max_skip {
                        return Err(Error::bad_request(format!("`$skip` can't be more than {}", spec.max_skip)));
                    }
                }
                "$sort" => query.sort = parse_sort(value, spec)?,
                "$select" => query.select = Some(parse_select(value, spec)?),
                _ if spec.extras.iter().any(|e| e == key) => {
                    query.extra.insert(key.clone(), value.clone());
                }
                _ => conditions.extend(parse_entry(key, value, spec, 0)?),
            }
        }
        query.filter = Filter::And(conditions);
        Ok(query)
    }

    /// The scope and the client's filter together: what a service that
    /// filters by itself (without a database helper) must match.
    pub fn scoped_filter(&self) -> Filter {
        if self.scope.is_empty() {
            return self.filter.clone();
        }
        let mut all = self.scope.clone();
        all.push(self.filter.clone());
        Filter::And(all)
    }
}

fn parse_entry(key: &str, value: &Value, spec: &QuerySpec, depth: usize) -> Result<Vec<Filter>> {
    match key {
        "$or" | "$and" => {
            if depth >= spec.max_nesting {
                return Err(Error::bad_request(format!("`{key}` is nested too deeply")));
            }
            let branches = as_list(value)
                .iter()
                .map(|branch| parse_branch(branch, spec, depth + 1))
                .collect::<Result<Vec<_>>>()?;
            if branches.is_empty() {
                return Err(Error::bad_request(format!("`{key}` needs at least one condition")));
            }
            Ok(vec![if key == "$or" { Filter::Or(branches) } else { Filter::And(branches) }])
        }
        _ if key.starts_with('$') => Err(Error::bad_request(format!("Invalid query parameter `{key}`"))),
        field => {
            let ty = spec.filter_type(field)?;
            match value {
                Value::Object(ops) => ops
                    .iter()
                    .map(|(op_key, operand)| {
                        let op = Op::parse(op_key).ok_or_else(|| {
                            Error::bad_request(format!("Invalid query operator `{op_key}` on `{field}`"))
                        })?;
                        let value = match op {
                            Op::In | Op::Nin => QueryValue::List(
                                as_list(operand).iter().map(|v| coerce(field, ty, v)).collect::<Result<_>>()?,
                            ),
                            _ => coerce(field, ty, operand)?,
                        };
                        Ok(Filter::Condition { field: field.to_owned(), op, value })
                    })
                    .collect(),
                _ => Ok(vec![Filter::Condition {
                    field: field.to_owned(),
                    op: Op::Eq,
                    value: coerce(field, ty, value)?,
                }]),
            }
        }
    }
}

fn parse_branch(branch: &Value, spec: &QuerySpec, depth: usize) -> Result<Filter> {
    let Value::Object(map) = branch else {
        return Err(Error::bad_request("`$or` and `$and` take a list of objects"));
    };
    let mut conditions = Vec::new();
    for (key, value) in map {
        conditions.extend(parse_entry(key, value, spec, depth)?);
    }
    Ok(match conditions.len() {
        1 => conditions.pop().expect("one condition"),
        _ => Filter::And(conditions),
    })
}

/// A list sent as an array, as an object with index keys (in index order), or
/// as one value.
fn as_list(value: &Value) -> Vec<&Value> {
    match value {
        Value::Array(items) => items.iter().collect(),
        Value::Object(map) => {
            let indexed: Option<Vec<(usize, &Value)>> =
                map.iter().map(|(k, v)| k.parse::<usize>().ok().map(|i| (i, v))).collect();
            match indexed {
                Some(mut items) => {
                    items.sort_by_key(|(i, _)| *i);
                    items.into_iter().map(|(_, v)| v).collect()
                }
                None => vec![value],
            }
        }
        other => vec![other],
    }
}

fn parse_count(key: &str, value: &Value) -> Result<u64> {
    let parsed = match value {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    };
    parsed.ok_or_else(|| Error::bad_request(format!("`{key}` must be a whole number")))
}

fn parse_sort(value: &Value, spec: &QuerySpec) -> Result<Vec<Sort>> {
    let Value::Object(map) = value else {
        return Err(Error::bad_request("`$sort` must be an object of fields"));
    };
    map.iter()
        .map(|(field, direction)| {
            spec.require_sort(field)?;
            let descending = match direction {
                Value::Number(n) if n.as_i64() == Some(1) => false,
                Value::Number(n) if n.as_i64() == Some(-1) => true,
                Value::String(s) if matches!(s.as_str(), "1" | "asc" | "ascending") => false,
                Value::String(s) if matches!(s.as_str(), "-1" | "desc" | "descending") => true,
                _ => return Err(Error::bad_request(format!("Sort direction for `{field}` must be 1 or -1"))),
            };
            Ok(Sort { field: field.clone(), descending })
        })
        .collect()
}

fn parse_select(value: &Value, spec: &QuerySpec) -> Result<Vec<String>> {
    as_list(value)
        .into_iter()
        .map(|v| {
            let field = v.as_str().ok_or_else(|| Error::bad_request("`$select` takes field names"))?;
            spec.require_select(field)?;
            Ok(field.to_owned())
        })
        .collect()
}

fn coerce(field: &str, ty: FieldType, value: &Value) -> Result<QueryValue> {
    let invalid = || Error::bad_request(format!("Invalid value for `{field}`"));
    if value.is_null() || (ty != FieldType::String && value.as_str() == Some("null")) {
        return Ok(QueryValue::Null);
    }
    Ok(match (ty, value) {
        (FieldType::String, Value::String(s)) => QueryValue::String(s.clone()),
        (FieldType::String, Value::Number(n)) => QueryValue::String(n.to_string()),
        (FieldType::String, Value::Bool(b)) => QueryValue::String(b.to_string()),
        (FieldType::Id, Value::String(s)) if !s.is_empty() => QueryValue::Id(s.clone()),
        (FieldType::Id, Value::Number(n)) => QueryValue::Id(n.to_string()),
        (FieldType::Integer, Value::Number(n)) => QueryValue::Int(n.as_i64().ok_or_else(invalid)?),
        (FieldType::Integer, Value::String(s)) => QueryValue::Int(s.trim().parse().map_err(|_| invalid())?),
        (FieldType::Number, Value::Number(n)) => match n.as_i64() {
            Some(i) => QueryValue::Int(i),
            None => QueryValue::Float(n.as_f64().ok_or_else(invalid)?),
        },
        (FieldType::Number, Value::String(s)) => match s.trim().parse::<i64>() {
            Ok(i) => QueryValue::Int(i),
            Err(_) => {
                let f: f64 = s.trim().parse().map_err(|_| invalid())?;
                if !f.is_finite() {
                    return Err(invalid());
                }
                QueryValue::Float(f)
            }
        },
        (FieldType::Boolean, Value::Bool(b)) => QueryValue::Bool(*b),
        (FieldType::Boolean, Value::String(s)) => match s.as_str() {
            "true" | "1" => QueryValue::Bool(true),
            "false" | "0" => QueryValue::Bool(false),
            _ => return Err(invalid()),
        },
        (FieldType::DateTime, Value::String(s)) => match Timestamp::parse_rfc3339(s) {
            Some(t) => QueryValue::DateTime(t),
            None => {
                let ms: i64 = s.trim().parse().map_err(|_| invalid())?;
                QueryValue::DateTime(Timestamp::from_millis(ms).ok_or_else(invalid)?)
            }
        },
        (FieldType::DateTime, Value::Number(n)) => {
            QueryValue::DateTime(Timestamp::from_millis(n.as_i64().ok_or_else(invalid)?).ok_or_else(invalid)?)
        }
        _ => return Err(invalid()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::parse_query_string;
    use serde_json::json;

    fn spec() -> QuerySpec {
        QuerySpec::new()
            .field("status", FieldType::String)
            .field("age", FieldType::Integer)
            .field("score", FieldType::Number)
            .field("active", FieldType::Boolean)
            .field("userId", FieldType::Id)
            .field("createdAt", FieldType::DateTime)
            .selectable(["status"])
            .extra("search")
            .max_limit(50)
    }

    fn cond(field: &str, op: Op, value: QueryValue) -> Filter {
        Filter::Condition { field: field.into(), op, value }
    }

    fn url(raw: &str) -> Result<ListQuery> {
        ListQuery::parse(&parse_query_string(raw).unwrap(), &spec())
    }

    #[test]
    fn defaults() {
        let q = url("").unwrap();
        assert_eq!((q.limit, q.skip, q.filter.is_empty(), q.select), (10, 0, true, None));
    }

    #[test]
    fn page_and_sort() {
        let q = url("$limit=500&$skip=20&$sort[createdAt]=-1&$sort[age]=1&$select[]=status").unwrap();
        assert_eq!(q.limit, 50, "clamped to the maximum");
        assert_eq!(q.skip, 20);
        assert_eq!(
            q.sort,
            [Sort { field: "createdAt".into(), descending: true }, Sort { field: "age".into(), descending: false }]
        );
        assert_eq!(q.select, Some(vec!["status".into()]));
        assert_eq!(url("$limit=0").unwrap().limit, 0);
    }

    #[test]
    fn typed_conditions_from_the_url() {
        let q = url("status=open&age[$gte]=18&age[$lt]=65&active=true&userId[$in][]=a1&userId[$in][]=b2&score=1.5")
            .unwrap();
        assert_eq!(
            q.filter,
            Filter::And(vec![
                cond("status", Op::Eq, QueryValue::String("open".into())),
                cond("age", Op::Gte, QueryValue::Int(18)),
                cond("age", Op::Lt, QueryValue::Int(65)),
                cond("active", Op::Eq, QueryValue::Bool(true)),
                cond(
                    "userId",
                    Op::In,
                    QueryValue::List(vec![QueryValue::Id("a1".into()), QueryValue::Id("b2".into())])
                ),
                cond("score", Op::Eq, QueryValue::Float(1.5)),
            ])
        );
    }

    #[test]
    fn json_queries_and_dates() {
        let q = ListQuery::parse(
            &json!({ "createdAt": { "$gt": "2026-12-01T00:00:00Z", "$lt": 1796817330000_i64 }, "age": null, "$limit": 5 }),
            &spec(),
        )
        .unwrap();
        let Filter::And(items) = &q.filter else { panic!() };
        assert!(
            matches!(&items[0], Filter::Condition { op: Op::Gt, value: QueryValue::DateTime(d), .. } if d.to_rfc3339() == "2026-12-01T00:00:00.000Z")
        );
        assert!(matches!(&items[1], Filter::Condition { op: Op::Lt, value: QueryValue::DateTime(_), .. }));
        assert_eq!(items[2], cond("age", Op::Eq, QueryValue::Null));
        assert_eq!(q.limit, 5);
    }

    #[test]
    fn or_branches_and_extras() {
        let q = url("$or[0][status]=open&$or[1][age][$gt]=3&$or[1][active]=false&search=milk").unwrap();
        assert_eq!(
            q.filter,
            Filter::And(vec![Filter::Or(vec![
                cond("status", Op::Eq, QueryValue::String("open".into())),
                Filter::And(vec![
                    cond("age", Op::Gt, QueryValue::Int(3)),
                    cond("active", Op::Eq, QueryValue::Bool(false))
                ]),
            ])])
        );
        assert_eq!(q.extra.get("search"), Some(&json!("milk")));
    }

    #[test]
    fn index_keyed_objects_are_lists_in_index_order() {
        let q = ListQuery::parse(
            &json!({ "$or": { "1": { "status": "open" }, "0": { "age": 1 } }, "age": { "$in": { "1": 5, "0": 4 } } }),
            &spec(),
        )
        .unwrap();
        assert_eq!(
            q.filter,
            Filter::And(vec![
                Filter::Or(vec![
                    cond("age", Op::Eq, QueryValue::Int(1)),
                    cond("status", Op::Eq, QueryValue::String("open".into())),
                ]),
                cond("age", Op::In, QueryValue::List(vec![QueryValue::Int(4), QueryValue::Int(5)])),
            ])
        );
    }

    #[test]
    fn url_or_branches_follow_their_indexes() {
        let q = url("$or[1][status]=open&$or[0][age]=1").unwrap();
        assert_eq!(
            q.filter,
            Filter::And(vec![Filter::Or(vec![
                cond("age", Op::Eq, QueryValue::Int(1)),
                cond("status", Op::Eq, QueryValue::String("open".into())),
            ])])
        );
    }

    #[test]
    fn grants_are_separate() {
        let spec = QuerySpec::new()
            .field("both", FieldType::Integer)
            .filterable("filterOnly", FieldType::Integer)
            .sortable("sortOnly")
            .selectable(["both", "pick"]);
        let parse = |raw: &str| ListQuery::parse(&parse_query_string(raw).unwrap(), &spec);
        for ok in ["both=1&$sort[both]=1", "filterOnly[$gt]=2", "$sort[sortOnly]=-1", "$select[]=both&$select[]=pick"] {
            assert!(parse(ok).is_ok(), "{ok}");
        }
        for (bad, message) in [
            ("sortOnly=1", "Field `sortOnly` can't be used in a query"),
            ("$or[0][sortOnly]=1", "Field `sortOnly` can't be used in a query"),
            ("$sort[filterOnly]=1", "Field `filterOnly` can't be used to sort"),
            ("$sort[pick]=1", "Field `pick` can't be used to sort"),
            ("pick=1", "Field `pick` can't be used in a query"),
            ("$select[]=filterOnly", "Field `filterOnly` can't be selected"),
            ("$select[]=sortOnly", "Field `sortOnly` can't be selected"),
        ] {
            let err = parse(bad).expect_err(bad);
            assert_eq!((err.status().as_u16(), err.message()), (400, message), "{bad}");
        }
        assert_eq!(spec.field_type("filterOnly"), Some(FieldType::Integer));
        assert_eq!(spec.field_type("sortOnly"), None);

        let no_select = QuerySpec::new().field("a", FieldType::String);
        assert!(
            ListQuery::parse(&json!({ "$select": ["a"] }), &no_select).is_err(),
            "nothing is selectable by default"
        );
    }

    #[test]
    #[should_panic(expected = "declared with two types")]
    fn a_field_has_one_type() {
        let _ = QuerySpec::new().field("a", FieldType::String).filterable("a", FieldType::Integer);
    }

    #[test]
    fn skip_is_capped_and_total_is_optional() {
        assert_eq!(url("$skip=10000").unwrap().skip, 10_000);
        let err = url("$skip=10001").unwrap_err();
        assert_eq!((err.status().as_u16(), err.message()), (400, "`$skip` can't be more than 10000"));
        assert_eq!(url("$skip=18446744073709551615").unwrap_err().status(), 400);
        let spec = QuerySpec::new().max_skip(5).count_total(false);
        assert!(ListQuery::parse(&json!({ "$skip": 6 }), &spec).is_err());
        let q = ListQuery::parse(&json!({ "$skip": 5 }), &spec).unwrap();
        assert_eq!((q.skip, q.count_total), (5, false));
        assert!(url("").unwrap().count_total);
    }

    #[test]
    fn date_values() {
        let date = |raw: &str| ListQuery::parse(&json!({ "createdAt": raw }), &spec());
        let millis = |raw: &str| match date(raw).unwrap().filter {
            Filter::And(items) => match &items[0] {
                Filter::Condition { value: QueryValue::DateTime(t), .. } => t.as_millis(),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        };
        assert_eq!(millis("2026-12-09T12:51:37.250+01:00"), 1_796_817_097_250);
        assert_eq!(millis("2024-02-29T23:00:00-01:00"), 1_709_251_200_000);
        assert_eq!(millis("1796817097250"), 1_796_817_097_250);
        assert_eq!(millis("-1"), -1);
        let number = ListQuery::parse(&json!({ "createdAt": 1_796_817_097_250_i64 }), &spec()).unwrap();
        assert_eq!(number, ListQuery::parse(&json!({ "createdAt": "1796817097250" }), &spec()).unwrap());
        for bad in ["2023-02-29T00:00:00Z", "2026-12-09T11:51:37", "2026-12-09", "99999999999999999", "1.5", "soon"] {
            assert_eq!(date(bad).expect_err(bad).status(), 400, "{bad}");
        }
        assert!(ListQuery::parse(&json!({ "createdAt": 1e300 }), &spec()).is_err());

        // In a URL a bare `+` is a space, so an offset needs `%2B`.
        assert_eq!(url("createdAt=2026-12-09T12:51:37%2B01:00").unwrap(), url("createdAt=1796817097000").unwrap());
        assert_eq!(url("createdAt=2026-12-09T12:51:37+01:00").unwrap_err().status(), 400);
        assert!(ListQuery::parse(&json!({ "createdAt": i64::MAX }), &spec()).is_err());
    }

    #[test]
    fn refuses_what_the_spec_does_not_allow() {
        for raw in [
            "password=x",
            "$sort[password]=1",
            "$select[]=password",
            "status[$regex]=.*",
            "$where=1",
            "age=old",
            "age[$gt]=1.5",
            "active=maybe",
            "createdAt=yesterday",
            "$limit=-1",
            "$limit=ten",
            "$sort[age]=up",
            "$or[0][password]=x",
            "score=NaN",
        ] {
            let err = url(raw).expect_err(raw);
            assert_eq!(err.status(), 400, "{raw}");
        }
        let deep = json!({ "$or": [{ "$or": [{ "$or": [{ "$or": [{ "age": 1 }] }] }] }] });
        assert!(ListQuery::parse(&deep, &spec()).is_err());
        let ok = json!({ "$or": [{ "$or": [{ "age": 1 }] }] });
        assert!(ListQuery::parse(&ok, &spec()).is_ok());
    }
}
