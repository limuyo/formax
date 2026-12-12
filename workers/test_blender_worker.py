#!/usr/bin/env python3
"""Comprehensive unittest suite for FormaX Week 2 Blender Tier-2 IPC worker."""

from __future__ import annotations

import base64
import json
import os
import subprocess
import sys
import tempfile
import time
import types
import unittest
from pathlib import Path

WORKERS_DIR = Path(__file__).resolve().parent
WORKER_SCRIPT = WORKERS_DIR / "blender_worker.py"
VALID_GLB = b"glTF\x02\x00\x00\x00\x14\x00\x00\x00\x00\x00\x00\x00JSON"

if str(WORKERS_DIR) not in sys.path:
    sys.path.insert(0, str(WORKERS_DIR))

import blender_worker as bw  # noqa: E402


class WorkerClient:
    """NUL-delimited IPC test client over a resident subprocess."""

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
        assert self.proc.stdin is not None and self.proc.stdout is not None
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


class _FakeSocket:
    def __init__(self, node: "_FakeNode", name: str) -> None:
        self.node = node
        self.name = name
        self.default_value = None


class _FakeSocketCollection(list):
    def get(self, name: str, default=None):
        for s in self:
            if s.name == name:
                return s
        return default


class _FakeNode:
    def __init__(self, bl_idname: str) -> None:
        self.bl_idname = bl_idname
        self.name = bl_idname
        if bl_idname == "ShaderNodeOutputMaterial":
            in_names = ["Surface", "Volume", "Displacement"]
            out_names: list[str] = []
        elif bl_idname == "ShaderNodeMixShader":
            in_names = ["Fac", "Shader", "Shader"]
            out_names = ["Shader"]
        elif bl_idname == "ShaderNodeVolumePrincipled":
            in_names = ["Color", "Density"]
            out_names = ["Volume"]
        else:
            in_names = ["Base Color", "Roughness", "Coat Weight"]
            out_names = ["BSDF"]
        self.inputs = _FakeSocketCollection(_FakeSocket(self, n) for n in in_names)
        self.outputs = _FakeSocketCollection(_FakeSocket(self, n) for n in out_names)


class _FakeNodes(list):
    def new(self, type: str) -> _FakeNode:  # noqa: A002
        node = _FakeNode(type)
        self.append(node)
        return node


class _FakeLinks(list):
    def new(self, out_sock: _FakeSocket, in_sock: _FakeSocket) -> tuple[_FakeSocket, _FakeSocket]:
        link = (out_sock, in_sock)
        self.append(link)
        return link


class _FakeNodeTree:
    def __init__(self) -> None:
        self.nodes = _FakeNodes()
        self.links = _FakeLinks()


class _FakeMaterial:
    def __init__(self, name: str) -> None:
        self.name = name
        self.use_nodes = False
        self.node_tree = _FakeNodeTree()


class _FakeObject(dict):
    def __init__(self, name: str, obj_type: str = "MESH") -> None:
        super().__init__()
        self.name = name
        self.type = obj_type
        self.scale = (1.0, 1.0, 1.0)
        self.data = types.SimpleNamespace(materials=[]) if obj_type == "MESH" else None
        self.modifiers_created: list[tuple[str, str]] = []
        self.modifiers = types.SimpleNamespace(new=self._new_modifier)

    def _new_modifier(self, name: str, type: str):  # noqa: A002
        self.modifiers_created.append((name, type))
        return types.SimpleNamespace(name=name, type=type, width=0.0)


def _make_fake_bpy() -> tuple[types.SimpleNamespace, list[dict]]:
    save_calls: list[dict] = []
    objects_list: list[_FakeObject] = []
    materials_list: list[_FakeMaterial] = []

    def save_as_mainfile(filepath: str, copy: bool = False) -> None:
        save_calls.append({"filepath": filepath, "copy": copy})
        Path(filepath).write_bytes(b"BLENDER_FAKE")

    def new_material(name: str) -> _FakeMaterial:
        mat = _FakeMaterial(name)
        materials_list.append(mat)
        return mat

    fake_bpy = types.SimpleNamespace(
        app=types.SimpleNamespace(version=(5, 3, 1)),
        data=types.SimpleNamespace(
            objects=objects_list,
            materials=types.SimpleNamespace(new=new_material, _all=materials_list),
            meshes=types.SimpleNamespace(new=lambda name: types.SimpleNamespace(name=name, materials=[])),
        ),
        ops=types.SimpleNamespace(
            wm=types.SimpleNamespace(save_as_mainfile=save_as_mainfile, open_mainfile=lambda filepath: None),
        ),
        context=types.SimpleNamespace(
            scene=types.SimpleNamespace(collection=types.SimpleNamespace(objects=types.SimpleNamespace(link=objects_list.append)))
        ),
    )
    return fake_bpy, save_calls


class TestBlenderWorker(unittest.TestCase):
    def test_self_check_cli(self) -> None:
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
        self.assertEqual(data["protocol"], "formax-ipc-v1")
        self.assertEqual(data["framing"], "nul-json")
        self.assertEqual(data["backend"], "mock_blender")
        self.assertIsNone(data["blender_version"])
        self.assertIn("import_frozen_glb", data["commands"])
        self.assertIn("shutdown", data["commands"])

        # Also verify Blender `--` argument separator handling
        res2 = subprocess.run(
            [sys.executable, str(WORKER_SCRIPT), "--", "--self-check", "--mock"],
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
        self.assertEqual(res2.returncode, 0, msg=res2.stderr)
        self.assertEqual(json.loads(res2.stdout)["backend"], "mock_blender")

    def test_full_ipc_protocol_lifecycle(self) -> None:
        client = WorkerClient(["--stdio", "--mock"])
        try:
            with tempfile.TemporaryDirectory() as tmp:
                tmp_dir = Path(tmp)

                # 1. ping
                r = client.call({"id": 1, "cmd": "ping", "nonce": 42})
                self.assertTrue(r["ok"])
                self.assertEqual(r["id"], 1)
                self.assertEqual(r["payload"]["nonce"], 42)
                self.assertEqual(r["payload"]["backend"], "mock_blender")
                self.assertIsNone(r["payload"]["blender_version"])
                self.assertIsInstance(r["payload"]["pid"], int)

                # 2. import_frozen_glb via glb_b64
                r = client.call({
                    "id": 2,
                    "cmd": "import_frozen_glb",
                    "tx_id": "tx-1",
                    "handle": "cube_a",
                    "glb_b64": base64.b64encode(VALID_GLB).decode("ascii"),
                    "glb_path": None,
                })
                self.assertTrue(r["ok"])
                self.assertEqual(r["payload"], {"handle": "cube_a", "bytes": len(VALID_GLB)})

                # import_frozen_glb via glb_path
                glb_file = tmp_dir / "mesh_b.glb"
                glb_file.write_bytes(VALID_GLB + b"EXTRA")
                r = client.call({
                    "id": 3,
                    "cmd": "import_frozen_glb",
                    "tx_id": "tx-1",
                    "handle": "mesh_b",
                    "glb_b64": None,
                    "glb_path": str(glb_file),
                })
                self.assertTrue(r["ok"])
                self.assertEqual(r["payload"]["bytes"], len(VALID_GLB) + 5)

                # invalid GLB magic rejection
                r = client.call({
                    "id": 4,
                    "cmd": "import_frozen_glb",
                    "tx_id": "tx-1",
                    "handle": "bad_glb",
                    "glb_b64": base64.b64encode(b"NOT_GLB_DATA").decode("ascii"),
                })
                self.assertFalse(r["ok"])
                self.assertIn("magic", r["error"].lower())

                # 3. apply_layer_b with modifier + full Tier-2 shader_graph detection
                shader_graph = {
                    "engine_compat": "5.3",
                    "nodes": [
                        {"id": "mix", "type": "ShaderNodeMixShader", "inputs": {}},
                        {"id": "add", "type": "AddShader", "inputs": {}},
                        {"id": "vol", "type": "ShaderNodeVolumePrincipled", "inputs": {}},
                        {"id": "hair", "type": "HairBSDF", "inputs": {}},
                        {"id": "noise", "type": "ShaderNodeTexNoise", "inputs": {}},
                        {"id": "disp", "type": "ShaderNodeDisplacement", "inputs": {}},
                        {"id": "grp", "type": "ShaderNodeGroup", "inputs": {}},
                        {
                            "id": "pbr",
                            "type": "ShaderNodeBsdfPrincipled",
                            "inputs": {
                                "Coat Weight": 0.5,
                                "Subsurface Weight": 0.2,
                                "Transmission Weight": 0.8,
                            },
                        },
                    ],
                }
                r = client.call({
                    "id": 5,
                    "cmd": "apply_layer_b",
                    "tx_id": "tx-1",
                    "op": {
                        "op": "shader_graph",
                        "handle": "cube_a",
                        "params": {"modifier": {"type": "BEVEL", "width": 0.02}},
                        "shader_graph": shader_graph,
                    },
                })
                self.assertTrue(r["ok"])
                expected_features = sorted([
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
                self.assertEqual(r["payload"]["tier2_features"], expected_features)

                # deterministic fail_reason error
                r = client.call({
                    "id": 6,
                    "cmd": "apply_layer_b",
                    "tx_id": "tx-1",
                    "op": {"op": "modifier", "handle": "cube_a", "params": {"fail_reason": "simulated_boom"}},
                })
                self.assertFalse(r["ok"])
                self.assertIn("simulated_boom", r["error"])

                # 4. run_g0 clean pass
                r = client.call({
                    "id": 7,
                    "cmd": "run_g0",
                    "tx_id": "tx-1",
                    "handles": ["cube_a", "mesh_b"],
                    "material_count": 1,
                })
                self.assertTrue(r["ok"])
                self.assertEqual(r["payload"]["violations"], [])

                # commit tx-1
                r = client.call({"id": 8, "cmd": "commit", "tx_id": "tx-1"})
                self.assertTrue(r["ok"])
                self.assertEqual(r["payload"], {"tx_id": "tx-1"})

                # 5. tx-2: introduce G0 violations & a new object, verify run_g0 catches them, then rollback
                r = client.call({
                    "id": 9,
                    "cmd": "apply_layer_b",
                    "tx_id": "tx-2",
                    "op": {
                        "op": "transform",
                        "handle": "cube_a",
                        "params": {
                            "scale": [1.0, 2.5, 1.0],
                            "non_manifold": True,
                            "inverted_normals": True,
                            "zero_area_faces": True,
                        },
                    },
                })
                self.assertTrue(r["ok"])

                r = client.call({
                    "id": 10,
                    "cmd": "import_frozen_glb",
                    "tx_id": "tx-2",
                    "handle": "ephemeral_obj",
                    "glb_b64": base64.b64encode(VALID_GLB).decode("ascii"),
                })
                self.assertTrue(r["ok"])

                r = client.call({
                    "id": 11,
                    "cmd": "run_g0",
                    "tx_id": "tx-2",
                    "handles": ["cube_a", "ghost_handle"],
                    "material_count": 1,
                })
                self.assertTrue(r["ok"])
                codes = {v["code"] for v in r["payload"]["violations"]}
                self.assertEqual(
                    codes,
                    {"unapplied_scale", "non_manifold", "inverted_normals", "zero_area_faces", "missing_handle"},
                )

                # rollback tx-2 -> cube_a must become clean again & ephemeral_obj must disappear
                r = client.call({"id": 12, "cmd": "rollback", "tx_id": "tx-2"})
                self.assertTrue(r["ok"])
                self.assertEqual(r["payload"], {"tx_id": "tx-2"})

                r = client.call({
                    "id": 13,
                    "cmd": "run_g0",
                    "tx_id": "tx-3",
                    "handles": ["cube_a", "ephemeral_obj"],
                })
                self.assertTrue(r["ok"])
                self.assertEqual(
                    [(v["code"], v["handle"]) for v in r["payload"]["violations"]],
                    [("missing_handle", "ephemeral_obj")],
                )

                # 6. export_blend
                out_blend = tmp_dir / "nested" / "scene.blend"
                r = client.call({"id": 14, "cmd": "export_blend", "output_path": str(out_blend)})
                self.assertTrue(r["ok"])
                self.assertTrue(out_blend.is_file())
                raw_blend = out_blend.read_bytes()
                self.assertTrue(raw_blend.startswith(b"BLENDER-v503\n"))
                self.assertEqual(r["payload"]["bytes_written"], len(raw_blend))
                manifest = json.loads(raw_blend.split(b"\n", 1)[1].decode("utf-8"))
                self.assertIn("cube_a", manifest["objects"])
                self.assertNotIn("ephemeral_obj", manifest["objects"])

                # 7. malformed JSON & unknown cmd resilience
                r = client.send_raw(b"{not valid json!!!")
                self.assertFalse(r["ok"])
                self.assertIsNone(r["id"])

                r = client.call({"id": 15, "cmd": "nonexistent_cmd"})
                self.assertFalse(r["ok"])
                self.assertEqual(r["id"], 15)

                # 8. shutdown
                r = client.call({"id": 16, "cmd": "shutdown"})
                self.assertTrue(r["ok"])
                self.assertEqual(r["payload"], {"bye": True})
        finally:
            rc, stderr = client.close()
        self.assertEqual(rc, 0, msg=stderr.decode("utf-8", errors="replace"))

    def test_mock_shader_graph_survives_empty_nodes_op(self) -> None:
        backend = bw.MockBackend()
        sg = {
            "engine_compat": "5.3",
            "output": "mix",
            "nodes": [{"id": "mix", "type": "MixShader", "inputs": {}}],
        }
        backend.apply_layer_b("tx-1", {"op": "shader_graph", "handle": "hero", "shader_graph": sg})
        # Rust LayerBOp serializes empty `nodes: []` on subsequent modifier/transform ops
        backend.apply_layer_b(
            "tx-1",
            {
                "op": "modifier",
                "handle": "hero",
                "nodes": [],
                "params": {"modifier": {"type": "BEVEL", "width": 0.01}},
            },
        )
        self.assertEqual(backend.objects["hero"]["shader_graph"], sg)
        self.assertEqual(backend.objects["hero"]["tier2_features"], ["MixShader"])
        self.assertEqual(len(backend.objects["hero"]["modifiers"]), 1)

    def test_bpy_backend_regression_fixes(self) -> None:
        fake_bpy, save_calls = _make_fake_bpy()
        backend = bw.BpyBackend(fake_bpy, types.SimpleNamespace())
        try:
            # 1. _ensure_object prefers MESH over a leading EMPTY node
            empty_root = _FakeObject("root_empty", obj_type="EMPTY")
            empty_root["formax_handle"] = "asset_a"
            mesh_child = _FakeObject("mesh_child", obj_type="MESH")
            mesh_child["formax_handle"] = "asset_a"
            fake_bpy.data.objects.extend([empty_root, mesh_child])
            picked = backend._ensure_object("asset_a")
            self.assertIs(picked, mesh_child)

            # 2. _ensure_tx sanitizes path separators & colon in tx_id
            backend._ensure_tx("scene/tx:1\\a")
            self.assertIn("scene/tx:1\\a", backend._checkpoints)
            ckpt_path = Path(backend._checkpoints["scene/tx:1\\a"])
            self.assertTrue(ckpt_path.is_file())
            self.assertNotIn("/", ckpt_path.name)
            self.assertNotIn("\\", ckpt_path.name)
            self.assertNotIn(":", ckpt_path.name)

            # 3. _build_shader_graph links Surface output + handles omitted node ids (n_0, n_1)
            sg_surface = {
                "output": "n_1",
                "nodes": [
                    {"type": "PrincipledBSDF", "inputs": {"Roughness": 0.25}},
                    {"type": "MixShader", "inputs": {"Shader_1": {"from_node": "n_0"}}},
                ],
            }
            backend.apply_layer_b("tx-surf", {"op": "shader_graph", "handle": "asset_a", "shader_graph": sg_surface})
            mat_surf = mesh_child.data.materials[0]
            tree = mat_surf.node_tree
            out_nodes = [n for n in tree.nodes if n.bl_idname == "ShaderNodeOutputMaterial"]
            self.assertEqual(len(out_nodes), 1)
            link_pairs = [(o.node.name, i.node.bl_idname, i.name) for o, i in tree.links]
            self.assertIn(("n_0", "ShaderNodeMixShader", "Shader"), link_pairs)
            self.assertIn(("n_1", "ShaderNodeOutputMaterial", "Surface"), link_pairs)

            # Subsequent modifier op with empty nodes=[] must NOT overwrite material
            mat_count_before = len(fake_bpy.data.materials._all)
            backend.apply_layer_b(
                "tx-surf",
                {"op": "modifier", "handle": "asset_a", "nodes": [], "params": {"modifier": {"type": "BEVEL"}}},
            )
            self.assertEqual(len(fake_bpy.data.materials._all), mat_count_before)
            self.assertIs(mesh_child.data.materials[0], mat_surf)

            # 4. _build_shader_graph links Volume output for Volume shaders
            sg_vol = {
                "output": "vol_0",
                "nodes": [{"id": "vol_0", "type": "ShaderNodeVolumePrincipled", "inputs": {"Density": 0.3}}],
            }
            backend.apply_layer_b("tx-vol", {"op": "shader_graph", "handle": "asset_a", "shader_graph": sg_vol})
            vol_tree = mesh_child.data.materials[0].node_tree
            vol_links = [(o.node.name, i.node.bl_idname, i.name) for o, i in vol_tree.links]
            self.assertIn(("vol_0", "ShaderNodeOutputMaterial", "Volume"), vol_links)

            # 5. export_blend resolves relative path and passes copy=True
            with tempfile.TemporaryDirectory() as tmp:
                old_cwd = os.getcwd()
                try:
                    os.chdir(tmp)
                    res = backend.export_blend("rel_dir/out.blend")
                    expected = str((Path(tmp) / "rel_dir" / "out.blend").resolve())
                    self.assertEqual(res["output_path"], expected)
                    self.assertEqual(save_calls[-1], {"filepath": expected, "copy": True})
                    self.assertEqual(res["bytes_written"], len(b"BLENDER_FAKE"))
                finally:
                    os.chdir(old_cwd)
        finally:
            backend.cleanup()

    def test_stdout_noise_isolation(self) -> None:
        harness = (
            "import os, sys\n"
            f"sys.path.insert(0, {str(WORKERS_DIR)!r})\n"
            "import blender_worker as bw\n"
            "proto = bw.isolate_protocol_stdout()\n"
            "backend = bw.MockBackend()\n"
            "server = bw.WorkerServer(backend)\n"
            "orig = server.handle_request\n"
            "def noisy_handle(req):\n"
            "    print('PYTHON_STDOUT_NOISE_LINE')\n"
            "    os.write(1, b'C_LEVEL_FD1_NOISE\\x00CORRUPT_ATTEMPT\\n')\n"
            "    return orig(req)\n"
            "server.handle_request = noisy_handle\n"
            "raise SystemExit(server.run_stdio(proto))\n"
        )
        proc = subprocess.Popen(
            [sys.executable, "-c", harness],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        assert proc.stdin and proc.stdout and proc.stderr
        reqs = (
            json.dumps({"id": 1, "cmd": "ping", "nonce": 7}).encode("utf-8")
            + b"\x00"
            + json.dumps({"id": 2, "cmd": "shutdown"}).encode("utf-8")
            + b"\x00"
        )
        stdout_data, stderr_data = proc.communicate(reqs, timeout=10)
        self.assertEqual(proc.returncode, 0)

        frames = [f for f in stdout_data.split(b"\x00") if f]
        self.assertEqual(len(frames), 2, msg=f"corrupted stdout frames: {stdout_data!r}")
        r1 = json.loads(frames[0].decode("utf-8"))
        r2 = json.loads(frames[1].decode("utf-8"))
        self.assertTrue(r1["ok"])
        self.assertEqual(r1["payload"]["nonce"], 7)
        self.assertTrue(r2["ok"])
        self.assertEqual(r2["payload"], {"bye": True})

        err_text = stderr_data.decode("utf-8", errors="replace")
        self.assertIn("PYTHON_STDOUT_NOISE_LINE", err_text)
        self.assertIn("C_LEVEL_FD1_NOISE", err_text)

    def test_throughput_benchmark_200_roundtrips(self) -> None:
        rounds = 200
        client = WorkerClient(["--stdio", "--mock"])
        pids: set[int] = set()
        try:
            t0 = time.perf_counter()
            req_id = 1
            for i in range(rounds):
                tx_id = f"bench-tx-{i}"
                r_ping = client.call({"id": req_id, "cmd": "ping", "nonce": i})
                req_id += 1
                self.assertTrue(r_ping["ok"])
                pids.add(r_ping["payload"]["pid"])

                r_op = client.call({
                    "id": req_id,
                    "cmd": "apply_layer_b",
                    "tx_id": tx_id,
                    "op": {
                        "op": "update",
                        "handle": "bench_obj",
                        "params": {"scale": [1.0, 1.0, 1.0]},
                    },
                })
                req_id += 1
                self.assertTrue(r_op["ok"])

                r_commit = client.call({"id": req_id, "cmd": "commit", "tx_id": tx_id})
                req_id += 1
                self.assertTrue(r_commit["ok"])
            elapsed = time.perf_counter() - t0

            r_bye = client.call({"id": req_id, "cmd": "shutdown"})
            self.assertTrue(r_bye["ok"])
        finally:
            rc, _ = client.close()

        self.assertEqual(rc, 0)
        self.assertEqual(len(pids), 1, msg=f"expected single resident PID, got {pids}")
        total_ops = rounds * 3
        ops_per_sec = total_ops / elapsed if elapsed > 0 else float("inf")
        rounds_per_sec = rounds / elapsed if elapsed > 0 else float("inf")
        print(
            f"\n[benchmark] {rounds} round-trips ({total_ops} IPC ops) in {elapsed:.4f}s "
            f"=> {ops_per_sec:,.1f} ops/sec ({rounds_per_sec:,.1f} round-trips/sec), pid={next(iter(pids))}"
        )
        self.assertLess(elapsed, 2.0, msg=f"benchmark too slow: {elapsed:.3f}s")


if __name__ == "__main__":
    unittest.main()
