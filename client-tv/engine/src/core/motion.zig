const kiln_motion = @import("kiln-core").motion;
const types = @import("types.zig");

pub const Spring = kiln_motion.Spring;
pub const SmoothFloat = kiln_motion.SmoothFloat;
pub const SmoothRgb = kiln_motion.SmoothRgb;
pub const easeInOutCubic = kiln_motion.easeInOutCubic;
pub const easeOutCubic = kiln_motion.easeOutCubic;
pub const Fade = kiln_motion.Fade;
pub const Tween = kiln_motion.Tween;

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

/// Smooth 280ms RGB crossfade across all 7 channels of a Velvet Swatch Book dye (80ms in reduced motion).
pub const AnimatedDye = struct {
    const dye_mod = @import("dye.zig");

    target_id: dye_mod.DyeId,
    with: SmoothRgb,
    against: SmoothRgb,
    sheen: SmoothRgb,
    deep: SmoothRgb,
    ink: SmoothRgb,
    muted: SmoothRgb,
    line: SmoothRgb,

    pub fn init(id: dye_mod.DyeId) AnimatedDye {
        const s = id.spec();
        return .{
            .target_id = id,
            .with = SmoothRgb.init(s.with, 0.28),
            .against = SmoothRgb.init(s.against, 0.28),
            .sheen = SmoothRgb.init(s.sheen, 0.28),
            .deep = SmoothRgb.init(s.deep, 0.28),
            .ink = SmoothRgb.init(s.ink, 0.28),
            .muted = SmoothRgb.init(s.muted, 0.28),
            .line = SmoothRgb.init(s.line, 0.28),
        };
    }

    pub fn setTarget(self: *AnimatedDye, id: dye_mod.DyeId) void {
        self.target_id = id;
        const s = id.spec();
        self.with.setTarget(s.with);
        self.against.setTarget(s.against);
        self.sheen.setTarget(s.sheen);
        self.deep.setTarget(s.deep);
        self.ink.setTarget(s.ink);
        self.muted.setTarget(s.muted);
        self.line.setTarget(s.line);
    }

    pub fn snap(self: *AnimatedDye, id: dye_mod.DyeId) void {
        self.target_id = id;
        const s = id.spec();
        self.with.snap(s.with);
        self.against.snap(s.against);
        self.sheen.snap(s.sheen);
        self.deep.snap(s.deep);
        self.ink.snap(s.ink);
        self.muted.snap(s.muted);
        self.line.snap(s.line);
    }

    pub fn step(self: *AnimatedDye, dt: f32, reduced_motion: bool) void {
        self.with.step(dt, reduced_motion);
        self.against.step(dt, reduced_motion);
        self.sheen.step(dt, reduced_motion);
        self.deep.step(dt, reduced_motion);
        self.ink.step(dt, reduced_motion);
        self.muted.step(dt, reduced_motion);
        self.line.step(dt, reduced_motion);
    }

    pub fn isSettled(self: *const AnimatedDye) bool {
        return self.with.isSettled() and self.against.isSettled() and self.sheen.isSettled() and
            self.deep.isSettled() and self.ink.isSettled() and self.muted.isSettled() and self.line.isSettled();
    }

    pub fn current(self: *const AnimatedDye) dye_mod.DyeColors {
        return .{
            .with = self.with.current,
            .against = self.against.current,
            .sheen = self.sheen.current,
            .deep = self.deep.current,
            .ink = self.ink.current,
            .muted = self.muted.current,
            .line = self.line.current,
        };
    }
};
