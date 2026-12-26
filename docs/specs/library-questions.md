# Library questions

A signed-in user asks the own library in natural language. Edge takes the question and passes it to Knowledge, which
answers and keeps it: `docs/specs/library-questions.md` of `ratatoskr-knowledge` says how. The code is
`crates/public-api/src/library_questions.rs`.

| Route | Effect | Success |
|---|---|---|
| `POST /v1/library/questions` with `{question, families?}` and `Idempotency-Key` | asks | `202` and the question |
| `GET /v1/library/questions` with `limit` (1 to 50, default 20) and `cursor` | the questions, the newest first | `200` `{items, next_cursor?}` |
| `GET /v1/library/questions/{question_id}` | one question with its answer | `200` |
| `DELETE /v1/library/questions/{question_id}` | deletes the question and its answer | `204`, also when it is not there |

## Asking

- Every route needs a session, and every answer has `Cache-Control: no-store`.
- A question has 1 to 1000 characters after its outer white space is cut, and no U+0000. `families` limits it to some of
  `article`, `repository`, `social`, `ai_archive_conversation`, `ai_archive_project` and `note`. An unknown member or
  parameter is `400`, and Edge does not call Knowledge.
- `question_id` is the UUIDv5 of the 16 bytes of the user id followed by the key, in the namespace
  `8f053d11-3522-419f-ad10-7c2b46b2953e`. So the same key asks the same question again and gets its present state, and
  Platform stores no question, no key and no record of either.
- The same key with another text or other families is `409` (`platform.request.idempotency_conflict`).
- After a question was deleted, Knowledge knows nothing of it. The same key then asks anew, under the same
  `question_id`, and the answer costs again.
- A user can ask 10 questions in a minute. One more is `429` (`platform.limit.rate_exceeded`) with `Retry-After`. While
  5 questions wait for an answer, one more is `429` (`platform.library.open_question_limit_reached`). It has no
  `Retry-After`, because no time is known.

## Waiting for the answer

- A client reads the question every 2 seconds until it has `finished_at`. After 2 minutes it stops, says that the
  answer comes later, and reads again when the user looks. A question ends at the latest some 15 minutes after it
  was asked.
- Reading counts only for the ordinary allowance of the user, 120 requests in a minute by default
  (`RATATOSKR__PUBLIC__ACTOR_REQUESTS_PER_MINUTE`). One waiting question takes 30 of them.
- The states and the reasons of a failure are those of Knowledge. Edge passes them as they are, also one that it does
  not know. A client shows an unknown reason as a failure without a reason, and `finished_at` says whether an unknown
  state is final. `expired` is a reason: the question waited too long, and the user can ask again.
- `retry_at` of `limit_reached` is when the spend limit has room again. Without it only a higher limit helps.

## The answer

- A statement names its passages by `number`. `analysis_id` and `block_id` lead to the place in
  `GET /v1/library/items/{analysis_id}/document`.
- `added_on` of a passage is the day in UTC when this text came into the library, not when it was written. An imported
  archive has the day of its import. Knowledge calls it `date`.
- An entry of the list has no passages. The longest page of 50 entries is below the 1 MiB that Edge takes from Knowledge
  for the list.
- Every text is untrusted plain text of the user, a model or a source. A client escapes it and makes no link of any part
  of it, also not of the bare name of a site, which the checks of Knowledge let pass.

## Failures

- Knowledge that does not answer, or whose database fails, is `503` (`edge.upstream_unavailable`). So is a new question
  while Knowledge takes none. The other failures are those of the [library API](library-api.md#calling-knowledge).
- A question of another user and a missing one get the same `404` on a read.

## Capability

`library.ask` appears while the database answers and the last background observation of Knowledge declares
`library.ask`. Knowledge does so only while questions are on. The name goes with the next observation when they are
turned off or Knowledge stops. The routes do not look at it: with questions off, the list, the read and the deletion
still work, and only asking is refused.

## Privacy

Questions and answers are personal content. No log line, trace, audit entry, metric or operation of Platform has a part
of them, and no table has a row for them.

Tests: `crates/public-api/tests/library_questions.rs`, `crates/public-api/tests/capabilities.rs`.
