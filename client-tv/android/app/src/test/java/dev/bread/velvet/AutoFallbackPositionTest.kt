package dev.bread.velvet

import org.junit.Assert.assertEquals
import org.junit.Test

class AutoFallbackPositionTest {
    private val position = AutoFallbackPosition()

    @Test fun preStartFailureKeepsOriginalStartOrResume() {
        for (start in listOf(0.0, 600.0)) {
            position.reset(start)
            position.observe(2520.0, 5400.0, firstFrameRendered = false)
            assertEquals(start, position.startSecs, 0.0)
        }
    }

    @Test fun fortyTwoMinuteFailureSurvivesPlayerResetAndAnotherOpenFailure() {
        position.reset(600.0)
        position.observe(2520.0, 5400.0, firstFrameRendered = true)
        position.observe(0.0, 0.0, firstFrameRendered = true)
        assertEquals(2520.0, position.startSecs, 0.0)

        position.observe(3000.0, 5400.0, firstFrameRendered = false)
        assertEquals(2520.0, position.startSecs, 0.0)

        position.reset()
        assertEquals(0.0, position.startSecs, 0.0)
    }

    @Test fun latestSeekWinsAndPositionIsClampedToValidDuration() {
        position.reset(600.0)
        position.observe(5500.0, 5400.0, firstFrameRendered = true)
        assertEquals(5400.0, position.startSecs, 0.0)
        position.observe(780.0, 5400.0, firstFrameRendered = true)
        position.observe(Double.NaN, 5400.0, firstFrameRendered = true)
        assertEquals(780.0, position.startSecs, 0.0)
        position.observe(450.0, 5400.0, firstFrameRendered = true)
        assertEquals(600.0, position.startSecs, 0.0)
    }
}
