use formax_jolteon::oracle::count_ws_punct_tokens;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const IR_GUIDE_URI: &str = "formax://guide/ir";
pub const IR_GUIDE_NAME: &str = "FormaX Hybrid IR & NodeWrangler Guide";
pub const IR_GUIDE_MIME: &str = "text/markdown";
pub const TOOL_TOKEN_BUDGET: usize = 650;

pub const IR_GUIDE_MD: &str = "\
# FormaX Hybrid IR & NodeWrangler Guide\n\
- **Layers**: Layer A (`tier1_forma`, Pipe DSL) vs Layer B (`tier2_bpy`, Blender 5.3+ shaders/modifiers/light_linking). Promotion A->B freezes GLB and is irreversible (delete+recreate for Layer A). `scene_apply` is atomic 2PC + G0 gate.\n\
- **Pipe DSL**: `box(w,d,h)`, `cube(s)`, `cyl(r,h,seg)`, `sphere(r,seg)`, `cone(r,h,seg)`, `plane(w,d)` | `bevel(amt)`, `translate(x,y,z)`, `scale(s|x,y,z)`, `rotate(rx,ry,rz)`.\n\
- **manifest.json**: `schema_version`, `material_cap` (default 60), `lavapipe_safe`, `collections` (`single_primary`), `states`, `regression_anchors`.\n\
- **NodeWrangler Socket Aliases**: `MixShader`/`ShaderNodeMixShader` (`Fac`->0, `Shader_1`->1, `Shader_2`->2); `AddShader`/`ShaderNodeAddShader` (`Shader_1`->0, `Shader_2`->1).\n\
- **Tools**: `scene_apply`, `scene_inspect` (`summary`|`full`|`schema`), `scene_render` (read-only; Tier-2 defers to `advisory`), `scene_export` (GLB; exit 0=pass, 1=fail, 3=degraded with `isError=true`).\n";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceDescriptor {
    pub uri: String,
    pub name: String,
    #[serde(rename = "mimeType")]
    pub mime_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchemaCompatReport {
    pub target: String,
    pub tool_count: usize,
    pub deterministic: bool,
    pub errors: Vec<String>,
    pub pass: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCostReport {
    pub estimated_tokens: usize,
    pub word_punct_tokens: usize,
    pub char_div_4_tokens: usize,
    pub chars: usize,
    pub budget: usize,
    pub pass: bool,
}

pub fn resource_list() -> Vec<ResourceDescriptor> {
    vec![ResourceDescriptor {
        uri: IR_GUIDE_URI.into(),
        name: IR_GUIDE_NAME.into(),
        mime_type: IR_GUIDE_MIME.into(),
    }]
}

pub fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "scene_apply", "description": "Apply Layer A/B scene tx",
            "inputSchema": {
                "type": "object", "required": ["tx_id", "ops"],
                "properties": {
                    "tx_id": {"type": "string"}, "state_layer": {"type": "string"},
                    "ops": {"type": "array", "items": {"type": "object"}}, "gate": {"type": "object"}
                }
            }
        }),
        json!({
            "name": "scene_inspect", "description": "Inspect scene or schema",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mode": {"type": "string", "enum": ["summary", "full", "schema"]},
                    "state_layer": {"type": "string"},
                    "summary_only": {"type": "boolean"}, "top_k": {"type": "integer"}
                }
            }
        }),
        json!({
            "name": "scene_render", "description": "Read-only render and oracle",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mode": {"type": "string", "enum": ["single", "contact_6up", "hero_crops"]},
                    "focus_handles": {"type": "array", "items": {"type": "string"}},
                    "check_anchors": {"type": "boolean"},
                    "include_image_content": {"type": "boolean"}, "output_dir": {"type": "string"}
                }
            }
        }),
        json!({
            "name": "scene_export", "description": "Export scene to GLB",
            "inputSchema": {
                "type": "object", "required": ["output_path"],
                "properties": {
                    "format": {"type": "string", "enum": ["glb"]}, "output_path": {"type": "string"}
                }
            }
        }),
    ]
}

pub fn dump_tools_json() -> String {
    serde_json::to_string(&tool_definitions()).unwrap_or_else(|_| "[]".into())
}

fn check_gemini_node(node: &Value, path: &str, errors: &mut Vec<String>) {
    const FORBIDDEN: &[&str] = &["$schema", "oneOf", "anyOf", "allOf", "additionalProperties"];
    const ALLOWED: &[&str] = &["object", "string", "number", "integer", "boolean", "array"];
    let Some(map) = node.as_object() else {
        errors.push(format!("{path}: schema node must be an object"));
        return;
    };
    for &key in FORBIDDEN {
        if map.contains_key(key) {
            errors.push(format!("{path}: forbidden keyword '{key}'"));
        }
    }
    match map.get("type").and_then(Value::as_str) {
        Some(ty) if ALLOWED.contains(&ty) => {
            if ty == "array" {
                match map.get("items") {
                    Some(it) if it.is_object() => {
                        check_gemini_node(it, &format!("{path}.items"), errors)
                    }
                    _ => errors.push(format!("{path}: array schema must define object 'items'")),
                }
            }
        }
        Some(ty) => errors.push(format!("{path}: unsupported type '{ty}'")),
        None => errors.push(format!("{path}: missing 'type'")),
    }
    if let Some(props) = map.get("properties").and_then(Value::as_object) {
        for (k, v) in props {
            check_gemini_node(v, &format!("{path}.properties.{k}"), errors);
        }
    }
}

pub fn validate_gemini_compat() -> SchemaCompatReport {
    let tools = tool_definitions();
    let mut errors = Vec::new();
    if tools.len() != 4 {
        errors.push(format!("expected 4 tools, found {}", tools.len()));
    }
    for (idx, tool) in tools.iter().enumerate() {
        let name = tool
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        match tool.get("inputSchema") {
            Some(s) => check_gemini_node(s, &format!("tools[{idx}]({name})"), &mut errors),
            None => errors.push(format!("tools[{idx}]({name}): missing inputSchema")),
        }
    }
    let deterministic = dump_tools_json() == dump_tools_json();
    if !deterministic {
        errors.push("tools/list JSON dump is not byte-deterministic".into());
    }
    let pass = errors.is_empty() && deterministic;
    SchemaCompatReport {
        target: "gemini".into(),
        tool_count: tools.len(),
        deterministic,
        errors,
        pass,
    }
}

pub fn measure_tool_cost() -> ToolCostReport {
    let json = dump_tools_json();
    let chars = json.len();
    let word_punct_tokens = count_ws_punct_tokens(&json);
    let char_div_4_tokens = chars.div_ceil(4);
    let estimated_tokens = word_punct_tokens.max(char_div_4_tokens);
    ToolCostReport {
        estimated_tokens,
        word_punct_tokens,
        char_div_4_tokens,
        chars,
        budget: TOOL_TOKEN_BUDGET,
        pass: estimated_tokens <= TOOL_TOKEN_BUDGET,
    }
}
