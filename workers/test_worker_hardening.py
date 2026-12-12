#!/usr/bin/env python3
"""Week 4 adversarial & boundary hardening unittest suite for workers/blender_worker.py."""

from __future__ import annotations

import ast
import base64
import importlib.util
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import ModuleType

WORKERS_DIR = Path(__file__).resolve().parent
REPO_ROOT = WORKERS_DIR.parent
WORKER_SCRIPT = WORKERS_DIR / "blender_worker.py"
RUST_IR_TYPES = REPO_ROOT / "crates" / "formax-ir" / "src" / "types.rs"
RUST_ORACLE = REPO_ROOT / "crates" / "formax-jolteon" / "src" / "oracle.rs"
VALID_GLB = b"glTF\x02\x00\x00\x00\x14\x00\x00\x00\x00\x00\x00\x00JSON"


def _load_worker_module() -> ModuleType:
    """Import workers/blender_worker.py in isolation without mutating sys.path."""
    spec = importlib.util.spec_from_file_location("_formax_blender_worker_contract", WORKER_SCRIPT)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def _extract_rust_delimited_block(source: str, anchor: str, open_ch: str = "{", close_ch: str = "}") -> str:
    """Extract the first balanced `{...}` or `[...]` block following `anchor`."""
    idx = source.find(anchor)
    if idx < 0:
        raise AssertionError(f"anchor not found in Rust source: {anchor!r}")
    start = source.find(open_ch, idx)
    if start < 0:
        raise AssertionError(f"opening {open_ch!r} not found after {anchor!r}")
    depth = 0
    for pos in range(start, len(source)):
        ch = source[pos]
        if ch == open_ch:
            depth += 1
        elif ch == close_ch:
            depth -= 1
            if depth == 0:
                return source[start : pos + 1]
    raise AssertionError(f"unterminated {open_ch}...{close_ch} block after {anchor!r}")


class HardeningWorkerClient:
    """Minimal NUL-delimited IPC test client with guaranteed subprocess cleanup."""

    def __init__(self, args: list[str]) -> None:
        self.proc = subprocess.Popen(
            [sys.executable, str(WORKER_SCRIPT), *args],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        assert self.proc.stdin is not None
        assert self.proc.stdout is not None
        self._buf = bytearray()

    def send_raw(self, payload: bytes) -> dict:
        assert self.proc.stdin is not None
        self.proc.stdin.write(payload + b"\x00")
        self.proc.stdin.flush()
        return self._read_frame()

    def call(self, req: dict) -> dict:
        wire = json.dumps(req, separators=(",", ":")).encode("utf-8")
        return self.send_raw(wire)

    def _read_frame(self) -> dict:
        assert self.proc.stdout is not None
        fd = self.proc.stdout.fileno()
        while True:
            sep = self._buf.find(b"\x00")
            if sep >= 0:
                raw = bytes(self._buf[:sep])
                del self._buf[: sep + 1]
                return json.loads(raw.decode("utf-8"))
            chunk = os.read(fd, 65536)
            if not chunk:
                raise EOFError("unexpected EOF from worker stdout")
            self._buf.extend(chunk)

    def close(self) -> tuple[int, bytes]:
        if self.proc.stdin and not self.proc.stdin.closed:
            self.proc.stdin.close()
        stderr = self.proc.stderr.read() if self.proc.stderr else b""
        rc = self.proc.wait(timeout=5)
        if self.proc.stdout and not self.proc.stdout.closed:
            self.proc.stdout.close()
        if self.proc.stderr and not self.proc.stderr.closed:
            self.proc.stderr.close()
        return rc, stderr


class TestWorkerHardening(unittest.TestCase):
    def test_malformed_json_and_bad_frames_survive_without_crashing(self) -> None:
        client = HardeningWorkerClient(["--stdio", "--mock"])
        try:
            bad_frames = [
                b"{truncated_json",
                b"\xff\xfe\xfd",
                b"[]",
                b"12345",
                b'"bare_string"',
                b"null",
                b"true",
            ]
            for frame in bad_frames:
                resp = client.send_raw(frame)
                self.assertFalse(resp["ok"], msg=f"bad frame {frame!r} must fail")
                self.assertIsNone(resp["id"])
                self.assertIsNone(resp["payload"])
                self.assertTrue(resp["error"], msg=f"bad frame {frame!r} must include error")

            # Consecutive empty NUL delimiters are ignored, followed by a valid ping.
            assert client.proc.stdin is not None
            client.proc.stdin.write(b"\x00\x00\x00")
            client.proc.stdin.flush()

            alive = client.call({"id": 99, "cmd": "ping", "nonce": 777})
            self.assertTrue(alive["ok"])
            self.assertEqual(alive["id"], 99)
            self.assertEqual(alive["payload"]["nonce"], 777)

            bye = client.call({"id": 100, "cmd": "shutdown"})
            self.assertTrue(bye["ok"])
        finally:
            rc, stderr = client.close()
        self.assertEqual(rc, 0, msg=stderr.decode("utf-8", errors="replace"))

    def test_unknown_commands_unknown_ops_and_invalid_payloads(self) -> None:
        client = HardeningWorkerClient(["--stdio", "--mock"])
        try:
            # Unknown IPC commands
            for req_id, cmd in [(1, "drop_scene"), (2, None), (3, 42), (4, "")]:
                resp = client.call({"id": req_id, "cmd": cmd})
                self.assertFalse(resp["ok"])
                self.assertEqual(resp["id"], req_id)
                self.assertIn("unknown command", resp["error"].lower())

            # Unknown / malformed Layer B ops
            bad_ops = [
                {"op": "nonexistent_op", "handle": "h1"},
                {"op": "", "handle": "h1"},
                "not_an_object",
                None,
                {"op": "transform", "handle": "h1", "params": {"scale": [1.0, 2.0]}},
                {"op": "transform", "handle": "h1", "params": {"scale": ["x", 1.0, 1.0]}},
                {"op": "transform", "handle": "h1", "params": {"scale": "bad"}},
            ]
            for idx, bad_op in enumerate(bad_ops, start=10):
                resp = client.call({
                    "id": idx,
                    "cmd": "apply_layer_b",
                    "tx_id": "tx-bad-ops",
                    "op": bad_op,
                })
                self.assertFalse(resp["ok"], msg=f"bad op {bad_op!r} must fail")
                self.assertEqual(resp["id"], idx)

            # Invalid import_frozen_glb inputs
            bad_imports = [
                {"handle": "", "glb_b64": base64.b64encode(VALID_GLB).decode("ascii")},
                {"handle": "h1"},
                {"handle": "h1", "glb_b64": "!!!not_base64!!!"},
                {"handle": "h1", "glb_path": "/nonexistent/path/missing.glb"},
                {"handle": "h1", "glb_b64": base64.b64encode(b"FAKE_MAGIC").decode("ascii")},
                {"handle": "h1", "glb_b64": base64.b64encode(b"glT").decode("ascii")},
            ]
            for idx, params in enumerate(bad_imports, start=30):
                resp = client.call({
                    "id": idx,
                    "cmd": "import_frozen_glb",
                    "tx_id": "tx-bad-imp",
                    **params,
                })
                self.assertFalse(resp["ok"], msg=f"bad import {params!r} must fail")
                self.assertEqual(resp["id"], idx)

            # export_blend with empty output_path
            resp = client.call({"id": 50, "cmd": "export_blend", "output_path": ""})
            self.assertFalse(resp["ok"])
            self.assertEqual(resp["id"], 50)

            bye = client.call({"id": 51, "cmd": "shutdown"})
            self.assertTrue(bye["ok"])
        finally:
            rc, stderr = client.close()
        self.assertEqual(rc, 0, msg=stderr.decode("utf-8", errors="replace"))

    def test_two_pc_rollback_restores_exact_state_on_mid_batch_failure(self) -> None:
        client = HardeningWorkerClient(["--stdio", "--mock"])
        try:
            with tempfile.TemporaryDirectory() as tmp:
                # 1. Commit clean baseline tx-base
                r = client.call({
                    "id": 1,
                    "cmd": "import_frozen_glb",
                    "tx_id": "tx-base",
                    "handle": "base_obj",
                    "glb_b64": base64.b64encode(VALID_GLB).decode("ascii"),
                })
                self.assertTrue(r["ok"])
                r = client.call({
                    "id": 2,
                    "cmd": "apply_layer_b",
                    "tx_id": "tx-base",
                    "op": {
                        "op": "shader_graph",
                        "handle": "base_obj",
                        "shader_graph": {
                            "output": "mix",
                            "nodes": [{"id": "mix", "type": "MixShader", "inputs": {}}],
                        },
                    },
                })
                self.assertTrue(r["ok"])
                r = client.call({"id": 3, "cmd": "commit", "tx_id": "tx-base"})
                self.assertTrue(r["ok"])

                # 2. Start tx-midfail: add new_obj, corrupt base_obj, delete base_obj, then fail mid-batch.
                r = client.call({
                    "id": 4,
                    "cmd": "import_frozen_glb",
                    "tx_id": "tx-midfail",
                    "handle": "ephemeral_obj",
                    "glb_b64": base64.b64encode(VALID_GLB).decode("ascii"),
                })
                self.assertTrue(r["ok"])

                r = client.call({
                    "id": 5,
                    "cmd": "apply_layer_b",
                    "tx_id": "tx-midfail",
                    "op": {
                        "op": "transform",
                        "handle": "base_obj",
                        "params": {
                            "scale": [3.0, 1.0, 1.0],
                            "non_manifold": True,
                            "modifier": {"type": "BEVEL", "width": 0.05},
                        },
                    },
                })
                self.assertTrue(r["ok"])

                r = client.call({
                    "id": 6,
                    "cmd": "apply_layer_b",
                    "tx_id": "tx-midfail",
                    "op": {"op": "delete", "handle": "base_obj"},
                })
                self.assertTrue(r["ok"])

                # Mid-batch failure
                r = client.call({
                    "id": 7,
                    "cmd": "apply_layer_b",
                    "tx_id": "tx-midfail",
                    "op": {
                        "op": "modifier",
                        "handle": "ephemeral_obj",
                        "params": {"fail_reason": "mid_batch_abort"},
                    },
                })
                self.assertFalse(r["ok"])
                self.assertIn("mid_batch_abort", r["error"])

                # 3. Rollback tx-midfail
                r = client.call({"id": 8, "cmd": "rollback", "tx_id": "tx-midfail"})
                self.assertTrue(r["ok"])

                # 4. Verify base_obj is clean and ephemeral_obj is gone
                g0 = client.call({
                    "id": 9,
                    "cmd": "run_g0",
                    "tx_id": "tx-check",
                    "handles": ["base_obj", "ephemeral_obj"],
                })
                self.assertTrue(g0["ok"])
                self.assertEqual(
                    [(v["code"], v["handle"]) for v in g0["payload"]["violations"]],
                    [("missing_handle", "ephemeral_obj")],
                )

                # Verify rollback of unknown tx or already-committed tx is a safe no-op
                self.assertTrue(client.call({"id": 10, "cmd": "rollback", "tx_id": "tx-unknown"})["ok"])
                self.assertTrue(client.call({"id": 11, "cmd": "rollback", "tx_id": "tx-base"})["ok"])

                # Export blend and verify manifest reflects only committed baseline
                blend_path = Path(tmp) / "post_rollback.blend"
                exp = client.call({"id": 12, "cmd": "export_blend", "output_path": str(blend_path)})
                self.assertTrue(exp["ok"])
                raw = blend_path.read_bytes()
                manifest = json.loads(raw.split(b"\n", 1)[1].decode("utf-8"))
                self.assertEqual(list(manifest["objects"].keys()), ["base_obj"])
                self.assertEqual(manifest["objects"]["base_obj"]["scale"], [1.0, 1.0, 1.0])
                self.assertEqual(manifest["objects"]["base_obj"]["modifiers"], [])
                self.assertEqual(manifest["objects"]["base_obj"]["tier2_features"], ["MixShader"])
                self.assertEqual(manifest["committed_txs"], ["tx-base"])

                self.assertTrue(client.call({"id": 13, "cmd": "shutdown"})["ok"])
        finally:
            rc, stderr = client.close()
        self.assertEqual(rc, 0, msg=stderr.decode("utf-8", errors="replace"))

    def test_g0_checks_multiple_simultaneous_defects_and_scale_epsilon(self) -> None:
        client = HardeningWorkerClient(["--stdio", "--mock"])
        try:
            # Clean object with scale within SCALE_EPS (1e-4)
            self.assertTrue(client.call({
                "id": 1,
                "cmd": "apply_layer_b",
                "tx_id": "tx-g0",
                "op": {
                    "op": "transform",
                    "handle": "clean_eps",
                    "params": {"scale": [1.00005, 0.99995, 1.0]},
                },
            })["ok"])

            # Object with scale just beyond SCALE_EPS
            self.assertTrue(client.call({
                "id": 2,
                "cmd": "apply_layer_b",
                "tx_id": "tx-g0",
                "op": {
                    "op": "transform",
                    "handle": "bad_eps",
                    "params": {"scale": [1.0002, 1.0, 1.0]},
                },
            })["ok"])

            # Object with all 4 geometric defects simultaneously
            self.assertTrue(client.call({
                "id": 3,
                "cmd": "apply_layer_b",
                "tx_id": "tx-g0",
                "op": {
                    "op": "transform",
                    "handle": "all_defects",
                    "params": {
                        "scale": [0.5, 2.0, 1.0],
                        "non_manifold": True,
                        "inverted_normals": True,
                        "zero_area_faces": True,
                    },
                },
            })["ok"])

            g0 = client.call({
                "id": 4,
                "cmd": "run_g0",
                "tx_id": "tx-g0",
                "handles": ["clean_eps", "bad_eps", "all_defects", "missing_obj"],
            })
            self.assertTrue(g0["ok"])
            pairs = {(v["handle"], v["code"]) for v in g0["payload"]["violations"]}
            self.assertEqual(
                pairs,
                {
                    ("bad_eps", "unapplied_scale"),
                    ("all_defects", "unapplied_scale"),
                    ("all_defects", "non_manifold"),
                    ("all_defects", "inverted_normals"),
                    ("all_defects", "zero_area_faces"),
                    ("missing_obj", "missing_handle"),
                },
            )
            self.assertTrue(client.call({"id": 5, "cmd": "shutdown"})["ok"])
        finally:
            rc, stderr = client.close()
        self.assertEqual(rc, 0, msg=stderr.decode("utf-8", errors="replace"))

    def test_repeated_self_check_determinism(self) -> None:
        snapshots: list[dict] = []
        for _ in range(3):
            res = subprocess.run(
                [sys.executable, str(WORKER_SCRIPT), "--self-check", "--mock"],
                capture_output=True,
                text=True,
                timeout=10,
                check=False,
            )
            self.assertEqual(res.returncode, 0, msg=res.stderr)
            data = json.loads(res.stdout)
            self.assertTrue(data["ok"])
            self.assertIsInstance(data.pop("pid"), int)
            snapshots.append(data)

        self.assertEqual(snapshots[0], snapshots[1])
        self.assertEqual(snapshots[1], snapshots[2])

    def test_clean_eof_shutdown_without_hanging(self) -> None:
        # Case 1: EOF immediately after ping (no shutdown command sent)
        client = HardeningWorkerClient(["--stdio", "--mock"])
        try:
            r = client.call({"id": 1, "cmd": "ping", "nonce": 1})
            self.assertTrue(r["ok"])
        finally:
            rc, stderr = client.close()
        self.assertEqual(rc, 0, msg=stderr.decode("utf-8", errors="replace"))

        # Case 2: Immediate EOF on empty stdin
        proc_empty = subprocess.Popen(
            [sys.executable, str(WORKER_SCRIPT), "--stdio", "--mock"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        stdout_e, stderr_e = proc_empty.communicate(b"", timeout=5)
        self.assertEqual(proc_empty.returncode, 0, msg=stderr_e.decode("utf-8", errors="replace"))
        self.assertEqual(stdout_e, b"")

        # Case 3: Trailing frame without final NUL byte followed by EOF
        proc_tail = subprocess.Popen(
            [sys.executable, str(WORKER_SCRIPT), "--stdio", "--mock"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        tail_req = json.dumps({"id": 7, "cmd": "ping", "nonce": 42}).encode("utf-8")
        stdout_t, stderr_t = proc_tail.communicate(tail_req, timeout=5)
        self.assertEqual(proc_tail.returncode, 0, msg=stderr_t.decode("utf-8", errors="replace"))
        frames = [f for f in stdout_t.split(b"\x00") if f]
        self.assertEqual(len(frames), 1)
        resp = json.loads(frames[0].decode("utf-8"))
        self.assertTrue(resp["ok"])
        self.assertEqual(resp["id"], 7)
        self.assertEqual(resp["payload"]["nonce"], 42)


    def test_non_finite_json_constants_and_scale_values_rejected(self) -> None:
        client = HardeningWorkerClient(["--stdio", "--mock"])
        try:
            with tempfile.TemporaryDirectory() as tmp:
                # Establish clean baseline object in scene
                imp = client.call({
                    "id": 1,
                    "cmd": "import_frozen_glb",
                    "tx_id": "tx-finite-base",
                    "handle": "clean_obj",
                    "glb_b64": base64.b64encode(VALID_GLB).decode("ascii"),
                })
                self.assertTrue(imp["ok"])
                self.assertTrue(client.call({"id": 2, "cmd": "commit", "tx_id": "tx-finite-base"})["ok"])

                # Raw JSON frames containing RFC-8259-invalid NaN / Infinity / -Infinity constants
                raw_non_finite_frames = [
                    b'{"id":10,"cmd":"apply_layer_b","tx_id":"tx-nan","op":{"op":"transform","handle":"clean_obj","params":{"scale":[NaN,1.0,1.0]}}}',
                    b'{"id":11,"cmd":"apply_layer_b","tx_id":"tx-nan","op":{"op":"transform","handle":"clean_obj","params":{"scale":[1.0,Infinity,1.0]}}}',
                    b'{"id":12,"cmd":"apply_layer_b","tx_id":"tx-nan","op":{"op":"transform","handle":"ghost_obj","params":{"scale":[1.0,1.0,-Infinity]}}}',
                ]
                for frame in raw_non_finite_frames:
                    resp = client.send_raw(frame)
                    self.assertFalse(resp["ok"], msg=f"non-finite frame {frame!r} must fail")
                    self.assertIsNone(resp["id"])
                    self.assertIsNone(resp["payload"])
                    self.assertIn("non-finite", resp["error"].lower())

                # String-encoded non-finite values reach _parse_scale and must also be rejected
                string_non_finite_scales = [
                    ("clean_obj", ["NaN", 1.0, 1.0]),
                    ("clean_obj", [1.0, "Infinity", 1.0]),
                    ("ghost_obj", [1.0, 1.0, "-Infinity"]),
                ]
                for idx, (handle, scale) in enumerate(string_non_finite_scales, start=20):
                    resp = client.call({
                        "id": idx,
                        "cmd": "apply_layer_b",
                        "tx_id": "tx-nan-str",
                        "op": {"op": "transform", "handle": handle, "params": {"scale": scale}},
                    })
                    self.assertFalse(resp["ok"], msg=f"non-finite scale {scale!r} must fail")
                    self.assertEqual(resp["id"], idx)
                    self.assertIn("finite", resp["error"].lower())

                # Verify scene state is completely untouched
                g0 = client.call({
                    "id": 30,
                    "cmd": "run_g0",
                    "tx_id": "tx-check",
                    "handles": ["clean_obj", "ghost_obj"],
                })
                self.assertTrue(g0["ok"])
                self.assertEqual(
                    [(v["code"], v["handle"]) for v in g0["payload"]["violations"]],
                    [("missing_handle", "ghost_obj")],
                )

                blend_path = Path(tmp) / "post_nan.blend"
                exp = client.call({"id": 31, "cmd": "export_blend", "output_path": str(blend_path)})
                self.assertTrue(exp["ok"])
                manifest = json.loads(blend_path.read_bytes().split(b"\n", 1)[1].decode("utf-8"))
                self.assertEqual(list(manifest["objects"].keys()), ["clean_obj"])
                self.assertEqual(manifest["objects"]["clean_obj"]["scale"], [1.0, 1.0, 1.0])

                self.assertTrue(client.call({"id": 32, "cmd": "shutdown"})["ok"])
        finally:
            rc, stderr = client.close()
        self.assertEqual(rc, 0, msg=stderr.decode("utf-8", errors="replace"))


class TestCrossLanguageContracts(unittest.TestCase):
    """Mechanical cross-language contract tests replacing prose rules in docs/ARCHITECTURE.md."""

    def test_stdout_isolation_precedes_bpy_import_in_main(self) -> None:
        source = WORKER_SCRIPT.read_text(encoding="utf-8")
        tree = ast.parse(source, filename=str(WORKER_SCRIPT))

        # 1. bpy and bmesh must NEVER be imported at module top level (outside defs/classes).
        forbidden = {"bpy", "bmesh"}

        def _walk_top_level(node: ast.AST) -> list[str]:
            found: list[str] = []
            for child in ast.iter_child_nodes(node):
                if isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                    continue
                if isinstance(child, ast.Import):
                    for alias in child.names:
                        root = alias.name.split(".", 1)[0]
                        if root in forbidden:
                            found.append(f"import {alias.name} (line {child.lineno})")
                elif isinstance(child, ast.ImportFrom) and child.module:
                    root = child.module.split(".", 1)[0]
                    if root in forbidden:
                        found.append(f"from {child.module} import ... (line {child.lineno})")
                found.extend(_walk_top_level(child))
            return found

        top_level_blender_imports = _walk_top_level(tree)
        self.assertEqual(
            top_level_blender_imports,
            [],
            msg=f"bpy/bmesh must never be imported at module top level: {top_level_blender_imports}",
        )

        # 2. Verify create_backend() is where lazy bpy/bmesh imports live.
        fns = {n.name: n for n in tree.body if isinstance(n, ast.FunctionDef)}
        self.assertIn("create_backend", fns)
        self.assertIn("main", fns)

        backend_imports: set[str] = set()
        for node in ast.walk(fns["create_backend"]):
            if isinstance(node, ast.Import):
                backend_imports.update(a.name.split(".", 1)[0] for a in node.names)
            elif isinstance(node, ast.ImportFrom) and node.module:
                backend_imports.add(node.module.split(".", 1)[0])
        self.assertTrue(
            forbidden.issubset(backend_imports),
            msg=f"create_backend() must lazily import bpy and bmesh; found {backend_imports}",
        )

        # 3. In main(), isolate_protocol_stdout() must execute unconditionally before create_backend().
        main_fn = fns["main"]
        iso_stmt_indices: list[tuple[int, int]] = []
        create_stmt_indices: list[tuple[int, int]] = []

        def _calls_in_node(node: ast.AST, target: str) -> list[int]:
            lines: list[int] = []
            for sub in ast.walk(node):
                if isinstance(sub, ast.Call) and isinstance(sub.func, ast.Name) and sub.func.id == target:
                    lines.append(sub.lineno)
            return lines

        for idx, stmt in enumerate(main_fn.body):
            # isolate_protocol_stdout() must be a direct top-level statement (not guarded by an if/try branch).
            if isinstance(stmt, (ast.Assign, ast.AnnAssign, ast.Expr)):
                for ln in _calls_in_node(stmt, "isolate_protocol_stdout"):
                    iso_stmt_indices.append((idx, ln))
            for ln in _calls_in_node(stmt, "create_backend"):
                create_stmt_indices.append((idx, ln))

        self.assertTrue(iso_stmt_indices, msg="main() must call isolate_protocol_stdout() unconditionally")
        self.assertTrue(create_stmt_indices, msg="main() must call create_backend()")

        first_iso_idx, first_iso_line = iso_stmt_indices[0]
        earliest_create_idx, earliest_create_line = min(create_stmt_indices)
        self.assertLess(
            first_iso_idx,
            earliest_create_idx,
            msg=(
                f"isolate_protocol_stdout() (stmt {first_iso_idx}, line {first_iso_line}) "
                f"must precede create_backend() (stmt {earliest_create_idx}, line {earliest_create_line}) in main()"
            ),
        )
        self.assertLess(first_iso_line, earliest_create_line)

    def test_socket_aliases_match_rust_ir_contract(self) -> None:
        rust_src = RUST_IR_TYPES.read_text(encoding="utf-8")
        fn_block = _extract_rust_delimited_block(rust_src, "pub fn resolve_socket_index")

        matches = re.findall(
            r'\(\s*"([^"]+)"\s*,\s*"([^"]+)"\s*\)\s*=>\s*Some\(\s*(\d+)\s*\)',
            fn_block,
        )
        self.assertTrue(matches, msg="failed to parse socket alias match arms from formax-ir/src/types.rs")
        rust_aliases: dict[tuple[str, str], int] = {
            (node_type, sock_name): int(idx) for node_type, sock_name, idx in matches
        }
        self.assertEqual(len(rust_aliases), len(matches), msg="duplicate socket alias arm in Rust resolve_socket_index")

        worker = _load_worker_module()
        self.assertEqual(
            worker.SOCKET_ALIASES,
            rust_aliases,
            msg="workers/blender_worker.py::SOCKET_ALIASES drifted from crates/formax-ir/src/types.rs::resolve_socket_index",
        )

    def test_tier2_feature_keywords_cover_rust_ir_and_oracle_contracts(self) -> None:
        worker = _load_worker_module()

        # 1. Exercise detect_tier2_features() across all 10 canonical worker shader/node features.
        expected_canonical = sorted([
            "MixShader",
            "AddShader",
            "Volume",
            "HairBSDF",
            "ProceduralNoise",
            "Displacement",
            "CustomNodeGroup",
            "Coat",
            "Subsurface",
            "Transmission",
        ])
        probe_cases: list[tuple[str, dict]] = [
            ("MixShader", {"type": "ShaderNodeMixShader", "inputs": {}}),
            ("AddShader", {"type": "AddShader", "inputs": {}}),
            ("Volume", {"type": "ShaderNodeVolumePrincipled", "inputs": {}}),
            ("HairBSDF", {"type": "PrincipledHairBSDF", "inputs": {}}),
            ("ProceduralNoise", {"type": "ShaderNodeTexNoise", "inputs": {}}),
            ("Displacement", {"type": "ShaderNodeDisplacement", "inputs": {}}),
            ("CustomNodeGroup", {"type": "ShaderNodeGroup", "inputs": {}}),
            ("Coat", {"type": "PrincipledBSDF", "inputs": {"Coat Weight": 0.5}}),
            ("Subsurface", {"type": "PrincipledBSDF", "inputs": {"Subsurface Weight": 0.25}}),
            ("Transmission", {"type": "PrincipledBSDF", "inputs": {"Transmission Weight": 0.8}}),
        ]
        for expected_tag, node in probe_cases:
            detected = worker.detect_tier2_features(shader_graph={"nodes": [node]})
            self.assertEqual(
                detected,
                [expected_tag],
                msg=f"node {node!r} should detect [{expected_tag!r}], got {detected!r}",
            )

        combined = worker.detect_tier2_features(nodes=[node for _, node in probe_cases])
        self.assertEqual(combined, expected_canonical)

        # Zero-valued / inactive PrincipledBSDF inputs must not produce false-positive Tier-2 tags.
        clean_principled = {
            "type": "PrincipledBSDF",
            "inputs": {"Coat Weight": 0.0, "Subsurface Weight": 0.0, "Transmission Weight": 0.0},
        }
        self.assertEqual(worker.detect_tier2_features(shader_graph={"nodes": [clean_principled]}), [])

        # 2. Cross-check Rust formax-ir Tier-2 feature tags against formax-jolteon oracle contract.
        ir_src = RUST_IR_TYPES.read_text(encoding="utf-8")
        ir_detect_block = _extract_rust_delimited_block(ir_src, "pub fn detect_tier2_features")
        rust_ir_features = set(re.findall(r'Some\(\s*"([^"]+)"\s*\)', ir_detect_block))
        self.assertTrue(rust_ir_features, msg="failed to parse Tier-2 features from formax-ir/src/types.rs")

        oracle_src = RUST_ORACLE.read_text(encoding="utf-8")
        oracle_tail = oracle_src[oracle_src.index("pub const TIER2_UNSUPPORTED_FEATURES") :]
        oracle_array = _extract_rust_delimited_block(
            oracle_tail, "= &[", open_ch="[", close_ch="]"
        )
        oracle_features = set(re.findall(r'"([^"]+)"', oracle_array))
        self.assertTrue(oracle_features, msg="failed to parse TIER2_UNSUPPORTED_FEATURES from formax-jolteon/src/oracle.rs")

        self.assertEqual(
            rust_ir_features,
            oracle_features,
            msg="formax-ir ShaderGraph::detect_tier2_features drifted from formax-jolteon TIER2_UNSUPPORTED_FEATURES",
        )

        # 3. Verify shared shader-node Tier-2 feature names align across Python worker, Rust IR, and Oracle.
        shared_shader_features = {"MixShader", "AddShader", "Volume"}
        self.assertTrue(shared_shader_features.issubset(rust_ir_features))
        self.assertTrue(shared_shader_features.issubset(oracle_features))
        self.assertTrue(shared_shader_features.issubset(set(combined)))
        # PrincipledHairBSDF / BsdfHairPrincipled must be recognized on both sides of the IPC boundary.
        self.assertIn("HairCurves", rust_ir_features)
        self.assertEqual(
            worker.detect_tier2_features(nodes=[{"type": "ShaderNodeBsdfHairPrincipled"}]),
            ["HairBSDF"],
        )


if __name__ == "__main__":
    unittest.main()
