# Off-host Platform backup

How Platform state and the configuration to restore it are kept outside the Raspberry Pi, and how a restore is
tested. Operators follow [deploy/backup/README.md](../../deploy/backup/README.md).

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

## Remote retention

- `deploy/backup/ratatoskr-offhost-lifecycle.sh` prints the recommended bucket lifecycle policy. A storage
  administrator applies it.
- It keeps daily sets for 90 days by default, and a deployment keeps them for at least that long. The window is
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
  services are enabled.
- The preparation and download commands have a dry run. It names the remote set and the planned inputs, writes no
  live database and contacts no other destination.
- Continuous WAL shipping and replication to several clouds are left out on purpose.
