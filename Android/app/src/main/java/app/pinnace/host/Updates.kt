package app.pinnace.host

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInfo
import android.content.pm.PackageInstaller
import android.content.pm.PackageManager
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import java.io.File
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch

/**
 * The app's updates, as the other hosts': GitHub Releases' feed names the newest release of this build's channel, test
 * builds or releases, and its Android build is `PinnaceHost-<version>-android-arm64.apk`. A release without one, as a
 * Mac-only release, is no update here. The system replaces the app, and [KeepAlive] then the host that runs from it.
 */
object Updates {
    private const val RELEASES = "https://github.com/hiouttime/PinnaceHost/releases"
    private const val TIMEOUT_MS = 15_000
    private const val UP_TO_DATE_MS = 3_000L

    sealed interface Status {
        data object Idle : Status
        data object Checking : Status
        data object UpToDate : Status
        data class Available(val version: String) : Status
        data class Updating(val version: String) : Status
        /** Why the last check or install failed, in the user's words. */
        data class Failed(val message: String) : Status
    }

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val current = MutableStateFlow<Status>(Status.Idle)
    val status = current.asStateFlow()

    fun installedVersion(context: Context) = installed(context).versionName.orEmpty()

    fun check(context: Context) {
        current.value = Status.Checking
        scope.launch {
            val newest = try {
                newest(installedVersion(context))
            } catch (failure: IOException) {
                current.value = Status.Failed(context.getString(R.string.update_unreachable))
                return@launch
            }
            if (newest != null) {
                current.value = Status.Available(newest)
                return@launch
            }
            current.value = Status.UpToDate
            delay(UP_TO_DATE_MS)
            current.compareAndSet(Status.UpToDate, Status.Idle)
        }
    }

    fun install(context: Context, version: String) {
        current.value = Status.Updating(version)
        scope.launch {
            val apk = File(context.cacheDir, "update.apk")
            try {
                download(version, apk)
                if (!signedAlike(context, apk)) {
                    current.value = Status.Failed(context.getString(R.string.update_unsigned))
                    return@launch
                }
                handOver(context, apk)
            } catch (failure: IOException) {
                current.value = Status.Failed(context.getString(R.string.update_failed, failure.message.orEmpty()))
            } finally {
                apk.delete()
            }
        }
    }

    /** What the system says of the install. */
    fun answered(context: Context, answer: Intent) {
        val updating = current.value as? Status.Updating
        when (answer.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)) {
            PackageInstaller.STATUS_PENDING_USER_ACTION -> {
                // Stays on offer behind the system's question, which the user may leave unanswered.
                updating?.let { current.value = Status.Available(it.version) }
                answer.getParcelableExtra(Intent.EXTRA_INTENT, Intent::class.java)?.let { context.startActivity(it.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)) }
            }
            // Told to the new version, which had nothing under way.
            PackageInstaller.STATUS_SUCCESS -> {}
            PackageInstaller.STATUS_FAILURE_ABORTED -> updating?.let { current.value = Status.Available(it.version) }
            else -> current.value = Status.Failed(context.getString(R.string.update_failed, answer.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE).orEmpty()))
        }
    }

    /** The newest version of the channel [installed] is of, if it is newer and has an Android build. */
    private fun newest(installed: String): String? {
        val feed = connect("$RELEASES.atom")
        if (feed.responseCode != HttpURLConnection.HTTP_OK) throw IOException("HTTP ${feed.responseCode}")
        val version = feed.inputStream.bufferedReader().use { it.readText() }.split("<entry>").drop(1)
            .map { it.substringAfter("/releases/tag/").substringBefore('"').removePrefix("v") }
            .firstOrNull { it.contains('-') == installed.contains('-') } ?: return null
        if (!newer(version, installed)) return null
        // A build that is there redirects to where it is stored.
        val build = connect(address(version)).apply { requestMethod = "HEAD"; instanceFollowRedirects = false }
        return when (build.responseCode) {
            HttpURLConnection.HTTP_OK, HttpURLConnection.HTTP_MOVED_TEMP -> version
            HttpURLConnection.HTTP_NOT_FOUND -> null
            else -> throw IOException("HTTP ${build.responseCode}")
        }
    }

    /** Compares the numbers in two versions of one channel, from the first on. */
    private fun newer(version: String, than: String): Boolean {
        val (new, old) = listOf(version, than).map { text -> Regex("\\d+").findAll(text).map { it.value.toLong() }.toList() }
        val difference = new.zip(old).map { (a, b) -> a.compareTo(b) }.firstOrNull { it != 0 }
        return (difference ?: new.size.compareTo(old.size)) > 0
    }

    private fun address(version: String) = "$RELEASES/download/v$version/PinnaceHost-$version-android-arm64.apk"

    private fun connect(address: String) = (URL(address).openConnection() as HttpURLConnection).apply {
        connectTimeout = TIMEOUT_MS
        readTimeout = TIMEOUT_MS
    }

    private fun download(version: String, to: File) {
        val build = connect(address(version))
        if (build.responseCode != HttpURLConnection.HTTP_OK) throw IOException("HTTP ${build.responseCode}")
        build.inputStream.use { from -> to.outputStream().use(from::copyTo) }
    }

    /** Whether an APK is this app, signed with the certificate it has. The system checks both again as it installs. */
    private fun signedAlike(context: Context, apk: File): Boolean {
        val update = context.packageManager.getPackageArchiveInfo(apk.path, PackageManager.GET_SIGNING_CERTIFICATES) ?: return false
        return update.packageName == context.packageName && signers(update) == signers(installed(context))
    }

    private fun installed(context: Context) = context.packageManager.getPackageInfo(context.packageName, PackageManager.GET_SIGNING_CERTIFICATES)

    private fun signers(info: PackageInfo) = info.signingInfo?.apkContentsSigners?.toSet()

    /** Gives the update to the system, which asks the user only if it has to, and tells [InstallReceiver]. */
    private fun handOver(context: Context, apk: File) {
        val installer = context.packageManager.packageInstaller
        val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL)
        params.setAppPackageName(context.packageName)
        params.setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED)
        val id = installer.createSession(params)
        installer.openSession(id).use { session ->
            session.openWrite("app", 0, apk.length()).use { to ->
                apk.inputStream().use { it.copyTo(to) }
                session.fsync(to)
            }
            // Mutable, so the system can fill in its answer.
            val answer = PendingIntent.getBroadcast(context, id, Intent(context, InstallReceiver::class.java), PendingIntent.FLAG_MUTABLE)
            session.commit(answer.intentSender)
        }
    }
}

class InstallReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) = Updates.answered(context, intent)
}

/** The app's version, and its updates, as at the foot of the other hosts' panels. Stop has its place at the top here. */
@Composable
fun UpdateFooter() {
    val context = LocalContext.current
    val status by Updates.status.collectAsStateWithLifecycle()
    val version = remember { Updates.installedVersion(context) }
    val quiet = MaterialTheme.colorScheme.onSurfaceVariant
    Column(Modifier.padding(horizontal = 16.dp)) {
        Row(
            Modifier.heightIn(min = 48.dp),
            horizontalArrangement = Arrangement.spacedBy(12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text("v$version", style = MaterialTheme.typography.bodyMedium, fontFamily = FontFamily.Monospace, color = quiet)
            when (val now = status) {
                Updates.Status.Idle, is Updates.Status.Failed -> TextButton(onClick = { Updates.check(context) }) { Text(stringResource(R.string.check_for_updates)) }
                Updates.Status.Checking -> Waiting(stringResource(R.string.status_checking))
                Updates.Status.UpToDate -> Detail(stringResource(R.string.up_to_date))
                is Updates.Status.Available -> Button(onClick = { Updates.install(context, now.version) }) { Text(stringResource(R.string.update_to, now.version)) }
                is Updates.Status.Updating -> Waiting(stringResource(R.string.updating_to, now.version))
            }
        }
        (status as? Updates.Status.Failed)?.let { Detail(it.message, warning = true) }
    }
}
