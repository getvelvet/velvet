const std = @import("std");
const kiln_build = @import("kiln");

const DEFAULT_NDK_VERSION = "27.2.12479018";

fn pathExists(path: []const u8) bool {
    if (path.len == 0) return false;
    if (std.fs.path.isAbsolute(path)) {
        std.fs.accessAbsolute(path, .{}) catch return false;
        return true;
    }
    std.fs.cwd().access(path, .{}) catch return false;
    return true;
}

fn hasSysrootHeaders(b: *std.Build, sysroot: []const u8) bool {
    return pathExists(b.fmt("{s}/usr/include", .{sysroot}));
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
    const ndk = std.mem.trimRight(u8, ndk_raw, "/\\");
    if (ndk.len == 0) return null;
    const candidate = b.fmt("{s}/toolchains/llvm/prebuilt/{s}/sysroot", .{ ndk, host_tag });
    return if (hasSysrootHeaders(b, candidate)) candidate else null;
}

fn resolveSysrootFromSdk(b: *std.Build, sdk_raw: []const u8, host_tag: []const u8) ?[]const u8 {
    const sdk = std.mem.trimRight(u8, sdk_raw, "/\\");
    if (sdk.len == 0) return null;

    const default_candidate = b.fmt("{s}/ndk/{s}/toolchains/llvm/prebuilt/{s}/sysroot", .{ sdk, DEFAULT_NDK_VERSION, host_tag });
    if (hasSysrootHeaders(b, default_candidate)) return default_candidate;

    const ndk_root = b.fmt("{s}/ndk", .{sdk});
    var dir = (if (std.fs.path.isAbsolute(ndk_root))
        std.fs.openDirAbsolute(ndk_root, .{ .iterate = true })
    else
        std.fs.cwd().openDir(ndk_root, .{ .iterate = true })) catch return null;
    defer dir.close();

    var best_name: ?[]const u8 = null;
    var best_sysroot: ?[]const u8 = null;
    var it = dir.iterate();
    while (it.next() catch null) |entry| {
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
        const trimmed = std.mem.trimRight(u8, opt, "/\\");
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

    var env_map = std.process.getEnvMap(b.allocator) catch return null;
    defer env_map.deinit();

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
                const trimmed = std.mem.trimRight(u8, home, "/\\");
                if (trimmed.len > 0) {
                    const sdk = b.fmt("{s}/Android/Sdk", .{trimmed});
                    if (resolveSysrootFromSdk(b, sdk, host_tag)) |sysroot| return sysroot;
                }
            }
        },
        .macos => {
            if (env_map.get("HOME")) |home| {
                const trimmed = std.mem.trimRight(u8, home, "/\\");
                if (trimmed.len > 0) {
                    const sdk = b.fmt("{s}/Library/Android/sdk", .{trimmed});
                    if (resolveSysrootFromSdk(b, sdk, host_tag)) |sysroot| return sysroot;
                }
            }
        },
        .windows => {
            if (env_map.get("LOCALAPPDATA")) |local_app_data| {
                const trimmed = std.mem.trimRight(u8, local_app_data, "/\\");
                if (trimmed.len > 0) {
                    const sdk = b.fmt("{s}/Android/Sdk", .{trimmed});
                    if (resolveSysrootFromSdk(b, sdk, host_tag)) |sysroot| return sysroot;
                }
            }
            if (env_map.get("USERPROFILE")) |user_profile| {
                const trimmed = std.mem.trimRight(u8, user_profile, "/\\");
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
    const baked_atlas = kiln_build.addBakeAtlasStep(b, kiln_host_dep.artifact("kiln-bake-atlas"), .{
        .output_name = "velvet_atlas.bin",
        .width = 2048,
        .max_height = 2048,
        .min_space_em = 0.0,
        .fonts = &.{
            // 0: FONT_ID_REGULAR — Plus Jakarta Sans Regular 400
            .{ .path = b.path("assets/PlusJakartaSans-Regular.ttf"), .sizes = "18,20,22,23,25,26,30" },
            // 1: FONT_ID_BOLD — Plus Jakarta Sans Bold 700
            .{ .path = b.path("assets/PlusJakartaSans-Bold.ttf"), .sizes = "18,20,22,24,25,26,32" },
            // 2: FONT_ID_TITLE — Fraunces Soft SemiBold 600
            .{ .path = b.path("assets/Fraunces-SoftSemiBold.ttf"), .sizes = "26,30,36,40,44,48,64" },
            // 3: FONT_ID_MONO — JetBrains Mono Medium 500 (64px pair-code subset)
            .{
                .path = b.path("assets/JetBrainsMono-Medium.ttf"),
                .sizes = "20,22,24",
                .subset_sizes = &.{.{ .sizes = "64", .chars = "0123456789 -?" }},
            },
            // 4: FONT_ID_BRAND — Fraunces Soft SemiBold 600 (lowercase "velvet" wordmark only)
            .{ .path = b.path("assets/Fraunces-SoftSemiBold.ttf"), .sizes = "36", .subset = "velt?" },
        },
    });
    const bake_step = b.step("bake-atlas", "Bake the text atlas (velvet_atlas.bin) on the host");
    bake_step.dependOn(&b.addInstallFile(baked_atlas, "velvet_atlas.bin").step);

    // -------------------------------------------------------------------------
    // 1. `zig build test` — Renderer/Clay-free core unit tests + LZ4 + text/UI tests
    // -------------------------------------------------------------------------
    const core_tests = b.addTest(.{
        .root_source_file = b.path("src/core/test_root.zig"),
        .target = b.graph.host,
        .optimize = optimize,
    });
    core_tests.root_module.addImport("kiln-core", kiln_core_mod);
    core_tests.root_module.addAnonymousImport("contract_home", .{ .root_source_file = b.path("../../testdata/contract/home.json") });
    core_tests.root_module.addAnonymousImport("contract_feed", .{ .root_source_file = b.path("../../testdata/contract/feed.json") });
    core_tests.root_module.addAnonymousImport("contract_series", .{ .root_source_file = b.path("../../testdata/contract/series.json") });
    core_tests.root_module.addAnonymousImport("contract_streams", .{ .root_source_file = b.path("../../testdata/contract/streams.json") });
    core_tests.root_module.addAnonymousImport("contract_pairing", .{ .root_source_file = b.path("../../testdata/contract/pairing.json") });
    const run_core_tests = b.addRunArtifact(core_tests);
    const test_step = b.step("test", "Run Velvet core, LZ4, text/UI, and web ABI unit tests");
    test_step.dependOn(&run_core_tests.step);

    const pointer_tests = b.addTest(.{
        .root_source_file = b.path("src/core/pointer.zig"),
        .target = b.graph.host,
        .optimize = optimize,
    });
    pointer_tests.root_module.addImport("kiln-core", kiln_core_mod);
    const run_pointer_tests = b.addRunArtifact(pointer_tests);
    test_step.dependOn(&run_pointer_tests.step);

    // CPU-only text atlas tests (glyph coverage, kerning, tracking, UTF-8 metrics) — no GL context needed.
    const text_tests = b.addTest(.{
        .root_source_file = b.path("src/text_tests.zig"),
        .target = b.graph.host,
        .optimize = optimize,
    });
    text_tests.root_module.addImport("kiln", kiln_host_mod);
    text_tests.root_module.addImport("kiln-core", kiln_core_mod);
    text_tests.root_module.addAnonymousImport("baked_atlas", .{ .root_source_file = baked_atlas });
    text_tests.linkLibC();
    const run_text_tests = b.addRunArtifact(text_tests);
    test_step.dependOn(&run_text_tests.step);

    // webOS/Tizen Wasm ABI layer (dirty-region snapshots, hero/grid split) on the host.
    const web_tests = b.addTest(.{
        .root_source_file = b.path("src/web_tests.zig"),
        .target = b.graph.host,
        .optimize = optimize,
    });
    web_tests.root_module.addImport("kiln-core", kiln_core_mod);
    const run_web_tests = b.addRunArtifact(web_tests);
    test_step.dependOn(&run_web_tests.step);

    // -------------------------------------------------------------------------
    // 2. `zig build` — Linux headless EGL + GLES 3.2 simulator (`velvet-sim`)
    // -------------------------------------------------------------------------
    const sim = b.addExecutable(.{
        .name = "velvet-sim",
        .root_source_file = b.path("src/sim_main.zig"),
        .target = b.graph.host,
        .optimize = optimize,
        .strip = optimize == .ReleaseFast,
    });
    sim.root_module.addImport("kiln", kiln_host_mod);
    sim.root_module.addImport("kiln-core", kiln_core_mod);
    sim.root_module.addAnonymousImport("baked_atlas", .{ .root_source_file = baked_atlas });
    // The simulator's own synthetic Clearlogos rasterize with Plus Jakarta Sans Bold (host only).
    sim.root_module.addAnonymousImport("font_bold", .{ .root_source_file = b.path("assets/PlusJakartaSans-Bold.ttf") });
    sim.addIncludePath(b.path("deps"));
    sim.addCSourceFiles(.{
        .files = &.{"deps/stb_truetype_impl.c"},
        .flags = &.{ "-std=c99", "-O2", "-fno-sanitize=undefined", "-ffunction-sections", "-fdata-sections" },
    });
    sim.link_gc_sections = true;
    sim.linkLibC();
    sim.linkSystemLibrary("EGL");
    sim.linkSystemLibrary("GLESv2");
    sim.linkSystemLibrary("m");
    b.installArtifact(sim);

    const run_sim = b.addRunArtifact(sim);
    run_sim.step.dependOn(b.getInstallStep());
    // `zig build sim -- --real-art <dir>` captures real TMDb artwork fixtures.
    if (b.args) |args| run_sim.addArgs(args);
    const sim_step = b.step("sim", "Run velvet-sim headless capture");
    sim_step.dependOn(&run_sim.step);

    const ndk_sysroot = resolveNdkSysroot(b);

    // -------------------------------------------------------------------------
    // 3. `zig build android-armv7` — Fire TV AFTDCT31 (32-bit armeabi-v7a, API 28)
    // -------------------------------------------------------------------------
    const armv7_step = b.step("android-armv7", "Build Android armeabi-v7a libvelvet_engine.so");
    addAndroidSharedLib(b, armv7_step, ndk_sysroot, baked_atlas, .{
        .out_subdir = "android-armv7",
        .triple_dir = "arm-linux-androideabi",
        .target = b.resolveTargetQuery(.{
            .cpu_arch = .arm,
            .os_tag = .linux,
            .abi = .androideabi,
            .android_api_level = 28,
            .cpu_model = .{ .explicit = &std.Target.arm.cpu.generic },
            .cpu_features_add = std.Target.arm.featureSet(&.{ .v7a, .vfp3, .neon }),
        }),
        .optimize = if (optimize == .Debug) .ReleaseFast else optimize,
    });

    // -------------------------------------------------------------------------
    // 4. `zig build android-arm64` — Chromecast sabrina (64-bit arm64-v8a, API 28)
    // -------------------------------------------------------------------------
    const arm64_step = b.step("android-arm64", "Build Android arm64-v8a libvelvet_engine.so");
    addAndroidSharedLib(b, arm64_step, ndk_sysroot, baked_atlas, .{
        .out_subdir = "android-arm64",
        .triple_dir = "aarch64-linux-android",
        .target = b.resolveTargetQuery(.{
            .cpu_arch = .aarch64,
            .os_tag = .linux,
            .abi = .android,
            .android_api_level = 28,
        }),
        .optimize = if (optimize == .Debug) .ReleaseFast else optimize,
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
        .root_source_file = b.path("src/webos_bench.zig"),
        .target = b.graph.host,
        .optimize = optimize,
    });
    webos_bench.root_module.addImport("kiln-core", kiln_core_mod);
    const run_webos_bench = b.addRunArtifact(webos_bench);
    const webos_bench_step = b.step("webos-bench", "Run the webOS Wasm core snapshot/tick microbench");
    webos_bench_step.dependOn(&run_webos_bench.step);
}

fn addWasmCore(b: *std.Build, step: *std.Build.Step, kiln_core_mod: *std.Build.Module) void {
    const mvp_target = b.resolveTargetQuery(.{
        .cpu_arch = .wasm32,
        .os_tag = .freestanding,
        .cpu_model = .{ .explicit = &std.Target.wasm.cpu.mvp },
    });
    const mvp = b.addExecutable(.{
        .name = "velvet_core",
        .root_source_file = b.path("src/wasm_main.zig"),
        .target = mvp_target,
        .optimize = .ReleaseSmall,
        .strip = true,
    });
    mvp.root_module.addImport("kiln-core", kiln_core_mod);
    mvp.entry = .disabled;
    mvp.rdynamic = true;
    mvp.max_memory = 64 * 1024 * 1024;
    const install_mvp = b.addInstallFileWithDir(mvp.getEmittedBin(), .{ .custom = "web" }, "velvet_core.wasm");
    step.dependOn(&install_mvp.step);

    const simd_target = b.resolveTargetQuery(.{
        .cpu_arch = .wasm32,
        .os_tag = .freestanding,
        .cpu_model = .{ .explicit = &std.Target.wasm.cpu.generic },
        .cpu_features_add = std.Target.wasm.featureSet(&.{.simd128}),
    });
    const simd = b.addExecutable(.{
        .name = "velvet_core_simd",
        .root_source_file = b.path("src/wasm_main.zig"),
        .target = simd_target,
        .optimize = .ReleaseSmall,
        .strip = true,
    });
    simd.root_module.addImport("kiln-core", kiln_core_mod);
    simd.entry = .disabled;
    simd.rdynamic = true;
    simd.max_memory = 64 * 1024 * 1024;
    const install_simd = b.addInstallFileWithDir(simd.getEmittedBin(), .{ .custom = "web" }, "velvet_core_simd.wasm");
    step.dependOn(&install_simd.step);

    const gen = b.addExecutable(.{
        .name = "gen_layout",
        .root_source_file = b.path("src/gen_layout_main.zig"),
        .target = b.graph.host,
        .optimize = .ReleaseSafe,
    });
    gen.root_module.addImport("kiln-core", kiln_core_mod);
    const run_gen = b.addRunArtifact(gen);
    const out_js = run_gen.addOutputFileArg("abi_layout.js");
    const install_js = b.addInstallFileWithDir(out_js, .{ .custom = "web" }, "abi_layout.js");
    step.dependOn(&install_js.step);
}

const AndroidBuildSpec = struct {
    out_subdir: []const u8,
    triple_dir: []const u8,
    target: std.Build.ResolvedTarget,
    optimize: std.builtin.OptimizeMode,
};

fn addAndroidSharedLib(b: *std.Build, step: *std.Build.Step, ndk_sysroot_opt: ?[]const u8, baked_atlas: std.Build.LazyPath, spec: AndroidBuildSpec) void {
    const ndk_sysroot = ndk_sysroot_opt orelse {
        step.dependOn(&b.addFail("Android NDK sysroot not found. Set ANDROID_NDK_HOME, ANDROID_HOME (with ndk installed), or pass -Dndk-sysroot=<path>.").step);
        return;
    };
    const include_dir = b.fmt("{s}/usr/include", .{ndk_sysroot});
    const sys_include_dir = b.fmt("{s}/usr/include/{s}", .{ ndk_sysroot, spec.triple_dir });
    const crt_dir = b.fmt("{s}/usr/lib/{s}/28", .{ ndk_sysroot, spec.triple_dir });
    const base_lib_dir = b.fmt("{s}/usr/lib/{s}", .{ ndk_sysroot, spec.triple_dir });

    const libc_contents = b.fmt(
        \\include_dir={s}
        \\sys_include_dir={s}
        \\crt_dir={s}
        \\msvc_lib_dir=
        \\kernel32_lib_dir=
        \\gcc_dir=
        \\
    , .{ include_dir, sys_include_dir, crt_dir });

    const wf = b.addWriteFiles();
    const libc_file = wf.add(b.fmt("libc-{s}.txt", .{spec.out_subdir}), libc_contents);

    const kiln_android_dep = b.dependency("kiln", .{
        .target = spec.target,
        .optimize = spec.optimize,
        .android_api_level = @as(u32, 28),
    });
    const kiln_mod = kiln_android_dep.module("kiln");
    const kiln_core_mod = kiln_android_dep.module("kiln-core");
    kiln_mod.addSystemIncludePath(.{ .cwd_relative = include_dir });
    kiln_mod.addSystemIncludePath(.{ .cwd_relative = sys_include_dir });

    const lib = b.addSharedLibrary(.{
        .name = "velvet_engine",
        .root_source_file = b.path("src/android_main.zig"),
        .target = spec.target,
        .optimize = spec.optimize,
        .strip = spec.optimize == .ReleaseFast,
    });
    lib.root_module.addImport("kiln", kiln_mod);
    lib.root_module.addImport("kiln-core", kiln_core_mod);
    lib.root_module.addAnonymousImport("baked_atlas", .{ .root_source_file = baked_atlas });

    lib.setLibCFile(libc_file);
    lib.addSystemIncludePath(.{ .cwd_relative = include_dir });
    lib.addSystemIncludePath(.{ .cwd_relative = sys_include_dir });
    lib.addLibraryPath(.{ .cwd_relative = crt_dir });
    lib.addLibraryPath(.{ .cwd_relative = base_lib_dir });

    lib.linkLibC();
    lib.linkSystemLibrary("GLESv3");
    lib.linkSystemLibrary("log");
    lib.linkSystemLibrary("m");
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
