#pragma once

#include "../native/openprox.h"
#include <stdexcept>
#include <string>
#include <string_view>
#include <utility>

namespace openprox {
namespace transport {
inline constexpr auto lan = "";
inline constexpr auto bluetooth = "ble";
inline constexpr auto automatic = "auto";
inline constexpr auto direct = "direct";
}
namespace detail {
struct Result {
    uint32_t handle;
    std::string data;
};

inline Result call(uint32_t handle, const char* operation, std::string_view data = {},
                   const std::string& option = {}) {
    if (option.find('\0') != std::string::npos)
        throw std::invalid_argument("NUL in name or address");
    struct Reply {
        opx_reply raw;
        ~Reply() { opx_free(raw); }
    } reply{opx_call(handle, operation, reinterpret_cast<const uint8_t*>(data.data()),
                     data.size(), option.c_str())};
    const auto& raw = reply.raw;
    std::string bytes;
    if (raw.len) bytes.assign(reinterpret_cast<const char*>(raw.data), raw.len);
    if (raw.value < 0) throw std::runtime_error(bytes);
    return {static_cast<uint32_t>(raw.value), std::move(bytes)};
}

// The Rust registry makes close idempotent. Keep the identifier immutable
// during concurrent close and receive operations.
class Resource {
    uint32_t handle_;
protected:
    Result call(const char* op, std::string_view data = {}, const std::string& option = {}) const {
        return detail::call(handle_, op, data, option);
    }
public:
    explicit Resource(Result result) noexcept : handle_(result.handle) {}
    Resource(const Resource&) = delete;
    Resource& operator=(const Resource&) = delete;
    Resource(Resource&& other) noexcept : handle_(std::exchange(other.handle_, 0)) {}
    Resource& operator=(Resource&& other) noexcept {
        if (this != &other) {
            close();
            handle_ = std::exchange(other.handle_, 0);
        }
        return *this;
    }
    uint32_t native_handle() const noexcept { return handle_; }
    void close() const noexcept { opx_close(handle_); }
    ~Resource() { close(); }
};
} // namespace detail

class SendStream final : public detail::Resource {
public:
    using Resource::Resource;
    void write(std::string_view data) const { call("write", data); }
    void finish() const { call("finish"); close(); }
};

class ReceiveStream final : public detail::Resource {
public:
    using Resource::Resource;
    // Empty at EOF, up to 64 KiB per read.
    std::string read() const { return call("read").data; }
};

class Session final : public detail::Resource {
public:
    using Resource::Resource;
    std::string path() const { return call("path").data; }
    std::string peer() const { return call("peer").data; }
    void send(std::string_view data) const { call("send", data); }
    std::string recv() const { return call("recv").data; }
    void send_datagram(std::string_view data) const { call("send_datagram", data); }
    std::string recv_datagram() const { return call("recv_datagram").data; }
    SendStream open_stream() const { return SendStream(call("open_stream")); }
    ReceiveStream accept_stream() const { return ReceiveStream(call("accept_stream")); }
};

class NearbyLink final : public detail::Resource {
public:
    using Resource::Resource;
    std::string pull() const { return call("pull").data; }
    std::string poll() const { return call("poll").data; }
    void push(std::string_view bytes) const { call("push", bytes); }
    Session pair(std::string_view invitation) const { return Session(call("pair", invitation)); }
    Session connect(std::string_view name) const { return Session(call("connect", name)); }
};

class Service final : public detail::Resource {
public:
    NearbyLink open_nearby_link() const { return NearbyLink(call("link", "nearby")); }
    std::string discovery_hint() const { return call("hint").data; }
    using Resource::Resource;
    std::string invite() const { return call("invite").data; }
    // Blocks for the life of the path or session. ICE URLs are separated by newlines.
    void serve_webrtc(const Session& session, std::string_view ice_servers = {}) const {
        call("webrtc", ice_servers, std::to_string(session.native_handle()));
    }
    bool has_bluetooth() const { return call("bluetooth").data.at(0) == 1; }
    std::string address() const { return call("address").data; }
    Session accept() const { return Session(call("accept")); }
};

class Connections final : public detail::Resource {
public:
    using Resource::Resource;
    Session next() const { return Session(call("next")); }
};

class Nearby final : public detail::Resource {
public:
    explicit Nearby(std::string_view directory) : Resource(detail::call(0, "open", directory)) {}
    NearbyLink open_nearby_link() const { return NearbyLink(call("link", "nearby")); }
    std::string discovery_hint(std::string_view input) const { return call("hint", input).data; }
    // Blocks for the life of the path or session. ICE URLs are separated by newlines.
    void hold_webrtc(const Session& session, std::string_view ice_servers = {}) const {
        call("webrtc", ice_servers, std::to_string(session.native_handle()));
    }
    std::string id() const { return call("id").data; }
    Service advertise(std::string_view name, const std::string& address = {}) const {
        return Service(call("advertise", name, address));
    }
    Session pair(std::string_view invitation, const std::string& address = {}) const {
        return Session(call("pair", invitation, address));
    }
    Session connect(std::string_view name, const std::string& address = {}) const {
        return Session(call("connect", name, address));
    }
    Connections follow(std::string_view name, const std::string& address = {}) const {
        return Connections(call("follow", name, address));
    }
    void revoke(const std::string& name, std::string_view peer) const { call("revoke", peer, name); }
    void forget(std::string_view name) const { call("forget", name); }
};
} // namespace openprox
