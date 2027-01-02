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
  const THROW_MAX_CHARS = 2048; // mirrors velvet_proto::THROW_INPUT_MAX_CHARS
  const THROW_DEBOUNCE_MS = 120;
  const SHARE_PARAMS = ["throw", "url", "text", "title"];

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

  /** device_id -> { id, name, model, online, roomRev, screen, nowPlaying, receivedAt } */
  const devices = new Map();
  let preferredDeviceId = readPreference("velvet.device");
  let selectedId = preferredDeviceId;

  /** Watch here: the phone's own playback of a caught title (see "Watch here" below). */
  const watchVideo = $("watch-video");
  const watch = {
    session: null, // WatchSession from the brain once committed
    opening: null, // { title, subtitle, art } while the catch is being set up
    lane: null, // { kind: "direct" | "native" | "mse" | "handoff", src, mime }
    feeder: null,
    pendingSeek: null, // media time to seek to once metadata loads
    claimed: false,
    claiming: false,
    movedWhileClaiming: null, // owner name if playhead_moved arrived while /claim was in flight
    seq: 0,
    reportTimer: 0,
    reportChain: Promise.resolve(),
    mutQueue: [], // serialized /resume and /audio mutations for the active SID
    mutRunning: false,
    mutPlayIntent: null, // preserved across pauseVideo() during a queued mutation batch
    mutResumeTarget: null,
    startGen: 0, // monotonic generation to cancel/release superseded start attempts
    skipPauseReport: false,
    hold: "",
    holdTimer: 0,
    sleep: { step: "off", until: 0, bookmark: null, timer: 0 },
    resumeAt: null,
    timerStopped: false,
    rotate: 0,
    subId: -1,
    lastSubId: -1,
    subOffset: 0,
    subTouched: false, // the viewer chose subtitles by hand: never auto-pick over that
    subtitleClock: null, // timing of the active subtitle for the current soundtrack
    subOriginal: new Set(), // `sid|id` of subtitles the viewer wants as published
    subAuto: false, // the preferred-language pick already ran for this session (legacy Brain fallback)
    subTrack: null, // single reusable script-owned TextTrack for flicker-free windowed cues
    subState: {
      gen: 0,
      sid: "",
      subId: -1,
      url: "", // the timing on screen; `wanted` is the one being loaded
      wanted: "",
      request: "",
      offset: 0,
      progressive: false,
      cuesByKey: new Map(),
      covered: [],
      complete: false,
      inflight: false,
      backoffMs: 0,
      retryAt: 0,
    },
    audioBusy: false, // an audio switch is on its way to the brain
    hudTimer: 0, // hides the full-screen controls while the picture plays
    fsScrubbing: false,
    buffering: false,
    seekToastTimer: 0,
    lastPointerHudAt: 0,
    segments: [],
    skippedSegs: new Set(),
    sending: false,
    busy: false,
    wakeLock: null,
    scrubbing: false,
    catchPlan: null, // { key, at, failed?, preview, ... } for the truth line
    planning: null,
    shortEnd: null, // where an Event stream last stopped short, in title seconds
    pausedAt: 0, // when the phone last paused, so an idled-out event session resumes first
    audience: null, // the audience this phone inherited (`velvet.audience`), kept past 4 AM
  };

  const CATCH_REWIND_SECS = 5; // mirrors velvet-brain plans::CATCH_REWIND_SECS
  const SEND_REWIND_SECS = 5;
  const UNDO_TOAST_MS = 6000;
  const WATCH_REPORT_MS = 10000;
  const WATCH_FORWARD_SECS = 30;
  const WATCH_BEHIND_SECS = 20;
  /** Waits before each reconnect of a stream that got no further; then the feeder gives up. */
  const STREAM_RETRY_MS = [0, 500, 1500, 3000];
  /** A reconnect that buffers less than this past the old tail made no progress. */
  const STREAM_PROGRESS_SECS = 0.5;
  /** The same for an Event /resume, which starts at a keyframe and so maps its end a GOP late. */
  const EVENT_PROGRESS_SECS = 12;
  const CATCH_PLAN_RETRY_MS = 30000;
  // A catch plan probes the print the TV is playing, and its commit may probe it again.
  // A stream the brain relays from an addon answers slower than a CDN (the probe alone
  // may take 10 s), so the plan gets 20 s and the commit 35 s.
  const CATCH_PLAN_TIMEOUT_MS = 20000;
  const CATCH_COMMIT_TIMEOUT_MS = 35000;
  const WATCHED_PERCENT = 90; // mirrors the TV's WATCHED_PERCENT_TV
  const SLEEP_STEPS = ["off", 15, 30, 45, "episode"];
  const ROTATE_STEPS = [0, 90, 270];
  const FS_HUD_MS = 3500; // full-screen controls fade this long after the last touch while playing
  const MAX_VIEWERS = 8;
  const GUEST_DETAIL = "Nothing tonight is saved to history. Ends when the TV sleeps.";
  const SOLO_GUEST_DETAIL = "Nothing you watch here is saved to history. Ends when you close this tab.";
  /** Players that take a stream URL; `platforms: null` runs everywhere. */
  const PLAYERS = [
    { id: "infuse", name: "Infuse", platforms: ["ios", "macos"] },
    { id: "vlc", name: "VLC", platforms: null },
    { id: "iina", name: "IINA", platforms: ["macos"] },
  ];
  /** What this screen is, for copy ("this phone") and the players it can open. */
  const hereScreen = { platform: platformOf(), form: formFactorOf() };
  // The audience a catch handed this phone outlives the page, like the session's own.
  watch.audience = readStoredAudience();
  let audienceRendered = ""; // the audience sheet's last render key
  /**
   * Who this browser watches as while no TV is online. Nobody until someone chooses: until
   * then an offline TV's default viewer applies. Guest night and a profile with a PIN last
   * as long as the tab, then the choice underneath (`kept`) returns.
   */
  const SOLO_VIEWER_KEY = "velvet.solo_viewer";
  const solo = {
    tab: parseSoloViewer(readSession(SOLO_VIEWER_KEY)),
    kept: parseSoloViewer(readPreference(SOLO_VIEWER_KEY)),
  };
  const profiles = {
    // A reload asks for the chosen viewer's titles from the first request on.
    device: "", id: soloViewer()?.id || "household", epoch: 0, policyRev: null,
    list: null, load: 0, pending: null, supported: null, failed: false,
    missed: false, // no roster yet because reading it failed, also while trying again
    editing: null, confirm: null, busy: false, dirty: false,
    sources: null, sourcesPending: null, pinMode: null,
  };
  const radar = { items: [], home: [], coverage: "", supported: null, error: false, reading: 0, pending: null, writing: null, dirty: false };

  function parseSoloViewer(raw) {
    try {
      const { id, name, token } = JSON.parse(raw || "null") || {};
      if (typeof id !== "string" || !/^(?:household|guest|profile:.+)$/.test(id)) return null;
      return {
        id,
        name: (typeof name === "string" && name.trim()) || "This profile",
        ...(typeof token === "string" && token ? { token } : {}),
      };
    } catch {
      return null;
    }
  }

  function soloViewer() {
    return solo.tab || solo.kept;
  }

  /** `token` proves to the Brain that this tab entered the profile's PIN. */
  function keepSoloViewer(profile, token) {
    const choice = { id: profile.id, name: profile.name, ...(token ? { token } : {}) };
    if (token || profile.id === "guest") {
      solo.tab = choice;
      writeSession(SOLO_VIEWER_KEY, JSON.stringify(choice));
      return;
    }
    solo.tab = null;
    clearSession(SOLO_VIEWER_KEY);
    solo.kept = choice;
    writePreference(SOLO_VIEWER_KEY, JSON.stringify(choice));
  }

  /** The Brain no longer accepts this viewer: fall back to the choice underneath, if any. */
  function dropSoloViewer(id) {
    while (soloViewer()?.id === id) {
      if (solo.tab) {
        solo.tab = null;
        clearSession(SOLO_VIEWER_KEY);
      } else {
        solo.kept = null;
        clearPreference(SOLO_VIEWER_KEY);
      }
    }
  }

  /* ---------- Small helpers ---------- */

  function readPreference(key) {
    try { return localStorage.getItem(key); } catch { return null; }
  }

  function writePreference(key, value) {
    try { localStorage.setItem(key, value); } catch { /* private mode: not essential */ }
  }

  function clearPreference(key) {
    try { localStorage.removeItem(key); } catch { /* ignore */ }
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

  let lastTickAt = 0;
  function pulseIosHaptic(count = 1, gapMs = 65) {
    const label = $("haptic-label");
    if (!label) return;
    label.click();
    for (let i = 1; i < count; i += 1) {
      setTimeout(() => { if (!reducedMotion()) label.click(); }, i * gapMs);
    }
  }
  function haptic(ms = 8, iosPulses = 1, iosGapMs = 65) {
    if (reducedMotion()) return;
    if (typeof navigator.vibrate === "function") {
      try {
        navigator.vibrate(ms);
        return;
      } catch { /* fall through to iOS switch haptic */ }
    }
    pulseIosHaptic(iosPulses, iosGapMs);
  }
  /* Named 5-verb haptic vocabulary (Taptic Engine: Acknowledge before you finish). */
  const hapticTick = () => {
    const now = Date.now();
    if (now - lastTickAt < 40) return;
    lastTickAt = now;
    haptic(4, 1);
  };
  const hapticDetent = () => haptic(9, 1);
  const hapticThud = () => haptic(18, 2, 65);
  const hapticConfirm = () => haptic([10, 40, 16], 2, 110);
  const hapticRefuse = () => haptic([6, 34, 6], 3, 42);

  /** Crisp icon state swap (Play <-> Pause): subtle scale + blur-mask micro-transition when triggered interactively. */
  function swapIcon(useEl, href) {
    if (!useEl) return;
    const prev = useEl.getAttribute?.("href");
    if (prev === href) return;
    setAttr(useEl, "href", href);
    if (!prev || reducedMotion() || document.documentElement?.dataset?.input === "key") return;
    const svg = useEl.parentElement;
    if (!svg || typeof svg.animate !== "function") return;
    svg.getAnimations?.().forEach((a) => a.cancel());
    try {
      svg.animate(
        [
          { opacity: 0.35, transform: "scale(0.84)", filter: "blur(1.5px)" },
          { opacity: 1, transform: "scale(1)", filter: "blur(0px)" },
        ],
        { duration: 170, easing: "cubic-bezier(0.22, 1, 0.36, 1)" },
      );
    } catch { /* engines without WAAPI filter support */ }
  }

  /**
   * Two-Axis Precision Seek Ruler (Timeline Scrubber + Two-Axis Control):
   * Drag horizontally to seek; pull vertically away from the bar for Fine (1/4x) or Frame (1/16x) precision
   * with zero-jump gear re-anchoring, snap-back origin notch, and story-time haptic ticks.
   */
  function attachScrubDetents(inputEl) {
    if (!inputEl) return;
    const ruler = inputEl.parentElement?.classList?.contains?.("seek-ruler") ? inputEl.parentElement : null;
    const timeEl = ruler?.querySelector?.(".seek-ruler-time");
    const metaEl = ruler?.querySelector?.(".seek-ruler-meta");
    let activeId = null;
    let startY = 0;
    let anchorX = 0;
    let anchorVal = 0;
    let originVal = 0;
    let gear = 1; // 1 = Coarse, 4 = Fine, 16 = Frame
    let lastStoryStep = -1;
    let atOrigin = true;
    let hitEdge = false;

    const storyUnitFor = (g, max) => {
      if (g >= 16) return 1;
      if (g >= 4) return 5;
      return max >= 1800 ? 60 : 15;
    };

    const syncRuler = (val, max, g) => {
      if (!ruler) return;
      const pct = max > 0 ? Math.max(0, Math.min(100, (val / max) * 100)) : 0;
      ruler.style?.setProperty?.("--fill", `${pct}%`);
      ruler.style?.setProperty?.("--ruler-scale", g >= 16 ? "1.72" : g >= 4 ? "1.32" : "1");
      if (ruler.dataset) ruler.dataset.gear = String(g);
      if (timeEl) setText(timeEl, clock(val));
      if (metaEl) {
        const delta = Math.round(val - originVal);
        const sign = delta === 0 ? "" : delta > 0 ? "+" : "−";
        const absD = Math.abs(delta);
        const dStr = delta === 0 ? "Origin" : `${sign}${absD >= 60 ? clock(absD) : `${absD}s`}`;
        const gearName = g >= 16 ? "Frame" : g >= 4 ? "Fine" : "";
        setText(metaEl, gearName ? `${dStr} · ${gearName}` : dStr);
      }
    };

    const endPrecision = (commit) => {
      if (activeId === null) return;
      activeId = null;
      if (ruler?.dataset) {
        delete ruler.dataset.scrubbing;
        ruler.dataset.gear = "1";
      }
      ruler?.style?.setProperty?.("--ruler-scale", "1");
      if (commit && typeof Event === "function") {
        inputEl.dispatchEvent?.(new Event("change", { bubbles: true }));
      }
    };

    inputEl.addEventListener("pointerdown", (event) => {
      const max = Number(inputEl.max) || 0;
      const val = Number(inputEl.value) || 0;
      lastStoryStep = Math.floor(val / storyUnitFor(1, max));
      hapticTick();
      if (!ruler || inputEl.disabled || max <= 1 || typeof inputEl.getBoundingClientRect !== "function") return;
      const rect = inputEl.getBoundingClientRect();
      if (!rect || rect.width <= 0) return;
      if (event.button && event.button !== 0) return;
      event.preventDefault?.();
      activeId = event.pointerId ?? 1;
      try { inputEl.setPointerCapture?.(activeId); } catch { /* synthetic */ }
      originVal = val;
      startY = Number(event.clientY) || 0;
      const ratio = Math.max(0, Math.min(1, ((Number(event.clientX) || 0) - rect.left) / rect.width));
      const jumped = Math.round(ratio * max);
      anchorX = Number(event.clientX) || 0;
      anchorVal = jumped;
      gear = 1;
      atOrigin = Math.abs(jumped - originVal) <= Math.max(1, max * 0.012);
      hitEdge = false;
      ruler.style?.setProperty?.("--origin", `${Math.max(0, Math.min(100, (originVal / max) * 100))}%`);
      if (ruler.dataset) ruler.dataset.scrubbing = "true";
      inputEl.value = String(jumped);
      syncRuler(jumped, max, 1);
      if (typeof Event === "function") inputEl.dispatchEvent?.(new Event("input", { bubbles: true }));
    });

    inputEl.addEventListener("pointermove", (event) => {
      if (activeId === null || (event.pointerId !== undefined && event.pointerId !== activeId)) return;
      const max = Number(inputEl.max) || 0;
      const rect = inputEl.getBoundingClientRect?.();
      if (!rect || rect.width <= 0 || max <= 1) return;
      const cx = Number(event.clientX) || 0;
      const cy = Number(event.clientY) || 0;
      const dy = Math.abs(cy - startY);
      const nextGear = dy >= 80 ? 16 : dy >= 34 ? 4 : 1;
      if (nextGear !== gear) {
        anchorVal = Number(inputEl.value) || anchorVal;
        anchorX = cx;
        gear = nextGear;
        lastStoryStep = Math.floor(anchorVal / storyUnitFor(gear, max));
        hapticDetent();
      }
      const deltaSecs = ((cx - anchorX) / rect.width) * (max / gear);
      let nextVal = Math.round(anchorVal + deltaSecs);
      if (nextVal <= 0 || nextVal >= max) {
        nextVal = Math.max(0, Math.min(max, nextVal));
        if (!hitEdge) {
          hitEdge = true;
          hapticRefuse();
        }
      } else {
        hitEdge = false;
      }
      const snapBand = Math.max(1, Math.round((max / gear) * 0.014));
      if (Math.abs(nextVal - originVal) <= snapBand) {
        nextVal = originVal;
        if (!atOrigin) {
          atOrigin = true;
          hapticThud();
        }
      } else {
        atOrigin = false;
      }
      const unit = storyUnitFor(gear, max);
      const step = Math.floor(nextVal / unit);
      if (step !== lastStoryStep) {
        lastStoryStep = step;
        hapticTick();
      }
      inputEl.value = String(nextVal);
      syncRuler(nextVal, max, gear);
      if (typeof Event === "function") inputEl.dispatchEvent?.(new Event("input", { bubbles: true }));
    });

    inputEl.addEventListener("pointerup", (event) => {
      if (activeId === null || (event.pointerId !== undefined && event.pointerId !== activeId)) return;
      endPrecision(true);
    });
    inputEl.addEventListener("pointercancel", () => endPrecision(false));
    inputEl.addEventListener("lostpointercapture", () => endPrecision(false));

    // Keyboard / fallback native input path
    inputEl.addEventListener("input", () => {
      if (activeId !== null) return;
      const max = Number(inputEl.max) || 0;
      if (max <= 0) return;
      const val = Number(inputEl.value) || 0;
      const step = Math.floor(val / storyUnitFor(1, max));
      if (step !== lastStoryStep) {
        lastStoryStep = step;
        hapticTick();
      }
      syncRuler(val, max, 1);
    });
  }

  // iOS Safari only triggers CSS :active reliably when an ancestor has a touch listener.
  document.addEventListener("touchstart", () => {}, { passive: true });
  // Keyboard navigation never waits on transition delays (Emil invariant).
  document.addEventListener("keydown", (event) => {
    const ds = document.documentElement?.dataset;
    if (ds && !event.repeat && !event.ctrlKey && !event.metaKey && !event.altKey && ds.input !== "key") {
      ds.input = "key";
    }
  }, true);
  document.addEventListener("pointerdown", () => {
    const ds = document.documentElement?.dataset;
    if (ds?.input) delete ds.input;
  }, true);

  function swapText(el, text) {
    if (!el || el.textContent === text) return;
    el.textContent = text;
    if (reducedMotion() || document.documentElement?.dataset?.input === "key" || typeof el.animate !== "function") return;
    el.getAnimations?.().forEach((a) => a.cancel());
    try {
      el.animate([{ opacity: 0.4, filter: "blur(2px)" }, { opacity: 1, filter: "blur(0px)" }], {
        duration: 200,
        easing: "cubic-bezier(0.22, 1, 0.36, 1)",
      });
    } catch { /* older engines without WAAPI filter support */ }
  }

  // The i-check path ("m5 12.5 4.5 4.5L19 7.5") is ~19.8 user units long. One dash
  // covers it; offsetting by the dash plus a gap wider than the round cap hides it
  // whole, with no stray cap dot at the start, before the stroke draws in.
  const CHECK_DASH = "22 24";
  const CHECK_HIDDEN = 24;

  const CHECK_DRAW_MS = 280;
  const CHECK_STAGGER_MS = 30;
  // A season mark draws at most this many checks, and only rows on screen.
  const CHECK_DRAW_LIMIT = 8;

  /** Stops any check draw on this button so its current state shows at once. */
  function settleWatchedCheck(button) {
    button?.querySelector?.(".icon")?.getAnimations?.().forEach((a) => a.cancel());
  }

  /**
   * Confirms a fresh "watched": the check strokes in short-to-long while its icon
   * settles from a slight shrink. Callers draw only on the user's own mark; unmarks,
   * rollbacks and authoritative refreshes settle instead.
   */
  /** Returns whether a draw actually started. */
  function drawWatchedCheck(button, delay = 0) {
    const icon = button?.querySelector?.(".icon");
    if (!icon || typeof icon.animate !== "function") return false;
    settleWatchedCheck(button);
    if (button.dataset.watched !== "true" || document.documentElement?.dataset?.input === "key") return false;
    try {
      // Reduced motion keeps the confirmation but drops the movement: a plain fade-up.
      const frames = reducedMotion()
        ? [{ opacity: 0.35 }, { opacity: 1 }]
        : [
          { strokeDasharray: CHECK_DASH, strokeDashoffset: CHECK_HIDDEN, transform: "scale(0.86)" },
          { strokeDasharray: CHECK_DASH, strokeDashoffset: 0, transform: "scale(1)" },
        ];
      icon.animate(frames, { duration: CHECK_DRAW_MS, delay, easing: "cubic-bezier(0.22, 1, 0.36, 1)", fill: "backwards" });
      return true;
    } catch {
      return false; // engines without SVG stroke animation keep the static check
    }
  }

  /**
   * Cascades the first few freshly marked checks that are on screen, in list order.
   * Reads layout only after every row is written, and stops at the fold.
   */
  function drawVisibleChecks(checks) {
    const fold = window.innerHeight || Infinity;
    let shown = 0;
    for (const check of checks) {
      if (shown >= CHECK_DRAW_LIMIT) break;
      const rect = check.getBoundingClientRect?.();
      if (rect && rect.top >= fold) break;
      if (rect && rect.bottom <= 0) continue;
      if (drawWatchedCheck(check, shown * CHECK_STAGGER_MS)) shown += 1;
    }
  }

  let toastTimer = 0;
  let toastActionHandler = null;
  let toastDeadline = 0;
  let toastRemaining = 0;
  let toastPaused = false;
  let toastHovered = false;
  let toastGen = 0;
  let toastLayerSeq = 0;

  function armToast(ms) {
    clearTimeout(toastTimer);
    toastTimer = 0;
    toastRemaining = Math.max(0, ms);
    if (document.visibilityState === "hidden") {
      toastPaused = true;
      return;
    }
    if (toastPaused) return;
    toastDeadline = performance.now() + toastRemaining;
    toastTimer = setTimeout(hideToast, toastRemaining);
  }

  function pauseToastTimer() {
    if (toastPaused) return;
    toastPaused = true;
    if (toastTimer) {
      clearTimeout(toastTimer);
      toastTimer = 0;
      toastRemaining = Math.max(400, toastDeadline - performance.now());
    }
  }

  function resumeToastTimer() {
    if (!toastPaused || document.visibilityState === "hidden") return;
    toastPaused = false;
    const node = $("toast");
    if (node?.dataset.empty === "false" && toastRemaining > 0) armToast(toastRemaining);
  }

  /** A short status line; `action` adds one button (Undo) for the toast's lifetime. */
  function toast(message, { action = "", onAction = null, ms = 2400 } = {}) {
    const node = $("toast");
    const text = $("toast-text") || node;
    const button = $("toast-action");
    const gen = ++toastGen;
    const isOpen = Boolean(node.showPopover && node.matches?.(":popover-open"));
    const needsPromote = isOpen && sheetSeq > toastLayerSeq;
    node.getAnimations?.().forEach((a) => a.cancel());
    node.style.removeProperty("transform");
    node.style.removeProperty("opacity");
    if (isOpen && !needsPromote) {
      if (text.textContent === message && !reducedMotion() && typeof text.animate === "function") {
        text.animate([{ opacity: 0.55 }, { opacity: 1 }], { duration: 180, easing: "cubic-bezier(0.22, 1, 0.36, 1)" });
      } else {
        swapText(text, message);
      }
    } else {
      text.textContent = message;
    }
    node.dataset.empty = "false";
    toastActionHandler = action && typeof onAction === "function" ? onAction : null;
    if (button) {
      button.textContent = toastActionHandler ? action : "";
      button.hidden = !toastActionHandler;
    }
    // A popover sits in the top layer, so it stays visible above an open sheet.
    // Re-promote if a modal opened after this toast; otherwise update cleanly in place.
    if (node.showPopover) {
      if (needsPromote) {
        node.hidePopover?.();
        node.showPopover();
        toastLayerSeq = sheetSeq;
      } else if (!isOpen) {
        node.showPopover();
        toastLayerSeq = sheetSeq;
      }
    }
    const stillHovered = Boolean(toastHovered || (document.activeElement && node.contains?.(document.activeElement)));
    toastPaused = stillHovered || document.visibilityState === "hidden";
    if (gen === toastGen) armToast(ms);
  }

  function hideToast() {
    const node = $("toast");
    toastGen++;
    clearTimeout(toastTimer);
    toastTimer = 0;
    toastRemaining = 0;
    toastPaused = false;
    toastHovered = false;
    toastActionHandler = null;
    if (node.hidePopover) {
      if (node.matches?.(":popover-open")) node.hidePopover();
      node.dataset.empty = "true";
      return;
    }
    const button = $("toast-action");
    if (button) button.hidden = true;
    node.dataset.empty = "true";
    ($("toast-text") || node).textContent = "";
  }

  (() => {
    const node = $("toast");
    if (!node) return;
    node.addEventListener("pointerenter", (e) => {
      if (e.pointerType !== "mouse") return;
      toastHovered = true;
      pauseToastTimer();
    });
    node.addEventListener("pointerleave", (e) => {
      if (e.pointerType !== "mouse") return;
      toastHovered = false;
      resumeToastTimer();
    });
    node.addEventListener("focusin", pauseToastTimer);
    node.addEventListener("focusout", resumeToastTimer);
    document.addEventListener("visibilitychange", () => {
      if (document.visibilityState === "hidden") pauseToastTimer();
      else resumeToastTimer();
    });
    let drag = null;
    // A toast is swiped back the way it came: up from the top edge, down from the bottom one.
    const exitDirection = () => (parseFloat(getComputedStyle(node).getPropertyValue("--toast-exit")) < 0 ? -1 : 1);
    node.addEventListener("pointerdown", (e) => {
      if (!e.isPrimary || e.button !== 0 || e.target?.closest?.("button")) return;
      pauseToastTimer();
      drag = { id: e.pointerId, y0: e.clientY, t0: e.timeStamp, dir: exitDirection(), dy: 0 };
      node.setPointerCapture?.(e.pointerId);
    });
    node.addEventListener("pointermove", (e) => {
      if (!drag || e.pointerId !== drag.id) return;
      const out = (e.clientY - drag.y0) * drag.dir;
      drag.dy = drag.dir * (out >= 0 ? out : -8 * (1 - Math.exp(out / 40)));
      node.style.transform = `translateY(${drag.dy}px)`;
    });
    const finish = (e, cancelled) => {
      if (!drag || e.pointerId !== drag.id) return;
      const g = drag;
      drag = null;
      if (node.hasPointerCapture?.(e.pointerId)) node.releasePointerCapture(e.pointerId);
      const out = g.dy * g.dir;
      const speed = out / Math.max(1, e.timeStamp - g.t0);
      if (!cancelled && (out > 20 || speed > 0.11)) {
        const swipeGen = toastGen;
        if (!reducedMotion() && typeof node.animate === "function") {
          const anim = node.animate(
            [{ transform: `translateY(${g.dy}px)`, opacity: 1 }, { transform: `translateY(${g.dy + 24 * g.dir}px)`, opacity: 0 }],
            { duration: 160, easing: "cubic-bezier(0.22, 1, 0.36, 1)", fill: "forwards" },
          );
          anim.finished.then(() => {
            if (toastGen !== swipeGen) return;
            hideToast();
            node.style.removeProperty("transform");
            node.style.removeProperty("opacity");
            anim.cancel();
          }, () => {});
        } else {
          hideToast();
          node.style.removeProperty("transform");
        }
        return;
      }
      if (Math.abs(g.dy) > 1 && !reducedMotion() && typeof node.animate === "function") {
        const anim = node.animate(
          [{ transform: `translateY(${g.dy}px)` }, { transform: "translateY(0px)" }],
          { duration: 200, easing: "cubic-bezier(0.22, 1, 0.36, 1)" },
        );
        anim.finished.then(() => node.style.removeProperty("transform"), () => {});
      } else {
        node.style.removeProperty("transform");
      }
      resumeToastTimer();
    };
    node.addEventListener("pointerup", (e) => finish(e, false));
    node.addEventListener("pointercancel", (e) => finish(e, true));
    node.addEventListener("lostpointercapture", (e) => { if (e.target === node) finish(e, true); });
  })();

  $("toast-action")?.addEventListener("click", () => {
    const handler = toastActionHandler;
    hideToast();
    if (handler) handler();
  });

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

  const PAIR_INITIAL_NOTICE = "This Brain requires pairing.";
  const PAIR_AUTH_ENABLED_NOTICE = "This Brain now requires pairing.";
  const PAIR_REVOKED_NOTICE = "This browser’s pairing was revoked or expired.";

  /** Bearer token from the one-time pairing exchange; absent on open LAN brains. */
  let authToken = readPreference("velvet.token");
  let pairingRequired = false;
  let pairingAutoPrompted = false;
  let pairingOpenedAutomatically = false;
  let pairingExchangeInFlight = false;
  let pendingPairingNotice = "";
  let pendingPairingTone = "info";
  let unpairedProbeSeq = 0;
  let activeUnpairedProbe = null;
  let pendingUnpairedReconnect = false;
  let pendingUnpairedReason = "initial";

  function clearAuthToken(expectedToken = null) {
    if (!authToken) return false;
    if (expectedToken !== null && authToken !== expectedToken) return false;
    authToken = null;
    clearPreference("velvet.token");
    return true;
  }

  /**
   * Probe auth-exempt /api/v1/pairing (no bearer) to distinguish auth-enabled brains from open LAN.
   * Returns `true` when require_auth is on (pair_code redacted), `false` when open LAN (code present),
   * or `null` when inconclusive (network/5xx/timeout).
   */
  async function probeAuthRequired(signal) {
    const timeout = !signal && AbortSignal.timeout ? AbortSignal.timeout(10000) : null;
    const effectiveSignal = signal || timeout || undefined;
    try {
      const resp = await fetch("/api/v1/pairing", {
        headers: { Accept: "application/json" },
        signal: effectiveSignal,
      });
      if (!resp.ok) return null;
      const info = await resp.json();
      if (!info || typeof info !== "object") return null;
      const code = typeof info.pair_code === "string" ? info.pair_code.trim() : "";
      return code === "";
    } catch {
      return null;
    }
  }

  function updateSetupPairingNotice() {
    const notice = $("setup-pairing-notice");
    const show = Boolean(pairingRequired && !authToken);
    if (notice) {
      notice.hidden = !show;
      if (show) {
        const detail = $("setup-pairing-detail");
        if (detail) {
          if (pendingPairingNotice && pendingPairingNotice !== PAIR_INITIAL_NOTICE && pendingPairingNotice !== PAIR_AUTH_ENABLED_NOTICE) {
            if (pendingPairingNotice.includes("pair-url")) {
              detail.replaceChildren(document.createTextNode(pendingPairingNotice));
            } else {
              detail.replaceChildren(
                document.createTextNode(`${pendingPairingNotice} Run `),
                element("code", "mono-inline", "velvet-brain pair-url"),
                document.createTextNode(" on your Brain host (Docker: "),
                element("code", "mono-inline", "docker compose exec velvet velvet pair-url"),
                document.createTextNode(") or use a 6-digit code from another paired phone."),
              );
            }
          } else if (setupSessionUnlocked()) {
            detail.replaceChildren(
              document.createTextNode("This setup link unlocks Brain settings only. Run "),
              element("code", "mono-inline", "velvet-brain pair-url"),
              document.createTextNode(" on your Brain host (Docker: "),
              element("code", "mono-inline", "docker compose exec velvet velvet pair-url"),
              document.createTextNode(") or enter a 6-digit code to control TVs, browse, or watch here."),
            );
          } else {
            detail.replaceChildren(
              document.createTextNode("Pairing this browser unlocks both the remote and Brain settings. Run "),
              element("code", "mono-inline", "velvet-brain pair-url"),
              document.createTextNode(" on your Brain host (Docker: "),
              element("code", "mono-inline", "docker compose exec velvet velvet pair-url"),
              document.createTextNode("), or copy a 6-digit code from another paired phone."),
            );
          }
        }
      }
    }
    const gateFoot = $("setup-token-gate-foot");
    if (gateFoot) {
      gateFoot.hidden = show || setupStatus?.require_auth === false;
    }
  }

  function clearPairingRequired({ shouldReconnect = false } = {}) {
    const wasRequired = pairingRequired;
    pairingRequired = false;
    pairingAutoPrompted = false;
    pendingPairingNotice = "";
    pendingPairingTone = "info";
    if (setupStatus && !authToken) setupStatus.require_auth = false;
    updateSetupPairingNotice();
    if (pairingOpenedAutomatically && $("pairing-sheet")?.open) {
      pairingOpenedAutomatically = false;
      $("pairing-sheet").close?.();
    }
    if ((wasRequired || shouldReconnect) && !isLive() && !connecting) {
      reconnect();
    } else if (wasRequired) {
      render();
    }
  }

  function enterPairingRequired({ notice = PAIR_INITIAL_NOTICE, tone = "info", openSheetIfIdle = true, forceOpen = false } = {}) {
    if (authToken) return;
    pairingRequired = true;
    unpairedProbeSeq += 1;
    activeUnpairedProbe = null;
    pendingUnpairedReconnect = false;
    if (notice && (!pendingPairingNotice || forceOpen || pendingPairingNotice === PAIR_INITIAL_NOTICE || pendingPairingNotice === PAIR_AUTH_ENABLED_NOTICE)) {
      pendingPairingNotice = notice;
      pendingPairingTone = tone;
    }
    abortPendingConnect();
    clearTimeout(retryTimer);
    retryTimer = 0;
    clearSocketProbe();
    if (socket) {
      const previous = socket;
      socket = null;
      try { previous.close(); } catch { /* ignore */ }
    }
    setLinkState("pairing");
    updateSetupPairingNotice();
    render();
    const pairingOpen = Boolean($("pairing-sheet")?.open);
    const setupOpen = Boolean($("setup-sheet")?.open);
    if (setupOpen) {
      // Never stack the Pairing modal on top of an active Setup session.
      return;
    }
    if (forceOpen || (openSheetIfIdle && !pairingOpen && !pairingAutoPrompted)) {
      pairingAutoPrompted = true;
      pairingOpenedAutomatically = true;
      openPairing({ focusManual: true, notice: pendingPairingNotice || notice, tone: pendingPairingTone, automatic: true });
    }
  }

  function promptRepairing(notice = PAIR_REVOKED_NOTICE) {
    enterPairingRequired({ notice, tone: "error", forceOpen: true });
  }

  function probeAndEnforceUnpairedAuth({ reason = "initial", fallbackReconnect = false, revalidate = false } = {}) {
    if (authToken) return Promise.resolve();
    if (pairingRequired && !revalidate) {
      setLinkState("pairing");
      updateSetupPairingNotice();
      return Promise.resolve();
    }
    if (fallbackReconnect) pendingUnpairedReconnect = true;
    if (reason === "auth_enabled") pendingUnpairedReason = "auth_enabled";
    if (activeUnpairedProbe) return activeUnpairedProbe;

    const seq = ++unpairedProbeSeq;
    const probe = (async () => {
      const result = (!revalidate && setupStatus?.require_auth === true)
        ? true
        : await probeAuthRequired();
      if (seq !== unpairedProbeSeq || authToken) return;
      const shouldReconnect = pendingUnpairedReconnect;
      const finalReason = pendingUnpairedReason;
      activeUnpairedProbe = null;
      pendingUnpairedReconnect = false;
      pendingUnpairedReason = "initial";
      if (result === true) {
        const notice = finalReason === "auth_enabled" ? PAIR_AUTH_ENABLED_NOTICE : PAIR_INITIAL_NOTICE;
        enterPairingRequired({ notice, openSheetIfIdle: !$("setup-sheet")?.open });
        return;
      }
      if (result === false) {
        if (pairingRequired || setupStatus?.require_auth === true) {
          clearPairingRequired({ shouldReconnect: true });
          return;
        }
        if (shouldReconnect && !socket && !connecting) {
          setLinkState("reconnecting");
          render();
          scheduleReconnect();
        }
        return;
      }
      // Inconclusive probe (offline / 5xx / timeout): keep retrying if a reconnect was pending.
      if (shouldReconnect && !socket && !connecting && !pairingRequired) {
        setLinkState("reconnecting");
        render();
        scheduleReconnect();
      }
    })();
    activeUnpairedProbe = probe;
    return probe;
  }

  function noteAuthRequirement(requireAuth) {
    if (requireAuth && !authToken) {
      enterPairingRequired({
        notice: everConnected ? PAIR_AUTH_ENABLED_NOTICE : PAIR_INITIAL_NOTICE,
        openSheetIfIdle: !$("setup-sheet")?.open,
      });
      return;
    }
    if (!requireAuth && pairingRequired) {
      clearPairingRequired({ shouldReconnect: true });
      return;
    }
    updateSetupPairingNotice();
  }

  async function recoverRejectedAuthToken() {
    const requiresPairing = await probeAuthRequired();
    if (authToken) return;
    if (requiresPairing === true) {
      promptRepairing();
    } else if (!isLive() && !connecting) {
      reconnect();
    }
  }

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

  /** Parental unlock token is kept strictly in memory + sessionStorage, never localStorage. */
  let parentalToken = readSession("velvet.parental_token");
  let setupParentalLocked = null;

  function renderParentalLockControls() {
    const unlocked = Boolean(parentalToken);
    const audienceBtn = $("parental-lock-btn");
    if (audienceBtn) audienceBtn.hidden = !unlocked;
    const setupBtn = $("setup-parental-lock");
    if (setupBtn) setupBtn.hidden = !unlocked;
  }

  function setParentalToken(token) {
    const clean = typeof token === "string" ? token.trim() : "";
    if (clean) {
      parentalToken = clean;
      setupParentalLocked = null;
      writeSession("velvet.parental_token", clean);
    } else {
      parentalToken = null;
      clearSession("velvet.parental_token");
    }
    renderParentalLockControls();
    if ($("setup-token-gate")) updateTokenGate();
    if ($("audience-sheet")?.open && profiles.list) {
      audienceRendered = "";
      renderProfileList(activeDevice());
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

    // PWA share target (`/remote?title=…&text=…&url=…`) and `?throw=` links. The
    // values are read once, scrubbed from the address bar and history, and only
    // ever sent as a JSON body to /api/v1/throw/resolve or shown as text.
    const shareParts = [];
    for (const key of SHARE_PARAMS) {
      for (const value of searchParams.getAll(key)) {
        const clean = value.replace(/[\u0000-\u001f\u007f]+/g, " ").trim();
        if (clean && !shareParts.includes(clean)) shareParts.push(clean);
      }
      searchParams.delete(key);
    }
    const throwInput = shareParts.length ? shareParts.join(" ").slice(0, THROW_MAX_CHARS) : null;

    const cleanSearch = searchParams.toString();
    const cleanUrl = `${pathname || ""}${cleanSearch ? `?${cleanSearch}` : ""}${cleanHash}`;
    const currentUrl = `${pathname || ""}${search || ""}${hash || ""}`;
    return {
      openSetup,
      initialTab,
      setupToken: extractedSetupToken || null,
      rejectedQueryToken,
      pairCode,
      throwInput,
      cleanUrl,
      shouldReplace: cleanUrl !== currentUrl,
    };
  }

  /** Exchange a 6-digit pairing code or 64-hex single-use pairing link token for a durable bearer token. */
  async function exchangePairCode(rawCode) {
    const trimmed = String(rawCode || "").trim();
    const isLinkToken = /^[0-9a-f]{64}$/i.test(trimmed);
    const digits = trimmed.replace(/\D+/g, "");
    if (!isLinkToken && !/^\d{6}$/.test(digits)) {
      const looksLikeBrokenLink = trimmed.length > 7 || /[a-z]/i.test(trimmed);
      return {
        ok: false,
        error: looksLikeBrokenLink
          ? "This pairing link is incomplete — mint a fresh one with velvet-brain pair-url."
          : "Enter a 6-digit pairing code.",
      };
    }
    const payload = isLinkToken
      ? { token: trimmed, role: "remote", device_name: "Web Remote" }
      : { code: digits, role: "remote", device_name: "Web Remote" };
    try {
      const signal = AbortSignal.timeout ? AbortSignal.timeout(12000) : undefined;
      const response = await fetch("/api/v1/pairing/exchange", {
        method: "POST",
        headers: { "Content-Type": "application/json", Accept: "application/json" },
        body: JSON.stringify(payload),
        signal,
      });
      if (!response.ok) {
        if (response.status === 403) {
          return {
            ok: false,
            error: isLinkToken
              ? "That pairing link has expired or was already used. Mint a fresh one with velvet-brain pair-url."
              : "That code is invalid or expired.",
          };
        }
        if (response.status === 409) {
          return { ok: true, openLan: true };
        }
        if (response.status === 429) return { ok: false, error: "Too many attempts. Wait a moment and try again." };
        return { ok: false, error: `Pairing failed (HTTP ${response.status}).` };
      }
      const body = await response.json();
      if (typeof body.token !== "string" || !body.token) {
        return { ok: false, error: "Brain did not return a pairing token." };
      }
      authToken = body.token;
      pairingRequired = false;
      pairingAutoPrompted = false;
      pendingPairingNotice = "";
      pendingPairingTone = "info";
      unpairedProbeSeq += 1;
      activeUnpairedProbe = null;
      pendingUnpairedReconnect = false;
      writePreference("velvet.token", authToken);
      updateSetupPairingNotice();
      if (pairingOpenedAutomatically && $("pairing-sheet")?.open) {
        pairingOpenedAutomatically = false;
        $("pairing-sheet").close?.();
      }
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

  const TORBOX_MONTHLY_LIMIT_MESSAGE = "TorBox has reached its monthly download limit.";
  const CONTENT_BLOCKED_DEFAULT_MESSAGE = "Not available on this profile.";

  function isContentBlockedError(err) {
    return err?.status === 403 && err?.code === "CONTENT_BLOCKED";
  }

  function contentBlockedMessage(err) {
    return cleanString(err?.detail) || CONTENT_BLOCKED_DEFAULT_MESSAGE;
  }

  /** Why no source could start, and what to change, in the Brain's own words. */
  function noSourceMessage(err) {
    if (err?.status !== 404 || err?.code !== "NO_SOURCE") return null;
    const sentence = (raw) => {
      const text = cleanString(raw);
      if (!text) return null;
      return text.charAt(0).toUpperCase() + text.slice(1) + (/[.!?]$/.test(text) ? "" : ".");
    };
    const reason = sentence(err.detail);
    return reason && [reason, sentence(err.hint)].filter(Boolean).join(" ");
  }

  /** A reason and a remedy take longer to read than the default toast lasts. */
  function watchErrorMs(err) {
    return noSourceMessage(err) ? 8000 : undefined;
  }

  function codedPlaybackMessage(error) {
    if (error?.code === "TORBOX_MONTHLY_LIMIT") return TORBOX_MONTHLY_LIMIT_MESSAGE;
    if (isContentBlockedError(error)) return contentBlockedMessage(error);
    const noSource = noSourceMessage(error);
    if (noSource) return noSource;
    return cleanString(error?.codedMessage) || null;
  }

  // Only attach a viewer to personal Brain routes. Setup, artwork, provider URLs
  // and an already-issued Watch Here lease must never inherit a new room.
  const PERSONAL_PATH = /^\/api\/v1\/(?:system\/status|diagnostics|home|discovery|(?:anime|wrestling)\/discovery|recall|search|feed|library\/(?:facets|collection)|history|watched|saved|works|media|series|pins|season-plans|streams\/resolve|playback\/prefs|radar|throw\/resolve|connections)(?:\/|\?|$)/;
  const PARENTAL_TOKEN_PATH = /^\/api\/v1\/(?:profiles|setup|admin|diagnostics|libraries|adapters|plugins|addons|household|pairing|auth)(?:\/|\?|$)|^\/api\/v1\/devices\/[^/?]+(?:\/(?:audience|profile))?(?:\?|$)/;
  // Entering a PIN here must work whoever is watching, even a viewer that is itself locked.
  const PIN_LOCK_PATH = /^\/api\/v1\/profiles\/(?:un)?lock$/;
  const SETUP_PIN_RETRY_PATH = /^\/api\/v1\/(?:setup|admin|libraries|adapters|plugins|addons|household|pairing|auth)(?:\/|\?|$)|^\/api\/v1\/devices\/[^/?]+(?:\/profile)?(?:\?|$)/;

  function parseRetryAfterSecs(data, headers) {
    if (Number.isInteger(data?.retry_after) && data.retry_after >= 0) return data.retry_after;
    if (Number.isInteger(data?.retry_after_secs) && data.retry_after_secs >= 0) return data.retry_after_secs;
    const raw = headers?.get?.("retry-after") || headers?.get?.("Retry-After") || null;
    if (!raw) return null;
    const text = String(raw).trim();
    if (/^\d+$/.test(text)) return Math.min(86400, Number(text));
    const parsed = Date.parse(text);
    if (Number.isFinite(parsed)) return Math.max(0, Math.min(86400, Math.ceil((parsed - Date.now()) / 1000)));
    return null;
  }

  function addViewerHeaders(headers, { device, id } = profiles) {
    if (device && /^[\x20-\x7e]+$/.test(device)) headers["X-Velvet-Device"] = device;
    if (id && /^[\x20-\x7e]+$/.test(id)) headers["X-Velvet-Profile"] = id;
    else if (id?.startsWith("viewer:") && !/[\x00-\x1f\x7f-\x9f]/.test(id)) {
      headers["X-Velvet-Profile"] = "utf8:" + encodeURIComponent(id);
    }
    if (!device) addSoloToken(headers, id);
  }

  function addSoloToken(headers, id) {
    const viewer = soloViewer();
    if (viewer?.token && viewer.id === id) headers["X-Velvet-Viewer-Token"] = viewer.token;
  }

  async function apiJson(path, { method = "GET", body, signal, timeoutMs = 15000, includeSetupToken = true, picker = false, planViewer, parentalTokenOverride = null, acceptWatchStream = false, _pinRetried = false } = {}) {
    const wantsStream = Boolean(acceptWatchStream && typeof globalThis.ReadableStream === "function" && mediaSourceCtor());
    const streamController = wantsStream ? new AbortController() : null;
    const timeout = !wantsStream && AbortSignal.timeout ? AbortSignal.timeout(timeoutMs) : null;
    const signals = [signal, timeout, streamController?.signal].filter(Boolean);
    const combined = signals.length > 1 && AbortSignal.any ? AbortSignal.any(signals) : signals[0];
    const extra = body !== undefined ? { "Content-Type": "application/json" } : {};
    if (picker) extra["X-Velvet-Picker"] = "1";
    const epoch = profiles.epoch;
    const scoped = PERSONAL_PATH.test(path);
    const managing = /^\/api\/v1\/profiles(?:\/|\?|$)/.test(path);
    const plan = /^\/api\/v1\/plans(?:\/[^/]+\/commit)?$/.test(path);
    if (plan) addViewerHeaders(extra, planViewer);
    if (PIN_LOCK_PATH.test(path)) addViewerHeaders(extra, { device: profiles.device });
    else if (scoped || (managing && method !== "GET") || path === "/api/v1/watch") addViewerHeaders(extra);
    else if (managing && !profiles.device) addSoloToken(extra, profiles.id);
    const effectiveParentalToken = parentalTokenOverride || parentalToken;
    if (effectiveParentalToken && PARENTAL_TOKEN_PATH.test(path)) extra["X-Velvet-Parental-Token"] = effectiveParentalToken;
    const acceptHeader = wantsStream ? "application/vnd.velvet.watch-stream, application/json" : "application/json";
    const headers = includeSetupToken ? setupHeaders(extra) : authHeaders({ Accept: acceptHeader, ...extra });
    const sentToken = headers.Authorization ? authToken : null;
    const sentParentalToken = headers["X-Velvet-Parental-Token"] || null;
    const sentSetupToken = headers["X-Velvet-Setup-Token"] || null;
    const init = { method, signal: combined, headers };
    if (scoped || managing) init.cache = "no-store";
    if (body !== undefined) init.body = JSON.stringify(body);
    let headerTimer = 0;
    if (wantsStream && timeoutMs > 0) {
      headerTimer = setTimeout(() => streamController.abort(), timeoutMs);
    }
    let response;
    try {
      response = await fetch(path, init);
    } catch (err) {
      if (headerTimer) clearTimeout(headerTimer);
      throw err;
    }
    let data = null;
    let inlineStream = null;
    const contentType = response.headers?.get?.("content-type") || "";
    if (response.ok && wantsStream && contentType.includes("application/vnd.velvet.watch-stream") && typeof response.body?.getReader === "function") {
      try {
        const reader = response.body.getReader();
        let buf = new Uint8Array(0);
        const concat = (a, b) => {
          if (!a.byteLength) return b;
          const out = new Uint8Array(a.byteLength + b.byteLength);
          out.set(a, 0);
          out.set(b, a.byteLength);
          return out;
        };
        while (buf.byteLength < 8) {
          const { done, value } = await reader.read();
          if (done) throw new Error("truncated watch stream header");
          if (value?.byteLength) buf = concat(buf, value);
        }
        const view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
        const jsonLen = view.getUint32(0, false);
        const magic = String.fromCharCode(buf[4], buf[5], buf[6], buf[7]);
        if (magic !== "vlvt" || jsonLen > 2 * 1024 * 1024) {
          throw new Error("invalid watch stream frame");
        }
        while (buf.byteLength < 8 + jsonLen) {
          const { done, value } = await reader.read();
          if (done) throw new Error("truncated watch stream json");
          if (value?.byteLength) buf = concat(buf, value);
        }
        if (headerTimer) { clearTimeout(headerTimer); headerTimer = 0; }
        const jsonBytes = buf.subarray(8, 8 + jsonLen);
        data = JSON.parse(new TextDecoder().decode(jsonBytes));
        const leftover = buf.byteLength > 8 + jsonLen ? buf.slice(8 + jsonLen) : new Uint8Array(0);
        inlineStream = { reader, leftover, controller: streamController };
      } catch (err) {
        if (headerTimer) clearTimeout(headerTimer);
        streamController?.abort();
        throw err;
      }
    } else {
      if (headerTimer) { clearTimeout(headerTimer); headerTimer = 0; }
      if (!contentType || contentType.includes("json")) {
        try { data = await response.json(); } catch { data = null; }
      }
    }
    if (inlineStream && data) {
      const sid = data.sid || data.watch?.sid;
      if (sid) {
        watch.pendingInlineStream?.controller?.abort();
        watch.pendingInlineStream = { sid, ...inlineStream };
      } else {
        inlineStream.controller?.abort();
      }
    }
    if (scoped && profiles.epoch !== epoch) {
      const stale = new Error("Viewer changed");
      stale.name = "AbortError";
      throw stale;
    }
    if (!response.ok) {
      if (response.status === 409 && data?.error === "profile_changed" && (scoped || managing || plan || path === "/api/v1/watch")) {
        refreshProfiles();
      }
      const monthlyLimit = data?.code === "TORBOX_MONTHLY_LIMIT" || data?.error === "MONTHLY_LIMIT";
      const detail = monthlyLimit ? TORBOX_MONTHLY_LIMIT_MESSAGE
        : typeof data?.error === "string" && data.error.trim()
        ? data.error.trim()
        : typeof data?.message === "string" && data.message.trim()
          ? data.message.trim()
          : null;
      const err = new Error(detail || `HTTP ${response.status}`);
      err.status = response.status;
      err.code = typeof data?.code === "string" ? data.code : null;
      err.hint = typeof data?.hint === "string" && data.hint.trim() ? data.hint.trim() : null;
      err.detail = detail;
      err.body = data;
      err.staleSetupToken = isSetupTokenError(err) && sentSetupToken !== setupToken;
      err.codedMessage = monthlyLimit ? detail : null;
      err.retryAfter = parseRetryAfterSecs(data, response.headers);
      err.attemptsLeft = Number.isInteger(data?.attempts_left) ? data.attempts_left : null;
      err.pinLength = Number.isInteger(data?.pin_length) ? data.pin_length : null;
      err.pinTarget = typeof data?.pin_target === "string" ? data.pin_target : null;
      // This tab's own viewer is locked again. The roster read moves it off that profile.
      if (response.status === 403 && err.code === "VIEWER_TOKEN_REQUIRED") refreshProfiles();
      if (response.status === 403 && err.code === "PIN_REQUIRED") {
        if (sentParentalToken && sentParentalToken === parentalToken && (!err.pinTarget || err.pinTarget === "household")) {
          setParentalToken(null);
        }
        if (!_pinRetried && method !== "GET" && SETUP_PIN_RETRY_PATH.test(path)) {
          const unlocked = await requestParentalUnlock(err, "Enter the Guardian PIN to change Brain settings.");
          if (unlocked) {
            return apiJson(path, {
              method,
              body,
              signal,
              timeoutMs,
              includeSetupToken,
              picker,
              planViewer,
              parentalTokenOverride: unlocked.scope === "household" ? null : unlocked.token,
              _pinRetried: true,
            });
          }
        }
      }
      if (response.status === 401 && !isSetupTokenError(err)) {
        if (sentToken && clearAuthToken(sentToken)) {
          recoverRejectedAuthToken();
        } else if (!authToken) {
          probeAndEnforceUnpairedAuth({ reason: "initial", fallbackReconnect: false });
        }
      }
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
  let rejoiningRoom = false;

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
    pairingRequired = false;
    pairingAutoPrompted = false;
    pendingPairingNotice = "";
    unpairedProbeSeq += 1;
    activeUnpairedProbe = null;
    pendingUnpairedReconnect = false;
    updateSetupPairingNotice();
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
    if (pairingExchangeInFlight) return;
    if ((pairingRequired || setupStatus?.require_auth === true) && !authToken) {
      enterPairingRequired({ openSheetIfIdle: !$("setup-sheet")?.open });
      return;
    }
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
        const sentToken = authToken;
        const response = await fetch("/api/v1/ws/ticket", {
          method: "POST",
          headers: authHeaders({ Accept: "application/json" }),
          signal: attempt.signal,
          redirect: "error",
        });
        if (response.status === 401) {
          clearAuthToken(sentToken);
          if (!pendingPairingNotice || pendingPairingNotice === PAIR_INITIAL_NOTICE || pendingPairingNotice === PAIR_AUTH_ENABLED_NOTICE) {
            pendingPairingNotice = PAIR_REVOKED_NOTICE;
            pendingPairingTone = "error";
          }
          const requiresPairing = await probeAuthRequired(attempt.signal);
          if (connecting !== attempt || !networkUsable()) return;
          if (requiresPairing === true) {
            promptRepairing(pendingPairingNotice || PAIR_REVOKED_NOTICE);
            return;
          }
          if (requiresPairing === null) {
            throw new Error("Could not verify Brain authentication mode");
          }
          pendingPairingNotice = "";
          pendingPairingTone = "info";
          // Open-LAN brain rejected a stale bearer; fall through without a ticket.
        } else {
          if (!response.ok) throw new Error(`HTTP ${response.status}`);
          const { ticket } = await response.json();
          if (typeof ticket !== "string" || !ticket) throw new Error("Missing WebSocket ticket");
          url.searchParams.set("ticket", ticket);
        }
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
    rejoiningRoom = initialRoom !== "devices";

    next.addEventListener("open", () => {
      if (socket !== next) return;
      pairingRequired = false;
      pairingAutoPrompted = false;
      everConnected = true;
      retryMs = 500;
      lastMessageAt = performance.now();
      setLinkState("live");
      updateSetupPairingNotice();
      if (!setupStatus && !setupUnsupported) loadSetupStatus({ silent: true });
      loadHousehold();
      loadPlaybackPrefs();
      loadWrestling();
      loadReceptionPrefs();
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
      if ((pairingRequired || setupStatus?.require_auth === true) && !authToken) {
        enterPairingRequired({ openSheetIfIdle: !$("setup-sheet")?.open });
        render();
        return;
      }
      if (!authToken) {
        setLinkState(everConnected ? "reconnecting" : "connecting");
        render();
        probeAndEnforceUnpairedAuth({
          reason: everConnected ? "auth_enabled" : "initial",
          fallbackReconnect: true,
        });
        return;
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
    const isPairing = state === "pairing";
    if (!isPairing && document.activeElement === node) {
      $("open-pairing")?.focus?.({ preventScroll: true });
    }
    node.disabled = !isPairing;
    if (isPairing) {
      node.setAttribute("aria-label", "Pairing needed — pair this browser");
      node.removeAttribute("aria-disabled");
      node.tabIndex = 0;
    } else {
      node.removeAttribute("aria-label");
      node.setAttribute("aria-disabled", "true");
      node.tabIndex = -1;
    }
    if (state === "live") {
      clearAwayRecoveryTimer();
      hideAwayRecoveryHint();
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
    setText(label, { connecting: "Connecting…", reconnecting: "Reconnecting…", pairing: "Pairing needed" }[state] || "Connecting…");
    if (state === "reconnecting") {
      scheduleAwayRecoveryHint();
    } else {
      clearAwayRecoveryTimer();
    }
  }

  // Phones drop sockets in the background; come back without waiting out the backoff.
  function reconnectNow() {
    if (!networkUsable()) return;
    if (pairingExchangeInFlight) return;
    if (connecting) return;
    if (pairingRequired && !authToken) {
      probeAndEnforceUnpairedAuth({ revalidate: true, fallbackReconnect: true });
      loadSetupStatus({ silent: true });
      return;
    }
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
    if (!event || typeof event !== "object") return;
    if (event.type === "profiles_changed") {
      // A roster read from before this edit can no longer confirm the room.
      // Let an in-flight selection settle before reading its new active id.
      if (profiles.busy) profiles.dirty = true;
      else refreshProfiles({ force: true });
      return;
    }
    // Pre-profile events describe Everyone. A late household event cannot
    // update the open detail sheet or playback settings of a named viewer.
    if (["watch_progress", "progress_updated", "watched_changed", "saved_changed", "radar_changed", "playback_prefs", "playback_prefs_changed"].includes(event.type)
        && (event.viewer_id ?? event.progress?.viewer_id ?? "household") !== profiles.id) return;
    if (event.type === "playhead_moved") {
      onPlayheadMoved(event);
      return;
    }
    if (event.type === "watch_progress" || event.type === "progress_updated") {
      applyProgressEvent(event);
      return;
    }
    if (event.type === "watched_changed") {
      applyWatchedChanged(event);
      return;
    }
    if (event.type === "radar_changed") {
      onRadarChanged();
      return;
    }
    if (event.type === "saved_changed") {
      const matches = applySavedChanged(event);
      if (matches && !event.saved) removeRadarItem(matches);
      else if (matches && titleSheet.open) loadRadar();
      return;
    }
    if (event.type === "wrestling_prefs") {
      // The household turned the opt-in Wrestling section on or off (TV, another phone, or us).
      applyWrestling(wrestlingPrefsFrom(event));
      return;
    }
    if (event.type === "reception_prefs") {
      applyReceptionPrefs(receptionPrefsFrom(event));
      return;
    }
    if (event.type === "household_prefs") {
      // The TV or another phone changed lights out; an older event never undoes a newer choice.
      applyHousehold(householdPrefsFrom(event), { fromEvent: true });
      return;
    }
    if (event.type === "playback_prefs" || event.type === "playback_prefs_changed") {
      applyPlaybackPrefs(event);
      return;
    }
    if (event.type === "playback_failed" && event.device_id === activeDevice()?.id) {
      const message = codedPlaybackMessage(event);
      if (message) toast(message);
      return;
    }
    if (event.type !== "device_list" || !Array.isArray(event.devices)) return;
    const reconnected = rejoiningRoom;
    rejoiningRoom = false;
    const epoch = profiles.epoch;
    const listed = new Set();
    for (const entry of event.devices) {
      if (!entry || !entry.device_id) continue;
      listed.add(entry.device_id);
      // Room revisions restart with the Brain. Within one connection, equal
      // revisions still carry playback ticks, but older snapshots are stale.
      const roomRev = positiveInt(entry.room_rev) || 0;
      const prior = devices.get(entry.device_id);
      if (!reconnected && roomRev < (prior?.roomRev || 0)) continue;
      // Room selection always advances the revision. A playback tick at
      // the old revision must not undo a viewer just confirmed over HTTP.
      const keepViewer = !reconnected && entry.room_rev != null && prior?.roomRev === roomRev
        && viewerIdFor(prior.audience) !== viewerIdFor(entry.audience);
      upsert(entry.device_id, {
        roomRev,
        name: entry.name || "TV",
        model: entry.model || "",
        online: entry.online === true,
        // The brain decays a TV's audience at 4 AM and when it sleeps.
        audience: keepViewer ? prior.audience : normalizeAudience(entry.audience),
        ...(entry.profile && typeof entry.profile === "object" ? { profile: entry.profile } : {}),
        ...(entry.telemetry && typeof entry.telemetry === "object" ? { telemetry: entry.telemetry } : {}),
        ...(typeof entry.screen === "string" ? { screen: entry.screen } : {}),
        ...(entry.online === true ? nowPlayingChanges(entry.device_id, entry.now_playing) : { nowPlaying: null }),
      });
      if (Array.isArray(diagnosticsData?.devices)) {
        const diagDev = diagnosticsData.devices.find((d) => d.device_id === entry.device_id);
        if (diagDev) {
          diagDev.name = entry.name || diagDev.name;
          diagDev.model = entry.model || diagDev.model;
          diagDev.online = entry.online === true;
          if (entry.profile && typeof entry.profile === "object") diagDev.profile = entry.profile;
          if (entry.telemetry && typeof entry.telemetry === "object") diagDev.telemetry = entry.telemetry;
        } else {
          diagnosticsData.devices.push({
            device_id: entry.device_id,
            name: entry.name || "TV",
            model: entry.model || "",
            online: entry.online === true,
            ...(entry.profile && typeof entry.profile === "object" ? { profile: entry.profile } : {}),
            ...(entry.telemetry && typeof entry.telemetry === "object" ? { telemetry: entry.telemetry } : {}),
          });
        }
      }
    }
    for (const id of devices.keys()) if (!listed.has(id)) devices.delete(id);
    if (Array.isArray(diagnosticsData?.devices)) {
      diagnosticsData.devices = diagnosticsData.devices.filter((d) => !d?.device_id || listed.has(d.device_id));
    }
    render();
    // A different viewer already cleared the rails and reloaded Browse.
    // In the same room we may have missed a Radar change while disconnected.
    if (reconnected && epoch === profiles.epoch) {
      if (browse.feed?.startsWith("saved_")) loadFeed(browse.feed, { reconnect: true });
      if (radar.supported || radar.pending || radar.error) onRadarChanged();
    }
    // The Brain may have restarted, which forgets the PINs this tab entered, or lost a profile.
    // No device list says so about this browser's own viewer.
    if (reconnected && epoch === profiles.epoch && !profiles.device && profiles.supported !== false
        && (soloViewer() || profiles.missed)) refreshProfiles({ force: true });
    if (!profiles.device && !profiles.list && profiles.supported !== false && !profiles.failed) refreshProfiles();
    if (initialRoom === "devices") {
      initialRoom = "profiles";
      bindInitialShare();
    }
    if (setupSheet?.open) {
      if (activeSetupTab === "prefs") renderPreferences();
      else if (activeSetupTab === "diagnostics" && diagnosticsData) renderDiagnostics();
    }
  }

  /* ---------- Sending ---------- */

  function activeDevice() {
    return devices.get(selectedId) || null;
  }

  /** Commands are never queued: a D-pad press replayed after a reconnect would be wrong. */
  function send(type, fields) {
    const device = activeDevice();
    if (!isLive()) {
      toast(pairingRequired && !authToken ? "Pair this browser first" : "Not connected to the brain");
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

  /**
   * Collapse stale offline duplicate entries that share the same normalized
   * `(name, model)` (for example, an older Fire TV / webOS reinstall row sitting
   * offline beside the live TV). Online TVs are always shown.
   */
  function visibleDevices() {
    const all = [...devices.values()];
    const byKey = new Map();
    const keyOf = (d) => `${String(d.name || "").trim().toLowerCase()}|${String(d.model || "").trim().toLowerCase()}`;
    const out = [];
    for (const d of all) {
      if (d.online) {
        out.push(d);
        byKey.set(keyOf(d), d);
      }
    }
    for (const d of all) {
      if (d.online) continue;
      const key = keyOf(d);
      const existing = byKey.get(key);
      if (existing) {
        // Prefer the currently selected offline device if all duplicates are offline.
        if (!existing.online && d.id === selectedId) {
          const idx = out.indexOf(existing);
          if (idx >= 0) out[idx] = d;
          byKey.set(key, d);
        }
        continue;
      }
      out.push(d);
      byKey.set(key, d);
    }
    out.sort((a, b) => (a.name || "").localeCompare(b.name || "") || a.id.localeCompare(b.id));
    return out;
  }

  function renderDevices() {
    const container = $("devices");
    const shown = visibleDevices();
    const shownIds = new Set(shown.map((d) => d.id));
    const count = String(shown.length);
    if (container.dataset.count !== count) container.dataset.count = count;
    for (const [id, button] of deviceButtons) {
      if (!shownIds.has(id)) {
        button.remove();
        deviceButtons.delete(id);
      }
    }
    const hide = shown.length <= 1;
    if (container.hidden !== hide) container.hidden = hide;
    if (hide) return;
    const multiTv = shown.length > 1;
    for (const device of shown) {
      let button = deviceButtons.get(device.id);
      if (!button) {
        button = element("button", "device");
        button.type = "button";
        button.setAttribute("role", "radio");
        button.append(element("span", "device-dot"), element("span", "device-name"));
        button.addEventListener("click", () => {
          if (visibleDevices().length > 1) selectDevice(device.id);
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
      setText(button.lastElementChild || button.children?.[button.children.length - 1], device.name);
    }
  }

  function selectDevice(id) {
    stopAllHolds();
    selectedId = id;
    preferredDeviceId = id;
    pending = null;
    writePreference("velvet.device", id);
    hapticThud();
    render();
  }

  /* Horizontal swipe on the unified 44px address bar cycles between connected TVs with a firm thud. */
  (() => {
    const header = document.querySelector?.(".top");
    if (!header) return;
    let sx = 0, sy = 0, tracking = false;
    header.addEventListener("pointerdown", (event) => {
      if (event.button && event.button !== 0) return;
      if (event.target?.closest?.(".top-actions")) return;
      sx = Number(event.clientX) || 0;
      sy = Number(event.clientY) || 0;
      tracking = true;
    });
    header.addEventListener("pointerup", (event) => {
      if (!tracking) return;
      tracking = false;
      const dx = (Number(event.clientX) || 0) - sx;
      const dy = (Number(event.clientY) || 0) - sy;
      if (Math.abs(dx) < 42 || Math.abs(dx) < Math.abs(dy) * 1.4) return;
      const list = visibleDevices();
      if (list.length < 2) return;
      const idx = list.findIndex((d) => d.id === selectedId);
      const step = dx < 0 ? 1 : -1;
      const next = list[((idx < 0 ? 0 : idx) + step + list.length) % list.length];
      if (next && next.id !== selectedId) selectDevice(next.id);
    });
    header.addEventListener("pointercancel", () => { tracking = false; });
  })();

  /**
   * Arrow keys move within a radio group, as the ARIA pattern expects. With `select: false`
   * they only move focus (a roving tabindex), and Enter, Space or a click chooses: for groups
   * where choosing sends something to the TV.
   */
  function radioKeys(container, { select = true } = {}) {
    container.addEventListener("keydown", (event) => {
      const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[event.key];
      if (!step) return;
      const radios = [...container.querySelectorAll('[role="radio"]')].filter((radio) => !radio.hidden);
      const index = radios.indexOf(document.activeElement);
      if (index < 0) return;
      event.preventDefault();
      const next = radios[(index + step + radios.length) % radios.length];
      if (!select) for (const radio of radios) radio.tabIndex = radio === next ? 0 : -1;
      next.focus();
      if (select) next.click();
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

  function currentSeekStepSecs() {
    const n = Number(sessionPrefs()?.seek_step_secs);
    return n === 10 || n === 15 || n === 30 ? n : 15;
  }

  function skipDeltaSecs(stepIdx) {
    if (!stepIdx) return 0;
    const sign = stepIdx < 0 ? -1 : 1;
    const mag = Math.abs(stepIdx);
    const step = currentSeekStepSecs();
    const rungs = step === 10
      ? [10, 30, 60, 180, 300, 600, 1800]
      : step === 30
        ? [30, 60, 180, 300, 600, 1200, 1800]
        : SKIP_RUNGS;
    const absDelta = mag <= rungs.length
      ? rungs[mag - 1]
      : Math.min((mag - rungs.length + 1) * rungs[rungs.length - 1], 86400);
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
      const ruler = $("scrub-ruler");
      if (ruler?.dataset) {
        if (disabled) ruler.dataset.length = "unknown";
        else delete ruler.dataset.length;
      }
    }
    const max = String(Math.max(1, durationSecond));
    if (timeDom.max !== max) {
      scrub.max = max;
      timeDom.max = max;
    }
    // Without a length the range is 0 to 1, so the elapsed second would pin the dot to the far end.
    const value = disabled ? "0" : String(second);
    if (!scrubbing && timeDom.value !== value) {
      scrub.value = value;
    }
    timeDom.value = value;
    const fill = duration > 0 ? `${Math.min(100, (second / Math.max(1, durationSecond)) * 100)}%` : "0%";
    if (timeDom.fill !== fill) {
      scrub.style.setProperty("--fill", fill);
      $("scrub-ruler")?.style?.setProperty?.("--fill", fill);
      timeDom.fill = fill;
    }
    const aria = disabled ? clock(second) : `${clock(second)} of ${clock(duration)}`;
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

  /* ---------- 5-Dye Film-Adaptive Swatch Book (Velvet v3 Nap x Oxblood) ---------- */

  const SWATCH_BOOK = Object.freeze({
    oxblood: Object.freeze({ with: "#5c1420", against: "#3d0c15", sheen: "#7a1e2e", deep: "#24070d", ink: "#f5efea", muted: "#dec6ca", line: "#c45c6c", hue: 16.0, label: "Velvet Oxblood", detail: "Deep burgundy" }),
    bottle:  Object.freeze({ with: "#245940", against: "#184332", sheen: "#337958", deep: "#0f2b1f", ink: "#f2f5f2", muted: "#b9d4c6", line: "#52a87e", hue: 160.5, label: "Bottle Green", detail: "Rich forest upholstery" }),
    ochre:   Object.freeze({ with: "#8f5614", against: "#673c0d", sheen: "#b36e1e", deep: "#3e2206", ink: "#faf5ec", muted: "#e5d0b4", line: "#cf8a36", hue: 63.6, label: "Warm Ochre", detail: "Burnished warm ochre" }),
    rust:    Object.freeze({ with: "#8a321c", against: "#602011", sheen: "#ae4328", deep: "#381108", ink: "#faf2ee", muted: "#e2c0b6", line: "#d4694e", hue: 35.1, label: "Terracotta Rust", detail: "Kiln-fired warm clay" }),
    teal:    Object.freeze({ with: "#1a5263", against: "#113946", sheen: "#266e83", deep: "#0a232c", ink: "#eff5f7", muted: "#b3d0d9", line: "#499eb8", hue: 221.9, label: "Deep Teal", detail: "Midnight mineral teal" }),
  });

  const FELT_PREF_KEY = "velvet.felt";
  const ADAPTIVE_COLOR_KEY = "velvet.adaptiveColor";
  const POSTER_SIZE_PREF_KEY = "velvet.posterSize";
  const HIDE_WATCHED_PREF_KEY = "velvet.hideWatched";
  const POSTER_SIZE_SPECS = Object.freeze({
    regular: Object.freeze({ label: "Regular", detail: "Standard browsing grid on this phone" }),
    compact: Object.freeze({ label: "Compact", detail: "Smaller posters on this phone · more titles at once" }),
  });

  function normalizePosterSize(size) {
    return Object.prototype.hasOwnProperty.call(POSTER_SIZE_SPECS, size) ? size : "regular";
  }

  function normalizeDye(dye) {
    return Object.prototype.hasOwnProperty.call(SWATCH_BOOK, dye) ? dye : "oxblood";
  }

  function oklchOf(rgb) {
    if (!Array.isArray(rgb) || rgb.length !== 3 || !rgb.every((v) => Number.isFinite(v))) return null;
    const lin = rgb.map((v) => {
      const s = Math.min(255, Math.max(0, v)) / 255;
      return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
    });
    const [r, g, b] = lin;
    const l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
    const m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
    const s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
    const L = 0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s;
    const a = 1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s;
    const bLab = 0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s;
    const C = Math.hypot(a, bLab);
    const h = (Math.atan2(bLab, a) * (180 / Math.PI) + 360) % 360;
    return { L, C, h };
  }

  /** Quantize a poster's focus_rgb into one of the five calibrated Velvet dyes. */
  function swatchFor(rgb, fallback = "oxblood") {
    const base = normalizeDye(fallback);
    if (!Array.isArray(rgb) || rgb.length !== 3 || !rgb.every((v) => Number.isFinite(v))) return base;
    const [r, g, b] = rgb.map(Math.round);
    // AdaptivePalette::default() champagne, default oxblood sheen, and legacy iris resolve to the resting dye.
    if ((r === 233 && g === 218 && b === 187)
      || (r === 139 && g === 124 && b === 255)
      || (r === 0x7a && g === 0x1e && b === 0x2e)) return base;
    const lch = oklchOf([r, g, b]);
    if (!lch || lch.C < 0.06) return base;
    // Deep crimsons and violet/plum hues resolve cleanly to Velvet Oxblood rather than drifting to Rust or Teal.
    if (lch.h >= 265 || lch.h <= 28.5) return "oxblood";
    let best = "oxblood";
    let bestDist = Infinity;
    for (const [name, spec] of Object.entries(SWATCH_BOOK)) {
      const diff = Math.abs(lch.h - spec.hue);
      const dist = Math.min(diff, 360 - diff);
      if (dist < bestDist) {
        bestDist = dist;
        best = name;
      }
    }
    return best;
  }

  let defaultFelt = normalizeDye(readPreference(FELT_PREF_KEY));
  let adaptiveColor = readPreference(ADAPTIVE_COLOR_KEY) === "true";
  let posterSize = normalizePosterSize(readPreference(POSTER_SIZE_PREF_KEY));
  let hideWatched = readPreference(HIDE_WATCHED_PREF_KEY) === "true";
  let resetLocalArmed = false;
  let resetLocalTimer = 0;
  let currentArtworkRgb = null;
  let activeDye = defaultFelt;
  let dyeFallbackTimer = 0;

  function applyHideWatched(enabled, { persist = false, render = false, reload = false } = {}) {
    hideWatched = Boolean(enabled);
    if (persist) writePreference(HIDE_WATCHED_PREF_KEY, String(hideWatched));
    if (render && typeof renderPreferences === "function") renderPreferences();
    if (reload && browse?.feed && !browse.feed.startsWith("history_") && !browse.feed.startsWith("saved_")) {
      loadFeed(browse.feed);
    }
  }

  function resetLocalPreferences() {
    setDefaultFelt("oxblood", { persist: true });
    setAdaptiveColor(false, { persist: true });
    applyPosterSize("regular", { persist: true, render: false });
    applyHideWatched(false, { persist: true, render: false, reload: true });
    if (typeof applyPadMode === "function") applyPadMode("dpad", { persist: true });
    writePreference("velvet.player", "");
    resetLocalArmed = false;
    clearTimeout(resetLocalTimer);
    if (typeof renderPreferences === "function") renderPreferences();
    if (typeof watchActive === "function" && watchActive() && typeof renderWatch === "function") renderWatch();
  }

  function applyPosterSize(size, { persist = false, render = false } = {}) {
    posterSize = normalizePosterSize(size);
    if (persist) writePreference(POSTER_SIZE_PREF_KEY, posterSize);
    const root = document.documentElement;
    if (root?.dataset) {
      if (posterSize === "regular") delete root.dataset.posterSize;
      else root.dataset.posterSize = posterSize;
    }
    if (render && typeof renderPreferences === "function") renderPreferences();
  }
  applyPosterSize(posterSize);

  function applyDye(dye) {
    const next = normalizeDye(dye);
    activeDye = next;
    const root = document.documentElement;
    if (root?.dataset) root.dataset.dye = next;
  }

  function resolveCurrentDye() {
    if (adaptiveColor && artworkFor && currentArtworkRgb) {
      return swatchFor(currentArtworkRgb, defaultFelt);
    }
    return defaultFelt;
  }

  function setDefaultFelt(dye, { persist = true } = {}) {
    defaultFelt = normalizeDye(dye);
    if (persist) writePreference(FELT_PREF_KEY, defaultFelt);
    applyDye(resolveCurrentDye());
    if (typeof renderPreferences === "function") renderPreferences();
  }

  function setAdaptiveColor(enabled, { persist = true } = {}) {
    adaptiveColor = Boolean(enabled);
    if (persist) writePreference(ADAPTIVE_COLOR_KEY, String(adaptiveColor));
    applyDye(resolveCurrentDye());
    if (typeof renderPreferences === "function") renderPreferences();
  }

  applyDye(defaultFelt);

  function showArtwork(mediaId) {
    if (artworkFor === mediaId) return;
    artworkFor = mediaId;
    clearTimeout(dyeFallbackTimer);
    dyeFallbackTimer = 0;
    const art = $("now-art");
    const readyArt = $("watch-ready-art");
    art.hidden = true;
    if (readyArt) readyArt.hidden = true;
    app.style.removeProperty("--media-accent");
    if (!mediaId) {
      currentArtworkRgb = null;
      applyDye(defaultFelt);
      return;
    }

    const apply = (item) => {
      if (artworkFor !== mediaId) return;
      clearTimeout(dyeFallbackTimer);
      dyeFallbackTimer = 0;
      if (!item) {
        currentArtworkRgb = null;
        applyDye(defaultFelt);
        return;
      }
      const url = artworkUrl(item.poster_path);
      if (url) {
        art.onload = () => {
          if (artworkFor !== mediaId) return;
          art.hidden = false;
          if (readyArt) {
            readyArt.src = url;
            readyArt.hidden = false;
          }
        };
        art.src = url;
      }
      currentArtworkRgb = item.palette?.focus_rgb ?? null;
      applyDye(resolveCurrentDye());
    };

    const cached = cachedMedia(mediaId);
    if (cached) {
      apply(cached);
      return;
    }
    // Hold the previous dye while the next title's palette resolves to prevent a resting-dye flash.
    dyeFallbackTimer = setTimeout(() => {
      dyeFallbackTimer = 0;
      if (artworkFor === mediaId) {
        currentArtworkRgb = null;
        applyDye(defaultFelt);
      }
    }, 1200);
    getJson(`/api/v1/media/${encodeURIComponent(mediaId)}`)
      .then((body) => {
        const item = body?.id ? body : body?.item || body?.media;
        if (item) cacheMedia(mediaId, item);
        apply(item);
      })
      .catch(() => {
        if (artworkFor === mediaId) apply(null);
      });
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
    if (watchActive()) {
      herePreview = false;
      $("now").dataset.active = "true";
      $("now-live").hidden = true;
      $("now-idle").hidden = true;
      $("watch-ready").hidden = true;
      $("watch").hidden = false;
      renderWatch();
      syncModebar();
      return;
    }
    $("watch").hidden = true;
    app.dataset.here = "false";
    const playing = device?.online ? device.nowPlaying : null;
    $("now").dataset.active = String(Boolean(playing));
    renderContextualAction(playing);
    renderCatchRow(device, playing);

    const canStageHere = Boolean(playing && !$("catch-here").hidden);
    const readyPane = $("watch-ready");
    const readyHadFocus = Boolean(document.activeElement) && readyPane?.contains?.(document.activeElement) === true;
    if (!canStageHere && herePreview) herePreview = false;
    const showReady = Boolean(herePreview && canStageHere && app.dataset.mode !== "browse");

    readyPane.hidden = !showReady;
    $("now-live").hidden = !playing || showReady;
    $("now-idle").hidden = Boolean(playing);
    $("panel-remote").hidden = app.dataset.mode !== "remote" || showReady;
    if (!showReady && readyHadFocus) {
      $(app.dataset.mode === "browse" ? "mode-browse" : "mode-remote").focus?.();
    }

    if (!playing) {
      scrubbing = false;
      clearSkipState(false);
      showArtwork(null);
      let title = "No TV connected";
      let detail = "Open Velvet on a TV and it appears here.";
      if (!isLive()) {
        if (pairingRequired && !authToken) {
          title = "Pair this browser";
          detail = "This Brain requires pairing before you can control TVs or browse.";
        } else {
          title = everConnected ? "Lost the brain" : "Connecting to the brain";
          detail = "Retrying automatically.";
        }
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
      const idleBrowse = $("idle-browse");
      if (idleBrowse) idleBrowse.hidden = !(isLive() && !device?.online);
      const idlePair = $("idle-pair");
      if (idlePair) idlePair.hidden = !(!isLive() && pairingRequired && !authToken);
      timeDom.key = "";
      syncTimesTimer();
      syncModebar();
      return;
    }

    setText($("now-title"), playing.title || "Untitled");
    setText($("now-subtitle"), playing.subtitle || "");
    renderBadges(playing.stream_badge || "");
    renderTrackChip($("audio-track-value"), playing.audio_track, "Next audio track");
    renderTrackChip($("subtitle-track-value"), playing.subtitle_track, "Next subtitle track");
    showArtwork(playing.media_id || null);
    swapIcon(playPauseIcon, playing.paused ? "#i-play" : "#i-pause");
    setAttr(playPauseButton, "aria-label", playing.paused ? "Play" : "Pause");
    renderWatchReady(device, playing);
    renderTimes();
    syncTimesTimer();
    syncModebar();
  }

  /** The chip has room for the language only ("Hindi"); screen readers get the full track name. */
  function renderTrackChip(value, track, action) {
    if (!value) return;
    const full = (track || "").trim();
    const short = full.split(" · ")[0].trim() || full;
    setText(value, short);
    value.hidden = !short;
    const button = value.closest?.("button");
    if (button) setAttr(button, "aria-label", full ? `${action}. Now ${full}` : action);
  }

  function renderWatchReady(device, playing) {
    if (!playing) return;
    const noun = hereNoun(hereScreen.form);
    setText($("watch-ready-kicker"), `Watch on ${noun}`);
    setText($("watch-ready-title"), playing.title || "Untitled");
    setText($("watch-ready-subtitle"), playing.subtitle || "");
    const plan = watch.catchPlan?.key === catchKey(device, playing) ? watch.catchPlan : null;
    const view = catchRowFor(device, plan);
    const truth = view?.truth || "Checking what plays here…";
    setText($("watch-ready-truth"), truth);
    const readyNote = plan?.preview?.handoff_reason === "ffmpeg_missing"
      ? "Install FFmpeg on your Velvet Brain to play in this browser, or open an external player link here."
      : plan?.preview?.lane === "handoff"
        ? `${device?.name || "The TV"} keeps playing until you open this print in another app.`
        : `Pauses ${device?.name || "the TV"} and picks up right where you are.`;
    setText($("watch-ready-note"), readyNote);
    const commitLabel = $("watch-ready-commit-label");
    const rawTitle = view?.title || "Watch here";
    const splitAt = rawTitle.indexOf(" · ");
    if (splitAt > 0 && commitLabel?.replaceChildren) {
      commitLabel.replaceChildren(
        element("span", "", rawTitle.slice(0, splitAt)),
        element("span", "watch-ready-commit-time", rawTitle.slice(splitAt)),
      );
    } else {
      setText(commitLabel, rawTitle);
    }
    $("watch-ready-commit").disabled = watch.busy;
    const art = $("now-art");
    const readyArt = $("watch-ready-art");
    if (readyArt && art && !art.hidden && art.src) {
      readyArt.src = art.src;
      readyArt.hidden = false;
    }
  }

  function render() {
    chooseSelection();
    syncViewer();
    app.dataset.ready = String(isLive() && Boolean(activeDevice()?.online));
    const linkNode = $("link-state");
    if (linkNode.dataset.state) setLinkState(linkNode.dataset.state);
    renderDevices();
    renderRoomBar();
    renderNowPlaying();
    refreshTvLabels();
    // A TV joining or leaving moves step 3 of the setup strip.
    if (setupStatus) updateSetupCue();
    if (setupStatus && $("setup-sheet").open) renderSetupProgress();
  }

  const holds = new Set(); // cancel functions for in-progress presses

  function stopAllHolds() {
    for (const cancel of [...holds]) cancel();
  }
  window.addEventListener("blur", stopAllHolds);

  const isPrimaryPress = (event) => event.isPrimary && event.button === 0;

  attachScrubDetents(scrub);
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
        if (!holdSkipStep(dir, currentSeekStepSecs())) return stop();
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
      const fired = ok.classList.contains("long-fired");
      clearTimeout(timer);
      armed = false;
      ok.classList.remove("pressing", "long-fired");
      holds.delete(cancel);
      if (fired) {
        ok.dataset.ring = "spent";
        setTimeout(() => {
          ok.dataset.ring = "reset";
          requestAnimationFrame(() => delete ok.dataset.ring);
        }, 240);
      }
    };
    ok.addEventListener("pointerdown", (event) => {
      if (!isPrimaryPress(event)) return;
      stopAllHolds();
      delete ok.dataset.ring;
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

  /* ---------- Pad Switch (D-Pad | Velvet Pad) & Velvet Pad Gestures ---------- */

  let padMode = readPreference("velvet.pad") === "velvet" ? "velvet" : "dpad";

  function applyPadMode(next, { persist = false } = {}) {
    padMode = next === "velvet" ? "velvet" : "dpad";
    if (persist) writePreference("velvet.pad", padMode);
    stopAllHolds();
    $("dpad").hidden = padMode !== "dpad";
    $("velvet-pad").hidden = padMode !== "velvet";
    const panelRemote = $("panel-remote");
    if (panelRemote?.dataset) panelRemote.dataset.padMode = padMode;
    setText($("ok-hint"), padMode === "velvet" ? "Swipe · tap OK · hold sources" : "Hold OK for sources");
    const switcher = $("pad-switch");
    for (const radio of switcher?.children || []) {
      const checked = radio.dataset?.pad === padMode;
      radio.setAttribute?.("aria-checked", String(checked));
      radio.tabIndex = checked ? 0 : -1;
    }
    const prefPad = $("pref-pad-mode");
    for (const radio of prefPad?.children || []) {
      const checked = radio.dataset?.prefPad === padMode;
      radio.setAttribute?.("aria-checked", String(checked));
      radio.tabIndex = checked ? 0 : -1;
    }
  }

  (() => {
    const switcher = $("pad-switch");
    for (const radio of switcher?.children || []) {
      radio.addEventListener("click", () => {
        haptic();
        applyPadMode(radio.dataset?.pad, { persist: true });
      });
    }
    radioKeys(switcher);
    applyPadMode(padMode);
  })();

  (() => {
    const pad = $("velvet-pad");
    const SWIPE_FIRST_PX = 24;
    const SWIPE_STEP_PX = 44;
    let activeId = null;
    let lastX = 0;
    let lastY = 0;
    let moved = false;
    let longFired = false;
    let dir = "";
    let longTimer = 0;
    let dirTimer = 0;

    let gestureCount = readPreference("velvet.padHintSeen") === "1" ? 3 : 0;
    if (gestureCount >= 3 && pad.dataset) pad.dataset.hintSeen = "true";
    const noteGesture = () => {
      if (gestureCount >= 3) return;
      gestureCount += 1;
      if (gestureCount >= 3) {
        writePreference("velvet.padHintSeen", "1");
        if (pad.dataset) pad.dataset.hintSeen = "true";
      }
    };

    const flashDir = (nextDir) => {
      clearTimeout(dirTimer);
      pad.dataset.dir = nextDir;
      dirTimer = setTimeout(() => { delete pad.dataset.dir; }, 160);
    };

    const setSheen = (event, dx = 0, dy = 0) => {
      const box = pad.getBoundingClientRect?.();
      if (!box || !box.width || !box.height) return;
      const x = Math.max(0, Math.min(box.width, event.clientX - box.left));
      const y = Math.max(0, Math.min(box.height, event.clientY - box.top));
      pad.style?.setProperty?.("--pad-x", `${x.toFixed(1)}px`);
      pad.style?.setProperty?.("--pad-y", `${y.toFixed(1)}px`);
      if (Math.hypot(dx, dy) > 4) {
        const deg = (Math.atan2(dy, dx) * 180) / Math.PI;
        pad.style?.setProperty?.("--pad-angle", `${deg.toFixed(1)}deg`);
        const clamp = (n) => Math.max(-7, Math.min(7, n * 0.16));
        pad.style?.setProperty?.("--pad-dx", `${clamp(dx).toFixed(1)}px`);
        pad.style?.setProperty?.("--pad-dy", `${clamp(dy).toFixed(1)}px`);
      }
    };

    const cancel = () => {
      clearTimeout(longTimer);
      longTimer = 0;
      activeId = null;
      moved = false;
      longFired = false;
      dir = "";
      pad.style?.setProperty?.("--pad-dx", "0px");
      pad.style?.setProperty?.("--pad-dy", "0px");
      pad.classList.remove("touching", "long-fired");
      holds.delete(cancel);
    };

    pad.addEventListener("pointerdown", (event) => {
      if (!isPrimaryPress(event)) return;
      stopAllHolds();
      activeId = event.pointerId ?? 1;
      lastX = Number(event.clientX) || 0;
      lastY = Number(event.clientY) || 0;
      moved = false;
      longFired = false;
      dir = "";
      holds.add(cancel);
      try { pad.setPointerCapture?.(event.pointerId); } catch { /* synthetic or released pointer */ }
      pad.classList.add("touching");
      setSheen(event);
      longTimer = setTimeout(() => {
        longTimer = 0;
        if (moved || activeId === null) return;
        moved = true;
        longFired = true;
        pad.classList.add("long-fired");
        hapticThud();
        if (sendDpad("long_select")) {
          noteGesture();
          toast("Opening sources on the TV");
        } else {
          hapticRefuse();
          cancel();
        }
      }, LONG_PRESS_MS);
    });

    pad.addEventListener("pointermove", (event) => {
      if (activeId === null || (event.pointerId !== undefined && event.pointerId !== activeId)) return;
      const cx = Number(event.clientX) || 0;
      const cy = Number(event.clientY) || 0;
      const dx = cx - lastX;
      const dy = cy - lastY;
      setSheen(event, dx, dy);
      if (longFired) return;
      const threshold = moved ? SWIPE_STEP_PX : SWIPE_FIRST_PX;
      if (Math.hypot(dx, dy) < threshold) return;
      clearTimeout(longTimer);
      longTimer = 0;
      const nextDir = Math.abs(dx) >= Math.abs(dy) ? (dx > 0 ? "right" : "left") : (dy > 0 ? "down" : "up");
      const repeat = moved && nextDir === dir;
      moved = true;
      dir = nextDir;
      lastX = cx;
      lastY = cy;
      hapticTick();
      if (!sendDpad(nextDir, repeat)) {
        hapticRefuse();
        cancel();
        return;
      }
      noteGesture();
      flashDir(nextDir);
    });

    pad.addEventListener("pointerup", (event) => {
      if (activeId === null || (event.pointerId !== undefined && event.pointerId !== activeId)) return;
      const wasTap = !moved && !longFired && longTimer !== 0;
      cancel();
      if (wasTap) {
        hapticThud();
        if (sendDpad("select")) noteGesture();
      }
    });

    pad.addEventListener("keydown", (event) => {
      const action = {
        ArrowUp: "up",
        ArrowDown: "down",
        ArrowLeft: "left",
        ArrowRight: "right",
        Enter: "select",
        " ": "select",
      }[event.key];
      if (!action) return;
      event.preventDefault?.();
      haptic();
      if (sendDpad(action, Boolean(event.repeat)) && action !== "select") flashDir(action);
    });

    for (const type of ["pointercancel", "lostpointercapture"]) {
      pad.addEventListener(type, cancel);
    }
    pad.addEventListener("contextmenu", (event) => event.preventDefault());
  })();

  $("idle-browse")?.addEventListener("click", () => {
    haptic();
    setMode("browse");
  });

  // Desktop: the keyboard drives the TV whenever nothing else wants the keys.
  document.addEventListener("keydown", (event) => {
    if (event.defaultPrevented || event.ctrlKey || event.metaKey || event.altKey) return;
    // Open modal dialogs always own Escape and keyboard navigation first (WCAG 2.1.1 / 2.4.3).
    if (document.querySelector("dialog[open]")?.open) return;
    // Watching on your side, Escape turns the picture upright; it never reaches the TV.
    if (event.key === "Escape" && watch.rotate !== 0 && watchActive()) {
      event.preventDefault();
      setRotation(0);
      return;
    }
    const focused = typeof Element !== "undefined" && event.target instanceof Element ? event.target : document.body;
    if (focused?.closest?.('input, textarea, select, [role="radiogroup"]')) return;
    if ((event.key === "Enter" || event.key === " ") && focused?.closest?.("button, a")) return;
    // Watching here, the keys are this screen's player: nothing reaches the TV.
    if (watchActive()) {
      watchKey(event);
      return;
    }
    if (event.key === "/") {
      event.preventDefault();
      openSearch();
      return;
    }
    // Browse is for the phone/computer only: other keys scroll instead of driving the TV.
    if (app.dataset.mode === "browse") return;
    const action = {
      ArrowUp: "up", ArrowDown: "down", ArrowLeft: "left", ArrowRight: "right",
      Enter: event.shiftKey ? "long_select" : "select",
      Backspace: "back", Escape: "back", h: "home", t: "trailer", " ": "play_pause",
    }[event.key];
    if (!action) return;
    event.preventDefault();
    sendDpad(action, event.repeat);
  });

  /**
   * A key while watching on this screen: Space or K plays and pauses, ← and → skip 15 s, F
   * goes full screen where it can. In full screen, M / ↑ / ↓ reveal the HUD when hidden so
   * keyboard users can always reach track pickers and exit. Escape only ever turns the
   * picture upright (above) and is otherwise left to the browser.
   */
  function watchKey(event) {
    const key = event.key.length === 1 ? event.key.toLowerCase() : event.key;
    if (stageFullscreen() && $("watch-stage").dataset.fsHud !== "true" && ["ArrowUp", "ArrowDown"].includes(key)) {
      event.preventDefault();
      showHud();
      $("watch-fs-play")?.focus?.();
      return;
    }
    if (key >= "0" && key <= "9" && watchDuration() > 0) {
      event.preventDefault();
      const pct = Number(key) * 10;
      seekTitle((watchDuration() * pct) / 100);
      showWatchSeekToast(`${pct}%`);
      return;
    }
    const step = currentSeekStepSecs();
    const local = {
      " ": () => togglePlay(),
      k: () => togglePlay(),
      ArrowLeft: () => { seekBy(-step); showWatchSeekToast(`−${step}s`); },
      j: () => { seekBy(-step); showWatchSeekToast(`−${step}s`); },
      ArrowRight: () => { seekBy(step); showWatchSeekToast(`+${step}s`); },
      l: () => { seekBy(step); showWatchSeekToast(`+${step}s`); },
      f: () => { if (fullscreenSupported()) toggleFullscreen(); },
      c: () => toggleSubtitlesShortcut(),
      m: () => {
        if (stageFullscreen() && $("watch-stage").dataset.fsHud !== "true") showHud();
        watchVideo.muted = !watchVideo.muted;
        showWatchSeekToast(watchVideo.muted ? "Muted" : "Unmuted");
      },
      ArrowUp: () => {
        watchVideo.muted = false;
        watchVideo.volume = Math.min(1, Math.round(((watchVideo.volume ?? 1) + 0.1) * 10) / 10);
        showWatchSeekToast(`Volume ${Math.round(watchVideo.volume * 100)}%`);
      },
      ArrowDown: () => {
        watchVideo.volume = Math.max(0, Math.round(((watchVideo.volume ?? 1) - 0.1) * 10) / 10);
        showWatchSeekToast(`Volume ${Math.round(watchVideo.volume * 100)}%`);
      },
    }[key];
    if (local) {
      event.preventDefault();
      local();
      return;
    }
    if (["Enter", "Backspace", "h", "t"].includes(key)) event.preventDefault();
  }

  /* ---------- Sheets ---------- */

  // The order sheets were shown in, so one already open beneath another can come forward.
  const sheetOrder = new Map();
  let sheetSeq = 0;

  const sheetOpeners = new WeakMap();

  function openSheet(dialog) {
    cancelReturnToRemote();
    stopAllHolds();
    if (dialog.open) {
      // Wall → Title → Connection: the sheet you asked for is already open under another
      // one, so the sheets above it close and it is the one you see.
      const shownAt = sheetOrder.get(dialog) ?? 0;
      for (const [other, seq] of sheetOrder) {
        if (other !== dialog && seq > shownAt && other.open) other.close();
      }
      return;
    }
    const active = document.activeElement;
    if (active && active !== document.body && !dialog.contains(active)) {
      sheetOpeners.set(dialog, active);
    }
    dialog.showModal();
    sheetOrder.set(dialog, ++sheetSeq);
    const toastNode = $("toast");
    if (toastNode?.showPopover && toastNode.matches?.(":popover-open")) {
      toastNode.hidePopover?.();
      toastNode.showPopover();
      toastLayerSeq = sheetSeq;
    }
  }

  for (const dialog of document.querySelectorAll("dialog")) {
    dialog.addEventListener("close", () => {
      const opener = sheetOpeners.get(dialog);
      sheetOpeners.delete(dialog);
      if (opener && opener.isConnected && typeof opener.focus === "function" && !document.querySelector("dialog[open]")) {
        opener.focus({ preventScroll: true });
      }
    });
    let backdropDown = false;
    dialog.addEventListener("pointerdown", (event) => {
      if (event.target !== dialog) { backdropDown = false; return; }
      const rect = dialog.getBoundingClientRect();
      backdropDown = event.clientY < rect.top || event.clientY > rect.bottom || event.clientX < rect.left || event.clientX > rect.right;
    });
    dialog.addEventListener("click", (event) => {
      const startedOnBackdrop = backdropDown;
      backdropDown = false;
      if (event.target.closest("[data-close]")) {
        haptic();
        dialog.close();
      }
      // A click on the dialog element itself, outside the sheet box, is the backdrop.
      // Require pointerdown on the backdrop too so text selection dragged out of a drawer never closes it.
      else if (event.target === dialog && startedOnBackdrop) {
        const rect = dialog.getBoundingClientRect();
        if (event.clientY < rect.top || event.clientY > rect.bottom || event.clientX < rect.left || event.clientX > rect.right) {
          dialog.close();
        }
      }
    });
  }

  /* ---------- Sheet gestures: Vaul-grade drag to dismiss (mobile bottom sheets) ---------- */
  const SHEET_SLOP = 10;
  const SHEET_INTERACTIVE_SLOP = 16;
  const SHEET_DISMISS_FRACTION = 0.35;
  const SHEET_DISMISS_VELOCITY = 0.11;
  const SHEET_REVERSE_VELOCITY = -0.05;
  const SHEET_RUBBER_MAX = 24;
  const SHEET_RUBBER_K = 120;
  const SHEET_SCROLL_LOCK_MS = 300;
  const SHEET_NO_DRAG = 'input, textarea, select, [contenteditable="true"], [data-no-drag]';
  const SHEET_INTERACTIVE = 'button, a, [role="tab"], [role="radio"], [role="switch"], summary';
  const LINEAR_EASING = globalThis.CSS?.supports?.("transition-timing-function", "linear(0, 1)") === true;

  /** Brand TV focus spring (k 260, c 28, m 1), seeded with release velocity, as CSS linear(). */
  function springEasing(distance, velocity) {
    if (Math.abs(distance) < 0.5) return { duration: 1, easing: "linear" };
    if (!LINEAR_EASING) return { duration: 240, easing: "cubic-bezier(0.22, 1, 0.36, 1)" };
    const k = 260, c = 28, dt = 1 / 240;
    let x = 0, v = velocity / distance, t = 0;
    const stops = ["0"];
    for (let i = 1; i <= 480; i++) {
      v += (-k * (x - 1) - c * v) * dt;
      x += v * dt;
      t += dt;
      if (i % 4 === 0) stops.push(x.toFixed(4));
      if (Math.abs(1 - x) * Math.abs(distance) < 0.5 && Math.abs(v * distance) < 30) break;
    }
    stops.push("1");
    return { duration: Math.round(t * 1000), easing: `linear(${stops.join(", ")})` };
  }

  function recentVelocity(samples) {
    const last = samples[samples.length - 1];
    const first = samples.find((s) => last[0] - s[0] <= 80) ?? last;
    const dt = last[0] - first[0];
    return dt > 0 ? (last[1] - first[1]) / dt : 0;
  }

  function attachSheetDrag(sheet) {
    if (!sheet || typeof sheet.addEventListener !== "function") return;
    let g = null;
    let settling = null;
    let y = 0;
    let lastScroll = -Infinity;
    let swallowClickUntil = 0;

    const dimAt = (offset, h) => Math.min(1, Math.max(0, 1 - offset / Math.max(1, h)));
    const place = (offset, h) => {
      y = offset;
      sheet.style.transform = `translateY(${offset}px)`;
      sheet.style.setProperty("--sheet-dim", dimAt(offset, h).toFixed(3));
    };
    const reset = () => {
      sheet.style.removeProperty("transform");
      sheet.style.removeProperty("--sheet-dim");
      delete sheet.dataset.dragging;
      y = 0;
    };
    const catchSettling = () => {
      const m = typeof DOMMatrixReadOnly === "function" && typeof getComputedStyle === "function"
        ? new DOMMatrixReadOnly(getComputedStyle(sheet).transform).m42
        : y;
      settling.move.cancel();
      settling.dim?.cancel();
      settling = null;
      return m;
    };
    const start = (e) => {
      g.active = g.decided = true;
      sheet.setPointerCapture?.(e.pointerId);
      sheet.dataset.dragging = "";
      place(g.from, g.h);
    };

    sheet.addEventListener("scroll", () => { lastScroll = performance.now(); }, { capture: true, passive: true });
    sheet.addEventListener("pointerdown", (e) => {
      if (g || !e.isPrimary || e.button !== 0) return;
      // Match the exact desktop drawer/modal breakpoint so touch tablets never get vertical drag on side drawers.
      if (window.matchMedia?.("(min-width: 768px) and (min-height: 540px)")?.matches) return;
      if (sheet.dataset.dragDismiss === "off") return;
      const rect = sheet.getBoundingClientRect?.();
      if (e.target === sheet && rect && e.clientY < rect.top) return;
      if (e.target?.closest?.(SHEET_NO_DRAG)) return;
      const caught = settling !== null;
      const interactive = Boolean(e.target?.closest?.(SHEET_INTERACTIVE));
      g = {
        id: e.pointerId,
        x0: e.clientX,
        y0: e.clientY,
        t0: e.timeStamp,
        h: sheet.offsetHeight || rect?.height || 400,
        from: caught ? catchSettling() : 0,
        scroller: e.target?.closest?.(".sheet-body") || null,
        slop: interactive ? SHEET_INTERACTIVE_SLOP : SHEET_SLOP,
        rawDy: 0,
        decided: false,
        active: false,
        samples: [[e.timeStamp, e.clientY]],
      };
      if (caught) start(e);
    });

    sheet.addEventListener("pointermove", (e) => {
      if (!g || e.pointerId !== g.id) return;
      const dx = e.clientX - g.x0, dy = e.clientY - g.y0;
      g.rawDy = dy;
      if (!g.decided) {
        if (Math.hypot(dx, dy) < g.slop) return;
        g.decided = true;
        const vertical = Math.abs(dy) > Math.abs(dx);
        const bodyHandsOff = !g.scroller ||
          (g.scroller.scrollTop <= 0 && dy > 0 && e.timeStamp - lastScroll > SHEET_SCROLL_LOCK_MS);
        if (!vertical || !bodyHandsOff) { g = null; return; }
        start(e);
      }
      if (!g.active) return;
      const raw = g.from + dy;
      place(raw >= 0 ? raw : -SHEET_RUBBER_MAX * (1 - Math.exp(raw / SHEET_RUBBER_K)), g.h);
      g.samples.push([e.timeStamp, e.clientY]);
      if (g.samples.length > 8) g.samples.shift();
    });

    sheet.addEventListener("touchmove", (e) => { if (g?.active && e.cancelable) e.preventDefault(); }, { passive: false });

    function release(e, cancelled) {
      if (!g || e.pointerId !== g.id) return;
      const gest = g;
      g = null;
      if (!gest.active) return;
      gest.samples.push([e.timeStamp, e.clientY]);
      if (sheet.hasPointerCapture?.(e.pointerId)) sheet.releasePointerCapture(e.pointerId);
      // Compare raw pointer travel (not rubber-banded offset) so upward handle drags also swallow spurious clicks.
      if (Math.abs(gest.rawDy) >= gest.slop || Math.abs(y - gest.from) >= gest.slop) {
        swallowClickUntil = e.timeStamp + 400;
      }
      const avg = (y - gest.from) / Math.max(1, e.timeStamp - gest.t0);
      const late = recentVelocity(gest.samples);
      const dismiss = !cancelled && y > 0 && late > SHEET_REVERSE_VELOCITY &&
        (y > gest.h * SHEET_DISMISS_FRACTION || avg > SHEET_DISMISS_VELOCITY);
      if (dismiss && document.activeElement && sheet.contains?.(document.activeElement)) {
        document.activeElement.blur?.();
      }
      settle(dismiss, gest.h, late);
    }
    sheet.addEventListener("pointerup", (e) => release(e, false));
    sheet.addEventListener("pointercancel", (e) => release(e, true));
    // Touch pointers have implicit capture on the pressed child; ignore bubbled lostpointercapture from children.
    sheet.addEventListener("lostpointercapture", (e) => { if (e.target === sheet) release(e, true); });

    function settle(dismiss, h, v) {
      const from = y, to = dismiss ? h : 0;
      if (reducedMotion() || typeof sheet.animate !== "function") {
        delete sheet.dataset.dragging;
        if (dismiss) { sheet.close(); setTimeout(reset, 100); } else reset();
        return;
      }
      const timing = dismiss
        ? {
            duration: Math.round(Math.min(280, Math.max(180, (2.25 * (to - from)) / Math.max(v, 0.01)))),
            easing: "cubic-bezier(0.32, 0.72, 0, 1)",
          }
        : springEasing(to - from, v * 1000);
      const opts = { ...timing, fill: "forwards" };
      const move = sheet.animate([{ transform: `translateY(${from}px)` }, { transform: `translateY(${to}px)` }], opts);
      let dim = null;
      try { dim = sheet.animate([{ "--sheet-dim": dimAt(from, h) }, { "--sheet-dim": dimAt(to, h) }], opts); } catch { /* static backdrop */ }
      settling = { move, dim };
      move.finished.then(() => {
        if (settling?.move !== move) return;
        settling = null;
        if (dismiss) sheet.close();
        reset();
        move.cancel();
        dim?.cancel();
      }, () => {});
    }

    sheet.addEventListener("click", (e) => {
      if (e.timeStamp < swallowClickUntil) { e.stopImmediatePropagation(); e.preventDefault(); }
    }, true);

    sheet.addEventListener("close", () => {
      g = null;
      if (settling) { settling.move.cancel(); settling.dim?.cancel(); settling = null; }
      reset();
    });
  }
  for (const sheet of document.querySelectorAll("dialog.sheet")) attachSheetDrag(sheet);

  /* ---------- Titles: one shape for search hits, shelves and thrown links ---------- */

  const KIND_LABEL = { movie: "Movie", series: "Series", anime: "Anime" };
  const SOURCE_LABEL = { imdb: "IMDb", tmdb: "TMDb", anilist: "AniList", mal: "MyAnimeList", letterboxd: "Letterboxd" };
  const SEARCH_HINT = "Type a title, or paste an IMDb, TMDb, Letterboxd, AniList or MyAnimeList link.";

  const cleanString = (value) => (typeof value === "string" && value.trim() ? value.trim() : null);
  const positiveInt = (value) => (Number.isInteger(value) && value > 0 ? value : null);

  /**
   * A `WatchProgress` (position_secs, duration_secs, percent, watched) in the phone's shape.
   * Duration falls back to the runtime, so a percent alone can still estimate a playhead.
   */
  function progressFrom(progress, runtimeMins = null) {
    const p = progress && typeof progress === "object" ? progress : null;
    const runtime = positiveInt(runtimeMins);
    return {
      progressSecs: p && Number.isFinite(p.position_secs) && p.position_secs > 0 ? p.position_secs : null,
      progressPct: p && Number.isFinite(p.percent) ? Math.min(100, Math.max(0, p.percent)) : null,
      durationSecs: p && Number.isFinite(p.duration_secs) && p.duration_secs > 0 ? p.duration_secs : runtime ? runtime * 60 : null,
      watched: p?.watched === true,
    };
  }

  /** An episode's own score; a zero (or a stray 0.0x) is "no votes yet", never a rating. */
  const episodeRating = (value) => (Number.isFinite(value) && value > 0.05 && value <= 10 ? value : null);

  /** Normalizes a MediaItem, FeedPage item or ThrowMediaSummary into the phone's title shape. */
  function titleFromItem(item) {
    if (!item || typeof item !== "object") return null;
    const mediaId = cleanString(item.media_id) || cleanString(item.id);
    if (!mediaId || mediaId.length > 256) return null;
    const kind = Object.hasOwn(KIND_LABEL, item.kind) ? item.kind : "movie";
    const progress = item.progress && typeof item.progress === "object" ? item.progress : null;
    const resume = progressFrom(progress, item.runtime_mins);
    return {
      mediaId,
      kind,
      title: cleanString(item.title) || "Untitled",
      year: positiveInt(item.year),
      poster: cleanString(item.poster_path) || cleanString(item.poster_url),
      backdrop: cleanString(item.backdrop_path) || cleanString(item.backdrop_url) || cleanString(item.landscape_path),
      overview: cleanString(item.overview) || "",
      runtime: positiveInt(item.runtime_mins),
      rating: Number.isFinite(item.rating) && item.rating > 0 && item.rating <= 10 ? item.rating : null,
      ratingSource: item.rating_source === "anilist" ? "AniList" : item.rating_source === "tmdb" ? "TMDb" : null,
      workId: positiveInt(item.work_id),
      ids: item.ids && typeof item.ids === "object" ? item.ids : null,
      genres: Array.isArray(item.genres) ? item.genres.filter((g) => typeof g === "string").slice(0, 3) : [],
      progressPct: resume.progressPct,
      progressSecs: resume.progressSecs,
      progressDurationSecs: resume.durationSecs,
      watched: resume.watched,
      progressSeason: progress?.season === 0 ? 0 : positiveInt(progress?.season),
      progressEpisode: progress ? positiveInt(progress.episode) : null,
      saved: item.saved === true,
    };
  }

  function tmdbIdOf(mediaId) {
    const match = /^(?:series|anime|tv|show|movie):(\d{1,10})$/.exec(mediaId || "");
    return match ? Number(match[1]) : null;
  }

  /** The `tt…` of a title an addon lists by its IMDb id only (`series:tt0944947`). */
  function imdbIdOf(mediaId) {
    return /^(?:series|anime|tv|show|movie):(tt\d{1,12})$/.exec(mediaId || "")?.[1] || null;
  }

  /** The id of a show only a `tvshow.nfo` on the brain describes. */
  function localShowIdOf(mediaId) {
    return /^(?:series|anime|tv|show):(lshow_[0-9a-f]{16})$/.exec(mediaId || "")?.[1] || null;
  }

  /** How the brain is asked for a show: by TMDb id, or by the only id its card has. */
  function showIdOf(mediaId) {
    return tmdbIdOf(mediaId) || imdbIdOf(mediaId) || localShowIdOf(mediaId);
  }

  /** An IMDb-only title goes on under the id the brain found for it; any other keeps its own. */
  function resolvedMediaId(mediaId, found) {
    return imdbIdOf(mediaId) && found && !imdbIdOf(found) ? found : mediaId;
  }

  function formatEpisodeTag(season, episode) {
    const pad = (n) => String(n).padStart(2, "0");
    if (season === 0 && Number.isInteger(episode)) return "Special · E" + episode;
    if (Number.isInteger(season) && Number.isInteger(episode)) return `S${pad(season)} · E${pad(episode)}`;
    if (Number.isInteger(season)) return season === 0 ? "Specials" : `Season ${season}`;
    return "";
  }

  function formatRuntime(mins) {
    if (!positiveInt(mins)) return null;
    const h = Math.floor(mins / 60);
    const m = mins % 60;
    return h ? (m ? `${h}h ${m}m` : `${h}h`) : `${m}m`;
  }

  function titleScore(title, withSource = false) {
    if (!title.rating) return null;
    const score = `★\u00A0${title.rating.toFixed(1)}`;
    return withSource && title.ratingSource ? `${score}\u00A0·\u00A0${title.ratingSource}` : score;
  }

  function titleMeta(title) {
    return [
      KIND_LABEL[title.kind],
      title.year,
      formatRuntime(title.runtime),
      titleScore(title),
    ].filter(Boolean).join(" · ");
  }

  /* ---------- Local-first recall, connections and Tonight (pure helpers) ---------- */

  /** Identity keys for one item: its id, plus `movie|tv:tmdb:N` so a local work and a provider hit dedupe. */
  function itemKeys(item) {
    if (!item || typeof item !== "object") return [];
    const id = cleanString(item.media_id) || cleanString(item.id);
    if (!id) return [];
    const keys = [id];
    const tmdb = positiveInt(item.ids?.tmdb) ?? tmdbIdOf(id);
    if (tmdb) keys.push(`${item.kind === "movie" || id.startsWith("movie:") ? "movie" : "tv"}:tmdb:${tmdb}`);
    return keys;
  }

  /**
   * Local results stay exactly where they were painted; remote hits the
   * local graph didn't know are appended. Nothing already on screen moves,
   * so a thumb on a row never loses it.
   */
  function mergeSearchResults(local, remote) {
    const seen = new Set();
    const merged = [];
    for (const item of [...(Array.isArray(local) ? local : []), ...(Array.isArray(remote) ? remote : [])]) {
      const keys = itemKeys(item);
      if (!keys.length || keys.some((key) => seen.has(key))) continue;
      for (const key of keys) seen.add(key);
      merged.push(item);
    }
    return merged;
  }

  const CONNECTION_ROLES = {
    directed_by: { caption: "DIRECTED BY", noun: "Director" },
    created_by: { caption: "CREATED BY", noun: "Creator" },
    scored_by: { caption: "MUSIC BY", noun: "Composer" },
    produced_by: { caption: "STUDIO", noun: "Studio" },
    in_collection: { caption: "PART OF", noun: "Collection" },
    shot_by: { caption: "SHOT BY", noun: "Cinematographer" },
    // A `work` node is a title: its wall is what the brain finds like it.
    similar_to: { caption: "MORE LIKE", noun: "Similar", heading: (name) => `More like ${name}`, gridLabel: (name) => `Titles similar to ${name}` },
  };
  const CONNECTION_KINDS = new Set(["person", "studio", "collection", "work"]);
  const MIN_CONNECTION_TITLES = 2; // mirrors velvet_proto::MIN_CONNECTION_TITLES
  const MAX_CONNECTIONS = 5;
  const MAX_SEARCH_HOPS = 3;

  /** A crew, studio or collection node from a WorkConnection or EntityHop, or null. */
  function connectionFrom(raw) {
    if (!raw || typeof raw !== "object") return null;
    const role = Object.hasOwn(CONNECTION_ROLES, raw.role) ? CONNECTION_ROLES[raw.role] : null;
    const kind = CONNECTION_KINDS.has(raw.kind) ? raw.kind : null;
    const id = cleanString(raw.id);
    const name = cleanString(raw.name);
    if (!role || !kind || !id || id.length > 256 || !name) return null;
    return {
      role: raw.role,
      kind,
      id,
      name,
      titles: Number.isInteger(raw.titles) && raw.titles > 0 ? raw.titles : 0,
      caption: role.caption,
      noun: role.noun,
    };
  }

  const sameConnection = (a, b) => Boolean(a && b && a.role === b.role && a.kind === b.kind && a.id === b.id);

  /** Title Detail chips: the brain's fixed order, at most five, never one with fewer than two titles. */
  function connectionChips(list) {
    const chips = [];
    for (const conn of (Array.isArray(list) ? list : []).map(connectionFrom)) {
      if (!conn || conn.titles < MIN_CONNECTION_TITLES || chips.some((c) => sameConnection(c, conn))) continue;
      chips.push(conn);
      if (chips.length === MAX_CONNECTIONS) break;
    }
    return chips;
  }

  /** Entity Hops from `/recall`: "villeneuve" offers the Director before any title. */
  function entityHops(list) {
    const hops = [];
    for (const hop of (Array.isArray(list) ? list : []).map(connectionFrom)) {
      if (!hop || hops.some((h) => sameConnection(h, hop))) continue;
      hops.push(hop);
      if (hops.length === MAX_SEARCH_HOPS) break;
    }
    return hops;
  }

  const TONIGHT_ENDS_BEFORE = "tonight:ends_before:movies";
  const TONIGHT_UNDER_95 = "tonight:under95:movies";
  const TONIGHT_MINISERIES = "tonight:miniseries:tv";
  const LIGHTS_OUT_CUSTOM = "lights:custom";
  const LIGHTS_OUT_KEY = "velvet.lightsOut"; // offline cache of the brain's household pref: minutes, or "off"
  const LIGHTS_OUT_SYNCED_KEY = "velvet.lightsOut.synced";
  const HOUSEHOLD_PREFS_PATH = "/api/v1/household/prefs";
  const WRESTLING_SETTINGS_PATH = "/api/v1/wrestling/settings";
  const WRESTLING_DISCOVERY_PATH = "/api/v1/wrestling/discovery";
  const RECEPTION_SETTINGS_PATH = "/api/v1/reception/settings";
  /** The opt-in Wrestling flag as the brain last told us (`known` once it answered at all). */
  const wrestling = { enabled: false, rev: 0, known: false, pending: false, gen: 0 };
  /** The opt-in Community Reviews flag as the brain last told us (`known` once it answered at all). */
  const reception = { reviewsEnabled: false, rev: 0, known: false, pending: false };
  // Lights out lives between 5 PM and 4 AM, in minutes after midnight (Midnight is 0).
  const LIGHTS_OUT_FROM_MINS = 17 * 60;
  const LIGHTS_OUT_TO_MINS = 4 * 60;
  const LIGHTS_OUT_PRESETS = [21 * 60, 22 * 60, 22 * 60 + 30, 23 * 60, 23 * 60 + 30, 0];
  const DEFAULT_LIGHTS_OUT = 23 * 60;
  const LIGHTS_OUT_ERROR = "Pick a time between 5 PM and 4 AM";
  const LIGHTS_OUT_MARGIN_MINS = 10;
  const ENDS_BEFORE_BUCKET_MINS = 5;

  const inLightsOutWindow = (m) => Number.isInteger(m) && m >= 0 && m < 1440 && (m >= LIGHTS_OUT_FROM_MINS || m <= LIGHTS_OUT_TO_MINS);

  /** A lights-out value as the phone keeps it: null (Off), minutes in the window, or undefined when it is neither. */
  function lightsOutMinsFrom(value) {
    if (value === null) return null;
    if (!Number.isInteger(value)) return undefined;
    const mins = value === 1440 ? 0 : value;
    return inLightsOutWindow(mins) ? mins : undefined;
  }

  /** Evening order: 5 PM first, the small hours last. */
  const eveningOrder = (m) => (m <= LIGHTS_OUT_TO_MINS ? m + 1440 : m);

  /** "10:30 PM", or "Midnight" at 0 (the chip's own word). */
  const lightsOutLabel = (mins) => (mins === 0 ? "Midnight" : formatClockMins(mins));

  /** The phrase inside "Nothing ends before … tonight": "11", "10:30", "midnight". */
  function lightsOutPhrase(mins) {
    if (mins === 0) return "midnight";
    if (!Number.isInteger(mins)) return "lights out";
    const h12 = Math.floor(mins / 60) % 12 || 12;
    return mins % 60 ? `${h12}:${String(mins % 60).padStart(2, "0")}` : String(h12);
  }

  /** The household's Lights Out, shared with the TV through the brain; localStorage is only its offline cache. */
  const household = { lightsOut: readLightsOutCache(), rev: 0, pending: false, gen: 0 };

  function readLightsOutCache() {
    const raw = readPreference(LIGHTS_OUT_KEY);
    if (raw === null || raw === "") return DEFAULT_LIGHTS_OUT;
    if (raw === "off") return null;
    return lightsOutMinsFrom(Number(raw)) ?? DEFAULT_LIGHTS_OUT;
  }

  function writeLightsOutCache(mins) {
    writePreference(LIGHTS_OUT_KEY, mins === null ? "off" : String(mins));
  }

  const savedLightsOut = () => household.lightsOut;

  /** `{ lightsOut, rev }` from a household prefs reply or `household_prefs` event, or null when it carries no usable pref. */
  function householdPrefsFrom(raw) {
    if (!raw || typeof raw !== "object" || raw.lights_out_mins === undefined) return null;
    const lightsOut = lightsOutMinsFrom(raw.lights_out_mins);
    if (lightsOut === undefined) return null;
    return { lightsOut, rev: Number.isInteger(raw.rev) && raw.rev >= 0 ? raw.rev : null };
  }

  /** Adopts the brain's pref unless it is older than what we already hold; true when the value changed. */
  function applyHousehold(prefs, { fromEvent = false } = {}) {
    if (!prefs) return false;
    if (fromEvent) {
      if (household.pending) return false;
      const local = readLightsOutCache();
      const unmigrated = prefs.rev === 0 && readPreference(LIGHTS_OUT_SYNCED_KEY) === null && readPreference(LIGHTS_OUT_KEY) !== null && local !== DEFAULT_LIGHTS_OUT;
      if (unmigrated) return false;
    }
    if (prefs.rev !== null && prefs.rev < household.rev) return false;
    if (prefs.rev !== null) household.rev = prefs.rev;
    writeLightsOutCache(prefs.lightsOut);
    if (prefs.lightsOut === household.lightsOut) return false;
    household.lightsOut = prefs.lightsOut;
    refreshLightsOutShelves();
    renderPreferences();
    return true;
  }

  /** One user choice: shown and cached now, then told to the brain (retried on the next connect if it can't be). */
  function commitLightsOut(mins) {
    household.lightsOut = mins;
    household.pending = true;
    writeLightsOutCache(mins);
    renderPreferences();
    return pushLightsOut();
  }

  async function pushLightsOut() {
    const mins = household.lightsOut;
    try {
      const res = await apiJson(HOUSEHOLD_PREFS_PATH, { method: "POST", body: { lights_out_mins: mins }, includeSetupToken: false, timeoutMs: 12000 });
      // A newer choice is already on its way; this reply is about an old one.
      if (household.lightsOut !== mins) return;
      household.pending = false;
      applyHousehold(householdPrefsFrom(res));
    } catch { /* offline: the cache holds it and the next connect resends */ }
  }

  /** On connect: adopt the household's pref, or hand the brain this phone's older choice once. */
  async function loadHousehold() {
    const gen = ++household.gen;
    try {
      const res = await getJson(HOUSEHOLD_PREFS_PATH);
      if (gen !== household.gen) return;
      const prefs = householdPrefsFrom(res);
      if (!prefs) return;
      if (household.pending) {
        await pushLightsOut();
        return;
      }
      const local = readLightsOutCache();
      const hadChoice = readPreference(LIGHTS_OUT_KEY) !== null && local !== DEFAULT_LIGHTS_OUT;
      const migrate = res.is_default === true && hadChoice && readPreference(LIGHTS_OUT_SYNCED_KEY) === null;
      writePreference(LIGHTS_OUT_SYNCED_KEY, "1");
      if (!migrate) {
        applyHousehold(prefs);
        return;
      }
      const posted = await apiJson(HOUSEHOLD_PREFS_PATH, {
        method: "POST",
        body: { lights_out_mins: local, only_if_default: true },
        includeSetupToken: false,
        timeoutMs: 12000,
      });
      if (gen !== household.gen) return;
      applyHousehold(householdPrefsFrom(posted) || { lightsOut: local, rev: prefs.rev });
    } catch { /* the cache stands in until the brain answers */ }
  }

  /**
   * Minutes a film may run to end ten minutes before lights out; the same
   * arithmetic as `velvet_proto::ends_before_budget`. Before 05:00 is still
   * the same evening. Bucketed to five minutes; null when under 30 remain.
   */
  function endsBeforeBudget(nowMins, lightsOutMins) {
    const evening = (m) => (m < 5 * 60 ? m + 24 * 60 : m);
    const left = evening(lightsOutMins) - evening(nowMins) - LIGHTS_OUT_MARGIN_MINS;
    if (!Number.isFinite(left) || left < 0) return null;
    const budget = Math.floor(left / ENDS_BEFORE_BUCKET_MINS) * ENDS_BEFORE_BUCKET_MINS;
    return budget >= 30 ? Math.min(budget, 600) : null;
  }

  /** The Ends Before feed for one pick, or null when nothing could finish tonight. */
  function tonightFeedFor(lightsOutMins, nowMins) {
    if (lightsOutMins === null) return null; // Off: no Ends Before at all
    const budget = endsBeforeBudget(nowMins, lightsOutMins);
    return budget === null ? null : `tonight:fits:movies:${budget}`;
  }

  const minutesOfDay = (date) => date.getHours() * 60 + date.getMinutes();

  /** "10:12 PM" for minutes after midnight (wraps past 24:00), as the TV writes it. */
  function formatClockMins(total) {
    const mins = ((Math.floor(total) % 1440) + 1440) % 1440;
    const h24 = Math.floor(mins / 60);
    const h12 = h24 % 12 || 12;
    return `${h12}:${String(mins % 60).padStart(2, "0")} ${h24 < 12 ? "AM" : "PM"}`;
  }

  /** One short muted reason under a Tonight poster, or null off the Tonight shelves. */
  function tonightReason(feed, item, nowMins) {
    if (typeof feed !== "string" || !feed.startsWith("tonight:") || !item || typeof item !== "object") return null;
    if (feed === TONIGHT_MINISERIES) {
      const episodes = positiveInt(item.run?.episodes);
      if (!episodes) return null;
      const total = formatRuntime(item.run.total_mins);
      return [`${episodes} episode${episodes === 1 ? "" : "s"}`, total].filter(Boolean).join(" · ");
    }
    const runtime = positiveInt(item.runtime_mins);
    if (!runtime) return null;
    if (feed === TONIGHT_UNDER_95) return `Runs ${formatRuntime(runtime)}`;
    return `Ends at ${formatClockMins(nowMins + runtime)}`;
  }

  /**
   * `RemoteEvent::PlayMedia` fields for a title, one episode, or one exact
   * print. An episode is only sent with its season, and a season only with an
   * episode: the TV resumes (or starts at the beginning) when both are null.
   */
  function playFields(target) {
    const u16 = (n) => (Number.isInteger(n) && n >= 0 && n <= 65535 ? n : null);
    const season = u16(target?.season);
    const episode = u16(target?.episode);
    const pair = season !== null && episode !== null && episode > 0;
    const fields = {
      media_id: typeof target?.mediaId === "string" ? target.mediaId : "",
      season: pair ? season : null,
      episode: pair ? episode : null,
      stream_id: cleanString(target?.streamId),
    };
    if (fields.season === 0 && u16(target.containerSeason) > 0) fields.display_season = target.containerSeason;
    if (target?.seasonPick) fields.season_pick = target.seasonPick;
    // An explicit start (the viewer chose Resume or Start from beginning on the phone) means
    // the TV plays from there and never asks again. Absent, the TV keeps its own bookmark.
    if (Number.isFinite(target?.startSecs) && target.startSecs >= 0) fields.start_secs = Math.round(target.startSecs * 1000) / 1000;
    return fields;
  }

  function tvName() {
    const device = activeDevice();
    return device && device.online ? device.name : null;
  }

  function playLabel(prefix = "Play") {
    const name = tvName();
    return name ? `${prefix} on ${name}` : `${prefix} on ${hereNoun(hereScreen.form)}`;
  }

  /**
   * A label that names the TV ("Play on Living Room · S02 · E05"). It is
   * rewritten whenever the active TV changes, so a button never names a TV
   * other than the one `send` targets. `aria: true` writes aria-label instead.
   */
  function tvLabel(node, { prefix = "Play", lead = "", suffix = "", aria = false } = {}) {
    node.dataset.tvPrefix = prefix;
    node.dataset.tvLead = lead;
    node.dataset.tvSuffix = suffix;
    if (aria) node.dataset.tvAria = "true";
    else delete node.dataset.tvAria;
    writeTvLabel(node);
    return node;
  }

  function writeTvLabel(node) {
    const text = `${node.dataset.tvLead || ""}${playLabel(node.dataset.tvPrefix || "Play")}${node.dataset.tvSuffix || ""}`;
    if (node.dataset.tvAria === "true") node.setAttribute("aria-label", text);
    else {
      setText(node, text);
      // Too tight for the TV's name: shorten it, so the episode number is never the part that is cut.
      if (node.dataset.tvFit === "true" && node.scrollWidth > node.clientWidth) setText(node, shortTvLabel(node));
    }
  }

  /** "Play on Living Room Fire TV · S01 · E04" becomes "Play on TV · S1 E4". */
  function shortTvLabel(node) {
    const suffix = (node.dataset.tvSuffix || "").replace(/S0*(\d+) · E0*(\d+)/, "S$1 E$2");
    return `${node.dataset.tvPrefix || "Play"}${tvName() ? " on TV" : ""}${suffix}`;
  }

  window.addEventListener("resize", () => {
    const label = $("title-play-label");
    if (label.dataset.tvPrefix !== undefined && !label.closest?.("[data-sent]")) writeTvLabel(label);
  });

  let labelledTvId = null;
  let tvLabelChangedAt = -Infinity;
  const TV_SWITCH_GRACE_MS = 1500;

  function refreshTvLabels() {
    const device = activeDevice();
    const id = device && device.online ? device.id : null;
    if (id === labelledTvId) return;
    const hadTv = labelledTvId !== null;
    labelledTvId = id;
    if (hadTv && id !== null) tvLabelChangedAt = performance.now();
    for (const node of document.querySelectorAll("[data-tv-prefix]")) {
      // A "Sent" flash restores its own label when it ends.
      if (node.closest?.("[data-sent]")) continue;
      writeTvLabel(node);
    }
    syncNoTv();
    // Prints are ranked for one TV; re-rank for the new one.
    if ($("title-sheet").open || $("prints-sheet").open) updatePrintsTarget();
  }

  /**
   * With zero TVs online, Play buttons stay active and play directly on this phone or
   * computer via `POST /api/v1/watch`. When a TV IS online, a secondary "Watch here"
   * button in Title Detail still offers direct browser playback in one tap.
   */
  function syncNoTv() {
    const online = Boolean(activeDevice()?.online);
    for (const button of document.querySelectorAll(".btn-play")) {
      button.removeAttribute("aria-disabled");
    }
    for (const hint of document.querySelectorAll(".no-tv-hint")) {
      hint.hidden = true;
    }
    const watchHereBtn = $("title-watch-here");
    if (watchHereBtn) {
      watchHereBtn.hidden = !online || !detail.primaryTarget;
      setText($("title-watch-here-label"), `Watch on ${hereNoun(hereScreen.form)}`);
    }
  }

  let returnTimer = 0;

  /**
   * After the main Play, hand the viewer back to the remote: pause, seek,
   * D-pad. Anything the viewer does first (opens a sheet, switches tabs,
   * closes the sheet) cancels it, so it never closes something new.
   */
  function returnToRemote() {
    cancelReturnToRemote();
    returnTimer = setTimeout(() => {
      returnTimer = 0;
      for (const id of ["connection-sheet", "resume-sheet", "prints-sheet", "title-sheet", "collection-sheet", "search-sheet", "setup-sheet"]) {
        const dialog = $(id);
        if (dialog.open) dialog.close();
      }
      setMode("remote");
    }, 700);
  }

  function cancelReturnToRemote() {
    clearTimeout(returnTimer);
    returnTimer = 0;
  }

  const sentTimers = new WeakMap(); // button -> pending "Sent" reset

  /** Ends a "Sent" flash now: cancels its timer and restores the live label. */
  function clearSent(button) {
    clearTimeout(sentTimers.get(button));
    sentTimers.delete(button);
    if (!button.dataset.sent) return;
    delete button.dataset.sent;
    const node = button.querySelector(".btn-label");
    if (!node) return;
    if (node.dataset.tvPrefix !== undefined) writeTvLabel(node);
    else setText(node, node.dataset.idle || "");
  }

  function flashSent(button, label) {
    // Only the label span changes; the icon and the node ids inside stay put.
    clearSent(button);
    const node = button.querySelector(".btn-label");
    button.dataset.sent = "true";
    if (node) setText(node, label);
    sentTimers.set(button, setTimeout(() => clearSent(button), 2400));
  }

  function playOnTv(target, button = null) {
    haptic(14);
    const fields = playFields(target);
    if (!fields.media_id) return false;
    // The device list already identifies the viewer, even before the first
    // roster succeeds. Only a known pre-profile Brain needs the legacy shape.
    if (profiles.supported !== false) fields.viewer_id = profiles.id;
    refreshTvLabels();
    // The active TV just changed under the viewer's thumb: the label they read
    // may have named the old one. Ask for a second, informed tap.
    if (performance.now() - tvLabelChangedAt < TV_SWITCH_GRACE_MS && activeDevice()?.online) {
      toast(`Now playing to ${activeDevice().name}. Tap again to play.`);
      tvLabelChangedAt = -Infinity;
      return false;
    }
    if (!send("play_media", fields)) return false;
    toast(`Playing on ${activeDevice().name}`);
    if (button) flashSent(button, "Sent");
    return true;
  }

  /** Poster with a typographic fallback: an initial on small rows, the title on tiles. */
  function posterNode(title, className = "poster", { fallback = "initial", width = 56, height = 84 } = {}) {
    const poster = element("div", className);
    poster.setAttribute("aria-hidden", "true");
    poster.append(
      fallback === "title"
        ? element("span", "poster-title", title.title)
        : element("span", "poster-initial", ([...(title.title || "")][0] || "").toUpperCase()),
    );
    const url = artworkUrl(title.poster);
    if (url) {
      const image = element("img");
      image.alt = "";
      image.setAttribute("loading", "lazy");
      image.setAttribute("decoding", "async");
      image.setAttribute("width", String(width));
      image.setAttribute("height", String(height));
      // The fallback stays underneath until the image loads; a missing poster keeps it.
      image.addEventListener("load", () => image.classList.add("loaded"), { once: true });
      image.addEventListener("error", () => image.remove(), { once: true });
      poster.append(image);
      image.src = url;
    }
    return poster;
  }

  function progressBar(pct) {
    const bar = element("span", "tile-progress");
    bar.setAttribute("aria-hidden", "true");
    const fill = element("span", "tile-progress-fill");
    fill.style.setProperty("--pct", `${Math.max(2, Math.min(100, pct))}%`);
    bar.append(fill);
    return bar;
  }

  /* ---------- Search & The Throw ---------- */

  const searchInput = $("search-input");
  let searchKind = "";
  let searchTimer = 0;
  let searchAbort = null;
  let shownQuery = "";

  /**
   * True when the search box holds something The Throw should read instead of
   * a title search: any http(s) link, a scheme-less link to a supported site,
   * or a bare IMDb id. The brain makes the final call; this only routes.
   */
  function looksLikeThrowInput(text) {
    if (typeof text !== "string") return false;
    const value = text.trim();
    if (!value || value.length > THROW_MAX_CHARS) return false;
    if (/(?:^|[^a-z0-9])tt\d{7,10}(?![a-z0-9])/i.test(value)) return true;
    if (/https?:\/\/\S/i.test(value)) return true;
    return /(?:^|[\s("'<])(?:www\.|m\.)?(?:imdb\.com|themoviedb\.org|anilist\.co|myanimelist\.net|letterboxd\.com|boxd\.it)\//i.test(value);
  }

  // Text shared from another app is only read for a link. Plain prose waits
  // for an explicit Search, so it is never forwarded as `?q=` on its own.
  let sharedInput = null; // "prefilled" until explicit Search, "submitted" if waiting for the first room
  let initialRoom = "devices";

  // The URL is scrubbed and the sheet shown immediately, but the first
  // device list and its roster determine whose results we may request.
  function bindInitialShare() {
    if (initialRoom !== "profiles" || profiles.pending) return;
    initialRoom = "ready";
    if (!sharedInput || !$("search-sheet").open) return;
    if (sharedInput === "submitted") sharedInput = null;
    else if (!looksLikeThrowInput(searchInput.value)) return;
    runSearch();
  }

  function openSearch(prefill = null) {
    openSheet($("search-sheet"));
    if (typeof prefill === "string") {
      searchInput.value = prefill;
      sharedInput = "prefilled";
      searchInput.blur();
      if (looksLikeThrowInput(prefill)) {
        if (initialRoom === "ready") scheduleSearch(0);
        else clearResults("Reading that link…");
      } else {
        invalidateSearch();
        clearResults("Tap Search to look this up.");
      }
      return;
    }
    sharedInput = null;
    searchInput.focus();
    searchInput.select();
  }
  for (const id of ["open-search", "browse-search"]) {
    $(id).addEventListener("click", () => {
      haptic();
      openSearch();
    });
  }

  function scheduleSearch(delay = SEARCH_DEBOUNCE_MS) {
    clearTimeout(searchTimer);
    if (sharedInput && initialRoom !== "ready") return;
    searchTimer = setTimeout(runSearch, delay);
  }

  /** Synchronously retires any in-flight text search so it can't paint later. */
  function invalidateSearch() {
    clearTimeout(searchTimer);
    searchAbort?.abort();
    searchAbort = null;
  }

  function clearResults(message) {
    shownQuery = "";
    searchView.hops = [];
    renderSearchHops([]);
    $("results").replaceChildren();
    $("show-on-tv").hidden = true;
    $("search-retry").hidden = true;
    setText($("search-status"), message);
  }

  function runSearch() {
    const query = searchInput.value.trim();
    searchAbort?.abort();
    searchAbort = null;
    if (query.length > THROW_MAX_CHARS) {
      // Far too long for a title, and never sent along as `?q=`.
      hideThrow();
      clearResults("That’s a lot of text. Paste just the link.");
      return;
    }
    if (looksLikeThrowInput(query)) {
      clearResults("");
      runThrow(query);
      return;
    }
    hideThrow();
    if (query.length < 2) {
      clearResults(SEARCH_HINT);
      return;
    }
    runTextSearch(query);
  }

  const RECALL_GRACE_MS = 400;

  function recallOrGrace(recall) {
    let timer = 0;
    return Promise.race([recall, new Promise((resolve) => { timer = setTimeout(resolve, RECALL_GRACE_MS); })])
      .finally(() => clearTimeout(timer));
  }

  /** What the search sheet currently shows: painted items (in order) and Entity Hops. */
  const searchView = { query: "", items: [], hops: [], painted: false };

  /**
   * Local-first: `/recall` answers from this brain's own graph in
   * milliseconds and paints first (works plus Entity Hops). `/search` then
   * appends what the provider knows; rows already on screen never move.
   */
  async function runTextSearch(query) {
    const abort = new AbortController();
    searchAbort = abort;
    Object.assign(searchView, { query, items: [], hops: [], painted: false });
    $("search-retry").hidden = true;
    setText($("search-status"), "Searching…");
    const live = () => abort === searchAbort;
    const wanted = (item) => item && typeof item === "object" && (!searchKind || item.kind === searchKind);
    const status = { local: "pending", remote: "pending", error: null };

    const paint = (items, hops = null) => {
      const merged = mergeSearchResults(searchView.items, items.filter(wanted));
      const fresh = merged.slice(searchView.items.length);
      const rows = fresh.map(resultRow).filter(Boolean);
      if (!searchView.painted && (rows.length || hops?.length)) {
        // The first answer replaces the last query's rows; later ones only append.
        searchView.painted = true;
        $("results").replaceChildren();
        renderSearchHops([]);
      }
      if (hops?.length) {
        searchView.hops = hops;
        renderSearchHops(hops);
      }
      if (rows.length) {
        searchView.items = merged;
        $("results").append(...rows);
        shownQuery = query;
        $("show-on-tv").hidden = false;
      }
    };

    const settle = () => {
      if (!live()) return;
      const count = searchView.items.length;
      const counted = `${count} result${count === 1 ? "" : "s"}`;
      if (status.remote === "pending") {
        if (count) setText($("search-status"), `${counted} · Looking further…`);
        return;
      }
      if (status.local === "pending" && !count && !searchView.hops.length && !status.error && !status.blocked) return;
      if (status.blocked && !count && !searchView.hops.length) {
        clearResults(status.blocked);
        $("search-retry").hidden = true;
        return;
      }
      if (status.error) {
        if (count || searchView.hops.length) {
          setText($("search-status"), count ? `${counted} · Couldn’t search further.` : "Couldn’t search further.");
        } else {
          clearResults(`Search failed (${status.error}).`);
        }
        $("search-retry").hidden = false;
        return;
      }
      if (!count && !searchView.hops.length) {
        clearResults(`Nothing found for “${query}”.`);
        return;
      }
      setText($("search-status"), count ? counted : "");
    };

    const recall = getJson(`/api/v1/recall?${new URLSearchParams({ q: query })}`, abort.signal)
      .then((res) => {
        if (!live()) return;
        paint(Array.isArray(res?.works) ? res.works : [], entityHops(res?.entities));
      })
      // An older brain has no `/recall`; the provider search still answers.
      .catch(() => {})
      .finally(() => {
        status.local = "done";
        settle();
      });

    const params = new URLSearchParams({ q: query });
    if (searchKind) params.set("kind", searchKind);
    try {
      const items = await getJson(`/api/v1/search?${params}`, abort.signal);
      if (!live()) return;
      if (!Array.isArray(items)) throw new Error("Unexpected response");
      // Local rows paint first even when the provider happens to answer
      // sooner; a stalled recall only holds the provider back briefly.
      await recallOrGrace(recall);
      if (!live()) return;
      paint(items.filter((item) => item && item.id));
    } catch (error) {
      if (!live()) return;
      await recallOrGrace(recall);
      if (!live()) return;
      if (isContentBlockedError(error)) status.blocked = contentBlockedMessage(error);
      else status.error = error.message || "error";
    }
    status.remote = "done";
    settle();
  }

  /** Entity Hop rows above the results: "DIRECTOR  Denis Villeneuve  6 titles". */
  function renderSearchHops(hops) {
    const list = $("search-hops");
    list.hidden = hops.length === 0;
    list.replaceChildren(...hops.map((hop) => {
      const row = element("li");
      const open = element("button", "hop-open");
      open.type = "button";
      open.setAttribute("aria-haspopup", "dialog");
      const text = element("span", "hop-text");
      text.append(element("span", "conn-role", hop.noun.toUpperCase()), element("span", "hop-name", hop.name));
      open.append(text);
      if (hop.kind === "person" && hop.titles >= MIN_CONNECTION_TITLES) open.append(element("span", "hop-count", `${hop.titles} titles`));
      open.addEventListener("click", () => {
        haptic();
        openConnection(hop);
      });
      row.append(open);
      return row;
    }));
  }

  function playButton(title, className = "play-on-tv", label = "Play") {
    const play = element("button", className);
    play.type = "button";
    const text = element("span", "btn-label", label);
    text.dataset.idle = label;
    play.append(text);
    tvLabel(play, { suffix: `: ${title.title}`, aria: true });
    play.addEventListener("click", (event) => {
      event.stopPropagation();
      // Null season/episode: the TV resumes where you were, or starts at S1 E1.
      // With no TV online, Play Here starts directly on this screen (#76).
      if (activeDevice()?.online) playOnTv({ mediaId: title.mediaId }, play);
      else watchHereTitle({ mediaId: title.mediaId, title: title.title, kind: title.kind, year: title.year, poster: title.poster }, { button: play });
    });
    return play;
  }

  /** A row whose title opens the detail sheet and whose button plays on the TV. */
  function titleRow(title, { onOpen = null, play = true } = {}) {
    const row = element("li");
    const open = element("button", "result-open");
    open.type = "button";
    const text = element("span", "result-text");
    text.append(element("span", "result-title", title.title), element("span", "result-meta", titleMeta(title)));
    open.append(posterNode(title), text);
    open.addEventListener("click", () => {
      haptic();
      (onOpen || openTitle)(title);
    });
    row.append(open);
    if (play) row.append(playButton(title));
    return row;
  }

  function resultRow(item) {
    const title = titleFromItem(item);
    if (!title) return null;
    cacheMedia(title.mediaId, item);
    return titleRow(title);
  }

  let throwAbort = null;
  let throwGen = 0;

  function hideThrow() {
    clearSentWithin($("throw-card"));
    throwAbort?.abort();
    throwAbort = null;
    throwGen++;
    const card = $("throw-card");
    card.hidden = true;
    card.replaceChildren();
  }

  /** Sanitizes a ThrowResolveResponse into what the Throw Card renders. */
  function throwView(res) {
    const u16 = (n) => (Number.isInteger(n) && n >= 0 && n <= 65535 ? n : null);
    const source = typeof res?.source === "string" && Object.hasOwn(SOURCE_LABEL, res.source) ? res.source : null;
    const primary = titleFromItem(res?.primary);
    const candidates = (Array.isArray(res?.candidates) ? res.candidates : [])
      .map(titleFromItem)
      .filter((t) => t && (!primary || t.mediaId !== primary.mediaId))
      .slice(0, 8);
    return {
      recognized: res?.recognized === true,
      source,
      sourceLabel: source ? SOURCE_LABEL[source] : null,
      primary,
      season: primary ? u16(res?.season) : null,
      episode: primary ? u16(res?.episode) : null,
      candidates,
      note: cleanString(res?.note)?.slice(0, 280) || null,
    };
  }

  async function runThrow(input) {
    throwAbort?.abort();
    const abort = new AbortController();
    throwAbort = abort;
    const gen = ++throwGen;
    const card = $("throw-card");
    card.hidden = false;
    card.dataset.state = "loading";
    card.replaceChildren(element("p", "throw-loading", "Reading that link…"));
    try {
      const res = await apiJson("/api/v1/throw/resolve", {
        method: "POST",
        body: { input: input.slice(0, THROW_MAX_CHARS) },
        signal: abort.signal,
        timeoutMs: 20000,
        includeSetupToken: false,
      });
      if (gen !== throwGen) return;
      const view = throwView(res);
      if (!view.recognized && !view.note) {
        // Not a link after all (the brain decides): search the words instead,
        // unless they were shared in, which waits for an explicit Search.
        hideThrow();
        if (sharedInput) clearResults("No link in that. Tap Search to look it up by name.");
        else runTextSearch(input);
        return;
      }
      renderThrowCard(view);
    } catch (error) {
      if (gen !== throwGen) return;
      card.dataset.state = "error";
      const retry = element("button", "text-button", "Try again");
      retry.type = "button";
      retry.addEventListener("click", () => {
        haptic();
        runThrow(input);
      });
      const message = error?.status === 413
        ? "That’s a lot of text. Paste just the link."
        : error?.status === 429
          ? "Velvet is reading a few links already. Try again in a moment."
          : "Couldn’t reach your Velvet Brain to read that link.";
      card.replaceChildren(element("p", "throw-note", message), retry);
    }
  }

  function renderThrowCard(view) {
    const card = $("throw-card");
    clearSentWithin(card);
    card.dataset.state = view.primary ? "found" : "note";
    const nodes = [];
    const eyebrow = element("p", "eyebrow throw-source");
    eyebrow.append(svgIcon("i-link"), element("span", "", view.sourceLabel ? `From ${view.sourceLabel}` : "Link"));
    nodes.push(eyebrow);

    if (view.primary) {
      const title = view.primary;
      const main = element("div", "throw-main");
      const text = element("div", "throw-text");
      const heading = element("h3", "throw-title", title.title);
      text.append(heading, element("p", "result-meta", titleMeta(title)));
      const tag = formatEpisodeTag(view.season, view.episode);
      if (tag && title.kind !== "movie") text.append(element("span", "ep-pill", tag));
      main.append(posterNode(title, "poster throw-poster", { width: 96, height: 144 }), text);
      nodes.push(main);

      const target = { mediaId: title.mediaId, season: view.season, episode: view.episode };
      const hasEpisode = playFields(target).episode !== null;
      const play = element("button", "btn-play");
      play.type = "button";
      play.append(svgIcon("i-play"), tvLabel(element("span", "btn-label"), { suffix: hasEpisode ? ` · ${formatEpisodeTag(view.season, view.episode)}` : "" }));
      play.addEventListener("click", () => {
        if (activeDevice()?.online) {
          if (playOnTv(target, play)) returnToRemote();
        } else {
          watchHereTitle({ ...target, title: title.title, kind: title.kind, year: title.year, poster: title.poster }, { button: play });
        }
      });
      const more = element("button", "btn-secondary throw-more");
      more.type = "button";
      more.append(svgIcon("i-sources"), element("span", "", title.kind === "movie" ? "Details and sources" : "Pick episode or source"));
      more.addEventListener("click", () => {
        haptic();
        openTitle(title, { season: view.season, episode: view.episode });
      });
      const actions = element("div", "throw-actions");
      actions.append(play, more);
      if (view.note) nodes.push(element("p", "throw-note", view.note));
      nodes.push(actions, element("p", "title-hint no-tv-hint"));
    } else if (view.note) nodes.push(element("p", "throw-note", view.note));
    if (view.candidates.length) {
      nodes.push(element("h4", "rail-heading", view.primary ? "Other matches" : "Did you mean"));
      const list = element("ul", "results throw-candidates");
      for (const candidate of view.candidates) {
        list.append(titleRow(candidate, {
          // One Play on the card: a candidate is picked first, then played.
          play: false,
          onOpen: (picked) => {
            // Promote the pick to the card: one tap, then Play.
            const rest = [view.primary, ...view.candidates].filter((t) => t && t.mediaId !== picked.mediaId);
            renderThrowCard({ ...view, primary: picked, season: null, episode: null, candidates: rest, note: null });
          },
        }));
      }
      nodes.push(list);
    }
    card.replaceChildren(...nodes);
    syncNoTv();
  }

  /** Ends any "Sent" flash inside a container (a closed sheet, a replaced card). */
  function clearSentWithin(container) {
    for (const button of container.querySelectorAll("[data-sent]")) clearSent(button);
  }

  $("search-sheet").addEventListener("close", () => {
    cancelReturnToRemote();
    clearSentWithin($("search-sheet"));
  });

  searchInput.addEventListener("input", () => {
    sharedInput = null;
    // Older requests are for text that is gone; retire them before the debounce.
    searchAbort?.abort();
    searchAbort = null;
    // The card describes text that just changed; never leave it actionable.
    hideThrow();
    scheduleSearch(looksLikeThrowInput(searchInput.value) ? THROW_DEBOUNCE_MS : SEARCH_DEBOUNCE_MS);
  });
  $("search-form").addEventListener("submit", (event) => {
    event.preventDefault();
    if (sharedInput && initialRoom !== "ready") {
      sharedInput = "submitted";
      clearResults("Searching…");
    } else {
      sharedInput = null;
      scheduleSearch(0);
    }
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

  /* ---------- Title detail: episodes, unified anime seasons, prints ---------- */

  const titleSheet = $("title-sheet");
  const detail = {
    gen: 0,
    abort: null,
    title: null,
    item: null,
    mode: "movie", // "movie" | "series" | "work"
    seasons: [], // [{ key, label, season?, workId?, mediaId?, kind?, units? }]
    seasonKey: null,
    episodes: [],
    selectedKey: null,
    hint: { mediaId: null, workId: null, season: null, episode: null },
    primaryTarget: null,
    unitsNext: null,
    printsGen: 0,
    printsAbort: null,
    printsKey: null,
    printsDest: "tv", // "tv" | "here" (automatically "here" when zero TVs are online)
    seasonGen: 0,
    seasonAbort: null,
  };

  /** Drops any print list and in-flight print lookup; their rows can no longer play. */
  function invalidatePrints() {
    detail.printsAbort?.abort();
    detail.printsAbort = null;
    detail.printsGen++;
    detail.printsKey = null;
    $("print-list").replaceChildren();
    setText($("prints-status"), "");
    $("prints-retry").hidden = true;
  }

  /** Series seasons as pills, specials last. */
  function seasonPillsFromSeries(res) {
    const seasons = (Array.isArray(res?.seasons) ? res.seasons : [])
      .filter((s) => Number.isInteger(s?.season_number) && s.season_number >= 0 && (s.episode_count ?? 1) > 0)
      .map((s) => ({
        key: `s${s.season_number}`,
        season: s.season_number,
        label: s.season_number === 0 ? "Specials" : cleanString(s.name) && !/^season \d+$/i.test(s.name.trim()) ? s.name.trim() : `Season ${s.season_number}`,
      }));
    return [...seasons.filter((s) => s.season > 0), ...seasons.filter((s) => s.season === 0)];
  }

  /** Velvet's unified AniList franchise seasons (the spine) as pills, specials last. */
  function seasonPillsFromWork(res) {
    const parts = (Array.isArray(res?.spine) ? res.spine : [])
      .filter((entry) => positiveInt(entry?.work_id))
      .map((entry, index) => ({
        key: `w${entry.work_id}`,
        workId: entry.work_id,
        mediaId: cleanString(entry.media_id) || `work:${entry.work_id}`,
        kind: entry.entity_kind === "movie" ? "movie" : "anime",
        // An AniList special is a part of its own, not a show's Season 0.
        standalone: entry.entity_kind === "special",
        label: cleanString(entry.label) || cleanString(entry.title) || `Part ${index + 1}`,
        // A spine film is its own title: prints must never borrow the parent's.
        title: cleanString(entry.title) || cleanString(entry.label) || null,
        year: positiveInt(entry.year),
        units: Number.isInteger(entry.episode_count) ? entry.episode_count : null,
        optional: entry.is_optional === true,
      }));
    const root = positiveInt(res?.work_id);
    return root && positiveInt(res?.specials_count)
      ? [...parts, { key: "specials", specials: true, season: 0, label: "Specials", kind: "anime", listedBy: root }]
      : parts;
  }

  function episodeFromSeries(ep, mediaId) {
    if (!Number.isInteger(ep?.season) || !Number.isInteger(ep?.episode)) return null;
    return {
      key: `s${ep.season}e${ep.episode}`,
      // The season pill already says which season; the row only needs the number.
      tag: ep.season === 0 ? `SP${String(ep.episode).padStart(2, "0")}` : `E${String(ep.episode).padStart(2, "0")}`,
      label: formatEpisodeTag(ep.season, ep.episode),
      title: cleanString(ep.title) || `Episode ${ep.episode}`,
      overview: cleanString(ep.overview) || "",
      still: cleanString(ep.still_path),
      runtime: positiveInt(ep.runtime_mins),
      airDate: cleanString(ep.air_date),
      aired: !ep.air_date || ep.air_date <= new Date().toISOString().slice(0, 10),
      rating: episodeRating(ep.rating),
      hasProgress: Boolean(ep.progress && typeof ep.progress === "object"),
      ...progressFrom(ep.progress, ep.runtime_mins),
      target: { mediaId, season: ep.season, episode: ep.episode, kind: "series",
        ...(ep.display_season ? { containerSeason: ep.display_season } : {}) },
    };
  }

  // Native works play by their own media id and work-relative unit.
  function workTarget(part, unit) {
    return part.kind === "movie"
      ? { mediaId: part.mediaId, season: null, episode: null, kind: "movie", workId: part.workId, title: part.title, year: part.year }
      : { mediaId: part.mediaId, season: 1, episode: unit, kind: "anime", workId: part.workId, unit };
  }

  /** `SP01`. A part's second show numbers its specials from 10001, its third from 20001. */
  const specialTag = (unit) => `SP${String(unit % 10000).padStart(2, "0")}`;

  /** A Season 0 episode belongs to the part its `work_id` names, whichever list it is in. */
  function specialTarget(unit, part) {
    const workId = positiveInt(unit.work_id) || part.workId;
    const host = detail.seasons.find((s) => s.workId === workId);
    return { mediaId: host?.mediaId || `work:${workId}`, season: 0, episode: unit.unit, kind: "anime", workId, unit: unit.unit };
  }

  function episodeFromUnit(unit, part) {
    if (!positiveInt(unit?.unit)) return null;
    const movie = part.kind === "movie";
    const special = !movie && (part.specials || (unit.unit_kind === "special" && !part.standalone));
    const target = special ? specialTarget(unit, part) : workTarget(part, unit.unit);
    const number = special ? specialTag(unit.unit) : `E${String(unit.unit).padStart(2, "0")}`;
    return {
      key: `w${target.workId}${special ? "s" : "u"}${unit.unit}`,
      tag: movie ? "Film" : number,
      label: movie ? part.label : `${part.label} · ${number}`,
      title: cleanString(unit.title) || (movie ? part.label : `Episode ${unit.unit}`),
      overview: cleanString(unit.overview) || "",
      still: cleanString(unit.still_path),
      runtime: positiveInt(unit.runtime_mins),
      airDate: cleanString(unit.air_date),
      aired: unit.is_aired !== false,
      rating: episodeRating(unit.rating),
      hasProgress: Boolean(unit.progress && typeof unit.progress === "object"),
      ...progressFrom(unit.progress, unit.runtime_mins),
      target,
    };
  }

  /**
   * Short episode tag for a spine part, so the CTA never ellipsizes the
   * number: "Season 2" → "S02 · E04", a short name keeps it, a long one
   * yields to the number (the selected season pill names the part).
   */
  function partEpisodeTag(part, unit) {
    const pad = (n) => String(n).padStart(2, "0");
    const season = /^season (\d{1,3})$/i.exec(part.label || "");
    if (season) return `S${pad(Number(season[1]))} · E${pad(unit)}`;
    return (part.label || "").length <= 12 ? `${part.label} · E${pad(unit)}` : `E${pad(unit)}`;
  }

  function setPlayCta(target, { prefix = "Play", suffix = "" } = {}) {
    detail.primaryTarget = target;
    $("title-play-label").dataset.tvFit = "true";
    tvLabel($("title-play-label"), { prefix, suffix });
    tvLabel($("title-play"), { prefix, suffix: `${suffix}: ${detail.title?.title || ""}`, aria: true });
    updatePrintsTarget();
  }

  function renderTitleHeader(title) {
    setText($("title-heading"), title.title);
    setText($("title-kicker"), KIND_LABEL[title.kind] || "");
    const hasLedger = Boolean(detail.reception?.scores?.items?.length);
    setText(
      $("title-meta"),
      [title.year, formatRuntime(title.runtime), title.genres.join(", ") || null, hasLedger ? null : titleScore(title, true)]
        .filter(Boolean)
        .join(" · "),
    );
    const overview = $("title-overview");
    setText(overview, title.overview);
    overview.hidden = !title.overview;
    const posterSlot = $("title-poster");
    posterSlot.replaceChildren(...posterNode(title, "poster", { width: 92, height: 138 }).childNodes);
    // A film part-way through shows how far, as its poster does on a shelf.
    if (title.kind === "movie" && !title.watched && Number.isFinite(title.progressPct) && title.progressPct > 1) {
      posterSlot.append(progressBar(title.progressPct));
    }
    renderTitleWatched();
    renderTitleSaved();
    renderTitleExtraActions(title);
    const backdrop = $("title-backdrop");
    const url = artworkUrl(title.backdrop);
    const hero = $("title-hero");
    if (url && backdrop.dataset.src !== url) {
      backdrop.dataset.src = url;
      backdrop.hidden = true;
      backdrop.onload = () => {
        backdrop.hidden = false;
        hero.dataset.hasArt = "true";
      };
      backdrop.onerror = () => {
        backdrop.hidden = true;
        hero.dataset.hasArt = "false";
      };
      backdrop.src = url;
    } else if (!url) {
      backdrop.onload = null;
      backdrop.onerror = null;
      delete backdrop.dataset.src;
      backdrop.removeAttribute("src");
      backdrop.hidden = true;
      hero.dataset.hasArt = "false";
    }
  }

  function mergeTitle(base, item) {
    const fresh = titleFromItem(item);
    if (!fresh) return base;
    return {
      ...base,
      mediaId: resolvedMediaId(base.mediaId, fresh.mediaId),
      title: fresh.title !== "Untitled" ? fresh.title : base.title,
      year: fresh.year ?? base.year,
      poster: fresh.poster || base.poster,
      backdrop: fresh.backdrop || base.backdrop,
      overview: fresh.overview || base.overview,
      runtime: fresh.runtime ?? base.runtime,
      rating: fresh.ratingSource || fresh.rating !== null ? fresh.rating : base.rating,
      ratingSource: fresh.ratingSource || fresh.rating !== null ? fresh.ratingSource : base.ratingSource,
      genres: fresh.genres.length ? fresh.genres : base.genres,
      ids: fresh.ids || base.ids,
      workId: base.workId || fresh.workId,
      // The detail fetch is the authority on the bookmark, including "none any more".
      ...(Object.hasOwn(item, "progress")
        ? { progressPct: fresh.progressPct, progressSecs: fresh.progressSecs, progressDurationSecs: fresh.progressDurationSecs, watched: fresh.watched }
        : {}),
      // Details omit false. A save or Radar enrollment since the request
      // started wins over that earlier snapshot.
      saved: detail.savedOverride ?? fresh.saved,
    };
  }

  function openTitle(title, hint = {}) {
    if (!title) return;
    if (isCollection(title.mediaId)) {
      openCollection(title);
      return;
    }
    detail.abort?.abort();
    detail.seasonAbort?.abort();
    if ($("resume-sheet").open) $("resume-sheet").close();
    if ($("prints-sheet").open) $("prints-sheet").close();
    if ($("reviews-sheet")?.open) $("reviews-sheet").close();
    invalidatePrints();
    clearSent($("title-play"));
    const abort = new AbortController();
    const gen = ++detail.gen;
    Object.assign(detail, {
      abort,
      title,
      item: null,
      reception: null,
      receptionLoading: false,
      revealedSpoilers: new Set(),
      reviewsTab: "full",
      mode: title.kind === "movie" ? "movie" : title.kind === "anime" ? "work" : "series",
      seasons: [],
      seasonKey: null,
      episodes: [],
      selectedKey: null,
      unitsNext: null,
      pinnedPack: null,
      workAudioMode: null,
      activeWorkId: null,
      radarEpisode: null,
      radarNote: "",
      acknowledgedRadar: null,
      refreshSavedOnClose: false,
      savedOverride: null,
      printsKey: null,
      hint: {
        mediaId: cleanString(hint.media_id), workId: positiveInt(hint.work_id),
        season: Number.isInteger(hint.season) ? hint.season : null,
        containerSeason: positiveInt(hint.display_season),
        episode: positiveInt(hint.unit) || positiveInt(hint.episode),
      },
    });
    renderTitleHeader(title);
    // A Saved card can use a different alias from the monitored work. Keep
    // Play and Sources on the arrival even before the detail request returns.
    const mediaId = detail.hint.mediaId || title.mediaId;
    const native = detail.hint.workId && !tmdbIdOf(mediaId);
    const hinted = playFields({
      mediaId, season: detail.hint.season ?? (native && title.kind !== "movie" ? 1 : null),
      episode: detail.hint.episode ?? (hint.mode === "season" ? 1 : null),
    });
    setPlayCta(
      { mediaId, season: hinted.season, episode: hinted.episode, kind: title.kind,
        containerSeason: detail.hint.containerSeason,
        ...(native ? { workId: detail.hint.workId, unit: hinted.episode } : {}) },
      { suffix: hinted.episode !== null ? ` · ${formatEpisodeTag(hinted.season, hinted.episode)}` : "" },
    );
    syncNoTv();
    $("title-episodes").hidden = title.kind === "movie";
    $("season-watched").hidden = true;
    $("season-pills").replaceChildren();
    $("episode-list").replaceChildren();
    $("episodes-more").hidden = true;
    $("episodes-retry").hidden = true;
    setText($("episodes-status"), title.kind === "movie" ? "" : "Gathering episodes…");
    updatePrintsTarget();
    renderTitleConnections([]);
    renderTitleExtras([]);
    renderTitleReception();
    renderTitleWorkControls();
    $("title-radar").open = false;
    if ($("title-reviews-fold")) $("title-reviews-fold").open = false;
    const existingRadar = canUseRadar() ? radarEntry(mediaId, detail.hint.workId || title.workId) : null;
    let acknowledgedWithServer = false;
    if (isRadarArrival(existingRadar)) {
      detail.acknowledgedRadar = { ...existingRadar };
      detail.refreshSavedOnClose = Boolean(browse.feed?.startsWith("saved_"));
      acknowledgedWithServer = acknowledgeRadarOnOpen(existingRadar);
    }
    renderTitleRadar();
    if (!acknowledgedWithServer) loadRadar();
    openSheet(titleSheet);
    // A closed sheet has no width to measure, so the label is fitted once it is on screen.
    writeTvLabel($("title-play-label"));
    const body = titleSheet.querySelector(".sheet-body");
    body.scrollTop = 0;
    delete body.dataset.scrolled;
    loadTitleDetail(gen, abort.signal);
    loadTitleConnections(gen, abort.signal);
    loadTitleReception(gen, abort.signal);
  }

  function renderTitleExtraActions(title) {
    const trailerBtn = $("title-trailer");
    if (trailerBtn) {
      const tmdbId = tmdbIdOf(title?.mediaId);
      trailerBtn.hidden = !tmdbId;
      trailerBtn.disabled = false;
    }
    const removeHistBtn = $("title-remove-history");
    if (removeHistBtn) {
      const hasHistory = Boolean(
        title && (
          title.watched === true
          || (Number.isFinite(title.progressPct) && title.progressPct > 0)
          || (Number.isFinite(title.progressSecs) && title.progressSecs > 0)
        ),
      );
      removeHistBtn.hidden = !hasHistory || profiles.id === "guest";
      removeHistBtn.disabled = false;
    }
  }

  function renderTitleWorkControls() {
    const wrap = $("title-work-controls");
    const audioRow = $("title-audio-pref-row");
    const pinRow = $("title-pin-row");
    if (!wrap || !audioRow || !pinRow) return;
    const hasAudio = profiles.id !== "guest" && Boolean(detail.workAudioMode && detail.activeWorkId);
    const hasPin = profiles.id !== "guest" && Boolean(detail.pinnedPack && detail.activeWorkId);
    audioRow.hidden = !hasAudio;
    pinRow.hidden = !hasPin;
    wrap.hidden = !hasAudio && !hasPin;
    if (hasAudio) {
      for (const btn of $("title-audio-pref")?.children || []) {
        const checked = btn.dataset?.audioMode === detail.workAudioMode;
        btn.setAttribute?.("aria-checked", String(checked));
        btn.tabIndex = checked ? 0 : -1;
      }
    }
    if (hasPin) {
      setText($("title-pin-label"), "Remembered print");
    }
  }

  async function loadWorkControls(workId, gen, signal, { isAnime = false } = {}) {
    if (!workId) return;
    detail.activeWorkId = workId;
    detail.workAudioMode = null;
    detail.pinnedPack = null;
    renderTitleWorkControls();
    const tasks = [];
    if (isAnime) {
      tasks.push(
        getJson(`/api/v1/works/${encodeURIComponent(workId)}/prefs`, signal)
          .then((res) => {
            if (gen !== detail.gen) return;
            const mode = cleanString(res?.audio_mode);
            detail.workAudioMode = mode || "original";
          })
          .catch(() => {}),
      );
    }
    tasks.push(
      getJson(`/api/v1/pins/${encodeURIComponent(workId)}`, signal)
        .then((res) => {
          if (gen !== detail.gen) return;
          const pin = res?.pin || (res?.pinned === true ? res : null);
          if (pin && (pin.pack_name || pin.title || pin.info_hash || pin.pinned)) {
            detail.pinnedPack = pin;
          }
        })
        .catch(() => {}),
    );
    await Promise.all(tasks);
    if (gen === detail.gen) renderTitleWorkControls();
  }

  async function setWorkAudioMode(mode) {
    const workId = detail.activeWorkId;
    if (!workId || detail.workAudioMode === mode || profiles.id === "guest") return;
    const gen = detail.gen;
    const prev = detail.workAudioMode;
    detail.workAudioMode = mode;
    renderTitleWorkControls();
    try {
      await apiJson(`/api/v1/works/${encodeURIComponent(workId)}/prefs`, {
        method: "POST",
        body: { audio_mode: mode },
        includeSetupToken: false,
        timeoutMs: 10000,
      });
      toast(`Audio preference: ${mode}`);
    } catch {
      if (gen !== detail.gen || workId !== detail.activeWorkId) return;
      detail.workAudioMode = prev;
      renderTitleWorkControls();
      toast("Couldn’t save audio preference");
    }
  }

  function printRevision(workId, pin) {
    if (!Number.isSafeInteger(workId) || workId < 1 ||
        !Number.isSafeInteger(pin?.pin_id) || pin.pin_id < 1 ||
        !Number.isSafeInteger(pin.revision) || pin.revision < 0) return null;
    return { workId, expected: { pin_id: pin.pin_id, revision: pin.revision } };
  }

  async function forgetPrint(btn, pin, failed = toast) {
    if (!pin || btn.disabled || profiles.id === "guest") return false;
    const epoch = profiles.epoch;
    btn.disabled = true;
    try {
      await apiJson(`/api/v1/pins/${pin.workId}/clear`, {
        method: "POST",
        body: { cut: "default", expected: pin.expected },
        includeSetupToken: false,
        timeoutMs: 10000,
      });
      if (detail.activeWorkId === pin.workId && detail.pinnedPack?.pin_id === pin.expected.pin_id &&
          detail.pinnedPack.revision === pin.expected.revision) {
        detail.pinnedPack = null;
        renderTitleWorkControls();
      }
      toast("Print forgotten");
      return true;
    } catch (err) {
      if (epoch === profiles.epoch) failed(err.status === 409 ? "This print changed. Open Sources again." : "Couldn’t forget this print");
      return false;
    } finally {
      btn.disabled = false;
    }
  }

  function clearWorkPin() {
    return forgetPrint($("title-pin-clear"), printRevision(detail.activeWorkId, detail.pinnedPack));
  }

  async function removeTitleFromHistory() {
    const title = detail.title;
    if (!title?.mediaId || profiles.id === "guest") return;
    const gen = detail.gen;
    const epoch = profiles.epoch;
    const btn = $("title-remove-history");
    if (btn) btn.disabled = true;
    try {
      const res = await apiJson("/api/v1/history/remove", {
        method: "POST",
        body: { media_id: title.mediaId },
        includeSetupToken: false,
        timeoutMs: 12000,
      });
      const removalId = cleanString(res?.removal_id);
      // The Library behind the sheet changed even if the sheet was closed meanwhile.
      if (epoch === profiles.epoch) refreshLibraryAfterWatching();
      if (gen !== detail.gen) return;
      detail.title = { ...detail.title, watched: false, progressPct: null, progressSecs: null };
      renderTitleHeader(detail.title);
      loadContinue();
      if (browse.feed?.startsWith("history_")) loadFeed(browse.feed);
      toast("Removed from history", removalId ? {
        action: "Undo",
        onAction: async () => {
          if (epoch !== profiles.epoch) return;
          try {
            await apiJson("/api/v1/history/restore", {
              method: "POST",
              body: { removal_id: removalId },
              includeSetupToken: false,
              timeoutMs: 12000,
            });
            loadContinue();
            if (browse.feed?.startsWith("history_")) loadFeed(browse.feed);
            refreshLibraryAfterWatching();
            toast("Restored to history");
          } catch {
            if (epoch === profiles.epoch) toast("Couldn’t restore history");
          }
        },
      } : {});
    } catch {
      if (epoch === profiles.epoch) toast("Couldn’t remove from history");
    } finally {
      if (btn) btn.disabled = false;
    }
  }

  async function openTitleTrailer() {
    const title = detail.title;
    const tmdbId = tmdbIdOf(title?.mediaId);
    if (!tmdbId) return;
    const btn = $("title-trailer");
    if (btn) btn.disabled = true;
    const kind = title.kind === "movie" ? "movie" : "tv";
    try {
      const res = await getJson(`/api/v1/trailer/${kind}/${encodeURIComponent(tmdbId)}`);
      const rawUrl = cleanString(res?.url) || cleanString(res?.watch_url) || (cleanString(res?.youtube_key) ? `https://www.youtube.com/watch?v=${encodeURIComponent(res.youtube_key)}` : null);
      const safe = safeExternalUrl(rawUrl);
      if (safe) {
        window.open?.(safe.href, "_blank", "noopener,noreferrer");
      } else {
        toast("No trailer available for this title");
      }
    } catch {
      toast("Couldn’t load trailer");
    } finally {
      if (btn) btn.disabled = false;
    }
  }

  /** Crew, studio and collection chips: the phone's Connection Strip. */
  async function loadTitleConnections(gen, signal) {
    const mediaId = detail.title?.mediaId;
    if (!mediaId) return;
    try {
      const list = await getJson(`/api/v1/media/${encodeURIComponent(mediaId)}/connections`, signal);
      if (gen !== detail.gen) return;
      renderTitleConnections(connectionChips(list));
    } catch { /* no strip is the honest answer when the graph can't say */ }
  }

  /* ---------- Title Reception: MDBList Score Ledger & Two-Tier Reviews ---------- */

  const SCORE_META = {
    rt_critics: { short: "RT", full: "Rotten Tomatoes · Critics" },
    metacritic: { short: "MC", full: "Metacritic · Metascore" },
    ebert: { short: "Ebert", full: "Roger Ebert" },
    imdb: { short: "IMDb", full: "IMDb · Audience" },
    rt_audience: { short: "RT", full: "Rotten Tomatoes · Audience" },
    letterboxd: { short: "LB", full: "Letterboxd · Community" },
    trakt: { short: "Trakt", full: "Trakt · Audience" },
    mal: { short: "MAL", full: "MyAnimeList · Community" },
  };
  const REVIEW_SOURCE_LABEL = { trakt: "Trakt", tmdb: "TMDb", anilist: "AniList" };
  const SPOILER_HOLD_MS = 500;
  const SPOILER_MOVE_SLOP = 8;

  function formatCompactCount(n) {
    if (!Number.isFinite(n) || n <= 0) return "";
    if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1).replace(/\.0$/, "")}M`;
    if (n >= 1_000) return `${(n / 1_000).toFixed(n >= 10_000 ? 0 : 1).replace(/\.0$/, "")}K`;
    return String(Math.round(n));
  }

  function formatScoreParts(item) {
    const v = Number(item?.value);
    if (!Number.isFinite(v)) return { num: "", unit: "" };
    switch (item.scale) {
      case "percent": return { num: String(Math.round(v)), unit: "%" };
      case "out_of_100": return { num: String(Math.round(v)), unit: "/100" };
      case "out_of_10": return { num: v.toFixed(1), unit: "/10" };
      case "out_of_5": return { num: v.toFixed(1), unit: "/5" };
      case "out_of_4": return { num: v.toFixed(1).replace(/\.0$/, ""), unit: "/4" };
      default: return { num: String(v), unit: "" };
    }
  }

  function formatAge(iso) {
    if (!iso) return "";
    const ms = Date.now() - Date.parse(iso);
    if (!Number.isFinite(ms) || ms < 0) return "just now";
    const mins = Math.floor(ms / 60_000);
    if (mins < 2) return "just now";
    if (mins < 60) return `${mins}m ago`;
    const hours = Math.floor(mins / 60);
    if (hours < 24) return `${hours}h ago`;
    return `${Math.floor(hours / 24)}d ago`;
  }

  async function loadTitleReception(gen, signal, { refresh = false } = {}) {
    const mediaId = detail.title?.mediaId;
    if (!mediaId) return;
    detail.receptionLoading = true;
    try {
      const suffix = refresh ? "?refresh=1" : "";
      const data = await getJson(`/api/v1/media/${encodeURIComponent(mediaId)}/reception${suffix}`, signal);
      if (gen !== detail.gen) return;
      detail.receptionLoading = false;
      detail.reception = data && typeof data === "object" ? data : null;
      if (detail.title) renderTitleHeader(detail.title);
      renderTitleReception();
      if ($("reviews-sheet")?.open) renderReviewsSheet();
    } catch {
      if (gen !== detail.gen || signal?.aborted) return;
      detail.receptionLoading = false;
      renderTitleReception();
    }
  }

  function buildScoreTier(label, items) {
    const row = [element("span", "score-tier-label", label)];
    for (const item of items) {
      const meta = SCORE_META[item.source] || { short: item.source, full: item.source };
      const { num, unit } = formatScoreParts(item);
      const cell = element("span", "score-cell");
      if (item.thin) cell.dataset.thin = "true";
      const val = element("span", "score-val", num);
      if (unit) val.append(element("small", "", unit));
      cell.append(val, element("span", "score-src", meta.short));
      row.push(cell);
    }
    return row;
  }

  function renderScoreStrip(scores) {
    const wrap = $("title-scores-wrap");
    const strip = $("title-scores");
    const criticsEl = $("title-scores-critics");
    const audienceEl = $("title-scores-audience");
    const provEl = $("title-scores-prov");
    const countsEl = $("title-scores-counts");
    if (!wrap || !strip || !criticsEl || !audienceEl || !provEl || !countsEl) return;

    const items = Array.isArray(scores?.items) ? scores.items : [];
    if (!items.length) {
      wrap.hidden = true;
      strip.setAttribute("aria-expanded", "false");
      countsEl.hidden = true;
      countsEl.replaceChildren();
      return;
    }

    const critics = items.filter((s) => s.tier === "critics");
    const audience = items.filter((s) => s.tier === "audience");
    criticsEl.hidden = critics.length === 0;
    criticsEl.replaceChildren(...(critics.length ? buildScoreTier("Critics", critics) : []));
    audienceEl.hidden = audience.length === 0;
    audienceEl.replaceChildren(...(audience.length ? buildScoreTier("Audience", audience) : []));

    const age = formatAge(scores.observed_at);
    const prefix = scores.stale ? "cached" : "via MDBList";
    setText(provEl, age ? `${prefix} · ${age}` : prefix);

    const countRows = items.map((item) => {
      const meta = SCORE_META[item.source] || { short: item.source, full: item.source };
      const { num, unit } = formatScoreParts(item);
      const row = element("div", "score-count-row");
      const left = element("span", "");
      left.append(document.createTextNode(meta.full));
      if (item.source === "ebert") {
        left.append(document.createTextNode(" · "), element("span", "score-count-thin", "single critic"));
      } else if (item.votes) {
        const formatted = formatCompactCount(item.votes);
        if (item.thin) {
          left.append(document.createTextNode(" · "), element("span", "score-count-thin", `early · ${formatted}`));
        } else {
          left.append(document.createTextNode(` (${formatted})`));
        }
      }
      row.append(left, element("span", "score-count-val", `${num}${unit}`));
      return row;
    });
    countsEl.replaceChildren(...countRows);
    wrap.hidden = false;
  }

  function renderSegmentedText(container, review) {
    const segs = Array.isArray(review.segments) && review.segments.length ? review.segments : null;
    if (!segs) {
      container.textContent = review.body || "";
      return;
    }
    container.replaceChildren();
    segs.forEach((seg, idx) => {
      if (seg.kind === "spoiler") {
        const key = `${review.id}:seg:${idx}`;
        if (detail.revealedSpoilers?.has(key)) {
          container.append(document.createTextNode(seg.text || ""));
          return;
        }
        const chip = element("button", "inline-spoiler-chip", "Spoiler · tap");
        chip.type = "button";
        chip.setAttribute("aria-label", "Reveal inline spoiler");
        chip.dataset.noDrag = "true";
        chip.addEventListener("click", () => {
          haptic();
          detail.revealedSpoilers.add(key);
          renderSegmentedText(container, review);
        });
        container.append(chip);
      } else {
        container.append(document.createTextNode(seg.text || ""));
      }
    });
  }

  function buildReviewByline(review, { showFullLink = false } = {}) {
    const by = element("p", "review-byline");
    by.append(element("span", "review-author", review.author || "Member"));
    const srcLabel = REVIEW_SOURCE_LABEL[review.source] || review.source || "";
    if (review.spoiler_checked === false) {
      by.append(element("span", "review-unflagged", `${srcLabel} · Not spoiler-checked`));
    } else if (srcLabel) {
      by.append(element("span", "", srcLabel));
    }
    if (Number.isFinite(review.likes) && review.likes > 0) {
      by.append(element("span", "", `♥ ${formatCompactCount(review.likes)}`));
    }
    if (showFullLink && review.related_full_id) {
      const link = element("button", "review-full-link", "Full review");
      link.type = "button";
      link.addEventListener("click", () => {
        haptic();
        openReviewsSheet("full", review.related_full_id);
      });
      by.append(link);
    }
    if (Number.isFinite(review.rating) && review.rating > 0) {
      const { num, unit } = formatScoreParts({ value: review.rating, scale: review.rating_scale || "out_of_10" });
      by.append(element("span", "review-rating", `${num}${unit}`));
    }
    return by;
  }

  function buildSpoilerCurtain(review, onReveal) {
    const btn = element("button", "spoiler-curtain");
    btn.type = "button";
    btn.dataset.noDrag = "true";
    btn.dataset.reviewId = review.id;
    const words = positiveInt(review.word_count);
    const wordNote = words ? `Hold 0.5s to reveal · ${words} words` : "Hold 0.5s to reveal";
    btn.setAttribute("aria-label", `Spoiler covered${words ? `, ${words} words` : ""}. Hold to reveal, or press Enter.`);
    const copy = element("span", "spoiler-curtain-copy");
    copy.append(element("strong", "", "Spoiler covered"), element("span", "", wordNote));
    btn.append(svgIcon("i-eye-off"), copy);

    let timer = null;
    let startX = 0;
    let startY = 0;
    const cancel = () => {
      delete btn.dataset.holding;
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
    };
    const commit = () => {
      cancel();
      haptic();
      detail.revealedSpoilers.add(review.id);
      onReveal();
    };
    btn.addEventListener("pointerdown", (event) => {
      if (event.button && event.button !== 0) return;
      startX = event.clientX || 0;
      startY = event.clientY || 0;
      btn.dataset.holding = "true";
      timer = setTimeout(commit, SPOILER_HOLD_MS);
    });
    btn.addEventListener("pointermove", (event) => {
      if (timer === null) return;
      if (Math.abs((event.clientX || 0) - startX) > SPOILER_MOVE_SLOP || Math.abs((event.clientY || 0) - startY) > SPOILER_MOVE_SLOP) {
        cancel();
      }
    });
    btn.addEventListener("pointerup", cancel);
    btn.addEventListener("pointerleave", cancel);
    btn.addEventListener("pointercancel", cancel);
    btn.addEventListener("keydown", (event) => {
      if (event.key === "Enter" || event.key === " ") {
        event.preventDefault();
        commit();
      }
    });
    return btn;
  }

  function buildReviewArticle(review, { clampLines = true, showFullLink = false, onRefresh } = {}) {
    const art = element("article", "review-item");
    art.dataset.reviewId = review.id;
    const revealed = !review.spoiler || detail.revealedSpoilers?.has(review.id);

    if (!revealed) {
      // Spoiler text is deliberately absent from the DOM and accessibility tree until revealed.
      art.append(
        buildSpoilerCurtain(review, () => {
          if (onRefresh) onRefresh();
        }),
        buildReviewByline(review, { showFullLink }),
      );
      return art;
    }

    const body = element("p", "review-body");
    const longEnough = clampLines && (review.body || "").length > (review.tier === "full_review" ? 280 : 190);
    if (longEnough) body.dataset.clamped = "true";
    renderSegmentedText(body, review);
    art.append(body);

    if (longEnough) {
      const more = element("button", "review-expand", "Read more");
      more.type = "button";
      more.addEventListener("click", () => {
        const clamped = body.dataset.clamped === "true";
        body.dataset.clamped = clamped ? "false" : "true";
        more.textContent = clamped ? "Show less" : "Read more";
      });
      art.append(more);
    }

    if (review.spoiler) {
      const hide = element("button", "review-expand", "Cover again");
      hide.type = "button";
      hide.addEventListener("click", () => {
        haptic();
        detail.revealedSpoilers.delete(review.id);
        if (onRefresh) onRefresh();
      });
      art.append(hide);
    }

    art.append(buildReviewByline(review, { showFullLink }));
    return art;
  }

  function summarizeFullDoor(fullReviews) {
    const counts = new Map();
    let spoilers = 0;
    for (const r of fullReviews) {
      const label = REVIEW_SOURCE_LABEL[r.source] || r.source;
      counts.set(label, (counts.get(label) || 0) + 1);
      if (r.spoiler) spoilers++;
    }
    const parts = [...counts.entries()].map(([name, n]) => `${name} ${n}`);
    if (spoilers > 0) parts.push(`${spoilers} ${spoilers === 1 ? "spoiler" : "spoilers"} covered`);
    return parts.join(" · ");
  }

  function renderTitleReception() {
    const data = detail.reception;
    renderScoreStrip(data?.scores_configured ? data.scores : null);

    const inlineSection = $("title-reviews");
    const fold = $("title-reviews-fold");
    const foldSummary = $("title-reviews-fold-summary");
    const foldBody = $("title-reviews-fold-body");
    const takesHead = $("title-takes-head");
    const takesList = $("title-takes-list");
    const sourcesEl = $("title-reviews-sources");
    const door = $("title-reviews-door");
    const doorLabel = $("title-reviews-door-label");
    const doorSub = $("title-reviews-door-sub");
    const statusEl = $("title-reviews-status");
    const retryBtn = $("title-reviews-retry");
    if (!inlineSection || !fold) return;

    const reviewsOn = Boolean(data ? data.reviews_enabled : reception.reviewsEnabled);
    if (!reviewsOn || !data) {
      inlineSection.hidden = true;
      fold.hidden = true;
      takesList?.replaceChildren();
      foldBody?.replaceChildren();
      return;
    }

    const rev = data.reviews;
    const quickTakes = Array.isArray(rev?.quick_takes) ? rev.quick_takes : [];
    const fullReviews = Array.isArray(rev?.full_reviews) ? rev.full_reviews : [];
    const hasError = Boolean(data.reviews_error && !rev);
    const hasAny = quickTakes.length > 0 || fullReviews.length > 0;
    const isSeries = detail.title && detail.title.kind !== "movie";

    if (!hasAny && !hasError) {
      inlineSection.hidden = true;
      fold.hidden = true;
      return;
    }

    const sourceNames = (rev?.sources || []).map((s) => REVIEW_SOURCE_LABEL[s] || s);

    if (isSeries) {
      inlineSection.hidden = true;
      fold.hidden = false;
      const summaryParts = [];
      if (quickTakes.length) summaryParts.push(`${quickTakes.length} ${quickTakes.length === 1 ? "take" : "takes"}`);
      if (fullReviews.length) summaryParts.push(`${fullReviews.length} full`);
      setText(foldSummary, hasError ? "Unavailable" : summaryParts.join(" · "));

      const nodes = [];
      if (hasError) {
        nodes.push(element("p", "profile-help", data.reviews_error));
        const retry = element("button", "text-button", "Try again");
        retry.type = "button";
        retry.addEventListener("click", () => {
          haptic();
          loadTitleReception(detail.gen, detail.abort?.signal, { refresh: true });
        });
        nodes.push(retry);
      } else {
        for (const item of quickTakes.slice(0, 2)) {
          nodes.push(buildReviewArticle(item, { showFullLink: true, onRefresh: renderTitleReception }));
        }
        if (fullReviews.length > 0) {
          const btn = element("button", "reviews-door");
          btn.type = "button";
          const copy = element("span", "reviews-door-copy");
          copy.append(
            element("strong", "", `Read ${fullReviews.length} full ${fullReviews.length === 1 ? "review" : "reviews"}`),
            element("span", "", summarizeFullDoor(fullReviews)),
          );
          btn.append(copy, svgIcon("i-right"));
          btn.addEventListener("click", () => {
            haptic();
            openReviewsSheet("full");
          });
          nodes.push(btn);
        }
      }
      foldBody.replaceChildren(...nodes);
      return;
    }

    // Film layout: inline 2 Quick Takes + Tier 2 full-reviews door.
    fold.hidden = true;
    inlineSection.hidden = false;
    setText(sourcesEl, sourceNames.join(" · "));

    if (hasError) {
      takesHead.hidden = true;
      takesList.replaceChildren();
      door.hidden = true;
      setText(statusEl, data.reviews_error);
      statusEl.hidden = false;
      retryBtn.hidden = false;
      return;
    }

    statusEl.hidden = true;
    retryBtn.hidden = true;
    takesHead.hidden = quickTakes.length === 0;
    takesList.replaceChildren(
      ...quickTakes.slice(0, 2).map((item) =>
        buildReviewArticle(item, { showFullLink: true, onRefresh: renderTitleReception }),
      ),
    );
    if (fullReviews.length > 0) {
      setText(doorLabel, `Read ${fullReviews.length} full ${fullReviews.length === 1 ? "review" : "reviews"}`);
      setText(doorSub, summarizeFullDoor(fullReviews));
      door.hidden = false;
    } else if (quickTakes.length > 2) {
      setText(doorLabel, `Read all ${quickTakes.length} quick takes`);
      setText(doorSub, sourceNames.join(" · "));
      door.hidden = false;
    } else {
      door.hidden = true;
    }
  }

  function openReviewsSheet(tab = "full", focusReviewId = null) {
    const rev = detail.reception?.reviews;
    if (!rev) return;
    const hasFull = (rev.full_reviews || []).length > 0;
    const hasTakes = (rev.quick_takes || []).length > 0;
    detail.reviewsTab = tab === "takes" && hasTakes ? "takes" : hasFull ? "full" : "takes";
    renderReviewsSheet();
    const sheet = $("reviews-sheet");
    if (!sheet) return;
    openSheet(sheet);
    const body = sheet.querySelector(".sheet-body");
    if (body) body.scrollTop = 0;
    if (focusReviewId) {
      const target = sheet.querySelector(`[data-review-id="${CSS.escape ? CSS.escape(focusReviewId) : focusReviewId}"]`);
      target?.scrollIntoView?.({ block: "start" });
    }
  }

  function renderReviewsSheet() {
    const sheet = $("reviews-sheet");
    const targetEl = $("reviews-sheet-target");
    const seg = $("reviews-sheet-seg");
    const tabFull = $("reviews-tab-full");
    const tabTakes = $("reviews-tab-takes");
    const list = $("reviews-sheet-list");
    const empty = $("reviews-sheet-empty");
    if (!sheet || !list) return;

    const title = detail.title;
    setText(targetEl, [title?.title, title?.year].filter(Boolean).join(" · "));
    const rev = detail.reception?.reviews;
    const full = Array.isArray(rev?.full_reviews) ? rev.full_reviews : [];
    const takes = Array.isArray(rev?.quick_takes) ? rev.quick_takes : [];

    setText(tabFull, `Full reviews (${full.length})`);
    setText(tabTakes, `Quick takes (${takes.length})`);
    seg.hidden = !(full.length > 0 && takes.length > 0);
    tabFull.setAttribute("aria-checked", String(detail.reviewsTab === "full"));
    tabFull.tabIndex = detail.reviewsTab === "full" ? 0 : -1;
    tabTakes.setAttribute("aria-checked", String(detail.reviewsTab === "takes"));
    tabTakes.tabIndex = detail.reviewsTab === "takes" ? 0 : -1;

    const items = detail.reviewsTab === "takes" ? takes : full;
    if (!items.length) {
      list.replaceChildren();
      setText(empty, "No reviews in this tier yet.");
      empty.hidden = false;
      return;
    }
    empty.hidden = true;
    list.replaceChildren(
      ...items.map((item) =>
        buildReviewArticle(item, {
          clampLines: true,
          showFullLink: false,
          onRefresh: () => {
            renderReviewsSheet();
            renderTitleReception();
          },
        }),
      ),
    );
  }

  $("title-scores")?.addEventListener("click", () => {
    const strip = $("title-scores");
    const counts = $("title-scores-counts");
    if (!strip || !counts) return;
    const open = strip.getAttribute("aria-expanded") === "true";
    haptic();
    strip.setAttribute("aria-expanded", String(!open));
    counts.hidden = open;
  });
  $("title-reviews-door")?.addEventListener("click", () => {
    haptic();
    const hasFull = (detail.reception?.reviews?.full_reviews || []).length > 0;
    openReviewsSheet(hasFull ? "full" : "takes");
  });
  $("title-reviews-retry")?.addEventListener("click", () => {
    haptic();
    loadTitleReception(detail.gen, detail.abort?.signal, { refresh: true });
  });
  for (const btn of [$("reviews-tab-full"), $("reviews-tab-takes")]) {
    btn?.addEventListener("click", () => {
      const next = btn.dataset.reviewTab;
      if (!next || next === detail.reviewsTab) return;
      haptic();
      detail.reviewsTab = next;
      renderReviewsSheet();
    });
  }
  radioKeys($("reviews-sheet-seg"));

  function renderTitleConnections(chips) {
    const row = $("title-connections");
    row.hidden = chips.length === 0;
    row.replaceChildren(...chips.map((conn) => connectionChip(conn, () => {
      openConnection(conn, { strip: chips, origin: detail.title });
    })));
  }

  /** Role in Pewter micro-caps over the name in Newsreader, like the TV strip. */
  function connectionChip(conn, onOpen, { tab = false } = {}) {
    const chip = element("button", "conn-chip");
    chip.type = "button";
    chip.append(element("span", "conn-role", conn.caption), element("span", "conn-name", conn.name));
    const label = `${conn.caption.toLowerCase().replace(/^./, (c) => c.toUpperCase())} ${conn.name}`;
    if (tab) {
      chip.setAttribute("role", "tab");
      chip.setAttribute("aria-label", label);
    } else {
      chip.setAttribute("aria-haspopup", "dialog");
      chip.setAttribute("aria-label", `${label}. See all titles`);
    }
    chip.addEventListener("click", () => {
      haptic();
      onOpen();
    });
    return chip;
  }

  /** Specials an `.nfo` places stay between the episodes. All of them have a pill of their own. */
  const WORK_SPECIALS = "inline_specials=1&split_specials=1";

  function workDetailPath() {
    // A shared alias can resolve to the last cour watched. A Radar arrival
    // already names the work whose heading, Saved state and Up Next we need.
    const path = detail.hint.workId ? `/api/v1/works/${detail.hint.workId}`
      : `/api/v1/works/by-media/${encodeURIComponent(detail.title.mediaId)}`;
    return `${path}?${WORK_SPECIALS}`;
  }

  async function loadTitleDetail(gen, signal) {
    const title = detail.title;
    if (title.kind === "movie") {
      try {
        const item = await getJson(`/api/v1/media/${encodeURIComponent(title.mediaId)}`, signal);
        if (gen !== detail.gen) return;
        detail.item = item;
        detail.title = mergeTitle(title, item);
        renderTitleHeader(detail.title);
        renderTitleExtras(item?.extras);
        if (detail.title.mediaId !== title.mediaId) {
          setPlayCta({ mediaId: detail.title.mediaId, season: null, episode: null, kind: "movie" }, { suffix: "" });
        }
      } catch (error) {
        if (gen !== detail.gen || signal.aborted) return;
        if (isContentBlockedError(error)) {
          const msg = contentBlockedMessage(error);
          setText($("title-overview"), msg);
          toast(msg);
        }
      }
      return;
    }
    // A TMDb/IMDb episode link names TMDb coordinates. Velvet's anime spine
    // numbers by cour, so S02 · E05 would land on the wrong unit there: keep
    // the TMDb seasons view whenever the link pinned an episode.
    const pinnedTmdb = detail.hint.season !== null && (detail.hint.episode !== null || detail.hint.mediaId)
      && showIdOf(detail.hint.mediaId || title.mediaId) !== null;
    // A local-only show has no work to ask for, not even as anime.
    const localShow = localShowIdOf(title.mediaId) !== null;
    if ((title.kind === "anime" || title.workId || detail.hint.workId) && !pinnedTmdb && !localShow) {
      try {
        const work = await getJson(workDetailPath(), signal);
        if (gen !== detail.gen) return;
        applyWorkDetail(work);
        return;
      } catch (error) {
        if (gen !== detail.gen || signal.aborted) return;
        if (isContentBlockedError(error)) {
          const msg = contentBlockedMessage(error);
          setText($("episodes-status"), msg);
          $("episodes-retry").hidden = true;
          toast(msg);
          return;
        }
        // No AniList spine for this show: legacy TMDb seasons still work.
        if (!showIdOf(title.mediaId) || detail.hint.workId) {
          showEpisodesError("Couldn’t load episodes.", () => loadTitleDetail(gen, signal));
          return;
        }
      }
    }
    const showId = showIdOf(detail.hint.mediaId || title.mediaId);
    if (!showId) {
      setText($("episodes-status"), "");
      $("title-episodes").hidden = true;
      return;
    }
    detail.mode = "series";
    try {
      const res = await getJson(`/api/v1/series/${showId}?inline_specials=1`, signal);
      if (gen !== detail.gen) return;
      applySeriesDetail(res);
    } catch (error) {
      if (gen !== detail.gen || signal.aborted) return;
      if (isContentBlockedError(error)) {
        const msg = contentBlockedMessage(error);
        setText($("episodes-status"), msg);
        $("episodes-retry").hidden = true;
        toast(msg);
        return;
      }
      showEpisodesError(
        error?.code === "NO_EPISODE_LIST"
          ? "No episode list for this show. Add a TMDb key in Setup, then try again."
          : "Couldn’t load episodes.",
        () => loadTitleDetail(gen, signal),
      );
    }
  }

  function showEpisodesError(message, retry) {
    setText($("episodes-status"), message);
    const button = $("episodes-retry");
    button.hidden = false;
    button.onclick = () => {
      haptic();
      button.hidden = true;
      setText($("episodes-status"), "Gathering episodes…");
      retry();
    };
  }

  function showSeriesNextUp(next) {
    const { mediaId, season, episode } = detail.hint;
    if (episode !== null || (mediaId && season !== null && next?.season !== season)) return;
    if (!Number.isInteger(next?.season) || !Number.isInteger(next?.episode)) return;
    setPlayCta(
      { mediaId: mediaId || detail.title.mediaId, season: next.season, episode: next.episode, containerSeason: next.display_season, kind: "series", progress: nextUpProgress(next) },
      { prefix: next.is_resume ? "Resume" : "Play", suffix: ` · ${formatEpisodeTag(next.season, next.episode)}` },
    );
  }

  function applySeriesDetail(res) {
    detail.item = res?.item || null;
    detail.title = mergeTitle(detail.title, res?.item);
    renderTitleExtras(res?.extras);
    detail.hint.mediaId = resolvedMediaId(detail.hint.mediaId, cleanString(res?.item?.id));
    renderTitleHeader(detail.title);
    detail.seasons = seasonPillsFromSeries(res);
    const hintSeason = detail.hint.containerSeason ?? detail.hint.season;
    const nextUp = res?.next_up;
    const requested = detail.seasons.find((s) => s.season === hintSeason);
    const active = detail.hint.mediaId && hintSeason !== null ? requested
      : requested || detail.seasons.find((s) => s.season === (nextUp?.display_season ?? nextUp?.season))
        || detail.seasons.find((s) => s.season === res?.active_season) || detail.seasons[0];
    showSeriesNextUp(nextUp);
    renderSeasonPills();
    const seriesWorkId = detail.title?.workId || res?.item?.work_id || null;
    if (seriesWorkId) loadWorkControls(seriesWorkId, detail.gen, detail.abort?.signal, { isAnime: false });
    if (!active) {
      setText($("episodes-status"), "No episodes yet.");
      return;
    }
    const preloaded = active.season === res?.active_season && Array.isArray(res?.episodes) ? res.episodes : null;
    selectSeason(active.key, { preloaded });
  }

  /** A part, or an episode's target, of the work a link names. The Specials pill is no part. */
  function matchesHintedWork(part) {
    if (!part.workId) return false;
    return detail.hint.workId ? part.workId === detail.hint.workId : part.mediaId === detail.hint.mediaId;
  }

  function showWorkNextUp(next) {
    const { workId, mediaId, season, episode } = detail.hint;
    const pinned = workId || mediaId;
    if (!pinned && !positiveInt(next?.work_id)) return;
    const part = detail.seasons.find((s) => (pinned ? matchesHintedWork(s) : s.workId === next.work_id));
    if (!part) return;
    const upNext = part.workId === next?.work_id ? next : null;
    const unit = episode || positiveInt(upNext?.unit) || (pinned ? 1 : null);
    if (!unit) return;
    // S00E01 and S01E01 are two episodes of one part with the same number.
    const special = !part.standalone && (episode ? season : upNext?.season) === 0;
    const bookmark = upNext?.unit === unit && (upNext.season === 0) === special ? upNext : null;
    if (special) {
      setPlayCta(
        { ...specialTarget({ unit }, part), progress: nextUpProgress(bookmark) },
        { prefix: bookmark?.is_resume ? "Resume" : "Play", suffix: ` · ${specialTag(unit)}` },
      );
      return;
    }
    setPlayCta(
      { ...workTarget(part, unit), progress: nextUpProgress(bookmark) },
      { prefix: bookmark?.is_resume ? "Resume" : "Play", suffix: part.kind === "movie" ? "" : ` · ${partEpisodeTag(part, unit)}` },
    );
  }

  function applyWorkDetail(work) {
    detail.mode = "work";
    detail.item = work?.item || null;
    detail.title = mergeTitle(detail.title, work?.item);
    renderTitleExtras(work?.extras);
    detail.title.workId ||= positiveInt(work?.work_id);
    renderTitleHeader(detail.title);
    detail.seasons = seasonPillsFromWork(work);
    const { season, episode } = detail.hint;
    const part = detail.hint.workId || detail.hint.mediaId
      ? detail.seasons.find(matchesHintedWork)
      : detail.seasons.find((s) => s.workId === work?.active_work_id) || detail.seasons[0];
    // A special no `.nfo` places between the episodes is in the Specials list only.
    const specials = season === 0 && episode && !part?.standalone && detail.seasons.find((s) => s.specials);
    const placed = part?.workId === work?.active_work_id && Array.isArray(work?.units)
      && work.units.some((unit) => unit?.unit_kind === "special" && unit.unit === episode);
    const active = specials && !placed ? specials : part;
    showWorkNextUp(work?.next_up);
    renderSeasonPills();
    const workId = detail.hint.workId || work?.work_id;
    if (workId) loadWorkControls(workId, detail.gen, detail.abort?.signal, { isAnime: detail.title?.kind === "anime" });
    if (!active) {
      setText($("episodes-status"), "No episodes yet.");
      return;
    }
    const preloaded = active.workId && active.workId === work?.active_work_id && Array.isArray(work?.units)
      ? { units: work.units, total: Number.isInteger(work.total_units) ? work.total_units : work.units.length }
      : null;
    selectSeason(active.key, { preloadedUnits: preloaded });
  }

  function renderSeasonPills() {
    const container = $("season-pills");
    container.hidden = detail.seasons.length < 2;
    container.replaceChildren(...detail.seasons.map((season) => {
      const pill = element("button", "chip", season.label);
      pill.type = "button";
      pill.setAttribute("role", "radio");
      pill.dataset.key = season.key;
      markSeasonPillWatched(pill, season);
      const checked = season.key === detail.seasonKey;
      pill.setAttribute("aria-checked", String(checked));
      pill.tabIndex = checked ? 0 : -1;
      pill.addEventListener("click", () => {
        if (season.key === detail.seasonKey) return;
        haptic();
        selectSeason(season.key);
      });
      return pill;
    }));
  }

  function markSeasonPills() {
    for (const pill of $("season-pills").children) {
      const checked = pill.dataset.key === detail.seasonKey;
      pill.setAttribute("aria-checked", String(checked));
      pill.tabIndex = checked ? 0 : -1;
      if (checked) revealInRow($("season-pills"), pill);
    }
  }

  /** Scroll only the row sideways. scrollIntoView also moves the page, which opened titles part-way down. */
  function revealInRow(row, item) {
    if (typeof row?.getBoundingClientRect !== "function" || typeof item?.getBoundingClientRect !== "function") return;
    const box = row.getBoundingClientRect();
    const at = item.getBoundingClientRect();
    if (at.left < box.left) row.scrollLeft -= box.left - at.left;
    else if (at.right > box.right) row.scrollLeft += at.right - box.right;
  }

  async function selectSeason(key, { preloaded = null, preloadedUnits = null } = {}) {
    const season = detail.seasons.find((s) => s.key === key);
    if (!season) return;
    detail.seasonKey = key;
    detail.episodes = [];
    detail.radarEpisode = null;
    detail.radarNote = "";
    renderTitleRadar();
    detail.unitsNext = null;
    markSeasonPills();
    $("season-watched").hidden = true;
    const epList = $("episode-list");
    const prevHeight = epList.offsetHeight || 0;
    if (prevHeight > 0 && epList.style) epList.style.minHeight = `${prevHeight}px`;
    if (epList.children.length) epList.dataset.loading = "true";
    detail.replaceEpisodes = true;
    $("episodes-more").hidden = true;
    $("episodes-retry").hidden = true;
    // The selected episode and its prints belonged to the old season.
    if (detail.selectedKey !== null) {
      detail.selectedKey = null;
      invalidatePrints();
      updatePrintsTarget();
    }
    detail.seasonAbort?.abort();
    const seasonAbort = new AbortController();
    detail.seasonAbort = seasonAbort;
    const gen = detail.gen;
    const seasonGen = ++detail.seasonGen;
    const signal = seasonAbort.signal;
    const stillCurrent = () => gen === detail.gen && seasonGen === detail.seasonGen && !signal.aborted;
    // Keep existing rows in place without injecting a status line that shifts them downward.
    if (!epList.children.length) setText($("episodes-status"), "Gathering episodes…");
    try {
      if (detail.mode === "series") {
        let episodes = preloaded;
        if (!episodes) {
          const showId = showIdOf(detail.hint.mediaId || detail.title.mediaId);
          const res = await getJson(`/api/v1/series/${showId}/season/${season.season}?inline_specials=1`, signal);
          episodes = Array.isArray(res?.episodes) ? res.episodes : [];
        }
        if (!stillCurrent()) return;
        appendEpisodes(episodes.map((ep) => episodeFromSeries(ep, detail.hint.mediaId || detail.title.mediaId)).filter(Boolean));
      } else {
        await loadUnits(season, 1, preloadedUnits, stillCurrent, signal);
        if (season.kind === "movie" && stillCurrent() && detail.episodes.length === 0) {
          appendEpisodes([episodeFromUnit({ unit: 1, title: season.label, is_aired: true }, season)].filter(Boolean));
        }
      }
    } catch {
      if (!stillCurrent() || signal.aborted) return;
      if (detail.replaceEpisodes) {
        epList.replaceChildren();
        detail.replaceEpisodes = false;
      }
      showEpisodesError("Couldn’t load episodes.", () => selectSeason(key));
    } finally {
      if (stillCurrent()) {
        delete epList.dataset.loading;
        if (epList.style) epList.style.minHeight = "";
      }
    }
  }

  const UNITS_PAGE = 50;

  async function loadUnits(part, from, preloaded, stillCurrent, signal) {
    const list = part.specials ? `${part.listedBy}/units?scope=specials` : `${part.workId}/units?${WORK_SPECIALS}`;
    const res = preloaded || await getJson(`/api/v1/works/${list}&from=${from}&limit=${UNITS_PAGE}`, signal);
    if (!stillCurrent()) return;
    const units = Array.isArray(res?.units) ? res.units : [];
    appendEpisodes(units.map((unit) => episodeFromUnit(unit, part)).filter(Boolean));
    // Positions, not unit numbers: an owned list has gaps, and specials in between.
    const last = from - 1 + units.length;
    const total = Number.isInteger(res?.total) ? res.total : null;
    detail.unitsNext = total !== null && last < total && units.length > 0 ? last + 1 : null;
    const more = $("episodes-more");
    more.hidden = detail.unitsNext === null;
    more.onclick = () => {
      haptic();
      more.hidden = true;
      loadUnits(part, detail.unitsNext, null, stillCurrent, signal).catch(() => {
        if (stillCurrent()) more.hidden = false;
      });
    };
  }

  function appendEpisodes(episodes) {
    detail.episodes.push(...episodes);
    renderTitleRadar();
    const list = $("episode-list");
    if (detail.replaceEpisodes) {
      list.replaceChildren(...episodes.map(episodeRow));
      detail.replaceEpisodes = false;
    } else {
      list.append(...episodes.map(episodeRow));
    }
    delete list.dataset.loading;
    if (list.style) list.style.minHeight = "";
    setText($("episodes-status"), detail.episodes.length ? "" : "No episodes yet.");
    renderSeasonWatched();
    // Episode numbers repeat across parts. A thrown link or Radar arrival
    // selects only the unit belonging to its original season or work.
    const hinted = detail.hint.episode !== null && detail.episodes.find((ep) =>
      ep.target.episode === detail.hint.episode && (detail.mode === "series"
        ? ep.target.season === detail.hint.season
        : (ep.target.season === 0) === (detail.hint.season === 0)
          && (!(detail.hint.workId || detail.hint.mediaId) || matchesHintedWork(ep.target))));
    if (hinted && !detail.selectedKey) {
      selectEpisode(hinted);
      const row = [...list.children].find((node) => node.dataset.key === hinted.key);
      row?.scrollIntoView?.({ block: "center", behavior: reducedMotion() ? "auto" : "smooth" });
    }
  }

  /** `★ 8.6` for an episode with its own score; nothing when it has none. */
  const episodeScore = (ep) => (Number.isFinite(ep?.rating) ? `★\u00A0${ep.rating.toFixed(1)}` : null);

  /** A `NextUpEpisode` / `WorkNextUp` bookmark: the brain already decided whether it resumes. */
  function nextUpProgress(next) {
    const secs = next?.is_resume === true && Number.isFinite(next.resume_secs) && next.resume_secs > 0 ? next.resume_secs : null;
    return { progressSecs: secs, progressPct: null, durationSecs: null, watched: false };
  }

  /**
   * Resumable: not finished, and either a real playhead (15 s or more) or a percent that is
   * neither a stray first second nor the credits.
   */
  function isResumableProgress({ watched, progressSecs, progressPct } = {}) {
    if (watched) return false;
    return (Number.isFinite(progressSecs) && progressSecs >= 15) || (Number.isFinite(progressPct) && progressPct > 1 && progressPct < 98);
  }

  const sameUnit = (a, b) => a.media_id === b.media_id && a.season === b.season && a.episode === b.episode;

  /**
   * The bookmark for what a tap would play: the loaded episode row (freshest, with percent
   * and watched), else the bookmark Play's own target carries (next up), else the title's
   * own for a film.
   */
  function progressFor(target) {
    if (!target) return null;
    const fields = playFields(target);
    const ep = detail.episodes.find((e) => e.hasProgress && sameUnit(playFields(e.target), fields));
    if (ep) return ep;
    if (target.progress && typeof target.progress === "object") return target.progress;
    const title = detail.title;
    if (title && fields.episode === null && fields.media_id === title.mediaId) {
      return { progressSecs: title.progressSecs, progressPct: title.progressPct, durationSecs: title.progressDurationSecs, watched: title.watched };
    }
    return null;
  }

  /** Where Resume would start, or null when there is nothing to ask about. */
  function resumePlanFor(target) {
    const progress = progressFor(target);
    if (!progress || !isResumableProgress(progress)) return null;
    let secs = Number.isFinite(progress.progressSecs) && progress.progressSecs > 0 ? progress.progressSecs : null;
    if (secs === null && Number.isFinite(progress.progressPct) && Number.isFinite(progress.durationSecs) && progress.durationSecs > 0) {
      secs = (progress.durationSecs * progress.progressPct) / 100;
    }
    return { resumeSecs: secs !== null ? Math.round(secs * 1000) / 1000 : null, progressPct: progress.progressPct ?? null };
  }

  /** The eyebrow, heading and line for one resume question. */
  function resumeCopy(target, plan) {
    const fields = playFields(target);
    const ep = detail.episodes.find((e) => sameUnit(playFields(e.target), fields));
    const title = detail.title;
    const tag = ep ? ep.label || ep.tag : fields.episode !== null ? formatEpisodeTag(fields.season, fields.episode) : null;
    const year = fields.episode === null ? positiveInt(target.year) || (fields.media_id === title?.mediaId ? title?.year : null) : null;
    const context = [tag, year, fields.stream_id ? "Chosen source" : null].filter(Boolean).join(" · ");
    const heading = ep?.title || cleanString(target.title) || title?.title || "";
    const at = plan.resumeSecs !== null ? clock(plan.resumeSecs) : null;
    const pct = Number.isFinite(plan.progressPct) ? Math.round(plan.progressPct) : null;
    return {
      context,
      heading,
      detail: at ? `Stopped at ${at}` : pct ? `${pct}% watched` : "Partly watched",
      resume: at ? `Resume from ${at}` : "Resume",
    };
  }

  /** What the open resume question will play: its target, start and who to tell. */
  let resumeAsk = null;

  /**
   * Plays at once when there's nothing to resume (one tap, as ever); otherwise asks on the
   * phone, so the TV is never left on a Resume prompt nobody is looking at.
   */
  function playOrAskResume(target, { button = null, onSent = null, dest = null, direct }) {
    const plan = resumePlanFor(target);
    if (!plan) {
      direct();
      return;
    }
    haptic();
    const copy = resumeCopy(target, plan);
    resumeAsk = { target, resumeSecs: plan.resumeSecs, button, onSent, dest: dest || (activeDevice()?.online ? "tv" : "here") };
    setText($("resume-context"), copy.context);
    $("resume-context").hidden = !copy.context;
    setText($("resume-heading"), copy.heading);
    setText($("resume-detail"), copy.detail);
    setText($("resume-continue-label"), copy.resume);
    setText($("resume-restart-label"), "Start from beginning");
    syncNoTv();
    openSheet($("resume-sheet"));
    $("resume-continue").focus?.();
  }

  function playFromResume(choice) {
    const ask = resumeAsk;
    if (!ask) return;
    const startSecs = choice === "restart" ? 0 : ask.resumeSecs;
    const target = Number.isFinite(startSecs) ? { ...ask.target, startSecs } : ask.target;
    if (ask.dest === "here" || !activeDevice()?.online) {
      resumeAsk = null;
      $("resume-sheet").close();
      ask.onSent?.();
      watchHereTitle(target, { button: ask.button });
      return;
    }
    // A refused send (no TV, or the TV just changed) keeps the question up for a second tap.
    if (!playOnTv(target, ask.button)) return;
    resumeAsk = null;
    $("resume-sheet").close();
    ask.onSent?.();
    returnToRemote();
  }

  /** The row's text: tag and title, the meta line, the overview and how far it got. */
  function episodeTextNodes(ep) {
    const head = element("span", "episode-head");
    head.append(element("span", "episode-tag", ep.tag), element("span", "episode-title", ep.title));
    const meta = [
      episodeScore(ep),
      formatRuntime(ep.runtime),
      ep.aired ? null : ep.airDate ? `Airs ${ep.airDate}` : "Not aired yet",
      ep.watched ? "Watched" : null,
    ].filter(Boolean).join(" · ");
    const nodes = [head];
    if (meta) nodes.push(element("span", "episode-meta", meta));
    if (ep.overview) nodes.push(element("span", "episode-overview", ep.overview));
    if (Number.isFinite(ep.progressPct) && ep.progressPct > 1 && !ep.watched) nodes.push(progressBar(ep.progressPct));
    return nodes;
  }

  // Each row's live parts, so a watched toggle updates it in place and focus stays put.
  const episodeParts = new WeakMap();

  function syncEpisodeCheck(check, ep) {
    if (!ep.watched) settleWatchedCheck(check);
    check.dataset.watched = String(Boolean(ep.watched));
    check.setAttribute("aria-label", `Mark ${ep.tag} ${ep.watched ? "unwatched" : "watched"}`);
  }

  function episodeRow(ep) {
    const row = element("li", "episode");
    row.dataset.key = ep.key;
    if (ep.watched) row.dataset.watched = "true";
    if (!ep.aired) row.dataset.upcoming = "true";
    const play = element("button", "episode-play");
    play.type = "button";
    const text = element("span", "episode-text");
    text.append(...episodeTextNodes(ep));
    play.append(svgIcon("i-play", "episode-play-icon"), text);
    tvLabel(play, { lead: `${ep.tag} ${ep.title}. `, aria: true });
    play.disabled = !ep.aired;
    const markSent = () => {
      row.dataset.sent = "true";
      setTimeout(() => delete row.dataset.sent, 2400);
    };
    play.addEventListener("click", () => {
      selectEpisode(ep);
      const dest = activeDevice()?.online ? "tv" : "here";
      playOrAskResume(ep.target, {
        dest,
        onSent: markSent,
        direct: () => {
          if (dest === "here") watchHereTitle(ep.target);
          else playOnTv(ep.target);
        },
      });
    });
    const prints = element("button", "icon-button quiet episode-prints");
    prints.type = "button";
    prints.setAttribute("aria-label", `Choose source for ${ep.tag}`);
    prints.setAttribute("aria-haspopup", "dialog");
    prints.append(svgIcon("i-sources"));
    prints.disabled = !ep.aired;
    prints.addEventListener("click", () => {
      haptic();
      openPrints(ep);
    });
    row.append(play, prints);
    let check = null;
    // Only an episode that has aired can have been watched.
    if (ep.aired && profiles.id !== "guest") {
      check = element("button", "icon-button quiet episode-watched");
      check.type = "button";
      check.append(svgIcon("i-check"));
      syncEpisodeCheck(check, ep);
      check.addEventListener("click", () => toggleEpisodeWatched(ep));
      row.append(check);
    }
    episodeParts.set(row, { text, check });
    return row;
  }

  function episodeRowFor(ep) {
    return [...$("episode-list").children].find((row) => row.dataset.key === ep.key) || null;
  }

  /** Rows by episode key, built once for a bulk update instead of a scan per episode. */
  function episodeRowIndex() {
    return new Map([...$("episode-list").children].map((row) => [row.dataset.key, row]));
  }

  /** Updates the row in place and returns its watched check, if it has one. */
  function refreshEpisodeRow(ep, row = episodeRowFor(ep)) {
    const parts = row && episodeParts.get(row);
    if (!parts) return null;
    if (ep.watched) row.dataset.watched = "true";
    else delete row.dataset.watched;
    parts.text.replaceChildren(...episodeTextNodes(ep));
    if (parts.check) syncEpisodeCheck(parts.check, ep);
    return parts.check;
  }

  /* ---------- Clips: extras of a title, and the videos behind a folder card ---------- */

  const EXTRA_LABEL = {
    featurette: "Featurette",
    deleted_scene: "Deleted scene",
    behind_the_scenes: "Behind the scenes",
    interview: "Interview",
    scene: "Scene",
    short: "Short",
    trailer: "Trailer",
  };

  const isCollection = (mediaId) => typeof mediaId === "string" && mediaId.startsWith("collection:");

  function clipFrom(raw, { label = null } = {}) {
    const mediaId = cleanString(raw?.media_id) || cleanString(raw?.id);
    if (!mediaId) return null;
    return {
      mediaId,
      title: cleanString(raw.title) || cleanString(raw.filename) || "Untitled",
      still: cleanString(raw.still_path),
      label,
      seconds: positiveInt(raw.duration_secs),
      addedAt: Date.parse(raw.added_at) || 0,
      ...progressFrom(raw.progress),
    };
  }

  /** A clip's own line: what it is, how long, and how far this viewer got. */
  function clipTextNodes(clip) {
    const left = isResumableProgress(clip) && clip.progressSecs !== null ? `Stopped at ${clock(clip.progressSecs)}` : null;
    const meta = [clip.label, clip.seconds ? clock(clip.seconds) : null, clip.watched ? "Watched" : left].filter(Boolean).join(" · ");
    const nodes = [element("span", "episode-title", clip.title)];
    if (meta) nodes.push(element("span", "episode-meta", meta));
    if (Number.isFinite(clip.progressPct) && clip.progressPct > 1 && !clip.watched) nodes.push(progressBar(clip.progressPct));
    return nodes;
  }

  function clipRow(clip) {
    const row = element("li", "episode clip");
    row.dataset.key = clip.mediaId;
    const play = element("button", "episode-play");
    play.type = "button";
    const text = element("span", "episode-text");
    const still = artworkUrl(clip.still);
    if (still) play.append(posterNode({ title: clip.title, poster: clip.still }, "poster clip-still", { width: 104, height: 58 }));
    else play.append(svgIcon("i-play", "episode-play-icon"));
    play.append(text);
    tvLabel(play, { lead: `${clip.title}. `, aria: true });
    play.addEventListener("click", () => {
      const dest = activeDevice()?.online ? "tv" : "here";
      const { progressSecs, progressPct, durationSecs, watched } = clip;
      const target = {
        mediaId: clip.mediaId,
        season: null,
        episode: null,
        kind: "movie",
        title: clip.title,
        progress: { progressSecs, progressPct, durationSecs: durationSecs || clip.seconds, watched },
      };
      playOrAskResume(target, {
        dest,
        onSent: () => {
          row.dataset.sent = "true";
          setTimeout(() => delete row.dataset.sent, 2400);
        },
        direct: () => {
          if (dest === "here") watchHereTitle(target);
          else playOnTv(target);
        },
      });
    });
    row.append(play);
    let check = null;
    if (profiles.id !== "guest") {
      check = element("button", "icon-button quiet episode-watched");
      check.type = "button";
      check.append(svgIcon("i-check"));
      check.addEventListener("click", () => toggleClipWatched(clip, sync, check));
      row.append(check);
    }
    function sync() {
      if (clip.watched) row.dataset.watched = "true";
      else delete row.dataset.watched;
      text.replaceChildren(...clipTextNodes(clip));
      if (!check) return;
      if (!clip.watched) settleWatchedCheck(check);
      check.dataset.watched = String(clip.watched);
      check.setAttribute("aria-label", `Mark ${clip.title} ${clip.watched ? "unwatched" : "watched"}`);
    }
    sync();
    return row;
  }

  async function toggleClipWatched(clip, sync, check) {
    const watched = !clip.watched;
    const epoch = profiles.epoch;
    const before = snapshotWatch(clip);
    haptic();
    setWatchedState(clip, watched);
    sync();
    if (watched) drawWatchedCheck(check);
    try {
      await postWatched({ media_id: clip.mediaId, kind: "movie", title: clip.title, watched, scope: "title" });
      loadContinue();
      if (epoch === profiles.epoch) refreshLibraryAfterWatching();
    } catch {
      if (clip.watched === watched) {
        Object.assign(clip, before);
        sync();
      }
      if (epoch === profiles.epoch) toast("Couldn’t update watched");
    }
  }

  function renderTitleExtras(raw) {
    const extras = (Array.isArray(raw) ? raw : [])
      .map((extra) => clipFrom(extra, { label: EXTRA_LABEL[extra?.kind] || null }))
      .filter(Boolean);
    $("title-extras").hidden = extras.length === 0;
    $("extras-list").replaceChildren(...extras.map(clipRow));
  }

  const collection = { id: null, gen: 0, abort: null, sort: "az", clips: [] };

  function forgetCollection() {
    collection.abort?.abort();
    collection.gen++;
    Object.assign(collection, { id: null, clips: [] });
    $("collection-list").replaceChildren();
  }

  function renderCollection() {
    for (const button of $("collection-sort").children) {
      const checked = button.dataset.sort === collection.sort;
      button.setAttribute("aria-checked", String(checked));
      button.tabIndex = checked ? 0 : -1;
    }
    // The brain sends names in the order people count them.
    const clips = collection.sort === "recent"
      ? [...collection.clips].sort((a, b) => b.addedAt - a.addedAt)
      : collection.clips;
    $("collection-sort").hidden = clips.length < 2;
    $("collection-list").replaceChildren(...clips.map(clipRow));
  }

  async function openCollection(title) {
    forgetCollection();
    const abort = new AbortController();
    const gen = collection.gen;
    Object.assign(collection, { id: title.mediaId, abort, sort: "az" });
    setText($("collection-heading"), title.title);
    setText($("collection-count"), title.overview);
    setText($("collection-status"), "Gathering videos…");
    $("collection-retry").hidden = true;
    $("collection-sort").hidden = true;
    openSheet($("collection-sheet"));
    try {
      const res = await getJson(`/api/v1/library/collection/${encodeURIComponent(title.mediaId)}`, abort.signal);
      if (gen !== collection.gen) return;
      collection.clips = (Array.isArray(res?.items) ? res.items : []).map((item) => clipFrom(item)).filter(Boolean);
      const count = collection.clips.length;
      setText($("collection-heading"), cleanString(res?.title) || title.title);
      setText($("collection-count"), `${count} ${count === 1 ? "video" : "videos"}`);
      setText($("collection-status"), count ? "" : "Nothing in this folder.");
      renderCollection();
    } catch (error) {
      if (gen !== collection.gen || abort.signal.aborted) return;
      if (error?.status === 404) {
        setText($("collection-status"), "This folder isn’t in your library any more.");
        return;
      }
      setText($("collection-status"), isContentBlockedError(error) ? contentBlockedMessage(error) : "Couldn’t load this folder.");
      const retry = $("collection-retry");
      retry.hidden = isContentBlockedError(error);
      retry.onclick = () => {
        haptic();
        openCollection(title);
      };
    }
  }

  $("collection-sort").addEventListener("click", (event) => {
    const sort = event.target?.dataset?.sort;
    if (!sort || sort === collection.sort) return;
    hapticDetent();
    collection.sort = sort;
    renderCollection();
  });
  radioKeys($("collection-sort"));

  /* ---------- Mark watched: a film, an episode or a whole season, from the phone ---------- */

  const WATCH_FIELDS = ["watched", "hasProgress", "progressPct", "progressSecs", "durationSecs", "progressDurationSecs"];
  const snapshotWatch = (thing) => Object.fromEntries(WATCH_FIELDS.filter((k) => Object.hasOwn(thing, k)).map((k) => [k, thing[k]]));

  /** Watched means finished; unwatched starts over. Either way the old playhead is gone. */
  function setWatchedState(thing, watched) {
    thing.watched = watched;
    thing.hasProgress = true;
    thing.progressPct = watched ? 100 : null;
    thing.progressSecs = null;
  }

  function postWatched(body) {
    return apiJson("/api/v1/watched", { method: "POST", body, includeSetupToken: false, timeoutMs: 8000 });
  }

  /** Films get a Mark watched button beside Choose Source; series mark by episode or season. */
  // The film whose check is drawing, so an echo for it leaves the draw alone.
  let titleDrawMediaId = null;

  function renderTitleWatched() {
    const button = $("title-watched");
    const title = detail.title;
    const shown = Boolean(title) && detail.mode === "movie" && profiles.id !== "guest";
    if (!shown || title.watched !== true || title.mediaId !== titleDrawMediaId) {
      settleWatchedCheck(button);
      titleDrawMediaId = null;
    }
    button.hidden = !shown;
    if (!shown) return;
    const watched = title.watched === true;
    button.dataset.watched = String(watched);
    setText($("title-watched-label"), watched ? "Watched ✓" : "Mark watched");
    setAttr(button, "aria-label", watched ? `Watched. Mark ${title.title} unwatched` : `Mark ${title.title} watched`);
  }

  async function toggleTitleWatched() {
    const title = detail.title;
    if (!title || detail.mode !== "movie" || profiles.id === "guest") return;
    const watched = title.watched !== true;
    const epoch = profiles.epoch;
    const before = snapshotWatch(title);
    haptic();
    setWatchedState(title, watched);
    renderTitleHeader(title);
    if (watched) {
      titleDrawMediaId = title.mediaId;
      drawWatchedCheck($("title-watched"));
    }
    try {
      await postWatched({
        media_id: title.mediaId,
        kind: "movie",
        title: title.title,
        watched,
        scope: "title",
        ...(title.workId ? { work_id: title.workId } : {}),
      });
      toast(watched ? "Marked as watched" : "Marked unwatched");
      loadContinue();
      if (epoch === profiles.epoch) refreshLibraryAfterWatching();
    } catch {
      // Only put it back if this film is still the one on screen and nobody changed it since.
      if (detail.title === title && title.watched === watched) {
        Object.assign(title, before);
        titleDrawMediaId = null;
        renderTitleHeader(title);
      }
      if (epoch === profiles.epoch) toast("Couldn’t update watched");
    }
  }

  /* ---------- Release Radar: opt in on a title, independent of ordinary Save ---------- */

  function canUseRadar() {
    return profiles.id !== "guest" && !profiles.id.startsWith("viewer:");
  }

  function radarEntry(mediaId, workId = null) {
    const key = canonicalTitleKey(mediaId);
    const work = workId || workIdFromKey(key);
    return (work && radar.items.find((row) => row.work_id === work))
      || radar.items.find((row) => (!work || !row.work_id) && canonicalTitleKey(row.media_id) === key);
  }

  function radarLabel(row) {
    if (!row) return "";
    if (row.state === "ready") {
      if (row.confidence === "confirmed") return "Confirmed";
      if (row.confidence === "likely") return "Likely match";
    }
    if (row.mode === "season" && row.total > 0) return `${row.found} of ${row.total} found`;
    return row.state === "found" ? "Source found" : "Waiting";
  }

  function radarTarget() {
    const title = detail.title;
    if (!title) return null;
    const part = detail.seasons.find((s) => s.key === detail.seasonKey);
    const work = detail.mode === "work" ? part : null;
    const kind = work?.kind || title.kind;
    const season = kind === "movie" ? null : work ? 1 : part?.season ?? detail.hint.season;
    const workId = work?.workId || detail.hint.workId || title.workId;
    return {
      media_id: work?.mediaId || detail.hint.mediaId || title.mediaId,
      kind, title: work?.title || title.title,
      ...(workId ? { work_id: workId } : {}),
      ...(positiveInt(season) ? { season } : {}),
    };
  }

  // An arrival is unacknowledged: Ready, or the earlier Source found milestone.
  function isRadarArrival(row) {
    return Boolean(row?.newly_ready || row?.newly_found);
  }

  function hasNewlyReadyRadar() {
    return canUseRadar() && radar.items.some(isRadarArrival);
  }

  function radarTone(row) {
    if (!row) return "";
    if (row.newly_ready || row.state === "ready") return "ready";
    if (row.newly_found || row.state === "found") return "found";
    return row.state === "waiting" ? "waiting" : "";
  }

  function decorateRadar(node, row) {
    const tone = radarTone(row);
    if (tone) node.dataset.radar = tone;
    else delete node.dataset.radar;
  }

  function savedRadarLabel(row) {
    if (!row) return "";
    if (row.newly_ready) {
      if (row.mode === "season" && positiveInt(row.season)) return `S${row.season} Ready`;
      if (positiveInt(row.season) && positiveInt(row.episode)) return `${formatEpisodeTag(row.season, row.episode)} Ready`;
      return "Newly Ready";
    }
    if (row.newly_found) return row.mode === "season" && positiveInt(row.season) ? `S${row.season} Found` : "Source found";
    return radarLabel(row);
  }

  function arrivalHintFor(item, row) {
    if (!isRadarArrival(row)) return null;
    const next = item?.up_next;
    return row.mode === "season" && next && next.season === row.season
      && item.id === row.media_id && (!row.work_id || item.work_id === row.work_id)
      ? { ...row, episode: positiveInt(next.episode) } : row;
  }

  function acknowledgeRadarOnOpen(row) {
    if (!isRadarArrival(row)) return false;
    const foundOnly = !row.newly_ready;
    radar.items = radar.items.map((item) => (item === row ? { ...item, newly_ready: false, newly_found: false } : item));
    renderRadarIndicators();
    if (!row.revision) return false;
    const epoch = profiles.epoch;
    const serial = ++radar.reading;
    radar.pending = null;
    const body = { mode: "dismiss", media_id: row.media_id, revision: row.revision };
    if (foundOnly) body.milestone = "found";
    if (row.work_id) body.work_id = row.work_id;
    apiJson("/api/v1/radar", { method: "POST", body, includeSetupToken: false }).then((data) => {
      if (epoch !== profiles.epoch || radar.writing || serial !== radar.reading) return;
      if (Array.isArray(data?.items)) applyRadar(data);
    }).catch(() => {
      if (epoch !== profiles.epoch) return;
      radar.dirty = true;
      if (!radar.writing) onRadarChanged();
    });
    return true;
  }

  function renderRadarIndicators() {
    const hasReady = hasNewlyReadyRadar();
    for (const el of [$("browse-section-saved"), $("mode-browse")]) {
      if (!el?.dataset) continue;
      if (hasReady) el.dataset.hasReady = "true";
      else delete el.dataset.hasReady;
    }
  }

  function renderTitleRadar() {
    const panel = $("title-radar");
    const target = radarTarget();
    panel.hidden = !target || !canUseRadar() || (!radar.supported && !radar.error);
    if (panel.hidden) return;
    const liveRow = radarEntry(target.media_id, target.work_id);
    const ack = detail.acknowledgedRadar;
    const ackMatches = ack && (
      (target.work_id && ack.work_id === target.work_id)
      || ((!target.work_id || !ack.work_id) && canonicalTitleKey(ack.media_id) === canonicalTitleKey(target.media_id))
    );
    const row = liveRow
      ? (ackMatches && !isRadarArrival(liveRow) && ack.revision === liveRow.revision ? { ...liveRow, state: ack.state || liveRow.state, confidence: ack.confidence || liveRow.confidence, summary: liveRow.summary || ack.summary } : liveRow)
      : (ackMatches ? ack : null);
    const part = detail.seasons.find((s) => s.key === detail.seasonKey);
    const movie = target.kind === "movie";
    const special = part?.season === 0 || part?.optional;
    const tag = row?.episode ? formatEpisodeTag(row.season, row.episode) : row?.season ? `Season ${row.season}` : "";
    panel.dataset.state = row?.state || "idle";
    setText($("radar-summary"), radar.error ? "Check again" : radarLabel(row) || "Off");
    const found = row?.state === "found" && row.mode !== "season" ? "Source found · Choose Source to play" : radarLabel(row);
    let explanation = row ? [tag, row.summary || found].filter(Boolean).join(" · ")
      : detail.radarNote || "Velvet saves this title and checks for a match in the background.";
    if (row?.confidence === "likely" && row.state === "ready" && !explanation.includes("Some details are inferred.")) {
      explanation += /[.!?]$/.test(explanation) ? " Some details are inferred." : ". Some details are inferred.";
    }
    let checkedText = "";
    if (!radar.error && row?.checked_at > 0) {
      const checked = new Date(row.checked_at * 1000);
      if (Number.isFinite(checked.getTime())) checkedText = `Last checked ${checked.toLocaleString(undefined, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" })}`;
    }
    $("radar-checked").hidden = !checkedText;
    setText($("radar-checked"), checkedText);
    if (!row && !movie && !part) explanation = "Season details are needed to check for a release.";
    if (!row && special) explanation = "Choose a regular season for Release Radar.";
    setText($("radar-status"), radar.error ? "Couldn’t refresh Release Radar." : explanation);
    const coverage = row || radar.error ? "" : radar.coverage;
    $("radar-coverage").hidden = !coverage;
    setText($("radar-coverage"), coverage);
    const select = $("radar-episode");
    const showEpisodes = !movie && !row && !radar.error && !special && detail.episodes.length > 0;
    $("radar-target").hidden = !showEpisodes;
    if (showEpisodes) {
      const next = element("option", "", "Next unwatched episode");
      next.value = "";
      select.replaceChildren(next, ...detail.episodes.map((ep) => {
        const option = element("option", "", `${ep.tag} · ${ep.title}`);
        option.value = ep.key;
        return option;
      }));
      select.value = detail.radarEpisode || "";
    }
    $("radar-copy").hidden = Boolean(row || special || radar.error || (!movie && !part));
    $("radar-season").hidden = Boolean(row || movie || special || radar.error || !part || !target.season);
    setText($("radar-season"), target.kind === "anime" ? `Wait for full season · ${part?.label || "This cour"}` : `Wait for full season · Season ${target.season}`);
    $("radar-stop").hidden = !row || radar.error;
    $("radar-dismiss").hidden = !isRadarArrival(liveRow) || radar.error;
    setText($("radar-dismiss"), liveRow?.newly_found ? "Dismiss this arrival" : "Dismiss from Newly Ready");
    $("radar-retry").hidden = !radar.error;
    for (const id of ["radar-copy", "radar-season", "radar-stop", "radar-dismiss", "radar-episode"]) $(id).disabled = Boolean(radar.writing);
  }

  function renderRadar() {
    if (titleSheet.open) renderTitleRadar();
    renderRadarIndicators();
    if (browse.feed?.startsWith("saved_") || browse.feed?.startsWith("radar_")) {
      for (const node of $("browse-grid").children) {
        const row = radarEntry(node.dataset.id, Number(node.dataset.workId));
        decorateRadar(node, row);
        const tag = node.querySelector?.(".saved-radar");
        if (tag) {
          const label = savedRadarLabel(row);
          tag.hidden = !label;
          setText(tag, label);
        }
      }
    }
  }

  function applyRadar(data, removed = []) {
    if (!Array.isArray(data?.items)) return false;
    radar.items = data.items.filter((row) => cleanString(row?.media_id)
      && !removed.some((matches) => matches(row.media_id, row.work_id)));
    if (detail.acknowledgedRadar) {
      const ack = detail.acknowledgedRadar;
      const live = radarEntry(ack.media_id, ack.work_id);
      if (!live || (ack.revision && live.revision && live.revision !== ack.revision)) {
        detail.acknowledgedRadar = null;
      }
    }
    const coverage = cleanString(data.coverage?.summary);
    if (coverage) radar.coverage = coverage;
    radar.supported = true;
    radar.error = false;
    renderRadar();
    return true;
  }

  function onRadarChanged() {
    if (!canUseRadar()) return;
    if (radar.writing) {
      radar.dirty = true;
      return;
    }
    // A read started before the event could still contain Waiting. Supersede
    // it without closing the sheet, resetting the episode or showing a toast.
    radar.dirty = false;
    radar.reading++;
    radar.pending = null;
    const read = loadRadar();
    if (app.dataset.mode === "browse") {
      loadContinue({ refreshRadar: false });
      if (browse.feed?.startsWith("saved_") || browse.feed?.startsWith("radar_")) {
        loadFeed(browse.feed);
      }
    }
    return read;
  }

  function loadRadar() {
    if (radar.supported === false || !canUseRadar() || radar.writing) return;
    if (radar.pending) return radar.pending;
    const serial = ++radar.reading;
    radar.pending = getJson("/api/v1/radar").then((data) => {
      if (serial !== radar.reading) return;
      if (!applyRadar(data)) radar.supported = false;
      // Every monitored work is Saved. An intervening disconnect can hide
      // its re-enrollment even if our own removal was acknowledged on WS.
      if (radar.supported) confirmSavedMembership((t) => radarEntry(t.mediaId, t.workId));
    }).catch((err) => {
      if (serial !== radar.reading) return;
      if (isUnsupportedError(err)) radar.supported = false;
      else radar.error = true;
      renderTitleRadar();
    }).finally(() => {
      if (serial === radar.reading) radar.pending = null;
    });
    return radar.pending;
  }

  function removeRadarItem(matches) {
    // An older GET must not put an unsaved title back on the arrival rail.
    const reading = Boolean(radar.pending);
    radar.reading++;
    radar.pending = null;
    // The POST also returns a complete snapshot. Remember only removals
    // observed during this write, so unrelated enrollments can still finish.
    if (radar.writing) radar.writing.removed.push(matches);
    radar.items = radar.items.filter((row) => !matches(row.media_id, row.work_id));
    if (detail.acknowledgedRadar && matches(detail.acknowledgedRadar.media_id, detail.acknowledgedRadar.work_id)) {
      detail.acknowledgedRadar = null;
    }
    renderRadar();
    if (reading) loadRadar();
  }

  async function changeRadar(mode) {
    if (radar.writing || !radar.supported || !canUseRadar() || $("title-saved").disabled) return;
    const target = radarTarget();
    if (!target || $(`radar-${mode}`).hidden) return;
    const existing = radarEntry(target.media_id, target.work_id);
    const start = mode === "copy" || mode === "season";
    if (!start && !existing) return;
    const chosen = detail.episodes.find((ep) => ep.key === detail.radarEpisode);
    const body = start ? { ...target, mode } : { media_id: existing.media_id, kind: existing.kind, title: existing.title, mode };
    if (mode === "copy" && chosen?.target.episode) body.episode = chosen.target.episode;
    if (!start && existing.work_id) body.work_id = existing.work_id;
    if (mode === "dismiss") {
      if (typeof existing.revision === "string") body.revision = existing.revision;
      if (!existing.newly_ready) body.milestone = "found";
    }
    const epoch = profiles.epoch;
    const title = detail.title;
    const removed = [];
    radar.reading++;
    radar.pending = null;
    radar.writing = { removed };
    $("title-saved").disabled = true;
    detail.radarNote = "";
    if (mode === "dismiss") {
      radar.items = radar.items.map((item) => (item === existing ? { ...item, newly_ready: false, newly_found: false } : item));
      renderRadarIndicators();
    }
    renderTitleRadar();
    haptic();
    try {
      const data = await apiJson("/api/v1/radar", { method: "POST", body, includeSetupToken: false });
      if (removed.some((matches) => matches(body.media_id, body.work_id)
        || (body.work_id && body.work_id === title.workId && matches(title.mediaId, title.workId)))) {
        radar.dirty = true;
        return;
      }
      if (!applyRadar(data, removed)) throw new Error("Missing Radar list");
      const enrolled = start && radarEntry(body.media_id, body.work_id);
      if (enrolled) applySavedChanged({ ...enrolled, saved: true });
      else if (start && data.outcome === "already_available") {
        // A copy is already playable, so Brain saved the title without monitoring.
        applySavedChanged({ ...body, saved: true });
        if (detail.title === title) detail.radarNote = "Already available · Saved";
        toast("Already available · Saved");
      }
      if (mode === "stop" || mode === "dismiss") {
        if (mode === "stop") detail.acknowledgedRadar = null;
        const matches = savedMatcher(body);
        radar.home = radar.home.filter((item) => !matches(item.id || item.media_id, item.work_id));
        toast(mode === "stop" ? "Radar stopped. Still in Saved." : "Dismissed. Still in Saved.");
      }
      if (app.dataset.mode === "browse") loadContinue({ refreshRadar: false });
    } catch (err) {
      if (epoch !== profiles.epoch) return;
      if (mode === "dismiss") radar.dirty = true;
      if (mode === "dismiss" && err.status === 409) {
        toast("This release changed. Check Release Radar again.");
      } else toast(err.status === 400 ? "Choose a regular episode or season." : "Couldn’t update Release Radar.");
    } finally {
      if (epoch === profiles.epoch) {
        radar.writing = null;
        $("title-saved").disabled = false;
        renderRadar();
        if (radar.dirty) onRadarChanged();
      }
    }
  }

  $("radar-episode").addEventListener("change", () => {
    detail.radarEpisode = $("radar-episode").value || null;
  });
  for (const mode of ["copy", "season", "dismiss", "stop"]) {
    $(`radar-${mode}`).addEventListener("click", () => changeRadar(mode));
  }
  $("radar-retry").addEventListener("click", loadRadar);

  /* ---------- Saved ("save for later"): add or remove any title from the phone ---------- */

  function canonicalTitleKey(mediaId) {
    if (typeof mediaId !== "string") return "";
    const match = /^(?:series|anime|tv):(.+)$/.exec(mediaId.trim());
    return match ? `show:${match[1]}` : mediaId.trim();
  }

  function workIdFromKey(key) {
    const match = /^work:(\d+)$/.exec(key);
    return match ? positiveInt(Number(match[1])) : null;
  }

  // Brain keeps the first Saved key even when another screen uses an alias.
  // Resolve that pair once, before removing any rows that link it to a work.
  function savedMatcher({ media_id, canonical_key, work_id }) {
    const keys = new Set([media_id, canonical_key].map(canonicalTitleKey).filter(Boolean));
    const byKey = (id) => keys.has(canonicalTitleKey(id));
    const workId = positiveInt(work_id) || workIdFromKey(media_id) || workIdFromKey(canonical_key)
      || (byKey(detail.title?.mediaId) && detail.title?.workId)
      || detail.seasons.find((part) => byKey(part.mediaId))?.workId
      || radar.items.find((row) => byKey(row.media_id))?.work_id
      || radar.home.find((item) => byKey(item.id || item.media_id))?.work_id;
    if (workId) keys.add(`work:${workId}`);
    return (id, candidateWork) => workId && candidateWork ? workId === candidateWork : byKey(id);
  }

  function postSaved(body) {
    return apiJson("/api/v1/saved", { method: "POST", body, includeSetupToken: false, timeoutMs: 8000 });
  }

  function renderTitleSaved() {
    const button = $("title-saved");
    if (!button) return;
    const title = detail.title;
    const shown = Boolean(title) && profiles.id !== "guest";
    button.hidden = !shown;
    if (!shown) return;
    const saved = title.saved === true;
    button.dataset.saved = String(saved);
    setText($("title-saved-label"), saved ? "Saved" : "Save");
    setAttr(button, "aria-label", saved ? `Saved. Remove ${title.title} from Saved` : `Save ${title.title} for later`);
  }

  let savedWrite = null;

  // A refreshed Radar entry or Saved tile proves membership. Absence
  // proves nothing on a paginated shelf. An unresolved optimistic removal
  // is still authoritative until Brain has acknowledged it.
  function confirmSavedMembership(contains) {
    if (savedWrite?.observed === false && contains(savedWrite.title)) savedWrite.observed = true;
    const title = detail.title;
    if (!title || title.saved || savedWrite?.observed === null || !contains(title)) return;
    detail.savedOverride = true;
    title.saved = true;
    renderTitleSaved();
  }

  function removeFromSavedFeed(matches) {
    const isRadar = browse.feed?.startsWith("radar_");
    if (!browse.feed?.startsWith("saved_") && !isRadar) return;
    // The page being fetched may still contain this work, including under
    // another alias. Keep unrelated tiles and the current pagination intact.
    browse.savedRemovals?.push(matches);
    const grid = $("browse-grid");
    let removed = false;
    for (const li of [...grid.children]) {
      if (matches(li.dataset.id, Number(li.dataset.workId))) {
        li.remove();
        removed = true;
      }
    }
    if (removed && !grid.children.length) {
      setText(
        $("browse-status"),
        isRadar ? "Nothing waiting on Release Radar." : "Nothing saved here yet. Tap Save on any title to keep it here.",
      );
    }
  }

  function applySavedChanged(event) {
    const mediaId = cleanString(event?.media_id);
    if (!mediaId || typeof event?.saved !== "boolean") return;
    const matches = savedMatcher(event);
    const saved = event.saved;
    if (savedWrite && matches(savedWrite.title.mediaId, savedWrite.title.workId)) savedWrite.observed = saved;
    if (detail.title && matches(detail.title.mediaId, detail.title.workId)) {
      detail.savedOverride = saved;
      detail.title.saved = saved;
      renderTitleSaved();
    }
    if (!saved) removeFromSavedFeed(matches);
    else if (browse.feed?.startsWith("saved_")) loadFeed(browse.feed);
    return matches;
  }

  async function toggleTitleSaved() {
    const title = detail.title;
    if (!title || profiles.id === "guest" || radar.writing || $("title-saved").disabled) return;
    const epoch = profiles.epoch;
    $("title-saved").disabled = true;
    const prev = title.saved === true;
    const gen = detail.gen;
    const saved = !prev;
    const radarRead = radar.reading;
    // An interrupted socket can miss a later change by another phone,
    // even when the POST finishes before the new room list arrives.
    const write = { title, observed: null, channel: rejoiningRoom ? null : socket };
    savedWrite = write;
    if (saved) hapticConfirm();
    else haptic();
    detail.savedOverride = saved;
    title.saved = saved;
    renderTitleSaved();
    if (saved && !reducedMotion() && document.documentElement?.dataset?.input !== "key") {
      const icon = $("title-saved")?.querySelector?.(".icon");
      if (icon && typeof icon.animate === "function") {
        icon.getAnimations?.().forEach((a) => a.cancel());
        icon.animate(
          [{ transform: "scale(0.86)" }, { transform: "scale(1.14)" }, { transform: "scale(1)" }],
          { duration: 220, easing: "cubic-bezier(0.22, 1, 0.36, 1)" },
        );
      }
    }
    if (!saved) removeFromSavedFeed(savedMatcher({ media_id: title.mediaId, work_id: title.workId }));
    try {
      const result = await postSaved({
        media_id: title.mediaId,
        kind: title.kind || "movie",
        title: title.title || "",
        saved,
        ...(title.workId ? { work_id: title.workId } : {}),
      });
      // The socket can deliver our removal and a subsequent enrollment from
      // another phone before this response. Never replay the older removal.
      if (savedWrite !== write || (write.observed !== null && write.observed !== saved)) return;
      if (!saved && write.observed === null) {
        const key = { media_id: title.mediaId, canonical_key: result?.canonical_key, work_id: title.workId };
        const matches = savedMatcher(key);
        // A reconnect can miss both Saved events. If a Radar read overlapped
        // our POST, only a read after its reply can confirm a new enrollment.
        const enrolled = () => radar.items.some((row) => matches(row.media_id, row.work_id));
        if (radarRead !== radar.reading && (radar.pending || enrolled())) {
          await onRadarChanged();
          if (savedWrite !== write || write.observed !== null) return;
          if (radar.supported && !radar.pending && !radar.error && enrolled()) {
            applySavedChanged({ ...key, saved: true });
            return;
          }
        }
        removeFromSavedFeed(matches);
        removeRadarItem(matches);
      }
      if (socket && write.channel === socket) toast(saved ? "Saved for later" : "Removed from Saved");
      if (saved && write.observed === null && browse.feed?.startsWith("saved_")) loadFeed(browse.feed);
    } catch {
      if (epoch !== profiles.epoch || write.observed !== null) return;
      if (gen === detail.gen && detail.title?.saved === saved) {
        detail.savedOverride = prev;
        detail.title.saved = prev;
        renderTitleSaved();
      }
      if (browse.feed?.startsWith("saved_")) loadFeed(browse.feed);
      toast("Couldn’t update Saved");
    } finally {
      if (savedWrite === write) savedWrite = null;
      if (epoch === profiles.epoch) $("title-saved").disabled = false;
    }
  }

  /** The season (or anime part) on screen, when it is one that has episodes to mark. */
  function markableSeason() {
    if (detail.mode === "movie") return null;
    const season = detail.seasons.find((s) => s.key === detail.seasonKey);
    // Specials of a franchise can belong to several parts, so they are marked one by one.
    if (!season || season.kind === "movie" || season.specials) return null;
    return season;
  }

  const airedEpisodes = () => {
    const season = markableSeason();
    return detail.episodes.filter((ep) => ep.aired && Number.isInteger(ep.target?.episode)
      && ep.target.season === (detail.mode === "series" ? season?.season : 1));
  };

  function markSeasonPillWatched(pill, season) {
    if (season.allWatched) pill.dataset.watched = "true";
    else delete pill.dataset.watched;
    pill.setAttribute("aria-label", season.allWatched ? `${season.label}, watched` : season.label);
  }

  /** "Mark season watched", or "unwatched" once every aired episode loaded here is watched. */
  function renderSeasonWatched() {
    const button = $("season-watched");
    const season = markableSeason();
    const aired = airedEpisodes();
    if (!season || !aired.length || profiles.id === "guest") {
      button.hidden = true;
      return;
    }
    const all = aired.every((ep) => ep.watched);
    season.allWatched = all;
    button.hidden = false;
    button.dataset.watched = String(all);
    setText(button, all ? "Mark season unwatched" : "Mark season watched");
    setAttr(button, "aria-label", `Mark ${season.label} ${all ? "unwatched" : "watched"}`);
    const pill = [...$("season-pills").children].find((node) => node.dataset.key === season.key);
    if (pill) markSeasonPillWatched(pill, season);
  }

  function episodeWatchedBody(ep, watched) {
    const target = ep.target;
    const film = !Number.isInteger(target.episode);
    return {
      media_id: target.mediaId,
      kind: target.kind,
      title: cleanString(target.title) || detail.title?.title || ep.title,
      watched,
      scope: film ? "title" : "episode",
      ...(film ? {} : { season: target.season, episode: target.episode }),
      ...(target.workId ? { work_id: target.workId } : {}),
    };
  }

  async function toggleEpisodeWatched(ep) {
    if (profiles.id === "guest") return;
    const watched = !ep.watched;
    const before = snapshotWatch(ep);
    const gen = detail.gen;
    const epoch = profiles.epoch;
    haptic();
    setWatchedState(ep, watched);
    const check = refreshEpisodeRow(ep);
    if (watched) drawWatchedCheck(check);
    renderSeasonWatched();
    try {
      await postWatched(episodeWatchedBody(ep, watched));
      toast(watched ? "Marked as watched" : "Marked unwatched");
      loadContinue();
      if (epoch === profiles.epoch) refreshLibraryAfterWatching();
      refreshDetailNextUp(gen);
    } catch {
      if (gen === detail.gen && ep.watched === watched) {
        Object.assign(ep, before);
        settleWatchedCheck(refreshEpisodeRow(ep));
        renderSeasonWatched();
      }
      if (gen === detail.gen) toast("Couldn’t update watched");
    }
  }

  async function toggleSeasonWatched() {
    const season = markableSeason();
    const aired = airedEpisodes();
    if (!season || !aired.length || profiles.id === "guest") return;
    const watched = !aired.every((ep) => ep.watched);
    const work = detail.mode === "work";
    // When an anime cour has unloaded pages beyond what is on screen, omit the
    // explicit episode slice so the brain marks or unmarks the entire cour.
    const partialCour = work && detail.unitsNext !== null;
    const body = {
      media_id: work ? season.mediaId : detail.title.mediaId,
      kind: work ? "anime" : "series",
      title: detail.title.title,
      watched,
      scope: "season",
      season: work ? aired[0].target.season ?? 1 : season.season,
      ...(partialCour ? {} : { episodes: aired.map((ep) => ({ season: ep.target.season, episode: ep.target.episode, title: ep.title })) }),
      ...(work && season.workId ? { work_id: season.workId } : {}),
    };
    const before = aired.map((ep) => [ep, snapshotWatch(ep)]);
    const gen = detail.gen;
    const seasonGen = detail.seasonGen;
    const epoch = profiles.epoch;
    haptic();
    // Only rows that actually flip to watched can draw; drawVisibleChecks keeps it to a few on screen.
    const rows = episodeRowIndex();
    const fresh = [];
    for (const ep of aired) {
      const changed = ep.watched !== watched;
      setWatchedState(ep, watched);
      const check = refreshEpisodeRow(ep, rows.get(ep.key) || null);
      if (changed && watched && check) fresh.push(check);
    }
    renderSeasonWatched();
    drawVisibleChecks(fresh);
    try {
      await postWatched(body);
      toast(watched ? `${season.label} marked as watched` : `${season.label} marked unwatched`);
      loadContinue();
      if (epoch === profiles.epoch) refreshLibraryAfterWatching();
      refreshDetailNextUp(gen);
    } catch {
      if (gen === detail.gen && seasonGen === detail.seasonGen) {
        const rows = episodeRowIndex();
        for (const [ep, snapshot] of before) {
          Object.assign(ep, snapshot);
          settleWatchedCheck(refreshEpisodeRow(ep, rows.get(ep.key) || null));
        }
        renderSeasonWatched();
      }
      if (gen === detail.gen) toast("Couldn’t update watched");
    }
  }

  /**
   * Quietly refresh only the main Play / Resume CTA after a watched toggle so it
   * reflects the new Up Next episode without resetting the selected season.
   */
  async function refreshDetailNextUp(gen) {
    if (!titleSheet.open || gen !== detail.gen || !detail.title || detail.mode === "movie") return;
    try {
      if (detail.mode === "series") {
        const showId = showIdOf(detail.hint.mediaId || detail.title.mediaId);
        if (!showId) return;
        const res = await getJson(`/api/v1/series/${showId}?inline_specials=1`);
        if (gen !== detail.gen || !titleSheet.open) return;
        showSeriesNextUp(res?.next_up);
      } else if (detail.mode === "work") {
        const work = await getJson(workDetailPath());
        if (gen !== detail.gen || !titleSheet.open) return;
        showWorkNextUp(work?.next_up);
      }
    } catch {
      // Best-effort refresh; keep the current button if the brain is busy.
    }
  }

  /**
   * Scoped watched invalidation from another phone or TV: refresh Continue Watching
   * and, if Title Detail is open on the same title/cour, refresh the active season and Up Next.
   */
  function applyWatchedChanged(event) {
    loadContinue();
    refreshLibraryAfterWatching();
    if (!titleSheet.open || !detail.title) return;
    const mediaId = cleanString(event.media_id);
    const workId = positiveInt(event.work_id);
    const activeSeason = markableSeason();
    const matchesMovie = detail.mode === "movie" && mediaId && mediaId === detail.title.mediaId;
    if (matchesMovie) {
      const watched = Boolean(event.watched);
      detail.title.watched = watched;
      detail.title.progressPct = watched ? 100 : 0;
      detail.title.progressSecs = 0;
      renderTitleHeader(detail.title);
      return;
    }
    const matchesTitle = (mediaId && mediaId === detail.title.mediaId)
      || (mediaId && activeSeason?.mediaId === mediaId)
      || (workId && detail.seasons.some((s) => s.workId === workId));
    if (!matchesTitle) return;
    if (detail.mode === "series" && event.season === 0 && typeof event.watched === "boolean") {
      for (const ep of detail.episodes) {
        if (ep.target.season !== 0 || (event.scope === "season" ? !ep.aired : ep.target.episode !== event.episode)) continue;
        if (ep.watched === event.watched) continue;
        setWatchedState(ep, event.watched);
        refreshEpisodeRow(ep);
      }
      const specials = detail.seasons.find((s) => s.season === 0);
      if (specials && !event.watched) specials.allWatched = false;
      renderSeasonWatched();
    }
    if (event.scope === "season" && detail.seasonKey && seasonEventDiverges(event, activeSeason)) {
      selectSeason(detail.seasonKey);
    }
    refreshDetailNextUp(detail.gen);
  }

  /**
   * Whether a season watched_changed needs the open season's rows reloaded. A change to
   * another season or cour leaves them alone, and so does one the loaded rows already
   * show (this phone's own echo), which keeps the selection, loaded pages, focus and a
   * cascade in flight. Anything the rows disagree with reloads from the brain, as before.
   */
  function seasonEventDiverges(event, season) {
    // The Specials list has no regular episodes.
    if (detail.mode === "work" && detail.seasonKey === "specials" && event.season !== 0) return false;
    if (!season) return true;
    const workId = positiveInt(event.work_id);
    if (detail.mode === "work" && workId && season.workId && workId !== season.workId) return false;
    if (detail.mode === "series" && Number.isInteger(event.season) && Number.isInteger(season.season) && event.season !== season.season) return false;
    if (typeof event.watched !== "boolean") return true;
    const aired = airedEpisodes();
    return !aired.length || aired.some((ep) => Boolean(ep.watched) !== event.watched);
  }

  /**
   * Progress from the TV or another phone (`watch_progress` / `progress_updated`): an open
   * Title Detail follows it, the film's button and every matching episode row.
   */
  function applyProgressEvent(event) {
    const p = event.progress && typeof event.progress === "object" ? event.progress : event;
    const mediaId = cleanString(p.media_id);
    if (!mediaId || !titleSheet.open || !detail.title) return;
    const fresh = progressFrom(p);
    const apply = (thing) => {
      thing.hasProgress = true;
      thing.watched = fresh.watched;
      thing.progressPct = fresh.progressPct;
      thing.progressSecs = fresh.progressSecs;
      if (fresh.durationSecs !== null) thing.durationSecs = fresh.durationSecs;
    };
    const units = Array.isArray(p.episodes) && p.episodes.length
      ? p.episodes.map((e) => ({ season: Number.isInteger(e?.season) ? e.season : p.season, episode: e?.episode }))
      : [{ season: p.season, episode: p.episode }];
    const title = detail.title;
    if (detail.mode === "movie" && mediaId === title.mediaId && !Number.isInteger(p.episode)) {
      title.watched = fresh.watched;
      title.progressPct = fresh.progressPct;
      title.progressSecs = fresh.progressSecs;
      if (fresh.durationSecs !== null) title.progressDurationSecs = fresh.durationSecs;
      renderTitleHeader(title);
      return;
    }
    let changed = false;
    for (const ep of detail.episodes) {
      const target = ep.target;
      if (target.mediaId !== mediaId) continue;
      const film = !Number.isInteger(target.episode);
      const hit = film
        ? !Number.isInteger(p.episode)
        : units.some((u) => u.episode === target.episode && (u.season ?? target.season) === target.season);
      if (!hit) continue;
      apply(ep);
      refreshEpisodeRow(ep);
      changed = true;
    }
    if (changed) renderSeasonWatched();
  }

  function selectEpisode(ep) {
    detail.selectedKey = ep.key;
    detail.radarEpisode = ep.key;
    renderTitleRadar();
    for (const row of $("episode-list").children) {
      if (row.dataset.key === ep.key) {
        row.dataset.selected = "true";
        row.setAttribute("aria-current", "true");
      } else {
        delete row.dataset.selected;
        row.removeAttribute("aria-current");
      }
    }
    updatePrintsTarget();
  }

  /** What "Choose print" resolves: the selected episode, else the Play button's target. */
  function printsTarget() {
    const ep = detail.episodes.find((e) => e.key === detail.selectedKey);
    if (ep) return { ...ep.target, label: ep.label || ep.tag };
    const target = detail.primaryTarget;
    if (!target) return null;
    const fields = playFields(target);
    return { ...target, label: fields.episode !== null ? formatEpisodeTag(fields.season, fields.episode) : "" };
  }

  function printsDestMode() {
    return activeDevice()?.online && detail.printsDest !== "here" ? "tv" : "here";
  }

  function updatePrintsTarget() {
    const target = printsTarget();
    const online = Boolean(activeDevice()?.online);
    const dest = printsDestMode();
    const name = tvName();
    const here = hereNoun(hereScreen.form);
    const destEl = $("prints-dest");
    if (destEl) {
      destEl.hidden = !online;
      const tvBtn = $("prints-dest-tv");
      const hereBtn = $("prints-dest-here");
      if (tvBtn) {
        setText(tvBtn, name || "TV");
        setAttr(tvBtn, "aria-checked", String(dest === "tv"));
        tvBtn.tabIndex = dest === "tv" ? 0 : -1;
      }
      if (hereBtn) {
        setText(hereBtn, hereTitle());
        setAttr(hereBtn, "aria-checked", String(dest === "here"));
        hereBtn.tabIndex = dest === "here" ? 0 : -1;
      }
    }
    setText(
      $("prints-hint"),
      dest === "here"
        ? `Every print your brain found, ranked for ${here}. Pick one to play right here.`
        : `Every print your brain found, ranked for ${name || "your TV"}. Pick one to play exactly that.`,
    );
    setText($("prints-target"), target?.label || "");
    if ($("prints-sheet").open && printsKeyFor(target) !== detail.printsKey) loadPrints();
  }

  /**
   * Choose Source: its own sheet over Title Detail. An episode row names its
   * episode; the Title Detail button names the Play target. Always re-resolves,
   * so a reopened sheet never shows a list for something else.
   */
  function openPrints(ep = null) {
    if (ep) selectEpisode(ep);
    detail.printsDest = activeDevice()?.online ? "tv" : "here";
    updatePrintsTarget();
    openSheet($("prints-sheet"));
    loadPrints();
  }

  /** Prints are specific to one title/episode and ranked for one target screen. */
  function printsKeyFor(target) {
    const dest = printsDestMode();
    return target ? JSON.stringify({ ...playFields(target), dest, tv: dest === "tv" ? activeDevice()?.id || null : null }) : null;
  }

  /** StreamResolveRequest for the print picker, ranked for the active TV or this screen. */
  function streamResolveBody(title, target, item, deviceId, screen = null) {
    const native = Number.isInteger(target.workId) && target.workId > 0;
    const kind = target.kind === "movie" ? "movie" : native ? "anime" : title.kind;
    const ids = item?.ids && typeof item.ids === "object" && !native
      ? item.ids
      : { tmdb: native ? null : tmdbIdOf(target.mediaId), imdb: native ? null : imdbIdOf(target.mediaId), trakt: null };
    const fields = playFields(target);
    // A native spine film resolves as itself: its own title and year (or none),
    // never the parent series' name, year or external ids.
    const nativeFilm = native && kind === "movie";
    return {
      media_id: target.mediaId,
      ids,
      kind,
      title: nativeFilm ? cleanString(target.title) || title.title : title.title,
      year: nativeFilm ? positiveInt(target.year) : title.year,
      season: native ? (kind === "movie" ? null : target.season === 0 ? 0 : 1) : fields.season,
      episode: native ? (kind === "movie" ? null : positiveInt(target.unit)) : fields.episode,
      device_id: deviceId || null,
      ...(native ? { work_id: target.workId } : {}),
      ...(native && kind !== "movie" && positiveInt(target.unit) ? { unit: target.unit } : {}),
      ...(!deviceId && screen ? { screen } : {}),
    };
  }

  /** "4K · DV · Atmos" style facts for one print, quietest last. */
  function printBadges(candidate) {
    const parsed = candidate?.parsed || {};
    const res = Number(parsed.resolution);
    const hdr = cleanString(parsed.hdr);
    const audio = cleanString(parsed.audio);
    const badges = [
      res >= 2160 ? "4K" : res >= 1080 ? "1080p" : res >= 720 ? "720p" : res > 0 ? `${res}p` : null,
      hdr && hdr !== "SDR" ? hdr : null,
      parsed.is_remux ? "Remux" : parsed.is_webdl ? "WEB-DL" : null,
      audio && audio !== "UNKNOWN" ? [audio === "TRUEHD" ? "TrueHD" : audio, cleanString(parsed.channels)].filter(Boolean).join(" ") : null,
      candidate?.optical_badge === "optical_native" ? "Optical native" : null,
      candidate?.cached ? "Cached" : null,
    ];
    return badges.filter(Boolean);
  }

  function formatSize(bytes) {
    if (!Number.isFinite(bytes) || bytes <= 0) return null;
    const gb = bytes / 1e9;
    return gb >= 1 ? `${gb.toFixed(gb >= 10 ? 0 : 1)} GB` : `${Math.round(bytes / 1e6)} MB`;
  }

  function airedSummary(plan) {
    if (!Number.isInteger(plan.aired) || !Number.isInteger(plan.remaining)) return "Airing dates unknown";
    const parts = [`${plan.aired} aired`, `${plan.remaining} from here`];
    if (plan.future > 0 && Number.isInteger(plan.future)) parts.push(`${plan.future} unaired`);
    if (plan.schedule_unknown) parts.push("Some dates unknown");
    return parts.join(" · ");
  }

  function forgetButton(container, pin, onSuccess) {
    const button = element("button", "text-button compact-link", "Forget print");
    button.type = "button";
    button.addEventListener("click", async () => {
      if (button.disabled) return;
      haptic();
      const restore = document.activeElement === button;
      const failed = message => {
        const note = element("span", "diag-row-hint", message);
        note.setAttribute("role", "alert");
        button.remove();
        container.append(note);
        if (restore) { note.tabIndex = -1; note.focus(); }
      };
      if (await forgetPrint(button, pin, failed)) await onSuccess(restore);
    });
    return button;
  }

  function showSeason(plan, gen, key) {
    const bar = $("prints-season");
    bar.replaceChildren();
    bar.hidden = !plan;
    if (!plan) return;
    bar.append(element("span", "", airedSummary(plan)));
    const pin = printRevision(plan.work_id, plan.remembered);
    if (pin) {
      bar.append(forgetButton(bar, pin, async restore => {
        if (gen !== detail.printsGen || key !== printsKeyFor(printsTarget()) || !$("prints-sheet").open) return;
        await loadPrints();
        if (restore && gen + 1 === detail.printsGen && $("prints-sheet").open && document.activeElement === document.body) {
          ($("print-list").querySelector(".print-play") || $("prints-retry")).focus();
        }
      }));
    } else if (plan.forgotten) {
      bar.append(element("span", "", "Automatic pinning off"));
    }
  }

  async function loadPrints() {
    const target = printsTarget();
    const status = $("prints-status");
    const list = $("print-list");
    showSeason(null);
    $("prints-retry").hidden = true;
    if (!target) {
      setText(status, "Pick an episode first.");
      return;
    }
    detail.printsAbort?.abort();
    const abort = new AbortController();
    detail.printsAbort = abort;
    const gen = ++detail.printsGen;
    const key = printsKeyFor(target);
    detail.printsKey = key;
    const prevHeight = list.offsetHeight || 0;
    if (prevHeight > 0 && list.style) list.style.minHeight = `${prevHeight}px`;
    if (list.children.length) list.dataset.loading = "true";
    setText(status, "Finding the best prints for your setup…");
    try {
      const dest = printsDestMode();
      const res = await apiJson("/api/v1/streams/resolve", {
        method: "POST",
        picker: dest === "tv",
        body: streamResolveBody(
          detail.title,
          target,
          detail.item,
          dest === "tv" ? activeDevice()?.id : null,
          dest === "here" ? screenCaps() : null,
        ),
        signal: abort.signal,
        timeoutMs: 45000,
        includeSetupToken: false,
      });
      if (gen !== detail.printsGen) return;
      // Bind by input position before filtering and sorting. IDs need not
      // be unique across suppliers. Never join on a display name.
      const evidence = new Map();
      if (dest === "tv" && (target.episode != null || target.unit != null)) {
        const plan = res?.season_plan;
        if (Array.isArray(plan?.sources)) {
          showSeason(plan, gen, key);
          for (const row of plan.sources) {
            const candidate = Number.isSafeInteger(row?.index) && res.candidates?.[row.index];
            if (candidate) evidence.set(candidate, row);
          }
        }
      }
      const all = (Array.isArray(res?.candidates) ? res.candidates : []).filter((c) => c && cleanString(c.id));
      const candidates = all.slice(0, 40);
      const ids = new Set(), repeated = new Set();
      // Include hidden rows. Watch Here and older TVs only receive the id,
      // so a duplicate outside the sheet can still change the selected file.
      for (const c of all) {
        const id = cleanString(c.id);
        if (ids.has(id)) repeated.add(id);
        ids.add(id);
      }
      if (!candidates.length) {
        list.replaceChildren();
        setText(status, "No prints found for this one yet.");
        return;
      }
      const best = cleanString(res?.auto_play?.id);
      const autoId = repeated.has(best) ? null : best;
      // The TV's own pick leads, so "best first" is literally true.
      candidates.sort((a, b) => Number(b.id === autoId) - Number(a.id === autoId));
      setText(status, `${candidates.length} print${candidates.length === 1 ? "" : "s"}, best first`);
      list.replaceChildren(...candidates.map(c => {
        const row = evidence.get(c);
        const pick = cleanString(row?.pick_id);
        // v0.1.2 TVs use only stream_id. Give them a unique raw id, never
        // a duplicate that could play the wrong file. New TVs always check
        // the exact pick against their own fresh resolve when supplied.
        const id = cleanString(c.id);
        const legacy = repeated.has(id) || (row?.remembered && !pick) ? pick : id;
        return printRow(c, target, c.id === autoId, gen, key, row?.line, legacy, pick);
      }));
    } catch (error) {
      if (gen !== detail.printsGen || abort.signal.aborted) return;
      list.replaceChildren();
      setText(status, codedPlaybackMessage(error) || "Couldn’t find prints. Check your Velvet Brain and try again.");
      $("prints-retry").hidden = isContentBlockedError(error);
    } finally {
      if (gen === detail.printsGen) {
        delete list.dataset.loading;
        if (list.style) list.style.minHeight = "";
      }
    }
  }

  function printRow(candidate, target, isBest, gen, key, seasonLine, streamId, seasonPick) {
    const row = element("li", "print");
    if (candidate.veto) row.dataset.veto = "true";
    const button = element("button", "print-play");
    button.type = "button";
    const top = element("span", "print-top");
    const badges = element("span", "print-badges");
    for (const badge of printBadges(candidate)) {
      badges.append(element("span", /optical|cached/i.test(badge) ? "badge accent" : "badge", badge));
    }
    if (isBest) badges.prepend(element("span", "badge best", "Best match"));
    top.append(badges);
    const name = element("span", "print-name", cleanString(candidate.raw_title) || cleanString(candidate.filename) || "Unnamed source");
    const facts = [
      formatSize(candidate.size_bytes),
      cleanString(candidate.release_group),
      cleanString(candidate.debrid_provider) || cleanString(candidate.provider),
      !candidate.cached && Number.isInteger(candidate.seeders) && candidate.seeders > 0 ? `${candidate.seeders} seeders` : null,
    ].filter(Boolean).join(" · ");
    button.append(top, name);
    if (seasonLine) button.append(element("span", "print-season", seasonLine));
    if (facts) button.append(element("span", "print-facts", facts));
    const why = cleanString(candidate.veto_line) || cleanString(candidate.provenance);
    if (why) button.append(element("span", "print-why", why));
    if (!streamId) {
      button.disabled = true;
      button.append(element("span", "print-why", "Can’t identify this print. Choose another source."));
      row.append(button);
      return row;
    }
    const evidence = seasonLine ? `${seasonLine}. ` : "";
    tvLabel(button, { prefix: "Play this print", lead: `${printBadges(candidate).join(", ")}. ${name.textContent}. ${evidence}`, aria: true });
    button.addEventListener("click", () => {
      // A print is a file for one episode, ranked for one TV: never send it
      // once the selection or the TV has moved on.
      if (gen !== detail.printsGen || key !== detail.printsKey || key !== printsKeyFor(printsTarget())) {
        toast("Those prints were for another pick. Finding fresh ones…");
        loadPrints();
        return;
      }
      const exact = { ...target, streamId, seasonPick };
      const dest = printsDestMode();
      const markSent = () => {
        row.dataset.sent = "true";
        setTimeout(() => delete row.dataset.sent, 2400);
      };
      playOrAskResume(exact, {
        dest,
        onSent: markSent,
        direct: () => {
          if (dest === "here") {
            markSent();
            watchHereTitle(exact);
            return;
          }
          if (!playOnTv(exact)) return;
          markSent();
          returnToRemote();
        },
      });
    });
    row.append(button);
    return row;
  }

  $("prints-dest")?.addEventListener("click", (event) => {
    const btn = event.target?.closest?.("[data-dest]");
    if (!btn) return;
    const next = btn.dataset.dest === "here" ? "here" : "tv";
    if (detail.printsDest === next) return;
    haptic();
    detail.printsDest = next;
    updatePrintsTarget();
  });

  $("title-play").addEventListener("click", () => {
    const target = detail.primaryTarget;
    if (!target) return;
    const button = $("title-play");
    const dest = activeDevice()?.online ? "tv" : "here";
    playOrAskResume(target, {
      button,
      dest,
      direct: () => {
        if (dest === "here") watchHereTitle(target, { button });
        else if (playOnTv(target, button)) returnToRemote();
      },
    });
  });

  $("title-watch-here")?.addEventListener("click", () => {
    const target = detail.primaryTarget;
    if (!target) return;
    const button = $("title-watch-here");
    playOrAskResume(target, {
      button,
      dest: "here",
      direct: () => watchHereTitle(target, { button }),
    });
  });
  $("resume-continue").addEventListener("click", () => playFromResume("resume"));
  $("resume-restart").addEventListener("click", () => playFromResume("restart"));
  $("resume-sheet").addEventListener("close", () => {
    resumeAsk = null;
  });
  $("title-watched").addEventListener("click", () => toggleTitleWatched());
  $("title-saved")?.addEventListener("click", () => toggleTitleSaved());
  $("title-trailer")?.addEventListener("click", () => { haptic(); openTitleTrailer(); });
  $("title-remove-history")?.addEventListener("click", () => { haptic(); removeTitleFromHistory(); });
  $("title-pin-clear")?.addEventListener("click", () => { haptic(); clearWorkPin(); });
  for (const btn of $("title-audio-pref")?.children || []) {
    btn.addEventListener("click", () => {
      haptic();
      setWorkAudioMode(btn.dataset?.audioMode);
    });
  }
  radioKeys($("title-audio-pref"));
  radioKeys($("prints-dest"));
  $("season-watched").addEventListener("click", () => toggleSeasonWatched());
  $("title-sources").addEventListener("click", () => {
    haptic();
    openPrints();
  });
  $("prints-sheet").addEventListener("close", () => {
    invalidatePrints();
  });
  $("prints-retry").addEventListener("click", () => {
    haptic();
    loadPrints();
  });
  titleSheet.addEventListener("close", () => {
    cancelReturnToRemote();
    if ($("resume-sheet").open) $("resume-sheet").close();
    if ($("prints-sheet").open) $("prints-sheet").close();
    if ($("reviews-sheet")?.open) $("reviews-sheet").close();
    clearSent($("title-play"));
    detail.abort?.abort();
    detail.seasonAbort?.abort();
    detail.reception = null;
    detail.revealedSpoilers = new Set();
    renderTitleReception();
    invalidatePrints();
    detail.gen++;
    detail.acknowledgedRadar = null;
    if (detail.refreshSavedOnClose) {
      detail.refreshSavedOnClose = false;
      if (browse.feed?.startsWith("saved_")) loadFeed(browse.feed);
    }
  });
  radioKeys($("season-pills"));
  {
    const body = titleSheet.querySelector(".title-body");
    body?.addEventListener("scroll", () => {
      const scrolled = String(body.scrollTop > 120);
      if (body.dataset.scrolled !== scrolled) body.dataset.scrolled = scrolled;
    }, { passive: true });
  }

  /* ---------- Connection Sheet: every title by one director, studio or collection ---------- */

  const connectionSheet = $("connection-sheet");
  /**
   * `strip` is the whole Title Detail strip in the brain's order, the open wall
   * included, and never reordered: tapping a chip only moves `active`. `origin`
   * is the title the viewer came from, kept for the whole visit.
   */
  const wall = { gen: 0, abort: null, conn: null, strip: [], active: 0, origin: { title: null, keys: new Set() }, items: [], tiles: new Map() };

  /**
   * Opens (or switches in place) the sheet for one connection. Local works paint
   * first from this brain's graph; the full answer then settles the grid into
   * the brain's own order. Tapping a poster opens its Title Detail.
   */
  function openConnection(conn, { strip = [], origin = null, swap = false } = {}) {
    if (!conn) return;
    wall.abort?.abort();
    const abort = new AbortController();
    const gen = ++wall.gen;
    let nextStrip = swap ? wall.strip : strip.slice(0, MAX_CONNECTIONS);
    if (!nextStrip.some((c) => sameConnection(c, conn))) nextStrip = [conn, ...nextStrip].slice(0, MAX_CONNECTIONS);
    const active = nextStrip.findIndex((c) => sameConnection(c, conn));
    Object.assign(wall, {
      abort,
      conn: nextStrip[active],
      strip: nextStrip,
      active,
      origin: swap
        ? wall.origin
        : { title: cleanString(origin?.title), keys: new Set(origin ? itemKeys({ id: origin.mediaId, kind: origin.kind, ids: origin.ids }) : []) },
      items: [],
      tiles: new Map(),
    });
    clearSentWithin(connectionSheet);
    renderConnectionHead();
    setText($("connection-summary"), "Gathering titles…");
    $("connection-retry").hidden = true;
    const grid = $("connection-grid");
    if (swap && grid.children.length) {
      const prevH = grid.offsetHeight || 0;
      if (prevH > 0 && grid.style) grid.style.minHeight = `${prevH}px`;
      grid.dataset.loading = "true";
      wall.pendingSwap = true;
    } else {
      wall.pendingSwap = false;
      grid.replaceChildren();
    }
    if (swap && !reducedMotion() && document.documentElement?.dataset?.input !== "key") {
      // The switch is in place: composited WAAPI fade without forced layout reflow.
      const body = connectionSheet.querySelector(".sheet-body");
      if (typeof body?.animate === "function") {
        body.getAnimations?.().forEach((a) => a.cancel());
        body.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 280, easing: "cubic-bezier(0.22, 1, 0.36, 1)" });
      }
    }
    renderConnectionStrip();
    syncNoTv();
    openSheet(connectionSheet);
    if (!swap) connectionSheet.querySelector(".sheet-body").scrollTop = 0;
    loadConnectionWall(gen, abort.signal);
  }

  /** Switches the open wall to strip slot `index`; the strip itself never reorders. */
  function switchWall(index) {
    const conn = wall.strip[index];
    if (!conn || index === wall.active) return;
    openConnection(conn, { swap: true });
  }

  /** "From <Origin>" anchors the sheet; without one (a search hop) the role leads. */
  function renderConnectionHead() {
    const { conn, origin, strip } = wall;
    const role = CONNECTION_ROLES[conn.role];
    const anchored = Boolean(origin.title);
    // A single connection has no strip to name its role, so the eyebrow does.
    const eyebrow = !anchored ? conn.noun.toUpperCase() : strip.length > 1 ? `From ${origin.title}` : `From ${origin.title} · ${conn.noun}`;
    setText($("connection-role"), eyebrow);
    setText($("connection-heading"), role.heading ? role.heading(conn.name) : conn.name);
    const grid = $("connection-grid");
    grid.setAttribute("aria-label", role.gridLabel ? role.gridLabel(conn.name) : `Titles by ${conn.name}`);
  }

  function renderConnectionStrip() {
    const row = $("connection-siblings");
    // A keyboard switch keeps focus on the chip you chose; chips never move.
    const focusedTab = wall.strip.length ? [...row.children].indexOf(document.activeElement) : -1;
    row.hidden = wall.strip.length < 2;
    row.replaceChildren(...wall.strip.map((conn, index) => {
      const chip = connectionChip(conn, () => switchWall(index), { tab: true });
      const selected = index === wall.active;
      chip.setAttribute("aria-selected", String(selected));
      chip.setAttribute("aria-controls", "connection-grid");
      chip.tabIndex = selected ? 0 : -1;
      chip.dataset.index = String(index);
      return chip;
    }));
    if (focusedTab >= 0) row.children[wall.active]?.focus({ preventScroll: true });
  }

  /** Left/Right (and Home/End) move between the strip's tabs, activating as they go. */
  $("connection-siblings").addEventListener("keydown", (event) => {
    const tabs = [...$("connection-siblings").children];
    const index = tabs.indexOf(document.activeElement);
    if (index < 0 || !tabs.length) return;
    const target = { ArrowRight: (index + 1) % tabs.length, ArrowLeft: (index - 1 + tabs.length) % tabs.length, Home: 0, End: tabs.length - 1 }[event.key];
    if (target === undefined) return;
    event.preventDefault?.();
    tabs[target].focus({ preventScroll: true });
    switchWall(target);
  });

  /**
   * Settles the grid into `items` order, reusing tiles already on screen so
   * art never reloads. Scroll position and keyboard focus stay put.
   */
  function reorderConnectionGrid(grid, items) {
    const used = new Set();
    const nodes = [];
    for (const item of items) {
      const shown = itemKeys(item).map((key) => wall.tiles.get(key)).find((li) => li && !used.has(li));
      const node = shown || connectionTile(item);
      if (!node) continue;
      used.add(node);
      nodes.push(node);
    }
    const body = connectionSheet.querySelector(".sheet-body");
    const scrollTop = body.scrollTop;
    const active = document.activeElement;
    const focused = active && typeof grid.contains === "function" && grid.contains(active) ? active : null;
    grid.replaceChildren(...nodes);
    body.scrollTop = scrollTop;
    focused?.focus({ preventScroll: true });
  }

  async function loadConnectionWall(gen, signal) {
    const { conn } = wall;
    const path = `/api/v1/connections/${encodeURIComponent(conn.kind)}/${encodeURIComponent(conn.id)}`;
    const params = new URLSearchParams({ role: conn.role });
    const device = activeDevice();
    if (device?.id) params.set("device", device.id);
    const apply = (res, { canonical = false } = {}) => {
      if (gen !== wall.gen) return;
      const incoming = Array.isArray(res?.items) ? res.items : [];
      const grid = $("connection-grid");
      if (wall.pendingSwap) {
        wall.pendingSwap = false;
        grid.replaceChildren();
        delete grid.dataset.loading;
        if (grid.style) grid.style.minHeight = "";
      }
      if (canonical && wall.items.length) {
        // The full answer is in the brain's canonical order (newest first for people and
        // studios, release order for collections); local works it left out stay at the end.
        const merged = mergeSearchResults(incoming, wall.items);
        wall.items = merged;
        reorderConnectionGrid(grid, merged);
      } else {
        const merged = mergeSearchResults(wall.items, incoming);
        const fresh = merged.slice(wall.items.length);
        wall.items = merged;
        grid.append(...fresh.map(connectionTile).filter(Boolean));
      }
      const summary = cleanString(res?.summary);
      if (summary) setText($("connection-summary"), summary);
    };
    try {
      apply(await getJson(`${path}?${params}&local=1`, signal));
    } catch { /* the full answer below still paints */ }
    try {
      apply(await getJson(`${path}?${params}`, signal), { canonical: true });
      if (gen === wall.gen && !wall.items.length) {
        if (wall.pendingSwap) {
          wall.pendingSwap = false;
          $("connection-grid").replaceChildren();
        }
        setText($("connection-summary"), "No titles here yet.");
      }
    } catch {
      if (gen !== wall.gen || signal.aborted) return;
      if (wall.items.length) return;
      setText($("connection-summary"), "Couldn’t reach your Velvet Brain for these titles.");
      const retry = $("connection-retry");
      retry.hidden = false;
      retry.onclick = () => {
        haptic();
        retry.hidden = true;
        setText($("connection-summary"), "Gathering titles…");
        loadConnectionWall(gen, signal);
      };
    }
  }

  function connectionTile(item) {
    const title = titleFromItem(item);
    if (!title) return null;
    cacheMedia(title.mediaId, item);
    const li = element("li", "grid-item");
    li.dataset.id = title.mediaId;
    for (const key of itemKeys(item)) if (!wall.tiles.has(key)) wall.tiles.set(key, li);
    const open = element("button", "tile");
    open.type = "button";
    const art = posterNode(title, "tile-art", { fallback: "title", width: 112, height: 168 });
    if (itemKeys(item).some((key) => wall.origin.keys.has(key))) {
      // The film you came from keeps a small champagne dot.
      li.dataset.origin = "true";
      art.append(element("span", "origin-dot"));
    }
    open.append(art, element("span", "tile-title", title.title));
    const watched = item.progress?.watched === true;
    const meta = [title.year, watched ? "Watched" : null].filter(Boolean).join(" · ");
    if (meta) open.append(element("span", "tile-meta", meta));
    // Like Browse and Tonight: a tap opens the title (never interrupts the living room),
    // and its own crew chips hop on to the next wall.
    open.addEventListener("click", () => {
      haptic();
      openTitle(title);
    });
    li.append(open);
    return li;
  }

  connectionSheet.addEventListener("close", () => {
    wall.abort?.abort();
    wall.gen++;
    cancelReturnToRemote();
  });

  /* ---------- Browse: the couch catalog, silently on the phone ---------- */

  const BROWSE_SECTIONS = {
    movies: { trending: "trending_movies", trendingLabel: "Trending", history: "history_movies", groups: [["studio", "Studios"], ["genre", "Genres"], ["list", "Lists"]] },
    tv: { trending: "trending_tv", trendingLabel: "Trending", history: "history_tv", groups: [["network", "Networks"], ["genre", "Genres"], ["list", "Lists"]] },
    anime: { trending: "trending_anime", trendingLabel: "Trending", history: "history_anime", groups: [["studio", "Studios"], ["genre", "Genres"], ["list", "Lists"]], season: true },
    // Opt-in: reachable only while the household has Wrestling on (see `applyWrestling`).
    wrestling: { trending: "wrestling_this_week", trendingLabel: "This Week", groups: [["promotion", "Promotions"], ["show", "Shows"], ["event", "Events"]] },
    saved: { saved: true },
    // Conditional: shown only when the viewer has local libraries or enabled media-server adapters.
    library: { library: true },
  };

  /**
   * Shelf groups for one section from the brain's real discovery catalogs:
   * `[{ key, label, chips: [{ id, label }], defaultChip }]`. Trending is a
   * single feed; the rest are chip rows. Empty groups are dropped. When the
   * brain offers Tonight's Screening Plan, Movies lead with a Tonight group
   * whose chips are lights-out picks (the Ends Before list folds into it).
   */
  function lightsOutChips(lightsOut) {
    const times = new Set(LIGHTS_OUT_PRESETS);
    // A custom time keeps its own selected chip beside the presets, in clock order.
    if (lightsOut !== null) times.add(lightsOut);
    return [
      ...[...times].sort((a, b) => eveningOrder(a) - eveningOrder(b)).map((mins) => ({ id: `lights:${mins}`, label: lightsOutLabel(mins) })),
      { id: "lights:off", label: "Off" },
      { id: LIGHTS_OUT_CUSTOM, label: "Custom…", action: true },
    ];
  }

  /** Libraries with a tab of their own, or smart playlists. An id with a colon would read as another feed. */
  function libraryPlacesFrom(raw) {
    return (Array.isArray(raw) ? raw : [])
      .map((tab) => ({ id: cleanString(tab?.id), label: cleanString(tab?.label) || cleanString(tab?.id) }))
      .filter((tab) => tab.id && !tab.id.includes(":"));
  }

  function shelfGroupsFor(section, categories, { lightsOut = DEFAULT_LIGHTS_OUT, includeHistory = false, library = null } = {}) {
    const tonightMins = lightsOut === null ? null : lightsOutMinsFrom(lightsOut) ?? DEFAULT_LIGHTS_OUT;
    const spec = BROWSE_SECTIONS[section];
    if (!spec) return [];
    if (spec.library) {
      const sort = browse.librarySort === "az" ? "az" : "recent";
      const makeGroup = (key, label, scope) => ({
        key,
        label,
        chipsLabel: "Sort",
        chips: [
          { id: `library:${scope}`, label: "Recently Added" },
          { id: `library:${scope}:az`, label: "A–Z" },
        ],
        defaultChip: sort === "az" ? `library:${scope}:az` : `library:${scope}`,
      });
      const sections = Array.isArray(library?.sections) ? library.sections : [];
      const any = sections.length > 0;
      const tabs = Array.isArray(library?.tabs) ? library.tabs : [];
      const shelves = Array.isArray(library?.shelves) ? library.shelves : [];
      const apart = tabs.length > 0 || library?.collections === true || shelves.length > 0;
      const groups = [];
      // What has a tab of its own is in none of these, so they can all be empty.
      if (any || !apart) {
        groups.push(makeGroup("all", "All", "all"));
        if (!any || sections.includes("movies")) groups.push(makeGroup("movies", "Movies", "movies"));
        if (!any || sections.includes("tv")) groups.push(makeGroup("tv", "Series", "tv"));
        if (!any || sections.includes("anime")) groups.push(makeGroup("anime", "Anime", "anime"));
      }
      for (const tab of tabs) groups.push(makeGroup(`custom:${tab.id}`, tab.label, `custom:${tab.id}`));
      if (library?.collections === true || shelves.length) {
        const group = makeGroup("collections", "Collections", "collections");
        // However many playlists there are, they share this one tab.
        if (shelves.length) {
          group.places = shelves.map(({ id, label }) => ({
            shelf: id,
            label,
            scope: `shelf:${id}`,
            chips: [
              { id: `library:shelf:${id}`, label: "Shelf Order" },
              { id: `library:shelf:${id}:recent`, label: "Recently Added" },
              { id: `library:shelf:${id}:az`, label: "A–Z" },
            ],
          }));
          if (library?.collections === true) group.places.unshift({ shelf: "", label: "Folders" });
        }
        groups.push(group);
      }
      return groups;
    }
    if (spec.saved) {
      const groups = [
        { key: "all", label: "All", chips: [], feed: "saved_all" },
        { key: "movies", label: "Movies", chips: [], feed: "saved_movies" },
        { key: "tv", label: "Series", chips: [], feed: "saved_tv" },
        { key: "anime", label: "Anime", chips: [], feed: "saved_anime" },
      ];
      if (wrestling.enabled) groups.push({ key: "wrestling", label: "Wrestling", chips: [], feed: "saved_wrestling" });
      if (canUseRadar()) {
        groups.push({
          key: "radar",
          label: "Radar",
          chipsLabel: "Radar",
          chips: [
            { id: "radar_all", label: "All" },
            { id: "radar_movies", label: "Movies" },
            { id: "radar_tv", label: "Series" },
            { id: "radar_anime", label: "Anime" },
          ],
          defaultChip: "radar_all",
        });
      }
      return groups;
    }
    const cats = (Array.isArray(categories) ? categories : [])
      .filter((c) => c && c.section === section && cleanString(c.id) && cleanString(c.label));
    const tonight = section === "movies" && cats.some((c) => c.id === TONIGHT_ENDS_BEFORE);
    const hideLibraryLists = library?.enabled === true;
    const chipsOf = (group) => cats
      .filter((c) => c.group === group
        && c.id !== spec.trending
        && !(tonight && c.id === TONIGHT_ENDS_BEFORE)
        && !(hideLibraryLists && c.id.startsWith("library:")))
      .map((c) => ({ id: c.id, label: c.label.trim() }));
    const groups = [];
    if (tonight) {
      groups.push({
        key: "tonight",
        label: "Tonight",
        chipsLabel: "Lights out",
        chips: lightsOutChips(tonightMins),
        defaultChip: tonightMins === null ? "lights:off" : `lights:${tonightMins}`,
      });
    }
    if (spec.season) {
      const chips = chipsOf("season");
      if (chips.length) {
        const current = chips.find((c) => c.id.startsWith("lens:season:")) || chips[0];
        groups.push({ key: "season", label: "This Season", chips, defaultChip: current.id });
      }
    }
    groups.push({ key: "trending", label: spec.trendingLabel, chips: [], feed: spec.trending });
    for (const [group, label] of spec.groups) {
      const chips = chipsOf(group);
      if (chips.length) groups.push({ key: group, label, chips, defaultChip: chips[0].id });
    }
    if (includeHistory && spec.history) {
      groups.push({ key: "history", label: "History", chips: [], feed: spec.history });
    }
    return groups;
  }

  const LIBRARY_WATCH = [["all", "All"], ["unwatched", "Unwatched"], ["in_progress", "In Progress"]];
  function anyTitle() {
    return { watch: "all", genre: "", tag: "", source: "" };
  }
  function noFacets(scope = "") {
    return { scope, genre: [], tag: [], source: [] };
  }

  const browse = {
    loaded: false,
    section: "movies",
    userPickedSection: false,
    library: { enabled: false, libraryOnly: false, sections: [] },
    librarySort: "recent",
    shelf: "", // the smart playlist open under Collections, or its folders
    shelfSort: "", // what follows the shelf in its feed: nothing for its own order
    filters: anyTitle(), // what the Library shelf is narrowed to
    facets: noFacets(), // what it can be narrowed by
    facetsScope: "", // the section those lists are for
    facetsStale: false, // they are being asked for again, and may lose what is picked
    facetsGen: 0,
    facetsAbort: null,
    facetsLoad: null, // settles once the newest facets request has
    groupKey: null,
    chipId: null,
    categories: [],
    anime: [], // the last anime catalog that was answered
    feed: null,
    page: 0,
    hasMore: false,
    gen: 0,
    abort: null,
    savedRemovals: null,
    selection: new Map(), // section -> { groupKey, chipId }
    scrollY: 0,
    chipsPlace: "", // section, group and chip the chip row is scrolled for
    loads: 0,
    settled: 0, // the last of those loads that has been answered
    watchedSince: false, // something was watched while a load was under way
    warmTimer: 0,
    warmTries: 0,
  };
  const ADDON_SHELF_PREFIX = "addoncat:";
  const ADDON_WARM_RETRY_MS = 2500;
  const ADDON_WARM_TRIES = 3;

  let herePreview = false;
  let hereTabExpanded = false;
  let hereCollapseTimer = 0;

  function canOfferWatchHere() {
    if (watchActive()) return true;
    const device = activeDevice();
    return Boolean(device?.online && device.nowPlaying && !$("catch-here").hidden);
  }

  function syncModebarThumb() {
    const bar = $("modebar");
    const tabs = [...(bar?.children || [])].filter((t) => !t.hidden);
    const active = tabs.find((t) => t.getAttribute?.("aria-selected") === "true") || tabs[0];
    const barBox = bar?.getBoundingClientRect?.();
    const tabBox = active?.getBoundingClientRect?.();
    if (!barBox || !tabBox || !tabBox.width) {
      if (bar?.dataset) bar.dataset.thumbMeasured = "false";
      return;
    }
    if (bar.dataset) bar.dataset.thumbMeasured = "true";
    bar.style?.setProperty?.("--thumb-x", `${(tabBox.left - barBox.left).toFixed(1)}px`);
    bar.style?.setProperty?.("--thumb-w", `${tabBox.width.toFixed(1)}px`);
    bar.style?.setProperty?.("--thumb-o", "1");
  }

  function syncModebar({ immediateCollapse = false } = {}) {
    const bar = $("modebar");
    const hereTab = $("mode-here");
    const wantExpanded = canOfferWatchHere();
    if (wantExpanded) {
      clearTimeout(hereCollapseTimer);
      hereCollapseTimer = 0;
      hereTabExpanded = true;
    } else if (immediateCollapse || !hereTabExpanded) {
      clearTimeout(hereCollapseTimer);
      hereCollapseTimer = 0;
      hereTabExpanded = false;
    } else if (!hereCollapseTimer) {
      hereCollapseTimer = setTimeout(() => {
        hereCollapseTimer = 0;
        syncModebar({ immediateCollapse: true });
      }, 1200);
    }

    if (!hereTabExpanded && herePreview) herePreview = false;
    if (bar?.dataset) bar.dataset.hereTab = String(hereTabExpanded);
    if (hereTab) {
      hereTab.hidden = !hereTabExpanded;
      if (!hereTabExpanded && document.activeElement === hereTab) {
        $(app.dataset.mode === "browse" ? "mode-browse" : "mode-remote").focus?.();
      }
    }

    const selectedMode = app.dataset.mode === "browse"
      ? "browse"
      : (watchActive() || herePreview) ? "here" : "remote";
    for (const tab of bar?.children || []) {
      const selected = tab.dataset?.mode === selectedMode;
      tab.setAttribute?.("aria-selected", String(selected));
      tab.tabIndex = selected ? 0 : -1;
    }
    syncModebarThumb();
  }

  if (typeof ResizeObserver === "function") {
    try {
      const bar = $("modebar");
      if (bar && typeof bar.getBoundingClientRect === "function") {
        new ResizeObserver(() => syncModebarThumb()).observe(bar);
      }
      const sections = $("browse-sections");
      if (sections && typeof sections.getBoundingClientRect === "function") {
        new ResizeObserver(() => syncBrowseSectionThumb()).observe(sections);
      }
    } catch { /* ignore unsupported observer target */ }
  }
  document.fonts?.ready?.then?.(() => {
    syncModebarThumb();
    syncBrowseSectionThumb();
  });

  function setMode(mode) {
    const next = mode === "browse" ? "browse" : "remote";
    cancelReturnToRemote();
    if (next === "browse") herePreview = false;
    if (app.dataset.mode === next) {
      // Re-tapping Browse heads back up to the switcher.
      if (next === "browse") window.scrollTo?.({ top: 0, behavior: reducedMotion() ? "auto" : "smooth" });
      syncModebar();
      return;
    }
    if (app.dataset.mode === "browse") browse.scrollY = window.scrollY || 0;
    stopAllHolds();
    app.dataset.mode = next;
    $("browse").hidden = next !== "browse";
    $("panel-remote").hidden = next !== "remote" || herePreview;
    $("now").hidden = next !== "remote";
    renderRoomBar();
    syncModebar();
    if (next === "browse") {
      // A hop to the remote to pause shouldn't lose your place in the grid.
      syncBrowseSectionRadios(browse.section);
      syncBrowseSectionThumb();
      window.scrollTo?.(0, browse.scrollY || 0);
      if (!browse.loaded) loadBrowse();
      else {
        loadContinue();
        refreshOpenShelf();
        // Shelves can come and go without this page hearing of it: an addon that took long to
        // answer, or was set up elsewhere. A load that is still under way will tell anyway.
        if (browse.settled === browse.loads) {
          browse.warmTries = 0;
          loadBrowse({ quiet: true, visit: true });
        }
      }
    } else window.scrollTo?.(0, 0);
  }

  $("mode-remote").addEventListener("click", () => {
    haptic();
    herePreview = false;
    setMode("remote");
    renderNowPlaying();
  });
  $("mode-here").addEventListener("click", () => {
    haptic();
    if (watchActive()) {
      herePreview = false;
      setMode("remote");
      renderNowPlaying();
      return;
    }
    if (!canOfferWatchHere()) return;
    herePreview = true;
    setMode("remote");
    renderNowPlaying();
    $("watch-ready-commit").focus?.();
  });
  $("mode-browse").addEventListener("click", () => {
    haptic();
    herePreview = false;
    setMode("browse");
  });
  $("modebar").addEventListener("keydown", (event) => {
    const step = { ArrowRight: 1, ArrowLeft: -1 }[event.key];
    if (!step) return;
    const tabs = [...($("modebar").children || [])].filter((tab) => !tab.hidden);
    if (tabs.length < 2) return;
    event.preventDefault();
    const cur = tabs.indexOf(document.activeElement);
    const idx = cur >= 0 ? (cur + step + tabs.length) % tabs.length : 0;
    const target = tabs[idx];
    target.focus?.();
    // Manual activation on Watch Here prevents accidental tab-bar focus from changing panes.
    if (target.dataset?.mode !== "here") {
      herePreview = false;
      setMode(target.dataset?.mode);
      if (target.dataset?.mode === "remote") renderNowPlaying();
    }
  });

  /**
   * The brain's shelves changed (an addon or its catalogs, or a manifest that was still loading).
   * An open Browse swaps its chips in place; otherwise the next visit loads them.
   */
  function invalidateBrowseShelves() {
    clearTimeout(browse.warmTimer);
    if (!browse.loaded) return;
    browse.loaded = false;
    browse.loads++;
    if (app.dataset.mode === "browse") loadBrowse({ quiet: Boolean(browse.categories.length) });
  }

  /**
   * Load the shelves, see [loadShelves]. Whatever was watched meanwhile may not be in the
   * answer, so it is asked for once more then, however much that was.
   */
  async function loadBrowse(how) {
    browse.watchedSince = false;
    await loadShelves(how);
    if (browse.watchedSince && browse.settled === browse.loads) refreshShelvesAfterWatching();
  }

  /**
   * `quiet` refreshes the shelf list only: the open grid stays unless its shelf is gone. The
   * Library's own grid is asked for again when titles moved between its tabs. A `visit` just
   * checks what is still good, so no answer changes nothing.
   */
  async function loadShelves({ quiet = false, visit = false } = {}) {
    // Set now so a tab hop can't start a second load; reset below on failure.
    browse.loaded = true;
    clearTimeout(browse.warmTimer);
    const load = ++browse.loads;
    const epoch = profiles.epoch;
    const before = quiet ? JSON.stringify([browse.categories, browse.library]) : null;
    // A shelf only shows what is elsewhere too: one that comes or goes moves no titles.
    const titlesIn = (library) => JSON.stringify({ ...library, shelves: null });
    const libraryBefore = titlesIn(browse.library);
    if (!quiet) {
      browse.warmTries = 0;
      loadContinue();
      setText($("browse-status"), "Gathering titles…");
    }
    try {
      const wrestlingGen = wrestling.gen;
      const [main, anime, ring] = await Promise.all([
        getJson("/api/v1/discovery").catch(() => null),
        getJson("/api/v1/anime/discovery").catch(() => null),
        // Never asked for while the household has Wrestling off.
        wrestling.enabled ? getJson(WRESTLING_DISCOVERY_PATH).catch(() => null) : null,
      ]);
      if (epoch !== profiles.epoch || load !== browse.loads) return;
      browse.settled = load;
      if (quiet && !main) {
        // Keep what is on screen; the next visit asks again.
        browse.loaded = visit;
        return;
      }
      if (main?.addon_catalogs_warming === true && browse.warmTries < ADDON_WARM_TRIES) {
        browse.warmTries++;
        browse.warmTimer = setTimeout(invalidateBrowseShelves, ADDON_WARM_RETRY_MS);
      }
      const animeAnswered = Array.isArray(anime?.categories);
      if (animeAnswered) browse.anime = anime.categories;
      // No answer says nothing about the native shelves, so those stay. Which addon shelves
      // there are is then up to the main catalog alone.
      const animeShelves = animeAnswered
        ? browse.anime
        : browse.anime.filter((c) => !cleanString(c?.id)?.startsWith(ADDON_SHELF_PREFIX));
      const legacyAnime = Array.isArray(main?.categories) ? main.categories.filter((c) => c?.section === "anime") : [];
      const categories = [
        ...(Array.isArray(main?.categories) ? main.categories.filter((c) => c?.section !== "anime" && c?.section !== "wrestling") : []),
        // Without a native anime catalog the legacy anime shelves stay. With one it replaces them,
        // except an addon's own shelf that it does not list (yet).
        ...animeShelves,
        ...(animeShelves.length
          ? legacyAnime.filter((c) => cleanString(c.id)?.startsWith(ADDON_SHELF_PREFIX) && !animeShelves.some((a) => a?.id === c.id))
          : legacyAnime),
        // A flag change mid-load already (re)fetched the Wrestling shelves: keep those.
        ...(!wrestling.enabled ? [] : wrestlingGen === wrestling.gen ? wrestlingCategoriesFrom(ring) : browse.categories.filter((c) => c?.section === "wrestling")),
      ];
      browse.categories = categories;
      const libRaw = main?.library;
      const libEnabled = libRaw?.enabled === true;
      browse.library = {
        enabled: libEnabled,
        libraryOnly: libEnabled && libRaw?.library_only === true,
        sections: libEnabled && Array.isArray(libRaw?.sections) ? libRaw.sections.filter((s) => typeof s === "string") : [],
        tabs: libEnabled ? libraryPlacesFrom(libRaw?.custom_tabs) : [],
        collections: libEnabled && libRaw?.has_collections === true,
        shelves: libEnabled ? libraryPlacesFrom(libRaw?.shelves) : [],
      };
      const libBtn = $("browse-section-library");
      if (libBtn) libBtn.hidden = !browse.library.enabled;
      if (!browse.library.enabled && browse.section === "library") {
        browse.section = "movies";
      } else if (browse.library.libraryOnly && !browse.userPickedSection) {
        browse.section = "library";
      }
    } catch {
      if (epoch !== profiles.epoch || load !== browse.loads) return;
      browse.categories = [];
      browse.library = { enabled: false, libraryOnly: false, sections: [] };
      const libBtn = $("browse-section-library");
      if (libBtn) libBtn.hidden = true;
    }
    // One that is back later must not take the viewer away from what they opened since.
    if (!browse.library.shelves?.some(({ id }) => id === browse.shelf)) {
      Object.assign(browse, { shelf: "", shelfSort: "" });
    }
    if (!browse.categories.length) {
      browse.loaded = false;
      setText($("browse-status"), "Couldn’t reach your Velvet Brain for its shelves.");
      $("browse-retry").hidden = false;
      $("browse-retry").onclick = () => {
        haptic();
        $("browse-retry").hidden = true;
        loadBrowse();
      };
      return;
    }
    if (quiet && before === JSON.stringify([browse.categories, browse.library])) return;
    const libraryChanged = browse.section === "library" && libraryBefore !== titlesIn(browse.library);
    selectSection(browse.section, { force: true, keepFeed: quiet && !libraryChanged });
  }

  let continueGen = 0;
  let continueAbort = null;

  async function loadContinue({ refreshRadar = true } = {}) {
    const rail = $("continue-rail");
    continueAbort?.abort();
    const abort = new AbortController();
    continueAbort = abort;
    const gen = ++continueGen;
    if (refreshRadar) loadRadar();
    try {
      const home = await getJson("/api/v1/home", abort.signal);
      if (gen !== continueGen) return;
      renderRadarIndicators();
      const seen = new Set();
      const items = (Array.isArray(home?.rails) ? home.rails : [])
        .filter((rail) => typeof rail?.id === "string" && rail.id.startsWith("continue-"))
        .flatMap((rail) => (Array.isArray(rail.items) ? rail.items : []))
        .map((item) => ({ item, title: titleFromItem(item) }))
        .filter(({ title }) => title && !seen.has(title.mediaId) && seen.add(title.mediaId))
        .sort((a, b) => String(b.item.progress?.last_played || "").localeCompare(String(a.item.progress?.last_played || "")))
        .slice(0, 20);
      rail.hidden = items.length === 0;
      $("continue-track").replaceChildren(...items.map(({ title, item }) => continueTile(title, item)));
    } catch {
      if (gen !== continueGen || abort.signal.aborted) return;
      rail.hidden = true;
      renderRadarIndicators();
    }
  }

  function continueTile(title, item) {
    const li = element("li", "rail-item");
    const open = element("button", "tile");
    open.type = "button";
    const art = posterNode(title, "tile-art", { fallback: "title", width: 112, height: 168 });
    if (Number.isFinite(title.progressPct)) art.append(progressBar(title.progressPct));
    const season = title.progressSeason;
    const episode = title.progressEpisode;
    const up = item.up_next && Number.isInteger(item.up_next.season) && Number.isInteger(item.up_next.episode) ? item.up_next : null;
    const tag = title.kind !== "movie"
      ? (up ? `Up next ${formatEpisodeTag(up.season, up.episode)}` : formatEpisodeTag(season, episode) ? `Resume ${formatEpisodeTag(season, episode)}` : "")
      : title.progressPct ? `${Math.round(title.progressPct)}% watched` : "";
    open.append(art, element("span", "tile-title", title.title));
    if (tag) open.append(element("span", "tile-meta", tag));
    open.addEventListener("click", () => {
      haptic();
      openTitle(title, up ? { season: up.season, episode: up.episode, display_season: up.display_season } : {});
    });
    li.append(open);
    return li;
  }

  function syncBrowseSectionRadios(section = browse.section) {
    const seg = $("browse-sections");
    for (const button of seg?.children || []) {
      const checked = !button.hidden && button.dataset?.section === section;
      button.setAttribute?.("aria-checked", String(checked));
      button.tabIndex = checked ? 0 : -1;
    }
  }

  function syncBrowseSectionThumb({ scroll = false } = {}) {
    const seg = $("browse-sections");
    if (!seg) return;
    const radios = [...(seg.children || [])].filter((button) => !button.hidden);
    const active = radios.find((button) => button.getAttribute?.("aria-checked") === "true") || radios[0];
    const segBox = seg.getBoundingClientRect?.();
    const btnBox = active?.getBoundingClientRect?.();
    if (!segBox || !btnBox || !btnBox.width || !btnBox.height) {
      if (seg.dataset) seg.dataset.thumbMeasured = "false";
      return;
    }
    const x = btnBox.left - segBox.left - (seg.clientLeft || 0) + (seg.scrollLeft || 0);
    const y = btnBox.top - segBox.top - (seg.clientTop || 0) + (seg.scrollTop || 0);
    seg.style?.setProperty?.("--thumb-x", `${x.toFixed(1)}px`);
    seg.style?.setProperty?.("--thumb-y", `${y.toFixed(1)}px`);
    seg.style?.setProperty?.("--thumb-w", `${btnBox.width.toFixed(1)}px`);
    seg.style?.setProperty?.("--thumb-h", `${btnBox.height.toFixed(1)}px`);
    seg.style?.setProperty?.("--thumb-o", "1");
    if (seg.dataset) seg.dataset.thumbMeasured = "true";
    if (scroll && seg.scrollWidth > seg.clientWidth) {
      active.scrollIntoView?.({ block: "nearest", inline: "nearest", behavior: reducedMotion() ? "auto" : "smooth" });
    }
  }

  function selectSection(section, { force = false, user = false, keepFeed = false } = {}) {
    if (!BROWSE_SECTIONS[section]) return;
    if (section === "wrestling" && !wrestling.enabled) return;
    if (section === "library" && !browse.library.enabled) return;
    if (user) browse.userPickedSection = true;
    if (!force && section === browse.section && browse.groupKey) return;
    browse.section = section;
    if (section !== "library") resetLibraryFilters();
    syncBrowseSectionRadios(section);
    syncBrowseSectionThumb({ scroll: true });
    const groups = shelfGroupsFor(section, browse.categories, { lightsOut: savedLightsOut(), includeHistory: true, library: browse.library });
    const remembered = browse.selection.get(section);
    const group = groups.find((g) => g.key === remembered?.groupKey) || groups[0];
    renderShelfGroups(groups);
    if (section === "saved" && canUseRadar()) loadRadar();
    if (group) selectGroup(group, remembered?.groupKey === group.key ? remembered.chipId : null, { keepFeed });
  }

  function renderShelfGroups(groups) {
    browse.groups = groups;
    const row = $("shelf-groups");
    const prevScrollLeft = row.scrollLeft || 0;
    row.replaceChildren(...groups.map((group) => {
      const chip = element("button", "chip", group.label);
      chip.type = "button";
      chip.setAttribute("role", "radio");
      chip.dataset.key = group.key;
      chip.setAttribute("aria-checked", "false");
      chip.tabIndex = -1;
      chip.addEventListener("click", () => {
        haptic();
        selectGroup(group);
      });
      return chip;
    }));
    if (prevScrollLeft) row.scrollLeft = prevScrollLeft;
  }

  /** Scroll a chip to the middle of its row, without moving the page. */
  function centerChip(row, chip) {
    const box = row.getBoundingClientRect?.();
    const own = chip?.getBoundingClientRect?.();
    if (!box?.width || !own?.width) return;
    row.scrollLeft += own.left + own.width / 2 - (box.left + box.width / 2);
  }

  /** What is open in a tab that has more than one thing in it. */
  function openPlace(group) {
    if (!group.places) return group;
    const place = group.places.find(({ shelf }) => shelf === browse.shelf) || group.places[0];
    if (place.shelf !== browse.shelf) {
      browse.shelf = place.shelf;
      browse.shelfSort = "";
    }
    return { ...group, ...place };
  }

  /** The folders and smart playlists under Collections. Nothing at all without playlists. */
  function renderLibraryShelves(group = null) {
    const row = $("library-shelves");
    const places = group?.places || [];
    row.hidden = places.length === 0;
    // Rebuilding the same row would take the focus from the shelf that was just opened.
    const shown = JSON.stringify(places.map(({ shelf, label }) => [shelf, label]));
    if (shown !== (row.dataset.places || "[]")) {
      row.dataset.places = shown;
      row.replaceChildren(...places.map(({ shelf, label }) => {
        const chip = element("button", "chip", label);
        chip.type = "button";
        chip.title = label;
        chip.dataset.shelf = shelf;
        chip.setAttribute("role", "radio");
        chip.addEventListener("click", () => {
          haptic();
          if (shelf !== browse.shelf) browse.shelfSort = "";
          browse.shelf = shelf;
          const tab = browse.groups.find((g) => g.key === browse.groupKey);
          if (tab) selectGroup(tab);
        });
        return chip;
      }));
    }
    for (const chip of row.children) {
      const checked = chip.dataset.shelf === browse.shelf;
      chip.setAttribute("aria-checked", String(checked));
      chip.tabIndex = checked ? 0 : -1;
      if (checked) centerChip(row, chip);
    }
  }

  function selectGroup(tab, chipId = null, { keepFeed = false } = {}) {
    const group = openPlace(tab);
    renderLibraryShelves(group);
    const sameGroup = browse.groupKey === group.key;
    const shown = browse.selection.get(browse.section)?.chipId;
    browse.groupKey = group.key;
    renderLibraryFilters();
    for (const chip of $("shelf-groups").children) {
      const checked = chip.dataset.key === group.key;
      chip.setAttribute("aria-checked", String(checked));
      chip.tabIndex = checked ? 0 : -1;
    }
    const row = $("shelf-chips");
    const prevChipsScrollLeft = row.scrollLeft || 0;
    const chipLeft = (id) => [...row.children].find((chip) => chip.dataset.id === id)?.getBoundingClientRect?.().left;
    row.hidden = group.chips.length === 0;
    row.setAttribute("aria-label", group.chipsLabel || group.label);
    const active = group.shelf
      ? group.chips[0].id + browse.shelfSort
      : browse.section === "library"
      ? (group.chips.find((c) => (browse.librarySort === "az" ? c.id.endsWith(":az") : !c.id.endsWith(":az")))?.id || group.chips[0]?.id || null)
      : (group.chips.find((c) => c.id === chipId)?.id || group.defaultChip || null);
    const SECTION_NOUN = { movies: "movies", tv: "series", anime: "anime", wrestling: "wrestling", saved: "saved", library: "library" };
    const labelGrid = (id) => {
      const chipLabel = group.key === "tonight"
        ? id === "lights:off" ? "Tonight" : `Ending before ${group.chips.find((c) => c.id === id)?.label || ""}`
        : group.chips.find((c) => c.id === id)?.label;
      const name = group.shelf ? `${group.label}, ${chipLabel}` : `${chipLabel || group.label} ${SECTION_NOUN[browse.section] || ""}`;
      $("browse-grid").setAttribute("aria-label", name.trim());
    };
    labelGrid(active);
    const prevLeft = chipLeft(active);
    row.replaceChildren(...group.chips.map((c) => {
      const chip = element("button", "chip quiet", c.label);
      chip.type = "button";
      chip.dataset.id = c.id;
      // A long addon shelf is cut short on screen; its whole name stays within reach.
      chip.title = c.label;
      chip.setAttribute("aria-label", c.label);
      if (c.action) {
        // "Custom…" opens a sheet instead of choosing, so it is a button beside the radios and
        // arrow keys skip it (they would otherwise open it while moving through times).
        chip.dataset.action = "custom";
        chip.setAttribute("aria-haspopup", "dialog");
        chip.addEventListener("click", () => {
          haptic();
          openLightsOutSheet();
        });
        return chip;
      }
      chip.setAttribute("role", "radio");
      const checked = c.id === active;
      chip.setAttribute("aria-checked", String(checked));
      chip.tabIndex = checked ? 0 : -1;
      chip.addEventListener("click", () => {
        hapticDetent();
        for (const other of row.children) {
          const on = other === chip;
          other.setAttribute("aria-checked", String(on));
          other.tabIndex = on ? 0 : -1;
        }
        try { chip.scrollIntoView?.({ inline: "center", block: "nearest", behavior: reducedMotion() ? "auto" : "smooth" }); } catch { /* stub */ }
        browse.selection.set(browse.section, { groupKey: group.key, chipId: c.id });
        browse.chipsPlace = `${browse.section} ${group.key} ${c.id}`;
        if (group.shelf) browse.shelfSort = c.id.slice(group.chips[0].id.length);
        else if (browse.section === "library") {
          browse.librarySort = c.id.endsWith(":az") ? "az" : "recent";
        }
        labelGrid(c.id);
        const mins = lightsOutFromChip(c.id);
        if (mins === undefined) {
          openShelf(c.id);
          return;
        }
        // A tapped time is the household's new lights out. Leaving a custom time
        // retires its chip, so the row is rebuilt when the chips would differ.
        commitLightsOut(mins);
        const next = shelfGroupsFor(browse.section, browse.categories, { lightsOut: mins, includeHistory: true }).find((g) => g.key === "tonight");
        if (next && next.chips.map((n) => n.id).join() !== group.chips.map((n) => n.id).join()) refreshLightsOutShelves();
        else openShelf(c.id);
      });
      return chip;
    }));
    // The same shelf in a rebuilt row stays where it was on screen, whatever came or went before
    // it. Any other is brought to the needle.
    const place = `${browse.section} ${group.key} ${active}`;
    if (place === browse.chipsPlace) {
      row.scrollLeft = prevChipsScrollLeft;
      const moved = chipLeft(active) - prevLeft;
      if (moved) row.scrollLeft += moved;
    } else centerChip(row, [...row.children].find((chip) => chip.dataset.id === active));
    browse.chipsPlace = place;
    browse.selection.set(browse.section, { groupKey: group.key, chipId: active });
    if (browse.section === "library") {
      browse.facetsScope = group.scope || group.key;
      browse.facetsLoad = loadLibraryFacets(browse.facetsScope);
    }
    // Same shelf as before the chips were rebuilt: its titles and scroll position still stand.
    if (keepFeed && sameGroup && shown === active) return;
    const feed = group.feed || active;
    if (feed) openShelf(feed);
    else {
      $("browse-grid").replaceChildren();
      setText($("browse-status"), "Nothing on this shelf yet.");
    }
  }

  /* ---------- Quick Library filters ---------- */

  const LIBRARY_PICKS = ["genre", "tag", "source"];

  function libraryPicked() {
    return LIBRARY_PICKS.some((key) => browse.filters[key]);
  }

  function libraryFiltered() {
    return browse.filters.watch !== "all" || libraryPicked();
  }

  /**
   * What was picked on one Library shelf may not exist on the next, or on the same one once its
   * titles changed. Wait until the lists have dropped it, so the first page asked for is the one
   * that will be shown.
   */
  async function libraryPicksSettled(gen) {
    const unsettled = () => browse.facetsStale || browse.facets.scope !== browse.facetsScope;
    let load = null;
    while (gen === browse.gen && libraryPicked() && unsettled() && load !== browse.facetsLoad) {
      load = browse.facetsLoad;
      await load;
    }
  }

  /** Ask again for the titles of the smart playlist that is open, and for what they can be narrowed by. */
  function refreshOpenShelf() {
    if (!browse.feed?.startsWith("library:shelf:")) return false;
    browse.facetsStale = true;
    browse.facetsLoad = loadLibraryFacets(browse.facetsScope);
    loadFeed(browse.feed, { refresh: true });
    return true;
  }

  /**
   * Watching something moves titles between watch states, and with them every page of the shelf.
   * A smart playlist can go by the watch state too. Which ones do, only the brain knows, and
   * one can run empty or have something for the first time.
   */
  function refreshLibraryAfterWatching() {
    const filtered = browse.filters.watch !== "all" && browse.feed?.startsWith("library:");
    if (!refreshOpenShelf() && filtered) loadFeed(browse.feed);
    refreshShelvesAfterWatching();
  }

  function refreshShelvesAfterWatching() {
    // The next visit loads them.
    if (!browse.loaded) return;
    if (browse.settled !== browse.loads) browse.watchedSince = true;
    else if (browse.library.enabled) loadBrowse({ quiet: true, visit: true });
  }

  /** Forget the filters and what they were picked from: another viewer may not see either. */
  function resetLibraryFilters() {
    browse.facetsAbort?.abort();
    browse.facetsGen++;
    browse.filters = anyTitle();
    browse.facets = noFacets();
    browse.facetsStale = false;
  }

  function facetsFrom(scope, raw) {
    const words = (list) => (Array.isArray(list) ? list : []).map(cleanString).filter(Boolean)
      .map((value) => ({ value, label: value }));
    return {
      scope,
      genre: words(raw?.genres),
      tag: words(raw?.tags),
      source: (Array.isArray(raw?.sources) ? raw.sources : [])
        .filter((s) => cleanString(s?.id))
        .map((s) => ({ value: s.id, label: cleanString(s.label) || s.id })),
    };
  }

  /** A list only earns its place with something to choose: one source is the whole library. */
  function libraryOptions(key) {
    const options = browse.facets[key];
    return options.length > (key === "source" ? 1 : 0) ? options : [];
  }

  function renderLibraryFilters() {
    $("library-filters").hidden = browse.section !== "library" || !browse.groupKey;
    for (const pill of $("library-watch").children) {
      const checked = pill.dataset.watch === browse.filters.watch;
      pill.setAttribute("aria-checked", String(checked));
      pill.tabIndex = checked ? 0 : -1;
    }
    for (const [key, any] of [["genre", "Genre"], ["tag", "Tag"], ["source", "Source"]]) {
      const select = $(`library-${key}`);
      const options = libraryOptions(key);
      select.hidden = options.length === 0;
      // Rebuilding the same list would close it under the viewer's finger.
      const shown = JSON.stringify(options);
      if (select.dataset.options !== shown) {
        select.dataset.options = shown;
        select.replaceChildren(...[{ value: "", label: any }, ...options].map(({ value, label }) => {
          const option = element("option", "", label);
          option.value = value;
          return option;
        }));
      }
      select.value = browse.filters[key];
      select.dataset.active = String(Boolean(browse.filters[key]));
    }
    $("library-picks").hidden = LIBRARY_PICKS.every((key) => libraryOptions(key).length === 0);
    $("library-clear").hidden = !libraryFiltered();
  }

  async function loadLibraryFacets(scope) {
    browse.facetsAbort?.abort();
    const abort = new AbortController();
    browse.facetsAbort = abort;
    const gen = ++browse.facetsGen;
    const res = await getJson(`/api/v1/library/facets?section=${encodeURIComponent(scope)}`, abort.signal).catch(() => null);
    if (gen !== browse.facetsGen) return;
    browse.facetsStale = false;
    // No answer says nothing new about the same shelf.
    const sameShelf = browse.facets.scope === scope;
    if (!res && sameShelf) return;
    browse.facets = facetsFrom(scope, res);
    // What this shelf has none of can't stay picked, least of all in a list that is now hidden.
    let dropped = false;
    for (const key of LIBRARY_PICKS) {
      const picked = browse.filters[key];
      if (!picked) continue;
      // Genres and tags may be spelled in another case here. A source is an exact id.
      const same = key === "source"
        ? (value) => value === picked
        : (value) => value.toLowerCase() === picked.toLowerCase();
      browse.filters[key] = libraryOptions(key).find(({ value }) => same(value))?.value || "";
      dropped ||= !browse.filters[key];
    }
    renderLibraryFilters();
    // The first page of a new shelf is still waiting for this (libraryPicksSettled).
    if (dropped && sameShelf && browse.feed?.startsWith("library:")) loadFeed(browse.feed);
  }

  function filterLibrary(change) {
    Object.assign(browse.filters, change);
    renderLibraryFilters();
    if (browse.feed?.startsWith("library:")) loadFeed(browse.feed);
  }

  function clearLibraryFilters() {
    haptic();
    filterLibrary(anyTitle());
    // The button that was pressed is gone now.
    [...$("library-watch").children][0]?.focus?.();
  }

  $("library-watch").replaceChildren(...LIBRARY_WATCH.map(([watch, label]) => {
    const pill = element("button", "chip quiet", label);
    pill.type = "button";
    pill.dataset.watch = watch;
    pill.setAttribute("role", "radio");
    pill.addEventListener("click", () => {
      hapticDetent();
      if (watch !== browse.filters.watch) filterLibrary({ watch });
    });
    return pill;
  }));
  for (const key of LIBRARY_PICKS) {
    const select = $(`library-${key}`);
    select.addEventListener("change", () => filterLibrary({ [key]: select.value }));
  }
  $("library-clear").addEventListener("click", clearLibraryFilters);
  $("browse-unfilter").addEventListener("click", clearLibraryFilters);
  renderLibraryFilters();

  /** A `lights:` chip id as minutes (null for Off), or undefined when it isn't a time. */
  function lightsOutFromChip(id) {
    const match = /^lights:(off|\d{1,4})$/.exec(id || "");
    if (!match) return undefined;
    return match[1] === "off" ? null : lightsOutMinsFrom(Number(match[1])) ?? DEFAULT_LIGHTS_OUT;
  }

  /**
   * A shelf chip or feed id. A lights-out pick becomes the Ends Before feed
   * for the minutes left right now; the budget is frozen into the feed key,
   * so "More titles" pages the same list while the clock ticks. Off shows no
   * Ends Before at all. Only a tap on a chip changes the household's time;
   * merely showing one never does.
   */
  function openShelf(id) {
    $("browse-alt").hidden = true;
    $("browse-unfilter").hidden = true;
    const mins = lightsOutFromChip(id);
    if (mins === undefined) {
      loadFeed(id);
      return;
    }
    const feed = tonightFeedFor(mins, minutesOfDay(new Date()));
    if (feed) {
      loadFeed(feed);
      return;
    }
    // Off, or too late for any film: say so, and offer the short list instead.
    browse.abort?.abort();
    browse.gen++;
    browse.savedRemovals = null;
    browse.feed = null;
    browse.hasMore = false;
    $("browse-more").hidden = true;
    $("browse-retry").hidden = true;
    const grid = $("browse-grid");
    grid.replaceChildren();
    grid.removeAttribute("aria-busy");
    showTonightEmpty(mins);
  }

  /** Nothing to show for Ends Before: Off, or nothing can finish before lights out. Offer the short list. */
  function showTonightEmpty(mins) {
    setText($("browse-status"), mins === null
      ? "Ends Before is off · Pick a time to bring it back, or try Under 95 Minutes."
      : `Nothing ends before ${lightsOutPhrase(mins)} tonight · Try Under 95 Minutes.`);
    const lists = browse.groups?.find((g) => g.key === "list");
    if (lists?.chips.some((c) => c.id === TONIGHT_UNDER_95)) {
      const alt = $("browse-alt");
      alt.hidden = false;
      alt.onclick = () => {
        haptic();
        selectGroup(lists, TONIGHT_UNDER_95);
      };
    }
  }

  /** The Tonight shelf follows a household change: new chips (and a custom one), the right one selected. */
  function refreshLightsOutShelves() {
    if (!browse.loaded || !browse.categories.length) return;
    const groups = shelfGroupsFor(browse.section, browse.categories, { lightsOut: household.lightsOut, includeHistory: true });
    const tonight = groups.find((g) => g.key === "tonight");
    if (!tonight) return;
    renderShelfGroups(groups);
    if (browse.groupKey === "tonight") {
      browse.selection.set(browse.section, { groupKey: "tonight", chipId: null });
      selectGroup(tonight);
      return;
    }
    const current = groups.find((g) => g.key === browse.groupKey);
    for (const chip of $("shelf-groups").children) {
      const checked = chip.dataset.key === current?.key;
      chip.setAttribute("aria-checked", String(checked));
      chip.tabIndex = checked ? 0 : -1;
    }
  }

  /* ---------- Lights Out: a custom time ---------- */

  const lightsOutSheet = $("lights-out-sheet");
  const lightsOutTime = $("lights-out-time");
  const lightsOutError = $("lights-out-error");

  const timeInputValue = (mins) => `${String(Math.floor(mins / 60)).padStart(2, "0")}:${String(mins % 60).padStart(2, "0")}`;

  /** "HH:MM" from a time input, rounded to the nearest five minutes (iOS ignores `step`), or null when empty or malformed. */
  function minsFromTimeInput(value) {
    const match = /^(\d{1,2}):(\d{2})/.exec(typeof value === "string" ? value : "");
    if (!match) return null;
    const hours = Number(match[1]);
    const minutes = Number(match[2]);
    if (hours > 23 || minutes > 59) return null;
    return (Math.round((hours * 60 + minutes) / 5) * 5) % 1440;
  }

  function setLightsOutError(message) {
    lightsOutError.hidden = !message;
    setText(lightsOutError, message || "");
    if (message) lightsOutTime.setAttribute("aria-invalid", "true");
    else lightsOutTime.removeAttribute("aria-invalid");
  }

  function openLightsOutSheet() {
    lightsOutTime.value = timeInputValue(household.lightsOut ?? DEFAULT_LIGHTS_OUT);
    setLightsOutError("");
    openSheet(lightsOutSheet);
  }

  lightsOutTime.addEventListener("change", () => {
    const mins = minsFromTimeInput(lightsOutTime.value);
    if (mins !== null) lightsOutTime.value = timeInputValue(mins);
    setLightsOutError("");
  });
  $("lights-out-cancel").addEventListener("click", () => {
    haptic();
    lightsOutSheet.close();
  });
  $("lights-out-form").addEventListener("submit", (event) => {
    event.preventDefault?.();
    const mins = minsFromTimeInput(lightsOutTime.value);
    if (mins === null || !inLightsOutWindow(mins)) {
      setLightsOutError(LIGHTS_OUT_ERROR);
      return;
    }
    haptic();
    lightsOutTime.value = timeInputValue(mins);
    commitLightsOut(mins);
    lightsOutSheet.close();
    refreshLightsOutShelves();
  });

  /** Test-only handles for the phone's sources sheet, household Lights Out and Connection strip. */
  const phoneTestHooks = {
    openPrints,
    openShelf,
    openLightsOutSheet,
    switchWall,
    loadHousehold,
    applyHousehold,
    commitLightsOut,
    householdPrefsFrom,
    lightsOutMinsFrom,
    minsFromTimeInput,
    lightsOutChips,
    savedLightsOut,
    openTitle,
    appendEpisodes,
    loadPrints,
    returnToRemote,
    episodeFromSeries,
    nextWatchEpisode,
    isResumableProgress,
    resumePlanFor,
    toggleFullscreen,
    fullscreenSupported,
    langKey, preferredSubtitle, audioTrackLabel, audioTrackShort, activeAudioTrack, audioChipValue,
    episodeWatchedBody,
    detailView: () => ({ selectedKey: detail.selectedKey, printsKey: detail.printsKey }),
    householdView: () => ({ lightsOut: household.lightsOut, rev: household.rev, pending: household.pending }),
    loadWrestling,
    applyWrestling,
    setWrestlingEnabled,
    loadReceptionPrefs,
    applyReceptionPrefs,
    setReviewsEnabled,
    loadTitleReception,
    openReviewsSheet,
    receptionView: () => ({
      reviewsEnabled: reception.reviewsEnabled,
      rev: reception.rev,
      known: reception.known,
      revealedCount: detail.revealedSpoilers?.size || 0,
    }),
    selectSection,
    syncBrowseSectionThumb,
    invalidateBrowseShelves,
    wrestlingView: () => ({ enabled: wrestling.enabled, rev: wrestling.rev, known: wrestling.known }),
    browseView: () => ({ section: browse.section, loaded: browse.loaded, sections: [...new Set(browse.categories.map((c) => c.section))], shelves: browse.categories.map((c) => c.id) }),
  };

  /** How often pages that don't fit together are asked for again before only the first is. */
  const SNAPSHOT_TRIES = 2;

  /**
   * Whether pages asked for together are of one and the same shelf. One that lost or gained a
   * title in between counts otherwise, or has a title on two pages and then misses another.
   */
  function sameSnapshot(pages) {
    const seen = new Set();
    return pages.every((page) => {
      if (page?.total_results !== pages[0]?.total_results) return false;
      const ids = (Array.isArray(page?.items) ? page.items : []).map((item) => titleFromItem(item)?.mediaId).filter(Boolean);
      if (ids.some((id) => seen.has(id))) return false;
      for (const id of ids) seen.add(id);
      return true;
    });
  }

  /** `refresh` asks again for every page that is on screen, so the place in the grid stays. */
  async function loadFeed(feed, { append = false, reconnect = false, refresh = false } = {}) {
    browse.abort?.abort();
    const abort = new AbortController();
    browse.abort = abort;
    const gen = ++browse.gen;
    const removed = (feed.startsWith("saved_") || feed.startsWith("radar_")) ? [] : null;
    browse.savedRemovals = removed;
    if (!append && !refresh) browse.page = 0;
    const first = append ? browse.page + 1 : 1;
    let page = refresh ? Math.max(1, browse.page) : first;
    browse.feed = feed;
    const grid = $("browse-grid");
    const more = $("browse-more");
    // A shelf that has nothing keeps saying so, with the way out, until there is an answer.
    const stillEmpty = refresh && browse.page > 0 && !grid.children.length;
    $("browse-retry").hidden = true;
    if (!stillEmpty) $("browse-unfilter").hidden = true;
    more.hidden = true;
    if (!append) {
      $("browse-alt").hidden = true;
      // Preserve current grid height and existing tiles until the next feed arrives so
      // clicking a filter never collapses the document or pushes tiles down with status text.
      const prevHeight = grid.offsetHeight || 0;
      if (prevHeight > 0 && grid.style) grid.style.minHeight = `${prevHeight}px`;
      if (grid.children.length) {
        grid.dataset.loading = "true";
        setText($("browse-status"), "");
      } else if (!stillEmpty) {
        setText($("browse-status"), "Gathering titles…");
      }
      grid.setAttribute("aria-busy", "true");
    } else {
      more.disabled = true;
    }
    const params = new URLSearchParams({ page: String(first) });
    // "4K ready" and similar per-TV facts on Tonight shelves are for the TV you're browsing for.
    if (feed.startsWith("tonight:") && activeDevice()?.id) params.set("device", activeDevice().id);
    let filtered = false;
    try {
      if (feed.startsWith("library:")) {
        await libraryPicksSettled(gen);
        if (gen !== browse.gen) return;
        filtered = libraryFiltered();
      }
      if (filtered) {
        for (const [key, value] of Object.entries(browse.filters)) {
          if (value && !(key === "watch" && value === "all")) params.set(key, value);
        }
      }
      const ask = () => Promise.all(Array.from({ length: page - first + 1 }, (_, n) => {
        params.set("page", String(first + n));
        return getJson(`/api/v1/feed/${encodeURIComponent(feed)}?${params}`, abort.signal);
      }));
      let pages = await ask();
      for (let tries = 1; gen === browse.gen && !sameSnapshot(pages); tries++) {
        // The first page always fits itself, and the rest can be paged to from there.
        if (tries > SNAPSHOT_TRIES) page = first;
        pages = await ask();
      }
      if (gen !== browse.gen) return;
      const res = pages.at(-1);
      const seen = new Set(append ? [...grid.children].map((li) => li.dataset.id) : []);
      const nowMins = minutesOfDay(new Date());
      const filterWatched = hideWatched
        && !feed.startsWith("history_")
        && !feed.startsWith("saved_")
        && !feed.startsWith("radar_")
        && !feed.startsWith("library:");
      const rawItems = pages.flatMap((each) => (Array.isArray(each?.items) ? each.items : []))
        .map((item) => ({ item, title: titleFromItem(item) }))
        .filter(({ title }) => title && !removed?.some((matches) => matches(title.mediaId, title.workId))
          && !seen.has(title.mediaId) && seen.add(title.mediaId));
      const tiles = filterWatched ? rawItems.filter(({ title }) => title.watched !== true) : rawItems;
      const hiddenByWatched = filterWatched && rawItems.length > 0 && tiles.length === 0;
      if (reconnect && removed && tiles.length && (detail.title || savedWrite)) {
        confirmSavedMembership((t) => {
          const matches = savedMatcher({ media_id: t.mediaId, work_id: t.workId });
          return tiles.some(({ title }) => matches(title.mediaId, title.workId));
        });
      }
      const isSavedOrRadar = feed.startsWith("saved_") || feed.startsWith("radar_");
      const nodes = tiles.map(({ item, title }) =>
        gridTile(title, tonightReason(feed, item, nowMins), null, isSavedOrRadar, item));
      if (append) grid.append(...nodes);
      else grid.replaceChildren(...nodes);
      browse.page = page;
      browse.hasMore = res?.has_more === true;
      more.hidden = !browse.hasMore;
      $("browse-unfilter").hidden = true;
      if (grid.children.length) setText($("browse-status"), "");
      // A tight Ends Before budget (30–55 minutes) can honestly fit nothing: that is the
      // calm Tonight answer, not a shelf still waiting on picks.
      else if (hiddenByWatched) setText($("browse-status"), "Everything on this shelf is watched. Turn off Hide watched in Settings to show them.");
      else if (feed.startsWith("tonight:fits:")) showTonightEmpty(savedLightsOut());
      else if (feed.startsWith("history_")) setText($("browse-status"), "Nothing watched here yet.");
      else if (feed.startsWith("radar_")) setText($("browse-status"), "Nothing waiting on Release Radar yet. Tap Release Radar on any title to watch for it.");
      else if (feed.startsWith("saved_")) setText($("browse-status"), "Nothing saved here yet. Tap Save on any title to keep it here.");
      else if (filtered) {
        setText($("browse-status"), "No titles match these filters.");
        $("browse-unfilter").hidden = false;
      }
      else if (feed.startsWith("library:shelf:")) setText($("browse-status"), "Nothing on this shelf right now.");
      else if (feed.startsWith("library:")) setText($("browse-status"), "Your library is empty. Scan a local folder or sync a media server from Velvet setup to see titles here.");
      else setText($("browse-status"), "Nothing on this shelf yet. Fresh picks arrive from your Velvet Brain in a moment.");
    } catch (error) {
      if (gen !== browse.gen || abort.signal.aborted) return;
      // No answer changes nothing about what this feed shows already, unless it may not be seen.
      if (refresh && browse.page > 0 && !isContentBlockedError(error)) {
        more.hidden = !browse.hasMore;
        return;
      }
      if (!append) grid.replaceChildren();
      $("browse-unfilter").hidden = true;
      if (isContentBlockedError(error)) {
        setText($("browse-status"), contentBlockedMessage(error));
        $("browse-retry").hidden = true;
        return;
      }
      // The Brain answered, but the list's source did not: say that, instead of blaming the connection.
      const sourceDown = error?.status === 502 && error.code === "UPSTREAM_ERROR";
      setText($("browse-status"), append ? "Couldn’t load more titles."
        : sourceDown ? "This list isn’t available right now." : "Couldn’t reach your Velvet Brain for this shelf.");
      $("browse-retry").hidden = false;
      $("browse-retry").onclick = () => {
        haptic();
        loadFeed(feed, { append, refresh });
      };
    } finally {
      if (gen === browse.gen) {
        browse.savedRemovals = null;
        grid.removeAttribute("aria-busy");
        delete grid.dataset.loading;
        if (grid.style) grid.style.minHeight = "";
        more.disabled = false;
      }
    }
  }

  /** A poster tile; on Tonight shelves its one meta line is the reason it fits tonight. */
  function gridTile(title, reason = null, hint = null, saved = false, item = null) {
    const li = element("li", "grid-item");
    li.dataset.id = title.mediaId;
    if (title.workId) li.dataset.workId = String(title.workId);
    const open = element("button", "tile");
    open.type = "button";
    const art = posterNode(title, "tile-art", { fallback: "title", width: 112, height: 168 });
    if (Number.isFinite(title.progressPct) && title.progressPct > 1) art.append(progressBar(title.progressPct));
    open.append(art, element("span", "tile-title", title.title));
    if (reason) open.append(element("span", "tile-meta tile-reason", reason));
    else if (title.year) open.append(element("span", "tile-meta", String(title.year)));
    else if (isCollection(title.mediaId) && title.overview) open.append(element("span", "tile-meta", title.overview));
    if (saved) {
      const row = radarEntry(title.mediaId, title.workId);
      decorateRadar(li, row);
      const label = savedRadarLabel(row);
      const tag = element("span", "tile-meta saved-radar", label);
      tag.hidden = !label;
      open.append(tag);
    }
    open.addEventListener("click", () => {
      haptic();
      const liveHint = hint || (saved ? arrivalHintFor(item, radarEntry(title.mediaId, title.workId)) : null);
      openTitle(title, liveHint || {});
    });
    li.append(open);
    return li;
  }

  for (const button of $("browse-sections").children) {
    button.addEventListener("click", () => {
      haptic();
      selectSection(button.dataset.section, { user: true });
    });
  }
  $("browse-more").addEventListener("click", () => {
    haptic();
    if (browse.feed && browse.hasMore) loadFeed(browse.feed, { append: true });
  });
  radioKeys($("browse-sections"));
  radioKeys($("shelf-groups"));
  radioKeys($("library-shelves"));
  radioKeys($("shelf-chips"));
  radioKeys($("library-watch"));

  /* ---------- Opt-in Wrestling ---------- */

  /**
   * The household's opt-in Wrestling section. The flag lives on the brain
   * (`GET|POST /api/v1/wrestling/settings`, pushed as `wrestling_prefs`).
   * While it is off nothing changes: the fourth Browse radio stays hidden and
   * `/api/v1/wrestling/discovery` is never requested.
   */
  function wrestlingPrefsFrom(raw) {
    if (!raw || typeof raw !== "object" || typeof raw.enabled !== "boolean") return null;
    return { enabled: raw.enabled, rev: Number.isInteger(raw.rev) && raw.rev >= 0 ? raw.rev : 0 };
  }

  function wrestlingCategoriesFrom(raw) {
    return (Array.isArray(raw?.categories) ? raw.categories : []).filter((c) => c?.section === "wrestling");
  }

  function renderWrestling() {
    $("browse-section-wrestling").hidden = !wrestling.enabled;
    syncBrowseSectionRadios(browse.section);
    syncBrowseSectionThumb();
    const toggle = $("setup-wrestling");
    toggle.setAttribute("aria-checked", String(wrestling.enabled));
    toggle.disabled = wrestling.pending;
    $("setup-library").hidden = !wrestling.known;
  }

  /** Adopts the brain's flag unless it is older than the one we hold. */
  function applyWrestling(prefs) {
    if (!prefs || prefs.rev < wrestling.rev) return false;
    wrestling.rev = prefs.rev;
    wrestling.known = true;
    const changed = prefs.enabled !== wrestling.enabled;
    wrestling.enabled = prefs.enabled;
    if (changed) {
      wrestling.gen++;
      browse.categories = browse.categories.filter((c) => c?.section !== "wrestling");
      if (!wrestling.enabled) {
        browse.selection.delete("wrestling");
        if (browse.section === "wrestling") {
          browse.section = "movies";
          if (browse.loaded && browse.categories.length) selectSection("movies", { force: true });
        }
      } else if (browse.loaded) loadWrestlingDiscovery();
    }
    renderWrestling();
    return changed;
  }

  /** Adds the Wrestling shelves to a loaded Browse once the household turns the section on. */
  async function loadWrestlingDiscovery() {
    if (!wrestling.enabled) return;
    const gen = wrestling.gen;
    const ring = await getJson(WRESTLING_DISCOVERY_PATH).catch(() => null);
    if (gen !== wrestling.gen || !wrestling.enabled) return;
    browse.categories = [...browse.categories.filter((c) => c?.section !== "wrestling"), ...wrestlingCategoriesFrom(ring)];
    if (browse.section === "wrestling") selectSection("wrestling", { force: true });
  }

  /** On connect: the household's flag (an older brain without the route keeps it off and the row hidden). */
  async function loadWrestling() {
    try {
      applyWrestling(wrestlingPrefsFrom(await getJson(WRESTLING_SETTINGS_PATH)));
    } catch { /* off until the brain answers */ }
  }

  /** Setup › Pro Wrestling. The brain owns the flag; on failure the row shows the real one. */
  async function setWrestlingEnabled(enabled) {
    if (wrestling.pending) return;
    wrestling.pending = true;
    renderWrestling();
    try {
      const res = await apiJson(WRESTLING_SETTINGS_PATH, { method: "POST", body: { enabled }, includeSetupToken: false, timeoutMs: 12000 });
      wrestling.pending = false;
      applyWrestling(wrestlingPrefsFrom(res));
    } catch {
      wrestling.pending = false;
      toast("Couldn’t change Pro Wrestling");
    }
    renderWrestling();
  }

  $("setup-wrestling").addEventListener("click", () => {
    haptic();
    setWrestlingEnabled(!wrestling.enabled);
  });
  renderWrestling();

  /* ---------- Household Community Reviews opt-in ---------- */

  function receptionPrefsFrom(value) {
    if (!value || typeof value !== "object" || typeof value.reviews_enabled !== "boolean") return null;
    const rev = Number.isInteger(value.rev) && value.rev >= 0 ? value.rev : 0;
    return { reviewsEnabled: value.reviews_enabled, rev };
  }

  function renderReceptionPrefs() {
    const toggle = $("setup-reviews");
    const section = $("setup-reception");
    if (!toggle || !section) return;
    toggle.setAttribute("aria-checked", String(reception.reviewsEnabled));
    toggle.disabled = reception.pending;
    section.hidden = !reception.known;
  }

  function applyReceptionPrefs(prefs) {
    if (!prefs || prefs.rev < reception.rev) return false;
    reception.rev = prefs.rev;
    reception.known = true;
    const changed = prefs.reviewsEnabled !== reception.reviewsEnabled;
    reception.reviewsEnabled = prefs.reviewsEnabled;
    renderReceptionPrefs();
    if (changed) {
      if (!reception.reviewsEnabled) {
        if ($("reviews-sheet")?.open) $("reviews-sheet").close();
        if (detail.reception) {
          detail.reception = { ...detail.reception, reviews_enabled: false, reviews: null, reviews_error: null };
        }
        detail.revealedSpoilers = new Set();
        renderTitleReception();
      } else if (titleSheet.open && detail.title) {
        loadTitleReception(detail.gen, detail.abort?.signal);
      }
    }
    return changed;
  }

  async function loadReceptionPrefs() {
    try {
      applyReceptionPrefs(receptionPrefsFrom(await getJson(RECEPTION_SETTINGS_PATH)));
    } catch { /* off until the brain answers */ }
  }

  async function setReviewsEnabled(enabled) {
    if (reception.pending) return;
    reception.pending = true;
    renderReceptionPrefs();
    try {
      const res = await apiJson(RECEPTION_SETTINGS_PATH, {
        method: "POST",
        body: { reviews_enabled: enabled },
        includeSetupToken: false,
        timeoutMs: 12000,
      });
      reception.pending = false;
      applyReceptionPrefs(receptionPrefsFrom(res));
    } catch {
      reception.pending = false;
      toast("Couldn’t change Community reviews");
    }
    renderReceptionPrefs();
  }

  $("setup-reviews")?.addEventListener("click", () => {
    haptic();
    setReviewsEnabled(!reception.reviewsEnabled);
  });
  renderReceptionPrefs();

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

  const AWAY_URL_STORAGE_KEY = "velvet.remote.away_url";
  const AWAY_RECOVERY_DELAY_MS = 12000;
  const PAIR_SHARE_LAN_NOTE =
    "Scan on the same Wi-Fi, tap Allow if asked for Local Network access, then Add to Home Screen for a full-screen remote.";
  const PAIR_SHARE_AWAY_NOTE = "These links work at home, on the same Wi-Fi.";
  let pairingInfoCache = null;
  let pairShareTarget = "mdns";
  let pairQrObjectUrl = null;
  let pairQrRequest = 0;
  let pairAwayQrObjectUrl = null;
  let pairAwayQrRequest = 0;
  let awayRecoveryTimer = 0;

  function revokePairQrUrl() {
    if (pairQrObjectUrl && typeof URL !== "undefined" && typeof URL.revokeObjectURL === "function") {
      try { URL.revokeObjectURL(pairQrObjectUrl); } catch { /* ignore */ }
    }
    pairQrObjectUrl = null;
  }

  function revokePairAwayQrUrl() {
    if (pairAwayQrObjectUrl && typeof URL !== "undefined" && typeof URL.revokeObjectURL === "function") {
      try { URL.revokeObjectURL(pairAwayQrObjectUrl); } catch { /* ignore */ }
    }
    pairAwayQrObjectUrl = null;
  }

  function readCachedAwayUrl() {
    try {
      const raw = localStorage.getItem(AWAY_URL_STORAGE_KEY);
      return cleanRootUrl(raw || "");
    } catch {
      return "";
    }
  }

  function writeCachedAwayUrl(rawUrl) {
    const cleaned = cleanRootUrl(rawUrl || "");
    if (!cleaned) return;
    try {
      localStorage.setItem(AWAY_URL_STORAGE_KEY, cleaned);
    } catch { /* ignore */ }
  }

  function isTailscaleIpHost(hostname) {
    const host = String(hostname || "").trim().replace(/^\[|\]$/g, "").replace(/\.$/, "").toLowerCase();
    if (!host) return false;
    const v4 = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(host);
    if (v4) {
      const a = Number(v4[1]);
      const b = Number(v4[2]);
      const c = Number(v4[3]);
      const d = Number(v4[4]);
      if (a <= 255 && b <= 255 && c <= 255 && d <= 255) {
        return a === 100 && b >= 64 && b <= 127;
      }
      return false;
    }
    return host.startsWith("fd7a:115c:a1e0:");
  }

  function urlHostname(raw) {
    if (typeof raw !== "string" || !raw.trim()) return "";
    try {
      return new URL(raw).hostname.replace(/^\[|\]$/g, "").replace(/\.$/, "").toLowerCase();
    } catch {
      return "";
    }
  }

  function isTailscaleOrigin(loc, info) {
    const rawHost = loc?.hostname || urlHostname(loc?.href || loc?.origin || "");
    const host = String(rawHost || "").trim().replace(/^\[|\]$/g, "").replace(/\.$/, "").toLowerCase();
    if (!host) return false;
    if (isTailscaleIpHost(host)) return true;
    const tsHost = urlHostname(info?.tailscale_url);
    if (tsHost && tsHost === host) return true;
    const nameHost = urlHostname(info?.tailscale_name_url);
    if (nameHost && nameHost === host) return true;
    return false;
  }

  function clearAwayRecoveryTimer() {
    if (awayRecoveryTimer) {
      clearTimeout(awayRecoveryTimer);
      awayRecoveryTimer = 0;
    }
  }

  function hideAwayRecoveryHint() {
    const node = $("away-recovery-hint");
    if (node) node.hidden = true;
  }

  function showAwayRecoveryHintIfEligible() {
    const node = $("away-recovery-hint");
    const link = $("away-recovery-link");
    if (!node || !link) return;
    if (isTailscaleOrigin(location, pairingInfoCache)) {
      node.hidden = true;
      return;
    }
    const cached = readCachedAwayUrl();
    if (!cached) {
      node.hidden = true;
      return;
    }
    link.href = `${cached}/remote`;
    node.hidden = false;
  }

  function scheduleAwayRecoveryHint() {
    if (awayRecoveryTimer || isTailscaleOrigin(location, pairingInfoCache)) return;
    if (!readCachedAwayUrl()) return;
    awayRecoveryTimer = setTimeout(() => {
      awayRecoveryTimer = 0;
      if ($("link-state")?.dataset.state === "reconnecting") {
        showAwayRecoveryHintIfEligible();
      }
    }, AWAY_RECOVERY_DELAY_MS);
  }

  function buildAwaySpareHref(info) {
    const away = cleanRootUrl(info?.tailscale_url || "");
    if (!away) return "https://getvelvet.tv/away";
    const params = new URLSearchParams();
    params.set("v", "1");
    params.set("away", away);
    const home = cleanRootUrl(info?.mdns_url || info?.lan_url || "");
    if (home) params.set("home", home);
    const name = String(info?.brain_name || "Velvet Brain").trim().slice(0, 40);
    if (name) params.set("name", name);
    return `https://getvelvet.tv/away#${params.toString()}`;
  }

  function resolveAwayShare(info) {
    const root = cleanRootUrl(info?.tailscale_url || "");
    const nameRoot = cleanRootUrl(info?.tailscale_name_url || "");
    const copyUrl = root ? `${root}/remote` : "";
    const rawCode = typeof info?.pair_code === "string" ? info.pair_code.trim() : "";
    const appendCode = Boolean(setupStatus?.require_auth && /^\d{6}$/.test(rawCode));
    const openUrl = copyUrl && appendCode ? `${copyUrl}#pair=${rawCode}` : copyUrl;
    return {
      available: Boolean(root),
      rootUrl: root,
      displayUrl: copyUrl,
      openUrl,
      nameUrl: nameRoot ? `${nameRoot}/remote` : "",
      spareHref: buildAwaySpareHref(info),
    };
  }

  async function refreshPairAwayQr() {
    const frame = $("pair-away-qr-frame");
    const img = $("pair-away-qr-img");
    if (!frame || !img) return;
    const token = ++pairAwayQrRequest;
    const qrPath = "/api/v1/pairing/qr.svg?target=tailscale";
    try {
      const response = await fetch(qrPath, {
        headers: authHeaders({ Accept: "image/svg+xml" }),
        redirect: "error",
      });
      if (token !== pairAwayQrRequest) return;
      if (!response.ok) {
        frame.hidden = true;
        return;
      }
      if (typeof response.blob === "function" && typeof URL !== "undefined" && typeof URL.createObjectURL === "function") {
        const blob = await response.blob();
        if (token !== pairAwayQrRequest) return;
        revokePairAwayQrUrl();
        pairAwayQrObjectUrl = URL.createObjectURL(blob);
        img.src = pairAwayQrObjectUrl;
      } else {
        img.src = qrPath;
      }
      frame.hidden = false;
    } catch {
      if (token !== pairAwayQrRequest) return;
      frame.hidden = true;
    }
  }

  function renderPairAway(info) {
    const panel = $("pair-away");
    const ready = $("pair-away-ready");
    const empty = $("pair-away-empty");
    if (!panel || !ready || !empty) return;
    const away = resolveAwayShare(info);
    if (!away.available) {
      ready.hidden = true;
      empty.hidden = false;
      revokePairAwayQrUrl();
      const qrFrame = $("pair-away-qr-frame");
      if (qrFrame) qrFrame.hidden = true;
      return;
    }
    writeCachedAwayUrl(away.rootUrl);
    ready.hidden = false;
    empty.hidden = true;
    const onTailscale = isTailscaleOrigin(location, info);
    const intro = $("pair-away-intro");
    const urlNode = $("pair-away-url");
    const nameNode = $("pair-away-name-url");
    const openLink = $("pair-away-open");
    const hint = $("pair-away-hint");
    const spare = $("pair-away-spare");
    const qrFrame = $("pair-away-qr-frame");

    if (intro) {
      setText(
        intro,
        onTailscale
          ? "You’re on your away address now. Add it to your Home Screen to keep it."
          : "Reach this Velvet from a hotel or a friend’s place. Tailscale needs to be on this phone too.",
      );
    }
    if (urlNode) {
      urlNode.dataset.raw = away.displayUrl;
      setText(urlNode, away.displayUrl);
    }
    if (nameNode) {
      nameNode.hidden = !away.nameUrl;
      if (away.nameUrl) setText(nameNode, `Also trusted: ${away.nameUrl}`);
    }
    if (openLink) {
      openLink.hidden = onTailscale;
      openLink.href = away.openUrl;
    }
    if (hint) {
      hint.hidden = onTailscale;
      setText(hint, "Opening it now is a good test. If it loads, add it to your Home Screen and it works from anywhere.");
    }
    if (spare) {
      spare.href = away.spareHref;
    }
    if (onTailscale) {
      if (qrFrame) qrFrame.hidden = true;
      revokePairAwayQrUrl();
    } else if (panel.open) {
      refreshPairAwayQr();
    } else if (qrFrame) {
      qrFrame.hidden = true;
    }
  }

  function cleanRootUrl(raw) {
    if (typeof raw !== "string") return "";
    return raw.trim().replace(/\/remote\/?$/i, "").replace(/\/+$/, "");
  }

  function mdnsLabelFor(rawUrl) {
    try {
      return new URL(rawUrl).hostname || "velvet.local";
    } catch {
      return "velvet.local";
    }
  }

  function resolvePairShare(info, target) {
    const mdnsUrl = cleanRootUrl(info?.mdns_url || "");
    const lanUrl = cleanRootUrl(info?.lan_url || info?.remote_url || "");
    const effectiveTarget = target === "lan" || !mdnsUrl ? "lan" : "mdns";
    const displayUrl = effectiveTarget === "mdns" ? mdnsUrl : lanUrl;
    const rawCode = typeof info?.pair_code === "string" ? info.pair_code.trim() : "";
    const appendCode = Boolean(setupStatus?.require_auth && /^\d{6}$/.test(rawCode));
    const shareUrl = displayUrl && appendCode ? `${displayUrl}#pair=${rawCode}` : displayUrl;
    return {
      hasMdns: Boolean(mdnsUrl),
      mdnsLabel: mdnsUrl ? mdnsLabelFor(mdnsUrl) : "velvet.local",
      target: effectiveTarget,
      displayUrl,
      shareUrl,
    };
  }

  async function refreshPairQr(target) {
    const frame = $("pair-qr-frame");
    const img = $("pair-qr-img");
    if (!frame || !img) return;
    const token = ++pairQrRequest;
    const qrPath = `/api/v1/pairing/qr.svg?target=${encodeURIComponent(target)}`;
    try {
      const response = await fetch(qrPath, {
        headers: authHeaders({ Accept: "image/svg+xml" }),
        redirect: "error",
      });
      if (token !== pairQrRequest) return;
      if (!response.ok) {
        frame.hidden = true;
        return;
      }
      if (typeof response.blob === "function" && typeof URL !== "undefined" && typeof URL.createObjectURL === "function") {
        const blob = await response.blob();
        if (token !== pairQrRequest) return;
        revokePairQrUrl();
        pairQrObjectUrl = URL.createObjectURL(blob);
        img.src = pairQrObjectUrl;
      } else {
        img.src = qrPath;
      }
      frame.hidden = false;
    } catch {
      if (token !== pairQrRequest) return;
      frame.hidden = true;
    }
  }

  function renderPairAddPhone(info) {
    const section = $("pair-add-phone");
    if (!section) return;
    const share = resolvePairShare(info, pairShareTarget);
    if (!share.displayUrl) {
      section.hidden = true;
      revokePairQrUrl();
      return;
    }
    pairShareTarget = share.target;
    section.hidden = false;
    const switcher = $("pair-target-switch");
    const mdnsBtn = $("pair-target-mdns");
    const lanBtn = $("pair-target-lan");
    if (switcher && mdnsBtn && lanBtn) {
      switcher.hidden = !share.hasMdns;
      setText(mdnsBtn, share.mdnsLabel);
      mdnsBtn.setAttribute("aria-selected", String(share.target === "mdns"));
      lanBtn.setAttribute("aria-selected", String(share.target === "lan"));
    }
    const urlNode = $("pair-share-url");
    if (urlNode) {
      urlNode.dataset.raw = share.shareUrl;
      setText(urlNode, share.displayUrl);
    }
    const nativeShare = $("pair-native-share");
    if (nativeShare) {
      nativeShare.hidden = typeof navigator?.share !== "function";
    }
    const shareNote = $("pair-share-note");
    if (shareNote) {
      setText(shareNote, isTailscaleOrigin(location, info) ? PAIR_SHARE_AWAY_NOTE : PAIR_SHARE_LAN_NOTE);
    }
    refreshPairQr(share.target);
  }

  function renderPairManualHint({ redacted, paired = Boolean(authToken) }) {
    const hint = $("pair-manual-hint");
    if (!hint) return;
    if (redacted) {
      hint.replaceChildren(
        document.createTextNode("Run "),
        element("code", "mono-inline", "velvet-brain pair-url"),
        document.createTextNode(" on your Brain host (Docker: "),
        element("code", "mono-inline", "docker compose exec velvet velvet pair-url"),
        document.createTextNode(") for a single-use link, or open Phone Pairing › Pair another device on an already-paired phone for a 6-digit code."),
      );
    } else if (paired) {
      hint.replaceChildren(
        document.createTextNode("This browser is already paired. Share the link above or open Pair another device to add another phone."),
      );
    } else {
      hint.replaceChildren(
        document.createTextNode("This Brain is in open LAN mode — pairing isn’t required."),
      );
    }
  }

  async function loadPairing({ keepManualOpen = false } = {}) {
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
      pairingInfoCache = info;
      const rawCode = typeof info.pair_code === "string" ? info.pair_code.trim() : "";
      const spacedCode = /^\d{6}$/.test(rawCode) ? `${rawCode.slice(0, 3)} ${rawCode.slice(3)}` : (rawCode || "······");
      pairCodeNode.dataset.raw = rawCode;
      setText(pairCodeNode, spacedCode);
      if (rawCode) {
        const brainName = info.brain_name || "Velvet Brain";
        const onTailscale = isTailscaleOrigin(location, info);
        pairStatus.hidden = false;
        setText(
          $("pair-status-title"),
          authToken ? "This phone is paired" : onTailscale ? "Connected over Tailscale" : "Connected on LAN",
        );
        setText(
          $("pair-status-detail"),
          `${brainName} is ready${onTailscale ? " over Tailscale." : " on this network."}`,
        );
        pairShare.hidden = false;
        pairShare.open = false;
        pairManual.hidden = !authToken && !keepManualOpen;
        pairManual.open = Boolean(keepManualOpen);
        renderPairManualHint({ redacted: false, paired: Boolean(authToken) });
        renderPairAddPhone(info);
        renderPairAway(info);
        if (!authToken && (pairingRequired || setupStatus?.require_auth === true)) {
          // A non-redacted pair_code without a bearer proves require_auth is now off.
          clearPairingRequired({ shouldReconnect: true });
        }
      } else {
        pairStatus.hidden = true;
        pairShare.hidden = true;
        pairShare.open = false;
        pairManual.hidden = false;
        pairManual.open = true;
        renderPairManualHint({ redacted: true, paired: false });
        renderPairAddPhone(null);
        renderPairAway(info);
        if (!authToken) {
          enterPairingRequired({ openSheetIfIdle: false });
        }
      }
      fact(list, "Name", info.brain_name);
      if (info.mdns_url) fact(list, "Local name", info.mdns_url);
      fact(list, "LAN", info.lan_url);
      fact(list, "Away address", info.tailscale_url);
      if (info.tailscale_name_url) fact(list, "Away name", info.tailscale_name_url);
      fact(list, "Remote", info.remote_url);
    } else {
      pairingInfoCache = null;
      pairCodeNode.dataset.raw = "";
      pairStatus.hidden = true;
      pairShare.hidden = true;
      pairShare.open = false;
      pairManual.open = true;
      renderPairAddPhone(null);
      renderPairAway(null);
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

  function openPairing({ focusManual = false, notice = "", tone = "info", automatic = false } = {}) {
    if (!automatic) pairingOpenedAutomatically = false;
    const feedback = $("pair-feedback");
    if (notice) {
      feedback.hidden = false;
      feedback.dataset.state = tone === "error" ? "error" : "";
      setText(feedback, notice);
    } else {
      feedback.hidden = true;
    }
    const needsPair = Boolean((pairingRequired || setupStatus?.require_auth) && !authToken);
    $("pair-manual").hidden = !focusManual && !needsPair && !authToken && setupStatus?.require_auth === false;
    $("pair-manual").open = focusManual || needsPair;
    renderPairManualHint({ redacted: needsPair, paired: Boolean(authToken) });
    $("pair-share").open = false;
    if ($("pair-away")) $("pair-away").open = false;
    $("brain-diagnostics").open = false;
    updatePairSubmit();
    openSheet($("pairing-sheet"));
    loadPairing({ keepManualOpen: focusManual });
    if (focusManual) $("pair-input")?.focus?.({ preventScroll: true });
  }

  $("open-pairing").addEventListener("click", () => {
    haptic();
    openPairing({
      focusManual: Boolean(pairingRequired && !authToken),
      notice: pairingRequired && !authToken ? (pendingPairingNotice || PAIR_INITIAL_NOTICE) : "",
      tone: pairingRequired && !authToken ? pendingPairingTone : "info",
    });
  });

  $("link-state")?.addEventListener("click", () => {
    if (!(pairingRequired && !authToken)) return;
    haptic();
    openPairing({
      focusManual: true,
      notice: pendingPairingNotice || PAIR_INITIAL_NOTICE,
      tone: pendingPairingTone,
    });
  });

  $("idle-pair")?.addEventListener("click", () => {
    haptic();
    openPairing({
      focusManual: true,
      notice: pendingPairingNotice || PAIR_INITIAL_NOTICE,
      tone: pendingPairingTone,
    });
  });

  $("pairing-sheet")?.addEventListener("close", () => {
    pairQrRequest += 1;
    pairAwayQrRequest += 1;
    revokePairQrUrl();
    revokePairAwayQrUrl();
  });

  $("pair-away")?.addEventListener("toggle", () => {
    const panel = $("pair-away");
    if (!panel?.open || !pairingInfoCache) return;
    const away = resolveAwayShare(pairingInfoCache);
    if (away.available && !isTailscaleOrigin(location, pairingInfoCache)) {
      refreshPairAwayQr();
    }
  });

  $("pair-away-copy")?.addEventListener("click", async () => {
    haptic(6);
    const node = $("pair-away-url");
    if (!node) return;
    toast((await copyText(node)) ? "Away link copied" : "Selected. Use your phone’s copy action.");
  });

  for (const btn of [$("pair-target-mdns"), $("pair-target-lan")].filter(Boolean)) {
    btn.addEventListener("click", () => {
      const next = btn.dataset.pairTarget === "lan" ? "lan" : "mdns";
      if (next === pairShareTarget || !pairingInfoCache) return;
      haptic(6);
      pairShareTarget = next;
      renderPairAddPhone(pairingInfoCache);
    });
  }

  $("pair-copy-link")?.addEventListener("click", async () => {
    haptic(6);
    const node = $("pair-share-url");
    if (!node) return;
    toast((await copyText(node)) ? "Remote link copied" : "Selected. Use your phone’s copy action.");
  });

  $("pair-native-share")?.addEventListener("click", async () => {
    haptic(6);
    if (!pairingInfoCache || typeof navigator?.share !== "function") return;
    const share = resolvePairShare(pairingInfoCache, pairShareTarget);
    if (!share.shareUrl) return;
    try {
      await navigator.share({
        title: pairingInfoCache.brain_name || "Velvet Remote",
        url: share.shareUrl,
      });
    } catch (err) {
      if (err && err.name === "AbortError") return;
      const node = $("pair-share-url");
      if (node && await copyText(node)) toast("Remote link copied");
    }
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
      if (result.openLan) {
        setText(feedback, "Connected — this Brain doesn’t require pairing.");
        clearPairingRequired({ shouldReconnect: true });
        loadPairing();
        return;
      }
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
      desc: "Cached torrent streaming. Velvet tries it first away from home.",
      placeholder: "Paste TorBox API key",
      linkLabel: "Get API key",
    },
    alldebrid: {
      desc: "Multi-host cached debrid streaming.",
      placeholder: "Paste AllDebrid API key",
      linkLabel: "Get API key",
    },
    trakt: {
      desc: "Catalog feeds, episode ratings, and Trakt account connection.",
      placeholder: "Paste Trakt Client ID",
      linkLabel: "Trakt applications",
    },
    mdblist: {
      desc: "Curated movie & show lists and ratings.",
      placeholder: "Paste MDBList API key",
      linkLabel: "Get API key",
    },
  };

  const AUDIO_PROFILES = [
    { value: "optical_spdif", label: "Optical S/PDIF" },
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
  // Counts locks and expired tokens, so a slot action can tell that its session is over.
  let setupSession = 0;
  let activeSetupTab = "setup";
  let optionalCatalogOpen = false;

  let diagnosticsData = null;
  let diagnosticsProbed = false;
  let diagnosticsReqId = 0;
  let diagnosticsProbing = false;
  let lanTelemetryData = null;
  let seasonData = null;

  /* Stream sources: custom Stremio addons. Their URLs embed debrid keys, so the only copy a URL
   * ever has on this page is the password input the viewer typed it into. */
  const ADDON_LIMIT_FALLBACK = 16;
  const ADDON_NAME_MAX = 64;
  const addonUiState = new Map();
  const addonCardNodes = new Map();
  const addonCardSignatures = new WeakMap();
  const addonForm = { open: false, busy: null, feedback: null, gen: 0 };
  const aioImport = {
    open: false,
    step: "form", // "form" | "preview" | "results"
    busy: null, // null | "fetching" | "importing"
    feedback: null,
    preview: null,
    selected: new Set(),
    results: null,
    gen: 0,
  };
  let addonDom = null;
  let addonsData = null;
  let addonsUnsupported = false;
  let addonsLocked = null;
  let addonsError = null;
  let addonsReqId = 0;
  // Counts what this page changed about addons: a list the brain read before that is out of date.
  let addonsRevision = 0;
  let addonsOutdated = false;
  const addonCatalogDom = new WeakMap();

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

  function isParentalPinRequiredError(err) {
    return Boolean(err && err.status === 403 && err.code === "PIN_REQUIRED");
  }

  function setupNeedsParentalPin() {
    // A setup token the Brain accepted also opens the Guardian lock.
    if (setupToken && setupStatus?.setup_unlocked === true && !setupParentalLocked) return false;
    return !parentalToken && Boolean(setupParentalLocked || profiles.list?.parental_pin_configured);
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
    const hasDebrid = debridSlots.some((s) => s.configured === true);
    const readyCount = (hasCatalog ? 1 : 0) + (hasDebrid ? 1 : 0);
    return { slots, catalogSlots, debridSlots, hasCatalog, hasDebrid, readyCount };
  }

  function extractSetupTokenInput(raw) {
    const text = String(raw || "").trim();
    if (!text) return "";
    // Accept a pasted full setup link (`http://…/remote#setup?token=…`), fragment, or query param.
    const match = /(?:[?#&]|^)token=([0-9a-fA-F]{16,128})(?:[&#\s]|$)/.exec(text);
    if (match) return match[1];
    const hashToken = /setup_token=([0-9a-fA-F]{16,128})(?:[&#\s]|$)/.exec(text);
    if (hashToken) return hashToken[1];
    return text;
  }

  function setupSessionUnlocked() {
    if (!setupStatus) return Boolean(setupToken);
    if (typeof setupStatus.setup_unlocked === "boolean") return setupStatus.setup_unlocked;
    if (setupStatus.setup_token_required) return Boolean(setupToken);
    return true;
  }

  function renderAboutPreferences() {
    const brainEl = $("pref-about-brain");
    if (brainEl) {
      const name = diagnosticsData?.brain_name || setupStatus?.brain_name || "";
      const rawVer = diagnosticsData?.version || diagnosticsData?.update?.current_version || setupStatus?.version || "";
      const ver = typeof rawVer === "string" && rawVer.trim()
        ? (rawVer.trim().startsWith("v") ? rawVer.trim() : `v${rawVer.trim()}`)
        : "";
      const label = [name, ver].filter(Boolean).join(" · ");
      setText(brainEl, label || "Connected");
    }
    const updateEl = $("pref-about-update");
    if (updateEl) {
      const notice = brainUpdateNotice(diagnosticsData?.update);
      updateEl.hidden = !notice;
      if (notice) setText($("pref-about-latest"), `v${notice.latest}`);
    }
    const resetBtn = $("pref-reset-local");
    if (resetBtn) {
      resetBtn.dataset.armed = String(resetLocalArmed);
      setText(resetBtn, resetLocalArmed ? "Confirm reset" : "Restore");
    }
  }

  function updateBrainSubtitle(info) {
    const node = $("setup-brain-meta");
    if (!info) return;
    const parts = [info.brain_name, info.lan_url].filter(Boolean);
    setText(node, parts.join(" · "));
    renderAboutPreferences();
  }

  function updateSetupCue() {
    const trigger = $("open-setup");
    const banner = $("setup-banner");
    const tabBadge = $("tab-setup-badge");
    const needsSetup = Boolean(setupStatus && setupStatus.needs_setup === true && !setupUnsupported);

    trigger.dataset.needsSetup = String(needsSetup);
    trigger.setAttribute("aria-label", needsSetup ? "Settings, setup needed" : "Settings");

    banner.hidden = !needsSetup || setupBannerDismissed;
    if (needsSetup) {
      const steps = readinessSteps(setupStatus, [...devices.values()], usableAddonCount());
      let detail = "Add a TMDb key and connect a playback provider or an addon with video links.";
      if (steps[0].done && !steps[1].done) detail = "Catalog is ready. Connect a playback provider or an addon with video links.";
      else if (!steps[0].done && steps[1].done) detail = "Playback is ready. Add a TMDb key to load movies and shows.";
      setText($("setup-banner-detail"), detail);
      tabBadge.hidden = false;
      tabBadge.dataset.tone = "accent";
      setText(tabBadge, `${steps.filter((step) => step.done).length}/${steps.length}`);
    } else {
      // Quiet when setup is complete — no redundant green "Ready" badge.
      tabBadge.hidden = true;
    }
  }

  function updateTokenGate() {
    // A rejected legacy link only matters when this brain actually requires a setup token.
    if (setupTokenPromptReason?.legacyLink && setupStatus && !setupStatus.setup_token_required) {
      setupTokenPromptReason = null;
    }
    const gate = $("setup-token-gate");
    const unlocked = setupSessionUnlocked();
    const locked = Boolean(setupStatus?.setup_token_required && !unlocked);
    const needsToken = activeSetupTab !== "prefs" && Boolean(setupTokenPromptReason || locked);
    const needsParental = activeSetupTab !== "prefs" && setupNeedsParentalPin();
    gate.hidden = !(needsToken || needsParental);
    const parentalGate = $("setup-parental-gate");
    if (parentalGate) parentalGate.hidden = !needsParental;
    const tokenSection = $("setup-token-section");
    if (tokenSection) tokenSection.hidden = !needsToken;
    updateSetupPairingNotice();
    const gateFoot = $("setup-token-gate-foot");
    if (gateFoot && !needsToken) gateFoot.hidden = true;
    const errNode = $("setup-token-error");
    const hintNode = $("setup-token-hint");
    const clearBtn = $("setup-token-clear");
    if (clearBtn) {
      clearBtn.hidden = !(setupToken && setupStatus?.setup_token_required && unlocked);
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
        document.createTextNode("On your Brain computer, run "),
        element("code", "mono-inline", "velvet-brain setup-url"),
        document.createTextNode(" and open the link on this phone — or paste the full link or 64-character token below. Tokens stay valid for 15 minutes and lock when you close this tab."),
      );
    }
  }

  /** Drop cached account identity from Setup, and from any card that shows it. */
  function redactSetupAccounts() {
    const shown = (setupStatus?.slots || []).filter((slot) => slot?.account);
    if (!shown.length) return;
    setupStatus = {
      ...setupStatus,
      slots: setupStatus.slots.map((slot) => (slot?.account ? { ...slot, account: null } : slot)),
    };
    for (const { slot } of shown) {
      const ui = getSlotUi(slot);
      // A card being edited shows no account. Leave its half-typed key alone.
      if (ui.editing || ui.oauth) continue;
      ui.feedback = null;
      if (slotCardNodes.has(slot)) rerenderSingleSlot(slot);
    }
  }

  /** Replies to setup requests already in flight belong to the session that sent them. */
  function invalidateSetupRequests() {
    setupStatusReqId += 1;
    addonsReqId += 1;
    for (const key of SOURCE_KEYS) sources[key].reqId += 1;
    diagnosticsReqId += 1;
    if (diagnosticsProbing) setDiagnosticsProbing(false);
    $("setup-loading").hidden = true;
    $("diag-loading").hidden = true;
  }

  /** End the setup session: hide all it loaded and ignore its late replies. Typed input stays. */
  function endSetupSession() {
    setupSession += 1;
    invalidateSetupRequests();
    const signingIn = [...slotUiState].filter(([, ui]) => ui.oauth).map(([slotName]) => slotName);
    cancelAllOAuth();
    redactSetupAccounts();
    for (const slotName of signingIn) rerenderSingleSlot(slotName);
    addonsData = null;
    addonsLocked = null;
    addonsError = null;
    populateAddonSection();
    for (const key of SOURCE_KEYS) {
      const src = sources[key];
      src.data = null;
      src.locked = null;
      src.error = null;
      renderSource(key);
    }
    clearDiagnostics();
  }

  /** A deliberate lock also drops half-typed forms and every card's state. */
  function clearSetupSession() {
    endSetupSession();
    slotUiState.clear();
    resetAddonForm();
    resetSourceForms();
  }

  function reloadSetupSheet() {
    if (setupSheet?.open) {
      renderInlineAlert($("setup-error"), null);
      renderInlineAlert($("diag-error"), null);
      renderSetupTab();
    }
    updateTokenGate();
    const diagnostics = setupSheet?.open && activeSetupTab === "diagnostics";
    if (diagnostics) loadDiagnostics({ probe: false });
    loadSetupStatus({ silent: diagnostics || !setupSheet?.open });
  }

  function handleSetupAuthFailure(err) {
    if (!isSetupTokenError(err)) return false;
    // Sent before the last unlock, lock or expiry, so it says nothing about the session now.
    if (err.staleSetupToken) return true;
    const hadToken = Boolean(setupToken);
    if (setupToken) setSetupToken(null);
    // First-run callers also land here without a token. They have nothing loaded to hide.
    if (hadToken || addonsData || diagnosticsData || SOURCE_KEYS.some((key) => sources[key].data)) {
      endSetupSession();
      // The reply just dropped may have been the first one. Status is public, so ask again.
      if (!setupStatus) loadSetupStatus({ silent: true });
    }
    if (setupStatus) {
      setupStatus.setup_token_required = true;
      setupStatus.setup_unlocked = false;
    }
    setupTokenPromptReason = {
      error: hadToken || err.code === "SETUP_TOKEN_INVALID"
        ? "That setup token was rejected or has expired. Generate a fresh one on your Brain host."
        : "Unlock Brain settings with a setup token before changing accounts, sources, or devices.",
      hint: null,
    };
    updateTokenGate();
    return true;
  }

  function scrollSetupGateIntoView() {
    const body = $("setup-sheet-body");
    if (body) body.scrollTop = 0;
    const target = !$("setup-token-section")?.hidden ? $("setup-token-input") : $("setup-parental-unlock");
    target?.focus?.({ preventScroll: false });
  }

  async function unlockSetupWithParentalPin(err = null) {
    const btn = $("setup-parental-unlock");
    if (btn) btn.disabled = true;
    try {
      const pinErr = err || setupParentalLocked || {
        pinLength: profiles.list?.parental_pin_length || null,
        pinTarget: "household",
      };
      const unlocked = await requestParentalUnlock(pinErr, "Enter the Guardian PIN to view and change Brain settings.");
      if (unlocked) {
        setupParentalLocked = null;
        updateTokenGate();
        // The PIN is an extra lock. It never stands in for a setup token.
        const needsToken = !$("setup-token-section")?.hidden;
        toast(needsToken ? "Guardian PIN accepted. Brain settings still need a setup token." : "Brain settings unlocked");
        if (activeSetupTab === "diagnostics") {
          loadDiagnostics({ probe: false });
          loadSetupStatus({ silent: true });
        } else {
          loadSetupStatus({ silent: false });
        }
      }
      return Boolean(unlocked);
    } finally {
      if (btn) btn.disabled = false;
    }
  }

  function setActiveSetupTab(tab, { load = true, focus = false } = {}) {
    const nextTab = tab === "diagnostics" ? "diagnostics" : tab === "setup" ? "setup" : "prefs";
    activeSetupTab = nextTab;
    const prefsBtn = $("tab-prefs");
    const setupBtn = $("tab-setup");
    const diagBtn = $("tab-diagnostics");

    const map = [
      ["prefs", prefsBtn, $("panel-prefs")],
      ["setup", setupBtn, $("panel-setup")],
      ["diagnostics", diagBtn, $("panel-diagnostics")],
    ];
    for (const [key, btn, panel] of map) {
      const selected = key === nextTab;
      btn?.setAttribute("aria-selected", String(selected));
      if (btn) btn.tabIndex = selected ? 0 : -1;
      if (panel) panel.hidden = !selected;
    }

    updateTokenGate();
    if (focus) {
      const targetBtn = nextTab === "diagnostics" ? diagBtn : nextTab === "setup" ? setupBtn : prefsBtn;
      targetBtn?.focus();
    }
    if (load) {
      if (nextTab === "prefs") {
        loadPlaybackPrefs();
        renderPreferences();
      } else if (nextTab === "setup") {
        if (setupStatus && !setupUnsupported) renderSetupTab();
        loadSetupStatus({ silent: false });
      } else {
        loadDiagnostics({ probe: false });
      }
    }
  }

  function openSetupSheet(tab = null) {
    const resolvedTab = tab || (setupStatus?.needs_setup === true ? "setup" : "prefs");
    setActiveSetupTab(resolvedTab, { load: false, focus: false });
    openSheet(setupSheet);
    if (resolvedTab === "diagnostics") {
      loadDiagnostics({ probe: false });
      if (!setupStatus && !setupUnsupported) loadSetupStatus({ silent: true });
    } else if (resolvedTab === "setup") {
      if (setupStatus && !setupUnsupported) renderSetupTab();
      loadSetupStatus({ silent: false });
    } else {
      loadPlaybackPrefs();
      renderPreferences();
      if (!setupStatus && !setupUnsupported) loadSetupStatus({ silent: true });
    }
    if (!$("setup-token-gate").hidden) {
      const target = !$("setup-token-section")?.hidden ? $("setup-token-input") : $("setup-parental-unlock");
      target?.focus({ preventScroll: true });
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

  /** True when a slot action's reply belongs to a session that was locked, expired or since unlocked. */
  function lateSlotReply(session, err = null) {
    return session !== setupSession || Boolean(err?.staleSetupToken);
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
    const session = setupSession;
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
      if (!setupSheet.open || lateSlotReply(session)) {
        ui.busy = null;
        rerenderSingleSlot(slot.slot);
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
            slot.signed_in = true;
            slot.account = result?.account && typeof result.account === "object"
              ? result.account
              : null;
            const connectedLabel = slot.account?.username
              ? `Connected to ${slot.label} as @${slot.account.username}`
              : (result?.message || `Connected to ${slot.label}`);
            ui.feedback = { state: "ok", message: connectedLabel };
            haptic(14);
            toast(connectedLabel);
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
          // The next poll carries the new setup token.
          if (err.staleSetupToken) {
            schedulePoll();
            return;
          }
          if (requestSetupUnlock(err)) {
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
      if (lateSlotReply(session, err)) {
        rerenderSingleSlot(slot.slot);
        return;
      }
      if (requestSetupUnlock(err)) {
        ui.feedback = {
          state: "warn",
          message: `Unlock Brain settings above to sign in with ${slot.label}.`,
        };
      } else {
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
    const session = setupSession;
    if (ui.busy) return;
    const rawValue = inputEl.value.trim();
    const form = inputEl.closest?.("form");
    const submitBtn = form?.querySelector?.('button[type="submit"]');
    const cancelBtn = form?.querySelector?.('button[type="button"]');
    const card = slotCardNodes.get(slot.slot)?.card;
    const updateInlineFeedback = (fb) => {
      ui.feedback = fb;
      if (!card) return;
      const existing = [...(card.children || [])].find((node) => node?.id === `feedback-${slot.slot}`)
        || card.querySelector?.(`#feedback-${slot.slot}`);
      const next = buildFeedbackNode(fb, slot.slot);
      if (existing && next && typeof existing.replaceWith === "function") existing.replaceWith(next);
      else {
        existing?.remove?.();
        if (next) card.append(next);
      }
    };

    if (!rawValue) {
      inputEl.setAttribute("aria-invalid", "true");
      updateInlineFeedback({ state: "error", message: `Paste your ${slot.label} key first.` });
      inputEl.focus();
      return;
    }

    inputEl.removeAttribute("aria-invalid");
    ui.busy = "saving";
    ui.confirmRemove = false;
    updateInlineFeedback(null);
    // Update the form in place so the user's pasted key and focus survive validation or 401 unlock.
    if (submitBtn) {
      submitBtn.disabled = true;
      setBusyLabel(submitBtn, true, "Verifying…", "Save & Verify");
    }
    if (cancelBtn) cancelBtn.disabled = true;

    try {
      const res = await apiJson("/api/v1/setup/secrets", {
        method: "POST",
        body: { slot: slot.slot, value: rawValue, validate: true },
        timeoutMs: 25000,
      });
      // Immediately scrub the key from any DOM input once accepted so raw secrets never sit on screen.
      inputEl.value = "";
      const liveInput = $(`secret-${slot.slot}`);
      if (liveInput) liveInput.value = "";
      if (lateSlotReply(session)) {
        ui.busy = null;
        loadSetupStatus({ silent: true });
        return;
      }

      slot.configured = res?.configured !== false;
      if (slot.slot === "trakt") {
        slot.signed_in = false;
        slot.account = null;
        slot.app_credentials_configured = false;
      }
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
      if (submitBtn) {
        submitBtn.disabled = false;
        setBusyLabel(submitBtn, false, "Verifying…", "Save & Verify");
      }
      if (cancelBtn) cancelBtn.disabled = false;
      // An unlock may have rebuilt the card meanwhile. Free the form on screen, and keep what it holds.
      if (ui.saveForm && ui.saveForm.submit !== submitBtn) {
        ui.saveForm.submit.disabled = false;
        setBusyLabel(ui.saveForm.submit, false, "Verifying…", "Save & Verify");
        if (ui.saveForm.cancel) ui.saveForm.cancel.disabled = false;
      }
      if (lateSlotReply(session, err)) return;
      if (requestSetupUnlock(err)) {
        // Keep the pasted key in the input so the user doesn't have to re-paste after unlocking.
        updateInlineFeedback({
          state: "warn",
          message: `Unlock Brain settings above, then press Save & Verify again.`,
        });
      } else {
        updateInlineFeedback({
          state: "error",
          message: err.detail || err.message || `Could not save ${slot.label} key.`,
          hint: err.hint || null,
        });
        inputEl.setAttribute("aria-invalid", "true");
        inputEl.focus();
      }
    }
  }

  async function validateSlot(slot) {
    const ui = getSlotUi(slot.slot);
    const session = setupSession;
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
      if (lateSlotReply(session)) {
        rerenderSingleSlot(slot.slot);
        return;
      }
      if (res?.valid === true) {
        ui.verified = true;
        if (res.account && typeof res.account === "object") {
          slot.account = res.account;
          slot.signed_in = true;
        }
        const okMsg = res.account?.username
          ? `Connected to ${slot.label} as @${res.account.username}`
          : (res.message || `Connected to ${slot.label}`);
        ui.feedback = { state: "ok", message: okMsg };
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
      if (lateSlotReply(session, err)) {
        rerenderSingleSlot(slot.slot);
        return;
      }
      if (requestSetupUnlock(err)) {
        ui.feedback = { state: "warn", message: `Unlock Brain settings above to test ${slot.label}.` };
      } else {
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

  async function clearSlotSecret(slot, { sessionOnly = false } = {}) {
    const ui = getSlotUi(slot.slot);
    const session = setupSession;
    cancelOAuth(slot.slot, { rerender: false });
    ui.busy = "removing";
    ui.confirmRemove = false;
    ui.feedback = null;
    rerenderSingleSlot(slot.slot);

    try {
      const body = sessionOnly
        ? { slot: slot.slot, clear: true, session_only: true }
        : { slot: slot.slot, clear: true };
      const res = await apiJson("/api/v1/setup/secrets", {
        method: "POST",
        body,
        timeoutMs: 15000,
      });
      if (lateSlotReply(session)) {
        ui.busy = null;
        loadSetupStatus({ silent: true });
        return;
      }
      slot.configured = sessionOnly ? (res?.configured !== false) : false;
      slot.signed_in = false;
      slot.account = null;
      if (slot.slot === "trakt" && !sessionOnly) slot.app_credentials_configured = false;
      ui.verified = false;
      ui.editing = false;
      ui.expanded = false;
      ui.manualMode = false;
      ui.busy = null;
      const doneMsg = sessionOnly
        ? `Signed out of ${slot.label}.`
        : (res?.message || `${slot.label} removed.`);
      ui.feedback = { state: "info", message: doneMsg };
      haptic(10);
      toast(sessionOnly ? `Signed out of ${slot.label}` : `${slot.label} removed`);
      rerenderSingleSlot(slot.slot);
      loadSetupStatus({ silent: true });
    } catch (err) {
      ui.busy = null;
      if (lateSlotReply(session, err)) {
        rerenderSingleSlot(slot.slot);
        return;
      }
      if (requestSetupUnlock(err)) {
        ui.feedback = { state: "warn", message: `Unlock Brain settings above to remove ${slot.label}.` };
      } else {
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
    ui.saveForm = { submit, cancel: null };

    if (canCancel) {
      const cancel = element("button", "btn-ghost", "Cancel");
      ui.saveForm.cancel = cancel;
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

  function buildAccountBadge(account) {
    if (!account || !account.username) return null;
    const wrap = element("div", "slot-account");
    const avatar = element("div", "slot-account-avatar");
    const safeAvatar = safeExternalUrl(account.avatar_url);
    if (safeAvatar && safeAvatar.href.startsWith("https://")) {
      const img = element("img", "");
      img.src = safeAvatar.href;
      img.alt = "";
      img.loading = "lazy";
      img.referrerPolicy = "no-referrer";
      img.addEventListener("error", () => {
        avatar.replaceChildren(document.createTextNode(account.username.slice(0, 1).toUpperCase()));
      });
      avatar.append(img);
    } else {
      avatar.textContent = account.username.slice(0, 1).toUpperCase();
    }

    const copy = element("div", "slot-account-copy");
    const head = element("div", "slot-account-head");
    head.append(element("span", "slot-account-name", account.name || `@${account.username}`));
    if (account.vip === true) head.append(element("span", "slot-account-badge", "VIP"));
    if (account.private === true) head.append(element("span", "slot-account-badge", "Private"));
    copy.append(head);

    const metaParts = [];
    if (account.name) metaParts.push(`@${account.username}`);
    if (account.joined_at) {
      const yr = String(account.joined_at).slice(0, 4);
      if (/^\d{4}$/.test(yr)) metaParts.push(`Member since ${yr}`);
    }
    if (metaParts.length === 0) metaParts.push("Signed in with Trakt");
    copy.append(element("span", "slot-account-meta", metaParts.join(" · ")));

    wrap.append(avatar, copy);
    return wrap;
  }

  function populateSlotCard(card, slot, { isPrimary }) {
    const ui = getSlotUi(slot.slot);
    const meta = SLOT_META[slot.slot] || {};
    const isOauth = slot.auth_mode === "oauth_device";
    const isTrakt = slot.slot === "trakt";
    const traktSignedIn = isTrakt && (slot.signed_in === true || Boolean(slot.account?.username));
    const traktClientOnly = isTrakt && slot.configured && !traktSignedIn;

    card.dataset.slot = slot.slot;
    card.dataset.primary = String(Boolean(isPrimary));
    card.dataset.configured = String(Boolean(slot.configured));
    card.replaceChildren();

    // Header: Name + quiet sage dot when configured + status pill ONLY for live verification or errors
    const head = element("div", "slot-head");
    const titleCol = element("div", "slot-title-col");
    const nameRow = element("div", "slot-name-row");
    nameRow.append(element("h4", "slot-name", slot.label || slot.slot));
    if (slot.configured) {
      const dot = element("span", "slot-configured-dot");
      dot.setAttribute("aria-label", "Configured");
      nameRow.append(dot);
    } else if (meta.tag) {
      nameRow.append(element("span", "slot-tag", meta.tag));
    }
    titleCol.append(nameRow);
    if (meta.desc) titleCol.append(element("p", "slot-desc", meta.desc));

    head.append(titleCol);
    if (ui.feedback?.state === "error") {
      const pill = element("span", "status-pill", "Error");
      pill.dataset.tone = "error";
      head.append(pill);
    } else if (slot.configured && ui.verified) {
      const pill = element("span", "status-pill", "Verified");
      pill.dataset.tone = "ok";
      head.append(pill);
    }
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
      if (isTrakt && slot.account?.username) {
        const acctNode = buildAccountBadge(slot.account);
        if (acctNode) card.append(acctNode);
      } else if (traktSignedIn) {
        card.append(element("p", "slot-account-note", "Signed in with Trakt · Tap Test to load account details."));
      } else if (traktClientOnly) {
        card.append(element("p", "slot-account-note", "Client ID saved · Sign in to link your Trakt account."));
      }

      const actions = element("div", "action-row");

      if (traktClientOnly) {
        const signInBtn = element("button", "btn-primary btn-compact", "Sign in with Trakt");
        signInBtn.type = "button";
        signInBtn.disabled = Boolean(ui.busy);
        signInBtn.addEventListener("click", () => {
          haptic();
          ui.editing = true;
          ui.manualMode = false;
          ui.confirmRemove = false;
          ui.feedback = null;
          if (slot.app_credentials_configured === false) ui.traktCustomApp = true;
          rerenderSingleSlot(slot.slot);
        });
        actions.append(signInBtn);
      }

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

      const replaceBtn = element("button", "btn-ghost btn-compact", isOauth ? (traktSignedIn ? "Reconnect" : "Replace") : "Replace");
      replaceBtn.type = "button";
      replaceBtn.disabled = Boolean(ui.busy);
      replaceBtn.addEventListener("click", () => {
        haptic(6);
        ui.editing = true;
        ui.manualMode = traktClientOnly;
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
        removeBtn.textContent = traktSignedIn ? "Sign out" : "Remove";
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
        confirmBar.append(element(
          "span",
          "confirm-text",
          traktSignedIn
            ? "Sign out of Trakt? Your Client ID stays saved for catalog feeds."
            : `Remove ${slot.label} credentials?`,
        ));
        const confirmActions = element("div", "confirm-actions");
        const keepBtn = element("button", "btn-ghost btn-compact", "Keep");
        keepBtn.type = "button";
        keepBtn.addEventListener("click", () => {
          haptic(6);
          ui.confirmRemove = false;
          rerenderSingleSlot(slot.slot);
        });
        const yesBtn = element(
          "button",
          "btn-ghost danger btn-compact",
          traktSignedIn ? "Confirm sign out" : "Confirm remove",
        );
        yesBtn.type = "button";
        yesBtn.addEventListener("click", () => {
          haptic(12);
          clearSlotSecret(slot, { sessionOnly: traktSignedIn });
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

      if (!ui.manualMode) {
        const oauthForm = element("form", "secret-form");
        oauthForm.noValidate = true;
        const traktNeedsAppCreds = isTrakt && slot.app_credentials_configured === false;
        const showTraktCreds = isTrakt && (ui.traktCustomApp || traktNeedsAppCreds);
        if (showTraktCreds) {
          const idGroup = element("div", "secret-field-group");
          const idLabelText = traktNeedsAppCreds
            ? (slot.configured ? "Trakt Client ID (saved — leave blank to keep)" : "Trakt Client ID")
            : "Trakt Client ID (optional)";
          const idLabel = element("label", "field-label", idLabelText);
          idLabel.htmlFor = "trakt-client-id";
          clientIdInput = element("input", "secret-input");
          clientIdInput.id = "trakt-client-id";
          clientIdInput.type = "text";
          clientIdInput.autocomplete = "off";
          clientIdInput.spellcheck = false;
          clientIdInput.placeholder = "Paste Trakt Client ID";
          idGroup.append(idLabel, clientIdInput);

          const secGroup = element("div", "secret-field-group");
          const secLabel = element("label", "field-label", traktNeedsAppCreds ? "Trakt Client Secret" : "Trakt Client Secret (optional)");
          secLabel.htmlFor = "trakt-client-secret";
          clientSecretInput = element("input", "secret-input");
          clientSecretInput.id = "trakt-client-secret";
          clientSecretInput.type = "password";
          clientSecretInput.autocomplete = "off";
          clientSecretInput.spellcheck = false;
          clientSecretInput.placeholder = "Paste Trakt Client Secret";
          secGroup.append(secLabel, clientSecretInput);

          oauthForm.append(idGroup, secGroup);
        }

        const actions = element("div", "action-row");
        const startBtn = element("button", "btn-primary");
        startBtn.type = "submit";
        startBtn.disabled = Boolean(ui.busy);
        if (ui.busy === "starting") {
          startBtn.setAttribute("aria-busy", "true");
          startBtn.append(element("span", "spinner"), element("span", "", "Starting…"));
        } else {
          startBtn.textContent = `Sign in with ${slot.label}`;
        }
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
        oauthForm.append(actions);
        oauthForm.addEventListener("submit", (event) => {
          event.preventDefault();
          haptic();
          const extra = {};
          if (clientIdInput && clientIdInput.value.trim()) extra.client_id = clientIdInput.value.trim();
          if (clientSecretInput && clientSecretInput.value.trim()) {
            extra.client_secret = clientSecretInput.value.trim();
            clientSecretInput.value = "";
          }
          startOAuthFlow(slot, extra);
        });
        card.append(oauthForm);

        if (isTrakt && slot.app_credentials_configured !== false) {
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

        const manualToggle = element(
          "button",
          "subtle-toggle",
          isTrakt ? "Or use a Trakt Client ID only" : "Or paste API token manually",
        );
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

  /**
   * First-run readiness, in the order a new viewer works through it:
   * 1. Catalog (a TMDb key), 2. Playback (a debrid provider or a working
   * stream addon), 3. TV (a Velvet TV online on this brain).
   */
  function readinessSteps(status, deviceList = [], usableAddons = 0) {
    const { hasCatalog, hasDebrid } = computeEssentials(status);
    // Older Brains only report the addon list. New ones distinguish playable
    // links from subtitle-only and hash-only sources, even with setup locked.
    const addonPlayback = status?.playback_addon_configured ?? (usableAddons > 0);
    return [
      { step: "catalog", label: "Catalog", done: hasCatalog },
      { step: "playback", label: "Playback", done: hasDebrid || addonPlayback },
      { step: "tv", label: "TV", done: deviceList.some((d) => d && d.online === true) },
    ];
  }

  function renderReadiness() {
    const strip = $("setup-readiness");
    if (!strip || !setupStatus) return;
    const steps = readinessSteps(setupStatus, [...devices.values()], usableAddonCount());
    const next = steps.find((s) => !s.done);
    for (const step of steps) {
      const node = strip.querySelector(`[data-step="${step.step}"]`);
      if (!node) continue;
      const done = String(step.done);
      if (node.dataset.done !== done) node.dataset.done = done;
      const current = String(next === step);
      if (node.dataset.current !== current) node.dataset.current = current;
      const num = node.querySelector(".ready-num");
      if (num) setText(num, step.done ? "✓" : String(steps.indexOf(step) + 1));
      const state = node.querySelector(".ready-state");
      if (state) setText(state, step.done ? ", done" : next === step ? ", next" : ", not done");
    }
  }

  function renderSetupProgress() {
    const panel = $("setup-progress");
    if (!setupStatus || setupUnsupported) {
      panel.hidden = true;
      return;
    }
    panel.hidden = false;
    const steps = readinessSteps(setupStatus, [...devices.values()], usableAddonCount());
    const next = steps.find((step) => !step.done);
    const streamReady = steps[0].done && steps[1].done && setupStatus.needs_setup !== true;
    const allReady = streamReady && !next;
    panel.dataset.ready = String(allReady);

    const copy = {
      catalog: ["Step 1 · Add a catalog key", "TMDb brings posters, synopses and search. Add a key below."],
      playback: ["Step 2 · Connect playback", "Add Real-Debrid or another debrid service, a local folder, a media server, or a stream addon."],
      tv: ["Step 3 · Open Velvet on a TV", "Open Velvet on your TV. It finds this brain on its own and appears here."],
    };
    const [title, detail] = allReady
      ? [setupStatus.brain_name || "Velvet Brain", setupToken && setupStatus.setup_token_required && setupSessionUnlocked()
          ? "Brain settings unlocked for this session."
          : "Catalog, playback, and TV are connected."]
      : next
        ? copy[next.step]
        : ["Finish setup", "Check the providers below."];
    setText($("setup-progress-title"), title);
    setText($("setup-progress-detail"), detail);

    const pill = $("setup-progress-pill");
    if (setupStatus.needs_setup === true) {
      const pillInfo = formatStatusPill("needs_setup", false);
      pill.hidden = false;
      pill.dataset.tone = pillInfo.tone;
      setText(pill, pillInfo.label);
    } else {
      // Never stack a green "Ready" pill beside finished steps or Brain name.
      pill.hidden = true;
    }

    renderReadiness();

    updateTokenGate();
  }

  function needsProviderPack(status) {
    return !status?.playback_addon_configured &&
      (status?.scraper_plugin_installed === false || status?.debrid_plugin_installed === false);
  }

  function renderSetupTab() {
    const groups = $("setup-groups");
    $("setup-provider-pack").hidden = !needsProviderPack(setupStatus);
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
    // Local libraries, media servers and plugins also keep persistent nodes (#106, #102).
    fragments.push(...ensureSourceSections());
    populateSourceSections();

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

  async function loadSetupStatus({ silent = false, afterAddonSave = false } = {}) {
    const reqId = ++setupStatusReqId;
    const tokenAtStart = setupToken;
    if (!silent && !setupStatus) {
      $("setup-loading").hidden = false;
      renderInlineAlert($("setup-error"), null);
    }
    // Viewer-initiated loads (open, tab switch, unlock) refresh stream sources & Brain sections alongside.
    if (!silent && setupSheet.open) {
      loadAddons();
      loadSourceSections();
    }

    try {
      const data = await apiJson("/api/v1/setup/status", { timeoutMs: 12000 });
      if (reqId !== setupStatusReqId) return;
      setupUnsupported = false;
      setupParentalLocked = null;
      const tokenDied = Boolean(tokenAtStart) && setupToken === tokenAtStart
        && data.setup_token_required && data.setup_unlocked === false;
      // Completing first-run setup revokes its links. Refresh the public
      // status before asking for a protected addon list with that token.
      if (setupStatus?.needs_setup === true && data.needs_setup === false
          && data.setup_token_required && data.setup_unlocked === false && setupToken === tokenAtStart) {
        setSetupToken(null);
        setupTokenPromptReason = null;
        addonsReqId++;
        addonsData = null;
      } else if (afterAddonSave) {
        loadAddons();
      }
      if (tokenDied) {
        setSetupToken(null);
        endSetupSession();
      }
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
      if (typeof data?.require_auth === "boolean") {
        noteAuthRequirement(data.require_auth);
      }
      if (setupSheet.open) {
        // Avoid replacing DOM if user is actively typing inside a password field.
        const activeEl = document.activeElement;
        const activeInSetup = Boolean(
          activeEl
          && (activeEl.tagName === "INPUT" || (typeof HTMLInputElement !== "undefined" && activeEl instanceof HTMLInputElement))
          && $("setup-groups").contains?.(activeEl),
        );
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
      if (isParentalPinRequiredError(err)) {
        setupParentalLocked = err;
        setupStatus = null;
        renderInlineAlert($("setup-error"), null);
        updateSetupCue();
        updateTokenGate();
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

  /**
   * Stremio's "Install" button hands out `stremio://host/path/manifest.json`,
   * which is the same addon served over HTTPS. Rewrite only the scheme (the
   * brain accepts both and keeps the link secret either way); anything else is
   * returned trimmed and untouched for the brain's own validation, which still
   * refuses private hosts and non-https links.
   */
  function normalizeAddonUrl(raw) {
    const text = typeof raw === "string" ? raw.trim() : "";
    const match = /^stremio:\/\/(?=[^/\s])/i.exec(text);
    return match ? `https://${text.slice(match[0].length)}` : text;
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

  // Resolution is a link check. Only the player knows if a frame was decoded.
  // Restrict the result to known codes and an age, never upstream text.
  const addonPlayAdvice = new Map([
    ["RESOLVED", "Video link resolved"],
    ["ADDON_ACCOUNT", "Check the provider account in the addon."],
    ["ADDON_BASE_URL_MISMATCH", "Use the address in AIOStreams’ BASE_URL when adding the addon."],
    ["ADDON_NOT_READY", "Give the addon time to prepare this video."],
    ["ADDON_P2P_REFUSED", "Pick a Usenet or debrid source."],
    ["ADDON_PLAYBACK_BUSY", "Wait for the other stream to start."],
    ["ADDON_PLAYBACK_FAILED", "Try another source."],
    ["ADDON_RATE_LIMITED", "Wait a few minutes before retrying."],
    ["ADDON_RETRY_PAUSED", "Wait a few minutes before retrying."],
    ["ADDON_SOURCE_GONE", "Pick another source."],
    ["ADDON_STREAM_UNSUPPORTED", "Choose a video that supports seeking."],
    ["PLAYBACK_EXPIRED", "Search again for a fresh link."],
  ]);

  function latestAddonLink(plays) {
    const latest = Array.isArray(plays) ? plays[0] : null;
    const advice = addonPlayAdvice.get(latest?.code);
    const age = latest?.age_secs;
    if (!advice || !Number.isInteger(age) || age < 0 || age >= 3600) return null;
    const when = age < 60 ? "just now" : `${Math.floor(age / 60)}m ago`;
    return latest.code === "RESOLVED"
      ? `${advice} ${when}`
      : `${latest.code} · ${when}. ${advice}`;
  }

  // Where a catalog's shelf shows up in Browse, by the name of its tab there.
  const ADDON_CATALOG_SECTIONS = { movies: "Movies", tv: "Series", anime: "Anime" };

  /** Display-safe `[{ key, name, section, enabled }]`; anything malformed is dropped. */
  function toAddonCatalogs(raw) {
    const seen = new Set();
    return (Array.isArray(raw) ? raw : []).map((c) => {
      const key = cleanText(c?.key);
      const section = cleanText(c?.section);
      if (!key || !/^[\w.-]{1,64}:[\w.:-]{1,64}$/.test(key) || seen.has(key)) return null;
      if (!Object.hasOwn(ADDON_CATALOG_SECTIONS, section)) return null;
      seen.add(key);
      return { key, name: cleanText(c.name) || key, section, enabled: c.enabled === true };
    }).filter(Boolean);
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
      playback_links: raw.playback_links === true,
      latest_link: latestAddonLink(raw.recent_plays),
      status: (cleanText(raw.status) || "unchecked").toLowerCase(),
      problem: cleanText(raw.problem),
      catalogs: toAddonCatalogs(raw.catalogs),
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

  function usableAddonCount() {
    return (addonsData?.addons || []).filter(addonIsUsable).length;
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
      state = {
        busy: null, confirmRemove: false, feedback: null, focusAction: null,
        // Catalog picks: unfolded, the rows a folded list shows, the save under way, why one failed,
        // and how often a check has said which catalogs there are.
        catalogsOpen: false, catalogPeek: null, catalogSave: null, catalogError: null, catalogChecks: 0,
      };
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
    for (const [count, label] of [
      [res.sample_nzb_only, "NZB only"],
      [res.sample_base_url_mismatch, "on a different host"],
      [res.sample_login, "with a login"],
      [res.sample_no_size, "without a size"],
      [res.sample_unreachable, "unreachable"],
    ]) {
      if (Number.isInteger(count) && count > 0) parts.push(`${count} ${label}`);
    }
    const warning = cleanText(res.warning);
    const line = `Sample search: ${parts.join(" · ")}`;
    return warning ? `${line}. ${warning}` : line;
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
        : "That link isn’t a Stremio addon Velvet can use.",
      INVALID_AIOMANAGER: "Enter a valid https:// AIOManager URL and API key.",
      AIOMANAGER_KEY_REJECTED: "AIOManager rejected that API key.",
      AIOMANAGER_UNREACHABLE: "Couldn’t reach that AIOManager server.",
      AIOMANAGER_INVALID_RESPONSE: "That server didn’t return an AIOManager addon list.",
      ADDON_IMPORT_EXPIRED: "That preview expired. Fetch your addons again.",
      IMPORT_IN_PROGRESS: "An import from this preview is already running.",
      RATE_LIMITED: "Too many addon checks. Wait a minute, then try again.",
      ADDON_EXISTS: "Another addon was just added with that name. Try again.",
    };
    return {
      state: "error",
      message: err?.detail || fallbacks[err?.code] || fallback,
      hint: err?.hint || null,
    };
  }

  /** Viewer-initiated actions that hit a 401 reveal the token gate, scroll it into view, and focus it. */
  function requestSetupUnlock(err) {
    if (err?.staleSetupToken) return true;
    if (!handleSetupAuthFailure(err)) return false;
    if (activeSetupTab === "prefs") {
      setActiveSetupTab("setup", { load: false, focus: false });
    }
    scrollSetupGateIntoView();
    toast("Unlock Brain settings with a setup token first");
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

  function clearAioImportInputs() {
    if (!addonDom?.aio) return;
    addonDom.aio.url.value = "";
    addonDom.aio.key.value = "";
    addonDom.aio.url.removeAttribute("aria-invalid");
    addonDom.aio.key.removeAttribute("aria-invalid");
  }

  function resetAioImport() {
    aioImport.gen += 1;
    aioImport.open = false;
    aioImport.step = "form";
    aioImport.busy = null;
    aioImport.feedback = null;
    aioImport.preview = null;
    aioImport.selected = new Set();
    aioImport.results = null;
    clearAioImportInputs();
  }

  function clearAddonFormInputs() {
    if (!addonDom) return;
    addonDom.url.value = "";
    addonDom.name.value = "";
    addonDom.url.removeAttribute("aria-invalid");
    clearAioImportInputs();
  }

  function resetAddonForm() {
    addonForm.gen += 1;
    addonForm.open = false;
    addonForm.busy = null;
    addonForm.feedback = null;
    clearAddonFormInputs();
    resetAioImport();
  }

  async function loadAddons() {
    const reqId = ++addonsReqId;
    const revision = addonsRevision;
    try {
      const data = await apiJson("/api/v1/setup/addons", { timeoutMs: 12000 });
      if (reqId !== addonsReqId) return;
      if ([...addonUiState.values()].some((ui) => ui.catalogSave)) {
        // Whether this list has the pick being saved is anyone's guess. Ask again once it is in.
        addonsOutdated = true;
        return;
      }
      if (revision !== addonsRevision) {
        loadAddons();
        return;
      }
      addonsUnsupported = false;
      addonsLocked = null;
      addonsError = null;
      addonsData = readAddonsResponse(data);
      const ids = new Set(addonsData.addons.map((a) => a.id));
      for (const id of [...addonUiState.keys()]) {
        if (!ids.has(id)) addonUiState.delete(id);
      }
      // A working stream addon completes step 2 (Playback) of the setup strip.
      if (setupStatus) {
        renderSetupProgress();
        updateSetupCue();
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
      } else if (isParentalPinRequiredError(err)) {
        setupParentalLocked = err;
        addonsData = null;
        addonsLocked = err;
        addonsError = null;
        updateTokenGate();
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
    const session = setupSession;
    const revision = addonsRevision;
    const savingAtStart = Boolean(ui.catalogSave);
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
      // Setup was locked or its token expired while the Brain was checking.
      if (session !== setupSession) {
        rerenderAddonCard(addon.id);
        return;
      }
      const valid = res?.valid === true;
      const status = (cleanText(res?.status) || (valid ? "ok" : "invalid")).toLowerCase();
      const problem = cleanText(res?.problem);
      updateAddonLocally(addon.id, { status, problem: valid ? null : problem });
      // An empty list is an answer too: the addon no longer has any catalogs. Only a brain that says
      // nothing about them leaves the picks alone.
      if (valid && Array.isArray(res?.catalogs)) {
        const current = addonsData?.addons.find((a) => a.id === addon.id)?.catalogs || [];
        let catalogs = toAddonCatalogs(res.catalogs);
        ui.catalogChecks++;
        if (ui.catalogSave) {
          ui.catalogSave.confirmed = catalogs;
          for (const key of ui.catalogSave.touched) {
            if (!catalogs.some((c) => c.key === key)) ui.catalogSave.touched.delete(key);
          }
        }
        if (savingAtStart || ui.catalogSave || revision !== addonsRevision) {
          // Read around a pick that was being saved: the pick on screen is the newer one.
          catalogs = catalogs.map((c) => ({ ...c, enabled: current.find((k) => k.key === c.key)?.enabled ?? c.enabled }));
        }
        addonsRevision++;
        if (JSON.stringify(catalogs) !== JSON.stringify(current)) {
          updateAddonLocally(addon.id, { catalogs });
          invalidateBrowseShelves();
        }
      }
      const warning = cleanText(res?.warning);
      const sample = addonSampleLine(res);
      if (valid) {
        if (Number.isInteger(res?.sample_links) && res.sample_links > 0 && !addon.managed_on_host) {
          loadSetupStatus({ silent: true, afterAddonSave: true });
        }
        ui.feedback = warning
          ? { state: "warn", message: `${addon.name} verified`, hint: sample || warning }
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
      loadSetupStatus({ silent: true });
      addonsRevision++;
      if (addonsData) addonsData.addons = addonsData.addons.filter((a) => a.id !== addon.id);
      invalidateBrowseShelves();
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
    const url = normalizeAddonUrl(dom.url.value);
    if (url !== dom.url.value) dom.url.value = url;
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
          ? { state: "warn", message: found, hint: sample || warning }
          : { state: "ok", message: found, hint: sample };
        haptic(12);
      } else {
        invalidUrl = true;
        addonForm.feedback = {
          state: "error",
          message: cleanText(res?.problem) || "That link isn’t a Stremio addon Velvet can use.",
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
    const url = normalizeAddonUrl(dom.url.value);
    if (url !== dom.url.value) dom.url.value = url;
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
      addonsRevision++;
      loadSetupStatus({ silent: true, afterAddonSave: true });
      invalidateBrowseShelves();
      if (gen !== addonForm.gen) return;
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
    const importBtn = element("button", "btn-secondary btn-compact", "Import from AIOManager");
    importBtn.type = "button";
    importBtn.dataset.action = "import-aiomanager";
    addRow.append(addBtn, importBtn);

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
        "Paste the addon’s install link (https://…/manifest.json, or a stremio:// link, which Velvet switches to https:// for you). It stays on your brain and is never shown again.",
      ),
      element(
        "p",
        "slot-desc",
        "For Usenet, choose the AIOStreams service in your addon. Velvet plays video links and uses your debrid provider for torrent results.",
      ),
      buildHostCommandLine("For a private AIOStreams server, run this on your Brain computer and paste the link at the prompt. ", "velvet-brain addon add aiostreams --allow-private-network", ""),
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

    // AIOManager 1-click import panel (persistent DOM so input & focus survive refreshes)
    const aioWrap = element("div", "aio-import-panel");
    aioWrap.hidden = true;

    const aioForm = element("form", "secret-form");
    aioForm.noValidate = true;

    const aioUrlGroup = element("div", "secret-field-group");
    const aioUrlLabel = element("label", "field-label", "AIOManager URL");
    aioUrlLabel.htmlFor = "aiomanager-url";
    const aioUrl = element("input", "secret-input");
    aioUrl.id = "aiomanager-url";
    aioUrl.name = "aiomanager_url";
    aioUrl.type = "url";
    aioUrl.autocomplete = "off";
    aioUrl.setAttribute("autocapitalize", "off");
    aioUrl.setAttribute("autocorrect", "off");
    aioUrl.spellcheck = false;
    aioUrl.inputMode = "url";
    aioUrl.placeholder = "https://aio.example.com";
    aioUrl.addEventListener("input", () => aioUrl.removeAttribute("aria-invalid"));
    aioUrlGroup.append(aioUrlLabel, aioUrl);

    const aioKeyGroup = element("div", "secret-field-group");
    const aioKeyLabel = element("label", "field-label", "Account API key");
    aioKeyLabel.htmlFor = "aiomanager-key";
    const aioKey = element("input", "secret-input");
    aioKey.id = "aiomanager-key";
    aioKey.name = "aiomanager_key";
    aioKey.type = "password";
    aioKey.autocomplete = "off";
    aioKey.setAttribute("autocapitalize", "off");
    aioKey.setAttribute("autocorrect", "off");
    aioKey.spellcheck = false;
    for (const attr of ["data-1p-ignore", "data-lpignore", "data-bwignore"]) aioKey.setAttribute(attr, "true");
    aioKey.setAttribute("data-form-type", "other");
    aioKey.placeholder = "Paste from AIOManager Settings → API Key";
    aioKey.addEventListener("input", () => aioKey.removeAttribute("aria-invalid"));
    aioKeyGroup.append(aioKeyLabel, aioKey);

    const aioHelp = element("div", "addon-help");
    aioHelp.id = "aiomanager-help";
    aioHelp.append(
      element(
        "p",
        "slot-desc",
        "Fetches your stream, subtitle and catalog addons once so you can pick what to import. Your API key is never stored on your Brain.",
      ),
      buildHostCommandLine(
        "For a self-hosted LAN AIOManager, run ",
        "velvet-brain addon import aiomanager --allow-private-network",
        " on your Brain computer.",
      ),
    );

    const aioFormActions = element("div", "action-row");
    const aioFetchBtn = element("button", "btn-primary", "Fetch addons");
    aioFetchBtn.type = "submit";
    const aioCancelBtn = element("button", "btn-ghost", "Cancel");
    aioCancelBtn.type = "button";
    aioFormActions.append(aioFetchBtn, aioCancelBtn);
    aioForm.append(aioUrlGroup, aioKeyGroup, aioHelp, aioFormActions);

    const aioPreviewBox = element("div", "aio-import-panel");
    aioPreviewBox.hidden = true;
    const aioMeta = element("div", "aio-import-meta");
    const aioOrigin = element("p", "slot-desc addon-origin");
    const aioQuota = element("span", "aio-import-quota");
    aioMeta.append(aioOrigin, aioQuota);
    const aioList = element("ul", "aio-import-list");
    const aioOverlap = element("div");
    aioOverlap.hidden = true;
    const aioSkipped = element("details", "setup-optional aio-import-skipped");
    aioSkipped.hidden = true;
    const aioSkippedSummary = element("summary", "setup-optional-summary");
    const aioSkippedList = element("ul", "aio-import-results");
    aioSkipped.append(aioSkippedSummary, aioSkippedList);
    const aioPreviewActions = element("div", "action-row");
    const aioCommitBtn = element("button", "btn-primary", "Import selected");
    aioCommitBtn.type = "button";
    const aioBackBtn = element("button", "btn-secondary", "Back");
    aioBackBtn.type = "button";
    const aioPreviewCancelBtn = element("button", "btn-ghost", "Cancel");
    aioPreviewCancelBtn.type = "button";
    aioPreviewActions.append(aioCommitBtn, aioBackBtn, aioPreviewCancelBtn);
    aioPreviewBox.append(aioMeta, aioList, aioOverlap, aioSkipped, aioPreviewActions);

    const aioResultsBox = element("div", "aio-import-panel");
    aioResultsBox.hidden = true;
    const aioResultsSummary = element("p", "slot-desc");
    const aioResultsList = element("ul", "aio-import-results");
    const aioResultsNote = element("div");
    aioResultsNote.hidden = true;
    const aioResultsActions = element("div", "action-row");
    const aioRetryBtn = element("button", "btn-secondary", "Retry failed");
    aioRetryBtn.type = "button";
    const aioDoneBtn = element("button", "btn-primary", "Done");
    aioDoneBtn.type = "button";
    aioResultsActions.append(aioRetryBtn, aioDoneBtn);
    aioResultsBox.append(aioResultsSummary, aioResultsList, aioResultsNote, aioResultsActions);

    const aioFeedback = element("div");
    aioFeedback.hidden = true;

    aioWrap.append(aioForm, aioPreviewBox, aioResultsBox, aioFeedback);
    card.append(head, addRow, limitNote, form, aioWrap);

    addBtn.addEventListener("click", () => {
      if (addonAtLimit()) return;
      haptic(6);
      resetAioImport();
      addonForm.open = true;
      addonForm.feedback = null;
      updateAddonForm();
      url.focus();
    });
    importBtn.addEventListener("click", () => {
      if (addonAtLimit()) return;
      haptic(6);
      addonForm.open = false;
      addonForm.feedback = null;
      clearAddonFormInputs();
      aioImport.open = true;
      aioImport.step = "form";
      aioImport.feedback = null;
      aioImport.preview = null;
      aioImport.selected = new Set();
      aioImport.results = null;
      updateAddonForm();
      aioUrl.focus();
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
    aioForm.addEventListener("submit", (event) => {
      event.preventDefault();
      haptic();
      fetchAioManagerPreview();
    });
    aioCancelBtn.addEventListener("click", () => {
      haptic(6);
      resetAioImport();
      updateAddonForm();
      importBtn.focus();
    });
    aioBackBtn.addEventListener("click", () => {
      haptic(6);
      aioImport.step = "form";
      aioImport.feedback = null;
      aioImport.preview = null;
      aioImport.selected = new Set();
      updateAddonForm();
      aioUrl.focus();
    });
    aioPreviewCancelBtn.addEventListener("click", () => {
      haptic(6);
      resetAioImport();
      updateAddonForm();
      importBtn.focus();
    });
    aioCommitBtn.addEventListener("click", () => {
      haptic();
      commitAioManagerImport();
    });
    aioRetryBtn.addEventListener("click", () => {
      haptic();
      retryFailedAioManagerImport();
    });
    aioDoneBtn.addEventListener("click", () => {
      haptic(6);
      resetAioImport();
      updateAddonForm();
      importBtn.focus();
    });

    const aio = {
      wrap: aioWrap,
      form: aioForm,
      url: aioUrl,
      key: aioKey,
      fetchBtn: aioFetchBtn,
      cancelBtn: aioCancelBtn,
      previewBox: aioPreviewBox,
      origin: aioOrigin,
      quota: aioQuota,
      list: aioList,
      overlap: aioOverlap,
      skipped: aioSkipped,
      skippedSummary: aioSkippedSummary,
      skippedList: aioSkippedList,
      commitBtn: aioCommitBtn,
      backBtn: aioBackBtn,
      previewCancelBtn: aioPreviewCancelBtn,
      resultsBox: aioResultsBox,
      resultsSummary: aioResultsSummary,
      resultsList: aioResultsList,
      resultsNote: aioResultsNote,
      retryBtn: aioRetryBtn,
      doneBtn: aioDoneBtn,
      feedback: aioFeedback,
      feedbackFor: null,
      listPreviewRef: null,
      overlapVisible: false,
      resultsRef: null,
    };

    return { card, addRow, addBtn, importBtn, limitNote, form, name, url, save, check, cancel, feedback, feedbackFor: null, aio };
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

  function aioSkipReasonText(item) {
    switch (item.skip_reason) {
      case "unsupported_resources":
        return "Metadata only (Velvet uses stream, subtitle and catalog addons)";
      case "already_configured":
        return item.existing_addon_id
          ? `Already in Velvet as “${item.existing_addon_id}”`
          : "Already configured in Velvet";
      case "duplicate_in_source":
        return "Duplicate link in AIOManager";
      case "private_network_required":
        return "LAN or plain http link (import on your Brain host with --allow-private-network)";
      case "invalid_url":
        return "Unsupported or invalid addon link";
      case "disabled":
        return "Disabled in AIOManager";
      default:
        return "Skipped";
    }
  }

  async function fetchAioManagerPreview() {
    const dom = addonDom?.aio;
    if (!dom) return;
    const url = dom.url.value.trim();
    const apiKey = dom.key.value.trim();
    if (!url) {
      aioImport.feedback = { state: "error", message: "Enter your AIOManager URL first." };
      updateAddonForm({ invalidAioUrl: true });
      dom.url.focus();
      return;
    }
    if (!apiKey) {
      aioImport.feedback = { state: "error", message: "Paste your AIOManager API key first." };
      updateAddonForm({ invalidAioKey: true });
      dom.key.focus();
      return;
    }

    const gen = aioImport.gen;
    aioImport.busy = "fetching";
    aioImport.feedback = null;
    updateAddonForm({ invalidAioUrl: false, invalidAioKey: false });

    let invalidUrl = false;
    let invalidKey = false;
    try {
      const res = await apiJson("/api/v1/setup/addons/aiomanager/preview", {
        method: "POST",
        body: { url, api_key: apiKey },
        timeoutMs: 20000,
      });
      if (gen !== aioImport.gen) return;
      // Immediately scrub credentials from the DOM once the Brain has fetched the preview.
      clearAioImportInputs();
      const items = Array.isArray(res?.items) ? res.items : [];
      aioImport.preview = {
        import_id: cleanText(res?.import_id) || "",
        source_origin: cleanText(res?.source_origin) || url,
        total_remote: Number.isInteger(res?.total_remote) ? res.total_remote : items.length,
        truncated: Boolean(res?.truncated),
        remaining_slots: Number.isInteger(res?.remaining_slots) ? res.remaining_slots : 0,
        max_addons: Number.isInteger(res?.max_addons) ? res.max_addons : ADDON_LIMIT_FALLBACK,
        items,
      };
      aioImport.selected = new Set(
        items.filter((item) => item.importable && item.default_selected).map((item) => item.key),
      );
      aioImport.step = "preview";
      aioImport.results = null;
      aioImport.feedback = null;
      haptic(12);
    } catch (err) {
      if (gen !== aioImport.gen) return;
      if (isUnsupportedError(err)) {
        aioImport.feedback = {
          state: "error",
          message: "This Brain doesn’t support AIOManager import yet.",
          hint: "Update velvet-brain on your Brain computer to import from AIOManager.",
        };
      } else if (requestSetupUnlock(err)) {
        clearAioImportInputs();
      } else {
        aioImport.feedback = addonErrorFeedback(err, "Couldn’t fetch addons from AIOManager.");
        if (err.code === "AIOMANAGER_KEY_REJECTED") {
          dom.key.value = "";
          invalidKey = true;
        } else if (err.code === "INVALID_AIOMANAGER") {
          invalidUrl = true;
        }
      }
    }
    aioImport.busy = null;
    updateAddonForm({ invalidAioUrl: invalidUrl, invalidAioKey: invalidKey });
    if (invalidKey) dom.key.focus();
    else if (invalidUrl) dom.url.focus();
    else if (aioImport.step === "preview") dom.commitBtn.focus();
  }

  async function commitAioManagerImport(explicitKeys = null) {
    const dom = addonDom?.aio;
    const preview = aioImport.preview;
    if (!dom || !preview) return;
    const keys = explicitKeys ? [...explicitKeys] : [...aioImport.selected];
    if (!keys.length) {
      aioImport.feedback = { state: "error", message: "Select at least one addon to import." };
      updateAddonForm();
      return;
    }

    const gen = aioImport.gen;
    aioImport.busy = "importing";
    aioImport.feedback = null;
    updateAddonForm();

    try {
      const res = await apiJson("/api/v1/setup/addons/aiomanager/import", {
        method: "POST",
        body: { import_id: preview.import_id, keys, validate: true, persist: true },
        timeoutMs: 40000,
      });
      addonsRevision++;
      invalidateBrowseShelves();
      if (gen !== aioImport.gen) return;
      const results = Array.isArray(res?.results) ? res.results : [];
      if (Array.isArray(res?.addons) && addonsData) {
        addonsData.addons = res.addons.map(toAddonInfo).filter(Boolean);
      }
      for (const r of results) {
        if (r.outcome === "imported" || r.outcome === "already_added") {
          aioImport.selected.delete(r.key);
        }
      }
      aioImport.results = {
        imported_count: Number.isInteger(res?.imported_count) ? res.imported_count : 0,
        skipped_count: Number.isInteger(res?.skipped_count) ? res.skipped_count : 0,
        failed_count: Number.isInteger(res?.failed_count) ? res.failed_count : 0,
        persisted: res?.persisted !== false,
        results,
      };
      aioImport.step = "results";
      aioImport.busy = null;
      if (aioImport.results.imported_count > 0) {
        loadSetupStatus({ silent: true, afterAddonSave: true });
        haptic(14);
        toast(
          aioImport.results.failed_count > 0
            ? `Imported ${plural(aioImport.results.imported_count, "addon")}; ${aioImport.results.failed_count} failed`
            : `Imported ${plural(aioImport.results.imported_count, "addon")}`,
        );
      } else {
        haptic(12);
        loadAddons();
      }
      renderAddonSection();
      dom.doneBtn.focus();
      return;
    } catch (err) {
      if (gen !== aioImport.gen) return;
      aioImport.busy = null;
      if (!requestSetupUnlock(err)) {
        if (err.code === "ADDON_IMPORT_EXPIRED") {
          aioImport.step = "form";
          aioImport.preview = null;
          aioImport.selected = new Set();
        }
        aioImport.feedback = addonErrorFeedback(err, "Couldn’t import those addons.");
        if (err.code === "ADDON_LIMIT") loadAddons();
      }
    }
    updateAddonForm();
  }

  function retryFailedAioManagerImport() {
    const failedKeys = (aioImport.results?.results || [])
      .filter((r) => r.outcome === "validation_failed")
      .map((r) => r.key);
    if (!failedKeys.length) return;
    commitAioManagerImport(failedKeys);
  }

  function renderAioImportPanel({ invalidAioUrl = null, invalidAioKey = null } = {}) {
    const dom = addonDom?.aio;
    if (!dom) return;
    const open = aioImport.open;
    const busy = aioImport.busy;
    dom.wrap.hidden = !open;
    if (!open) return;

    dom.form.hidden = aioImport.step !== "form";
    dom.previewBox.hidden = aioImport.step !== "preview";
    dom.resultsBox.hidden = aioImport.step !== "results";

    dom.fetchBtn.disabled = Boolean(busy);
    dom.cancelBtn.disabled = Boolean(busy);
    setBusyLabel(dom.fetchBtn, busy === "fetching", "Fetching…", "Fetch addons");
    if (invalidAioUrl === true) dom.url.setAttribute("aria-invalid", "true");
    else if (invalidAioUrl === false) dom.url.removeAttribute("aria-invalid");
    if (invalidAioKey === true) dom.key.setAttribute("aria-invalid", "true");
    else if (invalidAioKey === false) dom.key.removeAttribute("aria-invalid");

    if (aioImport.step === "preview" && aioImport.preview) {
      const p = aioImport.preview;
      const importable = p.items.filter((i) => i.importable);
      const skipped = p.items.filter((i) => !i.importable);
      const selectedCount = aioImport.selected.size;
      const overLimit = selectedCount > p.remaining_slots;
      setText(dom.origin, p.source_origin);
      setText(
        dom.quota,
        `${selectedCount} selected · ${p.remaining_slots} of ${p.max_addons} slots free${p.truncated ? ` (showing first ${p.items.length} of ${p.total_remote})` : ""}`,
      );

      if (dom.listPreviewRef !== p) {
        dom.listPreviewRef = p;
        dom.list.replaceChildren();
        if (!importable.length) {
          dom.list.append(
            element("li", "slot-desc", "No new stream, subtitle, or catalog addons found."),
          );
        } else {
          for (const item of importable) {
            const checked = aioImport.selected.has(item.key);
            const li = element("li", "aio-import-row");
            li.dataset.selected = String(checked);
            li.dataset.key = String(item.key);
            const label = element("label", "aio-import-row-label");
            const cb = element("input", "source-checkbox");
            cb.type = "checkbox";
            cb.checked = checked;
            cb.disabled = Boolean(busy);
            cb.addEventListener("change", () => {
              if (cb.checked) aioImport.selected.add(item.key);
              else aioImport.selected.delete(item.key);
              li.dataset.selected = String(cb.checked);
              renderAioImportPanel();
            });
            const body = element("div", "aio-import-row-body");
            const head = element("div", "aio-import-row-head");
            head.append(element("span", "slot-name addon-name", item.name));
            if (item.has_streams) head.append(element("span", "slot-tag", "Streams"));
            if (item.has_subtitles) head.append(element("span", "slot-tag", "Subtitles"));
            if (item.has_catalogs) head.append(element("span", "slot-tag", "Catalogs"));
            if (!item.enabled) head.append(element("span", "slot-tag", "Disabled"));
            body.append(head);
            if (item.origin) body.append(element("span", "slot-desc addon-origin", item.origin));
            if (item.has_catalogs && !item.has_streams && !item.has_subtitles) {
              body.append(element("span", "aio-import-note", "Adds shelves to Browse only. Unselected by default."));
            }
            if (item.similar_existing_id) {
              body.append(
                element(
                  "span",
                  "aio-import-note",
                  `Same host as “${item.similar_existing_id}” (kept separate; unselected by default).`,
                ),
              );
            }
            if (item.overlaps_plugin) {
              body.append(
                element(
                  "span",
                  "aio-import-note",
                  `Also covered by Velvet’s ${item.overlaps_plugin} plugin — keeping both runs both searches.`,
                ),
              );
            }
            label.append(cb, body);
            li.append(label);
            dom.list.append(li);
          }
        }

        if (skipped.length) {
          dom.skipped.hidden = false;
          setText(dom.skippedSummary, `Skipped (${skipped.length})`);
          dom.skippedList.replaceChildren();
          for (const item of skipped) {
            const row = element("li", "aio-import-result-row");
            const head = element("div", "aio-import-result-head");
            head.append(element("span", "slot-name addon-name", item.name));
            if (item.origin) head.append(element("span", "slot-desc addon-origin", item.origin));
            row.append(head, element("span", "aio-import-note", aioSkipReasonText(item)));
            dom.skippedList.append(row);
          }
        } else {
          dom.skipped.hidden = true;
        }
      } else {
        for (const cb of dom.list.querySelectorAll('input[type="checkbox"]')) {
          cb.disabled = Boolean(busy);
        }
      }

      const selectedStream = importable.some((i) => aioImport.selected.has(i.key) && i.has_streams);
      const showOverlapCallout = Boolean(
        selectedStream && addonsData?.builtin_scrapers && setupStatus?.scraper_plugin_installed !== false,
      );
      if (showOverlapCallout !== dom.overlapVisible) {
        dom.overlapVisible = showOverlapCallout;
        if (showOverlapCallout) {
          const note = buildFeedbackNode(
            {
              state: "warn",
              message: "Velvet’s scraper plugins are also enabled.",
              hint: "To scrape only your imported addons, run velvet-brain config set scrapers.builtin false on your Brain host and restart.",
            },
            "aiooverlap",
          );
          dom.overlap.hidden = false;
          dom.overlap.replaceChildren(note);
        } else {
          dom.overlap.hidden = true;
          dom.overlap.replaceChildren();
        }
      }

      dom.commitBtn.disabled = Boolean(busy) || selectedCount === 0 || overLimit;
      dom.backBtn.disabled = Boolean(busy);
      dom.previewCancelBtn.disabled = Boolean(busy);
      setBusyLabel(
        dom.commitBtn,
        busy === "importing",
        "Importing…",
        selectedCount > 0 ? `Import selected (${selectedCount})` : "Import selected",
      );
    }

    if (aioImport.step === "results" && aioImport.results) {
      const r = aioImport.results;
      if (dom.resultsRef !== r) {
        dom.resultsRef = r;
        const parts = [];
        if (r.imported_count > 0) parts.push(`${plural(r.imported_count, "addon")} imported`);
        if (r.skipped_count > 0) parts.push(`${r.skipped_count} already configured`);
        if (r.failed_count > 0) parts.push(`${r.failed_count} failed`);
        setText(dom.resultsSummary, parts.join(" · ") || "No changes made.");

        dom.resultsList.replaceChildren();
        for (const item of r.results) {
          const li = element("li", "aio-import-result-row");
          const head = element("div", "aio-import-result-head");
          head.append(element("span", "slot-name addon-name", item.name));
          const pill = element(
            "span",
            "status-pill",
            item.outcome === "imported"
              ? "Imported"
              : item.outcome === "already_added"
                ? "Already added"
                : "Failed",
          );
          pill.dataset.tone = item.outcome === "imported" ? "ok" : item.outcome === "already_added" ? "muted" : "error";
          head.append(pill);
          li.append(head);
          if (item.problem) li.append(element("p", "field-error", item.problem));
          if (item.warning) li.append(element("span", "aio-import-note", item.warning));
          dom.resultsList.append(li);
        }

        const importedWithoutPlayback = r.imported_count > 0
          && !setupStatus?.playback_addon_configured
          && !setupStatus?.slots?.some((s) => s.role === "debrid" && s.configured)
          && !r.results.some((item) => item.addon?.playback_links);
        if (importedWithoutPlayback) {
          const note = buildFeedbackNode(
            {
              state: "info",
              message: "Using an addon for direct playback without a Velvet debrid provider?",
              hint: "Click Verify on its card below (runs one test search) so Velvet detects its video links.",
            },
            "aioreadiness",
          );
          dom.resultsNote.hidden = false;
          dom.resultsNote.replaceChildren(note);
        } else {
          dom.resultsNote.hidden = true;
          dom.resultsNote.replaceChildren();
        }
      }

      const hasRetryable = r.results.some((item) => item.outcome === "validation_failed");
      dom.retryBtn.hidden = !hasRetryable;
      dom.retryBtn.disabled = Boolean(busy);
      dom.doneBtn.disabled = Boolean(busy);
    }

    if (dom.feedbackFor !== aioImport.feedback) {
      const next = buildFeedbackNode(aioImport.feedback, "aioimport");
      dom.feedback.hidden = !next;
      if (next) dom.feedback.replaceChildren(next);
      else dom.feedback.replaceChildren();
      dom.feedbackFor = aioImport.feedback;
    }
  }

  /** Update the add form in place; it is never rebuilt, so typing and focus survive. */
  function updateAddonForm({ invalidUrl = null, invalidAioUrl = null, invalidAioKey = null } = {}) {
    const dom = addonDom;
    if (!dom) return;
    const atLimit = addonAtLimit();
    const busy = addonForm.busy;

    dom.addRow.hidden = addonForm.open || aioImport.open;
    dom.addBtn.disabled = atLimit;
    if (dom.importBtn) dom.importBtn.disabled = atLimit;
    dom.form.hidden = !addonForm.open;
    dom.limitNote.hidden = !atLimit || aioImport.open;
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

    renderAioImportPanel({ invalidAioUrl, invalidAioKey });
  }

  function populateBuiltinCard(card) {
    const on = addonsData.builtin_scrapers;
    const absent = setupStatus?.scraper_plugin_installed === false;
    card.dataset.configured = String(on && !absent);

    const head = element("div", "slot-head");
    const titleCol = element("div", "slot-title-col");
    titleCol.append(
      element("h4", "slot-name", "Scraper plugins"),
    );
    const pill = element("span", "status-pill", absent ? "None installed" : on ? "On" : "Off");
    pill.dataset.tone = on && !absent ? "ok" : "muted";
    head.append(titleCol, pill);
    if (absent) {
      card.replaceChildren(head);
      return;
    }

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
    const pinLocked = isParentalPinRequiredError(addonsLocked);
    const unlock = element("button", "btn-secondary btn-compact", pinLocked ? "Unlock with Guardian PIN" : "Unlock");
    unlock.type = "button";
    unlock.addEventListener("click", () => {
      haptic(6);
      if (pinLocked) unlockSetupWithParentalPin(addonsLocked);
      else if (addonsLocked) requestSetupUnlock(addonsLocked);
    });
    const row = element("div", "action-row");
    row.append(unlock);
    card.replaceChildren(
      element("p", "slot-desc", pinLocked
        ? "Stream sources need the Guardian PIN to view or change."
        : "Stream sources need a setup token to view or change."),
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
    // Ticking a catalog leaves it alone too: only the pick below changes.
    const listed = addon.catalogs.map((c) => [c.key, c.name, c.section]);
    const signature = JSON.stringify([{ ...addon, catalogs: listed }, ui.busy, ui.confirmRemove, ui.feedback]);
    if (addonCardSignatures.get(card) === signature) {
      syncAddonCatalogs(card, addon);
      return;
    }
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

    if (addon.catalogs.length) {
      card.append(buildAddonCatalogs(card, addon));
      syncAddonCatalogs(card, addon);
    } else {
      addonCatalogDom.delete(card);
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

  // A longer list folds to the catalogs that are on, so one addon never fills the screen.
  const ADDON_CATALOGS_FOLDED = 6;

  /** What a folded list shows: the first catalogs that are on, or a few to start from. */
  function foldedCatalogs(catalogs) {
    const on = catalogs.filter((c) => c.enabled);
    return new Set((on.length ? on.slice(0, ADDON_CATALOGS_FOLDED) : catalogs.slice(0, 3)).map((c) => c.key));
  }

  /** The catalog checkboxes of a card, grouped like Browse. syncAddonCatalogs() fills in their state. */
  function buildAddonCatalogs(card, addon) {
    const ui = getAddonUi(addon.id);
    const keys = new Set(addon.catalogs.map((c) => c.key));
    if (ui.catalogPeek && ![...ui.catalogPeek].every((key) => keys.has(key))) ui.catalogPeek = null;

    const node = element("fieldset", "addon-catalogs");
    const legend = element("legend", "addon-catalogs-legend");
    const count = element("span", "addon-catalogs-count");
    legend.append(element("span", "", "Catalogs on Lists"), count);
    const error = element("div", "addon-catalogs-error");
    node.append(legend, error);

    const rows = new Map();
    const groups = [];
    for (const [section, label] of Object.entries(ADDON_CATALOG_SECTIONS)) {
      const catalogs = addon.catalogs.filter((c) => c.section === section);
      if (!catalogs.length) continue;
      const group = element("div", "addon-catalogs-group");
      const heading = element("h5", "addon-catalogs-heading", label);
      heading.id = `addon-${addon.id}-${section}`;
      group.setAttribute("role", "group");
      group.setAttribute("aria-labelledby", heading.id);
      group.append(heading);
      for (const catalog of catalogs) {
        const row = element("label", "profile-library-item");
        const box = element("input", "source-checkbox");
        box.type = "checkbox";
        box.dataset.action = `catalog:${catalog.key}`;
        box.addEventListener("change", () => {
          haptic(6);
          setAddonCatalog(addon.id, catalog.key, box.checked);
        });
        const name = element("span", "addon-catalog-name", catalog.name);
        name.title = catalog.name;
        const saving = element("span", "spinner addon-catalog-saving");
        saving.setAttribute("aria-hidden", "true");
        row.append(box, name, saving);
        group.append(row);
        rows.set(catalog.key, { row, box });
      }
      groups.push({ group, keys: catalogs.map((c) => c.key) });
      node.append(group);
    }

    let toggle = null;
    if (addon.catalogs.length > ADDON_CATALOGS_FOLDED) {
      toggle = element("button", "subtle-toggle addon-catalogs-toggle");
      toggle.type = "button";
      toggle.dataset.action = "catalogs-toggle";
      toggle.addEventListener("click", () => {
        haptic(6);
        const state = getAddonUi(addon.id);
        state.catalogsOpen = !state.catalogsOpen;
        // Folding again shows what is on by now.
        state.catalogPeek = null;
        rerenderAddonCard(addon.id);
        if (!state.catalogsOpen) toggle.scrollIntoView?.({ block: "nearest" });
      });
      node.append(toggle);
    }
    addonCatalogDom.set(card, { node, count, error, errorFor: null, rows, groups, toggle });
    return node;
  }

  /** Bring the checkboxes in line with the pick, in place: no row is rebuilt or loses focus. */
  function syncAddonCatalogs(card, addon) {
    const dom = addonCatalogDom.get(card);
    if (!dom) return;
    const ui = getAddonUi(addon.id);
    const save = ui.catalogSave;
    if (!ui.catalogPeek) ui.catalogPeek = foldedCatalogs(addon.catalogs);
    const open = !dom.toggle || ui.catalogsOpen;
    setAttr(dom.node, "aria-busy", String(Boolean(save)));
    setText(dom.count, `${addon.catalogs.filter((c) => c.enabled).length} of ${addon.catalogs.length}`);
    for (const catalog of addon.catalogs) {
      const { row, box } = dom.rows.get(catalog.key);
      box.checked = catalog.enabled;
      // Saving never locks a box: the next tick is simply sent after this one.
      box.disabled = Boolean(addon.managed_on_host || ui.busy);
      row.className = addon.managed_on_host ? "profile-library-item is-disabled" : "profile-library-item";
      row.dataset.saving = String(Boolean(save && (save.sent.has(catalog.key) || save.touched.has(catalog.key))));
      row.hidden = !open && !ui.catalogPeek.has(catalog.key);
    }
    for (const { group, keys } of dom.groups) group.hidden = keys.every((key) => dom.rows.get(key).row.hidden);
    if (dom.toggle) {
      setText(dom.toggle, open ? "Show fewer" : `Show all ${addon.catalogs.length} catalogs`);
      setAttr(dom.toggle, "aria-expanded", String(open));
    }
    if (dom.errorFor !== ui.catalogError) {
      const next = buildFeedbackNode(ui.catalogError, `addon-${addon.id}-catalogs`);
      dom.error.replaceChildren(...(next ? [next] : []));
      dom.errorFor = ui.catalogError;
    }
  }

  /**
   * A tick shows at once and is saved behind it. While a save is on its way further ticks only
   * change the pick; the whole latest pick then goes out as one more save.
   */
  function setAddonCatalog(id, key, on) {
    const addon = addonsData?.addons.find((a) => a.id === id);
    if (!addon) return;
    const ui = getAddonUi(id);
    addonsRevision++;
    ui.catalogError = null;
    const save = ui.catalogSave ||= { confirmed: addon.catalogs, sent: new Set(), touched: new Set(), running: false };
    save.touched.add(key);
    updateAddonLocally(id, { catalogs: addon.catalogs.map((c) => (c.key === key ? { ...c, enabled: on } : c)) });
    rerenderAddonCard(id);
    if (!save.running) saveAddonCatalogs(id, ui);
  }

  async function saveAddonCatalogs(id, ui) {
    const save = ui.catalogSave;
    const pick = () => addonsData?.addons.find((a) => a.id === id)?.catalogs;
    save.running = true;
    let saved = false;
    let failure = null;
    while (save.touched.size && pick()) {
      const sent = pick();
      const checks = ui.catalogChecks;
      save.sent = save.touched;
      save.touched = new Set();
      failure = null;
      try {
        const res = await apiJson("/api/v1/setup/addons", {
          method: "POST",
          body: { id, catalogs: sent.filter((c) => c.enabled).map((c) => c.key), validate: false },
          timeoutMs: 15000,
        });
        if (checks === ui.catalogChecks) {
          const answer = toAddonCatalogs(res?.addon?.catalogs);
          save.confirmed = answer.length ? answer : sent;
        } else {
          // A check has listed the catalogs since this was sent: only the pick is news.
          save.confirmed = save.confirmed.map((c) => ({ ...c, enabled: sent.find((k) => k.key === c.key)?.enabled ?? c.enabled }));
        }
        saved = true;
      } catch (err) {
        failure = err;
        // A brain that said no says no again; anything else may work with the next pick.
        if (err?.status >= 400 && err.status < 500) break;
      }
    }
    ui.catalogSave = null;
    addonsRevision++;
    if (saved) invalidateBrowseShelves();
    if (!pick()) return; // removed meanwhile
    // What the brain last confirmed: after a refusal, that un-ticks the box again.
    updateAddonLocally(id, { catalogs: save.confirmed });
    if (failure && !requestSetupUnlock(failure)) {
      ui.catalogError = addonErrorFeedback(failure, "Couldn’t save your catalog choices.");
      haptic(18);
    }
    rerenderAddonCard(id);
    if (ui.catalogError) {
      // The box that was ticked can be far below the message, so say it where the viewer is too.
      addonCatalogDom.get(addonCardNodes.get(id))?.error.scrollIntoView?.({ block: "nearest" });
      toast(ui.catalogError.message);
    }
    if (addonsOutdated || failure?.code === "ADDON_NOT_FOUND" || failure?.code === "ADDON_MANAGED_ON_HOST") {
      addonsOutdated = false;
      loadAddons();
    }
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

  /* ---------- Media sources: local libraries, media servers & plugins (#106, #102) ---------- */
  //
  // Three setup sections that follow the Stream Sources pattern: one persistent node per
  // section (so half-typed forms and focus survive refreshes), keyed cards that rebuild only
  // when their data changes, test-before-save forms, and an inline confirm before anything is
  // removed. Every route here needs the setup token (never first-run LAN). Credentials typed
  // into these forms are sent once, cleared right after, and never rendered back.

  const SOURCE_KEYS = ["libraries", "servers", "plugins"];
  const SOURCE_PATHS = {
    libraries: "/api/v1/setup/local-libraries",
    servers: "/api/v1/setup/adapters",
    plugins: "/api/v1/setup/plugins",
  };
  const SOURCE_NAME_MAX = 64;
  const LIBRARY_KINDS = [
    { value: "movies", label: "Movies" },
    { value: "series", label: "Series" },
    { value: "anime", label: "Anime" },
    { value: "mixed", label: "Mixed" },
    { value: "videos", label: "Videos" },
  ];
  // Emby speaks the Jellyfin protocol; the brain stores both as `jellyfin`.
  const SERVER_KINDS = [
    { value: "jellyfin", label: "Jellyfin", wire: "jellyfin" },
    { value: "emby", label: "Emby", wire: "jellyfin" },
    { value: "plex", label: "Plex", wire: "plex" },
    { value: "webdav", label: "WebDAV", wire: "webdav" },
  ];
  const PLUGIN_ROLE_LABELS = {
    catalog: "Catalog",
    metadata: "Metadata",
    scraper: "Scraper",
    stream: "Streams",
    debrid: "Debrid",
    subtitles: "Subtitles",
    subtitle: "Subtitles",
  };
  const CHECK_LABELS = {
    path_policy: "Allowed location",
    safe_open: "Opens safely",
    mount: "Drive & mount",
    enumeration: "Can list files",
    sentinel: "Marker file",
  };
  const CHECK_STATUS_LABELS = { passed: "Passed", warning: "Warning", failed: "Failed", skipped: "Skipped" };
  let sourcePollMs = 2000;
  const SOURCE_POLL_LIMIT_MS = 3 * 60 * 1000;

  function newSourceState() {
    return {
      data: null,
      unsupported: false,
      locked: null,
      error: null,
      reqId: 0,
      ui: new Map(),
      cards: new Map(),
      signatures: new WeakMap(),
      order: "",
      dom: null,
      form: { open: false, busy: null, feedback: null, gen: 0, kind: null, test: null, testKey: null, useToken: false },
    };
  }

  const sources = {
    libraries: newSourceState(),
    servers: newSourceState(),
    plugins: newSourceState(),
  };
  sources.libraries.form.kind = "movies";
  sources.servers.form.kind = "jellyfin";
  let libraryPoll = { timer: 0, until: 0 };
  let diagSeq = 0;

  /* --- Pure view helpers (exported for tests) --- */

  function cleanList(value, max = 64) {
    return (Array.isArray(value) ? value : []).map(cleanText).filter(Boolean).slice(0, max);
  }

  function countOf(value) {
    return Number.isFinite(value) && value >= 0 ? Math.floor(value) : null;
  }

  function formatCount(value) {
    const n = countOf(value) ?? 0;
    return n.toLocaleString("en-US");
  }

  function toLibraryInfo(raw) {
    const id = cleanText(raw?.id);
    if (!id) return null;
    const diag = raw.diagnostic && typeof raw.diagnostic === "object" ? raw.diagnostic : null;
    const scan = raw.scan && typeof raw.scan === "object" ? raw.scan : {};
    return {
      id,
      name: cleanText(raw.name) || id,
      path: cleanText(raw.path) || "",
      kind: cleanText(raw.kind) || "mixed",
      enabled: raw.enabled !== false,
      removable: raw.removable === true,
      sentinel: cleanText(raw.sentinel),
      preferNfo: raw.nfo_precedence === "prefer_nfo",
      ownTab: raw.own_tab === true,
      status: (cleanText(raw.status) || "pending").toLowerCase(),
      diagnostic: diag ? toDiagnostic(diag) : null,
      counts: {
        indexed: countOf(raw.counts?.indexed_files) ?? 0,
        matched: countOf(raw.counts?.matched_files) ?? 0,
        missing: countOf(raw.counts?.missing_files) ?? 0,
      },
      scan: {
        state: (cleanText(scan.state) || "idle").toLowerCase(),
        lastResult: cleanText(scan.last_result),
        lastScanAt: cleanText(scan.last_scan_at),
        scanMs: countOf(scan.scan_ms),
      },
    };
  }

  function toIssue(raw) {
    if (!raw || typeof raw !== "object") return null;
    const code = cleanText(raw.code);
    const message = cleanText(raw.message);
    if (!code && !message) return null;
    return { code: code || "unknown", message: message || "", remediation: cleanText(raw.remediation) };
  }

  function toDiagnostic(raw) {
    return {
      ok: raw?.ok === true,
      status: (cleanText(raw?.status) || "unchecked").toLowerCase(),
      os: cleanText(raw?.os) || "other",
      checks: (Array.isArray(raw?.checks) ? raw.checks : [])
        .map((c) => ({ id: cleanText(c?.id) || "check", status: (cleanText(c?.status) || "skipped").toLowerCase(), issue: toIssue(c?.issue) })),
      issue: toIssue(raw?.issue),
      fsInfo: raw?.fs_info && typeof raw.fs_info === "object"
        ? { networkFs: raw.fs_info.network_fs === true, stableInodes: raw.fs_info.stable_inodes }
        : null,
      sentinel: {
        name: cleanText(raw?.sentinel?.name),
        status: (cleanText(raw?.sentinel?.status) || "not_configured").toLowerCase(),
      },
    };
  }

  function readLibrariesResponse(data) {
    return {
      libraries: (Array.isArray(data?.libraries) ? data.libraries : []).map(toLibraryInfo).filter(Boolean),
      configWritable: data?.config_writable !== false,
      os: cleanText(data?.os) || "other",
    };
  }

  function toServerInfo(raw) {
    const id = cleanText(raw?.id);
    if (!id) return null;
    const entries = (Array.isArray(raw.library_entries) ? raw.library_entries : [])
      .map((entry) => ({ key: cleanText(entry?.key), name: cleanText(entry?.name) || cleanText(entry?.key) }))
      .filter((entry) => entry.key);
    // By key or by name, which several libraries can share, listed here or not.
    const tabs = cleanList(raw.tab_libraries, Infinity);
    const names = (tab, entry) => tab === entry.key || tab.toLowerCase() === entry.name.toLowerCase();
    return {
      id,
      kind: (cleanText(raw.kind) || "jellyfin").toLowerCase(),
      name: cleanText(raw.name) || id,
      origin: cleanText(raw.origin),
      privateNetwork: raw.private_network === true,
      fromEnv: raw.from_env === true,
      managed: raw.managed_on_host === true,
      enabled: raw.enabled !== false,
      signedIn: raw.signed_in === true,
      status: (cleanText(raw.status) || "unchecked").toLowerCase(),
      problem: cleanText(raw.problem),
      items: countOf(raw.item_count),
      matched: countOf(raw.matched_count),
      lastSyncAt: cleanText(raw.last_sync_at),
      version: cleanText(raw.server_version),
      libraries: cleanList(raw.libraries),
      libraryEntries: entries.slice(0, 64),
      // All of them: a save sends the whole list back.
      tabKeys: entries.filter((entry) => tabs.some((tab) => names(tab, entry))).map((entry) => entry.key),
      // Of libraries the server doesn't have right now.
      otherTabs: tabs.filter((tab) => !entries.some((entry) => names(tab, entry))),
    };
  }

  function readServersResponse(data) {
    const max = Number.isInteger(data?.max_adapters) && data.max_adapters > 0 ? data.max_adapters : 8;
    return {
      max,
      servers: (Array.isArray(data?.adapters) ? data.adapters : []).map(toServerInfo).filter(Boolean),
    };
  }

  function toPluginInfo(raw) {
    const id = cleanText(raw?.id);
    if (!id) return null;
    return {
      id,
      filename: cleanText(raw.filename) || `${id}.component.wasm`,
      name: cleanText(raw.name) || id,
      version: cleanText(raw.version),
      abi: cleanText(raw.abi),
      roles: cleanList(raw.roles, 8).map((r) => r.toLowerCase()),
      hosts: cleanList(raw.allowed_hosts),
      bundled: raw.bundled === true,
      loaded: (cleanText(raw.state) || "loaded").toLowerCase() === "loaded",
    };
  }

  function readPluginsResponse(data) {
    const max = Number.isInteger(data?.max_plugins) && data.max_plugins > 0 ? data.max_plugins : 32;
    const plugins = (Array.isArray(data?.plugins) ? data.plugins : []).map(toPluginInfo).filter(Boolean);
    return { max, builtin: plugins.filter((p) => p.bundled), installed: plugins.filter((p) => !p.bundled) };
  }

  function libraryKindLabel(kind) {
    return LIBRARY_KINDS.find((k) => k.value === kind)?.label || "Mixed";
  }

  function serverKindLabel(kind) {
    if (kind === "jellyfin") return "Jellyfin · Emby";
    return SERVER_KINDS.find((k) => k.value === kind)?.label || "Media server";
  }

  function pluginRoleLabel(role) {
    return PLUGIN_ROLE_LABELS[role] || (role ? role.charAt(0).toUpperCase() + role.slice(1) : "Plugin");
  }

  /** One pill only when it tells the viewer something; a healthy library shows its counts instead. */
  function libraryPill(lib) {
    if (!lib.enabled) return { label: "Off", tone: "muted" };
    if (lib.scan.state === "running") return { label: "Scanning…", tone: "accent" };
    if (lib.scan.state === "queued") return { label: "Queued", tone: "accent" };
    const diag = lib.diagnostic?.status;
    if (diag === "blocked") return { label: "Needs attention", tone: "error" };
    if (diag === "warning") return { label: "Check folder", tone: "warn" };
    if (lib.status === "online") return null;
    if (lib.status === "pending") return { label: "Not scanned yet", tone: "muted" };
    return { label: "Offline", tone: "warn" };
  }

  function formatFileSize(bytes) {
    const n = countOf(bytes);
    if (n === null || n <= 0) return null;
    if (n >= 1024 * 1024 * 1024) return `${(n / (1024 * 1024 * 1024)).toFixed(1)} GB`;
    if (n >= 1024 * 1024) return `${Math.max(1, Math.round(n / (1024 * 1024)))} MB`;
    return "< 1 MB";
  }

  function unmatchedEpisodeTag(units) {
    if (!Array.isArray(units) || !units.length) return null;
    const first = units[0];
    const s = countOf(first?.season);
    const e = countOf(first?.episode);
    if (s === null || e === null || e <= 0) return null;
    const pad = (n) => String(n).padStart(2, "0");
    if (units.length > 1) {
      const last = units[units.length - 1];
      const le = countOf(last?.episode);
      if (countOf(last?.season) === s && le !== null && le > e) {
        return `S${pad(s)}E${pad(e)}–E${pad(le)}`;
      }
    }
    return `S${pad(s)}E${pad(e)}`;
  }

  function toUnmatchedFileInfo(raw) {
    const fileId = cleanText(raw?.file_id);
    const mediaId = cleanText(raw?.media_id) || (fileId ? `local:${fileId}` : null);
    if (!fileId || !mediaId) return null;
    const units = (Array.isArray(raw?.units) ? raw.units : [])
      .map((u) => {
        const season = countOf(u?.season);
        const episode = countOf(u?.episode);
        return season !== null && episode !== null ? { season, episode, absEpisode: countOf(u?.abs_episode) } : null;
      })
      .filter(Boolean);
    const filename = cleanText(raw?.filename) || "";
    return {
      fileId,
      mediaId,
      libraryId: cleanText(raw?.library_id) || "",
      title: cleanText(raw?.title) || filename || "Untitled",
      year: positiveInt(raw?.year),
      kind: (cleanText(raw?.kind) || "movie").toLowerCase(),
      filename,
      sizeBytes: countOf(raw?.size_bytes),
      units,
    };
  }

  /** Parse a user-entered TMDb ID, IMDb ID, or TMDb/IMDb URL for manual local matching. */
  function parseManualMatchInput(raw) {
    const value = String(raw ?? "").trim();
    if (!value) return null;
    const imdbUrl = value.match(/imdb\.com\/title\/(tt\d+)/i);
    if (imdbUrl) return { imdb_id: imdbUrl[1].toLowerCase() };
    const imdbPlain = value.match(/^(?:\{?imdb[:-]?|\[imdbid-)?(tt\d+)[}\]]?$/i);
    if (imdbPlain) return { imdb_id: imdbPlain[1].toLowerCase() };
    const tmdbUrl = value.match(/themoviedb\.org\/(?:movie|tv)\/(\d+)/i);
    if (tmdbUrl) {
      const id = positiveInt(Number(tmdbUrl[1]));
      return id ? { tmdb_id: id } : null;
    }
    const tmdbPlain = value.match(/^(?:\{?tmdb[:-]?|\[tmdbid-)?(\d+)[}\]]?$/i);
    if (tmdbPlain) {
      const id = positiveInt(Number(tmdbPlain[1]));
      return id ? { tmdb_id: id } : null;
    }
    return null;
  }

  function catalogPickMatch(item) {
    const tmdb = positiveInt(Number(item?.ids?.tmdb))
      || (() => {
        const m = String(item?.id ?? "").match(/^(?:movie|series|anime):(\d+)$/i);
        return m ? positiveInt(Number(m[1])) : null;
      })();
    const imdbRaw = cleanText(item?.ids?.imdb);
    const imdb = imdbRaw && /^tt\d+$/i.test(imdbRaw) ? imdbRaw.toLowerCase() : null;
    if (!tmdb && !imdb) return null;
    const match = {};
    if (tmdb) match.tmdb_id = tmdb;
    if (imdb) match.imdb_id = imdb;
    return {
      title: cleanText(item?.title) || "Untitled",
      year: positiveInt(item?.year),
      kind: (cleanText(item?.kind) || "").toLowerCase(),
      match,
    };
  }

  function libraryCountsLine(lib) {
    const { indexed, matched, missing } = lib.counts;
    if (indexed === 0 && missing === 0) return lib.status === "online" ? "No video files found yet" : null;
    const parts = [`${formatCount(indexed)} ${indexed === 1 ? "file" : "files"}`];
    // Home videos are never looked up, so there is nothing to match.
    if (lib.kind !== "videos") parts.push(`${formatCount(matched)} matched`);
    if (missing > 0) parts.push(`${formatCount(missing)} missing`);
    return parts.join(" · ");
  }

  function libraryScanLine(lib) {
    if (lib.scan.state === "running") return "Scanning now…";
    if (lib.scan.state === "queued") return "Waiting for the current scan to finish…";
    if (!lib.scan.lastScanAt) return null;
    const when = formatTimestamp(lib.scan.lastScanAt);
    const secs = lib.scan.scanMs !== null ? Math.max(1, Math.round(lib.scan.scanMs / 1000)) : null;
    return secs !== null ? `Last scan ${when} · took ${secs}s` : `Last scan ${when}`;
  }

  /** A short title for the brain's remediation, written for the OS the brain runs on. */
  function remediationTitle(os, code) {
    switch (code) {
      case "permission_denied":
        if (os === "macos") return "Allow access in macOS Privacy & Security";
        if (os === "windows") return "Give the brain access to this folder in Windows";
        return "Fix folder permissions";
      case "protected_root":
        if (os === "windows") return "Windows protects this folder";
        if (os === "macos") return "macOS protects this folder";
        return "This folder is protected";
      case "removable_not_mounted": return "Plug in the drive";
      case "mount_conflict": return "The drive isn’t mounted where expected";
      case "sentinel_missing":
      case "sentinel_invalid":
      case "sentinel_empty":
      case "invalid_sentinel": return "Check the marker file";
      case "not_found": return "Folder not found";
      case "not_a_directory": return "That path is a file, not a folder";
      case "symlink_refused": return "Symlinks and shortcuts aren’t followed";
      case "network_fs": return "This folder is on a network drive";
      case "overlapping_root": return "Overlaps another library";
      case "duplicate_id": return "A library with this name already exists";
      case "unsupported_path":
      case "invalid_path": return "Velvet can’t use this path";
      case "unreadable": return "Couldn’t read this folder";
      default: return "Needs attention";
    }
  }

  function diagnosticSummary(diag) {
    switch (diag?.status) {
      case "ready": return { state: "ok", message: "This folder is ready." };
      case "warning": return { state: "warn", message: "This folder works, with one caveat." };
      case "blocked": return { state: "error", message: "Velvet can’t use this folder yet." };
      default: return { state: "info", message: "This folder hasn’t been checked yet." };
    }
  }

  function sentinelLine(sentinel) {
    if (!sentinel?.name) return null;
    const lines = {
      present: "Marker file found",
      empty: "Marker file is empty",
      missing: "Marker file is missing",
      mismatch: "Marker file belongs to a different drive",
      unreadable: "Marker file can’t be read",
      unchecked: "Marker file not checked yet",
    };
    return lines[sentinel.status] ? `${lines[sentinel.status]}: ${sentinel.name}` : null;
  }

  function serverPill(server) {
    if (!server.enabled) return { label: "Off", tone: "muted" };
    switch (server.status) {
      case "ok": return null;
      case "missing": return { label: "Not signed in", tone: "warn" };
      case "invalid": return { label: "Needs attention", tone: "error" };
      case "unreachable": return { label: "Unreachable", tone: "warn" };
      default: return null;
    }
  }

  function serverCountsLine(server) {
    const parts = [];
    if (server.items !== null) parts.push(`${formatCount(server.items)} ${server.items === 1 ? "item" : "items"}`);
    if (server.matched !== null) parts.push(`${formatCount(server.matched)} matched`);
    if (server.lastSyncAt) parts.push(`synced ${formatTimestamp(server.lastSyncAt)}`);
    return parts.length ? parts.join(" · ") : null;
  }

  function syncReceiptFeedback(receipt, name) {
    const state = cleanText(receipt?.state);
    const error = cleanText(receipt?.error);
    if (state === "error" || error) {
      return { state: "error", message: error || `${name} didn’t finish syncing.`, hint: "Check the server, then try Sync now again." };
    }
    const scanned = countOf(receipt?.scanned) ?? 0;
    const matched = countOf(receipt?.matched) ?? 0;
    const unmatched = countOf(receipt?.unmatched) ?? 0;
    if (state === "syncing") return { state: "info", message: `${name} is syncing…` };
    return {
      state: "ok",
      message: `${name} synced`,
      hint: `${formatCount(scanned)} scanned · ${formatCount(matched)} matched · ${formatCount(unmatched)} unmatched`,
    };
  }

  /** Accepts `sha256:…`, spaces and either case; returns the 64-char lowercase digest, "" when blank, or null. */
  function normalizeSha256(raw) {
    const compact = String(raw ?? "").replace(/\s+/g, "").replace(/^sha256[:=]/i, "");
    if (!compact) return "";
    return /^[0-9a-f]{64}$/i.test(compact) ? compact.toLowerCase() : null;
  }

  /** Mirrors the brain's own URL policy so the obvious mistakes are caught before a round trip. */
  function pluginUrlProblem(raw, hasSha) {
    const value = String(raw ?? "").trim();
    if (!value) return "Paste the plugin’s download link first.";
    let url;
    try { url = new URL(value); } catch { return "That isn’t a valid link."; }
    if (url.protocol !== "https:") return "Plugin downloads must use https://.";
    if (url.username || url.password) return "Remove the username or password from the link.";
    if (url.port && url.port !== "443") return "Plugin downloads must use the standard https port.";
    if (url.hash) return "Remove the # part from the link.";
    if (url.pathname.includes("%")) return "The file name can’t contain percent-encoded characters.";
    const file = url.pathname.split("/").pop() || "";
    if (!/\.(component\.wasm|tar\.gz|tgz|zip)$/i.test(file)) {
      return "Link to a .component.wasm file or a .tar.gz, .tgz or .zip pack.";
    }
    if (url.search && !hasSha) return "Links with a ? need the SHA-256 digest too.";
    return null;
  }

  function shortDigest(digest) {
    const d = cleanText(digest);
    return d && d.length > 16 ? `${d.slice(0, 8)}…${d.slice(-8)}` : d;
  }

  function pluginVerificationLine(outcome) {
    const digest = shortDigest(outcome?.sha256);
    const mode = cleanText(outcome?.verification);
    const how = mode === "explicit_sha256"
      ? "Matched the SHA-256 you entered"
      : mode === "sha256sums_sibling"
        ? "Matched the publisher’s SHA256SUMS.txt"
        : "Verified on the brain host";
    return digest ? `${how} · ${digest}` : how;
  }

  function sourceErrorFeedback(err, fallback) {
    const fallbacks = {
      RATE_LIMITED: "Too many checks in a row. Wait a minute, then try again.",
      PREFLIGHT_BUSY: "Another folder check is running. Try again in a moment.",
      CONFIG_NOT_FILE_BACKED: "Folders can’t be changed from here on this brain.",
      LIBRARY_DISABLED: "Turn the library on before rescanning it.",
      LIBRARY_NOT_FOUND: "That library is no longer on your brain.",
      LIBRARY_EXISTS: "A library with that name already exists.",
      LIBRARY_LIMIT: "Your brain has the most libraries it can hold. Remove one first.",
      INVALID_LIBRARY: "Check the folder path and name.",
      FILE_NOT_FOUND: "That file is no longer in this folder.",
      INVALID_FILE_ID: "That file couldn’t be matched.",
      INVALID_MATCH: "Enter a TMDb ID (like 693134), an IMDb ID (like tt15239678), or paste a TMDb/IMDb link.",
      MATCH_CONFLICT: "That TMDb ID and IMDb ID point to different titles.",
      EPISODE_REQUIRED: "This file has no episode number. Rename it with one (like S01E01) and rescan.",
      INVALID_ADAPTER: "Check the server link.",
      VALIDATION_FAILED: err?.status === 502 ? "Couldn’t reach that server." : "That server didn’t accept the sign-in.",
      ADAPTER_NOT_FOUND: "That server is no longer on your brain.",
      ADAPTER_MANAGED_ON_HOST: "That server is managed on the brain host.",
      ADAPTER_LIMIT: "Your brain has the most media servers it can hold. Remove one first.",
      ADAPTER_REAUTH_REQUIRED: "Sign in again to change this server.",
      INVALID_URL: "Check the plugin link and SHA-256.",
      CHECKSUM_MISMATCH: "The download didn’t match that SHA-256, so nothing was installed.",
      SUMS_UNAVAILABLE: "The publisher has no SHA256SUMS.txt next to this file. Paste the SHA-256 instead.",
      DOWNLOAD_FAILED: "Couldn’t download that plugin.",
      TOO_LARGE: "That plugin is too large to install.",
      INVALID_ARCHIVE: "That pack isn’t a valid plugin archive.",
      NOT_A_COMPONENT: "That file isn’t a Velvet plugin.",
      ID_MISMATCH: "The plugin’s file name doesn’t match its id.",
      ID_RESERVED: "That plugin id is reserved for a built-in plugin.",
      ID_COLLISION: "A plugin or addon already uses that id.",
      PLUGIN_LIMIT: "Your brain has the most plugins it can hold. Remove one first.",
      PLUGIN_BUNDLED: "Built-in plugins are managed on the brain host.",
      PLUGIN_NOT_FOUND: "That plugin is no longer on your brain.",
      INSTALL_IN_PROGRESS: "Another plugin change is running. Try again in a moment.",
      ROLLED_BACK: "That plugin failed to load, so your previous plugins were restored.",
    };
    return {
      state: "error",
      message: err?.detail || fallbacks[err?.code] || fallback,
      hint: err?.hint || null,
    };
  }

  /** 404 with a *_NOT_FOUND code is a real answer; a bare 404/405 means an older brain. */
  function isSourceRouteMissing(err) {
    return isUnsupportedError(err) && !/_NOT_FOUND$/.test(err?.code || "");
  }

  function libraryPathPlaceholder(os) {
    if (os === "windows") return "D:\\Movies";
    if (os === "macos") return "/Volumes/Media/Movies";
    return "/srv/media/movies";
  }

  /* --- State --- */

  function newUnmatchedState() {
    return {
      open: false,
      loading: false,
      error: null,
      moreError: null,
      items: [],
      next: null,
      reqId: 0,
      searchReqId: 0,
      editingId: null,
      draft: "",
      invalidDraft: false,
      focusMatchInput: false,
      searching: false,
      searchResults: [],
      searchError: null,
      savingId: null,
      matchFeedback: null,
    };
  }

  function getSourceUi(key, id) {
    const src = sources[key];
    let state = src.ui.get(id);
    if (!state) {
      state = {
        busy: null,
        confirmRemove: false,
        feedback: null,
        focusAction: null,
        watchScan: false,
        buttons: {},
        unmatched: key === "libraries" ? newUnmatchedState() : null,
      };
      src.ui.set(id, state);
    }
    return state;
  }

  function sourceItems(key) {
    const data = sources[key].data;
    if (!data) return [];
    if (key === "libraries") return data.libraries;
    if (key === "servers") return data.servers;
    return data.installed;
  }

  function findSourceItem(key, id) {
    return sourceItems(key).find((item) => item.id === id) || null;
  }

  function readSource(key, data) {
    if (key === "libraries") return readLibrariesResponse(data);
    if (key === "servers") return readServersResponse(data);
    return readPluginsResponse(data);
  }

  async function loadSource(key) {
    const src = sources[key];
    const reqId = ++src.reqId;
    try {
      const data = await apiJson(SOURCE_PATHS[key], { timeoutMs: 12000 });
      if (reqId !== src.reqId) return;
      src.unsupported = false;
      src.locked = null;
      src.error = null;
      src.data = readSource(key, data);
      const ids = new Set(sourceItems(key).map((item) => item.id));
      for (const id of [...src.ui.keys()]) {
        if (!ids.has(id)) src.ui.delete(id);
      }
      if (key === "libraries") settleLibraryScans();
    } catch (err) {
      if (reqId !== src.reqId) return;
      if (isSourceRouteMissing(err)) {
        src.unsupported = true;
        src.data = null;
        src.locked = null;
        src.error = null;
      } else if (isSetupTokenError(err)) {
        src.data = null;
        src.error = null;
        if (setupToken) {
          src.locked = null;
          handleSetupAuthFailure(err);
        } else {
          src.locked = err;
        }
      } else if (isParentalPinRequiredError(err)) {
        setupParentalLocked = err;
        src.data = null;
        src.locked = err;
        src.error = null;
        updateTokenGate();
      } else {
        src.error = { message: err.detail || "Couldn’t load this section.", hint: err.hint || null };
      }
    }
    renderSource(key);
  }

  function loadSourceSections() {
    return Promise.all(SOURCE_KEYS.map((key) => loadSource(key)));
  }

  function resetSourceForms() {
    for (const key of SOURCE_KEYS) {
      const form = sources[key].form;
      form.gen += 1;
      form.open = false;
      form.busy = null;
      form.feedback = null;
      form.test = null;
      form.testKey = null;
      form.useToken = false;
      clearSourceInputs(key, { all: true });
    }
    clearTimeout(libraryPoll.timer);
    libraryPoll = { timer: 0, until: 0 };
  }

  /** Secrets leave the page as soon as the brain has them (or the sheet closes). */
  function clearSourceInputs(key, { all = false } = {}) {
    const add = sources[key].dom?.add;
    if (!add) return;
    for (const input of add.secretInputs || []) {
      input.value = "";
      input.removeAttribute("aria-invalid");
    }
    if (all) {
      for (const input of add.plainInputs || []) {
        input.value = "";
        input.removeAttribute("aria-invalid");
      }
    }
  }

  /* --- Shared DOM pieces --- */

  function busyLabel(button, busy, busyText, idleText) {
    button.textContent = "";
    if (busy) {
      button.setAttribute("aria-busy", "true");
      button.replaceChildren(element("span", "spinner"), element("span", "", busyText));
    } else {
      button.removeAttribute("aria-busy");
      button.replaceChildren(element("span", "", idleText));
    }
  }

  function hostCommandLine(before, command, after) {
    const line = element("p", "slot-desc");
    line.append(element("span", "", before), element("code", "mono-inline", command), element("span", "", after));
    return line;
  }

  function sourceField({ id, label, type = "text", placeholder = "", mono = false, secret = false, maxLength = 0, inputMode = "" }) {
    const group = element("div", "secret-field-group");
    const lab = element("label", "field-label", label);
    lab.htmlFor = id;
    const input = element("input", mono ? "secret-input source-mono-input" : "secret-input");
    input.id = id;
    input.name = id.replace(/-/g, "_");
    input.type = type;
    input.autocomplete = secret ? "new-password" : "off";
    input.setAttribute("autocapitalize", "off");
    input.setAttribute("autocorrect", "off");
    input.spellcheck = false;
    if (inputMode) input.inputMode = inputMode;
    if (maxLength) input.maxLength = maxLength;
    if (placeholder) input.placeholder = placeholder;
    if (secret) {
      // Not a login for this site: keep password managers from offering to save it.
      for (const attr of ["data-1p-ignore", "data-lpignore", "data-bwignore"]) input.setAttribute(attr, "true");
      input.setAttribute("data-form-type", "other");
    }
    group.append(lab, input);
    return { group, input, label: lab };
  }

  /** Roving radiogroup of pills: arrows move and choose, Tab leaves, every pill is ≥44px. */
  function segmentedControl({ id, label, options, value, onChange }) {
    const wrap = element("div", "secret-field-group");
    const lab = element("span", "field-label", label);
    lab.id = `${id}-label`;
    const group = element("div", "source-seg");
    group.setAttribute("role", "radiogroup");
    group.setAttribute("aria-labelledby", lab.id);
    group.style.setProperty("--seg-count", String(options.length));
    const buttons = options.map((opt) => {
      const btn = element("button", "source-seg-btn", opt.label);
      btn.type = "button";
      btn.setAttribute("role", "radio");
      btn.dataset.value = opt.value;
      return btn;
    });
    const select = (next, focus = false) => {
      for (const btn of buttons) {
        const on = btn.dataset.value === next;
        btn.setAttribute("aria-checked", String(on));
        btn.tabIndex = on ? 0 : -1;
        if (on && focus) btn.focus();
      }
    };
    buttons.forEach((btn, index) => {
      btn.addEventListener("click", () => {
        haptic(6);
        select(btn.dataset.value);
        onChange(btn.dataset.value);
      });
      btn.addEventListener("keydown", (event) => {
        const step = event.key === "ArrowRight" || event.key === "ArrowDown" ? 1
          : event.key === "ArrowLeft" || event.key === "ArrowUp" ? -1 : 0;
        if (!step) return;
        event.preventDefault?.();
        const next = buttons[(index + step + buttons.length) % buttons.length];
        select(next.dataset.value, true);
        onChange(next.dataset.value);
      });
    });
    group.append(...buttons);
    wrap.append(lab, group);
    select(value);
    return { wrap, group, buttons, select };
  }

  function sourceSectionHead(title, sub) {
    const head = element("div", "setup-section-head");
    head.append(element("h3", "setup-section-title", title), element("span", "setup-section-sub", sub));
    return head;
  }

  function sourceCardHead({ name, tags = [], sub = null, pill = null }) {
    const head = element("div", "slot-head");
    const titleCol = element("div", "slot-title-col");
    const nameRow = element("div", "slot-name-row");
    nameRow.append(element("h4", "slot-name source-name", name));
    for (const tag of tags) nameRow.append(element("span", "slot-tag", tag));
    titleCol.append(nameRow);
    if (sub) titleCol.append(element("p", "slot-desc source-mono", sub));
    head.append(titleCol);
    if (pill) {
      const node = element("span", "status-pill", pill.label);
      node.dataset.tone = pill.tone;
      head.append(node);
    }
    return head;
  }

  function sourceActionButton(key, id, ui, { action, label, busyText, className = "btn-secondary btn-compact", disabled = false, onClick }) {
    const btn = element("button", className);
    btn.type = "button";
    btn.dataset.action = action;
    btn.disabled = Boolean(ui.busy) || disabled;
    busyLabel(btn, ui.busy === action, busyText, label);
    btn.addEventListener("click", () => {
      haptic();
      onClick();
    });
    ui.buttons[action] = btn;
    return btn;
  }

  function sourceRemoveControls(key, item, ui, { confirmText, detail }) {
    const removeBtn = sourceActionButton(key, item.id, ui, {
      action: "remove",
      label: "Remove",
      busyText: "Removing…",
      className: "btn-ghost danger btn-compact",
      onClick: () => {
        ui.confirmRemove = !ui.confirmRemove;
        rerenderSourceCard(key, item.id);
      },
    });
    if (!ui.confirmRemove) return { removeBtn, confirmBar: null };
    const confirmBar = element("div", "confirm-bar");
    const copy = element("div", "source-confirm-copy");
    copy.append(element("span", "confirm-text", confirmText));
    if (detail) copy.append(element("span", "source-confirm-detail", detail));
    const confirmActions = element("div", "confirm-actions");
    const keepBtn = element("button", "btn-ghost btn-compact", "Keep");
    keepBtn.type = "button";
    keepBtn.addEventListener("click", () => {
      haptic(6);
      ui.confirmRemove = false;
      ui.focusAction = "remove";
      rerenderSourceCard(key, item.id);
    });
    const yesBtn = element("button", "btn-ghost danger btn-compact", "Confirm remove");
    yesBtn.type = "button";
    yesBtn.dataset.action = "confirm-remove";
    yesBtn.addEventListener("click", () => {
      haptic(12);
      removeSourceItem(key, item);
    });
    ui.buttons.keep = keepBtn;
    ui.buttons["confirm-remove"] = yesBtn;
    confirmActions.append(keepBtn, yesBtn);
    confirmBar.append(copy, confirmActions);
    return { removeBtn, confirmBar };
  }

  /** The brain's diagnosis, its OS-specific fix, and each check it ran. */
  function buildDiagnosticPanel(diag, os, { showChecks = true, showSummary = true } = {}) {
    const panel = element("div", "source-diag");
    if (showSummary) {
      const summary = diagnosticSummary(diag);
      const fb = buildFeedbackNode(summary, `diag-${++diagSeq}`);
      if (fb) panel.append(fb);
    }
    const issue = diag.issue;
    if (issue && diag.status !== "ready") {
      const fix = element("div", "source-fix");
      fix.dataset.tone = diag.status === "blocked" ? "error" : "warn";
      fix.dataset.os = os;
      fix.append(element("p", "source-fix-title", remediationTitle(os, issue.code)));
      if (issue.message) fix.append(element("p", "source-fix-body", issue.message));
      if (issue.remediation) fix.append(element("p", "source-fix-steps", issue.remediation));
      panel.append(fix);
    }
    if (showChecks && diag.checks.length) {
      const list = element("ul", "source-checks");
      list.setAttribute("aria-label", "Folder checks");
      for (const check of diag.checks) {
        const row = element("li", "source-check");
        row.dataset.status = check.status;
        row.append(
          element("span", "source-check-label", CHECK_LABELS[check.id] || check.id),
          element("span", "source-check-state", CHECK_STATUS_LABELS[check.status] || check.status),
        );
        list.append(row);
      }
      panel.append(list);
    }
    const notes = [];
    if (diag.fsInfo?.networkFs) notes.push("On a network drive: scans take longer, and titles go missing while it’s offline.");
    if (diag.fsInfo && diag.fsInfo.stableInodes === false) notes.push("This drive doesn’t keep stable file IDs, so renamed files rescan as new.");
    const sentinel = sentinelLine(diag.sentinel);
    if (sentinel) notes.push(sentinel);
    for (const note of notes) panel.append(element("p", "slot-desc", note));
    return panel;
  }

  function restoreSourceFocus(card, ui) {
    if (!ui.focusAction) return;
    const active = document.activeElement;
    if (active && active !== document.body && !card.contains(active)) {
      ui.focusAction = null;
      return;
    }
    const target = ui.buttons[ui.focusAction];
    if (!target) {
      ui.focusAction = null;
    } else if (!target.disabled) {
      target.focus({ preventScroll: true });
      ui.focusAction = null;
    }
  }

  /* --- Cards --- */

  function sourceSwitch(ui, { id, action, on, title, detail, disabled = false, onClick }) {
    const toggle = element("button", "watch-night watch-night-inline source-toggle");
    toggle.type = "button";
    toggle.setAttribute("role", "switch");
    toggle.setAttribute("aria-checked", String(on));
    toggle.dataset.action = action;
    toggle.disabled = Boolean(ui.busy) || disabled;
    const copy = element("span", "watch-night-copy");
    const toggleTitle = element("span", "watch-night-title", title);
    toggleTitle.id = id;
    toggle.setAttribute("aria-labelledby", toggleTitle.id);
    copy.append(toggleTitle);
    if (detail) {
      const toggleDetail = element("span", "watch-night-detail", detail);
      toggleDetail.id = `${id}-detail`;
      toggle.setAttribute("aria-describedby", toggleDetail.id);
      copy.append(toggleDetail);
    }
    const sw = element("span", "watch-switch");
    sw.setAttribute("aria-hidden", "true");
    toggle.append(copy, sw);
    toggle.addEventListener("click", () => {
      haptic(8);
      onClick();
    });
    ui.buttons[action] = toggle;
    return toggle;
  }

  function populateLibraryCard(card, lib, ui) {
    const data = sources.libraries.data;
    const writable = data.configWritable;
    const pill = libraryPill(lib);
    card.dataset.configured = String(lib.enabled && lib.status === "online" && !pill);
    const tags = [libraryKindLabel(lib.kind)];
    if (lib.removable) tags.push("Removable");
    card.append(sourceCardHead({ name: lib.name, tags, sub: lib.path, pill }));

    const counts = lib.enabled ? libraryCountsLine(lib) : null;
    if (counts) card.append(element("p", "source-stat", counts));
    const scanLine = lib.enabled ? libraryScanLine(lib) : null;
    if (scanLine) card.append(element("p", "slot-desc", scanLine));

    if (lib.enabled && lib.diagnostic && lib.diagnostic.status !== "ready" && lib.diagnostic.issue) {
      card.append(buildDiagnosticPanel(lib.diagnostic, data.os, { showChecks: false, showSummary: false }));
    }

    const addSwitch = (spec) => card.append(sourceSwitch(ui, { id: `library-${spec.action}-${lib.id}`, disabled: !writable, ...spec }));
    addSwitch({
      action: "toggle",
      on: lib.enabled,
      title: ui.busy === "toggle" ? (lib.enabled ? "Turning off…" : "Turning on…") : "Show in Velvet",
      detail: lib.enabled
        ? "Turn off to hide this folder’s titles. Watch history stays."
        : "Off. Its titles are hidden, and watch history is kept.",
      onClick: () => toggleLibrary(lib),
    });
    if (lib.enabled) {
      addSwitch({
        action: "tab",
        on: lib.ownTab,
        title: ui.busy === "tab" ? "Saving…" : "Show as own Library tab",
        detail: lib.ownTab
          ? "Its titles are only in that tab, not in All, Movies, Series or Anime."
          : lib.kind === "videos" ? "Its folders are under Collections." : "Its titles are mixed in with your other libraries.",
        onClick: () => toggleLibraryTab(lib),
      });
      addSwitch({
        action: "nfo",
        on: lib.preferNfo,
        title: ui.busy === "nfo" ? "Saving…" : "Prefer .nfo details",
        detail: lib.preferNfo
          ? "Titles, artwork and episode numbers come from this folder’s own files first."
          : "This folder’s .nfo files only fill in what TMDb doesn’t have.",
        onClick: () => toggleLibraryNfo(lib),
      });
    }

    const actions = element("div", "action-row");
    actions.append(sourceActionButton("libraries", lib.id, ui, {
      action: "rescan",
      label: "Rescan",
      busyText: "Starting…",
      disabled: !lib.enabled || lib.scan.state === "running" || lib.scan.state === "queued",
      onClick: () => rescanLibrary(lib),
    }));
    const unmatchedCount = lib.kind === "videos" ? 0 : Math.max(0, lib.counts.indexed - lib.counts.matched);
    const unm = ui.unmatched;
    if (lib.enabled && lib.status === "online" && (unmatchedCount > 0 || unm?.open)) {
      actions.append(sourceActionButton("libraries", lib.id, ui, {
        action: "unmatched",
        label: unm?.open ? "Hide unmatched" : `${formatCount(unmatchedCount)} unmatched`,
        busyText: "Loading…",
        onClick: () => toggleLibraryUnmatched(lib),
      }));
    }
    let confirmBar = null;
    if (writable) {
      const controls = sourceRemoveControls("libraries", lib, ui, {
        confirmText: `Remove ${lib.name}?`,
        detail: "Files stay on the drive. Watch history is kept.",
      });
      actions.append(controls.removeBtn);
      confirmBar = controls.confirmBar;
    }
    card.append(actions);
    if (confirmBar) card.append(confirmBar);
    if (lib.enabled && lib.status === "online" && unm?.open) {
      card.append(buildUnmatchedPanel(lib, unm));
    }
  }

  function buildUnmatchedPanel(lib, unm) {
    const panel = element("div", "local-unmatched-panel");
    const head = element("div", "local-unmatched-head");
    head.append(
      element("span", "field-label", "Unmatched files"),
      element("span", "slot-desc", "Play directly here, or assign a TMDb / IMDb match."),
    );
    panel.append(head);
    if (unm.loading && !unm.items.length) {
      panel.append(element("p", "slot-desc", "Loading unmatched files…"));
      return panel;
    }
    if (unm.error && !unm.items.length) {
      const errBox = buildFeedbackNode({ state: "error", message: unm.error.message, hint: unm.error.hint }, `unm-err-${lib.id}`);
      if (errBox) panel.append(errBox);
      const retryRow = element("div", "action-row");
      const retry = element("button", "btn-secondary btn-compact", "Try again");
      retry.type = "button";
      retry.dataset.action = "retry-unmatched";
      retry.addEventListener("click", () => {
        haptic(6);
        loadLibraryUnmatched(lib);
      });
      retryRow.append(retry);
      panel.append(retryRow);
      return panel;
    }
    if (!unm.items.length && !unm.next) {
      panel.append(element("p", "slot-desc", "Every indexed file in this folder is matched."));
      return panel;
    }
    if (unm.items.length) {
      const list = element("ul", "local-unmatched-list");
      list.setAttribute("aria-label", `Unmatched files in ${lib.name}`);
      const tv = tvName();
      for (const item of unm.items) {
        const li = element("li", "local-unmatched-item");
        li.dataset.fileId = item.fileId;
        const top = element("div", "local-unmatched-row");
        const copy = element("div", "local-unmatched-copy");
        const titleLine = element("div", "local-unmatched-title-row");
        const titleLabel = item.year ? `${item.title} (${item.year})` : item.title;
        titleLine.append(element("span", "local-unmatched-title", titleLabel));
        const epTag = unmatchedEpisodeTag(item.units);
        if (epTag) titleLine.append(element("span", "slot-tag", epTag));
        copy.append(titleLine);
        const size = formatFileSize(item.sizeBytes);
        const meta = [item.filename, size].filter(Boolean).join(" · ");
        if (meta) copy.append(element("p", "local-unmatched-meta source-mono", meta));
        top.append(copy);

        const rowActions = element("div", "local-unmatched-actions");
        const watchBtn = element("button", "btn-secondary btn-compact", "Watch here");
        watchBtn.type = "button";
        watchBtn.dataset.action = "watch-unmatched";
        watchBtn.dataset.fileId = item.fileId;
        watchBtn.addEventListener("click", () => {
          haptic(8);
          watchHereTitle(
            { mediaId: item.mediaId, kind: item.kind, title: item.title, year: item.year },
            { button: watchBtn },
          );
        });
        rowActions.append(watchBtn);

        if (tv) {
          const tvBtn = element("button", "btn-ghost btn-compact", `Play on ${tv}`);
          tvBtn.type = "button";
          tvBtn.dataset.action = "tv-unmatched";
          tvBtn.dataset.fileId = item.fileId;
          tvBtn.addEventListener("click", () => {
            if (playOnTv({ mediaId: item.mediaId, kind: item.kind, title: item.title, year: item.year }, tvBtn)) {
              if ($("setup-sheet")?.open) $("setup-sheet").close();
              returnToRemote();
            }
          });
          rowActions.append(tvBtn);
        }

        const editing = unm.editingId === item.fileId;
        const matchBtn = element("button", "btn-ghost btn-compact", editing ? "Close" : "Match");
        matchBtn.type = "button";
        matchBtn.dataset.action = "match-unmatched";
        matchBtn.dataset.fileId = item.fileId;
        matchBtn.setAttribute("aria-expanded", String(editing));
        matchBtn.addEventListener("click", () => {
          haptic(6);
          unm.searchReqId += 1;
          unm.searching = false;
          unm.invalidDraft = false;
          if (unm.editingId === item.fileId) {
            unm.editingId = null;
            unm.matchFeedback = null;
            unm.searchResults = [];
            unm.searchError = null;
            unm.focusMatchInput = false;
          } else {
            unm.editingId = item.fileId;
            unm.draft = "";
            unm.matchFeedback = null;
            unm.searchResults = [];
            unm.searchError = null;
            unm.focusMatchInput = true;
          }
          rerenderSourceCard("libraries", lib.id);
        });
        rowActions.append(matchBtn);
        top.append(rowActions);
        li.append(top);

        if (editing) {
          const form = element("form", "local-match-form");
          form.noValidate = true;
          const field = sourceField({
            id: `unmatched-match-${item.fileId}`,
            label: "TMDb ID, IMDb ID, or link",
            placeholder: "e.g. 693134, tt15239678, or paste a link",
            mono: true,
          });
          field.input.value = unm.draft;
          if (unm.invalidDraft) {
            field.input.setAttribute("aria-invalid", "true");
            field.input.setAttribute("aria-describedby", `feedback-unm-fb-${item.fileId}`);
          }
          field.input.addEventListener("input", () => {
            unm.draft = field.input.value;
            unm.invalidDraft = false;
            field.input.removeAttribute("aria-invalid");
            field.input.removeAttribute("aria-describedby");
          });
          const formActions = element("div", "action-row");
          const saveBtn = element("button", "btn-primary btn-compact");
          saveBtn.type = "submit";
          saveBtn.dataset.action = "save-unmatched-match";
          const saving = unm.savingId === item.fileId;
          saveBtn.disabled = saving || unm.searching;
          busyLabel(saveBtn, saving, "Matching…", "Save match");

          const findBtn = element("button", "btn-secondary btn-compact");
          findBtn.type = "button";
          findBtn.dataset.action = "search-unmatched-catalog";
          findBtn.disabled = saving || unm.searching;
          busyLabel(findBtn, unm.searching, "Searching…", "Find in catalog");
          findBtn.addEventListener("click", () => {
            haptic(6);
            searchCatalogForUnmatched(lib, item, field.input.value.trim() || item.title);
          });

          const cancelBtn = element("button", "btn-ghost btn-compact", "Cancel");
          cancelBtn.type = "button";
          cancelBtn.disabled = saving;
          cancelBtn.addEventListener("click", () => {
            haptic(6);
            unm.searchReqId += 1;
            unm.searching = false;
            unm.editingId = null;
            unm.invalidDraft = false;
            unm.focusMatchInput = false;
            unm.matchFeedback = null;
            unm.searchResults = [];
            unm.searchError = null;
            rerenderSourceCard("libraries", lib.id);
          });
          formActions.append(saveBtn, findBtn, cancelBtn);
          form.append(field.group, formActions);

          form.addEventListener("submit", (event) => {
            event.preventDefault?.();
            haptic(8);
            const parsed = parseManualMatchInput(field.input.value);
            if (!parsed) {
              unm.invalidDraft = true;
              unm.focusMatchInput = true;
              unm.matchFeedback = {
                state: "error",
                message: "Enter a TMDb ID (like 693134), an IMDb ID (like tt15239678), or paste a TMDb/IMDb link.",
                hint: "Or tap Find in catalog to pick a title by name.",
              };
              rerenderSourceCard("libraries", lib.id);
              return;
            }
            saveUnmatchedMatch(lib, item, parsed);
          });

          if (unm.searchError) {
            const sfb = buildFeedbackNode({ state: "error", message: unm.searchError }, `unm-search-${item.fileId}`);
            if (sfb) form.append(sfb);
          } else if (unm.searchResults.length) {
            const picks = element("div", "local-match-picks");
            for (const pick of unm.searchResults) {
              const label = pick.year ? `${pick.title} (${pick.year})` : pick.title;
              const idTag = pick.match.tmdb_id ? `TMDb ${pick.match.tmdb_id}` : pick.match.imdb_id;
              const pickBtn = element("button", "btn-secondary btn-compact local-match-pick");
              pickBtn.type = "button";
              pickBtn.dataset.action = "pick-unmatched-match";
              pickBtn.disabled = saving;
              pickBtn.append(
                element("span", "local-match-pick-title", label),
                element("span", "local-match-pick-id source-mono", idTag),
              );
              pickBtn.addEventListener("click", () => {
                haptic(10);
                saveUnmatchedMatch(lib, item, pick.match, label);
              });
              picks.append(pickBtn);
            }
            form.append(picks);
          }

          const mfb = buildFeedbackNode(unm.matchFeedback, `unm-fb-${item.fileId}`);
          if (mfb) form.append(mfb);
          li.append(form);
        }
        list.append(li);
      }
      panel.append(list);
    }

    if (unm.moreError) {
      const moreErr = buildFeedbackNode(
        { state: "error", message: unm.moreError.message, hint: unm.moreError.hint },
        `unm-more-err-${lib.id}`,
      );
      if (moreErr) panel.append(moreErr);
    }

    if (unm.next) {
      const moreRow = element("div", "action-row");
      const moreBtn = element("button", "btn-secondary btn-compact");
      moreBtn.type = "button";
      moreBtn.dataset.action = "more-unmatched";
      moreBtn.disabled = unm.loading;
      busyLabel(moreBtn, unm.loading, "Loading…", unm.moreError ? "Try loading more again" : "Load more");
      moreBtn.addEventListener("click", () => {
        haptic(6);
        loadLibraryUnmatched(lib, { after: unm.next });
      });
      moreRow.append(moreBtn);
      panel.append(moreRow);
    }
    return panel;
  }

  const hasServerTab = (server, entry) => server.tabKeys.includes(entry.key);

  /** One switch per library of a server: a Library tab of its own, or mixed in. */
  function serverTabs(server, ui) {
    const fold = element("details", "source-advanced");
    fold.open = ui.tabsOpen === true;
    fold.addEventListener("toggle", () => { ui.tabsOpen = fold.open; });
    const on = server.libraryEntries.filter((entry) => hasServerTab(server, entry));
    fold.append(
      element("summary", "source-advanced-summary", on.length ? `Library tabs · ${on.length}` : "Library tabs"),
      element("p", "slot-desc", "A library with its own tab is only there, not in All, Movies, Series or Anime."),
    );
    for (const entry of server.libraryEntries) {
      const action = `tab-${entry.key}`;
      fold.append(sourceSwitch(ui, {
        id: `server-${server.id}-${action}`,
        action,
        on: hasServerTab(server, entry),
        title: ui.busy === action ? "Saving…" : `Show ${entry.name} as own Library tab`,
        disabled: server.managed,
        onClick: () => toggleServerTab(server, entry),
      }));
    }
    if (server.managed) {
      fold.append(hostCommandLine("This server is managed on the brain host. Name its tabs there with ", "tab_libraries", " in secrets.toml."));
    }
    return fold;
  }

  async function toggleServerTab(server, entry) {
    const ui = getSourceUi("servers", server.id);
    if (ui.busy) return;
    const action = `tab-${entry.key}`;
    const next = !hasServerTab(server, entry);
    // Keys from here on: a library keeps its tab when the server renames it.
    const shown = server.libraryEntries.map((other) => other.key);
    const tabs = shown.filter((key) => (key === entry.key ? next : server.tabKeys.includes(key)));
    // A library without a switch, as its server is away or has too many, keeps its tab.
    tabs.push(...server.tabKeys.filter((key) => !shown.includes(key)), ...server.otherTabs);
    ui.busy = action;
    ui.focusAction = action;
    ui.tabsOpen = true;
    ui.confirmRemove = false;
    ui.feedback = null;
    rerenderSourceCard("servers", server.id);
    try {
      const res = await apiJson(SOURCE_PATHS.servers, {
        method: "POST",
        body: { id: server.id, tab_libraries: tabs, validate: false },
        timeoutMs: 15000,
      });
      const info = toServerInfo(res?.adapter);
      const data = sources.servers.data;
      const index = data ? data.servers.findIndex((s) => s.id === server.id) : -1;
      if (info && index >= 0) data.servers[index] = info;
      ui.busy = null;
      haptic(10);
      toast(next ? `${entry.name} has its own tab` : `${entry.name} is back with your other titles`);
      invalidateBrowseShelves();
    } catch (err) {
      ui.busy = null;
      if (!requestSetupUnlock(err)) {
        ui.feedback = sourceErrorFeedback(err, `Couldn’t change ${entry.name}.`);
        if (err.code === "ADAPTER_NOT_FOUND") loadSource("servers");
      }
    }
    rerenderSourceCard("servers", server.id);
  }

  function populateServerCard(card, server, ui) {
    const pill = serverPill(server);
    card.dataset.configured = String(server.enabled && server.status === "ok");
    const tags = [serverKindLabel(server.kind)];
    if (server.privateNetwork) tags.push("LAN");
    if (server.managed) tags.push("Host-managed");
    if (server.fromEnv) tags.push("Env");
    card.append(sourceCardHead({ name: server.name, tags, sub: server.origin, pill }));

    const counts = serverCountsLine(server);
    if (counts) card.append(element("p", "source-stat", counts));
    const meta = [server.version ? `Version ${server.version}` : null, server.libraries.length ? `Libraries: ${server.libraries.join(", ")}` : null]
      .filter(Boolean).join(" · ");
    if (meta) card.append(element("p", "slot-desc", meta));
    if (server.problem) card.append(element("p", "field-error", server.problem));
    if (!server.signedIn && server.kind !== "webdav" && server.status !== "missing") {
      card.append(element("p", "slot-desc", "No sign-in saved for this server."));
    }
    if (server.managed) {
      card.append(server.fromEnv
        ? hostCommandLine("Set by ", "VELVET_ADAPTER_*", " on the brain host, so change or remove it there.")
        : hostCommandLine("Managed on the brain host. Change or remove it there with ", "velvet-brain adapter", "."));
    }

    // The folders of a WebDAV server are no libraries.
    if (server.enabled && server.kind !== "webdav" && server.libraryEntries.length) card.append(serverTabs(server, ui));

    const actions = element("div", "action-row");
    actions.append(
      sourceActionButton("servers", server.id, ui, {
        action: "sync",
        label: "Sync now",
        busyText: "Syncing…",
        disabled: !server.enabled,
        onClick: () => syncServer(server),
      }),
      sourceActionButton("servers", server.id, ui, {
        action: "check",
        label: "Check",
        busyText: "Checking…",
        onClick: () => checkServer(server),
      }),
    );
    let confirmBar = null;
    if (!server.managed) {
      const controls = sourceRemoveControls("servers", server, ui, {
        confirmText: `Remove ${server.name}?`,
        detail: "Its titles leave Velvet. Nothing changes on the server.",
      });
      actions.append(controls.removeBtn);
      confirmBar = controls.confirmBar;
    }
    card.append(actions);
    if (confirmBar) card.append(confirmBar);
  }

  function pluginDetailRows(plugin) {
    const rows = element("dl", "source-facts");
    const add = (term, value, mono = true) => {
      rows.append(element("dt", "source-fact-term", term), element("dd", mono ? "source-fact-value source-mono" : "source-fact-value", value));
    };
    add("Can reach", plugin.hosts.length ? plugin.hosts.join("  ·  ") : "No network access", plugin.hosts.length > 0);
    if (plugin.abi) add("Interface", plugin.abi);
    add("File", plugin.filename);
    return rows;
  }

  function populatePluginCard(card, plugin, ui) {
    const pill = plugin.loaded ? null : { label: "Not loaded", tone: "warn" };
    card.dataset.configured = String(plugin.loaded);
    const sub = plugin.version ? `${plugin.id} · v${plugin.version}` : plugin.id;
    card.append(sourceCardHead({ name: plugin.name, tags: plugin.roles.map(pluginRoleLabel), sub, pill }));
    if (!plugin.loaded) {
      card.append(element("p", "slot-desc", "The file is on your brain but didn’t load. Reinstall it, or check the brain’s log on the host."));
    }
    card.append(pluginDetailRows(plugin));
    const actions = element("div", "action-row");
    const controls = sourceRemoveControls("plugins", plugin, ui, {
      confirmText: `Remove ${plugin.name}?`,
      detail: "The brain reloads its plugins right away.",
    });
    actions.append(controls.removeBtn);
    card.append(actions);
    if (controls.confirmBar) card.append(controls.confirmBar);
  }

  function populateSourceCard(key, card, item) {
    const src = sources[key];
    const ui = getSourceUi(key, item.id);
    const unmSig = key === "libraries" && ui.unmatched
      ? [
        ui.unmatched.open,
        ui.unmatched.loading,
        ui.unmatched.error,
        ui.unmatched.moreError,
        ui.unmatched.items,
        ui.unmatched.next,
        ui.unmatched.editingId,
        ui.unmatched.invalidDraft,
        ui.unmatched.searching,
        ui.unmatched.searchResults,
        ui.unmatched.searchError,
        ui.unmatched.savingId,
        ui.unmatched.matchFeedback,
        tvName(),
      ]
      : null;
    const signature = JSON.stringify([item, ui.busy, ui.confirmRemove, ui.feedback, unmSig, key === "libraries" ? [src.data.configWritable, src.data.os] : null]);
    if (src.signatures.get(card) === signature) return;
    src.signatures.set(card, signature);
    const active = document.activeElement;
    let savedInputFocus = null;
    if (active && card.contains(active)) {
      if (active.id && (active.tagName === "INPUT" || active.tagName === "TEXTAREA")) {
        savedInputFocus = {
          id: active.id,
          start: typeof active.selectionStart === "number" ? active.selectionStart : null,
          end: typeof active.selectionEnd === "number" ? active.selectionEnd : null,
        };
      } else if (active.dataset?.action) {
        ui.focusAction = active.dataset.action;
      }
    }
    ui.buttons = {};
    card.replaceChildren();
    if (key === "libraries") populateLibraryCard(card, item, ui);
    else if (key === "servers") populateServerCard(card, item, ui);
    else populatePluginCard(card, item, ui);
    const fb = buildFeedbackNode(ui.feedback, `${key}-${item.id}`);
    if (fb) card.append(fb);
    if (key === "libraries" && ui.unmatched?.focusMatchInput && ui.unmatched.editingId) {
      ui.unmatched.focusMatchInput = false;
      const targetInput = document.getElementById?.(`unmatched-match-${ui.unmatched.editingId}`);
      if (targetInput && card.contains(targetInput)) {
        targetInput.focus?.({ preventScroll: true });
        return;
      }
    }
    if (savedInputFocus) {
      const restored = document.getElementById?.(savedInputFocus.id);
      if (restored && card.contains(restored) && !restored.disabled) {
        restored.focus?.({ preventScroll: true });
        if (savedInputFocus.start !== null && savedInputFocus.end !== null && typeof restored.setSelectionRange === "function") {
          try { restored.setSelectionRange(savedInputFocus.start, savedInputFocus.end); } catch {}
        }
        return;
      }
    }
    restoreSourceFocus(card, ui);
  }

  function rerenderSourceCard(key, id) {
    const item = findSourceItem(key, id);
    const card = sources[key].cards.get(id);
    if (!item || !card) {
      renderSource(key);
      return;
    }
    populateSourceCard(key, card, item);
  }

  /* --- Add forms --- */

  function sourceFormShell(key, { title, desc, addLabel }) {
    const card = element("article", "slot-card source-add");
    const head = element("div", "slot-head");
    const titleCol = element("div", "slot-title-col");
    titleCol.append(element("h4", "slot-name", title), element("p", "slot-desc", desc));
    head.append(titleCol);
    const addRow = element("div", "action-row");
    const addBtn = element("button", "btn-secondary btn-compact", addLabel);
    addBtn.type = "button";
    addRow.append(addBtn);
    const limitNote = element("p", "slot-desc");
    limitNote.hidden = true;
    const form = element("form", "secret-form");
    form.noValidate = true;
    form.hidden = true;
    const feedback = element("div", "source-form-feedback");
    card.append(head, addRow, limitNote, form);
    addBtn.addEventListener("click", () => {
      haptic(6);
      const f = sources[key].form;
      f.open = true;
      f.feedback = null;
      updateSourceForm(key);
      sources[key].dom.add.firstInput?.focus();
    });
    return { card, addRow, addBtn, limitNote, form, feedback, feedbackFor: undefined, testFor: undefined };
  }

  function sourceFormActions(key, { primary, secondary = null, onSecondary = null }) {
    const actions = element("div", "action-row");
    const save = element("button", "btn-primary", primary);
    save.type = "submit";
    const check = secondary ? element("button", "btn-secondary", secondary) : null;
    if (check) {
      check.type = "button";
      check.addEventListener("click", () => {
        haptic();
        onSecondary();
      });
    }
    const cancel = element("button", "btn-ghost", "Cancel");
    cancel.type = "button";
    cancel.addEventListener("click", () => {
      haptic(6);
      const f = sources[key].form;
      f.gen += 1;
      f.open = false;
      f.busy = null;
      f.feedback = null;
      f.test = null;
      f.testKey = null;
      clearSourceInputs(key, { all: true });
      updateSourceForm(key);
      sources[key].dom.add.addBtn.focus();
    });
    actions.append(...[save, check, cancel].filter(Boolean));
    return { actions, save, check, cancel };
  }

  function buildLibraryAddCard() {
    const shell = sourceFormShell("libraries", {
      title: "Add a folder",
      desc: "Movies, shows or home videos already on a drive your brain can see.",
      addLabel: "Add folder",
    });
    const form = sources.libraries.form;
    const name = sourceField({ id: "library-name", label: "Name", placeholder: "Movies", maxLength: SOURCE_NAME_MAX });
    const path = sourceField({ id: "library-path", label: "Folder on the brain", placeholder: libraryPathPlaceholder("other"), mono: true });
    path.input.setAttribute("aria-describedby", "library-path-help");
    const pathHelp = element("p", "slot-desc");
    pathHelp.id = "library-path-help";
    pathHelp.textContent = "The full path as the brain sees it, not this phone.";
    const kind = segmentedControl({
      id: "library-kind",
      label: "What’s inside",
      options: LIBRARY_KINDS,
      value: form.kind,
      onChange: (value) => { form.kind = value; },
    });

    const advanced = element("details", "source-advanced");
    const advSummary = element("summary", "source-advanced-summary", "Removable drive");
    const removableRow = element("label", "source-check-row");
    const removable = element("input", "source-checkbox");
    removable.type = "checkbox";
    removable.id = "library-removable";
    removableRow.append(removable, element("span", "", "This folder is on a drive that gets unplugged"));
    const sentinel = sourceField({ id: "library-sentinel", label: "Marker file (optional)", placeholder: ".velvet-library", mono: true, maxLength: 255 });
    const sentinelHelp = element("p", "slot-desc", "A file at the top of the folder that proves the right drive is plugged in. Velvet waits for it instead of marking titles missing.");
    advanced.append(advSummary, removableRow, sentinel.group, sentinelHelp);

    const actions = sourceFormActions("libraries", { primary: "Test folder" });
    const testSlot = element("div", "source-test");
    testSlot.hidden = true;
    shell.form.append(path.group, pathHelp, name.group, kind.wrap, advanced, actions.actions, testSlot, shell.feedback);

    const invalidateTest = () => {
      path.input.removeAttribute("aria-invalid");
      if (form.testKey && form.testKey !== libraryTestKey()) {
        form.test = null;
        form.testKey = null;
        updateSourceForm("libraries");
      }
    };
    path.input.addEventListener("input", invalidateTest);
    sentinel.input.addEventListener("input", invalidateTest);
    removable.addEventListener("change", invalidateTest);
    shell.form.addEventListener("submit", (event) => {
      event.preventDefault?.();
      haptic();
      submitLibraryForm();
    });
    return {
      ...shell,
      ...actions,
      name: name.input,
      path: path.input,
      removable,
      sentinel: sentinel.input,
      kind,
      advanced,
      testSlot,
      firstInput: path.input,
      secretInputs: [],
      plainInputs: [name.input, path.input, sentinel.input],
    };
  }

  function libraryTestKey() {
    const add = sources.libraries.dom?.add;
    if (!add) return null;
    return JSON.stringify([add.path.value.trim(), add.removable.checked === true, add.sentinel.value.trim()]);
  }

  function buildServerAddCard() {
    const shell = sourceFormShell("servers", {
      title: "Add a media server",
      desc: "Play what’s already on your Jellyfin, Emby, Plex or WebDAV server.",
      addLabel: "Add server",
    });
    const form = sources.servers.form;
    const kind = segmentedControl({
      id: "server-kind",
      label: "Server",
      options: SERVER_KINDS,
      value: form.kind,
      onChange: (value) => {
        form.kind = value;
        form.feedback = null;
        form.test = null;
        clearSourceInputs("servers");
        updateSourceForm("servers");
      },
    });
    const name = sourceField({ id: "server-name", label: "Name (optional)", placeholder: "Uses the server’s own name", maxLength: SOURCE_NAME_MAX });
    const url = sourceField({ id: "server-url", label: "Server link", type: "url", placeholder: "https://media.example.com", mono: true, inputMode: "url" });
    const username = sourceField({ id: "server-username", label: "Username" });
    const password = sourceField({ id: "server-password", label: "Password", type: "password", secret: true });
    const token = sourceField({ id: "server-token", label: "API key", type: "password", secret: true });
    const tokenToggle = element("button", "text-button compact-link source-token-toggle");
    tokenToggle.type = "button";
    tokenToggle.addEventListener("click", () => {
      haptic(6);
      form.useToken = !form.useToken;
      form.feedback = null;
      form.test = null;
      clearSourceInputs("servers");
      updateSourceForm("servers");
      (form.useToken ? token.input : username.input).focus();
    });
    const credHelp = element("p", "slot-desc");
    credHelp.id = "server-cred-help";
    const lanHelp = hostCommandLine(
      "Servers on your home network (http://192.168…) are added on the brain host with ",
      "velvet-brain adapter add <id> --kind <kind> --url <link> --allow-private-network",
      ".",
    );
    const actions = sourceFormActions("servers", { primary: "Save & Verify", secondary: "Test connection", onSecondary: testServerForm });
    const testSlot = element("div", "source-test");
    testSlot.hidden = true;
    shell.form.append(kind.wrap, name.group, url.group, username.group, password.group, token.group, tokenToggle, credHelp, lanHelp, actions.actions, testSlot, shell.feedback);
    for (const input of [url.input, username.input, password.input, token.input]) {
      input.addEventListener("input", () => {
        input.removeAttribute("aria-invalid");
        if (form.test) {
          form.test = null;
          updateSourceForm("servers");
        }
      });
    }
    shell.form.addEventListener("submit", (event) => {
      event.preventDefault?.();
      haptic();
      saveServerForm();
    });
    return {
      ...shell,
      ...actions,
      kind,
      name: name.input,
      url: url.input,
      username: username.input,
      password: password.input,
      token: token.input,
      usernameGroup: username.group,
      passwordGroup: password.group,
      tokenGroup: token.group,
      tokenLabel: token.label,
      tokenToggle,
      credHelp,
      testSlot,
      firstInput: url.input,
      secretInputs: [password.input, token.input],
      plainInputs: [name.input, url.input, username.input],
    };
  }

  function buildPluginAddCard() {
    const shell = sourceFormShell("plugins", {
      title: "Install a plugin",
      desc: "A Velvet Wasm component from a publisher you trust.",
      addLabel: "Install plugin",
    });
    const url = sourceField({ id: "plugin-url", label: "Download link", type: "url", placeholder: "https://…/plugin.component.wasm", mono: true, inputMode: "url" });
    const sha = sourceField({ id: "plugin-sha256", label: "SHA-256", placeholder: "64 hex characters", mono: true, maxLength: 80 });
    sha.input.setAttribute("aria-describedby", "plugin-sha-help");
    const help = element("div", "addon-help");
    const shaHelp = element("p", "slot-desc", "The brain checks the download against this digest before anything runs. Leave it blank only if the publisher hosts a SHA256SUMS.txt next to the file.");
    shaHelp.id = "plugin-sha-help";
    help.append(
      shaHelp,
      element("p", "slot-desc", "Plugins run sandboxed and can only reach the hosts they declare, listed on each card after install."),
      hostCommandLine("Files on the brain itself install with ", "velvet-brain plugin install <file>", " on the host."),
    );
    const actions = sourceFormActions("plugins", { primary: "Verify & install" });
    for (const input of [url.input, sha.input]) input.addEventListener("input", () => input.removeAttribute("aria-invalid"));
    shell.form.append(url.group, sha.group, help, actions.actions, shell.feedback);
    shell.form.addEventListener("submit", (event) => {
      event.preventDefault?.();
      haptic();
      installPluginForm();
    });
    return { ...shell, ...actions, url: url.input, sha: sha.input, firstInput: url.input, secretInputs: [], plainInputs: [url.input, sha.input] };
  }

  function sourceAtLimit(key) {
    const data = sources[key].data;
    if (!data) return false;
    if (key === "servers") return data.servers.length >= data.max;
    if (key === "plugins") return data.builtin.length + data.installed.length >= data.max;
    return false;
  }

  function swapFormFeedback(key) {
    const add = sources[key].dom.add;
    const fb = sources[key].form.feedback;
    if (add.feedbackFor === fb) return;
    add.feedbackFor = fb;
    const node = buildFeedbackNode(fb, `${key}-form`);
    add.feedback.replaceChildren(...(node ? [node] : []));
  }

  function updateSourceForm(key) {
    const src = sources[key];
    const add = src.dom?.add;
    if (!add) return;
    const form = src.form;
    const busy = form.busy;
    const atLimit = sourceAtLimit(key);
    add.addRow.hidden = form.open;
    add.addBtn.disabled = atLimit;
    add.form.hidden = !form.open;
    add.limitNote.hidden = !atLimit;
    if (atLimit) {
      setText(add.limitNote, key === "servers"
        ? `Your brain holds up to ${src.data.max} media servers. Remove one to add another.`
        : `Your brain holds up to ${src.data.max} plugins. Remove one to install another.`);
    }
    add.cancel.disabled = Boolean(busy);

    if (key === "libraries") {
      const passed = Boolean(form.test && form.testKey === libraryTestKey() && form.test.status !== "blocked");
      const label = passed ? "Add folder" : "Test folder";
      add.save.disabled = Boolean(busy);
      add.save.dataset.step = passed ? "add" : "test";
      busyLabel(add.save, Boolean(busy), busy === "saving" ? "Adding…" : "Testing…", label);
      add.path.placeholder = libraryPathPlaceholder(src.data?.os);
      if (add.testFor !== form.test) {
        add.testFor = form.test;
        add.testSlot.hidden = !form.test;
        add.testSlot.replaceChildren(...(form.test ? [buildDiagnosticPanel(form.test, src.data?.os || form.test.os)] : []));
      }
    } else if (key === "servers") {
      const kind = form.kind;
      const jellyfin = kind === "jellyfin" || kind === "emby";
      const passwordMode = jellyfin && !form.useToken;
      add.usernameGroup.hidden = !(passwordMode || kind === "webdav");
      add.passwordGroup.hidden = !(passwordMode || kind === "webdav");
      add.tokenGroup.hidden = !(kind === "plex" || (jellyfin && form.useToken));
      setText(add.tokenLabel, kind === "plex" ? "Plex token" : "API key");
      add.tokenToggle.hidden = !jellyfin;
      setText(add.tokenToggle, form.useToken ? "Sign in with a password instead" : "Use an API key instead");
      const help = kind === "plex"
        ? "In Plex Web, open any title’s ⋯ menu, choose Get Info, then View XML. The link ends in X-Plex-Token=…"
        : kind === "webdav"
          ? "Leave both blank if the share is public. They’re stored on your brain and never shown again."
          : passwordMode
            ? `Your password is traded for a sign-in token and never stored. ${kind === "emby" ? "Emby" : "Jellyfin"} checks it when you save.`
            : `Create a key in ${kind === "emby" ? "Emby" : "Jellyfin"}’s dashboard under API Keys. It stays on your brain.`;
      setText(add.credHelp, help);
      // A Jellyfin/Emby password can only be checked by signing in, which is what Save does.
      add.check.hidden = passwordMode;
      add.save.disabled = Boolean(busy) || atLimit;
      add.check.disabled = Boolean(busy);
      busyLabel(add.save, busy === "saving", passwordMode ? "Signing in…" : "Verifying…", passwordMode ? "Sign in & Verify" : "Save & Verify");
      busyLabel(add.check, busy === "checking", "Testing…", "Test connection");
      add.url.placeholder = kind === "webdav" ? "https://files.example.com/dav/movies" : "https://media.example.com";
      if (add.testFor !== form.test) {
        add.testFor = form.test;
        add.testSlot.hidden = !form.test;
        add.testSlot.replaceChildren(...(form.test ? [buildServerTestNode(form.test)] : []));
      }
    } else {
      add.save.disabled = Boolean(busy) || atLimit;
      busyLabel(add.save, busy === "installing", "Verifying…", "Verify & install");
    }
    swapFormFeedback(key);
  }

  function buildServerTestNode(res) {
    if (res.valid) {
      const found = res.server_name ? `Found “${res.server_name}”` : "This server answered";
      const hintParts = [res.server_version ? `Version ${res.server_version}` : null];
      if (res.libraries.length) hintParts.push(`Libraries: ${res.libraries.join(", ")}`);
      const hint = [res.warning, ...hintParts].filter(Boolean).join(" · ") || null;
      return buildFeedbackNode({ state: res.warning ? "warn" : "ok", message: found, hint }, "servers-test");
    }
    const hint = res.status === "unreachable"
      ? "Check that the server is online and reachable from your brain."
      : (/size cap|safety limit|unexpected response/i.test(res.problem || "")
        ? "The server answered, but its response hit a Velvet safety or format limit."
        : "Check the link and sign-in.");
    return buildFeedbackNode({ state: "error", message: res.problem || "That server didn’t accept the connection.", hint }, "servers-test");
  }

  /* --- Sections --- */

  function populateSourceLocked(card, key) {
    const pinLocked = isParentalPinRequiredError(sources[key].locked);
    const unlock = element("button", "btn-secondary btn-compact", pinLocked ? "Unlock with Guardian PIN" : "Unlock");
    unlock.type = "button";
    unlock.addEventListener("click", () => {
      haptic(6);
      if (pinLocked) unlockSetupWithParentalPin(sources[key].locked);
      else if (sources[key].locked) requestSetupUnlock(sources[key].locked);
    });
    const row = element("div", "action-row");
    row.append(unlock);
    const what = key === "libraries" ? "Local folders" : key === "servers" ? "Media servers" : "Plugins";
    card.replaceChildren(element("p", "slot-desc", pinLocked
      ? `${what} need the Guardian PIN to view or change.`
      : `${what} need a setup token to view or change.`), row);
  }

  function ensureSourceSection(key) {
    const src = sources[key];
    if (src.dom) return src.dom.section;
    const meta = {
      libraries: ["Local Libraries", "Folders on your brain"],
      servers: ["Media Servers", "Jellyfin, Emby, Plex & WebDAV"],
      plugins: ["Plugins", "Sandboxed Wasm components"],
    }[key];
    const section = element("section", "setup-section source-section");
    section.id = `${key}-section`;
    section.dataset.source = key;
    section.hidden = true;
    const alert = element("div", "inline-alert");
    alert.setAttribute("role", "alert");
    alert.hidden = true;
    const locked = element("article", "slot-card");
    locked.hidden = true;
    const notice = element("div", "source-notice");
    notice.hidden = true;
    const list = element("div", "source-list");
    const add = key === "libraries" ? buildLibraryAddCard() : key === "servers" ? buildServerAddCard() : buildPluginAddCard();
    add.card.hidden = true;
    section.append(sourceSectionHead(meta[0], meta[1]), alert, locked, notice, list, add.card);
    src.dom = { section, alert, locked, notice, list, add, noticeFor: undefined };
    return section;
  }

  function ensureSourceSections() {
    return SOURCE_KEYS.map((key) => ensureSourceSection(key));
  }

  function populateSourceNotice(key) {
    const src = sources[key];
    const dom = src.dom;
    if (key === "libraries") {
      const readOnly = src.data && !src.data.configWritable;
      const sig = readOnly ? "ro" : "";
      if (dom.noticeFor === sig) return;
      dom.noticeFor = sig;
      dom.notice.hidden = !readOnly;
      dom.notice.replaceChildren(...(readOnly ? [(() => {
        const card = element("article", "slot-card");
        card.append(
          element("p", "slot-desc", "This brain isn’t running from a velvet.toml file, so folders can’t be changed from your phone."),
          hostCommandLine("Add one on the brain host with ", "velvet-brain library add <path>", "."),
        );
        return card;
      })()] : []));
      return;
    }
    if (key === "plugins") {
      const builtin = src.data?.builtin || [];
      const sig = JSON.stringify(builtin);
      if (dom.noticeFor === sig) return;
      dom.noticeFor = sig;
      dom.notice.hidden = builtin.length === 0;
      if (!builtin.length) {
        dom.notice.replaceChildren();
        return;
      }
      const details = element("details", "panel setup-optional source-builtin");
      const summary = element("summary", "setup-optional-summary");
      const left = element("span", "setup-optional-left");
      left.append(
        element("span", "setup-optional-title", "Built-in plugins"),
        element("span", "setup-optional-meta", builtin.map((p) => p.name).join(", ")),
      );
      summary.append(left);
      const listNode = element("div", "setup-optional-list");
      for (const plugin of builtin) {
        const card = element("article", "slot-card");
        const sub = plugin.version ? `${plugin.id} · v${plugin.version}` : plugin.id;
        card.append(
          sourceCardHead({ name: plugin.name, tags: plugin.roles.map(pluginRoleLabel), sub, pill: plugin.loaded ? null : { label: "Not loaded", tone: "warn" } }),
          pluginDetailRows(plugin),
        );
        listNode.append(card);
      }
      listNode.append(element("p", "slot-desc", "Built-in plugins update with the brain and can’t be removed here."));
      details.append(summary, listNode);
      dom.notice.replaceChildren(details);
      return;
    }
    dom.notice.hidden = true;
  }

  function populateSource(key) {
    const src = sources[key];
    const dom = src.dom;
    if (!dom) return;
    const visible = !src.unsupported && Boolean(src.data || src.locked || src.error);
    dom.section.hidden = !visible;
    renderInlineAlert(dom.alert, visible ? src.error?.message || null : null, src.error?.hint || null);
    dom.locked.hidden = !(visible && src.locked);
    if (!dom.locked.hidden) populateSourceLocked(dom.locked, key);
    const ready = visible && Boolean(src.data);
    dom.add.card.hidden = !ready || (key === "libraries" && !src.data.configWritable);
    if (!ready) {
      dom.notice.hidden = true;
      dom.noticeFor = undefined;
      if (src.order) {
        dom.list.replaceChildren();
        src.cards.clear();
        src.order = "";
      }
      return;
    }
    populateSourceNotice(key);
    const items = sourceItems(key);
    const wanted = new Set(items.map((item) => item.id));
    for (const id of [...src.cards.keys()]) {
      if (!wanted.has(id)) src.cards.delete(id);
    }
    const cards = items.map((item) => {
      let card = src.cards.get(item.id);
      if (!card) {
        card = element("article", `slot-card source-card source-card-${key}`);
        card.dataset.id = item.id;
        src.cards.set(item.id, card);
      }
      return card;
    });
    // Reattach only when the set or order changes, so focus inside a card holds.
    const order = items.map((item) => item.id).join("\n");
    if (order !== src.order) {
      dom.list.replaceChildren(...cards);
      src.order = order;
    }
    items.forEach((item, index) => populateSourceCard(key, cards[index], item));
    updateSourceForm(key);
  }

  function renderSource(key) {
    populateSource(key);
  }

  function populateSourceSections() {
    for (const key of SOURCE_KEYS) populateSource(key);
  }

  /* --- Local library actions --- */

  function libraryAddRequest() {
    const add = sources.libraries.dom.add;
    const sentinel = add.sentinel.value.trim();
    return {
      path: add.path.value.trim(),
      name: add.name.value.trim().slice(0, SOURCE_NAME_MAX),
      kind: sources.libraries.form.kind,
      removable: add.removable.checked === true,
      sentinel: sentinel || null,
    };
  }

  async function submitLibraryForm() {
    const src = sources.libraries;
    const form = src.form;
    const add = src.dom.add;
    if (form.busy) return;
    const req = libraryAddRequest();
    if (!req.path) {
      form.feedback = { state: "error", message: "Type the folder’s path on the brain first." };
      add.path.setAttribute("aria-invalid", "true");
      updateSourceForm("libraries");
      add.path.focus();
      return;
    }
    const passed = form.test && form.testKey === libraryTestKey() && form.test.status !== "blocked";
    if (passed) return addLibrary(req);
    return testLibrary(req);
  }

  async function testLibrary(req) {
    const src = sources.libraries;
    const form = src.form;
    const gen = form.gen;
    const key = libraryTestKey();
    form.busy = "testing";
    form.feedback = null;
    form.test = null;
    form.testKey = null;
    updateSourceForm("libraries");
    try {
      const body = { path: req.path, removable: req.removable };
      if (req.sentinel) body.sentinel = req.sentinel;
      const res = await apiJson(`${SOURCE_PATHS.libraries}/test`, { method: "POST", body, timeoutMs: 15000 });
      if (gen !== form.gen) return;
      form.test = toDiagnostic(res);
      form.testKey = key;
      haptic(form.test.status === "blocked" ? 18 : 12);
      if (form.test.status !== "blocked" && !src.dom.add.name.value.trim()) {
        const leaf = req.path.replace(/[\\/]+$/, "").split(/[\\/]/).pop();
        if (leaf) src.dom.add.name.value = leaf.slice(0, SOURCE_NAME_MAX);
      }
      if (form.test.status === "blocked") src.dom.add.path.setAttribute("aria-invalid", "true");
    } catch (err) {
      if (gen !== form.gen) return;
      if (isSourceRouteMissing(err)) {
        form.busy = null;
        src.unsupported = true;
        renderSource("libraries");
        return;
      }
      if (!requestSetupUnlock(err)) {
        form.feedback = sourceErrorFeedback(err, "Couldn’t test this folder.");
        if (err.code === "INVALID_LIBRARY" || err.status === 422) src.dom.add.path.setAttribute("aria-invalid", "true");
      }
    }
    form.busy = null;
    updateSourceForm("libraries");
    if (form.test && form.test.status !== "blocked") src.dom.add.save.focus();
  }

  async function addLibrary(req) {
    const src = sources.libraries;
    const form = src.form;
    const gen = form.gen;
    form.busy = "saving";
    form.feedback = null;
    updateSourceForm("libraries");
    try {
      const body = { name: req.name || req.path.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || "Library", path: req.path, kind: req.kind, removable: req.removable };
      if (req.sentinel) body.sentinel = req.sentinel;
      const res = await apiJson(SOURCE_PATHS.libraries, { method: "POST", body, timeoutMs: 20000 });
      const info = toLibraryInfo(res?.library);
      if (info && src.data) {
        const index = src.data.libraries.findIndex((l) => l.id === info.id);
        if (index >= 0) src.data.libraries[index] = info;
        else src.data.libraries.push(info);
        const ui = getSourceUi("libraries", info.id);
        ui.watchScan = info.enabled;
        ui.feedback = { state: "ok", message: `${info.name} added`, hint: info.enabled ? "Scanning it now. Titles appear as they’re matched." : null };
      }
      if (gen === form.gen) {
        form.open = false;
        form.busy = null;
        form.test = null;
        form.testKey = null;
        clearSourceInputs("libraries", { all: true });
      }
      haptic(14);
      toast(`${info?.name || "Folder"} added`);
      renderSource("libraries");
      const newBtn = info ? getSourceUi("libraries", info.id).buttons.rescan : null;
      (newBtn && !newBtn.disabled ? newBtn : src.dom.add.addBtn).focus();
      if (res?.setup_completed) loadSetupStatus({ silent: true });
      startLibraryPoll();
    } catch (err) {
      if (gen !== form.gen) return;
      form.busy = null;
      if (isSourceRouteMissing(err)) {
        src.unsupported = true;
        renderSource("libraries");
        return;
      }
      if (!requestSetupUnlock(err)) {
        form.feedback = sourceErrorFeedback(err, "Couldn’t add this folder.");
        // The folder changed under us or a policy check failed: make the viewer test again.
        form.test = null;
        form.testKey = null;
        if (err.code === "CONFIG_NOT_FILE_BACKED") loadSource("libraries");
      }
      updateSourceForm("libraries");
    }
  }

  /** Change one library setting from its card. The brain rescans when it has to. */
  /** Whether the brain took the change. */
  async function patchLibrary(lib, { action, body, rescans, done, failed }) {
    const ui = getSourceUi("libraries", lib.id);
    if (ui.busy) return false;
    let saved = false;
    ui.busy = action;
    ui.focusAction = action;
    ui.confirmRemove = false;
    ui.feedback = null;
    rerenderSourceCard("libraries", lib.id);
    try {
      const res = await apiJson(`${SOURCE_PATHS.libraries}/${encodeURIComponent(lib.id)}`, { method: "PATCH", body, timeoutMs: 15000 });
      saved = true;
      const info = toLibraryInfo(res?.library);
      const data = sources.libraries.data;
      if (info && data) {
        const index = data.libraries.findIndex((l) => l.id === lib.id);
        if (index >= 0) data.libraries[index] = info;
      }
      ui.busy = null;
      ui.watchScan = rescans;
      haptic(10);
      toast(done);
      if (rescans) startLibraryPoll();
    } catch (err) {
      ui.busy = null;
      if (!requestSetupUnlock(err)) {
        ui.feedback = sourceErrorFeedback(err, failed);
        if (err.code === "LIBRARY_NOT_FOUND") loadSource("libraries");
      }
    }
    rerenderSourceCard("libraries", lib.id);
    return saved;
  }

  function toggleLibrary(lib) {
    const next = !lib.enabled;
    return patchLibrary(lib, {
      action: "toggle",
      body: { enabled: next },
      rescans: next,
      done: next ? `${lib.name} is on` : `${lib.name} is off`,
      failed: next ? `Couldn’t turn on ${lib.name}.` : `Couldn’t turn off ${lib.name}.`,
    });
  }

  function toggleLibraryNfo(lib) {
    const next = !lib.preferNfo;
    return patchLibrary(lib, {
      action: "nfo",
      body: { nfo_precedence: next ? "prefer_nfo" : "fallback" },
      rescans: true,
      done: next ? `${lib.name} uses its .nfo details` : `${lib.name} uses TMDb details`,
      failed: `Couldn’t change ${lib.name}.`,
    });
  }

  async function toggleLibraryTab(lib) {
    const next = !lib.ownTab;
    const saved = await patchLibrary(lib, {
      action: "tab",
      body: { own_tab: next },
      rescans: false,
      done: next ? `${lib.name} has its own tab` : lib.kind === "videos" ? `${lib.name} is under Collections` : `${lib.name} is back with your other titles`,
      failed: `Couldn’t change ${lib.name}.`,
    });
    if (saved) invalidateBrowseShelves();
  }

  async function rescanLibrary(lib) {
    const ui = getSourceUi("libraries", lib.id);
    if (ui.busy) return;
    ui.busy = "rescan";
    ui.focusAction = "rescan";
    ui.confirmRemove = false;
    ui.feedback = null;
    rerenderSourceCard("libraries", lib.id);
    try {
      const res = await apiJson(`${SOURCE_PATHS.libraries}/${encodeURIComponent(lib.id)}/rescan`, { method: "POST", timeoutMs: 15000 });
      ui.busy = null;
      const state = cleanText(res?.state) || "queued";
      const current = findSourceItem("libraries", lib.id);
      if (current) current.scan.state = state === "running" ? "running" : "queued";
      ui.watchScan = true;
      ui.feedback = {
        state: "info",
        message: res?.coalesced ? "Already scanning. Velvet will include this folder." : state === "running" ? "Rescanning…" : "Rescan queued",
        hint: "Counts update here as files are matched.",
      };
      haptic(10);
      startLibraryPoll();
    } catch (err) {
      ui.busy = null;
      if (!requestSetupUnlock(err)) {
        ui.feedback = sourceErrorFeedback(err, `Couldn’t rescan ${lib.name}.`);
        if (err.code === "LIBRARY_NOT_FOUND" || err.code === "LIBRARY_DISABLED") loadSource("libraries");
      }
    }
    rerenderSourceCard("libraries", lib.id);
  }

  function libraryScanActive() {
    return sourceItems("libraries").some((l) => l.scan.state === "running" || l.scan.state === "queued");
  }

  /** Once a watched scan settles, say how it went in place of "Rescanning…". */
  function toggleLibraryUnmatched(lib) {
    const ui = getSourceUi("libraries", lib.id);
    const unm = ui.unmatched;
    unm.open = !unm.open;
    ui.focusAction = "unmatched";
    if (!unm.open) {
      unm.searchReqId += 1;
      unm.searching = false;
      unm.editingId = null;
      unm.invalidDraft = false;
      unm.focusMatchInput = false;
      unm.matchFeedback = null;
      unm.searchResults = [];
      unm.searchError = null;
      rerenderSourceCard("libraries", lib.id);
      return;
    }
    loadLibraryUnmatched(lib);
  }

  async function loadLibraryUnmatched(lib, { after = null } = {}) {
    const ui = getSourceUi("libraries", lib.id);
    const unm = ui.unmatched;
    const reqId = ++unm.reqId;
    unm.loading = true;
    if (after) {
      unm.moreError = null;
    } else {
      unm.error = null;
      unm.moreError = null;
      unm.items = [];
      unm.next = null;
    }
    rerenderSourceCard("libraries", lib.id);
    try {
      const params = new URLSearchParams({ library_id: lib.id, limit: "50" });
      if (after) params.set("after", after);
      const data = await apiJson(`/api/v1/local/unmatched?${params}`, {
        includeSetupToken: false,
        timeoutMs: 12000,
      });
      if (reqId !== unm.reqId) return;
      const incoming = (Array.isArray(data?.items) ? data.items : []).map(toUnmatchedFileInfo).filter(Boolean);
      unm.items = after ? [...unm.items, ...incoming] : incoming;
      unm.next = cleanText(data?.next);
    } catch (err) {
      if (reqId !== unm.reqId) return;
      const failure = { message: err?.detail || "Couldn’t load unmatched files.", hint: err?.hint || null };
      if (after && unm.items.length) unm.moreError = failure;
      else unm.error = failure;
    }
    unm.loading = false;
    rerenderSourceCard("libraries", lib.id);
  }

  async function searchCatalogForUnmatched(lib, item, rawQuery) {
    const ui = getSourceUi("libraries", lib.id);
    const unm = ui.unmatched;
    const query = String(rawQuery ?? "").trim();
    if (!query || unm.searching) return;
    const reqId = ++unm.searchReqId;
    unm.searching = true;
    unm.searchError = null;
    unm.searchResults = [];
    unm.matchFeedback = null;
    rerenderSourceCard("libraries", lib.id);
    try {
      const params = new URLSearchParams({ q: query });
      params.set("kind", item.kind === "movie" ? "movie" : "tv");
      const results = await apiJson(`/api/v1/search?${params}`, {
        includeSetupToken: false,
        timeoutMs: 12000,
      });
      if (reqId !== unm.searchReqId || unm.editingId !== item.fileId) return;
      const picks = (Array.isArray(results) ? results : []).map(catalogPickMatch).filter(Boolean).slice(0, 5);
      unm.searchResults = picks;
      if (!picks.length) {
        unm.matchFeedback = {
          state: "info",
          message: `No catalog matches for “${query}”.`,
          hint: "Paste a TMDb ID, IMDb ID, or TMDb/IMDb link instead.",
        };
      }
    } catch (err) {
      if (reqId !== unm.searchReqId || unm.editingId !== item.fileId) return;
      unm.searchError = err?.detail || "Catalog search isn’t available right now. Enter a TMDb or IMDb ID directly.";
    } finally {
      if (reqId === unm.searchReqId) {
        unm.searching = false;
        rerenderSourceCard("libraries", lib.id);
      }
    }
  }

  async function saveUnmatchedMatch(lib, item, matchBody, chosenLabel = null) {
    const ui = getSourceUi("libraries", lib.id);
    const unm = ui.unmatched;
    if (unm.savingId) return;
    unm.savingId = item.fileId;
    unm.matchFeedback = null;
    rerenderSourceCard("libraries", lib.id);
    try {
      const res = await apiJson(`${SOURCE_PATHS.libraries}/files/${encodeURIComponent(item.fileId)}/match`, {
        method: "POST",
        body: matchBody,
        timeoutMs: 15000,
      });
      unm.searchReqId += 1;
      unm.searching = false;
      unm.savingId = null;
      unm.editingId = null;
      unm.draft = "";
      unm.invalidDraft = false;
      unm.focusMatchInput = false;
      unm.searchResults = [];
      unm.searchError = null;
      unm.items = unm.items.filter((entry) => entry.fileId !== item.fileId);
      const current = findSourceItem("libraries", lib.id);
      if (current && res?.counts) {
        current.counts = {
          indexed: countOf(res.counts.indexed_files) ?? current.counts.indexed,
          matched: countOf(res.counts.matched_files) ?? current.counts.matched,
          missing: countOf(res.counts.missing_files) ?? current.counts.missing,
        };
      }
      if (!unm.items.length && !unm.next) {
        unm.open = false;
      }
      haptic(12);
      toast(chosenLabel ? `Matched to ${chosenLabel}` : `Matched ${item.title}`);
      rerenderSourceCard("libraries", lib.id);
    } catch (err) {
      unm.savingId = null;
      if (!requestSetupUnlock(err)) {
        unm.matchFeedback = sourceErrorFeedback(err, `Couldn’t match ${item.title}.`);
      }
      rerenderSourceCard("libraries", lib.id);
    }
  }

  function settleLibraryScans() {
    for (const lib of sourceItems("libraries")) {
      const ui = sources.libraries.ui.get(lib.id);
      if (!ui?.watchScan || lib.scan.state === "running" || lib.scan.state === "queued") continue;
      ui.watchScan = false;
      const counts = libraryCountsLine(lib);
      if (lib.scan.lastResult === "superseded") continue;
      ui.feedback = lib.status === "online"
        ? { state: "ok", message: "Scan finished", hint: counts }
        : { state: "warn", message: "Scan finished, but the folder isn’t online.", hint: lib.diagnostic?.issue?.remediation || null };
      if (ui.unmatched?.open && lib.status === "online") {
        loadLibraryUnmatched(lib);
      }
    }
  }

  function startLibraryPoll() {
    libraryPoll.until = Date.now() + SOURCE_POLL_LIMIT_MS;
    if (!libraryPoll.timer) scheduleLibraryPoll();
  }

  function scheduleLibraryPoll() {
    clearTimeout(libraryPoll.timer);
    libraryPoll.timer = 0;
    if (!setupSheet.open || Date.now() > libraryPoll.until) return;
    libraryPoll.timer = setTimeout(async () => {
      libraryPoll.timer = 0;
      if (!setupSheet.open) return;
      await loadSource("libraries");
      const watching = [...sources.libraries.ui.values()].some((ui) => ui.watchScan);
      if (libraryScanActive() || watching) scheduleLibraryPoll();
    }, sourcePollMs);
  }

  /* --- Media server actions --- */

  function serverCredentials() {
    const add = sources.servers.dom.add;
    const kind = sources.servers.form.kind;
    const jellyfin = kind === "jellyfin" || kind === "emby";
    const creds = {};
    if ((jellyfin && !sources.servers.form.useToken) || kind === "webdav") {
      const username = add.username.value.trim();
      const password = add.password.value;
      if (username) creds.username = username;
      if (password) creds.password = password;
    } else {
      const token = add.token.value.trim();
      if (token) creds.token = token;
    }
    return creds;
  }

  function serverFormProblem() {
    const add = sources.servers.dom.add;
    const kind = sources.servers.form.kind;
    const url = add.url.value.trim();
    if (!url) return { field: add.url, message: "Paste the server’s link first." };
    let parsed = null;
    try { parsed = new URL(url); } catch { /* handled below */ }
    if (!parsed || (parsed.protocol !== "https:" && parsed.protocol !== "http:")) return { field: add.url, message: "That isn’t a valid server link." };
    if (parsed.protocol !== "https:") {
      return { field: add.url, message: "Your phone can add https:// servers only.", hint: "Home-network servers are added on the brain host (see below)." };
    }
    const jellyfin = kind === "jellyfin" || kind === "emby";
    const creds = serverCredentials();
    if (kind === "plex" && !creds.token) return { field: add.token, message: "Paste your Plex token." };
    if (jellyfin && sources.servers.form.useToken && !creds.token) return { field: add.token, message: "Paste the API key." };
    if (jellyfin && !sources.servers.form.useToken && (!creds.username || !creds.password)) {
      return { field: creds.username ? add.password : add.username, message: "Enter your username and password." };
    }
    return null;
  }

  function serverKindWire(kind) {
    return SERVER_KINDS.find((k) => k.value === kind)?.wire || "jellyfin";
  }

  async function testServerForm() {
    const src = sources.servers;
    const form = src.form;
    const add = src.dom.add;
    if (form.busy) return;
    const problem = serverFormProblem();
    if (problem) {
      form.feedback = { state: "error", message: problem.message, hint: problem.hint || null };
      problem.field.setAttribute("aria-invalid", "true");
      updateSourceForm("servers");
      problem.field.focus();
      return;
    }
    const gen = form.gen;
    form.busy = "checking";
    form.feedback = null;
    form.test = null;
    updateSourceForm("servers");
    try {
      const body = { kind: serverKindWire(form.kind), url: add.url.value.trim(), ...serverCredentials() };
      const res = await apiJson(`${SOURCE_PATHS.servers}/validate`, { method: "POST", body, timeoutMs: 25000 });
      if (gen !== form.gen) return;
      form.test = {
        valid: res?.valid === true,
        status: (cleanText(res?.status) || "").toLowerCase(),
        problem: cleanText(res?.problem),
        server_name: cleanText(res?.server_name),
        server_version: cleanText(res?.server_version),
        libraries: cleanList(res?.libraries),
        warning: cleanText(res?.warning),
      };
      if (form.test.valid && form.test.server_name && !add.name.value.trim()) add.name.value = form.test.server_name.slice(0, SOURCE_NAME_MAX);
      haptic(form.test.valid ? 12 : 18);
    } catch (err) {
      if (gen !== form.gen) return;
      if (isSourceRouteMissing(err)) {
        form.busy = null;
        src.unsupported = true;
        renderSource("servers");
        return;
      }
      if (!requestSetupUnlock(err)) {
        form.feedback = sourceErrorFeedback(err, "Couldn’t test this server.");
        if (err.code === "INVALID_ADAPTER") add.url.setAttribute("aria-invalid", "true");
      }
    }
    form.busy = null;
    updateSourceForm("servers");
  }

  async function saveServerForm() {
    const src = sources.servers;
    const form = src.form;
    const add = src.dom.add;
    if (form.busy) return;
    if (sourceAtLimit("servers")) {
      updateSourceForm("servers");
      return;
    }
    const problem = serverFormProblem();
    if (problem) {
      form.feedback = { state: "error", message: problem.message, hint: problem.hint || null };
      problem.field.setAttribute("aria-invalid", "true");
      updateSourceForm("servers");
      problem.field.focus();
      return;
    }
    const gen = form.gen;
    form.busy = "saving";
    form.feedback = null;
    updateSourceForm("servers");
    const body = { kind: serverKindWire(form.kind), url: add.url.value.trim(), validate: true, ...serverCredentials() };
    const name = add.name.value.trim().slice(0, SOURCE_NAME_MAX);
    if (name) body.name = name;
    try {
      const res = await apiJson(SOURCE_PATHS.servers, { method: "POST", body, timeoutMs: 30000 });
      // The brain has the credentials now; scrub them from the page right away.
      clearSourceInputs("servers");
      const info = toServerInfo(res?.adapter);
      if (info && src.data) {
        const index = src.data.servers.findIndex((s) => s.id === info.id);
        if (index >= 0) src.data.servers[index] = info;
        else src.data.servers.push(info);
        getSourceUi("servers", info.id).feedback = {
          state: res?.warning ? "warn" : "ok",
          message: res?.warning || (res?.validated === true ? `${info.name} added and verified` : `${info.name} added`),
          hint: res?.persisted === false ? "Saved until the brain restarts. It couldn’t be written to the brain’s secrets file." : null,
        };
      }
      if (gen === form.gen) {
        form.open = false;
        form.busy = null;
        form.test = null;
        form.useToken = false;
        clearSourceInputs("servers", { all: true });
      }
      haptic(14);
      toast(`${info?.name || "Server"} added`);
      renderSource("servers");
      const syncBtn = info ? getSourceUi("servers", info.id).buttons.sync : null;
      (syncBtn && !syncBtn.disabled ? syncBtn : add.addBtn).focus();
      loadSetupStatus({ silent: true });
      // Import its titles straight away; the card shows progress and the receipt.
      if (info?.enabled) syncServer(info);
    } catch (err) {
      if (gen !== form.gen) return;
      form.busy = null;
      clearSourceInputs("servers");
      if (isSourceRouteMissing(err)) {
        src.unsupported = true;
        renderSource("servers");
        return;
      }
      if (!requestSetupUnlock(err)) {
        form.feedback = sourceErrorFeedback(err, "Couldn’t add this server.");
        if (err.code === "INVALID_ADAPTER") add.url.setAttribute("aria-invalid", "true");
        if (err.code === "ADAPTER_LIMIT") loadSource("servers");
      }
      updateSourceForm("servers");
    }
  }

  async function syncServer(server) {
    const ui = getSourceUi("servers", server.id);
    if (ui.busy) return;
    ui.busy = "sync";
    ui.confirmRemove = false;
    rerenderSourceCard("servers", server.id);
    try {
      const res = await apiJson(`${SOURCE_PATHS.servers}/${encodeURIComponent(server.id)}/sync`, { method: "POST", timeoutMs: 180000 });
      ui.busy = null;
      ui.feedback = syncReceiptFeedback(res, server.name);
      haptic(ui.feedback.state === "error" ? 18 : 12);
      loadSource("servers");
    } catch (err) {
      ui.busy = null;
      if (!requestSetupUnlock(err)) {
        ui.feedback = sourceErrorFeedback(err, `Couldn’t sync ${server.name}.`);
        if (err.code === "ADAPTER_NOT_FOUND") loadSource("servers");
      }
    }
    rerenderSourceCard("servers", server.id);
  }

  async function checkServer(server) {
    const ui = getSourceUi("servers", server.id);
    if (ui.busy) return;
    ui.busy = "check";
    ui.focusAction = "check";
    ui.confirmRemove = false;
    ui.feedback = null;
    rerenderSourceCard("servers", server.id);
    try {
      const res = await apiJson(`${SOURCE_PATHS.servers}/validate`, { method: "POST", body: { id: server.id }, timeoutMs: 25000 });
      ui.busy = null;
      const valid = res?.valid === true;
      const current = findSourceItem("servers", server.id);
      if (current) {
        current.status = (cleanText(res?.status) || (valid ? "ok" : "invalid")).toLowerCase();
        current.problem = valid ? null : cleanText(res?.problem);
      }
      const libs = cleanList(res?.libraries);
      ui.feedback = valid
        ? { state: "ok", message: `${server.name} answered`, hint: [cleanText(res?.server_version) ? `Version ${res.server_version}` : null, libs.length ? `Libraries: ${libs.join(", ")}` : null].filter(Boolean).join(" · ") || null }
        : { state: "error", message: cleanText(res?.problem) || `${server.name} didn’t pass the check.`, hint: res?.status === "unreachable" ? "Check that the server is online and reachable from your brain." : null };
      haptic(valid ? 12 : 18);
    } catch (err) {
      ui.busy = null;
      if (!requestSetupUnlock(err)) {
        ui.feedback = sourceErrorFeedback(err, `Couldn’t check ${server.name}.`);
        if (err.code === "ADAPTER_NOT_FOUND") loadSource("servers");
      }
    }
    rerenderSourceCard("servers", server.id);
  }

  /* --- Plugin actions --- */

  async function installPluginForm() {
    const src = sources.plugins;
    const form = src.form;
    const add = src.dom.add;
    if (form.busy) return;
    const sha = normalizeSha256(add.sha.value);
    if (sha === null) {
      form.feedback = { state: "error", message: "A SHA-256 is 64 characters, 0–9 and a–f.", hint: "Copy it from the publisher’s release page." };
      add.sha.setAttribute("aria-invalid", "true");
      updateSourceForm("plugins");
      add.sha.focus();
      return;
    }
    if (sha) add.sha.value = sha;
    const urlProblem = pluginUrlProblem(add.url.value, Boolean(sha));
    if (urlProblem) {
      form.feedback = { state: "error", message: urlProblem };
      add.url.setAttribute("aria-invalid", "true");
      updateSourceForm("plugins");
      add.url.focus();
      return;
    }
    if (sourceAtLimit("plugins")) {
      updateSourceForm("plugins");
      return;
    }
    const gen = form.gen;
    form.busy = "installing";
    form.feedback = null;
    updateSourceForm("plugins");
    const body = { url: add.url.value.trim() };
    if (sha) body.sha256 = sha;
    try {
      const res = await apiJson(`${SOURCE_PATHS.plugins}/install`, { method: "POST", body, timeoutMs: 120000 });
      const installed = (Array.isArray(res?.installed) ? res.installed : []).map(toPluginInfo).filter(Boolean);
      const line = pluginVerificationLine(res);
      for (const plugin of installed) {
        getSourceUi("plugins", plugin.id).feedback = { state: "ok", message: `${plugin.name} installed`, hint: line };
      }
      if (src.data) {
        for (const plugin of installed.filter((p) => !p.bundled)) {
          const index = src.data.installed.findIndex((p) => p.id === plugin.id);
          if (index >= 0) src.data.installed[index] = plugin;
          else src.data.installed.push(plugin);
        }
      }
      if (gen === form.gen) {
        form.open = false;
        form.busy = null;
        clearSourceInputs("plugins", { all: true });
      }
      haptic(14);
      toast(installed.length === 1 ? `${installed[0].name} installed` : `${installed.length} plugins installed`);
      renderSource("plugins");
      add.addBtn.focus();
      loadSource("plugins");
      loadSetupStatus({ silent: true });
    } catch (err) {
      if (gen !== form.gen) return;
      form.busy = null;
      if (isSourceRouteMissing(err)) {
        src.unsupported = true;
        renderSource("plugins");
        return;
      }
      if (!requestSetupUnlock(err)) {
        form.feedback = sourceErrorFeedback(err, "Couldn’t install this plugin.");
        if (err.code === "CHECKSUM_MISMATCH" || (err.code === "INVALID_URL" && /sha256/i.test(err.detail || ""))) add.sha.setAttribute("aria-invalid", "true");
        else if (err.code === "INVALID_URL") add.url.setAttribute("aria-invalid", "true");
        if (err.code === "PLUGIN_LIMIT" || err.code === "ID_COLLISION") loadSource("plugins");
      }
      updateSourceForm("plugins");
    }
  }

  /* --- Shared remove --- */

  async function removeSourceItem(key, item) {
    const src = sources[key];
    const ui = getSourceUi(key, item.id);
    if (ui.busy) return;
    ui.busy = "remove";
    ui.confirmRemove = false;
    ui.feedback = null;
    rerenderSourceCard(key, item.id);
    const request = key === "servers"
      ? apiJson(SOURCE_PATHS.servers, { method: "POST", body: { id: item.id, clear: true }, timeoutMs: 15000 })
      : apiJson(`${SOURCE_PATHS[key]}/${encodeURIComponent(item.id)}`, { method: "DELETE", timeoutMs: key === "plugins" ? 30000 : 15000 });
    try {
      const res = await request;
      if (src.data) {
        if (key === "libraries") src.data.libraries = src.data.libraries.filter((l) => l.id !== item.id);
        else if (key === "servers") src.data.servers = src.data.servers.filter((s) => s.id !== item.id);
        else src.data.installed = src.data.installed.filter((p) => p.id !== item.id);
      }
      src.ui.delete(item.id);
      haptic(10);
      toast(res?.persisted === false ? `${item.name} removed until the brain restarts` : `${item.name} removed`);
      renderSource(key);
      if (!document.activeElement || document.activeElement === document.body) src.dom?.add.addBtn.focus({ preventScroll: true });
      loadSource(key);
      if (key === "libraries" && res?.needs_setup) loadSetupStatus({ silent: true });
    } catch (err) {
      ui.busy = null;
      if (isSourceRouteMissing(err)) {
        src.unsupported = true;
        renderSource(key);
        return;
      }
      if (!requestSetupUnlock(err)) {
        ui.feedback = sourceErrorFeedback(err, `Couldn’t remove ${item.name}.`);
        if (/_NOT_FOUND$|MANAGED_ON_HOST|BUNDLED|NOT_FILE_BACKED/.test(err.code || "")) loadSource(key);
      }
      rerenderSourceCard(key, item.id);
    }
  }

  const setupSourcesTestHooks = {
    sourcesView: () => sources,
    loadSourceSections,
    loadSource,
    ensureSourceSections,
    populateSourceSections,
    resetSourceForms,
    setSourcePollMs: (ms) => { sourcePollMs = ms; },
    readLibrariesResponse,
    readServersResponse,
    readPluginsResponse,
    toDiagnostic,
    libraryPill,
    libraryCountsLine,
    libraryScanLine,
    remediationTitle,
    diagnosticSummary,
    serverPill,
    serverCountsLine,
    syncReceiptFeedback,
    normalizeSha256,
    pluginUrlProblem,
    pluginVerificationLine,
    sourceErrorFeedback,
    isSourceRouteMissing,
    parseManualMatchInput,
    toUnmatchedFileInfo,
    formatFileSize,
    unmatchedEpisodeTag,
  };

  /* ---------- Live Diagnostics & TV Audio Tuning ---------- */

  function updateDeviceAudioSegmentInPlace(segment, selectedValue, busy) {
    const radios = [...(segment.children || [])].filter((el) => el.getAttribute?.("role") === "radio");
    let anyChecked = false;
    for (const btn of radios) {
      const checked = btn.dataset.audioOutput === selectedValue;
      if (checked) anyChecked = true;
      btn.setAttribute("aria-checked", String(checked));
      btn.tabIndex = checked ? 0 : -1;
      btn.disabled = busy;
    }
    if (!anyChecked && radios[0]) radios[0].tabIndex = 0;
  }

  function deviceAudioOutput(dev) {
    return dev?.profile?.audio_output ?? dev?.telemetry?.audio_output ?? dev?.audio_output ?? null;
  }

  function knownTvDevices() {
    const merged = new Map();
    for (const d of devices.values()) {
      merged.set(d.id, {
        device_id: d.id,
        name: d.name,
        model: d.model,
        online: d.online,
        profile: d.profile,
        telemetry: d.telemetry,
      });
    }
    for (const d of diagnosticsData?.devices || []) {
      if (!d?.device_id) continue;
      if (merged.has(d.device_id)) {
        const live = merged.get(d.device_id);
        if (!live.profile && d.profile) live.profile = d.profile;
        if (!live.telemetry && d.telemetry) live.telemetry = d.telemetry;
      } else if (!d.online) {
        merged.set(d.device_id, d);
      }
    }
    return [...merged.values()];
  }

  function segmentStillConnected(segment) {
    if (!segment) return false;
    if (typeof segment.isConnected === "boolean") return segment.isConnected;
    const prefsList = $("prefs-tv-audio-list");
    const diagContent = $("diag-content");
    return Boolean(
      (prefsList?.contains && prefsList.contains(segment))
      || (diagContent?.contains && diagContent.contains(segment)),
    );
  }

  function syncDeviceProfile(id, profile) {
    if (!id || !profile || typeof profile !== "object") return;
    const live = devices.get(id);
    if (live) live.profile = { ...(live.profile || {}), ...profile };
    const diagDev = diagnosticsData?.devices?.find((d) => d.device_id === id);
    if (diagDev) diagDev.profile = { ...(diagDev.profile || {}), ...profile };
  }

  function refreshActiveAudioTabIfDetached(segment) {
    if (segmentStillConnected(segment) || !setupSheet?.open) return;
    if (activeSetupTab === "prefs") renderPreferences();
    else if (activeSetupTab === "diagnostics" && diagnosticsData) renderDiagnostics();
  }

  async function updateDeviceAudioProfile(device, nextAudio, segment, feedbackNode) {
    const id = device.device_id;
    const current = deviceAudioOutput(device);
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
      const resolvedProfile = updated && typeof updated === "object" && updated.audio_output
        ? updated
        : { ...(device.profile || {}), audio_output: nextAudio };
      device.profile = resolvedProfile;
      syncDeviceProfile(id, resolvedProfile);
      const label = AUDIO_PROFILES.find((p) => p.value === nextAudio)?.label || nextAudio;
      haptic(12);
      toast(`${device.name || "TV"} audio: ${label}`);
      deviceAudioFeedback.set(id, { state: "ok", message: `Audio profile updated to ${label}.` });
      feedbackNode.dataset.state = "ok";
      feedbackNode.hidden = false;
      feedbackNode.replaceChildren(element("span", "", `Audio profile updated to ${label}.`));
    } catch (err) {
      deviceAudioBusy.delete(id);
      updateDeviceAudioSegmentInPlace(segment, current, false);
      if (!requestSetupUnlock(err)) {
        const msg = err.detail || err.message || "Could not update audio profile.";
        deviceAudioFeedback.set(id, { state: "error", message: msg, hint: err.hint || null });
        feedbackNode.dataset.state = "error";
        feedbackNode.hidden = false;
        feedbackNode.replaceChildren(element("span", "", msg));
        if (err.hint) feedbackNode.append(element("span", "slot-feedback-hint", err.hint));
      }
      refreshActiveAudioTabIfDetached(segment);
      return;
    }

    deviceAudioBusy.delete(id);
    updateDeviceAudioSegmentInPlace(segment, nextAudio, false);
    refreshActiveAudioTabIfDetached(segment);
  }

  /**
   * Quiet Brain release notice from `DiagnosticsReport.update` (same cache-only snapshot as
   * `GET /api/v1/system/update`). Null unless the Brain itself says a newer release exists;
   * pending, disabled, stale-without-update, uncomparable, and older brains stay silent.
   */
  function brainUpdateNotice(update) {
    if (!update || typeof update !== "object" || update.update_available !== true) return null;
    const clean = (v) => (typeof v === "string" ? v.trim().replace(/^v/i, "") : "");
    const latest = clean(update.latest_version);
    if (!/^[0-9A-Za-z.+-]{1,32}$/.test(latest) || latest === clean(update.current_version)) return null;
    return {
      latest,
      release: safeExternalUrl(update.release_url),
      command: "velvet-brain update",
    };
  }

  function diagUpdateNote(notice) {
    const note = element("div", "diag-update");
    note.setAttribute("role", "note");
    const head = element("div", "diag-update-head");
    const dot = element("span", "diag-update-dot");
    dot.setAttribute("aria-hidden", "true");
    head.append(dot, element("span", "diag-update-title", "Update available"), element("span", "version-tag", `v${notice.latest}`));
    if (notice.release) {
      const link = element("a", "ext-link diag-update-link");
      link.href = notice.release.href;
      link.target = "_blank";
      link.rel = "noopener noreferrer";
      link.append(element("span", "", "Release notes"), svgIcon("i-external"));
      head.append(link);
    }
    const cmdRow = element("div", "diag-update-cmd");
    const code = element("code", "", notice.command);
    code.dataset.raw = notice.command;
    const copy = element("button", "text-button compact-link", "Copy");
    copy.type = "button";
    copy.setAttribute("aria-label", `Copy ${notice.command}`);
    copy.addEventListener("click", async () => {
      haptic();
      toast((await copyText(code)) ? "Copied" : "Selected. Use your phone’s copy action.");
    });
    cmdRow.append(code, copy);
    note.append(head, element("p", "diag-update-hint", "Run on the Brain host to install it."), cmdRow);
    return note;
  }

  // Only counters, public status labels and coordinates belong here. The
  // picker line, opaque offer and supplier payload are deliberately ignored.
  function seasonCard(data) {
    if (!Array.isArray(data?.plans) || !Array.isArray(data.remembered)) return null;
    const card = element("section", "diag-card");
    card.append(element("h3", "diag-card-title", "Season playback"));
    const list = element("ul", "diag-list");
    const count = v => Number.isSafeInteger(v) && v >= 0 ? v : "–";
    const work = id => Number.isSafeInteger(id) && id > 0 ? `Work ${id}` : "Unmapped work";
    const statuses = { inspected: "Files checked", partial: "Partial list", unavailable: "Unavailable", saved: "Saved list" };
    for (const plan of data.plans.slice(0, 8)) {
      if (!plan || !Array.isArray(plan.sources)) continue;
      const item = element("li", "diag-row");
      const part = plan.season == null ? "Cour" : `S${count(plan.season)}`;
      item.append(element("h4", "diag-row-name", `${work(plan.work_id)} · ${part} E${count(plan.episode)}`));
      item.append(element("p", "diag-row-msg", airedSummary(plan)));
      if (plan.forgotten) item.append(element("p", "diag-row-hint", "Automatic pinning off"));
      for (const row of plan.sources.slice(0, 3)) {
        if (!Number.isSafeInteger(row?.index) || row.index < 0) continue;
        const status = Object.prototype.hasOwnProperty.call(statuses, row.inventory) ? statuses[row.inventory] : "Inventory unknown";
        const bits = [`Source ${row.index + 1}`, status];
        if (row.remembered) bits.push("Remembered");
        if (["inspected", "partial", "saved"].includes(row.inventory)) {
          bits.push(`${count(row.files)} files`, `${count(row.run)} in a row`, `${count(row.likely)} likely to play`);
          // A path-only play can lack a matching per-file report on this model.
          if (Number.isSafeInteger(row.played) && row.played > 0) bits.push(`${row.played} reported OK`);
        }
        for (const [units, label] of [[row.gaps, "Missing"], [row.unknown, "Unknown"], [row.missing_tracks, "Missing tracks"], [row.blocked, "Blocked"]]) {
          if (!Array.isArray(units) || !units.length) continue;
          const first = units.slice(0, 4).map(v => "E" + count(v)).join(", ");
          bits.push(`${label} ${first}${units.length > 4 ? "…" : ""}`);
        }
        item.append(element("p", "diag-row-msg", bits.join(" · ")));
      }
      list.append(item);
    }
    for (const saved of data.remembered.slice(0, 16)) {
      const pin = printRevision(saved?.work_id, saved?.expected);
      if (!pin) continue;
      const item = element("li", "diag-row");
      const top = element("div", "diag-row-top");
      const label = work(pin.workId);
      const clear = forgetButton(top, pin, async restore => {
        await loadDiagnostics();
        if (restore && setupSheet.open && activeSetupTab === "diagnostics" && document.activeElement === document.body) {
          $("tab-diagnostics").focus();
        }
      });
      clear.setAttribute("aria-label", `Forget print for ${label}`);
      top.append(element("span", "diag-row-name", `${label} · Remembered`), clear);
      item.append(top);
      list.append(item);
    }
    card.append(list.children.length ? list : element("p", "empty-note", "No recent season plans or remembered prints."));
    return card;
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
    const diagAdapters = Array.isArray(d.adapters) ? d.adapters.map(toServerInfo).filter(Boolean) : [];
    const hasProviderFault = providers.some(
      (p) => p && (p.status === "invalid" || p.status === "unreachable" ||
        (p.runtime_health && !["unknown", "healthy"].includes(p.runtime_health.state)) ||
        (!p.subscription?.stale && p.subscription?.days_remaining <= 7)),
    ) || (diagAddons || []).some((a) => a.status === "invalid" || a.status === "unreachable")
      || diagAdapters.some((a) => a.enabled && (a.status === "invalid" || a.status === "unreachable"));
    const noScrapers = d.builtin_scrapers === false && !(diagAddons || []).some(addonIsUsable);
    const derivedStatus = d.status
      || (d.needs_setup ? "needs_setup" : (hasProviderFault || noScrapers ? "degraded" : "ok"));
    const overall = formatStatusPill(
      derivedStatus === "ok" ? "healthy" : derivedStatus,
      derivedStatus === "ok",
    );
    if (derivedStatus === "ok") {
      // Stay quiet on the tab bar when Brain health is normal.
      tabBadge.hidden = true;
    } else {
      tabBadge.hidden = false;
      tabBadge.dataset.tone = overall.tone;
      setText(tabBadge, overall.label);
    }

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
    if (typeof d.ffmpeg === "string" && d.ffmpeg.trim()) {
      fact(facts, "FFmpeg", d.ffmpeg.trim());
    } else if (d.ffmpeg && typeof d.ffmpeg === "object" && (d.ffmpeg.version || typeof d.ffmpeg.available === "boolean")) {
      const available = typeof d.ffmpeg.available === "boolean" ? d.ffmpeg.available : Boolean(d.ffmpeg.version);
      fact(facts, "FFmpeg", available ? (d.ffmpeg.version || "Available") : "Not found (needed for browser playback)");
    } else {
      fact(facts, "FFmpeg", "Not found (needed for browser playback)");
    }
    if (d.lan_url) fact(facts, "LAN", d.lan_url);
    if (d.tailscale_url) {
      writeCachedAwayUrl(d.tailscale_url);
      fact(facts, "Away address", d.tailscale_url);
    }
    if (d.tailscale_name_url) fact(facts, "Away name", d.tailscale_name_url);
    fact(facts, "Auth", d.require_auth ? "Token required" : "Open LAN");
    const plugins = Array.isArray(d.plugins) ? d.plugins : [];
    fact(facts, "Plugins", `${plugins.length} loaded`);
    if (lanTelemetryData && typeof lanTelemetryData === "object") {
      const active = Number(lanTelemetryData.active_sessions ?? lanTelemetryData.active ?? 0);
      const hits = Number(lanTelemetryData.cache_hits ?? lanTelemetryData.readahead_hits ?? 0);
      fact(facts, "LAN Ignition", `${active} active${hits ? ` · ${hits} prefetch hits` : ""}`);
    }
    summaryCard.append(facts);
    const updateNotice = brainUpdateNotice(d.update);
    if (updateNotice) summaryCard.append(diagUpdateNote(updateNotice));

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
            const { hasCatalog, hasDebrid } = computeEssentials({ slots: providers });
            if (!hasCatalog) derived.push("Add a TMDb key in Setup for the catalog.");
            if (!hasDebrid && !diagAddons?.some((a) => a.playback_links && addonIsUsable(a))) {
              derived.push("Connect a playback provider or add a Stremio addon with video links in Setup.");
            }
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
          for (const adapter of diagAdapters) {
            if (!adapter.enabled) continue;
            if (adapter.status === "invalid") {
              derived.push(adapter.problem
                ? `${adapter.name}: ${adapter.problem}.`
                : `${adapter.name} needs attention — check its settings or run Sync now in Setup.`);
            } else if (adapter.status === "unreachable") {
              derived.push(`${adapter.name} could not be reached — check that the server is online and retry.`);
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
        const roleParts = [p.role, p.account?.username ? `@${p.account.username}` : null].filter(Boolean);
        if (roleParts.length) nameWrap.append(element("span", "diag-row-role", roleParts.join(" · ")));
        const health = p.runtime_health;
        const sub = p.subscription;
        const details = [];
        if (health?.state && health.state !== "unknown") details.push(health.state.replaceAll("_", " "));
        if (health?.retry_after_secs > 0) details.push("Retry in " + health.retry_after_secs + "s");
        if (sub?.plan) details.push(sub.plan);
        if (sub?.state === "expired") details.push("Subscription expired");
        else if (Number.isInteger(sub?.days_remaining)) details.push(sub.days_remaining + " days left");
        if (Number.isFinite(sub?.quota_used_pct)) details.push(Math.round(sub.quota_used_pct) + "% used");
        if (sub?.stale) details.push("Last known status");
        if (details.length) nameWrap.append(element("span", "diag-row-role", details.join(" · ")));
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
        if (addon.latest_link) li.append(element("p", "diag-row-hint", addon.latest_link));
        list.append(li);
      }
      if (list.childElementCount > 0) srcCard.append(list);
      if (diagAddons.length === 0) {
        srcCard.append(element("p", "empty-note", "No Stremio addons added yet. Add one in Setup."));
      }
      cards.push(srcCard);
    }

    // 3c. Media servers (Jellyfin, Plex, WebDAV adapters)
    if (diagAdapters.length > 0) {
      const srvCard = element("section", "diag-card");
      const srvHead = element("div", "diag-card-head");
      srvHead.append(
        element("h3", "diag-card-title", "Media servers"),
        element("span", "diag-card-sub", diagnosticsProbed ? "Live check" : "Cached status"),
      );
      srvCard.append(srvHead);

      const list = element("ul", "diag-list");
      for (const adapter of diagAdapters) {
        const li = element("li", "diag-row");
        const top = element("div", "diag-row-top");
        const nameWrap = element("span");
        nameWrap.append(
          element("span", "diag-row-name", adapter.name),
          element("span", "diag-row-role", serverKindLabel(adapter.kind)),
        );
        const info = !adapter.enabled
          ? { label: "Off", tone: "muted" }
          : (adapter.status === "invalid"
            ? { label: "Needs attention", tone: "error" }
            : formatStatusPill(adapter.status));
        const pill = element("span", "status-pill", info.label);
        pill.dataset.tone = info.tone;
        top.append(nameWrap, pill);
        li.append(top);
        const detail = [adapter.origin, serverCountsLine(adapter)].filter(Boolean).join(" · ");
        if (detail) li.append(element("p", "diag-row-msg", detail));
        if (adapter.problem) li.append(element("p", "diag-row-hint", adapter.problem));
        list.append(li);
      }
      srvCard.append(list);
      cards.push(srvCard);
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

        if (dev.device_id && !dev.online) {
          const rmRow = element("div", "action-row");
          const rmBtn = element("button", "btn-ghost danger btn-compact", "Remove offline TV");
          rmBtn.type = "button";
          rmBtn.addEventListener("click", async () => {
            haptic(8);
            rmBtn.disabled = true;
            try {
              await apiJson(`/api/v1/devices/${encodeURIComponent(dev.device_id)}`, {
                method: "DELETE",
                timeoutMs: 12000,
              });
              devices.delete(dev.device_id);
              render();
              toast(`Removed ${dev.name || dev.device_id}`);
              loadDiagnostics({ probe: false });
            } catch (err) {
              if (!requestSetupUnlock(err)) toast(err.detail || "Couldn’t remove TV");
              rmBtn.disabled = false;
            }
          });
          rmRow.append(rmBtn);
          box.append(rmRow);
        }

        tvCard.append(box);
      }
    }
    cards.push(tvCard);
    const season = seasonCard(seasonData);
    if (season) cards.push(season);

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

  /** The probe button and both of its labels: CSS shows the long one, or the short one on phones. */
  function setDiagnosticsProbing(probing) {
    diagnosticsProbing = probing;
    const button = $("diag-probe");
    button.disabled = probing;
    if (probing) button.setAttribute("aria-busy", "true");
    else button.removeAttribute("aria-busy");
    setText($("diag-probe-label"), probing ? "Checking providers…" : "Run live provider checks");
    setText($("diag-probe-label-short"), probing ? "Checking…" : "Run checks");
  }

  async function loadDiagnostics({ probe = false } = {}) {
    const reqId = ++diagnosticsReqId;

    // A plain load replaces a probe still in flight, whose own cleanup is then skipped.
    if (probe || diagnosticsProbing) setDiagnosticsProbing(probe);
    if (!probe && !diagnosticsData) $("diag-loading").hidden = false;
    renderInlineAlert($("diag-error"), null);

    try {
      const path = probe ? "/api/v1/diagnostics?probe=1" : "/api/v1/diagnostics";
      const [data, lanRes, plans] = await Promise.all([
        apiJson(path, { timeoutMs: probe ? 30000 : 12000 }),
        apiJson("/api/v1/streams/lan/telemetry", { timeoutMs: 6000 }).catch(() => null),
        apiJson("/api/v1/season-plans", { timeoutMs: 3000, includeSetupToken: false }).catch(() => null),
      ]);
      if (reqId !== diagnosticsReqId) return;
      diagnosticsData = data;
      for (const dev of data?.devices || []) {
        if (!dev?.device_id) continue;
        const live = devices.get(dev.device_id);
        if (!live) continue;
        if (dev.profile && typeof dev.profile === "object") live.profile = dev.profile;
        if (dev.telemetry && typeof dev.telemetry === "object") live.telemetry = dev.telemetry;
      }
      lanTelemetryData = lanRes;
      seasonData = plans;
      if (probe && !setupNeedsParentalPin()) diagnosticsProbed = true;
      if (setupToken) setupTokenPromptReason = null;
      if (setupStatus && !setupNeedsParentalPin()) setupStatus.setup_unlocked = true;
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
      if (isParentalPinRequiredError(err)) {
        setupParentalLocked = err;
        diagnosticsData = null;
        renderInlineAlert($("diag-error"), null);
        $("diag-content").replaceChildren();
        updateTokenGate();
        return;
      }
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
      if (reqId === diagnosticsReqId && probe) setDiagnosticsProbing(false);
    }
  }

  /* ---------- Household Playback & Subtitle Preferences ---------- */

  const PLAYBACK_PREFS_PATH = "/api/v1/playback/prefs";
  const PLAYBACK_PREFS_CACHE_KEY = "velvet.playback_prefs";
  const DEFAULT_PLAYBACK_PREFS = {
    subtitle_default: "on",
    subtitle_lang: "device_default",
    subtitle_translate_foreign: true,
    subtitle_style: "minimal",
    subtitle_opacity: "default",
    subtitle_color: "white",
    subtitle_size: "default",
    subtitle_position: "default",
    subtitle_stream_styling: "velvet",
    subtitle_speaker_sfx: true,
    audio_lang: "original",
    volume_leveling: false,
    seek_step_secs: 15,
    auto_play_next: true,
    skip_segments: "ask",
    chapters: false,
    blur_unwatched_episodes: false,
    rev: 0,
  };

  function readCachedPlaybackPrefs() {
    try {
      const parsed = JSON.parse(readPreference(PLAYBACK_PREFS_CACHE_KEY) || "null");
      if (parsed && typeof parsed === "object") return { ...DEFAULT_PLAYBACK_PREFS, ...parsed };
    } catch { /* ignore */ }
    return { ...DEFAULT_PLAYBACK_PREFS };
  }

  let playbackPrefs = profiles.id === "household" ? readCachedPlaybackPrefs() : { ...DEFAULT_PLAYBACK_PREFS };

  function sessionPrefs() {
    return watch.session && viewerIdFor(watch.session.audience) !== profiles.id
      ? watch.prefs || DEFAULT_PLAYBACK_PREFS : playbackPrefs;
  }

  function cachePlaybackPrefs() {
    if (profiles.id === "household") writePreference(PLAYBACK_PREFS_CACHE_KEY, JSON.stringify(playbackPrefs));
    if (watch.session && viewerIdFor(watch.session.audience) === profiles.id) watch.prefs = playbackPrefs;
  }

  function applySkipStepUi() {
    const step = currentSeekStepSecs();
    for (const button of document.querySelectorAll("[data-skip]")) {
      const dir = Number(button.dataset.skip) < 0 ? -1 : 1;
      setText(button, dir < 0 ? `−${step}` : `+${step}`);
    }
    const back = $("watch-back");
    const fwd = $("watch-forward");
    const fsBack = $("watch-fs-back");
    const fsFwd = $("watch-fs-forward");
    if (back) { setText(back, `−${step}`); setAttr(back, "aria-label", `Back ${step} seconds`); }
    if (fwd) { setText(fwd, `+${step}`); setAttr(fwd, "aria-label", `Forward ${step} seconds`); }
    if (fsBack) { setText(fsBack, `−${step}`); setAttr(fsBack, "aria-label", `Back ${step} seconds`); }
    if (fsFwd) { setText(fsFwd, `+${step}`); setAttr(fsFwd, "aria-label", `Forward ${step} seconds`); }
  }

  function applySubtitleAppearanceToStage() {
    const stage = $("watch-stage");
    const preview = $("pref-sub-preview");
    for (const node of [stage, preview]) {
      if (!node?.dataset) continue;
      const prefs = node === stage ? sessionPrefs() : playbackPrefs;
      node.dataset.subStyle = prefs.subtitle_style || "minimal";
      node.dataset.subOpacity = prefs.subtitle_opacity || "default";
      node.dataset.subColor = prefs.subtitle_color || "white";
      node.dataset.subSize = prefs.subtitle_size || "default";
      node.dataset.subPosition = prefs.subtitle_position || "default";
      node.dataset.subStream = prefs.subtitle_stream_styling || "velvet";
      node.dataset.subSfx = String(prefs.subtitle_speaker_sfx !== false);
    }
    renderSubtitleOverlay();
    renderSubsAppearanceControls();
  }

  function applyPlaybackPrefs(incoming) {
    if (!incoming || typeof incoming !== "object") return;
    if (Number.isInteger(incoming.rev) && incoming.rev < playbackPrefs.rev) return;
    playbackPrefs = {
      ...playbackPrefs,
      ...incoming,
      rev: Number.isInteger(incoming.rev) ? incoming.rev : playbackPrefs.rev,
    };
    cachePlaybackPrefs();
    applySkipStepUi();
    applySubtitleAppearanceToStage();
    renderPreferences();
  }

  async function loadPlaybackPrefs() {
    if (profiles.id === "guest") return;
    try {
      const data = await getJson(PLAYBACK_PREFS_PATH);
      if (data && typeof data === "object") applyPlaybackPrefs(data);
    } catch { /* older brain or offline: local cache holds current prefs */ }
  }

  async function patchPlaybackPrefs(patch) {
    if (profiles.id === "guest") return;
    const epoch = profiles.epoch;
    const prev = { ...playbackPrefs };
    playbackPrefs = { ...playbackPrefs, ...patch };
    cachePlaybackPrefs();
    applySkipStepUi();
    applySubtitleAppearanceToStage();
    renderPreferences();
    try {
      const updated = await apiJson(PLAYBACK_PREFS_PATH, {
        method: "POST",
        body: patch,
        includeSetupToken: false,
        timeoutMs: 10000,
      });
      if (updated && typeof updated === "object") applyPlaybackPrefs(updated);
    } catch (err) {
      if (epoch === profiles.epoch && !isUnsupportedError(err)) {
        playbackPrefs = prev;
        cachePlaybackPrefs();
        applySkipStepUi();
        applySubtitleAppearanceToStage();
        renderPreferences();
        toast("Couldn’t save preference");
      }
    }
  }

  function renderPreferences() {
    const panel = $("panel-prefs");
    if (!panel) return;
    renderProfilePreferences();
    for (const input of panel.querySelectorAll("[data-pref], [data-pref-num], [data-pref-bool]")) {
      input.disabled = profiles.id === "guest";
    }
    for (const btn of panel.querySelectorAll("[data-pref]")) {
      const key = btn.dataset.pref;
      const checked = String(playbackPrefs[key]) === btn.dataset.value;
      btn.setAttribute("aria-checked", String(checked));
      btn.tabIndex = checked ? 0 : -1;
    }
    for (const btn of panel.querySelectorAll("[data-pref-num]")) {
      const key = btn.dataset.prefNum;
      const checked = Number(playbackPrefs[key]) === Number(btn.dataset.value);
      btn.setAttribute("aria-checked", String(checked));
      btn.tabIndex = checked ? 0 : -1;
    }
    for (const sw of panel.querySelectorAll("[data-pref-bool]")) {
      const key = sw.dataset.prefBool;
      sw.setAttribute("aria-checked", String(Boolean(playbackPrefs[key])));
    }
    const langRow = $("pref-sub-lang-row");
    if (langRow) langRow.hidden = playbackPrefs.subtitle_default === "off";
    const syncDisclosureValue = (groupId, valId) => {
      const checked = [...($(groupId)?.children || [])].find((c) => c.getAttribute?.("aria-checked") === "true");
      if (checked) setText($(valId), checked.textContent || "");
    };
    syncDisclosureValue("pref-sub-lang", "pref-sub-lang-val");
    syncDisclosureValue("pref-audio-lang", "pref-audio-lang-val");
    const opRow = $("pref-sub-opacity-row");
    if (opRow) opRow.hidden = playbackPrefs.subtitle_style !== "glass";
    const sfxRow = $("pref-sub-sfx");
    if (sfxRow) sfxRow.hidden = playbackPrefs.subtitle_stream_styling !== "velvet";

    applySubtitleAppearanceToStage();

    // Lights out summary
    const lo = savedLightsOut();
    setText(
      $("pref-lights-out-value"),
      lo === null
        ? "Off · Pick a time to filter Tonight’s films."
        : `${lightsOutLabel(lo)} · Films on Tonight end 10 minutes before this time.`,
    );

    // Pad mode sync
    for (const radio of $("pref-pad-mode")?.children || []) {
      const checked = radio.dataset?.prefPad === padMode;
      radio.setAttribute?.("aria-checked", String(checked));
      radio.tabIndex = checked ? 0 : -1;
    }

    // Appearance: Default felt & Adaptive color sync
    const feltGroup = $("pref-felt-dye");
    for (const radio of feltGroup?.children || []) {
      const checked = radio.dataset?.felt === defaultFelt;
      radio.setAttribute?.("aria-checked", String(checked));
      radio.tabIndex = checked ? 0 : -1;
    }
    const feltSpec = SWATCH_BOOK[defaultFelt];
    if (feltSpec) {
      const adaptiveNote = adaptiveColor && activeDye !== defaultFelt ? " · Active when idle" : "";
      setText($("pref-felt-desc"), `${feltSpec.label} · ${feltSpec.detail}${adaptiveNote}`);
    }
    const adaptiveSwitch = $("pref-adaptive-color");
    if (adaptiveSwitch) {
      adaptiveSwitch.setAttribute("aria-checked", String(adaptiveColor));
    }

    // Appearance: Poster size sync
    for (const radio of $("pref-poster-size")?.children || []) {
      const checked = radio.dataset?.posterSize === posterSize;
      radio.setAttribute?.("aria-checked", String(checked));
      radio.tabIndex = checked ? 0 : -1;
    }
    const posterSpec = POSTER_SIZE_SPECS[posterSize];
    if (posterSpec) {
      setText($("pref-poster-size-desc"), `${posterSpec.label} · ${posterSpec.detail}`);
    }
    const hideWatchedSwitch = $("pref-hide-watched");
    if (hideWatchedSwitch) {
      hideWatchedSwitch.setAttribute("aria-checked", String(hideWatched));
    }
    renderAboutPreferences();

    // External player preference
    const extRow = $("pref-ext-player-row");
    const extList = $("pref-ext-player");
    if (extRow && extList && typeof herePlayers === "function") {
      const players = herePlayers();
      const saved = readPreference("velvet.player") || "";
      extRow.hidden = players.length === 0;
      if (players.length) {
        const opts = [{ id: "", label: "Ask" }, ...players.map((p) => ({ id: p.id, label: p.name }))];
        extList.replaceChildren(...opts.map((opt) => {
          const btn = element("button", "chip quiet", opt.label);
          btn.type = "button";
          btn.setAttribute("role", "radio");
          const checked = saved === opt.id;
          btn.setAttribute("aria-checked", String(checked));
          btn.tabIndex = checked ? 0 : -1;
          btn.addEventListener("click", () => {
            hapticDetent();
            writePreference("velvet.player", opt.id);
            const r = $("pref-ext-player-row");
            if (r?.dataset) r.dataset.expanded = "false";
            $("pref-ext-player-toggle")?.setAttribute?.("aria-expanded", "false");
            renderPreferences();
            if (watchActive()) renderWatch();
          });
          return btn;
        }));
        const activePlayer = opts.find((o) => o.id === saved) || opts[0];
        setText($("pref-ext-player-val"), activePlayer?.label || "Ask");
      }
    }

    // Saved audience viewers
    const viewersRow = $("pref-viewers-row");
    const viewersList = $("pref-viewers-list");
    if (viewersRow && viewersList && typeof readViewers === "function") {
      const viewers = readViewers();
      viewersRow.hidden = viewers.length === 0;
      viewersList.replaceChildren(...viewers.map((name) => {
        const tag = element("span", "viewer-tag");
        tag.append(element("span", "", name));
        const rm = element("button", "viewer-tag-remove");
        rm.type = "button";
        rm.setAttribute("aria-label", `Remove ${name}`);
        rm.append(svgIcon("i-close"));
        rm.addEventListener("click", () => {
          haptic(6);
          removeViewer(name);
        });
        tag.append(rm);
        return tag;
      }));
    }

    // Mirror TV audio profile selectors right into Preferences when TVs are known
    const tvSection = $("prefs-tv-audio-section");
    const tvList = $("prefs-tv-audio-list");
    if (tvSection && tvList) {
      const knownTvs = knownTvDevices();
      tvSection.hidden = knownTvs.length === 0;
      if (knownTvs.length > 0) {
        tvList.replaceChildren(...knownTvs.map((dev) => {
          const card = element("article", "slot-card pref-card");
          const head = element("div", "slot-head");
          head.append(element("h4", "slot-name", dev.name || dev.device_id || "TV"));
          card.append(head);
          const segment = element("div", "audio-segment");
          segment.setAttribute("role", "radiogroup");
          segment.setAttribute("aria-label", `${dev.name || "TV"} audio output`);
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
          const currentAudio = deviceAudioOutput(dev);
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
          card.append(segment, fb);
          return card;
        }));
      }
    }
  }

  // Wire Preferences tab controls once.
  (() => {
    const panel = $("panel-prefs");
    if (!panel) return;
    for (const btn of panel.querySelectorAll("[data-pref]")) {
      btn.addEventListener("click", () => {
        hapticDetent();
        patchPlaybackPrefs({ [btn.dataset.pref]: btn.dataset.value });
        const row = btn.closest?.(".pref-collapsible");
        if (row?.dataset) {
          row.dataset.expanded = "false";
          row.querySelector?.(".pref-disclosure")?.setAttribute?.("aria-expanded", "false");
        }
      });
    }
    for (const [toggleId, rowId] of [
      ["pref-sub-lang-toggle", "pref-sub-lang-row"],
      ["pref-audio-lang-toggle", "pref-audio-lang-row"],
      ["pref-ext-player-toggle", "pref-ext-player-row"],
    ]) {
      $(toggleId)?.addEventListener("click", () => {
        const row = $(rowId);
        if (!row?.dataset) return;
        const next = row.dataset.expanded !== "true";
        row.dataset.expanded = String(next);
        $(toggleId)?.setAttribute?.("aria-expanded", String(next));
        hapticTick();
      });
    }
    for (const btn of panel.querySelectorAll("[data-pref-num]")) {
      btn.addEventListener("click", () => {
        haptic();
        patchPlaybackPrefs({ [btn.dataset.prefNum]: Number(btn.dataset.value) });
      });
    }
    for (const sw of panel.querySelectorAll("[data-pref-bool]")) {
      sw.addEventListener("click", () => {
        haptic();
        const key = sw.dataset.prefBool;
        patchPlaybackPrefs({ [key]: !playbackPrefs[key] });
      });
    }
    for (const group of panel.querySelectorAll('[role="radiogroup"]')) radioKeys(group);
    $("pref-lights-out-edit")?.addEventListener("click", () => {
      haptic();
      openLightsOutSheet();
    });
    for (const radio of $("pref-pad-mode")?.children || []) {
      radio.addEventListener("click", () => {
        haptic();
        applyPadMode(radio.dataset?.prefPad, { persist: true });
      });
    }
    for (const radio of $("pref-felt-dye")?.children || []) {
      radio.addEventListener("click", () => {
        hapticThud();
        setDefaultFelt(radio.dataset?.felt, { persist: true });
      });
    }
    /* Drag-scrub across the Expanding Fabric Swatch Book to feel each felt dye widen under the thumb. */
    (() => {
      const book = $("pref-felt-dye");
      if (!book) return;
      let scrubbingDye = false;
      let lastDye = "";
      const pickAt = (x) => {
        const rect = book.getBoundingClientRect?.();
        if (!rect || rect.width <= 0) return;
        const kids = [...(book.children || [])];
        if (!kids.length) return;
        const idx = Math.max(0, Math.min(kids.length - 1, Math.floor(((x - rect.left) / rect.width) * kids.length)));
        const felt = kids[idx]?.dataset?.felt;
        if (felt && felt !== lastDye) {
          lastDye = felt;
          hapticTick();
          setDefaultFelt(felt, { persist: true });
        }
      };
      book.addEventListener("pointerdown", (event) => {
        if (event.button && event.button !== 0) return;
        scrubbingDye = true;
        lastDye = defaultFelt;
      });
      book.addEventListener("pointermove", (event) => {
        if (!scrubbingDye) return;
        pickAt(Number(event.clientX) || 0);
      });
      const finish = () => {
        if (!scrubbingDye) return;
        scrubbingDye = false;
        if (lastDye && lastDye !== defaultFelt) hapticThud();
      };
      book.addEventListener("pointerup", finish);
      book.addEventListener("pointercancel", finish);
    })();
    $("pref-adaptive-color")?.addEventListener("click", () => {
      haptic();
      setAdaptiveColor(!adaptiveColor, { persist: true });
    });
    for (const radio of $("pref-poster-size")?.children || []) {
      radio.addEventListener("click", () => {
        hapticTick();
        applyPosterSize(radio.dataset?.posterSize, { persist: true, render: true });
      });
    }
    $("pref-hide-watched")?.addEventListener("click", () => {
      haptic();
      applyHideWatched(!hideWatched, { persist: true, render: true, reload: true });
    });
    $("pref-reset-local")?.addEventListener("click", () => {
      if (!resetLocalArmed) {
        haptic();
        resetLocalArmed = true;
        clearTimeout(resetLocalTimer);
        resetLocalTimer = setTimeout(() => {
          resetLocalArmed = false;
          renderAboutPreferences();
        }, 5000);
        renderAboutPreferences();
        return;
      }
      hapticConfirm();
      resetLocalPreferences();
      toast("Phone preferences restored");
    });
    applySkipStepUi();
    applySubtitleAppearanceToStage();
    renderPreferences();
  })();

  /* ---------- Setup & Diagnostics event wiring ---------- */

  $("open-setup").addEventListener("click", () => {
    haptic();
    openSetupSheet();
  });

  $("setup-open-pairing")?.addEventListener("click", () => {
    haptic();
    pairingAutoPrompted = true;
    setupSheet.close?.();
    openPairing({ focusManual: true });
  });

  $("setup-pair-now")?.addEventListener("click", () => {
    haptic();
    pairingAutoPrompted = true;
    setupSheet.close?.();
    openPairing({ focusManual: true, notice: pendingPairingNotice || PAIR_INITIAL_NOTICE, tone: pendingPairingTone });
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

  $("setup-token-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    haptic();
    const input = $("setup-token-input");
    const submitBtn = $("setup-token-submit");
    const errNode = $("setup-token-error");
    const val = extractSetupTokenInput(input.value);
    if (!val) {
      input.setAttribute("aria-invalid", "true");
      errNode.hidden = false;
      setText(errNode, "Paste a setup link or 64-character token first.");
      input.focus();
      return;
    }
    if (submitBtn) {
      submitBtn.disabled = true;
      setBusyLabel(submitBtn, true, "Unlocking…", "Unlock");
    }
    setSetupToken(val);
    // A late 401 or PIN_REQUIRED from before this token must not undo it.
    invalidateSetupRequests();
    const reloadSections = () => {
      if (!setupSheet.open || activeSetupTab === "diagnostics") return;
      loadAddons();
      loadSourceSections();
    };
    try {
      const status = await apiJson("/api/v1/setup/status", { timeoutMs: 12000 });
      // Verify the Brain actually accepted the token (new Brain sets setup_unlocked; older Brains probed via /addons).
      let accepted = typeof status?.setup_unlocked === "boolean" ? status.setup_unlocked : true;
      if (typeof status?.setup_unlocked !== "boolean") {
        try {
          await apiJson("/api/v1/setup/addons", { timeoutMs: 10000 });
          accepted = true;
        } catch (probeErr) {
          if (isSetupTokenError(probeErr)) accepted = false;
        }
      }
      // Locked, or replaced by another token, while the Brain was checking this one.
      if (setupToken !== val) return;
      if (!accepted) {
        setSetupToken(null);
        setupStatus = status || setupStatus;
        setupTokenPromptReason = {
          error: "That setup token wasn’t accepted or has expired. Run velvet-brain setup-url on your Brain host for a fresh one.",
          hint: null,
        };
        input.setAttribute("aria-invalid", "true");
        updateTokenGate();
        reloadSections();
        input.focus();
        return;
      }
      invalidateSetupRequests();
      setupStatus = status;
      input.value = "";
      input.removeAttribute("aria-invalid");
      setupTokenPromptReason = null;
      setupParentalLocked = null;
      updateBrainSubtitle(status);
      updateSetupCue();
      updateTokenGate();
      if (typeof status?.require_auth === "boolean") {
        noteAuthRequirement(status.require_auth);
      }
      toast("Brain settings unlocked");
      if (activeSetupTab === "diagnostics") {
        loadDiagnostics({ probe: false });
      } else {
        renderSetupTab();
        reloadSections();
      }
    } catch (err) {
      if (setupToken !== val) return;
      if (isParentalPinRequiredError(err)) {
        setupParentalLocked = err;
        input.value = "";
        input.removeAttribute("aria-invalid");
        setupTokenPromptReason = null;
        updateTokenGate();
        toast("Enter the Guardian PIN to finish unlocking Brain settings");
        return;
      }
      setSetupToken(null);
      input.setAttribute("aria-invalid", "true");
      errNode.hidden = false;
      setText(errNode, err.detail || "Could not verify setup token with your Velvet Brain.");
      reloadSections();
      input.focus();
    } finally {
      if (submitBtn) {
        submitBtn.disabled = false;
        setBusyLabel(submitBtn, false, "Unlocking…", "Unlock");
      }
    }
  });

  $("setup-token-clear").addEventListener("click", () => {
    haptic(6);
    setSetupToken(null);
    clearSetupSession();
    if (setupStatus) setupStatus.setup_unlocked = false;
    setupTokenPromptReason = null;
    setupParentalLocked = null;
    reloadSetupSheet();
    toast("Brain settings locked");
  });

  $("setup-parental-unlock")?.addEventListener("click", () => {
    haptic();
    unlockSetupWithParentalPin();
  });

  $("diag-probe").addEventListener("click", () => {
    if (diagnosticsProbing) return;
    haptic();
    loadDiagnostics({ probe: true });
  });

  $("diag-reload")?.addEventListener("click", async () => {
    const btn = $("diag-reload");
    haptic();
    if (btn) btn.disabled = true;
    const reqId = setupStatusReqId;
    try {
      const status = await apiJson("/api/v1/admin/reload", { method: "POST", body: {}, timeoutMs: 15000 });
      if (status && typeof status === "object" && reqId === setupStatusReqId) {
        setupStatus = status;
        updateSetupCue();
      }
      toast("Brain config reloaded");
      loadDiagnostics({ probe: false });
    } catch (err) {
      if (!requestSetupUnlock(err)) toast(err.detail || "Couldn’t reload Brain config");
    } finally {
      if (btn) btn.disabled = false;
    }
  });

  let diagCopyResetTimer = 0;
  $("diag-copy").addEventListener("click", async () => {
    if (!diagnosticsData) return;
    haptic();
    const ok = await copyString(JSON.stringify(diagnosticsData, null, 2));
    if (ok) {
      const btn = $("diag-copy");
      const icon = $("diag-copy-icon");
      if (btn?.dataset) btn.dataset.copied = "true";
      setAttr(btn, "aria-label", "Copied");
      setAttr(btn, "title", "Copied");
      if (icon) icon.setAttribute("href", "#i-check");
      clearTimeout(diagCopyResetTimer);
      diagCopyResetTimer = setTimeout(() => {
        if (btn?.dataset) delete btn.dataset.copied;
        setAttr(btn, "aria-label", "Copy JSON");
        setAttr(btn, "title", "Copy JSON");
        if (icon) icon.setAttribute("href", "#i-copy");
      }, 1800);
    }
    toast(ok ? "Diagnostics JSON copied" : "Could not copy diagnostics JSON.");
  });

  setupSheet.addEventListener("close", () => {
    cancelAllOAuth();
    clearAllSetupPasswords();
    resetAddonForm();
    resetSourceForms();
    for (const ui of addonUiState.values()) ui.confirmRemove = false;
    renderAddonSection();
    if (/^#(setup|diagnostics)(\?|$|&)/i.test(location.hash)) {
      history.replaceState(null, "", location.pathname + location.search);
    }
    if (pairingRequired && !authToken && !pairingAutoPrompted && !$("pairing-sheet")?.open) {
      pairingAutoPrompted = true;
      pairingOpenedAutomatically = true;
      openPairing({ focusManual: true, notice: pendingPairingNotice || PAIR_INITIAL_NOTICE, tone: pendingPairingTone, automatic: true });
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
      pairingExchangeInFlight = true;
      let result;
      try {
        result = await exchangePairCode(intent.pairCode);
      } finally {
        pairingExchangeInFlight = false;
      }
      if (result.openLan) {
        clearPairingRequired({ shouldReconnect: true });
        if (fromHashChange) loadPairing();
      } else if (result.ok) {
        if (fromHashChange) {
          reconnect();
          loadPairing();
        }
      } else {
        pendingPairingNotice = result.error;
        pendingPairingTone = "error";
        const setupOpen = Boolean(intent.openSetup || setupSheet?.open);
        if (setupOpen) {
          updateSetupPairingNotice();
        } else if (!authToken) {
          pairingAutoPrompted = true;
          pairingOpenedAutomatically = true;
          openPairing({ focusManual: true, notice: result.error, tone: "error", automatic: true });
        }
      }
    }
    if (intent.openSetup) {
      openSetupSheet(intent.initialTab);
    } else if (intent.throwInput) {
      // Shared from another app (PWA share target) or a `?throw=` link: land
      // straight on the Throw Card. Setup links win; the share is dropped.
      setMode("remote");
      openSearch(intent.throwInput);
    }
    return intent;
  }

  window.addEventListener("hashchange", () => {
    applyLocationIntent({ fromHashChange: true });
  });

  /* ---------- Watch here: the catch, the bedside player and tonight's audience ---------- */

  /* Pure helpers (exported to the tests). */

  function normalizeAudience(raw) {
    if (!raw || typeof raw !== "object") return { kind: "everyone" };
    if (raw.kind === "guest") return { kind: "guest" };
    if (raw.kind === "viewer" && typeof raw.name === "string") {
      const name = raw.name.trim().replace(/\s+/g, " ").slice(0, 32);
      const id = typeof raw.profile_id === "string" ? raw.profile_id.trim() : "";
      if (name) return { kind: "viewer", name, ...(id ? { profile_id: id } : {}) };
    }
    return { kind: "everyone" };
  }

  function audienceLabel(raw) {
    const audience = normalizeAudience(raw);
    if (audience.kind === "guest") return "Guest night";
    return audience.kind === "viewer" ? audience.name : "Everyone";
  }

  /** Mirrors velvet_proto::Audience::viewer_id ("guest" saves nothing). */
  function viewerIdFor(raw) {
    const audience = normalizeAudience(raw);
    if (audience.kind === "guest") return "guest";
    return audience.kind === "viewer" ? audience.profile_id || `viewer:${audience.name.toLowerCase()}` : "household";
  }

  function sameAudience(a, b) {
    return viewerIdFor(a) === viewerIdFor(b);
  }

  function audienceOptions(viewers, current) {
    const names = Array.isArray(viewers) ? [...viewers] : [];
    const now = normalizeAudience(current);
    if (now.kind === "viewer" && !names.some((n) => n.toLowerCase() === now.name.toLowerCase())) names.unshift(now.name);
    return [
      { kind: "everyone" },
      ...names.slice(0, MAX_VIEWERS).map((name) => ({ kind: "viewer", name })),
      { kind: "guest" },
    ];
  }

  function audienceDetail(option) {
    return normalizeAudience(option).kind === "guest" ? GUEST_DETAIL : "";
  }

  function kindFor(mediaId, season) {
    const prefix = String(mediaId || "").split(":")[0].toLowerCase();
    if (prefix === "movie") return "movie";
    if (["anime", "kitsu", "anilist", "mal", "anidb"].includes(prefix)) return "anime";
    if (prefix === "series" || Number.isInteger(season)) return "series";
    return "movie";
  }

  /** The `Continue on this phone` row for a TV, or null when there is nothing to catch. */
  function catchRowFor(device, plan) {
    const playing = device?.online ? device.nowPlaying : null;
    if (!playing || !playing.media_id) return null;
    if (plan?.failed || plan?.preview?.lane === "unavailable") return null;
    const startSecs = Math.max(0, (Number(playing.position_secs) || 0) - CATCH_REWIND_SECS);
    return {
      title: `Watch here · ${clock(startSecs)}`,
      truth: plan?.preview?.truth || "Checking what plays here…",
      startSecs,
    };
  }

  /** "ios" | "macos" | "android" | "windows" | "linux" | "other", from what the browser says. */
  function platformOf(nav = globalThis.navigator) {
    const ua = String(nav?.userAgent || "");
    const touch = Number(nav?.maxTouchPoints) > 1;
    if (/iPhone|iPod|iPad/.test(ua) || (/Macintosh/.test(ua) && touch)) return "ios";
    if (/Android/.test(ua)) return "android";
    if (/Macintosh|Mac OS X/.test(ua)) return "macos";
    if (/Windows/.test(ua)) return "windows";
    if (/Linux|CrOS|X11/.test(ua)) return "linux";
    return "other";
  }

  /** "phone" | "tablet" | "computer". A browser that says nothing is taken for a phone. */
  function formFactorOf(nav = globalThis.navigator) {
    const ua = String(nav?.userAgent || "");
    if (!ua) return "phone";
    if (nav?.userAgentData?.mobile === true) return "phone";
    if (/iPhone|iPod|Mobi|Android.+Mobile/.test(ua)) return "phone";
    if (/iPad|Android|Tablet/.test(ua) || (/Macintosh/.test(ua) && Number(nav?.maxTouchPoints) > 1)) return "tablet";
    return "computer";
  }

  function hereNoun(form) {
    return form === "computer" ? "this computer" : form === "tablet" ? "this device" : "this phone";
  }

  function hereTitle() {
    const here = hereNoun(hereScreen.form);
    return here.charAt(0).toUpperCase() + here.slice(1);
  }

  /** Infuse on iOS and macOS, IINA on macOS, VLC everywhere. */
  function playersFor(platform) {
    return PLAYERS.filter((p) => !p.platforms || p.platforms.includes(platform));
  }

  function openLabel(players, rememberedId) {
    const remembered = players.find((p) => p.id === rememberedId);
    if (remembered) return `Open in ${remembered.name}`;
    return players.length ? `Open in ${players.map((p) => p.name).join(" / ")}` : "Open in another app";
  }

  function isMovieSession(session) {
    return Boolean(session) && kindFor(session.media_id, session.season) === "movie";
  }

  /** Why Late-night audio is off: the direct lane plays the file as is. */
  function nightMixNote(session) {
    return session?.lane === "direct" ? "Late-night audio isn’t available in direct playback" : "Late-night audio isn’t available for this print";
  }

  /** ISO 639-2 (and a few B/T pairs) to 639-1, so "eng", "en" and "en-US" all match. */
  const LANG_TWO = {
    eng: "en", jpn: "ja", spa: "es", fre: "fr", fra: "fr", ger: "de", deu: "de", ita: "it", por: "pt",
    rus: "ru", chi: "zh", zho: "zh", kor: "ko", ara: "ar", hin: "hi", dut: "nl", nld: "nl", swe: "sv",
    nor: "no", nob: "no", nno: "no", dan: "da", fin: "fi", pol: "pl", tur: "tr", gre: "el", ell: "el",
    heb: "he", tha: "th", vie: "vi", ind: "id", cze: "cs", ces: "cs", hun: "hu", rum: "ro", ron: "ro",
    ukr: "uk", may: "ms", msa: "ms", per: "fa", fas: "fa", tam: "ta", tel: "te", ben: "bn", cat: "ca",
    hrv: "hr", srp: "sr", slo: "sk", slk: "sk", slv: "sl", bul: "bg", ice: "is", isl: "is", fil: "tl", tgl: "tl",
  };
  const LANG_NAMES = { english: "en", japanese: "ja", spanish: "es", french: "fr", german: "de", italian: "it", portuguese: "pt", russian: "ru", chinese: "zh", korean: "ko" };

  /** One comparable key for a subtitle or audio language: "en" for "eng", "en-US" or "English". */
  function langKey(value) {
    const raw = cleanString(value)?.toLowerCase();
    if (!raw) return null;
    if (LANG_NAMES[raw]) return LANG_NAMES[raw];
    const primary = raw.split(/[-_]/)[0];
    return LANG_TWO[primary] || primary;
  }

  /** "English" for "en"/"eng", or null when this browser can't name it. */
  function languageName(value) {
    const key = langKey(value);
    if (!key || key.length > 3) return null;
    try {
      const name = new Intl.DisplayNames(["en"], { type: "language" }).of(key);
      return name && name.toLowerCase() !== key ? name : null;
    } catch {
      return null;
    }
  }

  /**
   * The subtitle a catch turns on by itself: the TV's language, a full track before a forced
   * one (forced tracks only carry the foreign lines), or null when nothing matches.
   */
  function preferredSubtitle(subtitles, lang) {
    const key = langKey(lang);
    if (!key || !Array.isArray(subtitles)) return null;
    const matches = subtitles.filter((sub) => sub && langKey(sub.lang) === key);
    return matches.find((sub) => sub.forced !== true) || matches[0] || null;
  }

  const AUDIO_CODECS = { ac3: "AC-3", eac3: "E-AC-3", dts: "DTS", truehd: "TrueHD", aac: "AAC", flac: "FLAC", opus: "Opus", mp3: "MP3", pcm: "PCM" };

  /** "English · AC-3 5.1": the brain's own label, else one built from what the track says. */
  function audioTrackLabel(track) {
    if (!track || typeof track !== "object") return "";
    const label = cleanString(track.label);
    if (label) return label;
    const codec = cleanString(track.codec);
    const channels = Number.isInteger(track.channels) && track.channels > 0
      ? track.channels === 1 ? "Mono" : track.channels === 2 ? "Stereo" : `${track.channels - 1}.1`
      : null;
    const format = [codec ? AUDIO_CODECS[codec.toLowerCase()] || codec.toUpperCase() : null, channels].filter(Boolean).join(" ");
    const lang = languageName(track.lang) || cleanString(track.lang)?.toUpperCase() || null;
    return [lang || (Number.isInteger(track.index) ? `Track ${track.index + 1}` : "Audio"), format || null].filter(Boolean).join(" · ");
  }

  /** The chip's one word: "English" from "English · AC-3 5.1". */
  function audioTrackShort(track) {
    const label = audioTrackLabel(track);
    return label.split(" · ")[0] || label;
  }

  /** The tracks a session can switch between, in the brain's order. */
  function audioTracksOf(session) {
    return (Array.isArray(session?.audio_tracks) ? session.audio_tracks : [])
      .filter((track) => track && Number.isInteger(track.index) && track.index >= 0);
  }

  /** The track playing now: the session's `audio_index`, else the file's default, else the first. */
  function activeAudioTrack(session) {
    const tracks = audioTracksOf(session);
    if (!tracks.length) return null;
    const index = Number.isInteger(session?.audio_index) ? session.audio_index : null;
    return tracks.find((t) => t.index === index) || tracks.find((t) => t.is_default === true) || tracks[0];
  }

  /** What the Audio chip says: the track's language, or Late-night / Standard without a list. */
  function audioChipValue(session) {
    const track = activeAudioTrack(session);
    if (track) return audioTrackShort(track);
    return session?.night_mix ? "Late-night" : "Standard";
  }

  /** The brain's reaper runs every few seconds: resume this long before idle teardown can. */
  const RESUME_MARGIN_SECS = 15;

  /**
   * An event session idles out after `idle_secs` unwatched; playing again restarts it first.
   * Answered with a margin, so a play just before the teardown never races the reaper (a
   * segment that is gone anyway sends the player through `/resume` too).
   */
  function needsResume(session, pausedAt, now) {
    if (!session || session.lane !== "remux" || session.playlist !== "event" || !(pausedAt > 0)) return false;
    const idle = Number(session.idle_secs) || 60;
    return now - pausedAt >= Math.max(0, idle - RESUME_MARGIN_SECS) * 1000;
  }

  /** What the audience sheet shows; it is rebuilt only when this changes. */
  function audienceRenderKey(device, viewers, current) {
    return JSON.stringify([device?.id || "", device?.name || "", [...(viewers || [])].sort(), viewerIdFor(current)]);
  }

  function readStoredAudience() {
    try {
      const raw = readPreference("velvet.audience");
      return raw ? normalizeAudience(JSON.parse(raw)) : null;
    } catch {
      return null;
    }
  }

  function sendBackStart(position) {
    return Math.max(0, (Number(position) || 0) - SEND_REWIND_SECS);
  }

  function rotateNext(degrees) {
    const index = ROTATE_STEPS.indexOf(degrees);
    return ROTATE_STEPS[(index + 1) % ROTATE_STEPS.length];
  }

  function rotateLabel(degrees) {
    return degrees === 90 ? "Right" : degrees === 270 ? "Left" : "Off";
  }

  function sleepNext(step) {
    const index = SLEEP_STEPS.indexOf(step);
    return SLEEP_STEPS[(index + 1) % SLEEP_STEPS.length];
  }

  function sleepChipValue(sleep, now, movie = false) {
    if (!sleep || sleep.step === "off") return "Off";
    if (sleep.step === "episode") return movie ? "End of film" : "End of episode";
    const left = Math.max(0, sleep.until - now);
    return `${Math.max(1, Math.ceil(left / 60000))} min`;
  }

  function sleepDue(sleep, now, ended = false) {
    if (!sleep || sleep.step === "off") return false;
    if (sleep.step === "episode") return Boolean(ended);
    return now >= sleep.until;
  }

  /** A fenced progress report for the phone's lease (`/api/v1/progress`). */
  function progressBody(session, { position, duration, seq, audience, bookmark = null }) {
    const pos = Math.max(0, Number(position) || 0);
    const dur = Number(duration) > 0 ? Number(duration) : Number(session.duration_secs) > 0 ? Number(session.duration_secs) : null;
    const percent = dur ? Math.min(100, Math.max(0, (pos / dur) * 100)) : 0;
    const timed = bookmark !== null && Number.isFinite(bookmark);
    const body = {
      media_id: session.media_id,
      kind: kindFor(session.media_id, session.season),
      title: session.title || "",
      season: Number.isInteger(session.season) ? session.season : null,
      episode: Number.isInteger(session.episode) ? session.episode : null,
      position_secs: pos,
      duration_secs: dur,
      percent,
      // A sleep timer never marks anything watched.
      watched: !timed && percent >= WATCHED_PERCENT,
      last_played: new Date().toISOString(),
      playback_id: session.playback_id,
      event_seq: seq,
      viewer_id: viewerIdFor(audience ?? session.audience),
    };
    if (timed) body.timer_bookmark_secs = Math.max(0, bookmark);
    return body;
  }

  function mediaSourceCtor() {
    return globalThis.ManagedMediaSource || globalThis.MediaSource || null;
  }

  function mseSupports(mime) {
    try {
      const MS = mediaSourceCtor();
      return typeof MS?.isTypeSupported === "function" && MS.isTypeSupported(mime);
    } catch {
      return false;
    }
  }

  /** What this browser can decode, for the brain's lane planner. */
  function screenCaps(video = watchVideo) {
    const can = (type) => {
      try {
        return Boolean(video?.canPlayType?.(type));
      } catch {
        return false;
      }
    };
    const either = (type) => can(type) || mseSupports(type);
    const audio = [];
    if (either('audio/mp4; codecs="ac-3"')) audio.push("ac3");
    if (either('audio/mp4; codecs="ec-3"')) audio.push("eac3");
    if (either('audio/mp4; codecs="opus"')) audio.push("opus");
    if (either('audio/mp4; codecs="flac"')) audio.push("flac");
    if (can("audio/mpeg")) audio.push("mp3");
    const nativeHls = can("application/vnd.apple.mpegurl");
    const coreMime = 'video/mp4; codecs="avc1.640028,mp4a.40.2"';
    const hasManagedMse = (() => {
      try {
        return typeof globalThis.ManagedMediaSource?.isTypeSupported === "function"
          && globalThis.ManagedMediaSource.isTypeSupported(coreMime);
      } catch {
        return false;
      }
    })();
    const mse = mseSupports(coreMime);
    const platform = platformOf();
    const apple = platform === "ios" || platform === "macos";
    const ua = String(globalThis.navigator?.userAgent || "");
    const safari = /Safari\//.test(ua) && !/(Chrome|Chromium|Edg|OPR)\//.test(ua);
    const containers = [];
    if (can("video/mp4")) containers.push("mp4");
    if (can("video/webm")) containers.push("webm");
    if (nativeHls || mse) containers.push("hls_fmp4");
    const form = formFactorOf();
    const caps = {
      device_class: "browser",
      form: form === "computer" ? "desktop" : form,
      native_hls: nativeHls,
      mse,
      // iOS 17.1+ Safari exposes ManagedMediaSource, unlocking sub-GOP /stream.mp4
      // instead of AVPlayer's multi-second full-GOP HLS preroll. Older iOS (<17.1)
      // and legacy Safari without ManagedMediaSource stay on native HLS.
      prefer_native_hls: nativeHls && apple && safari && !hasManagedMse,
      apple,
      hevc: either('video/mp4; codecs="hvc1.1.6.L120.90"'),
      hevc_10: either('video/mp4; codecs="hvc1.2.4.L153.B0"'),
      av1: either('video/mp4; codecs="av01.0.08M.08"'),
      av1_10: either('video/mp4; codecs="av01.0.08M.10"'),
      hdr_display: window.matchMedia?.("(dynamic-range: high)")?.matches === true,
      audio_decode: audio,
      containers,
    };
    const screenInfo = globalThis.screen;
    const shortSide = screenInfo ? Math.min(screenInfo.width || 0, screenInfo.height || 0) * (globalThis.devicePixelRatio || 1) : 0;
    if (shortSide > 0) caps.max_height = Math.min(4320, Math.round(shortSide));
    return caps;
  }

  /** Stage message shown when a Watch Here session hands off to an external player. */
  function handoffHoldText(session) {
    if (session?.handoff_reason === "ffmpeg_missing") {
      return "Browser playback needs FFmpeg on your Velvet Brain. Install FFmpeg and restart it, or open this print below.";
    }
    if (session?.handoff_reason === "hdr_on_sdr") {
      return session.truth || "This video needs HDR output. Your browser reports an SDR display. Open this print below.";
    }
    return session?.truth || "This print plays best in another app";
  }

  /** How this screen plays a session: the file itself, native HLS, the MSE feeder, or another app. */
  function watchLaneFor(session, caps, supports = mseSupports) {
    if (!session?.url) return { kind: "handoff" };
    if (session.lane === "direct") return { kind: "direct", src: session.url };
    if (session.lane === "remux") {
      if (!(caps.native_hls && caps.prefer_native_hls) && caps.mse && session.mime && supports(session.mime)) {
        return { kind: "mse", src: session.url, streamUrl: session.stream_url || null, mime: session.mime };
      }
      if (caps.native_hls) return { kind: "native", src: session.url };
    }
    return { kind: "handoff" };
  }

  /** A media playlist: init segment, segments on the media timeline, and whether it is complete. */
  function parseMediaPlaylist(text, baseUrl) {
    let init = null;
    let sequence = 0;
    let ended = false;
    let duration = null;
    let start = 0;
    const segments = [];
    for (const raw of String(text || "").split(/\r?\n/)) {
      const line = raw.trim();
      if (!line) continue;
      if (line.startsWith("#EXT-X-MAP:")) {
        const uri = /URI="([^"]+)"/.exec(line);
        if (uri) init = new URL(uri[1], baseUrl).href;
      } else if (line.startsWith("#EXT-X-MEDIA-SEQUENCE:")) {
        sequence = Number.parseInt(line.slice(22), 10) || 0;
      } else if (line.startsWith("#EXTINF:")) {
        duration = Number.parseFloat(line.slice(8));
      } else if (line === "#EXT-X-ENDLIST") {
        ended = true;
      } else if (!line.startsWith("#")) {
        const length = Number.isFinite(duration) && duration > 0 ? duration : 0;
        segments.push({ url: new URL(line, baseUrl).href, start, duration: length, sn: sequence + segments.length });
        start += length;
        duration = null;
      }
    }
    return { init, segments, ended, total: start };
  }

  /** Index of the segment that holds media time `t` (binary search). */
  function segmentIndexAt(segments, t) {
    let lo = 0;
    let hi = segments.length - 1;
    let found = 0;
    while (lo <= hi) {
      const mid = (lo + hi) >> 1;
      if (segments[mid].start <= t + 0.01) {
        found = mid;
        lo = mid + 1;
      } else hi = mid - 1;
    }
    return found;
  }

  function playerIdFor(template) {
    const scheme = String(template || "").split(":")[0].toLowerCase();
    return PLAYERS.find((p) => scheme.startsWith(p.id))?.id || null;
  }

  function playerHref(template, absoluteUrl) {
    return String(template).replace("{url}", encodeURIComponent(absoluteUrl));
  }

  function idempotencyKey() {
    try {
      if (typeof globalThis.crypto?.randomUUID === "function") return globalThis.crypto.randomUUID();
    } catch { /* fall through */ }
    return `k-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 12)}`;
  }

  /* A zero-dependency fMP4 feeder: HLS media playlist → MediaSource, ~30 s ahead. */

  function createFeeder(video, { src, mime, vod, startAt, eventDuration = null, wantsPlay, pendingSeek, onBuffered, onReady, onActivity, onFatal, onOutside }) {
    const MS = mediaSourceCtor();
    const isManaged = Boolean(globalThis.ManagedMediaSource && MS === globalThis.ManagedMediaSource);
    const mediaSource = new MS();
    if (isManaged) {
      try { video.disableRemotePlayback = true; } catch { /* read-only in stub */ }
    }
    const objectUrl = URL.createObjectURL(mediaSource);
    const playlistUrl = new URL(src, location.href).href;
    let buffer = null;
    let playlist = null;
    let next = -1;
    let initUrl = null;
    let busy = false;
    let stopped = false;
    const controllers = new Set();
    let queuedSeek = null;
    let seekVersion = 0;
    let timer = 0;
    let pollAt = 0;
    let failures = 0;
    let durationSet = false;
    let readyFired = false;
    let abortUpdate = null;
    let forwardSecs = WATCH_FORWARD_SECS;
    let pending = null; // { index, bytes }: keep refused segment bytes across QuotaExceededError
    let quotaStalledAt = null;
    let earlyPlaylist = null;

    function abortFetches() {
      for (const c of controllers) {
        try { c.abort(); } catch { /* already aborted */ }
      }
      controllers.clear();
    }

    const ranges = () => (buffer ? buffer.buffered : video.buffered);
    function cursor() {
      const current = Number(video.currentTime) || 0;
      const target = pendingSeek();
      if (target === null) return current;
      return video.readyState === 0 ? Math.max(current, target) : target;
    }
    function isBuffered(t) {
      const r = ranges();
      for (let i = 0; i < r.length; i++) if (r.start(i) <= t && t < r.end(i)) return true;
      return false;
    }
    function bufferedAhead() {
      const t = cursor();
      const r = ranges();
      const gap = pendingSeek() === null ? 0.3 : 2;
      for (let i = 0; i < r.length; i++) {
        if (r.start(i) < t + gap && r.end(i) > t) return r.end(i) - Math.max(t, r.start(i));
      }
      return 0;
    }
    /** If the playhead is stuck in a tiny open-GOP / audio-video boundary gap (<0.6 s), nudge across it. */
    function bridgeSmallGap() {
      if (pendingSeek() !== null || video.paused || video.seeking || !video.readyState) return false;
      const t = Number(video.currentTime) || 0;
      if (isBuffered(t)) return false;
      const r = ranges();
      for (let i = 0; i < r.length; i++) {
        const start = r.start(i);
        const end = r.end(i);
        if (start > t && start - t <= 0.6 && end > start + 0.05) {
          try {
            video.currentTime = Math.min(start + 0.01, (start + end) / 2);
            return true;
          } catch { return false; }
        }
      }
      return false;
    }
    function update(run) {
      return new Promise((resolve, reject) => {
        if (stopped || !buffer) {
          reject(Object.assign(new Error("aborted"), { name: "AbortError" }));
          return;
        }
        let settled = false;
        let failed = false;
        const cleanup = () => {
          buffer?.removeEventListener("updateend", onEnd);
          buffer?.removeEventListener("error", onError);
          buffer?.removeEventListener("abort", onAbort);
          if (abortUpdate === onAbort) abortUpdate = null;
        };
        const finish = (err) => {
          if (settled) return;
          settled = true;
          cleanup();
          if (err) reject(err);
          else resolve();
        };
        const onEnd = () => finish(failed ? new Error("SourceBuffer update failed") : null);
        const onError = () => { failed = true; };
        const onAbort = () => finish(Object.assign(new Error("SourceBuffer aborted"), { name: "AbortError" }));
        abortUpdate = onAbort;
        buffer.addEventListener("updateend", onEnd);
        buffer.addEventListener("error", onError);
        buffer.addEventListener("abort", onAbort);
        try {
          run();
        } catch (err) {
          finish(err);
        }
      });
    }
    /**
     * Keyframe-aligned eviction: MSE's coded-frame-removal deletes through to the next keyframe,
     * so removing at an arbitrary `cursor - keep` can nuke a 10 s anime GOP under the playhead.
     * Snap the eviction boundary strictly to a segment start before the playhead's current GOP.
     */
    async function evict(keep = WATCH_BEHIND_SECS) {
      const r = ranges();
      if (!r.length) return false;
      const t = cursor();
      let end = t - keep;
      const segments = playlist?.segments;
      if (segments?.length) {
        const curIdx = segmentIndexAt(segments, t);
        const safeCeiling = curIdx > 0 ? segments[curIdx].start - 0.05 : 0;
        if (safeCeiling <= r.start(0) + 0.5) return false;
        let aligned = 0;
        for (let i = 0; i < curIdx; i++) {
          const segEnd = segments[i].start + segments[i].duration;
          if (segEnd <= end) aligned = segEnd;
          else break;
        }
        end = Math.min(aligned, safeCeiling);
      }
      if (end <= r.start(0) + 0.5) return false;
      await update(() => buffer.remove(0, end));
      return true;
    }
    async function append(bytes, current, { allowDefer = false } = {}) {
      try {
        await update(() => buffer.appendBuffer(bytes));
        return true;
      } catch (err) {
        if (err?.name !== "QuotaExceededError") throw err;
        if (!current()) return false;
        // Shrink the session's forward budget on quota pressure and evict only complete played
        // GOPs strictly before the playhead's segment.
        const ahead = bufferedAhead();
        if (ahead > 0) forwardSecs = Math.max(8, Math.min(forwardSecs, Math.floor(ahead * 0.7)));
        const freed = await evict(0);
        if (!current()) return false;
        if (freed) {
          try {
            await update(() => buffer.appendBuffer(bytes));
            return true;
          } catch (err2) {
            if (err2?.name !== "QuotaExceededError") throw err2;
          }
        }
        if (allowDefer && bufferedAhead() > 2) return false;
        throw err;
      }
    }
    async function fetchMedia(url, read) {
      const request = new AbortController();
      controllers.add(request);
      try {
        const response = await fetch(url, { signal: request.signal, credentials: "same-origin", cache: "no-store" });
        if (!response.ok) throw Object.assign(new Error(`HTTP ${response.status}`), { status: response.status });
        return await response[read]();
      } finally {
        controllers.delete(request);
      }
    }
    async function refresh(current) {
      const prevCount = playlist ? playlist.segments.length : -1;
      const inFlight = earlyPlaylist;
      earlyPlaylist = null;
      const raw = inFlight ? await inFlight : await fetchMedia(playlistUrl, "text");
      if (!current()) return;
      playlist = parseMediaPlaylist(raw, playlistUrl);
      pollAt = performance.now() + (playlist.segments.length === 0 ? 400 : 2000);
      if (prevCount < 0 || playlist.segments.length > prevCount) onActivity?.();
    }
    function queue(ms) {
      clearTimeout(timer);
      if (!stopped) timer = setTimeout(step, ms);
    }
    async function step() {
      if (stopped || busy || !buffer) return;
      busy = true;
      let again = 500;
      const version = seekVersion;
      const current = () => !stopped && version === seekVersion;
      // Paused, the feeder fills from the playlist it has, then rests until poked: no 2 s
      // playlist poll keeps an idle session's ffmpeg awake.
      try {
        const beyondEvent = () => !vod && queuedSeek !== null && queuedSeek > 0 && queuedSeek >= playlist.total;
        if (!playlist || (!playlist.ended && ((wantsPlay() && performance.now() >= pollAt) || beyondEvent()))) {
          await refresh(current);
        }
        if (!current()) return;
        if (beyondEvent()) {
          stopped = true;
          onOutside(queuedSeek);
          return;
        }
        if (queuedSeek !== null || next < 0) {
          next = segmentIndexAt(playlist.segments, queuedSeek ?? startAt);
          queuedSeek = null;
          pending = null;
          quotaStalledAt = null;
        }
        const applyDuration = () => {
          if (durationSet || mediaSource.readyState !== "open") return;
          const targetDur = vod
            ? (playlist.ended && playlist.total > 0 ? playlist.total : null)
            : (Number.isFinite(eventDuration) && eventDuration > 5 ? eventDuration : null);
          if (targetDur !== null) {
            try {
              mediaSource.duration = targetDur;
              durationSet = true;
            } catch { /* retry on next tick once SourceBuffer settles */ }
          }
        };
        let parallelSeg = null;
        if (playlist.init && playlist.init !== initUrl) {
          // Kick off the first needed media segment in parallel with init.mp4 so startup
          // pays one network round-trip instead of two while still appending init first.
          const initPromise = fetchMedia(playlist.init, "arrayBuffer");
          if (next >= 0 && next < playlist.segments.length && !(pending && pending.index === next)) {
            const segIdx = next;
            const segPromise = fetchMedia(playlist.segments[segIdx].url, "arrayBuffer");
            // Prevent unhandled rejection if init fails or a seek aborts before segPromise is awaited.
            segPromise.catch(() => {});
            parallelSeg = { index: segIdx, promise: segPromise };
          }
          const bytes = await initPromise;
          if (!current()) return;
          await append(bytes, () => !stopped);
          initUrl = playlist.init;
          if (!current()) return;
          // Set duration AFTER init.mp4 so mvhd metadata doesn't collide, and set known
          // Event-lane duration too so Chrome classifies the player as persistent long-form
          // audio rather than a ~2s transient one-shot clip (#75).
          applyDuration();
        }
        applyDuration();
        onBuffered?.(ranges());
        const segments = playlist.segments;
        // Self-heal if a tiny boundary gap opened or playback landed outside buffered media.
        if (segments.length > 0 && pendingSeek() === null && !isBuffered(cursor())) {
          if (!bridgeSmallGap()) {
            const curIdx = segmentIndexAt(segments, cursor());
            if (curIdx < next) {
              next = curIdx;
              pending = null;
            }
          }
        }
        while (next < segments.length && isBuffered(segments[next].start + segments[next].duration / 2)) {
          if (pending && pending.index === next) pending = null;
          next++;
        }
        const needMore = next < segments.length && (pending?.index === next || bufferedAhead() < forwardSecs);
        if (needMore) {
          // If the last append hit QuotaExceededError, wait for actual playback progress before
          // retrying the SAME cached bytes — never re-downloading or suppressing the watchdog.
          const playPos = Number(video.currentTime) || 0;
          if (pending && pending.index === next && quotaStalledAt !== null && Math.abs(playPos - quotaStalledAt) < 1.0 && bufferedAhead() > 2) {
            if (!readyFired && bufferedAhead() > 0) {
              readyFired = true;
              onReady?.();
            }
            again = 1000;
          } else {
            const bytes = pending && pending.index === next
              ? pending.bytes
              : (parallelSeg && parallelSeg.index === next
                ? await parallelSeg.promise
                : await fetchMedia(segments[next].url, "arrayBuffer"));
            if (!current()) return;
            const appended = await append(bytes, current, { allowDefer: true });
            if (!current()) return;
            if (!appended) {
              pending = { index: next, bytes };
              quotaStalledAt = Number(video.currentTime) || 0;
              if (!readyFired && bufferedAhead() > 0) {
                readyFired = true;
                onReady?.();
              }
              again = 1000;
            } else {
              pending = null;
              quotaStalledAt = null;
              next++;
              applyDuration();
              onBuffered?.(ranges());
              onActivity?.();
              if (!readyFired && bufferedAhead() > 0) {
                readyFired = true;
                onReady?.();
              }
              await evict();
              again = 0;
            }
          }
        } else {
          // Only declare readiness when playable media is actually buffered at the playhead
          // — never after init.mp4 alone on an empty Event playlist (#75).
          if (!readyFired && bufferedAhead() > 0) {
            readyFired = true;
            onReady?.();
          }
          if (playlist.ended && next >= segments.length && mediaSource.readyState === "open" && !buffer.updating) {
            try { mediaSource.endOfStream(); } catch { /* already ended */ }
          }
        }
        if (!(pending && quotaStalledAt !== null)) failures = 0;
      } catch (err) {
        if (!current()) return;
        if (!vod && (err?.status === 404 || err?.status === 502)) {
          // The generation disappeared or ended without completing its playlist.
          stopped = true;
          onFatal?.(err);
        } else if (vod && err?.status === 504) {
          // Segment still being generated on the brain: retry calmly without burning fatal budget;
          // the real stall watchdog still recovers if playback actually freezes.
          again = 1000;
        } else if (err?.name !== "AbortError") {
          failures += 1;
          again = 1500;
          if (failures > 5) {
            stopped = true;
            onFatal?.(err);
          }
        } else again = 0;
      } finally {
        busy = false;
        if (version !== seekVersion) queue(0);
        else if (wantsPlay() || !playlist || again === 0) queue(again);
      }
    }
    let cleaned = false;
    function cleanup() {
      if (cleaned) return;
      cleaned = true;
      stopped = true;
      pending = null;
      quotaStalledAt = null;
      clearTimeout(timer);
      earlyPlaylist = null;
      abortFetches();
      abortUpdate?.();
      // No endOfStream() here: it would cut the duration to the buffered tail while the video is
      // still attached (failWatch, /resume), and a playhead resting there would fire "ended".
      URL.revokeObjectURL(objectUrl);
    }
    // Start fetching the playlist immediately so it overlaps MediaSource sourceopen.
    earlyPlaylist = fetchMedia(playlistUrl, "text");
    earlyPlaylist.catch(() => {});
    mediaSource.addEventListener("sourceopen", () => {
      if (stopped) return;
      try {
        buffer = mediaSource.addSourceBuffer(mime);
        buffer.mode = "segments";
      } catch (err) {
        stopped = true;
        onFatal?.(err);
        return;
      }
      queue(0);
    }, { once: true });
    mediaSource.addEventListener("sourceclose", cleanup, { once: true });
    video.src = objectUrl;
    return {
      seeking(target) {
        queuedSeek = target;
        pending = null;
        quotaStalledAt = null;
        seekVersion += 1;
        failures = 0;
        abortFetches();
        if (!busy) queue(0);
      },
      poke() {
        if (!busy) queue(0);
      },
      destroy: cleanup,
    };
  }

  /**
   * Zero-disk, sub-GOP streaming fMP4 feeder for MSE: reads `ftyp+moov` and ~200 ms
   * `moof+mdat` fragments directly from `/stream.mp4` via `ReadableStream`, painting
   * Frame 0 without waiting for an entire 2–10 s GOP to finish muxing. Falls back to
   * `createFeeder` (HLS) if streaming fetch is unavailable or unsupported.
   */
  function createStreamFeeder(video, opts) {
    const {
      streamUrl, src, mime, vod = true, startAt, offsetSecs = 0, eventDuration = null,
      inlineStream = null, wantsPlay, pendingSeek, onBuffered, onReady, onActivity, onFatal, onOutside,
      sameEnd,
    } = opts;
    const MS = mediaSourceCtor();
    if (!MS || !streamUrl || typeof globalThis.ReadableStream !== "function") {
      inlineStream?.controller?.abort();
      return createFeeder(video, opts);
    }
    const isManaged = Boolean(globalThis.ManagedMediaSource && MS === globalThis.ManagedMediaSource);
    const mediaSource = new MS();
    if (isManaged) {
      try { video.disableRemotePlayback = true; } catch { /* read-only in stub */ }
    }
    const objectUrl = URL.createObjectURL(mediaSource);
    const baseStreamUrl = new URL(streamUrl, location.href).href;
    let buffer = null;
    let stopped = false;
    let cleaned = false;
    let fallback = null;
    let controller = null;
    let seekVersion = 0;
    let readyFired = false;
    let durationSet = false;
    let streamingAllowed = true;
    let abortUpdate = null;
    let wakeResolve = null;
    let forwardSecs = WATCH_FORWARD_SECS;
    let pendingInline = inlineStream;
    let updates = Promise.resolve();

    const ranges = () => (buffer ? buffer.buffered : video.buffered);
    function cursor() {
      const current = Number(video.currentTime) || 0;
      const target = pendingSeek();
      if (target === null) return current;
      return video.readyState === 0 ? Math.max(current, target) : target;
    }
    function bufferedAhead() {
      const t = cursor();
      const r = ranges();
      const gap = pendingSeek() === null ? 0.3 : 2;
      for (let i = 0; i < r.length; i++) {
        if (r.start(i) < t + gap && r.end(i) > t) return r.end(i) - Math.max(t, r.start(i));
      }
      return 0;
    }
    /** Where the media around the playhead stops, or null when none is buffered there. */
    function bufferedEnd() {
      const t = cursor();
      const r = ranges();
      const gap = pendingSeek() === null ? 0.3 : 2;
      const sought = pendingSeek() !== null || video.seeking;
      let behind = null;
      for (let i = 0; i < r.length; i++) {
        if (r.start(i) < t + gap && r.end(i) > t) return r.end(i);
        // A playhead that ran dry rests at, or a hair past, the end of its range. A seek still
        // waiting for its media did not play up to there, so that range says nothing about it.
        if (!sought && r.end(i) <= t && t - r.end(i) < 1) behind = r.end(i);
      }
      return behind;
    }
    function streamUrlFor(mediaSecs) {
      const sep = baseStreamUrl.includes("?") ? "&" : "?";
      const titleSecs = Math.max(0, (Number(mediaSecs) || 0) + (vod ? 0 : (Number(offsetSecs) || 0)));
      return `${baseStreamUrl}${sep}from=${titleSecs.toFixed(3)}`;
    }
    function wake() {
      if (wakeResolve) {
        const fn = wakeResolve;
        wakeResolve = null;
        fn();
      }
    }
    /** Until the next wake(), or at most `ms` when given. */
    function waitWake(ms = null) {
      return new Promise((resolve) => {
        const id = ms === null ? 0 : setTimeout(() => {
          if (wakeResolve === done) wakeResolve = null;
          resolve();
        }, ms);
        const done = () => {
          clearTimeout(id);
          resolve();
        };
        wakeResolve = done;
      });
    }
    /** SourceBuffer updates run one at a time, even when a seek's stream overtakes an append. */
    function update(run) {
      const result = updates.then(() => runUpdate(run));
      updates = result.catch(() => {});
      return result;
    }
    function runUpdate(run) {
      return new Promise((resolve, reject) => {
        if (stopped || !buffer) {
          reject(Object.assign(new Error("aborted"), { name: "AbortError" }));
          return;
        }
        let settled = false;
        let failed = false;
        const cleanupListeners = () => {
          buffer?.removeEventListener("updateend", onEnd);
          buffer?.removeEventListener("error", onError);
          buffer?.removeEventListener("abort", onAbort);
          if (abortUpdate === onAbort) abortUpdate = null;
        };
        const finish = (err) => {
          if (settled) return;
          settled = true;
          cleanupListeners();
          if (err) reject(err);
          else resolve();
        };
        const onEnd = () => finish(failed ? new Error("SourceBuffer update failed") : null);
        const onError = () => { failed = true; };
        const onAbort = () => finish(Object.assign(new Error("SourceBuffer aborted"), { name: "AbortError" }));
        abortUpdate = onAbort;
        buffer.addEventListener("updateend", onEnd);
        buffer.addEventListener("error", onError);
        buffer.addEventListener("abort", onAbort);
        try {
          run();
        } catch (err) {
          finish(err);
        }
      });
    }
    function applyDuration() {
      if (durationSet || mediaSource.readyState !== "open") return;
      if (Number.isFinite(eventDuration) && eventDuration > 0) {
        try {
          mediaSource.duration = eventDuration;
          durationSet = true;
        } catch { /* retry after next append */ }
      }
    }
    async function evict(keep = WATCH_BEHIND_SECS) {
      const r = ranges();
      if (!r.length) return false;
      const end = cursor() - keep;
      if (end <= r.start(0) + 0.5) return false;
      await update(() => buffer.remove(0, end));
      return true;
    }
    // Retain and retry the exact fragment across QuotaExceededError once playback frees room.
    async function appendBytes(bytes, current) {
      while (current()) {
        try {
          await update(() => buffer.appendBuffer(bytes));
          return true;
        } catch (err) {
          if (err?.name !== "QuotaExceededError") throw err;
          if (!current()) return false;
          const ahead = bufferedAhead();
          if (ahead > 0) forwardSecs = Math.max(8, Math.min(forwardSecs, Math.floor(ahead * 0.7)));
          const freed = await evict(0);
          if (!current()) return false;
          if (!freed) await waitWake(150);
        }
      }
      return false;
    }
    function peekBox(buf) {
      if (buf.byteLength < 8) return null;
      const view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
      let len = view.getUint32(0, false);
      const type = String.fromCharCode(buf[4], buf[5], buf[6], buf[7]);
      if (len === 1) {
        if (buf.byteLength < 16) return null;
        len = Number(view.getBigUint64(8, false));
      }
      if (!Number.isFinite(len) || len < 8) return null;
      return { len, type };
    }
    function concatBytes(a, b) {
      if (!a.byteLength) return b;
      const out = new Uint8Array(a.byteLength + b.byteLength);
      out.set(a, 0);
      out.set(b, a.byteLength);
      return out;
    }
    function onSourceClose() {
      cleanup();
    }
    function cleanup() {
      if (cleaned) return;
      cleaned = true;
      stopped = true;
      wake();
      mediaSource.removeEventListener("sourceclose", onSourceClose);
      pendingInline?.controller?.abort();
      pendingInline = null;
      controller?.abort();
      controller = null;
      abortUpdate?.();
      fallback?.destroy();
      fallback = null;
      // No endOfStream() here either (see createFeeder).
      URL.revokeObjectURL(objectUrl);
    }
    function fallbackToHls() {
      if (stopped || fallback) return;
      stopped = true;
      wake();
      // Detach old MediaSource's sourceclose listener BEFORE replacing video.src so closing
      // the old MediaSource never runs cleanup() and destroys the newly created HLS feeder.
      mediaSource.removeEventListener("sourceclose", onSourceClose);
      pendingInline?.controller?.abort();
      pendingInline = null;
      controller?.abort();
      controller = null;
      abortUpdate?.();
      URL.revokeObjectURL(objectUrl);
      fallback = createFeeder(video, { ...opts, startAt: pendingSeek() ?? startAt });
    }

    let sourceOpenResolve;
    const sourceOpenPromise = new Promise((resolve) => { sourceOpenResolve = resolve; });

    /**
     * Play the stream from `fromSecs` until the title's real end, a seek or teardown. The brain
     * drops a stream nobody reads for a minute, and a network can cut one: both stop short of the
     * title's end, so the feeder reconnects at the buffered tail once playback needs more media.
     */
    async function pumpFrom(fromSecs, version) {
      const current = () => !stopped && version === seekVersion;
      const timed = Number.isFinite(eventDuration) && eventDuration > 0;
      // A clean end this close to the title's is the title's; both margins shrink with short media.
      const endMargin = timed ? Math.min(5, eventDuration * 0.1) : 0;
      // A container can claim a little more than its media holds. That error belongs to the whole
      // title, so an Event generation that plays only the rest of it gets the same allowance.
      const titleSecs = timed ? eventDuration + (Number(offsetSecs) || 0) : 0;
      const nearEndMargin = Math.min(Math.max(30, titleSecs * 0.05), titleSecs * 0.25);
      /** Until playback needs more media than the buffer holds, and may fetch it. */
      const untilNeeded = async (enough) => {
        while (current() && (!wantsPlay() || !streamingAllowed || (readyFired && bufferedAhead() >= enough))) {
          await waitWake();
        }
      };
      let from = fromSecs;
      let furthest = null; // the furthest tail a connection reached
      let stalls = 0; // connections in a row that got no further
      try {
        while (current()) {
          const cut = await readStream(from, version, current);
          if (!current() || cut === null) return;
          await updates;
          if (!current()) return;
          const end = bufferedEnd();
          const at = end ?? cursor();
          const left = timed ? eventDuration - at : null;
          const nearEnd = timed && left <= nearEndMargin;
          const stuck = furthest !== null && at <= furthest + STREAM_PROGRESS_SECS;
          furthest = Math.max(at, furthest ?? at);
          stalls = stuck ? stalls + 1 : 0;
          const verified = nearEnd && (stalls > 0 || (!vod && sameEnd?.(at)));
          // Only media buffered at the playhead and a clean end prove the title is over. A seek
          // target near the end, or a retry that failed there, does not.
          if (!cut.error && end !== null && (!timed || left <= endMargin || verified)) {
            finishStream();
            return;
          }

          // Reconnect early while that may help; after that, play out the buffer before giving up.
          const early = vod && stalls < 2 && !cut.final;
          const enough = early ? Math.max(4, forwardSecs - 5) : vod ? 4 : 3;
          await untilNeeded(enough);
          if (!current()) return;
          const failure = cut.error || new Error("stream ended early");
          if (!vod) {
            // Each Event generation restarts its timestamps at zero, so only /resume can go on.
            if (!readyFired || sameEnd?.(at)) throw failure;
            onOutside(cursor(), at);
            return;
          }
          if (stalls >= STREAM_RETRY_MS.length || cut.final) throw failure;
          if (stalls > 0) {
            await new Promise((resolve) => { setTimeout(resolve, STREAM_RETRY_MS[stalls]); });
            // The viewer may have paused meanwhile.
            await untilNeeded(enough);
            if (!current()) return;
          }
          const tail = bufferedEnd();
          from = Math.max(0, tail === null ? cursor() : tail - 1);
        }
      } catch (err) {
        if (!current()) return;
        if (!readyFired && src) {
          fallbackToHls();
        } else {
          onFatal?.(err);
        }
      }
    }

    function finishStream() {
      if (mediaSource.readyState === "open" && !buffer.updating) {
        try { mediaSource.endOfStream(); } catch { /* ignore */ }
      }
    }

    /**
     * Append one `/stream.mp4` reply. Resolves when it stops: `error` is null for a clean end,
     * `final` marks a refusal no retry can change. Null means the HLS feeder took over.
     * Throws only what a new connection cannot fix (a rejected append, a failed first request).
     */
    async function readStream(fromSecs, version, current) {
      const inline = version === 0 ? pendingInline : null;
      if (inline) pendingInline = null;
      const req = controller = inline?.controller || new AbortController();
      try {
        let reader;
        let acc = new Uint8Array(0);
        if (inline) {
          reader = inline.reader;
          if (inline.leftover?.byteLength) acc = inline.leftover;
          await sourceOpenPromise;
          if (!current() || !buffer) return null;
        } else {
          let resp;
          try {
            resp = await fetch(streamUrlFor(fromSecs), {
              signal: req.signal,
              credentials: "same-origin",
              cache: "no-store",
            });
          } catch (error) {
            if (!current() || readyFired) return { error };
            throw error;
          }
          if (!current()) return null;
          const unsupported = resp.status === 404 || resp.status === 501 || typeof resp.body?.getReader !== "function";
          // Once playing, a swap to HLS would restart the video element at 0:00.
          if (unsupported && !readyFired) {
            fallbackToHls();
            return null;
          }
          if (unsupported || !resp.ok) {
            const error = Object.assign(new Error(`HTTP ${resp.status}`), { status: resp.status });
            if (!readyFired) throw error;
            return { error, final: unsupported || resp.status < 500 };
          }
          await sourceOpenPromise;
          if (!current() || !buffer) return null;
          reader = resp.body.getReader();
        }

        let initDone = false;
        let pendingInit = new Uint8Array(0);
        let pendingFrag = new Uint8Array(0);
        let sawMoof = false;

        const drainBoxes = async () => {
          let offset = 0;
          while (current()) {
            const box = peekBox(acc.subarray(offset));
            if (!box || offset + box.len > acc.byteLength) break;
            const slice = acc.subarray(offset, offset + box.len);
            offset += box.len;

            if (!initDone) {
              pendingInit = concatBytes(pendingInit, slice);
              if (box.type === "moov") {
                initDone = true;
                // Look ahead: if the first moof+mdat is already in `acc`, coalesce
                // [ftyp+moov+moof+mdat] into ONE appendBuffer() call (saving a Mojo IPC stall).
                let look = offset;
                let hasMoof = false;
                let hasMdat = false;
                while (look < acc.byteLength) {
                  const next = peekBox(acc.subarray(look));
                  if (!next || look + next.len > acc.byteLength) break;
                  if (next.type === "moof") hasMoof = true;
                  else if (next.type === "mdat" && hasMoof) {
                    hasMdat = true;
                    look += next.len;
                    break;
                  }
                  look += next.len;
                }
                if (hasMdat) {
                  const combined = concatBytes(pendingInit, acc.subarray(offset, look));
                  pendingInit = new Uint8Array(0);
                  offset = look;
                  const appended = await appendBytes(combined, current);
                  if (!current()) break;
                  if (appended) {
                    applyDuration();
                    onBuffered?.(ranges());
                    onActivity?.();
                    if (!readyFired && bufferedAhead() > 0) {
                      readyFired = true;
                      onReady?.();
                    }
                  }
                } else {
                  await appendBytes(pendingInit, current);
                  pendingInit = new Uint8Array(0);
                  if (!current()) break;
                  applyDuration();
                  onBuffered?.(ranges());
                }
              }
            } else if (box.type === "moof") {
              if (sawMoof && pendingFrag.byteLength > 0) {
                await appendBytes(pendingFrag, current);
                pendingFrag = new Uint8Array(0);
              }
              pendingFrag = concatBytes(pendingFrag, slice);
              sawMoof = true;
            } else if (box.type === "mdat") {
              pendingFrag = concatBytes(pendingFrag, slice);
              if (sawMoof) {
                const appended = await appendBytes(pendingFrag, current);
                pendingFrag = new Uint8Array(0);
                sawMoof = false;
                if (!current()) break;
                if (appended) {
                  applyDuration();
                  onBuffered?.(ranges());
                  onActivity?.();
                  if (!readyFired && bufferedAhead() > 0) {
                    readyFired = true;
                    onReady?.();
                  }
                  await evict();
                }
              }
            } else if (box.type !== "mfra") {
              pendingFrag = concatBytes(pendingFrag, slice);
            }
          }
          if (offset > 0) acc = acc.slice(offset);
        };

        if (acc.byteLength > 0) {
          await drainBoxes();
        }

        while (current()) {
          while (current() && readyFired && (!wantsPlay() || !streamingAllowed || bufferedAhead() >= forwardSecs)) {
            await waitWake(250);
          }
          if (!current()) break;
          let chunk;
          try {
            chunk = await reader.read();
          } catch (error) {
            return { error };
          }
          if (!current()) break;
          // Only whole fragments were appended, so a new connection starts on a clean parser.
          if (chunk.done) return { error: null };
          if (!chunk.value?.byteLength) continue;
          acc = concatBytes(acc, chunk.value);
          await drainBoxes();
        }
        return null;
      } finally {
        req.abort();
        if (controller === req) controller = null;
      }
    }

    if (isManaged) {
      mediaSource.addEventListener("startstreaming", () => { streamingAllowed = true; wake(); });
      mediaSource.addEventListener("endstreaming", () => { streamingAllowed = false; });
    }
    mediaSource.addEventListener("sourceopen", () => {
      if (stopped) return;
      try {
        buffer = mediaSource.addSourceBuffer(mime);
        buffer.mode = "segments";
      } catch (err) {
        stopped = true;
        onFatal?.(err);
        return;
      }
      sourceOpenResolve();
    }, { once: true });
    mediaSource.addEventListener("sourceclose", onSourceClose, { once: true });
    video.src = objectUrl;
    // Start streaming fetch immediately (or consume inline framed stream), overlapping sourceopen.
    pumpFrom(startAt, seekVersion);

    return {
      seeking(target) {
        if (fallback) {
          fallback.seeking(target);
          return;
        }
        // Event lanes reset output timestamps to 0 on new generations; route seeks through
        // the established resume contract so media/title timelines stay aligned.
        if (!vod) {
          onOutside?.(target);
          return;
        }
        seekVersion += 1;
        controller?.abort();
        wake();
        pumpFrom(target, seekVersion);
      },
      poke() {
        if (fallback) {
          fallback.poke();
          return;
        }
        wake();
      },
      destroy: cleanup,
    };
  }

  /* Session state and the stage. */

  const WATCH_STALL_MS = 15000;
  const WATCH_STARTUP_STALL_MS = 28000;
  const WATCH_RECOVERY_RESET_MS = 30000;
  let watchMedia = null;

  function watchActive() {
    return Boolean(watch.session || watch.opening);
  }

  function watchOffset() {
    return Number(watch.session?.offset_secs) || 0;
  }

  function watchPath(session, tail = "") {
    return `/api/v1/watch/${encodeURIComponent(session.sid)}${tail}`;
  }

  function titleTime() {
    const media = watch.pendingSeek !== null ? watch.pendingSeek : Number(watchVideo.currentTime) || 0;
    return media + watchOffset();
  }

  function watchDuration() {
    const known = Number(watch.session?.duration_secs);
    if (known > 0) return known;
    const media = Number(watchVideo.duration);
    return Number.isFinite(media) && media > 0 ? media + watchOffset() : 0;
  }

  function seekTitle(seconds) {
    if (!watch.session || watch.lane?.kind === "handoff") return;
    const duration = watchDuration();
    const at = Math.max(0, Math.min(duration > 0 ? duration - 1 : Infinity, seconds));
    const target = at - watchOffset();
    watch.shortEnd = null;
    if (watch.session.playlist === "event") {
      const generated = watchVideo.seekable;
      const outsideNative = watch.lane.kind === "native" && generated &&
        (generated.length ? target < generated.start(0) || target >= generated.end(generated.length - 1) : target > 0);
      if (target < 0 || watchMedia?.resuming || outsideNative) {
        resumeHere(at);
        return;
      }
    }
    queueWatchSeek(Math.max(0, target));
  }

  function queueWatchSeek(target) {
    if (!watchMedia) return;
    watchMedia.seekVersion++;
    watchMedia.sample = null;
    watch.pendingSeek = target;
    watch.feeder?.seeking(target);
    if (watchMedia.metadata) pointVideoAt(target);
    applyPendingSeek();
    renderWatchTimes();
  }

  function pointVideoAt(target) {
    if (Math.abs(watchVideo.currentTime - target) < 0.001) return true;
    watchMedia.internalSeek = target;
    try {
      watchVideo.currentTime = target;
      return true;
    } catch {
      watchMedia.internalSeek = null;
      return false;
    }
  }

  function applyPendingSeek(buffered = watchVideo.buffered) {
    const target = watch.pendingSeek;
    if (!watchMedia?.metadata || target === null) return;
    const mse = watch.lane?.kind === "mse";
    for (let i = 0; i < (buffered?.length ?? 0); i++) {
      const start = buffered.start(i);
      const end = buffered.end(i);
      if (target >= end) continue;
      if (target >= start || start - target < 2) {
        const resolved = target >= start ? target : Math.min(start + 0.01, (start + end) / 2);
        if (pointVideoAt(resolved)) watch.pendingSeek = null;
      }
      break;
    }
    // Native playback needs its seek before it can download the requested range.
    if (!mse && watch.pendingSeek !== null) pointVideoAt(target);
  }

  function seekBy(delta) {
    seekTitle(titleTime() + delta);
  }

  function setHold(text) {
    watch.hold = text || "";
    setText($("watch-hold"), watch.hold);
  }

  const watchDiag = [];
  function recordWatchDiag(phase, extra = null) {
    watchDiag.push({
      phase,
      at: Date.now(),
      lane: watch.lane?.kind || null,
      muted: Boolean(watchVideo?.muted),
      volume: Number(watchVideo?.volume ?? 1),
      readyState: Number(watchVideo?.readyState ?? 0),
      audioBytes: Number(watchVideo?.webkitAudioDecodedByteCount ?? 0),
      ...(extra || {}),
    });
    if (watchDiag.length > 48) watchDiag.shift();
  }

  function primeVideo() {
    // Only Apple/WebKit (iOS or Safari on macOS) requires an in-gesture play() to unlock
    // the element across async network calls. On Android/desktop Chromium (including macOS
    // Chromium), calling play() on a sourceless <video> can leave Bluetooth A2DP silent (#75).
    try {
      watchVideo.muted = false;
      watchVideo.volume = 1;
      const caps = screenCaps();
      if (hereScreen.platform === "ios" || (hereScreen.platform === "macos" && caps.prefer_native_hls)) {
        const attempt = watchVideo.play?.();
        attempt?.catch?.(() => {});
      }
    } catch { /* nothing to unlock */ }
  }

  function tryPlay() {
    const media = watchMedia;
    if (!media || media.failed) return;
    if (media.resuming) {
      media.resuming.autoplay = true;
      return;
    }
    media.autoplayPending = false;
    const attemptId = ++media.playAttempt;
    setPlayIntent(true);
    try { watchVideo.muted = false; watchVideo.volume = 1; } catch { /* ignore */ }
    recordWatchDiag("play");
    const rejected = (err) => {
      if (watchMedia !== media || attemptId !== media.playAttempt || !media.wantPlay) return;
      recordWatchDiag("play_error", { error: err?.name || "error" });
      if (err?.name === "NotAllowedError") {
        setPlayIntent(false);
        setHold("Tap play to start");
        renderWatch();
      } else if (err?.name !== "AbortError") recoverWatch(media);
    };
    try {
      const attempt = watchVideo.play?.();
      attempt?.catch?.(rejected);
    } catch (err) {
      rejected(err);
    }
  }

  function setPlayIntent(wanted) {
    const media = watchMedia;
    if (!media || media.failed) return;
    media.wantPlay = wanted;
    if (wanted) {
      armStallTimer(media);
      watch.feeder?.poke();
    } else {
      clearTimeout(media.stallTimer);
      media.stallTimer = 0;
    }
  }

  function armStallTimer(media) {
    if (media.stallTimer || !media.wantPlay || media.resuming || media.failed) return;
    const delay = media.started ? WATCH_STALL_MS : WATCH_STARTUP_STALL_MS;
    media.stallTimer = setTimeout(() => {
      media.stallTimer = 0;
      if (watchMedia === media && media.wantPlay && !watchVideo.ended) recoverWatch(media);
    }, delay);
  }

  function touchStallTimer(media) {
    if (!media || watchMedia !== media || !media.wantPlay || media.resuming || media.failed) return;
    clearTimeout(media.stallTimer);
    media.stallTimer = 0;
    armStallTimer(media);
  }

  // A progress position can jump on Catch, a timeline correction or a
  // seek. Count elapsed playback only between adjacent moving frames.
  function sampleWatchTime(media) {
    const previous = media.sample;
    const position = watchVideo.currentTime;
    if (!media.wantPlay || watchVideo.paused || watchVideo.seeking ||
        watch.pendingSeek !== null || !Number.isFinite(position)) {
      media.sample = null;
      return;
    }
    const now = performance.now();
    media.sample = { now, position };
    if (!previous || !watch.claimed) return;
    const elapsed = (now - previous.now) / 1000;
    const step = position - previous.position;
    if (elapsed > 0 && elapsed <= 5 && step > 0 && step <= 5) {
      watch.watchedSecs += Math.min(step, elapsed);
    }
  }

  function watchProgress() {
    const media = watchMedia;
    if (media) sampleWatchTime(media);
    if (!media?.wantPlay || watch.pendingSeek !== null || watchVideo.seeking) return;
    const at = watchVideo.currentTime;
    if (Math.abs(at - media.lastTime) < 0.05) return;
    media.started = true;
    media.lastTime = at;
    const now = Date.now();
    if (!media.sustainedSince) media.sustainedSince = now;
    else if (media.recoveryUsed && now - media.sustainedSince >= WATCH_RECOVERY_RESET_MS) {
      media.recoveryUsed = false;
    }
    clearTimeout(media.stallTimer);
    media.stallTimer = 0;
    armStallTimer(media);
  }

  function recoverWatch(media) {
    if (!media || watchMedia !== media || media.failed || media.resuming) return;
    if (media.recoveryUsed) {
      failWatch(media);
      return;
    }
    const at = titleTime();
    const options = { at, autoplay: media.wantPlay, recoveryUsed: true };
    if (watch.session.playlist === "event") resumeHere(at, options);
    else attachSession(watch.session, options);
  }

  function failWatch(media) {
    media.failedAt = titleTime();
    pauseVideo({ report: false });
    media.failed = true;
    clearTimeout(watch.holdTimer);
    watch.feeder?.destroy();
    watch.feeder = null;
    watch.lane = { kind: "handoff" };
    setHold("Playback stalled here. You can retry or open it in another app.");
    $("watch-retry-btn").hidden = false;
    updateSkipPill(media.failedAt);
    renderWatch();
  }

  /** Retry after failWatch(): start this lane again where it stopped, with a fresh automatic recovery. */
  function retryWatch() {
    const session = watch.session;
    const media = watchMedia;
    if (!session || !media?.failed) return;
    const at = media.failedAt;
    const options = { autoplay: true, recoveryUsed: false };
    watch.shortEnd = null;
    $("watch-retry-btn").hidden = true;
    if (session.playlist === "event") {
      // resumeHere() asks the Brain for a new playlist, and ignores a player that is still marked failed.
      media.failed = false;
      watch.lane = watchLaneFor(session, screenCaps());
      resumeHere(at, options);
    } else {
      attachSession(session, { at, ...options });
    }
  }

  function pauseVideo({ report = true } = {}) {
    // Stop may land between two timeupdate events.
    if (watchMedia) sampleWatchTime(watchMedia);
    setPlayIntent(false);
    if (watchMedia?.resuming) watchMedia.resuming.autoplay = false;
    // Only a playing video fires "pause"; a stale flag would swallow the next real report.
    if (!report && watchVideo.paused === false) watch.skipPauseReport = true;
    try { watchVideo.pause?.(); } catch { /* already stopped */ }
  }

  function detachMedia() {
    const hadFeeder = Boolean(watch.feeder);
    if (watchMedia) {
      clearTimeout(watchMedia.stallTimer);
      clearTimeout(watchMedia.subDeferTimer);
      if (watchMedia.frame !== null) watchVideo.cancelVideoFrameCallback?.(watchMedia.frame);
      watchMedia = null;
    }
    watch.pendingInlineStream?.controller?.abort();
    watch.pendingInlineStream = null;
    watch.feeder?.destroy();
    watch.feeder = null;
    watch.pendingSeek = null;
    try { watchVideo.disableRemotePlayback = false; } catch { /* read-only in stub */ }
    for (const track of watchVideo.querySelectorAll?.("track") || []) track.remove?.();
    const hadSource = hadFeeder || Boolean(watchVideo.hasAttribute?.("src") || watchVideo.currentSrc || watchVideo.src) || watchVideo.paused === false;
    if (hadSource) {
      try {
        watchVideo.removeAttribute?.("src");
        watchVideo.load?.();
      } catch { /* nothing loaded */ }
    }
  }

  function attachSession(session, { at = null, autoplay = true, recoveryUsed = false } = {}) {
    const inlineStream = watch.pendingInlineStream?.sid === session.sid ? watch.pendingInlineStream : null;
    if (inlineStream) watch.pendingInlineStream = null;
    detachMedia();
    $("watch-retry-btn").hidden = true;
    const lane = watchLaneFor(session, screenCaps());
    watch.lane = lane;
    if (lane.kind === "handoff") {
      inlineStream?.controller?.abort();
      setHold(handoffHoldText(session));
      renderWatch();
      return;
    }
    const titleStart = at !== null ? at : Number(session.start_secs) || 0;
    const mediaStart = Math.max(0, titleStart - (Number(session.offset_secs) || 0));
    watch.pendingSeek = mediaStart;
    const media = watchMedia = {
      metadata: false, started: false, internalSeek: null, seekVersion: 0, frame: null,
      wantPlay: autoplay, autoplayPending: autoplay, playAttempt: 0, lastTime: mediaStart, stallTimer: 0,
      sustainedSince: 0, resuming: null, recoveryUsed, failed: false, failedAt: mediaStart,
    };
    clearTimeout(watch.holdTimer);
    setHold("Getting it ready…");
    if (autoplay) setPlayIntent(true);
    const src = new URL(lane.src, location.href).href;
    const eventDuration = Number.isFinite(session.duration_secs)
      ? Math.max(0, Number(session.duration_secs) - (Number(session.offset_secs) || 0))
      : null;
    let subsAttached = false;
    const attachDeferredSubs = () => {
      if (subsAttached || watchMedia !== media) return;
      subsAttached = true;
      clearTimeout(media.subDeferTimer);
      addSubtitleTracks(session);
    };
    if (lane.kind === "mse") {
      const feederOpts = {
        src,
        streamUrl: lane.streamUrl ? new URL(lane.streamUrl, location.href).href : null,
        mime: lane.mime,
        vod: session.playlist === "vod",
        startAt: mediaStart,
        offsetSecs: Number(session.offset_secs) || 0,
        eventDuration,
        inlineStream,
        wantsPlay: () => media.wantPlay,
        pendingSeek: () => watch.pendingSeek,
        onBuffered: (r) => { applyPendingSeek(r); },
        onReady: () => {
          recordWatchDiag("ready");
          attachDeferredSubs();
          if (watchMedia === media && media.autoplayPending) tryPlay();
        },
        onActivity: () => touchStallTimer(media),
        onFatal: () => recoverWatch(media),
        // `end` is set when an Event stream stopped short. It is kept across automatic resumes, so
        // a generation that stops at the same place again is not resumed forever. What the viewer
        // asks for (a seek, Retry, another soundtrack) starts afresh.
        onOutside: (target, end = null) => {
          const offset = watchOffset();
          watch.shortEnd = end === null ? null : { sid: session.sid, from: target + offset, end: end + offset };
          resumeHere(target + offset);
        },
        sameEnd: (at) => {
          const seen = watch.shortEnd;
          const end = at + watchOffset();
          return seen?.sid === session.sid && end >= seen.from - 1 && end <= seen.end + EVENT_PROGRESS_SECS;
        },
      };
      watch.feeder = feederOpts.streamUrl
        ? createStreamFeeder(watchVideo, feederOpts)
        : createFeeder(watchVideo, feederOpts);
      // Defer embedded subtitle window fetches until Frame 0 is buffered (or 300 ms cap)
      // so /subs/0.vtt never competes with Frame 0 on the Debrid WAN link.
      media.subDeferTimer = setTimeout(attachDeferredSubs, 300);
    } else {
      inlineStream?.controller?.abort();
      watchVideo.src = src;
      addSubtitleTracks(session);
    }
    renderWatch();
  }

  function parseVttTimestamp(raw) {
    const parts = String(raw || "").trim().replace(",", ".").split(":");
    if (parts.length !== 2 && parts.length !== 3) return null;
    if (parts.some((p) => p === "")) return null;
    const nums = parts.map(Number);
    if (nums.some((n) => !Number.isFinite(n) || n < 0)) return null;
    return parts.length === 3 ? nums[0] * 3600 + nums[1] * 60 + nums[2] : nums[0] * 60 + nums[1];
  }

  function parseAssSubtitles(text) {
    const cues = [];
    const lines = text.split("\n");
    let inEvents = false;
    let startIdx = 1;
    let endIdx = 2;
    let textIdx = 9;
    let hasSectionHeader = false;
    for (const rawLine of lines) {
      const trimmed = rawLine.trim();
      if (!trimmed) continue;
      if (/^\[[^\]]+\]$/.test(trimmed)) {
        hasSectionHeader = true;
        inEvents = trimmed.toLowerCase() === "[events]";
        continue;
      }
      if (hasSectionHeader && !inEvents) continue;
      if (/^format\s*:/i.test(trimmed)) {
        const cols = trimmed.slice(trimmed.indexOf(":") + 1).split(",").map((c) => c.trim().toLowerCase());
        const s = cols.indexOf("start");
        const e = cols.indexOf("end");
        const t = cols.indexOf("text");
        if (s >= 0) startIdx = s;
        if (e >= 0) endIdx = e;
        if (t >= 0) textIdx = t;
        continue;
      }
      if (!/^dialogue\s*:/i.test(trimmed)) continue;
      const body = trimmed.slice(trimmed.indexOf(":") + 1).trimStart();
      const fields = [];
      let cursor = 0;
      for (let i = 0; i < textIdx; i++) {
        const comma = body.indexOf(",", cursor);
        if (comma < 0) break;
        fields.push(body.slice(cursor, comma).trim());
        cursor = comma + 1;
      }
      if (fields.length < textIdx) continue;
      const rawText = body.slice(cursor);
      // Skip ASS vector drawing commands (`{\p1}...`) so shapes never render as coordinate text.
      if (/\{[^}]*\\p[1-9]\b[^}]*\}/.test(rawText)) continue;
      const start = parseVttTimestamp(fields[startIdx]);
      const end = parseVttTimestamp(fields[endIdx]);
      if (start === null || end === null || end <= start) continue;
      const cleanText = rawText
        .replace(/\{[^}]*\}/g, "")
        .replace(/\\[Nn]/g, "\n")
        .replace(/\\h/g, " ")
        .split("\n")
        .map((l) => l.trim())
        .filter((l) => l.length > 0)
        .join("\n");
      if (!cleanText) continue;
      cues.push({ start, end, line: null, align: null, text: cleanText });
    }
    return { note: null, cues };
  }

  /** Parse WebVTT, SRT, or ASS/SSA with optional `NOTE velvet from=... until=... complete=0|1` window header. */
  function parseWebVtt(raw) {
    const text = String(raw || "").replace(/^\uFEFF/, "").replace(/\r\n?/g, "\n");
    if (/(?:^|\n)\s*\[Events\]/i.test(text) || /(?:^|\n)\s*Dialogue\s*:/i.test(text)) {
      return parseAssSubtitles(text);
    }
    let note = null;
    const cues = [];
    const blocks = text.split(/\n[ \t]*\n+/);
    for (const block of blocks) {
      const lines = block.split("\n").map((l) => l.trimEnd()).filter((l) => l.length > 0);
      if (!lines.length) continue;
      for (const l of lines) {
        const m = /^NOTE\s+velvet\s+from=([0-9.]+)\s+until=([0-9.]+)\s+complete=([01])\b/.exec(l.trim());
        if (m) {
          note = { from: Number(m[1]), until: Number(m[2]), complete: m[3] === "1" };
        }
      }
      if (/^(?:NOTE|STYLE|REGION)(?:\s|$)/.test(lines[0].trim())) continue;
      const arrowIdx = lines.findIndex((l) => l.includes("-->"));
      if (arrowIdx < 0) continue;
      const [startRaw, rest] = lines[arrowIdx].split(/\s*-->\s*/);
      if (rest === undefined) continue;
      const [endRaw, ...settings] = rest.trim().split(/\s+/);
      const start = parseVttTimestamp(startRaw);
      const end = parseVttTimestamp(endRaw);
      if (start === null || end === null || end <= start) continue;
      const body = lines.slice(arrowIdx + 1).join("\n").trim();
      if (!body) continue;
      let line = null;
      let align = null;
      for (const token of settings) {
        if (token.startsWith("line:")) {
          const val = token.slice(5);
          if (val.endsWith("%")) {
            const pct = Number(val.slice(0, -1));
            if (Number.isFinite(pct)) line = { value: Math.min(100, Math.max(0, pct)), pct: true };
          } else {
            const num = Number(val);
            if (Number.isFinite(num)) line = { value: num, pct: false };
          }
        } else if (token.startsWith("align:")) {
          const a = token.slice(6);
          if (a === "left" || a === "center" || a === "right" || a === "start" || a === "end") align = a;
        }
      }
      cues.push({ start, end, line, align, text: body });
    }
    return { note, cues };
  }

  function formatVttTimestamp(secs) {
    const totalMs = Math.max(0, Math.round(secs * 1000));
    const ms = totalMs % 1000;
    const totalSecs = Math.floor(totalMs / 1000);
    const s = totalSecs % 60;
    const m = Math.floor(totalSecs / 60) % 60;
    const h = Math.floor(totalSecs / 3600);
    return `${String(h).padStart(2, "0")}:${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}.${String(ms).padStart(3, "0")}`;
  }

  function cuesToWebVtt(cues, offset = 0) {
    const out = ["WEBVTT", ""];
    for (const c of cues) {
      const start = Math.max(0, c.start - offset);
      const end = Math.max(0, c.end - offset);
      if (end <= start) continue;
      const settings = [];
      if (c.line) settings.push(c.line.pct ? `line:${Math.min(100, Math.max(0, c.line.value))}%` : `line:${c.line.value}`);
      if (c.align) settings.push(`align:${c.align}`);
      out.push(`${formatVttTimestamp(start)} --> ${formatVttTimestamp(end)}${settings.length ? ` ${settings.join(" ")}` : ""}`);
      out.push(c.text);
      out.push("");
    }
    return out.join("\n");
  }

  function needsVttConversion(sub) {
    const fmt = String(sub?.format || "").toLowerCase();
    if (fmt && fmt !== "vtt" && fmt !== "webvtt") return true;
    const raw = String(sub?.vtt_url || "");
    const pathPart = raw.split("?")[0].toLowerCase();
    return /\.(?:srt|ass|ssa)$/.test(pathPart) || (pathPart.startsWith("/api/v1/subtitles/file/") && !pathPart.endsWith(".vtt"));
  }

  function revokeSubBlobUrl() {
    if (watch.subBlobUrl && typeof URL !== "undefined" && typeof URL.revokeObjectURL === "function") {
      try { URL.revokeObjectURL(watch.subBlobUrl); } catch { /* ignore */ }
    }
    watch.subBlobUrl = null;
  }

  const END_OF_TITLE = 1e9;

  function mergeCoveredRanges(ranges, from, until) {
    if (!Number.isFinite(from) || !Number.isFinite(until) || until <= from) return ranges;
    const next = [...ranges, [from, until]].sort((a, b) => a[0] - b[0]);
    const out = [];
    for (const [s, e] of next) {
      const last = out.at(-1);
      if (last && s <= last[1] + 0.5) last[1] = Math.max(last[1], e);
      else out.push([s, e]);
    }
    return out;
  }

  function coveredUntilAt(ranges, t) {
    for (const [s, e] of ranges) {
      if (t >= s - 0.5 && t <= e + 0.5) return e;
    }
    return null;
  }

  function canUseScriptTextTrack() {
    return typeof watchVideo.addTextTrack === "function" && typeof globalThis.VTTCue === "function";
  }

  function ensureScriptTextTrack() {
    if (!watch.subTrack && canUseScriptTextTrack()) {
      watch.subTrack = watchVideo.addTextTrack("subtitles", "Subtitles", "");
      if (watch.subTrack) {
        watch.subTrack.mode = "disabled";
        watch.subTrack.addEventListener?.("cuechange", renderSubtitleOverlay);
      }
    }
    return watch.subTrack;
  }

  function clearScriptCues() {
    const track = watch.subTrack;
    if (track?.cues) {
      const list = Array.from(track.cues);
      for (const cue of list) {
        try { track.removeCue(cue); } catch { /* cue already removed */ }
      }
    }
    if (track) track.mode = "disabled";
  }

  function resetScriptSubState() {
    watch.subState.gen += 1;
    watch.subtitleClock = null;
    watch.subState.sid = "";
    watch.subState.subId = -1;
    watch.subState.url = "";
    watch.subState.wanted = "";
    watch.subState.progressive = false;
    watch.subState.cuesByKey = new Map();
    watch.subState.covered = [];
    watch.subState.complete = false;
    watch.subState.inflight = false;
    watch.subState.backoffMs = 0;
    watch.subState.retryAt = 0;
    clearScriptCues();
  }

  function makeVttCue(entry, offset) {
    const shift = Number(watch.subOffset) || 0;
    const start = Math.max(0, entry.start + shift - offset);
    const end = Math.max(0, entry.end + shift - offset);
    if (end <= start) return null;
    const cue = new globalThis.VTTCue(start, end, entry.text);
    if (entry.line) {
      try {
        if (entry.line.pct) {
          cue.snapToLines = false;
          cue.line = Math.min(100, Math.max(0, entry.line.value));
        } else {
          cue.line = entry.line.value;
        }
      } catch { /* ignore browser-rejected cue line */ }
    }
    if (entry.align) {
      try { cue.align = entry.align; } catch { /* ignore browser-rejected cue align */ }
    }
    return cue;
  }

  function rebaseScriptSubtitles() {
    const track = watch.subTrack;
    if (!track || watch.subState.subId < 0) return;
    const offset = watchOffset();
    watch.subState.offset = offset;
    const list = track.cues ? Array.from(track.cues) : [];
    for (const cue of list) {
      try { track.removeCue(cue); } catch { /* ignore */ }
    }
    for (const entry of watch.subState.cuesByKey.values()) {
      const cue = makeVttCue(entry, offset);
      entry.cue = cue;
      if (cue) {
        try { track.addCue(cue); } catch { /* ignore */ }
      }
    }
    track.mode = watch.subId >= 0 ? "showing" : "disabled";
  }

  /** The subtitle and timing a URL asks for, without the media revision and session token. */
  function subtitleKey(raw) {
    const url = new URL(raw, location.href);
    url.searchParams.delete("v");
    url.searchParams.delete("c");
    return url.pathname + url.search;
  }

  /** The cues on screen now have the timing last asked for. */
  function settleClock(sub) {
    const clock = watch.subtitleClock;
    if (!clock?.variant || clock.id !== sub.sync_id || clock.original === clock.nextOriginal) return;
    clock.original = clock.nextOriginal;
    renderSubsSheet();
  }

  async function fetchSubtitleWindow(session, sub, fromSecs, { swap = false, gen } = {}) {
    const st = watch.subState;
    if (st.gen !== gen || watch.session?.sid !== session.sid || watch.subId !== sub.id) return;
    st.inflight = true;
    st.request = sub.vtt_url;
    const key = subtitleKey(sub.vtt_url);
    const sep = sub.vtt_url.includes("?") ? "&" : "?";
    const reqUrl = new URL(`${sub.vtt_url}${sep}from=${Math.max(0, fromSecs).toFixed(3)}`, location.href).href;
    const prevMaxUntil = st.covered.length ? st.covered[st.covered.length - 1][1] : -1;
    try {
      const resp = await fetch(reqUrl, { credentials: "same-origin" });
      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
      const raw = await resp.text();
      if (st.gen !== gen || watch.session?.sid !== session.sid || watch.subId !== sub.id) return;
      const track = ensureScriptTextTrack();
      if (!track) return;
      const parsed = parseWebVtt(raw);
      if (swap) {
        // The cues on screen are only given up for ones that cover the same moment. One that ends
        // just before it does not: no margin here.
        const { from, until, complete } = parsed.note || (parsed.cues.length ? { from: 0, until: END_OF_TITLE } : {});
        const at = Math.max(0, titleTime());
        if (!(from <= at && at < (complete ? END_OF_TITLE : until))) throw new Error("no captions here yet");
      }
      st.url = key;
      if (swap) {
        clearScriptCues();
        st.cuesByKey = new Map();
        st.covered = [];
        st.complete = false;
      }
      const offset = watchOffset();
      st.offset = offset;
      for (const c of parsed.cues) {
        const key = `${c.start.toFixed(3)}|${c.end.toFixed(3)}|${c.text}`;
        if (st.cuesByKey.has(key)) continue;
        const entry = { ...c, cue: null };
        const cue = makeVttCue(entry, offset);
        entry.cue = cue;
        st.cuesByKey.set(key, entry);
        if (cue) {
          try { track.addCue(cue); } catch { /* ignore */ }
        }
      }
      if (parsed.note) {
        // `complete` means nothing follows the window. What precedes it may still be missing.
        const until = parsed.note.complete ? END_OF_TITLE : parsed.note.until;
        st.covered = mergeCoveredRanges(st.covered, parsed.note.from, until);
        st.complete = st.covered.length === 1 && st.covered[0][0] <= 0.5 && st.covered[0][1] >= END_OF_TITLE;
        const newMaxUntil = st.covered.length ? st.covered[st.covered.length - 1][1] : -1;
        if (!st.complete && newMaxUntil <= prevMaxUntil && !swap) {
          st.backoffMs = st.backoffMs ? Math.min(8000, st.backoffMs * 2) : 2000;
          st.retryAt = Date.now() + st.backoffMs;
        } else {
          st.backoffMs = 0;
          st.retryAt = 0;
        }
      } else {
        st.complete = !sub.progressive;
      }
      track.mode = watch.subId === sub.id ? "showing" : "disabled";
      // A paused picture sends no timeupdate: draw the new cues now.
      renderSubtitleOverlay();
      settleClock(sub);
    } catch {
      if (st.gen === gen) {
        st.backoffMs = st.backoffMs ? Math.min(8000, st.backoffMs * 2) : 2000;
        st.retryAt = Date.now() + st.backoffMs;
      }
    } finally {
      if (st.gen === gen) st.inflight = false;
    }
  }

  function pokeSubtitles({ sought = false } = {}) {
    const session = watch.session;
    const st = watch.subState;
    if (!session || st.subId < 0 || st.inflight) return;
    const swapping = st.url !== st.wanted;
    if (!swapping && (!st.progressive || st.complete)) return;
    if (!sought && Date.now() < st.retryAt) return;
    if (swapping) {
      // The last try failed. The old cues stay up until this one lands.
      addSubtitleTracks(session);
      return;
    }
    const sub = (session.subtitles || []).find((s) => s.id === st.subId);
    if (!sub) return;
    const pos = Math.max(0, titleTime());
    const until = coveredUntilAt(st.covered, pos);
    if (until === null) {
      fetchSubtitleWindow(session, sub, Math.max(0, pos - 15), { swap: false, gen: st.gen });
    } else if (pos + 45 > until) {
      fetchSubtitleWindow(session, sub, Math.max(0, until - 5), { swap: false, gen: st.gen });
    }
  }

  function applyTiming(session, sub, original) {
    const clock = watch.subtitleClock;
    if (!clock?.variant || clock.id !== sub.sync_id) return;
    const url = new URL(sub.vtt_url, location.href);
    url.searchParams.delete("original");
    url.searchParams.delete("timing");
    if (original) url.searchParams.set("original", "1");
    else url.searchParams.set("timing", clock.variant);
    clock.nextOriginal = original;
    sub.vtt_url = url.pathname + url.search;
    addSubtitleTracks(session);
  }

  function pollSubtitleTiming(session, sub) {
    const id = sub?.sync_id;
    if (!id) { watch.subtitleClock = null; return; }
    const original = watch.subOriginal.has(`${session.sid}|${sub.id}`);
    const prev = watch.subtitleClock;
    if (prev?.sid === session.sid && prev.id === id && prev.audio === session.audio_index) {
      if (prev.variant) {
        const url = new URL(sub.vtt_url, location.href);
        url.searchParams.set(prev.nextOriginal ? "original" : "timing", prev.nextOriginal ? "1" : prev.variant);
        sub.vtt_url = url.pathname + url.search;
      }
      return;
    }
    const clock = watch.subtitleClock = { sid: session.sid, id, audio: session.audio_index };
    if (original) {
      const url = new URL(sub.vtt_url, location.href);
      url.searchParams.set("original", "1");
      sub.vtt_url = url.pathname + url.search;
    }
    const live = () => watch.subtitleClock === clock && watch.session?.sid === session.sid &&
      watch.session.audio_index === clock.audio && watch.subId === sub.id;
    async function poll(left) {
      if (!live()) return;
      try {
        const info = await apiJson("/api/v1/subtitles/sync?id=" + encodeURIComponent(id), { includeSetupToken: false });
        if (!live()) return;
        if (info.state === "pending" && left > 1) {
          // A busy Brain keeps the question open, so ask on, but rarely.
          setTimeout(() => poll(left - 1), left > 18 ? 1000 : 10000);
          return;
        }
        const active = watch.session.subtitles.find((s) => s.id === sub.id);
        if (!active || active.sync_id !== id) return;
        if (!watch.subTouched && info.auto_subtitle != null && watch.session.subtitles.some((s) => s.id === Number(info.auto_subtitle))) {
          watch.session.auto_subtitle = Number(info.auto_subtitle);
          if (autoPickSubtitle(watch.session)) { addSubtitleTracks(watch.session); renderWatch(); return; }
        }
        if (info.state !== "timed" || !info.variant) return;
        clock.variant = info.variant;
        applyTiming(watch.session, active, watch.subOriginal.has(`${session.sid}|${sub.id}`));
      } catch { /* The published track stays playable. */ }
    }
    poll(40);
  }

  function addSubtitleTracks(session) {
    const active = (session?.subtitles || []).find((s) => s.id === watch.subId) || null;
    pollSubtitleTiming(session, active);
    if (canUseScriptTextTrack()) {
      // Remove any legacy <track> elements once script-owned TextTrack is active.
      if (watch.activeTrackEl) {
        if (watch.activeTrackEl.track) watch.activeTrackEl.track.mode = "disabled";
        watch.activeTrackEl.remove?.();
        watch.activeTrackEl = null;
      }
      for (const track of watchVideo.querySelectorAll?.("track") || []) {
        if (track.track) track.track.mode = "disabled";
        track.remove?.();
      }
      if (!active) {
        resetScriptSubState();
        applySubs();
        return;
      }
      const st = watch.subState;
      const wanted = subtitleKey(active.vtt_url);
      const known = st.sid === session.sid && st.subId === active.id;
      // Whatever is on screen moves with the player's clock at once, loaded anew or not.
      if (st.sid === session.sid && st.offset !== watchOffset()) rebaseScriptSubtitles();
      // A load under an old media revision is refused, so only an identical one is waited for.
      if (known && (st.url === wanted || (st.inflight && st.request === active.vtt_url))) {
        if (st.url === wanted) {
          // Going back to the timing on screen: drop a change that has not landed.
          if (st.wanted !== wanted) {
            st.gen += 1;
            st.inflight = false;
          }
          st.wanted = wanted;
          rebaseScriptSubtitles();
          settleClock(active);
        }
        st.progressive = Boolean(active.progressive);
        applySubs();
        return;
      }
      // Switch to a new track: fetch its first window before swapping cues so captions never blink.
      const swap = st.subId >= 0 && st.sid === session.sid;
      st.gen += 1;
      const gen = st.gen;
      if (!known || st.wanted !== wanted) {
        st.backoffMs = 0;
        st.retryAt = 0;
      }
      if (!known) st.url = "";
      st.sid = session.sid;
      st.subId = active.id;
      st.wanted = wanted;
      st.progressive = Boolean(active.progressive);
      st.inflight = false;
      if (!swap) {
        st.cuesByKey = new Map();
        st.covered = [];
        st.complete = false;
        clearScriptCues();
      }
      ensureScriptTextTrack();
      applySubs();
      fetchSubtitleWindow(session, active, Math.max(0, titleTime() - 15), { swap, gen });
      return;
    }

    // Fallback `<track>` path (environments without `addTextTrack`/`VTTCue`): skip remount when unchanged.
    const nextUrl = active ? new URL(active.vtt_url, location.href).href : "";
    if (
      active &&
      watch.activeTrackEl &&
      watch.activeTrackEl.id === `watch-sub-${active.id}` &&
      (watch.activeTrackEl.dataset?.sourceUrl || watch.activeTrackEl.src) === nextUrl
    ) {
      applySubs();
      return;
    }
    if (watch.activeTrackEl) {
      if (watch.activeTrackEl.track) watch.activeTrackEl.track.mode = "disabled";
      watch.activeTrackEl.remove?.();
      watch.activeTrackEl = null;
    }
    revokeSubBlobUrl();
    for (const track of watchVideo.querySelectorAll?.("track") || []) {
      if (track.track) track.track.mode = "disabled";
      track.remove?.();
    }
    // Mount at most ONE <track> element (the single active choice). Mounting every
    // subtitle candidate lets Chrome's automatic track selector enable multiple English
    // tracks at once (e.g. SDH + regular), and real HTML5 TextTrack.id is "" for <track>.
    if (active) {
      const mountTrack = (srcUrl) => {
        const track = document.createElement("track");
        track.kind = "subtitles";
        track.label = active.label || "Subtitles";
        if (active.lang) track.srclang = active.lang;
        track.id = `watch-sub-${active.id}`;
        track.default = true;
        if (track.dataset) track.dataset.sourceUrl = nextUrl;
        track.src = srcUrl;
        watchVideo.append(track);
        track.track?.addEventListener?.("cuechange", renderSubtitleOverlay);
        watch.activeTrackEl = track;
        applySubs();
      };
      if (needsVttConversion(active) && typeof Blob === "function" && typeof URL?.createObjectURL === "function") {
        const gen = ++watch.subState.gen;
        fetch(nextUrl, { credentials: "same-origin" })
          .then((resp) => (resp.ok ? resp.text() : Promise.reject(new Error(`HTTP ${resp.status}`))))
          .then((raw) => {
            if (watch.subState.gen !== gen || watch.session?.sid !== session.sid || watch.subId !== active.id) return;
            const vtt = cuesToWebVtt(parseWebVtt(raw).cues, watchOffset());
            revokeSubBlobUrl();
            watch.subBlobUrl = URL.createObjectURL(new Blob([vtt], { type: "text/vtt" }));
            mountTrack(watch.subBlobUrl);
          })
          .catch(() => { /* subtitle fetch unavailable */ });
        return;
      }
      mountTrack(nextUrl);
    } else {
      applySubs();
    }
  }

  function resolveSubtitleBand(entry, streamStyling = "velvet") {
    if (streamStyling !== "as_authored") return "bottom";
    const line = entry?.line;
    if (!line) return "bottom";
    if (line.pct) return line.value < 25 ? "top" : "bottom";
    return line.value >= 0 && line.value <= 2 ? "top" : "bottom";
  }

  function decodeHtmlEntities(text) {
    return String(text || "")
      .replace(/&amp;/g, "&")
      .replace(/&lt;/g, "<")
      .replace(/&gt;/g, ">")
      .replace(/&quot;/g, '"')
      .replace(/&#39;|&apos;/g, "'")
      .replace(/&nbsp;/g, " ");
  }

  /**
   * Build safe DOM nodes for one normalized subtitle cue (mirrors CaptionNormalizer.kt):
   * strips gaudy inline VTT/HTML paint (<font>, <c.*>, {\...}) while preserving <i>/<em>/<b>
   * and Velvet semantic SFX ([...], (...)) and speaker labels (NAME:).
   */
  function buildSubtitleCueElement(rawText, { align = null, streamStyling = "velvet", speakerSfx = true, highContrast = false } = {}) {
    const box = element("div", "watch-sub-cue");
    if (streamStyling === "as_authored" && (align === "left" || align === "start")) box.dataset.align = "left";
    else if (streamStyling === "as_authored" && (align === "right" || align === "end")) box.dataset.align = "right";
    const semantic = streamStyling === "velvet" && speakerSfx && !highContrast;
    // Strip ASS brace tags and non-semantic VTT/HTML tags, keeping only <i>/<em>/<b> markers.
    const cleaned = String(rawText || "")
      .replace(/\{[^}]*\}/g, "")
      .replace(/<\/?(?!(?:i|em|b)\b)[a-z][^>]*>/gi, "");
    const lines = cleaned.split("\n").map((l) => l.trim()).filter(Boolean);
    lines.forEach((line, idx) => {
      if (idx > 0) box.append(document.createTextNode("\n"));
      const plainLine = decodeHtmlEntities(line.replace(/<\/?(?:i|em|b)>/gi, "")).trim();
      if (semantic && (/^\[[^\]]+\]$/.test(plainLine) || /^\([^)]+\)$/.test(plainLine))) {
        box.append(element("span", "watch-sub-sfx", plainLine));
        return;
      }
      let rest = line;
      if (semantic) {
        const spk = /^((?:[A-Z][A-Z0-9 .'-]{1,22}):)\s+(.*)$/.exec(rest);
        if (spk) {
          box.append(element("span", "watch-sub-speaker", decodeHtmlEntities(spk[1]) + " "));
          rest = spk[2];
        }
      }
      const tokenRe = /<(\/?)(i|em|b)>/gi;
      let italic = false;
      let bold = false;
      let cursor = 0;
      let m;
      const pushRun = (seg) => {
        const decoded = decodeHtmlEntities(seg);
        if (!decoded) return;
        if (italic && bold) {
          const bNode = document.createElement("b");
          const iNode = document.createElement("i");
          iNode.textContent = decoded;
          bNode.append(iNode);
          box.append(bNode);
        } else if (italic) {
          const iNode = document.createElement("i");
          iNode.textContent = decoded;
          box.append(iNode);
        } else if (bold) {
          const bNode = document.createElement("b");
          bNode.textContent = decoded;
          box.append(bNode);
        } else {
          box.append(document.createTextNode(decoded));
        }
      };
      while ((m = tokenRe.exec(rest)) !== null) {
        if (m.index > cursor) pushRun(rest.slice(cursor, m.index));
        const closing = m[1] === "/";
        const tag = m[2].toLowerCase();
        if (tag === "b") bold = !closing;
        else italic = !closing;
        cursor = tokenRe.lastIndex;
      }
      if (cursor < rest.length) pushRun(rest.slice(cursor));
    });
    return box;
  }

  function activeOverlayEntries() {
    if (!watch.session || watch.subId < 0) return [];
    const shift = Number(watch.subOffset) || 0;
    const now = titleTime();
    if (watch.subState.subId === watch.subId && watch.subState.cuesByKey.size > 0) {
      const hits = [];
      for (const entry of watch.subState.cuesByKey.values()) {
        const s = entry.start + shift;
        const e = entry.end + shift;
        if (now >= s && now < e) hits.push(entry);
      }
      return hits;
    }
    const list = watchVideo.textTracks;
    if (!list) return [];
    const hits = [];
    for (let i = 0; i < list.length; i++) {
      const t = list[i];
      if (t?.mode !== "showing" || !t.activeCues) continue;
      for (let j = 0; j < t.activeCues.length; j++) {
        const c = t.activeCues[j];
        if (!c?.text) continue;
        const line = typeof c.line === "number" && Number.isFinite(c.line)
          ? { value: c.line, pct: c.snapToLines === false }
          : null;
        hits.push({ text: c.text, line, align: c.align || null });
      }
    }
    return hits;
  }

  function renderSubtitleOverlay() {
    const layer = $("watch-sub-layer");
    const topBand = $("watch-sub-top");
    const bottomBand = $("watch-sub-bottom");
    if (!layer || !topBand || !bottomBand) return;
    const entries = activeOverlayEntries();
    if (!entries.length) {
      if (topBand.children?.length) topBand.replaceChildren();
      if (bottomBand.children?.length) bottomBand.replaceChildren();
      if (layer.dataset) layer.dataset.hasBottom = "false";
      return;
    }
    const prefs = sessionPrefs();
    const opts = {
      streamStyling: prefs.subtitle_stream_styling || "velvet",
      speakerSfx: prefs.subtitle_speaker_sfx !== false,
      highContrast: (prefs.subtitle_style || "minimal") === "high_contrast",
    };
    const topNodes = [];
    const bottomNodes = [];
    for (const entry of entries) {
      const node = buildSubtitleCueElement(entry.text, { ...opts, align: entry.align });
      if (!node.textContent?.trim()) continue;
      if (resolveSubtitleBand(entry, opts.streamStyling) === "top") topNodes.push(node);
      else bottomNodes.push(node);
    }
    topBand.replaceChildren(...topNodes);
    bottomBand.replaceChildren(...bottomNodes);
    if (layer.dataset) layer.dataset.hasBottom = String(bottomNodes.length > 0);
  }

  function showWatchSeekToast(text) {
    const el = $("watch-seek-toast");
    if (!el) return;
    setText(el, text);
    el.hidden = false;
    clearTimeout(watch.seekToastTimer);
    watch.seekToastTimer = setTimeout(() => { el.hidden = true; }, 1100);
  }

  function setSubtitleOffset(nextOffset) {
    const clamped = Math.max(-10, Math.min(10, Math.round(nextOffset * 10) / 10));
    watch.subOffset = Math.abs(clamped) < 0.01 ? 0 : clamped;
    rebaseScriptSubtitles();
    renderSubtitleOverlay();
    renderSubsAppearanceControls();
  }

  function toggleSubtitlesShortcut() {
    const subs = watch.session?.subtitles || [];
    if (!subs.length) {
      showWatchSeekToast("No subtitles");
      return;
    }
    if (watch.subId >= 0) {
      watch.lastSubId = watch.subId;
      chooseSubtitle(-1);
      showWatchSeekToast("Subtitles off");
    } else {
      const target = subs.find((s) => s.id === watch.lastSubId) || subs[0];
      chooseSubtitle(target.id);
      showWatchSeekToast(`Subtitles: ${target.label || languageName(target.lang) || "On"}`);
    }
  }

  /** Intro and recap marks for the episode, from the Brain (`EpisodeSegmentsResponse`, in milliseconds). */
  async function fetchWatchSegments(session) {
    watch.segments = [];
    watch.skippedSegs = new Set();
    updateSkipPill(0);
    if (!session || sessionPrefs().skip_segments === "off") return;
    const tmdbId = tmdbIdOf(session.media_id);
    const season = positiveInt(session.season);
    const episode = positiveInt(session.episode);
    if (!tmdbId || !season || !episode) return;
    const sid = session.sid;
    // The Brain needs the length to look up anime openings and to drop marks made for another cut.
    const durationMs = Math.round(Number(session.duration_secs) * 1000);
    const query = durationMs > 0 ? `?actual_duration_ms=${durationMs}` : "";
    try {
      const res = await getJson(`/api/v1/series/${tmdbId}/season/${season}/episode/${episode}/segments${query}`);
      if (watch.session?.sid !== sid) return;
      watch.segments = (Array.isArray(res?.segments) ? res.segments : [])
        .filter((s) => (s?.kind === "intro" || s?.kind === "recap")
          && Number.isFinite(s.start_ms) && Number.isFinite(s.end_ms)
          && s.start_ms >= 0 && s.end_ms - s.start_ms >= 3000)
        .map((s) => ({ kind: s.kind, start: s.start_ms / 1000, end: s.end_ms / 1000 }));
      updateSkipPill(titleTime());
    } catch { /* playback never waits for these */ }
  }

  /** The TV's rule: "auto_intros" leaves recaps to the viewer, "auto_all" skips both. */
  function skipsAutomatically(kind) {
    const mode = sessionPrefs().skip_segments;
    return mode === "auto_all" || (mode === "auto_intros" && kind === "intro");
  }

  function activeSkipSegment(pos) {
    if (!watch.session || watch.lane?.kind === "handoff" || sessionPrefs().skip_segments === "off") return null;
    for (const seg of watch.segments) {
      if (pos >= seg.start && pos < seg.end - 2) return seg;
    }
    return null;
  }

  function updateSkipPill(pos) {
    const pill = $("watch-skip-pill");
    if (!pill) return;
    const seg = activeSkipSegment(pos);
    if (!seg) {
      pill.hidden = true;
      return;
    }
    const key = `${seg.kind}:${seg.start}`;
    if (skipsAutomatically(seg.kind) && watchVideo.paused === false && watch.pendingSeek === null && !watch.skippedSegs.has(key)) {
      watch.skippedSegs.add(key);
      seekTitle(seg.end);
      showWatchSeekToast(seg.kind === "recap" ? "Skipped recap" : "Skipped intro");
      pill.hidden = true;
      return;
    }
    const isAnime = kindFor(watch.session.media_id) === "anime";
    const label = seg.kind === "recap" ? "Skip recap" : isAnime ? "Skip opening" : "Skip intro";
    setText($("watch-skip-label"), label);
    pill.hidden = false;
  }

  function applySubs() {
    const scriptTrack = watch.subTrack || null;
    const wantTrack = scriptTrack && watch.subState.subId >= 0
      ? scriptTrack
      : (watch.activeTrackEl?.track || null);
    const wantId = watch.subId >= 0 ? `watch-sub-${watch.subId}` : "";
    const list = watchVideo.textTracks;
    if (list) {
      for (let i = 0; i < list.length; i++) {
        const track = list[i];
        const show = wantTrack ? track === wantTrack : Boolean(wantId && track.id === wantId);
        track.mode = show ? "showing" : "disabled";
      }
    }
    if (wantTrack) wantTrack.mode = watch.subId >= 0 ? "showing" : "disabled";
    renderSubtitleOverlay();
  }

  async function refreshSessionInfo(session) {
    const sid = session.sid;
    const startGen = watch.startGen;
    try {
      const info = await getJson(watchPath(session));
      if (watch.session?.sid !== sid || watch.startGen !== startGen || !info || typeof info !== "object") return;
      // The audio list and the TV's subtitle language ride along with the subtitles.
      if (Array.isArray(info.audio_tracks) && info.audio_tracks.length) watch.session.audio_tracks = info.audio_tracks;
      if (Number.isInteger(info.audio_index) && !Number.isInteger(watch.session.audio_index)) watch.session.audio_index = info.audio_index;
      if (cleanString(info.preferred_subtitle_lang)) watch.session.preferred_subtitle_lang = info.preferred_subtitle_lang;
      if ("auto_subtitle" in info) watch.session.auto_subtitle = info.auto_subtitle;
      const fresh = Array.isArray(info.subtitles);
      if (fresh) watch.session.subtitles = info.subtitles;
      const picked = autoPickSubtitle(watch.session);
      if (fresh || picked) addSubtitleTracks(watch.session);
      renderWatch();
    } catch { /* subtitles stay as they are */ }
  }

  /**
   * Adopt the Brain's `auto_subtitle` decision when present (allowing upgrades when online
   * tracks arrive and clean audio-language swaps), falling back to language matching on older Brains.
   */
  function autoPickSubtitle(session) {
    if (watch.subTouched || !session) return false;
    const defaultMode = sessionPrefs().subtitle_default || "on";
    if (defaultMode === "off") {
      if (watch.subId === -1) return false;
      watch.subId = -1;
      return true;
    }
    const preferred = sessionPrefs().subtitle_lang;
    const prefLang = preferred && preferred !== "device_default"
      ? preferred
      : session.preferred_subtitle_lang;
    if (defaultMode === "forced_only") {
      const forced = (session.subtitles || []).filter((t) => t && t.forced === true);
      const pick = preferredSubtitle(forced, prefLang);
      const nextId = pick ? pick.id : -1;
      if (watch.subId === nextId) return false;
      watch.subId = nextId;
      return true;
    }
    if ("auto_subtitle" in session) {
      let nextId = Number.isInteger(session.auto_subtitle) ? session.auto_subtitle : -1;
      if (nextId < 0 && preferred && preferred !== "device_default" && session.subtitles?.length) {
        const pick = preferredSubtitle(session.subtitles, prefLang);
        if (pick) nextId = pick.id;
      }
      if (watch.subId === nextId) return false;
      watch.subId = nextId;
      return true;
    }
    if (watch.subAuto || !session.subtitles?.length) return false;
    watch.subAuto = true;
    const pick = preferredSubtitle(session.subtitles, prefLang);
    if (!pick) return false;
    watch.subId = pick.id;
    return true;
  }

  /** A brain reply over the session it answers: lists it left out stay as they were. */
  function mergeSession(session, next) {
    const merged = {
      ...session,
      ...next,
      subtitles: next.subtitles?.length ? next.subtitles : session.subtitles,
      audio_tracks: next.audio_tracks?.length ? next.audio_tracks : session.audio_tracks,
      preferred_subtitle_lang: cleanString(next.preferred_subtitle_lang) || session.preferred_subtitle_lang || null,
      artwork: session.artwork,
      audience: session.audience,
    };
    if (!("auto_subtitle" in next) && "auto_subtitle" in session) {
      merged.auto_subtitle = session.auto_subtitle;
    }
    return merged;
  }

  function setMediaSession(session) {
    const media = navigator.mediaSession;
    if (!media) return;
    try {
      if (typeof globalThis.MediaMetadata === "function") {
        const artwork = session.artwork ? [{ src: session.artwork, sizes: "342x513", type: "image/jpeg" }] : [];
        media.metadata = new globalThis.MediaMetadata({
          title: session.title || "",
          artist: session.subtitle || "",
          album: "Velvet",
          artwork,
        });
      }
      const handlers = {
        play: () => playHere(),
        pause: () => pauseVideo(),
        seekbackward: (details) => seekBy(-(details?.seekOffset || currentSeekStepSecs())),
        seekforward: (details) => seekBy(details?.seekOffset || currentSeekStepSecs()),
        seekto: (details) => {
          const target = Number(details?.seekTime);
          if (Number.isFinite(target)) seekTitle(target);
        },
        stop: () => stopWatching(),
      };
      for (const [action, handler] of Object.entries(handlers)) {
        try { media.setActionHandler(action, handler); } catch { /* unsupported action */ }
      }
    } catch { /* Media Session is a nicety */ }
  }

  function syncMediaSessionPosition(duration = watchDuration(), position = titleTime()) {
    const media = navigator.mediaSession;
    if (!media || typeof media.setPositionState !== "function") return;
    if (!Number.isFinite(duration) || duration <= 0) return;
    const clamped = Math.min(Math.max(0, Number(position) || 0), duration);
    try {
      media.setPositionState({
        duration,
        position: clamped,
        playbackRate: Number(watchVideo?.playbackRate) || 1,
      });
    } catch { /* position outside the known duration */ }
  }

  function setMediaSessionPlaybackState(state) {
    const media = navigator.mediaSession;
    if (!media) return;
    try {
      media.playbackState = state;
      if (state === "playing" || state === "paused") syncMediaSessionPosition();
    } catch { /* ignore unsupported position state */ }
  }

  function clearMediaSession() {
    const media = navigator.mediaSession;
    if (!media) return;
    try {
      media.playbackState = "none";
      media.metadata = null;
      try { media.setPositionState?.(); } catch { /* ignore */ }
      for (const action of ["play", "pause", "seekbackward", "seekforward", "seekto", "stop"]) {
        try { media.setActionHandler(action, null); } catch { /* unsupported action */ }
      }
    } catch { /* ignore */ }
  }

  async function acquireWakeLock() {
    if (watch.wakeLock || typeof navigator.wakeLock?.request !== "function") return;
    try {
      const lock = await navigator.wakeLock.request("screen");
      watch.wakeLock = lock;
      lock.addEventListener?.("release", () => {
        if (watch.wakeLock === lock) watch.wakeLock = null;
      });
    } catch {
      watch.wakeLock = null;
    }
  }

  function releaseWakeLock() {
    const lock = watch.wakeLock;
    watch.wakeLock = null;
    try { lock?.release?.(); } catch { /* already released */ }
  }

  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible" && watch.session && watchVideo.paused === false) acquireWakeLock();
  });

  /* The catch. */

  function catchKey(device, playing) {
    return `${profiles.epoch}|${device.id}|${playing.playback_id || ""}|${playing.media_id}`;
  }

  /** Plan once per playback so the row can tell the truth before anyone taps it. */
  function maybePlanCatch(device, playing) {
    const key = catchKey(device, playing);
    const known = watch.catchPlan;
    if (known?.key === key && !(known.failed && Date.now() - known.at > CATCH_PLAN_RETRY_MS)) return;
    if (watch.planning === key) return;
    watch.planning = key;
    apiJson("/api/v1/plans", {
      method: "POST",
      body: { intent: "catch", from: device.id, screen: screenCaps() },
      includeSetupToken: false,
      timeoutMs: CATCH_PLAN_TIMEOUT_MS,
    })
      .then((plan) => { if (watch.planning === key) watch.catchPlan = { ...plan, key, at: Date.now() }; })
      .catch(() => { if (watch.planning === key) watch.catchPlan = { key, at: Date.now(), failed: true }; })
      .finally(() => {
        if (watch.planning === key) watch.planning = null;
        renderNowPlaying();
      });
  }

  function renderCatchRow(device, playing) {
    const row = $("catch-here");
    if (!playing || !device) {
      row.hidden = true;
      return;
    }
    maybePlanCatch(device, playing);
    const plan = watch.catchPlan?.key === catchKey(device, playing) ? watch.catchPlan : null;
    const view = catchRowFor(device, plan);
    row.hidden = !view;
    if (!view) return;
    setText($("catch-title"), view.title);
    setText($("catch-truth"), view.truth);
    const noun = hereNoun(hereScreen.form);
    const pillLabel = noun.charAt(0).toUpperCase() + noun.slice(1);
    setText($("catch-pill-label"), pillLabel);
    const kicker = `Continue on ${noun}`;
    setText($("catch-kicker"), kicker);
    setAttr(row, "aria-label", `${kicker}. ${view.title}. ${view.truth}`);
    row.disabled = watch.busy;
  }

  function releaseOrphanSession(session) {
    if (!session?.sid) return;
    apiJson(watchPath(session, "/release"), {
      method: "POST",
      body: {},
      includeSetupToken: false,
      timeoutMs: 8000,
    }).catch(() => {});
  }

  async function catchHere() {
    const device = activeDevice();
    const playing = device?.online ? device.nowPlaying : null;
    if (!playing || watch.busy || watchActive()) return;
    watch.busy = true;
    const startGen = ++watch.startGen;
    haptic();
    primeVideo();
    const art = $("now-art");
    watch.opening = {
      title: playing.title || "",
      subtitle: playing.subtitle || "",
      art: art && !art.hidden && art.src ? art.src : null,
      audience: normalizeAudience(device.audience),
    };
    watch.lane = null;
    setHold("Getting it ready…");
    render();
    try {
      const key = idempotencyKey();
      const cKey = catchKey(device, playing);
      const cached = watch.catchPlan;
      const canReuse = Boolean(
        cached &&
        cached.key === cKey &&
        !cached.failed &&
        !cached.committed &&
        cached.plan_id &&
        cached.preview?.lane !== "unavailable" &&
        Date.now() - cached.at < 110000
      );
      const makeFreshPlan = async () => {
        const fresh = await apiJson("/api/v1/plans", {
          method: "POST",
          body: { intent: "catch", from: device.id, screen: screenCaps(), idempotency_key: key },
          includeSetupToken: false,
          timeoutMs: CATCH_PLAN_TIMEOUT_MS,
        });
        if (watch.startGen !== startGen) return null;
        if (fresh?.preview?.lane === "unavailable") {
          throw Object.assign(new Error("unavailable"), { friendly: fresh.preview.truth || "This one only plays on the TV" });
        }
        return fresh;
      };
      let plan = canReuse ? cached : await makeFreshPlan();
      if (!plan || watch.startGen !== startGen) return;
      if (canReuse) cached.committed = true;
      let commit;
      try {
        commit = await apiJson(`/api/v1/plans/${encodeURIComponent(plan.plan_id)}/commit`, {
          method: "POST",
          body: canReuse ? {} : { idempotency_key: key },
          includeSetupToken: false,
          acceptWatchStream: true,
          timeoutMs: CATCH_COMMIT_TIMEOUT_MS,
        });
      } catch (err) {
        if (canReuse && (err?.status === 404 || err?.status === 409 || err?.status === 410) && err?.code !== "STALE") {
          plan = await makeFreshPlan();
          if (!plan || watch.startGen !== startGen) return;
          commit = await apiJson(`/api/v1/plans/${encodeURIComponent(plan.plan_id)}/commit`, {
            method: "POST",
            body: { idempotency_key: key },
            includeSetupToken: false,
            acceptWatchStream: true,
            timeoutMs: CATCH_COMMIT_TIMEOUT_MS,
          });
        } else {
          throw err;
        }
      }
      if (watch.startGen !== startGen) {
        releaseOrphanSession(commit?.watch);
        return;
      }
      if (commit?.state !== "confirmed" || !commit.watch) {
        throw Object.assign(new Error("stale"), { friendly: `${device.name} changed what it’s showing — try again` });
      }
      startWatch(commit.watch, watch.opening);
    } catch (err) {
      if (watch.startGen !== startGen) return;
      watch.opening = null;
      watch.busy = false; // before render, so the row is tappable again at once
      detachMedia();
      setHold("");
      toast(codedPlaybackMessage(err) || err?.friendly || (err?.code === "STALE" ? `${device.name} changed what it’s showing — try again` : "Couldn’t start it here"), { ms: watchErrorMs(err) });
      render();
    } finally {
      if (watch.startGen === startGen) watch.busy = false;
    }
  }

  // Preserve the Brain’s row order even when the next row is a lower-numbered special.
  async function nextWatchEpisode(session) {
    const showId = showIdOf(session.media_id);
    if (!showId || !Number.isInteger(session.season) || !positiveInt(session.episode)) return null;
    const path = `/api/v1/series/${showId}`;
    const series = await getJson(`${path}?inline_specials=1`);
    if (series.item?.genres?.includes("Wrestling")) return null;
    const current = (ep) => ep.season === session.season && ep.episode === session.episode;
    const host = session.containerSeason ?? (series.episodes?.some(current) ? series.active_season : session.season);
    const rows = async (season) => season === series.active_season ? series.episodes || []
      : (await getJson(`${path}/season/${season}?inline_specials=1`)).episodes || [];
    const episodes = await rows(host);
    const index = episodes.findIndex(current);
    if (index < 0) return null;
    const today = new Date().toISOString().slice(0, 10);
    const aired = (ep) => !ep.air_date || ep.air_date <= today;
    let next = episodes.slice(index + 1).find(aired);
    if (!next && host > 0) {
      const following = (series.seasons || []).filter((s) => s.season_number > host && s.episode_count !== 0 && aired(s))
        .sort((a, b) => a.season_number - b.season_number)[0];
      if (following) next = (await rows(following.season_number)).find((ep) => !current(ep) && aired(ep));
    }
    if (!next) return null;
    return { ...episodeFromSeries(next, session.media_id).target, title: session.title, startSecs: 0 };
  }

  /** Direct Play Here on this phone or computer without requiring an active TV (#76). */
  async function watchHereTitle(target, { button = null, continuation = null } = {}) {
    const fields = playFields(target);
    if (!fields.media_id || watch.busy) return false;
    watch.busy = true;
    const startGen = ++watch.startGen;
    const epoch = profiles.epoch;
    cancelReturnToRemote();
    const sleep = continuation && typeof watch.sleep.step === "number" ? watch.sleep : null;
    if (watchActive()) await stopWatching({ keepGen: true, advancing: !!continuation });
    if (watch.startGen !== startGen || profiles.epoch !== epoch) {
      if (watch.startGen === startGen) watch.busy = false;
      if (continuation && isFullscreen()) exitFullscreen();
      render();
      return false;
    }
    haptic();
    primeVideo();
    recordWatchDiag("tap", { mode: "direct_watch" });
    const isDirectOwned = fields.media_id.startsWith("local:") || fields.media_id.startsWith("adapter:");
    const sameDetail = !isDirectOwned && detail.title?.mediaId === fields.media_id;
    const titleObj = sameDetail ? detail.title : null;
    const detailItem = sameDetail ? detail.item : null;
    const art = artworkUrl(target?.poster || titleObj?.poster || detailItem?.poster);
    const titleName = cleanString(target?.title) || cleanString(titleObj?.title) || cleanString(detailItem?.title) || "";
    const epTag = fields.season !== null && fields.episode ? formatEpisodeTag(fields.season, fields.episode) : "";
    for (const id of ["connection-sheet", "resume-sheet", "prints-sheet", "title-sheet", "collection-sheet", "search-sheet", "setup-sheet"]) {
      const dialog = $(id);
      if (dialog?.open) dialog.close();
    }
    setMode("remote");
    watch.opening = { title: titleName, subtitle: epTag, art: art || null, audience: normalizeAudience(continuation ? continuation.audience : currentAudience()) };
    watch.lane = null;
    setHold("Getting it ready…");
    render();
    try {
      const native = !isDirectOwned && Number.isInteger(target?.workId) && target.workId > 0;
      const kind = target?.kind === "movie" ? "movie" : native ? "anime" : (target?.kind || titleObj?.kind || undefined);
      const ids = detailItem?.ids && typeof detailItem.ids === "object" && !native ? detailItem.ids : undefined;
      const key = idempotencyKey();
      const session = await apiJson("/api/v1/watch", {
        method: "POST",
        body: {
          media: {
            media_id: fields.media_id,
            season: fields.season,
            episode: fields.episode,
            stream_id: fields.stream_id,
            ...(kind ? { kind } : {}),
            ...(titleName ? { title: titleName } : {}),
            ...(positiveInt(target?.year ?? titleObj?.year) ? { year: positiveInt(target?.year ?? titleObj?.year) } : {}),
            ...(ids ? { ids } : {}),
            ...(native ? { work_id: target.workId } : {}),
            ...(native && positiveInt(target?.unit) ? { unit: target.unit } : {}),
            ...(native && detail.workAudioMode ? { audio_mode: detail.workAudioMode } : {}),
          },
          screen: screenCaps(),
          ...(Number.isFinite(fields.start_secs) ? { start_secs: fields.start_secs } : {}),
          // A new session belongs to the selected viewer, not the last
          // person who happened to catch a stream on this phone.
          audience: watch.opening.audience,
          idempotency_key: key,
        },
        includeSetupToken: false,
        acceptWatchStream: true,
        timeoutMs: 45000,
      });
      if (watch.startGen !== startGen) {
        releaseOrphanSession(session);
        return false;
      }
      if (!session?.sid) throw new Error("no session");
      recordWatchDiag("session", { lane: session.lane });
      if (button) flashSent(button, "Playing");
      if (sleep && sleep.until <= Date.now()) {
        releaseOrphanSession(session);
        endWatch();
        return false;
      }
      startWatch({ ...session, containerSeason: fields.display_season ?? fields.season }, watch.opening, sleep);
      return true;
    } catch (err) {
      if (watch.startGen !== startGen) return false;
      watch.opening = null;
      watch.busy = false;
      detachMedia();
      setHold("");
      if (continuation && isFullscreen()) exitFullscreen();
      if (err?.status === 409 && err.code === "PLAYING_ELSEWHERE") {
        const owner = err.body?.owner_name || "your TV";
        const ownerDevice = cleanString(err.body?.owner_device);
        toast(`Already playing on ${owner}`, ownerDevice ? {
          action: "Watch here",
          onAction: () => {
            selectDevice(ownerDevice);
            catchHere();
          },
          ms: 8000,
        } : undefined);
      } else {
        toast(codedPlaybackMessage(err) || err?.friendly || "Couldn’t start it here", { ms: watchErrorMs(err) });
      }
      render();
      return false;
    } finally {
      if (watch.startGen === startGen) watch.busy = false;
    }
  }

  function startWatch(session, opening, sleep = null) {
    watch.session = { ...session, artwork: session.artwork || opening?.art || null,
      containerSeason: session.display_season ?? session.containerSeason ?? session.season };
    watch.opening = null;
    watch.shortEnd = null;
    watch.claimed = false;
    watch.movedWhileClaiming = null;
    watch.seq = 0;
    watch.watchedSecs = 0;
    watch.mutQueue = [];
    watch.mutRunning = false;
    watch.mutPlayIntent = null;
    watch.mutResumeTarget = null;
    watch.timerStopped = false;
    watch.resumeAt = null;
    watch.subId = -1;
    watch.lastSubId = -1;
    watch.subOffset = 0;
    watch.buffering = false;
    watch.segments = [];
    watch.skippedSegs = new Set();
    if ($("watch-retry-btn")) $("watch-retry-btn").hidden = true;
    if ($("watch-skip-pill")) $("watch-skip-pill").hidden = true;
    watch.activeTrackEl = null;
    watch.subTouched = false;
    watch.subOriginal.clear();
    watch.subAuto = false;
    resetScriptSubState();
    watch.audioBusy = false;
    watch.sleep = { step: "off", until: 0, bookmark: null, timer: 0 };
    if (sleep) {
      watch.sleep = { step: sleep.step, until: sleep.until, bookmark: 0,
        timer: setTimeout(() => checkSleep(false), Math.max(0, sleep.until - Date.now())) };
    }
    watch.pausedAt = 0;
    // The phone keeps the audience it inherited, even past 4 AM and after the TV sleeps.
    watch.audience = normalizeAudience(session.audience ?? opening?.audience);
    watch.session.audience = watch.audience;
    watch.prefs = viewerIdFor(watch.audience) === profiles.id ? playbackPrefs : DEFAULT_PLAYBACK_PREFS;
    applySubtitleAppearanceToStage();
    writePreference("velvet.audience", JSON.stringify(watch.audience));
    autoPickSubtitle(watch.session);
    attachSession(watch.session);
    render();
    refreshSessionInfo(watch.session);
    fetchWatchSegments(watch.session);
  }

  function claimHere() {
    const session = watch.session;
    if (!session || watch.claimed || watch.claiming) return Promise.resolve(null);
    watch.claiming = true;
    watch.movedWhileClaiming = null;
    return apiJson(watchPath(session, "/claim"), {
      method: "POST",
      body: { position_secs: titleTime() },
      includeSetupToken: false,
      timeoutMs: 8000,
    })
      .then((lease) => {
        if (watch.session !== session) return null;
        const moved = watch.movedWhileClaiming;
        watch.movedWhileClaiming = null;
        if (moved && (moved.prevPlaybackId === session.playback_id || moved.epoch >= (Number(lease?.epoch) || 0))) {
          ownershipMoved(moved.ownerName);
          return null;
        }
        watch.claimed = true;
        scheduleReport();
        return lease;
      })
      .catch((err) => {
        if (watch.session !== session) return null;
        // The TV restarted it (or another screen took it) before this first frame: the
        // brain kept their lease, so this screen pauses rather than playing over it.
        if (err?.status === 409 && err.code === "SUPERSEDED") ownershipMoved(err.body?.owner_name);
        else toast(session.from_device ? `Couldn’t pause ${session.from_name || "the TV"}` : "Couldn’t save your place");
        return null;
      })
      .finally(() => { watch.claiming = false; });
  }

  /** First frame on the phone: only now does the TV pause (or a direct session claim its lease). */
  function onFirstFrame() {
    const session = watch.session;
    if (!session || watch.claimed || watch.pendingSeek !== null) return;
    recordWatchDiag("first_frame");
    claimHere().then((lease) => {
      if (!lease || watch.session !== session) return;
      if (session.from_device) {
        toast(`Moved to ${hereNoun(hereScreen.form)}`, { action: "Undo", onAction: () => undoCatch(session), ms: UNDO_TOAST_MS });
      }
    });
  }

  function awaitWatchFrame() {
    const media = watchMedia;
    if (!media?.wantPlay || media.resuming || media.frame !== null || watch.claimed ||
        watch.claiming || watch.pendingSeek !== null || watchVideo.paused || watchVideo.seeking) return;
    if (typeof watchVideo.requestVideoFrameCallback !== "function") {
      if (media.playing && watchVideo.readyState >= 2) onFirstFrame();
      return;
    }
    const version = media.seekVersion;
    media.frame = watchVideo.requestVideoFrameCallback((_, frame) => {
      media.frame = null;
      if (watchMedia !== media || !media.wantPlay || media.resuming || watchVideo.paused ||
          watchVideo.seeking || watch.pendingSeek !== null) return;
      if (version !== media.seekVersion || Math.abs(frame.mediaTime - watchVideo.currentTime) > 0.25) {
        awaitWatchFrame();
        return;
      }
      onFirstFrame();
    });
  }

  async function undoCatch(session) {
    if (watch.session !== session) return;
    const position = titleTime();
    pauseVideo({ report: false });
    try {
      await apiJson(watchPath(session, "/release"), {
        method: "POST",
        body: { undo: true, position_secs: position },
        includeSetupToken: false,
        timeoutMs: 8000,
      });
      endWatch();
      toast(`Back on ${session.from_name || "the TV"}`);
    } catch {
      toast(`Couldn’t reach ${session.from_name || "the TV"}`);
      tryPlay();
    }
  }

  function scheduleReport() {
    clearInterval(watch.reportTimer);
    watch.reportTimer = setInterval(() => {
      if (watchVideo.paused === false) reportProgress();
    }, WATCH_REPORT_MS);
  }

  /** Reports go one at a time, so the brain sees event_seq in order. */
  function reportProgress({ bookmark = null } = {}) {
    const session = watch.session;
    if (!session || !watch.claimed) return Promise.resolve(null);
    // Pause, ended and close can all follow the same timer stop.
    if (watch.timerStopped && bookmark === null) return watch.reportChain;
    watch.seq += 1;
    const body = progressBody(session, {
      position: titleTime(),
      duration: watchDuration(),
      seq: watch.seq,
      audience: session.audience,
      bookmark,
    });
    if (body.viewer_id !== "guest") body.watched_secs = watch.watchedSecs;
    const run = () =>
      apiJson("/api/v1/progress", { method: "POST", body, includeSetupToken: false, timeoutMs: 8000 })
        .then((reply) => {
          if (reply?.applied === false && reply.reason === "superseded" && watch.session === session) {
            ownershipMoved(reply.owner_name);
          }
          return reply;
        })
        .catch(() => null);
    watch.reportChain = watch.reportChain.then(run, run);
    return watch.reportChain;
  }

  /** Another screen took the playhead: pause here, calmly. */
  function ownershipMoved(ownerName) {
    if (!watch.session) return;
    watch.claimed = false;
    clearInterval(watch.reportTimer);
    pauseVideo({ report: false });
    releaseWakeLock();
    setHold(`Playing on ${ownerName || "another screen"} now`);
    renderWatch();
  }

  function onPlayheadMoved(event) {
    const session = watch.session;
    if (!session || (!watch.claimed && !watch.claiming) || !event || event.playback_id === session.playback_id) return;
    if ((event.viewer_id ?? "household") !== viewerIdFor(session.audience)) return;
    // When the brain names the lease that was replaced, trust prev_playback_id directly
    // even if media_id spelling differs (e.g. tv: vs series:).
    const matches = event.prev_playback_id
      ? event.prev_playback_id === session.playback_id
      : event.media_id === session.media_id &&
        (event.season ?? null) === (session.season ?? null) &&
        (event.episode ?? null) === (session.episode ?? null);
    if (!matches) return;
    if (!watch.claimed && watch.claiming) {
      watch.movedWhileClaiming = {
        ownerName: event.owner_name,
        prevPlaybackId: event.prev_playback_id || null,
        epoch: Number(event.epoch) || 0,
      };
      return;
    }
    ownershipMoved(event.owner_name);
  }

  async function stopWatching({ keepGen = false, advancing = false } = {}) {
    if (!keepGen) {
      watch.startGen += 1;
      watch.busy = false;
    }
    const startGen = watch.startGen;
    const session = watch.session;
    if (!session) {
      endWatch({ keepGen, advancing });
      return;
    }
    const position = titleTime();
    pauseVideo({ report: false });
    await reportProgress();
    // A replacement start stops this same session before opening its own.
    // Let that newer stop finish the release without cancelling its start.
    if (watch.startGen !== startGen) return;
    apiJson(watchPath(session, "/release"), {
      method: "POST",
      body: { position_secs: position },
      includeSetupToken: false,
      timeoutMs: 8000,
    }).catch(() => {});
    endWatch({ keepGen, advancing });
  }

  function endWatch({ keepGen = false, advancing = false } = {}) {
    if (!keepGen) {
      watch.startGen += 1;
      watch.busy = false;
    }
    // Leaving the player leaves full screen with it, never a full-screen empty stage.
    if (!advancing && isFullscreen()) exitFullscreen();
    clearInterval(watch.reportTimer);
    clearTimeout(watch.sleep.timer);
    clearTimeout(watch.holdTimer);
    detachMedia();
    resetScriptSubState();
    revokeSubBlobUrl();
    releaseWakeLock();
    clearMediaSession();
    watch.session = null;
    watch.prefs = null;
    applySubtitleAppearanceToStage();
    applySkipStepUi();
    watch.opening = null;
    watch.lane = null;
    watch.shortEnd = null;
    watch.claimed = false;
    watch.movedWhileClaiming = null;
    watch.mutQueue = [];
    watch.mutRunning = false;
    watch.mutPlayIntent = null;
    watch.mutResumeTarget = null;
    watch.timerStopped = false;
    watch.resumeAt = null;
    watch.rotate = 0;
    watch.sending = false;
    watch.sleep = { step: "off", until: 0, bookmark: null, timer: 0 };
    watch.fsScrubbing = false;
    watch.subOffset = 0;
    watch.buffering = false;
    watch.segments = [];
    watch.skippedSegs = new Set();
    if ($("watch-retry-btn")) $("watch-retry-btn").hidden = true;
    if ($("watch-skip-pill")) $("watch-skip-pill").hidden = true;
    renderSubtitleOverlay();
    for (const id of ["watch-audio-sheet", "watch-subs-sheet"]) if ($(id).open) $(id).close();
    setHud(false);
    setHold("");
    $("watch").dataset.rotate = "0";
    if (!advancing) render();
  }

  /* Send to the TV: pos − 5 s, and the phone keeps playing until the TV's first frame. */

  async function sendBack() {
    const session = watch.session;
    if (!session || watch.sending) return;
    const to = session.from_device || selectedId;
    // A room change must not relabel the existing play as the new viewer's.
    const planViewer = { device: to, id: viewerIdFor(session.audience) };
    const tv = devices.get(to);
    const name = tv?.name || session.from_name || "the TV";
    if (!tv?.online) {
      toast(`${name} is off`);
      return;
    }
    watch.sending = true;
    haptic();
    renderWatch();
    try {
      const key = idempotencyKey();
      const plan = await apiJson("/api/v1/plans", {
        method: "POST",
        body: { intent: "throw", to, session: session.sid, start_secs: sendBackStart(titleTime()), idempotency_key: key,
          ...(session.season === 0 && session.containerSeason > 0 ? { display_season: session.containerSeason } : {}) },
        planViewer,
        includeSetupToken: false,
        timeoutMs: 8000,
      });
      if (watch.session !== session) return;
      if (plan?.preconditions?.online === false) {
        toast(`${name} is off`);
        return;
      }
      const commit = await apiJson(`/api/v1/plans/${encodeURIComponent(plan.plan_id)}/commit`, {
        method: "POST",
        body: { idempotency_key: key },
        planViewer,
        includeSetupToken: false,
        timeoutMs: 15000,
      });
      if (watch.session !== session) return;
      if (commit?.state === "confirmed") {
        const position = titleTime();
        pauseVideo({ report: false });
        await reportProgress();
        apiJson(watchPath(session, "/release"), {
          method: "POST",
          body: { position_secs: position },
          includeSetupToken: false,
          timeoutMs: 8000,
        }).catch(() => {});
        endWatch();
        toast(`Back on ${name}`);
      } else if (commit?.state === "sent_unconfirmed") {
        toast(`${name} hasn’t started yet — still playing here`);
      } else {
        toast(`${name} is off`);
      }
    } catch (err) {
      if (watch.session !== session) return;
      if (err?.body?.error === "profile_changed") {
        toast(`Choose ${audienceLabel(session.audience)} on ${name} to send this back.`);
      } else toast(err?.code === "STALE" ? `${name} changed what it’s showing — try again` : `Couldn’t reach ${name}`);
    } finally {
      watch.sending = false;
      renderWatch();
    }
  }

  /* Open in Infuse / VLC / IINA (asked once). */

  function herePlayers() {
    return playersFor(hereScreen.platform);
  }

  function rememberedPlayer() {
    const id = readPreference("velvet.player");
    return herePlayers().some((p) => p.id === id) ? id : null;
  }

  function openElsewhere() {
    if (!watch.session) return;
    const remembered = rememberedPlayer();
    if (remembered) launchPlayer(remembered);
    else openPlayerSheet();
  }

  function openPlayerSheet() {
    const list = $("player-list");
    const remembered = rememberedPlayer();
    list.replaceChildren(...herePlayers().map((player) => {
      const button = element("button", "player-option");
      button.type = "button";
      button.append(svgIcon("i-external"), element("span", "player-option-name", player.name));
      if (player.id === remembered) button.append(svgIcon("i-check", "player-option-check"));
      button.addEventListener("click", () => {
        writePreference("velvet.player", player.id);
        $("player-sheet").close?.();
        launchPlayer(player.id);
      });
      return button;
    }));
    openSheet($("player-sheet"));
  }

  async function launchPlayer(id) {
    const session = watch.session;
    if (!session) return;
    try {
      const ticket = await apiJson(watchPath(session, "/handoff"), { method: "POST", includeSetupToken: false, timeoutMs: 8000 });
      const template = (ticket?.players || []).find((t) => playerIdFor(t) === id);
      if (!template || typeof ticket.url !== "string") throw new Error("no player");
      const absolute = new URL(ticket.url, location.href).href;
      pauseVideo();
      // Opening it elsewhere is the "first frame" for the TV: it pauses now.
      if (!watch.claimed) await claimHere();
      renderWatch();
      window.location.href = playerHref(template, absolute);
    } catch {
      toast("Couldn’t open it in another app");
    }
  }

  /* Chips: Sleep · Subs · Audio · Rotate. */

  function setSleep(step) {
    if (!watch.session) return;
    const target = SLEEP_STEPS.includes(step) ? step : "off";
    clearTimeout(watch.sleep.timer);
    watch.sleep = { step: target, until: 0, bookmark: null, timer: 0 };
    if (target !== "off") {
      watch.sleep.bookmark = titleTime();
      if (typeof target === "number") {
        watch.sleep.until = Date.now() + target * 60000;
        watch.sleep.timer = setTimeout(() => checkSleep(false), target * 60000);
      }
    }
    haptic();
    renderWatch();
  }

  function cycleSleep() {
    if (!watch.session) return;
    setSleep(sleepNext(watch.sleep.step));
  }

  function checkSleep(ended) {
    if (sleepDue(watch.sleep, Date.now(), ended)) fireSleep();
  }

  /** Sleep: pause, let the screen sleep, never mark it watched, remember where the timer was set. */
  function fireSleep() {
    const bookmark = watch.sleep.bookmark;
    watch.timerStopped = true;
    clearTimeout(watch.sleep.timer);
    watch.sleep = { step: "off", until: 0, bookmark: null, timer: 0 };
    pauseVideo({ report: false });
    releaseWakeLock();
    watch.resumeAt = Number.isFinite(bookmark) ? bookmark : null;
    renderWatch();
    return reportProgress({ bookmark: Number.isFinite(bookmark) ? bookmark : titleTime() });
  }

  function resumeFromTimer() {
    if (watch.resumeAt === null) return;
    const at = watch.resumeAt;
    watch.resumeAt = null;
    if (needsResume(watch.session, watch.pausedAt, Date.now())) resumeHere(at, { autoplay: true });
    else {
      seekTitle(at);
      tryPlay();
    }
    renderWatch();
  }

  /** Play, restarting an idled-out event session at the viewer's place first. */
  function playHere() {
    if (needsResume(watch.session, watch.pausedAt, Date.now())) resumeHere(titleTime(), { autoplay: true });
    else tryPlay();
  }

  /**
   * Drain queued `/resume` and `/audio` mutations strictly one at a time for `sid`, then
   * attach ONCE to the final server revision with the preserved play intent.
   */
  async function drainWatchMutations(sid) {
    if (watch.mutRunning) return;
    watch.mutRunning = true;
    let lastAttach = null;
    try {
      while (watch.mutQueue.length > 0 && watch.session?.sid === sid) {
        const item = watch.mutQueue.shift();
        if (item.sid !== sid) continue;
        const current = watch.session;
        const currentMedia = watchMedia;
        if (item.type === "resume") {
          if (!currentMedia || currentMedia.failed) break;
          currentMedia.resuming = { autoplay: Boolean(watch.mutPlayIntent) };
          try {
            const next = await apiJson(watchPath(current, "/resume"), {
              method: "POST",
              body: { position_secs: item.at },
              includeSetupToken: false,
              timeoutMs: 8000,
            });
            if (watch.session?.sid !== sid) return;
            if (!next?.sid) {
              if (watch.mutQueue.length === 0) failWatch(watchMedia || currentMedia);
              lastAttach = null;
              break;
            }
            watch.session = mergeSession(watch.session, next);
            if (watch.subState.offset !== watchOffset()) rebaseScriptSubtitles();
            watch.mutResumeTarget = item.at;
            watch.pendingSeek = Math.max(0, item.at - watchOffset());
            lastAttach = { at: item.at, recoveryUsed: item.recoveryUsed };
          } catch {
            if (watch.session?.sid === sid && watch.mutQueue.length === 0) {
              failWatch(watchMedia || currentMedia);
            }
            lastAttach = null;
            break;
          } finally {
            if (watchMedia === currentMedia) currentMedia.resuming = null;
          }
        } else if (item.type === "audio") {
          const at = Number.isFinite(watch.mutResumeTarget) ? watch.mutResumeTarget : titleTime();
          try {
            const next = await apiJson(watchPath(current, "/audio"), {
              method: "POST",
              body: { ...item.change, position_secs: at },
              includeSetupToken: false,
              timeoutMs: 8000,
            });
            if (watch.session?.sid !== sid || !next?.sid) continue;
            watch.pausedAt = 0;
            const merged = mergeSession(watch.session, next);
            if (Number.isInteger(item.change.audio_index) && !Number.isInteger(next.audio_index)) {
              merged.audio_index = item.change.audio_index;
            }
            if (typeof item.change.night === "boolean" && typeof next.night_mix !== "boolean") {
              merged.night_mix = item.change.night;
            }
            watch.session = merged;
            // If the viewer hasn't manually picked subtitles and just switched audio language
            // (e.g., Japanese -> English dub or vice versa), adopt the Brain's updated auto_subtitle.
            if (Number.isInteger(item.change.audio_index) && !watch.subTouched) {
              if ("auto_subtitle" in watch.session) {
                autoPickSubtitle(watch.session);
              } else if (watch.session.subtitles?.length) {
                const track = (watch.session.audio_tracks || []).find((t) => t.index === watch.session.audio_index);
                const audioLang = langKey(track?.lang);
                if (audioLang === "en") {
                  watch.subId = -1;
                } else if (audioLang && audioLang !== "en") {
                  const pick = preferredSubtitle(watch.session.subtitles, watch.session.preferred_subtitle_lang || "en");
                  watch.subId = pick ? pick.id : -1;
                }
              }
            }
            watch.mutResumeTarget = at;
            lastAttach = { at, recoveryUsed: lastAttach?.recoveryUsed ?? false };
            toast(item.describe(watch.session));
          } catch {
            toast("Couldn’t switch the audio");
          } finally {
            watch.audioBusy = false;
            if (watch.session) renderAudioSheet();
          }
        }
      }
      if (lastAttach && watch.session?.sid === sid) {
        attachSession(watch.session, {
          at: lastAttach.at,
          autoplay: Boolean(watch.mutPlayIntent),
          recoveryUsed: lastAttach.recoveryUsed,
        });
      }
    } finally {
      watch.mutRunning = false;
      watch.mutPlayIntent = null;
      watch.mutResumeTarget = null;
      if (watch.mutQueue.length > 0 && watch.session?.sid === sid) {
        drainWatchMutations(sid);
      }
    }
  }

  /** `/resume`: the brain restarts the event playlist at `at`; the new offset maps its zero. */
  function resumeHere(at, { autoplay = watchMedia?.wantPlay ?? true, recoveryUsed = false } = {}) {
    const session = watch.session;
    const media = watchMedia;
    if (!session || !media || media.failed) return Promise.resolve();
    const sid = session.sid;
    // Preserve play intent BEFORE pauseVideo() clears watchMedia.wantPlay.
    const wantPlay = watch.mutRunning ? (watch.mutPlayIntent ?? autoplay) : autoplay;
    watch.mutPlayIntent = wantPlay;
    watch.mutResumeTarget = at;
    pauseVideo({ report: false });
    media.resuming = { autoplay: wantPlay };
    watch.feeder?.destroy();
    watch.feeder = null;
    watch.pendingSeek = Math.max(0, at - watchOffset());
    watch.pausedAt = 0;
    setHold("Getting it ready…");
    const tail = watch.mutQueue.at(-1);
    if (tail && tail.type === "resume" && tail.sid === sid) {
      tail.at = at;
      tail.recoveryUsed = recoveryUsed;
    } else {
      watch.mutQueue.push({ type: "resume", sid, at, recoveryUsed });
    }
    return drainWatchMutations(sid);
  }

  /* The Subtitles and Audio pickers: sheets inside the stage, so they open in full screen too. */

  function watchSheetOpen() {
    return Boolean($("watch-audio-sheet").open || $("watch-subs-sheet").open);
  }

  function openWatchSheet(dialog) {
    openSheet(dialog);
    showHud({ pin: true });
    dialog.querySelector?.('[aria-checked="true"]')?.focus?.();
  }

  /** One radio row: a label, a quiet detail, an optional tag and the check for the active one. */
  function watchOption({ label, detail = "", tag = "", checked, onPick }) {
    const row = element("button", "watch-option");
    row.type = "button";
    row.setAttribute("role", "radio");
    row.setAttribute("aria-checked", String(checked));
    row.tabIndex = checked ? 0 : -1;
    const copy = element("span", "watch-option-copy");
    const head = element("span", "watch-option-label", label);
    if (tag) head.append(element("span", "watch-option-tag", tag));
    copy.append(head);
    if (detail) copy.append(element("span", "watch-option-detail", detail));
    row.append(copy, svgIcon("i-check", "watch-option-check"));
    row.addEventListener("click", (event) => {
      event?.stopPropagation?.();
      onPick();
    });
    return row;
  }

  function subtitleOptionDetail(sub) {
    if (cleanString(sub.detail)) return sub.detail.trim();
    const name = languageName(sub.lang);
    return name && name.toLowerCase() !== String(sub.label || "").toLowerCase() ? name : "";
  }

  function renderSubsSheet() {
    const subs = watch.session?.subtitles || [];
    const rows = [
      watchOption({ label: "Off", checked: !subs.some((t) => t.id === watch.subId), onPick: () => chooseSubtitle(-1) }),
      ...subs.map((sub) => watchOption({
        label: sub.label || languageName(sub.lang) || "Subtitles",
        detail: subtitleOptionDetail(sub),
        tag: sub.origin === "embedded" ? "In this file" : (sub.forced === true ? "(Forced)" : ""),
        checked: sub.id === watch.subId,
        onPick: () => chooseSubtitle(sub.id),
      })),
    ];
    const clock = watch.subtitleClock;
    const idx = subs.findIndex((sub) => sub.id === watch.subId && sub.sync_id === clock?.id);
    if (idx >= 0 && typeof clock?.original === "boolean") {
      rows.splice(idx + 2, 0, watchOption({
        label: clock.original ? "Time to this file" : "Original timing",
        checked: false,
        detail: clock.original ? "Original timing" : "Timed to this file",
        onPick: () => {
          const key = `${watch.session.sid}|${subs[idx].id}`;
          if (clock.original) watch.subOriginal.delete(key);
          else watch.subOriginal.add(key);
          applyTiming(watch.session, subs[idx], !clock.original);
        },
      }));
    }
    $("watch-subs-list").replaceChildren(...rows);
    renderSubsAppearanceControls();
  }

  function applyQuickSubPref(key, value) {
    watch.prefs = { ...sessionPrefs(), [key]: value };
    applySubtitleAppearanceToStage();
    if (profiles.id !== "guest" && viewerIdFor(watch.audience) === profiles.id) {
      patchPlaybackPrefs({ [key]: value });
    }
  }

  function renderSubsAppearanceControls() {
    const prefs = sessionPrefs();
    const mountPills = (id, key, options) => {
      const box = $(id);
      if (!box) return;
      if (box.children.length !== options.length) {
        box.replaceChildren(...options.map(([val, label]) => {
          const btn = element("button", "watch-sub-pill", label);
          btn.type = "button";
          btn.setAttribute("role", "radio");
          btn.addEventListener("click", (e) => {
            e?.stopPropagation?.();
            haptic();
            applyQuickSubPref(key, val);
          });
          return btn;
        }));
      }
      // Updated in place: rebuilding the row would drop keyboard focus from the pill just chosen.
      const current = Math.max(0, options.findIndex(([val]) => val === prefs[key]));
      [...box.children].forEach((btn, index) => {
        setAttr(btn, "aria-checked", String(index === current));
        btn.tabIndex = index === current ? 0 : -1;
      });
    };
    mountPills("watch-sub-size-pills", "subtitle_size", [["small", "Small"], ["default", "Default"], ["large", "Large"]]);
    mountPills("watch-sub-style-pills", "subtitle_style", [["minimal", "Minimal"], ["glass", "Glass"], ["cinema", "Cinema"], ["high_contrast", "High"]]);
    mountPills("watch-sub-pos-pills", "subtitle_position", [["low", "Low"], ["default", "Default"], ["raised", "Raised"]]);
    const valEl = $("watch-sub-offset-val");
    if (valEl) {
      const o = Number(watch.subOffset) || 0;
      setText(valEl, `${o > 0 ? "+" : ""}${o.toFixed(1)}s`);
    }
    const resetEl = $("watch-sub-offset-reset");
    if (resetEl) resetEl.hidden = Math.abs(Number(watch.subOffset) || 0) < 0.01;
  }

  async function openSubsSheet() {
    const session = watch.session;
    if (!session) return;
    if (!session.subtitles?.length) {
      await refreshSessionInfo(session);
      if (watch.session?.sid !== session.sid) return;
    }
    haptic();
    const status = $("watch-subs-search-status");
    if (status) { status.hidden = true; setText(status, ""); }
    renderSubsSheet();
    openWatchSheet($("watch-subs-sheet"));
  }

  function subtitleSearchRequestFor(session, prefLang, item = null) {
    const mediaId = cleanString(session?.media_id) || "";
    const season = Number.isInteger(session?.season) && session.season >= 0 ? session.season : null;
    const episode = Number.isInteger(session?.episode) && session.episode > 0 ? session.episode : null;
    const itemKind = item?.kind === "movie" || item?.kind === "series" || item?.kind === "anime" ? item.kind : null;
    const prefix = mediaId.split(":")[0].toLowerCase();
    const kind = itemKind
      || (prefix === "al" ? "anime" : (prefix === "tv" || prefix === "show" ? "series" : kindFor(mediaId, season)));
    let imdbId = cleanString(session?.imdb_id) || cleanString(item?.ids?.imdb) || null;
    let tmdbId = Number.isInteger(session?.tmdb_id) && session.tmdb_id > 0
      ? session.tmdb_id
      : (Number.isInteger(item?.ids?.tmdb) && item.ids.tmdb > 0 ? item.ids.tmdb : null);
    if (!imdbId) {
      const imdbMatch = /(?:^|:)(tt\d{5,})$/i.exec(mediaId);
      if (imdbMatch) imdbId = imdbMatch[1].toLowerCase();
    }
    if (!tmdbId) {
      const tmdbMatch = /^(?:movie|series|anime|tv|show)(?::tmdb)?:(\d+)$/i.exec(mediaId) || /^tmdb:(\d+)$/i.exec(mediaId);
      if (tmdbMatch) {
        const parsed = Number(tmdbMatch[1]);
        if (Number.isSafeInteger(parsed) && parsed > 0) tmdbId = parsed;
      }
    }
    const lang = cleanString(prefLang) || "en";
    const body = { kind, languages: [lang] };
    if (imdbId) body.imdb_id = imdbId;
    if (tmdbId) body.tmdb_id = tmdbId;
    if (kind !== "movie" && season !== null) body.season = season;
    if (kind !== "movie" && episode !== null) body.episode = episode;
    return body;
  }

  async function searchOnlineSubtitles() {
    const session = watch.session;
    if (!session) return;
    const btn = $("watch-subs-search");
    const status = $("watch-subs-search-status");
    if (btn) btn.disabled = true;
    if (status) { status.hidden = false; setText(status, "Searching online subtitles…"); }
    const preferred = sessionPrefs().subtitle_lang;
    const prefLang = preferred && preferred !== "device_default"
      ? preferred
      : (session.preferred_subtitle_lang || "en");
    try {
      let body = subtitleSearchRequestFor(session, prefLang);
      if (!body.imdb_id && !body.tmdb_id && session.media_id) {
        const item = await getJson(`/api/v1/media/${encodeURIComponent(session.media_id)}`).catch(() => null);
        if (watch.session?.sid !== session.sid) return;
        body = subtitleSearchRequestFor(session, prefLang, item);
      }
      const res = await apiJson("/api/v1/subtitles/search", {
        method: "POST",
        body,
        includeSetupToken: false,
        timeoutMs: 20000,
      });
      if (watch.session?.sid !== session.sid) return;
      const found = Array.isArray(res?.subtitles) ? res.subtitles : (Array.isArray(res) ? res : []);
      if (!found.length) {
        if (status) { status.hidden = false; setText(status, "No additional online subtitles found."); }
        return;
      }
      const existing = Array.isArray(session.subtitles) ? [...session.subtitles] : [];
      let nextId = existing.reduce((max, s) => Math.max(max, Number(s?.id) || 0), 100);
      let added = 0;
      for (const item of found) {
        let vttUrl = cleanString(item?.vtt_url) || cleanString(item?.url) || (cleanString(item?.filename) ? `/api/v1/subtitles/file/${encodeURIComponent(item.filename)}` : null);
        if (!vttUrl) continue;
        const syncId = cleanString(item?.sync_id);
        if (syncId && !vttUrl.includes("sync=")) {
          vttUrl = `${vttUrl}${vttUrl.includes("?") ? "&" : "?"}sync=${encodeURIComponent(syncId)}`;
        }
        if (existing.some((s) => s.vtt_url === vttUrl)) continue;
        const lang = cleanString(item?.language) || cleanString(item?.lang) || prefLang;
        nextId += 1;
        existing.push({
          id: nextId,
          label: cleanString(item?.label) || cleanString(item?.language_name) || languageName(lang) || "Online subtitle",
          lang,
          detail: cleanString(item?.provider) || cleanString(item?.source) || "Online",
          format: cleanString(item?.format)?.toLowerCase() || "",
          forced: item.forced === true,
          vtt_url: vttUrl,
        });
        added += 1;
      }
      session.subtitles = existing;
      renderSubsSheet();
      renderWatch();
      if (status) {
        status.hidden = false;
        setText(status, added ? `Added ${added} online subtitle${added === 1 ? "" : "s"}.` : "All found subtitles are already listed.");
      }
    } catch {
      if (status) { status.hidden = false; setText(status, "Couldn’t search online subtitles right now."); }
    } finally {
      if (btn) btn.disabled = false;
    }
  }

  function chooseSubtitle(id) {
    watch.subId = id;
    watch.subTouched = true;
    addSubtitleTracks(watch.session);
    haptic();
    $("watch-subs-sheet").close?.();
    renderWatch();
  }

  /** Audio can change when the lane supports switching (remux / night_mix_available), never raw Direct MP4. */
  function audioTracksSwitchable(session) {
    return (Boolean(session?.night_mix_available) || session?.lane === "remux") && audioTracksOf(session).length > 0;
  }

  function audioChoices(session) {
    return Boolean(session?.night_mix_available) || (session?.lane === "remux" && audioTracksOf(session).length > 1);
  }

  function renderAudioSheet() {
    const session = watch.session;
    const tracks = audioTracksSwitchable(session) ? audioTracksOf(session) : [];
    const active = activeAudioTrack(session);
    const hasSelected = Boolean(active && tracks.includes(active));
    $("watch-audio-tracks-section").hidden = tracks.length === 0;
    const rows = tracks.map((track, index) => {
      const row = watchOption({
        label: audioTrackLabel(track),
        checked: track === active,
        onPick: () => chooseAudioTrack(track),
      });
      if (!hasSelected && index === 0) row.tabIndex = 0;
      return row;
    });
    $("watch-audio-tracks").replaceChildren(...rows);
    const nightOk = Boolean(session?.night_mix_available);
    $("watch-night-section").hidden = !nightOk;
    const night = $("watch-night");
    setAttr(night, "aria-checked", String(Boolean(session?.night_mix)));
    night.disabled = watch.audioBusy;
    syncWatchNightInline(session);
    const note = $("watch-audio-note");
    note.hidden = nightOk;
    if (!nightOk) setText(note, nightMixNote(session));
  }

  function syncWatchNightInline(session) {
    const btn = $("watch-night-inline");
    if (!btn) return;
    const nightOk = Boolean(session?.night_mix_available);
    btn.hidden = !nightOk;
    setAttr(btn, "aria-checked", String(Boolean(session?.night_mix)));
    btn.disabled = watch.audioBusy;
  }

  function openAudioSheet() {
    const session = watch.session;
    if (!session) return;
    if (!audioChoices(session)) {
      toast(nightMixNote(session));
      return;
    }
    haptic();
    renderAudioSheet();
    openWatchSheet($("watch-audio-sheet"));
  }

  function chooseAudioTrack(track) {
    const session = watch.session;
    $("watch-audio-sheet").close?.();
    if (!session || track === activeAudioTrack(session)) return;
    haptic();
    switchAudio({ audio_index: track.index }, (next) => `Audio: ${audioTrackLabel(activeAudioTrack(next) || track)}`);
  }

  function toggleNightMix() {
    const session = watch.session;
    if (!session?.night_mix_available) return;
    haptic();
    const night = !session.night_mix;
    switchAudio({ night }, () => (night ? "Late-night audio on" : "Late-night audio off"));
  }

  /**
   * One audio change: serialized with `/resume` per SID so overlapping server revisions
   * always carry the latest seek and play intent into the final attach.
   */
  function switchAudio(change, describe) {
    const initial = watch.session;
    if (!initial || watch.audioBusy) return Promise.resolve();
    const sid = initial.sid;
    const wasPlaying = watchVideo.paused === false;
    const currentWantPlay = watchMedia ? watchMedia.wantPlay : wasPlaying;
    watch.mutPlayIntent = watch.mutRunning ? (watch.mutPlayIntent ?? currentWantPlay) : currentWantPlay;
    watch.audioBusy = true;
    watch.shortEnd = null;
    renderAudioSheet();
    watch.mutQueue.push({ type: "audio", sid, change, describe });
    return drainWatchMutations(sid);
  }

  /* The full-screen controls: a tap shows them; playing, they fade after a moment. */

  function stageFullscreen() {
    const stage = $("watch-stage");
    return Boolean(stage) && (document.fullscreenElement === stage || document.webkitFullscreenElement === stage);
  }

  /** Paused, mid-scrub, with a picker open, or with keyboard focus inside, the controls stay up. */
  function hudPinned() {
    const overlay = $("watch-fs-overlay");
    const active = document.activeElement;
    const keyboardFocusInside = Boolean(
      active
      && overlay?.contains?.(active)
      && (document.documentElement?.dataset?.input === "key" || active.matches?.(":focus-visible")),
    );
    return watchVideo.paused !== false || watch.fsScrubbing || watchSheetOpen() || keyboardFocusInside;
  }

  function setHud(visible, { cause = "" } = {}) {
    const stage = $("watch-stage");
    const overlay = $("watch-fs-overlay");
    stage.dataset.fsHudExit = !visible && cause === "timeout" ? "slow" : "";
    stage.dataset.fsHud = String(visible);
    setAttr(overlay, "aria-hidden", String(!visible));
    overlay.inert = !visible;
    if (!visible) {
      clearTimeout(watch.hudTimer);
      watch.hudTimer = 0;
      // Hidden controls never keep focus; move focus to the stage so keyboard navigation isn't lost.
      if (overlay.contains?.(document.activeElement)) {
        if (stage.tabIndex < 0) stage.tabIndex = -1;
        if (typeof stage.focus === "function") stage.focus({ preventScroll: true });
        else document.activeElement?.blur?.();
      }
    }
  }

  function scheduleHudHide() {
    clearTimeout(watch.hudTimer);
    watch.hudTimer = 0;
    if ($("watch-stage").dataset.fsHud !== "true" || hudPinned()) return;
    watch.hudTimer = setTimeout(() => {
      watch.hudTimer = 0;
      if (!hudPinned()) setHud(false, { cause: "timeout" });
    }, FS_HUD_MS);
  }

  function showHud({ pin = false } = {}) {
    if (!stageFullscreen()) return;
    setHud(true);
    if (pin) clearTimeout(watch.hudTimer);
    else scheduleHudHide();
  }

  function toggleHud() {
    if ($("watch-stage").dataset.fsHud === "true") setHud(false);
    else showHud();
  }

  function setRotation(degrees) {
    watch.rotate = degrees;
    $("watch").dataset.rotate = String(degrees);
    haptic();
    renderWatch();
  }

  /** While the stage is turned it is the whole screen: the page underneath never scrolls. */
  function syncRotatedRoot(rotated) {
    for (const root of [document.documentElement, document.body]) root?.classList?.toggle("watch-rotated", rotated);
  }

  /**
   * Full screen wherever this screen can do it: the Fullscreen API on Android Chrome (a Pixel
   * Fold), tablets and computers; the prefixed one on older WebKit; and on an iPhone, whose
   * Safari only takes a <video> full screen, the native player.
   */
  function fullscreenSupported() {
    const stage = $("watch-stage");
    if (typeof stage?.requestFullscreen === "function" && document.fullscreenEnabled !== false) return true;
    if (typeof stage?.webkitRequestFullscreen === "function") return true;
    return typeof watchVideo?.webkitEnterFullscreen === "function";
  }

  function isFullscreen() {
    return Boolean(document.fullscreenElement || document.webkitFullscreenElement || watchVideo?.webkitDisplayingFullscreen);
  }

  /** A promise's rejection, or a throw, is the browser saying no: the screen stays as it is. */
  const quietly = (call) => {
    try {
      call()?.catch?.(() => {});
    } catch { /* stays as it is */ }
  };

  function unlockOrientation() {
    quietly(() => globalThis.screen?.orientation?.unlock?.());
  }

  function exitFullscreen() {
    if (document.fullscreenElement && typeof document.exitFullscreen === "function") quietly(() => document.exitFullscreen());
    else if (document.webkitFullscreenElement && typeof document.webkitExitFullscreen === "function") quietly(() => document.webkitExitFullscreen());
    else if (watchVideo?.webkitDisplayingFullscreen) quietly(() => watchVideo.webkitExitFullscreen?.());
    unlockOrientation();
  }

  function toggleFullscreen() {
    if (isFullscreen()) {
      exitFullscreen();
      return;
    }
    // Native full screen turns the picture itself; a manual turn on top would turn it twice.
    if (watch.rotate !== 0) setRotation(0);
    const stage = $("watch-stage");
    // On a phone or tablet the picture wants the long edge: lock to landscape once it's up.
    const lockLandscape = () => {
      if (hereScreen.form !== "computer") quietly(() => globalThis.screen?.orientation?.lock?.("landscape"));
    };
    let request = null;
    try {
      if (typeof stage?.requestFullscreen === "function" && document.fullscreenEnabled !== false) request = stage.requestFullscreen();
      else if (typeof stage?.webkitRequestFullscreen === "function") request = stage.webkitRequestFullscreen();
      else if (typeof watchVideo?.webkitEnterFullscreen === "function") request = watchVideo.webkitEnterFullscreen();
      else return;
    } catch {
      return;
    }
    if (request && typeof request.then === "function") request.then(lockLandscape, () => {});
    else lockLandscape();
  }

  /** Every way a screen can leave full screen keeps the button honest and frees the rotation lock. */
  function onFullscreenChange() {
    const fsStage = $("watch-stage");
    if (fsStage?.dataset) fsStage.dataset.nativeFs = String(Boolean(watchVideo?.webkitDisplayingFullscreen));
    renderSubtitleOverlay();
    if (!isFullscreen()) {
      unlockOrientation();
      if (watch.fsScrubbing) {
        watch.fsScrubbing = false;
        renderWatchTimes();
      }
    }
    // In: the controls show for a moment, so the way out is visible. Out: they're gone.
    if (stageFullscreen()) showHud();
    else setHud(false);
    renderWatch();
  }

  /* Render. */

  function truthLine(session) {
    if (!session) return "";
    const parts = [session.truth || ""];
    const audience = normalizeAudience(session.audience ?? watch.audience);
    if (audience.kind !== "everyone") parts.push(audienceLabel(audience));
    return parts.filter(Boolean).join(" · ");
  }

  function renderWatchTimes() {
    if (!watch.session) return;
    const position = titleTime();
    const duration = watchDuration();
    const watchScrub = $("watch-scrub");
    if (!watch.scrubbing) {
      const max = String(Math.max(1, Math.round(duration)));
      if (watchScrub.max !== max) watchScrub.max = max;
      watchScrub.value = String(Math.round(position));
    }
    const shown = watch.scrubbing ? Number(watchScrub.value) || 0 : position;
    const watchFill = duration > 0 ? `${Math.min(100, (shown / duration) * 100)}%` : "0%";
    watchScrub.style.setProperty("--fill", watchFill);
    $("watch-scrub-ruler")?.style?.setProperty?.("--fill", watchFill);
    setAttr(watchScrub, "aria-valuetext", `${clock(shown)} of ${clock(duration)}`);
    setText($("watch-position"), clock(watch.scrubbing ? Number(watchScrub.value) : position));
    setText($("watch-duration"), duration > 0 ? clock(duration) : "");
    const fsScrub = $("watch-fs-scrub");
    if (!watch.fsScrubbing) {
      const max = String(Math.max(1, Math.round(duration)));
      if (fsScrub.max !== max) fsScrub.max = max;
      fsScrub.value = String(Math.round(position));
    }
    const fsShown = watch.fsScrubbing ? Number(fsScrub.value) || 0 : position;
    fsScrub.style.setProperty("--fill", duration > 0 ? `${Math.min(100, (fsShown / duration) * 100)}%` : "0%");
    setAttr(fsScrub, "aria-valuetext", `${clock(fsShown)} of ${clock(duration)}`);
    setText($("watch-fs-pos"), clock(fsShown));
    setText($("watch-fs-dur"), duration > 0 ? clock(duration) : "");
    const remEl = $("watch-fs-rem");
    if (remEl) {
      const remMins = duration > 0 ? Math.max(0, Math.ceil((duration - fsShown) / 60)) : 0;
      setText(remEl, duration > 0 && remMins > 0 ? `· ${remMins >= 60 ? `${Math.floor(remMins / 60)}h ${remMins % 60}m` : `${remMins}m`} left` : "");
    }
    const playing = watchVideo.paused === false;
    setText($("watch-ends"), playing && duration > position ? `Ends at ${timeFmt.format(new Date(Date.now() + (duration - position) * 1000))}` : "");
    const sleepLabel = sleepChipValue(watch.sleep, Date.now(), isMovieSession(watch.session));
    setText($("watch-sleep-value"), sleepLabel);
    setText($("watch-sleep-live"), sleepLabel !== "Off" ? sleepLabel : "");
    syncMediaSessionPosition(duration, position);
  }

  function renderWatch() {
    const node = $("watch");
    const active = watchActive();
    app.dataset.here = String(active);
    syncRotatedRoot(active && watch.rotate !== 0);
    if (!active) {
      syncModebar({ immediateCollapse: true });
      return;
    }
    const session = watch.session;
    if (session?.media_id && artworkFor !== session.media_id) showArtwork(session.media_id);
    const handoff = watch.lane?.kind === "handoff";
    const paused = watchVideo.paused !== false;
    node.dataset.rotate = String(watch.rotate);
    node.dataset.state = !session ? "opening" : handoff ? "handoff" : paused ? "paused" : "playing";
    setText($("watch-title"), session?.title || watch.opening?.title || "");
    setText($("watch-subtitle"), session?.subtitle || watch.opening?.subtitle || "");
    setText($("watch-truth"), truthLine(session));
    setText($("watch-hold"), watch.hold);

    const playLabel = paused ? "Play" : "Pause";
    for (const [button, icon] of [[$("watch-play"), $("watch-play-icon")], [$("watch-disc"), $("watch-disc-icon")]]) {
      swapIcon(icon, paused ? "#i-play" : "#i-pause");
      setAttr(button, "aria-label", playLabel);
      button.disabled = !session || handoff;
    }
    $("watch-back").disabled = !session || handoff;
    $("watch-forward").disabled = !session || handoff;
    $("watch-scrub").disabled = !session || handoff;
    $("watch-upright").hidden = watch.rotate === 0;
    // The disc is only there while paused; playing, it is out of the tab order too.
    const disc = $("watch-disc");
    const discShown = node.dataset.state === "paused";
    // Hiding the disc while it has focus would strand keyboard focus on a hidden control:
    // it moves to the play button, which does the same job.
    if (!discShown && document.activeElement === disc) $("watch-play").focus?.();
    disc.tabIndex = discShown ? 0 : -1;
    setAttr(disc, "aria-hidden", String(!discShown));
    const fullscreen = $("watch-fullscreen");
    fullscreen.hidden = !fullscreenSupported();
    if (!fullscreen.hidden) {
      const full = isFullscreen();
      setAttr(fullscreen, "aria-label", full ? "Exit full screen" : "Full screen");
      setAttr($("watch-fullscreen-icon"), "href", full ? "#i-shrink" : "#i-expand");
    }

    const sleepValue = sleepChipValue(watch.sleep, Date.now(), isMovieSession(session));
    setText($("watch-sleep-value"), sleepValue);
    setText($("watch-sleep-live"), sleepValue !== "Off" ? sleepValue : "");
    setAttr($("watch-sleep"), "aria-label", `Sleep timer: ${sleepValue}`);
    const sleepStepKey = String(watch.sleep.step);
    for (const pill of $("watch-sleep-pills")?.children || []) {
      const checked = pill.dataset?.sleep === sleepStepKey;
      pill.setAttribute?.("aria-checked", String(checked));
      pill.tabIndex = checked ? 0 : -1;
    }
    setAttr($("watch-sleep-end-pill"), "aria-label", isMovieSession(session) ? "End of film" : "End of episode");
    syncWatchNightInline(session);
    const subs = session?.subtitles || [];
    const sub = subs.find((t) => t.id === watch.subId);
    const subsValue = sub ? sub.label : subs.length ? "Off" : "None";
    const subsAvailable = Boolean(subs.length || session?.media_id);
    setText($("watch-subs-value"), subsValue);
    setAttr($("watch-subs"), "aria-label", `Subtitles: ${subsValue}`);
    if (subsAvailable) $("watch-subs").removeAttribute("aria-disabled");
    else setAttr($("watch-subs"), "aria-disabled", "true");
    const audioValue = audioChipValue(session);
    const audioOk = audioChoices(session);
    const nightState = session?.night_mix_available ? `. Late-night audio ${session?.night_mix ? "on" : "off"}` : "";
    setText($("watch-audio-value"), audioValue);
    setAttr($("watch-audio"), "aria-disabled", String(!audioOk));
    setAttr($("watch-audio"), "aria-label", audioOk ? `Audio: ${audioValue}${nightState}` : `Audio: ${audioValue}. ${nightMixNote(session)}`);
    setAttr($("watch-fs-audio"), "aria-label", `Audio: ${audioValue}`);
    setAttr($("watch-fs-subs"), "aria-label", `Subtitles: ${subsValue}`);
    setText($("watch-fs-title"), session?.title || watch.opening?.title || "");
    setText($("watch-fs-subtitle"), session?.subtitle || watch.opening?.subtitle || "");
    setText($("watch-fs-truth"), session?.truth || "");
    if ($("watch")?.dataset) $("watch").dataset.buffering = String(Boolean(watch.buffering));
    setAttr($("watch-fs-play-icon"), "href", paused ? "#i-play" : "#i-pause");
    setAttr($("watch-fs-play"), "aria-label", playLabel);
    for (const id of ["watch-fs-play", "watch-fs-back", "watch-fs-forward", "watch-fs-scrub"]) $(id).disabled = !session || handoff;
    const rotateValue = rotateLabel(watch.rotate);
    setText($("watch-rotate-value"), rotateValue);
    setAttr($("watch-rotate"), "aria-label", `Rotate the picture: ${rotateValue}`);

    const resume = $("watch-resume");
    resume.hidden = watch.resumeAt === null;
    if (watch.resumeAt !== null) setText($("watch-resume-label"), `Resume at ${clock(watch.resumeAt)}`);

    const tvId = session?.from_device || selectedId;
    const tv = devices.get(tvId);
    const name = tv?.name || session?.from_name || "the TV";
    const off = !tv?.online;
    const send = $("watch-send");
    send.hidden = !session?.from_device && off;
    send.disabled = !session || off || watch.sending;
    setText($("watch-send-label"), off ? `${name} is off` : watch.sending ? `Sending to ${name}…` : `Send to ${name}`);

    const players = herePlayers();
    const remembered = rememberedPlayer();
    setText($("watch-open-label"), openLabel(players, remembered));
    $("watch-open").disabled = !session;
    $("watch-open-more").hidden = !remembered || players.length < 2;
    renderWatchTimes();
    syncModebar();
  }

  /* Household profiles. An online TV owns the current profile. With no TV online this
   * browser has its own (see `solo`). A phone already playing a title keeps its own
   * session, audience and lease. */

  function profileAudience(profile) {
    if (profile.id === "guest") return { kind: "guest" };
    if (profile.id === "household") return { kind: "everyone" };
    return { kind: "viewer", name: profile.name, profile_id: profile.id };
  }

  function profileById(id) {
    return profiles.list?.profiles.find((p) => p.id === id);
  }

  /** The TV whose viewer this browser follows, or null while it has its own. */
  function currentRoom() {
    const device = activeDevice();
    return device?.online || !soloViewer() ? device : null;
  }

  function currentAudience() {
    const room = currentRoom();
    const viewer = room ? null : soloViewer();
    return viewer ? profileAudience(profileById(viewer.id) || viewer) : room?.audience;
  }

  function resetPersonalCatalogViews(clearSearchUi) {
    resumeAsk = null;
    invalidateSearch();
    Object.assign(searchView, { query: "", items: [], hops: [], painted: false });
    if (clearSearchUi) {
      sharedInput = null;
      searchInput.value = "";
      clearResults(SEARCH_HINT);
      if ($("search-sheet").open) $("search-sheet").close();
    }
    wall.abort?.abort();
    wall.gen++;
    wall.items = [];
    wall.tiles.clear();
    wall.conn = null;
    wall.strip = [];
    wall.origin = { title: null, keys: new Set() };
    detail.abort?.abort();
    detail.seasonAbort?.abort();
    detail.gen++;
    detail.seasonGen++;
    Object.assign(detail, { title: null, item: null, episodes: [], seasons: [], primaryTarget: null, pinnedPack: null, workAudioMode: null, activeWorkId: null });
    invalidatePrints();
    forgetCollection();
    for (const id of ["prints-sheet", "resume-sheet", "title-sheet", "collection-sheet", "connection-sheet"]) {
      if ($(id).open) $(id).close();
    }
    mediaCache.clear();
    continueAbort?.abort();
    continueGen++;
    // "ready-rail" left the page when Newly Ready moved into Saved (#78);
    // skip any rail the page no longer has instead of throwing mid-reset.
    for (const type of ["continue", "ready"]) {
      const rail = $(`${type}-rail`);
      if (rail) rail.hidden = true;
      $(`${type}-track`)?.replaceChildren();
    }
    radar.items = [];
    radar.home = [];
    radar.coverage = "";
    radar.reading++;
    browse.abort?.abort();
    browse.gen++;
    browse.savedRemovals = null;
    browse.loaded = false;
    // Nor may an answer that is still on its way bring back what is forgotten here.
    browse.loads++;
    resetLibraryFilters();
    browse.categories = [];
    browse.anime = [];
    browse.feed = null;
    browse.groupKey = null;
    // What the household calls its tabs and playlists is not for every viewer. Until the next
    // one's own have loaded there is nothing to tap, and nothing to hear.
    browse.library = { enabled: false, libraryOnly: false, sections: [] };
    Object.assign(browse, { shelf: "", shelfSort: "", facetsScope: "", chipsPlace: "" });
    renderShelfGroups([]);
    renderLibraryShelves();
    $("shelf-chips").replaceChildren();
    $("shelf-chips").hidden = true;
    $("shelf-chips").setAttribute("aria-label", "Shelf picks");
    $("browse-grid").setAttribute("aria-label", "Titles");
    browse.selection.clear();
    browse.scrollY = 0;
    $("browse-grid").replaceChildren();
    $("browse-more").hidden = true;
    $("browse-retry").hidden = true;
    $("browse-alt").hidden = true;
    $("browse-unfilter").hidden = true;
    renderLibraryFilters();
    setText($("browse-status"), "");
    seasonData = null;
  }

  function clearDiagnostics() {
    diagnosticsReqId += 1;
    diagnosticsData = null;
    lanTelemetryData = null;
    seasonData = null;
    diagnosticsProbed = false;
    $("diag-loading").hidden = true;
    if (diagnosticsProbing) setDiagnosticsProbing(false);
    $("diag-content")?.replaceChildren();
    $("diag-copy").disabled = true;
    $("tab-diag-badge").hidden = true;
    renderInlineAlert($("diag-error"), null);
  }

  function clearPersonalViews(keepShare) {
    clearDiagnostics();
    cancelReturnToRemote();
    hideToast();
    hideThrow();
    resetPersonalCatalogViews(!keepShare);
    profiles.editing = null;
    profiles.confirm = null;
    for (const id of ["profile-confirm", "profile-editor"]) {
      if ($(id).open) $(id).close();
    }
    watch.catchPlan = null;
    watch.planning = null;
    if (watch.opening && !watch.session) {
      watch.startGen++;
      watch.busy = false;
      watch.opening = null;
      setHold("");
    }
    artworkFor = null;
    radar.pending = null;
    savedWrite = null;
    $("title-saved").disabled = false;
    radar.error = false;
    radar.writing = null;
    radar.dirty = false;
    if (setupSheet.open && activeSetupTab === "diagnostics") {
      loadDiagnostics();
    }
    playbackPrefs = profiles.id === "household" ? readCachedPlaybackPrefs() : { ...DEFAULT_PLAYBACK_PREFS };
    applySkipStepUi();
    applySubtitleAppearanceToStage();
    renderPreferences();
    if (profiles.id !== "guest") loadPlaybackPrefs();
    if (app.dataset.mode === "browse") loadBrowse();
  }

  function profilePolicyRev(profile) {
    return typeof profile?.policy_rev === "number" && Number.isFinite(profile.policy_rev) && profile.policy_rev >= 0
      ? Math.floor(profile.policy_rev) : 0;
  }

  // Same-viewer parental/source policy edit: drop cached catalog/search/detail/wall
  // state and reload visible lists while keeping profile editor, pending writes,
  // Watch Here, and playbackPrefs intact.
  function invalidatePolicyViews() {
    clearDiagnostics();
    if (setupSheet.open && activeSetupTab === "diagnostics") loadDiagnostics();
    resetPersonalCatalogViews(true);
    if (app.dataset.mode === "browse") loadBrowse();
    else if (profiles.id !== "guest") loadContinue({ refreshRadar: true });
  }

  function syncViewer(roster = null) {
    const id = viewerIdFor(currentAudience());
    const room = currentRoom()?.id || "";
    if (profiles.id === id && profiles.device === room) return false;
    profiles.epoch++;
    profiles.load++;
    profiles.pending = null;
    profiles.failed = false;
    profiles.policyRev = null;
    if (profiles.device !== room) profiles.list = roster;
    profiles.device = room;
    profiles.id = id;
    browse.userPickedSection = false;
    browse.librarySort = "recent";
    const keepShare = sharedInput && $("search-sheet").open
      && (initialRoom === "devices" || (initialRoom === "profiles" && Boolean(roster)));
    clearPersonalViews(keepShare);
    if (!roster && profiles.supported !== false) refreshProfiles();
    return true;
  }

  // The HTTP response may arrive before or after the WS room update.
  // Never replay an old selection over a more recent room event.
  // `alone` marks an answer about this browser's own viewer. It says nothing about a TV.
  function acceptProfiles(data, { alone = !profiles.device } = {}) {
    if (!Array.isArray(data?.profiles) || !data.profiles.some((p) => p?.id === "household")) return false;
    const prevPolicyRev = profiles.policyRev;
    profiles.list = data;
    profiles.failed = false;
    profiles.missed = false;
    profiles.supported = true;
    const device = activeDevice();
    const selected = profileById(data.active_id);
    const refused = alone && soloViewer()?.id !== data.active_id ? soloViewer() : null;
    if (refused) {
      // Deleted, or its PIN is due again. Ask again as whoever this browser is now.
      dropSoloViewer(refused.id);
      profiles.list = null;
      if (!syncViewer()) refreshProfiles({ force: true });
      toast(data.profiles.some((p) => p?.id === refused.id)
        ? `${refused.name} needs its PIN again` : `${refused.name} is no longer available`);
      return true;
    }
    if (!alone && device && selected && (data.room_rev == null || data.room_rev >= (device.roomRev || 0))) {
      device.audience = profileAudience(selected);
      if (data.room_rev != null) device.roomRev = data.room_rev;
    }
    const viewerChanged = syncViewer(data);
    const active = profileById(profiles.id);
    const nextPolicyRev = active ? profilePolicyRev(active) : 0;
    if (!viewerChanged && prevPolicyRev !== null && nextPolicyRev !== prevPolicyRev) {
      invalidatePolicyViews();
    }
    profiles.policyRev = nextPolicyRev;
    renderRoomBar();
    renderProfilePreferences();
    if ($("setup-token-gate")) updateTokenGate();
    return true;
  }

  function refreshProfiles({ force = false } = {}) {
    if (profiles.pending && !force) return profiles.pending;
    profiles.dirty = false;
    const serial = ++profiles.load;
    const query = profiles.device ? `?device_id=${encodeURIComponent(profiles.device)}`
      : soloViewer() ? `?viewer_id=${encodeURIComponent(soloViewer().id)}` : "";
    profiles.failed = false;
    profiles.pending = getJson(`/api/v1/profiles${query}`)
      .then((data) => {
        if (serial !== profiles.load) return;
        if (!acceptProfiles(data)) throw new Error("Invalid profiles");
      })
      .catch((err) => {
        if (serial !== profiles.load) return;
        const unsupported = !profiles.list && isUnsupportedError(err);
        if (unsupported) profiles.supported = false;
        else profiles.failed = true;
        profiles.missed = !unsupported && !profiles.list;
      })
      .finally(() => {
        if (serial === profiles.load) {
          profiles.pending = null;
          renderRoomBar();
          renderProfilePreferences();
        }
        // A confirming roster can itself change the viewer and retire this
        // read. Finish only once the latest room read has settled.
        bindInitialShare();
      });
    return profiles.pending;
  }

  function renderProfilePreferences() {
    $("pref-profiles-row").hidden = !profiles.list && !profiles.missed;
    const current = profileById(profiles.id);
    setText($("pref-profile-name"), current?.id === "guest" ? "Guest night doesn’t save playback preferences."
      : current ? `Playback settings apply to ${current.name}.`
        : profiles.missed ? "Couldn’t load profiles." : "");
  }

  function profileAvatar(profile) {
    const badge = element("span", "profile-avatar");
    badge.setAttribute("aria-hidden", "true");
    if (profile.id !== "guest") {
      const dye = SWATCH_BOOK[normalizeDye(profile.color)];
      badge.style.backgroundColor = dye.with;
      badge.style.color = dye.ink;
    }
    const symbol = profile.id === "guest" ? "moon" : profile.avatar;
    if (["star", "moon", "sun", "leaf"].includes(symbol)) badge.append(svgIcon(`i-${symbol}`));
    else badge.textContent = profile.name.trim().split(/\s+/).slice(0, 2).map((part) => Array.from(part)[0]).join("").toUpperCase();
    return badge;
  }

  function isSourcePolicyUnrestricted(sp) {
    if (!sp) return true;
    return sp.allow_external_sources !== false
      && sp.allow_catalog_search !== false
      && sp.allowed_local_libraries == null
      && sp.allowed_adapter_libraries == null;
  }

  function isProfileRestricted(profile) {
    if (!profile) return false;
    return Boolean(
      profile.is_kids
      || profile.max_maturity
      || (profile.unrated_policy && profile.unrated_policy !== "allow")
      || !isSourcePolicyUnrestricted(profile.source_policy),
    );
  }

  function isActiveProfileRestricted() {
    return Boolean(profiles.list?.active_restricted) || isProfileRestricted(profileById(profiles.id));
  }

  function profileRequiresPin(profile) {
    if (!profile || profile.id === profiles.id) return false;
    if (profile.pin_required) return true;
    return isActiveProfileRestricted() && Boolean(profiles.list?.parental_pin_configured) && !parentalToken;
  }

  function formatPinCountdown(secs) {
    const total = Math.max(0, Math.ceil(Number(secs) || 0));
    const mins = Math.floor(total / 60);
    const rem = total % 60;
    return `${mins}:${String(rem).padStart(2, "0")}`;
  }

  function formatPinInvalidMessage(attemptsLeft) {
    if (Number.isInteger(attemptsLeft)) {
      if (attemptsLeft === 1) return "That PIN didn’t match. 1 try left.";
      if (attemptsLeft > 1) return `That PIN didn’t match. ${attemptsLeft} tries left.`;
    }
    return "That PIN didn’t match.";
  }

  let pinPrompt = null;

  function clearPinTimer() {
    if (pinPrompt?.timer) {
      clearInterval(pinPrompt.timer);
      pinPrompt.timer = 0;
    }
  }

  function setPinError(message = "", tone = "error") {
    const node = $("pin-error");
    if (!node) return;
    node.hidden = !message;
    node.dataset.tone = tone;
    setText(node, message);
  }

  function startPinLockout(seconds) {
    if (!pinPrompt) return;
    clearPinTimer();
    let remaining = Math.max(1, Math.ceil(Number(seconds) || 60));
    const submitBtn = $("pin-submit");
    if (submitBtn) submitBtn.disabled = true;
    setPinError(`Too many tries. Try again in ${formatPinCountdown(remaining)}`, "warn");
    pinPrompt.timer = setInterval(() => {
      remaining -= 1;
      if (remaining <= 0) {
        clearPinTimer();
        if (submitBtn) submitBtn.disabled = false;
        setPinError("");
      } else {
        setPinError(`Too many tries. Try again in ${formatPinCountdown(remaining)}`, "warn");
      }
    }, 1000);
  }

  function openPinPrompt({ heading = "Enter PIN", subtitle = "", pinLength = null, retryAfter = null, submitLabel = "Unlock", onSubmit, onCancel } = {}) {
    clearPinTimer();
    const sheet = $("pin-sheet");
    const input = $("pin-input");
    const submitBtn = $("pin-submit");
    setText($("pin-heading"), heading);
    setText($("pin-subtitle"), subtitle);
    setText(submitBtn, submitLabel);
    if (input) {
      input.value = "";
      input.placeholder = "•".repeat(pinLength && pinLength >= 4 && pinLength <= 6 ? pinLength : 4);
    }
    if (submitBtn) submitBtn.disabled = false;
    setPinError("");
    pinPrompt = { onSubmit, onCancel, busy: false, timer: 0, resolved: false };
    if (Number.isFinite(retryAfter) && retryAfter > 0) startPinLockout(retryAfter);
    openSheet(sheet);
    input?.focus?.();
  }

  async function submitPinPrompt() {
    const prompt = pinPrompt;
    if (!prompt || prompt.busy || prompt.timer) return;
    const input = $("pin-input");
    const submitBtn = $("pin-submit");
    const pin = String(input?.value || "").replace(/\D+/g, "");
    if (!/^\d{4,6}$/.test(pin)) {
      setPinError("Enter a 4 to 6 digit PIN.", "error");
      input?.focus?.();
      return;
    }
    prompt.busy = true;
    if (submitBtn) submitBtn.disabled = true;
    setPinError("");
    try {
      await prompt.onSubmit(pin);
      if (pinPrompt === prompt) {
        prompt.resolved = true;
        clearPinTimer();
        if (submitBtn) submitBtn.disabled = false;
        if (input) input.value = "";
        $("pin-sheet").close?.();
      }
    } catch (err) {
      if (pinPrompt !== prompt) return;
      if (input) input.value = "";
      if (err?.code === "PIN_LOCKED" || err?.status === 429 || err?.status === 423) {
        startPinLockout(err.retryAfter ?? 60);
      } else if (err?.code === "PIN_INVALID") {
        if (submitBtn) submitBtn.disabled = false;
        setPinError(formatPinInvalidMessage(err.attemptsLeft), "error");
        input?.focus?.();
      } else {
        if (submitBtn) submitBtn.disabled = false;
        setPinError(cleanString(err?.detail) || "Couldn’t verify that PIN. Try again.", "error");
        input?.focus?.();
      }
    } finally {
      if (pinPrompt === prompt) prompt.busy = false;
    }
  }

  function requestParentalUnlock(err, subtitle = "Enter the Guardian PIN to continue.") {
    const target = cleanString(err?.pinTarget) || "household";
    const isHousehold = target === "household";
    const targetProfile = isHousehold ? null : profileById(target);
    const targetName = targetProfile?.name || "this profile";
    const heading = isHousehold ? "Enter Guardian PIN" : `Enter PIN for ${targetName}`;
    const promptSubtitle = isHousehold ? subtitle : `Enter ${targetName}’s PIN to continue.`;
    const pinLength = err?.pinLength || (isHousehold ? profiles.list?.parental_pin_length : targetProfile?.pin_length) || null;
    return new Promise((resolve) => {
      openPinPrompt({
        heading,
        subtitle: promptSubtitle,
        pinLength,
        retryAfter: err?.code === "PIN_LOCKED" ? err.retryAfter : null,
        submitLabel: "Unlock",
        onSubmit: async (pin) => {
          const data = await apiJson("/api/v1/profiles/unlock", {
            method: "POST",
            body: { pin, profile_id: target },
            includeSetupToken: false,
            timeoutMs: 10000,
          });
          if (typeof data?.token !== "string" || !data.token) throw new Error("Could not unlock parental controls.");
          const scope = cleanString(data.scope_profile_id) || target;
          if (scope === "household") setParentalToken(data.token);
          resolve({ token: data.token, scope });
        },
        onCancel: () => resolve(null),
      });
    });
  }

  async function lockParentalControls() {
    if (!parentalToken) return;
    try {
      await apiJson("/api/v1/profiles/lock", { method: "POST", body: {}, includeSetupToken: false, timeoutMs: 8000 });
    } catch { /* clear local token even if Brain already expired it */ }
    setParentalToken(null);
    clearSetupSession();
    setupStatus = null;
    reloadSetupSheet();
    toast("Parental controls locked");
  }

  function renderProfileList(device) {
    const list = $("audience-list");
    const defaultId = profiles.list.default_id || "household";
    const fallback = profileById(defaultId)?.name || "Everyone";
    const local = profiles.id.startsWith("viewer:") ? device?.audience?.name : null;
    // Even an exact name match can have a separate temporary history.
    const imports = readViewers();
    if (local && !imports.some((name) => name.toLowerCase() === local.toLowerCase())) imports.unshift(local);
    renderParentalLockControls();
    setText($("audience-note"), profiles.failed ? "Couldn’t refresh profiles. Try again before switching."
      : device?.online ? `${device.name} returns to ${fallback} after sleep or at 4 AM. If a title is playing or paused at 4 AM, the switch waits until playback ends.`
        : `${device ? `${device.name} is offline` : "No TV is connected"}. Switching changes Browse, Search and Watch Here on ${hereNoun(hereScreen.form)} only.`);
    const key = JSON.stringify([
      profiles.device, profiles.id, defaultId, device?.online,
      profiles.list.profiles, imports,
      Boolean(profiles.list.parental_pin_configured), Boolean(profiles.list.active_restricted), Boolean(parentalToken),
    ]);
    if (key === audienceRendered) return;
    audienceRendered = key;
    const focused = document.activeElement;
    const restore = focused && list.contains?.(focused);
    list.replaceChildren(...profiles.list.profiles.map((profile) => {
      const selected = profiles.id === profile.id;
      const locked = profileRequiresPin(profile);
      const row = element("div", "profile-row");
      const button = element("button", "audience-option");
      button.type = "button";
      button.setAttribute("role", "radio");
      button.setAttribute("aria-checked", String(selected));
      button.tabIndex = selected || (local && profile.id === "household") ? 0 : -1;
      const copy = element("span", "audience-option-copy");
      const titleRow = element("span", "audience-option-title-row");
      titleRow.append(element("span", "audience-option-title", profile.name));
      if (profile.is_kids) titleRow.append(element("span", "profile-badge profile-badge-kids", "Kids"));
      copy.append(titleRow);
      const note = profile.id === "guest" ? (device?.online ? GUEST_DETAIL : SOLO_GUEST_DETAIL)
        : profiles.device && defaultId === profile.id ? "Default on this TV" : "";
      if (note) copy.append(element("span", "audience-option-detail", note));
      if (locked) {
        const lockIcon = svgIcon("i-lock", "profile-lock-icon");
        button.append(profileAvatar(profile), copy, lockIcon, element("span", "sr-only", ", PIN required"), svgIcon("i-check", "audience-check"));
      } else {
        button.append(profileAvatar(profile), copy, svgIcon("i-check", "audience-check"));
      }
      button.addEventListener("click", () => selectProfile(profile));
      row.append(button);
      if (profile.id !== "guest") {
        const edit = element("button", "text-button", "Edit");
        edit.type = "button";
        edit.setAttribute("aria-label", `Edit ${profile.name}`);
        edit.setAttribute("aria-haspopup", "dialog");
        edit.addEventListener("click", () => openProfileEditor(profile));
        row.append(edit);
      }
      return row;
    }));
    if (restore) list.querySelector?.('[aria-checked="true"]')?.focus?.();
    $("profile-imports").hidden = !imports.length;
    $("profile-import-list").replaceChildren(...imports.map((name) => {
      const button = element("button", "text-button", `Import ${name}`);
      button.type = "button";
      button.addEventListener("click", () => openProfileEditor(null, name));
      return button;
    }));
  }

  function confirmProfileChange(heading, message, label, action) {
    profiles.confirm = action;
    setText($("profile-confirm-heading"), heading);
    setText($("profile-confirm-message"), message);
    setText($("profile-proceed"), label);
    openSheet($("profile-confirm"));
    $("profile-cancel").focus();
  }

  async function profileWrite(path, body, done, failed, { allowPinUnlock = true, unlockSubtitle = "Enter the Guardian PIN to manage profiles.", includeSetupToken = false, parentalTokenOverride = null, onStale = null } = {}) {
    if (profiles.busy) {
      onStale?.();
      return;
    }
    const epoch = profiles.epoch;
    profiles.busy = true;
    profiles.load++;
    profiles.pending = null;
    for (const id of ["profile-save", "profile-default", "profile-delete", "profile-proceed"]) $(id).disabled = true;
    let pinUnlockErr = null;
    try {
      const data = await apiJson(`/api/v1/profiles${path}`, { method: "POST", body, includeSetupToken, parentalTokenOverride, timeoutMs: 10000 });
      // A completed import retires a phone-local name even if its editor's
      // room has since changed. Keep the UI callback scoped to that room.
      if (body.import_legacy && data?.id) removeViewer(body.legacy_name || body.name);
      // The selection or legacy import can produce a device_list before
      // the HTTP ack. Never accept an older ack after switching away and back.
      const selected = path === "/select" && profiles.device === body.device_id
        && profiles.id === body.profile_id && data?.active_id === body.profile_id;
      const imported = body.import_legacy && profiles.id === data?.id;
      if (epoch === profiles.epoch || (profiles.epoch === epoch + 1 && (selected || imported))) {
        await done(data);
      } else {
        onStale?.();
      }
    } catch (err) {
      if (epoch === profiles.epoch) {
        if (path !== "/select" && allowPinUnlock && err?.status === 403 && err?.code === "PIN_REQUIRED") {
          pinUnlockErr = err;
        } else {
          await failed(err);
        }
      } else {
        onStale?.(err);
      }
    } finally {
      profiles.busy = false;
      for (const id of ["profile-save", "profile-default", "profile-delete", "profile-proceed"]) $(id).disabled = false;
      if (profiles.dirty) refreshProfiles({ force: true });
    }
    if (pinUnlockErr) {
      const unlocked = await requestParentalUnlock(pinUnlockErr, unlockSubtitle);
      if (unlocked && epoch === profiles.epoch) {
        return profileWrite(path, body, done, failed, {
          allowPinUnlock: false,
          unlockSubtitle,
          includeSetupToken,
          parentalTokenOverride: unlocked.scope === "household" ? null : unlocked.token,
          onStale,
        });
      }
      if (epoch === profiles.epoch) failed(pinUnlockErr);
      else onStale?.(pinUnlockErr);
    }
  }

  function promptSwitchPin(profile, { stopTv = false, stopPhoneGen = null, err = null, room } = {}) {
    const exitingRestricted = err?.pinTarget
      ? err.pinTarget === "household"
      : isActiveProfileRestricted() && Boolean(profiles.list?.parental_pin_configured) && !profile.pin_required;
    const heading = exitingRestricted ? "Enter Guardian PIN" : `Enter PIN for ${profile.name}`;
    const subtitle = exitingRestricted
      ? `Enter the Guardian PIN to switch to ${profile.name}.`
      : `Enter ${profile.name}’s PIN to switch viewers.`;
    const pinLength = err?.pinLength || (exitingRestricted ? profiles.list?.parental_pin_length : profile.pin_length) || null;
    openPinPrompt({
      heading,
      subtitle,
      pinLength,
      retryAfter: err?.code === "PIN_LOCKED" || err?.status === 429 || err?.status === 423 ? err.retryAfter : null,
      submitLabel: "Switch",
      onSubmit: (pin) => new Promise((resolve, reject) => {
        let settled = false;
        const done = (value) => { if (!settled) { settled = true; resolve(value); } };
        const fail = (error) => { if (!settled) { settled = true; reject(error); } };
        Promise.resolve(selectProfile(profile, {
          stopTv,
          stopPhoneGen,
          pin,
          room,
          onDone: done,
          onPinError: fail,
        })).then(() => {
          if (!settled) done();
        }, fail);
      }),
    });
  }

  /** `room` is the TV this switch was started for, or "" for this browser alone. */
  function selectProfile(profile, { stopTv = false, stopPhoneGen = null, pin = null, room = null, onDone = null, onPinError = null } = {}) {
    // With no TV online the switch is this browser's own, and there is no TV to stop.
    const onlineTv = () => (activeDevice()?.online ? activeDevice() : null);
    const device = onlineTv();
    room ??= device?.id || "";
    // A PIN or a confirmation given for one screen never switches another.
    const moved = () => {
      const now = onlineTv();
      if (room === (now?.id || "")) return null;
      return now ? `${now.name} is selected now. Choose again.`
        : `${devices.get(room)?.name || "That TV"} is asleep.`;
    };
    const msg = moved();
    if (msg) {
      if (onPinError) onPinError(Object.assign(new Error(msg), { detail: msg }));
      else toast(msg);
      return;
    }
    if (profiles.busy || profiles.failed) {
      if (onPinError) {
        const msg = profiles.failed
          ? "Couldn’t refresh profiles. Try again before switching."
          : "Another profile change is still in progress. Try again.";
        onPinError(Object.assign(new Error(msg), { detail: msg }));
      }
      return;
    }
    const id = profile.id;
    if (id === profiles.id) {
      $("audience-sheet").close();
      onDone?.();
      return;
    }
    // A catch can outlive the TV's audience. Switching back to that viewer
    // must keep the phone's lease so Send Back can finish the handoff.
    const phone = watch.session || watch.opening;
    // The start generation survives opening, first frame and session updates.
    // Consent follows that one play, never a replacement started while waiting.
    const interruptGen = phone && viewerIdFor(phone.audience) !== id ? watch.startGen : null;
    const ask = (tv) => {
      onDone?.();
      return confirmProfileChange(
        `Switch to ${profile.name}?`,
        `Playback will stop on ${[interruptGen !== null && hereNoun(hereScreen.form), tv && device?.name].filter(Boolean).join(" and ")}. Progress stays with the current viewer.`,
        "Stop and switch", () => selectProfile(profile, { stopTv: tv, stopPhoneGen: interruptGen, pin, room }),
      );
    };
    const tvPlaying = Boolean(device?.nowPlaying);
    if ((tvPlaying && !stopTv) || (interruptGen !== null && interruptGen !== stopPhoneGen)) return ask(stopTv || tvPlaying);
    if (!pin && profileRequiresPin(profile)) {
      onDone?.();
      return promptSwitchPin(profile, { stopTv, stopPhoneGen, room });
    }
    haptic();
    const payload = {
      ...(device ? { device_id: device.id, stop_playback: stopTv } : {}),
      profile_id: id,
      expected_profile_id: profiles.id,
      ...(pin ? { pin } : {}),
    };
    const startRev = device?.roomRev || 0;
    // A TV that slept and woke again meanwhile is back on its default, though it is the same
    // TV. A newer room alone doesn't say so: stopping playback and the switch itself also move
    // the revision. It has to show somebody else, too.
    const reset = (data) => {
      const now = device && onlineTv();
      if (!now) return null;
      const woke = (now.roomRev || 0) > (data?.room_rev ?? startRev) && viewerIdFor(now.audience) !== id;
      return woke || (data?.active_id && data.active_id !== id)
        ? `${now.name} went back to another viewer. Choose again.` : null;
    };
    return profileWrite("/select", payload, async (data) => {
      // A TV can wake or sleep meanwhile without the viewer changing. This answer is then
      // about another screen than the one in front of us.
      const stale = moved() || reset(data);
      if (stale) {
        onDone?.();
        toast(stale);
        refreshProfiles({ force: true });
        return;
      }
      if (!device && data?.active_id === id) keepSoloViewer(profile, data.viewer_token);
      if (!acceptProfiles(data, { alone: !device })) throw new Error("Invalid profile selection");
      $("audience-sheet").close();
      if (interruptGen !== null && watch.startGen === interruptGen && watch.session
          && viewerIdFor(watch.session.audience) !== id) await stopWatching();
      onDone?.();
    }, (err) => {
      if (err.status === 409 && err.body?.error === "playback_active" && !stopTv) {
        return ask(true);
      }
      if ((err.status === 403 && (err.code === "PIN_REQUIRED" || err.code === "PIN_INVALID"))
          || err.code === "PIN_LOCKED" || err.status === 429 || err.status === 423) {
        if (onPinError) return onPinError(err);
        return promptSwitchPin(profile, { stopTv, stopPhoneGen, err, room });
      }
      if (onPinError) return onPinError(err);
      if (err.body?.error === "stop_unconfirmed") return toast(`${device.name} hasn’t confirmed the stop. Try again.`);
      toast(err.body?.error === "profile_changed" ? "The viewer changed. Choose again."
        : device ? `Couldn’t switch on ${device.name}` : "Couldn’t switch viewers");
    }, {
      onStale: () => onDone?.(),
    });
  }

  const matchingHelp = {
    exact: "Wait for a single release with confirmed compatibility throughout.",
    balanced: "Prefer one release. Fill gaps with compatible copies of similar quality.",
    flexible: "Allow changes in quality and likely matches. Known conflicts still stay out.",
  };

  function setMatching(value) {
    const mode = Object.hasOwn(matchingHelp, value) ? value : "balanced";
    $("profile-matching").dataset.value = mode;
    for (const button of $("profile-matching").children) {
      const active = button.dataset.matching === mode;
      button.setAttribute("aria-checked", String(active));
      button.tabIndex = active ? 0 : -1;
    }
    setText($("profile-matching-help"), matchingHelp[mode]);
  }

  function previewProfile() {
    $("profile-preview").replaceChildren(profileAvatar({
      name: $("profile-name").value.trim() || "?",
      avatar: $("profile-avatar").value,
      color: $("profile-color").value,
    }));
  }

  function profileError(message = "") {
    $("profile-error").hidden = !message;
    setText($("profile-error"), message);
    if (message) $("profile-error").scrollIntoView?.({ block: "nearest" });
  }

  function normalizeSourcePolicy(sp) {
    return {
      allow_external_sources: sp?.allow_external_sources !== false,
      allow_catalog_search: sp?.allow_catalog_search !== false,
      allowed_local_libraries: Array.isArray(sp?.allowed_local_libraries) ? [...sp.allowed_local_libraries] : null,
      allowed_adapter_libraries: Array.isArray(sp?.allowed_adapter_libraries) ? [...sp.allowed_adapter_libraries] : null,
    };
  }

  function selectedLibraryPolicy() {
    const scope = $("profile-library-scope")?.value || "all";
    const allowExternal = Boolean($("profile-allow-external")?.checked);
    if (scope !== "selected") {
      return {
        allow_external_sources: allowExternal,
        allow_catalog_search: allowExternal,
        allowed_local_libraries: null,
        allowed_adapter_libraries: null,
      };
    }
    const local = [];
    const adapter = [];
    const list = $("profile-library-list");
    for (const label of list?.children || []) {
      const input = label.children?.[0];
      if (!input?.checked) continue;
      if (input.dataset?.libKind === "local") local.push(input.value);
      else if (input.dataset?.libKind === "adapter") adapter.push(input.value);
    }
    return {
      allow_external_sources: allowExternal,
      allow_catalog_search: allowExternal,
      allowed_local_libraries: local,
      allowed_adapter_libraries: adapter,
    };
  }

  function renderProfileLibraryList(selectedLocal = [], selectedAdapter = []) {
    const picker = $("profile-library-picker");
    const list = $("profile-library-list");
    const empty = $("profile-library-empty");
    const scope = $("profile-library-scope")?.value || "all";
    if (!picker || !list) return;
    picker.hidden = scope !== "selected";
    const items = [];
    const seenLocal = new Set();
    const seenAdapter = new Set();
    for (const lib of profiles.sources?.local_libraries || []) {
      if (!lib?.id) continue;
      seenLocal.add(lib.id);
      const disabled = lib.enabled === false;
      const baseMeta = lib.kind || "local";
      items.push({
        kind: "local",
        key: lib.id,
        label: lib.name || lib.id,
        meta: disabled ? `${baseMeta} · disabled` : baseMeta,
        disabled,
        checked: selectedLocal.includes(lib.id),
      });
    }
    for (const adapter of profiles.sources?.adapters || []) {
      if (!adapter?.id) continue;
      const subs = (Array.isArray(adapter.libraries) ? adapter.libraries : []).filter((sub) => sub?.key);
      if (subs.length) {
        seenAdapter.add(adapter.id);
        for (const sub of subs) {
          const composite = `${adapter.id}/${sub.key}`;
          seenAdapter.add(composite);
          items.push({
            kind: "adapter",
            key: composite,
            label: `${adapter.name || adapter.id} · ${sub.name || sub.key}`,
            meta: adapter.kind || "server",
            checked: selectedAdapter.includes(composite) || selectedAdapter.includes(adapter.id),
          });
        }
      } else {
        seenAdapter.add(adapter.id);
        items.push({
          kind: "adapter",
          key: adapter.id,
          label: adapter.name || adapter.id,
          meta: adapter.kind || "server",
          checked: selectedAdapter.includes(adapter.id),
        });
      }
    }
    for (const id of selectedLocal) {
      if (!seenLocal.has(id)) items.push({ kind: "local", key: id, label: id, meta: "local", checked: true });
    }
    for (const key of selectedAdapter) {
      if (!seenAdapter.has(key)) items.push({ kind: "adapter", key, label: key, meta: "server", checked: true });
    }
    list.replaceChildren(...items.map((item) => {
      const row = element("label", item.disabled ? "profile-library-item is-disabled" : "profile-library-item");
      const box = element("input");
      box.type = "checkbox";
      box.value = item.key;
      box.checked = Boolean(item.checked);
      box.dataset.libKind = item.kind;
      const text = element("span", "", item.label);
      const meta = element("span", "profile-library-meta", item.meta);
      row.append(box, text, meta);
      return row;
    }));
    if (empty) {
      empty.hidden = items.length > 0;
      if (!items.length) {
        setText(empty, profiles.sources
          ? "No household libraries configured yet."
          : profiles.sourcesPending
            ? "Loading libraries…"
            : "Library list unavailable.");
      }
    }
  }

  function loadProfileSources() {
    if (profiles.sourcesPending) return profiles.sourcesPending;
    profiles.sourcesPending = getJson("/api/v1/profiles/sources")
      .then((data) => {
        if (data && typeof data === "object") {
          profiles.sources = {
            local_libraries: Array.isArray(data.local_libraries) ? data.local_libraries : [],
            adapters: Array.isArray(data.adapters) ? data.adapters : [],
          };
          if ($("profile-editor")?.open && profiles.editing && profiles.editing.id !== "household") {
            const cur = selectedLibraryPolicy();
            renderProfileLibraryList(
              cur.allowed_local_libraries ?? profiles.editing.initialLocal ?? [],
              cur.allowed_adapter_libraries ?? profiles.editing.initialAdapter ?? [],
            );
          }
        }
      })
      .catch(() => { /* graceful fallback on older Brains */ })
      .finally(() => {
        profiles.sourcesPending = null;
        if (!profiles.sources && $("profile-editor")?.open && profiles.editing && profiles.editing.id !== "household") {
          const cur = selectedLibraryPolicy();
          renderProfileLibraryList(
            cur.allowed_local_libraries ?? profiles.editing.initialLocal ?? [],
            cur.allowed_adapter_libraries ?? profiles.editing.initialAdapter ?? [],
          );
        }
      });
    return profiles.sourcesPending;
  }

  function closeProfilePinFields() {
    profiles.pinMode = null;
    for (const id of ["profile-pin-current", "profile-pin-new", "profile-pin-confirm"]) {
      const el = $(id);
      if (el) el.value = "";
    }
    const err = $("profile-pin-error");
    if (err) {
      err.hidden = true;
      setText(err, "");
    }
    const fields = $("profile-pin-fields");
    if (fields) fields.hidden = true;
  }

  function renderProfilePinSection(profile) {
    const section = $("profile-pin-section");
    if (!section) return;
    const shared = profile?.id === "household";
    const isKids = !shared && Boolean($("profile-is-kids")?.checked);
    if (!profile || isKids) {
      section.hidden = true;
      closeProfilePinFields();
      return;
    }
    section.hidden = false;
    const configured = shared
      ? Boolean(profiles.list?.parental_pin_configured || profile.pin_required)
      : Boolean(profile.pin_required);
    const length = shared
      ? (profiles.list?.parental_pin_length || profile.pin_length || null)
      : (profile.pin_length || null);
    setText($("profile-pin-heading"), shared ? "Parental PIN (Guardian lock)" : "Profile PIN");
    setText($("profile-pin-help"), shared
      ? "Protects leaving kids profiles, editing profiles, TV defaults, and Brain settings."
      : "Optional 4–6 digit PIN required before switching into this profile.");
    setText($("profile-pin-status"), configured ? (length ? `${length}-digit PIN set` : "PIN set") : "No PIN set");
    setText($("profile-pin-toggle"), configured ? "Change PIN" : "Set PIN");
    $("profile-pin-remove").hidden = !configured;
  }

  function openProfilePinFields(mode) {
    const profile = profileById(profiles.editing?.id);
    if (!profile) return;
    const shared = profile.id === "household";
    const configured = shared
      ? Boolean(profiles.list?.parental_pin_configured || profile.pin_required)
      : Boolean(profile.pin_required);
    profiles.pinMode = mode;
    for (const id of ["profile-pin-current", "profile-pin-new", "profile-pin-confirm"]) {
      const el = $(id);
      if (el) el.value = "";
    }
    const err = $("profile-pin-error");
    if (err) {
      err.hidden = true;
      setText(err, "");
    }
    const removing = mode === "remove";
    $("profile-pin-current-wrap").hidden = !(configured && !parentalToken && !setupToken);
    $("profile-pin-new-wrap").hidden = removing;
    $("profile-pin-confirm-wrap").hidden = removing;
    setText($("profile-pin-save"), removing ? "Remove PIN" : "Save PIN");
    $("profile-pin-fields").hidden = false;
    const focusTarget = !$("profile-pin-current-wrap").hidden ? $("profile-pin-current") : removing ? $("profile-pin-save") : $("profile-pin-new");
    focusTarget?.focus?.();
  }

  async function submitProfilePin() {
    const profile = profileById(profiles.editing?.id);
    const mode = profiles.pinMode;
    if (!profile || !mode || profiles.busy) return;
    const shared = profile.id === "household";
    const errNode = $("profile-pin-error");
    const showErr = (msg) => {
      if (!errNode) return;
      errNode.hidden = !msg;
      setText(errNode, msg);
    };
    const removing = mode === "remove";
    const currentPin = String($("profile-pin-current")?.value || "").replace(/\D+/g, "");
    const newPin = String($("profile-pin-new")?.value || "").replace(/\D+/g, "");
    const confirmPin = String($("profile-pin-confirm")?.value || "").replace(/\D+/g, "");
    if (!$("profile-pin-current-wrap").hidden && !/^\d{4,6}$/.test(currentPin)) {
      showErr("Enter the current 4 to 6 digit PIN.");
      $("profile-pin-current")?.focus?.();
      return;
    }
    if (!removing) {
      if (!/^\d{4,6}$/.test(newPin)) {
        showErr("Choose a 4 to 6 digit PIN.");
        $("profile-pin-new")?.focus?.();
        return;
      }
      if (newPin !== confirmPin) {
        showErr("Those PINs don’t match.");
        $("profile-pin-confirm")?.focus?.();
        return;
      }
    }
    showErr("");
    const body = {
      profile_id: profile.id,
      ...(currentPin ? { current_pin: currentPin } : {}),
      new_pin: removing ? null : newPin,
    };
    await profileWrite("/pin", body, async () => {
      closeProfilePinFields();
      if (shared) setParentalToken(null);
      await refreshProfiles({ force: true });
      const fresh = profileById(profile.id);
      if (fresh && profiles.editing?.id === profile.id) renderProfilePinSection(fresh);
      toast(shared
        ? (removing ? "Guardian PIN removed" : "Guardian PIN saved")
        : (removing ? "Profile PIN removed" : "Profile PIN saved"));
    }, (err) => {
      if (err?.code === "PIN_LOCKED" || err?.status === 429 || err?.status === 423) {
        showErr(`Too many tries. Try again in ${formatPinCountdown(err.retryAfter ?? 60)}`);
      } else if (err?.code === "PIN_INVALID") {
        showErr(formatPinInvalidMessage(err.attemptsLeft));
      } else if (handleSetupAuthFailure(err)) {
        showErr("Setting the first Guardian PIN needs a setup token. Unlock Settings → Setup, then try again.");
      } else {
        showErr(cleanString(err?.detail) || "Couldn’t update the PIN. Try again.");
      }
    }, {
      includeSetupToken: Boolean(setupToken),
      unlockSubtitle: shared ? "Enter the current Guardian PIN to change it." : "Enter the Guardian PIN to manage profile PINs.",
    });
  }

  function profileChoices(shared = false) {
    const base = {
      avatar: $("profile-avatar").value,
      color: $("profile-color").value,
      source_matching: $("profile-matching").dataset.value,
      audio_mode: $("profile-audio-mode").value,
      audio_language: $("profile-audio-language").value || null,
      subtitle_language: $("profile-subtitle-language").value || null,
    };
    if (shared) return base;
    return {
      ...base,
      is_kids: Boolean($("profile-is-kids")?.checked),
      max_maturity: $("profile-max-maturity")?.value || null,
      unrated_policy: $("profile-unrated-policy")?.value || "allow",
      source_policy: selectedLibraryPolicy(),
    };
  }

  function openProfileEditor(profile, legacy = "") {
    if (profiles.busy || profile?.id === "guest") return;
    const shared = profile?.id === "household";
    setText($("profile-heading"), shared ? "Everyone" : profile ? "Edit profile" : legacy ? "Import viewer" : "Add profile");
    $("profile-identity").hidden = shared;
    $("profile-appearance").hidden = shared;
    $("profile-parental-section").hidden = shared;
    $("profile-name").value = profile?.name || legacy;
    $("profile-name").readOnly = shared;
    $("profile-avatar").value = profile?.avatar || "initials";
    $("profile-color").value = normalizeDye(profile?.color);
    $("profile-audio-mode").value = profile?.audio_mode || "sub";
    $("profile-audio-language").value = profile?.audio_language || "";
    $("profile-subtitle-language").value = profile?.subtitle_language || "";
    setMatching(profile?.source_matching);
    const sp = normalizeSourcePolicy(profile?.source_policy);
    const scopedLibs = sp.allowed_local_libraries !== null || sp.allowed_adapter_libraries !== null;
    if (!shared) {
      $("profile-is-kids").checked = Boolean(profile?.is_kids);
      $("profile-max-maturity").value = profile?.max_maturity || "";
      $("profile-unrated-policy").value = profile?.unrated_policy || "allow";
      $("profile-allow-external").checked = sp.allow_external_sources && sp.allow_catalog_search;
      $("profile-library-scope").value = scopedLibs ? "selected" : "all";
      loadProfileSources();
      renderProfileLibraryList(sp.allowed_local_libraries || [], sp.allowed_adapter_libraries || []);
    }
    closeProfilePinFields();
    renderProfilePinSection(profile);
    profiles.editing = {
      id: profile?.id,
      legacy,
      shared,
      name: profile?.name,
      initialLocal: sp.allowed_local_libraries || [],
      initialAdapter: sp.allowed_adapter_libraries || [],
      choices: profileChoices(shared),
    };
    previewProfile();
    const device = activeDevice();
    $("profile-default").hidden = !device?.online || !profile || profiles.list.default_id === profile.id;
    if (device) setText($("profile-default"), `Make default on ${device.name}`);
    $("profile-delete").hidden = !profile || shared;
    setText($("profile-save"), profile ? "Save changes" : legacy ? "Import profile" : "Create profile");
    profileError();
    openSheet($("profile-editor"));
    $("profile-form").scrollTop = 0;
    if (!shared && !legacy) $("profile-name").focus();
  }

  function submitProfile() {
    const edit = profiles.editing;
    if (!edit || profiles.busy) return;
    const name = $("profile-name").value.trim().replace(/\s+/g, " ");
    if (edit.legacy && watch.session && viewerIdFor(watch.session.audience) === `viewer:${edit.legacy.toLowerCase()}`) {
      return profileError("Stop playback before importing this viewer.");
    }
    if (!name || name.length > 32) {
      profileError("Choose a name up to 32 characters.");
      $("profile-name").focus();
      return;
    }
    profileError();
    // Only submit changes made in this editor. An explicit null resets a
    // language, and another phone may have changed the policy mid-edit.
    const choices = profileChoices(edit.shared);
    const current = profileById(edit.id);
    if (edit.id) {
      if (!current) return profileError("This profile is no longer available.");
      for (const key of Object.keys(choices)) {
        if (JSON.stringify(choices[key]) === JSON.stringify(edit.choices[key])) delete choices[key];
      }
    } else if (!edit.shared) {
      const hasParentalCustomization = Boolean(
        choices.is_kids
        || choices.max_maturity
        || choices.unrated_policy !== "allow"
        || !isSourcePolicyUnrestricted(choices.source_policy),
      );
      if (!hasParentalCustomization) {
        delete choices.is_kids;
        delete choices.max_maturity;
        delete choices.unrated_policy;
        delete choices.source_policy;
      }
    }
    return profileWrite("", {
      ...(edit.id ? { id: edit.id } : {}),
      ...(edit.legacy ? { import_legacy: true } : {}),
      ...(edit.legacy && edit.legacy !== name ? { legacy_name: edit.legacy } : {}),
      name: edit.id && name === edit.name ? current.name : name,
      ...choices,
    }, async (profile) => {
      if (!profile?.id) throw new Error("No profile");
      if (profiles.editing === edit) $("profile-editor").close();
      // Creating or importing a viewer never switches the TV implicitly.
      await refreshProfiles();
      if (profiles.id === profile.id) {
        loadPlaybackPrefs();
        if (app.dataset.mode === "browse") loadContinue();
      }
    }, (err) => {
      if (profiles.editing !== edit) return;
      if (err.status === 403 && err.code === "PIN_REQUIRED") return profileError("Enter the Guardian PIN to save profile changes.");
      if (err.body?.error === "name_in_use") return profileError("That name is already in use. Choose a different name.");
      if (err.body?.error === "stop playback before importing this viewer") return profileError("Stop playback before importing this viewer.");
      if (!edit.id && profiles.list?.profiles.length >= 18) return profileError("This household already has 16 named profiles.");
      profileError(err.status === 409 ? "That profile changed or the name is already taken. Check the list and try again." : "Couldn’t save this profile. Check the name and try again.");
    });
  }

  function deleteProfile() {
    const profile = profileById(profiles.editing?.id);
    if (!profile || ["household", "guest"].includes(profile.id)) return;
    if (watch.session && viewerIdFor(watch.session.audience) === profile.id) {
      return profileError("Stop playback on this phone before deleting this profile.");
    }
    confirmProfileChange(`Delete ${profile.name}?`,
      "This removes their history, progress, Saved titles, Radar, preferences and remembered prints from this household. Media files stay untouched.",
      "Delete profile", () => profileWrite("/delete", { profile_id: profile.id, confirm: true }, (data) => {
        $("profile-editor").close();
        if (!acceptProfiles(data)) refreshProfiles();
      }, (err) => profileError(err.status === 409 ? "Stop playback and switch away from this profile before deleting it."
        : err.status === 403 && err.code === "PIN_REQUIRED" ? "Enter the Guardian PIN to delete this profile."
          : "Couldn’t delete this profile.")));
  }

  function makeProfileDefault() {
    const id = profiles.editing?.id;
    if (!profiles.device || !activeDevice()?.online || !id || id === "guest") return;
    return profileWrite("/default", { device_id: profiles.device, profile_id: id }, (data) => {
      if (!acceptProfiles(data)) refreshProfiles();
      $("profile-default").hidden = true;
      toast(`${profileById(id)?.name || "Profile"} is now the default on ${activeDevice()?.name || "this TV"}`);
    }, (err) => profileError(err.status === 403 && err.code === "PIN_REQUIRED"
      ? "Enter the Guardian PIN to change the TV default."
      : "Couldn’t change the TV default."), { unlockSubtitle: "Enter the Guardian PIN to change this TV’s default viewer." });
  }

  /* Tonight's audience on older Brains. Local names are only imported on request. */

  function readViewers() {
    try {
      const list = JSON.parse(readPreference("velvet.viewers") || "[]");
      if (!Array.isArray(list)) return [];
      return list
        .filter((n) => typeof n === "string" && n.trim())
        .map((n) => n.trim().slice(0, 32))
        .slice(0, MAX_VIEWERS);
    } catch {
      return [];
    }
  }

  function rememberViewer(raw) {
    const name = String(raw || "").trim().replace(/\s+/g, " ").slice(0, 32);
    if (!name) return null;
    const list = readViewers().filter((n) => n.toLowerCase() !== name.toLowerCase());
    list.unshift(name);
    writePreference("velvet.viewers", JSON.stringify(list.slice(0, MAX_VIEWERS)));
    renderPreferences();
    return name;
  }

  function removeViewer(raw) {
    const name = String(raw || "").trim();
    if (!name) return;
    const list = readViewers().filter((n) => n.toLowerCase() !== name.toLowerCase());
    writePreference("velvet.viewers", JSON.stringify(list));
    audienceRendered = "";
    if ($("audience-sheet").open) renderAudienceSheet();
    renderPreferences();
  }

  function renderRoomBar() {
    const bar = $("room-bar");
    const device = activeDevice();
    // Browse follows the selected room, even while Watch Here keeps the
    // original session's viewer on the playback screen.
    const session = app.dataset.mode === "browse" ? null : watch.session;
    bar.hidden = !device && !session && !profiles.list && !profiles.missed;
    if (bar.hidden) return;
    // Watching here, the bar names what this phone saves under: the audience it inherited,
    // which it keeps when the TV sleeps (and decays), so it always agrees with the truth line.
    const audience = normalizeAudience(session ? session.audience ?? watch.audience : currentAudience());
    const label = audienceLabel(audience);
    const room = currentRoom()?.name || session?.from_name || hereTitle();
    setText($("room-bar-room"), room);
    setText($("room-bar-audience"), label);
    if (bar.dataset.audience !== audience.kind) bar.dataset.audience = audience.kind;
    setAttr(bar, "aria-label", profiles.list ? `Profiles on ${room}: ${label}` : `Tonight’s audience on ${room}: ${label}`);
    if ($("audience-sheet").open) renderAudienceSheet();
  }

  function renderAudienceSheet() {
    const device = activeDevice();
    const room = currentRoom();
    const current = normalizeAudience(currentAudience());
    setText($("audience-room"), profiles.list && room && profiles.id.startsWith("viewer:")
      ? `${room.name} · ${current.name}` : room?.name || hereTitle());
    setText($("audience-heading"), profiles.list ? "Who’s watching?" : "Tonight’s audience");
    $("profile-add").hidden = !profiles.list;
    $("audience-add").hidden = Boolean(profiles.list) || profiles.missed;
    $("profile-retry").hidden = !profiles.failed;
    if (profiles.list) return renderProfileList(device);
    if (profiles.failed) {
      $("audience-list").replaceChildren();
      audienceRendered = "";
      setText($("audience-note"), "Couldn’t load profiles.");
      return;
    }
    if (!device && profiles.missed) {
      $("audience-list").replaceChildren();
      audienceRendered = "";
      setText($("audience-note"), "Loading profiles…");
      return;
    }
    setText($("audience-note"), device ? `${device.name} goes back to Everyone at 4 AM or when it sleeps.` : "");
    const list = $("audience-list");
    const viewers = readViewers();
    // Device lists arrive every few seconds; rebuilding the radios each time would drop focus.
    const key = audienceRenderKey(device, viewers, current);
    if (key === audienceRendered) return;
    audienceRendered = key;
    const hadFocus = Boolean(document.activeElement) && list.contains?.(document.activeElement) === true;
    list.replaceChildren(...audienceOptions(viewers, current).map((option) => {
      const selected = sameAudience(option, current);
      const button = element("button", "audience-option");
      button.type = "button";
      button.setAttribute("role", "radio");
      button.setAttribute("aria-checked", String(selected));
      button.tabIndex = selected ? 0 : -1;
      const copy = element("span", "audience-option-copy");
      copy.append(element("span", "audience-option-title", audienceLabel(option)));
      const detail = audienceDetail(option);
      if (detail) copy.append(element("span", "audience-option-detail", detail));
      button.append(copy, svgIcon("i-check", "audience-check"));
      button.addEventListener("click", () => chooseAudience(option));
      return button;
    }));
    if (hadFocus) list.querySelector?.('[aria-checked="true"]')?.focus?.();
  }

  function openAudienceSheet() {
    if (!activeDevice() && !profiles.list && !profiles.missed) return;
    if (profiles.supported !== false) refreshProfiles();
    renderAudienceSheet();
    openSheet($("audience-sheet"));
  }

  async function chooseAudience(option) {
    const device = activeDevice();
    if (profiles.pending) await profiles.pending;
    if (activeDevice()?.id !== device?.id || profiles.list || profiles.failed) return;
    if (!device?.online) {
      toast(device ? `${device.name} is asleep` : "No TV connected");
      return;
    }
    const audience = normalizeAudience(option);
    const previous = device.audience;
    device.audience = audience;
    haptic();
    renderRoomBar();
    renderAudienceSheet();
    try {
      const reply = await apiJson(`/api/v1/devices/${encodeURIComponent(device.id)}/audience`, {
        method: "POST",
        body: { audience },
        includeSetupToken: false,
        timeoutMs: 8000,
      });
      device.audience = normalizeAudience(reply?.audience ?? audience);
      $("audience-sheet").close?.();
      if (audience.kind === "guest") toast(`Guest night on ${device.name}`);
    } catch {
      device.audience = previous;
      toast(`Couldn’t reach ${device.name}`);
    }
    syncViewer();
    renderRoomBar();
  }

  /* Wiring. */

  $("room-bar").addEventListener("click", () => {
    haptic();
    openAudienceSheet();
  });
  $("pref-open-profiles").addEventListener("click", openAudienceSheet);
  $("profile-retry").addEventListener("click", refreshProfiles);
  $("profile-add").addEventListener("click", () => openProfileEditor(null));
  $("profile-delete").addEventListener("click", deleteProfile);
  $("profile-default").addEventListener("click", makeProfileDefault);
  $("profile-proceed").addEventListener("click", () => {
    const action = profiles.confirm;
    profiles.confirm = null;
    $("profile-confirm").close();
    action?.();
  });
  $("profile-confirm").addEventListener("close", () => {
    if (!$("profile-confirm").open) profiles.confirm = null;
  });
  $("profile-editor").addEventListener("close", () => {
    if (!$("profile-editor").open) {
      profiles.editing = null;
      closeProfilePinFields();
    }
  });
  $("profile-form").addEventListener("submit", (event) => {
    event.preventDefault();
    submitProfile();
  });
  $("profile-is-kids")?.addEventListener("change", () => {
    if ($("profile-is-kids").checked
        && $("profile-max-maturity").value === ""
        && $("profile-unrated-policy").value === "allow") {
      $("profile-max-maturity").value = "pg";
      $("profile-unrated-policy").value = "allow_in_allowed_libraries";
    }
    const existing = profileById(profiles.editing?.id);
    if (existing) renderProfilePinSection(existing);
  });
  $("profile-library-scope")?.addEventListener("change", () => {
    const cur = selectedLibraryPolicy();
    renderProfileLibraryList(
      cur.allowed_local_libraries ?? profiles.editing?.initialLocal ?? [],
      cur.allowed_adapter_libraries ?? profiles.editing?.initialAdapter ?? [],
    );
  });
  $("profile-pin-toggle")?.addEventListener("click", () => openProfilePinFields("set"));
  $("profile-pin-remove")?.addEventListener("click", () => openProfilePinFields("remove"));
  $("profile-pin-cancel")?.addEventListener("click", closeProfilePinFields);
  $("profile-pin-save")?.addEventListener("click", submitProfilePin);
  $("parental-lock-btn")?.addEventListener("click", lockParentalControls);
  $("setup-parental-lock")?.addEventListener("click", lockParentalControls);
  $("pin-form")?.addEventListener("submit", (event) => {
    event.preventDefault();
    submitPinPrompt();
  });
  $("pin-sheet")?.addEventListener("close", () => {
    if (!$("pin-sheet").open) {
      const prev = pinPrompt;
      clearPinTimer();
      pinPrompt = null;
      if ($("pin-input")) $("pin-input").value = "";
      if (prev && !prev.resolved) prev.onCancel?.();
    }
  });
  $("pin-keypad")?.addEventListener("click", (event) => {
    if (pinPrompt?.timer || pinPrompt?.busy) return;
    const btn = event.target?.closest?.("button") || event.target;
    const input = $("pin-input");
    if (!btn || !input) return;
    if (btn.dataset?.pinDigit != null) {
      if (input.value.length < 6) input.value += btn.dataset.pinDigit;
      haptic();
    } else if (btn.dataset?.pinAction === "clear") {
      input.value = "";
      haptic();
    } else if (btn.dataset?.pinAction === "backspace") {
      input.value = input.value.slice(0, -1);
      haptic();
    }
  });
  renderParentalLockControls();
  $("profile-color").replaceChildren(...Object.entries(SWATCH_BOOK).map(([id, swatch]) => {
    const option = element("option", "", swatch.label.split(" ").at(-1));
    option.title = swatch.label;
    option.value = id;
    return option;
  }));
  $("profile-name").addEventListener("input", previewProfile);
  $("profile-avatar").addEventListener("change", previewProfile);
  $("profile-color").addEventListener("change", previewProfile);
  radioKeys($("profile-matching"));
  for (const btn of $("profile-matching").children) {
    btn.addEventListener("click", () => setMatching(btn.dataset.matching));
  }
  // Arrows only move focus here: choosing an audience changes the TV, so it takes Enter, Space or a tap.
  radioKeys($("audience-list"), { select: false });
  $("audience-add").addEventListener("submit", async (event) => {
    event.preventDefault?.();
    if (profiles.pending) await profiles.pending;
    if (profiles.list || profiles.failed) return;
    const input = $("audience-name");
    const name = rememberViewer(input.value);
    if (!name) return;
    input.value = "";
    chooseAudience({ kind: "viewer", name });
  });

  $("catch-here").addEventListener("click", () => catchHere());
  $("watch-ready-commit").addEventListener("click", () => {
    herePreview = false;
    catchHere();
    if (!watchActive()) {
      renderNowPlaying();
      $("mode-remote").focus?.();
    }
  });
  $("watch-ready-cancel").addEventListener("click", () => {
    haptic();
    herePreview = false;
    renderNowPlaying();
    $("mode-remote").focus?.();
  });
  const togglePlay = () => {
    if (!watch.session || watch.lane?.kind === "handoff") return;
    haptic();
    if (watchVideo.paused === false) pauseVideo();
    else {
      if (watch.hold === "Tap play to start") setHold("");
      playHere();
    }
  };
  $("watch-play").addEventListener("click", togglePlay);
  $("watch-disc").addEventListener("click", togglePlay);
  // A tap on the picture itself plays or pauses, upright or turned; its buttons keep their own
  // jobs. In full screen the tap shows or hides the controls instead.
  $("watch-stage").addEventListener("click", (event) => {
    const target = event?.target;
    if (target?.closest?.("button") || target?.closest?.("input, dialog")) return;
    if (stageFullscreen()) {
      toggleHud();
      return;
    }
    togglePlay();
  });
  // The pickers sit inside the stage: their taps are theirs, never a play or pause underneath.
  for (const id of ["watch-audio-sheet", "watch-subs-sheet"]) {
    const sheet = $(id);
    sheet.addEventListener("click", (event) => event?.stopPropagation?.());
    sheet.addEventListener("close", () => scheduleHudHide());
  }
  // Any touch on the full-screen controls keeps them up a little longer.
  const pokeHud = (action) => (event) => {
    event?.stopPropagation?.();
    action();
    if (stageFullscreen() && !watchSheetOpen()) scheduleHudHide();
  };
  $("watch-fs-exit").addEventListener("click", pokeHud(() => { haptic(); exitFullscreen(); }));
  $("watch-fs-play").addEventListener("click", pokeHud(togglePlay));
  $("watch-fs-back").addEventListener("click", pokeHud(() => { haptic(); seekBy(-currentSeekStepSecs()); }));
  $("watch-fs-forward").addEventListener("click", pokeHud(() => { haptic(); seekBy(currentSeekStepSecs()); }));
  $("watch-fs-subs").addEventListener("click", (event) => { event?.stopPropagation?.(); openSubsSheet(); });
  $("watch-fs-audio").addEventListener("click", (event) => { event?.stopPropagation?.(); openAudioSheet(); });
  $("watch-stage")?.addEventListener("pointermove", (event) => {
    if (event?.pointerType === "touch" || !stageFullscreen()) return;
    const now = Date.now();
    if (now - watch.lastPointerHudAt < 250) return;
    watch.lastPointerHudAt = now;
    showHud();
  });
  $("watch-skip-pill")?.addEventListener("click", (event) => {
    event?.stopPropagation?.();
    const seg = activeSkipSegment(titleTime());
    if (!seg) return;
    haptic();
    watch.skippedSegs.add(`${seg.kind}:${seg.start}`);
    seekTitle(seg.end);
    showWatchSeekToast(seg.kind === "recap" ? "Skipped recap" : "Skipped intro");
    updateSkipPill(seg.end);
  });
  $("watch-retry-btn")?.addEventListener("click", (event) => {
    event?.stopPropagation?.();
    haptic();
    retryWatch();
  });
  $("watch-sub-offset-minus")?.addEventListener("click", (e) => { e?.stopPropagation?.(); haptic(); setSubtitleOffset((watch.subOffset || 0) - 0.5); });
  $("watch-sub-offset-plus")?.addEventListener("click", (e) => { e?.stopPropagation?.(); haptic(); setSubtitleOffset((watch.subOffset || 0) + 0.5); });
  $("watch-sub-offset-reset")?.addEventListener("click", (e) => { e?.stopPropagation?.(); haptic(); setSubtitleOffset(0); });
  $("watch-night").addEventListener("click", (event) => { event?.stopPropagation?.(); toggleNightMix(); });
  $("watch-night-inline").addEventListener("click", (event) => { event?.stopPropagation?.(); toggleNightMix(); });
  (() => {
    const pills = $("watch-sleep-pills");
    for (const pill of pills?.children || []) {
      pill.addEventListener("click", () => {
        const raw = pill.dataset?.sleep;
        setSleep(raw === "off" || raw === "episode" ? raw : Number(raw));
      });
    }
    radioKeys(pills);
  })();
  // Arrows move focus through audio and subtitle track lists; Enter/Space commits (WCAG 2.1.1).
  radioKeys($("watch-subs-list"), { select: false });
  radioKeys($("watch-audio-tracks"), { select: false });
  for (const id of ["watch-sub-size-pills", "watch-sub-style-pills", "watch-sub-pos-pills"]) radioKeys($(id));
  // Keep fullscreen HUD pinned while keyboard focus stays inside the overlay.
  const fsOverlay = $("watch-fs-overlay");
  fsOverlay?.addEventListener("focusin", () => {
    if (stageFullscreen()) clearTimeout(watch.hudTimer);
  });
  fsOverlay?.addEventListener("focusout", () => {
    if (stageFullscreen()) setTimeout(() => scheduleHudHide(), 0);
  });
  const fsScrub = $("watch-fs-scrub");
  attachScrubDetents(fsScrub);
  const cancelFsScrub = () => {
    if (!watch.fsScrubbing) return;
    watch.fsScrubbing = false;
    renderWatchTimes();
    scheduleHudHide();
  };
  fsScrub.addEventListener("input", () => {
    watch.fsScrubbing = true;
    clearTimeout(watch.hudTimer);
    renderWatchTimes();
  });
  fsScrub.addEventListener("change", () => {
    watch.fsScrubbing = false;
    haptic();
    seekTitle(Number(fsScrub.value) || 0);
    scheduleHudHide();
  });
  fsScrub.addEventListener("pointercancel", cancelFsScrub);
  fsScrub.addEventListener("blur", cancelFsScrub);
  $("watch-fullscreen").addEventListener("click", () => toggleFullscreen());
  for (const type of ["fullscreenchange", "webkitfullscreenchange"]) document.addEventListener(type, onFullscreenChange);
  // iPhone Safari's native video player announces itself on the <video>, not the document.
  for (const type of ["webkitbeginfullscreen", "webkitendfullscreen"]) watchVideo.addEventListener(type, onFullscreenChange);
  $("watch-back").addEventListener("click", () => { haptic(); const s = currentSeekStepSecs(); seekBy(-s); showWatchSeekToast(`−${s}s`); });
  $("watch-forward").addEventListener("click", () => { haptic(); const s = currentSeekStepSecs(); seekBy(s); showWatchSeekToast(`+${s}s`); });
  $("watch-subs-search")?.addEventListener("click", () => { haptic(); searchOnlineSubtitles(); });
  $("watch-stop").addEventListener("click", () => { haptic(); stopWatching(); });
  $("watch-sleep").addEventListener("click", cycleSleep);
  $("watch-subs").addEventListener("click", openSubsSheet);
  $("watch-audio").addEventListener("click", openAudioSheet);
  $("watch-rotate").addEventListener("click", () => setRotation(rotateNext(watch.rotate)));
  $("watch-upright").addEventListener("click", () => setRotation(0));
  $("watch-resume").addEventListener("click", resumeFromTimer);
  $("watch-send").addEventListener("click", sendBack);
  $("watch-open").addEventListener("click", openElsewhere);
  $("watch-open-more").addEventListener("click", openPlayerSheet);
  const watchScrub = $("watch-scrub");
  attachScrubDetents(watchScrub);
  const cancelWatchScrub = () => {
    if (!watch.scrubbing) return;
    watch.scrubbing = false;
    renderWatchTimes();
  };
  watchScrub.addEventListener("input", () => {
    watch.scrubbing = true;
    renderWatchTimes();
  });
  watchScrub.addEventListener("change", () => {
    watch.scrubbing = false;
    haptic();
    seekTitle(Number(watchScrub.value) || 0);
  });
  watchScrub.addEventListener("pointercancel", cancelWatchScrub);
  watchScrub.addEventListener("blur", cancelWatchScrub);

  watchVideo.addEventListener("loadedmetadata", () => {
    applySubs();
    if (!watchMedia || watchMedia.resuming) return;
    watchMedia.metadata = true;
    applyPendingSeek();
    if (watchMedia.autoplayPending && watch.lane?.kind !== "mse") tryPlay();
  });
  watchVideo.textTracks?.addEventListener?.("addtrack", () => applySubs());
  watchVideo.addEventListener("seeking", () => {
    if (watchMedia) watchMedia.sample = null;
    if (!watchMedia?.metadata || watchMedia.resuming || watchMedia.failed) return;
    const time = watchVideo.currentTime;
    if (watchMedia.internalSeek !== null && Math.abs(time - watchMedia.internalSeek) < 0.05) return;
    if (watch.pendingSeek === null) seekTitle(time + watchOffset());
  });
  watchVideo.addEventListener("seeked", () => {
    if (!watchMedia) return;
    watchMedia.internalSeek = null;
    watchMedia.sample = null;
    applyPendingSeek();
    sampleWatchTime(watchMedia);
    pokeSubtitles({ sought: true });
    renderSubtitleOverlay();
    updateSkipPill(titleTime());
    awaitWatchFrame();
  });
  watchVideo.addEventListener("progress", () => applyPendingSeek());
  watchVideo.addEventListener("canplay", () => {
    applyPendingSeek();
    awaitWatchFrame();
  });
  watchVideo.addEventListener("timeupdate", () => {
    watch.feeder?.poke();
    applyPendingSeek();
    pokeSubtitles();
    renderSubtitleOverlay();
    updateSkipPill(titleTime());
    watchProgress();
    awaitWatchFrame();
    renderWatchTimes();
  });
  watchVideo.addEventListener("play", () => {
    if (!watchMedia?.resuming && !watchVideo.paused) setPlayIntent(true);
  });
  watchVideo.addEventListener("waiting", () => {
    if (watchMedia) watchMedia.sample = null;
    clearTimeout(watch.holdTimer);
    watch.holdTimer = setTimeout(() => {
      if (watch.session && !watch.hold) {
        watch.buffering = true;
        if ($("watch")?.dataset) $("watch").dataset.buffering = "true";
        setHold("Loading…");
      }
    }, 450);
  });
  watchVideo.addEventListener("playing", () => {
    if (!watchMedia || watchMedia.resuming || watchMedia.failed) return;
    if (!watchVideo.paused) watch.timerStopped = false;
    watchMedia.playing = true;
    setPlayIntent(true);
    watch.pausedAt = 0;
    applyPendingSeek();
    sampleWatchTime(watchMedia);
    clearTimeout(watch.holdTimer);
    watch.buffering = false;
    if ($("watch-retry-btn")) $("watch-retry-btn").hidden = true;
    if (watch.hold === "Loading…" || watch.hold === "Getting it ready…" || watch.hold === "Tap play to start" || watch.hold.startsWith("Playing on ")) setHold("");
    if (watch.session) setMediaSession(watch.session);
    setMediaSessionPlaybackState("playing");
    recordWatchDiag("playing");
    acquireWakeLock();
    renderWatch();
    awaitWatchFrame();
    scheduleHudHide();
  });
  watchVideo.addEventListener("pause", () => {
    if (watchMedia) watchMedia.sample = null;
    if (watchVideo.paused) setPlayIntent(false);
    watch.pausedAt = Date.now();
    setMediaSessionPlaybackState("paused");
    releaseWakeLock();
    if (watch.skipPauseReport) watch.skipPauseReport = false;
    else reportProgress();
    // Paused in full screen, the controls come up and stay.
    if (stageFullscreen()) showHud({ pin: true });
    renderWatch();
  });
  watchVideo.addEventListener("ended", () => {
    setPlayIntent(false);
    if (watch.sleep.step === "episode") {
      checkSleep(true);
      return;
    }
    releaseWakeLock();
    const session = watch.session;
    const epoch = profiles.epoch;
    const generation = watch.startGen;
    const report = reportProgress();
    const canAdvance = () => session && watch.session === session && watch.claimed && watchVideo.ended
      && profiles.epoch === epoch && viewerIdFor(session.audience) === profiles.id
      && watch.startGen === generation && !watch.sending && !watch.timerStopped && sessionPrefs().auto_play_next;
    if (canAdvance()) {
      report.then(() => canAdvance() && nextWatchEpisode(session)).then((target) => {
        if (target && canAdvance()) return watchHereTitle(target, { continuation: session });
      }).catch(() => {}); // A missing episode list leaves the finished player in place.
    }
    renderWatch();
  });
  watchVideo.addEventListener("error", () => {
    recoverWatch(watchMedia);
  });

  /* ---------- Logo tap & Pull-to-refresh ---------- */

  function triggerPageRefresh() {
    haptic(10);
    if (typeof location?.reload === "function") location.reload();
  }

  $("wordmark-refresh")?.addEventListener("click", () => {
    triggerPageRefresh();
  });

  (() => {
    const indicator = $("ptr-indicator");
    const label = $("ptr-label");
    if (!indicator || typeof document.addEventListener !== "function") return;
    const THRESHOLD = 64;
    const MAX_PULL = 96;
    let startX = 0;
    let startY = 0;
    let pulling = false;
    let tracking = false;
    let pullPx = 0;
    let crossed = false;

    const reset = () => {
      tracking = false;
      pulling = false;
      pullPx = 0;
      crossed = false;
      indicator.dataset.state = "idle";
      indicator.style?.setProperty?.("--ptr-h", "0px");
      indicator.style?.setProperty?.("--ptr-o", "0");
      indicator.style?.setProperty?.("--ptr-rot", "0deg");
    };

    const blockedStart = (target) => {
      if (watchActive() || app.dataset?.here === "true") return true;
      if (document.querySelector?.("dialog[open]")?.open) return true;
      if ((window.scrollY || 0) > 0) return true;
      if (target?.closest?.("#velvet-pad, #dpad, input[type='range'], .chips, .rail-track, .devices")) return true;
      return false;
    };

    document.addEventListener("touchstart", (event) => {
      if (!event.touches || event.touches.length !== 1) return reset();
      if (blockedStart(event.target)) return;
      tracking = true;
      pulling = false;
      crossed = false;
      pullPx = 0;
      startX = event.touches[0].clientX;
      startY = event.touches[0].clientY;
    }, { passive: true });

    document.addEventListener("touchmove", (event) => {
      if (!tracking || !event.touches || event.touches.length !== 1) return;
      if ((window.scrollY || 0) > 0) return reset();
      const dx = event.touches[0].clientX - startX;
      const dy = event.touches[0].clientY - startY;
      if (!pulling) {
        if (dy < 10) return;
        if (Math.abs(dx) * 1.4 > dy) return reset();
        pulling = true;
      }
      if (dy <= 0) return reset();
      if (event.cancelable) event.preventDefault();
      pullPx = Math.min(MAX_PULL, dy * 0.48);
      const ready = pullPx >= THRESHOLD;
      if (ready && !crossed) {
        crossed = true;
        haptic(8);
      } else if (!ready && crossed) {
        crossed = false;
      }
      indicator.dataset.state = ready ? "ready" : "pulling";
      indicator.style?.setProperty?.("--ptr-h", `${Math.round(pullPx)}px`);
      indicator.style?.setProperty?.("--ptr-o", String(Math.min(1, pullPx / 40).toFixed(2)));
      indicator.style?.setProperty?.("--ptr-rot", `${Math.round((pullPx / THRESHOLD) * 240)}deg`);
      setText(label, ready ? "Release to refresh" : "Pull to refresh");
    }, { passive: false });

    const finish = () => {
      if (!pulling) {
        tracking = false;
        return;
      }
      if (pullPx >= THRESHOLD) {
        tracking = false;
        pulling = false;
        indicator.dataset.state = "refreshing";
        indicator.style?.setProperty?.("--ptr-h", "44px");
        indicator.style?.setProperty?.("--ptr-o", "1");
        setText(label, "Refreshing…");
        triggerPageRefresh();
        return;
      }
      reset();
    };
    document.addEventListener("touchend", finish, { passive: true });
    document.addEventListener("touchcancel", reset, { passive: true });
  })();

  /* ---------- Start ---------- */

  if (typeof globalThis !== "undefined" && globalThis.__VELVET_TEST_HOOK__) {
    globalThis.__VELVET_TEST_HOOK__({
      parseLocationIntent,
      getJson,
      safeExternalUrl,
      brainUpdateNotice,
      clock,
      exchangePairCode,
      connect,
      looksLikeThrowInput,
      throwView,
      titleFromItem, titleScore, mergeTitle, codedPlaybackMessage,
      playFields,
      formatEpisodeTag,
      shelfGroupsFor,
      seasonPillsFromSeries,
      seasonPillsFromWork,
      episodeFromUnit,
      streamResolveBody,
      printBadges,
      normalizeAddonUrl,
      addonSampleLine,
      needsProviderPack,
      readinessSteps,
      applyLocationIntent,
      openSearch,
      setMode,
      runSearch,
      get searchValue() { return searchInput.value; },
      normalizeAudience,
      audienceLabel,
      viewerIdFor,
      audienceOptions,
      audienceDetail,
      kindFor,
      catchRowFor,
      sendBackStart,
      rotateNext,
      rotateLabel,
      sleepNext,
      sleepChipValue,
      sleepDue,
      progressBody,
      screenCaps,
      watchLaneFor,
      handoffHoldText,
      parseMediaPlaylist,
      segmentIndexAt,
      playerIdFor,
      playerHref,
      platformOf,
      formFactorOf,
      hereNoun,
      playersFor,
      openLabel,
      nightMixNote,
      needsResume,
      audienceRenderKey,
      createFeeder,
      createStreamFeeder,
      switchAudio,
      fireSleep,
      get watchState() { return watch; },
      get watchDiag() { return watchDiag; },
      watchHereTitle,
      refreshSessionInfo,
      parseWebVtt,
      parseVttTimestamp,
      cuesToWebVtt,
      makeVttCue,
      subtitleSearchRequestFor,
      searchOnlineSubtitles,
      pokeSubtitles,
      renderWatchTimes,
      setMediaSession,
      setMediaSessionPlaybackState,
      clearMediaSession,
      get searchView() { return { query: searchView.query, ids: searchView.items.map((i) => i.id), hops: searchView.hops.map((h) => h.name) }; },
      mergeSearchResults,
      connectionChips,
      entityHops,
      endsBeforeBudget,
      tonightFeedFor,
      tonightReason,
      formatClockMins,
      openConnection,
      loadFeed,
      ...phoneTestHooks,
      ...setupSourcesTestHooks,
      renderShelfGroups,
      SWATCH_BOOK,
      oklchOf,
      swatchFor,
      setDefaultFelt,
      setAdaptiveColor,
      setSleep,
      applyPadMode,
      applyPosterSize,
      get posterSizeView() { return posterSize; },
      extractSetupTokenInput,
      computeEssentials,
      openSetupSheet,
      setActiveSetupTab,
      loadAddons,
      loadSetupStatus,
      loadPairing,
      openPairing,
      renderPreferences,
      get authToken() { return authToken; },
      get parentalToken() { return parentalToken; },
      setParentalToken,
      lockParentalControls,
      formatPinCountdown,
      get pairingRequired() { return pairingRequired; },
      reconnectNow,
      resolvePairShare,
      resolveAwayShare,
      buildAwaySpareHref,
      isTailscaleOrigin,
      renderPairAway,
      showAwayRecoveryHintIfEligible,
      loadPlaybackPrefs,
      applyPlaybackPrefs,
      patchPlaybackPrefs,
      removeViewer,
      visibleDevices,
      get playbackPrefsView() { return { ...playbackPrefs }; },
      get setupView() { return { activeTab: activeSetupTab, status: setupStatus, unlocked: setupSessionUnlocked() }; },
      applyHideWatched,
      resetLocalPreferences,
      get hideWatched() { return hideWatched; },
      get dyeView() { return { dye: activeDye, defaultFelt, adaptiveColor, swatch: SWATCH_BOOK[activeDye], herePreview, hereTabExpanded, padMode }; },
      get wallView() { return { name: wall.conn?.name ?? null, ids: wall.items.map((i) => i.id), strip: wall.strip.map((c) => c.name), active: wall.active, origin: wall.origin.title, originKeys: [...wall.origin.keys] }; },
    });
    return;
  }

  render();
  applyLocationIntent({ fromHashChange: false }).then((intent) => {
    connect();
    if (!intent.openSetup) loadSetupStatus({ silent: true });
  });
})();
