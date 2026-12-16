package org.openprox;

import java.io.*;
import java.util.Arrays;
import static java.nio.charset.StandardCharsets.UTF_8;

// The desktop JVM uses the same JNI and packet APIs as the Android adapter.
// stdin/stdout stand in for GATT operations. No IP socket or device is used.
public final class MobileGuest {
    private static void disconnect(OpenProx.Handle link) { link.close(); }

    public static void main(String[] args) throws Exception {
        DataInputStream in = new DataInputStream(System.in);
        DataOutputStream out = new DataOutputStream(System.out);
        String invitation = in.readUTF();
        try (OpenProx device = new OpenProx(new File(args[0]));
             OpenProx.Handle link = device.device.create("link", "ble", "")) {
            out.write(device.device.bytes("hint", invitation.getBytes(UTF_8)));
            out.flush();
            Thread radio = new Thread(() -> {
                try {
                    while (true) {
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
                if (!session.activePath().equals("ble")) throw new AssertionError("path");
                session.send(device.id());
                if (!Arrays.equals(session.peer(), session.recv())) throw new AssertionError("identity");
                session.sendDatagram(new byte[]{0, -1, 1});
                try (OpenProx.SendStream stream = session.openStream()) {
                    stream.write(new byte[8192]);
                    stream.finish();
                }
                if (!Arrays.equals(session.recv(), "ok".getBytes(UTF_8))) throw new AssertionError("receipt");
            }
        }
    }
}
