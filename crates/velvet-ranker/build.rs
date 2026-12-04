fn main() {
    println!("cargo:rerun-if-changed=goose/kernel.c");
    println!("cargo:rerun-if-changed=generated/ranker_goose.c");

    let mut build = cc::Build::new();
    build
        .file("goose/kernel.c")
        // Keep the native hot path optimized in debug Cargo builds as well.
        .opt_level(2);

    if build.get_compiler().is_like_msvc() {
        // C11 enables `_Static_assert` on cl.exe; suppress noisy generated-code warnings.
        build
            .std("c11")
            .flag("/wd4101")
            .flag("/wd4102")
            .flag("/wd4189")
            .flag("/wd4505")
            .flag("/wd4996");
    } else {
        // The compiler emits shared helpers and unreferenced branch labels.
        build
            .flag_if_supported("-Wno-unused-function")
            .flag_if_supported("-Wno-unused-label")
            .flag_if_supported("-Wno-unused-variable")
            // Goose string literals are length-prefixed by their slice.
            .flag_if_supported("-Wno-unterminated-string-initialization");
    }

    build.compile("velvet_ranker_goose");
}
