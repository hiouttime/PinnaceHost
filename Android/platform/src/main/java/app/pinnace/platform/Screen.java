package app.pinnace.platform;

import android.graphics.Bitmap;
import android.graphics.PixelFormat;
import android.hardware.display.DisplayManager;
import android.hardware.display.VirtualDisplay;
import android.media.Image;
import android.media.ImageReader;
import android.media.MediaCodec;
import android.media.MediaCodecInfo;
import android.media.MediaCodecList;
import android.media.MediaFormat;
import android.os.Bundle;
import android.os.SystemClock;
import android.view.Surface;

import java.lang.reflect.Method;
import java.nio.ByteBuffer;
import java.util.Arrays;

/**
 * Mirrors the built-in display into an HEVC or H.264 encoder and hands each picture to the host, starting it again at
 * the new size when the display turns. It also takes the display's still preview, and turns the display to the
 * operating phone's shape.
 */
final class Screen {
    // Every phone encoder takes 1920 on the long side; past it some refuse to configure.
    private static final int LONG_SIDE = 1920;
    /** The preview's long side at most, as the other hosts' are at most 1280 wide. */
    private static final int PREVIEW = 1280;

    private final Object displays;
    private final Method displayInfo;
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
    /** The device's own rotation setting, as {@code wm user-rotation} prints it, while the phone's shape overrides it. */
    private String ownRotation;

    Screen() throws Exception {
        Class<?> global = Class.forName("android.hardware.display.DisplayManagerGlobal");
        displays = global.getMethod("getInstance").invoke(null);
        displayInfo = global.getMethod("getDisplayInfo", int.class);
    }

    /** The built-in display's size in pixels, as it is turned now. */
    int[] logicalSize() throws Exception {
        Object info = displayInfo.invoke(displays, 0);
        Class<?> type = info.getClass();
        return new int[] {type.getField("logicalWidth").getInt(info), type.getField("logicalHeight").getInt(info)};
    }

    /** The size pictures are encoded at: the display's, its long side capped, both sides multiples of 8. */
    int[] videoSize() throws Exception {
        int[] logical = logicalSize();
        float scale = Math.min(1f, (float) LONG_SIDE / Math.max(logical[0], logical[1]));
        return new int[] {Math.round(logical[0] * scale) & ~7, Math.round(logical[1] * scale) & ~7};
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

    synchronized void start(boolean hevc, int bitrate, int fps) throws Exception {
        stop();
        this.hevc = hevc;
        this.bitrate = bitrate;
        this.fps = fps;
        int[] size = videoSize();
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
        format.setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 10);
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
            start(hevc, bitrate, fps);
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

    /** The display as it is now, as a JPEG; empty when no picture comes within a second, as when the screen is off. */
    byte[] preview() throws Exception {
        int[] logical = logicalSize();
        float scale = Math.min(1f, (float) PREVIEW / Math.max(logical[0], logical[1]));
        int width = Math.round(logical[0] * scale);
        int height = Math.round(logical[1] * scale);
        ImageReader reader = ImageReader.newInstance(width, height, PixelFormat.RGBA_8888, 2);
        VirtualDisplay display = mirror("pinnace-preview", width, height, reader.getSurface());
        try {
            Image image = reader.acquireLatestImage();
            for (long until = SystemClock.uptimeMillis() + 1000; image == null && SystemClock.uptimeMillis() < until; image = reader.acquireLatestImage()) {
                Thread.sleep(16);
            }
            if (image == null) {
                return new byte[0];
            }
            // Rows may be padded past the picture's width.
            Image.Plane plane = image.getPlanes()[0];
            Bitmap padded = Bitmap.createBitmap(plane.getRowStride() / plane.getPixelStride(), height, Bitmap.Config.ARGB_8888);
            padded.copyPixelsFromBuffer(plane.getBuffer());
            image.close();
            return Platform.compress(Bitmap.createBitmap(padded, 0, 0, width, height), Bitmap.CompressFormat.JPEG, 80);
        } finally {
            display.release();
            reader.close();
        }
    }

    /**
     * Turns the display to the phone's shape, wide or tall, when it is the other, as the other hosts size their
     * display to the phone. The device's own setting comes back with {@link #restoreRotation}.
     */
    synchronized void orient(boolean wide) throws Exception {
        int[] size = logicalSize();
        if (wide == size[0] > size[1]) {
            return;
        }
        if (ownRotation == null) {
            ownRotation = Platform.shell("wm", "user-rotation");
        }
        Object info = displayInfo.invoke(displays, 0);
        int rotation = info.getClass().getField("rotation").getInt(info);
        Platform.shell("wm", "user-rotation", "lock", rotation % 2 == 0 ? "1" : "0");
    }

    /** Puts back the rotation setting the device had before {@link #orient}: {@code free}, or {@code lock} and a rotation. */
    synchronized void restoreRotation() {
        if (ownRotation == null) {
            return;
        }
        Platform.shell(("wm user-rotation " + ownRotation).split(" "));
        ownRotation = null;
    }

    /** Hidden since Android 14: a mirror of display 0 scaled into the surface, which shell may make. */
    private static VirtualDisplay mirror(String name, int width, int height, Surface surface) throws Exception {
        return (VirtualDisplay) DisplayManager.class
                .getMethod("createVirtualDisplay", String.class, int.class, int.class, int.class, Surface.class)
                .invoke(null, name, width, height, 0, surface);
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
                    keyframeDue = false;
                    redrawDue = false;
                    source.setSurface(null);
                    Thread.sleep(30);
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
