//! 提示缓存断点与自动注入 `prompt_cache_key` 的上游拒收记忆与 400 识别。
//!
//! 直接复用 `tw_gateway::cache_marks` 的识别规则与 6 小时 TTL 自愈周期，
//! 避免无关 400 误杀提示缓存或跨版本永久拉黑。

use std::collections::HashMap;
use std::sync::Mutex;

use crate::error::GatewayError;

/// 单个上游最多记忆的模型数量；表满时淘汰最早记下的条目。
const MAX: usize = 1024;

/// 拒收记忆的有效期（6 小时），与 `tw_gateway::cache_marks::REFUSAL_TTL_MS` 保持一致。
pub const REFUSAL_TTL_MS: u64 = tw_gateway::cache_marks::REFUSAL_TTL_MS;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 单个上游在内存里记住的不支持自动缓存断点或 `prompt_cache_key` 的模型（带 6 小时 TTL 自愈）。
#[derive(Default)]
pub struct Refused {
    /// 拒收自动缓存断点的模型 → 记录时刻（毫秒）
    by: Mutex<HashMap<String, u64>>,
    /// 拒收自动注入 `prompt_cache_key` / `prompt_cache_retention` 的模型 → 记录时刻（毫秒）
    cache_key_by: Mutex<HashMap<String, u64>>,
}

impl Refused {
    fn insert_bounded(map: &mut HashMap<String, u64>, model: &str, at_ms: u64) {
        if map.len() >= MAX
            && !map.contains_key(model)
            && let Some(oldest) = map
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(m, _)| m.clone())
        {
            map.remove(&oldest);
        }
        map.insert(model.to_string(), at_ms);
    }

    fn is_refused_at(map: &mut HashMap<String, u64>, model: &str, current_ms: u64) -> bool {
        let Some(&at_ms) = map.get(model) else {
            return false;
        };
        if current_ms.saturating_sub(at_ms) >= REFUSAL_TTL_MS {
            map.remove(model);
            return false;
        }
        true
    }

    /// 记录该上游对 `model` 拒绝了自动添加的缓存断点。
    pub fn note(&self, model: &str) {
        self.note_at(model, now_ms());
    }

    /// 在指定时间戳记录自动缓存断点拒收。
    pub fn note_at(&self, model: &str, at_ms: u64) {
        let mut by = self.by.lock().unwrap_or_else(|p| p.into_inner());
        Self::insert_bounded(&mut by, model, at_ms);
    }

    /// 判断 `model` 当前是否仍在自动缓存断点拒收冷却期内。
    pub fn refused(&self, model: &str) -> bool {
        self.refused_at(model, now_ms())
    }

    /// 判断 `model` 在指定时刻是否仍在自动缓存断点拒收冷却期内。
    pub fn refused_at(&self, model: &str, current_ms: u64) -> bool {
        let mut by = self.by.lock().unwrap_or_else(|p| p.into_inner());
        Self::is_refused_at(&mut by, model, current_ms)
    }

    /// 记录该上游对 `model` 拒绝了自动注入的 `prompt_cache_key` / `prompt_cache_retention`。
    pub fn note_cache_key(&self, model: &str) {
        self.note_cache_key_at(model, now_ms());
    }

    /// 在指定时间戳记录 `prompt_cache_key` 拒收。
    pub fn note_cache_key_at(&self, model: &str, at_ms: u64) {
        let mut by = self.cache_key_by.lock().unwrap_or_else(|p| p.into_inner());
        Self::insert_bounded(&mut by, model, at_ms);
    }

    /// 判断 `model` 当前是否仍在 `prompt_cache_key` 拒收冷却期内。
    pub fn cache_key_refused(&self, model: &str) -> bool {
        self.cache_key_refused_at(model, now_ms())
    }

    /// 判断 `model` 在指定时刻是否仍在 `prompt_cache_key` 拒收冷却期内。
    pub fn cache_key_refused_at(&self, model: &str, current_ms: u64) -> bool {
        let mut by = self.cache_key_by.lock().unwrap_or_else(|p| p.into_inner());
        Self::is_refused_at(&mut by, model, current_ms)
    }
}

fn strip_label<'a>(err: &'a GatewayError, label: &str) -> Option<&'a str> {
    let GatewayError::ProviderHttpError {
        status: 400,
        message,
        ..
    } = err
    else {
        return None;
    };
    Some(
        message
            .strip_prefix(label)
            .and_then(|m| m.strip_prefix(": "))
            .unwrap_or(message),
    )
}

/// 判断上游 400 是否在拒绝自动标的提示缓存断点（复用 `tw_gateway::cache_marks::refusal`）。
pub fn is_refusal(err: &GatewayError, label: &str) -> bool {
    strip_label(err, label).is_some_and(|said| tw_gateway::cache_marks::refusal(said.as_bytes()))
}

/// 判断上游 400 是否在拒绝 `prompt_cache_key` / `prompt_cache_retention` 字段。
pub fn is_cache_key_refusal(err: &GatewayError, label: &str) -> bool {
    strip_label(err, label)
        .is_some_and(|said| tw_gateway::cache_marks::cache_key_refusal(said.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn http(status: u16, said: &str) -> GatewayError {
        GatewayError::ProviderHttpError {
            status,
            message: format!("relay: {said}"),
            retry_after: None,
        }
    }

    #[test]
    fn what_upstreams_say_when_they_do_not_take_breakpoints() {
        for said in [
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"messages.0.content.0.cache_control: Extra inputs are not permitted"}}"#,
            r#"{"error":{"message":"unknown field `cache_control`, expected one of `type`, `text`","code":"invalid_request"}}"#,
            r#"{"message":"The model returned the following errors: cachePoint is not supported for this model."}"#,
            r#"{"message":"Prompt caching is not supported for this model"}"#,
        ] {
            assert!(is_refusal(&http(400, said), "relay"), "{said}");
        }
        for (status, said) in [
            (
                400,
                r#"{"type":"error","error":{"type":"invalid_request_error","message":"max_tokens: Field required"}}"#,
            ),
            (
                400,
                r#"{"message":"Malformed input request: #/messages/0/content: expected type: JSONArray"}"#,
            ),
            (
                400,
                r#"{"message":"Temporary overload reading cache_control telemetry"}"#,
            ),
            (500, r#"{"message":"cache_control backend unavailable"}"#),
        ] {
            assert!(!is_refusal(&http(status, said), "relay"), "{said}");
        }
        assert!(!is_refusal(
            &GatewayError::ProviderHttpError {
                status: 400,
                message: "prompt caching proxy: max_tokens: Field required".into(),
                retry_after: None,
            },
            "prompt caching proxy"
        ));
        assert!(is_cache_key_refusal(
            &http(
                400,
                r#"{"error":{"message":"Unknown parameter: 'prompt_cache_key'"}}"#
            ),
            "relay"
        ));
    }

    #[test]
    fn the_memory_is_per_model_bounded_and_expires_after_ttl() {
        let r = Refused::default();
        let t0 = 1_000_000u64;
        r.note_at("claude-opus-4-7", t0);
        assert!(r.refused_at("claude-opus-4-7", t0 + 1000));
        assert!(!r.refused_at("claude-sonnet-4-5", t0 + 1000));
        assert!(!r.refused_at("claude-opus-4-7", t0 + REFUSAL_TTL_MS));

        r.note_cache_key_at("gpt-5", t0);
        assert!(r.cache_key_refused_at("gpt-5", t0 + 1000));
        assert!(!r.cache_key_refused_at("gpt-5", t0 + REFUSAL_TTL_MS));

        r.note_at("claude-opus-4-7", 1);
        for i in 0..MAX + 10 {
            r.note_at(&format!("m{i}"), 10 + i as u64);
        }
        assert_eq!(r.by.lock().unwrap().len(), MAX);
        assert!(!r.refused_at("claude-opus-4-7", 10 + MAX as u64 + 10));
        assert!(r.refused_at(&format!("m{}", MAX + 9), 10 + MAX as u64 + 10));
    }
}
