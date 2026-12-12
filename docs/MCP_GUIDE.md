# FormaX MCP Operator Guide (`formax-mcp`)

`formax-mcp` is a JSON-RPC 2.0 Model Context Protocol (MCP) server over newline-delimited stdio (`protocolVersion: "2024-11-05"`). It exposes 4 tools and 1 Markdown guide resource (`formax://guide/ir`) while staying under the 650-token Gemini tool-schema budget.

## CLI Flags

```bash
# Run the interactive JSON-RPC 2.0 MCP server on stdin/stdout
formax-mcp

# Print the byte-deterministic JSON array of the 4 tool schemas
formax-mcp --dump-tools

# Validate Gemini schema compatibility (4 tools, no $schema/oneOf/anyOf/allOf/additionalProperties,
# object items on every array, deterministic output); exits 0 on pass, 1 on fail
formax-mcp --schema-compat gemini

# Measure tool-list token cost against the 650-token budget; exits 0 on pass, 1 on fail
formax-mcp --measure-tool-cost
```

## Environment Variables

`McpServer::from_env()` configures the Tier-2 backend at startup:

| Variable | Default | Description |
| :--- | :--- | :--- |
| `FORMAX_WORKER_MODE` | `noop` | Tier-2 execution mode: `noop` (in-process no-op; `.blend` export disabled), `mock` (pure-Python `workers/blender_worker.py --stdio --mock`), or `blender` (headless Blender 5.3+ `--background --factory-startup --python-exit-code 1 --python <script> -- --stdio`). Any other value fails startup. |
| `FORMAX_IPC_TIMEOUT_MS` | `30000` | Per-request IPC timeout in milliseconds for `mock` and `blender` modes. |
| `FORMAX_WORKER_SCRIPT` | `workers/blender_worker.py` | Path to the Python Tier-2 worker script. |
| `FORMAX_PYTHON_BIN` | `python3` (Unix) / `python` (Windows) | Python executable used when `FORMAX_WORKER_MODE=mock`. |
| `FORMAX_BLENDER_BIN` | `blender` | Blender 5.3+ executable used when `FORMAX_WORKER_MODE=blender`. |

## Supported JSON-RPC Methods & Resources

- **Methods**: `initialize`, `ping`, `notifications/initialized`, `tools/list`, `tools/call`, `resources/list`, `resources/read`.
- **Resource**: `formax://guide/ir` (`FormaX Hybrid IR & NodeWrangler Guide`, `text/markdown`), also accessible via `scene_inspect` with `{"mode": "schema"}`.
- **JSON-RPC error codes**: `-32700` (parse error), `-32601` (method not found), `-32602` (invalid params, e.g. missing `params.name` or unknown resource URI).

## MCP Tools & Parameters

### 1. `scene_apply`
Apply an atomic Layer A / Layer B scene transaction with 2PC rollback and optional G0 geometry gating.

| Parameter | Type | Required | Description |
| :--- | :--- | :---: | :--- |
| `tx_id` | `string` | Yes | Unique transaction identifier used for 2PC checkpointing and commit/rollback. |
| `ops` | `array<object>` | Yes | Ordered list of scene ops (`{"layer": "A", "handle": "...", "pipe": "..."}` or `{"layer": "B", "handle": "...", "op": "..."}`). |
| `state_layer` | `string` | No | Target state layer defined in the scene manifest (empty string for default). |
| `gate` | `object` | No | Gate options (e.g. `{"run_g0": true}`). |

- Returns `isError: false` when `status == "committed"` and `rolled_back == false`; otherwise returns `isError: true` with rollback details.

### 2. `scene_inspect`
Read-only inspection of the current scene or IR guide.

| Parameter | Type | Required | Description |
| :--- | :--- | :---: | :--- |
| `mode` | `string` | No | One of `"summary"`, `"full"`, or `"schema"` (returns the `formax://guide/ir` Markdown guide). |
| `state_layer` | `string` | No | Filter inspection to a specific state layer. |
| `summary_only` | `boolean` | No | Emit compact summary fields only. |
| `top_k` | `integer` | No | Limit returned objects to the top `k` entries. |

### 3. `scene_render`
Strictly read-only software render via `formax-jolteon` and visual oracle evaluation (never mutates or rolls back IR).

| Parameter | Type | Required | Description |
| :--- | :--- | :---: | :--- |
| `mode` | `string` | No | `"single"` (default), `"contact_6up"`, or `"hero_crops"`. |
| `focus_handles` | `array<string>` | Conditional | Object handles to frame; required and non-empty when `mode == "hero_crops"`. |
| `check_anchors` | `boolean` | No | Include regression anchor check flag in response metadata (default `false`). |
| `include_image_content` | `boolean` | No | When `true` (default), appends a Base64 `image/png` content block alongside the JSON text block. |
| `output_dir` | `string` | No | Directory for rendered PNGs (defaults to `<temp_dir>/formax-mcp-renders`). |

- Also accepts optional `width` and `height` integers (default `512`x`512`).
- Response text JSON includes `mode`, `image_path`, `width`, `height`, `render_ms`, `hero_crops_ms`, `oracle`, `oracle_compact`, `tier2_features`, `check_anchors`, `anchor_count`, and `handles`.

### 4. `scene_export`
Export the current scene to a 3D file.

| Parameter | Type | Required | Description |
| :--- | :--- | :---: | :--- |
| `output_path` | `string` | Yes | Destination file path (parent directories are created automatically). |
| `format` | `string` | No | One of `"glb"` (default), `"blend"`, `"obj"`, `"stl"`, or `"ply"`. |

## Response & Degraded-Mode (`exit_code: 3`) Contracts

`scene_export` returns a structured JSON object inside `content[0].text` and sets `isError` according to the export outcome:

| `status` | `exit_code` | `isError` | Meaning |
| :--- | ---: | :---: | :--- |
| `"pass"` | `0` | `false` | Lossless export succeeded (`bytes_written`, `mesh_count`, `vertex_count`, `triangle_count` for mesh targets; `bytes_written` for `blend`). |
| `"fail"` | `1` | `true` | Validation, I/O, unsupported format, or worker error (e.g. `blend` export attempted under `FORMAX_WORKER_MODE=noop`). |
| `"degraded"` | `3` | `true` | Mesh file was written to `output_path`, **but** Tier-2-only features (`MixShader`, `AddShader`, `LightLinking`, `ShaderNodeAttribute`, `Volume`, `3DGS`, `HairCurves`) were flattened (`<feature>_flattened_for_<fmt>_export`) or `tier2_bpy`-only objects without a Layer A pipe were omitted (`tier2_bpy_geometry_omitted_in_<fmt>`). Exact causes are listed in `degraded_reasons`. |

## Example JSON-RPC Tool Calls

Send one compact JSON-RPC object per line on stdin (`FORMAX_WORKER_MODE=mock formax-mcp`):

### Initialize
```json
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}
```

### Apply a Layer A Scene Batch (`scene_apply`)
```json
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"scene_apply","arguments":{"tx_id":"tx_001","ops":[{"layer":"A","handle":"plinth","pipe":"box(2.0,2.0,0.2)|translate(0,0,0.1)"},{"layer":"A","handle":"pillar","pipe":"cyl(0.35,1.6,16)|translate(0,0,1.0)"}]}}}
```

### Render & Evaluate Oracle (`scene_render`)
```json
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"scene_render","arguments":{"mode":"single","include_image_content":false,"output_dir":"/tmp/formax-renders"}}}
```

### Export to OBJ or `.blend` (`scene_export`)
```json
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"scene_export","arguments":{"format":"obj","output_path":"/tmp/formax-renders/scene.obj"}}}
```

```json
{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"scene_export","arguments":{"format":"blend","output_path":"/tmp/formax-renders/scene.blend"}}}
```

See also: [README](../README.md) · [Architecture](ARCHITECTURE.md) · [Release Checklist](RELEASE_CHECKLIST.md) · [Changelog](../CHANGELOG.md)
