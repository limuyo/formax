#!/usr/bin/env python3
"""FormaX v0.1.0 Release Packaging & Checksum Verification Pipeline.

Pure Python 3 stdlib only. Builds (or reuses) formax-mcp and formax-bench,
stages a clean release bundle, runs smoke checks on the staged artifacts,
generates sorted SHA256SUMS.txt and manifest.json, and creates a deterministic
.tar.gz archive.
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import json
import os
import platform
import re
import shutil
import stat
import subprocess
import sys
import tarfile
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple


SHA256_LINE_RE = re.compile(r"^([0-9a-fA-F]{64})  (.+)$")
MANIFEST_FILENAME = "manifest.json"
CHECKSUMS_FILENAME = "SHA256SUMS.txt"


def read_workspace_version(workspace_root: Path) -> str:
    """Read version from [workspace.package] in Cargo.toml."""
    cargo_toml = workspace_root / "Cargo.toml"
    if not cargo_toml.is_file():
        raise FileNotFoundError(f"Cargo.toml not found at {cargo_toml}")

    raw = cargo_toml.read_text(encoding="utf-8")

    # Prefer stdlib tomllib on Python 3.11+
    try:
        import tomllib  # type: ignore[import-not-found]

        data = tomllib.loads(raw)
        version = data.get("workspace", {}).get("package", {}).get("version")
        if isinstance(version, str) and version.strip():
            return version.strip()
    except ImportError:
        pass

    # Regex fallback for Python < 3.11
    in_ws_pkg = False
    for line in raw.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        if stripped.startswith("["):
            in_ws_pkg = stripped == "[workspace.package]"
            continue
        if in_ws_pkg:
            m = re.match(r'^version\s*=\s*"([^"]+)"', stripped)
            if m:
                return m.group(1).strip()

    raise ValueError(f"Could not find [workspace.package].version in {cargo_toml}")


def detect_platform() -> Tuple[str, str]:
    """Return normalized (os_name, arch_name) for bundle naming."""
    sys_plat = sys.platform.lower()
    if sys_plat.startswith("linux"):
        os_name = "linux"
    elif sys_plat == "darwin":
        os_name = "macos"
    elif sys_plat in ("win32", "cygwin", "msys"):
        os_name = "windows"
    else:
        os_name = re.sub(r"[^a-z0-9]+", "-", sys_plat).strip("-") or "unknown"

    raw_arch = (platform.machine() or "unknown").lower()
    arch_map = {
        "amd64": "x86_64",
        "x86_64": "x86_64",
        "x64": "x86_64",
        "arm64": "aarch64",
        "aarch64": "aarch64",
        "i386": "x86",
        "i686": "x86",
    }
    arch_name = arch_map.get(raw_arch, re.sub(r"[^a-z0-9_]+", "-", raw_arch) or "unknown")
    return os_name, arch_name


def exe_filename(base: str) -> str:
    """Append .exe on Windows."""
    return f"{base}.exe" if os.name == "nt" else base


def sha256_file(path: Path) -> str:
    """Compute lowercase SHA-256 hex digest of a file."""
    h = hashlib.sha256()
    with path.open("rb") as fp:
        for chunk in iter(lambda: fp.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def run_cmd(
    cmd: List[str],
    cwd: Path,
    timeout: int = 600,
) -> Tuple[int, str, str]:
    """Run a subprocess command and return (returncode, stdout, stderr)."""
    proc = subprocess.run(
        cmd,
        cwd=str(cwd),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
    )
    return proc.returncode, proc.stdout, proc.stderr


def resolve_cargo_target_dir(workspace_root: Path) -> Path:
    """Resolve Cargo target directory via env or cargo metadata."""
    env_target = os.environ.get("CARGO_TARGET_DIR", "").strip()
    if env_target:
        p = Path(env_target)
        return p if p.is_absolute() else (workspace_root / p)

    rc, stdout, _ = run_cmd(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        cwd=workspace_root,
        timeout=60,
    )
    if rc == 0 and stdout.strip():
        try:
            meta = json.loads(stdout)
            td = meta.get("target_directory")
            if isinstance(td, str) and td:
                return Path(td)
        except json.JSONDecodeError:
            pass

    return workspace_root / "target"


def build_binaries(workspace_root: Path, profile: str) -> None:
    """Build formax-mcp and formax-bench via cargo build."""
    cmd = ["cargo", "build", "-p", "formax-mcp", "-p", "formax-bench"]
    if profile == "release":
        cmd.append("--release")

    rc, stdout, stderr = run_cmd(cmd, cwd=workspace_root)
    if rc != 0:
        detail = (stderr or stdout).strip()
        raise RuntimeError(f"cargo build ({profile}) failed with exit {rc}: {detail}")


def stage_bundle(
    workspace_root: Path,
    staged_dir: Path,
    profile: str,
    skip_build: bool,
) -> List[Path]:
    """Build (if needed) and stage all release bundle files into staged_dir."""
    if not skip_build:
        build_binaries(workspace_root, profile)

    target_dir = resolve_cargo_target_dir(workspace_root)
    profile_dir = target_dir / ("release" if profile == "release" else "debug")

    mcp_name = exe_filename("formax-mcp")
    bench_name = exe_filename("formax-bench")
    mcp_src = profile_dir / mcp_name
    bench_src = profile_dir / bench_name

    missing_bins = [str(p) for p in (mcp_src, bench_src) if not p.is_file()]
    if missing_bins:
        hint = " (run without --skip-build to compile them)" if skip_build else ""
        raise FileNotFoundError(
            f"Missing built binary/binaries for profile '{profile}': "
            f"{', '.join(missing_bins)}{hint}"
        )

    worker_src = workspace_root / "workers" / "blender_worker.py"
    if not worker_src.is_file():
        raise FileNotFoundError(f"Missing worker script: {worker_src}")

    required_docs = ["README.md", "LICENSE-MIT", "LICENSE-APACHE"]
    optional_docs = ["CHANGELOG.md"]

    for doc in required_docs:
        doc_path = workspace_root / doc
        if not doc_path.is_file():
            raise FileNotFoundError(f"Missing required release file: {doc_path}")

    if staged_dir.exists():
        shutil.rmtree(staged_dir)

    bin_dir = staged_dir / "bin"
    workers_dir = staged_dir / "workers"
    bin_dir.mkdir(parents=True, exist_ok=True)
    workers_dir.mkdir(parents=True, exist_ok=True)

    staged_files: List[Path] = []

    for src, dst in [
        (mcp_src, bin_dir / mcp_name),
        (bench_src, bin_dir / bench_name),
    ]:
        shutil.copy2(src, dst)
        if os.name != "nt":
            dst.chmod(0o755)
        staged_files.append(dst)

    worker_dst = workers_dir / "blender_worker.py"
    shutil.copy2(worker_src, worker_dst)
    staged_files.append(worker_dst)

    for doc in required_docs:
        dst = staged_dir / doc
        shutil.copy2(workspace_root / doc, dst)
        staged_files.append(dst)

    for doc in optional_docs:
        src = workspace_root / doc
        if src.is_file():
            dst = staged_dir / doc
            shutil.copy2(src, dst)
            staged_files.append(dst)

    staged_files.sort(key=lambda p: p.relative_to(staged_dir).as_posix())
    return staged_files


def run_smoke_checks(staged_dir: Path) -> Dict[str, Any]:
    """Run smoke checks directly against the staged bundle."""
    mcp_bin = staged_dir / "bin" / exe_filename("formax-mcp")
    worker_py = staged_dir / "workers" / "blender_worker.py"

    checks: Dict[str, Any] = {}

    # 1. formax-mcp --dump-tools
    rc1, out1, err1 = run_cmd([str(mcp_bin), "--dump-tools"], cwd=staged_dir, timeout=60)
    dump_valid_json = False
    if rc1 == 0 and out1.strip():
        try:
            json.loads(out1)
            dump_valid_json = True
        except json.JSONDecodeError:
            dump_valid_json = False
    c1_ok = (rc1 == 0) and dump_valid_json
    checks["mcp_dump_tools"] = {
        "ok": c1_ok,
        "exit_code": rc1,
        "valid_json": dump_valid_json,
    }
    if not c1_ok and (err1.strip() or out1.strip()):
        checks["mcp_dump_tools"]["error"] = (err1 or out1).strip()[:300]

    # 2. formax-mcp --schema-compat gemini
    rc2, out2, err2 = run_cmd(
        [str(mcp_bin), "--schema-compat", "gemini"], cwd=staged_dir, timeout=60
    )
    c2_ok = rc2 == 0
    checks["mcp_schema_compat_gemini"] = {
        "ok": c2_ok,
        "exit_code": rc2,
    }
    if not c2_ok and (err2.strip() or out2.strip()):
        checks["mcp_schema_compat_gemini"]["error"] = (err2 or out2).strip()[:300]

    # 3. python3 workers/blender_worker.py --self-check
    rc3, out3, err3 = run_cmd(
        [sys.executable, str(worker_py), "--self-check"], cwd=staged_dir, timeout=60
    )
    worker_ok = False
    worker_proto: Optional[str] = None
    if rc3 == 0 and out3.strip():
        try:
            payload = json.loads(out3)
            worker_proto = payload.get("protocol")
            worker_ok = (payload.get("ok") is True) and (worker_proto == "formax-ipc-v1")
        except json.JSONDecodeError:
            worker_ok = False
    checks["blender_worker_self_check"] = {
        "ok": worker_ok,
        "exit_code": rc3,
        "protocol": worker_proto,
    }
    if not worker_ok and (err3.strip() or out3.strip()):
        checks["blender_worker_self_check"]["error"] = (err3 or out3).strip()[:300]

    all_ok = all(item["ok"] for item in checks.values())
    return {"ok": all_ok, "checks": checks}


def write_manifest_and_checksums(
    staged_dir: Path,
    version: str,
    profile: str,
    os_name: str,
    arch_name: str,
    smoke_check: Dict[str, Any],
) -> Tuple[Path, Path, List[Dict[str, Any]]]:
    """Generate manifest.json and sorted SHA256SUMS.txt inside staged_dir."""
    payload_files: List[Dict[str, Any]] = []
    for path in sorted(staged_dir.rglob("*"), key=lambda p: p.relative_to(staged_dir).as_posix()):
        if not path.is_file():
            continue
        rel = path.relative_to(staged_dir).as_posix()
        if rel in (MANIFEST_FILENAME, CHECKSUMS_FILENAME):
            continue
        payload_files.append(
            {
                "path": rel,
                "size": path.stat().st_size,
                "sha256": sha256_file(path),
            }
        )

    manifest = {
        "bundle_name": staged_dir.name,
        "files": payload_files,
        "platform": {
            "arch": arch_name,
            "os": os_name,
        },
        "profile": profile,
        "smoke_check": smoke_check,
        "version": version,
    }

    manifest_path = staged_dir / MANIFEST_FILENAME
    manifest_text = json.dumps(manifest, indent=2, sort_keys=True) + "\n"
    manifest_path.write_bytes(manifest_text.encode("utf-8"))

    # Include all payload files + manifest.json in SHA256SUMS.txt (sorted by POSIX relpath)
    checksum_entries: List[Tuple[str, str]] = [
        (entry["path"], entry["sha256"]) for entry in payload_files
    ]
    checksum_entries.append((MANIFEST_FILENAME, sha256_file(manifest_path)))
    checksum_entries.sort(key=lambda item: item[0])

    checksums_path = staged_dir / CHECKSUMS_FILENAME
    checksums_text = "".join(f"{digest}  {rel}\n" for rel, digest in checksum_entries)
    checksums_path.write_bytes(checksums_text.encode("utf-8"))

    return manifest_path, checksums_path, payload_files


def create_deterministic_tar_gz(
    staged_dir: Path, archive_path: Path, compresslevel: int = 6
) -> str:
    """Create a deterministic .tar.gz archive from staged_dir and return its SHA-256."""
    staged_dir = staged_dir.resolve()
    root_name = staged_dir.name
    archive_path.parent.mkdir(parents=True, exist_ok=True)

    # Collect all directories and files in deterministic sorted POSIX order
    entries: List[Tuple[str, Path, bool]] = [(root_name, staged_dir, True)]
    for path in sorted(
        staged_dir.rglob("*"),
        key=lambda p: p.relative_to(staged_dir).as_posix(),
    ):
        rel = path.relative_to(staged_dir).as_posix()
        arcname = f"{root_name}/{rel}"
        entries.append((arcname, path, path.is_dir()))

    with archive_path.open("wb") as raw_fp:
        with gzip.GzipFile(
            filename="", mode="wb", fileobj=raw_fp, compresslevel=compresslevel, mtime=0
        ) as gz_fp:
            with tarfile.open(
                fileobj=gz_fp, mode="w", format=tarfile.GNU_FORMAT
            ) as tar:
                for arcname, path, is_dir in entries:
                    info = tarfile.TarInfo(name=arcname)
                    info.mtime = 0
                    info.uid = 0
                    info.gid = 0
                    info.uname = ""
                    info.gname = ""
                    if is_dir:
                        info.type = tarfile.DIRTYPE
                        info.mode = 0o755
                        info.size = 0
                        tar.addfile(info)
                    else:
                        info.type = tarfile.REGTYPE
                        rel = path.relative_to(staged_dir).as_posix()
                        is_exec = rel.startswith("bin/") or bool(
                            path.stat().st_mode & stat.S_IXUSR
                        )
                        info.mode = 0o755 if is_exec else 0o644
                        info.size = path.stat().st_size
                        with path.open("rb") as src_fp:
                            tar.addfile(info, src_fp)

    return sha256_file(archive_path)


def _is_safe_rel_posix(rel: str) -> bool:
    """Return True if rel is a clean, relative POSIX path inside the bundle."""
    if not rel or rel.startswith("/") or "\\" in rel:
        return False
    parts = rel.split("/")
    return all(part not in ("", ".", "..") for part in parts)


def verify_bundle(bundle_dir: Path) -> Tuple[bool, Dict[str, Any]]:
    """Verify an existing staged bundle's manifest.json and SHA256SUMS.txt."""
    bundle_dir = bundle_dir.resolve()
    errors: List[str] = []

    if not bundle_dir.is_dir():
        return False, {
            "bundle_dir": str(bundle_dir),
            "errors": [f"Bundle directory does not exist: {bundle_dir}"],
            "pass": False,
            "verified_files": 0,
        }

    manifest_path = bundle_dir / MANIFEST_FILENAME
    checksums_path = bundle_dir / CHECKSUMS_FILENAME

    if not manifest_path.is_file():
        errors.append(f"Missing {MANIFEST_FILENAME}")
    if not checksums_path.is_file():
        errors.append(f"Missing {CHECKSUMS_FILENAME}")

    if errors:
        return False, {
            "bundle_dir": str(bundle_dir),
            "errors": errors,
            "pass": False,
            "verified_files": 0,
        }

    # 1. Verify manifest.json structure and listed payload files
    manifest_files: Dict[str, Tuple[int, str]] = {}
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        if not isinstance(manifest, dict) or not isinstance(manifest.get("files"), list):
            errors.append(f"Invalid {MANIFEST_FILENAME}: expected object with 'files' list")
        else:
            for entry in manifest["files"]:
                if not isinstance(entry, dict):
                    errors.append(f"Invalid file entry in {MANIFEST_FILENAME}")
                    continue
                rel = entry.get("path")
                size = entry.get("size")
                expected_sha = entry.get("sha256")
                if (
                    not isinstance(rel, str)
                    or not _is_safe_rel_posix(rel)
                    or not isinstance(size, int)
                    or not isinstance(expected_sha, str)
                ):
                    errors.append(f"Malformed manifest entry: {entry!r}")
                    continue
                manifest_files[rel] = (size, expected_sha.lower())
    except (OSError, json.JSONDecodeError) as exc:
        errors.append(f"Failed to parse {MANIFEST_FILENAME}: {exc}")

    # 2. Parse SHA256SUMS.txt
    checksum_map: Dict[str, str] = {}
    try:
        raw_lines = checksums_path.read_text(encoding="utf-8").splitlines()
        for idx, line in enumerate(raw_lines, start=1):
            if not line.strip():
                continue
            m = SHA256_LINE_RE.match(line)
            if not m:
                errors.append(f"Malformed line {idx} in {CHECKSUMS_FILENAME}: {line!r}")
                continue
            digest, rel = m.group(1).lower(), m.group(2)
            if not _is_safe_rel_posix(rel):
                errors.append(f"Unsafe path on line {idx} in {CHECKSUMS_FILENAME}: {rel!r}")
                continue
            checksum_map[rel] = digest
        if not checksum_map:
            errors.append(f"{CHECKSUMS_FILENAME} contains no checksum entries")
    except OSError as exc:
        errors.append(f"Failed to read {CHECKSUMS_FILENAME}: {exc}")

    # 3. Verify every file listed in manifest.json (caching SHA-256 per relpath)
    verified_paths = set()
    sha_cache: Dict[str, str] = {}

    def _cached_sha256(rel_key: str, file_path: Path) -> str:
        digest = sha_cache.get(rel_key)
        if digest is None:
            digest = sha256_file(file_path)
            sha_cache[rel_key] = digest
        return digest

    for rel, (expected_size, expected_sha) in sorted(manifest_files.items()):
        target = bundle_dir / Path(*rel.split("/"))
        if not target.is_file():
            errors.append(f"Missing file listed in {MANIFEST_FILENAME}: {rel}")
            continue
        actual_size = target.stat().st_size
        if actual_size != expected_size:
            errors.append(
                f"Size mismatch for {rel}: expected {expected_size}, got {actual_size}"
            )
        actual_sha = _cached_sha256(rel, target)
        if actual_sha != expected_sha:
            errors.append(
                f"Manifest SHA-256 mismatch for {rel}: expected {expected_sha}, got {actual_sha}"
            )
        else:
            verified_paths.add(rel)

        if rel not in checksum_map:
            errors.append(f"File in {MANIFEST_FILENAME} missing from {CHECKSUMS_FILENAME}: {rel}")
        elif checksum_map[rel] != expected_sha:
            errors.append(
                f"Checksum mismatch between {MANIFEST_FILENAME} and {CHECKSUMS_FILENAME} for {rel}"
            )

    # 4. Verify every file listed in SHA256SUMS.txt (reusing cached payload digests)
    for rel, expected_sha in sorted(checksum_map.items()):
        target = bundle_dir / Path(*rel.split("/"))
        if not target.is_file():
            errors.append(f"Missing file listed in {CHECKSUMS_FILENAME}: {rel}")
            continue
        actual_sha = _cached_sha256(rel, target)
        if actual_sha != expected_sha:
            errors.append(
                f"SHA256SUMS mismatch for {rel}: expected {expected_sha}, got {actual_sha}"
            )
        else:
            verified_paths.add(rel)

    ok = len(errors) == 0
    return ok, {
        "bundle_dir": str(bundle_dir),
        "errors": errors,
        "pass": ok,
        "verified_files": len(verified_paths),
    }


def parse_args(argv: List[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Package and verify a FormaX release bundle and deterministic .tar.gz archive."
    )
    parser.add_argument(
        "--version",
        default=None,
        help="Release version (default: read from [workspace.package] in Cargo.toml).",
    )
    parser.add_argument(
        "--profile",
        choices=("debug", "release"),
        default="release",
        help="Cargo build profile (default: release).",
    )
    parser.add_argument(
        "--out-dir",
        type=Path,
        default=None,
        help="Output directory for staged bundle and .tar.gz archive (required unless --self-check or --verify-bundle).",
    )
    parser.add_argument(
        "--workspace-root",
        type=Path,
        default=Path(__file__).resolve().parent.parent,
        help="Path to FormaX workspace root (default: parent of scripts/).",
    )
    parser.add_argument(
        "--verify-bundle",
        type=Path,
        default=None,
        help="Verify an existing staged bundle's manifest.json and SHA256SUMS.txt without rebuilding.",
    )
    parser.add_argument(
        "--skip-build",
        action="store_true",
        help="Reuse already-built binaries in Cargo target directory; fail if missing.",
    )
    parser.add_argument(
        "--self-check",
        action="store_true",
        help="Run a quick script self-check and print JSON status.",
    )
    return parser.parse_args(argv)


def main(argv: List[str]) -> int:
    args = parse_args(argv)
    workspace_root = args.workspace_root.resolve()

    if args.self_check:
        version = args.version or read_workspace_version(workspace_root)
        os_name, arch_name = detect_platform()
        print(
            json.dumps(
                {
                    "ok": True,
                    "platform": {"arch": arch_name, "os": os_name},
                    "script": "release_package.py",
                    "version": version,
                },
                sort_keys=True,
            )
        )
        return 0

    if args.verify_bundle is not None:
        ok, report = verify_bundle(args.verify_bundle)
        print(json.dumps(report, sort_keys=True))
        return 0 if ok else 1

    if args.out_dir is None:
        print(
            "error: --out-dir is required unless --self-check or --verify-bundle is specified",
            file=sys.stderr,
        )
        return 2

    try:
        version = args.version or read_workspace_version(workspace_root)
        os_name, arch_name = detect_platform()
        out_dir = args.out_dir.resolve()
        out_dir.mkdir(parents=True, exist_ok=True)

        bundle_name = f"formax-v{version}-{os_name}-{arch_name}"
        staged_dir = out_dir / bundle_name
        archive_path = out_dir / f"{bundle_name}.tar.gz"

        stage_bundle(
            workspace_root=workspace_root,
            staged_dir=staged_dir,
            profile=args.profile,
            skip_build=args.skip_build,
        )

        smoke_check = run_smoke_checks(staged_dir)
        smoke_ok = bool(smoke_check.get("ok") is True)

        _, _, payload_files = write_manifest_and_checksums(
            staged_dir=staged_dir,
            version=version,
            profile=args.profile,
            os_name=os_name,
            arch_name=arch_name,
            smoke_check=smoke_check,
        )

        compresslevel = 1 if args.profile == "debug" else 6
        archive_sha256 = create_deterministic_tar_gz(
            staged_dir, archive_path, compresslevel=compresslevel
        )
        passed = smoke_ok and archive_path.is_file()

        summary = {
            "archive_path": str(archive_path),
            "archive_sha256": archive_sha256,
            "bundle_dir": str(staged_dir),
            "file_count": len(payload_files),
            "pass": passed,
            "profile": args.profile,
            "smoke_ok": smoke_ok,
            "version": version,
        }
        print(json.dumps(summary, sort_keys=True))
        return 0 if passed else 1
    except Exception as exc:
        err_summary = {
            "error": str(exc),
            "pass": False,
            "profile": args.profile,
            "smoke_ok": False,
        }
        print(json.dumps(err_summary, sort_keys=True))
        print(f"error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
