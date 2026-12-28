package app.pinnace.platform;

import android.os.Binder;
import android.os.IBinder;
import android.os.Parcel;
import android.os.ParcelFileDescriptor;
import android.os.RemoteException;

import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.nio.charset.StandardCharsets;
import java.util.HashSet;
import java.util.Set;

/**
 * Tells when the device's motors run. What they do is in the vibrator service's dump only, which the shell user may
 * read; the Rust host makes sense of it.
 */
final class Vibration {
    private static final String LISTENER = "android.os.IVibratorStateListener";

    /** The motors that run now, by their ids. */
    private final Set<Integer> running = new HashSet<>();
    private final IBinder service;

    Vibration() throws Exception {
        service = (IBinder) Class.forName("android.os.ServiceManager").getMethod("getService", String.class).invoke(null, "vibrator_manager");
        try {
            listen();
        } catch (Exception error) {
            Platform.fail("vibration", error);
        }
    }

    private void listen() throws Exception {
        Object manager = Platform.service("vibrator_manager", "android.os.IVibratorManagerService");
        Class<?> type = Class.forName(LISTENER);
        Method register = manager.getClass().getMethod("registerVibratorStateListener", int.class, type);
        for (int id : (int[]) manager.getClass().getMethod("getVibratorIds").invoke(manager)) {
            Binder listener = new Binder() {
                @Override
                protected boolean onTransact(int code, Parcel data, Parcel reply, int flags) throws RemoteException {
                    if (code != FIRST_CALL_TRANSACTION) { // onVibrating, the only one there is.
                        return super.onTransact(code, data, reply, flags);
                    }
                    data.enforceInterface(LISTENER);
                    changed(id, data.readInt() != 0);
                    return true;
                }
            };
            // Called once at once with the motor's state.
            register.invoke(manager, id, Proxy.newProxyInstance(type.getClassLoader(), new Class<?>[] {type},
                    (proxy, method, args) -> method.getName().equals("asBinder") ? listener : null));
        }
    }

    private synchronized void changed(int id, boolean runs) {
        if (runs ? running.add(id) : running.remove(id)) {
            Platform.vibrating(!running.isEmpty());
        }
    }

    /** The service's dump up to its last vibrations: many times as much of no use comes after them. */
    String dump() throws IOException, RemoteException {
        ParcelFileDescriptor[] pipe = ParcelFileDescriptor.createPipe();
        try (BufferedReader reader = new BufferedReader(new InputStreamReader(
                new ParcelFileDescriptor.AutoCloseInputStream(pipe[0]), StandardCharsets.UTF_8))) {
            try (ParcelFileDescriptor end = pipe[1]) {
                service.dumpAsync(end.getFileDescriptor(), new String[0]);
            }
            StringBuilder dump = new StringBuilder();
            for (String line = reader.readLine(); line != null && !line.contains("Aggregated vibration history"); line = reader.readLine()) {
                dump.append(line).append('\n');
            }
            return dump.toString();
        }
    }
}
