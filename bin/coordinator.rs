use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use zatboard::config::CoordinatorConfig;
use zatboard::wallet::Wallet;
use zingolib::config::ChainType;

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
        "help" | "--help" | "-h" => {
            usage();
            Ok(())
        }
        other => Err(format!("unknown command: {other}")),
    }
}

async fn init(args: &[String]) -> Result<(), String> {
    let data_dir = flag(args, "--data-dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("./coordinator_data"));
    let indexer =
        flag(args, "--indexer").unwrap_or_else(|| "https://testnet.zec.rocks:443".to_string());
    let chain_name = flag(args, "--chain").unwrap_or_else(|| "testnet".to_string());
    let chain = ChainType::try_from(chain_name.as_str())
        .map_err(|_| format!("invalid chain: {chain_name}"))?;
    let config_path = config_path(args);
    if config_path.exists() {
        return Err(format!("config already exists: {}", config_path.display()));
    }
    fs::create_dir_all(&data_dir)
        .map_err(|error| format!("failed to create data directory: {error}"))?;
    let wallet = Wallet::create(&data_dir, &indexer, chain)
        .await
        .map_err(|error| error.to_string())?;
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
    }
    .save(&config_path)
    .map_err(|error| error.to_string())?;
    println!("board_address={address}");
    println!("data_dir={}", data_dir.display());
    println!("config={}", config_path.display());
    Ok(())
}

async fn address(args: &[String]) -> Result<(), String> {
    let (_, wallet) = open_wallet(args).await?;
    println!(
        "{}",
        wallet.address().await.map_err(|error| error.to_string())?
    );
    Ok(())
}

async fn balance(args: &[String]) -> Result<(), String> {
    let (_, mut wallet) = open_wallet(args).await?;
    wallet.sync().await.map_err(|error| error.to_string())?;
    let zats = wallet
        .shielded_balance_zat()
        .await
        .map_err(|error| error.to_string())?;
    println!("shielded_balance_zat={zats}");
    Ok(())
}

async fn sync(args: &[String]) -> Result<(), String> {
    let (_, mut wallet) = open_wallet(args).await?;
    wallet.sync().await.map_err(|error| error.to_string())?;
    println!("synced=true");
    Ok(())
}

async fn seed(args: &[String]) -> Result<(), String> {
    let (_, wallet) = open_wallet(args).await?;
    println!(
        "{}",
        wallet
            .seed_phrase()
            .await
            .map_err(|error| error.to_string())?
    );
    Ok(())
}

async fn open_wallet(args: &[String]) -> Result<(CoordinatorConfig, Wallet), String> {
    let config = CoordinatorConfig::load(&config_path(args)).map_err(|error| error.to_string())?;
    let wallet = Wallet::open(&config.data_dir, &config.indexer, config.chain)
        .await
        .map_err(|error| error.to_string())?;
    Ok((config, wallet))
}

fn config_path(args: &[String]) -> PathBuf {
    flag(args, "--config")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("coordinator.conf"))
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|arg| arg == name)
        .and_then(|index| args.get(index + 1))
        .cloned()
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
}
