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
  function probeToken(form) {
    var sitekey = form.getAttribute("data-sitekey");
    var slot = form.querySelector("[data-turnstile-slot]");
    if (!sitekey || !slot) return Promise.resolve("");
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
          });
        } else {
          turnstile.reset(slot.__widget);
        }
        turnstile.execute(slot.__widget);
      });
    });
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
      turnstile.render(slot, { sitekey: sitekey, theme: "dark", action: "cla-sign", size: size });
    });
  }

  document.addEventListener("DOMContentLoaded", function () {
    initHeroReveal();
    Array.prototype.forEach.call(document.querySelectorAll("[data-swatch-book]"), initSwatchBook);
    Array.prototype.forEach.call(document.querySelectorAll("[data-tabs]"), initTabs);
    Array.prototype.forEach.call(document.querySelectorAll("[data-copy]"), initCopy);
    Array.prototype.forEach.call(document.querySelectorAll("[data-probe]"), initProbe);
    Array.prototype.forEach.call(document.querySelectorAll("[data-sign]"), initSign);
  });
})();
