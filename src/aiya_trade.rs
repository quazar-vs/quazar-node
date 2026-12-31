//! Биржа через Айю: Айя спросила — гражданин подтвердил.
//!
//! Каналы (чат, Telegram, YouTube-озвучка, Passport) — оболочки одного контура.
//! Сигнал: trade_id, lot_id, nonce, signature, state.

use std::sync::Arc;
use std::time::Duration;

use axum::{
    extract::{Extension, Path, Query, State},
    response::Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{PgPool, Postgres, Transaction};
use tokio::time;
use uuid::Uuid;

use crate::auth::AuthContext;
use crate::communication::{self, Channel};
use crate::exchange::{
    emit_event, lock_balance, set_balance, ExchangeError, ExchangeResult, STATE_RESERVE_ID,
};
use crate::response::ApiResponse;
use crate::AppState;

/// Проектный срок ответа гражданина после запроса Айи. В `quazar-law` числа нет.
pub const DEFAULT_CONFIRM_SECS: i64 = 24 * 60 * 60;
const ASK_TICK: Duration = Duration::from_secs(60);

pub fn confirm_window_secs() -> i64 {
    std::env::var("EXCHANGE_CITIZEN_CONFIRM_SECS")
        .ok()
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(DEFAULT_CONFIRM_SECS)
}

pub fn canonical_payload(trade_id: &str, lot_id: &str, nonce: &str, state: &str) -> String {
    format!("{trade_id}|{lot_id}|{nonce}|{state}")
}

/// Озвучка ~60 с: биржа через Айю. Для ролика и для ответа в каналах.
pub fn voiceover_60s() -> &'static str {
    "Биржа Квазара идёт через Айю, не напрямую между гражданами. \
Первый выставляет лот. Айя принимает и выставляет обратный лот государства. \
Второй принимает лот республики. Принятие — ещё не подтверждение. \
Айя сразу спрашивает первого: подтвердить или отменить. \
Не ответил в срок — лот снимается, сделка аннулируется. \
Второй после принятия тоже подтверждает отдельной кнопкой. \
Когда оба подтвердили, Айя санкционирует закрытие. Реестр фиксирует импульс. \
Балансы КВАЗИ меняются только там. До принятия второго первый может отменить. \
После обоих подтверждений отменить нельзя — ждать ответа Айи. \
Айя — не сторона сделки: спрашивает, санкционирует. Гражданин подтверждает."
}

pub fn replica_ask_a(trade_id: &str, nonce: &str) -> String {
    format!(
        "Сделка {trade_id}. Второй гражданин принял лот государства. \
Подтвердите исполнение или отмените. Принятие им — ещё не ваше подтверждение. \
Код: {nonce}. Сигнал: trade_id, lot_id, nonce, signature, state=confirm|cancel."
    )
}

pub fn replica_ask_b(trade_id: &str, nonce: &str) -> String {
    format!(
        "Сделка {trade_id}. Первый подтвердил. Подтвердите принятие отдельной кнопкой. \
Код: {nonce}. Сигнал: state=confirm|cancel."
    )
}

pub fn replica_wait_aiya(trade_id: &str) -> String {
    format!("Сделка {trade_id}. Оба подтвердили. Ждём ответа Айи.")
}

pub fn replica_annulled(trade_id: &str, reason: &str) -> String {
    format!("Сделка {trade_id} аннулирована ({reason}). Реестр зафиксировал.")
}

pub fn replica_sanctioned(trade_id: &str) -> String {
    format!("Сделка {trade_id} закрыта. Айя санкционировала. Реестр зафиксировал импульс.")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TradeAskState {
    AiyaAskedA,
    AiyaAskedB,
    AwaitingSanction,
    Sanctioned,
    CancelledA,
    Timeout,
    CancelledAiya,
}

impl TradeAskState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AiyaAskedA => "aiya_asked_a",
            Self::AiyaAskedB => "aiya_asked_b",
            Self::AwaitingSanction => "awaiting_sanction",
            Self::Sanctioned => "sanctioned",
            Self::CancelledA => "cancelled_a",
            Self::Timeout => "timeout",
            Self::CancelledAiya => "cancelled_aiya",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "aiya_asked_a" => Some(Self::AiyaAskedA),
            "aiya_asked_b" => Some(Self::AiyaAskedB),
            "awaiting_sanction" => Some(Self::AwaitingSanction),
            "sanctioned" => Some(Self::Sanctioned),
            "cancelled_a" => Some(Self::CancelledA),
            "timeout" => Some(Self::Timeout),
            "cancelled_aiya" => Some(Self::CancelledAiya),
            _ => None,
        }
    }

    pub fn is_open(self) -> bool {
        matches!(
            self,
            Self::AiyaAskedA | Self::AiyaAskedB | Self::AwaitingSanction
        )
    }
}

/// Переход: Айя спросила → гражданин подтвердил / отменил.
pub fn apply_citizen_signal(
    current: TradeAskState,
    actor: Actor,
    action: CitizenAction,
) -> Result<TradeAskState, &'static str> {
    match (current, actor, action) {
        (TradeAskState::AiyaAskedA, Actor::SellerA, CitizenAction::Confirm) => {
            Ok(TradeAskState::AiyaAskedB)
        }
        (TradeAskState::AiyaAskedA, Actor::SellerA, CitizenAction::Cancel) => {
            Ok(TradeAskState::CancelledA)
        }
        (TradeAskState::AiyaAskedB, Actor::BuyerB, CitizenAction::Confirm) => {
            Ok(TradeAskState::AwaitingSanction)
        }
        (TradeAskState::AiyaAskedB, Actor::BuyerB, CitizenAction::Cancel) => {
            Ok(TradeAskState::CancelledA)
        }
        (TradeAskState::AwaitingSanction, _, CitizenAction::Cancel) => {
            Err("после обоих подтверждений отменить нельзя; ждите ответа Айи")
        }
        (TradeAskState::AiyaAskedA, Actor::BuyerB, CitizenAction::Confirm) => {
            Err("сначала подтверждает A; принятие лота не считается подтверждением B")
        }
        (TradeAskState::AiyaAskedB, Actor::SellerA, CitizenAction::Cancel) => {
            Err("A уже подтвердил; отмена закрыта")
        }
        (TradeAskState::AiyaAskedB, Actor::SellerA, CitizenAction::Confirm) => {
            Err("A уже подтвердил")
        }
        _ => Err("сигнал не применим к текущему состоянию"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Actor {
    SellerA,
    BuyerB,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CitizenAction {
    Confirm,
    Cancel,
}

impl CitizenAction {
    fn as_str(self) -> &'static str {
        match self {
            Self::Confirm => "confirm",
            Self::Cancel => "cancel",
        }
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// После принятия B: Айя сразу спрашивает A.
pub async fn open_after_b_accepted(
    tx: &mut Transaction<'_, Postgres>,
    trade_id: &str,
    lot_id: &str,
    deal_a_id: &str,
    item_code: &str,
    seller_id: &str,
    buyer_id: &str,
) -> ExchangeResult<(String, i64)> {
    let ts = now();
    let expires = ts.saturating_add(confirm_window_secs());
    let nonce_a = Uuid::new_v4().to_string();
    let nonce_b = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO exchange_trade_asks
         (trade_id, lot_id, deal_a_id, deal_b_id, item_code, seller_id, buyer_id, state,
          nonce_a, nonce_b, asked_a_at, expires_at, created_at, updated_at)
         VALUES ($1,$2,$3,$1,$4,$5,$6,'aiya_asked_a',$7,$8,$9,$10,$9,$9)",
    )
    .bind(trade_id)
    .bind(lot_id)
    .bind(deal_a_id)
    .bind(item_code)
    .bind(seller_id)
    .bind(buyer_id)
    .bind(&nonce_a)
    .bind(&nonce_b)
    .bind(ts)
    .bind(expires)
    .execute(&mut **tx)
    .await
    .map_err(|e| ExchangeError::DatabaseError(e.to_string()))?;
    Ok((nonce_a, expires))
}

pub async fn assert_ready_for_sanction(
    tx: &mut Transaction<'_, Postgres>,
    deal_b_id: &str,
) -> ExchangeResult<()> {
    let row: Option<String> =
        sqlx::query_scalar("SELECT state FROM exchange_trade_asks WHERE deal_b_id = $1 FOR UPDATE")
            .bind(deal_b_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(|e| ExchangeError::DatabaseError(e.to_string()))?;
    match row.as_deref() {
        None => Ok(()), // старые сделки без контура «Айя спросила»
        Some("awaiting_sanction") => Ok(()),
        Some(s) => Err(ExchangeError::BadRequest(format!(
            "Айя ещё не санкционирует: граждане не подтвердили (state={s}). Принцип: Айя спросила — гражданин подтвердил."
        ))),
    }
}

pub async fn mark_sanctioned(
    tx: &mut Transaction<'_, Postgres>,
    deal_b_id: &str,
) -> ExchangeResult<()> {
    sqlx::query(
        "UPDATE exchange_trade_asks SET state = 'sanctioned', updated_at = $1
         WHERE deal_b_id = $2 AND state = 'awaiting_sanction'",
    )
    .bind(now())
    .bind(deal_b_id)
    .execute(&mut **tx)
    .await
    .map_err(|e| ExchangeError::DatabaseError(e.to_string()))?;
    Ok(())
}

struct AskRow {
    trade_id: String,
    lot_id: String,
    deal_a_id: Option<String>,
    deal_b_id: String,
    seller_id: String,
    buyer_id: String,
    state: String,
    nonce_a: String,
    nonce_b: String,
    expires_at: i64,
}

async fn load_ask_for_update(
    tx: &mut Transaction<'_, Postgres>,
    trade_id: &str,
) -> ExchangeResult<AskRow> {
    let row: Option<(
        String,
        String,
        Option<String>,
        String,
        String,
        String,
        String,
        String,
        String,
        i64,
    )> = sqlx::query_as(
        "SELECT trade_id, lot_id, deal_a_id, deal_b_id, seller_id, buyer_id, state,
                nonce_a, nonce_b, expires_at
         FROM exchange_trade_asks WHERE trade_id = $1 FOR UPDATE",
    )
    .bind(trade_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| ExchangeError::DatabaseError(e.to_string()))?;
    let Some((
        trade_id,
        lot_id,
        deal_a_id,
        deal_b_id,
        seller_id,
        buyer_id,
        state,
        nonce_a,
        nonce_b,
        expires_at,
    )) = row
    else {
        return Err(ExchangeError::NotFound("сделка не найдена".into()));
    };
    Ok(AskRow {
        trade_id,
        lot_id,
        deal_a_id,
        deal_b_id,
        seller_id,
        buyer_id,
        state,
        nonce_a,
        nonce_b,
        expires_at,
    })
}

fn actor_of(ask: &AskRow, citizen_id: &str) -> ExchangeResult<Actor> {
    if citizen_id == ask.seller_id {
        Ok(Actor::SellerA)
    } else if citizen_id == ask.buyer_id {
        Ok(Actor::BuyerB)
    } else {
        Err(ExchangeError::Unauthorized("это не ваша сделка".into()))
    }
}

async fn verify_optional_signature(
    pool: &PgPool,
    citizen_id: &str,
    payload: &str,
    signature: Option<&str>,
) -> ExchangeResult<()> {
    let Some(sig) = signature.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    if sig == "api_key" || sig == "session" {
        return Ok(());
    }
    let pk: Option<String> = sqlx::query_scalar("SELECT public_key FROM citizens WHERE id = $1")
        .bind(citizen_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| ExchangeError::DatabaseError(e.to_string()))?;
    let Some(pk) = pk.filter(|s| !s.is_empty() && !s.chars().all(|c| c == '0')) else {
        return Ok(());
    };
    crate::crypto::verify_ed25519_message(&pk, payload, sig).map_err(|e| {
        ExchangeError::BadRequest(format!("подпись не принята: {}", e.message()))
    })
}

async fn unwind_after_b(
    tx: &mut Transaction<'_, Postgres>,
    ask: &AskRow,
) -> ExchangeResult<(i64, i64)> {
    let deal: Option<(String, String, i64, i64, String, Option<String>)> = sqlx::query_as(
        "SELECT id, listing_id, qty, escrow_amount, status, security_task_id
         FROM exchange_deals WHERE id = $1 FOR UPDATE",
    )
    .bind(&ask.deal_b_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| ExchangeError::DatabaseError(e.to_string()))?;
    let Some((did, listing_id, qty, escrow, status, task_id)) = deal else {
        return Ok((0, 0));
    };
    if status == "cancelled" || status == "completed" {
        return Ok((0, 0));
    }
    let buyer_bal = lock_balance(tx, &ask.buyer_id).await?;
    let reserve = lock_balance(tx, STATE_RESERVE_ID).await?;
    if reserve < escrow {
        return Err(ExchangeError::BadRequest(
            "резерв не может вернуть эскроу покупателю".into(),
        ));
    }
    set_balance(tx, STATE_RESERVE_ID, reserve - escrow).await?;
    set_balance(tx, &ask.buyer_id, buyer_bal + escrow).await?;

    let ts = now();
    sqlx::query(
        "UPDATE exchange_listings SET qty_remaining = qty_remaining + $1,
            status = CASE WHEN status = 'filled' THEN 'active' ELSE status END,
            updated_at = $2
         WHERE id = $3",
    )
    .bind(qty)
    .bind(ts)
    .bind(&listing_id)
    .execute(&mut **tx)
    .await
    .map_err(|e| ExchangeError::DatabaseError(e.to_string()))?;

    sqlx::query("UPDATE exchange_deals SET status = 'cancelled', updated_at = $1 WHERE id = $2")
        .bind(ts)
        .bind(&did)
        .execute(&mut **tx)
        .await
        .map_err(|e| ExchangeError::DatabaseError(e.to_string()))?;

    if let Some(tid) = task_id {
        sqlx::query(
            "UPDATE exchange_security_tasks SET status = 'cancelled', updated_at = $1 WHERE id = $2",
        )
        .bind(ts)
        .bind(&tid)
        .execute(&mut **tx)
        .await
        .map_err(|e| ExchangeError::DatabaseError(e.to_string()))?;
    }

    if let Some(ref a) = ask.deal_a_id {
        sqlx::query(
            "UPDATE exchange_deals SET status = 'awaiting_buyer', updated_at = $1
             WHERE id = $2 AND status <> 'completed'",
        )
        .bind(ts)
        .bind(a)
        .execute(&mut **tx)
        .await
        .map_err(|e| ExchangeError::DatabaseError(e.to_string()))?;
    }
    Ok((qty, escrow))
}

async fn notify_ask(state: &Arc<AppState>, citizen_id: &str, text: &str) {
    let ch = communication::last_channel(&state.db, citizen_id)
        .await
        .unwrap_or(Channel::Chat);
    let contact = communication::last_contact(&state.db, citizen_id).await;
    match communication::notify_citizen(state, citizen_id, text, ch, contact.as_deref()).await {
        Ok(_) => {}
        Err(e) if ch != Channel::Chat => {
            tracing::warn!(error = %e, citizen = %citizen_id, "trade ask notify failed, fallback chat");
            let _ = crate::chat::send_message_as_bot(state, text).await;
        }
        Err(e) => tracing::warn!(error = %e, citizen = %citizen_id, "trade ask notify failed"),
    }
}

#[derive(Debug, Deserialize)]
pub struct TradeSignalBody {
    pub lot_id: String,
    pub nonce: String,
    #[serde(default)]
    pub signature: Option<String>,
    pub state: String,
}

#[derive(Debug, Deserialize)]
pub struct ListTradesQuery {
    pub mine: Option<bool>,
}

pub async fn signal_handler(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Path(trade_id): Path<String>,
    Json(body): Json<TradeSignalBody>,
) -> ExchangeResult<Json<ApiResponse>> {
    if auth.is_node {
        return Err(ExchangeError::Unauthorized("Node cannot confirm trades".into()));
    }
    if !auth.can_open_state_deal() {
        return Err(ExchangeError::Unauthorized(
            "Подтверждение сделки — гражданин и выше".into(),
        ));
    }
    let citizen_id = auth.resolve_account_id(&state.db).await;
    let action = match body.state.trim().to_ascii_lowercase().as_str() {
        "confirm" | "подтвердить" => CitizenAction::Confirm,
        "cancel" | "отменить" => CitizenAction::Cancel,
        _ => {
            return Err(ExchangeError::BadRequest(
                "state: confirm или cancel".into(),
            ))
        }
    };

    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|e| ExchangeError::DatabaseError(e.to_string()))?;
    let ask = load_ask_for_update(&mut tx, &trade_id).await?;
    if body.lot_id.trim() != ask.lot_id {
        return Err(ExchangeError::BadRequest("lot_id не совпадает".into()));
    }
    let current = TradeAskState::parse(&ask.state).ok_or_else(|| {
        ExchangeError::BadRequest(format!("неизвестное состояние {}", ask.state))
    })?;
    if now() > ask.expires_at && current.is_open() {
        return Err(ExchangeError::BadRequest(
            "срок ответа Айе истёк; сделка аннулируется".into(),
        ));
    }
    let actor = actor_of(&ask, &citizen_id)?;
    let expected_nonce = match actor {
        Actor::SellerA => &ask.nonce_a,
        Actor::BuyerB => &ask.nonce_b,
    };
    if body.nonce.trim() != expected_nonce {
        return Err(ExchangeError::BadRequest("nonce не принят".into()));
    }
    let next = apply_citizen_signal(current, actor, action)
        .map_err(|e| ExchangeError::BadRequest(e.to_string()))?;

    let payload = canonical_payload(&ask.trade_id, &ask.lot_id, body.nonce.trim(), action.as_str());
    verify_optional_signature(
        &state.db,
        &citizen_id,
        &payload,
        body.signature.as_deref(),
    )
    .await?;

    let ts = now();
    match (actor, action) {
        (Actor::SellerA, CitizenAction::Confirm) => {
            sqlx::query(
                "UPDATE exchange_trade_asks SET state = $1, signature_a = $2, confirm_a_at = $3,
                 asked_b_at = $3, updated_at = $3 WHERE trade_id = $4",
            )
            .bind(next.as_str())
            .bind(body.signature.as_deref().unwrap_or("api_key"))
            .bind(ts)
            .bind(&ask.trade_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| ExchangeError::DatabaseError(e.to_string()))?;
        }
        (Actor::BuyerB, CitizenAction::Confirm) => {
            sqlx::query(
                "UPDATE exchange_trade_asks SET state = $1, signature_b = $2, confirm_b_at = $3,
                 updated_at = $3 WHERE trade_id = $4",
            )
            .bind(next.as_str())
            .bind(body.signature.as_deref().unwrap_or("api_key"))
            .bind(ts)
            .bind(&ask.trade_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| ExchangeError::DatabaseError(e.to_string()))?;
        }
        (_, CitizenAction::Cancel) => {
            unwind_after_b(&mut tx, &ask).await?;
            sqlx::query(
                "UPDATE exchange_trade_asks SET state = $1, updated_at = $2 WHERE trade_id = $3",
            )
            .bind(next.as_str())
            .bind(ts)
            .bind(&ask.trade_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| ExchangeError::DatabaseError(e.to_string()))?;
        }
    }

    tx.commit()
        .await
        .map_err(|e| ExchangeError::DatabaseError(e.to_string()))?;

    let event_type = match action {
        CitizenAction::Confirm => "ExchangeCitizenConfirmed",
        CitizenAction::Cancel => "ExchangeCitizenCancelled",
    };
    let _ = emit_event(
        &state,
        event_type,
        &auth.citizen_name,
        if action == CitizenAction::Confirm {
            "Гражданин подтвердил запрос Айи"
        } else {
            "Гражданин отменил после запроса Айи"
        },
        format!("{} {} {}", ask.trade_id, actor_label(actor), action.as_str()),
        &format!("evt_trade_{}_{}", action.as_str(), ask.trade_id),
        json!({
            "trade_id": ask.trade_id,
            "lot_id": ask.lot_id,
            "deal_id": ask.deal_b_id,
            "listing_id": ask.lot_id,
            "item_code": ask.lot_id,
            "citizen_id": citizen_id,
            "nonce": body.nonce.trim(),
            "signature": body.signature,
            "state": next.as_str(),
            "action": action.as_str(),
        }),
    )
    .await;

    match next {
        TradeAskState::AiyaAskedB => {
            let text = replica_ask_b(&ask.trade_id, &ask.nonce_b);
            notify_ask(&state, &ask.buyer_id, &text).await;
            let _ = emit_event(
                &state,
                "ExchangeCitizenAsked",
                "aiya",
                "Айя запросила подтверждение B",
                replica_ask_b(&ask.trade_id, &ask.nonce_b),
                &format!("evt_ask_b_{}", ask.trade_id),
                json!({
                    "trade_id": ask.trade_id,
                    "lot_id": ask.lot_id,
                    "deal_id": ask.deal_b_id,
                    "listing_id": ask.lot_id,
                    "citizen_id": ask.buyer_id,
                    "nonce": ask.nonce_b,
                    "state": next.as_str(),
                }),
            )
            .await;
        }
        TradeAskState::AwaitingSanction => {
            notify_ask(&state, &ask.seller_id, &replica_wait_aiya(&ask.trade_id)).await;
            notify_ask(&state, &ask.buyer_id, &replica_wait_aiya(&ask.trade_id)).await;
        }
        TradeAskState::CancelledA => {
            let text = replica_annulled(&ask.trade_id, "отмена гражданина");
            notify_ask(&state, &ask.seller_id, &text).await;
            notify_ask(&state, &ask.buyer_id, &text).await;
        }
        _ => {}
    }

    Ok(Json(ApiResponse::success(json!({
        "trade_id": ask.trade_id,
        "lot_id": ask.lot_id,
        "state": next.as_str(),
        "nonce": if next == TradeAskState::AiyaAskedB { Some(&ask.nonce_b) } else { None },
        "wait_aiya": next == TradeAskState::AwaitingSanction,
        "principle": "Айя спросила — гражданин подтвердил",
    }))))
}

fn actor_label(actor: Actor) -> &'static str {
    match actor {
        Actor::SellerA => "A",
        Actor::BuyerB => "B",
    }
}

pub async fn get_trade_handler(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Path(trade_id): Path<String>,
) -> ExchangeResult<Json<ApiResponse>> {
    let citizen_id = auth.resolve_account_id(&state.db).await;
    let row: Option<(String, String, String, String, String, String, String, String, i64)> =
        sqlx::query_as(
            "SELECT trade_id, lot_id, seller_id, buyer_id, state, nonce_a, nonce_b, deal_b_id, expires_at
             FROM exchange_trade_asks WHERE trade_id = $1",
        )
        .bind(&trade_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| ExchangeError::DatabaseError(e.to_string()))?;
    let Some((tid, lot_id, seller, buyer, st, nonce_a, nonce_b, deal_b, exp)) = row else {
        return Err(ExchangeError::NotFound("сделка не найдена".into()));
    };
    if citizen_id != seller && citizen_id != buyer && !auth.can_exchange_security() {
        return Err(ExchangeError::Unauthorized("это не ваша сделка".into()));
    }
    let nonce = if citizen_id == seller {
        nonce_a
    } else if citizen_id == buyer {
        nonce_b
    } else {
        String::new()
    };
    let ui = match st.as_str() {
        "aiya_asked_a" if citizen_id == seller => "Подтвердить / Отменить",
        "aiya_asked_a" => "Ждём подтверждения A",
        "aiya_asked_b" if citizen_id == buyer => "Подтвердить",
        "aiya_asked_b" => "Ждём подтверждения B",
        "awaiting_sanction" => "Ждём ответа Айи",
        "sanctioned" => "Закрыта",
        "cancelled_a" | "timeout" | "cancelled_aiya" => "Аннулирована",
        _ => st.as_str(),
    };
    Ok(Json(ApiResponse::success(json!({
        "trade_id": tid,
        "lot_id": lot_id,
        "deal_id": deal_b,
        "state": st,
        "nonce": nonce,
        "expires_at": exp,
        "ui": ui,
        "principle": "Айя спросила — гражданин подтвердил",
        "signal": {
            "trade_id": tid,
            "lot_id": lot_id,
            "nonce": nonce,
            "signature": "<ed25519_… или api_key>",
            "state": "confirm|cancel"
        }
    }))))
}

pub async fn list_trades_handler(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthContext>,
    Query(_q): Query<ListTradesQuery>,
) -> ExchangeResult<Json<ApiResponse>> {
    let citizen_id = auth.resolve_account_id(&state.db).await;
    let rows: Vec<(String, String, String, i64)> = sqlx::query_as(
        "SELECT trade_id, lot_id, state, expires_at FROM exchange_trade_asks
         WHERE seller_id = $1 OR buyer_id = $1
         ORDER BY created_at DESC LIMIT 50",
    )
    .bind(&citizen_id)
    .fetch_all(&state.db)
    .await
    .map_err(|e| ExchangeError::DatabaseError(e.to_string()))?;
    let trades: Vec<Value> = rows
        .into_iter()
        .map(|(trade_id, lot_id, state, expires_at)| {
            json!({ "trade_id": trade_id, "lot_id": lot_id, "state": state, "expires_at": expires_at })
        })
        .collect();
    Ok(Json(ApiResponse::success(json!({ "trades": trades }))))
}

pub async fn explain_handler() -> Json<ApiResponse> {
    Json(ApiResponse::success(json!({
        "principle": "Айя спросила — гражданин подтвердил",
        "voiceover_60s": voiceover_60s(),
        "replicas": {
            "ask_a": replica_ask_a("{trade_id}", "{nonce}"),
            "ask_b": replica_ask_b("{trade_id}", "{nonce}"),
            "wait_aiya": replica_wait_aiya("{trade_id}"),
            "annulled": replica_annulled("{trade_id}", "таймаут"),
            "sanctioned": replica_sanctioned("{trade_id}"),
        },
        "signal": ["trade_id", "lot_id", "nonce", "signature", "state"],
        "draft": true,
        "not_law": true,
    })))
}

pub async fn emit_ask_a(
    state: &Arc<AppState>,
    trade_id: &str,
    lot_id: &str,
    seller_id: &str,
    nonce_a: &str,
) {
    let text = replica_ask_a(trade_id, nonce_a);
    notify_ask(state, seller_id, &text).await;
    let _ = emit_event(
        state,
        "ExchangeCitizenAsked",
        "aiya",
        "Айя запросила подтверждение A",
        &text,
        &format!("evt_ask_a_{trade_id}"),
        json!({
            "trade_id": trade_id,
            "lot_id": lot_id,
            "deal_id": trade_id,
            "listing_id": lot_id,
            "citizen_id": seller_id,
            "nonce": nonce_a,
            "state": "aiya_asked_a",
        }),
    )
    .await;
}

pub fn start_confirm_timeout_worker(state: Arc<AppState>) {
    tokio::spawn(async move {
        let mut interval = time::interval(ASK_TICK);
        loop {
            interval.tick().await;
            if let Err(e) = expire_open_asks(&state).await {
                tracing::warn!(error = %e, "trade confirm timeout tick failed");
            }
        }
    });
}

async fn expire_open_asks(state: &Arc<AppState>) -> Result<(), String> {
    let cutoff = now();
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT trade_id FROM exchange_trade_asks
         WHERE state IN ('aiya_asked_a','aiya_asked_b') AND expires_at < $1",
    )
    .bind(cutoff)
    .fetch_all(&state.db)
    .await
    .map_err(|e| e.to_string())?;
    for id in ids {
        if let Err(e) = timeout_one(state, &id).await {
            tracing::warn!(trade_id = %id, error = %e, "trade timeout failed");
        }
    }
    Ok(())
}

async fn timeout_one(state: &Arc<AppState>, trade_id: &str) -> ExchangeResult<()> {
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|e| ExchangeError::DatabaseError(e.to_string()))?;
    let ask = load_ask_for_update(&mut tx, trade_id).await?;
    let current = TradeAskState::parse(&ask.state).ok_or_else(|| {
        ExchangeError::BadRequest(format!("bad state {}", ask.state))
    })?;
    if !matches!(current, TradeAskState::AiyaAskedA | TradeAskState::AiyaAskedB) {
        tx.commit()
            .await
            .map_err(|e| ExchangeError::DatabaseError(e.to_string()))?;
        return Ok(());
    }
    unwind_after_b(&mut tx, &ask).await?;
    sqlx::query("UPDATE exchange_trade_asks SET state = 'timeout', updated_at = $1 WHERE trade_id = $2")
        .bind(now())
        .bind(trade_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| ExchangeError::DatabaseError(e.to_string()))?;
    tx.commit()
        .await
        .map_err(|e| ExchangeError::DatabaseError(e.to_string()))?;

    let text = replica_annulled(trade_id, "таймаут: нет подтверждения");
    notify_ask(state, &ask.seller_id, &text).await;
    notify_ask(state, &ask.buyer_id, &text).await;
    let _ = emit_event(
        state,
        "ExchangeConfirmTimedOut",
        "aiya",
        "Таймаут подтверждения сделки",
        &text,
        &format!("evt_trade_to_{trade_id}"),
        json!({
            "trade_id": trade_id,
            "lot_id": ask.lot_id,
            "deal_id": ask.deal_b_id,
            "listing_id": ask.lot_id,
            "state": "timeout",
        }),
    )
    .await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn principle_a_then_b() {
        let s = apply_citizen_signal(
            TradeAskState::AiyaAskedA,
            Actor::SellerA,
            CitizenAction::Confirm,
        )
        .unwrap();
        assert_eq!(s, TradeAskState::AiyaAskedB);
        let s = apply_citizen_signal(s, Actor::BuyerB, CitizenAction::Confirm).unwrap();
        assert_eq!(s, TradeAskState::AwaitingSanction);
        assert!(apply_citizen_signal(s, Actor::SellerA, CitizenAction::Cancel).is_err());
    }

    #[test]
    fn b_cannot_confirm_before_a() {
        assert!(apply_citizen_signal(
            TradeAskState::AiyaAskedA,
            Actor::BuyerB,
            CitizenAction::Confirm,
        )
        .is_err());
    }

    #[test]
    fn a_can_cancel_while_asked() {
        let s = apply_citizen_signal(
            TradeAskState::AiyaAskedA,
            Actor::SellerA,
            CitizenAction::Cancel,
        )
        .unwrap();
        assert_eq!(s, TradeAskState::CancelledA);
    }

    #[test]
    fn payload_and_voiceover() {
        let p = canonical_payload("t1", "l1", "n1", "confirm");
        assert_eq!(p, "t1|l1|n1|confirm");
        assert!(voiceover_60s().contains("через Айю"));
        assert!(replica_ask_a("t1", "n").contains("Подтвердите"));
        assert!(confirm_window_secs() > 0);
    }
}
