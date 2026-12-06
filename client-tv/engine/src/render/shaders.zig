const std = @import("std");
const gl = @import("gl.zig").c;

pub const QUAD_VERT_SRC =
    \\#version 300 es
    \\precision highp float;
    \\
    \\layout(location = 0) in vec2 aPos; // 0..1 unit quad
    \\
    \\uniform vec4 uRect;       // x, y, w, h in virtual 1920x1080 space
    \\uniform vec2 uVirtualRes; // (1920.0, 1080.0)
    \\
    \\out vec2 vUv;
    \\out vec2 vLocalPx;
    \\
    \\void main() {
    \\    vUv = aPos;
    \\    vLocalPx = aPos * uRect.zw;
    \\    vec2 px = uRect.xy + vLocalPx;
    \\    vec2 ndc = vec2(
    \\        (px.x / uVirtualRes.x) * 2.0 - 1.0,
    \\        1.0 - (px.y / uVirtualRes.y) * 2.0
    \\    );
    \\    gl_Position = vec4(ndc, 0.0, 1.0);
    \\}
;

/// Interleaved gradient noise dither (+-1 LSB) — kills 8-bit banding on obsidian ramps — and a static
/// warm film grain hash for atmospheric surfaces. Spliced into fragment shaders after the precision line.
pub const DITHER_GLSL =
    \\mediump float ign(highp vec2 p) { return fract(52.9829189 * fract(dot(p, vec2(0.06711056, 0.00583715)))); }
    \\mediump float grainHash(highp vec2 p) { highp vec3 q = fract(vec3(p.xyx) * 0.1031); q += dot(q, q.yzx + 33.33); return fract((q.x + q.y) * q.z); }
    \\mediump vec3 dither8(mediump vec3 c) { return c + (ign(gl_FragCoord.xy) - 0.5) * (2.0 / 255.0); }
    \\
;

fn withDither(comptime body: []const u8) []const u8 {
    const head = "#version 300 es\nprecision mediump float;\n";
    return head ++ DITHER_GLSL ++ body;
}

const SDF_VARYINGS =
    \\VARYING highp vec2 vLocalPx;
    \\flat VARYING highp vec4 vGeometry;
    \\flat VARYING highp vec4 vRadii;
    \\flat VARYING mediump vec4 vColorTop;
    \\flat VARYING mediump vec4 vColorBottom;
    \\flat VARYING mediump vec4 vBorderColor;
    \\flat VARYING mediump vec4 vGlow;
    \\flat VARYING highp vec3 vParams;
    \\flat VARYING mediump vec4 vFillAccent;
    \\flat VARYING mediump vec3 vFeltSheen;
    \\flat VARYING mediump vec3 vFeltDeep;
    \\
;

pub const SDF_RECT_VERT_SRC = "#version 300 es\nprecision highp float;\n#define VARYING out\n" ++ SDF_VARYINGS ++
    \\layout(location=0) in vec4 aRect;
    \\layout(location=1) in vec4 aGeometry;  // box size, glow margin, border width
    \\layout(location=2) in vec4 aRadii;     // tl, tr, br, bl
    \\layout(location=3) in vec4 aColorTop;
    \\layout(location=4) in vec4 aColorBottom;
    \\layout(location=5) in vec4 aBorderColor;
    \\layout(location=6) in vec4 aGlow;     // rgb, strength
    \\layout(location=7) in vec3 aParams;   // glow spread, fill fraction, felt strength
    \\layout(location=8) in vec4 aFillAccent;
    \\layout(location=9) in vec3 aFeltSheen;
    \\layout(location=10) in vec3 aFeltDeep;
    \\uniform vec2 uVirtualRes;
    \\const vec2 CORNER[6] = vec2[](vec2(0,0), vec2(1,0), vec2(1,1), vec2(0,0), vec2(1,1), vec2(0,1));
    \\void main() {
    \\    vLocalPx = CORNER[gl_VertexID] * aRect.zw;
    \\    vec2 px = aRect.xy + vLocalPx;
    \\    gl_Position = vec4((px.x / uVirtualRes.x) * 2.0 - 1.0, 1.0 - (px.y / uVirtualRes.y) * 2.0, 0.0, 1.0);
    \\    vGeometry = aGeometry;
    \\    vRadii = aRadii;
    \\    vColorTop = aColorTop;
    \\    vColorBottom = aColorBottom;
    \\    vBorderColor = aBorderColor;
    \\    vGlow = aGlow;
    \\    vParams = aParams;
    \\    vFillAccent = aFillAccent;
    \\    vFeltSheen = aFeltSheen;
    \\    vFeltDeep = aFeltDeep;
    \\}
;

/// 1. Instanced SDF rectangle with gradients, calibrated Pressed Wool Felt micro-pile texture,
/// inset borders, optical halo and fill bar.
pub const SDF_RECT_FRAG_SRC = withDither("#define VARYING in\n" ++ SDF_VARYINGS ++
    \\#define uBoxSize vGeometry.xy
    \\#define uGlowMargin vGeometry.z
    \\#define uBorderWidth vGeometry.w
    \\#define uColorTop vColorTop
    \\#define uColorBottom vColorBottom
    \\#define uBorderColor vBorderColor
    \\#define uGlowColor vGlow.rgb
    \\#define uGlowStrength vGlow.a
    \\#define uGlowSpread vParams.x
    \\#define uRadii vRadii
    \\#define uFillFrac vParams.y
    \\#define uFeltStrength vParams.z
    \\#define uFillAccent vFillAccent
    \\#define uFeltSheen vFeltSheen
    \\#define uFeltDeep vFeltDeep
    \\
    \\out vec4 fragColor;
    \\
    \\const vec3 FELT_LAMP_RGB = vec3(233.0, 218.0, 187.0) / 255.0;
    \\
    \\highp float feltHash(highp vec2 p) {
    \\    highp vec3 q = fract(vec3(p.xyx) * 0.1031);
    \\    q += dot(q, q.yzx + 33.33);
    \\    return fract((q.x + q.y) * q.z);
    \\}
    \\
    \\float feltNoise(highp vec2 p) {
    \\    highp vec2 i = floor(p);
    \\    highp vec2 f = fract(p);
    \\    vec2 u = f * f * (3.0 - 2.0 * f);
    \\    float a = feltHash(i);
    \\    float b = feltHash(i + vec2(1.0, 0.0));
    \\    float c = feltHash(i + vec2(0.0, 1.0));
    \\    float d = feltHash(i + vec2(1.0, 1.0));
    \\    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y) * 2.0 - 1.0;
    \\}
    \\
    \\highp float sdRoundedBox(highp vec2 p, highp vec2 b, highp vec4 r) {
    \\    // Flat rails and hairlines skip corner selection while keeping the same outside AA.
    \\    highp float rad = 0.0;
    \\    if (any(notEqual(r, vec4(0.0)))) {
    \\        highp float corner = p.x > 0.0 ? (p.y > 0.0 ? r.z : r.y) : (p.y > 0.0 ? r.w : r.x);
    \\        rad = min(corner, min(b.x, b.y));
    \\    }
    \\    highp vec2 q = abs(p) - b + vec2(rad);
    \\    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - rad;
    \\}
    \\
    \\void main() {
    \\    highp vec2 halfSize = uBoxSize * 0.5;
    \\    highp vec2 center = vec2(uGlowMargin) + halfSize;
    \\    highp vec2 p = vLocalPx - center;
    \\    highp float d = sdRoundedBox(p, halfSize, uRadii);
    \\
    \\    float aa = 1.1;
    \\    float fillMask = 1.0 - smoothstep(-aa * 0.5, aa * 0.5, d);
    \\
    \\    float tY = clamp((vLocalPx.y - uGlowMargin) / max(uBoxSize.y, 1.0), 0.0, 1.0);
    \\    vec4 fillCol = all(equal(uColorTop, uColorBottom)) ? uColorTop : mix(uColorTop, uColorBottom, tY);
    \\
    \\    // Calibrated Pressed Wool Felt: dye-locked matte micro-tufts + soft wool depth + top bevel catch.
    \\    // Evaluated strictly in pixel space (zero stretch across aspect ratios) and only on felt surfaces.
    \\    if (uFeltStrength > 0.001 && fillMask > 0.001) {
    \\        highp vec2 local = max(vLocalPx - vec2(uGlowMargin), vec2(0.0));
    \\        highp vec2 fp = local * 0.68;
    \\        float depth = feltNoise(fp * 0.032 + vec2(2.4, -6.1)) * 0.22;
    \\        float tuftMed = feltNoise(fp * 0.54 + vec2(3.1, 7.4));
    \\        float tuftFine = feltNoise(fp * 1.12 - vec2(11.2, -4.7));
    \\        float tuftMicro = feltNoise(fp * 1.68 + vec2(19.7, -8.3));
    \\        float tuftNext = feltNoise((fp + vec2(0.65)) * 0.85 + vec2(3.1, 7.4));
    \\        float relief = (tuftMed - tuftNext) * 0.34;
    \\        float fA = 1.0 - abs(feltNoise(vec2(fp.x * 0.42 + fp.y * 0.28, -fp.x * 0.28 + fp.y * 1.12)));
    \\        float fB = 1.0 - abs(feltNoise(vec2(fp.x * 0.31 - fp.y * 0.44 + 9.2, fp.x * 1.02 + fp.y * 0.25)));
    \\        float fA2 = fA * fA;
    \\        float fB2 = fB * fB;
    \\        float matted = (fA2 * fA2 + fB2 * fB2 - 0.35) * 0.26;
    \\        float topBevel = exp(-local.y / 11.0) * 0.075;
    \\        float sig = (depth + tuftMed * 0.30 + tuftFine * 0.34 + tuftMicro * 0.22 + relief * 0.28 + matted + topBevel) * uFeltStrength;
    \\        if (sig > 0.0) {
    \\            fillCol.rgb = mix(fillCol.rgb, uFeltSheen, clamp(sig * 0.24, 0.0, 0.62));
    \\        } else {
    \\            fillCol.rgb = mix(fillCol.rgb, uFeltDeep, clamp(-sig * 0.26, 0.0, 0.62));
    \\        }
    \\        float crest = max(0.0, tuftFine * 0.55 + tuftMicro * 0.45 - 0.48) * 1.35 * uFeltStrength;
    \\        if (crest > 0.001) {
    \\            fillCol.rgb = mix(fillCol.rgb, FELT_LAMP_RGB, clamp(crest * 0.042, 0.0, 0.13));
    \\        }
    \\    }
    \\
    \\    // Optional internal progress fill (e.g., Instant Trailer dwell bar)
    \\    if (uFillFrac > 0.001) {
    \\        float tX = clamp((vLocalPx.x - uGlowMargin) / max(uBoxSize.x, 1.0), 0.0, 1.0);
    \\        float barMask = 1.0 - smoothstep(uFillFrac - 0.01, uFillFrac + 0.01, tX);
    \\        fillCol.rgb = mix(fillCol.rgb, uFillAccent.rgb, barMask * uFillAccent.a);
    \\    }
    \\
    \\    // Crisp inset border
    \\    vec4 col = vec4(fillCol.rgb, fillCol.a * fillMask);
    \\    if (uBorderWidth > 0.05 && uBorderColor.a > 0.001) {
    \\        float innerEdge = 1.0 - smoothstep(-uBorderWidth - aa * 0.5, -uBorderWidth + aa * 0.5, d);
    \\        float borderMask = clamp(fillMask - innerEdge, 0.0, 1.0);
    \\        col.rgb = mix(col.rgb, uBorderColor.rgb, borderMask * uBorderColor.a);
    \\        col.a = max(col.a, borderMask * uBorderColor.a);
    \\    }
    \\
    \\    // Soft optical outer focus halo
    \\    if (uGlowStrength > 0.001 && d > -1.0) {
    \\        float spread = max(uGlowSpread, 4.0);
    \\        float glow = exp(-max(d, 0.0) / (spread * 0.42)) * (1.0 - smoothstep(spread * 0.55, spread * 1.15, d));
    \\        float outerOnly = 1.0 - fillMask;
    \\        float ga = glow * uGlowStrength * outerOnly;
    \\        vec3 outRgb = (col.rgb * col.a + uGlowColor * ga) / max(col.a + ga, 0.0001);
    \\        col = vec4(outRgb, clamp(col.a + ga, 0.0, 1.0));
    \\    }
    \\
    \\    if (col.a < 0.002) {
    \\        fragColor = vec4(0.0);
    \\        return;
    \\    }
    \\    // Dither scaled by coverage so translucent glass/plates also land within +-1 LSB of the final pixel
    \\    col.rgb += (ign(gl_FragCoord.xy) - 0.5) * (2.0 / 255.0) / max(col.a, 0.25);
    \\    fragColor = col;
    \\}
);

/// 2A. Offscreen 9-tap separable Gaussian blur (240x135 FBO). The first tap set downsamples.
/// Every pass reads and writes the same UV orientation: (u, 1 - v) maps to the FBO's storage rows.
/// Taps are accumulated in linear light (square on read, sqrt on write) so blurs never darken.
pub const BLUR_FRAG_SRC =
    \\#version 300 es
    \\precision mediump float;
    \\
    \\in highp vec2 vUv;
    \\
    \\uniform sampler2D uTex0;
    \\uniform highp vec2 uDirection;  // (stepX, 0) or (0, stepY) in uv units
    \\
    \\out vec4 fragColor;
    \\
    \\vec3 lin(vec3 c) { return c * c; }
    \\
    \\void main() {
    \\    highp vec2 uv = vec2(vUv.x, 1.0 - vUv.y);
    \\    vec3 acc = lin(texture(uTex0, uv).rgb) * 0.2270270270;
    \\    acc += lin(texture(uTex0, uv + uDirection * 1.3846153846).rgb) * 0.3162162162;
    \\    acc += lin(texture(uTex0, uv - uDirection * 1.3846153846).rgb) * 0.3162162162;
    \\    acc += lin(texture(uTex0, uv + uDirection * 3.2307692308).rgb) * 0.0702702703;
    \\    acc += lin(texture(uTex0, uv - uDirection * 3.2307692308).rgb) * 0.0702702703;
    \\    fragColor = vec4(sqrt(acc), 1.0);
    \\}
;

// Endpoint blurs are stored in display space; blend their luminance in linear light.
const MIX_BLUR_GLSL =
    \\uniform sampler2D uBlurTex0;
    \\uniform sampler2D uBlurTex1;
    \\vec3 sampleBlur(highp vec2 uv, float t) {
    \\    if (t <= 0.0) return texture(uBlurTex0, uv).rgb;
    \\    if (t >= 1.0) return texture(uBlurTex1, uv).rgb;
    \\    vec3 a = texture(uBlurTex0, uv).rgb;
    \\    vec3 b = texture(uBlurTex1, uv).rgb;
    \\    return sqrt(mix(a * a, b * b, t));
    \\}
    \\
;

/// 2B. Ambient Backdrop Composite — Velvet v3 2AM OLED Mineral Obsidian (#0A0908) with
/// mode 0: full-bleed hero art (right/top) on clean obsidian ground behind the title column,
/// mode 1: calm obsidian with a whisper of blurred art, mode 2: editorial umber left column,
/// mode 3: Monolith Settings room with fixed quiet Oxblood sheen overhead throw.
/// The active film's curated Swatch Book dye lifts the floor by at most 8% (0% for neutral art).
pub const BACKDROP_COMP_FRAG_SRC = withDither(MIX_BLUR_GLSL ++
    \\in highp vec2 vUv;
    \\
    \\uniform sampler2D uSharpTex0;
    \\uniform sampler2D uSharpTex1;
    \\uniform float uCrossfade;
    \\uniform vec3 uAmbientRgb;
    \\uniform vec3 uLampRgb;
    \\uniform float uMode;     // 0 hero, 1 calm, 2 editorial, 3 monolith
    \\uniform float uHeroFrac; // hero art height / 1080
    \\
    \\out vec4 fragColor;
    \\
    \\const vec3 CANVAS = vec3(10.0, 9.0, 8.0) / 255.0;
    \\
    \\void main() {
    \\    if (uMode >= 2.5) {
    \\        // Monolith room (Settings): pure Mineral Obsidian floor with one quiet Oxblood sheen throw,
    \\        // completely independent of any prior poster's blur or ambient tint.
    \\        vec3 col = CANVAS;
    \\        float throwMask = exp(-length((vUv - vec2(0.50, -0.14)) * vec2(0.85, 1.65)) * 2.3);
    \\        col += uLampRgb * throwMask * 0.10;
    \\        col += (grainHash(gl_FragCoord.xy) - 0.5) * (2.4 / 255.0) * vec3(1.0, 0.96, 0.9);
    \\        fragColor = vec4(dither8(col), 1.0);
    \\        return;
    \\    }
    \\    vec3 blurred = sampleBlur(vUv, uCrossfade);
    \\    // Curated Swatch Book floor tint: <= 8% lift over Mineral Obsidian (0 for neutral titles).
    \\    vec3 floorCol = CANVAS + uAmbientRgb * 0.08;
    \\    vec3 col = floorCol;
    \\    if (uMode < 0.5) {
    \\        // Title & synopsis column (x < ~770px) sits on clean obsidian; art holds through the tab bar.
    \\        float xMask = smoothstep(0.40, 0.66, vUv.x);
    \\        float yMask = 1.0 - smoothstep(uHeroFrac * 0.70, uHeroFrac * 1.06, vUv.y);
    \\        float vis = xMask * yMask;
    \\        if (vis > 0.001) {
    \\            vec3 sharp;
    \\            if (uCrossfade >= 0.999) {
    \\                sharp = textureLod(uSharpTex1, vUv, 0.0).rgb;
    \\            } else if (uCrossfade <= 0.001) {
    \\                sharp = textureLod(uSharpTex0, vUv, 0.0).rgb;
    \\            } else {
    \\                sharp = mix(textureLod(uSharpTex0, vUv, 0.0).rgb, textureLod(uSharpTex1, vUv, 0.0).rgb, uCrossfade);
    \\            }
    \\            vec3 art = mix(blurred, sharp, 0.95);
    \\            col = mix(floorCol, art * 0.95, vis * 0.97);
    \\        }
    \\        // Soft top vignette so the wordmark & clock always sit on calm ground
    \\        col = mix(col, floorCol, (1.0 - smoothstep(0.0, 0.14, vUv.y)) * 0.45);
    \\        // Faint ambient spill under the hero keeps the poster wall from feeling pasted on
    \\        col += blurred * (1.0 - yMask) * 0.035 * smoothstep(0.15, 0.75, vUv.x);
    \\    } else if (uMode < 1.5) {
    \\        float aura = exp(-length((vUv - vec2(0.80, 0.18)) * vec2(1.25, 1.0)) * 2.6);
    \\        col = mix(floorCol, blurred * 0.55 + floorCol * 0.45, aura * 0.28);
    \\    } else {
    \\        float left = 1.0 - smoothstep(0.30, 0.40, vUv.x);
    \\        vec3 umber = vec3(26.0, 22.0, 19.0) / 255.0;
    \\        col = mix(floorCol, umber, left * (0.55 + 0.45 * (1.0 - vUv.y)));
    \\        float aura = exp(-length((vUv - vec2(0.16, 0.12)) * vec2(1.3, 1.0)) * 2.4);
    \\        col = mix(col, blurred * 0.6 + col * 0.4, aura * 0.22);
    \\    }
    \\    // Single quiet dyed nap lamp bloom (top-left, behind the title)
    \\    col += uLampRgb * exp(-length((vUv - vec2(0.10, 0.16)) * vec2(1.7, 1.0)) * 3.6) * 0.08;
    \\    // Static warm film grain (+-1.2 LSB) + IGN dither: zero banding on 8-bit panels
    \\    col += (grainHash(gl_FragCoord.xy) - 0.5) * (2.4 / 255.0) * vec3(1.0, 0.96, 0.9);
    \\    fragColor = vec4(dither8(col), 1.0);
    \\}
);

pub const CARD_TEXTURE_UNITS = 8;

const CARD_VARYINGS =
    \\VARYING highp vec2 vLocalPx;
    \\flat VARYING highp vec4 vGeometry;
    \\flat VARYING mediump vec4 vLight;
    \\flat VARYING mediump vec3 vAccent;
    \\flat VARYING highp vec4 vDecor;
    \\flat VARYING mediump int vTexture;
    \\
;

const MEDIA_CARD_VERT_SRC = "#version 300 es\nprecision highp float;\n#define VARYING out\n" ++ CARD_VARYINGS ++
    \\layout(location=0) in vec4 aRect;
    \\layout(location=1) in vec4 aGeometry; // size, margin, radius
    \\layout(location=2) in vec4 aLight;    // luminance, halo, breathing enabled, scrim
    \\layout(location=3) in vec3 aAccent;
    \\layout(location=4) in vec4 aDecor;    // progress, hairline, inset, alpha
    \\layout(location=5) in float aTexture;
    \\uniform vec2 uVirtualRes;
    \\uniform float uHaloBreath;
    \\const vec2 CORNER[6] = vec2[](vec2(0,0), vec2(1,0), vec2(1,1), vec2(0,0), vec2(1,1), vec2(0,1));
    \\void main() {
    \\    vLocalPx = CORNER[gl_VertexID] * aRect.zw;
    \\    vec2 px = aRect.xy + vLocalPx;
    \\    gl_Position = vec4((px.x / uVirtualRes.x) * 2.0 - 1.0, 1.0 - (px.y / uVirtualRes.y) * 2.0, 0.0, 1.0);
    \\    vGeometry = aGeometry;
    \\    vLight = vec4(aLight.xy, aLight.z != 0.0 ? uHaloBreath : 1.0, aLight.w);
    \\    vAccent = aAccent;
    \\    vDecor = aDecor;
    \\    vTexture = int(aTexture);
    \\}
;

// GLES 3.0 requires constant sampler indices. A flat, per-card selector keeps each card's native
// texture and mip chain (no atlas resampling or padded array layers).
const CARD_SAMPLE = blk: {
    var src: []const u8 = std.fmt.comptimePrint("uniform sampler2D uCards[{d}];\n", .{CARD_TEXTURE_UNITS});
    src = src ++ "vec3 sampleCard(highp vec2 uv, highp vec2 dx, highp vec2 dy) {\n switch (vTexture) {\n";
    for (0..CARD_TEXTURE_UNITS) |i| {
        src = src ++ std.fmt.comptimePrint("case {d}: return textureGrad(uCards[{d}], uv, dx, dy).rgb;\n", .{ i, i });
    }
    break :blk src ++ "default: return vec3(0.0); }\nreturn vec3(0.0);\n}\n";
};

/// 3. Instanced textured media card with luminance, palette halo and optional progress pill.
pub const MEDIA_CARD_FRAG_SRC = withDither("#define VARYING in\n" ++ CARD_VARYINGS ++ CARD_SAMPLE ++
    \\#define uBoxSize vGeometry.xy
    \\#define uGlowMargin vGeometry.z
    \\#define uRadius vGeometry.w
    \\#define uLuminance vLight.x
    \\#define uHalo vLight.y
    \\#define uBreath vLight.z
    \\#define uBottomScrim vLight.w
    \\#define uProgress vDecor.x
    \\#define uHairline vDecor.y
    \\#define uBarInset vDecor.z
    \\#define uAlpha vDecor.w
    \\#define uFocusRgb vAccent
    \\
    \\out vec4 fragColor;
    \\
    \\const vec3 INK = vec3(242.0, 239.0, 234.0) / 255.0;
    \\const vec3 CANVAS = vec3(10.0, 9.0, 8.0) / 255.0;
    \\
    \\highp float sdRound(highp vec2 p, highp vec2 b, highp float r) {
    \\    highp vec2 q = abs(p) - b + vec2(r);
    \\    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
    \\}
    \\
    \\void main() {
    \\    highp vec2 halfSize = uBoxSize * 0.5;
    \\    highp vec2 center = vec2(uGlowMargin) + halfSize;
    \\    highp vec2 p = vLocalPx - center;
    \\    highp float d = sdRound(p, halfSize, uRadius);
    \\    float aa = 1.0;
    \\    float cardMask = 1.0 - smoothstep(-aa * 0.5, aa * 0.5, d);
    \\
    \\    highp vec2 local = vLocalPx - vec2(uGlowMargin);
    \\    highp vec2 cardUv = clamp(local / max(uBoxSize, vec2(1.0)), 0.0, 1.0);
    \\    // Derivatives must be taken before branching on coverage. Scale them to retain the -0.5 mip bias.
    \\    highp vec2 dx = dFdx(cardUv) * 0.70710678;
    \\    highp vec2 dy = dFdy(cardUv) * 0.70710678;
    \\    vec3 rgb = vec3(0.0);
    \\    if (cardMask > 0.001) {
    \\        rgb = sampleCard(cardUv, dx, dy) * uLuminance;
    \\    }
    \\
    \\    if (uBottomScrim > 0.001) {
    \\        float s = smoothstep(0.34, 1.0, cardUv.y);
    \\        s = pow(s, 1.35);
    \\        rgb = mix(rgb, CANVAS, s * uBottomScrim);
    \\    }
    \\
    \\    // Inset 3px Warm Ivory progress pill, 14px above the bottom edge (neutral on artwork)
    \\    if (uProgress >= 0.0) {
    \\        float barW = max(uBoxSize.x - uBarInset * 2.0, 8.0);
    \\        vec2 bc = vec2(uBarInset + barW * 0.5, uBoxSize.y - 14.0 - 1.5);
    \\        float db = sdRound(local - bc, vec2(barW * 0.5, 1.5), 1.5);
    \\        float barMask = 1.0 - smoothstep(-0.6, 0.6, db);
    \\        float fillX = uBarInset + barW * clamp(uProgress, 0.0, 1.0);
    \\        float filled = 1.0 - smoothstep(fillX - 0.6, fillX + 0.6, local.x);
    \\        vec3 track = mix(rgb * 0.35, INK, 0.16);
    \\        vec3 barCol = mix(track, INK, filled);
    \\        rgb = mix(rgb, barCol, barMask * mix(0.82, 1.0, filled));
    \\    }
    \\
    \\    vec4 col = vec4(rgb, cardMask);
    \\
    \\    // Quiet ivory hairline rim on unfocused artwork
    \\    if (uHairline > 0.5) {
    \\        float rim = clamp(cardMask - (1.0 - smoothstep(-1.5, -0.5, d)), 0.0, 1.0);
    \\        col.rgb = mix(col.rgb, INK, rim * 0.10 * (1.0 - uHalo));
    \\    }
    \\
    \\    if (uHalo > 0.01) {
    \\        // 0..3px Obsidian keyline separating bright posters, then 3..6px Warm Ivory focus ring
    \\        float keyline = smoothstep(-0.3, 0.5, d) * (1.0 - smoothstep(2.6, 3.3, d));
    \\        float ring = smoothstep(2.6, 3.3, d) * (1.0 - smoothstep(5.6, 6.4, d));
    \\        // Quiet Swatch Book sheen bloom beyond the ivory ring (2AM OLED calm)
    \\        float bloom = exp(-max(d - 6.0, 0.0) / (uGlowMargin * 0.32)) * (1.0 - smoothstep(uGlowMargin * 0.6, uGlowMargin * 1.0, d)) * step(6.0, d);
    \\        float outside = 1.0 - cardMask;
    \\        float ka = keyline * 0.92 * uHalo * outside;
    \\        float ra = ring * 0.98 * uHalo * outside;
    \\        float ba = bloom * 0.30 * uBreath * uHalo * outside * (1.0 - ring) * (1.0 - keyline);
    \\        float ga = ka + ra + ba;
    \\        vec3 glowRgb = (CANVAS * ka + INK * ra + uFocusRgb * ba) / max(ga, 0.0001);
    \\        vec3 outRgb = (col.rgb * col.a + glowRgb * ga) / max(col.a + ga, 0.0001);
    \\        col = vec4(outRgb, clamp(col.a + ga, 0.0, 1.0));
    \\    }
    \\
    \\    col.a *= uAlpha;
    \\    if (col.a < 0.002) {
    \\        fragColor = vec4(0.0);
    \\        return;
    \\    }
    \\    col.rgb += (ign(gl_FragCoord.xy) - 0.5) * (2.0 / 255.0) / max(col.a, 0.25);
    \\    fragColor = col;
    \\}
);

/// 4. Quiet circular watched check / in-progress ring (Fable episodes & seasons)
pub const RADIAL_PIE_FRAG_SRC =
    \\#version 300 es
    \\precision highp float;
    \\
    \\in vec2 vUv;
    \\
    \\uniform float uFraction; // 0..1
    \\uniform float uWatched;  // > 0.5 renders circled checkmark
    \\uniform vec3 uAccentRgb;
    \\uniform float uAlpha;
    \\
    \\out vec4 fragColor;
    \\
    \\const vec3 INK = vec3(242.0, 239.0, 234.0) / 255.0;
    \\
    \\float sdSegment(vec2 p, vec2 a, vec2 b) {
    \\    vec2 pa = p - a, ba = b - a;
    \\    float h = clamp(dot(pa, ba) / dot(ba, ba), 0.0, 1.0);
    \\    return length(pa - ba * h);
    \\}
    \\
    \\void main() {
    \\    vec2 p = vUv * 2.0 - 1.0;
    \\    float r = length(p);
    \\    float aa = 0.07;
    \\    float ringW = 0.085;
    \\    float ring = 1.0 - smoothstep(ringW - aa, ringW + aa, abs(r - 0.84));
    \\    vec3 col = INK;
    \\    float a = 0.0;
    \\    if (uWatched > 0.5) {
    \\        float disc = 1.0 - smoothstep(0.84 - aa, 0.84 + aa, r);
    \\        float d1 = sdSegment(p, vec2(-0.36, 0.02), vec2(-0.10, 0.28));
    \\        float d2 = sdSegment(p, vec2(-0.10, 0.28), vec2(0.38, -0.24));
    \\        float ck = 1.0 - smoothstep(0.075 - aa * 0.6, 0.075 + aa * 0.6, min(d1, d2));
    \\        float rimW = 0.045;
    \\        float rim = 1.0 - smoothstep(rimW - aa, rimW + aa, abs(r - 0.86));
    \\        a = max(max(rim * 0.32, ck * 0.95), disc * 0.14);
    \\    } else {
    \\        float angle = atan(p.x, -p.y);
    \\        float normA = fract(angle / 6.28318530718);
    \\        float arc = (uFraction > 0.005) ? (1.0 - smoothstep(uFraction - 0.01, uFraction + 0.01, normA)) : 0.0;
    \\        col = mix(INK, uAccentRgb, arc);
    \\        a = ring * mix(0.26, 1.0, arc);
    \\    }
    \\    a *= uAlpha;
    \\    fragColor = a < 0.003 ? vec4(0.0) : vec4(col, a);
    \\}
;

/// 5. Scrub bar — debossed Obsidian groove, slim ivory track, Swatch Book Line fill, ivory thumb when focused.
/// Intro/recap spans mark by subtraction: thinning the track cleanly to a 2px centreline in the same ink.
pub const SCRUB_BAR_FRAG_SRC =
    \\#version 300 es
    \\precision highp float;
    \\
    \\in vec2 vLocalPx;
    \\
    \\uniform vec2 uSize;
    \\uniform float uFraction;
    \\uniform float uFocused;
    \\uniform vec3 uAccentRgb;
    \\uniform float uAlpha;
    \\uniform float uThin;
    \\uniform vec4 uSkipSpan0; // (start0, end0, start1, end1) normalized 0..1
    \\uniform vec4 uSkipSpan1; // (start2, end2, start3, end3) normalized 0..1
    \\uniform vec4 uTick0;     // normalized chapter ticks 0..3 (0 = unused)
    \\uniform vec4 uTick1;     // normalized chapter ticks 4..7
    \\uniform vec4 uTick2;     // normalized chapter ticks 8..11
    \\uniform vec4 uTick3;     // normalized chapter ticks 12..15
    \\uniform float uHotTick;  // Chapter Snap: magnetized chapter start (0 = none)
    \\
    \\out vec4 fragColor;
    \\
    \\const vec3 INK = vec3(242.0, 239.0, 234.0) / 255.0;
    \\const vec3 CANVAS = vec3(10.0, 9.0, 8.0) / 255.0;
    \\
    \\float sdRound(vec2 p, vec2 b, float r) {
    \\    vec2 q = abs(p) - b + vec2(r);
    \\    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
    \\}
    \\
    \\float spanMask(float u, float s, float e, float aa) {
    \\    if (e <= s) return 0.0;
    \\    return smoothstep(s - aa, s + aa, u) * (1.0 - smoothstep(e - aa, e + aa, u));
    \\}
    \\
    \\float tickHit(float px, float py, float cy, float padX, float trackW, float halfH, float fillX, float focused, float u) {
    \\    if (u < 0.015 || u > 0.985) return 0.0;
    \\    float tx = padX + trackW * u;
    \\    if (focused > 0.5 && abs(tx - fillX) < 12.0) return 0.0;
    \\    float dx = abs(px - tx);
    \\    float dy = abs(py - cy);
    \\    float mx = 1.0 - smoothstep(0.6, 1.35, dx);
    \\    float my = 1.0 - smoothstep(halfH - 0.6, halfH + 0.5, dy);
    \\    return mx * my;
    \\}
    \\
    \\float tickGroup(vec4 g, float px, float py, float cy, float padX, float trackW, float halfH, float fillX, float focused) {
    \\    float m = tickHit(px, py, cy, padX, trackW, halfH, fillX, focused, g.x);
    \\    m = max(m, tickHit(px, py, cy, padX, trackW, halfH, fillX, focused, g.y));
    \\    m = max(m, tickHit(px, py, cy, padX, trackW, halfH, fillX, focused, g.z));
    \\    m = max(m, tickHit(px, py, cy, padX, trackW, halfH, fillX, focused, g.w));
    \\    return m;
    \\}
    \\
    \\void main() {
    \\    float cy = uSize.y * 0.5;
    \\    float baseH = (uThin > 0.5) ? 3.0 : mix(4.0, 6.0, uFocused);
    \\    float padX = (uThin > 0.5) ? 0.0 : 10.0;
    \\    float trackW = max(uSize.x - padX * 2.0, 10.0);
    \\    float trackH = baseH;
    \\    if (uThin < 0.5) {
    \\        float u = (vLocalPx.x - padX) / trackW;
    \\        float aa = 1.5 / trackW;
    \\        float inSkip = 0.0;
    \\        inSkip = max(inSkip, spanMask(u, uSkipSpan0.x, uSkipSpan0.y, aa));
    \\        inSkip = max(inSkip, spanMask(u, uSkipSpan0.z, uSkipSpan0.w, aa));
    \\        inSkip = max(inSkip, spanMask(u, uSkipSpan1.x, uSkipSpan1.y, aa));
    \\        inSkip = max(inSkip, spanMask(u, uSkipSpan1.z, uSkipSpan1.w, aa));
    \\        trackH = mix(baseH, 2.0, inSkip);
    \\    }
    \\    float trackR = trackH * 0.5;
    \\    vec2 tp = vLocalPx - vec2(padX + trackW * 0.5, cy);
    \\    float dTrack = sdRound(tp, vec2(trackW * 0.5, trackR), trackR);
    \\    float trackMask = 1.0 - smoothstep(-0.6, 0.6, dTrack);
    \\    vec4 col = vec4(0.0);
    \\    if (uThin < 0.5) {
    \\        // Debossed 12px/14px Obsidian groove so dyed Line fills keep >= 3:1 contrast over bright frames.
    \\        float grooveR = mix(6.0, 7.0, uFocused);
    \\        float dGroove = sdRound(tp, vec2(trackW * 0.5 + 4.0, grooveR), grooveR);
    \\        float grooveMask = 1.0 - smoothstep(-0.6, 0.6, dGroove);
    \\        col = vec4(CANVAS, grooveMask * 0.80);
    \\    }
    \\    if (trackMask > 0.001) {
    \\        float ta = trackMask * 0.22;
    \\        float outA = ta + col.a * (1.0 - ta);
    \\        col.rgb = (INK * ta + col.rgb * col.a * (1.0 - ta)) / max(outA, 0.0001);
    \\        col.a = outA;
    \\    }
    \\
    \\    float fillW = trackW * clamp(uFraction, 0.0, 1.0);
    \\    if (vLocalPx.x - padX <= fillW && trackMask > 0.001) {
    \\        vec3 fCol = (uThin > 0.5) ? INK : uAccentRgb;
    \\        float fa = trackMask * 0.96;
    \\        col.rgb = mix(col.rgb, fCol, fa);
    \\        col.a = max(col.a, fa);
    \\    }
    \\    if (uThin < 0.5) {
    \\        float fillX = padX + fillW;
    \\        float tickHalfH = mix(3.5, 5.0, uFocused);
    \\        float tm = tickGroup(uTick0, vLocalPx.x, vLocalPx.y, cy, padX, trackW, tickHalfH, fillX, uFocused);
    \\        tm = max(tm, tickGroup(uTick1, vLocalPx.x, vLocalPx.y, cy, padX, trackW, tickHalfH, fillX, uFocused));
    \\        tm = max(tm, tickGroup(uTick2, vLocalPx.x, vLocalPx.y, cy, padX, trackW, tickHalfH, fillX, uFocused));
    \\        tm = max(tm, tickGroup(uTick3, vLocalPx.x, vLocalPx.y, cy, padX, trackW, tickHalfH, fillX, uFocused));
    \\        if (tm > 0.001) {
    \\            bool behind = (vLocalPx.x <= fillX);
    \\            vec3 tickCol = behind ? uAccentRgb : INK;
    \\            float tickAlpha = tm * (behind ? 0.88 : 0.36);
    \\            col.rgb = mix(col.rgb, tickCol, clamp(tickAlpha * 1.4, 0.0, 1.0));
    \\            col.a = max(col.a, tickAlpha);
    \\        }
    \\        if (uHotTick > 0.0) {
    \\            // Chapter Snap detent: a taller Warm Ivory notch that stands proud of the thumb.
    \\            float hx = padX + trackW * uHotTick;
    \\            float hmx = 1.0 - smoothstep(1.1, 2.0, abs(vLocalPx.x - hx));
    \\            float hmy = 1.0 - smoothstep(16.4, 17.4, abs(vLocalPx.y - cy));
    \\            float hm = hmx * hmy;
    \\            col.rgb = mix(col.rgb, INK, hm);
    \\            col.a = max(col.a, hm * 0.96);
    \\        }
    \\        float dThumb = length(vLocalPx - vec2(fillX, cy));
    \\        float halo = (1.0 - smoothstep(10.0, 18.5, dThumb)) * 0.32 * uFocused;
    \\        float thumbMask = (1.0 - smoothstep(8.8, 10.4, dThumb)) * uFocused;
    \\        col.rgb = mix(col.rgb, uAccentRgb, halo);
    \\        col.a = max(col.a, halo);
    \\        col.rgb = mix(col.rgb, INK, thumbMask);
    \\        col.a = max(col.a, thumbMask);
    \\    }
    \\    col.a *= uAlpha;
    \\    fragColor = col.a < 0.002 ? vec4(0.0) : col;
    \\}
;

/// 5B. Velvet v3 Notched Swatch SDF mark (two-tone diagonal nap split + pinking-shears bottom V-notch).
pub const BRAND_SWATCH_FRAG_SRC =
    \\#version 300 es
    \\precision highp float;
    \\
    \\in vec2 vUv;
    \\
    \\uniform vec4 uWithCol;
    \\uniform vec4 uSheenCol;
    \\uniform float uAlpha;
    \\
    \\out vec4 fragColor;
    \\
    \\float sdRoundBox(vec2 p, vec2 b, float r) {
    \\    vec2 q = abs(p) - b + vec2(r);
    \\    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
    \\}
    \\
    \\void main() {
    \\    // 100x100 master viewBox coordinates (matching assets/brand/velvet-mark-color.svg)
    \\    vec2 p = vUv * 100.0;
    \\    float dBox = sdRoundBox(p - vec2(50.0, 50.0), vec2(43.75, 43.75), 12.5);
    \\    // Bottom pinking-shears V-notch triangle: (40.625, 93.75) -> (50.0, 81.25) -> (59.375, 93.75)
    \\    // Subtract notch from rounded square (positive notchSlope = inside notch cutout):
    \\    float notchSlope = (p.y - 81.25) * 0.75 - abs(p.x - 50.0);
    \\    float dShape = max(dBox, notchSlope * 0.8);
    \\    float aa = 3.2; // ~1px on 28px swatch
    \\    float mask = 1.0 - smoothstep(-aa * 0.5, aa * 0.5, dShape);
    \\    if (mask < 0.004) discard;
    \\    // Diagonal nap split from (93.75, 21.875) to (15.625, 93.75)
    \\    vec2 a = vec2(93.75, 21.875);
    \\    vec2 b = vec2(15.625, 93.75);
    \\    vec2 ab = b - a;
    \\    float side = ((p.x - a.x) * ab.y - (p.y - a.y) * ab.x) / length(ab);
    \\    float sheenMix = 1.0 - smoothstep(-aa * 0.5, aa * 0.5, side);
    \\    vec3 rgb = mix(uWithCol.rgb, uSheenCol.rgb, sheenMix);
    \\    float outA = mask * uAlpha;
    \\    fragColor = vec4(rgb, outA);
    \\}
;

/// 6. Clean Geometric SDF Vector Icons (Left Rail + Playback OSD)
pub const ICON_FRAG_SRC =
    \\#version 300 es
    \\precision highp float;
    \\
    \\in vec2 vUv;
    \\
    \\uniform int uIcon;
    \\uniform vec4 uColor;
    \\
    \\out vec4 fragColor;
    \\
    \\float sdBox(vec2 p, vec2 b, float r) {
    \\    vec2 q = abs(p) - b + vec2(r);
    \\    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
    \\}
    \\
    \\float sdSeg(vec2 p, vec2 a, vec2 b) {
    \\    vec2 pa = p - a, ba = b - a;
    \\    float h = clamp(dot(pa, ba) / dot(ba, ba), 0.0, 1.0);
    \\    return length(pa - ba * h);
    \\}
    \\
    \\void main() {
    \\    vec2 p = vUv * 2.0 - 1.0; // -1..1
    \\    float d = 1.0;
    \\
    \\    if (uIcon == 0) {
    \\        // Movies: film clapper rectangle with top bar
    \\        float outer = sdBox(p, vec2(0.76, 0.62), 0.14);
    \\        float inner = sdBox(p - vec2(0.0, 0.14), vec2(0.56, 0.34), 0.06);
    \\        d = max(outer, -inner);
    \\    } else if (uIcon == 1) {
    \\        // TV: widescreen monitor + stand
    \\        float frame = abs(sdBox(p - vec2(0.0, -0.10), vec2(0.78, 0.52), 0.12)) - 0.09;
    \\        float stand = sdSeg(p, vec2(-0.36, 0.66), vec2(0.36, 0.66)) - 0.08;
    \\        float neck = sdSeg(p, vec2(0.0, 0.42), vec2(0.0, 0.66)) - 0.08;
    \\        d = min(frame, min(stand, neck));
    \\    } else if (uIcon == 2) {
    \\        // Anime: crisp 4-point spark star
    \\        vec2 q = abs(p);
    \\        float s1 = (q.x * 0.85 + q.y * 0.28) - 0.32;
    \\        float s2 = (q.y * 0.85 + q.x * 0.28) - 0.32;
    \\        d = min(max(s1, q.x - 0.82), max(s2, q.y - 0.82));
    \\    } else if (uIcon == 3) {
    \\        // Search: magnifying glass
    \\        float ring = abs(length(p - vec2(-0.14, -0.14)) - 0.46) - 0.10;
    \\        float handle = sdSeg(p, vec2(0.20, 0.20), vec2(0.72, 0.72)) - 0.11;
    \\        d = min(ring, handle);
    \\    } else if (uIcon == 4) {
    \\        // Settings: gear ring + inner hole
    \\        float a = atan(p.y, p.x);
    \\        float teeth = 0.58 + 0.14 * cos(a * 6.0);
    \\        float outer = length(p) - teeth;
    \\        float hole = 0.26 - length(p);
    \\        d = max(outer, hole);
    \\    } else if (uIcon == 5) {
    \\        // Play triangle
    \\        vec2 q = p;
    \\        float e1 = -q.x - 0.42;
    \\        float e2 = (q.x - 0.62) * 0.56 + q.y * 0.82;
    \\        float e3 = (q.x - 0.62) * 0.56 - q.y * 0.82;
    \\        d = max(e1, max(e2, e3));
    \\    } else if (uIcon == 6) {
    \\        // Pause bars
    \\        float b1 = sdBox(p - vec2(-0.34, 0.0), vec2(0.18, 0.64), 0.08);
    \\        float b2 = sdBox(p - vec2(0.34, 0.0), vec2(0.18, 0.64), 0.08);
    \\        d = min(b1, b2);
    \\    } else if (uIcon == 7) {
    \\        // Audio: speaker wave bars
    \\        float b1 = sdBox(p - vec2(-0.48, 0.0), vec2(0.10, 0.28), 0.06);
    \\        float b2 = sdBox(p - vec2(-0.16, 0.0), vec2(0.10, 0.64), 0.06);
    \\        float b3 = sdBox(p - vec2(0.16, 0.0), vec2(0.10, 0.46), 0.06);
    \\        float b4 = sdBox(p - vec2(0.48, 0.0), vec2(0.10, 0.72), 0.06);
    \\        d = min(min(b1, b2), min(b3, b4));
    \\    } else if (uIcon == 8) {
    \\        // Subtitles: rounded box with 2 caption lines
    \\        float frame = abs(sdBox(p, vec2(0.76, 0.56), 0.14)) - 0.08;
    \\        float l1 = sdSeg(p, vec2(-0.42, 0.06), vec2(0.42, 0.06)) - 0.07;
    \\        float l2 = sdSeg(p, vec2(-0.42, 0.30), vec2(0.16, 0.30)) - 0.07;
    \\        d = min(frame, min(l1, l2));
    \\    } else if (uIcon == 10) {
    \\        // Trailer: framed play
    \\        float frame = abs(sdBox(p, vec2(0.80, 0.56), 0.12)) - 0.07;
    \\        vec2 q = p * 1.6;
    \\        float tri = max(-q.x - 0.42, max((q.x - 0.62) * 0.56 + q.y * 0.82, (q.x - 0.62) * 0.56 - q.y * 0.82)) / 1.6;
    \\        d = min(frame, tri);
    \\    } else if (uIcon == 11) {
    \\        // Check
    \\        float d1 = sdSeg(p, vec2(-0.62, 0.02), vec2(-0.18, 0.46));
    \\        float d2 = sdSeg(p, vec2(-0.18, 0.46), vec2(0.66, -0.42));
    \\        d = min(d1, d2) - 0.10;
    \\    } else if (uIcon == 13) {
    \\        // Menu: three hairline bars (Sol trigger), middle shorter
    \\        float l1 = sdSeg(p, vec2(-0.70, -0.50), vec2(0.70, -0.50)) - 0.065;
    \\        float l2 = sdSeg(p, vec2(-0.70, 0.0), vec2(0.30, 0.0)) - 0.065;
    \\        float l3 = sdSeg(p, vec2(-0.70, 0.50), vec2(0.70, 0.50)) - 0.065;
    \\        d = min(l1, min(l2, l3));
    \\    } else if (uIcon == 14) {
    \\        // Arrow left
    \\        float shaft = sdSeg(p, vec2(-0.70, 0.0), vec2(0.72, 0.0)) - 0.075;
    \\        float h1 = sdSeg(p, vec2(-0.70, 0.0), vec2(-0.22, -0.48)) - 0.075;
    \\        float h2 = sdSeg(p, vec2(-0.70, 0.0), vec2(-0.22, 0.48)) - 0.075;
    \\        d = min(shaft, min(h1, h2));
    \\    } else if (uIcon == 15) {
    \\        // Restart: open circular arrow (gap at upper-left) with arrowhead
    \\        float ang = atan(p.y, p.x);
    \\        float arc = abs(length(p) - 0.58) - 0.085;
    \\        if (ang < -1.9 && ang > -2.9) arc = 1.0;
    \\        float h1 = sdSeg(p, vec2(-0.52, -0.26), vec2(-0.80, -0.56)) - 0.08;
    \\        float h2 = sdSeg(p, vec2(-0.52, -0.26), vec2(-0.14, -0.40)) - 0.08;
    \\        d = min(arc, min(h1, h2));
    \\    } else if (uIcon == 16) {
    \\        // Episodes: list rows
    \\        float l1 = sdBox(p - vec2(-0.56, -0.48), vec2(0.12, 0.10), 0.03);
    \\        float l2 = sdBox(p - vec2(-0.56, 0.0), vec2(0.12, 0.10), 0.03);
    \\        float l3 = sdBox(p - vec2(-0.56, 0.48), vec2(0.12, 0.10), 0.03);
    \\        float r1 = sdSeg(p, vec2(-0.22, -0.48), vec2(0.72, -0.48)) - 0.07;
    \\        float r2 = sdSeg(p, vec2(-0.22, 0.0), vec2(0.72, 0.0)) - 0.07;
    \\        float r3 = sdSeg(p, vec2(-0.22, 0.48), vec2(0.72, 0.48)) - 0.07;
    \\        d = min(min(l1, min(l2, l3)), min(r1, min(r2, r3)));
    \\    } else if (uIcon == 17 || uIcon == 18) {
    \\        // Speaker cone (17: sound on with two arcs, 18: muted with a crisp X)
    \\        float body = sdBox(p - vec2(-0.52, 0.0), vec2(0.14, 0.22), 0.04);
    \\        vec2 q = p - vec2(-0.40, 0.0);
    \\        float cone = max(max(-q.x, q.x - 0.36), abs(q.y) - (0.22 + q.x * 1.05));
    \\        d = min(body, cone);
    \\        if (uIcon == 17) {
    \\            float ang = abs(atan(p.y, p.x - 0.02));
    \\            float a1 = abs(length(p - vec2(0.02, 0.0)) - 0.36) - 0.065;
    \\            float a2 = abs(length(p - vec2(0.02, 0.0)) - 0.62) - 0.065;
    \\            float arcs = max(min(a1, a2), ang - 0.78);
    \\            d = min(d, arcs);
    \\        } else {
    \\            float x1 = sdSeg(p, vec2(0.22, -0.26), vec2(0.70, 0.26)) - 0.07;
    \\            float x2 = sdSeg(p, vec2(0.22, 0.26), vec2(0.70, -0.26)) - 0.07;
    \\            d = min(d, min(x1, x2));
    \\        }
    \\    } else if (uIcon == 12) {
    \\        // Crisp 5-point rating star SDF
    \\        vec2 q = vec2(abs(p.x), -p.y);
    \\        const vec2 k1 = vec2(0.809016994, -0.587785252);
    \\        const vec2 k2 = vec2(-k1.x, k1.y);
    \\        q -= 2.0 * max(dot(k1, q), 0.0) * k1;
    \\        q -= 2.0 * max(dot(k2, q), 0.0) * k2;
    \\        q.x = abs(q.x);
    \\        q.y -= 0.78;
    \\        vec2 ba = 0.45 * vec2(-k1.y, k1.x) - vec2(0.0, 1.0);
    \\        float h = clamp(dot(q, ba) / dot(ba, ba), 0.0, 0.78);
    \\        d = length(q - ba * h) * sign(q.y * ba.x - q.x * ba.y);
    \\    } else if (uIcon == 19) {
    \\        // Stop: rounded square optically balanced with Play/Pause
    \\        d = sdBox(p, vec2(0.52, 0.52), 0.14);
    \\    } else if (uIcon == 20) {
    \\        // Phone: sleek rounded chassis outline + top speaker notch + bottom indicator pill
    \\        float frame = abs(sdBox(p, vec2(0.50, 0.78), 0.15)) - 0.09;
    \\        float speaker = sdSeg(p, vec2(-0.14, -0.54), vec2(0.14, -0.54)) - 0.045;
    \\        float homeBar = sdSeg(p, vec2(-0.18, 0.54), vec2(0.18, 0.54)) - 0.06;
    \\        d = min(frame, min(speaker, homeBar));
    \\    } else if (uIcon == 21) {
    \\        // Chevron right: crisp editorial navigation cue
    \\        float c1 = sdSeg(p, vec2(-0.22, -0.52), vec2(0.30, 0.0)) - 0.095;
    \\        float c2 = sdSeg(p, vec2(-0.22, 0.52), vec2(0.30, 0.0)) - 0.095;
    \\        d = min(c1, c2);
    \\    } else if (uIcon == 22) {
    \\        // Remove: crisp horizontal minus bar inside a thin circle
    \\        float circle = abs(length(p) - 0.72) - 0.075;
    \\        float bar = sdSeg(p, vec2(-0.34, 0.0), vec2(0.34, 0.0)) - 0.08;
    \\        d = min(circle, bar);
    \\    } else if (uIcon == 23) {
    \\        // Undo: clean counter-clockwise hooked return arrow (distinct from Restart loop)
    \\        float shaft = sdSeg(p, vec2(-0.58, -0.23), vec2(0.18, -0.23));
    \\        float h1 = sdSeg(p, vec2(-0.58, -0.23), vec2(-0.24, -0.57));
    \\        float h2 = sdSeg(p, vec2(-0.58, -0.23), vec2(-0.24, 0.11));
    \\        float tail = sdSeg(p, vec2(-0.34, 0.57), vec2(0.18, 0.57));
    \\        vec2 q = p - vec2(0.18, 0.17);
    \\        float arc = (q.x >= 0.0) ? abs(length(q) - 0.40) : length(vec2(q.x, abs(q.y) - 0.40));
    \\        d = min(min(shaft, min(h1, h2)), min(tail, arc)) - 0.08;
    \\    } else if (uIcon == 24) {
    \\        // Chapters: a timeline with three chapter marks (echoes the scrub-bar ticks)
    \\        float rail = sdSeg(p, vec2(-0.74, 0.30), vec2(0.74, 0.30)) - 0.07;
    \\        float t1 = sdSeg(p, vec2(-0.56, 0.30), vec2(-0.56, -0.50)) - 0.075;
    \\        float t2 = sdSeg(p, vec2(-0.02, 0.30), vec2(-0.02, -0.26)) - 0.075;
    \\        float t3 = sdSeg(p, vec2(0.46, 0.30), vec2(0.46, -0.50)) - 0.075;
    \\        d = min(rail, min(t1, min(t2, t3)));
    \\    } else if (uIcon == 25) {
    \\        // Bookmark outline: ribbon with bottom V-notch (echoes the Notched Swatch)
    \\        float top = sdSeg(p, vec2(-0.46, -0.68), vec2(0.46, -0.68));
    \\        float left = sdSeg(p, vec2(-0.46, -0.68), vec2(-0.46, 0.68));
    \\        float right = sdSeg(p, vec2(0.46, -0.68), vec2(0.46, 0.68));
    \\        float nl = sdSeg(p, vec2(-0.46, 0.68), vec2(0.0, 0.24));
    \\        float nr = sdSeg(p, vec2(0.0, 0.24), vec2(0.46, 0.68));
    \\        d = min(top, min(min(left, right), min(nl, nr))) - 0.08;
    \\    } else if (uIcon == 26) {
    \\        // Bookmark filled: solid ribbon with crisp bottom V-notch cutout
    \\        float box = sdBox(p, vec2(0.48, 0.70), 0.10);
    \\        float notch = dot(vec2(abs(p.x), p.y - 0.26), normalize(vec2(-0.92, 1.0)));
    \\        d = max(box, notch);
    \\    } else {
    \\        // Sources: 3 stacked horizontal layers
    \\        float l1 = sdBox(p - vec2(0.0, -0.46), vec2(0.68, 0.12), 0.06);
    \\        float l2 = sdBox(p, vec2(0.68, 0.12), 0.06);
    \\        float l3 = sdBox(p - vec2(0.0, 0.46), vec2(0.68, 0.12), 0.06);
    \\        d = min(l1, min(l2, l3));
    \\    }
    \\
    \\    // Screen-space anti-aliasing: crisp ~1px edge at any icon size
    \\    float aa = max(fwidth(d), 1e-4) * 0.75;
    \\    float m = 1.0 - smoothstep(-aa, aa, d);
    \\    float a = uColor.a * m;
    \\    fragColor = a < 0.002 ? vec4(0.0) : vec4(uColor.rgb, a);
    \\}
;

/// 7. Crisp Alpha-Mask Text Glyph Shader
pub const TEXT_VERT_SRC =
    \\#version 300 es
    \\precision highp float;
    \\
    \\layout(location = 0) in vec2 aPos;
    \\layout(location = 1) in vec2 aUv;
    \\layout(location = 2) in vec4 aColor;
    \\
    \\uniform vec2 uVirtualRes;
    \\
    \\out vec2 vUv;
    \\flat out vec4 vColor;
    \\
    \\void main() {
    \\    vUv = aUv;
    \\    vColor = aColor;
    \\    vec2 ndc = vec2(
    \\        (aPos.x / uVirtualRes.x) * 2.0 - 1.0,
    \\        1.0 - (aPos.y / uVirtualRes.y) * 2.0
    \\    );
    \\    gl_Position = vec4(ndc, 0.0, 1.0);
    \\}
;

pub const TEXT_FRAG_SRC =
    \\#version 300 es
    \\precision mediump float;
    \\
    \\in highp vec2 vUv;
    \\
    \\uniform sampler2D uAtlas;
    \\flat in vec4 vColor;
    \\
    \\out vec4 fragColor;
    \\
    \\void main() {
    \\    float a = texture(uAtlas, vUv).r;
    \\    fragColor = a < 0.004 ? vec4(0.0) : vec4(vColor.rgb, vColor.a * a);
    \\}
;

/// 8. Linear Scrim Gradient Shader (Top/Bottom transparent HUD fade)
pub const SCRIM_FRAG_SRC = withDither(
    \\in highp vec2 vUv;
    \\
    \\uniform vec4 uColorA;
    \\uniform vec4 uColorB;
    \\uniform float uHorizontal;
    \\
    \\out vec4 fragColor;
    \\
    \\void main() {
    \\    float t = (uHorizontal > 0.5) ? vUv.x : vUv.y;
    \\    vec4 c = mix(uColorA, uColorB, smoothstep(0.0, 1.0, t));
    \\    if (c.a < 0.002) {
    \\        fragColor = vec4(0.0);
    \\        return;
    \\    }
    \\    c.rgb += (ign(gl_FragCoord.xy) - 0.5) * (2.0 / 255.0) / max(c.a, 0.25);
    \\    fragColor = c;
    \\}
);

/// 9. Clearlogo: aspect-fit (alpha-bbox cropped at upload), mipmapped. Tint maps the logo's own
/// luminance (normalised to its 5th..95th percentile) into warm ivory, preserving internal chrome,
/// knock-outs and depth; dark studio wordmarks are inverted so they glow instead of vanishing.
pub const CLEARLOGO_FRAG_SRC =
    \\#version 300 es
    \\precision mediump float;
    \\
    \\in highp vec2 vUv;
    \\
    \\uniform sampler2D uTex;
    \\uniform float uTint;
    \\uniform float uAlpha;
    \\uniform float uInvert;
    \\uniform vec2 uLumaRange; // lo, hi
    \\
    \\out vec4 fragColor;
    \\
    \\const vec3 IVORY = vec3(0.949, 0.937, 0.918);
    \\
    \\void main() {
    \\    vec4 t = texture(uTex, vUv, -0.5);
    \\    vec3 rgb = t.rgb;
    \\    if (uTint > 0.5) {
    \\        float l = dot(t.rgb, vec3(0.2126, 0.7152, 0.0722));
    \\        float span = uLumaRange.y - uLumaRange.x;
    \\        float n = span > 0.08 ? clamp((l - uLumaRange.x) / span, 0.0, 1.0) : 1.0;
    \\        n = mix(n, 1.0 - n, uInvert * step(0.08, span));
    \\        rgb = IVORY * mix(0.52, 1.0, smoothstep(0.0, 0.85, n));
    \\    }
    \\    float a = t.a * uAlpha;
    \\    fragColor = a < 0.003 ? vec4(0.0) : vec4(rgb, a);
    \\}
;

/// 11. Smoked-espresso glass panel: samples the cached backdrop blur behind it, tinted toward espresso.
pub const GLASS_FRAG_SRC = withDither(MIX_BLUR_GLSL ++
    \\in highp vec2 vUv;
    \\in highp vec2 vLocalPx;
    \\
    \\uniform float uBlurFade;
    \\uniform highp vec4 uRect;
    \\uniform highp vec2 uVirtualRes;
    \\uniform vec4 uTint;  // rgb + mix amount toward tint
    \\uniform float uAlpha;
    \\
    \\out vec4 fragColor;
    \\
    \\void main() {
    \\    highp vec2 screenUv = (uRect.xy + vLocalPx) / uVirtualRes;
    \\    vec3 behind = sampleBlur(screenUv, uBlurFade);
    \\    vec3 col = mix(behind, uTint.rgb, uTint.a);
    \\    // Faint top sheen so the glass reads as a material, not a slab
    \\    col += vec3(0.020, 0.017, 0.013) * (1.0 - smoothstep(0.0, 0.35, vUv.y));
    \\    col += (grainHash(gl_FragCoord.xy) - 0.5) * (1.6 / 255.0);
    \\    fragColor = vec4(dither8(col), uAlpha);
    \\}
);

/// 10. Video hole: writes transparent black (alpha = 0) with blending disabled
pub const VIDEO_HOLE_FRAG_SRC =
    \\#version 300 es
    \\precision mediump float;
    \\
    \\out vec4 fragColor;
    \\
    \\void main() {
    \\    fragColor = vec4(0.0, 0.0, 0.0, 0.0);
    \\}
;

pub fn compileShader(shader_type: gl.GLenum, src: []const u8) !gl.GLuint {
    const sh = gl.glCreateShader(shader_type);
    if (sh == 0) return error.ShaderCreateFailed;

    var ptrs = [_][*c]const gl.GLchar{src.ptr};
    var lens = [_]gl.GLint{@intCast(src.len)};
    gl.glShaderSource(sh, 1, &ptrs, &lens);
    gl.glCompileShader(sh);

    var ok: gl.GLint = 0;
    gl.glGetShaderiv(sh, gl.GL_COMPILE_STATUS, &ok);
    if (ok == 0) {
        var log_buf: [1024]u8 = undefined;
        var log_len: gl.GLsizei = 0;
        gl.glGetShaderInfoLog(sh, log_buf.len, &log_len, &log_buf);
        std.log.err("GLES shader compile failed: {s}", .{log_buf[0..@intCast(@max(log_len, 0))]});
        gl.glDeleteShader(sh);
        return error.ShaderCompileFailed;
    }
    return sh;
}

pub fn linkProgram(vert_src: []const u8, frag_src: []const u8) !gl.GLuint {
    const vs = try compileShader(gl.GL_VERTEX_SHADER, vert_src);
    defer gl.glDeleteShader(vs);
    return linkWithVertexShader(vs, frag_src, false);
}

fn linkWithVertexShader(vs: gl.GLuint, frag_src: []const u8, retrievable: bool) !gl.GLuint {
    const fs = try compileShader(gl.GL_FRAGMENT_SHADER, frag_src);
    defer gl.glDeleteShader(fs);

    const prog = gl.glCreateProgram();
    if (prog == 0) return error.ProgramCreateFailed;
    if (retrievable) {
        gl.glProgramParameteri(prog, gl.GL_PROGRAM_BINARY_RETRIEVABLE_HINT, gl.GL_TRUE);
    }
    gl.glAttachShader(prog, vs);
    gl.glAttachShader(prog, fs);
    gl.glLinkProgram(prog);

    var ok: gl.GLint = 0;
    gl.glGetProgramiv(prog, gl.GL_LINK_STATUS, &ok);
    if (ok == 0) {
        var log_buf: [1024]u8 = undefined;
        var log_len: gl.GLsizei = 0;
        gl.glGetProgramInfoLog(prog, log_buf.len, &log_len, &log_buf);
        std.log.err("GLES program link failed: {s}", .{log_buf[0..@intCast(@max(log_len, 0))]});
        gl.glDeleteProgram(prog);
        return error.ProgramLinkFailed;
    }
    return prog;
}

// =============================================================================
// GLES 3.0 Program Binary Disk Cache (`glProgramBinary` / `glGetProgramBinary`)
// =============================================================================
const CACHE_MAGIC = "VSH1";
const CACHE_HEADER_LEN: usize = 12; // 4B magic + u32 format + u32 binary_len
const MAX_CACHED_BINARY_BYTES: usize = 4 * 1024 * 1024;

var cache_dir_buf: [512]u8 = undefined;
var cache_dir_len: usize = 0;

/// Sets the directory where compiled GLES 3.0 program binaries are cached across launches.
/// Call before `velvet_init` (safe to leave unset in headless/test runs).
pub fn setCacheDir(dir: []const u8) void {
    const trimmed = std.mem.trimRight(u8, dir, "/");
    if (trimmed.len == 0 or trimmed.len > cache_dir_buf.len) {
        cache_dir_len = 0;
        return;
    }
    @memcpy(cache_dir_buf[0..trimmed.len], trimmed);
    cache_dir_len = trimmed.len;
}

pub fn cacheDir() []const u8 {
    return cache_dir_buf[0..cache_dir_len];
}

pub fn programCacheKey(driver_sig: []const u8, vert_src: []const u8, frag_src: []const u8) u64 {
    var h = std.hash.Wyhash.init(0x5645_4C56_4554_5348); // "VELVETSH"
    h.update(driver_sig);
    h.update(&.{0});
    h.update(vert_src);
    h.update(&.{0});
    h.update(frag_src);
    return h.final();
}

pub const DecodedBinary = struct {
    format: u32,
    bytes: []const u8,
};

pub fn encodeCachedBinary(allocator: std.mem.Allocator, format: u32, binary: []const u8) ![]u8 {
    if (binary.len == 0 or binary.len > MAX_CACHED_BINARY_BYTES) return error.InvalidBinarySize;
    const out = try allocator.alloc(u8, CACHE_HEADER_LEN + binary.len);
    @memcpy(out[0..4], CACHE_MAGIC);
    std.mem.writeInt(u32, out[4..8], format, .little);
    std.mem.writeInt(u32, out[8..12], @intCast(binary.len), .little);
    @memcpy(out[CACHE_HEADER_LEN..], binary);
    return out;
}

pub fn decodeCachedBinary(raw: []const u8) ?DecodedBinary {
    if (raw.len <= CACHE_HEADER_LEN) return null;
    if (!std.mem.eql(u8, raw[0..4], CACHE_MAGIC)) return null;
    const format = std.mem.readInt(u32, raw[4..8], .little);
    const bin_len = std.mem.readInt(u32, raw[8..12], .little);
    if (bin_len == 0 or bin_len > MAX_CACHED_BINARY_BYTES) return null;
    if (raw.len != CACHE_HEADER_LEN + bin_len) return null;
    return .{ .format = format, .bytes = raw[CACHE_HEADER_LEN..] };
}

fn glStrSlice(name: gl.GLenum) []const u8 {
    const p = gl.glGetString(name);
    if (p == null) return "";
    return std.mem.span(@as([*:0]const u8, @ptrCast(p)));
}

pub const ProgramCache = struct {
    allocator: std.mem.Allocator,
    enabled: bool = false,
    dir: []const u8 = "",
    driver_sig_buf: [384]u8 = undefined,
    driver_sig_len: usize = 0,
    /// Shared compiled `QUAD_VERT_SRC` (compiled at most once on cache misses, reused across all 11 quad shaders).
    shared_quad_vs: gl.GLuint = 0,
    hits: usize = 0,
    misses: usize = 0,

    pub fn init(allocator: std.mem.Allocator) ProgramCache {
        var self = ProgramCache{ .allocator = allocator };
        const dir = cacheDir();
        if (dir.len == 0) return self;

        var num_formats: gl.GLint = 0;
        gl.glGetIntegerv(gl.GL_NUM_PROGRAM_BINARY_FORMATS, &num_formats);
        if (num_formats <= 0) return self;

        std.fs.makeDirAbsolute(dir) catch |err| switch (err) {
            error.PathAlreadyExists => {},
            else => return self,
        };

        var fbs = std.io.fixedBufferStream(&self.driver_sig_buf);
        const w = fbs.writer();
        w.print("{s}|{s}|{s}|{s}", .{
            glStrSlice(gl.GL_VENDOR),
            glStrSlice(gl.GL_RENDERER),
            glStrSlice(gl.GL_VERSION),
            glStrSlice(gl.GL_SHADING_LANGUAGE_VERSION),
        }) catch {};
        self.driver_sig_len = fbs.pos;
        self.dir = dir;
        self.enabled = self.driver_sig_len > 0;
        return self;
    }

    pub fn deinit(self: *ProgramCache) void {
        if (self.shared_quad_vs != 0) {
            gl.glDeleteShader(self.shared_quad_vs);
            self.shared_quad_vs = 0;
        }
    }

    fn driverSig(self: *const ProgramCache) []const u8 {
        return self.driver_sig_buf[0..self.driver_sig_len];
    }

    pub fn linkQuad(self: *ProgramCache, frag_src: []const u8) !gl.GLuint {
        return self.link(QUAD_VERT_SRC, frag_src, true);
    }

    pub fn linkText(self: *ProgramCache, frag_src: []const u8) !gl.GLuint {
        return self.link(TEXT_VERT_SRC, frag_src, false);
    }

    pub fn linkSdfRect(self: *ProgramCache) !gl.GLuint {
        return self.link(SDF_RECT_VERT_SRC, SDF_RECT_FRAG_SRC, false);
    }

    pub fn linkCard(self: *ProgramCache) !gl.GLuint {
        return self.link(MEDIA_CARD_VERT_SRC, MEDIA_CARD_FRAG_SRC, false);
    }

    fn link(self: *ProgramCache, vert_src: []const u8, frag_src: []const u8, is_quad: bool) !gl.GLuint {
        var path_buf: [600]u8 = undefined;
        var cache_path: ?[]const u8 = null;

        if (self.enabled) {
            const key = programCacheKey(self.driverSig(), vert_src, frag_src);
            if (std.fmt.bufPrint(&path_buf, "{s}/vsh1_{x:0>16}.bin", .{ self.dir, key })) |path| {
                cache_path = path;
                if (self.tryLoadBinary(path)) |prog| {
                    self.hits += 1;
                    return prog;
                }
            } else |_| {}
        }

        self.misses += 1;
        const prog = if (is_quad) blk: {
            if (self.shared_quad_vs == 0) {
                self.shared_quad_vs = try compileShader(gl.GL_VERTEX_SHADER, QUAD_VERT_SRC);
            }
            break :blk try linkWithVertexShader(self.shared_quad_vs, frag_src, self.enabled);
        } else blk: {
            const vs = try compileShader(gl.GL_VERTEX_SHADER, vert_src);
            defer gl.glDeleteShader(vs);
            break :blk try linkWithVertexShader(vs, frag_src, self.enabled);
        };

        if (cache_path) |path| {
            self.trySaveBinary(prog, path);
        }
        return prog;
    }

    fn tryLoadBinary(self: *ProgramCache, path: []const u8) ?gl.GLuint {
        const file = std.fs.openFileAbsolute(path, .{}) catch return null;
        defer file.close();
        const raw = file.readToEndAlloc(self.allocator, CACHE_HEADER_LEN + MAX_CACHED_BINARY_BYTES) catch return null;
        defer self.allocator.free(raw);

        const decoded = decodeCachedBinary(raw) orelse return null;
        const prog = gl.glCreateProgram();
        if (prog == 0) return null;
        gl.glProgramBinary(prog, decoded.format, decoded.bytes.ptr, @intCast(decoded.bytes.len));
        var ok: gl.GLint = 0;
        gl.glGetProgramiv(prog, gl.GL_LINK_STATUS, &ok);
        if (ok == 0) {
            gl.glDeleteProgram(prog);
            return null;
        }
        return prog;
    }

    fn trySaveBinary(self: *ProgramCache, prog: gl.GLuint, path: []const u8) void {
        var bin_len: gl.GLint = 0;
        gl.glGetProgramiv(prog, gl.GL_PROGRAM_BINARY_LENGTH, &bin_len);
        if (bin_len <= 0 or @as(usize, @intCast(bin_len)) > MAX_CACHED_BINARY_BYTES) return;

        const bin_buf = self.allocator.alloc(u8, @intCast(bin_len)) catch return;
        defer self.allocator.free(bin_buf);

        var actual_len: gl.GLsizei = 0;
        var bin_fmt: gl.GLenum = 0;
        gl.glGetProgramBinary(prog, bin_len, &actual_len, &bin_fmt, bin_buf.ptr);
        if (actual_len <= 0 or actual_len > bin_len) return;

        const encoded = encodeCachedBinary(self.allocator, bin_fmt, bin_buf[0..@intCast(actual_len)]) catch return;
        defer self.allocator.free(encoded);

        var tmp_buf: [620]u8 = undefined;
        const tmp_path = std.fmt.bufPrint(&tmp_buf, "{s}.tmp", .{path}) catch return;
        const tmp_file = std.fs.createFileAbsolute(tmp_path, .{ .truncate = true }) catch return;
        const wrote = tmp_file.writeAll(encoded);
        tmp_file.close();
        if (wrote) |_| {
            std.fs.renameAbsolute(tmp_path, path) catch {
                std.fs.deleteFileAbsolute(tmp_path) catch {};
            };
        } else |_| {
            std.fs.deleteFileAbsolute(tmp_path) catch {};
        }
    }
};
