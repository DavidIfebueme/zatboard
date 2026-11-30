use std::sync::Arc;

use crate::body::{Body, BodyError, Command, ErrorCode, Response};
use crate::envelope::{Envelope, EnvelopeError, Flags, Kind, MAX_BODY_BYTES};
use crate::fs::{Fs, FsError};
use crate::identity::{Identity, IdentityError};
use crate::store::{Store, StoreError};
use crate::transport::{InboundMemo, MemoTransport, TransportError};
use crate::wallet::parse_shielded_recipient;

const DAY_SECONDS: i64 = 24 * 60 * 60;
const HOUR_SECONDS: i64 = 60 * 60;
const CHALLENGE_KEY: &str = "challenge";
const ZERO_TOKEN: [u8; 16] = [0u8; 16];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandlerConfig {
    pub daily_challenge_limit: u32,
    pub hourly_command_limit: u32,
    pub failed_attempt_limit: u32,
    pub lockout_seconds: i64,
}

pub struct Handler {
    identity: Identity,
    store: Store,
    fs: Fs,
    transport: Arc<dyn MemoTransport>,
    config: HandlerConfig,
}

impl Handler {
    pub fn new(
        identity: Identity,
        store: Store,
        transport: Arc<dyn MemoTransport>,
        config: HandlerConfig,
    ) -> Self {
        Self {
            identity,
            fs: Fs::new(store.clone()),
            store,
            transport,
            config,
        }
    }

    pub async fn handle(&self, memo: &InboundMemo, now: i64) -> Result<(), HandlerError> {
        let Ok(envelope) = Envelope::decode(&memo.text) else {
            return Ok(());
        };
        let Ok(body) = Body::decode(&envelope.body) else {
            return Ok(());
        };
        if !kind_matches(envelope.kind, &body) {
            return Ok(());
        }
        match body {
            Body::Register {
                reply,
                name,
                invite,
            } => self.register(&envelope, &reply, name, invite, now).await,
            Body::AuthRequest { reply } => self.auth_request(&envelope, &reply, now).await,
            Body::Auth { challenge } => self.authenticate(&envelope, challenge, now).await,
            Body::Command(command) => self.command(&envelope, command, now).await,
            Body::Response(_) => Ok(()),
        }
    }

    async fn register(
        &self,
        envelope: &Envelope,
        reply: &str,
        name: String,
        invite: String,
        now: i64,
    ) -> Result<(), HandlerError> {
        if !is_anonymous(envelope) || parse_shielded_recipient(reply).is_err() {
            return Ok(());
        }
        let subject = format!("{reply}:{invite}");
        if self.store.is_locked(&subject, now)? {
            return Ok(());
        }
        let window = now / DAY_SECONDS;
        if !self
            .store
            .has_capacity(CHALLENGE_KEY, window, self.config.daily_challenge_limit)?
        {
            return Ok(());
        }
        match self.identity.register(reply.to_string(), name, invite, now) {
            Ok(registration) => {
                if !self.store.increment_limited(
                    CHALLENGE_KEY,
                    window,
                    self.config.daily_challenge_limit,
                )? {
                    return Ok(());
                }
                self.store.clear_failures(&subject)?;
                self.send_response(
                    reply,
                    envelope.id,
                    Response::Challenge {
                        value: registration.challenge,
                    },
                )
                .await
            }
            Err(IdentityError::AlreadyRegistered) => {
                self.record_failure(&subject, now)?;
                self.send_error(reply, envelope.id, ErrorCode::Auth, "already registered")
                    .await
            }
            Err(IdentityError::DisplayNameTaken)
            | Err(IdentityError::Store(StoreError::Conflict)) => {
                self.send_error(
                    reply,
                    envelope.id,
                    ErrorCode::Invalid,
                    "display name already in use",
                )
                .await
            }
            Err(IdentityError::Store(_)) => {
                self.send_error(reply, envelope.id, ErrorCode::Internal, "internal error")
                    .await
            }
            Err(IdentityError::InvalidInvite) => {
                self.record_failure(&subject, now)?;
                self.send_error(reply, envelope.id, ErrorCode::Invalid, "invalid invite")
                    .await
            }
            Err(IdentityError::InvalidName) => {
                self.record_failure(&subject, now)?;
                self.send_error(
                    reply,
                    envelope.id,
                    ErrorCode::Invalid,
                    "invalid display name",
                )
                .await
            }
            Err(_) => Ok(()),
        }
    }

    async fn auth_request(
        &self,
        envelope: &Envelope,
        reply: &str,
        now: i64,
    ) -> Result<(), HandlerError> {
        if !is_anonymous(envelope) || parse_shielded_recipient(reply).is_err() {
            return Ok(());
        }
        let window = now / DAY_SECONDS;
        if !self
            .store
            .has_capacity(CHALLENGE_KEY, window, self.config.daily_challenge_limit)?
        {
            return Ok(());
        }
        match self.identity.auth_request(reply.to_string(), now) {
            Ok(registration) => {
                if !self.store.increment_limited(
                    CHALLENGE_KEY,
                    window,
                    self.config.daily_challenge_limit,
                )? {
                    return Ok(());
                }
                self.send_response(
                    reply,
                    envelope.id,
                    Response::Challenge {
                        value: registration.challenge,
                    },
                )
                .await
            }
            Err(IdentityError::UnknownUser) => Ok(()),
            Err(IdentityError::Store(_)) => {
                self.send_error(reply, envelope.id, ErrorCode::Internal, "internal error")
                    .await
            }
            Err(_) => Ok(()),
        }
    }

    async fn authenticate(
        &self,
        envelope: &Envelope,
        challenge: [u8; 16],
        now: i64,
    ) -> Result<(), HandlerError> {
        if !is_anonymous(envelope) {
            return Ok(());
        }
        let Ok(session) = self.identity.authenticate(challenge, now) else {
            return Ok(());
        };
        let Some(user) = self.store.user_by_id(session.user_id)? else {
            return Ok(());
        };
        self.send_response(
            &user.reply_ua,
            envelope.id,
            Response::Token {
                value: session.token,
            },
        )
        .await
    }

    async fn command(
        &self,
        envelope: &Envelope,
        command: Command,
        now: i64,
    ) -> Result<(), HandlerError> {
        if !is_command(envelope) {
            return Ok(());
        }
        let Ok(user) = self.identity.verify_token(envelope.token, now) else {
            return Ok(());
        };
        let key = format!("command:{}", user.id);
        if !self.store.increment_limited(
            &key,
            now / HOUR_SECONDS,
            self.config.hourly_command_limit,
        )? {
            return self
                .send_error(
                    &user.reply_ua,
                    envelope.id,
                    ErrorCode::Rate,
                    "hourly command limit reached",
                )
                .await;
        }
        if let Some(cached) = self.store.cached_response(user.id, envelope.id)? {
            self.transport
                .send(&user.reply_ua, cached.as_bytes())
                .await?;
            return Ok(());
        }
        let response = match command {
            Command::Whoami => Response::Ok {
                data: format!("id={} name={}", user.id, user.display_name),
            },
            Command::Logout => {
                self.identity.revoke(envelope.token, now)?;
                Response::Ok {
                    data: "logged out".to_string(),
                }
            }
            Command::Ls { path } => fs_response(self.fs.ls(&user, &path)),
            Command::Cat { path } => fs_response(self.fs.cat(&user, &path)),
            Command::Mkdir { path } => fs_response(self.fs.mkdir(&user, &path, now)),
            Command::Write { path, data, force } => {
                fs_response(self.fs.write(&user, &path, &data, force, now))
            }
            Command::Rm { path } => fs_response(self.fs.rm(&user, &path, now)),
            Command::Chmod { path, mode } => fs_response(self.fs.chmod(&user, &path, mode, now)),
            Command::Grant {
                path,
                user_id,
                perm,
            } => fs_response(self.fs.grant(&user, &path, user_id, perm, now)),
            Command::Revoke {
                path,
                user_id,
                perm,
            } => fs_response(self.fs.revoke(&user, &path, user_id, perm, now)),
            Command::Chat { .. } | Command::History { .. } | Command::Page { .. } => {
                error(ErrorCode::Invalid, "not implemented")
            }
        };
        let response = fit_response(response);
        let text = self.response_text(envelope.id, response)?;
        self.store
            .cache_response(user.id, envelope.id, &text, now)?;
        self.transport.send(&user.reply_ua, text.as_bytes()).await?;
        Ok(())
    }

    fn record_failure(&self, subject: &str, now: i64) -> Result<(), HandlerError> {
        self.store.record_failure(
            subject,
            now,
            self.config.failed_attempt_limit,
            self.config.lockout_seconds,
        )?;
        Ok(())
    }

    fn response_text(&self, id: [u8; 16], response: Response) -> Result<String, HandlerError> {
        let body = Body::Response(response).encode()?;
        let envelope = Envelope {
            kind: Kind::Response,
            flags: Flags::new(0).with(Flags::LAST_PAGE, true),
            id,
            token: ZERO_TOKEN,
            page: 1,
            pages: 1,
            body,
        };
        Ok(envelope.encode()?)
    }

    async fn send_response(
        &self,
        to: &str,
        id: [u8; 16],
        response: Response,
    ) -> Result<(), HandlerError> {
        let text = self.response_text(id, response)?;
        self.transport.send(to, text.as_bytes()).await?;
        Ok(())
    }

    async fn send_error(
        &self,
        to: &str,
        id: [u8; 16],
        code: ErrorCode,
        message: &str,
    ) -> Result<(), HandlerError> {
        self.send_response(
            to,
            id,
            Response::Err {
                code,
                message: message.to_string(),
            },
        )
        .await
    }
}

fn fit_response(response: Response) -> Response {
    if let Response::Ok { .. } = &response {
        let oversized = match Body::Response(response.clone()).encode() {
            Ok(body) => body.len() > MAX_BODY_BYTES,
            Err(_) => true,
        };
        if oversized {
            return error(ErrorCode::Invalid, "response too large");
        }
    }
    response
}

fn fs_response(result: Result<String, FsError>) -> Response {
    match result {
        Ok(data) => Response::Ok { data },
        Err(FsError::NotFound) => error(ErrorCode::NotFound, "not found"),
        Err(FsError::Denied) => error(ErrorCode::Acl, "permission denied"),
        Err(FsError::Exists) => error(ErrorCode::Invalid, "file exists"),
        Err(FsError::Invalid(reason)) => error(ErrorCode::Invalid, &reason),
        Err(FsError::TooLarge) => error(ErrorCode::Invalid, "too large"),
        Err(FsError::Store(_)) => error(ErrorCode::Internal, "internal error"),
    }
}

fn error(code: ErrorCode, message: &str) -> Response {
    Response::Err {
        code,
        message: message.to_string(),
    }
}

fn kind_matches(kind: Kind, body: &Body) -> bool {
    matches!(
        (kind, body),
        (Kind::Register, Body::Register { .. })
            | (Kind::AuthRequest, Body::AuthRequest { .. })
            | (Kind::Auth, Body::Auth { .. })
            | (Kind::Command, Body::Command(_))
            | (Kind::Response, Body::Response(_))
    )
}

fn is_anonymous(envelope: &Envelope) -> bool {
    envelope.token == ZERO_TOKEN && envelope.page == 1 && envelope.pages == 1
}

fn is_command(envelope: &Envelope) -> bool {
    envelope.token != ZERO_TOKEN && envelope.page == 1 && envelope.pages == 1
}

#[derive(Debug, thiserror::Error)]
pub enum HandlerError {
    #[error(transparent)]
    Transport(#[from] TransportError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Identity(#[from] IdentityError),
    #[error(transparent)]
    Body(#[from] BodyError),
    #[error(transparent)]
    Envelope(#[from] EnvelopeError),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::FakeTransport;
    use tempfile::tempdir;

    const ALICE: &str = "utest10c5kutapazdnf8ztl3pu43nkfsjx89fy3uuff8tsmxm6s86j37pe7uz94z5jhkl49pqe8yz75rlsaygexk6jpaxwx0esjr8wm5ut7d5s";
    const BOB: &str =
        "ztestsapling1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfhgwqu";

    struct Fixture {
        _dir: tempfile::TempDir,
        handler: Handler,
        transport: FakeTransport,
        identity: Identity,
        store: Store,
    }

    impl Fixture {
        fn new(config: HandlerConfig) -> Self {
            let dir = tempdir().unwrap();
            let store = Store::open(&dir.path().join("zatboard.db")).unwrap();
            let identity = Identity::new(store.clone());
            let transport = FakeTransport::new("u1coordinator");
            let handler = Handler::new(
                identity.clone(),
                store.clone(),
                Arc::new(transport.clone()),
                config,
            );
            Self {
                _dir: dir,
                handler,
                transport,
                identity,
                store,
            }
        }

        async fn sent(&self) -> Vec<crate::transport::SentMemo> {
            self.transport.sent().await
        }
    }

    fn config() -> HandlerConfig {
        HandlerConfig {
            daily_challenge_limit: 100,
            hourly_command_limit: 60,
            failed_attempt_limit: 3,
            lockout_seconds: 3600,
        }
    }

    fn memo(kind: Kind, id: [u8; 16], token: [u8; 16], body: Body) -> InboundMemo {
        let envelope = Envelope {
            kind,
            flags: Flags::new(0),
            id,
            token,
            page: 1,
            pages: 1,
            body: body.encode().unwrap(),
        };
        let mut memo_key = [0u8; 32];
        memo_key[..16].copy_from_slice(&id);
        InboundMemo {
            txid: format!("tx-{:02x}", id[0]),
            memo_key,
            height: 1,
            block_hash: [1; 32],
            text: envelope.encode().unwrap(),
        }
    }

    fn register_memo(id: [u8; 16], reply: &str, name: &str, invite: &str) -> InboundMemo {
        memo(
            Kind::Register,
            id,
            ZERO_TOKEN,
            Body::Register {
                reply: reply.to_string(),
                name: name.to_string(),
                invite: invite.to_string(),
            },
        )
    }

    fn text(sent: &crate::transport::SentMemo) -> String {
        String::from_utf8(sent.memo.clone()).unwrap()
    }

    fn response(text: &str) -> Response {
        let envelope = Envelope::decode(text).unwrap();
        match Body::decode(&envelope.body).unwrap() {
            Body::Response(response) => response,
            other => panic!("expected a response, got {other:?}"),
        }
    }

    fn session(fixture: &Fixture, reply: &str, name: &str) -> (crate::store::User, [u8; 16]) {
        let invite = fixture.identity.issue_invite(None, 7, 1_000).unwrap();
        let registration = fixture
            .identity
            .register(reply.to_string(), name.to_string(), invite, 1_000)
            .unwrap();
        let session = fixture
            .identity
            .authenticate(registration.challenge, 1_001)
            .unwrap();
        let user = fixture.identity.verify_token(session.token, 1_002).unwrap();
        (user, session.token)
    }

    fn board(fixture: &Fixture) {
        let admin = fixture
            .store
            .create_user("u1admin", "admin", true, 1_000)
            .unwrap();
        fixture.store.ensure_root(admin, 1_000).unwrap();
    }

    async fn run(fixture: &Fixture, token: [u8; 16], id: [u8; 16], command: Command) -> Response {
        fixture
            .handler
            .handle(
                &memo(Kind::Command, id, token, Body::Command(command)),
                2_000,
            )
            .await
            .unwrap();
        let sent = fixture.sent().await;
        response(&text(sent.last().expect("a command response was sent")))
    }

    #[tokio::test]
    async fn filesystem_commands_reach_the_board() {
        let fixture = Fixture::new(config());
        board(&fixture);
        let (_, token) = session(&fixture, ALICE, "alice");
        assert_eq!(
            run(
                &fixture,
                token,
                [40; 16],
                Command::Mkdir {
                    path: "/board/live".to_string(),
                },
            )
            .await,
            Response::Ok {
                data: "created".to_string(),
            }
        );
        assert_eq!(
            run(
                &fixture,
                token,
                [41; 16],
                Command::Write {
                    path: "/board/live/note".to_string(),
                    data: "hello".to_string(),
                    force: false,
                },
            )
            .await,
            Response::Ok {
                data: "written".to_string(),
            }
        );
        let listing = run(
            &fixture,
            token,
            [42; 16],
            Command::Ls {
                path: "/board/live".to_string(),
            },
        )
        .await;
        assert_eq!(
            listing,
            Response::Ok {
                data: "note".to_string(),
            }
        );
        assert_eq!(
            run(
                &fixture,
                token,
                [43; 16],
                Command::Cat {
                    path: "/board/live/note".to_string(),
                },
            )
            .await,
            Response::Ok {
                data: "hello".to_string(),
            }
        );
    }

    #[tokio::test]
    async fn a_private_path_is_not_found_to_another_member() {
        let fixture = Fixture::new(config());
        board(&fixture);
        let (_, alice) = session(&fixture, ALICE, "alice");
        let (_, bob) = session(&fixture, BOB, "bob");
        run(
            &fixture,
            alice,
            [44; 16],
            Command::Mkdir {
                path: "/board/secret".to_string(),
            },
        )
        .await;
        assert_eq!(
            run(
                &fixture,
                bob,
                [45; 16],
                Command::Ls {
                    path: "/board/secret".to_string(),
                },
            )
            .await,
            Response::Err {
                code: ErrorCode::NotFound,
                message: "not found".to_string(),
            }
        );
    }

    #[tokio::test]
    async fn a_silent_overwrite_is_invalid() {
        let fixture = Fixture::new(config());
        board(&fixture);
        let (_, token) = session(&fixture, ALICE, "alice");
        run(
            &fixture,
            token,
            [46; 16],
            Command::Write {
                path: "/board/note".to_string(),
                data: "one".to_string(),
                force: false,
            },
        )
        .await;
        assert_eq!(
            run(
                &fixture,
                token,
                [47; 16],
                Command::Write {
                    path: "/board/note".to_string(),
                    data: "two".to_string(),
                    force: false,
                },
            )
            .await,
            Response::Err {
                code: ErrorCode::Invalid,
                message: "file exists".to_string(),
            }
        );
    }

    #[tokio::test]
    async fn phase_four_commands_are_not_implemented() {
        let fixture = Fixture::new(config());
        board(&fixture);
        let (_, token) = session(&fixture, ALICE, "alice");
        assert_eq!(
            run(
                &fixture,
                token,
                [48; 16],
                Command::Chat {
                    path: "/board".to_string(),
                    text: "hi".to_string(),
                },
            )
            .await,
            Response::Err {
                code: ErrorCode::Invalid,
                message: "not implemented".to_string(),
            }
        );
    }

    #[tokio::test]
    async fn an_oversized_listing_is_refused() {
        let fixture = Fixture::new(config());
        board(&fixture);
        let (_, token) = session(&fixture, ALICE, "alice");
        for index in 0..12u8 {
            run(
                &fixture,
                token,
                [60 + index; 16],
                Command::Write {
                    path: format!("/board/{}{:02}", "a".repeat(30), index),
                    data: String::new(),
                    force: false,
                },
            )
            .await;
        }
        let listing = run(
            &fixture,
            token,
            [80; 16],
            Command::Ls {
                path: "/board".to_string(),
            },
        )
        .await;
        assert_eq!(
            listing,
            Response::Err {
                code: ErrorCode::Invalid,
                message: "response too large".to_string(),
            }
        );
    }

    #[tokio::test]
    async fn register_sends_a_challenge_that_authenticates() {
        let fixture = Fixture::new(config());
        let invite = fixture.identity.issue_invite(None, 7, 1_000).unwrap();
        fixture
            .handler
            .handle(&register_memo([1; 16], ALICE, "alice", &invite), 2_000)
            .await
            .unwrap();
        let sent = fixture.sent().await;
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].to, ALICE);
        let envelope = Envelope::decode(&text(&sent[0])).unwrap();
        assert_eq!(envelope.kind, Kind::Response);
        assert_eq!(envelope.id, [1; 16]);
        assert_eq!(envelope.token, ZERO_TOKEN);
        assert_eq!((envelope.page, envelope.pages), (1, 1));
        let Response::Challenge { value } = response(&text(&sent[0])) else {
            panic!("expected a challenge response");
        };
        fixture
            .identity
            .authenticate(value, 2_001)
            .expect("the challenge must authenticate the new user");
    }

    #[tokio::test]
    async fn a_bad_invite_does_not_lock_a_valid_invite_for_the_same_address() {
        let fixture = Fixture::new(config());
        let valid = fixture.identity.issue_invite(None, 7, 1_000).unwrap();
        for index in 0..3u8 {
            let memo = register_memo([index + 10; 16], ALICE, "alice", "BADBADBADB");
            fixture.handler.handle(&memo, 2_000).await.unwrap();
        }
        let memo = register_memo([20; 16], ALICE, "alice", &valid);
        fixture.handler.handle(&memo, 2_000).await.unwrap();
        let sent = fixture.sent().await;
        let last = sent.last().expect("a response was sent");
        let Response::Challenge { .. } = response(&text(last)) else {
            panic!("the valid invite must still produce a challenge");
        };
    }

    #[tokio::test]
    async fn auth_sends_a_token_to_the_stored_reply_address() {
        let fixture = Fixture::new(config());
        let invite = fixture.identity.issue_invite(None, 7, 1_000).unwrap();
        fixture
            .handler
            .handle(&register_memo([30; 16], ALICE, "alice", &invite), 2_000)
            .await
            .unwrap();
        let sent = fixture.sent().await;
        let Response::Challenge { value } = response(&text(&sent[0])) else {
            panic!("expected a challenge response");
        };
        let auth = memo(
            Kind::Auth,
            [31; 16],
            ZERO_TOKEN,
            Body::Auth { challenge: value },
        );
        fixture.handler.handle(&auth, 2_001).await.unwrap();
        let sent = fixture.sent().await;
        let last = sent.last().expect("a token response was sent");
        assert_eq!(last.to, ALICE);
        let Response::Token { value: token } = response(&text(last)) else {
            panic!("expected a token response");
        };
        let user = fixture.identity.verify_token(token, 2_002).unwrap();
        assert_eq!(user.display_name, "alice");
    }

    #[tokio::test]
    async fn unknown_and_revoked_tokens_get_no_reply() {
        let fixture = Fixture::new(config());
        let unknown = memo(
            Kind::Command,
            [32; 16],
            [9; 16],
            Body::Command(Command::Whoami),
        );
        fixture.handler.handle(&unknown, 2_000).await.unwrap();
        assert!(fixture.sent().await.is_empty());

        let (_, token) = session(&fixture, ALICE, "alice");
        fixture.identity.revoke(token, 2_001).unwrap();
        let revoked = memo(
            Kind::Command,
            [33; 16],
            token,
            Body::Command(Command::Whoami),
        );
        fixture.handler.handle(&revoked, 2_002).await.unwrap();
        assert!(fixture.sent().await.is_empty());
    }

    #[tokio::test]
    async fn a_taken_display_name_is_an_invalid_request() {
        let fixture = Fixture::new(config());
        let first = fixture.identity.issue_invite(None, 7, 1_000).unwrap();
        fixture
            .identity
            .register(ALICE.to_string(), "alice".to_string(), first, 1_000)
            .unwrap();
        let second = fixture.identity.issue_invite(None, 7, 1_000).unwrap();
        fixture
            .handler
            .handle(&register_memo([34; 16], BOB, "alice", &second), 2_000)
            .await
            .unwrap();
        let sent = fixture.sent().await;
        let last = sent.last().expect("an error response was sent");
        assert_eq!(last.to, BOB);
        assert_eq!(
            response(&text(last)),
            Response::Err {
                code: ErrorCode::Invalid,
                message: "display name already in use".to_string(),
            }
        );
    }

    #[tokio::test]
    async fn ignores_malformed_mismatched_and_response_frames() {
        let fixture = Fixture::new(config());
        let mut malformed = register_memo([2; 16], ALICE, "alice", "ABCDEFGHJK");
        malformed.text = "not an envelope".to_string();
        fixture.handler.handle(&malformed, 2_000).await.unwrap();

        let mismatched = memo(
            Kind::Command,
            [3; 16],
            ZERO_TOKEN,
            Body::Register {
                reply: ALICE.to_string(),
                name: "alice".to_string(),
                invite: "ABCDEFGHJK".to_string(),
            },
        );
        fixture.handler.handle(&mismatched, 2_000).await.unwrap();

        let response_frame = memo(
            Kind::Response,
            [4; 16],
            ZERO_TOKEN,
            Body::Response(Response::Ok {
                data: "ignored".to_string(),
            }),
        );
        fixture
            .handler
            .handle(&response_frame, 2_000)
            .await
            .unwrap();

        assert!(fixture.sent().await.is_empty());
    }

    #[tokio::test]
    async fn ignores_invalid_locked_and_unknown_reply_addresses() {
        let fixture = Fixture::new(config());
        let first = fixture.identity.issue_invite(None, 7, 1_000).unwrap();
        fixture
            .handler
            .handle(
                &register_memo([5; 16], "not-an-address", "alice", &first),
                2_000,
            )
            .await
            .unwrap();
        assert!(fixture.sent().await.is_empty());

        let second = fixture.identity.issue_invite(None, 7, 1_000).unwrap();
        fixture
            .store
            .record_failure(&format!("{ALICE}:{second}"), 2_000, 1, 600)
            .unwrap();
        fixture
            .handler
            .handle(&register_memo([6; 16], ALICE, "alice", &second), 2_000)
            .await
            .unwrap();
        assert!(fixture.sent().await.is_empty());

        let unknown = memo(
            Kind::AuthRequest,
            [7; 16],
            ZERO_TOKEN,
            Body::AuthRequest {
                reply: BOB.to_string(),
            },
        );
        fixture.handler.handle(&unknown, 2_000).await.unwrap();
        assert!(fixture.sent().await.is_empty());
    }

    #[tokio::test]
    async fn command_serves_a_cached_response_without_reexecuting() {
        let fixture = Fixture::new(config());
        let (user, token) = session(&fixture, ALICE, "alice");
        let cached = fixture
            .handler
            .response_text(
                [8; 16],
                Response::Ok {
                    data: "cached".to_string(),
                },
            )
            .unwrap();
        fixture
            .store
            .cache_response(user.id, [8; 16], &cached, 2_000)
            .unwrap();
        fixture
            .handler
            .handle(
                &memo(
                    Kind::Command,
                    [8; 16],
                    token,
                    Body::Command(Command::Whoami),
                ),
                2_000,
            )
            .await
            .unwrap();
        let sent = fixture.sent().await;
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].to, ALICE);
        assert_eq!(&sent[0].memo, cached.as_bytes());
    }

    #[tokio::test]
    async fn command_dispatches_whoami_and_logout() {
        let fixture = Fixture::new(config());
        let (user, token) = session(&fixture, ALICE, "alice");
        fixture
            .handler
            .handle(
                &memo(
                    Kind::Command,
                    [9; 16],
                    token,
                    Body::Command(Command::Whoami),
                ),
                2_000,
            )
            .await
            .unwrap();
        let sent = fixture.sent().await;
        assert_eq!(
            response(&text(&sent[0])),
            Response::Ok {
                data: format!("id={} name=alice", user.id),
            }
        );

        fixture
            .handler
            .handle(
                &memo(
                    Kind::Command,
                    [10; 16],
                    token,
                    Body::Command(Command::Logout),
                ),
                2_001,
            )
            .await
            .unwrap();
        let sent = fixture.sent().await;
        assert_eq!(
            response(&text(&sent[1])),
            Response::Ok {
                data: "logged out".to_string(),
            }
        );
        assert!(matches!(
            fixture.identity.verify_token(token, 2_002),
            Err(IdentityError::Unauthorized)
        ));
    }

    #[tokio::test]
    async fn command_limits_are_per_user_and_hour() {
        let fixture = Fixture::new(HandlerConfig {
            hourly_command_limit: 1,
            ..config()
        });
        let (_, token) = session(&fixture, ALICE, "alice");
        fixture
            .handler
            .handle(
                &memo(
                    Kind::Command,
                    [11; 16],
                    token,
                    Body::Command(Command::Whoami),
                ),
                3_600,
            )
            .await
            .unwrap();
        fixture
            .handler
            .handle(
                &memo(
                    Kind::Command,
                    [12; 16],
                    token,
                    Body::Command(Command::Whoami),
                ),
                3_601,
            )
            .await
            .unwrap();
        let sent = fixture.sent().await;
        assert_eq!(sent.len(), 2);
        assert_eq!(
            response(&text(&sent[1])),
            Response::Err {
                code: ErrorCode::Rate,
                message: "hourly command limit reached".to_string(),
            }
        );

        fixture
            .handler
            .handle(
                &memo(
                    Kind::Command,
                    [13; 16],
                    token,
                    Body::Command(Command::Whoami),
                ),
                7_200,
            )
            .await
            .unwrap();
        assert_eq!(fixture.sent().await.len(), 3);
    }

    #[tokio::test]
    async fn challenge_budget_stops_further_registrations() {
        let fixture = Fixture::new(HandlerConfig {
            daily_challenge_limit: 1,
            ..config()
        });
        let first = fixture.identity.issue_invite(None, 7, 1_000).unwrap();
        let second = fixture.identity.issue_invite(None, 7, 1_000).unwrap();
        fixture
            .handler
            .handle(&register_memo([14; 16], ALICE, "alice", &first), 2_000)
            .await
            .unwrap();
        fixture
            .handler
            .handle(&register_memo([15; 16], BOB, "bob", &second), 2_000)
            .await
            .unwrap();
        let sent = fixture.sent().await;
        assert_eq!(sent.len(), 1);
        assert!(fixture.store.user_by_reply(BOB).unwrap().is_none());
    }

    #[tokio::test]
    async fn commands_require_a_nonzero_token_and_a_single_page() {
        let fixture = Fixture::new(config());
        let (_, token) = session(&fixture, ALICE, "alice");
        let no_token = memo(
            Kind::Command,
            [16; 16],
            ZERO_TOKEN,
            Body::Command(Command::Whoami),
        );
        fixture.handler.handle(&no_token, 2_000).await.unwrap();
        let mut paged = memo(
            Kind::Command,
            [17; 16],
            token,
            Body::Command(Command::Whoami),
        );
        let mut envelope = Envelope::decode(&paged.text).unwrap();
        envelope.pages = 2;
        paged.text = envelope.encode().unwrap();
        fixture.handler.handle(&paged, 2_000).await.unwrap();
        assert!(fixture.sent().await.is_empty());
    }
}
