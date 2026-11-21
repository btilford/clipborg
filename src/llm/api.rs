//! The api backend: a prompt run that is one streamed HTTPS request instead of
//! a subprocess.
//!
//! Both provider kinds speak Server-Sent Events off the same `Read` — lines, a
//! `data: ` prefix, a blank line between frames — so the transport is shared and
//! only the frame shape differs. Each kind's parser yields the same `Delta`,
//! which is the whole point: the TUI and the IPC server never learn which
//! backend produced a token.
//!
//! Nothing here logs a key, a prompt, or a completion. A clip is the one thing a
//! clipboard manager must not leak, and the key must never reach argv — same
//! reasoning that already makes harness delivery default to stdin.
use anyhow::{Context, Result, bail};
use std::io::{BufRead, BufReader, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use super::{ApiTarget, ProviderKind};

/// One step of a streaming completion. Both provider kinds normalize to this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delta {
    Text(String),
    Done,
    Error(String),
}

/// The request body. Deliberately offers no sampling knobs: `temperature`,
/// `top_p` and `top_k` are rejected outright on current Anthropic models, and a
/// knob that 400s on the default model is not a knob. `thinking` is likewise
/// omitted — it is opt-in on every model that supports it, the models that
/// don't reject it, and a question ("summarize this clip") wants the first
/// token now, not a reasoning pass first. Thinking work belongs on a harness.
fn request_body(target: &ApiTarget, prompt: &str) -> serde_json::Value {
    let max_tokens = target.provider.max_tokens;
    match target.provider.kind {
        ProviderKind::Anthropic => serde_json::json!({
            "model": target.model,
            "max_tokens": max_tokens,
            "stream": true,
            "messages": [{ "role": "user", "content": prompt }],
        }),
        ProviderKind::Openai => serde_json::json!({
            "model": target.model,
            "max_tokens": max_tokens,
            "stream": true,
            "messages": [{ "role": "user", "content": prompt }],
        }),
    }
}

/// Ask a provider which models it can run. Both kinds answer the same shape —
/// `GET .../models` → `{"data": [{"id": …}]}` — which is also what Ollama and
/// vLLM serve, so a local provider lists whatever has actually been pulled.
///
/// Ids only. A display name is the provider's opinion about presentation, and
/// the id is the one thing a run needs.
pub fn fetch_models(provider: &super::Provider, timeout: Duration) -> Result<Vec<String>> {
    let base = provider.base_url().trim_end_matches('/');
    let url = match provider.kind {
        ProviderKind::Anthropic => format!("{base}/v1/models"),
        ProviderKind::Openai => format!("{base}/models"),
    };
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .build()
        .into();
    let key = provider.key()?;
    let request = match provider.kind {
        ProviderKind::Anthropic => agent
            .get(&url)
            .header("x-api-key", key)
            .header("anthropic-version", "2023-06-01"),
        ProviderKind::Openai => agent
            .get(&url)
            .header("authorization", &format!("Bearer {key}")),
    };
    let mut response = request
        .call()
        .with_context(|| format!("llm provider {}: listing models", provider.id))?;

    let status = response.status();
    let body = response
        .body_mut()
        .read_to_string()
        .context("reading model list")?;
    if !status.is_success() {
        bail!(
            "llm provider {} returned {} listing models: {}",
            provider.id,
            status.as_u16(),
            super::excerpt(&body)
        );
    }
    let v: serde_json::Value = serde_json::from_str(&body).context("parsing model list")?;
    let models: Vec<String> = v
        .get("data")
        .and_then(|d| d.as_array())
        .map(|rows| {
            rows.iter()
                .filter_map(|m| m.get("id")?.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    if models.is_empty() {
        bail!("llm provider {} listed no models", provider.id);
    }
    Ok(models)
}

fn endpoint(target: &ApiTarget) -> String {
    let base = target.provider.base_url().trim_end_matches('/');
    match target.provider.kind {
        ProviderKind::Anthropic => format!("{base}/v1/messages"),
        // The openai-shaped `base_url` already ends in the version segment
        // (`.../v1`), which is what Ollama, vLLM and OpenRouter all publish.
        ProviderKind::Openai => format!("{base}/chat/completions"),
    }
}

/// Open the stream and pump `Delta`s down `tx` until the completion ends, the
/// caller cancels, or the request times out. Returns an error only for failures
/// the stream itself can't express (connect, auth, a non-2xx status).
fn stream_to(
    target: &ApiTarget,
    prompt: &str,
    timeout: Duration,
    cancel: &AtomicBool,
    tx: &Sender<Delta>,
) -> Result<()> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        // A stalled stream has no child process to kill, so the global timeout
        // is the only thing that ends it if the provider goes quiet mid-body.
        .timeout_global(Some(timeout))
        // Surface the provider's own error body instead of a bare status code.
        .http_status_as_error(false)
        .build()
        .into();

    let url = endpoint(target);
    let body = request_body(target, prompt);
    let key = target.provider.key()?;

    let request = match target.provider.kind {
        ProviderKind::Anthropic => agent
            .post(&url)
            .header("x-api-key", key)
            .header("anthropic-version", "2023-06-01"),
        ProviderKind::Openai => agent
            .post(&url)
            .header("authorization", &format!("Bearer {key}")),
    };
    let mut response = request
        .header("accept", "text/event-stream")
        .send_json(&body)
        .with_context(|| format!("llm api request to provider {}", target.provider.id))?;

    let status = response.status();
    if !status.is_success() {
        let mut body = String::new();
        let _ = response.body_mut().as_reader().read_to_string(&mut body);
        bail!(
            "llm api provider {} returned {}: {}",
            target.provider.id,
            status.as_u16(),
            super::excerpt(&body)
        );
    }

    read_stream(
        target.provider.kind,
        BufReader::new(response.body_mut().as_reader()),
        cancel,
        tx,
    )
}

/// Parse SSE off `reader`, sending each normalized `Delta`. Split out from the
/// HTTP call so the frame parsers can be tested against captured bytes with no
/// network in the loop.
fn read_stream<R: BufRead>(
    kind: ProviderKind,
    mut reader: R,
    cancel: &AtomicBool,
    tx: &Sender<Delta>,
) -> Result<()> {
    let mut line = String::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            bail!("llm run cancelled");
        }
        line.clear();
        if reader.read_line(&mut line).context("reading llm stream")? == 0 {
            break; // Body ended without a terminator frame; treat it as done.
        }
        // Everything that isn't a `data:` payload — the `event:` line, blank
        // separators, comment heartbeats — carries no information the frame
        // itself doesn't repeat in its `type`.
        let Some(payload) = line.trim_end().strip_prefix("data:") else {
            continue;
        };
        match parse_frame(kind, payload.trim()) {
            Some(Delta::Done) => {
                let _ = tx.send(Delta::Done);
                return Ok(());
            }
            Some(delta) => {
                // A dropped receiver means the UI is gone; stop reading rather
                // than draining a completion nobody will see.
                if tx.send(delta).is_err() {
                    return Ok(());
                }
            }
            None => {}
        }
    }
    let _ = tx.send(Delta::Done);
    Ok(())
}

/// One `data:` payload to at most one `Delta`. Frames that carry no text and no
/// terminal signal (`message_start`, `ping`, usage updates) are `None`.
fn parse_frame(kind: ProviderKind, data: &str) -> Option<Delta> {
    if data.is_empty() {
        return None;
    }
    match kind {
        ProviderKind::Openai => {
            if data == "[DONE]" {
                return Some(Delta::Done);
            }
            let v: serde_json::Value = serde_json::from_str(data).ok()?;
            if let Some(msg) = v.pointer("/error/message").and_then(|m| m.as_str()) {
                return Some(Delta::Error(msg.to_string()));
            }
            let text = v.pointer("/choices/0/delta/content")?.as_str()?;
            (!text.is_empty()).then(|| Delta::Text(text.to_string()))
        }
        ProviderKind::Anthropic => {
            let v: serde_json::Value = serde_json::from_str(data).ok()?;
            match v.get("type")?.as_str()? {
                "content_block_delta" => {
                    let delta = v.get("delta")?;
                    // `thinking_delta` and `input_json_delta` share this frame;
                    // only text is ours.
                    if delta.get("type")?.as_str()? != "text_delta" {
                        return None;
                    }
                    let text = delta.get("text")?.as_str()?;
                    (!text.is_empty()).then(|| Delta::Text(text.to_string()))
                }
                "message_stop" => Some(Delta::Done),
                "error" => Some(Delta::Error(
                    v.pointer("/error/message")
                        .and_then(|m| m.as_str())
                        .unwrap_or("unknown error")
                        .to_string(),
                )),
                _ => None,
            }
        }
    }
}

/// Run a composed prompt against a provider on a worker thread, streaming the
/// completion back. The receiver always terminates: every path ends in exactly
/// one `Done` or one `Error`, so a caller can loop until the channel closes
/// without a second liveness check.
pub fn run_prompt_streaming(
    target: ApiTarget,
    prompt: String,
    timeout: Duration,
    cancel: Arc<AtomicBool>,
) -> Receiver<Delta> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        if let Err(e) = stream_to(&target, &prompt, timeout, &cancel, &tx) {
            let _ = tx.send(Delta::Error(format!("{e:#}")));
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::Provider;

    fn target(kind: ProviderKind) -> ApiTarget {
        ApiTarget {
            provider: Provider {
                id: "p".into(),
                kind,
                base_url: None,
                api_key: "k".into(),
                discover: false,
                models: vec!["m".into()],
                model: None,
                max_tokens: 1024,
            },
            model: "m".into(),
        }
    }

    /// A keyless run ends in one `Error` naming the provider — not a 401 from the far end.
    #[test]
    fn a_run_with_an_empty_key_errors_naming_the_provider() {
        let mut t = target(ProviderKind::Openai);
        t.provider.api_key = String::new();
        t.provider.base_url = Some("http://127.0.0.1:1/v1".into());
        let rx = run_prompt_streaming(
            t,
            "hi".into(),
            Duration::from_millis(50),
            Arc::new(AtomicBool::new(false)),
        );
        let deltas: Vec<Delta> = rx.iter().collect();
        assert_eq!(deltas.len(), 1, "{deltas:?}");
        let Delta::Error(msg) = &deltas[0] else {
            panic!("expected an error: {deltas:?}");
        };
        assert!(msg.contains("llm provider p has an empty api_key"), "{msg}");
    }

    fn collect(kind: ProviderKind, sse: &str) -> Vec<Delta> {
        let (tx, rx) = channel();
        let cancel = AtomicBool::new(false);
        read_stream(kind, BufReader::new(sse.as_bytes()), &cancel, &tx).unwrap();
        drop(tx);
        rx.iter().collect()
    }

    #[test]
    fn anthropic_frames_yield_text_then_done() {
        let sse = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\"}}\n",
            "\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\"}}\n",
            "\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"lo\"}}\n",
            "\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n",
            "\n",
        );
        assert_eq!(
            collect(ProviderKind::Anthropic, sse),
            vec![
                Delta::Text("Hel".into()),
                Delta::Text("lo".into()),
                Delta::Done
            ]
        );
    }

    #[test]
    fn anthropic_ignores_thinking_deltas() {
        let sse = concat!(
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"hmm\"}}\n",
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n",
            "data: {\"type\":\"message_stop\"}\n",
        );
        assert_eq!(
            collect(ProviderKind::Anthropic, sse),
            vec![Delta::Text("hi".into()), Delta::Done]
        );
    }

    #[test]
    fn anthropic_error_frame_becomes_error_delta() {
        let sse = "data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n";
        assert_eq!(
            collect(ProviderKind::Anthropic, sse),
            vec![Delta::Error("Overloaded".into()), Delta::Done]
        );
    }

    #[test]
    fn openai_frames_terminate_on_done_sentinel() {
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"\"}}]}\n",
            "\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"one \"}}]}\n",
            "\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"two\"}}]}\n",
            "\n",
            "data: [DONE]\n",
            "\n",
        );
        assert_eq!(
            collect(ProviderKind::Openai, sse),
            vec![
                Delta::Text("one ".into()),
                Delta::Text("two".into()),
                Delta::Done
            ]
        );
    }

    #[test]
    fn stream_that_ends_without_a_terminator_still_completes() {
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n";
        assert_eq!(
            collect(ProviderKind::Openai, sse),
            vec![Delta::Text("x".into()), Delta::Done]
        );
    }

    #[test]
    fn cancel_stops_the_stream() {
        let (tx, _rx) = channel();
        let cancel = AtomicBool::new(true);
        let sse = "data: {\"type\":\"message_stop\"}\n";
        let err = read_stream(
            ProviderKind::Anthropic,
            BufReader::new(sse.as_bytes()),
            &cancel,
            &tx,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("cancelled"));
    }

    #[test]
    fn endpoints_default_per_kind() {
        assert_eq!(
            endpoint(&target(ProviderKind::Anthropic)),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(
            endpoint(&target(ProviderKind::Openai)),
            "https://api.openai.com/v1/chat/completions"
        );
        let mut local = target(ProviderKind::Openai);
        local.provider.base_url = Some("http://localhost:11434/v1/".into());
        assert_eq!(
            endpoint(&local),
            "http://localhost:11434/v1/chat/completions"
        );
    }

    #[test]
    fn request_body_offers_no_sampling_knobs() {
        let body = request_body(&target(ProviderKind::Anthropic), "hi");
        assert_eq!(body["stream"], serde_json::json!(true));
        assert_eq!(body["max_tokens"], serde_json::json!(1024));
        assert_eq!(body["messages"][0]["content"], serde_json::json!("hi"));
        for knob in ["temperature", "top_p", "top_k", "thinking"] {
            assert!(body.get(knob).is_none(), "{knob} must not be sent");
        }
    }
}
