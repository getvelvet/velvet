package tv.getvelvet

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import java.io.File

class PlaybackBufferTest {
    private val tracker = PlaybackBufferTracker()

    private fun play(at: Long) = tracker.observe(at, ready = true, playingVideo = true, waitingToPlay = false)
    private fun waitForData(at: Long) = tracker.observe(at, ready = false, playingVideo = false, waitingToPlay = true)
    private fun pause(at: Long) = tracker.observe(at, ready = false, playingVideo = false, waitingToPlay = false)
    private fun sample(at: Long) = tracker.sample(at, 61_500, 67_750, 9_960_000, loading = true)

    @Test
    fun onlyContiguousTimeLeftInThisItemCounts() {
        assertEquals(6250L, sample(0).bufferedMs)
        assertEquals(0L, tracker.sample(0, 7000, 3000, -1, false).bufferedMs)
        assertEquals(15L, tracker.sample(0, 7000, 8000, 7015, false).bufferedMs)
        assertEquals(1000L, tracker.sample(0, 7000, 8000, -1, false).bufferedMs)
        assertNull(tracker.sample(0, 0, Long.MIN_VALUE, -1, false).bufferedMs)
        assertNull(tracker.sample(0, -1, 6000, -1, false).bufferedMs)
    }

    @Test
    fun startupSuppressionPauseAndSeekCannotCreateAStall() {
        waitForData(0)
        tracker.observe(200, ready = true, playingVideo = false, waitingToPlay = false)
        waitForData(300) // Still before the first frame.
        assertFalse(sample(600).started)
        assertNull(sample(600).seekRecoveryMs)
        play(700)
        pause(750)
        waitForData(820)
        play(900)
        tracker.seek(1000)
        waitForData(1001)
        tracker.seek(1200)
        waitForData(1300)
        assertTrue(sample(1750).seekRecovery)
        assertEquals(550L, sample(1750).seekRecoveryMs)
        play(1900)
        assertFalse(sample(1900).seekRecovery)
        assertEquals(700L, sample(2500).seekRecoveryMs)
        assertEquals(0L, sample(1900).rebufferCount)
        assertEquals(0L, sample(1900).rebufferMs)
    }

    @Test
    fun sameItemRendererRestartsDoNotMasqueradeAsPlaybackWaitsOrSeeks() {
        play(10)
        waitForData(20)
        tracker.reprepare(30)
        waitForData(50)
        play(500)
        tracker.reprepare(550)
        waitForData(600)
        val state = sample(650)
        assertTrue(state.started)
        assertFalse(state.rebuffering)
        assertEquals(1L, state.rebufferCount)
        assertEquals(10L, state.rebufferMs)
        assertNull(state.seekRecoveryMs)
    }

    @Test
    fun waitsAccumulateOnceAndEndAtPauseOrSeekEvenBetweenHeartbeats() {
        play(10)
        waitForData(20)
        waitForData(40)
        assertTrue(sample(50).rebuffering)
        assertEquals(30L, sample(50).rebufferMs)
        pause(70)
        waitForData(1000) // Resuming into buffering is not another steady-state wait.
        play(1050)
        waitForData(1100)
        tracker.seek(1200)
        waitForData(1250)
        play(2000)
        waitForData(2025)
        play(2100)
        assertFalse(sample(2200).rebuffering)
        assertEquals(3L, sample(2200).rebufferCount)
        assertEquals(225L, sample(2200).rebufferMs)
    }

    @Test
    fun optionalSampleMatchesRustContractWithoutAffectingTheSendKey() {
        play(1)
        waitForData(10)
        play(235)
        tracker.seek(250)
        play(650)
        val events = JSONArray(File("../../../testdata/contract/remote_events.json").readText())
        val event = (0 until events.length()).map(events::getJSONObject).first { it.getString("type") == "device_state" }
        val playing = event.getJSONObject("now_playing")
        val decoder = PlaybackTelemetry()
        val key = DeviceStates.changeKey("player", false, "Film", "", 9960.0, decoder)
        fun state(now: JSONObject?, sample: PlaybackBuffer?) =
            DeviceStates.build("tv-1", "TV", "player", now, decoder, sample).getJSONObject("telemetry")
        val actual = state(playing, sample(900)).getJSONObject("buffer")
        val expected = event.getJSONObject("telemetry").getJSONObject("buffer")
        assertEquals(expected.keySet(), actual.keySet())
        for (k in expected.keySet()) assertEquals(k, expected.get(k).toString(), actual.get(k).toString())
        assertFalse(state(null, sample(1000)).has("buffer"))
        assertFalse(state(playing, null).has("buffer"))
        assertEquals(key, DeviceStates.changeKey("player", false, "Film", "", 9960.0, decoder))
    }
}
