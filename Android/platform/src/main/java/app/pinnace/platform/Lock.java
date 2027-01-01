package app.pinnace.platform;

import android.content.Context;
import android.os.Bundle;
import android.os.SystemClock;
import android.os.UserManager;
import android.view.KeyEvent;

import java.lang.reflect.Method;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/**
 * The keyguard, which is the built-in display's: whether it is up, putting it up, checking the screen-lock credential,
 * and entering it into the bouncer.
 */
final class Lock {
    /**
     * How {@link #state} tells that the keyguard asks for a fingerprint: SystemUI puts this window up in place of the
     * bouncer when the sensor is under the display and listening. The name is a constant in SystemUI's code, the same in
     * every language, as a Pixel on Android 17 has it.
     */
    private static final String FINGERPRINT_PROMPT = "focus on DeviceEntryView";

    private final Input input;
    private final Power power;
    private final SystemPages pages;
    private final UserManager users;
    private final Object windows;
    private final Method isKeyguardLocked;
    private final Method lockNow;

    Lock(Context shell, Input input, Power power) throws Exception {
        this.input = input;
        this.power = power;
        pages = new SystemPages(input);
        users = shell.getSystemService(UserManager.class);
        windows = Platform.service("window", "android.view.IWindowManager");
        isKeyguardLocked = windows.getClass().getMethod("isKeyguardLocked");
        lockNow = windows.getClass().getMethod("lockNow", Bundle.class);
    }

    boolean isLocked() throws Exception {
        return (Boolean) isKeyguardLocked.invoke(windows);
    }

    /**
     * Whose screen-lock credential unlocks the device: {@code [u8 credential][name]}, the credential's bits saying that
     * it is a pattern (1) and that the device has none (2). The name is the one in the system's settings, or the
     * system's own word for the owner, in its language, where none is set.
     */
    byte[] owner() {
        byte[] name = users.getUserName().getBytes(StandardCharsets.UTF_8);
        String type = credentialType();
        int credential = (type.equalsIgnoreCase("pattern") ? 1 : 0) | (type.equalsIgnoreCase("none") ? 2 : 0);
        return ByteBuffer.allocate(1 + name.length).put((byte) credential).put(name).array();
    }

    /** Whether the screen-lock credential is a pattern, which is drawn, not typed. */
    static boolean isPattern() {
        return credentialType().equalsIgnoreCase("pattern");
    }

    /** Whether the device has no screen-lock credential, so that a swipe unlocks it. */
    static boolean hasNoCredential() {
        return credentialType().equalsIgnoreCase("none");
    }

    /** The kind of the screen-lock credential, in the system's own word for it. */
    private static String credentialType() {
        String dump = Platform.shell("dumpsys", "lock_settings");
        // The first is the device's owner's; a work profile's may follow.
        return dump == null ? "?" : found(dump, "CredentialType: (\\w+)");
    }

    /**
     * Locks the device and waits for its lock screen, a second at most. Sleep alone doesn't lock at once: the device's
     * settings can put the lock off for up to half an hour after the screen goes dark, and whoever wakes it in that time
     * finds it unlocked.
     */
    void lock() throws Exception {
        lockNow.invoke(windows, (Object) null);
        for (long until = SystemClock.uptimeMillis() + 1_000; !isLocked() && SystemClock.uptimeMillis() < until; ) {
            Thread.sleep(50);
        }
    }

    /**
     * Checks the screen-lock credential. A wrong one counts toward the lock screen's cooldown as one typed there would,
     * and during a cooldown even the right one is refused. The empty one is the credential of a device that has none,
     * and isn't checked on one that has. The host waits on the answer, so this never throws.
     */
    boolean verify(String password) {
        if (password.isEmpty()) {
            return hasNoCredential();
        }
        try {
            // TODO: the credential is on this process's argv, which other shell-user processes can read; call
            // ILockSettings.verifyCredential over binder instead.
            Process process = new ProcessBuilder("cmd", "lock_settings", "verify", "--old", password)
                    .redirectErrorStream(true)
                    .start();
            // The output can repeat the credential, so it is never logged.
            String output = Platform.readAll(process.getInputStream());
            int status = process.waitFor();
            if (status != 0) {
                Platform.log(output.contains("throttled") ? "Credential check throttled" : "Credential check failed, status " + status);
            }
            return status == 0;
        } catch (Exception error) {
            Platform.fail("verify", error);
            return false;
        }
    }

    /** Wakes the screen, raises the bouncer and types the credential into it, or draws it where it is a pattern. */
    void unlock(String password) throws Exception {
        Platform.log("Unlocking, with " + state());
        input.press(KeyEvent.KEYCODE_WAKEUP, Screen.BUILT_IN);
        Platform.shell("cmd", "window", "dismiss-keyguard");
        // The bouncer animates in; keys sent before it is up are lost. Reading the state takes the rest of 0.9 s.
        Thread.sleep(850);
        if (!isLocked()) {
            // No bouncer came up, as on a device without a credential: the Enter would go to the app in front.
            Platform.log("Unlocked without the credential");
            return;
        }
        String state = state();
        if (state.contains(FINGERPRINT_PROMPT)) {
            // Up in the bouncer's place, it takes the keys and does nothing with them. A tap beside its icon, which is
            // low on the screen, asks for the bouncer.
            Platform.log("Tapping past the fingerprint prompt, with " + state);
            input.pointer(0.5f, 0.2f, 1);
            input.pointer(0.5f, 0.2f, 0);
            Thread.sleep(850);
            state = state();
        }
        boolean pattern = isPattern();
        Platform.log((pattern ? "Drawing" : "Typing") + " the credential, with " + state);
        // The device lit its screen as it woke. Where the cover couldn't be put over it, it goes dark again before the
        // credential is entered where someone at it could see.
        power.darken();
        if (pattern) {
            boolean drawn = pages.draw(password, Screen.BUILT_IN);
            pages.disconnect();
            if (!drawn) {
                Platform.log("The lock screen shows nothing to draw a pattern on");
                return;
            }
        } else {
            // Injected like the Enter after it, so the two cannot pass each other.
            input.type(password, Screen.BUILT_IN);
            input.press(KeyEvent.KEYCODE_ENTER, Screen.BUILT_IN);
        }
        // Beside the commands, which the phone's input comes as.
        new Thread(this::logOutcome, "unlocked").start();
    }

    /** Logs whether the credential just entered unlocked the device, within 5 seconds. */
    private void logOutcome() {
        try {
            long entered = SystemClock.uptimeMillis();
            while (isLocked()) {
                if (SystemClock.uptimeMillis() - entered >= 5_000) {
                    Platform.log("Still locked 5 s after the credential was entered, with " + state());
                    return;
                }
                Thread.sleep(50);
            }
            Platform.log("Unlocked " + (SystemClock.uptimeMillis() - entered) + " ms after the credential was entered");
        } catch (Exception error) {
            Platform.fail("unlock", error);
        }
    }

    /**
     * The lock screen as the window manager has it, for the log. Its window is the shade's, whose flags change as the
     * bouncer comes up. The window with the focus is named only when it is the system's, not an app's.
     */
    private static String state() {
        String dump = Platform.shell("dumpsys", "window");
        if (dump == null) {
            return "the windows unknown";
        }
        return "keyguard showing " + found(dump, "\\bshowing=(\\w+)")
                + ", " + found(dump, "\\binteractiveState=(\\w+)")
                + ", focus on " + found(dump, "mCurrentFocus=Window\\{\\S+ u\\d+ ([^/}]+)\\}")
                + ", shade " + found(dump, "(?s)NotificationShade\\}:\n.*?\\bfl=([^\n]*)");
    }

    private static String found(String text, String pattern) {
        Matcher matcher = Pattern.compile(pattern).matcher(text);
        return matcher.find() ? matcher.group(1) : "?";
    }
}
