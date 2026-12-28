package app.pinnace.platform;

import android.content.Context;
import android.content.pm.PackageManager;
import android.content.res.Resources;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.PixelFormat;
import android.graphics.Typeface;
import android.graphics.drawable.Drawable;
import android.graphics.text.LineBreaker;
import android.text.Layout;
import android.text.StaticLayout;
import android.text.TextPaint;
import android.view.Surface;
import android.view.SurfaceControl;

import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;

/**
 * What the device's own screen shows while phones use it: black over everything, and for a few seconds at a time the
 * words that say why, and how to take the device back. Both are layers above every window, marked as the system marks
 * what it leaves out of screenshots, so the phones' picture, a mirror of the display, goes without them.
 */
final class Cover {
    /** The screen is in view. */
    static final int OPEN = 0;
    static final int COVERED = 1;
    /** Covered, while the device waits for a phone whose connection dropped. */
    static final int WAITING = 2;

    /** SurfaceControl's flag for a layer only the device's own screen shows, which the SDK hides. */
    private static final int SKIP_SCREENSHOT = 0x40;
    private static final int BUILT_IN_DISPLAY = 0;
    private static final int GRAY = 0xffb0b0b0;
    /** Behind the icon. */
    private static final int DISC = 0xff242426;

    private final Screen screen;
    private final PackageManager packages;
    private Resources strings;
    private SurfaceControl black;
    private SurfaceControl words;
    private Surface surface;
    /** How wide and high the words' layer is, 0 while there is none. */
    private int side;
    /** The state and the seconds left that are drawn on it. */
    private String shown;
    private boolean broken;

    Cover(Screen screen, Context shell) {
        this.screen = screen;
        packages = shell.getPackageManager();
    }

    /**
     * Covers the screen with the words for {@code state}, or with the {@code left} seconds of a button's hold while one
     * is held: whether it could.
     */
    boolean show(int state, int left) {
        if (broken) {
            return false;
        }
        try {
            int[] size = screen.size(Screen.BUILT_IN);
            int side = Math.min(size[0], size[1]) * 9 / 10;
            if (side != this.side) {
                remove();
                build(side);
            }
            String showing = state + " " + left;
            if (!showing.equals(shown)) {
                Canvas canvas = surface.lockCanvas(null);
                draw(canvas, state, left);
                surface.unlockCanvasAndPost(canvas);
                shown = showing;
            }
            center();
            new SurfaceControl.Transaction().setVisibility(words, true).apply();
            return true;
        } catch (Exception | LinkageError error) {
            // The panel goes dark without it.
            Platform.log("Can't cover the screen: " + (error instanceof InvocationTargetException ? error.getCause() : error));
            broken = true;
            remove();
            return false;
        }
    }

    /** Puts the words in the middle, also once the display turned. */
    void center() throws Exception {
        int[] size = screen.size(Screen.BUILT_IN);
        new SurfaceControl.Transaction().setPosition(words, (size[0] - side) / 2f, (size[1] - side) / 2f).apply();
    }

    /** Takes the words off again; the black stays. */
    void hush() {
        if (words != null) {
            new SurfaceControl.Transaction().setVisibility(words, false).apply();
        }
    }

    /** Uncovers the screen. */
    void remove() {
        for (SurfaceControl layer : new SurfaceControl[] {words, black}) {
            if (layer != null) {
                new SurfaceControl.Transaction().reparent(layer, null).apply();
                layer.release();
            }
        }
        if (surface != null) {
            surface.release();
        }
        words = null;
        black = null;
        surface = null;
        side = 0;
        shown = null;
    }

    private void build(int side) throws Exception {
        if (strings == null) {
            // Only an app's process is given the system's fonts, and drawing text without them ends the process. The file
            // that lists them is closed to the shell on Android 17, so the service is asked.
            Object service = Platform.service("font", "com.android.internal.graphics.fonts.IFontManager");
            Object config = service.getClass().getMethod("getFontConfig").invoke(service);
            Class<?> fonts = Class.forName("android.graphics.fonts.SystemFonts");
            Object families = fonts.getMethod("buildSystemFallback", config.getClass()).invoke(null, config);
            Object typefaces = fonts.getMethod("buildSystemTypefaces", config.getClass(), Map.class).invoke(null, config, families);
            setFonts(typefaces);
            strings = packages.getResourcesForApplication(KeyboardWire.PACKAGE);
        }
        // Replaces every flag, so it comes before the calls that add to them.
        Method setFlags = SurfaceControl.Builder.class.getMethod("setFlags", int.class);
        SurfaceControl.Builder plain = new SurfaceControl.Builder().setName("Pinnace cover");
        setFlags.invoke(plain, SKIP_SCREENSHOT);
        SurfaceControl.Builder.class.getMethod("setColorLayer").invoke(plain);
        black = plain.setHidden(true).build();
        SurfaceControl.Builder drawn = new SurfaceControl.Builder().setName("Pinnace cover's words");
        setFlags.invoke(drawn, SKIP_SCREENSHOT);
        words = drawn.setBufferSize(side, side).setFormat(PixelFormat.RGBX_8888).setHidden(true).build();
        surface = new Surface(words);
        this.side = side;

        Class<?> type = SurfaceControl.Transaction.class;
        Method setLayerStack = type.getMethod("setLayerStack", SurfaceControl.class, int.class);
        Method setTrustedOverlay = type.getMethod("setTrustedOverlay", SurfaceControl.class, boolean.class);
        SurfaceControl.Transaction transaction = new SurfaceControl.Transaction()
                .setLayer(black, Integer.MAX_VALUE - 1)
                .setLayer(words, Integer.MAX_VALUE)
                .setVisibility(black, true);
        type.getMethod("setColor", SurfaceControl.class, float[].class).invoke(transaction, black, new float[] {0, 0, 0});
        for (SurfaceControl layer : new SurfaceControl[] {black, words}) {
            setLayerStack.invoke(transaction, layer, BUILT_IN_DISPLAY);
            // Else the words count as another app's window over the touched one, and the phones' touches there are dropped.
            setTrustedOverlay.invoke(transaction, layer, true);
        }
        transaction.apply();
    }

    /** Android 17's later builds want the names of the generic families too, which may be none. */
    private static void setFonts(Object typefaces) throws Exception {
        try {
            Typeface.class.getMethod("setSystemFontMap", Map.class).invoke(null, typefaces);
        } catch (NoSuchMethodException later) {
            Typeface.class.getMethod("setSystemFontMap", Map.class, List.class).invoke(null, typefaces, new ArrayList<>());
        }
    }

    private void draw(Canvas canvas, int state, int left) throws Exception {
        canvas.drawColor(Color.BLACK);
        if (left > 0) {
            page(canvas, R.drawable.cover_disconnect, strings.getString(R.string.cover_holding, left), R.string.cover_holding_release);
            return;
        }
        if (state == WAITING) {
            page(canvas, R.drawable.cover_waiting, strings.getString(R.string.cover_waiting), R.string.cover_waiting_touch);
            return;
        }
        page(canvas, R.drawable.cover_shared, strings.getString(R.string.cover_covered),
                R.string.cover_covered_hidden, R.string.cover_covered_disconnect);
    }

    /**
     * What is going on, as an icon over a title, and below it what that means for someone at the device, a paragraph for
     * each of {@code notes}. All of it is centered.
     */
    private void page(Canvas canvas, int icon, String title, int... notes) throws Exception {
        float dp = screen.density(Screen.BUILT_IN);
        // Lines across a whole tablet are hard to read.
        int width = (int) Math.min(side, 360 * dp);
        float badge = 72 * dp;
        float gap = 10 * dp;
        StaticLayout heading = lines(title, 22 * dp, Color.WHITE, width);
        StaticLayout[] texts = new StaticLayout[notes.length];
        float height = badge + 24 * dp + heading.getHeight() + 20 * dp + gap * (notes.length - 1);
        for (int i = 0; i < notes.length; i++) {
            texts[i] = lines(strings.getString(notes[i]), 16 * dp, GRAY, width);
            height += texts[i].getHeight();
        }

        // A large display size leaves fewer dp than the words need.
        float fit = Math.min(1, side / height);
        canvas.scale(fit, fit, side / 2f, side / 2f);
        canvas.translate((side - width) / 2f, (side - height) / 2f);
        Paint disc = new Paint(Paint.ANTI_ALIAS_FLAG);
        disc.setColor(DISC);
        canvas.drawCircle(width / 2f, badge / 2, badge / 2, disc);
        Drawable glyph = strings.getDrawable(icon, null);
        int inset = Math.round(18 * dp);
        int left = Math.round((width - badge) / 2);
        glyph.setBounds(left + inset, inset, left + Math.round(badge) - inset, Math.round(badge) - inset);
        glyph.draw(canvas);
        canvas.translate(0, badge + 24 * dp);
        heading.draw(canvas);
        canvas.translate(0, heading.getHeight() + 20 * dp);
        for (StaticLayout text : texts) {
            text.draw(canvas);
            canvas.translate(0, text.getHeight() + gap);
        }
    }

    private static StaticLayout lines(String text, float size, int color, int width) {
        TextPaint paint = new TextPaint(Paint.ANTI_ALIAS_FLAG);
        paint.setTextSize(size);
        paint.setColor(color);
        return StaticLayout.Builder.obtain(text, 0, text.length(), paint, width)
                .setAlignment(Layout.Alignment.ALIGN_CENTER)
                .setBreakStrategy(LineBreaker.BREAK_STRATEGY_BALANCED)
                .build();
    }
}
