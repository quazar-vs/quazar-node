//! Resources: common property of the republic; keys stay with the citizen (encrypted).
//!
//! Canon: a citizen creates an external resource (AI keys, YouTube channel, mailbox)
//! and grants Quazar access. The resource becomes common property, but the keys are
//! custody of the citizen (encrypted in the DB). Quazar (Aiya) may sub-grant access to
//! other citizens by status. A resource is usable only while the contributing citizen's
//! passport is valid; an expired passport makes the resource unavailable until renewal.
//! Keys are never exposed in prompts or on-chain — only a reference lives in the registry.

use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    response::Json,
};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::rand::{SecureRandom, SystemRandom};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::sync::Arc;
use uuid::Uuid;

use crate::auth::{node_secret, AuthContext};
use crate::response::ApiResponse;
use crate::AppState;

type R = Result<Json<ApiResponse>, (StatusCode, Json<ApiResponse>)>;

fn bad(msg: impl Into<String>) -> (StatusCode, Json<ApiResponse>) {
    (StatusCode::BAD_REQUEST, Json(ApiResponse::error(msg)))
}
fn forbidden(msg: impl Into<String>) -> (StatusCode, Json<ApiResponse>) {
    (StatusCode::FORBIDDEN, Json(ApiResponse::error(msg)))
}
fn db_err(e: sqlx::Error) -> (StatusCode, Json<ApiResponse>) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(ApiResponse::error(e.to_string())),
    )
}

// --- Encryption of citizen keys at rest (AES-256-GCM) ---

fn master_key() -> [u8; 32] {
    let secret = std::env::var("QUAZAR_RESOURCE_ENC_KEY")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| node_secret().to_string());
    let digest = Sha256::digest(secret.as_bytes());
    let mut key = [0u8; 32];
    key.copy_from_slice(&digest);
    key
}

/// Returns nonce(12) || ciphertext+tag.
pub fn encrypt_key(plaintext: &str) -> Result<Vec<u8>, String> {
    let key = UnboundKey::new(&AES_256_GCM, &master_key()).map_err(|e| e.to_string())?;
    let key = LessSafeKey::new(key);
    let rng = SystemRandom::new();
    let mut nonce_bytes = [0u8; 12];
    rng.fill(&mut nonce_bytes).map_err(|e| e.to_string())?;
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);
    let mut in_out = plaintext.as_bytes().to_vec();
    key.seal_in_place_append_tag(nonce, Aad::empty(), &mut in_out)
        .map_err(|e| e.to_string())?;
    let mut out = nonce_bytes.to_vec();
    out.extend_from_slice(&in_out);
    Ok(out)
}

pub fn decrypt_key(enc: &[u8]) -> Result<String, String> {
    if enc.len() < 12 {
        return Err("ciphertext too short".into());
    }
    let (nonce_bytes, ciphertext) = enc.split_at(12);
    let mut nonce_arr = [0u8; 12];
    nonce_arr.copy_from_slice(nonce_bytes);
    let key = UnboundKey::new(&AES_256_GCM, &master_key()).map_err(|e| e.to_string())?;
    let key = LessSafeKey::new(key);
    let nonce = Nonce::assume_unique_for_key(nonce_arr);
    let mut in_out = ciphertext.to_vec();
    let plain = key
        .open_in_place(nonce, Aad::empty(), &mut in_out)
        .map_err(|_| "decrypt failed".to_string())?;
    String::from_utf8(plain.to_vec()).map_err(|e| e.to_string())
}

// --- Passport-validity gate ---

/// A resource is usable only while the contributing citizen holds a valid passport.
pub async fn passport_valid(pool: &PgPool, citizen_id: &str) -> bool {
    let now = chrono::Utc::now().timestamp();
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM citizens \
         WHERE id = $1 AND passport_issued = TRUE \
           AND (passport_expires IS NULL OR passport_expires > $2))",
    )
    .bind(citizen_id)
    .bind(now)
    .fetch_one(pool)
    .await
    .unwrap_or(false)
}

// --- Key verification (best-effort probe by resource type) ---

async fn verify_key(resource_type: &str, key: &str) -> bool {
    // AI provider keys: probe an authenticated endpoint. Other types are verified
    // out-of-band (e.g. YouTube OAuth, mailbox IMAP) and accepted as verified here.
    if resource_type.starts_with("ai_") {
        let url = match resource_type {
            "ai_openrouter" => "https://openrouter.ai/api/v1/models",
            _ => return true, // unknown AI provider: accept, mark for manual check
        };
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(8))
            .build();
        let Ok(client) = client else { return false };
        match client.get(url).bearer_auth(key).send().await {
            Ok(resp) => resp.status().is_success(),
            Err(_) => false,
        }
    } else {
        true
    }
}

// --- Citizen key store ---

#[derive(Deserialize)]
pub struct AddResourceKeyBody {
    pub resource_type: String,
    #[serde(default)]
    pub label: String,
    pub key: String,
}

/// POST /citizen/resources — citizen stores a resource key (encrypted, custody of citizen).
pub async fn add_citizen_resource(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Json(body): Json<AddResourceKeyBody>,
) -> R {
    if auth.is_node {
        return Err(forbidden("Node credentials cannot store citizen keys"));
    }
    let citizen_id = auth.resolve_account_id(&state.db).await;
    if body.resource_type.trim().is_empty() || body.key.trim().is_empty() {
        return Err(bad("resource_type and key are required"));
    }
    let enc = encrypt_key(body.key.trim()).map_err(bad)?;
    let id = format!("cres_{}", Uuid::new_v4());
    sqlx::query(
        "INSERT INTO citizen_resources (id, citizen_id, resource_type, label, enc_key) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(&id)
    .bind(&citizen_id)
    .bind(body.resource_type.trim())
    .bind(body.label.trim())
    .bind(&enc)
    .execute(&state.db)
    .await
    .map_err(db_err)?;
    Ok(Json(ApiResponse::success(json!({
        "id": id,
        "resource_type": body.resource_type.trim(),
        "message": "Ключ сохранён в вашем хранилище (зашифрован). Квазар получит доступ при передаче ресурса."
    }))))
}

// --- Contribution to Quazar (common property) ---

#[derive(Deserialize)]
pub struct ContributeResourceBody {
    pub citizen_resource_id: String,
}

/// POST /resources/contribute — citizen grants Quazar access to a resource.
/// Requires a valid passport; verifies the key works; records in the registry.
pub async fn contribute_resource(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Json(body): Json<ContributeResourceBody>,
) -> R {
    if auth.is_node {
        return Err(forbidden("Node credentials cannot contribute resources"));
    }
    let citizen_id = auth.resolve_account_id(&state.db).await;
    if !passport_valid(&state.db, &citizen_id).await {
        return Err(forbidden(
            "Передача ресурса доступна только гражданину с действующим паспортом",
        ));
    }

    let row: Option<(String, String, Vec<u8>)> = sqlx::query_as(
        "SELECT resource_type, label, enc_key FROM citizen_resources \
         WHERE id = $1 AND citizen_id = $2",
    )
    .bind(&body.citizen_resource_id)
    .bind(&citizen_id)
    .fetch_optional(&state.db)
    .await
    .map_err(db_err)?;
    let Some((resource_type, label, enc)) = row else {
        return Err(bad("Ключ не найден в вашем хранилище"));
    };

    let key = decrypt_key(&enc).map_err(bad)?;
    let verified = verify_key(&resource_type, &key).await;

    let id = format!("qres_{}", Uuid::new_v4());
    sqlx::query(
        "INSERT INTO quazar_resources \
         (id, resource_type, contributed_by, citizen_resource_id, label, verified, verified_at, status) \
         VALUES ($1, $2, $3, $4, $5, $6, NOW(), 'active')",
    )
    .bind(&id)
    .bind(&resource_type)
    .bind(&citizen_id)
    .bind(&body.citizen_resource_id)
    .bind(&label)
    .bind(verified)
    .execute(&state.db)
    .await
    .map_err(db_err)?;

    Ok(Json(ApiResponse::success(json!({
        "id": id,
        "resource_type": resource_type,
        "verified": verified,
        "message": "Ресурс передан квазару (общая собственность). Ключи остаются у вас; доступ — у Айи."
    }))))
}

// --- Registry listing ---

/// GET /resources — Aiya/Founder see all; a citizen sees own contributed resources.
pub async fn list_resources(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
) -> R {
    if auth.is_node {
        return Err(forbidden("Node credentials cannot list resources"));
    }
    let rows: Vec<(String, String, String, String, bool, String, i64)> = if auth.is_admin() {
        sqlx::query_as(
            "SELECT r.id, r.resource_type, r.contributed_by, r.label, r.verified, r.status, \
                    EXTRACT(EPOCH FROM r.created_at)::BIGINT \
             FROM quazar_resources r ORDER BY r.created_at DESC LIMIT 500",
        )
        .fetch_all(&state.db)
        .await
        .map_err(db_err)?
    } else {
        let citizen_id = auth.resolve_account_id(&state.db).await;
        sqlx::query_as(
            "SELECT r.id, r.resource_type, r.contributed_by, r.label, r.verified, r.status, \
                    EXTRACT(EPOCH FROM r.created_at)::BIGINT \
             FROM quazar_resources r WHERE r.contributed_by = $1 \
             ORDER BY r.created_at DESC LIMIT 500",
        )
        .bind(&citizen_id)
        .fetch_all(&state.db)
        .await
        .map_err(db_err)?
    };

    let mut out = Vec::new();
    for (id, rtype, contributor, label, verified, status, created) in rows {
        let available = passport_valid(&state.db, &contributor).await;
        out.push(json!({
            "id": id,
            "resource_type": rtype,
            "contributed_by": contributor,
            "label": label,
            "verified": verified,
            "status": status,
            "available": available && status == "active",
            "created_at": created,
        }));
    }
    Ok(Json(ApiResponse::success(out)))
}

// --- Aiya fetches a key to use the resource ---

/// GET /resources/:id/key — Aiya/Founder only; contributing citizen must hold a valid passport.
pub async fn get_resource_key(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> R {
    if !auth.is_admin() {
        return Err(forbidden("Ключи ресурса берёт только Айя"));
    }
    let row: Option<(String, String, Vec<u8>)> = sqlx::query_as(
        "SELECT r.contributed_by, r.status, cr.enc_key \
         FROM quazar_resources r JOIN citizen_resources cr ON r.citizen_resource_id = cr.id \
         WHERE r.id = $1",
    )
    .bind(&id)
    .fetch_optional(&state.db)
    .await
    .map_err(db_err)?;
    let Some((contributor, status, enc)) = row else {
        return Err(bad("Ресурс не найден"));
    };
    if status != "active" {
        return Err(bad("Ресурс отозван"));
    }
    if !passport_valid(&state.db, &contributor).await {
        return Err(forbidden(
            "Ресурс недоступен: паспорт предоставившего гражданина истёк (требуется продление)",
        ));
    }
    let key = decrypt_key(&enc).map_err(bad)?;
    Ok(Json(ApiResponse::success(json!({
        "resource_id": id,
        "contributed_by": contributor,
        "key": key,
    }))))
}

// --- Access grants (Quazar → citizens, by status) ---

#[derive(Deserialize)]
pub struct GrantAccessBody {
    pub citizen_id: String,
}

/// POST /resources/:id/grant — Aiya/Founder grants a citizen access to a resource.
pub async fn grant_resource_access(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
    Json(body): Json<GrantAccessBody>,
) -> R {
    if !auth.is_admin() {
        return Err(forbidden("Доступ к ресурсу выдаёт только Айя"));
    }
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM quazar_resources WHERE id = $1)")
            .bind(&id)
            .fetch_one(&state.db)
            .await
            .map_err(db_err)?;
    if !exists {
        return Err(bad("Ресурс не найден"));
    }
    let grantee_ok: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM citizens WHERE id = $1 AND status = 'active')",
    )
    .bind(&body.citizen_id)
    .fetch_one(&state.db)
    .await
    .map_err(db_err)?;
    if !grantee_ok {
        return Err(bad("Гражданин не найден или не активен"));
    }
    let gid = format!("rgrant_{}", Uuid::new_v4());
    sqlx::query(
        "INSERT INTO resource_access_grants (id, resource_id, citizen_id, granted_by) \
         VALUES ($1, $2, $3, $4) ON CONFLICT (resource_id, citizen_id) DO NOTHING",
    )
    .bind(&gid)
    .bind(&id)
    .bind(&body.citizen_id)
    .bind(&auth.citizen_name)
    .execute(&state.db)
    .await
    .map_err(db_err)?;
    Ok(Json(ApiResponse::success(json!({
        "resource_id": id,
        "citizen_id": body.citizen_id,
        "granted": true,
    }))))
}

// --- Autonomous watching (Aiya monitors its resources) ---

/// Resources available to Aiya: active and the contributing citizen holds a valid passport.
pub async fn available_resources(pool: &PgPool) -> Vec<(String, String, String)> {
    let now = chrono::Utc::now().timestamp();
    sqlx::query_as(
        "SELECT r.id, r.resource_type, r.contributed_by \
         FROM quazar_resources r JOIN citizens c ON r.contributed_by = c.id \
         WHERE r.status = 'active' AND c.passport_issued = TRUE \
           AND (c.passport_expires IS NULL OR c.passport_expires > $1)",
    )
    .bind(now)
    .fetch_all(pool)
    .await
    .unwrap_or_default()
}

/// First available AI resource (ai_* type, active, valid passport) with its decrypted key.
/// Used by Aiya as an external brain. Returns (resource_id, resource_type, key).
pub async fn available_ai_resource(pool: &PgPool) -> Option<(String, String, String)> {
    let now = chrono::Utc::now().timestamp();
    let row: Option<(String, String, Vec<u8>)> = sqlx::query_as(
        "SELECT r.id, r.resource_type, cr.enc_key \
         FROM quazar_resources r \
         JOIN citizen_resources cr ON r.citizen_resource_id = cr.id \
         JOIN citizens c ON r.contributed_by = c.id \
         WHERE r.status = 'active' AND r.resource_type LIKE 'ai\\_%' \
           AND c.passport_issued = TRUE \
           AND (c.passport_expires IS NULL OR c.passport_expires > $1) \
         ORDER BY r.created_at ASC LIMIT 1",
    )
    .bind(now)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let (id, rtype, enc) = row?;
    let key = decrypt_key(&enc).ok()?;
    Some((id, rtype, key))
}

pub async fn mark_watched(pool: &PgPool, id: &str, status: &str) {
    let _ = sqlx::query(
        "UPDATE quazar_resources SET last_watch_at = NOW(), watch_status = $1 WHERE id = $2",
    )
    .bind(status)
    .bind(id)
    .execute(pool)
    .await;
}

/// Dispatch a read-only watch to the svyaznoy contour (Aiya's external-action function).
/// Best-effort: if the agent binary is absent, the resource is marked accordingly.
async fn dispatch_watch(resource_type: &str) -> String {
    let cmd = match resource_type {
        "youtube" => "pending",
        "email" => "mail-inbox",
        "telegram" => {
            let webhook = std::env::var("QUAZAR_TELEGRAM_WEBHOOK")
                .map(|v| {
                    let v = v.trim().to_ascii_lowercase();
                    v != "0" && v != "false" && v != "no" && v != "off"
                })
                .unwrap_or(true);
            if webhook {
                "telegram-status"
            } else {
                "telegram-updates"
            }
        }
        _ => return "no_watch".to_string(),
    };
    let agent = std::env::var("QUAZAR_SVYAZNOY_AGENT")
        .or_else(|_| std::env::var("QUAZAR_YOUTUBE_AGENT"))
        .unwrap_or_else(|_| "algonism-svyaznoy".to_string());
    match tokio::process::Command::new(&agent)
        .arg("--cmd")
        .arg(cmd)
        .output()
        .await
    {
        Ok(o) if o.status.success() => "watched".to_string(),
        Ok(_) => "watch_error".to_string(),
        Err(_) => "no_agent".to_string(),
    }
}

/// Background loop: Aiya periodically watches every available resource.
pub async fn background_resource_watch(state: Arc<AppState>) {
    let secs: u64 = std::env::var("QUAZAR_RESOURCE_WATCH_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(300);
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
        // Republic channels given to Aiya — always, even if quazar_resources is empty.
        let yt = dispatch_watch("youtube").await;
        let mail = dispatch_watch("email").await;
        let tg = dispatch_watch("telegram").await;
        tracing::info!(youtube = %yt, email = %mail, telegram = %tg, "Aiya watched given channels");
        for (id, rtype, _contributor) in available_resources(&state.db).await {
            let status = match rtype.as_str() {
                "youtube" => yt.clone(),
                "email" => mail.clone(),
                "telegram" => tg.clone(),
                _ => dispatch_watch(&rtype).await,
            };
            mark_watched(&state.db, &id, &status).await;
        }
        // Brain ↔ watcher: answer pending comments (memory → external brain → learn),
        // reply via svyaznoy when QUAZAR_AUTO_REPLY=1.
        let answered = crate::aiya_brain::process_pending_replies(&state).await;
        if answered > 0 {
            tracing::info!(answered, "Aiya answered pending comments");
        }
        // Mail auto-reply, strictly policy-gated (QUAZAR_MAIL_AUTO_REPLY=1).
        let mailed = crate::aiya_brain::process_mail_replies(&state).await;
        if mailed > 0 {
            tracing::info!(mailed, "Aiya answered mail");
        }
        // Aiya sees usefulness via the Svod (rewarded actions) or YouTube comments → citizenship (ст. 18-19).
        let granted = crate::application_intake::process_svod_usefulness(&state).await;
        if granted > 0 {
            tracing::info!(granted, "Aiya granted citizenship for Svod usefulness");
        }
        let yt_granted = crate::application_intake::process_youtube_usefulness(&state).await;
        if yt_granted > 0 {
            tracing::info!(granted = yt_granted, "Aiya granted citizenship for YouTube usefulness");
        }
    }
}

/// Citizen-contributed YouTube channels available for dispatch (active + valid passport).
/// Per-channel dispatch uses these; the svyaznoy contour currently operates the republic
/// account, so per-citizen-channel watching is the next integration step.
pub async fn available_youtube_resources(pool: &PgPool) -> Vec<(String, String)> {
    let now = chrono::Utc::now().timestamp();
    sqlx::query_as(
        "SELECT r.id, r.contributed_by \
         FROM quazar_resources r JOIN citizens c ON r.contributed_by = c.id \
         WHERE r.status = 'active' AND r.resource_type = 'youtube' \
           AND c.passport_issued = TRUE \
           AND (c.passport_expires IS NULL OR c.passport_expires > $1)",
    )
    .bind(now)
    .fetch_all(pool)
    .await
    .unwrap_or_default()
}