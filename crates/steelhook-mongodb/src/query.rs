use bson::oid::ObjectId;
use bson::{Bson, Document, doc};
use futures::TryStreamExt;
use mongodb::options::FindOptions;
use mongodb::{ClientSession, Collection};
use serde::de::DeserializeOwned;
use steelhook::{Error, Filter, ListQuery, Op, Page, QueryValue, Result};

use crate::error::MongoErrorExt;

/// A query value as BSON. `Id` values must be valid ObjectIds; integers are
/// 64-bit (MongoDB compares numbers across types).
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
        QueryValue::DateTime(dt) => Bson::DateTime(bson::DateTime::from_millis(dt.timestamp_millis())),
        QueryValue::List(items) => Bson::Array(items.iter().map(query_value_to_bson).collect::<Result<_>>()?),
    })
}

fn operator(op: Op) -> Option<&'static str> {
    Some(match op {
        Op::Eq => return None,
        Op::Ne => "$ne",
        Op::Lt => "$lt",
        Op::Lte => "$lte",
        Op::Gt => "$gt",
        Op::Gte => "$gte",
        Op::In => "$in",
        Op::Nin => "$nin",
    })
}

fn to_document(filter: &Filter) -> Result<Document> {
    match filter {
        Filter::Condition { field, op, value } => {
            let value = query_value_to_bson(value)?;
            Ok(match operator(*op) {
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

/// The BSON filter for a list query, combined with the service's own filter.
///
/// `base` is what the server requires (for example `{"userId": me}`). It is
/// joined with `$and`, so a client filter can never widen it.
pub fn filter_document(query: &ListQuery, base: Option<Document>) -> Result<Document> {
    let client = to_document(&query.filter)?;
    Ok(match base {
        Some(base) if !base.is_empty() && !client.is_empty() => doc! { "$and": [base, client] },
        Some(base) if !base.is_empty() => base,
        _ => client,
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
/// `$select` returns partial documents, so a service that allows it needs an
/// item type whose fields are optional (or `Document`).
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
    let page = |total, data| Page { total, limit: query.limit, skip: query.skip, data };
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
    use steelhook::{FieldType, QuerySpec};

    fn spec() -> QuerySpec {
        QuerySpec::new()
            .field("status", FieldType::String)
            .field("age", FieldType::Integer)
            .field("userId", FieldType::Id)
            .field("createdAt", FieldType::DateTime)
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
