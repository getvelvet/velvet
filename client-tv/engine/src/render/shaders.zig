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

/// 1. SDF Rounded Rectangle + Vertical Gradient + Inset Border + Soft Optical Focus Halo + Optional Fill Bar
pub const SDF_RECT_FRAG_SRC =
    \\#version 300 es
    \\precision highp float;
    \\
    \\in vec2 vUv;
    \\in vec2 vLocalPx;
    \\
    \\uniform vec2 uBoxSize;     // inner box width, height (excluding glow margin)
    \\uniform float uGlowMargin; // extra pixels around box for soft outer halo
    \\uniform vec4 uColorTop;
    \\uniform vec4 uColorBottom;
    \\uniform vec4 uBorderColor;
    \\uniform float uBorderWidth;
    \\uniform vec3 uGlowColor;
    \\uniform float uGlowStrength;
    \\uniform float uGlowSpread;
    \\uniform vec4 uRadii;       // tl, tr, br, bl
    \\uniform float uFillFrac;   // 0..1 optional horizontal progress fill inside pill
    \\uniform vec4 uFillAccent;
    \\
    \\out vec4 fragColor;
    \\
    \\float sdRoundedBox(vec2 p, vec2 b, vec4 r) {
    \\    vec2 rr = (p.x > 0.0) ? ((p.y > 0.0) ? vec2(r.z, r.z) : vec2(r.y, r.y))
    \\                          : ((p.y > 0.0) ? vec2(r.w, r.w) : vec2(r.x, r.x));
    \\    float rad = min(rr.x, min(b.x, b.y));
    \\    vec2 q = abs(p) - b + vec2(rad);
    \\    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - rad;
    \\}
    \\
    \\void main() {
    \\    vec2 halfSize = uBoxSize * 0.5;
    \\    vec2 center = vec2(uGlowMargin) + halfSize;
    \\    vec2 p = vLocalPx - center;
    \\    float d = sdRoundedBox(p, halfSize, uRadii);
    \\
    \\    float aa = 1.1;
    \\    float fillMask = 1.0 - smoothstep(-aa * 0.5, aa * 0.5, d);
    \\
    \\    float tY = clamp((vLocalPx.y - uGlowMargin) / max(uBoxSize.y, 1.0), 0.0, 1.0);
    \\    vec4 fillCol = mix(uColorTop, uColorBottom, tY);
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
    \\    if (col.a < 0.002) discard;
    \\    fragColor = col;
    \\}
;

/// 2A. Offscreen 9-tap Separable Gaussian Blur + Crossfade Pass
pub const BLUR_FRAG_SRC =
    \\#version 300 es
    \\precision highp float;
    \\
    \\in vec2 vUv;
    \\
    \\uniform sampler2D uTex0;
    \\uniform sampler2D uTex1;
    \\uniform float uCrossfade; // >= 0: blend uTex0 -> uTex1 (pass 0); < 0: pure blur uTex0
    \\uniform vec2 uDirection;  // (stepX, 0) or (0, stepY)
    \\
    \\out vec4 fragColor;
    \\
    \\void main() {
    \\    if (uCrossfade >= 0.0) {
    \\        vec4 a = texture(uTex0, vUv);
    \\        vec4 b = texture(uTex1, vUv);
    \\        fragColor = mix(a, b, clamp(uCrossfade, 0.0, 1.0));
    \\        return;
    \\    }
    \\    vec4 acc = texture(uTex0, vUv) * 0.2270270270;
    \\    acc += texture(uTex0, vUv + uDirection * 1.3846153846) * 0.3162162162;
    \\    acc += texture(uTex0, vUv - uDirection * 1.3846153846) * 0.3162162162;
    \\    acc += texture(uTex0, vUv + uDirection * 3.2307692308) * 0.0702702703;
    \\    acc += texture(uTex0, vUv - uDirection * 3.2307692308) * 0.0702702703;
    \\    fragColor = acc;
    \\}
;

/// 2B. Ambient Backdrop Composite — Projection Room warm obsidian (#0A0908) with
/// mode 0: Studio Sol full-bleed hero art (right/top) fading cleanly to obsidian left & bottom,
/// mode 1: calm obsidian with a whisper of blurred art, mode 2: Fable editorial umber left column.
pub const BACKDROP_COMP_FRAG_SRC =
    \\#version 300 es
    \\precision highp float;
    \\
    \\in vec2 vUv;
    \\
    \\uniform sampler2D uBlurTex;
    \\uniform sampler2D uSharpTex0;
    \\uniform sampler2D uSharpTex1;
    \\uniform float uCrossfade;
    \\uniform vec3 uAmbientRgb;
    \\uniform vec3 uFocusRgb;
    \\uniform float uMode;     // 0 hero, 1 calm, 2 editorial
    \\uniform float uHeroFrac; // hero art height / 1080
    \\
    \\out vec4 fragColor;
    \\
    \\const vec3 CANVAS = vec3(10.0, 9.0, 8.0) / 255.0;
    \\const vec3 LAMP = vec3(233.0, 218.0, 187.0) / 255.0;
    \\
    \\void main() {
    \\    vec3 blurred = texture(uBlurTex, vUv).rgb;
    \\    vec3 col = CANVAS;
    \\    if (uMode < 0.5) {
    \\        vec3 sharp = mix(texture(uSharpTex0, vUv).rgb, texture(uSharpTex1, vUv).rgb, clamp(uCrossfade, 0.0, 1.0));
    \\        vec3 art = mix(blurred, sharp, 0.82);
    \\        float xMask = smoothstep(0.20, 0.66, vUv.x);
    \\        float yMask = 1.0 - smoothstep(uHeroFrac * 0.58, uHeroFrac * 1.04, vUv.y);
    \\        float vis = xMask * yMask;
    \\        col = mix(CANVAS, art * 0.94, vis * 0.96);
    \\        // Soft top vignette so the wordmark & clock always sit on calm ground
    \\        col = mix(col, CANVAS, (1.0 - smoothstep(0.0, 0.14, vUv.y)) * 0.45);
    \\        // Faint ambient spill under the hero keeps the poster wall from feeling pasted on
    \\        col += blurred * (1.0 - yMask) * 0.045;
    \\    } else if (uMode < 1.5) {
    \\        float aura = exp(-length((vUv - vec2(0.80, 0.18)) * vec2(1.25, 1.0)) * 2.6);
    \\        col = mix(CANVAS, blurred * 0.55 + CANVAS * 0.45, aura * 0.28);
    \\    } else {
    \\        float left = 1.0 - smoothstep(0.30, 0.40, vUv.x);
    \\        vec3 umber = vec3(26.0, 22.0, 19.0) / 255.0;
    \\        col = mix(CANVAS, umber, left * (0.55 + 0.45 * (1.0 - vUv.y)));
    \\        float aura = exp(-length((vUv - vec2(0.16, 0.12)) * vec2(1.3, 1.0)) * 2.4);
    \\        col = mix(col, blurred * 0.6 + col * 0.4, aura * 0.22);
    \\    }
    \\    // Single quiet warm lamp bloom (top-left, behind the title)
    \\    col += LAMP * exp(-length((vUv - vec2(0.10, 0.16)) * vec2(1.7, 1.0)) * 3.6) * 0.035;
    \\    fragColor = vec4(col, 1.0);
    \\}
;

/// 3. Textured Rounded Media Card — luminance dimming, crisp 2px champagne focus ring (4px gap),
/// soft warm lamp bloom, optional Continue Watching bottom scrim + slim 4px progress bar.
pub const MEDIA_CARD_FRAG_SRC =
    \\#version 300 es
    \\precision highp float;
    \\
    \\in vec2 vUv;
    \\in vec2 vLocalPx;
    \\
    \\uniform sampler2D uTex;
    \\uniform vec2 uBoxSize;
    \\uniform float uGlowMargin;
    \\uniform float uRadius;
    \\uniform float uLuminance;   // 0.58 unfocused -> 1.0 focused
    \\uniform float uHalo;        // 0..1 focus ring + bloom
    \\uniform float uBreath;
    \\uniform float uBottomScrim; // 0 posters, ~0.85 landscape overlays
    \\uniform float uProgress;    // < 0 none
    \\uniform float uHairline;
    \\
    \\out vec4 fragColor;
    \\
    \\const vec3 ACCENT = vec3(233.0, 218.0, 187.0) / 255.0;
    \\const vec3 INK = vec3(242.0, 239.0, 234.0) / 255.0;
    \\const vec3 CANVAS = vec3(10.0, 9.0, 8.0) / 255.0;
    \\
    \\float sdRound(vec2 p, vec2 b, float r) {
    \\    vec2 q = abs(p) - b + vec2(r);
    \\    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
    \\}
    \\
    \\void main() {
    \\    vec2 halfSize = uBoxSize * 0.5;
    \\    vec2 center = vec2(uGlowMargin) + halfSize;
    \\    vec2 p = vLocalPx - center;
    \\    float d = sdRound(p, halfSize, uRadius);
    \\    float aa = 1.0;
    \\    float cardMask = 1.0 - smoothstep(-aa * 0.5, aa * 0.5, d);
    \\
    \\    vec2 cardUv = clamp((vLocalPx - vec2(uGlowMargin)) / max(uBoxSize, vec2(1.0)), 0.0, 1.0);
    \\    vec3 rgb = texture(uTex, cardUv).rgb * uLuminance;
    \\
    \\    if (uBottomScrim > 0.001) {
    \\        float s = smoothstep(0.38, 1.0, cardUv.y);
    \\        rgb = mix(rgb, CANVAS, s * uBottomScrim);
    \\    }
    \\
    \\    // Slim 4px progress bar flush with the bottom edge (clipped by the rounded corners)
    \\    float localY = vLocalPx.y - uGlowMargin;
    \\    if (uProgress >= 0.0 && localY > uBoxSize.y - 4.0) {
    \\        vec3 track = mix(rgb, INK, 0.22);
    \\        rgb = (cardUv.x <= clamp(uProgress, 0.0, 1.0)) ? ACCENT : track;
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
    \\        // Crisp 2px champagne ring sitting 4px outside the artwork
    \\        float ring = smoothstep(3.5, 4.3, d) * (1.0 - smoothstep(5.7, 6.5, d));
    \\        // Warm lamp bloom beyond the ring
    \\        float bloom = exp(-max(d - 6.0, 0.0) / (uGlowMargin * 0.32)) * (1.0 - smoothstep(uGlowMargin * 0.6, uGlowMargin * 1.0, d)) * step(6.0, d);
    \\        float outside = 1.0 - cardMask;
    \\        float ga = (ring * 0.98 + bloom * 0.20 * uBreath) * uHalo * outside;
    \\        vec3 outRgb = (col.rgb * col.a + ACCENT * ga) / max(col.a + ga, 0.0001);
    \\        col = vec4(outRgb, clamp(col.a + ga, 0.0, 1.0));
    \\    }
    \\
    \\    if (col.a < 0.002) discard;
    \\    fragColor = col;
    \\}
;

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
    \\        a = max(max(ring * 0.62, ck * 0.92), disc * 0.08);
    \\    } else {
    \\        float angle = atan(p.x, -p.y);
    \\        float normA = fract(angle / 6.28318530718);
    \\        float arc = (uFraction > 0.005) ? (1.0 - smoothstep(uFraction - 0.01, uFraction + 0.01, normA)) : 0.0;
    \\        col = mix(INK, uAccentRgb, arc);
    \\        a = ring * mix(0.26, 1.0, arc);
    \\    }
    \\    a *= uAlpha;
    \\    if (a < 0.003) discard;
    \\    fragColor = vec4(col, a);
    \\}
;

/// 5. Scrub bar — slim ivory track, champagne fill, ivory thumb only when focused (thin mode: 3px, no thumb)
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
    \\
    \\out vec4 fragColor;
    \\
    \\const vec3 INK = vec3(242.0, 239.0, 234.0) / 255.0;
    \\
    \\float sdRound(vec2 p, vec2 b, float r) {
    \\    vec2 q = abs(p) - b + vec2(r);
    \\    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
    \\}
    \\
    \\void main() {
    \\    float cy = uSize.y * 0.5;
    \\    float trackH = (uThin > 0.5) ? 3.0 : mix(4.0, 6.0, uFocused);
    \\    float trackR = trackH * 0.5;
    \\    float padX = (uThin > 0.5) ? 0.0 : 10.0;
    \\    float trackW = max(uSize.x - padX * 2.0, 10.0);
    \\    vec2 tp = vLocalPx - vec2(padX + trackW * 0.5, cy);
    \\    float dTrack = sdRound(tp, vec2(trackW * 0.5, trackR), trackR);
    \\    float trackMask = 1.0 - smoothstep(-0.6, 0.6, dTrack);
    \\    vec4 col = vec4(INK, trackMask * 0.22);
    \\
    \\    float fillW = trackW * clamp(uFraction, 0.0, 1.0);
    \\    if (vLocalPx.x - padX <= fillW) {
    \\        col.rgb = (uThin > 0.5) ? INK : uAccentRgb;
    \\        col.a = trackMask * 0.96;
    \\    }
    \\    if (uThin < 0.5) {
    \\        float dThumb = length(vLocalPx - vec2(padX + fillW, cy));
    \\        float thumbMask = (1.0 - smoothstep(9.2, 10.8, dThumb)) * uFocused;
    \\        col.rgb = mix(col.rgb, INK, thumbMask);
    \\        col.a = max(col.a, thumbMask);
    \\    }
    \\    col.a *= uAlpha;
    \\    if (col.a < 0.002) discard;
    \\    fragColor = col;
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
    \\    float aa = 0.09;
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
    \\    } else {
    \\        // Sources: 3 stacked horizontal layers
    \\        float l1 = sdBox(p - vec2(0.0, -0.46), vec2(0.68, 0.12), 0.06);
    \\        float l2 = sdBox(p, vec2(0.68, 0.12), 0.06);
    \\        float l3 = sdBox(p - vec2(0.0, 0.46), vec2(0.68, 0.12), 0.06);
    \\        d = min(l1, min(l2, l3));
    \\    }
    \\
    \\    float m = 1.0 - smoothstep(-aa, aa, d);
    \\    if (m * uColor.a < 0.002) discard;
    \\    fragColor = vec4(uColor.rgb, uColor.a * m);
    \\}
;

/// 7. Crisp Alpha-Mask Text Glyph Shader
pub const TEXT_VERT_SRC =
    \\#version 300 es
    \\precision highp float;
    \\
    \\layout(location = 0) in vec2 aPos;
    \\layout(location = 1) in vec2 aUv;
    \\
    \\uniform vec2 uVirtualRes;
    \\
    \\out vec2 vUv;
    \\
    \\void main() {
    \\    vUv = aUv;
    \\    vec2 ndc = vec2(
    \\        (aPos.x / uVirtualRes.x) * 2.0 - 1.0,
    \\        1.0 - (aPos.y / uVirtualRes.y) * 2.0
    \\    );
    \\    gl_Position = vec4(ndc, 0.0, 1.0);
    \\}
;

pub const TEXT_FRAG_SRC =
    \\#version 300 es
    \\precision highp float;
    \\
    \\in vec2 vUv;
    \\
    \\uniform sampler2D uAtlas;
    \\uniform vec4 uColor;
    \\
    \\out vec4 fragColor;
    \\
    \\void main() {
    \\    float a = texture(uAtlas, vUv).r;
    \\    if (a < 0.004) discard;
    \\    fragColor = vec4(uColor.rgb, uColor.a * a);
    \\}
;

/// 8. Linear Scrim Gradient Shader (Top/Bottom transparent HUD fade)
pub const SCRIM_FRAG_SRC =
    \\#version 300 es
    \\precision highp float;
    \\
    \\in vec2 vUv;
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
    \\    if (c.a < 0.002) discard;
    \\    fragColor = c;
    \\}
;

/// 9. Clearlogo texture: aspect-fit quad, optional warm-ivory tint multiplying texture alpha
pub const CLEARLOGO_FRAG_SRC =
    \\#version 300 es
    \\precision highp float;
    \\
    \\in vec2 vUv;
    \\
    \\uniform sampler2D uTex;
    \\uniform float uTint;
    \\uniform float uAlpha;
    \\
    \\out vec4 fragColor;
    \\
    \\void main() {
    \\    vec4 t = texture(uTex, vUv);
    \\    vec3 rgb = (uTint > 0.5) ? vec3(0.95, 0.94, 0.92) : t.rgb;
    \\    float a = t.a * uAlpha;
    \\    if (a < 0.003) discard;
    \\    fragColor = vec4(rgb, a);
    \\}
;

/// 10. Video hole: writes transparent black (alpha = 0) with blending disabled
pub const VIDEO_HOLE_FRAG_SRC =
    \\#version 300 es
    \\precision highp float;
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
    const fs = try compileShader(gl.GL_FRAGMENT_SHADER, frag_src);
    defer gl.glDeleteShader(fs);

    const prog = gl.glCreateProgram();
    if (prog == 0) return error.ProgramCreateFailed;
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
