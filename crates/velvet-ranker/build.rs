fn main() {
    println!("cargo:rerun-if-changed=goose/kernel.c");
    println!("cargo:rerun-if-changed=generated/ranker_goose.c");

    cc::Build::new()
        .file("goose/kernel.c")
        // Keep the native hot path optimized in debug Cargo builds as well.
        .opt_level(2)
        // The compiler emits shared helpers and unreferenced branch labels.
        .flag_if_supported("-Wno-unused-function")
        .flag_if_supported("-Wno-unused-label")
        .flag_if_supported("-Wno-unused-variable")
        // Goose string literals are length-prefixed by their slice.
        .flag_if_supported("-Wno-unterminated-string-initialization")
        .compile("velvet_ranker_goose");
}
