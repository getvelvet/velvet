// getvelvet.tv progressive enhancement. Every page works without this file: tabs fall back
// to stacked sections, the Swatch Book dyes the page via CSS :has(), the roadmap form posts
// normally, and commands can be selected by hand.
(function () {
  "use strict";
  var docEl = document.documentElement;
  docEl.classList.add("js");

  // Apply saved dye synchronously in <head> on the home page so returning visitors never see an Oxblood flash.
  var DYE_STORE = "velvet-site-dye";
  var DYE_ALT = {
    oxblood:
      "Velvet Phone Remote in Velvet Oxblood, showing In the Mood for Love playing in the living room above the felt Velvet Pad touchpad.",
    ochre:
      "Velvet Phone Remote in Warm Ochre, showing Dune: Part Two playing in the living room above the felt Velvet Pad touchpad.",
    teal:
      "Velvet Phone Remote in Deep Teal, showing TRON: Legacy playing in the living room above the felt Velvet Pad touchpad.",
    bottle:
      "Velvet Phone Remote in Bottle Green, showing The Matrix playing in the living room above the felt Velvet Pad touchpad.",
    rust:
      "Velvet Phone Remote in Terracotta Rust, showing Fantastic Mr. Fox playing in the living room above the felt Velvet Pad touchpad.",
  };

  function readDye() {
    try {
      var saved = window.localStorage.getItem(DYE_STORE);
      return saved && Object.prototype.hasOwnProperty.call(DYE_ALT, saved) ? saved : null;
    } catch (error) {
      return null;
    }
  }
  function writeDye(key) {
    try {
      window.localStorage.setItem(DYE_STORE, key);
    } catch (error) {
      /* Private mode: dye still works for this session. */
    }
  }

  var initialSavedDye = window.location.pathname === "/" ? readDye() : null;
  if (initialSavedDye && initialSavedDye !== "oxblood") {
    docEl.setAttribute("data-dye", initialSavedDye);
  }

  var reducedMotion = window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)");
  function prefersReducedMotion() {
    return Boolean(reducedMotion && reducedMotion.matches);
  }

  // Keyboard navigation never animates; pointer input restores subtle transitions.
  document.addEventListener(
    "keydown",
    function (event) {
      if (event.metaKey || event.ctrlKey || event.altKey) return;
      docEl.setAttribute("data-instant", "");
    },
    true
  );
  document.addEventListener(
    "pointerdown",
    function () {
      docEl.removeAttribute("data-instant");
    },
    true
  );

  function announce(message) {
    var live = document.getElementById("live");
    if (live) {
      live.textContent = "";
      window.setTimeout(function () {
        live.textContent = message;
      }, 30);
    }
  }

  // ---- Hero load reveal (frame stays static; image lights up once decoded) ---------------
  function initHeroReveal() {
    var stage = document.querySelector("[data-hero-stage]");
    if (!stage) return;
    var tv = stage.querySelector("[data-hero-tv]");
    var done = false;
    function reveal() {
      if (done) return;
      done = true;
      stage.classList.add("is-lit");
      if (prefersReducedMotion() || docEl.hasAttribute("data-instant")) {
        stage.classList.add("is-arrived");
      } else {
        window.setTimeout(function () {
          stage.classList.add("is-arrived");
        }, 140);
      }
    }
    var failsafe = window.setTimeout(function () {
      stage.classList.add("is-lit", "is-arrived");
      done = true;
    }, 2500);
    function finish() {
      window.clearTimeout(failsafe);
      reveal();
    }
    if (!tv || tv.complete) {
      if (tv && typeof tv.decode === "function") {
        tv.decode().then(finish, finish);
      } else {
        finish();
      }
    } else {
      tv.addEventListener("load", finish, { once: true });
      tv.addEventListener("error", finish, { once: true });
    }
  }

  // ---- Interactive 5-Dye Swatch Book & hero phone crossfade ------------------------------
  function initSwatchBook(root) {
    var radios = Array.prototype.slice.call(root.querySelectorAll('input[name="dye"]'));
    var phone = document.querySelector("[data-hero-phone]");
    var stack = phone ? phone.querySelector(".phone-screen-stack") : null;
    var prefix = phone ? phone.getAttribute("data-remote-prefix") || "/assets/screens/remote-" : "/assets/screens/remote-";
    var suffix = phone ? phone.getAttribute("data-remote-suffix") || ".webp" : ".webp";
    // Oxblood is the capture the page was served with; reuse its exact URL so it is never fetched twice.
    var served = stack ? stack.querySelector("img") : null;
    var oxbloodSrc = (served && served.getAttribute("src")) || prefix + "oxblood" + suffix;
    if (radios.length === 0) return;

    var preloaded = false;
    function preloadAlternates() {
      if (preloaded) return;
      preloaded = true;
      ["ochre", "teal", "bottle", "rust"].forEach(function (key) {
        var img = new window.Image();
        img.src = prefix + key + suffix;
      });
    }
    root.addEventListener("pointerenter", preloadAlternates, { once: true });
    root.addEventListener("focusin", preloadAlternates, { once: true });

    var swapSeq = 0;
    var currentDye = "oxblood";

    function swapPhone(key, instant) {
      if (!stack || key === currentDye) return;
      currentDye = key;
      var src = key === "oxblood" ? oxbloodSrc : prefix + key + suffix;
      var mySeq = ++swapSeq;
      var incoming = document.createElement("img");
      incoming.className = "phone-img";
      incoming.width = 780;
      incoming.height = 1688;
      incoming.alt = DYE_ALT[key] || DYE_ALT.oxblood;
      incoming.src = src;

      function commit() {
        if (mySeq !== swapSeq) return;
        var existing = Array.prototype.slice.call(stack.querySelectorAll(".phone-img"));
        existing.forEach(function (node) {
          node.removeAttribute("data-phone-active");
          node.alt = "";
        });
        incoming.setAttribute("data-phone-active", "");
        stack.appendChild(incoming);
        var noAnim = instant || prefersReducedMotion() || docEl.hasAttribute("data-instant");
        if (noAnim) {
          incoming.classList.add("is-active");
          existing.forEach(function (node) {
            if (node.parentNode === stack) stack.removeChild(node);
          });
          return;
        }
        window.requestAnimationFrame(function () {
          window.requestAnimationFrame(function () {
            if (mySeq !== swapSeq) return;
            incoming.classList.add("is-active");
          });
        });
        window.setTimeout(function () {
          if (mySeq !== swapSeq) return;
          existing.forEach(function (node) {
            if (node.parentNode === stack) stack.removeChild(node);
          });
        }, 360);
      }

      if (incoming.complete) {
        commit();
      } else if (typeof incoming.decode === "function") {
        incoming.decode().then(commit, commit);
      } else {
        incoming.addEventListener("load", commit, { once: true });
        incoming.addEventListener("error", commit, { once: true });
      }
    }

    function applyDye(key, options) {
      if (!Object.prototype.hasOwnProperty.call(DYE_ALT, key)) key = "oxblood";
      if (key === "oxblood") docEl.removeAttribute("data-dye");
      else docEl.setAttribute("data-dye", key);
      swapPhone(key, Boolean(options && options.instant));
      if (options && options.persist) writeDye(key);
    }

    radios.forEach(function (radio) {
      radio.addEventListener("change", function () {
        if (radio.checked) {
          preloadAlternates();
          applyDye(radio.value, { persist: true, instant: false });
        }
      });
    });

    // Honor saved dye, or fall back to whichever radio the browser restored on reload.
    var checkedRadio = radios.filter(function (r) {
      return r.checked;
    })[0];
    var startDye = initialSavedDye || (checkedRadio ? checkedRadio.value : "oxblood");
    radios.forEach(function (radio) {
      radio.checked = radio.value === startDye;
    });
    if (startDye !== "oxblood") {
      applyDye(startDye, { persist: false, instant: true });
    }
  }

  // ---- Install tabs (WAI-ARIA tabs pattern, automatic activation) ------------------------
  function initTabs(root) {
    var tabs = Array.prototype.slice.call(root.querySelectorAll('[role="tab"]'));
    if (tabs.length === 0) return;
    function select(tab, focus) {
      tabs.forEach(function (other) {
        var selected = other === tab;
        other.setAttribute("aria-selected", selected ? "true" : "false");
        other.tabIndex = selected ? 0 : -1;
        var panel = document.getElementById(other.getAttribute("aria-controls"));
        if (panel) panel.hidden = !selected;
      });
      if (focus) tab.focus();
    }
    tabs.forEach(function (tab, index) {
      tab.addEventListener("click", function () {
        select(tab, false);
      });
      tab.addEventListener("keydown", function (event) {
        var next = null;
        if (event.key === "ArrowRight") next = tabs[(index + 1) % tabs.length];
        else if (event.key === "ArrowLeft") next = tabs[(index - 1 + tabs.length) % tabs.length];
        else if (event.key === "Home") next = tabs[0];
        else if (event.key === "End") next = tabs[tabs.length - 1];
        if (next) {
          event.preventDefault();
          select(next, true);
        }
      });
    });
    function selectByHash() {
      var h = window.location.hash.slice(1);
      if (!h) return;
      tabs.forEach(function (tab) {
        if (tab.getAttribute("aria-controls") === h) select(tab, false);
      });
    }
    var initial = tabs[0];
    var hash = window.location.hash.slice(1);
    tabs.forEach(function (tab) {
      if (hash && tab.getAttribute("aria-controls") === hash) initial = tab;
    });
    select(initial, false);
    window.addEventListener("hashchange", selectByHash);
    Array.prototype.forEach.call(document.querySelectorAll("[data-tab-target]"), function (link) {
      link.addEventListener("click", function () {
        var target = link.getAttribute("data-tab-target");
        tabs.forEach(function (tab) {
          if (tab.getAttribute("aria-controls") === target) select(tab, false);
        });
      });
    });
  }

  // ---- Copy buttons ---------------------------------------------------------------------
  function copyText(text) {
    if (navigator.clipboard && window.isSecureContext) return navigator.clipboard.writeText(text);
    return new Promise(function (resolve, reject) {
      var area = document.createElement("textarea");
      area.value = text;
      area.setAttribute("readonly", "");
      area.className = "copy-buffer";
      document.body.appendChild(area);
      area.select();
      var ok = false;
      try {
        ok = document.execCommand("copy");
      } catch (error) {
        ok = false;
      }
      document.body.removeChild(area);
      if (ok) resolve();
      else reject(new Error("copy failed"));
    });
  }
  function initCopy(button) {
    var label = button.textContent;
    button.addEventListener("click", function () {
      var source = document.getElementById(button.getAttribute("data-copy"));
      if (!source) return;
      copyText((source.getAttribute("data-copy-text") || source.textContent).trim()).then(
        function () {
          button.focus({ preventScroll: true });
          button.setAttribute("data-copied", "");
          button.textContent = "Copied";
          announce("Copied to the clipboard.");
          window.setTimeout(function () {
            button.removeAttribute("data-copied");
            button.textContent = label;
          }, 1800);
        },
        function () {
          announce("Copy didn’t work. Select the text and copy it by hand.");
        }
      );
    });
  }

  // ---- Turnstile ------------------------------------------------------------------------
  function whenTurnstile(callback) {
    var started = Date.now();
    (function wait() {
      if (window.turnstile) callback(window.turnstile);
      else if (Date.now() - started > 10000) callback(null);
      else window.setTimeout(wait, 150);
    })();
  }
  // Resolves with a fresh single-use token, or "" when the site has no Turnstile key.
  // Serialized per slot so rapid multi-checkbox clicks never overwrite `slot.__finish` or strand promises.
  function probeToken(form) {
    var sitekey = form.getAttribute("data-sitekey");
    var slot = form.querySelector("[data-turnstile-slot]");
    if (!sitekey || !slot) return Promise.resolve("");
    var run = function () {
      return new Promise(function (resolve) {
        whenTurnstile(function (turnstile) {
          if (!turnstile) return resolve("");
          var done = false;
          function finish(token) {
            if (!done) {
              done = true;
              resolve(token || "");
            }
          }
          slot.__finish = finish;
          try {
            if (slot.__widget === undefined) {
              slot.__widget = turnstile.render(slot, {
                sitekey: sitekey,
                theme: "dark",
                action: "probe",
                execution: "execute",
                appearance: "interaction-only",
                callback: function (token) {
                  slot.__finish(token);
                },
                "error-callback": function () {
                  slot.__finish("");
                },
                "expired-callback": function () {
                  slot.__finish("");
                },
                "timeout-callback": function () {
                  slot.__finish("");
                },
              });
              if (slot.__widget === undefined) return finish("");
            } else {
              turnstile.reset(slot.__widget);
            }
            turnstile.execute(slot.__widget);
          } catch (error) {
            finish("");
          }
        });
      });
    };
    var next = (slot.__queue || Promise.resolve()).then(run, run);
    slot.__queue = next.then(
      function () {},
      function () {}
    );
    return next;
  }

  // ---- Roadmap probe --------------------------------------------------------------------
  var STORE = "velvet-roadmap-marks";
  function readMarks() {
    try {
      var parsed = JSON.parse(window.localStorage.getItem(STORE) || "[]");
      return Array.isArray(parsed) ? parsed : [];
    } catch (error) {
      return [];
    }
  }
  function writeMarks(keys) {
    try {
      window.localStorage.setItem(STORE, JSON.stringify(keys));
    } catch (error) {
      /* Private mode: the marks still count, they are just not remembered here. */
    }
  }
  function initProbe(form) {
    var boxes = Array.prototype.slice.call(form.querySelectorAll('input[name="feature_keys"]'));
    var status = form.querySelector("[data-probe-status]");
    var email = form.querySelector('input[name="email"]');
    function say(message, isError) {
      if (!status) return;
      status.textContent = message;
      if (isError) status.setAttribute("data-state", "error");
      else status.removeAttribute("data-state");
    }
    function showCounts(counts) {
      Object.keys(counts || {}).forEach(function (key) {
        var node = form.querySelector('[data-count="' + key + '"]');
        if (!node) return;
        var n = Number(counts[key]) || 0;
        node.hidden = n <= 0;
        node.textContent = n === 1 ? "1 interested" : n + " interested";
      });
    }
    function send(payload) {
      return probeToken(form).then(function (token) {
        if (token) payload["cf-turnstile-response"] = token;
        return fetch(form.action, {
          method: "POST",
          headers: { "Content-Type": "application/json", Accept: "application/json" },
          body: JSON.stringify(payload),
        }).then(function (response) {
          return response.json().then(function (data) {
            if (!response.ok || !data.ok) throw new Error(data.error || "failed");
            return data;
          });
        });
      });
    }
    var marks = readMarks();
    boxes.forEach(function (box) {
      box.checked = marks.indexOf(box.value) !== -1;
      box.addEventListener("change", function () {
        var wanted = box.checked;
        send({ feature_key: box.value, interested: wanted }).then(
          function (data) {
            showCounts(data.counts);
            writeMarks(data.voted || []);
            say(wanted ? "Counted. Thank you." : "Removed.", false);
          },
          function () {
            box.checked = !wanted;
            say("That didn’t go through. Try again in a moment.", true);
          }
        );
      });
    });
    form.addEventListener("submit", function (event) {
      event.preventDefault();
      var keys = boxes
        .filter(function (box) {
          return box.checked;
        })
        .map(function (box) {
          return box.value;
        });
      if (keys.length === 0) return say("Mark at least one feature first.", true);
      if (email && email.value && !email.checkValidity()) return say("That email address doesn’t look right.", true);
      send({ feature_keys: keys, email: email ? email.value.trim() : "" }).then(
        function (data) {
          showCounts(data.counts);
          writeMarks(data.voted || []);
          say(email && email.value ? "Noted. One email when it ships, nothing else." : "Noted. Thank you.", false);
        },
        function (error) {
          say(error.message === "invalid_email" ? "That email address doesn’t look right." : "That didn’t go through. Try again in a moment.", true);
        }
      );
    });
  }

  // ---- CLA signing form -----------------------------------------------------------------
  function initSign(form) {
    var sitekey = form.getAttribute("data-sitekey");
    var slot = form.querySelector("[data-turnstile-slot]");
    if (!sitekey || !slot) return;
    // Rendered inside the form, the widget adds its own cf-turnstile-response field.
    whenTurnstile(function (turnstile) {
      if (!turnstile) return;
      // "flexible" fills the slot but needs 300px; on the narrowest phones fall back to the compact widget.
      var size = slot.clientWidth >= 300 ? "flexible" : "compact";
      var widgetId;
      widgetId = turnstile.render(slot, {
        sitekey: sitekey,
        theme: "dark",
        action: "cla-sign",
        size: size,
        "expired-callback": function () {
          if (widgetId !== undefined) turnstile.reset(widgetId);
        },
        "timeout-callback": function () {
          if (widgetId !== undefined) turnstile.reset(widgetId);
        },
      });
    });
  }

  // ---- Away from home zero-knowledge launcher (/away) -----------------------------------
  var AWAY_STORE = "velvet-away-brain";
  var AWAY_LAUNCH_SESSION = "velvet-away-launched";
  var AWAY_RETURN_WINDOW_MS = 10 * 60 * 1000;

  function parseIpv4(host) {
    var m = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(host);
    if (!m) return null;
    var a = Number(m[1]);
    var b = Number(m[2]);
    var c = Number(m[3]);
    var d = Number(m[4]);
    if (a > 255 || b > 255 || c > 255 || d > 255) return null;
    return [a, b, c, d];
  }

  function isTailscaleIpv4(octets) {
    return octets[0] === 100 && octets[1] >= 64 && octets[1] <= 127;
  }

  function isPrivateOrLoopbackIpv4(octets) {
    if (octets[0] === 10) return true;
    if (octets[0] === 127) return true;
    if (octets[0] === 192 && octets[1] === 168) return true;
    if (octets[0] === 172 && octets[1] >= 16 && octets[1] <= 31) return true;
    return false;
  }

  function isTailscaleDnsName(host) {
    if (!host || host.length > 253 || !/\.ts\.net$/.test(host)) return false;
    var labels = host.split(".");
    if (labels.length < 3) return false;
    for (var i = 0; i < labels.length; i++) {
      var label = labels[i];
      if (!label || label.length > 63 || !/^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$/.test(label)) {
        return false;
      }
    }
    return true;
  }

  function isLocalHost(host) {
    if (host === "localhost" || host === "::1") return true;
    if (/\.local$/.test(host) && /^[a-z0-9-]+(?:\.[a-z0-9-]+)+$/.test(host)) return true;
    return false;
  }

  function isTailscaleIpv6(host) {
    return /^fd7a:115c:a1e0:/i.test(host);
  }

  function parseAwayAddress(rawInput) {
    var cleaned = String(rawInput || "")
      .trim()
      .replace(/^["'`<\u201c\u2018]+|["'`>\u201d\u2019]+$/g, "")
      .replace(/\s+/g, "");
    if (!cleaned) {
      return { ok: false, error: "Paste your home computer’s Tailscale address first." };
    }
    if (/^\d{6}$/.test(cleaned)) {
      return { ok: false, error: "That’s a pairing code. You’ll enter it after Velvet opens." };
    }
    var hasScheme = /^[a-zA-Z][a-zA-Z0-9+.-]*:(?:\/\/|[^0-9])/.test(cleaned);
    var candidate = hasScheme ? cleaned : "http://" + cleaned;
    var parsed;
    try {
      parsed = new URL(candidate);
    } catch (error) {
      return { ok: false, error: "That doesn’t look like an address. It should look like 100.101.102.103." };
    }
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
      return { ok: false, error: "Velvet only opens http or https addresses on your own devices." };
    }
    if (parsed.username || parsed.password) {
      return { ok: false, error: "Remove the username or password from the address." };
    }
    var host = parsed.hostname.replace(/^\[|\]$/g, "").replace(/\.$/, "").toLowerCase();
    if (!host) {
      return { ok: false, error: "That doesn’t look like an address. It should look like 100.101.102.103." };
    }
    var kind = null;
    var ipv4 = parseIpv4(host);
    if (ipv4) {
      if (isTailscaleIpv4(ipv4)) kind = "tailscale";
      else if (isPrivateOrLoopbackIpv4(ipv4)) kind = "lan";
      else {
        return {
          ok: false,
          error: "That looks like your home’s internet address. Velvet can’t be reached that way, on purpose. Use the Tailscale address, which starts with 100.",
        };
      }
    } else if (isTailscaleIpv6(host)) {
      kind = "tailscale";
    } else if (isTailscaleDnsName(host)) {
      kind = "tailscale";
    } else if (isLocalHost(host)) {
      kind = "lan";
    } else if (host.indexOf(".") === -1 && host.indexOf(":") === -1 && /^[a-z0-9-]+$/.test(host)) {
      return {
        ok: false,
        error: "Almost. Use the full name ending in .ts.net, or the number starting with 100. Both are in the Tailscale app.",
      };
    } else if (host.indexOf(":") !== -1) {
      return {
        ok: false,
        error: "That looks like an IPv6 internet address. Use your Tailscale address starting with 100. or fd7a:115c:a1e0:.",
      };
    } else {
      return {
        ok: false,
        error: "That’s a public web address. Velvet only opens addresses on your own devices. They start with 100. or end in .ts.net.",
      };
    }

    var port = parsed.port || (parsed.protocol === "http:" ? "7420" : "");
    var hostPart = host.indexOf(":") !== -1 ? "[" + host + "]" : host;
    var rootUrl = parsed.protocol + "//" + hostPart + (port ? ":" + port : "");
    var remoteUrl = rootUrl + "/remote";
    var pairMatch = /^#pair=(\d{6})$/.exec(parsed.hash || "");
    var launchUrl = pairMatch ? remoteUrl + "#pair=" + pairMatch[1] : remoteUrl;

    return {
      ok: true,
      kind: kind,
      rootUrl: rootUrl,
      remoteUrl: remoteUrl,
      launchUrl: launchUrl,
      note: kind === "lan" ? "This is a home Wi-Fi address. It only works when you’re at home." : "",
    };
  }

  function readSavedAway() {
    try {
      var raw = window.localStorage.getItem(AWAY_STORE);
      if (!raw) return null;
      var parsed = JSON.parse(raw);
      if (!parsed || typeof parsed !== "object" || typeof parsed.away !== "string") return null;
      var validAway = parseAwayAddress(parsed.away);
      if (!validAway.ok) return null;
      var validHome = parsed.home ? parseAwayAddress(parsed.home) : null;
      return {
        name: typeof parsed.name === "string" && parsed.name.trim() ? parsed.name.trim().slice(0, 40) : "Velvet Brain",
        away: validAway.remoteUrl,
        home: validHome && validHome.ok ? validHome.remoteUrl : "",
      };
    } catch (error) {
      return null;
    }
  }

  function writeSavedAway(record) {
    try {
      window.localStorage.setItem(AWAY_STORE, JSON.stringify(record));
    } catch (error) {
      /* Private mode: launch still works for this session. */
    }
  }

  function clearSavedAway() {
    try {
      window.localStorage.removeItem(AWAY_STORE);
    } catch (error) {
      /* ignore */
    }
  }

  function markAwayLaunched(targetUrl) {
    try {
      window.sessionStorage.setItem(AWAY_LAUNCH_SESSION, JSON.stringify({ url: targetUrl, at: Date.now() }));
    } catch (error) {
      /* ignore */
    }
  }

  function readRecentAwayLaunch() {
    try {
      var raw = window.sessionStorage.getItem(AWAY_LAUNCH_SESSION);
      if (!raw) return null;
      var data = JSON.parse(raw);
      if (!data || typeof data.url !== "string" || typeof data.at !== "number") return null;
      if (Date.now() - data.at > AWAY_RETURN_WINDOW_MS) {
        window.sessionStorage.removeItem(AWAY_LAUNCH_SESSION);
        return null;
      }
      var valid = parseAwayAddress(data.url);
      return valid.ok ? valid.remoteUrl : null;
    } catch (error) {
      return null;
    }
  }

  function clearAwayLaunchMark() {
    try {
      window.sessionStorage.removeItem(AWAY_LAUNCH_SESSION);
    } catch (error) {
      /* ignore */
    }
  }

  function parseAwayHandoff(hashText) {
    var raw = String(hashText || "").replace(/^#/, "");
    if (!raw) return null;
    var params = new URLSearchParams(raw);
    var awayRaw = params.get("away") || params.get("ts") || "";
    if (!awayRaw) return null;
    var away = parseAwayAddress(awayRaw);
    if (!away.ok) return null;
    var homeRaw = params.get("home") || params.get("lan") || params.get("mdns") || "";
    var home = homeRaw ? parseAwayAddress(homeRaw) : null;
    var nameRaw = (params.get("name") || "Velvet Brain").trim().slice(0, 40) || "Velvet Brain";
    return {
      name: nameRaw,
      away: away.remoteUrl,
      home: home && home.ok ? home.remoteUrl : "",
    };
  }

  function initAway(root) {
    var handoffPanel = root.querySelector("[data-away-handoff]");
    var returnedPanel = root.querySelector("[data-away-returned]");
    var savedPanel = root.querySelector("[data-away-saved]");
    var formPanel = root.querySelector("[data-away-form]");
    var input = root.querySelector("[data-away-input]");
    var remember = root.querySelector("[data-away-remember]");
    var feedback = root.querySelector("[data-away-feedback]");
    if (!formPanel || !input) return;

    var pendingHandoff = null;
    var lastLaunchedUrl = null;
    var editing = false;

    function setFeedback(message, tone) {
      if (!feedback) return;
      if (!message) {
        feedback.hidden = true;
        feedback.textContent = "";
        feedback.removeAttribute("data-tone");
        return;
      }
      feedback.hidden = false;
      feedback.textContent = message;
      if (tone) feedback.setAttribute("data-tone", tone);
      else feedback.removeAttribute("data-tone");
    }

    function launchUrl(targetUrl) {
      markAwayLaunched(targetUrl);
      lastLaunchedUrl = targetUrl;
      window.location.assign(targetUrl);
    }

    function render() {
      var saved = readSavedAway();
      if (handoffPanel) handoffPanel.hidden = true;
      if (returnedPanel) returnedPanel.hidden = true;
      if (savedPanel) savedPanel.hidden = true;
      formPanel.hidden = true;

      if (pendingHandoff && handoffPanel) {
        handoffPanel.hidden = false;
        var title = handoffPanel.querySelector("[data-away-handoff-title]");
        var nameNode = handoffPanel.querySelector("[data-away-handoff-name]");
        var awayNode = handoffPanel.querySelector("[data-away-handoff-away]");
        var homeRow = handoffPanel.querySelector("[data-away-handoff-home-row]");
        var homeNode = handoffPanel.querySelector("[data-away-handoff-home]");
        var currentRow = handoffPanel.querySelector("[data-away-handoff-current-row]");
        var currentNode = handoffPanel.querySelector("[data-away-handoff-current]");
        if (title) title.textContent = saved ? "Replace your saved Velvet?" : "Save this Velvet?";
        if (nameNode) nameNode.textContent = pendingHandoff.name;
        if (awayNode) awayNode.textContent = pendingHandoff.away;
        if (homeRow && homeNode) {
          homeRow.hidden = !pendingHandoff.home;
          homeNode.textContent = pendingHandoff.home;
        }
        if (currentRow && currentNode) {
          currentRow.hidden = !saved;
          currentNode.textContent = saved ? saved.away : "";
        }
        return;
      }

      if (lastLaunchedUrl && !editing && returnedPanel) {
        returnedPanel.hidden = false;
        return;
      }

      if (saved && !editing && savedPanel) {
        savedPanel.hidden = false;
        var sName = savedPanel.querySelector("[data-away-saved-name]");
        var sUrl = savedPanel.querySelector("[data-away-saved-url]");
        var sOpen = savedPanel.querySelector("[data-away-saved-open]");
        var sHome = savedPanel.querySelector("[data-away-saved-home]");
        if (sName) sName.textContent = saved.name;
        if (sUrl) sUrl.textContent = saved.away;
        if (sOpen) sOpen.setAttribute("href", saved.away);
        if (sHome) {
          sHome.hidden = !saved.home;
          if (saved.home) sHome.setAttribute("href", saved.home);
        }
        return;
      }

      formPanel.hidden = false;
    }

    function consumeHashHandoff() {
      if (!window.location.hash) return false;
      var parsed = parseAwayHandoff(window.location.hash);
      if (window.history && typeof window.history.replaceState === "function") {
        window.history.replaceState(null, "", window.location.pathname + window.location.search);
      }
      if (!parsed) return false;
      pendingHandoff = parsed;
      editing = false;
      return true;
    }

    // Consume and immediately scrub any # handoff fragment without auto-saving.
    consumeHashHandoff();

    window.addEventListener("hashchange", function () {
      if (consumeHashHandoff()) render();
    });

    lastLaunchedUrl = readRecentAwayLaunch();

    var saveHandoffBtn = root.querySelector("[data-away-handoff-save]");
    var cancelHandoffBtn = root.querySelector("[data-away-handoff-cancel]");
    if (saveHandoffBtn) {
      saveHandoffBtn.addEventListener("click", function () {
        if (!pendingHandoff) return;
        writeSavedAway(pendingHandoff);
        pendingHandoff = null;
        clearAwayLaunchMark();
        lastLaunchedUrl = null;
        editing = false;
        announce("Saved on this device.");
        render();
      });
    }
    if (cancelHandoffBtn) {
      cancelHandoffBtn.addEventListener("click", function () {
        pendingHandoff = null;
        render();
      });
    }

    var savedOpen = root.querySelector("[data-away-saved-open]");
    if (savedOpen) {
      savedOpen.addEventListener("click", function (event) {
        event.preventDefault();
        var saved = readSavedAway();
        if (saved) launchUrl(saved.away);
      });
    }

    var changeBtn = root.querySelector("[data-away-change]");
    if (changeBtn) {
      changeBtn.addEventListener("click", function () {
        var saved = readSavedAway();
        editing = true;
        clearAwayLaunchMark();
        lastLaunchedUrl = null;
        setFeedback("", "");
        if (saved) input.value = saved.away;
        render();
        input.focus();
      });
    }

    var forgetBtn = root.querySelector("[data-away-forget]");
    if (forgetBtn) {
      forgetBtn.addEventListener("click", function () {
        clearSavedAway();
        clearAwayLaunchMark();
        lastLaunchedUrl = null;
        editing = false;
        input.value = "";
        setFeedback("", "");
        announce("Removed from this device.");
        render();
        input.focus();
      });
    }

    var retryBtn = root.querySelector("[data-away-retry]");
    if (retryBtn) {
      retryBtn.addEventListener("click", function () {
        var target = lastLaunchedUrl || (readSavedAway() && readSavedAway().away);
        if (target) launchUrl(target);
      });
    }

    var returnedEditBtn = root.querySelector("[data-away-returned-edit]");
    if (returnedEditBtn) {
      returnedEditBtn.addEventListener("click", function () {
        var current = lastLaunchedUrl || (readSavedAway() && readSavedAway().away) || "";
        clearAwayLaunchMark();
        lastLaunchedUrl = null;
        editing = true;
        input.value = current;
        setFeedback("", "");
        render();
        input.focus();
      });
    }

    input.addEventListener("input", function () {
      var val = input.value.trim();
      if (!val) {
        setFeedback("", "");
        return;
      }
      var check = parseAwayAddress(val);
      if (check.ok && check.note) setFeedback(check.note, "note");
      else if (check.ok) setFeedback("", "");
    });

    formPanel.addEventListener("submit", function (event) {
      event.preventDefault();
      var parsed = parseAwayAddress(input.value);
      if (!parsed.ok) {
        setFeedback(parsed.error, "error");
        input.focus();
        return;
      }
      if (parsed.note) setFeedback(parsed.note, "note");
      else setFeedback("", "");
      if (remember && remember.checked) {
        var existing = readSavedAway();
        writeSavedAway({
          name: existing ? existing.name : "Velvet Brain",
          away: parsed.remoteUrl,
          home: existing ? existing.home : "",
        });
      }
      editing = false;
      launchUrl(parsed.launchUrl);
    });

    window.addEventListener("pageshow", function () {
      var recent = readRecentAwayLaunch();
      if (recent && !pendingHandoff) {
        lastLaunchedUrl = recent;
        editing = false;
        render();
      }
    });

    render();
  }

  if (typeof window !== "undefined" && window.__VELVET_SITE_TEST__) {
    window.__VELVET_SITE_TEST__({
      parseAwayAddress: parseAwayAddress,
      parseAwayHandoff: parseAwayHandoff,
      initAway: initAway,
    });
  }

  document.addEventListener("DOMContentLoaded", function () {
    initHeroReveal();
    Array.prototype.forEach.call(document.querySelectorAll("[data-swatch-book]"), initSwatchBook);
    Array.prototype.forEach.call(document.querySelectorAll("[data-tabs]"), initTabs);
    Array.prototype.forEach.call(document.querySelectorAll("[data-copy]"), initCopy);
    Array.prototype.forEach.call(document.querySelectorAll("[data-probe]"), initProbe);
    Array.prototype.forEach.call(document.querySelectorAll("[data-sign]"), initSign);
    Array.prototype.forEach.call(document.querySelectorAll("[data-away]"), initAway);
  });
})();
