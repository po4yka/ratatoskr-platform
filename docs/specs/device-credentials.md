# Device credentials

How a user approves, lists and revokes devices and sessions. Credentials are shown once and stored only as
digests. The decision is in [ADR-0016](../adr/0016-device-credential-model.md).

## Device kinds

The kinds are `mobile`, `browser_extension`, `export_agent`, `obsidian_plugin` and `site_deployer`. Edge tells a
domain service the stored kind of the authenticated device. The tables are `identity.registered_devices` and
`identity.pairing_codes`.

## Creating a pairing code

- `POST /v1/devices/pairing-codes` needs a live session that is not a device session. A device session is refused
  with `401`, creates nothing and leaves a denied audit event.
- The request may pin an expected device kind and carry a label of up to 120 characters without a line break.
- A `site_deployer` code must also name its site, and only the Platform owner may create one. No other kind may
  name a site.
- The code is bound to the user, lives ten minutes and is returned once with its expiry. A new code replaces the
  pending code of the same user. The grant is audited.

## Redeeming a code

- `POST /v1/devices/pair` takes the code, a supported kind and an optional display name of up to 120 characters.
  It needs no session.
- In one transaction it consumes the code and creates one device, one device session, one device secret, one
  access credential and one refresh credential, and writes an allowed audit event. The secrets appear only in
  that response.
- An access credential lives one hour and a refresh credential 30 days.
- An unknown, expired, replaced or consumed code, and a kind other than the pinned one, get the same `401`. No
  device or session is created, and a denied audit event is written. An `obsidian_plugin` code, for example,
  works only for a device that declares that kind.
- `redeem` counts a wrong kind against a budget of five per code, after which the code is dead even for the right
  kind. Known gap: the route drops the refused transaction and the count with it, so over HTTP the budget is
  never spent. The process-wide limit of 20 pairing requests a minute does work.

## Opening and refreshing a session

- `POST /v1/sessions/device` opens a new session for an active device from its id and its device secret. A wrong
  secret, an unknown id and a revoked device get the same `401`.
- `POST /v1/sessions/refresh` returns a new access credential and a new refresh credential in one step, and the
  old refresh credential is consumed.
- Presenting a consumed refresh credential is a replay. It is refused, and its session can no longer authenticate
  or refresh.

## Listing and revoking

- The lists hold only the caller's active sessions and devices, with the time each was last seen. Revoked and
  expired rows are left out.
- Revoking a session or device of another user gives the same `404` as an unknown id and changes nothing. An id
  that exists for another user leaves a denied audit event.
- Deleting a device revokes the device and every session bound to it in one transaction. None of their
  credentials authenticates afterwards.
- Revoke-all ends every live session of the caller, the calling one too. It changes no other user's session, and
  it leaves the devices registered.

## Audit

Every grant, every refused pairing, device login or refresh, and every attempt to revoke a row of another user
leaves an audit event. It has the action, the outcome, the class of the target and the correlation id, and never
a pairing code, a credential or the presented attestation.

## Archive transfers

Every prepare, open, chunk, status and finalize request of an archive transfer needs a valid credential of the
device that the operation is bound to, and that device must be an active `export_agent` at that moment. A
revocation stops a transfer in progress: the next request is refused at authentication, and the acknowledged
chunks do not change.

Tests: `crates/public-api/tests/notes_routes.rs`.
