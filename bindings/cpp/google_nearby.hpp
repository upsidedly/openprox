#pragma once
// Optional adapter for Google's Nearby Connections C API. Run poll() and
// control operations on one event loop. Run blocking OpenProx calls elsewhere.
#include "openprox.hpp"
#include <connections/c/nc.h>
#include <chrono>
#include <deque>
#include <functional>
#include <map>
#include <memory>
#include <mutex>
#include <optional>
#include <random>
#include <set>

namespace openprox {
class GoogleNearby final {
    using Clock = std::chrono::steady_clock;
    using Link = std::shared_ptr<NearbyLink>;
    struct Peer {
        Link link;
        bool incoming;
        bool approved = false;
        bool connected = false;
        Clock::time_point deadline = Clock::now() + std::chrono::seconds(60);
        std::set<NC_PAYLOAD_ID> outstanding{};
    };
    using Event = std::function<void(GoogleNearby&)>;
    std::mutex mutex_;
    std::deque<Event> queue_;
    bool overflow_ = false;
    Nearby& device_;
    Service* host_ = nullptr;
    std::string service_id_ = "org.openprox.link.v1";
    std::string advertised_, wanted_;
    bool browsing_ = false;
    std::optional<int> requesting_;
    std::map<int, Peer> peers_;
    std::mt19937_64 ids_{std::random_device{}()};
    NC_COMMON_OPTIONS options_{};
    NC_INSTANCE core_;

    static NC_DATA data(std::string& s) { return {s.size(), s.data()}; }
    static std::string copy(const NC_DATA& d) {
        return d.data && d.size <= 1200 ? std::string(d.data, d.size) : std::string();
    }
    static void enqueue(void* context, Event event) {
        auto& self = *static_cast<GoogleNearby*>(context);
        std::lock_guard<std::mutex> lock(self.mutex_);
        if (self.queue_.size() < 2048) self.queue_.push_back(std::move(event));
        else self.overflow_ = true;
    }
    static void status(NC_STATUS s, void* ctx) {
        if (s != NC_STATUS_SUCCESS) enqueue(ctx, [s](GoogleNearby&) {
            throw std::runtime_error("Nearby SDK status " + std::to_string(s));
        });
    }
    static void ended(NC_INSTANCE, int id, void* ctx) {
        enqueue(ctx, [id](GoogleNearby& self) { self.remove(id); });
    }
    static NC_CONNECTION_REQUEST_INFO request(std::string& hint) {
        return {data(hint),
            [](NC_INSTANCE, int id, const NC_CONNECTION_RESPONSE_INFO* info, void* ctx) {
                enqueue(ctx, [id, incoming = info->is_incoming_connection,
                              remote = copy(info->remote_endpoint_info),
                              digits = copy(info->authentication_token)](GoogleNearby& self) {
                    bool match = incoming ? self.host_ && remote == self.advertised_
                                          : self.requesting_ == id && remote == self.wanted_;
                    if (!match || digits.empty() || self.peers_.count(id) || self.peers_.size() >= 32) {
                        NcRejectConnection(self.core_, id, status, &self);
                        return;
                    }
                    auto link = incoming ? self.host_->open_nearby_link() : self.device_.open_nearby_link();
                    self.peers_.emplace(id, Peer{std::make_shared<NearbyLink>(std::move(link)), incoming});
                    self.on_code(id, digits);
                });
            },
            [](NC_INSTANCE, int id, void* ctx) {
                enqueue(ctx, [id](GoogleNearby& self) {
                    auto it = self.peers_.find(id);
                    if (it == self.peers_.end() || !it->second.approved) {
                        self.disconnect(id);
                        return;
                    }
                    auto& peer = it->second;
                    if (peer.connected) return;
                    peer.connected = true;
                    if (!peer.incoming) self.requesting_.reset();
                    self.on_ready(id, peer.incoming, peer.link);
                });
            },
            [](NC_INSTANCE core, int id, NC_STATUS, void* ctx) { ended(core, id, ctx); },
            ended,
            [](NC_INSTANCE, int id, NC_MEDIUM medium, void* ctx) {
                enqueue(ctx, [id, medium](GoogleNearby& self) { self.on_medium(id, medium); });
            }};
    }
    static void found(NC_INSTANCE, int id, const NC_DATA* hint, const NC_DATA* service, void* ctx) {
        enqueue(ctx, [id, name = copy(*service), info = copy(*hint)](GoogleNearby& self) {
            if (!self.browsing_ || name != self.service_id_ || info.empty() || info != self.wanted_ ||
                self.requesting_ || self.peers_.count(id)) return;
            self.browsing_ = false;
            self.requesting_ = id;
            NcStopDiscovery(self.core_, status, &self);
            NC_CONNECTION_OPTIONS options{};
            options.common_options = self.options_;
            options.auto_upgrade_bandwidth = options.enforce_topology_constraints = true;
            options.keep_alive_interval_millis = 5000;
            options.keep_alive_timeout_millis = 30000;
            auto info_request = request(self.wanted_);
            NcRequestConnection(self.core_, id, &info_request, &options, status, &self);
        });
    }
    static void receive(NC_INSTANCE, int id, const NC_PAYLOAD* payload, void* ctx) {
        auto bytes = payload->type == NC_PAYLOAD_TYPE_BYTES ? copy(payload->content.bytes.content) : "";
        enqueue(ctx, [id, bytes = std::move(bytes)](GoogleNearby& self) {
            auto it = self.peers_.find(id);
            if (it == self.peers_.end() || !it->second.approved) return;
            if (bytes.empty()) self.disconnect(id);
            else it->second.link->push(bytes);
        });
    }
    static void progress(NC_INSTANCE, int id, const NC_PAYLOAD_PROGRESS_INFO* info, void* ctx) {
        if (info->status == NC_PAYLOAD_PROGRESS_INFO_STATUS_INPROGRESS) return;
        enqueue(ctx, [id, payload = info->id](GoogleNearby& self) {
            auto it = self.peers_.find(id);
            if (it != self.peers_.end()) it->second.outstanding.erase(payload);
        });
    }
    void remove(int id) {
        if (requesting_ == id) requesting_.reset();
        auto it = peers_.find(id);
        if (it == peers_.end()) return;
        it->second.link->close();
        peers_.erase(it);
    }

public:
    // Reply with confirm(id, true) only after comparing codes on both devices.
    std::function<void(int, std::string)> on_code;
    std::function<void(int, bool, Link)> on_ready;
    std::function<void(int, NC_MEDIUM)> on_medium = [](int, NC_MEDIUM) {};

    explicit GoogleNearby(Nearby& device, NC_STRATEGY_TYPE strategy = NC_STRATEGY_TYPE_P2P_POINT_TO_POINT)
        : device_(device), core_(NcCreateService()) {
        if (!core_) throw std::runtime_error("Nearby Connections unavailable");
        options_.strategy.type = strategy;
        for (auto m : {NC_MEDIUM_BLUETOOTH, NC_MEDIUM_BLE, NC_MEDIUM_WIFI_LAN, NC_MEDIUM_WIFI_HOTSPOT,
                       NC_MEDIUM_WIFI_DIRECT, NC_MEDIUM_WIFI_AWARE, NC_MEDIUM_WEB_RTC, NC_MEDIUM_AWDL})
            options_.allowed_mediums[m] = true;
    }
    ~GoogleNearby() {
        for (auto& entry : peers_) entry.second.link->close();
        NcCloseService(core_);
    }
    // The service and device must outlive this provider.
    void advertise(Service& host) {
        if (host_ || !on_code || !on_ready) throw std::logic_error("Check callbacks and advertising state");
        advertised_ = host.discovery_hint();
        host_ = &host;
        NC_ADVERTISING_OPTIONS options{};
        options.common_options = options_;
        options.auto_upgrade_bandwidth = options.enforce_topology_constraints = true;
        options.enable_bluetooth_listening = options.enable_webrtc_listening = true;
        auto info = request(advertised_);
        auto name = data(service_id_);
        NcStartAdvertising(core_, &name, &options, &info, status, this);
    }
    void discover(std::string_view invitation_or_name) {
        if (browsing_ || requesting_ || !on_code || !on_ready) throw std::logic_error("Check callbacks and discovery state");
        wanted_ = device_.discovery_hint(invitation_or_name);
        browsing_ = true;
        NC_DISCOVERY_OPTIONS options{};
        options.common_options = options_;
        options.auto_upgrade_bandwidth = options.enforce_topology_constraints = true;
        NC_DISCOVERY_LISTENER listener{found, [](NC_INSTANCE, int, void*) {},
                                      [](NC_INSTANCE, int, NC_DISTANCE_INFO, void*) {}};
        auto name = data(service_id_);
        NcStartDiscovery(core_, &name, &options, &listener, status, this);
    }
    void stop_discovery() {
        if (browsing_) {
            browsing_ = false;
            NcStopDiscovery(core_, status, this);
        }
        if (requesting_) disconnect(*requesting_);
    }
    void confirm(int id, bool accept) {
        auto it = peers_.find(id);
        if (it == peers_.end() || it->second.approved) return;
        if (!accept) {
            remove(id);
            NcRejectConnection(core_, id, status, this);
            return;
        }
        it->second.approved = true;
        NcAcceptConnection(core_, id, {receive, progress}, status, this);
    }
    void upgrade(int id) { NcInitiateBandwidthUpgrade(core_, id, status, this); }
    void disconnect(int id) {
        remove(id);
        NcDisconnectFromEndpoint(core_, id, status, this);
    }
    // Drain the SDK event queue and send up to 16 outstanding packets per peer.
    void poll() {
        std::deque<Event> events;
        {
            std::lock_guard<std::mutex> lock(mutex_);
            if (overflow_) throw std::runtime_error("Nearby event queue overflow");
            events.swap(queue_);
        }
        for (auto& event : events) event(*this);
        for (auto it = peers_.begin(); it != peers_.end();) {
            auto& [id, peer] = *it++;
            if (!peer.connected) {
                if (Clock::now() > peer.deadline) disconnect(id);
                continue;
            }
            while (peer.outstanding.size() < 16) {
                auto bytes = peer.link->poll();
                if (bytes.empty()) break;
                NC_PAYLOAD packet{};
                packet.id = static_cast<NC_PAYLOAD_ID>(ids_() >> 1);
                packet.type = NC_PAYLOAD_TYPE_BYTES;
                packet.direction = NC_PAYLOAD_DIRECTION_OUTGOING;
                packet.content.bytes.content = data(bytes);
                peer.outstanding.insert(packet.id);
                NcSendPayload(core_, 1, &id, &packet, status, this);
            }
        }
    }
};
} // namespace openprox
