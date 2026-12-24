# Browser sessions

How a person signs in to the web client, and how its cookie authenticates. The decision is in
[ADR-0018](../adr/0018-browser-session.md).

## Configuration

- `identity.web_origin` (`RATATOSKR__IDENTITY__WEB_ORIGIN`) is the origin that the web client shares with this
  API. Rule V25 accepts an `https` origin without a path, a query or user information. It accepts `http` only for
  `localhost` and a loopback address.
- Without it the routes on this page answer `404 platform.route.not_found`, and Edge reads no session cookie.

## The sign-in code

- `POST /v1/sessions/browser/codes` takes `{"assertion": "…"}`, the assertion of `POST /v1/sessions/telegram`
  (ADR-0011). It answers `201` with `code` and `expires_at`. Only the Telegram service can sign one, so a browser
  has no use for this route.
- The Telegram account must be linked to an active user. If it is not, the answer is `404
  platform.resource.not_found`, no user is created and the assertion stays unused. An assertion that is not
  believed, or that was used before, gets `401`.
- The code is `XXXX-XXXX-XXXX`: 60 random bits in Crockford base32. It lives five minutes and works once. A user
  has at most one live code, because a new one replaces it. The database holds only the SHA-256 digest.
- A user gets at most five codes in a minute, then `429`. Every `429` of a request allowance, on this page and on
  every other route, carries `Retry-After`: the whole seconds after which the same request passes.

## Signing in

- `POST /v1/sessions/browser` takes `{"code": "…"}` and answers `201` with `session_id`, `user_id`, `issued_at`
  and `expires_at`. Case, spaces and dashes in the code do not matter; `O` counts as `0`, and `I` and `L` as `1`.
- The credential is only in `Set-Cookie`, never in a body:
  `__Host-ratatoskr-session=…; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=604800`.
- An unknown, used, replaced or expired code, and the code of a user that is no longer active, get one `401`.
- When the request carries a live session cookie, that session is revoked, so no session stays live that no
  browser holds.
- All callers together get 20 attempts in a minute, then `429`. Behind the tunnel Edge knows no trustworthy
  address of an anonymous caller.

## The cookie

- The session has the kind `browser` and the audience `<listener audience>:web`. A cookie value does not work as a
  bearer credential, and a bearer credential does not work in the cookie.
- Edge accepts the cookie on every route that takes a session. A request with an `Authorization` header is judged
  by that header alone, also when it is wrong. Bearer clients need nothing from this page.
- Edge never forwards the cookie to a domain service, and it removes `Set-Cookie` from the answer of one.
- An answer to a request with the cookie carries `X-Content-Type-Options: nosniff` and
  `Content-Security-Policy: default-src 'none'; frame-ancestors 'none'; sandbox`. It carries
  `Cache-Control: private, no-cache` when the route sets no other value. So a stored file that a browser opens from
  this origin does not run as a page of the web client.

## Forged requests

- A method other than `GET`, `HEAD` and `OPTIONS` that the cookie authenticates needs the header
  `X-Ratatoskr-Web-Request: 1` and an `Origin` equal to `identity.web_origin`. The sign-in, refresh and sign-out
  routes need both also without a cookie. Any other request gets `403`.
- The check comes before the credential, the rate limits and the database, so a forged request changes nothing and
  spends no allowance.

## Refresh and end

- `POST /v1/sessions/browser/refresh` replaces the credential of the same session and answers `200` with the body of
  a sign-in and a new cookie. The old credential stops working at once.
- A session ends seven days after the sign-in or the last refresh, and 30 days after the sign-in at the latest.
  `issued_at` stays the time of the sign-in.
- A refresh without a live session gets `401` and leaves the cookie alone. Two tabs share the cookie: the slower one
  gets the `401` while the browser already holds the new cookie. A replaced credential is therefore not treated as a
  theft.
- `DELETE /v1/sessions/browser` revokes the session at the server and answers `204` with a cookie of `Max-Age=0`. A
  repeat gets the same answer.
- `GET /v1/sessions` lists the session with the kind `browser`. `DELETE /v1/sessions/{session_id}` and
  `POST /v1/sessions/revoke-all` end it as they end every other session.

## Audit

- A code that is issued is `session.browser_code`, a sign-in `session.open_browser`, a refresh `session.refresh`, and
  a sign-out `session.revoke`.
- A refused assertion and a refused code leave a denied event. A refresh or sign-out without a live session leaves
  none, as a wrong bearer credential leaves none.
