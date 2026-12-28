package app.pinnace.platform;

import android.os.SystemClock;
import android.view.InputDevice;
import android.view.InputEvent;
import android.view.KeyCharacterMap;
import android.view.KeyEvent;
import android.view.MotionEvent;

import java.lang.reflect.Method;
import java.util.Arrays;

/**
 * The phone's input on the display it is shown: touches and a mouse are injected, and text and keys go to the focused
 * editor through Pinnace's input method, or are injected as key presses where it cannot take them.
 */
final class Input {
    private static final int ASYNC = 0;
    /** The upper half of the X11 keysyms for a device's own keys, such as Back. */
    private static final int DEVICE_KEYS = 0x1008;
    private static final int SHORTCUT_META = KeyEvent.META_CTRL_ON | KeyEvent.META_ALT_ON | KeyEvent.META_META_ON;
    /** How far a finger moves before a view takes it as a scroll, as ViewConfiguration has it. */
    private static final int TOUCH_SLOP_DP = 8;

    /** Between the points of a stroke, so that the view it is drawn on hears of each. */
    private static final int STROKE_STEP_MS = 20;

    private static final int NONE = 0;
    private static final int MOUSE = 1;
    private static final int DRAG = 2;
    private static final int PINCH = 3;
    private static final int FINGERS = 4;

    private static final int BEGAN = 0;
    private static final int CHANGED = 1;
    private static final int ENDED = 2;
    private static final int CANCELLED = 3;

    private final Screen screen;
    private final Keyboard keyboard;
    private final Object manager;
    private final Method inject;
    private final Method setDisplay;
    private final Method setActionButton;
    /** What is down: a mouse's buttons, a scroll's drag, a pinch, or the phone's own fingers, whichever began first. */
    private int gesture = NONE;
    private long downAt;
    /** The display the gesture began on, which it stays on. */
    private int display;
    /** Where the phone's own fingers are, in pixels, each at its number; null for one that is up. */
    private final float[][] placed = new float[10][];
    /** The mouse's buttons that are down, by the bits MotionEvent has for them. */
    private int held;
    /** Where the mouse is, where a drag began, or the middle of a pinch, in pixels. */
    private float[] origin;
    /** Half a pinch's span at its start, from the middle to the second finger. */
    private float[] reach;
    private float spread;
    private int meta;

    Input(Screen screen, Keyboard keyboard) throws Exception {
        this.screen = screen;
        this.keyboard = keyboard;
        manager = Platform.service("input", "android.hardware.input.IInputManager");
        inject = manager.getClass().getMethod("injectInputEvent", InputEvent.class, int.class);
        setDisplay = InputEvent.class.getMethod("setDisplayId", int.class);
        setActionButton = MotionEvent.class.getMethod("setActionButton", int.class);
    }

    /**
     * The phone's mouse, {@code x} and {@code y} as fractions of the display, and the {@code buttons} down now, whose bits
     * are the ones MotionEvent has for them. It hovers while none is, as a mouse does.
     */
    void pointer(float x, float y, int buttons) throws Exception {
        if (gesture != NONE && gesture != MOUSE) {
            return;
        }
        if (gesture == NONE) {
            begin(screen.shown());
        }
        origin = within(x, y);
        if (buttons == held) {
            mouse(held == 0 ? MotionEvent.ACTION_HOVER_MOVE : MotionEvent.ACTION_MOVE, 0);
            return;
        }
        for (int button = MotionEvent.BUTTON_PRIMARY; button <= MotionEvent.BUTTON_TERTIARY; button <<= 1) {
            if (((held ^ buttons) & button) == 0) {
                continue;
            }
            held ^= button;
            // The first button down is a touch of its own, which the last one up ends.
            if (held == button) {
                mouse(MotionEvent.ACTION_DOWN, 0);
            }
            mouse((held & button) != 0 ? MotionEvent.ACTION_BUTTON_PRESS : MotionEvent.ACTION_BUTTON_RELEASE, button);
            if (held == 0) {
                mouse(MotionEvent.ACTION_UP, 0);
            }
        }
        gesture = held == 0 ? NONE : MOUSE;
    }

    /**
     * One of the phone's own fingers on the display, as it goes down, moves and lifts, so that taps, holds, flings and
     * the system's edge gestures are the device's to tell apart. A cancelled finger cancels the whole touch.
     */
    void finger(float x, float y, int finger, int phase) throws Exception {
        if (finger >= placed.length || gesture != NONE && gesture != FINGERS || (placed[finger] != null) == (phase == BEGAN)) {
            return;
        }
        if (phase == CANCELLED) {
            lift();
            return;
        }
        boolean only = true;
        int index = 0;
        for (int other = 0; other < placed.length; other++) {
            if (other != finger && placed[other] != null) {
                only = false;
                index += other < finger ? 1 : 0;
            }
        }
        if (gesture == NONE) {
            begin(screen.shown());
            gesture = FINGERS;
        }
        placed[finger] = within(x, y);
        int which = index << MotionEvent.ACTION_POINTER_INDEX_SHIFT;
        if (phase == BEGAN) {
            touch(only ? MotionEvent.ACTION_DOWN : MotionEvent.ACTION_POINTER_DOWN | which, placed);
            return;
        }
        if (phase == CHANGED) {
            touch(MotionEvent.ACTION_MOVE, placed);
            return;
        }
        touch(only ? MotionEvent.ACTION_UP : MotionEvent.ACTION_POINTER_UP | which, placed);
        placed[finger] = null;
        gesture = only ? NONE : FINGERS;
    }

    /** Cancels what is down, for a phone that goes or stops operating in the middle of a touch. */
    void lift() throws Exception {
        if (gesture == NONE) {
            return;
        }
        if (gesture == MOUSE) {
            mouse(MotionEvent.ACTION_CANCEL, 0);
        } else {
            touch(MotionEvent.ACTION_CANCEL, gesture == FINGERS ? placed : gesture == PINCH ? fingers() : new float[][] {origin});
        }
        Arrays.fill(placed, null);
        held = 0;
        gesture = NONE;
    }

    /** One touch drawn on the display through {@code points}, in pixels, in place of whatever is down. */
    void stroke(int display, float[]... points) throws Exception {
        lift();
        begin(display);
        touch(MotionEvent.ACTION_DOWN, points[0]);
        for (float[] point : points) {
            Thread.sleep(STROKE_STEP_MS);
            touch(MotionEvent.ACTION_MOVE, point);
        }
        touch(MotionEvent.ACTION_UP, points[points.length - 1]);
    }

    /**
     * The phone's two-finger scroll as one finger dragging the content along, {@code dx} and {@code dy} the distance
     * since it began, as fractions of the display. Lifting the finger flings as a swipe does, so the phone's momentum
     * is left out; a drag too short to scroll is cancelled rather than tapping.
     */
    void scroll(float x, float y, float dx, float dy, int phase) throws Exception {
        if (phase == BEGAN && gesture == NONE) {
            begin(screen.shown());
            origin = point(x, y);
            gesture = DRAG;
            touch(MotionEvent.ACTION_DOWN, origin);
            return;
        }
        if (phase != CHANGED && phase != ENDED || gesture != DRAG) {
            return;
        }
        float[] moved = point(dx, dy);
        float[] at = {origin[0] + moved[0], origin[1] + moved[1]};
        touch(MotionEvent.ACTION_MOVE, at);
        if (phase == CHANGED) {
            return;
        }
        boolean scrolled = Math.hypot(moved[0], moved[1]) >= TOUCH_SLOP_DP * screen.density(display);
        touch(scrolled ? MotionEvent.ACTION_UP : MotionEvent.ACTION_CANCEL, at);
        gesture = NONE;
    }

    /** The phone's pinch as two fingers about the point, {@code amount} the change in scale since the last. */
    void magnify(float x, float y, float amount, int phase) throws Exception {
        if (phase == BEGAN && gesture == NONE) {
            begin(screen.shown());
            int[] size = screen.size(display);
            int longSide = Math.max(size[0], size[1]);
            // Along the long side, far enough apart for a scale gesture to start, and both on the display.
            float half = longSide / 6f;
            int axis = size[1] >= size[0] ? 1 : 0;
            origin = point(x, y);
            origin[axis] = Math.max(half, Math.min(origin[axis], longSide - half));
            reach = axis == 1 ? new float[] {0, half} : new float[] {half, 0};
            spread = 1;
            gesture = PINCH;
            touch(MotionEvent.ACTION_DOWN, fingers()[0]);
            touch(MotionEvent.ACTION_POINTER_DOWN | (1 << MotionEvent.ACTION_POINTER_INDEX_SHIFT), fingers());
            return;
        }
        if (gesture != PINCH) {
            return;
        }
        if (phase == CHANGED) {
            spread *= 1 + amount;
            touch(MotionEvent.ACTION_MOVE, fingers());
            return;
        }
        if (phase == ENDED) {
            touch(MotionEvent.ACTION_POINTER_UP | (1 << MotionEvent.ACTION_POINTER_INDEX_SHIFT), fingers());
            touch(MotionEvent.ACTION_UP, fingers()[0]);
            gesture = NONE;
        }
    }

    void key(int keysym, boolean down) throws Exception {
        // The phone's keyboard sends each character as its own keysym, capitals and symbols without Shift, so a character
        // is typed as a whole unless a shortcut's modifier is held.
        if (keysym >= 0x20 && keysym <= 0x7e && (meta & SHORTCUT_META) == 0) {
            if (down) {
                text(String.valueOf((char) keysym));
            }
            return;
        }
        int code = keycode(keysym);
        if (code == KeyEvent.KEYCODE_UNKNOWN) {
            return;
        }
        int mask = metaMask(code);
        meta = down ? meta | mask : meta & ~mask;
        int action = down ? KeyEvent.ACTION_DOWN : KeyEvent.ACTION_UP;
        // The device's own keys are the system's, not the focused editor's.
        if (keysym >>> 16 != DEVICE_KEYS && keyboard.key(action, code, meta)) {
            return;
        }
        press(action, code, meta, screen.shown());
    }

    /**
     * Commits the text to the focused editor as it is, in any script. With a shortcut's modifier held, each character
     * is a shortcut's key instead.
     */
    void text(String text) throws Exception {
        if ((meta & SHORTCUT_META) != 0) {
            for (char character : text.toCharArray()) {
                key(character, true);
                key(character, false);
            }
            return;
        }
        if (!keyboard.text(text)) {
            type(text, screen.shown());
        }
    }

    void press(int code, int display) throws Exception {
        press(KeyEvent.ACTION_DOWN, code, 0, display);
        press(KeyEvent.ACTION_UP, code, 0, display);
    }

    /** One of the system's shortcuts: the key with Meta held. */
    void shortcut(int code, int display) throws Exception {
        int held = metaMask(KeyEvent.KEYCODE_META_LEFT);
        press(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_META_LEFT, held, display);
        press(KeyEvent.ACTION_DOWN, code, held, display);
        press(KeyEvent.ACTION_UP, code, held, display);
        press(KeyEvent.ACTION_UP, KeyEvent.KEYCODE_META_LEFT, 0, display);
    }

    private void press(int action, int code, int meta, int display) throws Exception {
        long now = SystemClock.uptimeMillis();
        inject(new KeyEvent(now, now, action, code, 0, meta, KeyCharacterMap.VIRTUAL_KEYBOARD, 0, 0, InputDevice.SOURCE_KEYBOARD), display);
    }

    /** Types what the virtual keyboard's key map can make as key presses; other characters, such as Chinese, are skipped. */
    void type(String text, int display) throws Exception {
        KeyCharacterMap map = KeyCharacterMap.load(KeyCharacterMap.VIRTUAL_KEYBOARD);
        int skipped = 0;
        for (char character : text.toCharArray()) {
            KeyEvent[] events = map.getEvents(new char[] {character});
            if (events == null) {
                skipped++;
                continue;
            }
            for (KeyEvent event : events) {
                inject(event, display);
            }
        }
        if (skipped > 0) {
            Platform.log("Skipped " + skipped + " characters the key map cannot type");
        }
    }

    private void begin(int display) {
        downAt = SystemClock.uptimeMillis();
        this.display = display;
    }

    /** A fraction of the gesture's display in pixels. */
    private float[] point(float x, float y) throws Exception {
        int[] size = screen.size(display);
        return new float[] {x * size[0], y * size[1]};
    }

    /** The same, its far edges the last pixels: past them there is no window to touch, nor a swipe in from the edge. */
    private float[] within(float x, float y) throws Exception {
        int[] size = screen.size(display);
        return new float[] {Math.min(x * size[0], size[0] - 1), Math.min(y * size[1], size[1] - 1)};
    }

    private float[][] fingers() {
        return new float[][] {
            {origin[0] - reach[0] * spread, origin[1] - reach[1] * spread},
            {origin[0] + reach[0] * spread, origin[1] + reach[1] * spread},
        };
    }

    /** Injects a touchscreen event with a finger at each place, the first finger first. A null place is a finger that is up. */
    private void touch(int action, float[]... fingers) throws Exception {
        MotionEvent.PointerProperties[] properties = new MotionEvent.PointerProperties[fingers.length];
        MotionEvent.PointerCoords[] coords = new MotionEvent.PointerCoords[fingers.length];
        int down = 0;
        for (int i = 0; i < fingers.length; i++) {
            if (fingers[i] == null) {
                continue;
            }
            properties[down] = new MotionEvent.PointerProperties();
            properties[down].id = i;
            properties[down].toolType = MotionEvent.TOOL_TYPE_FINGER;
            coords[down] = new MotionEvent.PointerCoords();
            coords[down].x = fingers[i][0];
            coords[down].y = fingers[i][1];
            coords[down].pressure = 1;
            coords[down].size = 1;
            down++;
        }
        MotionEvent event = MotionEvent.obtain(downAt, SystemClock.uptimeMillis(), action, down, properties, coords,
                0, 0, 1, 1, 0, 0, InputDevice.SOURCE_TOUCHSCREEN, 0);
        inject(event, display);
        event.recycle();
    }

    /** Injects a mouse's event where it is, with the buttons held; {@code button} is the one pressed or released by it. */
    private void mouse(int action, int button) throws Exception {
        MotionEvent.PointerProperties properties = new MotionEvent.PointerProperties();
        properties.id = 0;
        properties.toolType = MotionEvent.TOOL_TYPE_MOUSE;
        MotionEvent.PointerCoords coords = new MotionEvent.PointerCoords();
        coords.x = origin[0];
        coords.y = origin[1];
        coords.pressure = held == 0 ? 0 : 1;
        coords.size = 1;
        MotionEvent event = MotionEvent.obtain(downAt, SystemClock.uptimeMillis(), action, 1,
                new MotionEvent.PointerProperties[] {properties}, new MotionEvent.PointerCoords[] {coords},
                0, held, 1, 1, 0, 0, InputDevice.SOURCE_MOUSE, 0);
        setActionButton.invoke(event, button);
        inject(event, display);
        event.recycle();
    }

    /** The display is named for keys too, which otherwise go to whichever has the focus. */
    private void inject(InputEvent event, int display) throws Exception {
        setDisplay.invoke(event, display);
        inject.invoke(manager, event, ASYNC);
    }

    private static int keycode(int keysym) {
        if (keysym >= 'a' && keysym <= 'z') {
            return KeyEvent.KEYCODE_A + keysym - 'a';
        }
        if (keysym >= 'A' && keysym <= 'Z') {
            return KeyEvent.KEYCODE_A + keysym - 'A';
        }
        if (keysym >= '0' && keysym <= '9') {
            return KeyEvent.KEYCODE_0 + keysym - '0';
        }
        switch (keysym) {
            case 0xff0d: return KeyEvent.KEYCODE_ENTER;
            case 0xff08: return KeyEvent.KEYCODE_DEL;
            case 0xffff: return KeyEvent.KEYCODE_FORWARD_DEL;
            case 0xff09: return KeyEvent.KEYCODE_TAB;
            case 0xff1b: return KeyEvent.KEYCODE_ESCAPE;
            case 0xff51: return KeyEvent.KEYCODE_DPAD_LEFT;
            case 0xff52: return KeyEvent.KEYCODE_DPAD_UP;
            case 0xff53: return KeyEvent.KEYCODE_DPAD_RIGHT;
            case 0xff54: return KeyEvent.KEYCODE_DPAD_DOWN;
            case 0xff50: return KeyEvent.KEYCODE_MOVE_HOME;
            case 0xff57: return KeyEvent.KEYCODE_MOVE_END;
            case 0xff55: return KeyEvent.KEYCODE_PAGE_UP;
            case 0xff56: return KeyEvent.KEYCODE_PAGE_DOWN;
            case 0xffe1: return KeyEvent.KEYCODE_SHIFT_LEFT;
            case 0xffe2: return KeyEvent.KEYCODE_SHIFT_RIGHT;
            case 0xffe3: return KeyEvent.KEYCODE_CTRL_LEFT;
            case 0xffe4: return KeyEvent.KEYCODE_CTRL_RIGHT;
            case 0xffe9: return KeyEvent.KEYCODE_ALT_LEFT;
            case 0xffea: return KeyEvent.KEYCODE_ALT_RIGHT;
            case 0xffeb: return KeyEvent.KEYCODE_META_LEFT;
            case 0xffec: return KeyEvent.KEYCODE_META_RIGHT;
            case 0x1008ff26: return KeyEvent.KEYCODE_BACK;
            case 0x1008ff18: return KeyEvent.KEYCODE_HOME;
            case 0x1008ff7f: return KeyEvent.KEYCODE_APP_SWITCH;
            default: return KeyEvent.KEYCODE_UNKNOWN;
        }
    }

    private static int metaMask(int code) {
        switch (code) {
            case KeyEvent.KEYCODE_SHIFT_LEFT: return KeyEvent.META_SHIFT_ON | KeyEvent.META_SHIFT_LEFT_ON;
            case KeyEvent.KEYCODE_SHIFT_RIGHT: return KeyEvent.META_SHIFT_ON | KeyEvent.META_SHIFT_RIGHT_ON;
            case KeyEvent.KEYCODE_CTRL_LEFT: return KeyEvent.META_CTRL_ON | KeyEvent.META_CTRL_LEFT_ON;
            case KeyEvent.KEYCODE_CTRL_RIGHT: return KeyEvent.META_CTRL_ON | KeyEvent.META_CTRL_RIGHT_ON;
            case KeyEvent.KEYCODE_ALT_LEFT: return KeyEvent.META_ALT_ON | KeyEvent.META_ALT_LEFT_ON;
            case KeyEvent.KEYCODE_ALT_RIGHT: return KeyEvent.META_ALT_ON | KeyEvent.META_ALT_RIGHT_ON;
            case KeyEvent.KEYCODE_META_LEFT: return KeyEvent.META_META_ON | KeyEvent.META_META_LEFT_ON;
            case KeyEvent.KEYCODE_META_RIGHT: return KeyEvent.META_META_ON | KeyEvent.META_META_RIGHT_ON;
            default: return 0;
        }
    }
}
