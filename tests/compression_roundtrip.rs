use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use rusqlite::Connection;
use tempfile::tempdir;
use zatboard::admin::init_admin;
use zatboard::body::{Body, Command, Response};
use zatboard::client::{self, BoardConfig};
use zatboard::envelope::{Envelope, Flags, Kind};
use zatboard::fs::Fs;
use zatboard::handler::{Handler, HandlerConfig};
use zatboard::identity::{token_hash, Identity};
use zatboard::store::Store;
use zatboard::transport::{BatchItem, InboundMemo, MemoTransport, TransportError, TxId};

const CLIENT: &str = "utest10c5kutapazdnf8ztl3pu43nkfsjx89fy3uuff8tsmxm6s86j37pe7uz94z5jhkl49pqe8yz75rlsaygexk6jpaxwx0esjr8wm5ut7d5s";
const ADMIN: &str =
    "ztestsapling1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfhgwqu";
const COORDINATOR: &str =
    "ztestsapling1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfhgwqu";
const NOW: i64 = 1_000;

struct Bus {
    client: Vec<InboundMemo>,
    coordinator: Vec<InboundMemo>,
    next_tx: u64,
    next_memo: u64,
}

struct Relay {
    address: String,
    is_client: bool,
    bus: Arc<Mutex<Bus>>,
}

impl Relay {
    fn new(address: &str, is_client: bool, bus: Arc<Mutex<Bus>>) -> Self {
        Self {
            address: address.to_string(),
            is_client,
            bus,
        }
    }

    fn memo_id(counter: u64) -> [u8; 32] {
        let mut key = [0u8; 32];
        key[24..].copy_from_slice(&counter.to_be_bytes());
        key
    }
}

#[async_trait]
impl MemoTransport for Relay {
    async fn own_address(&self) -> Result<String, TransportError> {
        Ok(self.address.clone())
    }

    async fn balance_zat(&self) -> Result<u64, TransportError> {
        Ok(1_000_000_000)
    }

    async fn synced_height(&self) -> Result<u32, TransportError> {
        Ok(1)
    }

    async fn block_hash(&self, _height: u32) -> Result<[u8; 32], TransportError> {
        Ok([1; 32])
    }

    async fn sync(&self) -> Result<(), TransportError> {
        Ok(())
    }

    async fn received_since(&self, _height: u32) -> Result<Vec<InboundMemo>, TransportError> {
        let bus = self.bus.lock().unwrap();
        Ok(if self.is_client {
            bus.client.clone()
        } else {
            bus.coordinator.clone()
        })
    }

    async fn send(&self, to: &str, memo: &[u8]) -> Result<TxId, TransportError> {
        self.send_many(&[BatchItem {
            to: to.to_string(),
            memo: memo.to_vec(),
        }])
        .await
    }

    async fn send_many(&self, items: &[BatchItem]) -> Result<TxId, TransportError> {
        let mut bus = self.bus.lock().unwrap();
        bus.next_tx += 1;
        let txid = format!("tx-{}", bus.next_tx);
        for item in items {
            bus.next_memo += 1;
            let memo = InboundMemo {
                txid: txid.clone(),
                memo_key: Relay::memo_id(bus.next_memo),
                height: 1,
                block_hash: [1; 32],
                text: String::from_utf8(item.memo.clone())
                    .map_err(|error| TransportError::Memo(error.to_string()))?,
            };
            if self.is_client {
                bus.coordinator.push(memo);
            } else {
                bus.client.push(memo);
            }
        }
        Ok(TxId(txid))
    }
}

async fn drive(handler: &Handler, coordinator: &Relay, store: &Store) {
    for memo in coordinator.received_since(0).await.unwrap() {
        if !store.claim_inbound(&memo).unwrap() {
            continue;
        }
        handler.handle(&memo, NOW).await.unwrap();
        store.mark_processed(&memo).unwrap();
    }
    handler.flush_outbox().await.unwrap();
}

fn setup() -> (
    tempfile::TempDir,
    Store,
    Handler,
    Arc<Relay>,
    Arc<Relay>,
    [u8; 16],
    i64,
) {
    let dir = tempdir().unwrap();
    let path = dir.path().join("zatboard.db");
    let store = Store::open(&path).unwrap();
    let identity = Identity::new(store.clone());
    init_admin(&store, ADMIN, "admin", NOW).unwrap();
    let invite = identity.issue_invite(None, 1, NOW).unwrap();
    let registration = identity
        .register(CLIENT.to_string(), "alice".to_string(), invite, NOW)
        .unwrap();
    let session = identity.authenticate(registration.challenge, NOW).unwrap();
    let user = identity.verify_token(session.token, NOW).unwrap();
    let fs = Fs::new(store.clone());
    let directory = "/board/roundtrip".to_string();
    fs.mkdir(&user, &directory, NOW).unwrap();
    for index in 0..30 {
        fs.chat(
            &user,
            &directory,
            [index as u8; 16],
            &format!("line {index:02} {}", "z".repeat(50)),
            NOW + i64::from(index),
        )
        .unwrap();
    }
    let bus = Arc::new(Mutex::new(Bus {
        client: Vec::new(),
        coordinator: Vec::new(),
        next_tx: 0,
        next_memo: 0,
    }));
    let client = Arc::new(Relay::new(CLIENT, true, bus.clone()));
    let coordinator = Arc::new(Relay::new(COORDINATOR, false, bus));
    let handler = Handler::new(
        identity,
        store.clone(),
        coordinator.clone(),
        HandlerConfig {
            daily_challenge_limit: 100,
            hourly_command_limit: 1_000,
            failed_attempt_limit: 3,
            lockout_seconds: 3_600,
            balance_floor_zat: 0,
            max_monthly_fee_zat: 0,
            outbox_batch_size: 16,
            compression_enabled: true,
        },
    );
    (
        dir,
        store,
        handler,
        client,
        coordinator,
        session.token,
        user.id,
    )
}

async fn run_history(
    client: &Relay,
    coordinator: &Relay,
    handler: &Handler,
    store: &Store,
    token: [u8; 16],
) -> Response {
    let board = BoardConfig {
        name: "test".to_string(),
        address: COORDINATOR.to_string(),
        reply: Some(CLIENT.to_string()),
        token: Some(token),
        protocol: client::PROTOCOL_VERSION,
    };
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let driving = {
        let done = done.clone();
        async move {
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                drive(handler, coordinator, store).await;
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
    };
    let command = async {
        let result = client::execute_command(
            client,
            &board,
            Command::History {
                path: "/board/roundtrip".to_string(),
                limit: 200,
                before: None,
            },
        )
        .await;
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        result.unwrap()
    };
    let (_, response) = tokio::join!(driving, command);
    response
}

fn latest_codec(path: &std::path::Path, user_id: i64) -> (String, i64, i64) {
    Connection::open(path)
        .unwrap()
        .query_row(
            "SELECT codec, raw_pages, sent_pages FROM response_stats
             WHERE user_id = ?1 ORDER BY rowid DESC LIMIT 1",
            [user_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
}

#[tokio::test]
async fn a_compressed_history_round_trips_and_a_raw_one_matches() {
    let (dir, store, handler, client, coordinator, token, user_id) = setup();
    let path = dir.path().join("zatboard.db");

    let caps = Envelope {
        kind: Kind::Command,
        flags: Flags::new(0),
        id: [9; 16],
        token,
        page: 1,
        pages: 1,
        body: Body::Command(Command::Caps { bits: 1 }).encode().unwrap(),
    }
    .encode()
    .unwrap();
    client.send(COORDINATOR, caps.as_bytes()).await.unwrap();
    drive(&handler, &coordinator, &store).await;
    assert_eq!(store.session_caps(token_hash(token)).unwrap(), 1);

    let Response::Ok { data: compressed } =
        run_history(&client, &coordinator, &handler, &store, token).await
    else {
        panic!("expected a compressed history response");
    };
    assert!(compressed.contains("line 00"), "{compressed}");
    let (codec, raw_pages, sent_pages) = latest_codec(&path, user_id);
    assert_eq!(codec, "deflate");
    assert!(raw_pages > sent_pages, "raw {raw_pages}, sent {sent_pages}");

    store.set_session_caps(token_hash(token), 0).unwrap();
    let Response::Ok { data: raw } =
        run_history(&client, &coordinator, &handler, &store, token).await
    else {
        panic!("expected a raw history response");
    };
    assert_eq!(raw, compressed);
    let (codec, raw_pages, sent_pages) = latest_codec(&path, user_id);
    assert_eq!(codec, "raw");
    assert_eq!(raw_pages, sent_pages);
}
