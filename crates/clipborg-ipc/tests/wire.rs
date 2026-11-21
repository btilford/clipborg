//! Pins the wire format against literal JSON. The QuickShell dialog speaks this protocol
//! from QML and links none of these types, so a rename here would break it silently;
//! these tests are what make that loud.

use clipborg_ipc::*;
use serde_json::{Value, json};

fn wire(req: &Request) -> Value {
    serde_json::to_value(req).unwrap()
}

#[test]
fn list_request_omits_unset_fields() {
    let req = Request::List(ListReq {
        query: Some("foo".into()),
        category: Some("image,image-path".into()),
        limit: Some(100),
        ..Default::default()
    });
    assert_eq!(
        wire(&req),
        json!({"op": "list", "query": "foo", "category": "image,image-path", "limit": 100})
    );
}

#[test]
fn entry_ops_carry_the_id() {
    assert_eq!(
        wire(&Request::Copy(EntryReq::id(7))),
        json!({"op": "copy", "id": 7})
    );
    assert_eq!(
        wire(&Request::Get(EntryReq::id(7))),
        json!({"op": "get", "id": 7})
    );
    assert_eq!(
        wire(&Request::Pin(EntryReq {
            id: Some(3),
            pin_mode: Some("until".into()),
            expires_at: Some(99),
            ..Default::default()
        })),
        json!({"op": "pin", "id": 3, "pin_mode": "until", "expires_at": 99})
    );
}

#[test]
fn unit_and_text_ops() {
    assert_eq!(wire(&Request::Config), json!({"op": "config"}));
    assert_eq!(wire(&Request::Subscribe), json!({"op": "subscribe"}));
    assert_eq!(wire(&Request::Registers), json!({"op": "registers"}));
    assert_eq!(
        wire(&Request::CopyText { text: "hi".into() }),
        json!({"op": "copy_text", "text": "hi"})
    );
    assert_eq!(
        wire(&Request::LlmPrompts(EntryReq::id(1))),
        json!({"op": "llm_prompts", "id": 1})
    );
}

#[test]
fn delete_request_omits_false_flags() {
    let req = Request::Delete(DeleteReq {
        ids: vec![1, 2],
        ..Default::default()
    });
    assert_eq!(wire(&req), json!({"op": "delete", "ids": [1, 2]}));
}

/// What the daemon does with a request: read the per-op struct out of the whole object,
/// `op` and all. Unknown keys (`op` itself) must be tolerated.
#[test]
fn daemon_side_decoding_tolerates_op_and_missing_keys() {
    let r: ListReq = serde_json::from_value(json!({"op": "list"})).unwrap();
    assert_eq!(r, ListReq::default());
    let r: DeleteReq =
        serde_json::from_value(json!({"op": "delete", "app": "firefox", "dry_run": true})).unwrap();
    assert_eq!(r.app.as_deref(), Some("firefox"));
    assert!(r.dry_run && !r.all);
}

#[test]
fn list_response_decodes_without_content() {
    let v = json!({"entries": [{
        "id": 1, "hash": "h", "kind": "text", "category": "url", "preview": "https://x",
        "image_path": null, "image_mime": null, "app_class": "ghostty", "window_title": "",
        "source": "wayland", "file_path": null, "filetype": null, "line_range": null,
        "register": null, "pin_mode": "none", "expires_at": null, "created_at": 1,
        "modified_at": 1, "last_used_at": 1, "use_count": 1
    }]});
    let r: ListResp = serde_json::from_value(v).unwrap();
    assert_eq!(r.entries[0].content, None);
    assert_eq!(r.entries[0].category, "url");
    // And `content: None` is left off the wire, as `list` has always sent it.
    let back = serde_json::to_value(&r.entries[0]).unwrap();
    assert!(back.get("content").is_none());
}

#[test]
fn config_features_default_on() {
    let c: ConfigResp = serde_json::from_value(json!({
        "features": {"pinning": false, "llm": {"enabled": false, "tmux": true}},
        "capture": {}, "theme": {"warm_base": false, "pin_accent": true}
    }))
    .unwrap();
    assert!(!c.feature("pinning"));
    assert!(!c.feature("llm"));
    assert!(c.feature("llm.tmux"));
    assert!(c.feature("registers"), "unknown = on");
    assert!(!c.theme.warm_base);
}

#[test]
fn subscribe_events() {
    let e: Event = serde_json::from_value(json!({"event": "changed"})).unwrap();
    assert_eq!(e, Event::Changed);
}

#[test]
fn insert_and_inspect() {
    let req = Request::Insert(InsertReq {
        text: "out".into(),
        source: Some("gui-command".into()),
        filetype: None,
    });
    assert_eq!(
        wire(&req),
        json!({"op": "insert", "text": "out", "source": "gui-command"})
    );
    assert_eq!(
        wire(&Request::Inspect(EntryReq::id(4))),
        json!({"op": "inspect", "id": 4})
    );
    let r: InsertResp =
        serde_json::from_value(json!({"ok": true, "skipped": "gitlab-pat"})).unwrap();
    assert_eq!(r.skipped.as_deref(), Some("gitlab-pat"));
    let r: InspectResp = serde_json::from_value(json!({"secret": null})).unwrap();
    assert_eq!(r.secret, None);
}
