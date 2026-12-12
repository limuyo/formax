#!/usr/bin/env python3
"""FormaX RFC v4.0 Week 2 dual-mode Blender 5.3+ headless Tier-2 worker.

Implements FormaX IPC v1 (NUL-delimited JSON over binary stdin/stdout) with
fd-level stdout isolation so Blender C-level prints never corrupt the protocol
stream. Supports both live `bpy` and deterministic `--mock` modes.
"""

from __future__ import annotations

import atexit
import base64
import copy
import json
import math
import os
import re
import sys
import tempfile
import time
from pathlib import Path
from typing import Any, BinaryIO, Iterator

PROTOCOL_VERSION = "formax-ipc-v1"
GLB_MAGIC = b"glTF"
MOCK_BLEND_HEADER = b"BLENDER-v503\n"
SCALE_EPS = 1e-4
ZERO_AREA_EPS = 1e-9
READ_CHUNK_SIZE = 65536

COMMANDS = (
    "ping", "import_frozen_glb", "apply_layer_b", "run_g0",
    "commit", "rollback", "export_blend", "shutdown",
)

LAYER_B_OPS = frozenset({
    "delete", "promote", "modifier", "create", "update",
    "transform", "shader_graph", "material", "light_link",
})

SOCKET_ALIASES: dict[tuple[str, str], int] = {
    ("MixShader", "Fac"): 0, ("MixShader", "Shader_1"): 1, ("MixShader", "Shader_2"): 2,
    ("AddShader", "Shader_1"): 0, ("AddShader", "Shader_2"): 1,
}

NODE_BL_IDNAMES: dict[str, str] = {
    "PrincipledBSDF": "ShaderNodeBsdfPrincipled", "BsdfPrincipled": "ShaderNodeBsdfPrincipled",
    "MixShader": "ShaderNodeMixShader", "AddShader": "ShaderNodeAddShader",
    "VolumePrincipled": "ShaderNodeVolumePrincipled", "VolumeScatter": "ShaderNodeVolumeScatter",
    "VolumeAbsorption": "ShaderNodeVolumeAbsorption", "Volume": "ShaderNodeVolumePrincipled",
    "HairBSDF": "ShaderNodeBsdfHairPrincipled", "BsdfHair": "ShaderNodeBsdfHair",
    "BsdfHairPrincipled": "ShaderNodeBsdfHairPrincipled", "PrincipledHairBSDF": "ShaderNodeBsdfHairPrincipled",
    "TexNoise": "ShaderNodeTexNoise", "ProceduralNoise": "ShaderNodeTexNoise",
    "Displacement": "ShaderNodeDisplacement", "VectorDisplacement": "ShaderNodeVectorDisplacement",
    "Group": "ShaderNodeGroup", "CustomNodeGroup": "ShaderNodeGroup",
    "OutputMaterial": "ShaderNodeOutputMaterial", "MaterialOutput": "ShaderNodeOutputMaterial",
    "Attribute": "ShaderNodeAttribute",
}


class WorkerError(Exception):
    """Deterministic worker error surfaced as ok=false in IPC envelope."""


def _set_binary_mode_win32(fd: int) -> None:
    if sys.platform == "win32":
        import msvcrt  # type: ignore[import-not-found]
        msvcrt.setmode(fd, os.O_BINARY)


def isolate_protocol_stdout() -> BinaryIO:
    """Duplicate fd 1 for IPC responses and redirect fd 1 -> fd 2 (stderr)."""
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.flush()
        except Exception:
            pass
    proto_fd = os.dup(1)
    os.dup2(2, 1)
    _set_binary_mode_win32(0)
    _set_binary_mode_win32(proto_fd)
    sys.stdout = sys.stderr
    return os.fdopen(proto_fd, "wb", buffering=0)


def iter_nul_frames(stdin_fd: int = 0, chunk_size: int = READ_CHUNK_SIZE) -> Iterator[bytes]:
    """Yield raw frames delimited by NUL (\\x00) using chunked os.read."""
    buf = bytearray()
    while True:
        chunk = os.read(stdin_fd, chunk_size)
        if not chunk:
            if buf:
                yield bytes(buf)
            return
        buf.extend(chunk)
        while (sep := buf.find(b"\x00")) >= 0:
            frame = bytes(buf[:sep])
            del buf[: sep + 1]
            if frame:
                yield frame


def _is_active_input(val: Any) -> bool:
    if val is None or val is False:
        return False
    if isinstance(val, (int, float)):
        return abs(float(val)) > 1e-6
    if isinstance(val, str):
        return bool(val.strip())
    if isinstance(val, (dict, list)):
        return len(val) > 0
    return bool(val)


def detect_tier2_features(
    shader_graph: dict[str, Any] | None = None,
    nodes: list[dict[str, Any]] | None = None,
) -> list[str]:
    """Detect canonical Tier-2-only shader features from a graph or node list."""
    raw_nodes: list[dict[str, Any]] = []
    if isinstance(shader_graph, dict) and isinstance(shader_graph.get("nodes"), list):
        raw_nodes.extend(n for n in shader_graph["nodes"] if isinstance(n, dict))
    if isinstance(nodes, list):
        raw_nodes.extend(n for n in nodes if isinstance(n, dict))

    found: set[str] = set()
    for node in raw_nodes:
        raw_type = str(node.get("type") or node.get("bl_idname") or "").strip()
        short = raw_type[10:] if raw_type.startswith("ShaderNode") else raw_type
        low = short.lower()
        if low == "mixshader":
            found.add("MixShader")
        elif low == "addshader":
            found.add("AddShader")
        elif "volume" in low:
            found.add("Volume")
        elif "hair" in low:
            found.add("HairBSDF")
        elif low in {"texnoise", "proceduralnoise", "texvoronoi", "texmusgrave", "texwave", "texmagic"}:
            found.add("ProceduralNoise")
        elif "displacement" in low:
            found.add("Displacement")
        elif low in {"group", "customnodegroup"}:
            found.add("CustomNodeGroup")

        inputs = node.get("inputs")
        if isinstance(inputs, dict):
            for key, val in inputs.items():
                if not _is_active_input(val):
                    continue
                k = str(key).lower().replace("_", " ").strip()
                if k in {"coat", "coat weight", "clearcoat"} or k.startswith("coat "):
                    found.add("Coat")
                elif k in {"subsurface", "subsurface weight"} or k.startswith("subsurface "):
                    found.add("Subsurface")
                elif k in {"transmission", "transmission weight"} or k.startswith("transmission "):
                    found.add("Transmission")
    return sorted(found)


def _violation(code: str, handle: str | None, message: str) -> dict[str, Any]:
    return {"code": code, "handle": handle, "message": message}


def _load_and_validate_glb(glb_b64: str | None, glb_path: str | None) -> bytes:
    if glb_b64:
        try:
            raw = base64.b64decode(glb_b64, validate=True)
        except Exception as exc:
            raise WorkerError(f"invalid glb_b64: {exc}") from exc
    elif glb_path:
        path = Path(glb_path)
        if not path.is_file():
            raise WorkerError(f"glb_path not found: {glb_path}")
        raw = path.read_bytes()
    else:
        raise WorkerError("import_frozen_glb requires glb_b64 or glb_path")
    if len(raw) < 4 or raw[:4] != GLB_MAGIC:
        raise WorkerError("invalid GLB magic header (expected b'glTF')")
    return raw


def _reject_json_constant(token: str) -> Any:
    raise ValueError(f"non-finite JSON constant: {token}")


def _parse_scale(value: Any) -> list[float]:
    if not isinstance(value, (list, tuple)) or len(value) != 3:
        raise WorkerError("scale must be a 3-element numeric list")
    try:
        vals = [float(value[0]), float(value[1]), float(value[2])]
    except (TypeError, ValueError) as exc:
        raise WorkerError(f"invalid scale values: {exc}") from exc
    if not all(math.isfinite(v) for v in vals):
        raise WorkerError("scale values must be finite numbers")
    return vals


def _parse_layer_b_op(
    op: Any,
) -> tuple[str, str, dict[str, Any], dict[str, Any] | None, list[dict[str, Any]] | None]:
    if not isinstance(op, dict):
        raise WorkerError("op must be an object")
    op_kind = str(op.get("op") or "").strip()
    if op_kind not in LAYER_B_OPS:
        raise WorkerError(f"unsupported layer_b op: {op_kind!r}")
    params = op.get("params") if isinstance(op.get("params"), dict) else {}
    fail_reason = params.get("fail_reason") or op.get("fail_reason")
    if fail_reason:
        raise WorkerError(str(fail_reason))
    handle = str(op.get("handle") or params.get("handle") or "").strip()
    sg = op.get("shader_graph") if isinstance(op.get("shader_graph"), dict) else params.get("shader_graph")
    raw_nodes = op.get("nodes") if isinstance(op.get("nodes"), list) else params.get("nodes")
    nodes = raw_nodes if (isinstance(raw_nodes, list) and raw_nodes) else None
    return op_kind, handle, params, (sg if isinstance(sg, dict) else None), nodes


class MockBackend:
    """Pure-Python deterministic mock engine mirroring Blender 5.3+ semantics."""

    backend_name = "mock_blender"
    blender_version: str | None = None

    def __init__(self) -> None:
        self.objects: dict[str, dict[str, Any]] = {}
        self._checkpoints: dict[str, dict[str, dict[str, Any]]] = {}
        self.committed_txs: list[str] = []

    def _ensure_tx(self, tx_id: str | None) -> None:
        if tx_id and tx_id not in self._checkpoints:
            self._checkpoints[tx_id] = copy.deepcopy(self.objects)

    def _default_record(self, handle: str, glb_bytes_len: int = 0) -> dict[str, Any]:
        return {
            "handle": handle, "glb_bytes_len": glb_bytes_len, "scale": [1.0, 1.0, 1.0],
            "non_manifold": False, "inverted_normals": False, "zero_area_faces": False,
            "modifiers": [], "shader_graph": None, "tier2_features": [], "light_links": [],
        }

    def import_frozen_glb(
        self, tx_id: str | None, handle: str, glb_b64: str | None, glb_path: str | None
    ) -> dict[str, Any]:
        if not handle:
            raise WorkerError("handle is required")
        raw = _load_and_validate_glb(glb_b64, glb_path)
        self._ensure_tx(tx_id)
        self.objects[handle] = self._default_record(handle, glb_bytes_len=len(raw))
        return {"handle": handle, "bytes": len(raw)}

    def apply_layer_b(self, tx_id: str | None, op: dict[str, Any]) -> dict[str, Any]:
        op_kind, handle, params, sg, nodes = _parse_layer_b_op(op)
        parsed_scale = _parse_scale(params["scale"]) if (handle and op_kind != "delete" and "scale" in params) else None
        self._ensure_tx(tx_id)
        if op_kind == "delete":
            if handle:
                self.objects.pop(handle, None)
            return {"tier2_features": []}

        features = detect_tier2_features(sg, nodes)
        if handle:
            rec = self.objects.setdefault(handle, self._default_record(handle))
            if parsed_scale is not None:
                rec["scale"] = parsed_scale
            if params.get("modifier") is not None:
                rec["modifiers"].append(copy.deepcopy(params["modifier"]))
            for flag in ("non_manifold", "inverted_normals", "zero_area_faces"):
                if flag in params:
                    rec[flag] = bool(params[flag])
            if sg is not None or bool(nodes):
                rec["shader_graph"] = copy.deepcopy(sg if sg is not None else {"nodes": nodes})
                rec["tier2_features"] = sorted(set(rec["tier2_features"]).union(features))
            if op_kind == "light_link":
                rec["light_links"].append(copy.deepcopy(params))
        return {"tier2_features": features}

    def run_g0(
        self, tx_id: str | None, handles: list[str] | None, material_count: int = 0
    ) -> dict[str, Any]:
        del tx_id, material_count
        target_handles = list(handles) if handles is not None else sorted(self.objects.keys())
        violations: list[dict[str, Any]] = []
        for h in target_handles:
            rec = self.objects.get(h)
            if rec is None:
                violations.append(_violation("missing_handle", h, f"handle '{h}' not found in worker scene"))
                continue
            scale = rec.get("scale", [1.0, 1.0, 1.0])
            if any(not math.isfinite(float(c)) or abs(float(c) - 1.0) > SCALE_EPS for c in scale):
                violations.append(_violation("unapplied_scale", h, f"object '{h}' has unapplied scale {scale}"))
            if rec.get("non_manifold"):
                violations.append(_violation("non_manifold", h, f"object '{h}' contains non-manifold edges"))
            if rec.get("inverted_normals"):
                violations.append(_violation("inverted_normals", h, f"object '{h}' has inverted face normals"))
            if rec.get("zero_area_faces"):
                violations.append(_violation("zero_area_faces", h, f"object '{h}' contains degenerate zero-area faces"))
        return {"violations": violations}

    def commit(self, tx_id: str | None) -> dict[str, Any]:
        if tx_id:
            self._checkpoints.pop(tx_id, None)
            self.committed_txs.append(tx_id)
        return {"tx_id": tx_id}

    def rollback(self, tx_id: str | None) -> dict[str, Any]:
        if tx_id and tx_id in self._checkpoints:
            self.objects = self._checkpoints.pop(tx_id)
        return {"tx_id": tx_id}

    def export_blend(self, output_path: str) -> dict[str, Any]:
        if not output_path:
            raise WorkerError("output_path is required")
        out = Path(output_path)
        out.parent.mkdir(parents=True, exist_ok=True)
        manifest = {"backend": self.backend_name, "objects": self.objects, "committed_txs": self.committed_txs}
        payload = MOCK_BLEND_HEADER + json.dumps(manifest, sort_keys=True, separators=(",", ":")).encode("utf-8") + b"\n"
        out.write_bytes(payload)
        return {"output_path": str(out), "bytes_written": len(payload)}

    def cleanup(self) -> None:
        self._checkpoints.clear()


class BpyBackend:
    """Real Blender 5.3+ headless bpy/bmesh backend."""

    backend_name = "blender_bpy"

    def __init__(self, bpy_mod: Any, bmesh_mod: Any) -> None:
        self.bpy = bpy_mod
        self.bmesh = bmesh_mod
        ver = getattr(getattr(bpy_mod, "app", None), "version", None)
        self.blender_version: str | None = ".".join(str(x) for x in ver) if ver else None
        self._checkpoints: dict[str, str] = {}
        self.committed_txs: list[str] = []
        atexit.register(self.cleanup)

    def _find_objects(self, handle: str) -> list[Any]:
        return [o for o in self.bpy.data.objects if o.get("formax_handle") == handle]

    def _ensure_tx(self, tx_id: str | None) -> None:
        if not tx_id or tx_id in self._checkpoints:
            return
        safe_tx = re.sub(r"[^A-Za-z0-9._-]", "_", str(tx_id))[:48]
        fd, ckpt_path = tempfile.mkstemp(prefix=f"formax_ckpt_{safe_tx}_", suffix=".blend")
        os.close(fd)
        self.bpy.ops.wm.save_as_mainfile(filepath=ckpt_path, copy=True)
        self._checkpoints[tx_id] = ckpt_path

    def _unlink_file(self, path: str | None) -> None:
        if path:
            try:
                os.unlink(path)
            except OSError:
                pass

    def import_frozen_glb(
        self, tx_id: str | None, handle: str, glb_b64: str | None, glb_path: str | None
    ) -> dict[str, Any]:
        if not handle:
            raise WorkerError("handle is required")
        raw = _load_and_validate_glb(glb_b64, glb_path)
        self._ensure_tx(tx_id)
        temp_path: str | None = None
        import_path = glb_path
        if glb_b64 or not import_path:
            fd, temp_path = tempfile.mkstemp(prefix="formax_in_", suffix=".glb")
            os.close(fd)
            Path(temp_path).write_bytes(raw)
            import_path = temp_path
        try:
            before = set(self.bpy.data.objects)
            self.bpy.ops.import_scene.gltf(filepath=str(import_path))
            for obj in self.bpy.data.objects:
                if obj not in before:
                    obj["formax_handle"] = handle
        finally:
            self._unlink_file(temp_path)
        return {"handle": handle, "bytes": len(raw)}

    def _ensure_object(self, handle: str) -> Any:
        objs = self._find_objects(handle)
        if objs:
            return next((o for o in objs if getattr(o, "type", None) == "MESH"), objs[0])
        mesh = self.bpy.data.meshes.new(f"{handle}_mesh")
        obj = self.bpy.data.objects.new(handle, mesh)
        self.bpy.context.scene.collection.objects.link(obj)
        obj["formax_handle"] = handle
        return obj

    def _build_shader_graph(
        self,
        obj: Any,
        sg: dict[str, Any] | None,
        nodes: list[dict[str, Any]] | None,
        output_id: str | None = None,
    ) -> None:
        raw_nodes = sg.get("nodes", []) if isinstance(sg, dict) else (nodes or [])
        if not raw_nodes:
            return
        resolved_output = (sg.get("output") if isinstance(sg, dict) else None) or output_id
        mat = self.bpy.data.materials.new(name=f"{obj.name}_mat")
        mat.use_nodes = True
        tree = mat.node_tree
        tree.nodes.clear()
        created: dict[str, tuple[Any, str, str]] = {}
        has_output = False
        for idx, spec in enumerate(raw_nodes):
            if not isinstance(spec, dict):
                continue
            raw_type = str(spec.get("type") or spec.get("bl_idname") or "PrincipledBSDF")
            bl_id = raw_type if raw_type.startswith("ShaderNode") else NODE_BL_IDNAMES.get(raw_type, "ShaderNodeBsdfPrincipled")
            node = tree.nodes.new(type=bl_id)
            node_id = str(spec.get("id") or f"n_{idx}")
            node.name = node_id
            created[node_id] = (node, raw_type, bl_id)
            if bl_id == "ShaderNodeOutputMaterial":
                has_output = True

        for idx, spec in enumerate(raw_nodes):
            if not isinstance(spec, dict):
                continue
            entry = created.get(str(spec.get("id") or f"n_{idx}"))
            if not entry:
                continue
            node, raw_type, _ = entry
            short = raw_type[10:] if raw_type.startswith("ShaderNode") else raw_type
            for sock_name, val in (spec.get("inputs") or {}).items():
                idx_alias = SOCKET_ALIASES.get((short, sock_name))
                sock = node.inputs[idx_alias] if (idx_alias is not None and idx_alias < len(node.inputs)) else node.inputs.get(sock_name)
                if sock is None:
                    continue
                if isinstance(val, dict) and "from_node" in val:
                    src = created.get(str(val["from_node"]))
                    if src and src[0].outputs:
                        out_name = val.get("from_socket")
                        out_sock = src[0].outputs.get(out_name) if out_name else src[0].outputs[0]
                        if out_sock is not None:
                            tree.links.new(out_sock, sock)
                elif hasattr(sock, "default_value"):
                    try:
                        sock.default_value = val
                    except Exception:
                        pass

        if not has_output and resolved_output and str(resolved_output) in created:
            src_node, src_raw_type, src_bl_id = created[str(resolved_output)]
            out_node = tree.nodes.new(type="ShaderNodeOutputMaterial")
            target_sock = "Volume" if ("volume" in src_bl_id.lower() or "volume" in src_raw_type.lower()) else "Surface"
            in_sock = out_node.inputs.get(target_sock)
            if in_sock is not None and src_node.outputs:
                tree.links.new(src_node.outputs[0], in_sock)

        if getattr(obj, "data", None) is not None and hasattr(obj.data, "materials"):
            if obj.data.materials:
                obj.data.materials[0] = mat
            else:
                obj.data.materials.append(mat)

    def apply_layer_b(self, tx_id: str | None, op: dict[str, Any]) -> dict[str, Any]:
        op_kind, handle, params, sg, nodes = _parse_layer_b_op(op)
        parsed_scale = _parse_scale(params["scale"]) if (handle and op_kind != "delete" and "scale" in params) else None
        self._ensure_tx(tx_id)
        if op_kind == "delete":
            for obj in self._find_objects(handle):
                self.bpy.data.objects.remove(obj, do_unlink=True)
            return {"tier2_features": []}

        features = detect_tier2_features(sg, nodes)
        if handle:
            obj = self._ensure_object(handle)
            if parsed_scale is not None:
                obj.scale = tuple(parsed_scale)
            if params.get("modifier") is not None:
                mod_spec = params["modifier"]
                mod_type = mod_spec.get("type", "BEVEL") if isinstance(mod_spec, dict) else str(mod_spec)
                mod = obj.modifiers.new(name=f"formax_{str(mod_type).lower()}", type=str(mod_type).upper())
                if isinstance(mod_spec, dict):
                    for k, v in mod_spec.items():
                        if k != "type" and hasattr(mod, k):
                            setattr(mod, k, v)
            if sg is not None or bool(nodes):
                self._build_shader_graph(obj, sg, nodes, output_id=op.get("output"))
        return {"tier2_features": features}

    def run_g0(
        self, tx_id: str | None, handles: list[str] | None, material_count: int = 0
    ) -> dict[str, Any]:
        del tx_id, material_count
        target_handles = (
            list(handles) if handles is not None
            else sorted({str(o["formax_handle"]) for o in self.bpy.data.objects if "formax_handle" in o})
        )
        violations: list[dict[str, Any]] = []
        for h in target_handles:
            objs = self._find_objects(h)
            if not objs:
                violations.append(_violation("missing_handle", h, f"handle '{h}' not found in Blender scene"))
                continue
            for obj in objs:
                scale = [float(obj.scale[0]), float(obj.scale[1]), float(obj.scale[2])]
                if any(not math.isfinite(c) or abs(c - 1.0) > SCALE_EPS for c in scale):
                    violations.append(_violation("unapplied_scale", h, f"object '{h}' has unapplied scale {scale}"))
                if getattr(obj, "type", None) != "MESH" or obj.data is None:
                    continue
                bm = self.bmesh.new()
                try:
                    bm.from_mesh(obj.data)
                    bm.edges.ensure_lookup_table()
                    bm.faces.ensure_lookup_table()
                    if any(not e.is_manifold for e in bm.edges):
                        violations.append(_violation("non_manifold", h, f"mesh '{h}' has non-manifold edges"))
                    if any(f.calc_area() <= ZERO_AREA_EPS for f in bm.faces):
                        violations.append(_violation("zero_area_faces", h, f"mesh '{h}' has zero-area faces"))
                    if bm.faces and all(e.is_manifold for e in bm.edges) and bm.calc_volume(signed=True) < -1e-6:
                        violations.append(_violation("inverted_normals", h, f"mesh '{h}' has inverted normals"))
                finally:
                    bm.free()
        return {"violations": violations}

    def commit(self, tx_id: str | None) -> dict[str, Any]:
        if tx_id:
            self._unlink_file(self._checkpoints.pop(tx_id, None))
            self.committed_txs.append(tx_id)
        return {"tx_id": tx_id}

    def rollback(self, tx_id: str | None) -> dict[str, Any]:
        if tx_id and tx_id in self._checkpoints:
            ckpt = self._checkpoints.pop(tx_id)
            try:
                self.bpy.ops.wm.open_mainfile(filepath=ckpt)
            finally:
                self._unlink_file(ckpt)
        return {"tx_id": tx_id}

    def export_blend(self, output_path: str) -> dict[str, Any]:
        if not output_path:
            raise WorkerError("output_path is required")
        out = Path(output_path).resolve()
        out.parent.mkdir(parents=True, exist_ok=True)
        self.bpy.ops.wm.save_as_mainfile(filepath=str(out), copy=True)
        return {"output_path": str(out), "bytes_written": out.stat().st_size}

    def cleanup(self) -> None:
        for path in list(self._checkpoints.values()):
            self._unlink_file(path)
        self._checkpoints.clear()


def create_backend(force_mock: bool = False) -> MockBackend | BpyBackend:
    if force_mock:
        return MockBackend()
    try:
        import bmesh  # type: ignore[import-not-found]
        import bpy  # type: ignore[import-not-found]
        return BpyBackend(bpy, bmesh)
    except Exception:
        return MockBackend()


class WorkerServer:
    """NUL-delimited FormaX IPC v1 resident request dispatcher."""

    def __init__(self, backend: MockBackend | BpyBackend) -> None:
        self.backend = backend
        self.should_exit = False

    def handle_request(self, req: dict[str, Any]) -> dict[str, Any]:
        cmd = req.get("cmd")
        if cmd == "ping":
            return {
                "nonce": req.get("nonce"),
                "backend": self.backend.backend_name,
                "blender_version": self.backend.blender_version,
                "pid": os.getpid(),
            }
        if cmd == "import_frozen_glb":
            return self.backend.import_frozen_glb(
                tx_id=req.get("tx_id"), handle=str(req.get("handle") or ""),
                glb_b64=req.get("glb_b64"), glb_path=req.get("glb_path"),
            )
        if cmd == "apply_layer_b":
            return self.backend.apply_layer_b(tx_id=req.get("tx_id"), op=req.get("op"))
        if cmd == "run_g0":
            return self.backend.run_g0(
                tx_id=req.get("tx_id"), handles=req.get("handles"),
                material_count=int(req.get("material_count") or 0),
            )
        if cmd == "commit":
            return self.backend.commit(tx_id=req.get("tx_id"))
        if cmd == "rollback":
            return self.backend.rollback(tx_id=req.get("tx_id"))
        if cmd == "export_blend":
            return self.backend.export_blend(output_path=str(req.get("output_path") or ""))
        if cmd == "shutdown":
            self.backend.cleanup()
            self.should_exit = True
            return {"bye": True}
        raise WorkerError(f"unknown command: {cmd!r}")

    def dispatch_frame(self, raw_frame: bytes) -> dict[str, Any]:
        t0 = time.monotonic_ns()
        req_id: Any = None
        try:
            decoded = json.loads(raw_frame.decode("utf-8"), parse_constant=_reject_json_constant)
            if not isinstance(decoded, dict):
                raise WorkerError("request frame must be a JSON object")
            req_id = decoded.get("id")
            payload = self.handle_request(decoded)
            elapsed_ms = (time.monotonic_ns() - t0) // 1_000_000
            return {"id": req_id, "ok": True, "elapsed_ms": int(elapsed_ms), "payload": payload, "error": None}
        except Exception as exc:
            elapsed_ms = (time.monotonic_ns() - t0) // 1_000_000
            return {"id": req_id, "ok": False, "elapsed_ms": int(elapsed_ms), "payload": None, "error": str(exc)}

    def run_stdio(self, proto_stream: BinaryIO, stdin_fd: int = 0) -> int:
        try:
            for raw_frame in iter_nul_frames(stdin_fd=stdin_fd):
                resp = self.dispatch_frame(raw_frame)
                proto_stream.write(json.dumps(resp, separators=(",", ":")).encode("utf-8") + b"\x00")
                proto_stream.flush()
                if self.should_exit:
                    break
        finally:
            self.backend.cleanup()
        return 0


def parse_args(argv: list[str]) -> tuple[bool, bool, bool]:
    args = argv[argv.index("--") + 1 :] if "--" in argv else argv[1:]
    return ("--stdio" in args, "--mock" in args, "--self-check" in args)


def build_self_check(backend: MockBackend | BpyBackend) -> dict[str, Any]:
    return {
        "ok": True, "protocol": PROTOCOL_VERSION, "framing": "nul-json",
        "backend": backend.backend_name, "bpy_available": backend.backend_name == "blender_bpy",
        "blender_version": backend.blender_version,
        "python_version": ".".join(str(x) for x in sys.version_info[:3]),
        "pid": os.getpid(), "commands": list(COMMANDS),
    }


def main(argv: list[str] | None = None) -> int:
    stdio, force_mock, self_check = parse_args(sys.argv if argv is None else argv)
    proto_stream = isolate_protocol_stdout()
    backend = create_backend(force_mock=force_mock)
    if self_check or not stdio:
        proto_stream.write(json.dumps(build_self_check(backend), indent=2).encode("utf-8") + b"\n")
        proto_stream.flush()
        backend.cleanup()
        return 0
    return WorkerServer(backend).run_stdio(proto_stream)


if __name__ == "__main__":
    raise SystemExit(main())
