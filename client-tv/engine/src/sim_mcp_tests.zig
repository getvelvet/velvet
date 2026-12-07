//! Host test root so `sim_mcp.zig` stays inside the `src/` module path.
//! `zig test` on `platform/sim_mcp.zig` directly rejects `../core` imports.
test {
    _ = @import("platform/sim_mcp.zig");
}
