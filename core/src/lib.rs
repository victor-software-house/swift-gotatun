#![allow(non_snake_case)]

use std::collections::VecDeque;
use std::ffi::{CStr, CString};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, ToSocketAddrs};
use std::os::fd::{AsRawFd, IntoRawFd};
use std::os::raw::{c_char, c_int, c_void};
use std::os::unix::net::UnixStream as StdUnixStream;
use std::slice;
use std::sync::atomic::{AtomicI32, AtomicI64, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gotatun_crypto::x25519::{PublicKey, StaticSecret};
use gotatun_noise::index_table::IndexTable;
use gotatun_noise::rate_limiter::RateLimiter;
use gotatun_noise::{PresharedKey, Tunn, TunnResult};
use gotatun_packet::{Packet, PacketBufPool, WgKind};
use mio::net::{UdpSocket, UnixStream as MioUnixStream};
use mio::{Events, Interest, Poll, Token, Waker};
use smoltcp::iface::{Config, Interface, PollResult, SocketHandle, SocketSet};
use smoltcp::phy::{ChecksumCapabilities, Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::{tcp, udp};
use smoltcp::time::Instant as SmolInstant;
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr, IpEndpoint};

const UDP_TOKEN: Token = Token(0);
const WAKE_TOKEN: Token = Token(1);
const FIRST_FD_TOKEN: usize = 100;

static NEXT_EPHEMERAL: OnceLock<AtomicU16> = OnceLock::new();

fn alloc_ephemeral() -> u16 {
    let ctr = NEXT_EPHEMERAL.get_or_init(|| {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0)
            ^ (std::process::id().wrapping_mul(2_654_435_761));
        AtomicU16::new((seed % 20_000) as u16)
    });
    let p = ctr.fetch_add(1, Ordering::Relaxed);
    40_000 + (p % 20_000)
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn malloc_zone_pressure_relief(zone: *mut libc::c_void, goal: libc::size_t) -> libc::size_t;
}

fn release_freed_memory() {
    #[cfg(target_os = "macos")]
    unsafe {
        let _ = malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        let _ = libc::malloc_trim(0);
    }
}

#[repr(C)]
pub struct GotaTunConfig {
    pub private_key: [u8; 32],
    pub peer_public_key: [u8; 32],
    pub preshared_key: [u8; 32],
    pub has_preshared_key: i32,
    pub endpoint_host: *const c_char,
    pub endpoint_port: u16,
    pub local_ipv4: *const c_char,
    pub local_ipv6: *const c_char,
    pub mtu: u16,
    pub keepalive_secs: u16,
    pub tcp_buf_kb: u32,
}

#[repr(C)]
pub struct GotaTunStats {
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub last_handshake_age_ms: i64,
    pub active_streams: u32,
    pub last_rtt_ms: i32,
}

pub type DialFdCallback = extern "C" fn(*mut c_void, i32, *const c_char);
pub type UdpCallback = extern "C" fn(*mut c_void, *const u8, isize, *const c_char);

#[derive(Clone, Copy)]
struct SendPtr(*mut c_void);
unsafe impl Send for SendPtr {}

struct AtomicStats {
    tx_bytes: AtomicU64,
    rx_bytes: AtomicU64,
    last_handshake_age_ms: AtomicI64,
    active_streams: AtomicU32,
    last_rtt_ms: AtomicI32,
}

impl AtomicStats {
    fn new() -> Self {
        Self {
            tx_bytes: AtomicU64::new(0),
            rx_bytes: AtomicU64::new(0),
            last_handshake_age_ms: AtomicI64::new(-1),
            active_streams: AtomicU32::new(0),
            last_rtt_ms: AtomicI32::new(-1),
        }
    }
}

struct StreamState {
    rx_buf: VecDeque<u8>,
    tx_buf: VecDeque<u8>,
    rx_cap: usize,
    tx_cap: usize,
    rx_stalled: bool,
    connected: bool,
    tx_eof: bool,
    rx_eof: bool,
    closed: bool,
    error: Option<String>,
}

struct StreamShared {
    state: Mutex<StreamState>,
    cv: Condvar,
    waker: Arc<Waker>,
}

struct UdpShared {
    state: Mutex<Option<Result<Vec<u8>, String>>>,
    cv: Condvar,
}

enum UdpReplyTarget {
    Sync(Arc<UdpShared>),
    Async { ctx: SendPtr, cb: UdpCallback },
}

enum Command {
    DialTcp {
        dst: IpEndpoint,
        stream: Arc<StreamShared>,
    },
    DialTcpFd {
        dst: IpEndpoint,
        deadline: Option<Instant>,
        ctx: SendPtr,
        cb: DialFdCallback,
    },
    UdpExchange {
        dst: IpEndpoint,
        req: Vec<u8>,
        deadline: Instant,
        target: UdpReplyTarget,
    },
    Shutdown,
}

struct FdBridgeEntry {
    handle: SocketHandle,
    token: Token,
    reactor_stream: MioUnixStream,
    registered: bool,
    client_fd: Option<i32>,
    pending_cb: Option<(SendPtr, DialFdCallback)>,
    deadline: Option<Instant>,
    rx_eof_sent: bool,
    tx_eof_received: bool,
    sent_fin: bool,
}

pub struct GotaTunTunnel {
    cmds: Arc<Mutex<VecDeque<Command>>>,
    waker: Arc<Waker>,
    stats: Arc<AtomicStats>,
    buf_bytes: usize,
    thread: Option<JoinHandle<()>>,
}

pub struct GotaTunStream {
    shared: Arc<StreamShared>,
}

struct WgRxToken(Packet);
impl RxToken for WgRxToken {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(&self.0)
    }
}

struct WgTxToken<'a> {
    tx_queue: &'a mut VecDeque<Packet>,
    pool: &'a PacketBufPool<2048>,
}

impl<'a> TxToken for WgTxToken<'a> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut pkt = self.pool.get();
        pkt.truncate(len);
        let res = f(&mut pkt.buf_mut()[..len]);
        self.tx_queue.push_back(pkt);
        res
    }
}

struct WgDevice {
    rx_queue: VecDeque<Packet>,
    tx_queue: VecDeque<Packet>,
    pool: PacketBufPool<2048>,
    mtu: usize,
}

impl Device for WgDevice {
    type RxToken<'a>
        = WgRxToken
    where
        Self: 'a;
    type TxToken<'a>
        = WgTxToken<'a>
    where
        Self: 'a;

    fn receive(&mut self, _timestamp: SmolInstant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        self.rx_queue.pop_front().map(|pkt| {
            (
                WgRxToken(pkt),
                WgTxToken {
                    tx_queue: &mut self.tx_queue,
                    pool: &self.pool,
                },
            )
        })
    }

    fn transmit(&mut self, _timestamp: SmolInstant) -> Option<Self::TxToken<'_>> {
        Some(WgTxToken {
            tx_queue: &mut self.tx_queue,
            pool: &self.pool,
        })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = self.mtu;
        caps.checksum = ChecksumCapabilities::default();
        caps
    }
}

fn write_err(err_buf: *mut c_char, err_len: usize, msg: &str) {
    if err_buf.is_null() || err_len == 0 {
        return;
    }
    let bytes = msg.as_bytes();
    let n = bytes.len().min(err_len - 1);
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), err_buf as *mut u8, n);
        *err_buf.add(n) = 0;
    }
}

fn invoke_dial_fd_err(ctx: SendPtr, cb: DialFdCallback, msg: &str) {
    let c = CString::new(msg).unwrap_or_else(|_| CString::new("dial error").unwrap());
    cb(ctx.0, -1, c.as_ptr());
}

fn invoke_udp_err(target: UdpReplyTarget, msg: &str) {
    match target {
        UdpReplyTarget::Sync(reply) => {
            let mut g = reply.state.lock().unwrap();
            *g = Some(Err(msg.to_string()));
            reply.cv.notify_all();
        }
        UdpReplyTarget::Async { ctx, cb } => {
            let c = CString::new(msg).unwrap_or_else(|_| CString::new("udp error").unwrap());
            cb(ctx.0, std::ptr::null(), -1, c.as_ptr());
        }
    }
}

fn invoke_udp_ok(target: UdpReplyTarget, data: &[u8]) {
    match target {
        UdpReplyTarget::Sync(reply) => {
            let mut g = reply.state.lock().unwrap();
            *g = Some(Ok(data.to_vec()));
            reply.cv.notify_all();
        }
        UdpReplyTarget::Async { ctx, cb } => {
            cb(ctx.0, data.as_ptr(), data.len() as isize, std::ptr::null());
        }
    }
}

fn send_wg(sock: &UdpSocket, wg: WgKind) {
    let pkt: Packet = wg.into();
    let _ = sock.send(&pkt);
}

fn set_sock_buf_sizes(fd: c_int, sz: c_int) {
    unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            &sz as *const _ as *const libc::c_void,
            std::mem::size_of::<c_int>() as libc::socklen_t,
        );
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            &sz as *const _ as *const libc::c_void,
            std::mem::size_of::<c_int>() as libc::socklen_t,
        );
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gotatun_x25519_public_key(
    private_key: *const [u8; 32],
    public_key_out: *mut [u8; 32],
) {
    if private_key.is_null() || public_key_out.is_null() {
        return;
    }
    let sk = StaticSecret::from(unsafe { *private_key });
    let pk = PublicKey::from(&sk);
    unsafe {
        *public_key_out = *pk.as_bytes();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gotatun_tunnel_new(
    cfg: *const GotaTunConfig,
    err_buf: *mut c_char,
    err_len: usize,
) -> *mut GotaTunTunnel {
    if cfg.is_null() {
        write_err(err_buf, err_len, "nil config");
        return std::ptr::null_mut();
    }
    let cfg = unsafe { &*cfg };
    if cfg.endpoint_host.is_null() {
        write_err(err_buf, err_len, "missing endpoint_host");
        return std::ptr::null_mut();
    }
    let host = unsafe { CStr::from_ptr(cfg.endpoint_host) }
        .to_string_lossy()
        .into_owned();

    let local_v4: Option<Ipv4Addr> = if cfg.local_ipv4.is_null() {
        None
    } else {
        let s = unsafe { CStr::from_ptr(cfg.local_ipv4) }.to_string_lossy();
        if s.is_empty() {
            None
        } else {
            match s.parse() {
                Ok(ip) => Some(ip),
                Err(e) => {
                    write_err(err_buf, err_len, &format!("invalid local_ipv4: {e}"));
                    return std::ptr::null_mut();
                }
            }
        }
    };

    let local_v6: Option<Ipv6Addr> = if cfg.local_ipv6.is_null() {
        None
    } else {
        let s = unsafe { CStr::from_ptr(cfg.local_ipv6) }.to_string_lossy();
        if s.is_empty() {
            None
        } else {
            match s.parse() {
                Ok(ip) => Some(ip),
                Err(e) => {
                    write_err(err_buf, err_len, &format!("invalid local_ipv6: {e}"));
                    return std::ptr::null_mut();
                }
            }
        }
    };

    if local_v4.is_none() && local_v6.is_none() {
        write_err(err_buf, err_len, "at least one local_ipv4 or local_ipv6 is required");
        return std::ptr::null_mut();
    }

    let endpoint: SocketAddr = match (host.as_str(), cfg.endpoint_port)
        .to_socket_addrs()
        .ok()
        .and_then(|mut it| it.next())
    {
        Some(addr) => addr,
        None => {
            write_err(err_buf, err_len, "failed to resolve endpoint");
            return std::ptr::null_mut();
        }
    };

    let mtu = if cfg.mtu == 0 { 1420 } else { cfg.mtu };
    let keepalive = if cfg.keepalive_secs == 0 {
        None
    } else {
        Some(cfg.keepalive_secs)
    };
    let psk = if cfg.has_preshared_key != 0 {
        Some(PresharedKey::from(cfg.preshared_key))
    } else {
        None
    };
    let buf_bytes = if cfg.tcp_buf_kb == 0 {
        256 * 1024
    } else {
        (cfg.tcp_buf_kb.max(16) as usize) * 1024
    };

    let static_private = StaticSecret::from(cfg.private_key);
    let static_public = PublicKey::from(&static_private);
    let peer_public = PublicKey::from(cfg.peer_public_key);
    let rate_limiter = Arc::new(RateLimiter::new(&static_public, 100));
    let mut tunn = Tunn::new(
        static_private,
        peer_public,
        psk,
        keepalive,
        IndexTable::from_os_rng(),
        rate_limiter,
    );

    let bind_addr: SocketAddr = match endpoint {
        SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
    };
    let mut udp_sock = match UdpSocket::bind(bind_addr) {
        Ok(s) => s,
        Err(e) => {
            write_err(err_buf, err_len, &format!("udp bind: {e}"));
            return std::ptr::null_mut();
        }
    };
    set_sock_buf_sizes(udp_sock.as_raw_fd(), 4 * 1024 * 1024);
    if let Err(e) = udp_sock.connect(endpoint) {
        write_err(err_buf, err_len, &format!("udp connect: {e}"));
        return std::ptr::null_mut();
    }

    if let Some(init) = tunn.format_handshake_initiation(false) {
        send_wg(&udp_sock, init.into());
    }

    let mut poll = match Poll::new() {
        Ok(p) => p,
        Err(e) => {
            write_err(err_buf, err_len, &format!("poll: {e}"));
            return std::ptr::null_mut();
        }
    };
    if let Err(e) = poll
        .registry()
        .register(&mut udp_sock, UDP_TOKEN, Interest::READABLE)
    {
        write_err(err_buf, err_len, &format!("poll register: {e}"));
        return std::ptr::null_mut();
    }
    let waker = match Waker::new(poll.registry(), WAKE_TOKEN) {
        Ok(w) => Arc::new(w),
        Err(e) => {
            write_err(err_buf, err_len, &format!("waker: {e}"));
            return std::ptr::null_mut();
        }
    };

    let cmds = Arc::new(Mutex::new(VecDeque::<Command>::new()));
    let cmds_t = cmds.clone();
    let stats = Arc::new(AtomicStats::new());
    let stats_t = stats.clone();

    let handle = thread::spawn(move || {
        let start = Instant::now();
        let now_smol = |start: Instant| -> SmolInstant {
            SmolInstant::from_micros(start.elapsed().as_micros() as i64)
        };

        let pool: PacketBufPool<2048> = PacketBufPool::new(512);
        let mut device = WgDevice {
            rx_queue: VecDeque::with_capacity(256),
            tx_queue: VecDeque::with_capacity(256),
            pool: pool.clone(),
            mtu: mtu as usize,
        };
        let mut iface =
            Interface::new(Config::new(HardwareAddress::Ip), &mut device, now_smol(start));
        iface.update_ip_addrs(|addrs| {
            if let Some(v4) = local_v4 {
                let _ = addrs.push(IpCidr::new(IpAddress::Ipv4(v4), 32));
            }
            if let Some(v6) = local_v6 {
                let _ = addrs.push(IpCidr::new(IpAddress::Ipv6(v6), 128));
            }
        });
        if local_v4.is_some() {
            let _ = iface
                .routes_mut()
                .add_default_ipv4_route(Ipv4Addr::new(0, 0, 0, 1));
        }
        if local_v6.is_some() {
            let _ = iface
                .routes_mut()
                .add_default_ipv6_route(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1));
        }

        let mut sockets = SocketSet::new(vec![]);
        let mut tcp_entries: Vec<(SocketHandle, Arc<StreamShared>, bool)> = Vec::new();
        let mut fd_entries: Vec<FdBridgeEntry> = Vec::new();
        let mut udp_entries: Vec<(SocketHandle, Option<UdpReplyTarget>, Instant)> = Vec::new();
        let mut next_fd_token = FIRST_FD_TOKEN;
        let mut events = Events::with_capacity(128);
        let mut scratch = vec![0u8; 32 * 1024];
        let mut last_wg_timer = Instant::now();
        let mut running = true;

        while running {
            // 1. Drain commands
            {
                let mut q = cmds_t.lock().unwrap();
                while let Some(cmd) = q.pop_front() {
                    match cmd {
                        Command::Shutdown => {
                            running = false;
                        }
                        Command::DialTcp { dst, stream } => {
                            let rx = tcp::SocketBuffer::new(vec![0u8; buf_bytes]);
                            let tx = tcp::SocketBuffer::new(vec![0u8; buf_bytes]);
                            let mut sock = tcp::Socket::new(rx, tx);
                            sock.set_congestion_control(tcp::CongestionControl::Cubic);
                            sock.set_nagle_enabled(false);
                            let local_port = alloc_ephemeral();
                            match sock.connect(iface.context(), dst, local_port) {
                                Ok(()) => {
                                    let h = sockets.add(sock);
                                    tcp_entries.push((h, stream, false));
                                }
                                Err(e) => {
                                    let mut st = stream.state.lock().unwrap();
                                    st.error = Some(format!("connect: {e:?}"));
                                    st.rx_eof = true;
                                    stream.cv.notify_all();
                                }
                            }
                        }
                        Command::DialTcpFd {
                            dst,
                            deadline,
                            ctx,
                            cb,
                        } => {
                            let pair = match StdUnixStream::pair() {
                                Ok(p) => p,
                                Err(e) => {
                                    invoke_dial_fd_err(ctx, cb, &format!("socketpair: {e}"));
                                    continue;
                                }
                            };
                            let (reactor_std, client_std) = pair;
                            if reactor_std.set_nonblocking(true).is_err()
                                || client_std.set_nonblocking(true).is_err()
                            {
                                invoke_dial_fd_err(ctx, cb, "set_nonblocking failed");
                                continue;
                            }
                            set_sock_buf_sizes(reactor_std.as_raw_fd(), 256 * 1024);
                            set_sock_buf_sizes(client_std.as_raw_fd(), 256 * 1024);

                            let rx = tcp::SocketBuffer::new(vec![0u8; buf_bytes]);
                            let tx = tcp::SocketBuffer::new(vec![0u8; buf_bytes]);
                            let mut sock = tcp::Socket::new(rx, tx);
                            sock.set_congestion_control(tcp::CongestionControl::Cubic);
                            sock.set_nagle_enabled(false);
                            let local_port = alloc_ephemeral();
                            match sock.connect(iface.context(), dst, local_port) {
                                Ok(()) => {
                                    let h = sockets.add(sock);
                                    let token = Token(next_fd_token);
                                    next_fd_token = next_fd_token.wrapping_add(1).max(FIRST_FD_TOKEN);
                                    fd_entries.push(FdBridgeEntry {
                                        handle: h,
                                        token,
                                        reactor_stream: MioUnixStream::from_std(reactor_std),
                                        registered: false,
                                        client_fd: Some(client_std.into_raw_fd()),
                                        pending_cb: Some((ctx, cb)),
                                        deadline,
                                        rx_eof_sent: false,
                                        tx_eof_received: false,
                                        sent_fin: false,
                                    });
                                }
                                Err(e) => {
                                    invoke_dial_fd_err(ctx, cb, &format!("connect: {e:?}"));
                                }
                            }
                        }
                        Command::UdpExchange {
                            dst,
                            req,
                            deadline,
                            target,
                        } => {
                            let rx = udp::PacketBuffer::new(
                                vec![udp::PacketMetadata::EMPTY; 4],
                                vec![0u8; 4096],
                            );
                            let tx = udp::PacketBuffer::new(
                                vec![udp::PacketMetadata::EMPTY; 4],
                                vec![0u8; 4096],
                            );
                            let mut sock = udp::Socket::new(rx, tx);
                            let local_port = alloc_ephemeral();
                            if sock.bind(local_port).is_ok() && sock.send_slice(&req, dst).is_ok() {
                                let h = sockets.add(sock);
                                udp_entries.push((h, Some(target), deadline));
                            } else {
                                invoke_udp_err(target, "udp send failed");
                            }
                        }
                    }
                }
            }
            if !running {
                break;
            }

            // 2. Drain incoming UDP packets into gotatun
            for _ in 0..256 {
                let mut pkt = pool.get();
                match udp_sock.recv(pkt.buf_mut()) {
                    Ok(n) => {
                        pkt.truncate(n);
                        if let Ok(wg) = pkt.try_into_wg() {
                            match tunn.handle_incoming_packet(wg) {
                                TunnResult::WriteToNetwork(wg_out) => {
                                    send_wg(&udp_sock, wg_out);
                                    for qpkt in tunn.get_queued_packets(|| mtu) {
                                        send_wg(&udp_sock, qpkt);
                                    }
                                }
                                TunnResult::WriteToTunnel(ip_pkt) => {
                                    if !ip_pkt.is_empty() {
                                        device.rx_queue.push_back(ip_pkt);
                                    }
                                }
                                TunnResult::Done | TunnResult::Err(_) => {}
                            }
                        }
                    }
                    Err(ref e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }

            // 3. Drive smoltcp + streams until quiescent (bounded)
            for _ in 0..32 {
                let ts = now_smol(start);
                let poll_res = iface.poll(ts, &mut device, &mut sockets);
                let mut app_moved = false;

                // 3a. Direct blocking TCP streams
                let mut remove_tcp: Vec<usize> = Vec::new();
                for (idx, (h, shared, sent_fin)) in tcp_entries.iter_mut().enumerate() {
                    let sock = sockets.get_mut::<tcp::Socket>(*h);
                    let mut st = shared.state.lock().unwrap();
                    let mut notify = false;

                    if st.closed {
                        sock.abort();
                        remove_tcp.push(idx);
                        continue;
                    }

                    if !st.connected
                        && matches!(sock.state(), tcp::State::Established | tcp::State::CloseWait)
                    {
                        st.connected = true;
                        notify = true;
                    }

                    if sock.can_recv() {
                        if st.rx_buf.len() < st.rx_cap {
                            let space = st.rx_cap - st.rx_buf.len();
                            let _ = sock.recv(|data| {
                                let take = data.len().min(space);
                                st.rx_buf.extend(&data[..take]);
                                if take > 0 {
                                    app_moved = true;
                                    notify = true;
                                }
                                (take, ())
                            });
                            st.rx_stalled = st.rx_buf.len() >= st.rx_cap;
                        } else {
                            st.rx_stalled = true;
                        }
                    }

                    if sock.can_send() && !st.tx_buf.is_empty() {
                        while sock.can_send() && !st.tx_buf.is_empty() {
                            let (s1, _) = st.tx_buf.as_slices();
                            if s1.is_empty() {
                                st.tx_buf.make_contiguous();
                                continue;
                            }
                            match sock.send_slice(s1) {
                                Ok(0) => break,
                                Ok(n) => {
                                    st.tx_buf.drain(..n);
                                    app_moved = true;
                                    notify = true;
                                }
                                Err(_) => break,
                            }
                        }
                    }

                    if st.tx_eof && st.tx_buf.is_empty() && !*sent_fin {
                        sock.close();
                        *sent_fin = true;
                        app_moved = true;
                    }

                    if !st.rx_eof
                        && !sock.can_recv()
                        && matches!(
                            sock.state(),
                            tcp::State::CloseWait
                                | tcp::State::LastAck
                                | tcp::State::TimeWait
                                | tcp::State::Closing
                                | tcp::State::Closed
                        )
                    {
                        st.rx_eof = true;
                        notify = true;
                    }

                    if sock.state() == tcp::State::Closed && !st.connected && st.error.is_none() {
                        st.error = Some("connection refused or reset".into());
                        st.rx_eof = true;
                        notify = true;
                    }

                    if notify {
                        shared.cv.notify_all();
                    }
                }
                for idx in remove_tcp.into_iter().rev() {
                    let (h, _, _) = tcp_entries.swap_remove(idx);
                    sockets.remove(h);
                }

                // 3b. Non-blocking socketpair TCP bridges (for SwiftNIO)
                let now_inst = Instant::now();
                let mut remove_fd: Vec<usize> = Vec::new();
                for (idx, entry) in fd_entries.iter_mut().enumerate() {
                    let sock = sockets.get_mut::<tcp::Socket>(entry.handle);

                    if entry.pending_cb.is_some() {
                        if matches!(sock.state(), tcp::State::Established | tcp::State::CloseWait) {
                            if poll
                                .registry()
                                .register(
                                    &mut entry.reactor_stream,
                                    entry.token,
                                    Interest::READABLE | Interest::WRITABLE,
                                )
                                .is_ok()
                            {
                                entry.registered = true;
                                let (ctx, cb) = entry.pending_cb.take().unwrap();
                                let cfd = entry.client_fd.take().unwrap();
                                cb(ctx.0, cfd, std::ptr::null());
                                app_moved = true;
                            } else {
                                let (ctx, cb) = entry.pending_cb.take().unwrap();
                                if let Some(cfd) = entry.client_fd.take() {
                                    unsafe {
                                        libc::close(cfd);
                                    }
                                }
                                invoke_dial_fd_err(ctx, cb, "poll register failed");
                                sock.abort();
                                remove_fd.push(idx);
                                continue;
                            }
                        } else if sock.state() == tcp::State::Closed {
                            let (ctx, cb) = entry.pending_cb.take().unwrap();
                            if let Some(cfd) = entry.client_fd.take() {
                                unsafe {
                                    libc::close(cfd);
                                }
                            }
                            invoke_dial_fd_err(ctx, cb, "connection refused or reset");
                            remove_fd.push(idx);
                            continue;
                        } else if let Some(dl) = entry.deadline {
                            if now_inst >= dl {
                                let (ctx, cb) = entry.pending_cb.take().unwrap();
                                if let Some(cfd) = entry.client_fd.take() {
                                    unsafe {
                                        libc::close(cfd);
                                    }
                                }
                                invoke_dial_fd_err(ctx, cb, "dial timeout");
                                sock.abort();
                                remove_fd.push(idx);
                                continue;
                            }
                        }
                        continue;
                    }

                    let mut abort_entry = false;

                    // RX: smoltcp -> reactor_stream
                    if sock.can_recv() && !entry.rx_eof_sent {
                        let mut broke = false;
                        let _ = sock.recv(|data| match entry.reactor_stream.write(data) {
                            Ok(0) => (0, ()),
                            Ok(n) => {
                                app_moved = true;
                                (n, ())
                            }
                            Err(ref e) if e.kind() == ErrorKind::WouldBlock => (0, ()),
                            Err(_) => {
                                broke = true;
                                (0, ())
                            }
                        });
                        if broke {
                            abort_entry = true;
                        }
                    }

                    // TX: reactor_stream -> smoltcp
                    if !abort_entry && !entry.tx_eof_received && sock.can_send() {
                        loop {
                            let avail = sock
                                .send_capacity()
                                .saturating_sub(sock.send_queue())
                                .min(scratch.len());
                            if avail == 0 {
                                break;
                            }
                            match entry.reactor_stream.read(&mut scratch[..avail]) {
                                Ok(0) => {
                                    entry.tx_eof_received = true;
                                    if !entry.sent_fin {
                                        sock.close();
                                        entry.sent_fin = true;
                                        app_moved = true;
                                    }
                                    break;
                                }
                                Ok(n) => {
                                    if sock.send_slice(&scratch[..n]).is_err() {
                                        abort_entry = true;
                                        break;
                                    }
                                    app_moved = true;
                                }
                                Err(ref e) if e.kind() == ErrorKind::WouldBlock => break,
                                Err(_) => {
                                    abort_entry = true;
                                    break;
                                }
                            }
                        }
                    }

                    // Propagate remote TCP FIN to SwiftNIO via SHUT_WR
                    if !abort_entry
                        && !entry.rx_eof_sent
                        && !sock.can_recv()
                        && matches!(
                            sock.state(),
                            tcp::State::CloseWait
                                | tcp::State::LastAck
                                | tcp::State::TimeWait
                                | tcp::State::Closing
                                | tcp::State::Closed
                        )
                    {
                        let _ = entry.reactor_stream.shutdown(Shutdown::Write);
                        entry.rx_eof_sent = true;
                    }

                    if abort_entry
                        || (entry.rx_eof_sent
                            && entry.tx_eof_received
                            && matches!(sock.state(), tcp::State::Closed | tcp::State::TimeWait))
                    {
                        if entry.registered {
                            let _ = poll.registry().deregister(&mut entry.reactor_stream);
                            entry.registered = false;
                        }
                        if abort_entry {
                            sock.abort();
                        }
                        remove_fd.push(idx);
                    }
                }
                for idx in remove_fd.into_iter().rev() {
                    let entry = fd_entries.swap_remove(idx);
                    sockets.remove(entry.handle);
                }

                // 3c. Service UDP sockets (in-tunnel DNS)
                let mut remove_udp: Vec<usize> = Vec::new();
                for (idx, (h, target_opt, deadline)) in udp_entries.iter_mut().enumerate() {
                    let sock = sockets.get_mut::<udp::Socket>(*h);
                    if sock.can_recv() {
                        if let Ok((data, _meta)) = sock.recv() {
                            if let Some(target) = target_opt.take() {
                                invoke_udp_ok(target, data);
                            }
                            remove_udp.push(idx);
                        }
                    } else if now_inst >= *deadline {
                        if let Some(target) = target_opt.take() {
                            invoke_udp_err(target, "udp timeout");
                        }
                        remove_udp.push(idx);
                    }
                }
                for idx in remove_udp.into_iter().rev() {
                    let (h, _, _) = udp_entries.swap_remove(idx);
                    sockets.remove(h);
                }

                // Flush TX packets through gotatun -> UDP
                while let Some(ip_pkt) = device.tx_queue.pop_front() {
                    if let Some(wg_out) = tunn.handle_outgoing_packet(ip_pkt, || mtu) {
                        send_wg(&udp_sock, wg_out);
                    }
                }

                if poll_res == PollResult::None && !app_moved && device.rx_queue.is_empty() {
                    break;
                }
            }

            // 4. Periodic WireGuard timers & stats snapshot
            let (hs_age, tx_b, rx_b, _loss, rtt) = tunn.stats();
            stats_t.tx_bytes.store(tx_b as u64, Ordering::Relaxed);
            stats_t.rx_bytes.store(rx_b as u64, Ordering::Relaxed);
            stats_t.last_handshake_age_ms.store(
                hs_age.map(|d| d.as_millis() as i64).unwrap_or(-1),
                Ordering::Relaxed,
            );
            stats_t.active_streams.store(
                (tcp_entries.len() + fd_entries.len()) as u32,
                Ordering::Relaxed,
            );
            stats_t
                .last_rtt_ms
                .store(rtt.map(|v| v as i32).unwrap_or(-1), Ordering::Relaxed);

            if last_wg_timer.elapsed() >= Duration::from_millis(250) {
                last_wg_timer = Instant::now();
                if let Ok(Some(wg_out)) = tunn.update_timers() {
                    send_wg(&udp_sock, wg_out);
                }
            }

            // 5. Compute next wait duration
            let ts = now_smol(start);
            let mut wait = iface
                .poll_delay(ts, &sockets)
                .map(|d| Duration::from_micros(d.total_micros()))
                .unwrap_or(Duration::from_millis(250))
                .min(Duration::from_millis(250));

            let now_inst = Instant::now();
            for entry in &fd_entries {
                if entry.pending_cb.is_some() {
                    if let Some(dl) = entry.deadline {
                        wait = wait.min(dl.saturating_duration_since(now_inst));
                    }
                }
            }
            for (_, _, dl) in &udp_entries {
                wait = wait.min(dl.saturating_duration_since(now_inst));
            }

            let _ = poll.poll(&mut events, Some(wait));
        }

        // Shutdown cleanup: wake all pending callers and close any unhanded FDs
        for (_, shared, _) in tcp_entries {
            let mut st = shared.state.lock().unwrap();
            st.rx_eof = true;
            if st.error.is_none() {
                st.error = Some("tunnel closed".into());
            }
            shared.cv.notify_all();
        }
        for mut entry in fd_entries {
            if entry.registered {
                let _ = poll.registry().deregister(&mut entry.reactor_stream);
            }
            if let Some(cfd) = entry.client_fd.take() {
                unsafe {
                    libc::close(cfd);
                }
            }
            if let Some((ctx, cb)) = entry.pending_cb.take() {
                invoke_dial_fd_err(ctx, cb, "tunnel closed");
            }
        }
        for (_, mut target_opt, _) in udp_entries {
            if let Some(target) = target_opt.take() {
                invoke_udp_err(target, "tunnel closed");
            }
        }
        stats_t.active_streams.store(0, Ordering::Relaxed);
    });

    Box::into_raw(Box::new(GotaTunTunnel {
        cmds,
        waker,
        stats,
        buf_bytes,
        thread: Some(handle),
    }))
}

#[unsafe(no_mangle)]
pub extern "C" fn gotatun_tunnel_free(tun: *mut GotaTunTunnel) {
    if tun.is_null() {
        return;
    }
    let mut t = unsafe { Box::from_raw(tun) };
    {
        let mut q = t.cmds.lock().unwrap();
        q.push_back(Command::Shutdown);
    }
    let _ = t.waker.wake();
    if let Some(h) = t.thread.take() {
        let _ = h.join();
    }
    drop(t);
    release_freed_memory();
}

#[unsafe(no_mangle)]
pub extern "C" fn gotatun_tunnel_stats(
    tun: *const GotaTunTunnel,
    out: *mut GotaTunStats,
) -> i32 {
    if tun.is_null() || out.is_null() {
        return -1;
    }
    let t = unsafe { &*tun };
    let dst = unsafe { &mut *out };
    dst.tx_bytes = t.stats.tx_bytes.load(Ordering::Relaxed);
    dst.rx_bytes = t.stats.rx_bytes.load(Ordering::Relaxed);
    dst.last_handshake_age_ms = t.stats.last_handshake_age_ms.load(Ordering::Relaxed);
    dst.active_streams = t.stats.active_streams.load(Ordering::Relaxed);
    dst.last_rtt_ms = t.stats.last_rtt_ms.load(Ordering::Relaxed);
    0
}

fn parse_ip_arg(ip: *const c_char) -> Result<IpAddress, String> {
    if ip.is_null() {
        return Err("nil ip".into());
    }
    let ip_str = unsafe { CStr::from_ptr(ip) }.to_string_lossy();
    match ip_str.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => Ok(IpAddress::Ipv4(v4)),
        Ok(IpAddr::V6(v6)) => Ok(IpAddress::Ipv6(v6)),
        Err(e) => Err(format!("invalid ip: {e}")),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gotatun_tunnel_dial_tcp(
    tun: *mut GotaTunTunnel,
    ip: *const c_char,
    port: u16,
    timeout_ms: u32,
    err_buf: *mut c_char,
    err_len: usize,
) -> *mut GotaTunStream {
    if tun.is_null() {
        write_err(err_buf, err_len, "nil tunnel");
        return std::ptr::null_mut();
    }
    let addr = match parse_ip_arg(ip) {
        Ok(a) => a,
        Err(e) => {
            write_err(err_buf, err_len, &e);
            return std::ptr::null_mut();
        }
    };
    let t = unsafe { &*tun };
    let cap = t.buf_bytes.max(128 * 1024);
    let shared = Arc::new(StreamShared {
        state: Mutex::new(StreamState {
            rx_buf: VecDeque::new(),
            tx_buf: VecDeque::new(),
            rx_cap: cap,
            tx_cap: cap,
            rx_stalled: false,
            connected: false,
            tx_eof: false,
            rx_eof: false,
            closed: false,
            error: None,
        }),
        cv: Condvar::new(),
        waker: t.waker.clone(),
    });

    {
        let mut q = t.cmds.lock().unwrap();
        q.push_back(Command::DialTcp {
            dst: IpEndpoint::new(addr, port),
            stream: shared.clone(),
        });
    }
    let _ = t.waker.wake();

    let deadline = if timeout_ms > 0 {
        Some(Instant::now() + Duration::from_millis(timeout_ms as u64))
    } else {
        None
    };

    let mut st = shared.state.lock().unwrap();
    while !st.connected && st.error.is_none() {
        if let Some(dl) = deadline {
            let now = Instant::now();
            if now >= dl {
                st.closed = true;
                drop(st);
                let _ = shared.waker.wake();
                write_err(err_buf, err_len, "dial timeout");
                return std::ptr::null_mut();
            }
            let (guard, _) = shared.cv.wait_timeout(st, dl - now).unwrap();
            st = guard;
        } else {
            st = shared.cv.wait(st).unwrap();
        }
    }
    if let Some(ref e) = st.error {
        let msg = e.clone();
        st.closed = true;
        drop(st);
        let _ = shared.waker.wake();
        write_err(err_buf, err_len, &msg);
        return std::ptr::null_mut();
    }
    drop(st);
    Box::into_raw(Box::new(GotaTunStream { shared }))
}

#[unsafe(no_mangle)]
pub extern "C" fn gotatun_tunnel_dial_tcp_fd_async(
    tun: *mut GotaTunTunnel,
    ip: *const c_char,
    port: u16,
    timeout_ms: u32,
    ctx: *mut c_void,
    cb: DialFdCallback,
) {
    let ctx = SendPtr(ctx);
    if tun.is_null() {
        invoke_dial_fd_err(ctx, cb, "nil tunnel");
        return;
    }
    let addr = match parse_ip_arg(ip) {
        Ok(a) => a,
        Err(e) => {
            invoke_dial_fd_err(ctx, cb, &e);
            return;
        }
    };
    let t = unsafe { &*tun };
    let deadline = if timeout_ms > 0 {
        Some(Instant::now() + Duration::from_millis(timeout_ms as u64))
    } else {
        None
    };
    {
        let mut q = t.cmds.lock().unwrap();
        q.push_back(Command::DialTcpFd {
            dst: IpEndpoint::new(addr, port),
            deadline,
            ctx,
            cb,
        });
    }
    let _ = t.waker.wake();
}

#[unsafe(no_mangle)]
pub extern "C" fn gotatun_stream_read(s: *mut GotaTunStream, buf: *mut u8, len: usize) -> isize {
    if s.is_null() || buf.is_null() || len == 0 {
        return 0;
    }
    let stream = unsafe { &*s };
    let out = unsafe { slice::from_raw_parts_mut(buf, len) };
    let mut st = stream.shared.state.lock().unwrap();
    loop {
        if !st.rx_buf.is_empty() {
            let mut copied = 0;
            while copied < len && !st.rx_buf.is_empty() {
                let (s1, _) = st.rx_buf.as_slices();
                let take = s1.len().min(len - copied);
                out[copied..copied + take].copy_from_slice(&s1[..take]);
                st.rx_buf.drain(..take);
                copied += take;
            }
            let need_wake = st.rx_stalled && st.rx_buf.len() < st.rx_cap / 2;
            if need_wake {
                st.rx_stalled = false;
            }
            drop(st);
            if need_wake {
                let _ = stream.shared.waker.wake();
            }
            return copied as isize;
        }
        if st.rx_eof {
            return 0;
        }
        if st.error.is_some() {
            return -1;
        }
        st = stream.shared.cv.wait(st).unwrap();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gotatun_stream_write(s: *mut GotaTunStream, buf: *const u8, len: usize) -> isize {
    if s.is_null() || buf.is_null() || len == 0 {
        return 0;
    }
    let stream = unsafe { &*s };
    let data = unsafe { slice::from_raw_parts(buf, len) };
    let mut written = 0;
    let mut st = stream.shared.state.lock().unwrap();
    while written < len {
        if st.closed || st.tx_eof || st.error.is_some() {
            return if written > 0 { written as isize } else { -1 };
        }
        if st.tx_buf.len() < st.tx_cap {
            let was_empty = st.tx_buf.is_empty();
            let space = st.tx_cap - st.tx_buf.len();
            let take = space.min(len - written);
            st.tx_buf.extend(&data[written..written + take]);
            written += take;
            if was_empty {
                let _ = stream.shared.waker.wake();
            }
            if written == len {
                break;
            }
        } else {
            st = stream.shared.cv.wait(st).unwrap();
        }
    }
    written as isize
}

#[unsafe(no_mangle)]
pub extern "C" fn gotatun_stream_close_write(s: *mut GotaTunStream) -> i32 {
    if s.is_null() {
        return -1;
    }
    let stream = unsafe { &*s };
    {
        let mut st = stream.shared.state.lock().unwrap();
        st.tx_eof = true;
    }
    let _ = stream.shared.waker.wake();
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn gotatun_stream_close(s: *mut GotaTunStream) {
    if s.is_null() {
        return;
    }
    let stream = unsafe { Box::from_raw(s) };
    {
        let mut st = stream.shared.state.lock().unwrap();
        st.closed = true;
    }
    let _ = stream.shared.waker.wake();
}

#[unsafe(no_mangle)]
pub extern "C" fn gotatun_tunnel_udp_exchange_async(
    tun: *mut GotaTunTunnel,
    ip: *const c_char,
    port: u16,
    req: *const u8,
    req_len: usize,
    timeout_ms: u32,
    ctx: *mut c_void,
    cb: UdpCallback,
) {
    let target = UdpReplyTarget::Async {
        ctx: SendPtr(ctx),
        cb,
    };
    if tun.is_null() || req.is_null() {
        invoke_udp_err(target, "nil argument");
        return;
    }
    let addr = match parse_ip_arg(ip) {
        Ok(a) => a,
        Err(e) => {
            invoke_udp_err(target, &e);
            return;
        }
    };
    let t = unsafe { &*tun };
    let req_vec = unsafe { slice::from_raw_parts(req, req_len) }.to_vec();
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(100) as u64);
    {
        let mut q = t.cmds.lock().unwrap();
        q.push_back(Command::UdpExchange {
            dst: IpEndpoint::new(addr, port),
            req: req_vec,
            deadline,
            target,
        });
    }
    let _ = t.waker.wake();
}

#[unsafe(no_mangle)]
pub extern "C" fn gotatun_tunnel_udp_exchange(
    tun: *mut GotaTunTunnel,
    ip: *const c_char,
    port: u16,
    req: *const u8,
    req_len: usize,
    resp: *mut u8,
    resp_cap: usize,
    timeout_ms: u32,
) -> isize {
    if tun.is_null() || req.is_null() || resp.is_null() {
        return -1;
    }
    let addr = match parse_ip_arg(ip) {
        Ok(a) => a,
        Err(_) => return -1,
    };
    let t = unsafe { &*tun };
    let req_vec = unsafe { slice::from_raw_parts(req, req_len) }.to_vec();
    let reply = Arc::new(UdpShared {
        state: Mutex::new(None),
        cv: Condvar::new(),
    });
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(100) as u64);
    {
        let mut q = t.cmds.lock().unwrap();
        q.push_back(Command::UdpExchange {
            dst: IpEndpoint::new(addr, port),
            req: req_vec,
            deadline,
            target: UdpReplyTarget::Sync(reply.clone()),
        });
    }
    let _ = t.waker.wake();

    let mut g = reply.state.lock().unwrap();
    while g.is_none() {
        let now = Instant::now();
        if now >= deadline {
            return -1;
        }
        let (ng, _) = reply.cv.wait_timeout(g, deadline - now).unwrap();
        g = ng;
    }
    match g.take().unwrap() {
        Ok(bytes) => {
            let n = bytes.len().min(resp_cap);
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), resp, n);
            }
            n as isize
        }
        Err(_) => -1,
    }
}
