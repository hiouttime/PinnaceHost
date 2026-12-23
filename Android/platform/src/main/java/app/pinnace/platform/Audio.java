package app.pinnace.platform;

import android.media.AudioFormat;
import android.media.AudioRecord;
import android.media.MediaRecorder;

import java.util.Arrays;

/**
 * The device's sound while a phone listens, handed to the host 10 ms at a time as 16-bit stereo at 48 kHz. It comes from
 * the remote submix, which takes it off the device's own speaker meanwhile, as the Mac host mutes the Mac.
 */
final class Audio {
    private static final int RATE = 48_000;
    /** 10 ms of 16-bit stereo: one packet's worth, which the host encodes as it comes. */
    private static final int CHUNK = 480 * 2 * 2;

    private final ShellContext context;
    private AudioRecord record;
    private Thread reading;

    Audio(ShellContext context) {
        this.context = context;
    }

    void set(boolean on) throws Exception {
        if (on == (record != null)) {
            return;
        }
        if (!on) {
            // Stopping ends the blocked read.
            record.stop();
            reading.join();
            record.release();
            record = null;
            return;
        }
        AudioFormat format = new AudioFormat.Builder()
                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                .setSampleRate(RATE)
                .setChannelMask(AudioFormat.CHANNEL_IN_STEREO)
                .build();
        int buffer = AudioRecord.getMinBufferSize(RATE, AudioFormat.CHANNEL_IN_STEREO, AudioFormat.ENCODING_PCM_16BIT);
        AudioRecord started = new AudioRecord.Builder()
                .setContext(context)
                .setAudioSource(MediaRecorder.AudioSource.REMOTE_SUBMIX)
                .setAudioFormat(format)
                .setBufferSizeInBytes(Math.max(buffer, CHUNK) * 8)
                .build();
        started.startRecording();
        record = started;
        reading = new Thread(() -> read(started), "audio");
        reading.start();
    }

    private static void read(AudioRecord record) {
        byte[] chunk = new byte[CHUNK];
        while (record.getRecordingState() == AudioRecord.RECORDSTATE_RECORDING) {
            int read = record.read(chunk, 0, CHUNK, AudioRecord.READ_BLOCKING);
            if (read < 0 && record.getRecordingState() == AudioRecord.RECORDSTATE_RECORDING) {
                Platform.log("The sound stopped: " + read);
                return;
            }
            if (read > 0) {
                Platform.sound(Arrays.copyOf(chunk, read));
            }
        }
    }
}
