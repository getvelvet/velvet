package dev.bread.velvet

import android.annotation.TargetApi
import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import java.net.InetAddress
import java.util.concurrent.Executor

// The Android half of BrainDiscovery: plain SDK NsdManager and WifiManager, no Play Services.

/**
 * Browses and resolves with [NsdManager]. NsdManager calls back on its own thread (or, on
 * 14+, on the executor it is handed); everything is re-posted to [main] before it reaches
 * [BrainDiscovery], which is single-threaded.
 *
 * Resolution is version-split. API 34+ uses `registerServiceInfoCallback`, the supported
 * replacement for the deprecated `resolveService`, which also returns every address of a
 * multi-homed brain. API 28–33 (Fire OS 7 and 8 included) uses `resolveService`, which is the
 * only resolver they have; it returns one address and allows one resolve at a time.
 */
class NsdBrainPlatform(
    context: Context,
    private val main: Handler = Handler(Looper.getMainLooper()),
) : BrainDiscovery.Platform {
    private val nsd: NsdManager? = try {
        context.applicationContext.getSystemService(Context.NSD_SERVICE) as? NsdManager
    } catch (e: RuntimeException) {
        Log.w(TAG, "NsdManager unavailable: ${e.message}")
        null
    }
    private val mainExecutor = Executor { main.post(it) }

    /** Each browse gets a new listener: NsdManager refuses to reuse a registered one. */
    private var browseListener: NsdManager.DiscoveryListener? = null

    /** The resolve in flight, so it can be cancelled or its late answer dropped. */
    private var activeResolve: ActiveResolve? = null

    private interface ActiveResolve {
        fun cancel()
    }

    override fun startBrowse(serviceType: String, sink: BrainDiscovery.BrowseSink) {
        val manager = nsd ?: throw IllegalStateException("NsdManager unavailable")
        stopBrowse()
        val listener = object : NsdManager.DiscoveryListener {
            private fun post(block: () -> Unit) {
                main.post { if (browseListener === this) block() }
            }

            override fun onDiscoveryStarted(serviceType: String) = Unit

            override fun onDiscoveryStopped(serviceType: String) = Unit

            override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) = post {
                browseListener = null // never registered, so it must not be unregistered
                sink.onBrowseFailed("start failed ($errorCode)")
            }

            override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) = Unit

            override fun onServiceFound(info: NsdServiceInfo) {
                val found = info.toFound()
                post { sink.onFound(found) }
            }

            override fun onServiceLost(info: NsdServiceInfo) {
                val lost = info.toFound()
                post { sink.onLost(lost) }
            }
        }
        browseListener = listener
        try {
            manager.discoverServices(serviceType, NsdManager.PROTOCOL_DNS_SD, listener)
        } catch (e: RuntimeException) {
            browseListener = null
            throw e
        }
    }

    override fun stopBrowse() {
        val listener = browseListener ?: return
        browseListener = null
        try {
            nsd?.stopServiceDiscovery(listener)
        } catch (_: RuntimeException) {
            // IllegalArgumentException when the system already dropped it: nothing to stop.
        }
    }

    override fun resolve(service: BrainDiscovery.FoundService, sink: BrainDiscovery.ResolveSink) {
        val manager = nsd ?: throw IllegalStateException("NsdManager unavailable")
        cancelResolve()
        val info = service.handle as? NsdServiceInfo ?: NsdServiceInfo().apply {
            serviceName = service.name
            serviceType = service.type
        }
        activeResolve = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            Api34Resolve(manager, info, sink)
        } else {
            LegacyResolve(manager, info, sink)
        }
    }

    override fun cancelResolve() {
        val resolve = activeResolve ?: return
        activeResolve = null
        resolve.cancel()
    }

    override fun release() {
        cancelResolve()
        stopBrowse()
    }

    /** API 28–33. There is no way to cancel it, so a cancelled one just goes unheard. */
    private inner class LegacyResolve(
        manager: NsdManager,
        info: NsdServiceInfo,
        private val sink: BrainDiscovery.ResolveSink,
    ) : ActiveResolve {
        private val listener = object : NsdManager.ResolveListener {
            override fun onResolveFailed(info: NsdServiceInfo, errorCode: Int) {
                val busy = errorCode == NsdManager.FAILURE_ALREADY_ACTIVE ||
                    errorCode == NsdManager.FAILURE_INTERNAL_ERROR ||
                    errorCode == NsdManager.FAILURE_MAX_LIMIT
                post { sink.onResolveFailed("resolve failed ($errorCode)", retryable = busy) }
            }

            override fun onServiceResolved(info: NsdServiceInfo) {
                @Suppress("DEPRECATION") // getHost() is the only address before API 34
                val answer = info.toResolved(listOfNotNull(info.host))
                post { sink.onResolved(answer) }
            }
        }

        init {
            @Suppress("DEPRECATION") // the supported resolver on API < 34
            manager.resolveService(info, listener)
        }

        private fun post(block: () -> Unit) {
            main.post { if (activeResolve === this) block() }
        }

        override fun cancel() = Unit
    }

    /** API 34+: keeps listening until it has an address, then unregisters itself. */
    @TargetApi(Build.VERSION_CODES.UPSIDE_DOWN_CAKE)
    private inner class Api34Resolve(
        private val manager: NsdManager,
        info: NsdServiceInfo,
        private val sink: BrainDiscovery.ResolveSink,
    ) : ActiveResolve {
        private var registered = false
        private var done = false

        private val callback = object : NsdManager.ServiceInfoCallback {
            // Delivered on mainExecutor, so already on the main thread.
            override fun onServiceInfoCallbackRegistrationFailed(errorCode: Int) {
                registered = false
                val retryable = errorCode != NsdManager.FAILURE_BAD_PARAMETERS
                finish { sink.onResolveFailed("registration failed ($errorCode)", retryable) }
            }

            override fun onServiceUpdated(info: NsdServiceInfo) {
                val addresses = info.hostAddresses
                if (addresses.isEmpty()) return // the A/AAAA answer is still on its way
                val answer = info.toResolved(addresses)
                finish { sink.onResolved(answer) }
            }

            override fun onServiceLost() = finish { sink.onResolveFailed("lost", retryable = false) }

            override fun onServiceInfoCallbackUnregistered() = Unit
        }

        init {
            manager.registerServiceInfoCallback(info, mainExecutor, callback)
            registered = true
        }

        private fun finish(block: () -> Unit) {
            if (done || activeResolve !== this) return
            done = true
            activeResolve = null
            unregister()
            block()
        }

        private fun unregister() {
            if (!registered) return
            registered = false
            try {
                manager.unregisterServiceInfoCallback(callback)
            } catch (_: RuntimeException) {
                // Already unregistered by the system (registration failed or service lost).
            }
        }

        override fun cancel() {
            done = true
            unregister()
        }
    }

    private companion object {
        const val TAG = "VelvetDiscovery"

        fun NsdServiceInfo.toFound() = BrainDiscovery.FoundService(
            name = serviceName.orEmpty(),
            type = serviceType.orEmpty(),
            handle = this,
        )

        fun NsdServiceInfo.toResolved(addresses: List<InetAddress>) = BrainDiscovery.ResolvedService(
            name = serviceName.orEmpty(),
            addresses = addresses,
            port = port,
            txt = attributes.orEmpty(),
        )
    }
}

/**
 * Lets mDNS replies through the Wi-Fi multicast filter, which many TV chipsets drop to save
 * power. Reference-counted, so it can only ever undo its own acquire; on Ethernet-only boxes
 * there is no [WifiManager] and it quietly does nothing.
 */
class WifiMulticastLock(context: Context) : BrainDiscovery.MulticastLockHandle {
    private val lock: WifiManager.MulticastLock? = try {
        (context.applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager)
            ?.createMulticastLock(LOCK_TAG)
            ?.apply { setReferenceCounted(true) }
    } catch (_: RuntimeException) {
        null
    }
    private var held = false

    val isHeld: Boolean get() = held

    override fun acquire(): Boolean {
        val l = lock ?: return false
        if (held) return true
        return try {
            l.acquire()
            held = true
            true
        } catch (e: RuntimeException) { // SecurityException without CHANGE_WIFI_MULTICAST_STATE
            Log.w(LOCK_TAG, "Multicast lock refused: ${e.message}")
            false
        }
    }

    override fun release() {
        val l = lock ?: return
        if (!held) return
        held = false
        try {
            if (l.isHeld) l.release()
        } catch (_: RuntimeException) {
            // An under-locked release: nothing of ours is held any more.
        }
    }

    private companion object {
        const val LOCK_TAG = "velvet:brain-discovery"
    }
}

/** [BrainDiscovery.Scheduler] on a [Handler]. */
class HandlerScheduler(private val handler: Handler) : BrainDiscovery.Scheduler {
    override fun postDelayed(task: Runnable, delayMs: Long) {
        handler.postDelayed(task, delayMs)
    }

    override fun cancel(task: Runnable) = handler.removeCallbacks(task)
}

/** The production wiring: NsdManager, the Wi-Fi multicast lock and the main thread. */
fun BrainDiscovery.Companion.forAndroid(context: Context, listener: BrainDiscovery.Listener): BrainDiscovery {
    val main = Handler(Looper.getMainLooper())
    return BrainDiscovery(NsdBrainPlatform(context, main), WifiMulticastLock(context), HandlerScheduler(main), listener)
}
