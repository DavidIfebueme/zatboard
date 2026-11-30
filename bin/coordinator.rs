use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use zatboard::config::CoordinatorConfig;
use zatboard::handler::{Handler, HandlerConfig};
use zatboard::identity::{hash_invite, normalize_invite, Identity, INVITE_TTL_DAYS};
use zatboard::ingest::{Ingest, IngestConfig};
use zatboard::store::Store;
use zatboard::transport::MemoTransport;
use zatboard::wallet::Wallet;
use zatboard::zingolib_transport::ZingolibTransport;
use zcash_address::ZcashAddress;
use zingolib::config::{ChainType, DEFAULT_WALLET_NAME};

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), String> {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str).unwrap_or("help") {
        "init" => init(&args[1..]).await,
        "address" => address(&args[1..]).await,
        "balance" => balance(&args[1..]).await,
        "sync" => sync(&args[1..]).await,
        "seed" => seed(&args[1..]).await,
        "transfer" => transfer(&args[1..]).await,
        "poll" => poll(&args[1..]).await,
        "invite" => invite(&args[1..]),
        "admin" => admin(&args[1..]),
        "help" | "--help" | "-h" => {
            usage();
            Ok(())
        }
        other => Err(format!("unknown command: {other}")),
    }
}

async fn init(args: &[String]) -> Result<(), String> {
    let flags = flags(args, &["--data-dir", "--indexer", "--chain", "--config"])?;
    let data_dir = flags
        .get("--data-dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("./coordinator_data"));
    let data_dir = std::path::absolute(&data_dir)
        .map_err(|error| format!("failed to resolve data directory: {error}"))?;
    let indexer = flags
        .get("--indexer")
        .cloned()
        .unwrap_or_else(|| "https://testnet.zec.rocks:443".to_string());
    let chain_name = flags
        .get("--chain")
        .cloned()
        .unwrap_or_else(|| "testnet".to_string());
    let chain = ChainType::try_from(chain_name.as_str())
        .map_err(|_| format!("invalid chain: {chain_name}"))?;
    let config_path = config_path(&flags);
    if config_path.exists() {
        return Err(format!("config already exists: {}", config_path.display()));
    }
    fs::create_dir_all(&data_dir)
        .map_err(|error| format!("failed to create data directory: {error}"))?;
    let wallet = if data_dir.join(DEFAULT_WALLET_NAME).exists() {
        Wallet::open_offline(&data_dir, chain)
            .await
            .map_err(|error| error.to_string())?
    } else {
        Wallet::create(&data_dir, &indexer, chain)
            .await
            .map_err(|error| error.to_string())?
    };
    let address = wallet.address().await.map_err(|error| error.to_string())?;
    let seed = wallet
        .seed_phrase()
        .await
        .map_err(|error| error.to_string())?;
    write_private(&data_dir.join("wallet.seed"), &seed)?;
    CoordinatorConfig {
        data_dir: data_dir.clone(),
        indexer,
        chain,
        finality_depth: CoordinatorConfig::default_finality_depth(chain),
        rescan_depth: CoordinatorConfig::default_rescan_depth(chain),
        ..CoordinatorConfig::default()
    }
    .save(&config_path)
    .map_err(|error| error.to_string())?;
    println!("board_address={address}");
    println!("data_dir={}", data_dir.display());
    println!("config={}", config_path.display());
    Ok(())
}

async fn address(args: &[String]) -> Result<(), String> {
    let flags = flags(args, &["--config"])?;
    let config = load_config(&flags)?;
    let wallet = Wallet::open_offline(&config.data_dir, config.chain)
        .await
        .map_err(|error| error.to_string())?;
    println!(
        "{}",
        wallet.address().await.map_err(|error| error.to_string())?
    );
    Ok(())
}

async fn balance(args: &[String]) -> Result<(), String> {
    let flags = flags(args, &["--config"])?;
    let (_, mut wallet) = open_wallet(&flags).await?;
    wallet.sync().await.map_err(|error| error.to_string())?;
    let zats = wallet
        .shielded_balance_zat()
        .await
        .map_err(|error| error.to_string())?;
    println!("shielded_balance_zat={zats}");
    Ok(())
}

async fn sync(args: &[String]) -> Result<(), String> {
    let flags = flags(args, &["--config"])?;
    let (_, mut wallet) = open_wallet(&flags).await?;
    wallet.sync().await.map_err(|error| error.to_string())?;
    println!("synced=true");
    Ok(())
}

async fn seed(args: &[String]) -> Result<(), String> {
    let flags = flags(args, &["--config"])?;
    let config = load_config(&flags)?;
    let wallet = Wallet::open_offline(&config.data_dir, config.chain)
        .await
        .map_err(|error| error.to_string())?;
    println!(
        "{}",
        wallet
            .seed_phrase()
            .await
            .map_err(|error| error.to_string())?
    );
    Ok(())
}

async fn poll(args: &[String]) -> Result<(), String> {
    let flags = flags(args, &["--config"])?;
    let config = load_config(&flags)?;
    let transport: Arc<dyn MemoTransport> = Arc::new(
        ZingolibTransport::open(&config.data_dir, &config.indexer, config.chain)
            .await
            .map_err(|error| error.to_string())?,
    );
    let store =
        Store::open(&config.data_dir.join("zatboard.db")).map_err(|error| error.to_string())?;
    let mut ingest = Ingest::new(
        transport.clone(),
        store.clone(),
        IngestConfig {
            finality_depth: config.finality_depth,
            rescan_depth: config.rescan_depth,
        },
    );
    let handler = Handler::new(
        Identity::new(store.clone()),
        store,
        transport,
        HandlerConfig {
            daily_challenge_limit: config.daily_challenge_limit,
            hourly_command_limit: config.hourly_command_limit,
            failed_attempt_limit: config.failed_attempt_limit,
            lockout_seconds: config.lockout_seconds,
            balance_floor_zat: config.balance_floor_zat,
        },
    );
    let memos = ingest.poll().await.map_err(|error| error.to_string())?;
    for memo in memos {
        match handler.handle(&memo, now_seconds()).await {
            Ok(()) => {
                ingest
                    .mark_processed(&memo)
                    .map_err(|error| error.to_string())?;
                println!("txid={} height={}", memo.txid, memo.height);
            }
            Err(error) => eprintln!("txid={} handler error: {error}", memo.txid),
        }
    }
    let report = handler
        .flush_outbox()
        .await
        .map_err(|error| format!("outbox flush failed: {error}"))?;
    if report.blocked {
        let reason = report.last_error.unwrap_or_else(|| "unknown".to_string());
        eprintln!("outbox blocked: {reason}");
        return Err(format!(
            "outbox blocked with {} queued pages",
            report.pending
        ));
    }
    if report.pending > 0 {
        if let Some(reason) = report.last_error {
            eprintln!(
                "outbox retry pending: {} pages queued after: {reason}",
                report.pending
            );
            return Err(format!("outbox has {} queued pages", report.pending));
        }
        println!("outbox_waiting={}", report.pending);
    }
    println!("outbox_sent={}", report.sent);
    Ok(())
}

fn invite(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("create") => invite_create(&args[1..]),
        Some("revoke") => invite_revoke(&args[1..]),
        _ => Err("usage: zatboard-coordinator invite create|revoke".to_string()),
    }
}

fn invite_create(args: &[String]) -> Result<(), String> {
    let flags = flags(args, &["--ttl-days", "--config"])?;
    let ttl_days = match flags.get("--ttl-days") {
        Some(value) => value
            .parse::<u32>()
            .map_err(|_| "invalid --ttl-days".to_string())?,
        None => INVITE_TTL_DAYS,
    };
    if ttl_days == 0 {
        return Err("invalid --ttl-days".to_string());
    }
    let identity = Identity::new(open_store(&flags)?);
    let code = identity
        .issue_invite(None, ttl_days, now_seconds())
        .map_err(|error| error.to_string())?;
    println!("invite={code}");
    Ok(())
}

fn invite_revoke(args: &[String]) -> Result<(), String> {
    let (code, rest) = args
        .split_first()
        .ok_or_else(|| "missing invite code".to_string())?;
    if code.starts_with("--") {
        return Err("missing invite code".to_string());
    }
    let flags = flags(rest, &["--config"])?;
    let code = normalize_invite(code).map_err(|error| error.to_string())?;
    if !open_store(&flags)?
        .revoke_invite(hash_invite(&code), now_seconds())
        .map_err(|error| error.to_string())?
    {
        return Err("invite not found or already used".to_string());
    }
    println!("revoked={code}");
    Ok(())
}

fn admin(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("init") => admin_init_command(&args[1..]),
        _ => Err(
            "usage: zatboard-coordinator admin init --reply UA --name NAME [--config FILE]"
                .to_string(),
        ),
    }
}

fn admin_init_command(args: &[String]) -> Result<(), String> {
    let flags = flags(args, &["--reply", "--name", "--config"])?;
    let reply = flags
        .get("--reply")
        .ok_or_else(|| "missing --reply".to_string())?;
    let name = flags
        .get("--name")
        .ok_or_else(|| "missing --name".to_string())?;
    let store = open_store(&flags)?;
    let admin_id = zatboard::admin::init_admin(&store, reply, name, now_seconds())
        .map_err(|error| error.to_string())?;
    println!("admin_id={admin_id}");
    Ok(())
}

fn open_store(flags: &BTreeMap<String, String>) -> Result<Store, String> {
    let config = load_config(flags)?;
    Store::open(&config.data_dir.join("zatboard.db")).map_err(|error| error.to_string())
}

fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

async fn transfer(args: &[String]) -> Result<(), String> {
    let flags = flags(args, &["--to", "--zats", "--config"])?;
    let (to, zats) = transfer_args(&flags)?;
    let (_, mut wallet) = open_wallet(&flags).await?;
    wallet.sync().await.map_err(|error| error.to_string())?;
    let txid = wallet
        .send_shielded(&to, zats)
        .await
        .map_err(|error| error.to_string())?;
    println!("txid={txid}");
    Ok(())
}

fn transfer_args(flags: &BTreeMap<String, String>) -> Result<(ZcashAddress, u64), String> {
    let to = flags
        .get("--to")
        .ok_or_else(|| "missing --to".to_string())?;
    let zats = flags
        .get("--zats")
        .ok_or_else(|| "missing --zats".to_string())?
        .parse::<u64>()
        .map_err(|_| "invalid --zats".to_string())?;
    if zats == 0 {
        return Err("invalid --zats".to_string());
    }
    let to = zatboard::wallet::parse_shielded_recipient(to).map_err(|error| error.to_string())?;
    Ok((to, zats))
}

async fn open_wallet(
    flags: &BTreeMap<String, String>,
) -> Result<(CoordinatorConfig, Wallet), String> {
    let config = load_config(flags)?;
    let wallet = Wallet::open(&config.data_dir, &config.indexer, config.chain)
        .await
        .map_err(|error| error.to_string())?;
    Ok((config, wallet))
}

fn load_config(flags: &BTreeMap<String, String>) -> Result<CoordinatorConfig, String> {
    CoordinatorConfig::load(&config_path(flags)).map_err(|error| error.to_string())
}

fn config_path(flags: &BTreeMap<String, String>) -> PathBuf {
    flags
        .get("--config")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("coordinator.conf"))
}

fn flags(args: &[String], allowed: &[&str]) -> Result<BTreeMap<String, String>, String> {
    let mut parsed = BTreeMap::new();
    let mut index = 0;
    while index < args.len() {
        let flag = &args[index];
        if !allowed.contains(&flag.as_str()) {
            return Err(format!("unknown flag: {flag}"));
        }
        if parsed.contains_key(flag) {
            return Err(format!("duplicate flag: {flag}"));
        }
        let value = args
            .get(index + 1)
            .ok_or_else(|| format!("missing value for {flag}"))?;
        if value.starts_with("--") {
            return Err(format!("missing value for {flag}"));
        }
        parsed.insert(flag.clone(), value.clone());
        index += 2;
    }
    Ok(parsed)
}

fn write_private(path: &Path, contents: &str) -> Result<(), String> {
    fs::write(path, contents)
        .map_err(|error| format!("failed to write {}: {error}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|error| format!("failed to set permissions: {error}"))?;
    }
    Ok(())
}

fn usage() {
    println!("ZatBoard coordinator");
    println!();
    println!("Usage:");
    println!("  zatboard-coordinator init [--data-dir DIR] [--indexer URL] [--chain testnet] [--config FILE]");
    println!("  zatboard-coordinator address [--config FILE]");
    println!("  zatboard-coordinator balance [--config FILE]");
    println!("  zatboard-coordinator sync [--config FILE]");
    println!("  zatboard-coordinator seed [--config FILE]");
    println!("  zatboard-coordinator transfer --to ADDRESS --zats N [--config FILE]");
    println!("  zatboard-coordinator poll [--config FILE]");
    println!("  zatboard-coordinator invite create [--ttl-days N] [--config FILE]");
    println!("  zatboard-coordinator invite revoke CODE [--config FILE]");
    println!("  zatboard-coordinator admin init --reply UA --name NAME [--config FILE]");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unknown_duplicate_and_missing_flag_values() {
        assert!(flags(&["--indexr".to_string(), "x".to_string()], &["--indexer"]).is_err());
        assert!(flags(&["--indexer".to_string()], &["--indexer"]).is_err());
        assert!(flags(
            &["--indexer".to_string(), "--chain".to_string()],
            &["--indexer", "--chain"]
        )
        .is_err());
        assert!(flags(
            &[
                "--indexer".to_string(),
                "a".to_string(),
                "--indexer".to_string(),
                "b".to_string(),
            ],
            &["--indexer"]
        )
        .is_err());
        assert!(flags(
            &["--indexer".to_string(), "https://example.test".to_string()],
            &["--indexer"]
        )
        .is_ok());
    }

    #[test]
    fn transfer_requires_shielded_address_and_positive_amount() {
        let mut flags = BTreeMap::new();
        assert!(transfer_args(&flags).is_err());
        flags.insert(
            "--to".to_string(),
            "utest10c5kutapazdnf8ztl3pu43nkfsjx89fy3uuff8tsmxm6s86j37pe7uz94z5jhkl49pqe8yz75rlsaygexk6jpaxwx0esjr8wm5ut7d5s".to_string(),
        );
        assert!(transfer_args(&flags).is_err());
        flags.insert("--zats".to_string(), "0".to_string());
        assert!(transfer_args(&flags).is_err());
        flags.insert("--zats".to_string(), "nope".to_string());
        assert!(transfer_args(&flags).is_err());
        flags.insert("--zats".to_string(), "1000".to_string());
        assert_eq!(transfer_args(&flags).unwrap().1, 1000);
        flags.insert(
            "--to".to_string(),
            "t1Hsc1LR8yKnbbe3twRp88p6vFfC5t7DLbs".to_string(),
        );
        assert!(transfer_args(&flags).is_err());
    }

    const ADMIN_REPLY: &str =
        "ztestsapling1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfhgwqu";

    #[test]
    fn admin_init_creates_the_admin_root_and_board_idempotently() {
        use zatboard::store::{NodeKind, Visibility, BOARD_NAME, ROOT_ID};
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("zatboard.db")).unwrap();
        let first = zatboard::admin::init_admin(&store, ADMIN_REPLY, "admin", 100).unwrap();
        let second = zatboard::admin::init_admin(&store, ADMIN_REPLY, "admin", 200).unwrap();
        assert_eq!(first, second);

        let admin = store.user_by_id(first).unwrap().unwrap();
        assert!(admin.is_admin);
        assert_eq!(admin.status, "active");

        let root = store.node(ROOT_ID).unwrap().unwrap();
        assert_eq!(root.kind, NodeKind::Directory);
        assert_eq!(root.visibility, Visibility::MembersRead);
        assert_eq!(root.owner_id, first);

        let board = store.child(ROOT_ID, BOARD_NAME).unwrap().unwrap();
        assert_eq!(board.kind, NodeKind::Directory);
        assert_eq!(board.visibility, Visibility::MembersWrite);
        assert_eq!(store.children(ROOT_ID).unwrap().len(), 1);
    }

    #[test]
    fn admin_init_promotes_an_existing_user() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("zatboard.db")).unwrap();
        let user = store.create_user(ADMIN_REPLY, "admin", false, 100).unwrap();
        let admin_id = zatboard::admin::init_admin(&store, ADMIN_REPLY, "admin", 200).unwrap();
        assert_eq!(admin_id, user);
        assert!(store.user_by_id(user).unwrap().unwrap().is_admin);
    }
}
