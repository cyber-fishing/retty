"""Optional SSH link simulator for test-ssh.sh's own loopback server.

Add 30 ms in each direction and cap the aggregate downstream at 2 MiB/s.
Delay packets concurrently so the latency is independent of packet size.
"""
import os
import queue
import socket
import sys
import threading
import time


def relay(read, write, limit=0):
    pending = queue.Queue(maxsize=64)

    def collect():
        while data := read(16384):
            pending.put((time.monotonic() + 0.030, data))
        pending.put(None)

    threading.Thread(target=collect, daemon=True).start()
    available = time.monotonic()
    while packet := pending.get():
        deadline, data = packet
        available = max(deadline, available) + (len(data) / limit if limit else 0)
        delay = available - time.monotonic()
        if delay > 0:
            time.sleep(delay)
        write(data)


with socket.create_connection(("127.0.0.1", int(sys.argv[1]))) as conn:
    conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)

    def upload():
        relay(lambda size: os.read(0, size), conn.sendall)
        conn.shutdown(socket.SHUT_WR)

    counter = os.getenv("RETTY_TEST_WIRE")
    total = 0

    def deliver(data):
        global total
        if counter:
            total += len(data)
            # Count encrypted bytes without retaining the traffic.
            with open(counter, "ab") as count:
                count.truncate(total)
        while data:
            data = data[os.write(1, data):]

    threading.Thread(target=upload, daemon=True).start()
    relay(conn.recv, deliver, 2 * 1024 * 1024)
