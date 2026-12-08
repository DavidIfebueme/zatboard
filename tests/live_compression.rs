use std::env;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rand::rngs::OsRng;
use rand::RngCore;
use rusqlite::{params, Connection};
use zatboard::body::{Body, Command, Response};
use zatboard::client::{self, BoardConfig};
use zatboard::config::CoordinatorConfig;
use zatboard::envelope::{Envelope, Flags, Kind};
use zatboard::fs::Fs;
use zatboard::handler::{Handler, HandlerConfig};
use zatboard::identity::{token_hash, Identity};
use zatboard::store::Store;
use zatboard::transport::MemoTransport;
use zatboard::zingolib_transport::ZingolibTransport;

const POLL_INTERVAL: Duration = Duration::from_secs(5);

fn load(var: &str) -> CoordinatorConfig {
    let path = env::var(var)
        .unwrap_or_else(|_| panic!("{var} must name a wallet config file for the live test"));
    CoordinatorConfig::load(Path::new(&path))
        .unwrap_or_else(|error| panic!("failed to load {path}: {error}"))
}

fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before the epoch")
        .as_secs() as i64
}

fn next_id() -> [u8; 16] {
    let mut id = [0u8; 16];
    OsRng.fill_bytes(&mut id);
    id
}

async fn drive(
    coordinator: &dyn MemoTransport,
    handler: &Handler,
    store: &Store,
) -> Result<(), String> {
    coordinator
        .sync()
        .await
        .map_err(|error| format!("coordinator sync failed: {error}"))?;
    let memos = coordinator
        .received_since(0)
        .await
        .map_err(|error| format!("failed to read coordinator memos: {error}"))?;
    for memo in memos {
        if !store
            .claim_inbound(&memo)
            .map_err(|error| format!("failed to claim txid {}: {error}", memo.txid))?
        {
            continue;
        }
        handler
            .handle(&memo, now_seconds())
            .await
            .map_err(|error| format!("handler failed for txid {}: {error}", memo.txid))?;
        store
            .mark_processed(&memo)
            .map_err(|error| format!("failed to mark txid {} processed: {error}", memo.txid))?;
    }
    let report = handler
        .flush_outbox()
        .await
        .map_err(|error| format!("failed to flush the outbox: {error}"))?;
    if report.blocked {
        return Err(report
            .last_error
            .unwrap_or_else(|| "the outbox is blocked".to_string()));
    }
    Ok(())
}

struct Stat {
    codec: String,
    raw_pages: i64,
    sent_pages: i64,
}

fn latest_stat(path: &Path, user_id: i64) -> Stat {
    let connection = Connection::open(path).expect("failed to open the coordinator database");
    connection
        .query_row(
            "SELECT codec, raw_pages, sent_pages FROM response_stats
             WHERE user_id = ?1 ORDER BY rowid DESC LIMIT 1",
            params![user_id],
            |row| {
                Ok(Stat {
                    codec: row.get(0)?,
                    raw_pages: row.get(1)?,
                    sent_pages: row.get(2)?,
                })
            },
        )
        .expect("no response stats row for the user")
}

async fn history(
    client: &dyn MemoTransport,
    coordinator: &dyn MemoTransport,
    handler: &Handler,
    store: &Store,
    board: &BoardConfig,
    directory: &str,
) -> Response {
    let done = Arc::new(AtomicBool::new(false));
    let driver = async {
        while !done.load(Ordering::Relaxed) {
            if let Err(error) = drive(coordinator, handler, store).await {
                eprintln!("drive error: {error}");
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    };
    let command = async {
        let deadline = std::time::Instant::now() + Duration::from_secs(600);
        loop {
            let result = client::execute_command(
                client,
                board,
                Command::History {
                    path: directory.to_string(),
                    limit: 200,
                    before: None,
                },
            )
            .await;
            match result {
                Ok(response) => {
                    done.store(true, Ordering::Relaxed);
                    return response;
                }
                Err(error) => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "history command failed: {error}"
                    );
                    eprintln!("history command failed, retrying: {error}");
                    tokio::time::sleep(Duration::from_secs(15)).await;
                }
            }
        }
    };
    let (_, response) = tokio::join!(driver, command);
    response
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn compresses_a_capped_history_and_sends_raw_to_an_uncapped_one() {
    let client_config = load("ZATBOARD_CLIENT_CONFIG");
    let coordinator_config = load("ZATBOARD_COORDINATOR_CONFIG");

    let client: Arc<dyn MemoTransport> = Arc::new(
        ZingolibTransport::open(
            &client_config.data_dir,
            &client_config.indexer,
            client_config.chain,
        )
        .await
        .expect("failed to open the client wallet"),
    );
    let coordinator: Arc<dyn MemoTransport> = Arc::new(
        ZingolibTransport::open(
            &coordinator_config.data_dir,
            &coordinator_config.indexer,
            coordinator_config.chain,
        )
        .await
        .expect("failed to open the coordinator wallet"),
    );

    let db_path = coordinator_config.data_dir.join("zatboard.db");
    let store = Store::open(&db_path).expect("failed to open the coordinator store");
    let identity = Identity::new(store.clone());
    let now = now_seconds();

    let client_address = client.own_address().await.expect("client address");
    let coordinator_address = coordinator
        .own_address()
        .await
        .expect("coordinator address");

    let invite = identity
        .issue_invite(None, 1, now)
        .expect("failed to issue an invite");
    let name = format!("compress{}", now);
    let registration = identity
        .register(client_address.clone(), name, invite, now)
        .expect("failed to register the compression user");
    let session = identity
        .authenticate(registration.challenge, now)
        .expect("failed to authenticate the compression user");
    let user = identity
        .verify_token(session.token, now)
        .expect("failed to verify the compression user");

    let handler = Handler::new(
        identity,
        store.clone(),
        coordinator.clone(),
        HandlerConfig {
            daily_challenge_limit: 100,
            hourly_command_limit: 500,
            failed_attempt_limit: 3,
            lockout_seconds: 3600,
            balance_floor_zat: 5_000_000,
            max_monthly_fee_zat: 0,
            outbox_batch_size: 16,
            compression_enabled: true,
        },
    );

    let fs = Fs::new(store.clone());
    let directory = format!("/board/compress-{now}");
    fs.mkdir(&user, &directory, now)
        .expect("failed to create the compression directory");
    for index in 0..30 {
        fs.chat(
            &user,
            &directory,
            next_id(),
            &format!("line {index:02} {}", "z".repeat(50)),
            now + index,
        )
        .expect("failed to add a chat line");
    }

    let caps = Envelope {
        kind: Kind::Command,
        flags: Flags::new(0),
        id: next_id(),
        token: session.token,
        page: 1,
        pages: 1,
        body: Body::Command(Command::Caps { bits: 1 })
            .encode()
            .expect("failed to encode Caps"),
    }
    .encode()
    .expect("failed to encode the Caps envelope");
    let send_deadline = std::time::Instant::now() + Duration::from_secs(600);
    loop {
        match client.send(&coordinator_address, caps.as_bytes()).await {
            Ok(_) => break,
            Err(error) => {
                assert!(
                    std::time::Instant::now() < send_deadline,
                    "failed to send Caps: {error}"
                );
                eprintln!("Caps send failed, retrying: {error}");
                tokio::time::sleep(Duration::from_secs(15)).await;
            }
        }
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(300);
    while store.session_caps(token_hash(session.token)).unwrap() == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "the Caps command did not store the capability"
        );
        if let Err(error) = drive(coordinator.as_ref(), &handler, &store).await {
            eprintln!("drive failed, retrying: {error}");
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }

    let board = BoardConfig {
        name: "live".to_string(),
        address: coordinator_address.clone(),
        reply: Some(client_address.clone()),
        token: Some(session.token),
        protocol: client::PROTOCOL_VERSION,
    };

    let Response::Ok {
        data: compressed_text,
    } = history(
        client.as_ref(),
        coordinator.as_ref(),
        &handler,
        &store,
        &board,
        &directory,
    )
    .await
    else {
        panic!("expected a compressed history response");
    };
    assert!(compressed_text.contains("line 00"), "{compressed_text}");
    let compressed_stat = latest_stat(&db_path, user.id);
    assert_eq!(
        compressed_stat.codec, "deflate",
        "stat: {:?}",
        compressed_stat.codec
    );
    assert!(
        compressed_stat.raw_pages > compressed_stat.sent_pages,
        "raw {} pages, sent {} pages",
        compressed_stat.raw_pages,
        compressed_stat.sent_pages
    );

    store
        .set_session_caps(token_hash(session.token), 0)
        .unwrap();
    let Response::Ok { data: raw_text } = history(
        client.as_ref(),
        coordinator.as_ref(),
        &handler,
        &store,
        &board,
        &directory,
    )
    .await
    else {
        panic!("expected a raw history response");
    };
    assert!(raw_text.contains("line 00"), "{raw_text}");
    let raw_stat = latest_stat(&db_path, user.id);
    assert_eq!(raw_stat.codec, "raw");
    assert_eq!(raw_stat.raw_pages, raw_stat.sent_pages);
    assert_eq!(compressed_text, raw_text);
}
