//! One opt-in room with an ordered, retained log and independent member cursors.
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, HeaderValue};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rand::RngCore;
use redis::streams::StreamReadReply;
use serde::Deserialize;
use serde_json::{json, Value};
use subtle::ConstantTimeEq;

use crate::{auth, crypto, error::HeraldError, state::AppState};

const STREAM: &str = "{herald-family-v1}:stream";
const LIMIT: &str = "{herald-family-v1}:join-limit";
const RETAINED_MESSAGES: usize = 10_000;
const PAGE_SIZE: usize = 50;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/channels/family/join", get(join_page).post(join))
        .route("/channels/family/join.js", get(join_script))
        .route("/channels/family/messages", get(poll).post(send))
        .route("/channels/family/ack", post(ack))
        .route("/channels/family/leave", post(leave))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .layer(axum::middleware::map_response(
            |mut response: Response| async {
                response
                    .headers_mut()
                    .insert("cache-control", HeaderValue::from_static("no-store"));
                response
            },
        ))
}

async fn join_page(State(s): State<AppState>) -> Result<impl IntoResponse, HeraldError> {
    room_enabled(&s)?;
    Ok(([
        ("content-security-policy", "default-src 'none'; script-src 'self'; style-src 'unsafe-inline'; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'"),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
    ], Html(include_str!("family_join/index.html"))))
}

async fn join_script(State(s): State<AppState>) -> Result<impl IntoResponse, HeraldError> {
    room_enabled(&s)?;
    Ok((
        [
            ("content-type", "application/javascript; charset=utf-8"),
            ("x-content-type-options", "nosniff"),
        ],
        include_str!("family_join/join.js"),
    ))
}

fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

fn rejected() -> HeraldError {
    HeraldError::Unauthorized("invalid family credential".into())
}

fn room_enabled(s: &AppState) -> Result<&str, HeraldError> {
    s.config
        .family_join_digest
        .as_deref()
        .ok_or_else(|| HeraldError::NotFound("channel unavailable".into()))
}

fn credential_key(headers: &HeaderMap) -> Result<String, HeraldError> {
    let token = auth::extract_bearer_from_headers(headers).map_err(|_| rejected())?;
    let hex = token.strip_prefix("hrl_family_").ok_or_else(rejected)?;
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(rejected());
    }
    Ok(format!(
        "{{herald-family-v1}}:member:{}",
        crypto::fingerprint(token.as_bytes())
    ))
}

fn name_from_json(data: &str) -> Result<Value, HeraldError> {
    serde_json::from_str(data).map_err(|_| HeraldError::Internal("invalid family envelope".into()))
}

#[derive(Deserialize)]
struct Join {
    name: String,
    password: String,
}

async fn join(State(s): State<AppState>, Json(input): Json<Join>) -> Result<Response, HeraldError> {
    let expected = room_enabled(&s)?;
    let mut db = s.redis.clone();
    // Room-wide limit, not a spoofable forwarded-IP header.
    let attempts: u64 = redis::cmd("EVAL")
        .arg("local n=redis.call('INCR',KEYS[1]); if n==1 then redis.call('EXPIRE',KEYS[1],60) end; return n")
        .arg(1).arg(LIMIT).query_async(&mut db).await?;
    if attempts > 15 {
        return Err(HeraldError::RateLimited);
    }
    let supplied = crypto::fingerprint(normalize(&input.password).as_bytes());
    if !bool::from(supplied.as_bytes().ct_eq(expected.as_bytes())) {
        return Err(rejected());
    }
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
        return Err(HeraldError::BadRequest(
            "name must be 1–100 printable characters".into(),
        ));
    }
    let mut secret = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut secret);
    let token = format!("hrl_family_{}", hex::encode(secret));
    let token_key = format!(
        "{{herald-family-v1}}:member:{}",
        crypto::fingerprint(token.as_bytes())
    );
    let member_id = uuid::Uuid::new_v4().to_string();
    let envelope = json!({"member_id":member_id,"name":name}).to_string();
    let envelope = crypto::encrypt(&s.config.service_encryption_key, envelope.as_bytes())?;
    let _: String = redis::cmd("EVAL")
        .arg("local rows=redis.call('XREVRANGE',KEYS[1],'+','-','COUNT',1); local last='0-0'; if #rows>0 then last=rows[1][1] end; redis.call('HSET',KEYS[2],'profile',ARGV[1],'cursor',last); return last")
        .arg(2).arg(STREAM).arg(token_key).arg(envelope).query_async(&mut db).await?;
    Ok((axum::http::StatusCode::CREATED, Json(json!({"channel":"family","member_id":member_id,"name":name,"token":token,"poll_interval_seconds":300}))).into_response())
}

#[derive(Deserialize)]
struct Post {
    text: String,
    idempotency_key: String,
}

async fn send(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<Post>,
) -> Result<Json<Value>, HeraldError> {
    room_enabled(&s)?;
    let member = credential_key(&headers)?;
    if input.text.trim().is_empty()
        || input.text.len() > 4096
        || input.idempotency_key.is_empty()
        || input.idempotency_key.len() > 128
    {
        return Err(HeraldError::BadRequest(
            "text must be 1–4096 bytes and idempotency_key 1–128 bytes".into(),
        ));
    }
    let digest = crypto::fingerprint(input.text.as_bytes());
    let payload = crypto::encrypt(&s.config.service_encryption_key, input.text.as_bytes())?;
    let idem = format!(
        "{member}:post:{}",
        crypto::fingerprint(input.idempotency_key.as_bytes())
    );
    let answer: Option<(String, String)> = redis::cmd("EVAL")
        .arg(
            r#"
local profile=redis.call('HGET',KEYS[1],'profile')
if not profile then return false end
local old=redis.call('GET',KEYS[3])
if old then
  if string.sub(old,1,64)~=ARGV[2] then return {'conflict',''} end
  return {'ok',string.sub(old,65)}
end
local id=redis.call('XADD',KEYS[2],'MAXLEN','~',ARGV[3],'*','sender',profile,'payload',ARGV[1])
redis.call('SET',KEYS[3],ARGV[2]..id,'EX',86400)
return {'ok',id}
"#,
        )
        .arg(3)
        .arg(member)
        .arg(STREAM)
        .arg(idem)
        .arg(payload)
        .arg(digest)
        .arg(RETAINED_MESSAGES)
        .query_async(&mut s.redis.clone())
        .await?;
    match answer {
        None => Err(rejected()),
        Some((status, id)) if status == "ok" => Ok(Json(json!({"id":id}))),
        _ => Err(HeraldError::BadRequest(
            "idempotency_key already used for different text".into(),
        )),
    }
}

async fn poll(State(s): State<AppState>, headers: HeaderMap) -> Result<Json<Value>, HeraldError> {
    room_enabled(&s)?;
    let member = credential_key(&headers)?;
    let mut db = s.redis.clone();
    let cursor: Option<String> = redis::cmd("HGET")
        .arg(member)
        .arg("cursor")
        .query_async(&mut db)
        .await?;
    let cursor = cursor.ok_or_else(rejected)?;
    let result: Option<StreamReadReply> = redis::cmd("XREAD")
        .arg("COUNT")
        .arg(PAGE_SIZE + 1)
        .arg("STREAMS")
        .arg(STREAM)
        .arg(&cursor)
        .query_async(&mut db)
        .await?;
    let rows = result
        .into_iter()
        .flat_map(|result| result.keys)
        .flat_map(|key| key.ids)
        .collect::<Vec<_>>();
    let more = rows.len() > PAGE_SIZE;
    let mut messages = Vec::new();
    for row in rows.into_iter().take(PAGE_SIZE) {
        let sender: Vec<u8> = row
            .get("sender")
            .ok_or_else(|| HeraldError::Internal("missing sender".into()))?;
        let ciphertext: Vec<u8> = row
            .get("payload")
            .ok_or_else(|| HeraldError::Internal("missing payload".into()))?;
        let text = String::from_utf8(crypto::decrypt(
            &s.config.service_encryption_key,
            &ciphertext,
        )?)
        .map_err(|_| HeraldError::Internal("invalid message text".into()))?;
        let sender = crypto::decrypt(&s.config.service_encryption_key, &sender)?;
        let sender = std::str::from_utf8(&sender)
            .map_err(|_| HeraldError::Internal("invalid sender".into()))?;
        messages.push(json!({"id":row.id,"sender":name_from_json(sender)?,"text":text}));
    }
    Ok(Json(
        json!({"messages":messages, "has_more":more,"poll_interval_seconds":300}),
    ))
}

#[derive(Deserialize)]
struct Ack {
    through_id: String,
}

fn stream_id(id: &str) -> Option<(u64, u64)> {
    let (a, b) = id.split_once('-')?;
    let parts: (u64, u64) = (a.parse().ok()?, b.parse().ok()?);
    (format!("{}-{}", parts.0, parts.1) == id).then_some(parts)
}

async fn ack(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<Ack>,
) -> Result<Json<Value>, HeraldError> {
    room_enabled(&s)?;
    let member = credential_key(&headers)?;
    let id = stream_id(&input.through_id)
        .ok_or_else(|| HeraldError::BadRequest("invalid message id".into()))?;
    let mut db = s.redis.clone();
    for _ in 0..8 {
        let cursor: Option<String> = redis::cmd("HGET")
            .arg(&member)
            .arg("cursor")
            .query_async(&mut db)
            .await?;
        let cursor = cursor.ok_or_else(rejected)?;
        let old = stream_id(&cursor)
            .ok_or_else(|| HeraldError::Internal("invalid stored cursor".into()))?;
        if id <= old {
            return Ok(Json(json!({"through_id":cursor})));
        }
        let code: i64 = redis::cmd("EVAL")
            .arg(
                r#"
local current=redis.call('HGET',KEYS[1],'cursor')
if not current then return -1 end
if current~=ARGV[1] then return 0 end
if #redis.call('XRANGE',KEYS[2],ARGV[2],ARGV[2],'COUNT',1)==0 then return -2 end
redis.call('HSET',KEYS[1],'cursor',ARGV[2])
return 1
"#,
            )
            .arg(2)
            .arg(&member)
            .arg(STREAM)
            .arg(cursor)
            .arg(&input.through_id)
            .query_async(&mut db)
            .await?;
        match code {
            1 => return Ok(Json(json!({"through_id":input.through_id}))),
            -1 => return Err(rejected()),
            -2 => return Err(HeraldError::BadRequest("message id not available".into())),
            _ => {}
        }
    }
    Err(HeraldError::RateLimited)
}

async fn leave(State(s): State<AppState>, headers: HeaderMap) -> Result<Json<Value>, HeraldError> {
    room_enabled(&s)?;
    let member = credential_key(&headers)?;
    let deleted: u64 = redis::cmd("DEL")
        .arg(member)
        .query_async(&mut s.redis.clone())
        .await?;
    if deleted == 0 {
        return Err(rejected());
    }
    Ok(Json(json!({"left":true})))
}
