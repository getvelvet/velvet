@file:OptIn(UnstableApi::class)

package tv.getvelvet

import android.content.Context
import android.os.Handler
import android.os.Looper
import android.util.Log
import androidx.annotation.OptIn
import androidx.media3.common.C
import androidx.media3.common.Format
import androidx.media3.common.Timeline
import androidx.media3.common.TrackGroup
import androidx.media3.common.Tracks
import androidx.media3.common.text.Cue
import androidx.media3.common.text.CueGroup
import androidx.media3.common.util.UnstableApi
import androidx.media3.exoplayer.Renderer
import androidx.media3.exoplayer.RendererCapabilities
import androidx.media3.exoplayer.source.MediaSource
import androidx.media3.exoplayer.source.SampleStream
import androidx.media3.exoplayer.source.TrackGroupArray
import androidx.media3.exoplayer.text.TextOutput
import androidx.media3.exoplayer.text.TextRenderer
import androidx.media3.exoplayer.trackselection.AdaptiveTrackSelection
import androidx.media3.exoplayer.trackselection.DefaultTrackSelector
import androidx.media3.exoplayer.trackselection.ExoTrackSelection
import androidx.media3.exoplayer.trackselection.FixedTrackSelection
import androidx.media3.exoplayer.trackselection.MappingTrackSelector
import androidx.media3.exoplayer.upstream.BandwidthMeter
import java.text.Normalizer
import java.util.Locale
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

/**
 * Automatic Forced + Full subtitle companion overlay for Fire TV (Media3 1.9.5).
 *
 * Design:
 * 1. Two plain stock [TextRenderer]s, keeping Media3's concrete `TextRenderer` hooks intact.
 * 2. [CompanionTrackSelector] subclasses [DefaultTrackSelector] with a [CompanionTrackSelectionFactory]
 *    that binds the second text renderer *after* overrides and disabled-type nulling, and *before*
 *    Media3 builds `rendererConfigurations[]`, using real capabilities and fail-closed invariants.
 * 3. [DualTextCueBridge] captures both renderers' [CueGroup]s synchronously on the playback thread
 *    keyed by [SampleStream] identity and posts one coalesced immutable [CueSnapshot] to main.
 * 4. [ForcedOverlayMerger] applies strict gap + SDH-placeholder yield (never stacking two tracks
 *    simultaneously) with 5 s recent-primary history and sticky per-cue duplicate suppression.
 */
object CompanionPolicy {

    /** Strict forced/foreign-parts matcher used ONLY for companion pairing (never Signs & Songs). */
    private val COMPANION_FORCED_RE = Regex("""\b(forced|foreign\s+parts?)\b""", RegexOption.IGNORE_CASE)
    private val SIGNS_ONLY_RE = Regex("""\b(signs?\s*(&|and)\s*songs?|signs?\s+only|songs?\s+only)\b""", RegexOption.IGNORE_CASE)
    private val FULL_DIALOGUE_RE = Regex("""\b(full|dialogue)\b""", RegexOption.IGNORE_CASE)
    private val MERGING_PREFIX_RE = Regex("""^(?:\d+:)+""")

    data class CompanionPick(
        val groupIndex: Int,
        val group: TrackGroup,
        val format: Format,
    )

    /** Strips Media3 `MergingMediaPeriod` `"0:"` / `"1:"` prefixes and returns `"ext:..."` if external. */
    fun extractExternalTrackId(rawId: String?): String? {
        if (rawId.isNullOrEmpty()) return null
        val stripped = rawId.replace(MERGING_PREFIX_RE, "")
        return if (stripped.startsWith("ext:")) stripped else null
    }

    /** True when [format] is an SSA/ASS track (excluded from automatic companion pairing). */
    fun isAssFormat(format: Format): Boolean =
        TrackCatalog.subtitleFormat(format.sampleMimeType, format.codecs).first == "ASS"

    /** True when [format] is a bitmap subtitle track (PGS or VobSub). */
    fun isBitmapFormat(format: Format): Boolean {
        val code = TrackCatalog.subtitleFormat(format.sampleMimeType, format.codecs).first
        return code == "PGS" || code == "VobSub"
    }

    /** True when [format] is explicitly a forced / foreign-parts track (and NOT Signs & Songs or Full). */
    fun isStrictForced(format: Format): Boolean {
        val label = format.label ?: ""
        if (FULL_DIALOGUE_RE.containsMatchIn(label)) return false
        val explicitForcedLabel = COMPANION_FORCED_RE.containsMatchIn(label)
        if (SIGNS_ONLY_RE.containsMatchIn(label) && !explicitForcedLabel) return false
        if ((format.selectionFlags and C.SELECTION_FLAG_FORCED) != 0) return true
        return explicitForcedLabel
    }

    /** True when [format] is an eligible non-forced Full primary track for an embedded companion. */
    fun isEligiblePrimary(
        format: Format,
        isBrainMergedExternal: (String) -> Boolean = { false },
    ): Boolean {
        val extId = extractExternalTrackId(format.id)
        if (extId != null && isBrainMergedExternal(extId)) return false
        if (isAssFormat(format)) return false
        if (TrackCatalog.isCommentaryTrack((format.roleFlags and C.ROLE_FLAG_COMMENTARY) != 0, format.label)) {
            return false
        }
        if (isStrictForced(format)) return false
        val effLang = TrackCatalog.effectiveLanguage(format.language, format.label)
        return TrackCatalog.baseLanguage(effLang) != null
    }

    /** True when [format] is an eligible embedded Forced companion candidate in v1. */
    fun isEligibleEmbeddedCompanion(format: Format): Boolean {
        if (extractExternalTrackId(format.id) != null) return false
        if (isAssFormat(format)) return false
        if (TrackCatalog.isCommentaryTrack((format.roleFlags and C.ROLE_FLAG_COMMENTARY) != 0, format.label)) {
            return false
        }
        return isStrictForced(format)
    }

    /** Rejects conflicting regional/script variants (e.g. `zh-Hans` vs `zh-Hant`) while matching base language. */
    fun languagesCompatible(primaryLang: String?, candidateLang: String?): Boolean {
        val pNorm = TrackCatalog.normalizeLanguageTag(primaryLang) ?: return false
        val cNorm = TrackCatalog.normalizeLanguageTag(candidateLang) ?: return false
        val pBase = pNorm.substringBefore('-')
        val cBase = cNorm.substringBefore('-')
        if (!pBase.equals(cBase, ignoreCase = true)) return false
        val pSub = pNorm.substringAfter('-', "")
        val cSub = cNorm.substringAfter('-', "")
        if (pSub.isNotEmpty() && cSub.isNotEmpty() && !pSub.equals(cSub, ignoreCase = true)) {
            // Only reject script conflicts (`Hans` vs `Hant`); allow region fallbacks (`es-419` vs `es-ES`).
            if ((pSub == "Hans" && cSub == "Hant") || (pSub == "Hant" && cSub == "Hans")) {
                return false
            }
        }
        return true
    }

    /**
     * Picks the best embedded Forced companion [TrackGroup] for [primaryFormat] from [mappedGroups].
     * Pure and deterministic so the selector and Rail UI agree without cross-thread shared state.
     */
    fun pickCompanion(
        primaryGroup: TrackGroup,
        primaryFormat: Format,
        mappedGroups: TrackGroupArray,
        isGroupHandled: (Int) -> Boolean,
        isBrainMergedExternal: (String) -> Boolean = { false },
    ): CompanionPick? {
        if (!isEligiblePrimary(primaryFormat, isBrainMergedExternal)) return null
        val primaryLang = TrackCatalog.effectiveLanguage(primaryFormat.language, primaryFormat.label) ?: return null
        val primaryNorm = TrackCatalog.normalizeLanguageTag(primaryLang)

        var best: CompanionPick? = null
        var bestScore = Int.MIN_VALUE

        for (g in 0 until mappedGroups.length) {
            val group = mappedGroups.get(g)
            if (group === primaryGroup) continue
            if (group.length != 1) continue
            if (!isGroupHandled(g)) continue
            val fmt = group.getFormat(0)
            if (!isEligibleEmbeddedCompanion(fmt)) continue
            val candLang = TrackCatalog.effectiveLanguage(fmt.language, fmt.label) ?: continue
            if (!languagesCompatible(primaryLang, candLang)) continue

            val candNorm = TrackCatalog.normalizeLanguageTag(candLang)
            var score = 0
            if (!isBitmapFormat(fmt)) score += 100
            if (primaryNorm != null && candNorm != null && primaryNorm.equals(candNorm, ignoreCase = true)) {
                score += 20
            }
            if ((fmt.selectionFlags and C.SELECTION_FLAG_DEFAULT) != 0) score += 5
            if (score > bestScore) {
                bestScore = score
                best = CompanionPick(groupIndex = g, group = group, format = fmt)
            }
        }
        return best
    }

    /**
     * Main-thread helper matching [pickCompanion] over `player.currentTracks` for UI hints & telemetry.
     * Returns `"embedded"`, `"online"`, or `"none"`.
     */
    fun describeOverlayMode(
        tracks: Tracks,
        enabled: Boolean,
        isBrainMergedExternal: (String) -> Boolean = { false },
    ): String {
        if (!enabled) return "none"
        val textGroups = tracks.groups.filter { it.type == C.TRACK_TYPE_TEXT }
        val activeGroup = textGroups.firstOrNull { g ->
            (0 until g.length).any { g.isTrackSelected(it) }
        } ?: return "none"
        val activeIdx = (0 until activeGroup.length).firstOrNull { activeGroup.isTrackSelected(it) } ?: return "none"
        val activeFmt = activeGroup.getTrackFormat(activeIdx)
        val extId = extractExternalTrackId(activeFmt.id)
        if (extId != null && isBrainMergedExternal(extId)) return "online"

        val groupArray = TrackGroupArray(*textGroups.map { it.mediaTrackGroup }.toTypedArray())
        val pick = pickCompanion(
            primaryGroup = activeGroup.mediaTrackGroup,
            primaryFormat = activeFmt,
            mappedGroups = groupArray,
            isGroupHandled = { g ->
                val tg = textGroups[g]
                tg.length == 1 && tg.isTrackSupported(0)
            },
            isBrainMergedExternal = isBrainMergedExternal,
        )
        return if (pick != null) "embedded" else "none"
    }
}

/**
 * [DefaultTrackSelector] subclass that binds a matching embedded Forced companion track onto the
 * second stock [TextRenderer] inside [ExoTrackSelection.Factory.createTrackSelections].
 *
 * Because Media3 1.9.5 invokes `createTrackSelections` *after* `applyTrackSelectionOverrides` and
 * disabled-type nulling and *before* computing `rendererConfigurations[]`, Media3 itself keeps
 * `rendererConfigurations[]`, `TrackSelectorResult`, and primary-only `Tracks` consistent.
 *
 * The same step handles audio outputs that come and go: an audio override (the viewer's or Velvet's
 * default) applies only while its track is playable.
 */
class CompanionTrackSelector private constructor(
    context: Context,
    private val factory: CompanionTrackSelectionFactory,
) : DefaultTrackSelector(context, factory) {

    constructor(
        context: Context,
        isBrainMergedExternal: (String) -> Boolean = { false },
    ) : this(
        context,
        CompanionTrackSelectionFactory(AdaptiveTrackSelection.Factory(), isBrainMergedExternal),
    )

    fun setCompanionEnabled(enabled: Boolean) {
        if (factory.enabled.getAndSet(enabled) != enabled) {
            invalidate()
        }
    }

    /**
     * The audio output changed; see [RouteHoldingOutputProvider]. Media3's own handling, off by default,
     * seeks as well. That rebuffers video, and fails playback if the player was just stopped.
     */
    override fun onRendererCapabilitiesChanged(renderer: Renderer) {
        if (renderer is VelvetAudioRenderer && renderer.isOutputStale) factory.audioGeneration.incrementAndGet()
        invalidate()
    }

    fun isCompanionEnabled(): Boolean = factory.enabled.get()

    override fun selectAllTracks(
        mappedTrackInfo: MappedTrackInfo,
        rendererFormatSupports: Array<Array<IntArray>>,
        rendererMixedMimeTypeAdaptationSupport: IntArray,
        params: Parameters,
    ): Array<ExoTrackSelection.Definition?> {
        val defs = super.selectAllTracks(
            mappedTrackInfo,
            rendererFormatSupports,
            rendererMixedMimeTypeAdaptationSupport,
            params,
        )
        factory.recordHandoff(defs, mappedTrackInfo, rendererFormatSupports, params)
        return defs
    }

    private class SelectionHandoff(
        val definitions: Array<ExoTrackSelection.Definition?>,
        val mappedTrackInfo: MappingTrackSelector.MappedTrackInfo,
        val rendererFormatSupports: Array<Array<IntArray>>,
        val params: Parameters,
    ) {
        /** Media3's own picks, before it replaces them in [definitions] with any overrides. */
        val picks: Array<ExoTrackSelection.Definition?> = definitions.copyOf()
    }

    /**
     * An audio selection that equals only those of the same output [generation]. Media3 keeps a renderer
     * running while its selection is equal, so a new generation restarts it on the current output.
     */
    private class AudioSelection(
        private val selection: ExoTrackSelection,
        private val generation: Int,
    ) : ExoTrackSelection by selection {
        override fun equals(other: Any?) =
            other is AudioSelection && other.generation == generation && other.selection == selection

        override fun hashCode() = 31 * selection.hashCode() + generation
    }

    private class CompanionTrackSelectionFactory(
        private val delegate: ExoTrackSelection.Factory,
        private val isBrainMergedExternal: (String) -> Boolean,
    ) : ExoTrackSelection.Factory {

        val enabled = AtomicBoolean(true)
        val audioGeneration = AtomicInteger()

        @Volatile
        private var pendingHandoff: SelectionHandoff? = null

        fun recordHandoff(
            definitions: Array<ExoTrackSelection.Definition?>,
            mappedTrackInfo: MappingTrackSelector.MappedTrackInfo,
            rendererFormatSupports: Array<Array<IntArray>>,
            params: Parameters,
        ) {
            pendingHandoff = SelectionHandoff(definitions, mappedTrackInfo, rendererFormatSupports, params)
        }

        override fun createTrackSelections(
            definitions: Array<ExoTrackSelection.Definition?>,
            bandwidthMeter: BandwidthMeter,
            mediaPeriodId: MediaSource.MediaPeriodId,
            timeline: Timeline,
        ): Array<ExoTrackSelection?> {
            val handoff = pendingHandoff.also { pendingHandoff = null }
            if (handoff == null || handoff.definitions !== definitions) {
                return delegate.createTrackSelections(definitions, bandwidthMeter, mediaPeriodId, timeline)
            }
            replaceUnplayableAudio(handoff, definitions)
            val selections = delegate.createTrackSelections(definitions, bandwidthMeter, mediaPeriodId, timeline)
            for (i in selections.indices) {
                if (handoff.mappedTrackInfo.getRendererType(i) != C.TRACK_TYPE_AUDIO) continue
                // Only single tracks: Media3 adapts between several, which this wrapper doesn't forward.
                selections[i] = selections[i]?.let { if (it.length() == 1) AudioSelection(it, audioGeneration.get()) else it }
            }
            if (!enabled.get()) return selections
            try {
                attachCompanionIfValid(handoff, definitions, selections)
            } catch (t: Throwable) {
                Log.w(TAG, "Companion selection failed closed: ${t.javaClass.simpleName}: ${t.message}")
            }
            return selections
        }

        /**
         * Media3 applies an override even to a track that no renderer can play, and then fails playback.
         * Falls back to its own pick. The override itself stays, for when the output returns.
         */
        private fun replaceUnplayableAudio(handoff: SelectionHandoff, definitions: Array<ExoTrackSelection.Definition?>) {
            for (i in definitions.indices) {
                val definition = definitions[i] ?: continue
                if (handoff.mappedTrackInfo.getRendererType(i) != C.TRACK_TYPE_AUDIO) continue
                val group = handoff.mappedTrackInfo.getTrackGroups(i).indexOf(definition.group)
                val supports = handoff.rendererFormatSupports[i].getOrNull(group) ?: continue
                val playable = definition.tracks.all {
                    RendererCapabilities.getFormatSupport(supports[it]) >= C.FORMAT_EXCEEDS_CAPABILITIES
                }
                if (!playable) definitions[i] = handoff.picks[i]
            }
        }

        private fun attachCompanionIfValid(
            handoff: SelectionHandoff,
            definitions: Array<ExoTrackSelection.Definition?>,
            selections: Array<ExoTrackSelection?>,
        ) {
            val info = handoff.mappedTrackInfo
            val params = handoff.params
            if (C.TRACK_TYPE_TEXT in params.disabledTrackTypes) return

            var primaryIdx = -1
            var companionIdx = -1
            for (i in 0 until info.rendererCount) {
                if (info.getRendererType(i) == C.TRACK_TYPE_TEXT) {
                    if (primaryIdx == -1) {
                        primaryIdx = i
                    } else if (companionIdx == -1) {
                        companionIdx = i
                        break
                    }
                }
            }
            if (primaryIdx == -1 || companionIdx == -1) return
            if (companionIdx >= selections.size || companionIdx >= definitions.size) return

            // Hard Media3 1.9.5 invariants (MediaPeriodHolder + ProgressiveMediaPeriod):
            if (params.getRendererDisabled(companionIdx)) return
            if (info.getTrackGroups(companionIdx).length != 0) return
            if (definitions[primaryIdx] == null || definitions[companionIdx] != null) return
            val primarySelection = selections[primaryIdx] ?: return
            if (selections[companionIdx] != null) return
            if (primarySelection.length() != 1) return

            val primaryGroup = primarySelection.trackGroup
            val primaryFormat = primarySelection.selectedFormat
            val primaryGroups = info.getTrackGroups(primaryIdx)
            val supports = handoff.rendererFormatSupports[primaryIdx]

            val pick = CompanionPolicy.pickCompanion(
                primaryGroup = primaryGroup,
                primaryFormat = primaryFormat,
                mappedGroups = primaryGroups,
                isGroupHandled = { g ->
                    g in supports.indices &&
                        supports[g].isNotEmpty() &&
                        RendererCapabilities.getFormatSupport(supports[g][0]) == C.FORMAT_HANDLED
                },
                isBrainMergedExternal = isBrainMergedExternal,
            ) ?: return

            if (pick.group === primaryGroup || pick.group.length != 1) return
            selections[companionIdx] = FixedTrackSelection(pick.group, 0)
        }
    }

    companion object {
        private const val TAG = "CompanionTrackSelector"
    }
}

/**
 * Immutable cue snapshot captured on the playback thread and delivered FIFO to the main thread.
 */
data class DualCueSnapshot(
    val primaryCues: List<Cue>,
    val companionCues: List<Cue>,
    val primaryStream: SampleStream?,
    val companionStream: SampleStream?,
    val presentationTimeUs: Long,
)

/**
 * Captures synchronous [TextOutput] callbacks from both stock [TextRenderer]s (`outputLooper = null`),
 * keys each slot by its renderer's actual [SampleStream] identity, and coalesces callbacks within a
 * single playback-looper turn into one FIFO snapshot on [mainHandler].
 *
 * Every playback-thread entry point is wrapped in `runCatching` so an app-level bug can never throw
 * onto ExoPlayer's playback thread.
 */
class DualTextCueBridge(
    private val mainHandler: Handler,
    private val onSnapshot: (DualCueSnapshot) -> Unit,
) {
    @Volatile private var primaryRenderer: TextRenderer? = null
    @Volatile private var companionRenderer: TextRenderer? = null
    @Volatile private var disposed = false

    // Accessed strictly on the current ExoPlayer playback looper, except when reset/attached before start.
    @Volatile private var playbackHandler: Handler? = null
    @Volatile private var flushPending = false
    @Volatile private var lastPrimaryStream: SampleStream? = null
    @Volatile private var lastCompanionStream: SampleStream? = null
    @Volatile private var lastPrimaryCues: List<Cue> = emptyList()
    @Volatile private var lastCompanionCues: List<Cue> = emptyList()
    @Volatile private var lastPresentationTimeUs: Long = C.TIME_UNSET

    private val flushRunnable = Runnable {
        flushPending = false
        if (disposed) return@Runnable
        runCatching {
            syncStreamsOnPlaybackThread()
            val snapshot = DualCueSnapshot(
                primaryCues = lastPrimaryCues,
                companionCues = lastCompanionCues,
                primaryStream = lastPrimaryStream,
                companionStream = lastCompanionStream,
                presentationTimeUs = lastPresentationTimeUs,
            )
            mainHandler.post {
                if (!disposed) onSnapshot(snapshot)
            }
        }.onFailure { t ->
            Log.w(TAG, "DualTextCueBridge flush error: ${t.javaClass.simpleName}: ${t.message}")
        }
    }

    val primaryOutput: TextOutput = TextOutput { cueGroup ->
        onPlaybackCues(isPrimary = true, cueGroup = cueGroup)
    }

    val companionOutput: TextOutput = TextOutput { cueGroup ->
        onPlaybackCues(isPrimary = false, cueGroup = cueGroup)
    }

    fun attachRenderers(primary: TextRenderer, companion: TextRenderer) {
        reset()
        primaryRenderer = primary
        companionRenderer = companion
    }

    /** Clears coalesced playback-thread state so a rebuilt player or new looper can never deadlock. */
    fun reset() {
        flushPending = false
        playbackHandler = null
        lastPrimaryStream = null
        lastCompanionStream = null
        lastPrimaryCues = emptyList()
        lastCompanionCues = emptyList()
        lastPresentationTimeUs = C.TIME_UNSET
    }

    /** Permanently silences late callbacks from a released ExoPlayer instance. */
    fun dispose() {
        disposed = true
        primaryRenderer = null
        companionRenderer = null
        reset()
    }

    private fun onPlaybackCues(isPrimary: Boolean, cueGroup: CueGroup) {
        if (disposed) return
        runCatching {
            syncStreamsOnPlaybackThread()
            val cues = if (cueGroup.cues.isEmpty()) emptyList() else ArrayList(cueGroup.cues)
            if (isPrimary) {
                lastPrimaryCues = cues
            } else {
                lastCompanionCues = cues
            }
            if (cueGroup.presentationTimeUs != C.TIME_UNSET) {
                lastPresentationTimeUs = cueGroup.presentationTimeUs
            }

            val looper = Looper.myLooper()
            if (looper != null) {
                val existing = playbackHandler
                val handler = if (existing != null && existing.looper === looper) {
                    existing
                } else {
                    // Switched to a new playback thread/looper (e.g. player rebuild): clear any
                    // orphaned flush flag that belonged to a dead/quitting looper.
                    flushPending = false
                    Handler(looper).also { playbackHandler = it }
                }
                if (!flushPending) {
                    flushPending = true
                    if (!handler.post(flushRunnable)) {
                        // Playback looper is already quitting; never leave flushPending latched true.
                        flushPending = false
                    }
                }
            } else {
                val snapshot = DualCueSnapshot(
                    primaryCues = lastPrimaryCues,
                    companionCues = lastCompanionCues,
                    primaryStream = lastPrimaryStream,
                    companionStream = lastCompanionStream,
                    presentationTimeUs = lastPresentationTimeUs,
                )
                mainHandler.post {
                    if (!disposed) onSnapshot(snapshot)
                }
            }
        }.onFailure { t ->
            flushPending = false
            Log.w(TAG, "DualTextCueBridge capture error: ${t.javaClass.simpleName}: ${t.message}")
        }
    }

    private fun syncStreamsOnPlaybackThread() {
        val pStream = primaryRenderer?.stream
        if (pStream !== lastPrimaryStream) {
            lastPrimaryStream = pStream
            lastPrimaryCues = emptyList()
        }
        val cStream = companionRenderer?.stream
        if (cStream !== lastCompanionStream) {
            lastCompanionStream = cStream
            lastCompanionCues = emptyList()
        }
    }

    companion object {
        private const val TAG = "DualTextCueBridge"
    }
}

/**
 * Stateful main-thread cue merger implementing the never-stack forced-overlay policy:
 * - Strict gap + SDH-placeholder yield (never stacks two subtitle tracks simultaneously).
 * - Any bitmap cue on either side -> strict gap-fill only.
 * - 5-second recent-primary history + sticky per-cue duplicate suppression so ±300 ms offset
 *   duplicate tails never flash on screen after the primary cue clears.
 */
class ForcedOverlayMerger(
    private val historyWindowMs: Long = 5_000L,
) {
    private data class RecentPrimary(
        val text: String,
        val tokens: Set<String>,
        val seenAtMs: Long,
    )

    private val recentPrimary = ArrayDeque<RecentPrimary>()
    private val suppressedCompanionKeys = HashSet<String>()

    fun reset() {
        recentPrimary.clear()
        suppressedCompanionKeys.clear()
    }

    fun merge(
        primaryCues: List<Cue>,
        companionCues: List<Cue>,
        nowMs: Long,
    ): List<Cue> {
        pruneHistory(nowMs)

        // Record non-placeholder primary dialogue lines into the 5 s dedup history.
        val activePrimaryNorms = ArrayList<Pair<String, Set<String>>>()
        for (cue in primaryCues) {
            val text = cue.text?.toString() ?: continue
            val dialogueLines = text.lines().map { it.trim() }.filter { it.isNotEmpty() && !isPlaceholderLine(it) }
            for (line in dialogueLines) {
                val norm = normalizeForDedup(line)
                if (norm.isNotEmpty()) {
                    val tokens = tokenize(norm)
                    activePrimaryNorms += norm to tokens
                    recentPrimary.addLast(RecentPrimary(norm, tokens, nowMs))
                }
            }
            if (dialogueLines.size > 1) {
                val joined = normalizeForDedup(dialogueLines.joinToString(" "))
                if (joined.isNotEmpty()) {
                    val tokens = tokenize(joined)
                    activePrimaryNorms += joined to tokens
                    recentPrimary.addLast(RecentPrimary(joined, tokens, nowMs))
                }
            }
        }

        if (companionCues.isEmpty()) {
            suppressedCompanionKeys.clear()
            return primaryCues
        }

        // Bitmap on either side -> strict gap-fill only (no text comparison possible on bitmaps).
        if (primaryCues.any { it.bitmap != null } || companionCues.any { it.bitmap != null }) {
            return if (primaryCues.isNotEmpty()) primaryCues else companionCues
        }

        // Prune sticky suppressions for companion cues that have ended.
        val currentCompanionKeys = HashSet<String>(companionCues.size)
        for (cue in companionCues) {
            currentCompanionKeys += companionKey(cue)
        }
        suppressedCompanionKeys.retainAll(currentCompanionKeys)

        // Filter companion cues against active + recent (5 s) primary history with sticky suppression.
        val survivingCompanion = ArrayList<Cue>(companionCues.size)
        for (cue in companionCues) {
            val key = companionKey(cue)
            if (key in suppressedCompanionKeys) continue
            val text = cue.text?.toString().orEmpty()
            val norm = normalizeForDedup(text)
            if (norm.isNotEmpty() && matchesAnyPrimary(norm, text, activePrimaryNorms)) {
                suppressedCompanionKeys += key
                continue
            }
            survivingCompanion += cue
        }

        if (survivingCompanion.isEmpty()) {
            return primaryCues
        }

        // Primary has real dialogue? Never stack — keep primary untouched.
        // Primary is empty OR 100% bracketed/parenthesized SDH placeholder lines? Yield to companion!
        if (primaryCues.isEmpty() || isAllPlaceholderCues(primaryCues)) {
            return survivingCompanion
        }
        return primaryCues
    }

    private fun pruneHistory(nowMs: Long) {
        if (recentPrimary.isNotEmpty() && nowMs < recentPrimary.last().seenAtMs) {
            recentPrimary.clear()
            suppressedCompanionKeys.clear()
            return
        }
        while (recentPrimary.isNotEmpty() && nowMs - recentPrimary.first().seenAtMs > historyWindowMs) {
            recentPrimary.removeFirst()
        }
        while (recentPrimary.size > 64) {
            recentPrimary.removeFirst()
        }
    }

    private fun companionKey(cue: Cue): String =
        normalizeForDedup(cue.text?.toString().orEmpty())

    private fun matchesAnyPrimary(
        companionNorm: String,
        rawCompanionText: String,
        activePrimaryNorms: List<Pair<String, Set<String>>>,
    ): Boolean {
        val compTokens = tokenize(companionNorm)
        val compLines = rawCompanionText.lines()
            .map { normalizeForDedup(it) }
            .filter { it.isNotEmpty() }

        fun matches(primaryNorm: String, primaryTokens: Set<String>): Boolean {
            if (companionNorm == primaryNorm) return true
            if (compLines.isNotEmpty() && compLines.all { it == primaryNorm }) return true
            if (compTokens.size >= 4 && primaryTokens.size >= 4) {
                val overlap = compTokens.count { it in primaryTokens }
                val containment = overlap.toDouble() / compTokens.size.toDouble()
                if (containment >= 0.9) return true
                val union = compTokens.size + primaryTokens.size - overlap
                if (union > 0 && overlap.toDouble() / union.toDouble() >= 0.8) return true
            }
            return false
        }

        for ((pNorm, pTokens) in activePrimaryNorms) {
            if (matches(pNorm, pTokens)) return true
        }
        for (entry in recentPrimary) {
            if (matches(entry.text, entry.tokens)) return true
        }
        return false
    }

    companion object {
        private val HTML_TAG_RE = Regex("""<[^>]+>""")
        private val ASS_TAG_RE = Regex("""\{[^}]*\}""")
        private val PLACEHOLDER_LINE_RE = Regex("""^\s*[-–—♪♫]*\s*[\[(][^\]()]+[\])]\s*[♪♫]*\s*$""")
        private val NON_WORD_RE = Regex("""[^\p{L}\p{N}\s]+""")
        private val SPACE_RE = Regex("""\s+""")

        /** True when [line] is a standalone bracketed/parenthesized SDH cue (e.g. `- [speaks Harkonnen]`). */
        fun isPlaceholderLine(line: String): Boolean = PLACEHOLDER_LINE_RE.matches(line)

        /** True when every non-empty line across [cues] is a standalone SDH placeholder. */
        fun isAllPlaceholderCues(cues: List<Cue>): Boolean {
            var sawNonEmpty = false
            for (cue in cues) {
                if (cue.bitmap != null) return false
                val text = cue.text?.toString() ?: continue
                for (raw in text.lines()) {
                    val trimmed = raw.trim()
                    if (trimmed.isEmpty()) continue
                    sawNonEmpty = true
                    if (!isPlaceholderLine(trimmed)) return false
                }
            }
            return sawNonEmpty
        }

        /** NFKC + lowercase + strip tags/punctuation/speaker dashes + collapse whitespace. */
        fun normalizeForDedup(raw: CharSequence): String {
            if (raw.isEmpty()) return ""
            val nfkc = Normalizer.normalize(raw, Normalizer.Form.NFKC)
            val stripped = nfkc
                .replace(ASS_TAG_RE, " ")
                .replace(HTML_TAG_RE, " ")
                .lowercase(Locale.ROOT)
                .replace(NON_WORD_RE, " ")
                .replace(SPACE_RE, " ")
                .trim()
            return stripped
        }

        fun tokenize(normalized: String): Set<String> =
            if (normalized.isEmpty()) emptySet() else normalized.split(' ').filterTo(HashSet()) { it.isNotEmpty() }
    }
}
