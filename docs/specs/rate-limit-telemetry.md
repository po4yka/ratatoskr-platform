# Rate-limit telemetry

How the per-actor request allowance shows up on the metrics surface. Operators see it; a refused caller sees
only the `429` contract fault (`platform.limit.rate_exceeded`) and `Retry-After`.

- The limiter counts each admission decision once, at the moment it decides. A new caller of the limiter is
  counted without code of its own.
- The series is `platform_rate_limit_decisions_total` with exactly one label, `outcome`: `admitted` when the
  request spent a token, `refused` when the allowance was exhausted.
- The series never carries an identifier of a user, a device or a route. Counting changes nothing in the
  refusal itself.
- The name belongs to the documented instrument set. A name that enters or leaves the exported set breaks the
  test that pins the set.
