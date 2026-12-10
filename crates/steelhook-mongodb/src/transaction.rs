use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mongodb::error::{TRANSIENT_TRANSACTION_ERROR, UNKNOWN_TRANSACTION_COMMIT_RESULT};
use mongodb::{Client, ClientSession};
use steelhook::{AroundHook, HookContext, Next, Result};
use tokio::sync::{Mutex, MutexGuard};

use crate::error::{MongoErrorExt, mongo_error};

/// The first wait before retrying a commit whose outcome is unknown.
const COMMIT_RETRY_FIRST_DELAY: Duration = Duration::from_millis(50);
/// The longest wait between two commit attempts; the wait doubles up to it.
const COMMIT_RETRY_MAX_DELAY: Duration = Duration::from_secs(1);
/// How long [`Transaction::commit`] keeps retrying before it gives up.
const COMMIT_RETRY_BUDGET: Duration = Duration::from_secs(10);

/// A session with an open transaction, shared by everything in one call.
/// Services find it with `params.get::<Transaction>()`.
///
/// ```no_run
/// use bson::{Document, doc};
/// use mongodb::Collection;
/// use steelhook::{Params, Result};
/// use steelhook_mongodb::{MongoErrorExt, Transaction};
///
/// async fn pay(coins: &Collection<Document>, params: &Params) -> Result<()> {
///     let tx = params.get::<Transaction>().expect("runs inside TransactionHook");
///     let mut session = tx.session().await;
///     coins
///         .update_one(doc! { "_id": 1 }, doc! { "$inc": { "amount": -1 } })
///         .session(&mut *session)
///         .await
///         .map_mongo_err()?;
///     Ok(())
/// }
/// ```
#[derive(Clone, Debug)]
pub struct Transaction(Arc<Mutex<ClientSession>>);

impl Transaction {
    /// Starts a session and a transaction on it.
    pub async fn start(client: &Client) -> Result<Self> {
        let mut session = client.start_session().await.map_mongo_err()?;
        session.start_transaction().await.map_mongo_err()?;
        Ok(Self(Arc::new(Mutex::new(session))))
    }

    /// The session, for `.session(&mut *session)` on driver calls. Hold it
    /// only for one operation at a time.
    pub async fn session(&self) -> MutexGuard<'_, ClientSession> {
        self.0.lock().await
    }

    /// Commits, retrying when the outcome is unknown, as MongoDB advises.
    ///
    /// Retries wait 50 ms, doubling up to 1 s, and stop once the next wait
    /// would end more than 10 s after the first attempt; then the last error
    /// is returned. The 10 s bounds the retries, not the call: a single
    /// attempt can last as long as the driver's own timeouts allow.
    ///
    /// An error after the retries leaves the outcome unknown: the transaction
    /// may still have committed, so it doesn't mean nothing was written.
    pub async fn commit(&self) -> std::result::Result<(), mongodb::error::Error> {
        let mut session = self.0.lock().await;
        let started = Instant::now();
        let mut delay = COMMIT_RETRY_FIRST_DELAY;
        loop {
            match session.commit_transaction().await {
                Err(e) if e.contains_label(UNKNOWN_TRANSACTION_COMMIT_RESULT) => {
                    if started.elapsed() + delay > COMMIT_RETRY_BUDGET {
                        return Err(e);
                    }
                    tracing::debug!(error = %e, ?delay, "commit outcome unknown; retrying");
                    tokio::time::sleep(delay).await;
                    delay = next_delay(delay);
                }
                other => return other,
            }
        }
    }

    pub async fn abort(&self) -> std::result::Result<(), mongodb::error::Error> {
        self.0.lock().await.abort_transaction().await
    }
}

fn next_delay(delay: Duration) -> Duration {
    (delay * 2).min(COMMIT_RETRY_MAX_DELAY)
}

/// An around hook that runs each call in a transaction: committed when the
/// call succeeds, aborted when it fails. A commit whose outcome stays unknown
/// (see [`Transaction::commit`]) answers a `500`. A call that already has a
/// [`Transaction`] in its params (an internal call made with the caller's
/// params) joins it instead.
///
/// **After hooks run inside the transaction**, before the commit, and the
/// commit can still fail after they ran. Side effects outside the database
/// (mail, queues) belong after the call returns, not in an after hook under
/// the transaction.
///
/// **Mount it at the same level as, or below, any error hook that recovers.**
/// A level's error hooks run outside that level's around hooks (see
/// `steelhook::hooks`). Mounted on a service, the hook sees the failure, aborts,
/// and a service error hook that then recovers leaves nothing written.
/// Mounted on the app, it runs outside the service's error hooks: when one of
/// them recovers, the hook sees a success and commits whatever the failed
/// method had already written.
#[derive(Clone, Debug)]
pub struct TransactionHook {
    client: Client,
}

impl TransactionHook {
    pub fn new(client: Client) -> Self {
        Self { client }
    }
}

impl AroundHook for TransactionHook {
    async fn run(&self, ctx: &mut HookContext, next: Next) -> Result<()> {
        if ctx.params.get::<Transaction>().is_some() {
            return next.run(ctx).await;
        }
        let transaction = Transaction::start(&self.client).await?;
        ctx.params.insert(transaction.clone());
        let outcome = next.run(ctx).await;
        ctx.params.extensions.remove::<Transaction>();
        match outcome {
            Ok(()) => transaction.commit().await.map_err(mongo_error),
            Err(error) => {
                if let Err(abort) = transaction.abort().await {
                    tracing::warn!(error = %abort, "aborting a transaction failed");
                }
                Err(error)
            }
        }
    }
}

/// Runs `f` in a transaction and commits it, running it again (up to
/// `attempts` times) when MongoDB reports a transient transaction error, such
/// as a write conflict.
///
/// `f` may run more than once, so it must not have side effects outside the
/// database.
pub async fn run_transaction<T, F, Fut>(client: &Client, attempts: usize, f: F) -> Result<T>
where
    F: Fn(Transaction) -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let mut attempt = 0;
    loop {
        attempt += 1;
        let transaction = Transaction::start(client).await?;
        let error = match f(transaction.clone()).await {
            Ok(value) => match transaction.commit().await {
                Ok(()) => return Ok(value),
                Err(e) => e,
            },
            Err(error) => {
                let _ = transaction.abort().await;
                let transient = std::error::Error::source(&error)
                    .and_then(|s| s.downcast_ref::<mongodb::error::Error>())
                    .is_some_and(|e| e.contains_label(TRANSIENT_TRANSACTION_ERROR));
                if !transient || attempt >= attempts {
                    return Err(error);
                }
                continue;
            }
        };
        if !error.contains_label(TRANSIENT_TRANSACTION_ERROR) || attempt >= attempts {
            return Err(mongo_error(error));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_retries_back_off_within_the_budget() {
        let mut delays = vec![COMMIT_RETRY_FIRST_DELAY];
        while delays.len() < 8 {
            delays.push(next_delay(*delays.last().unwrap()));
        }
        let millis: Vec<_> = delays.iter().map(Duration::as_millis).collect();
        assert_eq!(millis, [50, 100, 200, 400, 800, 1000, 1000, 1000]);
        assert!(COMMIT_RETRY_MAX_DELAY < COMMIT_RETRY_BUDGET);
    }
}
