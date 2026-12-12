# FormaX

Zero-GPL Rust 3D scene engine (`crates/*`) + out-of-process Blender 5.3+ Tier-2 worker (`workers/blender_worker.py`). MIT OR Apache-2.0.

## Rules (not inferable from code alone)
- Keep `bpy` strictly out-of-process; never add GPL crates.
- In `workers/blender_worker.py`, keep `isolate_protocol_stdout()` before `bpy` import (Blender C stdout breaks NUL-framed IPC).
- `scripts/ci_gate.py` is the single source of truth for LOC budgets, leaf-crate isolation, MCP token/Gemini schema, clippy/tests, worker contracts, benchmarks, and packaging.

## Commands
- `python3 scripts/ci_gate.py`
- `cargo test --workspace`
- `cargo run -q -p formax-mcp -- --dump-tools`
- `python3 workers/blender_worker.py --self-check`
