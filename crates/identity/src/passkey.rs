//! Passkeys (ADR-0019): the everyday sign-in of a browser.
//!
//! `webauthn-rs` checks the ceremonies. This module owns what is around them: the challenges that
//! wait for their answer, and the table of the credentials.
//!
//! A challenge is in memory and not in the database. One Edge process runs (ADR-0010), a challenge
//! lives five minutes, and a page that loses one to a restart asks for another. So a caller without
//! a session cannot write a row by asking.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use platform_persistence::PersistenceError;
use serde_json::Value;
use sqlx::{PgExecutor, PgTransaction, Row as _};
use url::Url;
use uuid::Uuid;
use webauthn_rs::prelude::{
    CredentialID, DiscoverableAuthentication, Passkey, PasskeyRegistration, PublicKeyCredential,
    RegisterPublicKeyCredential, WebauthnError,
};
use webauthn_rs::{Webauthn, WebauthnBuilder};

use crate::{from_offset, to_offset};

/// How long a challenge waits for its answer.
pub const CHALLENGE_TTL: jiff::SignedDuration = jiff::SignedDuration::from_mins(5);

/// How old the sign-in of a session may be when it adds a passkey.
pub const RECENT_SIGN_IN: jiff::SignedDuration = jiff::SignedDuration::from_mins(10);

/// How many passkeys one user can have.
pub const MAX_PASSKEYS: usize = 10;

/// How many challenges of one kind wait at the same moment.
const MAX_CHALLENGES: usize = 512;

/// The name that an authenticator shows for the service and for the account. Platform knows no name
/// of a user, and the authenticator shows the service with its domain.
const NAME: &str = "Ratatoskr";

/// Why a ceremony did not start or did not end.
#[derive(Debug, thiserror::Error)]
pub enum CeremonyError {
    /// No such challenge waits: it is unknown, used or expired.
    #[error("no such challenge waits")]
    NoChallenge,
    /// Too many challenges wait already.
    #[error("too many challenges wait")]
    TooMany,
    /// The answer is not one of this service, or its signature or a flag is wrong.
    #[error("the answer was not accepted: {0}")]
    Refused(#[from] WebauthnError),
    /// The options could not be written as JSON.
    #[error("the options could not be written: {0}")]
    Options(#[from] serde_json::Error),
}

/// The challenges of one kind that wait for an answer.
struct Challenges<T>(Mutex<HashMap<Uuid, (jiff::Timestamp, T)>>);

impl<T> Challenges<T> {
    fn new() -> Self {
        Self(Mutex::new(HashMap::new()))
    }

    /// Keep `state` under `key`, in the place of an older one.
    fn put(&self, key: Uuid, state: T, now: jiff::Timestamp) -> Result<(), CeremonyError> {
        let mut waiting = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.retain(|_, (expires_at, _)| *expires_at > now);
        if waiting.len() >= MAX_CHALLENGES && !waiting.contains_key(&key) {
            return Err(CeremonyError::TooMany);
        }
        waiting.insert(key, (now + CHALLENGE_TTL, state));
        Ok(())
    }

    /// Take the challenge out, whatever its answer turns out to be: a challenge works once.
    fn take(&self, key: Uuid, now: jiff::Timestamp) -> Result<T, CeremonyError> {
        let mut waiting = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match waiting.remove(&key) {
            Some((expires_at, state)) if expires_at > now => Ok(state),
            _ => Err(CeremonyError::NoChallenge),
        }
    }
}

/// The relying party of this deployment, with the challenges it has sent.
pub struct RelyingParty {
    webauthn: Webauthn,
    /// By session: a session adds one passkey at a time.
    registrations: Challenges<PasskeyRegistration>,
    sign_ins: Challenges<DiscoverableAuthentication>,
}

impl core::fmt::Debug for RelyingParty {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RelyingParty").finish_non_exhaustive()
    }
}

impl RelyingParty {
    /// The relying party `rp_id` whose pages are at `origin` and nowhere else.
    ///
    /// # Errors
    ///
    /// [`CeremonyError::Refused`] when `rp_id` is not the host of `origin` or a parent domain of it.
    pub fn new(rp_id: &str, origin: &Url) -> Result<Self, CeremonyError> {
        Ok(Self {
            webauthn: WebauthnBuilder::new(rp_id, origin)?
                .rp_name(NAME)
                .timeout(CHALLENGE_TTL.unsigned_abs())
                .build()?,
            registrations: Challenges::new(),
            sign_ins: Challenges::new(),
        })
    }

    /// Start to add a passkey to `user_id` from `session_id`. Answers the creation options for
    /// `PublicKeyCredential.parseCreationOptionsFromJSON`.
    ///
    /// # Errors
    ///
    /// [`CeremonyError::TooMany`], or a failure to build the options.
    pub fn start_registration(
        &self,
        session_id: Uuid,
        user_id: Uuid,
        existing: Vec<CredentialID>,
        now: jiff::Timestamp,
    ) -> Result<Value, CeremonyError> {
        let (options, state) =
            self.webauthn
                .start_passkey_registration(user_id, NAME, NAME, Some(existing))?;
        let mut options = serde_json::to_value(options.public_key)?;
        // The sign-in page does not know who is there, so the authenticator must find the passkey by
        // itself. The crate asks for no discoverable credential, to spare the few slots of a
        // security key; without one this sign-in cannot work.
        if let Some(selection) = options
            .get_mut("authenticatorSelection")
            .and_then(Value::as_object_mut)
        {
            selection.insert("residentKey".to_owned(), "required".into());
            selection.insert("requireResidentKey".to_owned(), true.into());
        }
        self.registrations.put(session_id, state, now)?;
        Ok(options)
    }

    /// Check the answer to [`Self::start_registration`].
    ///
    /// # Errors
    ///
    /// [`CeremonyError::NoChallenge`] or [`CeremonyError::Refused`]. The challenge is used up.
    pub fn finish_registration(
        &self,
        session_id: Uuid,
        answer: &RegisterPublicKeyCredential,
        now: jiff::Timestamp,
    ) -> Result<Passkey, CeremonyError> {
        let state = self.registrations.take(session_id, now)?;
        Ok(self.webauthn.finish_passkey_registration(answer, &state)?)
    }

    /// Start a sign-in of a person that is not known yet. Answers the identifier of the challenge and
    /// the request options for `PublicKeyCredential.parseRequestOptionsFromJSON`.
    ///
    /// # Errors
    ///
    /// [`CeremonyError::TooMany`], or a failure to build the options.
    pub fn start_sign_in(&self, now: jiff::Timestamp) -> Result<(Uuid, Value), CeremonyError> {
        let (options, state) = self.webauthn.start_discoverable_authentication()?;
        let options = serde_json::to_value(options.public_key)?;
        let challenge_id = Uuid::new_v4();
        self.sign_ins.put(challenge_id, state, now)?;
        Ok((challenge_id, options))
    }

    /// Check the answer to the sign-in challenge `challenge_id` against the stored passkey that it
    /// names. Answers the user, or `None` when no active user has that passkey.
    ///
    /// The row is locked, so two sign-ins with one passkey cannot both read the same counter.
    ///
    /// # Errors
    ///
    /// A [`CeremonyError`] for a decision, inside `Ok`, and [`PersistenceError`] for a failure.
    pub async fn finish_sign_in(
        &self,
        transaction: &mut PgTransaction<'_>,
        challenge_id: Uuid,
        answer: &PublicKeyCredential,
        now: jiff::Timestamp,
    ) -> Result<Result<Option<Uuid>, CeremonyError>, PersistenceError> {
        let state = match self.sign_ins.take(challenge_id, now) {
            Ok(state) => state,
            Err(refused) => return Ok(Err(refused)),
        };
        let (user_id, credential_id) =
            match self.webauthn.identify_discoverable_authentication(answer) {
                Ok(identified) => identified,
                Err(refused) => return Ok(Err(refused.into())),
            };
        let row = sqlx::query(
            "select p.passkey_id, p.credential::text as credential
               from identity.passkeys p join identity.users u using (user_id)
              where p.credential_id = $1 and p.user_id = $2 and u.status = 'active'
                for update of p",
        )
        .bind(credential_id)
        .bind(user_id)
        .fetch_optional(&mut **transaction)
        .await
        .map_err(PersistenceError::Query)?;
        let Some(row) = row else {
            return Ok(Ok(None));
        };
        let passkey_id: Uuid = row.try_get("passkey_id").map_err(PersistenceError::Query)?;
        let mut passkey = decode(&row)?;
        let result = self
            .webauthn
            .finish_discoverable_authentication_v2(answer, state, &passkey);
        match result {
            Ok(result) => {
                passkey.update_credential(&result);
            }
            Err(refused) => return Ok(Err(refused.into())),
        }
        sqlx::query(
            "update identity.passkeys set credential = $2::jsonb, last_used_at = $3
              where passkey_id = $1",
        )
        .bind(passkey_id)
        .bind(encode(&passkey)?)
        .bind(to_offset(now))
        .execute(&mut **transaction)
        .await
        .map_err(PersistenceError::Query)?;
        Ok(Ok(Some(user_id)))
    }
}

fn encode(passkey: &Passkey) -> Result<String, PersistenceError> {
    serde_json::to_string(passkey)
        .map_err(|error| PersistenceError::Query(sqlx::Error::Encode(error.into())))
}

fn decode(row: &sqlx::postgres::PgRow) -> Result<Passkey, PersistenceError> {
    let credential: String = row.try_get("credential").map_err(PersistenceError::Query)?;
    serde_json::from_str(&credential)
        .map_err(|error| PersistenceError::Query(sqlx::Error::Decode(error.into())))
}

/// One passkey as its owner sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredPasskey {
    /// Its identity in this API. The credential id of the authenticator is not shown.
    pub passkey_id: Uuid,
    /// The name that the owner gave.
    pub name: String,
    /// When it was added.
    pub created_at: jiff::Timestamp,
    /// When it last signed somebody in.
    pub last_used_at: Option<jiff::Timestamp>,
}

/// The passkeys of `user_id`, oldest first, at most [`MAX_PASSKEYS`].
///
/// # Errors
///
/// [`PersistenceError::Query`] if the statement fails.
pub async fn list<'e, E>(executor: E, user_id: Uuid) -> Result<Vec<StoredPasskey>, PersistenceError>
where
    E: PgExecutor<'e>,
{
    sqlx::query(
        "select passkey_id, name, created_at, last_used_at from identity.passkeys
          where user_id = $1 order by created_at, passkey_id limit $2",
    )
    .bind(user_id)
    .bind(i64::try_from(MAX_PASSKEYS).unwrap_or(i64::MAX))
    .fetch_all(executor)
    .await
    .map_err(PersistenceError::Query)?
    .into_iter()
    .map(|row| {
        let last_used_at: Option<time::OffsetDateTime> = row.try_get("last_used_at")?;
        Ok(StoredPasskey {
            passkey_id: row.try_get("passkey_id")?,
            name: row.try_get("name")?,
            created_at: from_offset(row.try_get("created_at")?),
            last_used_at: last_used_at.map(from_offset),
        })
    })
    .collect::<Result<_, sqlx::Error>>()
    .map_err(PersistenceError::Query)
}

/// The credential ids of the passkeys of `user_id`, so that an authenticator does not add a second
/// passkey for the same account.
///
/// # Errors
///
/// [`PersistenceError::Query`] if the statement fails.
pub async fn credential_ids<'e, E>(
    executor: E,
    user_id: Uuid,
) -> Result<Vec<CredentialID>, PersistenceError>
where
    E: PgExecutor<'e>,
{
    sqlx::query_scalar("select credential_id from identity.passkeys where user_id = $1")
        .bind(user_id)
        .fetch_all(executor)
        .await
        .map_err(PersistenceError::Query)
}

/// Store `passkey` for `user_id`. `None` when the user has [`MAX_PASSKEYS`] already, or when the
/// credential is stored already.
///
/// # Errors
///
/// [`PersistenceError::Query`] if a statement fails.
pub async fn add(
    transaction: &mut PgTransaction<'_>,
    user_id: Uuid,
    name: &str,
    passkey: &Passkey,
    now: jiff::Timestamp,
) -> Result<Option<StoredPasskey>, PersistenceError> {
    // The lock on the user makes the count true for two sessions that add at the same moment.
    sqlx::query("select 1 from identity.users where user_id = $1 for update")
        .bind(user_id)
        .execute(&mut **transaction)
        .await
        .map_err(PersistenceError::Query)?;
    let passkey_id = Uuid::now_v7();
    let stored = sqlx::query(
        "insert into identity.passkeys
             (passkey_id, user_id, credential_id, credential, name, created_at)
         select $1, $2, $3, $4::jsonb, $5, $6
          where (select count(*) from identity.passkeys where user_id = $2) < $7
         on conflict (credential_id) do nothing",
    )
    .bind(passkey_id)
    .bind(user_id)
    .bind(passkey.cred_id().as_slice())
    .bind(encode(passkey)?)
    .bind(name)
    .bind(to_offset(now))
    .bind(i64::try_from(MAX_PASSKEYS).unwrap_or(i64::MAX))
    .execute(&mut **transaction)
    .await
    .map_err(PersistenceError::Query)?;
    Ok((stored.rows_affected() == 1).then(|| StoredPasskey {
        passkey_id,
        name: name.to_owned(),
        created_at: now,
        last_used_at: None,
    }))
}

/// The owner of a passkey.
///
/// # Errors
///
/// [`PersistenceError::Query`] if the statement fails.
pub async fn owner<'e, E>(executor: E, passkey_id: Uuid) -> Result<Option<Uuid>, PersistenceError>
where
    E: PgExecutor<'e>,
{
    sqlx::query_scalar("select user_id from identity.passkeys where passkey_id = $1")
        .bind(passkey_id)
        .fetch_optional(executor)
        .await
        .map_err(PersistenceError::Query)
}

/// Delete a passkey of `user_id`. Answers whether there was one. The row goes, because a public key
/// that signs nobody in has no further use, and the audit event keeps the fact.
///
/// # Errors
///
/// [`PersistenceError::Query`] if the statement fails.
pub async fn remove<'e, E>(
    executor: E,
    user_id: Uuid,
    passkey_id: Uuid,
) -> Result<bool, PersistenceError>
where
    E: PgExecutor<'e>,
{
    sqlx::query("delete from identity.passkeys where passkey_id = $1 and user_id = $2")
        .bind(passkey_id)
        .bind(user_id)
        .execute(executor)
        .await
        .map(|done| done.rows_affected() == 1)
        .map_err(PersistenceError::Query)
}

#[cfg(test)]
#[allow(clippy::expect_used, reason = "assertions in a test module")]
mod tests {
    use super::*;

    fn at(seconds: i64) -> jiff::Timestamp {
        jiff::Timestamp::from_second(1_700_000_000 + seconds).expect("an instant")
    }

    #[test]
    fn a_challenge_works_once_and_for_five_minutes() {
        let waiting = Challenges::new();
        let (once, late) = (Uuid::from_u128(1), Uuid::from_u128(2));
        waiting.put(once, "once", at(0)).expect("room");
        waiting.put(late, "late", at(0)).expect("room");
        assert_eq!(waiting.take(once, at(299)).expect("live"), "once");
        assert!(waiting.take(once, at(299)).is_err(), "used");
        assert!(waiting.take(late, at(300)).is_err(), "expired");
    }

    #[test]
    fn the_waiting_challenges_are_bounded_and_expired_ones_make_room() {
        let waiting = Challenges::new();
        for key in 0..MAX_CHALLENGES {
            waiting
                .put(Uuid::from_u128(key as u128), (), at(0))
                .expect("room");
        }
        let next = Uuid::from_u128(u128::MAX);
        assert!(matches!(
            waiting.put(next, (), at(1)),
            Err(CeremonyError::TooMany)
        ));
        waiting
            .put(Uuid::from_u128(1), (), at(1))
            .expect("a replacement needs no room");
        waiting
            .put(next, (), at(300))
            .expect("expired ones are gone");
    }
}
