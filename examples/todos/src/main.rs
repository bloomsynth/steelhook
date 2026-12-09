//! A todo list kept in memory, with API-key authentication for writes.
//!
//! ```sh
//! cargo run -p todos-example
//! curl -X POST localhost:3030/todos -H 'x-api-key: demo-key' -H 'content-type: application/json' -d '{"title":"Buy milk"}'
//! curl 'localhost:3030/todos?done=false&$sort[id]=-1&$limit=5'
//! curl -X POST localhost:3030/todos/clear_done -H 'x-api-key: demo-key'
//! ```

use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use steelhook::{App, Error, FieldType, Filter, Hooks, Op, Page, Params, QuerySpec, QueryValue, Result, Service};
use steelhook_auth::{ApiKeyStrategy, Authentication, Jwt, JwtConfig};

#[derive(Clone, Serialize)]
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
    title: Option<String>,
    done: Option<bool>,
}

#[derive(Default)]
struct Todos {
    items: Mutex<Vec<Todo>>,
}

fn matches(todo: &Todo, filter: &Filter) -> bool {
    match filter {
        Filter::And(all) => all.iter().all(|f| matches(todo, f)),
        Filter::Or(any) => any.iter().any(|f| matches(todo, f)),
        Filter::Condition { field, op: Op::Eq, value: QueryValue::Bool(done) } if field == "done" => todo.done == *done,
        Filter::Condition { field, op: Op::Eq, value: QueryValue::String(title) } if field == "title" => {
            todo.title == *title
        }
        Filter::Condition { .. } => true,
    }
}

impl Service for Todos {
    type Id = u64;
    type Item = Todo;
    type List = Page<Todo>;
    type Create = NewTodo;
    type Patch = TodoPatch;

    async fn find(&self, params: &Params) -> Result<Page<Todo>> {
        let spec = QuerySpec::new()
            .field("id", FieldType::Integer)
            .field("title", FieldType::String)
            .field("done", FieldType::Boolean)
            .max_limit(20);
        let query = params.list_query(&spec)?;
        let mut items: Vec<Todo> =
            self.items.lock().unwrap().iter().filter(|t| matches(t, &query.filter)).cloned().collect();
        if query.sort.first().is_some_and(|s| s.field == "id" && s.descending) {
            items.reverse();
        }
        let total = items.len() as u64;
        let data = items.into_iter().skip(query.skip as usize).take(query.limit as usize).collect();
        Ok(Page { total, limit: query.limit, skip: query.skip, data })
    }

    async fn get(&self, id: u64, _params: &Params) -> Result<Todo> {
        self.items.lock().unwrap().iter().find(|t| t.id == id).cloned().ok_or_else(|| Error::not_found("No such todo"))
    }

    async fn create(&self, data: NewTodo, _params: &Params) -> Result<Todo> {
        let mut items = self.items.lock().unwrap();
        let todo = Todo { id: items.last().map_or(1, |t| t.id + 1), title: data.title, done: false };
        items.push(todo.clone());
        Ok(todo)
    }

    async fn patch(&self, id: u64, data: TodoPatch, _params: &Params) -> Result<Todo> {
        let mut items = self.items.lock().unwrap();
        let todo = items.iter_mut().find(|t| t.id == id).ok_or_else(|| Error::not_found("No such todo"))?;
        todo.title = data.title.unwrap_or(todo.title.clone());
        todo.done = data.done.unwrap_or(todo.done);
        Ok(todo.clone())
    }
}

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let jwt = Jwt::new(JwtConfig::hs256("change-me"))?;
    let auth = Authentication::new(jwt).strategy(ApiKeyStrategy::new(["demo-key"]));

    let app = App::builder()
        .service_with("todos", Todos::default(), |s| {
            s.method("clear_done", |todos: Arc<Todos>, _: Value, _| async move {
                let mut items = todos.items.lock().unwrap();
                let before = items.len();
                items.retain(|t| !t.done);
                Ok(json!({ "removed": before - items.len() }))
            })
            .hooks(Hooks::new().before_on(["create", "patch", "clear_done"], auth.hook(&["apiKey"])))
        })
        .build();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:3030").await?;
    println!("listening on http://{}", listener.local_addr()?);
    axum::serve(listener, app.router()).await?;
    Ok(())
}
