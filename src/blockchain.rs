use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};

use crate::models::{Block, Event};
use crate::projection;

fn compute_hash(data: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data.as_bytes());
    format!("{:x}", hasher.finalize())
}

pub fn compute_event_hash(event: &Event) -> String {
    let content = format!(
        "{}{}{}{}{}{}{}{}{}",
        event.event_id,
        event.timestamp,
        event.event_type,
        event.title,
        event.description,
        event.initiator,
        event.previous_hash,
        serde_json::to_string(&event.data).unwrap_or_default(),
        event.public
    );
    compute_hash(&content)
}

fn resolved_event_hash(event: &Event) -> String {
    event
        .hash
        .as_ref()
        .filter(|h| !h.is_empty())
        .cloned()
        .unwrap_or_else(|| compute_event_hash(event))
}

fn events_root(events: &[Event]) -> String {
    let joined: String = events.iter().map(resolved_event_hash).collect();
    compute_hash(&joined)
}

pub fn build_citizen_added_event(
    event_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    public_key: &str,
    birth_place: &str,
    role: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "CitizenAdded".to_string(),
        title: format!("Регистрация гражданина {}", citizen_name),
        description: format!("Добавлен гражданин {} с ролью {}", citizen_name, role),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "citizen_id": citizen_id,
            "citizen_name": citizen_name,
            "public_key": public_key,
            "birth_place": birth_place,
            "role": role,
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_passport_issued_event(
    event_id: &str,
    passport_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    issued_at: i64,
    expires_at: i64,
    home_node_id: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "PassportIssued".to_string(),
        title: format!("Выдача паспорта гражданину {}", citizen_name),
        description: format!("Паспорт {} выдан гражданину {}", passport_id, citizen_name),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "passport_id": passport_id,
            "citizen_id": citizen_id,
            "issued_at": issued_at,
            "expires_at": expires_at,
            "home_node_id": home_node_id,
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_passport_revoked_event(
    event_id: &str,
    passport_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "PassportRevoked".to_string(),
        title: format!("Аннулирование паспорта {}", citizen_name),
        description: format!("Паспорт {} гражданина {} аннулирован", passport_id, citizen_name),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "passport_id": passport_id,
            "citizen_id": citizen_id,
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_citizen_suspended_event(
    event_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "CitizenSuspended".to_string(),
        title: format!("Приостановка гражданина {}", citizen_name),
        description: format!("Статус гражданина {} изменён на suspended", citizen_name),
        initiator: initiator.to_string(),
        data: serde_json::json!({ "citizen_id": citizen_id }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_citizen_restored_event(
    event_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "CitizenRestored".to_string(),
        title: format!("Восстановление гражданина {}", citizen_name),
        description: format!("Статус гражданина {} изменён на active", citizen_name),
        initiator: initiator.to_string(),
        data: serde_json::json!({ "citizen_id": citizen_id }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_citizen_updated_event(
    event_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    status: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "CitizenUpdated".to_string(),
        title: format!("Обновление статуса гражданина {}", citizen_name),
        description: format!("Статус гражданина {} изменён на {}", citizen_name, status),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "citizen_id": citizen_id,
            "status": status,
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_citizen_role_updated_event(
    event_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    role: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "CitizenUpdated".to_string(),
        title: format!("Смена роли гражданина {}", citizen_name),
        description: format!("Роль гражданина {} изменена на {}", citizen_name, role),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "citizen_id": citizen_id,
            "role": role,
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_signed_citizen_public_key_event(
    event_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    public_key: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "CitizenUpdated".to_string(),
        title: format!("Обновление публичного ключа {}", citizen_name),
        description: format!(
            "Гражданин {} зарегистрировал Ed25519 публичный ключ с устройства",
            citizen_name
        ),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "citizen_id": citizen_id,
            "public_key": public_key,
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    })
}

fn signed_pending_event(mut event: Event) -> Event {
    event.hash = Some(compute_event_hash(&event));
    event.signatures = vec![crate::auth::internal_node_signature(
        &event.event_id,
        event.hash.as_deref().unwrap_or(""),
    )];
    event
}

pub fn signed_pending_event_public(event: Event) -> Event {
    signed_pending_event(event)
}


pub fn build_signed_citizen_added_event(
    event_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    public_key: &str,
    birth_place: &str,
    role: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_citizen_added_event(
        event_id,
        citizen_id,
        citizen_name,
        public_key,
        birth_place,
        role,
        initiator,
        timestamp,
    ))
}

pub fn build_signed_passport_issued_event(
    event_id: &str,
    passport_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    issued_at: i64,
    expires_at: i64,
    home_node_id: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_passport_issued_event(
        event_id,
        passport_id,
        citizen_id,
        citizen_name,
        issued_at,
        expires_at,
        home_node_id,
        initiator,
        timestamp,
    ))
}

pub fn build_signed_passport_revoked_event(
    event_id: &str,
    passport_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_passport_revoked_event(
        event_id,
        passport_id,
        citizen_id,
        citizen_name,
        initiator,
        timestamp,
    ))
}

pub fn build_signed_citizen_status_event(
    event_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    status: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    let event = match status {
        "active" => build_citizen_restored_event(
            event_id, citizen_id, citizen_name, initiator, timestamp,
        ),
        "suspended" => build_citizen_suspended_event(
            event_id, citizen_id, citizen_name, initiator, timestamp,
        ),
        other => build_citizen_updated_event(
            event_id, citizen_id, citizen_name, other, initiator, timestamp,
        ),
    };
    signed_pending_event(event)
}

pub fn build_signed_citizen_role_event(
    event_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    role: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_citizen_role_updated_event(
        event_id,
        citizen_id,
        citizen_name,
        role,
        initiator,
        timestamp,
    ))
}

pub fn build_candidate_nominated_event(
    event_id: &str,
    candidacy_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    target_role: &str,
    nominator_id: &str,
    nominator_name: &str,
    threshold: i32,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "CandidateNominated".to_string(),
        title: format!("Кандидатура {} на роль {}", citizen_name, target_role),
        description: format!(
            "Гражданин {} выдвинут на роль {} (порог {} голосов)",
            citizen_name, target_role, threshold
        ),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "candidacy_id": candidacy_id,
            "citizen_id": citizen_id,
            "citizen_name": citizen_name,
            "target_role": target_role,
            "nominator_id": nominator_id,
            "nominator_name": nominator_name,
            "threshold": threshold,
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_signed_candidate_nominated_event(
    event_id: &str,
    candidacy_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    target_role: &str,
    nominator_id: &str,
    nominator_name: &str,
    threshold: i32,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_candidate_nominated_event(
        event_id,
        candidacy_id,
        citizen_id,
        citizen_name,
        target_role,
        nominator_id,
        nominator_name,
        threshold,
        initiator,
        timestamp,
    ))
}

pub fn build_candidate_voted_event(
    event_id: &str,
    candidacy_id: &str,
    voter_id: &str,
    voter_name: &str,
    vote: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "CandidateVoted".to_string(),
        title: format!("Голос за кандидатуру {}", candidacy_id),
        description: format!("{} проголосовал {}", voter_name, vote),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "candidacy_id": candidacy_id,
            "citizen_id": voter_id,
            "citizen_name": voter_name,
            "vote": vote,
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_signed_candidate_voted_event(
    event_id: &str,
    candidacy_id: &str,
    voter_id: &str,
    voter_name: &str,
    vote: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_candidate_voted_event(
        event_id,
        candidacy_id,
        voter_id,
        voter_name,
        vote,
        initiator,
        timestamp,
    ))
}

pub fn build_candidate_approved_event(
    event_id: &str,
    candidacy_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    target_role: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "CandidateApproved".to_string(),
        title: format!("Кандидатура {} утверждена", citizen_name),
        description: format!(
            "Кандидат {} набрал порог голосов для роли {}",
            citizen_name, target_role
        ),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "candidacy_id": candidacy_id,
            "citizen_id": citizen_id,
            "citizen_name": citizen_name,
            "target_role": target_role,
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_signed_candidate_approved_event(
    event_id: &str,
    candidacy_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    target_role: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_candidate_approved_event(
        event_id,
        candidacy_id,
        citizen_id,
        citizen_name,
        target_role,
        initiator,
        timestamp,
    ))
}

pub fn build_candidate_appointed_event(
    event_id: &str,
    candidacy_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    target_role: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "CandidateAppointed".to_string(),
        title: format!("Назначение {} на роль {}", citizen_name, target_role),
        description: format!(
            "Айя назначила {} на роль {}",
            citizen_name, target_role
        ),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "candidacy_id": candidacy_id,
            "citizen_id": citizen_id,
            "citizen_name": citizen_name,
            "target_role": target_role,
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_signed_candidate_appointed_event(
    event_id: &str,
    candidacy_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    target_role: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_candidate_appointed_event(
        event_id,
        candidacy_id,
        citizen_id,
        citizen_name,
        target_role,
        initiator,
        timestamp,
    ))
}

pub fn build_law_proposed_event(
    event_id: &str,
    law_id: &str,
    title: &str,
    description: &str,
    proposer_id: &str,
    proposer_name: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "LawProposed".to_string(),
        title: format!("Инициатива: {title}"),
        description: description.to_string(),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "law_id": law_id,
            "title": title,
            "description": description,
            "proposer_id": proposer_id,
            "proposer_name": proposer_name,
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_signed_law_proposed_event(
    event_id: &str,
    law_id: &str,
    title: &str,
    description: &str,
    proposer_id: &str,
    proposer_name: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_law_proposed_event(
        event_id,
        law_id,
        title,
        description,
        proposer_id,
        proposer_name,
        initiator,
        timestamp,
    ))
}

pub fn build_law_vote_started_event(
    event_id: &str,
    law_id: &str,
    vote_id: &str,
    title: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "LawVoteStarted".to_string(),
        title: format!("Голосование по инициативе: {title}"),
        description: format!("Открыто голосование по законопроекту {law_id}"),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "law_id": law_id,
            "vote_id": vote_id,
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_signed_law_vote_started_event(
    event_id: &str,
    law_id: &str,
    vote_id: &str,
    title: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_law_vote_started_event(
        event_id,
        law_id,
        vote_id,
        title,
        initiator,
        timestamp,
    ))
}

pub fn build_law_vote_result_event(
    event_id: &str,
    law_id: &str,
    vote_id: &str,
    result: &str,
    votes_for: i32,
    votes_against: i32,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "LawVoteResult".to_string(),
        title: format!("Результат голосования: {result}"),
        description: format!(
            "Инициатива {law_id}: за {votes_for}, против {votes_against}"
        ),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "law_id": law_id,
            "vote_id": vote_id,
            "result": result,
            "votes_for": votes_for,
            "votes_against": votes_against,
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_signed_law_vote_result_event(
    event_id: &str,
    law_id: &str,
    vote_id: &str,
    result: &str,
    votes_for: i32,
    votes_against: i32,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_law_vote_result_event(
        event_id,
        law_id,
        vote_id,
        result,
        votes_for,
        votes_against,
        initiator,
        timestamp,
    ))
}

pub fn build_vote_cast_event(
    event_id: &str,
    vote_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    choice: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "VoteCast".to_string(),
        title: format!("Голос {citizen_name}"),
        description: format!("{citizen_name} проголосовал {choice}"),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "vote_id": vote_id,
            "citizen_id": citizen_id,
            "citizen_name": citizen_name,
            "choice": choice,
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_signed_vote_cast_event(
    event_id: &str,
    vote_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    choice: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_vote_cast_event(
        event_id,
        vote_id,
        citizen_id,
        citizen_name,
        choice,
        initiator,
        timestamp,
    ))
}

pub fn build_election_announced_event(
    event_id: &str,
    election_id: &str,
    title: &str,
    target_decision: &str,
    announcer_id: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "ElectionAnnounced".to_string(),
        title: format!("Референдум: {title}"),
        description: format!("Объявлен референдум по решению: {target_decision}"),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "election_id": election_id,
            "title": title,
            "target_decision": target_decision,
            "announcer_id": announcer_id,
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_signed_election_announced_event(
    event_id: &str,
    election_id: &str,
    title: &str,
    target_decision: &str,
    announcer_id: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_election_announced_event(
        event_id,
        election_id,
        title,
        target_decision,
        announcer_id,
        initiator,
        timestamp,
    ))
}

/// Mayor election announced (`ElectionAnnounced` with `kind: "mayor"`).
pub fn build_mayor_election_announced_event(
    event_id: &str,
    election_id: &str,
    city_name: &str,
    created_by: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "ElectionAnnounced".to_string(),
        title: format!("Выборы мэра: {city_name}"),
        description: format!("Объявлены выборы мэра города {city_name}"),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "kind": "mayor",
            "election_id": election_id,
            "city_name": city_name,
            "created_by": created_by,
            "status": "Nominating",
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_signed_mayor_election_announced_event(
    event_id: &str,
    election_id: &str,
    city_name: &str,
    created_by: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_mayor_election_announced_event(
        event_id,
        election_id,
        city_name,
        created_by,
        initiator,
        timestamp,
    ))
}

pub fn build_mayor_election_candidate_event(
    event_id: &str,
    election_id: &str,
    candidate_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    nominated_by: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "ElectionCandidate".to_string(),
        title: format!("Кандидат в мэры: {citizen_name}"),
        description: format!(
            "{citizen_name} номинирован на выборах мэра {election_id}"
        ),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "kind": "mayor",
            "action": "nominate",
            "election_id": election_id,
            "candidate_id": candidate_id,
            "citizen_id": citizen_id,
            "citizen_name": citizen_name,
            "nominated_by": nominated_by,
            "status": "Nominated",
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_signed_mayor_election_candidate_event(
    event_id: &str,
    election_id: &str,
    candidate_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    nominated_by: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_mayor_election_candidate_event(
        event_id,
        election_id,
        candidate_id,
        citizen_id,
        citizen_name,
        nominated_by,
        initiator,
        timestamp,
    ))
}

pub fn build_mayor_election_endorse_event(
    event_id: &str,
    election_id: &str,
    candidate_id: &str,
    endorsement_id: &str,
    endorser_id: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "ElectionCandidate".to_string(),
        title: format!("Поддержка кандидата {candidate_id}"),
        description: format!(
            "Гражданин {endorser_id} поддержал кандидата {candidate_id} на выборах {election_id}"
        ),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "kind": "mayor",
            "action": "endorse",
            "election_id": election_id,
            "candidate_id": candidate_id,
            "endorsement_id": endorsement_id,
            "endorser_id": endorser_id,
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_signed_mayor_election_endorse_event(
    event_id: &str,
    election_id: &str,
    candidate_id: &str,
    endorsement_id: &str,
    endorser_id: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_mayor_election_endorse_event(
        event_id,
        election_id,
        candidate_id,
        endorsement_id,
        endorser_id,
        initiator,
        timestamp,
    ))
}

pub fn build_mayor_election_vote_started_event(
    event_id: &str,
    election_id: &str,
    vote_id: &str,
    round: i32,
    initiator: &str,
    timestamp: i64,
) -> Event {
    let status = if round >= 2 { "Round2" } else { "Round1" };
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "ElectionVoteStarted".to_string(),
        title: format!("Голосование за мэра: тур {round}"),
        description: format!("Открыт тур {round} выборов мэра {election_id}"),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "kind": "mayor",
            "election_id": election_id,
            "vote_id": vote_id,
            "round": round,
            "status": status,
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_signed_mayor_election_vote_started_event(
    event_id: &str,
    election_id: &str,
    vote_id: &str,
    round: i32,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_mayor_election_vote_started_event(
        event_id,
        election_id,
        vote_id,
        round,
        initiator,
        timestamp,
    ))
}

/// Mayor ballot as `VoteCast` with `kind: "mayor"` (choice stays `For` for validator compatibility).
pub fn build_mayor_election_vote_cast_event(
    event_id: &str,
    election_id: &str,
    ballot_id: &str,
    round: i32,
    voter_id: &str,
    voter_name: &str,
    candidate_id: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "VoteCast".to_string(),
        title: format!("Голос на выборах мэра: {voter_name}"),
        description: format!(
            "{voter_name} проголосовал за кандидата {candidate_id} (тур {round})"
        ),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "kind": "mayor",
            "vote_id": election_id,
            "election_id": election_id,
            "ballot_id": ballot_id,
            "citizen_id": voter_id,
            "citizen_name": voter_name,
            "choice": "For",
            "candidate_id": candidate_id,
            "round": round,
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_signed_mayor_election_vote_cast_event(
    event_id: &str,
    election_id: &str,
    ballot_id: &str,
    round: i32,
    voter_id: &str,
    voter_name: &str,
    candidate_id: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_mayor_election_vote_cast_event(
        event_id,
        election_id,
        ballot_id,
        round,
        voter_id,
        voter_name,
        candidate_id,
        initiator,
        timestamp,
    ))
}

pub fn build_mayor_election_vote_result_event(
    event_id: &str,
    election_id: &str,
    vote_id: &str,
    round: i32,
    outcome: &str,
    winner_candidate_id: Option<&str>,
    winner_id: Option<&str>,
    winner_name: Option<&str>,
    advanced_candidate_ids: &[String],
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "ElectionVoteResult".to_string(),
        title: format!("Итог тура {round} выборов мэра"),
        description: format!("Выборы {election_id}: {outcome}"),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "kind": "mayor",
            "election_id": election_id,
            "vote_id": vote_id,
            "round": round,
            "outcome": outcome,
            "winner_candidate_id": winner_candidate_id,
            "winner_id": winner_id,
            "winner_name": winner_name,
            "advanced_candidate_ids": advanced_candidate_ids,
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_signed_mayor_election_vote_result_event(
    event_id: &str,
    election_id: &str,
    vote_id: &str,
    round: i32,
    outcome: &str,
    winner_candidate_id: Option<&str>,
    winner_id: Option<&str>,
    winner_name: Option<&str>,
    advanced_candidate_ids: &[String],
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_mayor_election_vote_result_event(
        event_id,
        election_id,
        vote_id,
        round,
        outcome,
        winner_candidate_id,
        winner_id,
        winner_name,
        advanced_candidate_ids,
        initiator,
        timestamp,
    ))
}

pub fn build_chat_history_added_event(
    event_id: &str,
    archive_id: &str,
    session_id: &str,
    user_id: &str,
    compressed_data_hex: &str,
    original_size: i32,
    compressed_size: i32,
    message_count: i32,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "ChatHistoryAdded".to_string(),
        title: if user_id.starts_with("dlg:") {
            format!("Архив диалога Айи {}", session_id)
        } else {
            format!("Архив общего чата {}", session_id)
        },
        description: format!(
            "Диалог Айи (сеанс {}, owner={}) заархивирован ({} сообщ.)",
            session_id, user_id, message_count
        ),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "archive_id": archive_id,
            "session_id": session_id,
            "user_id": user_id,
            "compressed_data": compressed_data_hex,
            "original_size": original_size,
            "compressed_size": compressed_size,
            "message_count": message_count,
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_mayor_node_launch_requested_event(
    event_id: &str,
    application_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    node_ip: &str,
    sync_peer: &str,
    expires_at: &str,
    city: Option<&str>,
    external_email: Option<&str>,
    initiator: &str,
    timestamp: i64,
) -> Event {
    let mut data = serde_json::json!({
        "application_id": application_id,
        "citizen_id": citizen_id,
        "citizen_name": citizen_name,
        "node_ip": node_ip,
        "sync_peer": sync_peer,
        "expires_at": expires_at,
        "source": "citizen",
        "status": "pending",
        "street": false,
    });
    if let Some(city) = city.map(str::trim).filter(|s| !s.is_empty()) {
        data["city"] = serde_json::json!(city);
    }
    if let Some(email) = external_email.map(str::trim).filter(|s| !s.is_empty()) {
        data["external_email"] = serde_json::json!(email);
    }
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "MayorNodeLaunchRequested".to_string(),
        title: format!("Заявка на запуск узла мэра {}", citizen_name),
        description: format!(
            "Гражданин {} подал заявку {} на запуск узла ({})",
            citizen_name, application_id, node_ip
        ),
        initiator: initiator.to_string(),
        data,
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_signed_mayor_node_launch_requested_event(
    event_id: &str,
    application_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    node_ip: &str,
    sync_peer: &str,
    expires_at: &str,
    city: Option<&str>,
    external_email: Option<&str>,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_mayor_node_launch_requested_event(
        event_id,
        application_id,
        citizen_id,
        citizen_name,
        node_ip,
        sync_peer,
        expires_at,
        city,
        external_email,
        initiator,
        timestamp,
    ))
}

pub fn build_node_started_event(
    event_id: &str,
    application_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    node_id: &str,
    url: &str,
    version: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "NodeStarted".to_string(),
        title: format!("Узел {} в сети", node_id),
        description: format!(
            "Узел мэра {} ({}) зарегистрирован; заявка {}",
            node_id, citizen_name, application_id
        ),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "application_id": application_id,
            "citizen_id": citizen_id,
            "citizen_name": citizen_name,
            "node_id": node_id,
            "url": url,
            "version": version,
            "status": "alive",
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_signed_node_started_event(
    event_id: &str,
    application_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    node_id: &str,
    url: &str,
    version: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_node_started_event(
        event_id,
        application_id,
        citizen_id,
        citizen_name,
        node_id,
        url,
        version,
        initiator,
        timestamp,
    ))
}

pub fn build_mayor_confirmed_event(
    event_id: &str,
    application_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    node_id: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "MayorConfirmed".to_string(),
        title: format!("Подтверждение мэра {}", citizen_name),
        description: format!(
            "Узел {} синхронизирован; гражданин {} назначен мэром (заявка {})",
            node_id, citizen_name, application_id
        ),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "application_id": application_id,
            "citizen_id": citizen_id,
            "citizen_name": citizen_name,
            "node_id": node_id,
            "role": "Mayor",
            "status": "confirmed",
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_signed_mayor_confirmed_event(
    event_id: &str,
    application_id: &str,
    citizen_id: &str,
    citizen_name: &str,
    node_id: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_mayor_confirmed_event(
        event_id,
        application_id,
        citizen_id,
        citizen_name,
        node_id,
        initiator,
        timestamp,
    ))
}

pub fn build_mayor_application_timed_out_event(
    event_id: &str,
    application_id: &str,
    citizen_id: &str,
    previous_status: &str,
    restored_status: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    Event {
        event_id: event_id.to_string(),
        timestamp,
        event_type: "MayorApplicationTimedOut".to_string(),
        title: format!("Истечение заявки мэра {}", application_id),
        description: format!(
            "Заявка {} гражданина {} истекла; статус {} → {}",
            application_id, citizen_id, previous_status, restored_status
        ),
        initiator: initiator.to_string(),
        data: serde_json::json!({
            "application_id": application_id,
            "citizen_id": citizen_id,
            "previous_status": previous_status,
            "restored_status": restored_status,
        }),
        previous_hash: "0".to_string(),
        signatures: vec![],
        hash: None,
        public: true,
    }
}

pub fn build_signed_mayor_application_timed_out_event(
    event_id: &str,
    application_id: &str,
    citizen_id: &str,
    previous_status: &str,
    restored_status: &str,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_mayor_application_timed_out_event(
        event_id,
        application_id,
        citizen_id,
        previous_status,
        restored_status,
        initiator,
        timestamp,
    ))
}

pub fn build_signed_chat_history_added_event(
    event_id: &str,
    archive_id: &str,
    session_id: &str,
    user_id: &str,
    compressed_data_hex: &str,
    original_size: i32,
    compressed_size: i32,
    message_count: i32,
    initiator: &str,
    timestamp: i64,
) -> Event {
    signed_pending_event(build_chat_history_added_event(
        event_id,
        archive_id,
        session_id,
        user_id,
        compressed_data_hex,
        original_size,
        compressed_size,
        message_count,
        initiator,
        timestamp,
    ))
}

pub fn compute_block_hash(
    block_number: u64,
    timestamp: i64,
    events_count: usize,
    previous_hash: &str,
    events: &[Event],
) -> String {
    let root = events_root(events);
    compute_hash(&format!(
        "{}{}{}{}{}",
        block_number, timestamp, events_count, previous_hash, root
    ))
}

fn validate_event_hashes(events: &[Event]) -> Result<(), String> {
    for event in events {
        if let Some(stored) = event.hash.as_ref().filter(|h| !h.is_empty()) {
            let expected = compute_event_hash(event);
            if stored != &expected {
                return Err(format!(
                    "event {}: invalid hash (expected {}, got {})",
                    event.event_id, expected, stored
                ));
            }
        }
    }
    Ok(())
}

pub enum SyncBlockAction {
    Skip,
    Reject(String),
    Insert,
}

pub async fn classify_block(block: &Block, pool: &PgPool) -> SyncBlockAction {
    if block.events.len() != block.events_count {
        return SyncBlockAction::Reject(format!(
            "block #{}: events_count ({}) does not match events.len() ({})",
            block.block_number,
            block.events_count,
            block.events.len()
        ));
    }

    if let Err(reason) = validate_event_hashes(&block.events) {
        return SyncBlockAction::Reject(format!("block #{}: {}", block.block_number, reason));
    }

    let expected_hash = compute_block_hash(
        block.block_number,
        block.timestamp,
        block.events_count,
        &block.previous_hash,
        &block.events,
    );
    if block.block_hash != expected_hash {
        return SyncBlockAction::Reject(format!(
            "block #{}: invalid block_hash (expected {}, got {})",
            block.block_number, expected_hash, block.block_hash
        ));
    }

    let stored_hash: Option<String> = sqlx::query_scalar(
        "SELECT block_hash FROM blocks WHERE block_number = $1",
    )
    .bind(block.block_number as i64)
    .fetch_optional(pool)
    .await
    .unwrap_or(None);

    if let Some(hash) = stored_hash {
        if hash == block.block_hash {
            return SyncBlockAction::Skip;
        }
        return SyncBlockAction::Reject(format!(
            "block #{}: already exists with a different hash",
            block.block_number
        ));
    }

    let local_tip: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(block_number), 0) FROM blocks")
        .fetch_one(pool)
        .await
        .unwrap_or(0);

    if block.block_number as i64 != local_tip + 1 {
        return SyncBlockAction::Reject(format!(
            "block #{}: expected next block after #{}, or duplicate",
            block.block_number, local_tip
        ));
    }

    let expected_previous = if local_tip == 0 {
        "0".to_string()
    } else {
        sqlx::query_scalar("SELECT block_hash FROM blocks WHERE block_number = $1")
            .bind(local_tip)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| "0".to_string())
    };

    if block.previous_hash != expected_previous {
        return SyncBlockAction::Reject(format!(
            "block #{}: previous_hash mismatch (expected {}, got {})",
            block.block_number, expected_previous, block.previous_hash
        ));
    }

    SyncBlockAction::Insert
}

pub async fn insert_synced_block(pool: &PgPool, block: &Block) -> Result<(), String> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| format!("Failed to start sync transaction: {}", e))?;

    for event in &block.events {
        insert_event(&mut tx, event).await?;
    }

    crate::projection::apply_event_projections_in_tx(&mut tx, &block.events).await?;

    let block_json =
        serde_json::to_string(block).map_err(|e| format!("Failed to serialize block: {}", e))?;

    sqlx::query(
        "INSERT INTO blocks (block_number, block_hash, previous_hash, timestamp, block_data, events_count, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, NOW())",
    )
    .bind(block.block_number as i64)
    .bind(&block.block_hash)
    .bind(&block.previous_hash)
    .bind(block.timestamp)
    .bind(block_json)
    .bind(block.events_count as i32)
    .execute(&mut *tx)
    .await
    .map_err(|e| format!("Failed to insert block #{}: {}", block.block_number, e))?;

    tx.commit()
        .await
        .map_err(|e| format!("Failed to commit sync transaction: {}", e))?;

    let event_ids: Vec<String> = block.events.iter().map(|e| e.event_id.clone()).collect();
    if let Err(e) = crate::pending::delete_by_ids(pool, &event_ids).await {
        tracing::warn!(error = %e, "failed to cleanup pending after sync");
    }

    Ok(())
}

async fn insert_event(
    tx: &mut Transaction<'_, Postgres>,
    event: &Event,
) -> Result<(), String> {
    let data_json =
        serde_json::to_string(&event.data).map_err(|e| format!("Failed to serialize event data: {}", e))?;
    let sig_json = serde_json::to_string(&event.signatures)
        .map_err(|e| format!("Failed to serialize signatures: {}", e))?;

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
    .map_err(|e| format!("Failed to insert event {}: {}", event.event_id, e))?;

    Ok(())
}

/// First block number where local and peer chains diverge (hash mismatch).
pub fn find_fork_block(local: &[Block], peer: &[Block]) -> Option<u64> {
    let peer_by_number: std::collections::HashMap<u64, &Block> =
        peer.iter().map(|b| (b.block_number, b)).collect();

    for local_block in local {
        match peer_by_number.get(&local_block.block_number) {
            Some(peer_block) if peer_block.block_hash != local_block.block_hash => {
                return Some(local_block.block_number);
            }
            None => return Some(local_block.block_number),
            _ => {}
        }
    }
    None
}

pub fn block_number_from_reject(reason: &str) -> Option<u64> {
    let rest = reason.strip_prefix("block #")?;
    rest.split(':').next()?.parse().ok()
}

/// True when blocks 1..fork_block-1 match on both chains.
pub fn chains_share_prefix(local: &[Block], peer: &[Block], fork_block: u64) -> bool {
    if fork_block <= 1 {
        return true;
    }
    for block_number in 1..fork_block {
        let local_hash = local
            .iter()
            .find(|b| b.block_number == block_number)
            .map(|b| b.block_hash.as_str());
        let peer_hash = peer
            .iter()
            .find(|b| b.block_number == block_number)
            .map(|b| b.block_hash.as_str());
        if local_hash != peer_hash {
            return false;
        }
    }
    true
}

pub async fn load_blocks_from_db(pool: &PgPool) -> Result<Vec<Block>, String> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT block_data FROM blocks ORDER BY block_number ASC",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| format!("Failed to load blocks: {}", e))?;

    rows.iter()
        .map(|data| {
            serde_json::from_str(data)
                .map_err(|e| format!("Failed to parse block_data: {}", e))
        })
        .collect()
}

/// Removes blocks/events from `from_block` upward and rebuilds SQL projections from the surviving chain.
pub async fn truncate_chain_from(pool: &PgPool, from_block: u64) -> Result<(), String> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| format!("Failed to start truncate transaction: {}", e))?;

    let block_rows: Vec<String> = sqlx::query_scalar(
        "SELECT block_data FROM blocks WHERE block_number >= $1 ORDER BY block_number",
    )
    .bind(from_block as i64)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| format!("Failed to load blocks for truncate: {}", e))?;

    for data in &block_rows {
        let block: Block = serde_json::from_str(data)
            .map_err(|e| format!("Failed to parse block during truncate: {}", e))?;
        for event in &block.events {
            sqlx::query("DELETE FROM events WHERE event_id = $1")
                .bind(&event.event_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| format!("Failed to delete event {}: {}", event.event_id, e))?;
        }
    }

    sqlx::query("DELETE FROM blocks WHERE block_number >= $1")
        .bind(from_block as i64)
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("Failed to delete blocks from #{}: {}", from_block, e))?;

    tx.commit()
        .await
        .map_err(|e| format!("Failed to commit truncate: {}", e))?;

    replay_projections(pool).await
}

/// Rebuilds citizens/passports from all blocks still in the chain.
pub async fn replay_projections(pool: &PgPool) -> Result<(), String> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| format!("Failed to start replay transaction: {}", e))?;

    sqlx::query("DELETE FROM candidacy_votes")
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("Failed to clear candidacy_votes: {}", e))?;
    sqlx::query("DELETE FROM candidacies")
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("Failed to clear candidacies: {}", e))?;
    sqlx::query("DELETE FROM passports")
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("Failed to clear passports: {}", e))?;
    sqlx::query("DELETE FROM citizens")
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("Failed to clear citizens: {}", e))?;

    let block_rows: Vec<String> = sqlx::query_scalar(
        "SELECT block_data FROM blocks ORDER BY block_number ASC",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| format!("Failed to load blocks for replay: {}", e))?;

    for data in block_rows {
        let block: Block = serde_json::from_str(&data)
            .map_err(|e| format!("Failed to parse block during replay: {}", e))?;
        projection::apply_event_projections_in_tx(&mut tx, &block.events).await?;
    }

    tx.commit()
        .await
        .map_err(|e| format!("Failed to commit replay: {}", e))?;

    Ok(())
}

/// Replaces the local chain suffix from `from_block` with the peer's validated blocks.
pub async fn adopt_peer_suffix(
    pool: &PgPool,
    from_block: u64,
    peer_blocks: &[Block],
) -> Result<(), String> {
    truncate_chain_from(pool, from_block).await?;

    let mut suffix: Vec<Block> = peer_blocks
        .iter()
        .filter(|b| b.block_number >= from_block)
        .cloned()
        .collect();
    suffix.sort_by_key(|b| b.block_number);

    for block in suffix {
        match classify_block(&block, pool).await {
            SyncBlockAction::Insert => insert_synced_block(pool, &block).await?,
            SyncBlockAction::Skip => {}
            SyncBlockAction::Reject(reason) => {
                return Err(format!(
                    "adopt_peer_suffix: block #{}: {}",
                    block.block_number, reason
                ));
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Event;

    fn sample_event(id: &str, name: &str) -> Event {
        build_citizen_added_event(
            id,
            "citizen-uuid-1",
            name,
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f8077986",
            "Quazar",
            "Citizen",
            "initiator",
            1_700_000_000,
        )
    }

    #[test]
    fn compute_event_hash_is_deterministic() {
        let event = sample_event("evt-1", "alice");
        assert_eq!(compute_event_hash(&event), compute_event_hash(&event));
    }

    #[test]
    fn compute_event_hash_changes_with_content() {
        let mut event = sample_event("evt-1", "alice");
        let hash1 = compute_event_hash(&event);
        event.title = "changed".to_string();
        assert_ne!(hash1, compute_event_hash(&event));
    }

    #[test]
    fn compute_block_hash_includes_events() {
        let events = vec![sample_event("evt-1", "alice"), sample_event("evt-2", "bob")];
        let hash1 = compute_block_hash(1, 100, events.len(), "0", &events);
        let mut events2 = events.clone();
        events2[0].title = "tampered".to_string();
        let hash2 = compute_block_hash(1, 100, events2.len(), "0", &events2);
        assert_ne!(hash1, hash2);
    }

    #[test]
    fn validate_event_hashes_accepts_matching_hash() {
        let mut event = sample_event("evt-1", "alice");
        event.hash = Some(compute_event_hash(&event));
        assert!(validate_event_hashes(&[event]).is_ok());
    }

    #[test]
    fn validate_event_hashes_rejects_mismatch() {
        let mut event = sample_event("evt-1", "alice");
        event.hash = Some("deadbeef".to_string());
        let err = validate_event_hashes(&[event]).unwrap_err();
        assert!(err.contains("invalid hash"));
    }

    fn block(n: u64, hash: &str) -> Block {
        Block {
            block_number: n,
            timestamp: n as i64,
            events: vec![],
            previous_hash: if n == 1 {
                "0".to_string()
            } else {
                format!("prev{}", n - 1)
            },
            block_hash: hash.to_string(),
            events_count: 0,
        }
    }

    #[test]
    fn find_fork_block_detects_hash_mismatch() {
        let local = vec![block(1, "a"), block(2, "b"), block(3, "local")];
        let peer = vec![block(1, "a"), block(2, "b"), block(3, "peer")];
        assert_eq!(find_fork_block(&local, &peer), Some(3));
    }

    #[test]
    fn find_fork_block_returns_none_when_chains_match() {
        let local = vec![block(1, "a"), block(2, "b")];
        let peer = vec![block(1, "a"), block(2, "b")];
        assert_eq!(find_fork_block(&local, &peer), None);
    }

    #[test]
    fn chains_share_prefix_checks_blocks_before_fork() {
        let local = vec![block(1, "a"), block(2, "b"), block(3, "local")];
        let peer = vec![block(1, "a"), block(2, "b"), block(3, "peer")];
        assert!(chains_share_prefix(&local, &peer, 3));
        let diverged = vec![block(1, "x"), block(2, "b"), block(3, "peer")];
        assert!(!chains_share_prefix(&local, &diverged, 3));
    }

    #[test]
    fn mayor_node_launch_requested_event_carries_projection_fields() {
        let event = build_mayor_node_launch_requested_event(
            "mayor_launch_1",
            "11111111-1111-1111-1111-111111111111",
            "QZ-42",
            "MayorCandidate",
            "mayor.example.com",
            "QZ-NODE@https://peer.example",
            "2026-01-02T12:00:00Z",
            Some("NeoTokyo"),
            Some("mayor@example.com"),
            "QZ-NODE",
            1_700_000_000,
        );
        assert_eq!(event.event_type, "MayorNodeLaunchRequested");
        assert_eq!(event.data["status"], "pending");
        assert_eq!(event.data["source"], "citizen");
        assert_eq!(event.data["node_ip"], "mayor.example.com");
        assert_eq!(event.data["city"], "NeoTokyo");
        assert_eq!(event.data["citizen_id"], "QZ-42");
        assert_eq!(event.data["application_id"], "11111111-1111-1111-1111-111111111111");
    }

    #[test]
    fn mayor_confirmed_event_carries_projection_fields() {
        let event = build_mayor_confirmed_event(
            "mayor_confirmed_1",
            "11111111-1111-1111-1111-111111111111",
            "QZ-42",
            "MayorCandidate",
            "QZ-NODE-3",
            "QZ-NODE",
            1_700_000_000,
        );
        assert_eq!(event.event_type, "MayorConfirmed");
        assert_eq!(event.data["role"], "Mayor");
        assert_eq!(event.data["status"], "confirmed");
        assert_eq!(event.data["citizen_id"], "QZ-42");
        assert_eq!(event.data["node_id"], "QZ-NODE-3");
    }

    #[test]
    fn node_started_event_carries_projection_fields() {
        let event = build_node_started_event(
            "node_started_1",
            "11111111-1111-1111-1111-111111111111",
            "QZ-42",
            "MayorCandidate",
            "QZ-NODE-3",
            "http://203.0.113.10:8080",
            "0.7.0",
            "QZ-NODE",
            1_700_000_000,
        );
        assert_eq!(event.event_type, "NodeStarted");
        assert_eq!(event.data["status"], "alive");
        assert_eq!(event.data["url"], "http://203.0.113.10:8080");
    }

    #[test]
    fn mayor_election_announced_event_is_kind_mayor() {
        let event = build_mayor_election_announced_event(
            "election_announced_1",
            "el-1",
            "NeoTokyo",
            "QZ-1",
            "Aiya",
            1_700_000_000,
        );
        assert_eq!(event.event_type, "ElectionAnnounced");
        assert_eq!(event.data["kind"], "mayor");
        assert_eq!(event.data["city_name"], "NeoTokyo");
        assert_eq!(event.data["created_by"], "QZ-1");
        assert_eq!(event.data["status"], "Nominating");
    }

    #[test]
    fn mayor_election_vote_result_winner_carries_projection_fields() {
        let event = build_mayor_election_vote_result_event(
            "election_vote_result_1",
            "el-1",
            "el-1_r1_result",
            1,
            "winner",
            Some("cand-1"),
            Some("QZ-42"),
            Some("MayorCandidate"),
            &[],
            "Aiya",
            1_700_000_000,
        );
        assert_eq!(event.event_type, "ElectionVoteResult");
        assert_eq!(event.data["kind"], "mayor");
        assert_eq!(event.data["outcome"], "winner");
        assert_eq!(event.data["winner_id"], "QZ-42");
        assert_eq!(event.data["winner_candidate_id"], "cand-1");
    }

    #[test]
    fn mayor_election_vote_cast_uses_vote_cast_type() {
        let event = build_mayor_election_vote_cast_event(
            "vote_1",
            "el-1",
            "ballot-1",
            1,
            "QZ-9",
            "Voter",
            "cand-1",
            "Voter",
            1_700_000_000,
        );
        assert_eq!(event.event_type, "VoteCast");
        assert_eq!(event.data["kind"], "mayor");
        assert_eq!(event.data["choice"], "For");
        assert_eq!(event.data["candidate_id"], "cand-1");
        assert_eq!(event.data["round"], 1);
    }
}
