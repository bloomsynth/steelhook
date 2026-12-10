# MongoDB

SteelHook has no database layer of its own. A service talks to MongoDB with
the official [`mongodb`](https://github.com/mongodb/mongo-rust-driver) driver,
and `steelhook-mongodb` adds only what should not depend on each query being
written right:

- a checked `ListQuery` turned into a filter and options, so clients filter
  only on fields the service allows and can't widen the server's scope;
- the scope applied to lookups by id;
- a transaction that lasts one call;
- driver errors mapped to SteelHook errors;
- ObjectIds, dates and decimals as plain JSON in results.

```sh
cargo add steelhook-mongodb --git https://github.com/bloomsynth/steelhook
```

The crate re-exports the `mongodb` and `bson` versions it is built against as
`steelhook_mongodb::mongodb` and `steelhook_mongodb::bson`.

## A service

```rust,no_run
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use steelhook::{App, Error, FieldType, Page, Params, QuerySpec, Result, Service};
use steelhook_mongodb::bson::doc;
use steelhook_mongodb::bson::oid::ObjectId;
use steelhook_mongodb::mongodb::Collection;
use steelhook_mongodb::mongodb::options::ReturnDocument;
use steelhook_mongodb::{Mongo, MongoErrorExt, paginate, plain_json, scope_filter};

#[derive(Clone, Serialize, Deserialize)]
struct Todo {
    #[serde(rename = "_id")]
    id: ObjectId,
    title: String,
    done: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewTodo {
    title: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TodoPatch {
    done: bool,
}

static SPEC: LazyLock<QuerySpec> = LazyLock::new(|| {
    QuerySpec::new().field("_id", FieldType::Id).field("done", FieldType::Boolean).sortable("title").max_limit(50)
});

struct Todos {
    todos: Collection<Todo>,
}

impl Service for Todos {
    type Id = ObjectId; // an id that isn't an ObjectId is a 400
    type Item = Todo;
    type Create = NewTodo;
    type Patch = TodoPatch;

    async fn find(&self, params: &Params) -> Result<Page<Todo>> {
        let query = params.list_query(&SPEC)?;
        paginate(&self.todos, &query, None, None).await
    }

    async fn get(&self, id: ObjectId, params: &Params) -> Result<Todo> {
        let filter = scope_filter(params.scope(), doc! { "_id": id })?;
        self.todos.find_one(filter).await.map_mongo_err()?.ok_or_else(|| Error::not_found("No such todo"))
    }

    async fn create(&self, data: NewTodo, _params: &Params) -> Result<Todo> {
        let todo = Todo { id: ObjectId::new(), title: data.title, done: false };
        self.todos.insert_one(&todo).await.map_mongo_err()?;
        Ok(todo)
    }

    async fn patch(&self, id: ObjectId, data: TodoPatch, params: &Params) -> Result<Todo> {
        let filter = scope_filter(params.scope(), doc! { "_id": id })?;
        let update = doc! { "$set": { "done": data.done } };
        let updated = self.todos.find_one_and_update(filter, update).return_document(ReturnDocument::After);
        updated.await.map_mongo_err()?.ok_or_else(|| Error::not_found("No such todo"))
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    // The database named in the URI, or `app` when it names none.
    let mongo = Mongo::connect("mongodb://localhost:27017", "app").await?;

    let app = App::builder()
        .service("todos", Todos { todos: mongo.collection("todos") })
        .transform_results(plain_json) // `"_id": "<hex>"` instead of `{"$oid": "<hex>"}`
        .build();

    let _router = app.router(); // serve it with axum
    Ok(())
}
```

## Lists

`paginate(&collection, &query, base, session)` runs a list query and returns
a `Page`: it counts the matching documents and fetches one page with the
query's sort, skip, limit and `$select` projection.

- `base` is a filter of the service's own, such as `doc! { "archived": false }`.
- `session` is a transaction's session, to read inside it.
- With `count_total(false)` on the spec no count runs and the page has no
  total. With `$limit=0` only the count runs.

The filter is the `$and` of the call's scope, `base` and the client's filter,
so nothing a client sends can widen what the server requires.
`filter_document(&query, base)` and `find_options(&query)` return the filter
and the options on their own, for queries `paginate` doesn't fit, such as an
aggregation.

Fields of type `FieldType::Id` are converted to ObjectIds, and a value that
isn't one is a `400`. `$select` returns partial documents, so a service that
makes fields selectable needs an item type whose fields are optional, or
`Document`.

## Lookups by id

`get`, `patch` and `remove` take an id, not a list query, so the scope doesn't
reach them by itself (nor `remove_without_id`). `scope_filter(params.scope(), doc! { "_id": id })`
joins the scope and a filter the server wrote. A caller restricted to its own
records then gets a `404` for anyone else's.

## Errors

`.map_mongo_err()` on a driver result maps its error:

- a duplicate key is a `409 Conflict`;
- a write conflict, usually two transactions writing the same document, is a
  `409 Conflict`;
- anything else is a `500` whose details go to the logs only.

## Transactions

`TransactionHook` is an around hook that runs a call in a transaction:
committed when the call succeeds, aborted when it fails. Services find the
transaction in the params and pass its session to the driver.

```rust,no_run
use steelhook::{Hooks, Params, Result};
use steelhook_mongodb::bson::{Document, doc};
use steelhook_mongodb::mongodb::Collection;
use steelhook_mongodb::{Mongo, MongoErrorExt, Transaction, TransactionHook};

/// The hooks of a service whose writes run in a transaction, for
/// `service_with(path, service, |s| s.hooks(transactional(&mongo)))`.
fn transactional(mongo: &Mongo) -> Hooks {
    let transaction = TransactionHook::new(mongo.client().clone());
    Hooks::new().around_on(["create", "patch", "remove"], transaction)
}

/// Called from a method of that service.
async fn pay(coins: &Collection<Document>, params: &Params) -> Result<()> {
    let tx = params.get::<Transaction>().expect("runs inside TransactionHook");
    let mut session = tx.session().await;
    let spend = doc! { "$inc": { "amount": -1 } };
    coins.update_one(doc! { "_id": 1 }, spend).session(&mut *session).await.map_mongo_err()?;
    Ok(())
}
```

Three things to know:

- A call that already has a `Transaction` in its params joins it. So a nested
  call made with the caller's params runs in the caller's transaction.
- After hooks run inside the transaction, before the commit, and the commit
  can still fail after they ran. Side effects outside the database, such as
  mail or queues, belong after the call returns, not in an after hook under
  the transaction.
- Mount the hook at the same level as, or below, any error hook that
  recovers. Mounted on the app, it runs outside a service's error hooks: when
  one of them recovers, the hook sees a success and commits whatever the
  failed method had already written.

A commit whose outcome is unknown is retried for up to about ten seconds, as
MongoDB advises. If it still fails, the call answers a `500` and the
transaction may or may not have been committed.

`run_transaction(client, attempts, |tx| async move { ... })` runs a closure in
a transaction outside of a service call and runs it again when MongoDB reports
a transient error, such as a write conflict. The closure may run more than
once, so it must not have side effects outside the database.

Transactions need a replica set or a sharded cluster; a standalone MongoDB
server has none.

## JSON

Serde writes `ObjectId`, `bson::DateTime` and `Decimal128` as MongoDB's
extended JSON, such as `{"$oid": "..."}`. `plain_json`, passed to
`AppBuilder::transform_results`, rewrites results so that clients get plain
strings: the hex id, an RFC 3339 date with milliseconds and the decimal as
text.

For a date in a JSON request body, `bson::DateTime` needs help, since by
itself it only reads BSON and extended JSON:

```rust
use serde::Deserialize;
use steelhook_mongodb::bson;

#[derive(Deserialize)]
struct NewEvent {
    #[serde(deserialize_with = "steelhook_mongodb::serde_helpers::datetime")]
    starts_at: bson::DateTime,
}

let event: NewEvent = serde_json::from_str(r#"{ "starts_at": "2026-12-09T11:51:37Z" }"#).unwrap();
assert_eq!(event.starts_at.timestamp_millis(), 1_796_817_097_000);
```

The helper reads an RFC 3339 string or milliseconds since the Unix epoch, in
the years 0 to 9999.
