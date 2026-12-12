# FormaX

FormaX is a compact, deterministic, zero-GPL Rust workspace for structured scene representation, primitive generation, software rasterization, and Model Context Protocol (MCP) tool serving.

## Architecture (Week 1 — Implemented)

The Week 1 (`v0.1.0`) workspace consists of four Rust crates with strict production LOC budgets:

| Crate | Path | LOC Cap | Role |
| :--- | :--- | ---: | :--- |
| `formax-ir` | `crates/formax-ir` | 850 | Intermediate representation (IR) types, serialization, and validation |
| `formax-prim` | `crates/formax-prim` | 350 | Core geometric primitives and mesh/shape builders |
| `formax-jolteon` | `crates/formax-jolteon` | 1050 | Deterministic CPU renderer and PNG output |
| `formax-mcp` | `crates/formax-mcp` | 750 | MCP server CLI, tool schema dump, token cost checks, and Gemini schema compatibility checks |

Total Week 1 production LOC cap: **3,000** (`v0.1.0` overall cap: **8,000**).

## Roadmap (Week 2–4 — Planned)

The following capabilities are **not** yet implemented in Week 1 and are planned for Weeks 2–4:

- **Week 2**: Extended material/lighting models, richer scene graph operations, and expanded MCP tool workflows.
- **Week 3**: Additional export targets, performance profiling, and broader visual regression benchmarks.
- **Week 4**: Hardening, documentation polish, and `v0.1.0` release packaging.

## Quickstart

Prerequisites: Rust stable toolchain and Python 3 (stdlib only).

```bash
# Run all workspace unit and integration tests
cargo test --workspace

# Run all 5 Week 1 RFC v4.0 CI gates
python3 scripts/ci_gate.py

# Optional: run LOC, license, and test gates without building/running formax-mcp
python3 scripts/ci_gate.py --skip-mcp-bin
```

## CI Gates (`scripts/ci_gate.py`)

`scripts/ci_gate.py` enforces all five Week 1 RFC v4.0 gates using Python 3 stdlib only:

1. **Per-Crate Production LOC Budget**: Counts non-blank, non-comment, non-`#[cfg(test)]` Rust LOC under `crates/<crate>/src/**/*.rs` against per-crate caps (`850 / 350 / 1050 / 750`), Week 1 total (`<= 3000`), and `v0.1.0` overall cap (`<= 8000`).
2. **Zero-GPL Dependency Tree Blocker**: Inspects `cargo metadata --format-version 1` and fails if any resolved package carries `GPL`, `LGPL`, `AGPL`, or an empty/unknown license.
3. **MCP Tool Token Cost**: Runs `formax-mcp --dump-tools` and `--measure-tool-cost`, asserting `max(regex_tokens, ceil(len(json) / 4)) <= 650`.
4. **Gemini Schema Compat & Byte-Determinism**: Runs `formax-mcp --schema-compat gemini` and asserts identical SHA-256 hashes across repeated `formax-mcp --dump-tools` invocations.
5. **Workspace Tests**: Runs `cargo test --workspace`.

## License

Dual-licensed under either:

- MIT License ([LICENSE-MIT](LICENSE-MIT))
- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))

at your option.
