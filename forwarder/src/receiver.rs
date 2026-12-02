use std::io;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};

use crate::buffer::Buffer;

/// Maximum UDP datagram size we accept (65 KB).
const MAX_DATAGRAM_SIZE: usize = 65 * 1024;
/// SO_RCVBUF size to request from the OS (4 MB).
const RECV_BUF_SIZE: usize = 4 * 1024 * 1024;
/// Read timeout used for clean shutdown checks.
const READ_DEADLINE: Duration = Duration::from_secs(1);

/// Atomic stats counters updated by [`UdpReceiver`].
#[derive(Debug, Default)]
pub struct ReceiverStats {
    pub packets_received: AtomicU64,
    pub bytes_received: AtomicU64,
    pub packets_dropped: AtomicU64,
}

/// Listens for UDP datagrams and enqueues them into a [`Buffer`].
pub struct UdpReceiver {
    addr: String,
    buf: Buffer,
    stats: Arc<ReceiverStats>,
}

impl UdpReceiver {
    /// Creates a new `UdpReceiver` targeting `addr`, writing datagrams into `buf`.
    pub fn new(addr: impl Into<String>, buf: Buffer) -> Self {
        Self {
            addr: addr.into(),
            buf,
            stats: Arc::new(ReceiverStats::default()),
        }
    }

    /// Returns a shared handle to the receiver's atomic stats counters.
    pub fn stats(&self) -> Arc<ReceiverStats> {
        Arc::clone(&self.stats)
    }

    /// Binds the UDP socket and returns it ready for [`run_with_socket`](Self::run_with_socket).
    pub fn bind(&self) -> io::Result<(UdpSocket, SocketAddr)> {
        let sock_addr = self.addr.to_socket_addrs()?.next().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "no socket address resolved")
        })?;

        let socket = Socket::new(
            Domain::for_address(sock_addr),
            Type::DGRAM,
            Some(Protocol::UDP),
        )?;
        socket.bind(&sock_addr.into())?;

        if let Err(err) = socket.set_recv_buffer_size(RECV_BUF_SIZE) {
            eprintln!("warning: failed to set SO_RCVBUF to {RECV_BUF_SIZE}: {err}");
        }

        let udp_socket: UdpSocket = socket.into();
        udp_socket.set_read_timeout(Some(READ_DEADLINE))?;
        let local_addr = udp_socket.local_addr()?;
        Ok((udp_socket, local_addr))
    }

    /// Binds a UDP socket and reads datagrams in a loop until `shutdown` is set.
    pub fn run(&self, shutdown: &AtomicBool) -> io::Result<()> {
        let (socket, _) = self.bind()?;
        eprintln!("UDP receiver listening on {}", self.addr);
        self.run_with_socket(socket, shutdown)
    }

    /// Reads datagrams from an already-bound socket until `shutdown` is set.
    pub fn run_with_socket(&self, socket: UdpSocket, shutdown: &AtomicBool) -> io::Result<()> {
        let mut read_buf = vec![0u8; MAX_DATAGRAM_SIZE];

        while !shutdown.load(Ordering::Relaxed) {
            match socket.recv_from(&mut read_buf) {
                Ok((n, _)) => {
                    self.stats.packets_received.fetch_add(1, Ordering::Relaxed);
                    self.stats
                        .bytes_received
                        .fetch_add(n as u64, Ordering::Relaxed);

                    let payload = read_buf[..n].to_vec();
                    if !self.buf.try_enqueue(payload) {
                        let dropped =
                            self.stats.packets_dropped.fetch_add(1, Ordering::Relaxed) + 1;
                        if dropped % 1000 == 1 {
                            eprintln!("buffer full — dropped packet ({dropped} total dropped)");
                        }
                    }
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(err) => return Err(err),
            }
        }

        eprintln!("UDP receiver shutting down");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn receives_udp_datagram() {
        let buf = Buffer::new(16);
        let recv = UdpReceiver::new("127.0.0.1:0", buf.clone());
        let (socket, addr) = recv.bind().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let stats = recv.stats();
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_clone = Arc::clone(&shutdown);

        let handle = thread::spawn(move || recv.run_with_socket(socket, &shutdown_clone));

        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        sender.send_to(b"hello-akari", addr).unwrap();

        let batch = buf.dequeue_batch(1, Duration::from_secs(1));
        assert_eq!(batch, vec![b"hello-akari".to_vec()]);

        shutdown.store(true, Ordering::Relaxed);
        handle.join().unwrap().unwrap();

        assert_eq!(stats.packets_received.load(Ordering::Relaxed), 1);
        assert_eq!(stats.bytes_received.load(Ordering::Relaxed), 11);
        assert_eq!(stats.packets_dropped.load(Ordering::Relaxed), 0);
    }
}
