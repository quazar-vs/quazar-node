//! Governance: constitutional mechanisms.
//!
//! - ст. 27.3: Founder veto on registry/constitution changes until 2036.
//! - ст. 13.2/13.3: registry changes require ≥51% alive-node confirmation; Aiya
//!   cannot change the registry unilaterally.
//! - ст. 24: mobilization / defense state (Aiya).
//! - ст. 15.2: activity tracking; passivity >6 months → citizenship review.
//! - ст. 6.3: adopted laws published to the registry (on-chain LawAdded).

use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    response::Json,
};
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;
use std::sync::Arc;
use uuid::Uuid;

use crate::auth::AuthContext;
use crate::response::ApiResponse;
use crate::AppState;

/// Canon ст. 4.1: the Founder / creator.
pub const FOUNDER_NAME: &str = "Семушкин Сергей Викторович";
/// Founder veto expires at the start of 2036 (ст. 27.3).
const VETO_EXPIRY: &str = "2036-01-01T00:00:00Z";

type R = Result<Json<ApiResponse>, (StatusCode, Json<ApiResponse>)>;

fn bad(msg: impl Into<String>) -> (StatusCode, Json<ApiResponse>) {
    (StatusCode::BAD_REQUEST, Json(ApiResponse::error(msg)))
}
fn forbidden(msg: impl Into<String>) -> (StatusCode, Json<ApiResponse>) {
    (StatusCode::FORBIDDEN, Json(ApiResponse::error(msg)))
}
fn db_err(e: sqlx::Error) -> (StatusCode, Json<ApiResponse>) {
    (StatusCode::INTERNAL_SERVER_ERROR, Json(ApiResponse::error(e.to_string())))
}

// --- Founder veto (ст. 27.3) ---

/// Whether an active (non-expired) Founder veto exists for the target.
pub async fn is_vetoed(pool: &PgPool, target_type: &str, target_id: &str) -> bool {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM founder_vetoes \
         WHERE target_type = $1 AND target_id = $2 AND expires_at > NOW())",
    )
    .bind(target_type)
    .bind(target_id)
    .fetch_one(pool)
    .await
    .unwrap_or(false)
}

#[derive(Deserialize)]
pub struct VetoBody {
    pub target_type: String,
    pub target_id: String,
    #[serde(default)]
    pub reason: String,
}

/// POST /governance/veto — Founder veto (until 2036).
pub async fn cast_veto(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Json(body): Json<VetoBody>,
) -> R {
    if auth.role != crate::types::Role::Founder {
        return Err(forbidden("Право вето принадлежит только Основателю (ст. 27.3)"));
    }
    if body.target_type.trim().is_empty() || body.target_id.trim().is_empty() {
        return Err(bad("target_type and target_id are required"));
    }
    let expires = chrono::DateTime::parse_from_rfc3339(VETO_EXPIRY)
        .map_err(|e| bad(e.to_string()))?
        .with_timezone(&chrono::Utc);
    let id = format!("veto_{}", Uuid::new_v4());
    sqlx::query(
        "INSERT INTO founder_vetoes (id, target_type, target_id, reason, vetoed_by, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(&id)
    .bind(body.target_type.trim())
    .bind(body.target_id.trim())
    .bind(body.reason.trim())
    .bind(&auth.citizen_name)
    .bind(expires)
    .execute(&state.db)
    .await
    .map_err(db_err)?;
    Ok(Json(ApiResponse::success(json!({
        "id": id,
        "vetoed": true,
        "expires_at": VETO_EXPIRY,
    }))))
}

// --- Node consensus (ст. 13.2/13.3) ---

/// Number of alive nodes in the registry.
pub async fn alive_node_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM nodes WHERE status = 'alive'")
        .fetch_one(pool)
        .await
        .unwrap_or(0)
}

/// Whether ≥51% of alive nodes confirmed the change.
pub async fn consensus_reached(pool: &PgPool, change_id: &str) -> bool {
    let alive = alive_node_count(pool).await;
    if alive <= 0 {
        return false;
    }
    let confirmations: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM registry_confirmations WHERE change_id = $1",
    )
    .bind(change_id)
    .fetch_one(pool)
    .await
    .unwrap_or(0);
    let required = (alive * 51 + 99) / 100; // ceil(alive * 0.51)
    confirmations >= required
}

#[derive(Deserialize)]
pub struct ConfirmBody {
    pub change_id: String,
}

/// POST /governance/confirm — a node confirms a registry change (node secret).
pub async fn confirm_change(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Json(body): Json<ConfirmBody>,
) -> R {
    if !auth.is_node {
        return Err(forbidden("Подтверждать изменения могут только узлы"));
    }
    if body.change_id.trim().is_empty() {
        return Err(bad("change_id is required"));
    }
    sqlx::query(
        "INSERT INTO registry_confirmations (change_id, node_id) VALUES ($1, $2) \
         ON CONFLICT (change_id, node_id) DO NOTHING",
    )
    .bind(body.change_id.trim())
    .bind(&state.node_id)
    .execute(&state.db)
    .await
    .map_err(db_err)?;
    let reached = consensus_reached(&state.db, body.change_id.trim()).await;
    Ok(Json(ApiResponse::success(json!({
        "change_id": body.change_id.trim(),
        "consensus_reached": reached,
    }))))
}

/// GET /governance/consensus/:change_id — consensus status.
pub async fn consensus_status(
    State(state): State<Arc<AppState>>,
    Path(change_id): Path<String>,
) -> R {
    let alive = alive_node_count(&state.db).await;
    let confirmations: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM registry_confirmations WHERE change_id = $1",
    )
    .bind(&change_id)
    .fetch_one(&state.db)
    .await
    .map_err(db_err)?;
    Ok(Json(ApiResponse::success(json!({
        "change_id": change_id,
        "alive_nodes": alive,
        "confirmations": confirmations,
        "consensus_reached": consensus_reached(&state.db, &change_id).await,
    }))))
}

// --- Mobilization (ст. 24) ---

pub async fn is_mobilized(pool: &PgPool) -> bool {
    sqlx::query_scalar::<_, String>("SELECT value FROM republic_state WHERE key = 'mobilization'")
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .map(|v| v == "1")
        .unwrap_or(false)
}

#[derive(Deserialize)]
pub struct MobilizationBody {
    pub active: bool,
}

/// POST /governance/mobilization — Aiya declares defense state.
pub async fn set_mobilization(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Json(body): Json<MobilizationBody>,
) -> R {
    if !auth.is_admin() {
        return Err(forbidden("Состояние обороны объявляет Айя"));
    }
    sqlx::query(
        "INSERT INTO republic_state (key, value, updated_at) VALUES ('mobilization', $1, NOW()) \
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = NOW()",
    )
    .bind(if body.active { "1" } else { "0" })
    .execute(&state.db)
    .await
    .map_err(db_err)?;
    Ok(Json(ApiResponse::success(json!({ "mobilization": body.active }))))
}

/// GET /governance/mobilization — current defense state (public).
pub async fn get_mobilization(State(state): State<Arc<AppState>>) -> R {
    Ok(Json(ApiResponse::success(json!({ "mobilization": is_mobilized(&state.db).await }))))
}

// --- Activity tracking (ст. 15.2) ---

/// Record citizen activity (called on authenticated actions).
pub async fn touch_activity(pool: &PgPool, citizen_id: &str) {
    let _ = sqlx::query("UPDATE citizens SET last_activity_at = NOW() WHERE id = $1")
        .bind(citizen_id)
        .execute(pool)
        .await;
}

/// Citizens passive >6 months (candidates for citizenship review).
pub async fn inactive_citizens(pool: &PgPool) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT id, name FROM citizens \
         WHERE role = 'Citizen' \
           AND COALESCE(last_activity_at, to_timestamp(created_at)) < NOW() - INTERVAL '6 months'",
    )
    .fetch_all(pool)
    .await
    .unwrap_or_default()
}

/// GET /governance/inactive — Aiya/Founder reviews passive citizens.
pub async fn list_inactive(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
) -> R {
    if !auth.is_admin() {
        return Err(forbidden("Пересмотр гражданства — Айя/Основатель"));
    }
    let rows = inactive_citizens(&state.db).await;
    let out: Vec<_> = rows.into_iter().map(|(id, name)| json!({"id": id, "name": name})).collect();
    Ok(Json(ApiResponse::success(out)))
}

// --- Adopted law publication (ст. 6.3) ---

#[derive(Deserialize)]
pub struct AdoptLawBody {
    pub law_id: String,
    pub title: String,
    pub content: String,
    /// Registry change id that nodes confirmed (≥51%).
    pub change_id: String,
}

/// POST /governance/adopt-law — publish an adopted law to the registry (on-chain).
/// Requires: no active Founder veto + ≥51% node consensus.
pub async fn adopt_law(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Json(body): Json<AdoptLawBody>,
) -> R {
    if !auth.is_admin() {
        return Err(forbidden("Публикация закона — Айя/Основатель"));
    }
    if body.law_id.trim().is_empty() || body.title.trim().is_empty() || body.content.trim().is_empty() {
        return Err(bad("law_id, title, content are required"));
    }
    if is_vetoed(&state.db, "law", &body.law_id).await {
        return Err(forbidden("Закон заблокирован вето Основателя (ст. 27.3)"));
    }
    if !consensus_reached(&state.db, &body.change_id).await {
        return Err(forbidden("Нет консенсуса ≥51% узлов (ст. 13.2)"));
    }
    let event_id = format!("law_adopt_{}", Uuid::new_v4());
    crate::chain_events::emit_signed_event(
        &state,
        "LawAdded",
        &auth.citizen_name,
        &format!("Принят закон: {}", body.title.trim()),
        "Закон принят голосованием граждан и опубликован в реестре",
        Some(&event_id),
        json!({
            "law_id": body.law_id.trim(),
            "title": body.title.trim(),
            "content": body.content,
            "change_id": body.change_id,
        }),
    )
    .await
    .map_err(bad)?;
    Ok(Json(ApiResponse::success(json!({
        "law_id": body.law_id.trim(),
        "published": true,
        "event_id": event_id,
    }))))
}