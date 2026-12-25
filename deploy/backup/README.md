# Backup, off-host recovery, and the restore that proves it

A backup nobody has restored is a file. Platform keeps local dumps for a damaged database and an
encrypted off-host copy for the loss of the disk or of the Raspberry Pi.

## Scope and recovery copies

Platform state is the `ratatoskr` PostgreSQL custom dump: `identity`, `operations`, and
`platform_ingest`. The daily dump writes to `/mnt/nvme/backups/ratatoskr` at 02:30. A host with a
second volume can copy `/mnt/nvme` there with a Borg job of its own. That copy is useful for a disk
failure but is **not** off-host.

At 04:00, `ratatoskr-offhost-backup.timer` makes a dated recovery set in one S3-compatible bucket:

- the completed PostgreSQL custom dump;
- an allowlisted configuration archive: the three Platform environment files and units, NATS
  configuration, and Platform's logrotate file; and
- on a host with Borg, an export of its latest completed archive.

The date of the set is the UTC day in the name of the dump.

Each object is encrypted with the configured public age recipient before upload. The Pi has no age
private identity. The configuration archive intentionally excludes
`/etc/ratatoskr/offhost-backup.env`, every age identity, and the NATS nkey seed: the S3 access
credential and recovery identity are operator-held bootstrap credentials, while the nkey is
regenerated following [`deploy/nats/README.md`](../nats/README.md).

`JetStream` is not backed up. It is a replayable delivery cache around `operations.outbox` and the
producers' event records; restoring it could replay work the database says is complete.

The files that the services keep are not in the dated set. At 04:30,
`ratatoskr-offhost-files.timer` copies them in [packs of their own](#the-files-of-the-services).
`ratatoskr-vault` copies its snapshots to S3 itself.

## Install the Pi replication job

The Pi needs Debian's `age` and AWS CLI v2. AWS CLI receives S3-compatible endpoint,
bucket and scoped upload credentials from the root-only environment file; no remote address or secret
is committed here.

```bash
sudo apt-get install age awscli
sudo install -d -m 0700 /mnt/nvme/backups/ratatoskr/offhost-stage
sudo install -m 0755 deploy/backup/ratatoskr-dump.sh /usr/local/bin/ratatoskr-dump.sh
sudo install -m 0755 deploy/backup/ratatoskr-offhost-backup.sh /usr/local/bin/ratatoskr-offhost-backup.sh
sudo install -d -m 0700 -o root -g root /mnt/nvme/backups/ratatoskr/offhost-files
sudo install -m 0755 deploy/backup/ratatoskr-offhost-files.py /usr/local/bin/ratatoskr-offhost-files.py
sudo install -m 0600 -o root -g root deploy/backup/offhost-backup.env.example \
  /etc/ratatoskr/offhost-backup.env
sudoedit /etc/ratatoskr/offhost-backup.env
sudo cp deploy/backup/ratatoskr-backup.{service,timer} \
  deploy/backup/ratatoskr-offhost-backup.{service,timer} \
  deploy/backup/ratatoskr-offhost-files.{service,timer} /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now ratatoskr-backup.timer ratatoskr-offhost-backup.timer \
  ratatoskr-offhost-files.timer
sudo systemctl start ratatoskr-backup.service
```

Leave `RATATOSKR_BORG_REPOSITORY` empty on a host without Borg. On a host with Borg, install the client
and set the variable to the repository that the root job writes. That job must end before 04:00, or
the timer must move with it.

The Pi credential is limited to `ListBucket`, `GetObject`, and `PutObject` under the Platform prefix.
It has neither `DeleteObject` nor permission to change lifecycle rules.

### Remote retention is administered at the bucket

Local retention is fourteen dumps; remote retention is independently ninety days. Generate the
checked recommendation with the script (the committed
[`offhost-lifecycle-90-days.json`](offhost-lifecycle-90-days.json) is its 90-day output):

```bash
deploy/backup/ratatoskr-offhost-lifecycle.sh --remote-keep-days 90 \
  > /tmp/ratatoskr-offhost-lifecycle.json
```

An S3 administrator — not the Pi upload credential — applies and reads it back:

```bash
aws s3api put-bucket-lifecycle-configuration --bucket "$RECOVERY_BUCKET" \
  --lifecycle-configuration file:///tmp/ratatoskr-offhost-lifecycle.json
aws s3api get-bucket-lifecycle-configuration --bucket "$RECOVERY_BUCKET"
```

It expires every object under the prefix after 90 days and aborts incomplete multipart uploads after
seven days. Object-lock, bucket versioning, or a second cloud are
not required by this change; enable them only as a separately designed storage policy.

### Mandatory dry-runs

These commands validate inputs and show intended work without uploading, exporting Borg data, or
creating a database:

```bash
sudo sh -c 'set -a; . /etc/ratatoskr/offhost-backup.env; set +a; \
  /usr/local/bin/ratatoskr-offhost-backup.sh --dry-run'
sudo sh -c 'set -a; . /etc/ratatoskr/offhost-backup.env; set +a; \
  /usr/local/bin/ratatoskr-offhost-files.py send --dry-run'
sudo /usr/local/bin/ratatoskr-offhost-lifecycle.sh --remote-keep-days 90 --dry-run > /dev/null
```

## The files of the services

`ratatoskr-offhost-files.py send` copies the blobs of eight services with the bucket, the credentials
and the age recipient of `/etc/ratatoskr/offhost-backup.env`. It needs no setting of its own. The rules
are in [the spec](../../docs/specs/off-host-platform-backup.md#the-files-of-the-services).

- **The first run sends everything** and can take hours. The unit ends a run after 20 hours. Finished
  packs count, and the next night goes on from there.
- **`state.json` in `/mnt/nvme/backups/ratatoskr/offhost-files` is only a cache.** The host cannot read
  the encrypted lists. So after its loss, on a new host, and after a change of the bucket or of the age
  key, everything is sent again. Nothing is lost by that; it costs the upload and the space of one more
  copy for 90 days.
- **Room on the disk:** one pack of 1 GiB, or the largest single file when that is larger, and 2 GiB
  that stay free. A file without that room is left out, the others go, and the run fails.
- **A failure is silent** until the monitoring stack exists. Look at it by hand:

  ```bash
  systemctl status ratatoskr-offhost-files.service --no-pager
  sudo cat /mnt/nvme/backups/ratatoskr/offhost-files/last-complete
  ```

  The unit is `failed` after a run with any problem, and the journal names each one. `last-complete`
  has the UTC time of the last run without one.

### What no backup holds

Five key files stay out of every copy on purpose: whoever gets the age key could otherwise use the
accounts too, and not only read the data. The owner keeps them in a password manager.

| File | Without it |
|---|---|
| `/etc/ratatoskr/secrets/vault-manifest-signing-seed` | Nobody can prove that an earlier snapshot of Vault is genuine. Nothing replaces it |
| `/etc/ratatoskr/secrets/github-credentials-key` | GitHub has to be connected again |
| `/etc/ratatoskr/secrets/x-token-encryption-key` | X has to be connected again |
| `/etc/ratatoskr/threads-token.key` | Threads has to be connected again |
| `/etc/ratatoskr/notes-secrets.key` | The stored Obsidian passwords cannot be read. After the loss of the disk each Sync vault has to be connected again in any case |

## Install the separate verifier

The verifier is a recovery consumer, not a second Ratatoskr host: it runs no Platform binary,
listener, durable Platform database, or scheduler. It is a separate Linux system with systemd,
Docker, PostgreSQL 17 in a disposable container, `age`, and AWS CLI v2. It holds the private age
identity outside the Pi's failure domain.

```bash
sudo apt-get install age awscli docker.io
sudo install -d -m 0700 /var/lib/ratatoskr-offhost-drill /etc/ratatoskr
sudo install -m 0755 deploy/backup/ratatoskr-offhost-drill.sh /usr/local/bin/ratatoskr-offhost-drill.sh
sudo install -m 0600 -o root -g root deploy/backup/offhost-drill.env.example \
  /etc/ratatoskr/offhost-drill.env
sudo install -m 0600 -o root -g root /secure/offboard/offhost-recovery.agekey \
  /etc/ratatoskr/offhost-recovery.agekey
sudoedit /etc/ratatoskr/offhost-drill.env
sudo docker run -d --name ratatoskr-offhost-drill-postgres --restart unless-stopped \
  -e POSTGRES_PASSWORD=CHANGE-ME postgres:17
sudo cp deploy/backup/ratatoskr-offhost-drill.{service,timer} /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now ratatoskr-offhost-drill.timer
```

The weekly Sunday timer verifies Saturday's UTC object. It downloads, decrypts, restores into an
ICU-collated scratch database, checks Platform schemas and constraints, drops that database, and
prints exactly `PASS: off-host restore drill` only after cleanup. Any failing stage prints
`FAIL: <stage>` and returns nonzero. Test it once before relying on the timer:

```bash
sudo sh -c 'set -a; . /etc/ratatoskr/offhost-drill.env; set +a; \
  /usr/local/bin/ratatoskr-offhost-drill.sh --dry-run'
sudo systemctl start ratatoskr-offhost-drill.service
sudo systemctl status ratatoskr-offhost-drill.service --no-pager
```

## Restore a replacement board from off-host copy only

This procedure deliberately uses neither the failed board's NVMe nor `/mnt/backup`. It assumes a
fresh board, a standard Platform release installation, a recovery-only S3 `GetObject` credential,
and the off-board age identity. Do not perform the extraction commands on a live board: the
configuration archive overwrites `/etc` paths by design.

1. Install the base OS dependencies and Platform release by the normal deployment procedure, but do
   **not** start Platform services. Install `age`, AWS CLI v2, Docker/PostgreSQL 17 and create
   `/etc/ratatoskr` plus the NVMe directories.
2. Export the recovery S3 environment and copy the age identity from its off-board custody to a
   root-only temporary path. Select the recovery date and download only the remote objects:

   ```bash
   day=YYYY-MM-DD
   base="${RATATOSKR_OFFHOST_PREFIX:-ratatoskr-platform}/$day"
   config_key=$(aws s3api list-objects-v2 --bucket "$RATATOSKR_OFFHOST_BUCKET" \
     --prefix "$base/configuration/" --query 'Contents[0].Key' --output text)
   dump_key=$(aws s3api list-objects-v2 --bucket "$RATATOSKR_OFFHOST_BUCKET" \
     --prefix "$base/postgresql/" --query 'Contents[0].Key' --output text)
   test "$config_key" != None && test "$dump_key" != None
   aws s3 cp "s3://$RATATOSKR_OFFHOST_BUCKET/$config_key" /root/configuration.tar.age
   aws s3 cp "s3://$RATATOSKR_OFFHOST_BUCKET/$dump_key" /root/ratatoskr.dump.age
   age --decrypt --identity /root/offhost-recovery.agekey --output /root/configuration.tar \
     /root/configuration.tar.age
   sudo tar --extract --file /root/configuration.tar --directory /
   age --decrypt --identity /root/offhost-recovery.agekey --output /root/ratatoskr.dump \
     /root/ratatoskr.dump.age
   ```

3. Recreate the NATS nkey and its non-backed-up seed following `deploy/nats/README.md`; restore the
   three Platform service units and environment files from the configuration archive before any
   Platform service starts. Recreate the PostgreSQL database/roles with
   `deploy/postgres/01-database-and-roles.sql`, then restore the remote dump and grants:

   ```bash
   docker exec -i shared-postgres psql -U postgres -d postgres < deploy/postgres/01-database-and-roles.sql
   sudo sh -c 'docker exec -i shared-postgres pg_restore -U postgres --dbname=ratatoskr \
     --no-owner --exit-on-error < /root/ratatoskr.dump'
   docker exec -i shared-postgres psql -U postgres -d ratatoskr < deploy/postgres/02-grants.sql
   sudo systemctl enable --now ratatoskr-edge ratatoskr-ingest ratatoskr-scheduler
   ```

4. Remove the temporary decrypted files and identity when the restore is checked. A remote Borg
   export, if there is one, is an additional recovery artifact; Platform state is restored from the
   database dump and configuration archive, not from another service's blobs.

Continuous WAL shipping is intentionally deferred. It would change this bounded daily recovery point
into a continuously credentialed remote transport with its own archive retention, monitoring,
ordering, and point-in-time recovery contract. It deserves a separate design; it is not a hidden
fallback in this daily-copy system.
