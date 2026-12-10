//! The app from the getting started guide (`docs/getting-started.md`): notes
//! kept in memory, with paging and search, a custom method, a timing hook and
//! API keys for writes.
//!
//! ```sh
//! JWT_SECRET=$(openssl rand -hex 32) API_KEYS=demo=demo-key cargo run -p notes-example
//! curl -X POST localhost:3030/notes -H 'x-api-key: demo-key' -H 'content-type: application/json' -d '{"text":"Buy milk"}'
//! curl 'localhost:3030/notes?search=milk&$limit=5'
//! curl -X POST localhost:3030/notes/clear -H 'x-api-key: demo-key'
//! ```

use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use steelhook::{App, Error, Hooks, Page, Params, QuerySpec, Result, Service, around_fn};
use steelhook_auth::{ApiKey, ApiKeyStrategy, Authentication, Jwt, JwtConfig};

#[derive(Clone, Serialize)]
struct Note {
    id: u64,
    text: String,
    /// The name of the API key that wrote the note.
    by: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewNote {
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NotePatch {
    text: String,
}

#[derive(Default)]
struct Notes {
    items: Mutex<Vec<Note>>,
}

/// What clients may ask of the list: a `search` parameter and pages of at
/// most 50.
static SPEC: LazyLock<QuerySpec> = LazyLock::new(|| QuerySpec::new().extra("search").max_limit(50));

impl Service for Notes {
    type Id = u64;
    type Item = Note;
    type Create = NewNote;
    type Patch = NotePatch;

    async fn find(&self, params: &Params) -> Result<Page<Note>> {
        let query = params.list_query(&SPEC)?; // 400 for anything the spec doesn't allow
        let search = query.extra.get("search").and_then(Value::as_str).unwrap_or_default().to_lowercase();
        let items = self.items.lock().unwrap();
        let matching: Vec<&Note> = items.iter().filter(|note| note.text.to_lowercase().contains(&search)).collect();
        let total = matching.len() as u64;
        let data = matching.into_iter().skip(query.skip as usize).take(query.limit as usize).cloned().collect();
        Ok(Page::new(&query, data, Some(total)))
    }

    async fn get(&self, id: u64, _params: &Params) -> Result<Note> {
        let items = self.items.lock().unwrap();
        items.iter().find(|note| note.id == id).cloned().ok_or_else(|| Error::not_found("No such note"))
    }

    async fn create(&self, data: NewNote, params: &Params) -> Result<Note> {
        // The authentication hook stored the key in the params.
        let by = params.get::<ApiKey>().map(|key| key.name.clone());
        let mut items = self.items.lock().unwrap();
        let note = Note { id: items.len() as u64 + 1, text: data.text, by };
        items.push(note.clone());
        Ok(note)
    }

    async fn patch(&self, id: u64, data: NotePatch, _params: &Params) -> Result<Note> {
        let mut items = self.items.lock().unwrap();
        let note = items.iter_mut().find(|note| note.id == id).ok_or_else(|| Error::not_found("No such note"))?;
        note.text = data.text;
        Ok(note.clone())
    }
}

/// Builds the app. `secret` signs tokens and `keys` are the API keys that may
/// write.
fn app(secret: &str, keys: ApiKeyStrategy) -> Result<App> {
    let auth = Authentication::builder(Jwt::new(JwtConfig::hs256(secret))?).strategy(keys).build();

    // A hook around every call of every service.
    let timing = around_fn(|ctx, next| {
        Box::pin(async move {
            let started = Instant::now();
            let outcome = next.run(ctx).await;
            println!("{} {} took {:?}", ctx.path(), ctx.method(), started.elapsed());
            outcome
        })
    });

    let app = App::builder()
        .hooks(Hooks::new().around(timing))
        .service_with("notes", Notes::default(), |s| {
            s.method("clear", |notes: Arc<Notes>, _: Value, _params| async move {
                let mut items = notes.items.lock().unwrap();
                let removed = items.len();
                items.clear();
                Ok(json!({ "removed": removed }))
            })
            .hooks(Hooks::new().before_on(["create", "patch", "clear"], auth.hook(&["apiKey"])))
        })
        .build();
    Ok(app)
}

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    // Every `Authentication` has token settings, even when only API keys are
    // checked, as here. The secret needs at least 32 bytes.
    let secret = std::env::var("JWT_SECRET").map_err(|_| "set JWT_SECRET to at least 32 random bytes")?;
    // `name=key` pairs separated by commas.
    let keys = std::env::var("API_KEYS").map_err(|_| "set API_KEYS, for example to `demo=demo-key`")?;
    let app = app(&secret, ApiKeyStrategy::from_list(&keys)?)?;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:3030").await?;
    println!("listening on http://{}", listener.local_addr()?);
    axum::serve(listener, app.router()).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use steelhook::testing::TestClient;

    use super::*;

    #[tokio::test]
    async fn writes_need_an_api_key() {
        let keys = ApiKeyStrategy::new().key("test", "test-key");
        let app = app("a-secret-of-at-least-thirty-two-bytes", keys).unwrap();
        let client = TestClient::new(app.router());

        let refused = client.post("/notes").json(&json!({ "text": "Buy milk" })).send().await;
        assert_eq!(refused.status, 401);

        let created = client.post("/notes").header("x-api-key", "test-key").json(&json!({ "text": "Buy milk" }));
        let created = created.send().await;
        assert_eq!(created.status, 201);
        assert_eq!(created.body, json!({ "id": 1, "text": "Buy milk", "by": "test" }));

        let found = client.get("/notes?search=MILK").send().await;
        assert_eq!(found.body["total"], 1);

        // Server code calls a service through the same hooks. Its calls are
        // internal, so the authentication hook lets them pass.
        let note = app.service("notes").create(json!({ "text": "Call Ada" }), Params::internal()).await.unwrap();
        assert_eq!(note["by"], Value::Null);
    }

    /// Every Rust block of the guide is part of this file, so the guide
    /// can't drift away from code that compiles and passes its test.
    #[test]
    fn the_guide_shows_this_code() {
        let squeeze = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        let source = squeeze(include_str!("main.rs"));
        let guide = include_str!("../../../docs/getting-started.md");
        let blocks: Vec<&str> = guide.split("```rust").skip(1).filter_map(|rest| rest.split("```").next()).collect();
        assert!(!blocks.is_empty(), "the guide has no Rust code");
        for block in blocks {
            assert!(source.contains(&squeeze(block)), "the guide shows code that isn't in main.rs:\n{block}");
        }
    }
}
