const std = @import("std");

const DEFAULT_NDK_VERSION = "27.2.12479018";

fn resolveNdkSysroot(b: *std.Build) []const u8 {
    if (b.option([]const u8, "ndk-sysroot", "Path to Android NDK LLVM sysroot")) |opt| {
        return opt;
    }
    const env_map = std.process.getEnvMap(b.allocator) catch return "";
    if (env_map.get("ANDROID_NDK_HOME")) |ndk| {
        return b.fmt("{s}/toolchains/llvm/prebuilt/linux-x86_64/sysroot", .{ndk});
    }
    if (env_map.get("ANDROID_HOME") orelse env_map.get("ANDROID_SDK_ROOT")) |sdk| {
        return b.fmt("{s}/ndk/{s}/toolchains/llvm/prebuilt/linux-x86_64/sysroot", .{ sdk, DEFAULT_NDK_VERSION });
    }
    if (env_map.get("HOME")) |home| {
        return b.fmt("{s}/Android/Sdk/ndk/{s}/toolchains/llvm/prebuilt/linux-x86_64/sysroot", .{ home, DEFAULT_NDK_VERSION });
    }
    return "";
}

pub fn build(b: *std.Build) void {
    const optimize = b.standardOptimizeOption(.{});

    // -------------------------------------------------------------------------
    // 0. Build-time text atlas: `velvet-bake-atlas` rasterizes every glyph on the host and the output
    //    (`velvet_atlas.bin`: metrics + kerning + LZ4 R8 bitmap) is embedded as `baked_atlas`.
    //    Regenerated automatically whenever the fonts or the atlas code change; no .ttf ships on device.
    // -------------------------------------------------------------------------
    const baker = b.addExecutable(.{
        .name = "velvet-bake-atlas",
        .root_source_file = b.path("src/bake_atlas.zig"),
        .target = b.graph.host,
        .optimize = .ReleaseFast,
    });
    addFontImports(b, baker);
    baker.addIncludePath(b.path("deps"));
    baker.addCSourceFiles(.{
        .files = &.{"deps/stb_truetype_impl.c"},
        .flags = &.{ "-std=c99", "-O2", "-fno-sanitize=undefined" },
    });
    baker.linkLibC();
    const run_baker = b.addRunArtifact(baker);
    const baked_atlas = run_baker.addOutputFileArg("velvet_atlas.bin");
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
    core_tests.root_module.addAnonymousImport("contract_home", .{ .root_source_file = b.path("../../testdata/contract/home.json") });
    core_tests.root_module.addAnonymousImport("contract_feed", .{ .root_source_file = b.path("../../testdata/contract/feed.json") });
    core_tests.root_module.addAnonymousImport("contract_series", .{ .root_source_file = b.path("../../testdata/contract/series.json") });
    core_tests.root_module.addAnonymousImport("contract_streams", .{ .root_source_file = b.path("../../testdata/contract/streams.json") });
    core_tests.root_module.addAnonymousImport("contract_pairing", .{ .root_source_file = b.path("../../testdata/contract/pairing.json") });
    const run_core_tests = b.addRunArtifact(core_tests);
    const test_step = b.step("test", "Run Velvet core, LZ4, and text/UI unit tests");
    test_step.dependOn(&run_core_tests.step);

    // CPU-only text atlas tests (glyph coverage, kerning, tracking, UTF-8 metrics) — no GL context needed.
    const text_tests = b.addTest(.{
        .root_source_file = b.path("src/text_tests.zig"),
        .target = b.graph.host,
        .optimize = optimize,
    });
    text_tests.root_module.addAnonymousImport("baked_atlas", .{ .root_source_file = baked_atlas });
    text_tests.addIncludePath(b.path("deps"));
    text_tests.addCSourceFiles(.{
        .files = &.{"deps/c_impl.c"},
        .flags = &.{ "-std=c99", "-O2", "-fno-sanitize=undefined", "-DCLAY_DISABLE_SIMD" },
    });
    text_tests.linkLibC();
    text_tests.linkSystemLibrary("GLESv2");
    const run_text_tests = b.addRunArtifact(text_tests);
    test_step.dependOn(&run_text_tests.step);

    // -------------------------------------------------------------------------
    // 2. `zig build` — Linux headless EGL + GLES 3.2 simulator (`velvet-sim`)
    // -------------------------------------------------------------------------
    const sim = b.addExecutable(.{
        .name = "velvet-sim",
        .root_source_file = b.path("src/sim_main.zig"),
        .target = b.graph.host,
        .optimize = optimize,
    });
    sim.root_module.addAnonymousImport("baked_atlas", .{ .root_source_file = baked_atlas });
    // The simulator's own synthetic Clearlogos rasterize with NotoSans Bold (host only).
    sim.root_module.addAnonymousImport("font_bold", .{ .root_source_file = b.path("assets/NotoSans-Bold.ttf") });
    sim.addIncludePath(b.path("deps"));
    sim.addCSourceFiles(.{
        .files = &.{ "deps/c_impl.c", "deps/stb_write_impl.c" },
        .flags = &.{ "-std=c99", "-O2", "-fno-sanitize=undefined", "-DCLAY_DISABLE_SIMD" },
    });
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
        }),
        .optimize = if (optimize == .Debug) .ReleaseFast else optimize,
    });
}

fn addFontImports(b: *std.Build, exe: *std.Build.Step.Compile) void {
    exe.root_module.addAnonymousImport("font_regular", .{ .root_source_file = b.path("assets/NotoSans-Regular.ttf") });
    exe.root_module.addAnonymousImport("font_bold", .{ .root_source_file = b.path("assets/NotoSans-Bold.ttf") });
    exe.root_module.addAnonymousImport("font_serif", .{ .root_source_file = b.path("assets/Newsreader-Regular.ttf") });
    exe.root_module.addAnonymousImport("font_display", .{ .root_source_file = b.path("assets/Newsreader-Display.ttf") });
}

const AndroidBuildSpec = struct {
    out_subdir: []const u8,
    triple_dir: []const u8,
    target: std.Build.ResolvedTarget,
    optimize: std.builtin.OptimizeMode,
};

fn addAndroidSharedLib(b: *std.Build, step: *std.Build.Step, ndk_sysroot: []const u8, baked_atlas: std.Build.LazyPath, spec: AndroidBuildSpec) void {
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

    const lib = b.addSharedLibrary(.{
        .name = "velvet_engine",
        .root_source_file = b.path("src/android_main.zig"),
        .target = spec.target,
        .optimize = spec.optimize,
        .strip = spec.optimize == .ReleaseFast,
    });
    lib.root_module.addAnonymousImport("baked_atlas", .{ .root_source_file = baked_atlas });

    lib.setLibCFile(libc_file);
    lib.addIncludePath(b.path("deps"));
    lib.addSystemIncludePath(.{ .cwd_relative = include_dir });
    lib.addSystemIncludePath(.{ .cwd_relative = sys_include_dir });
    lib.addLibraryPath(.{ .cwd_relative = crt_dir });
    lib.addLibraryPath(.{ .cwd_relative = base_lib_dir });

    lib.addCSourceFiles(.{
        .files = &.{"deps/c_impl.c"},
        // CLAY_DISABLE_SIMD: Clay's NEON hash drops bytes 9-16 of the tail block on ARM64 (cache collisions).
        .flags = &.{ "-std=c99", "-O2", "-fno-sanitize=undefined", "-femulated-tls", "-D__ANDROID_API__=28", "-DCLAY_DISABLE_SIMD", "-DVELVET_NO_STB_TRUETYPE" },
    });

    lib.linkLibC();
    lib.linkSystemLibrary("GLESv3");
    lib.linkSystemLibrary("log");
    lib.linkSystemLibrary("m");

    const install_so = b.addInstallFile(
        lib.getEmittedBin(),
        b.fmt("{s}/libvelvet_engine.so", .{spec.out_subdir}),
    );
    step.dependOn(&install_so.step);
}
