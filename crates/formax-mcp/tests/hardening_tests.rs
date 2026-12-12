use formax_mcp::schema::{dump_tools_json, TOOL_TOKEN_BUDGET};
use formax_mcp::{McpServer, Tier2Backend};
use serde_json::{json, Value};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// RAII temp directory guard that always cleans up on drop, including during unwind.
struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(tag: &str) -> Self {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "formax_mcp_harden_{tag}_{}_{}",
            std::process::id(),
            seq
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn rpc(server: &mut McpServer, req: Value) -> Value {
    let raw = server
        .handle_line(&req.to_string())
        .expect("expected json-rpc response");
    serde_json::from_str(&raw).expect("valid json-rpc response")
}

fn mock_worker_server() -> McpServer {
    let py = if cfg!(windows) { "python" } else { "python3" };
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workers/blender_worker.py");
    let exec =
        formax_ipc::BlenderTier2Executor::for_mock_python(py, script, Duration::from_secs(15));
    McpServer::with_tier2(Tier2Backend::Blender(Box::new(exec)))
}

#[test]
fn malformed_jsonrpc_requests_and_unknown_tools() {
    let mut server = McpServer::new();

    // Empty / whitespace lines yield None.
    assert!(server.handle_line("").is_none());
    assert!(server.handle_line("   \t\r\n  ").is_none());

    // Malformed JSON frames return parse error (-32700) with null id.
    for bad_line in ["{broken", "not json at all", "[1, 2, 3]", "{\"id\": 1}"] {
        let raw = server
            .handle_line(bad_line)
            .expect("malformed line must produce JSON-RPC error");
        let resp: Value = serde_json::from_str(&raw).expect("valid error JSON");
        assert_eq!(resp["jsonrpc"], "2.0");
        assert_eq!(resp["id"], Value::Null);
        assert_eq!(resp["error"]["code"], -32700);
        assert!(resp["result"].is_null());
    }

    // Notifications without id produce no response.
    assert!(server
        .handle_line(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string())
        .is_none());
    assert!(server
        .handle_line(&json!({"jsonrpc": "2.0", "method": "notifications/progress"}).to_string())
        .is_none());

    // Unknown method returns -32601 preserving id.
    let unknown_method = rpc(
        &mut server,
        json!({"jsonrpc": "2.0", "id": "req-404", "method": "scene/nonexistent"}),
    );
    assert_eq!(unknown_method["id"], "req-404");
    assert_eq!(unknown_method["error"]["code"], -32601);

    // tools/call missing params.name returns -32602.
    let missing_name = rpc(
        &mut server,
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"arguments": {}}}),
    );
    assert_eq!(missing_name["error"]["code"], -32602);

    // tools/call with unknown tool name returns isError=true inside tool result envelope.
    let unknown_tool = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {"name": "scene_nuke_everything", "arguments": {}}
        }),
    );
    assert_eq!(unknown_tool["result"]["isError"], true);
    let txt = unknown_tool["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(txt.contains("unknown tool"));

    // resources/read with missing or unknown uri returns -32602.
    let missing_uri = rpc(
        &mut server,
        json!({"jsonrpc": "2.0", "id": 4, "method": "resources/read", "params": {}}),
    );
    assert_eq!(missing_uri["error"]["code"], -32602);

    // run_stdio survives malformed JSON interleaved with valid requests and notifications.
    let stream = format!(
        "\n{{bad_json\n{}\n{}\n{}\n",
        json!({"jsonrpc": "2.0", "id": 10, "method": "ping"}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 11, "method": "tools/list"}),
    );
    let mut out = Vec::new();
    server
        .run_stdio(Cursor::new(stream.as_bytes()), &mut out)
        .unwrap();
    let lines: Vec<Value> = std::str::from_utf8(&out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["error"]["code"], -32700);
    assert_eq!(lines[1]["id"], 10);
    assert_eq!(lines[1]["result"], json!({}));
    assert_eq!(lines[2]["id"], 11);
    assert_eq!(lines[2]["result"]["tools"].as_array().unwrap().len(), 4);
}

#[test]
fn invalid_export_formats_and_bad_tool_parameters() {
    let mut server = McpServer::new();
    let tmp = TempDirGuard::new("bad_params");

    // 1. Unsupported export formats -> status=fail, exit_code=1, isError=true.
    for (id, bad_fmt) in [(1, "fbx"), (2, "usd"), (3, "gltf"), (4, "")] {
        let resp = rpc(
            &mut server,
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": {
                    "name": "scene_export",
                    "arguments": {
                        "format": bad_fmt,
                        "output_path": tmp.path().join("bad.out").to_string_lossy()
                    }
                }
            }),
        );
        assert_eq!(resp["result"]["isError"], true);
        let body: Value =
            serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["status"], "fail");
        assert_eq!(body["exit_code"], 1);
    }

    // 2. Empty/whitespace output_path rejected for all formats including blend.
    for (idx, fmt) in ["glb", "obj", "stl", "ply", "blend"]
        .into_iter()
        .enumerate()
    {
        let resp = rpc(
            &mut server,
            json!({
                "jsonrpc": "2.0",
                "id": 10 + idx,
                "method": "tools/call",
                "params": {
                    "name": "scene_export",
                    "arguments": {"format": fmt, "output_path": "   "}
                }
            }),
        );
        assert_eq!(resp["result"]["isError"], true);
        let body: Value =
            serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["status"], "fail");
        assert_eq!(body["exit_code"], 1);
    }

    // 3. blend export on default Noop backend fails cleanly.
    let blend_noop = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "tools/call",
            "params": {
                "name": "scene_export",
                "arguments": {
                    "format": "blend",
                    "output_path": tmp.path().join("noop.blend").to_string_lossy()
                }
            }
        }),
    );
    assert_eq!(blend_noop["result"]["isError"], true);
    let blend_noop_body: Value =
        serde_json::from_str(blend_noop["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(blend_noop_body["status"], "fail");
    assert_eq!(blend_noop_body["exit_code"], 1);

    // 4. Malformed scene_export arguments type (numeric output_path).
    let bad_export_args = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "tools/call",
            "params": {
                "name": "scene_export",
                "arguments": {"format": "obj", "output_path": 12345}
            }
        }),
    );
    assert_eq!(bad_export_args["result"]["isError"], true);

    // 5. scene_apply with missing tx_id or invalid pipe params (NaN, Inf, zero scale) fails & preserves state.
    let missing_tx = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0",
            "id": 22,
            "method": "tools/call",
            "params": {"name": "scene_apply", "arguments": {"ops": []}}
        }),
    );
    assert_eq!(missing_tx["result"]["isError"], true);

    for (idx, bad_pipe) in [
        "box(NaN,1,1)",
        "box(1,inf,1)",
        "box(1,1,1) | scale(0)",
        "cyl(r=-1,h=1,seg=8)",
        "box(1,1,1) | translate(NaN,0,0)",
    ]
    .into_iter()
    .enumerate()
    {
        let resp = rpc(
            &mut server,
            json!({
                "jsonrpc": "2.0",
                "id": 30 + idx,
                "method": "tools/call",
                "params": {
                    "name": "scene_apply",
                    "arguments": {
                        "tx_id": format!("tx-bad-{idx}"),
                        "ops": [{"layer": "A", "handle": "bad_obj", "pipe": bad_pipe}]
                    }
                }
            }),
        );
        assert_eq!(
            resp["result"]["isError"], true,
            "pipe '{bad_pipe}' must fail"
        );
        let body: Value =
            serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["rolled_back"], true);
    }
    assert!(server.store().state().objects.is_empty());

    // 6. scene_render with unsupported mode and empty hero_crops focus_handles.
    let bad_render_mode = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0",
            "id": 40,
            "method": "tools/call",
            "params": {
                "name": "scene_render",
                "arguments": {
                    "mode": "pathtrace_ultra",
                    "output_dir": tmp.path().to_string_lossy()
                }
            }
        }),
    );
    assert_eq!(bad_render_mode["result"]["isError"], true);

    let empty_hero = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0",
            "id": 41,
            "method": "tools/call",
            "params": {
                "name": "scene_render",
                "arguments": {
                    "mode": "hero_crops",
                    "focus_handles": [],
                    "output_dir": tmp.path().to_string_lossy()
                }
            }
        }),
    );
    assert_eq!(empty_hero["result"]["isError"], true);
}

#[test]
fn multistep_stateful_edits_and_multiformat_export_envelopes_in_mock_mode() {
    let mut server = mock_worker_server();
    let tmp = TempDirGuard::new("multiformat_mock");

    // Step 1: Create initial Layer A scene with 3 primitives.
    let s1 = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "scene_apply",
                "arguments": {
                    "tx_id": "tx-m1",
                    "ops": [
                        {"layer": "A", "handle": "table", "pipe": "box(1.4,0.8,0.1) | translate(0,0,0.75)"},
                        {"layer": "A", "handle": "lamp", "pipe": "cyl(r=0.15,h=0.5,seg=16) | translate(0.3,0,1.05)"},
                        {"layer": "A", "handle": "temp_prop", "pipe": "sphere(r=0.2,seg=12)"}
                    ]
                }
            }
        }),
    );
    assert_eq!(s1["result"]["isError"], false);
    assert_eq!(server.store().state().objects.len(), 3);

    // Step 2: Update lamp, delete temp_prop, add stool in one atomic batch.
    let s2 = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "scene_apply",
                "arguments": {
                    "tx_id": "tx-m2",
                    "ops": [
                        {"layer": "A", "handle": "lamp", "pipe": "cyl(r=0.18,h=0.55,seg=16) | translate(0.3,0,1.08)"},
                        {"layer": "A", "handle": "temp_prop", "op": "delete"},
                        {"layer": "A", "handle": "stool", "pipe": "cube(0.45) | translate(-0.8,0,0.225)"}
                    ]
                }
            }
        }),
    );
    assert_eq!(s2["result"]["isError"], false);
    assert_eq!(server.store().state().objects.len(), 3);
    assert!(!server.store().state().objects.contains_key("temp_prop"));

    // Step 3: Clean multi-format export (glb, obj, stl, ply) with exact envelope verification.
    let mut ref_verts = None;
    let mut ref_tris = None;
    for (idx, fmt) in ["glb", "obj", "stl", "ply"].into_iter().enumerate() {
        let out_path = tmp.path().join(format!("clean.{fmt}"));
        let resp = rpc(
            &mut server,
            json!({
                "jsonrpc": "2.0",
                "id": 10 + idx,
                "method": "tools/call",
                "params": {
                    "name": "scene_export",
                    "arguments": {"format": fmt, "output_path": out_path.to_string_lossy()}
                }
            }),
        );
        assert_eq!(
            resp["result"]["isError"], false,
            "clean {fmt} failed: {resp}"
        );
        let body: Value =
            serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["status"], "pass");
        assert_eq!(body["exit_code"], 0);
        assert_eq!(body["format"], fmt);
        assert_eq!(body["mesh_count"], 3);
        assert_eq!(body["degraded_reasons"], json!([]));

        let v_cnt = body["vertex_count"].as_u64().unwrap();
        let t_cnt = body["triangle_count"].as_u64().unwrap();
        assert!(v_cnt > 0 && t_cnt > 0);
        match ref_verts {
            None => ref_verts = Some(v_cnt),
            Some(prev) => assert_eq!(v_cnt, prev, "vertex count mismatch on {fmt}"),
        }
        match ref_tris {
            None => ref_tris = Some(t_cnt),
            Some(prev) => assert_eq!(t_cnt, prev, "triangle count mismatch on {fmt}"),
        }

        let bytes = fs::read(&out_path).unwrap();
        assert_eq!(
            body["bytes_written"].as_u64().unwrap() as usize,
            bytes.len()
        );
        match fmt {
            "glb" => assert!(bytes.starts_with(b"glTF")),
            "obj" => assert!(bytes.starts_with(b"# FormaX OBJ export\n")),
            "stl" => {
                assert!(bytes.starts_with(b"FormaX Binary STL v0.1.0"));
                assert_eq!(bytes.len(), 84 + 50 * t_cnt as usize);
            }
            "ply" => assert!(bytes.starts_with(b"ply\nformat ascii 1.0\n")),
            _ => unreachable!(),
        }
    }

    // Step 4: Promote lamp with MixShader + add pure Layer B detail -> export blend passes!
    let s4 = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "tools/call",
            "params": {
                "name": "scene_apply",
                "arguments": {
                    "tx_id": "tx-m3",
                    "ops": [
                        {
                            "layer": "B",
                            "handle": "lamp",
                            "op": "shader_graph",
                            "nodes": [{"id": "m", "type": "MixShader", "inputs": {"Fac": 0.4}}],
                            "output": "m"
                        },
                        {
                            "layer": "B",
                            "handle": "curtain_bpy",
                            "op": "create"
                        }
                    ]
                }
            }
        }),
    );
    assert_eq!(s4["result"]["isError"], false, "tier2 apply failed: {s4}");

    let blend_path = tmp.path().join("scene.blend");
    let exp_blend = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "tools/call",
            "params": {
                "name": "scene_export",
                "arguments": {"format": "blend", "output_path": blend_path.to_string_lossy()}
            }
        }),
    );
    assert_eq!(exp_blend["result"]["isError"], false);
    let blend_body: Value =
        serde_json::from_str(exp_blend["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(blend_body["status"], "pass");
    assert_eq!(blend_body["exit_code"], 0);
    assert_eq!(blend_body["format"], "blend");
    let blend_bytes = fs::read(&blend_path).unwrap();
    assert!(blend_bytes.starts_with(b"BLENDER-v503\n"));
    assert_eq!(
        blend_body["bytes_written"].as_u64().unwrap() as usize,
        blend_bytes.len()
    );

    // Step 5: Mesh exports after Tier-2 promotion report degraded (exit_code=3, isError=true).
    for (idx, fmt) in ["glb", "obj", "stl", "ply"].into_iter().enumerate() {
        let out_path = tmp.path().join(format!("degraded.{fmt}"));
        let resp = rpc(
            &mut server,
            json!({
                "jsonrpc": "2.0",
                "id": 30 + idx,
                "method": "tools/call",
                "params": {
                    "name": "scene_export",
                    "arguments": {"format": fmt, "output_path": out_path.to_string_lossy()}
                }
            }),
        );
        assert_eq!(resp["result"]["isError"], true);
        let body: Value =
            serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["status"], "degraded");
        assert_eq!(body["exit_code"], 3);
        assert_eq!(body["format"], fmt);
        assert_eq!(body["mesh_count"], 3);
        assert_eq!(
            body["degraded_reasons"],
            json!([
                format!("MixShader_flattened_for_{fmt}_export"),
                format!("tier2_bpy_geometry_omitted_in_{fmt}")
            ])
        );
        assert!(out_path.is_file());
    }
}

#[test]
fn cli_flags_determinism_invariants_and_usage_error() {
    let bin = env!("CARGO_BIN_EXE_formax-mcp");

    // 1. --dump-tools determinism across 3 runs + matches library dump_tools_json().
    let dump_ref = Command::new(bin).arg("--dump-tools").output().unwrap();
    assert!(dump_ref.status.success());
    let dump_str = String::from_utf8(dump_ref.stdout.clone()).unwrap();
    assert_eq!(dump_str.trim(), dump_tools_json());
    let dump_arr: Vec<Value> = serde_json::from_str(dump_str.trim()).unwrap();
    assert_eq!(dump_arr.len(), 4);
    for _ in 0..2 {
        let again = Command::new(bin).arg("--dump-tools").output().unwrap();
        assert!(again.status.success());
        assert_eq!(again.stdout, dump_ref.stdout);
    }

    // 2. --measure-tool-cost determinism + exact budget invariants.
    let cost_ref = Command::new(bin)
        .arg("--measure-tool-cost")
        .output()
        .unwrap();
    assert!(cost_ref.status.success());
    let cost_val: Value = serde_json::from_slice(&cost_ref.stdout).unwrap();
    assert_eq!(cost_val["pass"], true);
    assert_eq!(cost_val["budget"], TOOL_TOKEN_BUDGET);
    let est = cost_val["estimated_tokens"].as_u64().unwrap();
    let wp = cost_val["word_punct_tokens"].as_u64().unwrap();
    let c4 = cost_val["char_div_4_tokens"].as_u64().unwrap();
    assert_eq!(est, wp.max(c4));
    assert!(est <= TOOL_TOKEN_BUDGET as u64);
    let cost_again = Command::new(bin)
        .arg("--measure-tool-cost")
        .output()
        .unwrap();
    assert_eq!(cost_again.stdout, cost_ref.stdout);

    // 3. --schema-compat gemini determinism + invariants.
    let compat_ref = Command::new(bin)
        .args(["--schema-compat", "gemini"])
        .output()
        .unwrap();
    assert!(compat_ref.status.success());
    let compat_val: Value = serde_json::from_slice(&compat_ref.stdout).unwrap();
    assert_eq!(compat_val["target"], "gemini");
    assert_eq!(compat_val["tool_count"], 4);
    assert_eq!(compat_val["deterministic"], true);
    assert_eq!(compat_val["errors"], json!([]));
    assert_eq!(compat_val["pass"], true);
    let compat_again = Command::new(bin)
        .args(["--schema-compat", "gemini"])
        .output()
        .unwrap();
    assert_eq!(compat_again.stdout, compat_ref.stdout);

    // 4. Unknown CLI flag exits non-zero with usage message on stderr.
    let bad = Command::new(bin).arg("--unknown-flag").output().unwrap();
    assert!(!bad.status.success());
    let stderr = String::from_utf8_lossy(&bad.stderr);
    assert!(stderr.contains("Usage:"));
}

#[test]
fn raii_temp_dir_cleanup_leaves_zero_tmp_leaks_even_on_panic() {
    let normal_path: PathBuf;
    {
        let guard = TempDirGuard::new("raii_normal");
        normal_path = guard.path().to_path_buf();
        fs::write(normal_path.join("probe.txt"), b"ok").unwrap();
        assert!(normal_path.exists());
    }
    assert!(
        !normal_path.exists(),
        "TempDirGuard must delete directory on normal scope exit"
    );

    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let guard = TempDirGuard::new("raii_panic");
        let p = guard.path().to_path_buf();
        fs::write(p.join("probe.txt"), b"boom").unwrap();
        assert!(p.exists());
        std::panic::panic_any(p);
    }));
    let payload = res.expect_err("closure must panic");
    let panic_path = *payload
        .downcast::<PathBuf>()
        .expect("panic payload must be PathBuf");
    assert!(
        !panic_path.exists(),
        "TempDirGuard must delete directory even after panic unwind"
    );
}
