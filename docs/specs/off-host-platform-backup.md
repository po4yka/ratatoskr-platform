# Off-host Platform backup

How Platform state, the configuration to restore it and the files of the services are kept outside the Raspberry
Pi, and how a restore is tested. Operators follow [deploy/backup/README.md](../../deploy/backup/README.md).

## The daily recovery set

- After the daily dump, `deploy/backup/ratatoskr-offhost-backup.sh` uploads two objects to S3-compatible storage:
  the PostgreSQL custom dump and the allowlisted Platform configuration. A host that names a Borg repository also
  uploads the export of its selected Borg archive. A host that names none needs no Borg client.
- The prefix of the set is the UTC day in the name of the dump, not the day of the run. East of UTC the dump of
  02:30 local time has the day before in its name.
- Every object is encrypted with age before the upload. The job never uploads plain recovery data.
- The job exits nonzero and uploads nothing when the dump or the named Borg archive is missing or empty, or when an
  allowlisted configuration file is missing. The same holds when the newest dump is older than 24 hours, or, for a
  run with `--date`, when it has another UTC date in its name.
- The storage does not enforce that an object stays unchanged: a second run for the same day writes the same
  names again. Object lock and bucket versioning are not required.
- The Pi holds only the age recipient. It never stores the private age identity.
- No private age identity and no S3 credential is in the repository or in the configuration snapshot. The snapshot
  leaves out the environment files of the off-host jobs.

## The files of the services

`deploy/backup/ratatoskr-offhost-files.py send` runs daily, after the dump and its copy. The paths are below
`/mnt/nvme/ratatoskr`.

| Copied | Layout below the root of the service in `blobs` |
|---|---|
| extractor, notes, sites, chatgpt, claude | `sha256/<2 hex>/<62 hex>` |
| knowledge | `sha256/<2 hex>/<all 64 hex>` |
| instagram | `objects/sha256/<64 hex>` |
| threads | `sha256/<64 hex>` |

| Not copied | Why |
|---|---|
| `blobs/ratatoskr-platform`, `archive-staging`, `staging`, and the folder of unfinished writes in each root | Temporary. Edge deletes a captured file after its operation |
| `blobs/ratatoskr-telegram` | The extractor keeps its own copy of each PDF that it read. The others are still in the chat |
| `sites` | The bundles are signed public images. Each site is deployed again |
| `notes/trees`, `notes/clients` | Obsidian Sync has the notes, and `clients` holds open tokens. Each Sync vault is connected again |
| The roots of Vault | Vault has its own S3 copy |
| The session of the channel digests | It is the Telegram account of the owner |
| The five key files that `deploy/backup/README.md` lists | With them the age key would open the accounts too |

### Packs and lists

- New files go into tar packs of about 1 GiB, and a larger file goes alone. A pack is encrypted with age before the
  upload and is at `<prefix>/files/packs/<time>-<number>.tar.age`. The provider sees sizes and times, and no digest.
- Each run that gets to its end uploads an encrypted list, `<prefix>/files/lists/<time>.json.gz.age`. It names the pack
  of each file and each problem. A set is complete only with its list.
- A service stores a file before the row that names it. So the first list after a dump has every file of the dump,
  except those that were deleted in between.
- Each file is read and compared with the digest in its name before it is packed. A damaged one is not sent. When an
  earlier pack has its good bytes, the list still names that pack.
- An entry that the layout of the store does not know is not sent. An absent blob root stops the run before it sends
  anything, because the playbook makes every root.
- The run fails when a file is damaged, unreadable, unknown or larger than the room on the disk. It sends the others
  first. A file that the service deletes meanwhile is no failure.
- 2 GiB of the disk stay free.

### Sending again

- A file is sent again in a new pack after 30 days. A lock of the bucket refuses to write an existing name, so no name
  is written twice.
- With a rule that deletes after 90 days, every dump of the last 60 days finds all its files, as long as the job ran
  daily. The bucket holds about three copies of each file.
- A file that is deleted on the host leaves the bucket at most 90 days later, plus the delay of the provider. Notes
  keeps the bytes of a removed connection and Threads runs no deletion of raw objects yet, so those files stay on the
  host and in the copy.
- `state.json` on the host says what was sent where. It counts only for the same endpoint, bucket, prefix and age
  recipient, and a pack that is no longer in the bucket does not count. Without it every file is sent again.

### The job

- One run at a time: a second one exits 75. Neither the dump nor its copy waits for this job.
- It runs as root with the capability to read every file and no other one. It writes only to
  `/mnt/nvme/backups/ratatoskr/offhost-files`; its temporary files are in memory.
- A run that is cut off keeps its finished packs and makes no list. The next run goes on from there.
- Each run removes its unfinished pack from the disk when it ends, also after a failure. After a kill the unit does it
  with `clean`, which leaves the pack of another run alone.
- `last-complete` in the same folder has the time of the last run without a problem. A failed run leaves it as it was,
  ends the unit with an error and names each problem in the journal. **Until the monitoring stack exists, a failure
  tells nobody.**

### The restore of the files

The private age key is never on the host, so a restore has two halves. Neither writes to the bucket.

- `fetch --identity FILE --out DIR` runs where the key is. It downloads the packs that one list names, decrypts them
  and writes each file only when its bytes have the digest in its name.
- With `--date DAY` it takes the first list that is not older than the newest dump of that UTC day. When there is none it
  takes the newest list and prints a warning. Without a date it takes the newest list. A day without a dump is refused,
  and so is a bucket without a list. A pack without a list opens with `age` and any `tar`, and `stream` checks its files.
- A pack that is absent or damaged does not stop it. It names each file that is missing, also those that the host could
  not send, and ends with `FAIL` and exit 1. A second run downloads only packs with files that are still missing.
- It refuses a folder with files that the list does not name, because a deleted file would come back with them.
- `stream DIR` writes the files as one tar with their number at the end.
- `unpack` runs as root on the new host and reads that stream. It refuses a name that no store has, a link, and bytes
  without the right digest. A stream that was cut off fails, also when it was cut between two files.
- `unpack` makes no blob root and stops when one is absent. Files and folders get the owner and group of the root of
  their service, folders its mode and files that mode without the execute bits. The times of the files stay.
- `unpack` replaces a damaged file and keeps a good one, so it can run again. A run that was cut off leaves nothing
  inside a store that the store does not know.
- The database is restored before the files, and no service runs until both are done.

Tests: `deploy/backup/tests/offhost_files_test.py`.

## Remote retention

- `deploy/backup/ratatoskr-offhost-lifecycle.sh` prints the recommended bucket lifecycle policy. A storage
  administrator applies it.
- It keeps daily sets, packs and lists for 90 days by default, and a deployment keeps them for at least that long. The window is
  independent of the fourteen local dumps, so changing the local count does not change it. The script accepts any
  positive number of days, so it does not stop an operator who sets a shorter window.
- It has one rule for the whole prefix, because a store reads the prefix of a rule as literal text. The rule also
  aborts an incomplete multipart upload after 7 days.

## The restore drill

- `deploy/backup/ratatoskr-offhost-drill.sh` runs weekly from a systemd timer on a separate verifier host.
- It downloads the dump of the previous UTC day, decrypts it with the age identity held on that host, restores it
  into a new scratch database, checks the schemas `identity`, `operations` and `platform_ingest` and their
  constraints, and drops the scratch database.
- It prints one result: `PASS`, or `FAIL` with the stage that failed and a nonzero exit. A missing, corrupt or
  undecryptable object is a failure. It never falls back to an older set.

## Recovering on a new board

- The runbook restores a replacement board from the remote set and the credentials that the operator holds, and
  needs nothing else.
- The configuration snapshot comes back before any service starts, and the dump is restored before the Platform
  services are enabled. The dump comes back with its owners and grants, so the role of each service exists before it.
  The drill restores without owners; `deploy/backup/tests/offhost_drill_test.sh` runs the command of the runbook and
  checks them.
- The files of the services come back after the dump and before any service starts.
- The preparation and download commands have a dry run. It names the remote set and the planned inputs, writes no
  live database and contacts no other destination.
- Continuous WAL shipping and replication to several clouds are left out on purpose.
