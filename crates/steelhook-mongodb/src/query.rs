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
        Filter::Or(branches) => {
            let docs = branches.iter().map(to_document).collect::<Result<Vec<_>>>()?;
            Ok(doc! { "$or": docs })
        }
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
pub fn filter_document(query: &ListQuery, base: Option<Document>) -> Result<Document> {
    let mut parts = query.scope.iter().map(to_document).collect::<Result<Vec<_>>>()?;
    parts.extend(base);
    parts.push(to_document(&query.filter)?);
    parts.retain(|part| !part.is_empty());
    Ok(match parts.len() {
        0 => Document::new(),
        1 => parts.pop().expect("one part"),
        _ => doc! { "$and": parts },
    })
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
        options.skip = Some(query.skip);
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
