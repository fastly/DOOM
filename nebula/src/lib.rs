//! A per-instance URL hit counter and an experimental streaming game demo.
//!
//! Forwards nothing, so a deployment needs no origin and no `outbound_allow`. What it adds over
//! `smoke-test` is state.
//!
//! ## Counts are per **instance**, not per service
//!
//! A global lives in one instance's linear memory, and each instance gets its own store:
//!
//! - Sequential requests may land on one warm instance and count upward.
//! - Concurrent requests can split across instances, each with its own count.
//! - A retired instance takes its counts with it.
//!
//! A service-wide total would need shared state nebula deliberately withholds.
//!
//! ## What counts as the same URL
//!
//! The absolute URL when the request has a scheme and authority, otherwise the path. The query is part of
//! the key, so `/a?x=1` and `/a?x=2` are different URLs.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

wit_bindgen::generate!({
    world: "nebula:host/middleware",
    path: "wit",
    generate_all,
});

use exports::nebula::host::lifecycle::{Guest as LifecycleGuest, Signal};
use exports::wasi::http::handler::{ErrorCode, Guest as HttpGuest, Request, Response};
use wasi::http::types::{Method, Scheme};

/// Every URL this instance has served, and how often.
static HITS: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());
static DOOM_BUSY: AtomicBool = AtomicBool::new(false);
static DOOM_INITIALIZED: AtomicBool = AtomicBool::new(false);
static DOOM_INPUT: Mutex<DoomInput> = Mutex::new(DoomInput {
    keys: 0,
    updated: 0,
});

const DOOM_FRAME_SIZE: usize = 320 * 200 + 768;
const DOOM_INPUT_TIMEOUT_NS: u64 = 750_000_000;
const MAX_SOUND_BYTES: usize = 1_000_000;

struct DoomInput {
    keys: u32,
    updated: u64,
}

#[repr(C)]
struct DoomSound {
    data: *const u8,
    length: u32,
    volume: u32,
    separation: u32,
    pitch: u32,
}

unsafe extern "C" {
    fn nebula_doom_init();
    fn nebula_doom_frame(buffer: *mut u8, capacity: usize) -> i32;
    fn nebula_doom_ticrate() -> i32;
    fn nebula_doom_set_keys(keys: u32);
    fn nebula_doom_next_sound(sound: *mut DoomSound) -> i32;
    fn nebula_doom_next_music(sound: *mut DoomSound) -> i32;
    fn nebula_doom_replay_music();
}

struct DoomGuard;

impl Drop for DoomGuard {
    fn drop(&mut self) {
        match DOOM_INPUT.lock() {
            Ok(mut input) => input.keys = 0,
            Err(error) => eprintln!("DOOM input lock poisoned on disconnect: {error}"),
        }
        DOOM_BUSY.store(false, Ordering::Release);
    }
}

struct Component;

impl HttpGuest for Component {
    async fn handle(request: Request) -> Result<Response, ErrorCode> {
        let path = request.get_path_with_query().unwrap_or_default();
        match path.split('?').next() {
            Some("/doom") | Some("/doom/") => {
                drop(request);
                return answer_with_type(include_str!("doom.html"), "text/html; charset=utf-8");
            }
            Some("/doom/frames") => {
                drop(request);
                return doom_stream();
            }
            Some("/doom/music.js") => {
                drop(request);
                return answer_with_type(include_str!("music.js"), "text/javascript; charset=utf-8");
            }
            Some("/doom/input") => {
                let is_post = matches!(request.get_method(), Method::Post);
                drop(request);
                return doom_input(&path, is_post);
            }
            Some("/doom/capacity") => {
                drop(request);
                return answer(&format!(
                    "{{\"limit\":{},\"capacity\":{},\"streaming\":{}}}\n",
                    nebula::host::concurrency::limit(),
                    nebula::host::concurrency::capacity(),
                    DOOM_BUSY.load(Ordering::Acquire)
                ));
            }
            Some("/game") | Some("/game/") => {
                drop(request);
                return answer_with_type(include_str!("game.html"), "text/html; charset=utf-8");
            }
            Some("/game/events") => {
                drop(request);
                return game_events();
            }
            _ => {}
        }

        let url = url_of(&request);
        drop(request);

        let hits = match HITS.lock() {
            Ok(mut hits) => {
                let count = hits.entry(url.clone()).or_insert(0);
                *count += 1;
                *count
            }
            Err(poisoned) => {
                eprintln!("hit-counter: the counter is poisoned: {poisoned}");
                0
            }
        };

        println!("hit-counter: {url} -> {hits}");
        answer(&format!("{{\"url\":{},\"hits\":{hits}}}\n", quote(&url)))
    }
}

impl LifecycleGuest for Component {
    async fn notify(sig: Signal) {
        match sig {
            Signal::Shutdown(grace_ms) => match HITS.lock() {
                Ok(hits) => {
                    let total: u64 = hits.values().sum();
                    println!(
                        "hit-counter: shutdown(grace={grace_ms}ms) after {total} request(s) across {} \
                         url(s)",
                        hits.len()
                    );
                    for (url, count) in hits.iter() {
                        println!("hit-counter: final {url} = {count}");
                    }
                }
                Err(poisoned) => {
                    eprintln!("hit-counter: shutdown with a poisoned counter: {poisoned}");
                }
            },
        }
    }
}

/// The URL this request landed on, used as the key and reported as `url`.
fn url_of(request: &Request) -> String {
    let path = request
        .get_path_with_query()
        .unwrap_or_else(|| "/".to_owned());
    match (request.get_scheme(), request.get_authority()) {
        (Some(scheme), Some(authority)) => format!("{}://{authority}{path}", scheme_str(&scheme)),
        _ => path,
    }
}

/// A scheme as it appears in a URL.
fn scheme_str(scheme: &Scheme) -> &str {
    match scheme {
        Scheme::Http => "http",
        Scheme::Https => "https",
        Scheme::Other(other) => other,
    }
}

/// A JSON string literal for `value`.
fn quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A `200` carrying `body`, written from a spawned task.
fn answer(body: &str) -> Result<Response, ErrorCode> {
    answer_with_type(body, "application/json")
}

fn answer_with_type(body: &str, content_type: &str) -> Result<Response, ErrorCode> {
    streaming_response(content_type, Some(body.as_bytes().to_vec()))
}

fn game_events() -> Result<Response, ErrorCode> {
    streaming_response("text/event-stream", None)
}

fn doom_input(path: &str, is_post: bool) -> Result<Response, ErrorCode> {
    if !is_post {
        return response_with_status("POST required\n", "text/plain", 405);
    }
    let keys = path
        .strip_prefix("/doom/input?keys=")
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|value| *value < (1 << 9));
    let Some(keys) = keys else {
        return response_with_status("invalid keys\n", "text/plain", 400);
    };
    if !DOOM_BUSY.load(Ordering::Acquire) {
        return response_with_status("no DOOM stream on this instance\n", "text/plain", 409);
    }
    match DOOM_INPUT.lock() {
        Ok(mut input) => {
            input.keys = keys;
            input.updated = wasi::clocks::monotonic_clock::now();
        }
        Err(error) => {
            eprintln!("DOOM input lock poisoned: {error}");
            return response_with_status("input unavailable\n", "text/plain", 500);
        }
    }
    answer("{\"accepted\":true}\n")
}

fn doom_stream() -> Result<Response, ErrorCode> {
    if DOOM_BUSY
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return response_with_status("DOOM instance busy\n", "text/plain", 503);
    }
    let guard = DoomGuard;
    let limit = nebula::host::concurrency::limit();
    nebula::host::concurrency::set_capacity(limit);
    let headers = wasi::http::types::Headers::new();
    headers
        .append("content-type", b"application/octet-stream")
        .expect("valid header");
    headers
        .append("cache-control", b"no-store, no-transform")
        .expect("valid header");
    headers
        .append("x-doom-concurrency-limit", limit.to_string().as_bytes())
        .expect("valid header");
    headers
        .append("x-doom-stream-format", b"frame-audio-v2")
        .expect("valid header");
    let (mut body_tx, body_rx) = crate::wit_stream::new::<u8>();
    let (trailers_tx, trailers_rx) = crate::wit_future::new(|| Ok(None));
    let (response, _transmit) =
        wasi::http::types::Response::new(headers, Some(body_rx), trailers_rx);
    response.set_status_code(200).expect("valid status");

    wit_bindgen::spawn_local(async move {
        let _guard = guard;
        if !DOOM_INITIALIZED.load(Ordering::Acquire) {
            // The guard ensures that no other task can enter the C engine.
            unsafe { nebula_doom_init() };
            DOOM_INITIALIZED.store(true, Ordering::Release);
        } else {
            unsafe { nebula_doom_replay_music() };
        }
        let tick_rate = u64::try_from(unsafe { nebula_doom_ticrate() })
            .expect("DOOM tic rate must be nonnegative");
        assert!(tick_rate > 0, "DOOM tic rate must be positive");
        let start = wasi::clocks::monotonic_clock::now();
        loop {
            let now = wasi::clocks::monotonic_clock::now();
            let keys = match DOOM_INPUT.lock() {
                Ok(input) if now.saturating_sub(input.updated) <= DOOM_INPUT_TIMEOUT_NS => {
                    input.keys
                }
                Ok(_) => 0,
                Err(error) => {
                    eprintln!("DOOM input lock poisoned during frame: {error}");
                    break;
                }
            };
            // The input handler only writes shared state; the engine is entered by this task alone.
            unsafe { nebula_doom_set_keys(keys) };
            let mut frame = vec![0; DOOM_FRAME_SIZE];
            if unsafe { nebula_doom_frame(frame.as_mut_ptr(), frame.len()) } != 0 {
                eprintln!("DOOM returned an invalid frame");
                break;
            }
            let mut audio = Vec::new();
            let mut music = DoomSound {
                data: std::ptr::null(),
                length: 0,
                volume: 0,
                separation: 0,
                pitch: 0,
            };
            if unsafe { nebula_doom_next_music(&mut music) } > 0 {
                let length = music.length as usize;
                if length > MAX_SOUND_BYTES - 7 || (length > 0 && music.data.is_null()) {
                    eprintln!("DOOM music data is invalid or too large");
                } else {
                    audio.extend_from_slice(&[255, music.separation.min(1) as u8, 0]);
                    audio.extend_from_slice(&music.length.to_le_bytes());
                    if length > 0 {
                        // Copy the WAD lump before another engine call can evict it.
                        audio.extend_from_slice(unsafe {
                            std::slice::from_raw_parts(music.data, length)
                        });
                    }
                }
            }
            loop {
                let mut sound = DoomSound {
                    data: std::ptr::null(),
                    length: 0,
                    volume: 0,
                    separation: 0,
                    pitch: 0,
                };
                let result = unsafe { nebula_doom_next_sound(&mut sound) };
                if result == 0 {
                    break;
                }
                if result < 0 {
                    continue;
                }
                let length = sound.length as usize;
                if sound.data.is_null()
                    || length < 8
                    || length > MAX_SOUND_BYTES.saturating_sub(audio.len() + 7)
                {
                    eprintln!("DOOM sound sample is invalid or exceeds frame audio limit");
                    continue;
                }
                audio.push(sound.volume.min(127) as u8);
                audio.push(sound.separation.min(255) as u8);
                audio.push(sound.pitch.clamp(1, 255) as u8);
                audio.extend_from_slice(&sound.length.to_le_bytes());
                // The engine owns this lump; copy it before the next engine call can evict it.
                audio.extend_from_slice(unsafe { std::slice::from_raw_parts(sound.data, length) });
            }
            frame.extend_from_slice(&(audio.len() as u32).to_le_bytes());
            frame.extend_from_slice(&audio);
            if !body_tx.write_all(frame).await.is_empty() {
                break;
            }
            let elapsed = wasi::clocks::monotonic_clock::now() - start;
            let next_tick = elapsed * tick_rate / 1_000_000_000 + 1;
            let deadline = (next_tick * 1_000_000_000).div_ceil(tick_rate);
            wasi::clocks::monotonic_clock::wait_until(start + deadline).await;
        }
        drop(body_tx);
        drop(trailers_tx);
    });
    Ok(response)
}

fn response_with_status(
    body: &str,
    content_type: &str,
    status: u16,
) -> Result<Response, ErrorCode> {
    let response = answer_with_type(body, content_type)?;
    response.set_status_code(status).expect("valid status");
    Ok(response)
}
fn streaming_response(content_type: &str, body: Option<Vec<u8>>) -> Result<Response, ErrorCode> {
    let headers = wasi::http::types::Headers::new();
    headers
        .append("content-type", content_type.as_bytes())
        .expect("content-type is a well-formed header");
    headers
        .append("cache-control", b"no-store, no-transform")
        .expect("cache-control is a well-formed header");

    let (mut body_tx, body_rx) = crate::wit_stream::new::<u8>();
    let (trailers_tx, trailers_rx) = crate::wit_future::new(|| Ok(None));
    let (response, _transmit) =
        wasi::http::types::Response::new(headers, Some(body_rx), trailers_rx);
    response
        .set_status_code(200)
        .expect("200 is a valid status code");

    wit_bindgen::spawn_local(async move {
        if let Some(bytes) = body {
            if !body_tx.write_all(bytes).await.is_empty() {
                eprintln!("response body: client disconnected before receiving all bytes");
            }
        } else {
            let start = wasi::clocks::monotonic_clock::now();
            loop {
                let now = wasi::clocks::monotonic_clock::now();
                let frame = (now - start) / 33_333_333;
                let position = frame % 240;
                let x = if position <= 120 {
                    position
                } else {
                    240 - position
                };
                let event = format!("data: {{\"frame\":{frame},\"x\":{x}}}\n\n");
                if !body_tx.write_all(event.into_bytes()).await.is_empty() {
                    break;
                }
                let next_frame = (wasi::clocks::monotonic_clock::now() - start) / 33_333_333 + 1;
                wasi::clocks::monotonic_clock::wait_until(start + next_frame * 33_333_333).await;
            }
        }
        drop(body_tx);
        drop(trailers_tx);
    });

    Ok(response)
}

export!(Component);
