# Queries

Clients filter, sort and page a list through the URL:

```text
GET /todos?done=false&$sort[createdAt]=-1&$limit=20
```

A service never reads that query raw. It declares what clients may ask in a
`QuerySpec`, and `params.list_query(&spec)` returns a checked, typed
`ListQuery` or a `400 Bad Request`.

## The query syntax

| In the URL | Meaning |
|---|---|
| `done=false` | `done` equals `false` |
| `age[$gt]=18` | Comparison: `$gt`, `$gte`, `$lt`, `$lte` or `$ne` |
| `status[$in][]=open&status[$in][]=held` | Any of the values; `$nin` for none of them |
| `$or[0][done]=true&$or[1][title]=Later` | Either branch matches; `$and` takes a list the same way |
| `$sort[createdAt]=-1` | Sort: `1`, `asc` or `ascending`, and `-1`, `desc` or `descending` |
| `$limit=20&$skip=40` | The page |
| `$select[]=title&$select[]=done` | Only these fields in the result |
| `dueAt=null` | The field is null (for a string field, the text `null`) |

Several sort keys apply in the order they are given. `$limit=0` asks for the
total alone.

Brackets nest keys (`a[b]=1`), and `a[]=1&a[]=2` or `a[0]=1&a[1]=2` make a
list. The query string parser reads at most 1000 pairs, five bracket levels in
a key and list indexes up to 100; beyond that the request is a `400`.

## `QuerySpec`

A spec lists the fields clients may use, with one grant per use:

| Method | Filter | Sort | `$select` |
|---|---|---|---|
| `field(name, type)` | yes | yes | |
| `filterable(name, type)` | yes | | |
| `sortable(name)` | | yes | |
| `selectable([names])` | | | yes |

Anything not granted is refused. `$select` is refused altogether until some
field is selectable, since a partial record only fits an item type whose
fields are optional. `extra(name)` passes a plain parameter such as `search`
through in `ListQuery::extra` for the service to read. Dotted names such as
`profile.country` are allowed.

Build a spec once, in the service's constructor or a `LazyLock`, not on every
request.

```rust
use steelhook::query::parse_query_string;
use steelhook::{FieldType, Filter, ListQuery, Op, QuerySpec, QueryValue};

let spec = QuerySpec::new()
    .field("done", FieldType::Boolean)
    .field("createdAt", FieldType::DateTime)
    .filterable("ownerId", FieldType::Id)
    .sortable("title")
    .selectable(["title", "done"])
    .max_limit(50);

// What the REST transport does with a URL, and a service with its params.
let raw = parse_query_string("done=false&$sort[createdAt]=-1&$limit=200").unwrap();
let query = ListQuery::parse(&raw, &spec).unwrap();

let done_is_false = Filter::Condition { field: "done".into(), op: Op::Eq, value: QueryValue::Bool(false) };
assert_eq!(query.filter, Filter::And(vec![done_is_false]));
assert!(query.sort[0].descending);
assert_eq!(query.limit, 50); // lowered to the maximum

// Each of these is a `400 Bad Request`.
let refused = [
    "secret=1",           // not declared
    "done=maybe",         // not a boolean
    "title=Later",        // `title` may be sorted on, not filtered on
    "$sort[ownerId]=1",   // `ownerId` may be filtered on, not sorted on
    "$select[]=ownerId",  // not selectable
    "done[$regex]=^t",    // not an operator
    "$skip=20000",        // above the largest skip
];
for query in refused {
    let raw = parse_query_string(query).unwrap();
    assert_eq!(ListQuery::parse(&raw, &spec).unwrap_err().status(), 400, "{query}");
}
```

### Field types

URL values arrive as strings and are converted to the field's type, so a query
can't compare a number field with a string.

| `FieldType` | Accepts | Becomes |
|---|---|---|
| `String` | Any text | `QueryValue::String` |
| `Integer` | A whole number | `QueryValue::Int` |
| `Number` | A whole or decimal number | `QueryValue::Int` or `QueryValue::Float` |
| `Boolean` | `true`, `false`, `1` or `0` | `QueryValue::Bool` |
| `Id` | A record id that isn't empty | `QueryValue::Id`, which database helpers convert (for MongoDB, to an `ObjectId`) |
| `DateTime` | An RFC 3339 date-time or milliseconds since the Unix epoch | `QueryValue::DateTime` |

In a URL, the `+` of a time zone offset must be sent as `%2B`: a bare `+` is a
space in a query string, and the value is then refused.

### Limits

| Setting | Default | What happens beyond it |
|---|---|---|
| `default_limit` | 10 | The page size when the query has no `$limit` |
| `max_limit` | 50 | A larger `$limit` is lowered to it |
| `max_skip` | 10 000 | A larger `$skip` is refused, since lowering it would answer with the wrong page |
| `max_nesting` | 3 | Deeper `$or` and `$and` are refused |

`count_total(false)` leaves the total out of pages: it is passed on in
`ListQuery::count_total`, so a database helper can skip the count.

## Using a `ListQuery`

`ListQuery` has the client's `filter`, the server's `scope`, `sort`, `limit`,
`skip`, `select`, `extra` and `count_total`. With MongoDB,
[`steelhook-mongodb`](mongodb.md) turns it into a filter and options and runs
it. A service that filters by itself matches `query.scoped_filter()`, the
scope and the client's filter together; `examples/todos` does this for a list
kept in memory.

`Filter`, `Op` and `QueryValue` may gain variants, so code that matches on them
needs a fallback arm. Make it refuse what it doesn't know, so that a filter
never matches more than the client asked for.

Server code can send the same queries as JSON:
`Params::with_query(json!({ "done": false, "$limit": 5 }))`.

## Scopes

A scope is a restriction the server adds to a call, such as "only the caller's
own records". A hook adds it with `params.restrict(filter)`:

```rust
use steelhook::{Error, FieldType, Filter, Op, Params, QuerySpec, QueryValue, hook_fn};

/// Whatever your authentication stores in the params for the caller.
#[derive(Clone)]
struct CurrentUser {
    id: String,
}

// A before hook: external callers only see their own records.
let own_records = hook_fn(|ctx| {
    Box::pin(async move {
        if ctx.params.is_external() {
            let user = ctx.params.get::<CurrentUser>().cloned();
            let user = user.ok_or_else(|| Error::not_authenticated("Not authenticated"))?;
            let owner = Filter::Condition { field: "ownerId".into(), op: Op::Eq, value: QueryValue::Id(user.id) };
            ctx.params.restrict(owner);
        }
        Ok(())
    })
});

// What the service then sees, whatever the client asked for:
let spec = QuerySpec::new().filterable("ownerId", FieldType::Id);
let mut params = Params::with_query(serde_json::json!({ "ownerId": "someone-else" }));
params.restrict(Filter::Condition { field: "ownerId".into(), op: Op::Eq, value: QueryValue::Id("me".into()) });

let query = params.list_query(&spec).unwrap();
assert_eq!(query.scope.len(), 1);
let Filter::And(all) = query.scoped_filter() else { panic!("the scope and the filter are ANDed") };
assert_eq!(all.len(), 2); // matches nothing: the client can't reach past the scope
```

The scope is ANDed with the client's query and isn't checked against the spec:
the server wrote it, and nothing in the client's query can remove or widen it.

Three things to keep in mind:

- Only `find` reads a list query. `get`, `patch`, `remove` and custom methods
  take an id or a body, so a service that supports scoping applies
  `params.scope()` to those lookups itself. With MongoDB that is
  `steelhook_mongodb::scope_filter(params.scope(), doc! { "_id": id })`, and a
  record outside the scope is then a `404`.
- The scope is part of the params. Passing them on to another service passes
  the restriction on too, on purpose: a dropped restriction would fail open,
  while a nested call that is restricted too much fails visibly.
  `params.without_scope()` makes a copy for a nested call that is meant to see
  more than the caller.
- A scope restricts what is read, not what is written. A hook that sets the
  owner of a new record writes it into the body, and must refuse a body that
  isn't a JSON object: see [Fields the server sets](hooks.md#fields-the-server-sets).
