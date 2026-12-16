package org.openprox;

import java.io.*;
import java.util.Arrays;
import static java.nio.charset.StandardCharsets.UTF_8;

// The desktop JVM uses the same JNI and packet APIs as the Android adapter.
// stdin/stdout stand in for GATT or Nearby byte payloads. No IP socket or device is used.
public final class MobileGuest {
    private static void disconnect(OpenProx.Handle link) { link.close(); }

    public static void main(String[] args) throws Exception {
        DataInputStream in = new DataInputStream(System.in);
        DataOutputStream out = new DataOutputStream(System.out);
        String invitation = in.readUTF();
        try (OpenProx device = new OpenProx(new File(args[0]));
             OpenProx.Handle link = device.device.create("link", args[1], "")) {
            out.write(device.device.bytes("hint", invitation.getBytes(UTF_8)));
            out.flush();
            Thread radio = new Thread(() -> {
                try {
                    while (true) {
                        if (args[1].equals("nearby")) {
                            byte[] packet = link.bytes("poll");
                            out.writeShort(packet.length);
                            out.write(packet);
                            out.flush();
                            byte[] bytes = new byte[in.readUnsignedShort()];
                            in.readFully(bytes);
                            if (bytes.length > 0) link.bytes("push", bytes);
                            if (packet.length == 0 && bytes.length == 0) Thread.sleep(2);
                            continue;
                        }
                        byte[] frame = link.bytes("fragment", new byte[] {20});
                        out.writeByte(frame.length);
                        out.write(frame);
                        out.flush();
                        byte[] reply = new byte[in.readUnsignedByte()];
                        in.readFully(reply);
                        link.bytes("ingest", reply);
                        if (frame.length == 1 && reply.length == 1) Thread.sleep(2);
                    }
                } catch (Exception e) { disconnect(link); }
            });
            radio.setDaemon(true);
            radio.start();
            try (OpenProx.Session session = new OpenProx.Session(link.create("pair", invitation, ""), null)) {
                if (!session.activePath().equals(args[1])) throw new AssertionError("path");
                session.send(device.id());
                if (!Arrays.equals(session.peer(), session.recv())) throw new AssertionError("identity");
                session.sendDatagram(new byte[]{0, -1, 1});
                try (OpenProx.SendStream stream = session.openStream()) {
                    stream.write(new byte[8192]);
                    stream.finish();
                }
                File source = new File(args[0], "source");
                byte[] content = new byte[65537];
                Arrays.fill(content, (byte)219);
                try (FileOutputStream file = new FileOutputStream(source)) { file.write(content); }
                session.sendFile(source, n -> {});
                ByteArrayOutputStream reply = new ByteArrayOutputStream();
                if (session.receiveFile(reply, content.length, n -> {}) != content.length
                        || !Arrays.equals(reply.toByteArray(), content)) throw new AssertionError("file");
                ByteArrayOutputStream limited = new ByteArrayOutputStream();
                try {
                    session.receiveFile(limited, 512, n -> {});
                    throw new AssertionError("oversized file accepted");
                } catch (IOException e) {
                    if (!e.getMessage().contains("limit") || limited.size() != 0) throw e;
                }
                if (!Arrays.equals(session.recv(), "ok".getBytes(UTF_8))) throw new AssertionError("receipt");
            }
        }
    }
}
