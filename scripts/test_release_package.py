#!/usr/bin/env python3
"""Unit and E2E tests for scripts/release_package.py (Python 3 stdlib only)."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest import mock
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent
WORKSPACE_ROOT = SCRIPTS_DIR.parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import release_package as rp  # noqa: E402


def _make_synthetic_bundle(bundle_dir: Path) -> None:
    """Create a small synthetic staged bundle with manifest.json and SHA256SUMS.txt."""
    (bundle_dir / "bin").mkdir(parents=True, exist_ok=True)
    (bundle_dir / "workers").mkdir(parents=True, exist_ok=True)

    (bundle_dir / "bin" / "formax-mcp").write_bytes(b"#!/bin/sh\necho mcp\n")
    (bundle_dir / "bin" / "formax-bench").write_bytes(b"#!/bin/sh\necho bench\n")
    (bundle_dir / "workers" / "blender_worker.py").write_text(
        "print('ok')\n", encoding="utf-8"
    )
    (bundle_dir / "README.md").write_text("# FormaX\n", encoding="utf-8")
    (bundle_dir / "LICENSE-MIT").write_text("MIT\n", encoding="utf-8")
    (bundle_dir / "LICENSE-APACHE").write_text("Apache-2.0\n", encoding="utf-8")

    rp.write_manifest_and_checksums(
        staged_dir=bundle_dir,
        version="0.1.0",
        profile="debug",
        os_name="linux",
        arch_name="x86_64",
        smoke_check={"ok": True, "checks": {}},
    )


class TestReleasePackage(unittest.TestCase):
    def test_checksums_generation_and_verify_bundle_pass(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            bundle_dir = Path(tmp) / "formax-v0.1.0-linux-x86_64"
            _make_synthetic_bundle(bundle_dir)

            checksums_path = bundle_dir / rp.CHECKSUMS_FILENAME
            self.assertTrue(checksums_path.is_file())
            lines = checksums_path.read_text(encoding="utf-8").splitlines()
            self.assertGreaterEqual(len(lines), 7)

            # Ensure POSIX paths are strictly sorted
            relpaths = [line.split("  ", 1)[1] for line in lines]
            self.assertEqual(relpaths, sorted(relpaths))
            for rel in relpaths:
                self.assertNotIn("\\", rel)

            # Verify via CLI --verify-bundle
            proc = subprocess.run(
                [
                    sys.executable,
                    str(SCRIPTS_DIR / "release_package.py"),
                    "--verify-bundle",
                    str(bundle_dir),
                ],
                cwd=str(WORKSPACE_ROOT),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, msg=proc.stdout + proc.stderr)
            report = json.loads(proc.stdout)
            self.assertTrue(report["pass"])
            self.assertEqual(report["errors"], [])

    def test_tampered_file_detection(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            bundle_dir = Path(tmp) / "formax-v0.1.0-linux-x86_64"
            _make_synthetic_bundle(bundle_dir)

            # Tamper with README.md after checksums were written
            (bundle_dir / "README.md").write_text("# FormaX TAMPERED\n", encoding="utf-8")

            proc = subprocess.run(
                [
                    sys.executable,
                    str(SCRIPTS_DIR / "release_package.py"),
                    "--verify-bundle",
                    str(bundle_dir),
                ],
                cwd=str(WORKSPACE_ROOT),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(proc.returncode, 0)
            report = json.loads(proc.stdout)
            self.assertFalse(report["pass"])
            self.assertTrue(
                any("README.md" in err for err in report["errors"]),
                msg=f"Expected README.md error, got {report['errors']}",
            )

    def test_missing_file_detection(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            bundle_dir = Path(tmp) / "formax-v0.1.0-linux-x86_64"
            _make_synthetic_bundle(bundle_dir)

            # Remove a staged file
            (bundle_dir / "workers" / "blender_worker.py").unlink()

            proc = subprocess.run(
                [
                    sys.executable,
                    str(SCRIPTS_DIR / "release_package.py"),
                    "--verify-bundle",
                    str(bundle_dir),
                ],
                cwd=str(WORKSPACE_ROOT),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(proc.returncode, 0)
            report = json.loads(proc.stdout)
            self.assertFalse(report["pass"])
            self.assertTrue(
                any("workers/blender_worker.py" in err for err in report["errors"]),
                msg=f"Expected missing worker error, got {report['errors']}",
            )

    def test_deterministic_archive_creation(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            bundle_a = tmp_path / "run_a" / "formax-v0.1.0-linux-x86_64"
            bundle_b = tmp_path / "run_b" / "formax-v0.1.0-linux-x86_64"
            _make_synthetic_bundle(bundle_a)
            _make_synthetic_bundle(bundle_b)

            # Deliberately give bundle_b different filesystem mtimes
            for p in bundle_b.rglob("*"):
                os.utime(p, (1700000000, 1700000000))

            archive_a = tmp_path / "archive_a.tar.gz"
            archive_b = tmp_path / "archive_b.tar.gz"

            sha_a = rp.create_deterministic_tar_gz(bundle_a, archive_a)
            sha_b = rp.create_deterministic_tar_gz(bundle_b, archive_b)

            self.assertEqual(sha_a, sha_b)
            self.assertEqual(archive_a.read_bytes(), archive_b.read_bytes())

            # Inspect normalized tar headers
            with tarfile.open(archive_a, "r:gz") as tar:
                members = tar.getmembers()
                self.assertGreater(len(members), 0)
                for member in members:
                    self.assertEqual(member.mtime, 0)
                    self.assertEqual(member.uid, 0)
                    self.assertEqual(member.gid, 0)
                    self.assertEqual(member.uname, "")
                    self.assertEqual(member.gname, "")

    def test_end_to_end_debug_packaging_and_verify(self) -> None:
        target_dir = rp.resolve_cargo_target_dir(WORKSPACE_ROOT)
        debug_dir = target_dir / "debug"
        mcp_bin = debug_dir / rp.exe_filename("formax-mcp")
        bench_bin = debug_dir / rp.exe_filename("formax-bench")
        have_bins = mcp_bin.is_file() and bench_bin.is_file()

        with tempfile.TemporaryDirectory() as tmp:
            cmd = [
                sys.executable,
                str(SCRIPTS_DIR / "release_package.py"),
                "--profile",
                "debug",
                "--out-dir",
                tmp,
                "--workspace-root",
                str(WORKSPACE_ROOT),
            ]
            if have_bins:
                cmd.append("--skip-build")

            proc = subprocess.run(
                cmd,
                cwd=str(WORKSPACE_ROOT),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, msg=proc.stdout + proc.stderr)
            summary = json.loads(proc.stdout)
            self.assertTrue(summary["pass"])
            self.assertTrue(summary["smoke_ok"])
            self.assertEqual(summary["profile"], "debug")
            self.assertEqual(summary["version"], rp.read_workspace_version(WORKSPACE_ROOT))
            self.assertGreaterEqual(summary["file_count"], 6)

            archive_path = Path(summary["archive_path"])
            self.assertTrue(archive_path.is_file())
            self.assertEqual(rp.sha256_file(archive_path), summary["archive_sha256"])

            staged_dir = Path(summary["bundle_dir"])
            self.assertTrue(staged_dir.is_dir())

            # Run --verify-bundle on the staged dir
            v_proc = subprocess.run(
                [
                    sys.executable,
                    str(SCRIPTS_DIR / "release_package.py"),
                    "--verify-bundle",
                    str(staged_dir),
                ],
                cwd=str(WORKSPACE_ROOT),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(v_proc.returncode, 0, msg=v_proc.stdout + v_proc.stderr)
            v_report = json.loads(v_proc.stdout)
            self.assertTrue(v_report["pass"])


    def test_deterministic_archive_both_compress_levels(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            bundle_a = tmp_path / "run_a" / "formax-v0.1.0-linux-x86_64"
            bundle_b = tmp_path / "run_b" / "formax-v0.1.0-linux-x86_64"
            _make_synthetic_bundle(bundle_a)
            _make_synthetic_bundle(bundle_b)
            for p_item in bundle_b.rglob("*"):
                os.utime(p_item, (1700000000, 1700000000))

            for level in (1, 6):
                arch_a = tmp_path / f"a_lvl{level}.tar.gz"
                arch_b = tmp_path / f"b_lvl{level}.tar.gz"
                sha_a = rp.create_deterministic_tar_gz(bundle_a, arch_a, compresslevel=level)
                sha_b = rp.create_deterministic_tar_gz(bundle_b, arch_b, compresslevel=level)
                self.assertEqual(sha_a, sha_b)
                self.assertEqual(arch_a.read_bytes(), arch_b.read_bytes())

    def test_verify_bundle_hashes_each_file_once(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            bundle_dir = Path(tmp) / "formax-v0.1.0-linux-x86_64"
            _make_synthetic_bundle(bundle_dir)

            hashed_paths = []
            orig_sha256 = rp.sha256_file

            def _counting_sha256(path: Path) -> str:
                hashed_paths.append(path.resolve())
                return orig_sha256(path)

            with mock.patch.object(rp, "sha256_file", side_effect=_counting_sha256):
                ok, report = rp.verify_bundle(bundle_dir)

            self.assertTrue(ok, msg=report)
            # 6 payload files + manifest.json = 7 unique files, each hashed exactly once
            self.assertEqual(len(hashed_paths), len(set(hashed_paths)))
            self.assertEqual(len(hashed_paths), report["verified_files"])

if __name__ == "__main__":
    unittest.main()
