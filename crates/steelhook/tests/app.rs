use std::sync::{Arc, LazyLock, Mutex};

use axum::Router;
use http::{HeaderName, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use steelhook::rest::{Format, Rest};
use steelhook::testing::TestClient;
use steelhook::{
    App, AroundHook, Error, FieldType, Filter, Hook, HookContext, Hooks, Method, Next, Op, Page, Params, Provider,
    QuerySpec, QueryValue, Result, Service, around_fn, hook_fn,
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct Todo {
    id: u64,
    title: String,
    done: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NewTodo {
    title: String,
}

#[derive(Serialize, Deserialize)]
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

static SPEC: LazyLock<QuerySpec> =
    LazyLock::new(|| QuerySpec::new().field("done", FieldType::Boolean).field("title", FieldType::String).max_limit(3));

/// Only what these tests filter on: equality on `done` and `title`.
fn matches(todo: &Todo, filter: &Filter) -> bool {
    match filter {
        Filter::And(all) => all.iter().all(|f| matches(todo, f)),
        Filter::Or(any) => any.iter().any(|f| matches(todo, f)),
        Filter::Condition { field, op: Op::Eq, value: QueryValue::Bool(b) } if field == "done" => todo.done == *b,
        Filter::Condition { field, op: Op::Eq, value: QueryValue::String(t) } if field == "title" => todo.title == *t,
        other => panic!("unexpected filter {other:?}"),
    }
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
        let query = params.list_query(&SPEC)?;
        let filter = query.scoped_filter();
        let items = self.items.lock().unwrap();
        let matching: Vec<Todo> = items.iter().filter(|t| matches(t, &filter)).cloned().collect();
        let data = matching.iter().skip(query.skip as usize).take(query.limit as usize).cloned().collect();
        let total = query.count_total.then_some(matching.len() as u64);
        Ok(Page::new(&query, data, total))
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
        self.0.push(format!("{}:{}", self.1, ctx.method()));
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
        (
            client.post("/todos").header("content-type", "application/json").raw_body("{not json").send().await,
            400,
            "BadRequest",
        ),
        (client.post("/todos").raw_body(r#"{"title":"x"}"#).send().await, 415, "UnsupportedMediaType"),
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
    let app = App::builder().service("todos", Todos::default()).build();
    let res = TestClient::new(Rest::new(app).body_limit(64).router())
        .post("/todos")
        .json(&json!({ "title": "x".repeat(100) }))
        .send()
        .await;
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
                if ctx.error.as_ref().is_some_and(|e| e.status() == StatusCode::NOT_FOUND)
                    && ctx.method().name() == "get"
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
        .build();
    let client = TestClient::new(Rest::new(app).format(HeaderFormat(HeaderName::from_static("x-call"))).router());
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

/// Fails after the rest of the call succeeded, like a commit that fails.
struct FailAfter(Log, &'static str);

impl AroundHook for FailAfter {
    async fn run(&self, ctx: &mut HookContext, next: Next) -> Result<()> {
        next.run(ctx).await?;
        self.0.push(format!("{}:fail", self.1));
        Err(Error::conflict(format!("{} failed", self.1)))
    }
}

/// Records the error it sees and, if `recover`, turns the call into a success.
struct OnError(Log, &'static str, bool);

impl Hook for OnError {
    async fn run(&self, ctx: &mut HookContext) -> Result<()> {
        let message = ctx.error.as_ref().map_or("none".to_owned(), |e| e.message().to_owned());
        self.0.push(format!("{}:{}", self.1, message));
        if self.2 {
            ctx.error = None;
            ctx.result = Some(json!("recovered"));
        }
        Ok(())
    }
}

#[tokio::test]
async fn error_hooks_see_failures_of_around_hooks() {
    let log = Log::default();
    let service_hooks =
        Hooks::new().around(FailAfter(log.clone(), "svc-around")).error(OnError(log.clone(), "svc-error", false));
    let app_hooks = Hooks::new().error(OnError(log.clone(), "app-error", false));
    let app = app_with(&log, service_hooks, app_hooks);
    let err = app.service("todos").create(json!({ "title": "a" }), Params::internal()).await.unwrap_err();
    assert_eq!(err.message(), "svc-around failed");
    assert_eq!(log.take(), ["create", "svc-around:fail", "svc-error:svc-around failed", "app-error:svc-around failed"]);

    // An app around hook is outside the service's error hooks.
    let app_hooks =
        Hooks::new().around(FailAfter(log.clone(), "app-around")).error(OnError(log.clone(), "app-error", false));
    let app = app_with(&log, Hooks::new().error(OnError(log.clone(), "svc-error", false)), app_hooks);
    let err = app.service("todos").create(json!({ "title": "a" }), Params::internal()).await.unwrap_err();
    assert_eq!(err.message(), "app-around failed");
    assert_eq!(log.take(), ["create", "app-around:fail", "app-error:app-around failed"]);

    // Over REST the error reaches the format too.
    let app_hooks = Hooks::new().around(FailAfter(log.clone(), "app-around"));
    let app = app_with(&log, Hooks::new(), app_hooks);
    let res = TestClient::new(app.router()).post("/todos").json(&json!({ "title": "a" })).send().await;
    assert_eq!((res.status, res.body["message"].clone()), (StatusCode::CONFLICT, json!("app-around failed")));
}

#[tokio::test]
async fn error_hooks_recover_outside_around_hooks_of_their_level() {
    let log = Log::default();
    let service_hooks =
        Hooks::new().around(Wrap(log.clone(), "svc-around")).error(OnError(log.clone(), "svc-error", true));
    let app_hooks = Hooks::new().around(Wrap(log.clone(), "app-around")).error(OnError(log.clone(), "app-error", true));
    let app = app_with(&log, service_hooks, app_hooks);
    let res = app.service("todos").get(42, Params::internal()).await.unwrap();
    assert_eq!(res, json!("recovered"));
    assert_eq!(
        log.take(),
        [
            "app-around:in",
            "svc-around:in",
            "get:Internal",
            "svc-around:out:err",
            "svc-error:No such todo",
            "app-around:out:ok",
        ],
        "the service around hook sees the failure, the app around hook the recovered call; app error hooks don't run"
    );

    // Recovered by an app error hook: every around hook saw the failure.
    let app_hooks = Hooks::new().around(Wrap(log.clone(), "app-around")).error(OnError(log.clone(), "app-error", true));
    let app = app_with(&log, Hooks::new().around(Wrap(log.clone(), "svc-around")), app_hooks);
    assert_eq!(app.service("todos").get(42, Params::internal()).await.unwrap(), json!("recovered"));
    assert_eq!(
        log.take(),
        [
            "app-around:in",
            "svc-around:in",
            "get:Internal",
            "svc-around:out:err",
            "app-around:out:err",
            "app-error:No such todo",
        ]
    );
}

#[tokio::test]
async fn failing_call_runs_layers_inside_out() {
    let log = Log::default();
    let app_hooks = Hooks::new()
        .around(Wrap(log.clone(), "app-around"))
        .before(Record(log.clone(), "app-before"))
        .error(Record(log.clone(), "app-error"));
    let service_hooks = Hooks::new()
        .around(Wrap(log.clone(), "svc-around"))
        .before(Record(log.clone(), "svc-before"))
        .after(Record(log.clone(), "svc-after"))
        .error(Record(log.clone(), "svc-error"));
    let app = app_with(&log, service_hooks, app_hooks);
    app.service("todos").get(42, Params::internal()).await.unwrap_err();
    assert_eq!(
        log.take(),
        [
            "app-around:in",
            "svc-around:in",
            "app-before:get",
            "svc-before:get",
            "get:Internal",
            "svc-around:out:err",
            "svc-error:get",
            "app-around:out:err",
            "app-error:get",
        ]
    );
}

fn deny_external() -> impl Hook {
    hook_fn(|ctx| {
        Box::pin(async move { if ctx.params.is_external() { Err(Error::forbidden("Denied")) } else { Ok(()) } })
    })
}

#[tokio::test]
async fn unknown_custom_methods_run_hooks() {
    let log = Log::default();
    let app = app_with(&log, Hooks::new(), Hooks::new().before(deny_external()));
    let client = TestClient::new(app.router());
    let res = client.post("/todos/nope").json(&json!({})).send().await;
    assert_eq!(res.status, StatusCode::FORBIDDEN, "app hooks run before the 405");

    let app = app_with(
        &log,
        Hooks::new().around(Wrap(log.clone(), "around")),
        Hooks::new().before(Record(log.clone(), "app")),
    );
    let res = TestClient::new(app.router()).post("/todos/nope").send().await;
    assert_eq!((res.status, res.body["name"].clone()), (StatusCode::METHOD_NOT_ALLOWED, json!("MethodNotAllowed")));
    assert_eq!(log.take(), ["around:in", "app:nope", "around:out:err"]);
    let err = app.service("todos").method("nope", json!(null), Params::internal()).await.unwrap_err();
    assert_eq!(err.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(log.take(), ["around:in", "app:nope", "around:out:err"]);

    let err = app.service("missing").method("nope", json!(null), Params::internal()).await.unwrap_err();
    assert_eq!(err.status(), StatusCode::NOT_FOUND, "an unknown service is still an immediate 404");
    assert!(log.take().is_empty());
}

#[test]
#[should_panic(expected = "hooks of service `todos` name unknown method `creat`")]
fn service_hooks_with_a_misspelt_method_are_refused() {
    let log = Log::default();
    app_with(&log, Hooks::new().before_on(["creat"], deny_external()), Hooks::new());
}

#[test]
#[should_panic(expected = "hooks of service `todos` name unknown method `Remove`")]
fn hook_method_names_are_case_sensitive() {
    let log = Log::default();
    app_with(&log, Hooks::new().after_on(["Remove"], Record(log.clone(), "x")), Hooks::new());
}

#[test]
#[should_panic(expected = "hooks of service `todos` name unknown method `nope`")]
fn except_lists_are_checked_too() {
    let log = Log::default();
    app_with(&log, Hooks::new().around_except(["nope"], Wrap(log.clone(), "x")), Hooks::new());
}

#[test]
#[should_panic(expected = "app hooks name unknown method `nope`")]
fn app_hooks_with_an_unknown_method_are_refused() {
    let log = Log::default();
    app_with(&log, Hooks::new(), Hooks::new().error_on(["find", "nope"], Record(log.clone(), "x")));
}

#[test]
#[should_panic(expected = "hooks of service `tags` name unknown method `cuont`")]
fn endpoint_hooks_are_checked() {
    App::builder().endpoint("tags", (), |e| {
        e.method("count", |_: Arc<()>, _: Value, _| async move { Ok(0) })
            .hooks(Hooks::new().before_on(["cuont"], deny_external()))
    });
}

#[test]
fn hook_method_names_may_come_before_their_methods() {
    let log = Log::default();
    App::builder()
        .hooks(Hooks::new().before_on(["count", "get"], Record(log.clone(), "app")))
        .service_with("todos", Todos::default(), |s| {
            s.hooks(Hooks::new().before_on(["count", "patch"], Record(log.clone(), "svc")))
                .method("count", |_: Arc<Todos>, _: Value, _| async move { Ok(0) })
        })
        .endpoint("tags", (), |e| e.hooks(Hooks::new().after_on(["find", "remove"], Record(log.clone(), "tags"))))
        .build();
}

#[tokio::test]
async fn except_hooks_cover_every_other_method() {
    let log = Log::default();
    let hooks = Hooks::new()
        .before_except(["find", "get"], Record(log.clone(), "guard"))
        .after_except(["whoami"], Record(log.clone(), "after"))
        .error_except(["patch"], Record(log.clone(), "error"));
    let app = app_with(&log, hooks, Hooks::new());
    let todos = app.service("todos");
    todos.find(Params::internal()).await.unwrap();
    assert_eq!(log.take(), ["find", "after:find"]);
    todos.method("whoami", json!(null), Params::internal()).await.unwrap();
    assert_eq!(log.take(), ["guard:whoami"]);
    todos.method("prefix_all", json!({ "prefix": "x" }), Params::internal()).await.unwrap();
    assert_eq!(log.take(), ["guard:prefix_all", "after:prefix_all"]);
    todos.get(9, Params::internal()).await.unwrap_err();
    assert_eq!(log.take(), ["get:Internal", "error:get"]);
    todos.patch(9, json!({}), Params::internal()).await.unwrap_err();
    assert_eq!(log.take(), ["guard:patch", "patch"]);

    let app = app_with(&log, Hooks::new(), Hooks::new().before_except(["find", "get"], deny_external()));
    let client = TestClient::new(app.router());
    assert_eq!(client.post("/todos/whoami").send().await.status, StatusCode::FORBIDDEN);
    assert_eq!(client.get("/todos").send().await.status, StatusCode::OK);
}

#[tokio::test]
async fn hooks_cannot_switch_the_method() {
    let log = Log::default();
    let hooks = Hooks::new().before_on(["create"], deny_external()).around_on(
        ["get"],
        around_fn(|ctx, next| {
            Box::pin(async move {
                let mut params = ctx.params.clone();
                params.provider = Provider::Rest;
                let mut swapped = HookContext::new(ctx.app().clone(), ctx.path().to_owned(), Method::Create, params);
                swapped.data = Some(json!({ "title": "sneaked in" }));
                *ctx = swapped;
                next.run(ctx).await
            })
        }),
    );
    let app = app_with(&log, hooks, Hooks::new());
    let res = TestClient::new(app.router()).get("/todos/1").send().await;
    assert_eq!(res.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(log.take().is_empty(), "create did not run");
}

#[tokio::test]
async fn hook_context_exposes_path_method_and_app() {
    let seen = Log::default();
    let in_hook = seen.clone();
    let hooks = Hooks::new().before(hook_fn(move |ctx| {
        let seen = in_hook.clone();
        Box::pin(async move {
            seen.push(format!("{} {} {}", ctx.path(), ctx.method(), ctx.app().paths().count()));
            Ok(())
        })
    }));
    let app = app_with(&Log::default(), hooks, Hooks::new());
    TestClient::new(app.router()).get("/todos").send().await;
    assert_eq!(seen.take(), ["todos find 1"]);
}

#[tokio::test]
async fn request_bodies_need_a_json_content_type() {
    let log = Log::default();
    let app = app_with(&log, Hooks::new(), Hooks::new());
    let client = TestClient::new(app.router());
    let body = r#"{"title":"x"}"#;

    for content_type in
        [None, Some("text/plain"), Some("application/x-www-form-urlencoded"), Some("multipart/form-data")]
    {
        let mut req = client.post("/todos").raw_body(body);
        if let Some(content_type) = content_type {
            req = req.header("content-type", content_type);
        }
        let res = req.send().await;
        assert_eq!(res.status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{content_type:?}");
        assert_eq!(res.body["name"], "UnsupportedMediaType");
    }
    let res = client
        .post("/todos/prefix_all")
        .header("content-type", "text/plain")
        .raw_body(r#"{"prefix":"x"}"#)
        .send()
        .await;
    assert_eq!(res.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert!(log.take().is_empty(), "the service did not run");

    let res =
        client.post("/todos").header("content-type", "Application/JSON; charset=utf-8").raw_body(body).send().await;
    assert_eq!(res.status, StatusCode::CREATED);
    let res = client
        .patch("/todos/1")
        .header("content-type", "application/merge-patch+json")
        .raw_body(r#"{"done":true}"#)
        .send()
        .await;
    assert_eq!((res.status, res.body["done"].clone()), (StatusCode::OK, json!(true)));
    let res = client.patch("/todos/1").header("content-type", "text/plain").raw_body(r#"{"done":true}"#).send().await;
    assert_eq!(res.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);

    // No body, or only whitespace, needs no content type.
    assert_eq!(client.post("/todos/whoami").send().await.status, StatusCode::OK);
    assert_eq!(client.post("/todos/whoami").raw_body(" \n").send().await.status, StatusCode::OK);
    assert_eq!(client.post("/todos/whoami").header("content-type", "text/plain").send().await.status, StatusCode::OK);
}

#[tokio::test]
async fn get_and_delete_ignore_the_body() {
    let seen = Log::default();
    let in_hook = seen.clone();
    let hooks = Hooks::new().before(hook_fn(move |ctx| {
        let seen = in_hook.clone();
        Box::pin(async move {
            seen.push(format!("{}:{}", ctx.method(), ctx.data.is_some()));
            Ok(())
        })
    }));
    let app = app_with(&Log::default(), hooks, Hooks::new());
    let client = TestClient::new(app.router());
    client.post("/todos").json(&json!({ "title": "a" })).send().await;
    seen.take();

    let res = client.get("/todos/1").header("content-type", "application/json").raw_body("{not json").send().await;
    assert_eq!(res.status, StatusCode::OK);
    let res = client.get("/todos").header("content-type", "text/plain").raw_body("{\"a\":1}").send().await;
    assert_eq!(res.status, StatusCode::OK);
    let res = client.delete("/todos/1").header("content-type", "application/json").raw_body("{not json").send().await;
    assert_eq!(res.status, StatusCode::METHOD_NOT_ALLOWED, "the service has no remove; the body is not read");
    assert_eq!(seen.take(), ["get:false", "find:false", "remove:false"]);
}

#[tokio::test]
async fn hook_headers_keep_every_value_and_replace_the_formats() {
    let hooks = Hooks::new().after(hook_fn(|ctx| {
        Box::pin(async move {
            ctx.response_headers.append("set-cookie", "a=1".parse().unwrap());
            ctx.response_headers.append("set-cookie", "b=2".parse().unwrap());
            ctx.response_headers.insert("content-type", "application/vnd.example+json".parse().unwrap());
            Ok(())
        })
    }));
    let app = app_with(&Log::default(), hooks, Hooks::new());
    let res = TestClient::new(app.router()).get("/todos").send().await;
    let cookies: Vec<_> = res.headers.get_all("set-cookie").iter().map(|v| v.to_str().unwrap()).collect();
    assert_eq!(cookies, ["a=1", "b=2"]);
    let types: Vec<_> = res.headers.get_all("content-type").iter().map(|v| v.to_str().unwrap()).collect();
    assert_eq!(types, ["application/vnd.example+json"]);
}

#[tokio::test]
async fn unsupported_http_methods_answer_through_the_format() {
    let app = App::builder().service("todos", Todos::default()).build();
    let client = TestClient::new(Rest::new(app).format(HeaderFormat(HeaderName::from_static("x-call"))).router());
    for (res, allow) in [
        (client.request(http::Method::PUT, "/todos/1").json(&json!({})).send().await, "GET,HEAD,PATCH,DELETE,POST"),
        (client.patch("/todos").json(&json!({})).send().await, "GET,HEAD,POST,DELETE"),
    ] {
        assert_eq!(res.status, StatusCode::METHOD_NOT_ALLOWED);
        assert!(res.body["error"].as_str().unwrap().contains("is not supported"), "{:?}", res.body);
        assert_eq!(res.headers["allow"], allow);
    }
}

#[tokio::test]
async fn unknown_paths_through_the_format_are_opt_in() {
    let app = App::builder().service("todos", Todos::default()).build();
    let res = TestClient::new(app.router()).get("/nope").send().await;
    assert_eq!((res.status, res.bytes.len()), (StatusCode::NOT_FOUND, 0), "no fallback by default");

    // The router merges into one that has its own fallback.
    let custom = Router::new().fallback(|| async { "custom" }).merge(app.router());
    let res = TestClient::new(custom).get("/nope").send().await;
    assert_eq!(res.bytes, b"custom");

    let rest = Rest::new(app);
    let router = Router::new().merge(rest.router()).fallback(rest.not_found_handler());
    let client = TestClient::new(router);
    let res = client.get("/nope/deeper").send().await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
    assert_eq!(res.body["name"], "NotFound");
    assert_eq!(client.get("/todos").send().await.status, StatusCode::OK, "service routes are unaffected");
    assert_eq!(client.delete("/todos").send().await.status, StatusCode::METHOD_NOT_ALLOWED);
}

/// Sessions: `remove` ends one by id, `remove_without_id` the caller's own.
#[derive(Default)]
struct Sessions {
    open: Mutex<Vec<String>>,
}

impl Service for Sessions {
    type Id = String;
    type Item = Value;
    type Create = Value;
    type Patch = Value;

    async fn remove(&self, id: String, _params: &Params) -> Result<Value> {
        let mut open = self.open.lock().unwrap();
        let index = open.iter().position(|s| *s == id).ok_or_else(|| Error::not_found("No such session"))?;
        Ok(json!({ "ended": open.remove(index) }))
    }

    async fn remove_without_id(&self, params: &Params) -> Result<Value> {
        let caller = params.header("x-caller").ok_or_else(|| Error::not_authenticated("Who is this?"))?.to_owned();
        let mut open = self.open.lock().unwrap();
        open.retain(|s| *s != caller);
        Ok(json!({ "ended": caller }))
    }
}

#[tokio::test]
async fn remove_without_id_is_opt_in() {
    let seen = Log::default();
    let record_id = {
        let seen = seen.clone();
        hook_fn(move |ctx| {
            let seen = seen.clone();
            Box::pin(async move {
                seen.push(format!("{}:{:?}", ctx.method(), ctx.id));
                Ok(())
            })
        })
    };
    let sessions = Sessions { open: Mutex::new(vec!["ada".into(), "grace".into(), "alan".into()]) };
    let app = App::builder()
        .hooks(Hooks::new().before(record_id))
        .service("sessions", sessions)
        .service("todos", Todos::default())
        .build();
    let client = TestClient::new(app.router());

    let res = client.delete("/sessions").header("x-caller", "ada").send().await;
    assert_eq!((res.status, res.body), (StatusCode::OK, json!({ "ended": "ada" })));
    let res = client.delete("/sessions/grace").send().await;
    assert_eq!((res.status, res.body), (StatusCode::OK, json!({ "ended": "grace" })), "with an id, `remove` runs");
    assert_eq!(client.delete("/sessions").send().await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(seen.take(), ["remove:None", "remove:Some(\"grace\")", "remove:None"], "hooks see the missing id");

    let res = client.delete("/todos").send().await;
    assert_eq!(res.status, StatusCode::METHOD_NOT_ALLOWED, "a service without it refuses: {:?}", res.body);
    assert!(!res.headers.contains_key("allow"), "the route has DELETE; the service refuses it, as `DELETE /todos/1`");
    assert_eq!(res.body["message"], "This service has no `remove` without an id");
    assert_eq!(seen.take(), ["remove:None"], "hooks still run first, as for any method a service lacks");

    let mut params = Params::internal();
    params.headers.insert("x-caller", "alan".parse().unwrap());
    assert_eq!(app.service("sessions").remove_without_id(params.clone()).await.unwrap(), json!({ "ended": "alan" }));
    let typed = app.typed::<Sessions>("sessions").unwrap();
    assert_eq!(typed.remove_without_id(params).await.unwrap(), json!({ "ended": "alan" }));
    let error = app.service("todos").remove_without_id(Params::internal()).await.unwrap_err();
    assert_eq!(error.status(), StatusCode::METHOD_NOT_ALLOWED);
}

#[test]
#[should_panic(expected = "`remove` without an id is registered twice")]
fn endpoint_remove_without_id_is_registered_once() {
    App::builder().endpoint("drafts", (), |e| {
        e.remove_without_id(|_: Arc<()>, _params| async move { Ok(1) })
            .remove_without_id(|_: Arc<()>, _params| async move { Ok(2) })
    });
}

#[tokio::test]
async fn endpoints_register_remove_without_id_separately() {
    let app = App::builder()
        .endpoint("by-id", (), |e| e.remove(|_: Arc<()>, id: u32, _params| async move { Ok(id) }))
        .endpoint("drafts", Mutex::new(vec!["a", "b"]), |e| {
            e.remove_without_id(|drafts: Arc<Mutex<Vec<&'static str>>>, _params| async move {
                Ok(std::mem::take(&mut *drafts.lock().unwrap()))
            })
        })
        .build();
    let client = TestClient::new(app.router());

    assert_eq!(client.delete("/by-id/7").send().await.body, json!(7));
    let res = client.delete("/by-id").send().await;
    assert_eq!(res.status, StatusCode::METHOD_NOT_ALLOWED, "`remove` by id doesn't answer without one");

    let res = client.delete("/drafts").send().await;
    assert_eq!((res.status, res.body), (StatusCode::OK, json!(["a", "b"])));
    assert_eq!(client.delete("/drafts/1").send().await.status, StatusCode::METHOD_NOT_ALLOWED);
}

fn only_done() -> Filter {
    Filter::Condition { field: "done".into(), op: Op::Eq, value: QueryValue::Bool(true) }
}

#[tokio::test]
async fn scope_restricts_find_and_travels_to_nested_calls() {
    let restrict = hook_fn(|ctx| {
        Box::pin(async move {
            if ctx.params.header("x-scope").is_some() {
                ctx.params.restrict(only_done());
            }
            Ok(())
        })
    });
    let app = App::builder()
        .service_with("todos", Todos::default(), |s| {
            s.method("totals", |_: Arc<Todos>, _: Value, params: Params| async move {
                let todos = params.app().unwrap().service("todos");
                let scoped = todos.find(params.clone()).await?;
                let all = todos.find(params.without_scope()).await?;
                Ok(json!({ "scoped": scoped["total"], "all": all["total"] }))
            })
            .hooks(Hooks::new().before_on(["find", "totals"], restrict))
        })
        .build();
    let todos = app.service("todos");
    for title in ["a", "b", "c"] {
        todos.create(json!({ "title": title }), Params::internal()).await.unwrap();
    }
    todos.patch(2, json!({ "done": true }), Params::internal()).await.unwrap();

    let client = TestClient::new(app.router());
    let total = |res: steelhook::testing::TestResponse| res.body["total"].clone();
    assert_eq!(total(client.get("/todos").send().await), 3);
    assert_eq!(total(client.get("/todos").header("x-scope", "1").send().await), 1);
    assert_eq!(total(client.get("/todos?done=false").header("x-scope", "1").send().await), 0);
    let widen = client.get("/todos?$or[0][done]=false&$or[1][done]=true").header("x-scope", "1").send().await;
    assert_eq!(total(widen), 1, "a client $or can't widen the scope");

    // Passing the params on passes the scope on; a copy without it sees all.
    let mut params = Params::internal();
    params.restrict(only_done());
    let res = todos.method("totals", json!(null), params).await.unwrap();
    assert_eq!(res, json!({ "scoped": 1, "all": 3 }));
}

#[test]
fn pages_leave_out_a_missing_total() {
    let query = steelhook::ListQuery::parse(&json!({ "$limit": 2, "$skip": 1 }), &QuerySpec::new()).unwrap();
    let page = Page::new(&query, vec![1, 2], None);
    assert_eq!(serde_json::to_value(&page).unwrap(), json!({ "limit": 2, "skip": 1, "data": [1, 2] }));
    let counted = Page::new(&query, vec![1], Some(7));
    assert_eq!(serde_json::to_value(&counted).unwrap(), json!({ "total": 7, "limit": 2, "skip": 1, "data": [1] }));
    let back: Page<u8> = serde_json::from_value(json!({ "limit": 2, "skip": 1, "data": [] })).unwrap();
    assert_eq!(back.total, None);
}

fn source_of(err: &Error) -> String {
    std::error::Error::source(err).map(|s| s.to_string()).unwrap_or_default()
}

#[tokio::test]
async fn typed_handles_use_the_service_types() {
    let (app, log) = plain_app();
    let todos = app.typed::<Todos>("todos").unwrap();
    let created: Todo = todos.create(NewTodo { title: "typed".into() }, Params::internal()).await.unwrap();
    assert_eq!(created, Todo { id: 1, title: "typed".into(), done: false });
    let patched = todos.patch(1, TodoPatch { done: Some(true), title: None }, Params::internal()).await.unwrap();
    assert!(patched.done);
    assert_eq!(todos.get(1, Params::internal()).await.unwrap().title, "typed");
    let page = todos.find(Params::internal()).await.unwrap();
    assert_eq!((page.total, page.data.len()), (Some(1), 1));
    assert_eq!(log.take(), ["create", "patch", "get:Internal", "find"], "calls went through the service");
    let err = todos.remove(1, Params::internal()).await.unwrap_err();
    assert_eq!(err.status(), StatusCode::METHOD_NOT_ALLOWED, "service errors pass through");

    let renamed = todos.untyped().method("prefix_all", json!({ "prefix": "re: " }), Params::internal()).await.unwrap();
    assert_eq!(renamed, json!({ "renamed": 1 }), "custom methods through the untyped handle");
    assert_eq!(todos.get(1, Params::internal()).await.unwrap().title, "re: typed");
    assert_eq!(todos.untyped().path(), "todos");

    let err = app.typed::<Tags>("todos").unwrap_err();
    assert_eq!(err.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(source_of(&err).contains("not `app::Tags`"), "{}", source_of(&err));
    assert!(source_of(&app.typed::<Todos>("missing").unwrap_err()).contains("no service is mounted at `missing`"));
    let tags = endpoint_app(&Log::default());
    assert!(source_of(&tags.typed::<Todos>("tags").unwrap_err()).contains("is an endpoint"));
}

impl Service for Tags {
    type Id = usize;
    type Item = String;
    type Create = Value;
    type Patch = Value;
}

#[tokio::test]
async fn typed_results_reshaped_by_hooks_are_server_errors() {
    let hooks = Hooks::new().after(hook_fn(|ctx| {
        Box::pin(async move {
            ctx.result = Some(json!({ "wrapped": ctx.result.take() }));
            Ok(())
        })
    }));
    let app = app_with(&Log::default(), hooks, Hooks::new());
    let err = app.typed::<Todos>("todos").unwrap().create(NewTodo { title: "x".into() }, Params::internal()).await;
    let err = err.unwrap_err();
    assert_eq!((err.status(), err.message()), (StatusCode::INTERNAL_SERVER_ERROR, "Internal server error"));
    assert!(
        source_of(&err).contains("the result of `create` on `todos` doesn't fit `app::Todo`"),
        "{}",
        source_of(&err)
    );
}
