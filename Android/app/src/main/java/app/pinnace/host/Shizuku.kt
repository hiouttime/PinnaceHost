package app.pinnace.host

import android.content.ContentProvider
import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.os.Binder
import android.os.Bundle
import android.os.IBinder
import android.os.Parcel
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.runInterruptible
import moe.shizuku.api.BinderContainer

/**
 * Shizuku, for users who already run it as the shell user: the host starts through it, and the app's own wireless
 * debugging pairing is not needed. The app takes no libraries, so this speaks Shizuku's binder protocol (API 13) itself:
 * transaction codes are the ids in Shizuku's AIDL files plus one.
 */
object Shizuku {
    private const val PACKAGE = "moe.shizuku.privileged.api"
    private const val SHELL_UID = 2000
    private const val API_VERSION = 13

    private const val SERVICE = "moe.shizuku.server.IShizukuService"
    private const val NEW_PROCESS = 8
    private const val REQUEST_PERMISSION = 15
    private const val ATTACH_APPLICATION = 18

    private const val APPLICATION = "moe.shizuku.server.IShizukuApplication"
    private const val BIND_APPLICATION = 2
    private const val PERMISSION_RESULT = 3

    private const val PROCESS = "moe.shizuku.server.IRemoteProcess"
    private const val WAIT_FOR = 4

    /** Shizuku's server as the app knows it, from when it hands over its binder until it dies. */
    data class Server(val binder: IBinder? = null, val uid: Int = -1, val granted: Boolean = false) {
        /** It runs and has told the app its user. */
        val running get() = binder != null && uid != -1

        /** It runs as the shell user, as the host does. Run as root, it is left alone: the host takes no root. */
        val usable get() = running && uid == SHELL_UID
    }

    private val current = MutableStateFlow(Server())
    val server = current.asStateFlow()

    /** The user's answer to the permission dialog, while it is up. */
    @Volatile private var answer: CompletableDeferred<Boolean>? = null

    /** What the server calls back: the app's attachment's reply, and the user's answer to the permission dialog. */
    private val callbacks = object : Binder() {
        override fun onTransact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean {
            if (code != BIND_APPLICATION && code != PERMISSION_RESULT) return super.onTransact(code, data, reply, flags)
            data.enforceInterface(APPLICATION)
            if (code == BIND_APPLICATION) {
                val bundle = bundle(data)
                current.update { it.copy(uid = bundle.getInt("shizuku:attach-reply-uid", -1), granted = bundle.getBoolean("shizuku:attach-reply-permission-granted")) }
                return true
            }
            data.readInt()
            val granted = bundle(data).getBoolean("shizuku:request-permission-reply-allowed")
            current.update { it.copy(granted = granted) }
            answer?.complete(granted)
            return true
        }
    }

    /** The server handed over its binder; attaches to it, and the server replies with its user and the app's permission. */
    fun received(binder: IBinder, packageName: String) {
        // Two of the server's observers hand it over as the app starts, at the same moment. The server throws at a second
        // attachment from one process, which would then pass for its death.
        synchronized(this) {
            if (current.value.binder == binder) return
            current.value = Server(binder)
        }
        val attachment = Bundle().apply {
            putInt("shizuku:attach-api-version", API_VERSION)
            putString("shizuku:attach-package-name", packageName)
        }
        runCatching {
            binder.linkToDeath({ died(binder) }, 0)
            transact(binder, SERVICE, ATTACH_APPLICATION, {
                it.writeStrongBinder(callbacks)
                it.writeInt(1)
                attachment.writeToParcel(it, 0)
            }) {}
        }.onFailure { died(binder) }
    }

    /** Opens Shizuku, to start its server; null if it is not installed. */
    fun opener(context: Context) = context.packageManager.getLaunchIntentForPackage(PACKAGE)

    /** Asks the user, in Shizuku's dialog, to let the app use it, and waits for the answer. */
    suspend fun requestPermission(): Boolean {
        val binder = current.value.binder ?: return false
        val waiting = CompletableDeferred<Boolean>().also { answer = it }
        if (runCatching { transact(binder, SERVICE, REQUEST_PERMISSION, { it.writeInt(0) }) {} }.isFailure) return false
        return waiting.await()
    }

    /** Runs `sh -c command` as Shizuku's user: its exit status, or null if Shizuku went. */
    suspend fun run(command: String): Int? = runInterruptible(Dispatchers.IO) {
        val binder = current.value.binder ?: return@runInterruptible null
        runCatching {
            val process = transact(binder, SERVICE, NEW_PROCESS, {
                it.writeStringArray(arrayOf("sh", "-c", command))
                it.writeStringArray(null)
                it.writeString(null)
            }, Parcel::readStrongBinder)
            transact(process, PROCESS, WAIT_FOR, {}, Parcel::readInt)
        }.getOrNull()
    }

    /** Starts the host through Shizuku, and tells whether it came up. */
    suspend fun start(host: Host) = run(host.startCommand(Via.SHIZUKU)) == 0 && host.cameUp()

    private fun died(gone: IBinder) {
        current.update { if (it.binder == gone) Server() else it }
        answer?.complete(false)
    }

    private fun bundle(data: Parcel) = if (data.readInt() != 0) Bundle.CREATOR.createFromParcel(data) else Bundle()

    private fun <T> transact(binder: IBinder, descriptor: String, code: Int, write: (Parcel) -> Unit, read: (Parcel) -> T): T {
        val data = Parcel.obtain()
        val reply = Parcel.obtain()
        try {
            data.writeInterfaceToken(descriptor)
            write(data)
            binder.transact(code, data, reply, 0)
            reply.readException()
            return read(reply)
        } finally {
            data.recycle()
            reply.recycle()
        }
    }
}

/**
 * Where Shizuku's server hands over its binder, each time the app comes to the front and when the server starts. Only
 * callers holding INTERACT_ACROSS_USERS_FULL get in (the manifest), which the server has and apps do not.
 */
class ShizukuProvider : ContentProvider() {
    override fun onCreate() = true

    override fun call(method: String, arg: String?, extras: Bundle?): Bundle? {
        if (method != "sendBinder" || extras == null) return null
        extras.classLoader = BinderContainer::class.java.classLoader
        extras.getParcelable("moe.shizuku.privileged.api.intent.extra.BINDER", BinderContainer::class.java)?.binder
            ?.let { Shizuku.received(it, requireContext().packageName) }
        return Bundle()
    }

    override fun query(uri: Uri, projection: Array<out String>?, selection: String?, selectionArgs: Array<out String>?, sortOrder: String?) = null

    override fun getType(uri: Uri) = null

    override fun insert(uri: Uri, values: ContentValues?) = null

    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?) = 0

    override fun update(uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<out String>?) = 0
}
