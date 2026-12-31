@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.net.Uri
import android.os.SystemClock
import androidx.media3.common.C
import androidx.media3.common.MimeTypes
import androidx.media3.datasource.DataSource
import androidx.media3.datasource.DataSourceUtil
import androidx.media3.datasource.DataSpec
import androidx.media3.datasource.HttpDataSource
import androidx.media3.datasource.TransferListener
import androidx.media3.datasource.okhttp.OkHttpDataSource
import androidx.media3.extractor.SeekPoint
import okhttp3.Call
import okhttp3.Callback
import okhttp3.Response
import java.io.ByteArrayOutputStream
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.File
import java.io.IOException
import java.security.MessageDigest
import java.util.Locale
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import java.util.zip.CRC32

private fun HttpDataSource.requireRange(start: Long, length: Long, total: Long) {
    val range = responseHeaders.entries.firstOrNull { it.key.equals("Content-Range", true) }
        ?.value?.singleOrNull()
    if (responseCode != 206 || range != "bytes $start-${start + length - 1}/$total") {
        throw IOException("MKV range mismatch")
    }
}

/**
 * Accelerates progressive Matroska (`.mkv`) playback startup on Fire TV without bypassing
 * [PlaybackHttp]'s DNS/redirect guards:
 *
 * 1. **Zero-EOF-Seek Fast-Start (`FLAG_DISABLE_SEEK_FOR_CUES` + [DeferredCuesSeekMap]):**
 *    On cold uncached `0:00` opens (and on any VKC2 capsule hit with a pre-decoded video-only
 *    [MkvSeekIndex]), `MatroskaExtractor` skips the EOF `Cues` detour completely and rolls
 *    straight from `EBML -> Info -> Tracks -> Cluster 1` on a single continuous HTTP GET (0 extra
 *    RTTs, 0 closes, 0 drains). After Frame 0 renders or on an early scrub, bounded background
 *    reads populate [DeferredCuesSeekMap] with video keyframes and save a compact VKC2
 *    capsule (`head + SeekIndex`) for instant future resumes.
 *
 * 2. **Speculative Early Continuation Pre-Open on Capsule Hits:**
 *    As soon as [armSession] hits a cached capsule (both `src=cdn` and `src=lan`), it opens the
 *    exact continuation Range (`headBytes.size` for `0:00`, or the keyframe's `clusterFileOffset`
 *    for mid-movie resume) on a background thread so upstream RTT + first Cluster bytes arrive in
 *    parallel with Media3 `tracks` + OMX `vdec` initialization.
 *
 * 3. **Cold resume:** Pre-open the Brain's video Cluster before Media3 reads the original
 *    header. The deferred map directs the launch seek to that range. Without a usable point,
 *    stock Matroska extraction reads Cues before seeking.
 */
internal class MkvIgnitionController(
    cacheDir: File,
    private val clockMs: () -> Long = { SystemClock.elapsedRealtime() },
) {
    private val cache = MkvIgnitionCache(File(cacheDir, "mkv-capsules"))
    private val bgExecutor = Executors.newCachedThreadPool { r ->
        Thread(r, "velvet-mkv-bg").apply { isDaemon = true }
    }

    @Volatile private var activeSession: ArmedSession? = null
    @Volatile private var upstreamFactoryRef: HttpSources? = null

    // Both paths share PlaybackHttp's guarded calls, supplier headers and connection pool.
    internal class HttpSources(private val calls: Call.Factory, private val userAgent: String? = null) {
        val playback = OkHttpDataSource.Factory(calls).setUserAgent(userAgent)

        // Media3 skips position bytes inside open() on HTTP 200. Reject ignored ranges
        // before handing the response to its callback, even for multi-GB offsets.
        fun ranges(preopen: PreopenedRange? = null): HttpDataSource.Factory =
            ranges(onCall = preopen?.let { p -> { call -> p.track(call) } })

        fun ranges(onCall: ((Call) -> Unit)?): HttpDataSource.Factory {
            val strict = Call.Factory { request ->
                val call = calls.newCall(request)
                onCall?.invoke(call)
                object : Call by call {
                    override fun enqueue(responseCallback: Callback) {
                        call.enqueue(object : Callback by responseCallback {
                            override fun onResponse(call: Call, response: Response) {
                                if (response.code == 206) {
                                    responseCallback.onResponse(call, response)
                                } else {
                                    call.cancel()
                                    response.close()
                                    responseCallback.onFailure(call, IOException("Expected partial MKV response"))
                                }
                            }
                        })
                    }
                }
            }
            return OkHttpDataSource.Factory(strict).setUserAgent(userAgent)
        }
    }

    /** Result of peeking a cached capsule before `/api/v1/streams/play`. */
    internal data class PlayIgnitionHints(
        val skipHeadBytes: Long?,
        val resumeByteOffset: Long?,
        val snappedStartMs: Long?,
    )

    internal class PreopenedRange(
        val url: String,
        val position: Long,
        private val awaitTimeoutMs: Long = PREOPEN_AWAIT_MS,
        private val expectedLength: Long? = null,
    ) {
        private val lock = Any()
        private val ready = CountDownLatch(1)

        // All state transitions below are guarded by `lock`.
        private var state: State = State.OPENING
        private var openingCall: Call? = null
        private var dataSource: HttpDataSource? = null
        private var openResult: Long = C.LENGTH_UNSET.toLong()
        var error: Throwable? = null
            private set

        private enum class State {
            OPENING,
            READY,
            CLAIMED,
            CLOSED,
        }

        fun track(call: Call) {
            val cancelled = synchronized(lock) {
                if (state == State.OPENING) openingCall = call
                state != State.OPENING
            }
            if (cancelled) call.cancel()
        }

        fun start(factory: HttpDataSource.Factory, executor: java.util.concurrent.Executor) {
            val shouldRun = synchronized(lock) { state == State.OPENING }
            if (!shouldRun) {
                ready.countDown()
                return
            }
            try {
                executor.execute {
                    val stillOpening = synchronized(lock) { state == State.OPENING }
                    if (!stillOpening) {
                        ready.countDown()
                        return@execute
                    }
                    val ds = factory.createDataSource()
                    var closeAfterUnlock = false
                    try {
                        val spec = DataSpec.Builder()
                            .setUri(Uri.parse(url))
                            .setPosition(position)
                            .setLength(C.LENGTH_UNSET.toLong())
                            .build()
                        val ret = ds.open(spec)
                        val stream = if (expectedLength != null) checkedCluster(ds, expectedLength) else ds
                        synchronized(lock) {
                            if (state == State.OPENING) {
                                openingCall = null
                                dataSource = stream
                                openResult = ret
                                state = State.READY
                            } else {
                                // Cancelled or timed-out claim already moved state to CLOSED.
                                closeAfterUnlock = true
                            }
                        }
                    } catch (t: Throwable) {
                        closeAfterUnlock = true
                        synchronized(lock) {
                            openingCall = null
                            error = t
                            if (state == State.OPENING) state = State.CLOSED
                        }
                    } finally {
                        ready.countDown()
                        if (closeAfterUnlock) {
                            runCatching { ds.close() }
                        }
                    }
                }
            } catch (t: Throwable) {
                synchronized(lock) {
                    error = t
                    if (state == State.OPENING) state = State.CLOSED
                }
                ready.countDown()
            }
        }

        // A cached remote index can go stale even when the total size is unchanged. Check
        // the same response we'll adopt, then replay the four bytes to Media3 exactly once.
        private fun checkedCluster(ds: HttpDataSource, total: Long): HttpDataSource {
            ds.requireRange(position, total - position, total)
            val id = byteArrayOf(0x1f, 0x43, 0xb6.toByte(), 0x75)
            val prefix = DataSourceUtil.readExactly(ds, id.size)
            if (!prefix.contentEquals(id)) throw IOException("Invalid MKV resume Cluster")
            return object : HttpDataSource by ds {
                private var pos = 0
                override fun read(buffer: ByteArray, offset: Int, length: Int): Int {
                    if (pos == prefix.size) return ds.read(buffer, offset, length)
                    val n = minOf(length, prefix.size - pos)
                    prefix.copyInto(buffer, offset, pos, pos + n)
                    pos += n
                    return n
                }
            }
        }

        /** Whether [claim] may still succeed. Never waits. */
        fun isClaimable(): Boolean = synchronized(lock) { state == State.OPENING || state == State.READY }

        fun awaitReady(): Boolean = try {
            ready.await(awaitTimeoutMs, TimeUnit.MILLISECONDS) && synchronized(lock) { state == State.READY }
        } catch (_: InterruptedException) {
            cancel()
            throw java.io.InterruptedIOException()
        }

        /** Claims the pre-opened [HttpDataSource] if it matches `(url, position)`. */
        fun claim(reqUrl: String, reqPos: Long): Pair<HttpDataSource, Long>? {
            if (reqUrl != url || reqPos != position) return null
            if (!awaitReady()) {
                cancel()
                return null
            }
            return synchronized(lock) {
                if (state != State.READY) return null
                val ds = checkNotNull(dataSource)
                dataSource = null
                state = State.CLAIMED
                ds to openResult
            }
        }

        fun cancel() {
            val call: Call?
            val toClose: HttpDataSource?
            synchronized(lock) {
                if (state == State.CLAIMED || state == State.CLOSED) return
                call = openingCall
                openingCall = null
                toClose = dataSource
                dataSource = null
                state = State.CLOSED
            }
            call?.cancel()
            // Wake any thread blocked inside `claim()` immediately instead of waiting out the timeout.
            ready.countDown()
            if (toClose != null) {
                runCatching { toClose.close() }
            }
        }

        companion object {
            private const val PREOPEN_AWAIT_MS = 1_500L
        }
    }

    internal class ArmedSession(
        val url: String,
        val capsuleKey: String?,
        val isMkv: Boolean,
        val isLanUrl: Boolean,
        @Volatile var fastStartEnabled: Boolean,
        @Volatile var cachedCapsule: MkvIgnitionCapsule?,
        val brainResume: StreamPayloads.MkvResume? = null,
        val requestedStartMs: Long = 0L,
    ) {
        /** A brain addon relay: no request that only speeds things up, and no drain. */
        val isAddonRelay: Boolean = BrainUrls.isAddonMediaUrl(url)

        /**
         * Whether closing a bounded window reads its remainder to keep the connection. Not on a LAN
         * brain stream (a 1 ms local socket gains nothing) nor on an addon relay (the bytes may come
         * from Usenet through the relay). A Brain resume already has its continuation open.
         */
        val drainsBoundedRemainder: Boolean get() = !isLanUrl && !isAddonRelay && brainResume == null

        /** Whether a speculative continuation may be opened before the player asks for it. */
        val mayPreopen: Boolean get() = !isAddonRelay

        @Volatile var knownTotalLength: Long = cachedCapsule?.totalLength ?: C.LENGTH_UNSET.toLong()
        @Volatile var rangeSupported: Boolean = true
        @Volatile var hasCompletedCuesProbe: Boolean = false
        @Volatile var hasStreamedCluster: Boolean = false
        @Volatile var capsuleInvalidated: Boolean = false
        @Volatile var capsuleSaved: Boolean = false
        @Volatile var deferredSeekMap: DeferredCuesSeekMap? = null
        @Volatile var preopenedRange: PreopenedRange? = null

        val capsuleHits = AtomicInteger(0)
        val boundedReuses = AtomicInteger(0)
        val drainedBytes = AtomicLong(0L)
        val preopenAdopted = AtomicBoolean(false)
        val cuesHydrationStarted = AtomicBoolean(false)
        val firstFrameSeen = AtomicBoolean(false)

        // Collected during a cold MKV open (single playback loader thread, guarded by monitor for safety).
        private val lock = Any()
        private var pendingHead: ByteArrayOutputStream? = null
        private var teedHead: ByteArray? = null
        private var teedCuesOffset: Long = -1L
        private var teedCues: ByteArray? = null
        private var teedSeekIndex: MkvSeekIndex? = cachedCapsule?.seekIndex
        private var headBuffersReleased: Boolean = false
        private var hydrationCancelled: Boolean = false
        private var hydrationCall: Call? = null

        fun trackHydrationCall(call: Call) {
            val cancelNow = synchronized(lock) {
                if (hydrationCancelled) {
                    true
                } else {
                    hydrationCall = call
                    false
                }
            }
            if (cancelNow) call.cancel()
        }

        fun clearHydrationCall() {
            synchronized(lock) {
                hydrationCall = null
            }
        }

        fun isHydrationCancelled(): Boolean = synchronized(lock) {
            hydrationCancelled
        }

        fun cancelHydration() {
            val call = synchronized(lock) {
                hydrationCancelled = true
                val c = hydrationCall
                hydrationCall = null
                c
            }
            call?.cancel()
        }

        fun setPendingHead(out: ByteArrayOutputStream) {
            synchronized(lock) {
                if (!headBuffersReleased) {
                    pendingHead = out
                }
            }
        }

        fun clearPendingHead(out: ByteArrayOutputStream) {
            synchronized(lock) {
                if (pendingHead === out) {
                    pendingHead = null
                }
            }
        }

        fun recordHead(bytes: ByteArray) {
            if (bytes.isEmpty()) return
            synchronized(lock) {
                if (headBuffersReleased) {
                    pendingHead = null
                    return
                }
                val cur = teedHead
                if (cur == null || bytes.size > cur.size) {
                    teedHead = bytes
                }
                pendingHead = null
            }
        }

        // An explicit seek can precede the loader closing its initial header request.
        fun getTeedHead(earlySeek: Boolean): ByteArray? = synchronized(lock) {
            val recorded = teedHead
            val pending = pendingHead
            if (!earlySeek) {
                // If a retry is actively capturing a fuller head after a truncated first read, wait for it.
                if (pending != null && (recorded == null || recorded.size.toLong() < HEAD_WINDOW_BYTES)) {
                    return@synchronized null
                }
                return@synchronized recorded
            }
            val active = pending?.toByteArray()?.takeIf { it.isNotEmpty() }
            when {
                recorded == null -> active
                active == null -> recorded
                active.size > recorded.size -> active
                else -> recorded
            }
        }

        fun hasHeadBuffer(): Boolean = synchronized(lock) {
            teedHead != null || pendingHead != null || teedCues != null
        }

        fun retainedHeadBytes(): Int = synchronized(lock) {
            (teedHead?.size ?: 0) + (pendingHead?.size() ?: 0) + (teedCues?.size ?: 0)
        }

        fun isHeadBufferReleased(): Boolean = synchronized(lock) {
            headBuffersReleased
        }

        fun releaseHeadBuffers() {
            synchronized(lock) {
                headBuffersReleased = true
                pendingHead = null
                teedHead = null
                teedCues = null
            }
        }

        fun recordCues(offset: Long, bytes: ByteArray) {
            if (offset <= 0L || bytes.isEmpty()) return
            synchronized(lock) {
                if (headBuffersReleased) return
                if (teedCues == null || bytes.size > teedCues!!.size) {
                    teedCuesOffset = offset
                    teedCues = bytes
                }
            }
        }

        fun recordSeekIndex(index: MkvSeekIndex) {
            synchronized(lock) {
                teedSeekIndex = index
            }
        }

        fun buildSaveableCapsule(): MkvIgnitionCapsule? {
            val key = capsuleKey ?: return null
            val total = knownTotalLength
            if (total <= 0L || capsuleInvalidated) return null
            return synchronized(lock) {
                val head = teedHead ?: return null
                val cues = teedCues ?: ByteArray(0)
                val cuesOff = if (cues.isNotEmpty()) teedCuesOffset else -1L
                val parsedIndex = teedSeekIndex ?: if (cues.isNotEmpty()) {
                    MkvEbmlParser.parseHead(head, total)?.let { h ->
                        MkvEbmlParser.parseCues(
                            cuesBytes = cues,
                            segmentDataOffset = h.segmentDataOffset,
                            timecodeScaleNs = h.timecodeScaleNs,
                            videoTrackNumber = h.videoTrackNumber,
                            firstClusterOffset = h.firstClusterOffset,
                            durationUs = h.durationUs,
                        ) ?: return null
                    }
                } else {
                    null
                }
                // Once we have a compact binary SeekIndex, we no longer need to persist 1 MiB of
                // raw EBML Cues bytes on disk — keeping capsules ~520 KiB and parse-free!
                val storeCuesBytes = if (parsedIndex != null) ByteArray(0) else cues
                MkvIgnitionCapsule(
                    key = key,
                    totalLength = total,
                    headBytes = head,
                    cuesOffset = cuesOff,
                    cuesBytes = storeCuesBytes,
                    seekIndex = parsedIndex,
                )
            }
        }

        fun hasBothHeadAndCues(): Boolean = synchronized(lock) {
            teedHead != null && (teedCues != null || teedSeekIndex != null)
        }

        fun cancelPreopen() {
            val p = preopenedRange
            preopenedRange = null
            p?.cancel()
        }

        fun summary(): String {
            if (!isMkv) return "capsule=bypass"
            val state = when {
                capsuleInvalidated -> "invalidated"
                capsuleHits.get() > 0 -> "hit(${capsuleHits.get()})"
                capsuleKey != null -> "miss"
                else -> "nokey"
            }
            val drainKb = drainedBytes.get() / 1024L
            val fs = if (fastStartEnabled) 1 else 0
            val po = if (preopenAdopted.get()) 1 else 0
            return "capsule=$state faststart=$fs preopen=$po bounded=${boundedReuses.get()} drain_kb=$drainKb"
        }
    }

    /** Starts loading a disk capsule off the main thread in parallel with `/api/v1/streams/play`. */
    fun prefetchCapsuleAsync(capsuleKey: String?) {
        if (capsuleKey == null || bgExecutor.isShutdown) return
        if (cache.peekMemory(capsuleKey) != null) return
        runCatching {
            bgExecutor.execute {
                runCatching { loadAndUpgradeCapsule(capsuleKey) }
            }
        }
    }

    /**
     * Computes Brain `IgnitionHint` fields (`skip_head_bytes`, `resume_byte_offset`) and optional
     * keyframe-snapped start timestamp from an already-loaded capsule without blocking the UI
     * thread on disk I/O if not yet in memory.
     */
    fun peekPlayHints(capsuleKey: String?, startPositionSecs: Double): PlayIgnitionHints {
        if (capsuleKey == null) return PlayIgnitionHints(null, null, null)
        val cap = cache.peekMemory(capsuleKey) ?: return PlayIgnitionHints(null, null, null)
        val skipHead = cap.headBytes.size.toLong().takeIf { it > 0L }
        if (startPositionSecs > 0.5) {
            val sync = cap.seekIndex?.findSyncPoint((startPositionSecs * 1_000_000.0).toLong())
            if (sync != null && sync.second in 1 until cap.totalLength) {
                return PlayIgnitionHints(
                    skipHeadBytes = skipHead,
                    resumeByteOffset = sync.second,
                    snappedStartMs = (sync.first / 1000L).coerceAtLeast(0L),
                )
            }
        }
        return PlayIgnitionHints(
            skipHeadBytes = skipHead,
            resumeByteOffset = null,
            snappedStartMs = null,
        )
    }

    /**
     * Arms the controller for the next playback item before `ExoPlayer.prepare()`.
     * Returns the effective start position in ms (snapped to the preceding video keyframe when a
     * cached [MkvSeekIndex] is available for a mid-movie resume).
     */
    fun armSession(
        url: String,
        capsuleKey: String?,
        isMkv: Boolean,
        startPositionMs: Long = 0L,
        isLanUrl: Boolean = isLocalLanStreamUrl(url),
        enableFastStart: Boolean = false,
        brainResume: StreamPayloads.MkvResume? = null,
    ): Long {
        clearSession()
        val loaded = if (isMkv && capsuleKey != null) loadAndUpgradeCapsule(capsuleKey) else null
        val seekIndex = loaded?.seekIndex
        val resume = brainResume?.takeIf {
            enableFastStart && isMkv && seekIndex == null && !BrainUrls.isAddonMediaUrl(url) &&
                startPositionMs in 1L..(Long.MAX_VALUE / 1000) && it.timeMs in 0L..startPositionMs &&
                it.totalLength > HEAD_WINDOW_BYTES && it.clusterOffset in 1L..(it.totalLength - 5L)
        }
        val fastStart = enableFastStart && isMkv && (startPositionMs <= 0L || seekIndex != null || resume != null)

        // Keep the original timestamp for stock seeking if the pre-open fails validation.
        var effectiveStartMs = startPositionMs
        var preopenOffset: Long? = resume?.clusterOffset
        if (loaded != null && isMkv) {
            if (startPositionMs > 500L && seekIndex != null) {
                val sync = seekIndex.findSyncPoint(startPositionMs * 1000L)
                if (sync != null && sync.second in 1 until loaded.totalLength) {
                    effectiveStartMs = (sync.first / 1000L).coerceAtLeast(0L)
                    preopenOffset = sync.second
                }
            } else if (startPositionMs <= 0L && loaded.headBytes.isNotEmpty() && loaded.headBytes.size.toLong() < loaded.totalLength) {
                preopenOffset = loaded.headBytes.size.toLong()
            }
        }

        val session = ArmedSession(
            url = url,
            capsuleKey = capsuleKey,
            isMkv = isMkv,
            isLanUrl = isLanUrl,
            fastStartEnabled = fastStart,
            // A head-only capsule may describe an older revision. Pair the hint with fresh bytes.
            cachedCapsule = if (resume == null) loaded else null,
            brainResume = resume,
            requestedStartMs = startPositionMs,
        )

        // Start speculative continuation GET in parallel with ExoPlayer tracks + vdec init!
        val factory = upstreamFactoryRef
        if (preopenOffset != null && session.mayPreopen && (factory != null || resume != null) && !bgExecutor.isShutdown) {
            val pre = PreopenedRange(url, preopenOffset, expectedLength = resume?.totalLength)
            session.preopenedRange = pre
            if (factory != null) pre.start(factory.ranges(pre), bgExecutor)
        }

        activeSession = session
        return effectiveStartMs
    }

    private fun loadAndUpgradeCapsule(capsuleKey: String): MkvIgnitionCapsule? {
        val cap = cache.load(capsuleKey) ?: return null
        if (cap.seekIndex != null || cap.cuesBytes.isEmpty()) return cap
        // One-time upgrade of legacy VKC1 capsule (head + raw Cues) -> VKC2 (head + compact SeekIndex).
        val headInfo = MkvEbmlParser.parseHead(cap.headBytes, cap.totalLength) ?: return cap
        val idx = MkvEbmlParser.parseCues(
            cuesBytes = cap.cuesBytes,
            segmentDataOffset = headInfo.segmentDataOffset,
            timecodeScaleNs = headInfo.timecodeScaleNs,
            videoTrackNumber = headInfo.videoTrackNumber,
            firstClusterOffset = headInfo.firstClusterOffset,
            durationUs = headInfo.durationUs,
        ) ?: return cap
        val upgraded = cap.copy(cuesBytes = ByteArray(0), seekIndex = idx)
        cache.saveAsync(upgraded)
        return upgraded
    }

    /** Capture the item at extractor creation. Cluster 1 can arrive after the next item arms. */
    fun captureSeekMapFactory(uri: Uri): ((Long, Long) -> DeferredCuesSeekMap)? {
        val session = activeSession?.takeIf { it.fastStartEnabled && it.url == uri.toString() } ?: return null
        return { durationUs, firstClusterOffset -> createDeferredSeekMap(session, durationUs, firstClusterOffset) }
    }

    private fun createDeferredSeekMap(
        session: ArmedSession,
        durationUs: Long,
        firstClusterOffset: Long,
    ): DeferredCuesSeekMap {
        // Reprepare shares the session's in-flight fetch, resolved index or terminal failure.
        val map = synchronized(session) {
            if (session !== activeSession || !session.fastStartEnabled) {
                return DeferredCuesSeekMap(durationUs, firstClusterOffset).apply { markUnavailable() }
            }
            session.deferredSeekMap ?: DeferredCuesSeekMap(
                initialDurationUs = durationUs,
                firstClusterOffset = firstClusterOffset,
                initialIndex = session.cachedCapsule?.seekIndex,
                resumePoint = session.brainResume?.let { SeekPoint(it.timeMs * 1000, it.clusterOffset) },
                resumeTargetUs = session.requestedStartMs * 1000L,
                onSeekWithoutIndex = { maybeStartDeferredCuesHydration(session, earlySeek = true) },
            ).also { session.deferredSeekMap = it }
        }
        maybeStartDeferredCuesHydration(session)
        return map
    }

    /**
     * Called once the first video frame has been rendered. For cold fast-start plays,
     * kicks off the out-of-band EOF `Cues` fetch so scrubbing gets exact keyframes and future
     * plays hit the VKC2 disk capsule — without ever stealing bandwidth from Frame 0.
     */
    fun onFirstFrameRendered() {
        val session = activeSession ?: return
        session.firstFrameSeen.set(true)
        // A short seek may already be satisfied by buffered samples from the head.
        if (session.brainResume != null) session.cancelPreopen()
        if (session.fastStartEnabled && session.cachedCapsule?.seekIndex == null) {
            maybeStartDeferredCuesHydration(session)
        }
    }

    internal fun maybeStartDeferredCuesHydration(session: ArmedSession, earlySeek: Boolean = false) {
        if (session !== activeSession || !session.fastStartEnabled || session.cachedCapsule?.seekIndex != null) return
        val map = session.deferredSeekMap ?: return
        if (session.cuesHydrationStarted.get()) return
        if (!earlySeek && !session.firstFrameSeen.get()) return
        val head = session.getTeedHead(earlySeek)
        if (head == null) {
            if (earlySeek) map.markUnavailable()
            return
        }
        val total = session.knownTotalLength
        val factory = upstreamFactoryRef
        if (total <= HEAD_WINDOW_BYTES || factory == null || bgExecutor.isShutdown) {
            map.markUnavailable()
            if (session.capsuleKey == null) session.releaseHeadBuffers()
            return
        }
        if (!session.cuesHydrationStarted.compareAndSet(false, true)) return

        try {
            bgExecutor.execute {
                try {
                    val index = runCatching { fetchSeekIndex(factory, session, head, total) }.getOrNull()
                    if (index == null || session.isHydrationCancelled()) {
                        map.markUnavailable()
                        return@execute
                    }
                    session.recordSeekIndex(index)
                    map.install(index)
                    if (!session.capsuleSaved) {
                        session.buildSaveableCapsule()?.let { cap ->
                            session.capsuleSaved = true
                            cache.saveAsync(cap)
                        }
                    }
                } finally {
                    session.clearHydrationCall()
                    if (session.capsuleKey == null || session.capsuleSaved || session.isHydrationCancelled()) {
                        session.releaseHeadBuffers()
                    }
                }
            }
        } catch (_: java.util.concurrent.RejectedExecutionException) {
            map.markUnavailable()
            if (session.capsuleKey == null) session.releaseHeadBuffers()
        }
    }

    private fun fetchSeekIndex(
        factory: HttpSources,
        session: ArmedSession,
        head: ByteArray,
        total: Long,
    ): MkvSeekIndex? {
        if (session.isHydrationCancelled()) return null
        val info = MkvEbmlParser.parseHead(head, total) ?: return null
        val offset = info.cuesFileOffset.takeIf { it in 1 until total } ?: return null
        val bytes = ByteArray(minOf(DEFERRED_CUES_MAX_BYTES, total - offset).toInt())
        val ds = factory.ranges(onCall = session::trackHydrationCall).createDataSource()
        // Brain's LAN buffer treats larger requests as a new main playback stream.
        // Keep each read within CUES_PREFETCH_MAX and assemble one complete element.
        var filled = 0
        var end = bytes.size
        while (filled < end) {
            if (session.isHydrationCancelled()) return null
            val start = offset + filled
            val limit = minOf(end, filled + CUES_REQUEST_BYTES)
            val length = (limit - filled).toLong()
            try {
                ds.open(DataSpec.Builder().setUri(session.url).setPosition(start).setLength(length).build())
                ds.requireRange(start, length, total)
                while (filled < limit) {
                    val n = ds.read(bytes, filled, limit - filled)
                    if (n <= 0) return null
                    filled += n
                }
            } finally {
                DataSourceUtil.closeQuietly(ds)
            }
            if (filled < end) {
                // Skip a second request when only trailing tags or attachments remain.
                val size = MkvEbmlParser.cuesElementLength(bytes) ?: return null
                if (size > bytes.size) return null
                end = size.toInt()
            }
        }
        return MkvEbmlParser.parseCues(
            bytes, info.segmentDataOffset, info.timecodeScaleNs, info.videoTrackNumber,
            info.firstClusterOffset, info.durationUs,
        )
    }

    fun clearSession() {
        val prev = activeSession
        activeSession = null
        prev?.cancelPreopen()
        prev?.cancelHydration()
        prev?.deferredSeekMap?.markUnavailable()
        prev?.releaseHeadBuffers()
    }

    /** Shuts down background executors and releases any active pre-opened upstream socket. */
    fun release() {
        clearSession()
        bgExecutor.shutdownNow()
        cache.release()
    }

    internal fun isReleased(): Boolean = bgExecutor.isShutdown && cache.isReleased()

    internal fun hasRetainedHeadBuffer(): Boolean = activeSession?.hasHeadBuffer() == true

    internal fun retainedHeadBytes(): Int = activeSession?.retainedHeadBytes() ?: 0

    fun currentSummary(): String = activeSession?.summary() ?: "capsule=none"

    fun wrapFactory(upstreamFactory: HttpSources): DataSource.Factory {
        // On a cold app launch prepare() may build the player only after armSession().
        if (upstreamFactoryRef == null) activeSession?.preopenedRange?.let {
            it.start(upstreamFactory.ranges(it), bgExecutor)
        }
        upstreamFactoryRef = upstreamFactory
        return DataSource.Factory {
            MkvIgnitionDataSource(
                sources = upstreamFactory,
                sessionProvider = { activeSession },
                cache = cache,
                controller = this,
                clockMs = clockMs,
            )
        }
    }

    companion object {
        const val HEAD_WINDOW_BYTES: Long = 512L * 1024L
        const val CUES_WINDOW_BYTES: Long = 1024L * 1024L
        const val MAX_HEADER_CONTINUATIONS = 4
        private const val CUES_REQUEST_BYTES = 2 * 1024 * 1024
        const val DEFERRED_CUES_MAX_BYTES: Long = 4L * 1024L * 1024L
        const val CUES_TAIL_MAX_DISTANCE: Long = 4L * 1024L * 1024L
        const val MAX_DRAIN_BYTES: Long = 512L * 1024L
        const val MAX_DRAIN_MS: Long = 150L

        fun buildCapsuleKey(infoHash: String?, fileIdx: Int?, viewer: ViewerScope? = null): String? {
            val hash = infoHash?.trim()?.lowercase(Locale.US)?.takeIf { it.isNotEmpty() } ?: return null
            val file = "$hash:${fileIdx ?: -1}"
            // The cache holds actual container bytes. Guests must neither read nor write it.
            if (viewer == null) return file
            return viewer.cacheKey?.let { "$it:$file" }
        }

        fun inferContainerMimeType(url: String?, filename: String?): String? {
            val candidates = listOfNotNull(
                filename?.trim()?.takeIf { it.isNotEmpty() },
                url?.substringBefore('?')?.substringBefore('#')?.substringAfterLast('/'),
            )
            for (name in candidates) {
                val ext = name.substringAfterLast('.', "").lowercase(Locale.US)
                when (ext) {
                    "mkv", "mka", "mks" -> return MimeTypes.VIDEO_MATROSKA
                    "mp4", "m4v" -> return MimeTypes.VIDEO_MP4
                    "webm" -> return MimeTypes.VIDEO_WEBM
                }
            }
            return null
        }

        fun isLocalLanStreamUrl(url: String?): Boolean =
            url != null && url.contains("/api/v1/streams/lan/")

        internal fun parseContentRangeTotal(headers: Map<String, List<String>>): Long {
            val raw = headers.entries
                .firstOrNull { it.key.equals("Content-Range", ignoreCase = true) }
                ?.value
                ?.firstOrNull()
                ?: return C.LENGTH_UNSET.toLong()
            val slash = raw.lastIndexOf('/')
            if (slash < 0 || slash + 1 >= raw.length) return C.LENGTH_UNSET.toLong()
            val totalStr = raw.substring(slash + 1).trim()
            if (totalStr == "*") return C.LENGTH_UNSET.toLong()
            return totalStr.toLongOrNull() ?: C.LENGTH_UNSET.toLong()
        }
    }
}

internal data class MkvIgnitionCapsule(
    val key: String,
    val totalLength: Long,
    val headBytes: ByteArray,
    val cuesOffset: Long,
    val cuesBytes: ByteArray,
    val seekIndex: MkvSeekIndex? = null,
) {
    /** Returns `(bytes, offsetWithinBytes)` if [position] falls inside a cached window, else null. */
    fun sliceFor(position: Long): Pair<ByteArray, Int>? {
        if (position in 0L until headBytes.size.toLong()) {
            return headBytes to position.toInt()
        }
        if (cuesOffset > 0L && cuesBytes.isNotEmpty()) {
            val rel = position - cuesOffset
            if (rel in 0L until cuesBytes.size.toLong()) {
                return cuesBytes to rel.toInt()
            }
        }
        return null
    }
}

internal class MkvIgnitionCache(
    private val dir: File,
    private val maxDiskBytes: Long = 16L * 1024L * 1024L,
    private val maxMemEntries: Int = 4,
) {
    private val memLock = Any()
    private val memLru = object : LinkedHashMap<String, MkvIgnitionCapsule>(8, 0.75f, true) {
        override fun removeEldestEntry(eldest: MutableMap.MutableEntry<String, MkvIgnitionCapsule>?): Boolean =
            size > maxMemEntries
    }
    private val ioExecutor = Executors.newSingleThreadExecutor { r ->
        Thread(r, "velvet-mkv-capsule-io").apply { isDaemon = true; priority = Thread.MIN_PRIORITY }
    }

    fun peekMemory(key: String): MkvIgnitionCapsule? = synchronized(memLock) { memLru[key] }

    fun load(key: String): MkvIgnitionCapsule? {
        synchronized(memLock) {
            memLru[key]?.let { return it }
        }
        val file = fileFor(key)
        if (!file.isFile) return null
        val loaded = readCapsuleFile(file, key)
        if (loaded == null) {
            runCatching { file.delete() }
            return null
        }
        runCatching { file.setLastModified(System.currentTimeMillis()) }
        synchronized(memLock) { memLru[key] = loaded }
        return loaded
    }

    fun saveAsync(capsule: MkvIgnitionCapsule) {
        synchronized(memLock) { memLru[capsule.key] = capsule }
        if (ioExecutor.isShutdown) return
        runCatching {
            ioExecutor.execute {
                runCatching { saveBlocking(capsule) }
            }
        }
    }

    fun saveBlocking(capsule: MkvIgnitionCapsule) {
        synchronized(memLock) { memLru[capsule.key] = capsule }
        if (!dir.exists()) dir.mkdirs()
        val target = fileFor(capsule.key)
        val tmp = File(dir, "${target.name}.tmp")
        val payload = encodeCapsule(capsule)
        tmp.writeBytes(payload)
        if (!tmp.renameTo(target)) {
            target.writeBytes(payload)
            tmp.delete()
        }
        evictIfNeeded()
    }

    fun invalidate(key: String) {
        synchronized(memLock) { memLru.remove(key) }
        if (ioExecutor.isShutdown) return
        runCatching {
            ioExecutor.execute {
                runCatching { fileFor(key).delete() }
            }
        }
    }

    fun release() {
        ioExecutor.shutdown()
    }

    internal fun isReleased(): Boolean = ioExecutor.isShutdown

    private fun fileFor(key: String): File {
        val digest = MessageDigest.getInstance("SHA-256").digest(key.toByteArray(Charsets.UTF_8))
        val hex = digest.take(16).joinToString("") { "%02x".format(it) }
        return File(dir, "$hex.cap")
    }

    private fun evictIfNeeded() {
        val files = dir.listFiles { f -> f.isFile && f.name.endsWith(".cap") } ?: return
        var total = files.sumOf { it.length() }
        if (total <= maxDiskBytes) return
        val sorted = files.sortedBy { it.lastModified() }
        for (f in sorted) {
            if (total <= maxDiskBytes) break
            val len = f.length()
            if (f.delete()) total -= len
        }
    }

    companion object {
        private const val MAGIC_V1 = 0x564B4331 // "VKC1"
        private const val MAGIC_V2 = 0x564B4332 // "VKC2"
        private const val MAX_WINDOW_BYTES = 2 * 1024 * 1024

        internal fun encodeCapsule(c: MkvIgnitionCapsule): ByteArray {
            val idxBytes = c.seekIndex?.encode() ?: ByteArray(0)
            val body = ByteArrayOutputStream(36 + c.headBytes.size + c.cuesBytes.size + idxBytes.size)
            DataOutputStream(body).use { out ->
                out.writeInt(MAGIC_V2)
                out.writeLong(c.totalLength)
                out.writeInt(c.headBytes.size)
                out.write(c.headBytes)
                out.writeLong(c.cuesOffset)
                out.writeInt(c.cuesBytes.size)
                out.write(c.cuesBytes)
                out.writeInt(idxBytes.size)
                out.write(idxBytes)
            }
            val bytes = body.toByteArray()
            val crc = CRC32().apply { update(bytes) }.value.toInt()
            val out = ByteArray(bytes.size + 4)
            System.arraycopy(bytes, 0, out, 0, bytes.size)
            out[bytes.size] = (crc ushr 24).toByte()
            out[bytes.size + 1] = (crc ushr 16).toByte()
            out[bytes.size + 2] = (crc ushr 8).toByte()
            out[bytes.size + 3] = crc.toByte()
            return out
        }

        internal fun readCapsuleFile(file: File, key: String): MkvIgnitionCapsule? = runCatching {
            val raw = file.readBytes()
            if (raw.size < 28) return null
            val bodyLen = raw.size - 4
            val expectedCrc = ((raw[bodyLen].toInt() and 0xFF) shl 24) or
                ((raw[bodyLen + 1].toInt() and 0xFF) shl 16) or
                ((raw[bodyLen + 2].toInt() and 0xFF) shl 8) or
                (raw[bodyLen + 3].toInt() and 0xFF)
            val actualCrc = CRC32().apply { update(raw, 0, bodyLen) }.value.toInt()
            if (expectedCrc != actualCrc) return null

            DataInputStream(raw.inputStream(0, bodyLen)).use { inp ->
                val magic = inp.readInt()
                if (magic != MAGIC_V1 && magic != MAGIC_V2) return null
                val totalLen = inp.readLong()
                if (totalLen <= 0L) return null
                val headLen = inp.readInt()
                if (headLen <= 0 || headLen > MAX_WINDOW_BYTES) return null
                val head = ByteArray(headLen)
                inp.readFully(head)
                val cuesOff = inp.readLong()
                val cuesLen = inp.readInt()
                if (cuesLen < 0 || cuesLen > MAX_WINDOW_BYTES) return null
                val cues = ByteArray(cuesLen)
                if (cuesLen > 0) inp.readFully(cues)
                val seekIndex = if (magic == MAGIC_V2) {
                    val idxLen = inp.readInt()
                    if (idxLen < 0 || idxLen > MAX_WINDOW_BYTES) return null
                    if (idxLen > 0) {
                        val idxRaw = ByteArray(idxLen)
                        inp.readFully(idxRaw)
                        MkvSeekIndex.decode(idxRaw)
                    } else {
                        null
                    }
                } else {
                    null
                }
                MkvIgnitionCapsule(
                    key = key,
                    totalLength = totalLen,
                    headBytes = head,
                    cuesOffset = cuesOff,
                    cuesBytes = cues,
                    seekIndex = seekIndex,
                )
            }
        }.getOrNull()
    }
}

internal class MkvIgnitionDataSource(
    private val sources: MkvIgnitionController.HttpSources,
    private val sessionProvider: () -> MkvIgnitionController.ArmedSession?,
    private val cache: MkvIgnitionCache,
    private val controller: MkvIgnitionController? = null,
    private val clockMs: () -> Long = { SystemClock.elapsedRealtime() },
) : DataSource {

    private enum class Mode { NONE, PASSTHROUGH, PASSTHROUGH_HEAD_TEE, BOUNDED_UPSTREAM, CAPSULE_MEMORY }

    private var mode: Mode = Mode.NONE
    private var openSpec: DataSpec? = null
    private var currentSession: MkvIgnitionController.ArmedSession? = null
    private var currentPos: Long = 0L
    private var virtualTotalLength: Long = C.LENGTH_UNSET.toLong()

    // Active upstream (normally `upstream`, or a pre-opened speculative HttpDataSource on capsule hit)
    private val upstream = sources.playback.createDataSource()
    private var activeUpstream: HttpDataSource = upstream

    // BOUNDED_UPSTREAM / PASSTHROUGH_HEAD_TEE state
    private var boundedStartPos: Long = 0L
    private var boundedIsHead: Boolean = false
    private var headerContinuations = 0
    private var boundedRemaining: Long = 0L
    private var teeOut: ByteArrayOutputStream? = null
    private var upstreamOpened: Boolean = false

    // CAPSULE_MEMORY state
    private var memSlice: ByteArray? = null
    private var memOffset: Int = 0
    private var memUri: Uri? = null
    private var memHeaders: Map<String, List<String>> = emptyMap()

    override fun addTransferListener(transferListener: TransferListener) {
        upstream.addTransferListener(transferListener)
    }

    @Throws(IOException::class)
    override fun open(dataSpec: DataSpec): Long {
        mode = Mode.NONE
        openSpec = dataSpec
        headerContinuations = 0
        currentPos = dataSpec.position
        virtualTotalLength = C.LENGTH_UNSET.toLong()
        activeUpstream = upstream
        upstreamOpened = false
        teeOut = null
        memSlice = null
        memHeaders = emptyMap()

        val session = sessionProvider()?.takeIf { it.isMkv && it.url == dataSpec.uri.toString() }
        currentSession = session

        // Non-MKV, sidecar subtitles, or explicit bounded requests pass straight through.
        if (session == null || dataSpec.length != C.LENGTH_UNSET.toLong()) {
            return openPassthrough(dataSpec, session)
        }

        // 1. Check Disk Ignition Capsule first (0 WAN RTTs for head + Cues on resume/rewatch!).
        val capsule = session.cachedCapsule?.takeIf { !session.capsuleInvalidated }
        if (capsule != null) {
            val hit = capsule.sliceFor(dataSpec.position)
            if (hit != null) {
                mode = Mode.CAPSULE_MEMORY
                memSlice = hit.first
                memOffset = hit.second
                memUri = dataSpec.uri
                virtualTotalLength = capsule.totalLength
                val endByte = (capsule.totalLength - 1L).coerceAtLeast(dataSpec.position)
                memHeaders = mapOf(
                    "Content-Range" to listOf("bytes ${dataSpec.position}-$endByte/${capsule.totalLength}"),
                    "Content-Type" to listOf(MimeTypes.VIDEO_MATROSKA),
                )
                session.capsuleHits.incrementAndGet()
                return (capsule.totalLength - dataSpec.position).coerceAtLeast(0L)
            }
        }

        // 2. Zero-EOF-Seek Fast-Start: ONE single uninterrupted HTTP GET from
        //    byte 0 straight through Cluster 1 (no 512 KiB cap, no close/drain, no EOF seek!),
        //    teeing the first 512 KiB in memory for post-first-frame Cues hydration + VKC2 save.
        val isHeadProbe = dataSpec.position == 0L
        val resume = session.brainResume
        if (isHeadProbe && session.fastStartEnabled && capsule == null && resume == null) {
            session.hasStreamedCluster = true
            val ret = openPassthrough(dataSpec, session)
            val total = session.knownTotalLength.takeIf { it > 0L } ?: ret
            if (total > 0L) {
                session.knownTotalLength = total
                virtualTotalLength = total
            }
            val needsHeadTee = !session.isHeadBufferReleased() &&
                (!session.cuesHydrationStarted.get() || (session.capsuleKey != null && !session.capsuleSaved))
            if (needsHeadTee) {
                mode = Mode.PASSTHROUGH_HEAD_TEE
                boundedIsHead = true
                boundedStartPos = 0L
                boundedRemaining = MkvIgnitionController.HEAD_WINDOW_BYTES
                val out = ByteArrayOutputStream(64 * 1024)
                teeOut = out
                session.setPendingHead(out)
            }
            return ret
        }

        // A bounded header probe leaves the Brain's main LAN read-ahead at the target.
        // On a stale hint, fall back before Media3 selects its extractor after open().
        if (isHeadProbe && resume != null && session.deferredSeekMap == null && !session.preopenAdopted.get() &&
            session.preopenedRange?.awaitReady() != true
        ) {
            session.cancelPreopen()
            session.fastStartEnabled = false
        }
        if (resume != null && session.fastStartEnabled && dataSpec.position == resume.clusterOffset) {
            session.hasStreamedCluster = true
            return openPassthrough(dataSpec, session)
        }

        // 3. Bounded-Range Keep-Alive during MKV prepare.
        val knownTotal = session.knownTotalLength
        val isEofCuesProbe = !isHeadProbe &&
            !session.hasStreamedCluster &&
            !session.hasCompletedCuesProbe &&
            knownTotal > MkvIgnitionController.HEAD_WINDOW_BYTES &&
            dataSpec.position > MkvIgnitionController.HEAD_WINDOW_BYTES &&
            dataSpec.position < knownTotal &&
            dataSpec.position >= (knownTotal * 3L) / 4L &&
            (knownTotal - dataSpec.position) <= MkvIgnitionController.CUES_TAIL_MAX_DISTANCE

        if (session.rangeSupported && (isHeadProbe || isEofCuesProbe)) {
            val capLen = if (isHeadProbe) {
                MkvIgnitionController.HEAD_WINDOW_BYTES
            } else {
                minOf(MkvIgnitionController.CUES_WINDOW_BYTES, knownTotal - dataSpec.position)
            }
            val boundedSpec = dataSpec.buildUpon().setLength(capLen).build()
            val ret = upstream.open(boundedSpec)
            upstreamOpened = true
            val headers = upstream.responseHeaders
            val total = MkvIgnitionController.parseContentRangeTotal(headers)
            val is206 = upstream.responseCode == 206 && total > 0L
            if (isHeadProbe && resume != null && (!is206 || total != resume.totalLength)) {
                session.cancelPreopen()
                session.fastStartEnabled = false
            }

            if (is206 && (dataSpec.position + capLen < total || isEofCuesProbe)) {
                validateCapsuleLength(session, total)
                session.knownTotalLength = total
                session.boundedReuses.incrementAndGet()
                mode = Mode.BOUNDED_UPSTREAM
                virtualTotalLength = total
                boundedStartPos = dataSpec.position
                boundedIsHead = isHeadProbe
                boundedRemaining = if (ret > 0L) ret else capLen
                if ((session.capsuleKey != null || resume != null) && !session.capsuleInvalidated && !session.isHeadBufferReleased()) {
                    val out = ByteArrayOutputStream(boundedRemaining.coerceAtMost(MkvIgnitionController.CUES_WINDOW_BYTES).toInt())
                    teeOut = out
                    if (isHeadProbe) session.setPendingHead(out)
                }
                return (total - dataSpec.position).coerceAtLeast(0L)
            } else if (upstream.responseCode != 206) {
                session.rangeSupported = false
                closeUpstreamQuietly()
                return openPassthrough(dataSpec, session)
            } else {
                mode = Mode.PASSTHROUGH
                if (total > 0L) {
                    session.knownTotalLength = total
                    virtualTotalLength = total
                }
                return ret
            }
        }

        // 4. Cluster streaming open: adopt speculative pre-open if matching, else open passthrough.
        session.hasStreamedCluster = true
        return openPassthrough(dataSpec, session)
    }

    @Throws(IOException::class)
    private fun openPassthrough(dataSpec: DataSpec, session: MkvIgnitionController.ArmedSession?): Long {
        mode = Mode.PASSTHROUGH
        val claimed = session?.preopenedRange?.claim(dataSpec.uri.toString(), dataSpec.position)
        val ret = if (claimed != null) {
            activeUpstream = claimed.first
            // This transfer began before Media3 attached listeners. Keep its entire lifecycle private.
            session.preopenAdopted.set(true)
            session.preopenedRange = null
            upstreamOpened = true
            claimed.second
        } else {
            if (session != null && dataSpec.position > 0L) {
                // Request went to a different offset than our speculative pre-open: release it immediately.
                session.cancelPreopen()
            }
            activeUpstream = upstream
            val r = upstream.open(dataSpec)
            upstreamOpened = true
            r
        }
        if (session != null) {
            val total = MkvIgnitionController.parseContentRangeTotal(activeUpstream.responseHeaders)
            if (total > 0L) {
                validateCapsuleLength(session, total)
                session.knownTotalLength = total
            }
        }
        return ret
    }

    private fun validateCapsuleLength(session: MkvIgnitionController.ArmedSession, total: Long) {
        val capsule = session.cachedCapsule ?: return
        if (total == capsule.totalLength) return
        synchronized(session) {
            session.fastStartEnabled = false
            session.capsuleInvalidated = true
            session.cachedCapsule = null
            session.deferredSeekMap?.invalidate()
            session.deferredSeekMap = null
        }
        session.cancelPreopen()
        cache.invalidate(capsule.key)
        closeUpstreamQuietly()
        throw IOException("MKV capsule size mismatch: cached=${capsule.totalLength} upstream=$total")
    }

    @Throws(IOException::class)
    override fun read(buffer: ByteArray, offset: Int, length: Int): Int {
        if (length == 0) return 0
        return when (mode) {
            Mode.NONE -> C.RESULT_END_OF_INPUT
            Mode.PASSTHROUGH -> {
                val n = activeUpstream.read(buffer, offset, length)
                if (n > 0) currentPos += n
                n
            }
            Mode.PASSTHROUGH_HEAD_TEE -> readPassthroughHeadTee(buffer, offset, length)
            Mode.BOUNDED_UPSTREAM -> readBounded(buffer, offset, length)
            Mode.CAPSULE_MEMORY -> readFromCapsule(buffer, offset, length)
        }
    }

    @Throws(IOException::class)
    private fun readPassthroughHeadTee(buffer: ByteArray, offset: Int, length: Int): Int {
        val n = activeUpstream.read(buffer, offset, length)
        if (n > 0) {
            currentPos += n
            val out = teeOut
            if (out != null && boundedRemaining > 0L) {
                if (currentSession?.isHeadBufferReleased() == true) {
                    teeOut = null
                    mode = Mode.PASSTHROUGH
                    return n
                }
                val toCopy = minOf(n.toLong(), boundedRemaining).toInt()
                out.write(buffer, offset, toCopy)
                boundedRemaining -= toCopy
                if (boundedRemaining <= 0L) {
                    val bytes = out.toByteArray()
                    teeOut = null
                    mode = Mode.PASSTHROUGH
                    currentSession?.let { sess ->
                        sess.recordHead(bytes)
                        controller?.maybeStartDeferredCuesHydration(sess)
                    }
                }
            }
        } else if (n == C.RESULT_END_OF_INPUT) {
            val out = teeOut
            teeOut = null
            if (out != null) {
                if (out.size() > 0) {
                    val bytes = out.toByteArray()
                    currentSession?.let { sess ->
                        sess.recordHead(bytes)
                        controller?.maybeStartDeferredCuesHydration(sess)
                    }
                } else {
                    currentSession?.clearPendingHead(out)
                }
            }
            mode = Mode.PASSTHROUGH
        }
        return n
    }

    @Throws(IOException::class)
    private fun readBounded(buffer: ByteArray, offset: Int, length: Int): Int {
        val n = activeUpstream.read(buffer, offset, length)
        if (n > 0) {
            teeOut?.write(buffer, offset, n)
            currentPos += n
            boundedRemaining = (boundedRemaining - n).coerceAtLeast(0L)
            return n
        }
        commitTeedWindow()
        closeUpstreamQuietly()
        val total = virtualTotalLength
        if (total > 0L && currentPos >= total) {
            return C.RESULT_END_OF_INPUT
        }
        val spec = openSpec ?: return C.RESULT_END_OF_INPUT
        val session = currentSession
        if (boundedIsHead) {
            val next = continueHeader(spec, buffer, offset, length)
            if (next != C.RESULT_NOTHING_READ) return next
        }
        session?.hasStreamedCluster = true
        val contSpec = spec.buildUpon()
            .setPosition(currentPos)
            .setLength(C.LENGTH_UNSET.toLong())
            .build()
        openPassthrough(contSpec, currentSession)
        val next = activeUpstream.read(buffer, offset, length)
        if (next > 0) currentPos += next
        return next
    }

    /**
     * Reads on past the header window in bounded steps, so the pre-opened resume Cluster stays open while
     * the extractor looks for each `A_DTS` track's first sample. Returns [C.RESULT_NOTHING_READ] if there
     * is no such Cluster ahead. That is also the answer once very large attachments hit the cap on extra
     * round trips: a single streaming GET is then cheaper.
     */
    @Throws(IOException::class)
    private fun continueHeader(spec: DataSpec, buffer: ByteArray, offset: Int, length: Int): Int {
        val session = currentSession ?: return C.RESULT_NOTHING_READ
        val preopened = session.preopenedRange ?: return C.RESULT_NOTHING_READ
        val target = preopened.position
        // Don't wait for the pre-open here. Media3 interrupts this thread to end the header load, and an
        // interrupted wait would cancel the very range the next open is about to claim.
        if (currentPos >= target || headerContinuations >= MkvIgnitionController.MAX_HEADER_CONTINUATIONS ||
            !preopened.isClaimable()
        ) {
            return C.RESULT_NOTHING_READ
        }
        headerContinuations++
        val window = minOf(MkvIgnitionController.HEAD_WINDOW_BYTES, target - currentPos)
        activeUpstream = sources.ranges().createDataSource()
        upstreamOpened = true
        activeUpstream.open(spec.buildUpon().setPosition(currentPos).setLength(window).build())
        val total = MkvIgnitionController.parseContentRangeTotal(activeUpstream.responseHeaders)
        if (total > 0L) validateCapsuleLength(session, total)
        activeUpstream.requireRange(currentPos, window, virtualTotalLength)
        mode = Mode.BOUNDED_UPSTREAM
        boundedIsHead = true
        boundedRemaining = window
        val next = activeUpstream.read(buffer, offset, length)
        if (next <= 0) throw IOException("Empty MKV header continuation")
        currentPos += next
        boundedRemaining -= next
        return next
    }

    @Throws(IOException::class)
    private fun readFromCapsule(buffer: ByteArray, offset: Int, length: Int): Int {
        val slice = memSlice ?: return C.RESULT_END_OF_INPUT
        val avail = slice.size - memOffset
        if (avail > 0) {
            val toCopy = minOf(length, avail)
            System.arraycopy(slice, memOffset, buffer, offset, toCopy)
            memOffset += toCopy
            currentPos += toCopy
            return toCopy
        }
        val total = virtualTotalLength
        if (total > 0L && currentPos >= total) {
            return C.RESULT_END_OF_INPUT
        }
        val spec = openSpec ?: return C.RESULT_END_OF_INPUT
        memSlice = null
        val continued = continueHeader(spec, buffer, offset, length)
        if (continued != C.RESULT_NOTHING_READ) return continued
        val contSpec = spec.buildUpon()
            .setPosition(currentPos)
            .setLength(C.LENGTH_UNSET.toLong())
            .build()
        openPassthrough(contSpec, currentSession)
        val next = activeUpstream.read(buffer, offset, length)
        if (next > 0) currentPos += next
        return next
    }

    override fun getUri(): Uri? = when (mode) {
        Mode.CAPSULE_MEMORY -> memUri
        else -> activeUpstream.uri ?: openSpec?.uri
    }

    override fun getResponseHeaders(): Map<String, List<String>> {
        val base = when (mode) {
            Mode.CAPSULE_MEMORY -> memHeaders
            else -> activeUpstream.responseHeaders
        }
        val session = currentSession ?: return base
        if (!session.isMkv || base.isEmpty()) return base
        val ctEntry = base.entries.firstOrNull { it.key.equals("Content-Type", ignoreCase = true) }
        val ctVal = ctEntry?.value?.firstOrNull()?.lowercase(Locale.US)
        if (ctVal == null || ctVal.startsWith("application/octet-stream") || ctVal.startsWith("binary/octet-stream")) {
            val enriched = LinkedHashMap(base)
            if (ctEntry != null) enriched.remove(ctEntry.key)
            enriched["Content-Type"] = listOf(MimeTypes.VIDEO_MATROSKA)
            return enriched
        }
        return base
    }

    @Throws(IOException::class)
    override fun close() {
        try {
            if (mode == Mode.BOUNDED_UPSTREAM && upstreamOpened) {
                // No tail-drain on LAN brain streams or addon relays (see ArmedSession.drainsBoundedRemainder),
                // nor when continuing a header, since the resume Cluster is already open.
                if (currentSession?.drainsBoundedRemainder != false && headerContinuations == 0) {
                    drainBoundedRemainder()
                }
                commitTeedWindow()
                if (!boundedIsHead) {
                    currentSession?.hasCompletedCuesProbe = true
                }
            } else if (mode == Mode.PASSTHROUGH_HEAD_TEE) {
                val out = teeOut
                if (out != null && out.size() > 0) {
                    currentSession?.let { sess ->
                        sess.recordHead(out.toByteArray())
                        controller?.maybeStartDeferredCuesHydration(sess)
                    }
                }
            }
        } finally {
            val out = teeOut
            teeOut = null
            if (out != null) currentSession?.clearPendingHead(out)
            closeUpstreamQuietly()
            mode = Mode.NONE
            openSpec = null
            memSlice = null
        }
    }

    private fun drainBoundedRemainder() {
        val rem = boundedRemaining
        if (rem <= 0L || rem > MkvIgnitionController.MAX_DRAIN_BYTES) return
        val session = currentSession
        val deadline = clockMs() + MkvIgnitionController.MAX_DRAIN_MS
        val scratch = ByteArray(16 * 1024)
        var left = rem
        while (left > 0L && clockMs() < deadline) {
            val toRead = minOf(scratch.size.toLong(), left).toInt()
            val n = runCatching { activeUpstream.read(scratch, 0, toRead) }.getOrDefault(-1)
            if (n <= 0) {
                boundedRemaining = 0L
                break
            }
            teeOut?.write(scratch, 0, n)
            session?.drainedBytes?.addAndGet(n.toLong())
            left -= n
            boundedRemaining = left
        }
    }

    private fun commitTeedWindow() {
        val session = currentSession ?: return
        val out = teeOut ?: return
        teeOut = null
        val bytes = out.toByteArray()
        if (bytes.isEmpty()) {
            session.clearPendingHead(out)
            return
        }
        if (boundedIsHead) {
            session.recordHead(bytes)
            if (session.brainResume != null) controller?.maybeStartDeferredCuesHydration(session)
        } else {
            session.recordCues(boundedStartPos, bytes)
        }
        if (session.hasBothHeadAndCues() && !session.capsuleSaved) {
            session.buildSaveableCapsule()?.let { cap ->
                session.capsuleSaved = true
                cache.saveAsync(cap)
                session.releaseHeadBuffers()
            }
        }
    }

    private fun closeUpstreamQuietly() {
        if (upstreamOpened) {
            upstreamOpened = false
            runCatching { activeUpstream.close() }
        }
        activeUpstream = upstream
    }
}
