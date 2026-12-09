//! Runs against a MongoDB replica set when `STEELHOOK_MONGODB_URI` is set
//! (transactions need a replica set); skipped otherwise, with a note on
//! stderr.

use bson::oid::ObjectId;
use bson::{Document, doc};
use http::StatusCode;
use mongodb::options::{IndexOptions, ReturnDocument};
use mongodb::{ClientSession, Collection, IndexModel};
use serde::{Deserialize, Serialize};
use serde_json::json;
use steelhook::testing::TestClient;
use steelhook::{
    App, Error, FieldType, Filter, Hooks, Op, Page, Params, QuerySpec, QueryValue, Result, Service, hook_fn,
};
use steelhook_mongodb::{
    Mongo, MongoErrorExt, Transaction, TransactionHook, paginate, plain_json, run_transaction, scope_filter,
};

async fn database() -> Option<Mongo> {
    let Ok(uri) = std::env::var("STEELHOOK_MONGODB_URI") else {
        eprintln!("STEELHOOK_MONGODB_URI is not set; skipping");
        return None;
    };
    let name = format!("steelhook_test_{}", uuid::Uuid::new_v4().simple());
    let mongo = Mongo::connect(&uri, "unused").await.unwrap();
    Some(Mongo::new(mongo.client().clone(), mongo.client().database(&name)))
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct Order {
    #[serde(rename = "_id")]
    id: ObjectId,
    name: String,
    amount: i64,
    #[serde(rename = "userId")]
    user_id: ObjectId,
    #[serde(rename = "createdAt")]
    created_at: bson::DateTime,
}

#[derive(Deserialize)]
struct NewOrder {
    name: String,
    amount: i64,
    #[serde(rename = "userId")]
    user_id: ObjectId,
}

struct Orders {
    collection: Collection<Order>,
    spec: QuerySpec,
}

impl Orders {
    fn new(collection: Collection<Order>, configure: impl FnOnce(QuerySpec) -> QuerySpec) -> Self {
        let spec = QuerySpec::new()
            .field("name", FieldType::String)
            .field("amount", FieldType::Integer)
            .field("userId", FieldType::Id)
            .field("createdAt", FieldType::DateTime)
            .max_limit(2);
        Self { collection, spec: configure(spec) }
    }
}

/// The session of the call's transaction, if it has one.
async fn session(params: &Params) -> Option<tokio::sync::MutexGuard<'_, ClientSession>> {
    match params.get::<Transaction>() {
        Some(tx) => Some(tx.session().await),
        None => None,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrderPatch {
    name: Option<String>,
    amount: Option<i64>,
}

impl Service for Orders {
    type Id = ObjectId;
    type Item = Order;
    type Create = NewOrder;
    type Patch = OrderPatch;

    async fn find(&self, params: &Params) -> Result<Page<Order>> {
        let query = params.list_query(&self.spec)?;
        let base = params.header("x-only-small").map(|_| doc! { "amount": { "$lt": 100_i64 } });
        match session(params).await {
            Some(mut session) => paginate(&self.collection, &query, base, Some(&mut *session)).await,
            None => paginate(&self.collection, &query, base, None).await,
        }
    }

    async fn get(&self, id: ObjectId, params: &Params) -> Result<Order> {
        let filter = scope_filter(params.scope(), doc! { "_id": id })?;
        let found = match session(params).await {
            Some(mut session) => self.collection.find_one(filter).session(&mut *session).await,
            None => self.collection.find_one(filter).await,
        };
        found.map_mongo_err()?.ok_or_else(|| Error::not_found("No such order"))
    }

    async fn patch(&self, id: ObjectId, data: OrderPatch, params: &Params) -> Result<Order> {
        let filter = scope_filter(params.scope(), doc! { "_id": id })?;
        let mut set = Document::new();
        if let Some(name) = data.name {
            set.insert("name", name);
        }
        if let Some(amount) = data.amount {
            set.insert("amount", amount);
        }
        let update =
            self.collection.find_one_and_update(filter, doc! { "$set": set }).return_document(ReturnDocument::After);
        let updated = match session(params).await {
            Some(mut session) => update.session(&mut *session).await,
            None => update.await,
        };
        updated.map_mongo_err()?.ok_or_else(|| Error::not_found("No such order"))
    }

    async fn remove(&self, id: ObjectId, params: &Params) -> Result<Order> {
        let filter = scope_filter(params.scope(), doc! { "_id": id })?;
        let removed = match session(params).await {
            Some(mut session) => self.collection.find_one_and_delete(filter).session(&mut *session).await,
            None => self.collection.find_one_and_delete(filter).await,
        };
        removed.map_mongo_err()?.ok_or_else(|| Error::not_found("No such order"))
    }

    async fn create(&self, data: NewOrder, params: &Params) -> Result<Order> {
        let order = Order {
            id: ObjectId::new(),
            name: data.name,
            amount: data.amount,
            user_id: data.user_id,
            created_at: bson::DateTime::now(),
        };
        match params.get::<Transaction>() {
            Some(tx) => {
                let mut session = tx.session().await;
                self.collection.insert_one(&order).session(&mut *session).await.map_mongo_err()?;
            }
            None => {
                self.collection.insert_one(&order).await.map_mongo_err()?;
            }
        }
        Ok(order)
    }
}

async fn app(mongo: &Mongo, hooks: Hooks) -> App {
    app_with(mongo, hooks, Hooks::new()).await
}

/// `orders` with `hooks`, under `app_hooks`; `unbounded` has no `$skip`
/// limit and `uncounted` counts no totals.
async fn app_with(mongo: &Mongo, hooks: Hooks, app_hooks: Hooks) -> App {
    let collection = mongo.collection::<Order>("orders");
    collection
        .create_index(
            IndexModel::builder()
                .keys(doc! { "name": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await
        .unwrap();
    App::builder()
        .service_with("orders", Orders::new(collection.clone(), |s| s), |s| s.hooks(hooks))
        .service("unbounded", Orders::new(collection.clone(), |s| s.max_skip(u64::MAX)))
        .service("uncounted", Orders::new(collection, |s| s.count_total(false)))
        .hooks(app_hooks)
        .transform_results(plain_json)
        .build()
}

#[tokio::test]
async fn rest_round_trip_with_plain_json_and_pagination() {
    let Some(mongo) = database().await else { return };
    let client = TestClient::new(app(&mongo, Hooks::new()).await.router());
    let user = ObjectId::new();

    let res =
        client.post("/orders").json(&json!({ "name": "book", "amount": 10, "userId": user.to_hex() })).send().await;
    assert_eq!(res.status, StatusCode::CREATED, "{:?}", res.body);
    let id = res.body["_id"].as_str().expect("plain id string").to_owned();
    assert_eq!(res.body["userId"], user.to_hex());
    assert!(res.body["createdAt"].as_str().unwrap().ends_with('Z'));

    for (name, amount) in [("pen", 50), ("laptop", 500)] {
        client.post("/orders").json(&json!({ "name": name, "amount": amount, "userId": user.to_hex() })).send().await;
    }

    let res = client.get(&format!("/orders/{id}")).send().await;
    assert_eq!(res.body["name"], "book");
    assert_eq!(client.get("/orders/not-an-id").send().await.status, StatusCode::BAD_REQUEST);
    assert_eq!(client.get(&format!("/orders/{}", ObjectId::new())).send().await.status, StatusCode::NOT_FOUND);

    let res = client.get("/orders?$sort[amount]=-1&$limit=10").send().await;
    assert_eq!(res.body["total"], 3);
    assert_eq!(res.body["limit"], 2);
    let names: Vec<_> = res.body["data"].as_array().unwrap().iter().map(|o| o["name"].clone()).collect();
    assert_eq!(names, [json!("laptop"), json!("pen")]);

    let res = client.get(&format!("/orders?amount[$gte]=20&userId={}", user.to_hex())).send().await;
    assert_eq!(res.body["total"], 2, "{:?}", res.body);

    let spec = QuerySpec::new().field("name", FieldType::String).selectable(["name"]);
    let query = steelhook::ListQuery::parse(&json!({ "$select": ["name"], "name": "book" }), &spec).unwrap();
    let page = paginate(&mongo.collection::<Document>("orders"), &query, None, None).await.unwrap();
    assert_eq!(page.data[0].keys().collect::<Vec<_>>(), ["_id", "name"], "selected fields only");

    let res = client.get("/orders?$limit=0").send().await;
    assert_eq!((res.body["total"].clone(), res.body["data"].clone()), (json!(3), json!([])));

    let res = client.get("/orders?$or[0][name]=laptop&$or[1][name]=book").header("x-only-small", "1").send().await;
    assert_eq!(res.body["total"], 1, "the server filter can't be widened by $or");

    let res = client.get("/orders?createdAt[$gt]=2000-01-01T00:00:00Z").send().await;
    assert_eq!(res.body["total"], 3);

    assert_eq!(client.get("/orders?userId=zzz").send().await.status, StatusCode::BAD_REQUEST);
    for refused in ["/orders?$skip=18446744073709551615", "/orders?$select[]=name"] {
        assert_eq!(
            client.get(refused).send().await.status,
            StatusCode::BAD_REQUEST,
            "{refused}: a 400, not a driver 500"
        );
    }
    mongo.database().drop().await.unwrap();
}

#[tokio::test]
async fn scope_restricts_finds() {
    let Some(mongo) = database().await else { return };
    let (me, other) = (ObjectId::new(), ObjectId::new());
    let hooks = Hooks::new().before_on(
        ["find"],
        hook_fn(move |ctx| {
            Box::pin(async move {
                if ctx.params.header("x-user").is_some() {
                    ctx.params.restrict(Filter::Condition {
                        field: "userId".into(),
                        op: Op::Eq,
                        value: QueryValue::Id(me.to_hex()),
                    });
                }
                Ok(())
            })
        }),
    );
    let client = TestClient::new(app(&mongo, hooks).await.router());
    for (name, user) in [("mine", me), ("theirs", other), ("also theirs", other)] {
        let res =
            client.post("/orders").json(&json!({ "name": name, "amount": 1, "userId": user.to_hex() })).send().await;
        assert_eq!(res.status, StatusCode::CREATED);
    }
    assert_eq!(client.get("/orders").send().await.body["total"], 3);
    let res = client.get("/orders").header("x-user", "1").send().await;
    assert_eq!((res.body["total"].clone(), res.body["data"][0]["name"].clone()), (json!(1), json!("mine")));
    let widen = format!("/orders?$or[0][userId]={}&$or[1][name]=theirs", other.to_hex());
    assert_eq!(client.get(&widen).header("x-user", "1").send().await.body["total"], 0);
    let named = format!("/orders?userId={}", other.to_hex());
    assert_eq!(client.get(&named).header("x-user", "1").send().await.body["total"], 0);
    mongo.database().drop().await.unwrap();
}

#[tokio::test]
async fn duplicate_keys_are_conflicts() {
    let Some(mongo) = database().await else { return };
    let client = TestClient::new(app(&mongo, Hooks::new()).await.router());
    let body = json!({ "name": "book", "amount": 1, "userId": ObjectId::new().to_hex() });
    client.post("/orders").json(&body).send().await;
    let res = client.post("/orders").json(&body).send().await;
    assert_eq!(res.status, StatusCode::CONFLICT);
    assert!(!res.body.to_string().contains("E11000"), "driver details stay out of responses");
    mongo.database().drop().await.unwrap();
}

#[tokio::test]
async fn transaction_hook_commits_and_aborts() {
    let Some(mongo) = database().await else { return };
    mongo.database().create_collection("orders").await.unwrap();
    let hooks = Hooks::new().around(TransactionHook::new(mongo.client().clone())).after(hook_fn(|ctx| {
        Box::pin(async move {
            if ctx.result.as_ref().is_some_and(|r| r["amount"].as_i64() == Some(13)) {
                return Err(Error::bad_request("Unlucky"));
            }
            Ok(())
        })
    }));
    let app = app(&mongo, hooks).await;
    let orders = app.service("orders");
    let user = ObjectId::new().to_hex();

    orders.create(json!({ "name": "kept", "amount": 1, "userId": user }), Params::internal()).await.unwrap();
    let err = orders.create(json!({ "name": "rolled back", "amount": 13, "userId": user }), Params::internal()).await;
    assert_eq!(err.unwrap_err().message(), "Unlucky");

    let names: Vec<String> = mongo
        .collection::<Document>("orders")
        .distinct("name", doc! {})
        .await
        .unwrap()
        .into_iter()
        .map(|b| b.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, ["kept"]);
    mongo.database().drop().await.unwrap();
}

#[tokio::test]
async fn run_transaction_retries_write_conflicts() {
    let Some(mongo) = database().await else { return };
    let balances = mongo.collection::<Document>("balances");
    balances.insert_one(doc! { "_id": 1, "amount": 0 }).await.unwrap();
    let attempts = std::sync::atomic::AtomicUsize::new(0);

    let result = run_transaction(mongo.client(), 3, |tx| {
        let balances = balances.clone();
        let attempt = attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        async move {
            let mut session = tx.session().await;
            balances.find_one(doc! { "_id": 1 }).session(&mut *session).await.map_mongo_err()?;
            if attempt == 0 {
                // A write outside the transaction after its snapshot makes its own write conflict.
                balances.update_one(doc! { "_id": 1 }, doc! { "$inc": { "amount": 1 } }).await.map_mongo_err()?;
            }
            balances
                .update_one(doc! { "_id": 1 }, doc! { "$inc": { "amount": 10 } })
                .session(&mut *session)
                .await
                .map_mongo_err()?;
            Ok(attempt)
        }
    })
    .await;

    assert_eq!(result.unwrap(), 1, "second attempt committed");
    let amount = balances.find_one(doc! { "_id": 1 }).await.unwrap().unwrap().get_i32("amount").unwrap();
    assert_eq!(amount, 1 + 10, "the conflicting attempt left nothing behind");
    mongo.database().drop().await.unwrap();
}

async fn names(mongo: &Mongo) -> Vec<String> {
    let mut names: Vec<String> = mongo
        .collection::<Document>("orders")
        .distinct("name", doc! {})
        .await
        .unwrap()
        .into_iter()
        .map(|b| b.as_str().unwrap().to_owned())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn huge_skips_answer_empty_pages() {
    let Some(mongo) = database().await else { return };
    let client = TestClient::new(app(&mongo, Hooks::new()).await.router());
    client
        .post("/unbounded")
        .json(&json!({ "name": "book", "amount": 1, "userId": ObjectId::new().to_hex() }))
        .send()
        .await;
    let res = client.get("/unbounded?$skip=18446744073709551615").send().await;
    assert_eq!(res.status, StatusCode::OK, "{:?}", res.body);
    assert_eq!((res.body["total"].clone(), res.body["data"].clone()), (json!(1), json!([])));
    mongo.database().drop().await.unwrap();
}

#[tokio::test]
async fn totals_are_optional() {
    let Some(mongo) = database().await else { return };
    let app = app(&mongo, Hooks::new()).await;
    let client = TestClient::new(app.router());
    let user = ObjectId::new().to_hex();
    for name in ["a", "b", "c"] {
        client.post("/orders").json(&json!({ "name": name, "amount": 1, "userId": user })).send().await;
    }
    let res = client.get("/uncounted?$sort[name]=1").send().await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(res.body.get("total").is_none(), "{:?}", res.body);
    assert_eq!(res.body["data"].as_array().unwrap().len(), 2);
    let res = client.get("/uncounted?$limit=0").send().await;
    assert_eq!(res.body, json!({ "limit": 0, "skip": 0, "data": [] }));

    // Without a count and with `$limit=0` nothing runs: a filter the server
    // would refuse doesn't fail. With a count it does.
    let collection = mongo.collection::<Document>("orders");
    let refused = Some(doc! { "$refused": 1 });
    let uncounted = QuerySpec::new().count_total(false);
    let counted = QuerySpec::new();
    let limit0 = steelhook::ListQuery::parse(&json!({ "$limit": 0 }), &uncounted).unwrap();
    let page = paginate(&collection, &limit0, refused.clone(), None).await.unwrap();
    assert_eq!((page.total, page.data.len()), (None, 0));
    let counted0 = steelhook::ListQuery::parse(&json!({ "$limit": 0 }), &counted).unwrap();
    assert!(paginate(&collection, &counted0, refused.clone(), None).await.is_err(), "the count ran");

    // The same with a session.
    let tx = Transaction::start(mongo.client()).await.unwrap();
    let mut session = tx.session().await;
    let page = paginate(&collection, &limit0, refused, Some(&mut *session)).await.unwrap();
    assert_eq!((page.total, page.data.len()), (None, 0));
    let all = steelhook::ListQuery::parse(&json!({}), &uncounted).unwrap();
    let page = paginate(&collection, &all, None, Some(&mut *session)).await.unwrap();
    assert_eq!((page.total, page.data.len()), (None, 3));
    let page =
        paginate(&collection, &steelhook::ListQuery::parse(&json!({}), &counted).unwrap(), None, Some(&mut *session))
            .await
            .unwrap();
    assert_eq!((page.total, page.data.len()), (Some(3), 3));
    drop(session);
    tx.abort().await.unwrap();
    mongo.database().drop().await.unwrap();
}

#[tokio::test]
async fn scope_restricts_id_lookups() {
    let Some(mongo) = database().await else { return };
    let (me, other) = (ObjectId::new(), ObjectId::new());
    let hooks = Hooks::new().before(hook_fn(move |ctx| {
        Box::pin(async move {
            if ctx.params.header("x-user").is_some() {
                ctx.params.restrict(Filter::Condition {
                    field: "userId".into(),
                    op: Op::Eq,
                    value: QueryValue::Id(me.to_hex()),
                });
            }
            Ok(())
        })
    }));
    let client = TestClient::new(app(&mongo, hooks).await.router());
    let mut ids = Vec::new();
    for (name, user) in [("mine", me), ("theirs", other)] {
        let res =
            client.post("/orders").json(&json!({ "name": name, "amount": 1, "userId": user.to_hex() })).send().await;
        ids.push(res.body["_id"].as_str().unwrap().to_owned());
    }
    let (mine, theirs) = (format!("/orders/{}", ids[0]), format!("/orders/{}", ids[1]));
    let original = client.get(&theirs).send().await.body;

    assert_eq!(client.get(&theirs).header("x-user", "1").send().await.status, StatusCode::NOT_FOUND);
    let res = client.patch(&theirs).header("x-user", "1").json(&json!({ "amount": 2 })).send().await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
    assert_eq!(client.delete(&theirs).header("x-user", "1").send().await.status, StatusCode::NOT_FOUND);
    assert_eq!(client.get(&theirs).send().await.body, original, "unchanged");

    assert_eq!(client.get(&mine).header("x-user", "1").send().await.status, StatusCode::OK);
    let res = client.patch(&mine).header("x-user", "1").json(&json!({ "amount": 2 })).send().await;
    assert_eq!((res.status, res.body["amount"].clone()), (StatusCode::OK, json!(2)));
    assert_eq!(client.delete(&mine).header("x-user", "1").send().await.status, StatusCode::OK);
    assert_eq!(names(&mongo).await, ["theirs"]);
    mongo.database().drop().await.unwrap();
}

#[tokio::test]
async fn an_empty_or_scope_matches_nothing() {
    let Some(mongo) = database().await else { return };
    let hooks = Hooks::new().before(hook_fn(|ctx| {
        Box::pin(async move {
            // "Any of the caller's teams", for a caller with none.
            ctx.params.restrict(Filter::Or(Vec::new()));
            Ok(())
        })
    }));
    let app = app(&mongo, hooks).await;
    let client = TestClient::new(app.router());
    let user = ObjectId::new().to_hex();
    let res = client.post("/unbounded").json(&json!({ "name": "book", "amount": 1, "userId": user })).send().await;
    let id = res.body["_id"].as_str().unwrap().to_owned();
    let res = client.get("/orders").send().await;
    assert_eq!(res.status, StatusCode::OK, "{:?}", res.body);
    assert_eq!((res.body["total"].clone(), res.body["data"].clone()), (json!(0), json!([])));
    assert_eq!(client.get(&format!("/orders/{id}")).send().await.status, StatusCode::NOT_FOUND);
    mongo.database().drop().await.unwrap();
}

#[tokio::test]
async fn write_conflicts_are_409() {
    let Some(mongo) = database().await else { return };
    mongo.database().create_collection("orders").await.unwrap();
    let hooks = Hooks::new().around(TransactionHook::new(mongo.client().clone()));
    let app = app(&mongo, hooks).await;
    let client = TestClient::new(app.router());
    let res = client
        .post("/orders")
        .json(&json!({ "name": "book", "amount": 1, "userId": ObjectId::new().to_hex() }))
        .send()
        .await;
    let id = ObjectId::parse_str(res.body["_id"].as_str().unwrap()).unwrap();

    // Another transaction writes the order first and hasn't committed.
    let first = Transaction::start(mongo.client()).await.unwrap();
    let orders = mongo.collection::<Document>("orders");
    orders
        .update_one(doc! { "_id": id }, doc! { "$set": { "amount": 5_i64 } })
        .session(&mut *first.session().await)
        .await
        .unwrap();

    let res = client.patch(&format!("/orders/{id}")).json(&json!({ "amount": 7 })).send().await;
    assert_eq!(res.status, StatusCode::CONFLICT, "{:?}", res.body);
    assert_eq!(res.body["message"], "The record was changed by another operation; try again");
    assert!(!res.body.to_string().contains("112"), "driver details stay out of responses");

    first.commit().await.unwrap();
    let amount = orders.find_one(doc! { "_id": id }).await.unwrap().unwrap().get_i64("amount").unwrap();
    assert_eq!(amount, 5, "the winner's write stands");
    mongo.database().drop().await.unwrap();
}

/// After hooks that fail on an amount of 13 (after the insert), and an error
/// hook that recovers.
fn unlucky_but_recovered() -> Hooks {
    Hooks::new()
        .after(hook_fn(|ctx| {
            Box::pin(async move {
                if ctx.result.as_ref().is_some_and(|r| r["amount"].as_i64() == Some(13)) {
                    return Err(Error::bad_request("Unlucky"));
                }
                Ok(())
            })
        }))
        .error(hook_fn(|ctx| {
            Box::pin(async move {
                ctx.error = None;
                ctx.result = Some(json!({ "recovered": true }));
                Ok(())
            })
        }))
}

#[tokio::test]
async fn transaction_placement_and_recovery() {
    let Some(mongo) = database().await else { return };
    mongo.database().create_collection("orders").await.unwrap();
    let user = ObjectId::new().to_hex();

    // On the service, with the recovering error hook: the transaction sees
    // the failure and aborts, then the call is recovered. Nothing is written.
    let service_level = unlucky_but_recovered().around(TransactionHook::new(mongo.client().clone()));
    let app = app_with(&mongo, service_level, Hooks::new()).await;
    let res = app
        .service("orders")
        .create(json!({ "name": "service", "amount": 13, "userId": user }), Params::internal())
        .await;
    assert_eq!(res.unwrap(), json!({ "recovered": true }));
    assert!(names(&mongo).await.is_empty(), "aborted");

    // On the app, outside the service's error hooks: the transaction sees the
    // recovered success and commits the partial write.
    let app_level = Hooks::new().around(TransactionHook::new(mongo.client().clone()));
    let app = app_with(&mongo, unlucky_but_recovered(), app_level).await;
    let res =
        app.service("orders").create(json!({ "name": "app", "amount": 13, "userId": user }), Params::internal()).await;
    assert_eq!(res.unwrap(), json!({ "recovered": true }));
    assert_eq!(names(&mongo).await, ["app"], "committed");
    mongo.database().drop().await.unwrap();
}
