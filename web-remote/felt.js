// Velvet Web Remote: pressed-Merino WebGL2 Velvet Pad surface (zero images, 0% idle GPU).
// Attaches to #velvet-pad (one-felt discipline), rendering curved Merino fibers with Sony Charlie
// microfiber sheen, a dark-room combable GPU nap buffer driven by thumb swipes, and a soft
// thumbprint compression dent on touch/OK hold. Follows the active 5-dye Swatch Book automatically.
(function () {
  "use strict";

  var forcedColors = window.matchMedia && window.matchMedia("(forced-colors: active)");
  if (forcedColors && forcedColors.matches) return;

  var pad = document.getElementById("velvet-pad");
  if (!pad) return;

  var reducedQuery = window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)");
  function isReduced() {
    return Boolean(reducedQuery && reducedQuery.matches);
  }

  var canvas = document.createElement("canvas");
  canvas.className = "velvet-pad-canvas";
  canvas.setAttribute("aria-hidden", "true");

  var gl = canvas.getContext("webgl2", {
    alpha: true,
    premultipliedAlpha: true,
    antialias: false,
    depth: false,
    stencil: false,
    powerPreference: "low-power",
  });
  if (!gl) return;

  var DYES = {
    oxblood: { withC: "#5c1420", against: "#3d0c15", sheen: "#7a1e2e", deep: "#24070d" },
    bottle: { withC: "#245940", against: "#184332", sheen: "#337958", deep: "#0f2b1f" },
    ochre: { withC: "#8f5614", against: "#673c0d", sheen: "#b36e1e", deep: "#3e2206" },
    rust: { withC: "#8a321c", against: "#602011", sheen: "#ae4328", deep: "#381108" },
    teal: { withC: "#1a5263", against: "#113946", sheen: "#266e83", deep: "#0a232c" },
  };

  function hexToLinear(hex) {
    var n = parseInt(hex.slice(1), 16);
    var toLin = function (c) {
      var s = c / 255;
      return s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
    };
    return [toLin((n >> 16) & 255), toLin((n >> 8) & 255), toLin(n & 255)];
  }

  function dyeLinear(name) {
    var d = DYES[name] || DYES.oxblood;
    return {
      withC: hexToLinear(d.withC),
      against: hexToLinear(d.against),
      sheen: hexToLinear(d.sheen),
      deep: hexToLinear(d.deep),
    };
  }

  function currentDyeName() {
    var d = document.documentElement.getAttribute("data-dye");
    return d && DYES[d] ? d : "oxblood";
  }

  // Deterministic 256x256 seamless curved-Merino wool fiber atlas (fast startup on phones).
  function buildMerinoAtlas() {
    var size = 256;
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

    drawLayer(2200, 7, 16, 1.0, 1.75, 22, 114, 0.25, 0.52, 0.14, 0.58);
    drawLayer(2400, 6, 14, 0.65, 1.2, 104, 202, 0.22, 0.48, 0.28, 0.7);
    drawLayer(1800, 4.5, 11, 0.45, 0.82, 188, 255, 0.18, 0.4, 0.44, 0.8);
    drawLayer(700, 5, 10, 0.5, 0.95, 12, 48, 0.2, 0.38, 0.18, 0.74);

    var raw = ctx.getImageData(0, 0, size, size).data;
    var h = new Float32Array(size * size);
    for (var i = 0; i < size * size; i++) h[i] = raw[i * 4] / 255;

    var out = new Uint8Array(size * size * 4);
    var mask = size - 1;
    var sH = function (px, py) {
      return h[((py & mask) << 8) | (px & mask)];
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
        var nX = Math.max(-1, Math.min(1, -(gx1 * 0.72 + gx3 * 0.28) * 2.9));
        var nY = Math.max(-1, Math.min(1, -(gy1 * 0.72 + gy3 * 0.28) * 2.9));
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
    "  float w = uK * (1.0 - smoothstep(uR * 0.2, uR, d));\n" +
    "  v = mix(v, uDir, w);\n" +
    "  float nl = length(v);\n" +
    "  if (nl > 1.0) v /= nl;\n" +
    "  o = vec4((v * 127.0 + 128.0) / 255.0, 0.0, 1.0);\n" +
    "}";

  var PAD_FRAG =
    "#version 300 es\n" +
    "precision highp float;\n" +
    "in vec2 vUv;\n" +
    "out vec4 o;\n" +
    "uniform sampler2D uAtlas, uNap;\n" +
    "uniform vec2 uSize, uPointer;\n" +
    "uniform float uPress;\n" +
    "uniform vec3 uDyeWith, uDyeAgainst, uDyeSheen, uDyeDeep, uLamp;\n" +
    "const float PI = 3.14159265359;\n" +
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
    "vec3 toSrgb(vec3 c) {\n" +
    "  vec3 lo = c * 12.92;\n" +
    "  vec3 hi = 1.055 * pow(max(c, vec3(0.0)), vec3(1.0 / 2.4)) - 0.055;\n" +
    "  return mix(lo, hi, step(vec3(0.0031308), c));\n" +
    "}\n" +
    "void main() {\n" +
    "  vec2 cssPos = vec2(vUv.x, 1.0 - vUv.y) * uSize;\n" +
    "  vec2 halfSize = uSize * 0.5;\n" +
    "  vec2 p = cssPos - halfSize;\n" +
    "  mat2 rot37 = mat2(0.7986, -0.6018, 0.6018, 0.7986);\n" +
    "  vec4 t1 = texture(uAtlas, cssPos / 128.0);\n" +
    "  vec4 t2 = texture(uAtlas, (rot37 * cssPos) / 305.0);\n" +
    "  vec2 fn1 = t1.rg * 2.0 - 1.0;\n" +
    "  vec2 fn2 = rot37 * (t2.rg * 2.0 - 1.0);\n" +
    "  vec2 fiberN = fn1 * 0.72 + fn2 * 0.28;\n" +
    "  float fiberH = clamp(t1.b * 0.72 + t2.b * 0.28, 0.0, 1.0);\n" +
    "  float fiberAO = clamp(t1.a * 0.72 + t2.a * 0.28, 0.0, 1.0);\n" +
    "  float fiberTip = smoothstep(0.56, 0.94, fiberH);\n" +
    "  vec2 combed = (texture(uNap, vUv).xy * 255.0 - 128.0) / 127.0;\n" +
    "  float combedLen = length(combed);\n" +
    "  // Subtle top cushion roll-over + lower tactile anchor vignette\n" +
    "  float topRoll = pow(1.0 - smoothstep(0.0, 18.0, cssPos.y), 1.6) * 0.54;\n" +
    "  vec2 normP = p / max(halfSize, vec2(1.0));\n" +
    "  vec2 crownSlope = vec2(normP.x * 0.08, normP.y * 0.12 - topRoll);\n" +
    "  vec2 pressSlope = vec2(0.0);\n" +
    "  float pressCompress = 0.0;\n" +
    "  if (uPress > 0.002) {\n" +
    "    vec2 dp = cssPos - uPointer;\n" +
    "    float g = exp(-dot(dp, dp) / (58.0 * 58.0));\n" +
    "    pressSlope = -dp / 58.0 * g * uPress * 0.56;\n" +
    "    pressCompress = g * uPress;\n" +
    "  }\n" +
    "  vec3 N = normalize(vec3(crownSlope + pressSlope + fiberN * 0.46 + combed * 0.52, 1.0));\n" +
    "  vec3 V = vec3(0.0, 0.0, 1.0);\n" +
    "  vec3 L1 = normalize(vec3(-0.32, -0.68, 0.66));\n" +
    "  vec3 L1Col = mix(vec3(1.0), uLamp, 0.44) * 1.18;\n" +
    "  float napDot = dot(combed, normalize(L1.xy));\n" +
    "  float napGrad = clamp(0.60 - normP.y * 0.44, 0.0, 1.0);\n" +
    "  float napMix = clamp(napGrad * 0.72 + t2.b * 0.16 + napDot * 0.34 - combedLen * 0.10 - pressCompress * 0.36, 0.0, 1.0);\n" +
    "  vec3 baseAlbedo = mix(uDyeAgainst, uDyeWith, napMix);\n" +
    "  vec3 woolAlbedo = pow(max(baseAlbedo, vec3(0.0005)), vec3(mix(1.48, 0.92, fiberAO)));\n" +
    "  woolAlbedo *= clamp(1.0 + (napDot * 0.26 - (1.0 - abs(napDot)) * 0.05 * combedLen), 0.66, 1.26);\n" +
    "  woolAlbedo *= (1.0 - pressCompress * 0.24);\n" +
    "  float NoL1 = max(dot(N, L1), 0.0);\n" +
    "  float wrap1 = clamp((dot(N, L1) + 0.36) / 1.36, 0.0, 1.0);\n" +
    "  float NoV = max(dot(N, V), 0.05);\n" +
    "  vec3 H1 = normalize(L1 + V);\n" +
    "  float charlie = D_Charlie(mix(0.62, 0.42, fiberTip), max(dot(N, H1), 0.0)) * V_Cloth(NoV, max(NoL1, 0.06)) * PI * NoL1;\n" +
    "  vec3 sheenTint = mix(uDyeSheen * 1.28, uLamp * vec3(1.0, 0.84, 0.78), 0.26);\n" +
    "  vec3 ambient = woolAlbedo * 0.30 + uDyeDeep * 0.26 * (1.0 - fiberAO);\n" +
    "  vec3 diffuse = woolAlbedo * (wrap1 * L1Col * 0.92);\n" +
    "  vec3 sheen = sheenTint * (charlie * L1Col * 0.34) * (0.60 + 0.60 * fiberTip) * (1.0 + max(napDot, 0.0) * 0.90);\n" +
    "  vec3 combedRibbon = uDyeSheen * max(napDot, 0.0) * combedLen * 0.16 * (0.65 + 0.7 * fiberTip);\n" +
    "  vec3 topCatch = mix(uDyeSheen * 1.18, uLamp * 0.82, 0.36) * pow(topRoll, 1.4) * (0.28 + 0.22 * fiberTip);\n" +
    "  vec3 col = ambient + diffuse + sheen + combedRibbon + topCatch;\n" +
    "  // Subtle bottom anchor shadow matching the pocket handset deck\n" +
    "  col *= mix(0.76, 1.0, smoothstep(0.0, 42.0, uSize.y - cssPos.y));\n" +
    "  vec3 srgb = toSrgb(col) + (hash21(gl_FragCoord.xy) - 0.5) / 255.0;\n" +
    "  o = vec4(srgb, 1.0);\n" +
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

  var progPad = buildProg(PAD_FRAG);
  var progNap = buildProg(NAP_FRAG);
  if (!progPad || !progNap) return;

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

  var NAP_RES = 128;
  var neutral = new Uint8Array(NAP_RES * NAP_RES * 4);
  for (var i = 0; i < neutral.length; i += 4) {
    neutral[i] = 128;
    neutral[i + 1] = 128;
    neutral[i + 2] = 0;
    neutral[i + 3] = 255;
  }
  function makeNapSlot() {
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
  }
  var napPair = [makeNapSlot(), makeNapSlot()];
  gl.bindFramebuffer(gl.FRAMEBUFFER, null);
  var napIdx = 0;
  var napEnergy = 0;

  pad.insertBefore(canvas, pad.firstChild);
  pad.classList.add("is-felt-gl");

  var w = 0;
  var h = 0;
  var px = 0;
  var py = 0;
  var press = 0;
  var pressTarget = 0;
  var strokes = [];
  var lastLocal = null;
  var dirty = true;
  var rafId = 0;
  var lastTs = 0;

  var lampLin = hexToLinear("#e9dabb");
  var dyeCur = dyeLinear(currentDyeName());
  var dyeTarget = dyeLinear(currentDyeName());

  function schedule() {
    if (!rafId) rafId = window.requestAnimationFrame(tick);
  }

  function lerp3(cur, tgt, t) {
    var moved = false;
    for (var k = 0; k < 3; k++) {
      var diff = tgt[k] - cur[k];
      if (Math.abs(diff) > 0.0005) {
        cur[k] += diff * t;
        moved = true;
      } else {
        cur[k] = tgt[k];
      }
    }
    return moved;
  }

  function measure() {
    var r = pad.getBoundingClientRect();
    if (r.width < 2 || r.height < 2) return;
    w = r.width;
    h = r.height;
    var dpr = Math.min(window.devicePixelRatio || 1, 2);
    var cw = Math.round(w * dpr);
    var ch = Math.round(h * dpr);
    if (canvas.width !== cw || canvas.height !== ch) {
      canvas.width = cw;
      canvas.height = ch;
    }
    dirty = true;
    schedule();
  }

  if (window.ResizeObserver) new ResizeObserver(measure).observe(pad);
  else window.addEventListener("resize", measure, { passive: true });
  measure();

  if (window.MutationObserver) {
    new MutationObserver(function () {
      dyeTarget = dyeLinear(currentDyeName());
      dirty = true;
      schedule();
    }).observe(document.documentElement, { attributes: true, attributeFilter: ["data-dye"] });
  }

  function onPtr(e, comb) {
    if (isReduced()) return;
    var r = pad.getBoundingClientRect();
    if (r.width < 2 || r.height < 2) return;
    var lx = e.clientX - r.left;
    var ly = e.clientY - r.top;
    px = lx;
    py = ly;
    if (comb && lastLocal) {
      var dx = lx - lastLocal[0];
      var dy = ly - lastLocal[1];
      var dist = Math.hypot(dx, dy);
      if (dist > 1.2) {
        strokes.push({
          ax: lastLocal[0],
          ay: lastLocal[1],
          bx: lx,
          by: ly,
          dx: dx / dist,
          dy: dy / dist,
          k: Math.min(0.68, 0.28 + dist * 0.02),
        });
        napEnergy = 1.0;
      }
    }
    lastLocal = [lx, ly];
    dirty = true;
    schedule();
  }

  pad.addEventListener(
    "pointerdown",
    function (e) {
      if (isReduced()) return;
      pressTarget = 1;
      lastLocal = null;
      onPtr(e, false);
    },
    { passive: true },
  );
  pad.addEventListener(
    "pointermove",
    function (e) {
      if (isReduced()) return;
      if (e.buttons > 0 || e.pointerType === "mouse") onPtr(e, true);
    },
    { passive: true },
  );
  function releasePtr() {
    lastLocal = null;
    if (pressTarget > 0) {
      pressTarget = 0;
      dirty = true;
      schedule();
    }
  }
  pad.addEventListener("pointerup", releasePtr, { passive: true });
  pad.addEventListener("pointercancel", releasePtr, { passive: true });
  pad.addEventListener("pointerleave", releasePtr, { passive: true });

  function stepNap(dt) {
    var decay = Math.pow(0.55, dt);
    var sub = 0.005 * dt * 60;
    var runs = strokes.length > 0 ? strokes : [null];
    gl.useProgram(progNap.p);
    gl.viewport(0, 0, NAP_RES, NAP_RES);
    gl.uniform2f(progNap.u.uSize, w, h);
    gl.uniform1f(progNap.u.uR, 34);
    for (var j = 0; j < runs.length; j++) {
      var st = runs[j];
      var src = napPair[napIdx];
      var dst = napPair[1 - napIdx];
      gl.bindFramebuffer(gl.FRAMEBUFFER, dst.fbo);
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, src.tex);
      gl.uniform1i(progNap.u.uPrev, 0);
      gl.uniform1f(progNap.u.uDecay, j === 0 ? decay : 1.0);
      gl.uniform1f(progNap.u.uSub, j === 0 ? sub : 0.0);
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
      napIdx = 1 - napIdx;
    }
    strokes.length = 0;
    napEnergy = Math.max(0, napEnergy - dt * 0.28);
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
  }

  function tick(ts) {
    rafId = 0;
    if (w < 2 || h < 2) return;
    var dt = lastTs ? Math.min(0.05, (ts - lastTs) / 1000) : 0.016;
    lastTs = ts;

    var moving = false;
    var dyeEase = isReduced() ? 1 : 1 - Math.exp(-7 * dt);
    if (lerp3(dyeCur.withC, dyeTarget.withC, dyeEase)) moving = true;
    if (lerp3(dyeCur.against, dyeTarget.against, dyeEase)) moving = true;
    if (lerp3(dyeCur.sheen, dyeTarget.sheen, dyeEase)) moving = true;
    if (lerp3(dyeCur.deep, dyeTarget.deep, dyeEase)) moving = true;

    if (!isReduced()) {
      var dp = pressTarget - press;
      if (Math.abs(dp) > 0.002) {
        press += dp * (1 - Math.exp(-14 * dt));
        moving = true;
      } else {
        press = pressTarget;
      }
      if (strokes.length > 0 || napEnergy > 0.001) {
        stepNap(dt);
        moving = true;
      }
    }

    if (moving || dirty) {
      gl.bindFramebuffer(gl.FRAMEBUFFER, null);
      gl.viewport(0, 0, canvas.width, canvas.height);
      gl.useProgram(progPad.p);
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, atlasTex);
      gl.uniform1i(progPad.u.uAtlas, 0);
      gl.activeTexture(gl.TEXTURE1);
      gl.bindTexture(gl.TEXTURE_2D, napPair[napIdx].tex);
      gl.uniform1i(progPad.u.uNap, 1);
      gl.uniform2f(progPad.u.uSize, w, h);
      gl.uniform2f(progPad.u.uPointer, px, py);
      gl.uniform1f(progPad.u.uPress, press);
      gl.uniform3fv(progPad.u.uDyeWith, dyeCur.withC);
      gl.uniform3fv(progPad.u.uDyeAgainst, dyeCur.against);
      gl.uniform3fv(progPad.u.uDyeSheen, dyeCur.sheen);
      gl.uniform3fv(progPad.u.uDyeDeep, dyeCur.deep);
      gl.uniform3fv(progPad.u.uLamp, lampLin);
      gl.drawArrays(gl.TRIANGLES, 0, 3);
      dirty = false;
    }

    if (moving) schedule();
    else lastTs = 0;
  }
})();
