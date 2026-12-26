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
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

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
    static final byte ORIENT = 0x0D;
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

    static final byte VERIFY = 0x20;
    static final byte PREVIEW = 0x21;
    static final byte LAUNCHER = 0x22;
    static final byte ICON = 0x23;
    static final byte THUMBNAIL = 0x24;
    static final byte OPEN = 0x25;
    static final byte SHOW = 0x26;
    static final byte CLOSE = 0x27;

    private static DataOutputStream out;

    private final Screen screen;
    private final Keyboard keyboard;
    private final Input input;
    private final Lock lock;
    private final Audio audio;
    private final Clipboard clipboard;
    private final Launcher launcher;
    private final Power power;
    private final ExecutorService asks = Executors.newCachedThreadPool();

    public static void main(String[] args) throws Exception {
        out = new DataOutputStream(new BufferedOutputStream(new FileOutputStream(FileDescriptor.out), 1 << 16));
        // stdout carries messages only, so whatever the framework prints goes to the log instead.
        System.setOut(System.err);
        Looper.prepareMainLooper();
        Platform platform = new Platform(ShellContext.create());
        // However the child ends, the device gets its own screen, rotation and keyboard back. The host gone shows
        // first as a picture that can't be written, more often than as the end of its commands.
        Runtime.getRuntime().addShutdownHook(new Thread(() -> {
            platform.power.release();
            platform.screen.restoreRotation();
            platform.keyboard.finish();
        }, "restore"));
        new Thread(platform::watch, "watch").start();
        new Thread(platform.power::follow, "power").start();
        new Thread(platform::read, "commands").start();
        Looper.loop();
    }

    private Platform(ShellContext shell) throws Exception {
        screen = new Screen();
        keyboard = new Keyboard();
        input = new Input(screen, keyboard);
        power = new Power(new Cover(screen, shell));
        lock = new Lock(input, power);
        audio = new Audio(shell);
        clipboard = new Clipboard(shell);
        launcher = new Launcher(shell);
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
     * Reports the display's size, with whether HEVC encodes it, and the keyguard whenever either changes; when the
     * display turns, the encoder starts again at its new size. The host is no use without them, so a failure here
     * ends the process.
     */
    private void watch() {
        int[] shown = null;
        int locked = -1;
        try {
            while (true) {
                int[] size = screen.videoSize();
                if (!Arrays.equals(size, shown)) {
                    boolean turned = shown != null;
                    shown = size;
                    byte hevc = (byte) (Screen.encodesHevc(size) ? 1 : 0);
                    send(DISPLAY, ByteBuffer.allocate(9).putInt(size[0]).putInt(size[1]).put(hevc).array());
                    if (turned) {
                        screen.restart();
                    }
                }
                int now = lock.isLocked() ? 1 : 0;
                if (now != locked) {
                    locked = now;
                    send(LOCK, new byte[] {(byte) now});
                }
                Thread.sleep(500);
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
                screen.start(body.get() != 0, body.getInt(), body.getInt());
                keyboard.start();
                return;
            case STOP:
                screen.stop();
                screen.restoreRotation();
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
            case ORIENT:
                screen.orient(body.get() != 0);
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
                input.press(KeyEvent.KEYCODE_WAKEUP);
                power.hint(body.get());
                return;
            case LOCK_NOW:
                lock.lock();
                return;
            default:
                throw new IllegalArgumentException("unknown kind");
        }
    }

    /** A key by its X11 keysym. A few of a device's own are no key on Android, but something done as they go down. */
    private void key(int keysym, boolean down) throws Exception {
        switch (keysym) {
            case 0x1008ff2d: // XF86ScreenSaver
                if (down) {
                    lock.lock();
                }
                return;
            case 0x100811bc: // XF86NotificationCenter
                if (down) {
                    shell("cmd", "statusbar", "expand-notifications");
                }
                return;
            case 0x10081243: // XF86ControlPanel
                if (down) {
                    shell("cmd", "statusbar", "expand-settings");
                }
                return;
            default:
                input.key(keysym, down);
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
                    return screen.preview();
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
