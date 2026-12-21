"use strict";

class DoomBrowserRelay {
  constructor(callbacks) {
    this.callbacks = callbacks;
    this.signalOrigin = "https://doom-signaling-gpoky1rn.edgecompute.app";
    this.running = true;
    this.peers = new Map();
    this.keys = 0;
    this.hosting = false;
    this.maxPacket = 1_064_780;
    this.lastSequence = null;
  }

  randomToken() {
    return Array.from(crypto.getRandomValues(new Uint8Array(16)),
      (byte) => byte.toString(16).padStart(2, "0")).join("");
  }

  sleep(ms) {
    return new Promise((resolve) => setTimeout(resolve, ms));
  }

  async request(url, options = {}, binary = false) {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), 10000);
    try {
      const response = await fetch(url, { ...options, signal: controller.signal, cache: "no-store" });
      if (binary && response.ok) return { status: response.status, data: await response.arrayBuffer() };
      const text = await response.text();
      let data;
      try { data = JSON.parse(text); }
      catch { data = { error: text || `HTTP ${response.status}` }; }
      return { status: response.status, data };
    } finally {
      clearTimeout(timer);
    }
  }

  signal(path, method = "GET", data, peerToken) {
    const headers = { Authorization: `Bearer ${this.hosting ? this.hostToken : this.joinToken}` };
    if (data) headers["Content-Type"] = "application/json";
    if (peerToken) headers["X-Peer-Token"] = peerToken;
    return this.request(`${this.signalOrigin}/rooms/${this.signalRoom}/${path}`, {
      method, headers, body: data ? JSON.stringify(data) : undefined,
    });
  }

  requireSuccess(result) {
    if (result.status < 200 || result.status >= 300) {
      throw new Error(`HTTP ${result.status}: ${result.data.error || "request failed"}`);
    }
    return result.data;
  }

  run(promise) {
    promise.catch((error) => {
      if (this.running) this.fail(error.message);
    });
  }

  fail(message) {
    this.stop();
    this.callbacks.status(`WebRTC disconnected: ${message}. Reload to reconnect.`);
  }

  stop() {
    this.running = false;
    clearInterval(this.heartbeat);
    for (const peer of this.peers.values()) peer.pc.close();
    this.peers.clear();
  }

  setKeys(keys) {
    this.keys = keys;
    if (!this.hosting) {
      const channel = this.peers.get(this.slot)?.channel;
      if (channel?.readyState === "open" && channel.bufferedAmount < 4096) {
        channel.send(String(keys));
      }
    }
  }

  async host() {
    this.hosting = true;
    this.hostToken = this.randomToken();
    this.joinToken = this.randomToken();
    this.signalRoom = this.randomToken();
    this.callbacks.status("Creating Compute signaling room...");
    this.requireSuccess(await this.request(`${this.signalOrigin}/rooms`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        room: this.signalRoom, host_token: this.hostToken, join_token: this.joinToken,
      }),
    }));
    this.engineToken = this.randomToken();
    const deadline = performance.now() + 90000;
    while (this.running) {
      this.callbacks.status("Finding an available Nebula engine for Player 1...");
      const result = await this.request(`/doom/multiplayer/rooms?token=${this.engineToken}&relay=1`, { method: "POST" });
      if (result.status === 503 && performance.now() < deadline) {
        this.callbacks.status(`Waiting for engine: ${result.data.error}`);
        await this.sleep(600);
        continue;
      }
      this.engineRoom = this.requireSuccess(result).room;
      break;
    }
    if (!this.running) return;
    const invitation = new URL("/doom/multiplayer/relay", location.origin);
    invitation.hash = new URLSearchParams({ room: this.signalRoom, invite: this.joinToken }).toString();
    this.callbacks.ready(0, invitation.href);
    this.callbacks.status("Hosting as Player 1. Share the invitation; keep this tab open.");
    this.run(this.hostFrames());
    this.run(this.hostOffers());
  }

  newPeer(slot) {
    const pc = new RTCPeerConnection({ iceServers: [{ urls: "stun:stun.l.google.com:19302" }] });
    const peer = { pc, channel: null, connected: false, keys: 0, updated: 0, packetId: 0, pending: null };
    this.peers.set(slot, peer);
    pc.addEventListener("connectionstatechange", () => {
      if (!this.running) return;
      if (pc.connectionState === "failed") {
        if (this.hosting) {
          peer.keys = 0;
          this.callbacks.status(peer.connected
            ? `Player ${slot + 1} lost the game connection. Create a new room to replace this slot.`
            : `Player ${slot + 1} could not connect directly. Their network may require TURN.`);
          pc.close();
        } else {
          this.fail(peer.connected
            ? "The game connection to Player 1 was lost"
            : "Direct connection to Player 1 failed. This network may require a TURN relay");
        }
      }
    });
    return peer;
  }

  async gather(pc) {
    if (pc.iceGatheringState === "complete") return;
    await new Promise((resolve, reject) => {
      const timeout = setTimeout(() => {
        if (/^a=candidate:/m.test(pc.localDescription?.sdp || "")) {
          this.callbacks.status("ICE gathering is slow; trying the available network candidates.");
          finish();
        } else {
          finish(new Error("ICE gathering timed out without any network candidates; check WebRTC/network access"));
        }
      }, 15000);
      const changed = () => {
        if (pc.iceGatheringState === "complete") finish();
      };
      const finish = (error) => {
        clearTimeout(timeout);
        pc.removeEventListener("icegatheringstatechange", changed);
        if (error) reject(error); else resolve();
      };
      pc.addEventListener("icegatheringstatechange", changed);
      changed();
    });
  }

  bindChannel(peer, slot, channel) {
    peer.channel = channel;
    channel.binaryType = "arraybuffer";
    channel.addEventListener("open", () => {
      if (!this.running) return;
      peer.connected = true;
      if (this.hosting) {
        this.callbacks.status(`Player ${slot + 1} connected via WebRTC.`);
      } else {
        this.callbacks.ready(slot, this.invitation);
        this.callbacks.status(`Connected to Player 1 as Player ${slot + 1}.`);
        this.heartbeat = setInterval(() => this.setKeys(this.keys), 100);
        this.setKeys(this.keys);
      }
    });
    channel.addEventListener("close", () => {
      peer.keys = 0;
      peer.pc.close();
      if (!this.running) return;
      if (this.hosting) this.callbacks.status(`Player ${slot + 1} disconnected. Create a new room to replace this slot.`);
      else this.fail("Player 1 closed the game connection");
    });
    channel.addEventListener("error", () => {
      if (this.running) this.callbacks.status(`WebRTC channel error for Player ${slot + 1}.`);
    });
    channel.addEventListener("message", (event) => {
      try {
        if (this.hosting) {
          if (typeof event.data !== "string" || !/^\d{1,3}$/.test(event.data) || Number(event.data) >= 512) {
            throw new Error("invalid remote input");
          }
          peer.keys = Number(event.data);
          peer.updated = performance.now();
        } else {
          this.receiveChunk(peer, event.data);
        }
      } catch (error) {
        if (this.hosting) {
          this.callbacks.status(`Rejected Player ${slot + 1}: ${error.message}`);
          peer.pc.close();
        } else {
          this.fail(error.message);
        }
      }
    });
  }

  async hostOffers() {
    while (this.running) {
      const result = await this.signal("offers");
      if (result.status === 404) {
        await this.sleep(1000);
        continue;
      }
      const { offers } = this.requireSuccess(result);
      for (const offer of offers) {
        if (this.peers.has(offer.slot)) continue;
        const peer = this.newPeer(offer.slot);
        peer.pc.addEventListener("datachannel", (event) => this.bindChannel(peer, offer.slot, event.channel));
        await peer.pc.setRemoteDescription({ type: "offer", sdp: offer.sdp });
        await peer.pc.setLocalDescription(await peer.pc.createAnswer());
        await this.gather(peer.pc);
        const answer = { peer_token: offer.peer_token, sdp: peer.pc.localDescription.sdp };
        let result;
        for (let attempt = 0; attempt < 5; attempt++) {
          result = await this.signal(`answers/${offer.slot}`, "PUT", answer);
          if (result.status !== 404 && result.status !== 503) break;
          await this.sleep(1000);
        }
        this.requireSuccess(result);
      }
      await this.sleep(1000);
    }
  }

  async join(invitation) {
    const url = new URL(invitation);
    const params = new URLSearchParams(url.hash.slice(1));
    this.signalRoom = params.get("room") || "";
    this.joinToken = params.get("invite") || "";
    if (!/^[0-9a-f]{32}$/i.test(this.signalRoom) || !/^[0-9a-f]{32}$/i.test(this.joinToken)) {
      throw new Error("Paste the complete WebRTC invitation, including the # section");
    }
    this.invitation = invitation;
    this.callbacks.status("Gathering a WebRTC connection offer...");
    const peer = this.newPeer(-1);
    const channel = peer.pc.createDataChannel("doom", { ordered: true });
    const peerToken = this.randomToken();
    await peer.pc.setLocalDescription(await peer.pc.createOffer());
    await this.gather(peer.pc);
    const offer = { peer_token: peerToken, sdp: peer.pc.localDescription.sdp };
    const deadline = performance.now() + 90000;
    let result;
    while (this.running) {
      result = await this.signal("offers", "POST", offer);
      if (result.status === 404 || (result.status === 409 && result.data.error !== "room is full")) {
        if (performance.now() >= deadline) throw new Error("Room could not be reached in signaling storage");
        await this.sleep(1000);
        continue;
      }
      this.slot = this.requireSuccess(result).slot;
      break;
    }
    this.peers.delete(-1);
    this.peers.set(this.slot, peer);
    this.bindChannel(peer, this.slot, channel);
    this.callbacks.status("Waiting for Player 1 to accept the WebRTC connection...");
    while (this.running) {
      const answer = await this.signal(`answers/${this.slot}`, "GET", undefined, peerToken);
      if (answer.status === 200) {
        await peer.pc.setRemoteDescription({ type: "answer", sdp: answer.data.sdp });
        if (channel.readyState !== "open") {
          this.callbacks.status("Player 1 answered. Connecting directly over WebRTC...");
        }
        break;
      }
      if (![202, 404].includes(answer.status)) this.requireSuccess(answer);
      if (performance.now() >= deadline) throw new Error("Player 1 did not answer; check that the host tab is open");
      await this.sleep(1000);
    }
    const connectionDeadline = performance.now() + 20000;
    while (this.running && channel.readyState !== "open") {
      if (performance.now() >= connectionDeadline) {
        throw new Error("Cannot establish a direct connection. This network may require a TURN relay");
      }
      await this.sleep(100);
    }
  }

  sendPacket(peer, packet) {
    const channel = peer.channel;
    if (channel?.readyState !== "open") return;
    if (channel.bufferedAmount + packet.byteLength > 2_500_000) {
      this.callbacks.status("A peer connection is slow; skipping video frames to bound the send queue.");
      return;
    }
    const id = peer.packetId++ >>> 0;
    for (let offset = 0; offset < packet.byteLength; offset += 16384) {
      const part = new Uint8Array(12 + Math.min(16384, packet.byteLength - offset));
      const view = new DataView(part.buffer);
      view.setUint32(0, id, true);
      view.setUint32(4, packet.byteLength, true);
      view.setUint32(8, offset, true);
      part.set(new Uint8Array(packet, offset, part.length - 12), 12);
      channel.send(part);
    }
  }

  receiveChunk(peer, data) {
    if (!(data instanceof ArrayBuffer) || data.byteLength <= 12 || data.byteLength > 16396) {
      throw new Error("Invalid WebRTC frame chunk");
    }
    const header = new DataView(data);
    const id = header.getUint32(0, true), length = header.getUint32(4, true), offset = header.getUint32(8, true);
    if (length < 64780 || length > this.maxPacket) throw new Error("Invalid WebRTC frame length");
    if (offset === 0) peer.pending = { id, bytes: new Uint8Array(length), offset: 0 };
    const pending = peer.pending;
    if (!pending || pending.id !== id || pending.bytes.length !== length ||
        pending.offset !== offset || offset + data.byteLength - 12 > length) {
      throw new Error("Out-of-order WebRTC frame chunks");
    }
    pending.bytes.set(new Uint8Array(data, 12), offset);
    pending.offset += data.byteLength - 12;
    if (pending.offset === length) {
      this.callbacks.packet(pending.bytes.buffer);
      peer.pending = null;
    }
  }

  async hostFrames() {
    let lastSuccess = performance.now();
    while (this.running) {
      const started = performance.now();
      const keys = [this.keys, 0, 0, 0];
      let mask = 1;
      for (const [slot, peer] of this.peers) {
        if (peer.channel?.readyState === "open") {
          mask |= 1 << slot;
          if (started - peer.updated <= 750) keys[slot] = peer.keys;
        }
      }
      const result = await this.request(
        `/doom/multiplayer/relay/frame?room=${this.engineRoom}&token=${this.engineToken}&mask=${mask}&keys=${keys.join(",")}`,
        { method: "POST" }, true,
      );
      if (result.status === 404 || result.status === 503) {
        this.callbacks.status("Player 1 is looking for the room's Nebula instance...");
        if (performance.now() - lastSuccess > 30000) throw new Error("The host lost its Nebula room");
        await this.sleep(200);
        continue;
      }
      const bytes = this.requireSuccess(result);
      const view = new DataView(bytes);
      if (bytes.byteLength < 4 || view.getUint32(0, true) !== 0x31524d44) throw new Error("Invalid relay batch");
      let cursor = 4;
      const seen = new Set();
      while (cursor < bytes.byteLength) {
        if (bytes.byteLength - cursor < 5) throw new Error("Truncated relay batch");
        const slot = view.getUint8(cursor), length = view.getUint32(cursor + 1, true);
        cursor += 5;
        if (slot > 3 || seen.has(slot) || !(mask & (1 << slot)) ||
            length < 64780 || length > this.maxPacket || cursor + length > bytes.byteLength) {
          throw new Error("Invalid player packet in relay batch");
        }
        seen.add(slot);
        const packet = bytes.slice(cursor, cursor + length);
        cursor += length;
        if (slot === 0) this.callbacks.packet(packet);
        else {
          const peer = this.peers.get(slot);
          if (peer) this.sendPacket(peer, packet);
        }
      }
      if (seen.size !== keys.filter((_, slot) => mask & (1 << slot)).length) {
        throw new Error("Relay batch is missing a player viewpoint");
      }
      lastSuccess = performance.now();
      await this.sleep(Math.max(0, 1000 / 35 - (performance.now() - started)));
    }
  }
}
