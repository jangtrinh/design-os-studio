use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const BEGIN_MARKER: &str = "<!-- designos-mcp-tools:begin -->";
pub const END_MARKER: &str = "<!-- designos-mcp-tools:end -->";

pub const DOC_TARGETS: &[&str] = &["README.md", "CLAUDE.md", "skills/design-os-studio/SKILL.md"];

/// The host plugin manifests that name the app version, the tool count, or both.
pub const PLUGIN_MANIFESTS: &[&str] = &[
    ".claude-plugin/plugin.json",
    ".claude-plugin/marketplace.json",
    ".codex-plugin/plugin.json",
    ".factory-plugin/plugin.json",
    ".factory-plugin/marketplace.json",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSnapshot {
    pub name: String,
    pub description: String,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
    pub annotations: BTreeMap<String, Value>,
    #[serde(rename = "_meta")]
    pub meta: BTreeMap<String, Value>,
}

impl ToolSnapshot {
    pub fn required_args(&self) -> Vec<String> {
        let mut req: Vec<String> = self.input_schema["required"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect();
        req.sort();
        req
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParityFile {
    pub figma_docs_url: String,
    pub retrieved: String,
    pub core_tools: usize,
    pub weave_tools: usize,
    pub rows: Vec<ParityRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParityRow {
    pub figma_tool: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub studio_tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().and_then(Path::parent).expect("crates/designos-mcp must live two levels below workspace root").to_path_buf()
}

fn canonicalize_schema_value(val: &Value, key_hint: Option<&str>) -> Value {
    match val {
        Value::Object(map) => {
            let mut sorted: BTreeMap<String, Value> = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k.clone(), canonicalize_schema_value(v, Some(k.as_str())));
            }
            let mut out = serde_json::Map::new();
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(arr) => {
            let mut items: Vec<Value> = arr.iter().map(|v| canonicalize_schema_value(v, None)).collect();
            if key_hint == Some("required") && items.iter().all(Value::is_string) {
                items.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
            }
            Value::Array(items)
        }
        other => other.clone(),
    }
}

pub fn build_tool_snapshots() -> Vec<ToolSnapshot> {
    designos_mcp::server::tools()
        .into_iter()
        .map(|rmcp_tool| {
            let tool = serde_json::to_value(&rmcp_tool).expect("serialize rmcp Tool");
            let name = tool["name"].as_str().expect("tool must have string name").to_string();
            let description = tool["description"].as_str().expect("tool must have string description").to_string();
            let mut raw_schema = tool.get("inputSchema").expect("tool must have inputSchema").clone();
            if let Some(obj) = raw_schema.as_object_mut() {
                obj.entry("required").or_insert_with(|| serde_json::json!([]));
            }
            assert!(raw_schema["required"].is_array(), "inputSchema.required must be array");
            assert!(raw_schema["properties"].is_object(), "inputSchema.properties must be object");
            let input_schema = canonicalize_schema_value(&raw_schema, None);

            let annotations: BTreeMap<String, Value> =
                tool["annotations"].as_object().expect("annotations must be object").iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            let meta: BTreeMap<String, Value> =
                tool["_meta"].as_object().expect("tool _meta must be object").iter().map(|(k, v)| (k.clone(), v.clone())).collect();

            ToolSnapshot { name, description, input_schema, annotations, meta }
        })
        .collect()
}

pub fn render_tools_snapshot_json(snapshots: &[ToolSnapshot]) -> String {
    let mut json = serde_json::to_string_pretty(snapshots).expect("serialize tool snapshots");
    json.push('\n');
    json
}

pub fn escape_md_cell(text: &str) -> String {
    text.replace('\r', "").replace('\n', " ").replace('|', "\\|")
}

pub fn render_tools_markdown_block(snapshots: &[ToolSnapshot]) -> String {
    let mut out = String::new();
    out.push_str(BEGIN_MARKER);
    out.push('\n');
    out.push_str("<!-- Generated by `cargo run -p designos-mcp --bin gen-tool-docs`. Do not edit by hand. -->\n\n");
    out.push_str(&format!("| Tool (`{}` total) | Mode | Risk | Required Args | Description |\n", snapshots.len()));
    out.push_str("| --- | --- | --- | --- | --- |\n");
    for tool in snapshots {
        let read_only = tool.annotations.get("readOnlyHint").and_then(Value::as_bool).unwrap_or(false);
        let mode = if read_only { "read-only" } else { "mutating" };
        let tier = tool.meta.get("risk_tier").and_then(Value::as_str).unwrap_or("missing");
        let required = tool.required_args();
        let req =
            if required.is_empty() { "—".to_string() } else { required.iter().map(|r| format!("`{}`", escape_md_cell(r))).collect::<Vec<_>>().join(", ") };
        out.push_str(&format!(
            "| `{}` | {} | {} | {} | {} |\n",
            escape_md_cell(&tool.name),
            mode,
            escape_md_cell(tier),
            req,
            escape_md_cell(&tool.description),
        ));
    }
    out.push_str(END_MARKER);
    out
}

pub fn replace_marked_block(content: &str, generated_block: &str) -> Result<String, String> {
    let begin_idx = content.find(BEGIN_MARKER).ok_or_else(|| format!("missing `{BEGIN_MARKER}` marker"))?;
    let end_rel = content[begin_idx..].find(END_MARKER).ok_or_else(|| format!("missing `{END_MARKER}` marker after begin marker"))?;
    let end_idx = begin_idx + end_rel + END_MARKER.len();

    let mut updated = String::with_capacity(content.len() + generated_block.len());
    updated.push_str(&content[..begin_idx]);
    updated.push_str(generated_block);
    updated.push_str(&content[end_idx..]);
    Ok(updated)
}

/// `content` with its `"version"` and every "N-tool MCP server" brought up to date, and nothing else touched.
pub fn render_plugin_manifest(content: &str, tool_count: usize, version: &str) -> Result<String, String> {
    const TOOLS: &str = "-tool MCP server";
    const VERSION: &str = "\"version\": \"";

    let mut parts = content.split(TOOLS);
    let mut updated = parts.next().unwrap_or_default().to_string();
    let mut counts = 0;
    for rest in parts {
        let before = updated.trim_end_matches(|c: char| c.is_ascii_digit()).len();
        if before == updated.len() {
            return Err(format!("no number before \"{TOOLS}\""));
        }
        updated.truncate(before);
        updated.push_str(&format!("{tool_count}{TOOLS}{rest}"));
        counts += 1;
    }
    if counts == 0 {
        return Err(format!("no \"N{TOOLS}\" to update"));
    }
    match (updated.find(VERSION).map(|i| i + VERSION.len()), updated.matches("\"version\"").count()) {
        (Some(start), 1) => {
            let len = updated[start..].find('"').ok_or("unterminated version")?;
            updated.replace_range(start..start + len, version);
        }
        (None, 0) => {}
        (_, count) => return Err(format!("expected one version written as `{VERSION}…\"`, found {count} in some form")),
    }
    Ok(updated)
}

pub fn render_parity_markdown(snapshots: &[ToolSnapshot], parity: &ParityFile) -> String {
    let implemented_count = parity.rows.iter().filter(|r| r.status == "implemented").count();
    let task_count = parity.rows.iter().filter(|r| r.status == "task").count();
    let excluded_count = parity.rows.iter().filter(|r| r.status == "excluded").count();

    let mut out = String::new();
    out.push_str("# DESIGN:OS Studio MCP Tool Catalog & Figma Parity Matrix\n\n");
    out.push_str("<!-- Generated by `cargo run -p designos-mcp --bin gen-tool-docs`. Do not edit by hand. -->\n\n");
    out.push_str(&format!(
        "- **Studio Declared MCP Tools**: `{}` (`5` session tools + `{}` engine tools) + `{}` legacy aliases\n",
        snapshots.len(),
        designos_mcp::engine::tools().len(),
        designos_mcp::engine::ALIASES.len()
    ));
    out.push_str(&format!("- **Figma MCP Reference**: <{}> (retrieved `{}`)\n", parity.figma_docs_url, parity.retrieved));
    out.push_str(&format!(
        "- **Figma Surface Coverage**: `{}` total (`{}` core + `{}` Weave) — `{}` implemented, `{}` tracked by roadmap task, `{}` excluded by owner ruling\n\n",
        parity.rows.len(),
        parity.core_tools,
        parity.weave_tools,
        implemented_count,
        task_count,
        excluded_count
    ));

    out.push_str("## 1. DESIGN:OS Studio Declared Tools\n\n");
    out.push_str("### Risk tiers\n\n");
    out.push_str("Each tool takes the tier of the most severe effect a call can have. The tiers are read < additive < modify < destructive < external.\n\n");
    out.push_str("`readOnlyHint` is true only for read. `destructiveHint` follows `RiskTier::destructive()` and is true for every tier except read and additive. `openWorldHint` is true only for external.\n\n");
    out.push_str("`designos_open_file` and `designos_new_document` are additive because discarding unsaved work requires an explicit `discard_changes: true` opt-in. Without that opt-in, a dirty session refuses the call.\n\n");
    out.push_str(&render_tools_markdown_block(snapshots));
    out.push_str("\n\n### Compatibility Aliases (`Engine::ALIASES`)\n\n");
    out.push_str("| Alias | Canonical Tool |\n");
    out.push_str("| --- | --- |\n");
    for &alias in designos_mcp::engine::ALIASES {
        let canonical = match alias {
            "export_fig_file" => "designos_export_fig_file",
            "get_guidelines" => "designos_get_guidelines",
            "get_metadata" => "designos_get_metadata",
            "query_nodes" => "designos_query_xpath",
            "check_design" => "designos_lint",
            other => other,
        };
        out.push_str(&format!("| `{}` | `{}` |\n", escape_md_cell(alias), escape_md_cell(canonical)));
    }

    out.push_str("\n## 2. Figma MCP Parity Matrix\n\n");
    out.push_str("| # | Figma Tool | Status | Studio Tool / Task / Ruling | Notes |\n");
    out.push_str("| --- | --- | --- | --- | --- |\n");
    for (idx, row) in parity.rows.iter().enumerate() {
        let target = match row.status.as_str() {
            "implemented" => row.studio_tool.as_deref().map(|s| format!("`{}`", escape_md_cell(s))).unwrap_or_else(|| "—".to_string()),
            "task" => row.task_id.as_deref().map(|t| format!("`{}`", escape_md_cell(t))).unwrap_or_else(|| "—".to_string()),
            "excluded" => row.reason.as_deref().map(escape_md_cell).unwrap_or_else(|| "—".to_string()),
            other => escape_md_cell(other),
        };
        let note = row.note.as_deref().or(row.reason.as_deref()).map(escape_md_cell).unwrap_or_else(|| "—".to_string());
        out.push_str(&format!("| {} | `{}` | `{}` | {} | {} |\n", idx + 1, escape_md_cell(&row.figma_tool), escape_md_cell(&row.status), target, note,));
    }

    out.push_str("\n## 3. Loop detection\n\n");
    out.push_str(
        "`LOOP_SUSPECTED` on a repeated identical successful read-only call is a top-level `warning` object `{code, message, next_step, safe_to_retry: false}` on the unchanged result. The same detector returns a named tool error (`safe_to_retry: false`) for a repeated identical failing call (read-only or mutating), a repeated identical mutating call, a write tool failing with the same code, or a ping-pong that ends on a write. A first mutating call that actually changes the document has a different result and resets the window, so K identical no-op results after that fire on the Kth of those no-ops. Thresholds are `DESIGNOS_LOOP_GUARD_K` (default 3) and `DESIGNOS_LOOP_GUARD_N` hashed records (default 20), one window per session, cleared on reconnect, on a document revision change, and by a different call. The detector never mutates the document and never kills the session.\n",
    );
    out.push_str("\n## 4. MCP error kinds\n\n");
    out.push_str("Each catalogue `ErrorCode` has a default `error_kind`. `retryable`: fix the arguments and call again. `fatal`: this call cannot succeed. `needs_human`: stop and ask the user; do not retry or work around.\n\n");
    out.push_str("| Code | error_kind | Status |\n");
    out.push_str("| --- | --- | --- |\n");
    for code in designos_mcp::tools::errors::ErrorCode::ALL {
        let status = if code.is_reserved() { "reserved" } else { "active" };
        out.push_str(&format!("| `{}` | `{}` | {} |\n", escape_md_cell(code.as_str()), escape_md_cell(code.default_kind().as_str()), status));
    }
    out.push_str("\n`reserved` codes are kept in the registry but no tool call emits them today. `APPROVAL_TIMEOUT` is reserved because the Ask-mode approval hook exits 0 on timeout and the agent CLI shows its own prompt. `ANOTHER_WINDOW_OWNS_SESSION` is reserved because it surfaces only through `fallback_lock_outcome` in `crates/designos-app/src/agent_sessions.rs`, which Studio shows as the `ANOTHER_WINDOW_OWNS_SESSION_MSG` status line, not as a tool error. `APPROVAL_DENIED` is active: the hook deny message carries it so the agent stops. `designos_open_file` returns `UNSUPPORTED_FILE_TYPE` for a file whose extension is not importable and whose content is not native design JSON; `designos_save_file` returns `UNSUPPORTED_EXTENSION` for a wrong output extension.\n");

    out
}

#[allow(dead_code)]
fn main() {
    let root = repo_root();
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));

    let snapshots = build_tool_snapshots();
    let snapshot_json = render_tools_snapshot_json(&snapshots);
    let snapshot_path = crate_dir.join("tests/snapshots/tools.json");
    if let Some(parent) = snapshot_path.parent() {
        fs::create_dir_all(parent).expect("create tests/snapshots dir");
    }
    fs::write(&snapshot_path, snapshot_json).expect("write tests/snapshots/tools.json");

    let parity_path = crate_dir.join("parity/figma-mcp-parity.json");
    let parity_raw = fs::read_to_string(&parity_path).expect("read parity/figma-mcp-parity.json");
    let parity: ParityFile = serde_json::from_str(&parity_raw).expect("parse parity/figma-mcp-parity.json");

    let parity_md = render_parity_markdown(&snapshots, &parity);
    let parity_doc_path = root.join("docs/mcp-parity.md");
    if let Some(parent) = parity_doc_path.parent() {
        fs::create_dir_all(parent).expect("create docs dir");
    }
    fs::write(&parity_doc_path, parity_md).expect("write docs/mcp-parity.md");

    let block = render_tools_markdown_block(&snapshots);
    for rel in DOC_TARGETS {
        let path = root.join(rel);
        let original = fs::read_to_string(&path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        let updated = replace_marked_block(&original, &block).unwrap_or_else(|e| panic!("failed to update {}: {e}", path.display()));
        fs::write(&path, updated).unwrap_or_else(|e| panic!("failed to write {}: {e}", path.display()));
    }

    for rel in PLUGIN_MANIFESTS {
        let path = root.join(rel);
        let original = fs::read_to_string(&path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        let updated = render_plugin_manifest(&original, snapshots.len(), env!("CARGO_PKG_VERSION")).unwrap_or_else(|e| panic!("failed to update {rel}: {e}"));
        fs::write(&path, updated).unwrap_or_else(|e| panic!("failed to write {}: {e}", path.display()));
    }

    let rules_md = designos_mcp::rules::generate_default_rules_pack().expect("generate default rules pack");
    let generated_rules_path = crate_dir.join("generated/rules.md");
    if let Some(parent) = generated_rules_path.parent() {
        fs::create_dir_all(parent).expect("create generated dir");
    }
    fs::write(&generated_rules_path, &rules_md).expect("write crates/designos-mcp/generated/rules.md");

    let skill_rules_path = root.join("skills/design-os-studio/rules.md");
    if let Some(parent) = skill_rules_path.parent() {
        fs::create_dir_all(parent).expect("create skills/design-os-studio dir");
    }
    fs::write(&skill_rules_path, &rules_md).expect("write skills/design-os-studio/rules.md");
}
