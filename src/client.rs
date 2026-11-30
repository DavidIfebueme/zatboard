use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rand::rngs::OsRng;
use rand::RngCore;
use zingolib::config::ChainType;

use crate::body::{Body, Command, ErrorCode, Mode, Perm, Response};
use crate::envelope::{Envelope, Flags, Kind};
use crate::transport::{MemoTransport, TransportError};

pub const DEFAULT_INDEXER: &str = "https://testnet.zec.rocks:443";
pub const PROTOCOL_VERSION: u8 = 1;
pub const RESPONSE_TIMEOUT: Duration = Duration::from_secs(300);
pub const POLL_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientConfig {
    pub data_dir: PathBuf,
    pub indexer: String,
    pub chain: ChainType,
    pub active_board: Option<String>,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            data_dir: PathBuf::from("./data"),
            indexer: DEFAULT_INDEXER.to_string(),
            chain: ChainType::Testnet,
            active_board: None,
        }
    }
}

impl ClientConfig {
    pub fn load(path: &Path) -> Result<Self, ClientError> {
        let mut config = Self::parse(&read_text(path)?)?;
        if config.data_dir.is_relative() {
            if let Some(parent) = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                config.data_dir = parent.join(&config.data_dir).components().collect();
            }
        }
        Ok(config)
    }

    pub fn parse(text: &str) -> Result<Self, ClientError> {
        let mut config = Self::default();
        for (key, value) in key_values(text)? {
            match key {
                "data_dir" => config.data_dir = PathBuf::from(non_empty(key, value)?),
                "indexer" => config.indexer = non_empty(key, value)?.to_string(),
                "chain" => {
                    config.chain = ChainType::try_from(value)
                        .map_err(|_| ClientError::Chain(value.to_string()))?
                }
                "active_board" => {
                    config.active_board = if value.is_empty() {
                        None
                    } else {
                        Some(value.to_string())
                    }
                }
                other => return Err(ClientError::UnknownKey(other.to_string())),
            }
        }
        if let Some(name) = &config.active_board {
            validate_board_name(name)?;
        }
        Ok(config)
    }

    pub fn save(&self, path: &Path) -> Result<(), ClientError> {
        let active = self.active_board.as_deref().unwrap_or("");
        let text = format!(
            "data_dir={}\nindexer={}\nchain={}\nactive_board={}\n",
            self.data_dir.display(),
            self.indexer,
            self.chain,
            active
        );
        write_private(path, &text)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardConfig {
    pub name: String,
    pub address: String,
    pub reply: String,
    pub token: Option<[u8; 16]>,
    pub protocol: u8,
}

impl BoardConfig {
    pub fn load(path: &Path) -> Result<Self, ClientError> {
        Self::parse(&read_text(path)?)
    }

    pub fn parse(text: &str) -> Result<Self, ClientError> {
        let mut name = None;
        let mut address = None;
        let mut reply = None;
        let mut token = None;
        let mut protocol = None;
        for (key, value) in key_values(text)? {
            match key {
                "name" => name = Some(non_empty(key, value)?.to_string()),
                "address" => address = Some(non_empty(key, value)?.to_string()),
                "reply" => reply = Some(non_empty(key, value)?.to_string()),
                "token" => {
                    token = if value.is_empty() {
                        None
                    } else {
                        Some(decode_token(value)?)
                    }
                }
                "protocol" => {
                    let parsed = value.parse::<u8>().map_err(|_| ClientError::InvalidValue {
                        key: key.to_string(),
                        value: value.to_string(),
                    })?;
                    protocol = Some(parsed);
                }
                other => return Err(ClientError::UnknownKey(other.to_string())),
            }
        }
        let name = name.ok_or_else(|| ClientError::Missing("board name".to_string()))?;
        let address = address.ok_or_else(|| ClientError::Missing("board address".to_string()))?;
        let reply = reply.ok_or_else(|| ClientError::Missing("reply address".to_string()))?;
        let protocol = protocol.ok_or_else(|| ClientError::Missing("protocol".to_string()))?;
        validate_board_name(&name)?;
        if protocol != PROTOCOL_VERSION {
            return Err(ClientError::InvalidValue {
                key: "protocol".to_string(),
                value: protocol.to_string(),
            });
        }
        Ok(Self {
            name,
            address,
            reply,
            token,
            protocol,
        })
    }

    pub fn save(&self, path: &Path) -> Result<(), ClientError> {
        validate_board_name(&self.name)?;
        if self.protocol != PROTOCOL_VERSION {
            return Err(ClientError::InvalidValue {
                key: "protocol".to_string(),
                value: self.protocol.to_string(),
            });
        }
        let token = self
            .token
            .map(|token| encode_token(&token))
            .unwrap_or_default();
        let text = format!(
            "name={}\naddress={}\nreply={}\ntoken={}\nprotocol={}\n",
            self.name, self.address, self.reply, token, self.protocol
        );
        write_private(path, &text)
    }
}

#[derive(Debug, Clone)]
pub struct ClientPaths {
    home: PathBuf,
}

impl ClientPaths {
    pub fn new(home: PathBuf) -> Self {
        Self { home }
    }

    pub fn resolve() -> Result<Self, ClientError> {
        let home = match env::var_os("ZATBOARD_HOME") {
            Some(value) if !value.is_empty() => PathBuf::from(value),
            _ => {
                let base = env::var_os("HOME").ok_or_else(|| {
                    ClientError::Message(
                        "HOME is not set; set ZATBOARD_HOME to the client state directory"
                            .to_string(),
                    )
                })?;
                PathBuf::from(base).join(".zatboard")
            }
        };
        let home = std::path::absolute(&home).map_err(|error| {
            ClientError::Message(format!("failed to resolve {}: {error}", home.display()))
        })?;
        Ok(Self { home })
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn config_file(&self) -> PathBuf {
        self.home.join("client.conf")
    }

    pub fn boards_dir(&self) -> PathBuf {
        self.home.join("boards")
    }

    pub fn board_file(&self, name: &str) -> PathBuf {
        self.boards_dir().join(format!("{name}.conf"))
    }

    pub fn load_board(&self, name: &str) -> Result<BoardConfig, ClientError> {
        validate_board_name(name)?;
        let path = self.board_file(name);
        if !path.exists() {
            return Err(ClientError::UnknownBoard(name.to_string()));
        }
        let board = BoardConfig::load(&path)?;
        if board.name != name {
            return Err(ClientError::BoardNameMismatch {
                path: path.display().to_string(),
                name: name.to_string(),
            });
        }
        Ok(board)
    }

    pub fn list_boards(&self) -> Result<Vec<BoardConfig>, ClientError> {
        let dir = self.boards_dir();
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let entries = fs::read_dir(&dir)
            .map_err(|error| ClientError::ReadDir(format!("{}: {error}", dir.display())))?;
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry
                .map_err(|error| ClientError::ReadDir(format!("{}: {error}", dir.display())))?;
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("conf") {
                continue;
            }
            if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
                names.push(stem.to_string());
            }
        }
        names.sort();
        names.iter().map(|name| self.load_board(name)).collect()
    }
}

pub fn validate_board_name(name: &str) -> Result<(), ClientError> {
    let first = name.chars().next();
    let valid_first = matches!(first, Some(character) if character.is_ascii_alphanumeric());
    let valid_rest = name.chars().all(|character| {
        character.is_ascii_alphanumeric() || matches!(character, ' ' | '-' | '_' | '.')
    });
    if name.is_empty() || name.len() > 64 || !valid_first || !valid_rest {
        return Err(ClientError::BoardName(name.to_string()));
    }
    Ok(())
}

pub fn new_request_id() -> [u8; 16] {
    let mut id = [0u8; 16];
    OsRng.fill_bytes(&mut id);
    id
}

pub fn build_request(
    kind: Kind,
    id: [u8; 16],
    token: [u8; 16],
    body: Body,
) -> Result<String, ClientError> {
    let body = body
        .encode()
        .map_err(|error| ClientError::Body(error.to_string()))?;
    Envelope {
        kind,
        flags: Flags::new(0),
        id,
        token,
        page: 1,
        pages: 1,
        body,
    }
    .encode()
    .map_err(|error| ClientError::Envelope(error.to_string()))
}

pub async fn send_request(
    transport: &dyn MemoTransport,
    to: &str,
    kind: Kind,
    id: [u8; 16],
    token: [u8; 16],
    body: Body,
) -> Result<(), ClientError> {
    let text = build_request(kind, id, token, body)?;
    transport.send(to, text.as_bytes()).await?;
    Ok(())
}

pub async fn wait_for_response(
    transport: &dyn MemoTransport,
    request_id: [u8; 16],
    page: u8,
    timeout: Duration,
) -> Result<(Envelope, Response), ClientError> {
    let deadline = Instant::now() + timeout;
    loop {
        if Instant::now() >= deadline {
            return Err(ClientError::Timeout {
                seconds: timeout.as_secs(),
            });
        }
        transport.sync().await?;
        for memo in transport.received_since(0).await? {
            let Ok(envelope) = Envelope::decode(&memo.text) else {
                continue;
            };
            if envelope.kind != Kind::Response || envelope.id != request_id || envelope.page != page
            {
                continue;
            }
            let body = Body::decode(&envelope.body)
                .map_err(|error| ClientError::Body(error.to_string()))?;
            let Body::Response(response) = body else {
                return Err(ClientError::Unexpected(
                    "a response frame carried a non-response body".to_string(),
                ));
            };
            return Ok((envelope, response));
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

pub async fn exchange(
    transport: &dyn MemoTransport,
    to: &str,
    kind: Kind,
    token: [u8; 16],
    body: Body,
) -> Result<Response, ClientError> {
    let id = new_request_id();
    send_request(transport, to, kind, id, token, body).await?;
    let (_, response) = wait_for_response(transport, id, 1, RESPONSE_TIMEOUT).await?;
    Ok(response)
}

pub async fn execute_command(
    transport: &dyn MemoTransport,
    board: &BoardConfig,
    command: Command,
) -> Result<Response, ClientError> {
    let token = board
        .token
        .ok_or_else(|| ClientError::NotLoggedIn(board.name.clone()))?;
    let id = new_request_id();
    send_request(
        transport,
        &board.address,
        Kind::Command,
        id,
        token,
        Body::Command(command),
    )
    .await?;
    let (envelope, response) = wait_for_response(transport, id, 1, RESPONSE_TIMEOUT).await?;
    let Response::Ok { data } = response else {
        return Ok(response);
    };
    if envelope.pages <= 1 {
        return Ok(Response::Ok { data });
    }
    let mut assembler = PageAssembler::new(envelope.pages)?;
    assembler.push(1, &data)?;
    while let Some(page) = assembler.next_page() {
        send_request(
            transport,
            &board.address,
            Kind::Command,
            id,
            token,
            Body::Command(Command::Page {
                request_id: id,
                page,
            }),
        )
        .await?;
        let (page_envelope, page_response) =
            wait_for_response(transport, id, page, RESPONSE_TIMEOUT).await?;
        if page_envelope.pages != envelope.pages {
            return Err(ClientError::Unexpected(format!(
                "page {page} reports {} pages, the first page reported {}",
                page_envelope.pages, envelope.pages
            )));
        }
        match page_response {
            Response::Ok { data } => assembler.push(page, &data)?,
            other => return Ok(other),
        }
    }
    Ok(Response::Ok {
        data: assembler.into_data(),
    })
}

#[derive(Debug)]
pub struct PageAssembler {
    total: u8,
    received: u8,
    data: String,
}

impl PageAssembler {
    pub fn new(total: u8) -> Result<Self, ClientError> {
        if total == 0 {
            return Err(ClientError::PageOrder {
                page: 0,
                pages: total,
            });
        }
        Ok(Self {
            total,
            received: 0,
            data: String::new(),
        })
    }

    pub fn push(&mut self, page: u8, chunk: &str) -> Result<(), ClientError> {
        if self.received >= self.total || page != self.received + 1 {
            return Err(ClientError::PageOrder {
                page,
                pages: self.total,
            });
        }
        self.data.push_str(chunk);
        self.received = page;
        Ok(())
    }

    pub fn next_page(&self) -> Option<u8> {
        if self.received < self.total {
            Some(self.received + 1)
        } else {
            None
        }
    }

    pub fn into_data(self) -> String {
        self.data
    }
}

pub fn error_code_name(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::Auth => "EAUTH",
        ErrorCode::Acl => "EACL",
        ErrorCode::NotFound => "ENOTFOUND",
        ErrorCode::Invalid => "EINVAL",
        ErrorCode::Rate => "ERATE",
        ErrorCode::Busy => "EBUSY",
        ErrorCode::Internal => "EINTERNAL",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    Help,
    Init {
        data_dir: Option<PathBuf>,
        indexer: String,
        chain: ChainType,
    },
    Status {
        board: Option<String>,
    },
    BoardsList,
    BoardsUse {
        name: String,
    },
    Join {
        board: String,
        address: String,
        invite: String,
        name: String,
    },
    Login {
        board: String,
    },
    Logout {
        board: Option<String>,
    },
    Ls {
        board: Option<String>,
        path: String,
    },
    Cat {
        board: Option<String>,
        path: String,
    },
    Mkdir {
        board: Option<String>,
        path: String,
    },
    Write {
        board: Option<String>,
        path: String,
        data: String,
        force: bool,
    },
    Rm {
        board: Option<String>,
        path: String,
    },
    Chmod {
        board: Option<String>,
        path: String,
        mode: Mode,
    },
    Grant {
        board: Option<String>,
        path: String,
        user: i64,
        perm: Perm,
    },
    Revoke {
        board: Option<String>,
        path: String,
        user: i64,
        perm: Perm,
    },
    Chat {
        board: Option<String>,
        path: String,
        text: String,
    },
    History {
        board: Option<String>,
        path: String,
        limit: u8,
        before: Option<i64>,
    },
    Whoami {
        board: Option<String>,
    },
}

pub fn parse_command(argv: &[String]) -> Result<CliCommand, ClientError> {
    let name = argv
        .first()
        .ok_or_else(|| ClientError::Missing("command".to_string()))?;
    let rest = &argv[1..];
    match name.as_str() {
        "help" | "--help" | "-h" => {
            if rest.is_empty() {
                Ok(CliCommand::Help)
            } else {
                Err(ClientError::Message(format!(
                    "unexpected argument after {name}: {}",
                    rest[0]
                )))
            }
        }
        "init" => parse_init(rest),
        "status" => parse_status(rest),
        "boards" => parse_boards(rest),
        "join" => parse_join(rest),
        "login" => parse_login(rest),
        "logout" => parse_logout(rest),
        "ls" => parse_ls(rest),
        "cat" => parse_path_command(rest).map(|(board, path)| CliCommand::Cat { board, path }),
        "mkdir" => parse_path_command(rest).map(|(board, path)| CliCommand::Mkdir { board, path }),
        "write" => parse_write(rest),
        "rm" => parse_path_command(rest).map(|(board, path)| CliCommand::Rm { board, path }),
        "chmod" => parse_chmod(rest),
        "grant" => parse_grant(rest, false),
        "revoke" => parse_grant(rest, true),
        "chat" => parse_chat(rest),
        "history" => parse_history(rest),
        "whoami" => {
            let args = ParsedArgs::parse(rest, &[("--board", true)])?;
            Ok(CliCommand::Whoami {
                board: optional_board(&args)?,
            })
        }
        other => Err(ClientError::Message(format!("unknown command: {other}"))),
    }
}

fn parse_init(rest: &[String]) -> Result<CliCommand, ClientError> {
    let args = ParsedArgs::parse(
        rest,
        &[("--data-dir", true), ("--indexer", true), ("--chain", true)],
    )?;
    let data_dir = match args.value("--data-dir") {
        Some(value) if value.is_empty() => {
            return Err(ClientError::InvalidValue {
                key: "--data-dir".to_string(),
                value: value.to_string(),
            })
        }
        Some(value) => Some(PathBuf::from(value)),
        None => None,
    };
    let indexer = args
        .value("--indexer")
        .map(|value| non_empty_arg("--indexer", value))
        .transpose()?
        .unwrap_or_else(|| DEFAULT_INDEXER.to_string());
    let chain_name = args.value("--chain").unwrap_or("testnet");
    let chain =
        ChainType::try_from(chain_name).map_err(|_| ClientError::Chain(chain_name.to_string()))?;
    Ok(CliCommand::Init {
        data_dir,
        indexer,
        chain,
    })
}

fn parse_status(rest: &[String]) -> Result<CliCommand, ClientError> {
    let args = ParsedArgs::parse(rest, &[("--board", true)])?;
    Ok(CliCommand::Status {
        board: optional_board(&args)?,
    })
}

fn parse_boards(rest: &[String]) -> Result<CliCommand, ClientError> {
    let Some(subcommand) = rest.first() else {
        return Err(ClientError::Message(
            "usage: zatboard boards list|use NAME".to_string(),
        ));
    };
    match subcommand.as_str() {
        "list" => {
            if rest.len() != 1 {
                return Err(ClientError::Message(format!(
                    "unexpected argument after boards list: {}",
                    rest[1]
                )));
            }
            Ok(CliCommand::BoardsList)
        }
        "use" => {
            let name = rest
                .get(1)
                .ok_or_else(|| ClientError::Missing("board name".to_string()))?;
            if rest.len() != 2 {
                return Err(ClientError::Message(format!(
                    "unexpected argument after the board name: {}",
                    rest[2]
                )));
            }
            validate_board_name(name)?;
            Ok(CliCommand::BoardsUse { name: name.clone() })
        }
        other => Err(ClientError::Message(format!(
            "unknown boards command: {other}"
        ))),
    }
}

fn parse_join(rest: &[String]) -> Result<CliCommand, ClientError> {
    let args = ParsedArgs::parse(
        rest,
        &[
            ("--board", true),
            ("--address", true),
            ("--invite", true),
            ("--name", true),
        ],
    )?;
    Ok(CliCommand::Join {
        board: required_board(&args)?,
        address: required_value(&args, "--address")?,
        invite: required_value(&args, "--invite")?,
        name: required_value(&args, "--name")?,
    })
}

fn parse_login(rest: &[String]) -> Result<CliCommand, ClientError> {
    let args = ParsedArgs::parse(rest, &[("--board", true)])?;
    Ok(CliCommand::Login {
        board: required_board(&args)?,
    })
}

fn parse_logout(rest: &[String]) -> Result<CliCommand, ClientError> {
    let args = ParsedArgs::parse(rest, &[("--board", true)])?;
    Ok(CliCommand::Logout {
        board: optional_board(&args)?,
    })
}

fn parse_ls(rest: &[String]) -> Result<CliCommand, ClientError> {
    let args = ParsedArgs::parse(rest, &[("--board", true), ("--path", true)])?;
    let path = match args.value("--path") {
        Some(value) => non_empty_arg("--path", value)?,
        None => "/board".to_string(),
    };
    Ok(CliCommand::Ls {
        board: optional_board(&args)?,
        path,
    })
}

fn parse_path_command(rest: &[String]) -> Result<(Option<String>, String), ClientError> {
    let args = ParsedArgs::parse(rest, &[("--board", true), ("--path", true)])?;
    Ok((optional_board(&args)?, required_value(&args, "--path")?))
}

fn parse_write(rest: &[String]) -> Result<CliCommand, ClientError> {
    let args = ParsedArgs::parse(
        rest,
        &[
            ("--board", true),
            ("--path", true),
            ("--data", true),
            ("--force", false),
        ],
    )?;
    Ok(CliCommand::Write {
        board: optional_board(&args)?,
        path: required_value(&args, "--path")?,
        data: args.required("--data")?.to_string(),
        force: args.switch("--force"),
    })
}

fn parse_chmod(rest: &[String]) -> Result<CliCommand, ClientError> {
    let args = ParsedArgs::parse(
        rest,
        &[("--board", true), ("--path", true), ("--mode", true)],
    )?;
    let mode = match required_value(&args, "--mode")?.as_str() {
        "private" => Mode::Private,
        "members-read" => Mode::MembersRead,
        "members-write" => Mode::MembersWrite,
        other => {
            return Err(ClientError::InvalidValue {
                key: "--mode".to_string(),
                value: other.to_string(),
            })
        }
    };
    Ok(CliCommand::Chmod {
        board: optional_board(&args)?,
        path: required_value(&args, "--path")?,
        mode,
    })
}

fn parse_grant(rest: &[String], revoke: bool) -> Result<CliCommand, ClientError> {
    let args = ParsedArgs::parse(
        rest,
        &[
            ("--board", true),
            ("--path", true),
            ("--user", true),
            ("--perm", true),
        ],
    )?;
    let user = required_value(&args, "--user")?;
    let user = user.parse::<i64>().map_err(|_| ClientError::InvalidValue {
        key: "--user".to_string(),
        value: user.clone(),
    })?;
    if user <= 0 {
        return Err(ClientError::InvalidValue {
            key: "--user".to_string(),
            value: user.to_string(),
        });
    }
    let perm = match required_value(&args, "--perm")?.as_str() {
        "read" => Perm::Read,
        "write" => Perm::Write,
        other => {
            return Err(ClientError::InvalidValue {
                key: "--perm".to_string(),
                value: other.to_string(),
            })
        }
    };
    let board = optional_board(&args)?;
    let path = required_value(&args, "--path")?;
    if revoke {
        Ok(CliCommand::Revoke {
            board,
            path,
            user,
            perm,
        })
    } else {
        Ok(CliCommand::Grant {
            board,
            path,
            user,
            perm,
        })
    }
}

fn parse_chat(rest: &[String]) -> Result<CliCommand, ClientError> {
    let args = ParsedArgs::parse(
        rest,
        &[("--board", true), ("--path", true), ("--text", true)],
    )?;
    Ok(CliCommand::Chat {
        board: optional_board(&args)?,
        path: required_value(&args, "--path")?,
        text: required_value(&args, "--text")?,
    })
}

fn parse_history(rest: &[String]) -> Result<CliCommand, ClientError> {
    let args = ParsedArgs::parse(
        rest,
        &[
            ("--board", true),
            ("--path", true),
            ("--limit", true),
            ("--before", true),
        ],
    )?;
    let limit = match args.value("--limit") {
        Some(value) => {
            let parsed = value.parse::<u8>().map_err(|_| ClientError::InvalidValue {
                key: "--limit".to_string(),
                value: value.to_string(),
            })?;
            if parsed == 0 {
                return Err(ClientError::InvalidValue {
                    key: "--limit".to_string(),
                    value: value.to_string(),
                });
            }
            parsed
        }
        None => 20,
    };
    let before = match args.value("--before") {
        Some(value) => Some(
            value
                .parse::<i64>()
                .map_err(|_| ClientError::InvalidValue {
                    key: "--before".to_string(),
                    value: value.to_string(),
                })?,
        ),
        None => None,
    };
    Ok(CliCommand::History {
        board: optional_board(&args)?,
        path: required_value(&args, "--path")?,
        limit,
        before,
    })
}

fn optional_board(args: &ParsedArgs) -> Result<Option<String>, ClientError> {
    match args.value("--board") {
        Some(name) => {
            validate_board_name(name)?;
            Ok(Some(name.to_string()))
        }
        None => Ok(None),
    }
}

fn required_board(args: &ParsedArgs) -> Result<String, ClientError> {
    let name = required_value(args, "--board")?;
    validate_board_name(&name)?;
    Ok(name)
}

fn required_value(args: &ParsedArgs, flag: &str) -> Result<String, ClientError> {
    non_empty_arg(flag, args.required(flag)?)
}

fn non_empty_arg(flag: &str, value: &str) -> Result<String, ClientError> {
    if value.is_empty() {
        Err(ClientError::InvalidValue {
            key: flag.to_string(),
            value: value.to_string(),
        })
    } else {
        Ok(value.to_string())
    }
}

#[derive(Debug, Default)]
pub struct ParsedArgs {
    values: BTreeMap<String, String>,
    switches: BTreeSet<String>,
}

impl ParsedArgs {
    pub fn parse(args: &[String], spec: &[(&str, bool)]) -> Result<Self, ClientError> {
        let mut parsed = Self::default();
        let mut index = 0;
        while index < args.len() {
            let flag = &args[index];
            let mut allowed = None;
            for (name, takes_value) in spec {
                if *name == flag.as_str() {
                    allowed = Some((*name, *takes_value));
                    break;
                }
            }
            let Some((name, takes_value)) = allowed else {
                return Err(ClientError::Message(format!("unknown flag: {flag}")));
            };
            if parsed.values.contains_key(name) || parsed.switches.contains(name) {
                return Err(ClientError::Message(format!("duplicate flag: {flag}")));
            }
            if takes_value {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| ClientError::Message(format!("missing value for {flag}")))?;
                if value.starts_with("--") {
                    return Err(ClientError::Message(format!("missing value for {flag}")));
                }
                parsed.values.insert(name.to_string(), value.clone());
                index += 2;
            } else {
                parsed.switches.insert(name.to_string());
                index += 1;
            }
        }
        Ok(parsed)
    }

    pub fn value(&self, flag: &str) -> Option<&str> {
        self.values.get(flag).map(String::as_str)
    }

    pub fn required(&self, flag: &str) -> Result<&str, ClientError> {
        self.value(flag)
            .ok_or_else(|| ClientError::Missing(flag.to_string()))
    }

    pub fn switch(&self, flag: &str) -> bool {
        self.switches.contains(flag)
    }
}

pub fn ensure_private_dir(path: &Path) -> Result<(), ClientError> {
    fs::create_dir_all(path)
        .map_err(|error| ClientError::MakeDir(format!("{}: {error}", path.display())))?;
    secure_dir(path)
}

pub fn write_private(path: &Path, contents: &str) -> Result<(), ClientError> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        ensure_private_dir(parent)?;
    }
    fs::write(path, contents)
        .map_err(|error| ClientError::Write(format!("{}: {error}", path.display())))?;
    secure_file(path)
}

fn read_text(path: &Path) -> Result<String, ClientError> {
    fs::read_to_string(path)
        .map_err(|error| ClientError::Read(format!("{}: {error}", path.display())))
}

fn key_values(text: &str) -> Result<Vec<(&str, &str)>, ClientError> {
    let mut values = Vec::new();
    let mut seen = HashSet::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| ClientError::Malformed(line.to_string()))?;
        let key = key.trim();
        let value = value.trim();
        if !seen.insert(key) {
            return Err(ClientError::Duplicate(key.to_string()));
        }
        values.push((key, value));
    }
    Ok(values)
}

fn non_empty<'a>(key: &str, value: &'a str) -> Result<&'a str, ClientError> {
    if value.is_empty() {
        Err(ClientError::InvalidValue {
            key: key.to_string(),
            value: value.to_string(),
        })
    } else {
        Ok(value)
    }
}

fn encode_token(token: &[u8; 16]) -> String {
    let mut text = String::with_capacity(32);
    for byte in token {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

fn decode_token(text: &str) -> Result<[u8; 16], ClientError> {
    let bytes = text.as_bytes();
    if bytes.len() != 32 {
        return Err(ClientError::Token);
    }
    let mut token = [0u8; 16];
    for (index, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
        token[index] = (hex_nibble(pair[0])? << 4) | hex_nibble(pair[1])?;
    }
    if token == [0u8; 16] {
        return Err(ClientError::Token);
    }
    Ok(token)
}

fn hex_nibble(byte: u8) -> Result<u8, ClientError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        _ => Err(ClientError::Token),
    }
}

#[cfg(unix)]
fn secure_dir(path: &Path) -> Result<(), ClientError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|error| ClientError::Permissions(format!("{}: {error}", path.display())))
}

#[cfg(not(unix))]
fn secure_dir(_: &Path) -> Result<(), ClientError> {
    Ok(())
}

#[cfg(unix)]
fn secure_file(path: &Path) -> Result<(), ClientError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|error| ClientError::Permissions(format!("{}: {error}", path.display())))
}

#[cfg(not(unix))]
fn secure_file(_: &Path) -> Result<(), ClientError> {
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("{0}")]
    Message(String),
    #[error("failed to read {0}")]
    Read(String),
    #[error("failed to write {0}")]
    Write(String),
    #[error("failed to create {0}")]
    MakeDir(String),
    #[error("failed to set permissions on {0}")]
    Permissions(String),
    #[error("failed to list boards in {0}")]
    ReadDir(String),
    #[error("malformed line: {0}")]
    Malformed(String),
    #[error("unknown key: {0}")]
    UnknownKey(String),
    #[error("duplicate key: {0}")]
    Duplicate(String),
    #[error("invalid {key}: {value}")]
    InvalidValue { key: String, value: String },
    #[error("missing {0}")]
    Missing(String),
    #[error("invalid chain: {0}")]
    Chain(String),
    #[error("invalid token")]
    Token,
    #[error("no client config at {0}; run zatboard init")]
    NotInitialized(String),
    #[error("no wallet at {0}; run zatboard init")]
    NoWallet(String),
    #[error("unknown board: {0}")]
    UnknownBoard(String),
    #[error("board already exists: {0}")]
    BoardExists(String),
    #[error("invalid board name: {0}")]
    BoardName(String),
    #[error("board file {path} does not name {name}")]
    BoardNameMismatch { path: String, name: String },
    #[error("not logged in to board {0}; run zatboard login --board {0}")]
    NotLoggedIn(String),
    #[error("no active board; run zatboard boards use NAME or pass --board")]
    NoActiveBoard,
    #[error("wallet failed: {0}")]
    Wallet(String),
    #[error("transport failed: {0}")]
    Transport(#[from] TransportError),
    #[error("body failed: {0}")]
    Body(String),
    #[error("envelope failed: {0}")]
    Envelope(String),
    #[error("error {code}: {message}")]
    Remote { code: String, message: String },
    #[error("the coordinator did not reply within {seconds}s; if the session expired, run zatboard login")]
    Timeout { seconds: u64 },
    #[error("page {page} of {pages} arrived out of order")]
    PageOrder { page: u8, pages: u8 },
    #[error("unexpected response: {0}")]
    Unexpected(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    const ADDRESS: &str = "utest10c5kutapazdnf8ztl3pu43nkfsjx89fy3uuff8tsmxm6s86j37pe7uz94z5jhkl49pqe8yz75rlsaygexk6jpaxwx0esjr8wm5ut7d5s";

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn parses_every_command() {
        let cases: Vec<(Vec<&str>, CliCommand)> = vec![
            (vec!["--help"], CliCommand::Help),
            (vec!["help"], CliCommand::Help),
            (
                vec!["init"],
                CliCommand::Init {
                    data_dir: None,
                    indexer: DEFAULT_INDEXER.to_string(),
                    chain: ChainType::Testnet,
                },
            ),
            (
                vec![
                    "init",
                    "--data-dir",
                    "/tmp/zatboard",
                    "--indexer",
                    "https://indexer.test:443",
                    "--chain",
                    "mainnet",
                ],
                CliCommand::Init {
                    data_dir: Some(PathBuf::from("/tmp/zatboard")),
                    indexer: "https://indexer.test:443".to_string(),
                    chain: ChainType::Mainnet,
                },
            ),
            (vec!["status"], CliCommand::Status { board: None }),
            (
                vec!["status", "--board", "work"],
                CliCommand::Status {
                    board: Some("work".to_string()),
                },
            ),
            (vec!["boards", "list"], CliCommand::BoardsList),
            (
                vec!["boards", "use", "work"],
                CliCommand::BoardsUse {
                    name: "work".to_string(),
                },
            ),
            (
                vec![
                    "join",
                    "--board",
                    "work",
                    "--address",
                    ADDRESS,
                    "--invite",
                    "ABCDEFGHJK",
                    "--name",
                    "alice",
                ],
                CliCommand::Join {
                    board: "work".to_string(),
                    address: ADDRESS.to_string(),
                    invite: "ABCDEFGHJK".to_string(),
                    name: "alice".to_string(),
                },
            ),
            (
                vec!["login", "--board", "work"],
                CliCommand::Login {
                    board: "work".to_string(),
                },
            ),
            (
                vec!["logout", "--board", "work"],
                CliCommand::Logout {
                    board: Some("work".to_string()),
                },
            ),
            (
                vec!["ls"],
                CliCommand::Ls {
                    board: None,
                    path: "/board".to_string(),
                },
            ),
            (
                vec!["ls", "--path", "/board/docs", "--board", "work"],
                CliCommand::Ls {
                    board: Some("work".to_string()),
                    path: "/board/docs".to_string(),
                },
            ),
            (
                vec!["cat", "--path", "/board/note"],
                CliCommand::Cat {
                    board: None,
                    path: "/board/note".to_string(),
                },
            ),
            (
                vec!["mkdir", "--path", "/board/docs"],
                CliCommand::Mkdir {
                    board: None,
                    path: "/board/docs".to_string(),
                },
            ),
            (
                vec!["write", "--path", "/board/note", "--data", "hello"],
                CliCommand::Write {
                    board: None,
                    path: "/board/note".to_string(),
                    data: "hello".to_string(),
                    force: false,
                },
            ),
            (
                vec!["write", "--path", "/board/note", "--data", "", "--force"],
                CliCommand::Write {
                    board: None,
                    path: "/board/note".to_string(),
                    data: String::new(),
                    force: true,
                },
            ),
            (
                vec!["rm", "--path", "/board/note"],
                CliCommand::Rm {
                    board: None,
                    path: "/board/note".to_string(),
                },
            ),
            (
                vec!["chmod", "--path", "/board/note", "--mode", "members-read"],
                CliCommand::Chmod {
                    board: None,
                    path: "/board/note".to_string(),
                    mode: Mode::MembersRead,
                },
            ),
            (
                vec![
                    "grant",
                    "--path",
                    "/board/note",
                    "--user",
                    "7",
                    "--perm",
                    "write",
                ],
                CliCommand::Grant {
                    board: None,
                    path: "/board/note".to_string(),
                    user: 7,
                    perm: Perm::Write,
                },
            ),
            (
                vec![
                    "revoke",
                    "--path",
                    "/board/note",
                    "--user",
                    "7",
                    "--perm",
                    "read",
                ],
                CliCommand::Revoke {
                    board: None,
                    path: "/board/note".to_string(),
                    user: 7,
                    perm: Perm::Read,
                },
            ),
            (
                vec!["chat", "--path", "/board", "--text", "hello"],
                CliCommand::Chat {
                    board: None,
                    path: "/board".to_string(),
                    text: "hello".to_string(),
                },
            ),
            (
                vec!["history", "--path", "/board"],
                CliCommand::History {
                    board: None,
                    path: "/board".to_string(),
                    limit: 20,
                    before: None,
                },
            ),
            (
                vec![
                    "history", "--path", "/board", "--limit", "5", "--before", "123",
                ],
                CliCommand::History {
                    board: None,
                    path: "/board".to_string(),
                    limit: 5,
                    before: Some(123),
                },
            ),
            (vec!["whoami"], CliCommand::Whoami { board: None }),
        ];
        for (raw, expected) in cases {
            assert_eq!(parse_command(&args(&raw)).unwrap(), expected, "{raw:?}");
        }
    }

    #[test]
    fn rejects_bad_arguments() {
        let cases: Vec<Vec<&str>> = vec![
            vec!["unknown"],
            vec!["init", "--bogus", "x"],
            vec!["init", "--data-dir"],
            vec!["ls", "--path"],
            vec!["ls", "--path", "--force"],
            vec!["ls", "extra"],
            vec!["boards"],
            vec!["boards", "list", "extra"],
            vec!["boards", "use"],
            vec!["boards", "use", "a/b"],
            vec!["boards", "use", "one", "two"],
            vec!["join", "--board", "work"],
            vec!["login"],
            vec!["chmod", "--path", "/board", "--mode", "public"],
            vec!["grant", "--path", "/board", "--user", "0", "--perm", "read"],
            vec!["grant", "--path", "/board", "--user", "x", "--perm", "read"],
            vec!["grant", "--path", "/board", "--user", "1", "--perm", "own"],
            vec!["history", "--path", "/board", "--limit", "0"],
            vec!["history", "--path", "/board", "--limit", "256"],
            vec!["history", "--path", "/board", "--before", "soon"],
            vec![
                "write", "--path", "/board", "--data", "a", "--force", "--force",
            ],
            vec!["status", "--board", ""],
            vec!["--help", "extra"],
        ];
        for raw in cases {
            assert!(parse_command(&args(&raw)).is_err(), "{raw:?}");
        }
    }

    #[test]
    fn round_trips_client_and_board_configs() {
        let dir = tempdir().unwrap();
        let config = ClientConfig {
            data_dir: dir.path().join("data"),
            indexer: "https://indexer.test:443".to_string(),
            chain: ChainType::Testnet,
            active_board: Some("work".to_string()),
        };
        let client_path = dir.path().join("client.conf");
        config.save(&client_path).unwrap();
        assert_eq!(ClientConfig::load(&client_path).unwrap(), config);

        let board = BoardConfig {
            name: "work".to_string(),
            address: ADDRESS.to_string(),
            reply: ADDRESS.to_string(),
            token: Some([0xab; 16]),
            protocol: PROTOCOL_VERSION,
        };
        let board_path = dir.path().join("boards").join("work.conf");
        board.save(&board_path).unwrap();
        assert_eq!(BoardConfig::load(&board_path).unwrap(), board);
        assert!(fs::read_to_string(&board_path)
            .unwrap()
            .contains(&format!("token={}", "ab".repeat(16))));

        let logged_out = BoardConfig {
            token: None,
            ..board
        };
        logged_out.save(&board_path).unwrap();
        assert_eq!(BoardConfig::load(&board_path).unwrap(), logged_out);
    }

    #[test]
    fn rejects_invalid_tokens_and_protocol_versions() {
        let text = format!(
            "name=work\naddress={ADDRESS}\nreply={ADDRESS}\ntoken={}\nprotocol=1\n",
            "AB".repeat(16)
        );
        assert!(matches!(BoardConfig::parse(&text), Err(ClientError::Token)));

        let text = format!(
            "name=work\naddress={ADDRESS}\nreply={ADDRESS}\ntoken={}\nprotocol=1\n",
            "00".repeat(16)
        );
        assert!(matches!(BoardConfig::parse(&text), Err(ClientError::Token)));

        let text = format!(
            "name=work\naddress={ADDRESS}\nreply={ADDRESS}\ntoken={}\nprotocol=2\n",
            "ab".repeat(16)
        );
        assert!(matches!(
            BoardConfig::parse(&text),
            Err(ClientError::InvalidValue { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn secures_client_state() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let paths = ClientPaths::new(dir.path().join("home"));
        let config = ClientConfig {
            data_dir: paths.home().join("data"),
            ..ClientConfig::default()
        };
        config.save(&paths.config_file()).unwrap();
        let board = BoardConfig {
            name: "work".to_string(),
            address: ADDRESS.to_string(),
            reply: ADDRESS.to_string(),
            token: Some([1; 16]),
            protocol: PROTOCOL_VERSION,
        };
        board.save(&paths.board_file("work")).unwrap();

        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(paths.home()), 0o700);
        assert_eq!(mode(&paths.boards_dir()), 0o700);
        assert_eq!(mode(&paths.config_file()), 0o600);
        assert_eq!(mode(&paths.board_file("work")), 0o600);
    }

    #[test]
    fn builds_a_single_page_request_envelope() {
        let id = [1u8; 16];
        let token = [2u8; 16];
        let text = build_request(Kind::Command, id, token, Body::Command(Command::Whoami)).unwrap();
        let envelope = Envelope::decode(&text).unwrap();
        assert_eq!(envelope.kind, Kind::Command);
        assert_eq!(envelope.flags, Flags::new(0));
        assert_eq!(envelope.id, id);
        assert_eq!(envelope.token, token);
        assert_eq!((envelope.page, envelope.pages), (1, 1));
        assert_eq!(
            Body::decode(&envelope.body).unwrap(),
            Body::Command(Command::Whoami)
        );

        let text = build_request(
            Kind::Register,
            id,
            [0u8; 16],
            Body::Register {
                reply: ADDRESS.to_string(),
                name: "alice".to_string(),
                invite: "ABCDEFGHJK".to_string(),
            },
        )
        .unwrap();
        let envelope = Envelope::decode(&text).unwrap();
        assert_eq!(envelope.kind, Kind::Register);
        assert_eq!(envelope.token, [0u8; 16]);
    }

    #[test]
    fn assembles_response_pages_in_order() {
        let mut pages = PageAssembler::new(3).unwrap();
        assert_eq!(pages.next_page(), Some(1));
        pages.push(1, "a").unwrap();
        assert_eq!(pages.next_page(), Some(2));
        pages.push(2, "b").unwrap();
        pages.push(3, "c").unwrap();
        assert_eq!(pages.next_page(), None);
        assert_eq!(pages.into_data(), "abc");

        let mut pages = PageAssembler::new(2).unwrap();
        assert!(matches!(
            pages.push(2, "b"),
            Err(ClientError::PageOrder { page: 2, pages: 2 })
        ));
        pages.push(1, "a").unwrap();
        pages.push(2, "b").unwrap();
        assert!(matches!(
            pages.push(2, "b"),
            Err(ClientError::PageOrder { page: 2, pages: 2 })
        ));
        assert!(matches!(
            PageAssembler::new(0),
            Err(ClientError::PageOrder { page: 0, pages: 0 })
        ));
    }
}
