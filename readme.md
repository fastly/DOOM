# DOOM on Fastly Compute

There is a multi-step process to building DOOM for Compute, as it is cobbled together from pieces of different eras.

1. If you need to change the HTML that drives the app, you should modify `index.html` or `index_sp.html` depending on whether you are building the single player or (unsupported) multiplayer version. Then, compile and run `prepweb` by doing `cc prepweb.c -o prepweb` and then running `./prepweb <index>` with either 1 (multiplayer) or 2 (singleplayer). So `./prepweb 2` would prep `index_sp.html` into the `linuxdoom-1.10` directory. The reason this is done is to append newlines onto it so that the C can more easily load it when it needs to serve it. (see `memorywad.`). If there's a better way to handle that load, please feel free to fix this.

2. navigate to the `linuxdoom-1.10` directory and run `make`.

3. navigate to the `compute` folder and run `fastly compute pack -w ../linuxdoom-1.10/linux/linuxxdoom && fastly compute deploy`
NOTE: jliew@fastly.com currently has access to the Compute service so you will need to talk to them.

# References

[Fastly DOOM Demo Documentation](https://www.fastly.com/documentation/solutions/demos/doom/)

[Fastly Blog: Porting DOOM to Compute@Edge](https://www.fastly.com/blog/compute-edge-porting-the-iconic-video-game-doom)

## Nebula streaming prototype

The separate `nebula` guest streams 320×200 frames at a target of one frame per
DOOM tic (35 per second). Open `https://nebula.justinliew.net/doom` after
deploying. Controls are experimental: the browser sends key state separately
and input only works if its request reaches a streaming instance with spare
concurrency. Input is unauthenticated, so anyone can control a game reached by
their request. There are no checkpoints; game state is per instance and can
disappear when an instance is retired. Only one stream at a time can use each
instance's engine. The uncompressed stream uses roughly 2.3 MB/s per viewer.
Touch devices show movement, strafe, fire, use and run buttons below the canvas.
Hold multiple buttons together to combine actions. Releasing a touch or leaving
the page clears its input. Press a game key or touch a control to enable browser sound. The guest
sends sound effects and music changes with the video stream. Music uses a
lightweight browser synthesizer, so instruments do not match the original
soundtrack.

The multiplayer deathmatch is a separate page at
`https://nebula.justinliew.net/doom/multiplayer`. Create a room and share its
link with up to three other players. All players' inputs advance one shared
four-player deathmatch without monsters; each player receives their own rendered view and
positional sound effects. The browser retries room requests until they reach
the instance hosting that room. Viewpoints are rendered for occupied slots;
bandwidth and rendering work scale with the number of connected viewers, up to
four. Multiplayer uses HTTP polling and may feel less responsive than the
single-player stream, especially with higher latency.

On touch devices, use the on-screen movement, strafe, fire, use and run buttons;
they support simultaneous touches. Open the host's room link to join
automatically, or paste the link or room code into the lobby and tap Join room.
Room searches can be cancelled and retried.

### Browser-hosted WebRTC prototype

Open `https://nebula.justinliew.net/doom/multiplayer/relay` and select
**Host WebRTC game**. Player 1 creates the Nebula engine and receives an
invitation link. Share that complete link (including its `#` fragment) with
up to three friends. Remote players exchange inputs, frames and positional
audio directly with Player 1 over WebRTC; they never join or poll the Nebula
engine themselves. Keyboard and touch controls are supported.

Connection offers and answers go through the separate Fastly Compute service
in `compute/signaling`, backed by the `signals` KV resource. It carries no
game inputs, video or audio. Signaling records expire after one hour. Invitation
links grant room access; keep them private. Host engine credentials are never
sent to remote players or the signaling service. Claimed guest slots are not
reused in this prototype: create a new room to replace a disconnected player.

The host must keep its tab open and foregrounded. Its upload bandwidth scales
with remote viewers (about 2.3 MB/s per player before audio/protocol overhead).
This reduces engine-affinity requests to one browser but does **not** make
the host's Nebula requests sticky; the host still retries wrong-instance
responses, and engine retirement loses the room. WebRTC uses public Google
STUN for NAT discovery; no TURN relay is configured, so restrictive networks
or some mobile/carrier NATs may not connect. Such failures are reported rather
than falling back to instance-local joining.
If ICE gathering is still incomplete after 15 seconds, the browser tries the
candidates already gathered; without any candidates it reports a setup error.
Later candidates are not signaled, so some networks may still require TURN.
The joining page distinguishes waiting for Player 1's signaling answer from
establishing the direct WebRTC connection. A player leaving an established
connection is reported as a disconnection, not an initial TURN-related failure.

The host-only POST endpoint `/doom/multiplayer/relay/frame` accepts exactly four
input masks (`keys=0,0,0,0`) and a four-bit connected-player `mask` including
Player 1. It requires the host's room token and a room created with `relay=1`.
It returns `DMR1`, followed by each occupied player's index (u8), packet length
(u32 little-endian), and the existing sequence/frame/audio packet. WebRTC
packets are chunked into 16 KiB payloads with bounded reassembly/send queues.

Each Nebula instance has one Doom engine state and can run either the existing
single-player stream or one multiplayer room, not both. The first mode to
initialize an instance owns it for that instance's lifetime. Multiplayer room
creation retries while a single-player stream is active and asks Nebula to
retire an idle instance with an existing engine so a fresh one can host the
room. The `/doom` page retries busy-instance responses. Room and game state
are instance-local and disappear when that instance is retired. Inactive
non-host player slots become available again after 60 seconds. When a new room
is requested on an instance whose previous multiplayer room has had no
authorized player activity for 60 seconds, that instance is retired so a new
engine can eventually be created. Active rooms are not retired by this rule.

The stream response reports its instance's hard limit in
`X-Doom-Concurrency-Limit`. A limit of at least two is required for input to
reach an instance while it streams. `/doom/capacity` reports the limit, declared
capacity and whether the instance handling that diagnostic is streaming.

Build with Rust stable and the `wasm32-wasip2` target, plus WASI SDK 20. The
SDK defaults to `/opt/wasi-sdk-20.0`; set `WASI_SDK_PATH` to use another path.
The bundled WIT is pinned to the target Nebula deployment.

```bash
cd nebula
cargo build --release
```

Publish `target/wasm32-wasip2/release/guest.wasm` with the tenant's upload
script. The WASI 0.2 standard library target is used because SDK 20's C
objects cannot link with the WASI 0.3 cooperative-threading target; the guest
still exports the required WASI 0.3 HTTP handler.
