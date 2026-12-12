#!/usr/bin/env python3
"""Week 4 adversarial & boundary hardening unittest suite for workers/blender_worker.py."""

from __future__ import annotations

import base64
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

WORKERS_DIR = Path(__file__).resolve().parent
WORKER_SCRIPT = WORKERS_DIR / "blender_worker.py"
VALID_GLB = b"glTF\x02\x00\x00\x00\x14\x00\x00\x00\x00\x00\x00\x00JSON"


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


if __name__ == "__main__":
    unittest.main()
