package dev.bread.velvet

import dev.bread.velvet.DisplayFrameRateMatcher.Mode
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class DisplayFrameRateMatcherTest {
    private val ui = mode(1, 60f)
    private val ntscFilm = mode(2, 24000f / 1001)
    private val film = mode(3, 24f)

    private fun mode(id: Int, hz: Float) = Mode(id, 3840, 2160, hz)

    @Test fun distinguishesFractionalAndIntegerFormats() {
        val modes = listOf(ui, film, ntscFilm, mode(4, 29.97f), mode(5, 30f), mode(6, 59.94f))
        val unmatched = mode(7, 144f)
        for ((fps, id) in listOf(23.976f to 2, 24f to 3, 29.97f to 4, 30f to 5, 59.94f to 6, 60f to 1)) {
            assertEquals(id, DisplayFrameRateMatcher.match(unmatched, modes, fps)?.id)
        }
    }

    @Test fun exactCinemaFamilyMultipleBeatsNearbyWrongFamilyDirectRate() {
        val ntscMultiple = mode(4, 119.88f)
        val integerMultiple = mode(5, 120f)
        assertEquals(ntscMultiple, DisplayFrameRateMatcher.match(ui, listOf(ui, film, ntscMultiple), 23.976f))
        assertEquals(integerMultiple, DisplayFrameRateMatcher.match(ui, listOf(ui, ntscFilm, integerMultiple), 24f))
        assertEquals(film, DisplayFrameRateMatcher.match(ui, listOf(ui, film), 23.976f))
        assertEquals(integerMultiple, DisplayFrameRateMatcher.match(ui, listOf(ui, integerMultiple), 23.976f))
    }

    @Test fun keepsAnAlreadyCleanMultipleAndOtherwisePrefersDirect() {
        val active = mode(4, 100f)
        val twice = mode(5, 50f)
        val direct = mode(6, 25f)
        assertEquals(active, DisplayFrameRateMatcher.match(active, listOf(twice, direct, active), 25f))
        assertEquals(active, DisplayFrameRateMatcher.match(active, listOf(twice, active), 25f))
        assertEquals(direct, DisplayFrameRateMatcher.match(ui, listOf(ui, twice, direct), 25f))
        assertEquals(twice, DisplayFrameRateMatcher.match(ui, listOf(ui, twice), 50f))
    }

    @Test fun rejectsPulldownLowerResolutionAndInvalidRates() {
        val lowerResolution = Mode(2, 1920, 1080, 24f)
        val modes = listOf(ui, lowerResolution, mode(3, Float.NaN))
        for (fps in listOf(24f, 0f, -1f, Float.NaN, Float.POSITIVE_INFINITY)) {
            assertNull(DisplayFrameRateMatcher.match(ui, modes, fps))
        }
    }
}
