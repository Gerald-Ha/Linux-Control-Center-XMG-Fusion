// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! Native, unprivileged Update Center client and in-memory scheduler.
//!
//! The Update Center only informs. It never installs packages and is fully
//! independent from hardware control, privileged helpers, the fan service and
//! any future APT repository. Requests use the public project API key, the
//! central LCC application version (`CARGO_PKG_VERSION`, never the Debian
//! package revision) and a random per-session instance UUID. No state is
//! persisted; the network transport is a short-lived unprivileged Python
//! stdlib child using verified HTTPS with bounded time/size and no redirects.
use crate::model::{APP_VERSION, Language};
use serde_json::{Map, Value, json};
use std::cmp::Ordering;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const UPDATE_ENDPOINT: &str =
    "https://update.gerald-hasani.com/api/updates/v1/updates/check";
pub const UPDATE_PROJECT_ID: &str = "lcc";
pub const UPDATE_CHANNEL: &str = "stable";
pub const UPDATE_CHECK_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);
const UPDATE_API_KEY: &str =
    "upd_4c319da5b71ca52b8b6de8d68827ea8dfb05dbb4a725911028fd217609c401a0";
const CHECKER_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_RESPONSE_BYTES: usize = 16_384;
const MAX_OUTPUT_BYTES: u64 = 65_536;
const UPDATE_CHECKER_SCRIPT: &str = include_str!("../helper/lcc-update-check.py");

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pre: Vec<PreId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PreId {
    Numeric(u64),
    Alpha(String),
}

impl Ord for PreId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::Alpha(_)) => Ordering::Less,
            (Self::Alpha(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::Alpha(a), Self::Alpha(b)) => a.cmp(b),
        }
    }
}
impl PartialOrd for PreId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            })
    }
}
impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn parse_core_number(raw: &str) -> Option<u64> {
    if raw.is_empty()
        || !raw.bytes().all(|b| b.is_ascii_digit())
        || (raw.len() > 1 && raw.starts_with('0'))
    {
        return None;
    }
    raw.parse().ok()
}

/// Strict SemVer 2.0 parser. Build metadata is accepted and ignored for
/// precedence. Invalid inputs return None; no lexicographic comparison is used.
pub fn parse_semver(input: &str) -> Option<SemVer> {
    if input.is_empty() || input.len() > 128 || input.bytes().any(|b| b.is_ascii_whitespace()) {
        return None;
    }
    let (without_build, build) = match input.split_once('+') {
        Some((a, b)) => (a, Some(b)),
        None => (input, None),
    };
    if let Some(build) = build
        && (build.is_empty()
            || !build.split('.').all(|id| {
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            }))
    {
        return None;
    }
    let (core, pre_raw) = match without_build.split_once('-') {
        Some((a, b)) => (a, Some(b)),
        None => (without_build, None),
    };
    let mut parts = core.split('.');
    let major = parse_core_number(parts.next()?)?;
    let minor = parse_core_number(parts.next()?)?;
    let patch = parse_core_number(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    let mut pre = Vec::new();
    if let Some(pre_raw) = pre_raw {
        if pre_raw.is_empty() {
            return None;
        }
        for id in pre_raw.split('.') {
            if id.is_empty()
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                return None;
            }
            if id.bytes().all(|b| b.is_ascii_digit()) {
                if id.len() > 1 && id.starts_with('0') {
                    return None;
                }
                pre.push(PreId::Numeric(id.parse().ok()?));
            } else {
                pre.push(PreId::Alpha(id.to_string()));
            }
        }
    }
    Some(SemVer {
        major,
        minor,
        patch,
        pre,
    })
}

pub fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    Some(parse_semver(a)?.cmp(&parse_semver(b)?))
}

/// Central application version for Update Center requests and display.
/// Intentionally reuses the existing Cargo package version source and never
/// includes the Debian package revision.
pub fn current_app_version() -> &'static str {
    APP_VERSION
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateKind {
    UpToDate,
    UpdateAvailable,
    CriticalUpdate,
    Blocked,
}

impl UpdateKind {
    pub fn is_update_card(self) -> bool {
        matches!(
            self,
            Self::UpdateAvailable | Self::CriticalUpdate | Self::Blocked
        )
    }
    pub fn status_kind(self) -> UpdateStatusKind {
        match self {
            Self::UpToDate => UpdateStatusKind::UpToDate,
            Self::UpdateAvailable => UpdateStatusKind::UpdateAvailable,
            Self::CriticalUpdate => UpdateStatusKind::CriticalUpdate,
            Self::Blocked => UpdateStatusKind::Blocked,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateStatusKind {
    NotChecked,
    Checking,
    UpToDate,
    UpdateAvailable,
    CriticalUpdate,
    Blocked,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateSnapshot {
    pub kind: UpdateKind,
    pub latest_version: Option<String>,
    pub latest_channel: Option<String>,
    pub released_date: Option<String>,
    pub minimum_supported: Option<String>,
    pub critical: bool,
    pub update_link: Option<String>,
    pub notes_url: Option<String>,
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateFailure {
    Timeout,
    Network,
    Tls,
    ResponseTooLarge,
    InvalidJson,
    InvalidResponse,
    ContradictoryResponse,
    InvalidVersion,
    InvalidInstalledVersion,
    Api(&'static str),
    HttpStatus(u16),
    CheckerUnavailable,
    Internal,
}

impl UpdateFailure {
    pub fn log_code(&self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::Network => "network",
            Self::Tls => "tls",
            Self::ResponseTooLarge => "response_too_large",
            Self::InvalidJson => "invalid_json",
            Self::InvalidResponse => "invalid_response",
            Self::ContradictoryResponse => "contradictory_response",
            Self::InvalidVersion => "invalid_version",
            Self::InvalidInstalledVersion => "invalid_installed_version",
            Self::Api(code) => code,
            Self::HttpStatus(_) => "http_status",
            Self::CheckerUnavailable => "checker_unavailable",
            Self::Internal => "internal",
        }
    }
}

pub type UpdateCheckOutcome = Result<UpdateSnapshot, UpdateFailure>;

fn opt_string(obj: &Map<String, Value>, key: &str) -> Result<Option<String>, UpdateFailure> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(UpdateFailure::InvalidResponse),
    }
}

fn opt_bool(obj: &Map<String, Value>, key: &str) -> Result<Option<bool>, UpdateFailure> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(UpdateFailure::InvalidResponse),
    }
}

fn parse_iso_date(raw: &str) -> Option<String> {
    let b = raw.as_bytes();
    if b.len() < 10
        || b[4] != b'-'
        || b[7] != b'-'
        || !b[..4].iter().all(u8::is_ascii_digit)
        || !b[5..7].iter().all(u8::is_ascii_digit)
        || !b[8..10].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    if b.len() > 10 && !matches!(b[10], b'T' | b' ') {
        return None;
    }
    let year: u32 = raw[0..4].parse().ok()?;
    let month: u32 = raw[5..7].parse().ok()?;
    let day: u32 = raw[8..10].parse().ok()?;
    let leap = (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400);
    let days = [0, 31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if !(1..=12).contains(&month) || day == 0 || day > days[month as usize] {
        return None;
    }
    // Validate optional time suffix enough to reject arbitrary trailing text.
    if b.len() > 10 {
        let tail = &raw[10..];
        if !tail.bytes().all(|c| {
            c.is_ascii_digit()
                || matches!(c, b':' | b'.' | b'Z' | b'+' | b'-' | b'T' | b' ')
        }) {
            return None;
        }
    }
    Some(format!("{year:04}-{month:02}-{day:02}"))
}

pub fn format_release_date(lang: Language, date: &str) -> Option<String> {
    let normalized = parse_iso_date(date)?;
    let year: u32 = normalized[0..4].parse().ok()?;
    let month: u32 = normalized[5..7].parse().ok()?;
    let day: u32 = normalized[8..10].parse().ok()?;
    let en = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let de = ["Jan.", "Feb.", "März", "Apr.", "Mai", "Juni", "Juli", "Aug.", "Sep.", "Okt.", "Nov.", "Dez."];
    match lang {
        Language::En => Some(format!("{day} {} {year}", en[(month - 1) as usize])),
        Language::De => Some(format!("{day}. {} {year}", de[(month - 1) as usize])),
    }
}

/// Validate an external HTTP(S) URL before offering a browser action.
/// Only absolute HTTPS URLs with an ASCII host and no userinfo/control bytes
/// are accepted. Rejected URLs are never opened.
pub fn validate_https_url(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s != raw || s.len() < 9 || s.len() > 2048 || !s.starts_with("https://") {
        return None;
    }
    if s.chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return None;
    }
    let rest = &s[8..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host = match authority.rsplit_once(':') {
        Some((h, port)) => {
            if h.is_empty()
                || port.is_empty()
                || port.len() > 5
                || !port.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            h
        }
        None => authority,
    };
    if host.is_empty()
        || host.len() > 253
        || host.starts_with('.')
        || host.ends_with('.')
        || host.contains("..")
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        || !host.contains('.')
    {
        return None;
    }
    Some(s.to_string())
}

fn sanitize_message(raw: Option<String>) -> Option<String> {
    let raw = raw?;
    let mut out = String::new();
    let mut last_ws = false;
    for ch in raw.chars() {
        let mapped = if ch.is_control() || ch.is_whitespace() {
            ' '
        } else {
            ch
        };
        if mapped == ' ' {
            if last_ws {
                continue;
            }
            last_ws = true;
        } else {
            last_ws = false;
        }
        out.push(mapped);
        if out.chars().count() >= 500 {
            break;
        }
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn api_error_code(status: &str) -> Option<&'static str> {
    match status {
        "unknown_project" => Some("api_unknown_project"),
        "invalid_request" => Some("api_invalid_request"),
        "invalid_version" => Some("api_invalid_version"),
        "unauthorized" => Some("api_unauthorized"),
        "forbidden" => Some("api_forbidden"),
        "error" => Some("api_error"),
        "rate_limited" => Some("api_rate_limited"),
        _ => None,
    }
}

const ERROR_STATUSES: [&str; 8] = [
    "unknown_project",
    "invalid_request",
    "invalid_version",
    "unauthorized",
    "forbidden",
    "error",
    "rate_limited",
    "unknown",
];

/// Parse and validate an Update Center response. `status` drives the result;
/// contradictory or malformed version data never produces an update notice.
pub fn parse_api_response(body: &str, installed_version: &str) -> UpdateCheckOutcome {
    let value: Value = serde_json::from_str(body).map_err(|_| UpdateFailure::InvalidJson)?;
    let obj = value.as_object().ok_or(UpdateFailure::InvalidResponse)?;
    let status = obj
        .get("status")
        .and_then(Value::as_str)
        .ok_or(UpdateFailure::InvalidResponse)?;
    if let Some(code) = api_error_code(status) {
        return Err(UpdateFailure::Api(code));
    }
    if ERROR_STATUSES.contains(&status) {
        return Err(UpdateFailure::Api("api_error"));
    }
    if !matches!(status, "up_to_date" | "update_available" | "blocked") {
        return Err(UpdateFailure::Api("api_unknown_status"));
    }
    let installed =
        parse_semver(installed_version).ok_or(UpdateFailure::InvalidInstalledVersion)?;

    if let Some(current) = obj.get("current")
        && !current.is_null()
    {
        let cur = current.as_object().ok_or(UpdateFailure::InvalidResponse)?;
        if let Some(v) = opt_string(cur, "version")? {
            let parsed = parse_semver(&v).ok_or(UpdateFailure::InvalidVersion)?;
            if parsed != installed {
                return Err(UpdateFailure::ContradictoryResponse);
            }
        }
    }

    let latest_obj = match obj.get("latest") {
        None | Some(Value::Null) => None,
        Some(Value::Object(m)) => Some(m),
        Some(_) => return Err(UpdateFailure::InvalidResponse),
    };
    let update_obj = match obj.get("update") {
        None | Some(Value::Null) => None,
        Some(Value::Object(m)) => Some(m),
        Some(_) => return Err(UpdateFailure::InvalidResponse),
    };

    let latest_ver_raw = latest_obj
        .map(|m| opt_string(m, "version"))
        .transpose()?
        .flatten();
    let update_ver_raw = update_obj
        .map(|m| opt_string(m, "latest_version"))
        .transpose()?
        .flatten();
    let mut latest_version: Option<String> = None;
    let mut latest_parsed: Option<SemVer> = None;
    match (latest_ver_raw, update_ver_raw) {
        (Some(a), Some(b)) => {
            let pa = parse_semver(&a).ok_or(UpdateFailure::InvalidVersion)?;
            let pb = parse_semver(&b).ok_or(UpdateFailure::InvalidVersion)?;
            if pa != pb {
                return Err(UpdateFailure::ContradictoryResponse);
            }
            latest_version = Some(a);
            latest_parsed = Some(pa);
        }
        (Some(a), None) => {
            let pa = parse_semver(&a).ok_or(UpdateFailure::InvalidVersion)?;
            latest_version = Some(a);
            latest_parsed = Some(pa);
        }
        (None, Some(b)) => {
            let pb = parse_semver(&b).ok_or(UpdateFailure::InvalidVersion)?;
            latest_version = Some(b);
            latest_parsed = Some(pb);
        }
        (None, None) => {}
    }

    let latest_channel = latest_obj
        .map(|m| opt_string(m, "channel"))
        .transpose()?
        .flatten()
        .filter(|c| matches!(c.as_str(), "stable" | "beta"));
    let latest_released = latest_obj
        .map(|m| opt_string(m, "released_at"))
        .transpose()?
        .flatten()
        .and_then(|s| parse_iso_date(&s));
    let update_released = update_obj
        .map(|m| opt_string(m, "released_at"))
        .transpose()?
        .flatten()
        .and_then(|s| parse_iso_date(&s));
    let minimum_raw = update_obj
        .map(|m| opt_string(m, "minimum_supported"))
        .transpose()?
        .flatten();
    let minimum_parsed = match minimum_raw.as_deref() {
        Some(v) => Some(parse_semver(v).ok_or(UpdateFailure::InvalidVersion)?),
        None => None,
    };
    let critical = update_obj
        .map(|m| opt_bool(m, "critical"))
        .transpose()?
        .flatten()
        .unwrap_or(false);
    let update_link = update_obj
        .map(|m| opt_string(m, "update_link"))
        .transpose()?
        .flatten()
        .and_then(|s| validate_https_url(&s));
    let notes_url = update_obj
        .map(|m| opt_string(m, "notes_url"))
        .transpose()?
        .flatten()
        .and_then(|s| validate_https_url(&s));
    let message = sanitize_message(
        update_obj
            .map(|m| opt_string(m, "message"))
            .transpose()?
            .flatten()
            .or(opt_string(obj, "message")?),
    );

    let kind = match status {
        "up_to_date" => {
            if let Some(latest) = &latest_parsed
                && latest > &installed
            {
                return Err(UpdateFailure::ContradictoryResponse);
            }
            if let Some(min) = &minimum_parsed
                && min > &installed
            {
                return Err(UpdateFailure::ContradictoryResponse);
            }
            UpdateKind::UpToDate
        }
        "update_available" => {
            let latest = latest_parsed.ok_or(UpdateFailure::InvalidResponse)?;
            if latest <= installed {
                return Err(UpdateFailure::ContradictoryResponse);
            }
            if let Some(min) = &minimum_parsed
                && min > &installed
            {
                return Err(UpdateFailure::ContradictoryResponse);
            }
            if critical {
                UpdateKind::CriticalUpdate
            } else {
                UpdateKind::UpdateAvailable
            }
        }
        "blocked" => {
            let latest = latest_parsed.ok_or(UpdateFailure::InvalidResponse)?;
            if latest <= installed {
                return Err(UpdateFailure::ContradictoryResponse);
            }
            if let Some(min) = &minimum_parsed
                && min <= &installed
            {
                return Err(UpdateFailure::ContradictoryResponse);
            }
            UpdateKind::Blocked
        }
        _ => return Err(UpdateFailure::InvalidResponse),
    };

    Ok(UpdateSnapshot {
        kind,
        latest_version,
        latest_channel,
        released_date: update_released.or(latest_released),
        minimum_supported: minimum_raw,
        critical,
        update_link,
        notes_url,
        message,
    })
}

pub fn build_request_payload(instance_id: &str) -> Value {
    json!({
        "project": {
            "id": UPDATE_PROJECT_ID,
            "instance_id": instance_id,
        },
        "current": {
            "version": current_app_version(),
        },
        "channel": UPDATE_CHANNEL,
    })
}

fn build_checker_input(instance_id: &str, request_id: &str) -> Value {
    json!({
        "url": UPDATE_ENDPOINT,
        "api_key": UPDATE_API_KEY,
        "request_id": request_id,
        "payload": build_request_payload(instance_id),
    })
}

fn map_transport_error(code: &str) -> UpdateFailure {
    match code {
        "timeout" => UpdateFailure::Timeout,
        "tls_error" => UpdateFailure::Tls,
        "network_error" | "http_error" => UpdateFailure::Network,
        "response_too_large" => UpdateFailure::ResponseTooLarge,
        _ => UpdateFailure::CheckerUnavailable,
    }
}

fn parse_checker_http(status: u16, body: &str, installed_version: &str) -> UpdateCheckOutcome {
    if (200..=299).contains(&status) {
        return parse_api_response(body, installed_version);
    }
    if let Ok(value) = serde_json::from_str::<Value>(body)
        && let Some(status) = value.get("status").and_then(Value::as_str)
        && let Some(code) = api_error_code(status)
    {
        return Err(UpdateFailure::Api(code));
    }
    Err(UpdateFailure::HttpStatus(status))
}

pub fn parse_checker_output(stdout: &str, installed_version: &str) -> UpdateCheckOutcome {
    let value: Value =
        serde_json::from_str(stdout.trim()).map_err(|_| UpdateFailure::InvalidResponse)?;
    let obj = value.as_object().ok_or(UpdateFailure::InvalidResponse)?;
    let ok = obj
        .get("ok")
        .and_then(Value::as_bool)
        .ok_or(UpdateFailure::InvalidResponse)?;
    if !ok {
        let code = obj.get("error").and_then(Value::as_str).unwrap_or("");
        return Err(map_transport_error(code));
    }
    let status = obj
        .get("http_status")
        .and_then(Value::as_u64)
        .and_then(|v| u16::try_from(v).ok())
        .ok_or(UpdateFailure::InvalidResponse)?;
    let body = obj
        .get("body")
        .and_then(Value::as_str)
        .ok_or(UpdateFailure::InvalidResponse)?;
    if body.len() > MAX_RESPONSE_BYTES {
        return Err(UpdateFailure::ResponseTooLarge);
    }
    parse_checker_http(status, body, installed_version)
}

fn run_checker_process(input: &Value) -> Result<String, UpdateFailure> {
    let payload = serde_json::to_string(input).map_err(|_| UpdateFailure::Internal)?;
    if payload.len() > 60_000 {
        return Err(UpdateFailure::Internal);
    }
    let mut child = Command::new("/usr/bin/python3")
        .args(["-I", "-c", UPDATE_CHECKER_SCRIPT])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .spawn()
        .map_err(|_| UpdateFailure::CheckerUnavailable)?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(payload.as_bytes());
    }
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if start.elapsed() >= CHECKER_TIMEOUT {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(UpdateFailure::Timeout);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(UpdateFailure::CheckerUnavailable);
            }
        }
    };
    let mut out = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        let _ = stdout.take(MAX_OUTPUT_BYTES).read_to_end(&mut out);
    }
    if !status.success() && out.is_empty() {
        return Err(UpdateFailure::CheckerUnavailable);
    }
    String::from_utf8(out).map_err(|_| UpdateFailure::CheckerUnavailable)
}

fn run_update_check_with_transport(
    instance_id: &str,
    transport: impl FnOnce(&Value) -> Result<String, UpdateFailure>,
) -> UpdateCheckOutcome {
    let request_id = generate_uuid_v4().ok_or(UpdateFailure::Internal)?;
    let input = build_checker_input(instance_id, &request_id);
    let stdout = transport(&input)?;
    parse_checker_output(&stdout, current_app_version())
}

/// Perform one update check. Never panics and never blocks the GUI thread
/// (call from the short-lived background worker in the app tick).
pub fn run_update_check(instance_id: &str) -> UpdateCheckOutcome {
    run_update_check_with_transport(instance_id, run_checker_process)
}

/// Random RFC 4122 version-4 UUID from the kernel CSPRNG (no hardware data).
pub fn generate_uuid_v4() -> Option<String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .ok()?
        .read_exact(&mut bytes)
        .ok()?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Some(format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    ))
}

fn fallback_uuid_v4() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let pid = std::process::id() as u64;
    let mut a = RandomState::new().build_hasher();
    a.write_u64(nanos);
    a.write_u64(pid);
    let x = a.finish();
    let mut b = RandomState::new().build_hasher();
    b.write_u64(x);
    b.write_u64(nanos.rotate_left(17) ^ pid);
    let y = b.finish();
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&x.to_be_bytes());
    bytes[8..].copy_from_slice(&y.to_be_bytes());
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

pub fn is_valid_uuid_v4(raw: &str) -> bool {
    let b = raw.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (i, c) in b.iter().enumerate() {
        match i {
            8 | 13 | 18 | 23 => {
                if *c != b'-' {
                    return false;
                }
            }
            _ => {
                if !c.is_ascii_hexdigit() {
                    return false;
                }
            }
        }
    }
    b[14] == b'4' && matches!(b[19], b'8' | b'9' | b'a' | b'b' | b'A' | b'B')
}

/// In-memory scheduler/result state. Nothing here is persisted to disk.
#[derive(Clone, Debug)]
pub struct UpdateCenterState {
    pub instance_id: String,
    pub in_flight: bool,
    pub next_due: Option<SystemTime>,
    pub last_success: Option<UpdateSnapshot>,
    pub last_success_at: Option<SystemTime>,
    pub last_failure: Option<UpdateFailure>,
    pub last_attempt_at: Option<SystemTime>,
}

impl Default for UpdateCenterState {
    fn default() -> Self {
        Self::new()
    }
}

impl UpdateCenterState {
    pub fn new() -> Self {
        let now = SystemTime::now();
        let instance_id = generate_uuid_v4().unwrap_or_else(fallback_uuid_v4);
        Self {
            instance_id,
            in_flight: false,
            next_due: Some(now),
            last_success: None,
            last_success_at: None,
            last_failure: None,
            last_attempt_at: None,
        }
    }

    pub fn new_at(now: SystemTime, instance_id: String) -> Self {
        Self {
            instance_id,
            in_flight: false,
            next_due: Some(now),
            last_success: None,
            last_success_at: None,
            last_failure: None,
            last_attempt_at: None,
        }
    }

    pub fn is_due(&self, now: SystemTime) -> bool {
        !self.in_flight && self.next_due.is_some_and(|due| now >= due)
    }

    /// Begin a check (scheduled or manual). Refuses parallel requests.
    pub fn begin_check(&mut self, now: SystemTime) -> bool {
        if self.in_flight {
            return false;
        }
        self.in_flight = true;
        self.last_attempt_at = Some(now);
        true
    }

    /// Complete the current check. Every completion schedules exactly one
    /// next check 12 hours later; a long suspend therefore causes at most one
    /// catch-up check, never a burst.
    pub fn finish(&mut self, outcome: UpdateCheckOutcome, now: SystemTime) {
        self.in_flight = false;
        self.next_due = Some(now + UPDATE_CHECK_INTERVAL);
        match outcome {
            Ok(snapshot) => {
                self.last_success = Some(snapshot);
                self.last_success_at = Some(now);
                self.last_failure = None;
            }
            Err(failure) => {
                // Keep a previously known update/status during this session.
                self.last_failure = Some(failure);
            }
        }
    }

    pub fn status_kind(&self) -> UpdateStatusKind {
        if self.in_flight {
            UpdateStatusKind::Checking
        } else if let Some(snapshot) = &self.last_success {
            snapshot.kind.status_kind()
        } else if self.last_failure.is_some() {
            UpdateStatusKind::Unavailable
        } else {
            UpdateStatusKind::NotChecked
        }
    }

    pub fn known_update_snapshot(&self) -> Option<&UpdateSnapshot> {
        self.last_success
            .as_ref()
            .filter(|s| s.kind.is_update_card())
    }

    pub fn is_stale(&self) -> bool {
        self.last_failure.is_some() && self.last_success.is_some()
    }
}

/// Open a validated HTTPS URL in the user's default browser without a shell.
/// Only called from an explicit user click.
pub fn open_external_url(raw: &str) -> Result<(), &'static str> {
    let valid = validate_https_url(raw).ok_or("invalid_url")?;
    let mut child = Command::new("xdg-open")
        .arg(&valid)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .or_else(|_| {
            Command::new("gio")
                .args(["open", &valid])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
        })
        .map_err(|_| "browser_unavailable")?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_900_000_000 + secs)
    }

    fn snapshot(kind: UpdateKind) -> UpdateSnapshot {
        UpdateSnapshot {
            kind,
            latest_version: Some("5.1.3".into()),
            latest_channel: Some("stable".into()),
            released_date: Some("2026-12-25".into()),
            minimum_supported: None,
            critical: kind == UpdateKind::CriticalUpdate,
            update_link: None,
            notes_url: None,
            message: None,
        }
    }

    #[test]
    fn semver_ordering_and_invalid_forms() {
        assert_eq!(compare_versions("5.1.2", "5.1.2"), Some(Ordering::Equal));
        assert_eq!(compare_versions("5.1.2", "5.1.3"), Some(Ordering::Less));
        assert_eq!(compare_versions("5.1.10", "5.1.9"), Some(Ordering::Greater));
        assert_eq!(compare_versions("5.2.0", "5.1.99"), Some(Ordering::Greater));
        assert_eq!(compare_versions("6.0.0", "5.9.9"), Some(Ordering::Greater));
        assert_eq!(
            compare_versions("2.0.0-beta.1", "2.0.0"),
            Some(Ordering::Less)
        );
        assert_eq!(
            compare_versions("2.0.0-beta.2", "2.0.0-beta.10"),
            Some(Ordering::Less)
        );
        assert_eq!(
            compare_versions("1.0.0-alpha", "1.0.0-alpha.1"),
            Some(Ordering::Less)
        );
        assert_eq!(
            compare_versions("1.0.0+build.1", "1.0.0+build.2"),
            Some(Ordering::Equal)
        );
        for bad in ["", "v1", "latest", "2026.04", "1.0", "01.2.3", "1.2.3-", "1.2.3-01", "1.2.3+"] {
            assert!(parse_semver(bad).is_none(), "{bad:?}");
        }
        assert!(parse_semver("2.0.0-beta.1").is_some());
        assert!(parse_semver(current_app_version()).is_some());
        assert_eq!(current_app_version(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn central_version_source_matches_plain_package_version() {
        let version = env!("CARGO_PKG_VERSION");
        assert_eq!(current_app_version(), version);
        assert!(!version.contains('-'), "LCC uses plain versions without Debian revision");
        let manifest = include_str!("../Cargo.toml");
        assert!(manifest.contains(&format!("version = \"{version}\"")));
        let changelog = include_str!("../debian/changelog");
        let first_line = changelog.lines().next().unwrap_or("");
        assert!(
            first_line.starts_with(&format!("linux-control-center-xmg ({version}) ")),
            "unexpected changelog top: {first_line}"
        );
        let payload = build_request_payload("550e8400-e29b-41d4-a716-446655440000");
        assert_eq!(payload["current"]["version"], version);
        assert!(!payload["current"]["version"].as_str().unwrap().contains('-'));
    }

    #[test]
    fn request_payload_is_minimal_and_uses_session_uuid() {
        let id = "550e8400-e29b-41d4-a716-446655440000";
        let payload = build_request_payload(id);
        assert_eq!(
            payload,
            json!({
                "project": {"id": "lcc", "instance_id": id},
                "current": {"version": current_app_version()},
                "channel": "stable"
            })
        );
        let obj = payload.as_object().unwrap();
        assert_eq!(obj.len(), 3);
        assert!(obj.values().all(|v| !v.is_null()));
        assert_eq!(UPDATE_PROJECT_ID, "lcc");
        assert_eq!(UPDATE_CHANNEL, "stable");
        assert_eq!(
            UPDATE_ENDPOINT,
            "https://update.gerald-hasani.com/api/updates/v1/updates/check"
        );
        let uuid = generate_uuid_v4().unwrap();
        assert!(is_valid_uuid_v4(&uuid), "{uuid}");
        assert!(is_valid_uuid_v4(&fallback_uuid_v4()));
        assert!(!is_valid_uuid_v4("not-a-uuid"));
        assert!(UPDATE_API_KEY.starts_with("upd_"));
        assert!(!format!("{:?}", payload).contains(UPDATE_API_KEY));
    }

    #[test]
    fn up_to_date_newer_and_older_installed_versions() {
        let same = r#"{"status":"up_to_date","current":{"version":"5.1.2"},"latest":{"version":"5.1.2","channel":"stable","released_at":"2026-12-25T00:00:00.000Z"},"update":null}"#;
        let r = parse_api_response(same, "5.1.2").unwrap();
        assert_eq!(r.kind, UpdateKind::UpToDate);
        assert_eq!(r.latest_version.as_deref(), Some("5.1.2"));
        assert!(!r.kind.is_update_card());

        let available = r#"{"status":"update_available","current":{"version":"5.1.2"},"latest":{"version":"5.1.3","channel":"stable","released_at":"2026-12-25T00:00:00.000Z"},"update":{"latest_version":"5.1.3","minimum_supported":"5.1.0","critical":false,"released_at":"2026-12-25T00:00:00.000Z","update_link":"https://gerald-hasani.com/download","notes_url":"https://gerald-hasani.com/notes","message":"Bitte aktualisieren."}}"#;
        let r = parse_api_response(available, "5.1.2").unwrap();
        assert_eq!(r.kind, UpdateKind::UpdateAvailable);
        assert_eq!(r.latest_version.as_deref(), Some("5.1.3"));
        assert_eq!(r.minimum_supported.as_deref(), Some("5.1.0"));
        assert_eq!(r.released_date.as_deref(), Some("2026-12-25"));
        assert!(r.notes_url.is_some() && r.update_link.is_some());
        assert!(r.kind.is_update_card());

        // Installed version newer than published: API says up_to_date; no card.
        let older = r#"{"status":"up_to_date","latest":{"version":"5.1.1"},"update":null}"#;
        let r = parse_api_response(older, "5.1.2").unwrap();
        assert_eq!(r.kind, UpdateKind::UpToDate);
    }

    #[test]
    fn critical_blocked_and_optional_fields() {
        let critical = r#"{"status":"update_available","update":{"latest_version":"6.0.0","critical":true}}"#;
        let r = parse_api_response(critical, "5.1.2").unwrap();
        assert_eq!(r.kind, UpdateKind::CriticalUpdate);
        assert!(r.critical);
        assert!(r.update_link.is_none() && r.notes_url.is_none());
        assert!(r.released_date.is_none());

        let blocked = r#"{"status":"blocked","current":{"version":"5.1.2"},"latest":{"version":"6.0.0","channel":"stable"},"update":{"latest_version":"6.0.0","minimum_supported":"5.2.0","critical":true,"message":"Version zu alt"}}"#;
        let r = parse_api_response(blocked, "5.1.2").unwrap();
        assert_eq!(r.kind, UpdateKind::Blocked);
        assert!(r.critical);
        assert_eq!(r.minimum_supported.as_deref(), Some("5.2.0"));
        assert_eq!(r.message.as_deref(), Some("Version zu alt"));

        // Optional fields missing / null must not fail.
        let minimal = r#"{"status":"up_to_date","update":null}"#;
        assert_eq!(
            parse_api_response(minimal, "5.1.2").unwrap().kind,
            UpdateKind::UpToDate
        );
    }

    #[test]
    fn compatibility_fallback_and_contradictions() {
        let fallback = r#"{"status":"update_available","update":{"latest_version":"5.1.3"}}"#;
        let r = parse_api_response(fallback, "5.1.2").unwrap();
        assert_eq!(r.latest_version.as_deref(), Some("5.1.3"));

        let both_same = r#"{"status":"update_available","latest":{"version":"5.1.3"},"update":{"latest_version":"5.1.3"}}"#;
        assert!(parse_api_response(both_same, "5.1.2").is_ok());

        let both_differ = r#"{"status":"update_available","latest":{"version":"5.1.3"},"update":{"latest_version":"5.1.4"}}"#;
        assert_eq!(
            parse_api_response(both_differ, "5.1.2").unwrap_err(),
            UpdateFailure::ContradictoryResponse
        );
        let claims_update_but_older = r#"{"status":"update_available","latest":{"version":"5.0.0"}}"#;
        assert_eq!(
            parse_api_response(claims_update_but_older, "5.1.2").unwrap_err(),
            UpdateFailure::ContradictoryResponse
        );
        let claims_up_to_date_but_newer = r#"{"status":"up_to_date","latest":{"version":"5.2.0"}}"#;
        assert_eq!(
            parse_api_response(claims_up_to_date_but_newer, "5.1.2").unwrap_err(),
            UpdateFailure::ContradictoryResponse
        );
        let blocked_but_not_below_min = r#"{"status":"blocked","latest":{"version":"6.0.0"},"update":{"minimum_supported":"5.0.0"}}"#;
        assert_eq!(
            parse_api_response(blocked_but_not_below_min, "5.1.2").unwrap_err(),
            UpdateFailure::ContradictoryResponse
        );
        let wrong_current = r#"{"status":"up_to_date","current":{"version":"5.1.1"}}"#;
        assert_eq!(
            parse_api_response(wrong_current, "5.1.2").unwrap_err(),
            UpdateFailure::ContradictoryResponse
        );
        let bad_latest = r#"{"status":"update_available","latest":{"version":"latest"}}"#;
        assert_eq!(
            parse_api_response(bad_latest, "5.1.2").unwrap_err(),
            UpdateFailure::InvalidVersion
        );
        let nonexistent = r#"{"status":"update_available"}"#;
        assert_eq!(
            parse_api_response(nonexistent, "5.1.2").unwrap_err(),
            UpdateFailure::InvalidResponse
        );
        // Error statuses never produce update notifications.
        for s in [
            "unknown_project",
            "invalid_request",
            "invalid_version",
            "unauthorized",
            "forbidden",
            "error",
        ] {
            let body = format!(r#"{{"status":"{s}","message":"x"}}"#);
            assert!(matches!(
                parse_api_response(&body, "5.1.2"),
                Err(UpdateFailure::Api(_))
            ));
        }
        assert!(matches!(
            parse_api_response("not json", "5.1.2"),
            Err(UpdateFailure::InvalidJson)
        ));
    }

    #[test]
    fn urls_are_validated_and_untrusted_message_is_plain_text() {
        assert!(validate_https_url("https://gerald-hasani.com/releases/5.1.3").is_some());
        assert!(validate_https_url("https://example.com:443/a?b=1#c").is_some());
        for bad in [
            "http://example.com",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "https://",
            "https:///path",
            "https://user:pass@example.com/x",
            "https://example.com/a b",
            "https://example.com/\nX: y",
            " https://example.com",
            "https://example.com\\evil",
            "https://localhost/x",
        ] {
            assert!(validate_https_url(bad).is_none(), "{bad:?}");
        }
        let body = r#"{"status":"update_available","update":{"latest_version":"5.1.3","update_link":"javascript:alert(1)","notes_url":"http://insecure.example/x","message":" line1\nline2\u0000 "}}"#;
        let r = parse_api_response(body, "5.1.2").unwrap();
        assert!(r.update_link.is_none());
        assert!(r.notes_url.is_none());
        assert_eq!(r.message.as_deref(), Some("line1 line2"));
    }

    #[test]
    fn dates_are_validated_and_formatted_en_de() {
        assert_eq!(parse_iso_date("2026-12-25T00:00:00.000Z").as_deref(), Some("2026-12-25"));
        assert!(parse_iso_date("2026-02-30").is_none());
        assert!(parse_iso_date("not-a-date").is_none());
        assert_eq!(
            format_release_date(Language::En, "2026-12-25").as_deref(),
            Some("25 Dec 2026")
        );
        assert_eq!(
            format_release_date(Language::De, "2026-12-25").as_deref(),
            Some("25. Dez. 2026")
        );
    }

    #[test]
    fn checker_output_transport_errors_and_http_errors() {
        let ok_body = r#"{"status":"up_to_date"}"#;
        let script_ok = json!({"ok": true, "http_status": 200, "body": ok_body}).to_string();
        assert_eq!(
            parse_checker_output(&script_ok, "5.1.2").unwrap().kind,
            UpdateKind::UpToDate
        );
        for (code, fail) in [
            ("timeout", UpdateFailure::Timeout),
            ("tls_error", UpdateFailure::Tls),
            ("network_error", UpdateFailure::Network),
            ("response_too_large", UpdateFailure::ResponseTooLarge),
        ] {
            let out = json!({"ok": false, "error": code}).to_string();
            assert_eq!(parse_checker_output(&out, "5.1.2").unwrap_err(), fail);
        }
        let unauth = json!({"ok": true, "http_status": 401,
            "body": r#"{"status":"unauthorized","message":"Ungültiger API-Key"}"#}).to_string();
        assert_eq!(
            parse_checker_output(&unauth, "5.1.2").unwrap_err(),
            UpdateFailure::Api("api_unauthorized")
        );
        let forbidden = json!({"ok": true, "http_status": 403,
            "body": r#"{"status":"forbidden"}"#}).to_string();
        assert_eq!(
            parse_checker_output(&forbidden, "5.1.2").unwrap_err(),
            UpdateFailure::Api("api_forbidden")
        );
        let server500 = json!({"ok": true, "http_status": 500, "body": "oops"}).to_string();
        assert_eq!(
            parse_checker_output(&server500, "5.1.2").unwrap_err(),
            UpdateFailure::HttpStatus(500)
        );
        let redirect = json!({"ok": true, "http_status": 302, "body": ""}).to_string();
        assert_eq!(
            parse_checker_output(&redirect, "5.1.2").unwrap_err(),
            UpdateFailure::HttpStatus(302)
        );
        assert!(matches!(
            parse_checker_output("broken", "5.1.2"),
            Err(UpdateFailure::InvalidResponse)
        ));
        let too_large = json!({"ok": true, "http_status": 200, "body": "x".repeat(MAX_RESPONSE_BYTES + 1)}).to_string();
        assert_eq!(
            parse_checker_output(&too_large, "5.1.2").unwrap_err(),
            UpdateFailure::ResponseTooLarge
        );
        // Every failure is logged only as a static code, never body/message/key.
        assert!(!UpdateFailure::Api("api_unauthorized").log_code().contains("upd_"));
    }

    #[test]
    fn scheduler_start_interval_parallel_guard_and_single_catchup() {
        let mut st = UpdateCenterState::new_at(t(0), "550e8400-e29b-41d4-a716-446655440000".into());
        assert!(st.is_due(t(0)));
        assert!(st.begin_check(t(0)));
        assert!(!st.begin_check(t(0)), "parallel request must be refused");
        assert!(!st.is_due(t(0)));
        st.finish(Ok(snapshot(UpdateKind::UpdateAvailable)), t(0));
        assert!(!st.in_flight);
        assert!(!st.is_due(t(12 * 3600 - 1)));
        assert!(st.is_due(t(12 * 3600)));
        // Manual check may start before due, but still no parallel request.
        assert!(st.begin_check(t(100)));
        assert!(!st.begin_check(t(101)));
        st.finish(Ok(snapshot(UpdateKind::UpToDate)), t(100));
        assert!(!st.is_due(t(100 + 12 * 3600 - 1)));
        assert!(st.is_due(t(100 + 12 * 3600)));
        // Long suspend (72h): exactly one catch-up check, no burst.
        let later = t(100 + 72 * 3600);
        assert!(st.is_due(later));
        assert!(st.begin_check(later));
        assert!(!st.is_due(later));
        assert!(!st.begin_check(later));
        st.finish(Ok(snapshot(UpdateKind::UpdateAvailable)), later);
        assert!(!st.is_due(later + Duration::from_secs(1)));
        assert!(st.is_due(later + UPDATE_CHECK_INTERVAL));
    }

    #[test]
    fn network_failure_keeps_known_update_and_marks_stale() {
        let mut st = UpdateCenterState::new_at(t(0), "id".into());
        assert_eq!(st.status_kind(), UpdateStatusKind::NotChecked);
        assert!(st.known_update_snapshot().is_none());
        assert!(st.begin_check(t(0)));
        assert_eq!(st.status_kind(), UpdateStatusKind::Checking);
        st.finish(Ok(snapshot(UpdateKind::UpdateAvailable)), t(10));
        assert_eq!(st.status_kind(), UpdateStatusKind::UpdateAvailable);
        assert!(!st.is_stale());
        let known = st.known_update_snapshot().unwrap().latest_version.clone();
        assert!(st.begin_check(t(20)));
        st.finish(Err(UpdateFailure::Timeout), t(30));
        assert_eq!(st.status_kind(), UpdateStatusKind::UpdateAvailable);
        assert!(st.is_stale());
        assert_eq!(st.known_update_snapshot().unwrap().latest_version, known);
        assert_eq!(st.last_failure, Some(UpdateFailure::Timeout));
    }

    #[test]
    fn transport_input_is_minimal_and_output_is_validated() {
        let mut seen: Option<Value> = None;
        let outcome = run_update_check_with_transport(
            "550e8400-e29b-41d4-a716-446655440000",
            |input| {
                seen = Some(input.clone());
                Ok(json!({"ok": true, "http_status": 200,
                    "body": r#"{"status":"update_available","latest":{"version":"99.0.0"},"update":{"latest_version":"99.0.0"}}"#})
                    .to_string())
            },
        );
        assert_eq!(outcome.unwrap().latest_version.as_deref(), Some("99.0.0"));
        let input = seen.unwrap();
        assert_eq!(input["url"], UPDATE_ENDPOINT);
        assert_eq!(input["api_key"], UPDATE_API_KEY);
        assert!(is_valid_uuid_v4(input["request_id"].as_str().unwrap()));
        assert_eq!(input["payload"], build_request_payload("550e8400-e29b-41d4-a716-446655440000"));
        assert!(input.get("platform").is_none());
        assert!(input.get("capabilities").is_none());
        // The API key is only part of the stdin transport config, never the
        // exported/persisted state or payload sent to the server.
        assert!(!input["payload"].to_string().contains(UPDATE_API_KEY));
        assert!(!format!("{:?}", UpdateCenterState::new_at(t(0), "id".into())).contains(UPDATE_API_KEY));
        assert!(open_external_url("http://example.com").is_err());
        assert!(open_external_url("javascript:alert(1)").is_err());
    }

    #[test]
    fn scheduler_status_states_for_ui() {
        let mut st = UpdateCenterState::new_at(t(0), "id".into());
        assert_eq!(st.status_kind(), UpdateStatusKind::NotChecked);
        assert!(st.begin_check(t(1)));
        st.finish(Err(UpdateFailure::Network), t(2));
        assert_eq!(st.status_kind(), UpdateStatusKind::Unavailable);
        assert!(st.known_update_snapshot().is_none());
        assert!(st.begin_check(t(3)));
        st.finish(Ok(snapshot(UpdateKind::CriticalUpdate)), t(4));
        assert_eq!(st.status_kind(), UpdateStatusKind::CriticalUpdate);
        assert!(st.known_update_snapshot().is_some());
        assert!(st.begin_check(t(5)));
        st.finish(Ok(snapshot(UpdateKind::Blocked)), t(6));
        assert_eq!(st.status_kind(), UpdateStatusKind::Blocked);
        assert!(st.known_update_snapshot().is_some());
    }
}
