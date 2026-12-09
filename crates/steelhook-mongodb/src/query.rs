use bson::oid::ObjectId;
use bson::{Bson, Document, doc};
use futures::TryStreamExt;
use mongodb::options::FindOptions;
use mongodb::{ClientSession, Collection};
use serde::de::DeserializeOwned;
use steelhook::{Error, Filter, ListQuery, Op, Page, QueryValue, Result};

use crate::error::MongoErrorExt;

/// A query value as BSON. `Id` values must be valid ObjectIds; integers are
/// 64-bit (MongoDB compares numbers across types). A kind of value this crate
/// doesn't know is a `400`, never dropped.
pub fn query_value_to_bson(value: &QueryValue) -> Result<Bson> {
    Ok(match value {
        QueryValue::Null => Bson::Null,
        QueryValue::Bool(b) => Bson::Boolean(*b),
        QueryValue::Int(i) => Bson::Int64(*i),
        QueryValue::Float(f) => Bson::Double(*f),
        QueryValue::String(s) => Bson::String(s.clone()),
        QueryValue::Id(s) => {
            Bson::ObjectId(ObjectId::parse_str(s).map_err(|_| Error::bad_request(format!("Invalid id `{s}`")))?)
        }
        QueryValue::DateTime(t) => Bson::DateTime(bson::DateTime::from_millis(t.as_millis())),
        QueryValue::List(items) => Bson::Array(items.iter().map(query_value_to_bson).collect::<Result<_>>()?),
        other => return Err(Error::bad_request(format!("Query value {other:?} is not supported"))),
    })
}

/// The MongoDB operator for `op`; `None` for plain equality. An operator this
/// crate doesn't know is a `400`.
fn operator(op: Op) -> Result<Option<&'static str>> {
    Ok(Some(match op {
        Op::Eq => return Ok(None),
        Op::Ne => "$ne",
        Op::Lt => "$lt",
        Op::Lte => "$lte",
        Op::Gt => "$gt",
        Op::Gte => "$gte",
        Op::In => "$in",
        Op::Nin => "$nin",
        other => return Err(Error::bad_request(format!("Query operator {other:?} is not supported"))),
    }))
}

fn to_document(filter: &Filter) -> Result<Document> {
    match filter {
        Filter::Condition { field, op, value } => {
            let value = query_value_to_bson(value)?;
            Ok(match operator(*op)? {
                None => doc! { field.as_str(): value },
                Some(op) => doc! { field.as_str(): { op: value } },
            })
        }
        // MongoDB refuses `{"$or": []}`; an empty `Or` matches nothing.
        Filter::Or(branches) if branches.is_empty() => Ok(doc! { "$nor": [{}] }),
        Filter::Or(branches) => {
            let docs = branches.iter().map(to_document).collect::<Result<Vec<_>>>()?;
            Ok(doc! { "$or": docs })
        }
        // An empty `And` merges into `{}`, which matches everything.
        Filter::And(items) => {
            let docs = items.iter().map(to_document).collect::<Result<Vec<_>>>()?;
            Ok(merge(docs))
        }
        other => Err(Error::bad_request(format!("Query filter {other:?} is not supported"))),
    }
}

/// Merges `{a: {$gt: 1}}` and `{a: {$lt: 5}}` into `{a: {$gt: 1, $lt: 5}}`;
/// falls back to `$and` when two parts can't be merged.
fn merge(docs: Vec<Document>) -> Document {
    let mut merged = Document::new();
    for part in &docs {
        for (key, value) in part {
            match (merged.get_mut(key), value) {
                (None, _) => {
                    merged.insert(key.clone(), value.clone());
                }
                (Some(Bson::Document(existing)), Bson::Document(new))
                    if is_operator_doc(existing)
                        && is_operator_doc(new)
                        && new.keys().all(|k| !existing.contains_key(k)) =>
                {
                    existing.extend(new.clone());
                }
                _ => return doc! { "$and": docs },
            }
        }
    }
    merged
}

fn is_operator_doc(doc: &Document) -> bool {
    !doc.is_empty() && doc.keys().all(|k| k.starts_with('$'))
}

/// The BSON filter for a list query: the `$and` of the query's scope (from
/// [`Params::restrict`](steelhook::Params::restrict)), the service's own
/// `base` filter and the client's filter.
///
/// The scope and `base` are what the server requires (for example
/// `{"userId": me}`). They are joined with `$and`, so a client filter can
/// never widen them.
///
/// An empty `Or` in the scope (say "any of the caller's teams" for a caller
/// with none) matches nothing; an empty `And` matches everything.
pub fn filter_document(query: &ListQuery, base: Option<Document>) -> Result<Document> {
    let mut parts = scope_parts(&query.scope)?;
    parts.extend(base);
    parts.push(to_document(&query.filter)?);
    Ok(and(parts))
}

/// The filter for a lookup by id (`get`, `patch`, `remove`): the `$and` of a
/// call's scope ([`Params::scope`](steelhook::Params::scope)) and a filter the
/// server wrote, such as `doc! { "_id": id }`.
///
/// [`Params::restrict`](steelhook::Params::restrict) reaches `find` through
/// the [`ListQuery`], but methods that take an id must apply the scope
/// themselves, so that a scoped caller gets a `404` for a record outside it:
///
/// ```
/// # use bson::{doc, oid::ObjectId};
/// # use steelhook::Params;
/// # fn get(params: &Params, id: ObjectId) -> steelhook::Result<()> {
/// let filter = steelhook_mongodb::scope_filter(params.scope(), doc! { "_id": id })?;
/// // collection.find_one(filter) ...
/// # Ok(())
/// # }
/// ```
pub fn scope_filter(scope: &[Filter], filter: Document) -> Result<Document> {
    let mut parts = scope_parts(scope)?;
    parts.push(filter);
    Ok(and(parts))
}

fn scope_parts(scope: &[Filter]) -> Result<Vec<Document>> {
    scope.iter().map(to_document).collect()
}

/// The `$and` of `parts`, without the empty ones (which match everything) and
/// unwrapped when one is left.
fn and(mut parts: Vec<Document>) -> Document {
    parts.retain(|part| !part.is_empty());
    match parts.len() {
        0 => Document::new(),
        1 => parts.pop().expect("one part"),
        _ => doc! { "$and": parts },
    }
}

/// Sort, skip, limit and projection for a list query.
pub fn find_options(query: &ListQuery) -> FindOptions {
    let mut options = FindOptions::default();
    if !query.sort.is_empty() {
        let mut sort = Document::new();
        for key in &query.sort {
            sort.insert(key.field.clone(), if key.descending { -1 } else { 1 });
        }
        options.sort = Some(sort);
    }
    if query.skip > 0 {
        // The driver can't encode a skip above `i64::MAX`; a spec with a huge
        // `max_skip` must not turn that into a 500. No collection is that big.
        options.skip = Some(query.skip.min(i64::MAX as u64));
    }
    options.limit = Some(i64::try_from(query.limit).unwrap_or(i64::MAX));
    if let Some(fields) = &query.select {
        options.projection = Some(fields.iter().map(|f| (f.clone(), Bson::Int32(1))).collect());
    }
    options
}

/// Runs a list query: the total and one page. With `$limit=0` only the total.
/// Pass a session to read inside a transaction.
///
/// When the query's [`count_total`](steelhook::QuerySpec::count_total) is
/// off, no count runs and the page's `total` is `None`; with `$limit=0` as
/// well, no query runs at all.
///
/// `$select` returns partial documents, so a service that makes fields
/// [`selectable`](steelhook::QuerySpec::selectable) needs an item type whose
/// fields are optional (or `Document`).
pub async fn paginate<T>(
    collection: &Collection<T>,
    query: &ListQuery,
    base: Option<Document>,
    session: Option<&mut ClientSession>,
) -> Result<Page<T>>
where
    T: DeserializeOwned + Send + Sync,
{
    let filter = filter_document(query, base)?;
    let options = find_options(query);
    if !query.count_total {
        if query.limit == 0 {
            return Ok(Page::new(query, Vec::new(), None));
        }
        let data = match session {
            Some(session) => {
                let mut cursor =
                    collection.find(filter).with_options(options).session(&mut *session).await.map_mongo_err()?;
                cursor.stream(&mut *session).try_collect().await.map_mongo_err()?
            }
            None => collection
                .find(filter)
                .with_options(options)
                .await
                .map_mongo_err()?
                .try_collect()
                .await
                .map_mongo_err()?,
        };
        return Ok(Page::new(query, data, None));
    }
    let page = |total, data| Page::new(query, data, Some(total));
    match session {
        Some(session) => {
            let total = collection.count_documents(filter.clone()).session(&mut *session).await.map_mongo_err()?;
            if query.limit == 0 {
                return Ok(page(total, Vec::new()));
            }
            let mut cursor =
                collection.find(filter).with_options(options).session(&mut *session).await.map_mongo_err()?;
            let data = cursor.stream(&mut *session).try_collect().await.map_mongo_err()?;
            Ok(page(total, data))
        }
        None => {
            let count = collection.count_documents(filter.clone());
            if query.limit == 0 {
                return Ok(page(count.await.map_mongo_err()?, Vec::new()));
            }
            let data = async { collection.find(filter).with_options(options).await?.try_collect::<Vec<T>>().await };
            let (total, data) = futures::try_join!(count.into_future(), data).map_mongo_err()?;
            Ok(page(total, data))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use steelhook::{FieldType, Params, QuerySpec};

    fn spec() -> QuerySpec {
        QuerySpec::new()
            .field("status", FieldType::String)
            .field("age", FieldType::Integer)
            .field("userId", FieldType::Id)
            .field("createdAt", FieldType::DateTime)
            .selectable(["status"])
    }

    fn oid(hex: &str) -> ObjectId {
        ObjectId::parse_str(hex).unwrap()
    }

    fn owner(id: ObjectId) -> Filter {
        Filter::Condition { field: "userId".into(), op: Op::Eq, value: QueryValue::Id(id.to_hex()) }
    }

    fn scoped(raw: serde_json::Value, scope: Vec<Filter>) -> ListQuery {
        let mut params = Params::with_query(raw);
        for filter in scope {
            params.restrict(filter);
        }
        params.list_query(&spec()).unwrap()
    }

    #[test]
    fn scope_is_anded_with_base_and_client() {
        let me = oid("64b7f0c2a1b2c3d4e5f60718");
        let other = oid("64b7f0c2a1b2c3d4e5f60719");
        let query = scoped(json!({ "status": "open" }), vec![owner(me)]);
        assert_eq!(filter_document(&query, None).unwrap(), doc! { "$and": [{ "userId": me }, { "status": "open" }] });
        assert_eq!(
            filter_document(&query, Some(doc! { "age": { "$lt": 9_i64 } })).unwrap(),
            doc! { "$and": [{ "userId": me }, { "age": { "$lt": 9_i64 } }, { "status": "open" }] }
        );
        let alone = scoped(json!({}), vec![owner(me)]);
        assert_eq!(filter_document(&alone, None).unwrap(), doc! { "userId": me });

        // The client can't widen the scope, with `$or` or by naming the field.
        let widen = scoped(
            json!({ "$or": [{ "userId": other.to_hex() }, { "status": "open" }], "userId": other.to_hex() }),
            vec![owner(me)],
        );
        assert_eq!(
            filter_document(&widen, None).unwrap(),
            doc! { "$and": [
                { "userId": me },
                { "$or": [{ "userId": other }, { "status": "open" }], "userId": other },
            ] }
        );

        // Several restrictions all apply.
        let two = scoped(json!({}), vec![owner(me), owner(other)]);
        assert_eq!(filter_document(&two, None).unwrap(), doc! { "$and": [{ "userId": me }, { "userId": other }] });
    }

    #[test]
    fn scope_errors_are_not_skipped() {
        let query = scoped(
            json!({}),
            vec![Filter::Condition { field: "userId".into(), op: Op::Eq, value: QueryValue::Id("nope".into()) }],
        );
        assert_eq!(filter_document(&query, None).unwrap_err().status(), 400);
    }

    fn filter(raw: serde_json::Value) -> Document {
        filter_document(&ListQuery::parse(&raw, &spec()).unwrap(), None).unwrap()
    }

    #[test]
    fn conditions_become_bson() {
        let id = ObjectId::parse_str("64b7f0c2a1b2c3d4e5f60718").unwrap();
        assert_eq!(filter(json!({})), doc! {});
        assert_eq!(
            filter(
                json!({ "status": "open", "age": { "$gte": "18", "$lt": "65" }, "userId": { "$in": [id.to_hex()] } })
            ),
            doc! { "status": "open", "age": { "$gte": 18_i64, "$lt": 65_i64 }, "userId": { "$in": [id] } }
        );
        assert_eq!(
            filter(json!({ "createdAt": { "$gt": "2026-12-09T11:51:37Z" } })),
            doc! { "createdAt": { "$gt": bson::DateTime::from_millis(1_796_817_097_000) } }
        );
    }

    #[test]
    fn conflicting_conditions_use_and() {
        assert_eq!(
            filter(
                json!({ "age": { "$gt": 1 }, "$or": [{ "status": "a" }, { "status": "b" }], "$and": [{ "age": { "$gt": 5 } }] })
            ),
            doc! { "$and": [
                { "age": { "$gt": 1_i64 } },
                { "$or": [{ "status": "a" }, { "status": "b" }] },
                { "age": { "$gt": 5_i64 } },
            ] }
        );
    }

    #[test]
    fn base_filter_cannot_be_widened() {
        let query = ListQuery::parse(&json!({ "status": "open" }), &spec()).unwrap();
        let mine = doc! { "userId": ObjectId::parse_str("64b7f0c2a1b2c3d4e5f60718").unwrap() };
        let filter = filter_document(&query, Some(mine.clone())).unwrap();
        assert_eq!(filter, doc! { "$and": [mine.clone(), { "status": "open" }] });
        let empty = ListQuery::parse(&json!({}), &spec()).unwrap();
        assert_eq!(filter_document(&empty, Some(mine.clone())).unwrap(), mine);
    }

    #[test]
    fn invalid_ids_are_bad_requests() {
        let query = ListQuery::parse(&json!({ "userId": "nope" }), &spec()).unwrap();
        assert_eq!(filter_document(&query, None).unwrap_err().status(), 400);
    }

    #[test]
    fn empty_logical_filters() {
        let nothing = doc! { "$nor": [{}] };
        let or = |items| Filter::Or(items);
        let and = |items| Filter::And(items);
        let a = Filter::Condition { field: "status".into(), op: Op::Eq, value: QueryValue::String("a".into()) };
        assert_eq!(to_document(&or(vec![])).unwrap(), nothing);
        assert_eq!(to_document(&and(vec![])).unwrap(), doc! {});
        assert_eq!(to_document(&and(vec![or(vec![])])).unwrap(), nothing);
        assert_eq!(to_document(&and(vec![a.clone(), or(vec![])])).unwrap(), doc! { "status": "a", "$nor": [{}] });
        assert_eq!(
            to_document(&or(vec![or(vec![]), a.clone()])).unwrap(),
            doc! { "$or": [nothing.clone(), { "status": "a" }] }
        );
        assert_eq!(to_document(&or(vec![and(vec![])])).unwrap(), doc! { "$or": [{}] });

        // In a scope: nothing for an empty `Or`, no restriction for an empty `And`.
        let query = scoped(json!({}), vec![or(vec![])]);
        assert_eq!(filter_document(&query, None).unwrap(), nothing);
        let query = scoped(json!({}), vec![and(vec![])]);
        assert_eq!(filter_document(&query, None).unwrap(), doc! {});
    }

    #[test]
    fn scope_filters_for_ids() {
        let me = oid("64b7f0c2a1b2c3d4e5f60718");
        let id = oid("64b7f0c2a1b2c3d4e5f60720");
        assert_eq!(scope_filter(&[], doc! { "_id": id }).unwrap(), doc! { "_id": id });
        assert_eq!(scope_filter(&[owner(me)], doc! {}).unwrap(), doc! { "userId": me });
        assert_eq!(
            scope_filter(&[owner(me), Filter::And(vec![])], doc! { "_id": id }).unwrap(),
            doc! { "$and": [{ "userId": me }, { "_id": id }] }
        );
        assert_eq!(
            scope_filter(&[Filter::Or(vec![])], doc! { "_id": id }).unwrap(),
            doc! { "$and": [{ "$nor": [{}] }, { "_id": id }] }
        );
        let bad = Filter::Condition { field: "userId".into(), op: Op::Eq, value: QueryValue::Id("nope".into()) };
        assert_eq!(scope_filter(&[bad], doc! {}).unwrap_err().status(), 400);
    }

    #[test]
    fn huge_skips_are_clamped() {
        let spec = spec().max_skip(u64::MAX);
        let query = ListQuery::parse(&json!({ "$skip": u64::MAX.to_string() }), &spec).unwrap();
        assert_eq!(find_options(&query).skip, Some(i64::MAX as u64));
    }

    #[test]
    fn options() {
        let query = ListQuery::parse(
            &json!({ "$sort": { "createdAt": -1, "age": 1 }, "$skip": 20, "$limit": 5, "$select": ["status"] }),
            &spec(),
        )
        .unwrap();
        let options = find_options(&query);
        assert_eq!(options.sort, Some(doc! { "createdAt": -1, "age": 1 }));
        assert_eq!((options.skip, options.limit), (Some(20), Some(5)));
        assert_eq!(options.projection, Some(doc! { "status": 1 }));
    }
}
