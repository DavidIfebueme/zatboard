use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use flate2::read::DeflateDecoder;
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
pub const MAX_DECOMPRESSED_BYTES: usize = 48 * 1024;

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
    pub reply: Option<String>,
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
                "reply" => {
                    reply = if value.is_empty() {
                        None
                    } else {
                        Some(non_empty(key, value)?.to_string())
                    }
                }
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
        let reply = self.reply.as_deref().unwrap_or("");
        let text = format!(
            "name={}\naddress={}\nreply={}\ntoken={}\nprotocol={}\n",
            self.name, self.address, reply, token, self.protocol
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardCard {
    pub name: String,
    pub address: String,
    pub invite: Option<String>,
    pub version: u8,
}

pub fn parse_board_card(uri: &str) -> Result<BoardCard, ClientError> {
    let rest = uri
        .strip_prefix("zatboard://")
        .ok_or_else(|| ClientError::BoardCard("scheme must be zatboard://".to_string()))?;
    let (host, query) = rest
        .split_once('?')
        .ok_or_else(|| ClientError::BoardCard("a board card needs a query string".to_string()))?;
    if host != "join" {
        return Err(ClientError::BoardCard(format!(
            "unsupported board card host: {host}"
        )));
    }
    let mut name = None;
    let mut address = None;
    let mut invite = None;
    let mut version = None;
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let Some((key, value)) = pair.split_once('=') else {
            return Err(ClientError::BoardCard(format!(
                "missing value for board card field: {pair}"
            )));
        };
        let value = percent_decode(value)?;
        match key {
            "name" => set_card_field(&mut name, value, key)?,
            "address" => set_card_field(&mut address, value, key)?,
            "invite" => set_card_field(&mut invite, value, key)?,
            "v" => set_card_field(&mut version, value, key)?,
            other => {
                return Err(ClientError::BoardCard(format!(
                    "unknown board card field: {other}"
                )))
            }
        }
    }
    let version = version.ok_or_else(|| ClientError::BoardCard("missing field: v".to_string()))?;
    let version = version
        .parse::<u8>()
        .map_err(|_| ClientError::BoardCard(format!("invalid board card version: {version}")))?;
    if version != PROTOCOL_VERSION {
        return Err(ClientError::BoardCard(format!(
            "unsupported board card version: {version}"
        )));
    }
    let name = name.ok_or_else(|| ClientError::BoardCard("missing field: name".to_string()))?;
    validate_board_name(&name)?;
    let address =
        address.ok_or_else(|| ClientError::BoardCard("missing field: address".to_string()))?;
    Ok(BoardCard {
        name,
        address,
        invite: invite.filter(|value| !value.is_empty()),
        version,
    })
}

fn set_card_field(slot: &mut Option<String>, value: String, key: &str) -> Result<(), ClientError> {
    if slot.replace(value).is_some() {
        return Err(ClientError::BoardCard(format!(
            "duplicate board card field: {key}"
        )));
    }
    Ok(())
}

fn percent_decode(text: &str) -> Result<String, ClientError> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = bytes.get(index + 1).copied().and_then(card_hex);
            let low = bytes.get(index + 2).copied().and_then(card_hex);
            let (Some(high), Some(low)) = (high, low) else {
                return Err(ClientError::BoardCard(format!(
                    "invalid percent escape: {text}"
                )));
            };
            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded)
        .map_err(|_| ClientError::BoardCard(format!("not UTF-8 after decoding: {text}")))
}

fn card_hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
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

pub async fn send_caps(
    transport: &dyn MemoTransport,
    board: &str,
    token: [u8; 16],
) -> Result<(), ClientError> {
    send_request(
        transport,
        board,
        Kind::Command,
        new_request_id(),
        token,
        Body::Command(Command::Caps { bits: 1 }),
    )
    .await
}

pub async fn wait_for_response(
    transport: &dyn MemoTransport,
    board: &str,
    request_id: [u8; 16],
    page: u8,
    timeout: Duration,
) -> Result<(Envelope, Response), ClientError> {
    wait_for_matching(transport, board, timeout, |envelope| {
        envelope.id == request_id && envelope.page == page
    })
    .await
}

async fn wait_for_matching<F>(
    transport: &dyn MemoTransport,
    board: &str,
    timeout: Duration,
    matches: F,
) -> Result<(Envelope, Response), ClientError>
where
    F: Fn(&Envelope) -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        if Instant::now() >= deadline {
            return Err(ClientError::Timeout {
                seconds: timeout.as_secs(),
                board: board.to_string(),
            });
        }
        transport.sync().await?;
        for memo in transport.received_since(0).await? {
            let Ok(envelope) = Envelope::decode(&memo.text) else {
                continue;
            };
            if envelope.kind != Kind::Response || !matches(&envelope) {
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
    board: &str,
    to: &str,
    kind: Kind,
    token: [u8; 16],
    body: Body,
) -> Result<Response, ClientError> {
    let id = new_request_id();
    send_request(transport, to, kind, id, token, body).await?;
    let (_, response) = wait_for_response(transport, board, id, 1, RESPONSE_TIMEOUT).await?;
    Ok(response)
}

async fn find_page(
    transport: &dyn MemoTransport,
    request_id: [u8; 16],
    page: u8,
    pages_total: u8,
) -> Result<Option<Response>, ClientError> {
    for memo in transport.received_since(0).await? {
        let Ok(envelope) = Envelope::decode(&memo.text) else {
            continue;
        };
        if envelope.kind != Kind::Response || envelope.id != request_id || envelope.page != page {
            continue;
        }
        if envelope.pages != pages_total {
            return Err(ClientError::Unexpected(format!(
                "page {page} reports {} pages, the first page reported {pages_total}",
                envelope.pages
            )));
        }
        let body =
            Body::decode(&envelope.body).map_err(|error| ClientError::Body(error.to_string()))?;
        let Body::Response(response) = body else {
            return Err(ClientError::Unexpected(
                "a response frame carried a non-response body".to_string(),
            ));
        };
        return Ok(Some(response));
    }
    Ok(None)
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
    let (envelope, response) =
        wait_for_response(transport, &board.name, id, 1, RESPONSE_TIMEOUT).await?;
    let mut stream = match response {
        Response::Ok { data } => {
            if envelope.pages <= 1 {
                return Ok(Response::Ok { data });
            }
            let mut stream = PageStream::Raw(PageAssembler::new(envelope.pages)?);
            stream.push(1, Response::Ok { data })?;
            stream
        }
        Response::Compressed { data } => {
            if envelope.pages <= 1 {
                return Ok(Response::Ok {
                    data: inflate(&data)?,
                });
            }
            let mut stream = PageStream::Deflate(BytePageAssembler::new(envelope.pages)?);
            stream.push(1, Response::Compressed { data })?;
            stream
        }
        other => return Ok(other),
    };
    while let Some(page) = stream.next_page() {
        if let Some(response) = find_page(transport, id, page, envelope.pages).await? {
            if let Some(other) = stream.push(page, response)? {
                return Ok(other);
            }
            continue;
        }
        let fetch_id = new_request_id();
        send_request(
            transport,
            &board.address,
            Kind::Command,
            fetch_id,
            token,
            Body::Command(Command::Page {
                request_id: id,
                page,
            }),
        )
        .await?;
        let (page_envelope, page_response) =
            wait_for_matching(transport, &board.name, RESPONSE_TIMEOUT, |candidate| {
                (candidate.id == id && candidate.page == page) || candidate.id == fetch_id
            })
            .await?;
        if page_envelope.id == fetch_id {
            return match page_response {
                Response::Err { code, message } => Err(ClientError::Remote {
                    code: (code as u8).to_string(),
                    message,
                }),
                other => Err(ClientError::Unexpected(format!(
                    "page {page} fetch returned {other:?}"
                ))),
            };
        }
        if page_envelope.pages != envelope.pages {
            return Err(ClientError::Unexpected(format!(
                "page {page} reports {} pages, the first page reported {}",
                page_envelope.pages, envelope.pages
            )));
        }
        if let Some(other) = stream.push(page, page_response)? {
            return Ok(other);
        }
    }
    stream.finish()
}

enum PageStream {
    Raw(PageAssembler),
    Deflate(BytePageAssembler),
}

impl PageStream {
    fn push(&mut self, page: u8, response: Response) -> Result<Option<Response>, ClientError> {
        match (self, response) {
            (Self::Raw(assembler), Response::Ok { data }) => {
                assembler.push(page, &data)?;
                Ok(None)
            }
            (Self::Deflate(assembler), Response::Compressed { data }) => {
                assembler.push(page, &data)?;
                Ok(None)
            }
            (Self::Raw(_), Response::Compressed { .. })
            | (Self::Deflate(_), Response::Ok { .. }) => Err(ClientError::Compression(format!(
                "page {page} changed encoding mid-response"
            ))),
            (_, other) => Ok(Some(other)),
        }
    }

    fn next_page(&self) -> Option<u8> {
        match self {
            Self::Raw(assembler) => assembler.next_page(),
            Self::Deflate(assembler) => assembler.next_page(),
        }
    }

    fn finish(self) -> Result<Response, ClientError> {
        match self {
            Self::Raw(assembler) => Ok(Response::Ok {
                data: assembler.into_data(),
            }),
            Self::Deflate(assembler) => Ok(Response::Ok {
                data: inflate(&assembler.into_data())?,
            }),
        }
    }
}

fn inflate(input: &[u8]) -> Result<String, ClientError> {
    if input.is_empty() {
        return Err(ClientError::Compression(
            "compressed response is empty".to_string(),
        ));
    }
    let mut decoder = DeflateDecoder::new(input);
    let mut output = Vec::new();
    (&mut decoder)
        .take(MAX_DECOMPRESSED_BYTES as u64 + 1)
        .read_to_end(&mut output)
        .map_err(|error| ClientError::Compression(error.to_string()))?;
    if output.len() > MAX_DECOMPRESSED_BYTES {
        return Err(ClientError::Compression(format!(
            "decompressed response exceeds {MAX_DECOMPRESSED_BYTES} bytes"
        )));
    }
    if decoder.total_in() != input.len() as u64 {
        return Err(ClientError::Compression(
            "compressed response has trailing bytes".to_string(),
        ));
    }
    String::from_utf8(output).map_err(|error| ClientError::Compression(error.to_string()))
}

#[derive(Debug)]
pub struct BytePageAssembler {
    total: u8,
    received: u8,
    data: Vec<u8>,
}

impl BytePageAssembler {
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
            data: Vec::new(),
        })
    }

    pub fn push(&mut self, page: u8, chunk: &[u8]) -> Result<(), ClientError> {
        if self.received >= self.total || page != self.received + 1 {
            return Err(ClientError::PageOrder {
                page,
                pages: self.total,
            });
        }
        self.data.extend_from_slice(chunk);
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

    pub fn into_data(self) -> Vec<u8> {
        self.data
    }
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
    BoardsAdd {
        name: String,
        address: String,
    },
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
            "usage: zatboard boards add --board NAME --address UA | list | use NAME".to_string(),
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
        "add" => {
            let args = ParsedArgs::parse(&rest[1..], &[("--board", true), ("--address", true)])?;
            Ok(CliCommand::BoardsAdd {
                name: required_board(&args)?,
                address: required_value(&args, "--address")?,
            })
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
    let (positional_card, flags) = split_join_card(rest)?;
    let args = ParsedArgs::parse(
        &flags,
        &[
            ("--board", true),
            ("--address", true),
            ("--invite", true),
            ("--name", true),
            ("--card", true),
        ],
    )?;
    let flag_card = args.value("--card").map(str::to_string);
    let card_uri = match (positional_card, flag_card) {
        (Some(_), Some(_)) => {
            return Err(ClientError::Message(
                "pass the board card once, as an argument or with --card".to_string(),
            ))
        }
        (Some(uri), None) | (None, Some(uri)) => Some(uri),
        (None, None) => None,
    };
    let card = card_uri.map(|uri| parse_board_card(&uri)).transpose()?;
    let board = match args.value("--board") {
        Some(name) => {
            validate_board_name(name)?;
            name.to_string()
        }
        None => card
            .as_ref()
            .map(|card| card.name.clone())
            .ok_or_else(|| ClientError::Missing("--board or a board card".to_string()))?,
    };
    let address = match args.value("--address") {
        Some(value) => non_empty_arg("--address", value)?,
        None => card
            .as_ref()
            .map(|card| card.address.clone())
            .ok_or_else(|| ClientError::Missing("--address or a board card".to_string()))?,
    };
    let invite = match args.value("--invite") {
        Some(value) => non_empty_arg("--invite", value)?,
        None => card
            .as_ref()
            .and_then(|card| card.invite.clone())
            .ok_or_else(|| {
                ClientError::Missing("--invite or an invite in the board card".to_string())
            })?,
    };
    Ok(CliCommand::Join {
        board,
        address,
        invite,
        name: required_value(&args, "--name")?,
    })
}

fn split_join_card(rest: &[String]) -> Result<(Option<String>, Vec<String>), ClientError> {
    let value_flags = ["--board", "--address", "--invite", "--name", "--card"];
    let mut card = None;
    let mut flags = Vec::new();
    let mut index = 0;
    while index < rest.len() {
        let token = &rest[index];
        if token.starts_with("--") {
            flags.push(token.clone());
            if value_flags.contains(&token.as_str()) {
                let value = rest
                    .get(index + 1)
                    .ok_or_else(|| ClientError::Message(format!("missing value for {token}")))?;
                flags.push(value.clone());
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if card.is_some() {
            return Err(ClientError::Message(format!(
                "unexpected argument after the board card: {token}"
            )));
        }
        card = Some(token.clone());
        index += 1;
    }
    Ok((card, flags))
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
    let mut file = open_private(path)?;
    file.write_all(contents.as_bytes())
        .map_err(|error| ClientError::Write(format!("{}: {error}", path.display())))?;
    secure_file(path)
}

#[cfg(unix)]
fn open_private(path: &Path) -> Result<fs::File, ClientError> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(file) => Ok(file),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|error| {
                ClientError::Permissions(format!("{}: {error}", path.display()))
            })?;
            fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(path)
                .map_err(|error| ClientError::Write(format!("{}: {error}", path.display())))
        }
        Err(error) => Err(ClientError::Write(format!("{}: {error}", path.display()))),
    }
}

#[cfg(not(unix))]
fn open_private(path: &Path) -> Result<fs::File, ClientError> {
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .map_err(|error| ClientError::Write(format!("{}: {error}", path.display())))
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
    #[error("invalid board card: {0}")]
    BoardCard(String),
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
    #[error("compression failed: {0}")]
    Compression(String),
    #[error("error {code}: {message}")]
    Remote { code: String, message: String },
    #[error("the coordinator did not reply within {seconds}s; if the session expired, run zatboard login --board {board}")]
    Timeout { seconds: u64, board: String },
    #[error("page {page} of {pages} arrived out of order")]
    PageOrder { page: u8, pages: u8 },
    #[error("unexpected response: {0}")]
    Unexpected(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{BatchItem, FakeTransport, InboundMemo, TxId};
    use tempfile::tempdir;

    const ADDRESS: &str = "utest10c5kutapazdnf8ztl3pu43nkfsjx89fy3uuff8tsmxm6s86j37pe7uz94z5jhkl49pqe8yz75rlsaygexk6jpaxwx0esjr8wm5ut7d5s";

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn deflate(data: &[u8]) -> Vec<u8> {
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::new(6));
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn high_entropy(length: usize) -> String {
        let mut seed = 11u32;
        (0..length)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                char::from(b'!' + (seed % 94) as u8)
            })
            .collect()
    }

    #[test]
    fn parses_every_command() {
        let card =
            format!("zatboard://join?name=My%20Board&address={ADDRESS}&v=1&invite=ABCDEFGHJK");
        let card_without_invite = format!("zatboard://join?name=My%20Board&address={ADDRESS}&v=1");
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
                vec!["boards", "add", "--board", "work", "--address", ADDRESS],
                CliCommand::BoardsAdd {
                    name: "work".to_string(),
                    address: ADDRESS.to_string(),
                },
            ),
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
                vec!["join", card.as_str(), "--name", "alice"],
                CliCommand::Join {
                    board: "My Board".to_string(),
                    address: ADDRESS.to_string(),
                    invite: "ABCDEFGHJK".to_string(),
                    name: "alice".to_string(),
                },
            ),
            (
                vec![
                    "join",
                    "--card",
                    card_without_invite.as_str(),
                    "--invite",
                    "ABCDEFGHJK",
                    "--name",
                    "alice",
                ],
                CliCommand::Join {
                    board: "My Board".to_string(),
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
            vec!["boards", "add", "--board", "work"],
            vec!["boards", "add", "--address", "u1example"],
            vec!["boards", "add", "--board", "a/b", "--address", "u1example"],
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
    fn parses_board_cards_and_rejects_bad_ones() {
        let card = parse_board_card(&format!(
            "zatboard://join?name=My%20Board&address={ADDRESS}&v=1&invite=ABCD-EFGH-JK"
        ))
        .unwrap();
        assert_eq!(
            card,
            BoardCard {
                name: "My Board".to_string(),
                address: ADDRESS.to_string(),
                invite: Some("ABCD-EFGH-JK".to_string()),
                version: 1,
            }
        );

        let decoded = parse_board_card(&format!(
            "zatboard://join?name=Zat%2DBoard&address={ADDRESS}&v=1"
        ))
        .unwrap();
        assert_eq!(decoded.name, "Zat-Board");
        assert_eq!(decoded.invite, None);

        for uri in [
            format!("https://join?name=a&address={ADDRESS}&v=1"),
            format!("zatboard://join?name=a&address={ADDRESS}"),
            format!("zatboard://join?name=a&address={ADDRESS}&v=2"),
            format!("zatboard://join?name=a&address={ADDRESS}&v=x"),
            format!("zatboard://join?name=a&address={ADDRESS}&v=1&v=1"),
            format!("zatboard://join?name=a&address={ADDRESS}&v=1&extra=x"),
            format!("zatboard://join?name=a%zz&address={ADDRESS}&v=1"),
            format!("zatboard://join?name=a/b&address={ADDRESS}&v=1"),
            format!("zatboard://join?address={ADDRESS}&v=1"),
            "zatboard://join?name=a&v=1".to_string(),
        ] {
            assert!(parse_board_card(&uri).is_err(), "{uri}");
        }

        let uri = format!("zatboard://join?name=My%20Board&address={ADDRESS}&v=1");
        assert!(parse_command(&args(&[
            "join",
            &uri,
            "--invite",
            "ABCDEFGHJK",
            "--name",
            "alice"
        ]))
        .is_ok());
        assert!(parse_command(&args(&["join", &uri, "--name", "alice"])).is_err());
        assert!(parse_command(&args(&[
            "join",
            &uri,
            "--card",
            &uri,
            "--invite",
            "ABCDEFGHJK",
            "--name",
            "alice"
        ]))
        .is_err());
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
            reply: Some(ADDRESS.to_string()),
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

        let added = BoardConfig {
            name: "draft".to_string(),
            address: ADDRESS.to_string(),
            reply: None,
            token: None,
            protocol: PROTOCOL_VERSION,
        };
        let added_path = dir.path().join("boards").join("draft.conf");
        added.save(&added_path).unwrap();
        assert_eq!(BoardConfig::load(&added_path).unwrap(), added);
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
            reply: Some(ADDRESS.to_string()),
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

    #[test]
    fn inflate_rejects_bombs_truncation_trailing_bytes_empty_and_invalid_utf8() {
        let big = deflate(&vec![b'a'; MAX_DECOMPRESSED_BYTES + 1]);
        assert!(matches!(inflate(&big), Err(ClientError::Compression(_))));

        let stream = deflate(b"hello");
        assert_eq!(inflate(&stream).unwrap(), "hello");
        assert!(matches!(
            inflate(&stream[..stream.len() - 1]),
            Err(ClientError::Compression(_))
        ));

        let mut trailing = stream.clone();
        trailing.push(0);
        assert!(matches!(
            inflate(&trailing),
            Err(ClientError::Compression(_))
        ));

        assert!(matches!(inflate(&[]), Err(ClientError::Compression(_))));

        let invalid = deflate(&[0xff, 0xfe]);
        assert!(matches!(
            inflate(&invalid),
            Err(ClientError::Compression(_))
        ));
    }

    #[derive(Debug)]
    struct CardServer {
        transport: FakeTransport,
        pages: tokio::sync::Mutex<BTreeMap<[u8; 16], Vec<String>>>,
        refuse_pages: bool,
        prefetch: bool,
        bad_total: bool,
        duplicate: bool,
        long: bool,
        compressed: bool,
        mixed: bool,
    }

    impl CardServer {
        fn new() -> Self {
            Self {
                transport: FakeTransport::new(ADDRESS),
                pages: tokio::sync::Mutex::new(BTreeMap::new()),
                refuse_pages: false,
                prefetch: false,
                bad_total: false,
                duplicate: false,
                long: false,
                compressed: false,
                mixed: false,
            }
        }

        fn refusing() -> Self {
            Self {
                refuse_pages: true,
                ..Self::new()
            }
        }

        fn prefetching() -> Self {
            Self {
                prefetch: true,
                ..Self::new()
            }
        }

        fn mismatched() -> Self {
            Self {
                prefetch: true,
                bad_total: true,
                ..Self::new()
            }
        }

        fn duplicating() -> Self {
            Self {
                prefetch: true,
                duplicate: true,
                ..Self::new()
            }
        }

        fn long() -> Self {
            Self {
                prefetch: true,
                long: true,
                ..Self::new()
            }
        }

        fn compressed() -> Self {
            Self {
                prefetch: true,
                compressed: true,
                ..Self::new()
            }
        }

        fn mixed() -> Self {
            Self {
                prefetch: true,
                compressed: true,
                mixed: true,
                ..Self::new()
            }
        }

        async fn deliver_compressed(&self, id: [u8; 16]) {
            let text = high_entropy(3_000);
            let compressed = deflate(text.as_bytes());
            let chunks: Vec<&[u8]> = compressed.chunks(342).collect();
            let pages = chunks.len() as u8;
            for (index, chunk) in chunks.iter().enumerate() {
                let page = index as u8 + 1;
                let response = if self.mixed && page == 2 {
                    Response::Ok {
                        data: "raw".to_string(),
                    }
                } else {
                    Response::Compressed {
                        data: chunk.to_vec(),
                    }
                };
                let body = Body::Response(response).encode().unwrap();
                let envelope = Envelope {
                    kind: Kind::Response,
                    flags: Flags::new(0).with(Flags::LAST_PAGE, page == pages),
                    id,
                    token: [0u8; 16],
                    page,
                    pages,
                    body,
                };
                self.transport
                    .push_inbound(InboundMemo {
                        txid: format!("compressed-{page}"),
                        memo_key: [page; 32],
                        height: 1,
                        block_hash: [0u8; 32],
                        text: envelope.encode().unwrap(),
                    })
                    .await;
            }
        }

        async fn respond(&self, memo: &[u8]) {
            let Ok(text) = std::str::from_utf8(memo) else {
                return;
            };
            let Ok(envelope) = Envelope::decode(text) else {
                return;
            };
            if let Some(chunks) = self.pages.lock().await.get(&envelope.id).cloned() {
                self.deliver(envelope.id, 1, &chunks).await;
                return;
            }
            let Ok(Body::Command(command)) = Body::decode(&envelope.body) else {
                return;
            };
            match command {
                Command::History { .. } => {
                    if self.compressed {
                        self.deliver_compressed(envelope.id).await;
                        return;
                    }
                    let chunks = if self.long {
                        (0..16)
                            .map(|page| format!("{page:02}{}", "x".repeat(338)))
                            .collect::<Vec<_>>()
                    } else {
                        vec!["a".repeat(340), "b".repeat(340), "c".to_string()]
                    };
                    self.pages.lock().await.insert(envelope.id, chunks.clone());
                    if self.prefetch {
                        for page in 1..=chunks.len() as u8 {
                            self.deliver(envelope.id, page, &chunks).await;
                            if self.duplicate && page == 2 {
                                self.deliver(envelope.id, page, &chunks).await;
                            }
                        }
                    } else {
                        self.deliver(envelope.id, 1, &chunks).await;
                    }
                }
                Command::Page { request_id, page } => {
                    if self.refuse_pages {
                        self.deliver_error(envelope.id).await;
                        return;
                    }
                    let chunks = self.pages.lock().await.get(&request_id).cloned();
                    if let Some(chunks) = chunks {
                        self.deliver(request_id, page, &chunks).await;
                    }
                }
                _ => {}
            }
        }

        async fn deliver_error(&self, id: [u8; 16]) {
            let body = Body::Response(Response::Err {
                code: ErrorCode::Invalid,
                message: "invalid page".to_string(),
            })
            .encode()
            .unwrap();
            let envelope = Envelope {
                kind: Kind::Response,
                flags: Flags::new(0).with(Flags::LAST_PAGE, true),
                id,
                token: [0u8; 16],
                page: 1,
                pages: 1,
                body,
            };
            self.transport
                .push_inbound(InboundMemo {
                    txid: "reply-error".to_string(),
                    memo_key: [0; 32],
                    height: 1,
                    block_hash: [0; 32],
                    text: envelope.encode().unwrap(),
                })
                .await;
        }

        async fn deliver(&self, id: [u8; 16], page: u8, chunks: &[String]) {
            let mut pages = chunks.len() as u8;
            if self.bad_total && page == 2 {
                pages += 1;
            }
            let body = Body::Response(Response::Ok {
                data: chunks[page as usize - 1].clone(),
            })
            .encode()
            .unwrap();
            let envelope = Envelope {
                kind: Kind::Response,
                flags: Flags::new(0).with(Flags::LAST_PAGE, page == pages),
                id,
                token: [0u8; 16],
                page,
                pages,
                body,
            };
            self.transport
                .push_inbound(InboundMemo {
                    txid: format!("reply-{page}"),
                    memo_key: [page; 32],
                    height: 1,
                    block_hash: [0u8; 32],
                    text: envelope.encode().unwrap(),
                })
                .await;
        }
    }

    #[async_trait::async_trait]
    impl MemoTransport for CardServer {
        async fn own_address(&self) -> Result<String, TransportError> {
            self.transport.own_address().await
        }

        async fn balance_zat(&self) -> Result<u64, TransportError> {
            self.transport.balance_zat().await
        }

        async fn synced_height(&self) -> Result<u32, TransportError> {
            self.transport.synced_height().await
        }

        async fn block_hash(&self, height: u32) -> Result<[u8; 32], TransportError> {
            self.transport.block_hash(height).await
        }

        async fn sync(&self) -> Result<(), TransportError> {
            self.transport.sync().await
        }

        async fn received_since(&self, height: u32) -> Result<Vec<InboundMemo>, TransportError> {
            self.transport.received_since(height).await
        }

        async fn send(&self, to: &str, memo: &[u8]) -> Result<TxId, TransportError> {
            let txid = self.transport.send(to, memo).await?;
            self.respond(memo).await;
            Ok(txid)
        }

        async fn send_many(&self, items: &[BatchItem]) -> Result<TxId, TransportError> {
            let mut last = None;
            for item in items {
                last = Some(self.send(&item.to, &item.memo).await?);
            }
            last.ok_or_else(|| TransportError::Request("empty batch".to_string()))
        }
    }

    #[tokio::test]
    async fn a_refused_page_fetch_returns_the_remote_error() {
        let server = CardServer::refusing();
        let board = BoardConfig {
            name: "work".to_string(),
            address: ADDRESS.to_string(),
            reply: Some(ADDRESS.to_string()),
            token: Some([7; 16]),
            protocol: PROTOCOL_VERSION,
        };
        let error = tokio::time::timeout(
            Duration::from_secs(2),
            execute_command(
                &server,
                &board,
                Command::History {
                    path: "/board".to_string(),
                    limit: 5,
                    before: None,
                },
            ),
        )
        .await
        .expect("the client sees the refusal")
        .unwrap_err();
        assert!(
            matches!(error, ClientError::Remote { ref message, .. } if message == "invalid page")
        );
    }

    #[tokio::test]
    async fn prefetched_pages_are_used_without_a_page_fetch() {
        let server = CardServer::prefetching();
        let board = BoardConfig {
            name: "work".to_string(),
            address: ADDRESS.to_string(),
            reply: Some(ADDRESS.to_string()),
            token: Some([7; 16]),
            protocol: PROTOCOL_VERSION,
        };
        let response = tokio::time::timeout(
            Duration::from_secs(2),
            execute_command(
                &server,
                &board,
                Command::History {
                    path: "/board".to_string(),
                    limit: 5,
                    before: None,
                },
            ),
        )
        .await
        .expect("the client assembles prefetched pages")
        .unwrap();
        let Response::Ok { data } = response else {
            panic!("expected ok response");
        };
        assert_eq!(data, format!("{}{}c", "a".repeat(340), "b".repeat(340)));
        assert_eq!(server.transport.sent().await.len(), 1);
    }

    #[tokio::test]
    async fn a_page_with_a_mismatched_total_is_rejected() {
        let server = CardServer::mismatched();
        let board = BoardConfig {
            name: "work".to_string(),
            address: ADDRESS.to_string(),
            reply: Some(ADDRESS.to_string()),
            token: Some([7; 16]),
            protocol: PROTOCOL_VERSION,
        };
        let error = tokio::time::timeout(
            Duration::from_secs(2),
            execute_command(
                &server,
                &board,
                Command::History {
                    path: "/board".to_string(),
                    limit: 5,
                    before: None,
                },
            ),
        )
        .await
        .expect("the client sees the bad total")
        .unwrap_err();
        assert!(matches!(error, ClientError::Unexpected(_)));
    }

    #[tokio::test]
    async fn a_duplicate_page_memo_is_assembled_once() {
        let server = CardServer::duplicating();
        let board = BoardConfig {
            name: "work".to_string(),
            address: ADDRESS.to_string(),
            reply: Some(ADDRESS.to_string()),
            token: Some([7; 16]),
            protocol: PROTOCOL_VERSION,
        };
        let response = execute_command(
            &server,
            &board,
            Command::History {
                path: "/board".to_string(),
                limit: 5,
                before: None,
            },
        )
        .await
        .unwrap();
        let Response::Ok { data } = response else {
            panic!("expected ok response");
        };
        assert_eq!(data, format!("{}{}c", "a".repeat(340), "b".repeat(340)));
        assert_eq!(server.transport.sent().await.len(), 1);
    }

    #[tokio::test]
    async fn a_sixteen_page_response_assembles_without_fetches() {
        let server = CardServer::long();
        let board = BoardConfig {
            name: "work".to_string(),
            address: ADDRESS.to_string(),
            reply: Some(ADDRESS.to_string()),
            token: Some([7; 16]),
            protocol: PROTOCOL_VERSION,
        };
        let response = execute_command(
            &server,
            &board,
            Command::History {
                path: "/board".to_string(),
                limit: 5,
                before: None,
            },
        )
        .await
        .unwrap();
        let Response::Ok { data } = response else {
            panic!("expected ok response");
        };
        assert_eq!(data.len(), 16 * 340);
        assert_eq!(server.transport.sent().await.len(), 1);
    }

    #[tokio::test]
    async fn a_compressed_multi_page_response_is_inflated() {
        let server = CardServer::compressed();
        let board = BoardConfig {
            name: "work".to_string(),
            address: ADDRESS.to_string(),
            reply: Some(ADDRESS.to_string()),
            token: Some([7; 16]),
            protocol: PROTOCOL_VERSION,
        };
        let response = execute_command(
            &server,
            &board,
            Command::History {
                path: "/board".to_string(),
                limit: 5,
                before: None,
            },
        )
        .await
        .unwrap();
        let Response::Ok { data } = response else {
            panic!("expected ok response");
        };
        assert_eq!(data, high_entropy(3_000));
        assert_eq!(server.transport.sent().await.len(), 1);
    }

    #[test]
    fn a_raw_stream_rejects_a_later_compressed_page() {
        let mut stream = PageStream::Raw(PageAssembler::new(2).unwrap());
        stream
            .push(
                1,
                Response::Ok {
                    data: "a".to_string(),
                },
            )
            .unwrap();
        let error = stream
            .push(2, Response::Compressed { data: vec![1, 2] })
            .unwrap_err();
        assert!(matches!(error, ClientError::Compression(_)));
    }

    #[tokio::test]
    async fn a_mixed_encoding_response_is_rejected() {
        let server = CardServer::mixed();
        let board = BoardConfig {
            name: "work".to_string(),
            address: ADDRESS.to_string(),
            reply: Some(ADDRESS.to_string()),
            token: Some([7; 16]),
            protocol: PROTOCOL_VERSION,
        };
        let error = execute_command(
            &server,
            &board,
            Command::History {
                path: "/board".to_string(),
                limit: 5,
                before: None,
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(error, ClientError::Compression(_)));
    }

    #[tokio::test]
    async fn fetches_missing_pages_with_fresh_envelope_ids() {
        let server = CardServer::new();
        let board = BoardConfig {
            name: "work".to_string(),
            address: ADDRESS.to_string(),
            reply: Some(ADDRESS.to_string()),
            token: Some([7; 16]),
            protocol: PROTOCOL_VERSION,
        };
        let response = tokio::time::timeout(
            Duration::from_secs(2),
            execute_command(
                &server,
                &board,
                Command::History {
                    path: "/board".to_string(),
                    limit: 5,
                    before: None,
                },
            ),
        )
        .await
        .expect("the client fetches every page")
        .unwrap();
        let Response::Ok { data } = response else {
            panic!("expected ok response");
        };
        assert_eq!(data, format!("{}{}c", "a".repeat(340), "b".repeat(340)));

        let sent = server.transport.sent().await;
        assert_eq!(sent.len(), 3);
        let decode = |memo: &[u8]| Envelope::decode(std::str::from_utf8(memo).unwrap()).unwrap();
        let request = decode(&sent[0].memo);
        let first_fetch = decode(&sent[1].memo);
        let second_fetch = decode(&sent[2].memo);
        assert_ne!(first_fetch.id, request.id);
        assert_ne!(second_fetch.id, request.id);
        assert_ne!(first_fetch.id, second_fetch.id);
        for (envelope, page) in [(first_fetch, 2u8), (second_fetch, 3u8)] {
            assert_eq!(
                Body::decode(&envelope.body).unwrap(),
                Body::Command(Command::Page {
                    request_id: request.id,
                    page,
                })
            );
        }
    }
}
