package app.pinnace.platform;

import android.os.Bundle;
import android.os.SystemClock;
import android.view.KeyEvent;

import java.lang.reflect.Method;

/** The keyguard: whether it is up, putting it up, checking the screen-lock credential, and typing it into the bouncer. */
final class Lock {
    private final Input input;
    private final Power power;
    private final Object windows;
    private final Method isKeyguardLocked;
    private final Method lockNow;

    Lock(Input input, Power power) throws Exception {
        this.input = input;
        this.power = power;
        windows = Platform.service("window", "android.view.IWindowManager");
        isKeyguardLocked = windows.getClass().getMethod("isKeyguardLocked");
        lockNow = windows.getClass().getMethod("lockNow", Bundle.class);
    }

    boolean isLocked() throws Exception {
        return (Boolean) isKeyguardLocked.invoke(windows);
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
     * and during a cooldown even the right one is refused. The host waits on the answer, so this never throws.
     */
    boolean verify(String password) {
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

    /** Wakes the screen, raises the bouncer and types the credential into it. The bouncer is secure, so this cannot see it. */
    void unlock(String password) throws Exception {
        input.press(KeyEvent.KEYCODE_WAKEUP);
        Platform.shell("cmd", "window", "dismiss-keyguard");
        // The bouncer animates in; keys sent before it is up are lost.
        Thread.sleep(900);
        // The device lit its screen as it woke. Where the cover couldn't be put over it, it goes dark again before the
        // credential is typed where someone at it could see.
        power.darken();
        // Injected like the Enter after it, so the two cannot pass each other.
        input.inject(password);
        input.press(KeyEvent.KEYCODE_ENTER);
    }
}
