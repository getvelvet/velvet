const std = @import("std");
const gl = @import("gl.zig").c;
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
/// A visible art miss that has not been satisfied re-requests after this many frames (~6 s at 60 fps).
pub const RETRY_FRAMES: u64 = 360;
const PENDING_QUEUE_CAP: usize = 32;
const MAX_MISSING_LOGOS: usize = 160;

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

pub const TexRef = struct { tex_id: gl.GLuint, revision: u32, is_uploaded: bool = false };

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

/// Exact number of mip levels in a full chain down to 1x1.
pub fn maxMipLevels(width: usize, height: usize) usize {
    if (width == 0 or height == 0) return 0;
    const max_dim: u32 = @intCast(@max(width, height));
    return 32 - @clz(max_dim);
}

/// Overflow-safe byte count for one ETC2 RGB8 mip level (8 bytes per 4x4 block).
pub fn etc2LevelBytes(width: usize, height: usize) ?usize {
    if (width == 0 or height == 0 or width > MAX_TEXTURE_EDGE or height > MAX_TEXTURE_EDGE) return null;
    const bx = (width + 3) / 4;
    const by = (height + 3) / 4;
    const blocks = std.math.mul(usize, bx, by) catch return null;
    return std.math.mul(usize, blocks, 8) catch return null;
}

/// Overflow-safe total byte count for `levels` concatenated ETC2 RGB8 mip levels starting at `width x height`.
pub fn etc2ByteCount(width: i32, height: i32, levels: i32) ?usize {
    if (width <= 0 or height <= 0 or width > MAX_TEXTURE_EDGE or height > MAX_TEXTURE_EDGE) return null;
    const uw: usize = @intCast(width);
    const uh: usize = @intCast(height);
    const max_l = maxMipLevels(uw, uh);
    if (levels <= 0 or @as(usize, @intCast(levels)) > max_l) return null;
    var total: usize = 0;
    var w = uw;
    var h = uh;
    for (0..@intCast(levels)) |_| {
        const lvl = etc2LevelBytes(w, h) orelse return null;
        total = std.math.add(usize, total, lvl) catch return null;
        w = @max(1, w / 2);
        h = @max(1, h / 2);
    }
    return total;
}

/// Probes the active GLES3 context for hardware-supported compressed artwork formats.
pub fn queryCompressedArtFormats() i32 {
    var count: gl.GLint = 0;
    gl.glGetIntegerv(gl.GL_NUM_COMPRESSED_TEXTURE_FORMATS, &count);
    if (count <= 0) return 0;
    const n: usize = @min(@as(usize, @intCast(count)), 128);
    var formats: [128]gl.GLint = undefined;
    if (@as(usize, @intCast(count)) <= formats.len) {
        gl.glGetIntegerv(gl.GL_COMPRESSED_TEXTURE_FORMATS, &formats);
        for (formats[0..n]) |fmt| {
            if (fmt == GL_COMPRESSED_RGB8_ETC2) return COMPRESSED_FORMAT_BIT_ETC2_RGB8;
        }
        return 0;
    }
    // Drivers advertising >128 formats: allocate dynamically on C allocator.
    const alloc = std.heap.c_allocator.alloc(gl.GLint, @intCast(count)) catch return 0;
    defer std.heap.c_allocator.free(alloc);
    gl.glGetIntegerv(gl.GL_COMPRESSED_TEXTURE_FORMATS, alloc.ptr);
    for (alloc) |fmt| {
        if (fmt == GL_COMPRESSED_RGB8_ETC2) return COMPRESSED_FORMAT_BIT_ETC2_RGB8;
    }
    return 0;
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
    texture_count: usize = 0,
    /// True when the latest render frame drew at least one still-missing artwork key.
    has_unloaded_art: bool = false,
    /// True once the first compressed upload in this GL context passed `glGetError()`.
    compressed_gl_verified: bool = false,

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
        self.has_unloaded_art = false;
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
        var incoming_vram = up_w * up_h * 4;
        if (use_mipmaps) {
            var w = up_w;
            var h = up_h;
            while (w > 1 or h > 1) {
                w = @max(1, w / 2);
                h = @max(1, h / 2);
                incoming_vram += w * h * 4;
            }
        }

        if (incoming_vram > MAX_VRAM_BYTES) return error.TextureBudgetExceeded;

        // Protect the destination entry while evicting and credit its existing storage.
        const existing = self.entries.getPtr(key);
        const extra_vram = incoming_vram -| if (existing) |e| e.vram_bytes else 0;
        const extra_slot: usize = if (existing != null and existing.?.tex_id != 0) 0 else 1;
        if (!self.evictForBudget(key, extra_slot, extra_vram)) return error.TextureBudgetExceeded;

        var owned_key: ?[]u8 = null;
        if (existing == null) {
            owned_key = try self.allocator.dupe(u8, key);
            errdefer self.allocator.free(owned_key.?);
            try self.entries.ensureUnusedCapacity(1);
        }

        errdefer if (owned_key) |k| self.allocator.free(k);
        var tid: gl.GLuint = if (existing) |e| e.tex_id else 0;
        if (tid == 0) gl.glGenTextures(1, &tid);
        if (tid == 0) {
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
                .last_used_frame = self.frame_counter - 1,
                .is_uploaded = true,
            });
            break :blk self.entries.getPtr(owned_key.?).?;
        };
        self.total_vram_bytes = self.total_vram_bytes -| entry.vram_bytes + incoming_vram;
        self.texture_count += extra_slot;
        entry.tex_id = tid;
        entry.width = @intCast(up_w);
        entry.height = @intCast(up_h);
        entry.vram_bytes = incoming_vram;
        entry.is_uploaded = true;
        entry.revision = rev;
        entry.request_frame = 0;
        if (logo) |l| {
            entry.invert_luma = l.invert;
            entry.luma_lo = l.luma_lo;
            entry.luma_hi = l.luma_hi;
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
        const expected = etc2ByteCount(width, height, levels) orelse return error.InvalidTextureSize;
        if (data.len != expected) return error.TextureDataSizeMismatch;

        const incoming_vram = expected;
        if (incoming_vram > MAX_VRAM_BYTES) return error.TextureBudgetExceeded;

        const existing = self.entries.getPtr(key);
        const extra_vram = incoming_vram -| if (existing) |e| e.vram_bytes else 0;
        const extra_slot: usize = if (existing != null and existing.?.tex_id != 0) 0 else 1;
        if (!self.evictForBudget(key, extra_slot, extra_vram)) return error.TextureBudgetExceeded;

        var owned_key: ?[]u8 = null;
        if (existing == null) {
            owned_key = try self.allocator.dupe(u8, key);
            errdefer self.allocator.free(owned_key.?);
            try self.entries.ensureUnusedCapacity(1);
        }

        errdefer if (owned_key) |k| self.allocator.free(k);
        // Immutable glTexStorage2D cannot be called twice on one texture ID, so always allocate
        // a fresh texture object and delete any prior ID for this key once the upload succeeds.
        var tid: gl.GLuint = 0;
        gl.glGenTextures(1, &tid);
        if (tid == 0) return error.GlTextureCreateFailed;

        // Clear any pre-existing error once before the first compressed upload in
        // this context so a driver rejection surfaces cleanly and falls back to RGBA.
        if (!self.compressed_gl_verified) {
            while (gl.glGetError() != gl.GL_NO_ERROR) {}
        }
        uploadCompressedLevels(tid, @intCast(width), @intCast(height), @intCast(gl_format), @intCast(levels), data);
        if (!self.compressed_gl_verified) {
            if (gl.glGetError() != gl.GL_NO_ERROR) {
                gl.glDeleteTextures(1, &tid);
                return error.GlCompressedUploadFailed;
            }
            self.compressed_gl_verified = true;
        }
        if (existing) |e| {
            if (e.tex_id != 0) gl.glDeleteTextures(1, &e.tex_id);
        }

        const rev = self.nextRevision();
        const entry: *CachedTexture = if (existing) |e| e else blk: {
            self.entries.putAssumeCapacity(owned_key.?, .{
                .key = owned_key.?,
                .tex_id = tid,
                .width = 0,
                .height = 0,
                .vram_bytes = 0,
                .last_used_frame = self.frame_counter - 1,
                .is_uploaded = true,
            });
            break :blk self.entries.getPtr(owned_key.?).?;
        };
        self.total_vram_bytes = self.total_vram_bytes -| entry.vram_bytes + incoming_vram;
        self.texture_count += extra_slot;
        entry.tex_id = tid;
        entry.width = width;
        entry.height = height;
        entry.vram_bytes = incoming_vram;
        entry.is_uploaded = true;
        entry.revision = rev;
        entry.request_frame = 0;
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
        self.has_unloaded_art = true;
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
        if (self.entries.count() - self.texture_count >= MAX_MISSING_LOGOS) {
            var oldest: ?*const CachedTexture = null;
            var entries = self.entries.valueIterator();
            while (entries.next()) |entry| {
                if (entry.tex_id == 0 and (oldest == null or entry.last_used_frame < oldest.?.last_used_frame)) oldest = entry;
            }
            if (oldest) |entry| {
                const stale_key = entry.key;
                _ = self.entries.remove(stale_key);
                self.allocator.free(stale_key);
            }
        }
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

        const existing = self.entries.getPtr(cache_key);
        if (existing) |entry| {
            entry.last_used_frame = self.frame_counter;
            if (entry.tex_id != 0) {
                if (key.len > 0) self.maybeRetry(entry);
                return .{ .tex_id = entry.tex_id, .revision = entry.revision, .is_uploaded = entry.is_uploaded };
            }
        }

        // Keep fallback synthesis tiny (24x14 / 16x24) so uncached tiles never stall the GL thread.
        const w: usize = if (is_landscape) 24 else 16;
        const h: usize = if (is_landscape) 14 else 24;
        var pixels_buf: [24 * 24 * 4]u8 = undefined;
        const pixels = pixels_buf[0 .. w * h * 4];
        generateFastCinemaGradient(pixels, w, h, seed, focus_rgb, ambient_rgb);

        const bytes = pixels.len;
        if (!self.evictForBudget(cache_key, 1, bytes)) return .{ .tex_id = 0, .revision = 0 };
        const owned_key = if (existing == null) self.allocator.dupe(u8, cache_key) catch return .{ .tex_id = 0, .revision = 0 } else null;
        if (owned_key) |k| self.entries.ensureUnusedCapacity(1) catch {
            self.allocator.free(k);
            return .{ .tex_id = 0, .revision = 0 };
        };
        var tid: gl.GLuint = 0;
        gl.glGenTextures(1, &tid);
        if (tid == 0) {
            if (owned_key) |k| self.allocator.free(k);
            return .{ .tex_id = 0, .revision = 0 };
        }
        uploadSubImage(tid, pixels.ptr, w, 0, 0, w, h, false);
        const rev = self.nextRevision();
        const entry = existing orelse self.entries.getOrPutAssumeCapacity(owned_key.?).value_ptr;
        entry.* = .{
            .key = if (existing) |old| old.key else owned_key.?,
            .tex_id = tid,
            .width = @intCast(w),
            .height = @intCast(h),
            .vram_bytes = bytes,
            .last_used_frame = self.frame_counter,
            .is_uploaded = false,
            .revision = rev,
            .request_frame = if (existing) |old| old.request_frame else 0,
        };
        self.texture_count += 1;
        self.total_vram_bytes += bytes;
        if (key.len > 0) self.maybeRetry(entry);
        return .{ .tex_id = tid, .revision = rev };
    }

    /// Evicts oldest offscreen textures until both slot count (`MAX_TEXTURES`) and VRAM (`MAX_VRAM_BYTES`)
    /// have headroom. Under VRAM pressure, evicts offscreen 1280x720 backdrops first so posters stay hot.
    fn evictForBudget(self: *TextureCache, keep: []const u8, add_slots: usize, add_bytes: usize) bool {
        if (add_bytes > MAX_VRAM_BYTES) return false;
        while (self.texture_count + add_slots > MAX_TEXTURES or self.total_vram_bytes + add_bytes > MAX_VRAM_BYTES) {
            const vram_pressure = self.total_vram_bytes + add_bytes > MAX_VRAM_BYTES;
            var best_key: ?[]const u8 = null;
            var best_is_heavy = false;
            var oldest_frame: u64 = std.math.maxInt(u64);
            var it = self.entries.iterator();
            while (it.next()) |kv| {
                // Never evict something drawn this frame (keeps a stationary wall resident).
                if (kv.value_ptr.tex_id == 0 or kv.value_ptr.last_used_frame >= self.frame_counter or
                    std.mem.eql(u8, kv.key_ptr.*, keep)) continue;
                const heavy = vram_pressure and (isBackdropKey(kv.key_ptr.*) or kv.value_ptr.vram_bytes >= 2 * 1024 * 1024);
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
            const victim = best_key orelse return false;
            if (self.entries.fetchRemove(victim)) |removed| {
                self.total_vram_bytes -|= removed.value.vram_bytes;
                gl.glDeleteTextures(1, &removed.value.tex_id);
                self.texture_count -= 1;
                _ = self.nextRevision();
                self.allocator.free(removed.value.key);
            } else unreachable;
        }
        return true;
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
    gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_BASE_LEVEL, 0);
    if (mipmaps) {
        const max_level: gl.GLint = @intCast(maxMipLevels(w, h) -| 1);
        gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MAX_LEVEL, max_level);
        gl.glGenerateMipmap(gl.GL_TEXTURE_2D);
        gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MIN_FILTER, gl.GL_LINEAR_MIPMAP_LINEAR);
    } else {
        gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MAX_LEVEL, 0);
        gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MIN_FILTER, gl.GL_LINEAR);
    }
    gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MAG_FILTER, gl.GL_LINEAR);
    gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_WRAP_S, gl.GL_CLAMP_TO_EDGE);
    gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_WRAP_T, gl.GL_CLAMP_TO_EDGE);
}

fn uploadCompressedLevels(
    tid: gl.GLuint,
    width: usize,
    height: usize,
    gl_format: gl.GLenum,
    levels: usize,
    data: []const u8,
) void {
    gl.glBindTexture(gl.GL_TEXTURE_2D, tid);
    gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_BASE_LEVEL, 0);
    gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MAX_LEVEL, @intCast(levels - 1));
    gl.glTexParameteri(
        gl.GL_TEXTURE_2D,
        gl.GL_TEXTURE_MIN_FILTER,
        if (levels > 1) gl.GL_LINEAR_MIPMAP_LINEAR else gl.GL_LINEAR,
    );
    gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MAG_FILTER, gl.GL_LINEAR);
    gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_WRAP_S, gl.GL_CLAMP_TO_EDGE);
    gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_WRAP_T, gl.GL_CLAMP_TO_EDGE);
    gl.glTexStorage2D(
        gl.GL_TEXTURE_2D,
        @intCast(levels),
        gl_format,
        @intCast(width),
        @intCast(height),
    );
    var w = width;
    var h = height;
    var offset: usize = 0;
    for (0..levels) |level| {
        const level_bytes = etc2LevelBytes(w, h) orelse unreachable;
        gl.glCompressedTexSubImage2D(
            gl.GL_TEXTURE_2D,
            @intCast(level),
            0,
            0,
            @intCast(w),
            @intCast(h),
            gl_format,
            @intCast(level_bytes),
            data.ptr + offset,
        );
        offset += level_bytes;
        w = @max(1, w / 2);
        h = @max(1, h / 2);
    }
}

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

test "etc2ByteCount matches VET2 container sizes and rejects invalid bounds" {
    try std.testing.expectEqual(@as(?usize, 90_912), etc2ByteCount(300, 450, 9));
    try std.testing.expectEqual(@as(?usize, 153_960), etc2ByteCount(640, 360, 10));
    try std.testing.expectEqual(@as(?usize, 460_800), etc2ByteCount(1280, 720, 1));
    try std.testing.expectEqual(@as(?usize, null), etc2ByteCount(0, 450, 1));
    try std.testing.expectEqual(@as(?usize, null), etc2ByteCount(300, 450, 0));
    try std.testing.expectEqual(@as(?usize, null), etc2ByteCount(300, 450, 10));
    try std.testing.expectEqual(@as(?usize, null), etc2ByteCount(MAX_TEXTURE_EDGE + 1, 64, 1));
}
