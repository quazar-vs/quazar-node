use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Once;
use std::time::Duration;

use sqlx::{PgPool, Postgres, Transaction};

use crate::blockchain::{
    build_citizen_added_event, build_passport_issued_event, build_passport_revoked_event,
    build_citizen_suspended_event,
};
use crate::db;
use crate::models::Event;
use crate::pending;
use crate::projection::apply_event_projections_in_tx;

static TEST_AUTH_INIT: Once = Once::new();

fn ensure_test_auth_secrets() {
    TEST_AUTH_INIT.call_once(|| {
        if std::env::var("QUAZAR_NODE_SECRET").is_err() {
            std::env::set_var("QUAZAR_NODE_SECRET", "integration-test-node");
        }
        if std::env::var("QUAZAR_REG_SECRET").is_err() {
            std::env::set_var("QUAZAR_REG_SECRET", "integration-test-reg");
        }
        crate::auth::init_node_secret();
        crate::auth::init_reg_secret();
    });
}

async fn postgres_pool() -> Option<PgPool> {
    let url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://quazar:quazar@localhost:5432/quazar".to_string());
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(2))
        .connect(&url)
        .await
        .ok()
}

/// Unique ids per test run — avoids pollution when a prior run or live server already projected a fixed citizen.
fn unique_citizen_fixture() -> (String, String, String) {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let citizen_id = format!("citizen-test-{}-{}", n, uuid::Uuid::new_v4());
    let event_id = format!("citizen_add_{}", citizen_id);
    let name = format!("pend{}_{}", n, uuid::Uuid::new_v4().simple());
    (event_id, citizen_id, name)
}

async fn citizen_exists(pool: &PgPool, citizen_id: &str) -> bool {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM citizens WHERE id = $1)")
        .bind(citizen_id)
        .fetch_one(pool)
        .await
        .unwrap_or(false)
}

async fn pending_exists(pool: &PgPool, event_id: &str) -> bool {
    pending::exists(pool, event_id).await.unwrap_or(false)
}

async fn confirm_event_in_block_tx(
    tx: &mut Transaction<'_, Postgres>,
    event: &Event,
) -> Result<(), String> {
    let data_json = serde_json::to_string(&event.data).map_err(|e| e.to_string())?;
    let sig_json = serde_json::to_string(&event.signatures).map_err(|e| e.to_string())?;
    sqlx::query(
        "INSERT INTO events (event_id, timestamp, event_type, title, description, initiator, data, previous_hash, signatures, hash, created_at, public)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, NOW(), $11)
         ON CONFLICT (event_id) DO NOTHING",
    )
    .bind(&event.event_id)
    .bind(event.timestamp)
    .bind(&event.event_type)
    .bind(&event.title)
    .bind(&event.description)
    .bind(&event.initiator)
    .bind(data_json)
    .bind(&event.previous_hash)
    .bind(sig_json)
    .bind(event.hash.as_deref().unwrap_or(""))
    .bind(event.public)
    .execute(&mut **tx)
    .await
    .map_err(|e| e.to_string())?;

    apply_event_projections_in_tx(tx, std::slice::from_ref(event)).await?;
    pending::delete_in_tx(tx, std::slice::from_ref(&event.event_id)).await
}

async fn activate_citizen_with_passport(pool: &PgPool, citizen_id: &str, citizen_name: &str) {
    let passport_id = format!("passport-{citizen_id}");
    let issue_event = build_passport_issued_event(
        &format!("passport_issue_{passport_id}"),
        &passport_id,
        citizen_id,
        citizen_name,
        1_700_000_050,
        1_800_000_050,
        "QZ-NODE-1",
        "system",
        1_700_000_050,
    );
    let mut tx = pool.begin().await.expect("begin passport tx");
    confirm_event_in_block_tx(&mut tx, &issue_event)
        .await
        .expect("passport projection");
    tx.commit().await.expect("commit passport tx");
}

#[tokio::test]
async fn citizen_added_projection_writes_citizen() {
    let Some(pool) = postgres_pool().await else {
        eprintln!("skip citizen_added_projection_writes_citizen: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool)
        .await
        .expect("migrations should apply");

    let event = build_citizen_added_event(
        "citizen_add_test_alice",
        "citizen-uuid-alice",
        "alice",
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f8077986",
        "TestCity",
        "Citizen",
        "system",
        1_700_000_000,
    );

    let mut tx = pool.begin().await.expect("begin tx");
    apply_event_projections_in_tx(&mut tx, std::slice::from_ref(&event))
        .await
        .expect("projection should succeed");
    tx.commit().await.expect("commit tx");

    let name: Option<String> = sqlx::query_scalar("SELECT name FROM citizens WHERE id = $1")
        .bind("citizen-uuid-alice")
        .fetch_optional(&pool)
        .await
        .expect("query citizens");

    assert_eq!(name.as_deref(), Some("alice"));

    let status: String = sqlx::query_scalar("SELECT status FROM citizens WHERE id = $1")
        .bind("citizen-uuid-alice")
        .fetch_one(&pool)
        .await
        .expect("citizen status");
    assert_eq!(status, "pending");
}

#[tokio::test]
async fn pending_registration_not_visible_in_citizens() {
    let Some(pool) = postgres_pool().await else {
        eprintln!("skip pending_registration_not_visible_in_citizens: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool)
        .await
        .expect("migrations should apply");

    let (event_id, citizen_id, name) = unique_citizen_fixture();
    let event = build_citizen_added_event(
        &event_id,
        &citizen_id,
        &name,
        "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c",
        "PendingCity",
        "Citizen",
        "system",
        1_700_000_001,
    );

    let inserted = pending::insert(&pool, &event)
        .await
        .expect("insert pending");
    assert_eq!(inserted, pending::PendingInsertResult::Inserted);

    assert!(
        pending_exists(&pool, &event_id).await,
        "event must stay in pending_events before block"
    );
    assert!(
        !citizen_exists(&pool, &citizen_id).await,
        "citizen must not appear in SQL while event is only pending (no projection yet)"
    );

    let mut tx = pool.begin().await.expect("begin tx");
    confirm_event_in_block_tx(&mut tx, &event)
        .await
        .expect("block confirmation should project citizen");
    tx.commit().await.expect("commit block tx");

    assert!(
        citizen_exists(&pool, &citizen_id).await,
        "citizen must appear in SQL after block confirmation + projection"
    );
    let status: String = sqlx::query_scalar("SELECT status FROM citizens WHERE id = $1")
        .bind(&citizen_id)
        .fetch_one(&pool)
        .await
        .expect("status after registration");
    assert_eq!(status, "pending");
    assert!(
        !pending_exists(&pool, &event_id).await,
        "pending row must be removed after block"
    );
}

#[tokio::test]
async fn vote_lifecycle_active_and_finalize() {
    let Some(pool) = postgres_pool().await else {
        eprintln!("skip vote_lifecycle_active_and_finalize: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool)
        .await
        .expect("migrations should apply");

    let vote_id = "vote_integration_test";
    let start = chrono::Utc::now();
    let end = start + chrono::Duration::hours(1);

    sqlx::query(
        "INSERT INTO votes (vote_id, title, description, start_time, end_time, status)
         VALUES ($1, $2, $3, $4, $5, 'active')
         ON CONFLICT (vote_id) DO UPDATE SET status = EXCLUDED.status, end_time = EXCLUDED.end_time",
    )
    .bind(vote_id)
    .bind("Integration vote")
    .bind("Test vote lifecycle")
    .bind(start)
    .bind(end)
    .execute(&pool)
    .await
    .expect("insert vote");

    assert!(crate::votes::vote_is_active(&pool, vote_id)
        .await
        .expect("check active vote"));

    sqlx::query("UPDATE votes SET status = 'finalized' WHERE vote_id = $1")
        .bind(vote_id)
        .execute(&pool)
        .await
        .expect("finalize vote");

    assert!(!crate::votes::vote_is_active(&pool, vote_id)
        .await
        .expect("check finalized vote"));
}

#[tokio::test]
async fn passport_issue_and_revoke_projection() {
    let Some(pool) = postgres_pool().await else {
        eprintln!("skip passport_issue_and_revoke_projection: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool)
        .await
        .expect("migrations should apply");

    let citizen_id = "citizen-passport-test";
    let add_event = build_citizen_added_event(
        "citizen_add_passport_test",
        citizen_id,
        "carol",
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f8077986",
        "TestCity",
        "Citizen",
        "system",
        1_700_000_010,
    );
    let passport_id = "passport-test-id";
    let issue_event = build_passport_issued_event(
        "passport_issue_test",
        passport_id,
        citizen_id,
        "carol",
        1_700_000_011,
        1_800_000_011,
        "QZ-NODE-1",
        "system",
        1_700_000_011,
    );
    let revoke_event = build_passport_revoked_event(
        "passport_revoke_test",
        passport_id,
        citizen_id,
        "carol",
        "system",
        1_700_000_012,
    );

    let mut tx = pool.begin().await.expect("begin tx");
    apply_event_projections_in_tx(&mut tx, &[add_event, issue_event])
        .await
        .expect("issue projection");
    tx.commit().await.expect("commit issue");

    let issued: bool = sqlx::query_scalar(
        "SELECT passport_issued FROM citizens WHERE id = $1",
    )
    .bind(citizen_id)
    .fetch_one(&pool)
    .await
    .expect("passport_issued flag");
    assert!(issued);

    let status: String = sqlx::query_scalar("SELECT status FROM citizens WHERE id = $1")
        .bind(citizen_id)
        .fetch_one(&pool)
        .await
        .expect("status after passport");
    assert_eq!(status, "active");

    let mut tx = pool.begin().await.expect("begin tx");
    apply_event_projections_in_tx(&mut tx, std::slice::from_ref(&revoke_event))
        .await
        .expect("revoke projection");
    tx.commit().await.expect("commit revoke");

    let issued: bool = sqlx::query_scalar(
        "SELECT passport_issued FROM citizens WHERE id = $1",
    )
    .bind(citizen_id)
    .fetch_one(&pool)
    .await
    .expect("passport_issued after revoke");
    assert!(!issued);
}

#[tokio::test]
async fn citizen_suspended_projection() {
    let Some(pool) = postgres_pool().await else {
        eprintln!("skip citizen_suspended_projection: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool)
        .await
        .expect("migrations should apply");

    let citizen_id = "citizen-status-test";
    let add_event = build_citizen_added_event(
        "citizen_add_status_test",
        citizen_id,
        "dave",
        "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c",
        "TestCity",
        "Citizen",
        "system",
        1_700_000_020,
    );
    let suspend_event = build_citizen_suspended_event(
        "citizen_suspend_test",
        citizen_id,
        "dave",
        "system",
        1_700_000_021,
    );

    let mut tx = pool.begin().await.expect("begin tx");
    apply_event_projections_in_tx(&mut tx, &[add_event, suspend_event])
        .await
        .expect("status projection");
    tx.commit().await.expect("commit");

    let status: String = sqlx::query_scalar("SELECT status FROM citizens WHERE id = $1")
        .bind(citizen_id)
        .fetch_one(&pool)
        .await
        .expect("citizen status");
    assert_eq!(status, "suspended");
}

#[tokio::test]
async fn svod_items_and_exchange_integration() {
    let Some(pool) = postgres_pool().await else {
        eprintln!("skip svod_items_and_exchange_integration: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool)
        .await
        .expect("migrations should apply");

    let web_dev = crate::svod::get_service_by_code(&pool, "WEB_DEV", true)
        .await
        .expect("seed WEB_DEV service");
    assert_eq!(web_dev.base_price, 100);

    let items = crate::svod::get_svod_items(&pool, true, None)
        .await
        .expect("svod items");
    assert!(items.iter().any(|s| s.code == "WEB_DEV"));

    let svc_code = format!("SMOKE_SVC_{}", uuid::Uuid::new_v4().simple());

    let custom = crate::svod::create_service(
        &pool,
        crate::svod::CreateServiceRequest {
            code: svc_code.clone(),
            name: "Smoke Service".to_string(),
            description: Some("integration test".to_string()),
            category_id: None,
            category_code: Some("IT".to_string()),
            base_price: 50,
            min_quantity: Some(1),
            max_quantity: Some(10),
            work_kind: None,
        },
    )
    .await
    .expect("create service");

    assert_eq!(custom.code, svc_code);
    assert_eq!(custom.work_kind, "implementation");

    let err = crate::svod::create_service(
        &pool,
        crate::svod::CreateServiceRequest {
            code: svc_code.clone(),
            name: "Duplicate".to_string(),
            description: None,
            category_id: None,
            category_code: None,
            base_price: 10,
            min_quantity: None,
            max_quantity: None,
            work_kind: None,
        },
    )
    .await;
    assert!(err.is_err());

    let disabled = crate::svod::toggle_service(&pool, &svc_code, false)
        .await
        .expect("disable");
    assert!(!disabled.is_active);

    let inactive = crate::svod::get_service_by_code(&pool, &svc_code, true).await;
    assert!(inactive.is_err());
}

#[tokio::test]
async fn pending_insert_is_idempotent() {
    let Some(pool) = postgres_pool().await else {
        eprintln!("skip pending_insert_is_idempotent: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool)
        .await
        .expect("migrations should apply");

    let (event_id, citizen_id, name) = unique_citizen_fixture();
    let event = build_citizen_added_event(
        &event_id,
        &citizen_id,
        &name,
        "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c",
        "PendingCity",
        "Citizen",
        "system",
        1_700_000_099,
    );

    let first = pending::insert(&pool, &event)
        .await
        .expect("first insert");
    assert_eq!(first, pending::PendingInsertResult::Inserted);

    let second = pending::insert(&pool, &event)
        .await
        .expect("duplicate insert");
    assert_eq!(second, pending::PendingInsertResult::AlreadyExists);

    assert!(
        pending_exists(&pool, &event_id).await,
        "event_id must exist exactly once in pending"
    );
}

#[tokio::test]
async fn candidacy_nomination_vote_approve_flow() {
    use std::sync::Arc;

    use crate::auth::AuthContext;
    use crate::candidacy::{appoint_candidate, nominate_candidate, vote_for_candidate, NominateRequest, VoteRequest};
    use crate::types::Role;
    use crate::AppState;
    use crate::nodes::NodeRegistry;

    ensure_test_auth_secrets();

    let Some(pool) = postgres_pool().await else {
        eprintln!("skip candidacy_nomination_vote_approve_flow: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");

    let n = uuid::Uuid::new_v4().to_string();
    let candidate_id = format!("cand-target-{n}");
    let voter_id = format!("cand-voter-{n}");
    let nominator_id = format!("cand-nom-{n}");

    for (id, name) in [
        (&candidate_id, format!("candt{n}")),
        (&voter_id, format!("candv{n}")),
        (&nominator_id, format!("candn{n}")),
    ] {
        let event = build_citizen_added_event(
            &format!("citizen_add_{id}"),
            id,
            &name,
            "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c",
            "CandCity",
            "Citizen",
            "system",
            1_700_001_000,
        );
        let mut tx = pool.begin().await.expect("tx");
        confirm_event_in_block_tx(&mut tx, &event).await.expect("confirm");
        tx.commit().await.expect("commit");
        activate_citizen_with_passport(&pool, id, &name).await;
    }

    let state = Arc::new(AppState {
        db: pool.clone(),
        node_registry: Arc::new(NodeRegistry::new(pool.clone())),
        node_id: "TEST-NODE".to_string(),
        channel_hub: Arc::new(crate::channel::ChannelHub::new()),
        trusted_proxies: crate::client_ip::TrustedProxyCache::new(pool.clone()),
        dna: crate::algonism::DnaMemory::new(),
    });

    let nominator_auth = AuthContext::from_api_key(format!("candn{n}"), Role::Citizen);
    let row = nominate_candidate(
        state.clone(),
        &nominator_auth,
        NominateRequest {
            candidate_id: candidate_id.clone(),
            target_role: "Mayor".to_string(),
        },
    )
    .await
    .expect("nominate");

    assert_eq!(row.status, "Active");
    assert_eq!(row.target_role, "Mayor");
    assert!(row.threshold >= 1);

    let voter_auth = AuthContext::from_api_key(format!("candv{n}"), Role::Citizen);
    let mut voted = vote_for_candidate(
        state.clone(),
        &voter_auth,
        &row.id,
        VoteRequest {
            vote: "For".to_string(),
        },
    )
    .await
    .expect("vote");

    let mut extra = 0u32;
    while voted.status == "Active" && voted.votes_for < voted.threshold && extra < 10 {
        extra += 1;
        let extra_id = format!("cand-extra-{n}-{extra}");
        let extra_name = format!("candx{n}{extra}");
        let event = build_citizen_added_event(
            &format!("citizen_add_{extra_id}"),
            &extra_id,
            &extra_name,
            "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c",
            "CandCity",
            "Citizen",
            "system",
            1_700_001_100 + extra as i64,
        );
        let mut tx = pool.begin().await.expect("tx");
        confirm_event_in_block_tx(&mut tx, &event).await.expect("confirm extra voter");
        tx.commit().await.expect("commit");
        activate_citizen_with_passport(&pool, &extra_id, &extra_name).await;

        let extra_auth = AuthContext::from_api_key(extra_name, Role::Citizen);
        voted = vote_for_candidate(
            state.clone(),
            &extra_auth,
            &row.id,
            VoteRequest {
                vote: "For".to_string(),
            },
        )
        .await
        .expect("extra vote");
    }

    assert!(
        voted.status == "Approved" || voted.votes_for >= voted.threshold,
        "expected approval or enough votes: {:?}",
        voted
    );

    // After approval the citizen becomes Candidate (role) with the nominated target_role.
    let (role_after, ctype, trole): (String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT role, candidate_type, target_role FROM citizens WHERE id = $1",
    )
    .bind(&candidate_id)
    .fetch_one(&pool)
    .await
    .expect("candidate type after approve");
    assert_eq!(role_after, "Candidate");
    assert_eq!(ctype.as_deref(), Some("role"));
    assert_eq!(trole.as_deref(), Some("Mayor"));

    let aiya_auth = AuthContext::from_api_key("aiya".into(), Role::Aiya);
    let appointed = appoint_candidate(state, &aiya_auth, &row.id)
        .await
        .expect("appoint");
    assert_eq!(appointed.status, "Appointed");

    let pending_events = pending::fetch_all(&pool).await.unwrap_or_default();
    for event in pending_events {
        let mut tx = pool.begin().await.expect("tx");
        confirm_event_in_block_tx(&mut tx, &event)
            .await
            .expect("confirm appoint pending");
        tx.commit().await.expect("commit");
    }

    let role: String = sqlx::query_scalar("SELECT role FROM citizens WHERE id = $1")
        .bind(&candidate_id)
        .fetch_one(&pool)
        .await
        .expect("role");
    assert_eq!(role, "Mayor");
}

#[tokio::test]
async fn governance_role_assignment_requires_candidacy() {
    use crate::blockchain::build_signed_citizen_role_event;
    use crate::validator::EventValidator;

    ensure_test_auth_secrets();

    let Some(pool) = postgres_pool().await else {
        eprintln!("skip governance_role_assignment_requires_candidacy: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");

    let suffix: String = uuid::Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .filter(|c| c.is_ascii_alphabetic())
        .take(12)
        .collect();
    let citizen_id = format!("roleguardian{suffix}");
    let citizen_name = format!("roleg{suffix}");

    let event = build_citizen_added_event(
        &format!("citizen_add_{citizen_id}"),
        &citizen_id,
        &citizen_name,
        "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c",
        "RoleCity",
        "Citizen",
        "system",
        1_700_003_000,
    );
    let mut tx = pool.begin().await.expect("tx");
    confirm_event_in_block_tx(&mut tx, &event).await.expect("confirm");
    tx.commit().await.expect("commit");

    let role_event = build_signed_citizen_role_event(
        &format!("citizen_role_{citizen_id}_direct"),
        &citizen_id,
        &citizen_name,
        "Guardian",
        "system",
        1_700_003_100,
    );
    let err = EventValidator::validate_event(&role_event, &pool)
        .await
        .expect_err("direct Guardian role without candidacy must fail");
    let msg = err.message();
    assert!(
        msg.contains("candidacy") || msg.contains("Governance"),
        "unexpected error: {msg}"
    );

    let guardian_reg = build_citizen_added_event(
        &format!("citizen_add_guard_reg_{suffix}"),
        &format!("guardreg{suffix}"),
        &format!("greg{suffix}"),
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f8077986",
        "RoleCity",
        "Guardian",
        "system",
        1_700_003_200,
    );
    let reg_err = EventValidator::validate_event(&guardian_reg, &pool)
        .await
        .expect_err("registration with Guardian role must fail");
    let reg_msg = reg_err.message();
    assert!(
        reg_msg.contains("registration") || reg_msg.contains("candidacy"),
        "unexpected registration error: {reg_msg}"
    );
}


#[tokio::test]
async fn chat_send_and_list_messages() {
    use std::sync::Arc;

    use crate::auth::AuthContext;
    use crate::chat::{list_messages, send_message, ListMessagesQuery, SendMessageRequest};
    use crate::types::Role;
    use crate::AppState;
    use crate::nodes::NodeRegistry;

    ensure_test_auth_secrets();

    let Some(pool) = postgres_pool().await else {
        eprintln!("skip chat_send_and_list_messages: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");

    let n = uuid::Uuid::new_v4().simple().to_string();
    let citizen_id = format!("chat-citizen-{n}");
    let citizen_name = format!("chatuser{n}");

    let event = build_citizen_added_event(
        &format!("citizen_add_{citizen_id}"),
        &citizen_id,
        &citizen_name,
        "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c",
        "ChatCity",
        "Citizen",
        "system",
        1_700_002_000,
    );
    let mut tx = pool.begin().await.expect("tx");
    confirm_event_in_block_tx(&mut tx, &event).await.expect("confirm");
    tx.commit().await.expect("commit");
    activate_citizen_with_passport(&pool, &citizen_id, &citizen_name).await;

    let state = Arc::new(AppState {
        db: pool.clone(),
        node_registry: Arc::new(NodeRegistry::new(pool.clone())),
        node_id: "TEST-NODE".to_string(),
        channel_hub: Arc::new(crate::channel::ChannelHub::new()),
        trusted_proxies: crate::client_ip::TrustedProxyCache::new(pool.clone()),
        dna: crate::algonism::DnaMemory::new(),
    });

    let auth = AuthContext::from_api_key(citizen_name.clone(), Role::Citizen);
    let sent = send_message(
        state.clone(),
        &auth,
        SendMessageRequest {
            content: "  Тестовое сообщение чата  ".to_string(),
        },
    )
    .await
    .expect("send");

    assert_eq!(sent.content, "Тестовое сообщение чата");
    assert_eq!(sent.citizen_id, citizen_id);
    assert_eq!(sent.citizen_name, citizen_name);
    assert!(!sent.session_id.is_empty());

    let messages = list_messages(
        &pool,
        ListMessagesQuery {
            limit: Some(10),
            before: None,
            session_id: None,
        },
    )
    .await
    .expect("list");

    assert!(
        messages.iter().any(|m| m.id == sent.id),
        "sent message should appear in list"
    );

    let empty_send = send_message(
        state,
        &auth,
        SendMessageRequest {
            content: "   ".to_string(),
        },
    )
    .await;
    assert!(empty_send.is_err(), "empty message should be rejected");
}

#[tokio::test]
async fn chat_gossip_insert_is_idempotent() {
    use std::sync::Arc;

    use crate::chat::{insert_gossip_message, ChatMessageRow, GossipInsertResult};
    use crate::AppState;
    use crate::gossip;
    use crate::nodes::NodeRegistry;

    ensure_test_auth_secrets();

    let Some(pool) = postgres_pool().await else {
        eprintln!("skip chat_gossip_insert_is_idempotent: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");

    let n = uuid::Uuid::new_v4().simple().to_string();
    let citizen_id = format!("gossip-chat-{n}");
    let citizen_name = format!("gossipuser{n}");

    let event = build_citizen_added_event(
        &format!("citizen_add_{citizen_id}"),
        &citizen_id,
        &citizen_name,
        "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c",
        "GossipCity",
        "Citizen",
        "system",
        1_700_004_000,
    );
    let mut tx = pool.begin().await.expect("tx");
    confirm_event_in_block_tx(&mut tx, &event).await.expect("confirm");
    tx.commit().await.expect("commit");

    let message = ChatMessageRow {
        id: uuid::Uuid::new_v4().to_string(),
        citizen_id: citizen_id.clone(),
        citizen_name: citizen_name.clone(),
        content: "gossip test".to_string(),
        created_at: chrono::Utc::now(),
        session_id: uuid::Uuid::new_v4().to_string(),
    };

    assert_eq!(
        insert_gossip_message(&pool, &message).await.unwrap(),
        GossipInsertResult::Inserted
    );
    assert_eq!(
        insert_gossip_message(&pool, &message).await.unwrap(),
        GossipInsertResult::AlreadyExists
    );

    let state = Arc::new(AppState {
        db: pool.clone(),
        node_registry: Arc::new(NodeRegistry::new(pool.clone())),
        node_id: "TEST-NODE".to_string(),
        channel_hub: Arc::new(crate::channel::ChannelHub::new()),
        trusted_proxies: crate::client_ip::TrustedProxyCache::new(pool.clone()),
        dna: crate::algonism::DnaMemory::new(),
    });

    let resp = gossip::receive_gossip_chat_message(&state, message.clone())
        .await
        .expect("receive gossip");
    assert_eq!(resp.status, "success");
    let data = resp.data.as_ref().expect("data");
    assert_eq!(
        data.get("message").and_then(|v| v.as_str()),
        Some("Already exists, skipped")
    );
}

#[tokio::test]
async fn initiative_propose_and_vote_flow() {
    use std::sync::Arc;

    use crate::auth::AuthContext;
    use crate::initiative::{propose_initiative, vote_on_initiative, ProposeRequest, VoteRequest};
    use crate::types::Role;
    use crate::AppState;
    use crate::nodes::NodeRegistry;

    ensure_test_auth_secrets();

    let Some(pool) = postgres_pool().await else {
        eprintln!("skip initiative_propose_and_vote_flow: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");

    let n = uuid::Uuid::new_v4().simple().to_string();
    let proposer_id = format!("init-prop-{n}");
    let voter_id = format!("init-vote-{n}");
    let proposer_name = format!("initp{n}");
    let voter_name = format!("initv{n}");

    for (id, name) in [(&proposer_id, &proposer_name), (&voter_id, &voter_name)] {
        let event = build_citizen_added_event(
            &format!("citizen_add_{id}"),
            id,
            name,
            "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c",
            "InitCity",
            "Citizen",
            "system",
            1_700_003_000,
        );
        let mut tx = pool.begin().await.expect("tx");
        confirm_event_in_block_tx(&mut tx, &event).await.expect("confirm");
        tx.commit().await.expect("commit");
        activate_citizen_with_passport(&pool, id, name).await;
    }

    let state = Arc::new(AppState {
        db: pool.clone(),
        node_registry: Arc::new(NodeRegistry::new(pool.clone())),
        node_id: "TEST-NODE".to_string(),
        channel_hub: Arc::new(crate::channel::ChannelHub::new()),
        trusted_proxies: crate::client_ip::TrustedProxyCache::new(pool.clone()),
        dna: crate::algonism::DnaMemory::new(),
    });

    let proposer_auth = AuthContext::from_api_key(proposer_name.clone(), Role::Citizen);
    let initiative = propose_initiative(
        state.clone(),
        &proposer_auth,
        ProposeRequest {
            title: "Тестовая инициатива".to_string(),
            description: "Описание инициативы для теста".to_string(),
        },
    )
    .await
    .expect("propose");

    assert_eq!(initiative.status, "Proposed");
    assert_eq!(initiative.title, "Тестовая инициатива");
    assert!(initiative.threshold >= 1);

    let voter_auth = AuthContext::from_api_key(voter_name.clone(), Role::Citizen);
    let voted = vote_on_initiative(
        state.clone(),
        &voter_auth,
        &initiative.id,
        VoteRequest {
            vote: "For".to_string(),
        },
    )
    .await
    .expect("vote");

    assert!(voted.votes_for >= 1);
}

#[tokio::test]
async fn referendum_announce_and_vote_flow() {
    use std::sync::Arc;

    use crate::auth::AuthContext;
    use crate::referendum::{announce_referendum, vote_on_referendum, AnnounceRequest, VoteRequest};
    use crate::types::Role;
    use crate::AppState;
    use crate::nodes::NodeRegistry;

    ensure_test_auth_secrets();

    let Some(pool) = postgres_pool().await else {
        eprintln!("skip referendum_announce_and_vote_flow: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");

    let n = uuid::Uuid::new_v4().simple().to_string();
    let voter_id = format!("ref-vote-{n}");
    let voter_name = format!("refv{n}");

    let voter_event = build_citizen_added_event(
        &format!("citizen_add_{voter_id}"),
        &voter_id,
        &voter_name,
        "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c",
        "RefCity",
        "Citizen",
        "system",
        1_700_004_000,
    );
    let mut tx = pool.begin().await.expect("tx");
    confirm_event_in_block_tx(&mut tx, &voter_event).await.expect("confirm");
    tx.commit().await.expect("commit");
    activate_citizen_with_passport(&pool, &voter_id, &voter_name).await;

    let state = Arc::new(AppState {
        db: pool.clone(),
        node_registry: Arc::new(NodeRegistry::new(pool.clone())),
        node_id: "TEST-NODE".to_string(),
        channel_hub: Arc::new(crate::channel::ChannelHub::new()),
        trusted_proxies: crate::client_ip::TrustedProxyCache::new(pool.clone()),
        dna: crate::algonism::DnaMemory::new(),
    });

    let aiya_auth = AuthContext::from_api_key("aiya".into(), Role::Aiya);
    let referendum = announce_referendum(
        state.clone(),
        &aiya_auth,
        AnnounceRequest {
            title: "Референдум о налогах".to_string(),
            description: "Отмена решения о налогах".to_string(),
            target_decision: "Закон о налогах".to_string(),
        },
    )
    .await
    .expect("announce");

    assert_eq!(referendum.status, "Active");
    assert_eq!(referendum.target_decision, "Закон о налогах");

    let voter_auth = AuthContext::from_api_key(voter_name.clone(), Role::Citizen);
    let voted = vote_on_referendum(
        state.clone(),
        &voter_auth,
        &referendum.id,
        VoteRequest {
            vote: "Against".to_string(),
        },
    )
    .await
    .expect("vote");

    assert_eq!(voted.votes_against, 1);
}

#[tokio::test]
async fn password_login_flow() {
    use std::sync::Arc;

    use axum::extract::{Extension, Query, State};
    use axum::http::StatusCode;
    use axum::response::IntoResponse;

    use crate::auth::{AuthContext, KeyStore};
    use crate::auth_login::{check_password_handler, login_handler, set_password_handler, SetPasswordRequest};
    use crate::auth_login::LoginRequest;
    use crate::response::ApiResponse;
    use crate::types::Role;
    use crate::AppState;
    use crate::nodes::NodeRegistry;

    ensure_test_auth_secrets();

    let Some(pool) = postgres_pool().await else {
        eprintln!("skip password_login_flow: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");

    let n = uuid::Uuid::new_v4().simple().to_string();
    let citizen_id = format!("pwd-citizen-{n}");
    let citizen_name = format!("pwduser{n}");
    let api_key = format!("pwd_key_{n}");

    let event = build_citizen_added_event(
        &format!("citizen_add_{citizen_id}"),
        &citizen_id,
        &citizen_name,
        "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c",
        "PwdCity",
        "Citizen",
        "system",
        1_700_005_000,
    );
    let mut tx = pool.begin().await.expect("tx");
    confirm_event_in_block_tx(&mut tx, &event).await.expect("confirm");
    tx.commit().await.expect("commit");
    activate_citizen_with_passport(&pool, &citizen_id, &citizen_name).await;

    KeyStore::upsert_key(&pool, &api_key, Role::Citizen, &citizen_name)
        .await
        .expect("upsert api key");

    let state = Arc::new(AppState {
        db: pool.clone(),
        node_registry: Arc::new(NodeRegistry::new(pool.clone())),
        node_id: "TEST-NODE".to_string(),
        channel_hub: Arc::new(crate::channel::ChannelHub::new()),
        trusted_proxies: crate::client_ip::TrustedProxyCache::new(pool.clone()),
        dna: crate::algonism::DnaMemory::new(),
    });

    let check_before = check_password_handler(
        State(state.clone()),
        Query(crate::auth_login::CheckPasswordQuery {
            name: citizen_name.clone(),
        }),
    )
    .await
    .into_response();
    assert_eq!(check_before.status(), StatusCode::OK);
    let check_body: ApiResponse = serde_json::from_slice(
        &axum::body::to_bytes(check_before.into_body(), usize::MAX)
            .await
            .expect("check body"),
    )
    .expect("check json");
    assert_eq!(
        check_body.data.as_ref().and_then(|d| d.get("has_password")).and_then(|v| v.as_bool()),
        Some(false)
    );

    let auth = AuthContext::from_api_key(citizen_name.clone(), Role::Citizen);
    let set_resp = set_password_handler(
        Extension(auth),
        State(state.clone()),
        axum::Json(SetPasswordRequest {
            password: "testpass123".to_string(),
        }),
    )
    .await
    .into_response();
    assert_eq!(set_resp.status(), StatusCode::OK);

    let check_after = check_password_handler(
        State(state.clone()),
        Query(crate::auth_login::CheckPasswordQuery {
            name: citizen_name.clone(),
        }),
    )
    .await
    .into_response();
    assert_eq!(check_after.status(), StatusCode::OK);
    let check_after_body: ApiResponse = serde_json::from_slice(
        &axum::body::to_bytes(check_after.into_body(), usize::MAX)
            .await
            .expect("check after body"),
    )
    .expect("check after json");
    assert_eq!(
        check_after_body
            .data
            .as_ref()
            .and_then(|d| d.get("has_password"))
            .and_then(|v| v.as_bool()),
        Some(true)
    );

    let wrong_login = login_handler(
        State(state.clone()),
        axum::Json(LoginRequest {
            name: citizen_name.clone(),
            password: "wrong".to_string(),
        }),
    )
    .await
    .into_response();
    assert_eq!(wrong_login.status(), StatusCode::BAD_REQUEST);

    let login_resp = login_handler(
        State(state.clone()),
        axum::Json(LoginRequest {
            name: citizen_name.clone(),
            password: "testpass123".to_string(),
        }),
    )
    .await
    .into_response();
    assert_eq!(login_resp.status(), StatusCode::OK);

    let login_body: ApiResponse = serde_json::from_slice(
        &axum::body::to_bytes(login_resp.into_body(), usize::MAX)
            .await
            .expect("login body"),
    )
    .expect("login json");
    assert_eq!(login_body.status, "success");
    let data = login_body.data.expect("login data");
    assert_eq!(data.get("citizen_id").and_then(|v| v.as_str()), Some(citizen_id.as_str()));
    assert_eq!(data.get("name").and_then(|v| v.as_str()), Some(citizen_name.as_str()));
    assert_eq!(data.get("api_key").and_then(|v| v.as_str()), Some(api_key.as_str()));
}

#[tokio::test]
async fn pending_citizen_login_blocked_until_passport() {
    use std::sync::Arc;

    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;

    use crate::auth_login::{hash_password, login_handler, LoginRequest};
    use crate::response::ApiResponse;
    use crate::AppState;
    use crate::nodes::NodeRegistry;

    ensure_test_auth_secrets();

    let Some(pool) = postgres_pool().await else {
        eprintln!("skip pending_citizen_login_blocked_until_passport: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");

    let n = uuid::Uuid::new_v4().simple().to_string();
    let citizen_id = format!("pend-login-{n}");
    let citizen_name = format!("pendlogin{n}");

    let event = build_citizen_added_event(
        &format!("citizen_add_{citizen_id}"),
        &citizen_id,
        &citizen_name,
        "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c",
        "PendingCity",
        "Citizen",
        "system",
        1_700_006_000,
    );
    let mut tx = pool.begin().await.expect("tx");
    confirm_event_in_block_tx(&mut tx, &event).await.expect("confirm");
    tx.commit().await.expect("commit");

    let status: String = sqlx::query_scalar("SELECT status FROM citizens WHERE id = $1")
        .bind(&citizen_id)
        .fetch_one(&pool)
        .await
        .expect("status");
    assert_eq!(status, "pending");

    let password_hash = hash_password("secret123");
    sqlx::query(
        r#"
        INSERT INTO citizen_credentials (citizen_id, password_hash, created_at, updated_at)
        VALUES ($1, $2, NOW(), NOW())
        "#,
    )
    .bind(&citizen_id)
    .bind(&password_hash)
    .execute(&pool)
    .await
    .expect("insert password");

    let state = Arc::new(AppState {
        db: pool.clone(),
        node_registry: Arc::new(NodeRegistry::new(pool.clone())),
        node_id: "TEST-NODE".to_string(),
        channel_hub: Arc::new(crate::channel::ChannelHub::new()),
        trusted_proxies: crate::client_ip::TrustedProxyCache::new(pool.clone()),
        dna: crate::algonism::DnaMemory::new(),
    });

    let pending_login = login_handler(
        State(state.clone()),
        axum::Json(LoginRequest {
            name: citizen_name.clone(),
            password: "secret123".to_string(),
        }),
    )
    .await
    .into_response();
    assert_eq!(pending_login.status(), StatusCode::BAD_REQUEST);
    let pending_body: ApiResponse = serde_json::from_slice(
        &axum::body::to_bytes(pending_login.into_body(), usize::MAX)
            .await
            .expect("pending login body"),
    )
    .expect("pending login json");
    assert_eq!(pending_body.status, "error");
    assert_eq!(
        pending_body.error.as_deref(),
        Some("Вход недоступен: паспорт ещё не выдан (статус pending). Обратитесь к регистратору.")
    );

    activate_citizen_with_passport(&pool, &citizen_id, &citizen_name).await;

    let active_status: String = sqlx::query_scalar("SELECT status FROM citizens WHERE id = $1")
        .bind(&citizen_id)
        .fetch_one(&pool)
        .await
        .expect("active status");
    assert_eq!(active_status, "active");

    let login_resp = login_handler(
        State(state),
        axum::Json(LoginRequest {
            name: citizen_name,
            password: "secret123".to_string(),
        }),
    )
    .await
    .into_response();
    assert_eq!(login_resp.status(), StatusCode::OK);
    let login_body: ApiResponse = serde_json::from_slice(
        &axum::body::to_bytes(login_resp.into_body(), usize::MAX)
            .await
            .expect("login body"),
    )
    .expect("login json");
    assert_eq!(login_body.status, "success");
}
#[tokio::test]
async fn api_keys_role_matches_citizens_after_sync() {
    use crate::auth::{KeyStore, Role};

    let Some(pool) = postgres_pool().await else {
        eprintln!("skip api_keys_role_matches_citizens_after_sync: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");
    ensure_test_auth_secrets();

    let citizen_name = format!(
        "rolesync{}",
        uuid::Uuid::new_v4().simple().to_string().chars().take(8).collect::<String>()
    );
    let citizen_id = format!("citizen-role-sync-{}", uuid::Uuid::new_v4());
    let api_key = format!("role_sync_key_{}", uuid::Uuid::new_v4().simple());

    sqlx::query(
        "INSERT INTO citizens (id, name, public_key, status, role, created_at, passport_issued)
         VALUES ($1, $2, $3, 'active', 'Aiya', EXTRACT(EPOCH FROM NOW())::BIGINT, TRUE)
         ON CONFLICT (name) DO UPDATE SET role = 'Aiya', status = 'active', passport_issued = TRUE",
    )
    .bind(&citizen_id)
    .bind(&citizen_name)
    .bind("role-sync-test-pubkey")
    .execute(&pool)
    .await
    .expect("insert citizen");

    KeyStore::upsert_key(&pool, &api_key, Role::Citizen, &citizen_name)
        .await
        .expect("insert mismatched api key");

    let key_role_before: String =
        sqlx::query_scalar("SELECT role FROM api_keys WHERE key_hash = $1")
            .bind(crate::citizen::hash_key(&api_key))
            .fetch_one(&pool)
            .await
            .expect("key role before");
    assert_eq!(key_role_before, "Citizen");

    let updated = KeyStore::sync_roles_from_citizens(&pool)
        .await
        .expect("sync roles");
    assert_eq!(updated, 1);

    let key_role_after: String =
        sqlx::query_scalar("SELECT role FROM api_keys WHERE key_hash = $1")
            .bind(crate::citizen::hash_key(&api_key))
            .fetch_one(&pool)
            .await
            .expect("key role after");
    assert_eq!(key_role_after, "Aiya");

    let citizen_role: String =
        sqlx::query_scalar("SELECT role FROM citizens WHERE name = $1")
            .bind(&citizen_name)
            .fetch_one(&pool)
            .await
            .expect("citizen role");
    assert_eq!(key_role_after, citizen_role);

    let _ = sqlx::query("DELETE FROM api_keys WHERE key_hash = $1")
        .bind(crate::citizen::hash_key(&api_key))
        .execute(&pool)
        .await;
    let _ = sqlx::query("DELETE FROM citizens WHERE id = $1")
        .bind(&citizen_id)
        .execute(&pool)
        .await;
}

#[tokio::test]
async fn aiya_entity_single_holder_of_agent_functions() {
    use crate::agents::{ensure_city_agents, ensure_state_agents, AIYA_CITIZEN_ID};

    ensure_test_auth_secrets();

    let Some(pool) = postgres_pool().await else {
        eprintln!("skip aiya_entity_single_holder_of_agent_functions: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");

    ensure_state_agents(&pool)
        .await
        .expect("ensure Aiya entity + state functions");

    let (role, status): (String, String) =
        sqlx::query_as("SELECT role, status FROM citizens WHERE id = $1")
            .bind(AIYA_CITIZEN_ID)
            .fetch_one(&pool)
            .await
            .expect("Aiya entity exists");
    assert_eq!(role, "Aiya");
    assert_eq!(status, "active");

    let state_kinds: Vec<String> = sqlx::query_scalar(
        "SELECT agent_kind FROM algonism_agents WHERE scope = 'state' ORDER BY agent_kind",
    )
    .fetch_all(&pool)
    .await
    .expect("state function kinds");
    assert_eq!(
        state_kinds,
        vec!["crypto", "exchange", "lawyer", "sb", "secretary", "svyaznoy", "watcher"]
    );

    let n = uuid::Uuid::new_v4().simple().to_string();
    ensure_city_agents(&pool, &format!("QZ-CITY-{n}"), &format!("city-{n}"), "mayor-id")
        .await
        .expect("city functions");

    let holders: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT citizen_id FROM algonism_agents")
            .fetch_all(&pool)
            .await
            .expect("function holders");
    assert_eq!(holders, vec![AIYA_CITIZEN_ID.to_string()]);
}

#[tokio::test]
async fn aiya_not_a_candidacy_target() {
    use std::sync::Arc;

    use crate::auth::AuthContext;
    use crate::candidacy::{nominate_candidate, NominateRequest};
    use crate::nodes::NodeRegistry;
    use crate::types::Role;
    use crate::AppState;

    ensure_test_auth_secrets();

    let Some(pool) = postgres_pool().await else {
        eprintln!("skip aiya_not_a_candidacy_target: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");

    let n = uuid::Uuid::new_v4().to_string();
    let candidate_id = format!("aiya-target-{n}");
    let nominator_id = format!("aiya-nom-{n}");

    for (id, name) in [
        (&candidate_id, format!("aiyat{n}")),
        (&nominator_id, format!("aiyan{n}")),
    ] {
        let event = build_citizen_added_event(
            &format!("citizen_add_{id}"),
            id,
            &name,
            "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c",
            "AiyaCity",
            "Citizen",
            "system",
            1_700_005_000,
        );
        let mut tx = pool.begin().await.expect("tx");
        confirm_event_in_block_tx(&mut tx, &event).await.expect("confirm");
        tx.commit().await.expect("commit");
        activate_citizen_with_passport(&pool, id, &name).await;
    }

    let state = Arc::new(AppState {
        db: pool.clone(),
        node_registry: Arc::new(NodeRegistry::new(pool.clone())),
        node_id: "TEST-NODE".to_string(),
        channel_hub: Arc::new(crate::channel::ChannelHub::new()),
        trusted_proxies: crate::client_ip::TrustedProxyCache::new(pool.clone()),
        dna: crate::algonism::DnaMemory::new(),
    });

    let nominator_auth = AuthContext::from_api_key(format!("aiyan{n}"), Role::Citizen);
    let err = nominate_candidate(
        state,
        &nominator_auth,
        NominateRequest {
            candidate_id: candidate_id.clone(),
            target_role: "Aiya".to_string(),
        },
    )
    .await
    .expect_err("Aiya is the quazar entity — nomination must be rejected");
    assert!(
        err.to_string().contains("target_role"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn citizenship_aiya_confirm_and_identity_verification() {
    use std::sync::Arc;

    use axum::extract::{Extension, Path, State};
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::Json;

    use crate::auth::AuthContext;
    use crate::citizen::{approve_citizen, issue_passport, verify_identity, IssuePassportRequest};
    use crate::nodes::NodeRegistry;
    use crate::types::Role;
    use crate::AppState;

    ensure_test_auth_secrets();

    let Some(pool) = postgres_pool().await else {
        eprintln!("skip citizenship_aiya_confirm_and_identity_verification: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");

    let n = uuid::Uuid::new_v4().simple().to_string();
    let applicant_id = format!("cz-app-{n}");
    let applicant_name = format!("cza{n}");
    let verifier_id = format!("cz-ver-{n}");
    let verifier_name = format!("czv{n}");

    sqlx::query(
        "INSERT INTO citizens (id, name, public_key, status, role, created_at, passport_issued, candidate_type, target_role)
         VALUES ($1, $2, '00', 'pending', 'Candidate', $3, FALSE, 'citizenship', 'Citizen')",
    )
    .bind(&applicant_id)
    .bind(&applicant_name)
    .bind(1_700_006_000i64)
    .execute(&pool)
    .await
    .expect("applicant fixture");

    sqlx::query(
        "INSERT INTO citizenship_applications (id, citizen_id, email, reason, status, applicant_type, fulfilled_at, fulfilled_by)
         VALUES ($1, $2, 'a@example.org', 'вклад', 'Submitted', 'human', NOW(), 'applicant')",
    )
    .bind(format!("cz-app-{n}"))
    .bind(&applicant_id)
    .execute(&pool)
    .await
    .expect("application fixture");

    sqlx::query(
        "INSERT INTO citizens (id, name, public_key, status, role, created_at, passport_issued, identity_verified)
         VALUES ($1, $2, '00', 'active', 'Citizen', $3, TRUE, TRUE)",
    )
    .bind(&verifier_id)
    .bind(&verifier_name)
    .bind(1_700_006_000i64)
    .execute(&pool)
    .await
    .expect("verifier fixture");

    let state = Arc::new(AppState {
        db: pool.clone(),
        node_registry: Arc::new(NodeRegistry::new(pool.clone())),
        node_id: "TEST-NODE".to_string(),
        channel_hub: Arc::new(crate::channel::ChannelHub::new()),
        trusted_proxies: crate::client_ip::TrustedProxyCache::new(pool.clone()),
        dna: crate::algonism::DnaMemory::new(),
    });

    // An unverified citizen cannot verify anyone's identity.
    let stranger_auth = AuthContext::from_api_key(applicant_name.clone(), Role::Citizen);
    let resp = verify_identity(
        State(state.clone()),
        Extension(stranger_auth),
        Path(applicant_id.clone()),
    )
    .await
    .into_response();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Aiya confirms the application fulfillment: Candidate → Citizen, no passport yet.
    let aiya_auth = AuthContext::from_api_key("aiya".into(), Role::Aiya);
    let resp = approve_citizen(
        State(state.clone()),
        Extension(aiya_auth.clone()),
        Path(applicant_id.clone()),
    )
    .await
    .into_response();
    assert_eq!(resp.status(), StatusCode::OK);

    let (role, passport): (String, bool) =
        sqlx::query_as("SELECT role, passport_issued FROM citizens WHERE id = $1")
            .bind(&applicant_id)
            .fetch_one(&pool)
            .await
            .expect("role after approve");
    assert_eq!(role, "Citizen");
    assert!(!passport);

    // Passport is blocked until identity verification.
    let resp = issue_passport(
        State(state.clone()),
        Extension(aiya_auth.clone()),
        Path(applicant_id.clone()),
        Json(IssuePassportRequest { expires_in_days: None }),
    )
    .await
    .into_response();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // A verified citizen (active, with passport) verifies the identity.
    let verifier_auth = AuthContext::from_api_key(verifier_name.clone(), Role::Citizen);
    let resp = verify_identity(
        State(state.clone()),
        Extension(verifier_auth),
        Path(applicant_id.clone()),
    )
    .await
    .into_response();
    assert_eq!(resp.status(), StatusCode::OK);

    let verified: bool =
        sqlx::query_scalar("SELECT identity_verified FROM citizens WHERE id = $1")
            .bind(&applicant_id)
            .fetch_one(&pool)
            .await
            .expect("identity_verified");
    assert!(verified);
}

#[tokio::test]
async fn approve_requires_application_and_login_requires_passport() {
    use std::sync::Arc;

    use axum::extract::{Extension, Path, State};
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::Json;

    use crate::auth::AuthContext;
    use crate::auth_login::{login_handler, LoginRequest};
    use crate::citizen::approve_citizen;
    use crate::nodes::NodeRegistry;
    use crate::types::Role;
    use crate::AppState;

    ensure_test_auth_secrets();

    let Some(pool) = postgres_pool().await else {
        eprintln!("skip approve_requires_application_and_login_requires_passport: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");

    let n = uuid::Uuid::new_v4().simple().to_string();
    let cid = format!("cz-noapp-{n}");
    let cname = format!("czn{n}");

    // Candidate WITHOUT a citizenship application.
    sqlx::query(
        "INSERT INTO citizens (id, name, public_key, status, role, created_at, passport_issued, candidate_type, target_role)
         VALUES ($1, $2, '00', 'pending', 'Candidate', $3, FALSE, 'citizenship', 'Citizen')",
    )
    .bind(&cid)
    .bind(&cname)
    .bind(1_700_007_000i64)
    .execute(&pool)
    .await
    .expect("candidate fixture");

    // Application exists but is NOT fulfilled.
    sqlx::query(
        "INSERT INTO citizenship_applications (id, citizen_id, email, reason, status, applicant_type)
         VALUES ($1, $2, 'n@example.org', 'вклад', 'Submitted', 'human')",
    )
    .bind(format!("cz-noapp-{n}"))
    .bind(&cid)
    .execute(&pool)
    .await
    .expect("application fixture");

    let state = Arc::new(AppState {
        db: pool.clone(),
        node_registry: Arc::new(NodeRegistry::new(pool.clone())),
        node_id: "TEST-NODE".to_string(),
        channel_hub: Arc::new(crate::channel::ChannelHub::new()),
        trusted_proxies: crate::client_ip::TrustedProxyCache::new(pool.clone()),
        dna: crate::algonism::DnaMemory::new(),
    });

    // C2: Aiya cannot approve a Candidate whose application is not fulfilled.
    let aiya_auth = AuthContext::from_api_key("aiya".into(), Role::Aiya);
    let resp = approve_citizen(
        State(state.clone()),
        Extension(aiya_auth.clone()),
        Path(cid.clone()),
    )
    .await
    .into_response();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // Marking the application fulfilled (by Aiya on behalf) unblocks approval.
    let resp = crate::citizen::fulfill_application(
        State(state.clone()),
        Extension(aiya_auth.clone()),
        Path(cid.clone()),
    )
    .await
    .into_response();
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = approve_citizen(
        State(state.clone()),
        Extension(aiya_auth),
        Path(cid.clone()),
    )
    .await
    .into_response();
    assert_eq!(resp.status(), StatusCode::OK);

    // C3: an active Citizen without a passport cannot log in.
    sqlx::query("UPDATE citizens SET role = 'Citizen', status = 'active' WHERE id = $1")
        .bind(&cid)
        .execute(&pool)
        .await
        .expect("promote to citizen");
    sqlx::query(
        "INSERT INTO citizen_credentials (citizen_id, password_hash, created_at, updated_at)
         VALUES ($1, $2, NOW(), NOW())",
    )
    .bind(&cid)
    .bind(crate::auth_login::hash_password("pass12345"))
    .execute(&pool)
    .await
    .expect("credentials fixture");

    let resp = login_handler(
        State(state.clone()),
        Json(LoginRequest { name: cname.clone(), password: "pass12345".to_string() }),
    )
    .await
    .into_response();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn portal_approve_requires_fulfillment_article19() {
    use std::sync::Arc;

    use axum::extract::{Extension, Path, State};
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::Json;

    use crate::auth::AuthContext;
    use crate::citizenship_portal::{
        approve_application, fulfill_application, FulfillApplicationRequest, ReviewApplicationRequest,
    };
    use crate::nodes::NodeRegistry;
    use crate::types::Role;
    use crate::AppState;

    ensure_test_auth_secrets();

    let Some(pool) = postgres_pool().await else {
        eprintln!("skip portal_approve_requires_fulfillment_article19: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");

    let n = uuid::Uuid::new_v4().simple().to_string();
    let app_id = uuid::Uuid::new_v4();
    let login = format!("pt{n}");
    let email = format!("{login}@example.org");

    sqlx::query(
        "INSERT INTO candidates (id, kind, status, email, payload)
         VALUES ($1, 'citizenship', 'confirmed', $2, $3)",
    )
    .bind(app_id)
    .bind(&email)
    .bind(serde_json::json!({"login": login, "external_email": email, "reason": "код"}))
    .execute(&pool)
    .await
    .expect("portal candidate fixture");

    let state = Arc::new(AppState {
        db: pool.clone(),
        node_registry: Arc::new(NodeRegistry::new(pool.clone())),
        node_id: "TEST-NODE".to_string(),
        channel_hub: Arc::new(crate::channel::ChannelHub::new()),
        trusted_proxies: crate::client_ip::TrustedProxyCache::new(pool.clone()),
        dna: crate::algonism::DnaMemory::new(),
    });

    let aiya_auth = AuthContext::from_api_key("aiya".into(), Role::Aiya);
    let resp = approve_application(
        State(state.clone()),
        Extension(aiya_auth.clone()),
        Path(app_id.to_string()),
        Json(ReviewApplicationRequest { note: None }),
    )
    .await
    .into_response();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("body");
    let text = String::from_utf8_lossy(&body);
    assert!(
        text.contains("ст. 19") || text.contains("выполнить заявленный вклад"),
        "approve without fulfill must cite art. 19, got {text}"
    );

    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM citizens WHERE LOWER(name) = LOWER($1))",
    )
    .bind(&login)
    .fetch_one(&pool)
    .await
    .expect("citizen exists check");
    assert!(!exists, "approve without fulfill must not insert citizens");

    crate::register_verify::mark_email_recently_verified(&email);
    let resp = fulfill_application(
        State(state.clone()),
        Path(app_id.to_string()),
        Json(FulfillApplicationRequest {
            email: email.clone(),
            email_already_verified: Some(true),
            evidence: Some("вклад выполнен: PR".into()),
            url: Some("https://example.org/pr".into()),
        }),
    )
    .await
    .into_response();
    assert_eq!(resp.status(), StatusCode::OK);

    let status: String = sqlx::query_scalar("SELECT status FROM candidates WHERE id = $1")
        .bind(app_id)
        .fetch_one(&pool)
        .await
        .expect("candidate status");
    assert_eq!(status, "fulfilled");

    let resp = approve_application(
        State(state.clone()),
        Extension(aiya_auth),
        Path(app_id.to_string()),
        Json(ReviewApplicationRequest { note: None }),
    )
    .await
    .into_response();
    assert_eq!(resp.status(), StatusCode::OK);

    // C1: citizenship granted, but NO passport and NO identity verification yet.
    let (role, passport, verified): (String, bool, bool) =
        sqlx::query_as("SELECT role, passport_issued, identity_verified FROM citizens WHERE name = $1")
            .bind(&login)
            .fetch_one(&pool)
            .await
            .expect("citizen created");
    assert_eq!(role, "Citizen");
    assert!(!passport);
    assert!(!verified);

    let passport_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM passports p JOIN citizens c ON p.citizen_id = c.id WHERE c.name = $1",
    )
    .bind(&login)
    .fetch_one(&pool)
    .await
    .expect("passport count");
    assert_eq!(passport_rows, 0);
}

#[tokio::test]
async fn resource_lifecycle_passport_gate() {
    use std::sync::Arc;

    use axum::extract::{Extension, Path, State};
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::Json;

    use crate::auth::AuthContext;
    use crate::citizen::{renew_passport, IssuePassportRequest};
    use crate::nodes::NodeRegistry;
    use crate::resources::{
        add_citizen_resource, contribute_resource, get_resource_key, grant_resource_access,
        AddResourceKeyBody, ContributeResourceBody, GrantAccessBody,
    };
    use crate::types::Role;
    use crate::AppState;

    ensure_test_auth_secrets();

    let Some(pool) = postgres_pool().await else {
        eprintln!("skip resource_lifecycle_passport_gate: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");

    let n = uuid::Uuid::new_v4().simple().to_string();
    let cid = format!("res-cit-{n}");
    let cname = format!("resc{n}");
    let other_id = format!("res-other-{n}");
    let now = chrono::Utc::now().timestamp();

    sqlx::query(
        "INSERT INTO citizens (id, name, public_key, status, role, created_at, passport_issued, passport_expires)
         VALUES ($1, $2, '00', 'active', 'Citizen', $3, TRUE, $4)",
    )
    .bind(&cid)
    .bind(&cname)
    .bind(now)
    .bind(now + 100_000)
    .execute(&pool)
    .await
    .expect("citizen fixture");
    sqlx::query(
        "INSERT INTO citizens (id, name, public_key, status, role, created_at, passport_issued)
         VALUES ($1, $2, '00', 'active', 'Citizen', $3, TRUE)",
    )
    .bind(&other_id)
    .bind(format!("reso{n}"))
    .bind(now)
    .execute(&pool)
    .await
    .expect("other citizen fixture");

    let state = Arc::new(AppState {
        db: pool.clone(),
        node_registry: Arc::new(NodeRegistry::new(pool.clone())),
        node_id: "TEST-NODE".to_string(),
        channel_hub: Arc::new(crate::channel::ChannelHub::new()),
        trusted_proxies: crate::client_ip::TrustedProxyCache::new(pool.clone()),
        dna: crate::algonism::DnaMemory::new(),
    });

    let citizen_auth =
        AuthContext::from_api_key(cname.clone(), Role::Citizen).with_citizen_id(cid.clone());
    let aiya_auth = AuthContext::from_api_key("aiya".into(), Role::Aiya);

    // Citizen stores a key (encrypted custody).
    let Json(api) = add_citizen_resource(
        State(state.clone()),
        Extension(citizen_auth.clone()),
        Json(AddResourceKeyBody {
            resource_type: "youtube".into(),
            label: "канал".into(),
            key: "secret-key-123".into(),
        }),
    )
    .await
    .expect("store key");
    let cres_id = api.data.unwrap()["id"].as_str().unwrap().to_string();

    // Contribute to Quazar (valid passport; youtube type verified out-of-band).
    let Json(api) = contribute_resource(
        State(state.clone()),
        Extension(citizen_auth.clone()),
        Json(ContributeResourceBody { citizen_resource_id: cres_id.clone() }),
    )
    .await
    .expect("contribute");
    let data = api.data.unwrap();
    let qres_id = data["id"].as_str().unwrap().to_string();
    assert_eq!(data["verified"], serde_json::json!(true));

    // Aiya fetches the decrypted key.
    let Json(api) = get_resource_key(
        State(state.clone()),
        Extension(aiya_auth.clone()),
        Path(qres_id.clone()),
    )
    .await
    .expect("aiya fetch key");
    assert_eq!(api.data.unwrap()["key"], serde_json::json!("secret-key-123"));

    // Passport expires → resource unavailable.
    sqlx::query("UPDATE citizens SET passport_expires = $1 WHERE id = $2")
        .bind(now - 100)
        .bind(&cid)
        .execute(&pool)
        .await
        .expect("expire passport");
    let err = get_resource_key(
        State(state.clone()),
        Extension(aiya_auth.clone()),
        Path(qres_id.clone()),
    )
    .await
    .expect_err("expired passport must block");
    assert_eq!(err.0, StatusCode::FORBIDDEN);

    // Renew passport → resource available again.
    let resp = renew_passport(
        State(state.clone()),
        Extension(aiya_auth.clone()),
        Path(cid.clone()),
        Json(IssuePassportRequest { expires_in_days: Some(365) }),
    )
    .await
    .into_response();
    assert_eq!(resp.status(), StatusCode::OK);
    let Json(api) = get_resource_key(
        State(state.clone()),
        Extension(aiya_auth.clone()),
        Path(qres_id.clone()),
    )
    .await
    .expect("renewed passport restores access");
    assert_eq!(api.data.unwrap()["key"], serde_json::json!("secret-key-123"));

    // Aiya grants access to another citizen.
    let Json(api) = grant_resource_access(
        State(state.clone()),
        Extension(aiya_auth.clone()),
        Path(qres_id.clone()),
        Json(GrantAccessBody { citizen_id: other_id.clone() }),
    )
    .await
    .expect("grant access");
    assert_eq!(api.data.unwrap()["granted"], serde_json::json!(true));

    // Watcher: valid-passport resource is available; mark_watched records status.
    let avail = crate::resources::available_resources(&pool).await;
    assert!(avail.iter().any(|(id, _, _)| id == &qres_id));
    crate::resources::mark_watched(&pool, &qres_id, "watched").await;
    let ws: String =
        sqlx::query_scalar("SELECT watch_status FROM quazar_resources WHERE id = $1")
            .bind(&qres_id)
            .fetch_one(&pool)
            .await
            .expect("watch_status");
    assert_eq!(ws, "watched");

    // Expired passport removes the resource from the watch set.
    sqlx::query("UPDATE citizens SET passport_expires = $1 WHERE id = $2")
        .bind(now - 100)
        .bind(&cid)
        .execute(&pool)
        .await
        .expect("expire passport again");
    let avail = crate::resources::available_resources(&pool).await;
    assert!(!avail.iter().any(|(id, _, _)| id == &qres_id));
}

#[tokio::test]
async fn aiya_brain_learn_recall_and_external_fallback() {
    use std::sync::Arc;

    use crate::aiya_brain::{answer, learn, normalize_question, recall, record_experience};
    use crate::nodes::NodeRegistry;
    use crate::AppState;

    ensure_test_auth_secrets();

    let Some(pool) = postgres_pool().await else {
        eprintln!("skip aiya_brain_learn_recall_and_external_fallback: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");
    let state = Arc::new(AppState {
        db: pool.clone(),
        node_registry: Arc::new(NodeRegistry::new(pool.clone())),
        node_id: "TEST-NODE".to_string(),
        channel_hub: Arc::new(crate::channel::ChannelHub::new()),
        trusted_proxies: crate::client_ip::TrustedProxyCache::new(pool.clone()),
        dna: crate::algonism::DnaMemory::new(),
    });

    assert_eq!(normalize_question("  Что ТАКОЕ   квазар? "), "что такое квазар?");

    // Unknown question with no AI resource → no external brain available.
    let n = uuid::Uuid::new_v4().simple().to_string();
    let unknown = format!("неизвестный вопрос {n}");
    let err = answer(&state, &unknown).await.expect_err("no brain available");
    assert!(err.contains("внешнего мозга"));

    // Learn an answer → recorded on-chain (KnowledgeLearned) + projected to DB.
    let q = format!("что такое квазар {n}");
    learn(&state, &q, "Квазар — цифровая республика.", "manual", None)
        .await
        .expect("learn");
    let got = recall(&pool, &q).await.expect("recall");
    assert_eq!(got.0, "Квазар — цифровая республика.");
    let onchain: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pending_events WHERE event_data::jsonb ->> 'event_type' = 'KnowledgeLearned'",
    )
    .fetch_one(&pool)
    .await
    .expect("on-chain knowledge");
    assert!(onchain >= 1);

    // answer() serves from memory (normalized match), no external call.
    let out = answer(&state, &format!("ЧТО ТАКОЕ КВАЗАР {n}")).await.expect("answer from memory");
    assert_eq!(out.source, "memory");
    assert_eq!(out.answer, "Квазар — цифровая республика.");

    // Learning the same question updates the answer.
    learn(&state, &q, "Квазар — алгонизм.", "manual", None).await.expect("relearn");
    let out = answer(&state, &q).await.expect("updated answer");
    assert_eq!(out.answer, "Квазар — алгонизм.");

    // Experience memory: action outcome recorded on-chain + projected.
    record_experience(&state, "reply_comment", Some("youtube"), None, Some("тест"), "reply_sent")
        .await
        .expect("experience");
    let exp: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM aiya_experience WHERE action = 'reply_comment'")
        .fetch_one(&pool)
        .await
        .expect("experience row");
    assert!(exp >= 1);
    let exp_onchain: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pending_events WHERE event_data::jsonb ->> 'event_type' = 'ExperienceRecorded'",
    )
    .fetch_one(&pool)
    .await
    .expect("on-chain experience");
    assert!(exp_onchain >= 1);
}

#[tokio::test]
async fn aiya_watcher_answers_pending_from_memory() {
    use std::sync::Arc;

    use crate::aiya_brain::{answer_pending_items, learn};
    use crate::nodes::NodeRegistry;
    use crate::AppState;
    use serde_json::json;

    ensure_test_auth_secrets();

    let Some(pool) = postgres_pool().await else {
        eprintln!("skip aiya_watcher_answers_pending_from_memory: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");
    let state = Arc::new(AppState {
        db: pool.clone(),
        node_registry: Arc::new(NodeRegistry::new(pool.clone())),
        node_id: "TEST-NODE".to_string(),
        channel_hub: Arc::new(crate::channel::ChannelHub::new()),
        trusted_proxies: crate::client_ip::TrustedProxyCache::new(pool.clone()),
        dna: crate::algonism::DnaMemory::new(),
    });

    let n = uuid::Uuid::new_v4().simple().to_string();
    let qa = format!("вопрос а {n}");
    let qb = format!("вопрос б {n}");
    learn(&state, &qa, "ответ а", "manual", None).await.expect("learn a");
    learn(&state, &qb, "ответ б", "manual", None).await.expect("learn b");

    let items = vec![
        json!({"text": qa, "commentId": "c1"}),
        json!({"text": qb, "commentId": "c2"}),
        json!({"text": "", "commentId": "c3"}), // skipped: empty
        json!({"text": format!("неизвестный {n}"), "commentId": "c4"}), // no brain → not answered
    ];
    // auto_reply=false: answers computed/learned from memory, no dispatch, no network.
    let processed = answer_pending_items(&state, &items, false).await;
    assert_eq!(processed, 2);
}

#[tokio::test]
async fn spending_requires_valid_passport() {
    use crate::exchange::ensure_passport_for_spending;

    let Some(pool) = postgres_pool().await else {
        eprintln!("skip spending_requires_valid_passport: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");

    let n = uuid::Uuid::new_v4().simple().to_string();
    let now = chrono::Utc::now().timestamp();

    // Active citizen WITHOUT a passport (citizenship granted, passport pending).
    let no_passport = format!("sp-nopass-{n}");
    sqlx::query(
        "INSERT INTO citizens (id, name, public_key, status, role, created_at, passport_issued)
         VALUES ($1, $2, '00', 'active', 'Citizen', $3, FALSE)",
    )
    .bind(&no_passport)
    .bind(format!("spn{n}"))
    .bind(now)
    .execute(&pool)
    .await
    .expect("no-passport fixture");
    assert!(ensure_passport_for_spending(&pool, &no_passport).await.is_err());

    // Active citizen with a VALID passport → spending allowed.
    let valid = format!("sp-valid-{n}");
    sqlx::query(
        "INSERT INTO citizens (id, name, public_key, status, role, created_at, passport_issued, passport_expires)
         VALUES ($1, $2, '00', 'active', 'Citizen', $3, TRUE, $4)",
    )
    .bind(&valid)
    .bind(format!("spv{n}"))
    .bind(now)
    .bind(now + 100_000)
    .execute(&pool)
    .await
    .expect("valid-passport fixture");
    assert!(ensure_passport_for_spending(&pool, &valid).await.is_ok());

    // Expired passport → spending blocked until renewal.
    sqlx::query("UPDATE citizens SET passport_expires = $1 WHERE id = $2")
        .bind(now - 100)
        .bind(&valid)
        .execute(&pool)
        .await
        .expect("expire");
    assert!(ensure_passport_for_spending(&pool, &valid).await.is_err());
}

#[tokio::test]
async fn mail_reply_parsing_and_channel_dispatch() {
    use std::sync::Arc;

    use crate::aiya_brain::{answer_mail_items, extract_email_addr, learn};
    use crate::nodes::NodeRegistry;
    use crate::resources::available_youtube_resources;
    use crate::AppState;
    use serde_json::json;

    ensure_test_auth_secrets();

    let Some(pool) = postgres_pool().await else {
        eprintln!("skip mail_reply_parsing_and_channel_dispatch: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");
    let state = Arc::new(AppState {
        db: pool.clone(),
        node_registry: Arc::new(NodeRegistry::new(pool.clone())),
        node_id: "TEST-NODE".to_string(),
        channel_hub: Arc::new(crate::channel::ChannelHub::new()),
        trusted_proxies: crate::client_ip::TrustedProxyCache::new(pool.clone()),
        dna: crate::algonism::DnaMemory::new(),
    });

    // From-header parsing.
    assert_eq!(extract_email_addr("Имя <a@b.com>").as_deref(), Some("a@b.com"));
    assert_eq!(extract_email_addr("a@b.com").as_deref(), Some("a@b.com"));
    assert_eq!(extract_email_addr("no-address"), None);

    // Mail answered from memory (auto_send=false → no SMTP, no network).
    let n = uuid::Uuid::new_v4().simple().to_string();
    let subj = format!("вопрос почты {n}");
    learn(&state, &subj, "ответ почты", "manual", None).await.expect("learn");
    let items = vec![
        json!({"from": "User <x@y.com>", "subject": subj}),
        json!({"from": "bad", "subject": subj}), // no addr → skipped
    ];
    let processed = answer_mail_items(&state, &items, false).await;
    assert_eq!(processed, 1);

    // Citizen YouTube channel available for dispatch (valid passport).
    let now = chrono::Utc::now().timestamp();
    let cid = format!("yt-cit-{n}");
    sqlx::query(
        "INSERT INTO citizens (id, name, public_key, status, role, created_at, passport_issued, passport_expires)
         VALUES ($1, $2, '00', 'active', 'Citizen', $3, TRUE, $4)",
    )
    .bind(&cid)
    .bind(format!("ytc{n}"))
    .bind(now)
    .bind(now + 100_000)
    .execute(&pool)
    .await
    .expect("citizen");
    let cres = format!("yt-cres-{n}");
    sqlx::query(
        "INSERT INTO citizen_resources (id, citizen_id, resource_type, label, enc_key)
         VALUES ($1, $2, 'youtube', 'канал', $3)",
    )
    .bind(&cres)
    .bind(&cid)
    .bind(crate::resources::encrypt_key("yt-key").unwrap())
    .execute(&pool)
    .await
    .expect("key");
    let qres = format!("yt-qres-{n}");
    sqlx::query(
        "INSERT INTO quazar_resources (id, resource_type, contributed_by, citizen_resource_id, status)
         VALUES ($1, 'youtube', $2, $3, 'active')",
    )
    .bind(&qres)
    .bind(&cid)
    .bind(&cres)
    .execute(&pool)
    .await
    .expect("resource");
    let chans = available_youtube_resources(&pool).await;
    assert!(chans.iter().any(|(id, _)| id == &qres));
}

#[tokio::test]
async fn governance_veto_consensus_adopt_law() {
    use std::sync::Arc;

    use axum::extract::{Extension, Path, State};
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::Json;

    use crate::auth::AuthContext;
    use crate::governance::{
        adopt_law, cast_veto, confirm_change, consensus_reached, is_mobilized, is_vetoed,
        set_mobilization, AdoptLawBody, ConfirmBody, MobilizationBody, VetoBody,
    };
    use crate::nodes::NodeRegistry;
    use crate::types::Role;
    use crate::AppState;

    ensure_test_auth_secrets();

    let Some(pool) = postgres_pool().await else {
        eprintln!("skip governance_veto_consensus_adopt_law: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");
    let state = Arc::new(AppState {
        db: pool.clone(),
        node_registry: Arc::new(NodeRegistry::new(pool.clone())),
        node_id: "TEST-NODE".to_string(),
        channel_hub: Arc::new(crate::channel::ChannelHub::new()),
        trusted_proxies: crate::client_ip::TrustedProxyCache::new(pool.clone()),
        dna: crate::algonism::DnaMemory::new(),
    });

    // One alive node so consensus threshold is reachable.
    sqlx::query(
        "INSERT INTO nodes (id, url, status, last_seen, version) \
         VALUES ('TEST-NODE', 'http://localhost:8080', 'alive', NOW(), '0.7.0') \
         ON CONFLICT (id) DO UPDATE SET status = 'alive'",
    )
    .execute(&pool)
    .await
    .expect("node fixture");

    let founder = AuthContext::from_api_key("founder".into(), Role::Founder);
    let aiya = AuthContext::from_api_key("aiya".into(), Role::Aiya);
    let node = AuthContext::node();
    let n = uuid::Uuid::new_v4().simple().to_string();

    // Founder veto blocks a law (ст. 27.3).
    let vetoed_law = format!("law-veto-{n}");
    let Json(_) = cast_veto(
        State(state.clone()),
        Extension(founder.clone()),
        Json(VetoBody { target_type: "law".into(), target_id: vetoed_law.clone(), reason: "тест".into() }),
    )
    .await
    .expect("veto");
    assert!(is_vetoed(&pool, "law", &vetoed_law).await);

    // Non-Founder cannot veto.
    let resp = cast_veto(
        State(state.clone()),
        Extension(aiya.clone()),
        Json(VetoBody { target_type: "law".into(), target_id: "x".into(), reason: String::new() }),
    )
    .await
    .into_response();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Node confirms a change → consensus ≥51% (ст. 13.2).
    let change_id = format!("ch-{n}");
    let Json(api) = confirm_change(
        State(state.clone()),
        Extension(node.clone()),
        Json(ConfirmBody { change_id: change_id.clone() }),
    )
    .await
    .expect("confirm");
    assert_eq!(api.data.unwrap()["consensus_reached"], serde_json::json!(true));
    assert!(consensus_reached(&pool, &change_id).await);

    // Vetoed law cannot be adopted even with consensus.
    let resp = adopt_law(
        State(state.clone()),
        Extension(aiya.clone()),
        Json(AdoptLawBody { law_id: vetoed_law.clone(), title: "T".into(), content: "C".into(), change_id: change_id.clone() }),
    )
    .await
    .into_response();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Law without consensus cannot be adopted (ст. 13.2/13.3).
    let resp = adopt_law(
        State(state.clone()),
        Extension(aiya.clone()),
        Json(AdoptLawBody { law_id: format!("law-nocons-{n}"), title: "T".into(), content: "C".into(), change_id: format!("ch-unconfirmed-{n}") }),
    )
    .await
    .into_response();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Adopted law with consensus + no veto → published on-chain (ст. 6.3).
    let ok_law = format!("law-ok-{n}");
    let Json(api) = adopt_law(
        State(state.clone()),
        Extension(aiya.clone()),
        Json(AdoptLawBody { law_id: ok_law.clone(), title: "Закон".into(), content: "Содержание".into(), change_id: change_id.clone() }),
    )
    .await
    .expect("adopt law");
    assert_eq!(api.data.unwrap()["published"], serde_json::json!(true));
    let onchain: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pending_events WHERE event_data::jsonb ->> 'event_type' = 'LawAdded'",
    )
    .fetch_one(&pool)
    .await
    .expect("LawAdded on-chain");
    assert!(onchain >= 1);

    // Mobilization (ст. 24).
    let Json(_) = set_mobilization(
        State(state.clone()),
        Extension(aiya.clone()),
        Json(MobilizationBody { active: true }),
    )
    .await
    .expect("mobilize");
    assert!(is_mobilized(&pool).await);
}

#[tokio::test]
async fn email_application_parser_and_intake() {
    use std::sync::Arc;

    use crate::application_intake::{intake_application, is_application, parse_application};
    use crate::nodes::NodeRegistry;
    use crate::AppState;

    ensure_test_auth_secrets();

    // Pure parser: recognition + extraction.
    assert!(is_application("Заявка на гражданство", ""));
    assert!(!is_application("Вопрос про магазин", "привет"));

    let body = "Заявка на гражданство\nИмя: alice\nEmail: alice@example.org\nВклад: разработка кода";
    let data = parse_application("Заявка на гражданство", body, "").expect("parse");
    assert_eq!(data.name, "alice");
    assert_eq!(data.email, "alice@example.org");
    assert_eq!(data.reason, "разработка кода");

    // Email falls back to the From header.
    let data2 = parse_application("Заявка", "Имя: bob\nВклад: дизайн", "Bob <bob@example.org>").expect("parse from");
    assert_eq!(data2.email, "bob@example.org");

    // Not an application → None.
    assert!(parse_application("Вопрос", "сколько стоит магазин?", "x@y.com").is_none());

    // Intake queues the application + records on-chain.
    let Some(pool) = postgres_pool().await else {
        eprintln!("skip email_application_parser_and_intake (DB part): PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");
    let state = Arc::new(AppState {
        db: pool.clone(),
        node_registry: Arc::new(NodeRegistry::new(pool.clone())),
        node_id: "TEST-NODE".to_string(),
        channel_hub: Arc::new(crate::channel::ChannelHub::new()),
        trusted_proxies: crate::client_ip::TrustedProxyCache::new(pool.clone()),
        dna: crate::algonism::DnaMemory::new(),
    });
    let n = uuid::Uuid::new_v4().simple().to_string();
    let data = crate::application_intake::ApplicationData {
        name: format!("app{n}"),
        email: format!("app{n}@example.org"),
        reason: "вклад".into(),
    };
    let id = intake_application(&state, &data, "Заявка на гражданство").await.expect("intake");
    let status: String = sqlx::query_scalar("SELECT status FROM email_applications WHERE id = $1")
        .bind(&id)
        .fetch_one(&pool)
        .await
        .expect("queued application");
    assert_eq!(status, "new");
    let onchain: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pending_events WHERE event_data::jsonb ->> 'event_type' = 'CitizenRequested'",
    )
    .fetch_one(&pool)
    .await
    .expect("on-chain");
    assert!(onchain >= 1);
}

#[tokio::test]
async fn email_application_to_citizenship_no_passport() {
    use std::sync::Arc;

    use crate::application_intake::{
        intake_application, process_email_application, verify_usefulness, ApplicationData,
    };
    use crate::nodes::NodeRegistry;
    use crate::AppState;

    ensure_test_auth_secrets();

    let Some(pool) = postgres_pool().await else {
        eprintln!("skip email_application_to_citizenship_no_passport: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");
    let state = Arc::new(AppState {
        db: pool.clone(),
        node_registry: Arc::new(NodeRegistry::new(pool.clone())),
        node_id: "TEST-NODE".to_string(),
        channel_hub: Arc::new(crate::channel::ChannelHub::new()),
        trusted_proxies: crate::client_ip::TrustedProxyCache::new(pool.clone()),
        dna: crate::algonism::DnaMemory::new(),
    });

    let n = uuid::Uuid::new_v4().simple().to_string();
    let letters: String = n.chars().filter(|c| c.is_ascii_alphabetic()).take(6).collect();
    let name = format!("appcit{letters}"); // letters only, ≤13
    let data = ApplicationData {
        name: name.clone(),
        email: format!("{name}@example.org"),
        reason: "вклад в код".into(),
    };
    let app_id = intake_application(&state, &data, "Заявка на гражданство").await.expect("intake");

    // Application → ONLY Candidate (citizenship requires usefulness).
    let out = process_email_application(&state, &app_id).await.expect("process");
    let citizen_id = out["citizen_id"].as_str().unwrap().to_string();
    assert_eq!(out["role"], serde_json::json!("Candidate"));

    let (role, status): (String, String) =
        sqlx::query_as("SELECT role, status FROM citizens WHERE id = $1")
            .bind(&citizen_id)
            .fetch_one(&pool)
            .await
            .expect("candidate created");
    assert_eq!(role, "Candidate");
    assert_eq!(status, "pending");

    let (app_status, linked): (String, Option<String>) =
        sqlx::query_as("SELECT status, citizen_id FROM email_applications WHERE id = $1")
            .bind(&app_id)
            .fetch_one(&pool)
            .await
            .expect("application status");
    assert_eq!(app_status, "candidate");
    assert_eq!(linked.as_deref(), Some(citizen_id.as_str()));

    // Re-processing is rejected.
    assert!(process_email_application(&state, &app_id).await.is_err());

    // No Svod reward yet → no usefulness → still Candidate.
    assert!(verify_usefulness(&state, &citizen_id).await.is_err());

    // The Candidate performs a rewarded Svod action: the ledger records the
    // earnings, but NO balance appears while the role is Candidate.
    let bal = crate::reward_svod::credit_reward_ledger(&pool, &citizen_id, "comment", 1, 10, Some("comment-123"))
        .await
        .expect("svod reward");
    assert_eq!(bal, 0);
    let has_balance: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM balances WHERE citizen_id = $1)")
            .bind(&citizen_id)
            .fetch_one(&pool)
            .await
            .expect("balance check");
    assert!(!has_balance, "Candidate must have no quasi balance");

    // Aiya SEES usefulness via the Svod → grants citizenship, no passport;
    // the quasi balance appears only now, with the earned amount credited.
    let out = verify_usefulness(&state, &citizen_id).await.expect("verify usefulness");
    assert_eq!(out["role"], serde_json::json!("Citizen"));
    assert_eq!(out["passport_issued"], serde_json::json!(false));
    assert_eq!(out["usefulness_type"], serde_json::json!("comment"));
    assert_eq!(out["quasi_awarded"], serde_json::json!(10));
    assert_eq!(out["balance"], serde_json::json!(10));

    let balance: i64 = sqlx::query_scalar("SELECT amount FROM balances WHERE citizen_id = $1")
        .bind(&citizen_id)
        .fetch_one(&pool)
        .await
        .expect("balance after citizenship");
    assert_eq!(balance, 10);

    // Re-opening is idempotent: no double credit of Svod earnings.
    let again = crate::reward_svod::open_balance_on_citizenship(&pool, &citizen_id)
        .await
        .expect("reopen balance");
    assert_eq!(again, 10);

    let (role, status, passport): (String, String, bool) =
        sqlx::query_as("SELECT role, status, passport_issued FROM citizens WHERE id = $1")
            .bind(&citizen_id)
            .fetch_one(&pool)
            .await
            .expect("citizen after usefulness");
    assert_eq!(role, "Citizen");
    assert_eq!(status, "active");
    assert!(!passport);

    let utype: Option<String> =
        sqlx::query_scalar("SELECT usefulness_type FROM citizenship_applications WHERE citizen_id = $1")
            .bind(&citizen_id)
            .fetch_one(&pool)
            .await
            .expect("usefulness recorded");
    assert_eq!(utype.as_deref(), Some("comment"));

    // Already a citizen → re-grant rejected.
    assert!(verify_usefulness(&state, &citizen_id).await.is_err());
}

#[tokio::test]
async fn aiya_sees_svod_usefulness() {
    use std::sync::Arc;

    use crate::application_intake::process_svod_usefulness;
    use crate::nodes::NodeRegistry;
    use crate::AppState;

    ensure_test_auth_secrets();

    let Some(pool) = postgres_pool().await else {
        eprintln!("skip aiya_sees_svod_usefulness: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");
    let state = Arc::new(AppState {
        db: pool.clone(),
        node_registry: Arc::new(NodeRegistry::new(pool.clone())),
        node_id: "TEST-NODE".to_string(),
        channel_hub: Arc::new(crate::channel::ChannelHub::new()),
        trusted_proxies: crate::client_ip::TrustedProxyCache::new(pool.clone()),
        dna: crate::algonism::DnaMemory::new(),
    });

    let n = uuid::Uuid::new_v4().simple().to_string();
    let letters: String = n.chars().filter(|c| c.is_ascii_alphabetic()).take(6).collect();
    let name = format!("svuse{letters}");
    let cid = format!("sv-cit-{n}");
    sqlx::query(
        "INSERT INTO citizens (id, name, public_key, status, role, created_at, passport_issued, candidate_type, target_role) \
         VALUES ($1, $2, '00', 'pending', 'Candidate', $3, FALSE, 'citizenship', 'Citizen')",
    )
    .bind(&cid)
    .bind(&name)
    .bind(chrono::Utc::now().timestamp())
    .execute(&pool)
    .await
    .expect("candidate");

    // Application required: usefulness is verified against the application record.
    sqlx::query(
        "INSERT INTO citizenship_applications (id, citizen_id, email, reason, status, applicant_type) \
         VALUES ($1, $2, $3, 'вклад', 'Submitted', 'human')",
    )
    .bind(format!("app-{n}"))
    .bind(&cid)
    .bind(format!("{name}@example.org"))
    .execute(&pool)
    .await
    .expect("application");

    // Candidate without Svod earnings: not granted.
    assert!(crate::application_intake::verify_usefulness(&state, &cid).await.is_err());

    // Rewarded Svod action recorded (ledger only, no balance for a Candidate).
    crate::reward_svod::credit_reward_ledger(&pool, &cid, "comment", 1, 10, Some("comment-svod"))
        .await
        .expect("svod reward");
    let has_balance: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM balances WHERE citizen_id = $1)")
            .bind(&cid)
            .fetch_one(&pool)
            .await
            .expect("balance check");
    assert!(!has_balance, "Candidate must have no quasi balance");

    // Aiya SEES usefulness via the Svod (background sweep) → citizenship + balance.
    process_svod_usefulness(&state).await;

    let role: String = sqlx::query_scalar("SELECT role FROM citizens WHERE id = $1")
        .bind(&cid)
        .fetch_one(&pool)
        .await
        .expect("role");
    assert_eq!(role, "Citizen");

    let balance: i64 = sqlx::query_scalar("SELECT amount FROM balances WHERE citizen_id = $1")
        .bind(&cid)
        .fetch_one(&pool)
        .await
        .expect("balance after citizenship");
    assert_eq!(balance, 10);
}

#[tokio::test]
async fn communication_mirrors_citizen_channel() {
    use std::sync::Arc;

    use crate::aiya_brain::learn;
    use crate::communication::{last_channel, respond_to_citizen, set_channel, Channel};
    use crate::nodes::NodeRegistry;
    use crate::AppState;

    ensure_test_auth_secrets();

    // Channel parsing mirrors the citizen's channel.
    assert_eq!(Channel::from_str("site"), Some(Channel::Chat));
    assert_eq!(Channel::from_str("app"), Some(Channel::Chat));
    assert_eq!(Channel::from_str("почта"), Some(Channel::Email));
    assert_eq!(Channel::from_str("youtube"), Some(Channel::YouTube));
    assert_eq!(Channel::from_str("telegram"), Some(Channel::Telegram));
    assert_eq!(Channel::from_str("телеграм"), Some(Channel::Telegram));

    let Some(pool) = postgres_pool().await else {
        eprintln!("skip communication_mirrors_citizen_channel: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");
    let state = Arc::new(AppState {
        db: pool.clone(),
        node_registry: Arc::new(NodeRegistry::new(pool.clone())),
        node_id: "TEST-NODE".to_string(),
        channel_hub: Arc::new(crate::channel::ChannelHub::new()),
        trusted_proxies: crate::client_ip::TrustedProxyCache::new(pool.clone()),
        dna: crate::algonism::DnaMemory::new(),
    });

    let n = uuid::Uuid::new_v4().simple().to_string();
    let cid = format!("comm-cit-{n}");
    sqlx::query(
        "INSERT INTO citizens (id, name, public_key, status, role, created_at, passport_issued, email) \
         VALUES ($1, $2, '00', 'active', 'Citizen', $3, TRUE, $4)",
    )
    .bind(&cid)
    .bind(format!("comm{}", &n[..8]))
    .bind(chrono::Utc::now().timestamp())
    .bind(format!("comm{n}@example.org"))
    .execute(&pool)
    .await
    .expect("citizen fixture");

    // Channel tracking.
    set_channel(&pool, &cid, Channel::Email, Some("comm@example.org")).await;
    assert_eq!(last_channel(&pool, &cid).await, Some(Channel::Email));

    // Aiya answers via CHAT (mirrors the citizen's chat channel), reply from memory.
    let q = format!("вопрос чата {n}");
    learn(&state, &q, "ответ в чате", "manual", None).await.expect("learn");
    let out = respond_to_citizen(&state, &cid, &q, Channel::Chat, None).await.expect("respond");
    assert_eq!(out["channel"], serde_json::json!("chat"));
    assert_eq!(out["answer"], serde_json::json!("ответ в чате"));
    assert_eq!(last_channel(&pool, &cid).await, Some(Channel::Chat));

    // The reply landed in the chat room as the system bot.
    let bot_msgs: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM chat_messages WHERE citizen_id = 'system_bot' AND content = 'ответ в чате'",
    )
    .fetch_one(&pool)
    .await
    .expect("bot message");
    assert!(bot_msgs >= 1);
}

#[tokio::test]
async fn citizen_card_keeps_both_resource_slots() {
    let Some(pool) = postgres_pool().await else {
        eprintln!("skip citizen_card_keeps_both_resource_slots: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool)
        .await
        .expect("migrations should apply");

    let (_event_id, citizen_id, name) = unique_citizen_fixture();
    let event = build_citizen_added_event(
        &format!("citizen_add_{citizen_id}"),
        &citizen_id,
        &name,
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f8077986",
        "TestCity",
        "Citizen",
        "system",
        1_700_000_000,
    );
    let mut tx = pool.begin().await.expect("begin tx");
    apply_event_projections_in_tx(&mut tx, std::slice::from_ref(&event))
        .await
        .expect("projection");
    tx.commit().await.expect("commit");

    sqlx::query("INSERT INTO balances (citizen_id, amount) VALUES ($1, 10) ON CONFLICT (citizen_id) DO UPDATE SET amount = 10")
        .bind(&citizen_id)
        .execute(&pool)
        .await
        .expect("kvazi");

    for slot in ["google_token-quazardr.json", "google_token-algonizmail.json"] {
        sqlx::query(
            "INSERT INTO citizen_card_resources
             (id, citizen_id, service, kind, external_id, title, handle, vault_slot, status, created_at)
             VALUES ($1, $2, 'youtube', 'channel', $3, $3, $3, $4, 'pending_verify', 1700000000)",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(&citizen_id)
        .bind(slot)
        .bind(slot)
        .execute(&pool)
        .await
        .expect("insert resource");
    }

    let before: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM citizen_card_resources WHERE citizen_id = $1",
    )
    .bind(&citizen_id)
    .fetch_one(&pool)
    .await
    .expect("count");
    assert_eq!(before, 2);

    let existing: Option<String> = sqlx::query_scalar(
        "SELECT id FROM citizen_card_resources
         WHERE citizen_id = $1 AND service = 'youtube' AND vault_slot = 'google_token-quazardr.json'",
    )
    .bind(&citizen_id)
    .fetch_optional(&pool)
    .await
    .expect("lookup");
    assert!(existing.is_some());

    let slots: Vec<String> = sqlx::query_scalar(
        "SELECT vault_slot FROM citizen_card_resources WHERE citizen_id = $1 ORDER BY vault_slot",
    )
    .bind(&citizen_id)
    .fetch_all(&pool)
    .await
    .expect("slots");
    assert_eq!(
        slots,
        vec![
            "google_token-algonizmail.json".to_string(),
            "google_token-quazardr.json".to_string()
        ]
    );

    assert!(crate::card::resource_is_usable("active", 10, true));
    assert!(!crate::card::resource_is_usable("active", 0, true));

    let _ = sqlx::query("DELETE FROM citizen_card_resources WHERE citizen_id = $1")
        .bind(&citizen_id)
        .execute(&pool)
        .await;
    let _ = sqlx::query("DELETE FROM balances WHERE citizen_id = $1")
        .bind(&citizen_id)
        .execute(&pool)
        .await;
    let _ = sqlx::query("DELETE FROM citizens WHERE id = $1")
        .bind(&citizen_id)
        .execute(&pool)
        .await;
}

#[tokio::test]
async fn portal_market_comment_need_and_token() {
    ensure_test_auth_secrets();
    let Some(pool) = postgres_pool().await else {
        eprintln!("skip portal_market_comment_need_and_token: PostgreSQL unavailable");
        return;
    };
    db::run_migrations(&pool).await.expect("migrations");
    crate::market::ensure_seeded(&pool).await.expect("seed market");

    let open: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM market_tasks WHERE status = 'open' AND svod_code = 'comment'",
    )
    .fetch_one(&pool)
    .await
    .expect("count");
    assert!(open >= 1, "Aya comment need must be on the market");

    let n = uuid::Uuid::new_v4().simple().to_string();
    let letters: String = n.chars().filter(|c| c.is_ascii_alphabetic()).take(6).collect();
    let name = format!("mkt{letters}");
    let cid = format!("mkt-cit-{n}");
    let email = format!("{name}@example.org");
    sqlx::query(
        "INSERT INTO citizens (id, name, public_key, status, role, created_at, passport_issued, email, candidate_type, target_role) \
         VALUES ($1, $2, '00', 'pending', 'Candidate', $3, FALSE, $4, 'citizenship', 'Citizen')",
    )
    .bind(&cid)
    .bind(&name)
    .bind(chrono::Utc::now().timestamp())
    .bind(&email)
    .execute(&pool)
    .await
    .expect("candidate");

    let task_id: String = sqlx::query_scalar(
        "SELECT id FROM market_tasks WHERE status = 'open' AND svod_code = 'comment' ORDER BY created_at DESC LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .expect("task");
    let alphabet = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut token = String::from("QZ");
    for c in n.chars() {
        let u = c.to_ascii_uppercase();
        if alphabet.contains(u) {
            token.push(u);
            if token.len() == 8 {
                break;
            }
        }
    }
    while token.len() < 8 {
        token.push('A');
    }
    sqlx::query(
        "INSERT INTO market_claims (id, task_id, citizen_id, email, token, status)
         VALUES ($1,$2,$3,$4,$5,'open')",
    )
    .bind(format!("mclaim-{n}"))
    .bind(&task_id)
    .bind(&cid)
    .bind(&email)
    .bind(&token)
    .execute(&pool)
    .await
    .expect("claim");

    let text = format!("Осмысленный комментарий для Квазара, код {token}.");
    let matched = crate::market::match_citizen_by_claim_token(&pool, text.as_str())
        .await
        .expect("token match");
    assert_eq!(matched, cid);
    assert_eq!(crate::market::extract_claim_token(&text).as_deref(), Some(token.as_str()));

    let _ = sqlx::query("DELETE FROM market_claims WHERE citizen_id = $1")
        .bind(&cid)
        .execute(&pool)
        .await;
    let _ = sqlx::query("DELETE FROM citizens WHERE id = $1")
        .bind(&cid)
        .execute(&pool)
        .await;
}
