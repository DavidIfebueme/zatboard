use std::env;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rand::rngs::OsRng;
use rand::RngCore;
use zatboard::body::{Body, Command, Response};
use zatboard::config::CoordinatorConfig;
use zatboard::envelope::{Envelope, Flags, Kind};
use zatboard::handler::{Handler, HandlerConfig};
use zatboard::identity::Identity;
use zatboard::store::Store;
use zatboard::transport::MemoTransport;
use zatboard::zingolib_transport::ZingolibTransport;

const POLL_INTERVAL: Duration = Duration::from_secs(5);
const RECEIVE_TIMEOUT: Duration = Duration::from_secs(600);
const ZERO_TOKEN: [u8; 16] = [0u8; 16];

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

fn request(kind: Kind, id: [u8; 16], token: [u8; 16], body: Body) -> String {
    Envelope {
        kind,
        flags: Flags::new(0),
        id,
        token,
        page: 1,
        pages: 1,
        body: body.encode().expect("failed to encode the request body"),
    }
    .encode()
    .expect("failed to encode the request envelope")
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

async fn wait_for_response(
    client: &dyn MemoTransport,
    coordinator: &dyn MemoTransport,
    handler: &Handler,
    store: &Store,
    request_id: [u8; 16],
    label: &str,
) -> Response {
    let deadline = Instant::now() + RECEIVE_TIMEOUT;
    loop {
        drive(coordinator, handler, store)
            .await
            .expect("failed to drive the coordinator");
        client.sync().await.expect("client sync failed");
        for memo in client
            .received_since(0)
            .await
            .expect("failed to read client memos")
        {
            let Ok(envelope) = Envelope::decode(&memo.text) else {
                continue;
            };
            if envelope.kind != Kind::Response || envelope.id != request_id {
                continue;
            }
            if let Ok(Body::Response(response)) = Body::decode(&envelope.body) {
                return response;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out after {RECEIVE_TIMEOUT:?} waiting for {label}"
        );
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

struct Board<'a> {
    coordinator: &'a dyn MemoTransport,
    handler: &'a Handler,
    store: &'a Store,
    address: &'a str,
}

async fn send_command(
    client: &dyn MemoTransport,
    board: &Board<'_>,
    token: [u8; 16],
    command: Command,
    label: &str,
) -> Response {
    let id = next_id();
    let envelope = request(Kind::Command, id, token, Body::Command(command));
    client
        .send(board.address, envelope.as_bytes())
        .await
        .expect("client failed to send the command envelope");
    wait_for_response(
        client,
        board.coordinator,
        board.handler,
        board.store,
        id,
        label,
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn registers_authenticates_and_reports_whoami() {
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
    let store = Store::open(&coordinator_config.data_dir.join("zatboard.db"))
        .expect("failed to open the coordinator store");
    let identity = Identity::new(store.clone());
    let invite = identity
        .issue_invite(None, 1, now_seconds())
        .expect("failed to issue an invite");
    let handler = Handler::new(
        identity,
        store.clone(),
        coordinator.clone(),
        HandlerConfig {
            daily_challenge_limit: 100,
            hourly_command_limit: 60,
            failed_attempt_limit: 3,
            lockout_seconds: 3600,
            balance_floor_zat: 5_000_000,
            max_monthly_fee_zat: 0,
            outbox_batch_size: 16,
            compression_enabled: false,
        },
    );

    let client_address = client.own_address().await.expect("client address");
    let coordinator_address = coordinator
        .own_address()
        .await
        .expect("coordinator address");

    let display_name = format!("live{}", now_seconds());
    let register_id = next_id();
    let register = request(
        Kind::Register,
        register_id,
        ZERO_TOKEN,
        Body::Register {
            reply: client_address.clone(),
            name: display_name.clone(),
            invite,
        },
    );
    client
        .send(&coordinator_address, register.as_bytes())
        .await
        .expect("client failed to send the register envelope");
    let first = wait_for_response(
        client.as_ref(),
        coordinator.as_ref(),
        &handler,
        &store,
        register_id,
        "the registration challenge",
    )
    .await;
    let challenge = match first {
        Response::Challenge { value } => value,
        Response::Err { .. } => {
            let relogin_id = next_id();
            let relogin = request(
                Kind::AuthRequest,
                relogin_id,
                ZERO_TOKEN,
                Body::AuthRequest {
                    reply: client_address.clone(),
                },
            );
            client
                .send(&coordinator_address, relogin.as_bytes())
                .await
                .expect("client failed to send the auth request envelope");
            match wait_for_response(
                client.as_ref(),
                coordinator.as_ref(),
                &handler,
                &store,
                relogin_id,
                "the re-login challenge",
            )
            .await
            {
                Response::Challenge { value } => value,
                other => panic!("expected a challenge response, got {other:?}"),
            }
        }
        other => panic!("expected a challenge response, got {other:?}"),
    };

    let auth_id = next_id();
    let auth = request(Kind::Auth, auth_id, ZERO_TOKEN, Body::Auth { challenge });
    client
        .send(&coordinator_address, auth.as_bytes())
        .await
        .expect("client failed to send the auth envelope");
    let token = match wait_for_response(
        client.as_ref(),
        coordinator.as_ref(),
        &handler,
        &store,
        auth_id,
        "the session token",
    )
    .await
    {
        Response::Token { value } => value,
        other => panic!("expected a token response, got {other:?}"),
    };

    let whoami_id = next_id();
    let whoami = request(
        Kind::Command,
        whoami_id,
        token,
        Body::Command(Command::Whoami),
    );
    client
        .send(&coordinator_address, whoami.as_bytes())
        .await
        .expect("client failed to send the whoami envelope");
    let data = match wait_for_response(
        client.as_ref(),
        coordinator.as_ref(),
        &handler,
        &store,
        whoami_id,
        "the whoami response",
    )
    .await
    {
        Response::Ok { data } => data,
        other => panic!("expected an ok response, got {other:?}"),
    };
    let user = store
        .user_by_reply(&client_address)
        .expect("failed to look up the live user")
        .expect("the live user was not stored");
    assert_eq!(data, format!("id={} name={}", user.id, user.display_name));

    let admin_name = format!("admin{}", now_seconds());
    zatboard::admin::init_admin(
        &store,
        "ztestsapling1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfhgwqu",
        &admin_name,
        now_seconds(),
    )
    .expect("failed to initialize the admin");

    let board = Board {
        coordinator: coordinator.as_ref(),
        handler: &handler,
        store: &store,
        address: &coordinator_address,
    };

    let nonce = format!("{:02x}{:02x}", whoami_id[0], whoami_id[1]);
    let directory = format!("/board/live-{nonce}");
    let note = format!("{directory}/note");

    match send_command(
        client.as_ref(),
        &board,
        token,
        Command::Mkdir {
            path: directory.clone(),
        },
        "the mkdir response",
    )
    .await
    {
        Response::Ok { .. } => {}
        other => panic!("expected the mkdir to succeed, got {other:?}"),
    }

    match send_command(
        client.as_ref(),
        &board,
        token,
        Command::Write {
            path: note.clone(),
            data: "hello".to_string(),
            force: false,
        },
        "the write response",
    )
    .await
    {
        Response::Ok { .. } => {}
        other => panic!("expected the write to succeed, got {other:?}"),
    }

    let listing = match send_command(
        client.as_ref(),
        &board,
        token,
        Command::Ls {
            path: directory.clone(),
        },
        "the ls response",
    )
    .await
    {
        Response::Ok { data } => data,
        other => panic!("expected the ls to succeed, got {other:?}"),
    };
    assert!(listing.contains("note"), "{listing}");

    let content = match send_command(
        client.as_ref(),
        &board,
        token,
        Command::Cat { path: note.clone() },
        "the cat response",
    )
    .await
    {
        Response::Ok { data } => data,
        other => panic!("expected the cat to succeed, got {other:?}"),
    };
    assert_eq!(content, "hello");
}
