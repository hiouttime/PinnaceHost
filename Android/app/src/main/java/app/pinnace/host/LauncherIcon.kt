package app.pinnace.host

import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.ContentProvider
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Bundle
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch

/**
 * Shows the launcher icon when Pinnace Host stands alone on the device, and hides it when a Pinnace client (`pinnace://`)
 * is installed beside it, so only one Pinnace icon sits on the home screen.
 */
object LauncherIcon {
    private const val ALIAS = ".Launcher"
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO.limitedParallelism(1))
    /** Cached client package name from the last check, so unrelated app installs/updates do zero Binder work. */
    @Volatile private var client: String? = null
    @Volatile private var synced = false

    fun watch(context: Context) {
        val app = context.applicationContext
        sync(app)
        val filter = IntentFilter().apply {
            addAction(Intent.ACTION_PACKAGE_ADDED)
            addAction(Intent.ACTION_PACKAGE_REMOVED)
            addDataScheme("package")
        }
        app.registerReceiver(
            object : BroadcastReceiver() {
                override fun onReceive(context: Context, intent: Intent) {
                    // In-place app updates (including Google Play updating the client or other apps) never change whether
                    // the client is installed; skipping them avoids wasted queries and prevents any transient icon blink.
                    if (intent.getBooleanExtra(Intent.EXTRA_REPLACING, false)) return
                    val pkg = intent.data?.schemeSpecificPart ?: return
                    if (synced) {
                        when (intent.action) {
                            // Already hidden beside a known client: installing another app cannot change that.
                            Intent.ACTION_PACKAGE_ADDED -> if (client != null) return
                            // Only re-check when the client package itself was uninstalled.
                            Intent.ACTION_PACKAGE_REMOVED -> if (pkg != client) return
                        }
                    }
                    sync(app)
                }
            },
            filter,
        )
    }

    /** Runs off the main thread so startup never blocks on PackageManager Binder calls. */
    fun sync(context: Context) {
        val app = context.applicationContext
        scope.launch { syncNow(app) }
    }

    private fun syncNow(context: Context) {
        val pm = context.packageManager
        val probe = Intent(Intent.ACTION_VIEW, Uri.parse("pinnace://open")).addCategory(Intent.CATEGORY_BROWSABLE)
        val flags = PackageManager.MATCH_DIRECT_BOOT_AWARE or PackageManager.MATCH_DIRECT_BOOT_UNAWARE
        val found = pm.queryIntentActivities(probe, flags)
            .firstOrNull { it.activityInfo.packageName != context.packageName }
            ?.activityInfo?.packageName
        client = found
        synced = true

        pm.setComponentEnabledSetting(
            ComponentName(context, context.packageName + ALIAS),
            if (found == null) PackageManager.COMPONENT_ENABLED_STATE_ENABLED else PackageManager.COMPONENT_ENABLED_STATE_DISABLED,
            PackageManager.DONT_KILL_APP,
        )
    }
}

/**
 * Lets a local Pinnace client wake the host app quietly when its duplicate launcher icon is still visible so
 * [LauncherIcon.sync] hides it. Exposes no data and takes no caller parameters.
 */
class LauncherProvider : ContentProvider() {
    override fun onCreate() = true

    override fun call(method: String, arg: String?, extras: Bundle?): Bundle {
        context?.applicationContext?.let(LauncherIcon::sync)
        return Bundle()
    }

    override fun query(uri: Uri, projection: Array<out String>?, selection: String?, selectionArgs: Array<out String>?, sortOrder: String?) = null

    override fun getType(uri: Uri) = null

    override fun insert(uri: Uri, values: ContentValues?) = null

    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?) = 0

    override fun update(uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<out String>?) = 0
}
