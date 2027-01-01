// The Clay CpuDriver consumes this same clock, fixture, key/repeat trace and checkpoint file.
import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import test from "node:test";

import ABI from "../../web-shell/js/abi_layout.js";
import coreHost from "../../web-shell/js/core-host.js";

const recordings = JSON.parse(readFileSync(new URL("../../engine/src/dpad_journeys.json", import.meta.url)));
const wasmUrl = [
  new URL("../../web-shell/wasm/velvet_core.wasm", import.meta.url),
  new URL("../../engine/zig-out/web/velvet_core.wasm", import.meta.url),
].find((u) => existsSync(u));
if (!wasmUrl) {
  throw new Error("Missing velvet_core.wasm. Build it first with: (cd client-tv/engine && zig build wasm)");
}
const wasm = readFileSync(wasmUrl);
const allRegions = (1 << ABI.REGION_COUNT) - 1;
const enumName = (table, value) => {
  const name = Object.keys(table).find(key => table[key] === value);
  assert.ok(name, `unrecognized ABI enum value ${value}`);
  return name;
};

function focusedId(host, snapshot, zone, section) {
  const index = host.u32("focused_index");
  switch (zone) {
    case "content_grid":
      if (section === "settings") return "settings.row." + snapshot.settings.rows[snapshot.settings.row_idx].id;
      return "browse.item." + index;
    case "top_tabs":
      return "browse.tab." + enumName(ABI.FilterTab, host.u32("tab"));
    case "drawer":
      return "drawer." + enumName(ABI.Section, snapshot.chrome.drawer_items[host.u32("drawer_idx")].id);
    case "source_picker":
      return "picker.source." + snapshot.picker.selected_idx;
    case "settings_tabs":
      return "settings.tab." + enumName(ABI.SettingsTab, snapshot.settings.tab);
    case "settings_options": {
      const row = snapshot.settings.rows[snapshot.settings.row_idx];
      assert.equal(typeof snapshot.settings.option_idx, "number");
      return `settings.option.${row.id}.${snapshot.settings.option_idx}`;
    }
    case "pairing_modal":
      return ["pairing.reload", "pairing.close"][snapshot.overlays.pairing.action_idx];
    case "detail_actions":
      return "detail.action." + snapshot.detail.actions[snapshot.detail.action_idx].id;
    case "detail_connections":
      return "detail.connection." + snapshot.detail.conn_idx;
    case "wall_grid":
      return snapshot.wall.items[snapshot.wall.focus_idx] ? "wall.item." + snapshot.wall.focus_idx : null;
    case "series_seasons":
      return "series.season." + snapshot.series.seasons[snapshot.series.season_idx].number;
    case "series_episodes": {
      const episode = snapshot.series.episodes[snapshot.series.episode_idx];
      return episode ? `series.episode.${episode.season}.${episode.episode}` : null;
    }
    case "playback_osd": {
      if (!(host.u32("playback_flags") & 4)) return null;
      return "osd." + ["scrub", "play_pause", "subtitles", "audio", "sources", "stop", "chapters", "watching"][host.u32("osd_control")];
    }
    case "playback_rail_list":
      return `rail.${["subtitles", "audio", "style", "picture"][snapshot.playback.rail_tab]}.${snapshot.playback.rail_idx}`;
    case "search_keyboard":
      return "search.key." + snapshot.search.key_idx;
    case "search_results":
      return "search.item." + index;
    default:
      assert.fail(`no focus mapping for zone ${zone}`);
  }
}

function modalOwner(snapshot) {
  if (snapshot.picker) return "picker";
  if (snapshot.overlays.pairing) return "pairing";
  if (snapshot.overlays.resume) return "resume";
  if (snapshot.playback?.rail_open) return "rail";
  if (snapshot.chrome.drawer_open) return "drawer";
  return null;
}

for (const journey of recordings.journeys) {
  test(`D-pad oracle · ${journey.name}`, async () => {
    const host = new coreHost.CoreHost(ABI, { nowUnix: () => journey.clock, utcOffsetSecs: () => 0 });
    await host.loadFromBytes(wasm, 1); // reduced motion gives stable geometry after one 60 Hz frame
    const fixture = recordings.fixtures[journey.fixture];
    const trace = [];
    let remembered;
    let gen = 0; // of the newest `load_feed`, which its answer hands back
    const clock = new Date(journey.clock * 1000);
    for (const [index, step] of journey.steps.entries()) {
      let actual;
      let owner;
      try {
        const response = index === 0 ? "initial" : step.feed;
        if (response) {
          trace.push("feed(" + response + ")");
          const feed = recordings.feeds[fixture[response]];
          assert.equal(host.feed(ABI.FeedKind[feed.kind], JSON.stringify(feed.payload), feed.kind === "feed" ? gen * 2 : 0), 0);
        } else if (step.playback) {
          trace.push("playback");
          host.setPlaybackClock(true, false, step.playback.position, step.playback.duration);
        } else {
          trace.push(step.key + (step.is_repeat ? "*" : ""));
          assert.ok(Object.hasOwn(ABI.DpadAction, step.key));
          host.dpad(ABI.DpadAction[step.key], step.is_repeat === true);
        }
        host.tick(1 / 60);
        const snapshot = host.readSnapshot(allRegions);
        const section = enumName(ABI.Section, host.u32("section"));
        const screen = enumName(ABI.ScreenMode, host.u32("screen_mode"));
        const zone = enumName(ABI.FocusZone, host.u32("focus_zone"));
        const id = focusedId(host, snapshot, zone, section);
        actual = [section, screen, zone, id ?? "-"].join("/");
        owner = modalOwner(snapshot);
        assert.equal(actual, step.expect, "webOS focus vs shared Clay checkpoint");
        const commands = host.drainCommands();
        gen = commands.filter(c => c.cmd === "load_feed").at(-1)?.gen ?? gen;
        assert.deepEqual(commands, step.commands ?? [], "ordered command payloads");
        if (step.covered) assert.equal(owner, "picker", step.covered + " must be behind the picker");
        if (step.geometry === "remember") remembered = actual;
        if (step.geometry === "restore") {
          assert.equal(owner, null, "grid must regain modal input");
          assert.equal(actual, remembered, "Back must restore the original focus");
        }
        if (step.scrolled) assert.ok(host.f32(step.scrolled) > 0, "held Down must scroll the episode viewport");
        assert.equal(host.u32("clock_hour"), clock.getUTCHours());
        assert.equal(host.u32("clock_minute"), clock.getUTCMinutes());
      } catch (error) {
        throw new Error(
          `webOS D-pad divergence · ${journey.name} fixture=${journey.fixture} clock=${journey.clock} step=${index}\n` +
          `trace (* = repeat): ${trace.join(" ")}\nexpected ${step.expect}\nactual   ${actual ?? "unavailable"}\n` +
          `modal input owner=${owner ?? "none"}, background expected covered=${step.covered ?? "none"}, ` +
          `overlay_mask=${host.u32("overlay_mask")}, viewport=1920x1080, ` +
          `visible_bounds and paint occlusion are resolved in the Clay replay\n${error.message}`, { cause: error }
        );
      }
    }
  });
}

// PIN keypad on the shipped Wasm core: physical digit codes, grid moves, Back,
// auto-submit, and a snapshot that carries counts but never digits.
test("D-pad oracle · PIN keypad (digits 12..21, grid, Back, auto-submit, lockout)", async () => {
  const host = new coreHost.CoreHost(ABI, { nowUnix: () => 1700000000, utcOffsetSecs: () => 0 });
  await host.loadFromBytes(wasm, 1);
  const household = ABI.FocusZone.household;
  const profiles = {
    action: "profiles", ok: true, active_id: "household", parental_pin_configured: true, parental_pin_length: 6,
    profiles: [
      { id: "household", name: "Everyone" },
      { id: "profile:dad", name: "Dad", color: "rust", pin_required: true, pin_length: 4 },
      { id: "profile:robin", name: "Robin", color: "teal", is_kids: true, restricted: true },
    ],
  };
  assert.equal(host.feed(ABI.FeedKind.history_action, JSON.stringify(profiles), 0), 0);
  host.tick(1 / 60);
  // Digits are inert while browsing.
  for (let d = 0; d <= 9; d++) host.dpad(ABI.DpadAction["digit_" + d], false);
  host.tick(1 / 60);
  assert.deepEqual(host.drainCommands(), []);
  assert.equal(host.readSnapshot(allRegions).overlays.pin, null);

  // Open Watching from the drawer, then pick Dad.
  host.dpad(ABI.DpadAction.up, false);
  host.dpad(ABI.DpadAction.left, false);
  host.tick(1 / 60);
  const chrome = host.readSnapshot(allRegions).chrome;
  assert.equal(chrome.drawer_open, true);
  const watching = chrome.drawer_items.findIndex(item => /^Watching/.test(item.label));
  assert.ok(watching >= 0);
  assert.ok(host.pointer(1, ABI.FocusZone.drawer, watching));
  host.tick(1 / 60);
  const rows = host.readSnapshot(allRegions).overlays.choice.rows;
  assert.equal(rows[1].locked, true);
  assert.equal(rows[2].kids, true);
  assert.equal(rows[0].locked, undefined);
  host.dpad(ABI.DpadAction.down, false);
  host.dpad(ABI.DpadAction.select, false);
  host.tick(1 / 60);
  assert.equal(host.u32("focus_zone"), household);
  let { overlays } = host.readSnapshot(allRegions);
  assert.equal(overlays.choice, null);
  assert.deepEqual(
    { title: overlays.pin.title, color: overlays.pin.color, need: overlays.pin.need, entered: overlays.pin.entered, focused: overlays.pin.focused },
    { title: "Enter PIN for Dad", color: "rust", need: 4, entered: 0, focused: 4 },
  );
  assert.deepEqual(host.drainCommands(), []);

  const steps = [
    ["digit_2", 1, 4], ["up", 1, 1], ["left", 1, 0], ["select", 2, 0], ["back", 1, 0],
    ["down", 1, 3], ["down", 1, 6], ["down", 1, 9], ["down", 1, 12], ["up", 1, 10], ["select", 2, 10], ["digit_6", 3, 10],
  ];
  for (const [key, entered, focused] of steps) {
    host.dpad(ABI.DpadAction[key], false);
    host.tick(1 / 60);
    const pin = host.readSnapshot(allRegions).overlays.pin;
    assert.deepEqual([key, pin.entered, pin.focused], [key, entered, focused]);
  }
  host.dpad(ABI.DpadAction.digit_9, true); // Repeats never type.
  host.tick(1 / 60);
  assert.equal(host.readSnapshot(allRegions).overlays.pin.entered, 3);
  host.dpad(ABI.DpadAction.digit_9, false);
  host.tick(1 / 60);
  assert.deepEqual(host.drainCommands(), [{
    cmd: "select_profile", profile_id: "profile:dad", expected_profile_id: "household", stop_playback: false, pin: "2069",
  }]);
  const checking = host.readSnapshot(allRegions);
  assert.equal(checking.overlays.pin.pending, true);
  assert.equal(checking.overlays.pin.entered, 4);
  assert.ok(!JSON.stringify(checking).includes("2069"));

  host.feed(ABI.FeedKind.history_action, JSON.stringify({ action: "profiles", ok: false, pin_error: "invalid", attempts_left: 1 }), 0);
  host.tick(1 / 60);
  overlays = host.readSnapshot(allRegions).overlays;
  assert.equal(overlays.pin.error, "invalid");
  assert.equal(overlays.pin.error_text, "That PIN didn’t match. 1 try left.");
  assert.equal(overlays.pin.entered, 0);

  for (const d of [1, 1, 1, 1]) host.dpad(ABI.DpadAction["digit_" + d], false);
  host.tick(1 / 60);
  assert.equal(host.drainCommands()[0].pin, "1111");
  host.feed(ABI.FeedKind.history_action, JSON.stringify({ action: "profiles", ok: false, pin_error: "locked", retry_after: 2 }), 0);
  host.tick(1 / 60);
  overlays = host.readSnapshot(allRegions).overlays;
  assert.equal(overlays.pin.error, "locked");
  assert.equal(overlays.pin.cooldown_s, 2);
  assert.equal(overlays.pin.focused, 12);
  host.dpad(ABI.DpadAction.up, false);
  host.dpad(ABI.DpadAction.digit_4, false);
  assert.equal(host.pointer(0, household, 4), false);
  host.tick(1 / 60);
  assert.deepEqual([host.readSnapshot(allRegions).overlays.pin.focused, host.readSnapshot(allRegions).overlays.pin.entered], [12, 0]);
  for (let i = 0; i < 9; i++) host.tick(0.25);
  overlays = host.readSnapshot(allRegions).overlays;
  assert.equal(overlays.pin.cooldown_s, 0);
  assert.equal(overlays.pin.error, null);
  host.dpad(ABI.DpadAction.back, false); // Nothing typed: Back closes.
  host.tick(1 / 60);
  assert.equal(host.readSnapshot(allRegions).overlays.pin, null);
  assert.deepEqual(host.drainCommands(), []);
});
