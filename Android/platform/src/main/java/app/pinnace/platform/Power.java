package app.pinnace.platform;

import android.os.IBinder;
import android.os.SystemClock;
import android.system.Os;
import android.view.SurfaceControl;

import java.lang.reflect.Method;

/**
 * Keeps the device awake while phones are there, and its own screen dark while they cover it. Only the panel goes
 * dark, as with scrcpy's {@code --turn-screen-off}: the display is still composed, so its picture is still captured,
 * and the phones' touches still reach it. The {@link Cover} lies over the picture meanwhile, so the panel can be lit for
 * a few seconds to tell whoever is at the device why it is dark. The system doesn't know, and lights the panel again
 * whenever the device wakes, so {@link #follow} darkens it again.
 */
final class Power {
    // SurfaceControl's power modes.
    private static final int OFF = 0;
    private static final int NORMAL = 2;
    private static final int DEFAULT_DISPLAY = 0;
    private static final int USER_ACTIVITY_EVENT_OTHER = 0;
    private static final int GO_TO_SLEEP_REASON_APPLICATION = 0;
    /** Well within the shortest screen timeout, 15 seconds. */
    private static final long POKE_EVERY = 4_000;
    private static final long FOLLOW_EVERY = 500;
    /** How long the panel stays lit with the cover's words. */
    private static final long LIT = 5_000;

    private final Cover cover;
    private final Object manager;
    private final Method isDisplayInteractive;
    private final Method userActivity;
    private final Method goToSleep;
    private final Method displayIds;
    private final Method displayToken;
    private final Method setDisplayPowerMode;
    private volatile boolean awake;
    /** How the screen is covered, one of {@link Cover}'s. */
    private int state = Cover.OPEN;
    private long litUntil;

    Power(Cover cover) throws Exception {
        this.cover = cover;
        manager = Platform.service("power", "android.os.IPowerManager");
        Class<?> type = manager.getClass();
        isDisplayInteractive = type.getMethod("isDisplayInteractive", int.class);
        userActivity = type.getMethod("userActivity", int.class, long.class, int.class, int.class);
        goToSleep = type.getMethod("goToSleep", long.class, int.class, int.class);
        Class<?> control = displayControl();
        displayIds = control == null ? null : control.getMethod("getPhysicalDisplayIds");
        displayToken = control == null ? null : control.getMethod("getPhysicalDisplayToken", long.class);
        setDisplayPowerMode = SurfaceControl.class.getMethod("setDisplayPowerMode", IBinder.class, int.class);
    }

    /** Keeps the device awake or lets it sleep again, and covers its screen or brings it back in view. */
    synchronized void keep(boolean awake, int state) throws Exception {
        this.awake = awake;
        if (state == this.state) {
            return;
        }
        this.state = state;
        if (state != Cover.OPEN) {
            hint(0);
            return;
        }
        // Asleep it is dark anyway, and lit by waking.
        if (interactive()) {
            panels(NORMAL);
        }
        cover.remove();
    }

    /**
     * Lights the covered screen for a few seconds with the words that say why it is dark, or with the {@code left}
     * seconds of a button's hold.
     */
    synchronized void hint(int left) throws Exception {
        if (state == Cover.OPEN) {
            return;
        }
        boolean shown = cover.show(state, left);
        litUntil = shown ? SystemClock.uptimeMillis() + LIT : 0;
        if (interactive()) {
            panels(shown ? NORMAL : OFF);
        }
    }

    /** Puts the device to sleep. */
    void sleep() throws Exception {
        goToSleep.invoke(manager, SystemClock.uptimeMillis(), GO_TO_SLEEP_REASON_APPLICATION, 0);
    }

    /** Darkens the covered screen, which the device lit as it woke or {@link #hint} did, once its words were up a while. */
    synchronized void darken() throws Exception {
        if (state == Cover.OPEN || !interactive()) {
            return;
        }
        if (SystemClock.uptimeMillis() < litUntil) {
            cover.center();
            return;
        }
        if (litUntil != 0) {
            litUntil = 0;
            cover.hush();
        }
        panels(OFF);
    }

    /** Brings the screen back in view as the host goes, which would leave an awake device looking dead. */
    void release() {
        try {
            keep(false, Cover.OPEN);
        } catch (Exception error) {
            Platform.log("The screen stays dark: " + error);
        }
    }

    /**
     * Tells the device of a user every few seconds while it is kept awake, says why the screen is covered whenever the
     * device wakes, and darkens it again.
     */
    void follow() {
        try {
            long poked = 0;
            boolean on = interactive();
            while (true) {
                long now = SystemClock.uptimeMillis();
                if (awake && now - poked >= POKE_EVERY) {
                    poked = now;
                    userActivity.invoke(manager, DEFAULT_DISPLAY, now, USER_ACTIVITY_EVENT_OTHER, 0);
                }
                boolean was = on;
                on = interactive();
                if (on && !was) {
                    hint(0);
                }
                darken();
                Thread.sleep(FOLLOW_EVERY);
            }
        } catch (Exception error) {
            Platform.fail("power", error);
        }
    }

    private boolean interactive() throws Exception {
        return (Boolean) isDisplayInteractive.invoke(manager, DEFAULT_DISPLAY);
    }

    /** Every built-in screen, a foldable's both. */
    private void panels(int mode) throws Exception {
        if (displayIds == null) {
            return;
        }
        for (long id : (long[]) displayIds.invoke(null)) {
            setDisplayPowerMode.invoke(null, displayToken.invoke(null, id), mode);
        }
    }

    /**
     * The physical displays' tokens are in system_server's own classes since Android 14, loaded here from its class
     * path along with their native library. null where a vendor moved them: the screen stays lit there.
     */
    private static Class<?> displayControl() {
        try {
            ClassLoader servers = (ClassLoader) Class.forName("com.android.internal.os.ClassLoaderFactory")
                    .getDeclaredMethod("createClassLoader", String.class, String.class, String.class, ClassLoader.class,
                            int.class, boolean.class, String.class)
                    .invoke(null, Os.getenv("SYSTEMSERVERCLASSPATH"), null, null, ClassLoader.getSystemClassLoader(), 0,
                            true, null);
            Class<?> control = servers.loadClass("com.android.server.display.DisplayControl");
            Method load = Runtime.class.getDeclaredMethod("loadLibrary0", Class.class, String.class);
            load.setAccessible(true);
            load.invoke(Runtime.getRuntime(), control, "android_servers");
            return control;
        } catch (Exception error) {
            Platform.log("The cover can't darken this device's screen: " + error);
            return null;
        }
    }
}
