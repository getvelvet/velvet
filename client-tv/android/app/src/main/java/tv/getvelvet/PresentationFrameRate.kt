package tv.getvelvet

/**
 * One playback-thread window of rendered PTS, in display order. MKV timestamps often have
 * millisecond precision, so the median of 41 and 42 ms deltas would miss both film rates.
 * A constant cadence must fit every timestamp with one common rounding phase. Wait for
 * enough drift to distinguish e.g. 24 from 24000/1001 before making a display request.
 */
internal class PresentationFrameRate {
    private val times = LongArray(49)
    private var count = 0
    private var millisecondTicks = true
    private var published = false

    /** Returns a stable TV cadence once, or null while ambiguous or variable. */
    fun sample(timeUs: Long): Float? {
        if (published) return null
        if (count > 0) {
            val delta = timeUs - times[count - 1]
            if (delta !in 4_000L..100_000L) count = 0
            if (delta % 1_000L != 0L) millisecondTicks = false
        }
        if (count == 0) millisecondTicks = true
        times[count++] = timeUs
        if (count < 17) return null

        val toleranceUs = if (millisecondTicks) 1_000.0 else 100.0
        var match = 0.0
        for (rate in rates) {
            var min = 0.0
            var max = 0.0
            for (i in 1 until count) {
                val drift = (times[i] - times[0]) - i * 1_000_000.0 / rate
                min = minOf(min, drift)
                max = maxOf(max, drift)
                if (max - min >= toleranceUs) break
            }
            if (max - min >= toleranceUs) continue
            if (match != 0.0) {
                if (count == times.size) count = 0
                return null
            }
            match = rate
        }
        if (match == 0.0) {
            count = 0
            return null
        }
        published = true
        return match.toFloat()
    }

    private companion object {
        val rates = doubleArrayOf(
            24_000.0 / 1001, 24.0, 25.0, 30_000.0 / 1001, 30.0,
            48_000.0 / 1001, 48.0, 50.0, 60_000.0 / 1001, 60.0,
            100.0, 120_000.0 / 1001, 120.0,
        )
    }
}
