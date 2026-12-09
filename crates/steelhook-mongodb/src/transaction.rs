use std::future::Future;
use std::sync::Arc;

use mongodb::error::{TRANSIENT_TRANSACTION_ERROR, UNKNOWN_TRANSACTION_COMMIT_RESULT};
use mongodb::{Client, ClientSession};
use steelhook::{AroundHook, HookContext, Next, Result};
use tokio::sync::{Mutex, MutexGuard};

use crate::error::{MongoErrorExt, mongo_error};

/// A session with an open transaction, shared by everything in one call.
/// Services find it with `params.get::<Transaction>()`.
///
/// ```ignore
/// let tx = params.get::<Transaction>().expect("runs inside TransactionHook");
/// let mut session = tx.session().await;
/// coins.update_one(filter, update).session(&mut *session).await.map_mongo_err()?;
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
    pub async fn commit(&self) -> std::result::Result<(), mongodb::error::Error> {
        let mut session = self.0.lock().await;
        loop {
            match session.commit_transaction().await {
                Err(e) if e.contains_label(UNKNOWN_TRANSACTION_COMMIT_RESULT) => continue,
                other => return other,
            }
        }
    }

    pub async fn abort(&self) -> std::result::Result<(), mongodb::error::Error> {
        self.0.lock().await.abort_transaction().await
    }
}

/// An around hook that runs each call in a transaction: committed when the
/// call succeeds, aborted when it fails. A call that already has a
/// [`Transaction`] in its params (an internal call made with the caller's
/// params) joins it instead.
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
