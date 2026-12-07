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

#[test]
fn llm_requests() {
    let run = LlmReq {
        id: Some(3),
        prompt: Some("summarize".into()),
        api: Some("anthropic/claude-haiku-4-5".into()),
        ..Default::default()
    };
    assert_eq!(
        wire(&Request::LlmStream(run)),
        json!({"op": "llm_stream", "id": 3, "prompt": "summarize", "api": "anthropic/claude-haiku-4-5"})
    );
    let tmux = LlmReq {
        id: Some(3),
        prompt: Some("explain".into()),
        harness: Some("claude".into()),
        mode: Some("tmux".into()),
        ..Default::default()
    };
    assert_eq!(
        wire(&Request::Llm(tmux)),
        json!({"op": "llm", "id": 3, "prompt": "explain", "harness": "claude", "mode": "tmux"})
    );
    assert_eq!(
        wire(&Request::LlmBackends(LlmReq {
            prompt: Some("explain".into()),
            ..Default::default()
        })),
        json!({"op": "llm_backends", "prompt": "explain"})
    );
    assert_eq!(
        wire(&Request::LlmInsert { text: "x".into() }),
        json!({"op": "llm_insert", "text": "x"})
    );
}

#[test]
fn llm_prompts_and_backends_responses() {
    let r: LlmPromptsResp = serde_json::from_value(json!({"prompts": [
        {"id": "summarize", "label": "Summarize", "available": true, "reason": null},
        {"id": "cloud", "label": "Cloud", "available": false, "reason": "no llm provider `x`"},
        {"id": "old", "label": "From an older daemon"}
    ]}))
    .unwrap();
    assert!(r.prompts[0].is_available());
    assert!(!r.prompts[1].is_available());
    assert_eq!(r.prompts[1].reason.as_deref(), Some("no llm provider `x`"));
    assert!(
        r.prompts[2].is_available(),
        "missing `available` = runnable"
    );

    let b: LlmBackendsResp = serde_json::from_value(json!({
        "backends": [
            {"kind": "harness", "key": "claude", "label": "Claude Code"},
            {"kind": "api", "key": "anthropic/claude-haiku-4-5", "label": "anthropic ▸ claude-haiku-4-5",
             "provider": "anthropic", "model": "claude-haiku-4-5"},
            {"kind": "carrier-pigeon", "key": "p", "label": "?"}
        ],
        "default_key": "claude"
    }))
    .unwrap();
    assert_eq!(b.backends[0].kind, LlmBackendKind::Harness);
    assert_eq!(b.backends[1].kind, LlmBackendKind::Api);
    assert_eq!(b.backends[1].model.as_deref(), Some("claude-haiku-4-5"));
    assert_eq!(b.backends[2].kind, LlmBackendKind::Unknown);
    assert_eq!(b.default_key, "claude");
}

#[test]
fn llm_run_responses() {
    let tmux: LlmResp = serde_json::from_value(json!({
        "ok": true, "entry_id": null, "copied": false, "tmux_session": "clipborg-llm-3", "output": null
    }))
    .unwrap();
    assert_eq!(tmux.tmux_session.as_deref(), Some("clipborg-llm-3"));
    let capture: LlmResp = serde_json::from_value(json!({
        "ok": true, "entry_id": 9, "copied": true, "tmux_session": null, "output": "answer"
    }))
    .unwrap();
    assert_eq!((capture.entry_id, capture.copied), (Some(9), true));
    assert_eq!(capture.output.as_deref(), Some("answer"));

    let ins: LlmInsertResp = serde_json::from_value(json!({"ok": true, "entry_id": 12})).unwrap();
    assert_eq!(ins.entry_id, Some(12));
}

#[test]
fn llm_stream_frames() {
    let f = |v: Value| serde_json::from_value::<LlmFrame>(v).unwrap();
    assert_eq!(
        f(json!({"event": "delta", "text": "hel"})),
        LlmFrame::Delta { text: "hel".into() }
    );
    assert_eq!(
        f(json!({"event": "error", "message": "timed out"})),
        LlmFrame::Error {
            message: "timed out".into()
        }
    );
    // A bare `done` (error path, or an empty answer) and a routed one.
    assert_eq!(
        f(json!({"event": "done"})),
        LlmFrame::Done {
            entry_id: None,
            copied: None
        }
    );
    assert_eq!(
        f(json!({"event": "done", "entry_id": null, "copied": true})),
        LlmFrame::Done {
            entry_id: None,
            copied: Some(true)
        }
    );
    assert_eq!(
        serde_json::to_value(LlmFrame::Delta { text: "x".into() }).unwrap(),
        json!({"event": "delta", "text": "x"})
    );
}

#[test]
fn llm_stream_unknown_events_decode() {
    // A newer daemon's event, with or without fields, is `Unknown` — not a decode error that
    // would end the stream as malformed.
    let f = |v: Value| serde_json::from_value::<LlmFrame>(v).unwrap();
    assert_eq!(f(json!({"event": "progress"})), LlmFrame::Unknown);
    assert_eq!(
        f(json!({"event": "tool_call", "name": "grep", "args": {"q": "x"}})),
        LlmFrame::Unknown
    );
    // The known events are unchanged by the catch-all.
    assert_eq!(
        f(json!({"event": "delta", "text": "x"})),
        LlmFrame::Delta { text: "x".into() }
    );
    // A frame with no `event` tag at all is still an error.
    assert!(serde_json::from_value::<LlmFrame>(json!({"text": "x"})).is_err());
}

#[test]
fn fetch_request() {
    assert_eq!(
        wire(&Request::Fetch(FetchReq {
            id: Some(4),
            ..Default::default()
        })),
        json!({"op": "fetch", "id": 4, "kind": "image"})
    );
    assert_eq!(
        wire(&Request::Fetch(FetchReq {
            id: Some(4),
            kind: FetchKind::Image,
            urls: vec!["https://h/a.png".into()],
            viewport: None,
        })),
        json!({"op": "fetch", "id": 4, "kind": "image", "urls": ["https://h/a.png"]})
    );
    // What the QML dialog sends decodes; a kind this build doesn't know is `Unknown`.
    let r: FetchReq = serde_json::from_value(json!({"id": 1})).unwrap();
    assert_eq!((r.id, r.kind), (Some(1), FetchKind::Image));
    let r: FetchReq = serde_json::from_value(json!({"id": 1, "kind": "hologram"})).unwrap();
    assert_eq!(r.kind, FetchKind::Unknown);
}

#[test]
fn fetch_response() {
    let r: FetchResp = serde_json::from_value(json!({"items": [
        {"url": "https://h/a.png", "path": "/data/images/remote/4/ab.png"},
        {"url": "http://10.0.0.1/b.png", "refused": "private address"}, // ip-gate-allow
        {"url": "https://h/c.png", "refused": "timed out", "from_the_future": 1}
    ]}))
    .unwrap();
    assert_eq!(
        r.path_for("https://h/a.png"),
        Some("/data/images/remote/4/ab.png")
    );
    assert_eq!(r.path_for("http://10.0.0.1/b.png"), None); // ip-gate-allow
    assert_eq!(r.items[1].refused.as_deref(), Some("private address"));
    assert_eq!(
        serde_json::to_value(&r.items[0]).unwrap(),
        json!({"url": "https://h/a.png", "path": "/data/images/remote/4/ab.png"})
    );
}

#[test]
fn config_serves_remote_modes() {
    let c: ConfigResp = serde_json::from_value(json!({
        "features": {}, "remote": {"preview_images": "ask", "page_thumbnails": "sideways"}
    }))
    .unwrap();
    assert_eq!(c.remote_mode("preview_images"), RemoteMode::Ask);
    // unknown value, missing key, and an old daemon with no `remote` at all: all off
    assert_eq!(c.remote_mode("page_thumbnails"), RemoteMode::Off);
    assert_eq!(c.remote_mode("media"), RemoteMode::Off);
    let old: ConfigResp = serde_json::from_value(json!({"features": {}})).unwrap();
    assert_eq!(old.remote_mode("preview_images"), RemoteMode::Off);
}

#[test]
fn page_thumb_fetch() {
    assert_eq!(
        wire(&Request::Fetch(FetchReq {
            id: Some(2),
            kind: FetchKind::PageThumb,
            viewport: Some(Viewport {
                width: 600,
                height: 450
            }),
            ..Default::default()
        })),
        json!({"op": "fetch", "id": 2, "kind": "page_thumb", "viewport": {"width": 600, "height": 450}})
    );
    let r: FetchResp = serde_json::from_value(json!({
        "items": [{"url": "https://h/", "path": "/c/1/ab.png"}],
        "page": {"title": "Hi", "site": "H", "description": "d"}
    }))
    .unwrap();
    let page = r.page.unwrap();
    assert_eq!(page.title.as_deref(), Some("Hi"));
    assert_eq!(page.site.as_deref(), Some("H"));
    // an image fetch's answer carries no `page`
    let r: FetchResp = serde_json::from_value(json!({"items": []})).unwrap();
    assert_eq!(r.page, None);
    assert_eq!(serde_json::to_value(&r).unwrap(), json!({"items": []}));
}

#[test]
fn media_fetch() {
    assert_eq!(
        wire(&Request::Fetch(FetchReq {
            id: Some(5),
            kind: FetchKind::Media,
            ..Default::default()
        })),
        json!({"op": "fetch", "id": 5, "kind": "media"})
    );
    let r: FetchResp = serde_json::from_value(json!({"items": [
        {"url": "https://h/v", "stream": "https://cdn.h/v.mp4"}
    ]}))
    .unwrap();
    assert_eq!(r.items[0].stream.as_deref(), Some("https://cdn.h/v.mp4"));
    assert_eq!(r.items[0].path, None);
    let c: ConfigResp = serde_json::from_value(json!({"remote": {"media": "ask"}})).unwrap();
    assert_eq!(c.remote_mode("media"), RemoteMode::Ask);
}

#[test]
fn meta_ops() {
    assert_eq!(
        wire(&Request::Meta(EntryReq::id(3))),
        json!({"op": "meta", "id": 3})
    );
    let edit = MetaEditReq {
        id: Some(3),
        set: [("title".to_string(), "T".to_string())].into(),
        tag_add: vec!["x".into()],
        ..Default::default()
    };
    assert_eq!(
        wire(&Request::MetaEdit(edit)),
        json!({"op": "meta_edit", "id": 3, "set": {"title": "T"}, "tag_add": ["x"]})
    );
    // What the QML dialog sends: only the keys it uses.
    let r: MetaEditReq =
        serde_json::from_value(json!({"op": "meta_edit", "id": 3, "unset": ["note"]})).unwrap();
    assert_eq!(r.unset, vec!["note".to_string()]);
    assert!(r.set.is_empty() && r.tag_add.is_empty());

    let resp: MetaResp = serde_json::from_value(json!({
        "rows": [{"key": "title", "value": "T", "source": "fetched", "updated_at": 9}],
        "tags": ["x"]
    }))
    .unwrap();
    assert_eq!(resp.rows[0].source, MetaSource::Fetched);
    assert_eq!(resp.tags, vec!["x".to_string()]);
}

#[test]
fn meta_refetch() {
    assert_eq!(
        wire(&Request::MetaRefetch(MetaRefetchReq {
            ids: vec![1, 2],
            queue: false,
        })),
        json!({"op": "meta_refetch", "ids": [1, 2]})
    );
    assert_eq!(
        wire(&Request::MetaRefetch(MetaRefetchReq {
            ids: vec![4],
            queue: true,
        })),
        json!({"op": "meta_refetch", "ids": [4], "queue": true})
    );
    let resp: MetaRefetchResp = serde_json::from_value(json!({
        "results": [{"id": 1, "changed": true}, {"id": 2, "changed": false, "error": "HTTP 404"}]
    }))
    .unwrap();
    assert!(resp.results[0].changed && resp.results[0].error.is_none());
    assert_eq!(resp.results[1].error.as_deref(), Some("HTTP 404"));
}

#[test]
fn entry_meta_and_tags_are_optional() {
    // An older daemon sends neither; an entry without any omits both.
    let e: Entry = serde_json::from_value(json!({
        "id": 1, "hash": "h", "kind": "text", "category": "url", "preview": "p",
        "image_path": null, "image_mime": null, "app_class": "", "window_title": "",
        "source": "clipboard", "file_path": null, "filetype": null, "line_range": null,
        "register": null, "pin_mode": "none", "expires_at": null, "created_at": 0,
        "modified_at": 0, "last_used_at": 0, "use_count": 1
    }))
    .unwrap();
    assert!(e.meta.is_empty() && e.tags.is_empty());
    let v = serde_json::to_value(&e).unwrap();
    assert!(v.get("meta").is_none() && v.get("tags").is_none());

    let mut e = e;
    e.meta.insert("title".into(), "  Page  ".into());
    e.tags.push("t".into());
    assert_eq!(e.title(), Some("Page"));
    let v = serde_json::to_value(&e).unwrap();
    assert_eq!(v["meta"], json!({"title": "  Page  "}));
    assert_eq!(v["tags"], json!(["t"]));
}

#[test]
fn list_filters_by_tag_and_subcategory() {
    let req = Request::List(ListReq {
        tag: Some("work".into()),
        subcategory: Some("video".into()),
        ..Default::default()
    });
    assert_eq!(
        wire(&req),
        json!({"op": "list", "tag": "work", "subcategory": "video"})
    );
    let r: ListReq =
        serde_json::from_value(json!({"op": "list", "subcategory": "video/youtube"})).unwrap();
    assert_eq!(r.subcategory.as_deref(), Some("video/youtube"));
    let c: ConfigResp = serde_json::from_value(json!({"remote": {"metadata": "on"}})).unwrap();
    assert_eq!(c.remote_mode("metadata"), RemoteMode::On);
}

/// `FetchItem` is flat JSON the QML dialog reads: `url` plus whichever one outcome key is set,
/// the others absent. The constructors must produce exactly these shapes.
#[test]
fn fetch_item_wire_shape() {
    let cases = [
        (
            FetchItem::fetched("https://h/a.png", "/c/a.png"),
            json!({"url": "https://h/a.png", "path": "/c/a.png"}),
        ),
        (
            FetchItem::refused("https://h/a.png", "private address"),
            json!({"url": "https://h/a.png", "refused": "private address"}),
        ),
        (
            FetchItem::streaming("https://h/v", "https://cdn/v.mp4"),
            json!({"url": "https://h/v", "stream": "https://cdn/v.mp4"}),
        ),
    ];
    for (item, want) in cases {
        assert_eq!(serde_json::to_value(&item).unwrap(), want);
        let back: FetchItem = serde_json::from_value(want).unwrap();
        assert_eq!(back, item);
    }
}
