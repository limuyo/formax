#!/usr/bin/env python3
"""FormaX Week 1-4 (v0.1.0) RFC v4.0 CI Gate Runner (Python 3 stdlib only).

Runs all 8 release gates by default:
  1. Per-Crate & Worker Production LOC Budget
  2. Zero-GPL Dependency Tree Blocker
  3. MCP Tool Token Cost (measure-tool-cost <= 650)
  4. Gemini Schema Compat & Byte-Determinism (--schema-compat gemini)
  5. Workspace Format, Unused Deps, Clippy & Tests (zero warnings)
  6. Week 2 Blender Worker Self-Check & Unit Tests
  7. Week 3 Visual Regression & Perf Profile (formax-bench --all)
  8. Week 4 v0.1.0 Release Packaging & Checksums

Exits 0 ONLY if all active gates pass.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import re
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path
from typing import Dict, List, Optional, Tuple


# Gate 1 hard production LOC caps (RFC v4.0 Week 1-3)
CRATE_LOC_CAPS: Dict[str, int] = {
    "formax-ir": 850,
    "formax-prim": 350,
    "formax-jolteon": 1050,
    "formax-mcp": 850,
    "formax-ipc": 650,
    "formax-export": 550,
    "formax-bench": 600,
}
WORKER_PY_REL_PATH = Path("workers") / "blender_worker.py"
WORKER_PY_LOC_CAP = 650
WEEK13_RUST_LOC_CAP = 4900
V010_OVERALL_LOC_CAP = 8000

# Gate 3 token budget cap
MAX_TOOL_TOKENS = 650

# Gate 2 forbidden license patterns (case-insensitive)
FORBIDDEN_LICENSE_RE = re.compile(r"(?:^|[^a-z])(a?l?gpl)(?:[^a-z]|$)", re.IGNORECASE)

# Gate 2 leaf crates that must have zero workspace-internal crate dependencies
LEAF_CRATES: Tuple[str, ...] = ("formax-ir", "formax-prim", "formax-jolteon")

# Gate 2 CI workflow files that must remain byte-identical
CI_WORKFLOW_PAIR: Tuple[Path, Path] = (
    Path("scripts") / "github-ci.yml",
    Path(".github") / "workflows" / "ci.yml",
)

# Gate 3 regex tokenizer (words + punctuation)
TOKEN_RE = re.compile(r"\w+|[^\w\s]")

# Gate 1 #[cfg(test)] attribute detector
CFG_TEST_RE = re.compile(r"#\[\s*cfg\s*\(\s*(?:test|all\s*\([^)]*\btest\b[^)]*\))\s*\)\s*\]")


@dataclass
class GateResult:
    gate_id: str
    name: str
    status: str  # "PASS", "FAIL", "SKIP"
    summary: str
    details: List[str]


def strip_rust_comments_preserving_lines(source: str) -> List[str]:
    """Strip Rust // line comments and nested /* ... */ block comments.

    Preserves line count and string/char literals so brace and line counting
    remain accurate.
    """
    out: List[str] = []
    i = 0
    n = len(source)
    block_depth = 0
    in_string = False
    raw_hashes: Optional[int] = None

    while i < n:
        ch = source[i]
        nxt = source[i + 1] if i + 1 < n else ""

        if block_depth > 0:
            if ch == "/" and nxt == "*":
                block_depth += 1
                i += 2
            elif ch == "*" and nxt == "/":
                block_depth -= 1
                i += 2
            elif ch == "\n":
                out.append("\n")
                i += 1
            else:
                i += 1
            continue

        if raw_hashes is not None:
            if ch == '"':
                end_hashes = 0
                j = i + 1
                while j < n and source[j] == "#" and end_hashes < raw_hashes:
                    end_hashes += 1
                    j += 1
                if end_hashes == raw_hashes:
                    out.append(source[i:j])
                    i = j
                    raw_hashes = None
                    continue
            out.append(ch)
            i += 1
            continue

        if in_string:
            if ch == "\\" and i + 1 < n:
                out.append(ch)
                out.append(nxt)
                i += 2
                continue
            if ch == '"':
                in_string = False
            out.append(ch)
            i += 1
            continue

        # Check raw string start: r"..." or r#"..."# (or br#"..."#)
        if ch in ("r", "b"):
            k = i + 1 if ch == "r" else (i + 2 if nxt == "r" else -1)
            if k != -1 and k < n:
                h = 0
                j = k
                while j < n and source[j] == "#":
                    h += 1
                    j += 1
                if j < n and source[j] == '"':
                    out.append(source[i : j + 1])
                    i = j + 1
                    raw_hashes = h
                    continue

        # Normal string literal
        if ch == '"':
            in_string = True
            out.append(ch)
            i += 1
            continue

        # Line comment
        if ch == "/" and nxt == "/":
            i += 2
            while i < n and source[i] != "\n":
                i += 1
            continue

        # Block comment
        if ch == "/" and nxt == "*":
            block_depth = 1
            i += 2
            continue

        out.append(ch)
        i += 1

    return "".join(out).splitlines()


def count_braces_outside_literals(line: str) -> Tuple[int, int]:
    """Count { and } outside of string/char literals on a comment-stripped line."""
    opens = 0
    closes = 0
    i = 0
    n = len(line)
    in_str = False
    while i < n:
        ch = line[i]
        if in_str:
            if ch == "\\" and i + 1 < n:
                i += 2
                continue
            if ch == '"':
                in_str = False
            i += 1
            continue
        if ch == '"':
            in_str = True
            i += 1
            continue
        if ch == "'" and i + 2 < n:
            # Handle char literals like '{' or '\n' without confusing lifetimes
            if line[i + 1] == "\\" and i + 3 < n and line[i + 3] == "'":
                i += 4
                continue
            if line[i + 1] != "'" and line[i + 2] == "'":
                i += 3
                continue
        if ch == "{":
            opens += 1
        elif ch == "}":
            closes += 1
        i += 1
    return opens, closes


def count_rust_prod_loc(file_path: Path) -> int:
    """Count non-blank, non-comment, non-#[cfg(test)] production LOC in a .rs file."""
    source = file_path.read_text(encoding="utf-8")
    lines = strip_rust_comments_preserving_lines(source)

    prod_loc = 0
    pending_cfg_test = False
    in_cfg_test_block = False
    cfg_brace_depth = 0

    for line in lines:
        stripped = line.strip()
        if not stripped:
            continue

        if in_cfg_test_block:
            opens, closes = count_braces_outside_literals(stripped)
            cfg_brace_depth += opens - closes
            if cfg_brace_depth <= 0:
                in_cfg_test_block = False
                cfg_brace_depth = 0
            continue

        if pending_cfg_test:
            opens, closes = count_braces_outside_literals(stripped)
            if opens > 0:
                cfg_brace_depth = opens - closes
                if cfg_brace_depth > 0:
                    in_cfg_test_block = True
                pending_cfg_test = False
            elif ";" in stripped and not stripped.startswith("#["):
                # e.g. #[cfg(test)] mod tests;
                pending_cfg_test = False
            continue

        if CFG_TEST_RE.search(stripped):
            opens, closes = count_braces_outside_literals(stripped)
            if opens > 0:
                cfg_brace_depth = opens - closes
                if cfg_brace_depth > 0:
                    in_cfg_test_block = True
            elif ";" not in stripped:
                pending_cfg_test = True
            continue

        prod_loc += 1

    return prod_loc


def count_python_prod_loc(file_path: Path) -> int:
    """Count non-blank, non-comment (#) lines in a Python source file."""
    source = file_path.read_text(encoding="utf-8")
    loc = 0
    for line in source.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        loc += 1
    return loc


ANSI_ESCAPE_RE = re.compile(r"\x1b(?:\[[0-9;]*[A-Za-z]|\([0-9A-Za-z])")


def run_cmd(
    cmd: List[str],
    cwd: Path,
    timeout: int = 300,
    env: Optional[Dict[str, str]] = None,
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
        env=env,
    )
    return proc.returncode, proc.stdout, proc.stderr


def gate_1_loc_budget(workspace_root: Path) -> GateResult:
    """Gate 1: Per-Crate & Worker Production LOC Budget."""
    details: List[str] = []
    failed = False
    week13_rust_total = 0

    for crate_name, cap in CRATE_LOC_CAPS.items():
        src_dir = workspace_root / "crates" / crate_name / "src"
        if not src_dir.is_dir():
            failed = True
            details.append(f"{crate_name}: MISSING src directory ({src_dir})")
            continue

        rs_files = sorted(src_dir.rglob("*.rs"))
        crate_loc = sum(count_rust_prod_loc(p) for p in rs_files)
        week13_rust_total += crate_loc
        ok = crate_loc <= cap
        if not ok:
            failed = True
        mark = "OK" if ok else "EXCEEDED"
        details.append(
            f"{crate_name}: {crate_loc} / {cap} LOC ({len(rs_files)} files) [{mark}]"
        )

    worker_py = workspace_root / WORKER_PY_REL_PATH
    worker_loc = 0
    if not worker_py.is_file():
        failed = True
        details.append(f"{WORKER_PY_REL_PATH.as_posix()}: MISSING file ({worker_py})")
    else:
        worker_loc = count_python_prod_loc(worker_py)
        ok = worker_loc <= WORKER_PY_LOC_CAP
        if not ok:
            failed = True
        mark = "OK" if ok else "EXCEEDED"
        details.append(
            f"{WORKER_PY_REL_PATH.as_posix()}: {worker_loc} / {WORKER_PY_LOC_CAP} LOC [{mark}]"
        )

    # Also compute overall workspace production LOC (crates/*/src + worker) for v0.1.0 overall cap
    overall_rust_total = 0
    crates_dir = workspace_root / "crates"
    if crates_dir.is_dir():
        for rs_file in sorted(crates_dir.glob("*/src/**/*.rs")):
            overall_rust_total += count_rust_prod_loc(rs_file)
    overall_total = overall_rust_total + worker_loc

    if week13_rust_total > WEEK13_RUST_LOC_CAP:
        failed = True
    if overall_total > V010_OVERALL_LOC_CAP:
        failed = True

    details.append(
        f"Week 1-3 Rust total: {week13_rust_total} / {WEEK13_RUST_LOC_CAP} LOC "
        f"[{'OK' if week13_rust_total <= WEEK13_RUST_LOC_CAP else 'EXCEEDED'}]"
    )
    details.append(
        f"v0.1.0 overall: {overall_total} / {V010_OVERALL_LOC_CAP} LOC "
        f"[{'OK' if overall_total <= V010_OVERALL_LOC_CAP else 'EXCEEDED'}]"
    )

    status = "FAIL" if failed else "PASS"
    summary = (
        f"Rust={week13_rust_total}/{WEEK13_RUST_LOC_CAP}, "
        f"Worker={worker_loc}/{WORKER_PY_LOC_CAP}, "
        f"Overall={overall_total}/{V010_OVERALL_LOC_CAP}"
    )
    return GateResult(
        "Gate 1", "Per-Crate & Worker LOC Budget", status, summary, details
    )


def _read_workspace_version(workspace_root: Path) -> Tuple[Optional[str], Optional[str]]:
    """Read [workspace.package].version from Cargo.toml (stdlib only)."""
    cargo_toml = workspace_root / "Cargo.toml"
    if not cargo_toml.is_file():
        return None, f"Cargo.toml not found at {cargo_toml}"

    raw = cargo_toml.read_text(encoding="utf-8")
    try:
        import tomllib  # type: ignore[import-not-found]

        data = tomllib.loads(raw)
        version = data.get("workspace", {}).get("package", {}).get("version")
        if isinstance(version, str) and version.strip():
            return version.strip(), None
    except ImportError:
        pass
    except Exception as exc:
        return None, f"Failed to parse Cargo.toml: {exc}"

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
                return m.group(1).strip(), None

    return None, "Missing [workspace.package].version in Cargo.toml"


def _check_leaf_crate_isolation(
    meta: Dict[str, object],
    packages_by_id: Dict[str, Dict[str, object]],
    nodes: List[Dict[str, object]],
) -> Tuple[List[str], List[str]]:
    """Enforce zero workspace-internal dependencies for leaf crates."""
    violations: List[str] = []
    details: List[str] = []

    raw_members = meta.get("workspace_members") or []
    workspace_member_ids = {pid for pid in raw_members if isinstance(pid, str)}
    workspace_member_names = {
        str(packages_by_id[pid].get("name", ""))
        for pid in workspace_member_ids
        if pid in packages_by_id
    }
    packages_by_name = {
        str(packages_by_id[pid].get("name", "")): packages_by_id[pid]
        for pid in workspace_member_ids
        if pid in packages_by_id
    }
    nodes_by_id = {
        str(node.get("id", "")): node for node in nodes if isinstance(node, dict)
    }

    for leaf in LEAF_CRATES:
        pkg = packages_by_name.get(leaf)
        if pkg is None:
            violations.append(f"leaf isolation: missing workspace crate '{leaf}'")
            continue

        internal_deps = set()
        for dep in pkg.get("dependencies", []) or []:
            if not isinstance(dep, dict):
                continue
            dep_name = str(dep.get("name", ""))
            if dep_name in workspace_member_names or dep.get("path"):
                internal_deps.add(dep_name or str(dep.get("path")))

        pkg_id = str(pkg.get("id", ""))
        node = nodes_by_id.get(pkg_id)
        if node is not None:
            for dep_id in node.get("dependencies", []) or []:
                if dep_id in workspace_member_ids and dep_id != pkg_id:
                    dep_pkg = packages_by_id.get(dep_id)
                    internal_deps.add(
                        str(dep_pkg.get("name", dep_id)) if dep_pkg else str(dep_id)
                    )

        if internal_deps:
            violations.append(
                f"leaf isolation: '{leaf}' must have 0 workspace-internal deps, "
                f"found: {', '.join(sorted(internal_deps))}"
            )

    if not violations:
        details.append(
            f"Leaf crate isolation: PASS ({', '.join(LEAF_CRATES)} have 0 workspace-internal deps)"
        )
    return violations, details


def _check_ci_workflow_sync(workspace_root: Path) -> Tuple[List[str], List[str]]:
    """Enforce scripts/github-ci.yml and .github/workflows/ci.yml are byte-identical."""
    path_a = workspace_root / CI_WORKFLOW_PAIR[0]
    path_b = workspace_root / CI_WORKFLOW_PAIR[1]
    violations: List[str] = []
    details: List[str] = []

    if not path_a.is_file():
        violations.append(f"CI workflow sync: missing {CI_WORKFLOW_PAIR[0].as_posix()}")
    if not path_b.is_file():
        violations.append(f"CI workflow sync: missing {CI_WORKFLOW_PAIR[1].as_posix()}")
    if violations:
        return violations, details

    bytes_a = path_a.read_bytes()
    bytes_b = path_b.read_bytes()
    sha_a = hashlib.sha256(bytes_a).hexdigest()[:12]
    sha_b = hashlib.sha256(bytes_b).hexdigest()[:12]
    if bytes_a != bytes_b:
        violations.append(
            f"CI workflow sync: {CI_WORKFLOW_PAIR[0].as_posix()} ({sha_a}) != "
            f"{CI_WORKFLOW_PAIR[1].as_posix()} ({sha_b})"
        )
    else:
        details.append(
            f"CI workflow sync: PASS ({CI_WORKFLOW_PAIR[0].as_posix()} == "
            f"{CI_WORKFLOW_PAIR[1].as_posix()}, sha256={sha_a})"
        )
    return violations, details


def _check_changelog_version_sync(workspace_root: Path) -> Tuple[List[str], List[str]]:
    """Enforce Cargo.toml version matches CHANGELOG.md ## [<version>] if CHANGELOG.md exists."""
    violations: List[str] = []
    details: List[str] = []

    version, err = _read_workspace_version(workspace_root)
    if err or not version:
        violations.append(f"changelog version sync: {err or 'unknown version error'}")
        return violations, details

    changelog = workspace_root / "CHANGELOG.md"
    if not changelog.is_file():
        details.append(
            f"CHANGELOG.md version sync: SKIP (CHANGELOG.md not present; Cargo.toml={version})"
        )
        return violations, details

    text = changelog.read_text(encoding="utf-8")
    pattern = re.compile(rf"^##\s+\[{re.escape(version)}\]", re.MULTILINE)
    if not pattern.search(text):
        violations.append(
            f"changelog version sync: CHANGELOG.md missing heading '## [{version}]' "
            f"matching Cargo.toml [workspace.package].version"
        )
    else:
        details.append(
            f"CHANGELOG.md version sync: PASS (## [{version}] matches Cargo.toml)"
        )
    return violations, details


def gate_2_zero_gpl(workspace_root: Path) -> Tuple[GateResult, Optional[Path]]:
    """Gate 2: Zero-GPL Dependency Tree Blocker, Leaf Isolation & Repo Sync.

    Also returns the Cargo target_directory from metadata for downstream gates.
    """
    gate_name = "Zero-GPL, Leaf Isolation & Repo Sync"
    rc, stdout, stderr = run_cmd(
        ["cargo", "metadata", "--format-version", "1"], cwd=workspace_root
    )
    if rc != 0:
        return (
            GateResult(
                "Gate 2",
                gate_name,
                "FAIL",
                f"cargo metadata failed (exit {rc})",
                [stderr.strip() or stdout.strip()],
            ),
            None,
        )

    meta = json.loads(stdout)
    target_dir = Path(meta["target_directory"]) if meta.get("target_directory") else None

    packages_by_id = {pkg["id"]: pkg for pkg in meta.get("packages", [])}
    resolve = meta.get("resolve") or {}
    nodes = resolve.get("nodes", [])
    resolved_ids = [node["id"] for node in nodes] if nodes else list(packages_by_id.keys())

    violations: List[str] = []
    details: List[str] = []
    checked = 0

    for pkg_id in resolved_ids:
        pkg = packages_by_id.get(pkg_id)
        if pkg is None:
            continue
        checked += 1
        name = pkg.get("name", pkg_id)
        version = pkg.get("version", "?")
        lic = (pkg.get("license") or "").strip()
        lic_file = (pkg.get("license_file") or "").strip()

        if not lic and not lic_file:
            violations.append(f"{name} {version}: empty/unknown license")
            continue

        if lic and (lic.lower() == "unknown" or FORBIDDEN_LICENSE_RE.search(lic)):
            violations.append(f"{name} {version}: forbidden/unknown license '{lic}'")
            continue

        if lic_file:
            if FORBIDDEN_LICENSE_RE.search(lic_file):
                violations.append(
                    f"{name} {version}: forbidden license_file '{lic_file}'"
                )
                continue
            manifest_path = pkg.get("manifest_path")
            if manifest_path:
                full_lic_path = Path(manifest_path).parent / lic_file
                if full_lic_path.is_file():
                    try:
                        lic_text = full_lic_path.read_text(
                            encoding="utf-8", errors="replace"
                        )
                    except OSError as exc:
                        if not lic:
                            violations.append(
                                f"{name} {version}: unreadable license_file '{lic_file}' ({exc})"
                            )
                        continue
                    if not lic and not lic_text.strip():
                        violations.append(
                            f"{name} {version}: empty license_file '{lic_file}'"
                        )
                    elif FORBIDDEN_LICENSE_RE.search(lic_text):
                        violations.append(
                            f"{name} {version}: forbidden GPL/LGPL/AGPL text in '{lic_file}'"
                        )
                elif not lic:
                    violations.append(
                        f"{name} {version}: missing license_file '{lic_file}'"
                    )

    if not violations:
        details.append(
            f"Checked {checked} resolved packages: all non-GPL and explicitly licensed."
        )

    # Mechanical enforcement: leaf crate isolation, CI YAML byte-identity, CHANGELOG sync
    for check_violations, check_details in (
        _check_leaf_crate_isolation(meta, packages_by_id, nodes),
        _check_ci_workflow_sync(workspace_root),
        _check_changelog_version_sync(workspace_root),
    ):
        violations.extend(check_violations)
        details.extend(check_details)

    if violations:
        return (
            GateResult(
                "Gate 2",
                gate_name,
                "FAIL",
                f"{len(violations)} violation(s) across {checked} pkgs & repo checks",
                violations + details,
            ),
            target_dir,
        )

    return (
        GateResult(
            "Gate 2",
            gate_name,
            "PASS",
            f"0 violations ({checked} pkgs, {len(LEAF_CRATES)} leaf crates isolated, CI YAML synced)",
            details,
        ),
        target_dir,
    )

def build_workspace_binaries(
    workspace_root: Path,
    target_dir: Optional[Path],
    packages: List[str],
) -> Tuple[Dict[str, Path], str]:
    """Build one or more workspace binaries in a single cargo build invocation."""
    if not packages:
        return {}, ""

    cmd = ["cargo", "build", "--quiet"]
    for pkg in packages:
        cmd.extend(["-p", pkg])

    rc, stdout, stderr = run_cmd(cmd, cwd=workspace_root)
    if rc != 0:
        pkg_list = " ".join(f"-p {p}" for p in packages)
        return (
            {},
            f"cargo build {pkg_list} failed (exit {rc}): {(stderr or stdout).strip()}",
        )

    base_target = target_dir if target_dir is not None else (workspace_root / "target")
    bins: Dict[str, Path] = {}
    for pkg in packages:
        exe_name = f"{pkg}.exe" if os.name == "nt" else pkg
        bin_path = base_target / "debug" / exe_name
        if not bin_path.is_file():
            return {}, f"Expected binary not found at {bin_path}"
        bins[pkg] = bin_path
    return bins, ""

def gate_3_mcp_token_cost(workspace_root: Path, mcp_bin: Path) -> GateResult:
    """Gate 3: MCP Tool Token Cost (measure-tool-cost <= 650)."""
    details: List[str] = []
    rc, dump_out, dump_err = run_cmd([str(mcp_bin), "--dump-tools"], cwd=workspace_root)
    if rc != 0:
        return GateResult(
            "Gate 3",
            "MCP Tool Token Cost (<= 650)",
            "FAIL",
            f"--dump-tools failed (exit {rc})",
            [dump_err.strip() or dump_out.strip()],
        )

    try:
        json.loads(dump_out)
    except json.JSONDecodeError as exc:
        return GateResult(
            "Gate 3",
            "MCP Tool Token Cost (<= 650)",
            "FAIL",
            f"--dump-tools output is not valid JSON: {exc}",
            [dump_out[:400]],
        )

    regex_tokens = len(TOKEN_RE.findall(dump_out))
    ceil_div4 = math.ceil(len(dump_out) / 4)
    worst_case = max(regex_tokens, ceil_div4)

    details.append(f"JSON chars: {len(dump_out)}")
    details.append(f"Regex word/punct tokens: {regex_tokens}")
    details.append(f"ceil(len(json) / 4): {ceil_div4}")
    details.append(f"max(both): {worst_case} / {MAX_TOOL_TOKENS}")

    rc_m, m_out, m_err = run_cmd(
        [str(mcp_bin), "--measure-tool-cost"], cwd=workspace_root
    )
    if m_out.strip():
        details.append(f"--measure-tool-cost: {m_out.strip()}")
    if rc_m != 0:
        details.append(f"--measure-tool-cost stderr: {m_err.strip()}")

    passed = (worst_case <= MAX_TOOL_TOKENS) and (rc_m == 0)
    status = "PASS" if passed else "FAIL"
    summary = (
        f"max({regex_tokens}, {ceil_div4})={worst_case} <= {MAX_TOOL_TOKENS}, "
        f"--measure-tool-cost exit={rc_m}"
    )
    return GateResult("Gate 3", "MCP Tool Token Cost (<= 650)", status, summary, details)


def gate_4_gemini_compat_and_determinism(
    workspace_root: Path, mcp_bin: Path
) -> GateResult:
    """Gate 4: Gemini Schema Compat & Byte-Determinism."""
    details: List[str] = []

    rc_c, c_out, c_err = run_cmd(
        [str(mcp_bin), "--schema-compat", "gemini"], cwd=workspace_root
    )
    if c_out.strip():
        details.append(f"--schema-compat gemini: {c_out.strip()}")
    if rc_c != 0:
        details.append(f"--schema-compat gemini stderr: {c_err.strip()}")

    rc1, out1, err1 = run_cmd([str(mcp_bin), "--dump-tools"], cwd=workspace_root)
    rc2, out2, err2 = run_cmd([str(mcp_bin), "--dump-tools"], cwd=workspace_root)

    if rc1 != 0 or rc2 != 0:
        return GateResult(
            "Gate 4",
            "Gemini Schema Compat & Determinism",
            "FAIL",
            f"--dump-tools failed (exit1={rc1}, exit2={rc2})",
            details + [err1.strip(), err2.strip()],
        )

    sha1 = hashlib.sha256(out1.encode("utf-8")).hexdigest()
    sha2 = hashlib.sha256(out2.encode("utf-8")).hexdigest()
    deterministic = bool(out1.strip()) and (sha1 == sha2)

    details.append(f"Run 1 SHA-256: {sha1}")
    details.append(f"Run 2 SHA-256: {sha2}")
    details.append(f"Byte-identical: {deterministic}")

    passed = (rc_c == 0) and deterministic
    status = "PASS" if passed else "FAIL"
    summary = f"compat_exit={rc_c}, sha256_match={deterministic} ({sha1[:12]})"
    return GateResult(
        "Gate 4", "Gemini Schema Compat & Determinism", status, summary, details
    )


def find_cargo_warning_lines(stdout: str, stderr: str) -> List[str]:
    """Return any lines from stdout/stderr starting with 'warning:' (ANSI-stripped)."""
    warnings: List[str] = []
    for raw_line in (stdout + "\n" + stderr).splitlines():
        clean = ANSI_ESCAPE_RE.sub("", raw_line).lstrip()
        if clean.startswith("warning:"):
            warnings.append(clean)
    return warnings


def _env_with_rustflags(extra_flags: List[str]) -> Dict[str, str]:
    env = os.environ.copy()
    existing = env.get("RUSTFLAGS", "").strip()
    parts = [existing] if existing else []
    for flag in extra_flags:
        if flag not in existing:
            parts.append(flag)
    env["RUSTFLAGS"] = " ".join(parts).strip()
    return env


def gate_5_workspace_tests(workspace_root: Path) -> GateResult:
    """Gate 5: Workspace Format, Unused Deps, Clippy & Tests (zero warnings)."""
    unused_deps_env = _env_with_rustflags(["-D warnings", "-D unused-crate-dependencies"])
    test_env = _env_with_rustflags(["-D warnings"])

    checks: List[Tuple[str, List[str], Optional[Dict[str, str]]]] = [
        ("cargo fmt", ["cargo", "fmt", "--all", "--", "--check"], None),
        (
            "cargo check (unused-deps)",
            ["cargo", "check", "--workspace", "--all-targets"],
            unused_deps_env,
        ),
        (
            "cargo clippy",
            ["cargo", "clippy", "--workspace", "--all-targets", "--", "-D", "warnings"],
            None,
        ),
        ("cargo test", ["cargo", "test", "--workspace"], test_env),
    ]

    details: List[str] = []
    failures: List[str] = []

    for label, cmd, env in checks:
        rc, stdout, stderr = run_cmd(cmd, cwd=workspace_root, env=env)
        warning_lines = find_cargo_warning_lines(stdout, stderr)

        if rc == 0 and not warning_lines:
            details.append(f"{label}: PASS (0 warnings)")
            if label == "cargo test":
                result_lines = [
                    line.strip()
                    for line in (stdout + "\n" + stderr).splitlines()
                    if "test result:" in line
                ]
                details.extend(result_lines[-12:])
            continue

        if rc != 0:
            failures.append(f"{label} (exit {rc})")
            details.append(f"{label}: FAIL (exit {rc})")
        else:
            failures.append(f"{label} ({len(warning_lines)} warning(s))")
            details.append(f"{label}: FAIL ({len(warning_lines)} warning(s))")

        for w in warning_lines[:10]:
            details.append(f"  {w}")

        if rc != 0:
            tail = [
                ANSI_ESCAPE_RE.sub("", line).rstrip()
                for line in (stdout + "\n" + stderr).strip().splitlines()[-12:]
                if line.strip()
            ]
            for t in tail:
                details.append(f"  {t}")

    if not failures:
        return GateResult(
            "Gate 5",
            "Workspace Format, Unused Deps, Clippy & Tests",
            "PASS",
            "fmt, unused-deps, clippy, and cargo test passed (0 warnings)",
            details,
        )

    return GateResult(
        "Gate 5",
        "Workspace Format, Unused Deps, Clippy & Tests",
        "FAIL",
        f"Failed: {', '.join(failures)}",
        details[-30:],
    )


def gate_6_blender_worker(workspace_root: Path) -> GateResult:
    """Gate 6: Week 2 Blender Worker Self-Check & Unit Tests."""
    details: List[str] = []
    failures: List[str] = []

    worker_py = workspace_root / WORKER_PY_REL_PATH
    if not worker_py.is_file():
        return GateResult(
            "Gate 6",
            "Week 2 Blender Worker & Self-Check",
            "FAIL",
            f"Missing {WORKER_PY_REL_PATH.as_posix()}",
            [f"Expected worker script at {worker_py}"],
        )

    # 1. Worker --self-check
    rc_sc, sc_out, sc_err = run_cmd(
        [sys.executable, str(worker_py), "--self-check"], cwd=workspace_root
    )
    if rc_sc != 0:
        failures.append(f"--self-check (exit {rc_sc})")
        details.append(f"--self-check: FAIL (exit {rc_sc})")
        if sc_err.strip() or sc_out.strip():
            details.append(f"  {(sc_err or sc_out).strip()[:400]}")
    else:
        try:
            payload = json.loads(sc_out)
        except json.JSONDecodeError as exc:
            failures.append("--self-check invalid JSON")
            details.append(f"--self-check: FAIL (invalid JSON: {exc})")
        else:
            ok_val = payload.get("ok")
            proto = payload.get("protocol")
            backend = payload.get("backend")
            if ok_val is True and proto == "formax-ipc-v1":
                details.append(
                    f"--self-check: PASS (protocol={proto}, backend={backend})"
                )
            else:
                failures.append("--self-check contract mismatch")
                details.append(
                    f"--self-check: FAIL (ok={ok_val!r}, protocol={proto!r})"
                )

    # 2. Python unittest suite in workers/
    rc_ut, ut_out, ut_err = run_cmd(
        [sys.executable, "-m", "unittest", "discover", "-s", "workers", "-p", "test_*.py", "-v"],
        cwd=workspace_root,
    )
    combined = (ut_out + "\n" + ut_err).strip()
    summary_line = ""
    for line in combined.splitlines():
        if line.startswith("Ran "):
            summary_line = line.strip()
    if rc_ut == 0:
        details.append(f"unittest workers: PASS ({summary_line or 'OK'})")
    else:
        failures.append(f"unittest workers (exit {rc_ut})")
        details.append(f"unittest workers: FAIL (exit {rc_ut})")
        for line in combined.splitlines()[-12:]:
            if line.strip():
                details.append(f"  {line.rstrip()}")

    if not failures:
        return GateResult(
            "Gate 6",
            "Week 2 Blender Worker & Self-Check",
            "PASS",
            f"self-check ok (formax-ipc-v1), {summary_line or 'unittest OK'}",
            details,
        )

    return GateResult(
        "Gate 6",
        "Week 2 Blender Worker & Self-Check",
        "FAIL",
        f"Failed: {', '.join(failures)}",
        details[-25:],
    )


def gate_7_visual_regression_and_perf(
    workspace_root: Path, bench_bin: Path
) -> GateResult:
    """Gate 7: Week 3 Visual Regression & Perf Profile (formax-bench --all)."""
    worker_py = workspace_root / WORKER_PY_REL_PATH
    cmd = [
        str(bench_bin),
        "--all",
        "--iters",
        "15",
        "--worker-script",
        str(worker_py),
    ]
    rc, stdout, stderr = run_cmd(cmd, cwd=workspace_root)

    details: List[str] = []
    if not stdout.strip():
        return GateResult(
            "Gate 7",
            "Week 3 Visual Regression & Perf Profile",
            "FAIL",
            f"formax-bench produced no JSON stdout (exit {rc})",
            [stderr.strip() or "Empty stdout"],
        )

    try:
        payload = json.loads(stdout)
    except json.JSONDecodeError as exc:
        return GateResult(
            "Gate 7",
            "Week 3 Visual Regression & Perf Profile",
            "FAIL",
            f"formax-bench output is not valid JSON (exit {rc}): {exc}",
            [stdout[:400], stderr.strip()[:400]],
        )

    overall_pass = payload.get("pass") is True
    profile = payload.get("profile") if isinstance(payload.get("profile"), dict) else {}
    regression = (
        payload.get("regression") if isinstance(payload.get("regression"), dict) else {}
    )

    profile_pass = profile.get("pass") is True
    passed_profiles = profile.get("passed_profiles")
    total_profiles = profile.get("total_profiles")
    profiles_list = (
        profile.get("profiles") if isinstance(profile.get("profiles"), list) else []
    )

    regression_pass = regression.get("pass") is True
    passed_scenes = regression.get("passed_scenes")
    total_scenes = regression.get("total_scenes")
    scenes_list = (
        regression.get("scenes") if isinstance(regression.get("scenes"), list) else []
    )

    scenes_count_ok = (
        isinstance(passed_scenes, int)
        and isinstance(total_scenes, int)
        and passed_scenes == total_scenes
        and total_scenes >= 5
    )

    details.append(
        f"Regression: {passed_scenes}/{total_scenes} scenes "
        f"[{'PASS' if (regression_pass and scenes_count_ok) else 'FAIL'}]"
    )
    for scene in scenes_list:
        if not isinstance(scene, dict):
            continue
        s_name = scene.get("name", "?")
        s_status = scene.get("oracle_status", "?")
        s_hash = scene.get("fnv1a_64", "?")
        s_mark = "PASS" if scene.get("pass") is True else "FAIL"
        details.append(
            f"  scene {s_name}: oracle={s_status}, fnv1a={s_hash} [{s_mark}]"
        )

    details.append(
        f"Profile: {passed_profiles}/{total_profiles} benchmarks "
        f"(iters={profile.get('iters', '?')}) "
        f"[{'PASS' if profile_pass else 'FAIL'}]"
    )
    for item in profiles_list:
        if not isinstance(item, dict):
            continue
        p_name = item.get("name", "?")
        p50 = item.get("p50_us", "?")
        p95 = item.get("p95_us", "?")
        budget = item.get("budget_p95_us", "?")
        p_mark = "PASS" if item.get("pass") is True else "FAIL"
        details.append(
            f"  bench {p_name}: p50={p50}us, p95={p95}us / budget={budget}us [{p_mark}]"
        )

    if rc != 0 and stderr.strip():
        details.append(f"stderr: {stderr.strip()[:400]}")

    passed = (
        (rc == 0)
        and overall_pass
        and regression_pass
        and scenes_count_ok
        and profile_pass
    )
    status = "PASS" if passed else "FAIL"
    summary = (
        f"exit={rc}, regression={passed_scenes}/{total_scenes}, "
        f"profile={passed_profiles}/{total_profiles}"
    )
    return GateResult(
        "Gate 7",
        "Week 3 Visual Regression & Perf Profile",
        status,
        summary,
        details,
    )



def gate_8_release_packaging(
    workspace_root: Path, skip_build: bool = True
) -> GateResult:
    """Gate 8: Week 4 v0.1.0 Release Packaging & Checksums."""
    gate_name = "Week 4 v0.1.0 Release Packaging & Checksums"
    release_script = workspace_root / "scripts" / "release_package.py"
    if not release_script.is_file():
        return GateResult(
            "Gate 8",
            gate_name,
            "FAIL",
            "Missing scripts/release_package.py",
            [f"Expected release packaging script at {release_script}"],
        )

    def _run_scripts_unittest() -> Tuple[List[str], List[str], str]:
        ut_details: List[str] = []
        ut_failures: List[str] = []
        rc_ut, ut_out, ut_err = run_cmd(
            [
                sys.executable,
                "-m",
                "unittest",
                "discover",
                "-s",
                "scripts",
                "-p",
                "test_*.py",
                "-v",
            ],
            cwd=workspace_root,
        )
        combined = (ut_out + "\n" + ut_err).strip()
        ut_summary = ""
        for line in combined.splitlines():
            if line.startswith("Ran "):
                ut_summary = line.strip()
        if rc_ut == 0:
            ut_details.append(f"unittest scripts: PASS ({ut_summary or 'OK'})")
        else:
            ut_failures.append(f"unittest scripts (exit {rc_ut})")
            ut_details.append(f"unittest scripts: FAIL (exit {rc_ut})")
            for line in combined.splitlines()[-12:]:
                if line.strip():
                    ut_details.append(f"  {line.rstrip()}")
        return ut_details, ut_failures, ut_summary

    def _run_package_and_verify() -> Tuple[List[str], List[str], str, str, Optional[int]]:
        pkg_details: List[str] = []
        pkg_failures: List[str] = []
        pkg_version = "?"
        archive_sha_short = "?"
        file_count: Optional[int] = None

        with tempfile.TemporaryDirectory(prefix="formax-ci-gate8-") as tmpdir:
            pkg_cmd = [
                sys.executable,
                str(release_script),
                "--profile",
                "debug",
                "--out-dir",
                tmpdir,
                "--workspace-root",
                str(workspace_root),
            ]
            if skip_build:
                pkg_cmd.append("--skip-build")

            rc_pkg, pkg_out, pkg_err = run_cmd(pkg_cmd, cwd=workspace_root)
            payload: Optional[Dict[str, object]] = None
            if pkg_out.strip():
                try:
                    parsed = json.loads(pkg_out)
                    if isinstance(parsed, dict):
                        payload = parsed
                except json.JSONDecodeError as exc:
                    pkg_failures.append("release_package invalid JSON")
                    pkg_details.append(f"release_package.py: FAIL (invalid JSON: {exc})")

            if rc_pkg != 0 or payload is None:
                pkg_failures.append(f"release_package.py (exit {rc_pkg})")
                pkg_details.append(f"release_package.py: FAIL (exit {rc_pkg})")
                if pkg_err.strip() or pkg_out.strip():
                    pkg_details.append(f"  {(pkg_err or pkg_out).strip()[:400]}")
            else:
                pkg_pass = payload.get("pass") is True
                smoke_ok = payload.get("smoke_ok") is True
                pkg_version = str(payload.get("version", "?"))
                archive_sha = str(payload.get("archive_sha256", ""))
                archive_sha_short = archive_sha[:12] if archive_sha else "?"
                fc = payload.get("file_count")
                file_count = fc if isinstance(fc, int) else None
                bundle_dir_raw = payload.get("bundle_dir")
                archive_path_raw = payload.get("archive_path")

                if pkg_pass and smoke_ok:
                    pkg_details.append(
                        f"release_package.py: PASS (v{pkg_version}, files={file_count}, "
                        f"smoke_ok={smoke_ok}, sha256={archive_sha_short})"
                    )
                else:
                    pkg_failures.append("release_package contract mismatch")
                    pkg_details.append(
                        f"release_package.py: FAIL (pass={pkg_pass!r}, smoke_ok={smoke_ok!r})"
                    )

                staged_dir: Optional[Path] = None
                if isinstance(bundle_dir_raw, str) and Path(bundle_dir_raw).is_dir():
                    staged_dir = Path(bundle_dir_raw)
                elif isinstance(archive_path_raw, str):
                    candidate = Path(archive_path_raw).with_name(
                        Path(archive_path_raw).name.removesuffix(".tar.gz")
                    )
                    if candidate.is_dir():
                        staged_dir = candidate

                if staged_dir is None:
                    pkg_failures.append("missing staged bundle dir")
                    pkg_details.append(
                        "--verify-bundle: FAIL (could not locate staged bundle directory)"
                    )
                else:
                    rc_v, v_out, v_err = run_cmd(
                        [
                            sys.executable,
                            str(release_script),
                            "--verify-bundle",
                            str(staged_dir),
                        ],
                        cwd=workspace_root,
                    )
                    v_ok = False
                    verified_files = 0
                    if v_out.strip():
                        try:
                            v_payload = json.loads(v_out)
                            if isinstance(v_payload, dict):
                                v_ok = v_payload.get("pass") is True
                                vf = v_payload.get("verified_files")
                                verified_files = vf if isinstance(vf, int) else 0
                        except json.JSONDecodeError:
                            v_ok = False
                    if rc_v == 0 and v_ok:
                        pkg_details.append(
                            f"--verify-bundle: PASS ({verified_files} files verified)"
                        )
                    else:
                        pkg_failures.append(f"--verify-bundle (exit {rc_v})")
                        pkg_details.append(f"--verify-bundle: FAIL (exit {rc_v})")
                        if v_err.strip() or v_out.strip():
                            pkg_details.append(f"  {(v_err or v_out).strip()[:400]}")

        return pkg_details, pkg_failures, pkg_version, archive_sha_short, file_count

    with ThreadPoolExecutor(max_workers=2) as pool:
        fut_ut = pool.submit(_run_scripts_unittest)
        fut_pkg = pool.submit(_run_package_and_verify)
        ut_details, ut_failures, ut_summary = fut_ut.result()
        pkg_details, pkg_failures, pkg_version, archive_sha_short, file_count = (
            fut_pkg.result()
        )

    details = ut_details + pkg_details
    failures = ut_failures + pkg_failures

    if not failures:
        return GateResult(
            "Gate 8",
            gate_name,
            "PASS",
            f"v{pkg_version} bundle+tar.gz verified ({file_count} files, sha256={archive_sha_short}), {ut_summary or 'unittest OK'}",
            details,
        )

    return GateResult(
        "Gate 8",
        gate_name,
        "FAIL",
        f"Failed: {', '.join(failures)}",
        details[-25:],
    )

def print_report(results: List[GateResult]) -> None:
    """Print a clean ASCII pass/fail summary table and per-gate details."""
    col_id = max(len(r.gate_id) for r in results)
    col_name = max(len(r.name) for r in results)
    col_status = 6
    col_summary = max(len(r.summary) for r in results)

    header = (
        f"{'GATE'.ljust(col_id)} | {'CHECK'.ljust(col_name)} | "
        f"{'STATUS'.ljust(col_status)} | {'SUMMARY'.ljust(col_summary)}"
    )
    sep = "-" * len(header)

    print("\nFormaX Week 1-4 (v0.1.0) RFC v4.0 CI Gate Report")
    print(sep)
    print(header)
    print(sep)
    for r in results:
        print(
            f"{r.gate_id.ljust(col_id)} | {r.name.ljust(col_name)} | "
            f"{r.status.ljust(col_status)} | {r.summary}"
        )
    print(sep)

    for r in results:
        print(f"\n[{r.status}] {r.gate_id}: {r.name}")
        for line in r.details:
            if line:
                print(f"  - {line}")
    print()


def parse_args(argv: List[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Run FormaX Week 1-4 (v0.1.0) RFC v4.0 CI gates (Gates 1-8)."
    )
    parser.add_argument(
        "--skip-mcp-bin",
        action="store_true",
        help="Skip Gates 3 and 4 that build/run the formax-mcp binary.",
    )
    parser.add_argument(
        "--skip-bench-bin",
        action="store_true",
        help="Skip Gate 7 that builds/runs the formax-bench binary.",
    )
    parser.add_argument(
        "--skip-release-pkg",
        action="store_true",
        help="Skip Gate 8 that runs release packaging tests and checksum verification.",
    )
    parser.add_argument(
        "--workspace-root",
        type=Path,
        default=Path(__file__).resolve().parent.parent,
        help="Path to the FormaX workspace root (default: parent of scripts/).",
    )
    return parser.parse_args(argv)


def main(argv: List[str]) -> int:
    args = parse_args(argv)
    workspace_root = args.workspace_root.resolve()

    gate_results: Dict[int, GateResult] = {}

    # Phase 1 (Parallel): Gate 1 (LOC), Gate 2 (Zero-GPL + mechanical checks), Gate 6 (Worker)
    with ThreadPoolExecutor(max_workers=3) as pool:
        fut_g1 = pool.submit(gate_1_loc_budget, workspace_root)
        fut_g2 = pool.submit(gate_2_zero_gpl, workspace_root)
        fut_g6 = pool.submit(gate_6_blender_worker, workspace_root)

        gate_results[1] = fut_g1.result()
        g2_result, target_dir = fut_g2.result()
        gate_results[2] = g2_result
        gate_results[6] = fut_g6.result()

    # Phase 2 (Sequential Cargo lock-safe): Gate 5 (fmt/check/clippy/test), then merged cargo build
    gate_results[5] = gate_5_workspace_tests(workspace_root)

    packages_to_build: List[str] = []
    if not args.skip_mcp_bin:
        packages_to_build.append("formax-mcp")
    if not args.skip_bench_bin:
        packages_to_build.append("formax-bench")

    built_bins: Dict[str, Path] = {}
    build_err = ""
    if packages_to_build:
        built_bins, build_err = build_workspace_binaries(
            workspace_root, target_dir, packages_to_build
        )

    # Phase 3 (Parallel): Independent post-build gates (Gates 3, 4, 7, 8)
    with ThreadPoolExecutor(max_workers=4) as pool:
        futures: Dict[int, object] = {}

        # Gates 3 & 4: MCP Binary Gates
        if args.skip_mcp_bin:
            gate_results[3] = GateResult(
                "Gate 3",
                "MCP Tool Token Cost (<= 650)",
                "SKIP",
                "Skipped via --skip-mcp-bin",
                ["Skipped by CLI flag."],
            )
            gate_results[4] = GateResult(
                "Gate 4",
                "Gemini Schema Compat & Determinism",
                "SKIP",
                "Skipped via --skip-mcp-bin",
                ["Skipped by CLI flag."],
            )
        elif "formax-mcp" not in built_bins:
            gate_results[3] = GateResult(
                "Gate 3",
                "MCP Tool Token Cost (<= 650)",
                "FAIL",
                "Failed to build formax-mcp",
                [build_err],
            )
            gate_results[4] = GateResult(
                "Gate 4",
                "Gemini Schema Compat & Determinism",
                "FAIL",
                "Failed to build formax-mcp",
                [build_err],
            )
        else:
            mcp_bin = built_bins["formax-mcp"]
            futures[3] = pool.submit(gate_3_mcp_token_cost, workspace_root, mcp_bin)
            futures[4] = pool.submit(
                gate_4_gemini_compat_and_determinism, workspace_root, mcp_bin
            )

        # Gate 7: Visual Regression & Perf Profile
        if args.skip_bench_bin:
            gate_results[7] = GateResult(
                "Gate 7",
                "Week 3 Visual Regression & Perf Profile",
                "SKIP",
                "Skipped via --skip-bench-bin",
                ["Skipped by CLI flag."],
            )
        elif "formax-bench" not in built_bins:
            gate_results[7] = GateResult(
                "Gate 7",
                "Week 3 Visual Regression & Perf Profile",
                "FAIL",
                "Failed to build formax-bench",
                [build_err],
            )
        else:
            bench_bin = built_bins["formax-bench"]
            futures[7] = pool.submit(
                gate_7_visual_regression_and_perf, workspace_root, bench_bin
            )

        # Gate 8: Release Packaging & Checksums
        if args.skip_release_pkg:
            gate_results[8] = GateResult(
                "Gate 8",
                "Week 4 v0.1.0 Release Packaging & Checksums",
                "SKIP",
                "Skipped via --skip-release-pkg",
                ["Skipped by CLI flag."],
            )
        else:
            reuse_debug_bins = (
                ("formax-mcp" in built_bins) and ("formax-bench" in built_bins)
            )
            futures[8] = pool.submit(
                gate_8_release_packaging,
                workspace_root,
                skip_build=reuse_debug_bins,
            )

        for gate_num, fut in futures.items():
            gate_results[gate_num] = fut.result()  # type: ignore[attr-defined]

    results = [gate_results[i] for i in range(1, 9)]
    print_report(results)

    any_failed = any(r.status == "FAIL" for r in results)
    return 1 if any_failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
