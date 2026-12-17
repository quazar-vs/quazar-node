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

/// Aiya skill: verify a Candidate's usefulness via the Svod. Usefulness IS a rewarded
/// Svod action (svod_ledger): the Candidate performed an action and earned quasi per the
/// Svod — that rewarded contribution is the proof of usefulness → citizenship (no passport).
pub async fn verify_usefulness(
    state: &Arc<AppState>,
    citizen_id: &str,
) -> Result<serde_json::Value, String> {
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

    // Usefulness = a rewarded Svod action (quasi earned per the Svod).
    let ledger: Option<(String, Option<String>, i64)> = sqlx::query_as(
        "SELECT action, ref_id, amount FROM svod_ledger \
         WHERE citizen_id = $1 AND amount > 0 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(citizen_id)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| e.to_string())?;
    let Some((action, ref_id, amount)) = ledger else {
        return Err("Нет полезности по Своду: нет награждённого действия (квази не получены)".into());
    };
    let usefulness_ref = ref_id.unwrap_or_default();

    // Record the verified usefulness on the application.
    sqlx::query(
        "UPDATE citizenship_applications \
         SET status = 'Verified', fulfilled_at = NOW(), fulfilled_by = 'aiya', \
             usefulness_type = $1, usefulness_ref = $2, usefulness_verified_at = NOW() \
         WHERE citizen_id = $3",
    )
    .bind(&action)
    .bind(&usefulness_ref)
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

    // The quasi balance appears only now: everything earned per the Svod as a
    // Candidate is credited upon citizenship. A failure here must not silently
    // leave a Citizen without a balance — it is logged loudly for repair.
    let balance = match crate::reward_svod::open_balance_on_citizenship(&state.db, citizen_id).await {
        Ok(b) => b,
        Err(e) => {
            tracing::error!(citizen_id = %citizen_id, error = %e, "balance opening on citizenship FAILED");
            0
        }
    };

    let now = chrono::Utc::now().timestamp();
    let event_id = format!("citizen_role_{}_{}", citizen_id, now);
    let _ = crate::chain_events::emit_signed_event(
        state,
        "CitizenUpdated",
        "aiya",
        "Даровано гражданство за полезность по Своду",
        &format!("Айя увидела полезность по Своду ({action}, +{amount} квази) и даровала гражданство"),
        Some(&event_id),
        json!({
            "citizen_id": citizen_id,
            "role": "Citizen",
            "status": "active",
            "usefulness_type": action,
            "usefulness_ref": usefulness_ref,
            "quasi_awarded": amount,
            "balance_opened": balance,
        }),
    )
    .await;

    let _ = crate::aiya_brain::record_experience(
        state,
        "grant_citizenship",
        Some("svod"),
        None,
        Some(&usefulness_ref),
        "citizenship_granted_for_usefulness",
    )
    .await;

    Ok(json!({
        "citizen_id": citizen_id,
        "role": "Citizen",
        "passport_issued": false,
        "usefulness_type": action,
        "usefulness_ref": usefulness_ref,
        "quasi_awarded": amount,
        "balance": balance,
        "message": "Айя увидела полезность по Своду: гражданство даровано, баланс квази открыт. Паспорт — после верификации личности.",
    }))
}

/// Aiya SEES usefulness via the Svod: every Candidate who earned quasi for a Svod
/// action (svod_ledger) has proven usefulness → citizenship. Returns the number granted.
pub async fn process_svod_usefulness(state: &Arc<AppState>) -> usize {
    let candidates: Vec<(String,)> =
        sqlx::query_as("SELECT id FROM citizens WHERE role = 'Candidate'")
            .fetch_all(&state.db)
            .await
            .unwrap_or_default();
    let mut granted = 0;
    for (id,) in candidates {
        if verify_usefulness(state, &id).await.is_ok() {
            granted += 1;
        }
    }
    granted
}

/// POST /citizen/:id/verify-usefulness — Aiya verifies usefulness via the Svod (rewarded
/// action) and grants citizenship. No body: usefulness is read from the svod_ledger.
pub async fn verify_usefulness_handler(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
) -> Result<Json<ApiResponse>, (StatusCode, Json<ApiResponse>)> {
    if !auth.is_admin() {
        return Err((StatusCode::FORBIDDEN, Json(ApiResponse::error("Проверка полезности — Айя/Основатель"))));
    }
    verify_usefulness(&state, &id)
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