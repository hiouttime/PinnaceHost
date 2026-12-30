package app.pinnace.platform;

import android.app.ActivityManager;
import android.app.ActivityOptions;
import android.content.ActivityNotFoundException;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.pm.LauncherApps;
import android.content.pm.LauncherApps.ShortcutQuery;
import android.content.pm.PackageManager;
import android.content.pm.ShortcutInfo;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.ColorSpace;
import android.graphics.Path;
import android.graphics.drawable.AdaptiveIconDrawable;
import android.graphics.drawable.Drawable;
import android.hardware.HardwareBuffer;
import android.net.Uri;
import android.os.Binder;
import android.os.Build;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.os.Process;
import android.os.RemoteException;
import android.provider.Settings;
import android.util.Base64;
import android.util.DisplayMetrics;
import android.view.SurfaceControl;

import org.json.JSONArray;
import org.json.JSONObject;

import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.text.Collator;
import java.util.Arrays;
import java.util.Comparator;
import java.util.List;
import java.util.Map;
import java.util.Optional;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * The phone's launcher on an Android device: its apps are the launcher's, and its windows are the recent tasks, front
 * to back, as the overview shows them. In the Dock's place, as it has none, are the apps those windows are of: the
 * running ones. An app's path is its launcher activity, as {@code package/.Activity}. What it opens comes up on the
 * display clients see, and the app in front is that display's.
 */
final class Launcher {
    /** An app's icon goes out at 160 × 160, as the Mac's. */
    private static final int ICON = 160;
    /** A shortcut's icon goes out at 96 × 96, what it is drawn at on the densest phones. */
    private static final int SHORTCUT_ICON = 96;
    /** A window's preview is at most this wide or tall, as the other hosts'. */
    private static final int THUMBNAIL = 600;
    private static final int MAX_TASKS = 32;

    static final byte OPENED = 0;
    static final byte NOT_INSTALLED = 1;
    static final byte OPEN_FAILED = 2;

    /** {@code TaskSnapshotManager.RESOLUTION_ANY}: the picture the overview keeps, at whichever size it is. */
    private static final int ANY_RESOLUTION = 3;
    /** {@code UserHandle.USER_CURRENT}: whoever uses the device now. */
    private static final int CURRENT_USER = -2;
    private static final String DRAWN_LISTENER = "android.window.IWindowContainerTransactionCallback";

    private final ShellContext context;
    private final Screen screen;
    private final PackageManager packages;
    private final ActivityManager activities;
    private final LauncherApps launchers;
    private final Object tasks;
    private final Method running;
    private final Method start;
    private final Object windows;
    /** Returns once no switch is under way and nothing of one moves any more, or after 5 s. */
    private final Method settle;
    /** What keeps the tasks' pictures: a manager of their own since Android 16 QPR2, the task manager before. */
    private final Object snapshots;
    private final Method kept;
    private final Method take;

    Launcher(ShellContext context, Screen screen) throws Exception {
        this.context = context;
        this.screen = screen;
        packages = context.getPackageManager();
        activities = (ActivityManager) context.getSystemService(Context.ACTIVITY_SERVICE);
        launchers = (LauncherApps) context.getSystemService(Context.LAUNCHER_APPS_SERVICE);
        tasks = Platform.service("activity_task", "android.app.IActivityTaskManager");
        running = tasks.getClass().getMethod("getTasks", int.class, boolean.class, boolean.class, int.class);
        start = Arrays.stream(tasks.getClass().getMethods())
                .filter(method -> method.getName().equals("startActivityAsUser"))
                .findFirst().orElseThrow();
        windows = Platform.service("window", "android.view.IWindowManager");
        settle = windows.getClass().getMethod("syncInputTransactions", boolean.class);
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
        List<ActivityManager.RecentTaskInfo> recent = recentTasks();
        JSONArray windows = new JSONArray();
        for (ActivityManager.RecentTaskInfo task : recent) {
            ComponentName component = task.baseIntent.getComponent();
            String app = label(component.getPackageName());
            CharSequence title = task.taskDescription != null ? task.taskDescription.getLabel() : null;
            windows.put(new JSONObject()
                    .put("id", task.taskId)
                    .put("pid", number(component.getPackageName()))
                    .put("title", title != null ? title.toString() : app)
                    .put("app_name", app)
                    .put("app_path", component.flattenToShortString())
                    .put("width", size[0])
                    .put("height", size[1]));
        }
        List<String> open = recent.stream().map(task -> task.baseIntent.getComponent().getPackageName()).distinct().toList();
        JSONArray dock = new JSONArray();
        for (String app : open) {
            Intent launch = packages.getLaunchIntentForPackage(app);
            // Some windows are of a part of the system that no launcher shows.
            if (launch != null) {
                dock.put(new JSONObject()
                        .put("path", launch.getComponent().flattenToShortString())
                        .put("name", label(app))
                        .put("is_running", true));
            }
        }
        JSONArray apps = new JSONArray();
        packages.queryIntentActivities(launcherIntent(), 0).stream()
                .map(info -> Map.of(
                        "path", new ComponentName(info.activityInfo.packageName, info.activityInfo.name).flattenToShortString(),
                        "name", info.loadLabel(packages).toString(),
                        "file_name", info.activityInfo.packageName))
                .sorted(Comparator.comparing((Map<String, String> app) -> app.get("name"), Collator.getInstance()))
                .forEach(app -> apps.put(new JSONObject(app)));
        return new JSONObject().put("windows", windows).put("dock", dock).put("apps", apps).toString().getBytes(StandardCharsets.UTF_8);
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
        return png(drawable, ICON, false);
    }

    /**
     * The shortcuts of the app at {@code path}, or without one of the app in front, as the host's JSON of them, in the
     * order the device's launcher shows them when the app's icon is held: the app's fixed ones first. Empty when there is
     * no such app.
     */
    byte[] shortcuts(String path) throws Exception {
        Optional<String> app = path.isEmpty() ? front()
                : Optional.ofNullable(ComponentName.unflattenFromString(path)).map(ComponentName::getPackageName);
        if (app.isEmpty()) {
            return new byte[0];
        }
        ShortcutQuery query = new ShortcutQuery()
                .setPackage(app.get())
                .setQueryFlags(ShortcutQuery.FLAG_MATCH_MANIFEST | ShortcutQuery.FLAG_MATCH_DYNAMIC);
        List<ShortcutInfo> found = launchers.getShortcuts(query, Process.myUserHandle()).stream()
                .filter(ShortcutInfo::isEnabled)
                .sorted(Comparator.comparing(ShortcutInfo::isDynamic).thenComparing(ShortcutInfo::getRank))
                .toList();
        JSONArray shortcuts = new JSONArray();
        for (ShortcutInfo shortcut : found) {
            Drawable icon = launchers.getShortcutIconDrawable(shortcut, DisplayMetrics.DENSITY_XHIGH);
            shortcuts.put(new JSONObject()
                    .put("id", shortcut.getPackage() + "/" + shortcut.getId())
                    .put("title", shortcut.getShortLabel())
                    .putOpt("icon", icon == null ? null : Base64.encodeToString(png(icon, SHORTCUT_ICON, icon instanceof AdaptiveIconDrawable), Base64.NO_WRAP)));
        }
        return shortcuts.toString().getBytes(StandardCharsets.UTF_8);
    }

    /** Opens the shortcut {@code package/id}, as the device's launcher does, answering as {@link #open} does. */
    byte[] openShortcut(String shortcut) {
        String[] parts = shortcut.split("/", 2);
        // The shell has no window, so an app that isn't on screen opens only by the shell's permission to start one from
        // the background, which since Android 16 has to be asked for by its own mode.
        Bundle options = ActivityOptions.makeBasic()
                .setLaunchDisplayId(screen.shown())
                .setPendingIntentBackgroundActivityStartMode(Build.VERSION.SDK_INT >= Build.VERSION_CODES.BAKLAVA
                        ? ActivityOptions.MODE_BACKGROUND_ACTIVITY_START_ALLOW_ALWAYS
                        : ActivityOptions.MODE_BACKGROUND_ACTIVITY_START_ALLOWED)
                .toBundle();
        try {
            launchers.startShortcut(parts[0], parts[1], null, options, Process.myUserHandle());
            return status(OPENED, "");
        } catch (ActivityNotFoundException | IllegalStateException refused) {
            return status(OPEN_FAILED, String.valueOf(refused.getMessage()));
        }
    }

    /** {@code round} cuts the icon to a circle, as launchers show a shortcut's: the mask the shell gets is a full square. */
    private static byte[] png(Drawable drawable, int size, boolean round) {
        Bitmap bitmap = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888);
        drawable.setBounds(0, 0, size, size);
        Canvas canvas = new Canvas(bitmap);
        if (round) {
            Path circle = new Path();
            circle.addCircle(size / 2f, size / 2f, size / 2f, Path.Direction.CW);
            canvas.clipPath(circle);
        }
        drawable.draw(canvas);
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

    /**
     * Starts the app's launcher activity, or brings its task forward as the launcher does, and waits until it is there:
     * {@code [u8 status][detail]}.
     */
    byte[] open(String path) throws Exception {
        ComponentName component = ComponentName.unflattenFromString(path);
        if (component == null || !installed(component)) {
            return status(NOT_INSTALLED, path);
        }
        // The flags the launcher starts an app with.
        byte[] answer = launch(launcherIntent().setComponent(component)
                .setFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_RESET_TASK_IF_NEEDED));
        settle.invoke(windows, true);
        return answer;
    }

    /**
     * Waits until the apps on the display clients see are drawn as it is now, those that start again for it as well:
     * 5 seconds at most. The system tells that of a change to their tasks, so it is handed one that changes nothing.
     */
    void awaitDrawn() throws Exception {
        CountDownLatch drawn = new CountDownLatch(1);
        Binder listener = new Binder() {
            @Override
            protected boolean onTransact(int code, Parcel data, Parcel reply, int flags) throws RemoteException {
                if (code != FIRST_CALL_TRANSACTION) { // onTransactionReady, the only one there is.
                    return super.onTransact(code, data, reply, flags);
                }
                data.enforceInterface(DRAWN_LISTENER);
                data.readInt();
                // The new pictures, which the system holds back until they are applied here.
                try (SurfaceControl.Transaction pictures = data.readTypedObject(SurfaceControl.Transaction.CREATOR)) {
                    pictures.apply();
                }
                drawn.countDown();
                return true;
            }
        };
        Class<?> type = Class.forName("android.window.WindowContainerTransaction");
        Object nothing = type.getConstructor().newInstance();
        @SuppressWarnings("unchecked")
        Map<IBinder, Object> changes = (Map<IBinder, Object>) type.getMethod("getChanges").invoke(nothing);
        Constructor<?> change = Class.forName("android.window.WindowContainerTransaction$Change").getDeclaredConstructor();
        change.setAccessible(true);
        for (Object task : (List<?>) tasks.getClass().getMethod("getAllRootTaskInfosOnDisplay", int.class).invoke(tasks, screen.shown())) {
            Object token = task.getClass().getField("token").get(task);
            changes.put((IBinder) token.getClass().getMethod("asBinder").invoke(token), change.newInstance());
        }
        Class<?> told = Class.forName(DRAWN_LISTENER);
        Object organizer = tasks.getClass().getMethod("getWindowOrganizerController").invoke(tasks);
        organizer.getClass().getMethod("applySyncTransaction", type, told).invoke(organizer, nothing,
                Proxy.newProxyInstance(told.getClassLoader(), new Class<?>[] {told},
                        (proxy, method, args) -> method.getName().equals("asBinder") ? listener : null));
        drawn.await(5, TimeUnit.SECONDS);
    }

    /** Starts the intent on the display clients see: {@code [u8 status][detail]}. */
    private byte[] launch(Intent intent) throws Exception {
        try {
            // Asked as am does, without a caller: LauncherApps names this process as one, and the system knows no such app.
            int result = (int) start.invoke(tasks, null, ShellContext.PACKAGE, null, intent, null, null, null, 0, 0, null,
                    straight(screen.shown()), CURRENT_USER);
            // What the system answers when it did start something, or had it in front already, is 0 to 99.
            return result >= 0 && result <= 99 ? status(OPENED, "") : status(OPEN_FAILED, "start result " + result);
        } catch (InvocationTargetException refused) {
            return status(OPEN_FAILED, String.valueOf(refused.getCause().getMessage()));
        }
    }

    /** The package of the app in front; none when the home screen or the overview is. */
    Optional<String> front() throws Exception {
        return frontTask(screen.shown()).map(task -> task.baseIntent.getComponent().getPackageName());
    }

    /** The task of the app in front on the display; none when the home screen or the overview is. */
    private Optional<ActivityManager.RunningTaskInfo> frontTask(int display) throws Exception {
        return topTask(display).filter(task -> task.baseIntent.getComponent() != null && !isHome(task.baseIntent));
    }

    /** The task in front on the display, be it the home screen's. */
    private Optional<ActivityManager.RunningTaskInfo> topTask(int display) throws Exception {
        List<?> top = (List<?>) running.invoke(tasks, 1, false, false, display);
        return top.stream().map(ActivityManager.RunningTaskInfo.class::cast).findFirst();
    }

    /** Takes the app in front on one display to another, as it is; a home screen in front stays where it is. */
    void carry(int from, int to) throws Exception {
        if (from == to) {
            return;
        }
        Optional<ActivityManager.RunningTaskInfo> front = frontTask(from);
        if (front.isPresent()) {
            bring(front.get().taskId, to);
        }
    }

    /** Gives the display the focus, without which the keys sent to it are lost. Only one display has it. */
    void focus(int display) throws Exception {
        Optional<ActivityManager.RunningTaskInfo> top = topTask(display);
        if (top.isPresent()) {
            tasks.getClass().getMethod("setFocusedTask", int.class).invoke(tasks, top.get().taskId);
        }
    }

    /** Goes to the home screen of a {@link Tablet}, which the Home key doesn't on every device. */
    void goHome() throws Exception {
        launch(new Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_SECONDARY_HOME)
                .setFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_RESET_TASK_IF_NEEDED));
    }

    /** An app as the host hears of it in front: {@code [u32 number][name]}. */
    byte[] describe(String packageName) {
        byte[] name = label(packageName).getBytes(StandardCharsets.UTF_8);
        return ByteBuffer.allocate(4 + name.length).putInt(number(packageName)).put(name).array();
    }

    /**
     * Opens the system's page about the app in front, answering as {@link #open} does; with the home screen in front
     * there is none to open.
     */
    byte[] appInfo() throws Exception {
        Optional<String> app = front();
        if (app.isEmpty()) {
            return status(OPENED, "");
        }
        // The flags the launcher opens it with.
        return launch(new Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", app.get(), null))
                .setFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TASK));
    }

    /** Brings the task forward, as the overview does, and waits until it is there: false when it is gone. */
    boolean show(int task) throws Exception {
        // A task swiped away comes back as a new one, so only a task still in the overview is shown.
        if (recentTasks().stream().noneMatch(info -> info.taskId == task)) {
            return false;
        }
        boolean came = bring(task, screen.shown());
        if (came) {
            settle.invoke(windows, true);
        }
        return came;
    }

    private boolean bring(int task, int display) throws Exception {
        try {
            int result = (int) tasks.getClass().getMethod("startActivityFromRecents", int.class, Bundle.class).invoke(tasks, task, straight(display));
            return result >= 0;
        } catch (InvocationTargetException gone) {
            Platform.log("Task " + task + " won't come forward: " + gone.getCause());
            return false;
        }
    }

    /**
     * How an app comes to the front of the display: straight away, with no animation for this one switch and no splash
     * screen, so the app is there once it has drawn. The keys are ActivityOptions' own, for its hidden
     * makeCustomTaskAnimation and setDisableStartingWindow. A task whose process is gone gets a splash screen all the
     * same, and counts as there with it.
     */
    private Bundle straight(int display) {
        Bundle options = ActivityOptions.makeCustomAnimation(context, 0, 0).setLaunchDisplayId(display).toBundle();
        options.putBoolean("android:activity.overrideTaskTransition", true);
        options.putBoolean("android.activity.disableStarting", true);
        return options;
    }

    /** Removes the task, as swiping it away in the overview does: false when it is still there. */
    boolean close(int task) throws Exception {
        return (boolean) tasks.getClass().getMethod("removeTask", int.class).invoke(tasks, task);
    }

    /** Closes the task in front, unless the home screen is. */
    boolean closeFront() throws Exception {
        Optional<ActivityManager.RunningTaskInfo> front = frontTask(screen.shown());
        return front.isEmpty() || close(front.get().taskId);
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

    /** The phones tell apps apart by it: one number for each package, as a task outlives its process. */
    private static int number(String packageName) {
        return packageName.hashCode() & Integer.MAX_VALUE;
    }

    private static boolean isHome(Intent intent) {
        return intent.hasCategory(Intent.CATEGORY_HOME) || intent.hasCategory(Intent.CATEGORY_SECONDARY_HOME);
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
