package app.pinnace.host

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.RemoteInput
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.graphics.drawable.Icon
import android.net.Network
import android.net.nsd.DiscoveryRequest
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.os.Build
import android.provider.Settings
import java.io.File
import java.io.IOException
import java.net.InetAddress
import java.net.NetworkInterface
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.security.KeyPairGenerator
import java.security.spec.RSAKeyGenParameterSpec
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.flow.callbackFlow
import kotlinx.coroutines.flow.catch
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.onStart
import kotlinx.coroutines.launch
import kotlinx.coroutines.runInterruptible
import kotlinx.coroutines.withTimeoutOrNull

/**
 * Starts the host over the device's own wireless debugging, for users without Shizuku, the way Shizuku pairs: the user
 * opens Settings' pairing dialog, this finds its port by mDNS and asks for the code in a notification answered over
 * Settings, and pairs the app's key. From then on it connects with that key and runs the host's start line as the shell
 * user. Only this device's own services count, not those of other devices on the Wi-Fi.
 */
class WirelessDebugging : Service() {
    private val scope = MainScope()
    /** The step under way; the next one replaces it. */
    private var step: Job? = null

    override fun onCreate() {
        getSystemService(NotificationManager::class.java).createNotificationChannel(
            NotificationChannel(CHANNEL, getString(R.string.wireless_debugging), NotificationManager.IMPORTANCE_HIGH)
        )
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_PAIR -> lookForPairing(afterWrongCode = false)
            ACTION_CODE -> pair(
                intent.getIntExtra(EXTRA_PORT, 0),
                RemoteInput.getResultsFromIntent(intent)?.getCharSequence(CODE)?.trim()?.toString().orEmpty(),
            )
            ACTION_START -> start()
            else -> {
                stopForeground(STOP_FOREGROUND_REMOVE)
                stopSelf()
            }
        }
        return START_NOT_STICKY
    }

    /** A short service runs for about three minutes; past that it has to stop at once. */
    override fun onTimeout(startId: Int) = finish(R.string.timed_out, getString(R.string.timed_out_text))

    override fun onDestroy() = scope.cancel()

    override fun onBind(intent: Intent?) = null

    /**
     * Waits for Settings' pairing dialog. After a wrong code, some versions of Settings keep the dialog open with the
     * same code and others close it, so the user either enters the code again or opens the dialog again.
     */
    private fun lookForPairing(afterWrongCode: Boolean) = step {
        var wrongCode = afterWrongCode
        val ports = ownService(this@WirelessDebugging, PAIRING_SERVICE).onStart { emit(null) }
            .catch { finish(R.string.discovery_failed, it.message.orEmpty()) }
        ports.collect { port ->
            if (port != null) {
                askForCode(port, wrongCode)
                wrongCode = false
                return@collect
            }
            val title = if (wrongCode) R.string.wrong_code else R.string.searching_pairing
            val text = if (wrongCode) R.string.wrong_code_text else R.string.searching_pairing_text
            foreground(notification(title, getString(text)).addAction(stopAction()))
        }
    }

    private fun askForCode(port: Int, wrongCode: Boolean) {
        val reply = Intent(this, WirelessDebugging::class.java).setAction(ACTION_CODE).putExtra(EXTRA_PORT, port)
        // Mutable, so the system can fill in the reply.
        val replied = PendingIntent.getForegroundService(this, 1, reply, PendingIntent.FLAG_MUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        val enter = action(R.string.enter_code, replied)
            .addRemoteInput(RemoteInput.Builder(CODE).setLabel(getString(R.string.pairing_code)).build())
            .build()
        val title = if (wrongCode) R.string.wrong_code else R.string.pairing_found
        val text = if (wrongCode) R.string.wrong_code_again_text else R.string.enter_code_text
        foreground(notification(title, getString(text)).addAction(enter).addAction(stopAction()))
    }

    /** The dialog may close once pairing ends, so this step replaces the one looking for it. */
    private fun pair(port: Int, code: String) {
        if (code.isEmpty()) return askForCode(port, wrongCode = false)
        step {
            foreground(notification(R.string.pairing, ""))
            val result = adb(this@WirelessDebugging, "adb-pair", port, code)
            if (result.status == WRONG_CODE) return@step lookForPairing(afterWrongCode = true)
            if (result.status != 0) return@step finish(R.string.pairing_failed, result.output)
            preferences(this@WirelessDebugging).edit().putBoolean(PAIRED, true).apply()
            if (host.status.first { it != HostStatus.Checking } !is HostStatus.Running) return@step start()
            // It runs some other way, and was paired to start by itself from now on.
            KeepAlive.update(this@WirelessDebugging)
            finish(R.string.paired, "")
        }
    }

    private fun start() = step {
        foreground(notification(R.string.starting, ""))
        val result = startHost(this@WirelessDebugging)
        if (result == null) {
            val settings = PendingIntent.getActivity(this@WirelessDebugging, 2, developerOptions(), PendingIntent.FLAG_IMMUTABLE)
            return@step finish(R.string.turn_on, getString(R.string.turn_on_text), action(R.string.developer_options, settings).build())
        }
        if (result.status != 0) return@step finish(R.string.start_failed, result.output)
        // Settings may be in front, and Home not there to do it.
        KeepAlive.update(this@WirelessDebugging)
        finish(R.string.started, "")
    }

    private fun step(block: suspend CoroutineScope.() -> Unit) {
        step?.cancel()
        step = scope.launch(block = block)
    }

    private fun foreground(notification: Notification.Builder) =
        startForeground(NOTIFICATION, notification.build(), ServiceInfo.FOREGROUND_SERVICE_TYPE_SHORT_SERVICE)

    /** Ends the service, leaving the outcome in a notification the user can dismiss. */
    private fun finish(title: Int, text: CharSequence, vararg actions: Notification.Action) {
        step?.cancel()
        val notification = notification(title, text).setAutoCancel(true).setStyle(Notification.BigTextStyle().bigText(text))
        actions.forEach { notification.addAction(it) }
        stopForeground(STOP_FOREGROUND_REMOVE)
        getSystemService(NotificationManager::class.java).notify(NOTIFICATION, notification.build())
        stopSelf()
    }

    private fun notification(title: Int, text: CharSequence) = Notification.Builder(this, CHANNEL)
        .setSmallIcon(R.drawable.notification)
        .setContentTitle(getString(title))
        .setContentText(text)
        .setContentIntent(PendingIntent.getActivity(this, 0, Intent(this, Home::class.java), PendingIntent.FLAG_IMMUTABLE))

    private fun action(title: Int, intent: PendingIntent) =
        Notification.Action.Builder(Icon.createWithResource(this, R.drawable.notification), getString(title), intent)

    private fun stopAction(): Notification.Action {
        val stop = Intent(this, WirelessDebugging::class.java).setAction(ACTION_STOP)
        return action(R.string.stop, PendingIntent.getService(this, 3, stop, PendingIntent.FLAG_IMMUTABLE)).build()
    }

    companion object {
        private const val ACTION_PAIR = "app.pinnace.host.PAIR"
        private const val ACTION_START = "app.pinnace.host.START"
        private const val ACTION_CODE = "app.pinnace.host.CODE"
        private const val ACTION_STOP = "app.pinnace.host.STOP"
        private const val EXTRA_PORT = "port"
        private const val CODE = "code"
        private const val PAIRED = "paired"

        private const val PAIRING_SERVICE = "_adb-tls-pairing._tcp"
        private const val CONNECT_SERVICE = "_adb-tls-connect._tcp"
        private const val CHANNEL = "wireless-debugging"
        private const val NOTIFICATION = 1
        /** How long wireless debugging gets to show up before the user is asked to turn it on. */
        private const val CONNECT_WAIT_MS = 10_000L
        /** `adb-pair`'s exit status when adbd turned the code down. */
        private const val WRONG_CODE = 2

        /** Whether the app's key was paired. adbd may have forgotten it since; connecting tells. */
        fun paired(context: Context) = preferences(context).getBoolean(PAIRED, false)

        /** Opens Settings at wireless debugging, where the user opens the pairing dialog this looks for. */
        fun pair(context: Context) {
            context.startForegroundService(Intent(context, WirelessDebugging::class.java).setAction(ACTION_PAIR))
            context.startActivity(developerOptions())
        }

        fun start(context: Context) {
            context.startForegroundService(Intent(context, WirelessDebugging::class.java).setAction(ACTION_START))
        }

        /**
         * Starts the host over wireless debugging with the paired key: a status of 0 once it is up, or null if wireless
         * debugging did not show up in time.
         */
        suspend fun startHost(context: Context): Result? {
            val port = try {
                withTimeoutOrNull(CONNECT_WAIT_MS) { ownService(context, CONNECT_SERVICE).filterNotNull().first() } ?: return null
            } catch (failure: IOException) {
                return Result(-1, context.getString(R.string.discovery_failed) + " (${failure.message})")
            }
            val result = adb(context, "adb-shell", port, context.host.startCommand(Via.WIRELESS))
            if (result.status != 0 || context.host.cameUp()) return result
            return Result(-1, result.output)
        }

        /** Whether the app may turn wireless debugging on, which only the shell can let it (Host.allowWirelessDebugging). */
        fun mayTurnOn(context: Context) =
            context.checkSelfPermission(Manifest.permission.WRITE_SECURE_SETTINGS) == PackageManager.PERMISSION_GRANTED

        /** Turns wireless debugging on, if the app may. On a Wi-Fi network new to it, the system asks the user first. */
        fun turnOn(context: Context) {
            if (mayTurnOn(context)) Settings.Global.putInt(context.contentResolver, "adb_wifi_enabled", 1)
        }

        /** Settings at wireless debugging, under Developer options. */
        fun developerOptions() = Intent(Settings.ACTION_APPLICATION_DEVELOPMENT_SETTINGS)
            .putExtra(":settings:fragment_args_key", "toggle_adb_wireless")
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)

        private fun preferences(context: Context) =
            context.createDeviceProtectedStorageContext().getSharedPreferences("wireless-debugging", MODE_PRIVATE)

        /** Whether any of a service's addresses is this device's own. */
        private fun local(addresses: List<InetAddress>) = runCatching {
            NetworkInterface.getNetworkInterfaces().asSequence().flatMap { it.inetAddresses.asSequence() }.any { it in addresses }
        }.getOrDefault(false)

        /**
         * This device's own service of one type, by its port, as it comes and goes: null once it went. Updates come for
         * address changes too, which repeat the port. It throws if the system can't look.
         */
        private fun ownService(context: Context, type: String) = callbackFlow {
            val nsd = context.getSystemService(NsdManager::class.java)
            // What follows each service found, for its address and port, until the flow ends.
            val following = mutableListOf<NsdManager.ServiceInfoCallback>()
            var own: NsdManager.ServiceInfoCallback? = null
            var discovering = true
            val discovery = object : NsdManager.DiscoveryListener {
                override fun onServiceFound(service: NsdServiceInfo) {
                    val follower = object : NsdManager.ServiceInfoCallback {
                        override fun onServiceUpdated(updated: NsdServiceInfo) {
                            if (!local(updated.hostAddresses)) return
                            own = this
                            trySend(updated.port)
                        }

                        override fun onServiceLost() {
                            if (own != this) return
                            own = null
                            trySend(null)
                        }

                        override fun onServiceInfoCallbackRegistrationFailed(errorCode: Int) {
                            following.remove(this)
                        }

                        override fun onServiceInfoCallbackUnregistered() {}
                    }
                    following += follower
                    nsd.registerServiceInfoCallback(service, context.mainExecutor, follower)
                }

                override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) {
                    discovering = false
                    close(IOException("mDNS $errorCode"))
                }

                override fun onServiceLost(service: NsdServiceInfo) {}

                override fun onDiscoveryStarted(serviceType: String) {}

                override fun onDiscoveryStopped(serviceType: String) {}

                override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) {}
            }
            // Without the local network permission, Android 17 shows a picker of services in its place; Home asks for the
            // permission first, so the picker would only come up, unasked, if it was taken back.
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.CINNAMON_BUN) {
                nsd.discoverServices(DiscoveryRequest.Builder(type).setFlags(DiscoveryRequest.FLAG_NO_PICKER).build(), context.mainExecutor, discovery)
            } else {
                nsd.discoverServices(type, NsdManager.PROTOCOL_DNS_SD, null as Network?, context.mainExecutor, discovery)
            }
            awaitClose {
                following.forEach(nsd::unregisterServiceInfoCallback)
                if (discovering) nsd.stopServiceDiscovery(discovery)
            }
        }.distinctUntilChanged()

        /**
         * Runs one of the host's adb commands as the app, with the app's key. An interruption, as the caller is cancelled,
         * is not caught: it ends the caller with it.
         */
        private suspend fun adb(context: Context, command: String, port: Int, argument: String) = runInterruptible(Dispatchers.IO) {
            try {
                val process = ProcessBuilder(context.host.executable, command, port.toString(), key(context), argument).redirectErrorStream(true).start()
                val output = process.inputStream.bufferedReader().readText().trim()
                Result(process.waitFor(), output)
            } catch (failure: IOException) {
                Result(-1, failure.toString())
            }
        }

        /**
         * The app's adb key, made on first use: 2048-bit RSA, which adbd requires, as PKCS#8. Kept in device-protected
         * storage, which a start at boot can read before the first unlock.
         */
        private fun key(context: Context): String {
            val file = File(context.createDeviceProtectedStorageContext().filesDir, "adb-key")
            if (file.exists()) return file.path
            val generator = KeyPairGenerator.getInstance("RSA")
            generator.initialize(RSAKeyGenParameterSpec(2048, RSAKeyGenParameterSpec.F4))
            val partial = File(file.path + ".partial")
            partial.writeBytes(generator.generateKeyPair().private.encoded)
            Files.move(partial.toPath(), file.toPath(), StandardCopyOption.ATOMIC_MOVE)
            return file.path
        }
    }

    /** How a command ended, and what it said. */
    class Result(val status: Int, val output: String)
}
