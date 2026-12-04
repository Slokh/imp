use std::sync::Arc;

use nanocode::durability::{SessionStore, Sql, SqlStore};
use nanocode_store_sql::{PgConnection, PgOptions, PgPool, PgSql};
use nanocode_workspace_fs::Store;

const APP: &str = "imp";
const CONNECTIONS: usize = 4;
const SESSIONS: &str = "nanocode";
const WORKSPACES: &str = "workspaces";

pub async fn sessions(url: &str) -> Result<SessionStore, String> {
    let mut store = SqlStore::new(sql(url, SESSIONS).await?);
    store.migrate().await.map_err(|error| error.to_string())?;
    nanocode::session_store(store).map_err(|error| error.to_string())
}

pub async fn workspaces(url: &str) -> Result<Arc<dyn Store>, String> {
    let host: Arc<dyn Sql> = Arc::new(sql(url, WORKSPACES).await?);
    let migrated = nanocode_workspace_fs::SqlStore::migrate(host.as_ref()).await.map_err(|error| format!("{error:?}"))?;
    Ok(Arc::new(nanocode_workspace_fs::SqlStore::open(host, &migrated)))
}

pub async fn app(url: &str) -> Result<Arc<dyn Sql>, String> {
    Ok(Arc::new(sql(url, APP).await?))
}

pub async fn sql(url: &str, schema: &str) -> Result<PgSql, String> {
    let mut options = PgOptions::parse(url).map_err(|error| error.to_string())?;
    options.settings.push(("search_path".to_owned(), schema.to_owned()));
    PgConnection::connect(&options)
        .await
        .map_err(|error| error.to_string())?
        .simple(&format!("CREATE SCHEMA IF NOT EXISTS {schema}"))
        .await
        .map_err(|error| error.to_string())?;
    let pool = PgPool::new(options, CONNECTIONS);
    Ok(PgSql::reading(pool.clone(), pool))
}
