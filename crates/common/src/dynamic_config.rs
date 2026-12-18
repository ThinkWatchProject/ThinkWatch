use serde_json::Value;

use crate::audit::LogType;
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock};

/// Database-backed dynamic configuration with in-memory cache.
///
/// Settings are loaded from `system_settings` at startup and cached in memory.
/// Changes are persisted to DB and the cache is refreshed. Multi-instance
/// deployments stay in sync via Redis Pub/Sub on the `config:changed` channel.
#[derive(Clone)]
pub struct DynamicConfig {
    cache: Arc<RwLock<HashMap<String, Value>>>,
    reload_lock: Arc<Mutex<()>>,
    db: PgPool,
}

impl DynamicConfig {
    /// Load all settings from the database into a new `DynamicConfig`.
    pub async fn load(db: PgPool) -> anyhow::Result<Self> {
        let rows: Vec<(String, Value)> = sqlx::query_as("SELECT key, value FROM system_settings")
            .fetch_all(&db)
            .await?;

        let mut map = HashMap::with_capacity(rows.len());
        for (key, value) in rows {
            map.insert(key, value);
        }

        Ok(Self {
            cache: Arc::new(RwLock::new(map)),
            reload_lock: Arc::new(Mutex::new(())),
            db,
        })
    }

    /// Reload all settings from the database.
    pub async fn reload(&self) -> anyhow::Result<()> {
        // Serialize snapshots so an older DB read cannot replace a newer one.
        let _reload = self.reload_lock.lock().await;
        let rows: Vec<(String, Value)> = sqlx::query_as("SELECT key, value FROM system_settings")
            .fetch_all(&self.db)
            .await?;

        let mut map = HashMap::with_capacity(rows.len());
        for (key, value) in rows {
            map.insert(key, value);
        }

        *self.cache.write().await = map;
        Ok(())
    }

    /// Compare the value read by the editor and replace it in the same SQL
    /// statement. A conflict rolls back the whole settings patch.
    pub async fn update_checked(
        &self,
        updates: &HashMap<String, Value>,
        expected: &HashMap<String, Value>,
        updated_by: Option<uuid::Uuid>,
    ) -> anyhow::Result<Result<(), String>> {
        // Validate values before persisting
        for (key, value) in updates {
            validate_setting(key, value)?;
        }

        let mut tx = self.db.begin().await?;

        let mut ordered: Vec<_> = updates.iter().collect();
        ordered.sort_unstable_by_key(|(key, _)| *key);
        for (key, value) in ordered {
            let result = sqlx::query(
                r#"UPDATE system_settings
                   SET value = $1, updated_by = $2, updated_at = now()
                   WHERE key = $3 AND ($4::jsonb IS NULL OR value = $4)"#,
            )
            .bind(value)
            .bind(updated_by)
            .bind(key)
            .bind(expected.get(key))
            .execute(&mut *tx)
            .await?;
            if expected.contains_key(key) && result.rows_affected() == 0 {
                tx.rollback().await?;
                return Ok(Err(key.clone()));
            }
        }

        tx.commit().await?;
        self.reload().await?;
        Ok(Ok(()))
    }

    // --- Typed getters ---

    /// Get a raw JSON value.
    pub async fn get(&self, key: &str) -> Option<Value> {
        self.cache.read().await.get(key).cloned()
    }

    /// Get as i64.
    pub async fn get_i64(&self, key: &str) -> Option<i64> {
        self.cache.read().await.get(key).and_then(|v| v.as_i64())
    }

    /// Get as f64.
    pub async fn get_f64(&self, key: &str) -> Option<f64> {
        self.cache.read().await.get(key).and_then(|v| v.as_f64())
    }

    /// Get as String.
    pub async fn get_string(&self, key: &str) -> Option<String> {
        self.cache
            .read()
            .await
            .get(key)
            .and_then(|v| v.as_str().map(|s| s.to_string()))
    }

    /// Get as bool.
    pub async fn get_bool(&self, key: &str) -> Option<bool> {
        self.cache.read().await.get(key).and_then(|v| v.as_bool())
    }

    /// Get all settings grouped by category.
    pub async fn get_all_grouped(&self) -> HashMap<String, Vec<SettingEntry>> {
        let rows: Vec<SettingRow> = sqlx::query_as(
            "SELECT key, value, category, description, updated_at FROM system_settings ORDER BY key",
        )
        .fetch_all(&self.db)
        .await
        .unwrap_or_default();

        let mut grouped: HashMap<String, Vec<SettingEntry>> = HashMap::new();
        for row in rows {
            grouped
                .entry(row.category.clone())
                .or_default()
                .push(SettingEntry {
                    key: row.key,
                    value: row.value,
                    category: row.category,
                    description: row.description,
                    updated_at: row.updated_at,
                });
        }
        grouped
    }

    /// Get settings for a specific category.
    pub async fn get_by_category(&self, category: &str) -> Vec<SettingEntry> {
        let rows: Vec<SettingRow> = sqlx::query_as(
            "SELECT key, value, category, description, updated_at FROM system_settings WHERE category = $1 ORDER BY key",
        )
        .bind(category)
        .fetch_all(&self.db)
        .await
        .unwrap_or_default();

        rows.into_iter()
            .map(|row| SettingEntry {
                key: row.key,
                value: row.value,
                category: row.category,
                description: row.description,
                updated_at: row.updated_at,
            })
            .collect()
    }

    // --- Convenience getters with defaults ---
    //
    // Simple getters follow one of three patterns: i64/bool with a
    // default, String with a default, or Option<String>. The macros
    // below generate the boilerplate so each setting is one line.
}

/// Generates `pub async fn $name(&self) -> $ret` methods that read a
/// config key and return a default on miss. Keeps the `impl DynamicConfig`
/// block tidy — each setting is one line instead of four.
macro_rules! dc_getters_i64 {
    ($( $fn_name:ident, $key:literal, $default:expr );* $(;)?) => {
        impl DynamicConfig {
            $(
                pub async fn $fn_name(&self) -> i64 {
                    self.get_i64($key).await.unwrap_or($default)
                }
            )*
        }
    };
}

macro_rules! dc_getters_bool {
    ($( $fn_name:ident, $key:literal, $default:expr );* $(;)?) => {
        impl DynamicConfig {
            $(
                pub async fn $fn_name(&self) -> bool {
                    self.get_bool($key).await.unwrap_or($default)
                }
            )*
        }
    };
}

macro_rules! dc_getters_string {
    ($( $fn_name:ident, $key:literal, $default:expr );* $(;)?) => {
        impl DynamicConfig {
            $(
                pub async fn $fn_name(&self) -> String {
                    self.get_string($key).await.unwrap_or_else(|| $default.to_string())
                }
            )*
        }
    };
}

macro_rules! dc_getters_u64_from_i64 {
    ($( $fn_name:ident, $key:literal, $default:expr );* $(;)?) => {
        impl DynamicConfig {
            $(
                pub async fn $fn_name(&self) -> u64 {
                    self.get_i64($key).await.unwrap_or($default) as u64
                }
            )*
        }
    };
}

/// `gateway.retry_wait_secs` when the setting is missing.
pub const RETRY_WAIT_DEFAULT_SECS: i64 = 120;
/// Upper bound on `gateway.retry_wait_secs`, enforced both at write time
/// (the settings handler) and at read time.
pub const RETRY_WAIT_MAX_SECS: i64 = 600;

/// Upper bound on `security.signature_drift_secs`, enforced both at
/// write time (admin settings validation) and at read time (the
/// getter below). Anything beyond five minutes weakens replay
/// protection to the point where signed-request freshness is no
/// longer a meaningful guarantee; the cap stops a misconfiguration
/// from silently disabling the check.
pub const SIGNATURE_DRIFT_MAX_SECS: i64 = 300;

/// The log categories exposed by the enterprise audit pipeline. Keep this
/// list in one place so the persisted policy, runtime logger and console stay
/// aligned.
pub const AUDIT_LOG_TYPES: [LogType; 5] = [
    LogType::Audit,
    LogType::Gateway,
    LogType::Mcp,
    LogType::Access,
    LogType::App,
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AuditCategoryConfig {
    pub enabled: bool,
    pub sample_rate: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AuditPolicyConfig {
    pub enabled: bool,
    pub audit: AuditCategoryConfig,
    pub gateway: AuditCategoryConfig,
    pub mcp: AuditCategoryConfig,
    pub access: AuditCategoryConfig,
    pub app: AuditCategoryConfig,
}

impl AuditPolicyConfig {
    pub fn category(&self, log_type: LogType) -> AuditCategoryConfig {
        match log_type {
            LogType::Audit => self.audit,
            LogType::Gateway => self.gateway,
            LogType::Mcp => self.mcp,
            LogType::Access => self.access,
            LogType::App => self.app,
        }
    }
}

fn parse_rate(value: Option<&Value>, fallback: f64) -> f64 {
    value
        .and_then(|v| {
            v.as_f64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        })
        .unwrap_or(fallback)
        .clamp(0.0, 1.0)
}

fn parse_category(value: Option<&Value>, fallback_rate: f64) -> AuditCategoryConfig {
    let Some(object) = value.and_then(Value::as_object) else {
        return AuditCategoryConfig {
            enabled: true,
            sample_rate: fallback_rate,
        };
    };
    AuditCategoryConfig {
        enabled: object
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        sample_rate: parse_rate(object.get("sample_rate"), fallback_rate),
    }
}

impl DynamicConfig {
    /// Read the complete enterprise log policy. Missing new keys fall back to
    /// the legacy `audit.sample_rate` setting and keep all categories enabled,
    /// so upgrading an existing installation does not change its behavior.
    pub async fn audit_policy(&self) -> AuditPolicyConfig {
        let settings = self.cache.read().await;
        let fallback_rate = parse_rate(settings.get("audit.sample_rate"), 1.0);
        let categories = settings
            .get("audit.category_settings")
            .and_then(Value::as_object);
        let category = |log_type: LogType| {
            let key = log_type.as_str();
            parse_category(categories.and_then(|all| all.get(key)), fallback_rate)
        };
        AuditPolicyConfig {
            enabled: settings
                .get("audit.enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            audit: category(LogType::Audit),
            gateway: category(LogType::Gateway),
            mcp: category(LogType::Mcp),
            access: category(LogType::Access),
            app: category(LogType::App),
        }
    }

    /// `security.signature_drift_secs` with a hard upper bound applied
    /// at read time. A value outside `[1, SIGNATURE_DRIFT_MAX_SECS]`
    /// in the DB is clamped to the bound rather than trusted.
    pub async fn signature_drift_secs(&self) -> i64 {
        let raw = self
            .get_i64("security.signature_drift_secs")
            .await
            .unwrap_or(300);
        raw.clamp(1, SIGNATURE_DRIFT_MAX_SECS)
    }

    /// `audit.sample_rate` as a fraction in `[0.0, 1.0]`. Values
    /// outside that range are clamped — a blown-up "2.0" still just
    /// means "keep everything", and a negative value means "drop
    /// everything" rather than the underlying float blowing up the
    /// atomic conversion. Missing setting defaults to 1.0 (100%).
    pub async fn audit_sample_rate(&self) -> f64 {
        // Stored as a float in system_settings.value (JSON number);
        // fall back to the string representation so edits like "0.1"
        // still parse when admins type from the UI rather than paste
        // a JSON literal.
        let raw = self.get("audit.sample_rate").await;
        let parsed = raw
            .as_ref()
            .and_then(|v| {
                v.as_f64()
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            })
            .unwrap_or(1.0);
        parsed.clamp(0.0, 1.0)
    }
}

dc_getters_i64! {
    jwt_access_ttl_secs,              "auth.jwt_access_ttl_secs",              900;
    jwt_refresh_ttl_days,             "auth.jwt_refresh_ttl_days",             7;
    signature_nonce_ttl_secs,         "security.signature_nonce_ttl_secs",     600;
    api_keys_default_expiry_days,     "api_keys.default_expiry_days",          90;
    api_keys_inactivity_timeout_days, "api_keys.inactivity_timeout_days",      0;
    api_keys_rotation_period_days,    "api_keys.rotation_period_days",         0;
    api_keys_rotation_grace_period_hours, "api_keys.rotation_grace_period_hours", 24;
    data_retention_days_audit,        "data.retention_days_audit",             90;
    data_retention_days_gateway,      "data.retention_days_gateway",           90;
    data_retention_days_mcp,          "data.retention_days_mcp",               90;
    data_retention_days_access,       "data.retention_days_access",            30;
    data_retention_days_app,          "data.retention_days_app",               30;
    // Body retention is INDEPENDENT of the row-level retention above.
    // Tables keep their metadata rows for retention_days_{gateway,mcp}
    // (typically 90+ days for audit / compliance lookback) but the
    // body columns are wiped at this shorter horizon — heavy payloads
    // dominate the cold-storage footprint and most operational replay
    // needs sit inside a 30-day window. When this setting is < the
    // table-level retention, queries for older rows return NULL bodies
    // with a `body_capture_status = "expired"`-style absence; the
    // frontend renders "no body captured" so auditors aren't confused.
    audit_body_retention_days,        "audit.body_retention_days",             30;
    // S3-side garbage collection horizon for offloaded body objects.
    // The blob-store (S3 / RustFS / MinIO) holds its own bucket
    // lifecycle rule that expires objects under `bodies/` after this
    // many days. Must be ≥ `audit.body_retention_days` so a CH row
    // that still has a non-NULL body URL can always be dereferenced
    // to actual bytes — `check_body_retention_vs_lifecycle` warns
    // when this invariant is broken. Reconciled to the bucket on
    // boot + on every PATCH /api/admin/settings touch via
    // `apply_blob_lifecycle`.
    audit_body_s3_lifecycle_days,     "audit.body_s3_lifecycle_days",          60;
    client_ip_xff_depth,              "security.client_ip_xff_depth",          1;
}

dc_getters_bool! {
    is_initialized,          "setup.initialized",               false;
    rate_limit_fail_closed,  "security.rate_limit_fail_closed", false;
    allow_registration,      "auth.allow_registration",         false;
    // Stored as a JSON boolean. It used to be read as a string and
    // compared with "true", which never matched, so the requirement
    // was never reported.
    totp_required,           "security.totp_required",          false;
    oidc_enabled,            "oidc.enabled",                    false;
    cb_enabled,              "gateway.cb_enabled",              true;
    // Full-body capture for enterprise audit. Defaults ON: the
    // bastion / jump-server positioning is undercut by "we only
    // logged metadata" answers, so unreleased deployments start
    // capturing by default and operators opt OUT via the admin
    // settings if storage / privacy posture requires it.
    //
    // `audit_body_redact_pii` defaults OFF — auditors typically
    // need the original payload as primary evidence; PII obligations
    // are met by the access-control gate on read-body endpoints
    // (`audit:read_bodies` permission, default super-admin only) +
    // the "view-body" event itself being logged for second-order
    // attribution. Flip ON to swap to redacted-at-write semantics
    // when the deployment can't satisfy that gate.
    audit_capture_request_bodies,  "audit.capture_request_bodies",  true;
    audit_capture_response_bodies, "audit.capture_response_bodies", true;
    audit_capture_tool_arguments,  "audit.capture_tool_arguments",  true;
    audit_capture_tool_results,    "audit.capture_tool_results",    true;
    audit_body_redact_pii,         "audit.body_redact_pii",         false;
}

dc_getters_string! {
    site_name,                "setup.site_name",                   "ThinkWatch";
    client_ip_source,         "security.client_ip_source",         "connection";
    client_ip_xff_position,   "security.client_ip_xff_position",   "left";
    default_routing_strategy, "gateway.default_routing_strategy",  "latency_health";
    default_affinity_mode,    "gateway.default_affinity_mode",     "provider";
}

dc_getters_u64_from_i64! {
    cache_ttl_secs,     "gateway.cache_ttl_secs",  3600;
    mcp_cache_ttl_secs, "mcp.cache_ttl_secs",      0;
    // Single body upper bound (gateway + mcp share it). 256 KiB is
    // well above the 2-10 KB typical chat-completions prompt but
    // small enough that an attacker flooding the gateway with
    // multi-megabyte prompts can't blow up CH inserts. Past the
    // cap the audit writer truncates and stamps
    // `body_capture_status = "truncated"`.
    audit_body_max_bytes, "audit.body_max_bytes", 262144;
}

// Performance tuning — dynamically adjustable via Admin > Settings.
// Env vars are used as initial defaults at startup; once a value is
// saved in `system_settings` it takes precedence on the next read.
dc_getters_i64! {
    perf_dashboard_ws_io_secs,        "perf.dashboard_ws_io_secs",        5;
    perf_dashboard_ws_tick_secs,      "perf.dashboard_ws_tick_secs",      4;
    perf_dashboard_ws_max_per_user,   "perf.dashboard_ws_max_per_user",   4;
    perf_console_request_secs,        "perf.console_request_secs",        30;
    perf_http_client_secs,            "perf.http_client_secs",            15;
    perf_mcp_pool_secs,               "perf.mcp_pool_secs",               30;
}

/// Non-macro getters that need custom logic (clamping, filtering, etc.)
impl DynamicConfig {
    // --- OIDC / SSO (Option<String> — no default) ---

    pub async fn oidc_issuer_url(&self) -> Option<String> {
        self.get_string("oidc.issuer_url").await
    }

    pub async fn oidc_client_id(&self) -> Option<String> {
        self.get_string("oidc.client_id").await
    }

    /// Returns the encrypted client secret (hex). Caller must decrypt.
    pub async fn oidc_client_secret_encrypted(&self) -> Option<String> {
        self.get_string("oidc.client_secret_encrypted").await
    }

    pub async fn oidc_redirect_url(&self) -> Option<String> {
        self.get_string("oidc.redirect_url").await
    }

    /// JWT claim that carries the user's email. Defaults to `email` —
    /// some providers (notably Microsoft Entra without the `email`
    /// scope) put the address in `preferred_username` instead, so this
    /// is admin-overridable.
    pub async fn oidc_email_claim(&self) -> String {
        self.get_string("oidc.email_claim")
            .await
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "email".to_string())
    }

    /// JWT claim that carries the display name. Defaults to `name`.
    pub async fn oidc_name_claim(&self) -> String {
        self.get_string("oidc.name_claim")
            .await
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "name".to_string())
    }

    /// Provider preset that produced the active config (informational
    /// only — used by the wizard to show which catalog entry was
    /// picked). Not used by login flow.
    pub async fn oidc_provider_preset(&self) -> Option<String> {
        self.get_string("oidc.provider_preset").await
    }

    /// Returns the entire OIDC draft (work-in-progress config) blob, or
    /// `None` if nothing is being drafted. Storing the draft as one
    /// JSONB row keeps the active config strictly separated and lets
    /// the wizard upsert atomically.
    pub async fn oidc_draft(&self) -> Option<Value> {
        self.get("oidc.draft").await
    }

    /// Role name to assign to newly registered / SSO users.
    /// Empty or absent means no role (0 permissions).
    pub async fn default_role(&self) -> Option<String> {
        self.get_string("auth.default_role")
            .await
            .filter(|s| !s.is_empty())
    }

    /// Background MCP health-check cadence. Min clamped at 5s to
    /// prevent a typo from DOSing upstreams.
    pub async fn mcp_health_interval_secs(&self) -> u64 {
        let raw = self
            .get_i64("mcp.health_interval_secs")
            .await
            .unwrap_or(300);
        raw.max(5) as u64
    }

    /// Default affinity TTL for routes that don't override. Clamped
    /// to [0, 86400]. Zero means "no affinity" — the request always
    /// runs through the strategy.
    pub async fn default_affinity_ttl_secs(&self) -> i64 {
        let raw = self
            .get_i64("gateway.default_affinity_ttl_secs")
            .await
            .unwrap_or(300);
        raw.clamp(0, 86400)
    }

    /// How long after it arrived a request may still be sent again to
    /// upstreams that failed for the moment (overloaded, a server error,
    /// a broken connection) before any of the answer reached the client.
    /// Clamped to [0, 600]; 0 never sends a request again.
    pub async fn retry_wait_secs(&self) -> u64 {
        let raw = self
            .get_i64("gateway.retry_wait_secs")
            .await
            .unwrap_or(RETRY_WAIT_DEFAULT_SECS);
        raw.clamp(0, RETRY_WAIT_MAX_SECS) as u64
    }

    /// Exponent for the `latency` strategy: higher = more aggressive
    /// (heavier penalty on slow routes). Default 2.0 (aggressive).
    /// Clamped to [0.5, 8.0] so a typo can't make weights collapse
    /// into a single route or evaporate.
    pub async fn latency_strategy_k(&self) -> f64 {
        let raw = self.get("gateway.latency_strategy_k").await;
        let parsed = raw
            .as_ref()
            .and_then(|v| {
                v.as_f64()
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            })
            .unwrap_or(2.0);
        parsed.clamp(0.5, 8.0)
    }

    /// Circuit-breaker error percentage threshold (1-100).
    pub async fn cb_error_pct(&self) -> u32 {
        let raw = self.get_i64("gateway.cb_error_pct").await.unwrap_or(50);
        raw.clamp(1, 100) as u32
    }

    /// Minimum sample count in the window before the breaker can trip.
    pub async fn cb_min_samples(&self) -> u32 {
        let raw = self.get_i64("gateway.cb_min_samples").await.unwrap_or(10);
        raw.clamp(1, 100_000) as u32
    }

    /// Rolling-window length (seconds) for breaker error-rate.
    pub async fn cb_window_secs(&self) -> u32 {
        let raw = self.get_i64("gateway.cb_window_secs").await.unwrap_or(60);
        raw.clamp(5, 3600) as u32
    }

    /// How long a tripped circuit stays open before half-open probe.
    pub async fn cb_open_secs(&self) -> u32 {
        let raw = self.get_i64("gateway.cb_open_secs").await.unwrap_or(30);
        raw.clamp(1, 3600) as u32
    }

    /// TTL for client-facing MCP sessions (in seconds). Clamped to [60, 86400].
    pub async fn mcp_session_ttl_secs(&self) -> i64 {
        let raw = self.get_i64("mcp.session_ttl_secs").await.unwrap_or(3600);
        raw.clamp(60, 86400)
    }

    /// Insert or update a setting, creating the row if it doesn't exist.
    pub async fn upsert(
        &self,
        key: &str,
        value: &Value,
        category: &str,
        description: Option<&str>,
        updated_by: Option<uuid::Uuid>,
    ) -> anyhow::Result<()> {
        sqlx::query(
            r#"INSERT INTO system_settings (key, value, category, description, updated_by, updated_at)
               VALUES ($1, $2, $3, $4, $5, now())
               ON CONFLICT (key) DO UPDATE
               SET value = $2, updated_by = $5, updated_at = now()"#,
        )
        .bind(key)
        .bind(value)
        .bind(category)
        .bind(description)
        .bind(updated_by)
        .execute(&self.db)
        .await?;

        self.reload().await?;
        Ok(())
    }
}

/// Publish a config change notification via Redis Pub/Sub.
pub async fn notify_config_changed(redis: &fred::clients::Client) {
    use fred::interfaces::PubsubInterface;
    let _: Result<(), _> = redis.publish("config:changed", "reload").await;
}

/// Subscribe to config change notifications and reload when received.
pub fn spawn_config_subscriber(redis: fred::clients::SubscriberClient, config: Arc<DynamicConfig>) {
    tokio::spawn(async move {
        use fred::interfaces::{EventInterface, PubsubInterface};
        let mut rx = redis.message_rx();

        if let Err(e) = redis.subscribe("config:changed").await {
            tracing::warn!("Failed to subscribe to config:changed: {e}");
            return;
        }

        // The `while let Ok(...)` shape we used to have exited the
        // task permanently on the first `Err(Lagged(_))` (broadcast
        // channel fell behind by N messages) and the first transient
        // `Err(Closed)` — leaving multi-instance config sync silently
        // dead until process restart. Loop forever, log + continue on
        // Lagged, and tear down only on a clean Closed (which fires
        // when fred unsubscribes during shutdown).
        loop {
            match rx.recv().await {
                Ok(msg) => {
                    if msg.channel == "config:changed" {
                        tracing::info!("Config change notification received, reloading");
                        if let Err(e) = config.reload().await {
                            tracing::error!("Failed to reload config: {e}");
                        }
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    // Consumer fell behind. Trigger a reload anyway —
                    // any of the missed messages was a "config changed"
                    // signal, so reloading once catches up to whatever
                    // state the publishers left us in.
                    tracing::warn!("config:changed subscriber lagged by {n} messages; reloading");
                    if let Err(e) = config.reload().await {
                        tracing::error!("Failed to reload config after lag: {e}");
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    tracing::info!("config:changed subscriber channel closed; exiting task");
                    return;
                }
            }
        }
    });
}

// --- Internal types ---

#[derive(Debug, sqlx::FromRow)]
struct SettingRow {
    key: String,
    value: Value,
    category: String,
    description: Option<String>,
    updated_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SettingEntry {
    pub key: String,
    pub value: Value,
    pub category: String,
    pub description: Option<String>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// Validate a setting value before persisting.
/// Returns an error if the value is invalid for the given key.
fn validate_setting(key: &str, value: &Value) -> anyhow::Result<()> {
    match key {
        // Integer settings with minimum bounds
        k if k.ends_with("_secs") || k.ends_with("_days") || k.ends_with("_hours") => {
            let n = value
                .as_i64()
                .ok_or_else(|| anyhow::anyhow!("{key}: expected an integer value"))?;
            if n < 0 {
                anyhow::bail!("{key}: value must be non-negative, got {n}");
            }
        }

        // JWT TTLs need reasonable bounds
        "auth.jwt_access_ttl_secs" => {
            let n = value
                .as_i64()
                .ok_or_else(|| anyhow::anyhow!("{key}: expected integer"))?;
            if !(60..=86400).contains(&n) {
                anyhow::bail!("{key}: must be between 60 and 86400 seconds");
            }
        }
        "auth.jwt_refresh_ttl_days" => {
            let n = value
                .as_i64()
                .ok_or_else(|| anyhow::anyhow!("{key}: expected integer"))?;
            if !(1..=365).contains(&n) {
                anyhow::bail!("{key}: must be between 1 and 365 days");
            }
        }

        // Boolean settings
        "audit.enabled"
        | "setup.initialized"
        | "auth.allow_registration"
        | "security.rate_limit_fail_closed"
        | "security.totp_required" => {
            value
                .as_bool()
                .ok_or_else(|| anyhow::anyhow!("{key}: expected a boolean value"))?;
        }

        // Per-category audit switches and sampling rates. The server UI sends
        // one object so category changes are persisted atomically.
        "audit.category_settings" => {
            let object = value
                .as_object()
                .ok_or_else(|| anyhow::anyhow!("{key}: expected an object"))?;
            for log_type in AUDIT_LOG_TYPES {
                let name = log_type.as_str();
                let category = object
                    .get(name)
                    .and_then(Value::as_object)
                    .ok_or_else(|| anyhow::anyhow!("{key}.{name}: expected an object"))?;
                if category.get("enabled").and_then(Value::as_bool).is_none() {
                    anyhow::bail!("{key}.{name}.enabled: expected a boolean");
                }
                let rate = category
                    .get("sample_rate")
                    .and_then(|v| {
                        v.as_f64()
                            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                    })
                    .ok_or_else(|| {
                        anyhow::anyhow!("{key}.{name}.sample_rate: expected a number")
                    })?;
                if !(0.0..=1.0).contains(&rate) {
                    anyhow::bail!("{key}.{name}.sample_rate: must be between 0 and 1");
                }
            }
        }

        // MCP store remote registry URL
        "mcp_store.registry_url" => {
            value
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("{key}: expected a string"))?;
        }

        // Default role for new registrations (role name or empty string)
        "auth.default_role" => {
            value
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("{key}: expected a string"))?;
        }

        // Client IP settings
        "security.client_ip_source" => {
            let s = value
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("{key}: expected a string"))?;
            if !["connection", "xff", "x-real-ip"].contains(&s) {
                anyhow::bail!("{key}: must be \"connection\", \"xff\", or \"x-real-ip\"");
            }
        }
        "security.client_ip_xff_position" => {
            let s = value
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("{key}: expected a string"))?;
            if !["left", "right"].contains(&s) {
                anyhow::bail!("{key}: must be \"left\" or \"right\"");
            }
        }
        "security.client_ip_xff_depth" => {
            let n = value
                .as_i64()
                .ok_or_else(|| anyhow::anyhow!("{key}: expected an integer"))?;
            if !(1..=20).contains(&n) {
                anyhow::bail!("{key}: must be between 1 and 20");
            }
        }

        // Gateway routing strategy — explicitly enumerated so a typo
        // doesn't bake in at PATCH time and only show up later when
        // the router fails to parse the value.
        "gateway.default_routing_strategy" => {
            let s = value
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("{key}: expected a string"))?;
            if !["weighted", "latency", "health", "latency_health"].contains(&s) {
                anyhow::bail!(
                    "{key}: must be one of \"weighted\", \"latency\", \"health\", \"latency_health\""
                );
            }
        }

        // General — public gateway URL components (used by configuration guide)
        "general.public_protocol" => {
            let s = value
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("{key}: expected a string"))?;
            if !s.is_empty() && s != "http" && s != "https" {
                anyhow::bail!("{key}: must be \"http\", \"https\", or empty for auto-detect");
            }
        }
        "general.public_host" => {
            let s = value
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("{key}: expected a string"))?;
            if s.len() > 253 {
                anyhow::bail!("{key}: host too long");
            }
            // A host name or an IP address and nothing else: a value the
            // gateway address would pass over as not set is refused here.
            if !s.is_empty() && crate::validation::bare_host(s).is_none() {
                anyhow::bail!(
                    "{key}: must be a host name or an IP address only (no scheme, port, path or user)"
                );
            }
        }
        "general.public_port" => {
            let n = value
                .as_i64()
                .ok_or_else(|| anyhow::anyhow!("{key}: expected an integer"))?;
            if !(0..=65535).contains(&n) {
                anyhow::bail!("{key}: must be between 0 and 65535 (0 = auto)");
            }
        }

        // String settings — basic non-empty check for critical ones
        "setup.site_name" => {
            let s = value
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("{key}: expected a string value"))?;
            if s.is_empty() || s.len() > 200 {
                anyhow::bail!("{key}: must be between 1 and 200 characters");
            }
        }

        // OIDC settings
        "oidc.enabled" => {
            value
                .as_bool()
                .ok_or_else(|| anyhow::anyhow!("{key}: expected a boolean value"))?;
        }
        "oidc.issuer_url" => {
            let s = value
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("{key}: expected a string"))?;
            if !s.is_empty() && !s.starts_with("https://") && !s.starts_with("http://") {
                anyhow::bail!("{key}: must be a valid http/https URL");
            }
            // Allow plaintext for dev / on-prem-loopback scenarios, but
            // warn loudly because OIDC discovery + JWKS fetched over
            // http:// means every login can be MITM'd: an attacker on
            // path can swap the JWKS to keys they control and mint
            // arbitrary id_tokens for any user. Operators sometimes
            // misconfigure this when migrating from a private network;
            // the warn gives them a fighting chance to notice before
            // the first real user logs in.
            if s.starts_with("http://") {
                tracing::warn!(
                    issuer_url = %s,
                    "OIDC issuer_url is plaintext http:// — login flow is vulnerable to MITM. \
                     Use https:// in any non-loopback deployment."
                );
            }
        }
        "oidc.client_id" | "oidc.redirect_url" => {
            value
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("{key}: expected a string"))?;
        }
        "oidc.client_secret_encrypted" => {
            // Encrypted value — just check it's a string
            value
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("{key}: expected a string"))?;
        }

        _ => {} // Unknown keys pass through — forward-compatible
    }
    Ok(())
}
