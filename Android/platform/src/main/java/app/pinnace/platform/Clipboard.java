package app.pinnace.platform;

import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;

/** The device's clipboard as text: the operating phone's copies go onto it, and what is copied on the device goes to the phone. */
final class Clipboard {
    private final ClipboardManager manager;
    /**
     * The text the phone and the device both have: what the phone put there goes back to no one, and the device
     * telling of one copy twice reaches the phone once.
     */
    private String shared;

    /** Listens from the main thread's looper, which the shell context's clipboard calls back on. */
    Clipboard(ShellContext context) {
        manager = (ClipboardManager) context.getSystemService(Context.CLIPBOARD_SERVICE);
        manager.addPrimaryClipChangedListener(this::changed);
    }

    synchronized void put(String text) {
        shared = text;
        manager.setPrimaryClip(ClipData.newPlainText(null, text));
    }

    private synchronized void changed() {
        ClipData clip = manager.getPrimaryClip();
        CharSequence text = clip == null || clip.getItemCount() == 0 ? null : clip.getItemAt(0).getText();
        if (text == null || text.toString().equals(shared)) {
            return;
        }
        shared = text.toString();
        Platform.copied(shared);
    }
}
