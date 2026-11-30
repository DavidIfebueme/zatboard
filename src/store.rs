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
    processed_at INTEGER,
    text TEXT NOT NULL DEFAULT '',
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
        secure(path)?;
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
        migrate(&connection)?;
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

    pub fn claim_inbound(&self, memo: &InboundMemo) -> Result<bool, StoreError> {
        let received_at = now();
        let mut connection = self
            .connection
            .lock()
            .map_err(|_| StoreError::Write("store lock poisoned".to_string()))?;
        let transaction = connection
            .transaction()
            .map_err(|error| StoreError::Write(error.to_string()))?;
        transaction
            .execute(
                "INSERT OR IGNORE INTO inbound
                     (txid, memo_key, height, block_hash, received_at, processed_at, text)
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6)",
                params![
                    memo.txid,
                    memo.memo_key.as_slice(),
                    i64::from(memo.height),
                    memo.block_hash.as_slice(),
                    received_at,
                    memo.text
                ],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        let unprocessed: i64 = transaction
            .query_row(
                "SELECT processed_at IS NULL FROM inbound WHERE txid = ?1 AND memo_key = ?2",
                params![memo.txid, memo.memo_key.as_slice()],
                |row| row.get(0),
            )
            .map_err(|error| StoreError::Read(error.to_string()))?;
        transaction
            .commit()
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(unprocessed != 0)
    }

    pub fn mark_processed(&self, memo: &InboundMemo) -> Result<(), StoreError> {
        let processed_at = now();
        let connection = self
            .connection
            .lock()
            .map_err(|_| StoreError::Write("store lock poisoned".to_string()))?;
        let updated = connection
            .execute(
                "UPDATE inbound SET processed_at = ?1 WHERE txid = ?2 AND memo_key = ?3",
                params![processed_at, memo.txid, memo.memo_key.as_slice()],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        if updated == 0 {
            return Err(StoreError::Write("inbound row not found".to_string()));
        }
        Ok(())
    }

    pub fn pending(&self) -> Result<Vec<InboundMemo>, StoreError> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| StoreError::Read("store lock poisoned".to_string()))?;
        let mut statement = connection
            .prepare(
                "SELECT txid, memo_key, height, block_hash, text
                 FROM inbound
                 WHERE processed_at IS NULL
                 ORDER BY height, txid",
            )
            .map_err(|error| StoreError::Read(error.to_string()))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Vec<u8>>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })
            .map_err(|error| StoreError::Read(error.to_string()))?;
        let mut memos = Vec::new();
        for row in rows {
            let (txid, key, height, hash, text) =
                row.map_err(|error| StoreError::Read(error.to_string()))?;
            let height = u32::try_from(height).map_err(|_| {
                StoreError::Read(format!("stored memo height {height} does not fit in u32"))
            })?;
            let memo_key: [u8; 32] = key
                .as_slice()
                .try_into()
                .map_err(|_| StoreError::CorruptHash { height })?;
            let block_hash: [u8; 32] = hash
                .as_slice()
                .try_into()
                .map_err(|_| StoreError::CorruptHash { height })?;
            memos.push(InboundMemo {
                txid,
                memo_key,
                height,
                block_hash,
                text,
            });
        }
        Ok(memos)
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

fn migrate(connection: &Connection) -> Result<(), StoreError> {
    let columns = inbound_columns(connection)?;
    if !columns.iter().any(|column| column == "processed_at") {
        connection
            .execute("ALTER TABLE inbound ADD COLUMN processed_at INTEGER", [])
            .map_err(|error| StoreError::Migration(error.to_string()))?;
    }
    if !columns.iter().any(|column| column == "text") {
        connection
            .execute(
                "ALTER TABLE inbound ADD COLUMN text TEXT NOT NULL DEFAULT ''",
                [],
            )
            .map_err(|error| StoreError::Migration(error.to_string()))?;
    }
    Ok(())
}

fn inbound_columns(connection: &Connection) -> Result<Vec<String>, StoreError> {
    let mut statement = connection
        .prepare("PRAGMA table_info(inbound)")
        .map_err(|error| StoreError::Migration(error.to_string()))?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|error| StoreError::Migration(error.to_string()))?;
    let mut columns = Vec::new();
    for row in rows {
        columns.push(row.map_err(|error| StoreError::Migration(error.to_string()))?);
    }
    Ok(columns)
}

#[cfg(unix)]
fn secure(path: &Path) -> Result<(), StoreError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|error| StoreError::Write(error.to_string()))
}

#[cfg(not(unix))]
fn secure(_: &Path) -> Result<(), StoreError> {
    Ok(())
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
    fn claims_inbound_once_and_redelivers_unprocessed() {
        let dir = tempdir().unwrap();
        let store = Store::open(&dir.path().join("zatboard.db")).unwrap();
        let first = memo("tx-1", [1; 32], 100);
        assert!(store.claim_inbound(&first).unwrap());
        assert_eq!(store.pending().unwrap(), vec![first.clone()]);
        assert!(store.claim_inbound(&first).unwrap());
        store.mark_processed(&first).unwrap();
        assert!(store.pending().unwrap().is_empty());
        assert!(!store.claim_inbound(&first).unwrap());
        assert!(store.claim_inbound(&memo("tx-1", [2; 32], 100)).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn store_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let path = dir.path().join("zatboard.db");
        let _store = Store::open(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn migrates_an_inbound_table_without_processed_at() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("old.db");
        {
            let connection = Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE inbound (
                        txid TEXT NOT NULL,
                        memo_key BLOB NOT NULL,
                        height INTEGER NOT NULL,
                        block_hash BLOB NOT NULL,
                        received_at INTEGER NOT NULL,
                        PRIMARY KEY (txid, memo_key)
                    );",
                )
                .unwrap();
        }
        let store = Store::open(&path).unwrap();
        let old = memo("tx-old", [1; 32], 1);
        assert!(store.claim_inbound(&old).unwrap());
        assert_eq!(store.pending().unwrap(), vec![old]);
    }
}
