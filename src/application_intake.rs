//! Email application intake: Aiya recognizes citizenship applications arriving by mail.
//!
//! The svyaznoy contour (Python) fetches raw mail; the brain (Rust) parses and
//! classifies it (DNA law: recognition is a brain skill). A recognized application
//! is queued in `email_applications` for the citizenship flow; other mail is answered
//! as a question by the brain.

use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    response::Json,
};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

use crate::auth::AuthContext;
use crate::response::ApiResponse;
use crate::AppState;

/// Structured data extracted from an application email.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplicationData {
    pub name: String,
    pub email: String,
    pub reason: String,
}

/// Whether a mail is an application (subject/body marker), not a question.
pub fn is_application(subject: &str, body: &str) -> bool {
    let s = subject.to_lowercase();
    let b = body.to_lowercase();
    s.contains("заявка") || s.contains("application") || b.contains("заявка на гражданство")
}

/// Extract a "Label: value" field from the body (case-insensitive label).
fn extract_field(body: &str, labels: &[&str]) -> Option<String> {
    for line in body.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_lowercase();
        for label in labels {
            let ll = label.to_lowercase();
            if !lower.starts_with(&ll) {
                continue;
            }
            let after = &lower[ll.len()..];
            let after_trim = after.trim_start();
            if after_trim.starts_with(':') || after_trim.starts_with('-') || after_trim.starts_with('—') {
                let sep_offset = ll.len() + (after.len() - after_trim.len());
                let val = trimmed[sep_offset..]
                    .trim_start_matches(|c: char| c == ':' || c == '-' || c == '—' || c.is_whitespace())
                    .trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

/// Parse an application email. Returns None if not an application or no email found.
pub fn parse_application(subject: &str, body: &str, from: &str) -> Option<ApplicationData> {
    if !is_application(subject, body) {
        return None;
    }
    let email = extract_field(body, &["email", "e-mail", "почта"])
        .or_else(|| crate::aiya_brain::extract_email_addr(from))
        .unwrap_or_default();
    if email.is_empty() {
        return None;
    }
    let name = extract_field(body, &["имя", "login", "логин", "name"]).unwrap_or_default();
    let reason = extract_field(body, &["вклад", "причина", "reason", "описание"])
        .unwrap_or_else(|| body.trim().to_string());
    Some(ApplicationData { name, email, reason })
}

/// Queue a recognized application (source=email) for the citizenship flow.
pub async fn intake_application(
    state: &Arc<AppState>,
    data: &ApplicationData,
    subject: &str,
) -> Result<String, String> {
    let id = format!("emailapp_{}", Uuid::new_v4());
    sqlx::query(
        "INSERT INTO email_applications (id, from_email, name, reason, subject, status) \
         VALUES ($1, $2, $3, $4, $5, 'new')",
    )
    .bind(&id)
    .bind(&data.email)
    .bind(&data.name)
    .bind(&data.reason)
    .bind(subject)
    .execute(&state.db)
    .await
    .map_err(|e| e.to_string())?;

    let event_id = format!("email_app_{}", Uuid::new_v4());
    let _ = crate::chain_events::emit_signed_event(
        state,
        "CitizenRequested",
        "aiya",
        "Заявка из почты",
        &format!("Айя распознала заявку из почты: {}", data.email),
        Some(&event_id),
        json!({
            "email": data.email,
            "name": data.name,
            "source": "email",
            "application_id": id,
        }),
    )
    .await;
    Ok(id)
}

/// Aiya skill: receive an application, verify its fulfillment, grant citizenship
/// (no passport). The simplest case: submitted application → citizenship, passport later.
/// Creates a Candidate, records the fulfilled application, grants Citizen (active, no
/// passport), records the grant on-chain and learns the outcome.
pub async fn process_email_application(
    state: &Arc<AppState>,
    application_id: &str,
) -> Result<serde_json::Value, String> {
    let row: Option<(String, String, String, String)> = sqlx::query_as(
        "SELECT from_email, name, reason, status FROM email_applications WHERE id = $1",
    )
    .bind(application_id)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| e.to_string())?;
    let Some((email, name, reason, status)) = row else {
        return Err("Заявка не найдена".into());
    };
    if status != "new" {
        return Err("Заявка уже обработана".into());
    }

    // Verify the application data (name must be a valid citizen name).
    let name = crate::validator::normalize_and_validate_citizen_name(&name)
        .map_err(|e| format!("Имя заявки некорректно: {e}"))?;

    let now = chrono::Utc::now().timestamp();
    let citizen_id = format!("citizen-{}", Uuid::new_v4());
    let public_key = crate::citizenship_portal::generate_temp_public_key_hex();

    // Create the Candidate.
    sqlx::query(
        "INSERT INTO citizens (id, name, public_key, status, role, created_at, passport_issued, \
         is_digital, email_verified, email, candidate_type, target_role) \
         VALUES ($1, $2, $3, 'pending', 'Candidate', $4, FALSE, FALSE, FALSE, $5, 'citizenship', 'Citizen')",
    )
    .bind(&citizen_id)
    .bind(&name)
    .bind(&public_key)
    .bind(now)
    .bind(&email)
    .execute(&state.db)
    .await
    .map_err(|e| e.to_string())?;

    // Record the application (Submitted). Citizenship is NOT granted here: the applicant
    // is only a Candidate; citizenship follows demonstrated usefulness (ст. 18-19).
    let app_id = format!("app-{}", Uuid::new_v4());
    sqlx::query(
        "INSERT INTO citizenship_applications (id, citizen_id, email, reason, status, applicant_type) \
         VALUES ($1, $2, $3, $4, 'Submitted', 'human')",
    )
    .bind(&app_id)
    .bind(&citizen_id)
    .bind(&email)
    .bind(&reason)
    .execute(&state.db)
    .await
    .map_err(|e| e.to_string())?;

    let event_id = format!("citizen_requested_{}", citizen_id);
    let _ = crate::chain_events::emit_signed_event(
        state,
        "CitizenRequested",
        "aiya",
        "Заявка принята: Кандидат",
        &format!("Айя приняла заявку: {name} — Кандидат. Гражданство — после полезности."),
        Some(&event_id),
        json!({
            "citizen_id": citizen_id,
            "role": "Candidate",
            "source": "email_application",
            "application_id": application_id,
        }),
    )
    .await;

    sqlx::query("UPDATE email_applications SET status = 'candidate', citizen_id = $1 WHERE id = $2")
        .bind(&citizen_id)
        .bind(application_id)
        .execute(&state.db)
        .await
        .map_err(|e| e.to_string())?;

    let _ = crate::aiya_brain::record_experience(
        state,
        "accept_application",
        None,
        None,
        Some(application_id),
        "candidate_created",
    )
    .await;

    Ok(json!({
        "citizen_id": citizen_id,
        "name": name,
        "role": "Candidate",
        "passport_issued": false,
        "message": "Заявка принята: статус Кандидат. Гражданство даруется после полезности (комментарий/лайк на YouTube).",
    }))
}

/// Aiya skill: verify a Candidate's usefulness (promotion of Quazar — a YouTube comment
/// or like) and grant citizenship (no passport). Aiya must SEE the usefulness.
/// `usefulness_type`: "youtube_comment" | "youtube_like"; `usefulness_ref`: comment/video id.
pub async fn verify_usefulness(
    state: &Arc<AppState>,
    citizen_id: &str,
    usefulness_type: &str,
    usefulness_ref: &str,
) -> Result<serde_json::Value, String> {
    if !matches!(usefulness_type, "youtube_comment" | "youtube_like") {
        return Err("Полезность: комментарий или лайк на YouTube".into());
    }
    if usefulness_ref.trim().is_empty() {
        return Err("Нужен идентификатор комментария/видео (свидетельство полезности)".into());
    }
    let role: Option<String> = sqlx::query_scalar("SELECT role FROM citizens WHERE id = $1")
        .bind(citizen_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| e.to_string())?;
    match role.as_deref() {
        Some("Candidate") => {}
        Some("Citizen") => return Err("Гражданство уже даровано".into()),
        _ => return Err("Полезность проверяется у Кандидата".into()),
    }

    // Record the verified usefulness on the application.
    sqlx::query(
        "UPDATE citizenship_applications \
         SET status = 'Verified', fulfilled_at = NOW(), fulfilled_by = 'aiya', \
             usefulness_type = $1, usefulness_ref = $2, usefulness_verified_at = NOW() \
         WHERE citizen_id = $3",
    )
    .bind(usefulness_type)
    .bind(usefulness_ref)
    .bind(citizen_id)
    .execute(&state.db)
    .await
    .map_err(|e| e.to_string())?;

    // Usefulness confirmed → grant citizenship (no passport).
    sqlx::query(
        "UPDATE citizens SET role = 'Citizen', status = 'active', candidate_type = NULL, target_role = NULL \
         WHERE id = $1",
    )
    .bind(citizen_id)
    .execute(&state.db)
    .await
    .map_err(|e| e.to_string())?;

    let now = chrono::Utc::now().timestamp();
    let event_id = format!("citizen_role_{}_{}", citizen_id, now);
    let _ = crate::chain_events::emit_signed_event(
        state,
        "CitizenUpdated",
        "aiya",
        "Даровано гражданство за полезность",
        &format!("Айя увидела полезность ({usefulness_type}) и даровала гражданство"),
        Some(&event_id),
        json!({
            "citizen_id": citizen_id,
            "role": "Citizen",
            "status": "active",
            "usefulness_type": usefulness_type,
            "usefulness_ref": usefulness_ref,
        }),
    )
    .await;

    let _ = crate::aiya_brain::record_experience(
        state,
        "grant_citizenship",
        Some("youtube"),
        None,
        Some(usefulness_ref),
        "citizenship_granted_for_usefulness",
    )
    .await;

    Ok(json!({
        "citizen_id": citizen_id,
        "role": "Citizen",
        "passport_issued": false,
        "usefulness_type": usefulness_type,
        "message": "Айя увидела полезность: гражданство даровано. Паспорт — после верификации личности.",
    }))
}

/// Aiya SEES usefulness: match YouTube comment authors to Candidates and grant
/// citizenship for a comment promoting Quazar. Returns the number granted.
pub async fn detect_usefulness_from_comments(
    state: &Arc<AppState>,
    comments: &[serde_json::Value],
) -> usize {
    let candidates: Vec<(String, String)> =
        sqlx::query_as("SELECT id, name FROM citizens WHERE role = 'Candidate'")
            .fetch_all(&state.db)
            .await
            .unwrap_or_default();
    let mut granted = 0;
    for c in comments {
        let author = c["author"].as_str().unwrap_or("").trim().to_lowercase();
        let comment_id = c["commentId"].as_str().unwrap_or("").trim();
        if author.is_empty() || comment_id.is_empty() {
            continue;
        }
        for (id, name) in &candidates {
            if author == name.to_lowercase()
                && verify_usefulness(state, id, "youtube_comment", comment_id).await.is_ok()
            {
                granted += 1;
            }
        }
    }
    granted
}

/// Fetch channel comments from the svyaznoy contour (read-only).
pub async fn fetch_comments() -> Vec<serde_json::Value> {
    let agent = std::env::var("QUAZAR_SVYAZNOY_AGENT")
        .or_else(|_| std::env::var("QUAZAR_YOUTUBE_AGENT"))
        .unwrap_or_else(|_| "algonism-svyaznoy".to_string());
    let Ok(out) = tokio::process::Command::new(agent).arg("--cmd").arg("comments").output().await
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let v: serde_json::Value = match serde_json::from_slice(&out.stdout) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    v["comments"].as_array().cloned().unwrap_or_default()
}

/// Watcher hook: Aiya sees YouTube comments and grants citizenship for usefulness.
pub async fn process_youtube_usefulness(state: &Arc<AppState>) -> usize {
    let comments = fetch_comments().await;
    detect_usefulness_from_comments(state, &comments).await
}

#[derive(Deserialize)]
pub struct VerifyUsefulnessBody {
    pub usefulness_type: String,
    pub usefulness_ref: String,
}

/// POST /citizen/:id/verify-usefulness — Aiya verifies usefulness and grants citizenship.
pub async fn verify_usefulness_handler(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
    Json(body): Json<VerifyUsefulnessBody>,
) -> Result<Json<ApiResponse>, (StatusCode, Json<ApiResponse>)> {
    if !auth.is_admin() {
        return Err((StatusCode::FORBIDDEN, Json(ApiResponse::error("Проверка полезности — Айя/Основатель"))));
    }
    verify_usefulness(&state, &id, &body.usefulness_type, &body.usefulness_ref)
        .await
        .map(|v| Json(ApiResponse::success(v)))
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(ApiResponse::error(e))))
}

/// POST /applications/email/:id/process — Aiya processes an application into citizenship.
pub async fn process_email_application_handler(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> Result<Json<ApiResponse>, (StatusCode, Json<ApiResponse>)> {
    if !auth.is_admin() {
        return Err((StatusCode::FORBIDDEN, Json(ApiResponse::error("Обработка заявок — Айя/Основатель"))));
    }
    match process_email_application(&state, &id).await {
        Ok(v) => Ok(Json(ApiResponse::success(v))),
        Err(e) => Err((StatusCode::BAD_REQUEST, Json(ApiResponse::error(e)))),
    }
}

/// GET /applications/email — Aiya/Founder lists recognized email applications.
pub async fn list_email_applications(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Json<ApiResponse>, (StatusCode, Json<ApiResponse>)> {
    if !auth.is_admin() {
        return Err((StatusCode::FORBIDDEN, Json(ApiResponse::error("Заявки из почты — Айя/Основатель"))));
    }
    let rows: Vec<(String, String, String, String, String)> = sqlx::query_as(
        "SELECT id, from_email, name, reason, status FROM email_applications \
         ORDER BY created_at DESC LIMIT 200",
    )
    .fetch_all(&state.db)
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(ApiResponse::error(e.to_string()))))?;
    let out: Vec<_> = rows
        .into_iter()
        .map(|(id, email, name, reason, status)| {
            json!({"id": id, "email": email, "name": name, "reason": reason, "status": status})
        })
        .collect();
    Ok(Json(ApiResponse::success(out)))
}

#[derive(Deserialize)]
pub struct ParseEmailBody {
    pub subject: String,
    pub body: String,
    #[serde(default)]
    pub from: String,
}

/// POST /applications/email/parse — parse a mail; if application, queue it.
pub async fn parse_email_handler(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Json(req): Json<ParseEmailBody>,
) -> Result<Json<ApiResponse>, (StatusCode, Json<ApiResponse>)> {
    if !auth.is_admin() {
        return Err((StatusCode::FORBIDDEN, Json(ApiResponse::error("Распознавание заявок — Айя/Основатель"))));
    }
    match parse_application(&req.subject, &req.body, &req.from) {
        Some(data) => {
            let id = intake_application(&state, &data, &req.subject)
                .await
                .map_err(|e| (StatusCode::BAD_REQUEST, Json(ApiResponse::error(e))))?;
            Ok(Json(ApiResponse::success(json!({
                "is_application": true,
                "application_id": id,
                "name": data.name,
                "email": data.email,
                "reason": data.reason,
            }))))
        }
        None => Ok(Json(ApiResponse::success(json!({ "is_application": false })))),
    }
}