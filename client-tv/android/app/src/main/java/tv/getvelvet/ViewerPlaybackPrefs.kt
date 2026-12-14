package tv.getvelvet

import org.json.JSONObject

/**
 * Brain-owned fields of `/playback/prefs`. Keep the active viewer's copy in memory. The TV's
 * hardware, display and motion options remain device-wide and are never included in a patch.
 */
internal class ViewerPlaybackPrefs(playback: PlaybackSettings, captions: CaptionSettings, private val guest: Boolean) {
    private val confirmed = playbackFields(playback).apply { merge(captionFields(captions)) }
    private val values = JSONObject().apply { merge(confirmed) }
    private var revision = -1L
    private var queued = JSONObject()
    private var sending: JSONObject? = null
    private var confirmedAudio: AudioLanguagePref? = null
    private val serverSupportedKeys = mutableSetOf<String>()
    val deviceAudioConfirmed get() = confirmedAudio == AudioLanguagePref.DEVICE_DEFAULT &&
        values.str("audio_lang") == AudioLanguagePref.DEVICE_DEFAULT.wire
    val effectiveLanguages get() = values.str("audio_lang") to values.str("subtitle_lang")
    val hasReply get() = revision >= 0
    fun isServerSupported(key: String): Boolean = key in serverSupportedKeys

    fun playback(device: PlaybackSettings): PlaybackSettings = device.copy(
        audioLang = AudioLanguagePref.fromWire(values.str("audio_lang")) ?: AudioLanguagePref.ORIGINAL,
        volumeLeveling = values.optBoolean("volume_leveling"),
        seekStep = SeekStep.fromSecs(values.intOrNull("seek_step_secs")) ?: SeekStep.DEFAULT,
        autoPlayNext = values.optBoolean("auto_play_next", true),
        skipSegments = SkipSegmentsMode.fromWire(values.str("skip_segments")),
        chaptersEnabled = values.optBoolean("chapters"),
        blurUnwatchedEpisodes = values.optBoolean("blur_unwatched_episodes"),
    )

    fun captions(reducedMotion: Boolean): CaptionSettings = CaptionSettings(
        defaultMode = SubtitleDefaultMode.fromWire(values.str("subtitle_default")) ?: SubtitleDefaultMode.ON,
        language = SubtitleLanguagePref.fromWire(values.str("subtitle_lang")) ?: SubtitleLanguagePref.DEVICE_DEFAULT,
        style = CaptionStyle.fromWire(values.str("subtitle_style")) ?: CaptionStyle.MINIMAL,
        color = CaptionColor.fromWire(values.str("subtitle_color")) ?: CaptionColor.WHITE,
        size = CaptionSize.fromWire(values.str("subtitle_size")) ?: CaptionSize.DEFAULT,
        opacity = CaptionOpacity.fromWire(values.str("subtitle_opacity")) ?: CaptionOpacity.DEFAULT,
        position = CaptionPosition.fromWire(values.str("subtitle_position")) ?: CaptionPosition.DEFAULT,
        streamStyling = StreamStyling.fromWire(values.str("subtitle_stream_styling")) ?: StreamStyling.VELVET,
        speakerSfxStyling = values.optBoolean("subtitle_speaker_sfx", true),
        translateForeign = values.optBoolean("subtitle_translate_foreign", true),
        reducedMotion = reducedMotion,
    )

    fun change(settings: PlaybackSettings) = edit(playbackFields(settings))
    fun change(settings: CaptionSettings) = edit(captionFields(settings))

    private fun edit(fields: JSONObject) {
        for (key in fields.keys()) {
            val value = fields.get(key)
            if (value == values.opt(key)) continue
            values.put(key, value)
            if (revision >= 0 && key !in serverSupportedKeys) {
                // Older profile-aware Brains ignore newer fields in POST /playback/prefs.
                // Keep the local confirmed copy aligned so reconcile() never snaps it back.
                confirmed.put(key, value)
            }
            queued.put(key, value)
        }
    }

    /** At most one write on the wire. Merge rapid remote-control repeats by field. */
    fun nextPatch(): JSONObject? {
        if (guest || sending != null || queued.length() == 0) return null
        val patch = queued
        queued = JSONObject()
        sending = patch
        return patch
    }

    fun finish(patch: JSONObject, reply: JSONObject?) {
        if (sending !== patch) return
        sending = null
        if (reply != null) {
            adopt(reply)
            if (revision >= 0) {
                for (key in patch.keys()) {
                    if (key !in serverSupportedKeys && confirmed.has(key)) {
                        confirmed.put(key, patch.get(key))
                    }
                }
            }
        }
        reconcile()
    }

    /** A slower HTTP reply must not undo a newer broadcast or a local change awaiting its POST. */
    fun adopt(reply: JSONObject) {
        val rev = reply.optLong("rev", -1L)
        if (rev < 0 || rev < revision) return
        revision = rev
        if (!reply.isNull("audio_lang")) confirmedAudio = AudioLanguagePref.fromWire(reply.str("audio_lang"))
        for (key in confirmed.keys()) {
            if (!reply.isNull(key)) {
                serverSupportedKeys.add(key)
                confirmed.put(key, reply.get(key))
            }
        }
        reconcile()
    }

    private fun reconcile() {
        values.merge(confirmed)
        sending?.let { values.merge(it) }
        values.merge(queued)
    }

    private fun JSONObject.merge(other: JSONObject) {
        for (key in other.keys()) put(key, other.get(key))
    }

    private fun playbackFields(p: PlaybackSettings) = JSONObject()
        .put("audio_lang", p.audioLang.wire)
        .put("volume_leveling", p.volumeLeveling)
        .put("seek_step_secs", p.seekStep.secs)
        .put("auto_play_next", p.autoPlayNext)
        .put("skip_segments", p.skipSegments.wire)
        .put("chapters", p.chaptersEnabled)
        .put("blur_unwatched_episodes", p.blurUnwatchedEpisodes)

    private fun captionFields(c: CaptionSettings) = JSONObject()
        .put("subtitle_default", c.defaultMode.wire)
        .put("subtitle_lang", c.language.wire)
        .put("subtitle_translate_foreign", c.translateForeign)
        .put("subtitle_style", c.style.wire)
        .put("subtitle_color", c.color.wire)
        .put("subtitle_opacity", c.opacity.wire)
        .put("subtitle_size", c.size.wire)
        .put("subtitle_position", c.position.wire)
        .put("subtitle_stream_styling", c.streamStyling.wire)
        .put("subtitle_speaker_sfx", c.speakerSfxStyling)

    companion object {
        const val BLUR_FIELD = "blur_unwatched_episodes"
        private const val BLUR_FALLBACK_PREFIX = "blur_unwatched_episodes_fallback_"

        /**
         * Viewer-scoped local fallback key for older profile-aware Brains that omit
         * `blur_unwatched_episodes`. Returns null for Guest, temporary `viewer:*`, or pre-profiles scopes.
         */
        fun blurFallbackPrefKey(scope: ViewerScope?): String? {
            if (scope == null || !scope.hasStoredProfile) return null
            val cacheKey = scope.cacheKey ?: return null
            return "$BLUR_FALLBACK_PREFIX$cacheKey"
        }
    }
}
