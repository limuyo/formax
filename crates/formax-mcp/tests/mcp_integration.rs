use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use formax_ir::MAX_SUMMARY_JSON_CHARS;
use formax_mcp::schema::{
    dump_tools_json, measure_tool_cost, validate_gemini_compat, IR_GUIDE_URI,
};
use formax_mcp::McpServer;
use serde_json::{json, Value};
use std::fs;
use std::io::Cursor;
use std::path::PathBuf;
use std::process::Command;

fn rpc(server: &mut McpServer, req: Value) -> Value {
    let raw = server
        .handle_line(&req.to_string())
        .expect("expected json-rpc response");
    serde_json::from_str(&raw).expect("valid json-rpc response")
}

fn unique_tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("formax_mcp_test_{tag}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn test_mcp_protocol_lifecycle_and_resources() {
    let mut server = McpServer::new();

    let init = rpc(
        &mut server,
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "formax-mcp");

    // notifications/initialized MUST produce no response
    let notif = server
        .handle_line(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string());
    assert!(notif.is_none());

    let ping = rpc(
        &mut server,
        json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}),
    );
    assert_eq!(ping["result"], json!({}));

    let tools = rpc(
        &mut server,
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}),
    );
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec![
            "scene_apply",
            "scene_inspect",
            "scene_render",
            "scene_export"
        ]
    );

    let res_list = rpc(
        &mut server,
        json!({"jsonrpc": "2.0", "id": 4, "method": "resources/list"}),
    );
    assert_eq!(res_list["result"]["resources"][0]["uri"], IR_GUIDE_URI);
    assert_eq!(
        res_list["result"]["resources"][0]["mimeType"],
        "text/markdown"
    );

    let res_read = rpc(
        &mut server,
        json!({"jsonrpc": "2.0", "id": 5, "method": "resources/read", "params": {"uri": IR_GUIDE_URI}}),
    );
    let guide = res_read["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(guide.contains("MixShader"));
    assert!(guide.contains("Shader_1"));
    assert!(guide.contains("manifest.json"));

    let bad_uri = rpc(
        &mut server,
        json!({"jsonrpc": "2.0", "id": 6, "method": "resources/read", "params": {"uri": "formax://missing"}}),
    );
    assert_eq!(bad_uri["error"]["code"], -32602);

    let unknown = rpc(
        &mut server,
        json!({"jsonrpc": "2.0", "id": 7, "method": "unknown/method"}),
    );
    assert_eq!(unknown["error"]["code"], -32601);

    // run_stdio roundtrip
    let input = format!(
        "{}\n{}\n{}\n",
        json!({"jsonrpc": "2.0", "id": 10, "method": "ping"}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 11, "method": "resources/list"}),
    );
    let mut out = Vec::new();
    server
        .run_stdio(Cursor::new(input.as_bytes()), &mut out)
        .unwrap();
    let lines: Vec<&str> = std::str::from_utf8(&out).unwrap().lines().collect();
    assert_eq!(lines.len(), 2);
}

#[test]
fn test_apply_inspect_render_readonly_and_tier2_advisory() {
    let mut server = McpServer::new();
    let out_dir = unique_tmp_dir("render");

    // 1. Apply Layer A primitives
    let apply_ok = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "name": "scene_apply",
                "arguments": {
                    "tx_id": "tx-001",
                    "ops": [
                        {"layer": "A", "handle": "pillar", "pipe": "cyl(r=0.3,h=1.2,seg=16) | translate(0,0,0.6)"},
                        {"layer": "A", "handle": "crate", "pipe": "box(0.6,0.6,0.6) | translate(2.0,0,0.3)"}
                    ]
                }
            }
        }),
    );
    assert_eq!(apply_ok["result"]["isError"], false);
    let apply_body: Value =
        serde_json::from_str(apply_ok["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(apply_body["status"], "committed");
    assert_eq!(apply_body["rolled_back"], false);

    // 2. Invalid pipe rolls back and sets isError = true
    let apply_bad = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {
                "name": "scene_apply",
                "arguments": {
                    "tx_id": "tx-002",
                    "ops": [{"layer": "A", "handle": "bad", "pipe": "nonexistent_op(1)"}]
                }
            }
        }),
    );
    assert_eq!(apply_bad["result"]["isError"], true);
    assert_eq!(server.store().state().objects.len(), 2);

    // 3. scene_inspect(mode="schema") returns guide, and summary_only <= 1200 chars
    let schema_res = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": "scene_inspect", "arguments": {"mode": "schema"}}
        }),
    );
    assert_eq!(schema_res["result"]["isError"], false);
    assert!(schema_res["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("NodeWrangler"));

    let summary_res = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {"name": "scene_inspect", "arguments": {"mode": "summary", "summary_only": true}}
        }),
    );
    let summary_txt = summary_res["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(summary_txt.len() <= MAX_SUMMARY_JSON_CHARS);
    assert!(summary_txt.contains("pillar"));

    // 4. scene_render single + image content (strictly read-only!)
    let snap_before = server.store().snapshot();
    let render_res = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 5, "method": "tools/call",
            "params": {
                "name": "scene_render",
                "arguments": {
                    "mode": "single",
                    "include_image_content": true,
                    "output_dir": out_dir.to_string_lossy()
                }
            }
        }),
    );
    assert_eq!(
        server.store().snapshot(),
        snap_before,
        "scene_render must be strictly read-only"
    );
    assert_eq!(render_res["result"]["isError"], false);
    let content = render_res["result"]["content"].as_array().unwrap();
    assert_eq!(content.len(), 2);
    assert_eq!(content[0]["type"], "text");
    let single_json: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(single_json["hero_crops_ms"], 0);
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["mimeType"], "image/png");
    let png_bytes = BASE64.decode(content[1]["data"].as_str().unwrap()).unwrap();
    assert_eq!(&png_bytes[..8], b"\x89PNG\r\n\x1a\n");

    // 5. contact_6up & hero_crops
    let c6 = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 6, "method": "tools/call",
            "params": {
                "name": "scene_render",
                "arguments": {
                    "mode": "contact_6up",
                    "include_image_content": false,
                    "output_dir": out_dir.to_string_lossy()
                }
            }
        }),
    );
    assert_eq!(c6["result"]["content"].as_array().unwrap().len(), 1);
    let c6_json: Value =
        serde_json::from_str(c6["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(c6_json["hero_crops_ms"], 0);

    let hc = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": {
                "name": "scene_render",
                "arguments": {
                    "mode": "hero_crops",
                    "focus_handles": ["pillar"],
                    "include_image_content": false,
                    "output_dir": out_dir.to_string_lossy()
                }
            }
        }),
    );
    assert_eq!(hc["result"]["isError"], false);
    let hc_json: Value =
        serde_json::from_str(hc["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(hc_json["handles"], json!(["pillar"]));
    assert!(
        hc_json["hero_crops_ms"].is_u64(),
        "hero_crops response must include numeric hero_crops_ms"
    );

    // 6. Promote pillar to Layer B with MixShader -> render oracle degrades to advisory!
    let promo = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 8, "method": "tools/call",
            "params": {
                "name": "scene_apply",
                "arguments": {
                    "tx_id": "tx-003",
                    "ops": [{
                        "layer": "B",
                        "handle": "pillar",
                        "op": "assign_shader",
                        "nodes": [
                            {"id": "mix", "type": "MixShader", "inputs": {"Fac": 0.5}}
                        ],
                        "output": "mix"
                    }]
                }
            }
        }),
    );
    assert_eq!(promo["result"]["isError"], false);
    let render_t2 = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 9, "method": "tools/call",
            "params": {
                "name": "scene_render",
                "arguments": {"mode": "single", "include_image_content": false, "output_dir": out_dir.to_string_lossy()}
            }
        }),
    );
    let r_json: Value =
        serde_json::from_str(render_t2["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let adv = r_json["oracle"]["advisory"].as_array().unwrap();
    assert!(adv
        .iter()
        .any(|v| v.as_str().unwrap().contains("deferred_mix_or_lightlink")));

    let _ = fs::remove_dir_all(&out_dir);
}

#[test]
fn test_scene_export_pass_degraded_and_fail_envelopes() {
    let mut server = McpServer::new();
    let out_dir = unique_tmp_dir("export");

    // 1. Clean Tier-1 export -> status=pass, exit_code=0, isError=false
    rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "name": "scene_apply",
                "arguments": {
                    "tx_id": "tx-e1",
                    "ops": [{"layer": "A", "handle": "box1", "pipe": "box(1,1,1)"}]
                }
            }
        }),
    );
    let glb_clean = out_dir.join("clean.glb");
    let exp_ok = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {
                "name": "scene_export",
                "arguments": {"format": "glb", "output_path": glb_clean.to_string_lossy()}
            }
        }),
    );
    assert_eq!(exp_ok["result"]["isError"], false);
    let exp_ok_json: Value =
        serde_json::from_str(exp_ok["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(exp_ok_json["status"], "pass");
    assert_eq!(exp_ok_json["exit_code"], 0);
    let bytes = fs::read(&glb_clean).unwrap();
    assert_eq!(&bytes[..4], b"glTF");

    // 2. Invalid format -> status=fail, exit_code=1, isError=true
    let exp_fail = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {
                "name": "scene_export",
                "arguments": {"format": "fbx", "output_path": out_dir.join("bad.fbx").to_string_lossy()}
            }
        }),
    );
    assert_eq!(exp_fail["result"]["isError"], true);
    let exp_fail_json: Value =
        serde_json::from_str(exp_fail["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(exp_fail_json["status"], "fail");
    assert_eq!(exp_fail_json["exit_code"], 1);

    // 3. Add MixShader -> status=degraded, exit_code=3, AND isError=true!
    rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {
                "name": "scene_apply",
                "arguments": {
                    "tx_id": "tx-e2",
                    "ops": [{
                        "layer": "B",
                        "handle": "box1",
                        "op": "assign_shader",
                        "nodes": [{"id": "m", "type": "MixShader", "inputs": {}}],
                        "output": "m"
                    }]
                }
            }
        }),
    );
    let glb_deg = out_dir.join("degraded.glb");
    let exp_deg = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 5, "method": "tools/call",
            "params": {
                "name": "scene_export",
                "arguments": {"format": "glb", "output_path": glb_deg.to_string_lossy()}
            }
        }),
    );
    assert_eq!(
        exp_deg["result"]["isError"], true,
        "degraded export MUST set isError=true"
    );
    let exp_deg_json: Value =
        serde_json::from_str(exp_deg["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(exp_deg_json["status"], "degraded");
    assert_eq!(exp_deg_json["exit_code"], 3);
    assert_eq!(
        exp_deg_json["degraded_reasons"],
        json!(["MixShader_flattened_for_glb_export"])
    );
    assert_eq!(&fs::read(&glb_deg).unwrap()[..4], b"glTF");

    let _ = fs::remove_dir_all(&out_dir);
}

#[test]
fn test_schema_compat_token_cost_and_cli_modes() {
    let compat = validate_gemini_compat();
    assert!(compat.pass, "gemini compat failed: {:?}", compat.errors);
    assert!(compat.deterministic);
    assert_eq!(compat.tool_count, 4);

    let cost = measure_tool_cost();
    assert!(
        cost.pass,
        "token cost {} > {}",
        cost.estimated_tokens, cost.budget
    );
    assert!(cost.estimated_tokens <= 650);

    let bin = env!("CARGO_BIN_EXE_formax-mcp");

    let dump1 = Command::new(bin).arg("--dump-tools").output().unwrap();
    let dump2 = Command::new(bin).arg("--dump-tools").output().unwrap();
    assert!(dump1.status.success());
    assert_eq!(dump1.stdout, dump2.stdout);
    assert_eq!(
        String::from_utf8(dump1.stdout).unwrap().trim(),
        dump_tools_json()
    );

    let c_out = Command::new(bin)
        .args(["--schema-compat", "gemini"])
        .output()
        .unwrap();
    assert!(c_out.status.success());
    let c_val: Value = serde_json::from_slice(&c_out.stdout).unwrap();
    assert_eq!(c_val["pass"], true);

    let m_out = Command::new(bin)
        .arg("--measure-tool-cost")
        .output()
        .unwrap();
    assert!(m_out.status.success());
    let m_val: Value = serde_json::from_slice(&m_out.stdout).unwrap();
    assert_eq!(m_val["pass"], true);
    assert!(m_val["estimated_tokens"].as_u64().unwrap() <= 650);
}

#[test]
fn test_scene_export_non_mixshader_and_layer_b_geometry_degradation() {
    let out_dir = unique_tmp_dir("export_t2");

    // 1. AddShader must emit AddShader_flattened_for_glb_export (not MixShader)
    let mut srv_add = McpServer::new();
    rpc(
        &mut srv_add,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "name": "scene_apply",
                "arguments": {
                    "tx_id": "tx-add-1",
                    "ops": [
                        {"layer": "A", "handle": "box1", "pipe": "box(1,1,1)"},
                        {
                            "layer": "B", "handle": "box1", "op": "assign_shader",
                            "nodes": [{"id": "a", "type": "AddShader", "inputs": {}}],
                            "output": "a"
                        }
                    ]
                }
            }
        }),
    );
    let exp_add = rpc(
        &mut srv_add,
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {
                "name": "scene_export",
                "arguments": {"format": "glb", "output_path": out_dir.join("add.glb").to_string_lossy()}
            }
        }),
    );
    assert_eq!(exp_add["result"]["isError"], true);
    let add_json: Value =
        serde_json::from_str(exp_add["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(add_json["status"], "degraded");
    assert_eq!(add_json["exit_code"], 3);
    assert_eq!(
        add_json["degraded_reasons"],
        json!(["AddShader_flattened_for_glb_export"])
    );

    // 2. Volume feature must also degrade GLB export with Volume-specific reason
    let mut srv_vol = McpServer::new();
    rpc(
        &mut srv_vol,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "name": "scene_apply",
                "arguments": {
                    "tx_id": "tx-vol-1",
                    "ops": [
                        {"layer": "A", "handle": "box1", "pipe": "box(1,1,1)"},
                        {
                            "layer": "B", "handle": "box1", "op": "assign_shader",
                            "nodes": [{"id": "v", "type": "ShaderNodeVolumePrincipled", "inputs": {}}],
                            "output": "v"
                        }
                    ]
                }
            }
        }),
    );
    let exp_vol = rpc(
        &mut srv_vol,
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {
                "name": "scene_export",
                "arguments": {"format": "glb", "output_path": out_dir.join("vol.glb").to_string_lossy()}
            }
        }),
    );
    assert_eq!(exp_vol["result"]["isError"], true);
    let vol_json: Value =
        serde_json::from_str(exp_vol["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(vol_json["status"], "degraded");
    assert_eq!(vol_json["exit_code"], 3);
    assert_eq!(
        vol_json["degraded_reasons"],
        json!(["Volume_flattened_for_glb_export"])
    );

    // 3. Pure Layer B object without pipe geometry -> tier2_bpy_geometry_omitted_in_glb
    let mut srv_bpy = McpServer::new();
    rpc(
        &mut srv_bpy,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "name": "scene_apply",
                "arguments": {
                    "tx_id": "tx-bpy-1",
                    "ops": [
                        {"layer": "A", "handle": "box1", "pipe": "box(1,1,1)"},
                        {"layer": "B", "handle": "sculpt_only", "op": "sculpt"}
                    ]
                }
            }
        }),
    );
    let exp_bpy = rpc(
        &mut srv_bpy,
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {
                "name": "scene_export",
                "arguments": {"format": "glb", "output_path": out_dir.join("bpy.glb").to_string_lossy()}
            }
        }),
    );
    assert_eq!(exp_bpy["result"]["isError"], true);
    let bpy_json: Value =
        serde_json::from_str(exp_bpy["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(bpy_json["status"], "degraded");
    assert_eq!(bpy_json["exit_code"], 3);
    assert_eq!(bpy_json["mesh_count"], 1);
    assert_eq!(
        bpy_json["degraded_reasons"],
        json!(["tier2_bpy_geometry_omitted_in_glb"])
    );

    let _ = fs::remove_dir_all(&out_dir);
}

#[test]
fn test_hero_crops_detects_real_clip_and_preserves_png_readonly() {
    let mut server = McpServer::new();
    let out_dir = unique_tmp_dir("hero_clip");

    let apply = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "name": "scene_apply",
                "arguments": {
                    "tx_id": "tx-clip-1",
                    "ops": [
                        {"layer": "A", "handle": "a", "pipe": "box(1.0,1.0,1.0)"},
                        {"layer": "A", "handle": "b", "pipe": "box(1.0,1.0,1.0) | translate(0.2,0,0)"}
                    ]
                }
            }
        }),
    );
    assert_eq!(apply["result"]["isError"], false);

    let snap_before = server.store().snapshot();
    let hc = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {
                "name": "scene_render",
                "arguments": {
                    "mode": "hero_crops",
                    "focus_handles": ["a", "b"],
                    "include_image_content": true,
                    "output_dir": out_dir.to_string_lossy()
                }
            }
        }),
    );
    assert_eq!(
        server.store().snapshot(),
        snap_before,
        "hero_crops render must be strictly read-only"
    );
    assert_eq!(hc["result"]["isError"], false);

    let content = hc["result"]["content"].as_array().unwrap();
    assert_eq!(content.len(), 2);
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["mimeType"], "image/png");
    let png_bytes = BASE64.decode(content[1]["data"].as_str().unwrap()).unwrap();
    assert_eq!(&png_bytes[..8], b"\x89PNG\r\n\x1a\n");

    let body: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["handles"], json!(["a", "b"]));
    assert!(body["hero_crops_ms"].is_u64());
    assert!(
        body["oracle"]["invariants"]["CLIP"].as_u64().unwrap() >= 1,
        "expected real CLIP overlap in hero_crops, got {:?}",
        body["oracle"]
    );
    assert_eq!(body["oracle"]["status"], "fail");

    let _ = fs::remove_dir_all(&out_dir);
}

fn mock_worker_server() -> McpServer {
    let py = if cfg!(windows) { "python" } else { "python3" };
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workers/blender_worker.py");
    let exec = formax_ipc::BlenderTier2Executor::for_mock_python(
        py,
        script,
        std::time::Duration::from_secs(15),
    );
    McpServer::with_tier2(formax_mcp::Tier2Backend::Blender(Box::new(exec)))
}

#[test]
fn test_week2_e2e_promote_addshader_blend_and_degraded_glb() {
    let mut server = mock_worker_server();
    let out_dir = unique_tmp_dir("week2_e2e_a");

    // 1. Layer A cube
    let a1 = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "name": "scene_apply",
                "arguments": {
                    "tx_id": "tx-w2-a1",
                    "ops": [{"layer": "A", "handle": "cube1", "pipe": "cube(1.0)"}]
                }
            }
        }),
    );
    assert_eq!(a1["result"]["isError"], false);

    // 2. Layer B promote + AddShader + pure Layer B detail object -> real worker run_g0 + commit
    let a2 = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {
                "name": "scene_apply",
                "arguments": {
                    "tx_id": "tx-w2-a2",
                    "ops": [
                        {
                            "layer": "B",
                            "handle": "cube1",
                            "op": "promote",
                            "nodes": [{"id": "add", "type": "AddShader", "inputs": {}}],
                            "output": "add"
                        },
                        {
                            "layer": "B",
                            "handle": "bpy_detail",
                            "op": "create"
                        }
                    ]
                }
            }
        }),
    );
    assert_eq!(a2["result"]["isError"], false, "apply failed: {a2}");
    let a2_body: Value =
        serde_json::from_str(a2["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(a2_body["status"], "committed");
    assert_eq!(a2_body["rolled_back"], false);
    assert!(a2_body["promoted_handles"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "cube1"));

    // 3. scene_export(format="blend") succeeds and writes BLENDER-v503 file
    let blend_path = out_dir.join("scene.blend");
    let exp_blend = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {
                "name": "scene_export",
                "arguments": {"format": "blend", "output_path": blend_path.to_string_lossy()}
            }
        }),
    );
    assert_eq!(
        exp_blend["result"]["isError"], false,
        "blend export failed: {exp_blend}"
    );
    let blend_json: Value =
        serde_json::from_str(exp_blend["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(blend_json["status"], "pass");
    assert_eq!(blend_json["exit_code"], 0);
    assert_eq!(blend_json["format"], "blend");
    assert!(blend_json["bytes_written"].as_u64().unwrap() > 0);
    let blend_bytes = fs::read(&blend_path).unwrap();
    assert!(
        blend_bytes.starts_with(b"BLENDER-v503"),
        "expected BLENDER-v503 header, got {:?}",
        &blend_bytes[..blend_bytes.len().min(16)]
    );

    // 4. scene_export(format="glb") reports degraded + AddShader + omitted Tier-2 geometry
    let glb_path = out_dir.join("scene.glb");
    let exp_glb = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {
                "name": "scene_export",
                "arguments": {"format": "glb", "output_path": glb_path.to_string_lossy()}
            }
        }),
    );
    assert_eq!(exp_glb["result"]["isError"], true);
    let glb_json: Value =
        serde_json::from_str(exp_glb["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(glb_json["status"], "degraded");
    assert_eq!(glb_json["exit_code"], 3);
    let reasons: Vec<&str> = glb_json["degraded_reasons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(reasons.contains(&"AddShader_flattened_for_glb_export"));
    assert!(reasons.contains(&"tier2_bpy_geometry_omitted_in_glb"));

    let _ = fs::remove_dir_all(&out_dir);
}

#[test]
fn test_week2_e2e_worker_g0_unapplied_scale_rolls_back_atomically() {
    let mut server = mock_worker_server();

    // Seed and promote cube1 into the worker cleanly
    let seed = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "name": "scene_apply",
                "arguments": {
                    "tx_id": "tx-w2-b1",
                    "ops": [
                        {"layer": "A", "handle": "cube1", "pipe": "cube(1.0)"},
                        {"layer": "B", "handle": "cube1", "op": "promote"}
                    ]
                }
            }
        }),
    );
    assert_eq!(seed["result"]["isError"], false, "seed failed: {seed}");
    let snap_before = server.store().snapshot();

    // Apply Layer B op introducing unapplied_scale -> worker run_g0 fails -> atomic rollback
    let bad = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {
                "name": "scene_apply",
                "arguments": {
                    "tx_id": "tx-w2-b2",
                    "ops": [{
                        "layer": "B",
                        "handle": "cube1",
                        "op": "transform",
                        "params": {"scale": [2.0, 1.0, 1.0]}
                    }]
                }
            }
        }),
    );
    assert_eq!(bad["result"]["isError"], true);
    let bad_body: Value =
        serde_json::from_str(bad["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(bad_body["rolled_back"], true);
    let violations = bad_body["g0_violations"].as_array().unwrap();
    assert!(
        violations
            .iter()
            .any(|v| v.to_string().contains("unapplied_scale")),
        "expected unapplied_scale in g0_violations, got {violations:?}"
    );
    assert_eq!(
        server.store().snapshot(),
        snap_before,
        "IR state must remain unchanged after worker G0 rollback"
    );
}

#[test]
fn test_scene_export_obj_stl_ply_clean() {
    let mut server = McpServer::new();
    let out_dir = unique_tmp_dir("export_w3_clean");

    let apply = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "name": "scene_apply",
                "arguments": {
                    "tx_id": "tx-w3-c1",
                    "ops": [
                        {"layer": "A", "handle": "box1", "pipe": "box(1,1,1)"},
                        {"layer": "A", "handle": "cyl1", "pipe": "cyl(r=0.4,h=1.0,seg=12) | translate(2,0,0)"}
                    ]
                }
            }
        }),
    );
    assert_eq!(apply["result"]["isError"], false);

    // 1. OBJ export
    let obj_path = out_dir.join("scene.obj");
    let exp_obj = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {
                "name": "scene_export",
                "arguments": {"format": "obj", "output_path": obj_path.to_string_lossy()}
            }
        }),
    );
    assert_eq!(exp_obj["result"]["isError"], false);
    let obj_json: Value =
        serde_json::from_str(exp_obj["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(obj_json["status"], "pass");
    assert_eq!(obj_json["exit_code"], 0);
    assert_eq!(obj_json["format"], "obj");
    assert_eq!(obj_json["mesh_count"], 2);
    assert!(obj_json["vertex_count"].as_u64().unwrap() > 0);
    assert!(obj_json["triangle_count"].as_u64().unwrap() > 0);
    assert_eq!(obj_json["degraded_reasons"], json!([]));
    let obj_txt = fs::read_to_string(&obj_path).unwrap();
    assert!(obj_txt.contains("o "));
    assert!(obj_txt.contains("v "));
    assert!(obj_txt.contains("f "));

    // 2. Binary STL export
    let stl_path = out_dir.join("scene.stl");
    let exp_stl = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {
                "name": "scene_export",
                "arguments": {"format": "stl", "output_path": stl_path.to_string_lossy()}
            }
        }),
    );
    assert_eq!(exp_stl["result"]["isError"], false);
    let stl_json: Value =
        serde_json::from_str(exp_stl["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(stl_json["status"], "pass");
    assert_eq!(stl_json["exit_code"], 0);
    assert_eq!(stl_json["format"], "stl");
    assert_eq!(stl_json["mesh_count"], 2);
    assert_eq!(stl_json["degraded_reasons"], json!([]));
    let tri_count = stl_json["triangle_count"].as_u64().unwrap() as usize;
    let stl_bytes = fs::read(&stl_path).unwrap();
    assert!(stl_bytes.starts_with(b"FormaX Binary STL v0.1.0"));
    assert_eq!(stl_bytes.len(), 84 + 50 * tri_count);
    assert_eq!(
        stl_json["bytes_written"].as_u64().unwrap() as usize,
        stl_bytes.len()
    );

    // 3. ASCII PLY export
    let ply_path = out_dir.join("scene.ply");
    let exp_ply = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {
                "name": "scene_export",
                "arguments": {"format": "ply", "output_path": ply_path.to_string_lossy()}
            }
        }),
    );
    assert_eq!(exp_ply["result"]["isError"], false);
    let ply_json: Value =
        serde_json::from_str(exp_ply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(ply_json["status"], "pass");
    assert_eq!(ply_json["exit_code"], 0);
    assert_eq!(ply_json["format"], "ply");
    assert_eq!(ply_json["mesh_count"], 2);
    assert_eq!(ply_json["degraded_reasons"], json!([]));
    let ply_txt = fs::read_to_string(&ply_path).unwrap();
    assert!(ply_txt.starts_with("ply\nformat ascii 1.0"));

    let _ = fs::remove_dir_all(&out_dir);
}

#[test]
fn test_scene_export_obj_stl_ply_degraded_tier2() {
    let mut server = McpServer::new();
    let out_dir = unique_tmp_dir("export_w3_degraded");

    let apply = rpc(
        &mut server,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "name": "scene_apply",
                "arguments": {
                    "tx_id": "tx-w3-d1",
                    "ops": [
                        {"layer": "A", "handle": "box1", "pipe": "box(1,1,1)"},
                        {
                            "layer": "B",
                            "handle": "box1",
                            "op": "assign_shader",
                            "nodes": [{"id": "m", "type": "MixShader", "inputs": {}}],
                            "output": "m"
                        },
                        {"layer": "B", "handle": "sculpt_only", "op": "sculpt"}
                    ]
                }
            }
        }),
    );
    assert_eq!(apply["result"]["isError"], false);

    for (id, fmt) in [(2, "obj"), (3, "stl"), (4, "ply")] {
        let out_path = out_dir.join(format!("degraded.{fmt}"));
        let resp = rpc(
            &mut server,
            json!({
                "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": {
                    "name": "scene_export",
                    "arguments": {"format": fmt, "output_path": out_path.to_string_lossy()}
                }
            }),
        );
        assert_eq!(
            resp["result"]["isError"], true,
            "degraded {fmt} export must set isError=true"
        );
        let body: Value =
            serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["status"], "degraded");
        assert_eq!(body["exit_code"], 3);
        assert_eq!(body["format"], fmt);
        assert_eq!(body["mesh_count"], 1);
        assert!(body["vertex_count"].as_u64().unwrap() > 0);
        assert!(body["triangle_count"].as_u64().unwrap() > 0);
        assert_eq!(
            body["degraded_reasons"],
            json!([
                format!("MixShader_flattened_for_{fmt}_export"),
                format!("tier2_bpy_geometry_omitted_in_{fmt}")
            ])
        );
        assert!(out_path.exists());
    }

    let _ = fs::remove_dir_all(&out_dir);
}
