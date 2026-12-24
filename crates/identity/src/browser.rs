//! The browser sign-in (ADR-0018): the one-time code that a linked user gets from the bot, and the
//! `browser` session that lives in a cookie.
//!
//! The code exists in plaintext only in the answer that carries it, and the table holds its digest,
//! as for every other secret of this crate. A person may have to type it, so it is shorter than a
//! credential: 60 random bits, which the lifetime and the rate limit of the route protect.

use platform_persistence::PersistenceError;
use sqlx::{PgExecutor, PgTransaction, Row as _};
use uuid::Uuid;

use crate::{NewSession, SecretDigest, Session, SessionKind, from_offset, to_offset};

/// How long a code is acceptable. Long enough to read it on a phone and type it on a computer.
pub const CODE_TTL: jiff::SignedDuration = jiff::SignedDuration::from_mins(5);

/// How long a browser session lives without a refresh.
pub const BROWSER_LIFETIME: jiff::SignedDuration = jiff::SignedDuration::from_hours(24 * 7);

/// How long after the sign-in a browser session ends, whatever its refreshes.
pub const BROWSER_MAX_AGE: jiff::SignedDuration = jiff::SignedDuration::from_hours(24 * 30);

/// The digits of a code: Crockford base32, which has no `I`, `L`, `O` and `U`.
const DIGITS: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// How many digits a code has, each worth five bits.
const CODE_DIGITS: usize = 12;

/// The audience of a session that lives in the browser cookie of the listener `audience`.
///
/// Its own audience, so a cookie credential never authenticates as a bearer credential and the
/// reverse, as [`crate::session::site_audience`] does for a site.
#[must_use]
pub fn browser_audience(audience: &str) -> String {
    format!("{audience}:web")
}

/// A fresh code as a person reads it, `XXXX-XXXX-XXXX`, and the digest of its canonical form.
///
/// # Errors
///
/// [`PersistenceError::Query`] carrying the failure of the system's random generator.
pub fn mint_code() -> Result<(String, SecretDigest), PersistenceError> {
    use aws_lc_rs::rand::SecureRandom as _;

    let mut bytes = [0_u8; CODE_DIGITS];
    aws_lc_rs::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| {
            PersistenceError::Query(sqlx::Error::Configuration(
                "the system random generator would not produce a sign-in code".into(),
            ))
        })?;
    // 256 is a multiple of 32, so the remainder favours no digit.
    let digits: Vec<char> = bytes
        .iter()
        .filter_map(|byte| DIGITS.get(usize::from(byte % 32)))
        .map(|digit| char::from(*digit))
        .collect();
    let canonical: String = digits.iter().collect();
    let shown = digits
        .chunks(4)
        .map(|group| group.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("-");
    Ok((shown, SecretDigest::of(&canonical)))
}

/// The digest of a code as a person typed it: case, spaces and dashes do not matter, and `O`, `I`
/// and `L` are read as the digits they look like. `None` for text that is no code.
#[must_use]
pub fn code_digest(typed: &str) -> Option<SecretDigest> {
    if typed.len() > 64 {
        return None;
    }
    let canonical = typed
        .chars()
        .filter(|character| !character.is_ascii_whitespace() && *character != '-')
        .map(|character| match character.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            other => other,
        })
        .collect::<String>();
    let valid =
        canonical.len() == CODE_DIGITS && canonical.bytes().all(|digit| DIGITS.contains(&digit));
    valid.then(|| SecretDigest::of(&canonical))
}

/// Store the digest of a new code of `user_id`. A user has one row, so a new code replaces the one
/// before it, and the table cannot grow with the number of sign-ins.
///
/// Answers when the code expires, or `None` for a user that is not active.
///
/// # Errors
///
/// [`PersistenceError::Query`] if the statement fails.
pub async fn issue_code<'e, E>(
    executor: E,
    user_id: Uuid,
    code: SecretDigest,
    now: jiff::Timestamp,
) -> Result<Option<jiff::Timestamp>, PersistenceError>
where
    E: PgExecutor<'e>,
{
    let expires_at = now + CODE_TTL;
    let stored = sqlx::query(
        "insert into identity.browser_sign_in_codes (user_id, code_hash, created_at, expires_at)
         select user_id, $2, $3, $4 from identity.users where user_id = $1 and status = 'active'
         on conflict (user_id) do update
            set code_hash = excluded.code_hash, created_at = excluded.created_at,
                expires_at = excluded.expires_at, consumed_at = null",
    )
    .bind(user_id)
    .bind(code.as_bytes().as_slice())
    .bind(to_offset(now))
    .bind(to_offset(expires_at))
    .execute(executor)
    .await
    .map_err(PersistenceError::Query)?;
    Ok((stored.rows_affected() == 1).then_some(expires_at))
}

/// Consume a live code. Answers its user, or `None` for a code that is unknown, replaced, expired
/// or used, and for a user that is no longer active: one refusal, because the presenter is
/// untrusted.
///
/// # Errors
///
/// [`PersistenceError::Query`] if the statement fails.
pub async fn redeem_code<'e, E>(
    executor: E,
    code: SecretDigest,
    now: jiff::Timestamp,
) -> Result<Option<Uuid>, PersistenceError>
where
    E: PgExecutor<'e>,
{
    sqlx::query_scalar(
        "update identity.browser_sign_in_codes c
            set consumed_at = $2
           from identity.users u
          where c.code_hash = $1 and c.consumed_at is null and c.expires_at > $2
            and u.user_id = c.user_id and u.status = 'active'
         returning c.user_id",
    )
    .bind(code.as_bytes().as_slice())
    .bind(to_offset(now))
    .fetch_optional(executor)
    .await
    .map_err(PersistenceError::Query)
}

/// Open a browser session of `user_id` at the audience of [`browser_audience`].
///
/// # Errors
///
/// [`PersistenceError::Query`] if the insert fails.
pub async fn open_session<'e, E>(
    executor: E,
    user_id: Uuid,
    audience: &str,
    token: SecretDigest,
    now: jiff::Timestamp,
) -> Result<Session, PersistenceError>
where
    E: PgExecutor<'e>,
{
    crate::session::create_session(
        executor,
        &NewSession {
            user_id,
            kind: SessionKind::Browser,
            device_id: None,
            audience,
            token: Some(token),
            issued_at: now,
            expires_at: now + BROWSER_LIFETIME,
        },
    )
    .await
}

/// Replace the credential of the live browser session that `presented` authenticates, and extend
/// the session to [`BROWSER_LIFETIME`] from now, but never past [`BROWSER_MAX_AGE`] after its
/// sign-in. `issued_at` stays the time of the sign-in.
///
/// A replaced credential is only unknown afterwards. It is no evidence of a theft, as a spent
/// refresh link of a device is: two tabs of one browser share the cookie and may refresh at the same
/// moment.
///
/// # Errors
///
/// [`PersistenceError::Query`] if the statement fails.
pub async fn rotate_session(
    transaction: &mut PgTransaction<'_>,
    presented: SecretDigest,
    replacement: SecretDigest,
    audience: &str,
    now: jiff::Timestamp,
) -> Result<Option<Session>, PersistenceError> {
    let row = sqlx::query(
        "update identity.sessions
            set token_hash = $2, last_seen_at = $4,
                expires_at = least($5, issued_at + make_interval(secs => $6))
          where token_hash = $1 and audience = $3 and kind = 'browser'
            and revoked_at is null and expires_at > $4
            and issued_at + make_interval(secs => $6) > $4
         returning session_id, user_id, issued_at, expires_at",
    )
    .bind(presented.as_bytes().as_slice())
    .bind(replacement.as_bytes().as_slice())
    .bind(audience)
    .bind(to_offset(now))
    .bind(to_offset(now + BROWSER_LIFETIME))
    .bind(BROWSER_MAX_AGE.as_secs_f64())
    .fetch_optional(&mut **transaction)
    .await
    .map_err(PersistenceError::Query)?;
    row.map(|row| {
        Ok(Session {
            session_id: row.try_get("session_id").map_err(PersistenceError::Query)?,
            user_id: row.try_get("user_id").map_err(PersistenceError::Query)?,
            kind: SessionKind::Browser,
            device_id: None,
            audience: audience.to_owned(),
            issued_at: from_offset(row.try_get("issued_at").map_err(PersistenceError::Query)?),
            expires_at: from_offset(row.try_get("expires_at").map_err(PersistenceError::Query)?),
            revoked_at: None,
            last_seen_at: Some(now),
        })
    })
    .transpose()
}
