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
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

mod multiplayer_timing;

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
static DOOM_ENGINE_MODE: AtomicU8 = AtomicU8::new(0);
static DOOM_ENGINE_MODE_LOCK: Mutex<()> = Mutex::new(());
static DOOM_INPUT: Mutex<DoomInput> = Mutex::new(DoomInput {
    keys: 0,
    updated: 0,
});
static MULTIPLAYER_ROOM: Mutex<Option<MultiplayerRoom>> = Mutex::new(None);

const DOOM_FRAME_SIZE: usize = 320 * 200 + 768;
const DOOM_INPUT_TIMEOUT_NS: u64 = 750_000_000;
const MAX_SOUND_BYTES: usize = 1_000_000;
const MULTIPLAYER_PLAYERS: usize = 4;
const MULTIPLAYER_PLAYER_LEASE_NS: u64 = 60_000_000_000;
const ENGINE_MODE_SINGLEPLAYER: u8 = 1;
const ENGINE_MODE_MULTIPLAYER: u8 = 2;
const ENGINE_MODE_RETIRING: u8 = 3;

struct DoomInput {
    keys: u32,
    updated: u64,
}

struct MultiplayerRoom {
    id: String,
    browser_relay: bool,
    relay_mask: u32,
    players: [Option<String>; MULTIPLAYER_PLAYERS],
    keys: [u32; MULTIPLAYER_PLAYERS],
    input_updated: [u64; MULTIPLAYER_PLAYERS],
    frames: [Vec<u8>; MULTIPLAYER_PLAYERS],
    audio: [Vec<u8>; MULTIPLAYER_PLAYERS],
    last_activity: u64,
    sequence: u64,
    next_tick: u64,
    tick_interval: u64,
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
    fn nebula_doom_init_multiplayer();
    fn nebula_doom_multiplayer_step(
        keys: *const u32,
        ticks: u32,
        player_mask: u32,
        frames: *mut u8,
        frame_size: usize,
    ) -> i32;
    fn nebula_doom_next_sound_for_player(player: i32, sound: *mut DoomSound) -> i32;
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
            Some("/doom/multiplayer") | Some("/doom/multiplayer/") => {
                drop(request);
                return answer_with_type(
                    include_str!("doom_multiplayer.html"),
                    "text/html; charset=utf-8",
                );
            }
            Some("/doom/multiplayer/rooms") => {
                let is_post = matches!(request.get_method(), Method::Post);
                drop(request);
                return multiplayer_create(&path, is_post);
            }
            Some("/doom/multiplayer/relay") | Some("/doom/multiplayer/relay/") => {
                drop(request);
                return answer_with_type(
                    include_str!("doom_multiplayer.html"),
                    "text/html; charset=utf-8",
                );
            }
            Some("/doom/multiplayer/relay.js") => {
                drop(request);
                return answer_with_type(
                    include_str!("doom_relay.js"),
                    "text/javascript; charset=utf-8",
                );
            }
            Some("/doom/multiplayer/relay/frame") => {
                let is_post = matches!(request.get_method(), Method::Post);
                drop(request);
                return multiplayer_relay_frame(&path, is_post);
            }
            Some("/doom/multiplayer/join") => {
                let is_post = matches!(request.get_method(), Method::Post);
                drop(request);
                return multiplayer_join(&path, is_post);
            }
            Some("/doom/multiplayer/frame") => {
                let is_post = matches!(request.get_method(), Method::Post);
                drop(request);
                return multiplayer_frame(&path, is_post);
            }
            Some("/doom/music.js") => {
                drop(request);
                return answer_with_type(
                    include_str!("music.js"),
                    "text/javascript; charset=utf-8",
                );
            }
            Some("/doom/input") => {
                let is_post = matches!(request.get_method(), Method::Post);
                drop(request);
                return doom_input(&path, is_post);
            }
            Some("/doom/capacity") => {
                drop(request);
                return answer(&format!(
                    "{{\"limit\":{},\"capacity\":{},\"streaming\":{},\"engine_mode\":\"{}\"}}\n",
                    nebula::host::concurrency::limit(),
                    nebula::host::concurrency::capacity(),
                    DOOM_BUSY.load(Ordering::Acquire),
                    engine_mode_name()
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

fn multiplayer_create(path: &str, is_post: bool) -> Result<Response, ErrorCode> {
    if !is_post {
        return response_with_status("POST required\n", "text/plain", 405);
    }
    let Some(host_token) = query_param(path, "token").filter(|value| is_hex_token(value)) else {
        return response_with_status("invalid host token\n", "text/plain", 400);
    };
    let mut current = match MULTIPLAYER_ROOM.lock() {
        Ok(room) => room,
        Err(error) => {
            eprintln!("DOOM multiplayer room lock poisoned: {error}");
            return response_with_status("room unavailable\n", "text/plain", 500);
        }
    };
    let now = wasi::clocks::monotonic_clock::now();
    if current
        .as_ref()
        .is_some_and(|room| multiplayer_timing::room_is_idle(now, room.last_activity))
    {
        eprintln!("retiring instance with an inactive DOOM multiplayer room");
        *current = None;
    }
    if let Some(room) = current.as_mut() {
        if room.players[0].as_deref() == Some(host_token) {
            room.last_activity = now;
            return multiplayer_room_response(room, 0);
        }
        return response_with_status(
            "this instance already hosts a multiplayer room\n",
            "text/plain",
            503,
        );
    }

    let Some(room_id) = random_hex_token() else {
        eprintln!("WASI random source returned an incomplete room id");
        return response_with_status("room id unavailable\n", "text/plain", 500);
    };
    let mode_guard = match DOOM_ENGINE_MODE_LOCK.lock() {
        Ok(guard) => guard,
        Err(error) => {
            eprintln!("DOOM engine mode lock poisoned: {error}");
            return response_with_status("DOOM engine unavailable\n", "text/plain", 500);
        }
    };
    if DOOM_BUSY.load(Ordering::Acquire) {
        return response_with_status(
            "a single-player stream is active on this instance\n",
            "text/plain",
            503,
        );
    }
    let engine_mode = DOOM_ENGINE_MODE.load(Ordering::Acquire);
    if engine_mode != 0 || DOOM_INITIALIZED.load(Ordering::Acquire) {
        if engine_mode != ENGINE_MODE_RETIRING {
            DOOM_ENGINE_MODE.store(ENGINE_MODE_RETIRING, Ordering::Release);
            nebula::host::concurrency::request_shutdown();
        }
        return response_with_status(
            "replacing an instance with an existing DOOM engine\n",
            "text/plain",
            503,
        );
    }
    DOOM_ENGINE_MODE.store(ENGINE_MODE_MULTIPLAYER, Ordering::Release);
    drop(mode_guard);

    let limit = nebula::host::concurrency::limit();
    nebula::host::concurrency::set_capacity(limit);
    unsafe { nebula_doom_init_multiplayer() };
    DOOM_INITIALIZED.store(true, Ordering::Release);
    let tick_rate = unsafe { nebula_doom_ticrate() };
    if tick_rate <= 0 {
        eprintln!("DOOM returned an invalid multiplayer tic rate: {tick_rate}");
        return response_with_status("multiplayer engine unavailable\n", "text/plain", 500);
    }

    let mut players = std::array::from_fn(|_| None);
    players[0] = Some(host_token.to_owned());
    *current = Some(MultiplayerRoom {
        id: room_id,
        browser_relay: query_param(path, "relay") == Some("1"),
        relay_mask: 0,
        players,
        keys: [0; MULTIPLAYER_PLAYERS],
        input_updated: [0; MULTIPLAYER_PLAYERS],
        frames: std::array::from_fn(|_| Vec::new()),
        audio: std::array::from_fn(|_| Vec::new()),
        last_activity: wasi::clocks::monotonic_clock::now(),
        sequence: 0,
        next_tick: 0,
        tick_interval: 1_000_000_000u64 / tick_rate as u64,
    });
    multiplayer_room_response(current.as_ref().expect("room was just created"), 0)
}

fn multiplayer_join(path: &str, is_post: bool) -> Result<Response, ErrorCode> {
    if !is_post {
        return response_with_status("POST required\n", "text/plain", 405);
    }
    let Some(room_id) = query_param(path, "room").filter(|value| is_hex_token(value)) else {
        return response_with_status("invalid room id\n", "text/plain", 400);
    };
    let Some(token) = query_param(path, "token").filter(|value| is_hex_token(value)) else {
        return response_with_status("invalid player token\n", "text/plain", 400);
    };
    let mut current = match MULTIPLAYER_ROOM.lock() {
        Ok(room) => room,
        Err(error) => {
            eprintln!("DOOM multiplayer room lock poisoned: {error}");
            return response_with_status("room unavailable\n", "text/plain", 500);
        }
    };
    let Some(room) = current.as_mut().filter(|room| room.id == room_id) else {
        return response_with_status("room is not on this instance\n", "text/plain", 404);
    };
    if room.browser_relay {
        return response_with_status("use the host's WebRTC invitation\n", "text/plain", 409);
    }

    let now = wasi::clocks::monotonic_clock::now();
    for player in 1..MULTIPLAYER_PLAYERS {
        if room.players[player].is_some()
            && now.saturating_sub(room.input_updated[player]) > MULTIPLAYER_PLAYER_LEASE_NS
        {
            room.players[player] = None;
            room.keys[player] = 0;
            room.input_updated[player] = 0;
        }
    }
    let player = if let Some(player) = room
        .players
        .iter()
        .position(|existing| existing.as_deref() == Some(token))
    {
        player
    } else if let Some(player) = room.players.iter().position(Option::is_none) {
        room.players[player] = Some(token.to_owned());
        room.frames[player].clear();
        player
    } else {
        return response_with_status("room is full\n", "text/plain", 409);
    };
    room.input_updated[player] = now;
    room.last_activity = now;
    multiplayer_room_response(room, player)
}

fn multiplayer_frame(path: &str, is_post: bool) -> Result<Response, ErrorCode> {
    if !is_post {
        return response_with_status("POST required\n", "text/plain", 405);
    }
    let Some(room_id) = query_param(path, "room").filter(|value| is_hex_token(value)) else {
        return response_with_status("invalid room id\n", "text/plain", 400);
    };
    let Some(token) = query_param(path, "token").filter(|value| is_hex_token(value)) else {
        return response_with_status("invalid player token\n", "text/plain", 400);
    };
    let Some(player) = query_param(path, "player")
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|player| *player < MULTIPLAYER_PLAYERS)
    else {
        return response_with_status("invalid player index\n", "text/plain", 400);
    };
    let Some(keys) = query_param(path, "keys")
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|keys| *keys < (1 << 9))
    else {
        return response_with_status("invalid keys\n", "text/plain", 400);
    };

    let mut current = match MULTIPLAYER_ROOM.lock() {
        Ok(room) => room,
        Err(error) => {
            eprintln!("DOOM multiplayer room lock poisoned: {error}");
            return response_with_status("room unavailable\n", "text/plain", 500);
        }
    };
    let Some(room) = current.as_mut().filter(|room| room.id == room_id) else {
        return response_with_status("room is not on this instance\n", "text/plain", 404);
    };
    if room.browser_relay {
        return response_with_status("use the browser relay endpoint\n", "text/plain", 409);
    }
    if room.players[player].as_deref() != Some(token) {
        return response_with_status(
            "player token does not match this room slot\n",
            "text/plain",
            403,
        );
    }
    let now = wasi::clocks::monotonic_clock::now();
    room.keys[player] = keys;
    room.input_updated[player] = now;

    let current_keys = std::array::from_fn(|index| {
        if room.players[index].is_some()
            && now.saturating_sub(room.input_updated[index]) <= DOOM_INPUT_TIMEOUT_NS
        {
            room.keys[index]
        } else {
            0
        }
    });
    let player_mask = room
        .players
        .iter()
        .enumerate()
        .fold(0, |mask, (index, slot)| {
            mask | (u32::from(slot.is_some()) << index)
        });
    if let Err(message) = advance_multiplayer(room, now, current_keys, player_mask) {
        return response_with_status(message, "text/plain", 500);
    }
    room.last_activity = now;
    match multiplayer_packet(room, player) {
        Ok(packet) => answer_bytes(packet, "application/octet-stream"),
        Err(message) => response_with_status(message, "text/plain", 500),
    }
}

fn advance_multiplayer(
    room: &mut MultiplayerRoom,
    now: u64,
    current_keys: [u32; MULTIPLAYER_PLAYERS],
    player_mask: u32,
) -> Result<(), &'static str> {
    let (ticks, next_tick) = multiplayer_timing::due_ticks(now, room.next_tick, room.tick_interval);
    let missing_mask = room
        .frames
        .iter()
        .enumerate()
        .fold(0, |mask, (index, frame)| {
            mask | (u32::from(frame.is_empty()) << index)
        })
        & player_mask;
    if ticks > 0 || missing_mask != 0 {
        let render_mask = if ticks > 0 { player_mask } else { missing_mask };
        let mut frame_data = vec![0; DOOM_FRAME_SIZE * MULTIPLAYER_PLAYERS];
        if unsafe {
            nebula_doom_multiplayer_step(
                current_keys.as_ptr(),
                ticks,
                render_mask,
                frame_data.as_mut_ptr(),
                DOOM_FRAME_SIZE,
            )
        } != 0
        {
            eprintln!("DOOM returned invalid multiplayer frames");
            return Err("multiplayer frame unavailable\n");
        }
        for (index, frame) in room.frames.iter_mut().enumerate() {
            if render_mask & (1 << index) != 0 {
                let start = index * DOOM_FRAME_SIZE;
                frame.clear();
                frame.extend_from_slice(&frame_data[start..start + DOOM_FRAME_SIZE]);
            }
        }
        if ticks > 0 {
            room.audio = collect_multiplayer_audio();
            room.sequence = room.sequence.wrapping_add(1);
            room.next_tick = next_tick;
        }
    }
    Ok(())
}

fn multiplayer_packet(room: &MultiplayerRoom, player: usize) -> Result<Vec<u8>, &'static str> {
    if room.frames[player].len() != DOOM_FRAME_SIZE {
        eprintln!("DOOM multiplayer frame cache has invalid size");
        return Err("multiplayer frame unavailable\n");
    }
    let audio = &room.audio[player];
    if audio.len() > MAX_SOUND_BYTES {
        eprintln!("DOOM multiplayer audio cache exceeds the frame limit");
        return Err("multiplayer audio unavailable\n");
    }

    let mut response = Vec::with_capacity(12 + DOOM_FRAME_SIZE + audio.len());
    response.extend_from_slice(&room.sequence.to_le_bytes());
    response.extend_from_slice(&room.frames[player]);
    response.extend_from_slice(&(audio.len() as u32).to_le_bytes());
    response.extend_from_slice(audio);
    Ok(response)
}

fn multiplayer_relay_frame(path: &str, is_post: bool) -> Result<Response, ErrorCode> {
    if !is_post {
        return response_with_status("POST required\n", "text/plain", 405);
    }
    let Some(room_id) = query_param(path, "room").filter(|value| is_hex_token(value)) else {
        return response_with_status("invalid room id\n", "text/plain", 400);
    };
    let Some(token) = query_param(path, "token").filter(|value| is_hex_token(value)) else {
        return response_with_status("invalid host token\n", "text/plain", 400);
    };
    let Some(mask) = query_param(path, "mask")
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|value| *value < 16 && value & 1 == 1)
    else {
        return response_with_status("invalid player mask\n", "text/plain", 400);
    };
    let Some(keys) = query_param(path, "keys").and_then(multiplayer_timing::relay_keys) else {
        return response_with_status("four valid input masks required\n", "text/plain", 400);
    };
    let mut current = match MULTIPLAYER_ROOM.lock() {
        Ok(room) => room,
        Err(error) => {
            eprintln!("DOOM relay room lock poisoned: {error}");
            return response_with_status("room unavailable\n", "text/plain", 500);
        }
    };
    let Some(room) = current.as_mut().filter(|room| room.id == room_id) else {
        return response_with_status("room is not on this instance\n", "text/plain", 404);
    };
    if !room.browser_relay || room.players[0].as_deref() != Some(token) {
        return response_with_status("relay host authorization required\n", "text/plain", 403);
    }
    let newly_connected = mask & !room.relay_mask;
    if newly_connected != 0 {
        unsafe { nebula_doom_replay_music() };
        for player in 0..MULTIPLAYER_PLAYERS {
            if newly_connected & (1 << player) != 0 {
                room.frames[player].clear();
            }
        }
    }
    room.relay_mask = mask;
    let current_keys = std::array::from_fn(|index| {
        if mask & (1 << index) != 0 {
            keys[index]
        } else {
            0
        }
    });
    let now = wasi::clocks::monotonic_clock::now();
    if let Err(message) = advance_multiplayer(room, now, current_keys, mask) {
        return response_with_status(message, "text/plain", 500);
    }
    room.last_activity = now;
    let mut response = b"DMR1".to_vec();
    for player in 0..MULTIPLAYER_PLAYERS {
        if mask & (1 << player) == 0 {
            continue;
        }
        let packet = match multiplayer_packet(room, player) {
            Ok(packet) => packet,
            Err(message) => return response_with_status(message, "text/plain", 500),
        };
        response.push(player as u8);
        response.extend_from_slice(&(packet.len() as u32).to_le_bytes());
        response.extend_from_slice(&packet);
    }
    answer_bytes(response, "application/octet-stream")
}

fn multiplayer_room_response(room: &MultiplayerRoom, player: usize) -> Result<Response, ErrorCode> {
    let connected = room.players.iter().filter(|slot| slot.is_some()).count();
    answer(&format!(
        "{{\"room\":\"{}\",\"player\":{player},\"players\":{connected},\"capacity\":{MULTIPLAYER_PLAYERS}}}\n",
        room.id
    ))
}

fn collect_multiplayer_audio() -> [Vec<u8>; MULTIPLAYER_PLAYERS] {
    let mut shared_music = Vec::new();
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
            eprintln!("DOOM multiplayer music data is invalid or too large");
        } else {
            shared_music.extend_from_slice(&[255, music.separation.min(1) as u8, 0]);
            shared_music.extend_from_slice(&music.length.to_le_bytes());
            if length > 0 {
                shared_music
                    .extend_from_slice(unsafe { std::slice::from_raw_parts(music.data, length) });
            }
        }
    }

    let mut audio: [Vec<u8>; MULTIPLAYER_PLAYERS] = std::array::from_fn(|_| shared_music.clone());
    for (player, player_audio) in audio.iter_mut().enumerate() {
        loop {
            let mut sound = DoomSound {
                data: std::ptr::null(),
                length: 0,
                volume: 0,
                separation: 0,
                pitch: 0,
            };
            let result = unsafe { nebula_doom_next_sound_for_player(player as i32, &mut sound) };
            if result == 0 {
                break;
            }
            if result < 0 {
                continue;
            }
            let length = sound.length as usize;
            if sound.data.is_null()
                || length < 8
                || length > MAX_SOUND_BYTES.saturating_sub(player_audio.len() + 7)
            {
                eprintln!("DOOM multiplayer sound sample is invalid or exceeds the frame limit");
                continue;
            }
            player_audio.push(sound.volume.min(127) as u8);
            player_audio.push(sound.separation.min(255) as u8);
            player_audio.push(sound.pitch.clamp(1, 255) as u8);
            player_audio.extend_from_slice(&sound.length.to_le_bytes());
            player_audio
                .extend_from_slice(unsafe { std::slice::from_raw_parts(sound.data, length) });
        }
    }
    audio
}

fn doom_stream() -> Result<Response, ErrorCode> {
    let mode_guard = match DOOM_ENGINE_MODE_LOCK.lock() {
        Ok(guard) => guard,
        Err(error) => {
            eprintln!("DOOM engine mode lock poisoned: {error}");
            return response_with_status("DOOM engine unavailable\n", "text/plain", 500);
        }
    };
    let engine_mode = DOOM_ENGINE_MODE.load(Ordering::Acquire);
    if engine_mode == ENGINE_MODE_MULTIPLAYER || engine_mode == ENGINE_MODE_RETIRING {
        return response_with_status(
            "DOOM engine is unavailable on this instance\n",
            "text/plain",
            503,
        );
    }
    if DOOM_BUSY
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return response_with_status("DOOM instance busy\n", "text/plain", 503);
    }
    if engine_mode == 0 {
        DOOM_ENGINE_MODE.store(ENGINE_MODE_SINGLEPLAYER, Ordering::Release);
    }
    drop(mode_guard);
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

fn query_param<'a>(path: &'a str, name: &str) -> Option<&'a str> {
    path.split_once('?')?
        .1
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
}

fn engine_mode_name() -> &'static str {
    match DOOM_ENGINE_MODE.load(Ordering::Acquire) {
        ENGINE_MODE_SINGLEPLAYER => "singleplayer",
        ENGINE_MODE_MULTIPLAYER => "multiplayer",
        ENGINE_MODE_RETIRING => "retiring",
        _ => "idle",
    }
}

fn is_hex_token(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn random_hex_token() -> Option<String> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let bytes = wasi::random::random::get_random_bytes(16);
    if bytes.len() != 16 {
        return None;
    }
    let mut token = String::with_capacity(32);
    for byte in bytes {
        token.push(HEX[(byte >> 4) as usize] as char);
        token.push(HEX[(byte & 0x0f) as usize] as char);
    }
    Some(token)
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

fn answer_bytes(body: Vec<u8>, content_type: &str) -> Result<Response, ErrorCode> {
    streaming_response(content_type, Some(body))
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
