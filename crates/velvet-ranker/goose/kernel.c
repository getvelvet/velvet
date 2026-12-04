#include <stddef.h>

#if defined(__GNUC__) || defined(__clang__)
#define VELVET_UNLIKELY(x) __builtin_expect(!!(x), 0)
#else
#define VELVET_UNLIKELY(x) (x)
#endif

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

/* Naturally aligned C structs keep Goose's packed layout out of Rust FFI. */
struct velvet_release {
    uint16_t height;
    uint16_t tags;
    uint8_t codec, hdr, audio, channels, source, dv_profile, flags, bit_depth, revision, pad;
};

_Static_assert(sizeof(struct velvet_release) == 14, "velvet_release ABI size");
_Static_assert(offsetof(struct velvet_release, dv_profile) == 9, "velvet_release profile offset");
_Static_assert(offsetof(struct velvet_release, revision) == 12, "velvet_release revision offset");

static Release_g velvet_release_in(const struct velvet_release *r) {
    Release_g release = {
        r->height, r->codec, r->hdr, r->audio, r->channels, r->source, r->dv_profile, r->flags,
        r->bit_depth, r->revision, r->tags,
    };
    return release;
}

struct velvet_truth {
    uint64_t size_bytes;
    uint32_t duration_secs;
    uint32_t flags;
    uint16_t height, audio_mask;
    uint8_t codec, bit_depth, hdr, dv_profile, dv_bl_compat, container, optical_channels, best_channels;
    uint8_t lossless_channels, pad;
    uint16_t stereo_mask;
    uint64_t codec_channels;
    uint16_t default_mask, pad2[3];
};

struct velvet_caps {
    uint32_t flags;
    uint16_t max_height, max_bitrate;
    uint8_t output, pad[3];
};

struct velvet_room {
    uint32_t duration_secs;
    uint8_t domain, audio_mode, pad[2];
};

struct velvet_signals {
    uint8_t flags, identity, lang_fit, curation, plays_ok, decoder_fails, pad[2];
};

struct velvet_score_v2 {
    uint64_t key;
    uint32_t veto, why;
};

_Static_assert(sizeof(struct velvet_truth) == 48, "velvet_truth ABI size");
_Static_assert(offsetof(struct velvet_truth, default_mask) == 40, "velvet_truth default offset");
_Static_assert(offsetof(struct velvet_truth, codec_channels) == 32, "velvet_truth codec channels offset");
_Static_assert(offsetof(struct velvet_truth, best_channels) == 27, "velvet_truth channels offset");
_Static_assert(offsetof(struct velvet_truth, lossless_channels) == 28, "velvet_truth lossless offset");
_Static_assert(offsetof(struct velvet_truth, stereo_mask) == 30, "velvet_truth stereo offset");
_Static_assert(sizeof(struct velvet_caps) == 12, "velvet_caps ABI size");
_Static_assert(sizeof(struct velvet_room) == 8, "velvet_room ABI size");
_Static_assert(sizeof(struct velvet_signals) == 8, "velvet_signals ABI size");
_Static_assert(sizeof(struct velvet_score_v2) == 16, "velvet_score_v2 ABI size");

void velvet_kernel_parse(const uint8_t *title, int64_t title_len,
                         const uint8_t *filename, int64_t filename_len,
                         struct velvet_release *out) {
    /* The generated functions accept void*, even for Goose const slices. */
    Release_g parsed = velvet_parse_g((void *)title, title_len, (void *)filename, filename_len);
    *out = (struct velvet_release){
        parsed.height_g, parsed.tags_g, parsed.codec_g, parsed.hdr_g, parsed.audio_g,
        parsed.channels_g, parsed.source_g, parsed.dv_profile_g, parsed.flags_g,
        parsed.bit_depth_g, parsed.revision_g, 0,
    };
}

int32_t velvet_kernel_score(const struct velvet_release *parsed, uint64_t size_bytes,
                            uint32_t seeders, uint32_t duration_secs, uint16_t max_height,
                            uint16_t max_bitrate, uint8_t output, uint8_t flags, uint8_t *badge) {
    Release_g release = velvet_release_in(parsed);
    Scored_g scored = velvet_score_g(&release, size_bytes, seeders, duration_secs, max_height,
                                     max_bitrate, output, flags);
    *badge = scored.badge_g;
    return scored.score_g;
}

static GS_NOINLINE void velvet_kernel_score_v2_verified(
    const struct velvet_release *parsed, const struct velvet_truth *t,
    const struct velvet_caps *c, const struct velvet_room *r,
    const struct velvet_signals *s, uint64_t size_bytes, uint32_t seeders,
    struct velvet_score_v2 *out) {
    Release_g release = velvet_release_in(parsed);
    Truth_g truth = {
        t->size_bytes, t->duration_secs, t->flags, t->height, t->audio_mask, t->codec,
        t->bit_depth, t->hdr, t->dv_profile, t->dv_bl_compat, t->container,
        t->optical_channels, t->best_channels, t->lossless_channels, t->stereo_mask,
        t->codec_channels, t->default_mask,
    };
    Caps_g caps = { c->flags, c->max_height, c->max_bitrate, c->output };
    Room_g room = { r->duration_secs, r->domain, r->audio_mode };
    Signals_g signals = {
        s->flags, s->identity, s->lang_fit, s->curation, s->plays_ok, s->decoder_fails,
    };
    ScoreV2_g scored = velvet_score_v2_g(&release, &truth, &caps, &room, &signals, size_bytes, seeders);
    *out = (struct velvet_score_v2){ scored.key_g, scored.veto_g, scored.why_g };
}

struct velvet_score_v2 velvet_kernel_score_v2_name(
    const struct velvet_release *parsed, const struct velvet_caps *c,
    const struct velvet_room *r, const struct velvet_signals *s,
    uint64_t size_bytes, uint32_t seeders) {
    Release_g release = velvet_release_in(parsed);
    Caps_g caps = { c->flags, c->max_height, c->max_bitrate, c->output };
    Room_g room = { r->duration_secs, r->domain, r->audio_mode };
    Signals_g signals = {
        s->flags, s->identity, s->lang_fit, s->curation, s->plays_ok, s->decoder_fails,
    };
    ScoreV2_g scored = velvet_score_v2_name_g(&release, &caps, &room, &signals, size_bytes, seeders);
    return (struct velvet_score_v2){ scored.key_g, scored.veto_g, scored.why_g };
}

void velvet_kernel_score_v2(const struct velvet_release *parsed, const struct velvet_truth *t,
                            const struct velvet_caps *c, const struct velvet_room *r,
                            const struct velvet_signals *s, uint64_t size_bytes, uint32_t seeders,
                            struct velvet_score_v2 *out) {
    if (VELVET_UNLIKELY((t->flags & 1u) != 0)) {
        velvet_kernel_score_v2_verified(parsed, t, c, r, s, size_bytes, seeders, out);
        return;
    }
    *out = velvet_kernel_score_v2_name(parsed, c, r, s, size_bytes, seeders);
}
