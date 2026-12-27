use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::extract::Query;
use axum::response::{Html, IntoResponse, Redirect, Response};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use serde::{Deserialize, Serialize};

const GMAIL_SEND_SCOPE: &str =
    "https://www.googleapis.com/auth/gmail.send email";
const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const SEND_URL: &str = "https://gmail.googleapis.com/gmail/v1/users/me/messages/send";
const USERINFO_URL: &str = "https://www.googleapis.com/oauth2/v2/userinfo";

#[derive(Debug, Deserialize)]
pub struct CallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct TokenFile {
    refresh_token: String,
    email: String,
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
    error: Option<String>,
    error_description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct UserInfo {
    email: Option<String>,
}

#[derive(Clone)]
struct CachedAccess {
    token: String,
    expires_at: Instant,
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn client_id() -> Option<String> {
    env_nonempty("GOOGLE_OAUTH_CLIENT_ID")
}

fn client_secret() -> Option<String> {
    env_nonempty("GOOGLE_OAUTH_CLIENT_SECRET")
}

pub fn gmail_user() -> String {
    env_nonempty("GMAIL_USER")
        .or_else(|| env_nonempty("SMTP_USERNAME"))
        .or_else(|| env_nonempty("SMTP_FROM"))
        .unwrap_or_else(|| "algonizmail@gmail.com".to_string())
}

fn public_base() -> String {
    env_nonempty("QUAZAR_PUBLIC_URL")
        .unwrap_or_else(|| "https://quazar.website".to_string())
        .trim_end_matches('/')
        .to_string()
}

fn redirect_uri() -> String {
    env_nonempty("QUAZAR_GMAIL_REDIRECT_URI")
        .unwrap_or_else(|| format!("{}/auth/gmail/callback", public_base()))
}

fn token_path() -> PathBuf {
    env_nonempty("GMAIL_OAUTH_TOKEN_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("data/gmail_oauth.json"))
}

fn email_slot_name(email: &str) -> String {
    let safe: String = email
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    format!("gmail_oauth-{safe}.json")
}

fn token_slot_path(email: &str) -> PathBuf {
    let base = token_path();
    match base.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(email_slot_name(email)),
        _ => PathBuf::from(email_slot_name(email)),
    }
}

fn list_token_files() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let primary = token_path();
    if primary.is_file() {
        out.push(primary.clone());
    }
    if let Some(parent) = primary.parent() {
        if let Ok(entries) = std::fs::read_dir(parent) {
            for entry in entries.flatten() {
                let path = entry.path();
                let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if name.starts_with("gmail_oauth-") && name.ends_with(".json") && path.is_file() {
                    if !out.iter().any(|p| p == &path) {
                        out.push(path);
                    }
                }
            }
        }
    }
    out
}

fn read_token_file_from(path: &Path) -> Result<TokenFile, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("oauth token file: {e}"))?;
    serde_json::from_str(&raw).map_err(|e| format!("oauth token json: {e}"))
}

fn pending_states() -> &'static Mutex<HashMap<String, Instant>> {
    static STATES: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    STATES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn access_cache() -> &'static Mutex<HashMap<String, CachedAccess>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CachedAccess>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn oauth_configured() -> bool {
    client_id().is_some() && client_secret().is_some()
}

pub fn is_connected() -> bool {
    list_token_files().iter().any(|path| {
        read_token_file_from(path)
            .ok()
            .is_some_and(|t| !t.refresh_token.trim().is_empty())
    })
}

fn page(title: &str, body: &str) -> Html<String> {
    Html(format!(
        "<!DOCTYPE html><html lang=\"ru\"><head><meta charset=\"utf-8\"><title>{title}</title></head>\
         <body style=\"font-family:sans-serif;max-width:40rem;margin:3rem auto;line-height:1.5\">\
         <h1>{title}</h1><p>{body}</p></body></html>"
    ))
}

fn encode_word(value: &str) -> String {
    if value.is_ascii()
        && value
            .bytes()
            .all(|b| (32..=126).contains(&b) && b != b'?' && b != b'=')
    {
        return value.to_string();
    }
    format!("=?UTF-8?B?{}?=", STANDARD.encode(value.as_bytes()))
}

fn rfc822(from_name: &str, from_email: &str, to: &str, subject: &str, body: &str) -> String {
    format!(
        "From: {name} <{from}>\r\nTo: {to}\r\nSubject: {subject}\r\n\
         MIME-Version: 1.0\r\nContent-Type: text/plain; charset=UTF-8\r\n\
         Content-Transfer-Encoding: 8bit\r\n\r\n{body}",
        name = encode_word(from_name),
        from = from_email,
        to = to,
        subject = encode_word(subject),
        body = body.replace('\n', "\r\n"),
    )
}

fn raw_gmail(rfc: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(rfc)
}

fn read_token_file_for_email(email: &str) -> Result<TokenFile, String> {
    let wanted = email.trim().to_lowercase();
    let slot = token_slot_path(&wanted);
    if slot.is_file() {
        return read_token_file_from(&slot);
    }
    for path in list_token_files() {
        if let Ok(token) = read_token_file_from(&path) {
            if token.email.trim().eq_ignore_ascii_case(&wanted) {
                return Ok(token);
            }
        }
    }
    let primary = token_path();
    if primary.is_file() {
        return read_token_file_from(&primary);
    }
    Err(format!("нет OAuth-слота для {wanted}"))
}

fn read_token_file() -> Result<TokenFile, String> {
    read_token_file_for_email(&gmail_user())
}

fn write_token_file(token: &TokenFile) -> Result<(), String> {
    let slot = token_slot_path(&token.email);
    if let Some(parent) = slot.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| format!("oauth token dir: {e}"))?;
        }
    }
    let json = serde_json::to_string(token).map_err(|e| format!("oauth token encode: {e}"))?;
    atomic_write(&slot, json.as_bytes())?;
    // Первый ящик может стать каноническим путём, но чужой слот не затираем.
    let primary = token_path();
    if primary.exists() {
        if let Ok(existing) = read_token_file_from(&primary) {
            if !existing.email.trim().eq_ignore_ascii_case(token.email.trim()) {
                return Ok(());
            }
        }
    }
    if primary != slot {
        let _ = atomic_write(&primary, json.as_bytes());
    }
    Ok(())
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes).map_err(|e| format!("oauth token write: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path).map_err(|e| format!("oauth token rename: {e}"))?;
    Ok(())
}

fn http_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    if let Some(c) = CLIENT.get() {
        return Ok(c);
    }
    let built = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .connect_timeout(Duration::from_secs(8))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    Ok(CLIENT.get_or_init(|| built))
}

async fn exchange_code(code: &str) -> Result<(String, Option<String>, u64), String> {
    let client_id = client_id().ok_or_else(|| "GOOGLE_OAUTH_CLIENT_ID не задан".to_string())?;
    let client_secret =
        client_secret().ok_or_else(|| "GOOGLE_OAUTH_CLIENT_SECRET не задан".to_string())?;
    let params = [
        ("code", code),
        ("client_id", client_id.as_str()),
        ("client_secret", client_secret.as_str()),
        ("redirect_uri", &redirect_uri()),
        ("grant_type", "authorization_code"),
    ];
    let resp = http_client()?
        .post(TOKEN_URL)
        .form(&params)
        .send()
        .await
        .map_err(|e| format!("oauth token request: {e}"))?;
    parse_token_response(resp).await
}

async fn refresh_access_token(refresh_token: &str) -> Result<(String, u64), String> {
    if let Some(cached) = access_cache()
        .lock()
        .ok()
        .and_then(|guard| guard.get(refresh_token).cloned())
    {
        if cached.expires_at > Instant::now() + Duration::from_secs(60) {
            return Ok((cached.token, 0));
        }
    }

    let client_id = client_id().ok_or_else(|| "GOOGLE_OAUTH_CLIENT_ID не задан".to_string())?;
    let client_secret =
        client_secret().ok_or_else(|| "GOOGLE_OAUTH_CLIENT_SECRET не задан".to_string())?;
    let params = [
        ("refresh_token", refresh_token),
        ("client_id", client_id.as_str()),
        ("client_secret", client_secret.as_str()),
        ("grant_type", "refresh_token"),
    ];
    let resp = http_client()?
        .post(TOKEN_URL)
        .form(&params)
        .send()
        .await
        .map_err(|e| format!("oauth refresh request: {e}"))?;
    let (access, _, expires) = parse_token_response(resp).await?;
    if let Ok(mut cache) = access_cache().lock() {
        cache.insert(
            refresh_token.to_string(),
            CachedAccess {
                token: access.clone(),
                expires_at: Instant::now() + Duration::from_secs(expires.max(60)),
            },
        );
    }
    Ok((access, expires))
}

async fn parse_token_response(
    resp: reqwest::Response,
) -> Result<(String, Option<String>, u64), String> {
    let status = resp.status();
    let body: TokenResponse = resp
        .json()
        .await
        .map_err(|e| format!("oauth token json: {e}"))?;
    if let Some(err) = body.error {
        let detail = body.error_description.unwrap_or_default();
        return Err(format!("oauth {status}: {err} {detail}").trim().to_string());
    }
    let access = body
        .access_token
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("oauth {status}: нет access_token"))?;
    Ok((
        access,
        body.refresh_token.filter(|s| !s.is_empty()),
        body.expires_in.unwrap_or(3500),
    ))
}

async fn profile_email(access_token: &str) -> Result<String, String> {
    let resp = http_client()?
        .get(USERINFO_URL)
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(|e| format!("oauth userinfo: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("oauth userinfo HTTP {}", resp.status()));
    }
    let info: UserInfo = resp
        .json()
        .await
        .map_err(|e| format!("oauth userinfo json: {e}"))?;
    info.email
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "oauth userinfo: нет email".to_string())
}

pub async fn send_rfc822(raw: &[u8]) -> Result<(), String> {
    let stored = read_token_file()?;
    let (access, _) = refresh_access_token(&stored.refresh_token).await?;
    let encoded = raw_gmail(raw);
    let resp = http_client()?
        .post(SEND_URL)
        .bearer_auth(&access)
        .json(&serde_json::json!({ "raw": encoded }))
        .send()
        .await
        .map_err(|e| format!("gmail send: {e}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let clipped: String = text.chars().take(200).collect();
        return Err(format!("gmail send HTTP {status}: {clipped}"));
    }
    Ok(())
}

pub async fn send_text(
    from_name: &str,
    from_email: &str,
    to: &str,
    subject: &str,
    body: &str,
) -> Result<(), String> {
    let stored = read_token_file_for_email(from_email)?;
    let (access, _) = refresh_access_token(&stored.refresh_token).await?;
    let encoded = raw_gmail(rfc822(from_name, from_email, to, subject, body).as_bytes());
    let resp = http_client()?
        .post(SEND_URL)
        .bearer_auth(&access)
        .json(&serde_json::json!({ "raw": encoded }))
        .send()
        .await
        .map_err(|e| format!("gmail send: {e}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let clipped: String = text.chars().take(200).collect();
        return Err(format!("gmail send HTTP {status}: {clipped}"));
    }
    Ok(())
}

pub async fn connect_handler() -> Response {
    if !oauth_configured() {
        return page(
            "Почта Google",
            "OAuth ещё не настроен: на узле нет GOOGLE_OAUTH_CLIENT_ID и GOOGLE_OAUTH_CLIENT_SECRET.",
        )
        .into_response();
    }
    let state = uuid::Uuid::new_v4().to_string();
    if let Ok(mut map) = pending_states().lock() {
        let now = Instant::now();
        map.retain(|_, at| now.duration_since(*at) < Duration::from_secs(600));
        map.insert(state.clone(), now);
    }
    let mut url = reqwest::Url::parse(AUTH_URL).expect("auth url");
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", &client_id().unwrap());
        q.append_pair("redirect_uri", &redirect_uri());
        q.append_pair("response_type", "code");
        q.append_pair("scope", GMAIL_SEND_SCOPE);
        q.append_pair("access_type", "offline");
        q.append_pair("prompt", "select_account consent");
        q.append_pair("state", &state);
        q.append_pair("login_hint", &gmail_user());
    }
    Redirect::to(url.as_str()).into_response()
}

pub async fn callback_handler(Query(query): Query<CallbackQuery>) -> Response {
    if let Some(err) = query.error {
        return page("Почта Google", &format!("Google вернул ошибку: {err}")).into_response();
    }
    let Some(state) = query.state.filter(|s| !s.is_empty()) else {
        return page("Почта Google", "Нет параметра state.").into_response();
    };
    let valid = pending_states()
        .lock()
        .ok()
        .and_then(|mut map| map.remove(&state))
        .is_some_and(|at| Instant::now().duration_since(at) < Duration::from_secs(600));
    if !valid {
        return page(
            "Почта Google",
            "Сессия подключения истекла. Откройте /auth/gmail/connect ещё раз.",
        )
        .into_response();
    }
    let Some(code) = query.code.filter(|s| !s.is_empty()) else {
        return page("Почта Google", "Нет кода авторизации.").into_response();
    };

    match complete_connect(&code).await {
        Ok(email) => page(
            "Почта подключена",
            &format!("Доступ {email} запомнен отдельным слотом, уже имеющиеся ящики не затёрты. Это окно можно закрыть."),
        )
        .into_response(),
        Err(e) => {
            tracing::error!(error = %e, "gmail oauth callback failed");
            page(
                "Почта Google",
                "Не удалось сохранить доступ. Войдите аккаунтом algonizmail@gmail.com и попробуйте снова.",
            )
            .into_response()
        }
    }
}

async fn complete_connect(code: &str) -> Result<String, String> {
    let (access, refresh, _) = exchange_code(code).await?;
    let refresh = refresh.ok_or_else(|| {
        "Google не вернул refresh_token. Нажмите «разрешить» снова (prompt=consent).".to_string()
    })?;
    let email = profile_email(&access).await?.to_lowercase();
    write_token_file(&TokenFile {
        refresh_token: refresh,
        email: email.clone(),
    })?;
    tracing::info!(%email, "gmail oauth connected");
    Ok(email)
}

#[cfg(test)]
mod tests {
    use super::{email_slot_name, encode_word, raw_gmail, rfc822};

    #[test]
    fn mailbox_slots_do_not_share_filename() {
        assert_ne!(
            email_slot_name("algonizmail@gmail.com"),
            email_slot_name("quazardr@gmail.com")
        );
    }

    #[test]
    fn ascii_subject_stays_plain() {
        assert_eq!(encode_word("Hello"), "Hello");
    }

    #[test]
    fn russian_subject_is_encoded() {
        let encoded = encode_word("Код");
        assert!(encoded.starts_with("=?UTF-8?B?"));
        assert!(encoded.ends_with("?="));
    }

    #[test]
    fn raw_is_url_safe_base64() {
        let msg = rfc822("Квазар", "algonizmail@gmail.com", "a@b.c", "Тема", "тело\nдве");
        let raw = raw_gmail(msg.as_bytes());
        assert!(!raw.contains('+') && !raw.contains('/') && !raw.contains('='));
        assert!(msg.contains("\r\n\r\n"));
    }
}
