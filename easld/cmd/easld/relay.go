package main

import (
	"io"
	"net"
)

func copySocket(conn *net.UnixConn, in io.Reader, out io.Writer) error {
	defer conn.Close()
	go func() {
		if _, err := io.Copy(conn, in); err != nil || conn.CloseWrite() != nil {
			conn.Close()
		}
	}()
	_, err := io.Copy(out, conn)
	return err
}
