# Platform threat model

## Assets

Identity, sessions, device credentials, authorization, operation integrity, captures, public API availability, service commands, and audit records.

## Threats and controls

- **Authentication bypass:** secure sessions/tokens, exact validation, rotation, revocation.
- **Replay:** nonce, expiry, idempotency, assertion/device binding.
- **Browser credential theft:** the credential of a browser session is only in a host-only, `HttpOnly`,
  `Secure`, `SameSite=Strict` cookie, has its own audience, and is replaced by each refresh (ADR-0018).
- **Upload with a stolen browser session:** such a session can start an import of a ChatGPT or Claude archive. It is
  accepted because the user needs no agent then. The archive goes into the library of that user only. The ceiling of
  an archive, the room check of the host, the request limit and four deliveries at a time bound the disk. Knowledge
  keeps a cost limit for archives that is apart from the one for new work, so an import cannot use up the analysis
  of new captures. The preparation is audited with its session. The user can cancel the import until its delivery
  starts, and end the session.
- **Forged browser request:** an unsafe method that the cookie authenticates needs a request header that
  no other origin can send without a preflight, and the exact `Origin`. A sibling host of the web client
  is another origin and is refused.
- **Stored content that runs on the origin of the web client:** each answer to a cookie request is
  sandboxed by its content security policy and is not sniffed. A domain service cannot set a cookie.
- **Sign-in code guessing and theft:** 60 random bits, five minutes, one use, one live code for a user,
  a digest at rest, a process-wide limit and an audit event. A person who gives the code away signs the
  other person in; the bot text warns, and the session list shows it.
- **Passkey theft and forgery:** the authenticator signs a single-use, five-minute challenge for the
  exact origin and verifies the person. Edge refuses a sibling origin, a used challenge and a counter
  that does not advance, and stores no secret (ADR-0019).
- **Passkey left behind by a visitor:** only a browser session that signed in at most ten minutes ago adds
  one, each addition is audited, and the owner sees and removes it in the list.
- **Passkey challenge flooding:** challenges are in memory, bounded and expire, and all callers share a
  limit. A caller without a session cannot write a row by asking.
- **Privilege escalation:** deny-by-default ownership checks plus a live, per-request
  `platform.owner` grant check for every operational route; there is no public self-promotion path.
- **Operation spoofing:** authenticated service producers and valid state transitions.
- **Ingress/upload abuse:** rate, body, count, MIME, concurrency, and storage limits.
- **Event forgery:** constrained NATS subjects/service identities and schema validation.
- **Information disclosure:** authorization before existence, safe errors, redacted telemetry,
  fixed-column operational projections, and an anonymous status document that contains no raw
  service name, address, capability body, diagnostic, credential, or user identifier.
- **Status amplification:** the public status route reads cached readiness and gateway observations;
  it performs no request-time dependency fan-out and marks stale or absent evidence explicitly.
- **DoS/cost fan-out:** bounded queues, quotas, backpressure, cancellation, and per-principal limits.

Residual risks include compromised clients/administrators and dependency zero-days. Re-review for new auth methods, public routes, identity assertions, file types, or multi-tenancy.
