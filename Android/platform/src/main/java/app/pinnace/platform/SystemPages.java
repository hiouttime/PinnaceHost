package app.pinnace.platform;

import android.app.UiAutomation;
import android.graphics.Rect;
import android.os.Looper;
import android.os.SystemClock;
import android.view.accessibility.AccessibilityNodeInfo;

import java.util.ArrayList;
import java.util.List;
import java.util.Objects;
import java.util.Set;
import java.util.concurrent.Callable;

/**
 * The system's own pages that ask for the screen-lock credential, the lock screen's and its prompt's. They are secure,
 * and only an accessibility connection can read them. It is made at the first look and lasts until {@link #disconnect},
 * which shouldn't be long after, because some apps refuse to work beside one.
 */
final class SystemPages {
    private static final String SYSTEM_UI = "com.android.systemui";
    /** The view a pattern is drawn on, by its ids on the lock screen and in the prompt before Android 17. */
    private static final Set<String> PATTERN_VIEWS = Set.of("lockPatternView", "lockPattern");
    /** What holds that view in the prompt's Compose page, where it has no id. */
    private static final String COMPOSE_HOLDER = "androidx.compose.ui.viewinterop.ViewFactoryHolder";

    private final Input input;
    private UiAutomation reader;

    SystemPages(Input input) {
        this.input = input;
    }

    /** What the page with the focus shows, its root first; empty when that is another app's. */
    List<AccessibilityNodeInfo> nodes() throws Exception {
        if (reader == null) {
            reader = connect();
        }
        reader.clearCache();
        List<AccessibilityNodeInfo> nodes = new ArrayList<>();
        AccessibilityNodeInfo root = reader.getRootInActiveWindow();
        if (root != null && SYSTEM_UI.contentEquals(root.getPackageName())) {
            collect(root, nodes);
        }
        return nodes;
    }

    /** Where among {@code nodes} a pattern is drawn, in pixels of the display; null when nowhere. */
    static Rect patternView(List<AccessibilityNodeInfo> nodes) {
        for (AccessibilityNodeInfo node : nodes) {
            AccessibilityNodeInfo parent = node.getParent();
            boolean composed = parent != null && COMPOSE_HOLDER.contentEquals(Objects.requireNonNullElse(parent.getClassName(), ""))
                    && "android.view.View".contentEquals(Objects.requireNonNullElse(node.getClassName(), ""));
            if (composed || PATTERN_VIEWS.contains(name(node))) {
                Rect bounds = new Rect();
                node.getBoundsInScreen(bounds);
                return bounds;
            }
        }
        return null;
    }

    /**
     * Draws a pattern, its dots as the digits 1 to 9 from the top left, once the page to draw it on is up on the
     * display: whether it came up, within 3 seconds.
     */
    boolean draw(String pattern, int display) throws Exception {
        Rect[] view = new Rect[1];
        if (!within(3_000, () -> {
            Rect before = view[0];
            view[0] = patternView(nodes());
            // Still where it was at the last look: the page moves as it comes up.
            return view[0] != null && view[0].equals(before);
        })) {
            return false;
        }
        float[][] dots = pattern.chars()
                .map(digit -> digit - '1')
                .mapToObj(dot -> new float[] {
                    view[0].left + view[0].width() * (2 * (dot % 3) + 1) / 6f,
                    view[0].top + view[0].height() * (2 * (dot / 3) + 1) / 6f,
                })
                .toArray(float[][]::new);
        input.stroke(display, dots);
        return true;
    }

    void disconnect() throws Exception {
        if (reader == null) {
            return;
        }
        UiAutomation old = reader;
        reader = null;
        UiAutomation.class.getMethod("disconnect").invoke(old);
    }

    /** The view's id without its package, which the views of a Compose page don't have; empty without one. */
    static String name(AccessibilityNodeInfo node) {
        String id = Objects.requireNonNullElse(node.getViewIdResourceName(), "");
        return id.substring(id.indexOf('/') + 1);
    }

    static boolean within(long millis, Callable<Boolean> done) throws Exception {
        for (long until = SystemClock.uptimeMillis() + millis; SystemClock.uptimeMillis() < until; Thread.sleep(50)) {
            if (done.call()) {
                return true;
            }
        }
        return false;
    }

    private static UiAutomation connect() throws Exception {
        UiAutomation reader = UiAutomation.class
                .getDeclaredConstructor(Looper.class, Class.forName("android.app.IUiAutomationConnection"))
                .newInstance(Looper.getMainLooper(), Class.forName("android.app.UiAutomationConnection").getConstructor().newInstance());
        UiAutomation.class.getMethod("connectWithTimeout", int.class, long.class)
                .invoke(reader, UiAutomation.FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES, 2_000L);
        return reader;
    }

    private static void collect(AccessibilityNodeInfo node, List<AccessibilityNodeInfo> nodes) {
        if (node == null || !node.isVisibleToUser()) {
            return;
        }
        nodes.add(node);
        for (int i = 0; i < node.getChildCount(); i++) {
            collect(node.getChild(i), nodes);
        }
    }
}
