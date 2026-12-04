"""Disposable blocker setup and network isolation observer for detector runs."""
import selectors
import socket
import threading
import time


async def initial_setup(config):
    from stealthish.ownership import ProfileLock
    from stealthish.session import BrowserSession
    with ProfileLock(config.data_dir) as lock:
        session = BrowserSession(config)
        try:
            await session._maintenance_open(lock, initialize=True)
        finally:
            await session.close()


class HostCanary:
    """TCP and UDP observers on host loopback, outside the test network."""

    def __enter__(self):
        self.tcp = socket.socket()
        self.tcp.bind(("127.0.0.1", 0))
        self.tcp.listen()
        self.port = self.tcp.getsockname()[1]
        self.udp = socket.socket(type=socket.SOCK_DGRAM)
        self.udp.bind(("127.0.0.1", self.port))
        # Positive controls verify both listeners before isolated attempts.
        with socket.create_connection(("127.0.0.1", self.port), timeout=2):
            connection, _ = self.tcp.accept()
            connection.close()
        with socket.socket(type=socket.SOCK_DGRAM) as client:
            client.sendto(b"positive-control", ("127.0.0.1", self.port))
            self.udp.settimeout(2)
            assert self.udp.recv(100) == b"positive-control"
            self.udp.settimeout(None)
        self.received = {"tcp": 0, "udp": 0}
        self.stop = threading.Event()
        self.thread = threading.Thread(target=self.observe, daemon=True)
        self.thread.start()
        return self

    def observe(self):
        with selectors.DefaultSelector() as selector:
            selector.register(self.tcp, selectors.EVENT_READ, "tcp")
            selector.register(self.udp, selectors.EVENT_READ, "udp")
            while not self.stop.is_set():
                for key, _ in selector.select(timeout=0.1):
                    if key.data == "tcp":
                        connection, _ = self.tcp.accept()
                        connection.close()
                    else:
                        self.udp.recv(1024)
                    self.received[key.data] += 1

    def __exit__(self, *args):
        time.sleep(0.15)
        self.stop.set()
        self.thread.join(timeout=2)
        self.tcp.close()
        self.udp.close()
