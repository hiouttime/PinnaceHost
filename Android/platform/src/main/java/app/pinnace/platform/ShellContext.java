package app.pinnace.platform;

import android.app.Application;
import android.app.Instrumentation;
import android.content.AttributionSource;
import android.content.Context;
import android.content.ContextWrapper;
import android.content.pm.ApplicationInfo;
import android.os.Process;

import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.util.List;

/**
 * A context that is the shell package, for the framework classes that want one: the sound's recorder, the clipboard and
 * the apps' names and icons. app_process runs without an app, so this first stands up the ActivityThread an app would
 * have, bound to the shell package, as scrcpy does. Made on the main thread, whose looper the framework's handlers use.
 */
final class ShellContext extends ContextWrapper {
    static final String PACKAGE = "com.android.shell";
    private static final List<String> ASK_AS_SHELL = List.of(Context.CLIPBOARD_SERVICE, Context.ACTIVITY_SERVICE,
            Context.LAUNCHER_APPS_SERVICE, Context.CONNECTIVITY_SERVICE, Context.WALLPAPER_SERVICE);

    private ShellContext(Context system) {
        super(system);
    }

    static ShellContext create() throws Exception {
        Class<?> threadClass = Class.forName("android.app.ActivityThread");
        Constructor<?> constructor = threadClass.getDeclaredConstructor();
        constructor.setAccessible(true);
        Object thread = constructor.newInstance();
        set(threadClass, null, "sCurrentActivityThread", thread);
        set(threadClass, thread, "mSystemThread", true);
        // The system context reads the configuration through this, which an app gets as it binds.
        Class<?> controllerClass = Class.forName("android.app.ConfigurationController");
        Constructor<?> controller = controllerClass.getDeclaredConstructor(Class.forName("android.app.ActivityThreadInternal"));
        controller.setAccessible(true);
        set(threadClass, thread, "mConfigurationController", controller.newInstance(thread));
        // The package the framework names as this process's, such as to app ops.
        Class<?> bindDataClass = Class.forName("android.app.ActivityThread$AppBindData");
        Constructor<?> bindData = bindDataClass.getDeclaredConstructor();
        bindData.setAccessible(true);
        Object bound = bindData.newInstance();
        ApplicationInfo info = new ApplicationInfo();
        info.packageName = PACKAGE;
        set(bindDataClass, bound, "appInfo", info);
        set(threadClass, thread, "mBoundApplication", bound);
        Method systemContext = threadClass.getDeclaredMethod("getSystemContext");
        systemContext.setAccessible(true);
        ShellContext context = new ShellContext((Context) systemContext.invoke(thread));
        set(threadClass, thread, "mInitialApplication", Instrumentation.newApplication(Application.class, context));
        return context;
    }

    @Override
    public String getPackageName() {
        return PACKAGE;
    }

    @Override
    public String getOpPackageName() {
        return PACKAGE;
    }

    @Override
    public AttributionSource getAttributionSource() {
        return new AttributionSource.Builder(Process.SHELL_UID).setPackageName(PACKAGE).build();
    }

    @Override
    public Context getApplicationContext() {
        return this;
    }

    /**
     * The system context makes the clipboard's, the activity manager's, the launchers', the networks' and the
     * wallpapers' with itself, so they would ask in the system's name; they ask in the shell's instead.
     */
    @Override
    public Object getSystemService(String name) {
        Object service = super.getSystemService(name);
        if (service != null && ASK_AS_SHELL.contains(name)) {
            try {
                set(service.getClass(), service, "mContext", this);
            } catch (ReflectiveOperationException error) {
                throw new IllegalStateException(error);
            }
        }
        return service;
    }

    private static void set(Class<?> type, Object target, String name, Object value) throws ReflectiveOperationException {
        Field field = type.getDeclaredField(name);
        field.setAccessible(true);
        field.set(target, value);
    }
}
