#include "openprox.hpp"
#include <iostream>

using namespace openprox;

void check(bool value) {
    if (!value) throw std::runtime_error("interop assertion failed");
}

int main(int argc, char** argv) {
    check(argc == 3);
    std::string invitation;
    std::getline(std::cin, invitation);
    Nearby device(argv[1]);
    {
        auto local = device.advertise("local", "127.0.0.1:0");
        check(!local.has_bluetooth() && !local.address().empty() && !local.invite().empty());
    }
    {
        auto first = device.pair(invitation, argv[2]);
        first.send(device.id());
        check(first.path() == "lan");
        check(first.recv() == first.peer());
    }
    auto loop = device.follow("interop", argv[2]);
    auto s = loop.next();
    const std::string data("\x00\xff\x80\x01", 4);
    bool rejected = false;
    try { s.send_datagram(std::string(1101, 'a')); }
    catch (const std::runtime_error&) { rejected = true; }
    check(rejected);
    s.send(data);
    check(s.recv() == data);
    s.send_datagram(data);
    check(s.recv_datagram() == data);
    std::string bulk;
    for (int i=0; i<32769; ++i) bulk += data;
    auto w = s.open_stream();
    w.write(bulk);
    w.finish();
    auto r = s.accept_stream();
    std::string got;
    for (;;) {
        auto chunk = r.read();
        if (chunk.empty()) break;
        got += chunk;
    }
    check(got == bulk);
    s.send("ok");
    check(s.recv() == "done");
    std::cout << "ok\n";
}
