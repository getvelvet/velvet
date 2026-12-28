const std = @import("std");
const kiln_build = @import("kiln");

const android_api_level: u32 = 25;
const DEFAULT_NDK_VERSION = "27.2.12479018";

fn pathExists(io: std.Io, path: []const u8) bool {
    if (path.len == 0) return false;
    std.Io.Dir.cwd().access(io, path, .{}) catch return false;
    return true;
}

fn hasSysrootHeaders(b: *std.Build, sysroot: []const u8) bool {
    return pathExists(b.graph.io, b.fmt("{s}/usr/include", .{sysroot}));
}

fn parseNdkVersion(name: []const u8) ?[4]u64 {
    if (name.len == 0) return null;
    var parts = [_]u64{ 0, 0, 0, 0 };
    var idx: usize = 0;
    var it = std.mem.splitScalar(u8, name, '.');
    while (it.next()) |part| {
        if (part.len == 0 or idx >= parts.len) return null;
        parts[idx] = std.fmt.parseInt(u64, part, 10) catch return null;
        idx += 1;
    }
    return if (idx > 0) parts else null;
}

fn isNewerNdkName(candidate: []const u8, current: []const u8) bool {
    const cand_ver = parseNdkVersion(candidate);
    const curr_ver = parseNdkVersion(current);
    if (cand_ver != null and curr_ver != null) {
        for (cand_ver.?, curr_ver.?) |a, b_val| {
            if (a != b_val) return a > b_val;
        }
        return false;
    }
    if (cand_ver != null) return true;
    if (curr_ver != null) return false;
    return std.mem.order(u8, candidate, current) == .gt;
}

fn resolveSysrootFromNdk(b: *std.Build, ndk_raw: []const u8, host_tag: []const u8) ?[]const u8 {
    const ndk = std.mem.trimEnd(u8, ndk_raw, "/\\");
    if (ndk.len == 0) return null;
    const candidate = b.fmt("{s}/toolchains/llvm/prebuilt/{s}/sysroot", .{ ndk, host_tag });
    return if (hasSysrootHeaders(b, candidate)) candidate else null;
}

fn resolveSysrootFromSdk(b: *std.Build, sdk_raw: []const u8, host_tag: []const u8) ?[]const u8 {
    const sdk = std.mem.trimEnd(u8, sdk_raw, "/\\");
    if (sdk.len == 0) return null;

    const default_candidate = b.fmt("{s}/ndk/{s}/toolchains/llvm/prebuilt/{s}/sysroot", .{ sdk, DEFAULT_NDK_VERSION, host_tag });
    if (hasSysrootHeaders(b, default_candidate)) return default_candidate;

    const ndk_root = b.fmt("{s}/ndk", .{sdk});
    const io = b.graph.io;
    var dir = std.Io.Dir.cwd().openDir(io, ndk_root, .{ .iterate = true }) catch return null;
    defer dir.close(io);

    var best_name: ?[]const u8 = null;
    var best_sysroot: ?[]const u8 = null;
    var it = dir.iterate();
    while (it.next(io) catch null) |entry| {
        if (entry.name.len == 0 or entry.name[0] == '.') continue;
        if (entry.kind != .directory and entry.kind != .sym_link and entry.kind != .unknown) continue;
        const candidate = b.fmt("{s}/{s}/toolchains/llvm/prebuilt/{s}/sysroot", .{ ndk_root, entry.name, host_tag });
        if (!hasSysrootHeaders(b, candidate)) continue;
        if (best_name == null or isNewerNdkName(entry.name, best_name.?)) {
            best_name = b.dupe(entry.name);
            best_sysroot = candidate;
        }
    }
    return best_sysroot;
}

fn resolveNdkSysroot(b: *std.Build) ?[]const u8 {
    if (b.option([]const u8, "ndk-sysroot", "Path to Android NDK LLVM sysroot")) |opt| {
        const trimmed = std.mem.trimEnd(u8, opt, "/\\");
        if (trimmed.len > 0) return trimmed;
    }

    const host_os = b.graph.host.result.os.tag;
    const host_tag: []const u8 = switch (host_os) {
        .linux => "linux-x86_64",
        // Android NDK prebuilts use darwin-x86_64 on both Intel and Apple Silicon.
        .macos => "darwin-x86_64",
        .windows => "windows-x86_64",
        else => return null,
    };

    const env_map = &b.graph.environ_map;

    for ([_][]const u8{ "ANDROID_NDK_HOME", "ANDROID_NDK_ROOT" }) |env_name| {
        if (env_map.get(env_name)) |ndk| {
            if (resolveSysrootFromNdk(b, ndk, host_tag)) |sysroot| return sysroot;
        }
    }

    for ([_][]const u8{ "ANDROID_HOME", "ANDROID_SDK_ROOT" }) |env_name| {
        if (env_map.get(env_name)) |sdk| {
            if (resolveSysrootFromSdk(b, sdk, host_tag)) |sysroot| return sysroot;
        }
    }

    switch (host_os) {
        .linux => {
            if (env_map.get("HOME")) |home| {
                const trimmed = std.mem.trimEnd(u8, home, "/\\");
                if (trimmed.len > 0) {
                    const sdk = b.fmt("{s}/Android/Sdk", .{trimmed});
                    if (resolveSysrootFromSdk(b, sdk, host_tag)) |sysroot| return sysroot;
                }
            }
        },
        .macos => {
            if (env_map.get("HOME")) |home| {
                const trimmed = std.mem.trimEnd(u8, home, "/\\");
                if (trimmed.len > 0) {
                    const sdk = b.fmt("{s}/Library/Android/sdk", .{trimmed});
                    if (resolveSysrootFromSdk(b, sdk, host_tag)) |sysroot| return sysroot;
                }
            }
        },
        .windows => {
            if (env_map.get("LOCALAPPDATA")) |local_app_data| {
                const trimmed = std.mem.trimEnd(u8, local_app_data, "/\\");
                if (trimmed.len > 0) {
                    const sdk = b.fmt("{s}/Android/Sdk", .{trimmed});
                    if (resolveSysrootFromSdk(b, sdk, host_tag)) |sysroot| return sysroot;
                }
            }
            if (env_map.get("USERPROFILE")) |user_profile| {
                const trimmed = std.mem.trimEnd(u8, user_profile, "/\\");
                if (trimmed.len > 0) {
                    const sdk = b.fmt("{s}/AppData/Local/Android/Sdk", .{trimmed});
                    if (resolveSysrootFromSdk(b, sdk, host_tag)) |sysroot| return sysroot;
                }
            }
        },
        else => {},
    }

    return null;
}

pub fn build(b: *std.Build) void {
    const optimize = b.standardOptimizeOption(.{});
    const kiln_host_dep = b.dependency("kiln", .{
        .target = b.graph.host,
        .optimize = optimize,
    });
    const kiln_host_mod = kiln_host_dep.module("kiln");
    const kiln_core_mod = kiln_host_dep.module("kiln-core");

    // -------------------------------------------------------------------------
    // 0. Build-time text atlas: Kiln's `kiln-bake-atlas` rasterizes every glyph on the host and
    //    writes `velvet_atlas.bin` (`KLA1`: metrics + kerning + EAC R11 + LZ4), embedded as
    //    `baked_atlas`. Regenerated automatically when fonts change; no .ttf ships on device.
    // -------------------------------------------------------------------------
    const letters = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    const baked_atlas = kiln_build.addBakeAtlasStep(b, kiln_host_dep.artifact("kiln-bake-atlas"), .{
        .output_name = "velvet_atlas.bin",
        .width = 2048,
        .max_height = 2048,
        .min_space_em = 0.0,
        .fonts = &.{
            // 0: Jakarta Regular. Keep the exact synopsis (23px) and metadata (25px) rasters.
            .{ .path = b.path("assets/PlusJakartaSans-Regular.ttf"), .sizes = "20,22,23,25,26" },
            // 1: Jakarta Bold. Arbitrary 24px button/track labels downsample the full 25px face.
            .{
                .path = b.path("assets/PlusJakartaSans-Bold.ttf"),
                .sizes = "20,22,25",
                .subset_sizes = &.{
                    .{ .sizes = "23", .chars = "[distant rain]" }, // high-contrast SFX
                    .{ .sizes = "26", .chars = letters ++ " []:." }, // browse tabs and SFX
                    .{ .sizes = "29", .chars = "MARA: Leave the lamp burning tonight. Stay close." }, // high-contrast dialogue
                },
            },
            // 2: Fraunces title fitting can land on any of these faces with arbitrary catalog text.
            .{ .path = b.path("assets/Fraunces-SoftSemiBold.ttf"), .sizes = "26,30,36,40,44,48,64" },
            // 3: JetBrains Mono. Both 20px and 22px can show a version from BrainUpdate.setVersion.
            .{
                .path = b.path("assets/JetBrainsMono-Medium.ttf"),
                .sizes = "22,24",
                .subset = letters ++ "0123456789.+-: …?",
                .subset_sizes = &.{
                    .{ .sizes = "24", .chars = "0123456789: /·Ends atAPM?" }, // clock and pause timeline
                    .{ .sizes = "64", .chars = "0123456789 -?" }, // pairing at 48px and 64px
                },
            },
            // 4: FONT_ID_BRAND — Fraunces Soft SemiBold 600 (lowercase "velvet" wordmark only)
            .{ .path = b.path("assets/Fraunces-SoftSemiBold.ttf"), .sizes = "36", .subset = "velt?" },
        },
    });
    const bake_step = b.step("bake-atlas", "Bake the text atlas (velvet_atlas.bin) on the host");
    bake_step.dependOn(&b.addInstallFile(baked_atlas, "velvet_atlas.bin").step);

    // -------------------------------------------------------------------------
    // C headers: Zig 0.17 removed `@cImport`, so libc's `time.h` is translated per target
    // (`time_t` is 32-bit on armv7 bionic) and imported as `c_time` by `src/core/clock.zig`.
    // -------------------------------------------------------------------------
    const host_c_time = b.addTranslateC(.{
        .root_source_file = b.path("src/c/velvet_time.h"),
        .target = b.graph.host,
        .optimize = optimize,
    }).createModule();

    // -------------------------------------------------------------------------
    // 1. `zig build test` — Renderer/Clay-free core unit tests + LZ4 + text/UI tests
    // -------------------------------------------------------------------------
    const core_tests = b.addTest(.{ .root_module = b.createModule(.{
        .root_source_file = b.path("src/core/test_root.zig"),
        .target = b.graph.host,
        .optimize = optimize,
        .imports = &.{.{ .name = "kiln-core", .module = kiln_core_mod }},
    }) });
    core_tests.root_module.addImport("c_time", host_c_time);
    core_tests.root_module.addAnonymousImport("contract_home", .{ .root_source_file = b.path("../../testdata/contract/home.json") });
    core_tests.root_module.addAnonymousImport("contract_feed", .{ .root_source_file = b.path("../../testdata/contract/feed.json") });
    core_tests.root_module.addAnonymousImport("contract_series", .{ .root_source_file = b.path("../../testdata/contract/series.json") });
    core_tests.root_module.addAnonymousImport("contract_streams", .{ .root_source_file = b.path("../../testdata/contract/streams.json") });
    core_tests.root_module.addAnonymousImport("contract_pairing", .{ .root_source_file = b.path("../../testdata/contract/pairing.json") });
    const run_core_tests = b.addRunArtifact(core_tests);
    const test_step = b.step("test", "Run Velvet core, LZ4, text/UI, and web ABI unit tests");
    test_step.dependOn(&run_core_tests.step);

    const pointer_tests = b.addTest(.{ .root_module = b.createModule(.{
        .root_source_file = b.path("src/core/pointer.zig"),
        .target = b.graph.host,
        .optimize = optimize,
        .imports = &.{.{ .name = "kiln-core", .module = kiln_core_mod }},
    }) });
    const run_pointer_tests = b.addRunArtifact(pointer_tests);
    test_step.dependOn(&run_pointer_tests.step);

    // CPU-only text atlas tests (glyph coverage, kerning, tracking, UTF-8 metrics) — no GL context needed.
    const text_tests = b.addTest(.{ .root_module = b.createModule(.{
        .root_source_file = b.path("src/text_tests.zig"),
        .target = b.graph.host,
        .optimize = optimize,
        .link_libc = true,
        .imports = &.{
            .{ .name = "kiln", .module = kiln_host_mod },
            .{ .name = "kiln-core", .module = kiln_core_mod },
            .{ .name = "c_time", .module = host_c_time },
        },
    }) });
    text_tests.root_module.addAnonymousImport("baked_atlas", .{ .root_source_file = baked_atlas });
    const run_text_tests = b.addRunArtifact(text_tests);
    test_step.dependOn(&run_text_tests.step);

    // webOS/Tizen Wasm ABI layer (dirty-region snapshots, hero/grid split) on the host.
    const web_tests = b.addTest(.{ .root_module = b.createModule(.{
        .root_source_file = b.path("src/web_tests.zig"),
        .target = b.graph.host,
        .optimize = optimize,
        .imports = &.{.{ .name = "kiln-core", .module = kiln_core_mod }},
    }) });
    web_tests.root_module.addImport("c_time", host_c_time);
    const run_web_tests = b.addRunArtifact(web_tests);
    test_step.dependOn(&run_web_tests.step);

    // -------------------------------------------------------------------------
    // 2. `zig build` — Linux headless EGL + GLES 3.2 simulator (`velvet-sim`)
    //    `kiln-agent` is imported here only. Android and Wasm modules below do not
    //    see it. `-Dsim-mcp=false` drops the import and rejects `--mcp`/`--ndjson`.
    // -------------------------------------------------------------------------
    const sim_mcp = b.option(bool, "sim-mcp", "Embed opt-in velvet-sim --mcp/--ndjson (host only; default true)") orelse true;
    const sim = b.addExecutable(.{
        .name = "velvet-sim",
        .root_module = b.createModule(.{
            .root_source_file = b.path("src/sim_main.zig"),
            .target = b.graph.host,
            .optimize = optimize,
            .strip = optimize == .fast,
            .link_libc = true,
            .imports = &.{
                .{ .name = "kiln", .module = kiln_host_mod },
                .{ .name = "kiln-core", .module = kiln_core_mod },
                .{ .name = "c_time", .module = host_c_time },
            },
        }),
    });
    if (sim_mcp) sim.root_module.addImport("kiln-agent", kiln_host_dep.module("kiln-agent"));
    const sim_opts = b.addOptions();
    sim_opts.addOption(bool, "sim_mcp", sim_mcp);
    sim.root_module.addOptions("build_options", sim_opts);
    sim.root_module.addAnonymousImport("baked_atlas", .{ .root_source_file = baked_atlas });
    // The simulator's own synthetic Clearlogos rasterize with Plus Jakarta Sans Bold (host only)
    // through Kiln's bundled `stb_truetype` (hand-declared externs in `src/platform/sim.zig`).
    sim.root_module.addAnonymousImport("font_bold", .{ .root_source_file = b.path("assets/PlusJakartaSans-Bold.ttf") });
    sim.root_module.addCSourceFiles(.{
        .root = kiln_host_dep.path("deps"),
        .files = &.{"stb_truetype_impl.c"},
        .flags = &.{ "-std=c99", "-O2", "-fno-sanitize=undefined", "-ffunction-sections", "-fdata-sections" },
    });
    sim.link_gc_sections = true;
    sim.root_module.linkSystemLibrary("EGL", .{});
    sim.root_module.linkSystemLibrary("GLESv2", .{});
    sim.root_module.linkSystemLibrary("m", .{});
    b.installArtifact(sim);

    const run_sim = b.addRunArtifact(sim);
    run_sim.step.dependOn(b.getInstallStep());
    // `zig build sim -- --real-art <dir>` captures real TMDb artwork fixtures.
    run_sim.addPassthruArgs();
    const sim_step = b.step("sim", "Run velvet-sim headless capture");
    sim_step.dependOn(&run_sim.step);

    if (sim_mcp) {
        const mcp_tests = b.addTest(.{ .root_module = b.createModule(.{
            .root_source_file = b.path("src/sim_mcp_tests.zig"),
            .target = b.graph.host,
            .optimize = optimize,
            .link_libc = true,
            .imports = &.{
                .{ .name = "kiln", .module = kiln_host_mod },
                .{ .name = "kiln-core", .module = kiln_core_mod },
                .{ .name = "c_time", .module = host_c_time },
                .{ .name = "kiln-agent", .module = kiln_host_dep.module("kiln-agent") },
            },
        }) });
        mcp_tests.root_module.addAnonymousImport("baked_atlas", .{ .root_source_file = baked_atlas });
        mcp_tests.root_module.addAnonymousImport("font_bold", .{ .root_source_file = b.path("assets/PlusJakartaSans-Bold.ttf") });
        mcp_tests.root_module.linkSystemLibrary("m", .{});
        const run_mcp_tests = b.addRunArtifact(mcp_tests);
        test_step.dependOn(&run_mcp_tests.step);
    }

    const ndk_sysroot = resolveNdkSysroot(b);

    // -------------------------------------------------------------------------
    // 3. `zig build android-armv7` — Fire TV (32-bit armeabi-v7a)
    // -------------------------------------------------------------------------
    const armv7_step = b.step("android-armv7", "Build Android armeabi-v7a libvelvet_engine.so");
    addAndroidSharedLib(b, armv7_step, ndk_sysroot, baked_atlas, .{
        .out_subdir = "android-armv7",
        .triple_dir = "arm-linux-androideabi",
        .target = b.resolveTargetQuery(.{
            .cpu_arch = .arm,
            .os_tag = .linux,
            .abi = .androideabi,
            .android_api_level = android_api_level,
            .cpu_model = .{ .explicit = &std.Target.arm.cpu.generic },
            .cpu_features_add = std.Target.arm.featureSet(&.{ .v7a, .vfp3, .neon }),
        }),
        .optimize = if (optimize == .debug) .fast else optimize,
    });

    // -------------------------------------------------------------------------
    // 4. `zig build android-arm64` — Chromecast sabrina (64-bit arm64-v8a)
    // -------------------------------------------------------------------------
    const arm64_step = b.step("android-arm64", "Build Android arm64-v8a libvelvet_engine.so");
    addAndroidSharedLib(b, arm64_step, ndk_sysroot, baked_atlas, .{
        .out_subdir = "android-arm64",
        .triple_dir = "aarch64-linux-android",
        .target = b.resolveTargetQuery(.{
            .cpu_arch = .aarch64,
            .os_tag = .linux,
            .abi = .android,
            .android_api_level = android_api_level,
        }),
        .optimize = if (optimize == .debug) .fast else optimize,
    });

    // -------------------------------------------------------------------------
    // 5. `zig build wasm` — Path A2 freestanding Wasm32 core (LG webOS & Tizen)
    //    Independent of JNI, NDK, Clay, and the GLES text atlas.
    // -------------------------------------------------------------------------
    const wasm_step = b.step("wasm", "Build Wasm32 TV core (MVP + SIMD) and abi_layout.js");
    addWasmCore(b, wasm_step, kiln_core_mod);

    // -------------------------------------------------------------------------
    // 6. `zig build webos-bench -Doptimize=ReleaseFast` — host microbench of the webOS core's
    //    D-pad hot path (dpad + tick + dirty-region snapshot + command drain). No libc/EGL/NDK.
    // -------------------------------------------------------------------------
    const webos_bench = b.addExecutable(.{
        .name = "velvet-webos-bench",
        .root_module = b.createModule(.{
            .root_source_file = b.path("src/webos_bench.zig"),
            .target = b.graph.host,
            .optimize = optimize,
            .imports = &.{.{ .name = "kiln-core", .module = kiln_core_mod }},
        }),
    });
    const run_webos_bench = b.addRunArtifact(webos_bench);
    const webos_bench_step = b.step("webos-bench", "Run the webOS Wasm core snapshot/tick microbench");
    webos_bench_step.dependOn(&run_webos_bench.step);
}

/// The webOS/Tizen shell's complete Wasm ABI: these 14 functions plus linear `memory`.
/// Explicit exports (instead of `rdynamic`) keep safe-mode ubsan runtime symbols out.
const wasm_exports: []const []const u8 = &.{
    "velvet_abi_version",
    "velvet_init",
    "velvet_input_buffer",
    "velvet_feed",
    "velvet_feed_failed",
    "velvet_playback_clock",
    "velvet_dpad",
    "velvet_seek_input",
    "velvet_pointer",
    "velvet_tick",
    "velvet_frame_block",
    "velvet_snapshot",
    "velvet_drain_commands",
    "velvet_poll_nav_sound",
};

fn addWasmCore(b: *std.Build, step: *std.Build.Step, kiln_core_mod: *std.Build.Module) void {
    const mvp_target = b.resolveTargetQuery(.{
        .cpu_arch = .wasm32,
        .os_tag = .freestanding,
        .cpu_model = .{ .explicit = &std.Target.wasm.cpu.mvp },
    });
    const simd_target = b.resolveTargetQuery(.{
        .cpu_arch = .wasm32,
        .os_tag = .freestanding,
        .cpu_model = .{ .explicit = &std.Target.wasm.cpu.generic },
        .cpu_features_add = std.Target.wasm.featureSet(&.{.simd128}),
    });
    for ([_]struct { name: []const u8, target: std.Build.ResolvedTarget }{
        .{ .name = "velvet_core", .target = mvp_target },
        .{ .name = "velvet_core_simd", .target = simd_target },
    }) |variant| {
        const exe = b.addExecutable(.{
            .name = variant.name,
            .root_module = b.createModule(.{
                .root_source_file = b.path("src/wasm_main.zig"),
                .target = variant.target,
                .optimize = .small,
                .strip = true,
                .link_libc = false,
                .imports = &.{.{ .name = "kiln-core", .module = kiln_core_mod }},
            }),
        });
        exe.entry = .disabled;
        exe.root_module.export_symbol_names = wasm_exports;
        exe.max_memory = 64 * 1024 * 1024;
        const install = b.addInstallFileWithDir(exe.getEmittedBin(), .{ .custom = "web" }, b.fmt("{s}.wasm", .{variant.name}));
        step.dependOn(&install.step);
    }

    const gen = b.addExecutable(.{
        .name = "gen_layout",
        .root_module = b.createModule(.{
            .root_source_file = b.path("src/gen_layout_main.zig"),
            .target = b.graph.host,
            .optimize = .safe,
            .imports = &.{.{ .name = "kiln-core", .module = kiln_core_mod }},
        }),
    });
    const run_gen = b.addRunArtifact(gen);
    const out_js = run_gen.addOutputFileArg2("abi_layout.js", .{});
    const install_js = b.addInstallFileWithDir(out_js, .{ .custom = "web" }, "abi_layout.js");
    step.dependOn(&install_js.step);
}

const AndroidBuildSpec = struct {
    out_subdir: []const u8,
    triple_dir: []const u8,
    target: std.Build.ResolvedTarget,
    optimize: std.lang.Optimize,
};

fn addAndroidSharedLib(b: *std.Build, step: *std.Build.Step, ndk_sysroot_opt: ?[]const u8, baked_atlas: std.Build.LazyPath, spec: AndroidBuildSpec) void {
    const ndk_sysroot = ndk_sysroot_opt orelse {
        step.dependOn(&b.addFail("Android NDK sysroot not found. Set ANDROID_NDK_HOME, ANDROID_HOME (with ndk installed), or pass -Dndk-sysroot=<path>.").step);
        return;
    };
    const include_dir = b.fmt("{s}/usr/include", .{ndk_sysroot});
    const sys_include_dir = b.fmt("{s}/usr/include/{s}", .{ ndk_sysroot, spec.triple_dir });
    const crt_dir = b.fmt("{s}/usr/lib/{s}/{d}", .{ ndk_sysroot, spec.triple_dir, android_api_level });
    const base_lib_dir = b.fmt("{s}/usr/lib/{s}", .{ ndk_sysroot, spec.triple_dir });

    const libc_contents = b.fmt(
        \\include_dir={s}
        \\sys_include_dir={s}
        \\crt_dir={s}
        \\msvc_lib_dir=
        \\kernel32_lib_dir=
        \\cc_dir={s}
        \\darwin_sdk_dir=
        \\
    , .{ include_dir, sys_include_dir, crt_dir, crt_dir });

    const wf = b.addWriteFiles();
    const libc_file = wf.add(b.fmt("libc-{s}.txt", .{spec.out_subdir}), libc_contents);
    const include_path = b.graph.cwdRelativePath(include_dir);
    const sys_include_path = b.graph.cwdRelativePath(sys_include_dir);

    const kiln_android_dep = b.dependency("kiln", .{
        .target = spec.target,
        .optimize = spec.optimize,
        .android_api_level = android_api_level,
    });
    const kiln_mod = kiln_android_dep.module("kiln");
    const kiln_core_mod = kiln_android_dep.module("kiln-core");
    kiln_mod.addSystemIncludePath(include_path);
    kiln_mod.addSystemIncludePath(sys_include_path);

    // Bionic headers translated against the exact Android target so `jni.jint`/`jlong` and
    // `time_t` (32-bit on armv7) match the NDK ABI. Zig cannot provide bionic itself, so the
    // translation is libc-free with the NDK sysroot as system include paths.
    const c_jni = addAndroidTranslateC(b, "src/c/velvet_jni.h", spec, include_path, sys_include_path);
    const c_time = addAndroidTranslateC(b, "src/c/velvet_time.h", spec, include_path, sys_include_path);

    const lib = b.addLibrary(.{
        .linkage = .dynamic,
        .name = "velvet_engine",
        .root_module = b.createModule(.{
            .root_source_file = b.path("src/android_main.zig"),
            .target = spec.target,
            .optimize = spec.optimize,
            .strip = spec.optimize == .fast,
            .link_libc = true,
            .imports = &.{
                .{ .name = "kiln", .module = kiln_mod },
                .{ .name = "kiln-core", .module = kiln_core_mod },
                .{ .name = "c_jni", .module = c_jni },
                .{ .name = "c_time", .module = c_time },
            },
        }),
    });
    lib.root_module.addAnonymousImport("baked_atlas", .{ .root_source_file = baked_atlas });

    lib.setLibCFile(libc_file);
    lib.root_module.addSystemIncludePath(include_path);
    lib.root_module.addSystemIncludePath(sys_include_path);
    lib.root_module.addLibraryPath(b.graph.cwdRelativePath(crt_dir));
    lib.root_module.addLibraryPath(b.graph.cwdRelativePath(base_lib_dir));

    lib.root_module.linkSystemLibrary("GLESv3", .{});
    lib.root_module.linkSystemLibrary("log", .{});
    lib.root_module.linkSystemLibrary("m", .{});
    // Android 15 (targetSdk 35) 16 KB page-size compatibility on ARM64 devices.
    if (spec.target.result.cpu.arch == .aarch64) {
        lib.link_z_max_page_size = 16384;
    }

    const install_so = b.addInstallFile(
        lib.getEmittedBin(),
        b.fmt("{s}/libvelvet_engine.so", .{spec.out_subdir}),
    );
    step.dependOn(&install_so.step);
}

fn addAndroidTranslateC(
    b: *std.Build,
    header: []const u8,
    spec: AndroidBuildSpec,
    include_path: std.Build.LazyPath,
    sys_include_path: std.Build.LazyPath,
) *std.Build.Module {
    const tc = b.addTranslateC(.{
        .root_source_file = b.path(header),
        .target = spec.target,
        .optimize = spec.optimize,
        .link_libc = false,
    });
    tc.addSystemIncludePath(include_path);
    tc.addSystemIncludePath(sys_include_path);
    return tc.createModule();
}
