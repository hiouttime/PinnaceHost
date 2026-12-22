package com.pinnace.platform;

import android.content.Intent;
import android.os.Binder;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.os.RemoteException;

import java.lang.reflect.Method;
import java.nio.ByteBuffer;
import java.util.Arrays;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;
import java.util.function.Consumer;

/**
 * Switches the device to Pinnace's input method (the app in {@code Host/Android/app}) for a stream, and back after it.
 * Through it text in any script reaches the focused editor, the device's own keyboard stays down, and the editor's
 * frame and caret come back for the phone to raise its keyboard. A hardware keyboard would keep the device's keyboard
 * down too, but attaching one is a configuration change that restarts the foreground app before Android 17, and its
 * keys go through the device's input method, which composes them. Without the app, input is injected as before.
 */
final class Keyboard {
    private static final long LINK_TIMEOUT_S = 5;
    /** A {@code TEXT_INPUT} body of zeros: focus left every editor. */
    private static final byte[] LEFT = new byte[34];

    private final ExecutorService switching = Executors.newSingleThreadExecutor();
    private final Binder host = new Binder() {
        @Override
        protected boolean onTransact(int code, Parcel data, Parcel reply, int flags) throws RemoteException {
            switch (code) {
                case KeyboardWire.READY:
                    link(data.readStrongBinder());
                    return true;
                case KeyboardWire.FOCUS:
                    ByteBuffer body = ByteBuffer.allocate(LEFT.length).put((byte) data.readInt());
                    for (int i = 0; i < 4; i++) {
                        body.putFloat(data.readFloat());
                    }
                    body.put((byte) data.readInt());
                    for (int i = 0; i < 4; i++) {
                        body.putFloat(data.readFloat());
                    }
                    Platform.textInput(body.array());
                    return true;
                default:
                    return super.onTransact(code, data, reply, flags);
            }
        }
    };
    private volatile IBinder inputMethod;
    private volatile CountDownLatch linked = new CountDownLatch(1);
    /** The input method to go back to while switched, empty when there was none but this one; null when not switched. */
    private volatile String previous;

    void start() {
        queue(this::activate);
    }

    void stop() {
        queue(this::deactivate);
    }

    /** Puts the device's keyboard back as the process ends, waiting a little for it. */
    void finish() {
        queue(this::deactivate);
        switching.shutdown();
        try {
            switching.awaitTermination(3, TimeUnit.SECONDS);
        } catch (InterruptedException ending) {
            // Ending anyway; the input method gives itself back when this process is gone.
        }
    }

    /** Whether an editor took the text. */
    boolean text(String text) {
        return call(KeyboardWire.TEXT, data -> data.writeString(text));
    }

    /** Whether an editor took the key, which then stays in order with the text. */
    boolean key(int action, int code, int meta) {
        return call(KeyboardWire.KEY, data -> {
            data.writeInt(action);
            data.writeInt(code);
            data.writeInt(meta);
        });
    }

    void leave() {
        call(KeyboardWire.LEAVE, data -> {});
    }

    /**
     * Hands the input method this process's binder before switching to it, so it never runs without a host, and
     * tells it the input method to give back to should this process die.
     */
    private void activate() throws Exception {
        if (previous != null) {
            return;
        }
        String current = Platform.shell("settings", "get", "secure", "default_input_method");
        if (Platform.shell("cmd", "input_method", "ime", "enable", KeyboardWire.INPUT_METHOD) == null) {
            Platform.log("Pinnace's input method is not installed; typing goes in as key presses");
            return;
        }
        boolean none = current == null || current.equals("null") || current.equals(KeyboardWire.INPUT_METHOD);
        linked = new CountDownLatch(1);
        broadcast(none ? null : current);
        if (!linked.await(LINK_TIMEOUT_S, TimeUnit.SECONDS)) {
            Platform.log("Pinnace's input method did not answer; typing goes in as key presses");
            Platform.shell("cmd", "input_method", "ime", "disable", KeyboardWire.INPUT_METHOD);
            return;
        }
        Platform.shell("cmd", "input_method", "ime", "set", KeyboardWire.INPUT_METHOD);
        previous = none ? "" : current;
    }

    /** Without one to go back to, disabling this one has the system pick another. */
    private void deactivate() throws Exception {
        if (previous == null) {
            return;
        }
        if (!previous.isEmpty()) {
            Platform.shell("cmd", "input_method", "ime", "set", previous);
        }
        Platform.shell("cmd", "input_method", "ime", "disable", KeyboardWire.INPUT_METHOD);
        previous = null;
        Platform.textInput(LEFT);
    }

    private void link(IBinder to) throws RemoteException {
        if (to != inputMethod) {
            to.linkToDeath(() -> {
                if (inputMethod == to) {
                    inputMethod = null;
                    Platform.textInput(LEFT);
                }
            }, 0);
            inputMethod = to;
        }
        linked.countDown();
    }

    /**
     * An explicit broadcast carrying the binder, which {@code am broadcast} cannot send, to the app even when it is not
     * running.
     */
    private void broadcast(String previous) throws Exception {
        Bundle extras = new Bundle();
        extras.putBinder(KeyboardWire.EXTRA_HOST, host);
        extras.putString(KeyboardWire.EXTRA_PREVIOUS, previous);
        Intent intent = new Intent()
                .setClassName(KeyboardWire.PACKAGE, KeyboardWire.RECEIVER)
                .putExtras(extras)
                .addFlags(Intent.FLAG_INCLUDE_STOPPED_PACKAGES | Intent.FLAG_RECEIVER_FOREGROUND);
        Object manager = Platform.service("activity", "android.app.IActivityManager");
        Method broadcast = Arrays.stream(manager.getClass().getMethods())
                .filter(method -> method.getName().equals("broadcastIntentWithFeature"))
                .findFirst()
                .orElseThrow(() -> new NoSuchMethodException("broadcastIntentWithFeature"));
        // The parameters change between releases, so they are filled by type: the intent, then resultCode, appOp and
        // userId as the only ints, and nothing for the rest.
        Class<?>[] types = broadcast.getParameterTypes();
        int[] ints = {0, -1 /* no app op */, -2 /* the current user */};
        if (Arrays.stream(types).filter(type -> type == int.class).count() != ints.length) {
            throw new NoSuchMethodException("broadcastIntentWithFeature" + Arrays.toString(types));
        }
        Object[] args = new Object[types.length];
        int next = 0;
        for (int i = 0; i < types.length; i++) {
            if (types[i] == Intent.class) {
                args[i] = intent;
                continue;
            }
            if (types[i] == int.class) {
                args[i] = ints[next++];
                continue;
            }
            if (types[i] == boolean.class) {
                args[i] = false;
            }
        }
        broadcast.invoke(manager, args);
    }

    /** False when not switched, or the input method is gone or did not take it. */
    private boolean call(int code, Consumer<Parcel> write) {
        IBinder to = inputMethod;
        if (to == null || previous == null) {
            return false;
        }
        Parcel data = Parcel.obtain();
        Parcel reply = Parcel.obtain();
        try {
            write.accept(data);
            to.transact(code, data, reply, 0);
            return reply.readInt() != 0;
        } catch (RemoteException gone) {
            return false;
        } finally {
            data.recycle();
            reply.recycle();
        }
    }

    private interface Step {
        void run() throws Exception;
    }

    private void queue(Step step) {
        switching.execute(() -> {
            try {
                step.run();
            } catch (Exception error) {
                Platform.fail("keyboard", error);
            }
        });
    }
}
