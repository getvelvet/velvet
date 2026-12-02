package dev.bread.velvet

import java.util.Locale

/**
 * Picture › Fit / Fill, remembered per film (its media id) or per series (an episode's
 * context carries the series id), in memory for this app run: a scope film stays filled
 * across a pause-and-resume and every episode of a show keeps the choice. Pure JVM.
 */
class VideoFitMemory {
    private val fills = HashMap<String, Boolean>()

    fun isFill(mediaId: String?): Boolean = key(mediaId)?.let { fills[it] } ?: false

    fun remember(mediaId: String?, fill: Boolean) {
        val k = key(mediaId) ?: return
        if (fill) fills[k] = true else fills.remove(k)
    }

    companion object {
        private fun key(mediaId: String?): String? =
            mediaId?.trim()?.takeIf { it.isNotEmpty() }?.let(MediaIds::normalize)

        /** `nativeSetVideoGeometryJson` payload; aspect 0 = unknown / nothing playing. */
        fun geometryJson(aspect: Float, fill: Boolean): String {
            val a = if (aspect.isFinite() && aspect > 0f) aspect else 0f
            return String.format(Locale.US, "{\"aspect\":%.4f,\"fit\":\"%s\"}", a, if (fill) "fill" else "fit")
        }
    }
}
