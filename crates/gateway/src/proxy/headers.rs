//! Header helpers shared by all three AI surfaces. Trace/session id
//! extraction follows the same validation envelope as the access-log
//! middleware and the MCP transport layer — keep all three in sync if
//! you change one.

use axum::http::HeaderMap;

/// Resolve the trace id for an AI request. Prefers a caller-supplied
/// `x-trace-id` header (length-bounded ASCII, no control chars) so a
/// client that wants its AI request linked with a follow-on MCP
/// tools/call can pin both legs to one id. Falls back to a UUID.
pub(super) fn resolve_trace_id(headers: &HeaderMap) -> String {
    headers
        .get("x-trace-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.len() <= 128 && s.chars().all(|c| !c.is_control()))
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string())
}

/// Resolve the multi-turn conversation id for an AI request from the
/// `x-session-id` header. Unlike `trace_id`, session_id is purely
/// optional — absent means the client isn't grouping turns, and we
/// store NULL so the ClickHouse `idx_session` bloom filter stays
/// selective for rows that do carry an id.
pub(super) fn resolve_session_id(headers: &HeaderMap) -> Option<String> {
    header_id(headers, "x-session-id")
}

/// The headers coding agents name their conversation in by themselves:
/// Codex's `session_id` (and its older `conversation_id`), Claude Code's,
/// OpenCode's. The same list the desktop gateway reads.
const CLIENT_SESSION_HEADERS: &[&str] = &[
    "session_id",
    "session-id",
    "conversation_id",
    "x-claude-code-session-id",
    "x-session-affinity",
    "x-opencode-session",
];

/// 识别请求所属会话，用于记住哪家上游持有其加密历史（`super::sealed`）：
/// 依次取 `x-session-id`、客户端自有会话头（如 Codex 的 `session_id` / `session-id`），
/// 最后在无会话头时取 Responses 请求体中的 `prompt_cache_key`（经与 `x-session-id`
/// 相同的合法性校验）。仅用于路由绑定，日志行仍保留 [`resolve_session_id`]。
pub(super) fn resolve_conversation_id(
    headers: &HeaderMap,
    prompt_cache_key: Option<&str>,
) -> Option<String> {
    resolve_session_id(headers)
        .or_else(|| {
            CLIENT_SESSION_HEADERS
                .iter()
                .find_map(|name| header_id(headers, name))
        })
        .or_else(|| prompt_cache_key.and_then(sanitize_id))
}

fn header_id(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .and_then(sanitize_id)
}

fn sanitize_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty() && trimmed.len() <= 128 && trimmed.chars().all(|c| !c.is_control()))
        .then(|| trimmed.to_string())
}

/// Build a `HeaderValue` from a request id, falling back to a placeholder if
/// the id contains bytes outside the printable-ASCII range. Validation in
/// `RequestMetadata::extract` should prevent this, but we never want a
/// malformed id to crash the response path.
pub(super) fn request_id_header(request_id: &str) -> axum::http::HeaderValue {
    axum::http::HeaderValue::from_str(request_id)
        .unwrap_or_else(|_| axum::http::HeaderValue::from_static("invalid"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_trace_id_accepts_caller_supplied_value() {
        let mut h = HeaderMap::new();
        h.insert("x-trace-id", "abc-12345".parse().unwrap());
        assert_eq!(resolve_trace_id(&h), "abc-12345");
    }

    #[test]
    fn resolve_trace_id_trims_whitespace() {
        let mut h = HeaderMap::new();
        h.insert("x-trace-id", "  spaced  ".parse().unwrap());
        assert_eq!(resolve_trace_id(&h), "spaced");
    }

    #[test]
    fn resolve_trace_id_mints_uuid_when_missing() {
        let h = HeaderMap::new();
        let id = resolve_trace_id(&h);
        assert_eq!(id.len(), 36, "expected v4 UUID, got {id}");
        assert_eq!(id.matches('-').count(), 4);
    }

    #[test]
    fn resolve_trace_id_rejects_too_long_header() {
        let mut h = HeaderMap::new();
        let long = "x".repeat(129);
        h.insert("x-trace-id", long.parse().unwrap());
        let id = resolve_trace_id(&h);
        assert_ne!(id.len(), 129, "did not reject long header");
        assert_eq!(id.len(), 36);
    }

    #[test]
    fn resolve_trace_id_rejects_empty_header() {
        let mut h = HeaderMap::new();
        h.insert("x-trace-id", "   ".parse().unwrap());
        let id = resolve_trace_id(&h);
        assert_eq!(id.len(), 36, "blank header should fall back to UUID");
    }

    #[test]
    fn a_conversation_is_named_by_x_session_id_or_by_the_client_itself() {
        let mut h = HeaderMap::new();
        assert_eq!(resolve_conversation_id(&h, None), None);
        // 请求头缺省时使用合法的 prompt_cache_key 绑定会话，便于无会话头中转也能防串号
        assert_eq!(
            resolve_conversation_id(&h, Some("  cache-key-1  ")).as_deref(),
            Some("cache-key-1")
        );
        assert_eq!(resolve_conversation_id(&h, Some("bad\nkey")), None);
        h.insert("session_id", "codex-1".parse().unwrap());
        assert_eq!(
            resolve_conversation_id(&h, Some("cache-key-1")).as_deref(),
            Some("codex-1")
        );
        // Not a session id for the log row.
        assert_eq!(resolve_session_id(&h), None);
        h.insert("x-session-id", "mine".parse().unwrap());
        assert_eq!(
            resolve_conversation_id(&h, Some("cache-key-1")).as_deref(),
            Some("mine")
        );
        let mut blank = HeaderMap::new();
        blank.insert("session_id", "  ".parse().unwrap());
        assert_eq!(resolve_conversation_id(&blank, None), None);
        assert_eq!(
            resolve_conversation_id(&blank, Some("cache-key-2")).as_deref(),
            Some("cache-key-2")
        );
    }

    /// 128-char boundary: exactly 128 should pass, 129 should reject.
    #[test]
    fn resolve_trace_id_boundary() {
        let mut h128 = HeaderMap::new();
        let s128 = "a".repeat(128);
        h128.insert("x-trace-id", s128.parse().unwrap());
        assert_eq!(resolve_trace_id(&h128).len(), 128);

        let mut h129 = HeaderMap::new();
        let s129 = "a".repeat(129);
        h129.insert("x-trace-id", s129.parse().unwrap());
        assert_eq!(resolve_trace_id(&h129).len(), 36, "129 must fall back");
    }
}
