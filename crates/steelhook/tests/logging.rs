//! Logging, in its own test binary: tracing caches each callsite's interest
//! for the whole process, so a thread-local subscriber only sees every event
//! reliably when no other test runs alongside.

use http::StatusCode;
use serde_json::{Value, json};
use steelhook::testing::TestClient;
use steelhook::{App, Error, Hooks, Service, hook_fn};

mod logs {
    use std::sync::{Arc, Mutex};

    use tracing::field::{Field, Visit};
    use tracing::span::{Attributes, Id, Record};
    use tracing::subscriber::Interest;
    use tracing::{Event, Level, Metadata, Subscriber};

    /// Keeps every event as its level and `name=value` fields.
    #[derive(Clone, Default)]
    pub struct Capture(pub Arc<Mutex<Vec<(Level, String)>>>);

    struct Fields(String);

    impl Visit for Fields {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.0.push_str(&format!("{}={:?} ", field.name(), value));
        }
        fn record_str(&mut self, field: &Field, value: &str) {
            self.0.push_str(&format!("{}={} ", field.name(), value));
        }
    }

    impl Subscriber for Capture {
        fn register_callsite(&self, _: &'static Metadata<'static>) -> Interest {
            Interest::sometimes()
        }
        fn enabled(&self, _: &Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }
        fn record(&self, _: &Id, _: &Record<'_>) {}
        fn record_follows_from(&self, _: &Id, _: &Id) {}
        fn event(&self, event: &Event<'_>) {
            let mut fields = Fields(String::new());
            event.record(&mut fields);
            self.0.lock().unwrap().push((*event.metadata().level(), fields.0));
        }
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
    }
}

struct Items;

impl Service for Items {
    type Id = u64;
    type Item = Value;
    type Create = Value;
    type Patch = Value;
}

#[tokio::test]
async fn client_errors_are_logged_at_debug() {
    let capture = logs::Capture::default();
    let _guard = tracing::subscriber::set_default(capture.clone());
    let hooks = Hooks::new()
        .before_on(
            ["create"],
            hook_fn(|_| {
                Box::pin(async {
                    Err(Error::conflict("Already exists").with_source(std::io::Error::other("unique index on title")))
                })
            }),
        )
        .before_on(["get"], hook_fn(|_| Box::pin(async { Err(Error::internal("db down")) })));
    let app = App::builder().service_with("items", Items, |s| s.hooks(hooks)).build();
    let client = TestClient::new(app.router());
    assert_eq!(client.post("/items").json(&json!({ "title": "a" })).send().await.status, StatusCode::CONFLICT);
    assert_eq!(client.get("/items/1").send().await.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(client.post("/items").raw_body("x").send().await.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let events = capture.0.lock().unwrap().clone();
    let find = |needle: &str| events.iter().find(|(_, fields)| fields.contains(needle)).cloned();
    let (level, fields) = find("status=409").expect("the 409 is logged");
    assert_eq!(level, tracing::Level::DEBUG);
    assert!(fields.contains("path=items") && fields.contains("method=create"), "{fields}");
    assert!(fields.contains("unique index on title"), "the source is logged: {fields}");
    assert_eq!(find("status=500").expect("the 500 is logged").0, tracing::Level::ERROR);
    assert_eq!(find("status=415").expect("the 415 is logged").0, tracing::Level::DEBUG);
}
