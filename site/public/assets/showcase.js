// getvelvet.tv homepage stage (deferred, CSP-clean, no injection sinks).
// The page server-renders chapter one in its finished state and reads fine without this file.
// With it, the hero becomes a four-chapter tour: it plays through once on idle, pauses under the
// pointer, and stops for good the moment someone takes the controls. Every state is a data
// attribute on the stage, so each transition is a CSS transition and can be reversed mid-flight.
(function () {
  "use strict";
  var docEl = document.documentElement;
  var stage = document.querySelector("[data-stage]");
  var list = document.querySelector("[data-chapter-list]");
  if (!stage || !list) return;

  var tabs = Array.prototype.slice.call(list.querySelectorAll("[data-chapter-tab]"));
  var order = tabs.map(function (tab) {
    return tab.getAttribute("data-chapter-tab");
  });
  var tourToggle = document.querySelector("[data-tour-toggle]");
  var reducedMotionQuery = window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)");

  /** How long a chapter holds before the tour moves on, and when its before/after beat lands. */
  var CHAPTER_MS = 6800;
  var BEAT_MS = 950;

  function reducedMotion() {
    return Boolean(reducedMotionQuery && reducedMotionQuery.matches);
  }

  function instant() {
    return reducedMotion() || docEl.hasAttribute("data-instant");
  }

  function each(selector, fn, root) {
    Array.prototype.forEach.call((root || stage).querySelectorAll(selector), fn);
  }

  // ---- Chapter states ------------------------------------------------------------------
  // Each chapter has a "before" and an "after". Entering a chapter shows the before, then
  // lands the after one beat later, so the benefit is something you watch happen.

  function pressed(attribute, value) {
    each("[" + attribute + "]", function (button) {
      button.setAttribute("aria-pressed", button.getAttribute(attribute) === value ? "true" : "false");
    });
  }

  function setWall(value) {
    stage.setAttribute("data-wall", value);
    pressed("data-set-wall", value);
  }

  // Chapter two has three states. "wall" is the list every other app makes you choose from,
  // shown for one beat. "plays" is Velvet: the list is gone and the film is on. "skipped" is the
  // same list with Velvet's checks on it, for anyone who wants to look behind the curtain.
  function setPick(value) {
    stage.setAttribute("data-pick", value);
    pressed("data-set-pick", value === "plays" ? "plays" : "skipped");
  }

  function setOsd(value) {
    stage.setAttribute("data-osd", value);
    pressed("data-set-osd", value);
  }

  function setHandoff(value) {
    measureHandoff();
    stage.setAttribute("data-handoff", value);
    pressed("data-set-handoff", value);
  }

  /** Where the playhead chip starts (the TV's scrub thumb) and lands (top crown of the rotated landscape phone). */
  function measureHandoff() {
    var thumb = stage.querySelector(".scene-handoff .osd-thumb");
    var phone = stage.querySelector("[data-companion]");
    var box = stage.getBoundingClientRect();
    if (!thumb || !phone || box.width === 0) return;
    var from = thumb.getBoundingClientRect();
    // offsetLeft/Top ignore the phone's own transform, so the landing point stays exact during the -90deg turn.
    // Landscape turn uses translate(-58%, 26%) rotate(-90deg), putting the rotated top edge at cy + 0.26*h - 0.5*w.
    var w = phone.offsetWidth;
    var h = phone.offsetHeight;
    var fromX = from.left + from.width / 2 - box.left;
    var fromY = from.top - box.top - 18;
    var toX = phone.offsetLeft + w * 0.5 - w * 0.58;
    var toY = phone.offsetTop + h * 0.5 + h * 0.26 - w * 0.5 - 4;
    stage.style.setProperty("--tv-x", ((fromX / box.width) * 100).toFixed(3) + "%");
    stage.style.setProperty("--tv-y", ((fromY / box.height) * 100).toFixed(3) + "%");
    stage.style.setProperty("--dx", (toX - fromX).toFixed(1) + "px");
    stage.style.setProperty("--dy", (toY - fromY).toFixed(1) + "px");
  }

  var BEFORE = {
    wall: function () {
      setWall("apps");
    },
    pick: function () {
      setPick("wall");
    },
    picture: function () {
      setOsd("off");
    },
    handoff: function () {
      setHandoff("tv");
    },
  };

  var AFTER = {
    wall: function () {
      setWall("wall");
    },
    pick: function () {
      setPick("plays");
    },
    picture: function () {
      setOsd("on");
    },
    handoff: function () {
      setHandoff("phone");
    },
  };

  // ---- Chapters --------------------------------------------------------------------------
  var current = 0;
  var beatTimers = [];
  var touring = false;
  var tourDone = false;
  var filament = null;
  var hoverPaused = false;
  var offscreen = false;

  function clearBeats() {
    beatTimers.forEach(function (id) {
      window.clearTimeout(id);
    });
    beatTimers = [];
  }

  function beat(fn, delay) {
    beatTimers.push(window.setTimeout(fn, delay));
  }

  /** Jump a state change to its end, with no transition, and commit it before the next frame. */
  function snap(fn) {
    stage.setAttribute("data-snap", "");
    fn();
    void stage.offsetWidth;
    stage.removeAttribute("data-snap");
  }

  function show(index, options) {
    var id = order[index];
    var play = !(options && options.settled) && !instant();
    current = index;
    clearBeats();
    // Set the chapter's opening state while it is still hidden, then let the scenes cross-fade.
    snap(play ? BEFORE[id] : AFTER[id]);
    stage.setAttribute("data-chapter", id);
    if (id === "handoff") stage.setAttribute("data-dye", "ochre");
    else stage.removeAttribute("data-dye");
    tabs.forEach(function (tab, i) {
      var selected = i === index;
      tab.classList.toggle("is-active", selected);
      tab.setAttribute("aria-selected", selected ? "true" : "false");
      tab.tabIndex = selected ? 0 : -1;
    });
    stage.setAttribute("aria-labelledby", tabs[index].id);

    if (!play) return;
    beat(AFTER[id], BEAT_MS);
  }

  // ---- The tour: plays once, pauses under the pointer, stops when someone takes over -------
  function stopFilament() {
    if (filament) {
      filament.onfinish = null;
      filament.cancel();
      filament = null;
    }
  }

  function runFilament() {
    stopFilament();
    var fill = tabs[current].querySelector(".chapter-fill");
    if (!fill || !fill.animate) return;
    filament = fill.animate([{ transform: "scaleX(0)" }, { transform: "scaleX(1)" }], { duration: CHAPTER_MS, easing: "linear", fill: "forwards" });
    filament.onfinish = function () {
      if (!touring) return;
      if (current === order.length - 1) {
        // The tour has shown everything once. It rests on chapter one instead of looping.
        tourDone = true;
        endTour();
        show(0, { settled: true });
        return;
      }
      show(current + 1);
      runFilament();
    };
    if (hoverPaused || offscreen || document.hidden) filament.pause();
  }

  function syncToggle() {
    if (!tourToggle) return;
    tourToggle.setAttribute("data-tour", touring ? "playing" : "stopped");
    tourToggle.setAttribute("aria-label", touring ? "Pause the tour" : tourDone ? "Replay the tour" : "Play the tour");
  }

  function startTour(fromIndex) {
    touring = true;
    tourDone = false;
    hoverPaused = false;
    show(fromIndex);
    runFilament();
    syncToggle();
  }

  function endTour() {
    touring = false;
    stopFilament();
    syncToggle();
  }

  function refreshPause() {
    if (!filament) return;
    if (hoverPaused || offscreen || document.hidden) filament.pause();
    else filament.play();
  }

  /** Any deliberate use of the stage hands it to the visitor: the tour never fights them. */
  function takeOver() {
    if (touring) endTour();
    clearBeats();
  }

  function choose(index) {
    takeOver();
    show(index);
  }

  // ---- Tabs (WAI-ARIA tabs pattern, automatic activation), added only once they work -------
  var regions = [stage, list.parentNode];
  list.setAttribute("role", "tablist");
  list.setAttribute("aria-label", "What Velvet does");
  stage.id = stage.id || "tour-stage";
  stage.setAttribute("role", "tabpanel");
  tabs.forEach(function (tab, index) {
    tab.setAttribute("role", "tab");
    tab.setAttribute("aria-controls", stage.id);
    tab.addEventListener("click", function () {
      choose(index);
    });
    tab.addEventListener("keydown", function (event) {
      var next = -1;
      if (event.key === "ArrowRight" || event.key === "ArrowDown") next = (index + 1) % tabs.length;
      else if (event.key === "ArrowLeft" || event.key === "ArrowUp") next = (index - 1 + tabs.length) % tabs.length;
      else if (event.key === "Home") next = 0;
      else if (event.key === "End") next = tabs.length - 1;
      else if (event.key === "Enter" || event.key === " ") next = index;
      if (next < 0) return;
      event.preventDefault();
      choose(next);
      tabs[next].focus();
    });
  });

  // ---- On-frame switches ---------------------------------------------------------------
  function wire(attribute, setter) {
    each("[" + attribute + "]", function (button) {
      button.addEventListener("click", function () {
        takeOver();
        setter(button.getAttribute(attribute));
      });
    });
  }

  wire("data-set-wall", setWall);
  wire("data-set-osd", setOsd);
  wire("data-set-handoff", setHandoff);
  wire("data-set-pick", setPick);

  // ---- The wall: move focus across the posters, as the D-pad would -----------------------
  var posters = Array.prototype.slice.call(stage.querySelectorAll("[data-poster]"));
  var backdrops = Array.prototype.slice.call(stage.querySelectorAll("[data-backdrop]"));
  var filmTitle = stage.querySelector("[data-film-title]");
  var filmFacts = stage.querySelector("[data-film-facts]");
  var filmEnds = stage.querySelector("[data-film-ends]");

  function focusPoster(index) {
    posters.forEach(function (poster, i) {
      poster.classList.toggle("is-focused", i === index);
      poster.setAttribute("aria-current", i === index ? "true" : "false");
    });
    backdrops.forEach(function (image, i) {
      image.classList.toggle("is-active", i === index);
    });
    var poster = posters[index];
    if (filmTitle) filmTitle.textContent = poster.getAttribute("data-title");
    if (filmFacts) filmFacts.textContent = poster.getAttribute("data-facts");
    if (filmEnds) filmEnds.textContent = poster.getAttribute("data-ends");
  }

  posters.forEach(function (poster, index) {
    poster.addEventListener("click", function () {
      takeOver();
      setWall("wall");
      focusPoster(index);
    });
  });

  // ---- Tour control and pausing -----------------------------------------------------------
  if (tourToggle) {
    tourToggle.hidden = false;
    tourToggle.addEventListener("click", function () {
      if (touring) endTour();
      else startTour(tourDone ? 0 : current);
    });
  }

  regions.forEach(function (region) {
    region.addEventListener("pointerenter", function (event) {
      if (event.pointerType !== "mouse") return;
      hoverPaused = true;
      refreshPause();
    });
    region.addEventListener("pointerleave", function (event) {
      if (event.pointerType !== "mouse") return;
      hoverPaused = false;
      refreshPause();
    });
    // Keyboard focus arriving inside the tour stops it; it restarts only from the tour control.
    region.addEventListener("focusin", function (event) {
      if (event.target === tourToggle) return;
      if (docEl.hasAttribute("data-instant")) takeOver();
    });
  });
  document.addEventListener("visibilitychange", refreshPause);
  if ("IntersectionObserver" in window) {
    new IntersectionObserver(
      function (entries) {
        offscreen = !entries[0].isIntersecting;
        refreshPause();
      },
      { threshold: 0.35 }
    ).observe(stage);
  }
  if ("ResizeObserver" in window) new ResizeObserver(measureHandoff).observe(stage);

  // ---- Start ------------------------------------------------------------------------------
  measureHandoff();
  if (reducedMotion()) {
    show(0, { settled: true });
    syncToggle();
  } else {
    startTour(0);
  }
})();
