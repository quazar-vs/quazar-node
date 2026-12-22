use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::{
    extract::{ConnectInfo, Extension, Path, State},
    http::StatusCode,
    http::HeaderMap,
    response::IntoResponse,
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use sha2::{Digest, Sha256};

use crate::applications::{recaptcha_required, verify_recaptcha_with_ip};
use crate::auth::{AuthContext, Role};
use crate::block_producer;
use crate::blockchain::{
    build_citizen_added_event, build_signed_citizen_role_event, signed_pending_event_public,
};
use crate::citizenship_application::{
    emit_citizen_application_rejected, emit_citizen_requested, lookup_citizenship_app_status,
    reject_message_for_status, CitizenshipAppChainStatus,
};
use crate::client_ip;
use crate::email::{
    notify_email, send_citizenship_application, send_citizenship_confirmation,
    send_citizenship_rejection, SmtpConfig,
};
use crate::gossip;
use crate::models::Event;
use crate::pending;
use crate::register_verify::{
    clear_recent_email_verification, citizen_use_app_forbidden, consume_verification_code,
    email_belongs_to_citizen, issue_verification_code, is_valid_email, normalize_email,
    peek_recent_email_verification, take_recent_email_verification,
};
use crate::response::{self, ApiResponse};
use crate::validator::{normalize_and_validate_citizen_name, EventValidator};
use crate::AppState;

static SUBMIT_RATE: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();

fn allow_submit(ip: &str) -> bool {
    let mutex = SUBMIT_RATE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = mutex.lock().expect("submit rate mutex");

    let now = Instant::now();
    let max_age = Duration::from_secs(120);
    map.retain(|_, t| now.duration_since(*t) < max_age);

    let min_interval = Duration::from_secs(60);
    if let Some(last) = map.get(ip) {
        if now.duration_since(*last) < min_interval {
            return false;
        }
    }

    map.insert(ip.to_string(), now);
    true
}

fn sha256_hex(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    format!("{:x}", hasher.finalize())
}

pub(crate) fn generate_temp_public_key_hex() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

async fn submit_pending_event(
    state: Arc<AppState>,
    event: Event,
) -> Result<(), (StatusCode, Json<ApiResponse>)> {
    if let Err(e) = EventValidator::validate_event(&event, &state.db).await {
        return Err((StatusCode::BAD_REQUEST, Json(ApiResponse::error(e.message()))));
    }

    match pending::insert(&state.db, &event).await {
        Ok(pending::PendingInsertResult::Inserted) => {}
        Ok(pending::PendingInsertResult::AlreadyExists) => return Ok(()),
        Err(e) => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiResponse::error(format!("Не удалось добавить событие: {e}"))),
            ));
        }
    }

    let state_gossip = state.clone();
    let event_gossip = event.clone();
    tokio::spawn(async move {
        gossip::push_pending_to_peers(&state_gossip, &event_gossip).await;
    });

    let state_clone = state.clone();
    tokio::spawn(async move {
        block_producer::try_create_block(state_clone).await;
    });

    Ok(())
}

fn validate_login(login: &str) -> Result<String, &'static str> {
    normalize_and_validate_citizen_name(login)
}

fn validate_non_empty_len(value: &str, field: &'static str, max: usize) -> Result<String, String> {
    let s = value.trim().to_string();
    if s.is_empty() {
        return Err(format!("{field} обязателен"));
    }
    if s.len() > max {
        return Err(format!("{field} слишком длинное (макс. {max} символов)"));
    }
    Ok(s)
}

#[derive(Debug, Deserialize)]
pub struct SubmitApplicationRequest {
    pub login: String,
    pub full_name: String,
    pub passport_data: String,
    pub email: String,
    pub reason: String,
    /// Google reCAPTCHA v2/v3 response token.
    #[serde(default)]
    pub captcha_token: Option<String>,
    /// Client hint: email was already confirmed via `/auth/register/verify-code`
    /// (sessionStorage `quazar_email_verified`). Server only auto-confirms when a
    /// matching recent verify-code consume exists in memory.
    #[serde(default)]
    pub email_already_verified: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct SubmitApplicationResponse {
    pub id: String,
    pub status: String,
    pub message: String,
}

#[derive(Debug, Deserialize)]
pub struct VerifyApplicationRequest {
    pub id: String,
    pub code: String,
}

#[derive(Debug, Serialize)]
pub struct VerifyApplicationResponse {
    pub id: String,
    pub status: String,
    pub message: String,
}

#[derive(Debug, Serialize)]
pub struct ApplicationStatusResponse {
    pub id: String,
    pub login: String,
    pub full_name: String,
    pub status: String,
    pub citizen_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub confirmed_at: Option<DateTime<Utc>>,
    pub review_note: Option<String>,
    pub reviewed_by: Option<String>,
    pub reviewed_at: Option<DateTime<Utc>>,
    pub reason: Option<String>,
    pub fulfilled_at: Option<DateTime<Utc>>,
    pub fulfillment_note: Option<String>,
    pub fulfillment_url: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ReviewApplicationRequest {
    pub note: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct FulfillApplicationRequest {
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub email_already_verified: Option<bool>,
    #[serde(default)]
    pub evidence: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct MyApplicationsRequest {
    pub email: String,
    /// Must be true; server still requires a live register-verify mark (peek, not take).
    #[serde(default)]
    pub email_already_verified: Option<bool>,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct MyApplicationSummary {
    pub id: String,
    pub status: String,
    pub login: Option<String>,
    pub created_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fulfilled_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fulfillment_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fulfillment_url: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct MyApplicationsResponse {
    pub citizenship: Option<MyApplicationSummary>,
    pub mayor: Option<MyApplicationSummary>,
    /// True when this email already belongs to a real citizen (portal chat OK; apply blocked).
    #[serde(default)]
    pub is_citizen: bool,
}

const ARTICLE19_NOTIFY: &str = "algonizmail@gmail.com";

fn article19_notify_recipients() -> Vec<String> {
    let mut out = Vec::new();
    if let Some(n) = notify_email() {
        if !n.is_empty() {
            out.push(n);
        }
    }
    if !out
        .iter()
        .any(|e| e.eq_ignore_ascii_case(ARTICLE19_NOTIFY))
    {
        out.push(ARTICLE19_NOTIFY.to_string());
    }
    out
}

fn enrich_my_summary(
    id: String,
    status: String,
    login: Option<String>,
    created_at: DateTime<Utc>,
    row: Option<&crate::candidates::CandidateRow>,
) -> MyApplicationSummary {
    MyApplicationSummary {
        id,
        status,
        login,
        created_at,
        reason: row.map(|r| r.reason()).filter(|s| !s.is_empty()),
        fulfilled_at: row.and_then(|r| r.fulfilled_at),
        fulfillment_note: row
            .and_then(|r| r.fulfillment_note.clone())
            .filter(|s| !s.is_empty()),
        fulfillment_url: row
            .and_then(|r| r.fulfillment_url.clone())
            .filter(|s| !s.is_empty()),
    }
}

async fn load_candidate_row(
    state: &AppState,
    id: &str,
) -> Option<crate::candidates::CandidateRow> {
    let uuid = Uuid::parse_str(id).ok()?;
    crate::candidates::get_candidate(&state.db, uuid)
        .await
        .ok()
        .flatten()
}

fn truncate_chat(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max.saturating_sub('…'.len_utf8());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

async fn notify_article19_new_application(
    login: &str,
    full_name: &str,
    email: &str,
    reason: &str,
    application_id: &str,
) {
    let Some(smtp) = SmtpConfig::from_env() else {
        tracing::warn!("SMTP not configured — skipping citizenship application notification");
        return;
    };
    for to in article19_notify_recipients() {
        if let Err(e) = send_citizenship_application(
            &smtp,
            &to,
            full_name,
            email,
            reason,
            login,
            application_id,
        )
        .await
        {
            tracing::warn!(
                to = %to,
                error = %e,
                "failed to send citizenship application notification"
            );
        }
    }
}

async fn wake_aiya_article19(
    state: &Arc<AppState>,
    application_id: &str,
    email: &str,
    login: &str,
    content: &str,
) {
    let content = truncate_chat(content, crate::chat::MAX_MESSAGE_LEN);
    if let Err(e) = crate::candidate_chat::announce_candidate_notice(
        state,
        application_id,
        email,
        login,
        &content,
    )
    .await
    {
        tracing::warn!(
            application_id,
            error = %e,
            "failed to announce candidate notice to Aiya"
        );
    }
}

/// POST /api/my-applications — latest citizenship + legacy street-mayor apps for a verified email.
///
/// Requires `email_already_verified: true` and a live in-memory register-verify mark (peek).
/// Does not consume the mark, so a subsequent apply can still auto-confirm.
/// Citizens get `is_citizen: true` (session kept for portal chat; apply UI should not resubmit).
pub async fn my_applications(
    State(state): State<Arc<AppState>>,
    Json(req): Json<MyApplicationsRequest>,
) -> impl IntoResponse {
    let email = normalize_email(&req.email);
    if !is_valid_email(&email) {
        return response::bad_request("Введите корректный email-адрес");
    }

    let client_claims_verified = req.email_already_verified.unwrap_or(false);
    if !client_claims_verified || !peek_recent_email_verification(&email) {
        return response::forbidden(
            "Сначала подтвердите email через вход на сайте, затем повторите запрос",
        );
    }

    let is_citizen = match email_belongs_to_citizen(&state.db, &email).await {
        Ok(v) => v,
        Err(e) => {
            return response::internal_error(format!("Failed to check citizen email: {e}"));
        }
    };
    if is_citizen {
        return Json(ApiResponse::success(MyApplicationsResponse {
            citizenship: None,
            mayor: None,
            is_citizen: true,
        }))
        .into_response();
    }

    let citizenship = match crate::candidates::latest_by_email_kind(
        &state.db,
        &email,
        crate::candidates::KIND_CITIZENSHIP,
    )
    .await
    {
        Ok(Some((id, status, login, created_at))) => {
            let row = load_candidate_row(&state, &id).await;
            Some(enrich_my_summary(
                id,
                status,
                login,
                created_at,
                row.as_ref(),
            ))
        }
        Ok(None) => None,
        Err(e) => {
            return response::internal_error(format!("Failed to load citizenship application: {e}"));
        }
    };

    let mayor = match crate::candidates::latest_by_email_kind(
        &state.db,
        &email,
        crate::candidates::KIND_MAYOR,
    )
    .await
    {
        Ok(Some((id, status, login, created_at))) => {
            let row = load_candidate_row(&state, &id).await;
            Some(enrich_my_summary(
                id,
                status,
                login,
                created_at,
                row.as_ref(),
            ))
        }
        Ok(None) => None,
        Err(e) => {
            return response::internal_error(format!("Failed to load mayor application: {e}"));
        }
    };

    Json(ApiResponse::success(MyApplicationsResponse {
        citizenship,
        mayor,
        is_citizen: false,
    }))
    .into_response()
}

/// POST /api/application — submit citizenship application.
///
/// Public endpoint (no Authorization header).
pub async fn submit_application(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    connect: ConnectInfo<SocketAddr>,
    Json(req): Json<SubmitApplicationRequest>,
) -> impl IntoResponse {
    // Client-side attackers can still hammer the endpoint; keep a cheap per-IP throttle.
    let trusted = state.trusted_proxies.snapshot().await;
    let ip = client_ip::resolve_from_connect(&headers, Some(&connect), &trusted);
    if !allow_submit(&ip) {
        return response::too_many_requests(
            "Слишком часто. Подождите минуту и попробуйте снова.",
        );
    }

    if let Err(msg) = crate::auth::ensure_recaptcha_secret() {
        return response::service_unavailable(msg);
    }
    if recaptcha_required() {
        let token = req.captcha_token.as_deref().unwrap_or("");
        if let Err(msg) = verify_recaptcha_with_ip(token, Some(&ip)).await {
            return response::bad_request(msg);
        }
    }

    let login = match validate_login(&req.login) {
        Ok(v) => v,
        Err(msg) => return response::bad_request(msg),
    };

    let full_name = match validate_non_empty_len(&req.full_name, "ФИО", 200) {
        Ok(v) => v,
        Err(msg) => return response::bad_request(msg),
    };
    let passport_data = match validate_non_empty_len(&req.passport_data, "Данные паспорта", 2000) {
        Ok(v) => v,
        Err(msg) => return response::bad_request(msg),
    };
    let reason = match validate_non_empty_len(&req.reason, "Причина", 5000) {
        Ok(v) => v,
        Err(msg) => return response::bad_request(msg),
    };

    let email = normalize_email(&req.email);
    if !is_valid_email(&email) {
        return response::bad_request("Введите корректный email-адрес");
    }

    match lookup_citizenship_app_status(&state.db, Some(&email), Some(&login)).await {
        Ok(Some(status @ (CitizenshipAppChainStatus::Pending | CitizenshipAppChainStatus::Approved))) => {
            return response::forbidden(reject_message_for_status(status));
        }
        Ok(Some(CitizenshipAppChainStatus::Rejected) | None) => {}
        Err(e) => {
            tracing::error!(error = %e, "failed to lookup citizenship chain status");
            return response::internal_error("Не удалось проверить статус заявки в цепочке");
        }
    }

    // 1) Check email: no more than one application per calendar month.
    let email_month_exists: bool = sqlx::query_scalar(
        r#"
        SELECT EXISTS(
            SELECT 1 FROM candidates
            WHERE kind = 'citizenship'
              AND lower(email) = lower($1)
              AND created_at >= date_trunc('month', now())
              AND created_at <  (date_trunc('month', now()) + interval '1 month')
        )
        "#,
    )
    .bind(&email)
    .fetch_one(&state.db)
    .await
    .unwrap_or(false);

    if email_month_exists {
        return response::forbidden("На этот email уже есть заявка в текущем месяце");
    }

    // 2) Check login: free and citizen not in DB.
    let citizen_exists_by_login: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM citizens WHERE LOWER(name) = LOWER($1) LIMIT 1)",
    )
    .bind(&login)
    .fetch_one(&state.db)
    .await
    .unwrap_or(false);
    if citizen_exists_by_login {
        return response::bad_request("Гражданин с таким логином уже существует в системе");
    }

    let citizen_exists_by_email: bool = match email_belongs_to_citizen(&state.db, &email).await {
        Ok(v) => v,
        Err(e) => {
            return response::internal_error(format!("Failed to check citizen email: {e}"));
        }
    };
    if citizen_exists_by_email {
        clear_recent_email_verification(&email);
        return citizen_use_app_forbidden();
    }

    let app_login_exists: bool = sqlx::query_scalar(
        r#"
        SELECT EXISTS(
            SELECT 1 FROM candidates
            WHERE kind = 'citizenship'
              AND lower(COALESCE(payload->>'login', '')) = lower($1)
            LIMIT 1
        )
        "#,
    )
    .bind(&login)
    .fetch_one(&state.db)
    .await
    .unwrap_or(false);
    if app_login_exists {
        return response::bad_request("Логин уже используется в заявках");
    }

    // Prefer auto-confirm when the same email recently passed /auth/register/verify-code
    // (client also sends email_already_verified from sessionStorage).
    // If the client claims a live verified session but the mark expired — refuse (no fallback code).
    let client_claims_verified = req.email_already_verified.unwrap_or(false);
    let auto_confirm = if client_claims_verified {
        if !take_recent_email_verification(&email) {
            return response::forbidden(
                "Сначала подтвердите email через вход на сайте, затем повторите запрос",
            );
        }
        true
    } else {
        false
    };

    let (status, verification_code, confirmed_at, message) = if auto_confirm {
        (
            "confirmed",
            String::new(),
            Some(Utc::now()),
            "Заявка принята. Вы кандидат: выполните вклад.".to_string(),
        )
    } else {
        // Generate + send the verification code to applicant email (1st email).
        let code = match issue_verification_code(&email, &ip).await {
            Ok(c) => c,
            Err(msg) => return response::bad_request(msg),
        };
        (
            "pending",
            sha256_hex(&code),
            None,
            "Заявка принята. Проверьте email: пришёл код подтверждения.".to_string(),
        )
    };

    let id = Uuid::new_v4();

    if let Err(e) = emit_citizen_requested(
        &state,
        &id.to_string(),
        &email,
        &login,
        &reason,
        "portal",
    )
    .await
    {
        tracing::error!(
            application_id = %id,
            email = %email,
            error = %e,
            "failed to emit CitizenRequested"
        );
        return response::internal_error(
            "Не удалось зафиксировать заявку в цепочке. Попробуйте позже.",
        );
    }

    // Source of truth for portal UI: candidates; chain holds auditable status.
    if let Err(e) = crate::candidates::upsert_citizenship(
        &state.db,
        id,
        &email,
        &full_name,
        status,
        None,
        serde_json::json!({
            "login": login,
            "full_name": full_name,
            "passport_data": passport_data,
            "reason": reason,
            "verification_code": verification_code,
            "confirmed_at": confirmed_at,
            "external_email": email,
        }),
        None,
        None,
    )
    .await
    {
        if auto_confirm {
            crate::register_verify::mark_email_recently_verified(&email);
        }
        return response::internal_error(format!("Failed to save application: {e}"));
    }

    notify_article19_new_application(&login, &full_name, &email, &reason, &id.to_string()).await;
    if auto_confirm {
        if let Some(smtp) = SmtpConfig::from_env() {
            if let Err(e) = send_citizenship_confirmation(&smtp, &email, &id.to_string()).await {
                tracing::warn!(
                    email = %email,
                    application_id = %id,
                    error = %e,
                    "failed to send citizenship confirmation email"
                );
            }
        }
        let reason_short = truncate_chat(&reason, 800);
        wake_aiya_article19(
            &state,
            &id.to_string(),
            &email,
            &login,
            &format!(
                "Новая заявка на гражданство @{login} (ст. 19). Заявленный вклад: {reason_short}. Статус: кандидат. Гражданство после исполнения."
            ),
        )
        .await;
    }

    Json(ApiResponse::success(SubmitApplicationResponse {
        id: id.to_string(),
        status: status.to_string(),
        message,
    }))
    .into_response()
}

/// POST /api/application/verify — confirm email verification code.
pub async fn verify_application_code(
    State(state): State<Arc<AppState>>,
    Json(req): Json<VerifyApplicationRequest>,
) -> impl IntoResponse {
    let code = req.code.trim().to_string();
    if !code.chars().all(|c| c.is_ascii_digit()) || code.len() != 6 {
        return response::bad_request("Код должен состоять из 6 цифр");
    }

    let id = match Uuid::parse_str(&req.id) {
        Ok(v) => v,
        Err(_) => return response::bad_request("Некорректный id заявки"),
    };

    let row = match crate::candidates::get_candidate(&state.db, id).await {
        Ok(Some(r)) if r.kind == crate::candidates::KIND_CITIZENSHIP => r,
        Ok(Some(_)) => return response::not_found("Заявка не найдена"),
        Ok(None) => return response::not_found("Заявка не найдена"),
        Err(e) => return response::internal_error(format!("Failed to load application: {e}")),
    };

    let Some(email) = row.email.clone() else {
        return response::bad_request("У заявки нет email");
    };
    let stored_hash = row
        .payload
        .get("verification_code")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    if row.status != "pending" {
        return response::bad_request("Код больше не требуется для этой заявки");
    }

    let provided_hash = sha256_hex(&code);
    if provided_hash != stored_hash {
        return response::bad_request("Неверный код подтверждения");
    }

    // Validate TTL/rate-limit via in-memory code store (consume removes the code).
    if let Err(msg) = consume_verification_code(&email, &code) {
        return response::bad_request(msg);
    }

    if let Err(e) = crate::candidates::mark_status(
        &state.db,
        id,
        "confirmed",
        None,
        Some(serde_json::json!({
            "confirmed_at": Utc::now(),
            "verification_code": serde_json::Value::Null,
        })),
        None,
    )
    .await
    {
        return response::internal_error(format!("Failed to confirm application: {e}"));
    }

    if let Some(smtp) = SmtpConfig::from_env() {
        if let Err(e) = send_citizenship_confirmation(&smtp, &email, &id.to_string()).await {
            tracing::warn!(
                email = %email,
                application_id = %id,
                error = %e,
                "failed to send citizenship confirmation email"
            );
        }
    } else {
        tracing::warn!("SMTP not configured — skipping confirmation email");
    }

    let login = row.login();
    let reason_short = truncate_chat(&row.reason(), 800);
    wake_aiya_article19(
        &state,
        &id.to_string(),
        &email,
        &login,
        &format!(
            "Новая заявка на гражданство @{login} (ст. 19). Заявленный вклад: {reason_short}. Статус: кандидат. Гражданство после исполнения."
        ),
    )
    .await;

    Json(ApiResponse::success(VerifyApplicationResponse {
        id: id.to_string(),
        status: "confirmed".to_string(),
        message: "Email подтверждён. Вы кандидат: выполните вклад.".to_string(),
    }))
    .into_response()
}

/// GET /api/application/:id — show current status.
pub async fn get_application_status(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let id = match Uuid::parse_str(&id) {
        Ok(v) => v,
        Err(_) => return response::bad_request("Некорректный id заявки"),
    };

    match crate::candidates::get_candidate(&state.db, id).await {
        Ok(Some(row)) if row.kind == crate::candidates::KIND_CITIZENSHIP => {
            let login = row
                .payload
                .get("login")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let full_name = row
                .payload
                .get("full_name")
                .and_then(|v| v.as_str())
                .or(row.display_name.as_deref())
                .unwrap_or("")
                .to_string();
            let confirmed_at = row
                .payload
                .get("confirmed_at")
                .and_then(|v| v.as_str())
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.with_timezone(&Utc));
            let review_note = row
                .payload
                .get("review_note")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let reason = row.reason();
            let out = ApplicationStatusResponse {
                id: row.id,
                login,
                full_name,
                status: row.status,
                citizen_id: row.citizen_id,
                created_at: row.created_at,
                updated_at: row.updated_at,
                confirmed_at,
                review_note,
                reviewed_by: row.decided_by,
                reviewed_at: row.decided_at,
                reason: Some(reason).filter(|s| !s.is_empty()),
                fulfilled_at: row.fulfilled_at,
                fulfillment_note: row.fulfillment_note.filter(|s| !s.is_empty()),
                fulfillment_url: row.fulfillment_url.filter(|s| !s.is_empty()),
            };
            Json(ApiResponse::success(out)).into_response()
        }
        Ok(Some(_)) | Ok(None) => response::not_found("Application not found"),
        Err(e) => response::internal_error(format!("Failed to load application: {e}")),
    }
}

async fn update_application_review_status(
    state: Arc<AppState>,
    auth: AuthContext,
    id: String,
    next_status: &str,
    note: Option<String>,
) -> axum::response::Response {
    if auth.is_node || !auth.can_change_citizen_role() {
        return response::forbidden("Только Aiya или Founder могут менять статус заявки");
    }

    let id = match Uuid::parse_str(&id) {
        Ok(v) => v,
        Err(_) => return response::bad_request("Некорректный id заявки"),
    };

    let candidate = match crate::candidates::get_candidate(&state.db, id).await {
        Ok(Some(r)) if r.kind == crate::candidates::KIND_CITIZENSHIP => r,
        Ok(Some(_)) | Ok(None) => return response::not_found("Заявка не найдена"),
        Err(e) => return response::internal_error(format!("Failed to load application: {e}")),
    };
    let current_status = candidate.status.clone();

    match next_status {
        "approved" if current_status != "fulfilled" => {
            return response::bad_request(
                "Сначала кандидат должен выполнить заявленный вклад (ст. 19)",
            );
        }
        "rejected"
            if !matches!(
                current_status.as_str(),
                "pending" | "confirmed" | "awaiting_contribution" | "fulfilled"
            ) =>
        {
            return response::bad_request(
                "Отклонить можно только pending, confirmed, awaiting_contribution или fulfilled заявку",
            );
        }
        _ => {}
    }

    let note = note.map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    if next_status == "rejected" && note.is_none() {
        return response::bad_request("Для отклонения укажите причину");
    }
    let note_for_email = note.clone();

    if next_status == "approved" {
        let login = candidate
            .payload
            .get("login")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let email = candidate.email.clone().unwrap_or_default();

        if login.is_empty() {
            return response::bad_request("В заявке отсутствует логин");
        }
        if email.is_empty() {
            return response::bad_request("В заявке отсутствует email");
        }

        let citizen_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM citizens WHERE LOWER(name) = LOWER($1) LIMIT 1)",
        )
        .bind(&login)
        .fetch_one(&state.db)
        .await
        .unwrap_or(false);
        if citizen_exists {
            return response::bad_request("Гражданин с таким логином уже существует");
        }

        let citizen_id = Uuid::new_v4().to_string();
        let public_key = generate_temp_public_key_hex();
        let now = Utc::now();
        let now_ts = now.timestamp();

        let mut tx: Transaction<'_, Postgres> = match state.db.begin().await {
            Ok(tx) => tx,
            Err(e) => return response::internal_error(format!("Failed to begin transaction: {e}")),
        };

        let tx_result = async {
            sqlx::query(
                r#"
                INSERT INTO citizens
                    (id, name, public_key, status, role, created_at, passport_issued, is_digital, email, email_verified)
                VALUES
                    ($1, $2, $3, $4, $5, $6, FALSE, FALSE, $7, TRUE)
                "#,
            )
            .bind(&citizen_id)
            .bind(&login)
            .bind(&public_key)
            .bind("active")
            .bind(Role::Citizen.as_str())
            .bind(now_ts)
            .bind(&email)
            .execute(&mut *tx)
            .await?;

            crate::candidates::mark_status_tx(
                &mut tx,
                id,
                "approved",
                Some(&auth.citizen_name),
                Some(serde_json::json!({
                    "review_note": note,
                    "reviewed_by": auth.citizen_name,
                    "reviewed_at": now,
                })),
                Some(&citizen_id),
            )
            .await?;

            Ok::<(), sqlx::Error>(())
        }
        .await;

        if let Err(e) = tx_result {
            let _ = tx.rollback().await;
            return response::internal_error(format!("Failed to approve application: {e}"));
        }

        if let Err(e) = tx.commit().await {
            return response::internal_error(format!("Failed to commit application approval: {e}"));
        }

        // The quasi balance appears only with citizenship.
        if let Err(e) = crate::reward_svod::open_balance_on_citizenship(&state.db, &citizen_id).await {
            tracing::warn!(citizen_id = %citizen_id, error = %e, "balance opening on citizenship failed");
        }

        let mut citizen_added = build_citizen_added_event(
            &format!("citizen_add_{}", citizen_id),
            &citizen_id,
            &login,
            &public_key,
            "Quazar Portal",
            Role::Citizen.as_str(),
            &auth.citizen_name,
            now_ts,
        );
        if let Some(obj) = citizen_added.data.as_object_mut() {
            obj.insert(
                "application_id".to_string(),
                serde_json::json!(id.to_string()),
            );
            obj.insert("email".to_string(), serde_json::json!(email));
        }
        let citizen_added_event = signed_pending_event_public(citizen_added);
        let _ = submit_pending_event(state.clone(), citizen_added_event).await;

        let role_event = build_signed_citizen_role_event(
            &format!("citizen_role_{}_{}", citizen_id, now_ts),
            &citizen_id,
            &login,
            Role::Citizen.as_str(),
            &auth.citizen_name,
            now_ts,
        );
        let _ = submit_pending_event(state.clone(), role_event).await;

        return Json(ApiResponse::success(serde_json::json!({
            "id": id.to_string(),
            "status": "approved",
            "citizen_id": citizen_id,
            "message": "Заявка одобрена: гражданство даровано. Паспорт и API-ключ выдаются после верификации личности верифицированным гражданином (POST /citizen/:id/verify, затем /citizen/:id/passport)."
        })))
        .into_response();
    }

    let target_email = if next_status == "rejected" {
        candidate.email.clone()
    } else {
        None
    };

    match crate::candidates::mark_status(
        &state.db,
        id,
        next_status,
        Some(&auth.citizen_name),
        Some(serde_json::json!({
            "review_note": note,
            "reviewed_by": auth.citizen_name,
        })),
        None,
    )
    .await
    {
        Ok(_) => {
            if next_status == "rejected" {
                let login = candidate
                    .payload
                    .get("login")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let reject_email = target_email.clone().unwrap_or_default();
                let reject_reason = note_for_email.clone().unwrap_or_default();
                if !reject_email.is_empty() && !reject_reason.is_empty() {
                    if let Err(e) = emit_citizen_application_rejected(
                        &state,
                        &id.to_string(),
                        &reject_email,
                        if login.is_empty() { None } else { Some(login) },
                        &reject_reason,
                        &auth.citizen_name,
                    )
                    .await
                    {
                        tracing::warn!(
                            application_id = %id,
                            error = %e,
                            "failed to emit CitizenApplicationRejected"
                        );
                    }
                }
                if let (Some(email), Some(reason), Some(smtp)) =
                    (target_email, note_for_email, SmtpConfig::from_env())
                {
                    if let Err(e) = send_citizenship_rejection(&smtp, &email, &reason).await {
                        tracing::warn!(email = %email, error = %e, "failed to send citizenship rejection email");
                    }
                }
            }

            Json(ApiResponse::success(serde_json::json!({
                "id": id.to_string(),
                "status": next_status,
                "message": match next_status {
                    "approved" => "Заявка одобрена",
                    "rejected" => "Заявка отклонена",
                    _ => "Статус обновлён",
                }
            })))
            .into_response()
        }
        Err(e) => response::internal_error(format!("Failed to update application: {e}")),
    }
}

/// POST /api/application/:id/fulfill — candidate marks declared contribution done (ст. 19).
/// Email session matches `/api/my-applications` (peek, not take).
pub async fn fulfill_application(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<FulfillApplicationRequest>,
) -> impl IntoResponse {
    let email = normalize_email(&req.email);
    if !is_valid_email(&email) {
        return response::bad_request("Введите корректный email-адрес");
    }

    let client_claims_verified = req.email_already_verified.unwrap_or(false);
    if !client_claims_verified || !peek_recent_email_verification(&email) {
        return response::forbidden(
            "Сначала подтвердите email через вход на сайте, затем повторите запрос",
        );
    }

    let evidence = req
        .evidence
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    if evidence.is_empty() {
        return response::bad_request("Укажите evidence — описание исполнения вклада");
    }
    if evidence.len() > 5000 {
        return response::bad_request("evidence слишком длинное (макс. 5000 символов)");
    }
    let url = req
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    if let Some(u) = url.as_deref() {
        if u.len() > 2000 {
            return response::bad_request("url слишком длинный (макс. 2000 символов)");
        }
    }

    let id = match Uuid::parse_str(&id) {
        Ok(v) => v,
        Err(_) => return response::bad_request("Некорректный id заявки"),
    };

    let row = match crate::candidates::get_candidate(&state.db, id).await {
        Ok(Some(r)) if r.kind == crate::candidates::KIND_CITIZENSHIP => r,
        Ok(Some(_)) | Ok(None) => return response::not_found("Заявка не найдена"),
        Err(e) => return response::internal_error(format!("Failed to load application: {e}")),
    };

    let app_email = row.email.clone().unwrap_or_default();
    if !app_email.eq_ignore_ascii_case(&email) {
        return response::forbidden("Email не совпадает с заявкой");
    }

    match row.status.as_str() {
        "pending" | "confirmed" | "awaiting_contribution" | "fulfilled" => {}
        _ => {
            return response::bad_request(
                "Исполнение можно отметить только для активной заявки кандидата",
            );
        }
    }

    if let Err(e) =
        crate::candidates::mark_fulfillment(&state.db, id, &evidence, url.as_deref()).await
    {
        return response::internal_error(format!("Failed to record fulfillment: {e}"));
    }

    let login = row.login();
    let url_part = url.as_deref().unwrap_or("");
    let chat = format!("Кандидат @{login} отметил исполнение: {evidence} {url_part}");
    wake_aiya_article19(&state, &id.to_string(), &email, &login, &chat).await;

    Json(ApiResponse::success(serde_json::json!({
        "status": "fulfilled",
        "message": "Исполнение отмечено. Айя проверяет вклад."
    })))
    .into_response()
}

pub async fn approve_application(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
    Json(req): Json<ReviewApplicationRequest>,
) -> impl IntoResponse {
    update_application_review_status(state, auth, id, "approved", req.note).await
}

pub async fn reject_application(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Path(id): Path<String>,
    Json(req): Json<ReviewApplicationRequest>,
) -> impl IntoResponse {
    update_application_review_status(state, auth, id, "rejected", req.note).await
}

