package tv.getvelvet

import android.app.AlertDialog
import android.content.Context
import android.content.Intent
import android.os.Handler
import android.os.Looper
import android.view.View
import android.view.ViewGroup
import android.widget.EditText
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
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
import org.robolectric.shadows.ShadowAlertDialog
import org.robolectric.shadows.ShadowLog
import java.io.File
import java.net.InetAddress
import java.net.InetSocketAddress
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/**
 * Stage 3A (#80) through the real [MainActivity]: the manual Brain address dialog and the
 * Translate foreign dialogue preference. A candidate Brain must be at a LAN address the
 * manual policy accepts, so [lanBrain] (a second MockWebServer) answers for `brain-b.lan`
 * at 10.77.0.2:7420 through [RemapSocketFactory]; the policy itself still runs on every
 * lookup, at connect time.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28], qualifiers = "w960dp-h540dp-land-xhdpi")
class BrainAddressDialogTest {
    private val brain = MockWebServer()
    private val platform = BrainDiscoveryTest.FakePlatform()
    private val lock = BrainDiscoveryTest.FakeLock()
    private val originalFactory = MainActivity.discoveryFactory
    private val originalDefault = MainActivity.defaultBrainUrl
    private val originalResolver = MainActivity.brainHostResolver
    private val identity = TestBrainIdentity()

    /** The candidate Brain at `brain-b.lan`; tests set what it answers. */
    private val lanBrain = MockWebServer()
    private val lanPaths = CopyOnWriteArrayList<String>()

    @Volatile private var lanIdentity = identity

    @Volatile private var lanBrainId = "brain-a"

    /** When set, answers every identity challenge after the first (the dialog's probe). */
    @Volatile private var lanLiveIdentity: TestBrainIdentity? = null
    private val lanChallenges = java.util.concurrent.atomic.AtomicInteger()

    @Volatile private var lanHealthGate: CountDownLatch? = null
    private val lanAddress = InetAddress.getByName("10.77.0.2")
    private lateinit var deadUrl: String
    private var controller: ActivityController<MainActivity>? = null

    private val app: Context get() = RuntimeEnvironment.getApplication()

    private fun prefs() = app.getSharedPreferences(MainActivity.PREFS, Context.MODE_PRIVATE)

    private fun json(body: String) = MockResponse().setHeader("Content-Type", "application/json").setBody(body)

    @Before
    fun setUp() {
        ShadowLog.clear()
        File(app.filesDir, "brain-trust.json").delete()
        brain.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse = when (request.requestUrl?.encodedPath) {
                "/api/v1/identity/challenge" -> identity.challenge(request.body.readUtf8(), requireAuth = false)
                "/api/v1/profiles" -> MockResponse().setResponseCode(404)
                "/ws/remote" -> MockResponse().setResponseCode(404)
                "/health" -> json("""{"status":"ok","brain_id":"brain-a"}""")
                "/api/v1/home" -> json("""{"generated_at":"2026-11-28T00:00:00Z","brain_name":"Den","rails":[]}""")
                else -> json("{}")
            }
        }
        brain.start()
        lanBrain.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                lanPaths += request.path.orEmpty()
                return when (request.requestUrl?.encodedPath) {
                    "/health" -> {
                        lanHealthGate?.await(10, TimeUnit.SECONDS)
                        json("""{"status":"ok","brain_id":"$lanBrainId"}""")
                    }
                    "/api/v1/identity/challenge" -> {
                        val live = lanLiveIdentity?.takeIf { lanChallenges.getAndIncrement() > 0 }
                        (live ?: lanIdentity).challenge(request.body.readUtf8(), requireAuth = false)
                    }
                    "/api/v1/profiles" -> MockResponse().setResponseCode(404)
                    "/ws/remote" -> MockResponse().setResponseCode(404)
                    "/api/v1/home" -> json("""{"generated_at":"2026-11-28T00:00:00Z","brain_name":"Den","rails":[]}""")
                    else -> json("{}")
                }
            }
        }
        lanBrain.start()
        val lan = InetSocketAddress(lanBrain.hostName, lanBrain.port)
        // 127.0.0.1:7420 also lands on the LAN Brain, so a rebinding that slipped past the
        // policy would show up as a request there.
        VelvetBrainClient.httpCustomizer = {
            it.socketFactory(
                RemapSocketFactory(mapOf((lanAddress to 7420) to lan, (InetAddress.getByName("127.0.0.1") to 7420) to lan)),
            )
        }
        MainActivity.brainHostResolver = { host ->
            if (host == "brain-b.lan") listOf(lanAddress) else throw java.net.UnknownHostException()
        }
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
        MainActivity.brainHostResolver = originalResolver
        VelvetBrainClient.httpCustomizer = { it }
        lanHealthGate?.countDown()
        runCatching { brain.shutdown() }
        runCatching { lanBrain.shutdown() }
    }

    private val brainUrl: String get() = BrainUrls.normalize(brain.url("/").toString())!!

    /** Debug builds take `--es brain_url`, which saves it as an explicit (hand-set) address. */
    private fun boot(): MainActivity {
        controller = Robolectric.buildActivity(
            MainActivity::class.java,
            Intent(app, MainActivity::class.java).putExtra(MainActivity.EXTRA_BRAIN_URL, brainUrl),
        ).setup()
        return controller!!.get()
    }

    private fun settle() {
        repeat(12) {
            shadowOf(Looper.getMainLooper()).idle()
            Thread.sleep(10)
        }
    }

    private fun await(what: String, condition: () -> Boolean) {
        val deadline = System.currentTimeMillis() + 15_000
        while (!condition()) {
            check(System.currentTimeMillis() < deadline) { "Timed out waiting for $what" }
            shadowOf(Looper.getMainLooper()).idle()
            Thread.sleep(20)
        }
    }

    private fun openDialog(activity: MainActivity): AlertDialog {
        activity.onEngineCommand("""{"cmd":"edit_brain_url"}""")
        shadowOf(Looper.getMainLooper()).idle()
        val dialog = ShadowAlertDialog.getLatestAlertDialog() as AlertDialog
        assertTrue(dialog.isShowing)
        return dialog
    }

    private fun input(dialog: AlertDialog): EditText = find(dialog.window!!.decorView) { it is EditText } as EditText

    private fun find(view: View, match: (View) -> Boolean): View? = when {
        match(view) -> view
        view is ViewGroup -> (0 until view.childCount).firstNotNullOfOrNull { find(view.getChildAt(it), match) }
        else -> null
    }

    private fun events(name: String) =
        ShadowLog.getLogsForTag(VelvetStateLog.TAG).map { JSONObject(it.msg) }.filter { it.getString("event") == name }

    private fun forcedOverlayEnabled(activity: MainActivity): Boolean {
        val playback = MainActivity::class.java.getDeclaredField("playback").apply { isAccessible = true }.get(activity)
        return VelvetPlaybackController::class.java.getDeclaredField("forcedOverlayEnabled")
            .apply { isAccessible = true }.getBoolean(playback)
    }

    @Test
    fun theDialogPrefillsTheManualAddressAndRefusesBadInputInline() {
        val activity = boot()
        val dialog = openDialog(activity)
        val field = input(dialog)
        assertEquals("prefilled from prefs, not the engine's buffer", brainUrl, field.text.toString())

        for ((typed, reason) in listOf(
            "127.0.0.1" to ManualBrainUrl.Reason.LOOPBACK,
            "8.8.8.8" to ManualBrainUrl.Reason.CLEARTEXT_PUBLIC,
            "http://admin:pw@192.168.1.50" to ManualBrainUrl.Reason.USERINFO,
            "ftp://192.168.1.50" to ManualBrainUrl.Reason.BAD_SCHEME,
        )) {
            field.setText(typed)
            dialog.getButton(AlertDialog.BUTTON_POSITIVE).performClick()
            settle()
            assertEquals(typed, reason.message, field.error?.toString())
            assertTrue("validation never closes the dialog", dialog.isShowing)
        }
        assertEquals(brainUrl, prefs().getString(MainActivity.PREF_BRAIN_URL, null))
        assertEquals(BrainSource.EXPLICIT.wire, prefs().getString(MainActivity.PREF_BRAIN_SOURCE, null))
        // A second edit_brain_url while it is open does not stack another dialog.
        activity.onEngineCommand("""{"cmd":"edit_brain_url"}""")
        shadowOf(Looper.getMainLooper()).idle()
        assertTrue(ShadowAlertDialog.getLatestAlertDialog() === dialog)
    }

    @Test
    fun aHostnameIsVettedOffTheMainThreadBeforeAnyProbe() {
        MainActivity.brainHostResolver = { listOf(InetAddress.getByName("127.0.0.1")) }
        val activity = boot()
        val dialog = openDialog(activity)
        val field = input(dialog)
        field.setText("sneaky.lan")
        dialog.getButton(AlertDialog.BUTTON_POSITIVE).performClick()
        await("resolved-address refusal") { field.error != null }
        assertEquals(ManualBrainUrl.Reason.LOOPBACK.message, field.error.toString())
        assertTrue(dialog.isShowing)
        assertTrue(dialog.getButton(AlertDialog.BUTTON_POSITIVE).isEnabled)
        assertEquals(brainUrl, prefs().getString(MainActivity.PREF_BRAIN_URL, null))
    }

    @Test
    fun useAutomaticDiscoveryForgetsTheManualAddressAndStartsLooking() {
        val activity = boot()
        prefs().edit().putString(MainActivity.PREF_BRAIN_NAME, "Den").putString(MainActivity.PREF_BRAIN_ID, "brain-a").commit()
        val dialog = openDialog(activity)
        dialog.getButton(AlertDialog.BUTTON_NEUTRAL).performClick()
        settle()
        assertFalse(dialog.isShowing)
        for (key in listOf(MainActivity.PREF_BRAIN_URL, MainActivity.PREF_BRAIN_SOURCE, MainActivity.PREF_BRAIN_NAME, MainActivity.PREF_BRAIN_ID)) {
            assertNull(key, prefs().getString(key, null))
        }
        assertEquals(1, events("brain_set_automatic").size)
        assertTrue("discovery restarted", events("discovery_started").isNotEmpty())
        assertEquals("no raw URL in the notice", "Looking for a Velvet Brain on your network…", activity.visibleNoticeText)
    }

    @Test
    fun resetSettingsKeepsTheManualBrainAddress() {
        val activity = boot()
        activity.onEngineCommand("""{"cmd":"reset_settings"}""")
        settle()
        assertEquals(brainUrl, prefs().getString(MainActivity.PREF_BRAIN_URL, null))
        assertEquals(BrainSource.EXPLICIT.wire, prefs().getString(MainActivity.PREF_BRAIN_SOURCE, null))
    }

    @Test
    fun translateForeignOffPersistsReachesPlaybackAtBootAndResetsToAuto() {
        val activity = boot()
        assertTrue(forcedOverlayEnabled(activity))
        activity.onEngineCommand(
            """{"cmd":"set_subtitle_settings","style":"minimal","size":"default","stream_styling":"velvet","translate_foreign":false}""",
        )
        assertFalse(prefs().getBoolean(MainActivity.PREF_SUB_TRANSLATE_FOREIGN, true))
        assertFalse(forcedOverlayEnabled(activity))
        assertFalse(activity.subtitleView.currentSettings.translateForeign)

        // A cold start applies the saved Off before any title plays.
        controller!!.pause().stop().destroy()
        val rebooted = boot()
        assertFalse(forcedOverlayEnabled(rebooted))

        rebooted.onEngineCommand("""{"cmd":"reset_settings"}""")
        settle()
        assertTrue(prefs().getBoolean(MainActivity.PREF_SUB_TRANSLATE_FOREIGN, false))
        assertTrue(forcedOverlayEnabled(rebooted))
    }

    private val trustFile get() = File(app.filesDir, "brain-trust.json")

    private fun pinned(): String? = trustFile.takeIf { it.exists() }?.let { JSONObject(it.readText()).getString("fingerprint") }

    /** Boots on the loopback Brain and waits until it has pinned its identity. */
    private fun bootPinned(): MainActivity = boot().also { await("Brain A pinned") { pinned() != null } }

    private fun brainError(activity: MainActivity): String? {
        val field = MainActivity::class.java.getDeclaredField("lastBrainStatus").apply { isAccessible = true }
        return (field.get(activity) as VelvetBrainClient.Status?)?.error
    }

    @Test
    fun aDifferentBrainIsRefusedInsideTheDialogAndTheWorkingAddressStays() {
        val activity = bootPinned()
        val pin = pinned()
        lanIdentity = TestBrainIdentity() // another Brain's key
        lanBrainId = "brain-b"
        val gate = CountDownLatch(1).also { lanHealthGate = it }

        val dialog = openDialog(activity)
        val field = input(dialog)
        field.setText("brain-b.lan")
        dialog.getButton(AlertDialog.BUTTON_POSITIVE).performClick()
        await("probe in flight") { "/health" in lanPaths }
        // P2-3: nothing on screen can change while the candidate is checked.
        assertFalse("address locked while probing", field.isEnabled)
        assertFalse(dialog.getButton(AlertDialog.BUTTON_POSITIVE).isEnabled)
        assertFalse(dialog.getButton(AlertDialog.BUTTON_NEUTRAL).isEnabled)
        gate.countDown()

        await("identity refusal") { field.error != null }
        val message = field.error.toString()
        assertEquals(VelvetBrainClient.CandidateProblem.DIFFERENT_BRAIN.message, message)
        assertFalse("no raw address in the message", message.contains("brain-b") || message.contains("10.77"))
        assertTrue("the signed identity was checked", "/api/v1/identity/challenge" in lanPaths)
        assertTrue("refusal keeps the dialog open", dialog.isShowing)
        assertTrue(field.isEnabled)
        assertTrue(dialog.getButton(AlertDialog.BUTTON_POSITIVE).isEnabled)
        assertTrue(dialog.getButton(AlertDialog.BUTTON_NEUTRAL).isEnabled)
        assertEquals("brain-b.lan", field.text.toString())
        // The working Brain, its source and its pin are untouched.
        assertEquals(brainUrl, prefs().getString(MainActivity.PREF_BRAIN_URL, null))
        assertEquals(BrainSource.EXPLICIT.wire, prefs().getString(MainActivity.PREF_BRAIN_SOURCE, null))
        assertFalse(prefs().getBoolean(MainActivity.PREF_BRAIN_MANUAL, false))
        assertEquals(pin, pinned())
        assertEquals(1, events("brain_address_refused").size)
        assertTrue(events("brain_set_by_hand").isEmpty())
    }

    @Test
    fun aRememberedBrainIdThatDiffersIsRefusedBeforeAnyIdentityExchange() {
        val activity = bootPinned()
        prefs().edit().putString(MainActivity.PREF_BRAIN_ID, "brain-a").commit()
        lanBrainId = "brain-b" // same key, but /health names another Brain
        val dialog = openDialog(activity)
        val field = input(dialog)
        field.setText("brain-b.lan")
        dialog.getButton(AlertDialog.BUTTON_POSITIVE).performClick()
        await("brain_id refusal") { field.error != null }
        assertEquals(VelvetBrainClient.CandidateProblem.DIFFERENT_BRAIN.message, field.error.toString())
        assertFalse("/api/v1/identity/challenge" in lanPaths)
        assertTrue(dialog.isShowing)
        assertEquals(brainUrl, prefs().getString(MainActivity.PREF_BRAIN_URL, null))
        assertEquals("brain-a", prefs().getString(MainActivity.PREF_BRAIN_ID, null))
    }

    @Test
    fun theTrustedBrainAtANewAddressIsAdoptedWithoutTheAdbRepinAndPolicedAtConnect() {
        val activity = bootPinned()
        val pin = pinned()
        // An ADB re-provision was armed but never used; the dialog must not inherit it.
        prefs().edit().putBoolean(MainActivity.PREF_BRAIN_REPIN, true).commit()
        val dialog = openDialog(activity)
        input(dialog).setText("brain-b.lan")
        dialog.getButton(AlertDialog.BUTTON_POSITIVE).performClick()
        await("adopted") { !dialog.isShowing }

        assertEquals("http://brain-b.lan:7420", prefs().getString(MainActivity.PREF_BRAIN_URL, null))
        assertEquals(BrainSource.EXPLICIT.wire, prefs().getString(MainActivity.PREF_BRAIN_SOURCE, null))
        assertTrue(prefs().getBoolean(MainActivity.PREF_BRAIN_MANUAL, false))
        assertFalse("P1-2: the pending repin is withdrawn", prefs().contains(MainActivity.PREF_BRAIN_REPIN))
        val client = MainActivity::class.java.getDeclaredField("brain").apply { isAccessible = true }.get(activity)
        assertFalse(
            VelvetBrainClient::class.java.getDeclaredField("allowRepin").apply { isAccessible = true }.getBoolean(client),
        )

        // The manual-source client resolves through the policy and reaches the LAN Brain.
        await("registered with the new address") { "/api/v1/devices/register" in lanPaths }
        assertEquals(pin, pinned())

        // DNS rebinding: the name now points at this TV. The next socket is refused before it opens.
        MainActivity.brainHostResolver = { listOf(InetAddress.getByName("127.0.0.1")) }
        val before = lanPaths.size
        activity.onEngineCommand("""{"cmd":"reconnect_brain"}""")
        await("rebinding refused") { brainError(activity) == ManualBrainUrl.Reason.LOOPBACK.message }
        settle()
        assertEquals("nothing reached the rebound address", before, lanPaths.size)
    }

    @Test
    fun useAutomaticDiscoveryWithdrawsAPendingAdbRepin() {
        val activity = boot()
        prefs().edit().putBoolean(MainActivity.PREF_BRAIN_REPIN, true).putBoolean(MainActivity.PREF_BRAIN_MANUAL, true).commit()
        val dialog = openDialog(activity)
        dialog.getButton(AlertDialog.BUTTON_NEUTRAL).performClick()
        settle()
        assertFalse(prefs().contains(MainActivity.PREF_BRAIN_REPIN))
        assertFalse(prefs().contains(MainActivity.PREF_BRAIN_MANUAL))
        val client = MainActivity::class.java.getDeclaredField("brain").apply { isAccessible = true }.get(activity)
        assertFalse(
            VelvetBrainClient::class.java.getDeclaredField("allowRepin").apply { isAccessible = true }.getBoolean(client),
        )
    }

    private fun fingerprintOf(identity: TestBrainIdentity): String {
        val nonce = BrainIdentity.nonce()
        return BrainIdentity.verify(nonce, identity.proof(nonce, false)).fingerprint
    }

    /** A TV that has never pinned a Brain (the default address is closed). */
    private fun bootUnpinned(): MainActivity {
        controller = Robolectric.buildActivity(MainActivity::class.java, Intent(app, MainActivity::class.java)).setup()
        assertNull(pinned())
        return controller!!.get()
    }

    private fun connectTo(activity: MainActivity, typed: String) {
        val dialog = openDialog(activity)
        input(dialog).setText(typed)
        dialog.getButton(AlertDialog.BUTTON_POSITIVE).performClick()
        await("adopted") { !dialog.isShowing }
    }

    @Test
    fun onAnUnpinnedTvTheDialogSavesTheVerifiedKeyWithTheAddressAndTheSessionPinsIt() {
        val activity = bootUnpinned()
        lanIdentity = TestBrainIdentity()
        lanBrainId = "brain-b"
        connectTo(activity, "brain-b.lan")

        val verified = fingerprintOf(lanIdentity)
        assertEquals("http://brain-b.lan:7420", prefs().getString(MainActivity.PREF_BRAIN_URL, null))
        assertTrue(prefs().getBoolean(MainActivity.PREF_BRAIN_MANUAL, false))
        assertEquals("saved with the address", verified, prefs().getString(MainActivity.PREF_BRAIN_MANUAL_PIN, null))
        assertEquals("brain-b", prefs().getString(MainActivity.PREF_BRAIN_ID, null))
        await("registered with the verified Brain") { "/api/v1/devices/register" in lanPaths }
        assertEquals(verified, pinned())
    }

    @Test
    fun onAnUnpinnedTvAKeySwappedInAfterTheProbeIsNeverPinned() {
        val activity = bootUnpinned()
        val checked = TestBrainIdentity()
        lanIdentity = checked
        lanBrainId = "brain-b"
        lanLiveIdentity = TestBrainIdentity() // the address answers with another key once the dialog closes
        connectTo(activity, "brain-b.lan")
        assertEquals(fingerprintOf(checked), prefs().getString(MainActivity.PREF_BRAIN_MANUAL_PIN, null))

        await("identity refused") { brainError(activity)?.startsWith("Brain identity changed") == true }
        activity.onEngineCommand("""{"cmd":"reconnect_brain"}""")
        await("refused again on reconnect") { lanChallenges.get() >= 3 }
        settle()
        assertNull("no other key was pinned", pinned())
        assertFalse("/api/v1/devices/register" in lanPaths)
        assertEquals(fingerprintOf(checked), prefs().getString(MainActivity.PREF_BRAIN_MANUAL_PIN, null))
    }

    @Test
    fun useAutomaticDiscoveryForgetsTheVerifiedManualKey() {
        val activity = bootUnpinned()
        prefs().edit().putBoolean(MainActivity.PREF_BRAIN_MANUAL, true).putString(MainActivity.PREF_BRAIN_MANUAL_PIN, "ab").commit()
        openDialog(activity).getButton(AlertDialog.BUTTON_NEUTRAL).performClick()
        settle()
        assertFalse(prefs().contains(MainActivity.PREF_BRAIN_MANUAL_PIN))
    }

    @Test
    fun withNoHandSetAddressTheFieldStartsEmptySoABareHostGetsThePort() {
        controller = Robolectric.buildActivity(MainActivity::class.java, Intent(app, MainActivity::class.java)).setup()
        val dialog = openDialog(controller!!.get())
        val field = input(dialog)
        assertEquals("", field.text.toString())
        assertEquals(MainActivity.BRAIN_URL_HINT, field.hint.toString())
        assertNotEquals("http://", field.text.toString())
        val typed = ManualBrainUrl.parse(MainActivity.BRAIN_URL_HINT.substringBefore(':')) as ManualBrainUrl.Result.Ok
        assertEquals("http://192.168.1.10:7420", typed.url)
    }
}
