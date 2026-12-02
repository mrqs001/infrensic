//! A PostgreSQL database and a ClickHouse database of a test's own, named alike: a pair that is
//! prepared, damaged and upgraded without touching the shared one. Apart from `common`, whose
//! file the CLI's suites share and whose dependencies they do not have.

use crate::common::SqlEnv;

/// A migration takes the gateway claim for its entire database, including every schema.
pub struct TestDatabase {
    pub name: String,
    pub url: reqwest::Url,
    admin: tokio_postgres::Client,
}

impl TestDatabase {
    pub async fn new(env: &SqlEnv) -> Self {
        let (admin, connection) = tokio_postgres::connect(&env.postgres, tokio_postgres::NoTls).await.unwrap();
        tokio::spawn(connection);
        let name = format!("schema_{}", infr_server::store::query_id().trim_start_matches("infr-insert-"));
        admin.batch_execute(&format!("CREATE DATABASE {name}")).await.unwrap();
        let mut url = reqwest::Url::parse(&env.postgres).unwrap();
        url.set_path(&name);
        Self { name, url, admin }
    }

    pub async fn remove(self) {
        self.admin.batch_execute(&format!("DROP DATABASE {} WITH (FORCE)", self.name)).await.unwrap();
    }
}
