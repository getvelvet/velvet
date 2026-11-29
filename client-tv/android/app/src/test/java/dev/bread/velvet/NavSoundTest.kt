package dev.bread.velvet

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class NavSoundTest {
    @Test
    fun enumWireAndCodesMatchEngineContract() {
        assertEquals(NavSound.VELVET_FELT, NavSound.DEFAULT)
        assertEquals(7, NavSound.entries.size)
        for (sound in NavSound.entries) {
            assertEquals(sound, NavSound.fromWire(sound.wire))
            assertEquals(sound, NavSound.fromCode(sound.code))
        }
        assertNull(NavSound.fromWire("nonexistent"))
        assertNull(NavSound.fromCode(99))
    }

    @Test
    fun allAudibleSoundsMapToRawResources() {
        assertNull(SoundPoolNavSoundPlayer.rawResIdOf(NavSound.OFF))
        for (sound in NavSound.entries) {
            if (sound != NavSound.OFF) {
                assertNotNull("Missing raw resource for ${sound.wire}", SoundPoolNavSoundPlayer.rawResIdOf(sound))
            }
        }
    }

    @Test
    fun pitchContourProducesOrganicMicroVariationAndPentatonicPluck() {
        val feltSteps = (0 until 6).map { NavSoundPitchContour.stepFor(NavSound.VELVET_FELT, it) }
        assertTrue(feltSteps.all { it.rate in 0.98f..1.02f && it.gain in 0.90f..1.05f })
        assertTrue("Expected subtle rate variation", feltSteps.map { it.rate }.distinct().size > 1)

        val pluckRates = (0 until 6).map { NavSoundPitchContour.stepFor(NavSound.CHAMPAGNE_PLUCK, it).rate }
        assertEquals(1.0f, pluckRates[0], 0.001f)
        assertTrue("Pentatonic contour should ascend then return", pluckRates[3] > pluckRates[2] && pluckRates[2] > pluckRates[1])
        assertEquals(pluckRates[1], pluckRates[5], 0.001f)
    }
}
