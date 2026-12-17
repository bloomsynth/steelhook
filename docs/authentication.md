# Authentication

`steelhook-auth` adds authentication to an app:

- `Jwt` issues and verifies signed tokens.
- Strategies turn a request into an authenticated caller: a token issued by
  this app (`JwtStrategy`), a named API key (`ApiKeyStrategy`) or an access
  token from an OAuth provider (`OAuthStrategy`).
- `Authentication` holds the token settings and the strategies. It hands out
  hooks that guard services and a service for logging in and out.

`Authentication::builder` takes a `Jwt` even in an app that only checks API
keys, as there is no builder without one. Such an app configures a secret all
the same and simply never issues a token.

```sh
cargo add steelhook-auth --git https://github.com/bloomsynth/steelhook
```

## A guarded service

```rust
use serde::Serialize;
use serde_json::{Value, json};
use steelhook::testing::TestClient;
use steelhook::{App, Error, Hooks, Params, Result, Service};
use steelhook_auth::{ApiKeyStrategy, Authentication, Claims, EntityLoader, Jwt, JwtConfig, JwtStrategy};

#[derive(Clone, Serialize)]
struct User {
    id: String,
    name: String,
}

/// Loads the user a token names: here from a fixed list, in an app from the
/// database.
struct Users;

impl EntityLoader for Users {
    type Entity = User;

    async fn load(&self, id: &str, _claims: &Claims, _params: &Params) -> Result<User> {
        match id {
            "u1" => Ok(User { id: id.into(), name: "Ada".into() }),
            _ => Err(Error::not_authenticated("No such user")),
        }
    }
}

struct Notes;

impl Service for Notes {
    type Id = String;
    type Item = Value;
    type Create = Value;
    type Patch = Value;

    async fn create(&self, data: Value, params: &Params) -> Result<Value> {
        // The JWT strategy loaded the user into the params.
        let author = params.get::<User>().map(|user| user.name.clone());
        Ok(json!({ "note": data, "author": author }))
    }
}

#[tokio::main]
async fn main() {
    let jwt = Jwt::new(JwtConfig::hs256("a-secret-of-at-least-thirty-two-bytes").issuer("notes")).unwrap();
    let auth = Authentication::builder(jwt)
        .strategy(JwtStrategy::with_entity(Users))
        .strategy(ApiKeyStrategy::new().key("ci", "a-long-random-api-key"))
        .build();

    let app = App::builder()
        .service("authentication", auth.service(&["jwt"]))
        .service_with("notes", Notes, |s| s.hooks(Hooks::new().before(auth.hook(&["jwt", "apiKey"]))))
        .build();
    let client = TestClient::new(app.router());

    // No credentials.
    let refused = client.post("/notes").json(&json!("hello")).send().await;
    assert_eq!(refused.status, 401);

    // A token issued by this app for the user `u1`.
    let token = auth.jwt().issue(Some("u1"), Default::default()).unwrap();
    let created = client.post("/notes").bearer(&token).json(&json!("hello")).send().await;
    assert_eq!(created.status, 201);
    assert_eq!(created.body["author"], "Ada");

    // An API key passes too. It names no user.
    let created = client.post("/notes").header("x-api-key", "a-long-random-api-key").json(&json!("hi")).send().await;
    assert_eq!(created.status, 201);
    assert_eq!(created.body["author"], Value::Null);

    // `POST /authentication` confirms a token and answers with the user.
    let login = json!({ "strategy": "jwt", "accessToken": token });
    let login = client.post("/authentication").json(&login).send().await;
    assert_eq!(login.status, 201);
    assert_eq!(login.body["user"]["name"], "Ada");
    assert_eq!(login.body["authentication"]["payload"]["sub"], "u1");
}
```

## The hook

`auth.hook(&["jwt", "apiKey"])` is a before hook that requires a caller
authenticated by one of the strategies listed. Register it like any other
hook, for a whole service or with `before_on` for some of its methods.

- An external call must carry credentials for one of the strategies. When it
  carries credentials for several, the first strategy in the list that finds
  some decides, and its failure is final: a bad API key is a `401` even next
  to a valid token.
- A call that was already authenticated by one of the hook's strategies
  passes. Otherwise the hook authenticates the call again, so a service can
  demand a token even when the app as a whole also accepts API keys.
- Calls made by server code with `Params::internal()` pass without
  credentials.

After the hook, the params hold an `Authenticated` with the strategy's name,
the token's claims and the entity's id, plus whatever the strategy added: the
entity an `EntityLoader` returned, or an `ApiKey` with the name of the key.
Services and later hooks read them with `params.get::<T>()`.

Building the hook panics on an empty list and on a strategy that isn't
registered.

## Tokens

Tokens are signed with HS256, HS384 or HS512. The secret must be at least 32,
48 or 64 bytes long, and a shorter one is refused when the `Jwt` is built.

```rust
use std::time::Duration;

use steelhook_auth::{Jwt, JwtConfig};

let jwt = Jwt::new(
    JwtConfig::hs256("a-secret-of-at-least-thirty-two-bytes")
        .audience("https://api.example.com")
        .issuer("my-app")
        .expires_in(Duration::from_secs(3600))
        .also_accept("the-previous-secret-of-thirty-two-bytes"),
)
.unwrap();

let token = jwt.issue(Some("user-1"), Default::default()).unwrap();
assert_eq!(jwt.verify(&token).unwrap()["sub"], "user-1");
```

- Issued tokens carry `iat`, `exp`, a unique `jti` and the configured `aud`
  and `iss`. They last one day unless `expires_in` says otherwise.
- A configured audience or issuer is required on verified tokens.
- Every token carries a `typ` header, `access` by default, that verification
  checks. A token of another kind signed with the same secret is refused.
- `also_accept` keeps an older secret for verification only, so keys can
  rotate: sign with the new secret and keep accepting tokens signed with the
  old one until they expire.

A refused token is a `401` with a plain message such as `Token expired`.

## Logging in and out

`auth.service(&["jwt"])` is a service to mount at `authentication`:

- `POST /authentication` with `{"strategy": "...", ...}` logs in. A JWT login
  answers with the same token. Other strategies get a new token for their
  entity.
- `DELETE /authentication` logs out the token in the `Authorization` header.
  `DELETE /authentication/<id>` does the same and ignores the id.

Both answer with
`{ "accessToken", "authentication": { "strategy", "accessToken", "payload" }, "user" }`;
`entity_key` on the builder renames `user`.

List only strategies that identify an entity. An API key names none, so it
would be given a token without a subject.

SteelHook has no password strategy. An app that logs users in with a password
checks it in a method of its own and then issues a token with
`auth.jwt().issue(Some(user_id), claims)`, or implements `Strategy` for it.

### Revocation

Tokens are stateless: without a store, logging out only confirms the token and
the client drops it. Implement `Revocation` and set it with
`.revocation(store)` on the builder, and logging out revokes the token and
revoked tokens are refused. Every token has a `jti` and an `exp`, so a store
keeps each revoked `jti` until its `exp` and can forget it then.

## API keys

`ApiKeyStrategy` checks a key from the `x-api-key` header (or another header,
with `.header(name)`) against a list of named keys.

```rust
use steelhook_auth::ApiKeyStrategy;

let keys = ApiKeyStrategy::new().key("billing", "a-long-random-key").key("reports", "another-long-key");

// Or from one setting, such as an environment variable.
let keys = ApiKeyStrategy::from_list("billing=a-long-random-key, reports=another-long-key").unwrap();
```

Keys are configured as plain text, as above. The strategy keeps only their
SHA-256 hashes in memory, compares a request's key in constant time against all
of them, and never shows them in `Debug`. The name of the key that matched is in
the params as `ApiKey`, for hooks and logs.

## OAuth

`OAuthStrategy` exchanges an access token the client already holds, for
example from a provider's SDK in a mobile app, for a token of this app. It
does not run the redirect (authorization code) flow, which an app runs itself.

You implement `OAuthProvider`: the strategy's name, your client ids at the
provider, a call that asks the provider about a token, and a function that
finds or creates the user for a profile.

A provider's access token proves only that someone signed in to some
application. So the strategy asks the provider which application the token was
issued to, and refuses tokens issued to any application other than this one.
Otherwise a token given to another app could be replayed here to log in as its
user.

## The wire format

By default tokens are read from an `Authorization: Bearer <token>` header (the
scheme in any letter case) and API keys from `x-api-key`. Which header schemes
are read, what login answers and how token errors are worded all sit behind
the `AuthFormat` trait. Implement it and set it with `.format(...)` on the
builder to speak the format of an existing client.

## Calls from server code

Internal calls pass the hook without credentials. To make one as a particular
caller, put an `Authenticate` request in the params:

```rust
use serde_json::json;
use steelhook::Params;
use steelhook_auth::Authenticate;

let mut params = Params::internal();
let request = json!({ "strategy": "apiKey", "token": "a-long-random-api-key" });
params.insert(Authenticate(serde_json::from_value(request).unwrap()));
```
