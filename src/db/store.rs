//! The server store: values people ask imp to keep by key.

use nanocode::durability::{SqlAccess, SqlRow};
use serde_json::Value;

use super::{Db, Result, array, number, text};

use crate::discord::cache::Readable;

/// The server store's limits: a key's length and a value's size (as JSON).
pub const STORE_KEY_CHARS: usize = 100;
pub const STORE_VALUE_BYTES: usize = 8 << 10;
/// Keys one list returns.
const STORE_LISTED: usize = 200;

/// A kept value and who set it when.
#[derive(Debug, PartialEq)]
pub struct Stored {
    pub key: String,
    pub value: String,
    pub updated_at: i64,
    pub updated_by: String,
}

/// Checks a store key and value against the limits; the value as the JSON text to keep.
pub fn store_entry(key: &str, value: &Value) -> Result<String> {
    let chars = key.chars().count();
    if chars == 0 || chars > STORE_KEY_CHARS || key.chars().any(char::is_control) {
        return Err(format!("key must be 1 to {STORE_KEY_CHARS} characters, without line breaks"));
    }
    let text = value.to_string();
    if text.len() > STORE_VALUE_BYTES {
        return Err(format!("value is {} bytes as JSON; at most {STORE_VALUE_BYTES} fit, so split it over several keys", text.len()));
    }
    Ok(text)
}

fn to_stored(row: &SqlRow) -> Stored {
    Stored { key: text(row, 0), value: text(row, 1), updated_at: number(row, 2).unwrap_or_default(), updated_by: text(row, 3) }
}

impl Db {
    /// A store value, when the key exists in one of these channels.
    pub async fn store_get(&self, guild: &str, key: &str, channels: &Readable) -> Result<Option<Stored>> {
        let rows = self
            .query(
                SqlAccess::Read,
                "imp.store_get",
                "SELECT key, value, updated_at::text, updated_by FROM store WHERE guild_id = $1 AND key = $2 AND channel_id = ANY($3::text[])",
                &[guild, key, &array(channels.ids())],
            )
            .await?;
        Ok(rows.first().map(to_stored))
    }

    /// Keeps a value under a key (value already checked by store_entry), made in channel. An existing key must have
    /// been made in one of these channels, and stays in its channel; false when it wasn't.
    pub async fn store_set(&self, guild: &str, channel: &str, entry: &Stored, channels: &Readable) -> Result<bool> {
        let Stored { key, value, updated_at: now, updated_by: by } = entry;
        self.changed(
            "imp.store_set",
            "INSERT INTO store (guild_id, key, value, channel_id, updated_at, updated_by)
                 VALUES ($1, $2, $3, $4, $5::bigint, $6)
                 ON CONFLICT (guild_id, key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at, updated_by = excluded.updated_by
                   WHERE store.channel_id = ANY($7::text[])
                 RETURNING key",
            &[guild, key, value, channel, &now.to_string(), by, &array(channels.ids())],
        )
        .await
    }

    /// Drops a key made in one of these channels; false when there is none.
    pub async fn store_delete(&self, guild: &str, key: &str, channels: &Readable) -> Result<bool> {
        self.changed(
            "imp.store_delete",
            "DELETE FROM store WHERE guild_id = $1 AND key = $2 AND channel_id = ANY($3::text[]) RETURNING key",
            &[guild, key, &array(channels.ids())],
        )
        .await
    }

    /// The keys starting with a prefix made in these channels, in key order, at most STORE_LISTED.
    pub async fn store_list(&self, guild: &str, prefix: &str, channels: &Readable) -> Result<Vec<Stored>> {
        let rows = self
            .query(
                SqlAccess::Read,
                "imp.store_list",
                "SELECT key, value, updated_at::text, updated_by FROM store
                 WHERE guild_id = $1 AND left(key, length($2)) = $2 AND channel_id = ANY($3::text[]) ORDER BY key LIMIT $4::bigint",
                &[guild, prefix, &array(channels.ids()), &STORE_LISTED.to_string()],
            )
            .await?;
        Ok(rows.iter().map(to_stored).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_entries_keep_to_the_limits() {
        assert_eq!(store_entry("bets/game", &serde_json::json!({ "sam": 5 })).unwrap(), r#"{"sam":5}"#);
        assert!(store_entry("", &Value::Null).is_err());
        assert!(store_entry(&"k".repeat(STORE_KEY_CHARS), &Value::Null).is_ok());
        assert!(store_entry(&"k".repeat(STORE_KEY_CHARS + 1), &Value::Null).is_err());
        assert!(store_entry("a\nb", &Value::Null).is_err());
        // A JSON string's quotes count toward the size.
        assert!(store_entry("k", &Value::String("x".repeat(STORE_VALUE_BYTES - 2))).is_ok());
        assert!(store_entry("k", &Value::String("x".repeat(STORE_VALUE_BYTES - 1))).is_err());
    }
}
