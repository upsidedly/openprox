package org.openprox;

import android.content.Context;
import java.io.IOException;
import java.util.*;
import java.util.concurrent.*;
import static java.nio.charset.StandardCharsets.UTF_8;
import static org.openprox.OpenProx.*;

/** Android radio selection. All entry points block and belong on a worker thread. */
public final class Nearby {
    /**
     * WIFI_DIRECT, HOTSPOT and WEBRTC need an existing session to exchange their setup
     * details. Select them with {@link #setUpgrades}. Every other value can start a session.
     */
    public enum Transport { LAN, WIFI_AWARE, BLUETOOTH, AUTO, L2CAP, CLASSIC, WIFI_DIRECT, HOTSPOT, WEBRTC }

    private final Context context;
    private final OpenProx device;
    private volatile Set<Transport> upgrades =
        EnumSet.of(Transport.WIFI_AWARE, Transport.WIFI_DIRECT, Transport.L2CAP);
    private volatile String ice = "";

    public Nearby(Context context, OpenProx device) {
        this.context = context.getApplicationContext();
        this.device = device;
    }

    /**
     * Choose the paths AUTO may add to later sessions. Use the same set on both devices.
     * HOTSPOT prompts the client and can interrupt its Wi-Fi. CLASSIC requires the host
     * to be discoverable or already paired in system settings.
     */
    public void setUpgrades(Set<Transport> methods) {
        if (methods.contains(Transport.AUTO)) throw new IllegalArgumentException("Choose individual paths");
        upgrades = methods.isEmpty() ? EnumSet.noneOf(Transport.class) : EnumSet.copyOf(methods);
    }

    /** STUN URLs for WEBRTC. Without any, only directly reachable addresses are offered. */
    public void setIceServers(String... urls) { ice = String.join("\n", urls); }

    public Service advertise(String name, Transport mode) throws IOException {
        if (mode == Transport.LAN) return device.advertise(name);
        if (mode != Transport.AUTO) {
            requireInitial(mode);
            Handle host = device.device.create("advertise", name, "direct");
            try { return new Service(host, start(mode, host, null, host.bytes("hint"), false)); }
            catch (IOException | RuntimeException e) { host.close(); throw e; }
        }
        Set<Transport> enabled = upgrades;
        Handle host;
        boolean lan = true;
        try { host = device.device.create("advertise", name, "auto"); }
        catch (IOException e) { host = device.device.create("advertise", name, "direct"); lan = false; }
        List<OpenProx.Path> active = new ArrayList<>();
        Runnable stop = () -> { for (OpenProx.Path path : active) path.close(); };
        try {
            byte[] hint = host.bytes("hint");
            IOException failure = new IOException("No radio available");
            for (Transport method : new Transport[] {Transport.WIFI_AWARE, Transport.BLUETOOTH, Transport.L2CAP, Transport.CLASSIC}) {
                // Aware and BLE can also start a session, so the host always offers them.
                if (method != Transport.WIFI_AWARE && method != Transport.BLUETOOTH && !enabled.contains(method)) continue;
                try { active.add(start(method, host, null, hint, true)); }
                catch (IOException e) {
                    if (Thread.currentThread().isInterrupted()) throw e;
                    failure.addSuppressed(e);
                }
            }
            if (!lan && active.isEmpty()) throw failure;
            Map<String, Groups.Host> networks = new HashMap<>();
            if (enabled.contains(Transport.WIFI_DIRECT)) networks.put(Groups.DIRECT, new Groups.Host(context, host, Groups.DIRECT));
            if (enabled.contains(Transport.HOTSPOT)) networks.put(Groups.HOTSPOT, new Groups.Host(context, host, Groups.HOTSPOT));
            active.addAll(networks.values());
            String servers = enabled.contains(Transport.WEBRTC) ? ice : null;
            Handle service = host;
            return new Service(host, stop::run, session -> {
                // Closing the session ends this worker.
                new Thread(() -> Groups.serve(session, service, networks, servers), "OpenProx path offers").start();
                return null;
            });
        } catch (IOException | RuntimeException e) { stop.run(); host.close(); throw e; }
    }

    private static void requireInitial(Transport mode) {
        if (mode == Transport.WIFI_DIRECT || mode == Transport.HOTSPOT || mode == Transport.WEBRTC)
            throw new IllegalArgumentException(mode + " can only upgrade an AUTO session");
    }

    private static String medium(Transport mode) {
        switch (mode) {
            case BLUETOOTH: return "ble";
            case L2CAP: return "l2cap";
            case CLASSIC: return "classic";
            case WIFI_DIRECT: return Groups.DIRECT;
            case HOTSPOT: return Groups.HOTSPOT;
            default: return "peer-wifi";
        }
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
        requireInitial(mode);
        byte[] hint = device.device.bytes("hint", input.getBytes(UTF_8));
        Transport[] options = mode == Transport.AUTO
            ? new Transport[] {Transport.WIFI_AWARE, Transport.BLUETOOTH} : new Transport[] {mode};
        IOException last = null;
        for (Transport method : options) {
            Handle link = device.device.create("link", medium(method),
                mode == Transport.AUTO ? "auto" : "");
            Radio radio;
            try { radio = start(method, null, link, hint, mode == Transport.AUTO); }
            catch (IOException e) {
                link.close();
                if (Thread.currentThread().isInterrupted()) throw e;
                last = e;
                continue;
            }
            // Never retry a submitted admission request on another bearer.
            try {
                Handle session = link.create(op, input, "");
                if (mode == Transport.AUTO && method == Transport.BLUETOOTH)
                    return adaptive(session, radio, hint);
                return new Session(session, radio);
            }
            catch (IOException | RuntimeException e) { radio.close(); throw e; }
        }
        if (mode == Transport.AUTO) return adaptive(device.device.create(op, input, "auto"), null, hint);
        throw new IOException("No radio path to service", last);
    }

    private Session adaptive(Handle session, Radio original, byte[] hint) {
        Set<Transport> enabled = upgrades;
        // A selected path occupies its worker. Two groups let a session on L2CAP keep
        // looking for Wi-Fi. A faster selection ends the slower one.
        List<Thread> workers = new ArrayList<>();
        workers.add(worker(session, hint, enabled, Transport.WIFI_AWARE, Transport.WIFI_DIRECT,
            Transport.HOTSPOT, Transport.WEBRTC));
        // These only improve on a session that began over BLE.
        if (original != null) workers.add(worker(session, hint, enabled, Transport.L2CAP, Transport.CLASSIC));
        for (Thread worker : workers) worker.start();
        return new Session(session, () -> {
            for (Thread worker : workers) worker.interrupt();
            if (original != null) original.close();
        });
    }

    private Thread worker(Handle session, byte[] hint, Set<Transport> enabled, Transport... order) {
        return new Thread(() -> {
            while (!Thread.currentThread().isInterrupted()) {
                for (Transport method : order) {
                    if (Thread.currentThread().isInterrupted()) return;
                    if (!enabled.contains(method)) continue;
                    try { if (session.bytes("live")[0] != 1) return; }
                    catch (IOException closed) { return; }
                    // An unsuccessful attempt leaves the active path intact.
                    try { upgrade(session, hint, method); }
                    catch (IOException ignored) { /* try the next method */ }
                }
                try { Thread.sleep(15000); }
                catch (InterruptedException e) { return; }
            }
        }, "OpenProx path discovery");
    }

    /** Blocks for the life of a selected path. Closing the session cancels it. */
    private void upgrade(Handle session, byte[] hint, Transport method) throws IOException {
        if (method == Transport.WEBRTC) {
            device.device.bytes("webrtc", ice.getBytes(UTF_8), session);
            return;
        }
        try (Handle candidate = device.device.create("link", medium(method), "")) {
            Radio radio = method == Transport.WIFI_DIRECT || method == Transport.HOTSPOT
                ? begin(method, new Groups.Client(context, session, candidate, medium(method)), true)
                : start(method, null, candidate, hint, true);
            try { session.upgrade(candidate); } finally { radio.close(); }
        }
    }

    private Radio start(Transport mode, Handle host, Handle link, byte[] hint, boolean automatic) throws IOException {
        Radio radio = mode == Transport.WIFI_AWARE ? new Aware(context, host, link, hint)
            : mode == Transport.BLUETOOTH ? new Bluetooth(context, host, link, hint)
            : new Streams(context, host, link, hint, mode == Transport.CLASSIC);
        return begin(mode, radio, automatic);
    }

    private static Radio begin(Transport mode, Radio radio, boolean automatic) throws IOException {
        try {
            radio.automatic = automatic;
            radio.start();
            radio.ready.get(mode == Transport.CLASSIC ? 30 : mode == Transport.L2CAP ? 15 : automatic ? 5 : 20, TimeUnit.SECONDS);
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
