use std::collections::HashMap;
use std::io::Write;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use flate2::write::DeflateEncoder;
use flate2::Compression;

use crate::body::{Body, BodyError, Command, ErrorCode, Response};
use crate::envelope::{Envelope, EnvelopeError, Flags, Kind};
use crate::fs::{Fs, FsError};
use crate::identity::{token_hash, Identity, IdentityError};
use crate::store::{OutboxPage, PageText, ResponseStat, Store, StoreError, User};
use crate::transport::{BatchItem, InboundMemo, MemoTransport, TransportError};
use crate::wallet::parse_shielded_recipient;

const DAY_SECONDS: i64 = 24 * 60 * 60;
const HOUR_SECONDS: i64 = 60 * 60;
const CHALLENGE_KEY: &str = "challenge";
const ZERO_TOKEN: [u8; 16] = [0u8; 16];
const PAGE_DATA_BYTES: usize = 342;
const MAX_PAGES: usize = 16;
const MAX_RESPONSE_BYTES: usize = 32_768;
const TRUNCATION_MARKER: &str = "\n[truncated]";
const MAX_ATTEMPTS: u32 = 5;
const MAX_BATCH_ATTEMPTS: u32 = 5;
const FEE_PER_ACTION: u64 = 5_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandlerConfig {
    pub daily_challenge_limit: u32,
    pub hourly_command_limit: u32,
    pub failed_attempt_limit: u32,
    pub lockout_seconds: i64,
    pub balance_floor_zat: u64,
    pub max_monthly_fee_zat: u64,
    pub outbox_batch_size: usize,
    pub compression_enabled: bool,
}

struct BuiltPages {
    pages: Vec<PageText>,
    compressed: bool,
    raw_pages: u32,
    sent_pages: u32,
    raw_bytes: u32,
    sent_bytes: u32,
    truncated: bool,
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
                let user = self.store.user_by_id(registration.user_id)?;
                self.send_response(
                    reply,
                    user.as_ref(),
                    envelope.id,
                    Response::Challenge {
                        value: registration.challenge,
                    },
                    now,
                )
                .await
            }
            Err(IdentityError::AlreadyRegistered) => {
                self.record_failure(&subject, now)?;
                let user = self.store.user_by_reply(reply)?;
                self.send_error(
                    reply,
                    user.as_ref(),
                    envelope.id,
                    ErrorCode::Auth,
                    "already registered",
                    now,
                )
                .await
            }
            Err(IdentityError::DisplayNameTaken)
            | Err(IdentityError::Store(StoreError::Conflict)) => {
                self.send_error(
                    reply,
                    None,
                    envelope.id,
                    ErrorCode::Invalid,
                    "display name already in use",
                    now,
                )
                .await
            }
            Err(IdentityError::Store(_)) => {
                self.send_error(
                    reply,
                    None,
                    envelope.id,
                    ErrorCode::Internal,
                    "internal error",
                    now,
                )
                .await
            }
            Err(IdentityError::InvalidInvite) => {
                self.record_failure(&subject, now)?;
                self.send_error(
                    reply,
                    None,
                    envelope.id,
                    ErrorCode::Invalid,
                    "invalid invite",
                    now,
                )
                .await
            }
            Err(IdentityError::InvalidName) => {
                self.record_failure(&subject, now)?;
                self.send_error(
                    reply,
                    None,
                    envelope.id,
                    ErrorCode::Invalid,
                    "invalid display name",
                    now,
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
                let user = self.store.user_by_id(registration.user_id)?;
                self.send_response(
                    reply,
                    user.as_ref(),
                    envelope.id,
                    Response::Challenge {
                        value: registration.challenge,
                    },
                    now,
                )
                .await
            }
            Err(IdentityError::UnknownUser) => Ok(()),
            Err(IdentityError::Store(_)) => {
                self.send_error(
                    reply,
                    None,
                    envelope.id,
                    ErrorCode::Internal,
                    "internal error",
                    now,
                )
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
            Some(&user),
            envelope.id,
            Response::Token {
                value: session.token,
            },
            now,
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
                    Some(&user),
                    envelope.id,
                    ErrorCode::Rate,
                    "hourly command limit reached",
                    now,
                )
                .await;
        }
        if let Command::Caps { bits } = &command {
            self.store
                .set_session_caps(token_hash(envelope.token), *bits)?;
            return Ok(());
        }
        let compress = self.config.compression_enabled
            && (self.store.session_caps(token_hash(envelope.token))? & 1) != 0;
        let label = command_label(&command);
        if let Some(cached) = self.store.cached_response(user.id, envelope.id)? {
            if self.store.outbox_pages(user.id, envelope.id)?.is_empty() {
                let pages = vec![PageText {
                    page: 1,
                    pages: 1,
                    text: cached,
                }];
                self.store.queue_pages(user.id, envelope.id, &pages, now)?;
            } else {
                self.store.requeue_page(user.id, envelope.id, 1)?;
            }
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
            Command::Chat { path, text } => {
                fs_response(self.fs.chat(&user, &path, envelope.id, &text, now))
            }
            Command::History {
                path,
                limit,
                before,
            } => fs_response(self.fs.history(&user, &path, limit, before)),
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
            Command::Page { request_id, page } => {
                if self.store.requeue_page(user.id, request_id, page)? {
                    return Ok(());
                }
                error(ErrorCode::Invalid, "invalid page")
            }
            Command::Caps { .. } => return Ok(()),
        };
        self.respond(&user, envelope.id, response, compress, label, now)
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

    fn respond(
        &self,
        user: &User,
        id: [u8; 16],
        response: Response,
        compress: bool,
        command: &str,
        now: i64,
    ) -> Result<(), HandlerError> {
        let ok = matches!(response, Response::Ok { .. });
        let built = build_pages(id, response, compress)?;
        if ok {
            if let Err(error) = self.store.record_response_stats(&ResponseStat {
                user_id: user.id,
                request_id: id,
                created_at: now,
                command,
                raw_pages: built.raw_pages,
                sent_pages: built.sent_pages,
                raw_bytes: built.raw_bytes,
                sent_bytes: built.sent_bytes,
                codec: if built.compressed { "deflate" } else { "raw" },
                truncated: built.truncated,
            }) {
                eprintln!("response stats failed: {error}");
            }
        }
        self.store
            .queue_response(user.id, id, &built.pages, now, !built.compressed)?;
        Ok(())
    }

    pub async fn flush_outbox(&self) -> Result<OutboxReport, HandlerError> {
        let mut report = OutboxReport::default();
        let floor = self.config.balance_floor_zat;
        let ceiling = self.config.max_monthly_fee_zat;
        let (mut month_start, _) = utc_month_bounds(now());
        let batch_size = self.config.outbox_batch_size.max(1);
        loop {
            let pages = self.store.queued_outbox_batch(batch_size)?;
            if pages.is_empty() {
                break;
            }
            let (start, month_key) = utc_month_bounds(now());
            month_start = start;
            let estimate = fee_estimate(pages.len());
            if floor > 0 && self.transport.balance_zat().await? < floor.saturating_add(estimate) {
                self.refresh_report(&mut report, month_start)?;
                report.blocked = true;
                report.last_error = Some(format!("balance below floor of {floor} zats"));
                return Ok(report);
            }
            let projected = self
                .store
                .month_spend(month_start)?
                .saturating_add(estimate);
            if ceiling > 0 && projected > ceiling {
                self.refresh_report(&mut report, month_start)?;
                report.blocked = true;
                report.last_error = Some("monthly fee ceiling reached".to_string());
                return Ok(report);
            }
            if ceiling > 0
                && u128::from(projected) * 10 >= u128::from(ceiling) * 8
                && self.store.mark_fee_alert(month_key)?
            {
                report.month_alert = true;
                println!("monthly fee alert: {projected} of {ceiling} zats projected");
            }
            let mut items = Vec::with_capacity(pages.len());
            let mut users = Vec::with_capacity(pages.len());
            for page in &pages {
                let Some(user) = self.store.user_by_id(page.user_id)? else {
                    return Err(
                        StoreError::Write(format!("outbox row {} has no user", page.id)).into(),
                    );
                };
                items.push(BatchItem {
                    to: user.reply_ua.clone(),
                    memo: page.text.as_bytes().to_vec(),
                });
                users.push(user);
            }
            let ids: Vec<i64> = pages.iter().map(|page| page.id).collect();
            match self.transport.send_many(&items).await {
                Ok(txid) => {
                    self.store.record_sent_batch(
                        &ids,
                        std::slice::from_ref(&txid.0),
                        estimate,
                        pages.len() as u32,
                        "outbox",
                        now(),
                    )?;
                    report.sent += pages.len() as u32;
                    report.batches += 1;
                }
                Err(TransportError::Protocol { count, txids }) => {
                    if txids.is_empty() {
                        let attempts = pages.iter().map(|page| page.attempts).max().unwrap_or(0);
                        self.store.record_attempt_many(
                            &ids,
                            backoff_seconds(attempts.saturating_add(1)),
                        )?;
                        self.refresh_report(&mut report, month_start)?;
                        report.protocol_warnings += 1;
                        report.last_error = Some(format!(
                            "protocol violation: proposal produced {count} transactions"
                        ));
                        return Ok(report);
                    }
                    self.store.record_sent_batch(
                        &ids,
                        &txids,
                        estimate,
                        pages.len() as u32,
                        "outbox",
                        now(),
                    )?;
                    report.sent += pages.len() as u32;
                    report.batches += 1;
                    report.protocol_warnings += 1;
                }
                Err(TransportError::Request(message)) => {
                    self.refresh_report(&mut report, month_start)?;
                    report.last_error = Some(message);
                    return Ok(report);
                }
                Err(TransportError::Recipient(_))
                | Err(TransportError::Memo(_))
                | Err(TransportError::Unsupported(_)) => {
                    report.last_error =
                        self.flush_individually(&pages, &users, &mut report).await?;
                    continue;
                }
                Err(TransportError::Indexer(message))
                | Err(TransportError::Wallet(message))
                | Err(TransportError::Ambiguous(message)) => {
                    let attempts = pages.iter().map(|page| page.attempts).max().unwrap_or(0);
                    if attempts >= MAX_BATCH_ATTEMPTS {
                        report.last_error =
                            self.flush_individually(&pages, &users, &mut report).await?;
                        continue;
                    }
                    self.store
                        .record_attempt_many(&ids, backoff_seconds(attempts))?;
                    self.refresh_report(&mut report, month_start)?;
                    report.last_error = Some(message);
                    return Ok(report);
                }
            }
        }
        self.refresh_report(&mut report, month_start)?;
        Ok(report)
    }

    fn refresh_report(
        &self,
        report: &mut OutboxReport,
        month_start: i64,
    ) -> Result<(), StoreError> {
        report.pending = self.store.pending_outbox()?;
        report.dead = self.store.dead_outbox()?;
        report.month_spend_zat = self.store.month_spend(month_start)?;
        report.month_ceiling_zat = self.config.max_monthly_fee_zat;
        Ok(())
    }

    pub async fn reconcile_fees(&self, now: i64) -> Result<u32, HandlerError> {
        let since = now - 30 * DAY_SECONDS;
        let spends = self.store.unreconciled_spends(since)?;
        let fees: HashMap<String, u64> = self
            .transport
            .sent_fees_since(since)
            .await?
            .into_iter()
            .map(|fee| (fee.txid, fee.fee_zat))
            .collect();
        let mut reconciled = 0;
        for spend in spends {
            if let Some(fee_zat) = fees.get(&spend.txid) {
                self.store.set_spend_actual(&spend.txid, *fee_zat)?;
                reconciled += 1;
            }
        }
        Ok(reconciled)
    }

    async fn flush_individually(
        &self,
        pages: &[OutboxPage],
        users: &[User],
        report: &mut OutboxReport,
    ) -> Result<Option<String>, HandlerError> {
        let mut last_error = None;
        for (page, user) in pages.iter().zip(users) {
            match self
                .transport
                .send(&user.reply_ua, page.text.as_bytes())
                .await
            {
                Ok(txid) => {
                    self.store.record_sent_batch(
                        &[page.id],
                        &[txid.0],
                        fee_estimate(1),
                        1,
                        "outbox",
                        now(),
                    )?;
                    report.sent += 1;
                }
                Err(TransportError::Protocol { count, txids }) => {
                    if txids.is_empty() {
                        self.store.record_attempt_many(
                            &[page.id],
                            backoff_seconds(page.attempts.saturating_add(1)),
                        )?;
                        report.protocol_warnings += 1;
                        last_error = Some(format!(
                            "protocol violation: proposal produced {count} transactions"
                        ));
                        continue;
                    }
                    self.store.record_sent_batch(
                        &[page.id],
                        &txids,
                        fee_estimate(1),
                        1,
                        "outbox",
                        now(),
                    )?;
                    report.sent += 1;
                    report.protocol_warnings += 1;
                }
                Err(TransportError::Recipient(message)) | Err(TransportError::Memo(message)) => {
                    if page.attempts + 1 >= MAX_ATTEMPTS {
                        self.store.dead_letter(&[page.id])?;
                    } else {
                        self.store.record_attempt_many(
                            &[page.id],
                            backoff_seconds(page.attempts.saturating_add(1)),
                        )?;
                    }
                    last_error = Some(message);
                }
                Err(error) => {
                    self.store
                        .record_attempt_many(&[page.id], backoff_seconds(page.attempts))?;
                    return Ok(Some(error.to_string()));
                }
            }
        }
        Ok(last_error)
    }

    async fn send_response(
        &self,
        to: &str,
        user: Option<&User>,
        id: [u8; 16],
        response: Response,
        now: i64,
    ) -> Result<(), HandlerError> {
        let built = build_pages(id, response, false)?;
        match user {
            Some(user) => {
                self.store.queue_pages(user.id, id, &built.pages, now)?;
                Ok(())
            }
            None => {
                if let Some(first) = built.pages.first() {
                    self.send_direct(to, first.text.as_bytes()).await?;
                }
                Ok(())
            }
        }
    }

    async fn send_direct(&self, to: &str, memo: &[u8]) -> Result<(), HandlerError> {
        let estimate = fee_estimate(1);
        let floor = self.config.balance_floor_zat;
        if floor > 0 && self.transport.balance_zat().await? < floor.saturating_add(estimate) {
            return Err(HandlerError::Blocked(format!(
                "balance below floor of {floor} zats"
            )));
        }
        let (month_start, _) = utc_month_bounds(now());
        let ceiling = self.config.max_monthly_fee_zat;
        if ceiling > 0
            && self
                .store
                .month_spend(month_start)?
                .saturating_add(estimate)
                > ceiling
        {
            return Err(HandlerError::Blocked(
                "monthly fee ceiling reached".to_string(),
            ));
        }
        let txid = self.transport.send(to, memo).await?;
        self.store
            .record_sent_batch(&[], &[txid.0], estimate, 1, "direct", now())?;
        Ok(())
    }

    async fn send_error(
        &self,
        to: &str,
        user: Option<&User>,
        id: [u8; 16],
        code: ErrorCode,
        message: &str,
        now: i64,
    ) -> Result<(), HandlerError> {
        self.send_response(
            to,
            user,
            id,
            Response::Err {
                code,
                message: message.to_string(),
            },
            now,
        )
        .await
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct OutboxReport {
    pub sent: u32,
    pub batches: u32,
    pub pending: u32,
    pub dead: u32,
    pub protocol_warnings: u32,
    pub blocked: bool,
    pub last_error: Option<String>,
    pub month_spend_zat: u64,
    pub month_ceiling_zat: u64,
    pub month_alert: bool,
}

fn fee_estimate(pages: usize) -> u64 {
    FEE_PER_ACTION * (pages as u64 + 3).max(2)
}

fn utc_month_bounds(now: i64) -> (i64, i64) {
    let (year, month) = civil_from_days(now.div_euclid(DAY_SECONDS));
    (
        days_from_civil(year, month, 1) * DAY_SECONDS,
        year * 100 + month,
    )
}

fn days_from_civil(mut year: i64, month: i64, day: i64) -> i64 {
    if month <= 2 {
        year -= 1;
    }
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let doe = days - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = mp + if mp < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    (year, month)
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

fn backoff_seconds(attempts: u32) -> i64 {
    if attempts == 0 {
        return 0;
    }
    let exponent = i64::from(attempts.saturating_sub(1).min(7));
    (30 * (1 << exponent)).min(3600)
}

fn build_pages(
    id: [u8; 16],
    response: Response,
    compress: bool,
) -> Result<BuiltPages, HandlerError> {
    match build_pages_inner(id, &response, compress) {
        Ok(built) => Ok(built),
        Err(_) => build_pages_inner(id, &error(ErrorCode::Invalid, "response too large"), false),
    }
}

fn build_pages_inner(
    id: [u8; 16],
    response: &Response,
    compress: bool,
) -> Result<BuiltPages, HandlerError> {
    match response {
        Response::Ok { data } => build_ok_pages(id, data, compress),
        other => {
            let payloads = [other.clone()];
            Ok(BuiltPages {
                pages: encode_pages(id, &payloads)?,
                compressed: false,
                raw_pages: 1,
                sent_pages: 1,
                raw_bytes: 0,
                sent_bytes: 0,
                truncated: false,
            })
        }
    }
}

fn build_ok_pages(id: [u8; 16], data: &str, compress: bool) -> Result<BuiltPages, HandlerError> {
    let raw_pages = page_count(data.len());
    if !compress {
        let (chunks, truncated) = split_pages(data);
        let payloads: Vec<Response> = chunks
            .iter()
            .map(|chunk| Response::Ok {
                data: chunk.clone(),
            })
            .collect();
        return Ok(BuiltPages {
            pages: encode_pages(id, &payloads)?,
            compressed: false,
            raw_pages,
            sent_pages: payloads.len() as u32,
            raw_bytes: data.len() as u32,
            sent_bytes: chunks.iter().map(|chunk| chunk.len() as u32).sum(),
            truncated,
        });
    }

    let (prefix, mut truncated) = truncate_to(data, MAX_RESPONSE_BYTES);
    let mut text = prefix.to_string();
    if truncated {
        text.push_str(TRUNCATION_MARKER);
    }
    let mut compressed = deflate(text.as_bytes());
    let mut pages = page_count(compressed.len());
    if pages > MAX_PAGES as u32 {
        truncated = true;
        let mut low = 0;
        let mut high = prefix.len();
        while high - low > 1 {
            let middle = (low + high) / 2;
            let (candidate, _) = truncate_to(prefix, middle);
            let mut candidate_text = candidate.to_string();
            candidate_text.push_str(TRUNCATION_MARKER);
            if page_count(deflate(candidate_text.as_bytes()).len()) <= MAX_PAGES as u32 {
                low = middle;
            } else {
                high = middle;
            }
        }
        let (candidate, _) = truncate_to(prefix, low);
        text = candidate.to_string();
        text.push_str(TRUNCATION_MARKER);
        compressed = deflate(text.as_bytes());
        pages = page_count(compressed.len());
    }
    if pages >= raw_pages {
        return build_ok_pages(id, data, false);
    }
    let payloads: Vec<Response> = compressed
        .chunks(PAGE_DATA_BYTES)
        .map(|chunk| Response::Compressed {
            data: chunk.to_vec(),
        })
        .collect();
    Ok(BuiltPages {
        pages: encode_pages(id, &payloads)?,
        compressed: true,
        raw_pages,
        sent_pages: payloads.len() as u32,
        raw_bytes: data.len() as u32,
        sent_bytes: compressed.len() as u32,
        truncated,
    })
}

fn encode_pages(id: [u8; 16], payloads: &[Response]) -> Result<Vec<PageText>, HandlerError> {
    let pages = payloads.len() as u8;
    let mut result = Vec::with_capacity(payloads.len());
    for (index, payload) in payloads.iter().enumerate() {
        let page = index as u8 + 1;
        let envelope = Envelope {
            kind: Kind::Response,
            flags: Flags::new(0).with(Flags::LAST_PAGE, page == pages),
            id,
            token: ZERO_TOKEN,
            page,
            pages,
            body: Body::Response(payload.clone()).encode()?,
        };
        result.push(PageText {
            page,
            pages,
            text: envelope.encode()?,
        });
    }
    Ok(result)
}

fn page_count(bytes: usize) -> u32 {
    bytes.div_ceil(PAGE_DATA_BYTES) as u32
}

fn truncate_to(data: &str, max: usize) -> (&str, bool) {
    if data.len() <= max {
        return (data, false);
    }
    let mut end = max;
    while !data.is_char_boundary(end) {
        end -= 1;
    }
    (&data[..end], true)
}

fn deflate(data: &[u8]) -> Vec<u8> {
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::new(6));
    encoder
        .write_all(data)
        .expect("writing to a Vec cannot fail");
    encoder.finish().expect("writing to a Vec cannot fail")
}

fn split_pages(data: &str) -> (Vec<String>, bool) {
    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut current_len = 0;
    for character in data.chars() {
        let width = character.len_utf8();
        if current_len + width > PAGE_DATA_BYTES {
            chunks.push(std::mem::take(&mut current));
            current_len = 0;
        }
        current.push(character);
        current_len += width;
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    if chunks.is_empty() {
        chunks.push(String::new());
    }
    let mut truncated = false;
    if chunks.len() > MAX_PAGES {
        chunks.truncate(MAX_PAGES);
        truncated = true;
        if let Some(last) = chunks.last_mut() {
            let keep = PAGE_DATA_BYTES - TRUNCATION_MARKER.len();
            let mut marker = String::new();
            for character in last.chars() {
                if marker.len() + character.len_utf8() > keep {
                    break;
                }
                marker.push(character);
            }
            marker.push_str(TRUNCATION_MARKER);
            *last = marker;
        }
    }
    (chunks, truncated)
}

fn command_label(command: &Command) -> &'static str {
    match command {
        Command::Ls { .. } => "ls",
        Command::Cat { .. } => "cat",
        Command::Mkdir { .. } => "mkdir",
        Command::Write { .. } => "write",
        Command::Rm { .. } => "rm",
        Command::Chat { .. } => "chat",
        Command::History { .. } => "history",
        Command::Chmod { .. } => "chmod",
        Command::Grant { .. } => "grant",
        Command::Revoke { .. } => "revoke",
        Command::Page { .. } => "page",
        Command::Whoami => "whoami",
        Command::Logout => "logout",
        Command::Caps { .. } => "caps",
    }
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
    #[error("send blocked: {0}")]
    Blocked(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{BatchItem, FakeTransport, SentMemo, TxId};
    use std::sync::atomic::{AtomicUsize, Ordering};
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
            let transport = FakeTransport::new("u1coordinator");
            Self::with(config, Arc::new(transport.clone()), transport)
        }

        fn flaky(config: HandlerConfig) -> Self {
            let recorder = FakeTransport::new("u1coordinator");
            let transport = FlakyTransport::new(recorder.clone(), 1);
            Self::with(config, Arc::new(transport), recorder)
        }

        fn with(
            config: HandlerConfig,
            transport: Arc<dyn MemoTransport>,
            recorder: FakeTransport,
        ) -> Self {
            let dir = tempdir().unwrap();
            let store = Store::open(&dir.path().join("zatboard.db")).unwrap();
            let identity = Identity::new(store.clone());
            let handler = Handler::new(identity.clone(), store.clone(), transport, config);
            Self {
                _dir: dir,
                handler,
                transport: recorder,
                identity,
                store,
            }
        }

        async fn sent(&self) -> Vec<crate::transport::SentMemo> {
            self.transport.sent().await
        }
    }

    struct FlakyTransport {
        inner: FakeTransport,
        remaining_failures: AtomicUsize,
    }

    impl FlakyTransport {
        fn new(inner: FakeTransport, failures: usize) -> Self {
            Self {
                inner,
                remaining_failures: AtomicUsize::new(failures),
            }
        }
    }

    #[async_trait::async_trait]
    impl MemoTransport for FlakyTransport {
        async fn own_address(&self) -> Result<String, TransportError> {
            self.inner.own_address().await
        }

        async fn balance_zat(&self) -> Result<u64, TransportError> {
            self.inner.balance_zat().await
        }

        async fn synced_height(&self) -> Result<u32, TransportError> {
            self.inner.synced_height().await
        }

        async fn block_hash(&self, height: u32) -> Result<[u8; 32], TransportError> {
            self.inner.block_hash(height).await
        }

        async fn sync(&self) -> Result<(), TransportError> {
            self.inner.sync().await
        }

        async fn received_since(&self, height: u32) -> Result<Vec<InboundMemo>, TransportError> {
            self.inner.received_since(height).await
        }

        async fn send(&self, to: &str, memo: &[u8]) -> Result<TxId, TransportError> {
            self.send_many(&[BatchItem {
                to: to.to_string(),
                memo: memo.to_vec(),
            }])
            .await
        }

        async fn send_many(&self, items: &[BatchItem]) -> Result<TxId, TransportError> {
            let remaining = self.remaining_failures.load(Ordering::SeqCst);
            if remaining > 0 {
                self.remaining_failures
                    .store(remaining - 1, Ordering::SeqCst);
                return Err(TransportError::Wallet("injected send failure".to_string()));
            }
            self.inner.send_many(items).await
        }
    }

    struct ProtocolTransport {
        inner: FakeTransport,
        txids: Vec<String>,
    }

    #[async_trait::async_trait]
    impl MemoTransport for ProtocolTransport {
        async fn own_address(&self) -> Result<String, TransportError> {
            self.inner.own_address().await
        }

        async fn balance_zat(&self) -> Result<u64, TransportError> {
            self.inner.balance_zat().await
        }

        async fn synced_height(&self) -> Result<u32, TransportError> {
            self.inner.synced_height().await
        }

        async fn block_hash(&self, height: u32) -> Result<[u8; 32], TransportError> {
            self.inner.block_hash(height).await
        }

        async fn sync(&self) -> Result<(), TransportError> {
            self.inner.sync().await
        }

        async fn received_since(&self, height: u32) -> Result<Vec<InboundMemo>, TransportError> {
            self.inner.received_since(height).await
        }

        async fn send(&self, to: &str, memo: &[u8]) -> Result<TxId, TransportError> {
            self.inner.send(to, memo).await
        }

        async fn send_many(&self, _items: &[BatchItem]) -> Result<TxId, TransportError> {
            Err(TransportError::Protocol {
                count: self.txids.len(),
                txids: self.txids.clone(),
            })
        }
    }

    struct ClassTransport {
        inner: FakeTransport,
        mode: &'static str,
    }

    #[async_trait::async_trait]
    impl MemoTransport for ClassTransport {
        async fn own_address(&self) -> Result<String, TransportError> {
            self.inner.own_address().await
        }

        async fn balance_zat(&self) -> Result<u64, TransportError> {
            self.inner.balance_zat().await
        }

        async fn synced_height(&self) -> Result<u32, TransportError> {
            self.inner.synced_height().await
        }

        async fn block_hash(&self, height: u32) -> Result<[u8; 32], TransportError> {
            self.inner.block_hash(height).await
        }

        async fn sync(&self) -> Result<(), TransportError> {
            self.inner.sync().await
        }

        async fn received_since(&self, height: u32) -> Result<Vec<InboundMemo>, TransportError> {
            self.inner.received_since(height).await
        }

        async fn send(&self, to: &str, memo: &[u8]) -> Result<TxId, TransportError> {
            if self.mode == "recipient" && to == "u1bad" {
                return Err(TransportError::Recipient("bad recipient".to_string()));
            }
            self.inner.send(to, memo).await
        }

        async fn send_many(&self, items: &[BatchItem]) -> Result<TxId, TransportError> {
            match self.mode {
                "recipient" => {
                    if items.iter().any(|item| item.to == "u1bad") {
                        Err(TransportError::Recipient("bad recipient".to_string()))
                    } else {
                        self.inner.send_many(items).await
                    }
                }
                "ambiguous" => Err(TransportError::Ambiguous("unknown".to_string())),
                "wallet" => Err(TransportError::Wallet("no funds".to_string())),
                "request" => Err(TransportError::Request("bad request".to_string())),
                _ => self.inner.send_many(items).await,
            }
        }
    }

    fn config() -> HandlerConfig {
        HandlerConfig {
            daily_challenge_limit: 100,
            hourly_command_limit: 60,
            failed_attempt_limit: 3,
            lockout_seconds: 3600,
            balance_floor_zat: 0,
            max_monthly_fee_zat: 0,
            outbox_batch_size: 16,
            compression_enabled: false,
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
        fixture.handler.flush_outbox().await.unwrap();
        let sent = fixture.sent().await;
        response(&text(sent.last().expect("a command response was sent")))
    }

    async fn deliver(fixture: &Fixture, token: [u8; 16], id: [u8; 16], command: Command) {
        fixture
            .handler
            .handle(
                &memo(Kind::Command, id, token, Body::Command(command)),
                2_000,
            )
            .await
            .unwrap();
    }

    fn page_payloads(sent: &[SentMemo], id: [u8; 16]) -> Vec<(u8, u8, bool, String)> {
        let mut pages: Vec<(u8, u8, bool, String)> = sent
            .iter()
            .filter_map(|memo| {
                let envelope = Envelope::decode(&text(memo)).ok()?;
                if envelope.id != id {
                    return None;
                }
                let Body::Response(Response::Ok { data }) = Body::decode(&envelope.body).ok()?
                else {
                    return None;
                };
                Some((
                    envelope.page,
                    envelope.pages,
                    envelope.flags.bits() & Flags::LAST_PAGE != 0,
                    data,
                ))
            })
            .collect();
        pages.sort_by_key(|page| page.0);
        pages
    }

    fn page_responses(sent: &[SentMemo], id: [u8; 16]) -> Vec<Response> {
        let mut pages: Vec<(u8, Response)> = sent
            .iter()
            .filter_map(|memo| {
                let envelope = Envelope::decode(&text(memo)).ok()?;
                if envelope.id != id {
                    return None;
                }
                let Body::Response(response) = Body::decode(&envelope.body).ok()? else {
                    return None;
                };
                Some((envelope.page, response))
            })
            .collect();
        pages.sort_by_key(|(page, _)| *page);
        pages.into_iter().map(|(_, response)| response).collect()
    }

    fn inflate_responses(responses: &[Response]) -> String {
        use std::io::Read;
        let mut bytes = Vec::new();
        for response in responses {
            let Response::Compressed { data } = response else {
                panic!("expected a compressed page");
            };
            bytes.extend_from_slice(data);
        }
        let mut decoder = flate2::read::DeflateDecoder::new(bytes.as_slice());
        let mut text = String::new();
        decoder.read_to_string(&mut text).unwrap();
        text
    }

    fn compressed_page_text(built: &BuiltPages) -> String {
        let responses: Vec<Response> = built
            .pages
            .iter()
            .map(|page| {
                let envelope = Envelope::decode(&page.text).unwrap();
                let Body::Response(response) = Body::decode(&envelope.body).unwrap() else {
                    panic!("expected a response page");
                };
                response
            })
            .collect();
        inflate_responses(&responses)
    }

    fn high_entropy(length: usize) -> String {
        let mut seed = 7u32;
        (0..length)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                char::from(b'!' + (seed % 94) as u8)
            })
            .collect()
    }

    async fn fill_board(fixture: &Fixture, token: [u8; 16]) {
        for index in 0..12u8 {
            run(
                fixture,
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
    async fn chat_and_history_reach_the_board() {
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
                    text: "hello".to_string(),
                },
            )
            .await,
            Response::Ok {
                data: "posted".to_string(),
            }
        );
        let history = run(
            &fixture,
            token,
            [49; 16],
            Command::History {
                path: "/board".to_string(),
                limit: 10,
                before: None,
            },
        )
        .await;
        let Response::Ok { data } = history else {
            panic!("expected a history response");
        };
        assert!(data.contains("hello"));
        assert!(data.contains("alice"));
    }

    #[tokio::test]
    async fn a_large_listing_is_paged() {
        let fixture = Fixture::new(config());
        board(&fixture);
        let (_, token) = session(&fixture, ALICE, "alice");
        fill_board(&fixture, token).await;
        let id = [80; 16];
        deliver(
            &fixture,
            token,
            id,
            Command::Ls {
                path: "/board".to_string(),
            },
        )
        .await;
        fixture.handler.flush_outbox().await.unwrap();
        let sent = fixture.sent().await;
        let pages = page_payloads(&sent, id);
        assert!(pages.len() > 1);
        let total = pages[0].1;
        assert_eq!(total as usize, pages.len());
        assert_eq!(pages[0].0, 1);
        assert!(pages.last().unwrap().2);
        let mut assembled = String::new();
        for (page, count, last, data) in &pages {
            assert_eq!(*count, total);
            assert_eq!(*last, *page == total);
            assembled.push_str(data);
        }
        assert!(assembled.contains(&"a".repeat(30)));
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
        fixture.handler.flush_outbox().await.unwrap();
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
        fixture.handler.flush_outbox().await.unwrap();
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
        fixture.handler.flush_outbox().await.unwrap();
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
        fixture.handler.flush_outbox().await.unwrap();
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
        let cached = build_pages(
            [8; 16],
            Response::Ok {
                data: "cached".to_string(),
            },
            false,
        )
        .unwrap();
        let cached = cached.pages[0].text.clone();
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
        fixture.handler.flush_outbox().await.unwrap();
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
        fixture.handler.flush_outbox().await.unwrap();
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
        fixture.handler.flush_outbox().await.unwrap();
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
        fixture.handler.flush_outbox().await.unwrap();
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
        fixture.handler.flush_outbox().await.unwrap();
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
        fixture.handler.flush_outbox().await.unwrap();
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

    #[tokio::test]
    async fn the_outbox_retries_a_failed_page_and_sends_it_once() {
        let fixture = Fixture::flaky(config());
        board(&fixture);
        let (_, token) = session(&fixture, ALICE, "alice");
        deliver(&fixture, token, [90; 16], Command::Whoami).await;

        let first = fixture.handler.flush_outbox().await.unwrap();
        assert_eq!(first.sent, 0);
        assert_eq!(first.pending, 1);
        assert!(fixture.sent().await.is_empty());

        let second = fixture.handler.flush_outbox().await.unwrap();
        assert_eq!(second.sent, 1);
        assert_eq!(second.pending, 0);
        assert_eq!(fixture.sent().await.len(), 1);

        let third = fixture.handler.flush_outbox().await.unwrap();
        assert_eq!(third.sent, 0);
        assert_eq!(fixture.sent().await.len(), 1);
    }

    #[tokio::test]
    async fn the_outbox_stops_below_the_balance_floor() {
        let fixture = Fixture::new(HandlerConfig {
            balance_floor_zat: 10_000,
            ..config()
        });
        board(&fixture);
        let (_, token) = session(&fixture, ALICE, "alice");
        deliver(&fixture, token, [91; 16], Command::Whoami).await;

        let blocked = fixture.handler.flush_outbox().await.unwrap();
        assert!(blocked.blocked);
        assert_eq!(blocked.sent, 0);
        assert_eq!(blocked.pending, 1);
        assert!(fixture.sent().await.is_empty());

        fixture.transport.set_balance(10_000).await;
        let at_floor = fixture.handler.flush_outbox().await.unwrap();
        assert!(at_floor.blocked);

        fixture.transport.set_balance(30_000).await;
        let sent = fixture.handler.flush_outbox().await.unwrap();
        assert!(!sent.blocked);
        assert_eq!(sent.sent, 1);
        assert_eq!(fixture.sent().await.len(), 1);
    }

    #[test]
    fn utc_month_bounds_returns_the_month_start_and_key() {
        assert_eq!(utc_month_bounds(0), (0, 197_001));
        assert_eq!(utc_month_bounds(1_700_000_000), (1_698_796_800, 202_311));
        assert_eq!(utc_month_bounds(1_709_208_000), (1_706_745_600, 202_402));
        assert_eq!(utc_month_bounds(1_798_761_600), (1_798_761_600, 202_701));
    }

    #[tokio::test]
    async fn a_successful_batch_records_a_spend() {
        let fixture = Fixture::new(config());
        board(&fixture);
        let (_, token) = session(&fixture, ALICE, "alice");
        deliver(&fixture, token, [92; 16], Command::Whoami).await;

        let report = fixture.handler.flush_outbox().await.unwrap();
        assert_eq!(report.sent, 1);
        let sent = fixture.sent().await;
        let spends = fixture.store.unreconciled_spends(0).unwrap();
        assert_eq!(spends.len(), 1);
        assert_eq!(spends[0].txid, sent[0].txid.0);
        assert_eq!(spends[0].pages, 1);
        assert_eq!(spends[0].fee_est_zat, 20_000);
        assert_eq!(spends[0].reason, "outbox");
    }

    #[tokio::test]
    async fn a_multi_transaction_protocol_result_records_each_txid() {
        let recorder = FakeTransport::new("u1coordinator");
        let fixture = Fixture::with(
            config(),
            Arc::new(ProtocolTransport {
                inner: recorder.clone(),
                txids: vec!["tx-a".to_string(), "tx-b".to_string()],
            }),
            recorder,
        );
        board(&fixture);
        let (_, token) = session(&fixture, ALICE, "alice");
        deliver(&fixture, token, [93; 16], Command::Whoami).await;

        let report = fixture.handler.flush_outbox().await.unwrap();
        assert_eq!(report.sent, 1);
        let spends = fixture.store.unreconciled_spends(0).unwrap();
        assert_eq!(spends.len(), 2);
        let mut pages: Vec<u32> = spends.iter().map(|spend| spend.pages).collect();
        pages.sort();
        assert_eq!(pages, vec![0, 1]);
        assert!(spends.iter().any(|spend| spend.txid == "tx-a"));
        assert!(spends.iter().any(|spend| spend.txid == "tx-b"));
    }

    #[tokio::test]
    async fn an_empty_protocol_result_backs_off_without_recording_a_spend() {
        let recorder = FakeTransport::new("u1coordinator");
        let fixture = Fixture::with(
            config(),
            Arc::new(ProtocolTransport {
                inner: recorder.clone(),
                txids: Vec::new(),
            }),
            recorder,
        );
        board(&fixture);
        let (_, token) = session(&fixture, ALICE, "alice");
        deliver(&fixture, token, [94; 16], Command::Whoami).await;

        let report = fixture.handler.flush_outbox().await.unwrap();
        assert_eq!(report.sent, 0);
        assert_eq!(report.pending, 1);
        assert_eq!(report.protocol_warnings, 1);
        assert!(report.last_error.is_some());
        assert!(fixture.store.queued_outbox().unwrap().is_empty());
        assert!(fixture.store.unreconciled_spends(0).unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_monthly_ceiling_blocks_and_zero_disables_it() {
        let fixture = Fixture::new(HandlerConfig {
            max_monthly_fee_zat: 19_999,
            ..config()
        });
        board(&fixture);
        let (_, token) = session(&fixture, ALICE, "alice");
        deliver(&fixture, token, [95; 16], Command::Whoami).await;
        let blocked = fixture.handler.flush_outbox().await.unwrap();
        assert!(blocked.blocked);
        assert_eq!(blocked.sent, 0);
        assert_eq!(blocked.pending, 1);
        assert_eq!(
            blocked.last_error.as_deref(),
            Some("monthly fee ceiling reached")
        );
        assert!(fixture.sent().await.is_empty());

        let at_limit = Fixture::new(HandlerConfig {
            max_monthly_fee_zat: 20_000,
            ..config()
        });
        board(&at_limit);
        let (_, token) = session(&at_limit, ALICE, "alice");
        deliver(&at_limit, token, [96; 16], Command::Whoami).await;
        let allowed = at_limit.handler.flush_outbox().await.unwrap();
        assert!(!allowed.blocked);
        assert_eq!(allowed.sent, 1);

        let disabled = Fixture::new(config());
        board(&disabled);
        let (_, token) = session(&disabled, ALICE, "alice");
        deliver(&disabled, token, [97; 16], Command::Whoami).await;
        let open = disabled.handler.flush_outbox().await.unwrap();
        assert!(!open.blocked);
        assert_eq!(open.sent, 1);
        assert_eq!(open.month_ceiling_zat, 0);
    }

    #[tokio::test]
    async fn the_monthly_alert_fires_once_per_month() {
        let fixture = Fixture::new(HandlerConfig {
            max_monthly_fee_zat: 100_000,
            ..config()
        });
        fixture
            .store
            .record_sent_batch(&[], &["seed-tx".to_string()], 60_000, 10, "outbox", now())
            .unwrap();
        board(&fixture);
        let (_, token) = session(&fixture, ALICE, "alice");

        deliver(&fixture, token, [99; 16], Command::Whoami).await;
        let first = fixture.handler.flush_outbox().await.unwrap();
        assert!(first.month_alert);
        assert_eq!(first.sent, 1);

        deliver(&fixture, token, [100; 16], Command::Whoami).await;
        let second = fixture.handler.flush_outbox().await.unwrap();
        assert!(!second.month_alert);
        assert_eq!(second.sent, 1);
    }

    #[tokio::test]
    async fn a_direct_send_records_a_spend() {
        let fixture = Fixture::new(config());
        fixture
            .handler
            .handle(
                &register_memo([98; 16], ALICE, "alice", "BADBADBADB"),
                2_000,
            )
            .await
            .unwrap();

        assert_eq!(fixture.sent().await.len(), 1);
        let spends = fixture.store.unreconciled_spends(0).unwrap();
        assert_eq!(spends.len(), 1);
        assert_eq!(spends[0].reason, "direct");
        assert_eq!(spends[0].pages, 1);
        assert_eq!(spends[0].fee_est_zat, 20_000);
    }

    #[tokio::test]
    async fn reconcile_fees_fills_the_actual_fee() {
        let fixture = Fixture::new(config());
        fixture
            .store
            .record_sent_batch(&[], &["tx-real".to_string()], 20_000, 1, "outbox", 100)
            .unwrap();
        fixture
            .transport
            .push_sent_fee("tx-real", 21_000, 100)
            .await;

        let reconciled = fixture.handler.reconcile_fees(100).await.unwrap();
        assert_eq!(reconciled, 1);
        assert!(fixture.store.unreconciled_spends(0).unwrap().is_empty());
        assert_eq!(fixture.store.month_spend(0).unwrap(), 21_000);
    }

    #[tokio::test]
    async fn three_queued_replies_go_out_in_one_batch() {
        let fixture = Fixture::new(config());
        board(&fixture);
        let (_, alice) = session(&fixture, ALICE, "alice");
        let (_, bob) = session(&fixture, BOB, "bob");
        let (_, carol) = session(&fixture, "u1carol", "carol");
        deliver(&fixture, alice, [30; 16], Command::Whoami).await;
        deliver(&fixture, bob, [31; 16], Command::Whoami).await;
        deliver(&fixture, carol, [32; 16], Command::Whoami).await;

        let report = fixture.handler.flush_outbox().await.unwrap();
        assert_eq!(report.sent, 3);
        assert_eq!(report.batches, 1);
        let sent = fixture.sent().await;
        assert_eq!(sent.len(), 3);
        assert!(sent.iter().all(|memo| memo.txid == sent[0].txid));
    }

    #[tokio::test]
    async fn a_protocol_result_marks_the_batch_sent_without_resending() {
        let recorder = FakeTransport::new("u1coordinator");
        let fixture = Fixture::with(
            config(),
            Arc::new(ProtocolTransport {
                inner: recorder.clone(),
                txids: vec!["tx-a".to_string(), "tx-b".to_string()],
            }),
            recorder,
        );
        board(&fixture);
        let (_, token) = session(&fixture, ALICE, "alice");
        deliver(&fixture, token, [33; 16], Command::Whoami).await;

        let first = fixture.handler.flush_outbox().await.unwrap();
        assert_eq!(first.sent, 1);
        assert_eq!(first.batches, 1);
        assert_eq!(first.protocol_warnings, 1);
        assert_eq!(fixture.store.pending_outbox().unwrap(), 0);

        let second = fixture.handler.flush_outbox().await.unwrap();
        assert_eq!(second.sent, 0);
        assert_eq!(second.batches, 0);
    }

    fn class_fixture(mode: &'static str) -> Fixture {
        let recorder = FakeTransport::new("u1coordinator");
        Fixture::with(
            config(),
            Arc::new(ClassTransport {
                inner: recorder.clone(),
                mode,
            }),
            recorder,
        )
    }

    #[tokio::test]
    async fn a_recipient_failure_isolates_the_bad_page() {
        let fixture = class_fixture("recipient");
        board(&fixture);
        let (_, alice) = session(&fixture, ALICE, "alice");
        let (_, bob) = session(&fixture, BOB, "bob");
        let (_, bad) = session(&fixture, "u1bad", "bad");
        deliver(&fixture, alice, [34; 16], Command::Whoami).await;
        deliver(&fixture, bob, [35; 16], Command::Whoami).await;
        deliver(&fixture, bad, [36; 16], Command::Whoami).await;

        for _ in 0..5 {
            fixture.handler.flush_outbox().await.unwrap();
            fixture.store.clear_outbox_backoff().unwrap();
        }
        assert_eq!(fixture.store.dead_outbox().unwrap(), 1);
        assert_eq!(fixture.store.pending_outbox().unwrap(), 0);
        assert_eq!(fixture.sent().await.len(), 2);
    }

    #[tokio::test]
    async fn an_ambiguous_failure_requeues_without_individual_send() {
        let fixture = class_fixture("ambiguous");
        board(&fixture);
        let (_, token) = session(&fixture, ALICE, "alice");
        deliver(&fixture, token, [37; 16], Command::Whoami).await;

        let report = fixture.handler.flush_outbox().await.unwrap();
        assert_eq!(report.sent, 0);
        assert_eq!(report.pending, 1);
        assert_eq!(report.dead, 0);
        assert!(report.last_error.is_some());
        assert!(fixture.sent().await.is_empty());
    }

    #[tokio::test]
    async fn a_request_failure_marks_nothing() {
        let fixture = class_fixture("request");
        board(&fixture);
        let (_, token) = session(&fixture, ALICE, "alice");
        deliver(&fixture, token, [38; 16], Command::Whoami).await;

        let report = fixture.handler.flush_outbox().await.unwrap();
        assert_eq!(report.sent, 0);
        assert_eq!(report.pending, 1);
        assert_eq!(report.dead, 0);
        assert!(fixture.sent().await.is_empty());
    }

    #[tokio::test]
    async fn persistent_transient_failure_escalates_to_individual_sends() {
        let fixture = class_fixture("wallet");
        board(&fixture);
        let (_, token) = session(&fixture, ALICE, "alice");
        deliver(&fixture, token, [39; 16], Command::Whoami).await;
        let ids: Vec<i64> = fixture
            .store
            .queued_outbox_batch(16)
            .unwrap()
            .iter()
            .map(|page| page.id)
            .collect();
        fixture.store.record_attempt_many(&ids, 0).unwrap();
        fixture.store.record_attempt_many(&ids, 0).unwrap();
        fixture.store.record_attempt_many(&ids, 0).unwrap();
        fixture.store.record_attempt_many(&ids, 0).unwrap();
        fixture.store.record_attempt_many(&ids, 0).unwrap();

        let report = fixture.handler.flush_outbox().await.unwrap();
        assert_eq!(report.sent, 1);
        assert_eq!(report.pending, 0);
        assert_eq!(fixture.sent().await.len(), 1);
    }

    #[test]
    fn an_oversized_payload_is_capped_with_a_marker() {
        let data = "y".repeat(20_000);
        let (chunks, truncated) = split_pages(&data);
        assert_eq!(chunks.len(), MAX_PAGES);
        assert!(truncated);
        assert!(chunks.last().unwrap().ends_with(TRUNCATION_MARKER));
        assert!(chunks.iter().all(|chunk| chunk.len() <= PAGE_DATA_BYTES));
    }

    #[test]
    fn paging_splits_on_character_boundaries() {
        let data = "é".repeat(400);
        let (chunks, truncated) = split_pages(&data);
        assert!(!truncated);
        assert!(chunks.len() > 1);
        assert!(chunks.iter().all(|chunk| chunk.len() <= PAGE_DATA_BYTES));
        assert_eq!(chunks.concat(), data);
    }

    #[tokio::test]
    async fn a_five_kilobyte_history_arrives_complete() {
        let fixture = Fixture::new(HandlerConfig {
            hourly_command_limit: 500,
            ..config()
        });
        board(&fixture);
        let (_, token) = session(&fixture, ALICE, "alice");
        let body = "z".repeat(42);
        for index in 0..92u8 {
            run(
                &fixture,
                token,
                [100 + index; 16],
                Command::Chat {
                    path: "/board".to_string(),
                    text: format!("{body}{index:02}"),
                },
            )
            .await;
        }
        let id = [210; 16];
        deliver(
            &fixture,
            token,
            id,
            Command::History {
                path: "/board".to_string(),
                limit: 200,
                before: None,
            },
        )
        .await;
        fixture.handler.flush_outbox().await.unwrap();
        let pages = page_payloads(&fixture.sent().await, id);
        let assembled: String = pages.iter().map(|(_, _, _, data)| data.as_str()).collect();
        assert!(pages.len() > 1);
        assert!(assembled.len() > 5_000);
        assert!(assembled.contains(&format!("{body}00")));
        assert!(assembled.contains(&format!("{body}91")));
    }

    #[test]
    fn a_five_kilobyte_payload_survives_paging() {
        let data = "x".repeat(5_000);
        let (chunks, truncated) = split_pages(&data);
        assert!(!truncated);
        assert!(chunks.len() > 1);
        assert!(chunks.len() <= MAX_PAGES);
        assert!(chunks.iter().all(|chunk| chunk.len() <= PAGE_DATA_BYTES));
        assert_eq!(chunks.concat(), data);
    }

    #[test]
    fn compressible_text_yields_fewer_pages() {
        let data = "the quick brown fox jumps over the lazy dog. ".repeat(400);
        let raw = build_ok_pages([1; 16], &data, false).unwrap();
        let compressed = build_ok_pages([1; 16], &data, true).unwrap();
        assert!(compressed.compressed);
        assert!(compressed.sent_pages < raw.sent_pages);
        assert_eq!(compressed.raw_pages, raw.raw_pages);
    }

    #[test]
    fn incompressible_data_falls_back_to_raw() {
        let data = high_entropy(500);
        let built = build_ok_pages([2; 16], &data, true).unwrap();
        assert!(!built.compressed);
        for page in &built.pages {
            let envelope = Envelope::decode(&page.text).unwrap();
            assert!(matches!(
                Body::decode(&envelope.body).unwrap(),
                Body::Response(Response::Ok { .. })
            ));
        }
    }

    #[test]
    fn a_twenty_page_raw_response_that_fits_sixteen_compressed_stays_compressed() {
        let target = 20 * PAGE_DATA_BYTES;
        let noise = high_entropy(target);
        let mut chosen = None;
        for prefix in 0..=target {
            let mut bytes = Vec::with_capacity(target);
            bytes.resize(prefix, b'a');
            bytes.extend_from_slice(&noise.as_bytes()[prefix..]);
            if page_count(deflate(&bytes).len()) == 16 {
                chosen = Some(String::from_utf8(bytes).unwrap());
                break;
            }
        }
        let data = chosen.expect("found a twenty-page payload that compresses to sixteen");
        let raw = build_ok_pages([3; 16], &data, false).unwrap();
        let compressed = build_ok_pages([3; 16], &data, true).unwrap();
        assert_eq!(raw.raw_pages, 20);
        assert!(compressed.compressed);
        assert_eq!(compressed.sent_pages, 16);
    }

    #[test]
    fn sixteen_pages_fit_and_seventeen_truncate() {
        let (exact, truncated) = split_pages(&"x".repeat(16 * PAGE_DATA_BYTES));
        assert_eq!(exact.len(), 16);
        assert!(!truncated);

        let (over, truncated) = split_pages(&"x".repeat(17 * PAGE_DATA_BYTES));
        assert_eq!(over.len(), 16);
        assert!(truncated);
        assert!(over.last().unwrap().ends_with(TRUNCATION_MARKER));

        let built = build_ok_pages([4; 16], &high_entropy(30_000), true).unwrap();
        assert!(built.compressed);
        assert!(built.sent_pages <= 16);
        assert!(built.truncated);
        assert!(built.raw_pages > 16);
    }

    #[test]
    fn a_response_over_32_kib_truncates_before_compression() {
        let data = "a".repeat(MAX_RESPONSE_BYTES + 1_000);
        let built = build_ok_pages([5; 16], &data, true).unwrap();
        assert!(built.compressed);
        assert!(built.truncated);
        let text = compressed_page_text(&built);
        assert!(text.ends_with(TRUNCATION_MARKER));
        assert!(text.len() <= MAX_RESPONSE_BYTES + TRUNCATION_MARKER.len());
    }

    #[test]
    fn a_compressed_response_is_not_cached_but_a_raw_one_is() {
        let fixture = Fixture::new(HandlerConfig {
            compression_enabled: true,
            ..config()
        });
        let (user, _) = session(&fixture, ALICE, "alice");
        let id = [50; 16];
        fixture
            .handler
            .respond(
                &user,
                id,
                Response::Ok {
                    data: "abc".repeat(2_000),
                },
                true,
                "cat",
                2_000,
            )
            .unwrap();
        assert!(fixture
            .store
            .cached_response(user.id, id)
            .unwrap()
            .is_none());
        assert!(!fixture.store.outbox_pages(user.id, id).unwrap().is_empty());

        let raw = [51; 16];
        fixture
            .handler
            .respond(
                &user,
                raw,
                Response::Ok {
                    data: "raw".to_string(),
                },
                false,
                "cat",
                2_000,
            )
            .unwrap();
        assert!(fixture
            .store
            .cached_response(user.id, raw)
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn response_stats_ignore_errors_and_replays() {
        let fixture = Fixture::new(config());
        board(&fixture);
        let (_, token) = session(&fixture, ALICE, "alice");
        deliver(
            &fixture,
            token,
            [52; 16],
            Command::Ls {
                path: "/board".to_string(),
            },
        )
        .await;
        assert_eq!(fixture.store.response_stat_count().unwrap(), 1);
        deliver(
            &fixture,
            token,
            [53; 16],
            Command::Cat {
                path: "/board/missing".to_string(),
            },
        )
        .await;
        assert_eq!(fixture.store.response_stat_count().unwrap(), 1);
        deliver(
            &fixture,
            token,
            [52; 16],
            Command::Ls {
                path: "/board".to_string(),
            },
        )
        .await;
        assert_eq!(fixture.store.response_stat_count().unwrap(), 1);
    }

    #[tokio::test]
    async fn a_capped_session_gets_compressed_pages_and_an_uncapped_one_stays_raw() {
        let fixture = Fixture::new(HandlerConfig {
            hourly_command_limit: 500,
            compression_enabled: true,
            ..config()
        });
        board(&fixture);
        let (_, alice) = session(&fixture, ALICE, "alice");
        let (_, bob) = session(&fixture, BOB, "bob");
        fixture
            .store
            .set_session_caps(token_hash(alice), 1)
            .unwrap();
        let body = "z".repeat(42);
        for index in 0..24u8 {
            run(
                &fixture,
                alice,
                [100 + index; 16],
                Command::Chat {
                    path: "/board".to_string(),
                    text: format!("{body}{index:02}"),
                },
            )
            .await;
        }
        let capped = [70; 16];
        deliver(
            &fixture,
            alice,
            capped,
            Command::History {
                path: "/board".to_string(),
                limit: 200,
                before: None,
            },
        )
        .await;
        let plain = [71; 16];
        deliver(
            &fixture,
            bob,
            plain,
            Command::History {
                path: "/board".to_string(),
                limit: 200,
                before: None,
            },
        )
        .await;
        fixture.handler.flush_outbox().await.unwrap();

        let sent = fixture.sent().await;
        let compressed = page_responses(&sent, capped);
        let raw = page_responses(&sent, plain);
        assert!(!compressed.is_empty());
        assert!(compressed
            .iter()
            .all(|response| matches!(response, Response::Compressed { .. })));
        assert!(raw
            .iter()
            .all(|response| matches!(response, Response::Ok { .. })));
        let raw_text: String = raw
            .iter()
            .map(|response| match response {
                Response::Ok { data } => data.as_str(),
                other => panic!("expected a raw page, got {other:?}"),
            })
            .collect();
        assert_eq!(inflate_responses(&compressed), raw_text);
    }

    #[tokio::test]
    async fn a_caps_command_sets_the_session_capability_without_a_reply() {
        let fixture = Fixture::new(config());
        board(&fixture);
        let (_, token) = session(&fixture, ALICE, "alice");
        deliver(&fixture, token, [110; 16], Command::Caps { bits: 1 }).await;
        assert_eq!(fixture.store.session_caps(token_hash(token)).unwrap(), 1);
        assert!(fixture.sent().await.is_empty());
    }

    #[test]
    fn an_empty_response_falls_back_to_one_raw_page() {
        let built = build_ok_pages([6; 16], "", true).unwrap();
        assert!(!built.compressed);
        assert_eq!(built.sent_pages, 1);
        assert_eq!(built.pages.len(), 1);
    }

    #[tokio::test]
    async fn a_page_request_from_another_user_is_refused() {
        let fixture = Fixture::new(config());
        board(&fixture);
        let (_, alice) = session(&fixture, ALICE, "alice");
        let (_, bob) = session(&fixture, BOB, "bob");
        fill_board(&fixture, alice).await;
        let id = [81; 16];
        deliver(
            &fixture,
            alice,
            id,
            Command::Ls {
                path: "/board".to_string(),
            },
        )
        .await;
        fixture.handler.flush_outbox().await.unwrap();
        let sent_before = fixture.sent().await.len();

        deliver(
            &fixture,
            bob,
            [82; 16],
            Command::Page {
                request_id: id,
                page: 2,
            },
        )
        .await;
        fixture.handler.flush_outbox().await.unwrap();
        let mut sent = fixture.sent().await;
        assert_eq!(sent.len(), sent_before + 1);
        let refusal = sent.pop().unwrap();
        assert_eq!(
            response(&text(&refusal)),
            Response::Err {
                code: ErrorCode::Invalid,
                message: "invalid page".to_string(),
            }
        );

        deliver(
            &fixture,
            alice,
            [83; 16],
            Command::Page {
                request_id: id,
                page: 2,
            },
        )
        .await;
        fixture.handler.flush_outbox().await.unwrap();
        let sent = fixture.sent().await;
        let envelope = Envelope::decode(&text(sent.last().unwrap())).unwrap();
        assert_eq!(envelope.id, id);
        assert_eq!(envelope.page, 2);
    }
}
