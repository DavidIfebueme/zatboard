use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension};

use crate::cursor::Cursor;
use crate::transport::InboundMemo;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS cursor (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    height INTEGER NOT NULL,
    block_hash BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS inbound (
    txid TEXT NOT NULL,
    memo_key BLOB NOT NULL,
    height INTEGER NOT NULL,
    block_hash BLOB NOT NULL,
    received_at INTEGER NOT NULL,
    PRIMARY KEY (txid, memo_key)
);
";

pub struct Store {
    connection: Mutex<Connection>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)
                .map_err(|error| StoreError::Write(error.to_string()))?;
        }
        let connection =
            Connection::open(path).map_err(|error| StoreError::Write(error.to_string()))?;
        connection
            .execute_batch(
                "PRAGMA journal_mode=WAL;
                 PRAGMA busy_timeout=5000;
                 PRAGMA foreign_keys=ON;",
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        connection
            .execute_batch(SCHEMA)
            .map_err(|error| StoreError::Migration(error.to_string()))?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    pub fn cursor(&self) -> Result<Option<Cursor>, StoreError> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| StoreError::Read("store lock poisoned".to_string()))?;
        let mut statement = connection
            .prepare("SELECT height, block_hash FROM cursor WHERE id = 1")
            .map_err(|error| StoreError::Read(error.to_string()))?;
        let row = statement
            .query_row([], |row| {
                let height: i64 = row.get(0)?;
                let hash: Vec<u8> = row.get(1)?;
                Ok((height, hash))
            })
            .optional()
            .map_err(|error| StoreError::Read(error.to_string()))?;
        let Some((height, hash)) = row else {
            return Ok(None);
        };
        let height = u32::try_from(height).map_err(|_| {
            StoreError::Read(format!("stored cursor height {height} does not fit in u32"))
        })?;
        let block_hash = hash
            .as_slice()
            .try_into()
            .map_err(|_| StoreError::CorruptHash { height })?;
        Ok(Some(Cursor { height, block_hash }))
    }

    pub fn set_cursor(&self, cursor: Cursor) -> Result<(), StoreError> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| StoreError::Write("store lock poisoned".to_string()))?;
        connection
            .execute(
                "INSERT INTO cursor (id, height, block_hash) VALUES (1, ?1, ?2)
                 ON CONFLICT(id) DO UPDATE SET
                     height = excluded.height,
                     block_hash = excluded.block_hash",
                params![i64::from(cursor.height), cursor.block_hash.as_slice()],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(())
    }

    pub fn record_inbound(&self, memo: &InboundMemo) -> Result<bool, StoreError> {
        let received_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs() as i64)
            .unwrap_or(0);
        let connection = self
            .connection
            .lock()
            .map_err(|_| StoreError::Write("store lock poisoned".to_string()))?;
        let inserted = connection
            .execute(
                "INSERT OR IGNORE INTO inbound
                     (txid, memo_key, height, block_hash, received_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    memo.txid,
                    memo.memo_key.as_slice(),
                    i64::from(memo.height),
                    memo.block_hash.as_slice(),
                    received_at
                ],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(inserted == 1)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("store read failed: {0}")]
    Read(String),
    #[error("store write failed: {0}")]
    Write(String),
    #[error("store migration failed: {0}")]
    Migration(String),
    #[error("corrupt block hash stored at height {height}")]
    CorruptHash { height: u32 },
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn memo(txid: &str, memo_key: [u8; 32], height: u32) -> InboundMemo {
        InboundMemo {
            txid: txid.to_string(),
            memo_key,
            height,
            block_hash: [height as u8; 32],
            text: format!("memo-{txid}"),
        }
    }

    #[test]
    fn cursor_round_trips_across_reopen() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("nested").join("zatboard.db");
        let cursor = Cursor {
            height: 3_456_789,
            block_hash: [7; 32],
        };
        {
            let store = Store::open(&path).unwrap();
            assert_eq!(store.cursor().unwrap(), None);
            store.set_cursor(cursor).unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.cursor().unwrap(), Some(cursor));
    }

    #[test]
    fn inbound_dedupes_on_txid_and_memo_key() {
        let dir = tempdir().unwrap();
        let store = Store::open(&dir.path().join("zatboard.db")).unwrap();
        let first = memo("tx-1", [1; 32], 100);
        assert!(store.record_inbound(&first).unwrap());
        assert!(!store.record_inbound(&first).unwrap());
        assert!(store.record_inbound(&memo("tx-1", [2; 32], 100)).unwrap());
    }
}
