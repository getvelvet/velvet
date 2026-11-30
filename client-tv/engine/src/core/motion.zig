const std = @import("std");
const types = @import("types.zig");

/// Critically-damped spring tuned for 10-foot TV D-pad focus:
/// stiffness = 260, damping = 28 -> ~180ms crisp tactile settle, fully interruptible.
pub const Spring = struct {
    value: f32 = 1.0,
    target: f32 = 1.0,
    velocity: f32 = 0.0,
    stiffness: f32 = 260.0,
    damping: f32 = 28.0,

    pub fn init(initial: f32) Spring {
        return .{ .value = initial, .target = initial, .velocity = 0.0 };
    }

    pub fn snap(self: *Spring, v: f32) void {
        self.value = v;
        self.target = v;
        self.velocity = 0.0;
    }

    pub fn setTarget(self: *Spring, new_target: f32, reduced_motion: bool) void {
        self.target = new_target;
        if (reduced_motion) {
            self.value = new_target;
            self.velocity = 0.0;
        }
    }

    /// Semi-implicit Euler sub-stepped to <= 1/120s for rock-solid stability at any frame rate.
    pub fn step(self: *Spring, dt: f32, reduced_motion: bool) void {
        if (self.value == self.target and self.velocity == 0.0) return;
        if (reduced_motion) {
            self.value = self.target;
            self.velocity = 0.0;
            return;
        }
        const clamped_dt = std.math.clamp(dt, 0.0, 0.1);
        if (clamped_dt <= 0.0) return;

        var rem = clamped_dt;
        while (rem > 0.0) {
            const h = @min(rem, 1.0 / 120.0);
            const force = (self.target - self.value) * self.stiffness - self.velocity * self.damping;
            self.velocity += force * h;
            self.value += self.velocity * h;
            rem -= h;
        }

        if (@abs(self.target - self.value) < 0.0005 and @abs(self.velocity) < 0.001) {
            self.value = self.target;
            self.velocity = 0.0;
        }
    }

    pub fn isSettled(self: *const Spring) bool {
        return self.value == self.target and self.velocity == 0.0;
    }
};

/// Exponential ease-out scalar interpolation (frame-rate independent).
pub const SmoothFloat = struct {
    value: f32 = 0.0,
    target: f32 = 0.0,
    duration_secs: f32 = 0.22,

    pub fn init(initial: f32, duration_secs: f32) SmoothFloat {
        return .{ .value = initial, .target = initial, .duration_secs = duration_secs };
    }

    pub fn snap(self: *SmoothFloat, v: f32) void {
        self.value = v;
        self.target = v;
    }

    pub fn setTarget(self: *SmoothFloat, next: f32, reduced_motion: bool) void {
        self.target = next;
        if (reduced_motion) self.value = next;
    }

    pub fn step(self: *SmoothFloat, dt: f32, reduced_motion: bool) void {
        if (reduced_motion) {
            // 80ms fast opacity/value crossfade in reduced motion when duration is > 0.08
            const fast_dur: f32 = @min(self.duration_secs, 0.08);
            self.stepWithDuration(dt, fast_dur);
            return;
        }
        self.stepWithDuration(dt, self.duration_secs);
    }

    pub fn isSettled(self: *const SmoothFloat) bool {
        return self.value == self.target;
    }

    fn stepWithDuration(self: *SmoothFloat, dt: f32, dur: f32) void {
        if (self.isSettled()) return;
        const clamped_dt = std.math.clamp(dt, 0.0, 0.1);
        if (dur <= 0.001 or clamped_dt <= 0.0) {
            self.value = self.target;
            return;
        }
        // Exponential decay reaching ~98% in `dur` seconds: k = 4 / dur
        const alpha = 1.0 - @exp(-4.0 * clamped_dt / dur);
        self.value += (self.target - self.value) * alpha;
        if (@abs(self.target - self.value) < 0.0008) {
            self.value = self.target;
        }
    }
};

/// Smooth 280ms RGB crossfade for AdaptivePalette (80ms in reduced motion).
pub const SmoothRgb = struct {
    current: types.Rgb,
    target: types.Rgb,
    duration_secs: f32 = 0.28,
    settle_distance: f32 = 0.0,

    pub fn init(rgb: [3]u8, duration_secs: f32) SmoothRgb {
        const c = types.Rgb.fromU8(rgb);
        return .{ .current = c, .target = c, .duration_secs = duration_secs };
    }

    pub fn setTarget(self: *SmoothRgb, rgb: [3]u8) void {
        const target = types.Rgb.fromU8(rgb);
        if (distance(self.target, target) == 0.0) return;
        self.target = target;
        // A relative threshold keeps small palette changes from snapping earlier in the ease.
        self.settle_distance = @max(distance(self.current, target) * 0.0005, 8.0 * std.math.floatEps(f32));
    }

    pub fn snap(self: *SmoothRgb, rgb: [3]u8) void {
        const c = types.Rgb.fromU8(rgb);
        self.current = c;
        self.target = c;
    }

    pub fn isSettled(self: *const SmoothRgb) bool {
        return distance(self.current, self.target) == 0.0;
    }

    pub fn step(self: *SmoothRgb, dt: f32, reduced_motion: bool) void {
        if (self.isSettled()) return;
        const clamped_dt = std.math.clamp(dt, 0.0, 0.1);
        if (clamped_dt <= 0.0) return;
        const dur: f32 = if (reduced_motion) 0.08 else self.duration_secs;
        const alpha = 1.0 - @exp(-4.2 * clamped_dt / @max(dur, 0.01));
        self.current = types.Rgb.lerp(self.current, self.target, alpha);
        if (distance(self.current, self.target) <= self.settle_distance) self.current = self.target;
    }

    fn distance(a: types.Rgb, b: types.Rgb) f32 {
        return @max(@abs(a.r - b.r), @abs(a.g - b.g), @abs(a.b - b.b));
    }
};

/// Holds the animated AdaptivePalette crossfade state.
pub const AnimatedPalette = struct {
    focus: SmoothRgb,
    ambient: SmoothRgb,

    pub fn init(p: types.AdaptivePalette) AnimatedPalette {
        return .{
            .focus = SmoothRgb.init(p.focus_rgb, 0.28),
            .ambient = SmoothRgb.init(p.ambient_rgb, 0.28),
        };
    }

    pub fn setTarget(self: *AnimatedPalette, p: types.AdaptivePalette) void {
        self.focus.setTarget(p.focus_rgb);
        self.ambient.setTarget(p.ambient_rgb);
    }

    pub fn snap(self: *AnimatedPalette, p: types.AdaptivePalette) void {
        self.focus.snap(p.focus_rgb);
        self.ambient.snap(p.ambient_rgb);
    }

    pub fn step(self: *AnimatedPalette, dt: f32, reduced_motion: bool) void {
        self.focus.step(dt, reduced_motion);
        self.ambient.step(dt, reduced_motion);
    }
};

/// Fixed-duration open/close tween (e.g. drawer: 240ms in, 180ms out) with cubic ease-out.
/// `progress` is linear in time; `eased()` maps it so reversing mid-flight stays continuous.
pub const Tween = struct {
    progress: f32 = 0.0,
    open: bool = false,
    in_secs: f32 = 0.24,
    out_secs: f32 = 0.18,

    pub fn init(in_secs: f32, out_secs: f32) Tween {
        return .{ .in_secs = in_secs, .out_secs = out_secs };
    }

    pub fn set(self: *Tween, open: bool, reduced_motion: bool) void {
        self.open = open;
        if (reduced_motion) self.progress = if (open) 1.0 else 0.0;
    }

    pub fn snap(self: *Tween, open: bool) void {
        self.open = open;
        self.progress = if (open) 1.0 else 0.0;
    }

    pub fn step(self: *Tween, dt: f32, reduced_motion: bool) void {
        const clamped = std.math.clamp(dt, 0.0, 0.1);
        if (reduced_motion) {
            self.progress = if (self.open) 1.0 else 0.0;
            return;
        }
        if (self.open) {
            self.progress = @min(1.0, self.progress + clamped / @max(self.in_secs, 0.001));
        } else {
            self.progress = @max(0.0, self.progress - clamped / @max(self.out_secs, 0.001));
        }
    }

    /// Bounded opacity fade (uses 80ms crossfade under reduced motion instead of hard snap).
    pub fn stepFade(self: *Tween, dt: f32, reduced_motion: bool) void {
        const clamped = std.math.clamp(dt, 0.0, 0.1);
        const dur = if (reduced_motion)
            0.08
        else if (self.open)
            self.in_secs
        else
            self.out_secs;
        if (self.open) {
            self.progress = @min(1.0, self.progress + clamped / @max(dur, 0.001));
        } else {
            self.progress = @max(0.0, self.progress - clamped / @max(dur, 0.001));
        }
    }

    pub fn eased(self: *const Tween) f32 {
        const inv = 1.0 - std.math.clamp(self.progress, 0.0, 1.0);
        return 1.0 - inv * inv * inv;
    }

    pub fn isSettled(self: *const Tween) bool {
        return (self.open and self.progress >= 1.0) or (!self.open and self.progress <= 0.0);
    }
};
