use std::sync::{Arc, Mutex};

use http::{HeaderName, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use steelhook::rest::Format;
use steelhook::testing::TestClient;
use steelhook::{
    App, AroundHook, Error, FieldType, Filter, Hook, HookContext, Hooks, Next, Op, Page, Params, Provider, QuerySpec,
    QueryValue, Result, Service, around_fn, hook_fn,
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct Todo {
    id: u64,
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
    done: Option<bool>,
    title: Option<String>,
}

#[derive(Default)]
struct Todos {
    items: Mutex<Vec<Todo>>,
    log: Log,
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<String>>>);

impl Log {
    fn push(&self, entry: impl Into<String>) {
        self.0.lock().unwrap().push(entry.into());
    }
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

fn spec() -> QuerySpec {
    QuerySpec::new().field("done", FieldType::Boolean).field("title", FieldType::String).max_limit(3)
}

impl Todos {
    fn find_item(&self, id: u64) -> Result<Todo> {
        self.items.lock().unwrap().iter().find(|t| t.id == id).cloned().ok_or_else(|| Error::not_found("No such todo"))
    }
}

impl Service for Todos {
    type Id = u64;
    type Item = Todo;
    type Create = NewTodo;
    type Patch = TodoPatch;

    async fn find(&self, params: &Params) -> Result<Page<Todo>> {
        self.log.push("find");
        let query = params.list_query(&spec())?;
        let items = self.items.lock().unwrap();
        let matching: Vec<Todo> = items
            .iter()
            .filter(|t| {
                let Filter::And(conds) = &query.filter else { return true };
                conds.iter().all(|c| match c {
                    Filter::Condition { field, op: Op::Eq, value: QueryValue::Bool(b) } if field == "done" => {
                        t.done == *b
                    }
                    _ => true,
                })
            })
            .cloned()
            .collect();
        let data = matching.iter().skip(query.skip as usize).take(query.limit as usize).cloned().collect();
        Ok(Page { total: matching.len() as u64, limit: query.limit, skip: query.skip, data })
    }

    async fn get(&self, id: u64, params: &Params) -> Result<Todo> {
        self.log.push(format!("get:{:?}", params.provider));
        self.find_item(id)
    }

    async fn create(&self, data: NewTodo, _params: &Params) -> Result<Todo> {
        self.log.push("create");
        if data.title.is_empty() {
            return Err(Error::bad_request("A title is required").with_errors(json!({ "title": "required" })));
        }
        let mut items = self.items.lock().unwrap();
        let todo = Todo { id: items.len() as u64 + 1, title: data.title, done: false };
        items.push(todo.clone());
        Ok(todo)
    }

    async fn patch(&self, id: u64, data: TodoPatch, _params: &Params) -> Result<Todo> {
        self.log.push("patch");
        let mut items = self.items.lock().unwrap();
        let todo = items.iter_mut().find(|t| t.id == id).ok_or_else(|| Error::not_found("No such todo"))?;
        if let Some(done) = data.done {
            todo.done = done;
        }
        if let Some(title) = data.title {
            todo.title = title;
        }
        Ok(todo.clone())
    }
}

struct Record(Log, &'static str);

impl Hook for Record {
    async fn run(&self, ctx: &mut HookContext) -> Result<()> {
        self.0.push(format!("{}:{}", self.1, ctx.method));
        Ok(())
    }
}

struct Wrap(Log, &'static str);

impl AroundHook for Wrap {
    async fn run(&self, ctx: &mut HookContext, next: Next) -> Result<()> {
        self.0.push(format!("{}:in", self.1));
        let outcome = next.run(ctx).await;
        self.0.push(format!("{}:out:{}", self.1, if outcome.is_ok() { "ok" } else { "err" }));
        outcome
    }
}

#[derive(Deserialize)]
struct Rename {
    prefix: String,
}

fn app_with(log: &Log, service_hooks: Hooks, app_hooks: Hooks) -> App {
    let todos = Todos { log: log.clone(), ..Default::default() };
    App::builder()
        .service_with("todos", todos, |s| {
            s.method("prefix_all", |svc: Arc<Todos>, input: Rename, _params| async move {
                let mut items = svc.items.lock().unwrap();
                for t in items.iter_mut() {
                    t.title = format!("{}{}", input.prefix, t.title);
                }
                Ok(json!({ "renamed": items.len() }))
            })
            .method("whoami", |_svc: Arc<Todos>, _input: Value, params: Params| async move {
                Ok(json!({ "external": params.is_external(), "has_app": params.app().is_some() }))
            })
            .hooks(service_hooks)
        })
        .hooks(app_hooks)
        .build()
}

fn plain_app() -> (App, Log) {
    let log = Log::default();
    (app_with(&log, Hooks::new(), Hooks::new()), log)
}

#[tokio::test]
async fn crud_over_rest() {
    let (app, _) = plain_app();
    let client = TestClient::new(app.router());

    let res = client.post("/todos").json(&json!({ "title": "Buy milk" })).send().await;
    assert_eq!(res.status, StatusCode::CREATED);
    assert_eq!(res.body, json!({ "id": 1, "title": "Buy milk", "done": false }));
    client.post("/todos").json(&json!({ "title": "Water the plants" })).send().await;

    let res = client.patch("/todos/2").json(&json!({ "done": true })).send().await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(res.body["done"], true);

    let res = client.get("/todos/1").send().await;
    assert_eq!(res.body["title"], "Buy milk");

    let res = client.get("/todos?done=true").send().await;
    assert_eq!(
        res.body,
        json!({ "total": 1, "limit": 3, "skip": 0, "data": [{ "id": 2, "title": "Water the plants", "done": true }] })
    );

    let res = client.get("/todos?$limit=100").send().await;
    assert_eq!(res.body["limit"], 3, "page size is capped by the spec");
}

#[tokio::test]
async fn request_errors() {
    let (app, _) = plain_app();
    let client = TestClient::new(app.router());

    let cases = [
        (client.get("/todos/9").send().await, 404, "NotFound"),
        (client.get("/todos/abc").send().await, 400, "BadRequest"),
        (client.delete("/todos/1").send().await, 405, "MethodNotAllowed"),
        (client.get("/todos?secret=1").send().await, 400, "BadRequest"),
        (client.post("/todos").raw_body("{not json").send().await, 400, "BadRequest"),
        (client.post("/todos").json(&json!({ "title": 5 })).send().await, 400, "BadRequest"),
        (client.post("/todos").json(&json!({ "title": "x", "admin": true })).send().await, 400, "BadRequest"),
        (client.post("/todos/nope").json(&json!({})).send().await, 405, "MethodNotAllowed"),
    ];
    for (res, status, name) in cases {
        assert_eq!(res.status.as_u16(), status, "{:?}", res.body);
        assert_eq!(res.body["name"], name);
        assert_eq!(res.body["status"], status);
    }

    let res = client.post("/todos").json(&json!({ "title": "" })).send().await;
    assert_eq!(
        res.body,
        json!({ "name": "BadRequest", "message": "A title is required", "status": 400, "errors": { "title": "required" } })
    );
}

#[tokio::test]
async fn body_limit() {
    let app = App::builder().service("todos", Todos::default()).body_limit(64).build();
    let res = TestClient::new(app.router()).post("/todos").json(&json!({ "title": "x".repeat(100) })).send().await;
    assert_eq!(res.status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn hooks_run_in_order() {
    let log = Log::default();
    let app_hooks = Hooks::new()
        .around(Wrap(log.clone(), "app-around"))
        .before(Record(log.clone(), "app-before"))
        .after(Record(log.clone(), "app-after"));
    let service_hooks = Hooks::new()
        .around(Wrap(log.clone(), "svc-around"))
        .before(Record(log.clone(), "svc-before"))
        .after(Record(log.clone(), "svc-after"))
        .after_on(["patch"], Record(log.clone(), "patch-only"));
    let app = app_with(&log, service_hooks, app_hooks);
    app.service("todos").create(json!({ "title": "a" }), Params::internal()).await.unwrap();
    assert_eq!(
        log.take(),
        [
            "app-around:in",
            "svc-around:in",
            "app-before:create",
            "svc-before:create",
            "create",
            "svc-after:create",
            "app-after:create",
            "svc-around:out:ok",
            "app-around:out:ok",
        ]
    );
}

#[tokio::test]
async fn before_hook_result_skips_the_method() {
    let log = Log::default();
    let hooks = Hooks::new().before_on(
        ["get"],
        hook_fn(|ctx| {
            Box::pin(async move {
                ctx.set_result(&json!({ "id": 0, "title": "cached", "done": false }))?;
                Ok(())
            })
        }),
    );
    let app = app_with(&log, hooks, Hooks::new());
    let res = app.service("todos").get(1, Params::internal()).await.unwrap();
    assert_eq!(res["title"], "cached");
    assert!(log.take().is_empty(), "service method did not run");
}

#[tokio::test]
async fn error_hooks_see_and_can_recover_errors() {
    let log = Log::default();
    let hooks = Hooks::new()
        .error(hook_fn(|ctx| {
            Box::pin(async move {
                if ctx.error.as_ref().is_some_and(|e| e.status() == StatusCode::NOT_FOUND) && ctx.method.name() == "get"
                {
                    ctx.error = None;
                    ctx.result = Some(json!({ "fallback": true }));
                }
                Ok(())
            })
        }))
        .error_on(["patch"], hook_fn(|_ctx| Box::pin(async move { Err(Error::conflict("replaced")) })));
    let app = app_with(&log, hooks, Hooks::new());
    let todos = app.service("todos");

    assert_eq!(todos.get(42, Params::internal()).await.unwrap(), json!({ "fallback": true }));
    let err = todos.patch(42, json!({ "done": true }), Params::internal()).await.unwrap_err();
    assert_eq!(err.message(), "replaced");
}

#[tokio::test]
async fn failing_before_hook_stops_the_call() {
    let log = Log::default();
    let hooks = Hooks::new()
        .around(Wrap(log.clone(), "around"))
        .before(hook_fn(|ctx| {
            Box::pin(
                async move { if ctx.params.is_external() { Err(Error::forbidden("Internal only")) } else { Ok(()) } },
            )
        }))
        .after(Record(log.clone(), "after"));
    let app = app_with(&log, hooks, Hooks::new());
    let res = TestClient::new(app.router()).post("/todos").json(&json!({ "title": "x" })).send().await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert_eq!(log.take(), ["around:in", "around:out:err"]);
}

#[tokio::test]
async fn around_hook_closure_can_change_the_response() {
    let hooks = Hooks::new().around(around_fn(|ctx, next| {
        Box::pin(async move {
            next.run(ctx).await?;
            ctx.status = Some(StatusCode::ACCEPTED);
            ctx.response_headers.insert("x-handled", "yes".parse().unwrap());
            Ok(())
        })
    }));
    let (app, _) = (app_with(&Log::default(), hooks, Hooks::new()), ());
    let res = TestClient::new(app.router()).post("/todos").json(&json!({ "title": "x" })).send().await;
    assert_eq!(res.status, StatusCode::ACCEPTED);
    assert_eq!(res.headers["x-handled"], "yes");
}

#[tokio::test]
async fn custom_methods() {
    let (app, _) = plain_app();
    let client = TestClient::new(app.router());
    client.post("/todos").json(&json!({ "title": "a" })).send().await;

    let res = client.post("/todos/prefix_all").json(&json!({ "prefix": "Re: " })).send().await;
    assert_eq!((res.status, res.body.clone()), (StatusCode::OK, json!({ "renamed": 1 })));
    assert_eq!(client.get("/todos/1").send().await.body["title"], "Re: a");

    let res = client.post("/todos/prefix_all").json(&json!({})).send().await;
    assert_eq!(res.status, StatusCode::BAD_REQUEST, "data is deserialized");

    let res = client.post("/todos/whoami").send().await;
    assert_eq!(res.body, json!({ "external": true, "has_app": true }));
    let internal = app.service("todos").method("whoami", json!(null), Params::internal()).await.unwrap();
    assert_eq!(internal, json!({ "external": false, "has_app": true }));
}

struct HeaderFormat(HeaderName);

impl Format for HeaderFormat {
    fn method_header(&self) -> Option<&HeaderName> {
        Some(&self.0)
    }
    fn error(&self, error: &Error) -> axum::response::Response {
        steelhook::rest::json_response(error.status(), &json!({ "error": error.message() }))
    }
}

#[tokio::test]
async fn formats_can_use_a_method_header() {
    let app = App::builder()
        .service_with("todos", Todos::default(), |s| {
            s.method("count", |svc: Arc<Todos>, _: Value, _| async move { Ok(svc.items.lock().unwrap().len()) })
        })
        .format(HeaderFormat(HeaderName::from_static("x-call")))
        .build();
    let client = TestClient::new(app.router());
    let res = client.post("/todos").header("x-call", "count").json(&json!({})).send().await;
    assert_eq!(res.body, json!(0));
    let res = client.get("/todos/zz").send().await;
    assert_eq!(res.body, json!({ "error": "Invalid id `zz`" }));
}

#[tokio::test]
async fn internal_calls_run_hooks_and_services_can_call_each_other() {
    let log = Log::default();
    let app = app_with(&log, Hooks::new().before(Record(log.clone(), "hook")), Hooks::new());
    app.service("todos").create(json!({ "title": "a" }), Params::internal()).await.unwrap();
    let todo: Todo = app.service("todos").call_as("get", Some("1".into()), None, Params::internal()).await.unwrap();
    assert_eq!(todo.title, "a");
    assert_eq!(log.take(), ["hook:create", "create", "hook:get", "get:Internal"]);

    let mut external = Params::internal();
    external.provider = Provider::Rest;
    app.service("todos").get(1, external).await.unwrap();
    assert_eq!(log.take(), ["hook:get", "get:Rest"]);

    let err = app.service("missing").find(Params::internal()).await.unwrap_err();
    assert_eq!(err.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn results_are_transformed_before_after_hooks() {
    fn upper_titles(v: &mut Value) {
        if let Some(Value::String(t)) = v.get_mut("title") {
            *t = t.to_uppercase();
        }
    }
    let seen = Log::default();
    let seen_in_hook = seen.clone();
    let app = App::builder()
        .service_with("todos", Todos::default(), |s| {
            s.hooks(Hooks::new().after(hook_fn(move |ctx| {
                let seen = seen_in_hook.clone();
                Box::pin(async move {
                    seen.push(ctx.result.as_ref().unwrap()["title"].as_str().unwrap());
                    Ok(())
                })
            })))
        })
        .transform_results(upper_titles)
        .build();
    let res = app.service("todos").create(json!({ "title": "hi" }), Params::internal()).await.unwrap();
    assert_eq!(res["title"], "HI");
    assert_eq!(seen.take(), ["HI"]);
}

#[tokio::test]
async fn server_errors_hide_details() {
    let hooks = Hooks::new()
        .before(hook_fn(|_| Box::pin(async { Err(Error::internal(std::io::Error::other("db password is hunter2"))) })));
    let app = app_with(&Log::default(), hooks, Hooks::new());
    let res = TestClient::new(app.router()).get("/todos").send().await;
    assert_eq!(res.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(res.body, json!({ "name": "InternalError", "message": "Internal server error", "status": 500 }));
}

#[test]
#[should_panic(expected = "mounted twice")]
fn duplicate_paths_are_refused() {
    App::builder().service("todos", Todos::default()).service("/todos/", Todos::default());
}

#[test]
#[should_panic(expected = "standard method name")]
fn custom_methods_cannot_shadow_standard_ones() {
    App::builder().service_with("todos", Todos::default(), |s| {
        s.method("find", |_: Arc<Todos>, _: Value, _| async move { Ok(()) })
    });
}

#[tokio::test]
async fn nested_paths() {
    let app = App::builder().service("admin", Todos::default()).service("admin/todos", Todos::default()).build();
    let client = TestClient::new(app.router());
    client.post("/admin/todos").json(&json!({ "title": "nested" })).send().await;
    assert_eq!(client.get("/admin/todos").send().await.body["total"], 1);
    assert_eq!(client.get("/admin").send().await.body["total"], 0);
}

struct Tags {
    names: Vec<&'static str>,
    log: Log,
}

fn endpoint_app(log: &Log) -> App {
    let tags = Tags { names: vec!["home", "work"], log: log.clone() };
    App::builder()
        .hooks(Hooks::new().before(Record(log.clone(), "app-before")).after(Record(log.clone(), "app-after")))
        .endpoint("tags", tags, |e| {
            e.find(|tags: Arc<Tags>, _params| async move {
                tags.log.push("find");
                Ok(tags.names.clone())
            })
            .get(|tags: Arc<Tags>, index: usize, _params| async move {
                tags.names.get(index).copied().ok_or_else(|| Error::not_found(format!("No tag {index}")))
            })
            .create(|_tags: Arc<Tags>, data: NewTodo, _params| async move { Ok(json!({ "created": data.title })) })
            .method("count", |tags: Arc<Tags>, _data: Value, _params| async move { Ok(tags.names.len()) })
            .hooks(Hooks::new().before(Record(log.clone(), "endpoint-before")))
        })
        .build()
}

#[tokio::test]
async fn endpoint_returns_any_shape_through_hooks() {
    let log = Log::default();
    let client = TestClient::new(endpoint_app(&log).router());

    let res = client.get("/tags").send().await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(res.body, json!(["home", "work"]), "a plain list, not a page");
    assert_eq!(log.take(), ["app-before:find", "endpoint-before:find", "find", "app-after:find"]);

    assert_eq!(client.get("/tags/1").send().await.body, json!("work"));
    let res = client.post("/tags").json(&json!({ "title": "gym" })).send().await;
    assert_eq!((res.status, res.body), (StatusCode::CREATED, json!({ "created": "gym" })));
    assert_eq!(client.post("/tags/count").json(&json!({})).send().await.body, json!(2));
}

#[tokio::test]
async fn endpoint_offers_only_registered_methods() {
    let log = Log::default();
    let client = TestClient::new(endpoint_app(&log).router());
    for (res, status) in [
        (client.get("/tags/9").send().await, 404),
        (client.get("/tags/abc").send().await, 400),
        (client.post("/tags").json(&json!({ "title": 5 })).send().await, 400),
        (client.patch("/tags/1").json(&json!({})).send().await, 405),
        (client.delete("/tags/1").send().await, 405),
        (client.post("/tags/nope").json(&json!({})).send().await, 405),
    ] {
        assert_eq!(res.status.as_u16(), status, "{:?}", res.body);
    }
}
