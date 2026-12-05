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
        assertEquals(11, NavSound.entries.size)
        for (sound in NavSound.entries) {
            assertEquals(sound, NavSound.fromWire(sound.wire))
            assertEquals(sound, NavSound.fromCode(sound.code))
        }
        // Legacy v2 wire aliases still resolve cleanly to v3 rebranded presets.
        assertEquals(NavSound.LINEN_BRUSH, NavSound.fromWire("curtain_whisper"))
        assertEquals(NavSound.OXBLOOD_KALIMBA, NavSound.fromWire("champagne_pluck"))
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
    fun pitchContourProducesOrganicMicroVariationAndPentatonicMelodies() {
        val feltSteps = (0 until 6).map { NavSoundPitchContour.stepFor(NavSound.VELVET_FELT, it) }
        assertTrue(feltSteps.all { it.rate in 0.98f..1.02f && it.gain in 0.90f..1.05f })
        assertTrue("Expected subtle rate variation", feltSteps.map { it.rate }.distinct().size > 1)

        for (melodic in listOf(NavSound.OXBLOOD_KALIMBA, NavSound.FELT_PIANO, NavSound.AMBER_CHIME)) {
            val rates = (0 until 6).map { NavSoundPitchContour.stepFor(melodic, it).rate }
            assertEquals(1.0f, rates[0], 0.001f)
            assertTrue("Pentatonic contour should ascend then return for ${melodic.wire}", rates[3] > rates[2] && rates[2] > rates[1])
            assertEquals(rates[1], rates[5], 0.001f)
        }
    }
}
