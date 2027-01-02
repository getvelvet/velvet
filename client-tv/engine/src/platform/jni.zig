const std = @import("std");
const engine = @import("engine.zig");
const core_state = @import("../core/state.zig");

// NDK `jni.h` translated for the exact Android target by `b.addTranslateC` (build.zig).
const jni = @import("c_jni");

fn withJString(env: [*c]jni.JNIEnv, jstr: jni.jstring, ctx: anytype, comptime func: anytype) void {
    if (env == null or jstr == null) return;
    const fns = env.*.*;
    const get_fn = fns.GetStringUTFChars orelse return;
    const rel_fn = fns.ReleaseStringUTFChars orelse return;
    const chars = get_fn(env, jstr, null) orelse return;
    defer rel_fn(env, jstr, chars);
    const raw = std.mem.span(chars);
    // Modified UTF-8 (CESU-8 surrogate pairs for emoji, C0 80 for NUL) -> standard UTF-8.
    const fixed = core_state.modifiedUtf8ToUtf8(std.heap.c_allocator, raw) catch null;
    defer if (fixed) |f| std.heap.c_allocator.free(f);
    func(ctx, if (fixed) |f| f else raw);
}

/// Same conversion for small fixed strings (playback title/badge, texture keys).
fn utf8Fixed(raw: []const u8, buf: []u8) []const u8 {
    const fixed = (core_state.modifiedUtf8ToUtf8(std.heap.c_allocator, raw) catch return raw) orelse return raw;
    defer std.heap.c_allocator.free(fixed);
    const n = core_state.utf8Floor(fixed, buf.len);
    @memcpy(buf[0..n], fixed[0..n]);
    return buf[0..n];
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetShaderCacheDir(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    dir: jni.jstring,
) callconv(.c) void {
    if (env == null or dir == null) return;
    withJString(env, dir, {}, struct {
        fn call(_: void, s: []const u8) void {
            const z = std.heap.c_allocator.dupeSentinel(u8, s, 0) catch return;
            defer std.heap.c_allocator.free(z);
            engine.velvet_set_shader_cache_dir(z.ptr);
        }
    }.call);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeInit(
    _: [*c]jni.JNIEnv,
    _: jni.jobject,
    width: jni.jint,
    height: jni.jint,
) callconv(.c) jni.jint {
    return engine.velvet_init(width, height);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeResize(
    _: [*c]jni.JNIEnv,
    _: jni.jobject,
    width: jni.jint,
    height: jni.jint,
) callconv(.c) void {
    engine.velvet_resize(width, height);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeFrame(
    _: [*c]jni.JNIEnv,
    _: jni.jobject,
    dt_seconds: jni.jfloat,
) callconv(.c) void {
    engine.velvet_frame(dt_seconds);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeOnDpad(
    _: [*c]jni.JNIEnv,
    _: jni.jobject,
    action_code: jni.jint,
) callconv(.c) void {
    engine.velvet_on_dpad(action_code);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeOnDpadEx(
    _: [*c]jni.JNIEnv,
    _: jni.jobject,
    action_code: jni.jint,
    is_repeat: jni.jboolean,
) callconv(.c) void {
    engine.velvet_on_dpad_ex(action_code, is_repeat != 0);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeOnSeekInput(
    _: [*c]jni.JNIEnv,
    _: jni.jobject,
    direction: jni.jint,
    is_repeat: jni.jboolean,
) callconv(.c) void {
    engine.velvet_on_seek_input(direction, is_repeat != 0);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeRemoteSkipSegment(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    playback_id: jni.jstring,
    offer_id: jni.jstring,
) callconv(.c) jni.jint {
    if (env == null or playback_id == null or offer_id == null) return 0;
    const fns = env.*.*;
    const get_fn = fns.GetStringUTFChars orelse return 0;
    const rel_fn = fns.ReleaseStringUTFChars orelse return 0;
    const pid_ptr = get_fn(env, playback_id, null) orelse return 0;
    defer rel_fn(env, playback_id, pid_ptr);
    const oid_ptr = get_fn(env, offer_id, null) orelse return 0;
    defer rel_fn(env, offer_id, oid_ptr);
    const pid = std.mem.span(pid_ptr);
    const oid = std.mem.span(oid_ptr);
    return engine.velvet_remote_skip_segment(pid.ptr, pid.len, oid.ptr, oid.len);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetHomeJson(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    json: jni.jstring,
    cached: jni.jboolean,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    const Ctx = struct { e: *engine.VelvetEngine, cached: bool };
    withJString(env, json, Ctx{ .e = eng, .cached = cached != 0 }, struct {
        fn call(ctx: Ctx, s: []const u8) void {
            ctx.e.setHomeJsonWithOrigin(s, ctx.cached);
        }
    }.call);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetStreamsJson(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    json: jni.jstring,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    withJString(env, json, eng, struct {
        fn call(e: *engine.VelvetEngine, s: []const u8) void {
            e.setStreamsJson(s);
        }
    }.call);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetFeedJson(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    json: jni.jstring,
    append: jni.jboolean,
    gen: jni.jint,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    const Ctx = struct { e: *engine.VelvetEngine, append: bool, gen: u32 };
    withJString(env, json, Ctx{ .e = eng, .append = append != 0, .gen = @bitCast(gen) }, struct {
        fn call(ctx: Ctx, s: []const u8) void {
            ctx.e.answerFeed(s, ctx.append, ctx.gen);
        }
    }.call);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetDiscoveryJson(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    json: jni.jstring,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    withJString(env, json, eng, struct {
        fn call(e: *engine.VelvetEngine, s: []const u8) void {
            e.setDiscoveryJson(s);
        }
    }.call);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetLibraryFacetsJson(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    json: jni.jstring,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    withJString(env, json, eng, struct {
        fn call(e: *engine.VelvetEngine, s: []const u8) void {
            e.setLibraryFacetsJson(s);
        }
    }.call);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetCollectionJson(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    json: jni.jstring,
    gen: jni.jint,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    const Ctx = struct { e: *engine.VelvetEngine, gen: u32 };
    withJString(env, json, Ctx{ .e = eng, .gen = @bitCast(gen) }, struct {
        fn call(ctx: Ctx, s: []const u8) void {
            ctx.e.setCollectionJson(s, ctx.gen);
        }
    }.call);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetExtrasJson(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    json: jni.jstring,
    gen: jni.jint,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    const Ctx = struct { e: *engine.VelvetEngine, gen: u32 };
    withJString(env, json, Ctx{ .e = eng, .gen = @bitCast(gen) }, struct {
        fn call(ctx: Ctx, s: []const u8) void {
            ctx.e.setExtrasJson(s, ctx.gen);
        }
    }.call);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetSeriesJson(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    json: jni.jstring,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    withJString(env, json, eng, struct {
        fn call(e: *engine.VelvetEngine, s: []const u8) void {
            e.setSeriesJson(s);
        }
    }.call);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetPairingJson(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    json: jni.jstring,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    withJString(env, json, eng, struct {
        fn call(e: *engine.VelvetEngine, s: []const u8) void {
            e.setPairingJson(s);
        }
    }.call);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetResumePromptJson(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    json: jni.jstring,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    withJString(env, json, eng, struct {
        fn call(e: *engine.VelvetEngine, s: []const u8) void {
            e.setResumePromptJson(s);
        }
    }.call);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetPlaybackQueueJson(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    json: jni.jstring,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    withJString(env, json, eng, struct {
        fn call(e: *engine.VelvetEngine, s: []const u8) void {
            e.setPlaybackQueueJson(s);
        }
    }.call);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetPlaybackState(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    playing: jni.jboolean,
    paused: jni.jboolean,
    pos_secs: jni.jfloat,
    dur_secs: jni.jfloat,
    title: jni.jstring,
    badge: jni.jstring,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    if (env == null) return;
    const fns = env.*.*;
    const get_fn = fns.GetStringUTFChars orelse return;
    const rel_fn = fns.ReleaseStringUTFChars orelse return;

    const t_ptr = if (title != null) get_fn(env, title, null) else null;
    defer if (title != null and t_ptr != null) rel_fn(env, title, t_ptr);

    const b_ptr = if (badge != null) get_fn(env, badge, null) else null;
    defer if (badge != null and b_ptr != null) rel_fn(env, badge, b_ptr);

    var t_buf: [512]u8 = undefined;
    var b_buf: [512]u8 = undefined;
    const t_slice = if (t_ptr != null) utf8Fixed(std.mem.span(t_ptr), &t_buf) else "";
    const b_slice = if (b_ptr != null) utf8Fixed(std.mem.span(b_ptr), &b_buf) else "";
    eng.setPlaybackState(playing != 0, paused != 0, pos_secs, dur_secs, t_slice, b_slice);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetSubtitleSettings(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    style: jni.jstring,
    size: jni.jstring,
    stream_styling: jni.jstring,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    if (env == null) return;
    const fns = env.*.*;
    const get_fn = fns.GetStringUTFChars orelse return;
    const rel_fn = fns.ReleaseStringUTFChars orelse return;

    const st_ptr = if (style != null) get_fn(env, style, null) else null;
    defer if (style != null and st_ptr != null) rel_fn(env, style, st_ptr);

    const sz_ptr = if (size != null) get_fn(env, size, null) else null;
    defer if (size != null and sz_ptr != null) rel_fn(env, size, sz_ptr);

    const ss_ptr = if (stream_styling != null) get_fn(env, stream_styling, null) else null;
    defer if (stream_styling != null and ss_ptr != null) rel_fn(env, stream_styling, ss_ptr);

    eng.setSubtitleSettings(
        if (st_ptr != null) std.mem.span(st_ptr) else "",
        if (sz_ptr != null) std.mem.span(sz_ptr) else "",
        if (ss_ptr != null) std.mem.span(ss_ptr) else "",
    );
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetNavSound(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    sound: jni.jstring,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    withJString(env, sound, eng, struct {
        fn call(e: *engine.VelvetEngine, s: []const u8) void {
            e.setNavSound(s);
        }
    }.call);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetSettingsJson(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    json: jni.jstring,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    withJString(env, json, eng, struct {
        fn call(e: *engine.VelvetEngine, s: []const u8) void {
            e.setSettingsJson(s);
        }
    }.call);
}

/// `GET /api/v1/system/update` body, verbatim (empty string clears the About notice).
pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetBrainUpdateJson(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    json: jni.jstring,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    withJString(env, json, eng, struct {
        fn call(e: *engine.VelvetEngine, s: []const u8) void {
            e.setBrainUpdateJson(s);
        }
    }.call);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetServiceStatusJson(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    json: jni.jstring,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    withJString(env, json, eng, struct {
        fn call(e: *engine.VelvetEngine, s: []const u8) void {
            e.setServiceStatusJson(s);
        }
    }.call);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetPlaybackTracksJson(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    json: jni.jstring,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    withJString(env, json, eng, struct {
        fn call(e: *engine.VelvetEngine, s: []const u8) void {
            e.setPlaybackTracksJson(s);
        }
    }.call);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetVideoGeometryJson(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    json: jni.jstring,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    withJString(env, json, eng, struct {
        fn call(e: *engine.VelvetEngine, s: []const u8) void {
            e.setVideoGeometryJson(s);
        }
    }.call);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetPlaybackInfoJson(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    json: jni.jstring,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    withJString(env, json, eng, struct {
        fn call(e: *engine.VelvetEngine, s: []const u8) void {
            e.setPlaybackInfoJson(s);
        }
    }.call);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetHistoryActionJson(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    json: jni.jstring,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    withJString(env, json, eng, struct {
        fn call(e: *engine.VelvetEngine, s: []const u8) void {
            e.setHistoryActionJson(s);
        }
    }.call);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetConnectionsJson(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    json: jni.jstring,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    withJString(env, json, eng, struct {
        fn call(e: *engine.VelvetEngine, s: []const u8) void {
            e.setConnectionsJson(s);
        }
    }.call);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeSetConnectionWallJson(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    json: jni.jstring,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    withJString(env, json, eng, struct {
        fn call(e: *engine.VelvetEngine, s: []const u8) void {
            e.setConnectionWallJson(s);
        }
    }.call);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativePollNavSound(
    _: [*c]jni.JNIEnv,
    _: jni.jobject,
) callconv(.c) jni.jint {
    const eng = engine.getGlobal() orelse return 0;
    return eng.pollNavSound();
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativePollCommand(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
) callconv(.c) jni.jstring {
    if (env == null) return null;
    const eng = engine.getGlobal() orelse return null;
    const cmd = eng.pollCommand() orelse return null;
    defer {
        std.crypto.secureZero(u8, cmd);
        eng.allocator.free(cmd);
    }

    // Commands are pure-ASCII JSON (non-ASCII escaped at enqueue), always valid Modified UTF-8.
    const new_str = env.*.*.NewStringUTF orelse return null;
    return new_str(env, cmd.ptr);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeUploadTextureRgba(
    env: [*c]jni.JNIEnv,
    _: jni.jobject,
    key: jni.jstring,
    width: jni.jint,
    height: jni.jint,
    rgba: jni.jbyteArray,
) callconv(.c) void {
    const eng = engine.getGlobal() orelse return;
    if (env == null or key == null or rgba == null) return;
    const fns = env.*.*;
    const get_str = fns.GetStringUTFChars orelse return;
    const rel_str = fns.ReleaseStringUTFChars orelse return;
    const get_len = fns.GetArrayLength orelse return;
    const get_bytes = fns.GetByteArrayElements orelse return;
    const rel_bytes = fns.ReleaseByteArrayElements orelse return;

    const k_ptr = get_str(env, key, null) orelse return;
    defer rel_str(env, key, k_ptr);

    const arr_len = get_len(env, rgba);
    if (arr_len <= 0) return;

    const bytes_ptr = get_bytes(env, rgba, null) orelse return;
    defer rel_bytes(env, rgba, bytes_ptr, jni.JNI_ABORT);

    const raw_u8: [*]const u8 = @ptrCast(bytes_ptr);
    eng.uploadTextureRgba(std.mem.span(k_ptr), width, height, raw_u8[0..@intCast(arr_len)]);
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeDestroy(
    _: [*c]jni.JNIEnv,
    _: jni.jobject,
) callconv(.c) void {
    engine.velvet_destroy();
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativePreloadAtlas(
    _: [*c]jni.JNIEnv,
    _: jni.jclass,
) callconv(.c) void {
    @import("../render/text.zig").preloadAtlas() catch |err| {
        std.log.warn("Velvet atlas preload failed: {}", .{err});
    };
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeFrameStatus(
    _: [*c]jni.JNIEnv,
    _: jni.jclass,
) callconv(.c) jni.jint {
    const eng = engine.getGlobal() orelse return 0;
    return eng.frame_status;
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeUploadTextureDirect(
    env: [*c]jni.JNIEnv,
    _: jni.jclass,
    key: jni.jstring,
    buffer: jni.jobject,
    width: jni.jint,
    height: jni.jint,
    _: jni.jint, // Allocation and sampler defaults are inferred from the artwork key.
) callconv(.c) jni.jboolean {
    const eng = engine.getGlobal() orelse return jni.JNI_FALSE;
    if (env == null or key == null or buffer == null) return jni.JNI_FALSE;
    const expected = @import("../render/textures.zig").rgbaByteCount(width, height) orelse return jni.JNI_FALSE;
    const fns = env.*.*;
    const capacity = fns.GetDirectBufferCapacity orelse return jni.JNI_FALSE;
    const address = fns.GetDirectBufferAddress orelse return jni.JNI_FALSE;
    if (capacity(env, buffer) < @as(jni.jlong, @intCast(expected))) return jni.JNI_FALSE;
    const bytes: [*]const u8 = @ptrCast(address(env, buffer) orelse return jni.JNI_FALSE);
    const get_key = fns.GetStringUTFChars orelse return jni.JNI_FALSE;
    const release_key = fns.ReleaseStringUTFChars orelse return jni.JNI_FALSE;
    const chars = get_key(env, key, null) orelse return jni.JNI_FALSE;
    defer release_key(env, key, chars);
    return @intFromBool(eng.tryUploadTextureRgba(std.mem.span(chars), width, height, bytes[0..expected]));
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeCompressedArtFormats(
    _: [*c]jni.JNIEnv,
    _: jni.jclass,
) callconv(.c) jni.jint {
    const eng = engine.getGlobal() orelse return 0;
    return eng.compressedArtFormats();
}

pub export fn Java_tv_getvelvet_VelvetNativeBridge_nativeUploadTextureCompressed(
    env: [*c]jni.JNIEnv,
    _: jni.jclass,
    key: jni.jstring,
    data: jni.jobject,
    byte_count: jni.jint,
    width: jni.jint,
    height: jni.jint,
    gl_format: jni.jint,
    levels: jni.jint,
) callconv(.c) jni.jint {
    const eng = engine.getGlobal() orelse return 2;
    if (env == null or key == null or data == null or byte_count <= 0) return 2;
    const expected = @import("../render/textures.zig").etc2ByteCount(width, height, levels) orelse return 2;
    if (@as(usize, @intCast(byte_count)) != expected) return 2;
    const fns = env.*.*;
    const capacity = fns.GetDirectBufferCapacity orelse return 2;
    const address = fns.GetDirectBufferAddress orelse return 2;
    if (capacity(env, data) < @as(jni.jlong, @intCast(expected))) return 2;
    const bytes: [*]const u8 = @ptrCast(address(env, data) orelse return 2);
    const get_key = fns.GetStringUTFChars orelse return 2;
    const release_key = fns.ReleaseStringUTFChars orelse return 2;
    const chars = get_key(env, key, null) orelse return 2;
    defer release_key(env, key, chars);
    return eng.tryUploadTextureCompressed(
        std.mem.span(chars),
        width,
        height,
        gl_format,
        levels,
        bytes[0..expected],
    );
}
