/* Velvet web remote. No build step, no dependencies.
 * Speaks velvet-proto: RemoteEvent over /ws/remote, REST under /api/v1 (same origin). */
(() => {
  "use strict";

  const LONG_PRESS_MS = 500;
  const REPEAT_DELAY_MS = 400;
  const REPEAT_EVERY_MS = 115;
  const SKIP_COMMIT_DELAY_MS = 750;
  const SKIP_RUNGS = [15, 30, 60, 180, 300, 600, 1800];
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
  const skipSegmentButton = $("skip-segment");
  const skipSegmentLabel = $("skip-segment-label");
  const skipSegmentIcon = $("skip-segment-icon");
  const nextEpisodeButton = $("next-episode");
  const nextEpisodeLabel = $("next-episode-label");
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

  function readSession(key) {
    try { return sessionStorage.getItem(key); } catch { return null; }
  }

  function writeSession(key, value) {
    try { sessionStorage.setItem(key, value); } catch { /* private mode: closure fallback remains active */ }
  }

  function clearSession(key) {
    try { sessionStorage.removeItem(key); } catch { /* ignore */ }
  }

  function element(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  function svgIcon(symbolId, extraClass = "") {
    const ns = "http://www.w3.org/2000/svg";
    const svg = document.createElementNS(ns, "svg");
    svg.setAttribute("class", extraClass ? `icon ${extraClass}` : "icon");
    svg.setAttribute("aria-hidden", "true");
    svg.setAttribute("focusable", "false");
    const use = document.createElementNS(ns, "use");
    use.setAttribute("href", `#${symbolId}`);
    svg.append(use);
    return svg;
  }

  function safeExternalUrl(raw) {
    if (typeof raw !== "string" || !raw.trim()) return null;
    try {
      const url = new URL(raw.trim());
      if (url.protocol !== "https:" && url.protocol !== "http:") return null;
      const display = `${url.host}${url.pathname}`.replace(/\/+$/, "");
      return { href: url.href, display: display || url.host };
    } catch {
      return null;
    }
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

  /** Setup token is kept strictly in memory + sessionStorage, never localStorage. */
  let setupToken = readSession("velvet.setup_token");

  function setSetupToken(token) {
    const clean = typeof token === "string" ? token.trim() : "";
    if (clean) {
      setupToken = clean;
      writeSession("velvet.setup_token", clean);
    } else {
      setupToken = null;
      clearSession("velvet.setup_token");
    }
  }

  /**
   * Parse `/remote#setup?token=...` (or `#setup&token=...`), `/remote#diagnostics`, and
   * `/remote#pair=123456`, returning a redacted URL with secrets stripped.
   *
   * Setup tokens are read from the URL fragment only. A fragment never leaves the browser, so
   * the token stays out of HTTP request lines, preload requests, proxy/access logs, and
   * Referer headers. A legacy `?setup_token=` query parameter is never used as a credential:
   * by the time this code runs it has already been sent to the server, so it is only scrubbed
   * from the address bar and history, and the user is asked for a fresh fragment link.
   */
  function parseLocationIntent(pathname, search, hash) {
    const searchParams = new URLSearchParams(search || "");
    const rejectedQueryToken = searchParams.has("setup_token");
    searchParams.delete("setup_token");

    let openSetup = rejectedQueryToken;
    let initialTab = "setup";
    let extractedSetupToken = null;
    let pairCode = null;
    let cleanHash = hash || "";

    const rawHash = (hash || "").replace(/^#/, "");
    if (rawHash) {
      let hashRoute = rawHash;
      let hashQuery = "";
      const qIndex = rawHash.indexOf("?");
      if (qIndex >= 0) {
        hashRoute = rawHash.slice(0, qIndex);
        hashQuery = rawHash.slice(qIndex + 1);
      } else if (/^(setup|diagnostics)&/i.test(rawHash)) {
        const ampIndex = rawHash.indexOf("&");
        hashRoute = rawHash.slice(0, ampIndex);
        hashQuery = rawHash.slice(ampIndex + 1);
      }
      const routeLower = hashRoute.toLowerCase();
      if (routeLower === "setup" || routeLower === "diagnostics") {
        openSetup = true;
        const hashParams = new URLSearchParams(hashQuery);
        const tokenFromHash = hashParams.get("token") || hashParams.get("setup_token");
        if (tokenFromHash && tokenFromHash.trim()) extractedSetupToken = tokenFromHash.trim();
        hashParams.delete("token");
        hashParams.delete("setup_token");
        const pairFromHashQuery = hashParams.get("pair");
        if (pairFromHashQuery) {
          pairCode = pairFromHashQuery;
          hashParams.delete("pair");
        }
        const tabParam = (hashParams.get("tab") || "").toLowerCase();
        if (routeLower === "diagnostics" || tabParam === "diagnostics") initialTab = "diagnostics";
        const remainingHashQuery = hashParams.toString();
        cleanHash = `#${routeLower}${remainingHashQuery ? `?${remainingHashQuery}` : ""}`;
      } else {
        const hashParams = new URLSearchParams(rawHash);
        let modified = false;
        if (hashParams.has("pair")) {
          pairCode = hashParams.get("pair");
          hashParams.delete("pair");
          modified = true;
        }
        if (hashParams.has("setup_token")) {
          const val = hashParams.get("setup_token");
          if (val && val.trim()) extractedSetupToken = val.trim();
          openSetup = true;
          hashParams.delete("setup_token");
          modified = true;
        }
        if (modified) {
          const remaining = hashParams.toString();
          cleanHash = remaining ? `#${remaining}` : "";
        }
      }
    }

    const cleanSearch = searchParams.toString();
    const cleanUrl = `${pathname || ""}${cleanSearch ? `?${cleanSearch}` : ""}${cleanHash}`;
    const currentUrl = `${pathname || ""}${search || ""}${hash || ""}`;
    return {
      openSetup,
      initialTab,
      setupToken: extractedSetupToken || null,
      rejectedQueryToken,
      pairCode,
      cleanUrl,
      shouldReplace: cleanUrl !== currentUrl,
    };
  }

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
        body: JSON.stringify({ code, role: "remote", device_name: "Web Remote" }),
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

  function authHeaders(extra) {
    return authToken ? { ...extra, Authorization: `Bearer ${authToken}` } : extra;
  }

  function setupHeaders(extra = {}) {
    const headers = authHeaders({ Accept: "application/json", ...extra });
    if (setupToken) headers["X-Velvet-Setup-Token"] = setupToken;
    return headers;
  }

  async function apiJson(path, { method = "GET", body, signal, timeoutMs = 15000, includeSetupToken = true } = {}) {
    const timeout = AbortSignal.timeout ? AbortSignal.timeout(timeoutMs) : null;
    const signals = [signal, timeout].filter(Boolean);
    const combined = signals.length > 1 && AbortSignal.any ? AbortSignal.any(signals) : signals[0];
    const extra = body !== undefined ? { "Content-Type": "application/json" } : {};
    const headers = includeSetupToken ? setupHeaders(extra) : authHeaders({ Accept: "application/json", ...extra });
    const init = { method, signal: combined, headers };
    if (body !== undefined) init.body = JSON.stringify(body);
    const response = await fetch(path, init);
    let data = null;
    const contentType = response.headers?.get?.("content-type") || "";
    if (!contentType || contentType.includes("json")) {
      try { data = await response.json(); } catch { data = null; }
    }
    if (!response.ok) {
      const detail = typeof data?.error === "string" && data.error.trim()
        ? data.error.trim()
        : typeof data?.message === "string" && data.message.trim()
          ? data.message.trim()
          : null;
      const err = new Error(detail || `HTTP ${response.status}`);
      err.status = response.status;
      err.code = typeof data?.code === "string" ? data.code : null;
      err.hint = typeof data?.hint === "string" && data.hint.trim() ? data.hint.trim() : null;
      err.detail = detail;
      throw err;
    }
    return data;
  }

  async function getJson(path, signal) {
    return apiJson(path, { signal, timeoutMs: 12000, includeSetupToken: false });
  }

  /* ---------- /ws/remote ---------- */

  let socket = null;
  let retryTimer = 0;
  let retryMs = 500;
  let everConnected = false;
  let connecting = null;
  let lastMessageAt = 0;
  let socketStartedAt = 0;
  let socketProbeTimer = 0;

  const isLive = () => socket !== null && socket.readyState === WebSocket.OPEN;
  const networkUsable = () => document.visibilityState === "visible" && navigator.onLine !== false;

  function clearSocketProbe() {
    clearTimeout(socketProbeTimer);
    socketProbeTimer = 0;
  }

  function abortPendingConnect() {
    if (!connecting) return;
    const pendingAttempt = connecting;
    connecting = null;
    pendingAttempt.abort();
  }

  function reconnect() {
    clearTimeout(retryTimer);
    retryTimer = 0;
    clearSocketProbe();
    retryMs = 500;
    abortPendingConnect();
    if (socket) {
      const previous = socket;
      socket = null;
      try { previous.close(); } catch { /* ignore stale socket close */ }
    }
    connect();
  }

  function scheduleReconnect() {
    clearTimeout(retryTimer);
    retryTimer = 0;
    if (!networkUsable()) return;
    retryTimer = setTimeout(() => {
      retryTimer = 0;
      if (networkUsable()) connect();
    }, retryMs + Math.random() * 250);
    retryMs = Math.min(retryMs * 2, 8000);
  }

  async function connect() {
    clearTimeout(retryTimer);
    retryTimer = 0;
    if (!networkUsable()) return;
    if (connecting || (socket && (socket.readyState === WebSocket.OPEN || socket.readyState === WebSocket.CONNECTING))) return;
    setLinkState(everConnected ? "reconnecting" : "connecting");

    const attempt = new AbortController();
    connecting = attempt;
    const timeout = setTimeout(() => attempt.abort(), 12000);
    let next;
    try {
      const url = new URL("/ws/remote", location.href);
      url.protocol = location.protocol === "https:" ? "wss:" : "ws:";
      if (authToken) {
        const response = await fetch("/api/v1/ws/ticket", {
          method: "POST",
          headers: authHeaders({ Accept: "application/json" }),
          signal: attempt.signal,
          redirect: "error",
        });
        if (!response.ok) throw new Error(`HTTP ${response.status}`);
        const { ticket } = await response.json();
        if (typeof ticket !== "string" || !ticket) throw new Error("Missing WebSocket ticket");
        url.searchParams.set("ticket", ticket);
      }
      if (connecting !== attempt || !networkUsable()) return;
      socketStartedAt = performance.now();
      next = new WebSocket(url);
    } catch {
      if (connecting === attempt) {
        setLinkState("reconnecting");
        scheduleReconnect();
      }
      return;
    } finally {
      clearTimeout(timeout);
      if (connecting === attempt) connecting = null;
    }
    socket = next;

    next.addEventListener("open", () => {
      if (socket !== next) return;
      everConnected = true;
      retryMs = 500;
      lastMessageAt = performance.now();
      setLinkState("live");
      if (!setupStatus && !setupUnsupported) loadSetupStatus({ silent: true });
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
    if (connecting) return;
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
      abortPendingConnect();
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
    abortPendingConnect();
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

  function samePlayback(previous, incoming) {
    if (!previous || !incoming) return previous === incoming;
    if (previous.playback_id !== incoming.playback_id) return false;
    const previousId = previous.skip_offer?.playback_id;
    const incomingId = incoming.skip_offer?.playback_id;
    return !(previousId && incomingId && previousId !== incomingId)
      && previous.media_id === incoming.media_id && previous.subtitle === incoming.subtitle;
  }

  function sameSkipOffer(previous, incoming) {
    return previous?.playback_id === incoming?.playback_id
      && previous?.offer_id === incoming?.offer_id
      && previous?.kind === incoming?.kind
      && previous?.label === incoming?.label
      && Boolean(previous?.is_undo) === Boolean(incoming?.is_undo);
  }

  function nowPlayingChanges(id, nowPlaying) {
    const previous = devices.get(id)?.nowPlaying;
    const same = samePlayback(previous, nowPlaying);
    const sameOffer = sameSkipOffer(previous?.skip_offer, nowPlaying?.skip_offer);
    const now = performance.now();
    // A late position report can make the seek bar jump. Always accept a new
    // playback or offer so a pending command cannot freeze contextual controls.
    if (pending?.deviceId === id) {
      if (now < pending.until && nowPlaying && same && sameOffer) return {};
      pending = null;
    }
    if (!same && skipState.deviceId === id) clearSkipState(false);
    return { nowPlaying: nowPlaying || null, receivedAt: now };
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

  const sendDpad = (action, repeat = false) =>
    send("dpad", repeat ? { action, repeat: true } : { action });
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
  const skipState = {
    active: false,
    deviceId: null,
    anchorSecs: 0,
    stepIdx: 0,
    timer: 0,
    holdTargetSecs: null,
  };
  const timeDom = {
    key: "", disabled: null, max: null, value: null, fill: null,
    position: null, duration: null, ends: null, skipActive: null, aria: null, endMinute: null, endMinuteText: "",
  };

  function skipDeltaSecs(stepIdx) {
    if (!stepIdx) return 0;
    const sign = stepIdx < 0 ? -1 : 1;
    const mag = Math.abs(stepIdx);
    const absDelta = mag <= SKIP_RUNGS.length
      ? SKIP_RUNGS[mag - 1]
      : Math.min((mag - SKIP_RUNGS.length + 1) * SKIP_RUNGS[SKIP_RUNGS.length - 1], 86400);
    return sign * absDelta;
  }

  function formatSkipDelta(deltaSecs) {
    if (!deltaSecs) return "0s";
    const sign = deltaSecs < 0 ? "−" : "+";
    const abs = Math.abs(deltaSecs);
    if (abs < 60) return `${sign}${abs}s`;
    if (abs < 3600) {
      const m = Math.floor(abs / 60);
      const rem = abs % 60;
      return rem === 0 ? `${sign}${m}m` : `${sign}${m}m ${rem}s`;
    }
    const h = Math.floor(abs / 3600);
    const m = Math.floor((abs % 3600) / 60);
    return m === 0 ? `${sign}${h}h` : `${sign}${h}h ${m}m`;
  }

  function clampPosition(secs, duration) {
    const nonNeg = Math.max(0, secs);
    return duration > 0 ? Math.min(nonNeg, duration) : nonNeg;
  }

  function skipPreviewPosition(device) {
    if (!device?.nowPlaying || skipState.deviceId !== device.id) return null;
    const duration = Number(device.nowPlaying.duration_secs) || 0;
    if (skipState.active) {
      return clampPosition(skipState.anchorSecs + skipDeltaSecs(skipState.stepIdx), duration);
    }
    if (skipState.holdTargetSecs !== null) {
      return clampPosition(skipState.holdTargetSecs, duration);
    }
    return null;
  }

  function clearSkipState(rerender = true) {
    const hadState = skipState.active || skipState.holdTargetSecs !== null || skipState.timer !== 0;
    clearTimeout(skipState.timer);
    skipState.active = false;
    skipState.deviceId = null;
    skipState.anchorSecs = 0;
    skipState.stepIdx = 0;
    skipState.timer = 0;
    skipState.holdTargetSecs = null;
    if (hadState && rerender) renderTimes();
  }

  function commitPendingSkip() {
    if (!skipState.active) return;
    const device = activeDevice();
    const deviceId = skipState.deviceId;
    const delta = skipDeltaSecs(skipState.stepIdx);
    const anchor = skipState.anchorSecs;
    clearSkipState(false);
    if (delta !== 0 && device?.nowPlaying && device.id === deviceId) {
      seekTo(anchor + delta);
    } else {
      renderTimes();
    }
  }

  function tapSkip(direction) {
    const device = activeDevice();
    if (!device?.nowPlaying) return false;
    const dir = direction < 0 ? -1 : 1;
    const duration = Number(device.nowPlaying.duration_secs) || 0;
    if (!skipState.active || skipState.deviceId !== device.id) {
      skipState.anchorSecs = skipPreviewPosition(device) ?? position(device);
      skipState.holdTargetSecs = null;
      skipState.active = true;
      skipState.deviceId = device.id;
      skipState.stepIdx = dir;
    } else {
      const curRaw = skipState.anchorSecs + skipDeltaSecs(skipState.stepIdx);
      const atMin = dir < 0 && skipState.stepIdx <= 0 && curRaw <= 0;
      const atMax = dir > 0 && skipState.stepIdx >= 0 && duration > 0 && curRaw >= duration;
      if (!atMin && !atMax) skipState.stepIdx += dir;
    }
    clearTimeout(skipState.timer);
    skipState.timer = setTimeout(commitPendingSkip, SKIP_COMMIT_DELAY_MS);
    renderTimes();
    return true;
  }

  function holdSkipStep(direction, stepSecs) {
    const device = activeDevice();
    if (!device?.nowPlaying) return false;
    const dir = direction < 0 ? -1 : 1;
    const duration = Number(device.nowPlaying.duration_secs) || 0;
    let basePos;
    if (skipState.active && skipState.deviceId === device.id) {
      basePos = skipPreviewPosition(device);
      clearTimeout(skipState.timer);
      skipState.timer = 0;
      skipState.active = false;
      skipState.stepIdx = 0;
    } else {
      basePos = (skipState.deviceId === device.id && skipState.holdTargetSecs !== null)
        ? skipState.holdTargetSecs
        : position(device);
    }
    const target = clampPosition(basePos + dir * Math.abs(stepSecs), duration);
    skipState.deviceId = device.id;
    skipState.holdTargetSecs = target;
    seekTo(target);
    return true;
  }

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
    const skipActive = skipState.active && skipState.deviceId === device.id;
    const skipLabel = skipActive ? formatSkipDelta(skipDeltaSecs(skipState.stepIdx)) : "";
    const previewAt = scrubbing ? null : skipPreviewPosition(device);
    const at = scrubbing ? Number(scrub.value) : (previewAt ?? position(device));
    const second = Math.max(0, Math.floor(at));
    const paused = device.nowPlaying.paused === true;
    const endAtMs = duration > 0 && !paused ? Date.now() + (duration - at) * 1000 : 0;
    const endMinute = endAtMs ? Math.floor(endAtMs / 60000) : 0;
    const key = [second, durationSecond, paused, endMinute, scrubbing, skipLabel].join("|");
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
    const baseEnds = endMinute ? `Ends at ${endsMinute}` : paused ? "Paused" : "";
    const ends = skipLabel ? (baseEnds ? `${skipLabel} · ${baseEnds}` : skipLabel) : baseEnds;
    if (timeDom.ends !== ends) {
      setText(timeEnds, ends);
      timeDom.ends = ends;
    }
    if (timeDom.skipActive !== skipActive) {
      timeEnds.dataset.skipActive = String(skipActive);
      timeDom.skipActive = skipActive;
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

  function skipSegmentFields(offer) {
    if (typeof offer?.playback_id !== "string" || !offer.playback_id
      || typeof offer.offer_id !== "string" || !offer.offer_id) return null;
    return { playback_id: offer.playback_id, offer_id: offer.offer_id };
  }

  function renderContextualAction(playing) {
    const offer = playing?.skip_offer;
    const skipLabel = skipSegmentFields(offer) && typeof offer.label === "string" ? offer.label.trim() : "";
    const nextEp = typeof playing?.next_episode === "string" ? playing.next_episode.trim() : "";
    skipSegmentButton.hidden = !skipLabel;
    setText(skipSegmentLabel, skipLabel);
    setAttr(skipSegmentIcon, "href", offer?.is_undo ? "#i-rewind-segment" : "#i-skip-segment");
    nextEpisodeButton.hidden = Boolean(skipLabel) || !nextEp;
    setText(nextEpisodeLabel, nextEp);
  }

  function renderNowPlaying() {
    const device = activeDevice();
    const playing = device?.online ? device.nowPlaying : null;
    $("now").dataset.active = String(Boolean(playing));
    $("now-live").hidden = !playing;
    $("now-idle").hidden = Boolean(playing);
    renderContextualAction(playing);

    if (!playing) {
      scrubbing = false;
      clearSkipState(false);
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
    const audioValue = $("audio-track-value");
    if (audioValue) {
      const label = (playing.audio_track || "").trim();
      setText(audioValue, label);
      audioValue.hidden = !label;
    }
    const subValue = $("subtitle-track-value");
    if (subValue) {
      const label = (playing.subtitle_track || "").trim();
      setText(subValue, label);
      subValue.hidden = !label;
    }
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

  const holds = new Set(); // cancel functions for in-progress presses

  function stopAllHolds() {
    for (const cancel of [...holds]) cancel();
  }
  window.addEventListener("blur", stopAllHolds);

  const isPrimaryPress = (event) => event.isPrimary && event.button === 0;

  scrub.addEventListener("input", () => {
    clearSkipState(false);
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
    commitPendingSkip();
    haptic();
    // Explicit play/pause is safe to repeat; a toggle is not if our state is stale.
    const paused = !device.nowPlaying.paused;
    if (sendPlayback(paused ? "pause" : "play")) optimistic(device, { paused });
  });

  /** Skip buttons: rapid taps climb 15s -> 30s -> 1m -> 3m -> 5m -> 10m -> 30m; holding scrubs steadily. */
  for (const button of document.querySelectorAll("[data-skip]")) {
    const step = Number(button.dataset.skip) || 15;
    const dir = step < 0 ? -1 : 1;
    const stepAbs = Math.abs(step);
    let timer = 0;
    const stop = () => {
      clearTimeout(timer);
      timer = 0;
      skipState.holdTargetSecs = null;
      button.classList.remove("held");
      holds.delete(stop);
    };
    button.addEventListener("pointerdown", (event) => {
      if (!isPrimaryPress(event)) return;
      stopAllHolds();
      if (!activeDevice()?.nowPlaying) return;
      haptic();
      if (!tapSkip(dir)) return;
      button.classList.add("held");
      holds.add(stop);
      const repeat = () => {
        if (!holdSkipStep(dir, stepAbs)) return stop();
        timer = setTimeout(repeat, REPEAT_EVERY_MS);
      };
      timer = setTimeout(repeat, REPEAT_DELAY_MS);
    });
    for (const type of ["pointerup", "pointercancel", "pointerleave", "lostpointercapture"]) {
      button.addEventListener(type, stop);
    }
    // detail 0 means keyboard or assistive tech; pointer presses were handled above.
    button.addEventListener("click", (event) => {
      if (event.detail === 0 && activeDevice()?.nowPlaying) {
        haptic();
        tapSkip(dir);
      }
    });
    button.addEventListener("contextmenu", (event) => event.preventDefault());
  }

  skipSegmentButton.addEventListener("click", () => {
    if (skipSegmentButton.hidden) return;
    const fields = skipSegmentFields(activeDevice()?.nowPlaying?.skip_offer);
    if (fields && send("skip_segment", fields)) {
      clearSkipState();
      haptic();
    }
  });

  for (const button of document.querySelectorAll("[data-playback]")) {
    button.addEventListener("click", () => {
      if (button.dataset.playback === "stop" || button.dataset.playback === "next_episode") {
        clearSkipState(false);
      }
      haptic();
      sendPlayback(button.dataset.playback);
    });
  }

  /* ---------- D-pad ---------- */

  /** Arrows fire on touch-down (tap) and send repeat=true while held (continuous scrub). */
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
      if (!sendDpad(action, false)) return;
      button.classList.add("held");
      holds.add(stop);
      const repeat = () => {
        if (!sendDpad(action, true)) return stop();
        timer = setTimeout(repeat, REPEAT_EVERY_MS);
      };
      timer = setTimeout(repeat, REPEAT_DELAY_MS);
    });
    for (const type of ["pointerup", "pointercancel", "pointerleave", "lostpointercapture"]) {
      button.addEventListener(type, stop);
    }
    // detail 0 means keyboard or assistive tech; pointer presses were handled above.
    button.addEventListener("click", (event) => {
      if (event.detail === 0) sendDpad(action, false);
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
    sendDpad(action, event.repeat);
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
    const total = Math.max(0, Math.floor(Number(seconds) || 0));
    if (total < 60) return `${total}s`;
    const days = Math.floor(total / 86400);
    const hours = Math.floor((total % 86400) / 3600);
    const minutes = Math.floor((total % 3600) / 60);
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
  async function copyString(value, fallbackNode = null) {
    const text = String(value ?? "");
    try {
      if (window.isSecureContext && navigator.clipboard) {
        await navigator.clipboard.writeText(text);
        return true;
      }
    } catch { /* fall through to selection-based copy */ }
    if (fallbackNode) {
      try {
        const range = document.createRange();
        range.selectNodeContents(fallbackNode);
        const selection = getSelection();
        selection.removeAllRanges();
        selection.addRange(range);
        const copied = document.execCommand("copy");
        if (copied) selection.removeAllRanges();
        if (copied) return true;
      } catch { /* fall through to temporary textarea */ }
    }
    try {
      const host = document.querySelector("dialog[open]") || document.body;
      const previousFocus = document.activeElement;
      const area = element("textarea");
      area.value = text;
      area.setAttribute("readonly", "");
      area.style.cssText = "position:fixed;left:-9999px;top:0;opacity:0;";
      host.append(area);
      area.select();
      area.setSelectionRange(0, text.length);
      const copied = document.execCommand("copy");
      area.remove();
      if (previousFocus instanceof HTMLElement && previousFocus.isConnected) {
        previousFocus.focus({ preventScroll: true });
      }
      return copied;
    } catch {
      return false;
    }
  }

  async function copyText(node) {
    return copyString(node.dataset.raw || node.textContent, node);
  }

  for (const button of document.querySelectorAll("[data-copy]")) {
    button.addEventListener("click", async () => {
      haptic();
      toast((await copyText($(button.dataset.copy))) ? "Copied" : "Selected. Use your phone’s copy action.");
    });
  }

  /* ---------- Setup Wizard & Live Diagnostics ---------- */

  const SLOT_META = {
    tmdb: {
      desc: "Artwork, synopses, episodes, and search.",
      tag: "Essential",
      primary: true,
      placeholder: "Paste TMDb API key or read token",
      linkLabel: "Get TMDb key",
    },
    realdebrid: {
      desc: "Instant cached 4K streams via one-tap device login.",
      tag: "Recommended",
      primary: true,
      placeholder: "Paste Real-Debrid API token",
      linkLabel: "API token page",
    },
    premiumize: {
      desc: "Cloud debrid cache and high-speed streams.",
      placeholder: "Paste Premiumize API key",
      linkLabel: "Get API key",
    },
    torbox: {
      desc: "Cached torrent and usenet debrid streaming.",
      placeholder: "Paste TorBox API key",
      linkLabel: "Get API key",
    },
    alldebrid: {
      desc: "Multi-host cached debrid streaming.",
      placeholder: "Paste AllDebrid API key",
      linkLabel: "Get API key",
    },
    trakt: {
      desc: "Sync watch history, lists, and progress.",
      placeholder: "Paste Trakt access token",
      linkLabel: "Trakt applications",
    },
    mdblist: {
      desc: "Curated movie & show lists and ratings.",
      placeholder: "Paste MDBList API key",
      linkLabel: "Get API key",
    },
  };

  const AUDIO_PROFILES = [
    { value: "optical_spdif", label: "Optical SPDIF" },
    { value: "hdmi_earc", label: "HDMI eARC" },
    { value: "stereo_pcm", label: "Stereo PCM" },
  ];

  const setupSheet = $("setup-sheet");
  const slotUiState = new Map();
  const slotCardNodes = new Map();
  const deviceAudioBusy = new Set();
  const deviceAudioFeedback = new Map();

  let setupStatus = null;
  let setupUnsupported = false;
  let setupBannerDismissed = readSession("velvet.setup_banner_dismissed") === "1";
  let setupTokenPromptReason = null;
  let setupStatusReqId = 0;
  let activeSetupTab = "setup";
  let optionalCatalogOpen = false;

  let diagnosticsData = null;
  let diagnosticsProbed = false;
  let diagnosticsReqId = 0;
  let diagnosticsProbing = false;

  /* Stream sources: custom Stremio addons. Their URLs embed debrid keys, so the only copy a URL
   * ever has on this page is the password input the viewer typed it into. */
  const ADDON_LIMIT_FALLBACK = 16;
  const ADDON_NAME_MAX = 64;
  const addonUiState = new Map();
  const addonCardNodes = new Map();
  const addonCardSignatures = new WeakMap();
  const addonForm = { open: false, busy: null, feedback: null, gen: 0 };
  let addonDom = null;
  let addonsData = null;
  let addonsUnsupported = false;
  let addonsLocked = null;
  let addonsError = null;
  let addonsReqId = 0;

  function getSlotUi(slotName) {
    let state = slotUiState.get(slotName);
    if (!state) {
      state = {
        expanded: false,
        editing: false,
        manualMode: false,
        traktCustomApp: false,
        busy: null,
        confirmRemove: false,
        verified: false,
        feedback: null,
        oauth: null,
      };
      slotUiState.set(slotName, state);
    }
    return state;
  }

  function isSetupTokenError(err) {
    if (!err) return false;
    return err.code === "SETUP_TOKEN_REQUIRED" || err.code === "SETUP_TOKEN_INVALID";
  }

  function isUnsupportedError(err) {
    return Boolean(err && (err.status === 404 || err.status === 405 || err.status === 501));
  }

  function renderInlineAlert(node, message, hint = null) {
    if (!message) {
      node.hidden = true;
      node.replaceChildren();
      return;
    }
    node.hidden = false;
    const parts = [element("p", "", message)];
    if (hint) parts.push(element("p", "inline-alert-hint", hint));
    node.replaceChildren(...parts);
  }

  function formatStatusPill(rawStatus, configured = false) {
    const key = String(rawStatus || (configured ? "ok" : "missing")).toLowerCase();
    const map = {
      ok: { label: "OK", tone: "ok" },
      healthy: { label: "Healthy", tone: "ok" },
      ready: { label: "Ready", tone: "ok" },
      configured: { label: "Configured", tone: "ok" },
      verified: { label: "Verified", tone: "ok" },
      degraded: { label: "Degraded", tone: "warn" },
      needs_setup: { label: "Needs setup", tone: "accent" },
      missing: { label: "Not set", tone: "muted" },
      unchecked: { label: "Not checked", tone: "muted" },
      invalid: { label: "Invalid", tone: "error" },
      unreachable: { label: "Unreachable", tone: "warn" },
      error: { label: "Error", tone: "error" },
    };
    return map[key] || { label: rawStatus ? String(rawStatus) : "Unknown", tone: "muted" };
  }

  function formatTimestamp(ts) {
    if (!ts) return "";
    const parsed = new Date(ts);
    if (Number.isNaN(parsed.getTime())) return String(ts);
    const diffSecs = Math.max(0, Math.floor((Date.now() - parsed.getTime()) / 1000));
    if (diffSecs < 60) return `${diffSecs}s ago`;
    if (diffSecs < 3600) return `${Math.floor(diffSecs / 60)}m ago`;
    return parsed.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  }

  function computeEssentials(status) {
    const slots = Array.isArray(status?.slots) ? status.slots : [];
    const catalogSlots = slots.filter((s) => s && s.role === "catalog");
    const debridSlots = slots.filter((s) => s && s.role === "debrid");
    const hasCatalog = catalogSlots.some((s) => s.slot === "tmdb" && s.configured === true);
    const hasDebrid = debridSlots.some(
      (s) => (s.slot === "realdebrid" || s.slot === "premiumize") && s.configured === true,
    );
    const readyCount = (hasCatalog ? 1 : 0) + (hasDebrid ? 1 : 0);
    return { slots, catalogSlots, debridSlots, hasCatalog, hasDebrid, readyCount };
  }

  function updateBrainSubtitle(info) {
    const node = $("setup-brain-meta");
    if (!info) return;
    const parts = [info.brain_name, info.lan_url].filter(Boolean);
    setText(node, parts.join(" · "));
  }

  function updateSetupCue() {
    const trigger = $("open-setup");
    const banner = $("setup-banner");
    const tabBadge = $("tab-setup-badge");
    const needsSetup = Boolean(setupStatus && setupStatus.needs_setup === true && !setupUnsupported);

    trigger.dataset.needsSetup = String(needsSetup);
    trigger.setAttribute("aria-label", needsSetup ? "Setup and diagnostics, setup needed" : "Setup and diagnostics");

    banner.hidden = !needsSetup || setupBannerDismissed;
    if (needsSetup) {
      const { hasCatalog, hasDebrid, readyCount } = computeEssentials(setupStatus);
      let detail = "Connect a catalog key and a debrid provider to stream.";
      if (hasCatalog && !hasDebrid) detail = "Catalog is ready. Connect Real-Debrid or another debrid provider to stream.";
      else if (!hasCatalog && hasDebrid) detail = "Debrid is ready. Add a TMDb API key to load movies and shows.";
      setText($("setup-banner-detail"), detail);
      tabBadge.hidden = false;
      tabBadge.dataset.tone = "accent";
      setText(tabBadge, `${readyCount}/2`);
    } else if (setupStatus && !setupUnsupported) {
      tabBadge.hidden = false;
      tabBadge.dataset.tone = "ok";
      setText(tabBadge, "Ready");
    } else {
      tabBadge.hidden = true;
    }
  }

  function updateTokenGate() {
    // A rejected legacy link only matters when this brain actually requires a setup token.
    if (setupTokenPromptReason?.legacyLink && setupStatus && !setupStatus.setup_token_required) {
      setupTokenPromptReason = null;
    }
    const gate = $("setup-token-gate");
    const needsToken = Boolean(setupTokenPromptReason || (setupStatus?.setup_token_required && !setupToken));
    gate.hidden = !needsToken;
    const errNode = $("setup-token-error");
    const hintNode = $("setup-token-hint");
    const clearBtn = $("setup-token-clear");
    if (clearBtn) {
      clearBtn.hidden = !(setupToken && setupStatus?.setup_token_required);
    }
    if (!needsToken) {
      errNode.hidden = true;
      setText(errNode, "");
      $("setup-token-input").removeAttribute("aria-invalid");
      return;
    }
    if (setupTokenPromptReason?.error) {
      errNode.hidden = false;
      setText(errNode, setupTokenPromptReason.error);
    } else {
      errNode.hidden = true;
      setText(errNode, "");
    }
    if (setupTokenPromptReason?.hint) {
      hintNode.replaceChildren(document.createTextNode(setupTokenPromptReason.hint));
    } else {
      hintNode.replaceChildren(
        document.createTextNode("Run "),
        element("code", "mono-inline", "velvet-brain setup-url"),
        document.createTextNode(" on your brain host to generate a setup link or token."),
      );
    }
  }

  function handleSetupAuthFailure(err) {
    if (!isSetupTokenError(err)) return false;
    if (setupToken) setSetupToken(null);
    setupTokenPromptReason = {
      error: err.detail || (err.code === "SETUP_TOKEN_INVALID"
        ? "That setup token was rejected or expired."
        : "A setup token is required to access setup and diagnostics."),
      hint: err.hint || "Run velvet-brain setup-url on your brain host.",
    };
    updateTokenGate();
    return true;
  }

  function setActiveSetupTab(tab, { load = true, focus = false } = {}) {
    const nextTab = tab === "diagnostics" ? "diagnostics" : "setup";
    activeSetupTab = nextTab;
    const setupBtn = $("tab-setup");
    const diagBtn = $("tab-diagnostics");
    const isSetup = nextTab === "setup";

    setupBtn.setAttribute("aria-selected", String(isSetup));
    setupBtn.tabIndex = isSetup ? 0 : -1;
    diagBtn.setAttribute("aria-selected", String(!isSetup));
    diagBtn.tabIndex = isSetup ? -1 : 0;

    $("panel-setup").hidden = !isSetup;
    $("panel-diagnostics").hidden = isSetup;

    if (focus) (isSetup ? setupBtn : diagBtn).focus();
    if (load) {
      if (isSetup) loadSetupStatus({ silent: false });
      else loadDiagnostics({ probe: false });
    }
  }

  function openSetupSheet(tab = "setup") {
    setActiveSetupTab(tab, { load: false, focus: false });
    openSheet(setupSheet);
    if (tab === "diagnostics") {
      loadDiagnostics({ probe: false });
      if (!setupStatus && !setupUnsupported) loadSetupStatus({ silent: true });
    } else {
      loadSetupStatus({ silent: false });
    }
    if (!$("setup-token-gate").hidden) {
      $("setup-token-input")?.focus({ preventScroll: true });
    }
  }

  /* ---------- OAuth device-code lifecycle ---------- */

  function clearOAuthTimers(oauth) {
    if (!oauth) return;
    clearTimeout(oauth.timerId);
    clearInterval(oauth.countdownId);
    oauth.timerId = 0;
    oauth.countdownId = 0;
    if (oauth.abortController) {
      try { oauth.abortController.abort(); } catch { /* ignore */ }
      oauth.abortController = null;
    }
  }

  function cancelOAuth(slotName, { rerender = true } = {}) {
    const ui = slotUiState.get(slotName);
    if (!ui?.oauth) return;
    clearOAuthTimers(ui.oauth);
    ui.oauth = null;
    if (rerender) rerenderSingleSlot(slotName);
  }

  function cancelAllOAuth() {
    for (const [slotName, ui] of slotUiState) {
      if (ui.oauth) {
        clearOAuthTimers(ui.oauth);
        ui.oauth = null;
      }
      ui.confirmRemove = false;
    }
  }

  function clearAllSetupPasswords() {
    for (const input of setupSheet.querySelectorAll('input[type="password"]')) {
      input.value = "";
      input.removeAttribute("aria-invalid");
    }
    // The addon form can be detached from the sheet (section hidden), so scrub it explicitly.
    clearAddonFormInputs();
  }

  function updateOAuthCountdownText(slotName) {
    const ui = slotUiState.get(slotName);
    const oauth = ui?.oauth;
    if (!oauth || oauth.status !== "pending") return;
    const liveNode = $(`oauth-live-${slotName}`);
    const remaining = Math.max(0, Math.ceil((oauth.expiresAt - Date.now()) / 1000));
    if (remaining <= 0) {
      clearOAuthTimers(oauth);
      oauth.status = "expired";
      oauth.message = "Device code expired. Start a new code to continue.";
      rerenderSingleSlot(slotName);
      return;
    }
    if (liveNode) {
      setText(liveNode, `Waiting for approval · ${clock(remaining)} left`);
    }
  }

  async function startOAuthFlow(slot, extraBody = {}) {
    const ui = getSlotUi(slot.slot);
    cancelOAuth(slot.slot, { rerender: false });
    ui.busy = "starting";
    ui.feedback = null;
    ui.confirmRemove = false;
    rerenderSingleSlot(slot.slot);

    try {
      const payload = await apiJson(`/api/v1/setup/auth/${encodeURIComponent(slot.slot)}/start`, {
        method: "POST",
        body: extraBody,
        timeoutMs: 20000,
      });
      if (!setupSheet.open) {
        ui.busy = null;
        return;
      }
      const expiresSecs = Math.max(30, Number(payload?.expires_in_secs) || 600);
      const intervalSecs = Math.max(2, Number(payload?.interval_secs) || 5);
      const oauth = {
        sessionId: payload.session_id,
        provider: payload.provider || slot.slot,
        verificationUrl: payload.verification_url || "",
        userCode: payload.user_code || "",
        expiresAt: Date.now() + expiresSecs * 1000,
        intervalSecs,
        status: "pending",
        message: null,
        hint: null,
        failures: 0,
        timerId: 0,
        countdownId: 0,
        abortController: new AbortController(),
      };
      ui.oauth = oauth;
      ui.manualMode = false;
      ui.busy = null;
      rerenderSingleSlot(slot.slot);

      oauth.countdownId = setInterval(() => updateOAuthCountdownText(slot.slot), 1000);
      const schedulePoll = () => {
        if (ui.oauth !== oauth || oauth.status !== "pending" || !setupSheet.open) return;
        oauth.timerId = setTimeout(runPoll, oauth.intervalSecs * 1000);
      };

      const runPoll = async () => {
        if (ui.oauth !== oauth || oauth.status !== "pending" || !setupSheet.open) return;
        if (Date.now() >= oauth.expiresAt) {
          clearOAuthTimers(oauth);
          oauth.status = "expired";
          oauth.message = "Device code expired. Start a new code to continue.";
          rerenderSingleSlot(slot.slot);
          return;
        }
        try {
          const result = await apiJson(`/api/v1/setup/auth/${encodeURIComponent(slot.slot)}/poll`, {
            method: "POST",
            body: { session_id: oauth.sessionId },
            signal: oauth.abortController?.signal,
            timeoutMs: 15000,
          });
          if (ui.oauth !== oauth || !setupSheet.open) return;
          oauth.failures = 0;
          const status = String(result?.status || "pending").toLowerCase();
          if (status === "authorized") {
            clearOAuthTimers(oauth);
            ui.oauth = null;
            ui.editing = false;
            ui.expanded = false;
            ui.verified = true;
            slot.configured = true;
            ui.feedback = { state: "ok", message: result?.message || `Connected to ${slot.label}` };
            haptic(14);
            toast(result?.message || `Connected to ${slot.label}`);
            rerenderSingleSlot(slot.slot);
            loadSetupStatus({ silent: true });
            return;
          }
          if (status === "expired") {
            clearOAuthTimers(oauth);
            oauth.status = "expired";
            oauth.message = result?.message || "Device code expired. Start a new code to continue.";
            rerenderSingleSlot(slot.slot);
            return;
          }
          if (status === "denied" || status === "error") {
            clearOAuthTimers(oauth);
            oauth.status = "error";
            oauth.message = result?.message || (status === "denied"
              ? `${slot.label} sign-in was declined.`
              : `${slot.label} sign-in failed.`);
            oauth.hint = result?.hint || null;
            rerenderSingleSlot(slot.slot);
            return;
          }
          if (Number.isFinite(result?.retry_after_secs) && result.retry_after_secs > 0) {
            oauth.intervalSecs = Math.max(oauth.intervalSecs, result.retry_after_secs);
          }
          schedulePoll();
        } catch (err) {
          if (err?.name === "AbortError" || ui.oauth !== oauth || !setupSheet.open) return;
          if (handleSetupAuthFailure(err)) {
            clearOAuthTimers(oauth);
            ui.oauth = null;
            rerenderSingleSlot(slot.slot);
            return;
          }
          oauth.failures += 1;
          if ((err.status && err.status >= 400 && err.status < 500) || oauth.failures >= 4) {
            clearOAuthTimers(oauth);
            oauth.status = "error";
            oauth.message = err.detail || err.message || "Authorization polling failed.";
            oauth.hint = err.hint || null;
            rerenderSingleSlot(slot.slot);
            return;
          }
          schedulePoll();
        }
      };

      schedulePoll();
    } catch (err) {
      ui.busy = null;
      if (!handleSetupAuthFailure(err)) {
        if (slot.slot === "trakt" && /client/i.test(`${err.detail || ""} ${err.hint || ""}`)) {
          ui.traktCustomApp = true;
        }
        ui.feedback = {
          state: "error",
          message: err.detail || err.message || `Could not start ${slot.label} login.`,
          hint: err.hint || null,
        };
      }
      rerenderSingleSlot(slot.slot);
    }
  }

  /* ---------- Slot actions (Save & Verify, Test, Remove) ---------- */

  async function saveSlotSecret(slot, inputEl) {
    const ui = getSlotUi(slot.slot);
    const rawValue = inputEl.value.trim();
    if (!rawValue) {
      inputEl.setAttribute("aria-invalid", "true");
      ui.feedback = { state: "error", message: `Paste your ${slot.label} key first.` };
      rerenderSingleSlot(slot.slot);
      const refreshedInput = $(`secret-${slot.slot}`);
      refreshedInput?.setAttribute("aria-invalid", "true");
      refreshedInput?.focus();
      return;
    }

    inputEl.removeAttribute("aria-invalid");
    ui.busy = "saving";
    ui.feedback = null;
    ui.confirmRemove = false;
    rerenderSingleSlot(slot.slot);

    try {
      const res = await apiJson("/api/v1/setup/secrets", {
        method: "POST",
        body: { slot: slot.slot, value: rawValue, validate: true },
        timeoutMs: 25000,
      });
      // Immediately scrub the key from any DOM input so raw secrets never sit on screen.
      inputEl.value = "";
      const liveInput = $(`secret-${slot.slot}`);
      if (liveInput) liveInput.value = "";

      slot.configured = res?.configured !== false;
      ui.verified = res?.validated === true;
      ui.editing = false;
      ui.expanded = false;
      ui.manualMode = false;
      ui.busy = null;
      ui.feedback = {
        state: res?.validated === false ? "info" : "ok",
        message: res?.message || (res?.validated ? `Connected to ${slot.label}` : `${slot.label} saved`),
      };
      haptic(14);
      toast(ui.feedback.message);
      rerenderSingleSlot(slot.slot);
      loadSetupStatus({ silent: true });
    } catch (err) {
      ui.busy = null;
      if (!handleSetupAuthFailure(err)) {
        ui.feedback = {
          state: "error",
          message: err.detail || err.message || `Could not save ${slot.label} key.`,
          hint: err.hint || null,
        };
      }
      rerenderSingleSlot(slot.slot);
      const liveInput = $(`secret-${slot.slot}`);
      if (liveInput && !isSetupTokenError(err)) {
        liveInput.setAttribute("aria-invalid", "true");
        liveInput.focus();
      }
    }
  }

  async function validateSlot(slot) {
    const ui = getSlotUi(slot.slot);
    ui.busy = "validating";
    ui.confirmRemove = false;
    ui.feedback = null;
    rerenderSingleSlot(slot.slot);

    try {
      const res = await apiJson("/api/v1/setup/validate", {
        method: "POST",
        body: { slot: slot.slot },
        timeoutMs: 25000,
      });
      ui.busy = null;
      if (res?.valid === true) {
        ui.verified = true;
        ui.feedback = { state: "ok", message: res.message || `Connected to ${slot.label}` };
        haptic(12);
        toast(ui.feedback.message);
      } else {
        ui.verified = false;
        ui.feedback = {
          state: "error",
          message: res?.message || `${slot.label} verification failed.`,
          hint: res?.hint || null,
        };
        haptic(18);
      }
      rerenderSingleSlot(slot.slot);
    } catch (err) {
      ui.busy = null;
      if (!handleSetupAuthFailure(err)) {
        ui.verified = false;
        ui.feedback = {
          state: "error",
          message: err.detail || err.message || `Could not verify ${slot.label}.`,
          hint: err.hint || null,
        };
      }
      rerenderSingleSlot(slot.slot);
    }
  }

  async function clearSlotSecret(slot) {
    const ui = getSlotUi(slot.slot);
    cancelOAuth(slot.slot, { rerender: false });
    ui.busy = "removing";
    ui.confirmRemove = false;
    ui.feedback = null;
    rerenderSingleSlot(slot.slot);

    try {
      const res = await apiJson("/api/v1/setup/secrets", {
        method: "POST",
        body: { slot: slot.slot, clear: true },
        timeoutMs: 15000,
      });
      slot.configured = false;
      ui.verified = false;
      ui.editing = false;
      ui.expanded = false;
      ui.manualMode = false;
      ui.busy = null;
      ui.feedback = { state: "info", message: res?.message || `${slot.label} removed.` };
      haptic(10);
      toast(`${slot.label} removed`);
      rerenderSingleSlot(slot.slot);
      loadSetupStatus({ silent: true });
    } catch (err) {
      ui.busy = null;
      if (!handleSetupAuthFailure(err)) {
        ui.feedback = {
          state: "error",
          message: err.detail || err.message || `Could not remove ${slot.label}.`,
          hint: err.hint || null,
        };
      }
      rerenderSingleSlot(slot.slot);
    }
  }

  /* ---------- Setup DOM rendering ---------- */

  function buildFeedbackNode(feedback, slotName) {
    if (!feedback?.message) return null;
    const box = element("div", "slot-feedback");
    box.id = `feedback-${slotName}`;
    box.dataset.state = feedback.state || "info";
    box.setAttribute("role", feedback.state === "error" ? "alert" : "status");
    box.append(element("span", "", feedback.message));
    if (feedback.hint) {
      box.append(element("span", "slot-feedback-hint", feedback.hint));
    }
    return box;
  }

  function buildApiKeyForm(slot, ui, { canCancel, cancelAction }) {
    const meta = SLOT_META[slot.slot] || {};
    const form = element("form", "secret-form");
    form.noValidate = true;

    const label = element("label", "sr-only", `${slot.label} API key`);
    label.htmlFor = `secret-${slot.slot}`;

    const input = element("input", "secret-input");
    input.id = `secret-${slot.slot}`;
    input.name = "secret";
    input.type = "password";
    input.autocomplete = "off";
    input.setAttribute("autocapitalize", "off");
    input.setAttribute("autocorrect", "off");
    input.spellcheck = false;
    input.placeholder = meta.placeholder || `Paste ${slot.label} API key`;
    if (ui.feedback?.state === "error") input.setAttribute("aria-describedby", `feedback-${slot.slot}`);

    const actions = element("div", "action-row");
    const submit = element("button", "btn-primary");
    submit.type = "submit";
    submit.disabled = Boolean(ui.busy);
    if (ui.busy === "saving") {
      submit.setAttribute("aria-busy", "true");
      submit.append(element("span", "spinner"), element("span", "", "Verifying…"));
    } else {
      submit.textContent = "Save & Verify";
    }
    actions.append(submit);

    if (canCancel) {
      const cancel = element("button", "btn-ghost", "Cancel");
      cancel.type = "button";
      cancel.disabled = Boolean(ui.busy);
      cancel.addEventListener("click", () => {
        haptic(6);
        input.value = "";
        cancelAction();
      });
      actions.append(cancel);
    }

    form.append(label, input, actions);
    form.addEventListener("submit", (event) => {
      event.preventDefault();
      haptic();
      saveSlotSecret(slot, input);
    });
    return form;
  }

  function buildOAuthPanel(slot, ui) {
    const oauth = ui.oauth;
    const box = element("div", "oauth-box");
    const linkInfo = safeExternalUrl(oauth.verificationUrl);

    box.append(
      element(
        "p",
        "oauth-steps",
        linkInfo
          ? `1. Copy this code · 2. Open ${linkInfo.display} and approve.`
          : `Enter this code on ${slot.label} to link your account.`,
      ),
    );

    const codeRow = element("div", "oauth-code-row");
    const codeNode = element("span", "oauth-code", oauth.userCode || "····");
    codeNode.id = `oauth-code-${slot.slot}`;
    codeNode.dataset.raw = oauth.userCode || "";

    const copyBtn = element("button", "btn-secondary btn-compact");
    copyBtn.type = "button";
    copyBtn.append(svgIcon("i-copy", "btn-icon"), element("span", "", "Copy"));
    copyBtn.addEventListener("click", async () => {
      haptic();
      const ok = await copyString(oauth.userCode || "", codeNode);
      toast(ok ? "Code copied" : "Selected code. Copy from your browser.");
    });
    codeRow.append(codeNode, copyBtn);
    box.append(codeRow);

    if (linkInfo) {
      const link = element("a", "btn-primary btn-full");
      link.href = linkInfo.href;
      link.target = "_blank";
      link.rel = "noopener noreferrer";
      link.append(element("span", "", `Open ${linkInfo.display}`), svgIcon("i-external", "btn-icon"));
      box.append(link);
    }

    const statusRow = element("div", "oauth-status-row");
    const live = element("span", "oauth-live");
    live.id = `oauth-live-${slot.slot}`;
    live.setAttribute("role", "status");
    live.dataset.state = oauth.status;

    if (oauth.status === "pending") {
      const remaining = Math.max(0, Math.ceil((oauth.expiresAt - Date.now()) / 1000));
      live.textContent = `Waiting for approval · ${clock(remaining)} left`;
      const cancelBtn = element("button", "text-button compact-link", "Cancel");
      cancelBtn.type = "button";
      cancelBtn.addEventListener("click", () => {
        haptic(6);
        cancelOAuth(slot.slot);
      });
      statusRow.append(live, cancelBtn);
    } else {
      live.textContent = oauth.message || "Authorization stopped.";
      statusRow.append(live);
    }
    box.append(statusRow);

    if (oauth.hint) {
      box.append(element("p", "slot-feedback-hint", oauth.hint));
    }

    if (oauth.status !== "pending") {
      const retryRow = element("div", "action-row");
      const retry = element("button", "btn-primary btn-compact", "Start new code");
      retry.type = "button";
      retry.addEventListener("click", () => {
        haptic();
        startOAuthFlow(slot, {});
      });
      const dismiss = element("button", "btn-ghost btn-compact", "Dismiss");
      dismiss.type = "button";
      dismiss.addEventListener("click", () => {
        haptic(6);
        cancelOAuth(slot.slot);
      });
      retryRow.append(retry, dismiss);
      box.append(retryRow);
    }

    return box;
  }

  function populateSlotCard(card, slot, { isPrimary }) {
    const ui = getSlotUi(slot.slot);
    const meta = SLOT_META[slot.slot] || {};
    const isOauth = slot.auth_mode === "oauth_device";

    card.dataset.slot = slot.slot;
    card.dataset.primary = String(Boolean(isPrimary));
    card.dataset.configured = String(Boolean(slot.configured));
    card.replaceChildren();

    // Header: Name + optional tag + status pill
    const head = element("div", "slot-head");
    const titleCol = element("div", "slot-title-col");
    const nameRow = element("div", "slot-name-row");
    nameRow.append(element("h4", "slot-name", slot.label || slot.slot));
    if (!slot.configured && meta.tag) {
      nameRow.append(element("span", "slot-tag", meta.tag));
    }
    titleCol.append(nameRow);
    if (meta.desc) titleCol.append(element("p", "slot-desc", meta.desc));

    const pillInfo = slot.configured
      ? formatStatusPill(ui.verified ? "verified" : "configured", true)
      : formatStatusPill("missing", false);
    const pill = element("span", "status-pill", pillInfo.label);
    pill.dataset.tone = pillInfo.tone;
    head.append(titleCol, pill);
    card.append(head);

    // Docs link (validated http/https only); hide while OAuth device login shows its own activation link.
    const docsInfo = safeExternalUrl(slot.docs_url);
    if (docsInfo && !ui.oauth && (!slot.configured || ui.editing || ui.expanded)) {
      const metaRow = element("div", "slot-meta-row");
      const docsLink = element("a", "ext-link");
      docsLink.href = docsInfo.href;
      docsLink.target = "_blank";
      docsLink.rel = "noopener noreferrer";
      docsLink.append(element("span", "", meta.linkLabel || "Get API key"), svgIcon("i-external"));
      metaRow.append(docsLink);
      card.append(metaRow);
    }

    // Body: Configured actions vs OAuth flow vs API key form vs collapsed secondary CTA
    if (slot.configured && !ui.editing && !ui.oauth) {
      const actions = element("div", "action-row");

      const testBtn = element("button", "btn-secondary btn-compact");
      testBtn.type = "button";
      testBtn.disabled = Boolean(ui.busy);
      if (ui.busy === "validating") {
        testBtn.setAttribute("aria-busy", "true");
        testBtn.append(element("span", "spinner"), element("span", "", "Testing…"));
      } else {
        testBtn.textContent = "Test";
      }
      testBtn.addEventListener("click", () => {
        haptic();
        validateSlot(slot);
      });

      const replaceBtn = element("button", "btn-ghost btn-compact", isOauth ? "Reconnect" : "Replace");
      replaceBtn.type = "button";
      replaceBtn.disabled = Boolean(ui.busy);
      replaceBtn.addEventListener("click", () => {
        haptic(6);
        ui.editing = true;
        ui.confirmRemove = false;
        ui.feedback = null;
        rerenderSingleSlot(slot.slot);
        const focusTarget = $(`secret-${slot.slot}`) || card.querySelector(".btn-primary, button");
        focusTarget?.focus();
      });

      const removeBtn = element("button", "btn-ghost danger btn-compact");
      removeBtn.type = "button";
      removeBtn.disabled = Boolean(ui.busy);
      if (ui.busy === "removing") {
        removeBtn.setAttribute("aria-busy", "true");
        removeBtn.append(element("span", "spinner"), element("span", "", "Removing…"));
      } else {
        removeBtn.textContent = "Remove";
      }
      removeBtn.addEventListener("click", () => {
        haptic(6);
        ui.confirmRemove = !ui.confirmRemove;
        rerenderSingleSlot(slot.slot);
      });

      actions.append(testBtn, replaceBtn, removeBtn);
      card.append(actions);

      if (ui.confirmRemove) {
        const confirmBar = element("div", "confirm-bar");
        confirmBar.append(element("span", "confirm-text", `Remove ${slot.label} credentials?`));
        const confirmActions = element("div", "confirm-actions");
        const keepBtn = element("button", "btn-ghost btn-compact", "Keep");
        keepBtn.type = "button";
        keepBtn.addEventListener("click", () => {
          haptic(6);
          ui.confirmRemove = false;
          rerenderSingleSlot(slot.slot);
        });
        const yesBtn = element("button", "btn-ghost danger btn-compact", "Confirm remove");
        yesBtn.type = "button";
        yesBtn.addEventListener("click", () => {
          haptic(12);
          clearSlotSecret(slot);
        });
        confirmActions.append(keepBtn, yesBtn);
        confirmBar.append(confirmActions);
        card.append(confirmBar);
      }
    } else if (ui.oauth) {
      card.append(buildOAuthPanel(slot, ui));
    } else if (isOauth) {
      // Device-code OAuth entry + optional Trakt app credentials + manual API token toggle
      let clientIdInput = null;
      let clientSecretInput = null;

      if (slot.slot === "trakt" && ui.traktCustomApp && !ui.manualMode) {
        const fields = element("div", "secret-form");
        const idGroup = element("div", "secret-field-group");
        const idLabel = element("label", "field-label", "Trakt Client ID (optional)");
        idLabel.htmlFor = "trakt-client-id";
        clientIdInput = element("input", "secret-input");
        clientIdInput.id = "trakt-client-id";
        clientIdInput.type = "text";
        clientIdInput.autocomplete = "off";
        clientIdInput.spellcheck = false;
        clientIdInput.placeholder = "Paste Trakt Client ID";
        idGroup.append(idLabel, clientIdInput);

        const secGroup = element("div", "secret-field-group");
        const secLabel = element("label", "field-label", "Trakt Client Secret (optional)");
        secLabel.htmlFor = "trakt-client-secret";
        clientSecretInput = element("input", "secret-input");
        clientSecretInput.id = "trakt-client-secret";
        clientSecretInput.type = "password";
        clientSecretInput.autocomplete = "off";
        clientSecretInput.spellcheck = false;
        clientSecretInput.placeholder = "Paste Trakt Client Secret";
        secGroup.append(secLabel, clientSecretInput);

        fields.append(idGroup, secGroup);
        card.append(fields);
      }

      if (!ui.manualMode) {
        const actions = element("div", "action-row");
        const startBtn = element("button", "btn-primary");
        startBtn.type = "button";
        startBtn.disabled = Boolean(ui.busy);
        if (ui.busy === "starting") {
          startBtn.setAttribute("aria-busy", "true");
          startBtn.append(element("span", "spinner"), element("span", "", "Starting…"));
        } else {
          startBtn.textContent = `Sign in with ${slot.label}`;
        }
        startBtn.addEventListener("click", () => {
          haptic();
          const extra = {};
          if (clientIdInput && clientIdInput.value.trim()) extra.client_id = clientIdInput.value.trim();
          if (clientSecretInput && clientSecretInput.value.trim()) {
            extra.client_secret = clientSecretInput.value.trim();
            clientSecretInput.value = "";
          }
          startOAuthFlow(slot, extra);
        });
        actions.append(startBtn);

        if (ui.editing) {
          const cancelBtn = element("button", "btn-ghost", "Cancel");
          cancelBtn.type = "button";
          cancelBtn.disabled = Boolean(ui.busy);
          cancelBtn.addEventListener("click", () => {
            haptic(6);
            ui.editing = false;
            ui.manualMode = false;
            rerenderSingleSlot(slot.slot);
          });
          actions.append(cancelBtn);
        }
        card.append(actions);

        if (slot.slot === "trakt") {
          const appToggle = element(
            "button",
            "subtle-toggle",
            ui.traktCustomApp ? "Hide custom Trakt app credentials" : "Use custom Trakt app credentials",
          );
          appToggle.type = "button";
          appToggle.addEventListener("click", () => {
            haptic(6);
            ui.traktCustomApp = !ui.traktCustomApp;
            rerenderSingleSlot(slot.slot);
          });
          card.append(appToggle);
        }

        const manualToggle = element("button", "subtle-toggle", "Or paste API token manually");
        manualToggle.type = "button";
        manualToggle.addEventListener("click", () => {
          haptic(6);
          ui.manualMode = true;
          ui.feedback = null;
          rerenderSingleSlot(slot.slot);
          $(`secret-${slot.slot}`)?.focus();
        });
        card.append(manualToggle);
      } else {
        card.append(
          buildApiKeyForm(slot, ui, {
            canCancel: true,
            cancelAction: () => {
              ui.manualMode = false;
              ui.feedback = null;
              rerenderSingleSlot(slot.slot);
            },
          }),
        );
      }
    } else if (isPrimary || ui.editing || ui.expanded) {
      card.append(
        buildApiKeyForm(slot, ui, {
          canCancel: !isPrimary || ui.editing,
          cancelAction: () => {
            ui.editing = false;
            ui.expanded = false;
            ui.feedback = null;
            rerenderSingleSlot(slot.slot);
          },
        }),
      );
    } else {
      const expandRow = element("div", "action-row");
      const addBtn = element("button", "btn-secondary btn-compact", `Add ${slot.label} key`);
      addBtn.type = "button";
      addBtn.addEventListener("click", () => {
        haptic(6);
        ui.expanded = true;
        ui.feedback = null;
        rerenderSingleSlot(slot.slot);
        $(`secret-${slot.slot}`)?.focus();
      });
      expandRow.append(addBtn);
      card.append(expandRow);
    }

    const fb = buildFeedbackNode(ui.feedback, slot.slot);
    if (fb) card.append(fb);
  }

  function rerenderSingleSlot(slotName) {
    if (!setupStatus) return;
    const slot = (setupStatus.slots || []).find((s) => s.slot === slotName);
    const entry = slotCardNodes.get(slotName);
    if (!slot || !entry) {
      renderSetupTab();
      return;
    }
    populateSlotCard(entry.card, slot, { isPrimary: entry.isPrimary });
    renderSetupProgress();
  }

  function renderSetupProgress() {
    const panel = $("setup-progress");
    if (!setupStatus || setupUnsupported) {
      panel.hidden = true;
      return;
    }
    panel.hidden = false;
    const { hasCatalog, hasDebrid, readyCount } = computeEssentials(setupStatus);
    const allReady = readyCount === 2 && setupStatus.needs_setup !== true;
    panel.dataset.ready = String(allReady);

    const title = allReady
      ? "2 of 2 essentials ready: Catalog + Debrid"
      : readyCount === 1
        ? "1 of 2 essentials ready"
        : "Add a Catalog key and at least one Debrid provider to stream";
    const detail = allReady
      ? `Everything needed to browse and stream is active on ${setupStatus.brain_name || "Velvet Brain"}.`
      : hasCatalog && !hasDebrid
        ? "Catalog metadata is connected. Add Real-Debrid or another debrid service below."
        : !hasCatalog && hasDebrid
          ? "Debrid streaming is connected. Add a TMDb key below for posters and search."
          : "Start with TMDb for metadata and Real-Debrid (or another debrid provider) for streams.";

    setText($("setup-progress-title"), title);
    setText($("setup-progress-detail"), detail);

    const pill = $("setup-progress-pill");
    const pillInfo = allReady ? formatStatusPill("ready", true) : formatStatusPill("needs_setup", false);
    pill.dataset.tone = pillInfo.tone;
    setText(pill, pillInfo.label);

    const meter = $("setup-progress-meter");
    const catSeg = meter.querySelector('[data-seg="catalog"]');
    const debSeg = meter.querySelector('[data-seg="debrid"]');
    if (catSeg) catSeg.dataset.done = String(hasCatalog);
    if (debSeg) debSeg.dataset.done = String(hasDebrid);

    const list = $("setup-essentials");
    const catChip = element("li", "essential-chip", hasCatalog ? "Catalog ready" : "Catalog needed");
    catChip.dataset.done = String(hasCatalog);
    const debChip = element("li", "essential-chip", hasDebrid ? "Debrid ready" : "Debrid needed");
    debChip.dataset.done = String(hasDebrid);
    list.replaceChildren(catChip, debChip);

    updateTokenGate();
  }

  function renderSetupTab() {
    const groups = $("setup-groups");
    renderSetupProgress();

    if (setupUnsupported) {
      $("setup-loading").hidden = true;
      renderInlineAlert($("setup-error"), null);
      groups.replaceChildren(
        element("p", "empty-note", "This Velvet Brain version does not expose the /api/v1/setup wizard yet."),
      );
      return;
    }
    if (!setupStatus) {
      groups.replaceChildren();
      return;
    }

    const { slots, catalogSlots, debridSlots } = computeEssentials(setupStatus);
    const primaryCatalog = catalogSlots.find((s) => s.slot === "tmdb") || catalogSlots[0] || null;
    const optionalCatalog = catalogSlots.filter((s) => s !== primaryCatalog);
    const primaryDebrid = debridSlots.find((s) => s.slot === "realdebrid") || debridSlots[0] || null;
    const otherDebrid = debridSlots.filter((s) => s !== primaryDebrid);
    const extraSlots = slots.filter((s) => s.role !== "catalog" && s.role !== "debrid");

    slotCardNodes.clear();
    const fragments = [];

    const makeCard = (slot, isPrimary) => {
      const card = element("article", "slot-card");
      populateSlotCard(card, slot, { isPrimary });
      slotCardNodes.set(slot.slot, { card, isPrimary });
      return card;
    };

    if (catalogSlots.length > 0) {
      const section = element("section", "setup-section");
      const head = element("div", "setup-section-head");
      head.append(
        element("h3", "setup-section-title", "Catalog & Metadata"),
        element("span", "setup-section-sub", "Movies, TV & artwork"),
      );
      section.append(head);
      if (primaryCatalog) section.append(makeCard(primaryCatalog, true));
      if (optionalCatalog.length > 0) {
        const details = element("details", "panel setup-optional");
        details.open = optionalCatalogOpen;
        details.addEventListener("toggle", () => { optionalCatalogOpen = details.open; });

        const summary = element("summary", "setup-optional-summary");
        summary.addEventListener("click", () => haptic(6));
        const left = element("span", "setup-optional-left");
        left.append(element("span", "setup-optional-title", "Optional catalog providers"));
        const configuredCount = optionalCatalog.filter((s) => s.configured).length;
        const metaText = configuredCount > 0
          ? `${configuredCount} of ${optionalCatalog.length} configured`
          : optionalCatalog.map((s) => s.label).join(", ");
        left.append(element("span", "setup-optional-meta", metaText));
        summary.append(left);

        const optList = element("div", "setup-optional-list");
        for (const slot of optionalCatalog) optList.append(makeCard(slot, false));
        details.append(summary, optList);
        section.append(details);
      }
      fragments.push(section);
    }

    if (debridSlots.length > 0) {
      const section = element("section", "setup-section");
      const head = element("div", "setup-section-head");
      head.append(
        element("h3", "setup-section-title", "Debrid Streaming"),
        element("span", "setup-section-sub", "At least one required"),
      );
      section.append(head);
      if (primaryDebrid) section.append(makeCard(primaryDebrid, true));
      for (const slot of otherDebrid) section.append(makeCard(slot, false));
      fragments.push(section);
    }

    // Stream sources keep one persistent node so a half-typed addon link survives re-renders.
    fragments.push(ensureAddonSection());
    populateAddonSection();

    if (extraSlots.length > 0) {
      const section = element("section", "setup-section");
      const head = element("div", "setup-section-head");
      head.append(element("h3", "setup-section-title", "Other Providers"));
      section.append(head);
      for (const slot of extraSlots) section.append(makeCard(slot, false));
      fragments.push(section);
    }

    groups.replaceChildren(...fragments);
  }

  async function loadSetupStatus({ silent = false } = {}) {
    const reqId = ++setupStatusReqId;
    if (!silent && !setupStatus) {
      $("setup-loading").hidden = false;
      renderInlineAlert($("setup-error"), null);
    }
    // Viewer-initiated loads (open, tab switch, unlock) refresh stream sources alongside.
    if (!silent && setupSheet.open) loadAddons();

    try {
      const data = await apiJson("/api/v1/setup/status", { timeoutMs: 12000 });
      if (reqId !== setupStatusReqId) return;
      setupUnsupported = false;
      setupStatus = data;
      for (const slot of Array.isArray(data?.slots) ? data.slots : []) {
        if (slot && !slot.configured) {
          const ui = slotUiState.get(slot.slot);
          if (ui) ui.verified = false;
        }
      }
      if (setupToken) setupTokenPromptReason = null;
      $("setup-loading").hidden = true;
      renderInlineAlert($("setup-error"), null);
      updateBrainSubtitle(data);
      updateSetupCue();
      updateTokenGate();
      if (setupSheet.open) {
        // Avoid replacing DOM if user is actively typing inside a password field.
        const activeInSetup = document.activeElement instanceof HTMLInputElement
          && $("setup-groups").contains(document.activeElement);
        if (activeInSetup) renderSetupProgress();
        else renderSetupTab();
      }
    } catch (err) {
      if (reqId !== setupStatusReqId) return;
      $("setup-loading").hidden = true;
      if (isUnsupportedError(err)) {
        setupUnsupported = true;
        setupStatus = null;
        updateSetupCue();
        if (!silent && setupSheet.open) renderSetupTab();
        return;
      }
      if (handleSetupAuthFailure(err)) {
        if (setupSheet.open) renderSetupTab();
        return;
      }
      if (!silent) {
        renderInlineAlert(
          $("setup-error"),
          err.detail || err.message || "Could not load setup status.",
          err.hint || null,
        );
      }
    }
  }

  /* ---------- Stream sources (custom Stremio addons) ---------- */

  function cleanText(value) {
    return typeof value === "string" && value.trim() ? value.trim() : null;
  }

  function plural(count, word) {
    return `${count} ${word}${count === 1 ? "" : "s"}`;
  }

  /** `scheme://host[:port]` only. Re-parsing guarantees a path, which can carry keys, never renders. */
  function addonOrigin(raw) {
    const text = cleanText(raw);
    if (!text) return null;
    try {
      const url = new URL(text);
      return url.protocol === "https:" || url.protocol === "http:" ? url.origin : null;
    } catch {
      return null;
    }
  }

  /** Keep only display-safe AddonInfo fields, so nothing else the brain sends can ever render. */
  function toAddonInfo(raw) {
    if (!raw || typeof raw !== "object") return null;
    const id = cleanText(raw.id);
    if (!id) return null;
    const privateNetwork = raw.private_network === true;
    const fromEnv = raw.from_env === true;
    return {
      id,
      name: cleanText(raw.name) || id,
      origin: addonOrigin(raw.origin),
      private_network: privateNetwork,
      from_env: fromEnv,
      managed_on_host: raw.managed_on_host === true || privateNetwork || fromEnv,
      status: (cleanText(raw.status) || "unchecked").toLowerCase(),
      problem: cleanText(raw.problem),
    };
  }

  function readAddonsResponse(data) {
    const max = Number.isInteger(data?.max_addons) && data.max_addons > 0 ? data.max_addons : ADDON_LIMIT_FALLBACK;
    return {
      builtin_scrapers: data?.builtin_scrapers !== false,
      max_addons: max,
      addons: (Array.isArray(data?.addons) ? data.addons : []).map(toAddonInfo).filter(Boolean),
    };
  }

  /** An addon that can actually scrape: not rejected and not missing its link. */
  function addonIsUsable(addon) {
    return addon.status !== "invalid" && addon.status !== "missing";
  }

  function addonAtLimit() {
    return Boolean(addonsData && addonsData.addons.length >= addonsData.max_addons);
  }

  function addonLimitMessage() {
    const max = addonsData?.max_addons || ADDON_LIMIT_FALLBACK;
    return `You’ve added ${max} addons, the most one brain can hold. Remove one to add another.`;
  }

  /** Older brains answer 404/405 for the whole route; ADDON_NOT_FOUND is a real answer. */
  function isAddonRouteMissing(err) {
    return isUnsupportedError(err) && err.code !== "ADDON_NOT_FOUND";
  }

  function getAddonUi(id) {
    let state = addonUiState.get(id);
    if (!state) {
      state = { busy: null, confirmRemove: false, feedback: null, focusAction: null };
      addonUiState.set(id, state);
    }
    return state;
  }

  /** "Sample search: 12 streams · 9 torrents · 3 debrid links" from a validate response, or null. */
  function addonSampleLine(res) {
    if (!Number.isInteger(res?.sample_streams)) return null;
    const parts = [plural(res.sample_streams, "stream")];
    if (Number.isInteger(res.sample_torrents)) parts.push(plural(res.sample_torrents, "torrent"));
    if (Number.isInteger(res.sample_links) && res.sample_links > 0) parts.push(plural(res.sample_links, "debrid link"));
    return `Sample search: ${parts.join(" · ")}`;
  }

  /** The brain's `error` + `hint` when it sent them; a calm fallback per contract code otherwise. */
  function addonErrorFeedback(err, fallback) {
    const fallbacks = {
      INVALID_ADDON: "That addon link isn’t valid.",
      ADDON_NOT_FOUND: "That addon is no longer on your brain.",
      ADDON_MANAGED_ON_HOST: "That addon is managed on the brain host.",
      ADDON_LIMIT: addonLimitMessage(),
      VALIDATION_FAILED: err?.status === 502
        ? "Couldn’t reach that addon."
        : "That link isn’t a Stremio addon with streams.",
      RATE_LIMITED: "Too many addon checks. Wait a minute, then try again.",
      ADDON_EXISTS: "Another addon was just added with that name. Try again.",
    };
    return {
      state: "error",
      message: err?.detail || fallbacks[err?.code] || fallback,
      hint: err?.hint || null,
    };
  }

  /** Viewer-initiated actions that hit a 401 reveal the token gate and put the cursor in it. */
  function requestSetupUnlock(err) {
    if (!handleSetupAuthFailure(err)) return false;
    $("setup-token-input")?.focus();
    return true;
  }

  function updateAddonLocally(id, patch) {
    const addon = addonsData?.addons.find((a) => a.id === id);
    if (addon) Object.assign(addon, patch);
  }

  function upsertAddonLocally(info) {
    if (!addonsData) return;
    const index = addonsData.addons.findIndex((a) => a.id === info.id);
    if (index >= 0) addonsData.addons[index] = info;
    else addonsData.addons.push(info);
  }

  function clearAddonFormInputs() {
    if (!addonDom) return;
    addonDom.url.value = "";
    addonDom.name.value = "";
    addonDom.url.removeAttribute("aria-invalid");
  }

  function resetAddonForm() {
    addonForm.gen += 1;
    addonForm.open = false;
    addonForm.busy = null;
    addonForm.feedback = null;
    clearAddonFormInputs();
  }

  async function loadAddons() {
    const reqId = ++addonsReqId;
    try {
      const data = await apiJson("/api/v1/setup/addons", { timeoutMs: 12000 });
      if (reqId !== addonsReqId) return;
      addonsUnsupported = false;
      addonsLocked = null;
      addonsError = null;
      addonsData = readAddonsResponse(data);
      const ids = new Set(addonsData.addons.map((a) => a.id));
      for (const id of [...addonUiState.keys()]) {
        if (!ids.has(id)) addonUiState.delete(id);
      }
    } catch (err) {
      if (reqId !== addonsReqId) return;
      if (isAddonRouteMissing(err)) {
        // Older brain without custom addons: hide the section quietly.
        addonsUnsupported = true;
        addonsData = null;
        addonsLocked = null;
        addonsError = null;
      } else if (isSetupTokenError(err)) {
        addonsData = null;
        addonsError = null;
        // A rejected session token means the viewer meant to be unlocked: show the gate now.
        // Without one, a first-run LAN brain still lets slots be set up, so stay quiet until asked.
        if (setupToken) {
          addonsLocked = null;
          handleSetupAuthFailure(err);
        } else {
          addonsLocked = err;
        }
      } else {
        addonsError = {
          message: err.detail || "Couldn’t load stream sources.",
          hint: err.hint || null,
        };
      }
    }
    renderAddonSection();
  }

  async function verifyAddon(addon) {
    const ui = getAddonUi(addon.id);
    ui.busy = "verifying";
    ui.confirmRemove = false;
    ui.feedback = null;
    rerenderAddonCard(addon.id);

    try {
      const res = await apiJson("/api/v1/setup/addons/validate", {
        method: "POST",
        body: { id: addon.id },
        timeoutMs: 25000,
      });
      ui.busy = null;
      const valid = res?.valid === true;
      const status = (cleanText(res?.status) || (valid ? "ok" : "invalid")).toLowerCase();
      const problem = cleanText(res?.problem);
      updateAddonLocally(addon.id, { status, problem: valid ? null : problem });
      const warning = cleanText(res?.warning);
      const sample = addonSampleLine(res);
      if (valid) {
        ui.feedback = warning
          ? { state: "warn", message: warning, hint: sample }
          : { state: "ok", message: `${addon.name} verified`, hint: sample };
        haptic(12);
        if (!warning) toast(`${addon.name} verified`);
      } else {
        ui.feedback = {
          state: "error",
          message: problem || `${addon.name} didn’t pass the check.`,
          hint: warning,
        };
        haptic(18);
      }
    } catch (err) {
      ui.busy = null;
      if (isAddonRouteMissing(err)) {
        addonsUnsupported = true;
        renderAddonSection();
        return;
      }
      if (!requestSetupUnlock(err)) {
        ui.feedback = addonErrorFeedback(err, `Couldn’t verify ${addon.name}.`);
        if (err.code === "VALIDATION_FAILED") {
          updateAddonLocally(addon.id, { status: err.status === 502 ? "unreachable" : "invalid" });
        }
        if (err.code === "ADDON_NOT_FOUND") loadAddons();
      }
    }
    rerenderAddonCard(addon.id);
  }

  async function removeAddon(addon) {
    const ui = getAddonUi(addon.id);
    ui.busy = "removing";
    ui.confirmRemove = false;
    ui.feedback = null;
    rerenderAddonCard(addon.id);

    try {
      const res = await apiJson("/api/v1/setup/addons", {
        method: "POST",
        body: { id: addon.id, clear: true },
        timeoutMs: 15000,
      });
      if (addonsData) addonsData.addons = addonsData.addons.filter((a) => a.id !== addon.id);
      addonUiState.delete(addon.id);
      haptic(10);
      toast(res?.persisted === false ? `${addon.name} removed until the brain restarts` : `${addon.name} removed`);
      renderAddonSection();
      // The confirm button went away with its card; keep keyboard focus inside the section.
      if (!document.activeElement || document.activeElement === document.body) addonDom?.addBtn.focus({ preventScroll: true });
      loadAddons();
    } catch (err) {
      ui.busy = null;
      if (isAddonRouteMissing(err)) {
        addonsUnsupported = true;
        renderAddonSection();
        return;
      }
      if (!requestSetupUnlock(err)) {
        ui.feedback = addonErrorFeedback(err, `Couldn’t remove ${addon.name}.`);
        if (err.code === "ADDON_NOT_FOUND" || err.code === "ADDON_MANAGED_ON_HOST") loadAddons();
      }
      rerenderAddonCard(addon.id);
    }
  }

  async function checkAddonUrl() {
    const dom = addonDom;
    const url = dom.url.value.trim();
    if (!url) {
      addonForm.feedback = { state: "error", message: "Paste the addon link first." };
      updateAddonForm({ invalidUrl: true });
      dom.url.focus();
      return;
    }

    const gen = addonForm.gen;
    addonForm.busy = "checking";
    addonForm.feedback = null;
    updateAddonForm({ invalidUrl: false });

    let invalidUrl = false;
    try {
      const res = await apiJson("/api/v1/setup/addons/validate", {
        method: "POST",
        body: { url },
        timeoutMs: 25000,
      });
      if (gen !== addonForm.gen) return;
      const manifestName = cleanText(res?.manifest_name);
      const warning = cleanText(res?.warning);
      const sample = addonSampleLine(res);
      if (res?.valid === true) {
        if (manifestName && !dom.name.value.trim()) dom.name.value = manifestName.slice(0, ADDON_NAME_MAX);
        const found = manifestName ? `Found “${manifestName}”` : "This addon link works";
        addonForm.feedback = warning
          ? { state: "warn", message: warning, hint: [found, sample].filter(Boolean).join(". ") }
          : { state: "ok", message: found, hint: sample };
        haptic(12);
      } else {
        invalidUrl = true;
        addonForm.feedback = {
          state: "error",
          message: cleanText(res?.problem) || "That link isn’t a Stremio addon with streams.",
          hint: warning,
        };
        haptic(18);
      }
    } catch (err) {
      if (gen !== addonForm.gen) return;
      if (isAddonRouteMissing(err)) {
        addonForm.busy = null;
        addonsUnsupported = true;
        renderAddonSection();
        return;
      }
      if (!requestSetupUnlock(err)) {
        addonForm.feedback = addonErrorFeedback(err, "Couldn’t check this addon.");
        invalidUrl = err.code === "INVALID_ADDON" || err.code === "VALIDATION_FAILED";
      }
    }
    addonForm.busy = null;
    updateAddonForm({ invalidUrl });
    if (invalidUrl) dom.url.focus();
  }

  async function saveAddon() {
    const dom = addonDom;
    const url = dom.url.value.trim();
    const name = dom.name.value.trim().slice(0, ADDON_NAME_MAX);
    if (!url) {
      addonForm.feedback = { state: "error", message: "Paste the addon link first." };
      updateAddonForm({ invalidUrl: true });
      dom.url.focus();
      return;
    }
    if (addonAtLimit()) {
      addonForm.feedback = { state: "error", message: addonLimitMessage() };
      updateAddonForm();
      return;
    }

    const gen = addonForm.gen;
    addonForm.busy = "saving";
    addonForm.feedback = null;
    updateAddonForm({ invalidUrl: false });

    try {
      const body = { url, validate: true };
      if (name) body.name = name;
      const res = await apiJson("/api/v1/setup/addons", { method: "POST", body, timeoutMs: 30000 });
      // The brain has the link now; scrub it from the page right away.
      clearAddonFormInputs();
      if (gen !== addonForm.gen) {
        loadAddons();
        return;
      }
      const info = toAddonInfo(res?.addon);
      const id = info?.id || cleanText(res?.id);
      const label = info?.name || name || "Addon";
      if (info) upsertAddonLocally(info);
      if (id) {
        const warning = cleanText(res?.warning);
        const notPersisted = res?.persisted === false
          ? "Saved until the brain restarts. It couldn’t be written to the brain’s secrets file."
          : null;
        getAddonUi(id).feedback = warning
          ? { state: "warn", message: warning, hint: notPersisted }
          : {
              state: "ok",
              message: res?.validated === true ? `${label} added and verified` : `${label} added`,
              hint: notPersisted,
            };
      }
      addonForm.busy = null;
      addonForm.open = false;
      addonForm.feedback = null;
      haptic(14);
      toast(`${label} added`);
      renderAddonSection();
      // The form just closed under the cursor: land on the new card instead of the page body.
      const newCard = id ? addonCardNodes.get(id) : null;
      (newCard?.querySelector("button:not(:disabled)") || dom.addBtn)?.focus();
      loadAddons();
    } catch (err) {
      if (gen !== addonForm.gen) return;
      addonForm.busy = null;
      if (isAddonRouteMissing(err)) {
        addonsUnsupported = true;
        renderAddonSection();
        return;
      }
      let invalidUrl = false;
      if (!requestSetupUnlock(err)) {
        addonForm.feedback = addonErrorFeedback(err, "Couldn’t add this addon.");
        invalidUrl = err.code === "INVALID_ADDON" || err.code === "VALIDATION_FAILED";
        if (err.code === "ADDON_LIMIT" || err.code === "ADDON_MANAGED_ON_HOST") loadAddons();
      }
      updateAddonForm({ invalidUrl });
      if (invalidUrl) dom.url.focus();
    }
  }

  function setBusyLabel(button, busy, busyText, idleText) {
    if (busy) {
      button.setAttribute("aria-busy", "true");
      button.replaceChildren(element("span", "spinner"), element("span", "", busyText));
    } else {
      button.removeAttribute("aria-busy");
      button.replaceChildren(document.createTextNode(idleText));
    }
  }

  function buildHostCommandLine(before, command, after) {
    const line = element("p", "slot-desc");
    line.append(document.createTextNode(before), element("code", "mono-inline", command), document.createTextNode(after));
    return line;
  }

  function buildAddonAddCard() {
    const card = element("article", "slot-card");

    const head = element("div", "slot-head");
    const titleCol = element("div", "slot-title-col");
    titleCol.append(
      element("h4", "slot-name", "Add a Stremio addon"),
      element("p", "slot-desc", "AIOStreams, a self-hosted Comet, MediaFusion or your own Torrentio link."),
    );
    head.append(titleCol);

    const addRow = element("div", "action-row");
    const addBtn = element("button", "btn-secondary btn-compact", "Add addon");
    addBtn.type = "button";
    addRow.append(addBtn);

    const limitNote = element("p", "slot-desc");
    limitNote.hidden = true;

    const form = element("form", "secret-form");
    form.noValidate = true;
    form.hidden = true;

    const nameGroup = element("div", "secret-field-group");
    const nameLabel = element("label", "field-label", "Name (optional)");
    nameLabel.htmlFor = "addon-name";
    const name = element("input", "secret-input");
    name.id = "addon-name";
    name.name = "addon_name";
    name.type = "text";
    name.autocomplete = "off";
    name.spellcheck = false;
    name.maxLength = ADDON_NAME_MAX;
    name.placeholder = "Uses the addon’s own name";
    nameGroup.append(nameLabel, name);

    // The link embeds debrid keys: a password field that is never autofilled, logged or stored.
    const urlGroup = element("div", "secret-field-group");
    const urlLabel = element("label", "field-label", "Addon link");
    urlLabel.htmlFor = "addon-url";
    const url = element("input", "secret-input");
    url.id = "addon-url";
    url.name = "addon_url";
    url.type = "password";
    url.autocomplete = "off";
    url.setAttribute("autocapitalize", "off");
    url.setAttribute("autocorrect", "off");
    url.spellcheck = false;
    url.inputMode = "url";
    // Opt out of password-manager save/sync prompts (the link is not a login).
    for (const attr of ["data-1p-ignore", "data-lpignore", "data-bwignore"]) url.setAttribute(attr, "true");
    url.setAttribute("data-form-type", "other");
    url.placeholder = "https://…/manifest.json";
    url.addEventListener("input", () => url.removeAttribute("aria-invalid"));
    urlGroup.append(urlLabel, url);

    const help = element("div", "addon-help");
    help.id = "addon-url-help";
    help.append(
      element(
        "p",
        "slot-desc",
        "Paste the addon’s install link (https://…/manifest.json or stremio://…). It stays on your brain and is never shown again.",
      ),
      element(
        "p",
        "slot-desc",
        "P2P/torrent mode and debrid mode both work. Debrid links play through your brain, so the addon’s key never reaches your TV.",
      ),
      buildHostCommandLine("LAN addons (http://192.168…) are added on the brain host with ", "velvet-brain addon add", "."),
    );

    const actions = element("div", "action-row");
    const save = element("button", "btn-primary", "Save & Verify");
    save.type = "submit";
    const check = element("button", "btn-secondary", "Check");
    check.type = "button";
    const cancel = element("button", "btn-ghost", "Cancel");
    cancel.type = "button";
    actions.append(save, check, cancel);

    const feedback = element("div");
    feedback.hidden = true;

    form.append(nameGroup, urlGroup, help, actions, feedback);
    card.append(head, addRow, limitNote, form);

    addBtn.addEventListener("click", () => {
      if (addonAtLimit()) return;
      haptic(6);
      addonForm.open = true;
      addonForm.feedback = null;
      updateAddonForm();
      url.focus();
    });
    check.addEventListener("click", () => {
      haptic();
      checkAddonUrl();
    });
    cancel.addEventListener("click", () => {
      haptic(6);
      resetAddonForm();
      updateAddonForm();
      addBtn.focus();
    });
    form.addEventListener("submit", (event) => {
      event.preventDefault();
      haptic();
      saveAddon();
    });

    return { card, addRow, addBtn, limitNote, form, name, url, save, check, cancel, feedback, feedbackFor: null };
  }

  function ensureAddonSection() {
    if (addonDom) return addonDom.section;
    const section = element("section", "setup-section");
    section.id = "addon-section";
    section.hidden = true;
    const head = element("div", "setup-section-head");
    head.append(
      element("h3", "setup-section-title", "Stream Sources"),
      element("span", "setup-section-sub", "Scrapers & Stremio addons"),
    );
    const alert = element("div", "inline-alert");
    alert.setAttribute("role", "alert");
    alert.hidden = true;
    const locked = element("article", "slot-card");
    locked.hidden = true;
    const builtin = element("article", "slot-card");
    builtin.hidden = true;
    const add = buildAddonAddCard();
    add.card.hidden = true;
    section.append(head, alert, locked, builtin, add.card);
    addonDom = { section, alert, locked, builtin, ...add };
    return section;
  }

  /** Update the add form in place; it is never rebuilt, so typing and focus survive. */
  function updateAddonForm({ invalidUrl = null } = {}) {
    const dom = addonDom;
    if (!dom) return;
    const atLimit = addonAtLimit();
    const busy = addonForm.busy;

    dom.addRow.hidden = addonForm.open;
    dom.addBtn.disabled = atLimit;
    dom.form.hidden = !addonForm.open;
    dom.limitNote.hidden = !atLimit;
    if (atLimit) setText(dom.limitNote, addonLimitMessage());

    dom.save.disabled = Boolean(busy) || atLimit;
    dom.check.disabled = Boolean(busy);
    dom.cancel.disabled = Boolean(busy);
    setBusyLabel(dom.save, busy === "saving", "Verifying…", "Save & Verify");
    setBusyLabel(dom.check, busy === "checking", "Checking…", "Check");

    if (invalidUrl === true) dom.url.setAttribute("aria-invalid", "true");
    else if (invalidUrl === false) dom.url.removeAttribute("aria-invalid");

    // Swap the feedback node only when the message changes, so it is announced once.
    if (dom.feedbackFor !== addonForm.feedback) {
      const next = buildFeedbackNode(addonForm.feedback, "addonform") || element("div");
      if (!addonForm.feedback) next.hidden = true;
      dom.feedback.replaceWith(next);
      dom.feedback = next;
      dom.feedbackFor = addonForm.feedback;
    }
    const describedBy = addonForm.feedback?.state === "error" ? "addon-url-help feedback-addonform" : "addon-url-help";
    setAttr(dom.url, "aria-describedby", describedBy);
  }

  function populateBuiltinCard(card) {
    const on = addonsData.builtin_scrapers;
    card.dataset.configured = String(on);

    const head = element("div", "slot-head");
    const titleCol = element("div", "slot-title-col");
    titleCol.append(
      element("h4", "slot-name", "Bundled scrapers"),
      element("p", "slot-desc", "Torrentio, Comet and Torz."),
    );
    const pill = element("span", "status-pill", on ? "On" : "Off");
    pill.dataset.tone = on ? "ok" : "muted";
    head.append(titleCol, pill);

    card.replaceChildren(
      head,
      buildHostCommandLine(
        on ? "To turn them off, run " : "To turn them back on, run ",
        `velvet-brain config set scrapers.builtin ${on ? "false" : "true"}`,
        " on the brain host, then restart the brain.",
      ),
    );
    if (!on && !addonsData.addons.some(addonIsUsable)) {
      card.append(
        buildFeedbackNode(
          { state: "warn", message: "No stream scrapers are enabled.", hint: "Add a Stremio addon below so Velvet can find streams." },
          "addonbuiltin",
        ),
      );
    }
  }

  function populateLockedCard(card) {
    const unlock = element("button", "btn-secondary btn-compact", "Unlock");
    unlock.type = "button";
    unlock.addEventListener("click", () => {
      haptic(6);
      if (addonsLocked) requestSetupUnlock(addonsLocked);
    });
    const row = element("div", "action-row");
    row.append(unlock);
    card.replaceChildren(
      element("p", "slot-desc", "Stream sources need a setup token to view or change."),
      row,
    );
  }

  /**
   * Cards rebuild on every state change; put focus back on the same action once it is enabled
   * again, unless the viewer has moved on.
   */
  function restoreAddonFocus(card, ui) {
    if (!ui.focusAction) return;
    const active = document.activeElement;
    if (active && active !== document.body && !card.contains(active)) {
      ui.focusAction = null;
      return;
    }
    const target = card.querySelector(`[data-action="${ui.focusAction}"]`);
    if (!target) {
      ui.focusAction = null;
    } else if (!target.disabled) {
      target.focus({ preventScroll: true });
      ui.focusAction = null;
    }
  }

  function populateAddonCard(card, addon) {
    const ui = getAddonUi(addon.id);
    // Background refreshes leave an unchanged card alone, so focus and screen-reader position hold.
    const signature = JSON.stringify([addon, ui.busy, ui.confirmRemove, ui.feedback]);
    if (addonCardSignatures.get(card) === signature) return;
    addonCardSignatures.set(card, signature);
    const active = document.activeElement;
    if (card.contains(active) && active.dataset.action) ui.focusAction = active.dataset.action;

    const managed = addon.managed_on_host;
    card.dataset.configured = String(addon.status === "ok");
    card.replaceChildren();

    const head = element("div", "slot-head");
    const titleCol = element("div", "slot-title-col");
    const nameRow = element("div", "slot-name-row");
    nameRow.append(element("h4", "slot-name addon-name", addon.name));
    if (addon.private_network) nameRow.append(element("span", "slot-tag", "LAN"));
    if (managed) nameRow.append(element("span", "slot-tag", "Host-managed"));
    if (addon.from_env) nameRow.append(element("span", "slot-tag", "Env"));
    titleCol.append(nameRow);
    if (addon.origin) titleCol.append(element("p", "slot-desc addon-origin", addon.origin));
    const pillInfo = formatStatusPill(addon.status);
    const pill = element("span", "status-pill", pillInfo.label);
    pill.dataset.tone = pillInfo.tone;
    head.append(titleCol, pill);
    card.append(head);

    if (addon.problem) card.append(element("p", "field-error", addon.problem));

    if (managed) {
      card.append(
        addon.from_env
          ? buildHostCommandLine("Set by ", "VELVET_ADDON_*", " on the brain host, so change or remove it there.")
          : buildHostCommandLine("Managed on the brain host. Change or remove it there with ", "velvet-brain addon", "."),
      );
    }

    const actions = element("div", "action-row");
    const verifyBtn = element("button", "btn-secondary btn-compact");
    verifyBtn.type = "button";
    verifyBtn.dataset.action = "verify";
    verifyBtn.disabled = Boolean(ui.busy);
    setBusyLabel(verifyBtn, ui.busy === "verifying", "Verifying…", "Verify");
    verifyBtn.addEventListener("click", () => {
      haptic();
      verifyAddon(addon);
    });
    actions.append(verifyBtn);

    if (!managed) {
      const removeBtn = element("button", "btn-ghost danger btn-compact");
      removeBtn.type = "button";
      removeBtn.dataset.action = "remove";
      removeBtn.disabled = Boolean(ui.busy);
      setBusyLabel(removeBtn, ui.busy === "removing", "Removing…", "Remove");
      removeBtn.addEventListener("click", () => {
        haptic(6);
        ui.confirmRemove = !ui.confirmRemove;
        rerenderAddonCard(addon.id);
      });
      actions.append(removeBtn);
    }
    card.append(actions);

    if (ui.confirmRemove && !managed) {
      const confirmBar = element("div", "confirm-bar");
      confirmBar.append(element("span", "confirm-text", `Remove ${addon.name}?`));
      const confirmActions = element("div", "confirm-actions");
      const keepBtn = element("button", "btn-ghost btn-compact", "Keep");
      keepBtn.type = "button";
      keepBtn.addEventListener("click", () => {
        haptic(6);
        ui.confirmRemove = false;
        ui.focusAction = "remove";
        rerenderAddonCard(addon.id);
      });
      const yesBtn = element("button", "btn-ghost danger btn-compact", "Confirm remove");
      yesBtn.type = "button";
      yesBtn.addEventListener("click", () => {
        haptic(12);
        removeAddon(addon);
      });
      confirmActions.append(keepBtn, yesBtn);
      confirmBar.append(confirmActions);
      card.append(confirmBar);
    }

    const fb = buildFeedbackNode(ui.feedback, `addon-${addon.id}`);
    if (fb) card.append(fb);
    restoreAddonFocus(card, ui);
  }

  function rerenderAddonCard(id) {
    const addon = addonsData?.addons.find((a) => a.id === id);
    const card = addonCardNodes.get(id);
    if (!addon || !card?.isConnected) {
      renderAddonSection();
      return;
    }
    populateAddonCard(card, addon);
  }

  /** Fill the persistent section. Header, builtin card and add form stay put; addon cards rebuild. */
  function populateAddonSection() {
    const dom = addonDom;
    if (!dom) return;
    const visible = !addonsUnsupported && Boolean(addonsData || addonsLocked || addonsError);
    dom.section.hidden = !visible;

    renderInlineAlert(dom.alert, visible ? addonsError?.message || null : null, addonsError?.hint || null);
    dom.locked.hidden = !(visible && addonsLocked);
    if (!dom.locked.hidden) populateLockedCard(dom.locked);

    const ready = visible && Boolean(addonsData);
    dom.builtin.hidden = !ready;
    dom.card.hidden = !ready;

    // Cards are keyed by addon id and only moved when out of order, so focus inside them holds.
    const wanted = new Set(ready ? addonsData.addons.map((a) => a.id) : []);
    for (const [id, card] of addonCardNodes) {
      if (!wanted.has(id)) {
        card.remove();
        addonCardNodes.delete(id);
      }
    }
    if (!ready) return;

    populateBuiltinCard(dom.builtin);
    let anchor = dom.builtin;
    for (const addon of addonsData.addons) {
      let card = addonCardNodes.get(addon.id);
      if (!card) {
        card = element("article", "slot-card addon-card");
        addonCardNodes.set(addon.id, card);
      }
      if (anchor.nextElementSibling !== card) anchor.after(card);
      populateAddonCard(card, addon);
      anchor = card;
    }
    updateAddonForm();
  }

  function renderAddonSection() {
    if (addonDom?.section.isConnected) populateAddonSection();
  }

  /* ---------- Live Diagnostics & TV Audio Tuning ---------- */

  function updateDeviceAudioSegmentInPlace(segment, selectedValue, busy) {
    for (const btn of segment.querySelectorAll('[role="radio"]')) {
      const checked = btn.dataset.audioOutput === selectedValue;
      btn.setAttribute("aria-checked", String(checked));
      btn.tabIndex = checked ? 0 : -1;
      btn.disabled = busy;
    }
    if (!segment.querySelector('[role="radio"][aria-checked="true"]')) {
      const first = segment.querySelector('[role="radio"]');
      if (first) first.tabIndex = 0;
    }
  }

  async function updateDeviceAudioProfile(device, nextAudio, segment, feedbackNode) {
    const id = device.device_id;
    const current = device.profile?.audio_output ?? device.telemetry?.audio_output ?? device.audio_output ?? null;
    if (deviceAudioBusy.has(id) || current === nextAudio) return;

    deviceAudioBusy.add(id);
    deviceAudioFeedback.delete(id);
    updateDeviceAudioSegmentInPlace(segment, nextAudio, true);
    feedbackNode.hidden = true;

    try {
      const updated = await apiJson(`/api/v1/devices/${encodeURIComponent(id)}/profile`, {
        method: "POST",
        body: { audio_output: nextAudio },
        timeoutMs: 12000,
      });
      if (updated && typeof updated === "object" && updated.audio_output) {
        device.profile = updated;
      } else {
        if (!device.profile) device.profile = {};
        device.profile.audio_output = nextAudio;
      }
      const label = AUDIO_PROFILES.find((p) => p.value === nextAudio)?.label || nextAudio;
      haptic(12);
      toast(`${device.name || "TV"} audio: ${label}`);
      deviceAudioFeedback.set(id, { state: "ok", message: `Audio profile updated to ${label}.` });
      feedbackNode.dataset.state = "ok";
      feedbackNode.hidden = false;
      feedbackNode.replaceChildren(element("span", "", `Audio profile updated to ${label}.`));
    } catch (err) {
      updateDeviceAudioSegmentInPlace(segment, current, false);
      if (!handleSetupAuthFailure(err)) {
        const msg = err.detail || err.message || "Could not update audio profile.";
        deviceAudioFeedback.set(id, { state: "error", message: msg, hint: err.hint || null });
        feedbackNode.dataset.state = "error";
        feedbackNode.hidden = false;
        feedbackNode.replaceChildren(element("span", "", msg));
        if (err.hint) feedbackNode.append(element("span", "slot-feedback-hint", err.hint));
      }
      deviceAudioBusy.delete(id);
      return;
    }

    deviceAudioBusy.delete(id);
    updateDeviceAudioSegmentInPlace(segment, nextAudio, false);
  }

  function renderDiagnostics() {
    const container = $("diag-content");
    const copyBtn = $("diag-copy");
    const tabBadge = $("tab-diag-badge");

    if (!diagnosticsData) {
      copyBtn.disabled = true;
      container.replaceChildren();
      return;
    }

    copyBtn.disabled = false;
    const d = diagnosticsData;
    const providers = Array.isArray(d.slots)
      ? d.slots
      : (Array.isArray(d.providers) ? d.providers : []);
    // Custom Stremio addons (newer brains only), reduced to display-safe AddonInfo fields.
    const diagAddons = Array.isArray(d.addons) ? d.addons.map(toAddonInfo).filter(Boolean) : null;
    const hasProviderFault = providers.some(
      (p) => p && (p.status === "invalid" || p.status === "unreachable"),
    ) || (diagAddons || []).some((a) => a.status === "invalid" || a.status === "unreachable");
    const noScrapers = d.builtin_scrapers === false && !(diagAddons || []).some(addonIsUsable);
    const derivedStatus = d.status
      || (d.needs_setup ? "needs_setup" : (hasProviderFault || noScrapers ? "degraded" : "ok"));
    const overall = formatStatusPill(
      derivedStatus === "ok" ? "healthy" : derivedStatus,
      derivedStatus === "ok",
    );
    tabBadge.hidden = false;
    tabBadge.dataset.tone = overall.tone;
    setText(tabBadge, derivedStatus === "ok" ? "OK" : overall.label);

    const cards = [];

    // 1. Brain health summary
    const summaryCard = element("section", "diag-card");
    const summaryHead = element("div", "diag-card-head");
    const titleWrap = element("div", "slot-name-row");
    titleWrap.append(element("h3", "diag-card-title", d.brain_name || "Velvet Brain"));
    if (d.version) titleWrap.append(element("span", "version-tag", `v${d.version}`));
    const overallPill = element("span", "status-pill", overall.label);
    overallPill.dataset.tone = overall.tone;
    summaryHead.append(titleWrap, overallPill);
    summaryCard.append(summaryHead);

    const facts = element("dl", "facts");
    if (Number.isFinite(d.uptime_secs)) fact(facts, "Uptime", uptime(d.uptime_secs));
    if (d.ranker) fact(facts, "Ranker", d.ranker);
    if (d.lan_url) fact(facts, "LAN", d.lan_url);
    if (d.tailscale_url) fact(facts, "Tailscale", d.tailscale_url);
    fact(facts, "Auth", d.require_auth ? "Token required" : "Open LAN");
    const plugins = Array.isArray(d.plugins) ? d.plugins : [];
    fact(facts, "Plugins", `${plugins.length} loaded`);
    summaryCard.append(facts);

    if (plugins.length > 0) {
      const pluginDetails = element("details", "panel setup-optional");
      const pluginSummary = element("summary", "setup-optional-summary");
      pluginSummary.addEventListener("click", () => haptic(6));
      const left = element("span", "setup-optional-left");
      left.append(
        element("span", "setup-optional-title", "Loaded plugins"),
        element("span", "setup-optional-meta", `${plugins.length}`),
      );
      pluginSummary.append(left);

      const pluginList = element("ul", "plugin-list");
      for (const p of plugins) {
        const li = element("li", "plugin-item");
        const nameText = p.version ? `${p.name || p.id} · v${p.version}` : (p.name || p.id || "Plugin");
        li.append(element("span", "", nameText));
        if (Array.isArray(p.roles) && p.roles.length > 0) {
          const roles = element("span", "plugin-roles");
          for (const role of p.roles) roles.append(element("span", "micro-chip", role));
          li.append(roles);
        }
        pluginList.append(li);
      }
      pluginDetails.append(pluginSummary, pluginList);
      summaryCard.append(pluginDetails);
    }
    cards.push(summaryCard);

    // 2. Suggested next steps
    const nextSteps = Array.isArray(d.next_steps) && d.next_steps.length > 0
      ? d.next_steps.filter(Boolean)
      : (() => {
          const derived = [];
          if (d.needs_setup) {
            derived.push("Add at least one catalog provider (TMDb) and one Debrid provider in Setup.");
          }
          for (const p of providers) {
            if (p && p.status === "invalid") {
              derived.push(`${p.label || p.slot} rejected its saved credential — replace or re-authorize it in Setup.`);
            } else if (p && p.status === "unreachable") {
              derived.push(`${p.label || p.slot} could not be reached during live check — retry shortly.`);
            }
          }
          for (const addon of diagAddons || []) {
            if (addon.status === "invalid") {
              derived.push(`${addon.name} was rejected — check its addon link, or remove it and add it again in Setup.`);
            } else if (addon.status === "unreachable") {
              derived.push(`${addon.name} could not be reached during live check — retry shortly.`);
            }
          }
          return derived;
        })();
    if (noScrapers && !nextSteps.some((step) => /scraper/i.test(String(step)))) {
      nextSteps.push(
        "No stream scrapers are enabled — add a Stremio addon in Setup, or turn bundled scrapers back on with velvet-brain config set scrapers.builtin true.",
      );
    }
    if (nextSteps.length > 0) {
      const stepsCard = element("section", "diag-card");
      const stepsHead = element("div", "diag-card-head");
      stepsHead.append(element("h3", "diag-card-title", "Next steps"));
      if (derivedStatus === "needs_setup" || noScrapers) {
        const jump = element("button", "text-button compact-link", "Open Setup");
        jump.type = "button";
        jump.addEventListener("click", () => {
          haptic();
          setActiveSetupTab("setup", { load: true, focus: true });
        });
        stepsHead.append(jump);
      }
      const ol = element("ol", "next-steps-list");
      for (const step of nextSteps) ol.append(element("li", "", String(step)));
      stepsCard.append(stepsHead, ol);
      cards.push(stepsCard);
    }

    // 3. Providers status
    const provCard = element("section", "diag-card");
    const provHead = element("div", "diag-card-head");
    provHead.append(
      element("h3", "diag-card-title", "Providers"),
      element("span", "diag-card-sub", diagnosticsProbed ? "Live check" : "Cached status"),
    );
    provCard.append(provHead);
    if (providers.length === 0) {
      provCard.append(element("p", "empty-note", "No providers reported by brain."));
    } else {
      const list = element("ul", "diag-list");
      for (const p of providers) {
        const li = element("li", "diag-row");
        const top = element("div", "diag-row-top");
        const nameWrap = element("span");
        nameWrap.append(element("span", "diag-row-name", p.label || p.slot));
        if (p.role) nameWrap.append(element("span", "diag-row-role", p.role));
        const info = formatStatusPill(p.status, p.configured);
        const pill = element("span", "status-pill", info.label);
        pill.dataset.tone = info.tone;
        top.append(nameWrap, pill);
        li.append(top);
        if (p.message) li.append(element("p", "diag-row-msg", p.message));
        if (p.hint) li.append(element("p", "diag-row-hint", p.hint));
        list.append(li);
      }
      provCard.append(list);
    }
    cards.push(provCard);

    // 3b. Stream sources: bundled scrapers and custom Stremio addons (newer brains only)
    if (diagAddons) {
      const srcCard = element("section", "diag-card");
      const srcHead = element("div", "diag-card-head");
      srcHead.append(
        element("h3", "diag-card-title", "Stream sources"),
        element("span", "diag-card-sub", diagnosticsProbed ? "Live check" : "Cached status"),
      );
      srcCard.append(srcHead);

      const list = element("ul", "diag-list");
      if (typeof d.builtin_scrapers === "boolean") {
        const li = element("li", "diag-row");
        const top = element("div", "diag-row-top");
        const nameWrap = element("span");
        nameWrap.append(
          element("span", "diag-row-name", "Bundled scrapers"),
          element("span", "diag-row-role", "Torrentio · Comet · Torz"),
        );
        const pill = element("span", "status-pill", d.builtin_scrapers ? "On" : "Off");
        pill.dataset.tone = d.builtin_scrapers ? "ok" : "muted";
        top.append(nameWrap, pill);
        li.append(top);
        list.append(li);
      }
      for (const addon of diagAddons) {
        const li = element("li", "diag-row");
        const top = element("div", "diag-row-top");
        const nameWrap = element("span");
        nameWrap.append(element("span", "diag-row-name addon-name", addon.name));
        const info = formatStatusPill(addon.status);
        const pill = element("span", "status-pill", info.label);
        pill.dataset.tone = info.tone;
        top.append(nameWrap, pill);
        li.append(top);
        if (addon.origin) li.append(element("p", "diag-row-msg addon-origin", addon.origin));
        if (addon.problem) li.append(element("p", "diag-row-hint", addon.problem));
        list.append(li);
      }
      if (list.childElementCount > 0) srcCard.append(list);
      if (diagAddons.length === 0) {
        srcCard.append(element("p", "empty-note", "No Stremio addons added yet. Add one in Setup."));
      }
      cards.push(srcCard);
    }

    // 4. Connected TVs & Audio Tuning
    const diagDevices = Array.isArray(d.devices) ? d.devices : [];
    const tvCard = element("section", "diag-card");
    const tvHead = element("div", "diag-card-head");
    tvHead.append(
      element("h3", "diag-card-title", "Connected TVs & Audio"),
      element("span", "diag-card-sub", `${diagDevices.length} device${diagDevices.length === 1 ? "" : "s"}`),
    );
    tvCard.append(tvHead);

    if (diagDevices.length === 0) {
      tvCard.append(element("p", "empty-note", "No TVs connected yet. Open Velvet on a TV on this network."));
    } else {
      for (const dev of diagDevices) {
        const box = element("article", "tv-diag-card");
        const head = element("div", "diag-row-top");
        head.append(element("span", "diag-row-name", dev.name || dev.device_id || "TV"));
        const onlinePill = element("span", "status-pill", dev.online ? "Online" : "Offline");
        onlinePill.dataset.tone = dev.online ? "ok" : "muted";
        head.append(onlinePill);
        box.append(head);

        const metaParts = [dev.model, dev.screen ? `Screen: ${dev.screen}` : null].filter(Boolean);
        if (metaParts.length > 0) box.append(element("p", "tv-diag-meta", metaParts.join(" · ")));

        const t = dev.telemetry || null;
        if (t) {
          const chips = element("div", "telemetry-chips");
          if (Number(t.width) > 0 && Number(t.height) > 0) {
            const res = t.width >= 3840 ? `4K (${t.width}×${t.height})` : `${t.width}×${t.height}`;
            const chip = element("span", "micro-chip", res);
            chip.dataset.tone = "accent";
            chips.append(chip);
          }
          if (t.video_codec) chips.append(element("span", "micro-chip", t.video_codec));
          if (t.audio_codec) chips.append(element("span", "micro-chip", t.audio_codec));
          if (Number.isFinite(t.dropped_frames)) {
            const dropped = element("span", "micro-chip", `${t.dropped_frames} dropped`);
            if (t.dropped_frames > 0) dropped.dataset.tone = "warn";
            chips.append(dropped);
          }
          if (chips.childElementCount > 0) box.append(chips);

          if (t.last_error) {
            const errBox = element("div", "telemetry-error");
            errBox.setAttribute("role", "status");
            errBox.append(svgIcon("i-alert"), element("span", "", `Last error: ${t.last_error}`));
            box.append(errBox);
          }
        }

        // 3-way audio profile selector
        if (dev.device_id) {
          const audioBlock = element("div", "audio-profile-block");
          const audioLabelId = `audio-label-${dev.device_id}`;
          const audioLabel = element("span", "audio-profile-label", "Audio output profile");
          audioLabel.id = audioLabelId;

          const segment = element("div", "audio-segment");
          segment.setAttribute("role", "radiogroup");
          segment.setAttribute("aria-labelledby", audioLabelId);

          const fb = element("div", "slot-feedback");
          fb.setAttribute("role", "status");
          const existingFb = deviceAudioFeedback.get(dev.device_id);
          if (existingFb) {
            fb.dataset.state = existingFb.state;
            fb.append(element("span", "", existingFb.message));
            if (existingFb.hint) fb.append(element("span", "slot-feedback-hint", existingFb.hint));
          } else {
            fb.hidden = true;
          }

          const currentAudio = dev.profile?.audio_output ?? t?.audio_output ?? dev.audio_output ?? null;
          const isBusy = deviceAudioBusy.has(dev.device_id);

          for (const opt of AUDIO_PROFILES) {
            const btn = element("button", "audio-option", opt.label);
            btn.type = "button";
            btn.setAttribute("role", "radio");
            btn.dataset.audioOutput = opt.value;
            const checked = currentAudio === opt.value;
            btn.setAttribute("aria-checked", String(checked));
            btn.tabIndex = checked ? 0 : -1;
            btn.disabled = isBusy;
            btn.addEventListener("click", () => {
              haptic();
              updateDeviceAudioProfile(dev, opt.value, segment, fb);
            });
            segment.append(btn);
          }
          if (!segment.querySelector('[role="radio"][aria-checked="true"]')) {
            const first = segment.querySelector('[role="radio"]');
            if (first) first.tabIndex = 0;
          }
          radioKeys(segment);

          audioBlock.append(audioLabel, segment, fb);
          box.append(audioBlock);
        }

        tvCard.append(box);
      }
    }
    cards.push(tvCard);

    // 5. Recent Stream Resolves
    const resolves = Array.isArray(d.recent_resolves) ? d.recent_resolves : [];
    const resCard = element("section", "diag-card");
    const resHead = element("div", "diag-card-head");
    resHead.append(
      element("h3", "diag-card-title", "Recent stream resolves"),
      element("span", "diag-card-sub", `${resolves.length}`),
    );
    resCard.append(resHead);

    if (resolves.length === 0) {
      resCard.append(element("p", "empty-note", "No recent stream resolves recorded."));
    } else {
      const list = element("ul", "diag-list");
      for (const item of resolves) {
        const li = element("li", "resolve-item");
        const head = element("div", "resolve-head");
        head.append(element("span", "resolve-title", item.title || item.media_id || "Unknown title"));
        if (Number.isFinite(item.elapsed_ms)) {
          head.append(element("span", "resolve-ms", `${Math.round(item.elapsed_ms)} ms`));
        }
        li.append(head);

        const meta = element("div", "resolve-meta");
        if (Number.isFinite(item.cached_count) || Number.isFinite(item.candidate_count)) {
          meta.append(element("span", "", `${item.cached_count ?? 0}/${item.candidate_count ?? 0} cached`));
        }
        if (Number.isFinite(item.selected_score)) {
          meta.append(element("span", "", `Score ${item.selected_score}`));
        }
        if (item.timestamp) {
          const ts = formatTimestamp(item.timestamp);
          if (ts) meta.append(element("span", "", ts));
        }
        if (meta.childElementCount > 0) li.append(meta);

        if (item.error) {
          li.append(element("p", "resolve-error", item.error));
        } else if (item.selected_title) {
          li.append(element("p", "resolve-selected", item.selected_title));
        }
        list.append(li);
      }
      resCard.append(list);
    }
    cards.push(resCard);

    container.replaceChildren(...cards);
  }

  async function loadDiagnostics({ probe = false } = {}) {
    const reqId = ++diagnosticsReqId;
    const probeBtn = $("diag-probe");
    const probeLabel = $("diag-probe-label");

    if (probe) {
      diagnosticsProbing = true;
      probeBtn.disabled = true;
      probeBtn.setAttribute("aria-busy", "true");
      setText(probeLabel, "Checking providers…");
    } else if (!diagnosticsData) {
      $("diag-loading").hidden = false;
    }
    renderInlineAlert($("diag-error"), null);

    try {
      const path = probe ? "/api/v1/diagnostics?probe=1" : "/api/v1/diagnostics";
      const data = await apiJson(path, { timeoutMs: probe ? 30000 : 12000 });
      if (reqId !== diagnosticsReqId) return;
      diagnosticsData = data;
      if (probe) diagnosticsProbed = true;
      if (setupToken) setupTokenPromptReason = null;
      $("diag-loading").hidden = true;
      updateBrainSubtitle(data);
      updateTokenGate();
      renderDiagnostics();
      if (probe) {
        haptic(12);
        toast("Live provider checks complete");
      }
    } catch (err) {
      if (reqId !== diagnosticsReqId) return;
      $("diag-loading").hidden = true;
      if (handleSetupAuthFailure(err)) return;
      if (isUnsupportedError(err)) {
        renderInlineAlert(
          $("diag-error"),
          "Live diagnostics are not available on this brain build.",
          "Basic brain details are still available in Phone Pairing.",
        );
        return;
      }
      renderInlineAlert(
        $("diag-error"),
        err.detail || err.message || "Could not load diagnostics.",
        err.hint || null,
      );
    } finally {
      if (reqId === diagnosticsReqId && probe) {
        diagnosticsProbing = false;
        probeBtn.disabled = false;
        probeBtn.removeAttribute("aria-busy");
        setText(probeLabel, "Run live provider checks");
      }
    }
  }

  /* ---------- Setup & Diagnostics event wiring ---------- */

  $("open-setup").addEventListener("click", () => {
    haptic();
    openSetupSheet("setup");
  });

  $("setup-banner-open").addEventListener("click", () => {
    haptic();
    openSetupSheet("setup");
  });

  $("setup-banner-dismiss").addEventListener("click", () => {
    haptic(6);
    setupBannerDismissed = true;
    writeSession("velvet.setup_banner_dismissed", "1");
    updateSetupCue();
  });

  const setupTabs = $("setup-tabs");
  for (const tabBtn of setupTabs.querySelectorAll('[role="tab"]')) {
    tabBtn.addEventListener("click", () => {
      haptic(6);
      setActiveSetupTab(tabBtn.dataset.tab, { load: true, focus: false });
    });
  }
  setupTabs.addEventListener("keydown", (event) => {
    const tabs = [...setupTabs.querySelectorAll('[role="tab"]')];
    const index = tabs.indexOf(document.activeElement);
    if (index < 0) return;
    let nextIndex = -1;
    if (event.key === "ArrowRight" || event.key === "ArrowDown") nextIndex = (index + 1) % tabs.length;
    else if (event.key === "ArrowLeft" || event.key === "ArrowUp") nextIndex = (index - 1 + tabs.length) % tabs.length;
    else if (event.key === "Home") nextIndex = 0;
    else if (event.key === "End") nextIndex = tabs.length - 1;
    if (nextIndex < 0) return;
    event.preventDefault();
    haptic(6);
    setActiveSetupTab(tabs[nextIndex].dataset.tab, { load: true, focus: true });
  });

  $("setup-token-form").addEventListener("submit", (event) => {
    event.preventDefault();
    haptic();
    const input = $("setup-token-input");
    const val = input.value.trim();
    if (!val) {
      input.setAttribute("aria-invalid", "true");
      const errNode = $("setup-token-error");
      errNode.hidden = false;
      setText(errNode, "Paste a setup token first.");
      input.focus();
      return;
    }
    setSetupToken(val);
    input.value = "";
    input.removeAttribute("aria-invalid");
    setupTokenPromptReason = null;
    updateTokenGate();
    toast("Setup session unlocked");
    if (activeSetupTab === "diagnostics") {
      loadDiagnostics({ probe: false });
      loadSetupStatus({ silent: true });
    } else {
      loadSetupStatus({ silent: false });
    }
  });

  $("setup-token-clear").addEventListener("click", () => {
    haptic(6);
    setSetupToken(null);
    setupTokenPromptReason = null;
    updateTokenGate();
    toast("Setup token cleared");
  });

  $("diag-probe").addEventListener("click", () => {
    if (diagnosticsProbing) return;
    haptic();
    loadDiagnostics({ probe: true });
  });

  $("diag-copy").addEventListener("click", async () => {
    if (!diagnosticsData) return;
    haptic();
    const ok = await copyString(JSON.stringify(diagnosticsData, null, 2));
    toast(ok ? "Diagnostics JSON copied" : "Could not copy diagnostics JSON.");
  });

  setupSheet.addEventListener("close", () => {
    cancelAllOAuth();
    clearAllSetupPasswords();
    resetAddonForm();
    for (const ui of addonUiState.values()) ui.confirmRemove = false;
    renderAddonSection();
    if (/^#(setup|diagnostics)(\?|$|&)/i.test(location.hash)) {
      history.replaceState(null, "", location.pathname + location.search);
    }
  });

  async function applyLocationIntent({ fromHashChange = false } = {}) {
    const intent = parseLocationIntent(location.pathname, location.search, location.hash);
    if (intent.setupToken) setSetupToken(intent.setupToken);
    if (intent.shouldReplace) {
      history.replaceState(null, "", intent.cleanUrl);
    }
    if (intent.rejectedQueryToken && !intent.setupToken && !setupToken) {
      setupTokenPromptReason = {
        legacyLink: true,
        error: "This setup link put its token in the page address, where it can end up in server logs, so Velvet ignored it.",
        hint: "Run velvet-brain setup-url on your brain host for a fresh link (it ends in #setup?token=…).",
      };
    }
    if (intent.pairCode) {
      await exchangePairCode(intent.pairCode);
      if (fromHashChange) {
        reconnect();
        loadPairing();
      }
    }
    if (intent.openSetup) {
      openSetupSheet(intent.initialTab);
    }
    return intent;
  }

  window.addEventListener("hashchange", () => {
    applyLocationIntent({ fromHashChange: true });
  });

  /* ---------- Start ---------- */

  if (typeof globalThis !== "undefined" && globalThis.__VELVET_TEST_HOOK__) {
    globalThis.__VELVET_TEST_HOOK__({
      parseLocationIntent,
      safeExternalUrl,
      clock,
      exchangePairCode,
      connect,
    });
    return;
  }

  render();
  applyLocationIntent({ fromHashChange: false }).then((intent) => {
    connect();
    if (!intent.openSetup) loadSetupStatus({ silent: true });
  });
})();
