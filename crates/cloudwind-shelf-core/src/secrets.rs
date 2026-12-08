//! Fast, zero-dependency content-based secret detection and sealing abstraction.
//!
//! Runs during clipboard and shortcut capture (`capture.rs`) when `detect_secrets` is enabled.
//! Designed for high precision (low false positives on normal text, URLs, UUIDs, timestamps,
//! phone numbers, and identifiers) and zero extra idle memory.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Result, ShelfError};

/// Maximum text length scanned for secrets (64 KiB). Larger payloads are skipped to keep
/// clipboard capture bounded and instant.
const MAX_SCAN_BYTES: usize = 64 * 1024;

/// Default auto-expiry for newly captured concealed secrets (1 hour).
pub const DEFAULT_SECRET_AUTO_EXPIRE_SECS: Option<u64> = Some(3600);

/// Classification of a detected secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretKind {
    ApiKey,
    AuthToken,
    PrivateKey,
    Password,
    CreditCard,
    ConnectionString,
    SignInLink,
    LicenseKey,
    /// A text, rich-text, colour or JSON item the user chose to protect ("Protect" action).
    ProtectedNote,
    /// A link the user chose to protect.
    ProtectedLink,
    /// A file the user chose to protect; its bytes live in an app-owned sealed blob.
    ProtectedFile,
}

impl SecretKind {
    pub const ALL: [SecretKind; 11] = [
        SecretKind::ApiKey,
        SecretKind::AuthToken,
        SecretKind::PrivateKey,
        SecretKind::Password,
        SecretKind::CreditCard,
        SecretKind::ConnectionString,
        SecretKind::SignInLink,
        SecretKind::LicenseKey,
        SecretKind::ProtectedNote,
        SecretKind::ProtectedLink,
        SecretKind::ProtectedFile,
    ];

    /// `true` for kinds created by the user's "Protect" action (never by detection).
    pub fn is_user_protected(self) -> bool {
        matches!(
            self,
            Self::ProtectedNote | Self::ProtectedLink | Self::ProtectedFile
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ApiKey => "api_key",
            Self::AuthToken => "auth_token",
            Self::PrivateKey => "private_key",
            Self::Password => "password",
            Self::CreditCard => "credit_card",
            Self::ConnectionString => "connection_string",
            Self::SignInLink => "sign_in_link",
            Self::LicenseKey => "license_key",
            Self::ProtectedNote => "protected_note",
            Self::ProtectedLink => "protected_link",
            Self::ProtectedFile => "protected_file",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }

    /// Short human-readable label displayed on concealed secret cards.
    pub fn label(self) -> &'static str {
        match self {
            Self::ApiKey => "API key",
            Self::AuthToken => "Auth token",
            Self::PrivateKey => "Private key",
            Self::Password => "Password",
            Self::CreditCard => "Credit card",
            Self::ConnectionString => "Connection string",
            Self::SignInLink => "Sign-in link",
            Self::LicenseKey => "License key",
            Self::ProtectedNote => "Protected note",
            Self::ProtectedLink => "Protected link",
            Self::ProtectedFile => "Protected file",
        }
    }
}

/// OS-backed (or test in-memory) sealing interface for encrypting concealed secrets at rest.
///
/// Implementations encrypt plaintext bytes into an opaque sealed blob stored in SQLite's
/// `item_secrets` table and decrypt them on demand after OS authentication.
pub trait SecretSealer: Send + Sync {
    fn seal(&self, plaintext: &[u8]) -> Result<Vec<u8>>;
    fn unseal(&self, sealed: &[u8]) -> Result<Vec<u8>>;
}

/// Deterministic authenticated in-memory sealer for unit and integration tests (no OS keychain).
///
/// Uses SHA-256 CTR encryption + SHA-256 MAC over a caller-supplied 32-byte key so sealed blobs
/// never contain plaintext and detect tampering.
#[derive(Debug, Clone)]
pub struct TestSealer {
    key: [u8; 32],
}

impl Default for TestSealer {
    fn default() -> Self {
        Self::new(*b"cloudwind-test-sealer-key-32byte")
    }
}

impl TestSealer {
    const MAGIC: &'static [u8; 5] = b"CWTS1";

    pub fn new(key: [u8; 32]) -> Self {
        Self { key }
    }

    fn xor_stream(&self, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len());
        for (block_idx, chunk) in data.chunks(32).enumerate() {
            let mut h = Sha256::new();
            h.update(self.key);
            h.update(b"enc");
            h.update((block_idx as u64).to_le_bytes());
            let pad = h.finalize();
            for (b, k) in chunk.iter().zip(pad.iter()) {
                out.push(b ^ k);
            }
        }
        out
    }

    fn mac(&self, ciphertext: &[u8]) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(self.key);
        h.update(b"mac");
        h.update(ciphertext);
        h.finalize().into()
    }
}

impl SecretSealer for TestSealer {
    fn seal(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        let ct = self.xor_stream(plaintext);
        let tag = self.mac(&ct);
        let mut out = Vec::with_capacity(Self::MAGIC.len() + ct.len() + tag.len());
        out.extend_from_slice(Self::MAGIC);
        out.extend_from_slice(&ct);
        out.extend_from_slice(&tag);
        Ok(out)
    }

    fn unseal(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        let header = Self::MAGIC.len();
        if sealed.len() < header + 32 || &sealed[..header] != Self::MAGIC {
            return Err(ShelfError::Other(anyhow::anyhow!(
                "corrupted sealed secret envelope"
            )));
        }
        let ct = &sealed[header..sealed.len() - 32];
        let tag = &sealed[sealed.len() - 32..];
        let expected = self.mac(ct);
        let mut diff = 0u8;
        for (a, b) in tag.iter().zip(expected.iter()) {
            diff |= a ^ b;
        }
        if diff != 0 {
            return Err(ShelfError::Other(anyhow::anyhow!(
                "sealed secret integrity check failed"
            )));
        }
        Ok(self.xor_stream(ct))
    }
}

/// Detect whether `text` contains high-confidence sensitive content.
pub fn detect_secret(text: &str) -> Option<SecretKind> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SCAN_BYTES {
        return None;
    }

    // 1. Private keys / PEM blocks.
    if is_private_key(trimmed) {
        return Some(SecretKind::PrivateKey);
    }

    // 2. Connection strings with embedded passwords.
    if has_connection_string_password(trimmed) {
        return Some(SecretKind::ConnectionString);
    }

    // 3. API keys & Auth tokens (JWT, Bearer/Basic headers, known vendor key prefixes).
    if let Some(kind) = detect_api_key_or_token(trimmed) {
        return Some(kind);
    }

    // 4. Sign-in / magic links with embedded auth tokens / codes / OTPs.
    if is_sign_in_link(trimmed) {
        return Some(SecretKind::SignInLink);
    }

    // 5. Credit card numbers (IIN prefix + length + Luhn).
    if is_credit_card(trimmed) {
        return Some(SecretKind::CreditCard);
    }

    // 6. Standard multi-segment license keys (XXXXX-XXXXX-XXXXX-XXXXX).
    if is_license_key(trimmed) {
        return Some(SecretKind::LicenseKey);
    }

    // 7. Structured env/config password assignments or high-entropy standalone passwords.
    if is_password_or_env_secret(trimmed) {
        return Some(SecretKind::Password);
    }

    None
}

fn is_private_key(text: &str) -> bool {
    let Some(begin) = text.find("-----BEGIN ") else {
        return false;
    };
    let rest = &text[begin + 11..];
    let Some(end_line) = rest.find("-----") else {
        return false;
    };
    let header = &rest[..end_line];
    header.len() <= 64 && header.contains("PRIVATE KEY")
}

fn has_connection_string_password(text: &str) -> bool {
    const SCHEMES: &[&str] = &[
        "postgres://",
        "postgresql://",
        "mysql://",
        "mariadb://",
        "mongodb+srv://",
        "mongodb://",
        "rediss://",
        "redis://",
        "amqps://",
        "amqp://",
        "mssql://",
        "sqlserver://",
        "cockroachdb://",
        "clickhouse://",
        "ftps://",
        "ftp://",
        "sftp://",
    ];
    let lower = text.to_ascii_lowercase();
    for scheme in SCHEMES {
        let mut offset = 0;
        while let Some(pos) = lower[offset..].find(scheme) {
            let start = offset + pos + scheme.len();
            offset = start;
            let after = &text[start..];
            let authority_end = after
                .find(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"' | '\'' | ')'))
                .unwrap_or(after.len());
            let authority = &after[..authority_end];
            if let Some(at) = authority.rfind('@') {
                let userinfo = &authority[..at];
                let host = &authority[at + 1..];
                if host.is_empty() {
                    continue;
                }
                if let Some((_, pass)) = userinfo.split_once(':') {
                    if !pass.is_empty() && !is_template_placeholder(pass) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn is_template_placeholder(val: &str) -> bool {
    let v = val.trim();
    if v.is_empty() {
        return true;
    }
    if (v.starts_with('<') && v.ends_with('>'))
        || (v.starts_with("${") && v.ends_with('}'))
        || (v.starts_with("{{") && v.ends_with("}}"))
        || (v.starts_with('$') && v.len() > 1 && v[1..].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
    {
        return true;
    }
    if v.bytes().all(|b| b == b'*' || b == b'x' || b == b'X' || b == b'.') {
        return true;
    }
    false
}

fn detect_api_key_or_token(text: &str) -> Option<SecretKind> {
    // Check Bearer / Basic authorization headers first on each line.
    for line in text.lines().take(64) {
        let line = line.trim();
        if let Some(kind) = detect_auth_header(line) {
            return Some(kind);
        }
    }

    // Scan delimited tokens for JWTs and known vendor API key prefixes.
    for raw in text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | '`' | ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>'
            )
    }) {
        // Strip leading key= or key: prefix (e.g. OPENAI_API_KEY=sk-...).
        let token = raw
            .rsplit_once('=')
            .map(|(_, rhs)| rhs)
            .unwrap_or(raw)
            .trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';'));
        if token.len() < 16 {
            continue;
        }
        if is_jwt(token) {
            return Some(SecretKind::AuthToken);
        }
        if is_known_api_key(token) {
            return Some(SecretKind::ApiKey);
        }
    }

    None
}

fn detect_auth_header(line: &str) -> Option<SecretKind> {
    let lower = line.to_ascii_lowercase();
    let has_auth_prefix = lower.starts_with("authorization:")
        || lower.starts_with("proxy-authorization:")
        || lower.starts_with("-h \"authorization:")
        || lower.starts_with("-h 'authorization:");

    let rest = if let Some(idx) = lower.find("authorization:") {
        line[idx + "authorization:".len()..].trim()
    } else {
        line
    };
    let rest_lower = rest.to_ascii_lowercase();

    if let Some(after) = rest_lower.strip_prefix("bearer ") {
        let tok_offset = rest.len() - after.len();
        let token = rest[tok_offset..]
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';'));
        if token.len() >= 20
            && is_token_chars(token)
            && !is_template_placeholder(token)
            && !token.bytes().all(|b| b == token.as_bytes()[0])
            && (has_auth_prefix || has_token_mix(token))
        {
            return Some(SecretKind::AuthToken);
        }
    }

    if let Some(after) = rest_lower.strip_prefix("basic ") {
        let tok_offset = rest.len() - after.len();
        let token = rest[tok_offset..]
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';'));
        if token.len() >= 16
            && is_base64_chars(token)
            && !is_template_placeholder(token)
            && (has_auth_prefix
                || (token.len() % 4 == 0
                    && (token.ends_with('=') || has_token_mix(token))))
        {
            return Some(SecretKind::AuthToken);
        }
    }

    None
}

fn is_jwt(token: &str) -> bool {
    let mut parts = token.split('.');
    let (Some(h), Some(p), Some(s), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    h.starts_with("eyJ")
        && p.starts_with("eyJ")
        && h.len() >= 10
        && p.len() >= 10
        && s.len() >= 16
        && is_base64url_chars(h)
        && is_base64url_chars(p)
        && is_base64url_chars(s)
}

fn is_known_api_key(token: &str) -> bool {
    // OpenAI / Anthropic structured prefixes.
    for prefix in ["sk-proj-", "sk-ant-", "sk-svcacct-", "sk-admin-"] {
        if let Some(rest) = token.strip_prefix(prefix) {
            return rest.len() >= 20 && is_key_chars(rest);
        }
    }
    // Generic OpenAI sk-... key (avoid short English hyphenations like "sk-something").
    if let Some(rest) = token.strip_prefix("sk-") {
        if rest.len() >= 20
            && is_key_chars(rest)
            && (rest.len() >= 32 || has_token_mix(rest))
        {
            return true;
        }
    }
    // Stripe live keys & webhook secrets.
    for prefix in ["sk_live_", "rk_live_", "whsec_"] {
        if let Some(rest) = token.strip_prefix(prefix) {
            return rest.len() >= 16 && is_key_chars(rest);
        }
    }
    // GitHub classic & fine-grained PATs.
    for prefix in ["ghp_", "gho_", "ghu_", "ghs_", "ghr_"] {
        if let Some(rest) = token.strip_prefix(prefix) {
            return rest.len() >= 20 && rest.bytes().all(|b| b.is_ascii_alphanumeric());
        }
    }
    if let Some(rest) = token.strip_prefix("github_pat_") {
        return rest.len() >= 22
            && rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_');
    }
    // AWS access key IDs (AKIA / ASIA + 16 uppercase alphanumeric).
    if token.len() == 20
        && (token.starts_with("AKIA") || token.starts_with("ASIA"))
        && token[4..]
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return true;
    }
    // Slack bot/user/app tokens.
    for prefix in ["xoxb-", "xoxp-", "xoxa-", "xoxr-", "xoxs-"] {
        if let Some(rest) = token.strip_prefix(prefix) {
            return rest.len() >= 16
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-');
        }
    }
    // Google API key: AIza + 35 base64url chars (39 total).
    if token.len() == 39 && token.starts_with("AIza") && is_base64url_chars(&token[4..]) {
        return true;
    }
    // npm tokens.
    if let Some(rest) = token.strip_prefix("npm_") {
        return rest.len() >= 20 && rest.bytes().all(|b| b.is_ascii_alphanumeric());
    }
    // PyPI tokens.
    if let Some(rest) = token.strip_prefix("pypi-") {
        return rest.len() >= 20 && is_key_chars(rest);
    }
    // GitLab PATs.
    if let Some(rest) = token.strip_prefix("glpat-") {
        return rest.len() >= 20 && is_key_chars(rest);
    }
    // Hugging Face tokens.
    if let Some(rest) = token.strip_prefix("hf_") {
        return rest.len() >= 20 && rest.bytes().all(|b| b.is_ascii_alphanumeric());
    }
    // SendGrid API keys: SG.<16+>.<16+>.
    if let Some(rest) = token.strip_prefix("SG.") {
        if let Some((a, b)) = rest.split_once('.') {
            return a.len() >= 16
                && b.len() >= 16
                && !b.contains('.')
                && is_base64url_chars(a)
                && is_base64url_chars(b);
        }
    }
    false
}

fn is_sign_in_link(text: &str) -> bool {
    if text.contains(char::is_whitespace) {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return false;
    }
    let Some(q_idx) = text.find(['?', '#']) else {
        return false;
    };
    let head_lower = &lower[..q_idx];
    let auth_path_hint = [
        "auth", "login", "signin", "sign-in", "sign_in", "oauth", "callback", "verify", "magic",
        "sso", "reset", "confirm", "session", "token", "account", "activate", "invite",
    ]
    .iter()
    .any(|kw| head_lower.contains(kw));

    let tail = &text[q_idx + 1..];
    for segment in tail.split(['&', '#']) {
        let Some((k, v)) = segment.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        if val.is_empty() || is_template_placeholder(val) {
            continue;
        }
        match key.as_str() {
            "token" | "access_token" | "id_token" | "refresh_token" | "auth_token"
            | "magic_token" | "login_token" | "signin_token" | "reset_token" | "session_token"
            | "verify_token" | "oobcode" | "one_time_token" | "magiclink" => {
                if val.len() >= 16 && is_url_param_token(val) {
                    return true;
                }
            }
            "otp" | "one_time_code" | "verification_code" => {
                if val.len() >= 6 && is_url_param_token(val) {
                    return true;
                }
            }
            "code" => {
                if is_url_param_token(val)
                    && ((auth_path_hint && val.len() >= 12)
                        || (val.len() >= 24 && has_token_mix(val)))
                {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn is_url_param_token(v: &str) -> bool {
    v.bytes().all(|b| {
        b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'%' | b'+' | b'=')
    })
}

/// Validate a standalone credit card number: known network prefix + valid length + Luhn check.
pub fn is_credit_card(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.len() < 13 || trimmed.len() > 30 || trimmed.contains(['\n', '\r']) {
        return false;
    }
    // Only digits, spaces, or dashes; never start/end with separator or have double separators.
    let bytes = trimmed.as_bytes();
    if !bytes[0].is_ascii_digit() || !bytes[bytes.len() - 1].is_ascii_digit() {
        return false;
    }
    let mut digits = Vec::with_capacity(19);
    let mut sep_char: Option<u8> = None;
    let mut prev_sep = false;
    let mut groups: Vec<usize> = Vec::new();
    let mut cur_group = 0usize;

    for &b in bytes {
        if b.is_ascii_digit() {
            digits.push(b - b'0');
            cur_group += 1;
            prev_sep = false;
        } else if b == b' ' || b == b'-' {
            if prev_sep {
                return false;
            }
            if let Some(s) = sep_char {
                if s != b {
                    return false;
                }
            } else {
                sep_char = Some(b);
            }
            groups.push(cur_group);
            cur_group = 0;
            prev_sep = true;
        } else {
            return false;
        }
    }
    groups.push(cur_group);

    let len = digits.len();
    if !(13..=19).contains(&len) {
        return false;
    }
    // Reject all-identical digits (e.g. 4444 4444 4444 4444).
    if digits.iter().all(|&d| d == digits[0]) {
        return false;
    }
    // If grouped with separators, require standard card groupings (e.g. 4-4-4-4, 4-6-5, 4-4-4-4-3).
    if groups.len() > 1 {
        let valid_grouping = match groups.as_slice() {
            [4, 4, 4, 4]
            | [4, 6, 5]
            | [4, 6, 4]
            | [4, 4, 4, 1]
            | [4, 4, 4, 2]
            | [4, 4, 4, 3]
            | [4, 4, 4, 4, 1]
            | [4, 4, 4, 4, 2]
            | [4, 4, 4, 4, 3] => true,
            _ => false,
        };
        if !valid_grouping {
            return false;
        }
    }

    if !matches_card_network(&digits) {
        return false;
    }

    luhn_valid(&digits)
}

fn matches_card_network(d: &[u8]) -> bool {
    let len = d.len();
    let p1 = d[0];
    let p2 = d[0] as u16 * 10 + d[1] as u16;
    let p3 = p2 * 10 + d[2] as u16;
    let p4 = p3 * 10 + d[3] as u16;

    // Visa: 4xxx, 13 / 16 / 19 digits
    if p1 == 4 && matches!(len, 13 | 16 | 19) {
        return true;
    }
    // Mastercard: 51-55 or 2221-2720, 16 digits
    if len == 16 && ((51..=55).contains(&p2) || (2221..=2720).contains(&p4)) {
        return true;
    }
    // American Express: 34 or 37, 15 digits
    if len == 15 && (p2 == 34 || p2 == 37) {
        return true;
    }
    // Discover: 6011, 644-649, 65, 16 or 19 digits
    if matches!(len, 16 | 19) && (p4 == 6011 || (644..=649).contains(&p3) || p2 == 65) {
        return true;
    }
    // JCB: 3528-3589, 16-19 digits
    if (16..=19).contains(&len) && (3528..=3589).contains(&p4) {
        return true;
    }
    // Diners Club: 300-305, 36, 38, 39, 14-16 digits
    if (14..=16).contains(&len) && ((300..=305).contains(&p3) || matches!(p2, 36 | 38 | 39)) {
        return true;
    }
    // UnionPay: 62, 16-19 digits
    if (16..=19).contains(&len) && p2 == 62 {
        return true;
    }
    false
}

/// Standard Luhn mod-10 checksum over decimal digits `0..=9`.
pub fn luhn_valid(digits: &[u8]) -> bool {
    if digits.is_empty() {
        return false;
    }
    let mut sum = 0u32;
    let mut double = false;
    for &d in digits.iter().rev() {
        let mut v = d as u32;
        if double {
            v *= 2;
            if v > 9 {
                v -= 9;
            }
        }
        sum += v;
        double = !double;
    }
    sum % 10 == 0
}

fn is_license_key(text: &str) -> bool {
    if text.contains(char::is_whitespace) || text.len() < 19 || text.len() > 29 {
        return false;
    }
    let parts: Vec<&str> = text.split('-').collect();
    if !(parts.len() == 4 || parts.len() == 5) {
        return false;
    }
    let seg_len = parts[0].len();
    if !(seg_len == 4 || seg_len == 5) || !parts.iter().all(|p| p.len() == seg_len) {
        return false;
    }
    let mut has_upper = false;
    let mut has_digit = false;
    let first = parts[0].as_bytes()[0];
    let mut all_same = true;
    for part in &parts {
        for &b in part.as_bytes() {
            if b.is_ascii_uppercase() {
                has_upper = true;
            } else if b.is_ascii_digit() {
                has_digit = true;
            } else {
                return false;
            }
            if b != first {
                all_same = false;
            }
        }
    }
    has_upper && has_digit && !all_same
}

fn is_password_or_env_secret(text: &str) -> bool {
    // 1. Structured env/config lines like `DB_PASSWORD=...`, `SECRET_KEY=...`, `password: ...`.
    for line in text.lines().take(64) {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        let line = line
            .strip_prefix("export ")
            .map(str::trim_start)
            .unwrap_or(line);

        let split = line.find('=').map(|i| (&line[..i], &line[i + 1..])).or_else(|| {
            // Allow `key: value` (YAML / JSON-like), but skip URLs (`://`).
            let idx = line.find(':')?;
            if line[idx..].starts_with("://") {
                return None;
            }
            Some((&line[..idx], &line[idx + 1..]))
        });

        if let Some((raw_key, raw_val)) = split {
            let key = raw_key
                .trim()
                .trim_matches(|c: char| matches!(c, '"' | '\''));
            if is_sensitive_env_key(key) && is_plausible_secret_value(raw_val) {
                return true;
            }
        }
    }

    // 2. Standalone high-entropy generated password (e.g. copied directly from a password field).
    is_standalone_high_entropy_password(text)
}

fn is_sensitive_env_key(key: &str) -> bool {
    if key.is_empty() || key.len() > 64 {
        return false;
    }
    if !key
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return false;
    }
    let upper = key.to_ascii_uppercase().replace(['-', '.'], "_");
    const EXACT: &[&str] = &[
        "PASSWORD",
        "PASSWD",
        "PASS",
        "SECRET",
        "SECRET_KEY",
        "API_KEY",
        "API_SECRET",
        "CLIENT_SECRET",
        "PRIVATE_KEY",
        "ACCESS_TOKEN",
        "REFRESH_TOKEN",
        "AUTH_TOKEN",
        "APP_SECRET",
        "JWT_SECRET",
        "ENCRYPTION_KEY",
        "MASTER_KEY",
        "SIGNING_KEY",
        "WEBHOOK_SECRET",
        "DB_PASS",
        "DB_PASSWORD",
        "SMTP_PASS",
        "SMTP_PASSWORD",
    ];
    if EXACT.contains(&upper.as_str()) {
        return true;
    }
    const SUFFIXES: &[&str] = &[
        "_PASSWORD",
        "_PASSWD",
        "_PASS",
        "_SECRET",
        "_SECRET_KEY",
        "_API_KEY",
        "_API_SECRET",
        "_CLIENT_SECRET",
        "_PRIVATE_KEY",
        "_ACCESS_KEY",
        "_AUTH_TOKEN",
        "_ACCESS_TOKEN",
        "_REFRESH_TOKEN",
        "_SIGNING_KEY",
        "_ENCRYPTION_KEY",
        "_MASTER_KEY",
    ];
    SUFFIXES.iter().any(|suf| upper.ends_with(suf))
}

fn is_plausible_secret_value(raw: &str) -> bool {
    let mut val = raw.trim().trim_end_matches([',', ';']);
    let quoted = (val.starts_with('"') && val.ends_with('"') && val.len() >= 2)
        || (val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2);
    if quoted {
        val = &val[1..val.len() - 1];
    } else if let Some((before, _)) = val.split_once(" #") {
        val = before.trim_end();
    }
    if val.len() < 6 {
        return false;
    }
    if !quoted && val.contains(char::is_whitespace) {
        return false;
    }
    if is_template_placeholder(val) {
        return false;
    }
    let lower = val.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "changeme"
            | "change_me"
            | "your_password"
            | "your-password"
            | "your_secret"
            | "your-secret"
            | "password"
            | "secret"
            | "example"
            | "placeholder"
            | "redacted"
            | "none"
            | "null"
            | "true"
            | "false"
            | "undefined"
    ) {
        return false;
    }
    true
}

fn is_standalone_high_entropy_password(text: &str) -> bool {
    if text.len() < 12 || text.len() > 128 || text.contains(char::is_whitespace) {
        return false;
    }
    // Exclude URLs, file paths, CSS hex colors, CLI flags, UUIDs, pure hex hashes, emails.
    if text.starts_with('#')
        || text.starts_with("--")
        || text.contains("://")
        || text.contains('/')
        || text.contains('\\')
    {
        return false;
    }
    if text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    // Email-like strings (`user@domain.tld`) are not standalone passwords.
    if let Some((local, domain)) = text.split_once('@') {
        if !local.is_empty()
            && domain.contains('.')
            && !domain.contains('@')
            && domain
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        {
            return false;
        }
    }

    let (mut has_upper, mut has_lower, mut has_digit, mut has_symbol) =
        (false, false, false, false);
    for &b in text.as_bytes() {
        if !b.is_ascii_graphic() {
            return false;
        }
        if b.is_ascii_uppercase() {
            has_upper = true;
        } else if b.is_ascii_lowercase() {
            has_lower = true;
        } else if b.is_ascii_digit() {
            has_digit = true;
        } else {
            has_symbol = true;
        }
    }
    if !(has_upper && has_lower && has_digit && has_symbol) {
        return false;
    }
    shannon_entropy(text.as_bytes()) >= 3.3
}

fn shannon_entropy(bytes: &[u8]) -> f64 {
    if bytes.is_empty() {
        return 0.0;
    }
    let mut counts = [0u32; 256];
    for &b in bytes {
        counts[b as usize] += 1;
    }
    let len = bytes.len() as f64;
    let mut entropy = 0.0;
    for &c in &counts {
        if c > 0 {
            let p = c as f64 / len;
            entropy -= p * p.log2();
        }
    }
    entropy
}

fn is_key_chars(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn is_base64url_chars(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn is_base64_chars(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
}

fn is_token_chars(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'+' | b'/' | b'=')
        })
}

fn has_token_mix(s: &str) -> bool {
    let has_digit = s.bytes().any(|b| b.is_ascii_digit());
    let has_alpha = s.bytes().any(|b| b.is_ascii_alphabetic());
    let has_upper = s.bytes().any(|b| b.is_ascii_uppercase());
    let has_lower = s.bytes().any(|b| b.is_ascii_lowercase());
    (has_digit && has_alpha) || (has_upper && has_lower)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_api_keys() {
        assert_eq!(
            detect_secret("sk-proj-abc123DEF456ghi789JKL012mno345"),
            Some(SecretKind::ApiKey)
        );
        assert_eq!(
            detect_secret(concat!("sk-ant-api03-", "abcdefghijklmnopqrstuvwxyz123456")),
            Some(SecretKind::ApiKey)
        );
        assert_eq!(
            detect_secret(concat!("sk-", "1234567890abcdefghijKLMNOP")),
            Some(SecretKind::ApiKey)
        );
        assert_eq!(
            detect_secret(concat!("ghp_", "1234567890abcdefghijklmnopQRST")),
            Some(SecretKind::ApiKey)
        );
        assert_eq!(
            detect_secret(concat!("github_pat_", "11ABCDEFG0123456789_abcdefghijkLMNOPQRST")),
            Some(SecretKind::ApiKey)
        );
        assert_eq!(
            detect_secret(concat!("AKIA", "IOSFODNN7EXAMPLE")),
            Some(SecretKind::ApiKey)
        );
        assert_eq!(
            detect_secret(concat!("ASIA", "1234567890ABCDEF")),
            Some(SecretKind::ApiKey)
        );
        assert_eq!(
            detect_secret(concat!("sk_live_", "51H7xYz1234567890abcdef")),
            Some(SecretKind::ApiKey)
        );
        assert_eq!(
            detect_secret(concat!("rk_live_", "51H7xYz1234567890abcdef")),
            Some(SecretKind::ApiKey)
        );
        assert_eq!(
            detect_secret(concat!("xoxb-", "123456789012-123456789012-AbCdEfGhIjKlMnOp")),
            Some(SecretKind::ApiKey)
        );
        assert_eq!(
            detect_secret(concat!("xoxp-", "123456789012-123456789012-AbCdEfGhIjKlMnOp")),
            Some(SecretKind::ApiKey)
        );
        assert_eq!(
            detect_secret(concat!("AIza", "SyDaGmWKa4JsXZ-HjGw7ISLn_3namBGewQe")),
            Some(SecretKind::ApiKey)
        );
        assert_eq!(
            detect_secret(concat!("npm_", "1234567890abcdefghijKLMNOP")),
            Some(SecretKind::ApiKey)
        );
        assert_eq!(
            detect_secret(concat!("pypi-", "AgEIcHlwaS5vcmcCJDEyMzQ1Njc4OTA")),
            Some(SecretKind::ApiKey)
        );
    }

    #[test]
    fn detects_auth_tokens() {
        let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4ifQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        assert_eq!(detect_secret(jwt), Some(SecretKind::AuthToken));
        assert_eq!(
            detect_secret("Authorization: Bearer AbCdEfGhIjKlMnOpQrStUvWxYz012345"),
            Some(SecretKind::AuthToken)
        );
        assert_eq!(
            detect_secret("Bearer AbCdEfGhIjKlMnOpQrStUvWxYz012345"),
            Some(SecretKind::AuthToken)
        );
        assert_eq!(
            detect_secret("Authorization: Basic dXNlcjpzZWNyZXRwYXNzMTIz"),
            Some(SecretKind::AuthToken)
        );
        // Plain English starting with "Basic" or "Bearer" must not false-positive.
        assert_eq!(detect_secret("Basic configuration guide for beginners"), None);
        assert_eq!(detect_secret("Bearer of good news today"), None);
    }

    #[test]
    fn detects_private_keys() {
        let pem = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAA=\n-----END OPENSSH PRIVATE KEY-----";
        assert_eq!(detect_secret(pem), Some(SecretKind::PrivateKey));
        let rsa = "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA...\n-----END RSA PRIVATE KEY-----";
        assert_eq!(detect_secret(rsa), Some(SecretKind::PrivateKey));
        // Public keys and certificates are NOT private keys.
        assert_eq!(
            detect_secret("-----BEGIN PUBLIC KEY-----\nMIIBIjANBgkqhkiG9w0B\n-----END PUBLIC KEY-----"),
            None
        );
        assert_eq!(
            detect_secret("-----BEGIN CERTIFICATE-----\nMIIDXTCCAkWgAwIBAgI=\n-----END CERTIFICATE-----"),
            None
        );
    }

    #[test]
    fn detects_connection_strings() {
        assert_eq!(
            detect_secret("postgres://admin:s3cr3tPass@db.internal:5432/prod"),
            Some(SecretKind::ConnectionString)
        );
        assert_eq!(
            detect_secret("mysql://root:my_pass@127.0.0.1:3306/app"),
            Some(SecretKind::ConnectionString)
        );
        assert_eq!(
            detect_secret("mongodb+srv://appuser:p@ssw0rd!@cluster0.example.net/db"),
            Some(SecretKind::ConnectionString)
        );
        assert_eq!(
            detect_secret("redis://:supersecret@cache.internal:6379/0"),
            Some(SecretKind::ConnectionString)
        );
        // No embedded password -> not a secret.
        assert_eq!(detect_secret("postgres://admin@localhost:5432/dev"), None);
        assert_eq!(detect_secret("postgres://admin:@localhost:5432/dev"), None);
        assert_eq!(detect_secret("postgres://user:<password>@localhost/db"), None);
        assert_eq!(detect_secret("redis://localhost:6379/0"), None);
    }

    #[test]
    fn detects_credit_cards_and_avoids_false_positives() {
        // Standard test Visa / MC / Amex / Discover numbers passing Luhn.
        assert_eq!(detect_secret("4111 1111 1111 1111"), Some(SecretKind::CreditCard));
        assert_eq!(detect_secret("4111-1111-1111-1111"), Some(SecretKind::CreditCard));
        assert_eq!(detect_secret("4111111111111111"), Some(SecretKind::CreditCard));
        assert_eq!(detect_secret("5500 0000 0000 0004"), Some(SecretKind::CreditCard));
        assert_eq!(detect_secret("3782 822463 10005"), Some(SecretKind::CreditCard));
        assert_eq!(detect_secret("6011 1111 1111 1117"), Some(SecretKind::CreditCard));

        // Failing Luhn checksum.
        assert_eq!(detect_secret("4111 1111 1111 1112"), None);
        // All same digits.
        assert_eq!(detect_secret("4444 4444 4444 4444"), None);
        // Timestamps, phone numbers, order IDs, UUIDs.
        assert_eq!(detect_secret("20261207233652"), None);
        assert_eq!(detect_secret("2026-12-07 23:36:52"), None);
        assert_eq!(detect_secret("+1-555-867-5309"), None);
        assert_eq!(detect_secret("555-867-5309"), None);
        assert_eq!(detect_secret("1-800-555-0199"), None);
        assert_eq!(detect_secret("550e8400-e29b-41d4-a716-446655440000"), None);
        assert_eq!(detect_secret("1733594812000"), None); // Unix ms timestamp
        assert_eq!(detect_secret("ORD-4111-1111-1111-1111"), None);
    }

    #[test]
    fn detects_sign_in_links() {
        assert_eq!(
            detect_secret("https://app.example.com/auth/magic?token=AbCdEf1234567890XyZw"),
            Some(SecretKind::SignInLink)
        );
        assert_eq!(
            detect_secret("https://accounts.example.com/oauth/callback?code=a1b2c3d4e5f6g7h8"),
            Some(SecretKind::SignInLink)
        );
        assert_eq!(
            detect_secret("https://example.com/login?otp=492817"),
            Some(SecretKind::SignInLink)
        );
        // Normal URLs must not match.
        assert_eq!(detect_secret("https://example.com/products?code=1234"), None);
        assert_eq!(detect_secret("https://rust-lang.org/learn"), None);
        assert_eq!(detect_secret("https://github.com/org/repo/pull/42"), None);
    }

    #[test]
    fn detects_license_keys() {
        assert_eq!(
            detect_secret("AB12C-DE34F-GH56J-KL78M"),
            Some(SecretKind::LicenseKey)
        );
        assert_eq!(
            detect_secret("A1B2-C3D4-E5F6-G7H8"),
            Some(SecretKind::LicenseKey)
        );
        assert_eq!(
            detect_secret("X9K2M-P4Q7R-W3T8V-Y5N6B-Z2C4D"),
            Some(SecretKind::LicenseKey)
        );
        // Not license keys: UUIDs, lowercase words, pure uppercase English words.
        assert_eq!(detect_secret("550e8400-e29b-41d4-a716-446655440000"), None);
        assert_eq!(detect_secret("HELLO-WORLD-TESTS-VALUE"), None);
        assert_eq!(detect_secret("ab12c-de34f-gh56j-kl78m"), None);
    }

    #[test]
    fn detects_passwords_and_avoids_false_positives() {
        assert_eq!(
            detect_secret("DB_PASSWORD=mySuperSecretValue99"),
            Some(SecretKind::Password)
        );
        assert_eq!(
            detect_secret("export SECRET_KEY=\"k9#mP2$vL8@qR4\""),
            Some(SecretKind::Password)
        );
        assert_eq!(
            detect_secret("password=correct-horse-battery"),
            Some(SecretKind::Password)
        );
        assert_eq!(
            detect_secret("Tr0ub4dor&3!xK"),
            Some(SecretKind::Password)
        );

        // Placeholders and ordinary text must not trigger.
        assert_eq!(detect_secret("DB_PASSWORD=<your_password>"), None);
        assert_eq!(detect_secret("DB_PASSWORD=${DB_PASS}"), None);
        assert_eq!(detect_secret("password=changeme"), None);
        assert_eq!(detect_secret("Hello, world! This is a normal sentence."), None);
        assert_eq!(detect_secret("getUserAccountBalance2"), None);
        assert_eq!(detect_secret("alice.smith+dev@example.com"), None);
        assert_eq!(detect_secret("e3b0c44298fc1c149afbf4c8996fb92427ae41e4"), None);
        assert_eq!(detect_secret("#1A2B3C"), None);
        assert_eq!(detect_secret("C:\\Users\\alice\\Documents\\notes.txt"), None);
        assert_eq!(detect_secret("/usr/local/bin/my-tool_v2.1"), None);
    }

    #[test]
    fn test_sealer_round_trips_and_hides_plaintext() {
        let sealer = TestSealer::default();
        let secret = b"sk-proj-superSecretApiKey1234567890";
        let sealed = sealer.seal(secret).unwrap();
        assert!(!sealed.windows(secret.len()).any(|w| w == secret));
        let unsealed = sealer.unseal(&sealed).unwrap();
        assert_eq!(unsealed, secret);

        // Tampering fails integrity check.
        let mut tampered = sealed.clone();
        tampered[8] ^= 0xFF;
        assert!(sealer.unseal(&tampered).is_err());
    }
}
