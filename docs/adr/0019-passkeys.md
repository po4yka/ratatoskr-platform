# ADR-0019: Passkeys, and the crate that checks them

> Status: Accepted
> Date: 2026-12-24

## Context

ADR-0018 signs a browser in with a code from the bot. That is a good first sign-in and a good recovery, and a tiring
everyday one: it needs a second application each time. A passkey is bound to the origin, so a copied page gets
nothing, and it leaves no secret at the server.

## Decision

1. **A passkey opens the browser session of ADR-0018**, with the same cookie, lifetime and revocation. There is one
   kind of session to list and to end.
2. **The code stays the first sign-in and the recovery.** A passkey is added only from a browser session that signed
   in at most ten minutes ago, because it outlives that session. A refresh keeps `issued_at`, so it does not count.
3. **The credential is discoverable and verifies the person.** The sign-in page does not know who is there and
   Platform has no user names, so the authenticator must find the passkey. User verification makes the passkey two
   factors, and it is the only thing that is asked.
4. **No attestation.** The owner chooses the authenticator, and nothing here would act on its model.
5. **Challenges are in memory.** One Edge process runs (ADR-0010). A challenge that is lost costs one more request,
   and a caller without a session cannot make Edge write a row.
6. **The relying party id is configuration, next to the web origin.** Without it the capability is absent and the
   routes refuse.

## The crate

`webauthn-rs` 0.6.3, with the feature `conditional-ui` for the sign-in without a user name and without its default
feature `attestation`.

| Option | Outcome |
|---|---|
| `webauthn-rs` 0.6.3 | **Chosen.** The Kanidm project maintains it, and its documentation names a security audit by SUSE product security. The 0.5 line needed OpenSSL. The 0.6 line does its cryptography in Rust, so nothing links to a system library and the `aarch64` build does not change. `cargo deny` reports no advisory for its graph. |
| `webauthn_rp` 0.3 | Rejected. It is strict and small, but one person maintains it and it needs the `rsa` 0.9 line, which RUSTSEC-2023-0071 covers. |
| `passkey-server` 0.1 | Rejected. Its first releases are recent and few projects use it. |
| Our own check on `aws-lc-rs` | Rejected. The part we need is about 300 lines, and each of them is a security decision that others have already made and had reviewed. |

Two costs come with it:

- **The licence.** `webauthn-rs`, its three sibling crates and `crypto-glue` are under MPL-2.0, which the list in `deny.toml` does not
  have. MPL-2.0 is a copyleft for each file: it asks to publish changes to its own files, and it does not reach the
  code that uses them. We change none of them. `deny.toml` therefore names these five crates as exceptions and does
  not allow the licence for every crate.
- **The graph.** It adds about 75 crates, most of them from RustCrypto, next to `aws-lc-rs`. The two do not meet: TLS
  and the assertions of ADR-0011 stay on `aws-lc-rs`.

The fleet has no rule that forbids OpenSSL. Its dependency guidance allows OpenSSL only when a cryptography dependency
needs it, and this one no longer does.

## Consequences

- A change of the relying party id, or of the domain of the web client, makes every passkey useless. The code from
  the bot still works, and the owners add new passkeys.
- The crate asks for no discoverable credential by default, to spare the few slots of a security key. We ask for one,
  so a security key without a free slot cannot be added.
- Passkeys that a platform account synchronises are as safe as that account. The list and the removal are the answer
  to a lost one.
- The removal of a passkey does not end the sessions that it opened. The session list does that.
- The schema has one new table, `identity.passkeys`. There are no migrations: create an older database again from
  `schema.sql`.
