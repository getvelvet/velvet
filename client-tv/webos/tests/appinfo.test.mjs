import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const appinfoPath = path.resolve(__dirname, "../appinfo.json");

test("webOS appinfo.json keeps handlesRelaunch false so relaunch brings Velvet to foreground (#185)", () => {
  const appinfo = JSON.parse(fs.readFileSync(appinfoPath, "utf8"));
  assert.equal(appinfo.id, "tv.getvelvet");
  // With handlesRelaunch: true, webOS leaves Home in the foreground unless
  // webOSRelaunch calls PalmSystem.activate(). Setting false lets the webOS
  // shell activate the app window natively while visibilitychange handles
  // reconnect and redraw.
  assert.equal(appinfo.handlesRelaunch, false);
  assert.equal(appinfo.disableBackHistoryAPI, true);
  assert.equal(appinfo.bgColor, "#0A0908");
  assert.equal(appinfo.iconColor, "#5C1420");
});
