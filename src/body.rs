const TAG_REGISTER: u8 = 1;
const TAG_AUTH_REQUEST: u8 = 2;
const TAG_AUTH: u8 = 3;
const TAG_COMMAND: u8 = 4;
const TAG_RESPONSE: u8 = 5;

const STATUS_OK: u8 = 0;
const STATUS_ERR: u8 = 1;
const STATUS_CHALLENGE: u8 = 2;
const STATUS_TOKEN: u8 = 3;
const STATUS_COMPRESSED: u8 = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    Register {
        reply: String,
        name: String,
        invite: String,
    },
    AuthRequest {
        reply: String,
    },
    Auth {
        challenge: [u8; 16],
    },
    Command(Command),
    Response(Response),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Ls {
        path: String,
    },
    Cat {
        path: String,
    },
    Mkdir {
        path: String,
    },
    Write {
        path: String,
        data: String,
        force: bool,
    },
    Rm {
        path: String,
    },
    Chat {
        path: String,
        text: String,
    },
    History {
        path: String,
        limit: u8,
        before: Option<i64>,
    },
    Chmod {
        path: String,
        mode: Mode,
    },
    Grant {
        path: String,
        user_id: i64,
        perm: Perm,
    },
    Revoke {
        path: String,
        user_id: i64,
        perm: Perm,
    },
    Page {
        request_id: [u8; 16],
        page: u8,
    },
    Whoami,
    Logout,
    Caps {
        bits: u8,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    Private = 1,
    MembersRead = 2,
    MembersWrite = 3,
}

impl TryFrom<u8> for Mode {
    type Error = BodyError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Private),
            2 => Ok(Self::MembersRead),
            3 => Ok(Self::MembersWrite),
            other => Err(BodyError::InvalidMode(other)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Perm {
    Read = 1,
    Write = 2,
}

impl TryFrom<u8> for Perm {
    type Error = BodyError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Read),
            2 => Ok(Self::Write),
            other => Err(BodyError::InvalidPerm(other)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ErrorCode {
    Auth = 1,
    Acl = 2,
    NotFound = 3,
    Invalid = 4,
    Rate = 5,
    Busy = 6,
    Internal = 7,
}

impl TryFrom<u8> for ErrorCode {
    type Error = BodyError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Auth),
            2 => Ok(Self::Acl),
            3 => Ok(Self::NotFound),
            4 => Ok(Self::Invalid),
            5 => Ok(Self::Rate),
            6 => Ok(Self::Busy),
            7 => Ok(Self::Internal),
            other => Err(BodyError::InvalidErrorCode(other)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Response {
    Ok { data: String },
    Err { code: ErrorCode, message: String },
    Challenge { value: [u8; 16] },
    Token { value: [u8; 16] },
    Compressed { data: Vec<u8> },
}

impl Body {
    pub fn encode(&self) -> Result<Vec<u8>, BodyError> {
        let mut writer = Writer::default();
        match self {
            Body::Register {
                reply,
                name,
                invite,
            } => {
                writer.put_u8(TAG_REGISTER);
                writer.put_string(reply)?;
                writer.put_string(name)?;
                writer.put_string(invite)?;
            }
            Body::AuthRequest { reply } => {
                writer.put_u8(TAG_AUTH_REQUEST);
                writer.put_string(reply)?;
            }
            Body::Auth { challenge } => {
                writer.put_u8(TAG_AUTH);
                writer.put_array(challenge);
            }
            Body::Command(command) => {
                writer.put_u8(TAG_COMMAND);
                command.encode(&mut writer)?;
            }
            Body::Response(response) => {
                writer.put_u8(TAG_RESPONSE);
                response.encode(&mut writer)?;
            }
        }
        Ok(writer.buffer)
    }

    pub fn decode(input: &[u8]) -> Result<Body, BodyError> {
        let mut reader = Reader::new(input);
        let body = match reader.take_u8()? {
            TAG_REGISTER => {
                let reply = reader.take_string()?;
                let name = reader.take_string()?;
                let invite = reader.take_string()?;
                Body::Register {
                    reply,
                    name,
                    invite,
                }
            }
            TAG_AUTH_REQUEST => {
                let reply = reader.take_string()?;
                Body::AuthRequest { reply }
            }
            TAG_AUTH => Body::Auth {
                challenge: reader.take_array()?,
            },
            TAG_COMMAND => Body::Command(Command::decode(&mut reader)?),
            TAG_RESPONSE => Body::Response(Response::decode(&mut reader)?),
            other => return Err(BodyError::UnknownTag(other)),
        };
        reader.finish()?;
        Ok(body)
    }
}

impl Command {
    fn encode(&self, writer: &mut Writer) -> Result<(), BodyError> {
        match self {
            Command::Ls { path } => {
                writer.put_u8(1);
                writer.put_string(path)?;
            }
            Command::Cat { path } => {
                writer.put_u8(2);
                writer.put_string(path)?;
            }
            Command::Mkdir { path } => {
                writer.put_u8(3);
                writer.put_string(path)?;
            }
            Command::Write { path, data, force } => {
                writer.put_u8(4);
                writer.put_string(path)?;
                writer.put_string(data)?;
                writer.put_u8(u8::from(*force));
            }
            Command::Rm { path } => {
                writer.put_u8(5);
                writer.put_string(path)?;
            }
            Command::Chat { path, text } => {
                writer.put_u8(6);
                writer.put_string(path)?;
                writer.put_string(text)?;
            }
            Command::History {
                path,
                limit,
                before,
            } => {
                writer.put_u8(7);
                writer.put_string(path)?;
                writer.put_u8(*limit);
                match before {
                    Some(value) => {
                        writer.put_u8(1);
                        writer.put_i64(*value);
                    }
                    None => writer.put_u8(0),
                }
            }
            Command::Chmod { path, mode } => {
                writer.put_u8(8);
                writer.put_string(path)?;
                writer.put_u8(*mode as u8);
            }
            Command::Grant {
                path,
                user_id,
                perm,
            } => {
                writer.put_u8(9);
                writer.put_string(path)?;
                writer.put_i64(*user_id);
                writer.put_u8(*perm as u8);
            }
            Command::Revoke {
                path,
                user_id,
                perm,
            } => {
                writer.put_u8(10);
                writer.put_string(path)?;
                writer.put_i64(*user_id);
                writer.put_u8(*perm as u8);
            }
            Command::Page { request_id, page } => {
                if *page == 0 {
                    return Err(BodyError::InvalidPage(*page));
                }
                writer.put_u8(11);
                writer.put_array(request_id);
                writer.put_u8(*page);
            }
            Command::Whoami => writer.put_u8(12),
            Command::Logout => writer.put_u8(13),
            Command::Caps { bits } => {
                writer.put_u8(14);
                writer.put_u8(*bits);
            }
        }
        Ok(())
    }

    fn decode(reader: &mut Reader<'_>) -> Result<Self, BodyError> {
        match reader.take_u8()? {
            1 => Ok(Command::Ls {
                path: reader.take_string()?,
            }),
            2 => Ok(Command::Cat {
                path: reader.take_string()?,
            }),
            3 => Ok(Command::Mkdir {
                path: reader.take_string()?,
            }),
            4 => {
                let path = reader.take_string()?;
                let data = reader.take_string()?;
                let force = match reader.take_u8()? {
                    0 => false,
                    1 => true,
                    other => return Err(BodyError::InvalidBool(other)),
                };
                Ok(Command::Write { path, data, force })
            }
            5 => Ok(Command::Rm {
                path: reader.take_string()?,
            }),
            6 => {
                let path = reader.take_string()?;
                let text = reader.take_string()?;
                Ok(Command::Chat { path, text })
            }
            7 => {
                let path = reader.take_string()?;
                let limit = reader.take_u8()?;
                let before = match reader.take_u8()? {
                    0 => None,
                    1 => Some(reader.take_i64()?),
                    other => return Err(BodyError::InvalidOption(other)),
                };
                Ok(Command::History {
                    path,
                    limit,
                    before,
                })
            }
            8 => {
                let path = reader.take_string()?;
                let mode = Mode::try_from(reader.take_u8()?)?;
                Ok(Command::Chmod { path, mode })
            }
            9 => {
                let path = reader.take_string()?;
                let user_id = reader.take_i64()?;
                let perm = Perm::try_from(reader.take_u8()?)?;
                Ok(Command::Grant {
                    path,
                    user_id,
                    perm,
                })
            }
            10 => {
                let path = reader.take_string()?;
                let user_id = reader.take_i64()?;
                let perm = Perm::try_from(reader.take_u8()?)?;
                Ok(Command::Revoke {
                    path,
                    user_id,
                    perm,
                })
            }
            11 => {
                let request_id = reader.take_array()?;
                let page = reader.take_u8()?;
                if page == 0 {
                    return Err(BodyError::InvalidPage(page));
                }
                Ok(Command::Page { request_id, page })
            }
            12 => Ok(Command::Whoami),
            13 => Ok(Command::Logout),
            14 => Ok(Command::Caps {
                bits: reader.take_u8()?,
            }),
            other => Err(BodyError::UnknownCommand(other)),
        }
    }
}

impl Response {
    fn encode(&self, writer: &mut Writer) -> Result<(), BodyError> {
        match self {
            Response::Ok { data } => {
                writer.put_u8(STATUS_OK);
                writer.put_string(data)?;
            }
            Response::Err { code, message } => {
                writer.put_u8(STATUS_ERR);
                writer.put_u8(*code as u8);
                writer.put_string(message)?;
            }
            Response::Challenge { value } => {
                writer.put_u8(STATUS_CHALLENGE);
                writer.put_array(value);
            }
            Response::Token { value } => {
                writer.put_u8(STATUS_TOKEN);
                writer.put_array(value);
            }
            Response::Compressed { data } => {
                writer.put_u8(STATUS_COMPRESSED);
                writer.put_bytes(data)?;
            }
        }
        Ok(())
    }

    fn decode(reader: &mut Reader<'_>) -> Result<Self, BodyError> {
        match reader.take_u8()? {
            STATUS_OK => Ok(Response::Ok {
                data: reader.take_string()?,
            }),
            STATUS_ERR => {
                let code = ErrorCode::try_from(reader.take_u8()?)?;
                let message = reader.take_string()?;
                Ok(Response::Err { code, message })
            }
            STATUS_CHALLENGE => Ok(Response::Challenge {
                value: reader.take_array()?,
            }),
            STATUS_TOKEN => Ok(Response::Token {
                value: reader.take_array()?,
            }),
            STATUS_COMPRESSED => Ok(Response::Compressed {
                data: reader.take_bytes()?,
            }),
            other => Err(BodyError::InvalidStatus(other)),
        }
    }
}

#[derive(Default)]
struct Writer {
    buffer: Vec<u8>,
}

impl Writer {
    fn put_u8(&mut self, value: u8) {
        self.buffer.push(value);
    }

    fn put_u16(&mut self, value: u16) {
        self.buffer.extend_from_slice(&value.to_be_bytes());
    }

    fn put_i64(&mut self, value: i64) {
        self.buffer.extend_from_slice(&value.to_be_bytes());
    }

    fn put_array(&mut self, value: &[u8; 16]) {
        self.buffer.extend_from_slice(value);
    }

    fn put_string(&mut self, value: &str) -> Result<(), BodyError> {
        let length = u16::try_from(value.len())
            .map_err(|_| BodyError::StringTooLong { len: value.len() })?;
        self.put_u16(length);
        self.buffer.extend_from_slice(value.as_bytes());
        Ok(())
    }

    fn put_bytes(&mut self, value: &[u8]) -> Result<(), BodyError> {
        let length = u16::try_from(value.len())
            .map_err(|_| BodyError::StringTooLong { len: value.len() })?;
        self.put_u16(length);
        self.buffer.extend_from_slice(value);
        Ok(())
    }
}

struct Reader<'a> {
    input: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self { input, position: 0 }
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8], BodyError> {
        let end = self
            .position
            .checked_add(length)
            .ok_or(BodyError::Truncated)?;
        let slice = self
            .input
            .get(self.position..end)
            .ok_or(BodyError::Truncated)?;
        self.position = end;
        Ok(slice)
    }

    fn take_u8(&mut self) -> Result<u8, BodyError> {
        let bytes: [u8; 1] = self.take(1)?.try_into().map_err(|_| BodyError::Truncated)?;
        Ok(bytes[0])
    }

    fn take_u16(&mut self) -> Result<u16, BodyError> {
        let bytes: [u8; 2] = self.take(2)?.try_into().map_err(|_| BodyError::Truncated)?;
        Ok(u16::from_be_bytes(bytes))
    }

    fn take_i64(&mut self) -> Result<i64, BodyError> {
        let bytes: [u8; 8] = self.take(8)?.try_into().map_err(|_| BodyError::Truncated)?;
        Ok(i64::from_be_bytes(bytes))
    }

    fn take_array(&mut self) -> Result<[u8; 16], BodyError> {
        self.take(16)?.try_into().map_err(|_| BodyError::Truncated)
    }

    fn take_string(&mut self) -> Result<String, BodyError> {
        let declared = usize::from(self.take_u16()?);
        let remaining = self.input.len() - self.position;
        if declared > remaining {
            return Err(BodyError::LengthExceedsInput {
                declared,
                remaining,
            });
        }
        let bytes = self.take(declared)?;
        let text = std::str::from_utf8(bytes).map_err(|_| BodyError::InvalidUtf8)?;
        Ok(text.to_owned())
    }

    fn take_bytes(&mut self) -> Result<Vec<u8>, BodyError> {
        let declared = usize::from(self.take_u16()?);
        let remaining = self.input.len() - self.position;
        if declared > remaining {
            return Err(BodyError::LengthExceedsInput {
                declared,
                remaining,
            });
        }
        Ok(self.take(declared)?.to_vec())
    }

    fn finish(self) -> Result<(), BodyError> {
        let remaining = self.input.len() - self.position;
        if remaining == 0 {
            Ok(())
        } else {
            Err(BodyError::TrailingBytes(remaining))
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum BodyError {
    #[error("body is truncated")]
    Truncated,
    #[error("body has {0} trailing bytes")]
    TrailingBytes(usize),
    #[error("unknown body tag {0}")]
    UnknownTag(u8),
    #[error("unknown command tag {0}")]
    UnknownCommand(u8),
    #[error("invalid mode {0}")]
    InvalidMode(u8),
    #[error("invalid permission {0}")]
    InvalidPerm(u8),
    #[error("invalid status {0}")]
    InvalidStatus(u8),
    #[error("invalid error code {0}")]
    InvalidErrorCode(u8),
    #[error("invalid boolean {0}")]
    InvalidBool(u8),
    #[error("invalid optional marker {0}")]
    InvalidOption(u8),
    #[error("invalid page {0}")]
    InvalidPage(u8),
    #[error("string is not valid UTF-8")]
    InvalidUtf8,
    #[error("declared length {declared} exceeds {remaining} remaining bytes")]
    LengthExceedsInput { declared: usize, remaining: usize },
    #[error("string is {len} bytes, maximum is 65535")]
    StringTooLong { len: usize },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bodies() -> Vec<Body> {
        vec![
            Body::Register {
                reply: "utest1example".to_string(),
                name: "alice".to_string(),
                invite: "ABCDEFGHJK".to_string(),
            },
            Body::AuthRequest {
                reply: "utest1example".to_string(),
            },
            Body::Auth { challenge: [3; 16] },
            Body::Command(Command::Ls {
                path: "/board".to_string(),
            }),
            Body::Command(Command::Cat {
                path: "/board/a.txt".to_string(),
            }),
            Body::Command(Command::Mkdir {
                path: "/board/docs".to_string(),
            }),
            Body::Command(Command::Write {
                path: "/board/a.txt".to_string(),
                data: "hello".to_string(),
                force: true,
            }),
            Body::Command(Command::Rm {
                path: "/board/a.txt".to_string(),
            }),
            Body::Command(Command::Chat {
                path: "/board".to_string(),
                text: "hi".to_string(),
            }),
            Body::Command(Command::History {
                path: "/board".to_string(),
                limit: 20,
                before: Some(i64::MIN),
            }),
            Body::Command(Command::History {
                path: "/board".to_string(),
                limit: 0,
                before: None,
            }),
            Body::Command(Command::Chmod {
                path: "/board".to_string(),
                mode: Mode::MembersWrite,
            }),
            Body::Command(Command::Grant {
                path: "/board".to_string(),
                user_id: i64::MAX,
                perm: Perm::Write,
            }),
            Body::Command(Command::Revoke {
                path: "/board".to_string(),
                user_id: -1,
                perm: Perm::Read,
            }),
            Body::Command(Command::Page {
                request_id: [9; 16],
                page: 255,
            }),
            Body::Command(Command::Whoami),
            Body::Command(Command::Logout),
            Body::Command(Command::Caps { bits: 1 }),
            Body::Response(Response::Ok {
                data: "done".to_string(),
            }),
            Body::Response(Response::Err {
                code: ErrorCode::Rate,
                message: "slow down".to_string(),
            }),
            Body::Response(Response::Challenge { value: [5; 16] }),
            Body::Response(Response::Token { value: [7; 16] }),
            Body::Response(Response::Compressed {
                data: vec![0xff, 0x00, 0x80, b'h'],
            }),
        ]
    }

    #[test]
    fn round_trips_every_body() {
        for body in bodies() {
            let encoded = body.encode().unwrap();
            assert_eq!(Body::decode(&encoded).unwrap(), body);
        }
    }

    #[test]
    fn compressed_response_round_trips_arbitrary_bytes() {
        let body = Body::Response(Response::Compressed {
            data: vec![0xff, 0x00, 0xfe, 0xc3, 0x28],
        });
        let encoded = body.encode().unwrap();
        assert_eq!(Body::decode(&encoded).unwrap(), body);
    }

    #[test]
    fn maximum_write_fits_the_body_budget() {
        let body = Body::Command(Command::Write {
            path: "a".repeat(96),
            data: "b".repeat(200),
            force: true,
        });
        assert_eq!(body.encode().unwrap().len(), 303);
    }

    #[test]
    fn rejects_zero_pages_and_oversized_strings() {
        let mut page = vec![TAG_COMMAND, 11];
        page.extend_from_slice(&[7; 16]);
        page.push(0);
        assert_eq!(Body::decode(&page), Err(BodyError::InvalidPage(0)));

        let oversized = Body::Command(Command::Ls {
            path: "a".repeat(65_536),
        });
        assert!(matches!(
            oversized.encode(),
            Err(BodyError::StringTooLong { .. })
        ));
    }

    #[test]
    fn never_panics_on_short_or_arbitrary_input() {
        for first in 0..=u8::MAX {
            assert!(Body::decode(&[first]).is_err());
        }
        for first in 1..=5u8 {
            for second in 0..=u8::MAX {
                for third in 0..=u8::MAX {
                    let _ = Body::decode(&[first, second, third]);
                }
            }
        }
    }

    #[test]
    fn rejects_every_truncation_of_a_valid_body() {
        for body in bodies() {
            let encoded = body.encode().unwrap();
            for length in 0..encoded.len() {
                assert!(Body::decode(&encoded[..length]).is_err());
            }
        }
    }

    #[test]
    fn rejects_unknown_tags_and_trailing_bytes() {
        assert_eq!(Body::decode(&[99]), Err(BodyError::UnknownTag(99)));
        assert_eq!(
            Body::decode(&[TAG_COMMAND, 99]),
            Err(BodyError::UnknownCommand(99))
        );
        let mut trailing = Body::Response(Response::Ok {
            data: String::new(),
        })
        .encode()
        .unwrap();
        trailing.push(0);
        assert_eq!(Body::decode(&trailing), Err(BodyError::TrailingBytes(1)));
    }

    #[test]
    fn rejects_invalid_utf8_and_oversized_lengths() {
        let invalid_utf8 = [TAG_AUTH_REQUEST, 0, 1, 0xFF];
        assert_eq!(Body::decode(&invalid_utf8), Err(BodyError::InvalidUtf8));
        let oversized = [TAG_AUTH_REQUEST, 0, 5, b'a'];
        assert_eq!(
            Body::decode(&oversized),
            Err(BodyError::LengthExceedsInput {
                declared: 5,
                remaining: 1
            })
        );
    }

    #[test]
    fn rejects_invalid_enum_values() {
        let mut chmod = vec![TAG_COMMAND, 8, 0, 1, b'/'];
        chmod.push(9);
        assert_eq!(Body::decode(&chmod), Err(BodyError::InvalidMode(9)));

        let mut grant = vec![TAG_COMMAND, 9, 0, 1, b'/'];
        grant.extend_from_slice(&[0; 8]);
        grant.push(3);
        assert_eq!(Body::decode(&grant), Err(BodyError::InvalidPerm(3)));

        let mut revoke = vec![TAG_COMMAND, 10, 0, 1, b'/'];
        revoke.extend_from_slice(&[0; 8]);
        revoke.push(0);
        assert_eq!(Body::decode(&revoke), Err(BodyError::InvalidPerm(0)));

        assert_eq!(
            Body::decode(&[TAG_RESPONSE, 6]),
            Err(BodyError::InvalidStatus(6))
        );

        assert_eq!(
            Body::decode(&[TAG_RESPONSE, STATUS_ERR, 8, 0, 0]),
            Err(BodyError::InvalidErrorCode(8))
        );

        assert_eq!(
            Body::decode(&[TAG_COMMAND, 4, 0, 0, 0, 0, 2]),
            Err(BodyError::InvalidBool(2))
        );

        assert_eq!(
            Body::decode(&[TAG_COMMAND, 7, 0, 0, 5, 2]),
            Err(BodyError::InvalidOption(2))
        );
    }
}
