// Run through interop.py. Invitations arrive on stdin, never in process arguments.
package main

import (
	"bufio"
	"bytes"
	"fmt"
	"os"

	opx "github.com/upsidedly/openprox/bindings/go"
)

func must[T any](value T, err error) T {
	check(err)
	return value
}
func check(err error) {
	if err != nil {
		panic(err)
	}
}
func equal(got, want []byte) {
	if !bytes.Equal(got, want) {
		panic("binary mismatch")
	}
}

func main() {
	scanner := bufio.NewScanner(os.Stdin)
	if !scanner.Scan() {
		panic("missing invitation")
	}
	device := must(opx.Open(os.Args[1]))
	defer device.Close()
	direct := must(device.Listen("direct", opx.Direct))
	equal(must(device.DiscoveryHint(must(direct.Invite()))), must(direct.DiscoveryHint()))
	packetLink := must(direct.OpenNearbyLink())
	if packetLink.Push(make([]byte, 1201)) == nil {
		panic("oversized Nearby packet accepted")
	}
	check(packetLink.Close())
	check(direct.Close())
	service := must(device.Listen("local", "127.0.0.1:0"))
	if must(service.HasBluetooth()) || must(service.Invite()) == "" || must(service.Address()) == "" {
		panic("missing host details")
	}
	check(service.Close())
	address := os.Args[2]
	first := must(device.PairAt(scanner.Text(), address))
	check(first.Send(must(device.ID())))
	if must(first.Path()) != "lan" {
		panic("wrong path")
	}
	equal(must(first.Recv()), must(first.Peer()))
	check(first.Close())
	loop := must(device.FollowAt("interop", address))
	defer loop.Close()
	s := must(loop.Next())
	defer s.Close()
	data := []byte{0, 255, 128, 1}
	if s.SendDatagram(make([]byte, 1101)) == nil {
		panic("oversized datagram accepted")
	}
	check(s.Send(data))
	equal(must(s.Recv()), data)
	check(s.SendDatagram(data))
	equal(must(s.RecvDatagram()), data)
	bulk := bytes.Repeat(data, 32769)
	w := must(s.OpenStream())
	if must(w.Write(bulk)) != len(bulk) {
		panic("short write")
	}
	check(w.Finish())
	r := must(s.AcceptStream())
	defer r.Close()
	var got []byte
	for {
		chunk := must(r.ReadChunk())
		if len(chunk) == 0 {
			break
		}
		got = append(got, chunk...)
	}
	equal(got, bulk)
	check(s.Send([]byte("ok")))
	equal(must(s.Recv()), []byte("done"))
	fmt.Println("ok")
}
