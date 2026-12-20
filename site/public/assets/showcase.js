// getvelvet.tv homepage interactive showcase & choreography (deferred, CSP-clean, zero inline sinks).
// Every beat server-renders in its finished state; this script adds live keyboard/pointer
// interactions, reversible FLIP ranking, Watch Here handoff timing, Swatch Book dyeing,
// play-once Dolly macro clips, and a lazy WebGL pressed-wool felt nap canvas.
(function () {
  "use strict";
  var docEl = document.documentElement;
  var reducedMotionQuery = window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)");

  function reducedMotion() {
    return Boolean((reducedMotionQuery && reducedMotionQuery.matches) || docEl.hasAttribute("data-instant"));
  }

  function announce(message) {
    var live = document.getElementById("live");
    if (!live) return;
    live.textContent = "";
    window.setTimeout(function () {
      live.textContent = message;
    }, 30);
  }

  // ---- 5-Dye Swatch Book controller (with dark-room dip for far-hue shifts) ------------
  var DYE_HEX = {
    oxblood: { withRgb: [92, 20, 32], sheenRgb: [122, 30, 46], deepRgb: [36, 7, 13] },
    ochre: { withRgb: [143, 86, 20], sheenRgb: [179, 110, 30], deepRgb: [62, 34, 6] },
    teal: { withRgb: [26, 82, 99], sheenRgb: [38, 110, 131], deepRgb: [10, 35, 44] },
    bottle: { withRgb: [36, 89, 64], sheenRgb: [51, 121, 88], deepRgb: [15, 43, 31] },
    rust: { withRgb: [138, 50, 28], sheenRgb: [174, 67, 40], deepRgb: [56, 17, 8] },
  };
  var currentDye = "oxblood";
  var userPinnedDye = false;
  var dyeDipTimer = 0;
  var dyeListeners = [];

  function applyDye(nextDye, isUserAction) {
    if (!DYE_HEX[nextDye]) return;
    if (isUserAction) userPinnedDye = true;
    if (nextDye === currentDye) return;

    var prev = currentDye;
    currentDye = nextDye;
    window.clearTimeout(dyeDipTimer);

    var farJump =
      (prev === "oxblood" && (nextDye === "teal" || nextDye === "bottle")) ||
      ((prev === "teal" || prev === "bottle") && (nextDye === "oxblood" || nextDye === "rust"));

    function commit() {
      docEl.removeAttribute("data-dye-dip");
      if (nextDye === "oxblood") docEl.removeAttribute("data-dye");
      else docEl.setAttribute("data-dye", nextDye);
      dyeListeners.forEach(function (fn) {
        fn(nextDye);
      });
    }

    if (farJump && !reducedMotion()) {
      docEl.setAttribute("data-dye-dip", "");
      dyeDipTimer = window.setTimeout(commit, 130);
    } else {
      commit();
    }
  }

  // Subtle ambient beat-based dye shift: Oxblood (hero..sort) -> Warm Ochre (Dune playback..handoff) -> Oxblood (install).
  function initScrollDyeArc() {
    if (typeof window.IntersectionObserver !== "function") return;
    var beats = Array.prototype.slice.call(document.querySelectorAll("[data-beat-dye]"));
    if (!beats.length) return;
    var observer = new window.IntersectionObserver(
      function (entries) {
        if (userPinnedDye) return;
        entries.forEach(function (entry) {
          if (entry.isIntersecting && entry.intersectionRatio >= 0.35) {
            var targetDye = entry.target.getAttribute("data-beat-dye");
            if (targetDye) applyDye(targetDye, false);
          }
        });
      },
      { threshold: [0.35, 0.55] }
    );
    beats.forEach(function (beat) {
      observer.observe(beat);
    });
  }

  // ---- Reusable FLIP helper (interruptible Web Animations API, zero layout thrash) -----
  function flipReorder(container, orderedNodes, staggerMs) {
    var firstRects = new Map();
    orderedNodes.forEach(function (node) {
      firstRects.set(node, node.getBoundingClientRect());
    });
    orderedNodes.forEach(function (node) {
      container.appendChild(node);
    });
    if (reducedMotion() || typeof Element.prototype.animate !== "function") return;
    orderedNodes.forEach(function (node, idx) {
      var first = firstRects.get(node);
      var last = node.getBoundingClientRect();
      var dx = first.left - last.left;
      var dy = first.top - last.top;
      if (Math.abs(dx) < 0.5 && Math.abs(dy) < 0.5) return;
      node.animate(
        [
          { transform: "translate(" + dx + "px, " + dy + "px)" },
          { transform: "translate(0px, 0px)" },
        ],
        {
          duration: 280,
          delay: Math.min(idx * (staggerMs || 0), 180),
          easing: "cubic-bezier(0.22, 1, 0.36, 1)",
          fill: "backwards",
        }
      );
    });
  }

  // ---- Beat 1: Interactive Velvet TV Poster Wall ---------------------------------------
  function initHeroWall() {
    var shell = document.querySelector("[data-hero-wall]");
    if (!shell) return;
    var posters = Array.prototype.slice.call(shell.querySelectorAll("[data-hero-poster]"));
    var backdrops = Array.prototype.slice.call(shell.querySelectorAll("[data-hero-backdrop]"));
    var titleEl = shell.querySelector("[data-hero-film-title]");
    var yearEl = shell.querySelector("[data-hero-film-year]");
    var certEl = shell.querySelector("[data-hero-film-cert]");
    var runtimeEl = shell.querySelector("[data-hero-film-runtime]");
    var endsEl = shell.querySelector("[data-hero-film-ends]");
    var synopsisEl = shell.querySelector("[data-hero-film-synopsis]");
    var hintEl = shell.querySelector("[data-hero-source-hint]");
    if (!posters.length) return;

    var activeIndex = 0;

    function selectPoster(index, moveFocus) {
      var next = (index + posters.length) % posters.length;
      activeIndex = next;
      var target = posters[next];
      posters.forEach(function (btn, i) {
        var on = i === next;
        btn.classList.toggle("is-focused", on);
        btn.setAttribute("aria-selected", on ? "true" : "false");
        btn.tabIndex = on ? 0 : -1;
      });
      backdrops.forEach(function (img, i) {
        img.classList.toggle("is-active", i === next);
      });
      if (titleEl) titleEl.textContent = target.getAttribute("data-title") || "";
      if (yearEl) yearEl.textContent = target.getAttribute("data-year") || "";
      if (certEl) certEl.textContent = target.getAttribute("data-cert") || "";
      if (runtimeEl) runtimeEl.textContent = target.getAttribute("data-runtime") || "";
      if (endsEl) endsEl.textContent = target.getAttribute("data-ends") || "";
      if (synopsisEl) synopsisEl.textContent = target.getAttribute("data-synopsis") || "";
      if (hintEl) hintEl.textContent = (target.getAttribute("data-sources") || "5") + " copies ready";
      if (moveFocus) target.focus();
    }

    posters.forEach(function (btn, index) {
      btn.tabIndex = index === 0 ? 0 : -1;
      btn.addEventListener("click", function () {
        if (index === activeIndex) {
          var sortSection = document.getElementById("the-sort");
          if (sortSection) sortSection.scrollIntoView({ behavior: reducedMotion() ? "auto" : "smooth" });
        } else {
          selectPoster(index, false);
        }
      });
      btn.addEventListener("keydown", function (event) {
        if (event.key === "ArrowRight") {
          event.preventDefault();
          selectPoster(activeIndex + 1, true);
        } else if (event.key === "ArrowLeft") {
          event.preventDefault();
          selectPoster(activeIndex - 1, true);
        } else if (event.key === "Home") {
          event.preventDefault();
          selectPoster(0, true);
        } else if (event.key === "End") {
          event.preventDefault();
          selectPoster(posters.length - 1, true);
        } else if (event.key === "Enter" || event.key === " ") {
          event.preventDefault();
          var sortSection = document.getElementById("the-sort");
          if (sortSection) sortSection.scrollIntoView({ behavior: "auto" });
        }
      });
    });
  }

  // ---- Beat 2: Catalog Convergence (3 Scattered Worlds -> 1 Unified Wall) --------------
  function initConverge() {
    var root = document.querySelector("[data-converge]");
    if (!root) return;
    var buttons = Array.prototype.slice.call(root.querySelectorAll("[data-converge-btn]"));
    var status = root.querySelector("[data-converge-status]");
    var hasAutoPlayed = false;

    function setState(state, shouldAnnounce) {
      root.setAttribute("data-state", state);
      buttons.forEach(function (btn) {
        var on = btn.getAttribute("data-converge-btn") === state;
        btn.classList.toggle("is-active", on);
        btn.setAttribute("aria-pressed", on ? "true" : "false");
      });
      if (status) {
        status.textContent =
          state === "fragmented"
            ? "3 separate apps · Dune duplicated across NAS, TMDb & addons"
            : "3 duplicate Dune entries merged · 6 unified shelves ready";
      }
      if (shouldAnnounce && status) announce(status.textContent);
    }

    buttons.forEach(function (btn) {
      btn.addEventListener("click", function () {
        hasAutoPlayed = true;
        setState(btn.getAttribute("data-converge-btn"), true);
      });
    });

    // On first scroll into view, briefly show the fragmented silos then converge cleanly into 1 wall.
    if (!reducedMotion() && typeof window.IntersectionObserver === "function") {
      setState("fragmented", false);
      var observer = new window.IntersectionObserver(
        function (entries) {
          entries.forEach(function (entry) {
            if (entry.isIntersecting && !hasAutoPlayed) {
              hasAutoPlayed = true;
              window.setTimeout(function () {
                setState("unified", false);
              }, 750);
              observer.disconnect();
            }
          });
        },
        { threshold: 0.45 }
      );
      observer.observe(root);
    }
  }

  // ---- Beat 3: The Sort — Real Ranker FLIP + Filename-vs-Truth Discovery ---------------
  var ROOM_META = {
    optical: {
      label: "Living room (Optical S/PDIF · DV Profile 8 / HDR10)",
      calloutVerified:
        "The top copy’s filename only mentions TrueHD 7.1, which looks heavy for optical—until Velvet checks inside the file and finds a clean embedded DD 5.1 track. Uncheck “File header check” above to watch it drop.",
      calloutRaw:
        "Without checking inside the file, Velvet plays it safe: the TrueHD 7.1 copy drops to #4 (Heavy for optical) and the AC-3 5.1 DV Profile 8 copy rises to #1.",
    },
    earc: {
      label: "Cinema room (HDMI eARC · Lossless TrueHD 7.1 · DV P8)",
      calloutVerified:
        "HDMI eARC passes lossless TrueHD 7.1 cleanly, so the 63.7 GB Remux wins #1—while the 74.2 GB DV Profile 7 FEL copy stays demoted because Android TV drops its enhancement layer.",
      calloutRaw:
        "HDMI eARC passes lossless TrueHD 7.1 cleanly, so the 63.7 GB Remux wins #1—while the 74.2 GB DV Profile 7 FEL copy stays demoted.",
    },
    speakers: {
      label: "Bedroom (Modest stick · TV stereo speakers)",
      calloutVerified:
        "On a modest stick and TV speakers, giant remux files lose to lightweight 4K HEVC streams that start immediately without choking Wi-Fi or decoding.",
      calloutRaw:
        "On a modest stick and TV speakers, giant remux files lose to lightweight 4K HEVC streams that start immediately.",
    },
  };

  function initTheSort() {
    var stage = document.querySelector("[data-sort-stage]");
    if (!stage) return;
    var roomBtns = Array.prototype.slice.call(stage.querySelectorAll("[data-sort-room]"));
    var viewBtns = Array.prototype.slice.call(stage.querySelectorAll("[data-sort-view]"));
    var truthBox = stage.querySelector("[data-sort-truth]");
    var list = stage.querySelector("[data-sort-list]");
    var rows = Array.prototype.slice.call(stage.querySelectorAll("[data-sort-row]"));
    var roomSummary = stage.querySelector("[data-sort-room-summary]");
    var calloutText = stage.querySelector("[data-sort-callout-text]");
    var playBtn = stage.querySelector("[data-sort-play]");
    if (!list || !rows.length) return;

    var currentRoom = "optical";
    var currentView = "ranked";
    var verifiedOn = truthBox ? truthBox.checked : true;

    function keySuffix() {
      if (currentRoom === "optical") return verifiedOn ? "optical-verified" : "optical-raw";
      return currentRoom;
    }

    function updateSort(shouldAnnounce) {
      stage.setAttribute("data-room", currentRoom);
      stage.setAttribute("data-view", currentView);
      stage.setAttribute("data-truth", verifiedOn ? "verified" : "raw");

      var suffix = keySuffix();
      var sorted = rows.slice().sort(function (a, b) {
        return Number(a.getAttribute("data-rank-" + suffix)) - Number(b.getAttribute("data-rank-" + suffix));
      });

      sorted.forEach(function (row, idx) {
        row.classList.toggle("is-top", idx === 0);
        var verdict = row.getAttribute("data-verdict-" + suffix) || "";
        var tone = row.getAttribute("data-tone-" + suffix) || "unverified";
        var summary = row.getAttribute("data-summary-" + suffix) || "";
        var hasVerified = row.getAttribute("data-has-verified") === "true";
        var specsEl = row.querySelector("[data-sort-specs]");
        var whyEl = row.querySelector("[data-sort-why]");
        var verdictEl = row.querySelector("[data-sort-verdict]");
        if (specsEl) {
          specsEl.textContent =
            verifiedOn && hasVerified
              ? row.getAttribute("data-chips-verified")
              : row.getAttribute("data-chips-raw");
        }
        if (whyEl) whyEl.textContent = summary;
        if (verdictEl) {
          verdictEl.textContent = verdict;
          verdictEl.setAttribute("data-tone", tone);
        }
      });

      flipReorder(list, sorted, 45);

      var meta = ROOM_META[currentRoom];
      if (roomSummary && meta) roomSummary.textContent = meta.label;
      if (calloutText && meta) {
        calloutText.textContent = verifiedOn ? meta.calloutVerified : meta.calloutRaw;
      }

      if (shouldAnnounce) {
        var topVerdict = sorted[0].getAttribute("data-verdict-" + suffix) || "";
        announce("Top pick updated for " + currentRoom + ": " + topVerdict + ".");
      }
    }

    roomBtns.forEach(function (btn, index) {
      btn.addEventListener("click", function () {
        currentRoom = btn.getAttribute("data-sort-room") || "optical";
        roomBtns.forEach(function (other) {
          var on = other === btn;
          other.classList.toggle("is-active", on);
          other.setAttribute("aria-checked", on ? "true" : "false");
        });
        updateSort(true);
      });
      btn.addEventListener("keydown", function (event) {
        var next = null;
        if (event.key === "ArrowRight") next = roomBtns[(index + 1) % roomBtns.length];
        else if (event.key === "ArrowLeft") next = roomBtns[(index - 1 + roomBtns.length) % roomBtns.length];
        if (next) {
          event.preventDefault();
          next.click();
          next.focus();
        }
      });
    });

    viewBtns.forEach(function (btn) {
      btn.addEventListener("click", function () {
        currentView = btn.getAttribute("data-sort-view") || "ranked";
        viewBtns.forEach(function (other) {
          var on = other === btn;
          other.classList.toggle("is-active", on);
          other.setAttribute("aria-pressed", on ? "true" : "false");
        });
        stage.setAttribute("data-view", currentView);
      });
    });

    if (truthBox) {
      truthBox.addEventListener("change", function () {
        verifiedOn = truthBox.checked;
        updateSort(true);
      });
    }

    if (playBtn) {
      playBtn.addEventListener("click", function () {
        applyDye("ochre", false);
      });
    }
  }

  // ---- Beat 4: Living-Room Craft (Projection Glass + OSD Lift + House Lights) ----------
  function initCinemaStage() {
    var stage = document.querySelector("[data-cinema-stage]");
    if (!stage) return;
    var subBtns = Array.prototype.slice.call(stage.querySelectorAll("[data-sub-btn]"));
    var osdBtn = stage.querySelector("[data-osd-toggle]");
    var houseBtn = stage.querySelector("[data-house-toggle]");
    var frame = stage.querySelector(".cinema-frame");

    function setOsd(on) {
      stage.setAttribute("data-osd", on ? "on" : "off");
      if (osdBtn) {
        osdBtn.classList.toggle("is-active", on);
        osdBtn.setAttribute("aria-pressed", on ? "true" : "false");
      }
      if (on) setHouse(false);
    }

    function setHouse(on) {
      stage.setAttribute("data-house", on ? "on" : "off");
      if (houseBtn) {
        houseBtn.classList.toggle("is-active", on);
        houseBtn.setAttribute("aria-pressed", on ? "true" : "false");
      }
      if (on) setOsd(false);
    }

    subBtns.forEach(function (btn) {
      btn.addEventListener("click", function () {
        var style = btn.getAttribute("data-sub-btn") || "glass";
        stage.setAttribute("data-sub-style", style);
        subBtns.forEach(function (other) {
          var on = other === btn;
          other.classList.toggle("is-active", on);
          other.setAttribute("aria-checked", on ? "true" : "false");
        });
        setHouse(false);
      });
    });

    if (osdBtn) {
      osdBtn.addEventListener("click", function () {
        setOsd(stage.getAttribute("data-osd") !== "on");
      });
    }
    if (houseBtn) {
      houseBtn.addEventListener("click", function () {
        setHouse(stage.getAttribute("data-house") !== "on");
      });
    }
    if (frame) {
      frame.addEventListener("click", function () {
        if (stage.getAttribute("data-house") === "on") setHouse(false);
      });
    }
  }

  // ---- Beat 5: Tonight's Screening Plan + Household Profiles & Release Radar -----------
  var PROFILE_NOTES = {
    everyone:
      "Shared living-room queue · Resume Dune: Part Two at 1:10:22 · Household profiles keep separate history, saved titles, and audio preferences.",
    alex:
      "Alex · Optical 5.1 default · Subtitles: English Minimal · Dune: Part Two paused at 1:10:22 · Trakt sync enabled.",
    sam:
      "Sam · Subtitles always on (Glass) · Late-night audio preferred after 10 PM · Own Continue Watching shelf without touching Alex’s episode progress.",
  };

  function initTonight() {
    var stage = document.querySelector("[data-lens-stage]");
    if (stage) {
      var btns = Array.prototype.slice.call(stage.querySelectorAll("[data-lens-btn]"));
      var list = stage.querySelector("[data-lens-list]");
      var rows = Array.prototype.slice.call(stage.querySelectorAll("[data-lens-row]"));

      btns.forEach(function (btn) {
        btn.addEventListener("click", function () {
          var lens = btn.getAttribute("data-lens-btn") || "ends-11";
          stage.setAttribute("data-lens", lens);
          btns.forEach(function (other) {
            var on = other === btn;
            other.classList.toggle("is-active", on);
            other.setAttribute("aria-checked", on ? "true" : "false");
          });

          var matched = [];
          var dimmed = [];
          rows.forEach(function (row) {
            var ok =
              lens === "all" ||
              (lens === "ends-11" && row.getAttribute("data-ends11") === "true") ||
              (lens === "under-95" && row.getAttribute("data-under95") === "true") ||
              (lens === "miniseries" && row.getAttribute("data-miniseries") === "true");
            row.classList.toggle("is-dimmed", !ok);
            if (ok) matched.push(row);
            else dimmed.push(row);
          });
          if (list) flipReorder(list, matched.concat(dimmed), 35);
        });
      });
    }

    var radarStage = document.querySelector("[data-radar-stage]");
    if (radarStage) {
      var profileBtns = Array.prototype.slice.call(radarStage.querySelectorAll("[data-profile-btn]"));
      var readout = radarStage.querySelector("[data-profile-readout]");
      var radarBtn = radarStage.querySelector("[data-radar-toggle]");
      var radarStatus = radarStage.querySelector("[data-radar-status]");

      profileBtns.forEach(function (btn) {
        btn.addEventListener("click", function () {
          var id = btn.getAttribute("data-profile-btn") || "everyone";
          profileBtns.forEach(function (other) {
            var on = other === btn;
            other.classList.toggle("is-active", on);
            other.setAttribute("aria-checked", on ? "true" : "false");
          });
          if (readout && PROFILE_NOTES[id]) readout.textContent = PROFILE_NOTES[id];
        });
      });

      if (radarBtn) {
        radarBtn.addEventListener("click", function () {
          var armed = radarBtn.getAttribute("aria-pressed") !== "true";
          radarBtn.setAttribute("aria-pressed", armed ? "true" : "false");
          radarBtn.classList.toggle("is-active", armed);
          radarBtn.textContent = armed ? "Radar on" : "Radar off";
          if (radarStatus) {
            radarStatus.textContent = armed
              ? "Watching for a verified copy that plays cleanly on Living Room TV. Appears in Newly Ready once confirmed—saving a title alone leaves Radar off."
              : "Radar is off for Dune: Messiah. Saved titles stay quiet in your list until you explicitly turn Radar on.";
          }
        });
      }
    }
  }

  // ---- Beat 6: Watch Here Handoff Protocol + 5-Dye Swatch Book -------------------------
  function initHandoff() {
    var stage = document.querySelector("[data-handoff-stage]");
    if (!stage) return;
    var actionBtn = stage.querySelector("[data-handoff-action]");
    var confirmBox = stage.querySelector("[data-handoff-confirm]");
    var commitBtn = stage.querySelector("[data-handoff-commit]");
    var cancelBtn = stage.querySelector("[data-handoff-cancel]");
    var bedsideBox = stage.querySelector("[data-handoff-bedside]");
    var returnBtn = stage.querySelector("[data-handoff-return]");
    var tvBadge = stage.querySelector("[data-tv-state-badge]");
    var phoneBadge = stage.querySelector("[data-phone-state-badge]");
    var phoneSpec = stage.querySelector("[data-phone-spec]");
    var explainer = stage.querySelector("[data-handoff-explainer]");
    var nightBtn = stage.querySelector("[data-nightmix-toggle]");
    var sleepBtns = Array.prototype.slice.call(stage.querySelectorAll("[data-sleep-btn]"));
    var bedsideNote = stage.querySelector("[data-bedside-note]");
    var handoffTimer = 0;

    function resetToTv() {
      window.clearTimeout(handoffTimer);
      stage.setAttribute("data-handoff", "tv");
      if (confirmBox) confirmBox.hidden = true;
      if (bedsideBox) bedsideBox.hidden = true;
      if (actionBtn) actionBtn.hidden = false;
      if (tvBadge) tvBadge.textContent = "Playing · 1:10:22";
      if (phoneBadge) phoneBadge.textContent = "Companion Remote";
      if (phoneSpec) phoneSpec.textContent = "Living Room · 1:10:22 · Ends at 11:28 PM";
      if (explainer) {
        explainer.textContent =
          "Step through the real handoff: tap This phone, confirm Watch here, and watch the TV stay live until the phone catches the stream five seconds earlier.";
      }
    }

    if (actionBtn) {
      actionBtn.addEventListener("click", function () {
        if (confirmBox) confirmBox.hidden = false;
        actionBtn.hidden = true;
        if (explainer) {
          explainer.textContent =
            "Staged confirmation: brushing the tab bar never pauses the living room by accident.";
        }
      });
    }

    if (cancelBtn) {
      cancelBtn.addEventListener("click", resetToTv);
    }

    if (commitBtn) {
      commitBtn.addEventListener("click", function () {
        if (confirmBox) confirmBox.hidden = true;
        if (bedsideBox) bedsideBox.hidden = false;
        if (phoneBadge) phoneBadge.textContent = "Catching stream · 1:10:17";
        if (phoneSpec) phoneSpec.textContent = "This phone · −5s overlap · Original video";
        if (explainer) {
          explainer.textContent =
            "Phone starts at 1:10:17 (−5s). The living-room TV stays running until your phone renders its first frame…";
        }
        window.clearTimeout(handoffTimer);
        handoffTimer = window.setTimeout(
          function () {
            stage.setAttribute("data-handoff", "phone");
            if (tvBadge) tvBadge.textContent = "Paused · Handed off";
            if (phoneBadge) phoneBadge.textContent = "Playing · 1:10:17";
            if (explainer) {
              explainer.textContent =
                "First frame landed on your phone—now the TV pauses cleanly. Late-night audio and Sleep timer stay one tap away.";
            }
            announce("Playback handed off to your phone at 1:10:17; living room TV paused.");
          },
          reducedMotion() ? 60 : 420
        );
      });
    }

    if (returnBtn) {
      returnBtn.addEventListener("click", function () {
        resetToTv();
        announce("Playback sent back to Living Room TV.");
      });
    }

    var nightOn = true;
    var sleepVal = "30m";
    function updateBedsideNote() {
      if (!bedsideNote) return;
      var audioCopy = nightOn
        ? "Late-night audio softens explosions and lifts voices."
        : "Standard stereo audio active.";
      var sleepCopy =
        sleepVal === "off"
          ? "Sleep timer off."
          : "Sleep pauses after " + sleepVal + " without marking watched—Doze Rewind takes you right back.";
      bedsideNote.textContent = audioCopy + " " + sleepCopy;
    }

    if (nightBtn) {
      nightBtn.addEventListener("click", function () {
        nightOn = !nightOn;
        nightBtn.classList.toggle("is-active", nightOn);
        nightBtn.setAttribute("aria-pressed", nightOn ? "true" : "false");
        nightBtn.textContent = nightOn ? "Late-night audio · On" : "Late-night audio · Off";
        updateBedsideNote();
      });
    }

    sleepBtns.forEach(function (btn) {
      btn.addEventListener("click", function () {
        sleepVal = btn.getAttribute("data-sleep-btn") || "off";
        sleepBtns.forEach(function (other) {
          var on = other === btn;
          other.classList.toggle("is-active", on);
          other.setAttribute("aria-pressed", on ? "true" : "false");
        });
        updateBedsideNote();
      });
    });
  }

  function initSwatchBook() {
    var stage = document.querySelector("[data-swatch-stage]");
    if (!stage) return;
    var btns = Array.prototype.slice.call(stage.querySelectorAll("[data-swatch-btn]"));
    var imgs = Array.prototype.slice.call(stage.querySelectorAll("[data-swatch-img]"));
    var readout = stage.querySelector("[data-swatch-readout]");

    function selectSwatch(btn, userTriggered) {
      var dye = btn.getAttribute("data-swatch-btn") || "oxblood";
      btns.forEach(function (other) {
        var on = other === btn;
        other.classList.toggle("is-active", on);
        other.setAttribute("aria-checked", on ? "true" : "false");
      });
      imgs.forEach(function (img) {
        img.classList.toggle("is-active", img.getAttribute("data-swatch-img") === dye);
      });
      if (readout) {
        var name = btn.getAttribute("data-swatch-name") || "";
        var film = btn.getAttribute("data-swatch-film") || "";
        var note = btn.getAttribute("data-swatch-note") || "";
        readout.textContent = name + " · " + film + " — " + note;
      }
      applyDye(dye, userTriggered);
    }

    btns.forEach(function (btn, index) {
      btn.addEventListener("click", function () {
        selectSwatch(btn, true);
      });
      btn.addEventListener("keydown", function (event) {
        var next = null;
        if (event.key === "ArrowRight") next = btns[(index + 1) % btns.length];
        else if (event.key === "ArrowLeft") next = btns[(index - 1 + btns.length) % btns.length];
        if (next) {
          event.preventDefault();
          selectSwatch(next, true);
          next.focus();
        }
      });
    });
  }

  // ---- Dolly Macro Clips (play once on scroll into view, Replay button, reduced-motion safe)
  function initDollyClips() {
    var cards = Array.prototype.slice.call(document.querySelectorAll("[data-dolly-card]"));
    if (!cards.length) return;
    var saveData = Boolean(window.navigator.connection && window.navigator.connection.saveData);

    cards.forEach(function (card) {
      var video = card.querySelector("[data-dolly-video]");
      var replay = card.querySelector("[data-dolly-replay]");
      if (!video) return;

      var playedOnce = false;

      if (replay) {
        replay.hidden = false;
        replay.textContent = reducedMotion() || saveData ? "Play macro" : "Replay macro";
        replay.addEventListener("click", function () {
          video.currentTime = 0;
          var p = video.play();
          if (p && typeof p.catch === "function") p.catch(function () {});
        });
      }

      if (reducedMotion() || saveData || typeof window.IntersectionObserver !== "function") return;

      var observer = new window.IntersectionObserver(
        function (entries) {
          entries.forEach(function (entry) {
            if (entry.isIntersecting && !playedOnce) {
              playedOnce = true;
              var p = video.play();
              if (p && typeof p.catch === "function") p.catch(function () {});
              observer.disconnect();
            }
          });
        },
        { threshold: 0.45 }
      );
      observer.observe(card);
    });
  }

  // ---- Closing Nap x Oxblood WebGL Pressed Wool Felt Canvas ----------------------------
  // Faithfully ports Velvet TV's shaders.zig pressed wool felt grain + interactive nap brushing.
  // Renders only while pointer/touch brushes or relaxes (0% idle GPU).
  function initFeltCanvas() {
    if (reducedMotion()) return;
    var band = document.querySelector("[data-felt-band]");
    var canvas = band && band.querySelector("[data-felt-canvas]");
    if (!band || !canvas) return;

    var started = false;
    function bootWebGL() {
      if (started) return;
      started = true;
      var gl = canvas.getContext("webgl", { alpha: false, antialias: false, depth: false, powerPreference: "low-power" });
      if (!gl) return;

      var vsSrc =
        "attribute vec2 aPos; void main() { gl_Position = vec4(aPos, 0.0, 1.0); }";
      var fsSrc = [
        "precision highp float;",
        "uniform vec2 uRes;",
        "uniform vec3 uBase;",
        "uniform vec3 uSheen;",
        "uniform vec3 uDeep;",
        "uniform vec2 uBrush;",
        "uniform vec2 uVel;",
        "uniform float uBrushAmt;",
        "const vec3 LAMP = vec3(0.9137, 0.8549, 0.7333);",
        "float feltHash(vec2 p) {",
        "  vec3 q = fract(vec3(p.xyx) * 0.1031);",
        "  q += dot(q, q.yzx + 33.33);",
        "  return fract((q.x + q.y) * q.z);",
        "}",
        "float feltNoise(vec2 p) {",
        "  vec2 i = floor(p);",
        "  vec2 f = fract(p);",
        "  vec2 u = f * f * (3.0 - 2.0 * f);",
        "  float a = feltHash(i);",
        "  float b = feltHash(i + vec2(1.0, 0.0));",
        "  float c = feltHash(i + vec2(0.0, 1.0));",
        "  float d = feltHash(i + vec2(1.0, 1.0));",
        "  return mix(mix(a, b, u.x), mix(c, d, u.x), u.y) * 2.0 - 1.0;",
        "}",
        "void main() {",
        "  vec2 px = gl_FragCoord.xy;",
        "  vec2 uv = px / max(uRes, vec2(1.0));",
        "  float diag = smoothstep(0.0, 1.0, uv.x * 0.72 + (1.0 - uv.y) * 0.48);",
        "  vec3 col = mix(uBase, mix(uBase, uDeep, 0.52), diag);",
        "  vec2 fp = px * 0.56;",
        "  float depth = feltNoise(fp * 0.032 + vec2(2.4, -6.1)) * 0.22;",
        "  float tuftMed = feltNoise(fp * 0.54 + vec2(3.1, 7.4));",
        "  float tuftFine = feltNoise(fp * 1.12 - vec2(11.2, -4.7));",
        "  float tuftMicro = feltNoise(fp * 1.68 + vec2(19.7, -8.3));",
        "  float fA = 1.0 - abs(feltNoise(vec2(fp.x * 0.42 + fp.y * 0.28, -fp.x * 0.28 + fp.y * 1.12)));",
        "  float fB = 1.0 - abs(feltNoise(vec2(fp.x * 0.31 - fp.y * 0.44 + 9.2, fp.x * 1.02 + fp.y * 0.25)));",
        "  float matted = (pow(fA, 4.0) + pow(fB, 4.0) - 0.35) * 0.26;",
        "  float dist = length((uv - uBrush) * vec2(uRes.x / max(uRes.y, 1.0), 1.0));",
        "  float stroke = exp(-dist * dist * 16.0) * uBrushAmt;",
        "  float dirBias = dot(normalize(uVel + vec2(0.001, 0.001)), vec2(0.707, -0.707));",
        "  float sig = depth + tuftMed * 0.30 + tuftFine * 0.34 + tuftMicro * 0.22 + matted + stroke * (0.48 + dirBias * 0.36);",
        "  if (sig > 0.0) col = mix(col, uSheen, clamp(sig * 0.28, 0.0, 0.65));",
        "  else col = mix(col, uDeep, clamp(-sig * 0.28, 0.0, 0.65));",
        "  float crest = max(0.0, tuftFine * 0.55 + tuftMicro * 0.45 - 0.48) * 1.35;",
        "  col = mix(col, LAMP, clamp(crest * 0.04 + stroke * 0.055, 0.0, 0.14));",
        "  gl_FragColor = vec4(col, 1.0);",
        "}",
      ].join("\n");

      function compile(type, src) {
        var s = gl.createShader(type);
        gl.shaderSource(s, src);
        gl.compileShader(s);
        return gl.getShaderParameter(s, gl.COMPILE_STATUS) ? s : null;
      }
      var vs = compile(gl.VERTEX_SHADER, vsSrc);
      var fs = compile(gl.FRAGMENT_SHADER, fsSrc);
      if (!vs || !fs) return;
      var prog = gl.createProgram();
      gl.attachShader(prog, vs);
      gl.attachShader(prog, fs);
      gl.linkProgram(prog);
      if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) return;
      gl.useProgram(prog);

      var buf = gl.createBuffer();
      gl.bindBuffer(gl.ARRAY_BUFFER, buf);
      gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, -1, 1, 1, 1]), gl.STATIC_DRAW);
      var loc = gl.getAttribLocation(prog, "aPos");
      gl.enableVertexAttribArray(loc);
      gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);

      var uRes = gl.getUniformLocation(prog, "uRes");
      var uBase = gl.getUniformLocation(prog, "uBase");
      var uSheen = gl.getUniformLocation(prog, "uSheen");
      var uDeep = gl.getUniformLocation(prog, "uDeep");
      var uBrush = gl.getUniformLocation(prog, "uBrush");
      var uVel = gl.getUniformLocation(prog, "uVel");
      var uBrushAmt = gl.getUniformLocation(prog, "uBrushAmt");

      var brushX = 0.5;
      var brushY = 0.5;
      var velX = 1;
      var velY = 0;
      var brushAmt = 0;
      var raf = 0;

      function resize() {
        var dpr = Math.min(window.devicePixelRatio || 1, 1.5);
        var w = Math.max(1, Math.floor(band.clientWidth * dpr));
        var h = Math.max(1, Math.floor(band.clientHeight * dpr));
        if (canvas.width !== w || canvas.height !== h) {
          canvas.width = w;
          canvas.height = h;
          gl.viewport(0, 0, w, h);
        }
      }

      function draw() {
        raf = 0;
        resize();
        var pal = DYE_HEX[currentDye] || DYE_HEX.oxblood;
        gl.uniform2f(uRes, canvas.width, canvas.height);
        gl.uniform3f(uBase, pal.withRgb[0] / 255, pal.withRgb[1] / 255, pal.withRgb[2] / 255);
        gl.uniform3f(uSheen, pal.sheenRgb[0] / 255, pal.sheenRgb[1] / 255, pal.sheenRgb[2] / 255);
        gl.uniform3f(uDeep, pal.deepRgb[0] / 255, pal.deepRgb[1] / 255, pal.deepRgb[2] / 255);
        gl.uniform2f(uBrush, brushX, brushY);
        gl.uniform2f(uVel, velX, velY);
        gl.uniform1f(uBrushAmt, brushAmt);
        gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);

        if (brushAmt > 0.008) {
          brushAmt *= 0.94;
          raf = window.requestAnimationFrame(draw);
        } else {
          brushAmt = 0;
        }
      }

      function schedule() {
        if (!raf) raf = window.requestAnimationFrame(draw);
      }

      band.addEventListener("pointermove", function (event) {
        var rect = band.getBoundingClientRect();
        if (!rect.width || !rect.height) return;
        var nx = (event.clientX - rect.left) / rect.width;
        var ny = 1.0 - (event.clientY - rect.top) / rect.height;
        velX = nx - brushX;
        velY = ny - brushY;
        brushX = nx;
        brushY = ny;
        brushAmt = Math.min(1, brushAmt + 0.35);
        schedule();
      });

      dyeListeners.push(schedule);
      window.addEventListener("resize", schedule);
      schedule();
    }

    if (typeof window.IntersectionObserver === "function") {
      var observer = new window.IntersectionObserver(
        function (entries) {
          if (entries.some(function (e) { return e.isIntersecting; })) {
            bootWebGL();
            observer.disconnect();
          }
        },
        { rootMargin: "240px" }
      );
      observer.observe(band);
    } else {
      bootWebGL();
    }
  }

  document.addEventListener("DOMContentLoaded", function () {
    initHeroWall();
    initConverge();
    initTheSort();
    initCinemaStage();
    initTonight();
    initHandoff();
    initSwatchBook();
    initDollyClips();
    initScrollDyeArc();
    initFeltCanvas();
  });
})();
