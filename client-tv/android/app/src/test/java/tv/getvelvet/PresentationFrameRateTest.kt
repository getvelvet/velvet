package tv.getvelvet

import kotlin.math.roundToLong
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class PresentationFrameRateTest {
    @Test
    fun identifiesIntegerAndFractionalRatesOnceEvenWithMillisecondRounding() {
        val rates = listOf(24_000.0 / 1001, 24.0, 25.0, 30_000.0 / 1001, 30.0, 60_000.0 / 1001, 60.0)
        for (fps in rates) for (tick in listOf(1L, 1_000L)) for (phase in 0..9) {
            val estimator = PresentationFrameRate()
            val results = (0..48).mapNotNull { frame ->
                val pts = (frame * 1_000_000 / fps + phase * 100) / tick
                estimator.sample(70_000_000L + pts.roundToLong() * tick)
            }
            assertEquals("fps=$fps tick=$tick phase=$phase", listOf(fps.toFloat()), results)
        }
    }

    @Test
    fun jumpsDuplicatesAndBackwardsTimestampsRequireAFreshWindow() {
        for (jump in listOf(0L, -40_000L, 10_000_000L)) {
            val estimator = PresentationFrameRate()
            repeat(16) { assertNull(estimator.sample(it * 40_000L)) }
            val start = 15 * 40_000L + jump
            repeat(16) { assertNull(estimator.sample(start + it * 40_000L)) }
            assertEquals(25f, estimator.sample(start + 16 * 40_000L))
        }
    }

    @Test
    fun rejectsVariableCadenceJitterAndRegularDroppedFrames() {
        for (deltas in listOf(
            listOf(33_000L, 50_000L), listOf(39_000L, 41_000L),
            listOf(41_000L, 42_000L, 42_000L, 83_000L),
        )) {
            val estimator = PresentationFrameRate()
            var pts = 0L
            repeat(200) {
                assertNull(estimator.sample(pts))
                pts += deltas[it % deltas.size]
            }
        }
    }
}
