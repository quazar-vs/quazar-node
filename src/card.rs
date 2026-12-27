//! Карточка гражданина: ресурсы, предоставленные республике (ст. 26.1).
//! Ключи в блокчейн не пишутся. Новый доступ не затирает уже имеющиеся слоты.

use std::path::Path;
use std::sync::Arc;

use axum::{
    extract::{Extension, Path as AxumPath, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::auth::AuthContext;
use crate::chat;
use crate::response::ApiResponse;
use crate::AppState;

const STATUS_PENDING: &str = "pending_verify";
const STATUS_ACTIVE: &str = "active";
const STATUS_DEAD: &str = "dead";
const STATUS_PAUSED_KVAZI: &str = "paused_kvazi";

/// Legacy ids of founder Successful (QZ-1). Lookup only — never rewrite the row.
const FOUNDER_ALIASES: &[&str] = &[
    "seed-master-aiya-001",
    "seed-successful-001",
    "qz-1",
];

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ResourceRow {
    pub id: String,
    pub citizen_id: String,
    pub service: String,
    pub kind: String,
    pub external_id: Option<String>,
    pub title: Option<String>,
    pub handle: Option<String>,
    pub vault_slot: String,
    pub status: String,
    pub last_ok_at: Option<i64>,
    pub last_error: Option<String>,
    pub notified_dead_at: Option<i64>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResourceView {
    #[serde(flatten)]
    pub resource: ResourceRow,
    pub citizen_name: String,
    pub kvazi: i64,
    pub kvazi_positive: bool,
    pub passport_valid: bool,
    pub usable: bool,
}

#[derive(Debug, Serialize)]
pub struct CitizenCard {
    pub citizen_id: String,
    pub citizen_name: String,
    pub status: String,
    pub role: String,
    pub passport_issued: bool,
    pub passport_expires: Option<i64>,
    pub passport_valid: bool,
    pub kvazi: i64,
    pub kvazi_positive: bool,
    pub resources: Vec<ResourceView>,
}

#[derive(Debug, Deserialize)]
pub struct GrantResourceRequest {
    pub service: String,
    pub kind: String,
    pub vault_slot: String,
    pub external_id: Option<String>,
    pub title: Option<String>,
    pub handle: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct HealthRequest {
    pub ok: bool,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct HealthResponse {
    pub resource: ResourceView,
    pub replaced: bool,
    pub should_notify_grantor: bool,
    pub notify_message: Option<String>,
    pub notified_via_chat: bool,
}

#[derive(Debug)]
enum CardError {
    NotFound,
    Forbidden,
    BadRequest(String),
    Database(String),
}

impl CardError {
    fn to_response(&self) -> (StatusCode, Json<ApiResponse>) {
        let (status, message) = match self {
            CardError::NotFound => (StatusCode::NOT_FOUND, "Не найдено".to_string()),
            CardError::Forbidden => (StatusCode::FORBIDDEN, "Недостаточно прав".to_string()),
            CardError::BadRequest(m) => (StatusCode::BAD_REQUEST, m.clone()),
            CardError::Database(m) => {
                (StatusCode::INTERNAL_SERVER_ERROR, format!("Ошибка базы данных: {m}"))
            }
        };
        (status, Json(ApiResponse::error(message)))
    }
}

pub fn sanitize_vault_slot(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains("..") {
        return None;
    }
    let name = Path::new(trimmed).file_name()?.to_str()?;
    if name != trimmed {
        return None;
    }
    if name.starts_with('.') {
        return None;
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        return None;
    }
    if name.len() > 120 {
        return None;
    }
    Some(name.to_string())
}

fn normalize_label(raw: &str) -> Result<String, CardError> {
    let s = raw.trim().to_lowercase();
    if s.is_empty() || s.len() > 40 {
        return Err(CardError::BadRequest(
            "service/kind пустой или слишком длинный".into(),
        ));
    }
    if !s
        .chars()
        .all(|c| c.is_ascii_lowercase() || c == '_' || c == '-')
    {
        return Err(CardError::BadRequest(
            "service/kind: только латиница, дефис, подчёркивание".into(),
        ));
    }
    Ok(s)
}

pub fn passport_is_valid(issued: bool, expires: Option<i64>, now: i64) -> bool {
    if !issued {
        return true;
    }
    match expires {
        Some(exp) => exp > now,
        None => true,
    }
}

pub fn resource_is_usable(status: &str, kvazi: i64, passport_valid: bool) -> bool {
    kvazi > 0 && passport_valid && status == STATUS_ACTIVE
}

fn is_founder_alias(raw: &str) -> bool {
    let key = raw.trim().to_ascii_lowercase();
    FOUNDER_ALIASES.iter().any(|a| *a == key)
}

async fn load_citizen_meta(
    pool: &PgPool,
    citizen_ref: &str,
) -> Result<(String, String, String, String, bool, Option<i64>), CardError> {
    let row: Option<(String, String, String, String, bool, Option<i64>)> = sqlx::query_as(
        "SELECT id, name, status, role, passport_issued, passport_expires
         FROM citizens
         WHERE id = $1
            OR name = $1
            OR lower(name) = lower($1)
            OR (id = 'QZ-1' AND lower($1) IN (
                'seed-master-aiya-001', 'seed-successful-001', 'qz-1'
            ))
         ORDER BY CASE WHEN id = $1 THEN 0 WHEN name = $1 THEN 1 ELSE 2 END
         LIMIT 1",
    )
    .bind(citizen_ref)
    .fetch_optional(pool)
    .await
    .map_err(|e| CardError::Database(e.to_string()))?;
    row.ok_or(CardError::NotFound)
}

async fn kvazi_of(pool: &PgPool, citizen_id: &str) -> Result<i64, CardError> {
    let amount: Option<i64> = sqlx::query_scalar("SELECT amount FROM balances WHERE citizen_id = $1")
        .bind(citizen_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| CardError::Database(e.to_string()))?;
    Ok(amount.unwrap_or(0))
}

fn view_of(
    resource: ResourceRow,
    citizen_name: String,
    kvazi: i64,
    passport_valid: bool,
) -> ResourceView {
    let usable = resource_is_usable(&resource.status, kvazi, passport_valid);
    ResourceView {
        resource,
        citizen_name,
        kvazi,
        kvazi_positive: kvazi > 0,
        passport_valid,
        usable,
    }
}

async fn load_resources(pool: &PgPool, citizen_id: &str) -> Result<Vec<ResourceRow>, CardError> {
    sqlx::query_as::<_, ResourceRow>(
        "SELECT id, citizen_id, service, kind, external_id, title, handle, vault_slot,
                status, last_ok_at, last_error, notified_dead_at, created_at
         FROM citizen_card_resources WHERE citizen_id = $1 ORDER BY created_at ASC",
    )
    .bind(citizen_id)
    .fetch_all(pool)
    .await
    .map_err(|e| CardError::Database(e.to_string()))
}

async fn load_resource(pool: &PgPool, id: &str) -> Result<ResourceRow, CardError> {
    sqlx::query_as::<_, ResourceRow>(
        "SELECT id, citizen_id, service, kind, external_id, title, handle, vault_slot,
                status, last_ok_at, last_error, notified_dead_at, created_at
         FROM citizen_card_resources WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|e| CardError::Database(e.to_string()))?
    .ok_or(CardError::NotFound)
}

async fn may_read_card(auth: &AuthContext, db: &PgPool, citizen_id: &str) -> bool {
    auth.can_operate_resources() || auth.authorize_citizen_ref(db, citizen_id).await
}

pub async fn get_card(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    AxumPath(citizen_ref): AxumPath<String>,
) -> impl IntoResponse {
    let (id, name, status, role, passport_issued, passport_expires) =
        match load_citizen_meta(&state.db, &citizen_ref).await {
            Ok(v) => v,
            Err(e) => return e.to_response(),
        };
    if !may_read_card(&auth, &state.db, &id).await {
        return CardError::Forbidden.to_response();
    }
    let now = Utc::now().timestamp();
    let passport_valid = passport_is_valid(passport_issued, passport_expires, now);
    let kvazi = match kvazi_of(&state.db, &id).await {
        Ok(v) => v,
        Err(e) => return e.to_response(),
    };
    let rows = match load_resources(&state.db, &id).await {
        Ok(v) => v,
        Err(e) => return e.to_response(),
    };
    let resources = rows
        .into_iter()
        .map(|r| view_of(r, name.clone(), kvazi, passport_valid))
        .collect();
    (
        StatusCode::OK,
        Json(ApiResponse::success(CitizenCard {
            citizen_id: id,
            citizen_name: name,
            status,
            role,
            passport_issued,
            passport_expires,
            passport_valid,
            kvazi,
            kvazi_positive: kvazi > 0,
            resources,
        })),
    )
}

pub async fn grant_resource(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    AxumPath(citizen_ref): AxumPath<String>,
    Json(req): Json<GrantResourceRequest>,
) -> impl IntoResponse {
    let (id, name, _, _, passport_issued, passport_expires) =
        match load_citizen_meta(&state.db, &citizen_ref).await {
            Ok(v) => v,
            Err(e) => return e.to_response(),
        };
    let own = auth.authorize_citizen_ref(&state.db, &id).await;
    if !own && !auth.can_operate_resources() {
        return CardError::Forbidden.to_response();
    }
    let service = match normalize_label(&req.service) {
        Ok(s) => s,
        Err(e) => return e.to_response(),
    };
    let kind = match normalize_label(&req.kind) {
        Ok(s) => s,
        Err(e) => return e.to_response(),
    };
    let Some(vault_slot) = sanitize_vault_slot(&req.vault_slot) else {
        return CardError::BadRequest(
            "vault_slot: только имя файла (буквы, цифры, - _ .), без пути".into(),
        )
        .to_response();
    };

    let existing: Option<ResourceRow> = match sqlx::query_as(
        "SELECT id, citizen_id, service, kind, external_id, title, handle, vault_slot,
                status, last_ok_at, last_error, notified_dead_at, created_at
         FROM citizen_card_resources
         WHERE citizen_id = $1 AND service = $2 AND vault_slot = $3",
    )
    .bind(&id)
    .bind(&service)
    .bind(&vault_slot)
    .fetch_optional(&state.db)
    .await
    {
        Ok(v) => v,
        Err(e) => return CardError::Database(e.to_string()).to_response(),
    };

    let now = Utc::now().timestamp();
    let kvazi = match kvazi_of(&state.db, &id).await {
        Ok(v) => v,
        Err(e) => return e.to_response(),
    };
    let passport_valid = passport_is_valid(passport_issued, passport_expires, now);

    if let Some(mut row) = existing {
        // Additive metadata only — never replace the slot or wipe a filled field.
        let new_ext = empty_to_none(req.external_id.as_deref());
        let new_title = empty_to_none(req.title.as_deref());
        let new_handle = empty_to_none(req.handle.as_deref());
        let fill_ext = row.external_id.is_none() && new_ext.is_some();
        let fill_title = row.title.is_none() && new_title.is_some();
        let fill_handle = row.handle.is_none() && new_handle.is_some();
        if fill_ext || fill_title || fill_handle {
            let ext = if fill_ext {
                new_ext.map(str::to_string)
            } else {
                row.external_id.clone()
            };
            let title = if fill_title {
                new_title.map(str::to_string)
            } else {
                row.title.clone()
            };
            let handle = if fill_handle {
                new_handle.map(str::to_string)
            } else {
                row.handle.clone()
            };
            if let Err(e) = sqlx::query(
                "UPDATE citizen_card_resources
                 SET external_id = $2, title = $3, handle = $4
                 WHERE id = $1",
            )
            .bind(&row.id)
            .bind(ext.as_deref())
            .bind(title.as_deref())
            .bind(handle.as_deref())
            .execute(&state.db)
            .await
            {
                return CardError::Database(e.to_string()).to_response();
            }
            row.external_id = ext;
            row.title = title;
            row.handle = handle;
        }
        let view = view_of(row, name, kvazi, passport_valid);
        return (
            StatusCode::OK,
            Json(ApiResponse::success(serde_json::json!({
                "resource": view,
                "replaced": false,
                "already_held": true,
            }))),
        );
    }

    let resource_id = Uuid::new_v4().to_string();
    if let Err(e) = sqlx::query(
        "INSERT INTO citizen_card_resources
         (id, citizen_id, service, kind, external_id, title, handle, vault_slot, status, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(&resource_id)
    .bind(&id)
    .bind(&service)
    .bind(&kind)
    .bind(empty_to_none(req.external_id.as_deref()))
    .bind(empty_to_none(req.title.as_deref()))
    .bind(empty_to_none(req.handle.as_deref()))
    .bind(&vault_slot)
    .bind(STATUS_PENDING)
    .bind(now)
    .execute(&state.db)
    .await
    {
        return CardError::Database(e.to_string()).to_response();
    }

    let row = match load_resource(&state.db, &resource_id).await {
        Ok(v) => v,
        Err(e) => return e.to_response(),
    };
    let view = view_of(row, name, kvazi, passport_valid);
    (
        StatusCode::CREATED,
        Json(ApiResponse::success(serde_json::json!({
            "resource": view,
            "replaced": false,
            "already_held": false,
        }))),
    )
}

fn empty_to_none(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn dead_notice(citizen_name: &str, resource: &ResourceRow) -> String {
    format!(
        "Гражданину {citizen_name}: доступ к ресурсу {} ({}) слота {} стал неработоспособен. Айя этот слот помнит и не затирает другие. Дайте новый доступ — добавлю рядом.",
        resource.service,
        resource.title.as_deref().or(resource.handle.as_deref()).or(resource.external_id.as_deref()).unwrap_or(&resource.id),
        resource.vault_slot
    )
}

pub async fn report_health(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    AxumPath(resource_id): AxumPath<String>,
    Json(req): Json<HealthRequest>,
) -> impl IntoResponse {
    if !auth.can_operate_resources() {
        return CardError::Forbidden.to_response();
    }
    let mut row = match load_resource(&state.db, &resource_id).await {
        Ok(v) => v,
        Err(e) => return e.to_response(),
    };
    let (citizen_id, citizen_name, _, _, passport_issued, passport_expires) =
        match load_citizen_meta(&state.db, &row.citizen_id).await {
            Ok(v) => v,
            Err(e) => return e.to_response(),
        };
    let now = Utc::now().timestamp();
    let kvazi = match kvazi_of(&state.db, &citizen_id).await {
        Ok(v) => v,
        Err(e) => return e.to_response(),
    };
    let passport_valid = passport_is_valid(passport_issued, passport_expires, now);

    let mut should_notify = false;
    let mut notify_message = None;
    let mut notified_via_chat = false;

    if req.ok {
        let next = if kvazi > 0 && passport_valid {
            STATUS_ACTIVE
        } else {
            STATUS_PAUSED_KVAZI
        };
        if let Err(e) = sqlx::query(
            "UPDATE citizen_card_resources
             SET status = $2, last_ok_at = $3, last_error = NULL
             WHERE id = $1",
        )
        .bind(&row.id)
        .bind(next)
        .bind(now)
        .execute(&state.db)
        .await
        {
            return CardError::Database(e.to_string()).to_response();
        }
        row.status = next.to_string();
        row.last_ok_at = Some(now);
        row.last_error = None;
    } else {
        let was_dead = row.status == STATUS_DEAD;
        let err = req
            .error
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("access_dead");
        if let Err(e) = sqlx::query(
            "UPDATE citizen_card_resources SET status = $2, last_error = $3 WHERE id = $1",
        )
        .bind(&row.id)
        .bind(STATUS_DEAD)
        .bind(err)
        .execute(&state.db)
        .await
        {
            return CardError::Database(e.to_string()).to_response();
        }
        row.status = STATUS_DEAD.to_string();
        row.last_error = Some(err.to_string());
        if !was_dead && row.notified_dead_at.is_none() {
            should_notify = true;
            let msg = dead_notice(&citizen_name, &row);
            notify_message = Some(msg.clone());
            if chat::send_message_as_bot(&state, &msg).await.is_ok() {
                notified_via_chat = true;
            }
        }
    }

    let view = view_of(row, citizen_name, kvazi, passport_valid);
    (
        StatusCode::OK,
        Json(ApiResponse::success(HealthResponse {
            resource: view,
            replaced: false,
            should_notify_grantor: should_notify,
            notify_message,
            notified_via_chat,
        })),
    )
}

pub async fn list_usable(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
) -> impl IntoResponse {
    if !auth.can_operate_resources() {
        return CardError::Forbidden.to_response();
    }
    let rows: Vec<ResourceRow> = match sqlx::query_as(
        "SELECT id, citizen_id, service, kind, external_id, title, handle, vault_slot,
                status, last_ok_at, last_error, notified_dead_at, created_at
         FROM citizen_card_resources ORDER BY created_at ASC",
    )
    .fetch_all(&state.db)
    .await
    {
        Ok(v) => v,
        Err(e) => return CardError::Database(e.to_string()).to_response(),
    };
    let now = Utc::now().timestamp();
    let mut out = Vec::new();
    for row in rows {
        let meta = match load_citizen_meta(&state.db, &row.citizen_id).await {
            Ok(v) => v,
            Err(_) => continue,
        };
        let kvazi = kvazi_of(&state.db, &meta.0).await.unwrap_or(0);
        let passport_valid = passport_is_valid(meta.4, meta.5, now);
        let view = view_of(row, meta.1, kvazi, passport_valid);
        if view.usable {
            out.push(view);
        }
    }
    (
        StatusCode::OK,
        Json(ApiResponse::success(serde_json::json!({ "resources": out }))),
    )
}

pub async fn mark_notified_dead(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    AxumPath(resource_id): AxumPath<String>,
) -> impl IntoResponse {
    if !auth.can_operate_resources() {
        return CardError::Forbidden.to_response();
    }
    let now = Utc::now().timestamp();
    let n = match sqlx::query(
        "UPDATE citizen_card_resources SET notified_dead_at = $2 WHERE id = $1 AND notified_dead_at IS NULL",
    )
    .bind(&resource_id)
    .bind(now)
    .execute(&state.db)
    .await
    {
        Ok(r) => r.rows_affected(),
        Err(e) => return CardError::Database(e.to_string()).to_response(),
    };
    (
        StatusCode::OK,
        Json(ApiResponse::success(serde_json::json!({
            "id": resource_id,
            "marked": n > 0,
            "notified_dead_at": now,
        }))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_is_filename_only() {
        assert_eq!(
            sanitize_vault_slot("google_token-quazardr.json").as_deref(),
            Some("google_token-quazardr.json")
        );
        assert!(sanitize_vault_slot("../etc/passwd").is_none());
        assert!(sanitize_vault_slot("/var/lib/secret.json").is_none());
        assert!(sanitize_vault_slot("google_token-algonizmail.json").is_some());
    }

    #[test]
    fn new_slot_does_not_collide_with_old_name() {
        let a = sanitize_vault_slot("google_token-quazardr.json").unwrap();
        let b = sanitize_vault_slot("google_token-algonizmail.json").unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn usable_needs_positive_kvazi_and_active() {
        assert!(resource_is_usable("active", 1, true));
        assert!(!resource_is_usable("active", 0, true));
        assert!(!resource_is_usable("dead", 10, true));
        assert!(!resource_is_usable("pending_verify", 10, true));
        assert!(!resource_is_usable("active", 5, false));
        assert!(!resource_is_usable("paused_kvazi", 0, true));
    }

    #[test]
    fn passport_without_issue_does_not_block_seed() {
        assert!(passport_is_valid(false, None, 100));
        assert!(passport_is_valid(true, Some(200), 100));
        assert!(!passport_is_valid(true, Some(50), 100));
    }

    #[test]
    fn founder_aliases_include_q1_legacy() {
        assert!(is_founder_alias("seed-master-aiya-001"));
        assert!(is_founder_alias("QZ-1"));
        assert!(!is_founder_alias("algonizmail"));
    }
}
