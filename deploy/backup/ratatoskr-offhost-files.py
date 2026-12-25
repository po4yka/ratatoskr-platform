#!/usr/bin/env python3
"""Copy the files of the services off the host, encrypted.

    ratatoskr-offhost-files.py send [--dry-run]                              on the host, daily
    ratatoskr-offhost-files.py clean                                         after a killed run
    ratatoskr-offhost-files.py fetch [--date DAY] --identity FILE --out DIR  where the age key is
    ratatoskr-offhost-files.py stream DIR                                    there too, to stdout
    ratatoskr-offhost-files.py unpack                                        on the new host, from stdin

New files go into tar packs of about 1 GiB, and each run that gets to its end sends a list that says
which pack holds which file. A file is sent again after 30 days, in a new pack, because the bucket
deletes by age and its lock refuses to overwrite. The host has the public age key only, so it cannot
read what it sent; `state.json` is its own note of that, and without it everything is sent again.

A restore has two halves for that reason: `fetch` decrypts on a computer that has the private key, and
`unpack` puts the files into the stores of the new host without it.

Python and not shell, because the packs, the list and the state are one set of records. Only the
standard library, `age` and AWS CLI. docs/specs/off-host-platform-backup.md has the rules.
"""

import argparse
import contextlib
import fcntl
import gzip
import hashlib
import io
import json
import os
import pathlib
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import time
from typing import NamedTuple

PACK_BYTES = 1024**3
SEND_AGAIN_SECONDS = 30 * 24 * 60 * 60
# PostgreSQL and the services write to the same disk.
RESERVE_BYTES = 2 * 1024**3
# The header and the padding of one file in a tar.
ENTRY_BYTES = 1024
CHUNK_BYTES = 1024**2

STAMP = re.compile(r"\d{8}T\d{6}Z")
# The last entry of a stream. A tar that was cut between two files looks like a whole one.
END = "end"

SPLIT = re.compile(r"([0-9a-f]{2})/([0-9a-f]{62})")
FLAT = re.compile(r"([0-9a-f]{64})")
# The folder repeats the start of the digest, and an unfinished write lies in the same folder.
FOLDER_AND_WHOLE = re.compile(r"([0-9a-f]{2})/(\1[0-9a-f]{62})")
UNFINISHED = re.compile(r"[0-9a-f]{2}/\.[0-9a-f]{64}\.[0-9a-f-]{36}\.tmp")


class Store(NamedTuple):
    """Where one service keeps its blobs below its root, as its own code has it."""

    folder: str
    name: re.Pattern
    # The folder of unfinished writes beside the blobs.
    temporary: str | None


STORES = {
    "ratatoskr-extractor": Store("sha256", SPLIT, "staging"),
    "ratatoskr-knowledge": Store("sha256", FOLDER_AND_WHOLE, None),
    "ratatoskr-notes": Store("sha256", SPLIT, "staging"),
    "ratatoskr-sites": Store("sha256", SPLIT, "staging"),
    "ratatoskr-chatgpt": Store("sha256", SPLIT, "staging"),
    "ratatoskr-claude": Store("sha256", SPLIT, "staging"),
    "ratatoskr-instagram": Store("objects/sha256", FLAT, "staging"),
    "ratatoskr-threads": Store("sha256", FLAT, "tmp"),
}


class Failure(Exception):
    """The run cannot go on."""

    def __init__(self, message, code=1):
        super().__init__(message)
        self.code = code


class Settings(NamedTuple):
    blob_dir: pathlib.Path
    state_dir: pathlib.Path
    bucket: str
    prefix: str
    recipient: str

    @classmethod
    def read(cls, command):
        def required(name, commands):
            value = os.environ.get(name, "")
            if not value and command in commands:
                raise Failure(f"{name} is required", 64)
            return value

        return cls(
            pathlib.Path(os.environ.get("RATATOSKR_OFFHOST_BLOB_DIR") or "/mnt/nvme/ratatoskr/blobs"),
            pathlib.Path(
                os.environ.get("RATATOSKR_OFFHOST_FILES_DIR") or "/mnt/nvme/backups/ratatoskr/offhost-files"
            ),
            required("RATATOSKR_OFFHOST_BUCKET", ("send", "fetch")),
            os.environ.get("RATATOSKR_OFFHOST_PREFIX") or "ratatoskr-platform",
            required("RATATOSKR_OFFHOST_AGE_RECIPIENT", ("send",)),
        )

    @property
    def stage(self):
        """Where a pack is until its upload."""
        return self.state_dir / "stage"

    @property
    def target(self):
        """What the state is about. In another bucket, or for another key, nothing is sent yet."""
        endpoint = os.environ.get("AWS_ENDPOINT_URL_S3", "")
        return f"{endpoint} {self.bucket}/{self.prefix} {self.recipient}"


def digest_of(path):
    """The digest that the path of a blob states, or None when no store has such a path."""
    service, _, rest = path.partition("/")
    store = STORES.get(service)
    if store is None or not rest.startswith(f"{store.folder}/"):
        return None
    name = store.name.fullmatch(rest[len(store.folder) + 1 :])
    return "".join(name.groups())[-64:] if name else None


def scan(blob_dir):
    """The size of each blob by its path below `blob_dir`, and each entry that no store makes."""
    sizes, problems = {}, {}
    for service, store in STORES.items():
        root = blob_dir / service
        if not root.is_dir():
            # The playbook makes every root, so this is a lost mount and not an empty store.
            raise Failure(f"the blob root is absent: {root}")
        steps = store.folder.split("/")
        for depth, step in enumerate(steps):
            known = {step, store.temporary} if depth == 0 else {step}
            for entry in entries(root.joinpath(*steps[:depth])):
                if entry.name not in known or not entry.is_dir(follow_symlinks=False):
                    problems[os.path.relpath(entry.path, blob_dir)] = "no store makes this entry"
        folders = [root / store.folder]
        while folders:
            for entry in entries(folders.pop()):
                path = os.path.relpath(entry.path, blob_dir)
                name = os.path.relpath(entry.path, root / store.folder)
                if entry.is_dir(follow_symlinks=False) and re.fullmatch("[0-9a-f]{2}", name) and store.name is not FLAT:
                    folders.append(entry.path)
                elif digest_of(path) and entry.is_file(follow_symlinks=False):
                    with contextlib.suppress(FileNotFoundError):
                        sizes[path] = entry.stat(follow_symlinks=False).st_size
                elif store.name is not FOLDER_AND_WHOLE or not UNFINISHED.fullmatch(name):
                    problems[path] = "no store makes this entry"
    return sizes, problems


def entries(folder):
    """The entries of a folder; none when the service has not made it yet, or has removed it."""
    try:
        with os.scandir(folder) as found:
            return sorted(found, key=lambda entry: entry.name)
    except FileNotFoundError:
        return []


class State:
    """Which pack holds which file, as this host remembers it."""

    def __init__(self, path, target):
        self.path, self.target = path, target
        self.sent = {}  # path of the file -> (name of the pack, when it was sent)
        try:
            stored = json.loads(path.read_text())
            if stored["target"] != target:
                raise ValueError("it is about another bucket or key")
            for pack, record in stored["packs"].items():
                for file in record["files"]:
                    self.sent[file] = (pack, int(record["sent"]))
        except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
            self.sent = {}
            say(f"no usable state, so every file is sent: {error}")

    def packs(self):
        packs = {}
        for file, (pack, _) in sorted(self.sent.items()):
            packs.setdefault(pack, []).append(file)
        return packs

    def keep(self, wanted):
        self.sent = {file: record for file, record in self.sent.items() if wanted(file, record[0])}

    def save(self):
        packs = {pack: {"sent": self.sent[names[0]][1], "files": names} for pack, names in self.packs().items()}
        replace_file(self.path, json.dumps({"target": self.target, "packs": packs}))


def replace_file(path, text):
    """Writes a file so that a cut leaves the old one or the new one."""
    partial = path.with_name(f"{path.name}.partial")
    with partial.open("w") as file:
        file.write(text)
        file.flush()
        os.fsync(file.fileno())
    partial.replace(path)


@contextlib.contextmanager
def only_run(state_dir):
    with (state_dir / "lock").open("w") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise Failure("another run is going on", 75) from None
        yield


@contextlib.contextmanager
def encrypted(recipient, target):
    """A stream that `age` encrypts into the file `target`."""
    age = subprocess.Popen(
        ["age", "--encrypt", "--recipient", recipient, "--output", str(target)], stdin=subprocess.PIPE
    )
    try:
        try:
            yield age.stdin
            age.stdin.close()
        except BrokenPipeError:
            pass  # `age` ended early, and its exit code below says so.
        if age.wait() != 0:
            raise Failure("age could not encrypt")
    finally:
        # After a failure `age` must not finish: the start of a pack would look like a whole one.
        if age.poll() is None:
            age.kill()
            age.wait()
        with contextlib.suppress(BrokenPipeError):
            age.stdin.close()


def aws(*arguments):
    done = subprocess.run(["aws", *arguments], stdout=subprocess.PIPE, text=True, check=False)
    if done.returncode != 0:
        raise Failure(f"aws {arguments[0]} {arguments[1]} failed with {done.returncode}")
    return done.stdout


def upload(settings, file, key):
    aws("s3", "cp", str(file), f"s3://{settings.bucket}/{key}", "--only-show-errors")
    file.unlink()


def names_in_bucket(settings, prefix):
    found = aws(
        "s3api", "list-objects-v2", "--bucket", settings.bucket, "--prefix", prefix,
        "--query", "Contents[].Key", "--output", "json",
    )  # fmt: skip
    return set(json.loads(found or "null") or [])


def free_bytes(path):
    return shutil.disk_usage(path).free


def batches(paths, sizes):
    """Groups of files for one pack each. A file above the size of a pack is alone."""
    batch, total = [], 0
    for path in paths:
        size = sizes[path] + ENTRY_BYTES
        if batch and total + size > PACK_BYTES:
            yield batch, total
            batch, total = [], 0
        batch.append(path)
        total += size
    if batch:
        yield batch, total


def add_file(tar, blob_dir, path):
    """Adds a file when its bytes have the digest in its name. Returns why it did not.

    Raises `FileNotFoundError` when the service has deleted it, which is no problem.
    """
    # The service owns the folder, so the name can lead to a link or a pipe by now.
    descriptor = os.open(blob_dir / path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with open(descriptor, "rb") as file:
        found = os.fstat(descriptor)
        if not stat.S_ISREG(found.st_mode):
            return "it is not a file"
        try:
            digest = hashlib.file_digest(file, "sha256").hexdigest()
        except OSError as error:
            return f"it cannot be read: {error.strerror}"
        if digest != digest_of(path):
            return "its bytes do not have the digest in its name"
        file.seek(0)
        entry = tarfile.TarInfo(path)
        entry.size, entry.mtime, entry.mode = found.st_size, int(found.st_mtime), 0o600
        try:
            tar.addfile(entry, file)
        except BrokenPipeError:
            raise
        except OSError as error:
            # The header is written, so what follows in this pack could not be read.
            raise Failure(f"{path} changed while it was read") from error
    return None


def make_pack(settings, batch, target, problems):
    """Encrypts the files of `batch` into `target`. Returns those that it holds and those that are gone."""
    added, gone = [], []
    with encrypted(settings.recipient, target) as stream:
        with tarfile.open(fileobj=stream, mode="w|", format=tarfile.GNU_FORMAT) as tar:
            for path in batch:
                try:
                    problem = add_file(tar, settings.blob_dir, path)
                except FileNotFoundError:
                    gone.append(path)
                    continue
                if problem:
                    problems[path] = problem
                else:
                    added.append(path)
    return added, gone


def send(settings, dry_run):
    sizes, problems = scan(settings.blob_dir)
    state = State(settings.state_dir / "state.json", settings.target)
    started = int(time.time())
    base = f"{settings.prefix}/files"
    if not dry_run:
        # What left the bucket, for whatever reason, is sent again.
        present = names_in_bucket(settings, f"{base}/packs/")
        state.keep(lambda file, pack: file in sizes and pack in present)

    new = [path for path in sizes if path not in state.sent]
    due = [path for path in sizes if path in state.sent and started - state.sent[path][1] >= SEND_AGAIN_SECONDS]
    due.sort(key=lambda path: state.sent[path][1])
    if dry_run:
        size = sum(sizes[path] for path in new + due)
        say(f"DRY-RUN: send {len(new)} new files and {len(due)} again, {size} bytes, to s3://{settings.bucket}/{base}")
        report(problems)
        return 0

    stamp = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime(started))
    stage = settings.stage
    shutil.rmtree(stage, ignore_errors=True)
    stage.mkdir(mode=0o700)
    packs = sent = 0
    for batch, total in batches(new + due, sizes):
        if free_bytes(stage) < total + total // 1000 + RESERVE_BYTES:
            problems.update(dict.fromkeys(batch, "the disk has no room to encrypt it"))
            continue
        target = stage / f"{stamp}-{packs + 1:04}.tar.age"
        added, gone = make_pack(settings, batch, target, problems)
        for path in gone:
            del sizes[path]
        if not added:
            target.unlink()
            continue
        pack = f"{base}/packs/{target.name}"
        upload(settings, target, pack)
        packs, sent = packs + 1, sent + len(added)
        state.sent.update(dict.fromkeys(added, (pack, started)))
        state.save()

    state.keep(lambda file, _pack: file in sizes)
    state.save()
    target = stage / f"{stamp}.json.gz.age"
    with encrypted(settings.recipient, target) as stream:
        stream.write(gzip.compress(json.dumps({"packs": state.packs(), "problems": problems}).encode()))
    upload(settings, target, f"{base}/lists/{target.name}")
    say(f"sent {sent} files in {packs} packs; the list {stamp} has {len(state.sent)} files")
    report(problems)
    if problems:
        return 1
    replace_file(settings.state_dir / "last-complete", f"{stamp}\n")
    return 0


@contextlib.contextmanager
def decrypted(settings, identity, key):
    """The content of an object, which `age` decrypts while it comes in."""
    source = f"s3://{settings.bucket}/{key}"
    download = subprocess.Popen(["aws", "s3", "cp", source, "-", "--only-show-errors"], stdout=subprocess.PIPE)
    age = subprocess.Popen(
        ["age", "--decrypt", "--identity", str(identity)], stdin=download.stdout, stdout=subprocess.PIPE
    )
    download.stdout.close()
    try:
        yield age.stdout
        while age.stdout.read(CHUNK_BYTES):
            pass
        # `age` first: with a wrong key it ends early, and the download only fails because of that.
        if age.wait() != 0 or download.wait() != 0:
            raise Failure(f"{key} cannot be downloaded and decrypted")
    finally:
        age.stdout.close()
        for process in (age, download):
            if process.poll() is None:
                process.kill()
            process.wait()


def write_checked(source, path, partial):
    """Writes the bytes of `source` to `partial`. Says whether they have the digest in `path`."""
    digest = hashlib.sha256()
    partial.unlink(missing_ok=True)
    with open(os.open(partial, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "wb") as file:
        while chunk := source.read(CHUNK_BYTES):
            digest.update(chunk)
            file.write(chunk)
    return digest.hexdigest() == digest_of(path)


def is_good(file, path):
    """Whether `file` is there with the bytes that the name of `path` states."""
    try:
        with open(os.open(file, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as content:
            return hashlib.file_digest(content, "sha256").hexdigest() == digest_of(path)
    except OSError:
        return False


def choose_list(settings, day):
    """The key of the list that belongs to the newest dump of `day`; without a day the newest list."""
    base = f"{settings.prefix}/files/lists/"
    lists = {}
    for key in names_in_bucket(settings, base):
        name = key.removeprefix(base)
        if STAMP.fullmatch(name.removesuffix(".json.gz.age")):
            lists[name[:16]] = key
    if not lists:
        raise Failure(f"no list of files below s3://{settings.bucket}/{base}")
    if day is None:
        return lists[max(lists)]
    dumps = [STAMP.search(key) for key in names_in_bucket(settings, f"{settings.prefix}/{day}/postgresql/")]
    if not any(dumps):
        raise Failure(f"no dump of {day} in the bucket")
    dump = max(found[0] for found in dumps if found)
    # A service stores a file before its row, so the first list after the dump has every file of it.
    after = [stamp for stamp in lists if stamp >= dump]
    if after:
        return lists[min(after)]
    say(f"WARNING: the newest list is older than the dump {dump}, so files of that day can be missing", sys.stderr)
    return lists[max(lists)]


def read_list(settings, identity, key):
    """The wanted files by their pack, and the problems that the run on the host had."""
    with decrypted(settings, identity, key) as stream:
        content = stream.read()
    try:
        stored = json.loads(gzip.decompress(content))
        packs, problems = stored["packs"], stored["problems"]
        for pack, paths in packs.items():
            if not pack.startswith(f"{settings.prefix}/files/packs/") or not all(map(digest_of, paths)):
                raise ValueError("it names what no backup makes")
    except (OSError, EOFError, ValueError, KeyError, TypeError, AttributeError) as error:
        raise Failure(f"{key} is not a list of files: {error}") from error
    return packs, problems


def fetch(settings, identity, out, day):
    key = choose_list(settings, day)
    packs, problems = read_list(settings, identity, key)
    say(f"the list {key}")
    wanted = {path for paths in packs.values() for path in paths}
    # Outside the folder, so that a run which was cut off leaves nothing between the files.
    partial = out.with_name(f"{out.name}.partial")
    out.mkdir(mode=0o700, parents=True, exist_ok=True)
    known = {os.path.relpath(file, out) for file in out.rglob("*") if not file.is_dir()}
    if any(digest_of(path) for path in known - wanted):
        raise Failure(f"{out} has files that this list does not name; take a new folder", 64)

    here = {path for path in known & wanted if is_good(out / path, path)}
    for number, (pack, paths) in enumerate(sorted(packs.items()), 1):
        missing = set(paths) - here
        if not missing:
            continue
        say(f"pack {number} of {len(packs)}: {len(missing)} files")
        try:
            with decrypted(settings, identity, pack) as stream, tarfile.open(fileobj=stream, mode="r|") as tar:
                for entry in tar:
                    if entry.name not in missing or not entry.isreg():
                        continue
                    if not write_checked(tar.extractfile(entry), entry.name, partial):
                        continue
                    os.utime(partial, (entry.mtime, entry.mtime))
                    (out / entry.name).parent.mkdir(mode=0o700, parents=True, exist_ok=True)
                    partial.replace(out / entry.name)
                    here.add(entry.name)
        except (Failure, tarfile.TarError) as error:
            say(f"PROBLEM: {pack}: {error}", sys.stderr)
        finally:
            partial.unlink(missing_ok=True)

    absent = dict.fromkeys(wanted - here, "it is not in its pack, or the pack cannot be read")
    for path, problem in problems.items():
        if path not in wanted:
            absent[path] = f"the host did not send it: {problem}"
    for path, problem in sorted(absent.items()):
        say(f"MISSING: {path!r}: {problem}", sys.stderr)
    if absent:
        say(f"FAIL: {len(absent)} files are missing, {len(here)} are in {out}", sys.stderr)
        return 1
    say(f"PASS: {len(here)} files are in {out}")
    return 0


def stream_files(out):
    """Writes the files of a `fetch` to stdout as one tar, for `unpack`."""
    if not out.is_dir():
        raise Failure(f"no such folder: {out}", 64)
    count = 0
    with tarfile.open(fileobj=sys.stdout.buffer, mode="w|", format=tarfile.GNU_FORMAT) as tar:
        for file in sorted(out.rglob("*")):
            path = os.path.relpath(file, out)
            if file.is_dir():
                continue
            if digest_of(path) is None:
                say(f"left out, because no store has it: {path!r}", sys.stderr)
                continue
            problem = add_file(tar, out, path)
            if problem:
                raise Failure(f"{path}: {problem}")
            count += 1
        content = str(count).encode()
        end = tarfile.TarInfo(END)
        end.size = len(content)
        tar.addfile(end, io.BytesIO(content))
    sys.stdout.buffer.flush()
    return 0


def make_folders(root, folder, owner):
    """Makes each folder between the root of a store and a blob, with the owner and mode of the root."""
    for step in [*reversed(folder.relative_to(root).parents), folder.relative_to(root)][1:]:
        made = root / step
        with contextlib.suppress(FileExistsError):
            made.mkdir(mode=0o700)
        found = made.lstat()
        if not stat.S_ISDIR(found.st_mode):
            raise Failure(f"not a folder: {made}")
        if (found.st_uid, found.st_gid) != (owner.st_uid, owner.st_gid):
            os.chown(made, owner.st_uid, owner.st_gid)
        # After the owner, because a change of it can clear the bit that hands the group down.
        made.chmod(stat.S_IMODE(owner.st_mode))


def unpack(settings):
    roots = {}
    for service in STORES:
        root = settings.blob_dir / service
        if not root.is_dir():
            raise Failure(f"the blob root is absent, so run the playbook first: {root}")
        roots[service] = root.stat()
    # Beside the stores and not in one, so that a run which was cut off leaves nothing in them.
    partial = settings.blob_dir / ".unpack.partial"
    stored = kept = 0
    ended = None
    try:
        with tarfile.open(fileobj=sys.stdin.buffer, mode="r|") as tar:
            for entry in tar:
                if ended is not None:
                    raise Failure("the stream goes on after its end")
                if entry.name == END and entry.isreg() and entry.size < 20:
                    ended = tar.extractfile(entry).read()
                    continue
                path = entry.name
                if digest_of(path) is None or not entry.isreg():
                    raise Failure(f"no store has {path!r}")
                if is_good(settings.blob_dir / path, path):
                    kept += 1
                    continue
                if not write_checked(tar.extractfile(entry), path, partial):
                    raise Failure(f"{path}: its bytes do not have the digest in its name")
                service = path.partition("/")[0]
                owner, target = roots[service], settings.blob_dir / path
                make_folders(settings.blob_dir / service, target.parent, owner)
                os.chown(partial, owner.st_uid, owner.st_gid)
                partial.chmod(owner.st_mode & 0o666)
                os.utime(partial, (entry.mtime, entry.mtime))
                partial.replace(target)
                stored += 1
    finally:
        partial.unlink(missing_ok=True)
    if ended != str(stored + kept).encode():
        raise Failure(f"the stream was cut off after {stored + kept} files; send it again")
    os.sync()
    say(f"PASS: stored {stored} files; {kept} were there already")
    return 0


def report(problems):
    for path, problem in sorted(problems.items())[:20]:
        say(f"PROBLEM: {path!r}: {problem}", sys.stderr)
    if problems:
        say(f"{len(problems)} problems, so this run failed", sys.stderr)


def say(message, stream=None):
    print(f"ratatoskr-offhost-files: {message}", file=stream or sys.stdout, flush=True)


def day_of_a_set(value):
    time.strptime(value, "%Y-%m-%d")
    return value


def main(arguments):
    parser = argparse.ArgumentParser(prog="ratatoskr-offhost-files.py")
    commands = parser.add_subparsers(dest="command", required=True)
    sending = commands.add_parser("send", help="on the host: encrypt and upload what is new")
    sending.add_argument("--dry-run", action="store_true", help="say what would be sent, and change nothing")
    commands.add_parser("clean", help="remove the pack that a killed run left on the disk")
    fetching = commands.add_parser("fetch", help="where the age key is: download, decrypt and check the files")
    fetching.add_argument("--date", type=day_of_a_set, help="the UTC day of the dump that you restore, YYYY-MM-DD")
    fetching.add_argument("--identity", type=pathlib.Path, required=True, help="the file with the private age key")
    fetching.add_argument("--out", type=pathlib.Path, required=True, help="the folder for the files")
    streaming = commands.add_parser("stream", help="write the files of a fetch to stdout")
    streaming.add_argument("folder", type=pathlib.Path)
    commands.add_parser("unpack", help="on the new host, as root: put a stream from stdin into the stores")
    options = parser.parse_args(arguments)
    try:
        settings = Settings.read(options.command)
        if options.command == "stream":
            return stream_files(options.folder)
        if options.command == "unpack":
            return unpack(settings)
        if options.command == "clean":
            with only_run(settings.state_dir):
                shutil.rmtree(settings.stage, ignore_errors=True)
            return 0
        for command in ("age", "aws"):
            if shutil.which(command) is None:
                raise Failure(f"missing required command: {command}", 69)
        if options.command == "fetch":
            return fetch(settings, options.identity, options.out.absolute(), options.date)
        if options.dry_run:
            return send(settings, dry_run=True)
        with only_run(settings.state_dir):
            try:
                return send(settings, dry_run=False)
            finally:
                # Up to the size of the largest file, on the disk of PostgreSQL. After a kill `clean` does it.
                shutil.rmtree(settings.stage, ignore_errors=True)
    except (Failure, OSError, tarfile.TarError) as error:
        say(error, sys.stderr)
        return getattr(error, "code", 1)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
