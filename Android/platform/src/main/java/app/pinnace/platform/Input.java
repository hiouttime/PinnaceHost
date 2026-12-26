package app.pinnace.platform;

import android.content.res.Resources;
import android.os.SystemClock;
import android.view.InputDevice;
import android.view.InputEvent;
import android.view.KeyCharacterMap;
import android.view.KeyEvent;
import android.view.MotionEvent;

import java.lang.reflect.Method;
import java.util.Arrays;

/**
 * The phone's input on the built-in display: touches are injected, and text and keys go to the focused editor through
 * Pinnace's input method, or are injected as key presses where it cannot take them.
 */
final class Input {
    private static final int ASYNC = 0;
    /** The upper half of the X11 keysyms for a device's own keys, such as Back. */
    private static final int DEVICE_KEYS = 0x1008;
    private static final int SHORTCUT_META = KeyEvent.META_CTRL_ON | KeyEvent.META_ALT_ON | KeyEvent.META_META_ON;
    /** How far a finger moves before a view takes it as a scroll, as ViewConfiguration has it. */
    private static final int TOUCH_SLOP_DP = 8;

    private static final int NONE = 0;
    private static final int TOUCH = 1;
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
    /** The finger or fingers down: one touch, a scroll's drag, a pinch, or the phone's own fingers, whichever began first. */
    private int gesture = NONE;
    private long downAt;
    /** Where the phone's own fingers are, in pixels, each at its number; null for one that is up. */
    private final float[][] placed = new float[10][];
    /** Where a touch or a drag began, or the middle of a pinch, in pixels. */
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
    }

    /** {@code x} and {@code y} are fractions of the display. The left button touches; a touchscreen has no hover, so moves without it are dropped. */
    void pointer(float x, float y, int buttons) throws Exception {
        boolean pressed = (buttons & 1) != 0;
        if (gesture == NONE ? !pressed : gesture != TOUCH) {
            return;
        }
        float[] at = point(x, y);
        if (gesture == NONE) {
            downAt = SystemClock.uptimeMillis();
            origin = at;
        }
        int action = gesture == NONE ? MotionEvent.ACTION_DOWN : pressed ? MotionEvent.ACTION_MOVE : MotionEvent.ACTION_UP;
        gesture = pressed ? TOUCH : NONE;
        touch(action, at);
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
            downAt = SystemClock.uptimeMillis();
            gesture = FINGERS;
        }
        int[] size = screen.logicalSize();
        // The far edges are the last pixels: past them there is no window to touch, nor a swipe in from the edge.
        placed[finger] = new float[] {Math.min(x * size[0], size[0] - 1), Math.min(y * size[1], size[1] - 1)};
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
        touch(MotionEvent.ACTION_CANCEL, gesture == FINGERS ? placed : gesture == PINCH ? fingers() : new float[][] {origin});
        Arrays.fill(placed, null);
        gesture = NONE;
    }

    /**
     * The phone's two-finger scroll as one finger dragging the content along, {@code dx} and {@code dy} the distance
     * since it began, as fractions of the display. Lifting the finger flings as a swipe does, so the phone's momentum
     * is left out; a drag too short to scroll is cancelled rather than tapping.
     */
    void scroll(float x, float y, float dx, float dy, int phase) throws Exception {
        if (phase == BEGAN && gesture == NONE) {
            downAt = SystemClock.uptimeMillis();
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
        boolean scrolled = Math.hypot(moved[0], moved[1]) >= TOUCH_SLOP_DP * Resources.getSystem().getDisplayMetrics().density;
        touch(scrolled ? MotionEvent.ACTION_UP : MotionEvent.ACTION_CANCEL, at);
        gesture = NONE;
    }

    /** The phone's pinch as two fingers about the point, {@code amount} the change in scale since the last. */
    void magnify(float x, float y, float amount, int phase) throws Exception {
        if (phase == BEGAN && gesture == NONE) {
            int[] size = screen.logicalSize();
            int longSide = Math.max(size[0], size[1]);
            // Along the long side, far enough apart for a scale gesture to start, and both on the display.
            float half = longSide / 6f;
            int axis = size[1] >= size[0] ? 1 : 0;
            origin = point(x, y);
            origin[axis] = Math.max(half, Math.min(origin[axis], longSide - half));
            reach = axis == 1 ? new float[] {0, half} : new float[] {half, 0};
            spread = 1;
            downAt = SystemClock.uptimeMillis();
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
        long now = SystemClock.uptimeMillis();
        inject.invoke(manager, new KeyEvent(now, now, action, code, 0, meta, KeyCharacterMap.VIRTUAL_KEYBOARD, 0, 0, InputDevice.SOURCE_KEYBOARD), ASYNC);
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
            inject(text);
        }
    }

    void press(int code) throws Exception {
        long now = SystemClock.uptimeMillis();
        for (int action : new int[] {KeyEvent.ACTION_DOWN, KeyEvent.ACTION_UP}) {
            inject.invoke(manager, new KeyEvent(now, now, action, code, 0, 0, KeyCharacterMap.VIRTUAL_KEYBOARD, 0, 0, InputDevice.SOURCE_KEYBOARD), ASYNC);
        }
    }

    /** Types what the virtual keyboard's key map can make as key presses; other characters, such as Chinese, are skipped. */
    void inject(String text) throws Exception {
        KeyCharacterMap map = KeyCharacterMap.load(KeyCharacterMap.VIRTUAL_KEYBOARD);
        int skipped = 0;
        for (char character : text.toCharArray()) {
            KeyEvent[] events = map.getEvents(new char[] {character});
            if (events == null) {
                skipped++;
                continue;
            }
            for (KeyEvent event : events) {
                inject.invoke(manager, event, ASYNC);
            }
        }
        if (skipped > 0) {
            Platform.log("Skipped " + skipped + " characters the key map cannot type");
        }
    }

    /** A fraction of the display in pixels. */
    private float[] point(float x, float y) throws Exception {
        int[] size = screen.logicalSize();
        return new float[] {x * size[0], y * size[1]};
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
        inject.invoke(manager, event, ASYNC);
        event.recycle();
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
            case 0x1008ff13: return KeyEvent.KEYCODE_VOLUME_UP;
            case 0x1008ff11: return KeyEvent.KEYCODE_VOLUME_DOWN;
            case 0x1008ff12: return KeyEvent.KEYCODE_VOLUME_MUTE;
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
