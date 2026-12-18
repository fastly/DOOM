"use strict";

function parseMus(data) {
  if (data.length < 16 || data[0] !== 77 || data[1] !== 85 ||
      data[2] !== 83 || data[3] !== 26) {
    throw new Error("Invalid MUS header");
  }
  const view = new DataView(data.buffer, data.byteOffset, data.byteLength);
  const length = view.getUint16(4, true);
  const start = view.getUint16(6, true);
  const end = start + length;
  if (start < 16 || end > data.length) throw new Error("Invalid MUS score bounds");
  let pos = start;
  let tick = 0;
  const events = [];
  function read() {
    if (pos >= end) throw new Error("Truncated MUS score");
    return data[pos++];
  }
  while (pos < end) {
    const descriptor = read();
    const type = (descriptor >> 4) & 7;
    const channel = descriptor & 15;
    let a = 0, b = 0;
    if (type === 0 || type === 2 || type === 3) {
      a = read();
    } else if (type === 1) {
      a = read();
      if (a & 128) b = read();
      else b = -1;
      a &= 127;
      if (b > 127) throw new Error("Invalid MUS velocity");
    } else if (type === 4) {
      a = read();
      b = read();
      if (a > 9 || b > 127) throw new Error("Invalid MUS controller");
    } else if (type === 6) {
      if (tick === 0) throw new Error("Empty MUS score");
      events.push({ time: tick / 140, type, channel, a, b });
      return { events, duration: tick / 140 };
    } else {
      throw new Error("Unsupported MUS event");
    }
    events.push({ time: tick / 140, type, channel, a, b });
    if (descriptor & 128) {
      let delay = 0, byte;
      do {
        byte = read();
        delay = delay * 128 + (byte & 127);
        if (delay > 0x7fffffff) throw new Error("Invalid MUS delay");
      } while (byte & 128);
      tick += delay;
      if (tick > 0x7fffffff) throw new Error("MUS score too long");
    }
  }
  throw new Error("MUS score has no end event");
}

class DoomMusic {
  constructor(context) {
    this.context = context;
    this.master = context.createGain();
    this.master.gain.value = 0.18;
    this.master.connect(context.destination);
    this.sources = new Set();
    this.timer = null;
  }

  play(data, looping) {
    const song = parseMus(data);
    this.stop();
    this.song = song;
    this.looping = looping;
    this.index = 0;
    this.startTime = this.context.currentTime + 0.05;
    this.channels = Array.from({ length: 16 }, () => ({
      velocity: 64, program: 0, volume: 100, expression: 127,
      pan: 64, bend: 0, sustain: false, voices: new Map(),
    }));
    this.timer = setInterval(() => this.schedule(), 25);
    this.schedule();
  }

  stop() {
    if (this.timer !== null) clearInterval(this.timer);
    this.timer = null;
    for (const source of this.sources) source.stop(this.context.currentTime);
    this.sources.clear();
    this.song = null;
  }

  schedule() {
    if (!this.song) return;
    const horizon = this.context.currentTime + 0.15;
    let scheduled = 0;
    while (this.startTime + this.song.events[this.index]?.time <= horizon) {
      const event = this.song.events[this.index++];
      this.event(event, Math.max(this.context.currentTime, this.startTime + event.time));
      if (++scheduled > 10000) {
        this.stop();
        throw new Error("MUS playback could not keep up");
      }
      if (this.index === this.song.events.length) {
        if (!this.looping) {
          clearInterval(this.timer);
          this.timer = null;
          this.song = null;
          return;
        }
        this.index = 0;
        this.startTime += this.song.duration;
      }
    }
  }

  release(channel, note, time) {
    const voice = channel.voices.get(note);
    if (!voice) return;
    if (channel.sustain) {
      voice.released = true;
      return;
    }
    voice.gain.gain.cancelScheduledValues(time);
    voice.gain.gain.setTargetAtTime(0, time, 0.03);
    voice.source.stop(time + 0.2);
    channel.voices.delete(note);
  }

  event(event, time) {
    const channel = this.channels[event.channel];
    if (event.type === 0) {
      this.release(channel, event.a & 127, time);
    } else if (event.type === 1) {
      if (event.b >= 0) channel.velocity = event.b;
      if (channel.voices.has(event.a)) {
        const sustain = channel.sustain;
        channel.sustain = false;
        this.release(channel, event.a, time);
        channel.sustain = sustain;
      }
      const source = this.context.createOscillator();
      const gain = this.context.createGain();
      const pan = this.context.createStereoPanner();
      const percussion = event.channel === 15;
      const program = channel.program;
      source.type = percussion ? "triangle" :
        program >= 80 && program < 104 ? "square" :
        program >= 24 && program < 32 ? "sawtooth" :
        program >= 32 && program < 40 ? "sine" : "triangle";
      source.frequency.setValueAtTime(440 * 2 ** ((event.a - 69) / 12), time);
      source.detune.setValueAtTime(channel.bend, time);
      pan.pan.value = (channel.pan - 64) / 64;
      const volume = (channel.velocity / 127) * (channel.volume / 127) *
        (channel.expression / 127) * (percussion ? 0.5 : 0.35);
      gain.gain.setValueAtTime(0, time);
      gain.gain.linearRampToValueAtTime(volume, time + 0.01);
      if (percussion) {
        gain.gain.setTargetAtTime(0, time + 0.02, 0.05);
      }
      source.connect(gain).connect(pan).connect(this.master);
      this.sources.add(source);
      source.onended = () => {
        this.sources.delete(source);
        if (channel.voices.get(event.a)?.source === source) channel.voices.delete(event.a);
      };
      source.start(time);
      if (percussion) source.stop(time + 0.35);
      if (!percussion) channel.voices.set(event.a, { source, gain, released: false });
    } else if (event.type === 2) {
      channel.bend = (event.a - 128) * 200 / 128;
      for (const voice of channel.voices.values()) voice.source.detune.setValueAtTime(channel.bend, time);
    } else if (event.type === 3) {
      if (event.a === 10 || event.a === 11 || event.a === 14) {
        channel.sustain = false;
        for (const note of channel.voices.keys()) this.release(channel, note, time);
      }
    } else if (event.type === 4) {
      if (event.a === 0) channel.program = event.b;
      else if (event.a === 3) channel.volume = event.b;
      else if (event.a === 4) channel.pan = event.b;
      else if (event.a === 5) channel.expression = event.b;
      else if (event.a === 8) {
        channel.sustain = event.b >= 64;
        if (!channel.sustain) {
          for (const [note, voice] of channel.voices) {
            if (voice.released) this.release(channel, note, time);
          }
        }
      } else if (event.type === 6) {
        for (const track of this.channels) {
          track.sustain = false;
          for (const note of track.voices.keys()) this.release(track, note, time);
        }
      }
    }
  }
}
