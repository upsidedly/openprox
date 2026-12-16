// Package openprox provides authenticated, direct sessions on a local network.
// Close each returned resource. Close can interrupt a blocked accept or receive.
package openprox

/*
#cgo LDFLAGS: -L${SRCDIR}/../../target/release -lopenprox_native
#cgo darwin linux LDFLAGS: -Wl,-rpath,${SRCDIR}/../../target/release
#include <stdlib.h>
#include "../native/openprox.h"
*/
import "C"
import (
	"errors"
	"strconv"
	"strings"
	"unsafe"
)

const (
	LAN       = ""
	Bluetooth = "ble"
	Auto      = "auto"
	Direct    = "direct"
)

type resource struct{ id C.uint32_t }

func (r resource) Close() error {
	C.opx_close(r.id)
	return nil
}

func (r resource) call(op string, data []byte, option string) (resource, []byte, error) {
	if strings.IndexByte(option, 0) >= 0 {
		return resource{}, nil, errors.New("NUL in name or address")
	}
	operation, arg := C.CString(op), C.CString(option)
	defer C.free(unsafe.Pointer(operation))
	defer C.free(unsafe.Pointer(arg))
	reply := C.opx_call(r.id, operation, (*C.uint8_t)(unsafe.Pointer(unsafe.SliceData(data))), C.size_t(len(data)), arg)
	defer C.opx_free(reply)
	payload := C.GoBytes(unsafe.Pointer(reply.data), C.int(reply.len))
	if reply.value < 0 {
		return resource{}, nil, errors.New(string(payload))
	}
	return resource{C.uint32_t(reply.value)}, payload, nil
}

func (r resource) get(op string) ([]byte, error) {
	_, b, err := r.call(op, nil, "")
	return b, err
}
func (r resource) put(op string, b []byte) error {
	_, _, err := r.call(op, b, "")
	return err
}

type Nearby struct{ resource }
type Service struct{ resource }
type Session struct{ resource }
type Connections struct{ resource }
type SendStream struct{ resource }
type ReceiveStream struct{ resource }

// NearbyLink carries whole packets over one application-supplied path.
type NearbyLink struct{ resource }

func (r resource) webrtc(s *Session, ice []string) error {
	_, _, err := r.call("webrtc", []byte(strings.Join(ice, "\n")), strconv.FormatUint(uint64(s.id), 10))
	return err
}

// HoldWebRTC offers a path to a host running ServeWebRTC and blocks until that path ends.
func (d *Nearby) HoldWebRTC(s *Session, iceServers ...string) error { return d.webrtc(s, iceServers) }

// ServeWebRTC answers a session's offers. It returns an error when the session closes.
func (s *Service) ServeWebRTC(session *Session, iceServers ...string) error {
	return s.webrtc(session, iceServers)
}

func (d *Nearby) DiscoveryHint(invitationOrName string) ([]byte, error) {
	_, hint, err := d.call("hint", []byte(invitationOrName), "")
	return hint, err
}
func (s *Service) DiscoveryHint() ([]byte, error) { return s.get("hint") }
func (r resource) nearbyLink() (*NearbyLink, error) {
	h, _, err := r.call("link", []byte("nearby"), "")
	if err != nil {
		return nil, err
	}
	return &NearbyLink{h}, nil
}
func (d *Nearby) OpenNearbyLink() (*NearbyLink, error)  { return d.nearbyLink() }
func (s *Service) OpenNearbyLink() (*NearbyLink, error) { return s.nearbyLink() }
func (l *NearbyLink) Pull() ([]byte, error)             { return l.get("pull") }
func (l *NearbyLink) Push(packet []byte) error          { return l.put("push", packet) }
func (l *NearbyLink) Pair(invitation string) (*Session, error) {
	return l.session("pair", invitation, "")
}
func (l *NearbyLink) Connect(name string) (*Session, error) {
	return l.session("connect", name, "")
}

func Open(directory string) (*Nearby, error) {
	r, _, err := resource{}.call("open", []byte(directory), "")
	if err != nil {
		return nil, err
	}
	return &Nearby{r}, nil
}

func (d *Nearby) ID() ([]byte, error) { return d.get("id") }

func (d *Nearby) Advertise(name string) (*Service, error) {
	return d.Listen(name, "")
}

// Listen selects a transport or binds an IPv4 address without mDNS. Port zero selects a free port.
func (d *Nearby) Listen(name, address string) (*Service, error) {
	r, _, err := d.call("advertise", []byte(name), address)
	if err != nil {
		return nil, err
	}
	return &Service{r}, nil
}

func (r resource) session(op, arg, address string) (*Session, error) {
	h, _, err := r.call(op, []byte(arg), address)
	if err != nil {
		return nil, err
	}
	return &Session{h}, nil
}

func (d *Nearby) Pair(invitation string) (*Session, error) { return d.PairAt(invitation, "") }
func (d *Nearby) PairAt(invitation, address string) (*Session, error) {
	return d.session("pair", invitation, address)
}
func (d *Nearby) Connect(name string) (*Session, error) { return d.ConnectAt(name, "") }
func (d *Nearby) ConnectAt(name, address string) (*Session, error) {
	return d.session("connect", name, address)
}
func (d *Nearby) Follow(name string) (*Connections, error) { return d.FollowAt(name, "") }
func (d *Nearby) FollowAt(name, address string) (*Connections, error) {
	r, _, err := d.call("follow", []byte(name), address)
	if err != nil {
		return nil, err
	}
	return &Connections{r}, nil
}
func (d *Nearby) Forget(name string) error { return d.put("forget", []byte(name)) }
func (d *Nearby) Revoke(name string, peer []byte) error {
	_, _, err := d.call("revoke", peer, name)
	return err
}

func (s *Service) Invite() (string, error) { b, err := s.get("invite"); return string(b), err }
func (s *Service) HasBluetooth() (bool, error) {
	b, err := s.get("bluetooth")
	return len(b) == 1 && b[0] == 1, err
}

func (s *Service) Address() (string, error)    { b, err := s.get("address"); return string(b), err }
func (s *Service) Accept() (*Session, error)   { return s.session("accept", "", "") }
func (c *Connections) Next() (*Session, error) { return c.session("next", "", "") }

func (s *Session) Path() (string, error)          { b, err := s.get("path"); return string(b), err }
func (s *Session) Peer() ([]byte, error)          { return s.get("peer") }
func (s *Session) Send(data []byte) error         { return s.put("send", data) }
func (s *Session) Recv() ([]byte, error)          { return s.get("recv") }
func (s *Session) SendDatagram(data []byte) error { return s.put("send_datagram", data) }
func (s *Session) RecvDatagram() ([]byte, error)  { return s.get("recv_datagram") }
func (s *Session) OpenStream() (*SendStream, error) {
	r, _, err := s.call("open_stream", nil, "")
	if err != nil {
		return nil, err
	}
	return &SendStream{r}, nil
}
func (s *Session) AcceptStream() (*ReceiveStream, error) {
	r, _, err := s.call("accept_stream", nil, "")
	if err != nil {
		return nil, err
	}
	return &ReceiveStream{r}, nil
}

func (w *SendStream) Write(data []byte) (int, error) {
	if err := w.put("write", data); err != nil {
		return 0, err
	}
	return len(data), nil
}
func (w *SendStream) Finish() error {
	if err := w.put("finish", nil); err != nil {
		return err
	}
	return w.Close()
}

// ReadChunk returns up to 64 KiB. An empty slice indicates EOF.
func (r *ReceiveStream) ReadChunk() ([]byte, error) { return r.get("read") }
