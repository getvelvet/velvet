#include <stddef.h>

/* Bind the stack-only Goose functions directly. The standard Goose export
   wrappers keep global entry state and require calls on the init thread. */
#define gs_abort velvet_goose_bounds_abort
#define gs_idxfail velvet_goose_index_abort
#include "../generated/ranker_goose.c"

void gs_abort(int err, const char *file, int line) {
    fprintf(stderr, "Velvet Goose bounds check %d at %s:%d\n", err, file, line);
    abort();
}

void gs_idxfail(int64_t pos, int64_t len, const char *file, int line) {
    fprintf(stderr, "Velvet Goose index %lld outside length %lld at %s:%d\n",
            (long long)pos, (long long)len, file, line);
    abort();
}

/* A naturally aligned C struct keeps Goose's packed layout out of Rust FFI. */
struct velvet_release {
    uint16_t height;
    uint8_t codec, hdr, audio, channels, source, dv_profile, flags;
};

_Static_assert(sizeof(struct velvet_release) == 10, "velvet_release ABI size");
_Static_assert(offsetof(struct velvet_release, dv_profile) == 7, "velvet_release profile offset");
_Static_assert(offsetof(struct velvet_release, flags) == 8, "velvet_release flags offset");

void velvet_kernel_parse(const uint8_t *title, int64_t title_len,
                         const uint8_t *filename, int64_t filename_len,
                         struct velvet_release *out) {
    /* The generated functions accept void*, even for Goose const slices. */
    Release_g parsed = velvet_parse_g((void *)title, title_len, (void *)filename, filename_len);
    *out = (struct velvet_release){
        parsed.height_g, parsed.codec_g, parsed.hdr_g, parsed.audio_g,
        parsed.channels_g, parsed.source_g, parsed.dv_profile_g, parsed.flags_g,
    };
}

int32_t velvet_kernel_score(const struct velvet_release *parsed, uint64_t size_bytes,
                            uint32_t seeders, uint32_t duration_secs, uint16_t max_height,
                            uint16_t max_bitrate, uint8_t output, uint8_t flags, uint8_t *badge) {
    Release_g release = {
        parsed->height, parsed->codec, parsed->hdr, parsed->audio,
        parsed->channels, parsed->source, parsed->dv_profile, parsed->flags,
    };
    Scored_g scored = velvet_score_g(&release, size_bytes, seeders, duration_secs, max_height,
                                     max_bitrate, output, flags);
    *badge = scored.badge_g;
    return scored.score_g;
}
