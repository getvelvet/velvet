// getvelvet.tv pressed-Merino wool felt engine (deferred, strict-CSP clean, zero images).
// Uses one shared offscreen WebGL2 context to render all .button-primary pills and .install-felt pads
// with a curved-fiber normal/AO atlas, Sony Charlie microfiber sheen BRDF, subtle die-cut fiber edge,
// dark-room combable GPU nap buffer, and localized press compression. Rest state costs 0% GPU.
(function () {
  "use strict";

  var forcedColors = window.matchMedia && window.matchMedia("(forced-colors: active)");
  if (forcedColors && forcedColors.matches) return;

  var reducedQuery = window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)");
  function isReduced() {
    return Boolean(reducedQuery && reducedQuery.matches);
  }

  var nodes = document.querySelectorAll(".button-primary, .install-felt");
  if (!nodes.length) return;

  var glCanvas = document.createElement("canvas");
  var gl = glCanvas.getContext("webgl2", {
    alpha: true,
    premultipliedAlpha: true,
    antialias: false,
    depth: false,
    stencil: false,
    powerPreference: "low-power",
  });
  if (!gl) return;

  function parseCssColorToLinear(str, fallback) {
    var r = fallback[0];
    var g = fallback[1];
    var b = fallback[2];
    var s = (str || "").trim();
    if (s.charAt(0) === "#") {
      var hex = s.slice(1);
      if (hex.length === 3) {
        r = parseInt(hex.charAt(0) + hex.charAt(0), 16);
        g = parseInt(hex.charAt(1) + hex.charAt(1), 16);
        b = parseInt(hex.charAt(2) + hex.charAt(2), 16);
      } else if (hex.length >= 6) {
        r = parseInt(hex.slice(0, 2), 16);
        g = parseInt(hex.slice(2, 4), 16);
        b = parseInt(hex.slice(4, 6), 16);
      }
    } else {
      var m = s.match(/rgba?\(\s*([\d.]+)[\s,]+([\d.]+)[\s,]+([\d.]+)/i);
      if (m) {
        r = Number(m[1]);
        g = Number(m[2]);
        b = Number(m[3]);
      }
    }
    var toLin = function (c) {
      var v = Math.max(0, Math.min(255, c)) / 255;
      return v <= 0.04045 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4);
    };
    return [toLin(r), toLin(g), toLin(b)];
  }

  function readDyeTokens(el) {
    var cs = getComputedStyle(el);
    return {
      withC: parseCssColorToLinear(cs.getPropertyValue("--dye-with"), [92, 20, 32]),
      against: parseCssColorToLinear(cs.getPropertyValue("--dye-against"), [61, 12, 21]),
      sheen: parseCssColorToLinear(cs.getPropertyValue("--dye-sheen"), [122, 30, 46]),
      deep: parseCssColorToLinear(cs.getPropertyValue("--dye-deep"), [36, 7, 13]),
      lamp: parseCssColorToLinear(cs.getPropertyValue("--lamp"), [233, 218, 187]),
    };
  }

  // ---- 1. Deterministic 512x512 toroidally wrapped curved Merino fiber atlas ----
  // R = NormalX, G = NormalY, B = FiberHeight, A = Micro-AO
  function buildMerinoAtlas() {
    var size = 512;
    var c = document.createElement("canvas");
    c.width = size;
    c.height = size;
    var ctx = c.getContext("2d", { willReadFrequently: true });

    var seed = 0x5c1420a1;
    var rand = function () {
      seed = (seed + 0x6d2b79f5) | 0;
      var t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
      t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
      return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
    };

    var img = ctx.createImageData(size, size);
    var bd = img.data;
    var TWO_PI = Math.PI * 2;
    for (var y = 0; y < size; y++) {
      for (var x = 0; x < size; x++) {
        var nx = (x / size) * TWO_PI;
        var ny = (y / size) * TWO_PI;
        var m =
          0.5 +
          0.11 * Math.sin(nx * 2 + ny + 0.4) +
          0.08 * Math.cos(nx * 3 - ny * 2 + 1.1) +
          0.06 * Math.sin(nx * 5 + ny * 4 - 0.7) +
          (rand() - 0.5) * 0.09;
        var v = Math.max(0, Math.min(255, Math.round(m * 255)));
        var idx = (y * size + x) * 4;
        bd[idx] = v;
        bd[idx + 1] = v;
        bd[idx + 2] = v;
        bd[idx + 3] = 255;
      }
    }
    ctx.putImageData(img, 0, 0);
    ctx.lineCap = "round";

    var napAngle = -0.52;
    function drawLayer(count, minL, maxL, minW, maxW, minV, maxV, minA, maxA, bias, curl) {
      for (var i = 0; i < count; i++) {
        var x0 = rand() * size;
        var y0 = rand() * size;
        var len = minL + rand() * (maxL - minL);
        var ang = rand() < bias ? napAngle + (rand() + rand() - 1) * 0.65 : rand() * TWO_PI;
        var dx = Math.cos(ang) * len;
        var dy = Math.sin(ang) * len;
        var x2 = x0 + dx;
        var y2 = y0 + dy;
        var bend = (rand() - 0.5) * len * curl;
        var cx = x0 + dx * 0.5 - dy * (bend / len);
        var cy = y0 + dy * 0.5 + dx * (bend / len);
        var lum = Math.round(minV + rand() * (maxV - minV));
        var a = minA + rand() * (maxA - minA);
        var w = minW + rand() * (maxW - minW);
        ctx.strokeStyle = "rgba(" + lum + "," + lum + "," + lum + "," + a.toFixed(3) + ")";
        ctx.lineWidth = w;
        var minX = Math.min(x0, cx, x2) - w;
        var maxX = Math.max(x0, cx, x2) + w;
        var minY = Math.min(y0, cy, y2) - w;
        var maxY = Math.max(y0, cy, y2) + w;
        var oxMin = minX < 0 ? 1 : 0;
        var oxMax = maxX > size ? -1 : 0;
        var oyMin = minY < 0 ? 1 : 0;
        var oyMax = maxY > size ? -1 : 0;
        for (var oy = oyMax; oy <= oyMin; oy++) {
          for (var ox = oxMax; ox <= oxMin; ox++) {
            ctx.beginPath();
            ctx.moveTo(x0 + ox * size, y0 + oy * size);
            ctx.quadraticCurveTo(cx + ox * size, cy + oy * size, x2 + ox * size, y2 + oy * size);
            ctx.stroke();
          }
        }
      }
    }

    drawLayer(6800, 12, 28, 1.15, 2.05, 22, 114, 0.25, 0.52, 0.14, 0.58);
    drawLayer(7000, 10, 25, 0.72, 1.38, 104, 202, 0.22, 0.48, 0.28, 0.7);
    drawLayer(5000, 7, 20, 0.45, 0.88, 188, 255, 0.18, 0.4, 0.44, 0.8);
    drawLayer(1800, 8, 18, 0.55, 1.05, 12, 48, 0.2, 0.38, 0.18, 0.74);

    var raw = ctx.getImageData(0, 0, size, size).data;
    var h = new Float32Array(size * size);
    for (var i = 0; i < size * size; i++) h[i] = raw[i * 4] / 255;

    var out = new Uint8Array(size * size * 4);
    var mask = size - 1;
    var sH = function (px, py) {
      return h[((py & mask) << 9) | (px & mask)];
    };
    for (var py = 0; py < size; py++) {
      for (var px = 0; px < size; px++) {
        var tl = sH(px - 1, py - 1);
        var tc = sH(px, py - 1);
        var tr = sH(px + 1, py - 1);
        var ml = sH(px - 1, py);
        var mc = sH(px, py);
        var mr = sH(px + 1, py);
        var bl = sH(px - 1, py + 1);
        var bc = sH(px, py + 1);
        var br = sH(px + 1, py + 1);
        var gx1 = (3 * tr + 10 * mr + 3 * br - (3 * tl + 10 * ml + 3 * bl)) / 16;
        var gy1 = (3 * bl + 10 * bc + 3 * br - (3 * tl + 10 * tc + 3 * tr)) / 16;
        var gx3 = (sH(px + 3, py) - sH(px - 3, py)) * 0.5;
        var gy3 = (sH(px, py + 3) - sH(px, py - 3)) * 0.5;
        var strength = 2.9;
        var nX = Math.max(-1, Math.min(1, -(gx1 * 0.72 + gx3 * 0.28) * strength));
        var nY = Math.max(-1, Math.min(1, -(gy1 * 0.72 + gy3 * 0.28) * strength));
        var avg =
          (tl + tc + tr + ml + mc + mr + bl + bc + br + sH(px - 3, py) + sH(px + 3, py) + sH(px, py - 3) + sH(px, py + 3)) / 13;
        var ao = Math.max(0, Math.min(1, 0.52 + (mc - avg) * 2.25 + (mc - 0.5) * 0.45));
        var oIdx = (py * size + px) * 4;
        out[oIdx] = Math.round((nX * 0.5 + 0.5) * 255);
        out[oIdx + 1] = Math.round((nY * 0.5 + 0.5) * 255);
        out[oIdx + 2] = Math.round(mc * 255);
        out[oIdx + 3] = Math.round(ao * 255);
      }
    }
    return { data: out, size: size };
  }

  // ---- 2. WebGL2 Shaders ----
  var VERT =
    "#version 300 es\n" +
    "out vec2 vUv;\n" +
    "void main() {\n" +
    "  vec2 p = vec2(gl_VertexID == 1 ? 3.0 : -1.0, gl_VertexID == 2 ? 3.0 : -1.0);\n" +
    "  vUv = p * 0.5 + 0.5;\n" +
    "  gl_Position = vec4(p, 0.0, 1.0);\n" +
    "}";

  var NAP_FRAG =
    "#version 300 es\n" +
    "precision highp float;\n" +
    "in vec2 vUv;\n" +
    "out vec4 o;\n" +
    "uniform sampler2D uPrev;\n" +
    "uniform vec2 uSize, uA, uB, uDir;\n" +
    "uniform float uK, uR, uDecay, uSub;\n" +
    "void main() {\n" +
    "  vec2 v = (texture(uPrev, vUv).xy * 255.0 - 128.0) / 127.0;\n" +
    "  float l = length(v);\n" +
    "  v = l > 1e-4 ? (v / l) * max(l * uDecay - uSub, 0.0) : vec2(0.0);\n" +
    "  vec2 p = vec2(vUv.x, 1.0 - vUv.y) * uSize;\n" +
    "  vec2 ba = uB - uA;\n" +
    "  vec2 pa = p - uA;\n" +
    "  float h = clamp(dot(pa, ba) / max(dot(ba, ba), 1e-4), 0.0, 1.0);\n" +
    "  float d = length(pa - ba * h);\n" +
    "  float w = uK * (1.0 - smoothstep(uR * 0.18, uR, d));\n" +
    "  v = mix(v, uDir, w);\n" +
    "  float nl = length(v);\n" +
    "  if (nl > 1.0) v /= nl;\n" +
    "  o = vec4((v * 127.0 + 128.0) / 255.0, 0.0, 1.0);\n" +
    "}";

  var FELT_FRAG =
    "#version 300 es\n" +
    "precision highp float;\n" +
    "in vec2 vUv;\n" +
    "out vec4 o;\n" +
    "uniform sampler2D uAtlas, uNap;\n" +
    "uniform vec2 uSize, uPointer, uSeedOffset;\n" +
    "uniform float uPad, uRadius, uHover, uPress, uMode;\n" +
    "uniform vec3 uDyeWith, uDyeAgainst, uDyeSheen, uDyeDeep, uLamp;\n" +
    "const float PI = 3.14159265359;\n" +
    "float sdRoundedBox(vec2 p, vec2 b, float r) {\n" +
    "  vec2 q = abs(p) - b + vec2(r);\n" +
    "  return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;\n" +
    "}\n" +
    "vec2 gradRoundedBox(vec2 p, vec2 b, float r) {\n" +
    "  vec2 e = vec2(0.5, 0.0);\n" +
    "  vec2 g = vec2(\n" +
    "    sdRoundedBox(p + e.xy, b, r) - sdRoundedBox(p - e.xy, b, r),\n" +
    "    sdRoundedBox(p + e.yx, b, r) - sdRoundedBox(p - e.yx, b, r)\n" +
    "  );\n" +
    "  float l = length(g);\n" +
    "  return l > 1e-5 ? g / l : vec2(0.0, -1.0);\n" +
    "}\n" +
    "float D_Charlie(float r, float NoH) {\n" +
    "  float invR = 1.0 / max(r, 0.08);\n" +
    "  float sin2h = max(1.0 - NoH * NoH, 0.0078125);\n" +
    "  return (2.0 + invR) * pow(sin2h, invR * 0.5) / (2.0 * PI);\n" +
    "}\n" +
    "float V_Cloth(float NoV, float NoL) {\n" +
    "  return 1.0 / (4.0 * (NoL + NoV - NoL * NoV) + 0.002);\n" +
    "}\n" +
    "float hash21(vec2 p) {\n" +
    "  p = fract(p * vec2(123.34, 456.21));\n" +
    "  p += dot(p, p + 45.32);\n" +
    "  return fract(p.x * p.y);\n" +
    "}\n" +
    "float valueNoise(vec2 p) {\n" +
    "  vec2 i = floor(p), f = fract(p);\n" +
    "  vec2 u = f * f * (3.0 - 2.0 * f);\n" +
    "  return mix(\n" +
    "    mix(hash21(i), hash21(i + vec2(1.0, 0.0)), u.x),\n" +
    "    mix(hash21(i + vec2(0.0, 1.0)), hash21(i + vec2(1.0, 1.0)), u.x),\n" +
    "    u.y\n" +
    "  );\n" +
    "}\n" +
    "vec3 toSrgb(vec3 c) {\n" +
    "  vec3 lo = c * 12.92;\n" +
    "  vec3 hi = 1.055 * pow(max(c, vec3(0.0)), vec3(1.0 / 2.4)) - 0.055;\n" +
    "  return mix(lo, hi, step(vec3(0.0031308), c));\n" +
    "}\n" +
    "void main() {\n" +
    "  vec2 totalSize = uSize + vec2(uPad * 2.0);\n" +
    "  vec2 cssPos = vec2(vUv.x, 1.0 - vUv.y) * totalSize;\n" +
    "  vec2 halfSize = uSize * 0.5;\n" +
    "  vec2 p = cssPos - totalSize * 0.5;\n" +
    "  float radius = min(uRadius, min(halfSize.x, halfSize.y));\n" +
    "  float d = sdRoundedBox(p, halfSize, radius);\n" +
    "  vec2 edgeN = gradRoundedBox(p, halfSize, radius);\n" +
    "  float fiberScale = (uMode > 0.5) ? 116.0 : 142.0;\n" +
    "  vec2 worldP = p + uSeedOffset;\n" +
    "  mat2 rot37 = mat2(0.7986, -0.6018, 0.6018, 0.7986);\n" +
    "  mat2 rot53 = mat2(0.6018, 0.7986, -0.7986, 0.6018);\n" +
    "  vec4 t1 = texture(uAtlas, worldP / fiberScale);\n" +
    "  vec4 t2 = texture(uAtlas, (rot37 * worldP) / (fiberScale * 2.41));\n" +
    "  vec4 t3 = texture(uAtlas, (rot53 * worldP) / (fiberScale * 0.54));\n" +
    "  vec2 fn1 = t1.rg * 2.0 - 1.0;\n" +
    "  vec2 fn2 = rot37 * (t2.rg * 2.0 - 1.0);\n" +
    "  vec2 fn3 = rot53 * (t3.rg * 2.0 - 1.0);\n" +
    "  vec2 nc = rot37 * (worldP * 0.0055);\n" +
    "  float napBase = valueNoise(vec2(nc.x * 1.4, nc.y * 0.55)) * 0.68 + valueNoise(vec2(nc.x * 2.8 + 4.1, nc.y * 1.1)) * 0.32;\n" +
    "  vec2 napUv = clamp((cssPos - vec2(uPad)) / uSize, vec2(0.0), vec2(1.0));\n" +
    "  napUv.y = 1.0 - napUv.y;\n" +
    "  vec2 combed = (texture(uNap, napUv).xy * 255.0 - 128.0) / 127.0;\n" +
    "  float combedLen = length(combed);\n" +
    "  vec2 fiberN = fn1 * 0.64 + fn3 * 0.24 + fn2 * 0.16;\n" +
    "  float fiberH = clamp(t1.b * 0.64 + t3.b * 0.24 + t2.b * 0.12, 0.0, 1.0);\n" +
    "  float fiberAO = clamp(t1.a * 0.62 + t2.a * 0.24 + t3.a * 0.14, 0.0, 1.0);\n" +
    "  float fiberTip = smoothstep(0.56, 0.94, fiberH);\n" +
    "  float heatherFiber = smoothstep(0.76, 0.95, t1.b) * smoothstep(0.60, 0.90, t3.b);\n" +
    "  float fuzzScale = (uMode > 0.5) ? 0.70 : 0.85;\n" +
    "  float edgeStrand = valueNoise(worldP * (1.35 / fuzzScale) + fiberN * 1.25);\n" +
    "  float fineEdge = (fiberH - 0.5) * 1.25 * fuzzScale + (edgeStrand - 0.5) * 1.10 * fuzzScale;\n" +
    "  float bodyAlpha = smoothstep(0.55 * fuzzScale + 0.16, -0.45 * fuzzScale - 0.14, d + fineEdge);\n" +
    "  float wispReach = (uMode > 0.5) ? 1.65 : 2.15;\n" +
    "  float wispBand = smoothstep(wispReach, -0.1, d) * smoothstep(-0.6, 0.25, d);\n" +
    "  float w1 = valueNoise(worldP * 2.2 - edgeN * d * 0.9);\n" +
    "  float w2 = valueNoise(rot37 * worldP * 3.6);\n" +
    "  float stray = smoothstep(0.70, 0.93, w1 * 0.55 + w2 * 0.45 + fiberTip * 0.22);\n" +
    "  float wispAlpha = wispBand * stray * ((uMode > 0.5) ? 0.28 : 0.32);\n" +
    "  float shoulderW = (uMode > 0.5) ? 11.5 : 16.5;\n" +
    "  float shoulderT = clamp(max(-d, 0.0) / shoulderW, 0.0, 1.0);\n" +
    "  float shoulderSlope = pow(1.0 - smoothstep(0.0, 1.0, shoulderT), 1.65) * ((uMode > 0.5) ? 0.66 : 0.56);\n" +
    "  vec2 normP = p / max(halfSize, vec2(1.0));\n" +
    "  vec2 crownSlope = normP * ((uMode > 0.5) ? 0.22 : 0.10);\n" +
    "  vec2 pressSlope = vec2(0.0);\n" +
    "  float pressCompress = 0.0;\n" +
    "  if (uPress > 0.002) {\n" +
    "    vec2 dp = p - uPointer;\n" +
    "    float dimpleR = (uMode > 0.5) ? 34.0 : 62.0;\n" +
    "    float g = exp(-dot(dp, dp) / (dimpleR * dimpleR));\n" +
    "    pressSlope = -dp / dimpleR * g * uPress * 0.56;\n" +
    "    pressCompress = g * uPress;\n" +
    "  }\n" +
    "  vec2 totalXY = edgeN * shoulderSlope + crownSlope + pressSlope + fiberN * 0.48 + combed * 0.48;\n" +
    "  vec3 N = normalize(vec3(totalXY, 1.0));\n" +
    "  vec3 N_macro = normalize(vec3(edgeN * shoulderSlope + crownSlope + pressSlope, 1.0));\n" +
    "  vec3 V = vec3(0.0, 0.0, 1.0);\n" +
    "  vec3 L1 = normalize(vec3(-0.42, -0.64, 0.64));\n" +
    "  vec3 L1Col = mix(vec3(1.0), uLamp, 0.46) * 1.18;\n" +
    "  vec2 toPtr = uPointer - p;\n" +
    "  float ptrFalloff = exp(-length(toPtr) / ((uMode > 0.5) ? 110.0 : 190.0));\n" +
    "  vec3 L2 = normalize(vec3(toPtr * 0.007, 0.52));\n" +
    "  vec3 L2Col = mix(vec3(1.0), uLamp, 0.55) * (uHover * 0.22) * ptrFalloff;\n" +
    "  float napDot = dot(combed, normalize(L1.xy));\n" +
    "  float napGrad = clamp(0.54 - (normP.x * 0.30 + normP.y * 0.38), 0.0, 1.0);\n" +
    "  float napMix = clamp(napGrad * 0.62 + napBase * 0.28 + t2.b * 0.14 + napDot * 0.34 - combedLen * 0.12 - pressCompress * 0.36, 0.0, 1.0);\n" +
    "  vec3 baseAlbedo = mix(uDyeAgainst, uDyeWith, napMix);\n" +
    "  vec3 woolAlbedo = pow(max(baseAlbedo, vec3(0.0005)), vec3(mix(1.50, 0.92, fiberAO)));\n" +
    "  woolAlbedo *= clamp(1.0 + (napDot * 0.24 - (1.0 - abs(napDot)) * 0.06 * combedLen), 0.68, 1.24);\n" +
    "  woolAlbedo *= (1.0 - pressCompress * 0.26);\n" +
    "  float NoL1 = max(dot(N, L1), 0.0);\n" +
    "  float wrap1 = clamp((dot(N, L1) + 0.36) / 1.36, 0.0, 1.0);\n" +
    "  float NoV = max(dot(N, V), 0.05);\n" +
    "  vec3 H1 = normalize(L1 + V);\n" +
    "  float sheenRough = mix(0.62, 0.42, fiberTip);\n" +
    "  float charlie1 = D_Charlie(sheenRough, max(dot(N, H1), 0.0)) * V_Cloth(NoV, max(NoL1, 0.06)) * PI * NoL1;\n" +
    "  float NoL2 = max(dot(N, L2), 0.0);\n" +
    "  float wrap2 = clamp((dot(N, L2) + 0.30) / 1.30, 0.0, 1.0);\n" +
    "  vec3 H2 = normalize(L2 + V);\n" +
    "  float charlie2 = D_Charlie(sheenRough * 0.92, max(dot(N, H2), 0.0)) * V_Cloth(NoV, max(NoL2, 0.06)) * PI * NoL2;\n" +
    "  vec3 sheenTint = mix(uDyeSheen * 1.28, uLamp * vec3(1.0, 0.84, 0.78), 0.26);\n" +
    "  vec3 ambient = woolAlbedo * 0.30 + uDyeDeep * 0.26 * (1.0 - fiberAO);\n" +
    "  vec3 diffuse = woolAlbedo * (wrap1 * L1Col * 0.92 + wrap2 * L2Col * 0.42);\n" +
    "  float fiberSheenBoost = (0.60 + 0.60 * fiberTip) * (0.86 + 0.28 * napBase) * (1.0 + max(napDot, 0.0) * 0.85);\n" +
    "  vec3 sheen = sheenTint * (charlie1 * L1Col * 0.32 + charlie2 * L2Col * 0.28) * fiberSheenBoost;\n" +
    "  vec3 combedRibbon = uDyeSheen * max(napDot, 0.0) * combedLen * 0.14 * (0.65 + 0.7 * fiberTip);\n" +
    "  vec3 heather = mix(uDyeSheen, uLamp * 0.68, 0.48) * heatherFiber * (0.10 + 0.14 * wrap1);\n" +
    "  float grazing = pow(1.0 - max(dot(N_macro, V), 0.0), 2.25);\n" +
    "  float edgeBias = 0.16 + 0.84 * clamp(dot(edgeN, normalize(L1.xy)) * 0.55 + 0.55, 0.0, 1.0);\n" +
    "  vec3 rimFuzz = mix(uDyeSheen * 1.22, uLamp * 0.78, 0.34) * grazing * edgeBias * (0.20 + 0.26 * fiberTip);\n" +
    "  vec3 feltCol = ambient + diffuse + sheen + combedRibbon + heather + rimFuzz;\n" +
    "  vec3 wispCol = mix(uDyeWith * 1.15, uDyeSheen * 1.25, edgeBias) * (0.52 + 0.45 * edgeBias);\n" +
    "  float fgAlpha = clamp(bodyAlpha + (1.0 - bodyAlpha) * wispAlpha, 0.0, 1.0);\n" +
    "  vec3 fgCol = mix(wispCol, feltCol, bodyAlpha / max(fgAlpha, 1e-4));\n" +
    "  float shY = (uMode > 0.5) ? (6.5 - 2.5 * uPress) : (12.0 - 3.0 * uPress);\n" +
    "  float shBlur = (uMode > 0.5) ? 16.0 : 24.0;\n" +
    "  float dCast = sdRoundedBox(p - vec2(0.0, shY), halfSize, radius);\n" +
    "  float castSh = 1.0 - smoothstep(-shBlur * 0.35, shBlur, dCast);\n" +
    "  castSh = castSh * castSh * ((uMode > 0.5) ? 0.58 : 0.64);\n" +
    "  float contactSh = 0.58 * exp(-max(d, 0.0) / (3.0 - 1.1 * uPress));\n" +
    "  float shadowA = max(castSh, contactSh);\n" +
    "  vec2 borderFade = min(vUv, 1.0 - vUv) * totalSize;\n" +
    "  shadowA *= smoothstep(0.0, 5.0, min(borderFade.x, borderFade.y));\n" +
    "  vec3 srgb = toSrgb(fgCol) + (hash21(gl_FragCoord.xy) - 0.5) / 255.0;\n" +
    "  float outA = fgAlpha + (1.0 - fgAlpha) * shadowA;\n" +
    "  o = vec4(srgb * fgAlpha, outA);\n" +
    "}";

  function buildProg(fsSrc) {
    var p = gl.createProgram();
    var pairs = [
      [gl.VERTEX_SHADER, VERT],
      [gl.FRAGMENT_SHADER, fsSrc],
    ];
    for (var i = 0; i < pairs.length; i++) {
      var s = gl.createShader(pairs[i][0]);
      gl.shaderSource(s, pairs[i][1]);
      gl.compileShader(s);
      if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) return null;
      gl.attachShader(p, s);
    }
    gl.linkProgram(p);
    if (!gl.getProgramParameter(p, gl.LINK_STATUS)) return null;
    var u = {};
    var n = gl.getProgramParameter(p, gl.ACTIVE_UNIFORMS);
    for (var j = 0; j < n; j++) {
      var name = gl.getActiveUniform(p, j).name;
      u[name] = gl.getUniformLocation(p, name);
    }
    return { p: p, u: u };
  }

  var progFelt = buildProg(FELT_FRAG);
  var progNap = buildProg(NAP_FRAG);
  if (!progFelt || !progNap) return;

  gl.bindVertexArray(gl.createVertexArray());
  gl.disable(gl.BLEND);

  var atlas = buildMerinoAtlas();
  var atlasTex = gl.createTexture();
  gl.bindTexture(gl.TEXTURE_2D, atlasTex);
  gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, atlas.size, atlas.size, 0, gl.RGBA, gl.UNSIGNED_BYTE, atlas.data);
  gl.generateMipmap(gl.TEXTURE_2D);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.REPEAT);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.REPEAT);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR_MIPMAP_LINEAR);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);

  var PAD = 24;
  var NAP_RES = 128;

  function createNapPair() {
    var neutral = new Uint8Array(NAP_RES * NAP_RES * 4);
    for (var i = 0; i < neutral.length; i += 4) {
      neutral[i] = 128;
      neutral[i + 1] = 128;
      neutral[i + 2] = 0;
      neutral[i + 3] = 255;
    }
    var make = function () {
      var tex = gl.createTexture();
      gl.bindTexture(gl.TEXTURE_2D, tex);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, NAP_RES, NAP_RES, 0, gl.RGBA, gl.UNSIGNED_BYTE, neutral);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
      var fbo = gl.createFramebuffer();
      gl.bindFramebuffer(gl.FRAMEBUFFER, fbo);
      gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, tex, 0);
      return { tex: tex, fbo: fbo };
    };
    var pair = [make(), make()];
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    return { pair: pair, idx: 0, energy: 0 };
  }

  var surfaces = [];
  var rafId = 0;
  var lastTs = 0;

  function schedule() {
    if (!rafId) rafId = window.requestAnimationFrame(tick);
  }

  Array.prototype.forEach.call(nodes, function (el, i) {
    var isPad = el.classList.contains("install-felt");
    var canvas = document.createElement("canvas");
    canvas.className = "felt-canvas";
    canvas.setAttribute("aria-hidden", "true");
    el.insertBefore(canvas, el.firstChild);
    el.classList.add("is-felt-gl");

    var s = {
      el: el,
      canvas: canvas,
      ctx2d: canvas.getContext("2d"),
      mode: isPad ? 0 : 1,
      w: 0,
      h: 0,
      radius: isPad ? 22 : 999,
      dpr: 1,
      seed: [((i * 137.3) % 400) + 17.5, ((i * 211.7) % 400) + 41.2],
      hover: 0,
      hoverTarget: 0,
      press: 0,
      pressTarget: 0,
      px: 0,
      py: 0,
      nap: createNapPair(),
      strokes: [],
      lastLocal: null,
      dirty: true,
    };

    function updatePtr(e, comb) {
      if (isReduced()) return;
      var r = el.getBoundingClientRect();
      var lx = e.clientX - r.left;
      var ly = e.clientY - r.top;
      s.px = lx - r.width * 0.5;
      s.py = ly - r.height * 0.5;
      if (comb && s.lastLocal) {
        var dx = lx - s.lastLocal[0];
        var dy = ly - s.lastLocal[1];
        var dist = Math.hypot(dx, dy);
        if (dist > 1.2) {
          s.strokes.push({
            ax: s.lastLocal[0],
            ay: s.lastLocal[1],
            bx: lx,
            by: ly,
            dx: dx / dist,
            dy: dy / dist,
            k: Math.min(0.65, 0.24 + dist * 0.018),
          });
          s.nap.energy = 1.0;
        }
      }
      s.lastLocal = [lx, ly];
      s.dirty = true;
      schedule();
    }

    el.addEventListener("pointerenter", function (e) {
      if (isReduced()) return;
      s.hoverTarget = 1;
      s.lastLocal = null;
      updatePtr(e, false);
    });
    el.addEventListener("pointermove", function (e) {
      if (isReduced()) return;
      s.hoverTarget = 1;
      updatePtr(e, true);
    });
    el.addEventListener("pointerleave", function () {
      if (isReduced()) return;
      s.hoverTarget = 0;
      s.pressTarget = 0;
      s.lastLocal = null;
      s.dirty = true;
      schedule();
    });
    el.addEventListener("pointerdown", function (e) {
      if (isReduced()) return;
      s.pressTarget = 1;
      updatePtr(e, false);
    });
    window.addEventListener("pointerup", function () {
      if (s.pressTarget > 0) {
        s.pressTarget = 0;
        s.dirty = true;
        schedule();
      }
    });

    function measure() {
      var r = el.getBoundingClientRect();
      if (r.width < 2 || r.height < 2) return;
      s.w = r.width;
      s.h = r.height;
      s.dpr = Math.min(window.devicePixelRatio || 1, 2);
      var cs = getComputedStyle(el);
      var br = parseFloat(cs.borderTopLeftRadius) || 0;
      s.radius = Math.min(br, Math.min(s.w, s.h) * 0.5);
      var cw = Math.round((s.w + PAD * 2) * s.dpr);
      var ch = Math.round((s.h + PAD * 2) * s.dpr);
      if (canvas.width !== cw || canvas.height !== ch) {
        canvas.width = cw;
        canvas.height = ch;
      }
      s.dirty = true;
      schedule();
    }

    if (window.ResizeObserver) {
      new ResizeObserver(measure).observe(el);
    } else {
      window.addEventListener("resize", measure, { passive: true });
    }
    measure();
    surfaces.push(s);
  });

  function stepNap(s, dt) {
    var brushR = s.mode === 1 ? 16 : 28;
    var decay = Math.pow(0.58, dt);
    var sub = 0.0045 * dt * 60;
    var runs = s.strokes.length > 0 ? s.strokes : [null];
    gl.useProgram(progNap.p);
    gl.viewport(0, 0, NAP_RES, NAP_RES);
    gl.uniform2f(progNap.u.uSize, s.w, s.h);
    gl.uniform1f(progNap.u.uR, brushR);

    for (var i = 0; i < runs.length; i++) {
      var st = runs[i];
      var src = s.nap.pair[s.nap.idx];
      var dst = s.nap.pair[1 - s.nap.idx];
      gl.bindFramebuffer(gl.FRAMEBUFFER, dst.fbo);
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, src.tex);
      gl.uniform1i(progNap.u.uPrev, 0);
      gl.uniform1f(progNap.u.uDecay, i === 0 ? decay : 1.0);
      gl.uniform1f(progNap.u.uSub, i === 0 ? sub : 0.0);
      if (st) {
        gl.uniform2f(progNap.u.uA, st.ax, st.ay);
        gl.uniform2f(progNap.u.uB, st.bx, st.by);
        gl.uniform2f(progNap.u.uDir, st.dx, st.dy);
        gl.uniform1f(progNap.u.uK, st.k);
      } else {
        gl.uniform2f(progNap.u.uA, -999, -999);
        gl.uniform2f(progNap.u.uB, -999, -999);
        gl.uniform2f(progNap.u.uDir, 0, 0);
        gl.uniform1f(progNap.u.uK, 0);
      }
      gl.drawArrays(gl.TRIANGLES, 0, 3);
      s.nap.idx = 1 - s.nap.idx;
    }
    s.strokes.length = 0;
    s.nap.energy = Math.max(0, s.nap.energy - dt * 0.26);
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
  }

  function renderSurface(s) {
    var cw = s.canvas.width;
    var ch = s.canvas.height;
    if (cw < 2 || ch < 2 || !s.ctx2d) return;
    if (glCanvas.width !== cw || glCanvas.height !== ch) {
      glCanvas.width = cw;
      glCanvas.height = ch;
    }
    var dye = readDyeTokens(s.el);
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    gl.viewport(0, 0, cw, ch);
    gl.clearColor(0, 0, 0, 0);
    gl.clear(gl.COLOR_BUFFER_BIT);

    gl.useProgram(progFelt.p);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, atlasTex);
    gl.uniform1i(progFelt.u.uAtlas, 0);

    gl.activeTexture(gl.TEXTURE1);
    gl.bindTexture(gl.TEXTURE_2D, s.nap.pair[s.nap.idx].tex);
    gl.uniform1i(progFelt.u.uNap, 1);

    gl.uniform2f(progFelt.u.uSize, s.w, s.h);
    gl.uniform1f(progFelt.u.uPad, PAD);
    gl.uniform1f(progFelt.u.uRadius, s.radius);
    gl.uniform2f(progFelt.u.uPointer, s.px, s.py);
    gl.uniform1f(progFelt.u.uHover, s.hover);
    gl.uniform1f(progFelt.u.uPress, s.press);
    gl.uniform1f(progFelt.u.uMode, s.mode);
    gl.uniform2f(progFelt.u.uSeedOffset, s.seed[0], s.seed[1]);

    gl.uniform3fv(progFelt.u.uDyeWith, dye.withC);
    gl.uniform3fv(progFelt.u.uDyeAgainst, dye.against);
    gl.uniform3fv(progFelt.u.uDyeSheen, dye.sheen);
    gl.uniform3fv(progFelt.u.uDyeDeep, dye.deep);
    gl.uniform3fv(progFelt.u.uLamp, dye.lamp);

    gl.drawArrays(gl.TRIANGLES, 0, 3);
    s.ctx2d.clearRect(0, 0, cw, ch);
    s.ctx2d.drawImage(glCanvas, 0, 0);
  }

  function tick(ts) {
    rafId = 0;
    var dt = lastTs ? Math.min(0.05, (ts - lastTs) / 1000) : 0.016;
    lastTs = ts;

    var keepGoing = false;
    var ease = 1 - Math.exp(-12 * dt);

    for (var i = 0; i < surfaces.length; i++) {
      var s = surfaces[i];
      if (s.w < 2) continue;
      var moving = false;

      if (!isReduced()) {
        var dh = s.hoverTarget - s.hover;
        var dp = s.pressTarget - s.press;
        if (Math.abs(dh) > 0.002) {
          s.hover += dh * ease;
          moving = true;
        } else {
          s.hover = s.hoverTarget;
        }
        if (Math.abs(dp) > 0.002) {
          s.press += dp * ease;
          moving = true;
        } else {
          s.press = s.pressTarget;
        }
        if (s.strokes.length > 0 || s.nap.energy > 0.001) {
          stepNap(s, dt);
          moving = true;
        }
      }

      if (moving || s.dirty) {
        renderSurface(s);
        s.dirty = false;
      }
      if (moving) keepGoing = true;
    }

    if (keepGoing) schedule();
    else lastTs = 0;
  }
})();
