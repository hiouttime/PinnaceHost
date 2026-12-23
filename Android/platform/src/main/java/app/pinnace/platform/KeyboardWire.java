package app.pinnace.platform;

import android.os.IBinder;

/**
 * What the host's platform child and Pinnace's input method say to each other. The child hands the input method its
 * binder in a broadcast; the input method answers {@link #READY} with its own, and from then on they call each other.
 * The platform child and the input method run from the same APK in different processes, so the app uses this class too.
 */
public final class KeyboardWire {
    public static final String PACKAGE = "app.pinnace.host";
    public static final String INPUT_METHOD = PACKAGE + "/.RemoteKeyboard";
    public static final String RECEIVER = PACKAGE + ".HostLink";
    public static final String EXTRA_HOST = "host";
    /** The input method the device had before the session, which the input method goes back to if the host dies. */
    public static final String EXTRA_PREVIOUS = "previous";

    /** Input method → host, one way: {@code [binder]}. */
    public static final int READY = IBinder.FIRST_CALL_TRANSACTION;
    /** Input method → host, one way: {@code [int kind][4 floats frame][int has caret][4 floats caret]}, fractions of the display. */
    public static final int FOCUS = IBinder.FIRST_CALL_TRANSACTION + 1;
    /** Host → input method: {@code [string]}, answered {@code [int]} 1 when an editor takes it. */
    public static final int TEXT = IBinder.FIRST_CALL_TRANSACTION + 10;
    /** Host → input method: {@code [int action][int key code][int meta state]}, answered as {@link #TEXT}. */
    public static final int KEY = IBinder.FIRST_CALL_TRANSACTION + 11;
    /** Host → input method: puts the keyboard away, which leaves the editor. */
    public static final int LEAVE = IBinder.FIRST_CALL_TRANSACTION + 12;

    public static final int LEFT = 0;
    public static final int FOCUSED = 1;
    public static final int MOVED = 2;

    private KeyboardWire() {}
}
