// Compiled once into the Velvet engine library (and simulator).
// Provides the C implementations of Nic Barker's Clay v0.14 and stb_truetype.

#define CLAY_IMPLEMENTATION
#include "clay.h"

#include <stddef.h>
#define STB_TRUETYPE_IMPLEMENTATION
#include "stb_truetype.h"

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

static VelvetMeasureTextFlatFn g_velvet_measure_fn = NULL;
static void *g_velvet_measure_ud = NULL;

static Clay_Dimensions velvet_clay_measure_trampoline(
    Clay_StringSlice text,
    Clay_TextElementConfig *config,
    void *userData
) {
    Clay_Dimensions dims = { 0.0f, 20.0f };
    (void)userData;
    if (g_velvet_measure_fn != NULL) {
        uint16_t fid = config ? config->fontId : 0;
        uint16_t fsz = config ? config->fontSize : 20;
        uint16_t lsp = config ? config->letterSpacing : 0;
        g_velvet_measure_fn(
            text.chars,
            text.length,
            fid,
            fsz,
            lsp,
            g_velvet_measure_ud,
            &dims.width,
            &dims.height
        );
    }
    return dims;
}

void velvet_clay_set_measure_text_flat(VelvetMeasureTextFlatFn fn, void *user_data) {
    g_velvet_measure_fn = fn;
    g_velvet_measure_ud = user_data;
    Clay_SetMeasureTextFunction(velvet_clay_measure_trampoline, NULL);
}
