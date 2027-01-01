@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.content.Context
import android.media.MediaCodecInfo.CodecProfileLevel
import android.media.MediaFormat
import android.os.Handler
import androidx.media3.common.C
import androidx.media3.common.Format
import androidx.media3.common.MimeTypes
import androidx.media3.common.util.CodecSpecificDataUtil
import androidx.media3.container.NalUnitUtil
import androidx.media3.exoplayer.DecoderReuseEvaluation
import androidx.media3.exoplayer.DecoderReuseEvaluation.DISCARD_REASON_WORKAROUND
import androidx.media3.exoplayer.DecoderReuseEvaluation.REUSE_RESULT_NO
import androidx.media3.exoplayer.DefaultRenderersFactory
import androidx.media3.exoplayer.FormatHolder
import androidx.media3.exoplayer.RendererCapabilities
import androidx.media3.exoplayer.mediacodec.MediaCodecAdapter
import androidx.media3.exoplayer.mediacodec.MediaCodecInfo
import androidx.media3.exoplayer.mediacodec.MediaCodecSelector
import androidx.media3.exoplayer.video.MediaCodecVideoRenderer
import androidx.media3.exoplayer.video.VideoRendererEventListener
import java.nio.ByteBuffer

// A positive delay presents video earlier relative to audio. Keep the source timestamps,
// audio master clock (PCM or encoded HDMI) and cadence probe unchanged. The first frame
// after a stream change must reach the stream start before the player clock can advance.
internal fun videoReleasePositionUs(positionUs: Long, audioDelayMs: Int, ready: Boolean = true): Long =
    if (ready) positionUs + audioDelay(audioDelayMs) * 1_000L else positionUs

// A configured lead can make on-time video look up to 500 ms late. Keep normal frame
// catch-up, but only flush to a keyframe for real lateness beyond that lead.
internal fun keyframeEarlyUs(earlyUs: Long, audioDelayMs: Int): Long =
    earlyUs + audioDelay(audioDelayMs).coerceAtLeast(0) * 1_000L

/**
 * Pure Dolby Vision base-layer compatibility rules shared between the MKV extractor seam and
 * [VelvetVideoRenderer]. Mirrors `crates/velvet-brain/src/preflight/codec.rs::parse_dovi`.
 */
internal object DolbyVisionCompat {
    private const val MKV_CODEC_ID_HEVC = "V_MPEGH/ISO/HEVC"

    /** Parsed `dvcC` / `dvvC` Dolby Vision decoder configuration record. */
    data class DoviConfig(
        val profile: Int,
        val rpuPresent: Boolean,
        val elPresent: Boolean,
        val blPresent: Boolean,
        val blCompatId: Int,
    )

    /** Parses a raw `dvcC` / `dvvC` configuration record, or returns null when malformed. */
    fun parseDoviConfig(record: ByteArray?): DoviConfig? {
        if (record == null || record.size < 4) return null
        val b2 = record[2].toInt() and 0xFF
        val b3 = record[3].toInt() and 0xFF
        val rpuPresent = (b3 and 0x04) != 0
        val elPresent = (b3 and 0x02) != 0
        val blPresent = (b3 and 0x01) != 0
        if (!(rpuPresent || elPresent || blPresent)) return null
        val blCompatId = if (record.size >= 5) (record[4].toInt() and 0xFF) ushr 4 else 0
        return DoviConfig(
            profile = b2 ushr 1,
            rpuPresent = rpuPresent,
            elPresent = elPresent,
            blPresent = blPresent,
            blCompatId = blCompatId,
        )
    }

    /**
     * True when [config] carries a backward-compatible HEVC base layer:
     * - Profile 8 with compatibility ID 1 (HDR10), 2 (SDR), or 4 (HLG)
     * - Profile 7 with compatibility ID 6 (UHD Blu-ray HDR10 base layer)
     *
     * Profile 5 (IPTPQc2, compat 0), missing base layers, and unknown profiles return false.
     */
    fun hasCompatibleHevcBase(config: DoviConfig?): Boolean {
        if (config == null || !config.blPresent) return false
        return when (config.profile) {
            8 -> config.blCompatId == 1 || config.blCompatId == 2 || config.blCompatId == 4
            7 -> config.blCompatId == 6
            else -> false
        }
    }

    /**
     * Returns the parsed [DoviConfig] when [MatroskaExtractor] should skip Dolby Vision track
     * promotion and initialize the underlying HEVC track directly from `CodecPrivate`, or null
     * when the track should keep its original signaling.
     */
    fun suppressedMkvDoviConfig(
        codecId: String?,
        doviBytes: ByteArray?,
        allowDolbyVision: Boolean,
    ): DoviConfig? {
        if (allowDolbyVision || codecId != MKV_CODEC_ID_HEVC) return null
        val config = parseDoviConfig(doviBytes) ?: return null
        return config.takeIf(::hasCompatibleHevcBase)
    }

    /** Convenience boolean wrapper around [suppressedMkvDoviConfig]. */
    fun shouldSuppressMkvDolbyVision(
        codecId: String?,
        doviBytes: ByteArray?,
        allowDolbyVision: Boolean,
    ): Boolean = suppressedMkvDoviConfig(codecId, doviBytes, allowDolbyVision) != null

    /**
     * True for a Matroska/WebM track that is still `video/dolby-vision` while DV is disallowed.
     *
     * Extraction already turned every MKV track with a verified compatible base layer into
     * `video/hevc` ([suppressedMkvDoviConfig]), so what is left has no base layer, an unknown
     * compatibility ID or an unreadable record. The profile alone must not send it to HEVC, here
     * or through Media3's own Profile 8 fallback (`MediaCodecUtil.getAlternativeCodecMimeType`).
     */
    fun isResidualMatroskaDolbyVision(format: Format, allowDolbyVision: Boolean): Boolean =
        !allowDolbyVision &&
            format.sampleMimeType == MimeTypes.VIDEO_DOLBY_VISION &&
            MimeTypes.isMatroska(format.containerMimeType)

    /**
     * Rewrites non-MKV (MP4/HLS) Dolby Vision Profile 7/8 tracks to `video/hevc` when DV decoding
     * is disallowed, preserving CSD and color metadata. Profile 5 and other profiles stay untouched
     * so P5 fails cleanly instead of producing broken colors, and so do Matroska tracks
     * ([isResidualMatroskaDolbyVision]).
     */
    fun rewriteFormatForBaseLayer(format: Format, allowDolbyVision: Boolean): Format {
        if (allowDolbyVision || format.sampleMimeType != MimeTypes.VIDEO_DOLBY_VISION) return format
        if (isResidualMatroskaDolbyVision(format, allowDolbyVision)) return format
        if (!isProfile7Or8(format)) return format
        val baseCodecs = runCatching {
            NalUnitUtil.getH265BaseLayerCodecsString(format.initializationData)
        }.getOrNull()
        return format.buildUpon()
            .setSampleMimeType(MimeTypes.VIDEO_H265)
            .setCodecs(baseCodecs)
            .build()
    }

    internal fun isProfile7Or8(format: Format): Boolean {
        val profile = runCatching {
            CodecSpecificDataUtil.getCodecProfileAndLevel(format)?.first
        }.getOrNull()
        if (profile != null) {
            return profile == CodecProfileLevel.DolbyVisionProfileDvheDtb ||
                profile == CodecProfileLevel.DolbyVisionProfileDvheSt
        }
        val codecs = format.codecs?.lowercase() ?: return false
        return codecs.startsWith("dvhe.07.") ||
            codecs.startsWith("dvh1.07.") ||
            codecs.startsWith("dvhe.08.") ||
            codecs.startsWith("dvh1.08.")
    }
}

/**
 * Wraps [MediaCodecSelector] so `video/dolby-vision` decoders are hidden whenever Dolby Vision is
 * disallowed. Compatible P7/P8 tracks are already normalized to `video/hevc`; P5 has no fallback
 * MIME and surfaces cleanly as unsupported instead of opening a broken DV decoder.
 */
internal class VelvetVideoCodecSelector(
    private val delegate: MediaCodecSelector,
    private val allowDolbyVision: () -> Boolean,
) : MediaCodecSelector {
    override fun getDecoderInfos(
        mimeType: String,
        requiresSecureDecoder: Boolean,
        requiresTunnelingDecoder: Boolean,
    ): MutableList<MediaCodecInfo> {
        if (!allowDolbyVision() && MimeTypes.VIDEO_DOLBY_VISION == mimeType) {
            return mutableListOf()
        }
        return delegate.getDecoderInfos(mimeType, requiresSecureDecoder, requiresTunnelingDecoder)
    }
}

/**
 * Stock [MediaCodecVideoRenderer] with three targeted guards for Dolby Vision fallback:
 * 1. When [allowDolbyVision] is false, rewrites non-MKV DV P7/P8 formats to `video/hevc` and
 *    refuses MKV tracks extraction left as DV. [VelvetVideoCodecSelector] sees only a MIME type,
 *    so the container check has to live here.
 * 2. Avoids leaking Dolby Vision `MediaFormat.KEY_PROFILE` onto base-layer HEVC/AVC/AV1 decoders
 *    (Media3 1.9.5 checks `format.sampleMimeType` instead of `codecMimeType`, and
 *    `MediaFormat.removeKey()` does not exist before API 29). Vendor DV decoders under aliases
 *    such as `video/hevcdv` still need the profile.
 * 3. Refuses to reuse a `video/dolby-vision` codec after [allowDolbyVision] flips to false.
 */
internal open class VelvetVideoRenderer(
    builder: Builder,
    private val allowDolbyVision: () -> Boolean,
    private val audioDelayMs: () -> Int = { 0 },
) : MediaCodecVideoRenderer(builder) {
    // Media3 1.9.5 compares PTS to positionUs in VideoFrameReleaseControl on our direct
    // Surface path. Apply the offset here only, after codec input and seek bookkeeping.
    override fun processOutputBuffer(
        positionUs: Long,
        elapsedRealtimeUs: Long,
        codec: MediaCodecAdapter?,
        buffer: ByteBuffer?,
        bufferIndex: Int,
        bufferFlags: Int,
        sampleCount: Int,
        bufferPresentationTimeUs: Long,
        isDecodeOnlyBuffer: Boolean,
        isLastBuffer: Boolean,
        format: Format,
    ): Boolean = super.processOutputBuffer(
        videoReleasePositionUs(positionUs, audioDelayMs(), isReady), elapsedRealtimeUs, codec, buffer,
        bufferIndex, bufferFlags, sampleCount, bufferPresentationTimeUs, isDecodeOnlyBuffer,
        isLastBuffer, format,
    )

    override fun shouldDropBuffersToKeyframe(earlyUs: Long, elapsedRealtimeUs: Long, isLastBuffer: Boolean): Boolean =
        super.shouldDropBuffersToKeyframe(keyframeEarlyUs(earlyUs, audioDelayMs()), elapsedRealtimeUs, isLastBuffer)

    override fun supportsFormat(mediaCodecSelector: MediaCodecSelector, format: Format): Int {
        val allowDv = allowDolbyVision()
        if (DolbyVisionCompat.isResidualMatroskaDolbyVision(format, allowDv)) {
            return RendererCapabilities.create(C.FORMAT_UNSUPPORTED_SUBTYPE)
        }
        return super.supportsFormat(
            mediaCodecSelector,
            DolbyVisionCompat.rewriteFormatForBaseLayer(format, allowDv),
        )
    }

    override fun getDecoderInfos(
        mediaCodecSelector: MediaCodecSelector,
        format: Format,
        requiresSecureDecoder: Boolean,
    ): List<MediaCodecInfo> =
        if (DolbyVisionCompat.isResidualMatroskaDolbyVision(format, allowDolbyVision())) {
            emptyList()
        } else {
            super.getDecoderInfos(mediaCodecSelector, format, requiresSecureDecoder)
        }

    override fun onInputFormatChanged(formatHolder: FormatHolder): DecoderReuseEvaluation? {
        formatHolder.format = formatHolder.format?.let {
            DolbyVisionCompat.rewriteFormatForBaseLayer(it, allowDolbyVision())
        }
        return super.onInputFormatChanged(formatHolder)
    }

    override fun getMediaFormat(
        format: Format,
        codecMimeType: String,
        codecMaxValues: CodecMaxValues,
        codecOperatingRate: Float,
        deviceNeedsNoPostProcessWorkaround: Boolean,
        tunnelingAudioSessionId: Int,
    ): MediaFormat {
        val sanitizedFormat = if (
            MimeTypes.VIDEO_DOLBY_VISION == format.sampleMimeType &&
            codecMimeType in BASE_LAYER_MIME_TYPES
        ) {
            format.buildUpon().setSampleMimeType(codecMimeType).build()
        } else {
            format
        }
        return super.getMediaFormat(
            sanitizedFormat,
            codecMimeType,
            codecMaxValues,
            codecOperatingRate,
            deviceNeedsNoPostProcessWorkaround,
            tunnelingAudioSessionId,
        )
    }

    override fun canReuseCodec(
        codecInfo: MediaCodecInfo,
        oldFormat: Format,
        newFormat: Format,
    ): DecoderReuseEvaluation {
        if (!allowDolbyVision() && MimeTypes.VIDEO_DOLBY_VISION == codecInfo.mimeType) {
            return DecoderReuseEvaluation(
                codecInfo.name,
                oldFormat,
                newFormat,
                REUSE_RESULT_NO,
                DISCARD_REASON_WORKAROUND,
            )
        }
        return super.canReuseCodec(codecInfo, oldFormat, newFormat)
    }

    companion object {
        private val BASE_LAYER_MIME_TYPES =
            setOf(MimeTypes.VIDEO_H265, MimeTypes.VIDEO_H264, MimeTypes.VIDEO_AV1)

        fun create(
            context: Context,
            codecAdapterFactory: MediaCodecAdapter.Factory,
            mediaCodecSelector: MediaCodecSelector,
            allowedVideoJoiningTimeMs: Long,
            enableDecoderFallback: Boolean,
            eventHandler: Handler,
            eventListener: VideoRendererEventListener,
            allowDolbyVision: () -> Boolean,
            audioDelayMs: () -> Int,
        ): VelvetVideoRenderer {
            val selector = VelvetVideoCodecSelector(mediaCodecSelector, allowDolbyVision)
            val builder = Builder(context)
                .setCodecAdapterFactory(codecAdapterFactory)
                .setMediaCodecSelector(selector)
                .setAllowedJoiningTimeMs(allowedVideoJoiningTimeMs)
                .setEnableDecoderFallback(enableDecoderFallback)
                .setEventHandler(eventHandler)
                .setEventListener(eventListener)
                .setMaxDroppedFramesToNotify(DefaultRenderersFactory.MAX_DROPPED_VIDEO_FRAME_COUNT_TO_NOTIFY)
            return VelvetVideoRenderer(builder, allowDolbyVision, audioDelayMs)
        }
    }
}
