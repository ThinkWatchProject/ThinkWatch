//! 条件路由规则模型与求值引擎。
//!
//! 按 `sort_order ASC` 顺序扫描已启用规则，命中第一条匹配所有非空条件的规则并输出动作
//! （模型改写、偏好/排除提供商、覆盖思考强度、策略拒绝）。同一份求值逻辑被实时网关与
//! 路由演练（Dry Run）共享，确保演练结果与线上完全一致。

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// UTC 小时级时间窗口（半开区间 `[start_hour, end_hour)`，支持跨午夜如 `22..6`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimeWindowUtc {
    pub start_hour: u8,
    pub end_hour: u8,
}

impl TimeWindowUtc {
    pub fn validate(&self) -> Result<(), String> {
        if self.start_hour >= 24 || self.end_hour > 24 {
            return Err("UTC time window hours must be in 0..24".into());
        }
        if self.start_hour == self.end_hour {
            return Err("UTC time window start_hour and end_hour cannot be equal".into());
        }
        Ok(())
    }

    pub fn contains(&self, hour: u8) -> bool {
        let h = hour % 24;
        if self.start_hour < self.end_hour {
            h >= self.start_hour && h < self.end_hour
        } else {
            // 跨午夜区间，例如 22..6 匹配 22, 23, 0, 1, 2, 3, 4, 5
            h >= self.start_hour || h < self.end_hour
        }
    }
}

/// 规则匹配条件（所有非空维度按 AND 关系组合，单维度列表内部按 OR 关系匹配）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RuleConditions {
    /// 模型名匹配模式（支持 `*` 通配，如 `claude-*`、`gpt-5*`）。
    pub model_patterns: Vec<String>,
    /// 客户端 User-Agent 子串匹配（忽略大小写）。
    pub user_agent_contains: Vec<String>,
    /// 客户端入口协议类型：`chat` / `responses` / `anthropic` / `gemini`。
    pub client_types: Vec<String>,
    /// 调用者邮箱匹配（支持精确邮箱或 `@domain.com` 域名后缀）。
    pub user_emails: Vec<String>,
    /// UTC 时间窗条件。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_window_utc: Option<TimeWindowUtc>,
    /// 是否仅匹配辅助任务（true）或非辅助任务（false）；None 表示不限制。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auxiliary: Option<bool>,
}

/// 规则命中后的动作集合。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RuleActions {
    /// 将请求目标模型（或别名）改写为指定模型名。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rewrite_model: Option<String>,
    /// 优先选择列表中列出的提供商（按提供商 `name` 匹配）。
    pub prefer_providers: Vec<String>,
    /// 排除列表中列出的提供商（按提供商 `name` 匹配）。
    pub exclude_providers: Vec<String>,
    /// 覆盖本次请求的思考强度（`off`/`minimal`/`low`/`medium`/`high`/`xhigh`/`max`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// 若非空，直接拒绝请求并返回 403 PolicyBlocked。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reject_message: Option<String>,
}

/// 一条已编译的条件路由规则。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutingRule {
    pub id: Uuid,
    pub name: String,
    pub enabled: bool,
    pub sort_order: i32,
    pub conditions: RuleConditions,
    pub actions: RuleActions,
}

/// 规则求值上下文（由实时请求或 Dry Run 构造）。
#[derive(Debug, Clone)]
pub struct RuleEvalContext<'a> {
    pub model: &'a str,
    pub client_type: &'a str,
    pub user_agent: Option<&'a str>,
    pub user_email: Option<&'a str>,
    pub utc_hour: u8,
    pub auxiliary: bool,
}

/// 命中规则的求值结果。
#[derive(Debug, Clone)]
pub struct RuleMatch {
    pub rule_id: Uuid,
    pub rule_name: String,
    pub actions: RuleActions,
}

impl RuleConditions {
    pub fn validate(&self) -> Result<(), String> {
        const VALID_CLIENTS: &[&str] = &["chat", "responses", "anthropic", "gemini"];
        for p in &self.model_patterns {
            let trimmed = p.trim();
            if trimmed.is_empty() || trimmed.len() > 256 || trimmed.chars().any(char::is_control) {
                return Err("Invalid model pattern in routing rule".into());
            }
        }
        for ua in &self.user_agent_contains {
            if ua.trim().is_empty() || ua.len() > 128 {
                return Err("Invalid user_agent_contains entry in routing rule".into());
            }
        }
        for ct in &self.client_types {
            if !VALID_CLIENTS.contains(&ct.as_str()) {
                return Err(format!("Unsupported client_type in routing rule: {ct}"));
            }
        }
        for email in &self.user_emails {
            if email.trim().is_empty() || email.len() > 256 {
                return Err("Invalid user_emails entry in routing rule".into());
            }
        }
        if let Some(win) = &self.time_window_utc {
            win.validate()?;
        }
        Ok(())
    }

    pub fn matches(&self, ctx: &RuleEvalContext<'_>) -> bool {
        if !self.model_patterns.is_empty()
            && !self
                .model_patterns
                .iter()
                .any(|pattern| wildcard_match(pattern.trim(), ctx.model))
        {
            return false;
        }
        if !self.user_agent_contains.is_empty() {
            let Some(ua) = ctx.user_agent else {
                return false;
            };
            let ua_lower = ua.to_ascii_lowercase();
            if !self
                .user_agent_contains
                .iter()
                .any(|needle| ua_lower.contains(&needle.trim().to_ascii_lowercase()))
            {
                return false;
            }
        }
        if !self.client_types.is_empty()
            && !self
                .client_types
                .iter()
                .any(|ct| ct.eq_ignore_ascii_case(ctx.client_type))
        {
            return false;
        }
        if !self.user_emails.is_empty() {
            let Some(email) = ctx.user_email else {
                return false;
            };
            let email_lower = email.to_ascii_lowercase();
            let hit = self.user_emails.iter().any(|rule_email| {
                let target = rule_email.trim().to_ascii_lowercase();
                if target.starts_with('@') {
                    email_lower.ends_with(&target)
                } else {
                    email_lower == target
                }
            });
            if !hit {
                return false;
            }
        }
        if let Some(win) = &self.time_window_utc
            && !win.contains(ctx.utc_hour)
        {
            return false;
        }
        if let Some(expected_aux) = self.auxiliary
            && ctx.auxiliary != expected_aux
        {
            return false;
        }
        true
    }
}

impl RuleActions {
    pub fn validate(&self) -> Result<(), String> {
        let has_any = self
            .rewrite_model
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            || !self.prefer_providers.is_empty()
            || !self.exclude_providers.is_empty()
            || self
                .reasoning_effort
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || self
                .reject_message
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
        if !has_any {
            return Err("Routing rule must define at least one action".into());
        }
        if let Some(model) = self.rewrite_model.as_deref() {
            let trimmed = model.trim();
            if trimmed.is_empty() || trimmed.len() > 256 || trimmed.contains(char::is_whitespace) {
                return Err("Invalid rewrite_model in routing rule".into());
            }
        }
        if let Some(effort) = self.reasoning_effort.as_deref()
            && crate::proxy::effort::ReasoningSetting::parse(effort).is_none()
        {
            return Err(format!(
                "Invalid reasoning_effort in routing rule: {effort}"
            ));
        }
        if let Some(msg) = self.reject_message.as_deref()
            && msg.len() > 500
        {
            return Err("reject_message must be at most 500 characters".into());
        }
        Ok(())
    }
}

/// 按顺序评估已启用的规则，返回第一条命中的规则。
pub fn evaluate_rules(rules: &[RoutingRule], ctx: &RuleEvalContext<'_>) -> Option<RuleMatch> {
    rules
        .iter()
        .filter(|rule| rule.enabled)
        .find(|rule| rule.conditions.matches(ctx))
        .map(|rule| RuleMatch {
            rule_id: rule.id,
            rule_name: rule.name.clone(),
            actions: rule.actions.clone(),
        })
}

/// 启发式识别辅助任务请求（例如 IDE/Agent 发起的标题生成、摘要、自动补全等短输出无工具请求）。
pub fn detect_auxiliary_request(headers: &axum::http::HeaderMap, body: &serde_json::Value) -> bool {
    if headers
        .get("x-thinkwatch-auxiliary")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1")
    {
        return true;
    }
    let has_tools = body
        .get("tools")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|arr| !arr.is_empty());
    if has_tools {
        return false;
    }
    let max_tokens = body
        .get("max_tokens")
        .or_else(|| body.get("max_output_tokens"))
        .or_else(|| body.get("max_completion_tokens"))
        .and_then(serde_json::Value::as_u64);
    max_tokens.is_some_and(|limit| limit > 0 && limit <= 256)
}

/// 简单高效的 `*` 通配符匹配（区分大小写，无回溯爆炸风险）。
pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p = pattern.as_bytes();
    let t = text.as_bytes();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_and_time_window_match_correctly() {
        assert!(wildcard_match("claude-*", "claude-opus-4-6"));
        assert!(wildcard_match("*mini*", "gpt-4o-mini-2025"));
        assert!(!wildcard_match("gpt-5*", "gpt-4o"));

        let overnight = TimeWindowUtc {
            start_hour: 22,
            end_hour: 6,
        };
        assert!(overnight.contains(23));
        assert!(overnight.contains(0));
        assert!(overnight.contains(5));
        assert!(!overnight.contains(6));
        assert!(!overnight.contains(12));
    }

    #[test]
    fn evaluate_rules_picks_first_matching_enabled_rule() {
        let rules = vec![
            RoutingRule {
                id: Uuid::new_v4(),
                name: "disabled".into(),
                enabled: false,
                sort_order: 1,
                conditions: RuleConditions::default(),
                actions: RuleActions {
                    rewrite_model: Some("nope".into()),
                    ..Default::default()
                },
            },
            RoutingRule {
                id: Uuid::new_v4(),
                name: "aux-fast".into(),
                enabled: true,
                sort_order: 10,
                conditions: RuleConditions {
                    model_patterns: vec!["claude-*".into()],
                    user_agent_contains: vec!["claude-code".into()],
                    client_types: vec!["anthropic".into()],
                    user_emails: vec!["@acme.com".into()],
                    time_window_utc: None,
                    auxiliary: Some(true),
                },
                actions: RuleActions {
                    rewrite_model: Some("claude-haiku".into()),
                    prefer_providers: vec!["anthropic-direct".into()],
                    ..Default::default()
                },
            },
        ];

        let ctx = RuleEvalContext {
            model: "claude-opus-4-6",
            client_type: "anthropic",
            user_agent: Some("Claude-Code/2.1"),
            user_email: Some("alice@acme.com"),
            utc_hour: 10,
            auxiliary: true,
        };
        let hit = evaluate_rules(&rules, &ctx).expect("应命中 aux-fast 规则");
        assert_eq!(hit.rule_name, "aux-fast");
        assert_eq!(hit.actions.rewrite_model.as_deref(), Some("claude-haiku"));
        assert_eq!(hit.actions.prefer_providers, vec!["anthropic-direct"]);
    }
}
