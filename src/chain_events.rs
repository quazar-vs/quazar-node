//! In-core signed pending events (exchange, svod, etc.).

use std::sync::Arc;

use chrono::Utc;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::block_producer;
use crate::blockchain::signed_pending_event_public;
use crate::models::Event;
use crate::pending;
use crate::validator::EventValidator;
use crate::AppState;

const AIYA_REACTION_CONTENT_MAX: usize = 2000;

/// Record one public reaction of Айя in the registry (pending → block).
pub async fn emit_aiya_reaction(
    state: &Arc<AppState>,
    channel: &str,
    action: &str,
    content: &str,
    extra: Value,
) -> Result<(), String> {
    let channel = channel.trim();
    let action = action.trim();
    if channel.is_empty() || action.is_empty() {
        return Err("AiyaReaction requires channel and action".into());
    }
    let content = if content.chars().count() > AIYA_REACTION_CONTENT_MAX {
        content.chars().take(AIYA_REACTION_CONTENT_MAX).collect::<String>()
    } else {
        content.to_string()
    };
    let excerpt: String = content.chars().take(180).collect();
    let mut data = json!({
        "channel": channel,
        "action": action,
        "content": content,
    });
    if let (Some(dst), Some(src)) = (data.as_object_mut(), extra.as_object()) {
        for (k, v) in src {
            dst.entry(k.clone()).or_insert(v.clone());
        }
    }
    let event_id = data
        .get("message_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|id| format!("aiya_rx_{id}"))
        .unwrap_or_else(|| format!("aiya_rx_{}", Uuid::new_v4()));
    emit_signed_event(
        state,
        "AiyaReaction",
        "aiya",
        "Реакция Айи",
        &format!("Айя · {channel}/{action}: {excerpt}"),
        Some(&event_id),
        data,
    )
    .await
}

/// Fire-and-forget registry write — chat send must not wait on the chain.
pub fn spawn_aiya_reaction(
    state: Arc<AppState>,
    channel: &str,
    action: &str,
    content: impl Into<String>,
    extra: Value,
) {
    let channel = channel.to_string();
    let action = action.to_string();
    let content = content.into();
    tokio::spawn(async move {
        if let Err(e) = emit_aiya_reaction(&state, &channel, &action, &content, extra).await {
            tracing::warn!(
                error = %e,
                channel = %channel,
                action = %action,
                "AiyaReaction not recorded in registry"
            );
        }
    });
}

pub async fn emit_signed_event(
    state: &Arc<AppState>,
    event_type: &str,
    initiator: &str,
    title: &str,
    description: &str,
    event_id: Option<&str>,
    data: serde_json::Value,
) -> Result<(), String> {
    let event_id = event_id
        .map(str::to_string)
        .unwrap_or_else(|| format!("evt_{}", Uuid::new_v4()));
    let mut event = Event {
        event_id,
        timestamp: Utc::now().timestamp(),
        event_type: event_type.to_string(),
        title: title.to_string(),
        description: description.to_string(),
        initiator: initiator.to_string(),
        data,
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    };
    event = signed_pending_event_public(event);
    if let Err(e) = EventValidator::validate_event(&event, &state.db).await {
        let msg = e.message();
        if msg.contains("already exists") {
            return Ok(());
        }
        return Err(msg);
    }
    match pending::insert(&state.db, &event).await {
        Ok(pending::PendingInsertResult::Inserted)
        | Ok(pending::PendingInsertResult::AlreadyExists) => {}
        Err(e) => return Err(e.to_string()),
    }
    let state_gossip = state.clone();
    let event_gossip = event.clone();
    tokio::spawn(async move {
        crate::gossip::push_pending_to_peers(&state_gossip, &event_gossip).await;
    });
    let state_clone = state.clone();
    tokio::spawn(async move {
        block_producer::try_create_block(state_clone).await;
    });
    Ok(())
}
