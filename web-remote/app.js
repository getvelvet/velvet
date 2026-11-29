/* Velvet web remote. No build step, no dependencies.
 * Speaks velvet-proto: RemoteEvent over /ws/remote, REST under /api/v1 (same origin). */
(() => {
  "use strict";

  const LONG_PRESS_MS = 500;
  const REPEAT_DELAY_MS = 400;
  const REPEAT_EVERY_MS = 115;
  const SEEK_SETTLE_MS = 1500;
  const SEARCH_DEBOUNCE_MS = 280;
  const SOCKET_STALE_MS = 30000;
  const SOCKET_PROBE_TIMEOUT_MS = 4000;
  const MEDIA_CACHE_LIMIT = 120;

  const $ = (id) => document.getElementById(id);
  const app = document.querySelector(".app");
  const scrub = $("scrub");
  const timePosition = $("time-position");
  const timeDuration = $("time-duration");
  const timeEnds = $("time-ends");
  const playPauseButton = $("play-pause");
  const playPauseIcon = $("play-pause-icon");
  const timeFmt = new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit" });

  /** device_id -> { id, name, model, online, screen, nowPlaying, receivedAt } */
  const devices = new Map();
  let preferredDeviceId = readPreference("velvet.device");
  let selectedId = preferredDeviceId;

  /* ---------- Small helpers ---------- */

  function readPreference(key) {
    try { return localStorage.getItem(key); } catch { return null; }
  }

  function writePreference(key, value) {
    try { localStorage.setItem(key, value); } catch { /* private mode: not essential */ }
  }

  function element(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  /** Only change the DOM when needed, so screen readers and focus are left alone. */
  function setText(node, value) {
    if (node.textContent !== value) node.textContent = value;
  }

  function setAttr(node, name, value) {
    if (node.getAttribute(name) !== value) node.setAttribute(name, value);
  }

  function clock(seconds) {
    const total = Math.max(0, Math.floor(seconds || 0));
    const h = Math.floor(total / 3600);
    const m = Math.floor((total % 3600) / 60);
    const s = String(total % 60).padStart(2, "0");
    return h > 0 ? `${h}:${String(m).padStart(2, "0")}:${s}` : `${m}:${s}`;
  }

  const reducedMotionQuery = window.matchMedia ? window.matchMedia("(prefers-reduced-motion: reduce)") : null;
  const reducedMotion = () => reducedMotionQuery?.matches === true;

  function haptic(ms = 8) {
    if (reducedMotion()) return;
    if (typeof navigator.vibrate === "function") {
      try {
        navigator.vibrate(ms);
        return;
      } catch { /* fall through to iOS switch haptic */ }
    }
    const label = $("haptic-label");
    if (label) label.click();
  }

  let toastTimer = 0;
  function toast(message) {
    const node = $("toast");
    node.textContent = message;
    // A popover sits in the top layer, so it stays visible above an open sheet.
    if (node.showPopover) {
      if (node.matches(":popover-open")) node.hidePopover();
      node.showPopover();
    }
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => {
      if (node.hidePopover && node.matches(":popover-open")) node.hidePopover();
      else node.textContent = "";
    }, 2400);
  }

  /** Brain artwork paths are relative to the brain, which is this page's origin. */
  function artworkUrl(path) {
    if (typeof path !== "string" || !path) return null;
    try {
      const url = new URL(path.startsWith("http") ? path : `/${path.replace(/^\/+/, "")}`, location.origin);
      return url.protocol === "http:" || url.protocol === "https:" ? url.href : null;
    } catch {
      return null;
    }
  }

  /* ---------- Optional pairing (brains started with VELVET_REQUIRE_AUTH=1) ---------- */

  /** Bearer token from the one-time pairing exchange; absent on open LAN brains. */
  let authToken = readPreference("velvet.token");

  /** Exchange a 6-digit pairing code for a durable bearer token. */
  async function exchangePairCode(rawCode) {
    const code = String(rawCode || "").replace(/\D+/g, "");
    if (!/^\d{6}$/.test(code)) {
      return { ok: false, error: "Enter the 6-digit code shown on your TV." };
    }
    try {
      const response = await fetch("/api/v1/pairing/exchange", {
        method: "POST",
        headers: { "Content-Type": "application/json", Accept: "application/json" },
        body: JSON.stringify({ code, device_name: "Web Remote" }),
      });
      if (!response.ok) {
        if (response.status === 403) return { ok: false, error: "That code is invalid or expired." };
        if (response.status === 429) return { ok: false, error: "Too many attempts. Wait a moment and try again." };
        return { ok: false, error: `Pairing failed (HTTP ${response.status}).` };
      }
      const body = await response.json();
      if (typeof body.token !== "string" || !body.token) {
        return { ok: false, error: "Brain did not return a pairing token." };
      }
      authToken = body.token;
      writePreference("velvet.token", authToken);
      return { ok: true };
    } catch {
      return { ok: false, error: "Could not reach brain to exchange pair code." };
    }
  }

  /** `/remote#pair=123456` exchanges the code once, then forgets it. */
  async function pairFromHash() {
    const params = new URLSearchParams(location.hash.replace(/^#/, ""));
    const code = params.get("pair");
    if (!code) return;
    history.replaceState(null, "", location.pathname + location.search);
    await exchangePairCode(code);
  }

  function authHeaders(extra) {
    return authToken ? { ...extra, Authorization: `Bearer ${authToken}` } : extra;
  }

  async function getJson(path, signal) {
    const timeout = AbortSignal.timeout ? AbortSignal.timeout(12000) : null;
    const signals = [signal, timeout].filter(Boolean);
    const combined = signals.length > 1 && AbortSignal.any ? AbortSignal.any(signals) : signals[0];
    const response = await fetch(path, { signal: combined, headers: authHeaders({ Accept: "application/json" }) });
    if (!response.ok) throw new Error(`HTTP ${response.status}`);
    return response.json();
  }

  /* ---------- /ws/remote ---------- */

  let socket = null;
  let retryTimer = 0;
  let retryMs = 500;
  let everConnected = false;
  let lastMessageAt = 0;
  let socketStartedAt = 0;
  let socketProbeTimer = 0;

  const isLive = () => socket !== null && socket.readyState === WebSocket.OPEN;
  const networkUsable = () => document.visibilityState === "visible" && navigator.onLine !== false;

  function clearSocketProbe() {
    clearTimeout(socketProbeTimer);
    socketProbeTimer = 0;
  }

  function reconnect() {
    clearTimeout(retryTimer);
    clearSocketProbe();
    retryMs = 500;
    if (socket) {
      const previous = socket;
      socket = null;
      try { previous.close(); } catch { /* ignore stale socket close */ }
    }
    connect();
  }

  function scheduleReconnect() {
    clearTimeout(retryTimer);
    if (!networkUsable()) return;
    retryTimer = setTimeout(() => {
      retryTimer = 0;
      if (networkUsable()) connect();
    }, retryMs + Math.random() * 250);
    retryMs = Math.min(retryMs * 2, 8000);
  }

  function connect() {
    clearTimeout(retryTimer);
    if (!networkUsable()) return;
    if (socket && (socket.readyState === WebSocket.OPEN || socket.readyState === WebSocket.CONNECTING)) return;
    setLinkState(everConnected ? "reconnecting" : "connecting");

    const scheme = location.protocol === "https:" ? "wss:" : "ws:";
    const query = authToken ? `?token=${encodeURIComponent(authToken)}` : "";
    socketStartedAt = performance.now();
    const next = new WebSocket(`${scheme}//${location.host}/ws/remote${query}`);
    socket = next;

    next.addEventListener("open", () => {
      if (socket !== next) return;
      everConnected = true;
      retryMs = 500;
      lastMessageAt = performance.now();
      setLinkState("live");
      render();
    });

    next.addEventListener("message", (message) => {
      if (socket !== next || typeof message.data !== "string") return;
      lastMessageAt = performance.now();
      clearSocketProbe();
      let event;
      try { event = JSON.parse(message.data); } catch { return; }
      handleEvent(event);
    });

    next.addEventListener("close", () => {
      if (socket !== next) return;
      socket = null;
      clearSocketProbe();
      stopAllHolds();
      // What we knew about the TVs is stale until the brain tells us again.
      for (const device of devices.values()) {
        device.online = false;
        device.nowPlaying = null;
      }
      setLinkState("reconnecting");
      render();
      scheduleReconnect();
    });
  }

  function probeSocket() {
    if (!isLive() || performance.now() - lastMessageAt <= SOCKET_STALE_MS) return;
    try {
      socket.send(JSON.stringify({ type: "device_list", devices: [] }));
      clearTimeout(socketProbeTimer);
      socketProbeTimer = setTimeout(() => {
        socketProbeTimer = 0;
        if (isLive() && performance.now() - lastMessageAt > SOCKET_STALE_MS) reconnect();
      }, SOCKET_PROBE_TIMEOUT_MS);
    } catch {
      reconnect();
    }
  }

  function setLinkState(state) {
    const node = $("link-state");
    const label = $("link-label");
    node.dataset.state = state;
    if (state === "live") {
      const device = activeDevice();
      if (device && device.online) {
        node.dataset.tv = "online";
        setText(label, device.name);
      } else if (device) {
        node.dataset.tv = "offline";
        setText(label, `${device.name} offline`);
      } else {
        node.dataset.tv = "none";
        setText(label, "Brain online");
      }
      return;
    }
    node.dataset.tv = "none";
    setText(label, { connecting: "Connecting…", reconnecting: "Reconnecting…" }[state]);
  }

  // Phones drop sockets in the background; come back without waiting out the backoff.
  function reconnectNow() {
    if (!networkUsable()) return;
    if (socket?.readyState === WebSocket.CONNECTING) {
      if (performance.now() - socketStartedAt > 10000) reconnect();
      return;
    }
    if (isLive()) {
      probeSocket();
      return;
    }
    retryMs = 500;
    connect();
  }
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "hidden") {
      stopAllHolds();
      clearTimeout(retryTimer);
      retryTimer = 0;
      clearSocketProbe();
      stopTimesTimer();
    } else {
      reconnectNow();
      renderTimes();
      syncTimesTimer();
    }
  });
  window.addEventListener("online", reconnectNow);
  window.addEventListener("pageshow", reconnectNow);
  window.addEventListener("offline", () => {
    clearTimeout(retryTimer);
    retryTimer = 0;
    clearSocketProbe();
  });

  function upsert(id, changes) {
    if (typeof id !== "string" || !id) return null;
    const device = devices.get(id) || {
      id, name: "TV", model: "", online: false, screen: "", nowPlaying: null, receivedAt: 0,
    };
    Object.assign(device, changes);
    devices.set(id, device);
    return device;
  }

  function nowPlayingChanges(id, nowPlaying) {
    // Right after a seek or toggle, late reports of the old position would make the bar jump.
    if (pending && pending.deviceId === id && performance.now() < pending.until && nowPlaying) {
      return {};
    }
    return { nowPlaying: nowPlaying || null, receivedAt: performance.now() };
  }

  function handleEvent(event) {
    if (!event || typeof event !== "object" || event.type !== "device_list" || !Array.isArray(event.devices)) return;
    const listed = new Set();
    for (const entry of event.devices) {
      if (!entry || !entry.device_id) continue;
      listed.add(entry.device_id);
      upsert(entry.device_id, {
        name: entry.name || "TV",
        model: entry.model || "",
        online: entry.online === true,
        ...(typeof entry.screen === "string" ? { screen: entry.screen } : {}),
        ...(entry.online === true ? nowPlayingChanges(entry.device_id, entry.now_playing) : { nowPlaying: null }),
      });
    }
    for (const id of devices.keys()) if (!listed.has(id)) devices.delete(id);
    render();
  }

  /* ---------- Sending ---------- */

  function activeDevice() {
    return devices.get(selectedId) || null;
  }

  /** Commands are never queued: a D-pad press replayed after a reconnect would be wrong. */
  function send(type, fields) {
    const device = activeDevice();
    if (!isLive()) {
      toast("Not connected to the brain");
      return false;
    }
    if (!device || !device.online) {
      toast(device ? `${device.name} is offline` : "No TV connected");
      return false;
    }
    socket.send(JSON.stringify({ type, target_device_id: device.id, ...fields }));
    return true;
  }

  const sendDpad = (action) => send("dpad", { action });
  const sendPlayback = (action, seekSecs = null) => send("playback_control", { action, seek_secs: seekSecs });

  /* ---------- TV switcher ---------- */

  function chooseSelection() {
    const current = activeDevice();
    if (current && current.online) return;
    const online = [...devices.values()].filter((d) => d.online);
    const remembered = devices.get(preferredDeviceId);
    const next = (remembered && remembered.online ? remembered : null)
      || online.find((d) => d.nowPlaying)
      || online[0]
      || current
      || devices.values().next().value;
    selectedId = next ? next.id : null;
  }

  const deviceButtons = new Map();

  function renderDevices() {
    const container = $("devices");
    const count = String(devices.size);
    if (container.dataset.count !== count) container.dataset.count = count;
    for (const [id, button] of deviceButtons) {
      if (!devices.has(id)) {
        button.remove();
        deviceButtons.delete(id);
      }
    }
    const hide = devices.size <= 1;
    if (container.hidden !== hide) container.hidden = hide;
    if (hide) return;
    const multiTv = devices.size > 1;
    for (const device of devices.values()) {
      let button = deviceButtons.get(device.id);
      if (!button) {
        button = element("button", "device");
        button.type = "button";
        button.setAttribute("role", "radio");
        button.append(element("span", "device-dot"), element("span", "device-name"));
        button.addEventListener("click", () => {
          if (devices.size > 1) selectDevice(device.id);
        });
        deviceButtons.set(device.id, button);
        container.append(button);
      }
      const checked = device.id === selectedId;
      const disabled = !multiTv;
      const online = String(device.online);
      const tabIndex = multiTv && checked ? 0 : -1;
      if (button.disabled !== disabled) button.disabled = disabled;
      if (button.dataset.online !== online) button.dataset.online = online;
      setAttr(button, "aria-checked", String(checked));
      setAttr(button, "aria-label", `${device.name}, ${device.online ? "online" : "offline"}`);
      if (button.tabIndex !== tabIndex) button.tabIndex = tabIndex;
      setText(button.lastElementChild, device.name);
    }
  }

  function selectDevice(id) {
    stopAllHolds();
    selectedId = id;
    preferredDeviceId = id;
    pending = null;
    writePreference("velvet.device", id);
    haptic();
    render();
  }

  /** Arrow keys move within a radio group, as the ARIA pattern expects. */
  function radioKeys(container) {
    container.addEventListener("keydown", (event) => {
      const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[event.key];
      if (!step) return;
      const radios = [...container.querySelectorAll('[role="radio"]')];
      const index = radios.indexOf(document.activeElement);
      if (index < 0) return;
      event.preventDefault();
      const next = radios[(index + step + radios.length) % radios.length];
      next.focus();
      next.click();
    });
  }
  radioKeys($("devices"));
  radioKeys($("filters"));

  /* ---------- Now playing ---------- */

  let scrubbing = false;
  let pending = null; // { deviceId, until } after an optimistic change
  let artworkFor = null;
  const mediaCache = new Map();
  let timesTimer = 0;
  const timeDom = {
    key: "", disabled: null, max: null, value: null, fill: null,
    position: null, duration: null, ends: null, aria: null, endMinute: null, endMinuteText: "",
  };

  function cacheMedia(id, item) {
    if (!id || !item) return;
    mediaCache.delete(id);
    mediaCache.set(id, item);
    while (mediaCache.size > MEDIA_CACHE_LIMIT) mediaCache.delete(mediaCache.keys().next().value);
  }

  function cachedMedia(id) {
    const item = mediaCache.get(id);
    if (item) {
      mediaCache.delete(id);
      mediaCache.set(id, item);
    }
    return item;
  }

  function position(device) {
    const playing = device.nowPlaying;
    if (!playing) return 0;
    const elapsed = playing.paused ? 0 : (performance.now() - device.receivedAt) / 1000;
    const raw = (Number(playing.position_secs) || 0) + elapsed;
    const duration = Number(playing.duration_secs) || 0;
    return duration > 0 ? Math.min(raw, duration) : raw;
  }

  function optimistic(device, changes) {
    device.nowPlaying = { ...device.nowPlaying, position_secs: position(device), ...changes };
    device.receivedAt = performance.now();
    pending = { deviceId: device.id, until: performance.now() + SEEK_SETTLE_MS };
    render();
  }

  function seekTo(seconds) {
    const device = activeDevice();
    if (!device?.nowPlaying) return;
    const duration = Number(device.nowPlaying.duration_secs) || 0;
    const target = Math.max(0, duration > 0 ? Math.min(seconds, duration) : seconds);
    if (sendPlayback("seek", target)) optimistic(device, { position_secs: target });
  }

  function renderTimes() {
    const device = activeDevice();
    if (!device?.nowPlaying) {
      timeDom.key = "";
      return;
    }
    const duration = Number(device.nowPlaying.duration_secs) || 0;
    const durationSecond = Math.max(0, Math.round(duration));
    const at = scrubbing ? Number(scrub.value) : position(device);
    const second = Math.max(0, Math.floor(at));
    const paused = device.nowPlaying.paused === true;
    const endAtMs = duration > 0 && !paused ? Date.now() + (duration - at) * 1000 : 0;
    const endMinute = endAtMs ? Math.floor(endAtMs / 60000) : 0;
    const key = [second, durationSecond, paused, endMinute, scrubbing].join("|");
    if (key === timeDom.key) return;
    timeDom.key = key;

    const disabled = duration <= 0;
    if (timeDom.disabled !== disabled) {
      scrub.disabled = disabled;
      timeDom.disabled = disabled;
    }
    const max = String(Math.max(1, durationSecond));
    if (timeDom.max !== max) {
      scrub.max = max;
      timeDom.max = max;
    }
    const value = String(second);
    if (!scrubbing && timeDom.value !== value) {
      scrub.value = value;
    }
    timeDom.value = value;
    const fill = duration > 0 ? `${Math.min(100, (second / Math.max(1, durationSecond)) * 100)}%` : "0%";
    if (timeDom.fill !== fill) {
      scrub.style.setProperty("--fill", fill);
      timeDom.fill = fill;
    }
    const aria = `${clock(second)} of ${clock(duration)}`;
    if (timeDom.aria !== aria) {
      scrub.setAttribute("aria-valuetext", aria);
      timeDom.aria = aria;
    }
    const positionText = clock(second);
    if (timeDom.position !== positionText) {
      setText(timePosition, positionText);
      timeDom.position = positionText;
    }
    const durationText = duration > 0 ? clock(duration) : "–:––";
    if (timeDom.duration !== durationText) {
      setText(timeDuration, durationText);
      timeDom.duration = durationText;
    }
    let endsMinute = "";
    if (endMinute) {
      if (timeDom.endMinute !== endMinute) {
        timeDom.endMinute = endMinute;
        timeDom.endMinuteText = timeFmt.format(new Date(endAtMs));
      }
      endsMinute = timeDom.endMinuteText;
    }
    const ends = endMinute ? `Ends at ${endsMinute}` : paused ? "Paused" : "";
    if (timeDom.ends !== ends) {
      setText(timeEnds, ends);
      timeDom.ends = ends;
    }
  }

  function stopTimesTimer() {
    clearInterval(timesTimer);
    timesTimer = 0;
  }

  function syncTimesTimer() {
    const device = activeDevice();
    const playing = device?.online ? device.nowPlaying : null;
    const active = document.visibilityState === "visible" && playing && !playing.paused;
    if (active) {
      if (!timesTimer) timesTimer = setInterval(renderTimes, 1000);
    } else {
      stopTimesTimer();
    }
  }

  /** "4K · DV · HEVC · AC3 5.1 · Optical native" -> chips, optical one highlighted. */
  function renderBadges(badge) {
    const list = $("now-badges");
    if (list.dataset.badge === badge) return;
    list.dataset.badge = badge;
    list.replaceChildren(
      ...badge.split("·").map((part) => part.trim()).filter(Boolean)
        .map((part) => element("li", /optical/i.test(part) ? "optical" : "", part)),
    );
  }

  /** Lightens a poster colour until it reads at 4.5:1 or better on the canvas. */
  function legibleAccent(rgb) {
    if (!Array.isArray(rgb) || rgb.length !== 3 || !rgb.every((v) => Number.isFinite(v))) return null;
    const luminance = (c) => {
      const [r, g, b] = c.map((v) => {
        const s = v / 255;
        return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
      });
      return 0.2126 * r + 0.7152 * g + 0.0722 * b;
    };
    const canvas = luminance([10, 9, 8]);
    let colour = rgb.map((v) => Math.min(255, Math.max(0, v)));
    for (let i = 0; i < 20 && (luminance(colour) + 0.05) / (canvas + 0.05) < 4.5; i++) {
      colour = colour.map((v) => v + (255 - v) * 0.12);
    }
    return `rgb(${colour.map(Math.round).join(" ")})`;
  }

  function showArtwork(mediaId) {
    if (artworkFor === mediaId) return;
    artworkFor = mediaId;
    const art = $("now-art");
    art.hidden = true;
    app.style.removeProperty("--media-accent");
    if (!mediaId) return;

    const apply = (item) => {
      if (artworkFor !== mediaId || !item) return;
      const url = artworkUrl(item.poster_path);
      if (url) {
        art.onload = () => { if (artworkFor === mediaId) art.hidden = false; };
        art.src = url;
      }
      const rawFocus = item.palette?.focus_rgb;
      const isLegacyIris = Array.isArray(rawFocus) && rawFocus[0] === 139 && rawFocus[1] === 124 && rawFocus[2] === 255;
      const accent = isLegacyIris ? null : legibleAccent(rawFocus);
      if (accent) app.style.setProperty("--media-accent", accent);
    };

    const cached = cachedMedia(mediaId);
    if (cached) {
      apply(cached);
      return;
    }
    getJson(`/api/v1/media/${encodeURIComponent(mediaId)}`)
      .then((body) => {
        const item = body?.id ? body : body?.item || body?.media;
        if (item) cacheMedia(mediaId, item);
        apply(item);
      })
      .catch(() => { /* artwork is decoration; the controls do not depend on it */ });
  }

  function renderNowPlaying() {
    const device = activeDevice();
    const playing = device?.online ? device.nowPlaying : null;
    $("now").dataset.active = String(Boolean(playing));
    $("now-live").hidden = !playing;
    $("now-idle").hidden = Boolean(playing);

    if (!playing) {
      scrubbing = false;
      showArtwork(null);
      let title = "No TV connected";
      let detail = "Open Velvet on a TV and it appears here.";
      if (!isLive()) {
        title = everConnected ? "Lost the brain" : "Connecting to the brain";
        detail = "Retrying automatically.";
      } else if (device && !device.online) {
        title = `${device.name} is offline`;
        detail = "Open Velvet on that TV to control it.";
      } else if (device) {
        title = "Nothing playing";
        detail = {
          trailer: `${device.name} is playing a trailer.`,
          search: `${device.name} is showing search results.`,
        }[device.screen] || `${device.name} is browsing.`;
      }
      setText($("idle-title"), title);
      setText($("idle-detail"), detail);
      timeDom.key = "";
      syncTimesTimer();
      return;
    }

    setText($("now-title"), playing.title || "Untitled");
    setText($("now-subtitle"), playing.subtitle || "");
    renderBadges(playing.stream_badge || "");
    showArtwork(playing.media_id || null);
    setAttr(playPauseIcon, "href", playing.paused ? "#i-play" : "#i-pause");
    setAttr(playPauseButton, "aria-label", playing.paused ? "Play" : "Pause");
    renderTimes();
    syncTimesTimer();
  }

  function render() {
    chooseSelection();
    app.dataset.ready = String(isLive() && Boolean(activeDevice()?.online));
    const linkNode = $("link-state");
    if (linkNode.dataset.state) setLinkState(linkNode.dataset.state);
    renderDevices();
    renderNowPlaying();
  }

  scrub.addEventListener("input", () => {
    scrubbing = true;
    renderTimes();
  });
  scrub.addEventListener("change", () => {
    scrubbing = false;
    haptic();
    seekTo(Number(scrub.value));
  });
  scrub.addEventListener("pointercancel", () => { scrubbing = false; });
  scrub.addEventListener("blur", () => { scrubbing = false; });

  playPauseButton.addEventListener("click", () => {
    const device = activeDevice();
    if (!device?.nowPlaying) return;
    haptic();
    // Explicit play/pause is safe to repeat; a toggle is not if our state is stale.
    const paused = !device.nowPlaying.paused;
    if (sendPlayback(paused ? "pause" : "play")) optimistic(device, { paused });
  });

  for (const button of document.querySelectorAll("[data-skip]")) {
    button.addEventListener("click", () => {
      const device = activeDevice();
      if (!device?.nowPlaying) return;
      haptic();
      seekTo(position(device) + Number(button.dataset.skip));
    });
  }

  for (const button of document.querySelectorAll("[data-playback]")) {
    button.addEventListener("click", () => {
      haptic();
      sendPlayback(button.dataset.playback);
    });
  }

  /* ---------- D-pad ---------- */

  const holds = new Set(); // cancel functions for in-progress presses

  function stopAllHolds() {
    for (const cancel of [...holds]) cancel();
  }
  window.addEventListener("blur", stopAllHolds);

  const isPrimaryPress = (event) => event.isPrimary && event.button === 0;

  /** Arrows fire on touch-down and repeat while held. */
  for (const button of document.querySelectorAll("[data-repeat]")) {
    const action = button.dataset.repeat;
    let timer = 0;
    const stop = () => {
      clearTimeout(timer);
      button.classList.remove("held");
      holds.delete(stop);
    };
    button.addEventListener("pointerdown", (event) => {
      if (!isPrimaryPress(event)) return;
      stopAllHolds();
      haptic();
      if (!sendDpad(action)) return;
      button.classList.add("held");
      holds.add(stop);
      const repeat = () => {
        if (!sendDpad(action)) return stop();
        timer = setTimeout(repeat, REPEAT_EVERY_MS);
      };
      timer = setTimeout(repeat, REPEAT_DELAY_MS);
    });
    for (const type of ["pointerup", "pointercancel", "pointerleave", "lostpointercapture"]) {
      button.addEventListener(type, stop);
    }
    // detail 0 means keyboard or assistive tech; pointer presses were handled above.
    button.addEventListener("click", (event) => {
      if (event.detail === 0) sendDpad(action);
    });
    button.addEventListener("contextmenu", (event) => event.preventDefault());
  }

  /** OK: release early for Select, hold for LongSelect (the TV's source picker). */
  (() => {
    const ok = $("ok");
    let timer = 0;
    let armed = false;
    const cancel = () => {
      clearTimeout(timer);
      armed = false;
      ok.classList.remove("pressing", "long-fired");
      holds.delete(cancel);
    };
    ok.addEventListener("pointerdown", (event) => {
      if (!isPrimaryPress(event)) return;
      stopAllHolds();
      armed = true;
      holds.add(cancel);
      ok.classList.add("pressing");
      haptic();
      timer = setTimeout(() => {
        armed = false;
        ok.classList.add("long-fired");
        haptic(20);
        if (sendDpad("long_select")) toast("Opening sources on the TV");
      }, LONG_PRESS_MS);
    });
    ok.addEventListener("pointerup", (event) => {
      // Touch captures the pointer to the button, so check where the finger actually lifted.
      const box = ok.getBoundingClientRect();
      const inside = event.clientX >= box.left && event.clientX <= box.right
        && event.clientY >= box.top && event.clientY <= box.bottom;
      const select = armed && inside;
      cancel();
      if (select) sendDpad("select");
    });
    ok.addEventListener("pointercancel", cancel);
    ok.addEventListener("pointerleave", cancel);
    ok.addEventListener("click", (event) => {
      if (event.detail === 0) sendDpad("select");
    });
    ok.addEventListener("contextmenu", (event) => event.preventDefault());
  })();

  for (const button of document.querySelectorAll("[data-dpad]")) {
    button.addEventListener("click", () => {
      haptic();
      const action = button.dataset.dpad;
      if (action === "trailer" && activeDevice()?.nowPlaying) {
        toast("Stop playback to watch a trailer");
        return;
      }
      sendDpad(action);
    });
  }

  // Desktop: the keyboard drives the TV whenever nothing else wants the keys.
  document.addEventListener("keydown", (event) => {
    if (event.defaultPrevented || event.ctrlKey || event.metaKey || event.altKey) return;
    if (document.querySelector("dialog[open]")) return;
    const focused = event.target instanceof Element ? event.target : document.body;
    if (focused.closest('input, textarea, select, [role="radiogroup"]')) return;
    if ((event.key === "Enter" || event.key === " ") && focused.closest("button, a")) return;
    if (event.key === "/") {
      event.preventDefault();
      openSearch();
      return;
    }
    const action = {
      ArrowUp: "up", ArrowDown: "down", ArrowLeft: "left", ArrowRight: "right",
      Enter: event.shiftKey ? "long_select" : "select",
      Backspace: "back", Escape: "back", h: "home", t: "trailer", " ": "play_pause",
    }[event.key];
    if (!action) return;
    event.preventDefault();
    sendDpad(action);
  });

  /* ---------- Sheets ---------- */

  function openSheet(dialog) {
    stopAllHolds();
    if (!dialog.open) dialog.showModal();
  }

  for (const dialog of document.querySelectorAll("dialog")) {
    dialog.addEventListener("click", (event) => {
      if (event.target.closest("[data-close]")) {
        haptic();
        dialog.close();
      }
      // A click on the dialog element itself, above the sheet, is the backdrop.
      else if (event.target === dialog && event.clientY < dialog.getBoundingClientRect().top) dialog.close();
    });
  }

  /* ---------- Search ---------- */

  const searchInput = $("search-input");
  let searchKind = "";
  let searchTimer = 0;
  let searchAbort = null;
  let shownQuery = "";

  function openSearch() {
    openSheet($("search-sheet"));
    searchInput.focus();
    searchInput.select();
  }
  $("open-search").addEventListener("click", () => {
    haptic();
    openSearch();
  });

  function scheduleSearch(delay = SEARCH_DEBOUNCE_MS) {
    clearTimeout(searchTimer);
    searchTimer = setTimeout(runSearch, delay);
  }

  function clearResults(message) {
    shownQuery = "";
    $("results").replaceChildren();
    $("show-on-tv").hidden = true;
    $("search-retry").hidden = true;
    setText($("search-status"), message);
  }

  async function runSearch() {
    const query = searchInput.value.trim();
    searchAbort?.abort();
    if (query.length < 2) {
      clearResults("Type at least two letters.");
      return;
    }
    const abort = new AbortController();
    searchAbort = abort;
    $("search-retry").hidden = true;
    setText($("search-status"), "Searching…");
    const params = new URLSearchParams({ q: query });
    if (searchKind) params.set("kind", searchKind);
    try {
      const items = await getJson(`/api/v1/search?${params}`, abort.signal);
      if (abort !== searchAbort) return;
      if (!Array.isArray(items)) throw new Error("Unexpected response");
      if (items.length === 0) {
        clearResults(`Nothing found for “${query}”.`);
        return;
      }
      shownQuery = query;
      $("results").replaceChildren(...items.filter((item) => item && item.id).map(resultRow));
      $("show-on-tv").hidden = false;
      setText($("search-status"), `${items.length} result${items.length === 1 ? "" : "s"}`);
    } catch (error) {
      if (abort !== searchAbort) return;
      clearResults(`Search failed (${error.message}).`);
      $("search-retry").hidden = false;
    }
  }

  function resultRow(item) {
    cacheMedia(item.id, item);
    const row = element("li");

    const poster = element("div", "poster");
    poster.setAttribute("aria-hidden", "true");
    poster.append(element("span", "poster-initial", (item.title || "?").trim().charAt(0).toUpperCase()));
    const url = artworkUrl(item.poster_path);
    if (url) {
      const image = element("img");
      image.alt = "";
      image.setAttribute("loading", "lazy");
      image.setAttribute("decoding", "async");
      image.setAttribute("width", "56");
      image.setAttribute("height", "84");
      // The initial stays underneath until the lazy image loads; a missing poster keeps it.
      image.addEventListener("load", () => image.classList.add("loaded"), { once: true });
      image.addEventListener("error", () => image.remove(), { once: true });
      poster.append(image);
      image.src = url;
    }

    const text = element("div", "result-text");
    const kind = { movie: "Movie", series: "TV", anime: "Anime" }[item.kind];
    const meta = [kind, item.year, Number.isFinite(item.rating) ? `★ ${item.rating.toFixed(1)}` : null]
      .filter(Boolean).join(" · ");
    text.append(element("p", "result-title", item.title || "Untitled"), element("p", "result-meta", meta));

    const play = element("button", "play-on-tv", "Play on TV");
    play.type = "button";
    play.setAttribute("aria-label", `Play ${item.title || "this title"} on TV`);
    play.addEventListener("click", () => {
      haptic(14);
      // Null season/episode: the TV resumes where you were, or starts at S1 E1.
      const sent = send("play_media", { media_id: item.id, season: null, episode: null, stream_id: null });
      if (!sent) return;
      play.dataset.sent = "true";
      play.textContent = "Sent";
      toast(`Sent to ${activeDevice().name}`);
      setTimeout(() => {
        delete play.dataset.sent;
        play.textContent = "Play on TV";
      }, 2500);
    });

    row.append(poster, text, play);
    return row;
  }

  searchInput.addEventListener("input", () => scheduleSearch());
  $("search-form").addEventListener("submit", (event) => {
    event.preventDefault();
    scheduleSearch(0);
    searchInput.blur(); // drop the keyboard so the results are visible
  });
  $("search-retry").addEventListener("click", () => {
    haptic();
    scheduleSearch(0);
  });
  $("show-on-tv").addEventListener("click", () => {
    haptic();
    if (shownQuery && send("search_text", { query: shownQuery })) toast(`Showing “${shownQuery}” on the TV`);
  });
  for (const button of $("filters").children) {
    button.tabIndex = button.getAttribute("aria-checked") === "true" ? 0 : -1;
    button.addEventListener("click", () => {
      haptic();
      searchKind = button.dataset.kind;
      for (const other of $("filters").children) {
        other.setAttribute("aria-checked", String(other === button));
        other.tabIndex = other === button ? 0 : -1;
      }
      scheduleSearch(0);
    });
  }

  /* ---------- Pairing and brain status ---------- */

  let pairingRequest = 0;

  function fact(list, label, value) {
    if (value === undefined || value === null || value === "") return;
    const detail = element("dd");
    if (typeof value === "string" && /^https?:\/\//.test(value)) {
      const link = element("a", "", value);
      link.href = value;
      link.rel = "noopener";
      detail.append(link);
    } else {
      detail.textContent = String(value);
    }
    list.append(element("dt", "", label), detail);
  }

  /** /health has no struct in velvet-proto yet, so show whatever simple facts it returns. */
  function describe(value) {
    if (Array.isArray(value)) {
      return value.map((v) => (v && typeof v === "object" ? v.name || v.id || JSON.stringify(v) : v)).join(", ") || "none";
    }
    if (value && typeof value === "object") {
      return Object.entries(value).map(([k, v]) => `${k}: ${typeof v === "object" ? JSON.stringify(v) : v}`).join(", ");
    }
    return value;
  }

  function uptime(seconds) {
    const days = Math.floor(seconds / 86400);
    const hours = Math.floor((seconds % 86400) / 3600);
    const minutes = Math.floor((seconds % 3600) / 60);
    return days ? `${days}d ${hours}h` : hours ? `${hours}h ${minutes}m` : `${minutes}m`;
  }

  async function loadPairing() {
    const request = ++pairingRequest;
    const [pairing, health] = await Promise.allSettled([getJson("/api/v1/pairing"), getJson("/health")]);
    if (request !== pairingRequest) return;

    const error = $("pairing-error");
    error.hidden = pairing.status === "fulfilled";
    if (!error.hidden) setText(error, `Could not load pairing details (${pairing.reason.message}).`);

    const list = $("brain-facts");
    list.replaceChildren();
    const pairStatus = $("pair-status");
    const pairShare = $("pair-share");
    const pairManual = $("pair-manual");
    const pairCodeNode = $("pair-code");
    if (pairing.status === "fulfilled") {
      const info = pairing.value || {};
      const rawCode = typeof info.pair_code === "string" ? info.pair_code.trim() : "";
      const spacedCode = /^\d{6}$/.test(rawCode) ? `${rawCode.slice(0, 3)} ${rawCode.slice(3)}` : (rawCode || "······");
      pairCodeNode.dataset.raw = rawCode;
      setText(pairCodeNode, spacedCode);
      if (rawCode) {
        const brainName = info.brain_name || "Velvet Brain";
        pairStatus.hidden = false;
        setText($("pair-status-title"), authToken ? "This phone is paired" : "Connected on LAN");
        setText($("pair-status-detail"), `${brainName} is ready on this network.`);
        pairShare.hidden = false;
        pairShare.open = false;
        pairManual.open = false;
      } else {
        pairStatus.hidden = true;
        pairShare.hidden = true;
        pairShare.open = false;
        pairManual.open = true;
      }
      fact(list, "Name", info.brain_name);
      fact(list, "LAN", info.lan_url);
      fact(list, "Tailscale", info.tailscale_url);
      fact(list, "Remote", info.remote_url);
    } else {
      pairCodeNode.dataset.raw = "";
      pairStatus.hidden = true;
      pairShare.hidden = true;
      pairShare.open = false;
      pairManual.open = true;
    }
    if (health.status === "fulfilled" && health.value && typeof health.value === "object") {
      for (const [key, value] of Object.entries(health.value)) {
        if (key === "brain_name") continue;
        if (/^uptime(_secs|_seconds)?$/.test(key) && Number.isFinite(value)) fact(list, "Uptime", uptime(value));
        else fact(list, key.replace(/_/g, " ").replace(/^./, (c) => c.toUpperCase()), describe(value));
      }
    } else {
      fact(list, "Health", "Unavailable");
    }
    const online = [...devices.values()].filter((d) => d.online);
    const label = (d) => (d.model && !d.name.includes(d.model) ? `${d.name} (${d.model})` : d.name);
    fact(list, "TVs online", online.map(label).join(", ") || "none");
  }

  let pairingSubmitting = false;
  function updatePairSubmit() {
    const code = ($("pair-input").value || "").replace(/\D+/g, "");
    $("pair-submit").disabled = pairingSubmitting || !/^\d{6}$/.test(code);
  }
  $("pair-input").addEventListener("input", updatePairSubmit);

  $("open-pairing").addEventListener("click", () => {
    haptic();
    $("pair-feedback").hidden = true;
    $("pair-manual").open = !isLive();
    $("pair-share").open = false;
    $("brain-diagnostics").open = false;
    updatePairSubmit();
    openSheet($("pairing-sheet"));
    loadPairing();
  });

  for (const summary of document.querySelectorAll("details > summary")) {
    summary.addEventListener("click", () => haptic(6));
  }

  $("pair-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    haptic();
    const input = $("pair-input");
    const feedback = $("pair-feedback");
    feedback.hidden = false;
    feedback.dataset.state = "";
    setText(feedback, "Pairing...");
    pairingSubmitting = true;
    updatePairSubmit();
    try {
      const result = await exchangePairCode(input.value);
      if (!result.ok) {
        feedback.dataset.state = "error";
        setText(feedback, result.error);
        return;
      }
      input.value = "";
      feedback.dataset.state = "ok";
      setText(feedback, "Paired with brain");
      haptic(14);
      toast("Paired");
      reconnect();
      loadPairing();
    } finally {
      pairingSubmitting = false;
      updatePairSubmit();
    }
  });

  /** The brain is plain HTTP on the LAN, where the async clipboard API is unavailable. */
  async function copyText(node) {
    const value = node.dataset.raw || node.textContent;
    try {
      if (window.isSecureContext && navigator.clipboard) {
        await navigator.clipboard.writeText(value);
        return true;
      }
    } catch { /* fall through to the selection-based copy */ }
    const range = document.createRange();
    range.selectNodeContents(node);
    const selection = getSelection();
    selection.removeAllRanges();
    selection.addRange(range);
    const copied = document.execCommand("copy");
    if (copied) selection.removeAllRanges();
    return copied;
  }

  for (const button of document.querySelectorAll("[data-copy]")) {
    button.addEventListener("click", async () => {
      haptic();
      toast((await copyText($(button.dataset.copy))) ? "Copied" : "Selected. Use your phone’s copy action.");
    });
  }

  /* ---------- Start ---------- */

  render();
  pairFromHash().finally(connect);
})();
