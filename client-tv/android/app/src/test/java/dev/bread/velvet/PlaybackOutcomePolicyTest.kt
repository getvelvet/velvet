package dev.bread.velvet

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PlaybackOutcomePolicyTest {
    @Test
    fun featureFilmRejectsQuickBailAndAcceptsSustainedWatch() {
        assertFalse(PlaybackOutcomePolicy.isSustainedOkPlay(53.0, 7148.0))
        assertFalse(PlaybackOutcomePolicy.isSustainedOkPlay(89.9, 7148.0))
        assertTrue(PlaybackOutcomePolicy.isSustainedOkPlay(90.0, 7148.0))
    }

    @Test
    fun unknownDurationUsesStandardNinetySecondFloor() {
        assertFalse(PlaybackOutcomePolicy.isSustainedOkPlay(45.0, 0.0))
        assertFalse(PlaybackOutcomePolicy.isSustainedOkPlay(89.5, Double.NaN))
        assertTrue(PlaybackOutcomePolicy.isSustainedOkPlay(90.0, 0.0))
    }

    @Test
    fun shortAndTinyClipsScaleThresholdProportionally() {
        // 4-minute short: 25% = 60s
        assertFalse(PlaybackOutcomePolicy.isSustainedOkPlay(55.0, 240.0))
        assertTrue(PlaybackOutcomePolicy.isSustainedOkPlay(60.0, 240.0))
        // 20-second clip: 50% = 10s
        assertFalse(PlaybackOutcomePolicy.isSustainedOkPlay(9.0, 20.0))
        assertTrue(PlaybackOutcomePolicy.isSustainedOkPlay(10.0, 20.0))
    }

    @Test
    fun invalidInputsAndClockJumpsAreGuarded() {
        assertFalse(PlaybackOutcomePolicy.isSustainedOkPlay(-1.0, 7200.0))
        assertFalse(PlaybackOutcomePolicy.isSustainedOkPlay(Double.NaN, 7200.0))
        assertEquals(0L, PlaybackOutcomePolicy.clampTickDeltaMs(-500L))
        assertEquals(1_000L, PlaybackOutcomePolicy.clampTickDeltaMs(1_000L))
        assertEquals(PlaybackOutcomePolicy.MAX_TICK_DELTA_MS, PlaybackOutcomePolicy.clampTickDeltaMs(120_000L))
    }
}
