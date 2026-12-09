//! Runs against a MongoDB replica set when `STEELHOOK_MONGODB_URI` is set
//! (transactions need a replica set); skipped otherwise.

use bson::oid::ObjectId;
use bson::{Document, doc};
use http::StatusCode;
use mongodb::options::IndexOptions;
use mongodb::{Collection, IndexModel};
use serde::{Deserialize, Serialize};
use serde_json::json;
use steelhook::testing::TestClient;
use steelhook::{App, Error, FieldType, Hooks, Page, Params, QuerySpec, Result, Service, hook_fn};
use steelhook_mongodb::{Mongo, MongoErrorExt, Transaction, TransactionHook, paginate, plain_json, run_transaction};

async fn database() -> Option<Mongo> {
    let uri = std::env::var("STEELHOOK_MONGODB_URI").ok()?;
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
}

impl Service for Orders {
    type Id = ObjectId;
    type Item = Order;
    type List = Page<Order>;
    type Create = NewOrder;
    type Patch = serde_json::Value;

    async fn find(&self, params: &Params) -> Result<Page<Order>> {
        let spec = QuerySpec::new()
            .field("name", FieldType::String)
            .field("amount", FieldType::Integer)
            .field("userId", FieldType::Id)
            .field("createdAt", FieldType::DateTime)
            .max_limit(2);
        let query = params.list_query(&spec)?;
        let base = params.header("x-only-small").map(|_| doc! { "amount": { "$lt": 100_i64 } });
        paginate(&self.collection, &query, base, None).await
    }

    async fn get(&self, id: ObjectId, _params: &Params) -> Result<Order> {
        self.collection
            .find_one(doc! { "_id": id })
            .await
            .map_mongo_err()?
            .ok_or_else(|| Error::not_found("No such order"))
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
        .service_with("orders", Orders { collection }, |s| s.hooks(hooks))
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

    let spec = QuerySpec::new().field("name", FieldType::String);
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
