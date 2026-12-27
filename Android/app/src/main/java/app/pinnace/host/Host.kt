package app.pinnace.host

import android.content.Context
import android.os.Build
import android.provider.Settings
import java.io.IOException
import java.io.Writer
import java.net.InetSocketAddress
import java.net.Socket
import java.security.SecureRandom
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.callbackFlow
import kotlinx.coroutines.flow.emitAll
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONException
import org.json.JSONObject

/**
 * The host as the app sees it. It runs as the shell user, who may do what it does without root, so the app starts it
 * with one shell line, through Shizuku or over the device's own wireless debugging. While it runs, the app follows its
 * state and asks things of it over its socket on loopback (core/src/control.rs), let in by a token it gave the host at
 * the start.
 */
class Host(context: Context) {
    /** The app's native library, which the system extracts where both the app and the shell may run it. */
    val executable = context.applicationInfo.nativeLibraryDir + "/libpinnace.so"

    private val appContext = context.applicationContext
    private val resolver = context.contentResolver
    private val resources = context.resources
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    /** Commands go out one at a time, in order. */
    private val sending = Dispatchers.IO.limitedParallelism(1)
    @Volatile private var commands: Writer? = null

    /** Device protected, as a start at boot would read it before the first unlock. */
    private val token = context.createDeviceProtectedStorageContext().getSharedPreferences("host", Context.MODE_PRIVATE).let {
        it.getString(TOKEN, null) ?: ByteArray(16).also(SecureRandom()::nextBytes).toHexString().also { token ->
            it.edit().putString(TOKEN, token).apply()
        }
    }

    /** Followed while anything watches, and for a few seconds after, so turning the screen does not reconnect. */
    val status: StateFlow<HostStatus> = flow {
        while (true) {
            emitAll(connection())
            emit(HostStatus.Stopped)
            delay(RETRY_MS)
        }
    }.stateIn(scope, SharingStarted.WhileSubscribed(KEEP_MS, 0), HostStatus.Checking)

    /**
     * The line for `sh -c`. It replaces a host already running, which may be an older version after an update, and
     * waits for it to go so the port is free; only the shell user's count, since the app's own adb commands run the same
     * executable. The host gets a session of its own, so it outlives the shell and whatever started the shell, and
     * writes its log where `adb shell` can read it. The shell stays until the host is running: adbd ends a background
     * job that has not yet left the shell's session when the shell exits at once. adbd's shell has no umask, so the
     * line sets one: the data and the log are the shell user's alone. [via] is what runs the line, for the host to tell.
     */
    fun startCommand(via: Via): String {
        val name = Settings.Global.getString(resolver, Settings.Global.DEVICE_NAME) ?: Build.MODEL
        val page = listOf(
            R.string.redirect_language,
            R.string.redirect_signed_in_title,
            R.string.redirect_signed_in_detail,
            R.string.redirect_not_signed_in_title,
            R.string.redirect_not_signed_in_detail,
        ).joinToString(" ") { quoted(resources.getString(it)) }
        val hideDetails = if (LauncherIcon.detailsDisabled(appContext)) {
            ""
        } else {
            "(pm disable --user current ${appContext.packageName}/${LauncherIcon.DETAILS} >/dev/null 2>&1 || true) & "
        }
        return "umask 077; $hideDetails" +
            "mkdir -p $DATA; while pkill -u shell -x libpinnace.so; do sleep 0.1; done; " +
            "PINNACE_CONTROL=$token setsid $executable --name ${quoted(name)} --via ${via.name.lowercase()} --redirect-page $page </dev/null >$DATA/host.log 2>&1 & " +
            "for i in \$(seq 40); do pgrep -u shell -x libpinnace.so >/dev/null && break; sleep 0.05; done"
    }

    /** Waits a few seconds for a host just started to let the app in. */
    suspend fun cameUp() = withTimeoutOrNull(CAME_UP_MS) { status.first { it is HostStatus.Running } } != null

    /** Opens a pairing window, for a new device to enter its code. */
    fun openPairing() = send(JSONObject().put("command", "open_pairing"))

    fun closePairing() = send(JSONObject().put("command", "close_pairing"))

    /** Forgets a device; it has to pair again. */
    fun remove(key: String) = send(JSONObject().put("command", "remove").put("key", key))

    fun rename(key: String, name: String) = send(JSONObject().put("command", "rename").put("key", key).put("name", name))

    /** Gives this device's [ip] to the devices the host tells where it is, or keeps it from them. */
    fun showAddress(ip: String, shown: Boolean) = send(JSONObject().put("command", "show_address").put("ip", ip).put("shown", shown))

    /** Finds out again what the network lets through. */
    fun probeNetwork() = send(JSONObject().put("command", "probe_network"))

    /** Signs in to Tailscale or the control [server], with [authKey] or else at the page the state then has. */
    fun tailscaleSignIn(server: String?, authKey: String?) =
        send(JSONObject().put("command", "tailscale_sign_in").putOpt("server", server).putOpt("auth_key", authKey))

    /** Signs out of Tailscale, or cancels a sign-in under way. */
    fun tailscaleSignOut() = send(JSONObject().put("command", "tailscale_sign_out"))

    /** Shows what turning Cloudflare on makes of the account; [cloudflareTurnOn] goes on with it. */
    fun cloudflareConfirm() = send(JSONObject().put("command", "cloudflare_confirm"))

    fun cloudflareTurnOn() = send(JSONObject().put("command", "cloudflare_turn_on"))

    fun cloudflareCancel() = send(JSONObject().put("command", "cloudflare_cancel"))

    /** Turns Cloudflare off; with [deleteDatabase], also deletes what it made in the account. */
    fun cloudflareTurnOff(deleteDatabase: Boolean) =
        send(JSONObject().put("command", "cloudflare_turn_off").put("delete_database", deleteDatabase))

    /** Has the state tell what the account used of its plan. */
    fun cloudflareUsage() = send(JSONObject().put("command", "cloudflare_usage"))

    /** Has the shell let the app turn wireless debugging on by itself. */
    fun allowWirelessDebugging() = send(JSONObject().put("command", "allow_wireless_debugging"))

    fun stop() = send(JSONObject().put("command", "quit"))

    /** Nothing is sent while the host does not run: the screen offers nothing to ask of it then. */
    private fun send(command: JSONObject) {
        scope.launch(sending) {
            try {
                commands?.run { write("$command\n"); flush() }
            } catch (e: IOException) {
                // The host went meanwhile; its connection ends too, which the screen shows.
            }
        }
    }

    /** The host's state for as long as one connection to its socket lasts; nothing if it does not run. */
    private fun connection() = callbackFlow {
        val socket = Socket()
        launch {
            // Whichever way the connection ends, the socket fails or closes, and so does the flow.
            try {
                // Android's loopback address is ::1; the host listens on 127.0.0.1.
                socket.connect(InetSocketAddress(LOOPBACK, PORT), CONNECT_TIMEOUT_MS)
                val writer = socket.getOutputStream().bufferedWriter()
                writer.write("$token\n")
                writer.flush()
                commands = writer
                socket.getInputStream().bufferedReader().forEachLine { trySend(HostStatus.Running(HostState.parse(it))) }
            } catch (e: IOException) {
                // Not running, or it ended.
            } catch (e: JSONException) {
                // A host from before an update, still running; starting the host replaces it.
            }
            channel.close()
        }
        awaitClose {
            commands = null
            socket.close()
        }
    }

    /** One shell word, whatever the text holds. */
    private fun quoted(text: String) = "'" + text.replace("'", "'\\''") + "'"

    private companion object {
        /** The host's own folder, which only the shell user may enter: its identity and the devices it trusts. */
        const val DATA = "/data/local/tmp/pinnace"
        const val LOOPBACK = "127.0.0.1"
        const val PORT = 5989
        const val TOKEN = "token"
        const val CONNECT_TIMEOUT_MS = 500
        const val RETRY_MS = 1_000L
        const val KEEP_MS = 5_000L
        const val CAME_UP_MS = 5_000L
    }
}

sealed interface HostStatus {
    data object Checking : HostStatus
    data object Stopped : HostStatus
    data class Running(val state: HostState) : HostStatus
}

data class HostState(
    val name: String,
    val via: Via,
    val key: String,
    val pairing: Pairing?,
    val devices: List<Device>,
    val reach: Reach,
) {
    companion object {
        fun parse(line: String): HostState {
            val json = JSONObject(line)
            val connected = json.getJSONArray("connected").let { keys -> List(keys.length(), keys::getString).toSet() }
            val approved = json.getJSONArray("approved")
            return HostState(
                name = json.getString("name"),
                via = Via.valueOf(json.getString("via").uppercase()),
                key = json.getString("key"),
                pairing = json.optJSONObject("pairing")?.let {
                    Pairing(
                        code = it.getString("code"),
                        codeFrom = it.getLong("code_from"),
                        codeUntil = it.getLong("code_until"),
                        end = it.getLong("end"),
                        typing = if (it.isNull("typing")) null else it.getString("typing"),
                        codePassed = it.getBoolean("code_passed"),
                    )
                },
                devices = List(approved.length(), approved::getJSONObject).map {
                    Device(
                        key = it.getString("key"),
                        name = if (it.isNull("custom_name")) it.getString("name") else it.getString("custom_name"),
                        kind = it.getInt("kind"),
                        addedAt = it.getLong("added_at") * 1000,
                        connected = it.getString("key") in connected,
                    )
                },
                reach = Reach.parse(json),
            )
        }
    }
}

/** What started the host: Shizuku, the app over the device's own wireless debugging, or adb on a computer. */
enum class Via(val text: Int) { SHIZUKU(R.string.via_shizuku), WIRELESS(R.string.via_wireless), ADB(R.string.via_adb) }

/** An open pairing window. Times are in milliseconds since 1970. */
data class Pairing(
    val code: String,
    val codeFrom: Long,
    val codeUntil: Long,
    val end: Long,
    /** The device typing the code, by its own name. */
    val typing: String?,
    /** Its code passed, so it gives this device's lock screen password next. */
    val codePassed: Boolean,
)

/** A device the host trusts. [kind] is Core's DeviceKind; [addedAt] is in milliseconds since 1970. */
data class Device(val key: String, val name: String, val kind: Int, val addedAt: Long, val connected: Boolean)
