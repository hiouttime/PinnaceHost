package app.pinnace.host

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Intent
import android.content.pm.ServiceInfo
import android.graphics.drawable.Icon
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import java.net.Inet4Address
import java.net.NetworkInterface
import kotlinx.coroutines.Job
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.takeWhile
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

/**
 * A new device's pairing, while the host's window for it is open: the code in a notification, which stays while the
 * user leaves the app, and the host advertised on the local network as the other hosts do, so the client lists it.
 * Home starts it, being in front, as a short foreground service; it ends with the window or with the host.
 */
class PairingService : Service() {
    private val scope = MainScope()
    private var following: Job? = null
    private var advertising: NsdManager.RegistrationListener? = null

    override fun onCreate() {
        getSystemService(NotificationManager::class.java).createNotificationChannel(
            NotificationChannel(CHANNEL, getString(R.string.pairing_channel), NotificationManager.IMPORTANCE_LOW)
        )
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_CANCEL) {
            // The window closing ends the service.
            host.closePairing()
            if (following == null) stopSelf()
            return START_NOT_STICKY
        }
        foreground(notification().setContentTitle(getString(R.string.add_new_device)))
        if (following == null) following = scope.launch { follow() }
        return START_NOT_STICKY
    }

    /** A short service runs for about three minutes, longer than a window stays open. */
    override fun onTimeout(startId: Int) = stopSelf()

    override fun onDestroy() {
        scope.cancel()
        advertising?.let(getSystemService(NsdManager::class.java)::unregisterService)
    }

    override fun onBind(intent: Intent?) = null

    private suspend fun follow() {
        val states = host.status.map { (it as? HostStatus.Running)?.state }
        // The host has to let the app in before it hears the request, and the window takes a moment to open.
        val opened = withTimeoutOrNull(OPEN_WAIT_MS) {
            states.filterNotNull().first()
            host.openPairing()
            states.first { it?.pairing != null }
        }
        if (opened != null) {
            advertise(opened)
            states.takeWhile { it?.pairing != null }.filterNotNull().collect(::show)
        }
        stopSelf()
    }

    private fun show(state: HostState) {
        val pairing = state.pairing ?: return
        val typing = pairing.typing
        val notification = notification()
            .setSubText(getString(R.string.add_new_device))
            .setWhen(pairing.end)
            .setShowWhen(true)
            .setUsesChronometer(true)
            .setChronometerCountDown(true)
        if (pairing.codePassed) {
            return foreground(notification.setContentTitle(typing?.let { getString(R.string.enter_password_on, it) } ?: getString(R.string.enter_password)))
        }
        foreground(
            notification.setContentTitle(pairing.code.chunked(3).joinToString(" "))
                .setContentText(typing?.let { getString(R.string.typing, it) } ?: getString(R.string.enter_code_on_device))
        )
    }

    /**
     * Advertises the host by the device's name, its key and the address the client dials. An Android device has no
     * lasting `.local` name, which the PC gives, so that is its address on its network now. The active network won't
     * do: a VPN is the active one while it is on, and its address leads nowhere from the local network.
     */
    private fun advertise(state: HostState) {
        val address = NetworkInterface.getNetworkInterfaces().asSequence()
            .filter { it.isUp && it.supportsMulticast() && !it.isPointToPoint && !it.isLoopback }
            .sortedBy { !it.name.startsWith("wlan") }
            .flatMap { it.inetAddresses.asSequence() }
            .sortedBy { it !is Inet4Address }
            .firstOrNull { !it.isLinkLocalAddress } ?: return
        val service = NsdServiceInfo().apply {
            serviceName = state.name
            serviceType = SERVICE_TYPE
            port = PORT
            setAttribute("key", state.key)
            setAttribute("host", address.hostAddress)
        }
        val listener = object : NsdManager.RegistrationListener {
            override fun onServiceRegistered(info: NsdServiceInfo) {}

            /** Gone already, and unregistering it would throw. */
            override fun onRegistrationFailed(info: NsdServiceInfo, errorCode: Int) {
                advertising = null
            }

            override fun onServiceUnregistered(info: NsdServiceInfo) {}

            override fun onUnregistrationFailed(info: NsdServiceInfo, errorCode: Int) {}
        }
        getSystemService(NsdManager::class.java).registerService(service, NsdManager.PROTOCOL_DNS_SD, mainExecutor, listener)
        advertising = listener
    }

    private fun foreground(notification: Notification.Builder) =
        startForeground(NOTIFICATION, notification.build(), ServiceInfo.FOREGROUND_SERVICE_TYPE_SHORT_SERVICE)

    private fun notification(): Notification.Builder {
        val cancel = PendingIntent.getService(this, 0, Intent(this, PairingService::class.java).setAction(ACTION_CANCEL), PendingIntent.FLAG_IMMUTABLE)
        return Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.notification)
            .setOnlyAlertOnce(true)
            .setContentIntent(PendingIntent.getActivity(this, 0, Intent(this, Home::class.java), PendingIntent.FLAG_IMMUTABLE))
            .addAction(Notification.Action.Builder(Icon.createWithResource(this, R.drawable.notification), getString(R.string.cancel), cancel).build())
    }

    private companion object {
        const val ACTION_CANCEL = "app.pinnace.host.CANCEL_PAIRING"
        const val CHANNEL = "adding-devices"
        const val NOTIFICATION = 2
        const val SERVICE_TYPE = "_pinnace._tcp"
        const val PORT = 5988
        const val OPEN_WAIT_MS = 10_000L
    }
}
