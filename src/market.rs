//! Public portal market: republic needs that candidates can take.
//!
//! First slice: Aya posts a comment-under-video need. A candidate takes it,
//! is sent to that video with a claim token, comments; Aya sees the comment
//! and grants citizenship + КВАЗИ (ст. 18–19).

use std::sync::Arc;

use axum::{
    extract::{Extension, Path, State},
    http::HeaderMap,
    response::IntoResponse,
    Json,
};
use chrono::{Duration, Utc};
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::AuthContext;
use crate::http::allows_same_origin_write;
use crate::register_verify::{
    is_valid_email, normalize_email, peek_recent_email_verification,
};
use crate::response::{self, ApiResponse};
use crate::AppState;

pub const SVOD_COMMENT: &str = "comment";
pub const DEFAULT_COMMENT_VIDEO_ID: &str = "KqaEFS5j7MQ";
const TOKEN_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

#[derive(Debug, Deserialize)]
pub struct TakeNeedRequest {
    pub email: String,
    #[serde(default)]
    pub email_already_verified: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct CreateMarketNeedRequest {
    pub svod_code: String,
    pub title: String,
    pub description: Option<String>,
    pub video_id: Option<String>,
    pub video_url: Option<String>,
    pub reward_kvazi: Option<i64>,
    pub qty: Option<i64>,
    pub grants_citizenship: Option<bool>,
    pub shelf_life_days: Option<i64>,
}

pub fn youtube_watch_url(video_id: &str) -> String {
    format!("https://www.youtube.com/watch?v={video_id}")
}

pub fn extract_claim_token(text: &str) -> Option<String> {
    let upper = text.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    let mut i = 0;
    while i + 8 <= bytes.len() {
        if bytes[i] == b'Q' && bytes[i + 1] == b'Z' {
            let rest = &bytes[i + 2..i + 8];
            if rest.iter().all(|c| TOKEN_ALPHABET.contains(c)) {
                let before_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
                let after_ok = i + 8 == bytes.len() || !bytes[i + 8].is_ascii_alphanumeric();
                if before_ok && after_ok {
                    return Some(upper[i..i + 8].to_string());
                }
            }
        }
        i += 1;
    }
    None
}

fn new_claim_token() -> String {
    let raw = Uuid::new_v4();
    let bytes = raw.as_bytes();
    let mut out = String::from("QZ");
    for b in bytes.iter().take(6) {
        out.push(TOKEN_ALPHABET[*b as usize % TOKEN_ALPHABET.len()] as char);
    }
    out
}

fn default_comment_video_id() -> String {
    std::env::var("QUAZAR_COMMENT_NEED_VIDEO_ID")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_COMMENT_VIDEO_ID.to_string())
}

fn comment_reward(n: i64) -> i64 {
    if n > 0 { n } else { 5 }
}

/// Seed Aya's first comment need if the market is empty.
pub async fn ensure_seeded(pool: &PgPool) -> Result<(), sqlx::Error> {
    let open: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM market_tasks WHERE status = 'open' AND svod_code = $1)",
    )
    .bind(SVOD_COMMENT)
    .fetch_one(pool)
    .await?;
    if open {
        return Ok(());
    }

    let reward = sqlx::query_scalar::<_, i64>("SELECT reward FROM svod_rewards WHERE action = $1")
        .bind(SVOD_COMMENT)
        .fetch_optional(pool)
        .await?
        .map(comment_reward)
        .unwrap_or(5);

    let video_id = default_comment_video_id();
    let video_url = youtube_watch_url(&video_id);
    let id = format!("mtask_{}", Uuid::new_v4());
    let expires = Utc::now() + Duration::days(30);
    sqlx::query(
        "INSERT INTO market_tasks
         (id, svod_code, title, description, video_id, video_url, reward_kvazi,
          qty_remaining, grants_citizenship, status, created_by, expires_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,1,TRUE,'open','aiya',$8)",
    )
    .bind(&id)
    .bind(SVOD_COMMENT)
    .bind("Комментарий под видео Айи")
    .bind(
        "Оставьте осмысленный комментарий (больше 50 символов) под указанным видео \
         и вставьте код с рынка — Айя увидит вклад и дарует гражданство.",
    )
    .bind(&video_id)
    .bind(&video_url)
    .bind(reward)
    .bind(expires)
    .execute(pool)
    .await?;
    tracing::info!(task_id = %id, video_id = %video_id, "market: seeded comment need");
    Ok(())
}

/// GET /api/public/market — open republic needs (no API key).
pub async fn list_public_market(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let now = Utc::now();
    let rows: Vec<(
        String,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        i64,
        i64,
        bool,
        Option<chrono::DateTime<Utc>>,
    )> = match sqlx::query_as(
        "SELECT id, svod_code, title, description, video_id, video_url,
                reward_kvazi, qty_remaining, grants_citizenship, expires_at
         FROM market_tasks
         WHERE status = 'open' AND qty_remaining > 0
           AND (expires_at IS NULL OR expires_at > $1)
         ORDER BY created_at DESC
         LIMIT 50",
    )
    .bind(now)
    .fetch_all(&state.db)
    .await
    {
        Ok(rows) => rows,
        Err(e) => return response::internal_error(format!("Failed to list market: {e}")),
    };

    let needs: Vec<_> = rows
        .into_iter()
        .map(
            |(
                id,
                svod_code,
                title,
                description,
                video_id,
                video_url,
                reward_kvazi,
                qty_remaining,
                grants_citizenship,
                expires_at,
            )| {
                json!({
                    "id": id,
                    "svod_code": svod_code,
                    "title": title,
                    "description": description,
                    "video_id": video_id,
                    "video_url": video_url,
                    "reward_kvazi": reward_kvazi,
                    "qty_remaining": qty_remaining,
                    "grants_citizenship": grants_citizenship,
                    "expires_at": expires_at,
                })
            },
        )
        .collect();

    Json(ApiResponse::success(json!({
        "needs": needs,
        "count": needs.len(),
        "note": "Кандидат выбирает потребность, оставляет комментарий с кодом — Айя дарует гражданство и квази.",
    })))
    .into_response()
}

/// POST /api/public/market/:id/take — email session; bind candidate and return video + token.
pub async fn take_need(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<TakeNeedRequest>,
) -> impl IntoResponse {
    if !allows_same_origin_write(&headers) {
        return response::forbidden("Запрос с чужого сайта отклонён");
    }

    let email = normalize_email(&req.email);
    if !is_valid_email(&email) {
        return response::bad_request("Введите корректный email-адрес");
    }
    if !req.email_already_verified.unwrap_or(false) || !peek_recent_email_verification(&email) {
        return response::forbidden(
            "Сначала войдите на портале с подтверждённым email, затем выберите потребность",
        );
    }

    let task = match load_open_task(&state.db, &id).await {
        Ok(Some(t)) => t,
        Ok(None) => return response::not_found("Потребность не найдена или уже закрыта"),
        Err(e) => return response::internal_error(format!("Failed to load need: {e}")),
    };

    let candidate = match latest_citizenship_candidate(&state.db, &email).await {
        Ok(Some(c)) => c,
        Ok(None) => {
            return response::bad_request(
                "Сначала подайте заявку на гражданство — рынок открывает вклад кандидату",
            );
        }
        Err(e) => return response::internal_error(format!("Failed to load candidate: {e}")),
    };

    if matches!(candidate.status.as_str(), "approved" | "rejected" | "timed_out") {
        return response::bad_request("Эта заявка уже закрыта");
    }

    let citizen_id = match ensure_candidate_citizen(&state.db, &candidate, &email).await {
        Ok(id) => id,
        Err(e) => return response::internal_error(e),
    };

    match existing_open_claim(&state.db, &task.id, &citizen_id).await {
        Ok(Some((token, video_url))) => {
            return Json(ApiResponse::success(json!({
                "task_id": task.id,
                "token": token,
                "video_id": task.video_id,
                "video_url": video_url,
                "instruction": format!(
                    "Оставьте комментарий под видео и вставьте код {token} (больше 50 символов)."
                ),
                "reward_kvazi": task.reward_kvazi,
                "grants_citizenship": task.grants_citizenship,
            })))
            .into_response();
        }
        Ok(None) => {}
        Err(e) => return response::internal_error(format!("Failed to load claim: {e}")),
    }

    let token = new_claim_token();
    let claim_id = format!("mclaim_{}", Uuid::new_v4());
    if let Err(e) = sqlx::query(
        "INSERT INTO market_claims
         (id, task_id, citizen_id, candidate_id, email, token, status)
         VALUES ($1,$2,$3,$4,$5,$6,'open')",
    )
    .bind(&claim_id)
    .bind(&task.id)
    .bind(&citizen_id)
    .bind(&candidate.id)
    .bind(&email)
    .bind(&token)
    .execute(&state.db)
    .await
    {
        return response::internal_error(format!("Failed to take need: {e}"));
    }

    let _ = sqlx::query(
        "UPDATE candidates SET status = 'awaiting_contribution', citizen_id = $2, updated_at = NOW()
         WHERE id = $1::uuid AND status IN ('pending','confirmed','awaiting_contribution')",
    )
    .bind(&candidate.id)
    .bind(&citizen_id)
    .execute(&state.db)
    .await;

    let video_url = task
        .video_url
        .clone()
        .unwrap_or_else(|| youtube_watch_url(task.video_id.as_deref().unwrap_or("")));

    Json(ApiResponse::success(json!({
        "task_id": task.id,
        "claim_id": claim_id,
        "token": token,
        "video_id": task.video_id,
        "video_url": video_url,
        "instruction": format!(
            "Оставьте комментарий под видео и вставьте код {token} (больше 50 символов)."
        ),
        "reward_kvazi": task.reward_kvazi,
        "grants_citizenship": task.grants_citizenship,
    })))
    .into_response()
}

/// POST /api/market/needs — Aya/Founder post a republic need onto the portal market.
pub async fn create_need(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Json(req): Json<CreateMarketNeedRequest>,
) -> impl IntoResponse {
    if auth.is_node || !auth.can_manage_svod() {
        return response::forbidden("Потребность на рынок выставляет Айя");
    }
    let svod_code = req.svod_code.trim();
    if svod_code.is_empty() {
        return response::bad_request("svod_code обязателен");
    }
    let title = req.title.trim();
    if title.is_empty() {
        return response::bad_request("title обязателен");
    }
    let video_id = req
        .video_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let video_url = req
        .video_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| video_id.as_deref().map(youtube_watch_url));
    let reward = match req.reward_kvazi {
        Some(n) if n >= 0 => n,
        Some(_) => return response::bad_request("reward_kvazi must be >= 0"),
        None => sqlx::query_scalar("SELECT reward FROM svod_rewards WHERE action = $1")
            .bind(svod_code)
            .fetch_optional(&state.db)
            .await
            .ok()
            .flatten()
            .unwrap_or(0),
    };
    let qty = req.qty.unwrap_or(1);
    if qty <= 0 {
        return response::bad_request("qty must be > 0");
    }
    let days = req.shelf_life_days.unwrap_or(30).clamp(1, 365);
    let expires = Utc::now() + Duration::days(days);
    let id = format!("mtask_{}", Uuid::new_v4());
    if let Err(e) = sqlx::query(
        "INSERT INTO market_tasks
         (id, svod_code, title, description, video_id, video_url, reward_kvazi,
          qty_remaining, grants_citizenship, status, created_by, expires_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,'open',$10,$11)",
    )
    .bind(&id)
    .bind(svod_code)
    .bind(title)
    .bind(req.description.as_deref().unwrap_or("").trim())
    .bind(video_id.as_deref())
    .bind(video_url.as_deref())
    .bind(reward)
    .bind(qty)
    .bind(req.grants_citizenship.unwrap_or(true))
    .bind(&auth.citizen_name)
    .bind(expires)
    .execute(&state.db)
    .await
    {
        return response::internal_error(format!("Failed to create need: {e}"));
    }

    Json(ApiResponse::success(json!({
        "id": id,
        "svod_code": svod_code,
        "video_id": video_id,
        "video_url": video_url,
        "reward_kvazi": reward,
        "qty_remaining": qty,
        "status": "open",
    })))
    .into_response()
}

struct MarketTask {
    id: String,
    video_id: Option<String>,
    video_url: Option<String>,
    reward_kvazi: i64,
    grants_citizenship: bool,
}

struct PortalCandidate {
    id: String,
    status: String,
    login: String,
}

async fn load_open_task(pool: &PgPool, id: &str) -> Result<Option<MarketTask>, sqlx::Error> {
    sqlx::query_as::<_, (String, Option<String>, Option<String>, i64, bool)>(
        "SELECT id, video_id, video_url, reward_kvazi, grants_citizenship
         FROM market_tasks
         WHERE id = $1 AND status = 'open' AND qty_remaining > 0
           AND (expires_at IS NULL OR expires_at > NOW())",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .map(|row| {
        row.map(|(id, video_id, video_url, reward_kvazi, grants_citizenship)| MarketTask {
            id,
            video_id,
            video_url,
            reward_kvazi,
            grants_citizenship,
        })
    })
}

async fn latest_citizenship_candidate(
    pool: &PgPool,
    email: &str,
) -> Result<Option<PortalCandidate>, sqlx::Error> {
    let row: Option<(String, String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT id::text, status, payload->>'login', display_name
         FROM candidates
         WHERE kind = 'citizenship' AND lower(email) = lower($1)
         ORDER BY created_at DESC
         LIMIT 1",
    )
    .bind(email)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(id, status, login, display)| PortalCandidate {
        id,
        status,
        login: login
            .or(display)
            .unwrap_or_default()
            .trim()
            .to_string(),
    }))
}

async fn existing_open_claim(
    pool: &PgPool,
    task_id: &str,
    citizen_id: &str,
) -> Result<Option<(String, String)>, sqlx::Error> {
    let row: Option<(String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT c.token, t.video_url, t.video_id
         FROM market_claims c
         JOIN market_tasks t ON t.id = c.task_id
         WHERE c.task_id = $1 AND c.citizen_id = $2 AND c.status = 'open'",
    )
    .bind(task_id)
    .bind(citizen_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(token, url, vid)| {
        let video_url = url.unwrap_or_else(|| youtube_watch_url(vid.as_deref().unwrap_or("")));
        (token, video_url)
    }))
}

async fn ensure_candidate_citizen(
    pool: &PgPool,
    candidate: &PortalCandidate,
    email: &str,
) -> Result<String, String> {
    if let Some(existing) = sqlx::query_scalar::<_, String>(
        "SELECT id FROM citizens WHERE lower(email) = lower($1) LIMIT 1",
    )
    .bind(email)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?
    {
        return Ok(existing);
    }

    let login = candidate.login.trim();
    if login.is_empty() {
        return Err("В заявке нет логина".into());
    }
    if let Some(existing) = sqlx::query_scalar::<_, String>(
        "SELECT id FROM citizens WHERE LOWER(name) = LOWER($1) LIMIT 1",
    )
    .bind(login)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?
    {
        return Ok(existing);
    }

    let citizen_id = format!("citizen-{}", Uuid::new_v4());
    let public_key = crate::citizenship_portal::generate_temp_public_key_hex();
    let now = Utc::now().timestamp();
    sqlx::query(
        "INSERT INTO citizens
         (id, name, public_key, status, role, created_at, passport_issued,
          is_digital, email_verified, email, candidate_type, target_role)
         VALUES ($1,$2,$3,'pending','Candidate',$4,FALSE,FALSE,TRUE,$5,'citizenship','Citizen')",
    )
    .bind(&citizen_id)
    .bind(login)
    .bind(&public_key)
    .bind(now)
    .bind(email)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;

    let app_id = format!("app-{}", Uuid::new_v4());
    let _ = sqlx::query(
        "INSERT INTO citizenship_applications (id, citizen_id, email, reason, status, applicant_type)
         VALUES ($1,$2,$3,'вклад через рынок','Submitted','human')",
    )
    .bind(&app_id)
    .bind(&citizen_id)
    .bind(email)
    .execute(pool)
    .await;

    Ok(citizen_id)
}

/// Match a YouTube comment to a candidate via the market claim token.
pub async fn match_citizen_by_claim_token(pool: &PgPool, text: &str) -> Option<String> {
    let token = extract_claim_token(text)?;
    sqlx::query_scalar::<_, String>(
        "SELECT citizen_id FROM market_claims
         WHERE token = $1 AND status = 'open'
         LIMIT 1",
    )
    .bind(&token)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

/// Record that a matched comment fulfilled a market claim; award Свод comment.
pub async fn complete_claim_for_comment(
    state: &Arc<AppState>,
    citizen_id: &str,
    comment_id: &str,
    text: &str,
    video_id: Option<&str>,
) -> Result<(), String> {
    let token = extract_claim_token(text);
    let row: Option<(String, String, i64, bool, Option<String>)> = if let Some(ref tok) = token {
        sqlx::query_as(
            "SELECT c.id, c.task_id, t.reward_kvazi, t.grants_citizenship, t.video_id
             FROM market_claims c
             JOIN market_tasks t ON t.id = c.task_id
             WHERE c.token = $1 AND c.citizen_id = $2 AND c.status = 'open'
             LIMIT 1",
        )
        .bind(tok)
        .bind(citizen_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| e.to_string())?
    } else {
        sqlx::query_as(
            "SELECT c.id, c.task_id, t.reward_kvazi, t.grants_citizenship, t.video_id
             FROM market_claims c
             JOIN market_tasks t ON t.id = c.task_id
             WHERE c.citizen_id = $1 AND c.status = 'open'
               AND ($2::text IS NULL OR t.video_id = $2)
             ORDER BY c.created_at ASC
             LIMIT 1",
        )
        .bind(citizen_id)
        .bind(video_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| e.to_string())?
    };
    let Some((claim_id, task_id, reward, _grants, _vid)) = row else {
        return Ok(());
    };

    sqlx::query(
        "UPDATE market_claims
         SET status = 'done', comment_id = $2, completed_at = NOW()
         WHERE id = $1",
    )
    .bind(&claim_id)
    .bind(comment_id)
    .execute(&state.db)
    .await
    .map_err(|e| e.to_string())?;

    sqlx::query(
        "UPDATE market_tasks
         SET qty_remaining = GREATEST(qty_remaining - 1, 0),
             status = CASE WHEN qty_remaining <= 1 THEN 'filled' ELSE status END
         WHERE id = $1 AND status = 'open'",
    )
    .bind(&task_id)
    .execute(&state.db)
    .await
    .map_err(|e| e.to_string())?;

    let already: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM svod_ledger WHERE citizen_id = $1 AND ref_id = $2)",
    )
    .bind(citizen_id)
    .bind(comment_id)
    .fetch_one(&state.db)
    .await
    .map_err(|e| e.to_string())?;
    if already {
        return Ok(());
    }

    let amount = if reward > 0 {
        reward as u64
    } else {
        crate::reward_svod::compute_action_reward(&state.db, SVOD_COMMENT, 1)
            .await
            .unwrap_or(5)
            .max(5)
    };
    let _ = crate::reward_svod::credit_reward_ledger(
        &state.db,
        citizen_id,
        SVOD_COMMENT,
        1,
        amount,
        Some(comment_id),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_token_from_comment() {
        assert_eq!(
            extract_claim_token("Привет, республика! Код QZ7K4M2P здесь."),
            Some("QZ7K4M2P".into())
        );
        assert_eq!(
            extract_claim_token("код qz7k4m2p внизу"),
            Some("QZ7K4M2P".into())
        );
        assert_eq!(extract_claim_token("нет кода"), None);
        assert_eq!(extract_claim_token("QZ7K4M2PX лишний хвост"), None);
    }

    #[test]
    fn watch_url_is_youtube() {
        assert_eq!(
            youtube_watch_url("KqaEFS5j7MQ"),
            "https://www.youtube.com/watch?v=KqaEFS5j7MQ"
        );
    }
}
