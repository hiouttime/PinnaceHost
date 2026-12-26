package app.pinnace.host

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.os.IBinder
import android.os.PowerManager
import android.os.SystemClock
import android.provider.Settings
import kotlinx.coroutines.Job
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.callbackFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.filter
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.merge
import kotlinx.coroutines.flow.onStart
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

/** What the user may turn on to keep the host running. All of it is off at first: it costs battery or acts by itself. */
enum class KeepAliveOption(val title: Int, val text: Int) {
    START(R.string.keep_start, R.string.keep_start_text),
    RESTART(R.string.keep_restart, R.string.keep_restart_text),
    AWAKE(R.string.keep_awake, R.string.keep_awake_text),
}

/**
 * Keeps the host running with nobody at the device, as far as the user turned that on: starts it with the device, starts
 * it again when it stops, and holds the device awake while it runs. The host was started from adbd, or from Shizuku's
 * server, which was; init ends all of them with adbd, and the shell user can't leave adbd's cgroup, so only the app is
 * left to bring the host back.
 */
class KeepAlive : Service() {
    /** What a start with nobody there goes by: Shizuku, once it lets the app in, and the Wi-Fi wireless debugging is on. */
    private data class Ways(val shizuku: IBinder?, val wifi: Network?)

    private val scope = MainScope()
    private val ways: StateFlow<Ways> by lazy {
        combine(Shizuku.server, wifi()) { server, wifi -> Ways(server.binder.takeIf { server.usable && server.granted }, wifi) }
            .stateIn(scope, SharingStarted.Eagerly, Ways(null, null))
    }
    private val lock by lazy {
        getSystemService(PowerManager::class.java).newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "pinnace:host").apply { setReferenceCounted(false) }
    }
    private var following: Job? = null
    /** Where wireless debugging was last turned on: once for each time on a network, as the system may ask the user. */
    private var turnedOnAt: Network? = null

    override fun onCreate() {
        getSystemService(NotificationManager::class.java).createNotificationChannel(
            NotificationChannel(CHANNEL, getString(R.string.keep_running), NotificationManager.IMPORTANCE_LOW)
        )
        // Follows the host throughout, not only where follow() waits for it.
        scope.launch { host.status.collect {} }
    }

    /** Each start follows the host anew, by the switches as they are now. */
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // The system starts the service again after ending the app's process, but may keep it from the foreground then,
        // unless the app is exempt from battery optimization.
        if (runCatching { show(R.string.keep_checking) }.isFailure) {
            stopSelf()
            return START_NOT_STICKY
        }
        following?.cancel()
        following = scope.launch { follow() }
        return START_STICKY
    }

    override fun onDestroy() {
        scope.cancel()
        lock.release()
    }

    override fun onBind(intent: Intent?) = null

    private suspend fun follow() {
        if (outdated) {
            val replaced = start(waysNow())
            outdated = false
            if (!replaced) {
                getSystemService(NotificationManager::class.java)
                    .notify(OUTDATED_NOTIFICATION, notification(R.string.keep_outdated, R.string.keep_outdated_text).setAutoCancel(true).build())
            }
        }
        var wait = FIRST_WAIT_MS
        while (true) {
            if (host.status.first { it != HostStatus.Checking } is HostStatus.Running) {
                want(this, true)
                if (!on(this, KeepAliveOption.RESTART) && !on(this, KeepAliveOption.AWAKE)) return stopSelf()
                show(R.string.keep_up)
                if (on(this, KeepAliveOption.AWAKE)) lock.acquire() else lock.release()
                val since = SystemClock.elapsedRealtime()
                host.status.first { it == HostStatus.Stopped }
                if (!on(this, KeepAliveOption.RESTART) || !wanted(this)) return stopSelf()
                lock.acquire(TRY_MS)
                wait = if (SystemClock.elapsedRealtime() - since > STEADY_MS) FIRST_WAIT_MS else longer(wait)
                // It may be on its way back already, replaced by a start from elsewhere.
                if (withTimeoutOrNull(wait) { host.status.first { it is HostStatus.Running } } != null) continue
            }
            if (!wanted(this)) return stopSelf()
            lock.acquire(TRY_MS)
            val tried = waysNow()
            if (start(tried)) continue
            show(R.string.status_stopped, R.string.keep_waiting_text)
            lock.release()
            val newWays = ways.filter { (it.shizuku != null && it.shizuku != tried.shizuku) || (it.wifi != null && it.wifi != tried.wifi) }
            withTimeoutOrNull(wait) { merge(newWays, host.status.filter { it is HostStatus.Running }).first() }
            wait = longer(wait)
        }
    }

    /** Shizuku's server hands itself over a moment after the app's process started. */
    private suspend fun waysNow() = withTimeoutOrNull(SHIZUKU_WAIT_MS) { ways.first { it.shizuku != null } } ?: ways.value

    /** Starts the host, replacing one that runs, and tells whether it came up. */
    private suspend fun start(ways: Ways): Boolean {
        show(R.string.starting)
        if (ways.shizuku != null && Shizuku.start(host)) return true
        if (!WirelessDebugging.paired(this)) return false
        if (ways.wifi != null && ways.wifi != turnedOnAt) {
            turnedOnAt = ways.wifi
            WirelessDebugging.turnOn(this)
        }
        return WirelessDebugging.startHost(this)?.status == 0
    }

    private fun wifi() = callbackFlow {
        val connectivity = getSystemService(ConnectivityManager::class.java)
        val callback = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                trySend(network)
            }

            override fun onLost(network: Network) {
                trySend(null)
            }
        }
        connectivity.registerNetworkCallback(NetworkRequest.Builder().addTransportType(NetworkCapabilities.TRANSPORT_WIFI).build(), callback)
        awaitClose { connectivity.unregisterNetworkCallback(callback) }
    }.onStart { emit(null) }

    private fun show(title: Int, text: Int? = null) =
        startForeground(NOTIFICATION, notification(title, text).build(), ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)

    private fun notification(title: Int, text: Int?): Notification.Builder {
        val notification = Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.notification)
            .setContentTitle(getString(title))
            .setContentIntent(PendingIntent.getActivity(this, 0, Intent(this, Home::class.java), PendingIntent.FLAG_IMMUTABLE))
        if (text == null) return notification
        return notification.setContentText(getString(text)).setStyle(Notification.BigTextStyle().bigText(getString(text)))
    }

    companion object {
        private const val CHANNEL = "keep-running"
        private const val NOTIFICATION = 3
        private const val OUTDATED_NOTIFICATION = 4
        private const val WANTED = "wanted"
        private const val SHIZUKU_WAIT_MS = 3_000L
        /** How long the device is held awake for one start. */
        private const val TRY_MS = 60_000L
        /** The wait before a start, twice as long each time in a row, up to the last. */
        private const val FIRST_WAIT_MS = 5_000L
        private const val LAST_WAIT_MS = 600_000L
        /** A host that ran this long did not fail at its start. */
        private const val STEADY_MS = 60_000L

        private fun longer(wait: Long) = minOf(wait * 2, LAST_WAIT_MS)

        fun on(context: Context, option: KeepAliveOption) = preferences(context).getBoolean(option.name, false)

        fun turn(context: Context, option: KeepAliveOption, on: Boolean) {
            preferences(context).edit().putBoolean(option.name, on).apply()
            update(context)
        }

        /** Goes by the switches and the host as they are now: for when the host came up, or a switch or the pairing changed. */
        fun update(context: Context) {
            if (context.host.status.value is HostStatus.Running) {
                want(context, true)
                val startsIt = on(context, KeepAliveOption.START) || on(context, KeepAliveOption.RESTART)
                if (startsIt && WirelessDebugging.paired(context) && !WirelessDebugging.mayTurnOn(context)) context.host.allowWirelessDebugging()
            }
            // The service is replacing the host, as the user opens the updated app. It goes by the switches after that.
            if (outdated) return
            val service = Intent(context, KeepAlive::class.java)
            val follows = on(context, KeepAliveOption.RESTART) || on(context, KeepAliveOption.AWAKE)
            if (!follows || !wanted(context)) {
                context.stopService(service)
                return
            }
            context.startForegroundService(service)
        }

        /** Stops the host as the user asked, so it is not started again. */
        fun stop(context: Context) {
            want(context, false)
            context.host.stop()
        }

        /** The device started, or this app was updated. */
        fun begin(context: Context, action: String?) {
            val booted = action == Intent.ACTION_LOCKED_BOOT_COMPLETED
            if (booted && on(context, KeepAliveOption.START)) want(context, true)
            if (!wanted(context)) return
            outdated = !booted
            context.startForegroundService(Intent(context, KeepAlive::class.java))
        }

        /** Whether the host is to run: it did since the device started, and the user has not stopped it. */
        private fun wanted(context: Context) = preferences(context).getInt(WANTED, NEVER) == boots(context)

        /** Kept as the count of the device's starts, so that the next one clears it. */
        private fun want(context: Context, wanted: Boolean) =
            preferences(context).edit().putInt(WANTED, if (wanted) boots(context) else NEVER).apply()

        private fun boots(context: Context) = Settings.Global.getInt(context.contentResolver, Settings.Global.BOOT_COUNT, 0)

        private const val NEVER = -1

        /** Whether the host that runs is from before an update, until the service tried to replace it. */
        private var outdated = false

        /** Device protected, to be read as the device starts, before the first unlock. */
        private fun preferences(context: Context) =
            context.createDeviceProtectedStorageContext().getSharedPreferences("keep-alive", MODE_PRIVATE)
    }
}

/** Starts the host as the device starts, if the user turned that on, and again from the new version after an update. */
class StartReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) = KeepAlive.begin(context, intent.action)
}
