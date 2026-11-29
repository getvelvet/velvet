package dev.bread.velvet

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class SelectPressTrackerTest {
    private val events = mutableListOf<String>()
    private var pending: Runnable? = null
    private val tracker = SelectPressTracker(
        schedule = { task, _ -> pending = task },
        cancel = { if (pending === it) pending = null },
        onSelect = { events += "select" },
        onLongSelect = { events += "long" },
    )

    private fun elapse() = pending?.also { pending = null }?.run()

    @Test
    fun shortPressSelects() {
        tracker.down(0)
        tracker.up()
        elapse()
        assertEquals(listOf("select"), events)
    }

    @Test
    fun holdFiresLongSelectOnceAndSwallowsTheRelease() {
        tracker.down(0)
        tracker.down(1)
        elapse()
        tracker.down(2)
        tracker.up()
        assertEquals(listOf("long"), events)
    }

    @Test
    fun strayCanceledAndResetReleasesDoNothing() {
        tracker.up()
        tracker.down(0)
        tracker.up(canceled = true)
        tracker.down(0)
        tracker.reset()
        tracker.up()
        elapse()
        assertEquals(emptyList<String>(), events)
    }
}

class DeviceProfilesTest {
    private val noCodecs = { CodecSupport(hevc = false, av1 = false, dolbyVision = false, hdr10 = false) }

    @Test
    fun insigniaFireTvIsOptical() {
        val profile = DeviceProfiles.resolve("AFTDCT31", "croma", "id", noCodecs)
        assertEquals("AFTDCT31", profile.model)
        assertEquals(AudioOutput.OPTICAL_SPDIF, profile.audioOutput)
    }

    @Test
    fun chromecastIsRecognisedByDeviceCodenameNotMarketingModel() {
        val profile = DeviceProfiles.resolve("Chromecast", "sabrina", "id", noCodecs)
        assertEquals("sabrina", profile.model)
        assertEquals(false, profile.supportsAv1)
        assertEquals(AudioOutput.OPTICAL_SPDIF, profile.audioOutput)
    }

    @Test
    fun unknownHardwareIsProbedAndAssumesStereoUnlessOverridden() {
        val probe = { CodecSupport(hevc = true, av1 = false, dolbyVision = false, hdr10 = true) }
        val profile = DeviceProfiles.resolve("Mystery", "box", "id", probe)
        assertEquals(AudioOutput.STEREO_PCM, profile.audioOutput)
        assertTrue(profile.supportsHevc)
        assertEquals(AudioOutput.HDMI_EARC, DeviceProfiles.resolve("Mystery", "box", "id", probe, "hdmi_earc").audioOutput)
    }

    @Test
    fun opticalPreferenceRanksNativeCodecsAheadOfDownmixAndOmitsLossless() {
        val optical = AudioOutput.OPTICAL_SPDIF.preferredAudioMimeTypes
        assertEquals(listOf("audio/ac3", "audio/vnd.dts", "audio/raw"), optical.take(3))
        assertTrue(optical.indexOf("audio/eac3") > optical.indexOf("audio/raw"))
        assertTrue("audio/true-hd" !in optical && "audio/vnd.dts.hd" !in optical)
    }
}

class ProgressiveSeekTrackerTest {
    private var pos = 600.0
    private var dur = 7200.0
    private var baseStep = 15
    private var pending: Runnable? = null
    private val previews = mutableListOf<Pair<Double, String>>()
    private val commits = mutableListOf<Double>()
    private var clears = 0

    private val tracker = ProgressiveSeekTracker(
        schedule = { task, _ -> pending = task },
        cancel = { if (pending === it) pending = null },
        baseStepSecs = { baseStep },
        positionAndDuration = { pos to dur },
        onPreview = { target, label -> previews += target to label },
        onCommit = { target ->
            commits += target
            pos = target
        },
        onCleared = { clears++ },
    )

    private fun elapse() = pending?.also { pending = null }?.run()

    @Test
    fun rapidTapsClimbKodiLadderAndCommitOnce() {
        repeat(7) { tracker.tap(1) }
        assertEquals(
            listOf("+15s", "+30s", "+1m", "+3m", "+5m", "+10m", "+30m"),
            previews.map { it.second },
        )
        assertEquals(emptyList<Double>(), commits)

        elapse()
        assertEquals(listOf(2400.0), commits)
    }

    @Test
    fun oppositeTapStepsBackDownAndCancelsAtZero() {
        repeat(4) { tracker.tap(1) } // +3m
        tracker.tap(-1) // +1m
        assertEquals("+1m", previews.last().second)
        assertEquals(660.0, previews.last().first, 0.01)

        repeat(3) { tracker.tap(-1) } // +30s -> +15s -> 0s
        assertEquals("0s", previews.last().second)
        elapse()
        assertEquals(emptyList<Double>(), commits)
    }

    @Test
    fun holdRepeatPreservesContinuousScrubbingWithoutEscalating() {
        tracker.tap(1) // initial keydown previews +15s (615)
        tracker.holdRepeat(1) // hold repeat absorbs +15s and steps to 630
        tracker.holdRepeat(1) // 645
        tracker.holdRepeat(1) // 660
        assertEquals(listOf(630.0, 645.0, 660.0), commits)
        assertTrue(!tracker.isActive)
    }

    @Test
    fun boundaryClampDoesNotStackInvisibleRungs() {
        pos = 50.0
        dur = 100.0
        repeat(6) { tracker.tap(1) } // +15s (65), +30s (80), +1m (100 clamped), extra taps clamped
        assertEquals("+1m", previews.last().second)
        assertEquals(100.0, previews.last().first, 0.01)
        tracker.tap(-1) // one opposite tap immediately steps back to +30s (80)
        assertEquals("+30s", previews.last().second)
        assertEquals(80.0, previews.last().first, 0.01)
    }
}
