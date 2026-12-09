use mongodb::{Client, Collection, Database};
use steelhook::Result;

use crate::error::MongoErrorExt;

/// A client and its default database. Cheap to clone.
#[derive(Clone, Debug)]
pub struct Mongo {
    client: Client,
    database: Database,
}

impl Mongo {
    /// Connects to `uri` and uses its database, or `default_database` when the
    /// URI names none.
    pub async fn connect(uri: &str, default_database: &str) -> Result<Self> {
        let client = Client::with_uri_str(uri).await.map_mongo_err()?;
        let database = client.default_database().unwrap_or_else(|| client.database(default_database));
        Ok(Self { client, database })
    }

    pub fn new(client: Client, database: Database) -> Self {
        Self { client, database }
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    pub fn database(&self) -> &Database {
        &self.database
    }

    pub fn collection<T: Send + Sync>(&self, name: &str) -> Collection<T> {
        self.database.collection(name)
    }
}
