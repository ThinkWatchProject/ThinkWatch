//! Responses capabilities without a lossless cross-dialect representation.
//! Inspect only protocol fields. A tool schema or user JSON can contain the same keys.
use serde_json::Value;
use tw_dialect::ir::Dialect;

use crate::error::GatewayError;

fn items<'a>(body: &'a Value, field: &str) -> &'a [Value] {
    body.get(field)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn persistent(body: &Value) -> Option<&Value> {
    body.pointer("/reasoning/experimental/persistent")
        .filter(|v| !v.is_null())
}

pub(super) fn requires_native(dialect: Dialect, body: &Value) -> bool {
    if dialect != Dialect::Responses {
        return false;
    }
    let native_tool = |v: &Value| {
        items(v, "tools")
            .iter()
            .any(|tool| matches!(tool["type"].as_str(), Some("clock" | "video_read")))
    };
    body["background"] == true
        || persistent(body).is_some()
        || native_tool(body)
        || items(body, "input")
            .iter()
            .any(|item| match item["type"].as_str() {
                Some("additional_tools") => native_tool(item),
                Some("configuration_update") => persistent(item).is_some(),
                Some(
                    "reasoning_deadline"
                    | "clock_call"
                    | "clock_call_output"
                    | "current_time_reminder"
                    | "video_read_call"
                    | "video_read_call_output"
                    | "video_metadata_call"
                    | "video_metadata_call_output",
                ) => true,
                _ => items(item, "content").iter().any(|part| {
                    matches!(
                        part["type"].as_str(),
                        Some("input_audio" | "input_video_reference")
                    )
                }),
            })
}

/// Configuration updates renew the deadline. A fixed effort must never be
/// injected into a persistent turn, including by a routing rule.
pub(super) fn long_running(body: &Value) -> Result<bool, GatewayError> {
    let input = items(body, "input");
    let updates = input.iter().filter(|v| v["type"] == "configuration_update");
    let configs = std::iter::once(body).chain(updates);
    let mut enabled = false;
    for config in configs {
        if let Some(options) = persistent(config) {
            if options["deadline"] != "24h" || !config["reasoning"]["effort"].is_null() {
                return Err(GatewayError::TransformError(
                    "Persistent reasoning requires deadline \"24h\" and no reasoning.effort."
                        .into(),
                ));
            }
            enabled = true;
        }
    }
    let clock = |v: &Value| items(v, "tools").iter().any(|t| t["type"] == "clock");
    if enabled
        && !clock(body)
        && !input
            .iter()
            .any(|v| v["type"] == "additional_tools" && clock(v))
    {
        return Err(GatewayError::TransformError(
            "Persistent reasoning requires the clock tool.".into(),
        ));
    }
    Ok(enabled)
}

/// Send the HTTP headers promptly. A non-streaming persistent caller gets
/// the terminal Responses object, with the stream's normal guards and usage.
pub(super) fn collect(response: axum::response::Response) -> axum::response::Response {
    use axum::body::{Body, Bytes};
    use axum::http::header;
    use futures::StreamExt;
    let (mut parts, body) = response.into_parts();
    parts.headers.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    let result = async move {
        let mut stream = body.into_data_stream();
        let mut decoder = tw_dialect::frame::Decoder::default();
        while let Some(Ok(chunk)) = stream.next().await {
            for frame in decoder.feed(&chunk) {
                let Ok(v) = serde_json::from_str::<Value>(&frame.data) else {
                    continue;
                };
                if matches!(
                    v["type"].as_str(),
                    Some("response.completed" | "response.failed" | "response.incomplete")
                ) {
                    return Ok::<_, std::io::Error>(Bytes::from(v["response"].to_string()));
                }
                if v["type"] == "error" {
                    return Ok(Bytes::from(frame.data));
                }
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "Missing terminal response",
        ))
    };
    axum::response::Response::from_parts(parts, Body::from_stream(futures::stream::once(result)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn persistent_updates_and_responses_lite_tools() {
        let mut body = json!({"input":[
            {"type":"additional_tools","tools":[{"type":"clock"}]},
            {"type":"configuration_update","reasoning":{"experimental":{"persistent":{"deadline":"24h"}}}}
        ]});
        assert!(requires_native(Dialect::Responses, &body));
        assert!(long_running(&body).unwrap());
        body["input"][1]["reasoning"]["effort"] = json!("max");
        assert!(long_running(&body).is_err());
        assert!(!requires_native(
            Dialect::Responses,
            &json!({"input":"input_audio",
            "tools":[{"type":"function","name":"clock","parameters":{"type":"input_audio"}}]})
        ));
    }

    #[test]
    fn persistent_requires_the_supported_deadline_and_clock() {
        let mut body = json!({"reasoning":{"experimental":{"persistent":{"deadline":"24h"}}}});
        assert!(long_running(&body).is_err());
        body["tools"] = json!([{"type":"clock"}]);
        assert!(long_running(&body).unwrap());
        body["reasoning"]["experimental"]["persistent"]["deadline"] = json!("72h");
        assert!(long_running(&body).is_err());
    }
}
