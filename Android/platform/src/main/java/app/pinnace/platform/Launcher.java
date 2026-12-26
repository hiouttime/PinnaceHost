package app.pinnace.platform;

import android.app.ActivityManager;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.ColorSpace;
import android.graphics.drawable.Drawable;
import android.hardware.HardwareBuffer;
import android.os.Bundle;

import org.json.JSONArray;
import org.json.JSONObject;

import java.lang.reflect.Field;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.nio.charset.StandardCharsets;
import java.text.Collator;
import java.util.Arrays;
import java.util.Comparator;
import java.util.List;
import java.util.Map;

/**
 * The phone's launcher on an Android device: its apps are the launcher's, and its windows are the recent tasks, front
 * to back, as the overview shows them. An app's path is its launcher activity, as {@code package/.Activity}.
 */
final class Launcher {
    /** An app's icon goes out at 160 × 160, as the Mac's. */
    private static final int ICON = 160;
    /** A window's preview is at most this wide or tall, as the other hosts'. */
    private static final int THUMBNAIL = 600;
    private static final int MAX_TASKS = 32;

    static final byte OPENED = 0;
    static final byte NOT_INSTALLED = 1;
    static final byte OPEN_FAILED = 2;

    /** {@code TaskSnapshotManager.RESOLUTION_ANY}: the picture the overview keeps, at whichever size it is. */
    private static final int ANY_RESOLUTION = 3;

    private final PackageManager packages;
    private final ActivityManager activities;
    private final Object tasks;
    /** What keeps the tasks' pictures: a manager of their own since Android 16 QPR2, the task manager before. */
    private final Object snapshots;
    private final Method kept;
    private final Method take;

    Launcher(ShellContext context) throws Exception {
        packages = context.getPackageManager();
        activities = (ActivityManager) context.getSystemService(Context.ACTIVITY_SERVICE);
        tasks = Platform.service("activity_task", "android.app.IActivityTaskManager");
        Class<?> manager = optionalClass("android.window.TaskSnapshotManager");
        snapshots = manager != null ? manager.getMethod("getInstance").invoke(null) : tasks;
        // One of a kind wherever it is, its arguments differing: see keptSnapshot.
        kept = Arrays.stream(snapshots.getClass().getMethods())
                .filter(method -> method.getName().equals("getTaskSnapshot"))
                .findFirst().orElseThrow();
        // Android 17 renamed it between SDK 37.0 and 37.2, its arguments the same.
        List<String> names = List.of("takeSystemTaskSnapshot", "takeTaskSnapshot");
        take = Arrays.stream(snapshots.getClass().getMethods())
                .filter(method -> names.contains(method.getName()))
                .filter(method -> Arrays.equals(method.getParameterTypes(), new Class<?>[] {int.class, boolean.class}))
                .findFirst().orElseThrow();
    }

    /** The launcher's lists, as the host's JSON of them; windows take the shape of the display, {@code size}. */
    byte[] contents(int[] size) throws Exception {
        JSONArray windows = new JSONArray();
        for (ActivityManager.RecentTaskInfo task : recentTasks()) {
            ComponentName component = task.baseIntent.getComponent();
            String app = label(component.getPackageName());
            CharSequence title = task.taskDescription != null ? task.taskDescription.getLabel() : null;
            windows.put(new JSONObject()
                    .put("id", task.taskId)
                    // The phones tell apps apart by it: one number for each package, as a task outlives its process.
                    .put("pid", component.getPackageName().hashCode() & Integer.MAX_VALUE)
                    .put("title", title != null ? title.toString() : app)
                    .put("app_name", app)
                    .put("app_path", component.flattenToShortString())
                    .put("width", size[0])
                    .put("height", size[1]));
        }
        JSONArray apps = new JSONArray();
        packages.queryIntentActivities(launcherIntent(), 0).stream()
                .map(info -> Map.of(
                        "path", new ComponentName(info.activityInfo.packageName, info.activityInfo.name).flattenToShortString(),
                        "name", info.loadLabel(packages).toString(),
                        "file_name", info.activityInfo.packageName))
                .sorted(Comparator.comparing((Map<String, String> app) -> app.get("name"), Collator.getInstance()))
                .forEach(app -> apps.put(new JSONObject(app)));
        return new JSONObject().put("windows", windows).put("dock", new JSONArray()).put("apps", apps).toString().getBytes(StandardCharsets.UTF_8);
    }

    /** The activity's icon as a PNG, empty when the activity is gone. */
    byte[] icon(String path) throws Exception {
        ComponentName component = ComponentName.unflattenFromString(path);
        if (component == null) {
            return new byte[0];
        }
        Drawable drawable;
        try {
            drawable = packages.getActivityIcon(component);
        } catch (PackageManager.NameNotFoundException gone) {
            return new byte[0];
        }
        Bitmap bitmap = Bitmap.createBitmap(ICON, ICON, Bitmap.Config.ARGB_8888);
        drawable.setBounds(0, 0, ICON, ICON);
        drawable.draw(new Canvas(bitmap));
        return Platform.compress(bitmap, Bitmap.CompressFormat.PNG, 100);
    }

    /**
     * The task's picture as a JPEG: taken now when it is on screen, whose kept one is from when it was last left, else
     * the one the overview kept; empty when it has neither.
     */
    byte[] thumbnail(int task) throws Exception {
        Object taken = take.invoke(snapshots, task, false);
        Object snapshot = taken != null ? taken : keptSnapshot(task);
        if (snapshot == null) {
            return new byte[0];
        }
        // Android 17's getHardwareBuffer gives this process null; the picture is in mSnapshot on every version since 14.
        Field field = snapshot.getClass().getDeclaredField("mSnapshot");
        field.setAccessible(true);
        HardwareBuffer buffer = (HardwareBuffer) field.get(snapshot);
        ColorSpace space = (ColorSpace) snapshot.getClass().getMethod("getColorSpace").invoke(snapshot);
        Bitmap wrapped = buffer == null ? null : Bitmap.wrapHardwareBuffer(buffer, space);
        if (wrapped == null) {
            return new byte[0];
        }
        Bitmap software = wrapped.copy(Bitmap.Config.ARGB_8888, false);
        buffer.close();
        float shrink = Math.min(1f, (float) THUMBNAIL / Math.max(software.getWidth(), software.getHeight()));
        Bitmap small = Bitmap.createScaledBitmap(software, Math.round(software.getWidth() * shrink), Math.round(software.getHeight() * shrink), true);
        return Platform.compress(small, Bitmap.CompressFormat.JPEG, 80);
    }

    /**
     * The task's picture the overview kept, at whichever size: asked for at a resolution of the snapshot manager, by
     * isLowResolution before it, and on Android 14 also by takeSnapshotIfNeeded.
     */
    private Object keptSnapshot(int task) throws Exception {
        if (kept.getParameterTypes()[1] == int.class) {
            return kept.invoke(snapshots, task, ANY_RESOLUTION);
        }
        return kept.getParameterCount() == 3 ? kept.invoke(snapshots, task, false, false) : kept.invoke(snapshots, task, false);
    }

    /** Starts the app's launcher activity, or brings its task forward as the launcher does: {@code [u8 status][detail]}. */
    byte[] open(String path) throws Exception {
        ComponentName component = ComponentName.unflattenFromString(path);
        if (component == null || !installed(component)) {
            return status(NOT_INSTALLED, path);
        }
        // New task, reset if needed: the flags the launcher starts an app with.
        String output = Platform.shell("am", "start", "-W", "-n", component.flattenToShortString(),
                "-a", Intent.ACTION_MAIN, "-c", Intent.CATEGORY_LAUNCHER, "-f", "0x10200000");
        if (output == null || output.contains("Error")) {
            return status(OPEN_FAILED, output == null ? "am start failed" : output);
        }
        return status(OPENED, "");
    }

    /** Brings the task forward, as the overview does: false when it is gone. */
    boolean show(int task) throws Exception {
        // A task swiped away comes back as a new one, so only a task still in the overview is shown.
        if (recentTasks().stream().noneMatch(info -> info.taskId == task)) {
            return false;
        }
        try {
            int result = (int) tasks.getClass().getMethod("startActivityFromRecents", int.class, Bundle.class).invoke(tasks, task, null);
            return result >= 0;
        } catch (InvocationTargetException gone) {
            Platform.log("Task " + task + " won't come forward: " + gone.getCause());
            return false;
        }
    }

    /** Removes the task, as swiping it away in the overview does: false when it is still there. */
    boolean close(int task) throws Exception {
        return (boolean) tasks.getClass().getMethod("removeTask", int.class).invoke(tasks, task);
    }

    /** Closes the task in front, unless the home screen is. */
    boolean closeFront() throws Exception {
        List<ActivityManager.RunningTaskInfo> running = activities.getRunningTasks(1);
        return running.isEmpty() || isHome(running.get(0).baseIntent) || close(running.get(0).taskId);
    }

    private List<ActivityManager.RecentTaskInfo> recentTasks() {
        int ignoreUnavailable = 0x0002;
        return activities.getRecentTasks(MAX_TASKS, ignoreUnavailable).stream()
                .filter(task -> task.baseIntent.getComponent() != null && !isHome(task.baseIntent))
                .toList();
    }

    private static Class<?> optionalClass(String name) {
        try {
            return Class.forName(name);
        } catch (ClassNotFoundException missing) {
            return null;
        }
    }

    private static boolean isHome(Intent intent) {
        return intent.hasCategory(Intent.CATEGORY_HOME);
    }

    private boolean installed(ComponentName component) {
        try {
            packages.getActivityInfo(component, 0);
            return true;
        } catch (PackageManager.NameNotFoundException gone) {
            return false;
        }
    }

    private String label(String packageName) {
        try {
            return packages.getApplicationLabel(packages.getApplicationInfo(packageName, 0)).toString();
        } catch (PackageManager.NameNotFoundException gone) {
            return packageName;
        }
    }

    private static Intent launcherIntent() {
        return new Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER);
    }

    private static byte[] status(byte status, String detail) {
        byte[] text = detail.getBytes(StandardCharsets.UTF_8);
        byte[] body = new byte[text.length + 1];
        body[0] = status;
        System.arraycopy(text, 0, body, 1, text.length);
        return body;
    }
}
