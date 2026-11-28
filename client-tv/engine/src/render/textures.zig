const std = @import("std");
const gl = @import("gl.zig").c;
const core = @import("../core/core.zig");

/// Browse + Continue Watching + Popular + Genres + Episodes stay resident together (no evict/pop-in).
pub const MAX_TEXTURES: usize = 160;
/// Logical texture byte ceiling (~96 MiB logical -> ~130 MB Mali GL mtrack) so 1280x720 HD backdrops
/// never crowd out 4K Dolby Vision decode buffers on 1.7 GB Fire TVs.
pub const MAX_VRAM_BYTES: usize = 96 * 1024 * 1024;
/// Max texture edge accepted from the host (GLES 3.0 guarantees 2048; TV GPUs report 4096+).
pub const MAX_TEXTURE_EDGE: i32 = 4096;
/// A visible art miss that has not been satisfied re-requests after this many frames (~6 s at 60 fps).
pub const RETRY_FRAMES: u64 = 360;
const PENDING_QUEUE_CAP: usize = 32;

pub const CachedTexture = struct {
    key: []u8,
    tex_id: gl.GLuint,
    width: i32,
    height: i32,
    vram_bytes: usize = 0,
    last_used_frame: u64,
    is_uploaded: bool, // true = real brain artwork, false = procedural cinema fallback
    /// Content revision; bumps whenever new pixels land in `tex_id` (blur cache invalidation).
    revision: u32 = 0,
    /// Frame at which real art was last requested from the host (0 = not requested yet).
    request_frame: u64 = 0,
    // Clearlogo analysis (computed at upload over the cropped alpha bounding box)
    invert_luma: bool = false,
    luma_lo: f32 = 0.0,
    luma_hi: f32 = 1.0,
};

pub const TexRef = struct { tex_id: gl.GLuint, revision: u32 };

pub fn isClearlogoKey(key: []const u8) bool {
    return std.mem.indexOf(u8, key, "/clearlogo/") != null or std.mem.indexOf(u8, key, "/logo/") != null;
}

/// Backdrops (1280x720) are shown upscaled full-bleed or heavily blurred (240x135 linear-light Gaussian),
/// so they skip the mip chain: -33% VRAM and no glGenerateMipmap stall. Measured on the real-art fixtures,
/// the blurred result moves by at most 3/255 versus mipmapped sampling.
pub fn isBackdropKey(key: []const u8) bool {
    return std.mem.indexOf(u8, key, "/backdrop/") != null;
}

/// Overflow-safe RGBA byte count for host-supplied dimensions (null when invalid or oversized).
pub fn rgbaByteCount(width: i32, height: i32) ?usize {
    if (width <= 0 or height <= 0 or width > MAX_TEXTURE_EDGE or height > MAX_TEXTURE_EDGE) return null;
    const px = std.math.mul(usize, @intCast(width), @intCast(height)) catch return null;
    return std.math.mul(usize, px, 4) catch null;
}

pub const LogoAnalysis = struct {
    x0: usize,
    y0: usize,
    w: usize,
    h: usize,
    invert: bool,
    luma_lo: f32,
    luma_hi: f32,
};

/// Tight alpha bounding box (alpha > 12) plus luminance statistics of the opaque logo pixels.
/// Dark wordmarks (alpha-weighted mean luma < 0.35) get `invert` so they glow ivory on obsidian.
pub fn analyzeLogo(rgba: []const u8, w: usize, h: usize) ?LogoAnalysis {
    var min_x: usize = w;
    var min_y: usize = h;
    var max_x: usize = 0;
    var max_y: usize = 0;
    var hist = [_]u32{0} ** 64;
    // Integer Rec.709 luma (54 + 183 + 19 = 256, so white stays 255): no per-pixel float on ARMv7.
    var luma_sum: u64 = 0; // sum(luma * alpha)
    var weight_sum: u64 = 0; // sum(alpha)
    var count: u32 = 0;
    for (0..h) |y| {
        const row = rgba[y * w * 4 .. (y + 1) * w * 4];
        var row_luma: u32 = 0; // <= 255 * 255 * MAX_TEXTURE_EDGE: fits u32
        var row_weight: u32 = 0;
        for (0..w) |x| {
            const a = row[x * 4 + 3];
            if (a <= 12) continue;
            if (x < min_x) min_x = x;
            if (x > max_x) max_x = x;
            if (y < min_y) min_y = y;
            if (y > max_y) max_y = y;
            const l: u32 = (@as(u32, row[x * 4]) * 54 + @as(u32, row[x * 4 + 1]) * 183 + @as(u32, row[x * 4 + 2]) * 19) >> 8;
            row_luma += l * a;
            row_weight += a;
            if (a > 128) {
                hist[l >> 2] += 1;
                count += 1;
            }
        }
        luma_sum += row_luma;
        weight_sum += row_weight;
    }
    if (max_x < min_x or max_y < min_y) return null;
    const mean: f32 = if (weight_sum > 0)
        @floatCast(@as(f64, @floatFromInt(luma_sum)) / (@as(f64, @floatFromInt(weight_sum)) * 255.0))
    else
        1.0;
    // 5th / 95th percentile of opaque luminance (robust against anti-aliased edges)
    var lo: f32 = 0.0;
    var hi: f32 = 1.0;
    if (count > 0) {
        const lo_n = count / 20;
        const hi_n = count - count / 20;
        var acc: u32 = 0;
        var lo_set = false;
        for (hist, 0..) |n, i| {
            acc += n;
            if (!lo_set and acc > lo_n) {
                lo = @as(f32, @floatFromInt(i)) / 63.0;
                lo_set = true;
            }
            if (acc >= hi_n) {
                hi = @as(f32, @floatFromInt(i)) / 63.0;
                break;
            }
        }
    }
    return .{
        .x0 = min_x,
        .y0 = min_y,
        .w = max_x - min_x + 1,
        .h = max_y - min_y + 1,
        .invert = mean < 0.35,
        .luma_lo = lo,
        .luma_hi = @max(hi, lo),
    };
}

pub const TextureCache = struct {
    allocator: std.mem.Allocator,
    entries: std.StringHashMap(CachedTexture),
    pending_loads: std.ArrayList([]u8),
    frame_counter: u64 = 1,
    revision_counter: u32 = 1,
    total_vram_bytes: usize = 0,

    pub fn init(allocator: std.mem.Allocator) TextureCache {
        return .{
            .allocator = allocator,
            .entries = std.StringHashMap(CachedTexture).init(allocator),
            .pending_loads = std.ArrayList([]u8).init(allocator),
        };
    }

    /// `gl_valid == false` skips GL deletes (EGL context already lost/replaced).
    pub fn deinitEx(self: *TextureCache, gl_valid: bool) void {
        var it = self.entries.iterator();
        while (it.next()) |kv| {
            if (gl_valid and kv.value_ptr.tex_id != 0) gl.glDeleteTextures(1, &kv.value_ptr.tex_id);
            self.allocator.free(kv.value_ptr.key);
        }
        self.entries.deinit();
        for (self.pending_loads.items) |k| self.allocator.free(k);
        self.pending_loads.deinit();
    }

    pub fn deinit(self: *TextureCache) void {
        self.deinitEx(true);
    }

    pub fn popPendingLoad(self: *TextureCache) ?[]u8 {
        if (self.pending_loads.items.len == 0) return null;
        return self.pending_loads.orderedRemove(0);
    }

    pub fn nextFrame(self: *TextureCache) void {
        self.frame_counter += 1;
    }

    fn nextRevision(self: *TextureCache) u32 {
        self.revision_counter +%= 1;
        if (self.revision_counter == 0) self.revision_counter = 1;
        return self.revision_counter;
    }

    /// Uploads straight-alpha RGBA artwork (top row first) keyed by artwork path.
    /// Clearlogos are cropped to their alpha bounding box and analysed for luminance-preserving tinting.
    pub fn uploadRgba(self: *TextureCache, key: []const u8, width: i32, height: i32, rgba: []const u8) !void {
        const expected = rgbaByteCount(width, height) orelse return error.InvalidTextureSize;
        if (rgba.len < expected) return error.TextureDataTooShort;
        if (key.len == 0) return error.EmptyTextureKey;

        var sub_x: usize = 0;
        var sub_y: usize = 0;
        var up_w: usize = @intCast(width);
        var up_h: usize = @intCast(height);
        var logo: ?LogoAnalysis = null;
        if (isClearlogoKey(key)) {
            logo = analyzeLogo(rgba[0..expected], up_w, up_h);
            if (logo) |l| {
                sub_x = l.x0;
                sub_y = l.y0;
                up_w = l.w;
                up_h = l.h;
            }
        }

        const use_mipmaps = !isBackdropKey(key);
        const raw_bytes = up_w * up_h * 4;
        const incoming_vram = if (use_mipmaps) (raw_bytes * 4) / 3 else raw_bytes;

        // Reserve ownership (key + map slot) BEFORE creating any GL object so no failure path leaks it.
        const existing_vram = if (self.entries.getPtr(key)) |e| e.vram_bytes else 0;
        const extra_vram = incoming_vram -| existing_vram;
        self.evictForBudget(if (self.entries.getPtr(key) == null) 1 else 0, extra_vram);

        const existing = self.entries.getPtr(key);
        var owned_key: ?[]u8 = null;
        if (existing == null) {
            owned_key = try self.allocator.dupe(u8, key);
            errdefer self.allocator.free(owned_key.?);
            try self.entries.ensureUnusedCapacity(1);
        }

        var tid: gl.GLuint = if (existing) |e| e.tex_id else 0;
        if (tid == 0) gl.glGenTextures(1, &tid);
        if (tid == 0) {
            if (owned_key) |k| self.allocator.free(k);
            return error.GlTextureCreateFailed;
        }
        // No glGetError() here: it forces a full GPU pipeline flush on Mali for every poster. Size, edge and
        // buffer length are validated above, so glTexImage2D gets only well-formed input.
        uploadSubImage(tid, rgba.ptr, @intCast(width), sub_x, sub_y, up_w, up_h, use_mipmaps);

        const rev = self.nextRevision();
        const entry: *CachedTexture = if (existing) |e| e else blk: {
            self.entries.putAssumeCapacity(owned_key.?, .{
                .key = owned_key.?,
                .tex_id = tid,
                .width = 0,
                .height = 0,
                .vram_bytes = 0,
                .last_used_frame = self.frame_counter,
                .is_uploaded = true,
            });
            break :blk self.entries.getPtr(owned_key.?).?;
        };
        self.total_vram_bytes = self.total_vram_bytes -| entry.vram_bytes + incoming_vram;
        entry.tex_id = tid;
        entry.width = @intCast(up_w);
        entry.height = @intCast(up_h);
        entry.vram_bytes = incoming_vram;
        entry.last_used_frame = self.frame_counter;
        entry.is_uploaded = true;
        entry.revision = rev;
        entry.request_frame = 0;
        if (logo) |l| {
            entry.invert_luma = l.invert;
            entry.luma_lo = l.luma_lo;
            entry.luma_hi = l.luma_hi;
        }
    }

    fn alreadyQueued(self: *const TextureCache, key: []const u8) bool {
        for (self.pending_loads.items) |k| {
            if (std.mem.eql(u8, k, key)) return true;
        }
        return false;
    }

    /// Queues a host request; returns true only when the request is (or already was) enqueued.
    fn requestLoad(self: *TextureCache, key: []const u8) bool {
        if (!(std.mem.startsWith(u8, key, "/") or std.mem.startsWith(u8, key, "http"))) return false;
        if (self.alreadyQueued(key)) return true;
        if (self.pending_loads.items.len >= PENDING_QUEUE_CAP) return false;
        const dup = self.allocator.dupe(u8, key) catch return false;
        self.pending_loads.append(dup) catch {
            self.allocator.free(dup);
            return false;
        };
        return true;
    }

    /// Re-requests a visible, still-missing artwork after a backoff (or immediately if never enqueued).
    fn maybeRetry(self: *TextureCache, entry: *CachedTexture) void {
        if (entry.is_uploaded) return;
        if (entry.request_frame != 0 and self.frame_counter -% entry.request_frame < RETRY_FRAMES) return;
        if (self.requestLoad(entry.key)) entry.request_frame = self.frame_counter;
    }

    /// Returns real uploaded artwork only (e.g. Clearlogos). On a miss it requests the art from the host
    /// and reserves a zero-texture placeholder; visible misses retry with backoff instead of sticking.
    pub fn lookupUploaded(self: *TextureCache, key: []const u8) ?*const CachedTexture {
        if (key.len == 0) return null;
        if (self.entries.getPtr(key)) |entry| {
            entry.last_used_frame = self.frame_counter;
            if (entry.is_uploaded and entry.tex_id != 0) return entry;
            self.maybeRetry(entry);
            return null;
        }
        self.evictIfFull();
        const owned_key = self.allocator.dupe(u8, key) catch return null;
        self.entries.put(owned_key, .{
            .key = owned_key,
            .tex_id = 0,
            .width = 0,
            .height = 0,
            .last_used_frame = self.frame_counter,
            .is_uploaded = false,
        }) catch {
            self.allocator.free(owned_key);
            return null;
        };
        if (self.entries.getPtr(key)) |entry| self.maybeRetry(entry);
        return null;
    }

    /// True when real (host-uploaded) artwork exists for `key`.
    pub fn isUploaded(self: *const TextureCache, key: []const u8) bool {
        if (self.entries.get(key)) |e| return e.is_uploaded and e.tex_id != 0;
        return false;
    }

    pub fn getOrGenerate(
        self: *TextureCache,
        key: []const u8,
        seed: u32,
        is_landscape: bool,
        focus_rgb: core.Rgb,
        ambient_rgb: core.Rgb,
    ) gl.GLuint {
        return self.getOrGenerateRef(key, seed, is_landscape, focus_rgb, ambient_rgb).tex_id;
    }

    /// Looks up uploaded artwork by key; if missing, synthesizes & caches a tiny procedural placeholder
    /// (requesting the real art, retried with backoff) and returns it with its content revision.
    pub fn getOrGenerateRef(
        self: *TextureCache,
        key: []const u8,
        seed: u32,
        is_landscape: bool,
        focus_rgb: core.Rgb,
        ambient_rgb: core.Rgb,
    ) TexRef {
        var proc_key_buf: [192]u8 = undefined;
        const cache_key = if (key.len > 0)
            key
        else
            std.fmt.bufPrint(&proc_key_buf, "proc:{x}:{s}", .{ seed, if (is_landscape) "L" else "P" }) catch "proc:default";

        if (self.entries.getPtr(cache_key)) |entry| {
            entry.last_used_frame = self.frame_counter;
            if (entry.tex_id != 0) {
                if (key.len > 0) self.maybeRetry(entry);
                return .{ .tex_id = entry.tex_id, .revision = entry.revision };
            }
        }

        // Keep fallback synthesis tiny (24x14 / 16x24) so uncached tiles never stall the GL thread.
        const w: usize = if (is_landscape) 24 else 16;
        const h: usize = if (is_landscape) 14 else 24;
        var pixels_buf: [24 * 24 * 4]u8 = undefined;
        const pixels = pixels_buf[0 .. w * h * 4];
        generateFastCinemaGradient(pixels, w, h, seed, focus_rgb, ambient_rgb);

        // Zero-texture placeholder (reserved by lookupUploaded): fill it in place.
        if (self.entries.getPtr(cache_key)) |entry| {
            var tid: gl.GLuint = 0;
            gl.glGenTextures(1, &tid);
            uploadSubImage(tid, pixels.ptr, w, 0, 0, w, h, false);
            entry.tex_id = tid;
            entry.width = @intCast(w);
            entry.height = @intCast(h);
            entry.revision = self.nextRevision();
            if (key.len > 0) self.maybeRetry(entry);
            return .{ .tex_id = tid, .revision = entry.revision };
        }

        self.evictIfFull();
        const owned_key = self.allocator.dupe(u8, cache_key) catch return .{ .tex_id = 0, .revision = 0 };
        self.entries.ensureUnusedCapacity(1) catch {
            self.allocator.free(owned_key);
            return .{ .tex_id = 0, .revision = 0 };
        };
        var tid: gl.GLuint = 0;
        gl.glGenTextures(1, &tid);
        uploadSubImage(tid, pixels.ptr, w, 0, 0, w, h, false);
        const rev = self.nextRevision();
        self.entries.putAssumeCapacity(owned_key, .{
            .key = owned_key,
            .tex_id = tid,
            .width = @intCast(w),
            .height = @intCast(h),
            .last_used_frame = self.frame_counter,
            .is_uploaded = false,
            .revision = rev,
        });
        if (key.len > 0) {
            if (self.entries.getPtr(owned_key)) |entry| self.maybeRetry(entry);
        }
        return .{ .tex_id = tid, .revision = rev };
    }

    fn evictIfFull(self: *TextureCache) void {
        self.evictForBudget(1, 0);
    }

    /// Evicts oldest offscreen textures until both slot count (`MAX_TEXTURES`) and VRAM (`MAX_VRAM_BYTES`)
    /// have headroom. Under VRAM pressure, evicts offscreen 1280x720 backdrops first so posters stay hot.
    fn evictForBudget(self: *TextureCache, add_slots: usize, add_bytes: usize) void {
        var guard: usize = 0;
        while (guard < MAX_TEXTURES and (self.entries.count() + add_slots > MAX_TEXTURES or self.total_vram_bytes + add_bytes > MAX_VRAM_BYTES)) : (guard += 1) {
            const vram_pressure = self.total_vram_bytes + add_bytes > MAX_VRAM_BYTES;
            var best_key: ?[]const u8 = null;
            var best_is_heavy = false;
            var oldest_frame: u64 = std.math.maxInt(u64);
            var it = self.entries.iterator();
            while (it.next()) |kv| {
                // Never evict something drawn this frame (keeps a stationary wall resident).
                if (kv.value_ptr.last_used_frame >= self.frame_counter) continue;
                const heavy = vram_pressure and kv.value_ptr.vram_bytes >= 2 * 1024 * 1024;
                const better = if (best_key == null)
                    true
                else if (heavy != best_is_heavy)
                    heavy
                else
                    kv.value_ptr.last_used_frame < oldest_frame;
                if (better) {
                    best_key = kv.key_ptr.*;
                    best_is_heavy = heavy;
                    oldest_frame = kv.value_ptr.last_used_frame;
                }
            }
            const victim = best_key orelse break;
            if (self.entries.fetchRemove(victim)) |removed| {
                self.total_vram_bytes -|= removed.value.vram_bytes;
                if (removed.value.tex_id != 0) gl.glDeleteTextures(1, &removed.value.tex_id);
                self.allocator.free(removed.value.key);
            } else break;
        }
    }
};

/// Uploads a (sub-)rectangle of a top-row-first RGBA image. Posters, landscapes/stills and Clearlogos get a
/// full mip chain (trilinear minification: no shimmer on 2x-minified art); backdrops do not.
fn uploadSubImage(tid: gl.GLuint, ptr: [*]const u8, row_len: usize, x0: usize, y0: usize, w: usize, h: usize, mipmaps: bool) void {
    gl.glBindTexture(gl.GL_TEXTURE_2D, tid);
    gl.glPixelStorei(gl.GL_UNPACK_ALIGNMENT, 1);
    gl.glPixelStorei(gl.GL_UNPACK_ROW_LENGTH, @intCast(row_len));
    gl.glPixelStorei(gl.GL_UNPACK_SKIP_PIXELS, @intCast(x0));
    gl.glPixelStorei(gl.GL_UNPACK_SKIP_ROWS, @intCast(y0));
    gl.glTexImage2D(gl.GL_TEXTURE_2D, 0, gl.GL_RGBA8, @intCast(w), @intCast(h), 0, gl.GL_RGBA, gl.GL_UNSIGNED_BYTE, ptr);
    gl.glPixelStorei(gl.GL_UNPACK_ROW_LENGTH, 0);
    gl.glPixelStorei(gl.GL_UNPACK_SKIP_PIXELS, 0);
    gl.glPixelStorei(gl.GL_UNPACK_SKIP_ROWS, 0);
    gl.glPixelStorei(gl.GL_UNPACK_ALIGNMENT, 4);
    if (mipmaps) {
        gl.glGenerateMipmap(gl.GL_TEXTURE_2D);
        gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MIN_FILTER, gl.GL_LINEAR_MIPMAP_LINEAR);
    } else {
        gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MIN_FILTER, gl.GL_LINEAR);
    }
    gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MAG_FILTER, gl.GL_LINEAR);
    gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_WRAP_S, gl.GL_CLAMP_TO_EDGE);
    gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_WRAP_T, gl.GL_CLAMP_TO_EDGE);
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
