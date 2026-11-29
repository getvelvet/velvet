@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package dev.bread.velvet

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import android.graphics.Color
import android.graphics.drawable.GradientDrawable
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import android.util.TypedValue
import android.view.Display
import android.view.Gravity
import android.view.KeyEvent
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.TextView
import androidx.media3.common.MimeTypes
import androidx.media3.ui.AspectRatioFrameLayout
import org.json.JSONArray
import org.json.JSONObject
import java.util.UUID

/**
 * Wires remote input, the brain, the player and the engine together. Layer order, bottom up:
 * video `SurfaceView`, translucent engine `GLSurfaceView`, then window views (subtitles,
 * notices, or the fallback canvas when there is no engine).
 */
class MainActivity :
    Activity(),
    VelvetBrainClient.Listener,
    VelvetPlaybackController.Listener,
    VelvetEngineView.Listener {

    private val main = Handler(Looper.getMainLooper())

    private lateinit var profile: VelvetDeviceProfile
    private lateinit var brain: VelvetBrainClient
    private lateinit var artwork: ArtworkLoader
    private lateinit var playback: VelvetPlaybackController
    private lateinit var root: FrameLayout
    private lateinit var subtitles: VelvetSubtitleView
    private lateinit var notice: TextView

    internal val subtitleView: VelvetSubtitleView get() = subtitles
    internal val playbackMode: VelvetPlaybackController.Mode get() = playback.mode

    /** Where UI data goes; null while the fallback canvas is showing. Tests record it here. */
    @Volatile
    internal var engine: EngineLink? = null

    /** The same engine as a view, for lifecycle calls. */
    private var engineView: VelvetEngineView? = null
    private var fallback: VelvetFallbackView? = null
    private var fallbackState = VelvetFallbackView.State()

    private var brainUrl = ""
    private var artworkBase = ""
    private var started = false

    // ---- LAN brain discovery (see BrainDiscovery) ----
    private var brainSource = BrainSource.DEFAULT

    /** The saved brain's advertised name; rediscovery prefers a brain that still has it. */
    private var brainName: String? = null
    private var brainId: String? = null

    /** Created on first use, so a TV with an explicit brain never touches NsdManager. */
    private var brainDiscovery: BrainDiscovery? = null

    /** The current brain has answered since [connect]. */
    private var brainReachable = false

    /** The current brain has failed to answer since [connect], and has not answered since. */
    private var brainFailed = false
    private var lookingNoticeShown = false

    /** Bumped by [stopBrainDiscovery]; orphans `/health` probes still in flight. */
    private var discoveryGeneration = 0

    /** A verified brain not adopted yet, in case the current one still answers. */
    private var heldBrain: DiscoveredBrain? = null

    /** A brain chosen while a feature was playing, adopted once it stops. */
    private var deferredBrain: DiscoveredBrain? = null
    private var rescanPending = false
    private var rescanDelayMs = RESCAN_MIN_MS

    /** Shown once the adopted brain actually answers. */
    private var announceOnConnect: String? = null

    /** The [PREF_PROVISION_SEQ] this activity has caught up with. */
    private var seenProvisionSeq = 0L

    /** A [recreate] is on its way; nothing else needs re-reading until it arrives. */
    private var recreating = false

    /**
     * Hears [ProvisioningReceiver] commit while the activity is started. It's a field because
     * SharedPreferences only holds its listeners weakly.
     */
    private val provisionListener = SharedPreferences.OnSharedPreferenceChangeListener { _, key ->
        if (key == PREF_PROVISION_SEQ) catchUpWithProvisioning()
    }

    private val rescan = Runnable {
        rescanPending = false
        startBrainDiscovery()
    }

    private val discoveryListener = object : BrainDiscovery.Listener {
        override fun onBrainDiscovered(brain: DiscoveredBrain) = onLanBrain(brain)

        override fun onScanFinished(outcome: BrainDiscovery.ScanOutcome, brainsFound: Int) =
            onLanScanFinished(outcome, brainsFound)
    }

    private var homeText: String? = null
    private var home: JSONObject? = null
    private var searchResults: Pair<String, JSONArray>? = null
    private val mediaIndex = HashMap<String, JSONObject>()

    /** Titles from feeds and series screens. A home refresh rebuilds the index, not these. */
    private val browsedItems = object : LinkedHashMap<String, JSONObject>(64, 0.75f, true) {
        override fun removeEldestEntry(eldest: Map.Entry<String, JSONObject>) = size > MAX_BROWSED_ITEMS
    }
    private val episodeProgress = EpisodeProgress()
    private val responses = ResponseCache(SystemClock::elapsedRealtime)
    private var discoveryLoaded = false

    /** The most recent resolve, which `play_stream` commands pick from. */
    private var sources: Pair<PlayContext, JSONObject>? = null

    /** [sources] answered a "play from the beginning", so a pick from it starts at zero too. */
    private var sourcesFromBeginning = false

    /** Remaining ranked candidates to auto-try if #1 is a fake/corrupt/unplayable container. */
    private val autoPlayFallbacks = ArrayDeque<JSONObject>()
    private var autoPlayContext: PlayContext? = null
    private var autoPlayStartSecs = 0.0
    private var autoPlayFallbackGen = -1

    // Bumping a generation orphans the matching in-flight request.
    private var playGeneration = 0
    private var sourcesGeneration = 0
    private var trailerGeneration = 0
    private var searchGeneration = 0
    // These outlive cancelPending(): pressing play must not strand a screen that is loading.
    private var feedGeneration = 0
    private var feedAppendGeneration = 0
    private var seriesGeneration = 0
    private var seasonGeneration = 0
    private var seriesRefreshGeneration = 0
    private var playPending = false

    /** The engine is showing a source picker over the video, so Back belongs to it. */
    private var sourcePickerOpen = false

    /** The engine's picker is on its loading state, waiting for a resolve. */
    private var sourcesPending = false

    /** The engine asked for a trailer and still believes it is loading or playing. */
    private var trailerRequested = false
    private var resumed = false

    /** The series screen the engine last asked for, so it can be refreshed after playback. */
    private data class ShownSeries(val tmdbId: Long, val mediaId: String?, val season: Int?)

    private var shownSeries: ShownSeries? = null
    private var backPressSeen = false
    private var trailerKeyAt = Long.MIN_VALUE / 2
    /** A `set_trailer_muted` that may arrive while the trailer is still being looked up. */
    private var trailerMuteOverride: Boolean? = null
    private var lastTrailerMuted = true
    private var lastInputAt = Long.MIN_VALUE / 2

    private var trackNote: String? = null
    private var trackNoteUntil = 0L
    private var lastProgressAt = 0L
    private var wasPaused = false
    private var lastDeviceStateKey = ""
    private var lastDeviceStateAt = 0L

    private val select by lazy {
        SelectPressTracker(
            schedule = { task, delay -> main.postDelayed(task, delay) },
            cancel = { main.removeCallbacks(it) },
            onSelect = { onInput(DpadAction.SELECT) },
            onLongSelect = { onInput(DpadAction.LONG_SELECT) },
        )
    }

    private val ticker = object : Runnable {
        override fun run() {
            syncPlayback()
            main.postDelayed(this, TICK_MS)
        }
    }

    private val hideNotice = Runnable { notice.visibility = View.GONE }

    // ---- Lifecycle ------------------------------------------------------------------------

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // A recreate or restore hands back the original launch intent; its extras were
        // applied the first time, and re-applying them would undo anything provisioned since.
        if (savedInstanceState == null) applyIntentExtras(intent)
        seenProvisionSeq = provisionSeq()
        profile = buildProfile()
        val choice = readBrainChoice()
        brainUrl = choice.url
        brainSource = choice.source
        brainName = choice.name
        brainId = choice.id

        brain = VelvetBrainClient(cacheDir, filesDir, profile, this)
        artwork = ArtworkLoader(brain.http) { key, art, priority ->
            engine?.uploadTexture(key, art, priority)?.forEach { artwork.forget(it) }
        }
        val videoFrame = buildViews()
        val videoSurface = videoFrame.getChildAt(0) as SurfaceView
        playback = VelvetPlaybackController(
            this, { brainUrl }, profile.audioOutput, videoSurface, videoFrame, subtitles, this,
        )

        val loadError = VelvetNativeBridge.loadError
        if (loadError == null) attachEngine() else attachFallback(loadError)
        setContentView(root)
        Log.i(TAG, "Velvet ${profile.model} audio=${profile.audioOutput.wire} brain=$brainUrl (${brainSource.wire})")
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        applyIntentExtras(intent)
        syncSavedSettings()
    }

    override fun onStart() {
        super.onStart()
        preferences().registerOnSharedPreferenceChangeListener(provisionListener)
        // Provisioned while stopped. Before `started`, so a brain switch here doesn't connect
        // twice: connect() below picks up the new brain.
        catchUpWithProvisioning()
        started = true
        rescanDelayMs = RESCAN_MIN_MS
        connect()
        main.post(ticker)
    }

    override fun onResume() {
        super.onResume()
        resumed = true
        engineView?.onResume()
        hideSystemBars()
    }

    override fun onPause() {
        resumed = false
        select.reset()
        endTrailer() // an audible trailer must not carry on behind another window
        playback.pause()
        engineView?.onPause()
        super.onPause()
    }

    override fun onStop() {
        started = false
        preferences().unregisterOnSharedPreferenceChangeListener(provisionListener)
        stopBrainDiscovery() // never scan, or hold the multicast lock, from the background
        cancelForStop()
        // Release before stopping the client so the final progress report goes out.
        playback.release()
        syncPlayback()
        main.removeCallbacks(ticker)
        brain.stop()
        super.onStop()
    }

    override fun onDestroy() {
        stopBrainDiscovery()
        brainDiscovery?.shutdown()
        brainDiscovery = null
        main.removeCallbacksAndMessages(null)
        engineView?.destroyEngine()
        engine = null
        artwork.shutdown()
        brain.shutdown()
        super.onDestroy()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) hideSystemBars() else select.reset()
    }

    // ---- Setup ----------------------------------------------------------------------------

    private fun preferences() = getSharedPreferences(PREFS, MODE_PRIVATE)

    private fun loadCaptionSettings(): CaptionSettings {
        val prefs = preferences()
        return CaptionSettings(
            style = CaptionStyle.fromWire(prefs.getString(PREF_SUB_STYLE, null)) ?: CaptionStyle.GLASS,
            size = CaptionSize.fromWire(prefs.getString(PREF_SUB_SIZE, null)) ?: CaptionSize.DEFAULT,
            streamStyling = StreamStyling.fromWire(prefs.getString(PREF_SUB_STREAM_STYLING, null))
                ?: StreamStyling.VELVET,
            reducedMotion = prefs.getBoolean(PREF_REDUCED_MOTION, false),
        )
    }

    private fun saveCaptionSettings(settings: CaptionSettings) {
        preferences().edit()
            .putString(PREF_SUB_STYLE, settings.style.wire)
            .putString(PREF_SUB_SIZE, settings.size.wire)
            .putString(PREF_SUB_STREAM_STYLING, settings.streamStyling.wire)
            .putBoolean(PREF_REDUCED_MOTION, settings.reducedMotion)
            .apply()
    }

    /**
     * `--es brain_url` / `--es audio_output` on the launch intent, for debug builds only. The
     * activity is exported, so any app on the TV could send them; a release build ignores
     * every extra that would change a setting and is provisioned over ADB through
     * [ProvisioningReceiver] instead.
     */
    private fun applyIntentExtras(intent: Intent?) {
        intent ?: return
        val parsed = Provisioning.parse(intent)
        if (parsed is Provisioning.Parsed.Invalid && parsed.error == Provisioning.NOTHING_TO_PROVISION) return
        if (!launchExtrasAllowed()) {
            Log.w(TAG, "Ignoring launch extras in a release build; provision over ADB with ${ProvisioningReceiver.ACTION_PROVISION}")
            val keys = (parsed as? Provisioning.Parsed.Valid)?.request?.keys
            VelvetStateLog.emit("launch_extras_ignored", "extras" to keys?.let { JSONArray(it) })
            return
        }
        when (parsed) {
            is Provisioning.Parsed.Invalid -> Log.w(TAG, "Ignoring launch extras: ${parsed.message}")
            // The caller re-reads preferences straight after, so an in-memory apply is enough.
            is Provisioning.Parsed.Valid -> Provisioning.save(preferences(), parsed.request, durable = false)
        }
    }

    private fun provisionSeq(): Long = preferences().getLong(PREF_PROVISION_SEQ, 0L)

    /** Applies whatever [ProvisioningReceiver] saved since this activity last looked. */
    private fun catchUpWithProvisioning() {
        val seq = provisionSeq()
        if (seq == seenProvisionSeq) return
        seenProvisionSeq = seq
        syncSavedSettings()
    }

    /**
     * Re-reads the saved brain and audio output after launch extras or provisioning changed
     * them. A different audio output rebuilds the activity, since the player is set up for one.
     */
    private fun syncSavedSettings() {
        if (recreating) return
        if (buildProfile().audioOutput != profile.audioOutput) {
            recreating = true
            recreate()
            return
        }
        val choice = readBrainChoice()
        brainSource = choice.source
        brainName = choice.name
        brainId = choice.id
        // An explicit brain always wins over whatever discovery is doing.
        if (!brainSource.mayDiscover) stopBrainDiscovery()
        if (choice.url != brainUrl) {
            switchBrain(choice.url)
        } else if (brainFailed) {
            startBrainDiscovery() // `brain_url auto` on a brain that is not answering
        }
    }

    private data class BrainChoice(
        val url: String,
        val source: BrainSource,
        val name: String?,
        val id: String?,
    )

    private fun readBrainChoice(): BrainChoice {
        val prefs = preferences()
        val saved = prefs.getString(PREF_BRAIN_URL, null)
        return BrainChoice(
            url = saved ?: BrainUrls.normalize(defaultBrainUrl()).orEmpty(),
            source = BrainSource.of(saved, prefs.getString(PREF_BRAIN_SOURCE, null)),
            name = prefs.getString(PREF_BRAIN_NAME, null),
            id = prefs.getString(PREF_BRAIN_ID, null),
        )
    }

    private fun buildProfile(): VelvetDeviceProfile {
        val prefs = preferences()
        val deviceId = prefs.getString(PREF_DEVICE_ID, null) ?: run {
            val slug = Build.DEVICE.lowercase().filter { it.isLetterOrDigit() }.ifEmpty { "tv" }
            "$slug-${UUID.randomUUID().toString().take(8)}".also {
                prefs.edit().putString(PREF_DEVICE_ID, it).apply()
            }
        }
        return DeviceProfiles.resolve(
            Build.MODEL.orEmpty(), Build.DEVICE.orEmpty(), deviceId, ::probeCodecs,
            prefs.getString(PREF_AUDIO_OUTPUT, null),
        )
    }

    private fun probeCodecs(): CodecSupport {
        val types = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
            .filterNot { it.isEncoder }
            .flatMap { it.supportedTypes.asList() }
            .map { it.lowercase() }
            .toSet()
        @Suppress("DEPRECATION")
        val hdrTypes = windowManager.defaultDisplay.hdrCapabilities?.supportedHdrTypes ?: IntArray(0)
        return CodecSupport(
            hevc = MediaFormat.MIMETYPE_VIDEO_HEVC in types,
            av1 = "video/av01" in types,
            dolbyVision = "video/dolby-vision" in types,
            hdr10 = Display.HdrCapabilities.HDR_TYPE_HDR10 in hdrTypes,
        )
    }

    private fun buildViews(): AspectRatioFrameLayout {
        root = FrameLayout(this)
        val videoFrame = AspectRatioFrameLayout(this)
        videoFrame.resizeMode = AspectRatioFrameLayout.RESIZE_MODE_FIT
        videoFrame.addView(SurfaceView(this), FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        root.addView(videoFrame, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT, Gravity.CENTER))

        subtitles = VelvetSubtitleView(this)
        subtitles.setSettings(loadCaptionSettings())
        root.addView(subtitles, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))

        notice = TextView(this)
        notice.setTextColor(Color.parseColor("#F2EFEA"))
        notice.setTextSize(TypedValue.COMPLEX_UNIT_PX, resources.displayMetrics.heightPixels / 1080f * 24)
        notice.background = GradientDrawable().apply {
            setColor(Color.parseColor("#F2181310"))
            setStroke(2, Color.parseColor("#38F2EFEA"))
            cornerRadius = 999f
        }
        val pad = resources.displayMetrics.heightPixels / 1080 * 20
        notice.setPadding(pad * 2, pad, pad * 2, pad)
        notice.visibility = View.GONE
        root.addView(
            notice,
            FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT, Gravity.TOP or Gravity.CENTER_HORIZONTAL)
                .apply { topMargin = resources.displayMetrics.heightPixels / 20 },
        )
        return videoFrame
    }

    /** Surfaces sit right above the video; subtitles and notices stay on top of both. */
    private fun attachEngine() {
        val view = VelvetEngineView(this, this)
        val saved = loadCaptionSettings()
        view.setSubtitleSettings(saved.style.wire, saved.size.wire, saved.streamStyling.wire)
        engine = view
        engineView = view
        root.addView(view, 1, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
    }

    private fun attachFallback(reason: String) {
        val view = VelvetFallbackView(this, reason)
        fallback = view
        root.addView(view, 1, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        fallbackState = fallbackState.copy(
            deviceLine = "${profile.name} · ${profile.model} · ${profile.audioOutput.label} · ${profile.deviceId}",
        )
        updateFallback { it.copy(brainUrl = brainUrl) }
    }

    private fun updateFallback(change: (VelvetFallbackView.State) -> VelvetFallbackView.State) {
        fallbackState = change(fallbackState)
        fallback?.state = fallbackState
    }

    private fun hideSystemBars() {
        @Suppress("DEPRECATION")
        window.decorView.systemUiVisibility = View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY or
            View.SYSTEM_UI_FLAG_FULLSCREEN or View.SYSTEM_UI_FLAG_HIDE_NAVIGATION or
            View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN or View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION or
            View.SYSTEM_UI_FLAG_LAYOUT_STABLE
    }

    private fun connect() {
        if (artworkBase != brainUrl) {
            artworkBase = brainUrl
            artwork.reset(brainUrl)
        }
        updateFallback { it.copy(brainUrl = brainUrl) }
        brainReachable = false
        brainFailed = false
        lookingNoticeShown = false
        brain.start(brainUrl)
        loadDiscovery()
        // A TV that was never pointed anywhere starts looking at once; the brain it is
        // trying may still answer first, and then the scan just stops.
        if (brainSource == BrainSource.DEFAULT) startBrainDiscovery()
    }

    private fun loadDiscovery() {
        brain.fetchDiscovery { result ->
            result.onSuccess { (raw, catalog) ->
                if (catalog.optJSONArray("categories") == null) return@onSuccess
                discoveryLoaded = true
                engine?.setDiscoveryJson(raw)
            }.onFailure { Log.w(TAG, "Discovery unavailable: ${it.message}") }
        }
    }

    private fun switchBrain(next: String, notice: String? = "Brain: $next") {
        stopEverything()
        brainUrl = next
        // Nothing from the old brain may survive into the new one.
        homeText = null
        home = null
        searchResults = null
        sources = null
        mediaIndex.clear()
        browsedItems.clear()
        episodeProgress.clear()
        responses.clear()
        shownSeries = null
        seriesRefreshGeneration++
        discoveryLoaded = false
        feedGeneration++
        feedAppendGeneration++
        seriesGeneration++
        seasonGeneration++
        engine?.setDiscoveryJson(JSONObject().put("categories", JSONArray()).toString())
        engine?.setHomeJson(JSONObject().put("brain_name", "").put("rails", JSONArray()).toString())
        engine?.setPairingJson("{}")
        updateFallback { it.copy(pairCode = null, remoteUrl = null, library = null, status = null) }
        brainReachable = false
        brainFailed = false
        notice?.let { showNotice(it) }
        if (started) connect()
    }

    // ---- LAN brain discovery -------------------------------------------------------------

    private fun startBrainDiscovery() {
        if (!started || !brainSource.mayDiscover || brainReachable || rescanPending) return
        val finder = brainDiscovery ?: discoveryFactory(this, discoveryListener).also { brainDiscovery = it }
        if (finder.isScanning) return
        if (finder.start()) {
            VelvetStateLog.emit("discovery_started", "brain_url" to brainUrl, "source" to brainSource.wire)
        }
    }

    /** Stops scanning, forgets held brains and orphans probes. Safe to call at any time. */
    private fun stopBrainDiscovery() {
        main.removeCallbacks(rescan)
        rescanPending = false
        discoveryGeneration++
        heldBrain = null
        deferredBrain = null
        brainDiscovery?.stop()
    }

    private fun onLanBrain(found: DiscoveredBrain) {
        VelvetStateLog.emit(
            "brain_discovered",
            "name" to found.name, "id" to found.id, "url" to found.url, "host" to found.host,
            "port" to found.port, "auth_required" to found.authRequired, "version" to found.version,
        )
        if (found.authRequired) {
            // TV clients do not yet carry a bearer token; skip auth-required brains during
            // zero-touch LAN adoption rather than adopting a brain that rejects every API call.
            VelvetStateLog.emit("brain_skipped_auth_required", "name" to found.name, "url" to found.url)
            return
        }
        if (found.url == brainUrl) return // the one already being tried; its retries will reach it
        val generation = discoveryGeneration
        // Only a brain that really answers, as the brain it advertised, may replace the configured one.
        brain.probeHealth(found.url) { reply ->
            if (generation != discoveryGeneration || !started) return@probeHealth
            val verified = reply?.let { HealthReplies.verify(found, it) }
            VelvetStateLog.emit(
                "brain_probe",
                "name" to found.name, "url" to found.url, "healthy" to (verified != null),
                "brain_id" to reply?.brainId,
                "reason" to when {
                    reply == null -> "unhealthy"
                    verified == null -> "brain_id_mismatch"
                    else -> null
                },
            )
            if (verified != null) onBrainVerified(verified)
        }
    }

    private fun onBrainVerified(found: DiscoveredBrain) {
        if (brainReachable) {
            stopBrainDiscovery() // the configured brain answered meanwhile
            return
        }
        val preferred = isPreferred(found)
        if (preferred && brainFailed) {
            adoptBrain(found)
        } else if (heldBrain?.let(::isPreferred) != true && (preferred || heldBrain == null)) {
            // Wait for the configured brain to fail, or the scan to end, before switching.
            heldBrain = found
        }
    }

    /** Rediscovering a saved brain, pin on stable brain ID when known, else advertised name. */
    private fun isPreferred(found: DiscoveredBrain): Boolean = when {
        brainId != null -> found.id == brainId
        brainName != null -> found.name == brainName
        else -> true
    }

    private fun onLanScanFinished(outcome: BrainDiscovery.ScanOutcome, brainsFound: Int) {
        VelvetStateLog.emit("discovery_finished", "outcome" to outcome.wire, "brains_found" to brainsFound)
        val held = heldBrain
        if (held != null && brainFailed && !brainReachable) {
            adoptBrain(held) // nothing better turned up
            return
        }
        if (!started || !brainSource.mayDiscover || brainReachable) return
        rescanPending = true
        main.postDelayed(rescan, rescanDelayMs)
        rescanDelayMs = (rescanDelayMs * 2).coerceAtMost(RESCAN_MAX_MS)
    }

    private fun adoptBrain(found: DiscoveredBrain) {
        // Switching brains stops playback. A feature streaming straight from its CDN can
        // outlive the brain going away, so it finishes first.
        if (playback.mode == VelvetPlaybackController.Mode.MEDIA) {
            deferredBrain = found
            return
        }
        stopBrainDiscovery()
        val editor = preferences().edit()
            .putString(PREF_BRAIN_URL, found.url)
            .putString(PREF_BRAIN_SOURCE, BrainSource.DISCOVERED.wire)
            .putString(PREF_BRAIN_NAME, found.name)
        if (found.id != null) editor.putString(PREF_BRAIN_ID, found.id) else editor.remove(PREF_BRAIN_ID)
        editor.apply()
        brainSource = BrainSource.DISCOVERED
        brainName = found.name
        brainId = found.id
        announceOnConnect = found.name
        VelvetStateLog.emit(
            "brain_adopted", "name" to found.name, "url" to found.url, "auth_required" to found.authRequired,
        )
        switchBrain(found.url, notice = null)
    }

    private fun onBrainReachable() {
        if (brainReachable) return
        brainReachable = true
        brainFailed = false
        rescanDelayMs = RESCAN_MIN_MS
        stopBrainDiscovery()
        VelvetStateLog.emit("brain_connected", "url" to brainUrl, "name" to brainName, "source" to brainSource.wire)
        announceOnConnect?.let {
            announceOnConnect = null
            showNotice(connectedNotice(it))
        }
    }

    private fun connectedNotice(name: String) =
        if (name.contains("velvet", ignoreCase = true)) "Connected to $name" else "Connected to Velvet Brain “$name”"

    private fun onBrainUnreachable() {
        brainReachable = false
        brainFailed = true
        if (!started || !brainSource.mayDiscover) return
        heldBrain?.let { held ->
            if (isPreferred(held)) {
                adoptBrain(held)
                return
            }
        }
        if (!lookingNoticeShown && brainSource == BrainSource.DEFAULT) {
            lookingNoticeShown = true
            showNotice("Looking for a Velvet Brain on your network…")
        }
        startBrainDiscovery()
    }

    // ---- Remote input ---------------------------------------------------------------------

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        val key = RemoteKey.fromKeyCode(event.keyCode) ?: return super.dispatchKeyEvent(event)
        val down = event.action == KeyEvent.ACTION_DOWN
        val firstDown = down && event.repeatCount == 0
        when (key) {
            RemoteKey.SELECT -> if (down) select.down(event.repeatCount) else select.up(event.isCanceled)
            // Arrows auto-repeat for fast scrolling.
            RemoteKey.UP -> if (down) onInput(DpadAction.UP)
            RemoteKey.DOWN -> if (down) onInput(DpadAction.DOWN)
            RemoteKey.LEFT -> if (down) onInput(DpadAction.LEFT)
            RemoteKey.RIGHT -> if (down) onInput(DpadAction.RIGHT)
            // Act on release so the matching key-up cannot leak to whatever shows next.
            RemoteKey.BACK -> if (down) {
                if (firstDown) backPressSeen = true
            } else if (backPressSeen) {
                backPressSeen = false
                if (!event.isCanceled) onInput(DpadAction.BACK)
            }
            RemoteKey.MENU -> if (firstDown) onInput(DpadAction.LONG_SELECT)
            RemoteKey.TRAILER -> if (firstDown) onInput(DpadAction.TRAILER)
            RemoteKey.PLAY_PAUSE -> if (firstDown) {
                if (playback.mode == VelvetPlaybackController.Mode.MEDIA) {
                    touchOsd()
                    playback.toggle()
                } else {
                    onInput(DpadAction.PLAY_PAUSE)
                }
            }
            RemoteKey.PLAY -> if (firstDown) {
                if (playback.mode == VelvetPlaybackController.Mode.MEDIA) {
                    touchOsd()
                    playback.play()
                } else {
                    onInput(DpadAction.PLAY_PAUSE)
                }
            }
            RemoteKey.PAUSE -> if (firstDown) {
                touchOsd()
                playback.pause()
            }
            RemoteKey.STOP -> if (firstDown) stopEverything()
            // Holding scrubs, but not at the raw key-repeat rate.
            RemoteKey.FAST_FORWARD -> if (down && event.repeatCount % SCRUB_REPEAT_STRIDE == 0) skip(SKIP_SECS)
            RemoteKey.REWIND -> if (down && event.repeatCount % SCRUB_REPEAT_STRIDE == 0) skip(-SKIP_SECS)
        }
        return true
    }

    /** One path for the physical remote and the phone remote. */
    private fun onInput(action: DpadAction) {
        val fallbackOsdVisible = playback.mode == VelvetPlaybackController.Mode.MEDIA &&
            (playback.snapshot().paused || SystemClock.elapsedRealtime() - lastInputAt < OSD_MS)
        if (action != DpadAction.BACK) touchOsd()
        updateFallback { it.copy(lastInput = action.wire.replace('_', ' ')) }
        if (action == DpadAction.TRAILER) trailerKeyAt = SystemClock.elapsedRealtime()
        val view = engine

        if (action == DpadAction.HOME) {
            stopEverything()
            shownSeries = null
            searchResults = null
            publishHome()
            view?.sendDpad(action)
            return
        }

        // Back on a picker that is still loading closes it, wherever it was opened from, and
        // the late answer must not bring it back.
        if (action == DpadAction.BACK && sourcesPending) {
            sourcePickerOpen = false
            abandonSources()
            return
        }

        if (playback.mode == VelvetPlaybackController.Mode.MEDIA) {
            when {
                action == DpadAction.PLAY_PAUSE -> playback.toggle()
                action == DpadAction.BACK && sourcePickerOpen -> {
                    sourcePickerOpen = false
                    sourcesGeneration++
                    view?.sendDpad(action)
                }
                action == DpadAction.BACK && view != null -> {
                    clearTrackNote()
                    view.sendDpad(action)
                }
                action == DpadAction.BACK -> {
                    if (fallbackOsdVisible) {
                        lastInputAt = Long.MIN_VALUE / 2
                        clearTrackNote()
                        if (playback.snapshot().paused) playback.play()
                        syncPlayback()
                    } else {
                        stopEverything()
                    }
                }
                view != null -> view.sendDpad(action)
                else -> fallbackPlaybackInput(action)
            }
            return
        }

        if (action == DpadAction.BACK && playPending) {
            cancelPending()
            showNotice("Cancelled")
            return
        }
        if (view != null) {
            view.sendDpad(action)
            return
        }
        when (action) {
            DpadAction.SELECT -> connect()
            DpadAction.BACK ->
                if (playback.mode == VelvetPlaybackController.Mode.TRAILER) playback.stopTrailer() else moveTaskToBack(true)
            else -> Unit
        }
    }

    private fun fallbackPlaybackInput(action: DpadAction) {
        when (action) {
            DpadAction.SELECT -> playback.toggle()
            DpadAction.LEFT -> playback.seekBy(-SKIP_SECS)
            DpadAction.RIGHT -> playback.seekBy(SKIP_SECS)
            DpadAction.UP -> cycleAudio()
            DpadAction.DOWN -> cycleSubtitle()
            else -> Unit
        }
    }

    private fun skip(deltaSecs: Double) {
        touchOsd()
        playback.seekBy(deltaSecs)
    }

    private fun touchOsd() {
        lastInputAt = SystemClock.elapsedRealtime()
    }

    private fun stopEverything() {
        cancelForStop()
        playback.stop()
    }

    /** [cancelPending] for when whatever is playing is about to be stopped too. */
    private fun cancelForStop() {
        // The engine closes a picker over video itself when playback stops under it. A Back
        // from here as well would act on the screen behind.
        if (playback.mode == VelvetPlaybackController.Mode.MEDIA) forgetSources()
        cancelPending()
    }

    private fun cancelPending() {
        playGeneration++
        abandonSources()
        sourcesGeneration++
        endTrailer()
        searchGeneration++
        sourcePickerOpen = false
        if (playPending) {
            playPending = false
            hideNotice.run()
        }
    }

    /** Drops a source lookup that is still in flight and closes the picker waiting on it. */
    private fun abandonSources() {
        if (!sourcesPending) return
        forgetSources()
        engine?.sendDpad(DpadAction.BACK)
    }

    private fun forgetSources() {
        sourcesPending = false
        sourcesGeneration++
    }

    /**
     * Stops any trailer, playing or still being looked up, for a reason the engine does not
     * know about, and tells it. Not for `stop_trailer`: the engine has already moved on then,
     * possibly to its next trailer.
     */
    private fun endTrailer() {
        trailerGeneration++
        playback.stopTrailer()
        if (!trailerRequested) return
        trailerRequested = false
        engine?.notifyTrailerStopped()
    }

    // ---- Engine ---------------------------------------------------------------------------

    override fun onEngineCommand(json: String) {
        if (!started) return
        val command = EngineCommand.parse(json)
        if (command == null) {
            Log.w(TAG, "Unrecognised engine command")
            return
        }
        when (command) {
            is EngineCommand.PlayMedia -> playMedia(
                command.mediaId, command.season, command.episode, null, command.startFromBeginning,
            )
            is EngineCommand.FetchStreams -> fetchStreams(command)
            is EngineCommand.PlayStream -> playStream(command)
            is EngineCommand.PlayTrailer -> playTrailer(command)
            EngineCommand.StopTrailer -> {
                trailerRequested = false
                trailerGeneration++
                playback.stopTrailer()
            }
            is EngineCommand.SetTrailerMuted -> {
                trailerMuteOverride = command.muted
                lastTrailerMuted = command.muted
                playback.setTrailerMuted(command.muted)
            }
            is EngineCommand.LoadFeed -> loadFeed(command)
            is EngineCommand.LoadSeries -> loadSeries(command)
            is EngineCommand.LoadSeason -> loadSeason(command)
            EngineCommand.PlaybackToggle -> playback.toggle()
            EngineCommand.PlaybackPlay -> playback.play()
            is EngineCommand.Seek ->
                if (command.relative) playback.seekBy(command.secs) else playback.seekTo(command.secs)
            EngineCommand.CycleAudio -> cycleAudio()
            EngineCommand.CycleSubtitle -> cycleSubtitle()
            is EngineCommand.Search -> search(command.query)
            EngineCommand.FetchPairing -> brain.fetchPairing {
                engine?.setPairingJson(EnginePayloads.REQUEST_FAILED)
            }
            is EngineCommand.LoadArt -> artwork.request(ArtRequest(command.key, ArtVariant.fromPath(command.key)))
            is EngineCommand.SetSubtitleSettings -> {
                val updated = CaptionSettings(
                    style = command.style,
                    size = command.size,
                    streamStyling = command.streamStyling,
                    reducedMotion = command.reducedMotion,
                )
                saveCaptionSettings(updated)
                subtitles.setSettings(updated)
            }
            is EngineCommand.CaptionSafeRect -> subtitles.setSafeRect(command.rect)
            EngineCommand.StopPlayback -> stopEverything()
            EngineCommand.Exit -> moveTaskToBack(true)
        }
    }

    override fun onEngineRecreated() {
        artwork.reset(brainUrl)
        val saved = loadCaptionSettings()
        engine?.setSubtitleSettings(saved.style.wire, saved.size.wire, saved.streamStyling.wire)
        publishHome() // without moving a search rail to the front
        home?.let { artwork.prefetch(ArtworkPlan.forHome(it)) }
        searchResults?.let { requestSearchArt(it.second) }
    }

    override fun onEngineFailed(reason: String) {
        val view = engineView ?: return
        engineView = null
        engine = null
        root.removeView(view)
        attachFallback(reason)
    }

    // ---- Brain ----------------------------------------------------------------------------

    override fun onHome(json: String, home: JSONObject, cached: Boolean) {
        homeText = json
        this.home = home
        val rails = home.optJSONArray("rails")?.objects().orEmpty()
        val items = rails.flatMap { it.optJSONArray("items")?.objects().orEmpty() }
        // Continue Watching comes first and carries progress; later duplicates must not erase it.
        mediaIndex.clear()
        for (item in items + searchResults?.second?.objects().orEmpty() + browsedItems.values) {
            val id = item.str("id") ?: continue
            val known = mediaIndex[id]
            if (known == null || (known.isNull("progress") && !item.isNull("progress"))) mediaIndex[id] = item
        }
        // The brain was unreachable when connect() asked.
        if (!cached && !discoveryLoaded) loadDiscovery()
        publishHome()
        if (engine != null) artwork.prefetch(ArtworkPlan.forHome(home))
        updateFallback {
            val source = if (cached) " (cached)" else ""
            fun count(n: Int, noun: String) = "$n $noun${if (n == 1) "" else "s"}"
            it.copy(library = "${count(rails.size, "rail")} · ${count(items.size, "title")}$source")
        }
    }

    private fun publishHome(newSearch: Boolean = false) {
        val search = searchResults
        val json = if (search != null) {
            SearchRail.compose(homeText, search.first, search.second, lead = newSearch)
        } else {
            homeText
        }
        json?.let { engine?.setHomeJson(it) }
    }

    override fun onStatus(status: VelvetBrainClient.Status) {
        updateFallback { it.copy(status = status) }
        when {
            status.reachable -> onBrainReachable()
            status.error != null -> onBrainUnreachable()
        }
    }

    override fun onPairing(info: JSONObject) {
        engine?.setPairingJson(info.toString())
        updateFallback {
            it.copy(
                pairCode = info.str("pair_code"),
                remoteUrl = info.str("remote_url"),
            )
        }
    }

    override fun onRemoteConnected() {
        lastDeviceStateKey = ""
        syncPlayback()
    }

    override fun onRemoteCommand(command: RemoteCommand) {
        when (command) {
            is RemoteCommand.Dpad -> onInput(command.action)
            is RemoteCommand.PlayMedia ->
                playMedia(command.mediaId, command.season, command.episode, command.streamId)
            is RemoteCommand.SearchText -> search(command.query)
            is RemoteCommand.Control -> {
                touchOsd()
                when (command.action) {
                    PlaybackAction.PLAY -> playback.play()
                    PlaybackAction.PAUSE -> playback.pause()
                    PlaybackAction.TOGGLE -> playback.toggle()
                    PlaybackAction.SEEK -> command.seekSecs?.let { playback.seekTo(it) }
                    PlaybackAction.STOP -> stopEverything()
                    PlaybackAction.AUDIO_TRACK_NEXT -> cycleAudio()
                    PlaybackAction.SUBTITLE_TRACK_NEXT -> cycleSubtitle()
                }
            }
        }
    }

    private fun search(query: String) {
        val generation = ++searchGeneration
        if (query.isBlank()) {
            searchResults = null
            publishHome()
            return
        }
        brain.search(query.trim()) { result ->
            if (generation != searchGeneration) return@search
            result.onSuccess { results ->
                for (item in results.objects()) item.str("id")?.let { mediaIndex.putIfAbsent(it, item) }
                searchResults = query.trim() to results
                publishHome(newSearch = true)
                requestSearchArt(results)
                if (engine == null) showNotice("${results.length()} results for “${query.trim()}”")
            }.onFailure { showNotice("Search failed: ${it.message}") }
        }
    }

    private fun requestSearchArt(results: JSONArray) {
        if (engine == null) return
        results.objects().take(SEARCH_ART).forEach { item ->
            item.str("poster_path")?.let { artwork.request(ArtRequest(it, ArtVariant.POSTER)) }
        }
    }

    // ---- Feeds and series -----------------------------------------------------------------

    /**
     * Answers from [responses] at once when it can, and otherwise asks the brain. [titles]
     * says whose progress an answer shows, or null if it is not worth keeping. A null [key]
     * is never cached.
     */
    private fun cachedFetch(
        key: String?,
        fetch: ((Result<Pair<String, JSONObject>>) -> Unit) -> Unit,
        titles: (JSONObject) -> Set<String>?,
        done: (Result<Pair<String, JSONObject>>) -> Unit,
    ) {
        if (key == null) return fetch(done)
        val hit = responses.get(key)
        if (hit != null) return done(Result.success(hit to JSONObject(hit)))
        val asked = responses.revision
        fetch { result ->
            // Before [done], which edits the parsed object.
            result.onSuccess { (raw, body) -> titles(body)?.let { responses.put(key, raw, it, asked) } }
            done(result)
        }
    }

    /** Only an answer with something in it: an empty one should be asked for again. */
    private fun showTitles(tmdbId: Long, body: JSONObject): Set<String>? =
        if (body.has("item") || (body.optJSONArray("episodes")?.length() ?: 0) > 0) {
            setOf(ResponseCache.showTag(tmdbId))
        } else {
            null
        }

    private fun loadFeed(command: EngineCommand.LoadFeed) {
        // A new feed also orphans the old one's next page. An append never orphans a first page.
        val appendGeneration = ++feedAppendGeneration
        val replaceGeneration = if (command.append) feedGeneration else ++feedGeneration
        cachedFetch(
            key = ResponseCache.feedKey(command.feed).takeIf { command.page == 1 && !command.append },
            fetch = { brain.fetchFeed(command.feed, command.page, it) },
            titles = { feed -> ResponseCache.feedTitles(feed).takeIf { it.isNotEmpty() } },
        ) { result ->
            if (replaceGeneration != feedGeneration) return@cachedFetch
            if (command.append && appendGeneration != feedAppendGeneration) return@cachedFetch
            result.onSuccess { (raw, feed) ->
                feed.optJSONArray("items")?.objects()?.forEach(::indexBrowsed)
                engine?.setFeedJson(raw, command.append)
                if (engine != null) {
                    artwork.prefetchNext(ArtworkPlan.forFeedPage(feed), newScreen = !command.append)
                }
            }.onFailure {
                engine?.setFeedJson(EnginePayloads.REQUEST_FAILED, command.append)
                showNotice("Could not load titles: ${it.message}")
            }
        }
    }

    private fun loadSeries(command: EngineCommand.LoadSeries) {
        val generation = ++seriesGeneration
        seasonGeneration++ // a season still loading belongs to the previous show
        shownSeries = ShownSeries(command.tmdbId, command.mediaId, null)
        cachedFetch(
            key = ResponseCache.seriesKey(command.tmdbId),
            fetch = { brain.fetchSeries(command.tmdbId, it) },
            titles = { showTitles(command.tmdbId, it) },
        ) { result ->
            if (generation != seriesGeneration) return@cachedFetch
            result.onSuccess { (raw, series) ->
                indexSeries(command.tmdbId, command.mediaId, series)
                shownSeries?.takeIf { it.tmdbId == command.tmdbId && it.season == null }?.let {
                    shownSeries = it.copy(season = series.intOrNull("active_season"))
                }
                engine?.setSeriesJson(raw)
                if (engine != null) artwork.prefetchNext(ArtworkPlan.forSeries(series))
            }.onFailure {
                engine?.setSeriesJson(EnginePayloads.REQUEST_FAILED)
                showNotice("Could not load episodes: ${it.message}")
            }
        }
    }

    private fun loadSeason(command: EngineCommand.LoadSeason) {
        val generation = ++seasonGeneration
        shownSeries = ShownSeries(
            command.tmdbId,
            shownSeries?.takeIf { it.tmdbId == command.tmdbId }?.mediaId,
            command.season,
        )
        cachedFetch(
            key = ResponseCache.seasonKey(command.tmdbId, command.season),
            fetch = { brain.fetchSeason(command.tmdbId, command.season, it) },
            titles = { showTitles(command.tmdbId, it) },
        ) { result ->
            if (generation != seasonGeneration) return@cachedFetch
            result.onSuccess { (raw, season) ->
                episodeProgress.rememberAll(command.tmdbId, season.optJSONArray("episodes"))
                engine?.setSeriesJson(raw)
                if (engine != null) artwork.prefetchNext(ArtworkPlan.forSeason(season))
            }.onFailure {
                engine?.setSeriesJson(EnginePayloads.REQUEST_FAILED)
                showNotice("Could not load season ${command.season}: ${it.message}")
            }
        }
    }

    private fun indexSeries(tmdbId: Long, requestedId: String?, series: JSONObject) {
        series.optJSONObject("item")?.let { item ->
            indexBrowsed(item)
            MediaIds.seriesAlias(requestedId, item)?.let(::indexBrowsed)
        }
        episodeProgress.rememberAll(tmdbId, series.optJSONArray("episodes"))
    }

    /**
     * Brings watched marks and progress bars up to date on the series screen after one of its
     * episodes stops. A failure here leaves the screen as it is, and anything the viewer
     * loads in the meantime wins.
     */
    private fun refreshShownSeries(played: PlayContext) {
        val shown = shownSeries ?: return
        if (played.kind == "movie" || EpisodeProgress.tmdbIdOf(played) != shown.tmdbId) return
        val refresh = ++seriesRefreshGeneration
        val series = seriesGeneration
        val season = seasonGeneration
        fun isCurrent() = refresh == seriesRefreshGeneration && series == seriesGeneration &&
            season == seasonGeneration && shownSeries?.tmdbId == shown.tmdbId

        brain.fetchSeries(shown.tmdbId) { result ->
            if (!isCurrent()) return@fetchSeries
            val (raw, detail) = result.getOrNull() ?: return@fetchSeries
            indexSeries(shown.tmdbId, shown.mediaId, detail)
            val onScreen = shownSeries?.season
            if (onScreen == null || onScreen == detail.intOrNull("active_season")) {
                engine?.setSeriesJson(raw)
                return@fetchSeries
            }
            // The brain's idea of the active season must not move the viewer off theirs.
            brain.fetchSeason(shown.tmdbId, onScreen) { seasonResult ->
                if (!isCurrent()) return@fetchSeason
                val (_, response) = seasonResult.getOrNull() ?: return@fetchSeason
                episodeProgress.rememberAll(shown.tmdbId, response.optJSONArray("episodes"))
                engine?.setSeriesJson(EnginePayloads.detailShowingSeason(detail, onScreen, response))
            }
        }
    }

    /** Newer than what is indexed, but a response without progress must not erase it. */
    private fun indexBrowsed(item: JSONObject) {
        val id = item.str("id") ?: return
        val known = mediaIndex[id]?.optJSONObject("progress")
        if (known != null && item.isNull("progress")) item.put("progress", known)
        mediaIndex[id] = item
        browsedItems[id] = item
    }

    // ---- Resolve and play -----------------------------------------------------------------

    private fun withMedia(mediaId: String, then: (JSONObject?) -> Unit) {
        MediaIds.lookup(mediaIndex, mediaId)?.let { return then(it) }
        brain.fetchMedia(mediaId) { result ->
            val body = result.getOrNull()
            // Tolerate a detail response that wraps the MediaItem.
            val item = when {
                body == null -> null
                body.has("id") -> body
                else -> body.optJSONObject("item") ?: body.optJSONObject("media")
            }
            item?.let { mediaIndex[mediaId] = it }
            then(item)
        }
    }

    private fun resolve(
        mediaId: String,
        season: Int?,
        episode: Int?,
        isCurrent: () -> Boolean,
        done: (PlayContext, String, JSONObject) -> Unit,
        failed: (String) -> Unit,
    ) {
        withMedia(mediaId) { item ->
            if (!isCurrent()) return@withMedia
            val context = episodeProgress.apply(PlayContext.of(mediaId, item, season, episode))
            resolveContext(context, isCurrent, done, failed)
        }
    }

    private fun resolveContext(
        context: PlayContext,
        isCurrent: () -> Boolean,
        done: (PlayContext, String, JSONObject) -> Unit,
        failed: (String) -> Unit,
    ) {
        brain.resolveStreams(context.resolveRequest(profile.deviceId)) { result ->
            if (!isCurrent()) return@resolveStreams
            result.mapCatching { it to JSONObject(it) }
                .onSuccess { (raw, response) -> done(context, raw, response) }
                .onFailure { failed(it.message ?: "unknown error") }
        }
    }

    private fun playMedia(
        mediaId: String,
        season: Int?,
        episode: Int?,
        streamId: String?,
        startFromBeginning: Boolean = false,
    ) {
        cancelPending()
        val generation = playGeneration
        playPending = true
        showNotice("Finding the best stream…", persist = true)
        resolve(
            mediaId, season, episode,
            isCurrent = { generation == playGeneration },
            done = { context, raw, response ->
                val startSecs = if (startFromBeginning) 0.0 else context.resumeSecs()
                sources = context to response
                sourcesFromBeginning = startFromBeginning
                autoPlayFallbacks.clear()
                autoPlayContext = null
                autoPlayFallbackGen = -1
                val chosen = if (streamId != null) {
                    StreamPayloads.findCandidate(response, null, streamId)
                } else {
                    val primary = response.optJSONObject("auto_play")
                    val primaryId = primary?.str("id")
                    val all = response.optJSONArray("candidates")?.objects().orEmpty()
                    val seen = HashSet<String>()
                    if (primaryId != null) seen.add(primaryId)
                    for (cand in all) {
                        if (autoPlayFallbacks.size >= MAX_AUTO_FALLBACKS) break
                        val id = cand.str("id") ?: continue
                        if (seen.add(id)) autoPlayFallbacks.addLast(cand)
                    }
                    autoPlayContext = context
                    autoPlayStartSecs = startSecs
                    autoPlayFallbackGen = generation
                    primary
                }
                if (chosen != null) {
                    playCandidate(chosen, context, generation, startSecs)
                } else {
                    playPending = false
                    if (response.optJSONArray("candidates")?.length() ?: 0 > 0) {
                        engine?.setStreamsJson(StreamPayloads.prepareForEngine(raw))
                        sourcePickerOpen = playback.mode == VelvetPlaybackController.Mode.MEDIA
                        showNotice("Choose a source")
                    } else {
                        showNotice("No streams found for ${context.title}")
                    }
                }
            },
            failed = {
                playPending = false
                showNotice("Could not resolve streams: $it")
            },
        )
    }

    private fun fetchStreams(command: EngineCommand.FetchStreams) {
        val generation = ++sourcesGeneration
        sourcesPending = true
        val overVideo = playback.mode == VelvetPlaybackController.Mode.MEDIA
        if (overVideo) sourcePickerOpen = true
        // Over video, "Sources" means sources for what is playing. The command is built from
        // whatever the engine last had in focus, which can be another episode or title.
        val playing = if (overVideo) playback.session?.context else null

        // Either way the engine's picker stays up, so Back is still its to handle.
        fun answered(json: String) {
            sourcesPending = false
            sourcePickerOpen = playback.mode == VelvetPlaybackController.Mode.MEDIA
            engine?.setStreamsJson(json)
        }

        val isCurrent = { generation == sourcesGeneration }
        val done = { context: PlayContext, raw: String, response: JSONObject ->
            sources = context to response
            sourcesFromBeginning = false
            val empty = (response.optJSONArray("candidates")?.length() ?: 0) == 0
            answered(if (empty) EnginePayloads.noStreams(context.mediaId) else StreamPayloads.prepareForEngine(raw))
        }
        val failed = { reason: String ->
            answered(EnginePayloads.noStreams(playing?.mediaId ?: command.mediaId))
            showNotice("Could not load sources: $reason")
        }

        if (playing != null) {
            resolveContext(episodeProgress.apply(playing), isCurrent, done, failed)
        } else {
            resolve(command.mediaId, command.season, command.episode, isCurrent, done, failed)
        }
    }

    private fun playStream(command: EngineCommand.PlayStream) {
        val resolved = sources
        val candidate = StreamPayloads.findCandidate(resolved?.second, command.url, command.streamId)
        val context = resolved?.first?.takeIf { candidate != null } ?: playback.session?.context
        cancelPending()
        val generation = playGeneration

        // Switching sources mid-title keeps the viewer's place.
        val current = playback.session?.context
        val switching = context != null && current != null && current.mediaId == context.mediaId &&
            current.season == context.season && current.episode == context.episode
        val startAt = when {
            switching -> playback.snapshot().positionSecs
            candidate != null && sourcesFromBeginning -> 0.0
            else -> context?.resumeSecs() ?: 0.0
        }

        if (candidate != null && context != null) {
            playPending = true
            playCandidate(candidate, context, generation, startAt, command.title, command.badge)
        } else if (BrainUrls.isHttp(command.url)) {
            val session = VelvetPlaybackController.Session(command.url, command.title, command.badge, context)
            if (!startPlayback(session, startAt)) showNotice(BLOCKED_SOURCE)
        } else {
            showNotice("That source is no longer available")
        }
    }

    private fun playCandidate(
        candidate: JSONObject,
        context: PlayContext,
        generation: Int,
        startAtSecs: Double,
        title: String = "",
        badge: String = "",
    ) {
        fun start(url: String) {
            val session = VelvetPlaybackController.Session(
                url,
                title.ifEmpty { context.title },
                // Ours adds optical compatibility, which the engine's badge leaves out.
                StreamPayloads.badge(candidate, profile.audioOutput).ifEmpty { badge },
                context,
            )
            if (!startPlayback(session, startAtSecs) && !tryNextAutoFallback(generation)) {
                playPending = false
                showNotice(BLOCKED_SOURCE)
            }
        }

        val direct = candidate.str("direct_url")?.takeIf { BrainUrls.isHttp(it) }
        if (direct != null) {
            start(direct)
            return
        }
        showNotice("Preparing the stream…", persist = true)
        brain.playStream(StreamPayloads.playRequest(candidate, context, profile.deviceId)) { result ->
            if (generation != playGeneration) return@playStream
            val url = result.getOrNull()?.let { StreamPayloads.playableUrl(it) }
            if (url != null) {
                start(url)
            } else if (!tryNextAutoFallback(generation)) {
                playPending = false
                showNotice("Could not open that source: ${result.exceptionOrNull()?.message ?: "no playable URL"}")
            }
        }
    }

    private fun tryNextAutoFallback(generation: Int): Boolean {
        if (generation != playGeneration || generation != autoPlayFallbackGen) return false
        val context = autoPlayContext ?: return false
        val next = autoPlayFallbacks.removeFirstOrNull() ?: return false
        Log.i(TAG, "Auto-falling back to next ranked stream ${next.str("id")} for ${context.title}")
        playPending = true
        showNotice("Trying next source…", persist = true)
        playCandidate(next, context, generation, autoPlayStartSecs)
        return true
    }

    private fun startPlayback(session: VelvetPlaybackController.Session, startAtSecs: Double): Boolean {
        if (!playback.playMedia(session, startAtSecs)) return false
        playPending = false
        sourcePickerOpen = false
        // The engine ends its own trailer state when it sees a feature playing.
        trailerGeneration++
        trailerRequested = false
        hideNotice.run()
        touchOsd()
        lastProgressAt = SystemClock.elapsedRealtime()
        wasPaused = false
        return true
    }

    private fun playTrailer(command: EngineCommand.PlayTrailer) {
        if (playback.mode == VelvetPlaybackController.Mode.MEDIA) return
        if (playPending || !resumed) {
            engine?.notifyTrailerStopped() // refused, so the engine must not wait for it
            return
        }
        val generation = ++trailerGeneration
        trailerRequested = true
        trailerMuteOverride = null
        // Dwell previews are silent; a deliberate press of the Trailer key gets sound.
        val muted = command.muted ?: (SystemClock.elapsedRealtime() - trailerKeyAt > TRAILER_KEY_WINDOW_MS)
        lastTrailerMuted = muted

        fun start(result: Result<JSONObject>) {
            if (generation != trailerGeneration) return
            val trailer = result.getOrNull()
            val url = trailer?.str("stream_url")?.let { BrainUrls.resolve(brainUrl, it) }
            val hls = trailer?.str("mime_type")?.contains("mpegurl", ignoreCase = true) == true
            val playing = url != null && playback.playTrailer(
                url, trailer.str("title") ?: "Trailer",
                if (hls) MimeTypes.APPLICATION_M3U8 else null,
                trailerMuteOverride ?: muted, command.rect,
            )
            if (!playing) {
                endTrailer()
                if (!muted) showNotice("No trailer available")
            }
        }

        val direct = command.url?.let { BrainUrls.resolve(brainUrl, it) }
        val mediaId = command.mediaId
        when {
            direct != null && "/api/v1/trailer/" in direct -> brain.fetchTrailerAt(direct, ::start)
            direct != null -> if (!playback.playTrailer(direct, "Trailer", null, muted, command.rect)) endTrailer()
            mediaId != null -> withMedia(mediaId) { item ->
                if (generation != trailerGeneration) return@withMedia
                val ref = MediaRef.parse(mediaId)
                val tmdb = item?.optJSONObject("ids")?.doubleOrNull("tmdb")?.toLong() ?: ref.tmdbId
                brain.fetchTrailer(MediaRef(item?.str("kind") ?: ref.kind, tmdb), ::start)
            }
            else -> endTrailer()
        }
    }

    private fun cycleAudio() {
        if (playback.mode != VelvetPlaybackController.Mode.MEDIA) return
        showTrackNote(playback.cycleAudio() ?: "No other audio tracks")
    }

    private fun cycleSubtitle() {
        if (playback.mode != VelvetPlaybackController.Mode.MEDIA) return
        showTrackNote(playback.cycleSubtitle() ?: return)
    }

    /** Shown as a notice and, briefly, in place of the OSD badge. */
    private fun showTrackNote(message: String) {
        trackNote = message
        trackNoteUntil = SystemClock.elapsedRealtime() + NOTICE_MS
        touchOsd()
        showNotice(message)
        syncPlayback()
    }

    private fun clearTrackNote() {
        val active = SystemClock.elapsedRealtime() < trackNoteUntil
        trackNote = null
        trackNoteUntil = 0L
        if (!active) return
        main.removeCallbacks(hideNotice)
        hideNotice.run()
        syncPlayback()
    }

    private fun showNotice(message: String, persist: Boolean = false) {
        main.removeCallbacks(hideNotice)
        notice.text = message
        notice.visibility = View.VISIBLE
        if (!persist) main.postDelayed(hideNotice, NOTICE_MS)
    }

    // ---- Playback state -------------------------------------------------------------------

    override fun onPlaybackChanged() {
        // Posted: the player calls this from inside its own methods.
        main.post { syncPlayback() }
    }

    override fun onMediaClosing(
        session: VelvetPlaybackController.Session,
        positionSecs: Double,
        durationSecs: Double,
        ended: Boolean,
    ) {
        sourcePickerOpen = false
        reportProgress(session, positionSecs, durationSecs, ended, refreshAfter = true)
    }

    override fun onTrailerFinished() = endTrailer()

    override fun onPlaybackError(mode: VelvetPlaybackController.Mode, message: String) {
        if (mode == VelvetPlaybackController.Mode.TRAILER) {
            endTrailer()
            if (!lastTrailerMuted) showNotice("Trailer unavailable")
        }
        if (mode == VelvetPlaybackController.Mode.MEDIA) {
            if (tryNextAutoFallback(playGeneration)) return
            showNotice("Playback failed ($message). Hold OK for other sources.")
        }
    }

    private fun reportProgress(
        session: VelvetPlaybackController.Session,
        positionSecs: Double,
        durationSecs: Double,
        ended: Boolean = false,
        refreshAfter: Boolean = false,
    ) {
        val context = session.context ?: return
        val report = ProgressReports.build(context, positionSecs, durationSecs, ended) ?: return
        // Replaying right away must resume from here, even before the home refresh lands.
        mediaIndex[context.mediaId]?.put("progress", report)
        val tmdbId = EpisodeProgress.tmdbIdOf(context)
        episodeProgress.remember(tmdbId, context.season, context.episode, report)
        // Now, and again once the brain has it: an answer fetched in between may predate it.
        val title = ResponseCache.titleTag(context.kind, tmdbId, context.mediaId)
        responses.invalidate(title)
        brain.postProgress(report) {
            responses.invalidate(title)
            if (refreshAfter) {
                brain.refreshHome()
                refreshShownSeries(context)
            }
        }
    }

    private fun syncPlayback() {
        if (isDestroyed) return
        val snapshot = playback.snapshot()
        val now = SystemClock.elapsedRealtime()
        val media = snapshot.mode == VelvetPlaybackController.Mode.MEDIA
        val badge = if (media && now < trackNoteUntil) trackNote ?: snapshot.badge else snapshot.badge

        engine?.setPlaybackState(
            when (snapshot.mode) {
                VelvetPlaybackController.Mode.MEDIA -> VelvetEngineView.PlaybackState(
                    true, snapshot.paused, snapshot.positionSecs.toFloat(),
                    snapshot.durationSecs.toFloat(), snapshot.title, badge,
                )
                // Not "playing": the UI stays in browse. The badge appears with the first
                // frame, which is when the engine can safely turn its hero transparent.
                VelvetPlaybackController.Mode.TRAILER -> VelvetEngineView.PlaybackState(
                    false, false, snapshot.positionSecs.toFloat(), snapshot.durationSecs.toFloat(),
                    snapshot.title, if (snapshot.videoVisible) "TRAILER" else "",
                )
                VelvetPlaybackController.Mode.IDLE -> VelvetEngineView.PlaybackState(false, false, 0f, 0f, "", "")
            },
        )
        if (!media) {
            subtitles.setSafeRect(CaptionSafeRect.RESTING, animate = false)
        } else if (engine == null) {
            val osdVisible = snapshot.paused || now - lastInputAt < OSD_MS
            subtitles.setSafeRect(if (osdVisible) CaptionSafeRect.OSD_OPEN else CaptionSafeRect.RESTING)
        }
        if (fallback != null) {
            updateFallback {
                val trailerOnScreen = snapshot.mode == VelvetPlaybackController.Mode.TRAILER && snapshot.videoVisible
                val shown = if (snapshot.mode == VelvetPlaybackController.Mode.TRAILER && !trailerOnScreen) {
                    null // keep the status canvas up until there is a picture
                } else {
                    snapshot.copy(badge = badge)
                }
                it.copy(playback = shown, osdVisible = media && (snapshot.paused || now - lastInputAt < OSD_MS))
            }
        }

        // A brain chosen while a feature played is taken once it stops, if still needed.
        if (!media) {
            deferredBrain?.let {
                deferredBrain = null
                if (started && brainFailed && !brainReachable) adoptBrain(it)
            }
        }

        if (media && !snapshot.paused) {
            window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        } else {
            window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        }

        if (media) {
            val session = snapshot.session
            val justPaused = snapshot.paused && !wasPaused
            val periodic = !snapshot.paused && now - lastProgressAt >= PROGRESS_INTERVAL_MS
            if (session != null && (justPaused || periodic)) {
                lastProgressAt = now
                reportProgress(session, snapshot.positionSecs, snapshot.durationSecs)
            }
            wasPaused = snapshot.paused
        }
        sendDeviceState(snapshot, badge, now)
    }

    private fun sendDeviceState(snapshot: VelvetPlaybackController.Snapshot, badge: String, now: Long) {
        val media = snapshot.mode == VelvetPlaybackController.Mode.MEDIA
        val screen = when {
            media -> "player"
            snapshot.mode == VelvetPlaybackController.Mode.TRAILER -> "trailer"
            searchResults != null -> "search"
            else -> "browse"
        }
        // While a feature plays, and afterwards for as long as its failure is the latest news.
        val telemetry = playback.currentTelemetry().takeIf { media || it.lastError != null }
        // Changes go out at once; otherwise a 1 s position tick or an idle heartbeat. The
        // telemetry key buckets dropped frames, so a rising counter rides the tick instead.
        val key = DeviceStates.changeKey(screen, snapshot.paused, snapshot.title, badge, snapshot.durationSecs, telemetry)
        val interval = if (media && !snapshot.paused) 1_000L else 10_000L
        if (key == lastDeviceStateKey && now - lastDeviceStateAt < interval) return
        lastDeviceStateKey = key
        lastDeviceStateAt = now

        val context = snapshot.session?.context
        val nowPlaying = if (media) {
            DeviceStates.nowPlaying(
                context?.mediaId.orEmpty(), snapshot.title, context?.subtitle,
                snapshot.positionSecs, snapshot.durationSecs, snapshot.paused, badge,
            )
        } else {
            null
        }
        brain.sendEvent(DeviceStates.build(profile.deviceId, profile.name, screen, nowPlaying, telemetry))
    }

    companion object {
        /** Launch extras, honoured by debug builds only; see [ProvisioningReceiver]. */
        const val EXTRA_BRAIN_URL = ProvisioningReceiver.EXTRA_BRAIN_URL
        const val EXTRA_AUDIO_OUTPUT = ProvisioningReceiver.EXTRA_AUDIO_OUTPUT

        /** `--es brain_url auto` (debug builds): forget the saved brain and discover one. */
        const val BRAIN_URL_AUTO = ProvisioningReceiver.VALUE_AUTO

        internal const val PREFS = "velvet"
        internal const val PREF_BRAIN_URL = "brain_url"
        internal const val PREF_BRAIN_SOURCE = "brain_source"
        internal const val PREF_BRAIN_NAME = "brain_name"
        internal const val PREF_BRAIN_ID = "brain_id"
        internal const val PREF_AUDIO_OUTPUT = "audio_output"

        /** Bumped by every [ProvisioningReceiver] commit, so a running activity knows to re-read. */
        internal const val PREF_PROVISION_SEQ = "provision_seq"

        /**
         * Whether launch extras may change settings: debug builds only. Tests switch it off
         * to run the activity the way a release build does.
         */
        internal var launchExtrasAllowed: () -> Boolean = { BuildConfig.DEBUG }

        /** Builds the LAN browser. Tests swap in a fake platform; production uses NsdManager. */
        internal var discoveryFactory: (Context, BrainDiscovery.Listener) -> BrainDiscovery =
            { context, listener -> BrainDiscovery.forAndroid(context, listener) }

        /** The unconfigured brain URL. Tests point it somewhere that is certainly closed. */
        internal var defaultBrainUrl: () -> String = { BuildConfig.DEFAULT_BRAIN_URL }

        private const val TAG = "VelvetMain"
        private const val PREF_DEVICE_ID = "device_id"
        private const val PREF_SUB_STYLE = "sub_style"
        private const val PREF_SUB_SIZE = "sub_size"
        private const val PREF_SUB_STREAM_STYLING = "sub_stream_styling"
        private const val PREF_REDUCED_MOTION = "reduced_motion"

        private const val TICK_MS = 250L
        private const val OSD_MS = 4_000L
        private const val NOTICE_MS = 3_000L
        private const val PROGRESS_INTERVAL_MS = 15_000L
        private const val TRAILER_KEY_WINDOW_MS = 4_000L
        private const val SKIP_SECS = 15.0
        private const val SCRUB_REPEAT_STRIDE = 5
        private const val SEARCH_ART = 18
        private const val MAX_AUTO_FALLBACKS = 4
        private const val MAX_BROWSED_ITEMS = 600
        private const val RESCAN_MIN_MS = 15_000L
        private const val RESCAN_MAX_MS = 120_000L
        private const val BLOCKED_SOURCE = "That source points to a blocked address"
    }
}
