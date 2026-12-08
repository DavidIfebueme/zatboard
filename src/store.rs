use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, ErrorCode, OptionalExtension};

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
CREATE TABLE IF NOT EXISTS users (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    reply_ua TEXT NOT NULL UNIQUE,
    display_name TEXT NOT NULL UNIQUE COLLATE NOCASE,
    is_admin INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL CHECK (status IN ('pending', 'active')),
    created_at INTEGER NOT NULL,
    banned_at INTEGER
);
CREATE TABLE IF NOT EXISTS sessions (
    token_hash BLOB PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users(id),
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    revoked_at INTEGER,
    caps INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS invites (
    code_hash BLOB PRIMARY KEY,
    created_by INTEGER,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    used_by INTEGER REFERENCES users(id),
    used_at INTEGER,
    revoked_at INTEGER
);
CREATE TABLE IF NOT EXISTS challenges (
    challenge_hash BLOB PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users(id),
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    used_at INTEGER
);
CREATE TABLE IF NOT EXISTS audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    actor_id INTEGER,
    action TEXT NOT NULL,
    target TEXT,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS responses (
    user_id INTEGER NOT NULL,
    request_id BLOB NOT NULL,
    response TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, request_id)
);
CREATE TABLE IF NOT EXISTS response_stats (
    user_id INTEGER NOT NULL,
    request_id BLOB NOT NULL,
    created_at INTEGER NOT NULL,
    command TEXT NOT NULL,
    raw_pages INTEGER NOT NULL,
    sent_pages INTEGER NOT NULL,
    raw_bytes INTEGER NOT NULL,
    sent_bytes INTEGER NOT NULL,
    codec TEXT NOT NULL,
    truncated INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (user_id, request_id)
);
CREATE TABLE IF NOT EXISTS limits (
    key TEXT NOT NULL,
    window INTEGER NOT NULL,
    count INTEGER NOT NULL,
    PRIMARY KEY (key, window)
);
CREATE TABLE IF NOT EXISTS failures (
    subject TEXT PRIMARY KEY,
    count INTEGER NOT NULL,
    locked_until INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS nodes (
    id INTEGER PRIMARY KEY,
    parent_id INTEGER REFERENCES nodes(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('file', 'directory')),
    owner_id INTEGER NOT NULL REFERENCES users(id),
    content TEXT,
    visibility TEXT NOT NULL CHECK (visibility IN ('private', 'members_read', 'members_write')),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (parent_id, name)
);
CREATE TABLE IF NOT EXISTS acl (
    node_id INTEGER NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    user_id INTEGER NOT NULL REFERENCES users(id),
    can_read INTEGER NOT NULL,
    can_write INTEGER NOT NULL,
    PRIMARY KEY (node_id, user_id)
);
CREATE TABLE IF NOT EXISTS outbox (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL REFERENCES users(id),
    request_id BLOB NOT NULL,
    page INTEGER NOT NULL,
    pages INTEGER NOT NULL,
    text TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('queued', 'sent')),
    attempts INTEGER NOT NULL DEFAULT 0,
    next_attempt_at INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    sent_at INTEGER,
    txid TEXT,
    dead_at INTEGER,
    UNIQUE (user_id, request_id, page)
);
CREATE TABLE IF NOT EXISTS chats (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    node_id INTEGER NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    user_id INTEGER NOT NULL REFERENCES users(id),
    request_id BLOB,
    body TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS chats_node_created ON chats (node_id, created_at, id);
CREATE TABLE IF NOT EXISTS spends (
    txid TEXT PRIMARY KEY,
    created_at INTEGER NOT NULL,
    pages INTEGER NOT NULL,
    fee_est_zat INTEGER NOT NULL,
    fee_actual_zat INTEGER,
    reason TEXT NOT NULL DEFAULT 'outbox'
);
CREATE INDEX IF NOT EXISTS spends_created ON spends (created_at);
";

const USER_COLUMNS: &str = "id, reply_ua, display_name, is_admin, status, banned_at";
const NODE_COLUMNS: &str =
    "id, parent_id, name, kind, owner_id, content, visibility, created_at, updated_at";

pub const ROOT_ID: i64 = 1;
pub const ROOT_NAME: &str = "/";
pub const BOARD_NAME: &str = "board";

#[derive(Clone)]
pub struct Store {
    connection: Arc<Mutex<Connection>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub id: i64,
    pub reply_ua: String,
    pub display_name: String,
    pub is_admin: bool,
    pub status: String,
    pub banned_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    pub created_by: Option<i64>,
    pub created_at: i64,
    pub expires_at: i64,
    pub used_at: Option<i64>,
    pub revoked_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    File,
    Directory,
}

impl NodeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Directory => "directory",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "file" => Some(Self::File),
            "directory" => Some(Self::Directory),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    Private,
    MembersRead,
    MembersWrite,
}

impl Visibility {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::MembersRead => "members_read",
            Self::MembersWrite => "members_write",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "private" => Some(Self::Private),
            "members_read" => Some(Self::MembersRead),
            "members_write" => Some(Self::MembersWrite),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub name: String,
    pub kind: NodeKind,
    pub owner_id: i64,
    pub content: Option<String>,
    pub visibility: Visibility,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Acl {
    pub can_read: bool,
    pub can_write: bool,
}

impl Acl {
    pub const NONE: Self = Self {
        can_read: false,
        can_write: false,
    };
}

pub struct NewNode<'a> {
    pub parent_id: i64,
    pub name: &'a str,
    pub kind: NodeKind,
    pub owner_id: i64,
    pub visibility: Visibility,
    pub content: Option<&'a str>,
    pub now: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageText {
    pub page: u8,
    pub pages: u8,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseStat<'a> {
    pub user_id: i64,
    pub request_id: [u8; 16],
    pub created_at: i64,
    pub command: &'a str,
    pub raw_pages: u32,
    pub sent_pages: u32,
    pub raw_bytes: u32,
    pub sent_bytes: u32,
    pub codec: &'a str,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxPage {
    pub id: i64,
    pub user_id: i64,
    pub request_id: [u8; 16],
    pub page: u8,
    pub pages: u8,
    pub attempts: u32,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spend {
    pub txid: String,
    pub created_at: i64,
    pub pages: u32,
    pub fee_est_zat: u64,
    pub fee_actual_zat: Option<u64>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatLine {
    pub created_at: i64,
    pub display_name: String,
    pub body: String,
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
            connection: Arc::new(Mutex::new(connection)),
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, StoreError> {
        self.connection
            .lock()
            .map_err(|_| StoreError::Write("store lock poisoned".to_string()))
    }

    pub fn cursor(&self) -> Result<Option<Cursor>, StoreError> {
        let connection = self.lock()?;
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

    pub fn integrity_check(&self) -> Result<String, StoreError> {
        let connection = self.lock()?;
        connection
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .map_err(|error| StoreError::Read(error.to_string()))
    }

    pub fn set_cursor(&self, cursor: Cursor) -> Result<(), StoreError> {
        let connection = self.lock()?;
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
        let mut connection = self.lock()?;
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
        let connection = self.lock()?;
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
        let connection = self.lock()?;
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

    pub fn create_invite(
        &self,
        code_hash: [u8; 32],
        created_by: Option<i64>,
        now: i64,
        expires_at: i64,
    ) -> Result<(), StoreError> {
        let connection = self.lock()?;
        connection
            .execute(
                "INSERT INTO invites (code_hash, created_by, created_at, expires_at, used_by, used_at, revoked_at)
                 VALUES (?1, ?2, ?3, ?4, NULL, NULL, NULL)",
                params![code_hash.as_slice(), created_by, now, expires_at],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(())
    }

    pub fn revoke_invite(&self, code_hash: [u8; 32], now: i64) -> Result<bool, StoreError> {
        let connection = self.lock()?;
        let updated = connection
            .execute(
                "UPDATE invites SET revoked_at = ?2
                 WHERE code_hash = ?1 AND used_at IS NULL AND revoked_at IS NULL",
                params![code_hash.as_slice(), now],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(updated == 1)
    }

    pub fn invites(&self) -> Result<Vec<Invite>, StoreError> {
        let connection = self.lock()?;
        let mut statement = connection
            .prepare(
                "SELECT created_by, created_at, expires_at, used_at, revoked_at
                 FROM invites
                 ORDER BY created_at, rowid",
            )
            .map_err(|error| StoreError::Read(error.to_string()))?;
        let rows = statement
            .query_map([], |row| {
                Ok(Invite {
                    created_by: row.get(0)?,
                    created_at: row.get(1)?,
                    expires_at: row.get(2)?,
                    used_at: row.get(3)?,
                    revoked_at: row.get(4)?,
                })
            })
            .map_err(|error| StoreError::Read(error.to_string()))?;
        let mut invites = Vec::new();
        for row in rows {
            invites.push(row.map_err(|error| StoreError::Read(error.to_string()))?);
        }
        Ok(invites)
    }

    pub fn register_user(
        &self,
        code_hash: [u8; 32],
        reply_ua: &str,
        display_name: &str,
        now: i64,
    ) -> Result<i64, StoreError> {
        let mut connection = self.lock()?;
        let transaction = connection
            .transaction()
            .map_err(|error| StoreError::Write(error.to_string()))?;
        let usable: Option<i64> = transaction
            .query_row(
                "SELECT 1 FROM invites
                 WHERE code_hash = ?1 AND used_at IS NULL AND revoked_at IS NULL AND expires_at > ?2",
                params![code_hash.as_slice(), now],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| StoreError::Read(error.to_string()))?;
        if usable.is_none() {
            return Err(StoreError::InviteUnavailable);
        }
        transaction
            .execute(
                "INSERT INTO users (reply_ua, display_name, is_admin, status, created_at)
                 VALUES (?1, ?2, 0, 'pending', ?3)",
                params![reply_ua, display_name, now],
            )
            .map_err(conflict_or_write)?;
        let user_id = transaction.last_insert_rowid();
        transaction
            .execute(
                "UPDATE invites SET used_by = ?2, used_at = ?3 WHERE code_hash = ?1",
                params![code_hash.as_slice(), user_id, now],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        transaction
            .commit()
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(user_id)
    }

    pub fn create_user(
        &self,
        reply_ua: &str,
        display_name: &str,
        is_admin: bool,
        now: i64,
    ) -> Result<i64, StoreError> {
        let connection = self.lock()?;
        connection
            .execute(
                "INSERT INTO users (reply_ua, display_name, is_admin, status, created_at)
                 VALUES (?1, ?2, ?3, 'active', ?4)",
                params![reply_ua, display_name, if is_admin { 1 } else { 0 }, now],
            )
            .map_err(conflict_or_write)?;
        Ok(connection.last_insert_rowid())
    }

    pub fn activate_user(&self, user_id: i64) -> Result<(), StoreError> {
        let connection = self.lock()?;
        connection
            .execute(
                "UPDATE users SET status = 'active' WHERE id = ?1 AND status = 'pending'",
                [user_id],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(())
    }

    pub fn user_by_reply(&self, reply_ua: &str) -> Result<Option<User>, StoreError> {
        let connection = self.lock()?;
        let mut statement = connection
            .prepare(&format!(
                "SELECT {USER_COLUMNS} FROM users WHERE reply_ua = ?1"
            ))
            .map_err(|error| StoreError::Read(error.to_string()))?;
        statement
            .query_row([reply_ua], user_from_row)
            .optional()
            .map_err(|error| StoreError::Read(error.to_string()))
    }

    pub fn user_by_id(&self, id: i64) -> Result<Option<User>, StoreError> {
        let connection = self.lock()?;
        let mut statement = connection
            .prepare(&format!("SELECT {USER_COLUMNS} FROM users WHERE id = ?1"))
            .map_err(|error| StoreError::Read(error.to_string()))?;
        statement
            .query_row([id], user_from_row)
            .optional()
            .map_err(|error| StoreError::Read(error.to_string()))
    }

    pub fn user_by_name(&self, display_name: &str) -> Result<Option<User>, StoreError> {
        let connection = self.lock()?;
        let mut statement = connection
            .prepare(&format!(
                "SELECT {USER_COLUMNS} FROM users WHERE display_name = ?1"
            ))
            .map_err(|error| StoreError::Read(error.to_string()))?;
        statement
            .query_row([display_name], user_from_row)
            .optional()
            .map_err(|error| StoreError::Read(error.to_string()))
    }

    pub fn users(&self) -> Result<Vec<User>, StoreError> {
        let connection = self.lock()?;
        let mut statement = connection
            .prepare(&format!("SELECT {USER_COLUMNS} FROM users ORDER BY id"))
            .map_err(|error| StoreError::Read(error.to_string()))?;
        let rows = statement
            .query_map([], user_from_row)
            .map_err(|error| StoreError::Read(error.to_string()))?;
        let mut users = Vec::new();
        for row in rows {
            users.push(row.map_err(|error| StoreError::Read(error.to_string()))?);
        }
        Ok(users)
    }

    pub fn set_banned(&self, user_id: i64, banned: bool, now: i64) -> Result<bool, StoreError> {
        let mut connection = self.lock()?;
        let transaction = connection
            .transaction()
            .map_err(|error| StoreError::Write(error.to_string()))?;
        let updated = transaction
            .execute(
                "UPDATE users SET banned_at = ?2 WHERE id = ?1",
                params![user_id, if banned { Some(now) } else { None }],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        if banned {
            transaction
                .execute(
                    "UPDATE sessions SET revoked_at = ?2
                     WHERE user_id = ?1 AND revoked_at IS NULL",
                    params![user_id, now],
                )
                .map_err(|error| StoreError::Write(error.to_string()))?;
            transaction
                .execute(
                    "UPDATE outbox SET status = 'sent', sent_at = ?2, dead_at = NULL
                     WHERE user_id = ?1 AND status = 'queued'",
                    params![user_id, now],
                )
                .map_err(|error| StoreError::Write(error.to_string()))?;
        }
        transaction
            .commit()
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(updated == 1)
    }

    pub fn create_session(
        &self,
        token_hash: [u8; 32],
        user_id: i64,
        now: i64,
        expires_at: i64,
    ) -> Result<(), StoreError> {
        let connection = self.lock()?;
        connection
            .execute(
                "INSERT INTO sessions (token_hash, user_id, created_at, expires_at, revoked_at)
                 VALUES (?1, ?2, ?3, ?4, NULL)",
                params![token_hash.as_slice(), user_id, now, expires_at],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(())
    }

    pub fn session_user(&self, token_hash: [u8; 32], now: i64) -> Result<Option<User>, StoreError> {
        let connection = self.lock()?;
        let mut statement = connection
            .prepare(&format!(
                "SELECT {USER_COLUMNS}
                 FROM sessions JOIN users ON users.id = sessions.user_id
                 WHERE sessions.token_hash = ?1
                   AND sessions.revoked_at IS NULL
                   AND sessions.expires_at > ?2
                   AND users.status = 'active'
                   AND users.banned_at IS NULL"
            ))
            .map_err(|error| StoreError::Read(error.to_string()))?;
        statement
            .query_row(params![token_hash.as_slice(), now], user_from_row)
            .optional()
            .map_err(|error| StoreError::Read(error.to_string()))
    }

    pub fn revoke_session(&self, token_hash: [u8; 32], now: i64) -> Result<(), StoreError> {
        let connection = self.lock()?;
        connection
            .execute(
                "UPDATE sessions SET revoked_at = ?2
                 WHERE token_hash = ?1 AND revoked_at IS NULL",
                params![token_hash.as_slice(), now],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(())
    }

    pub fn session_caps(&self, token_hash: [u8; 32]) -> Result<u8, StoreError> {
        let connection = self.lock()?;
        let mut statement = connection
            .prepare("SELECT caps FROM sessions WHERE token_hash = ?1")
            .map_err(|error| StoreError::Read(error.to_string()))?;
        let caps: Option<i64> = statement
            .query_row(params![token_hash.as_slice()], |row| row.get(0))
            .optional()
            .map_err(|error| StoreError::Read(error.to_string()))?;
        Ok(caps.and_then(|value| u8::try_from(value).ok()).unwrap_or(0))
    }

    pub fn set_session_caps(&self, token_hash: [u8; 32], caps: u8) -> Result<(), StoreError> {
        let connection = self.lock()?;
        connection
            .execute(
                "UPDATE sessions SET caps = ?2 WHERE token_hash = ?1",
                params![token_hash.as_slice(), i64::from(caps)],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(())
    }

    pub fn create_challenge(
        &self,
        challenge_hash: [u8; 32],
        user_id: i64,
        now: i64,
        expires_at: i64,
    ) -> Result<(), StoreError> {
        let connection = self.lock()?;
        connection
            .execute(
                "INSERT INTO challenges (challenge_hash, user_id, created_at, expires_at, used_at)
                 VALUES (?1, ?2, ?3, ?4, NULL)",
                params![challenge_hash.as_slice(), user_id, now, expires_at],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(())
    }

    pub fn consume_challenge(
        &self,
        challenge_hash: [u8; 32],
        now: i64,
    ) -> Result<Option<i64>, StoreError> {
        let mut connection = self.lock()?;
        let transaction = connection
            .transaction()
            .map_err(|error| StoreError::Write(error.to_string()))?;
        let user_id: Option<i64> = transaction
            .query_row(
                "SELECT user_id FROM challenges
                 WHERE challenge_hash = ?1 AND used_at IS NULL AND expires_at > ?2",
                params![challenge_hash.as_slice(), now],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| StoreError::Read(error.to_string()))?;
        let Some(user_id) = user_id else {
            return Ok(None);
        };
        let updated = transaction
            .execute(
                "UPDATE challenges SET used_at = ?2
                 WHERE challenge_hash = ?1 AND used_at IS NULL",
                params![challenge_hash.as_slice(), now],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        transaction
            .commit()
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok((updated == 1).then_some(user_id))
    }

    pub fn cached_response(
        &self,
        user_id: i64,
        request_id: [u8; 16],
    ) -> Result<Option<String>, StoreError> {
        let connection = self.lock()?;
        let mut statement = connection
            .prepare("SELECT response FROM responses WHERE user_id = ?1 AND request_id = ?2")
            .map_err(|error| StoreError::Read(error.to_string()))?;
        statement
            .query_row(params![user_id, request_id.as_slice()], |row| row.get(0))
            .optional()
            .map_err(|error| StoreError::Read(error.to_string()))
    }

    pub fn cache_response(
        &self,
        user_id: i64,
        request_id: [u8; 16],
        response: &str,
        now: i64,
    ) -> Result<(), StoreError> {
        let connection = self.lock()?;
        connection
            .execute(
                "INSERT INTO responses (user_id, request_id, response, created_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(user_id, request_id) DO UPDATE SET
                     response = excluded.response,
                     created_at = excluded.created_at",
                params![user_id, request_id.as_slice(), response, now],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(())
    }

    pub fn queue_pages(
        &self,
        user_id: i64,
        request_id: [u8; 16],
        pages: &[PageText],
        now: i64,
    ) -> Result<(), StoreError> {
        let mut connection = self.lock()?;
        let transaction = connection
            .transaction()
            .map_err(|error| StoreError::Write(error.to_string()))?;
        insert_pages(&transaction, user_id, request_id, pages, now)?;
        transaction
            .commit()
            .map_err(|error| StoreError::Write(error.to_string()))
    }

    pub fn queue_response(
        &self,
        user_id: i64,
        request_id: [u8; 16],
        pages: &[PageText],
        now: i64,
        cache: bool,
    ) -> Result<(), StoreError> {
        let first = pages
            .first()
            .ok_or_else(|| StoreError::Write("response has no pages".to_string()))?;
        let mut connection = self.lock()?;
        let transaction = connection
            .transaction()
            .map_err(|error| StoreError::Write(error.to_string()))?;
        insert_pages(&transaction, user_id, request_id, pages, now)?;
        if cache {
            transaction
                .execute(
                    "INSERT INTO responses (user_id, request_id, response, created_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(user_id, request_id) DO UPDATE SET
                         response = excluded.response,
                         created_at = excluded.created_at",
                    params![user_id, request_id.as_slice(), first.text, now],
                )
                .map_err(|error| StoreError::Write(error.to_string()))?;
        }
        transaction
            .commit()
            .map_err(|error| StoreError::Write(error.to_string()))
    }

    pub fn record_response_stats(&self, stat: &ResponseStat<'_>) -> Result<(), StoreError> {
        let connection = self.lock()?;
        connection
            .execute(
                "INSERT OR IGNORE INTO response_stats
                     (user_id, request_id, created_at, command, raw_pages, sent_pages,
                      raw_bytes, sent_bytes, codec, truncated)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    stat.user_id,
                    stat.request_id.as_slice(),
                    stat.created_at,
                    stat.command,
                    i64::from(stat.raw_pages),
                    i64::from(stat.sent_pages),
                    i64::from(stat.raw_bytes),
                    i64::from(stat.sent_bytes),
                    stat.codec,
                    i64::from(u8::from(stat.truncated))
                ],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(())
    }

    #[cfg(test)]
    pub fn response_stat_count(&self) -> Result<u32, StoreError> {
        let connection = self.lock()?;
        let count: i64 = connection
            .query_row("SELECT COUNT(*) FROM response_stats", [], |row| row.get(0))
            .map_err(|error| StoreError::Read(error.to_string()))?;
        Ok(u32::try_from(count).unwrap_or(u32::MAX))
    }

    pub fn outbox_pages(
        &self,
        user_id: i64,
        request_id: [u8; 16],
    ) -> Result<Vec<OutboxPage>, StoreError> {
        let connection = self.lock()?;
        let mut statement = connection
            .prepare(
                "SELECT id, user_id, request_id, page, pages, attempts, text
                 FROM outbox
                 WHERE user_id = ?1 AND request_id = ?2
                 ORDER BY page",
            )
            .map_err(|error| StoreError::Read(error.to_string()))?;
        let rows = statement
            .query_map(params![user_id, request_id.as_slice()], outbox_from_row)
            .map_err(|error| StoreError::Read(error.to_string()))?;
        let mut pages = Vec::new();
        for row in rows {
            pages.push(row.map_err(|error| StoreError::Read(error.to_string()))?);
        }
        Ok(pages)
    }

    pub fn queued_outbox_batch(&self, limit: usize) -> Result<Vec<OutboxPage>, StoreError> {
        let connection = self.lock()?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut statement = connection
            .prepare(
                "SELECT id, user_id, request_id, page, pages, attempts, text
                 FROM outbox
                 WHERE status = 'queued' AND next_attempt_at <= ?1 AND dead_at IS NULL
                 ORDER BY id
                 LIMIT ?2",
            )
            .map_err(|error| StoreError::Read(error.to_string()))?;
        let rows = statement
            .query_map(params![now(), limit], outbox_from_row)
            .map_err(|error| StoreError::Read(error.to_string()))?;
        let mut pages = Vec::new();
        for row in rows {
            pages.push(row.map_err(|error| StoreError::Read(error.to_string()))?);
        }
        Ok(pages)
    }

    pub fn queued_outbox(&self) -> Result<Vec<OutboxPage>, StoreError> {
        self.queued_outbox_batch(usize::MAX)
    }

    pub fn requeue_page(
        &self,
        user_id: i64,
        request_id: [u8; 16],
        page: u8,
    ) -> Result<bool, StoreError> {
        let connection = self.lock()?;
        let updated = connection
            .execute(
                "UPDATE outbox
                 SET status = 'queued', sent_at = NULL, next_attempt_at = 0,
                     dead_at = NULL, attempts = 0, txid = NULL
                 WHERE user_id = ?1 AND request_id = ?2 AND page = ?3",
                params![user_id, request_id.as_slice(), i64::from(page)],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(updated == 1)
    }

    pub fn record_sent_batch(
        &self,
        ids: &[i64],
        txids: &[String],
        fee_est_zat: u64,
        pages: u32,
        reason: &str,
        now: i64,
    ) -> Result<(), StoreError> {
        let mut connection = self.lock()?;
        let transaction = connection
            .transaction()
            .map_err(|error| StoreError::Write(error.to_string()))?;
        if let Some(first) = txids.first() {
            mark_sent_in(&transaction, ids, first)?;
        }
        for (index, txid) in txids.iter().enumerate() {
            let attributed_pages = if index == 0 { i64::from(pages) } else { 0 };
            let attributed_fee = if index == 0 { fee_est_zat } else { 0 };
            transaction
                .execute(
                    "INSERT OR IGNORE INTO spends
                         (txid, created_at, pages, fee_est_zat, fee_actual_zat, reason)
                     VALUES (?1, ?2, ?3, ?4, NULL, ?5)",
                    params![txid, now, attributed_pages, attributed_fee, reason],
                )
                .map_err(|error| StoreError::Write(error.to_string()))?;
        }
        transaction
            .commit()
            .map_err(|error| StoreError::Write(error.to_string()))
    }

    pub fn unreconciled_spends(&self, since: i64) -> Result<Vec<Spend>, StoreError> {
        let connection = self.lock()?;
        let mut statement = connection
            .prepare(
                "SELECT txid, created_at, pages, fee_est_zat, fee_actual_zat, reason
                 FROM spends
                 WHERE fee_actual_zat IS NULL AND created_at >= ?1
                 ORDER BY created_at",
            )
            .map_err(|error| StoreError::Read(error.to_string()))?;
        let rows = statement
            .query_map(params![since], spend_from_row)
            .map_err(|error| StoreError::Read(error.to_string()))?;
        let mut spends = Vec::new();
        for row in rows {
            spends.push(row.map_err(|error| StoreError::Read(error.to_string()))?);
        }
        Ok(spends)
    }

    pub fn set_spend_actual(&self, txid: &str, fee_zat: u64) -> Result<(), StoreError> {
        let connection = self.lock()?;
        connection
            .execute(
                "UPDATE spends SET fee_actual_zat = ?2 WHERE txid = ?1",
                params![txid, fee_zat],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(())
    }

    pub fn month_spend(&self, month_start: i64) -> Result<u64, StoreError> {
        let connection = self.lock()?;
        let total: i64 = connection
            .query_row(
                "SELECT coalesce(sum(coalesce(fee_actual_zat, fee_est_zat)), 0)
                 FROM spends
                 WHERE created_at >= ?1",
                params![month_start],
                |row| row.get(0),
            )
            .map_err(|error| StoreError::Read(error.to_string()))?;
        Ok(u64::try_from(total).unwrap_or(0))
    }

    pub fn mark_fee_alert(&self, month_key: i64) -> Result<bool, StoreError> {
        let connection = self.lock()?;
        let inserted = connection
            .execute(
                "INSERT OR IGNORE INTO limits (key, window, count)
                 VALUES ('fee_ceiling_alert', ?1, 1)",
                params![month_key],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(inserted == 1)
    }

    pub fn record_attempt_many(&self, ids: &[i64], backoff_seconds: i64) -> Result<(), StoreError> {
        if ids.is_empty() {
            return Ok(());
        }
        let connection = self.lock()?;
        let next_attempt_at = now() + backoff_seconds;
        let sql = format!(
            "UPDATE outbox
             SET attempts = attempts + 1, next_attempt_at = ?{}
             WHERE id IN ({})",
            ids.len() + 1,
            placeholders(ids.len())
        );
        let mut values: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(ids.len() + 1);
        for id in ids {
            values.push(id);
        }
        values.push(&next_attempt_at);
        connection
            .execute(&sql, values.as_slice())
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(())
    }

    pub fn dead_letter(&self, ids: &[i64]) -> Result<(), StoreError> {
        if ids.is_empty() {
            return Ok(());
        }
        let connection = self.lock()?;
        let sql = format!(
            "UPDATE outbox SET dead_at = ?{} WHERE id IN ({})",
            ids.len() + 1,
            placeholders(ids.len())
        );
        let mut values: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(ids.len() + 1);
        for id in ids {
            values.push(id);
        }
        let dead_at = now();
        values.push(&dead_at);
        connection
            .execute(&sql, values.as_slice())
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(())
    }

    #[cfg(test)]
    pub fn clear_outbox_backoff(&self) -> Result<(), StoreError> {
        let connection = self.lock()?;
        connection
            .execute("UPDATE outbox SET next_attempt_at = 0", [])
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(())
    }

    pub fn pending_outbox(&self) -> Result<u32, StoreError> {
        let connection = self.lock()?;
        let count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM outbox WHERE status = 'queued' AND dead_at IS NULL",
                [],
                |row| row.get(0),
            )
            .map_err(|error| StoreError::Read(error.to_string()))?;
        Ok(u32::try_from(count).unwrap_or(u32::MAX))
    }

    pub fn dead_outbox(&self) -> Result<u32, StoreError> {
        let connection = self.lock()?;
        let count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM outbox WHERE dead_at IS NOT NULL",
                [],
                |row| row.get(0),
            )
            .map_err(|error| StoreError::Read(error.to_string()))?;
        Ok(u32::try_from(count).unwrap_or(u32::MAX))
    }

    pub fn add_chat(
        &self,
        node_id: i64,
        user_id: i64,
        request_id: [u8; 16],
        body: &str,
        now: i64,
    ) -> Result<bool, StoreError> {
        let connection = self.lock()?;
        let changed = connection
            .execute(
                "INSERT INTO chats (node_id, user_id, request_id, body, created_at)
                 VALUES (
                     ?1,
                     ?2,
                     ?3,
                     ?4,
                     MAX(?5, COALESCE((SELECT MAX(created_at) + 1 FROM chats WHERE node_id = ?1), ?5))
                 )
                 ON CONFLICT(node_id, request_id) DO NOTHING",
                params![node_id, user_id, request_id.as_slice(), body, now],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(changed == 1)
    }

    pub fn history(
        &self,
        node_id: i64,
        limit: u32,
        before: Option<i64>,
    ) -> Result<Vec<ChatLine>, StoreError> {
        let connection = self.lock()?;
        let mut statement = connection
            .prepare(
                "SELECT chats.created_at, users.display_name, chats.body
                 FROM chats JOIN users ON users.id = chats.user_id
                 WHERE chats.node_id = ?1
                   AND (?2 IS NULL OR chats.created_at < ?2)
                 ORDER BY chats.created_at DESC, chats.id DESC
                 LIMIT ?3",
            )
            .map_err(|error| StoreError::Read(error.to_string()))?;
        let rows = statement
            .query_map(params![node_id, before, i64::from(limit)], |row| {
                Ok(ChatLine {
                    created_at: row.get(0)?,
                    display_name: row.get(1)?,
                    body: row.get(2)?,
                })
            })
            .map_err(|error| StoreError::Read(error.to_string()))?;
        let mut lines = Vec::new();
        for row in rows {
            lines.push(row.map_err(|error| StoreError::Read(error.to_string()))?);
        }
        lines.reverse();
        Ok(lines)
    }

    pub fn has_capacity(&self, key: &str, window: i64, limit: u32) -> Result<bool, StoreError> {
        let connection = self.lock()?;
        let count: Option<i64> = connection
            .query_row(
                "SELECT count FROM limits WHERE key = ?1 AND window = ?2",
                params![key, window],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| StoreError::Read(error.to_string()))?;
        Ok(count.unwrap_or(0) < i64::from(limit))
    }

    pub fn increment_limited(
        &self,
        key: &str,
        window: i64,
        limit: u32,
    ) -> Result<bool, StoreError> {
        let mut connection = self.lock()?;
        let transaction = connection
            .transaction()
            .map_err(|error| StoreError::Write(error.to_string()))?;
        let count: Option<i64> = transaction
            .query_row(
                "SELECT count FROM limits WHERE key = ?1 AND window = ?2",
                params![key, window],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| StoreError::Read(error.to_string()))?;
        let allowed = match count {
            None => {
                transaction
                    .execute(
                        "INSERT INTO limits (key, window, count) VALUES (?1, ?2, 1)",
                        params![key, window],
                    )
                    .map_err(|error| StoreError::Write(error.to_string()))?;
                true
            }
            Some(count) if count >= i64::from(limit) => false,
            Some(_) => {
                transaction
                    .execute(
                        "UPDATE limits SET count = count + 1 WHERE key = ?1 AND window = ?2",
                        params![key, window],
                    )
                    .map_err(|error| StoreError::Write(error.to_string()))?;
                true
            }
        };
        transaction
            .commit()
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(allowed)
    }

    pub fn is_locked(&self, subject: &str, now: i64) -> Result<bool, StoreError> {
        let connection = self.lock()?;
        let mut statement = connection
            .prepare("SELECT locked_until FROM failures WHERE subject = ?1")
            .map_err(|error| StoreError::Read(error.to_string()))?;
        let locked_until: Option<i64> = statement
            .query_row([subject], |row| row.get(0))
            .optional()
            .map_err(|error| StoreError::Read(error.to_string()))?;
        Ok(locked_until.is_some_and(|until| until > now))
    }

    pub fn record_failure(
        &self,
        subject: &str,
        now: i64,
        limit: u32,
        lockout_seconds: i64,
    ) -> Result<(), StoreError> {
        let mut connection = self.lock()?;
        let transaction = connection
            .transaction()
            .map_err(|error| StoreError::Write(error.to_string()))?;
        transaction
            .execute(
                "INSERT INTO failures (subject, count, locked_until) VALUES (?1, 1, 0)
                 ON CONFLICT(subject) DO UPDATE SET count = count + 1",
                [subject],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        let count: i64 = transaction
            .query_row(
                "SELECT count FROM failures WHERE subject = ?1",
                [subject],
                |row| row.get(0),
            )
            .map_err(|error| StoreError::Read(error.to_string()))?;
        if count >= i64::from(limit) {
            transaction
                .execute(
                    "UPDATE failures SET locked_until = ?2 WHERE subject = ?1",
                    params![subject, now.saturating_add(lockout_seconds)],
                )
                .map_err(|error| StoreError::Write(error.to_string()))?;
        }
        transaction
            .commit()
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(())
    }

    pub fn clear_failures(&self, subject: &str) -> Result<(), StoreError> {
        let connection = self.lock()?;
        connection
            .execute("DELETE FROM failures WHERE subject = ?1", [subject])
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(())
    }

    pub fn ensure_root(&self, owner_id: i64, now: i64) -> Result<(), StoreError> {
        let mut connection = self.lock()?;
        let transaction = connection
            .transaction()
            .map_err(|error| StoreError::Write(error.to_string()))?;
        transaction
            .execute(
                "INSERT INTO nodes
                     (id, parent_id, name, kind, owner_id, content, visibility, created_at, updated_at)
                 VALUES (?1, NULL, ?2, 'directory', ?3, NULL, 'members_read', ?4, ?4)
                 ON CONFLICT(id) DO NOTHING",
                params![ROOT_ID, ROOT_NAME, owner_id, now],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        transaction
            .execute(
                "INSERT INTO nodes
                     (parent_id, name, kind, owner_id, content, visibility, created_at, updated_at)
                 SELECT ?1, ?2, 'directory', ?3, NULL, 'members_write', ?4, ?4
                 WHERE NOT EXISTS (
                     SELECT 1 FROM nodes WHERE parent_id = ?1 AND name = ?2
                 )",
                params![ROOT_ID, BOARD_NAME, owner_id, now],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        transaction
            .commit()
            .map_err(|error| StoreError::Write(error.to_string()))
    }

    pub fn set_admin(&self, user_id: i64, is_admin: bool) -> Result<bool, StoreError> {
        let connection = self.lock()?;
        let updated = connection
            .execute(
                "UPDATE users SET is_admin = ?2 WHERE id = ?1",
                params![user_id, if is_admin { 1 } else { 0 }],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(updated == 1)
    }

    pub fn node(&self, id: i64) -> Result<Option<Node>, StoreError> {
        let connection = self.lock()?;
        let mut statement = connection
            .prepare(&format!("SELECT {NODE_COLUMNS} FROM nodes WHERE id = ?1"))
            .map_err(|error| StoreError::Read(error.to_string()))?;
        statement
            .query_row([id], node_from_row)
            .optional()
            .map_err(|error| StoreError::Read(error.to_string()))
    }

    pub fn child(&self, parent_id: i64, name: &str) -> Result<Option<Node>, StoreError> {
        let connection = self.lock()?;
        let mut statement = connection
            .prepare(&format!(
                "SELECT {NODE_COLUMNS} FROM nodes WHERE parent_id = ?1 AND name = ?2"
            ))
            .map_err(|error| StoreError::Read(error.to_string()))?;
        statement
            .query_row(params![parent_id, name], node_from_row)
            .optional()
            .map_err(|error| StoreError::Read(error.to_string()))
    }

    pub fn children(&self, parent_id: i64) -> Result<Vec<Node>, StoreError> {
        let connection = self.lock()?;
        let mut statement = connection
            .prepare(&format!(
                "SELECT {NODE_COLUMNS} FROM nodes WHERE parent_id = ?1 ORDER BY name"
            ))
            .map_err(|error| StoreError::Read(error.to_string()))?;
        let rows = statement
            .query_map([parent_id], node_from_row)
            .map_err(|error| StoreError::Read(error.to_string()))?;
        let mut nodes = Vec::new();
        for row in rows {
            nodes.push(row.map_err(|error| StoreError::Read(error.to_string()))?);
        }
        Ok(nodes)
    }

    pub fn create_node(&self, node: NewNode<'_>) -> Result<i64, StoreError> {
        let connection = self.lock()?;
        connection
            .execute(
                "INSERT INTO nodes
                     (parent_id, name, kind, owner_id, content, visibility, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
                params![
                    node.parent_id,
                    node.name,
                    node.kind.as_str(),
                    node.owner_id,
                    node.content,
                    node.visibility.as_str(),
                    node.now
                ],
            )
            .map_err(conflict_or_write)?;
        Ok(connection.last_insert_rowid())
    }

    pub fn update_content(&self, id: i64, content: &str, now: i64) -> Result<(), StoreError> {
        let connection = self.lock()?;
        connection
            .execute(
                "UPDATE nodes SET content = ?2, updated_at = ?3 WHERE id = ?1",
                params![id, content, now],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(())
    }

    pub fn update_visibility(
        &self,
        id: i64,
        visibility: Visibility,
        now: i64,
    ) -> Result<(), StoreError> {
        let connection = self.lock()?;
        connection
            .execute(
                "UPDATE nodes SET visibility = ?2, updated_at = ?3 WHERE id = ?1",
                params![id, visibility.as_str(), now],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(())
    }

    pub fn delete_node(&self, id: i64) -> Result<(), StoreError> {
        let connection = self.lock()?;
        connection
            .execute("DELETE FROM nodes WHERE id = ?1", [id])
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(())
    }

    pub fn acl(&self, node_id: i64, user_id: i64) -> Result<Option<Acl>, StoreError> {
        let connection = self.lock()?;
        let mut statement = connection
            .prepare("SELECT can_read, can_write FROM acl WHERE node_id = ?1 AND user_id = ?2")
            .map_err(|error| StoreError::Read(error.to_string()))?;
        statement
            .query_row(params![node_id, user_id], |row| {
                Ok(Acl {
                    can_read: row.get::<_, i64>(0)? != 0,
                    can_write: row.get::<_, i64>(1)? != 0,
                })
            })
            .optional()
            .map_err(|error| StoreError::Read(error.to_string()))
    }

    pub fn set_acl(
        &self,
        node_id: i64,
        user_id: i64,
        can_read: bool,
        can_write: bool,
    ) -> Result<(), StoreError> {
        let connection = self.lock()?;
        connection
            .execute(
                "INSERT INTO acl (node_id, user_id, can_read, can_write)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(node_id, user_id) DO UPDATE SET
                     can_read = excluded.can_read,
                     can_write = excluded.can_write",
                params![
                    node_id,
                    user_id,
                    if can_read { 1 } else { 0 },
                    if can_write { 1 } else { 0 }
                ],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(())
    }

    pub fn delete_acl(&self, node_id: i64, user_id: i64) -> Result<(), StoreError> {
        let connection = self.lock()?;
        connection
            .execute(
                "DELETE FROM acl WHERE node_id = ?1 AND user_id = ?2",
                params![node_id, user_id],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(())
    }

    pub fn audit(
        &self,
        actor_id: Option<i64>,
        action: &str,
        target: Option<&str>,
        now: i64,
    ) -> Result<(), StoreError> {
        let connection = self.lock()?;
        connection
            .execute(
                "INSERT INTO audit (actor_id, action, target, at) VALUES (?1, ?2, ?3, ?4)",
                params![actor_id, action, target, now],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
        Ok(())
    }
}

fn user_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<User> {
    Ok(User {
        id: row.get(0)?,
        reply_ua: row.get(1)?,
        display_name: row.get(2)?,
        is_admin: row.get::<_, i64>(3)? != 0,
        status: row.get(4)?,
        banned_at: row.get(5)?,
    })
}

fn placeholders(count: usize) -> String {
    (1..=count)
        .map(|index| format!("?{index}"))
        .collect::<Vec<_>>()
        .join(",")
}

fn mark_sent_in(
    transaction: &rusqlite::Transaction<'_>,
    ids: &[i64],
    txid: &str,
) -> Result<(), StoreError> {
    if ids.is_empty() {
        return Ok(());
    }
    let sql = format!(
        "UPDATE outbox
         SET status = 'sent', attempts = attempts + 1, sent_at = ?{}, txid = ?{}
         WHERE id IN ({})",
        ids.len() + 1,
        ids.len() + 2,
        placeholders(ids.len())
    );
    let mut values: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(ids.len() + 2);
    for id in ids {
        values.push(id);
    }
    let sent_at = now();
    values.push(&sent_at);
    values.push(&txid);
    transaction
        .execute(&sql, values.as_slice())
        .map_err(|error| StoreError::Write(error.to_string()))?;
    Ok(())
}

fn outbox_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<OutboxPage> {
    let request_id: Vec<u8> = row.get(2)?;
    let request_id = request_id.as_slice().try_into().map_err(|_| {
        rusqlite::Error::InvalidColumnType(2, "request_id".to_string(), rusqlite::types::Type::Blob)
    })?;
    Ok(OutboxPage {
        id: row.get(0)?,
        user_id: row.get(1)?,
        request_id,
        page: u8::try_from(row.get::<_, i64>(3)?).unwrap_or(u8::MAX),
        pages: u8::try_from(row.get::<_, i64>(4)?).unwrap_or(u8::MAX),
        attempts: u32::try_from(row.get::<_, i64>(5)?).unwrap_or(u32::MAX),
        text: row.get(6)?,
    })
}

fn spend_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Spend> {
    Ok(Spend {
        txid: row.get(0)?,
        created_at: row.get(1)?,
        pages: u32::try_from(row.get::<_, i64>(2)?).unwrap_or(u32::MAX),
        fee_est_zat: u64::try_from(row.get::<_, i64>(3)?).unwrap_or(0),
        fee_actual_zat: row
            .get::<_, Option<i64>>(4)?
            .and_then(|fee| u64::try_from(fee).ok()),
        reason: row.get(5)?,
    })
}

fn insert_pages(
    transaction: &rusqlite::Transaction<'_>,
    user_id: i64,
    request_id: [u8; 16],
    pages: &[PageText],
    now: i64,
) -> Result<(), StoreError> {
    let last_page = pages.last().map(|page| i64::from(page.page)).unwrap_or(0);
    transaction
        .execute(
            "DELETE FROM outbox WHERE user_id = ?1 AND request_id = ?2 AND page > ?3",
            params![user_id, request_id.as_slice(), last_page],
        )
        .map_err(|error| StoreError::Write(error.to_string()))?;
    for page in pages {
        transaction
            .execute(
                "INSERT INTO outbox
                     (user_id, request_id, page, pages, text, status, attempts, next_attempt_at, created_at, sent_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'queued', 0, 0, ?6, NULL)
                 ON CONFLICT(user_id, request_id, page) DO UPDATE SET
                     pages = excluded.pages,
                     text = excluded.text,
                     status = 'queued',
                     attempts = 0,
                     next_attempt_at = 0,
                     sent_at = NULL",
                params![
                    user_id,
                    request_id.as_slice(),
                    i64::from(page.page),
                    i64::from(page.pages),
                    page.text,
                    now
                ],
            )
            .map_err(|error| StoreError::Write(error.to_string()))?;
    }
    Ok(())
}

fn node_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Node> {
    let kind: String = row.get(3)?;
    let visibility: String = row.get(6)?;
    Ok(Node {
        id: row.get(0)?,
        parent_id: row.get(1)?,
        name: row.get(2)?,
        kind: NodeKind::parse(&kind).ok_or_else(|| {
            rusqlite::Error::InvalidColumnType(3, kind.clone(), rusqlite::types::Type::Text)
        })?,
        owner_id: row.get(4)?,
        content: row.get(5)?,
        visibility: Visibility::parse(&visibility).ok_or_else(|| {
            rusqlite::Error::InvalidColumnType(6, visibility.clone(), rusqlite::types::Type::Text)
        })?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

fn conflict_or_write(error: rusqlite::Error) -> StoreError {
    if let rusqlite::Error::SqliteFailure(inner, _) = &error {
        if inner.code == ErrorCode::ConstraintViolation {
            return StoreError::Conflict;
        }
    }
    StoreError::Write(error.to_string())
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

fn migrate(connection: &Connection) -> Result<(), StoreError> {
    let inbound = table_columns(connection, "inbound")?;
    if !inbound.iter().any(|column| column == "processed_at") {
        connection
            .execute("ALTER TABLE inbound ADD COLUMN processed_at INTEGER", [])
            .map_err(|error| StoreError::Migration(error.to_string()))?;
    }
    if !inbound.iter().any(|column| column == "text") {
        connection
            .execute(
                "ALTER TABLE inbound ADD COLUMN text TEXT NOT NULL DEFAULT ''",
                [],
            )
            .map_err(|error| StoreError::Migration(error.to_string()))?;
    }
    let invites = table_columns(connection, "invites")?;
    if !invites.iter().any(|column| column == "revoked_at") {
        connection
            .execute("ALTER TABLE invites ADD COLUMN revoked_at INTEGER", [])
            .map_err(|error| StoreError::Migration(error.to_string()))?;
    }
    let outbox = table_columns(connection, "outbox")?;
    if !outbox.iter().any(|column| column == "next_attempt_at") {
        connection
            .execute(
                "ALTER TABLE outbox ADD COLUMN next_attempt_at INTEGER NOT NULL DEFAULT 0",
                [],
            )
            .map_err(|error| StoreError::Migration(error.to_string()))?;
    }
    if !outbox.iter().any(|column| column == "txid") {
        connection
            .execute("ALTER TABLE outbox ADD COLUMN txid TEXT", [])
            .map_err(|error| StoreError::Migration(error.to_string()))?;
    }
    if !outbox.iter().any(|column| column == "dead_at") {
        connection
            .execute("ALTER TABLE outbox ADD COLUMN dead_at INTEGER", [])
            .map_err(|error| StoreError::Migration(error.to_string()))?;
    }
    let chats = table_columns(connection, "chats")?;
    if !chats.iter().any(|column| column == "request_id") {
        connection
            .execute("ALTER TABLE chats ADD COLUMN request_id BLOB", [])
            .map_err(|error| StoreError::Migration(error.to_string()))?;
    }
    connection
        .execute(
            "CREATE UNIQUE INDEX IF NOT EXISTS chats_request ON chats (node_id, request_id)",
            [],
        )
        .map_err(|error| StoreError::Migration(error.to_string()))?;
    let users = table_columns(connection, "users")?;
    if !users.iter().any(|column| column == "banned_at") {
        connection
            .execute("ALTER TABLE users ADD COLUMN banned_at INTEGER", [])
            .map_err(|error| StoreError::Migration(error.to_string()))?;
    }
    let sessions = table_columns(connection, "sessions")?;
    if !sessions.iter().any(|column| column == "caps") {
        connection
            .execute(
                "ALTER TABLE sessions ADD COLUMN caps INTEGER NOT NULL DEFAULT 0",
                [],
            )
            .map_err(|error| StoreError::Migration(error.to_string()))?;
    }
    Ok(())
}

fn table_columns(connection: &Connection, table: &str) -> Result<Vec<String>, StoreError> {
    let mut statement = connection
        .prepare(&format!("PRAGMA table_info({table})"))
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
    #[error("user reply address or display name already exists")]
    Conflict,
    #[error("invite is used or expired")]
    InviteUnavailable,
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

    fn open() -> (tempfile::TempDir, std::path::PathBuf, Store) {
        let dir = tempdir().unwrap();
        let path = dir.path().join("zatboard.db");
        let store = Store::open(&path).unwrap();
        (dir, path, store)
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

    #[test]
    fn migrates_identity_tables_into_a_phase_one_database() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("old.db");
        {
            let connection = Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE cursor (
                        id INTEGER PRIMARY KEY CHECK (id = 1),
                        height INTEGER NOT NULL,
                        block_hash BLOB NOT NULL
                    );
                    CREATE TABLE inbound (
                        txid TEXT NOT NULL,
                        memo_key BLOB NOT NULL,
                        height INTEGER NOT NULL,
                        block_hash BLOB NOT NULL,
                        received_at INTEGER NOT NULL,
                        processed_at INTEGER,
                        text TEXT NOT NULL DEFAULT '',
                        PRIMARY KEY (txid, memo_key)
                    );",
                )
                .unwrap();
        }
        let store = Store::open(&path).unwrap();
        store.create_invite([1; 32], None, 10, 100).unwrap();
        let user_id = store.create_user("u1old", "olduser", false, 10).unwrap();
        assert_eq!(store.user_by_id(user_id).unwrap().unwrap().status, "active");
        store
            .cache_response(user_id, [7; 16], "cached", 10)
            .unwrap();
        assert_eq!(
            store.cached_response(user_id, [7; 16]).unwrap().as_deref(),
            Some("cached")
        );
        assert!(store.increment_limited("challenge", 1, 10).unwrap());
        assert!(!store.is_locked("u1old", 10).unwrap());
        store.record_failure("u1old", 10, 1, 60).unwrap();
        assert!(store.is_locked("u1old", 10).unwrap());
    }

    #[test]
    fn invites_are_single_use_and_expire() {
        let (_dir, _path, store) = open();
        store.create_invite([1; 32], None, 10, 200).unwrap();
        assert!(store
            .register_user([1; 32], "u1first", "first", 100)
            .is_ok());
        assert!(matches!(
            store.register_user([1; 32], "u1second", "second", 101),
            Err(StoreError::InviteUnavailable)
        ));
        assert!(store.user_by_reply("u1second").unwrap().is_none());

        store.create_invite([2; 32], None, 10, 100).unwrap();
        assert!(matches!(
            store.register_user([2; 32], "u1late", "late", 101),
            Err(StoreError::InviteUnavailable)
        ));
        assert!(store.user_by_reply("u1late").unwrap().is_none());
    }

    #[test]
    fn revokes_an_invite() {
        let (_dir, _path, store) = open();
        store.create_invite([4; 32], None, 10, 200).unwrap();
        store.revoke_invite([4; 32], 20).unwrap();
        assert!(matches!(
            store.register_user([4; 32], "u1revoked", "revoked", 30),
            Err(StoreError::InviteUnavailable)
        ));
    }

    #[test]
    fn failed_user_insert_leaves_the_invite_redeemable() {
        let (_dir, _path, store) = open();
        store.create_invite([5; 32], None, 10, 200).unwrap();
        store.register_user([5; 32], "u1one", "same", 100).unwrap();
        store.create_invite([6; 32], None, 10, 200).unwrap();
        assert!(matches!(
            store.register_user([6; 32], "u1two", "same", 100),
            Err(StoreError::Conflict)
        ));
        assert!(store
            .register_user([6; 32], "u1three", "different", 100)
            .is_ok());
    }

    #[test]
    fn register_user_refuses_an_unusable_invite_without_creating_a_user() {
        let (_dir, _path, store) = open();
        store.create_invite([1; 32], None, 10, 200).unwrap();
        let first = store
            .register_user([1; 32], "u1first", "first", 100)
            .unwrap();
        assert!(store
            .register_user([1; 32], "u1second", "second", 100)
            .is_err());
        assert!(store.user_by_reply("u1second").unwrap().is_none());

        store.create_invite([2; 32], None, 10, 100).unwrap();
        assert!(store.register_user([2; 32], "u1late", "late", 101).is_err());
        assert!(store.user_by_reply("u1late").unwrap().is_none());

        assert_eq!(
            store.user_by_id(first).unwrap().unwrap().display_name,
            "first"
        );
    }

    #[test]
    fn registered_users_are_pending_until_activation() {
        let (_dir, _path, store) = open();
        store.create_invite([3; 32], None, 10, 200).unwrap();
        let user_id = store
            .register_user([3; 32], "u1pending", "pending", 100)
            .unwrap();
        assert_eq!(
            store.user_by_id(user_id).unwrap().unwrap().status,
            "pending"
        );
        store.create_session([9; 32], user_id, 100, 1_000).unwrap();
        assert!(store.session_user([9; 32], 100).unwrap().is_none());
        store.activate_user(user_id).unwrap();
        assert!(store.session_user([9; 32], 100).unwrap().is_some());
    }

    #[test]
    fn duplicate_reply_and_display_name_conflict() {
        let (_dir, _path, store) = open();
        store.create_user("u1alice", "Alice", false, 10).unwrap();
        assert!(matches!(
            store.create_user("u1alice", "other", false, 11),
            Err(StoreError::Conflict)
        ));
        assert!(matches!(
            store.create_user("u1other", "alice", false, 12),
            Err(StoreError::Conflict)
        ));
        assert_eq!(
            store.user_by_name("ALICE").unwrap().unwrap().reply_ua,
            "u1alice"
        );
    }

    #[test]
    fn sessions_expire_and_revoke() {
        let (_dir, _path, store) = open();
        let user_id = store
            .create_user("u1session", "session", false, 10)
            .unwrap();
        store.create_session([1; 32], user_id, 100, 200).unwrap();
        assert!(store.session_user([1; 32], 199).unwrap().is_some());
        assert!(store.session_user([1; 32], 200).unwrap().is_none());

        store.revoke_session([1; 32], 150).unwrap();
        assert!(store.session_user([1; 32], 151).unwrap().is_none());
    }

    #[test]
    fn challenges_are_one_time_and_expire() {
        let (_dir, _path, store) = open();
        let user_id = store
            .create_user("u1challenge", "challenge", false, 10)
            .unwrap();
        store.create_challenge([1; 32], user_id, 100, 200).unwrap();
        assert_eq!(
            store.consume_challenge([1; 32], 150).unwrap(),
            Some(user_id)
        );
        assert_eq!(store.consume_challenge([1; 32], 150).unwrap(), None);

        store.create_challenge([2; 32], user_id, 100, 200).unwrap();
        assert_eq!(store.consume_challenge([2; 32], 200).unwrap(), None);
        assert_eq!(
            store.consume_challenge([2; 32], 199).unwrap(),
            Some(user_id)
        );
    }

    #[test]
    fn caches_responses_per_user_and_request() {
        let (_dir, _path, store) = open();
        store.cache_response(1, [1; 16], "one", 10).unwrap();
        store.cache_response(2, [1; 16], "two", 11).unwrap();
        assert_eq!(
            store.cached_response(1, [1; 16]).unwrap().as_deref(),
            Some("one")
        );
        assert_eq!(
            store.cached_response(2, [1; 16]).unwrap().as_deref(),
            Some("two")
        );
        assert_eq!(store.cached_response(1, [2; 16]).unwrap(), None);
        store.cache_response(1, [1; 16], "again", 12).unwrap();
        assert_eq!(
            store.cached_response(1, [1; 16]).unwrap().as_deref(),
            Some("again")
        );
    }

    #[test]
    fn blocks_requests_at_the_limit() {
        let (_dir, _path, store) = open();
        assert!(store.increment_limited("command:1", 100, 2).unwrap());
        assert!(store.increment_limited("command:1", 100, 2).unwrap());
        assert!(!store.increment_limited("command:1", 100, 2).unwrap());
        assert!(store.increment_limited("command:1", 101, 2).unwrap());
        assert!(store.increment_limited("command:2", 100, 2).unwrap());
    }

    #[test]
    fn locks_a_subject_after_repeated_failures() {
        let (_dir, _path, store) = open();
        store.record_failure("u1bad", 100, 2, 60).unwrap();
        assert!(!store.is_locked("u1bad", 100).unwrap());
        store.record_failure("u1bad", 100, 2, 60).unwrap();
        assert!(store.is_locked("u1bad", 159).unwrap());
        assert!(!store.is_locked("u1bad", 160).unwrap());
        store.record_failure("u1bad", 200, 2, 60).unwrap();
        assert!(store.is_locked("u1bad", 200).unwrap());
        store.clear_failures("u1bad").unwrap();
        assert!(!store.is_locked("u1bad", 200).unwrap());
    }

    #[test]
    fn audit_rows_persist() {
        let (_dir, path, store) = open();
        store
            .audit(Some(4), "invite.create", Some("code"), 100)
            .unwrap();
        store.audit(None, "board.start", None, 101).unwrap();
        drop(store);
        let connection = Connection::open(&path).unwrap();
        let rows: i64 = connection
            .query_row("SELECT COUNT(*) FROM audit", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 2);
        let action: String = connection
            .query_row(
                "SELECT action FROM audit WHERE actor_id = 4 AND target = 'code'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(action, "invite.create");
    }

    #[test]
    fn ensure_root_is_idempotent_and_sets_visibilities() {
        let (_dir, _path, store) = open();
        let admin = store.create_user("u1admin", "admin", true, 10).unwrap();
        store.ensure_root(admin, 10).unwrap();
        store.ensure_root(admin, 20).unwrap();

        let root = store.node(ROOT_ID).unwrap().unwrap();
        assert_eq!(root.parent_id, None);
        assert_eq!(root.name, ROOT_NAME);
        assert_eq!(root.kind, NodeKind::Directory);
        assert_eq!(root.visibility, Visibility::MembersRead);
        assert_eq!(root.owner_id, admin);

        let nodes = store.children(ROOT_ID).unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].name, BOARD_NAME);
        assert_eq!(nodes[0].kind, NodeKind::Directory);
        assert_eq!(nodes[0].visibility, Visibility::MembersWrite);
        assert_eq!(nodes[0].owner_id, admin);
    }

    #[test]
    fn deleting_a_node_cascades_its_subtree_and_acl_rows() {
        let (_dir, path, store) = open();
        let owner = store.create_user("u1owner", "owner", false, 10).unwrap();
        let target = store.create_user("u1target", "target", false, 10).unwrap();
        store.ensure_root(owner, 10).unwrap();
        let parent = store.child(ROOT_ID, BOARD_NAME).unwrap().unwrap();
        let child = store
            .create_node(NewNode {
                parent_id: parent.id,
                name: "folder",
                kind: NodeKind::Directory,
                owner_id: owner,
                visibility: Visibility::Private,
                content: None,
                now: 20,
            })
            .unwrap();
        let grandchild = store
            .create_node(NewNode {
                parent_id: child,
                name: "note",
                kind: NodeKind::File,
                owner_id: owner,
                visibility: Visibility::Private,
                content: Some("hidden"),
                now: 21,
            })
            .unwrap();
        store.set_acl(child, target, true, false).unwrap();
        store.set_acl(grandchild, target, true, true).unwrap();

        store.delete_node(child).unwrap();

        assert!(store.node(child).unwrap().is_none());
        assert!(store.node(grandchild).unwrap().is_none());
        drop(store);
        let connection = Connection::open(&path).unwrap();
        let rows: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM acl WHERE node_id IN (?1, ?2)",
                params![child, grandchild],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(rows, 0);
    }

    #[test]
    fn opening_an_existing_store_adds_the_filesystem_tables() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("old.db");
        {
            let connection = Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE users (
                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                        reply_ua TEXT NOT NULL UNIQUE,
                        display_name TEXT NOT NULL UNIQUE COLLATE NOCASE,
                        is_admin INTEGER NOT NULL DEFAULT 0,
                        status TEXT NOT NULL CHECK (status IN ('pending', 'active')),
                        created_at INTEGER NOT NULL
                    );",
                )
                .unwrap();
        }
        let store = Store::open(&path).unwrap();
        let admin = store.create_user("u1admin", "admin", true, 10).unwrap();
        store.ensure_root(admin, 10).unwrap();
        assert_eq!(
            store.node(ROOT_ID).unwrap().unwrap().visibility,
            Visibility::MembersRead
        );
        assert!(store.child(ROOT_ID, BOARD_NAME).unwrap().is_some());
    }

    #[test]
    fn a_repeated_chat_request_is_stored_once() {
        let (_dir, _path, store) = open();
        let user = store.create_user("u1alice", "alice", false, 10).unwrap();
        store.ensure_root(user, 10).unwrap();
        let board = store.child(ROOT_ID, BOARD_NAME).unwrap().unwrap();
        assert!(store
            .add_chat(board.id, user, [7; 16], "hello", 10)
            .unwrap());
        assert!(!store
            .add_chat(board.id, user, [7; 16], "hello", 11)
            .unwrap());
        assert_eq!(store.history(board.id, 10, None).unwrap().len(), 1);
    }

    #[test]
    fn chats_in_the_same_second_get_distinct_timestamps() {
        let (_dir, _path, store) = open();
        let user = store.create_user("u1alice", "alice", false, 10).unwrap();
        store.ensure_root(user, 10).unwrap();
        let board = store.child(ROOT_ID, BOARD_NAME).unwrap().unwrap();
        store.add_chat(board.id, user, [8; 16], "one", 10).unwrap();
        store.add_chat(board.id, user, [9; 16], "two", 10).unwrap();
        let lines = store.history(board.id, 10, None).unwrap();
        assert_eq!(lines.len(), 2);
        assert!(lines[1].created_at > lines[0].created_at);
        let page = store
            .history(board.id, 1, Some(lines[1].created_at))
            .unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].body, "one");
    }

    #[test]
    fn a_failed_page_waits_before_the_next_attempt() {
        let (_dir, _path, store) = open();
        let user = store.create_user("u1alice", "alice", false, 10).unwrap();
        let pages = [PageText {
            page: 1,
            pages: 1,
            text: "x".to_string(),
        }];
        store.queue_pages(user, [1; 16], &pages, 10).unwrap();
        let queued = store.queued_outbox().unwrap();
        assert_eq!(queued.len(), 1);
        store.record_attempt_many(&[queued[0].id], 3600).unwrap();
        assert!(store.queued_outbox().unwrap().is_empty());
        assert_eq!(store.pending_outbox().unwrap(), 1);
    }

    #[test]
    fn a_batch_marks_every_page_sent_with_one_txid() {
        let (_dir, _path, store) = open();
        let user = store.create_user("u1alice", "alice", false, 10).unwrap();
        let pages = [
            PageText {
                page: 1,
                pages: 2,
                text: "one".to_string(),
            },
            PageText {
                page: 2,
                pages: 2,
                text: "two".to_string(),
            },
        ];
        store.queue_pages(user, [2; 16], &pages, 10).unwrap();
        assert_eq!(store.queued_outbox_batch(1).unwrap().len(), 1);
        let queued = store.queued_outbox_batch(16).unwrap();
        assert_eq!(queued.len(), 2);
        let ids: Vec<i64> = queued.iter().map(|page| page.id).collect();
        store
            .record_sent_batch(&ids, &["tx-batch".to_string()], 0, 2, "outbox", 10)
            .unwrap();
        assert!(store.queued_outbox().unwrap().is_empty());
        assert_eq!(store.pending_outbox().unwrap(), 0);
        let txid: String = store
            .lock()
            .unwrap()
            .query_row("SELECT txid FROM outbox WHERE id = ?1", [ids[0]], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(txid, "tx-batch");
    }

    #[test]
    fn record_sent_batch_marks_pages_and_records_a_spend() {
        let (_dir, _path, store) = open();
        let user = store.create_user("u1alice", "alice", false, 10).unwrap();
        let pages = [
            PageText {
                page: 1,
                pages: 2,
                text: "one".to_string(),
            },
            PageText {
                page: 2,
                pages: 2,
                text: "two".to_string(),
            },
        ];
        store.queue_pages(user, [4; 16], &pages, 10).unwrap();
        let ids: Vec<i64> = store
            .queued_outbox_batch(16)
            .unwrap()
            .iter()
            .map(|page| page.id)
            .collect();
        store
            .record_sent_batch(&ids, &["tx-batch".to_string()], 20_000, 2, "outbox", 100)
            .unwrap();

        assert_eq!(store.pending_outbox().unwrap(), 0);
        let spends = store.unreconciled_spends(0).unwrap();
        assert_eq!(spends.len(), 1);
        assert_eq!(spends[0].txid, "tx-batch");
        assert_eq!(spends[0].created_at, 100);
        assert_eq!(spends[0].pages, 2);
        assert_eq!(spends[0].fee_est_zat, 20_000);
        assert_eq!(spends[0].fee_actual_zat, None);
        assert_eq!(spends[0].reason, "outbox");
        let txid: String = store
            .lock()
            .unwrap()
            .query_row("SELECT txid FROM outbox WHERE id = ?1", [ids[0]], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(txid, "tx-batch");
    }

    #[test]
    fn a_multi_transaction_batch_records_one_spend_per_txid() {
        let (_dir, _path, store) = open();
        let user = store.create_user("u1alice", "alice", false, 10).unwrap();
        let pages = [
            PageText {
                page: 1,
                pages: 2,
                text: "one".to_string(),
            },
            PageText {
                page: 2,
                pages: 2,
                text: "two".to_string(),
            },
        ];
        store.queue_pages(user, [5; 16], &pages, 10).unwrap();
        let ids: Vec<i64> = store
            .queued_outbox_batch(16)
            .unwrap()
            .iter()
            .map(|page| page.id)
            .collect();
        store
            .record_sent_batch(
                &ids,
                &["tx-a".to_string(), "tx-b".to_string()],
                20_000,
                2,
                "outbox",
                100,
            )
            .unwrap();

        let spends = store.unreconciled_spends(0).unwrap();
        assert_eq!(spends.len(), 2);
        assert_eq!(spends[0].pages, 2);
        assert_eq!(spends[1].pages, 0);
        assert_eq!(spends[0].fee_est_zat, 20_000);
        assert_eq!(spends[1].fee_est_zat, 0);
        let txid: String = store
            .lock()
            .unwrap()
            .query_row("SELECT txid FROM outbox WHERE id = ?1", [ids[0]], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(txid, "tx-a");
    }

    #[test]
    fn month_spend_prefers_the_actual_fee() {
        let (_dir, _path, store) = open();
        store
            .record_sent_batch(&[], &["tx-est".to_string()], 20_000, 1, "outbox", 100)
            .unwrap();
        store
            .record_sent_batch(&[], &["tx-actual".to_string()], 20_000, 1, "outbox", 100)
            .unwrap();
        store.set_spend_actual("tx-actual", 15_000).unwrap();

        assert_eq!(store.month_spend(100).unwrap(), 35_000);
        assert_eq!(store.month_spend(101).unwrap(), 0);
    }

    #[test]
    fn mark_fee_alert_fires_once_per_month() {
        let (_dir, _path, store) = open();
        assert!(store.mark_fee_alert(202_312).unwrap());
        assert!(!store.mark_fee_alert(202_312).unwrap());
        assert!(store.mark_fee_alert(202_401).unwrap());
    }

    #[test]
    fn a_dead_page_is_excluded_and_revived_by_a_request() {
        let (_dir, _path, store) = open();
        let user = store.create_user("u1alice", "alice", false, 10).unwrap();
        let pages = [PageText {
            page: 1,
            pages: 1,
            text: "x".to_string(),
        }];
        store.queue_pages(user, [3; 16], &pages, 10).unwrap();
        let queued = store.queued_outbox_batch(16).unwrap();
        store.dead_letter(&[queued[0].id]).unwrap();
        assert!(store.queued_outbox().unwrap().is_empty());
        assert_eq!(store.dead_outbox().unwrap(), 1);
        assert_eq!(store.pending_outbox().unwrap(), 0);
        assert!(store.requeue_page(user, [3; 16], 1).unwrap());
        assert_eq!(store.queued_outbox().unwrap().len(), 1);
        assert_eq!(store.dead_outbox().unwrap(), 0);
        assert_eq!(store.pending_outbox().unwrap(), 1);
    }

    #[test]
    fn session_caps_default_to_zero_and_persist() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("zatboard.db");
        let user;
        {
            let store = Store::open(&path).unwrap();
            user = store.create_user("u1caps", "caps", false, 10).unwrap();
            store.create_session([1; 32], user, 20, 1_000).unwrap();
            assert_eq!(store.session_caps([1; 32]).unwrap(), 0);
            store.set_session_caps([1; 32], 1).unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.session_caps([1; 32]).unwrap(), 1);
    }

    #[test]
    fn migrates_a_sessions_table_without_caps() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("old.db");
        {
            let connection = Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE sessions (
                        token_hash BLOB PRIMARY KEY,
                        user_id INTEGER NOT NULL,
                        created_at INTEGER NOT NULL,
                        expires_at INTEGER NOT NULL,
                        revoked_at INTEGER
                    );",
                )
                .unwrap();
        }
        let store = Store::open(&path).unwrap();
        let user = store
            .create_user("u1oldcaps", "oldcaps", false, 10)
            .unwrap();
        store.create_session([2; 32], user, 20, 1_000).unwrap();
        assert_eq!(store.session_caps([2; 32]).unwrap(), 0);
    }

    #[test]
    fn records_response_stats_once_per_request() {
        let (_dir, _path, store) = open();
        let user = store.create_user("u1stats", "stats", false, 10).unwrap();
        let request_id = [1u8; 16];
        let stat = ResponseStat {
            user_id: user,
            request_id,
            created_at: 20,
            command: "ls",
            raw_pages: 4,
            sent_pages: 2,
            raw_bytes: 1_000,
            sent_bytes: 600,
            codec: "deflate",
            truncated: false,
        };
        store.record_response_stats(&stat).unwrap();
        store
            .record_response_stats(&ResponseStat {
                raw_pages: 99,
                codec: "raw",
                ..stat.clone()
            })
            .unwrap();
        let connection = store.lock().unwrap();
        let (raw_pages, codec): (i64, String) = connection
            .query_row(
                "SELECT raw_pages, codec FROM response_stats
                 WHERE user_id = ?1 AND request_id = ?2",
                params![user, request_id.as_slice()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((raw_pages, codec.as_str()), (4, "deflate"));
    }

    #[test]
    fn queue_response_skips_the_cache_when_asked() {
        let (_dir, _path, store) = open();
        let user = store.create_user("u1cache", "cache", false, 10).unwrap();
        let pages = [PageText {
            page: 1,
            pages: 1,
            text: "page".to_string(),
        }];
        store
            .queue_response(user, [1; 16], &pages, 10, false)
            .unwrap();
        assert!(store.cached_response(user, [1; 16]).unwrap().is_none());
        assert_eq!(store.outbox_pages(user, [1; 16]).unwrap().len(), 1);

        store
            .queue_response(user, [2; 16], &pages, 10, true)
            .unwrap();
        assert_eq!(
            store.cached_response(user, [2; 16]).unwrap().as_deref(),
            Some("page")
        );
        assert_eq!(store.outbox_pages(user, [2; 16]).unwrap().len(), 1);
    }

    #[test]
    fn migrates_an_outbox_without_txid_or_dead_at() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("zatboard.db");
        {
            let connection = Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE outbox (
                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                        user_id INTEGER NOT NULL,
                        request_id BLOB NOT NULL,
                        page INTEGER NOT NULL,
                        pages INTEGER NOT NULL,
                        text TEXT NOT NULL,
                        status TEXT NOT NULL CHECK (status IN ('queued', 'sent')),
                        attempts INTEGER NOT NULL DEFAULT 0,
                        created_at INTEGER NOT NULL,
                        sent_at INTEGER,
                        UNIQUE (user_id, request_id, page)
                    );",
                )
                .unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert!(store.queued_outbox_batch(16).unwrap().is_empty());
        let _again = Store::open(&path).unwrap();
    }

    #[test]
    fn integrity_check_reports_ok() {
        let (_dir, _path, store) = open();
        let owner = store.create_user("u1owner", "owner", false, 10).unwrap();
        store.ensure_root(owner, 10).unwrap();
        assert_eq!(store.integrity_check().unwrap(), "ok");
    }

    #[test]
    fn lists_invites_with_their_lifecycle_state() {
        let (_dir, _path, store) = open();
        store.create_invite([1; 32], Some(7), 10, 200).unwrap();
        store.create_invite([2; 32], None, 20, 300).unwrap();
        store.create_invite([3; 32], None, 30, 400).unwrap();
        store.register_user([1; 32], "u1used", "used", 40).unwrap();
        store.revoke_invite([2; 32], 50).unwrap();

        let invites = store.invites().unwrap();
        assert_eq!(invites.len(), 3);
        assert_eq!(invites[0].created_by, Some(7));
        assert!(invites[0].used_at.is_some());
        assert!(invites[1].revoked_at.is_some());
        assert!(invites[2].used_at.is_none());
        assert!(invites[2].revoked_at.is_none());
    }

    #[test]
    fn bans_a_user_and_revokes_their_sessions_until_unbanned() {
        let (_dir, _path, store) = open();
        let user = store.create_user("u1ban", "ban", false, 10).unwrap();
        store.create_session([1; 32], user, 20, 1_000).unwrap();
        assert!(store.session_user([1; 32], 30).unwrap().is_some());

        assert!(store.set_banned(user, true, 40).unwrap());
        assert!(store.user_by_id(user).unwrap().unwrap().banned_at.is_some());
        assert!(store.session_user([1; 32], 50).unwrap().is_none());

        assert!(store.set_banned(user, false, 60).unwrap());
        let restored = store.user_by_id(user).unwrap().unwrap();
        assert!(restored.banned_at.is_none());
        assert_eq!(restored.status, "active");
        assert!(store.session_user([1; 32], 70).unwrap().is_none());
        assert!(!store.set_banned(9_999, true, 80).unwrap());
    }

    #[test]
    fn lists_users_in_id_order() {
        let (_dir, _path, store) = open();
        let first = store.create_user("u1first", "first", false, 10).unwrap();
        let second = store.create_user("u1second", "second", true, 20).unwrap();
        let users = store.users().unwrap();
        assert_eq!(
            users.iter().map(|user| user.id).collect::<Vec<_>>(),
            vec![first, second]
        );
        assert!(users[1].is_admin);
    }
}
