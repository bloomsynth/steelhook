//! A todo list kept in memory, with API-key authentication for writes.
//!
//! ```sh
//! cargo run -p todos-example
//! curl -X POST localhost:3030/todos -H 'x-api-key: demo-key' -H 'content-type: application/json' -d '{"title":"Buy milk"}'
//! curl -g 'localhost:3030/todos?done=false&$sort[id]=-1&$limit=5'
//! curl -X POST localhost:3030/todos/clear_done -H 'x-api-key: demo-key'
//! ```

use std::cmp::Ordering;
use std::sync::{Arc, LazyLock, Mutex};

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

/// What clients may ask of the list, built once.
static SPEC: LazyLock<QuerySpec> = LazyLock::new(|| {
    QuerySpec::new()
        .field("id", FieldType::Integer)
        .field("title", FieldType::String)
        .field("done", FieldType::Boolean)
        .max_limit(20)
});

/// A todo's value for a field the spec declares.
fn field_value(todo: &Todo, field: &str) -> Result<QueryValue> {
    Ok(match field {
        "id" => QueryValue::Int(i64::try_from(todo.id).map_err(Error::internal)?),
        "title" => QueryValue::String(todo.title.clone()),
        "done" => QueryValue::Bool(todo.done),
        other => return Err(Error::bad_request(format!("Field `{other}` can't be used in a query"))),
    })
}

/// Orders two values of the same kind; `None` for anything else (such as
/// `null`), which then matches no comparison.
fn compare(a: &QueryValue, b: &QueryValue) -> Option<Ordering> {
    match (a, b) {
        (QueryValue::Int(a), QueryValue::Int(b)) => Some(a.cmp(b)),
        (QueryValue::String(a), QueryValue::String(b)) => Some(a.cmp(b)),
        (QueryValue::Bool(a), QueryValue::Bool(b)) => Some(a.cmp(b)),
        _ => None,
    }
}

/// Whether a todo matches a filter. Anything this example doesn't know is
/// refused rather than ignored, so a filter never matches more than asked.
fn matches(todo: &Todo, filter: &Filter) -> Result<bool> {
    let each = |filters: &[Filter]| filters.iter().map(|f| matches(todo, f)).collect::<Result<Vec<bool>>>();
    match filter {
        Filter::And(all) => Ok(each(all)?.into_iter().all(|m| m)),
        Filter::Or(any) => Ok(each(any)?.into_iter().any(|m| m)),
        Filter::Condition { field, op, value } => {
            let actual = field_value(todo, field)?;
            let order = compare(&actual, value);
            Ok(match op {
                Op::Eq => order == Some(Ordering::Equal),
                Op::Ne => order != Some(Ordering::Equal),
                Op::Lt => order == Some(Ordering::Less),
                Op::Lte => matches!(order, Some(Ordering::Less | Ordering::Equal)),
                Op::Gt => order == Some(Ordering::Greater),
                Op::Gte => matches!(order, Some(Ordering::Greater | Ordering::Equal)),
                Op::In | Op::Nin => {
                    let QueryValue::List(values) = value else {
                        return Err(Error::bad_request(format!("`{field}` needs a list")));
                    };
                    let found = values.iter().any(|v| compare(&actual, v) == Some(Ordering::Equal));
                    found == (*op == Op::In)
                }
                other => return Err(Error::bad_request(format!("Operator {other:?} is not supported"))),
            })
        }
        other => Err(Error::bad_request(format!("Filter {other:?} is not supported"))),
    }
}

impl Service for Todos {
    type Id = u64;
    type Item = Todo;
    type Create = NewTodo;
    type Patch = TodoPatch;

    async fn find(&self, params: &Params) -> Result<Page<Todo>> {
        let query = params.list_query(&SPEC)?;
        let filter = query.scoped_filter();
        let all = self.items.lock().unwrap().clone();
        let mut items = Vec::new();
        for todo in all {
            if matches(&todo, &filter)? {
                items.push(todo);
            }
        }
        // Sort on the declared fields, in the order the client gave them.
        let mut keyed = Vec::new();
        for todo in items {
            let key = query.sort.iter().map(|s| field_value(&todo, &s.field)).collect::<Result<Vec<_>>>()?;
            keyed.push((key, todo));
        }
        keyed.sort_by(|(a, _), (b, _)| {
            let orders = query.sort.iter().zip(a.iter().zip(b)).map(|(s, (x, y))| {
                let order = compare(x, y).unwrap_or(Ordering::Equal);
                if s.descending { order.reverse() } else { order }
            });
            orders.fold(Ordering::Equal, Ordering::then)
        });
        let items: Vec<Todo> = keyed.into_iter().map(|(_, todo)| todo).collect();
        let total = query.count_total.then_some(items.len() as u64);
        let data = items.into_iter().skip(query.skip as usize).take(query.limit as usize).collect();
        Ok(Page::new(&query, data, total))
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
    // Set `JWT_SECRET` (at least 32 bytes) to keep tokens valid across
    // restarts. Without it the secret is random, so tokens end with the process.
    let secret = std::env::var("JWT_SECRET")
        .unwrap_or_else(|_| format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple()));
    let jwt = Jwt::new(JwtConfig::hs256(secret))?;
    let auth = Authentication::builder(jwt).strategy(ApiKeyStrategy::new().key("demo", "demo-key")).build();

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

#[cfg(test)]
mod tests {
    use super::*;
    use steelhook::query::parse_query_string;

    async fn find(todos: &Todos, query: &str) -> Result<Vec<u64>> {
        let page = todos.find(&Params::with_query(parse_query_string(query)?)).await?;
        Ok(page.data.iter().map(|t| t.id).collect())
    }

    #[tokio::test]
    async fn queries_use_every_declared_operator() {
        let todos = Todos::default();
        for title in ["walk", "milk", "bake", "call", "read", "wash", "zzz"] {
            todos.create(NewTodo { title: title.into() }, &Params::internal()).await.unwrap();
        }
        todos.patch(2, TodoPatch { title: None, done: Some(true) }, &Params::internal()).await.unwrap();
        let cases = [
            ("id[$gt]=5", vec![6, 7]),
            ("id[$gte]=5&id[$lt]=7", vec![5, 6]),
            ("id[$lte]=2", vec![1, 2]),
            ("id[$ne]=1&done=false&$limit=3", vec![3, 4, 5]),
            ("id[$in][]=1&id[$in][]=3", vec![1, 3]),
            ("id[$nin][]=1&id[$nin][]=2&id[$nin][]=3&id[$nin][]=4", vec![5, 6, 7]),
            ("done=true", vec![2]),
            ("title[$gt]=w", vec![1, 6, 7]),
            ("$or[0][id]=7&$or[1][title]=bake", vec![3, 7]),
            ("$sort[title]=1&$limit=3", vec![3, 4, 2]),
            ("$sort[done]=-1&$sort[id]=-1&$limit=3", vec![2, 7, 6]),
            ("title=null", vec![]),
        ];
        for (query, expected) in cases {
            assert_eq!(find(&todos, query).await.unwrap(), expected, "{query}");
        }
        for refused in ["id=x", "secret=1", "id[$regex]=1"] {
            assert_eq!(find(&todos, refused).await.unwrap_err().status(), 400, "{refused}");
        }
    }

    #[test]
    fn unknown_conditions_are_refused() {
        let todo = Todo { id: 1, title: "a".into(), done: false };
        let unknown = Filter::Condition { field: "owner".into(), op: Op::Eq, value: QueryValue::Null };
        assert_eq!(matches(&todo, &unknown).unwrap_err().status(), 400);
        let in_without_list = Filter::Condition { field: "id".into(), op: Op::In, value: QueryValue::Int(1) };
        assert!(matches(&todo, &in_without_list).is_err());
    }
}
