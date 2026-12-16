// Link against the real nc.h and a deterministic two-endpoint SDK substitute.
// All identity, admission, packet protection and transfer code is production OpenProx.
#include "google_nearby.hpp"
#include <cassert>
#include <filesystem>
#include <future>
#include <iostream>
#include <thread>

using namespace openprox;
using namespace std::chrono_literals;

struct Endpoint {
    NC_CONNECTION_REQUEST_INFO request{};
    NC_PAYLOAD_LISTENER listener{};
    void* context{};
};
Endpoint endpoints[2];
int created, rejected;
Endpoint& remote(void* local) { return endpoints[local == &endpoints[0]]; }

extern "C" {
NC_INSTANCE NcCreateService() { return &endpoints[created++]; }
void NcCloseService(NC_INSTANCE) {}
void NcStartAdvertising(void* instance, const NC_DATA* name, const NC_ADVERTISING_OPTIONS* opts,
                        const NC_CONNECTION_REQUEST_INFO* info, NcCallbackResult done, void* ctx) {
    assert(std::string(name->data, name->size) == "org.openprox.link.v1");
    assert(opts->auto_upgrade_bandwidth && opts->common_options.allowed_mediums[NC_MEDIUM_WIFI_DIRECT]);
    assert(info->endpoint_info.size == 16);
    *static_cast<Endpoint*>(instance) = {*info, {}, ctx};
    done(NC_STATUS_SUCCESS, ctx);
}
void NcStartDiscovery(void* local, const NC_DATA* name, const NC_DISCOVERY_OPTIONS* opts,
                      const NC_DISCOVERY_LISTENER* listener, NcCallbackResult done, void* ctx) {
    assert(opts->common_options.strategy.type == NC_STRATEGY_TYPE_P2P_CLUSTER);
    char wrong[16]{};
    NC_DATA other{16, wrong};
    listener->endpoint_found_callback(local, 9, &other, name, ctx);
    listener->endpoint_found_callback(local, 7, &remote(local).request.endpoint_info, name, ctx);
    done(NC_STATUS_SUCCESS, ctx);
}
void NcStopDiscovery(void*, NcCallbackResult done, void* ctx) { done(NC_STATUS_SUCCESS, ctx); }
void NcRequestConnection(void* instance, int id, const NC_CONNECTION_REQUEST_INFO* info,
                         const NC_CONNECTION_OPTIONS* opts, NcCallbackResult done, void* ctx) {
    assert(id == 7 && opts->auto_upgrade_bandwidth);
    *static_cast<Endpoint*>(instance) = {*info, {}, ctx};
    char token[] = "0123";
    for (auto& local : endpoints) {
        NC_CONNECTION_RESPONSE_INFO response{};
        response.remote_endpoint_info = remote(&local).request.endpoint_info;
        response.is_incoming_connection = &local != instance;
        response.authentication_token = {4, token};
        local.request.initiated_callback(&local, id, &response, local.context);
    }
    done(NC_STATUS_SUCCESS, ctx);
}
void NcAcceptConnection(void* instance, int id, NC_PAYLOAD_LISTENER listener,
                        NcCallbackResult done, void* ctx) {
    static_cast<Endpoint*>(instance)->listener = listener;
    if (remote(instance).listener.received_callback) {
        for (auto& local : endpoints) local.request.accepted_callback(&local, id, local.context);
    }
    done(NC_STATUS_SUCCESS, ctx);
}
void NcRejectConnection(void*, int id, NcCallbackResult done, void* ctx) {
    ++rejected;
    for (auto& local : endpoints)
        local.request.rejected_callback(&local, id, NC_STATUS_CONNECTIONREJECTED, local.context);
    done(NC_STATUS_SUCCESS, ctx);
}
void NcSendPayload(void* instance, size_t n, const int* ids, const NC_PAYLOAD* packet,
                   NcCallbackResult done, void* ctx) {
    auto& peer = remote(instance);
    assert(n == 1 && packet->type == NC_PAYLOAD_TYPE_BYTES && packet->content.bytes.content.size <= 1200);
    peer.listener.received_callback(&peer, *ids, packet, peer.context);
    NC_PAYLOAD_PROGRESS_INFO progress{packet->id, NC_PAYLOAD_PROGRESS_INFO_STATUS_SUCCESS, 0, 0};
    static_cast<Endpoint*>(instance)->listener.progress_updated_callback(instance, *ids, &progress, ctx);
    done(NC_STATUS_SUCCESS, ctx);
}
void NcDisconnectFromEndpoint(void*, int, NcCallbackResult done, void* ctx) { done(NC_STATUS_SUCCESS, ctx); }
void NcInitiateBandwidthUpgrade(void* instance, int id, NcCallbackResult done, void* ctx) {
    static_cast<Endpoint*>(instance)->request.bandwidth_changed_callback(instance, id, NC_MEDIUM_WIFI_LAN, ctx);
    done(NC_STATUS_SUCCESS, ctx);
}
}

int main(int argc, char** argv) {
    assert(argc == 2);
    std::filesystem::path dir(argv[1]);
    Nearby server((dir / "server").string()), client((dir / "client").string());
    auto service = server.advertise("transport", transport::direct);
    auto invitation = service.invite();
    GoogleNearby host(server, NC_STRATEGY_TYPE_P2P_CLUSTER), dial(client, NC_STRATEGY_TYPE_P2P_CLUSTER);
    bool approve = false, upgraded = false;
    host.on_code = [&](int id, std::string code) { host.confirm(id, approve && code == "0123"); };
    dial.on_code = [&](int id, std::string code) { dial.confirm(id, code == "0123"); };
    dial.on_medium = [&](int, NC_MEDIUM medium) { upgraded = medium == NC_MEDIUM_WIFI_LAN; };
    std::shared_ptr<NearbyLink> link;
    host.on_ready = [](int, bool incoming, auto) { assert(incoming); };
    dial.on_ready = [&](int, bool incoming, auto l) { assert(!incoming); link = l; };
    host.advertise(service);
    dial.discover(invitation);
    for (int i = 0; i < 8; ++i) { dial.poll(); host.poll(); }
    assert(rejected == 1 && !link);
    endpoints[1].listener = {};
    approve = true;
    dial.discover(invitation);
    for (int i = 0; i < 8; ++i) { dial.poll(); host.poll(); }
    assert(link);
    auto work = std::async(std::launch::async, [&] {
        auto a = link->pair(invitation);
        auto b = service.accept();
        assert(a.path() == "nearby" && b.path() == "nearby");
        std::string body(131072, 'x');
        a.send(body);
        assert(b.recv() == body);
        b.send("received");
        assert(a.recv() == "received");
    });
    dial.upgrade(7);
    while (work.wait_for(1ms) != std::future_status::ready) { dial.poll(); host.poll(); }
    work.get();
    assert(upgraded);
    std::cout << "Nearby C callback simulation passed\n";
}
