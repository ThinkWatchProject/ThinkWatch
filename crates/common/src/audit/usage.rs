//! Independent gateway usage accounting.
//!
//! Usage rows intentionally contain only the metadata needed for request,
//! token, latency and cost analytics. They are written even when the
//! operator disables the gateway log category, so turning off detailed
//! logging cannot silently stop billing-grade usage statistics.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, mpsc};

use super::types::{
    AuditEntry, detail_cost_usd, detail_field, detail_field_non_neg_i64, detail_str,
    parse_created_at,
};

const FLUSH_BATCH_SIZE: usize = 50;
const RETAIN_CAP: usize = 1000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct UsageEntry {
    pub(super) id: String,
    pub(super) user_id: Option<String>,
    pub(super) user_email: Option<String>,
    pub(super) api_key_id: Option<String>,
    pub(super) api_key_lineage_id: Option<String>,
    pub(super) model_id: Option<String>,
    pub(super) provider: Option<String>,
    pub(super) upstream_model: Option<String>,
    pub(super) input_tokens: Option<i64>,
    pub(super) output_tokens: Option<i64>,
    pub(super) cost_usd: Option<i64>,
    pub(super) latency_ms: Option<i64>,
    pub(super) status_code: Option<i64>,
    pub(super) detail: Option<String>,
    pub(super) trace_id: Option<String>,
    pub(super) session_id: Option<String>,
    pub(super) created_at: DateTime<Utc>,
}

impl UsageEntry {
    pub(super) fn from_gateway(entry: &AuditEntry) -> Option<Self> {
        if entry.log_type != super::types::LogType::Gateway {
            return None;
        }
        let mut detail = entry.detail.clone();
        Some(Self {
            id: entry.id.clone(),
            user_id: entry.user_id.clone(),
            user_email: entry.user_email.clone(),
            api_key_id: entry.api_key_id.clone(),
            api_key_lineage_id: entry.api_key_lineage_id.clone(),
            model_id: detail_field(&detail, "model_id"),
            provider: detail_field(&detail, "provider"),
            upstream_model: detail_field(&detail, "upstream_model"),
            input_tokens: detail_field_non_neg_i64(&detail, "input_tokens"),
            output_tokens: detail_field_non_neg_i64(&detail, "output_tokens"),
            cost_usd: detail_cost_usd(&detail),
            latency_ms: detail_field_non_neg_i64(&detail, "latency_ms"),
            status_code: detail_field_non_neg_i64(&detail, "status_code"),
            detail: detail_str(&mut detail),
            trace_id: entry.trace_id.clone(),
            session_id: entry.session_id.clone(),
            created_at: parse_created_at(&entry.created_at),
        })
    }
}

#[derive(Debug, clickhouse::Row, Serialize)]
pub(super) struct ChUsageRow {
    pub(super) id: String,
    pub(super) user_id: Option<String>,
    pub(super) user_email: Option<String>,
    pub(super) api_key_id: Option<String>,
    pub(super) api_key_lineage_id: Option<String>,
    pub(super) model_id: Option<String>,
    pub(super) provider: Option<String>,
    pub(super) upstream_model: Option<String>,
    pub(super) input_tokens: Option<i64>,
    pub(super) output_tokens: Option<i64>,
    pub(super) cost_usd: Option<i64>,
    pub(super) latency_ms: Option<i64>,
    pub(super) status_code: Option<i64>,
    pub(super) detail: Option<String>,
    pub(super) trace_id: Option<String>,
    pub(super) session_id: Option<String>,
    #[serde(with = "clickhouse::serde::chrono::datetime64::millis")]
    pub(super) created_at: DateTime<Utc>,
}

impl From<UsageEntry> for ChUsageRow {
    fn from(entry: UsageEntry) -> Self {
        Self {
            id: entry.id,
            user_id: entry.user_id,
            user_email: entry.user_email,
            api_key_id: entry.api_key_id,
            api_key_lineage_id: entry.api_key_lineage_id,
            model_id: entry.model_id,
            provider: entry.provider,
            upstream_model: entry.upstream_model,
            input_tokens: entry.input_tokens,
            output_tokens: entry.output_tokens,
            cost_usd: entry.cost_usd,
            latency_ms: entry.latency_ms,
            status_code: entry.status_code,
            detail: entry.detail,
            trace_id: entry.trace_id,
            session_id: entry.session_id,
            created_at: entry.created_at,
        }
    }
}

pub(super) async fn usage_worker(
    ch: Option<clickhouse::Client>,
    db: Option<sqlx::PgPool>,
    rx: std::sync::Arc<Mutex<mpsc::Receiver<UsageEntry>>>,
) {
    let mut batch = Vec::with_capacity(FLUSH_BATCH_SIZE);
    let mut flush_interval = tokio::time::interval(std::time::Duration::from_secs(2));

    loop {
        let next_entry = async {
            let mut receiver = rx.lock().await;
            receiver.recv().await
        };
        tokio::select! {
            Some(entry) = next_entry => {
                batch.push(entry);
                if batch.len() >= FLUSH_BATCH_SIZE {
                    flush_usage_to_clickhouse(&ch, &db, &mut batch).await;
                }
            }
            _ = flush_interval.tick() => {
                if !batch.is_empty() {
                    flush_usage_to_clickhouse(&ch, &db, &mut batch).await;
                }
                drain_usage_outbox(&ch, &db).await;
            }
            else => {
                if !batch.is_empty() {
                    flush_usage_to_clickhouse(&ch, &db, &mut batch).await;
                }
                drain_usage_outbox(&ch, &db).await;
                break;
            }
        }
    }
}

fn batch_dedup_token(batch: &[UsageEntry]) -> String {
    let mut ids: Vec<&str> = batch.iter().map(|entry| entry.id.as_str()).collect();
    ids.sort_unstable();
    let mut hasher = Sha256::new();
    for id in ids {
        hasher.update(id.as_bytes());
        hasher.update([0]);
    }
    format!("usage-{}", hex::encode(hasher.finalize()))
}

async fn flush_usage_to_clickhouse(
    ch: &Option<clickhouse::Client>,
    db: &Option<sqlx::PgPool>,
    batch: &mut Vec<UsageEntry>,
) {
    let Some(client) = ch else {
        if park_usage_batch(db, batch).await {
            batch.clear();
        } else {
            drop_oldest_if_needed(batch);
        }
        return;
    };

    let count = batch.len();
    if insert_usage_batch(client, batch).await {
        batch.clear();
        return;
    }

    tracing::error!("ClickHouse usage insert failed — parking {count} rows for durable retry");
    metrics::counter!("usage_ch_flush_failed_total").increment(1);
    if park_usage_batch(db, batch).await {
        batch.clear();
    } else {
        drop_oldest_if_needed(batch);
    }
}

async fn insert_usage_batch(client: &clickhouse::Client, batch: &[UsageEntry]) -> bool {
    let dedup_token = batch_dedup_token(batch);
    let result = async {
        let mut insert = client
            .insert::<ChUsageRow>("gateway_usage")
            .await?
            // Reuse the same token when this exact batch is retried after an
            // ambiguous network failure. ClickHouse can then deduplicate the
            // retry instead of billing the batch twice.
            .with_setting("insert_deduplication_token", dedup_token);
        for entry in batch.iter().cloned() {
            insert.write(&ChUsageRow::from(entry)).await?;
        }
        insert.end().await
    }
    .await;
    result.is_ok()
}

async fn park_usage_batch(db: &Option<sqlx::PgPool>, batch: &[UsageEntry]) -> bool {
    let Some(db) = db else {
        metrics::counter!("usage_ch_dropped_total", "reason" => "no_outbox_db")
            .increment(batch.len() as u64);
        return false;
    };
    let mut tx = match db.begin().await {
        Ok(tx) => tx,
        Err(error) => {
            tracing::error!("Could not open usage outbox transaction: {error}");
            return false;
        }
    };
    for entry in batch {
        let payload = match serde_json::to_value(entry) {
            Ok(payload) => payload,
            Err(error) => {
                tracing::error!(entry_id = %entry.id, "Could not serialize usage outbox row: {error}");
                return false;
            }
        };
        if let Err(error) = sqlx::query(
            "INSERT INTO gateway_usage_outbox (id, payload) VALUES ($1, $2) \
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(&entry.id)
        .bind(payload)
        .execute(&mut *tx)
        .await
        {
            tracing::error!(entry_id = %entry.id, "Could not park usage outbox row: {error}");
            return false;
        }
    }
    if let Err(error) = tx.commit().await {
        tracing::error!("Could not commit usage outbox transaction: {error}");
        return false;
    }
    metrics::counter!("usage_outbox_parked_total").increment(batch.len() as u64);
    true
}

fn drop_oldest_if_needed(batch: &mut Vec<UsageEntry>) {
    if batch.len() > RETAIN_CAP {
        let drop = batch.len() - RETAIN_CAP;
        metrics::counter!("usage_ch_dropped_total", "reason" => "outbox_unavailable")
            .increment(drop as u64);
        batch.drain(..drop);
    }
}

#[derive(Debug, sqlx::FromRow)]
struct UsageOutboxRow {
    id: String,
    payload: serde_json::Value,
}

async fn drain_usage_outbox(ch: &Option<clickhouse::Client>, db: &Option<sqlx::PgPool>) {
    let (Some(client), Some(db)) = (ch, db) else {
        return;
    };
    let rows: Vec<UsageOutboxRow> = match sqlx::query_as(
        "UPDATE gateway_usage_outbox SET attempts = attempts + 1, \
                next_attempt_at = now() + interval '5 minutes' \
         WHERE id IN ( \
             SELECT id FROM gateway_usage_outbox \
             WHERE next_attempt_at <= now() \
             ORDER BY next_attempt_at ASC \
             LIMIT 500 \
             FOR UPDATE SKIP LOCKED \
         ) \
         RETURNING id, payload",
    )
    .fetch_all(db)
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!("Could not claim usage outbox rows: {error}");
            return;
        }
    };
    if rows.is_empty() {
        return;
    }

    let mut entries = Vec::with_capacity(rows.len());
    let mut ids = Vec::with_capacity(rows.len());
    for row in rows {
        match serde_json::from_value::<UsageEntry>(row.payload) {
            Ok(entry) => {
                ids.push(row.id);
                entries.push(entry);
            }
            Err(error) => {
                tracing::error!(outbox_id = %row.id, "Dropping malformed usage outbox row: {error}");
                let _ = sqlx::query("DELETE FROM gateway_usage_outbox WHERE id = $1")
                    .bind(row.id)
                    .execute(db)
                    .await;
            }
        }
    }
    if entries.is_empty() || !insert_usage_batch(client, &entries).await {
        return;
    }
    if let Err(error) = sqlx::query("DELETE FROM gateway_usage_outbox WHERE id = ANY($1)")
        .bind(&ids)
        .execute(db)
        .await
    {
        tracing::warn!("Usage outbox delivery succeeded but cleanup failed: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str) -> UsageEntry {
        UsageEntry {
            id: id.to_string(),
            user_id: None,
            user_email: None,
            api_key_id: None,
            api_key_lineage_id: None,
            model_id: None,
            provider: None,
            upstream_model: None,
            input_tokens: None,
            output_tokens: None,
            cost_usd: None,
            latency_ms: None,
            status_code: None,
            detail: None,
            trace_id: None,
            session_id: None,
            created_at: Utc::now(),
        }
    }

    #[test]
    fn batch_dedup_token_is_order_independent() {
        let a = batch_dedup_token(&[entry("a"), entry("b")]);
        let b = batch_dedup_token(&[entry("b"), entry("a")]);
        assert_eq!(a, b);
    }

    #[test]
    fn batch_dedup_token_changes_when_an_id_changes() {
        let a = batch_dedup_token(&[entry("a"), entry("b")]);
        let b = batch_dedup_token(&[entry("a"), entry("c")]);
        assert_ne!(a, b);
    }
}
