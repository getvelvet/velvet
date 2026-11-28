const std = @import("std");
const gl = @import("gl.zig").c;
const core = @import("../core/core.zig");

pub const MAX_TEXTURES: usize = 96;

pub const CachedTexture = struct {
    key: []u8,
    tex_id: gl.GLuint,
    width: i32,
    height: i32,
    last_used_frame: u64,
    is_uploaded: bool, // true = real brain artwork, false = procedural cinema fallback
};

pub const TextureCache = struct {
    allocator: std.mem.Allocator,
    entries: std.StringHashMap(CachedTexture),
    pending_loads: std.ArrayList([]u8),
    frame_counter: u64 = 1,

    pub fn init(allocator: std.mem.Allocator) TextureCache {
        return .{
            .allocator = allocator,
            .entries = std.StringHashMap(CachedTexture).init(allocator),
            .pending_loads = std.ArrayList([]u8).init(allocator),
        };
    }

    pub fn deinit(self: *TextureCache) void {
        var it = self.entries.iterator();
        while (it.next()) |kv| {
            if (kv.value_ptr.tex_id != 0) gl.glDeleteTextures(1, &kv.value_ptr.tex_id);
            self.allocator.free(kv.value_ptr.key);
        }
        self.entries.deinit();
        for (self.pending_loads.items) |k| self.allocator.free(k);
        self.pending_loads.deinit();
    }

    pub fn popPendingLoad(self: *TextureCache) ?[]u8 {
        if (self.pending_loads.items.len == 0) return null;
        return self.pending_loads.orderedRemove(0);
    }

    pub fn nextFrame(self: *TextureCache) void {
        self.frame_counter += 1;
    }

    /// Uploads straight-alpha RGBA artwork (top row first) keyed by artwork path.
    pub fn uploadRgba(self: *TextureCache, key: []const u8, width: i32, height: i32, rgba: []const u8) !void {
        if (width <= 0 or height <= 0) return;
        const expected: usize = @intCast(width * height * 4);
        if (rgba.len < expected) return;

        if (self.entries.getPtr(key)) |existing| {
            if (existing.tex_id == 0) {
                // Placeholder reserved by `lookupUploaded` (Clearlogos have no procedural fallback texture)
                existing.tex_id = createGlTexture(width, height, rgba.ptr);
            } else {
                gl.glBindTexture(gl.GL_TEXTURE_2D, existing.tex_id);
                gl.glTexImage2D(gl.GL_TEXTURE_2D, 0, gl.GL_RGBA8, width, height, 0, gl.GL_RGBA, gl.GL_UNSIGNED_BYTE, rgba.ptr);
            }
            existing.width = width;
            existing.height = height;
            existing.last_used_frame = self.frame_counter;
            existing.is_uploaded = true;
            return;
        }

        self.evictIfFull();

        const tid = createGlTexture(width, height, rgba.ptr);
        const owned_key = try self.allocator.dupe(u8, key);
        errdefer {
            gl.glDeleteTextures(1, &tid);
            self.allocator.free(owned_key);
        }
        try self.entries.put(owned_key, .{
            .key = owned_key,
            .tex_id = tid,
            .width = width,
            .height = height,
            .last_used_frame = self.frame_counter,
            .is_uploaded = true,
        });
    }

    fn requestLoad(self: *TextureCache, key: []const u8) void {
        if ((std.mem.startsWith(u8, key, "/") or std.mem.startsWith(u8, key, "http")) and self.pending_loads.items.len < 32) {
            if (self.allocator.dupe(u8, key)) |dup| {
                self.pending_loads.append(dup) catch self.allocator.free(dup);
            } else |_| {}
        }
    }

    /// Returns real uploaded artwork only (e.g. Clearlogos). On first miss, requests it from the host once
    /// and reserves a zero-texture placeholder so the request is not repeated every frame.
    pub fn lookupUploaded(self: *TextureCache, key: []const u8) ?*const CachedTexture {
        if (key.len == 0) return null;
        if (self.entries.getPtr(key)) |entry| {
            entry.last_used_frame = self.frame_counter;
            return if (entry.is_uploaded and entry.tex_id != 0) entry else null;
        }
        self.requestLoad(key);
        self.evictIfFull();
        const owned_key = self.allocator.dupe(u8, key) catch return null;
        self.entries.put(owned_key, .{
            .key = owned_key,
            .tex_id = 0,
            .width = 0,
            .height = 0,
            .last_used_frame = self.frame_counter,
            .is_uploaded = false,
        }) catch self.allocator.free(owned_key);
        return null;
    }

    /// True when real (host-uploaded) artwork exists for `key`.
    pub fn isUploaded(self: *const TextureCache, key: []const u8) bool {
        if (self.entries.get(key)) |e| return e.is_uploaded and e.tex_id != 0;
        return false;
    }

    /// Looks up uploaded artwork by key; if missing, synthesizes & caches a cinema-grade procedural
    /// poster or landscape fanart texture using the item's AdaptivePalette and hash seed.
    pub fn getOrGenerate(
        self: *TextureCache,
        key: []const u8,
        seed: u32,
        is_landscape: bool,
        focus_rgb: core.Rgb,
        ambient_rgb: core.Rgb,
    ) gl.GLuint {
        if (key.len > 0) {
            if (self.entries.getPtr(key)) |entry| {
                entry.last_used_frame = self.frame_counter;
                if (entry.tex_id != 0) return entry.tex_id;
            }
        }

        var proc_key_buf: [192]u8 = undefined;
        const cache_key = if (key.len > 0)
            key
        else
            std.fmt.bufPrint(&proc_key_buf, "proc:{x}:{s}", .{ seed, if (is_landscape) "L" else "P" }) catch "proc:default";

        if (self.entries.getPtr(cache_key)) |entry| {
            if (entry.tex_id != 0) {
                entry.last_used_frame = self.frame_counter;
                return entry.tex_id;
            }
            // Zero-texture placeholder (requested via lookupUploaded): drop it and synthesize below.
            if (self.entries.fetchRemove(cache_key)) |removed| self.allocator.free(removed.value.key);
        } else if (key.len > 0) {
            // Request real artwork from host when drawing a placeholder for a brain/remote path
            // (covers both un-prefetched cards and entries evicted from the 96-texture LRU cache).
            self.requestLoad(key);
        }

        self.evictIfFull();

        // Keep fallback synthesis tiny (24x14 / 16x24 = ~384 pixels) so uncached tiles
        // NEVER stall the 16ms GL render thread on 32-bit ARM Cortex-A55 TVs.
        // Hardware GL_LINEAR + GPU Gaussian blur turns this into a silky placeholder
        // in <0.05ms while real WebP artwork streams in asynchronously from the brain!
        const w: usize = if (is_landscape) 24 else 16;
        const h: usize = if (is_landscape) 14 else 24;
        var pixels_buf: [24 * 24 * 4]u8 = undefined;
        const pixels = pixels_buf[0 .. w * h * 4];

        generateFastCinemaGradient(pixels, w, h, seed, focus_rgb, ambient_rgb);

        const tid = createGlTexture(@intCast(w), @intCast(h), pixels.ptr);
        const owned_key = self.allocator.dupe(u8, cache_key) catch return tid;
        self.entries.put(owned_key, .{
            .key = owned_key,
            .tex_id = tid,
            .width = @intCast(w),
            .height = @intCast(h),
            .last_used_frame = self.frame_counter,
            .is_uploaded = false,
        }) catch {
            self.allocator.free(owned_key);
        };
        return tid;
    }

    fn evictIfFull(self: *TextureCache) void {
        if (self.entries.count() < MAX_TEXTURES) return;
        var oldest_key: ?[]const u8 = null;
        var oldest_frame: u64 = std.math.maxInt(u64);
        var it = self.entries.iterator();
        while (it.next()) |kv| {
            if (kv.value_ptr.last_used_frame < oldest_frame) {
                oldest_frame = kv.value_ptr.last_used_frame;
                oldest_key = kv.key_ptr.*;
            }
        }
        if (oldest_key) |k| {
            if (self.entries.fetchRemove(k)) |removed| {
                if (removed.value.tex_id != 0) gl.glDeleteTextures(1, &removed.value.tex_id);
                self.allocator.free(removed.value.key);
            }
        }
    }
};

fn createGlTexture(w: i32, h: i32, ptr: [*]const u8) gl.GLuint {
    var tid: gl.GLuint = 0;
    gl.glGenTextures(1, &tid);
    gl.glBindTexture(gl.GL_TEXTURE_2D, tid);
    gl.glTexImage2D(gl.GL_TEXTURE_2D, 0, gl.GL_RGBA8, w, h, 0, gl.GL_RGBA, gl.GL_UNSIGNED_BYTE, ptr);
    gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MIN_FILTER, gl.GL_LINEAR);
    gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MAG_FILTER, gl.GL_LINEAR);
    gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_WRAP_S, gl.GL_CLAMP_TO_EDGE);
    gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_WRAP_T, gl.GL_CLAMP_TO_EDGE);
    return tid;
}

fn hashF(x: u32) f32 {
    var v = x;
    v ^= v >> 16;
    v *%= 0x7feb352d;
    v ^= v >> 15;
    v *%= 0x846ca68b;
    v ^= v >> 16;
    return @as(f32, @floatFromInt(v & 0xFFFF)) / 65535.0;
}

/// Ultra-fast (<0.05 ms on ARMv7) atmospheric velvet fallback gradient.
/// Upscaled with GL_LINEAR so uncached tiles never cause a single dropped frame.
fn generateFastCinemaGradient(
    out: []u8,
    w: usize,
    h: usize,
    seed: u32,
    focus: core.Rgb,
    ambient: core.Rgb,
) void {
    const fx = 0.25 + 0.50 * hashF(seed +% 11);
    const fy = 0.25 + 0.25 * hashF(seed +% 23);
    const fw: f32 = @floatFromInt(w);
    const fh: f32 = @floatFromInt(h);
    const aspect = fw / fh;

    for (0..h) |yi| {
        const v = (@as(f32, @floatFromInt(yi)) + 0.5) / fh;
        for (0..w) |xi| {
            const u = (@as(f32, @floatFromInt(xi)) + 0.5) / fw;
            const dx = (u - fx) * aspect;
            const dy = v - fy;
            const d2 = dx * dx + dy * dy;
            const glow = 1.0 / (1.0 + d2 * 3.8);
            const shade = 0.35 + 0.65 * (1.0 - v * 0.72);

            const r = std.math.clamp((ambient.r * shade + focus.r * glow * 0.42 + 0.03), 0.0, 1.0);
            const g = std.math.clamp((ambient.g * shade + focus.g * glow * 0.38 + 0.025), 0.0, 1.0);
            const b = std.math.clamp((ambient.b * shade + focus.b * glow * 0.42 + 0.045), 0.0, 1.0);

            const off = (yi * w + xi) * 4;
            out[off + 0] = @intFromFloat(r * 255.0);
            out[off + 1] = @intFromFloat(g * 255.0);
            out[off + 2] = @intFromFloat(b * 255.0);
            out[off + 3] = 255;
        }
    }
}

/// Synthesizes theatrical, cinema-graded fallback artwork (kept for tests/reference).
fn generateCinemaArt(
    out: []u8,
    w: usize,
    h: usize,
    seed: u32,
    is_landscape: bool,
    focus: core.Rgb,
    ambient: core.Rgb,
) void {
    const motif = seed % 4;
    const fx = 0.25 + 0.50 * hashF(seed +% 11);
    const fy = if (is_landscape) 0.26 + 0.22 * hashF(seed +% 23) else 0.28 + 0.18 * hashF(seed +% 23);

    // Secondary complementary rim light
    const rim = core.Rgb{
        .r = std.math.clamp(1.0 - focus.r * 0.55 + 0.15, 0.15, 0.95),
        .g = std.math.clamp(focus.g * 0.65 + 0.20, 0.15, 0.90),
        .b = std.math.clamp(1.0 - focus.b * 0.35 + 0.20, 0.22, 0.98),
    };

    const fw: f32 = @floatFromInt(w);
    const fh: f32 = @floatFromInt(h);

    for (0..h) |yi| {
        const v = @as(f32, @floatFromInt(yi)) / fh;
        for (0..w) |xi| {
            const u = @as(f32, @floatFromInt(xi)) / fw;

            // Deep cinema base gradient
            var r = ambient.r * (0.45 + 0.65 * (1.0 - v)) + 0.03;
            var g = ambient.g * (0.45 + 0.65 * (1.0 - v)) + 0.025;
            var b = ambient.b * (0.45 + 0.65 * (1.0 - v)) + 0.045;

            // Primary theatrical key light orb
            const aspect = fw / fh;
            const dx = (u - fx) * aspect;
            const dy = v - fy;
            const dist = @sqrt(dx * dx + dy * dy);
            const key_glow = @exp(-dist * 2.15);
            const hot_core = @exp(-dist * 6.8) * 0.65;

            r += focus.r * (key_glow * 0.82 + hot_core);
            g += focus.g * (key_glow * 0.78 + hot_core);
            b += focus.b * (key_glow * 0.76 + hot_core);

            // Secondary counter-light on opposite side (kept subtle so poster stays cohesive with focus_rgb)
            const dx2 = (u - (1.0 - fx * 0.85)) * aspect;
            const dy2 = v - (0.68 - fy * 0.3);
            const rim_glow = @exp(-@sqrt(dx2 * dx2 + dy2 * dy2) * 2.8) * 0.18;
            r += rim.r * rim_glow;
            g += rim.g * rim_glow;
            b += rim.b * rim_glow;

            // Motif-specific cinema silhouettes & light shafts
            if (motif == 0) {
                // Epic horizon & layered mountain ridges
                const ridge1 = 0.64 + 0.07 * @sin(u * 5.2 + @as(f32, @floatFromInt(seed & 7))) + 0.035 * @cos(u * 11.4);
                const ridge2 = 0.76 + 0.05 * @cos(u * 7.5 + 1.3) + 0.025 * @sin(u * 17.0);
                if (v > ridge1) {
                    r *= 0.42;
                    g *= 0.44;
                    b *= 0.48;
                }
                if (v > ridge2) {
                    r *= 0.45;
                    g *= 0.45;
                    b *= 0.50;
                }
                // Anamorphic horizontal flare
                const flare = @exp(-@abs(v - fy) * 28.0) * @exp(-@abs(u - fx) * 2.2) * 0.48;
                r += focus.r * flare + flare * 0.35;
                g += focus.g * flare + flare * 0.35;
                b += focus.b * flare + flare * 0.35;
            } else if (motif == 1) {
                // Dramatic diagonal volumetric light beam + noir skyline
                const beam = @exp(-@abs((u - fx) * 0.9 - (v - fy) * 0.55) * 6.5) * (1.0 - v * 0.5) * 0.45;
                r += focus.r * beam + 0.14 * beam;
                g += focus.g * beam + 0.14 * beam;
                b += focus.b * beam + 0.14 * beam;

                const col_idx: u32 = @intFromFloat(@floor(u * 14.0));
                const bldg_top = 0.58 + 0.22 * hashF(seed ^ (col_idx *% 97));
                if (v > bldg_top) {
                    r *= 0.28;
                    g *= 0.29;
                    b *= 0.34;
                }
            } else if (motif == 2) {
                // Sci-fi orbital ring + eclipse silhouette
                const ring_d = @abs(dist - 0.34);
                const ring_glow = @exp(-ring_d * 34.0) * 0.65;
                r += focus.r * ring_glow + 0.25 * ring_glow;
                g += focus.g * ring_glow + 0.22 * ring_glow;
                b += focus.b * ring_glow + 0.30 * ring_glow;
                if (dist < 0.26) {
                    const shade = 0.22 + 0.78 * std.math.clamp((dist / 0.26), 0.0, 1.0);
                    r *= shade * 0.5;
                    g *= shade * 0.5;
                    b *= shade * 0.55;
                }
            } else {
                // Atmospheric twilight sea/ridge + sweeping cinema light cone + soft bokeh orbs
                const beam2 = @exp(-@abs((u - fx) * 0.65 + (v - fy) * 0.85) * 5.2) * 0.42;
                r += focus.r * beam2 + 0.12 * beam2;
                g += focus.g * beam2 + 0.12 * beam2;
                b += focus.b * beam2 + 0.12 * beam2;

                const coast = 0.67 + 0.06 * @cos(u * 4.4 + 0.8) + 0.028 * @sin(u * 13.0);
                const mist = @exp(-@abs(v - coast) * 14.0) * 0.24;
                r += focus.r * mist;
                g += focus.g * mist;
                b += focus.b * mist;
                if (v > coast) {
                    r *= 0.34;
                    g *= 0.36;
                    b *= 0.42;
                }
            }

            // Soft vignette & subtle cinema film grain
            const vx = (u - 0.5) * 1.45;
            const vy = (v - 0.5) * 1.35;
            const vig = 1.0 - std.math.clamp((vx * vx + vy * vy) * 0.52, 0.0, 0.58);
            const grain = (hashF(@truncate((yi *% 73856093) ^ (xi *% 19349663) ^ @as(usize, seed))) - 0.5) * 0.032;

            // Filmic tone-curve (soft shoulder so highlights look photographic)
            const rr = toneMap(r * vig + grain);
            const gg = toneMap(g * vig + grain);
            const bb = toneMap(b * vig + grain);

            const off = (yi * w + xi) * 4;
            out[off + 0] = @intFromFloat(std.math.clamp(rr * 255.0, 0.0, 255.0));
            out[off + 1] = @intFromFloat(std.math.clamp(gg * 255.0, 0.0, 255.0));
            out[off + 2] = @intFromFloat(std.math.clamp(bb * 255.0, 0.0, 255.0));
            out[off + 3] = 255;
        }
    }
}

fn toneMap(x: f32) f32 {
    const v = @max(x, 0.0);
    return v / (1.0 + v * 0.65);
}
