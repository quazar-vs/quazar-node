//! Unified communication: Aiya talks to a citizen via the SAME channel the citizen
//! uses (email → email, site/app chat → chat, YouTube comments → YouTube comments).
//!
//! Channels: Chat (site/app, system bot in the chat room), Email (SMTP), YouTube
//! (svyaznoy reply), Telegram (svyaznoy send). The brain generates the reply; this
//! skill routes it back through the originating channel and records the conversation
//! outcome (experience).

use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    response::Json,
};
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;
use std::sync::Arc;

use crate::auth::AuthContext;
use crate::response::ApiResponse;
use crate::AppState;

/// A communication channel with a citizen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// Site / app chat (Aiya speaks as the system bot in the chat room).
    Chat,
    /// Email correspondence.
    Email,
    /// YouTube comments.
    YouTube,
    /// Telegram channel / bot chat given to Aiya.
    Telegram,
}

impl Channel {
    pub fn as_str(self) -> &'static str {
        match self {
            Channel::Chat => "chat",
            Channel::Email => "email",
            Channel::YouTube => "youtube",
            Channel::Telegram => "telegram",
        }
    }
    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "chat" | "site" | "app" => Some(Channel::Chat),
            "email" | "mail" | "почта" => Some(Channel::Email),
            "youtube" | "comment" | "comments" => Some(Channel::YouTube),
            "telegram" | "tg" | "телеграм" | "телеграмм" => Some(Channel::Telegram),
            _ => None,
        }
    }
}

type R = Result<Json<ApiResponse>, (StatusCode, Json<ApiResponse>)>;

fn bad(msg: impl Into<String>) -> (StatusCode, Json<ApiResponse>) {
    (StatusCode::BAD_REQUEST, Json(ApiResponse::error(msg)))
}
fn forbidden(msg: impl Into<String>) -> (StatusCode, Json<ApiResponse>) {
    (StatusCode::FORBIDDEN, Json(ApiResponse::error(msg)))
}

/// Record the citizen's active channel (and contact, e.g. email / comment id).
pub async fn set_channel(pool: &PgPool, citizen_id: &str, channel: Channel, contact: Option<&str>) {
    let _ = sqlx::query(
        "INSERT INTO citizen_channels (citizen_id, last_channel, contact, updated_at) \
         VALUES ($1, $2, $3, NOW()) \
         ON CONFLICT (citizen_id) DO UPDATE \
         SET last_channel = EXCLUDED.last_channel, \
             contact = COALESCE(EXCLUDED.contact, citizen_channels.contact), updated_at = NOW()",
    )
    .bind(citizen_id)
    .bind(channel.as_str())
    .bind(contact)
    .execute(pool)
    .await;
}

/// Contact on the last channel (chat id, email, comment id).
pub async fn last_contact(pool: &PgPool, citizen_id: &str) -> Option<String> {
    sqlx::query_scalar::<_, String>("SELECT contact FROM citizen_channels WHERE citizen_id = $1")
        .bind(citizen_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .filter(|s| !s.is_empty())
}

/// The citizen's last active channel.
pub async fn last_channel(pool: &PgPool, citizen_id: &str) -> Option<Channel> {
    sqlx::query_scalar::<_, String>("SELECT last_channel FROM citizen_channels WHERE citizen_id = $1")
        .bind(citizen_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .and_then(|s| Channel::from_str(&s))
}

async fn citizen_email(pool: &PgPool, citizen_id: &str) -> Option<String> {
    sqlx::query_scalar::<_, String>("SELECT email FROM citizens WHERE id = $1")
        .bind(citizen_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .filter(|s| !s.is_empty())
}

/// Send a message to the citizen via the given channel. Returns the channel used.
pub async fn notify_citizen(
    state: &Arc<AppState>,
    citizen_id: &str,
    message: &str,
    channel: Channel,
    reply_target: Option<&str>,
) -> Result<&'static str, String> {
    match channel {
        Channel::Chat => {
            crate::chat::send_message_as_bot(state, message)
                .await
                .map_err(|e| format!("chat: {e:?}"))?;
            Ok("chat")
        }
        Channel::Email => {
            let email = match reply_target {
                Some(e) if e.contains('@') => e.to_string(),
                _ => citizen_email(&state.db, citizen_id)
                    .await
                    .ok_or("нет email гражданина для ответа")?,
            };
            let cfg = crate::email::SmtpConfig::from_env().ok_or("SMTP не настроен")?;
            crate::email::send_plain_email_public(&cfg, &email, "Сообщение от Айи", message.to_string())
                .await?;
            crate::chain_events::spawn_aiya_reaction(
                state.clone(),
                "email",
                "reply",
                message.to_string(),
                json!({ "citizen_id": citizen_id, "target": email }),
            );
            if let Err(e) = crate::chat::record_dialogue_turn(
                state,
                "email",
                &email,
                crate::chat::SYSTEM_BOT_ID,
                "Айя",
                message,
            )
            .await
            {
                tracing::warn!(error = %e, "email dialogue turn not recorded");
            }
            Ok("email")
        }
        Channel::YouTube => {
            let comment_id = reply_target.ok_or("нужен comment_id для ответа в YouTube")?;
            if !crate::aiya_brain::send_reply(comment_id, message).await {
                return Err("не удалось ответить в YouTube".into());
            }
            crate::chain_events::spawn_aiya_reaction(
                state.clone(),
                "youtube",
                "reply",
                message.to_string(),
                json!({ "citizen_id": citizen_id, "comment_id": comment_id }),
            );
            if let Err(e) = crate::chat::record_dialogue_turn(
                state,
                "youtube",
                comment_id,
                crate::chat::SYSTEM_BOT_ID,
                "Айя",
                message,
            )
            .await
            {
                tracing::warn!(error = %e, "youtube dialogue turn not recorded");
            }
            Ok("youtube")
        }
        Channel::Telegram => {
            let chat_id = reply_target.filter(|s| !s.is_empty()).ok_or(
                "нужен chat_id канала/чата Telegram (reply_target)",
            )?;
            let agent = std::env::var("QUAZAR_SVYAZNOY_AGENT")
                .or_else(|_| std::env::var("QUAZAR_YOUTUBE_AGENT"))
                .unwrap_or_else(|_| "algonism-svyaznoy".to_string());
            let out = tokio::process::Command::new(agent)
                .arg("--cmd")
                .arg("telegram-send")
                .arg("--channel")
                .arg(chat_id)
                .arg("--text")
                .arg(message)
                .output()
                .await
                .map_err(|e| format!("telegram: {e}"))?;
            if !out.status.success() {
                return Err("не удалось отправить в Telegram".into());
            }
            crate::chain_events::spawn_aiya_reaction(
                state.clone(),
                "telegram",
                "reply",
                message.to_string(),
                json!({ "citizen_id": citizen_id, "chat_id": chat_id }),
            );
            if let Err(e) = crate::chat::record_dialogue_turn(
                state,
                "telegram",
                chat_id,
                crate::chat::SYSTEM_BOT_ID,
                "Айя",
                message,
            )
            .await
            {
                tracing::warn!(error = %e, "telegram dialogue turn not recorded");
            }
            Ok("telegram")
        }
    }
}

/// Aiya responds to a citizen: generate a reply (brain) and send it back through the
/// SAME channel; record the conversation outcome.
pub async fn respond_to_citizen(
    state: &Arc<AppState>,
    citizen_id: &str,
    incoming: &str,
    channel: Channel,
    reply_target: Option<&str>,
) -> Result<serde_json::Value, String> {
    set_channel(&state.db, citizen_id, channel, reply_target).await;
    if channel != Channel::Chat {
        let thread = reply_target
            .filter(|s| !s.is_empty())
            .unwrap_or(citizen_id);
        if let Err(e) = crate::chat::record_dialogue_turn(
            state,
            channel.as_str(),
            thread,
            citizen_id,
            citizen_id,
            incoming,
        )
        .await
        {
            tracing::warn!(error = %e, "inbound dialogue turn not recorded");
        }
    }
    let out = crate::aiya_brain::answer(state, incoming).await?;
    let used = notify_citizen(state, citizen_id, &out.answer, channel, reply_target).await?;
    let _ = crate::aiya_brain::record_experience(
        state,
        "respond_citizen",
        Some(used),
        None,
        Some(incoming),
        "replied",
    )
    .await;
    Ok(json!({
        "answer": out.answer,
        "source": out.source,
        "channel": used,
    }))
}

// --- Handlers ---

#[derive(Deserialize)]
pub struct RespondBody {
    pub citizen_id: String,
    pub message: String,
    pub channel: String,
    #[serde(default)]
    pub reply_target: Option<String>,
}

/// POST /communicate/respond — Aiya answers a citizen via the originating channel.
pub async fn respond_handler(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Json(body): Json<RespondBody>,
) -> R {
    if !auth.is_admin() {
        return Err(forbidden("Общение с гражданами — Айя"));
    }
    let channel = Channel::from_str(&body.channel).ok_or_else(|| bad("неизвестный канал"))?;
    if body.message.trim().is_empty() {
        return Err(bad("message is required"));
    }
    respond_to_citizen(&state, &body.citizen_id, &body.message, channel, body.reply_target.as_deref())
        .await
        .map(|v| Json(ApiResponse::success(v)))
        .map_err(bad)
}

#[derive(Deserialize)]
pub struct NotifyBody {
    pub citizen_id: String,
    pub message: String,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub reply_target: Option<String>,
}

/// POST /communicate/notify — Aiya proactively notifies a citizen (last channel if unset).
pub async fn notify_handler(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Json(body): Json<NotifyBody>,
) -> R {
    if !auth.is_admin() {
        return Err(forbidden("Уведомления гражданам — Айя"));
    }
    let channel = match body.channel.as_deref().and_then(Channel::from_str) {
        Some(c) => c,
        None => last_channel(&state.db, &body.citizen_id)
            .await
            .ok_or_else(|| bad("канал не указан и не определён"))?,
    };
    let used = notify_citizen(&state, &body.citizen_id, &body.message, channel, body.reply_target.as_deref())
        .await
        .map_err(bad)?;
    set_channel(&state.db, &body.citizen_id, channel, body.reply_target.as_deref()).await;
    Ok(Json(ApiResponse::success(json!({ "notified": true, "channel": used }))))
}

/// GET /communicate/channel/:citizen_id — the citizen's active channel.
pub async fn channel_handler(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Path(citizen_id): Path<String>,
) -> R {
    if !auth.is_admin() {
        return Err(forbidden("Каналы связи — Айя"));
    }
    let ch = last_channel(&state.db, &citizen_id).await;
    Ok(Json(ApiResponse::success(json!({
        "citizen_id": citizen_id,
        "channel": ch.map(|c| c.as_str()),
    }))))
}