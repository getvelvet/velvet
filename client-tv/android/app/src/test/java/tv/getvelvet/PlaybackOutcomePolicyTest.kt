package tv.getvelvet

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PlaybackOutcomePolicyTest {
    @Test
    fun progressKeepsFractionalWatchTimeAcrossInterruptionsAndPastTheOutcome() {
        val watch = OutcomeWatch()
        fun tick(time: Long, position: Long, playing: Boolean = true) =
            watch.sample(time, position, playing, expected = true)
        tick(0, 40_000) // resumed playback
        assertEquals(0.0, watch.watchedSecs, 0.0)
        for (i in 1L..5L) tick(i * 5_000, 40_000 + i * 5_000)
        assertTrue(PlaybackOutcomePolicy.isSustainedOkPlay(watch.watchedSecs, 100.0))

        tick(30_000, 65_000) // stalled
        tick(60_000, 90_000, playing = false) // paused seek
        assertEquals(25.0, watch.watchedSecs, 0.0)
        tick(61_000, 90_000)
        tick(65_999, 94_999)
        assertEquals(29.999, watch.watchedSecs, 0.0)
        watch.interrupt() // skip back
        tick(75_000, 10_000)
        tick(75_001, 10_001)
        assertEquals(null, tick(90_000, 10_001, playing = false))
        assertEquals(30.0, watch.watchedSecs, 0.0)
    }

    @Test
    fun longStallSuppressionSeekAndWrongItemEarnNoTime() {
        val watch = OutcomeWatch()
        fun tick(sec: Long, pos: Long, playing: Boolean = true, expected: Boolean = true) =
            watch.sample(sec * 1000, pos * 1000, playing, expected)
        assertEquals(0.0, tick(0, 0))
        for (i in 1L..120L) assertEquals(null, tick(i, 0, playing = false))
        assertEquals(0.0, tick(121, 0))
        for (i in 122L..230L) assertEquals(0.0, tick(i, 0))
        assertEquals(null, tick(231, 200, expected = false))
        assertEquals(0.0, tick(232, 200))
        assertEquals(1.0, tick(233, 201))
        watch.interrupt() // seek between samples
        assertEquals(1.0, tick(234, 900))
        assertEquals(null, tick(235, 901, playing = false))
        assertEquals(1.0, tick(240, 905))
        for (i in 1L..88L) {
            assertFalse(PlaybackOutcomePolicy.isSustainedOkPlay(tick(240 + i, 905 + i)!!, 1400.0))
        }
        assertTrue(PlaybackOutcomePolicy.isSustainedOkPlay(tick(329, 994)!!, 1400.0))
        watch.reset()
        assertEquals(0.0, tick(330, 1))
    }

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
