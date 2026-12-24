# Passkeys

How an owner adds a passkey and signs in to the web client with it. A passkey opens the session of
[browser-sessions.md](browser-sessions.md); that page has the cookie, the check against forged requests, the refresh
and the sign-out. The decision is in [ADR-0019](../adr/0019-passkeys.md).

## Configuration

- `identity.passkey_rp_id` (`RATATOSKR__IDENTITY__PASSKEY_RP_ID`) is the relying party id. Rule V26 accepts the host
  of `identity.web_origin` or a parent domain of it, in lower case, and refuses an address, a single label other than
  `localhost`, and a value without a web origin.
- An authenticator binds a passkey to this id. A change of the id makes every stored passkey useless.
- Without the id the capability `sessions.passkeys` is absent from `GET /v1/capabilities`, and every route on this
  page answers `404 platform.route.not_found`.

## Adding a passkey

- `POST /v1/passkeys/registrations` answers `201` with `public_key`, the creation options in the JSON form of
  WebAuthn, and `expires_at`. The options ask for a discoverable credential and for user verification, ask for no
  attestation, and exclude the passkeys that the user has.
- It needs a session of the kind `browser` that signed in at most ten minutes ago. The code and a passkey count as a
  sign-in; a refresh does not. An older session gets `403 platform.auth.recent_sign_in_required`, another kind of
  session `403 platform.auth.forbidden`.
- `POST /v1/passkeys` takes `name` and `credential` and answers `201` with `passkey_id`, `name`, `created_at` and
  `last_used_at`. A name has 1 to 120 characters after trimming and no control character.
- A credential that does not answer the waiting challenge of this session gets `400`.
- A user has at most ten passkeys. One more gets `409 platform.passkey.limit_reached`.

## Signing in

- `POST /v1/sessions/passkey/challenges` answers `201` with `challenge_id`, `public_key` and `expires_at`. The
  options name no credential, so the authenticator offers what it has.
- `POST /v1/sessions/passkey` takes `challenge_id` and `credential` and answers as `POST /v1/sessions/browser` does,
  with the cookie.
- Edge checks the challenge, the type, the exact origin, the relying party id, the signature, the presence and the
  verification of the person, and the counter. A counter that does not advance is refused, unless the authenticator
  always reports zero.
- Every answer that signs nobody in gets the same `401`: a wrong one, a removed passkey, a used or expired
  challenge, and a user that is not active.
- All callers together get 60 challenges in a minute. The attempts share the 20 in a minute of the sign-in with a
  code. Beyond either the answer is `429` with `Retry-After`. A `429` because too many challenges are open has no
  such header.

## Challenges

- A challenge works once and lives five minutes. The first answer uses it up, accepted or not.
- A session has one waiting registration, and a new one replaces it.
- Edge keeps challenges in memory, at most 512 of each kind. A restart drops them, and the page asks again.

## Listing and removing

- `GET /v1/passkeys` lists the caller's passkeys, oldest first, without pages. It shows no credential id and no key.
- `DELETE /v1/passkeys/{passkey_id}` answers `204`. An unknown passkey and one of another user get the same `404`.
- A removal needs no recent sign-in and does not end sessions. The last passkey can be removed: the code from the
  bot always works, and it is the recovery.

## Storage and audit

- `identity.passkeys` holds the public key and the counter, which are no secret. A removal deletes the row.
- The events are `passkey.add`, `passkey.remove` and `session.open_passkey`. A refused sign-in, and an attempt to
  remove a passkey of another user, leave a denied event.
