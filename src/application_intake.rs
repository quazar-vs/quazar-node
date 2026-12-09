//! Email application intake: Aiya recognizes citizenship applications arriving by mail.
//!
//! The svyaznoy contour (Python) fetches raw mail; the brain (Rust) parses and
//! classifies it (DNA law: recognition is a brain skill). A recognized application
//! is queued in `email_applications` for the citizenship flow; other mail is answered
//! as a question by the brain.

use axum::{
    extract::{Extension, State},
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