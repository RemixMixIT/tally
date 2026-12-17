#!/usr/bin/env python3
"""Filing script checks. No network and no real OneDrive."""

import hashlib
import importlib.machinery
import importlib.util
import json
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("tally-onedrive-filer")
loader = importlib.machinery.SourceFileLoader("tally_onedrive_filer", str(SCRIPT))
spec = importlib.util.spec_from_loader("tally_onedrive_filer", loader)
filer = importlib.util.module_from_spec(spec)
loader.exec_module(filer)


class FakeTransport:
    def __init__(self, fail_copy=False):
        self.files = {}
        self.fail_copy = fail_copy
        self.copy_calls = 0

    def exists(self, remote):
        return remote in self.files

    def download(self, remote):
        if remote not in self.files:
            raise filer.TransportError("missing")
        return self.files[remote]

    def copyto_immutable(self, local, remote):
        self.copy_calls += 1
        if self.fail_copy:
            raise filer.TransportError("test-only bad target")
        if remote in self.files:
            raise filer.TransportError("immutable")
        self.files[remote] = Path(local).read_bytes()


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def write_job(root: Path, job_id: int, payload: bytes, name: str, folder: str, kind="approval", bad=False):
    digest = sha(payload)
    rel = Path("documents") / f"{digest}.pdf"
    local = root / rel
    local.parent.mkdir(parents=True, exist_ok=True)
    local.write_bytes(payload)
    job = root / "filing-outbox" / str(job_id)
    job.mkdir(parents=True)
    manifest = {
        "job_id": job_id,
        "document_id": 7,
        "display_id": "D-000123",
        "kind": kind,
        "target_folder": folder,
        "files": [
            {
                "role": "signed",
                "name": name,
                "sha256": digest,
                "rel_path": rel.as_posix(),
            }
        ],
        "max_attempts": 3,
    }
    if bad:
        manifest["test_only_bad_target"] = True
    (job / "manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    return digest, job


class FilerTests(unittest.TestCase):
    def test_personal_drive_is_required(self):
        self.assertTrue(
            filer.remote_is_personal(
                {"onedrive": {"type": "onedrive", "drive_type": "personal", "token": "hidden"}},
                "onedrive:",
            )
        )
        self.assertFalse(
            filer.remote_is_personal(
                {"onedrive": {"type": "onedrive", "drive_type": "business"}},
                "onedrive:",
            )
        )
        self.assertFalse(filer.remote_is_personal({}, "onedrive:"))

    def test_copy_then_download_back_matches(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            payload = b"%PDF-1.4 synthetic test record\n"
            digest, _job = write_job(
                root,
                1,
                payload,
                "2026-12-17 Board minutes Synthetic test record SIGNED.pdf",
                "Documents/Financial/RemixMix/Synthetic test record",
            )
            transport = FakeTransport()
            filer.process_root(root, transport, [0, 0, 0], lambda _seconds: None, "local:")
            result = json.loads((root / "filing-outbox" / "1" / "result.json").read_text())
            self.assertEqual(result["state"], "filed")
            self.assertEqual(result["attempts"][0]["observed_sha256"], digest)
            remote = (
                "local:Documents/Financial/RemixMix/Synthetic test record/"
                "2026-12-17 Board minutes Synthetic test record SIGNED.pdf"
            )
            self.assertEqual(transport.files[remote], payload)
            self.assertEqual(transport.copy_calls, 1)

    def test_bad_target_tries_three_times_and_writes_nothing(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_job(
                root,
                4,
                b"synthetic test record",
                "2026-12-17 Board minutes Synthetic test record SIGNED.pdf",
                "Documents/Financial/RemixMix/Synthetic test record/bad-target",
                bad=True,
            )
            transport = FakeTransport()
            filer.process_root(root, transport, [0, 0, 0], lambda _seconds: None, "local:")
            result = json.loads((root / "filing-outbox" / "4" / "result.json").read_text())
            self.assertEqual(result["state"], "failed")
            self.assertEqual([row["attempt"] for row in result["attempts"]], [1, 2, 3])
            self.assertTrue(all(row["error"] == "test-only bad target" for row in result["attempts"]))
            self.assertEqual(transport.copy_calls, 0)
            self.assertEqual(transport.files, {})

    def test_copy_failure_tries_three_times(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_job(
                root,
                5,
                b"synthetic test record",
                "file SIGNED.pdf",
                "Documents/Financial/RemixMix/Board Minutes/2026",
            )
            transport = FakeTransport(fail_copy=True)
            filer.process_root(root, transport, [0, 0, 0], lambda _seconds: None, "local:")
            result = json.loads((root / "filing-outbox" / "5" / "result.json").read_text())
            self.assertEqual(result["state"], "failed")
            self.assertEqual(transport.copy_calls, 3)
            self.assertEqual(transport.files, {})

    def test_a_different_file_with_the_same_name_is_not_overwritten(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            payload = b"synthetic test record new"
            digest, _job = write_job(
                root,
                6,
                payload,
                "2026-12-17 Board minutes Note SIGNED.pdf",
                "Documents/Financial/RemixMix/Board Minutes/2026",
            )
            remote = (
                "local:Documents/Financial/RemixMix/Board Minutes/2026/"
                "2026-12-17 Board minutes Note SIGNED.pdf"
            )
            original = b"already there"
            transport = FakeTransport()
            transport.files[remote] = original
            filer.process_root(root, transport, [0, 0, 0], lambda _seconds: None, "local:")
            self.assertEqual(transport.files[remote], original)
            suffixed = (
                "local:Documents/Financial/RemixMix/Board Minutes/2026/"
                "2026-12-17 Board minutes Note SIGNED (Doc D-000123).pdf"
            )
            self.assertEqual(transport.files[suffixed], payload)
            result = json.loads((root / "filing-outbox" / "6" / "result.json").read_text())
            self.assertEqual(result["state"], "filed")
            self.assertEqual(result["attempts"][-1]["observed_sha256"], digest)

    def test_same_hash_is_already_filed_and_is_not_copied_again(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            payload = b"synthetic test record same"
            write_job(
                root,
                8,
                payload,
                "note SIGNED.pdf",
                "Documents/Financial/RemixMix/Board Minutes/2026",
            )
            remote = "local:Documents/Financial/RemixMix/Board Minutes/2026/note SIGNED.pdf"
            transport = FakeTransport()
            transport.files[remote] = payload
            filer.process_root(root, transport, [0, 0, 0], lambda _seconds: None, "local:")
            self.assertEqual(transport.copy_calls, 0)
            result = json.loads((root / "filing-outbox" / "8" / "result.json").read_text())
            self.assertEqual(result["state"], "filed")
            self.assertEqual(result["attempts"][0]["result"], "already_filed")

    def test_recheck_does_not_copy(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            payload = b"synthetic test record recheck"
            write_job(
                root,
                9,
                payload,
                "note SIGNED.pdf",
                "Documents/Financial/RemixMix/Board Minutes/2026",
                kind="recheck",
            )
            transport = FakeTransport()
            filer.process_root(root, transport, [0, 0, 0], lambda _seconds: None, "local:")
            self.assertEqual(transport.copy_calls, 0)
            result = json.loads((root / "filing-outbox" / "9" / "result.json").read_text())
            self.assertEqual(result["state"], "failed")
            self.assertEqual(transport.files, {})


if __name__ == "__main__":
    unittest.main()
