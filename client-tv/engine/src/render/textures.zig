//! Velvet artwork texture cache wrapping `kiln.gfx.textures.TextureCache`.
//! Preserves VET2 contract constants (verified by `scripts/check-contracts.py`), Clearlogo
//! alpha-bbox cropping + luminance analysis, host retry queue, and fast cinema gradient fallbacks.
const std = @import("std");
const kiln_gl = @import("kiln").gfx.gl;
const gl = kiln_gl.c;
const kiln_tex = @import("kiln").gfx.textures;
const core = @import("../core/core.zig");

/// Browse + Continue Watching + Popular + Genres + Episodes stay resident together (no evict/pop-in).
pub const MAX_TEXTURES: usize = 160;
/// Logical texture byte ceiling including mipmaps (~48 MiB logical -> ~90–100 MB Mali GL mtrack)
/// so 1280x720 HD backdrops never crowd out 4K Dolby Vision decode buffers on 1.7 GB Fire TVs.
pub const MAX_VRAM_BYTES: usize = 48 * 1024 * 1024;
/// Max texture edge accepted from the host (GLES 3.0 guarantees 2048; TV GPUs report 4096+).
pub const MAX_TEXTURE_EDGE: i32 = 4096;
/// Compressed artwork container constants (verified against `etc2.rs` and `Etc2Art.kt`).
pub const ETC2_MAGIC: [4]u8 = .{ 'V', 'E', 'T', '2' };
pub const ETC2_CONTAINER_VERSION: u8 = 1;
pub const ETC2_HEADER_BYTES: usize = 16;
pub const GL_COMPRESSED_RGB8_ETC2: i32 = 0x9274;
pub const COMPRESSED_FORMAT_BIT_ETC2_RGB8: i32 = 1;
/// A visible art miss that has not been satisfied re-requests after this many seconds of wall time.
pub const RETRY_SECS: f32 = 4.0;
const PENDING_QUEUE_CAP: usize = 32;
const MAX_MISSING_LOGOS: usize = 160;

pub const UploadedLogoRef = struct {
    tex_id: gl.GLuint,
    width: i32,
    height: i32,
    invert_luma: bool = false,
    luma_lo: f32 = 0.0,
    luma_hi: f32 = 1.0,
};

pub const TexRef = struct { tex_id: gl.GLuint, revision: u32, is_uploaded: bool = false };

const VelvetMeta = struct {
    key: []u8,
    is_uploaded: bool = false,
    /// Monotonic engine `elapsed_secs` when this key was last requested (`< 0` = never requested).
    last_request_secs: f32 = -1.0,
    last_used_frame: u64 = 0,
    invert_luma: bool = false,
    luma_lo: f32 = 0.0,
    luma_hi: f32 = 1.0,
};

pub fn isClearlogoKey(key: []const u8) bool {
    return std.mem.find(u8, key, "/clearlogo/") != null or std.mem.find(u8, key, "/logo/") != null;
}

/// Backdrops (1280x720) are shown upscaled full-bleed or heavily blurred (240x135 linear-light Gaussian),
/// so they skip the mip chain: -33% VRAM and no glGenerateMipmap stall.
pub fn isBackdropKey(key: []const u8) bool {
    return std.mem.find(u8, key, "/backdrop/") != null;
}

/// Overflow-safe RGBA byte count for host-supplied dimensions (null when invalid or oversized).
pub fn rgbaByteCount(width: i32, height: i32) ?usize {
    if (width <= 0 or height <= 0 or width > MAX_TEXTURE_EDGE or height > MAX_TEXTURE_EDGE) return null;
    return kiln_tex.rgbaByteCount(width, height);
}

/// Exact number of mip levels in a full chain down to 1x1.
pub const maxMipLevels = kiln_tex.maxMipLevels;

/// Overflow-safe byte count for one ETC2 RGB8 mip level (8 bytes per 4x4 block).
pub fn etc2LevelBytes(width: usize, height: usize) ?usize {
    if (width == 0 or height == 0 or width > MAX_TEXTURE_EDGE or height > MAX_TEXTURE_EDGE) return null;
    return kiln_tex.etc2LevelBytes(width, height);
}

/// Overflow-safe total byte count for `levels` concatenated ETC2 RGB8 mip levels starting at `width x height`.
pub fn etc2ByteCount(width: i32, height: i32, levels: i32) ?usize {
    if (width <= 0 or height <= 0 or width > MAX_TEXTURE_EDGE or height > MAX_TEXTURE_EDGE) return null;
    return kiln_tex.etc2ByteCount(width, height, levels);
}

/// Probes the active GLES3 context for hardware-supported compressed artwork formats.
pub fn queryCompressedArtFormats() i32 {
    return if (kiln_gl.GlCaps.probe().has_etc2_rgb8) COMPRESSED_FORMAT_BIT_ETC2_RGB8 else 0;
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
    var hist: [64]u32 = @splat(0);
    var luma_sum: u64 = 0;
    var weight_sum: u64 = 0;
    var count: u32 = 0;
    for (0..h) |y| {
        const row = rgba[y * w * 4 .. (y + 1) * w * 4];
        var row_luma: u32 = 0;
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
    inner: *kiln_tex.TextureCache,
    meta: std.StringHashMap(VelvetMeta),
    pending_loads: std.ArrayList([]u8),
    /// True when the latest render frame drew at least one still-missing artwork key.
    has_unloaded_art: bool = false,
    /// Monotonic wall-clock seconds (`AppState.elapsed_secs`) observed by render/replay.
    current_secs: f32 = 0.0,
    /// Monotonic wall-clock seconds of the last full render that evaluated unloaded-art retries.
    last_retry_check_secs: f32 = 0.0,

    /// Wraps `kiln.gfx.Renderer.textures` so Velvet and Kiln share a single VRAM budget and LRU.
    pub fn initBorrowed(allocator: std.mem.Allocator, inner: *kiln_tex.TextureCache) TextureCache {
        return .{
            .allocator = allocator,
            .inner = inner,
            .meta = std.StringHashMap(VelvetMeta).init(allocator),
            .pending_loads = .empty,
        };
    }

    /// Frees Velvet-side metadata and pending queues; `inner` is owned and freed by `kiln.gfx.Renderer`.
    pub fn deinit(self: *TextureCache) void {
        var it = self.meta.iterator();
        while (it.next()) |kv| self.allocator.free(kv.value_ptr.key);
        self.meta.deinit();
        for (self.pending_loads.items) |k| self.allocator.free(k);
        self.pending_loads.deinit(self.allocator);
    }

    pub fn popPendingLoad(self: *TextureCache) ?[]u8 {
        if (self.pending_loads.items.len == 0) return null;
        return self.pending_loads.orderedRemove(0);
    }

    pub fn setClock(self: *TextureCache, elapsed_secs: f32) void {
        self.current_secs = elapsed_secs;
    }

    pub fn resetFrameFlags(self: *TextureCache) void {
        self.has_unloaded_art = false;
        self.last_retry_check_secs = self.current_secs;
    }

    pub fn retryDue(self: *const TextureCache, elapsed_secs: f32) bool {
        return self.has_unloaded_art and (elapsed_secs - self.last_retry_check_secs) >= RETRY_SECS;
    }

    pub fn revisionCounter(self: *const TextureCache) u32 {
        return self.inner.revision_counter;
    }

    pub fn frameCounter(self: *const TextureCache) u64 {
        return self.inner.frame_counter;
    }

    pub fn totalVramBytes(self: *const TextureCache) usize {
        return self.inner.total_vram_bytes;
    }

    pub fn textureCount(self: *const TextureCache) usize {
        return self.inner.texture_count;
    }

    fn upsertMeta(self: *TextureCache, key: []const u8) !*VelvetMeta {
        if (self.meta.getPtr(key)) |m| {
            m.last_used_frame = self.inner.frame_counter;
            return m;
        }
        // Keep metadata bounded by evicting stale unbacked placeholder keys when over cap.
        if (self.meta.count() >= MAX_TEXTURES + MAX_MISSING_LOGOS) {
            var oldest: ?*const VelvetMeta = null;
            var it = self.meta.valueIterator();
            while (it.next()) |m| {
                if (self.inner.entries.get(m.key) == null and (oldest == null or m.last_used_frame < oldest.?.last_used_frame)) {
                    oldest = m;
                }
            }
            if (oldest) |m| {
                const stale = m.key;
                _ = self.meta.remove(stale);
                self.allocator.free(stale);
            }
        }
        const owned = try self.allocator.dupe(u8, key);
        errdefer self.allocator.free(owned);
        try self.meta.put(owned, .{
            .key = owned,
            .last_used_frame = self.inner.frame_counter,
        });
        return self.meta.getPtr(owned).?;
    }

    /// Uploads straight-alpha RGBA artwork (top row first) keyed by artwork path.
    /// Clearlogos are cropped to their alpha bounding box and analysed for luminance-preserving tinting.
    pub fn uploadRgba(self: *TextureCache, key: []const u8, width: i32, height: i32, rgba: []const u8) !void {
        const expected = rgbaByteCount(width, height) orelse return error.InvalidTextureSize;
        if (rgba.len < expected) return error.TextureDataTooShort;
        if (key.len == 0) return error.EmptyTextureKey;

        var rect = kiln_tex.SubRect{ .x = 0, .y = 0, .w = width, .h = height };
        var logo: ?LogoAnalysis = null;
        if (isClearlogoKey(key)) {
            logo = analyzeLogo(rgba[0..expected], @intCast(width), @intCast(height));
            if (logo) |l| {
                rect = .{
                    .x = @intCast(l.x0),
                    .y = @intCast(l.y0),
                    .w = @intCast(l.w),
                    .h = @intCast(l.h),
                };
            }
        }

        _ = try self.inner.uploadRgbaSubRect(key, width, height, rect, rgba, .{
            .mipmaps = !isBackdropKey(key),
            .heavy_evict_first = isBackdropKey(key),
        });
        const m = try self.upsertMeta(key);
        m.is_uploaded = true;
        m.last_request_secs = -1.0;
        if (logo) |l| {
            m.invert_luma = l.invert;
            m.luma_lo = l.luma_lo;
            m.luma_hi = l.luma_hi;
        }
    }

    /// Uploads a pre-compressed ETC2 RGB8 texture (level 0 first, concatenated mip chain).
    /// Clearlogos require alpha and must stay on `uploadRgba`.
    pub fn uploadCompressed(
        self: *TextureCache,
        key: []const u8,
        width: i32,
        height: i32,
        gl_format: i32,
        levels: i32,
        data: []const u8,
    ) !void {
        if (key.len == 0) return error.EmptyTextureKey;
        if (isClearlogoKey(key)) return error.ClearlogoRequiresRgba;
        if (gl_format != GL_COMPRESSED_RGB8_ETC2) return error.UnsupportedCompressedFormat;
        if (etc2ByteCount(width, height, levels) == null) return error.InvalidTextureSize;

        _ = try self.inner.uploadCompressedEtc2(key, width, height, levels, data, isBackdropKey(key));
        const m = try self.upsertMeta(key);
        m.is_uploaded = true;
        m.last_request_secs = -1.0;
    }

    fn alreadyQueued(self: *const TextureCache, key: []const u8) bool {
        for (self.pending_loads.items) |k| {
            if (std.mem.eql(u8, k, key)) return true;
        }
        return false;
    }

    fn requestLoad(self: *TextureCache, key: []const u8) bool {
        if (!(std.mem.startsWith(u8, key, "/") or std.mem.startsWith(u8, key, "http"))) return false;
        if (self.alreadyQueued(key)) return true;
        if (self.pending_loads.items.len >= PENDING_QUEUE_CAP) return false;
        const dup = self.allocator.dupe(u8, key) catch return false;
        self.pending_loads.append(self.allocator, dup) catch {
            self.allocator.free(dup);
            return false;
        };
        return true;
    }

    fn maybeRetry(self: *TextureCache, m: *VelvetMeta) void {
        if (m.is_uploaded) return;
        self.has_unloaded_art = true;
        if (m.last_request_secs >= 0.0 and (self.current_secs - m.last_request_secs) < RETRY_SECS) return;
        if (self.requestLoad(m.key)) m.last_request_secs = self.current_secs;
    }

    /// Returns real uploaded artwork only (e.g. Clearlogos). On a miss it requests the art from the host
    /// and tracks retry backoff.
    pub fn lookupUploaded(self: *TextureCache, key: []const u8) ?UploadedLogoRef {
        if (key.len == 0) return null;
        if (self.inner.lookup(key)) |ref| {
            if (self.meta.getPtr(key)) |m| {
                m.last_used_frame = self.inner.frame_counter;
                if (m.is_uploaded) {
                    return .{
                        .tex_id = ref.tex_id,
                        .width = ref.width,
                        .height = ref.height,
                        .invert_luma = m.invert_luma,
                        .luma_lo = m.luma_lo,
                        .luma_hi = m.luma_hi,
                    };
                }
                self.maybeRetry(m);
                return null;
            }
        }
        const m = self.upsertMeta(key) catch return null;
        m.is_uploaded = false;
        self.maybeRetry(m);
        return null;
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

        if (self.inner.lookup(cache_key)) |ref| {
            var is_up = false;
            if (self.meta.getPtr(cache_key)) |m| {
                m.last_used_frame = self.inner.frame_counter;
                is_up = m.is_uploaded;
                if (key.len > 0) self.maybeRetry(m);
            }
            return .{ .tex_id = ref.tex_id, .revision = ref.revision, .is_uploaded = is_up };
        }

        const w: usize = if (is_landscape) 24 else 16;
        const h: usize = if (is_landscape) 14 else 24;
        var pixels_buf: [24 * 24 * 4]u8 = undefined;
        const pixels = pixels_buf[0 .. w * h * 4];
        generateFastCinemaGradient(pixels, w, h, seed, focus_rgb, ambient_rgb);

        const ref = self.inner.uploadRgba(cache_key, @intCast(w), @intCast(h), pixels, .{
            .mipmaps = false,
            .heavy_evict_first = false,
        }) catch return .{ .tex_id = 0, .revision = 0 };

        if (self.upsertMeta(cache_key)) |m| {
            m.is_uploaded = false;
            if (key.len > 0) self.maybeRetry(m);
        } else |_| {}
        return .{ .tex_id = ref.tex_id, .revision = ref.revision, .is_uploaded = false };
    }
};

pub fn hashF(x: u32) f32 {
    var v = x;
    v ^= v >> 16;
    v *%= 0x7feb352d;
    v ^= v >> 15;
    v *%= 0x846ca68b;
    v ^= v >> 16;
    return @as(f32, @floatFromInt(v & 0xFFFF)) / 65535.0;
}

/// Ultra-fast (<0.05 ms on ARMv7) atmospheric velvet fallback gradient.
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

test "etc2ByteCount matches VET2 container sizes and rejects invalid bounds" {
    try std.testing.expectEqual(@as(?usize, 90_912), etc2ByteCount(300, 450, 9));
    try std.testing.expectEqual(@as(?usize, 153_960), etc2ByteCount(640, 360, 10));
    try std.testing.expectEqual(@as(?usize, 460_800), etc2ByteCount(1280, 720, 1));
    try std.testing.expectEqual(@as(?usize, null), etc2ByteCount(0, 450, 1));
    try std.testing.expectEqual(@as(?usize, null), etc2ByteCount(300, 450, 0));
    try std.testing.expectEqual(@as(?usize, null), etc2ByteCount(300, 450, 10));
    try std.testing.expectEqual(@as(?usize, null), etc2ByteCount(MAX_TEXTURE_EDGE + 1, 64, 1));
}

test "unloaded artwork retries on monotonic wall clock without full renders advancing frame_counter" {
    var dummy_inner: kiln_tex.TextureCache = undefined;
    var cache = TextureCache.initBorrowed(std.testing.allocator, &dummy_inner);
    defer cache.deinit();

    var key_buf = "/api/v1/artwork/poster/dead.webp".*;
    var meta = VelvetMeta{ .key = &key_buf, .is_uploaded = false };

    // First miss at t = 1.0s queues immediately.
    cache.setClock(1.0);
    cache.resetFrameFlags();
    cache.maybeRetry(&meta);
    try std.testing.expect(cache.has_unloaded_art);
    try std.testing.expect(!cache.retryDue(1.0 + RETRY_SECS - 0.1));
    if (cache.popPendingLoad()) |k| std.testing.allocator.free(k) else return error.TestUnexpectedResult;

    // Inside retry window: suppressed even if redrawn.
    cache.setClock(1.0 + RETRY_SECS - 0.5);
    cache.maybeRetry(&meta);
    try std.testing.expect(cache.popPendingLoad() == null);

    // Once RETRY_SECS of monotonic time elapses (e.g. during 4 Hz replayStable), retryDue fires and re-queues.
    const next_t = 1.0 + RETRY_SECS + 0.1;
    try std.testing.expect(cache.retryDue(next_t));
    cache.setClock(next_t);
    cache.resetFrameFlags();
    cache.maybeRetry(&meta);
    if (cache.popPendingLoad()) |k| std.testing.allocator.free(k) else return error.TestUnexpectedResult;
}
