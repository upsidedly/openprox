package org.openprox;

import java.io.File;
import java.io.IOException;
import java.io.FileInputStream;
import java.io.OutputStream;
import java.io.InterruptedIOException;
import java.util.function.Consumer;
import java.util.function.Function;
import java.util.function.LongConsumer;
import java.nio.ByteBuffer;
import java.util.Arrays;
import static java.nio.charset.StandardCharsets.UTF_8;

/** Blocking calls. Run on worker threads and close returned resources. */
public final class OpenProx implements AutoCloseable {
    static { System.loadLibrary("openprox_jni"); }

    private static native byte[] invoke(int id, String op, byte[] data, String option) throws IOException;
    private static native void release(int id);
    private static final byte[] EMPTY = new byte[0];

    static class Handle implements AutoCloseable {
        final int id;
        Handle(int id) { this.id = id; }
        Handle create(String op, String input, String option) throws IOException {
            return new Handle(ByteBuffer.wrap(invoke(id, op, input.getBytes(UTF_8), option)).getInt());
        }
        /** Also reports the text that accompanies a new handle. */
        Handle create(String op, Consumer<String> text) throws IOException {
            byte[] result = invoke(id, op, EMPTY, "");
            text.accept(new String(result, 4, result.length - 4, UTF_8));
            return new Handle(ByteBuffer.wrap(result).getInt());
        }
        void upgrade(Handle candidate) throws IOException {
            invoke(id, "upgrade", EMPTY, Integer.toUnsignedString(candidate.id));
        }
        Handle create(String op) throws IOException { return create(op, "", ""); }
        byte[] bytes(String op, byte[] input, String option) throws IOException {
            byte[] result = invoke(id, op, input, option);
            return Arrays.copyOfRange(result, 4, result.length);
        }
        byte[] bytes(String op, byte[] input, Handle other) throws IOException {
            return bytes(op, input, Integer.toUnsignedString(other.id));
        }
        byte[] bytes(String op, byte[] input) throws IOException { return bytes(op, input, ""); }
        byte[] bytes(String op) throws IOException { return bytes(op, EMPTY); }
        @Override public void close() { release(id); }
    }

    final Handle device;
    public OpenProx(File directory) throws IOException {
        device = new Handle(0).create("open", directory.getAbsolutePath(), "");
    }
    public byte[] id() throws IOException { return device.bytes("id"); }
    public void forget(String service) throws IOException { device.bytes("forget", service.getBytes(UTF_8)); }
    public void revoke(String service, byte[] peer) throws IOException { invoke(device.id, "revoke", peer, service); }
    public Service advertise(String name) throws IOException {
        return new Service(device.create("advertise", name, ""), null);
    }
    public Session pair(String invitation) throws IOException {
        return new Session(device.create("pair", invitation, ""), null);
    }
    public Session connect(String name) throws IOException {
        return new Session(device.create("connect", name, ""), null);
    }
    @Override public void close() { device.close(); }

    interface Path extends AutoCloseable { @Override void close(); }

    public static final class Service implements AutoCloseable {
        private final Handle host;
        private final Path path;
        private final Function<Handle, Path> paths;
        Service(Handle host, Path path) { this(host, path, session -> null); }
        Service(Handle host, Path path, Function<Handle, Path> paths) {
            this.host = host; this.path = path; this.paths = paths;
        }
        public String invite() throws IOException { return new String(host.bytes("invite"), UTF_8); }
        public Session accept() throws IOException {
            Handle session = host.create("accept");
            return new Session(session, paths.apply(session));
        }
        @Override public void close() { if (path != null) path.close(); host.close(); }
    }

    public static final class Session implements AutoCloseable {
        private final Handle handle;
        private final Path path;
        Session(Handle handle, Path path) { this.handle = handle; this.path = path; }
        public String activePath() throws IOException { return new String(handle.bytes("path"), UTF_8); }
        public byte[] peer() throws IOException { return handle.bytes("peer"); }
        public void send(byte[] data) throws IOException { handle.bytes("send", data); }
        public byte[] recv() throws IOException { return handle.bytes("recv"); }
        public void sendDatagram(byte[] data) throws IOException { handle.bytes("send_datagram", data); }
        public byte[] recvDatagram() throws IOException { return handle.bytes("recv_datagram"); }
        /** Stream a regular file. Progress counts body bytes handed to QUIC. */
        public void sendFile(File source, LongConsumer progress) throws IOException {
            try (FileInputStream input = new FileInputStream(source); SendStream stream = openStream()) {
                long size = input.getChannel().size(), total = 0;
                stream.write(ByteBuffer.allocate(8).putLong(size).array());
                byte[] buf = new byte[65536];
                while (total < size) {
                    if (Thread.currentThread().isInterrupted()) throw new InterruptedIOException();
                    int n = input.read(buf, 0, (int)Math.min(buf.length, size - total));
                    if (n < 0) throw new IOException("File shortened during transfer");
                    stream.write(n == buf.length ? buf : Arrays.copyOf(buf, n));
                    total += n;
                    progress.accept(total);
                }
                stream.finish();
            }
        }

        /** Caller owns the output and commits it only on success. */
        public long receiveFile(OutputStream output, long maxBytes, LongConsumer progress) throws IOException {
            try (ReceiveStream stream = acceptStream()) {
                ByteBuffer header = ByteBuffer.allocate(8);
                long size = -1, total = 0;
                while (true) {
                    if (Thread.currentThread().isInterrupted()) throw new InterruptedIOException();
                    byte[] chunk = stream.read();
                    if (chunk.length == 0) break;
                    int offset = Math.min(header.remaining(), chunk.length);
                    header.put(chunk, 0, offset);
                    if (header.hasRemaining()) continue;
                    if (size < 0) {
                        size = header.getLong(0);
                        if (size < 0 || size > maxBytes) throw new IOException("File exceeds limit");
                    }
                    int n = chunk.length - offset;
                    if (n > size - total) throw new IOException("Excess file data");
                    output.write(chunk, offset, n);
                    total += n;
                    progress.accept(total);
                }
                if (size != total) throw new IOException("Truncated file");
                return total;
            }
        }

        public SendStream openStream() throws IOException { return new SendStream(handle.create("open_stream")); }
        public ReceiveStream acceptStream() throws IOException { return new ReceiveStream(handle.create("accept_stream")); }
        @Override public void close() { handle.close(); if (path != null) path.close(); }
    }

    public static final class SendStream implements AutoCloseable {
        private final Handle handle;
        SendStream(Handle h) { handle = h; }
        public void write(byte[] data) throws IOException { handle.bytes("write", data); }
        public void finish() throws IOException { handle.bytes("finish"); close(); }
        @Override public void close() { handle.close(); }
    }

    public static final class ReceiveStream implements AutoCloseable {
        private final Handle handle;
        ReceiveStream(Handle h) { handle = h; }
        public byte[] read() throws IOException { return handle.bytes("read"); }
        @Override public void close() { handle.close(); }
    }
}
