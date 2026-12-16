package org.openprox;

import android.content.Context;
import java.io.IOException;
import java.util.concurrent.*;
import static java.nio.charset.StandardCharsets.UTF_8;
import static org.openprox.OpenProx.*;

/** Android radio selection. All entry points block and belong on a worker thread. */
public final class Nearby {
    public enum Transport { LAN, WIFI_AWARE, BLUETOOTH, AUTO }

    private final Context context;
    private final OpenProx device;

    public Nearby(Context context, OpenProx device) {
        this.context = context.getApplicationContext();
        this.device = device;
    }

    public Service advertise(String name, Transport mode) throws IOException {
        if (mode == Transport.LAN) return device.advertise(name);
        Handle host;
        boolean lan = false;
        if (mode == Transport.AUTO) {
            try {
                host = device.device.create("advertise", name, "");
                lan = true;
            } catch (IOException e) { host = device.device.create("advertise", name, "direct"); }
        } else host = device.device.create("advertise", name, "direct");
        try {
            byte[] hint = host.bytes("hint");
            if (mode != Transport.AUTO) return new Service(host, start(mode, host, null, hint, false));
            Radio wifi = null;
            IOException unavailable = null;
            try { wifi = start(Transport.WIFI_AWARE, host, null, hint, true); }
            catch (IOException e) { unavailable = e; }
            Radio started = wifi;
            try {
                Radio ble = start(Transport.BLUETOOTH, host, null, hint, true);
                return new Service(host, () -> { ble.close(); if (started != null) started.close(); });
            } catch (IOException e) {
                if (lan || started != null) return new Service(host, started);
                if (unavailable != null) e.addSuppressed(unavailable);
                throw e;
            }
        } catch (IOException | RuntimeException e) { host.close(); throw e; }
    }

    public Session pair(String invitation, Transport mode) throws IOException {
        if (mode == Transport.LAN) return device.pair(invitation);
        return dial("pair", invitation, mode);
    }
    public Session connect(String service, Transport mode) throws IOException {
        if (mode == Transport.LAN) return device.connect(service);
        return dial("connect", service, mode);
    }

    private Session dial(String op, String input, Transport mode) throws IOException {
        byte[] hint = device.device.bytes("hint", input.getBytes(UTF_8));
        Transport[] options = mode == Transport.AUTO
            ? new Transport[] {Transport.WIFI_AWARE, Transport.BLUETOOTH} : new Transport[] {mode};
        IOException last = null;
        for (Transport method : options) {
            Handle link = device.device.create("link");
            Radio radio;
            try { radio = start(method, null, link, hint, mode == Transport.AUTO); }
            catch (IOException e) {
                link.close();
                if (Thread.currentThread().isInterrupted()) throw e;
                last = e;
                continue;
            }
            // Never retry a submitted admission request on another bearer.
            try { return new Session(link.create(op, input, ""), radio); }
            catch (IOException | RuntimeException e) { radio.close(); throw e; }
        }
        if (mode == Transport.AUTO) return new Session(device.device.create(op, input, ""), null);
        throw new IOException("No radio path to service", last);
    }

    private Radio start(Transport mode, Handle host, Handle link, byte[] hint, boolean automatic) throws IOException {
        Radio radio = mode == Transport.WIFI_AWARE ? new Aware(context, host, link, hint)
            : new Bluetooth(context, host, link, hint);
        try {
            radio.automatic = automatic;
            radio.start();
            radio.ready.get(automatic ? 5 : 20, TimeUnit.SECONDS);
            return radio;
        } catch (Exception e) {
            radio.close();
            if (e instanceof InterruptedException) Thread.currentThread().interrupt();
            throw new IOException(mode + " unavailable", e);
        }
    }

    abstract static class Radio implements Path {
        final Context context;
        final Handle host;
        final Handle link;
        final byte[] hint;
        final CompletableFuture<Void> ready = new CompletableFuture<>();
        volatile boolean closed;
        boolean automatic;

        Radio(Context context, Handle host, Handle link, byte[] hint) {
            this.context = context; this.host = host; this.link = link; this.hint = hint;
        }
        abstract void start() throws IOException;
        abstract void stop();
        final void fail(String message) {
            boolean startup = ready.completeExceptionally(new IOException(message));
            if (!startup && host != null && !automatic) host.close();
            close();
        }
        @Override public synchronized void close() {
            if (closed) return;
            closed = true;
            if (link != null) link.close();
            try { stop(); } catch (SecurityException ignored) { /* permission withdrawn */ }
        }
    }
}
