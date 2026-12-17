//! "Which sockets are ready?" - epoll on Linux, select on Windows (dev only).
//! `wait` is called once per loop turn and is the only place the server waits.

use crate::server::{Client, Phase};
use std::collections::HashMap;
use std::net::TcpListener;
use std::time::Duration;

pub struct Ready {
    pub accepts: Vec<usize>,
    pub clients: Vec<usize>,
}

#[cfg(target_os = "linux")]
pub use linux::Poller;
#[cfg(not(any(target_os = "linux", windows)))]
pub use unsupported::Poller;
#[cfg(windows)]
pub use windows::Poller;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::os::fd::{AsRawFd, RawFd};

    /// Marks an epoll event as coming from a listener (not a client).
    const LISTENER_TAG: u64 = 1 << 63;

    pub struct Poller {
        epfd: RawFd,
    }

    impl Poller {
        pub fn new(listeners: &[TcpListener]) -> std::io::Result<Self> {
            let epfd = unsafe { libc::epoll_create1(0) };
            if epfd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let poller = Poller { epfd };
            for (i, l) in listeners.iter().enumerate() {
                poller.ctl(
                    libc::EPOLL_CTL_ADD,
                    l.as_raw_fd(),
                    LISTENER_TAG | i as u64,
                    libc::EPOLLIN as u32,
                )?;
            }
            Ok(poller)
        }

        fn ctl(&self, op: i32, fd: RawFd, data: u64, events: u32) -> std::io::Result<()> {
            let mut ev = libc::epoll_event { events, u64: data };
            let r = unsafe { libc::epoll_ctl(self.epfd, op, fd, &mut ev) };
            if r < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        }

        pub fn add_client(
            &mut self,
            key: usize,
            stream: &std::net::TcpStream,
        ) -> std::io::Result<()> {
            self.ctl(
                libc::EPOLL_CTL_ADD,
                stream.as_raw_fd(),
                key as u64,
                libc::EPOLLIN as u32,
            )
        }

        pub fn set_phase(
            &mut self,
            key: usize,
            stream: &std::net::TcpStream,
            phase: Phase,
        ) -> std::io::Result<()> {
            let events = match phase {
                Phase::Reading => libc::EPOLLIN,
                Phase::Writing => libc::EPOLLOUT,
                // Stop watching the socket while its CGI script runs.
                Phase::RunningCgi => return self.remove_client(key, stream),
            } as u32;
            match self.ctl(libc::EPOLL_CTL_MOD, stream.as_raw_fd(), key as u64, events) {
                // Was removed for CGI: register it again.
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {
                    self.ctl(libc::EPOLL_CTL_ADD, stream.as_raw_fd(), key as u64, events)
                }
                other => other,
            }
        }

        pub fn remove_client(
            &mut self,
            _key: usize,
            stream: &std::net::TcpStream,
        ) -> std::io::Result<()> {
            // Old kernels need a non-null pointer here.
            let mut ev = libc::epoll_event { events: 0, u64: 0 };
            let r = unsafe {
                libc::epoll_ctl(self.epfd, libc::EPOLL_CTL_DEL, stream.as_raw_fd(), &mut ev)
            };
            if r < 0 {
                let e = std::io::Error::last_os_error();
                // Already gone (client closed first): fine.
                if e.raw_os_error() == Some(libc::ENOENT) || e.raw_os_error() == Some(libc::EBADF) {
                    return Ok(());
                }
                return Err(e);
            }
            Ok(())
        }

        pub fn wait(
            &mut self,
            _listeners: &[TcpListener],
            _clients: &HashMap<usize, Client>,
            timeout: Duration,
        ) -> std::io::Result<Ready> {
            let mut events: [libc::epoll_event; 256] = unsafe { std::mem::zeroed() };
            let timeout_ms = timeout.as_millis().min(i32::MAX as u128) as i32;
            let n = unsafe {
                libc::epoll_wait(
                    self.epfd,
                    events.as_mut_ptr(),
                    events.len() as i32,
                    timeout_ms,
                )
            };
            if n < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::Interrupted {
                    return Ok(Ready {
                        accepts: Vec::new(),
                        clients: Vec::new(),
                    });
                }
                return Err(e);
            }
            let mut ready = Ready {
                accepts: Vec::new(),
                clients: Vec::new(),
            };
            for ev in &events[..n as usize] {
                let data = ev.u64;
                if data & LISTENER_TAG != 0 {
                    ready.accepts.push((data & !LISTENER_TAG) as usize);
                } else {
                    ready.clients.push(data as usize);
                }
            }
            Ok(ready)
        }
    }

    impl Drop for Poller {
        fn drop(&mut self) {
            unsafe {
                libc::close(self.epfd);
            }
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use crate::server::stream_key;
    use std::os::windows::io::AsRawSocket;

    #[repr(C)]
    struct FdSet {
        count: u32,
        sockets: [usize; 64],
    }
    #[repr(C)]
    struct TimeVal {
        sec: i32,
        usec: i32,
    }
    #[link(name = "Ws2_32")]
    unsafe extern "system" {
        fn select(
            nfds: i32,
            readfds: *mut FdSet,
            writefds: *mut FdSet,
            exceptfds: *mut FdSet,
            timeout: *const TimeVal,
        ) -> i32;
    }

    pub struct Poller;

    impl Poller {
        pub fn new(_listeners: &[TcpListener]) -> std::io::Result<Self> {
            Ok(Poller)
        }

        pub fn add_client(
            &mut self,
            _key: usize,
            _stream: &std::net::TcpStream,
        ) -> std::io::Result<()> {
            Ok(())
        }

        pub fn set_phase(
            &mut self,
            _key: usize,
            _stream: &std::net::TcpStream,
            _phase: Phase,
        ) -> std::io::Result<()> {
            Ok(())
        }

        pub fn remove_client(
            &mut self,
            _key: usize,
            _stream: &std::net::TcpStream,
        ) -> std::io::Result<()> {
            Ok(())
        }

        pub fn wait(
            &mut self,
            listeners: &[TcpListener],
            clients: &HashMap<usize, Client>,
            timeout: Duration,
        ) -> std::io::Result<Ready> {
            fn empty() -> FdSet {
                FdSet {
                    count: 0,
                    sockets: [0; 64],
                }
            }
            fn add(set: &mut FdSet, sock: usize) -> std::io::Result<()> {
                if set.count as usize >= set.sockets.len() {
                    return Err(std::io::Error::other(
                        "select FD_SETSIZE reached (64 sockets)",
                    ));
                }
                set.sockets[set.count as usize] = sock;
                set.count += 1;
                Ok(())
            }
            let mut reads = empty();
            let mut writes = empty();
            // select can watch at most 64 sockets; stop accepting when full.
            let client_capacity = 64usize.saturating_sub(listeners.len());
            if clients.len() < client_capacity {
                for l in listeners {
                    add(&mut reads, l.as_raw_socket() as usize)?;
                }
            }
            for (&k, c) in clients {
                match c.phase {
                    Phase::Reading => add(&mut reads, k)?,
                    Phase::Writing => add(&mut writes, k)?,
                    Phase::RunningCgi => {}
                }
            }
            if reads.count == 0 && writes.count == 0 {
                // select fails with nothing to watch; just wait out the timeout.
                std::thread::sleep(timeout);
                return Ok(Ready {
                    accepts: Vec::new(),
                    clients: Vec::new(),
                });
            }
            let tv = TimeVal {
                sec: timeout.as_secs() as i32,
                usec: timeout.subsec_micros() as i32,
            };
            let n = unsafe { select(0, &mut reads, &mut writes, std::ptr::null_mut(), &tv) };
            if n == -1 {
                return Err(std::io::Error::last_os_error());
            }
            let is_ready =
                |set: &FdSet, socket: usize| set.sockets[..set.count as usize].contains(&socket);
            let mut ready = Ready {
                accepts: Vec::new(),
                clients: Vec::new(),
            };
            for (i, l) in listeners.iter().enumerate() {
                if is_ready(&reads, l.as_raw_socket() as usize) {
                    ready.accepts.push(i);
                }
            }
            for (&k, c) in clients {
                let sock = stream_key(&c.stream);
                debug_assert_eq!(sock, k);
                if is_ready(&reads, k) || is_ready(&writes, k) {
                    ready.clients.push(k);
                }
            }
            Ok(ready)
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod unsupported {
    use super::*;

    pub struct Poller;

    impl Poller {
        pub fn new(_listeners: &[TcpListener]) -> std::io::Result<Self> {
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "this server implements readiness waits for Linux (epoll) and Windows (select) only",
            ))
        }
        pub fn add_client(
            &mut self,
            _key: usize,
            _stream: &std::net::TcpStream,
        ) -> std::io::Result<()> {
            Ok(())
        }
        pub fn set_phase(
            &mut self,
            _key: usize,
            _stream: &std::net::TcpStream,
            _phase: Phase,
        ) -> std::io::Result<()> {
            Ok(())
        }
        pub fn remove_client(
            &mut self,
            _key: usize,
            _stream: &std::net::TcpStream,
        ) -> std::io::Result<()> {
            Ok(())
        }
        pub fn wait(
            &mut self,
            _listeners: &[TcpListener],
            _clients: &HashMap<usize, Client>,
            _timeout: Duration,
        ) -> std::io::Result<Ready> {
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "unsupported platform",
            ))
        }
    }
}
