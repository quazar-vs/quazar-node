//! Email application intake: Aiya recognizes citizenship applications arriving by mail.
//!
//! The svyaznoy contour (Python) fetches raw mail; the brain (Rust) parses and
//! classifies it (DNA law: recognition is a brain skill). A recognized application
//! is queued in `email_applications` for the citizenship flow; other mail is answered
//! as a question by the brain.

use axum::{
    extract::{Extension, Json as ReqJson, Path, State},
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

    // Usefulness = Svod reward OR a useful YouTube comment / reply to Aiya (ст. 18–19).
    let ledger: Option<(String, Option<String>, i64)> = sqlx::query_as(
        "SELECT action, ref_id, amount FROM svod_ledger \
         WHERE citizen_id = $1 AND amount > 0 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(citizen_id)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| e.to_string())?;

    let (action, usefulness_ref, amount, source): (String, String, i64, &'static str) =
        if let Some((action, ref_id, amount)) = ledger {
            (
                action,
                ref_id.unwrap_or_default(),
                amount,
                "svod",
            )
        } else {
            let yt: Option<(String, String, bool)> = sqlx::query_as(
                "SELECT comment_id, kind, reply_to_aiya FROM youtube_usefulness_events \
                 WHERE citizen_id = $1 AND useful = TRUE \
                 ORDER BY seen_at DESC LIMIT 1",
            )
            .bind(citizen_id)
            .fetch_optional(&state.db)
            .await
            .map_err(|e| e.to_string())?;
            let Some((comment_id, kind, reply_to_aiya)) = yt else {
                return Err(
                    "Нет полезности: ни награды по Своду, ни полезного комментария/ответа Айе на YouTube"
                        .into(),
                );
            };
            let action = if reply_to_aiya {
                "youtube_reply_aiya".to_string()
            } else {
                format!("youtube_{kind}")
            };
            (action, comment_id, 0, "youtube")
        };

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
        "Даровано гражданство за полезность",
        &format!("Айя увидела полезность ({source}: {action}, +{amount} квази) и даровала гражданство"),
        Some(&event_id),
        json!({
            "citizen_id": citizen_id,
            "role": "Citizen",
            "status": "active",
            "usefulness_type": action,
            "usefulness_ref": usefulness_ref,
            "usefulness_source": source,
            "quasi_awarded": amount,
            "balance_opened": balance,
        }),
    )
    .await;

    let _ = crate::aiya_brain::record_experience(
        state,
        "grant_citizenship",
        Some(source),
        None,
        Some(&usefulness_ref),
        "citizenship_granted_for_usefulness",
    )
    .await;

    let email: Option<String> = sqlx::query_scalar::<_, Option<String>>(
        "SELECT email FROM citizens WHERE id = $1",
    )
    .bind(citizen_id)
    .fetch_one(&state.db)
    .await
    .ok()
    .flatten();
    if let Err(e) = crate::candidates::sync_portal_after_usefulness_grant(
        &state.db,
        citizen_id,
        email.as_deref(),
    )
    .await
    {
        tracing::warn!(
            citizen_id = %citizen_id,
            error = %e,
            "portal candidate sync after usefulness grant failed"
        );
    }

    Ok(json!({
        "citizen_id": citizen_id,
        "role": "Citizen",
        "passport_issued": false,
        "usefulness_type": action,
        "usefulness_ref": usefulness_ref,
        "quasi_awarded": amount,
        "balance": balance,
        "source": source,
        "message": "Айя увидела полезность: гражданство даровано, баланс квази открыт. Паспорт — после верификации личности.",
    }))
}

fn svyaznoy_bin() -> String {
    std::env::var("QUAZAR_SVYAZNOY_AGENT")
        .or_else(|_| std::env::var("QUAZAR_YOUTUBE_AGENT"))
        .unwrap_or_else(|_| "algonism-svyaznoy".to_string())
}

async fn resolve_youtube_handle(handle: &str) -> Result<(String, String), String> {
    let out = tokio::process::Command::new(svyaznoy_bin())
        .arg("--cmd")
        .arg("resolve-handle")
        .arg("--handle")
        .arg(handle)
        .output()
        .await
        .map_err(|e| format!("связной: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("связной resolve-handle: {err}"));
    }
    let v: serde_json::Value =
        serde_json::from_slice(&out.stdout).map_err(|e| format!("JSON связного: {e}"))?;
    let data = v.get("data").cloned().unwrap_or(v);
    if data["ok"] == false {
        return Err(
            data["error"]
                .as_str()
                .unwrap_or("канал YouTube не найден")
                .to_string(),
        );
    }
    let id = data["id"].as_str().unwrap_or("").trim().to_string();
    if id.is_empty() {
        return Err("канал YouTube не найден".into());
    }
    let title = data["title"].as_str().unwrap_or("").to_string();
    Ok((id, title))
}

#[derive(Deserialize)]
pub struct BindYoutubeBody {
    pub handle: Option<String>,
    pub channel_id: Option<String>,
}

/// Bind Candidate YouTube identity (UC… or @handle) so Aiya can match comments.
pub async fn bind_youtube_channel(
    state: &Arc<AppState>,
    citizen_id: &str,
    body: &BindYoutubeBody,
) -> Result<serde_json::Value, String> {
    let role: Option<String> = sqlx::query_scalar("SELECT role FROM citizens WHERE id = $1")
        .bind(citizen_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| e.to_string())?;
    match role.as_deref() {
        Some("Candidate") | Some("Citizen") => {}
        Some(_) => return Err("YouTube привязывается кандидату или гражданину".into()),
        None => return Err("Гражданин не найден".into()),
    }

    let mut channel_id = body
        .channel_id
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_string();
    let mut handle = body.handle.as_deref().unwrap_or("").trim().to_string();
    if channel_id.is_empty() && handle.is_empty() {
        return Err("Укажите @handle или channel_id (UC…)".into());
    }
    if channel_id.is_empty() {
        if handle.starts_with("UC") && handle.len() >= 24 {
            channel_id = handle.clone();
        } else {
            let (id, title) = resolve_youtube_handle(&handle).await?;
            channel_id = id;
            if handle.is_empty() {
                handle = title;
            }
        }
    }
    if handle.starts_with('@') {
        handle = handle.trim_start_matches('@').to_string();
    }

    sqlx::query(
        "UPDATE citizens SET youtube_channel_id = $1, youtube_handle = NULLIF($2, '') WHERE id = $3",
    )
    .bind(&channel_id)
    .bind(&handle)
    .bind(citizen_id)
    .execute(&state.db)
    .await
    .map_err(|e| e.to_string())?;

    Ok(json!({
        "citizen_id": citizen_id,
        "youtube_channel_id": channel_id,
        "youtube_handle": handle,
        "message": "YouTube привязан. Полезный комментарий или ответ Айе на канале Quazar_Aya — путь к гражданству.",
    }))
}

pub async fn bind_youtube_handler(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
    ReqJson(body): ReqJson<BindYoutubeBody>,
) -> Result<Json<ApiResponse>, (StatusCode, Json<ApiResponse>)> {
    let self_bind = auth.citizen_id.as_deref() == Some(id.as_str());
    if !auth.is_admin() && !self_bind {
        return Err((
            StatusCode::FORBIDDEN,
            Json(ApiResponse::error("Привязка YouTube — себе или Айе")),
        ));
    }
    bind_youtube_channel(&state, &id, &body)
        .await
        .map(|v| Json(ApiResponse::success(v)))
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(ApiResponse::error(e))))
}

async fn match_candidate_for_comment(
    state: &Arc<AppState>,
    author_channel_id: &str,
    text: &str,
) -> Option<String> {
    if let Some(id) = crate::market::match_citizen_by_claim_token(&state.db, text).await {
        return Some(id);
    }
    if let Some(id) = sqlx::query_scalar::<_, String>(
        "SELECT id FROM citizens WHERE role = 'Candidate' AND youtube_channel_id = $1 LIMIT 1",
    )
    .bind(author_channel_id)
    .fetch_optional(&state.db)
    .await
    .ok()
    .flatten()
    {
        return Some(id);
    }
    let rows: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT id, email FROM citizens WHERE role = 'Candidate'",
    )
    .fetch_all(&state.db)
    .await
    .unwrap_or_default();
    let low = text.to_lowercase();
    for (id, email) in rows {
        if low.contains(&id.to_lowercase()) {
            return Some(id);
        }
        if let Some(em) = email {
            let e = em.trim().to_lowercase();
            if e.len() >= 6 && low.contains(&e) {
                return Some(id);
            }
        }
    }
    None
}

/// Pull usefulness scan from svyaznoy, attach to candidates, grant citizenship.
pub async fn process_youtube_usefulness(state: &Arc<AppState>) -> usize {
    let out = match tokio::process::Command::new(svyaznoy_bin())
        .arg("--cmd")
        .arg("usefulness")
        .output()
        .await
    {
        Ok(o) if o.status.success() => o,
        _ => return 0,
    };
    let v: serde_json::Value = match serde_json::from_slice(&out.stdout) {
        Ok(v) => v,
        Err(_) => return 0,
    };
    let data = v.get("data").cloned().unwrap_or(v);
    let items = data["items"].as_array().cloned().unwrap_or_default();
    let mut matched = Vec::new();
    for item in items {
        let comment_id = item["commentId"].as_str().unwrap_or("").trim();
        let author = item["authorChannelId"].as_str().unwrap_or("").trim();
        let text = item["text"].as_str().unwrap_or("");
        if comment_id.is_empty() || author.is_empty() {
            continue;
        }
        let useful = item["useful"].as_bool().unwrap_or(false);
        let kind = item["kind"].as_str().unwrap_or("top");
        let reply_to_aiya = item["replyToAiya"].as_bool().unwrap_or(false);
        let citizen_id = match_candidate_for_comment(state, author, text).await;
        if let Some(ref cid) = citizen_id {
            if useful {
                if let Err(e) = crate::market::complete_claim_for_comment(
                    state,
                    cid,
                    comment_id,
                    text,
                    item["videoId"].as_str(),
                )
                .await
                {
                    tracing::warn!(
                        citizen_id = %cid,
                        comment_id = %comment_id,
                        error = %e,
                        "market claim complete failed"
                    );
                }
                matched.push(cid.clone());
            }
        }
        let published = item["publishedAt"]
            .as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.with_timezone(&chrono::Utc));
        let _ = sqlx::query(
            "INSERT INTO youtube_usefulness_events \
             (comment_id, author_channel_id, author_name, kind, video_id, text, useful, reason, \
              reply_to_aiya, citizen_id, published_at) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) \
             ON CONFLICT (comment_id) DO UPDATE SET \
               useful = EXCLUDED.useful, \
               reason = EXCLUDED.reason, \
               citizen_id = COALESCE(youtube_usefulness_events.citizen_id, EXCLUDED.citizen_id)",
        )
        .bind(comment_id)
        .bind(author)
        .bind(item["author"].as_str())
        .bind(kind)
        .bind(item["videoId"].as_str())
        .bind(text)
        .bind(useful)
        .bind(item["reason"].as_str())
        .bind(reply_to_aiya)
        .bind(citizen_id.as_deref())
        .bind(published)
        .execute(&state.db)
        .await;
    }
    matched.sort();
    matched.dedup();
    let mut granted = 0;
    for id in matched {
        if verify_usefulness(state, &id).await.is_ok() {
            granted += 1;
        }
    }
    granted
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