//! Aiya's reply brain: recall → external brain → learn.
//!
//! Canon: Aiya answers from its knowledge base (learned answers). When it does not
//! know an answer, it uses an external brain — a citizen-contributed AI resource
//! (keys stored with the citizen, usable only while their passport is valid) — or
//! Cursor on the VPS (`RX_CURSOR_FALLBACK`) — and remembers the answer (learns).
//! Next time the same question is served from memory. Aiya is the single entity.

use axum::{
    extract::{Extension, State},
    http::StatusCode,
    response::Json,
};
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;
use std::sync::Arc;
use uuid::Uuid;

use crate::auth::AuthContext;
use crate::resources;
use crate::response::ApiResponse;
use crate::types::Role;
use crate::AppState;

type R = Result<Json<ApiResponse>, (StatusCode, Json<ApiResponse>)>;

fn bad(msg: impl Into<String>) -> (StatusCode, Json<ApiResponse>) {
    (StatusCode::BAD_REQUEST, Json(ApiResponse::error(msg)))
}

/// Normalize a question for knowledge lookup (case/whitespace insensitive).
pub fn normalize_question(q: &str) -> String {
    q.trim().to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Recall a learned answer; increments the hit counter. Returns (answer, source, resource_id).
pub async fn recall(pool: &PgPool, question: &str) -> Option<(String, String, Option<String>)> {
    let norm = normalize_question(question);
    let row: Option<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT answer, source, resource_id FROM aiya_knowledge WHERE question_norm = $1",
    )
    .bind(&norm)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    if row.is_some() {
        let _ = sqlx::query(
            "UPDATE aiya_knowledge SET hits = hits + 1, updated_at = NOW() WHERE question_norm = $1",
        )
        .bind(&norm)
        .execute(pool)
        .await;
    }
    row
}

/// Learn an answer. Memory = blockchain: emit a KnowledgeLearned event (source of
/// truth) and apply the DB projection immediately for fast recall.
pub async fn learn(
    state: &Arc<AppState>,
    question: &str,
    answer: &str,
    source: &str,
    resource_id: Option<&str>,
) -> Result<(), String> {
    let norm = normalize_question(question);
    let id = format!("know_{}", Uuid::new_v4());
    sqlx::query(
        "INSERT INTO aiya_knowledge (id, question_norm, question, answer, source, resource_id) \
         VALUES ($1, $2, $3, $4, $5, $6) \
         ON CONFLICT (question_norm) DO UPDATE \
         SET answer = EXCLUDED.answer, source = EXCLUDED.source, \
             resource_id = EXCLUDED.resource_id, updated_at = NOW()",
    )
    .bind(&id)
    .bind(&norm)
    .bind(question.trim())
    .bind(answer.trim())
    .bind(source)
    .bind(resource_id)
    .execute(&state.db)
    .await
    .map_err(|e| e.to_string())?;

    let event_id = format!("knowledge_{}", Uuid::new_v4());
    crate::chain_events::emit_signed_event(
        state,
        "KnowledgeLearned",
        "aiya",
        "Обучение Айи",
        &format!("Айя запомнила ответ: {}", question.trim()),
        Some(&event_id),
        json!({
            "question": question.trim(),
            "answer": answer.trim(),
            "source": source,
            "resource_id": resource_id,
        }),
    )
    .await?;
    Ok(())
}

/// Record an action outcome (experience). Memory = blockchain: ExperienceRecorded
/// event + DB projection. Aiya learns the results of external-service actions.
pub async fn record_experience(
    state: &Arc<AppState>,
    action: &str,
    resource_type: Option<&str>,
    resource_id: Option<&str>,
    input: Option<&str>,
    outcome: &str,
) -> Result<(), String> {
    let id = format!("exp_{}", Uuid::new_v4());
    sqlx::query(
        "INSERT INTO aiya_experience (id, action, resource_type, resource_id, input, outcome) \
         VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (id) DO NOTHING",
    )
    .bind(&id)
    .bind(action)
    .bind(resource_type)
    .bind(resource_id)
    .bind(input)
    .bind(outcome)
    .execute(&state.db)
    .await
    .map_err(|e| e.to_string())?;

    crate::chain_events::emit_signed_event(
        state,
        "ExperienceRecorded",
        "aiya",
        "Опыт Айи",
        &format!("Айя запомнила исход действия: {action}"),
        Some(&id),
        json!({
            "experience_id": id,
            "action": action,
            "resource_type": resource_type,
            "resource_id": resource_id,
            "input": input,
            "outcome": outcome,
        }),
    )
    .await?;
    Ok(())
}

/// Call an external AI provider with the citizen-contributed key.
async fn call_provider(resource_type: &str, key: &str, question: &str) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())?;
    let model = std::env::var("QUAZAR_AI_MODEL").unwrap_or_else(|_| "openai/gpt-4o-mini".into());
    let body = json!({
        "model": model,
        "messages": [{"role": "user", "content": question}],
        "stream": false,
    });
    let (url, auth) = match resource_type {
        "ai_openrouter" => (
            "https://openrouter.ai/api/v1/chat/completions".to_string(),
            format!("Bearer {key}"),
        ),
        "ai_ollama" => {
            let base = std::env::var("OLLAMA_URL").unwrap_or_else(|_| "http://localhost:11434".into());
            (format!("{base}/api/chat"), String::new())
        }
        other => return Err(format!("unsupported AI resource type: {other}")),
    };
    let mut req = client.post(&url).json(&body);
    if !auth.is_empty() {
        req = req.header("Authorization", auth);
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("external brain HTTP {}", resp.status()));
    }
    let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    // OpenAI/OpenRouter: choices[0].message.content; Ollama: message.content.
    let content = v["choices"][0]["message"]["content"]
        .as_str()
        .or_else(|| v["message"]["content"].as_str())
        .ok_or("external brain: empty response")?;
    Ok(content.to_string())
}

#[derive(Debug)]
pub struct AnswerOutcome {
    pub answer: String,
    pub source: String,
    pub resource_id: Option<String>,
}

/// Answer a question: recall from memory; else use an external brain and learn.
pub async fn answer(state: &Arc<AppState>, question: &str) -> Result<AnswerOutcome, String> {
    if let Some((answer, _src, rid)) = recall(&state.db, question).await {
        return Ok(AnswerOutcome { answer, source: "memory".into(), resource_id: rid });
    }
    let (rid, rtype, key) = resources::available_ai_resource(&state.db)
        .await
        .ok_or("нет доступного внешнего мозга (ресурс ИИ с действующим паспортом)")?;
    let answer = call_provider(&rtype, &key, question).await?;
    let _ = learn(state, question, &answer, "external", Some(&rid)).await;
    Ok(AnswerOutcome { answer, source: "external".into(), resource_id: Some(rid) })
}

// --- Handlers ---

#[derive(Deserialize)]
pub struct AnswerBody {
    pub question: String,
}

/// POST /aiya/answer — Aiya answers (memory → external brain → learn).
pub async fn answer_handler(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Json(body): Json<AnswerBody>,
) -> R {
    if auth.is_node || !auth.has_system_access() {
        return Err((StatusCode::FORBIDDEN, Json(ApiResponse::error("Недостаточно прав"))));
    }
    if body.question.trim().is_empty() {
        return Err(bad("question is required"));
    }
    match answer(&state, &body.question).await {
        Ok(out) => Ok(Json(ApiResponse::success(json!({
            "answer": out.answer,
            "source": out.source,
            "resource_id": out.resource_id,
        })))),
        Err(e) => Err(bad(e)),
    }
}

#[derive(Deserialize)]
pub struct LearnBody {
    pub question: String,
    pub answer: String,
    /// `manual` | `cursor` | `chat` — defaults to manual.
    #[serde(default)]
    pub source: Option<String>,
}

// --- Watcher wiring: answer pending comments and reply via svyaznoy ---

fn svyaznoy_agent() -> String {
    std::env::var("QUAZAR_SVYAZNOY_AGENT")
        .or_else(|_| std::env::var("QUAZAR_YOUTUBE_AGENT"))
        .unwrap_or_else(|_| "algonism-svyaznoy".to_string())
}

/// Fetch pending comment events from the svyaznoy contour (read-only).
pub async fn fetch_pending() -> Vec<serde_json::Value> {
    let out = tokio::process::Command::new(svyaznoy_agent())
        .arg("--cmd")
        .arg("pending")
        .output()
        .await;
    let Ok(out) = out else { return Vec::new() };
    if !out.status.success() {
        return Vec::new();
    }
    let v: serde_json::Value = match serde_json::from_slice(&out.stdout) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    v["pending"].as_array().cloned().unwrap_or_default()
}

/// Send a reply to a comment via the svyaznoy contour.
pub async fn send_reply(comment_id: &str, text: &str) -> bool {
    let out = tokio::process::Command::new(svyaznoy_agent())
        .arg("--cmd")
        .arg("reply")
        .arg("--parent")
        .arg(comment_id)
        .arg("--source-comment")
        .arg(comment_id)
        .arg("--text")
        .arg(text)
        .output()
        .await;
    matches!(out, Ok(o) if o.status.success())
}

/// Answer each pending item via the brain (memory → external brain → learn);
/// optionally dispatch the reply. Returns the number of items answered.
pub async fn answer_pending_items(
    state: &Arc<AppState>,
    items: &[serde_json::Value],
    auto_reply: bool,
) -> usize {
    let mut processed = 0;
    for item in items {
        let text = item["text"].as_str().unwrap_or("").trim();
        let cid = item["commentId"].as_str().unwrap_or("").trim();
        if text.is_empty() || cid.is_empty() {
            continue;
        }
        if let Ok(out) = answer(state, text).await {
            processed += 1;
            if auto_reply {
                let sent = send_reply(cid, &out.answer).await;
                if sent {
                    crate::chain_events::spawn_aiya_reaction(
                        state.clone(),
                        "youtube",
                        "reply",
                        out.answer.clone(),
                        serde_json::json!({ "comment_id": cid }),
                    );
                    let thread = item["authorChannelId"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(cid);
                    let author = item["author"].as_str().unwrap_or("зритель");
                    if let Err(e) = crate::chat::record_dialogue_turn(
                        state,
                        "youtube",
                        thread,
                        thread,
                        author,
                        text,
                    )
                    .await
                    {
                        tracing::warn!(error = %e, "youtube inbound dialogue not recorded");
                    }
                    if let Err(e) = crate::chat::record_dialogue_turn(
                        state,
                        "youtube",
                        thread,
                        crate::chat::SYSTEM_BOT_ID,
                        "Айя",
                        &out.answer,
                    )
                    .await
                    {
                        tracing::warn!(error = %e, "youtube reply dialogue not recorded");
                    }
                }
                // Learn the outcome of the external action (experience memory).
                let _ = record_experience(
                    state,
                    "reply_comment",
                    Some("youtube"),
                    None,
                    Some(text),
                    if sent { "reply_sent" } else { "reply_failed" },
                )
                .await;
            }
        }
    }
    processed
}

/// Watcher hook: process pending replies. Auto-reply is opt-in (QUAZAR_AUTO_REPLY=1);
/// otherwise answers are computed/learned but not dispatched (dry run).
pub async fn process_pending_replies(state: &Arc<AppState>) -> usize {
    let auto_reply = std::env::var("QUAZAR_AUTO_REPLY").map(|v| v == "1").unwrap_or(false);
    let items = fetch_pending().await;
    answer_pending_items(state, &items, auto_reply).await
}

// --- Mail auto-reply (policy-gated) ---

/// Extract an email address from a From header ("Name <a@b>" or "a@b").
pub fn extract_email_addr(from: &str) -> Option<String> {
    let from = from.trim();
    if let (Some(l), Some(r)) = (from.find('<'), from.find('>')) {
        if r > l + 1 {
            let addr = from[l + 1..r].trim();
            if addr.contains('@') {
                return Some(addr.to_string());
            }
        }
    }
    if from.contains('@') && !from.contains(' ') {
        return Some(from.to_string());
    }
    None
}

/// Fetch recent INBOX headers from the svyaznoy contour (read-only).
pub async fn fetch_mail_inbox() -> Vec<serde_json::Value> {
    let out = tokio::process::Command::new(svyaznoy_agent())
        .arg("--cmd")
        .arg("mail-inbox")
        .output()
        .await;
    let Ok(out) = out else { return Vec::new() };
    if !out.status.success() {
        return Vec::new();
    }
    let v: serde_json::Value = match serde_json::from_slice(&out.stdout) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    v["messages"].as_array().cloned().unwrap_or_default()
}

/// Answer each mail item via the brain; optionally send the reply via SMTP.
/// Returns the number of items answered.
pub async fn answer_mail_items(
    state: &Arc<AppState>,
    items: &[serde_json::Value],
    auto_send: bool,
) -> usize {
    let smtp = if auto_send { crate::email::SmtpConfig::from_env() } else { None };
    let mut processed = 0;
    for item in items {
        let subject = item["subject"].as_str().unwrap_or("").trim();
        let from = item["from"].as_str().unwrap_or("");
        let body = item["body"].as_str().unwrap_or("");
        let Some(addr) = extract_email_addr(from) else { continue };
        if subject.is_empty() {
            continue;
        }
        // Recognize an application first; otherwise treat the mail as a question.
        if let Some(data) = crate::application_intake::parse_application(subject, body, from) {
            if crate::application_intake::intake_application(state, &data, subject).await.is_ok() {
                processed += 1;
                let _ = record_experience(
                    state, "intake_application", Some("email"), None, Some(subject), "application_queued",
                )
                .await;
            }
            continue;
        }
        if let Ok(out) = answer(state, subject).await {
            processed += 1;
            if let Some(cfg) = &smtp {
                let sent = crate::email::send_plain_email_public(
                    cfg,
                    &addr,
                    &format!("Re: {subject}"),
                    out.answer.clone(),
                )
                .await
                .is_ok();
                if sent {
                    crate::chain_events::spawn_aiya_reaction(
                        state.clone(),
                        "email",
                        "reply",
                        out.answer.clone(),
                        serde_json::json!({ "target": addr, "subject": subject }),
                    );
                    let inbound = if body.trim().is_empty() {
                        format!("Тема: {subject}")
                    } else {
                        format!("Тема: {subject}\n{body}")
                    };
                    if let Err(e) = crate::chat::record_dialogue_turn(
                        state,
                        "email",
                        &addr,
                        &addr,
                        from,
                        &inbound,
                    )
                    .await
                    {
                        tracing::warn!(error = %e, "email inbound dialogue not recorded");
                    }
                    if let Err(e) = crate::chat::record_dialogue_turn(
                        state,
                        "email",
                        &addr,
                        crate::chat::SYSTEM_BOT_ID,
                        "Айя",
                        &out.answer,
                    )
                    .await
                    {
                        tracing::warn!(error = %e, "email reply dialogue not recorded");
                    }
                }
                let _ = record_experience(
                    state,
                    "reply_mail",
                    Some("email"),
                    None,
                    Some(subject),
                    if sent { "reply_sent" } else { "reply_failed" },
                )
                .await;
            }
        }
    }
    processed
}

/// Watcher hook: mail auto-reply, strictly policy-gated (QUAZAR_MAIL_AUTO_REPLY=1).
/// Canon: replies to external mail only after an explicit policy; default off.
pub async fn process_mail_replies(state: &Arc<AppState>) -> usize {
    let enabled = std::env::var("QUAZAR_MAIL_AUTO_REPLY").map(|v| v == "1").unwrap_or(false);
    if !enabled {
        return 0;
    }
    let items = fetch_mail_inbox().await;
    answer_mail_items(state, &items, true).await
}

/// POST /aiya/learn — Aiya/Founder manually teaches an answer.
pub async fn learn_handler(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Json(body): Json<LearnBody>,
) -> R {
    // Founder/Aiya teach; Agent (chat-direct = mouth of Aiya) may record Cursor answers.
    if auth.is_node || !(auth.is_admin() || matches!(auth.role, Role::Agent)) {
        return Err((StatusCode::FORBIDDEN, Json(ApiResponse::error("Учит Айю только Айя/Founder/агент узла"))));
    }
    if body.question.trim().is_empty() || body.answer.trim().is_empty() {
        return Err(bad("question and answer are required"));
    }
    let src = body
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("manual");
    let src = match src {
        "cursor" | "chat" | "external" | "manual" => src,
        _ => "manual",
    };
    learn(&state, &body.question, &body.answer, src, None)
        .await
        .map_err(bad)?;
    Ok(Json(ApiResponse::success(json!({ "learned": true, "source": src }))))
}