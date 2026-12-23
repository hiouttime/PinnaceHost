package app.pinnace.platform;

import android.view.KeyEvent;

import java.lang.reflect.Method;

/** The keyguard: whether it is up, checking the screen-lock credential, and typing it into the bouncer. */
final class Lock {
    private final Input input;
    private final Power power;
    private final Object windows;
    private final Method isKeyguardLocked;

    Lock(Input input, Power power) throws Exception {
        this.input = input;
        this.power = power;
        windows = Platform.service("window", "android.view.IWindowManager");
        isKeyguardLocked = windows.getClass().getMethod("isKeyguardLocked");
    }

    boolean isLocked() throws Exception {
        return (Boolean) isKeyguardLocked.invoke(windows);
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
        // The device lit its screen as it woke: dark again before the credential goes where someone at it could see.
        power.darken();
        // Injected like the Enter after it, so the two cannot pass each other.
        input.inject(password);
        input.press(KeyEvent.KEYCODE_ENTER);
    }
}
