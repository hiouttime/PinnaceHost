package app.pinnace.host

import android.app.PendingIntent
import android.content.Intent
import android.graphics.drawable.Icon
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService
import kotlinx.coroutines.Job
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch

/**
 * Quick Settings tile: shows whether the host runs, starts or stops it on tap once paired or granted, and opens [Home]
 * when first-time setup is needed (or on a long press).
 */
class HostTile : TileService() {
    private val scope = MainScope()
    private var listening: Job? = null
    private var starting = false

    override fun onStartListening() {
        listening?.cancel()
        listening = scope.launch {
            host.status.collect { status ->
                if (status is HostStatus.Running) starting = false
                render(status)
            }
        }
    }

    override fun onStopListening() {
        listening?.cancel()
        listening = null
    }

    override fun onDestroy() {
        scope.cancel()
        super.onDestroy()
    }

    override fun onClick() {
        if (host.status.value is HostStatus.Running) {
            starting = false
            KeepAlive.stop(this)
            render(HostStatus.Stopped)
            return
        }
        starting = true
        val started = startIfReady(this, scope) { up ->
            starting = false
            if (!up) {
                render(host.status.value)
                openHome()
            }
        }
        if (started) {
            render(HostStatus.Stopped)
        } else {
            starting = false
            if (isLocked) unlockAndRun(::openHome) else openHome()
        }
    }

    private fun openHome() {
        val intent = Intent(this, Home::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        val pending = PendingIntent.getActivity(this, 0, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        startActivityAndCollapse(pending)
    }

    private fun render(status: HostStatus) {
        val tile = qsTile ?: return
        tile.label = getString(R.string.name)
        tile.icon = Icon.createWithResource(this, R.drawable.notification)
        when (status) {
            is HostStatus.Running -> {
                tile.state = Tile.STATE_ACTIVE
                val connected = status.state.devices.any { it.connected }
                tile.subtitle = getString(if (connected) R.string.connected else R.string.status_running)
            }
            HostStatus.Checking -> {
                tile.state = Tile.STATE_INACTIVE
                tile.subtitle = getString(R.string.status_checking)
            }
            HostStatus.Stopped -> {
                tile.state = Tile.STATE_INACTIVE
                tile.subtitle = getString(if (starting) R.string.starting else R.string.status_stopped)
            }
        }
        tile.updateTile()
    }
}
