use std::env;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use zatboard::config::CoordinatorConfig;
use zatboard::transport::{InboundMemo, MemoTransport};
use zatboard::zingolib_transport::ZingolibTransport;

const POLL_INTERVAL: Duration = Duration::from_secs(5);
const RECEIVE_TIMEOUT: Duration = Duration::from_secs(600);

fn load(var: &str) -> CoordinatorConfig {
    let path = env::var(var)
        .unwrap_or_else(|_| panic!("{var} must name a wallet config file for the live test"));
    CoordinatorConfig::load(Path::new(&path))
        .unwrap_or_else(|error| panic!("failed to load {path}: {error}"))
}

async fn wait_for_memo(transport: &ZingolibTransport, text: &str) -> InboundMemo {
    let deadline = Instant::now() + RECEIVE_TIMEOUT;
    loop {
        transport.sync().await.expect("sync failed");
        let memos = transport
            .received_since(0)
            .await
            .expect("failed to read received memos");
        if let Some(memo) = memos.into_iter().find(|memo| memo.text == text) {
            return memo;
        }
        assert!(
            Instant::now() < deadline,
            "timed out after {RECEIVE_TIMEOUT:?} waiting for memo {text}"
        );
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn exchanges_a_ping_and_a_pong_between_two_wallets() {
    let client_config = load("ZATBOARD_CLIENT_CONFIG");
    let coordinator_config = load("ZATBOARD_COORDINATOR_CONFIG");

    let client = ZingolibTransport::open(
        &client_config.data_dir,
        &client_config.indexer,
        client_config.chain,
    )
    .await
    .expect("failed to open the client wallet");
    let coordinator = ZingolibTransport::open(
        &coordinator_config.data_dir,
        &coordinator_config.indexer,
        coordinator_config.chain,
    )
    .await
    .expect("failed to open the coordinator wallet");

    let client_address = client.own_address().await.expect("client address");
    let coordinator_address = coordinator
        .own_address()
        .await
        .expect("coordinator address");

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before the epoch")
        .as_nanos();
    let ping = format!("zatboard-live-ping-{nonce}");
    let pong = format!("zatboard-live-pong-{nonce}");

    client
        .send(&coordinator_address, ping.as_bytes())
        .await
        .expect("client failed to send the ping");
    let ping_memo = wait_for_memo(&coordinator, &ping).await;
    assert!(ping_memo.height > 0, "ping arrived without a block height");

    coordinator
        .send(&client_address, pong.as_bytes())
        .await
        .expect("coordinator failed to send the pong");
    let pong_memo = wait_for_memo(&client, &pong).await;
    assert!(pong_memo.height > 0, "pong arrived without a block height");
}
