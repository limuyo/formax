# FormaX

FormaX is a compact, deterministic, zero-GPL Rust workspace and headless Blender 5.3+ Tier-2 worker for structured scene representation, primitive generation, software rasterization, multi-format 3D export, visual regression benchmarking, and Model Context Protocol (MCP) tool serving.

**Documentation:** [Architecture](docs/ARCHITECTURE.md) · [MCP Operator Guide](docs/MCP_GUIDE.md) · [Release Checklist](docs/RELEASE_CHECKLIST.md) · [Changelog](CHANGELOG.md)

## Architecture (Weeks 1–4 — Implemented (`v0.1.0`))

The `v0.1.0` workspace consists of seven Rust crates and a dual-mode Python Tier-2 worker, all governed by strict production LOC budgets:

| Component | Path | LOC Cap | Role |
| :--- | :--- | ---: | :--- |
| `formax-ir` | `crates/formax-ir` | 850 | Intermediate representation (IR) types, 2PC `SceneStore`, serialization, and validation |
| `formax-prim` | `crates/formax-prim` | 350 | Core geometric primitives, Pipe DSL, and binary `.glb` writer |
| `formax-jolteon` | `crates/formax-jolteon` | 1050 | Deterministic CPU renderer, PNG output, and visual regression oracle metrics |
| `formax-mcp` | `crates/formax-mcp` | 850 | MCP server CLI, tool schema dump, token cost checks, Gemini compat, export & Tier-2 worker integration |
| `formax-ipc` | `crates/formax-ipc` | 650 | Persistent NUL-delimited JSON IPC transport (`formax-ipc-v1`), hybrid inline/staged GLB transfer, and `BlenderTier2Executor` |
| `formax-export` | `crates/formax-export` | 550 | Multi-format 3D mesh & scene exporters (`obj`, `stl`, `ply`) with deterministic atomic output |
| `formax-bench` | `crates/formax-bench` | 600 | Performance profiling suite (p50/p95/p99 latency budgets) and 5-scene canonical visual regression runner |
| `blender_worker.py` | `workers/blender_worker.py` | 650 | Dual-mode headless Blender 5.3+ (`bpy`) / deterministic `--mock` Tier-2 worker with fd-level stdout isolation, G0 checks, and `.blend` export |

Rust production LOC cap: **4,900** (`v0.1.0` overall cap including worker: **8,000**). See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for dependency boundaries, 2PC rollback semantics, and IPC framing details.

### Worker Modes & Export Targets (`glb`, `blend`, `obj`, `stl`, `ply`)

`formax-mcp` and `formax-ipc` communicate with `workers/blender_worker.py` over a persistent resident process (`formax-ipc-v1`, NUL-delimited JSON on binary stdio):

- **`FORMAX_WORKER_MODE=noop`** (default when unset): Runs Layer A and software rendering in-process with a no-op Tier-2 executor (`.blend` export disabled).
- **`FORMAX_WORKER_MODE=mock`**: Runs `workers/blender_worker.py --stdio --mock` using pure Python 3 stdlib, mirroring Blender 5.3+ 2PC rollback, G0 geometry checks (`unapplied_scale`, `non_manifold`, `inverted_normals`, `zero_area_faces`, `missing_handle`), shader feature detection, and `.blend` export (`BLENDER-v503` manifest header).
- **`FORMAX_WORKER_MODE=blender`**: Launches headless Blender 5.3+ (`--background --factory-startup --python-exit-code 1 --python workers/blender_worker.py -- --stdio`) with fd-level stdout isolation and native `bpy.ops.wm.save_as_mainfile` `.blend` export.

Supported `v0.1.0` export targets:

- **`glb`**: Binary glTF 2.0 scene/mesh container (`formax-prim` via `formax-mcp`).
- **`blend`**: Native Blender 5.3+ scene file via `workers/blender_worker.py` (`bpy.ops.wm.save_as_mainfile` in `blender` mode, deterministic `BLENDER-v503` manifest header in `mock` mode).
- **`obj`**: Wavefront OBJ mesh export (`formax-export`).
- **`stl`**: Binary STL triangle mesh export (`formax-export`).
- **`ply`**: Polygon File Format (PLY) mesh export (`formax-export`).

Non-`.blend` exports emit `status: "degraded"` (`exit_code: 3`, `isError: true`) with `degraded_reasons` whenever Tier-2-only shader/lighting features are flattened or `tier2_bpy` geometry is omitted. See [docs/MCP_GUIDE.md](docs/MCP_GUIDE.md) for full tool schemas, env vars, and JSON-RPC examples.

### Benchmarks & Visual Regression (`formax-bench`)

`formax-bench` runs deterministic performance profiling and canonical 5-scene visual regression checks, emitting structured JSON to stdout:

```bash
# Run latency profiling benchmarks (default --iters 15)
cargo run --quiet -p formax-bench -- --profile --iters 15 --worker-script workers/blender_worker.py

# Run canonical 5-scene visual regression suite (determinism, PSNR/sky MAE, perturbation & oracle checks)
cargo run --quiet -p formax-bench -- --regression

# Run both performance profiling and visual regression together (used by CI Gate 7)
cargo run --quiet -p formax-bench -- --all --iters 15 --worker-script workers/blender_worker.py
```

## Quickstart

Prerequisites: Rust stable toolchain and Python 3 (stdlib only).

```bash
# Run all workspace unit and integration tests (including Rust<->Python E2E)
cargo test --workspace

# Run all 8 RFC v4.0 CI gates (Gates 1-8)
python3 scripts/ci_gate.py

# Optional: skip building/running formax-mcp (Gates 3-4) or formax-bench (Gate 7)
python3 scripts/ci_gate.py --skip-mcp-bin --skip-bench-bin

# Verify the Python Tier-2 worker directly
python3 workers/blender_worker.py --self-check

# Build and verify the reproducible v0.1.0 release bundle
python3 scripts/release_package.py --profile release --out-dir dist
python3 scripts/release_package.py --verify-bundle dist/formax-v0.1.0-<os>-<arch>
```

See [docs/RELEASE_CHECKLIST.md](docs/RELEASE_CHECKLIST.md) for the complete `v0.1.0` release and tagging runbook.

## CI Gates (`scripts/ci_gate.py`)

`scripts/ci_gate.py` enforces all eight RFC v4.0 `v0.1.0` release gates using Python 3 stdlib only:

1. **Per-Crate & Worker LOC Budget**: Counts non-blank, non-comment, non-`#[cfg(test)]` Rust LOC (`850 / 350 / 1050 / 850 / 650 / 550 / 600`, Rust total `<= 4900`), `workers/blender_worker.py` (`<= 650`), and `v0.1.0` overall cap (`<= 8000`).
2. **Zero-GPL Dependency Tree Blocker**: Inspects `cargo metadata --format-version 1` and fails if any resolved package carries `GPL`, `LGPL`, `AGPL`, or an empty/unknown license.
3. **MCP Tool Token Cost**: Runs `formax-mcp --dump-tools` and `--measure-tool-cost`, asserting `max(regex_tokens, ceil(len(json) / 4)) <= 650`.
4. **Gemini Schema Compat & Byte-Determinism**: Runs `formax-mcp --schema-compat gemini` and asserts identical SHA-256 hashes across repeated `formax-mcp --dump-tools` invocations.
5. **Workspace Format, Unused Deps, Clippy & Tests**: Runs `cargo fmt --all -- --check`, `RUSTFLAGS="-D warnings -D unused-crate-dependencies" cargo check --workspace --all-targets`, `cargo clippy --workspace --all-targets -- -D warnings`, and `RUSTFLAGS="-D warnings" cargo test --workspace` with zero warnings allowed.
6. **Week 2 Blender Worker & Self-Check**: Runs `workers/blender_worker.py --self-check` (validating `ok == True` and `protocol == "formax-ipc-v1"`) and `python -m unittest discover -s workers -p test_*.py -v`.
7. **Week 3 Visual Regression & Perf Profile**: Builds and runs `formax-bench --all --iters 15 --worker-script workers/blender_worker.py`, parsing JSON stdout to assert exit code `0`, `pass == true`, `regression.pass == true` with `passed_scenes == total_scenes >= 5`, and `profile.pass == true` across all p95 latency budgets.
8. **Release Packaging & Checksums**: Runs `scripts/release_package.py` to build and verify the `v0.1.0` release bundle and `SHA256SUMS.txt` integrity checks.

## License

Dual-licensed under either:

- MIT License ([LICENSE-MIT](LICENSE-MIT))
- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))

at your option.
