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

/// 2B. Ambient Backdrop Composite (GPU-blurred fanart + crisp right-hero focal + dark velvet left/bottom scrim)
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
    \\uniform float uFullBleedHero; // 1.0 in FlixInfo browse, 0.0 in Continue Watching
    \\uniform float uHeroFrac;      // hero height / 1080
    \\
    \\out vec4 fragColor;
    \\
    \\void main() {
    \\    vec3 canvas = vec3(6.0, 5.0, 12.0) / 255.0; // #06050C Obsidian Velvet
    \\    // Blend 12% of poster-extracted ambient_rgb into the obsidian canvas
    \\    vec3 baseCanvas = mix(canvas, uAmbientRgb * 0.55 + canvas * 0.45, 0.22);
    \\
    \\    vec3 blurred = texture(uBlurTex, vUv).rgb;
    \\
    \\    if (uFullBleedHero > 0.5) {
    \\        // Upper hero mixes sharp right-side cinema fanart with smooth GPU-blurred transition
    \\        vec3 sharp = mix(texture(uSharpTex0, vUv).rgb, texture(uSharpTex1, vUv).rgb, clamp(uCrossfade, 0.0, 1.0));
    \\        float rightWeight = smoothstep(0.32, 0.86, vUv.x);
    \\        float topWeight = 1.0 - smoothstep(uHeroFrac * 0.55, uHeroFrac * 1.15, vUv.y);
    \\        vec3 heroArt = mix(blurred, sharp, rightWeight * topWeight * 0.62);
    \\
    \\        // Cinematic dark left-to-right & bottom-to-top velvet scrim for guaranteed hero text legibility
    \\        float leftScrim = smoothstep(0.18, 0.78, vUv.x);
    \\        float bottomScrim = 1.0 - smoothstep(uHeroFrac * 0.45, uHeroFrac * 1.18, vUv.y);
    \\        float artVis = clamp(leftScrim * bottomScrim * 0.78 + bottomScrim * 0.14, 0.0, 0.85);
    \\
    \\        // Subtle ambient glow leaking behind lower poster wall
    \\        float lowerAmbient = (1.0 - bottomScrim) * 0.14;
    \\        vec3 col = mix(baseCanvas, heroArt, artVis);
    \\        col += blurred * lowerAmbient * 0.35;
    \\
    \\        // Whisper of adaptive radial halo top-right
    \\        float dAura = length((vUv - vec2(0.76, 0.20)) * vec2(1.4, 1.0));
    \\        col += uFocusRgb * exp(-dAura * 3.0) * 0.09;
    \\        fragColor = vec4(col, 1.0);
    \\    } else {
    \\        // Continue Watching: moody obsidian-plum velvet with soft GPU-blurred ambient aurora
    \\        float dTop = length((vUv - vec2(0.62, 0.28)) * vec2(1.15, 1.0));
    \\        float aura = exp(-dTop * 2.1);
    \\        vec3 col = mix(baseCanvas, blurred * 0.42 + baseCanvas * 0.58, 0.32 * aura);
    \\        col += uFocusRgb * exp(-dTop * 2.8) * 0.085;
    \\        col += uAmbientRgb * exp(-length(vUv - vec2(0.18, 0.72)) * 2.2) * 0.12;
    \\        fragColor = vec4(col, 1.0);
    \\    }
    \\}
;

/// 3. Textured Rounded Media Card with Luminance Dimming, Soft Optical Halo & Rim Specular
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
    \\uniform float uLuminance;  // 0.72 unfocused -> 1.0 focused
    \\uniform float uHalo;       // 0.0 unfocused -> 1.0 focused
    \\uniform vec3 uFocusRgb;
    \\uniform float uBreath;     // subtle 0.92..1.08 halo breathing multiplier
    \\uniform float uIsLandscape;
    \\
    \\out vec4 fragColor;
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
    \\
    \\    float aa = 1.1;
    \\    float cardMask = 1.0 - smoothstep(-aa * 0.5, aa * 0.5, d);
    \\
    \\    vec2 cardUv = clamp((vLocalPx - vec2(uGlowMargin)) / max(uBoxSize, vec2(1.0)), 0.0, 1.0);
    \\    vec3 texRgb = texture(uTex, cardUv).rgb;
    \\
    \\    // Apply unfocused dimming (0.72 luminance when unfocused, 1.0 when focused)
    \\    texRgb *= uLuminance;
    \\
    \\    // Subtle bottom gradient scrim inside card so Clearlogo/title & radial pie pop cleanly
    \\    float botScrim = smoothstep(uIsLandscape > 0.5 ? 0.48 : 0.60, 1.0, cardUv.y);
    \\    texRgb = mix(texRgb, vec3(0.02, 0.018, 0.045), botScrim * 0.78);
    \\
    \\    // Subtle top optical specular highlight on focused card
    \\    float topRim = (1.0 - smoothstep(0.0, 0.08, cardUv.y)) * uHalo * 0.14;
    \\    texRgb += vec3(1.0) * topRim;
    \\
    \\    vec4 col = vec4(texRgb, cardMask);
    \\
    \\    // Crisp adaptive focus border (2.8px when focused, subtle 1px hairline when unfocused)
    \\    float bw = mix(1.0, 3.0, uHalo);
    \\    float innerEdge = 1.0 - smoothstep(-bw - aa * 0.5, -bw + aa * 0.5, d);
    \\    float borderMask = clamp(cardMask - innerEdge, 0.0, 1.0);
    \\    vec3 borderCol = mix(vec3(0.28, 0.27, 0.34), uFocusRgb, uHalo);
    \\    float borderAlpha = mix(0.32, 0.98, uHalo);
    \\    col.rgb = mix(col.rgb, borderCol, borderMask * borderAlpha);
    \\
    \\    // Soft optical outer halo around focused card
    \\    if (uHalo > 0.01 && d > -1.0) {
    \\        float spread = uGlowMargin;
    \\        float glow = exp(-max(d, 0.0) / (spread * 0.38)) * (1.0 - smoothstep(spread * 0.52, spread * 1.05, d));
    \\        float ga = glow * uHalo * 0.78 * uBreath * (1.0 - cardMask);
    \\        vec3 outRgb = (col.rgb * col.a + uFocusRgb * ga) / max(col.a + ga, 0.0001);
    \\        col = vec4(outRgb, clamp(col.a + ga, 0.0, 1.0));
    \\    }
    \\
    \\    if (col.a < 0.002) discard;
    \\    fragColor = col;
    \\}
;

/// 4. Anti-Aliased SDF Radial Progress Pie & Watched Checkmark Badge
pub const RADIAL_PIE_FRAG_SRC =
    \\#version 300 es
    \\precision highp float;
    \\
    \\in vec2 vUv;
    \\
    \\uniform float uFraction; // 0..1
    \\uniform float uWatched;  // > 0.5 renders crisp checkmark badge
    \\uniform vec3 uAccentRgb;
    \\
    \\out vec4 fragColor;
    \\
    \\float sdSegment(vec2 p, vec2 a, vec2 b) {
    \\    vec2 pa = p - a, ba = b - a;
    \\    float h = clamp(dot(pa, ba) / dot(ba, ba), 0.0, 1.0);
    \\    return length(pa - ba * h);
    \\}
    \\
    \\void main() {
    \\    vec2 p = vUv * 2.0 - 1.0; // -1..1
    \\    float r = length(p);
    \\    float aa = 0.08;
    \\
    \\    float outerMask = 1.0 - smoothstep(0.92 - aa, 0.92 + aa, r);
    \\    if (outerMask < 0.002) discard;
    \\
    \\    vec3 col = vec3(0.05, 0.05, 0.09);
    \\    float alpha = 0.86 * outerMask;
    \\
    \\    if (uWatched > 0.5) {
    \\        // Solid emerald disc with crisp dark checkmark
    \\        float disc = 1.0 - smoothstep(0.84 - aa, 0.84 + aa, r);
    \\        col = mix(col, uAccentRgb, disc);
    \\        float d1 = sdSegment(p, vec2(-0.36, 0.02), vec2(-0.08, 0.30));
    \\        float d2 = sdSegment(p, vec2(-0.08, 0.30), vec2(0.40, -0.26));
    \\        float ck = 1.0 - smoothstep(0.11 - aa * 0.6, 0.11 + aa * 0.6, min(d1, d2));
    \\        col = mix(col, vec3(0.04, 0.06, 0.05), ck);
    \\        alpha = outerMask * 0.96;
    \\    } else {
    \\        // Outer thin ring
    \\        float ring = (1.0 - smoothstep(0.88 - aa, 0.88 + aa, r)) * smoothstep(0.70 - aa, 0.70 + aa, r);
    \\        col = mix(col, uAccentRgb, ring * 0.92);
    \\
    \\        // Inner anti-aliased radial pie sector (starts at 12 o'clock, sweeps clockwise)
    \\        float innerDisc = 1.0 - smoothstep(0.62 - aa, 0.62 + aa, r);
    \\        // Angle in [0, 1) clockwise from top (-Y in screen coords)
    \\        float angle = atan(p.x, -p.y);
    \\        float normA = fract(angle / 6.28318530718);
    \\        float edge = 0.018 / max(r, 0.15);
    \\        float pieMask = 1.0 - smoothstep(uFraction - edge, uFraction + edge, normA);
    \\        if (uFraction <= 0.005) pieMask = 0.0;
    \\        if (uFraction >= 0.995) pieMask = 1.0;
    \\        col = mix(col, uAccentRgb, innerDisc * pieMask);
    \\    }
    \\
    \\    fragColor = vec4(col, alpha);
    \\}
;

/// 5. Tactile Velvet Scrub Bar Shader (Track + Glowing Progress Fill + Focus Thumb)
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
    \\
    \\out vec4 fragColor;
    \\
    \\float sdRound(vec2 p, vec2 b, float r) {
    \\    vec2 q = abs(p) - b + vec2(r);
    \\    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
    \\}
    \\
    \\void main() {
    \\    float cy = uSize.y * 0.5;
    \\    float trackH = mix(7.0, 9.0, uFocused);
    \\    float trackR = trackH * 0.5;
    \\    float padX = 12.0;
    \\    float trackW = max(uSize.x - padX * 2.0, 10.0);
    \\
    \\    vec2 tp = vLocalPx - vec2(padX + trackW * 0.5, cy);
    \\    float dTrack = sdRound(tp, vec2(trackW * 0.5, trackR), trackR);
    \\    float trackMask = 1.0 - smoothstep(-0.7, 0.7, dTrack);
    \\
    \\    vec4 col = vec4(vec3(0.28, 0.27, 0.36), trackMask * 0.72);
    \\
    \\    float fillW = trackW * clamp(uFraction, 0.0, 1.0);
    \\    if (fillW > 1.0) {
    \\        vec2 fp = vLocalPx - vec2(padX + fillW * 0.5, cy);
    \\        float dFill = sdRound(fp, vec2(fillW * 0.5, trackR), trackR);
    \\        float fillMask = 1.0 - smoothstep(-0.7, 0.7, dFill);
    \\        col.rgb = mix(col.rgb, uAccentRgb, fillMask);
    \\        col.a = max(col.a, fillMask * 0.98);
    \\    }
    \\
    \\    // Glowing scrub thumb
    \\    vec2 thumbCenter = vec2(padX + fillW, cy);
    \\    float dThumb = length(vLocalPx - thumbCenter);
    \\    float thumbR = mix(8.5, 11.5, uFocused);
    \\    float halo = exp(-max(dThumb - thumbR, 0.0) / 8.0) * (0.35 + 0.45 * uFocused);
    \\    float thumbMask = 1.0 - smoothstep(thumbR - 0.8, thumbR + 0.8, dThumb);
    \\
    \\    col.rgb = mix(col.rgb, uAccentRgb, halo * (1.0 - thumbMask));
    \\    col.a = clamp(col.a + halo * 0.75, 0.0, 1.0);
    \\    col.rgb = mix(col.rgb, vec3(0.98, 0.98, 1.0), thumbMask);
    \\    col.a = max(col.a, thumbMask);
    \\    col.a *= uAlpha;
    \\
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
