// Plays the hub's sound on this device, in sync with every other output.
//
// How sync works:
//  1. Clock: we ping the hub and keep the lowest-delay answers to learn
//     hubTime = performance.now() + offset (accurate to ~1 ms on Wi-Fi).
//  2. Every packet says at which hub time its first sample must be HEARD.
//  3. The browser tells us when the audio it renders will be heard
//     (getOutputTimestamp / outputLatency), so for each buffer we render we
//     know exactly which hub-time samples belong in it.
//  4. Clocks drift slightly, so playback speed is nudged (max ±0.3%) to stay
//     on target; big errors (after a hiccup) are fixed by jumping.
//
// A ScriptProcessor is used instead of an AudioWorklet because worklets only
// work on https pages, and the hub is served over plain http on your Wi-Fi.
(function () {
  "use strict";
  const NET_RATE = 48000;
  const FRAMES_PER_MS = NET_RATE / 1000;
  const RING = NET_RATE * 8; // 8 s of audio (far listeners play up to ~6.5 s behind)
  // Audio is handed to the speaker in chunks of this many frames. Phones get
  // bigger chunks (~170 ms) so a busy moment on the page doesn't cause a gap;
  // the extra delay is accounted for, so sync is unchanged.
  const MOBILE = /Android|iPhone|iPad|iPod|Mobile/i.test(navigator.userAgent) ||
    (navigator.userAgentData && navigator.userAgentData.mobile) ||
    (/Macintosh/.test(navigator.userAgent) && navigator.maxTouchPoints > 1); // iPadOS
  const BUFFER = MOBILE ? 8192 : 4096;
  // Jump (an audible skip) only when this far off; smaller errors are fixed
  // by an inaudible speed nudge. Phones report timing coarsely, so a tight
  // threshold made them skip again and again.
  const JUMP_MS = 150;
  const median = a => { const b = [...a].sort((x, y) => x - y); return b[b.length >> 1]; };

  // Keeps a listening phone awake and playing:
  //  - the screen stays on (Wake Lock where the browser allows it on plain
  //    http, otherwise a small looping video, which phones don't sleep on);
  //  - that video can be popped out into a floating window (picture-in-
  //    picture), so the page keeps running while you use other apps;
  //  - lock-screen / notification info via Media Session.
  // The sound itself still comes from the audio engine, so sync is unchanged.
  class KeepAlive {
    constructor(video, label) {
      this.video = video;
      this.label = label;
      this.lock = null;
      this.onVis = () => { if (!document.hidden && this.active) this.requestLock(); };
    }

    async start() {
      this.active = true;
      document.addEventListener("visibilitychange", this.onVis);
      await this.requestLock();
      if (this.video) {
        try { await this.startVideo(); } catch (e) { console.warn("keep-alive video:", e); }
      }
      if ("mediaSession" in navigator) {
        try {
          navigator.mediaSession.metadata = new MediaMetadata({ title: "Playing in sync", artist: "SyncAudio", album: this.label });
          navigator.mediaSession.playbackState = "playing";
        } catch {}
      }
    }

    async requestLock() {
      if (!("wakeLock" in navigator) || this.lock) return;
      try {
        this.lock = await navigator.wakeLock.request("screen");
        this.lock.addEventListener("release", () => { this.lock = null; });
      } catch { this.lock = null; } // not allowed on plain http: the video covers it
    }

    /** A short real video, recorded here, played on loop (muted). */
    async startVideo() {
      const v = this.video;
      const c = document.createElement("canvas");
      c.width = 320; c.height = 180;
      const g = c.getContext("2d");
      let tick = 0;
      const draw = () => {
        g.fillStyle = "#0b1220"; g.fillRect(0, 0, 320, 180);
        g.fillStyle = "#22c55e"; g.font = "bold 26px system-ui, sans-serif"; g.fillText("SyncAudio", 22, 72);
        g.fillStyle = "#cbd5e1"; g.font = "17px system-ui, sans-serif";
        g.fillText("playing in sync", 22, 104);
        g.fillText(this.label.slice(0, 28), 22, 132);
        // A softly pulsing dot, so frames differ and the video really plays.
        g.globalAlpha = 0.4 + 0.6 * Math.abs(Math.sin(tick++ / 4));
        g.beginPath(); g.arc(290, 34, 8, 0, 7); g.fill(); g.globalAlpha = 1;
      };
      draw();
      const stream = c.captureStream(10);
      const timer = setInterval(draw, 100);
      const type = ["video/webm;codecs=vp8", "video/webm", "video/mp4"].find(t => window.MediaRecorder && MediaRecorder.isTypeSupported(t));
      if (type) {
        // Record ~1.6 s once, then loop the file: a real file plays (and keeps
        // the screen on) even when the page's timers are slowed down.
        const blob = await new Promise((resolve, reject) => {
          const parts = [];
          const rec = new MediaRecorder(stream, { mimeType: type });
          rec.ondataavailable = e => e.data.size && parts.push(e.data);
          rec.onstop = () => resolve(new Blob(parts, { type }));
          rec.onerror = e => reject(e.error || e);
          rec.start();
          setTimeout(() => rec.stop(), 1600);
        });
        clearInterval(timer);
        stream.getTracks().forEach(t => t.stop());
        this.url = URL.createObjectURL(blob);
        v.srcObject = null;
        v.src = this.url;
      } else {
        this.timer = timer; // no recorder: show the live drawing instead
        v.srcObject = stream;
      }
      v.muted = true;
      v.loop = true;
      v.playsInline = true;
      v.setAttribute("playsinline", "");
      v.hidden = false;
      await v.play();
    }

    get canPopOut() {
      return !!(this.video && document.pictureInPictureEnabled && this.video.requestPictureInPicture && !this.video.disablePictureInPicture);
    }

    get poppedOut() {
      return !!this.video && document.pictureInPictureElement === this.video;
    }

    /** Must be called from a tap/click. */
    async popOut() {
      if (this.poppedOut) { await document.exitPictureInPicture(); return; }
      if (this.video.paused) await this.video.play();
      await this.video.requestPictureInPicture();
    }

    get mode() {
      return this.lock ? "screen kept on" : this.video && !this.video.paused ? "screen kept on (video)" : "screen may turn off";
    }

    stop() {
      this.active = false;
      document.removeEventListener("visibilitychange", this.onVis);
      if (this.lock) { this.lock.release().catch(() => {}); this.lock = null; }
      if (this.poppedOut) document.exitPictureInPicture().catch(() => {});
      clearInterval(this.timer);
      const v = this.video;
      if (v) {
        v.pause();
        if (v.srcObject) { v.srcObject.getTracks().forEach(t => t.stop()); v.srcObject = null; }
        v.removeAttribute("src"); v.load();
        v.hidden = true;
      }
      if (this.url) URL.revokeObjectURL(this.url);
      if ("mediaSession" in navigator) try { navigator.mediaSession.playbackState = "none"; } catch {}
    }
  }

  // Diagnostics: records everything that can make the sound stutter, sends
  // it to the host every few seconds, where it can be viewed/downloaded.
  // Times are hub ms when the clock is synced (so they line up with the
  // host's own log), otherwise this device's ms with `local: true`.
  class Diag {
    constructor(player) {
      this.p = player;
      this.events = [];
      this.counters = {};
      this.max = { callbackGapMs: 0, packetGapMs: 0, longTaskMs: 0 };
    }
    now() {
      const t = performance.now();
      return this.p.offset != null ? { t: Math.round(t + this.p.offset) } : { t: Math.round(t), local: true };
    }
    log(type, data = {}) {
      this.counters[type] = (this.counters[type] || 0) + 1;
      if (this.events.length < 300) this.events.push({ ...this.now(), type, ...data });
    }
    start() {
      this.onVis = () => this.log(document.hidden ? "page_hidden" : "page_visible");
      document.addEventListener("visibilitychange", this.onVis);
      try {
        this.obs = new PerformanceObserver(list => {
          for (const e of list.getEntries()) {
            this.max.longTaskMs = Math.max(this.max.longTaskMs, e.duration);
            if (e.duration >= 100) this.log("long_task", { ms: Math.round(e.duration) });
          }
        });
        this.obs.observe({ type: "longtask", buffered: false });
      } catch {} // not every browser reports long tasks
    }
    stop() {
      document.removeEventListener("visibilitychange", this.onVis);
      if (this.obs) this.obs.disconnect();
    }
    /** What gets sent (and cleared) every few seconds. */
    take() {
      const p = this.p, ctx = p.ctx;
      const out = {
        type: "diag",
        events: this.events,
        counters: this.counters,
        max: this.max,
        info: {
          ua: navigator.userAgent,
          buffer: BUFFER,
          codec: p.dec ? "opus" : "pcm",
          sampleRate: ctx ? ctx.sampleRate : 0,
          baseLatencyMs: ctx && ctx.baseLatency ? +(ctx.baseLatency * 1000).toFixed(1) : null,
          outputLatencyMs: ctx && ctx.outputLatency ? +(ctx.outputLatency * 1000).toFixed(1) : null,
          ctxState: ctx ? ctx.state : "closed",
          keep: p.keep.mode,
          poppedOut: p.keep.poppedOut,
          hidden: document.hidden,
          syncErrorMs: +p.lastErrMs.toFixed(1),
          netDelayMs: p.cfg.net_delay_ms,
          rttMs: p.rtt,
        },
      };
      this.events = [];
      return out;
    }
  }

  /** Same chirp as the hub's align::chirp: 30 ms, 1.5 → 6 kHz, Hann window. */
  function makeChirp(rate) {
    const n = Math.round(0.03 * rate), dur = n / rate, out = new Float32Array(n);
    for (let i = 0; i < n; i++) {
      const t = i / rate;
      const ph = 2 * Math.PI * (1500 * t + (6000 - 1500) * t * t / (2 * dur));
      out[i] = Math.sin(ph) * (0.5 - 0.5 * Math.cos(2 * Math.PI * i / (n - 1))) * 0.8;
    }
    return out;
  }

  class Player {
    constructor({ id, name, onStatus, video }) {
      this.keep = new KeepAlive(video, name);
      this.id = id;
      this.name = name;
      this.onStatus = onStatus || (() => {});
      this.running = false;
      this.cfg = { enabled: true, volume: 1, muted: false, delay_ms: 0, net_delay_ms: 0 };
      this.resetStats();
    }

    resetStats() {
      this.minMargin = Infinity;
      this.late = 0;
    }

    async start() {
      if (this.running) return;
      const AC = window.AudioContext || window.webkitAudioContext;
      this.ctx = new AC({ latencyHint: "playback" });
      await this.ctx.resume();
      this.ringL = new Float32Array(RING);
      this.ringR = new Float32Array(RING);
      this.hi = -1; // highest absolute frame index received
      this.readPos = null;
      this.gain = 0;
      this.underruns = 0;
      this.jumps = 0;
      this.starved = false;
      this.offset = null; // hub ms - performance.now()
      this.k = null; // audible context time - performance.now()/1000
      this.syncSamples = [];
      this.kSamples = [];
      this.errAvg = 0;
      this.rtt = 0;
      this.lastErrMs = 0;

      // Opus decoder (bundled, works on plain http); without it the hub
      // sends plain audio, ~10× more data.
      this.dec = null;
      try {
        const OD = window["opus-decoder"];
        if (OD && OD.OpusDecoder) {
          const d = new OD.OpusDecoder({ channels: 2, sampleRate: NET_RATE });
          await d.ready;
          this.dec = d;
        }
      } catch (e) { console.warn("Opus decoder unavailable, using plain audio:", e); }

      this.node = this.ctx.createScriptProcessor(BUFFER, 0, 2);
      this.node.onaudioprocess = e => this.render(e);
      this.diag = new Diag(this);
      this.diag.start();
      this.lastCbAt = null;
      this.lastPT = null;
      this.lastPacketAt = null;
      this.ctx.onstatechange = () => this.diag.log("audio_state", { state: this.ctx && this.ctx.state });
      this.node.connect(this.ctx.destination);
      this.running = true;
      this.playStart = performance.now();
      this.connect();

      let pings = 0;
      const fastPing = setInterval(() => { this.ping(); if (++pings >= 12) clearInterval(fastPing); }, 150);
      this.timers = [
        fastPing,
        setInterval(() => this.ping(), 1000),
        setInterval(() => this.refreshMap(), 250),
        setInterval(() => this.report(), 2000),
        setInterval(() => this.send(this.diag.take()), 5000),
        setInterval(() => this.status(), 500),
      ];
      this.refreshMap();
      this.status();
      // After the audio has started (that needed the tap); failures here
      // only mean the screen may sleep.
      this.keep.start().then(() => { this.mediaKey = null; if (this.ctx) this.applyMedia(); this.status(); });
      this.applyMedia();
    }

    /**
     * Lock screen / notification / headphone buttons. With control rights
     * they work the host's player (`act("play_pause")` etc.) and show what
     * it's playing; without, pause just stops listening here.
     * `np` is the host's now-playing info (see /api/media).
     */
    setMedia(np, canControl, act) {
      this.media = { np, canControl, act };
      if (this.ctx) this.applyMedia();
    }

    applyMedia() {
      if (!("mediaSession" in navigator)) return;
      const ms = navigator.mediaSession;
      const { np, canControl, act } = this.media || {};
      const set = (name, fn) => { try { ms.setActionHandler(name, fn); } catch {} };
      const remote = canControl && act;
      set("play", remote ? () => act("play") : null);
      set("pause", remote ? () => act("pause") : () => this.stop());
      set("nexttrack", remote && np && np.can_next !== false ? () => act("next") : null);
      set("previoustrack", remote && np && np.can_previous !== false ? () => act("previous") : null);
      set("stop", () => this.stop());
      try {
        const title = np && np.title ? np.title : "Playing in sync";
        const artist = np && (np.artist || np.app) ? [np.artist, np.app].filter(Boolean).join(" · ") : "SyncAudio";
        const key = title + "|" + artist;
        if (key !== this.mediaKey) {
          this.mediaKey = key;
          ms.metadata = new MediaMetadata({ title, artist, album: "SyncAudio · " + this.keep.label });
        }
        // Keep "playing" while listening unless the host's player says paused,
        // so the lock screen shows the right button.
        ms.playbackState = remote && np && np.known && !np.playing ? "paused" : "playing";
      } catch {}
    }

    /** The listener pressed "I heard a stutter". */
    mark() {
      if (this.diag) { this.diag.log("heard_stutter"); this.send(this.diag.take()); }
    }

    popOut() {
      return this.keep.popOut();
    }

    stop() {
      this.running = false;
      this.keep.stop();
      if (this.dec) { try { this.dec.free(); } catch {} this.dec = null; }
      if (this.diag) { try { this.send(this.diag.take()); } catch {} this.diag.stop(); }
      (this.timers || []).forEach(t => clearInterval(t));
      if (this.ws) { try { this.report(false); } catch {} this.ws.close(); }
      if (this.node) this.node.disconnect();
      if (this.ctx) this.ctx.close();
      this.ws = this.node = this.ctx = null;
      this.mediaKey = null;
      if ("mediaSession" in navigator) for (const n of ["play", "pause", "nexttrack", "previoustrack", "stop"]) try { navigator.mediaSession.setActionHandler(n, null); } catch {}
      this.onStatus({ state: "off" });
    }

    setName(name) {
      this.name = name;
      this.send({ type: "name", name });
    }

    connect() {
      const proto = location.protocol === "https:" ? "wss" : "ws";
      const url = `${proto}://${location.host}/ws/listen?id=${encodeURIComponent(this.id)}&name=${encodeURIComponent(this.name)}&codec=${this.dec ? "opus" : "pcm"}`;
      const ws = new WebSocket(url);
      ws.binaryType = "arraybuffer";
      ws.onmessage = m => (typeof m.data === "string" ? this.onText(m.data) : this.onPacket(m.data));
      ws.onopen = () => {
        // The hub may have restarted with a new clock: re-sync from scratch.
        this.offset = null;
        this.syncSamples = [];
        this.hi = -1;
        this.readPos = null;
        this.playStart = performance.now();
        this.resetStats();
        for (let i = 0; i < 8; i++) setTimeout(() => this.ping(), i * 150);
      };
      ws.onclose = () => {
        if (this.ws === ws) this.ws = null;
        if (this.running) setTimeout(() => this.running && this.connect(), 1000);
      };
      this.ws = ws;
    }

    send(obj) {
      if (this.ws && this.ws.readyState === 1) this.ws.send(JSON.stringify(obj));
    }

    ping() {
      this.send({ type: "ping", t: performance.now() });
    }

    onText(text) {
      let m;
      try { m = JSON.parse(text); } catch { return; }
      if (m.type === "pong") this.onPong(m);
      else if (m.type === "click") (this.clicks = this.clicks || []).push(m.at);
      else if (m.type === "config") {
        if (this.diag && this.cfg.net_delay_ms && m.net_delay_ms !== this.cfg.net_delay_ms)
          this.diag.log("delay_change", { was: Math.round(this.cfg.net_delay_ms), to: Math.round(m.net_delay_ms) });
        this.cfg = m;
      }
    }

    onPong(m) {
      const t1 = performance.now();
      const rtt = t1 - m.t;
      this.syncSamples.push({ rtt, off: m.hub - (m.t + t1) / 2 });
      if (this.syncSamples.length > 60) this.syncSamples.shift();
      // The quickest round trips give the most accurate clock offset.
      const best = [...this.syncSamples].sort((a, b) => a.rtt - b.rtt).slice(0, 5);
      const offs = best.map(s => s.off).sort((a, b) => a - b);
      const est = offs[Math.floor(offs.length / 2)];
      // Quick while the first pings arrive, then slow and steady.
      const a = this.syncSamples.length < 10 ? 0.3 : 0.05;
      this.offset = this.offset == null ? est : this.offset + (est - this.offset) * a;
      this.rtt = best[0].rtt;
    }

    outLatency() {
      return (this.ctx && (this.ctx.outputLatency || this.ctx.baseLatency)) || 0;
    }

    // Learn how context time relates to performance.now() at the speaker.
    refreshMap() {
      if (!this.ctx) return;
      let k = null;
      const ots = this.ctx.getOutputTimestamp && this.ctx.getOutputTimestamp();
      if (ots && ots.performanceTime > 0 && ots.contextTime > 0) {
        k = ots.contextTime - ots.performanceTime / 1000;
      } else {
        k = this.ctx.currentTime - this.outLatency() - performance.now() / 1000;
      }
      // Phones report this in coarse steps: use the median of the last ~10 s
      // and follow it slowly (the two clocks barely drift apart).
      this.kSamples.push(k);
      if (this.kSamples.length > 40) this.kSamples.shift();
      const km = median(this.kSamples);
      this.k = this.k == null || this.kSamples.length < 8 ? km : this.k + (km - this.k) * 0.05;
    }

    onPacket(buf) {
      if (buf.byteLength < 13) return;
      const dv = new DataView(buf);
      const kind = dv.getUint8(0);
      const hearAt = dv.getFloat64(1, true);
      const arrived = performance.now();
      if (this.lastPacketAt != null) {
        const gap = arrived - this.lastPacketAt;
        this.diag.max.packetGapMs = Math.max(this.diag.max.packetGapMs, gap);
        // Messages come every 50 ms; a much longer wait is a Wi-Fi stall.
        if (gap >= 200) this.diag.log("packet_gap", { ms: Math.round(gap) });
      }
      this.lastPacketAt = arrived;
      const idx0 = Math.round(hearAt * FRAMES_PER_MS);

      let L, R, n;
      if (kind === 1) {
        // Plain 16-bit stereo.
        n = dv.getUint32(9, true);
        if (buf.byteLength < 13 + n * 4) return;
        L = new Float32Array(n); R = new Float32Array(n);
        for (let j = 0; j < n; j++) {
          L[j] = dv.getInt16(13 + j * 4, true) / 32768;
          R[j] = dv.getInt16(15 + j * 4, true) / 32768;
        }
      } else if (kind === 2 && this.dec) {
        // Opus: several 10 ms frames, decoded back to back.
        const count = dv.getUint16(9, true), per = dv.getUint16(11, true);
        L = new Float32Array(count * per); R = new Float32Array(count * per);
        let off = 13; n = 0;
        for (let f = 0; f < count && off + 2 <= buf.byteLength; f++) {
          const len = dv.getUint16(off, true); off += 2;
          if (off + len > buf.byteLength) break;
          let out;
          try { out = this.dec.decodeFrame(new Uint8Array(buf, off, len)); } catch (e) { this.diag.log("decode_error"); out = null; }
          off += len;
          const got = out && out.samplesDecoded ? out.samplesDecoded : 0;
          if (got) {
            L.set(out.channelData[0].subarray(0, Math.min(got, per)), n);
            R.set((out.channelData[1] || out.channelData[0]).subarray(0, Math.min(got, per)), n);
          }
          n += per; // keep the timeline even if a frame failed (silence)
        }
      } else return;

      if (this.hi >= 0) {
        const gap = idx0 - (this.hi + 1);
        if (gap > 0 && gap < RING) {
          for (let i = this.hi + 1; i < idx0; i++) { this.ringL[i % RING] = 0; this.ringR[i % RING] = 0; }
        } else if (Math.abs(gap) >= RING) {
          this.hi = -1; // timeline jumped (hub restarted): start over
          this.readPos = null;
        }
      }
      for (let j = 0; j < n; j++) {
        const at = (idx0 + j) % RING;
        this.ringL[at] = L[j];
        this.ringR[at] = R[j];
      }
      this.hi = Math.max(this.hi, idx0 + n - 1);

      // How much time did this packet have to spare?
      // Only judge lateness once the clock estimate has settled (a few
      // pings and a couple of seconds of playback); early guesses are rough.
      if (this.offset != null && this.syncSamples.length >= 5 &&
          performance.now() - this.playStart > 3000) {
        const perfHear = hearAt - this.offset + (this.cfg.delay_ms || 0);
        const bufferMs = BUFFER / this.ctx.sampleRate * 1000;
        const deadline = perfHear - this.outLatency() * 1000 - 2 * bufferMs;
        const margin = deadline - performance.now();
        this.minMargin = Math.min(this.minMargin, margin);
        if (margin < 0) {
          this.late++;
          // At most one log line per second, with the worst lateness.
          this.lateWorst = Math.max(this.lateWorst || 0, -margin);
          this.lateCount = (this.lateCount || 0) + 1;
          if (!this.lateLoggedAt || arrived - this.lateLoggedAt > 1000) {
            this.diag.log("packet_late", { ms: Math.round(this.lateWorst), packets: this.lateCount });
            this.lateLoggedAt = arrived; this.lateWorst = 0; this.lateCount = 0;
          }
        }
      }
    }

    render(e) {
      const L = e.outputBuffer.getChannelData(0);
      const R = e.outputBuffer.getChannelData(1);
      const n = L.length;
      // Did the page call us late (busy page), or did the browser skip
      // audio between two buffers (a glitch we'd hear)?
      const nowCb = performance.now(), bufMs = n / this.ctx.sampleRate * 1000;
      if (this.lastCbAt != null) {
        const gap = nowCb - this.lastCbAt;
        this.diag.max.callbackGapMs = Math.max(this.diag.max.callbackGapMs, gap);
        if (gap > bufMs * 1.6) this.diag.log("callback_late", { gapMs: Math.round(gap), bufMs: Math.round(bufMs) });
      }
      if (this.lastPT != null) {
        const lost = (e.playbackTime - (this.lastPT + n / this.ctx.sampleRate)) * 1000;
        // Browsers report this time with ~±15 ms of jitter; a real glitch
        // loses (or repeats) a good part of a whole chunk.
        if (Math.abs(lost) > Math.max(25, bufMs * 0.4)) this.diag.log("audio_glitch", { ms: Math.round(lost) });
      }
      this.lastCbAt = nowCb;
      this.lastPT = e.playbackTime;
      if (this.offset == null || this.k == null || this.hi < 0) { L.fill(0); R.fill(0); return; }

      // Which hub-time sample must be heard at the start of this buffer?
      const perf = (e.playbackTime - this.k) * 1000;
      const hub = perf + this.offset - (this.cfg.delay_ms || 0);
      const target = hub * FRAMES_PER_MS;
      if (this.readPos == null || Math.abs(target - this.readPos) > JUMP_MS * FRAMES_PER_MS) {
        if (this.readPos != null) { // way off (hiccup, delay change)
          this.jumps++;
          this.diag.log("skip", { errMs: Math.round((target - this.readPos) / FRAMES_PER_MS) });
        }
        this.readPos = target;
        this.errAvg = 0;
      }
      const err = target - this.readPos; // frames we are behind
      // Steer on the smoothed error so timing noise doesn't wobble the pitch.
      this.errAvg += (err - this.errAvg) * 0.15;
      this.lastErrMs = this.errAvg / FRAMES_PER_MS;
      const corr = 1 + Math.max(-0.003, Math.min(0.003, (this.errAvg / NET_RATE) * 0.5));
      const step = (NET_RATE / this.ctx.sampleRate) * corr;

      const c = this.cfg;
      const want = c.enabled && !c.muted ? Math.min(4, Math.max(0, c.volume)) : 0;
      const g0 = this.gain;
      let starved = false;
      let p = this.readPos;
      for (let j = 0; j < n; j++) {
        const i = Math.floor(p);
        if (i + 1 > this.hi || i < this.hi - RING + 2) {
          L[j] = 0; R[j] = 0; starved = true;
        } else {
          const f = p - i, a = i % RING, b = (i + 1) % RING;
          const g = g0 + (want - g0) * (j + 1) / n;
          const l = (this.ringL[a] + (this.ringL[b] - this.ringL[a]) * f) * g;
          const r = (this.ringR[a] + (this.ringR[b] - this.ringR[a]) * f) * g;
          L[j] = l > 1 ? 1 : l < -1 ? -1 : l;
          R[j] = r > 1 ? 1 : r < -1 ? -1 : r;
        }
        p += step;
      }
      this.readPos = p;
      this.gain = want;
      // Alignment chirps (see align.rs on the hub): played exactly where the
      // music for that hub time plays, so the microphone hears this device's
      // real timing.
      if (this.clicks && this.clicks.length) {
        const sr = this.ctx.sampleRate;
        if (!this.chirp || this.chirpRate !== sr) { this.chirp = makeChirp(sr); this.chirpRate = sr; }
        const c = this.chirp;
        this.clicks = this.clicks.filter(at => {
          const s0 = Math.round((at - hub) * sr / 1000);
          for (let j = Math.max(0, s0); j < Math.min(n, s0 + c.length); j++) { L[j] += c[j - s0]; R[j] += c[j - s0]; }
          return s0 + c.length > n && s0 < sr * 10; // still to come (drop stale ones)
        });
      }
      if (starved && !this.starved) {
        this.underruns++;
        this.diag.log("dropout", { behindMs: Math.round((this.readPos - this.hi) / FRAMES_PER_MS) });
      }
      this.starved = starved;
    }

    report(playing = true) {
      this.send({
        type: "stats",
        min_margin_ms: this.minMargin === Infinity ? 999 : this.minMargin,
        late: this.late,
        output_latency_ms: this.outLatency() * 1000,
        rtt_ms: this.rtt,
        underruns: this.underruns,
        jumps: this.jumps,
        // Still counts when the page is hidden: a background tab keeps
        // playing, and its stutter is real. (A page frozen for seconds is
        // told apart by the hub: it's far more than a Wi-Fi hiccup behind.)
        playing: playing && this.running && !!this.cfg.enabled,
      });
      this.resetStats();
    }

    status() {
      if (!this.running) return;
      let state = "connecting";
      if (this.ws && this.ws.readyState === 1) {
        if (this.offset == null) state = "syncing";
        else if (!this.cfg.enabled) state = "switched off";
        else if (this.hi < 0) state = "waiting for sound";
        else if (this.starved) state = "waiting for sound";
        else state = "playing";
      }
      this.onStatus({
        state,
        rtt: this.rtt,
        errMs: this.lastErrMs,
        outLatencyMs: this.outLatency() * 1000,
        netDelayMs: this.cfg.net_delay_ms,
        underruns: this.underruns,
        jumps: this.jumps,
        rate: this.ctx ? this.ctx.sampleRate : 0,
        keep: this.keep.mode,
        codec: this.dec ? "opus" : "pcm",
        slow: !!this.lateLoggedAt && performance.now() - this.lateLoggedAt < 5000,
        canPopOut: this.keep.canPopOut,
        poppedOut: this.keep.poppedOut,
      });
    }
  }

  window.SyncAudioPlayer = Player;
})();
