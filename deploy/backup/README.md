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
     --prefix "$base/configuration/" --query 'Contents[-1].Key' --output text)
   dump_key=$(aws s3api list-objects-v2 --bucket "$RATATOSKR_OFFHOST_BUCKET" \
     --prefix "$base/postgresql/" --query 'Contents[-1].Key' --output text)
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
   Platform service starts. Stop every Ratatoskr service that the installation started, because an
   open session stops the restore of the database. Then make the roles and restore the dump:

   ```bash
   sudo systemctl stop 'ratatoskr-*.timer' 'ratatoskr-*.service'
   docker exec -i shared-postgres psql -U postgres -d postgres < deploy/postgres/01-database-and-roles.sql
   sudo sh -c 'docker exec -i shared-postgres pg_restore -U postgres --dbname=postgres \
     --clean --if-exists --create --exit-on-error < /root/ratatoskr.dump'
   ```

   `--create` drops the empty database and makes it again from the dump, with its locale, its owners
   and its grants. **Do not use `--no-owner`:** every table would belong to `postgres`, and the
   services could not write to their own schemas. Each role that owns something in the dump has to
   exist first, those of the other services included.
4. [Put the files of the services back](#restore-the-files-of-the-services), while the services are
   still stopped.
5. When the dump is not the newest one, [repeat the deletions of the library](#repeat-the-deletions-of-the-library).
6. Start the services:

   ```bash
   sudo systemctl enable --now ratatoskr-edge ratatoskr-ingest ratatoskr-scheduler
   ```

7. Remove the temporary decrypted files and identity when the restore is checked. A remote Borg
   export, if there is one, is an additional recovery artifact.

### Repeat the deletions of the library

A dump that is not the newest one has items that a user deleted after it. The newest dump that can be read knows them,
and its rows contain those of every older one. Decrypt it as `/root/newest.dump`, and run this while the services are
still stopped:

```bash
docker exec -i shared-postgres psql -U postgres -d ratatoskr -v ON_ERROR_STOP=1 \
  -c 'truncate operations.library_deletions'
sudo sh -c 'docker exec -i shared-postgres pg_restore -U postgres --dbname=ratatoskr --data-only \
  --schema=operations --table=library_deletions --exit-on-error < /root/newest.dump'
docker exec -i shared-postgres psql -U postgres -d ratatoskr -v ON_ERROR_STOP=1 -c "
  update operations.library_deletions
     set step = 'analyses', attempts = 0, attempted_at = null, reopened_at = now(), next_attempt_at = now()"
```

After its start Edge asks each service again. What a user captured after the deletion stays. A deleted source that a user
brought back is deleted again (`docs/specs/library-deletion.md`).

### Restore the files of the services

The database comes first, and no service runs before the files are back. The private age key stays on
the computer of the owner, so that computer decrypts. A Mac is enough, and nothing here needs a GNU
tool: `brew install python age awscli`. The computer needs

- a checkout of this repository and Python 3.11 or newer; the Python that macOS brings is older;
- the recovery-only S3 credential in the environment: `RATATOSKR_OFFHOST_BUCKET`, the AWS variables of
  `offhost-backup.env.example`, and `RATATOSKR_OFFHOST_PREFIX` when the host sets it;
- room for all files.

1. Download, decrypt and check. Take the same day as for the dump, and a folder outside every Git checkout,
   because the files are private data in the clear:

   ```bash
   python3 deploy/backup/ratatoskr-offhost-files.py fetch --date "$day" \
     --identity /secure/offhost-recovery.agekey --out ~/ratatoskr-restored-files
   ```

   `PASS` means that every file of the list is there with the right digest. `FAIL` names each file that
   is missing; the others are there and can go to the host. The same command again goes on where it
   ended. A new day needs a new folder.

   A night can have a dump and no list, for example while the first run still goes on. `fetch` then
   takes the first list of a later night, which has the files of the dump too. When the host was lost
   before that, it takes the last older list and prints a `WARNING`. The packs that were sent after that
   list are in the bucket all the same. Get each of them by hand, also when there is no list at all,
   **after** the last `fetch`; the next step checks every file:

   ```bash
   mkdir -p ~/ratatoskr-restored-files
   prefix="${RATATOSKR_OFFHOST_PREFIX:-ratatoskr-platform}"
   aws s3 ls "s3://$RATATOSKR_OFFHOST_BUCKET/$prefix/files/packs/"
   aws s3 cp "s3://$RATATOSKR_OFFHOST_BUCKET/$prefix/files/packs/NAME.tar.age" - |
     age --decrypt --identity /secure/offhost-recovery.agekey |
     tar -xf - -C ~/ratatoskr-restored-files
   ```
2. Send the files to the new host. The playbook has made the blob roots by then:

   ```bash
   python3 deploy/backup/ratatoskr-offhost-files.py stream ~/ratatoskr-restored-files |
     ssh HOST sudo /usr/local/bin/ratatoskr-offhost-files.py unpack
   ```

   When `sudo` asks for a password there, it cannot do so in a pipe. Then use a file on the NVMe:

   ```bash
   ssh -t HOST 'sudo install -d -m 0700 -o "$USER" /mnt/nvme/restore'
   python3 deploy/backup/ratatoskr-offhost-files.py stream ~/ratatoskr-restored-files |
     ssh HOST 'umask 077; cat > /mnt/nvme/restore/files.tar'
   ssh -t HOST 'sudo sh -c "/usr/local/bin/ratatoskr-offhost-files.py unpack < /mnt/nvme/restore/files.tar" &&
     rm /mnt/nvme/restore/files.tar'
   ```

   `unpack` ends with `PASS` and the number of files. After any failure run it again: it keeps what is
   good. It takes the owner and the modes from the root of each service.
3. Delete `~/ratatoskr-restored-files`. It has the private data in the clear.

What the files do not bring back:

- **The Sync vaults.** Connect each one again. **Never create an empty tree of a Sync vault**, neither
  below `/mnt/nvme/ratatoskr/notes/trees` nor for a test: the watcher reads an empty tree as "every note
  was deleted". A tree that is absent only stops the watcher.
- **The sites.** Deploy each one again.
- **The keys** of [the table above](#what-no-backup-holds). They come from the password manager, before
  the services start.

The daily sweeps of ChatGPT and Claude do not delete restored files. They never touch a file that a row
names, which is why the database comes first. A raw export without a row stays for 31 days after the
restored database first sees it, and any other file without a row goes after a day, as it would have on
the old host. `unpack` keeps the times of the files, because the sweeps read them. The tests are in
`crates/chatgpt-archive/tests/blob_sweep.rs` of `ratatoskr-chatgpt` and
`crates/claude-archive/tests/blob_sweep.rs` of `ratatoskr-claude`:
`an_old_blob_without_a_row_goes_and_every_other_one_stays`,
`the_month_of_a_raw_archive_begins_when_this_database_first_sees_it` and
`a_file_from_before_the_database_stays`.

The first backup after the restore sends everything again, because the new host has no `state.json`.

Continuous WAL shipping is intentionally deferred. It would change this bounded daily recovery point
into a continuously credentialed remote transport with its own archive retention, monitoring,
ordering, and point-in-time recovery contract. It deserves a separate design; it is not a hidden
fallback in this daily-copy system.
