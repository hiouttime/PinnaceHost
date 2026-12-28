package app.pinnace.platform;

import android.graphics.Bitmap;
import android.os.IBinder;
import android.os.Looper;
import android.view.KeyEvent;

import java.io.BufferedInputStream;
import java.io.BufferedOutputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.FileDescriptor;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.lang.reflect.InvocationTargetException;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.Optional;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;

/**
 * The platform half of the Android host. The Rust host starts it with app_process as the shell user and talks to it
 * over stdin and stdout, each message {@code [u32 length][u8 kind][body]} with the length counting the kind byte.
 * Commands are done in order as they come; asks, from {@link #VERIFY} on, carry a {@code u32} id the {@link #REPLY}
 * answers with, and run alongside them, an empty reply saying the ask failed.
 */
public final class Platform {
    static final byte START = 0x01;
    static final byte STOP = 0x02;
    static final byte KEYFRAME = 0x03;
    static final byte BITRATE = 0x04;
    static final byte POINTER = 0x05;
    static final byte SCROLL = 0x06;
    static final byte MAGNIFY = 0x07;
    static final byte KEY = 0x08;
    static final byte TEXT = 0x09;
    static final byte LEAVE = 0x0A;
    static final byte UNLOCK = 0x0B;
    static final byte AUDIO = 0x0C;
    static final byte FIT = 0x0D;
    static final byte CLIPBOARD = 0x0E;
    static final byte KEEP = 0x0F;
    static final byte SLEEP = 0x10;
    static final byte HINT = 0x19;
    static final byte LOCK_NOW = 0x1A;
    static final byte PAUSE = 0x1B;
    static final byte TOUCH = 0x1C;
    static final byte LIFT = 0x1D;

    static final byte DISPLAY = 0x11;
    static final byte PICTURE = 0x12;
    static final byte LOCK = 0x13;
    static final byte REPLY = 0x14;
    static final byte FAILED = 0x15;
    static final byte TEXT_INPUT = 0x16;
    static final byte SOUND = 0x17;
    static final byte COPIED = 0x18;
    static final byte FRONT = 0x1E;
    static final byte PROMPT = 0x1F;
    static final byte VIBRATING = 0x2B;
    static final byte NETWORKS = 0x30;

    static final byte VERIFY = 0x20;
    static final byte PREVIEW = 0x21;
    static final byte LAUNCHER = 0x22;
    static final byte ICON = 0x23;
    static final byte THUMBNAIL = 0x24;
    static final byte OPEN = 0x25;
    static final byte SHOW = 0x26;
    static final byte CLOSE = 0x27;
    static final byte APP_INFO = 0x28;
    static final byte ANSWER_PROMPT = 0x29;
    static final byte VIBRATIONS = 0x2A;
    static final byte OWNER = 0x2C;
    static final byte SHORTCUTS = 0x2D;
    static final byte OPEN_SHORTCUT = 0x2E;
    static final byte SETTLED = 0x2F;

    private static DataOutputStream out;

    private final Screen screen;
    private final Keyboard keyboard;
    private final Input input;
    private final Lock lock;
    private final Prompt prompt;
    private final Audio audio;
    private final Clipboard clipboard;
    private final Launcher launcher;
    private final Power power;
    private final Vibration vibration;
    private final ExecutorService asks = Executors.newCachedThreadPool();
    /** Looks {@link #watch} takes at once, each counted down when it is done. */
    private final BlockingQueue<CountDownLatch> looks = new LinkedBlockingQueue<>();
    /** Whether a client watches the screen. */
    private volatile boolean streaming;

    public static void main(String[] args) throws Exception {
        out = new DataOutputStream(new BufferedOutputStream(new FileOutputStream(FileDescriptor.out), 1 << 16));
        // stdout carries messages only, so whatever the framework prints goes to the log instead.
        System.setOut(System.err);
        Looper.prepareMainLooper();
        Platform platform = new Platform(ShellContext.create());
        // However the child ends, the device gets its own screen, resolution, rotation and keyboard back. The host gone
        // shows first as a picture that can't be written, more often than as the end of its commands.
        Runtime.getRuntime().addShutdownHook(new Thread(() -> {
            platform.power.release();
            platform.keyboard.finish();
            try {
                platform.screen.restore();
            } catch (Exception error) {
                fail("restore", error);
            }
        }, "restore"));
        // A child that was killed didn't get to it.
        platform.screen.restore();
        new Thread(platform::watch, "watch").start();
        new Thread(platform.power::follow, "power").start();
        new Thread(platform::read, "commands").start();
        Looper.loop();
    }

    private Platform(ShellContext shell) throws Exception {
        screen = new Screen(shell);
        keyboard = new Keyboard();
        input = new Input(screen, keyboard);
        power = new Power(new Cover(screen, shell));
        lock = new Lock(shell, input, power);
        audio = new Audio(shell);
        clipboard = new Clipboard(shell);
        launcher = new Launcher(shell, screen);
        prompt = new Prompt(input, screen, launcher);
        vibration = new Vibration();
        new Networks(shell);
    }

    static Object service(String name, String type) throws Exception {
        IBinder binder = (IBinder) Class.forName("android.os.ServiceManager").getMethod("getService", String.class).invoke(null, name);
        return Class.forName(type + "$Stub").getMethod("asInterface", IBinder.class).invoke(null, binder);
    }

    static void picture(boolean keyframe, boolean hevc, byte[] annexb) {
        send(PICTURE, new byte[] {(byte) (keyframe ? 1 : 0), (byte) (hevc ? 1 : 0)}, annexb);
    }

    /** 16-bit stereo at 48 kHz, little-endian and interleaved. */
    static void sound(byte[] pcm) {
        send(SOUND, pcm);
    }

    static void copied(String text) {
        send(COPIED, text.getBytes(StandardCharsets.UTF_8));
    }

    static void vibrating(boolean on) {
        send(VIBRATING, yes(on));
    }

    /** A line for each physical network: its handle, a space and its interface. */
    static void networks(String list) {
        send(NETWORKS, list.getBytes(StandardCharsets.UTF_8));
    }

    static void fail(String what, Exception error) {
        Throwable cause = error instanceof InvocationTargetException ? error.getCause() : error;
        cause.printStackTrace();
        send(FAILED, (what + ": " + cause).getBytes(StandardCharsets.UTF_8));
    }

    /** {@code [u8 kind: 0 left, 1 focused, 2 moved][f32 x, y, width, height][u8 has caret][f32 caret]}, fractions of the display. */
    static void textInput(byte[] body) {
        send(TEXT_INPUT, body);
    }

    static void log(String message) {
        System.err.println("platform: " + message);
    }

    /** Runs a command as this process's user: its output, trimmed, or null when it fails. */
    static String shell(String... command) {
        try {
            Process process = new ProcessBuilder(command).redirectErrorStream(true).start();
            String output = readAll(process.getInputStream()).trim();
            if (process.waitFor() != 0) {
                log(String.join(" ", command) + " failed: " + output);
                return null;
            }
            return output;
        } catch (IOException | InterruptedException error) {
            log(String.join(" ", command) + " failed: " + error);
            return null;
        }
    }

    static String readAll(InputStream stream) throws IOException {
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        byte[] chunk = new byte[4096];
        for (int read = stream.read(chunk); read >= 0; read = stream.read(chunk)) {
            bytes.write(chunk, 0, read);
        }
        return bytes.toString("UTF-8");
    }

    static byte[] compress(Bitmap bitmap, Bitmap.CompressFormat format, int quality) {
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        bitmap.compress(format, quality, bytes);
        return bytes.toByteArray();
    }

    private static synchronized void send(byte kind, byte[]... parts) {
        int length = 1;
        for (byte[] part : parts) {
            length += part.length;
        }
        try {
            out.writeInt(length);
            out.writeByte(kind);
            for (byte[] part : parts) {
                out.write(part);
            }
            out.flush();
        } catch (IOException gone) {
            System.exit(0);
        }
    }

    /**
     * Reports the size the display is encoded at, with whether HEVC encodes it and its percentage of the display's own,
     * the keyguard, the app in front and the prompt for the device's owner whenever one changes; when the display's
     * size does, or another takes its place, the encoder starts again on what is there now. The host is no use without
     * them, so a failure here ends the process.
     */
    private void watch() {
        int display = Screen.BUILT_IN;
        int focused = Screen.BUILT_IN;
        int[] shown = null;
        int locked = -1;
        // None yet: the first look always reports, the home screen too.
        Optional<String> front = null;
        int rotationLooks = 0;
        Optional<String> asked = Optional.empty();
        CountDownLatch look = null;
        try {
            while (true) {
                int now = lock.isLocked() ? 1 : 0;
                int seen = screen.follow(now == 1);
                if (seen != display) {
                    // What the device is used for goes on there.
                    launcher.carry(Screen.BUILT_IN, seen);
                    display = seen;
                    shown = null;
                    // The notifications open on the display the system saw the focus move to, and a new one has it from
                    // the start. So it moves there at the next look: at once, the system would take the two for none.
                    launcher.focus(Screen.BUILT_IN);
                    focused = Screen.BUILT_IN;
                } else if (display != focused) {
                    launcher.focus(display);
                    focused = display;
                }
                Optional<String> app = launcher.front();
                if (!app.equals(front)) {
                    front = app;
                    send(FRONT, app.map(launcher::describe).orElse(new byte[4]));
                    // The system may put its rotation back only after the app is in front.
                    rotationLooks = 2;
                }
                if (rotationLooks > 0) {
                    rotationLooks--;
                    if (screen.holdRotation()) {
                        // Before the size is looked at, so the encoder doesn't start again for the way the app came up.
                        Thread.sleep(500);
                        continue;
                    }
                }
                int[] own = screen.logicalSize();
                if (!Arrays.equals(own, shown)) {
                    shown = own;
                    int[] size = screen.videoSize();
                    byte hevc = (byte) (Screen.encodesHevc(size) ? 1 : 0);
                    byte percent = (byte) Math.round(100f * size[0] / own[0]);
                    send(DISPLAY, ByteBuffer.allocate(10).putInt(size[0]).putInt(size[1]).put(hevc).put(percent).array());
                    screen.restart();
                }
                if (now != locked) {
                    locked = now;
                    send(LOCK, yes(now == 1), lock.owner());
                }
                Optional<String> asking = prompt.look(streaming && now == 0);
                if (!asking.equals(asked)) {
                    asked = asking;
                    send(PROMPT, yes(asked.isPresent()), yes(asked.isPresent() && Lock.isPattern()), asked.orElse("").getBytes(StandardCharsets.UTF_8));
                }
                if (look != null) {
                    look.countDown();
                }
                look = looks.poll(500, TimeUnit.MILLISECONDS);
            }
        } catch (Exception error) {
            fail("watch", error);
            System.exit(1);
        }
    }

    private void read() {
        DataInputStream in = new DataInputStream(new BufferedInputStream(System.in));
        while (true) {
            byte kind;
            byte[] body;
            try {
                int length = in.readInt();
                kind = in.readByte();
                body = new byte[length - 1];
                in.readFully(body);
            } catch (IOException gone) {
                System.exit(0);
                return;
            }
            if (kind >= VERIFY) {
                asks.execute(() -> answer(kind, ByteBuffer.wrap(body)));
                continue;
            }
            try {
                handle(kind, ByteBuffer.wrap(body));
            } catch (Exception error) {
                fail("command " + kind, error);
            }
        }
    }

    private void handle(byte kind, ByteBuffer body) throws Exception {
        switch (kind) {
            case START:
                streaming = true;
                screen.start(body.get() != 0, body.getInt(), body.getInt(), body.get());
                keyboard.start();
                return;
            case STOP:
                streaming = false;
                screen.stop();
                // The app in front is there again when the next client comes, also after a lost connection.
                launcher.carry(screen.shown(), Screen.BUILT_IN);
                screen.restore();
                keyboard.stop();
                return;
            case KEYFRAME:
                screen.keyframe();
                return;
            case PAUSE:
                screen.pause(body.get() != 0);
                return;
            case BITRATE:
                screen.bitrate(body.getInt());
                return;
            case POINTER:
                input.pointer(body.getFloat(), body.getFloat(), body.get());
                return;
            case TOUCH:
                input.finger(body.getFloat(), body.getFloat(), body.get() & 0xff, body.get());
                return;
            case LIFT:
                input.lift();
                return;
            case SCROLL:
                input.scroll(body.getFloat(), body.getFloat(), body.getFloat(), body.getFloat(), body.get());
                return;
            case MAGNIFY:
                input.magnify(body.getFloat(), body.getFloat(), body.getFloat(), body.get());
                return;
            case KEY:
                key(body.getInt(), body.get() != 0);
                return;
            case TEXT:
                input.text(utf8(body));
                return;
            case LEAVE:
                keyboard.leave();
                return;
            case UNLOCK:
                lock.unlock(utf8(body));
                return;
            case AUDIO:
                audio.set(body.get() != 0);
                return;
            case FIT:
                if (body.remaining() > Float.BYTES) {
                    screen.fit(body.getFloat(), body.getFloat(), body.getFloat());
                    return;
                }
                launcher.carry(screen.shown(), Screen.BUILT_IN);
                if (body.hasRemaining()) {
                    screen.fit(body.getFloat());
                } else {
                    screen.restore();
                }
                return;
            case CLIPBOARD:
                clipboard.put(utf8(body));
                return;
            case KEEP:
                power.keep(body.get() != 0, body.get());
                return;
            case SLEEP:
                lock.lock();
                power.sleep();
                return;
            case HINT:
                // The touch or press that asks for it was kept from the system, which would have woken the device.
                input.press(KeyEvent.KEYCODE_WAKEUP, Screen.BUILT_IN);
                power.hint(body.get());
                return;
            case LOCK_NOW:
                lock.lock();
                return;
            default:
                throw new IllegalArgumentException("unknown kind");
        }
    }

    private void key(int keysym, boolean down) throws Exception {
        Act act = act(keysym);
        if (act == null) {
            input.key(keysym, down);
            return;
        }
        if (down) {
            act.run();
        }
    }

    private interface Act {
        void run() throws Exception;
    }

    /** What is done as a key goes down, by its X11 keysym, for the few that are no key on Android; null for any other. */
    private Act act(int keysym) {
        int display = screen.shown();
        boolean tablet = display != Screen.BUILT_IN;
        return switch (keysym) {
            // Escape, which clients cancel a prompt with.
            case 0xff1b -> prompt.isShown() ? prompt::cancel : null;
            // XF86HomePage
            case 0x1008ff18 -> tablet ? launcher::goHome : null;
            // XF86NotificationCenter and XF86ControlPanel. The command opens the built-in display's; the shortcut, that
            // of the display in focus.
            case 0x100811bc -> tablet
                    ? () -> input.shortcut(KeyEvent.KEYCODE_N, display)
                    : () -> shell("cmd", "statusbar", "expand-notifications");
            case 0x10081243 -> tablet
                    ? () -> input.shortcut(KeyEvent.KEYCODE_Q, display)
                    : () -> shell("cmd", "statusbar", "expand-settings");
            // Print. Past the focused editor, which would keep it.
            case 0xff61 -> tablet
                    ? () -> asks.execute(this::screenshot)
                    : () -> input.press(KeyEvent.KEYCODE_SYSRQ, Screen.BUILT_IN);
            default -> null;
        };
    }

    private void screenshot() {
        try {
            screen.screenshot();
        } catch (Exception error) {
            fail("screenshot", error);
        }
    }

    private void answer(byte kind, ByteBuffer body) {
        int id = body.getInt();
        send(REPLY, ByteBuffer.allocate(4).putInt(id).array(), reply(kind, body));
    }

    private byte[] reply(byte kind, ByteBuffer body) {
        try {
            switch (kind) {
                case VERIFY:
                    return yes(lock.verify(utf8(body)));
                case PREVIEW:
                    return lock.isLocked() ? screen.wallpaper() : screen.preview();
                case LAUNCHER:
                    return launcher.contents(screen.logicalSize());
                case ICON:
                    return launcher.icon(utf8(body));
                case THUMBNAIL:
                    return launcher.thumbnail(body.getInt());
                case OPEN:
                    return launcher.open(utf8(body));
                case SHOW:
                    return yes(launcher.show(body.getInt()));
                case CLOSE:
                    // Without a task, the one in front.
                    return yes(body.hasRemaining() ? launcher.close(body.getInt()) : launcher.closeFront());
                case APP_INFO:
                    return launcher.appInfo();
                case ANSWER_PROMPT:
                    return yes(prompt.answer(utf8(body)));
                case VIBRATIONS:
                    return vibration.dump().getBytes(StandardCharsets.UTF_8);
                case OWNER:
                    return lock.owner();
                case SHORTCUTS:
                    return launcher.shortcuts(body.getInt());
                case OPEN_SHORTCUT:
                    return launcher.openShortcut(utf8(body));
                case SETTLED:
                    // After the look the host has the display's size, and what was in front is on it.
                    CountDownLatch look = new CountDownLatch(1);
                    looks.add(look);
                    look.await();
                    launcher.awaitDrawn();
                    return yes(true);
                default:
                    throw new IllegalArgumentException("unknown kind");
            }
        } catch (Exception error) {
            fail("ask " + kind, error);
            return new byte[0];
        }
    }

    private static byte[] yes(boolean yes) {
        return new byte[] {(byte) (yes ? 1 : 0)};
    }

    private static String utf8(ByteBuffer body) {
        return new String(body.array(), body.position(), body.remaining(), StandardCharsets.UTF_8);
    }
}
