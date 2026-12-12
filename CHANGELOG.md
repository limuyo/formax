# Changelog

All notable changes to FormaX are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - 2026-12-13

Initial open-source release of FormaX (RFC v4.0 Weeks 1–4): a compact, deterministic, zero-GPL Rust workspace and headless Blender 5.3+ Tier-2 worker for structured 3D scene representation, primitive generation, CPU rasterization, multi-format export, visual regression benchmarking, and MCP tool serving.

### Added

#### Week 1 — Hybrid IR, Primitives, Jolteon CPU Renderer & MCP Server
- **`formax-ir`**: Hybrid Layer A (`tier1_forma`) / Layer B (`tier2_bpy`) intermediate representation, atomic two-phase commit (2PC) `SceneStore` with rollback on error or G0 gate failure, irreversible A→B handle promotion, `manifest.json` schema (`schema_version`, `material_cap` default 60, `lavapipe_safe`, `collections`, `states`, `regression_anchors`), and `scene_inspect` (`summary`, `full`, `schema`).
- **`formax-prim`**: Pipe DSL parser and deterministic mesh builders (`box`, `cube`, `cyl`, `sphere`, `cone`, `plane` with `bevel`, `translate`, `scale`, `rotate`) plus binary glTF 2.0 (`.glb`) serialization.
- **`formax-jolteon`**: Deterministic CPU software renderer (`single`, `contact_6up`, `hero_crops`), PNG encoding, visual oracle metrics (`FrameMetrics`, clip/framing/exposure/variance/noise checks), Tier-2 unsupported-feature advisory deferral, and regression anchor metrics (PSNR / sky MAE).
- **`formax-mcp`**: JSON-RPC 2.0 stdio MCP server (`protocolVersion: "2024-11-05"`) exposing 4 tools (`scene_apply`, `scene_inspect`, `scene_render`, `scene_export`) and the `formax://guide/ir` Markdown resource, with `--dump-tools`, `--schema-compat gemini`, and `--measure-tool-cost` (budget `<= 650` tokens).

#### Week 2 — Persistent IPC & Blender 5.3+ Tier-2 Worker
- **`formax-ipc`**: Persistent resident process transport (`formax-ipc-v1`) using NUL-delimited (`\x00`) JSON frames, hybrid inline Base64 (`<= 64 KiB`) / staged temp-file GLB transfer with RAII cleanup, and `BlenderTier2Executor`.
- **`workers/blender_worker.py`**: Dual-mode headless Blender 5.3+ (`bpy`/`bmesh`) and pure-Python `--mock` Tier-2 worker with fd-level stdout isolation (`os.dup(1)` + `os.dup2(2, 1)`), 2PC checkpoint/rollback, G0 geometry checks (`unapplied_scale`, `non_manifold`, `inverted_normals`, `zero_area_faces`, `missing_handle`), NodeWrangler socket aliases (`MixShader`, `AddShader`), shader feature detection, `.blend` export, and `--self-check`.
- **`formax-mcp` Tier-2 integration**: Environment-driven worker configuration (`FORMAX_WORKER_MODE=noop|mock|blender`, `FORMAX_IPC_TIMEOUT_MS`, `FORMAX_WORKER_SCRIPT`, `FORMAX_PYTHON_BIN`, `FORMAX_BLENDER_BIN`) and `.blend` export wiring.

#### Week 3 — Multi-Format Exporters & Visual Regression / Perf Profiler
- **`formax-export`**: Deterministic, atomic-write (temp file + rename) 3D mesh exporters for Wavefront OBJ (`obj`), binary STL (`stl`), and PLY (`ply`) with mesh validation (triangle index multiples, bounds, finite coordinates/normals).
- **`scene_export` multi-format & degraded-mode contract**: Unified `glb`, `blend`, `obj`, `stl`, and `ply` export returning `exit_code: 0` (`pass`), `exit_code: 1` (`fail`), or `exit_code: 3` (`degraded`, `isError: true`) when Tier-2-only features are flattened or `tier2_bpy` geometry is omitted in non-`.blend` targets.
- **`formax-bench`**: Deterministic profiling and visual regression CLI (`--profile`, `--regression`, `--all`, `--iters`, `--worker-script`) with p50/p95/p99 latency budgets (`prim_eval_pipe`, `ir_apply_batch`, `jolteon_render_single`, `jolteon_contact_6up`, `ipc_worker_roundtrip`) and 5 canonical scenes (`tower_plaza`, `arch_corridor`, `stacked_monolith`, `overlap_clip_canary`, `tier2_shader_mix`).

#### Week 4 — Hardening, Documentation, 8-Gate CI & Release Packaging
- **Hardening tests**: Expanded edge-case, error-path, IPC, export, and end-to-end verification coverage across the workspace.
- **8-gate CI runner (`scripts/ci_gate.py`)**: Added Gate 8 (Release Packaging & Checksums) alongside Gates 1–7 (LOC budgets, Zero-GPL license blocker, MCP token cost `<= 650`, Gemini schema compat & byte-determinism, fmt/unused-deps/clippy/tests with zero warnings, Python worker self-check & unittest, and `formax-bench` visual regression & perf budgets).
- **Reproducible release packaging (`scripts/release_package.py`)**: Automated release bundle builder (`--profile release --out-dir dist`), SHA-256 manifest generation (`SHA256SUMS.txt`), and bundle verification (`--verify-bundle`).
- **Release documentation**: Added [Architecture](docs/ARCHITECTURE.md), [MCP Operator Guide](docs/MCP_GUIDE.md), [Release Checklist](docs/RELEASE_CHECKLIST.md), and updated [README](README.md).
