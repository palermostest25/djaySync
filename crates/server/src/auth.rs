//! Accounts, devices and tokens.
//!
//! * Passwords: Argon2id (m=19 MiB, t=2, p=1; OWASP baseline), PHC strings.
//! * Tokens: 256-bit random, base64url, prefixed; only SHA-256 hashes stored.
//! * Access tokens are short-lived; refresh tokens rotate on every use and a
//!   reused (already rotated) refresh token revokes the whole device session.

use crate::error::{ApiError, ApiResult};
use crate::store::now;
use crate::AppState;
use argon2::password_hash::{
    rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString,
};
use argon2::{Algorithm, Argon2, Params, Version};
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use base64::Engine;
use djaysync_core::{AccountId, DeviceId};
use djaysync_protocol::Session;
use rand::RngCore;
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::sync::Arc;

pub const MIN_PASSWORD_CHARS: usize = 10;
pub const MAX_PASSWORD_BYTES: usize = 1024;

pub fn argon2() -> Argon2<'static> {
    Argon2::new(
        Algorithm::Argon2id,
        Version::V0x13,
        Params::new(19 * 1024, 2, 1, None).expect("argon2 params"),
    )
}

pub fn hash_password(pw: &str) -> anyhow::Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    Ok(argon2()
        .hash_password(pw.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .to_string())
}

pub fn verify_password(pw: &str, phc: &str) -> bool {
    match PasswordHash::new(phc) {
        Ok(h) => argon2().verify_password(pw.as_bytes(), &h).is_ok(),
        Err(_) => false,
    }
}

/// A fixed hash verified for unknown usernames so that response timing does
/// not reveal which accounts exist.
pub fn dummy_hash() -> &'static str {
    static H: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    H.get_or_init(|| hash_password("djaysync-dummy-password-for-timing").expect("hash"))
}

pub fn validate_username(u: &str) -> ApiResult<()> {
    let ok = (3..=32).contains(&u.len())
        && u.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.');
    if ok {
        Ok(())
    } else {
        Err(ApiError::bad_request(
            "username must be 3–32 characters: letters, digits, '.', '_' or '-'",
        ))
    }
}

pub fn validate_password(p: &str) -> ApiResult<()> {
    if p.chars().count() < MIN_PASSWORD_CHARS || p.len() > MAX_PASSWORD_BYTES {
        return Err(ApiError::bad_request(format!(
            "password must be at least {MIN_PASSWORD_CHARS} characters"
        )));
    }
    Ok(())
}

pub fn validate_device_name(n: &str) -> ApiResult<()> {
    if n.trim().is_empty() || n.chars().count() > 64 || n.chars().any(char::is_control) {
        return Err(ApiError::bad_request(
            "device name must be 1–64 printable characters",
        ));
    }
    Ok(())
}

pub fn random_token(prefix: &str) -> String {
    let mut b = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut b);
    format!(
        "{prefix}{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
    )
}

pub fn token_hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

/// Create a device and issue a token pair inside an open transaction.
#[allow(clippy::too_many_arguments)]
pub fn issue_session(
    c: &Connection,
    account: &str,
    username: &str,
    is_admin: bool,
    device_name: &str,
    existing_device: Option<&str>,
    access_ttl: u64,
    refresh_ttl_days: u64,
) -> ApiResult<Session> {
    let t = now();
    let device_id = match existing_device {
        Some(d) => d.to_string(),
        None => {
            let d = DeviceId::new().to_string();
            c.execute(
                "INSERT INTO devices (id, account_id, name, created_at, last_seen_at) VALUES (?1, ?2, ?3, ?4, ?4)",
                params![d, account, device_name, t],
            )?;
            d
        }
    };
    let access = random_token("dsa_");
    let refresh = random_token("dsr_");
    c.execute(
        "INSERT INTO tokens (token_hash, kind, account_id, device_id, expires_at, created_at) VALUES (?1, 'access', ?2, ?3, ?4, ?5)",
        params![token_hash(&access), account, device_id, t + access_ttl as i64, t],
    )?;
    c.execute(
        "INSERT INTO tokens (token_hash, kind, account_id, device_id, expires_at, created_at) VALUES (?1, 'refresh', ?2, ?3, ?4, ?5)",
        params![token_hash(&refresh), account, device_id, t + refresh_ttl_days as i64 * 86400, t],
    )?;
    Ok(Session {
        account_id: account.parse().map_err(|_| ApiError::internal())?,
        device_id: device_id.parse().map_err(|_| ApiError::internal())?,
        username: username.to_string(),
        is_admin,
        access_token: access,
        access_expires_in_secs: access_ttl,
        refresh_token: refresh,
    })
}

/// Revoke every token of a device.
pub fn revoke_device(c: &Connection, device: &str) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE tokens SET revoked = 1 WHERE device_id = ?1",
        [device],
    )?;
    c.execute("UPDATE devices SET revoked = 1 WHERE id = ?1", [device])?;
    Ok(())
}

/// Authenticated caller.
#[derive(Debug, Clone)]
pub struct Auth {
    pub account_id: AccountId,
    pub device_id: DeviceId,
    pub username: String,
    pub is_admin: bool,
}

impl Auth {
    pub fn account(&self) -> String {
        self.account_id.to_string()
    }
}

/// Look up an access token. Returns `None` for unknown, expired or revoked
/// tokens, disabled accounts and revoked devices.
pub fn lookup_access(c: &Connection, token: &str) -> rusqlite::Result<Option<Auth>> {
    let t = now();
    let row = c
        .query_row(
            "SELECT t.account_id, t.device_id, a.username, a.is_admin FROM tokens t \
             JOIN accounts a ON a.id = t.account_id JOIN devices d ON d.id = t.device_id \
             WHERE t.token_hash = ?1 AND t.kind = 'access' AND t.revoked = 0 AND t.expires_at > ?2 \
             AND a.disabled = 0 AND d.revoked = 0",
            params![token_hash(token), t],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, bool>(3)?,
                ))
            },
        )
        .optional()?;
    Ok(row.and_then(|(a, d, u, adm)| {
        Some(Auth {
            account_id: a.parse().ok()?,
            device_id: d.parse().ok()?,
            username: u,
            is_admin: adm,
        })
    }))
}

pub fn bearer(parts: &Parts) -> Option<&str> {
    let v = parts
        .headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?;
    let t = v.strip_prefix("Bearer ")?;
    (t.len() < 200 && t.starts_with("dsa_")).then_some(t)
}

impl FromRequestParts<Arc<AppState>> for Auth {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let token = bearer(parts)
            .ok_or_else(ApiError::unauthorized)?
            .to_string();
        let auth = state
            .db
            .call(move |c| {
                let a = lookup_access(c, &token)?;
                if let Some(a) = &a {
                    // Coarse last-seen tracking (at most once per minute).
                    c.execute(
                        "UPDATE devices SET last_seen_at = ?1 WHERE id = ?2 AND COALESCE(last_seen_at,0) < ?1 - 60",
                        params![now(), a.device_id.to_string()],
                    )?;
                }
                Ok(a)
            })
            .await?;
        auth.ok_or_else(ApiError::unauthorized)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn password_hash_round_trip() {
        let h = hash_password("correct horse battery").unwrap();
        assert!(h.starts_with("$argon2id$"));
        assert!(verify_password("correct horse battery", &h));
        assert!(!verify_password("wrong", &h));
        assert!(!verify_password("x", "not-a-phc"));
    }
    #[test]
    fn tokens_are_random_and_hashed() {
        let a = random_token("dsa_");
        let b = random_token("dsa_");
        assert_ne!(a, b);
        assert_eq!(token_hash(&a).len(), 32);
        assert!(a.len() > 40);
    }
}
