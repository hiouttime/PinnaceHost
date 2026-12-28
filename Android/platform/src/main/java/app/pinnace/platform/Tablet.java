package app.pinnace.platform;

import android.content.Context;
import android.graphics.PixelFormat;
import android.graphics.Point;
import android.hardware.display.DisplayManager;
import android.hardware.display.VirtualDisplay;
import android.hardware.display.VirtualDisplayConfig;
import android.media.Image;
import android.media.ImageReader;
import android.os.Handler;
import android.os.Looper;

import java.lang.reflect.Constructor;
import java.lang.reflect.Method;
import java.util.Arrays;
import java.util.Optional;

/**
 * A display beside the device's own, for a client with a tablet's room: apps lay themselves out on it as on a tablet,
 * and it has a home screen of its own, without the system's bars, which clients have buttons for. The device's own
 * display can't be made one instead, as a phone's home screen that is widened to a tablet's and narrowed again has lost
 * icons for good.
 */
final class Tablet {
    /**
     * {@code DisplayManager}'s, most of them hidden: public 0x1, presentation 0x2, only its own content 0x8, takes
     * touches 0x40, turns with its content 0x80, trusted 0x400, no touch sounds 0x2000 and a focus of its own 0x4000.
     * Left out are 0x100, which would end its apps with it, where they go on on the device's own display; 0x200, the
     * system's bars; 0x800, which would have it sleep and wake apart from the device; and 0x1000, which would let its
     * apps be used while the device is locked.
     */
    private static final int FLAGS = 0x64CB;
    private static final int BARS = 0x200;
    /** {@code WindowManager.DISPLAY_IME_POLICY_LOCAL}: the keyboard comes up on it, not on the device's own display. */
    private static final int KEYBOARD_HERE = 0;

    private final Object windows = Platform.service("window", "android.view.IWindowManager");
    private final VirtualDisplay display;
    private ImageReader sink = sink();

    /** A display's size in pixels, and how many of them there are to an inch. */
    record Room(int width, int height, int dpi) {}

    Tablet(Context shell, Room room) throws Exception {
        Constructor<DisplayManager> manager = DisplayManager.class.getDeclaredConstructor(Context.class);
        manager.setAccessible(true);
        // Without the bars a display has no home screen unless it asks for one, which not every Android lets it.
        Optional<Method> home = Arrays.stream(VirtualDisplayConfig.Builder.class.getMethods())
                .filter(method -> method.getName().equals("setHomeSupported"))
                .findFirst();
        VirtualDisplayConfig.Builder config = new VirtualDisplayConfig.Builder("pinnace-tablet", room.width, room.height, room.dpi)
                .setSurface(sink.getSurface())
                .setFlags(home.isPresent() ? FLAGS : FLAGS | BARS);
        if (home.isPresent()) {
            home.get().invoke(config, true);
        }
        display = manager.newInstance(shell).createVirtualDisplay(config.build());
        windows.getClass().getMethod("setDisplayImePolicy", int.class, int.class).invoke(windows, id(), KEYBOARD_HERE);
        // An app that wants to be upright stands in the middle, as on a tablet, rather than turning the display.
        windows.getClass().getMethod("setIgnoreOrientationRequest", int.class, boolean.class).invoke(windows, id(), true);
        Platform.log("Made display " + id() + ": " + room);
    }

    int id() {
        return display.getDisplay().getDisplayId();
    }

    /** Returns once the window manager, which hears of it on a thread of its own, lays the apps out for the new size. */
    void resize(Room room) throws Exception {
        display.resize(room.width, room.height, room.dpi);
        // A resized display draws at its own size again, until it gets another surface.
        ImageReader old = sink;
        sink = sink();
        display.setSurface(sink.getSurface());
        old.close();
        for (int look = 0; look < 100 && !room.equals(held()); look++) {
            Thread.sleep(10);
        }
    }

    /** The display as the window manager has it. */
    private Room held() throws Exception {
        Point size = new Point();
        windows.getClass().getMethod("getBaseDisplaySize", int.class, Point.class).invoke(windows, id(), size);
        return new Room(size.x, size.y, (int) windows.getClass().getMethod("getBaseDisplayDensity", int.class).invoke(windows, id()));
    }

    /** Removes the display. Its apps go on behind the home screen of the device's own. */
    void release() {
        display.release();
        sink.close();
    }

    /**
     * Takes the display's pictures and drops them: clients see a mirror, but without a surface the display is off. It
     * is tiny, for the system to draw next to nothing for it.
     */
    private static ImageReader sink() {
        ImageReader sink = ImageReader.newInstance(16, 16, PixelFormat.RGBA_8888, 2);
        sink.setOnImageAvailableListener(from -> {
            Image image = from.acquireLatestImage();
            if (image != null) {
                image.close();
            }
        }, new Handler(Looper.getMainLooper()));
        return sink;
    }
}
