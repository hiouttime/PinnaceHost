package app.pinnace.platform;

import android.os.IBinder;
import android.os.ParcelFileDescriptor;
import android.view.KeyEvent;
import android.view.accessibility.AccessibilityNodeInfo;

import java.io.InputStream;
import java.util.List;
import java.util.Objects;
import java.util.Optional;
import java.util.Set;
import java.util.concurrent.locks.ReentrantLock;
import java.util.regex.Matcher;
import java.util.regex.Pattern;
import java.util.stream.Collectors;

/**
 * The system's prompt that an app puts up to have the device's owner prove themselves, as app locks do. Its window is
 * secure, so the pictures are black where it is: the client is told what it says and sends the screen-lock credential,
 * which is typed or drawn into it here. Its page is read from when it comes up until it goes.
 */
final class Prompt {
    /** The prompt's window in a window dump, with its identity there. One on its way out has more after its title. */
    private static final Pattern WINDOW = Pattern.compile("Window\\{(\\S+) u\\d+ BiometricPrompt\\}");
    /** The first after the window is the one it is on. */
    private static final Pattern DISPLAY = Pattern.compile("mDisplayId=(\\d+)");
    /** The views that say what the prompt is for. */
    private static final Set<String> SAYING = Set.of("logo_description", "title", "subtitle", "description");
    private static final String USE_CREDENTIAL = "button_use_credential";
    private static final String PIN_PAD = "cred_pin_pad";
    /** How many looks, half a second apart, a prompt gets to show its credential button: with face unlock it comes late. */
    private static final int LOOKS = 20;
    /** The most digits the PIN page takes. */
    private static final int LONGEST = 16;

    private final Input input;
    private final Screen screen;
    private final Launcher launcher;
    private final SystemPages pages;
    private final IBinder windows;
    /** Held while a prompt is read or answered. */
    private final ReentrantLock busy = new ReentrantLock();
    /** The prompt that is up, by its window's identity. */
    private String window;
    /** The display it is on, which needn't be the one the client sees. */
    private volatile int display;
    private int looks;
    private volatile Optional<String> shown = Optional.empty();

    Prompt(Input input, Screen screen, Launcher launcher) throws Exception {
        this.input = input;
        this.screen = screen;
        this.launcher = launcher;
        pages = new SystemPages(input);
        windows = (IBinder) Class.forName("android.os.ServiceManager").getMethod("getService", String.class).invoke(null, "window");
    }

    /** Whether a prompt that the client was told of is up. */
    boolean isShown() {
        return shown.isPresent();
    }

    /** Goes back, the only key that cancels a prompt. */
    void cancel() throws Exception {
        input.press(KeyEvent.KEYCODE_BACK, display);
    }

    /**
     * What the prompt that is up says, its lines joined by newlines; empty when there is none, or when the screen-lock
     * credential doesn't answer it. It doesn't wait for an answer under way, during which the prompt stays as it was.
     * {@code wanted} is whether a client is there to answer; without one the prompt is left alone.
     */
    Optional<String> look(boolean wanted) {
        if (!busy.tryLock()) {
            return shown;
        }
        try {
            String up = wanted ? find() : null;
            if (!Objects.equals(up, window)) {
                boolean told = isShown();
                window = up;
                // An app on the display the client sees keeps the focus as the prompt opens on another, and gets it back.
                if (display != screen.shown()) {
                    launcher.focus(up != null ? display : screen.shown());
                }
                looks = 0;
                shown = Optional.empty();
                pages.disconnect();
                if (told) {
                    // The client hears that this one is gone before it hears of the next.
                    return shown;
                }
            }
            if (up == null || isShown() || looks == LOOKS) {
                return shown;
            }
            looks++;
            shown = read();
            if (shown.isEmpty() && looks == LOOKS) {
                pages.disconnect();
            }
        } catch (Exception error) {
            Platform.fail("prompt", error);
        } finally {
            busy.unlock();
        }
        return shown;
    }

    /** Types the screen-lock credential into the prompt, or draws it where it is a pattern: whether that closed it. */
    boolean answer(String password) throws Exception {
        busy.lock();
        try {
            String asked = window;
            if (!isShown() || !asked.equals(find())) {
                return false;
            }
            if (display != screen.shown()) {
                launcher.focus(display);
            }
            for (AccessibilityNodeInfo node : pages.nodes()) {
                if (USE_CREDENTIAL.equals(SystemPages.name(node))) {
                    node.performAction(AccessibilityNodeInfo.ACTION_CLICK);
                }
            }
            if (!(Lock.isPattern() ? pages.draw(password, display) : type(password))) {
                Platform.log("The prompt takes no credential, with " + outline(pages.nodes()));
                return false;
            }
            boolean closed = SystemPages.within(5_000, () -> !asked.equals(find()));
            Platform.log(closed ? "The credential closed the prompt" : "The prompt is still up 5 s after the credential was entered");
            return closed;
        } finally {
            busy.unlock();
        }
    }

    /** Types the credential once its page takes keys: whether that came, within 3 seconds. */
    private boolean type(String password) throws Exception {
        if (!SystemPages.within(3_000, this::takesKeys)) {
            return false;
        }
        for (int i = 0; i < LONGEST; i++) {
            input.press(KeyEvent.KEYCODE_DEL, display);
        }
        input.type(password, display);
        input.press(KeyEvent.KEYCODE_ENTER, display);
        return true;
    }

    /**
     * Whether what is typed reaches the credential page; keys sent before it is up are lost. The PIN page's field can't
     * be seen while it is empty, so a digit is typed for it to show.
     */
    private boolean takesKeys() throws Exception {
        List<AccessibilityNodeInfo> nodes = pages.nodes();
        if (nodes.stream().anyMatch(node -> node.isPassword() && node.isFocused())) {
            return true;
        }
        if (nodes.stream().anyMatch(node -> PIN_PAD.equals(SystemPages.name(node)))) {
            input.press(KeyEvent.KEYCODE_0, display);
        }
        return false;
    }

    /** The identity of the prompt's window, null when none is up; notes the display it is on. */
    private String find() throws Exception {
        ParcelFileDescriptor[] pipe = ParcelFileDescriptor.createPipe();
        try (InputStream dump = new ParcelFileDescriptor.AutoCloseInputStream(pipe[0])) {
            try (ParcelFileDescriptor end = pipe[1]) {
                windows.dumpAsync(end.getFileDescriptor(), new String[] {"BiometricPrompt"});
            }
            String text = Platform.readAll(dump);
            Matcher found = WINDOW.matcher(text);
            if (!found.find()) {
                return null;
            }
            Matcher on = DISPLAY.matcher(text);
            display = on.find(found.end()) ? Integer.parseInt(on.group(1)) : Screen.BUILT_IN;
            return found.group(1);
        }
    }

    private Optional<String> read() throws Exception {
        List<AccessibilityNodeInfo> nodes = pages.nodes();
        boolean takesCredential = nodes.stream().anyMatch(node -> node.isPassword() || PIN_PAD.equals(SystemPages.name(node))
                || USE_CREDENTIAL.equals(SystemPages.name(node))) || SystemPages.patternView(nodes) != null && Lock.isPattern();
        if (!takesCredential) {
            if (looks == LOOKS) {
                Platform.log("The prompt takes no credential, with " + outline(nodes));
            }
            return Optional.empty();
        }
        return Optional.of(nodes.stream()
                .filter(node -> SAYING.contains(SystemPages.name(node)) && node.getText() != null && !node.getText().toString().isBlank())
                .map(node -> node.getText().toString())
                .collect(Collectors.joining("\n")));
    }

    /** The views by their ids or classes, for the log, without what they say. */
    private static String outline(List<AccessibilityNodeInfo> nodes) {
        return nodes.stream()
                .map(node -> SystemPages.name(node).isEmpty() ? String.valueOf(node.getClassName()) : SystemPages.name(node))
                .distinct()
                .collect(Collectors.joining(", "));
    }
}
