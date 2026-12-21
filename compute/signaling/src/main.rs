use fastly::http::Method;
use fastly::kv_store::{InsertMode, KVStore, KVStoreError};
use fastly::{Error, Request, Response};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::json;
use std::io::Read;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_BODY: usize = 32768;
const TTL: u64 = 3600;
const ORIGIN: &str = "https://nebula.justinliew.net";

#[derive(Serialize, Deserialize)]
struct Room {
    host_token: String,
    join_token: String,
    expires: u64,
}

#[derive(Deserialize)]
struct CreateRoom {
    room: String,
    host_token: String,
    join_token: String,
}

#[derive(Serialize, Deserialize)]
struct Signal {
    peer_token: String,
    sdp: String,
}

fn token(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_signal(signal: &Signal) -> bool {
    token(&signal.peer_token)
        && signal.sdp.len() <= 24000
        && signal.sdp.starts_with("v=0\r\n")
        && signal.sdp.contains("m=application ")
}

fn reply(status: u16, value: serde_json::Value) -> Result<Response, Error> {
    Ok(Response::from_status(status)
        .with_header("content-type", "application/json")
        .with_body(serde_json::to_string(&value)?))
}

fn load<T: DeserializeOwned>(store: &KVStore, key: &str) -> Result<Option<T>, Error> {
    match store.lookup(key) {
        Ok(mut entry) => Ok(Some(serde_json::from_slice(&entry.take_body_bytes())?)),
        Err(KVStoreError::ItemNotFound) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn insert<T: Serialize>(
    store: &KVStore,
    key: &str,
    value: &T,
    mode: InsertMode,
) -> Result<bool, Error> {
    match store
        .build_insert()
        .mode(mode)
        .time_to_live(Duration::from_secs(TTL))
        .execute(key, serde_json::to_string(value)?)
    {
        Ok(()) => Ok(true),
        Err(KVStoreError::ItemPreconditionFailed) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn route(mut request: Request) -> Result<Response, Error> {
    if let Some(origin) = request.get_header_str("origin") {
        if origin != ORIGIN {
            return reply(403, json!({"error":"origin not permitted"}));
        }
    }
    if request.get_method() == Method::OPTIONS {
        return Ok(Response::from_status(204));
    }
    if request.get_path() == "/health" && request.get_method() == Method::GET {
        return reply(200, json!({"service":"doom-signaling"}));
    }
    let path = request.get_path().to_owned();
    let parts: Vec<_> = path.trim_matches('/').split('/').collect();
    if parts.first() != Some(&"rooms") {
        return reply(404, json!({"error":"unknown route"}));
    }
    let method = request.get_method().clone();
    let authorization = request
        .get_header_str("authorization")
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or("")
        .to_owned();
    let mut body = Vec::new();
    request
        .take_body()
        .take((MAX_BODY + 1) as u64)
        .read_to_end(&mut body)?;
    if body.len() > MAX_BODY {
        return reply(413, json!({"error":"signaling body too large"}));
    }
    let store =
        KVStore::open("signals")?.ok_or_else(|| Error::msg("signals KV store is not linked"))?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    if parts.len() == 1 && method == Method::POST {
        let input: CreateRoom = match serde_json::from_slice(&body) {
            Ok(input) => input,
            Err(_) => return reply(400, json!({"error":"invalid room request"})),
        };
        if !token(&input.room)
            || !token(&input.host_token)
            || !token(&input.join_token)
            || input.host_token == input.join_token
        {
            return reply(400, json!({"error":"invalid room credentials"}));
        }
        let key = format!("room/{}", input.room);
        let record = Room {
            host_token: input.host_token,
            join_token: input.join_token,
            expires: now + TTL,
        };
        if !insert(&store, &key, &record, InsertMode::Add)? {
            if let Some(existing) = load::<Room>(&store, &key)? {
                if existing.host_token == record.host_token
                    && existing.join_token == record.join_token
                {
                    return reply(200, json!({"room":input.room}));
                }
            }
            return reply(409, json!({"error":"room already exists"}));
        }
        return reply(201, json!({"room":input.room}));
    }
    if parts.len() < 3 || !token(parts[1]) {
        return reply(400, json!({"error":"invalid signaling path"}));
    }
    let prefix = format!("room/{}", parts[1]);
    let Some(room) = load::<Room>(&store, &prefix)? else {
        return reply(
            404,
            json!({"error":"room not found; retry shortly or check invitation"}),
        );
    };
    if now >= room.expires {
        return reply(410, json!({"error":"signaling room expired"}));
    }
    let is_host = authorization == room.host_token;
    let is_guest = authorization == room.join_token;
    if !is_host && !is_guest {
        return reply(403, json!({"error":"invalid invitation"}));
    }
    if parts.len() == 3 && parts[2] == "offers" {
        if method == Method::GET && is_host {
            let mut offers = Vec::new();
            for slot in 1..=3 {
                if let Some(offer) = load::<Signal>(&store, &format!("{prefix}/offer/{slot}"))? {
                    offers.push(json!({"slot":slot,"peer_token":offer.peer_token,"sdp":offer.sdp}));
                }
            }
            return reply(200, json!({"offers":offers}));
        }
        if method == Method::POST && is_guest {
            let offer: Signal = match serde_json::from_slice(&body) {
                Ok(offer) if valid_signal(&offer) => offer,
                _ => return reply(400, json!({"error":"invalid WebRTC offer"})),
            };
            for slot in 1..=3 {
                let key = format!("{prefix}/offer/{slot}");
                if let Some(existing) = load::<Signal>(&store, &key)? {
                    if existing.peer_token == offer.peer_token {
                        return reply(200, json!({"slot":slot}));
                    }
                    continue;
                }
                if insert(&store, &key, &offer, InsertMode::Add)? {
                    return reply(201, json!({"slot":slot}));
                }
                // A concurrent insert may not yet be visible locally. Retry
                // this same slot on the next request, rather than claim two.
                return reply(409, json!({"error":"slot claim in progress; retry"}));
            }
            return reply(409, json!({"error":"room is full"}));
        }
    }
    if parts.len() == 4 && parts[2] == "answers" {
        let slot: u8 = match parts[3].parse() {
            Ok(slot @ 1..=3) => slot,
            _ => return reply(400, json!({"error":"invalid player slot"})),
        };
        let offer_key = format!("{prefix}/offer/{slot}");
        let answer_key = format!("{prefix}/answer/{slot}");
        if method == Method::PUT && is_host {
            let answer: Signal = match serde_json::from_slice(&body) {
                Ok(answer) if valid_signal(&answer) => answer,
                _ => return reply(400, json!({"error":"invalid WebRTC answer"})),
            };
            let Some(offer) = load::<Signal>(&store, &offer_key)? else {
                return reply(404, json!({"error":"offer not visible yet"}));
            };
            if offer.peer_token != answer.peer_token {
                return reply(409, json!({"error":"answer does not match offer"}));
            }
            if !insert(&store, &answer_key, &answer, InsertMode::Overwrite)? {
                return reply(409, json!({"error":"answer write conflicted; retry"}));
            }
            return reply(200, json!({"accepted":true}));
        }
        if method == Method::GET && is_guest {
            let peer = request.get_header_str("x-peer-token").unwrap_or("");
            let Some(offer) = load::<Signal>(&store, &offer_key)? else {
                return reply(404, json!({"error":"offer not visible yet"}));
            };
            if peer != offer.peer_token {
                return reply(403, json!({"error":"player token does not match slot"}));
            }
            return match load::<Signal>(&store, &answer_key)? {
                Some(answer) => reply(200, json!({"sdp":answer.sdp})),
                None => reply(202, json!({"pending":true})),
            };
        }
    }
    reply(403, json!({"error":"method or role not permitted"}))
}

#[fastly::main]
fn main(request: Request) -> Result<Response, Error> {
    let mut response = match route(request) {
        Ok(response) => response,
        Err(error) => {
            eprintln!("signaling failure: {error:?}");
            reply(503, json!({"error":"signaling storage unavailable; retry"}))?
        }
    };
    response.set_header("cache-control", "no-store");
    response.set_header("access-control-allow-origin", ORIGIN);
    response.set_header("access-control-allow-methods", "GET, POST, PUT, OPTIONS");
    response.set_header(
        "access-control-allow-headers",
        "authorization, content-type, x-peer-token",
    );
    response.set_header("vary", "origin");
    response.set_header("x-content-type-options", "nosniff");
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_capabilities_and_oversized_sdp() {
        let mut signal = Signal {
            peer_token: "a".repeat(32),
            sdp: "v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n".into(),
        };
        assert!(valid_signal(&signal));
        signal.peer_token = "../room".into();
        assert!(!valid_signal(&signal));
        signal.peer_token = "b".repeat(32);
        signal.sdp.push_str(&"x".repeat(24000));
        assert!(!valid_signal(&signal));
    }
}
