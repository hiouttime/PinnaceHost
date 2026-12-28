package app.pinnace.platform;

import android.app.WallpaperInfo;
import android.app.WallpaperManager;
import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.PixelFormat;
import android.graphics.Point;
import android.graphics.drawable.Drawable;
import android.hardware.display.DisplayManager;
import android.hardware.display.VirtualDisplay;
import android.media.Image;
import android.media.ImageReader;
import android.media.MediaCodec;
import android.media.MediaCodecInfo;
import android.media.MediaCodecList;
import android.media.MediaFormat;
import android.os.Bundle;
import android.os.Environment;
import android.os.SystemClock;
import android.view.Display;
import android.view.Surface;

import java.io.File;
import java.lang.reflect.Method;
import java.nio.ByteBuffer;
import java.nio.file.Files;
import java.time.LocalDateTime;
import java.time.format.DateTimeFormatter;
import java.util.Arrays;

/**
 * Mirrors the display clients are shown into an HEVC or H.264 encoder and hands each picture to the host, starting it
 * again at the new size when the display changes. That is the built-in display, which it gives the operating phone's
 * shape, or for a client with a tablet's room a {@link Tablet} while the device is unlocked. It also takes the display's
 * still preview.
 */
final class Screen {
    static final int BUILT_IN = Display.DEFAULT_DISPLAY;
    /** The pictures' long side at most: past every full HD phone's, so only the sharper displays are scaled down. */
    private static final int LONG_SIDE = 2560;
    /** Every phone encoder takes this on the long side; past it some refuse to configure. */
    private static final int SAFE_LONG_SIDE = 1920;
    /** The preview's long side at most, as the other hosts' are at most 1280 wide. */
    private static final int PREVIEW = 1280;

    private final Context shell;
    private final Object displays;
    private final Method displayInfo;
    private final Object windows;
    /** The display a client with a tablet's room gets; null for any other. */
    private Tablet.Room room;
    /** The display made for that client, null while there is none. */
    private Tablet tablet;
    /** The id of the display clients see and operate. */
    private volatile int shown = BUILT_IN;
    private MediaCodec codec;
    private Surface surface;
    private VirtualDisplay mirror;
    private Thread drain;
    private volatile boolean running;
    /** Whether a keyframe was asked for and hasn't come out yet. */
    private volatile boolean keyframeDue;
    /** Whether the encoder drops what the mirror draws. */
    private volatile boolean paused;
    /** Whether the encoder may have dropped the screen's last change while it was paused. */
    private volatile boolean redrawDue;
    private boolean hevc;
    private int bitrate;
    private int fps;
    /** How much of {@link #videoSize} the pictures are, less than all of it on a slow link. */
    private int percent;
    /** Whether the phone's resolution may be in force: at first one may be left from a host that was killed. */
    private boolean resized = true;
    /** The device's own rotation setting, as {@code wm user-rotation} prints it, while the phone overrides it. */
    private String ownRotation;
    /** The rotation locked for the phone, while {@link #ownRotation} is set. */
    private int phoneRotation;

    Screen(Context shell) throws Exception {
        this.shell = shell;
        Class<?> global = Class.forName("android.hardware.display.DisplayManagerGlobal");
        displays = global.getMethod("getInstance").invoke(null);
        displayInfo = global.getMethod("getDisplayInfo", int.class);
        windows = Platform.service("window", "android.view.IWindowManager");
    }

    /** The id of the display clients see and operate. */
    int shown() {
        return shown;
    }

    /**
     * Shows a client with a tablet's room a display of its own while the device is unlocked, and else the built-in one,
     * which has the lock screen: the id of the one they see now. The display is made once the device is unlocked: its
     * home screen would take the focus from the lock screen, which then doesn't ask for the credential.
     */
    synchronized int follow(boolean locked) throws Exception {
        if (room != null && tablet == null && !locked) {
            tablet = new Tablet(shell, room);
        }
        shown = tablet == null || locked ? BUILT_IN : tablet.id();
        return shown;
    }

    /** The size in pixels of the display clients see, as it is turned now. */
    int[] logicalSize() throws Exception {
        return size(shown);
    }

    /** A display's size in pixels, as it is turned now. */
    int[] size(int display) throws Exception {
        Object info = info(display);
        Class<?> type = info.getClass();
        return new int[] {type.getField("logicalWidth").getInt(info), type.getField("logicalHeight").getInt(info)};
    }

    /**
     * A display's pixels to a dp, the built-in one's at the resolution and display size its user chose; this process's
     * own resources have the panel's.
     */
    float density(int display) throws Exception {
        Object info = info(display);
        return info.getClass().getField("logicalDensityDpi").getInt(info) / 160f;
    }

    /** What the system knows of a display, or of the built-in one once that is gone. */
    private Object info(int display) throws Exception {
        Object info = displayInfo.invoke(displays, display);
        return info != null ? info : displayInfo.invoke(displays, BUILT_IN);
    }

    /** The size pictures are encoded at. */
    int[] videoSize() throws Exception {
        return encoded(logicalSize());
    }

    /**
     * The size a display is encoded at: its own where the device's hardware takes it, as any scaling blurs text, else
     * capped.
     */
    private static int[] encoded(int[] logical) {
        int[] fine = Math.max(logical[0], logical[1]) <= LONG_SIDE ? logical : scaled(logical, LONG_SIDE);
        boolean taken = hardwareTakes(MediaFormat.MIMETYPE_VIDEO_HEVC, fine)
                && hardwareTakes(MediaFormat.MIMETYPE_VIDEO_AVC, fine);
        return taken ? fine : scaled(logical, SAFE_LONG_SIDE);
    }

    /** The size with its long side capped, both sides multiples of 8, which every encoder takes. */
    private static int[] scaled(int[] size, int longSide) {
        float scale = Math.min(1f, (float) longSide / Math.max(size[0], size[1]));
        return new int[] {Math.round(size[0] * scale) & ~7, Math.round(size[1] * scale) & ~7};
    }

    /** Whether a hardware encoder of the type declares the size at 60 pictures a second. */
    private static boolean hardwareTakes(String type, int[] size) {
        MediaCodecInfo chosen = encoder(type, size);
        return chosen != null && chosen.isHardwareAccelerated() && chosen.getCapabilitiesForType(type)
                .getVideoCapabilities().areSizeAndRateSupported(size[0], size[1], 60);
    }

    /**
     * Whether HEVC is worth offering at this size: an HEVC encoder that takes it, in hardware, or in software where
     * H.264 is software too. Software HEVC costs far more than hardware H.264 for the same picture, and AOSP's only
     * goes to 512x512.
     */
    static boolean encodesHevc(int[] size) {
        MediaCodecInfo hevc = encoder(MediaFormat.MIMETYPE_VIDEO_HEVC, size);
        if (hevc == null) {
            return false;
        }
        MediaCodecInfo avc = encoder(MediaFormat.MIMETYPE_VIDEO_AVC, size);
        return hevc.isHardwareAccelerated() || avc == null || !avc.isHardwareAccelerated();
    }

    /** The first encoder of the type that declares the size, in the list's order, which puts hardware first. */
    private static MediaCodecInfo encoder(String type, int[] size) {
        MediaCodecList list = new MediaCodecList(MediaCodecList.REGULAR_CODECS);
        String name = list.findEncoderForFormat(MediaFormat.createVideoFormat(type, size[0], size[1]));
        return Arrays.stream(list.getCodecInfos()).filter(info -> info.getName().equals(name)).findFirst().orElse(null);
    }

    synchronized void start(boolean hevc, int bitrate, int fps, int percent) throws Exception {
        stop();
        this.hevc = hevc;
        this.bitrate = bitrate;
        this.fps = fps;
        this.percent = percent;
        int[] whole = videoSize();
        // The host tells the phone this size, by the same rule (`Size::at`).
        int[] size = percent == 100 ? whole
                : new int[] {whole[0] * percent / 100 & ~7, whole[1] * percent / 100 & ~7};
        String type = hevc ? MediaFormat.MIMETYPE_VIDEO_HEVC : MediaFormat.MIMETYPE_VIDEO_AVC;
        MediaCodecInfo chosen = encoder(type, size);
        MediaFormat format = MediaFormat.createVideoFormat(type, size[0], size[1]);
        format.setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface);
        format.setInteger(MediaFormat.KEY_BIT_RATE, bitrate);
        // Keeps single pictures nearer the bitrate, which the host sets to what the link carries.
        if (chosen != null && chosen.getCapabilitiesForType(type).getEncoderCapabilities()
                .isBitrateModeSupported(MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR)) {
            format.setInteger(MediaFormat.KEY_BITRATE_MODE, MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR);
        }
        format.setInteger(MediaFormat.KEY_FRAME_RATE, fps);
        format.setFloat("max-fps-to-encoder", fps);
        // The phone asks for a keyframe when it loses one, so periodic ones only cover what it never notices.
        format.setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 60);
        // A still screen gives the encoder nothing; repeating the last picture keeps the phone's view and clock moving.
        format.setLong(MediaFormat.KEY_REPEAT_PREVIOUS_FRAME_AFTER, 100_000);
        // Some encoders take sizes their declared limits leave out, so with none declaring it the type's first is tried.
        codec = chosen != null ? MediaCodec.createByCodecName(chosen.getName()) : MediaCodec.createEncoderByType(type);
        codec.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE);
        Platform.log("Encoding " + size[0] + "x" + size[1] + " with " + codec.getName());
        surface = codec.createInputSurface();
        mirror = mirror("pinnace", size[0], size[1], surface);
        codec.start();
        running = true;
        keyframeDue = false;
        paused = false;
        redrawDue = false;
        MediaCodec encoder = codec;
        VirtualDisplay source = mirror;
        Surface input = surface;
        drain = new Thread(() -> drain(encoder, hevc, source, input), "drain");
        drain.start();
    }

    /** Starts the encoder again at the display's size, as it turned, when it is running. */
    synchronized void restart() throws Exception {
        if (codec != null) {
            start(hevc, bitrate, fps, percent);
        }
    }

    /** Releases whatever {@link #start} got to, so it also cleans up after a start that failed partway. */
    synchronized void stop() throws Exception {
        running = false;
        if (drain != null) {
            drain.join();
        }
        if (mirror != null) {
            mirror.release();
        }
        if (codec != null) {
            codec.release();
        }
        if (surface != null) {
            surface.release();
        }
        drain = null;
        mirror = null;
        codec = null;
        surface = null;
    }

    synchronized void keyframe() {
        if (codec == null) {
            return;
        }
        Bundle request = new Bundle();
        request.putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0);
        codec.setParameters(request);
        keyframeDue = true;
    }

    /** Has the encoder make no pictures, or make them again, the first building on the last one made. */
    synchronized void pause(boolean paused) {
        if (codec == null) {
            return;
        }
        Bundle change = new Bundle();
        change.putInt(MediaCodec.PARAMETER_KEY_SUSPEND, paused ? 1 : 0);
        codec.setParameters(change);
        redrawDue = !paused;
        this.paused = paused;
    }

    synchronized void bitrate(int bitrate) {
        if (codec == null) {
            return;
        }
        this.bitrate = bitrate;
        Bundle change = new Bundle();
        change.putInt(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, bitrate);
        codec.setParameters(change);
    }

    /** The display as it is now, as a JPEG; empty when there is no {@link #still}. */
    byte[] preview() throws Exception {
        int[] size = previewSize(shown);
        Bitmap still = still(size[0], size[1]);
        return still == null ? new byte[0] : Platform.compress(still, Bitmap.CompressFormat.JPEG, 80);
    }

    /**
     * The lock screen's wallpaper in the shape of the built-in display, as a JPEG: the preview of a locked device,
     * without the lock screen's notifications, and there while the screen is off. Empty when the wallpaper has no
     * picture, as a live one may not.
     */
    byte[] wallpaper() throws Exception {
        WallpaperManager wallpapers = shell.getSystemService(WallpaperManager.class);
        // The lock screen has the home screen's until it is given its own.
        int which = wallpapers.getWallpaperId(WallpaperManager.FLAG_LOCK) < 0
                ? WallpaperManager.FLAG_SYSTEM : WallpaperManager.FLAG_LOCK;
        WallpaperInfo live = wallpapers.getWallpaperInfo(which);
        Drawable picture = live != null ? live.loadThumbnail(shell.getPackageManager()) : wallpapers.getDrawable(which);
        // The manager would keep the whole picture in memory.
        wallpapers.forgetLoadedWallpaper();
        if (picture == null) {
            return new byte[0];
        }
        int[] size = previewSize(BUILT_IN);
        float scale = Math.max((float) size[0] / picture.getIntrinsicWidth(), (float) size[1] / picture.getIntrinsicHeight());
        int width = Math.round(picture.getIntrinsicWidth() * scale);
        int height = Math.round(picture.getIntrinsicHeight() * scale);
        int left = (size[0] - width) / 2;
        int top = (size[1] - height) / 2;
        picture.setBounds(left, top, left + width, top + height);
        Bitmap still = Bitmap.createBitmap(size[0], size[1], Bitmap.Config.ARGB_8888);
        picture.draw(new Canvas(still));
        return Platform.compress(still, Bitmap.CompressFormat.JPEG, 80);
    }

    private int[] previewSize(int display) throws Exception {
        int[] logical = size(display);
        float scale = Math.min(1f, (float) PREVIEW / Math.max(logical[0], logical[1]));
        return new int[] {Math.round(logical[0] * scale), Math.round(logical[1] * scale)};
    }

    /**
     * Puts a picture of the display clients see with the device's screenshots. The device's own key for one takes the
     * built-in display's, whichever display it is pressed on.
     */
    void screenshot() throws Exception {
        int[] size = logicalSize();
        Bitmap still = still(size[0], size[1]);
        if (still == null) {
            return;
        }
        File folder = new File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_PICTURES), "Screenshots");
        folder.mkdirs();
        String time = DateTimeFormatter.ofPattern("yyyyMMdd-HHmmss").format(LocalDateTime.now());
        File file = new File(folder, "Screenshot_" + time + ".png");
        Files.write(file.toPath(), Platform.compress(still, Bitmap.CompressFormat.PNG, 100));
        // The gallery hides a file the shell wrote until it is scanned.
        Platform.shell("content", "call", "--uri", "content://media", "--method", "scan_file", "--arg", file.getPath());
    }

    /** The display clients see as it is now; null when no picture comes within a second, as when the screen is off. */
    private Bitmap still(int width, int height) throws Exception {
        ImageReader reader = ImageReader.newInstance(width, height, PixelFormat.RGBA_8888, 2);
        VirtualDisplay display = mirror("pinnace-preview", width, height, reader.getSurface());
        try {
            Image image = reader.acquireLatestImage();
            for (long until = SystemClock.uptimeMillis() + 1000; image == null && SystemClock.uptimeMillis() < until; image = reader.acquireLatestImage()) {
                Thread.sleep(16);
            }
            if (image == null) {
                return null;
            }
            // Rows may be padded past the picture's width.
            Image.Plane plane = image.getPlanes()[0];
            Bitmap padded = Bitmap.createBitmap(plane.getRowStride() / plane.getPixelStride(), height, Bitmap.Config.ARGB_8888);
            padded.copyPixelsFromBuffer(plane.getBuffer());
            image.close();
            return Bitmap.createBitmap(padded, 0, 0, width, height);
        } finally {
            display.release();
            reader.close();
        }
    }

    /**
     * Gives the built-in display the shape of the phone's view, {@code aspect} wide to 1 high, as the other hosts size
     * their display to the phone: its resolution is cut to that shape, and it turns to it. {@link #restore} undoes both.
     */
    synchronized void fit(float aspect) throws Exception {
        releaseTablet();
        resize(Math.max(aspect, 1 / aspect));
        orient(aspect > 1);
    }

    /**
     * Has {@link #follow} show a display of the size of a client's view with a tablet's room, in dp, {@code scale} of
     * the client's pixels to each, and leaves the built-in one as the device has it.
     */
    synchronized void fit(float width, float height, float scale) throws Exception {
        restoreSize();
        restoreRotation();
        int[] size = encoded(new int[] {Math.round(width * scale) & ~7, Math.round(height * scale) & ~7});
        // Rounded down, for the short side to keep the dp a tablet's layout starts from.
        Tablet.Room asked = new Tablet.Room(size[0], size[1], (int) (160 * Math.min(size[0] / width, size[1] / height)));
        if (tablet != null && !asked.equals(room)) {
            tablet.resize(asked);
        }
        room = asked;
    }

    private void releaseTablet() {
        room = null;
        if (tablet == null) {
            return;
        }
        shown = BUILT_IN;
        tablet.release();
        tablet = null;
    }

    /**
     * Cuts the resolution to {@code ratio}, the long side to the short. The pixels to a dp stay, so what apps show keeps
     * its size and there is less of it. The system would keep the resolution over a restart of the device, with no host
     * there to undo it, so the setting goes back to the owner's at once; the resolution stays in force without it.
     */
    private void resize(float ratio) throws Exception {
        String setting = sizeSetting();
        int[] own = ownSize(setting);
        int across = Math.min(own[0], own[1]);
        int along = Math.max(own[0], own[1]);
        // Multiples of 8, which every encoder takes: scaling the picture to them would blur text.
        int shortSide = Math.min(across, Math.round(along / ratio / 8) * 8);
        int longSide = Math.min(along, Math.round(across * ratio / 8) * 8);
        int[] size = own[0] < own[1] ? new int[] {shortSide, longSide} : new int[] {longSide, shortSide};
        if (Arrays.equals(size, resolution("getBaseDisplaySize"))) {
            return;
        }
        resized = true;
        force(size);
        Platform.shell("settings", "put", "global", "display_size_forced", setting);
    }

    /** Leaves the device its own display alone, at the resolution and rotation setting it had before {@link #fit}. */
    synchronized void restore() throws Exception {
        releaseTablet();
        restoreSize();
        restoreRotation();
    }

    private void restoreSize() throws Exception {
        if (!resized) {
            return;
        }
        int[] own = ownSize(sizeSetting());
        if (!Arrays.equals(own, resolution("getBaseDisplaySize"))) {
            force(own);
        }
        resized = false;
    }

    /** The resolution the device's owner chose, as {@code width,height}; empty when they chose none. */
    private static String sizeSetting() {
        String setting = Platform.shell("settings", "get", "global", "display_size_forced");
        return setting == null || setting.equals("null") ? "" : setting;
    }

    /** The device's resolution without the phone's, in its natural way up: the one its owner chose, or the panel's. */
    private int[] ownSize(String setting) throws Exception {
        return setting.isEmpty()
                ? resolution("getInitialDisplaySize")
                : Arrays.stream(setting.split(",")).mapToInt(Integer::parseInt).toArray();
    }

    /** One of the built-in display's resolutions, by the window manager's name for it: the panel's, or the one in force. */
    private int[] resolution(String which) throws Exception {
        Point size = new Point();
        windows.getClass().getMethod(which, int.class, Point.class).invoke(windows, BUILT_IN, size);
        return new int[] {size.x, size.y};
    }

    private void force(int[] size) throws Exception {
        windows.getClass().getMethod("setForcedDisplaySize", int.class, int.class, int.class).invoke(windows, BUILT_IN, size[0], size[1]);
    }

    /**
     * Turns the built-in display wide or tall. What shows doesn't tell whether it is turned already: the home screen and
     * some apps keep their own way up, and a setting left behind them would turn the next app.
     */
    private void orient(boolean wide) throws Exception {
        Object info = info(BUILT_IN);
        Class<?> type = info.getClass();
        int turned = type.getField("rotation").getInt(info);
        boolean showsWide = type.getField("logicalWidth").getInt(info) > type.getField("logicalHeight").getInt(info);
        String setting = Platform.shell("wm", "user-rotation");
        int current = rotation(setting, turned);
        boolean fits = current % 2 == (wide == showsWide ? turned % 2 : 1 - turned % 2);
        // One that turns with the device, and is in the phone's shape already, stays as it is.
        if (!fits || !"free".equals(setting)) {
            lockRotation(setting, fits ? current : 1 - current % 2);
        }
    }

    /** The rotation an app that takes any gets: the one the setting locks, or else the one that shows. */
    private static int rotation(String setting, int shown) {
        return setting != null && setting.startsWith("lock ") ? Integer.parseInt(setting.substring(5)) : shown;
    }

    private void lockRotation(String setting, int rotation) {
        if (ownRotation == null) {
            ownRotation = setting;
        }
        phoneRotation = rotation;
        Platform.shell("wm", "user-rotation", "lock", String.valueOf(rotation));
    }

    /**
     * Locks the phone's rotation again when another came in its place: whether one had. The system remembers the one
     * locked as the home screen comes up, and puts it back as an app opens from there, whatever was locked in between.
     */
    synchronized boolean holdRotation() {
        if (ownRotation == null) {
            return false;
        }
        String setting = Platform.shell("wm", "user-rotation");
        if (rotation(setting, phoneRotation) == phoneRotation) {
            return false;
        }
        lockRotation(setting, phoneRotation);
        return true;
    }

    /** Puts back the rotation setting the device had before it was turned: {@code free}, or {@code lock} and a rotation. */
    private void restoreRotation() {
        if (ownRotation == null) {
            return;
        }
        Platform.shell(("wm user-rotation " + ownRotation).split(" "));
        ownRotation = null;
    }

    /** Hidden since Android 14: a mirror of the display clients see, scaled into the surface, which shell may make. */
    private VirtualDisplay mirror(String name, int width, int height, Surface surface) throws Exception {
        return (VirtualDisplay) DisplayManager.class
                .getMethod("createVirtualDisplay", String.class, int.class, int.class, int.class, Surface.class)
                .invoke(null, name, width, height, shown, surface);
    }

    private void drain(MediaCodec encoder, boolean hevc, VirtualDisplay source, Surface input) {
        MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
        byte[] config = null;
        try {
            while (running) {
                // Shorter than the encoder's repeats of a still screen are apart, so a pause's end shows whether it moves.
                int index = encoder.dequeueOutputBuffer(info, redrawDue ? 50_000 : 100_000);
                if (index == MediaCodec.INFO_TRY_AGAIN_LATER && !paused && (keyframeDue || redrawDue)) {
                    // The encoder repeats a still screen's last picture for a second only, and then has nothing to make
                    // the keyframe of. Taken off the mirror and put back, its surface gets the screen drawn once more;
                    // without the pause the two may cancel out. The same gets the change a paused encoder dropped.
                    boolean sync = keyframeDue;
                    keyframeDue = false;
                    redrawDue = false;
                    source.setSurface(null);
                    Thread.sleep(30);
                    if (sync) {
                        Bundle request = new Bundle();
                        request.putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0);
                        encoder.setParameters(request);
                    }
                    source.setSurface(input);
                }
                if (index < 0) {
                    continue;
                }
                ByteBuffer buffer = encoder.getOutputBuffer(index);
                byte[] data = new byte[info.size];
                buffer.get(data);
                encoder.releaseOutputBuffer(index, false);
                if ((info.flags & MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0) {
                    config = data;
                    continue;
                }
                if (data.length == 0) {
                    continue;
                }
                boolean keyframe = (info.flags & MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0;
                if (keyframe) {
                    keyframeDue = false;
                }
                // Encoders hand over the parameter sets once, before the first picture; later keyframes need them in
                // front for the phone to start decoding there.
                boolean bare = keyframe && config != null && !startsWithParameterSets(data, hevc);
                Platform.picture(keyframe, hevc, bare ? concat(config, data) : data);
            }
        } catch (Exception error) {
            if (running) {
                Platform.fail("encoder", error);
            }
        }
    }

    /** Whether the first unit is a VPS (HEVC) or an SPS (H.264), which the rest of the parameter sets follow. */
    private static boolean startsWithParameterSets(byte[] annexb, boolean hevc) {
        int at = annexb.length > 3 && annexb[2] == 1 ? 3 : 4;
        if (annexb.length <= at) {
            return false;
        }
        return hevc ? ((annexb[at] >> 1) & 0x3f) == 32 : (annexb[at] & 0x1f) == 7;
    }

    private static byte[] concat(byte[] first, byte[] second) {
        byte[] both = new byte[first.length + second.length];
        System.arraycopy(first, 0, both, 0, first.length);
        System.arraycopy(second, 0, both, first.length, second.length);
        return both;
    }
}
