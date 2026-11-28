const std = @import("std");

const NDK_SYSROOT = "/home/user/Android/Sdk/ndk/27.2.12479018/toolchains/llvm/prebuilt/linux-x86_64/sysroot";

pub fn build(b: *std.Build) void {
    const optimize = b.standardOptimizeOption(.{});

    // -------------------------------------------------------------------------
    // 1. `zig build test` — Renderer/Clay-free core unit tests
    // -------------------------------------------------------------------------
    const core_tests = b.addTest(.{
        .root_source_file = b.path("src/core/core.zig"),
        .target = b.graph.host,
        .optimize = optimize,
    });
    const run_core_tests = b.addRunArtifact(core_tests);
    const test_step = b.step("test", "Run Velvet core unit tests");
    test_step.dependOn(&run_core_tests.step);

    // -------------------------------------------------------------------------
    // 2. `zig build` — Linux headless EGL + GLES 3.2 simulator (`velvet-sim`)
    // -------------------------------------------------------------------------
    const sim = b.addExecutable(.{
        .name = "velvet-sim",
        .root_source_file = b.path("src/sim_main.zig"),
        .target = b.graph.host,
        .optimize = optimize,
    });
    sim.root_module.addAnonymousImport("font_regular", .{ .root_source_file = b.path("assets/NotoSans-Regular.ttf") });
    sim.root_module.addAnonymousImport("font_bold", .{ .root_source_file = b.path("assets/NotoSans-Bold.ttf") });
    sim.root_module.addAnonymousImport("font_serif", .{ .root_source_file = b.path("assets/Newsreader-Regular.ttf") });
    sim.addIncludePath(b.path("deps"));
    sim.addCSourceFiles(.{
        .files = &.{ "deps/c_impl.c", "deps/stb_write_impl.c" },
        .flags = &.{ "-std=c99", "-O2", "-fno-sanitize=undefined" },
    });
    sim.linkLibC();
    sim.linkSystemLibrary("EGL");
    sim.linkSystemLibrary("GLESv2");
    sim.linkSystemLibrary("m");
    b.installArtifact(sim);

    const run_sim = b.addRunArtifact(sim);
    run_sim.step.dependOn(b.getInstallStep());
    const sim_step = b.step("sim", "Run velvet-sim headless capture");
    sim_step.dependOn(&run_sim.step);

    // -------------------------------------------------------------------------
    // 3. `zig build android-armv7` — Fire TV AFTDCT31 (32-bit armeabi-v7a, API 28)
    // -------------------------------------------------------------------------
    const armv7_step = b.step("android-armv7", "Build Android armeabi-v7a libvelvet_engine.so");
    addAndroidSharedLib(b, armv7_step, .{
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
    addAndroidSharedLib(b, arm64_step, .{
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

const AndroidBuildSpec = struct {
    out_subdir: []const u8,
    triple_dir: []const u8,
    target: std.Build.ResolvedTarget,
    optimize: std.builtin.OptimizeMode,
};

fn addAndroidSharedLib(b: *std.Build, step: *std.Build.Step, spec: AndroidBuildSpec) void {
    const include_dir = NDK_SYSROOT ++ "/usr/include";
    const sys_include_dir = b.fmt("{s}/usr/include/{s}", .{ NDK_SYSROOT, spec.triple_dir });
    const crt_dir = b.fmt("{s}/usr/lib/{s}/28", .{ NDK_SYSROOT, spec.triple_dir });
    const base_lib_dir = b.fmt("{s}/usr/lib/{s}", .{ NDK_SYSROOT, spec.triple_dir });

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
        .strip = false,
        .single_threaded = true,
    });
    lib.root_module.addAnonymousImport("font_regular", .{ .root_source_file = b.path("assets/NotoSans-Regular.ttf") });
    lib.root_module.addAnonymousImport("font_bold", .{ .root_source_file = b.path("assets/NotoSans-Bold.ttf") });
    lib.root_module.addAnonymousImport("font_serif", .{ .root_source_file = b.path("assets/Newsreader-Regular.ttf") });

    lib.setLibCFile(libc_file);
    lib.addIncludePath(b.path("deps"));
    lib.addSystemIncludePath(.{ .cwd_relative = include_dir });
    lib.addSystemIncludePath(.{ .cwd_relative = sys_include_dir });
    lib.addLibraryPath(.{ .cwd_relative = crt_dir });
    lib.addLibraryPath(.{ .cwd_relative = base_lib_dir });

    lib.addCSourceFiles(.{
        .files = &.{"deps/c_impl.c"},
        .flags = &.{ "-std=c99", "-O2", "-fno-sanitize=undefined", "-femulated-tls", "-D__ANDROID_API__=28" },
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
