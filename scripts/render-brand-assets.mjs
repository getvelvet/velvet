#!/usr/bin/env node
// Deterministic Pressed-Merino Wool Felt brand & store asset generator for Velvet.
//
// Uses the exact pressed-Merino curved-fiber normal/height/AO atlas, Sony Charlie
// microfiber sheen BRDF, dye-locked subsurface pores, and Quiet Champagne (#E9DABB)
// living-room lamp from site/public/assets/felt.js & client-tv/engine/src/render/shaders.zig
// via headless Chrome WebGL2, then packs macOS .icns via iconutil (when on macOS).
//
// Usage:
//   node scripts/render-brand-assets.mjs

import http from "node:http";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawn, spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(__dirname, "..");

function findChrome() {
  const candidates = [
    process.env.VELVET_CHROME,
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
    "/usr/bin/google-chrome",
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
  ].filter(Boolean);
  for (const p of candidates) {
    if (fs.existsSync(p)) return p;
  }
  throw new Error("Chrome/Chromium binary not found; set VELVET_CHROME=/path/to/chrome");
}

// Canonical outlined Fraunces Soft SemiBold lowercase "velvet" wordmark path
// (matching assets/brand/velvet-wordmark-dark.svg verbatim).
const VELVET_WORDMARK_PATH =
  "M30.32 0.79 L25.65 0.79 Q23.64 0.79 22.29 -0.40 Q20.93 -1.59 19.93 -3.98 L6.25 -37.63 Q5.62 -39.27 5.04 -40.28 Q4.45 -41.29 3.55 -41.71 L2.12 -42.24 Q1.01 -42.93 0.50 -43.62 Q0.00 -44.31 0.00 -45.42 Q0.00 -46.91 0.93 -47.73 Q1.85 -48.55 3.45 -48.55 L24.59 -48.55 Q27.82 -48.55 27.82 -45.42 Q27.82 -44.25 27.11 -43.54 Q26.39 -42.82 25.17 -42.19 L23.64 -41.66 Q21.94 -41.02 21.65 -39.59 Q21.36 -38.16 22.31 -35.62 L33.71 -5.62 L30.26 -5.30 L41.87 -35.72 Q42.77 -38.05 42.35 -39.54 Q41.92 -41.02 40.28 -41.66 L38.58 -42.19 Q37.36 -42.82 36.76 -43.51 Q36.15 -44.20 36.15 -45.42 Q36.15 -46.91 37.07 -47.73 Q38.00 -48.55 39.64 -48.55 L53.00 -48.55 Q54.64 -48.55 55.57 -47.73 Q56.50 -46.91 56.50 -45.42 Q56.50 -44.36 56.02 -43.65 Q55.54 -42.93 54.38 -42.24 L52.95 -41.71 Q52.10 -41.29 51.33 -40.12 Q50.56 -38.95 49.29 -35.88 L36.09 -3.50 Q35.03 -1.06 33.58 -0.13 Q32.12 0.79 30.32 0.79 Z " +
  "M102.08 -31.11 Q102.08 -27.61 100.09 -25.73 Q98.10 -23.85 94.45 -23.85 L64.55 -23.85 L64.55 -29.04 L84.48 -29.04 Q87.72 -29.04 87.72 -32.12 Q87.72 -36.99 85.28 -39.72 Q82.84 -42.45 79.08 -42.45 Q76.00 -42.45 73.62 -40.76 Q71.23 -39.06 69.83 -35.83 Q68.42 -32.59 68.42 -27.93 Q68.42 -18.66 72.85 -13.86 Q77.27 -9.06 84.43 -9.06 Q88.83 -9.06 92.19 -11.00 Q95.56 -12.93 97.41 -15.69 Q98.31 -16.64 98.95 -17.04 Q99.59 -17.44 100.22 -17.38 Q101.02 -17.38 101.57 -16.77 Q102.13 -16.16 102.08 -14.84 Q101.92 -10.71 99.22 -7.05 Q96.51 -3.39 91.74 -1.09 Q86.97 1.22 80.51 1.22 Q72.93 1.22 67.31 -1.93 Q61.69 -5.09 58.64 -10.71 Q55.60 -16.32 55.60 -23.69 Q55.60 -31.11 58.59 -36.99 Q61.59 -42.88 67.31 -46.27 Q73.03 -49.66 81.04 -49.66 Q87.40 -49.66 92.11 -47.22 Q96.83 -44.78 99.45 -40.57 Q102.08 -36.36 102.08 -31.11 Z " +
  "M125.08 -75.15 L125.08 -11.18 Q125.08 -9.06 125.58 -8.19 Q126.09 -7.31 127.04 -6.89 L128.53 -6.41 Q129.59 -5.78 130.17 -5.04 Q130.75 -4.29 130.75 -3.13 Q130.75 -1.64 129.82 -0.82 Q128.90 0.00 127.25 0.00 L108.76 0.00 Q107.17 0.00 106.24 -0.82 Q105.31 -1.64 105.31 -3.13 Q105.31 -4.29 105.87 -5.04 Q106.42 -5.78 107.48 -6.41 L108.97 -6.89 Q109.98 -7.31 110.45 -8.19 Q110.93 -9.06 110.93 -11.18 L110.93 -63.97 Q110.93 -65.77 110.45 -66.54 Q109.98 -67.31 108.97 -67.63 L106.69 -67.84 Q105.63 -68.32 105.07 -68.98 Q104.52 -69.64 104.52 -70.70 Q104.52 -71.87 105.26 -72.69 Q106.00 -73.51 107.64 -74.15 L116.12 -77.27 Q118.08 -78.02 119.38 -78.39 Q120.68 -78.76 121.85 -78.76 Q123.38 -78.76 124.23 -77.78 Q125.08 -76.80 125.08 -75.15 Z " +
  "M159.90 0.79 L155.24 0.79 Q153.22 0.79 151.87 -0.40 Q150.52 -1.59 149.51 -3.98 L135.84 -37.63 Q135.20 -39.27 134.62 -40.28 Q134.04 -41.29 133.14 -41.71 L131.71 -42.24 Q130.59 -42.93 130.09 -43.62 Q129.59 -44.31 129.59 -45.42 Q129.59 -46.91 130.51 -47.73 Q131.44 -48.55 133.03 -48.55 L154.18 -48.55 Q157.41 -48.55 157.41 -45.42 Q157.41 -44.25 156.69 -43.54 Q155.98 -42.82 154.76 -42.19 L153.22 -41.66 Q151.53 -41.02 151.24 -39.59 Q150.94 -38.16 151.90 -35.62 L163.29 -5.62 L159.85 -5.30 L171.45 -35.72 Q172.36 -38.05 171.93 -39.54 Q171.51 -41.02 169.87 -41.66 L168.17 -42.19 Q166.95 -42.82 166.34 -43.51 Q165.73 -44.20 165.73 -45.42 Q165.73 -46.91 166.66 -47.73 Q167.59 -48.55 169.23 -48.55 L182.59 -48.55 Q184.23 -48.55 185.16 -47.73 Q186.08 -46.91 186.08 -45.42 Q186.08 -44.36 185.61 -43.65 Q185.13 -42.93 183.96 -42.24 L182.53 -41.71 Q181.68 -41.29 180.92 -40.12 Q180.15 -38.95 178.88 -35.88 L165.68 -3.50 Q164.62 -1.06 163.16 -0.13 Q161.70 0.79 159.90 0.79 Z " +
  "M231.66 -31.11 Q231.66 -27.61 229.68 -25.73 Q227.69 -23.85 224.03 -23.85 L194.14 -23.85 L194.14 -29.04 L214.07 -29.04 Q217.30 -29.04 217.30 -32.12 Q217.30 -36.99 214.86 -39.72 Q212.42 -42.45 208.66 -42.45 Q205.59 -42.45 203.20 -40.76 Q200.82 -39.06 199.41 -35.83 Q198.01 -32.59 198.01 -27.93 Q198.01 -18.66 202.43 -13.86 Q206.86 -9.06 214.01 -9.06 Q218.41 -9.06 221.78 -11.00 Q225.14 -12.93 227.00 -15.69 Q227.90 -16.64 228.54 -17.04 Q229.17 -17.44 229.81 -17.38 Q230.60 -17.38 231.16 -16.77 Q231.72 -16.16 231.66 -14.84 Q231.50 -10.71 228.80 -7.05 Q226.10 -3.39 221.33 -1.09 Q216.56 1.22 210.09 1.22 Q202.51 1.22 196.89 -1.93 Q191.28 -5.09 188.23 -10.71 Q185.18 -16.32 185.18 -23.69 Q185.18 -31.11 188.18 -36.99 Q191.17 -42.88 196.89 -46.27 Q202.62 -49.66 210.62 -49.66 Q216.98 -49.66 221.70 -47.22 Q226.42 -44.78 229.04 -40.57 Q231.66 -36.36 231.66 -31.11 Z " +
  "M236.86 -41.60 L234.84 -42.03 Q233.68 -42.56 233.17 -43.38 Q232.67 -44.20 232.67 -45.37 Q232.67 -46.75 233.62 -47.65 Q234.58 -48.55 236.17 -48.55 L238.50 -48.55 Q239.56 -48.55 240.41 -49.18 Q241.26 -49.82 242.21 -51.52 L245.28 -57.61 Q246.29 -59.20 247.59 -60.10 Q248.89 -61.00 250.16 -61.00 Q251.64 -61.00 252.57 -60.08 Q253.50 -59.15 253.50 -57.29 L253.50 -15.69 Q253.50 -12.51 254.85 -10.86 Q256.20 -9.22 258.69 -9.22 Q260.18 -9.22 261.24 -9.75 Q262.30 -10.28 263.12 -11.02 Q263.94 -11.77 264.63 -12.30 Q265.32 -12.83 266.01 -12.77 Q266.80 -12.77 267.31 -12.08 Q267.81 -11.39 267.70 -10.02 Q267.65 -7.15 265.74 -4.61 Q263.83 -2.07 260.63 -0.50 Q257.42 1.06 253.45 1.06 Q246.71 1.06 243.06 -2.38 Q239.40 -5.83 239.40 -12.98 L239.40 -37.58 Q239.40 -39.38 238.82 -40.25 Q238.23 -41.13 236.86 -41.60 Z " +
  "M247.83 -41.23 L247.83 -48.55 L264.47 -48.55 Q266.11 -48.55 267.01 -47.83 Q267.91 -47.12 267.91 -45.74 Q267.91 -43.83 266.22 -42.53 Q264.52 -41.23 260.76 -41.23 Z";

const ICONSET_DIR = fs.mkdtempSync(path.join(os.tmpdir(), "velvet-iconset-"));
const MACOS_ICONSET = path.join(ICONSET_DIR, "Velvet.iconset");
fs.mkdirSync(MACOS_ICONSET, { recursive: true });

const JOBS = [
  // 1. Master & Store Icons
  { out: "assets/brand/velvet-icon-1024.png", kind: "icon_full", w: 1024, h: 1024, scale: 0.66, fiber: 1.0, micro: false },
  { out: "assets/brand/velvet-icon-play-512.png", kind: "icon_full", w: 512, h: 512, scale: 0.66, fiber: 0.94, micro: false },
  { out: "assets/brand/velvet-icon-macos-1024.png", kind: "icon_macos", w: 1024, h: 1024, scale: 0.65, fiber: 1.0, micro: false },
  { out: "assets/brand/velvet-play-feature-1024x500.png", kind: "banner", w: 1024, h: 500, fiber: 0.92, lockupFrac: 0.60, hairline: false, palette8: true },
  { out: "assets/brand/velvet-tv-banner-1280x720.png", kind: "banner", w: 1280, h: 720, fiber: 0.94, lockupFrac: 0.62, hairline: false, palette8: true },

  // 2. Android pre-O launcher bitmaps (48 dp), adaptive layers & TV banner
  ...[
    ["mdpi", 48, 0.10],
    ["hdpi", 72, 0.15],
    ["xhdpi", 96, 0.20],
    ["xxhdpi", 144, 0.32],
    ["xxxhdpi", 192, 0.44],
  ].map(([density, size, fiber]) => ({
    out: `client-tv/android/app/src/main/res/mipmap-${density}/ic_launcher.png`,
    kind: "icon_full", w: size, h: size, scale: size < 128 ? 0.70 : 0.66, fiber, micro: size < 128,
  })),
  { out: "client-tv/android/app/src/main/res/drawable-nodpi/ic_velvet_background.png", kind: "adaptive_bg", w: 432, h: 432, fiber: 0.92 },
  { out: "client-tv/android/app/src/main/res/drawable-nodpi/ic_velvet_foreground.png", kind: "adaptive_fg", w: 432, h: 432, scale: 0.56, fiber: 0.85, micro: false },
  { out: "client-tv/android/app/src/main/res/drawable-nodpi/velvet_banner.png", kind: "banner", w: 1280, h: 720, fiber: 0.92, lockupFrac: 0.62, hairline: false, palette8: true },

  // 3. LG webOS TV Launcher Icons
  { out: "client-tv/webos/assets/icon.png", kind: "icon_full", w: 80, h: 80, scale: 0.70, fiber: 0.16, micro: true },
  { out: "client-tv/webos/assets/largeIcon.png", kind: "icon_full", w: 130, h: 130, scale: 0.68, fiber: 0.28, micro: true },

  // 4. Web Remote PWA & Apple Touch Icons
  { out: "web-remote/icons/apple-touch-icon.png", kind: "icon_full", w: 180, h: 180, scale: 0.66, fiber: 0.42, micro: false },
  { out: "web-remote/icons/icon-192.png", kind: "icon_full", w: 192, h: 192, scale: 0.66, fiber: 0.44, micro: false },
  { out: "web-remote/icons/icon-512.png", kind: "icon_full", w: 512, h: 512, scale: 0.66, fiber: 0.94, micro: false },
  { out: "web-remote/icons/icon-maskable-512.png", kind: "icon_full", w: 512, h: 512, scale: 0.56, fiber: 0.92, micro: false },

  // 5. Site Open Graph & GitHub Social Preview Title Cards (indexed 256-color PNG)
  { out: "site/public/assets/brand/og-titlecard.png", kind: "banner", w: 1200, h: 675, fiber: 0.90, lockupFrac: 0.58, hairline: true, palette8: true },
  { out: "assets/brand/velvet-github-social-1280x640.png", kind: "banner", w: 1280, h: 640, fiber: 0.92, lockupFrac: 0.56, hairline: true, palette8: true },

  // 6. macOS .iconset sizes (16..512 @1x/@2x)
  { abs: path.join(MACOS_ICONSET, "icon_16x16.png"), kind: "icon_macos", w: 16, h: 16, scale: 0.74, fiber: 0.0, micro: true, solidMicro: true },
  { abs: path.join(MACOS_ICONSET, "icon_16x16@2x.png"), kind: "icon_macos", w: 32, h: 32, scale: 0.72, fiber: 0.0, micro: true, solidMicro: true },
  { abs: path.join(MACOS_ICONSET, "icon_32x32.png"), kind: "icon_macos", w: 32, h: 32, scale: 0.72, fiber: 0.0, micro: true, solidMicro: true },
  { abs: path.join(MACOS_ICONSET, "icon_32x32@2x.png"), kind: "icon_macos", w: 64, h: 64, scale: 0.68, fiber: 0.14, micro: true },
  { abs: path.join(MACOS_ICONSET, "icon_128x128.png"), kind: "icon_macos", w: 128, h: 128, scale: 0.66, fiber: 0.30, micro: true },
  { abs: path.join(MACOS_ICONSET, "icon_128x128@2x.png"), kind: "icon_macos", w: 256, h: 256, scale: 0.65, fiber: 0.62, micro: false },
  { abs: path.join(MACOS_ICONSET, "icon_256x256.png"), kind: "icon_macos", w: 256, h: 256, scale: 0.65, fiber: 0.62, micro: false },
  { abs: path.join(MACOS_ICONSET, "icon_256x256@2x.png"), kind: "icon_macos", w: 512, h: 512, scale: 0.65, fiber: 0.92, micro: false },
  { abs: path.join(MACOS_ICONSET, "icon_512x512.png"), kind: "icon_macos", w: 512, h: 512, scale: 0.65, fiber: 0.92, micro: false },
  { abs: path.join(MACOS_ICONSET, "icon_512x512@2x.png"), kind: "icon_macos", w: 1024, h: 1024, scale: 0.65, fiber: 1.0, micro: false },
];

const HTML = `<!doctype html>
<html>
<head><meta charset="utf-8"><title>Velvet Brand Renderer</title></head>
<body>
<script>
const JOBS = ${JSON.stringify(JOBS)};
const WORDMARK_PATH = ${JSON.stringify(VELVET_WORDMARK_PATH)};

// Deterministic 512x512 toroidally wrapped curved-Merino fiber atlas
// (exact PRNG seed 0x5c1420a1 & layer recipe matching site/public/assets/felt.js).
function buildMerinoAtlas() {
  const size = 512;
  const c = document.createElement("canvas");
  c.width = size; c.height = size;
  const ctx = c.getContext("2d", { willReadFrequently: true });
  let seed = 0x5c1420a1;
  const rand = () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  const img = ctx.createImageData(size, size);
  const bd = img.data;
  const TWO_PI = Math.PI * 2;
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const nx = (x / size) * TWO_PI, ny = (y / size) * TWO_PI;
      const m = 0.5 + 0.11*Math.sin(nx*2+ny+0.4) + 0.08*Math.cos(nx*3-ny*2+1.1) + 0.06*Math.sin(nx*5+ny*4-0.7) + (rand()-0.5)*0.09;
      const v = Math.max(0, Math.min(255, Math.round(m * 255)));
      const idx = (y * size + x) * 4;
      bd[idx] = bd[idx+1] = bd[idx+2] = v; bd[idx+3] = 255;
    }
  }
  ctx.putImageData(img, 0, 0);
  ctx.lineCap = "round";
  const napAngle = -0.52;
  function drawLayer(count, minL, maxL, minW, maxW, minV, maxV, minA, maxA, bias, curl) {
    for (let i = 0; i < count; i++) {
      const x0 = rand()*size, y0 = rand()*size;
      const len = minL + rand()*(maxL - minL);
      const ang = rand() < bias ? napAngle + (rand()+rand()-1)*0.65 : rand()*TWO_PI;
      const dx = Math.cos(ang)*len, dy = Math.sin(ang)*len;
      const x2 = x0+dx, y2 = y0+dy;
      const bend = (rand()-0.5)*len*curl;
      const cx = x0 + dx*0.5 - dy*(bend/len), cy = y0 + dy*0.5 + dx*(bend/len);
      const lum = Math.round(minV + rand()*(maxV - minV));
      const a = minA + rand()*(maxA - minA);
      const w = minW + rand()*(maxW - minW);
      ctx.strokeStyle = "rgba(" + lum + "," + lum + "," + lum + "," + a.toFixed(3) + ")";
      ctx.lineWidth = w;
      const minX = Math.min(x0,cx,x2)-w, maxX = Math.max(x0,cx,x2)+w;
      const minY = Math.min(y0,cy,y2)-w, maxY = Math.max(y0,cy,y2)+w;
      for (let oy = maxY>size?-1:0; oy <= (minY<0?1:0); oy++) {
        for (let ox = maxX>size?-1:0; ox <= (minX<0?1:0); ox++) {
          ctx.beginPath();
          ctx.moveTo(x0+ox*size, y0+oy*size);
          ctx.quadraticCurveTo(cx+ox*size, cy+oy*size, x2+ox*size, y2+oy*size);
          ctx.stroke();
        }
      }
    }
  }
  drawLayer(6800, 12, 28, 1.15, 2.05, 22, 114, 0.25, 0.52, 0.14, 0.58);
  drawLayer(7000, 10, 25, 0.72, 1.38, 104, 202, 0.22, 0.48, 0.28, 0.7);
  drawLayer(5000, 7, 20, 0.45, 0.88, 188, 255, 0.18, 0.4, 0.44, 0.8);
  drawLayer(1800, 8, 18, 0.55, 1.05, 12, 48, 0.2, 0.38, 0.18, 0.74);

  const raw = ctx.getImageData(0, 0, size, size).data;
  const h = new Float32Array(size*size);
  for (let i = 0; i < size*size; i++) h[i] = raw[i*4]/255;
  const out = new Uint8Array(size*size*4);
  const mask = size - 1;
  const sH = (px, py) => h[((py & mask) << 9) | (px & mask)];
  for (let py = 0; py < size; py++) {
    for (let px = 0; px < size; px++) {
      const tl=sH(px-1,py-1), tc=sH(px,py-1), tr=sH(px+1,py-1);
      const ml=sH(px-1,py), mc=sH(px,py), mr=sH(px+1,py);
      const bl=sH(px-1,py+1), bc=sH(px,py+1), br=sH(px+1,py+1);
      const gx1=(3*tr+10*mr+3*br-(3*tl+10*ml+3*bl))/16;
      const gy1=(3*bl+10*bc+3*br-(3*tl+10*tc+3*tr))/16;
      const gx3=(sH(px+3,py)-sH(px-3,py))*0.5;
      const gy3=(sH(px,py+3)-sH(px,py-3))*0.5;
      const nX=Math.max(-1,Math.min(1,-(gx1*0.72+gx3*0.28)*2.9));
      const nY=Math.max(-1,Math.min(1,-(gy1*0.72+gy3*0.28)*2.9));
      const avg=(tl+tc+tr+ml+mc+mr+bl+bc+br+sH(px-3,py)+sH(px+3,py)+sH(px,py-3)+sH(px,py+3))/13;
      const ao=Math.max(0,Math.min(1,0.52+(mc-avg)*2.25+(mc-0.5)*0.45));
      const oIdx=(py*size+px)*4;
      out[oIdx]=Math.round((nX*0.5+0.5)*255);
      out[oIdx+1]=Math.round((nY*0.5+0.5)*255);
      out[oIdx+2]=Math.round(mc*255);
      out[oIdx+3]=Math.round(ao*255);
    }
  }
  return { data: out, size };
}

const glCanvas = document.createElement("canvas");
const gl = glCanvas.getContext("webgl2", {
  alpha: true,
  premultipliedAlpha: false,
  antialias: false,
  preserveDrawingBuffer: true,
});
const atlas = buildMerinoAtlas();
const atlasTex = gl.createTexture();
gl.bindTexture(gl.TEXTURE_2D, atlasTex);
gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, atlas.size, atlas.size, 0, gl.RGBA, gl.UNSIGNED_BYTE, atlas.data);
gl.generateMipmap(gl.TEXTURE_2D);
gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.REPEAT);
gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.REPEAT);
gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR_MIPMAP_LINEAR);
gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);

const VERT = \`#version 300 es
out vec2 vUv;
void main() {
  vec2 p = vec2(gl_VertexID == 1 ? 3.0 : -1.0, gl_VertexID == 2 ? 3.0 : -1.0);
  vUv = p * 0.5 + 0.5;
  gl_Position = vec4(p, 0.0, 1.0);
}\`;

const FRAG = \`#version 300 es
precision highp float;
in vec2 vUv;
out vec4 o;

uniform sampler2D uAtlas;
uniform vec2 uSize;
uniform int uKind;        // 0=icon_full, 1=icon_macos, 2=adaptive_bg, 3=adaptive_fg, 4=banner
uniform float uFiberStr;
uniform vec4 uSwatchBox;  // cx, cy, width, height (in pixels, top-left origin)
uniform float uMicro;     // 1.0 = optical micro-cut notch (<=130px)
uniform float uSolidMicro;// 1.0 = single-tone Warm Ivory swatch (16-32px macOS)
uniform float uHairline;  // 1.0 = subtle Quiet Champagne top-edge lamp catch (OG card)

const float PI = 3.14159265359;

vec3 toLin(vec3 c) {
  return mix(c / 12.92, pow(max((c + 0.055) / 1.055, vec3(0.0)), vec3(2.4)), step(vec3(0.04045), c));
}
vec3 toSrgb(vec3 c) {
  return mix(c * 12.92, 1.055 * pow(max(c, vec3(0.0)), vec3(1.0 / 2.4)) - 0.055, step(vec3(0.0031308), c));
}
float D_Charlie(float r, float NoH) {
  float invR = 1.0 / max(r, 0.08);
  float sin2h = max(1.0 - NoH * NoH, 0.0078125);
  return (2.0 + invR) * pow(sin2h, invR * 0.5) / (2.0 * PI);
}
float V_Cloth(float NoV, float NoL) {
  return 1.0 / (4.0 * (NoL + NoV - NoL * NoV) + 0.002);
}
float hash21(vec2 p) {
  p = fract(p * vec2(123.34, 456.21));
  p += dot(p, p + 45.32);
  return fract(p.x * p.y);
}
float valueNoise(vec2 p) {
  vec2 i = floor(p), f = fract(p);
  vec2 u = f * f * (3.0 - 2.0 * f);
  return mix(
    mix(hash21(i), hash21(i + vec2(1.0, 0.0)), u.x),
    mix(hash21(i + vec2(0.0, 1.0)), hash21(i + vec2(1.0, 1.0)), u.x),
    u.y
  );
}
float sdRoundBox(vec2 p, vec2 b, float r) {
  vec2 q = abs(p) - b + vec2(r);
  return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
}
// Exact Euclidean signed distance to a triangle (Inigo Quilez), negative inside.
float sdTriangle(vec2 p, vec2 p0, vec2 p1, vec2 p2) {
  vec2 e0 = p1 - p0, e1 = p2 - p1, e2 = p0 - p2;
  vec2 v0 = p - p0, v1 = p - p1, v2 = p - p2;
  vec2 pq0 = v0 - e0 * clamp(dot(v0, e0) / dot(e0, e0), 0.0, 1.0);
  vec2 pq1 = v1 - e1 * clamp(dot(v1, e1) / dot(e1, e1), 0.0, 1.0);
  vec2 pq2 = v2 - e2 * clamp(dot(v2, e2) / dot(e2, e2), 0.0, 1.0);
  float s = sign(e0.x * e2.y - e0.y * e2.x);
  vec2 d = min(min(
    vec2(dot(pq0, pq0), s * (v0.x * e0.y - v0.y * e0.x)),
    vec2(dot(pq1, pq1), s * (v1.x * e1.y - v1.y * e1.x))),
    vec2(dot(pq2, pq2), s * (v2.x * e2.y - v2.y * e2.x)));
  return -sqrt(d.x) * sign(d.y);
}
// Continuous Apple HIG superellipse squircle (n ~ 4.4)
float sdSquircle(vec2 p, float halfExtent) {
  vec2 q = abs(p) / halfExtent;
  float n = 4.4;
  float g = pow(pow(max(q.x, 1e-6), n) + pow(max(q.y, 1e-6), n), 1.0 / n);
  return (g - 1.0) * halfExtent;
}
// True Euclidean SDF for the Notched Swatch: crisp silhouette AND clean shadow/shoulder around V-notch!
float sdNotchedSwatch(vec2 p100, float notchHalfW, float notchApexY) {
  float dBox = sdRoundBox(p100 - vec2(50.0), vec2(43.75), 12.5);
  // Extend the notch triangle past y=93.75 by 2px so subtraction cleanly opens the bottom edge,
  // while keeping true Euclidean distance below the notch (zero shadow cleft!).
  float dy = 93.75 - notchApexY;
  float extW = notchHalfW * ((dy + 2.0) / dy);
  float dTri = sdTriangle(p100, vec2(50.0, notchApexY), vec2(50.0 - extW, 95.75), vec2(50.0 + extW, 95.75));
  return max(dBox, -dTri);
}
// Smoothly filleted interior distance for shoulder shading only (eliminates any ridge above the V-notch apex)
float sdNotchedSwatchSmooth(vec2 p100, float notchHalfW, float notchApexY) {
  float dBox = sdRoundBox(p100 - vec2(50.0), vec2(43.75), 12.5);
  float dy = 93.75 - notchApexY;
  float extW = notchHalfW * ((dy + 2.0) / dy);
  float dTri = sdTriangle(p100, vec2(50.0, notchApexY), vec2(50.0 - extW, 95.75), vec2(50.0 + extW, 95.75));
  float a = dBox, b = -dTri, k = 2.6;
  float h = clamp(0.5 - 0.5 * (b - a) / k, 0.0, 1.0);
  return mix(b, a, h) + k * h * (1.0 - h);
}

vec3 shadeFelt(vec2 pNorm, vec2 worldPx, vec2 edgeN, float distIn, float shoulderW, float shoulderAmt,
               vec3 cWith, vec3 cAgainst, vec3 cSheen, vec3 cDeep, vec3 cLamp,
               float napBias, float fiberScale, float fiberAmt) {
  mat2 rot37 = mat2(0.7986, -0.6018, 0.6018, 0.7986);
  mat2 rot53 = mat2(0.6018, 0.7986, -0.7986, 0.6018);
  vec4 t1 = texture(uAtlas, worldPx / fiberScale);
  vec4 t2 = texture(uAtlas, (rot37 * worldPx) / (fiberScale * 2.31));
  vec4 t3 = texture(uAtlas, (rot53 * worldPx) / (fiberScale * 0.54));
  vec2 fn1 = t1.rg * 2.0 - 1.0;
  vec2 fn2 = rot37 * (t2.rg * 2.0 - 1.0);
  vec2 fn3 = rot53 * (t3.rg * 2.0 - 1.0);

  // Tactile brushed-wool nap clouds (matches site/public/assets/felt.js macro mottling)
  vec2 nc = rot37 * (worldPx * 0.0052);
  float napBase = valueNoise(vec2(nc.x * 1.4, nc.y * 0.55)) * 0.68 +
                  valueNoise(vec2(nc.x * 2.8 + 4.1, nc.y * 1.1)) * 0.32;

  vec2 fiberN = (fn1 * 0.64 + fn3 * 0.24 + fn2 * 0.14) * fiberAmt;
  float fiberH = mix(0.5, clamp(t1.b * 0.64 + t3.b * 0.24 + t2.b * 0.12, 0.0, 1.0), fiberAmt);
  float fiberAO = mix(0.56, clamp(t1.a * 0.60 + t2.a * 0.26 + t3.a * 0.14, 0.0, 1.0), fiberAmt);
  float fiberTip = smoothstep(0.50, 0.92, fiberH);
  float heather = smoothstep(0.72, 0.93, t1.b) * smoothstep(0.56, 0.88, t3.b) * fiberAmt;

  float shoulderT = clamp(distIn / max(shoulderW, 1.0), 0.0, 1.0);
  float shoulderSlope = (shoulderAmt > 0.001)
    ? pow(1.0 - smoothstep(0.0, 1.0, shoulderT), 1.65) * shoulderAmt
    : 0.0;
  vec2 crownSlope = pNorm * 0.13;

  vec3 N = normalize(vec3(edgeN * shoulderSlope + crownSlope + fiberN * 0.72, 1.0));
  vec3 N_macro = normalize(vec3(edgeN * shoulderSlope + crownSlope, 1.0));
  vec3 V = vec3(0.0, 0.0, 1.0);
  vec3 L1 = normalize(vec3(-0.42, -0.64, 0.64));
  vec3 L1Col = mix(vec3(1.0), cLamp, 0.46) * 1.20;

  float napGrad = clamp(napBias - (pNorm.x * 0.28 + pNorm.y * 0.34), 0.0, 1.0);
  float napMix = clamp(napGrad * 0.64 + napBase * 0.36 * max(fiberAmt, 0.20) + (t2.b - 0.5) * 0.22 * fiberAmt, 0.0, 1.0);
  vec3 baseAlb = mix(cAgainst, cWith, napMix);
  // Deep wine-black subsurface pores in wool troughs + bright lofted crests
  vec3 woolAlb = pow(max(baseAlb, vec3(0.0005)), vec3(mix(1.70, 0.86, fiberAO)));

  float NoL = max(dot(N, L1), 0.0);
  float wrapL = clamp((dot(N, L1) + 0.36) / 1.36, 0.0, 1.0);
  float NoV = max(dot(N, V), 0.05);
  vec3 H1 = normalize(L1 + V);
  float charlie = D_Charlie(mix(0.58, 0.38, fiberTip), max(dot(N, H1), 0.0)) * V_Cloth(NoV, max(NoL, 0.06)) * PI * NoL;

  vec3 sheenTint = mix(cSheen * 1.32, cLamp * vec3(1.0, 0.86, 0.80), 0.28);
  vec3 ambient = woolAlb * 0.30 + cDeep * 0.28 * (1.0 - fiberAO);
  vec3 diffuse = woolAlb * (wrapL * L1Col * 0.92);
  vec3 sheen = sheenTint * (charlie * L1Col * 0.42) * (0.55 + 0.78 * fiberTip) * (0.82 + 0.36 * napBase);
  vec3 hCol = mix(cSheen, cLamp * 0.74, 0.48) * heather * (0.14 + 0.18 * wrapL);

  float grazing = pow(1.0 - max(dot(N_macro, V), 0.0), 2.15);
  float edgeBias = 0.14 + 0.86 * clamp(dot(edgeN, normalize(L1.xy)) * 0.55 + 0.55, 0.0, 1.0);
  vec3 rimFuzz = (shoulderAmt > 0.001)
    ? mix(cSheen * 1.22, cLamp * 0.84, 0.38) * grazing * edgeBias * (0.22 + 0.28 * fiberTip)
    : vec3(0.0);
  return ambient + diffuse + sheen + hCol + rimFuzz;
}

vec4 evalSwatch(vec2 px, vec3 lamp, float fiberAmt) {
  vec2 sCenter = uSwatchBox.xy;
  vec2 sSize = uSwatchBox.zw;
  if (sSize.x <= 0.5) return vec4(0.0);

  vec2 p100 = (px - sCenter) / sSize * 100.0 + 50.0;
  float notchW = (uMicro > 0.5) ? 10.6 : 9.6;
  float notchY = (uMicro > 0.5) ? 77.2 : 80.4;
  float dS = sdNotchedSwatch(p100, notchW, notchY);
  float aa = 100.0 / sSize.x * 1.12;
  float mask = 1.0 - smoothstep(-aa * 0.5, aa * 0.5, dS);
  if (mask <= 0.001) return vec4(0.0);

  // Use smoothly-filleted interior SDF for shoulder normals (zero vertical seam above V-notch apex!)
  vec2 e = vec2(0.8, 0.0);
  vec2 g = vec2(
    sdNotchedSwatchSmooth(p100 + e.xy, notchW, notchY) - sdNotchedSwatchSmooth(p100 - e.xy, notchW, notchY),
    sdNotchedSwatchSmooth(p100 + e.yx, notchW, notchY) - sdNotchedSwatchSmooth(p100 - e.yx, notchW, notchY)
  );
  vec2 sEdgeN = length(g) > 1e-4 ? normalize(g) : vec2(0.0, -1.0);
  float sDistIn = max(-sdNotchedSwatchSmooth(p100, notchW, notchY), 0.0);

  // Exact 45-degree corner-to-corner diagonal bisector: p100.x + p100.y = 100
  float diagDist = ((p100.x + p100.y) - 100.0) * 0.70710678;
  float upperHalf = (uSolidMicro > 0.5) ? 1.0 : (1.0 - smoothstep(-aa * 0.55, aa * 0.55, diagDist));
  float crease = exp(-abs(diagDist) / 1.35);

  vec2 sNorm = (p100 - 50.0) / 43.75;
  vec2 sWorld = p100 * 3.1;

  // Upper-left with-nap: Warm Ivory (#F5EFEA) pressed Merino felt
  vec3 topCol = shadeFelt(sNorm, sWorld, sEdgeN, sDistIn, 8.0, 0.44,
    toLin(vec3(246.0, 241.0, 236.0)/255.0), toLin(vec3(229.0, 222.0, 213.0)/255.0),
    toLin(vec3(252.0, 248.0, 240.0)/255.0), toLin(vec3(186.0, 174.0, 162.0)/255.0),
    lamp, 0.64, 150.0, fiberAmt * 0.38);

  // Lower-right against-nap: Warm Brushed Champagne-Rose Stone felt
  vec3 botCol = shadeFelt(sNorm, sWorld + vec2(43.0, 19.0), sEdgeN, sDistIn, 8.0, 0.50,
    toLin(vec3(196.0, 176.0, 166.0)/255.0), toLin(vec3(154.0, 132.0, 124.0)/255.0),
    toLin(vec3(218.0, 201.0, 188.0)/255.0), toLin(vec3(102.0, 78.0, 74.0)/255.0),
    lamp, 0.45, 138.0, fiberAmt * 0.58);

  vec3 swatchCol = mix(botCol, topCol, upperHalf);
  if (uSolidMicro < 0.5) {
    swatchCol *= (1.0 - crease * (1.0 - upperHalf) * 0.16);
    swatchCol += lamp * crease * upperHalf * 0.032;
  }

  // Subtle Quiet Champagne lamplight kiss along upper-left shoulder
  float rimBand = 1.0 - smoothstep(0.0, 2.2, max(-dS, 0.0));
  float topLit = clamp(dot(sEdgeN, normalize(vec2(-0.42, -0.64))) * 0.5 + 0.5, 0.0, 1.0);
  swatchCol += lamp * rimBand * topLit * 0.14;

  return vec4(swatchCol, mask);
}

float evalSwatchShadow(vec2 px) {
  vec2 sCenter = uSwatchBox.xy;
  vec2 sSize = uSwatchBox.zw;
  if (sSize.x <= 0.5) return 0.0;
  vec2 p100 = (px - sCenter) / sSize * 100.0 + 50.0;
  float notchW = (uMicro > 0.5) ? 10.6 : 9.6;
  float notchY = (uMicro > 0.5) ? 77.2 : 80.4;
  float dShWide = sdRoundBox((p100 - vec2(1.4, 3.2)) - vec2(50.0), vec2(43.75), 12.5);
  float dShContact = sdNotchedSwatch(p100 - vec2(0.4, 1.2), notchW, notchY);
  float shWide = (1.0 - smoothstep(-3.0, 14.5, dShWide)) * 0.44;
  float shContact = (1.0 - smoothstep(-1.0, 4.2, dShContact)) * 0.48;
  return clamp(max(shWide, shContact), 0.0, 0.72);
}

void main() {
  vec2 uv = vec2(vUv.x, 1.0 - vUv.y);
  vec2 px = uv * uSize;
  vec3 lamp = toLin(vec3(233.0, 218.0, 187.0) / 255.0);

  // Kind 3: Android adaptive foreground layer (transparent canvas + raised felt swatch + soft shadow)
  if (uKind == 3) {
    float sh = evalSwatchShadow(px);
    vec4 sw = evalSwatch(px, lamp, uFiberStr);
    vec3 deepSh = toLin(vec3(26.0, 4.0, 9.0) / 255.0);
    float outA = clamp(sw.a + (1.0 - sw.a) * sh * 0.72, 0.0, 1.0);
    vec3 outCol = outA > 1e-4
      ? (sw.rgb * sw.a + deepSh * (sh * 0.72) * (1.0 - sw.a)) / outA
      : vec3(0.0);
    vec3 srgb = clamp(toSrgb(outCol) + (hash21(gl_FragCoord.xy) - 0.5) / 255.0, 0.0, 1.0);
    o = vec4(srgb, outA);
    return;
  }

  // Canonical Velvet Oxblood Pressed-Merino Wool palette (#5C1420 / #3D0C15 / #7A1E2E / #24070D)
  vec3 oxWith = toLin(vec3(96.0, 22.0, 35.0) / 255.0);
  vec3 oxAgainst = toLin(vec3(54.0, 10.0, 19.0) / 255.0);
  vec3 oxSheen = toLin(vec3(134.0, 36.0, 52.0) / 255.0);
  vec3 oxDeep = toLin(vec3(30.0, 5.0, 10.0) / 255.0);

  // Kind 1: macOS Apple HIG squircle icon (824/1024 centered superellipse + soft external drop shadow)
  if (uKind == 1) {
    float s = uSize.x;
    vec2 p = px - uSize * 0.5;
    float halfExt = s * (412.0 / 1024.0);
    float dTile = sdSquircle(p, halfExt);
    float aa = 1.25;
    float tileMask = 1.0 - smoothstep(-aa * 0.5, aa * 0.5, dTile);

    // Subtle grounded Apple HIG drop shadow outside the squircle
    float shOff = s * (16.0 / 1024.0);
    float shBlur = s * (34.0 / 1024.0);
    float dCast = sdSquircle(p - vec2(0.0, shOff), halfExt * 0.992);
    float castSh = (1.0 - smoothstep(-shBlur * 0.25, shBlur, dCast));
    castSh = castSh * castSh * 0.42;
    float contactSh = 0.34 * exp(-max(dTile, 0.0) / max(s * 0.008, 1.0));
    float shadowA = clamp(max(castSh, contactSh), 0.0, 0.55);

    vec3 col = vec3(0.0);
    if (tileMask > 0.001) {
      vec2 e = vec2(max(s * 0.002, 0.5), 0.0);
      vec2 g = vec2(
        sdSquircle(p + e.xy, halfExt) - sdSquircle(p - e.xy, halfExt),
        sdSquircle(p + e.yx, halfExt) - sdSquircle(p - e.yx, halfExt)
      );
      vec2 edgeN = length(g) > 1e-4 ? normalize(g) : vec2(0.0, -1.0);
      float distIn = max(-dTile, 0.0);
      vec2 pNorm = p / halfExt;
      // Scale Merino fibers to match felt.js tactile strand density (~2.5 atlas spans across cushion)
      vec2 worldPx = px * (340.0 / s);
      float shoulderW = s * (50.0 / 1024.0);

      col = shadeFelt(pNorm, worldPx, edgeN, distIn, shoulderW, 0.56,
        oxWith, oxAgainst, oxSheen, oxDeep, lamp, 0.56, 130.0, uFiberStr);

      // Tactile Quiet Champagne top-left bevel catch on the macOS felt cushion
      float rim = 1.0 - smoothstep(0.0, max(s * (8.5 / 1024.0), 1.0), distIn);
      float topLit = clamp(dot(edgeN, normalize(vec2(-0.42, -0.64))) * 0.55 + 0.45, 0.0, 1.0);
      col += lamp * rim * topLit * 0.10;

      // Apply swatch + shadow inside squircle
      float sh = evalSwatchShadow(px);
      col *= (1.0 - sh);
      vec4 sw = evalSwatch(px, lamp, uFiberStr);
      col = mix(col, sw.rgb, sw.a);
    }

    float outA = clamp(tileMask + (1.0 - tileMask) * shadowA, 0.0, 1.0);
    vec3 outLin = outA > 1e-4 ? (col * tileMask) / outA : vec3(0.0);
    vec3 srgb = clamp(toSrgb(outLin) + (hash21(gl_FragCoord.xy) - 0.5) / 255.0, 0.0, 1.0);
    o = vec4(srgb, outA);
    return;
  }

  // Full-bleed rectangular canvas (icon_full, adaptive_bg, banner/OG):
  // ZERO baked outer corner radius — OS launchers & stores apply their own masks!
  vec2 pCentered = (uv - 0.5) * 2.0;
  float minDim = min(uSize.x, uSize.y);
  // Tactile Merino wool strand density (~2.5 spans across icon height, matching felt.js)
  vec2 worldPx = (px - uSize * 0.5) * (350.0 / minDim) + vec2(180.0);

  vec3 col = shadeFelt(pCentered, worldPx, vec2(0.0), 100.0, 100.0, 0.0,
    oxWith, oxAgainst, oxSheen, oxDeep, lamp, 0.56, 132.0, uFiberStr);

  // Warm upper-left living-room lamp falloff + subtle dark-room perimeter vignette
  float lampGlow = exp(-dot(uv - vec2(0.26, 0.22), uv - vec2(0.26, 0.22)) * 3.1);
  col += oxSheen * lampGlow * ((uKind == 4) ? 0.24 : 0.18);
  float r2 = dot(pCentered * vec2((uKind == 4) ? 0.85 : 0.92, 0.92), pCentered * vec2((uKind == 4) ? 0.85 : 0.92, 0.92));
  col *= (1.0 - smoothstep(0.35, 1.70, r2) * ((uKind == 4) ? 0.28 : 0.20));

  // Optional Quiet Champagne 1px top-edge lamplight hairline on OG title card
  if (uHairline > 0.5) {
    float topBar = 1.0 - smoothstep(0.0, 2.0, px.y);
    float horizFade = smoothstep(0.06, 0.32, uv.x) * (1.0 - smoothstep(0.68, 0.94, uv.x));
    col = mix(col, lamp, topBar * horizFade * 0.34);
  }

  // Composite Notched Swatch (for icon_full and banner; skipped for adaptive_bg)
  if (uKind == 0 || uKind == 4) {
    float sh = evalSwatchShadow(px);
    col *= (1.0 - sh);
    vec4 sw = evalSwatch(px, lamp, uFiberStr);
    col = mix(col, sw.rgb, sw.a);
  }

  vec3 srgb = clamp(toSrgb(col) + (hash21(gl_FragCoord.xy) - 0.5) / 255.0, 0.0, 1.0);
  o = vec4(srgb, 1.0);
}
\`;

function mkProg() {
  const p = gl.createProgram();
  for (const [t, src] of [[gl.VERTEX_SHADER, VERT], [gl.FRAGMENT_SHADER, FRAG]]) {
    const s = gl.createShader(t);
    gl.shaderSource(s, src);
    gl.compileShader(s);
    if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(s));
    gl.attachShader(p, s);
  }
  gl.linkProgram(p);
  if (!gl.getProgramParameter(p, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(p));
  const u = {};
  const n = gl.getProgramParameter(p, gl.ACTIVE_UNIFORMS);
  for (let i = 0; i < n; i++) {
    const name = gl.getActiveUniform(p, i).name;
    u[name] = gl.getUniformLocation(p, name);
  }
  return { p, u };
}

const prog = mkProg();
gl.bindVertexArray(gl.createVertexArray());

const KIND_MAP = { icon_full: 0, icon_macos: 1, adaptive_bg: 2, adaptive_fg: 3, banner: 4 };

async function renderJob(job) {
  const w = job.w, h = job.h;
  glCanvas.width = w;
  glCanvas.height = h;
  gl.viewport(0, 0, w, h);
  gl.clearColor(0, 0, 0, 0);
  gl.clear(gl.COLOR_BUFFER_BIT);
  gl.useProgram(prog.p);
  gl.activeTexture(gl.TEXTURE0);
  gl.bindTexture(gl.TEXTURE_2D, atlasTex);
  gl.uniform1i(prog.u.uAtlas, 0);
  gl.uniform2f(prog.u.uSize, w, h);
  gl.uniform1i(prog.u.uKind, KIND_MAP[job.kind]);
  gl.uniform1f(prog.u.uFiberStr, job.fiber ?? 0.9);
  gl.uniform1f(prog.u.uMicro, job.micro ? 1.0 : 0.0);
  gl.uniform1f(prog.u.uSolidMicro, job.solidMicro ? 1.0 : 0.0);
  gl.uniform1f(prog.u.uHairline, job.hairline ? 1.0 : 0.0);

  let lockupLayout = null;
  if (job.kind === "icon_full" || job.kind === "adaptive_fg") {
    const s = w * job.scale;
    gl.uniform4f(prog.u.uSwatchBox, w * 0.5, h * 0.5, s, s);
  } else if (job.kind === "icon_macos") {
    const s = w * (824 / 1024) * job.scale;
    gl.uniform4f(prog.u.uSwatchBox, w * 0.5, h * 0.5, s, s);
  } else if (job.kind === "adaptive_bg") {
    gl.uniform4f(prog.u.uSwatchBox, 0, 0, 0, 0);
  } else if (job.kind === "banner") {
    const lockW = w * (job.lockupFrac || 0.60);
    const scale = lockW / 386.0;
    const x0 = (w - 414 * scale) * 0.5;
    const y0 = (h - 128 * scale) * 0.5;
    const swCx = x0 + 64 * scale;
    const swCy = y0 + 64 * scale;
    const swSz = 100 * scale;
    gl.uniform4f(prog.u.uSwatchBox, swCx, swCy, swSz, swSz);
    lockupLayout = { x0, y0, scale };
  }

  gl.drawArrays(gl.TRIANGLES, 0, 3);

  const outCanvas = document.createElement("canvas");
  outCanvas.width = w;
  outCanvas.height = h;
  const ctx = outCanvas.getContext("2d");
  ctx.drawImage(glCanvas, 0, 0);

  // Composite outlined Fraunces Soft SemiBold "velvet" wordmark on banners & OG card
  if (lockupLayout) {
    const { x0, y0, scale } = lockupLayout;
    const p2d = new Path2D(WORDMARK_PATH);
    ctx.save();
    ctx.translate(x0 + 128 * scale, y0 + 96 * scale);
    ctx.scale(scale, scale);
    ctx.shadowColor = "rgba(24, 4, 8, 0.54)";
    ctx.shadowBlur = 14 * scale;
    ctx.shadowOffsetX = 1.2 * scale;
    ctx.shadowOffsetY = 3.6 * scale;
    ctx.fillStyle = "#F5EFEA";
    ctx.fill(p2d);
    ctx.restore();
  }

  const blob = await new Promise((resolve) => outCanvas.toBlob(resolve, "image/png"));
  const buf = await blob.arrayBuffer();
  const target = job.abs || job.out;
  const resp = await fetch("/save?target=" + encodeURIComponent(target) + "&palette8=" + (job.palette8 ? "1" : "0") + "&kind=" + encodeURIComponent(job.kind), {
    method: "POST",
    body: buf,
  });
  if (!resp.ok) throw new Error("Save failed for " + target);
}

(async () => {
  try {
    for (const job of JOBS) {
      await renderJob(job);
    }
    await fetch("/done", { method: "POST" });
  } catch (err) {
    await fetch("/error", { method: "POST", body: String(err && err.stack || err) });
  }
})();
</script>
</body>
</html>`;

async function main() {
  const chromeBin = findChrome();
  const saved = [];
  let finishResolve, finishReject;
  const finished = new Promise((res, rej) => {
    finishResolve = res;
    finishReject = rej;
  });

  const server = http.createServer((req, res) => {
    const url = new URL(req.url, "http://127.0.0.1");
    if (req.method === "GET" && url.pathname === "/") {
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      res.end(HTML);
      return;
    }
    if (req.method === "POST" && url.pathname === "/save") {
      const target = url.searchParams.get("target");
      const palette8 = url.searchParams.get("palette8") === "1";
      const kind = url.searchParams.get("kind") || "";
      const chunks = [];
      req.on("data", (c) => chunks.push(c));
      req.on("end", () => {
        const buf = Buffer.concat(chunks);
        const dest = path.isAbsolute(target) ? target : path.join(ROOT, target);
        fs.mkdirSync(path.dirname(dest), { recursive: true });
        fs.writeFileSync(dest, buf);
        saved.push({ dest, bytes: buf.length, palette8, kind });
        res.writeHead(200);
        res.end("ok");
      });
      return;
    }
    if (req.method === "POST" && url.pathname === "/done") {
      res.writeHead(200);
      res.end("ok");
      finishResolve();
      return;
    }
    if (req.method === "POST" && url.pathname === "/error") {
      const chunks = [];
      req.on("data", (c) => chunks.push(c));
      req.on("end", () => {
        res.writeHead(500);
        res.end("err");
        finishReject(new Error(Buffer.concat(chunks).toString("utf8")));
      });
      return;
    }
    res.writeHead(404);
    res.end("not found");
  });

  await new Promise((res) => server.listen(0, "127.0.0.1", res));
  const { port } = server.address();
  const profileDir = fs.mkdtempSync(path.join(os.tmpdir(), "velvet-chrome-"));

  const chrome = spawn(
    chromeBin,
    [
      "--headless=new",
      "--no-first-run",
      "--no-default-browser-check",
      "--disable-background-networking",
      "--enable-unsafe-swiftshader",
      `--user-data-dir=${profileDir}`,
      `http://127.0.0.1:${port}/`,
    ],
    { stdio: ["ignore", "ignore", "pipe"] }
  );

  let stderr = "";
  chrome.stderr.on("data", (d) => {
    stderr += d.toString();
  });

  const timeout = setTimeout(() => {
    finishReject(new Error("Timed out rendering brand assets via headless Chrome.\n" + stderr));
  }, 60_000);

  try {
    await finished;
  } finally {
    clearTimeout(timeout);
    const closed = new Promise((res) => chrome.once("exit", res));
    chrome.kill("SIGTERM");
    await Promise.race([closed, new Promise((res) => setTimeout(res, 2000))]);
    server.close();
    try {
      fs.rmSync(profileDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
    } catch {
      // Best-effort cleanup of temp Chrome profile directory
    }
  }

  // Strip metadata and pack wide banners via adaptive 256-color palette PNG (keeps OG card well under 350 KB
  // while preserving lush pressed-Merino wool fiber detail across the narrow Oxblood+Ivory gamut).
  const hasFfmpeg = spawnSync("ffmpeg", ["-version"], { stdio: "ignore" }).status === 0;
  if (hasFfmpeg) {
    for (const item of saved) {
      if (item.dest.startsWith(ICONSET_DIR)) continue;
      const tmpOut = item.dest + ".opt.png";
      const needsAlpha = item.kind === "icon_macos" || item.kind === "adaptive_fg";
      let args;
      if (item.palette8) {
        args = [
          "-y", "-loglevel", "error", "-i", item.dest,
          "-lavfi", "split[s0][s1];[s0]palettegen=max_colors=256:reserve_transparent=0:stats_mode=single[p];[s1][p]paletteuse=dither=sierra2_4a",
          "-map_metadata", "-1", "-compression_level", "9", tmpOut,
        ];
      } else if (!needsAlpha) {
        args = ["-y", "-loglevel", "error", "-i", item.dest, "-pix_fmt", "rgb24", "-map_metadata", "-1", "-compression_level", "9", tmpOut];
      } else if (item.bytes > 60_000) {
        args = ["-y", "-loglevel", "error", "-i", item.dest, "-map_metadata", "-1", "-compression_level", "9", tmpOut];
      } else {
        continue;
      }
      const r = spawnSync("ffmpeg", args, { stdio: "pipe" });
      if (r.status === 0 && fs.existsSync(tmpOut)) {
        const optBytes = fs.statSync(tmpOut).size;
        if (!needsAlpha || optBytes < item.bytes) {
          fs.renameSync(tmpOut, item.dest);
          item.bytes = optBytes;
        } else {
          fs.unlinkSync(tmpOut);
        }
      }
    }
  }

  // Pack macOS multi-resolution .icns using iconutil on macOS
  if (process.platform === "darwin") {
    const icnsPath = path.join(ROOT, "assets/brand/velvet-macos.icns");
    const r = spawnSync("iconutil", ["-c", "icns", "-o", icnsPath, MACOS_ICONSET], { encoding: "utf8" });
    if (r.status !== 0) {
      throw new Error("iconutil failed: " + r.stderr);
    }
    saved.push({ dest: icnsPath, bytes: fs.statSync(icnsPath).size });
  }

  fs.rmSync(ICONSET_DIR, { recursive: true, force: true });

  for (const item of saved) {
    if (item.dest.startsWith(ROOT)) {
      const rel = path.relative(ROOT, item.dest);
      console.log(`  [ok] ${rel.padEnd(64)} ${(item.bytes / 1024).toFixed(1).padStart(7)} KB`);
    }
  }
}

main().catch((err) => {
  fs.rmSync(ICONSET_DIR, { recursive: true, force: true });
  console.error(err);
  process.exit(1);
});
