use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;

pub const MAX_MEMO_BYTES: usize = 512;
pub const HEADER_LEN: usize = 38;
pub const MAX_RAW_BYTES: usize = 384;
pub const MAX_BODY_BYTES: usize = MAX_RAW_BYTES - HEADER_LEN;

const MAGIC: u8 = 0x5A;
const VERSION: u8 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Register = 1,
    AuthRequest = 2,
    Auth = 3,
    Command = 4,
    Response = 5,
}

impl TryFrom<u8> for Kind {
    type Error = EnvelopeError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Register),
            2 => Ok(Self::AuthRequest),
            3 => Ok(Self::Auth),
            4 => Ok(Self::Command),
            5 => Ok(Self::Response),
            other => Err(EnvelopeError::UnknownKind(other)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Flags(u8);

impl Flags {
    pub const LAST_PAGE: u8 = 1 << 0;
    pub const ERROR: u8 = 1 << 1;

    pub fn new(bits: u8) -> Self {
        Self(bits)
    }

    pub fn bits(self) -> u8 {
        self.0
    }

    pub fn with(self, flag: u8, enabled: bool) -> Self {
        if enabled {
            Self(self.0 | flag)
        } else {
            Self(self.0 & !flag)
        }
    }
}

const FLAG_MASK: u8 = Flags::LAST_PAGE | Flags::ERROR;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envelope {
    pub kind: Kind,
    pub flags: Flags,
    pub id: [u8; 16],
    pub token: [u8; 16],
    pub page: u8,
    pub pages: u8,
    pub body: Vec<u8>,
}

impl Envelope {
    pub fn encode(&self) -> Result<String, EnvelopeError> {
        if self.body.len() > MAX_BODY_BYTES {
            return Err(EnvelopeError::BodyTooLarge {
                len: self.body.len(),
                max: MAX_BODY_BYTES,
            });
        }
        validate_page(self.page, self.pages)?;

        let mut raw = Vec::with_capacity(HEADER_LEN + self.body.len());
        raw.push(MAGIC);
        raw.push(VERSION);
        raw.push(self.kind as u8);
        raw.push(self.flags.bits());
        raw.extend_from_slice(&self.id);
        raw.extend_from_slice(&self.token);
        raw.push(self.page);
        raw.push(self.pages);
        raw.extend_from_slice(&self.body);

        Ok(URL_SAFE_NO_PAD.encode(&raw))
    }

    pub fn decode(text: &str) -> Result<Self, EnvelopeError> {
        if text.len() > MAX_MEMO_BYTES {
            return Err(EnvelopeError::TooLong {
                len: text.len(),
                max: MAX_MEMO_BYTES,
            });
        }
        let raw = URL_SAFE_NO_PAD
            .decode(text.as_bytes())
            .map_err(|_| EnvelopeError::Base64)?;
        if raw.len() < HEADER_LEN {
            return Err(EnvelopeError::Truncated);
        }
        if raw[0] != MAGIC {
            return Err(EnvelopeError::BadMagic(raw[0]));
        }
        if raw[1] != VERSION {
            return Err(EnvelopeError::UnsupportedVersion(raw[1]));
        }
        let kind = Kind::try_from(raw[2])?;
        let flags = Flags::new(raw[3]);
        if flags.bits() & !FLAG_MASK != 0 {
            return Err(EnvelopeError::BadFlags(flags.bits()));
        }
        let mut id = [0u8; 16];
        id.copy_from_slice(&raw[4..20]);
        let mut token = [0u8; 16];
        token.copy_from_slice(&raw[20..36]);
        let page = raw[36];
        let pages = raw[37];
        validate_page(page, pages)?;
        Ok(Self {
            kind,
            flags,
            id,
            token,
            page,
            pages,
            body: raw[HEADER_LEN..].to_vec(),
        })
    }
}

fn validate_page(page: u8, pages: u8) -> Result<(), EnvelopeError> {
    if pages == 0 || page == 0 || page > pages {
        return Err(EnvelopeError::InvalidPage { page, pages });
    }
    Ok(())
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum EnvelopeError {
    #[error("memo is {len} bytes, maximum is {max}")]
    TooLong { len: usize, max: usize },
    #[error("body is {len} bytes, maximum is {max}")]
    BodyTooLarge { len: usize, max: usize },
    #[error("invalid base64")]
    Base64,
    #[error("memo is truncated")]
    Truncated,
    #[error("bad magic byte 0x{0:02x}")]
    BadMagic(u8),
    #[error("unsupported version {0}")]
    UnsupportedVersion(u8),
    #[error("unknown kind {0}")]
    UnknownKind(u8),
    #[error("undefined flag bits 0x{0:02x}")]
    BadFlags(u8),
    #[error("invalid page {page} of {pages}")]
    InvalidPage { page: u8, pages: u8 },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_frame(kind: u8, flags: u8, page: u8, pages: u8, body: &[u8]) -> Vec<u8> {
        let mut raw = vec![MAGIC, VERSION, kind, flags];
        raw.extend_from_slice(&[7u8; 16]);
        raw.extend_from_slice(&[9u8; 16]);
        raw.push(page);
        raw.push(pages);
        raw.extend_from_slice(body);
        raw
    }

    fn text(raw: &[u8]) -> String {
        URL_SAFE_NO_PAD.encode(raw)
    }

    fn envelope(body: Vec<u8>) -> Envelope {
        Envelope {
            kind: Kind::Command,
            flags: Flags::new(0),
            id: [1u8; 16],
            token: [2u8; 16],
            page: 1,
            pages: 1,
            body,
        }
    }

    #[test]
    fn round_trips_all_kinds() {
        for (index, kind) in [
            Kind::Register,
            Kind::AuthRequest,
            Kind::Auth,
            Kind::Command,
            Kind::Response,
        ]
        .into_iter()
        .enumerate()
        {
            let value = Envelope {
                kind,
                flags: Flags::new(0).with(Flags::LAST_PAGE, true),
                id: [index as u8; 16],
                token: [index as u8 + 1; 16],
                page: 1,
                pages: 1,
                body: vec![index as u8; 32],
            };
            let decoded = Envelope::decode(&value.encode().unwrap()).unwrap();
            assert_eq!(decoded, value);
        }
    }

    #[test]
    fn max_body_fits_in_one_memo() {
        let value = envelope(vec![0u8; MAX_BODY_BYTES]);
        let encoded = value.encode().unwrap();
        assert_eq!(encoded.len(), MAX_MEMO_BYTES);
        assert_eq!(Envelope::decode(&encoded).unwrap(), value);
    }

    #[test]
    fn body_over_limit_is_rejected() {
        let value = envelope(vec![0u8; MAX_BODY_BYTES + 1]);
        assert!(matches!(
            value.encode(),
            Err(EnvelopeError::BodyTooLarge { .. })
        ));
    }

    #[test]
    fn malformed_frames_are_rejected() {
        let oversize = "A".repeat(MAX_MEMO_BYTES + 1);
        assert!(matches!(
            Envelope::decode(&oversize),
            Err(EnvelopeError::TooLong { .. })
        ));
        assert!(matches!(
            Envelope::decode("!!!!"),
            Err(EnvelopeError::Base64)
        ));
        assert!(matches!(
            Envelope::decode(&text(&raw_frame(4, 0, 1, 1, b""))[..10]),
            Err(EnvelopeError::Truncated)
        ));

        let mut bad_magic = raw_frame(4, 0, 1, 1, b"");
        bad_magic[0] = 0;
        assert!(matches!(
            Envelope::decode(&text(&bad_magic)),
            Err(EnvelopeError::BadMagic(0))
        ));

        let mut bad_version = raw_frame(4, 0, 1, 1, b"");
        bad_version[1] = 99;
        assert!(matches!(
            Envelope::decode(&text(&bad_version)),
            Err(EnvelopeError::UnsupportedVersion(99))
        ));

        let bad_kind = raw_frame(99, 0, 1, 1, b"");
        assert!(matches!(
            Envelope::decode(&text(&bad_kind)),
            Err(EnvelopeError::UnknownKind(99))
        ));

        let zero_page = raw_frame(4, 0, 0, 1, b"");
        assert!(matches!(
            Envelope::decode(&text(&zero_page)),
            Err(EnvelopeError::InvalidPage { page: 0, pages: 1 })
        ));

        let page_past_end = raw_frame(4, 0, 2, 1, b"");
        assert!(matches!(
            Envelope::decode(&text(&page_past_end)),
            Err(EnvelopeError::InvalidPage { page: 2, pages: 1 })
        ));

        let no_pages = raw_frame(4, 0, 1, 0, b"");
        assert!(matches!(
            Envelope::decode(&text(&no_pages)),
            Err(EnvelopeError::InvalidPage { page: 1, pages: 0 })
        ));

        let bad_flags = raw_frame(4, 0b1000_0000, 1, 1, b"");
        assert!(matches!(
            Envelope::decode(&text(&bad_flags)),
            Err(EnvelopeError::BadFlags(0b1000_0000))
        ));
    }

    #[test]
    fn header_fields_decode_in_order() {
        let decoded = Envelope::decode(&text(&raw_frame(4, 0, 1, 1, b"x"))).unwrap();
        assert_eq!(decoded.kind, Kind::Command);
        assert_eq!(decoded.flags, Flags::new(0));
        assert_eq!(decoded.id, [7u8; 16]);
        assert_eq!(decoded.token, [9u8; 16]);
        assert_eq!(decoded.page, 1);
        assert_eq!(decoded.pages, 1);
        assert_eq!(decoded.body, b"x");
    }
}
