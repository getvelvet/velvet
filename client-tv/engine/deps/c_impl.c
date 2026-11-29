// Compiled once into the Velvet engine library (and simulator).
// Provides the C implementations of Nic Barker's Clay v0.14 and (host builds only) stb_truetype.

#define CLAY_IMPLEMENTATION
#include "clay.h"

// Android builds pass -DVELVET_NO_STB_TRUETYPE: glyphs are pre-rasterized on the host at build time
// (src/bake_atlas.zig), so the rasterizer never ships in libvelvet_engine.so.
#ifndef VELVET_NO_STB_TRUETYPE
#include <stddef.h>
#define STB_TRUETYPE_IMPLEMENTATION
#include "stb_truetype.h"
#endif

// ABI-safe flat trampoline for Clay's MeasureText callback across 32-bit ARM EABI (softfp),
// ARM64, and x86_64: avoids small-struct-return (`Clay_Dimensions`) calling-convention
// differences between Clang and Zig on 32-bit `arm-linux-androideabi`.
typedef void (*VelvetMeasureTextFlatFn)(
    const char *chars,
    int32_t len,
    uint16_t font_id,
    uint16_t font_size,
    uint16_t letter_spacing,
    void *user_data,
    float *out_w,
    float *out_h
);

// The function pointer is static code (never freed). The per-UI bridge pointer travels in Clay's per-context
// `measureTextUserData`, so a destroyed Clay context/UI can never leave a dangling global behind.
static VelvetMeasureTextFlatFn g_velvet_measure_fn = NULL;

static Clay_Dimensions velvet_clay_measure_trampoline(
    Clay_StringSlice text,
    Clay_TextElementConfig *config,
    void *userData
) {
    Clay_Dimensions dims = { 0.0f, 20.0f };
    if (g_velvet_measure_fn != NULL && userData != NULL) {
        uint16_t fid = config ? config->fontId : 0;
        uint16_t fsz = config ? config->fontSize : 20;
        uint16_t lsp = config ? config->letterSpacing : 0;
        g_velvet_measure_fn(
            text.chars,
            text.length,
            fid,
            fsz,
            lsp,
            userData,
            &dims.width,
            &dims.height
        );
    }
    return dims;
}

// Must be called with the target Clay context current.
void velvet_clay_set_measure_text_flat(VelvetMeasureTextFlatFn fn, void *user_data) {
    g_velvet_measure_fn = fn;
    Clay_SetMeasureTextFunction(velvet_clay_measure_trampoline, user_data);
}

// Detaches the current Clay context (if it is `ctx`) before its arena is freed.
void velvet_clay_release_context(void *ctx) {
    if (ctx != NULL && Clay_GetCurrentContext() == (Clay_Context *)ctx) {
        Clay_SetCurrentContext(NULL);
    }
}

// Read the layout high-water mark in the headless simulator without exposing Clay internals to Zig.
int32_t velvet_clay_element_count(void) {
    return Clay_GetCurrentContext()->layoutElements.length;
}
