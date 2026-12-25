//! A large `.fig` opens with the pages nobody looked at left unloaded: the component instances on them are still empty.
//! A reply that covers the whole document says so, because its counts leave out the layers inside those instances.
#![allow(clippy::result_large_err)]

use designos_fig::testkit::deferred_pages_fig;
use designos_mcp::{rules::EnabledToolsConfig, server::Session};
use serde_json::{json, Value};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("designos-mcp-unloaded-pages-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("kit.fig"), deferred_pages_fig()).unwrap();
        Self(dir)
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn count_of_labels(session: &mut Session) -> Value {
    session.call("designos_list_nodes", json!({ "query": "Label", "limit": 1 })).unwrap()
}

#[test]
fn a_reply_about_the_whole_document_says_that_pages_are_not_loaded_and_how_to_load_them() {
    let ws = Workspace::new();
    let mut session = Session::new(&ws.0).unwrap();
    let opened = session.call("designos_open_file", json!({ "path": "kit.fig" })).unwrap();

    let before = count_of_labels(&mut session);
    let document = session.call("designos_get_document", json!({})).unwrap();
    for (what, reply) in [("open", &opened), ("get_document", &document), ("list_nodes", &before)] {
        assert_eq!(reply["pages_not_loaded"], 1, "{what}: {reply}");
        let warning = reply["warnings"][0].as_str().unwrap_or_else(|| panic!("{what} has no warning: {reply}"));
        assert!(warning.contains("not loaded") && warning.contains("designos_get_node"), "{what}: {warning}");
    }

    for page in document["pages"].as_array().unwrap() {
        session.call("designos_get_node", json!({ "node_id": page["node_id"] })).unwrap();
    }

    let after = count_of_labels(&mut session);
    let loaded = session.call("designos_get_document", json!({})).unwrap();
    assert_eq!((before["total"].as_u64(), after["total"].as_u64()), (Some(1), Some(3)), "the two labels on the unloaded page were missing from the total");
    assert!(loaded["node_count"].as_u64() > document["node_count"].as_u64(), "the layers inside the instances were missing from the count");
    for (what, reply) in [("get_document", &loaded), ("list_nodes", &after)] {
        assert!(reply.get("pages_not_loaded").is_none() && reply.get("warnings").is_none(), "{what} is complete: {}", reply["warnings"]);
    }
}

#[test]
fn a_reply_about_one_loaded_page_or_a_small_document_carries_no_notice() {
    let ws = Workspace::new();
    let mut session = Session::new(&ws.0).unwrap();
    let opened = session.call("designos_open_file", json!({ "path": "kit.fig" })).unwrap();
    let page = opened["pages"][2]["node_id"].clone();
    let children = session.call("designos_list_nodes", json!({ "parent_id": page })).unwrap();
    assert!(children.get("pages_not_loaded").is_none() && children.get("warnings").is_none(), "{children}");

    session.call("designos_new_document", json!({ "name": "Small" })).unwrap();
    for tool in ["designos_get_document", "designos_list_nodes"] {
        let reply = session.call(tool, json!({})).unwrap();
        assert!(reply.get("pages_not_loaded").is_none() && reply.get("warnings").is_none(), "{tool}: {reply}");
    }
}

#[test]
fn the_notice_stands_next_to_the_warning_about_an_unknown_tool_name() {
    let ws = Workspace::new();
    let mut session = Session::new(&ws.0).unwrap();
    session.set_enabled_tools_config(EnabledToolsConfig::from_mcp_config_json(
        r#"{"designos":{"enabled_tools":["designos_open_file","designos_get_document","designos_no_such_tool"]}}"#,
    ));
    let opened = session.call("designos_open_file", json!({ "path": "kit.fig" })).unwrap();
    let warnings: Vec<&str> = opened["warnings"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(warnings.iter().any(|w| w.contains("not loaded")) && warnings.iter().any(|w| w.contains("designos_no_such_tool")), "{warnings:?}");
}
