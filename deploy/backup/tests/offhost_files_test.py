#!/usr/bin/env python3
"""The copy of the files off the host, with real age, tar and AWS CLI against a local S3 server."""

import contextlib
import gzip
import hashlib
import importlib.util
import io
import json
import os
import pathlib
import signal
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest import mock

sys.dont_write_bytecode = True
HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import s3_stub  # noqa: E402

SCRIPT = HERE.parent / "ratatoskr-offhost-files.py"
spec = importlib.util.spec_from_file_location("offhost_files", SCRIPT)
files = importlib.util.module_from_spec(spec)
spec.loader.exec_module(files)

DAY = 24 * 60 * 60
START = 1_798_000_000
BUCKET = "backup-test"
PACKS = f"{BUCKET}/ratatoskr-platform/files/packs/"
LISTS = f"{BUCKET}/ratatoskr-platform/files/lists/"

# Where each service stores a blob, from the code of the service.
PLACES = {
    "ratatoskr-extractor": lambda d: f"sha256/{d[:2]}/{d[2:]}",
    "ratatoskr-knowledge": lambda d: f"sha256/{d[:2]}/{d}",
    "ratatoskr-notes": lambda d: f"sha256/{d[:2]}/{d[2:]}",
    "ratatoskr-sites": lambda d: f"sha256/{d[:2]}/{d[2:]}",
    "ratatoskr-chatgpt": lambda d: f"sha256/{d[:2]}/{d[2:]}",
    "ratatoskr-claude": lambda d: f"sha256/{d[:2]}/{d[2:]}",
    "ratatoskr-instagram": lambda d: f"objects/sha256/{d}",
    "ratatoskr-threads": lambda d: f"sha256/{d}",
}


class Host(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(prefix="ratatoskr-files-test.")
        self.addCleanup(folder.cleanup)
        self.root = pathlib.Path(folder.name)
        self.blobs, self.state = self.root / "blobs", self.root / "state"
        self.identity = self.root / "identity.txt"
        self.state.mkdir()
        for service in PLACES:
            (self.blobs / service).mkdir(parents=True)
        self.now = START
        self.server = s3_stub.start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        self.recipient = self.new_identity(self.identity)
        self.environment = {
            "PATH": os.environ["PATH"],
            "AWS_ACCESS_KEY_ID": "test",
            "AWS_SECRET_ACCESS_KEY": "test",
            "AWS_REGION": "auto",
            "AWS_ENDPOINT_URL_S3": f"http://127.0.0.1:{self.server.server_port}",
            "AWS_REQUEST_CHECKSUM_CALCULATION": "when_required",
            "AWS_EC2_METADATA_DISABLED": "true",
            "AWS_MAX_ATTEMPTS": "1",
            "NO_PROXY": "127.0.0.1",
            "RATATOSKR_OFFHOST_BUCKET": BUCKET,
            "RATATOSKR_OFFHOST_AGE_RECIPIENT": self.recipient,
            "RATATOSKR_OFFHOST_BLOB_DIR": str(self.blobs),
            "RATATOSKR_OFFHOST_FILES_DIR": str(self.state),
        }

    @staticmethod
    def new_identity(path):
        made = subprocess.run(["age-keygen", "-o", path], check=True, capture_output=True, text=True)
        return made.stderr.split()[-1]

    def put(self, service, content):
        """Stores `content` like the service, and returns its path below the blob folder."""
        path = f"{service}/{PLACES[service](hashlib.sha256(content).hexdigest())}"
        target = self.blobs / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(content)
        return path

    def run_script(self, *arguments):
        """The exit code; what the run printed is in `self.output`."""
        printed = io.StringIO()
        with (
            mock.patch.dict(os.environ, self.environment, clear=True),
            mock.patch.object(files.time, "time", lambda: self.now),
            contextlib.redirect_stdout(printed),
            contextlib.redirect_stderr(printed),
        ):
            code = files.main(list(arguments))
        self.output = printed.getvalue()
        return code

    def send(self, expected=0):
        code = self.run_script("send")
        self.assertEqual(code, expected, self.output)

    def later(self, days):
        self.now += int(days * DAY)

    def packs(self):
        return sorted(key for key in self.server.objects if key.startswith(PACKS))

    def decrypt(self, content):
        return subprocess.run(
            ["age", "--decrypt", "--identity", self.identity], input=content, check=True, capture_output=True
        ).stdout

    def newest_list(self):
        key = max(key for key in self.server.objects if key.startswith(LISTS))
        return json.loads(gzip.decompress(self.decrypt(self.server.objects[key])))

    def pack_content(self, key):
        """The files of one pack with their bytes and times."""
        with tarfile.open(fileobj=io.BytesIO(self.decrypt(self.server.objects[key]))) as tar:
            return {entry.name: (tar.extractfile(entry).read(), entry.mtime) for entry in tar}

    def listed(self):
        """What a restore of the newest list finds: each listed file, read from the pack it names."""
        found = {}
        for pack, paths in self.newest_list()["packs"].items():
            content = self.pack_content(f"{BUCKET}/{pack}")
            found.update({path: content[path][0] for path in paths})
        return found


class Send(Host):
    def test_every_store_comes_back_from_its_packs(self):
        expected = {self.put(service, f"private of {service}".encode()): service for service in PLACES}
        old = self.blobs / next(iter(expected))
        os.utime(old, (START - DAY, START - DAY))
        self.send()

        self.assertEqual(self.listed(), {path: f"private of {name}".encode() for path, name in expected.items()})
        self.assertEqual(self.pack_content(self.packs()[0])[next(iter(expected))][1], START - DAY)
        self.assertEqual(self.newest_list()["problems"], {})

    def test_the_provider_sees_no_content_and_no_digest(self):
        path = self.put("ratatoskr-claude", b"a private message")
        self.send()
        for key, content in self.server.objects.items():
            self.assertNotIn(b"a private message", content)
            self.assertNotIn(path[-62:], key)
            self.assertNotIn(path[-62:].encode(), content)

    def test_a_second_run_sends_only_what_is_new(self):
        first = self.put("ratatoskr-notes", b"one")
        self.send()
        second = self.put("ratatoskr-notes", b"two")
        self.later(1)
        self.send()
        self.assertEqual(len(self.packs()), 2)
        self.assertEqual(list(self.pack_content(self.packs()[1])), [second])
        self.assertEqual(self.listed(), {first: b"one", second: b"two"})

    def test_a_run_without_new_files_still_makes_a_list(self):
        self.put("ratatoskr-notes", b"one")
        self.send()
        self.later(1)
        self.send()
        self.assertEqual(len(self.packs()), 1)
        self.assertEqual(sum(key.startswith(LISTS) for key in self.server.objects), 2)

    def test_a_file_is_sent_again_after_30_days_in_a_new_pack(self):
        path = self.put("ratatoskr-notes", b"one")
        self.send()
        self.later(29)
        self.send()
        self.assertEqual(len(self.packs()), 1)
        self.later(1)
        self.send()
        self.assertEqual(len(self.packs()), 2)
        self.assertEqual(list(self.newest_list()["packs"]), [self.packs()[1].removeprefix(f"{BUCKET}/")])
        self.assertEqual(self.listed(), {path: b"one"})

    def test_a_deleted_file_is_not_sent_again_and_leaves_the_list(self):
        gone = self.put("ratatoskr-notes", b"one")
        kept = self.put("ratatoskr-notes", b"two")
        self.send()
        (self.blobs / gone).unlink()
        self.later(30)
        self.send()
        self.assertEqual(list(self.pack_content(self.packs()[1])), [kept])
        self.assertEqual(self.listed(), {kept: b"two"})

    def test_a_lost_state_sends_everything_again(self):
        path = self.put("ratatoskr-notes", b"one")
        self.send()
        for broken in (None, "not json", "[]", '{"target": 1}'):
            state = self.state / "state.json"
            state.unlink() if broken is None else state.write_text(broken)
            self.later(1)
            before = len(self.packs())
            self.send()
            self.assertEqual(len(self.packs()), before + 1, broken)
            self.assertEqual(self.listed(), {path: b"one"})

    def test_another_bucket_or_key_gets_everything(self):
        self.put("ratatoskr-notes", b"one")
        self.send()
        self.environment["RATATOSKR_OFFHOST_AGE_RECIPIENT"] = self.new_identity(self.root / "second.txt")
        self.identity = self.root / "second.txt"
        self.later(1)
        self.send()
        self.assertEqual(len(self.packs()), 2)
        self.assertEqual(list(self.listed().values()), [b"one"])

    def test_a_pack_that_left_the_bucket_is_made_again(self):
        path = self.put("ratatoskr-notes", b"one")
        self.send()
        del self.server.objects[self.packs()[0]]
        self.later(1)
        self.send()
        self.assertEqual(self.listed(), {path: b"one"})

    def test_a_cut_run_keeps_its_finished_packs_and_makes_no_list(self):
        paths = [self.put("ratatoskr-notes", bytes([number]) * 600) for number in range(3)]
        upload, calls = files.upload, []

        def cut(*arguments):
            calls.append(arguments)
            if len(calls) == 2:
                raise KeyboardInterrupt
            upload(*arguments)

        with mock.patch.object(files, "PACK_BYTES", 2000):
            with mock.patch.object(files, "upload", cut), self.assertRaises(KeyboardInterrupt):
                self.run_script("send")
            self.assertEqual(len(self.packs()), 1)
            self.assertFalse(any(key.startswith(LISTS) for key in self.server.objects))
            self.assertFalse((self.state / "last-complete").exists())
            self.later(1)
            self.send()
        self.assertEqual(len(self.packs()), 3)
        self.assertEqual(sorted(self.listed()), sorted(paths))
        self.assertFalse((self.state / "stage").exists())

    def kill_a_run(self):
        """A run that the system kills while a pack is on the disk."""
        path = self.put("ratatoskr-notes", b"one")
        tools = self.root / "tools"
        tools.mkdir()
        (tools / "age").write_text('#!/bin/sh\nfor last; do :; done\necho part > "$last"\nkill -9 "$PPID"\n')
        (tools / "age").chmod(0o755)
        environment = {**self.environment, "PATH": f"{tools}:{self.environment['PATH']}"}
        done = subprocess.run([sys.executable, SCRIPT, "send"], env=environment, capture_output=True)
        self.assertEqual(done.returncode, -signal.SIGKILL)
        self.assertEqual(len(list((self.state / "stage").iterdir())), 1)
        return path

    def test_clean_removes_what_a_killed_run_left(self):
        path = self.kill_a_run()
        with mock.patch.dict(self.environment):
            # The unit cleans up also when the settings are the reason for the failure.
            for name in ("RATATOSKR_OFFHOST_BUCKET", "RATATOSKR_OFFHOST_AGE_RECIPIENT"):
                del self.environment[name]
            self.assertEqual(self.run_script("clean"), 0, self.output)
        self.assertFalse((self.state / "stage").exists())
        self.send()
        self.assertEqual(self.listed(), {path: b"one"})

    def test_a_run_removes_what_a_killed_run_left(self):
        path = self.kill_a_run()
        self.send()
        self.assertFalse((self.state / "stage").exists())
        self.assertEqual(self.listed(), {path: b"one"})

    def test_clean_leaves_the_pack_of_a_run_that_goes_on(self):
        pack = self.state / "stage" / "1.tar.age"
        pack.parent.mkdir()
        pack.write_bytes(b"in work")
        with files.only_run(self.state):
            self.assertEqual(self.run_script("clean"), 75)
        self.assertTrue(pack.exists())

    def test_the_unit_cleans_up_after_every_end(self):
        unit = (HERE.parent / "ratatoskr-offhost-files.service").read_text().splitlines()
        self.assertIn("ExecStopPost=/usr/local/bin/ratatoskr-offhost-files.py clean", unit)

    def test_new_files_go_before_files_that_are_due(self):
        old = self.put("ratatoskr-notes", b"a" * 600)
        self.send()
        self.later(30)
        new = self.put("ratatoskr-threads", b"b" * 600)
        with mock.patch.object(files, "PACK_BYTES", 1000):
            self.send()
        self.assertEqual([list(self.pack_content(key)) for key in self.packs()], [[old], [new], [old]])

    def test_a_large_file_goes_alone_and_in_parts(self):
        large = self.put("ratatoskr-claude", os.urandom(20 * 1024 * 1024))
        small = self.put("ratatoskr-claude", b"small")
        with mock.patch.object(files, "PACK_BYTES", 1024 * 1024):
            self.send()
        self.assertCountEqual([list(self.pack_content(key)) for key in self.packs()], [[large], [small]])
        self.assertTrue(self.server.uploads, "the large pack went in parts")

    def test_a_damaged_file_is_not_sent_and_fails_the_run(self):
        damaged = self.put("ratatoskr-claude", b"right")
        good = self.put("ratatoskr-claude", b"good")
        (self.blobs / damaged).write_bytes(b"wrong")
        self.send(expected=1)
        self.assertEqual(self.listed(), {good: b"good"})
        self.assertEqual(list(self.newest_list()["problems"]), [damaged])
        self.assertIn(damaged, self.output)
        self.assertFalse((self.state / "last-complete").exists())

    def test_a_file_that_was_damaged_later_keeps_its_good_copy(self):
        path = self.put("ratatoskr-claude", b"right")
        self.send()
        (self.blobs / path).write_bytes(b"wrong")
        self.later(30)
        self.send(expected=1)
        self.assertEqual(self.listed(), {path: b"right"})
        self.assertEqual(list(self.newest_list()["problems"]), [path])

    def test_a_file_that_vanishes_while_the_run_reads_is_no_problem(self):
        gone = self.put("ratatoskr-claude", b"gone")
        kept = self.put("ratatoskr-claude", b"kept")
        scan = files.scan

        def scan_then_delete(blob_dir):
            found = scan(blob_dir)
            (self.blobs / gone).unlink()
            return found

        with mock.patch.object(files, "scan", scan_then_delete):
            self.send()
        self.assertEqual(self.listed(), {kept: b"kept"})

    def test_a_file_that_shrinks_while_it_is_packed_stops_the_run(self):
        path = self.put("ratatoskr-claude", b"c" * 5000)
        digest = files.hashlib.file_digest

        def digest_then_cut(file, name):
            found = digest(file, name)
            os.truncate(self.blobs / path, 10)
            return found

        with mock.patch.object(files.hashlib, "file_digest", digest_then_cut):
            self.send(expected=1)
        self.assertEqual(self.server.objects, {})

    def test_a_name_that_the_layout_does_not_know_fails_the_run(self):
        good = self.put("ratatoskr-notes", b"good")
        digest = hashlib.sha256(b"x").hexdigest()
        strange = {
            f"ratatoskr-notes/sha256/{digest}": "a flat name in a store with folders",
            f"ratatoskr-threads/sha256/{digest[:2]}/{digest[2:]}": "folders in a flat store",
            f"ratatoskr-knowledge/sha256/00/{'f' * 64}": "a folder that is not the start of the digest",
            "ratatoskr-instagram/sha256/file": "objects beside their folder",
            "ratatoskr-claude/exports/file": "a folder that no code of the service makes",
        }
        for path in strange:
            (self.blobs / path).parent.mkdir(parents=True, exist_ok=True)
            (self.blobs / path).write_bytes(b"x")
        link = self.blobs / f"ratatoskr-sites/sha256/{digest[:2]}/{digest[2:]}"
        link.parent.mkdir(parents=True)
        link.symlink_to(self.blobs / good)
        self.send(expected=1)
        self.assertEqual(self.listed(), {good: b"good"})
        self.assertEqual(len(self.newest_list()["problems"]), len(strange) + 1)

    def test_unfinished_writes_are_left_alone(self):
        for path in (
            "ratatoskr-notes/staging/0192.part",
            "ratatoskr-threads/tmp/0192",
            "ratatoskr-instagram/staging/0192",
            f"ratatoskr-knowledge/sha256/ab/.ab{'0' * 62}.0192f3c0-0000-7000-8000-000000000000.tmp",
        ):
            (self.blobs / path).parent.mkdir(parents=True, exist_ok=True)
            (self.blobs / path).write_bytes(b"half")
        self.send()
        self.assertEqual(self.packs(), [])

    def test_an_absent_blob_root_stops_the_run(self):
        self.put("ratatoskr-notes", b"one")
        (self.blobs / "ratatoskr-claude").rmdir()
        self.send(expected=1)
        self.assertIn("ratatoskr-claude", self.output)
        self.assertEqual(self.server.objects, {})

    def test_a_full_disk_leaves_out_the_large_file_only(self):
        large = self.put("ratatoskr-claude", b"l" * 5000)
        small = self.put("ratatoskr-claude", b"small")
        with (
            mock.patch.object(files, "PACK_BYTES", 2000),
            mock.patch.object(files, "free_bytes", lambda _path: files.RESERVE_BYTES + 4000),
        ):
            self.send(expected=1)
        self.assertEqual(self.listed(), {small: b"small"})
        self.assertEqual(list(self.newest_list()["problems"]), [large])
        self.later(1)
        self.send()
        self.assertCountEqual(self.listed(), [large, small])

    def test_a_refused_upload_fails_the_run_and_changes_no_state(self):
        path = self.put("ratatoskr-notes", b"one")
        self.server.refuse_writes = True
        self.send(expected=1)
        self.assertEqual(self.server.objects, {})
        self.assertFalse((self.state / "stage").exists(), "a pack must not fill the disk until the next night")
        self.server.refuse_writes = False
        self.send()
        self.assertEqual(self.listed(), {path: b"one"})

    def test_a_refused_age_key_uploads_nothing(self):
        self.put("ratatoskr-notes", b"one")
        self.environment["RATATOSKR_OFFHOST_AGE_RECIPIENT"] = "age1change-me"
        self.send(expected=1)
        self.assertFalse((self.state / "stage").exists())
        self.assertEqual(self.server.objects, {})

    def test_only_one_run_at_a_time(self):
        self.put("ratatoskr-notes", b"one")
        with files.only_run(self.state):
            self.send(expected=75)
        self.assertEqual(self.server.objects, {})
        self.send()

    def test_the_time_of_the_last_complete_set_is_on_the_host(self):
        self.put("ratatoskr-notes", b"one")
        self.send()
        first = (self.state / "last-complete").read_text()
        self.assertIn(f"{LISTS}{first.strip()}.json.gz.age", self.server.objects)

    def test_a_dry_run_changes_nothing(self):
        self.put("ratatoskr-notes", b"one")
        self.assertEqual(self.run_script("send", "--dry-run"), 0, self.output)
        self.assertIn("DRY-RUN", self.output)
        self.assertEqual(self.server.objects, {})
        self.assertEqual(list(self.state.iterdir()), [])


if __name__ == "__main__":
    unittest.main()
