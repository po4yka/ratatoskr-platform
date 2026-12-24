# ADR-0018: The browser session and its sign-in code

> Status: Accepted
> Date: 2026-12-24

## Context

The web client had no sign-in of its own. It kept a bearer credential in `sessionStorage`, where every script of
the page can read it, and a person had to get that credential from another client. `ARCHITECTURE.md` section 6.2
names a browser session with its own audience, lifetime, rotation and revocation, and nothing opened one.

The web client and Edge share one origin behind nginx. The only external identity that Platform can verify is the
Telegram account (ADR-0011).

## Decision

1. **The bot carries the first sign-in.** The Telegram service gets a one-time code for a linked user, shows it in
   the private chat, and the person types it into the web client.
2. **The code route takes the assertion of ADR-0011 unchanged**, with the audience `edge`. Whoever holds such an
   assertion can already open a session of that user, so a second audience would separate nothing, and it would
   need a new key or a new claim in the Telegram service.
3. **The code route creates no user and tells the caller that an account is not linked.** The caller proved that
   it is the Telegram service, so the answer is no oracle for a stranger.
4. **The code has 60 random bits, five minutes and one use.** A person may type it, so it is shorter than a
   credential. All callers together get 20 attempts in a minute, which is 100 guesses in the life of a code against
   2^60 values. The limit protects the database; the size of the code protects the account.
5. **The credential is only in a `__Host-` cookie**, with `HttpOnly`, `Secure` and `SameSite=Strict`, as the site
   owner session does (ADR-0017 and `site_sessions.rs`). No script reads it and no body carries it.
6. **The cookie has its own audience.** A value taken from the cookie does not work as a bearer credential, and the
   check against forged requests cannot be passed around by moving a credential to the other place.
7. **An unsafe request needs a request header and the exact `Origin`.** `SameSite=Strict` is not enough alone: an
   independent site of the owner may live on a sibling host, which is the same site and another origin. The header
   and the origin come from the convention of the site owner session. A CSRF token would add a value to store,
   deliver and rotate, and it would protect against nothing more here.
8. **One session, rotated in place.** A separate refresh cookie, as a device has a refresh credential, would lie in
   the same cookie jar and travel to the same origin, so it would leak together with the first one.
9. **A replaced credential does not burn the session.** For a device a replay means a leak (ADR-0016). Two tabs of a
   browser share one cookie and may refresh together, so here a replay is ordinary.
10. **An answer to a cookie request is sandboxed.** The API serves bytes that other people wrote, such as files of a
    vault, on the origin of the web client. Without the sandbox an HTML file that a browser opens would act with the
    session.

## Rejected

- **A sign-in link instead of a code.** Telegram and other clients fetch links for a preview, and a link opens in the
  browser of the phone and not in the one where the person wants to sign in.
- **The Telegram Login Widget.** It loads a script of a third party into the web client, and its signature is made
  with the bot token, which Platform must not hold.
- **A password.** It adds a secret to store, to reset and to guess.

## Consequences

- A person who sends the code to somebody else signs that person in. The bot text must say so. The five minutes, the
  single use, the session list and the audit event limit the damage; nothing in the protocol removes it.
- Somebody who floods the sign-in route can use up its 20 attempts and block other sign-ins for that time. Sessions
  that are already open do not notice it.
- A credential from a stolen cookie works until the next refresh, the sign-out or 30 days after the sign-in,
  whichever comes first.
- The schema has one new table, `identity.browser_sign_in_codes`. A database that was created before this change does
  not get it, because there are no migrations: create the database again from `schema.sql`.
- `GET /v1/capabilities` needs a session, so the sign-in page cannot read it. A `404` of the sign-in route tells the
  page that the deployment has no browser sign-in.
