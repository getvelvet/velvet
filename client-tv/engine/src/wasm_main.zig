//! Freestanding `wasm32` entrypoint for Velvet TV Core (Path A2: LG webOS & Tizen).
//! Exports only `u32`/`i32`/`f32` functions (zero `i64` across the JS boundary).

const std = @import("std");
const abi = @import("web/abi.zig");

extern "env" fn velvet_host_panic(ptr: [*]const u8, len: usize) noreturn;

/// Every panic (including formatted safety-check messages) lowers to the host's `velvet_host_panic`
/// import, which throws on the JS side. `FullPanic` is the Zig 0.14+ panic namespace shape that
/// stays valid on 0.15+, where the legacy `pub fn panic(msg, trace, ret_addr)` form is removed.
pub const panic = std.debug.FullPanic(wasmPanic);

fn wasmPanic(msg: []const u8, _: ?usize) noreturn {
    @branchHint(.cold);
    velvet_host_panic(msg.ptr, msg.len);
}

var global_core: ?*abi.WasmCore = null;

pub export fn velvet_abi_version() u32 {
    return abi.ABI_VERSION;
}

pub export fn velvet_init(_: u32, _: u32, flags: u32) i32 {
    if (global_core) |old| {
        old.deinit();
        global_core = null;
    }
    global_core = abi.WasmCore.init(std.heap.wasm_allocator, flags) catch return -1;
    return 0;
}

pub export fn velvet_input_buffer(cap: u32) u32 {
    const c = global_core orelse return 0;
    const ptr = c.ensureInputBuffer(cap) orelse return 0;
    return @intFromPtr(ptr);
}

pub export fn velvet_feed(kind_code: u32, len: u32, arg: u32) i32 {
    const c = global_core orelse return -1;
    const kind = abi.FeedKind.fromCode(kind_code) orelse return -1;
    return c.feed(kind, len, arg);
}

pub export fn velvet_feed_failed(kind_code: u32, arg: u32) void {
    const c = global_core orelse return;
    const kind = abi.FeedKind.fromCode(kind_code) orelse return;
    c.feedFailed(kind, arg);
}

pub export fn velvet_playback_clock(flags: u32, pos: f32, dur: f32) void {
    const c = global_core orelse return;
    c.setPlaybackClock(flags, pos, dur);
}

pub export fn velvet_dpad(code: i32, repeat: u32) void {
    const c = global_core orelse return;
    c.onDpad(code, repeat != 0);
}

pub export fn velvet_seek_input(dir: i32, repeat: u32) void {
    const c = global_core orelse return;
    c.onSeekInput(dir, repeat != 0);
}

pub export fn velvet_pointer(kind_code: u32, zone_code: u32, index: u32) u32 {
    const c = global_core orelse return 0;
    return c.onPointer(kind_code, zone_code, index);
}

pub export fn velvet_tick(dt: f32) u32 {
    const c = global_core orelse return 0;
    return c.tick(dt);
}

pub export fn velvet_frame_block() u32 {
    const c = global_core orelse return 0;
    return @intFromPtr(&c.frame);
}

pub export fn velvet_snapshot(region_mask: u32) u32 {
    const c = global_core orelse return 0;
    return @intFromPtr(c.snapshot(region_mask));
}

pub export fn velvet_drain_commands() u32 {
    const c = global_core orelse return 0;
    return @intFromPtr(c.drainCommands());
}

pub export fn velvet_poll_nav_sound() i32 {
    const c = global_core orelse return 0;
    return c.pollNavSound();
}
