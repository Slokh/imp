mod feedback;
mod messages;
mod people;
mod schedules;
mod schema;
mod servers;
mod spend;
mod store;
mod turns;

use std::sync::Arc;

use nanocode::durability::{Sql, SqlAccess, SqlRow, SqlStatement};
use nanocode_store_sql::{PgConnection, PgOptions};
use serde_json::Value;

use crate::discord::cache::Readable;

use schema::SCHEMA;

pub use messages::{Attachment, Author, Message, SearchFilter};
pub use people::NewMemory;
pub use schedules::{Awaited, NewSchedule, OnMessage, Schedule};
pub use store::{STORE_KEY_CHARS, Stored, store_entry};
pub use turns::{PendingTurn, TurnStatus};

pub type Result<T> = std::result::Result<T, String>;

pub const READ_ROWS: usize = 200;
/// Longest row text read back, so one huge value can't fill imp's memory.
pub const ROW_CHARS: usize = 8_000;

#[derive(Clone)]
pub struct Db {
    options: PgOptions,
    sql: Arc<dyn Sql>,
}

pub struct ReadRows {
    pub rows: Vec<Value>,
    pub truncated: bool,
}

impl Db {
    pub async fn open(sql: Arc<dyn Sql>, options: PgOptions) -> Result<Self> {
        let statements: Vec<SqlStatement<'_>> = SCHEMA.iter().chain(crate::imprints::db::SCHEMA).map(|sql| SqlStatement { params: Vec::new(), sql }).collect();
        sql.run(SqlAccess::Schema, "imp.migrate", &statements).await.map_err(|error| error.to_string())?;
        Ok(Self { options, sql })
    }

    /// Runs a model's query as imp_reader over the channels it may read.
    pub async fn read_only(&self, channels: &Readable, query: &str) -> Result<ReadRows> {
        let query = crate::sql_guard::check(query)?;
        let digits = |id: &&str| id.bytes().all(|byte| byte.is_ascii_digit());
        let guild = Some(channels.guild()).filter(|id| id.bytes().all(|byte| byte.is_ascii_alphanumeric())).unwrap_or_default();
        let channels: Vec<&str> = channels.ids().iter().map(String::as_str).filter(digits).collect();
        let batch = format!(
            "BEGIN READ ONLY; \
             SET LOCAL statement_timeout = '5s'; \
             SELECT set_config('imp.guild', '{guild}', true), set_config('imp.channels', '{}', true); \
             SET LOCAL ROLE imp_reader; \
             SET LOCAL search_path = discord, pg_catalog; \
             SELECT current_user::text; \
             SELECT left(row_to_json(read)::text, {ROW_CHARS}) FROM (\n{query}\n) read LIMIT {}; \
             ROLLBACK",
            channels.join(","),
            READ_ROWS + 1,
        );
        let mut connection = PgConnection::connect(&self.options).await.map_err(|error| error.to_string())?;
        let results = connection.simple(&batch).await.map_err(|error| error.to_string());
        let _ = connection.close().await;
        let results = results?;

        let role = results.iter().position(|rows| rows.len() == 1 && rows[0].first().cloned().flatten().as_deref() == Some("imp_reader"));
        let Some(role) = role else { return Err("the reader role was not in effect, so nothing was returned".into()) };
        let mut rows: Vec<Value> = results
            .get(role + 1)
            .into_iter()
            .flatten()
            .filter_map(|row| row.first().cloned().flatten())
            .map(|text| serde_json::from_str(&text).unwrap_or(Value::String(text)))
            .collect();
        let truncated = rows.len() > READ_ROWS;
        rows.truncate(READ_ROWS);
        Ok(ReadRows { rows, truncated })
    }

    pub(crate) async fn query(&self, access: SqlAccess, operation: &'static str, sql: &'static str, params: &[&str]) -> Result<Vec<SqlRow>> {
        let statement = [SqlStatement { params: params.to_vec(), sql }];
        let mut results = self.sql.run(access, operation, &statement).await.map_err(|error| error.to_string())?;
        Ok(results.pop().unwrap_or_default())
    }

    async fn execute(&self, operation: &'static str, sql: &'static str, params: &[&str]) -> Result<()> {
        self.query(SqlAccess::Write, operation, sql, params).await.map(drop)
    }

    /// Runs a statement that returns the rows it changed; false when there were none.
    async fn changed(&self, operation: &'static str, sql: &'static str, params: &[&str]) -> Result<bool> {
        self.query(SqlAccess::Write, operation, sql, params).await.map(|rows| !rows.is_empty())
    }

    pub(crate) async fn transaction(&self, operation: &'static str, statements: &[SqlStatement<'_>]) -> Result<Vec<Vec<SqlRow>>> {
        self.sql.transaction(operation, statements).await.map_err(|error| error.to_string())
    }

    /// Fails when the database can't answer.
    pub async fn ping(&self) -> Result<()> {
        self.query(SqlAccess::Read, "imp.ping", "SELECT 1::text", &[]).await.map(drop)
    }

    pub async fn setting(&self, key: &str) -> Result<Option<String>> {
        let rows = self.query(SqlAccess::Read, "imp.setting", "SELECT value FROM settings WHERE key = $1", &[key]).await?;
        Ok(rows.first().map(|row| text(row, 0)))
    }

    pub async fn save_setting(&self, key: &str, value: &str) -> Result<()> {
        self.execute(
            "imp.save_setting",
            "INSERT INTO settings (key, value) VALUES ($1, $2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            &[key, value],
        )
        .await
    }
}

fn array(values: &[String]) -> String {
    let quoted: Vec<String> = values.iter().map(|value| format!("\"{}\"", value.replace(['"', '\\'], ""))).collect();
    format!("{{{}}}", quoted.join(","))
}

/// A text as far as a row keeps it.
fn cut(text: &str) -> String {
    text.chars().take(ROW_CHARS).collect()
}

fn value(row: &SqlRow, index: usize) -> Option<String> {
    row.get(index).cloned().flatten()
}

fn text(row: &SqlRow, index: usize) -> String {
    value(row, index).unwrap_or_default()
}

fn number(row: &SqlRow, index: usize) -> Option<i64> {
    value(row, index)?.parse().ok()
}

#[cfg(test)]
mod tests;
