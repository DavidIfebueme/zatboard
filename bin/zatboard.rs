use std::env;
use std::path::PathBuf;

use zatboard::body::{Body, Command, ErrorCode, Response};
use zatboard::client::{self, BoardConfig, CliCommand, ClientConfig, ClientError, ClientPaths};
use zatboard::envelope::Kind;
use zatboard::identity::validate_display_name;
use zatboard::wallet::{parse_shielded_recipient, Wallet};
use zatboard::zingolib_transport::ZingolibTransport;
use zingolib::config::{ChainType, DEFAULT_WALLET_NAME};

const ZERO_TOKEN: [u8; 16] = [0u8; 16];

#[tokio::main]
async fn main() {
    let argv: Vec<String> = env::args().skip(1).collect();
    if argv.is_empty() {
        eprintln!("Usage: zatboard <command>");
        eprintln!("Run zatboard --help for the command list.");
        std::process::exit(2);
    }
    if let Err(error) = run(argv).await {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

async fn run(argv: Vec<String>) -> Result<(), ClientError> {
    match client::parse_command(&argv)? {
        CliCommand::Help => {
            usage();
            Ok(())
        }
        CliCommand::Init {
            data_dir,
            indexer,
            chain,
        } => init(data_dir, indexer, chain).await,
        CliCommand::Status { board } => status(board).await,
        CliCommand::BoardsList => boards_list(),
        CliCommand::BoardsUse { name } => boards_use(name),
        CliCommand::Join {
            board,
            address,
            invite,
            name,
        } => join(board, address, invite, name).await,
        CliCommand::Login { board } => login(board).await,
        CliCommand::Logout { board } => logout(board).await,
        CliCommand::Ls { board, path } => run_command(board, Command::Ls { path }).await,
        CliCommand::Cat { board, path } => run_command(board, Command::Cat { path }).await,
        CliCommand::Mkdir { board, path } => run_command(board, Command::Mkdir { path }).await,
        CliCommand::Write {
            board,
            path,
            data,
            force,
        } => run_command(board, Command::Write { path, data, force }).await,
        CliCommand::Rm { board, path } => run_command(board, Command::Rm { path }).await,
        CliCommand::Chmod { board, path, mode } => {
            run_command(board, Command::Chmod { path, mode }).await
        }
        CliCommand::Grant {
            board,
            path,
            user,
            perm,
        } => {
            run_command(
                board,
                Command::Grant {
                    path,
                    user_id: user,
                    perm,
                },
            )
            .await
        }
        CliCommand::Revoke {
            board,
            path,
            user,
            perm,
        } => {
            run_command(
                board,
                Command::Revoke {
                    path,
                    user_id: user,
                    perm,
                },
            )
            .await
        }
        CliCommand::Chat { board, path, text } => {
            run_command(board, Command::Chat { path, text }).await
        }
        CliCommand::History {
            board,
            path,
            limit,
            before,
        } => {
            run_command(
                board,
                Command::History {
                    path,
                    limit,
                    before,
                },
            )
            .await
        }
        CliCommand::Whoami { board } => run_command(board, Command::Whoami).await,
    }
}

async fn init(
    data_dir: Option<PathBuf>,
    indexer: String,
    chain: ChainType,
) -> Result<(), ClientError> {
    let paths = ClientPaths::resolve()?;
    let config_path = paths.config_file();
    if config_path.exists() {
        return Err(ClientError::Message(format!(
            "client config already exists: {}",
            config_path.display()
        )));
    }
    client::ensure_private_dir(paths.home())?;
    let data_dir = match data_dir {
        Some(path) => std::path::absolute(&path).map_err(|error| {
            ClientError::Message(format!("failed to resolve {}: {error}", path.display()))
        })?,
        None => paths.home().join("data"),
    };
    let config = ClientConfig {
        data_dir: data_dir.clone(),
        indexer,
        chain,
        active_board: None,
    };
    client::ensure_private_dir(&config.data_dir)?;
    let wallet = if data_dir.join(DEFAULT_WALLET_NAME).exists() {
        Wallet::open_offline(&config.data_dir, config.chain).await
    } else {
        Wallet::create(&config.data_dir, &config.indexer, config.chain).await
    }
    .map_err(|error| ClientError::Wallet(error.to_string()))?;
    let address = wallet
        .address()
        .await
        .map_err(|error| ClientError::Wallet(error.to_string()))?;
    let seed = wallet
        .seed_phrase()
        .await
        .map_err(|error| ClientError::Wallet(error.to_string()))?;
    let seed_path = config.data_dir.join("wallet.seed");
    client::write_private(&seed_path, &seed)?;
    config.save(&config_path)?;
    println!("address={address}");
    println!("seed_file={}", seed_path.display());
    Ok(())
}

async fn status(board: Option<String>) -> Result<(), ClientError> {
    let (paths, config) = load_client()?;
    require_wallet(&config)?;
    let mut wallet = Wallet::open(&config.data_dir, &config.indexer, config.chain)
        .await
        .map_err(|error| ClientError::Wallet(error.to_string()))?;
    wallet
        .sync()
        .await
        .map_err(|error| ClientError::Wallet(error.to_string()))?;
    let reply = wallet
        .address()
        .await
        .map_err(|error| ClientError::Wallet(error.to_string()))?;
    let balance = wallet
        .shielded_balance_zat()
        .await
        .map_err(|error| ClientError::Wallet(error.to_string()))?;
    let selected = selected_board(&paths, &config, board.as_deref())?;
    println!("reply={reply}");
    println!("shielded_balance_zat={balance}");
    match selected {
        Some(board) => {
            println!("active_board={}", board.name);
            println!("board_address={}", board.address);
        }
        None => {
            println!("active_board=none");
            println!("board_address=none");
        }
    }
    Ok(())
}

fn boards_list() -> Result<(), ClientError> {
    let (paths, config) = load_client()?;
    println!(
        "active={}",
        config.active_board.as_deref().unwrap_or("none")
    );
    for board in paths.list_boards()? {
        let marker = if config.active_board.as_deref() == Some(board.name.as_str()) {
            "*"
        } else {
            " "
        };
        println!("{marker} {} {}", board.name, board.address);
    }
    Ok(())
}

fn boards_use(name: String) -> Result<(), ClientError> {
    let (paths, mut config) = load_client()?;
    let board = paths.load_board(&name)?;
    config.active_board = Some(board.name.clone());
    config.save(&paths.config_file())?;
    println!("active_board={}", board.name);
    Ok(())
}

async fn join(
    board: String,
    address: String,
    invite: String,
    name: String,
) -> Result<(), ClientError> {
    let (paths, mut config) = load_client()?;
    require_wallet(&config)?;
    validate_display_name(&name).map_err(|error| ClientError::Message(error.to_string()))?;
    parse_shielded_recipient(&address).map_err(|error| ClientError::Message(error.to_string()))?;
    if paths.board_file(&board).exists() {
        return Err(ClientError::BoardExists(board));
    }
    let reply = wallet_reply(&config).await?;
    let transport = open_transport(&config).await?;
    eprintln!("waiting for response (block time 25s, up to 5m)");
    let response = client::exchange(
        &transport,
        &address,
        Kind::Register,
        ZERO_TOKEN,
        Body::Register {
            reply: reply.clone(),
            name,
            invite,
        },
    )
    .await?;
    let challenge = match response {
        Response::Challenge { value } => value,
        Response::Err {
            code: ErrorCode::Auth,
            ..
        } => {
            eprintln!("already registered on this board; requesting a new challenge");
            request_challenge(&transport, &address, &reply).await?
        }
        other => return Err(unexpected(other)),
    };
    let token = authenticate(&transport, &address, challenge).await?;
    let board_config = BoardConfig {
        name: board.clone(),
        address,
        reply,
        token: Some(token),
        protocol: client::PROTOCOL_VERSION,
    };
    board_config.save(&paths.board_file(&board))?;
    config.active_board = Some(board.clone());
    config.save(&paths.config_file())?;
    println!("joined={board}");
    println!("address={}", board_config.address);
    println!("reply={}", board_config.reply);
    Ok(())
}

async fn login(board: String) -> Result<(), ClientError> {
    let (paths, config) = load_client()?;
    require_wallet(&config)?;
    let board_config = paths.load_board(&board)?;
    let reply = wallet_reply(&config).await?;
    if reply != board_config.reply {
        return Err(ClientError::Message(
            "the board reply address does not match this wallet".to_string(),
        ));
    }
    let transport = open_transport(&config).await?;
    eprintln!("waiting for response (block time 25s, up to 5m)");
    let challenge = request_challenge(&transport, &board_config.address, &reply).await?;
    let token = authenticate(&transport, &board_config.address, challenge).await?;
    let mut updated = board_config;
    updated.token = Some(token);
    updated.save(&paths.board_file(&board))?;
    println!("logged_in={board}");
    Ok(())
}

async fn request_challenge(
    transport: &ZingolibTransport,
    address: &str,
    reply: &str,
) -> Result<[u8; 16], ClientError> {
    let response = client::exchange(
        transport,
        address,
        Kind::AuthRequest,
        ZERO_TOKEN,
        Body::AuthRequest {
            reply: reply.to_string(),
        },
    )
    .await?;
    match response {
        Response::Challenge { value } => Ok(value),
        other => Err(unexpected(other)),
    }
}

async fn authenticate(
    transport: &ZingolibTransport,
    address: &str,
    challenge: [u8; 16],
) -> Result<[u8; 16], ClientError> {
    let response = client::exchange(
        transport,
        address,
        Kind::Auth,
        ZERO_TOKEN,
        Body::Auth { challenge },
    )
    .await?;
    match response {
        Response::Token { value } => Ok(value),
        other => Err(unexpected(other)),
    }
}

async fn logout(board: Option<String>) -> Result<(), ClientError> {
    let (paths, config) = load_client()?;
    require_wallet(&config)?;
    let mut board = require_board(&paths, &config, board.as_deref())?;
    if board.token.is_none() {
        return Err(ClientError::NotLoggedIn(board.name.clone()));
    }
    let transport = open_transport(&config).await?;
    eprintln!("waiting for response (block time 25s, up to 5m)");
    let response = client::execute_command(&transport, &board, Command::Logout).await?;
    board.token = None;
    board.save(&paths.board_file(&board.name))?;
    print_response(response)
}

async fn run_command(board: Option<String>, command: Command) -> Result<(), ClientError> {
    let (paths, config) = load_client()?;
    require_wallet(&config)?;
    let board = require_board(&paths, &config, board.as_deref())?;
    let transport = open_transport(&config).await?;
    eprintln!("waiting for response (block time 25s, up to 5m)");
    let response = client::execute_command(&transport, &board, command).await?;
    print_response(response)
}

fn load_client() -> Result<(ClientPaths, ClientConfig), ClientError> {
    let paths = ClientPaths::resolve()?;
    let config_path = paths.config_file();
    if !config_path.exists() {
        return Err(ClientError::NotInitialized(
            config_path.display().to_string(),
        ));
    }
    let config = ClientConfig::load(&config_path)?;
    Ok((paths, config))
}

fn require_wallet(config: &ClientConfig) -> Result<(), ClientError> {
    let wallet = config.data_dir.join(DEFAULT_WALLET_NAME);
    if !wallet.exists() {
        return Err(ClientError::NoWallet(config.data_dir.display().to_string()));
    }
    Ok(())
}

async fn wallet_reply(config: &ClientConfig) -> Result<String, ClientError> {
    let wallet = Wallet::open_offline(&config.data_dir, config.chain)
        .await
        .map_err(|error| ClientError::Wallet(error.to_string()))?;
    wallet
        .address()
        .await
        .map_err(|error| ClientError::Wallet(error.to_string()))
}

async fn open_transport(config: &ClientConfig) -> Result<ZingolibTransport, ClientError> {
    Ok(ZingolibTransport::open(&config.data_dir, &config.indexer, config.chain).await?)
}

fn selected_board(
    paths: &ClientPaths,
    config: &ClientConfig,
    explicit: Option<&str>,
) -> Result<Option<BoardConfig>, ClientError> {
    let name = match explicit {
        Some(name) => Some(name.to_string()),
        None => config.active_board.clone(),
    };
    match name {
        Some(name) => Ok(Some(paths.load_board(&name)?)),
        None => Ok(None),
    }
}

fn require_board(
    paths: &ClientPaths,
    config: &ClientConfig,
    explicit: Option<&str>,
) -> Result<BoardConfig, ClientError> {
    selected_board(paths, config, explicit)?.ok_or(ClientError::NoActiveBoard)
}

fn print_response(response: Response) -> Result<(), ClientError> {
    match response {
        Response::Ok { data } => {
            println!("{data}");
            Ok(())
        }
        Response::Err { code, message } => Err(ClientError::Remote {
            code: client::error_code_name(code).to_string(),
            message,
        }),
        Response::Challenge { .. } | Response::Token { .. } => Err(ClientError::Unexpected(
            "received an authentication response to a command".to_string(),
        )),
    }
}

fn unexpected(response: Response) -> ClientError {
    match response {
        Response::Ok { data } => ClientError::Unexpected(format!("ok response: {data}")),
        Response::Err { code, message } => ClientError::Remote {
            code: client::error_code_name(code).to_string(),
            message,
        },
        Response::Challenge { .. } => ClientError::Unexpected("challenge response".to_string()),
        Response::Token { .. } => ClientError::Unexpected("token response".to_string()),
    }
}

fn usage() {
    println!("ZatBoard client");
    println!();
    println!("Usage:");
    println!("  zatboard init [--data-dir DIR] [--indexer URL] [--chain testnet]");
    println!("  zatboard status [--board NAME]");
    println!("  zatboard boards list");
    println!("  zatboard boards use NAME");
    println!("  zatboard join --board NAME --address BOARD_UA --invite CODE --name NAME");
    println!("  zatboard login --board NAME");
    println!("  zatboard logout [--board NAME]");
    println!("  zatboard ls [--path PATH] [--board NAME]");
    println!("  zatboard cat --path PATH [--board NAME]");
    println!("  zatboard mkdir --path PATH [--board NAME]");
    println!("  zatboard write --path PATH --data DATA [--force] [--board NAME]");
    println!("  zatboard rm --path PATH [--board NAME]");
    println!(
        "  zatboard chmod --path PATH --mode private|members-read|members-write [--board NAME]"
    );
    println!("  zatboard grant --path PATH --user ID --perm read|write [--board NAME]");
    println!("  zatboard revoke --path PATH --user ID --perm read|write [--board NAME]");
    println!("  zatboard chat --path PATH --text TEXT [--board NAME]");
    println!("  zatboard history --path PATH [--limit N] [--before TIMESTAMP] [--board NAME]");
    println!("  zatboard whoami [--board NAME]");
    println!("  zatboard help");
}
