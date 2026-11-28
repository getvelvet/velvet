pub const c = @cImport({
    @cInclude("clay.h");
});

pub fn clayString(s: []const u8) c.Clay_String {
    return .{
        .isStaticallyAllocated = false,
        .length = @intCast(s.len),
        .chars = if (s.len > 0) s.ptr else "",
    };
}

pub fn id(label: []const u8) c.Clay_ElementId {
    return c.Clay__HashString(clayString(label), 0, 0);
}

pub fn idi(label: []const u8, index: u32) c.Clay_ElementId {
    return c.Clay__HashString(clayString(label), index, 0);
}

pub fn sizingFixed(v: f32) c.Clay_SizingAxis {
    return .{
        .size = .{ .minMax = .{ .min = v, .max = v } },
        .type = c.CLAY__SIZING_TYPE_FIXED,
    };
}

pub fn sizingGrow() c.Clay_SizingAxis {
    return .{
        .size = .{ .minMax = .{ .min = 0.0, .max = 0.0 } },
        .type = c.CLAY__SIZING_TYPE_GROW,
    };
}

pub fn sizingGrowMin(min_v: f32) c.Clay_SizingAxis {
    return .{
        .size = .{ .minMax = .{ .min = min_v, .max = 0.0 } },
        .type = c.CLAY__SIZING_TYPE_GROW,
    };
}

pub fn sizingFit() c.Clay_SizingAxis {
    return .{
        .size = .{ .minMax = .{ .min = 0.0, .max = 0.0 } },
        .type = c.CLAY__SIZING_TYPE_FIT,
    };
}

pub fn sizingFitMax(max_v: f32) c.Clay_SizingAxis {
    return .{
        .size = .{ .minMax = .{ .min = 0.0, .max = max_v } },
        .type = c.CLAY__SIZING_TYPE_FIT,
    };
}

pub fn sizingPercent(p: f32) c.Clay_SizingAxis {
    return .{
        .size = .{ .percent = p },
        .type = c.CLAY__SIZING_TYPE_PERCENT,
    };
}

pub fn cornerRadius(r: f32) c.Clay_CornerRadius {
    return .{ .topLeft = r, .topRight = r, .bottomLeft = r, .bottomRight = r };
}

pub fn paddingAll(p: u16) c.Clay_Padding {
    return .{ .left = p, .right = p, .top = p, .bottom = p };
}

pub fn paddingXY(x: u16, y: u16) c.Clay_Padding {
    return .{ .left = x, .right = x, .top = y, .bottom = y };
}

pub fn borderAll(w: u16) c.Clay_BorderWidth {
    return .{ .left = w, .right = w, .top = w, .bottom = w, .betweenChildren = 0 };
}

pub fn openElement(decl: c.Clay_ElementDeclaration) void {
    var local = decl;
    c.Clay__OpenElement();
    c.Clay__ConfigureOpenElementPtr(&local);
}

pub fn closeElement() void {
    c.Clay__CloseElement();
}

pub fn text(content: []const u8, cfg: c.Clay_TextElementConfig) void {
    const stored = c.Clay__StoreTextElementConfig(cfg);
    c.Clay__OpenTextElement(clayString(content), stored);
}
