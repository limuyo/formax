# FormaX Architecture (`v0.1.0`)

FormaX is a compact, deterministic, zero-GPL Rust workspace paired with a dual-mode Python Tier-2 worker (`workers/blender_worker.py`). It separates fast, deterministic Layer A geometry and software rendering in Rust from heavyweight Layer B Blender 5.3+ shading, modifiers, and `.blend` export across a strict process boundary.

## Workspace Layout & Dependency Boundaries

All 7 Rust crates live under `crates/` (Rust edition 2021, workspace version `0.1.0`, dual-licensed `MIT OR Apache-2.0`).

| Component | Path | LOC Cap | Internal Dependencies | External Dependencies | Role |
| :--- | :--- | ---: | :--- | :--- | :--- |
| `formax-ir` | `crates/formax-ir` | 850 | — | `serde`, `serde_json` | Hybrid Layer A/B IR, 2PC `SceneStore`, manifest & G0 contracts |
| `formax-prim` | `crates/formax-prim` | 350 | — | `serde` | Pipe DSL parser, procedural primitives, binary `.glb` writer |
| `formax-jolteon` | `crates/formax-jolteon` | 1050 | — | `serde`, `serde_json`, `png` | Deterministic CPU rasterizer, PNG output, visual oracle & regression metrics |
| `formax-export` | `crates/formax-export` | 550 | `formax-prim` | — | Mesh validation and atomic `obj`, `stl`, `ply` exporters |
| `formax-ipc` | `crates/formax-ipc` | 650 | `formax-ir` | `serde`, `serde_json`, `base64` | Persistent `formax-ipc-v1` transport, hybrid GLB staging, `BlenderTier2Executor` |
| `formax-bench` | `crates/formax-bench` | 600 | `formax-ir`, `formax-prim`, `formax-jolteon`, `formax-ipc` | `serde`, `serde_json` | Latency profiler (p50/p95/p99) and 5-scene visual regression runner |
| `formax-mcp` | `crates/formax-mcp` | 850 | `formax-ir`, `formax-ipc`, `formax-prim`, `formax-jolteon`, `formax-export` | `serde`, `serde_json`, `base64` | JSON-RPC 2.0 MCP server CLI, Gemini schema checks, tool & worker dispatch |
| `blender_worker.py` | `workers/blender_worker.py` | 650 | — | Python 3 stdlib (+ optional `bpy`/`bmesh`) | Headless Blender 5.3+ / `--mock` Tier-2 worker |

```
                   +---------------+
                   |  formax-mcp   |
                   +-------+-------+
                           |
     +----------+----------+----------+----------+
     |          |          |          |          |
     v          v          v          v          v
formax-ir  formax-ipc  formax-prim  formax-export  formax-jolteon
     ^          |          ^          |
     +----------+          +----------+
                |
                v  (NUL-delimited JSON / stdio)
      workers/blender_worker.py (bpy or --mock)
```

`formax-ir`, `formax-prim`, and `formax-jolteon` have zero internal crate dependencies, keeping core data structures, geometry evaluation, and software rendering decoupled.

## Hybrid IR & 2PC Scene Transaction Model

`formax-ir` models each scene object with an explicit ownership tier:

- **Layer A (`tier1_forma`)**: Parametric Pipe DSL (`box`, `cube`, `cyl`, `sphere`, `cone`, `plane` piped through `bevel`, `translate`, `scale`, `rotate`), evaluated deterministically by `formax-prim` into `MeshData` + AABB + frozen GLB bytes.
- **Layer B (`tier2_bpy`)**: Blender 5.3+ operations (`delete`, `promote`, `modifier`, `create`, `update`, `transform`, `shader_graph`, `material`, `light_link`) dispatched to a `Tier2Executor`.
- **Irreversible Promotion (A → B)**: Applying a Layer B operation to a Layer A handle freezes its GLB, imports it into the Tier-2 worker, and transfers ownership to `tier2_bpy`. Subsequent Layer A edits to that handle fail with `ImmutableTier2Handle` (delete and recreate to return to Layer A).

Every `scene_apply` call runs as an atomic **Two-Phase Commit (2PC)** batch (`SceneStore::apply_batch`):

1. **Snapshot & Validate**: Clones the current `SceneState` (copy-on-write via `Arc`), validates `state_layer` and `material_cap` (default `60`), and evaluates Layer A pipes.
2. **Stage Tier-2**: Imports frozen GLBs and executes Layer B ops on the Tier-2 backend, which creates a per-`tx_id` checkpoint (`copy.deepcopy` in `MockBackend`, temporary `.blend` via `bpy.ops.wm.save_as_mainfile(..., copy=True)` in `BpyBackend`).
3. **G0 Geometry Gate**: When enabled (`gate.run_g0`), checks Tier-2 handles for `missing_handle`, `unapplied_scale` (`|s - 1.0| > 1e-4`), `non_manifold`, `zero_area_faces` (`area <= 1e-9`), and `inverted_normals`.
4. **Commit or Rollback**: If all ops and G0 checks succeed, `commit(tx_id)` discards the checkpoint and advances `tx_seq`. On any error or G0 violation, `rollback(tx_id)` restores the worker checkpoint and discards the staged IR state (`rolled_back: true`).

## `formax-ipc-v1` Protocol & Stdout Isolation

`formax-ipc` communicates with a resident `workers/blender_worker.py` child process over binary stdin/stdout using **NUL-delimited (`\x00`) JSON frames**:

- **Commands (8)**: `ping`, `import_frozen_glb`, `apply_layer_b`, `run_g0`, `commit`, `rollback`, `export_blend`, `shutdown`.
- **Response envelope**: `{"id": <req_id>, "ok": true|false, "elapsed_ms": <int>, "payload": <obj|null>, "error": <str|null>}` followed by `\x00`.
- **fd-Level Stdout Isolation**: Before importing `bpy` or handling requests, `isolate_protocol_stdout()` duplicates file descriptor `1` (`os.dup(1)`) as the private binary protocol stream, redirects fd `1` to fd `2` (`os.dup2(2, 1)`), binds `sys.stdout = sys.stderr`, and enables `O_BINARY` on Windows. Blender C/C++ stdout noise is routed to stderr and can never corrupt IPC framing.
- **Hybrid GLB Transfer**: Frozen GLB payloads `<= 64 KiB` (`INLINE_GLB_LIMIT_BYTES = 65536`) are sent inline as Base64 (`glb_b64`). Larger payloads are staged to `/dev/shm/formax` (falling back to the OS temp directory) and passed by path (`glb_path`), with `StagedFileGuard` unlinking the file on drop.
- **NodeWrangler Socket Aliases**: `MixShader` maps `Fac -> 0`, `Shader_1 -> 1`, `Shader_2 -> 2`; `AddShader` maps `Shader_1 -> 0`, `Shader_2 -> 1`.

## Multi-Format Export Pipeline

`scene_export` supports five targets:

| Format | Backend | Atomicity & Validation | Degraded-Mode Behavior |
| :--- | :--- | :--- | :--- |
| `glb` | `formax-prim` (via `formax-mcp`) | Combines Layer A meshes into binary glTF 2.0 | `exit_code: 3` (`isError: true`) if Tier-2 features flattened or `tier2_bpy` geometry omitted |
| `obj` | `formax-export` | Validates indices/normals/finiteness; temp file + rename | Same as `glb` |
| `stl` | `formax-export` | Binary STL; validates meshes; temp file + rename | Same as `glb` |
| `ply` | `formax-export` | Deterministic PLY; validates meshes; temp file + rename | Same as `glb` |
| `blend` | `workers/blender_worker.py` | `bpy.ops.wm.save_as_mainfile` (`blender`) or `BLENDER-v503` manifest (`mock`) | Lossless (`exit_code: 0`); fails (`exit_code: 1`) in `noop` mode |

Tier-2 features tracked for export degradation and oracle deferral (`TIER2_UNSUPPORTED_FEATURES`): `MixShader`, `AddShader`, `LightLinking`, `ShaderNodeAttribute`, `Volume`, `3DGS`, `HairCurves`.

## Visual Regression Oracle & Profiler

- **Read-Only Rendering (`formax-jolteon`)**: `scene_render` takes `&SceneStore` (guaranteed non-mutating) and renders `single` (default `512x512`), `contact_6up`, or `hero_crops` views using `SoftwareEvalBackend`. `evaluate_oracle` computes `FrameMetrics` (`cam_clear`, `frame_ok`, `crop_margin_pct`, `clip_count`, `vis_ok`, `var_ok`, `exp_ok`, `mean_luma`, `furnace_ok`, `noise_ok`, `noise_level`) and defers unsupported Tier-2 features into `advisory`.
- **Canonical Regression Suite (`formax-bench --regression`)**: Renders 5 canonical `128x128` scenes (`tower_plaza`, `arch_corridor`, `stacked_monolith`, `overlap_clip_canary`, `tier2_shader_mix`) and verifies deterministic FNV-1a 64-bit hashes, self-PSNR / sky MAE, perturbation detection, and expected oracle outcomes.
- **Latency Profiling (`formax-bench --profile`)**: Enforces p95 microsecond budgets across `prim_eval_pipe` (`25,000 us`), `ir_apply_batch` (`25,000 us`), `jolteon_render_single` (`150,000 us`), `jolteon_contact_6up` (`2,000,000 us`), and `ipc_worker_roundtrip` (`100,000 us`).

## LOC & Zero-GPL Constraints

Enforced on every CI run by [scripts/ci_gate.py](../scripts/ci_gate.py):

- **Production LOC Budgets (Gate 1)**: Non-blank, non-comment, non-`#[cfg(test)]` Rust LOC is capped per crate (`850 / 350 / 1050 / 850 / 650 / 550 / 600`) with a Rust workspace total cap of **4,900 LOC**, `workers/blender_worker.py` capped at **650 LOC**, and a `v0.1.0` overall cap of **8,000 LOC**.
- **Zero-GPL Dependency Tree (Gate 2)**: Parses `cargo metadata --format-version 1` across the full resolved dependency graph and fails on any `GPL`, `LGPL`, `AGPL`, empty, or unknown license. Blender (`bpy`) is strictly isolated out-of-process over stdio IPC and never linked into any Rust binary.

See also: [README](../README.md) · [MCP Operator Guide](MCP_GUIDE.md) · [Release Checklist](RELEASE_CHECKLIST.md) · [Changelog](../CHANGELOG.md)
