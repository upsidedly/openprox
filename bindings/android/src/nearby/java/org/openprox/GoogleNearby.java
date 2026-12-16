package org.openprox;

import android.content.Context;
import android.os.Handler;
import android.os.Looper;
import com.google.android.gms.nearby.connection.*;
import com.google.android.gms.tasks.Tasks;
import java.io.IOException;
import java.util.*;
import java.util.concurrent.*;
import java.util.function.BiConsumer;
import static java.nio.charset.StandardCharsets.UTF_8;
import static org.openprox.OpenProx.*;

/** One Nearby Connections client per app. Call the blocking APIs off the main thread. */
public final class GoogleNearby implements AutoCloseable {
    public static final String SERVICE_ID = "org.openprox.link.v1";
    public interface Verifier {
        /** Display the digits on both devices. Complete true only after comparison. */
        CompletionStage<Boolean> confirm(String endpoint, String digits);
    }

    private final ConnectionsClient client;
    private final OpenProx device;
    private final Strategy strategy;
    private final Verifier verify;
    private final int connectionType;
    private final Handler timer = new Handler(Looper.getMainLooper());
    private final Map<String, Peer> peers = new HashMap<>();
    private volatile BiConsumer<String, Integer> bandwidth = (id, quality) -> {};
    private Handle host;
    private byte[] advertised;
    private Dial pending;
    private boolean closed;

    public GoogleNearby(Context context, OpenProx device, Strategy strategy, Verifier verify,
                        @ConnectionType int connectionType) {
        client = com.google.android.gms.nearby.Nearby.getConnectionsClient(context.getApplicationContext());
        this.device = device;
        this.strategy = Objects.requireNonNull(strategy);
        this.verify = Objects.requireNonNull(verify);
        this.connectionType = connectionType;
    }

    public void onBandwidthChanged(BiConsumer<String, Integer> listener) {
        bandwidth = Objects.requireNonNull(listener);
    }

    public Service advertise(String name) throws IOException {
        Handle service = device.device.create("advertise", name, "direct");
        try {
            com.google.android.gms.tasks.Task<Void> started;
            synchronized (this) {
                if (closed || host != null) throw new IOException("Closed or already advertising");
                advertised = service.bytes("hint");
                host = service;
                started = client.startAdvertising(advertised, SERVICE_ID, lifecycle,
                    new AdvertisingOptions.Builder().setStrategy(strategy).setLowPower(false)
                        .setConnectionType(connectionType).build());
            }
            Tasks.await(started, 15, TimeUnit.SECONDS);
            synchronized (this) {
                if (host != service) throw new IOException("Advertising stopped");
            }
            return new Service(service, () -> stopHost(service));
        } catch (Exception e) {
            stopHost(service);
            service.close();
            throw failure(e);
        }
    }

    private synchronized void stopHost(Handle service) {
        if (host != service) return;
        host = null;
        client.stopAdvertising();
        for (Peer peer : new ArrayList<>(peers.values())) if (peer.dial == null) peer.close();
    }

    public Session pair(String invitation) throws IOException { return dial("pair", invitation); }
    public Session connect(String name) throws IOException { return dial("connect", name); }

    private static IOException failure(Exception e) {
        if (e instanceof InterruptedException) Thread.currentThread().interrupt();
        return e instanceof IOException ? (IOException)e : new IOException("Nearby Connections failed", e);
    }

    private Session dial(String op, String input) throws IOException {
        Dial request = new Dial(device.device.bytes("hint", input.getBytes(UTF_8)));
        boolean success = false;
        try {
            synchronized (this) {
                if (closed || pending != null) throw new IOException("Closed or already discovering");
                pending = request;
                client.startDiscovery(SERVICE_ID, request, new DiscoveryOptions.Builder()
                    .setStrategy(strategy).setLowPower(false).build())
                    .addOnFailureListener(request.ready::completeExceptionally);
            }
            Peer peer = request.ready.get(60, TimeUnit.SECONDS);
            Session session = new Session(peer.link.create(op, input, ""), peer);
            success = true;
            return session;
        } catch (Exception e) {
            throw failure(e);
        } finally {
            synchronized (this) {
                if (pending == request) {
                    pending = null;
                    if (request.peer == null) client.stopDiscovery();
                    else if (!success) request.peer.close();
                }
            }
        }
    }

    private final class Dial extends EndpointDiscoveryCallback {
        final byte[] hint;
        final CompletableFuture<Peer> ready = new CompletableFuture<>();
        Peer peer;
        Dial(byte[] hint) { this.hint = hint; }
        @Override public void onEndpointFound(String id, DiscoveredEndpointInfo info) {
            synchronized (GoogleNearby.this) {
                if (pending != this || peer != null || peers.containsKey(id)
                        || !SERVICE_ID.equals(info.getServiceId())
                        || !Arrays.equals(hint, info.getEndpointInfo())) return;
                try {
                    peer = new Peer(id, device.device, this);
                    client.stopDiscovery();
                    client.requestConnection(hint, id, lifecycle, new ConnectionOptions.Builder()
                        .setLowPower(false).setConnectionType(connectionType).build())
                        .addOnFailureListener(peer::fail);
                } catch (Exception e) { ready.completeExceptionally(e); }
            }
        }
        @Override public void onEndpointLost(String id) {}
    }

    private final ConnectionLifecycleCallback lifecycle = new ConnectionLifecycleCallback() {
        @Override public void onConnectionInitiated(String id, ConnectionInfo info) {
            Peer peer;
            synchronized (GoogleNearby.this) {
                try {
                    if (info.isIncomingConnection()) {
                        if (host == null || peers.containsKey(id) || peers.size() >= 32
                                || !Arrays.equals(advertised, info.getEndpointInfo())) {
                            client.rejectConnection(id);
                            return;
                        }
                        peer = new Peer(id, host, null);
                    } else {
                        peer = peers.get(id);
                        if (peer == null || peer.dial == null
                                || !Arrays.equals(peer.dial.hint, info.getEndpointInfo())) {
                            client.rejectConnection(id);
                            if (peer != null && peer.dial != null)
                                peer.finish(new IOException("Unexpected endpoint information"), false);
                            return;
                        }
                    }
                } catch (IOException e) { client.rejectConnection(id); return; }
            }
            try {
                String digits = info.getAuthenticationDigits();
                if (digits == null || digits.isEmpty()) { peer.decide(false); return; }
                verify.confirm(id, digits).whenComplete((ok, err) ->
                    peer.decide(err == null && Boolean.TRUE.equals(ok)));
            } catch (RuntimeException e) { peer.decide(false); }
        }
        @Override public void onConnectionResult(String id, ConnectionResolution result) {
            synchronized (GoogleNearby.this) {
                Peer peer = peers.get(id);
                if (peer == null) return;
                if (!peer.approved || !result.getStatus().isSuccess()) {
                    peer.fail(new IOException("Nearby connection rejected"));
                    return;
                }
                timer.removeCallbacks(peer.expire);
                if (peer.connected) return;
                peer.connected = true;
                new Thread(peer::pump, "OpenProx Nearby").start();
                if (peer.dial != null) peer.dial.ready.complete(peer);
            }
        }
        @Override public void onDisconnected(String id) {
            synchronized (GoogleNearby.this) {
                Peer peer = peers.get(id);
                if (peer != null) peer.finish(new IOException("Endpoint disconnected"), false);
            }
        }
        @Override public void onBandwidthChanged(String id, BandwidthInfo info) {
            bandwidth.accept(id, info.getQuality());
        }
    };

    private final class Peer extends PayloadCallback implements OpenProx.Path {
        final String id;
        final Handle link;
        final Dial dial;
        final Semaphore slots = new Semaphore(16);
        final Set<Long> sending = ConcurrentHashMap.newKeySet();
        final Runnable expire = () -> fail(new IOException("Nearby confirmation timed out"));
        boolean approved, connected;
        volatile boolean stopped;

        Peer(String id, Handle owner, Dial dial) throws IOException {
            this.id = id;
            this.dial = dial;
            link = owner.create("link", "nearby", "");
            peers.put(id, this);
            timer.postDelayed(expire, 60000);
        }

        void decide(boolean accept) {
            synchronized (GoogleNearby.this) {
                if (stopped || approved) return;
                if (accept) {
                    approved = true;
                    client.acceptConnection(id, this).addOnFailureListener(this::fail);
                } else {
                    client.rejectConnection(id);
                    finish(new IOException("Verification declined"), false);
                }
            }
        }

        void pump() {
            try {
                while (!stopped) {
                    byte[] bytes = link.bytes("pull");
                    if (!slots.tryAcquire(30, TimeUnit.SECONDS)) throw new IOException("Transfer stalled");
                    Payload packet = Payload.fromBytes(bytes);
                    synchronized (GoogleNearby.this) {
                        if (stopped) return;
                        sending.add(packet.getId());
                        client.sendPayload(id, packet).addOnFailureListener(this::fail);
                    }
                }
            } catch (Exception e) { fail(e); }
        }

        @Override public void onPayloadReceived(String endpoint, Payload payload) {
            if (stopped || !id.equals(endpoint)) return;
            byte[] bytes = payload.asBytes();
            if (bytes == null) {
                client.cancelPayload(payload.getId());
                fail(new IOException("Expected a byte payload"));
                return;
            }
            try { link.bytes("push", bytes); } catch (IOException e) { fail(e); }
        }

        @Override public void onPayloadTransferUpdate(String endpoint, PayloadTransferUpdate update) {
            if (!id.equals(endpoint) || update.getStatus() == PayloadTransferUpdate.Status.IN_PROGRESS) return;
            if (sending.remove(update.getPayloadId())) slots.release();
            // Lost bytes behave like lost packets. QUIC retransmits reliable data.
        }

        void fail(Exception e) { finish(e, true); }
        void finish(Exception error, boolean disconnect) {
            synchronized (GoogleNearby.this) {
                if (stopped) return;
                stopped = true;
                timer.removeCallbacks(expire);
                peers.remove(id, this);
                link.close();
                slots.release();
                if (dial != null) dial.ready.completeExceptionally(error);
                if (disconnect) client.disconnectFromEndpoint(id);
            }
        }
        @Override public void close() { fail(new IOException("Endpoint closed")); }
    }

    @Override public synchronized void close() {
        closed = true;
        if (pending != null) {
            client.stopDiscovery();
            pending.ready.completeExceptionally(new IOException("Discovery stopped"));
            pending = null;
        }
        if (host != null) {
            Handle active = host;
            stopHost(active);
            active.close();
        }
        for (Peer peer : new ArrayList<>(peers.values())) peer.close();
    }
}
