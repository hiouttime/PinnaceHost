package app.pinnace.host

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.graphics.Rect
import android.graphics.RectF
import android.inputmethodservice.InputMethodService
import android.os.Binder
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.Parcel
import android.os.RemoteException
import android.os.SystemClock
import android.text.InputType
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.View
import android.view.WindowManager
import android.view.inputmethod.CursorAnchorInfo
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import android.widget.Space
import app.pinnace.platform.KeyboardWire

/**
 * The input method the host switches the device to for a session. Its input view has no height, so nothing covers the
 * app and the app's layout stays where it is, but the system still counts the keyboard as up and tells it where the
 * editor and its caret are, which go to the phone so the phone's own keyboard comes up there. Text from the phone is
 * committed as it is, in any script, and keys go through the same connection so they stay in order with it.
 */
class RemoteKeyboard : InputMethodService() {
    /**
     * An editor with an input type has input, so text and keys go through its connection. Without one the host injects
     * them as key presses: a window without an editor still gets a connection, which leads nowhere, and an editor of
     * [InputType.TYPE_NULL] asks for key events by that type's contract.
     */
    @Volatile private var typing = false
    private var shown = false
    /** The host was told an editor has focus and not yet that it left. */
    private var told = false
    /** The next frame the editor gives is a new focus rather than a move. */
    private var focusing = false
    private val focusWithoutFrame = Runnable {
        focusing = false
        told = true
        report(KeyboardWire.FOCUSED, null, null)
    }
    private val leave = Runnable {
        told = false
        report(KeyboardWire.LEFT, null, null)
    }

    override fun onCreate() {
        super.onCreate()
        running = this
    }

    override fun onDestroy() {
        running = null
        MAIN.removeCallbacks(focusWithoutFrame)
        MAIN.removeCallbacks(leave)
        super.onDestroy()
    }

    /** Up even with a hardware keyboard attached, as the emulator always has one, so the system keeps telling where the editor is. */
    override fun onEvaluateInputViewShown() = true

    override fun onEvaluateFullscreenMode() = false

    /** A plain view would take all the height it is offered. */
    override fun onCreateInputView(): View = Space(this)

    override fun onStartInput(attribute: EditorInfo, restarting: Boolean) {
        super.onStartInput(attribute, restarting)
        if (linked == null) return giveBack()
        typing = currentInputConnection != null && attribute.inputType != InputType.TYPE_NULL
    }

    override fun onFinishInput() {
        typing = false
        super.onFinishInput()
    }

    override fun onStartInputView(info: EditorInfo, restarting: Boolean) {
        super.onStartInputView(info, restarting)
        MAIN.removeCallbacks(leave)
        shown = true
        focusing = !restarting || !told
        currentInputConnection?.requestCursorUpdates(InputConnection.CURSOR_UPDATE_IMMEDIATE or InputConnection.CURSOR_UPDATE_MONITOR)
        if (focusing) MAIN.postDelayed(focusWithoutFrame, FRAME_WAIT_MS)
    }

    override fun onFinishInputView(finishingInput: Boolean) {
        shown = false
        MAIN.removeCallbacks(focusWithoutFrame)
        if (told) MAIN.postDelayed(leave, LEAVE_WAIT_MS)
        super.onFinishInputView(finishingInput)
    }

    override fun onUpdateCursorAnchorInfo(info: CursorAnchorInfo) {
        if (!shown) return
        MAIN.removeCallbacks(focusWithoutFrame)
        val frame = info.editorBoundsInfo?.editorBounds?.let { RectF(it) }?.also { info.matrix.mapRect(it) }
        val x = info.insertionMarkerHorizontal
        val caret = if (x.isNaN()) null else RectF(x, info.insertionMarkerTop, x, info.insertionMarkerBottom).also { info.matrix.mapRect(it) }
        report(if (focusing) KeyboardWire.FOCUSED else KeyboardWire.MOVED, frame, caret)
        focusing = false
        told = true
    }

    /** [frame] and [caret] are in display pixels; without a frame, the whole display stands for it. */
    private fun report(kind: Int, frame: RectF?, caret: RectF?) {
        val to = linked ?: return
        val display = getSystemService(WindowManager::class.java).maximumWindowMetrics.bounds
        fun Parcel.writeFraction(rect: RectF) {
            writeFloat((rect.left - display.left) / display.width())
            writeFloat((rect.top - display.top) / display.height())
            writeFloat(rect.width() / display.width())
            writeFloat(rect.height() / display.height())
        }
        val data = Parcel.obtain()
        data.writeInt(kind)
        data.writeFraction(frame ?: RectF(display))
        data.writeInt(if (caret == null) 0 else 1)
        data.writeFraction(caret ?: RectF())
        try {
            to.transact(KeyboardWire.FOCUS, data, null, IBinder.FLAG_ONEWAY)
        } catch (e: RemoteException) {
            // The host went; its death notice gives the keyboard back.
        }
        data.recycle()
    }

    /**
     * Back to the device's own input method, as nothing types through this one without the host. Switching to one that
     * is no longer enabled throws, which here would crash the keyboard the system keeps binding again.
     */
    private fun giveBack() {
        val previous = preferences(this).getString(KeyboardWire.EXTRA_PREVIOUS, null)
        if (getSystemService(InputMethodManager::class.java).enabledInputMethodList.any { it.id == previous }) return switchInputMethod(previous)
        switchToPreviousInputMethod()
    }

    companion object {
        private const val SHELL_UID = 2000
        /**
         * How long an editor gets to say where it is before focus goes out without its frame. Also keeps from the phone the
         * keyboard the system shows and hides again at once, as it does on a window without an editor after one closes.
         */
        private const val FRAME_WAIT_MS = 300L
        /** Moving from one editor to the next finishes the first before starting the second, which should not reach the phone as a leave. */
        private const val LEAVE_WAIT_MS = 150L
        private val MAIN = Handler(Looper.getMainLooper())

        /** The host's binder while it is linked; main thread only. */
        private var linked: IBinder? = null
        @Volatile private var running: RemoteKeyboard? = null

        /** What the host calls, on a binder thread. The work goes to the main thread in the order it came. */
        private val ENDPOINT = object : Binder() {
            override fun onTransact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean {
                if (code !in KeyboardWire.TEXT..KeyboardWire.LEAVE) return super.onTransact(code, data, reply, flags)
                if (getCallingUid() != SHELL_UID) return false
                if (code == KeyboardWire.LEAVE) {
                    running?.let { MAIN.post { it.requestHideSelf(0) } }
                    return true
                }
                // The reply tells whether the editor took it; the host injects key presses otherwise.
                val keyboard = running?.takeIf { it.typing }
                if (code == KeyboardWire.TEXT) {
                    val text = data.readString()
                    keyboard?.let { MAIN.post { it.currentInputConnection?.commitText(text, 1) } }
                }
                if (code == KeyboardWire.KEY) {
                    val action = data.readInt()
                    val keyCode = data.readInt()
                    val meta = data.readInt()
                    keyboard?.let {
                        MAIN.post {
                            val now = SystemClock.uptimeMillis()
                            val keyFlags = KeyEvent.FLAG_SOFT_KEYBOARD or KeyEvent.FLAG_KEEP_TOUCH_MODE
                            it.currentInputConnection?.sendKeyEvent(KeyEvent(now, now, action, keyCode, 0, meta, KeyCharacterMap.VIRTUAL_KEYBOARD, 0, keyFlags))
                        }
                    }
                }
                reply?.writeInt(if (keyboard == null) 0 else 1)
                return true
            }
        }

        /** The host hands over its binder at the start of each session; on the main thread. Throws if the host went. */
        fun link(context: Context, to: IBinder, previous: String?) {
            preferences(context).edit().putString(KeyboardWire.EXTRA_PREVIOUS, previous).apply()
            if (linked != to) {
                to.linkToDeath({ MAIN.post { hostDied(to) } }, 0)
                linked = to
            }
            val data = Parcel.obtain()
            data.writeStrongBinder(ENDPOINT)
            to.transact(KeyboardWire.READY, data, null, IBinder.FLAG_ONEWAY)
            data.recycle()
        }

        private fun hostDied(gone: IBinder) {
            if (linked != gone) return
            linked = null
            running?.giveBack()
        }

        private fun preferences(context: Context) =
            context.createDeviceProtectedStorageContext().getSharedPreferences("link", MODE_PRIVATE)
    }
}

/** Where the host's platform child hands the input method its binder, before it switches the device over. */
class HostLink : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val host = intent.extras?.getBinder(KeyboardWire.EXTRA_HOST) ?: return
        try {
            RemoteKeyboard.link(context, host, intent.getStringExtra(KeyboardWire.EXTRA_PREVIOUS))
        } catch (e: RemoteException) {
            // The host went before it heard back; the next session links again.
        }
    }
}
