package dev.bread.velvet

/** Retains the last displayed feature position across attempts in one automatic play request. */
internal class AutoFallbackPosition {
    private var requestedStartSecs = 0.0
    var lastKnownGoodSecs = 0.0
        private set
    val startSecs: Double get() = maxOf(requestedStartSecs, lastKnownGoodSecs)

    fun reset(requestedStartSecs: Double = 0.0) {
        this.requestedStartSecs = requestedStartSecs
        lastKnownGoodSecs = 0.0
    }

    fun observe(positionSecs: Double, durationSecs: Double, firstFrameRendered: Boolean) {
        if (!firstFrameRendered || !positionSecs.isFinite() || positionSecs <= 0.0) return
        // Keep the latest position above the original start floor. A zero after the
        // player fails or clears its timeline must not overwrite a useful sample.
        lastKnownGoodSecs = if (durationSecs.isFinite() && durationSecs > 0.0) {
            positionSecs.coerceAtMost(durationSecs)
        } else {
            positionSecs
        }
    }
}
