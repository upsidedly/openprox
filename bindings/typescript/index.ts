/** OpenProx for Node.js. All I/O runs on the Rust async runtime. */
type Reply = { handle: number; data: Buffer };
const native: {
  call(id: number, op: string, data: Buffer, option: string): Promise<Reply>;
  close(id: number): void;
} = require("./openprox.node");

const cleanup = new FinalizationRegistry<number>((id) => native.close(id));
export const Transport = { LAN: "", Bluetooth: "ble", Auto: "auto", Direct: "direct" } as const;
type Payload = string | Uint8Array;

class Resource {
  readonly #id: number;

  /** @internal */
  get handle(): number { return this.#id; }

  /** @internal */
  constructor(reply: Reply) {
    this.#id = reply.handle;
    cleanup.register(this, this.#id, this);
  }

  protected async call(op: string, data: Payload = "", option = ""): Promise<Reply> {
    // Copy caller-owned bytes before Rust can read them on a worker thread.
    const input = typeof data === "string" ? Buffer.from(data, "utf8") : Buffer.from(data);
    return native.call(this.#id, op, input, option);
  }

  close(): void {
    cleanup.unregister(this);
    native.close(this.#id);
  }

  [Symbol.dispose](): void { this.close(); }
}

export class NearbyLink extends Resource {
  async pull(): Promise<Buffer> { return (await this.call("pull")).data; }
  async push(packet: Uint8Array): Promise<void> { await this.call("push", packet); }
  async pair(invitation: string): Promise<Session> { return new Session(await this.call("pair", invitation)); }
  async connect(name: string): Promise<Session> { return new Session(await this.call("connect", name)); }
}

export type PacketMedium = "nearby" | "ble" | "classic" | "l2cap" | "peer-wifi" | "wifi-direct" | "hotspot" | "webrtc";

class Endpoint extends Resource {
  async openNearbyLink(medium: PacketMedium = "nearby"): Promise<NearbyLink> {
    return new NearbyLink(await this.call("link", medium));
  }
}

export class Nearby extends Endpoint {
  async discoveryHint(invitationOrName: string): Promise<Buffer> {
    return (await this.call("hint", invitationOrName)).data;
  }
  static async open(directory: string): Promise<Nearby> {
    return new Nearby(await native.call(0, "open", Buffer.from(directory), ""));
  }
  /** Offer a WebRTC path to a host running serveWebRTC. Resolves when the path ends. */
  async holdWebRTC(session: Session, iceServers: string[] = []): Promise<void> {
    await this.call("webrtc", iceServers.join("\n"), String(session.handle));
  }
  async id(): Promise<Buffer> { return (await this.call("id")).data; }
  async advertise(name: string, address = ""): Promise<Service> {
    return new Service(await this.call("advertise", name, address));
  }
  async pair(invitation: string, address = ""): Promise<Session> {
    return new Session(await this.call("pair", invitation, address));
  }
  async connect(name: string, address = ""): Promise<Session> {
    return new Session(await this.call("connect", name, address));
  }
  async follow(name: string, address = ""): Promise<Connections> {
    return new Connections(await this.call("follow", name, address));
  }
  async forget(name: string): Promise<void> { await this.call("forget", name); }
  async revoke(name: string, peer: Uint8Array): Promise<void> { await this.call("revoke", peer, name); }
}

export class Service extends Endpoint {
  async discoveryHint(): Promise<Buffer> { return (await this.call("hint")).data; }
  /** Answer a session's WebRTC offers. Runs until the session or service closes, then rejects. */
  async serveWebRTC(session: Session, iceServers: string[] = []): Promise<void> {
    await this.call("webrtc", iceServers.join("\n"), String(session.handle));
  }
  async invite(): Promise<string> { return (await this.call("invite")).data.toString(); }
  async hasBluetooth(): Promise<boolean> { return (await this.call("bluetooth")).data[0] === 1; }
  async address(): Promise<string> { return (await this.call("address")).data.toString(); }
  async accept(): Promise<Session> { return new Session(await this.call("accept")); }
}

export class Connections extends Resource {
  async next(): Promise<Session> { return new Session(await this.call("next")); }
}

export class Session extends Resource {
  async path(): Promise<string> { return (await this.call("path")).data.toString(); }
  async peer(): Promise<Buffer> { return (await this.call("peer")).data; }
  async send(data: Payload): Promise<void> { await this.call("send", data); }
  async recv(): Promise<Buffer> { return (await this.call("recv")).data; }
  async sendDatagram(data: Uint8Array): Promise<void> { await this.call("send_datagram", data); }
  async recvDatagram(): Promise<Buffer> { return (await this.call("recv_datagram")).data; }
  async openStream(): Promise<SendStream> { return new SendStream(await this.call("open_stream")); }
  async acceptStream(): Promise<ReceiveStream> { return new ReceiveStream(await this.call("accept_stream")); }
}

export class SendStream extends Resource {
  async write(data: Uint8Array): Promise<void> { await this.call("write", data); }
  async finish(): Promise<void> { await this.call("finish"); this.close(); }
}

export class ReceiveStream extends Resource {
  /** An empty buffer indicates the end of the stream. */
  async read(): Promise<Buffer> { return (await this.call("read")).data; }
  async *[Symbol.asyncIterator](): AsyncGenerator<Buffer> {
    for (;;) {
      const chunk = await this.read();
      if (!chunk.length) return;
      yield chunk;
    }
  }
}
