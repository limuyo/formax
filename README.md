# FormaX

FormaX is a compact, deterministic, zero-GPL Rust workspace and headless Blender 5.3+ Tier-2 worker for structured scene representation, primitive generation, software rasterization, and Model Context Protocol (MCP) tool serving.

## Architecture (Weeks 1–2 — Implemented)

The `v0.1.0` workspace consists of five Rust crates and a dual-mode Python Tier-2 worker, all governed by strict production LOC budgets:

| Component | Path | LOC Cap | Role |
| :--- | :--- | ---: | :--- |
| `formax-ir` | `crates/formax-ir` | 850 | Intermediate representation (IR) types, 2PC `SceneStore`, serialization, and validation |
| `formax-prim` | `crates/formax-prim` | 350 | Core geometric primitives and mesh/shape builders |
| `formax-jolteon` | `crates/formax-jolteon` | 1050 | Deterministic CPU renderer and PNG output |
| `formax-mcp` | `crates/formax-mcp` | 850 | MCP server CLI, tool schema dump, token cost checks, Gemini compat, and Tier-2 worker integration |
| `formax-ipc` | `crates/formax-ipc` | 650 | Persistent NUL-delimited JSON IPC transport (`formax-ipc-v1`), hybrid inline/staged GLB transfer, and `BlenderTier2Executor` |
| `blender_worker.py` | `workers/blender_worker.py` | 650 | Dual-mode headless Blender 5.3+ (`bpy`) / deterministic `--mock` Tier-2 worker with fd-level stdout isolation, G0 checks, and `.blend` export |

Week 1–2 Rust production LOC cap: **3,750** (`v0.1.0` overall cap: **8,000**).

### Worker Modes & `.blend` Export

`formax-mcp` and `formax-ipc` communicate with `workers/blender_worker.py` over a persistent resident process (`formax-ipc-v1`, NUL-delimited JSON on binary stdio):

- **`FORMAX_WORKER_MODE=mock`** (default in CI): Runs `workers/blender_worker.py --stdio --mock` using pure Python 3 stdlib, mirroring Blender 5.3+ 2PC rollback, G0 geometry checks (`unapplied_scale`, `non_manifold`, `inverted_normals`, `zero_area_faces`), shader feature detection, and `.blend` export (`BLENDER-v503` manifest header).
- **`FORMAX_WORKER_MODE=blender`**: Launches headless Blender 5.3+ (`--background --factory-startup --python workers/blender_worker.py -- --stdio`) with fd-level stdout isolation and native `bpy.ops.wm.save_as_mainfile` `.blend` export.

## Roadmap (Weeks 3–4 — Planned)

- **Week 3**: Additional export targets, performance profiling, and broader visual regression benchmarks.
- **Week 4**: Hardening, documentation polish, and `v0.1.0` release packaging.

## Quickstart

Prerequisites: Rust stable toolchain and Python 3 (stdlib only).

```bash
# Run all workspace unit and integration tests (including Rust<->Python E2E)
cargo test --workspace

# Run all 6 Week 1-2 RFC v4.0 CI gates
python3 scripts/ci_gate.py

# Optional: run Gates 1, 2, 5, and 6 without building/running formax-mcp
python3 scripts/ci_gate.py --skip-mcp-bin

# Verify the Python Tier-2 worker directly
python3 workers/blender_worker.py --self-check
```

## CI Gates (`scripts/ci_gate.py`)

`scripts/ci_gate.py` enforces all six RFC v4.0 gates using Python 3 stdlib only:

1. **Per-Crate & Worker LOC Budget**: Counts non-blank, non-comment, non-`#[cfg(test)]` Rust LOC (`850 / 350 / 1050 / 850 / 650`, Rust total `<= 3750`), `workers/blender_worker.py` (`<= 650`), and `v0.1.0` overall cap (`<= 8000`).
2. **Zero-GPL Dependency Tree Blocker**: Inspects `cargo metadata --format-version 1` and fails if any resolved package carries `GPL`, `LGPL`, `AGPL`, or an empty/unknown license.
3. **MCP Tool Token Cost**: Runs `formax-mcp --dump-tools` and `--measure-tool-cost`, asserting `max(regex_tokens, ceil(len(json) / 4)) <= 650`.
4. **Gemini Schema Compat & Byte-Determinism**: Runs `formax-mcp --schema-compat gemini` and asserts identical SHA-256 hashes across repeated `formax-mcp --dump-tools` invocations.
5. **Workspace Format, Unused Deps, Clippy & Tests**: Runs `cargo fmt --all -- --check`, `RUSTFLAGS="-D warnings -D unused-crate-dependencies" cargo check --workspace --all-targets`, `cargo clippy --workspace --all-targets -- -D warnings`, and `RUSTFLAGS="-D warnings" cargo test --workspace` with zero warnings allowed.
6. **Week 2 Blender Worker & Self-Check**: Runs `workers/blender_worker.py --self-check` (validating `ok == True` and `protocol == "formax-ipc-v1"`) and `python -m unittest discover -s workers -p test_*.py -v`.

## License

Dual-licensed under either:

- MIT License ([LICENSE-MIT](LICENSE-MIT))
- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))

at your option.
