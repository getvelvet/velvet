package tv.getvelvet

import android.app.Activity
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Handler
import android.os.Looper
import android.view.View
import android.view.ViewGroup
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.android.controller.ActivityController
import org.robolectric.annotation.Config
import org.robolectric.shadows.ShadowLog
import java.util.concurrent.CopyOnWriteArrayList

/** `GET /health` parsing and brain-ID verification, with no Android in the way. */
class HealthReplyTest {
    private fun brain(id: String?) = DiscoveredBrain(
        name = "Den Brain", url = "http://192.168.1.50:7420", host = "192.168.1.50", port = 7420,
        authRequired = false, id = id,
    )

    @Test
    fun onlyAnExplicitOkStatusIsHealthy() {
        assertEquals(HealthReply(null), HealthReplies.parse(true, """{"status":"ok"}"""))
        assertEquals(HealthReply("abc"), HealthReplies.parse(true, """{"status":"ok","brain_id":"abc"}"""))
        assertEquals(HealthReply(null), HealthReplies.parse(true, """{"status":"ok","brain_id":null}"""))

        for (body in listOf(
            "{}", // the old "older brains may not say" loophole
            """{"status":null}""",
            """{"status":"degraded"}""",
            """{"status":"starting"}""",
            """{"status":"OK"}""",
            """{"status":" ok"}""",
            """{"status":true}""",
            """{"status":1}""",
            """{"healthy":true}""",
            "[]",
            """["ok"]""",
            "ok",
            "<html>router login</html>",
            "",
        )) {
            assertNull("healthy: $body", HealthReplies.parse(true, body))
            assertFalse(HealthReplies.isHealthy(true, body))
        }
        assertNull(HealthReplies.parse(true, null))
        assertNull("a non-2xx never counts", HealthReplies.parse(false, """{"status":"ok"}"""))
    }

    @Test
    fun aBrainIdThatIsNotAUsableStringIsRejected() {
        for (body in listOf(
            """{"status":"ok","brain_id":42}""",
            """{"status":"ok","brain_id":{"id":"abc"}}""",
            """{"status":"ok","brain_id":["abc"]}""",
            """{"status":"ok","brain_id":""}""",
            """{"status":"ok","brain_id":"   "}""",
            """{"status":"ok","brain_id":"${"a".repeat(65)}"}""",
        )) {
            assertNull(body, HealthReplies.parse(true, body))
        }
        // Cleaned exactly like the TXT id, so the two compare equal.
        assertEquals(HealthReply("abc"), HealthReplies.parse(true, """{"status":"ok","brain_id":" abc\u0007 "}"""))
        assertEquals(HealthReply("a".repeat(64)), HealthReplies.parse(true, """{"status":"ok","brain_id":"${"a".repeat(64)}"}"""))
    }

    @Test
    fun aHealthReplyMustVouchForTheAdvertisedBrain() {
        assertEquals(brain("abc"), HealthReplies.verify(brain("abc"), HealthReply("abc")))
        assertNull("mismatched brain_id", HealthReplies.verify(brain("abc"), HealthReply("xyz")))
        assertNull("IDs are compared exactly", HealthReplies.verify(brain("abc"), HealthReply("ABC")))
        assertEquals("an older brain without brain_id", brain("abc"), HealthReplies.verify(brain("abc"), HealthReply(null)))
        assertEquals("adopts an ID only /health knows", brain("abc"), HealthReplies.verify(brain(null), HealthReply("abc")))
        assertEquals(brain(null), HealthReplies.verify(brain(null), HealthReply(null)))
    }

    @Test
    fun txtIdsAreCleanedLikeHealthIds() {
        assertEquals("abc", DiscoveredBrains.cleanId(" abc\n"))
        assertNull(DiscoveredBrains.cleanId(""))
        assertNull(DiscoveredBrains.cleanId("\t"))
        assertNull("too long is rejected, not truncated", DiscoveredBrains.cleanId("a".repeat(65)))
        assertNull(DiscoveredBrains.cleanId(null))
    }
}

/** Parsing the provisioning extras, with no Android in the way. */
class ProvisioningParseTest {
    private fun valid(parsed: Provisioning.Parsed) = (parsed as Provisioning.Parsed.Valid).request

    private fun error(parsed: Provisioning.Parsed) = (parsed as Provisioning.Parsed.Invalid).error

    @Test
    fun brainUrlsAreNormalizedOrRejected() {
        assertEquals(
            Provisioning.Setting.To("http://192.168.1.50:7420"),
            valid(Provisioning.parse(true, " http://192.168.1.50:7420/ ", false, null)).brainUrl,
        )
        assertEquals(
            Provisioning.Setting.To("http://den.local:7420"),
            valid(Provisioning.parse(true, "den.local:7420", false, null)).brainUrl,
        )
        assertEquals(Provisioning.Setting.Auto, valid(Provisioning.parse(true, "AUTO", false, null)).brainUrl)
        for (bad in listOf("", "  ", "ftp://brain:21", "file:///sdcard/x", "javascript://x", "http://", "http://exa mple.com")) {
            assertEquals(bad, "invalid_brain_url", error(Provisioning.parse(true, bad, false, null)))
        }
        assertEquals("invalid_brain_url", error(Provisioning.parse(true, "http://a.b/" + "x".repeat(2100), false, null)))
        assertEquals("present but not a string", "invalid_brain_url", error(Provisioning.parse(true, null, false, null)))
    }

    @Test
    fun audioOutputsMustBeKnown() {
        assertEquals(
            Provisioning.Setting.To(AudioOutput.HDMI_EARC),
            valid(Provisioning.parse(false, null, true, " HDMI_eARC ")).audioOutput,
        )
        assertEquals(Provisioning.Setting.Auto, valid(Provisioning.parse(false, null, true, "auto")).audioOutput)
        for (bad in listOf("", "loud", "hdmi", "optical spdif")) {
            assertEquals(bad, "invalid_audio_output", error(Provisioning.parse(false, null, true, bad)))
        }
        assertEquals("invalid_audio_output", error(Provisioning.parse(false, null, true, null)))
    }

    @Test
    fun oneBadValueRejectsTheWholeRequest() {
        assertEquals("invalid_audio_output", error(Provisioning.parse(true, "http://192.168.1.50:7420", true, "loud")))
        assertEquals("invalid_brain_url", error(Provisioning.parse(true, "ftp://x", true, "hdmi_earc")))
        assertEquals("nothing_to_provision", error(Provisioning.parse(false, null, false, null)))
        val both = valid(Provisioning.parse(true, "http://192.168.1.50:7420", true, "stereo_pcm"))
        assertEquals(listOf("brain_url", "audio_output"), both.keys)
    }
}

/**
 * [ProvisioningReceiver] as ADB reaches it: an ordered broadcast to the manifest receiver,
 * with the result read back the way `am broadcast` prints it.
 *
 * Robolectric registers manifest receivers without their `android:permission`, so it can't
 * show the DUMP gate turning a sender away. That gate is the system's job on a device; what
 * these tests pin down is that the merged manifest declares it.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28])
class ProvisioningReceiverTest {
    private val app: Context get() = RuntimeEnvironment.getApplication()

    private fun prefs() = app.getSharedPreferences(MainActivity.PREFS, Context.MODE_PRIVATE)

    private data class Result(val code: Int, val data: JSONObject?)

    @Before
    fun setUp() {
        ShadowLog.clear()
    }

    private fun provisionIntent(action: String = ProvisioningReceiver.ACTION_PROVISION) =
        Intent(action).setComponent(ComponentName(app, ProvisioningReceiver::class.java))

    /** Sends [intent] the way `am broadcast` does and returns what came back. */
    private fun send(intent: Intent): Result {
        var code = UNTOUCHED
        var data: String? = null
        app.sendOrderedBroadcast(
            intent, null,
            object : BroadcastReceiver() {
                override fun onReceive(context: Context, intent: Intent) {
                    code = resultCode
                    data = resultData
                }
            },
            Handler(Looper.getMainLooper()), UNTOUCHED, null, null,
        )
        shadowOf(Looper.getMainLooper()).idle()
        return Result(code, data?.let(::JSONObject))
    }

    private fun events(name: String) =
        ShadowLog.getLogsForTag(VelvetStateLog.TAG).map { JSONObject(it.msg) }.filter { it.getString("event") == name }

    private fun seedDiscoveredBrain() {
        prefs().edit()
            .putString(MainActivity.PREF_BRAIN_URL, "http://192.168.1.77:7420")
            .putString(MainActivity.PREF_BRAIN_SOURCE, BrainSource.DISCOVERED.wire)
            .putString(MainActivity.PREF_BRAIN_NAME, "Den Brain")
            .putString(MainActivity.PREF_BRAIN_ID, "den-1")
            .putString(MainActivity.PREF_AUDIO_OUTPUT, "optical_spdif")
            .commit()
    }

    private fun assertUntouched() {
        assertEquals("http://192.168.1.77:7420", prefs().getString(MainActivity.PREF_BRAIN_URL, null))
        assertEquals(BrainSource.DISCOVERED.wire, prefs().getString(MainActivity.PREF_BRAIN_SOURCE, null))
        assertEquals("Den Brain", prefs().getString(MainActivity.PREF_BRAIN_NAME, null))
        assertEquals("den-1", prefs().getString(MainActivity.PREF_BRAIN_ID, null))
        assertEquals("optical_spdif", prefs().getString(MainActivity.PREF_AUDIO_OUTPUT, null))
        assertEquals(0L, prefs().getLong(MainActivity.PREF_PROVISION_SEQ, 0L))
        assertTrue(events("provisioned").isEmpty())
    }

    private fun assertRejected(result: Result, error: String) {
        assertEquals(Activity.RESULT_CANCELED, result.code)
        assertFalse(result.data!!.getBoolean("ok"))
        assertEquals(error, result.data.getString("error"))
        assertTrue(result.data.getString("message").isNotBlank())
        assertEquals(error, events("provision_rejected").single().getString("error"))
    }

    // ---- The manifest -------------------------------------------------------------------

    @Test
    fun theMergedManifestOnlyLetsDumpHoldersIn() {
        val info = app.packageManager.getReceiverInfo(ComponentName(app, ProvisioningReceiver::class.java), 0)
        assertEquals(DUMP, info.permission)
        assertTrue("adb has to be able to reach it", info.exported)

        val matches = app.packageManager.queryBroadcastReceivers(
            Intent(ProvisioningReceiver.ACTION_PROVISION).setPackage(app.packageName), 0,
        )
        assertEquals(ProvisioningReceiver::class.java.name, matches.single().activityInfo.name)
    }

    @Test
    fun noOtherExportedComponentCanChangeSettings() {
        val pkg = app.packageManager.getPackageInfo(
            app.packageName, PackageManager.GET_RECEIVERS or PackageManager.GET_SERVICES or PackageManager.GET_PROVIDERS,
        )
        assertEquals(listOf(ProvisioningReceiver::class.java.name), pkg.receivers.orEmpty().map { it.name })
        assertTrue(pkg.receivers.orEmpty().all { it.permission == DUMP })
        assertTrue(pkg.services.orEmpty().none { it.exported })
        assertTrue(pkg.providers.orEmpty().none { it.exported })
    }

    // ---- Accepted -----------------------------------------------------------------------

    @Test
    fun aBrainUrlIsSavedAsExplicitAndCommitted() {
        seedDiscoveredBrain()
        val result = send(provisionIntent().putExtra("brain_url", " http://192.168.1.50:7420/ "))
        assertEquals(Activity.RESULT_OK, result.code)
        val data = result.data!!
        assertTrue(data.getBoolean("ok"))
        assertEquals("http://192.168.1.50:7420", data.getString("brain_url"))
        assertEquals(BrainSource.EXPLICIT.wire, data.getString("brain_source"))
        assertEquals("optical_spdif", data.getString("audio_output"))
        assertEquals("brain_url", data.getJSONArray("applied").getString(0))
        assertEquals(1, data.getJSONArray("applied").length())

        assertEquals("http://192.168.1.50:7420", prefs().getString(MainActivity.PREF_BRAIN_URL, null))
        assertEquals(BrainSource.EXPLICIT.wire, prefs().getString(MainActivity.PREF_BRAIN_SOURCE, null))
        assertNull("the discovered name no longer applies", prefs().getString(MainActivity.PREF_BRAIN_NAME, null))
        assertNull(prefs().getString(MainActivity.PREF_BRAIN_ID, null))
        assertEquals("audio untouched", "optical_spdif", prefs().getString(MainActivity.PREF_AUDIO_OUTPUT, null))
        assertEquals(1L, prefs().getLong(MainActivity.PREF_PROVISION_SEQ, 0L))

        val event = events("provisioned").single()
        assertEquals("http://192.168.1.50:7420", event.getString("brain_url"))
        assertEquals(BrainSource.EXPLICIT.wire, event.getString("brain_source"))
        assertEquals("brain_url", event.getJSONArray("applied").getString(0))
    }

    @Test
    fun brainUrlAutoForgetsTheBrain() {
        seedDiscoveredBrain()
        val result = send(provisionIntent().putExtra("brain_url", "auto"))
        assertEquals(Activity.RESULT_OK, result.code)
        assertTrue(result.data!!.isNull("brain_url"))
        assertEquals(BrainSource.DEFAULT.wire, result.data.getString("brain_source"))
        for (key in listOf(MainActivity.PREF_BRAIN_URL, MainActivity.PREF_BRAIN_SOURCE, MainActivity.PREF_BRAIN_NAME, MainActivity.PREF_BRAIN_ID)) {
            assertNull(key, prefs().getString(key, null))
        }
        assertEquals("optical_spdif", prefs().getString(MainActivity.PREF_AUDIO_OUTPUT, null))
    }

    @Test
    fun anAudioOutputIsSavedInItsWireForm() {
        seedDiscoveredBrain()
        val result = send(provisionIntent().putExtra("audio_output", "HDMI_EARC"))
        assertEquals(Activity.RESULT_OK, result.code)
        assertEquals("hdmi_earc", result.data!!.getString("audio_output"))
        assertEquals("hdmi_earc", prefs().getString(MainActivity.PREF_AUDIO_OUTPUT, null))
        assertEquals("brain untouched", "http://192.168.1.77:7420", prefs().getString(MainActivity.PREF_BRAIN_URL, null))
        assertEquals("den-1", prefs().getString(MainActivity.PREF_BRAIN_ID, null))
    }

    @Test
    fun audioOutputAutoGoesBackToThePreset() {
        seedDiscoveredBrain()
        val result = send(provisionIntent().putExtra("audio_output", "auto"))
        assertEquals(Activity.RESULT_OK, result.code)
        assertEquals("auto", result.data!!.getString("audio_output"))
        assertNull(prefs().getString(MainActivity.PREF_AUDIO_OUTPUT, null))
    }

    @Test
    fun bothSettingsAtOnce() {
        val result = send(
            provisionIntent().putExtra("brain_url", "192.168.1.50:7420").putExtra("audio_output", "stereo_pcm"),
        )
        assertEquals(Activity.RESULT_OK, result.code)
        assertEquals(2, result.data!!.getJSONArray("applied").length())
        assertEquals("http://192.168.1.50:7420", prefs().getString(MainActivity.PREF_BRAIN_URL, null))
        assertEquals("stereo_pcm", prefs().getString(MainActivity.PREF_AUDIO_OUTPUT, null))
    }

    @Test
    fun eachCommitBumpsTheSequence() {
        send(provisionIntent().putExtra("audio_output", "stereo_pcm"))
        send(provisionIntent().putExtra("audio_output", "auto"))
        assertEquals(2L, prefs().getLong(MainActivity.PREF_PROVISION_SEQ, 0L))
    }

    @Test
    fun theSaveIsOnDiskBeforeTheResultGoesBack() {
        send(provisionIntent().putExtra("brain_url", "http://192.168.1.50:7420"))
        val file = java.io.File(app.applicationInfo.dataDir, "shared_prefs/${MainActivity.PREFS}.xml")
        assertTrue("committed, not applied", file.readText().contains("http://192.168.1.50:7420"))
    }

    // ---- Rejected -----------------------------------------------------------------------

    @Test
    fun anInvalidBrainUrlIsRejectedAndNothingIsWritten() {
        seedDiscoveredBrain()
        for (bad in listOf("ftp://brain:21", "", "http://", "javascript://alert(1)")) {
            ShadowLog.clear()
            assertRejected(send(provisionIntent().putExtra("brain_url", bad)), "invalid_brain_url")
            assertUntouched()
        }
    }

    @Test
    fun anUnknownAudioOutputIsRejectedAndNothingIsWritten() {
        seedDiscoveredBrain()
        assertRejected(send(provisionIntent().putExtra("audio_output", "loud")), "invalid_audio_output")
        assertUntouched()
    }

    @Test
    fun aValidSettingNextToAnInvalidOneIsNotSaved() {
        seedDiscoveredBrain()
        val result = send(provisionIntent().putExtra("brain_url", "http://192.168.1.50:7420").putExtra("audio_output", "loud"))
        assertRejected(result, "invalid_audio_output")
        assertUntouched()
    }

    @Test
    fun aNonStringExtraIsRejected() {
        seedDiscoveredBrain()
        assertRejected(send(provisionIntent().putExtra("brain_url", 7420)), "invalid_brain_url")
        assertUntouched()
        ShadowLog.clear()
        assertRejected(send(provisionIntent().putExtra("audio_output", true)), "invalid_audio_output")
        assertUntouched()
    }

    @Test
    fun anEmptyRequestIsRejected() {
        seedDiscoveredBrain()
        assertRejected(send(provisionIntent()), "nothing_to_provision")
        assertUntouched()
    }

    @Test
    fun anyOtherActionIsRejected() {
        seedDiscoveredBrain()
        // An explicit intent reaches the component whatever its action says.
        assertRejected(send(provisionIntent("tv.getvelvet.SOMETHING_ELSE").putExtra("brain_url", "http://10.0.0.9:7420")), "unsupported_action")
        assertUntouched()
        ShadowLog.clear()
        assertRejected(send(Intent().setComponent(ComponentName(app, ProvisioningReceiver::class.java)).putExtra("audio_output", "stereo_pcm")), "unsupported_action")
        assertUntouched()
    }

    @Test
    fun anUnorderedBroadcastStillProvisionsWithoutAResult() {
        // Results only travel on an ordered broadcast; the receiver must not trip over that.
        ProvisioningReceiver().onReceive(app, provisionIntent().putExtra("audio_output", "hdmi_earc"))
        assertEquals("hdmi_earc", prefs().getString(MainActivity.PREF_AUDIO_OUTPUT, null))
        assertEquals(1, events("provisioned").size)
    }

    private companion object {
        const val DUMP = "android.permission.DUMP"
        const val UNTOUCHED = 0x5eed
    }
}

/**
 * The real [MainActivity] against a fake brain: release builds ignore launch extras, debug
 * builds still take them, and a running activity follows what [ProvisioningReceiver] saves.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28], qualifiers = "w960dp-h540dp-land-xhdpi")
class ProvisionedActivityTest {
    private val brainA = MockWebServer()
    private val brainB = MockWebServer()
    private val requests = CopyOnWriteArrayList<String>()
    private val platform = BrainDiscoveryTest.FakePlatform()
    private val lock = BrainDiscoveryTest.FakeLock()
    private val originalFactory = MainActivity.discoveryFactory
    private val originalDefault = MainActivity.defaultBrainUrl
    private val originalExtrasAllowed = MainActivity.launchExtrasAllowed
    private lateinit var deadUrl: String
    private var controller: ActivityController<MainActivity>? = null

    private val app: Context get() = RuntimeEnvironment.getApplication()

    private fun prefs() = app.getSharedPreferences(MainActivity.PREFS, Context.MODE_PRIVATE)

    private fun dispatcher(tag: String) = object : Dispatcher() {
        private val identity = TestBrainIdentity() // brains A and B hold different P-256 keys

        override fun dispatch(request: RecordedRequest): MockResponse {
            requests += "$tag ${request.method} ${request.path}"
            return when (request.requestUrl?.encodedPath) {
                "/api/v1/identity/challenge" -> identity.challenge(request.body.readUtf8(), requireAuth = false)
                "/api/v1/profiles" -> MockResponse().setResponseCode(404)
                "/ws/remote" -> MockResponse().setResponseCode(404)
                "/health" -> json("""{"status":"ok"}""")
                "/api/v1/home" -> json("""{"generated_at":"2026-11-28T00:00:00Z","brain_name":"$tag","rails":[]}""")
                else -> json("{}")
            }
        }
    }

    private fun json(body: String) = MockResponse().setHeader("Content-Type", "application/json").setBody(body)

    @Before
    fun setUp() {
        ShadowLog.clear()
        brainA.dispatcher = dispatcher("a")
        brainB.dispatcher = dispatcher("b")
        brainA.start()
        brainB.start()
        deadUrl = MockWebServer().run {
            start()
            url("/").toString().also { shutdown() }
        }
        MainActivity.defaultBrainUrl = { deadUrl }
        MainActivity.discoveryFactory = { _, listener ->
            BrainDiscovery(platform, lock, HandlerScheduler(Handler(Looper.getMainLooper())), listener)
        }
    }

    @After
    fun tearDown() {
        runCatching { controller?.pause()?.stop()?.destroy() }
        MainActivity.discoveryFactory = originalFactory
        MainActivity.defaultBrainUrl = originalDefault
        MainActivity.launchExtrasAllowed = originalExtrasAllowed
        runCatching { brainA.shutdown() }
        runCatching { brainB.shutdown() }
    }

    // ---- Helpers --------------------------------------------------------------------------

    private fun url(server: MockWebServer) = BrainUrls.normalize(server.url("/").toString())!!

    private fun launch(vararg extras: Pair<String, String>): Intent =
        Intent(app, MainActivity::class.java).apply { for ((k, v) in extras) putExtra(k, v) }

    private fun boot(intent: Intent = launch()): MainActivity {
        controller = Robolectric.buildActivity(MainActivity::class.java, intent).setup()
        return controller!!.get()
    }

    private fun provision(vararg extras: Pair<String, String>) {
        val intent = Intent(ProvisioningReceiver.ACTION_PROVISION)
            .setComponent(ComponentName(app, ProvisioningReceiver::class.java))
        for ((k, v) in extras) intent.putExtra(k, v)
        app.sendOrderedBroadcast(intent, null)
        shadowOf(Looper.getMainLooper()).idle()
        assertTrue("provisioned", events("provisioned").isNotEmpty())
    }

    private fun await(what: String, condition: () -> Boolean) {
        val deadline = System.currentTimeMillis() + 15_000
        while (!condition()) {
            check(System.currentTimeMillis() < deadline) { "Timed out waiting for $what; saw $requests" }
            shadowOf(Looper.getMainLooper()).idle()
            Thread.sleep(20)
        }
        shadowOf(Looper.getMainLooper()).idle()
    }

    private fun events(name: String) =
        ShadowLog.getLogsForTag(VelvetStateLog.TAG).map { JSONObject(it.msg) }.filter { it.getString("event") == name }

    private fun fallback(activity: MainActivity): VelvetFallbackView =
        find(activity.window.decorView) { it is VelvetFallbackView } as VelvetFallbackView

    private fun find(view: View, match: (View) -> Boolean): View? = when {
        match(view) -> view
        view is ViewGroup -> (0 until view.childCount).firstNotNullOfOrNull { find(view.getChildAt(it), match) }
        else -> null
    }

    // ---- Release builds -------------------------------------------------------------------

    @Test
    fun aReleaseBuildIgnoresEveryLaunchExtra() {
        MainActivity.launchExtrasAllowed = { false }
        val activity = boot(launch(MainActivity.EXTRA_BRAIN_URL to url(brainA), MainActivity.EXTRA_AUDIO_OUTPUT to "hdmi_earc"))
        assertNull(prefs().getString(MainActivity.PREF_BRAIN_URL, null))
        assertNull(prefs().getString(MainActivity.PREF_AUDIO_OUTPUT, null))
        assertEquals("still on the build default", BrainUrls.normalize(deadUrl), fallback(activity).state.brainUrl)
        val ignored = events("launch_extras_ignored").single().getJSONArray("extras")
        assertEquals(listOf("brain_url", "audio_output"), (0 until ignored.length()).map { ignored.getString(it) })
        assertFalse(requests.any { it.startsWith("a ") })
    }

    @Test
    fun aReleaseBuildIgnoresAudioOutputSentToARunningActivity() {
        MainActivity.launchExtrasAllowed = { false }
        val activity = boot()
        controller!!.newIntent(launch(MainActivity.EXTRA_AUDIO_OUTPUT to "hdmi_earc"))
        shadowOf(Looper.getMainLooper()).idle()
        assertNull(prefs().getString(MainActivity.PREF_AUDIO_OUTPUT, null))
        assertSame("not recreated", activity, controller!!.get())
        assertFalse(activity.isFinishing)

        controller!!.newIntent(launch(MainActivity.EXTRA_BRAIN_URL to url(brainA)))
        shadowOf(Looper.getMainLooper()).idle()
        assertNull(prefs().getString(MainActivity.PREF_BRAIN_URL, null))
        assertEquals(BrainUrls.normalize(deadUrl), fallback(activity).state.brainUrl)
        assertEquals(2, events("launch_extras_ignored").size)
    }

    @Test
    fun aReleaseBuildIsProvisionedOverAdbInstead() {
        MainActivity.launchExtrasAllowed = { false }
        provision("brain_url" to url(brainA))
        val activity = boot()
        await("the provisioned brain to answer") {
            fallback(activity).state.status?.reachable == true && requests.contains("a GET /api/v1/home")
        }
        assertEquals(url(brainA), fallback(activity).state.brainUrl)
    }

    // ---- Debug builds ---------------------------------------------------------------------

    @Test
    fun aDebugBuildStillTakesLaunchExtras() {
        MainActivity.launchExtrasAllowed = { true }
        val activity = boot(launch(MainActivity.EXTRA_BRAIN_URL to url(brainA), MainActivity.EXTRA_AUDIO_OUTPUT to "hdmi_earc"))
        assertEquals(url(brainA), prefs().getString(MainActivity.PREF_BRAIN_URL, null))
        assertEquals(BrainSource.EXPLICIT.wire, prefs().getString(MainActivity.PREF_BRAIN_SOURCE, null))
        assertEquals("hdmi_earc", prefs().getString(MainActivity.PREF_AUDIO_OUTPUT, null))
        assertEquals(url(brainA), fallback(activity).state.brainUrl)
        assertTrue(events("launch_extras_ignored").isEmpty())

        // A different audio output rebuilds the activity around the new player setup.
        controller!!.newIntent(launch(MainActivity.EXTRA_AUDIO_OUTPUT to "stereo_pcm"))
        shadowOf(Looper.getMainLooper()).idle()
        assertEquals("stereo_pcm", prefs().getString(MainActivity.PREF_AUDIO_OUTPUT, null))
        assertNotSame("recreated", activity, controller!!.get())
    }

    @Test
    fun aDebugLaunchExtraWithABadValueChangesNothing() {
        MainActivity.launchExtrasAllowed = { true }
        val activity = boot(launch(MainActivity.EXTRA_BRAIN_URL to url(brainA), MainActivity.EXTRA_AUDIO_OUTPUT to "loud"))
        assertNull("all or nothing", prefs().getString(MainActivity.PREF_BRAIN_URL, null))
        assertNull(prefs().getString(MainActivity.PREF_AUDIO_OUTPUT, null))
        assertEquals(BrainUrls.normalize(deadUrl), fallback(activity).state.brainUrl)
    }

    @Test
    fun aRecreateDoesNotReplayTheLaunchExtras() {
        MainActivity.launchExtrasAllowed = { true }
        val first = boot(launch(MainActivity.EXTRA_AUDIO_OUTPUT to "hdmi_earc"))
        provision("audio_output" to "stereo_pcm") // recreates the running activity
        assertNotSame(first, controller!!.get())
        assertEquals("the stale launch intent must not win", "stereo_pcm", prefs().getString(MainActivity.PREF_AUDIO_OUTPUT, null))
    }

    // ---- Provisioning a TV that is already running ----------------------------------------

    @Test
    fun aRunningActivitySwitchesToAProvisionedBrainAtOnce() {
        prefs().edit()
            .putString(MainActivity.PREF_BRAIN_URL, url(brainA))
            .putString(MainActivity.PREF_BRAIN_SOURCE, BrainSource.EXPLICIT.wire)
            .commit()
        val activity = boot()
        await("brain A") { fallback(activity).state.status?.reachable == true && requests.contains("a GET /api/v1/home") }

        provision("brain_url" to url(brainB))
        assertEquals("no am start needed", url(brainB), fallback(activity).state.brainUrl)
        await("brain B") { requests.contains("b GET /api/v1/home") }
        assertSame(activity, controller!!.get())

        // A following `am start` (what the CLI sends next) finds nothing left to do.
        val before = requests.count { it == "b GET /api/v1/home" }
        controller!!.newIntent(launch())
        shadowOf(Looper.getMainLooper()).idle()
        assertEquals(url(brainB), fallback(activity).state.brainUrl)
        assertEquals("no second switch", before, requests.count { it == "b GET /api/v1/home" })
    }

    @Test
    fun aProvisionedBrainStopsAScanSoDiscoveryCannotOverwriteIt() {
        val activity = boot() // nothing configured: scanning
        assertTrue(platform.browsing)
        assertTrue(lock.held)

        provision("brain_url" to url(brainB))
        assertFalse("an explicit brain ends the scan", platform.browsing)
        assertFalse(lock.held)
        assertEquals(url(brainB), fallback(activity).state.brainUrl)
        await("brain B") { fallback(activity).state.status?.reachable == true }
        assertEquals(BrainSource.EXPLICIT.wire, prefs().getString(MainActivity.PREF_BRAIN_SOURCE, null))
    }

    @Test
    fun onlyAdbProvisioningMayRepinADifferentBrainIdentity() {
        MainActivity.launchExtrasAllowed = { true }
        val activity = boot(launch(MainActivity.EXTRA_BRAIN_URL to url(brainA)))
        await("brain A") { requests.contains("a GET /api/v1/home") }

        // A launch extra on the exported activity may move the address, never the P-256 pin.
        controller!!.newIntent(launch(MainActivity.EXTRA_BRAIN_URL to url(brainB)))
        await("brain B to be refused") {
            fallback(activity).state.status?.error?.contains("identity changed") == true
        }
        assertFalse(requests.contains("b GET /api/v1/home"))
        assertFalse(requests.contains("b POST /api/v1/devices/register"))

        // The DUMP-guarded receiver deliberately retargets the TV, and the pin follows once.
        provision("brain_url" to url(brainB))
        await("brain B") { requests.contains("b GET /api/v1/home") }
        assertFalse("the re-pin is one-shot", prefs().getBoolean(MainActivity.PREF_BRAIN_REPIN, false))
    }

    @Test
    fun brainUrlAutoOnARunningActivityGoesBackToDiscovery() {
        prefs().edit()
            .putString(MainActivity.PREF_BRAIN_URL, url(brainA))
            .putString(MainActivity.PREF_BRAIN_SOURCE, BrainSource.EXPLICIT.wire)
            .commit()
        val activity = boot()
        assertFalse(platform.browsing)
        provision("brain_url" to "auto")
        assertEquals(BrainUrls.normalize(deadUrl), fallback(activity).state.brainUrl)
        assertTrue("looking again", platform.browsing)
    }

    @Test
    fun provisioningWhileStoppedIsPickedUpOnTheNextStart() {
        prefs().edit()
            .putString(MainActivity.PREF_BRAIN_URL, url(brainA))
            .putString(MainActivity.PREF_BRAIN_SOURCE, BrainSource.EXPLICIT.wire)
            .commit()
        val activity = boot()
        await("brain A") { fallback(activity).state.status?.reachable == true }
        controller!!.pause().stop()

        provision("brain_url" to url(brainB))
        assertEquals("nothing happens in the background", url(brainA), fallback(activity).state.brainUrl)

        controller!!.start().resume()
        assertEquals(url(brainB), fallback(activity).state.brainUrl)
        await("brain B") { fallback(activity).state.status?.reachable == true && requests.contains("b GET /api/v1/home") }
    }

    @Test
    fun aProvisionedAudioOutputRebuildsARunningActivity() {
        val activity = boot()
        provision("audio_output" to "hdmi_earc")
        assertNotSame(activity, controller!!.get())
        assertEquals("hdmi_earc", prefs().getString(MainActivity.PREF_AUDIO_OUTPUT, null))
        // Settled: another commit that leaves audio alone doesn't rebuild it again.
        val rebuilt = controller!!.get()
        provision("brain_url" to url(brainA))
        assertSame(rebuilt, controller!!.get())
        assertNotNull(fallback(rebuilt))
    }
}
