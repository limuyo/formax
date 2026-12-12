# FormaX `v0.1.0` Release Checklist

Concrete runbook for validating, packaging, verifying, and tagging the FormaX `v0.1.0` release.

## Prerequisites

- Rust stable toolchain (`rustc`, `cargo`, `rustfmt`, `clippy`)
- Python 3 (stdlib only; no third-party packages required)
- Clean Git working tree on `main`
- Version `0.1.0` confirmed in root `Cargo.toml` (`[workspace.package]`) and [CHANGELOG.md](../CHANGELOG.md)

## 1. Run All 8 CI Gates

Execute the full RFC v4.0 gate runner from the repository root:

```bash
python3 scripts/ci_gate.py
```

Confirm exit code `0` and `PASS` across all 8 gates:

1. **Gate 1 — Per-Crate & Worker LOC Budget**: Each crate within its cap (`850 / 350 / 1050 / 850 / 650 / 550 / 600`), Rust total `<= 4,900`, `workers/blender_worker.py <= 650`, `v0.1.0` overall `<= 8,000`.
2. **Gate 2 — Zero-GPL Dependency Tree Blocker**: 0 GPL/LGPL/AGPL or unknown/empty licenses in `cargo metadata --format-version 1`.
3. **Gate 3 — MCP Tool Token Cost**: `formax-mcp --dump-tools` and `--measure-tool-cost` pass with `<= 650` tokens.
4. **Gate 4 — Gemini Schema Compat & Byte-Determinism**: `formax-mcp --schema-compat gemini` passes and repeated `--dump-tools` SHA-256 hashes match.
5. **Gate 5 — Workspace Format, Unused Deps, Clippy & Tests**: `cargo fmt --all -- --check`, `RUSTFLAGS="-D warnings -D unused-crate-dependencies" cargo check --workspace --all-targets`, `cargo clippy --workspace --all-targets -- -D warnings`, and `RUSTFLAGS="-D warnings" cargo test --workspace` pass with 0 warnings.
6. **Gate 6 — Blender Worker Self-Check & Unit Tests**: `python3 workers/blender_worker.py --self-check` (`ok == True`, `protocol == "formax-ipc-v1"`) and `python3 -m unittest discover -s workers -p test_*.py -v` pass.
7. **Gate 7 — Visual Regression & Perf Profile**: `formax-bench --all --iters 15 --worker-script workers/blender_worker.py` passes all `>= 5` canonical scenes and all p95 latency budgets.
8. **Gate 8 — Release Packaging & Checksums**: Release bundle builds cleanly and passes checksum verification.

## 2. Build the Release Package

Build optimized release binaries and assemble the versioned release bundle under `dist/`:

```bash
python3 scripts/release_package.py --profile release --out-dir dist
```

Confirm `dist/` contains the deterministic archive `dist/formax-v0.1.0-<os>-<arch>.tar.gz` and staged bundle directory `dist/formax-v0.1.0-<os>-<arch>/` with `manifest.json` and `SHA256SUMS.txt`.

## 3. Verify Bundle & Checksums

Verify the staged bundle both through the packager's built-in verifier and standard `sha256sum`:

```bash
# Built-in bundle integrity and checksum verification
python3 scripts/release_package.py --verify-bundle dist/formax-v0.1.0-<os>-<arch>

# Independent SHA-256 verification (Linux/macOS; on Windows PowerShell use Get-FileHash)
(cd dist/formax-v0.1.0-<os>-<arch> && sha256sum -c SHA256SUMS.txt)
```

Smoke-test the packaged `formax-mcp` and `formax-bench` binaries from the release output if targeting a fresh environment:

```bash
target/release/formax-mcp --schema-compat gemini
target/release/formax-mcp --measure-tool-cost
target/release/formax-bench --all --iters 15 --worker-script workers/blender_worker.py
```

## 4. Sync GitHub Actions CI Workflow

Keep the tracked workflow template in `scripts/github-ci.yml` synchronized with `.github/workflows/ci.yml`:

```bash
cp scripts/github-ci.yml .github/workflows/ci.yml
diff -u scripts/github-ci.yml .github/workflows/ci.yml
```

Confirm `diff` produces zero output before committing.

## 5. Final Git Hygiene & Tag `v0.1.0`

```bash
# Confirm no untracked build artifacts (e.g. dist/) or stray edits remain
git status

# Commit release preparation if needed, then create an annotated tag
git tag -a v0.1.0 -m "FormaX v0.1.0"

# Push branch and tag
git push origin main
git push origin v0.1.0
```

Attach the verified archive `dist/formax-v0.1.0-<os>-<arch>.tar.gz` and `dist/formax-v0.1.0-<os>-<arch>/SHA256SUMS.txt` to the GitHub Release for `v0.1.0`, copying the `0.1.0` entry from [CHANGELOG.md](../CHANGELOG.md) as the release notes.

See also: [README](../README.md) · [Architecture](ARCHITECTURE.md) · [MCP Operator Guide](MCP_GUIDE.md) · [Changelog](../CHANGELOG.md)
