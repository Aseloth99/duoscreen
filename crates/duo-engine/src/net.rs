//! Sockets and addresses: UDP/TCP setup with sensible buffers, this PC's LAN addresses (for directed broadcasts and
//! for the UI), and a loss injector for tests.
use duo_core::tf;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream, UdpSocket};
use std::time::Duration;

use anyhow::{Context, Result};
use socket2::{Domain, Protocol, SockRef, Socket, Type};
#[cfg(windows)]
use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
};
#[cfg(windows)]
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
#[cfg(windows)]
use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

/// A LAN address of this PC with its subnet's broadcast address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalAddr {
    pub ip: Ipv4Addr,
    pub broadcast: Ipv4Addr,
    /// The network card's hardware address (Ethernet and Wi-Fi cards; for "Uyandır").
    pub mac: Option<[u8; 6]>,
}

/// A network adapter that is up, with its IPv4 addresses (read only, IP Helper).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Adapter {
    /// "{GUID}", the same id the Network List Manager reports for the adapter.
    pub guid: String,
    /// 6 = Ethernet (virtual switches too), 71 = Wi-Fi, others = tunnels, PPP...
    pub if_type: u32,
    /// A real network card (not a Hyper-V / WSL switch, VPN or other software adapter).
    pub hardware: bool,
    /// It has a default gateway (the way to the router).
    pub gateway: bool,
    pub mac: Option<[u8; 6]>,
    /// (address, prefix length); no loopback, no 169.254.x.x.
    pub addrs: Vec<(Ipv4Addr, u8)>,
    /// The interface index (what `GetBestInterface` answers).
    pub if_index: u32,
    /// "Intel(R) Ethernet Controller I225-V", "Thunderbolt(TM) Networking", ...
    pub description: String,
    /// The link speed each way (bit/s; 0 = not known).
    pub tx_bps: u64,
    pub rx_bps: u64,
}

impl Adapter {
    /// `ip` is one of this adapter's addresses or on one of its subnets.
    pub fn reaches(&self, ip: Ipv4Addr) -> bool {
        self.addrs.iter().any(|&(a, p)| {
            let mask = if p == 0 { 0 } else { u32::MAX << (32 - p.min(32) as u32) };
            a == ip || (u32::from(a) & mask) == (u32::from(ip) & mask)
        })
    }
}

/// The adapters that are up and carry an IPv4 address (Linux / Android: `getifaddrs`). Wi-Fi ("wlan*") and wired
/// ("eth*") interfaces count as real cards with a way to the router; cellular, tunnels and the rest do not. No
/// hardware addresses (Android hides them from apps).
#[cfg(not(windows))]
pub fn adapters() -> Vec<Adapter> {
    let mut out: Vec<Adapter> = vec![];
    unsafe {
        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut ifap) != 0 {
            return out;
        }
        let mut p = ifap;
        while let Some(ifa) = p.as_ref() {
            p = ifa.ifa_next;
            let flags = ifa.ifa_flags as i64;
            if flags & libc::IFF_UP as i64 == 0 || flags & libc::IFF_LOOPBACK as i64 != 0 || ifa.ifa_addr.is_null() {
                continue;
            }
            if (*ifa.ifa_addr).sa_family as i32 != libc::AF_INET {
                continue;
            }
            let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
            let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
            if ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() {
                continue;
            }
            let plen = if ifa.ifa_netmask.is_null() {
                24
            } else {
                u32::from_be((*(ifa.ifa_netmask as *const libc::sockaddr_in)).sin_addr.s_addr).count_ones() as u8
            };
            let name = if ifa.ifa_name.is_null() { String::new() } else { std::ffi::CStr::from_ptr(ifa.ifa_name).to_string_lossy().into_owned() };
            match out.iter_mut().find(|a| a.guid == name) {
                Some(a) => a.addrs.push((ip, plen)),
                None => {
                    let if_type = if_type_of_name(&name);
                    out.push(Adapter {
                        guid: name.clone(),
                        if_type,
                        hardware: if_type != 0,
                        gateway: if_type != 0,
                        mac: None,
                        addrs: vec![(ip, plen)],
                        if_index: libc::if_nametoindex(ifa.ifa_name),
                        description: name,
                        tx_bps: 0,
                        rx_bps: 0,
                    });
                }
            }
        }
        libc::freeifaddrs(ifap);
    }
    out
}

/// Linux / Android interface name -> the Windows interface type the rest of this file speaks: 71 Wi-Fi, 6 wired, 0
/// anything else (cellular "rmnet*", tunnels, the emulator's virtual radio...).
pub fn if_type_of_name(name: &str) -> u32 {
    if name.starts_with("wlan") || name.starts_with("wl") || name.starts_with("swlan") || name.starts_with("ap") {
        71
    } else if name.starts_with("eth") || name.starts_with("en") || name.starts_with("usb") || name.starts_with("rndis") {
        6
    } else {
        0
    }
}

/// The adapters that are up and carry an IPv4 address.
#[cfg(windows)]
pub fn adapters() -> Vec<Adapter> {
    use windows::Win32::NetworkManagement::IpHelper::{GetIfEntry2, GAA_FLAG_INCLUDE_GATEWAYS, MIB_IF_ROW2};
    let mut out = vec![];
    unsafe {
        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER | GAA_FLAG_INCLUDE_GATEWAYS;
        let mut size = 16 * 1024u32;
        let mut buf: Vec<u64> = vec![0; size as usize / 8];
        for _ in 0..3 {
            let rc = GetAdaptersAddresses(AF_INET.0 as u32, flags, None, Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH), &mut size);
            if rc == 111 {
                // ERROR_BUFFER_OVERFLOW: grow and retry
                buf = vec![0; size as usize / 8 + 1];
                continue;
            }
            if rc != 0 {
                return out;
            }
            let mut a = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
            while let Some(ad) = a.as_ref() {
                if ad.OperStatus == IfOperStatusUp && ad.IfType != 24 {
                    let mut addrs = vec![];
                    let mut u = ad.FirstUnicastAddress;
                    while let Some(ua) = u.as_ref() {
                        let sa = ua.Address.lpSockaddr;
                        if !sa.is_null() && (*sa).sa_family == AF_INET {
                            let sin = &*(sa as *const SOCKADDR_IN);
                            let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.S_un.S_addr));
                            if !ip.is_loopback() && !ip.is_link_local() {
                                addrs.push((ip, ua.OnLinkPrefixLength.min(32)));
                            }
                        }
                        u = ua.Next;
                    }
                    if !addrs.is_empty() {
                        // MIB_IF_ROW2's first flag bit: HardwareInterface (a physical card)
                        let mut row = MIB_IF_ROW2 { InterfaceLuid: ad.Luid, ..Default::default() };
                        let hardware = GetIfEntry2(&mut row).is_ok() && row.InterfaceAndOperStatusFlags._bitfield & 1 != 0;
                        let mac = (matches!(ad.IfType, 6 | 71) && ad.PhysicalAddressLength == 6)
                            .then(|| {
                                let mut m = [0u8; 6];
                                m.copy_from_slice(&ad.PhysicalAddress[..6]);
                                m
                            })
                            .filter(|m| crate::wol::parse_mac(&crate::wol::format_mac(m)).is_some());
                        out.push(Adapter {
                            guid: ad.AdapterName.to_string().unwrap_or_default(),
                            if_type: ad.IfType,
                            hardware,
                            gateway: !ad.FirstGatewayAddress.is_null(),
                            mac,
                            addrs,
                            if_index: ad.Anonymous1.Anonymous.IfIndex,
                            description: if ad.Description.is_null() { String::new() } else { ad.Description.to_string().unwrap_or_default() },
                            tx_bps: ad.TransmitLinkSpeed,
                            rx_bps: ad.ReceiveLinkSpeed,
                        });
                    }
                }
                a = ad.Next;
            }
            break;
        }
    }
    out
}

/// The local address this PC would use to reach `peer` (the routing table's answer; nothing is sent).
pub fn local_ip_toward(peer: Ipv4Addr) -> Option<Ipv4Addr> {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    s.connect((peer, 9)).ok()?;
    match s.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

/// The adapters that matter for DuoScreen: the one that owns `session_ip` (this PC's address in a session) when
/// there is one; otherwise the real network cards with an address, else the adapters with a gateway, else all.
/// Hyper-V / WSL switches and VPN adapters ("Unidentified network") are left out when a real card is there.
pub fn lan_adapters(all: &[Adapter], session_ip: Option<Ipv4Addr>) -> Vec<&Adapter> {
    if let Some(ip) = session_ip {
        let own: Vec<&Adapter> = all.iter().filter(|a| a.addrs.iter().any(|&(x, _)| x == ip)).collect();
        if !own.is_empty() {
            return own;
        }
    }
    let hw: Vec<&Adapter> = all.iter().filter(|a| a.hardware).collect();
    if !hw.is_empty() {
        return hw;
    }
    let gw: Vec<&Adapter> = all.iter().filter(|a| a.gateway).collect();
    if !gw.is_empty() {
        return gw;
    }
    all.iter().collect()
}

/// The network card addresses to wake this PC by, best first: the card that owns `session_ip`, then the real
/// cards (wired before Wi-Fi), then the rest (virtual switches cannot wake anything); "AA:BB:CC:DD:EE:FF".
pub fn wake_macs(all: &[Adapter], session_ip: Option<Ipv4Addr>) -> Vec<String> {
    let rank = |a: &Adapter| -> u8 {
        let own = session_ip.is_some_and(|ip| a.addrs.iter().any(|&(x, _)| x == ip));
        match (own, a.hardware, a.if_type) {
            (true, _, _) => 0,
            (false, true, 6) => 1,
            (false, true, _) => 2,
            _ => 3,
        }
    };
    let mut v: Vec<(u8, String)> = all.iter().filter_map(|a| a.mac.as_ref().map(|m| (rank(a), crate::wol::format_mac(m)))).collect();
    v.sort_by_key(|x| x.0); // stable: the system's order inside a rank
    let mut out: Vec<String> = vec![];
    for (_, m) in v {
        if !out.contains(&m) {
            out.push(m);
        }
    }
    out.truncate(crate::wol::MAX_MACS);
    out
}

/// This PC's network cards that could be woken, best first (see [`wake_macs`]); `session_ip` = this PC's address
/// in the session that tells them.
pub fn local_macs(session_ip: Option<Ipv4Addr>) -> Vec<String> {
    wake_macs(&adapters(), session_ip)
}

/// IPv4 addresses of the network adapters that are up (no loopback, no 169.254.x.x).
pub fn local_addrs() -> Vec<LocalAddr> {
    let mut out = vec![];
    for a in adapters() {
        for &(ip, plen) in &a.addrs {
            let mask = if plen == 0 { 0 } else { u32::MAX << (32 - plen as u32) };
            out.push(LocalAddr { ip, broadcast: Ipv4Addr::from(u32::from(ip) | !mask), mac: a.mac });
        }
    }
    out
}

/// How this PC is connected through the network card that owns `local_ip`: "ethernet", "wifi24" (2.4 GHz),
/// "wifi5" (5 GHz or above), "wifi" (band unknown) or "" (unknown). Read only (IP Helper and the WLAN service).
pub fn link_kind(local_ip: Ipv4Addr) -> String {
    let found = adapters().into_iter().find(|a| a.addrs.iter().any(|&(x, _)| x == local_ip));
    match found {
        Some(a) if a.if_type == 6 => "ethernet".into(),
        Some(a) if a.if_type == 71 => match wifi_channel(&a.guid) {
            Some(ch) => band_of_channel(ch).into(),
            None => "wifi".into(),
        },
        _ => String::new(),
    }
}

/// "Kablolu bağlantı": the speed (Mbit/s) of the wired card of at least 1 Gbit/s the route to `peer` goes through;
/// 0 = Wi-Fi, slower, a virtual or VPN adapter, the loopback, or not known (`duo_core::cable::wired_mbps`). Read only:
/// the routing table's answer (`GetBestInterface`) and the card's details (`GetAdaptersAddresses`).
pub fn cable_mbps_toward(peer: Ipv4Addr) -> u32 {
    if peer.is_loopback() || peer.is_unspecified() {
        return 0;
    }
    #[cfg(not(windows))]
    {
        // phones and tablets are on Wi-Fi (a USB Ethernet adapter is rare and its speed is not known here)
        0
    }
    #[cfg(windows)]
    cable_mbps_toward_windows(peer)
}

#[cfg(windows)]
fn cable_mbps_toward_windows(peer: Ipv4Addr) -> u32 {
    let mut index = 0u32;
    let rc = unsafe { windows::Win32::NetworkManagement::IpHelper::GetBestInterface(u32::from(peer).to_be(), &mut index) };
    if rc != 0 {
        return 0;
    }
    cable_mbps_of(&adapters(), index)
}

/// The cable speed of the adapter with interface `index` (see [`cable_mbps_toward`]).
pub fn cable_mbps_of(all: &[Adapter], index: u32) -> u32 {
    all.iter()
        .find(|a| a.if_index == index)
        .map(|a| duo_core::cable::wired_mbps(a.if_type, a.hardware, &a.description, a.tx_bps, a.rx_bps))
        .unwrap_or(0)
}

/// Wi-Fi channel number -> band word. Channels 1-14 are 2.4 GHz; higher numbers are 5 GHz (6 GHz channels reuse
/// low numbers and cannot be told apart this way: they show as their number says).
pub fn band_of_channel(ch: u32) -> &'static str {
    match ch {
        1..=14 => "wifi24",
        15.. => "wifi5",
        0 => "wifi",
    }
}

/// The channel the Wi-Fi card `{guid}` is connected on (WLAN service, read only).
///
/// Only the channel number: on Windows 11 24H2 and later, the WLAN calls that can locate the PC (the current
/// connection with its BSSID and signal, the network and BSS lists, scans) need the user's location permission, and
/// the first one made without it makes Windows ask "allow location?". The channel number is not one of them. Reading
/// any of those would have to check first that desktop apps already have location access (HKCU ...\ConsentStore\
/// location and its NonPackaged key = "Allow") and skip it otherwise; a test (tests/link-options.test.mjs) keeps
/// them out of the code.
#[cfg(not(windows))]
fn wifi_channel(_adapter_name: &str) -> Option<u32> {
    None
}

#[cfg(windows)]
fn wifi_channel(adapter_name: &str) -> Option<u32> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::NetworkManagement::WiFi::{wlan_intf_opcode_channel_number, WlanCloseHandle, WlanFreeMemory, WlanOpenHandle, WlanQueryInterface};
    let guid = windows::core::GUID::try_from(adapter_name.trim_matches(|c| c == '{' || c == '}')).ok()?;
    unsafe {
        let (mut ver, mut h) = (0u32, HANDLE::default());
        if WlanOpenHandle(2, None, &mut ver, &mut h) != 0 {
            return None;
        }
        let (mut size, mut data) = (0u32, std::ptr::null_mut());
        let rc = WlanQueryInterface(h, &guid, wlan_intf_opcode_channel_number, None, &mut size, &mut data, None);
        let ch = (rc == 0 && !data.is_null() && size >= 4).then(|| *(data as *const u32));
        if !data.is_null() {
            WlanFreeMemory(data);
        }
        WlanCloseHandle(h, None);
        ch
    }
}

/// UDP socket for media: big buffers (a keyframe is hundreds of packets), optionally bound to a fixed port.
pub fn media_socket(bind: SocketAddr) -> Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    exclusive(&s);
    let _ = s.set_recv_buffer_size(8 << 20);
    let _ = s.set_send_buffer_size(4 << 20);
    s.bind(&bind.into()).with_context(|| tf!("{bind} adresine bağlanılamadı (port kullanımda olabilir)", "could not bind {bind} (the port may be in use)"))?;
    Ok(s.into())
}

/// UDP socket for "Kodla Bağlan" (STUN, hole punching, then the session's control or media path): any free port
/// on `ip`, big buffers like the media socket, and no "connection reset" errors: Windows reports an ICMP "port
/// unreachable" (the answer to a probe sent to a candidate nobody listens on) as an error on the next receive.
pub fn punch_socket(ip: std::net::IpAddr) -> Result<UdpSocket> {
    let s = media_socket(SocketAddr::new(ip, 0))?;
    no_connreset(&s);
    Ok(s)
}

/// SIO_UDP_CONNRESET off: ICMP "port unreachable" no longer fails the next `recv_from`. (Linux / Android report it
/// only on connected UDP sockets, and these are never connected.)
#[cfg(not(windows))]
pub fn no_connreset(_s: &UdpSocket) {}

#[cfg(windows)]
pub fn no_connreset(s: &UdpSocket) {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{WSAIoctl, SIO_UDP_CONNRESET, SOCKET};
    let off: u32 = 0;
    let mut ret = 0u32;
    unsafe {
        WSAIoctl(
            SOCKET(s.as_raw_socket() as usize),
            SIO_UDP_CONNRESET,
            Some(&off as *const u32 as *const core::ffi::c_void),
            4,
            None,
            0,
            &mut ret,
            None,
            None,
        );
    }
}

/// UDP socket for discovery (broadcast allowed).
pub fn discovery_socket(bind: SocketAddr) -> Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    exclusive(&s);
    s.set_broadcast(true)?;
    s.bind(&bind.into()).with_context(|| tf!("keşif portu {bind} açılamadı", "could not open the discovery port {bind}"))?;
    Ok(s.into())
}

/// Windows: another program cannot steal the port while we hold it (SO_EXCLUSIVEADDRUSE). Elsewhere a bound port is
/// exclusive anyway (no SO_REUSEADDR / SO_REUSEPORT is set).
#[cfg(not(windows))]
fn exclusive(_s: &Socket) {}

#[cfg(windows)]
fn exclusive(s: &Socket) {
    use std::os::windows::io::AsRawSocket;
    const SOL_SOCKET: i32 = 0xFFFF;
    const SO_EXCLUSIVEADDRUSE: i32 = !4;
    let one: i32 = 1;
    unsafe {
        windows::Win32::Networking::WinSock::setsockopt(
            windows::Win32::Networking::WinSock::SOCKET(s.as_raw_socket() as usize),
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            Some(std::slice::from_raw_parts(&one as *const i32 as *const u8, 4)),
        );
    }
}

/// TCP connect with a timeout and the options a control channel wants (no Nagle: small messages go at once).
pub fn connect(addr: SocketAddr, timeout: Duration) -> Result<TcpStream> {
    let s = TcpStream::connect_timeout(&addr, timeout).with_context(|| tf!("{addr} adresine bağlanılamadı", "could not connect to {addr}"))?;
    tune_tcp(&s);
    Ok(s)
}

/// How long the control connection keeps resending unanswered data before Windows gives it up (about 20 s by
/// default). Longer than `session::PAUSED_QUIET_US`, so a Wi-Fi stall while the picture is closed is decided by the
/// session's own silence limit, not by the connection breaking first. A shown picture ends after 6 s anyway.
const TCP_GIVE_UP_S: u32 = 60;

/// Linux / Android: the same limit as TCP_USER_TIMEOUT (ms).
#[cfg(not(windows))]
pub fn tune_tcp(s: &TcpStream) {
    use std::os::fd::AsRawFd;
    let _ = s.set_nodelay(true);
    let _ = SockRef::from(s).set_keepalive(true);
    let ms: libc::c_uint = TCP_GIVE_UP_S * 1000;
    unsafe {
        let _ = libc::setsockopt(
            s.as_raw_fd(),
            libc::IPPROTO_TCP,
            libc::TCP_USER_TIMEOUT,
            &ms as *const libc::c_uint as *const libc::c_void,
            std::mem::size_of::<libc::c_uint>() as libc::socklen_t,
        );
    }
}

#[cfg(windows)]
pub fn tune_tcp(s: &TcpStream) {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{setsockopt, IPPROTO_TCP, SOCKET, TCP_MAXRT};
    let _ = s.set_nodelay(true);
    let r = SockRef::from(s);
    let _ = r.set_keepalive(true);
    let secs = TCP_GIVE_UP_S;
    unsafe {
        let _ = setsockopt(SOCKET(s.as_raw_socket() as usize), IPPROTO_TCP.0, TCP_MAXRT, Some(&secs.to_ne_bytes()));
    }
}

/// "192.168.1.50" or "192.168.1.50:39501" -> address with `default_port`.
pub fn parse_addr(s: &str, default_port: u16) -> Option<SocketAddr> {
    let s = s.trim();
    if let Ok(a) = s.parse::<SocketAddr>() {
        return Some(a);
    }
    s.parse::<Ipv4Addr>().ok().map(|ip| SocketAddr::V4(SocketAddrV4::new(ip, default_port)))
}

/// What the user typed into "Adresle Eşleştir": an address (see [`parse_addr`]) or a computer name with an optional
/// port ("SALON-LAPTOP", "salon-laptop.local:39501"), looked up on the network (IPv4 only, like the rest of the app).
/// Blocks while the name is looked up; None when it is not found.
pub fn resolve_addr(s: &str, default_port: u16) -> Option<SocketAddr> {
    if let Some(a) = parse_addr(s, default_port) {
        return Some(a);
    }
    let s = s.trim();
    let (host, port) = match s.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().ok().filter(|p| *p > 0)?),
        None => (s, default_port),
    };
    if host.is_empty() || host.contains(char::is_whitespace) {
        return None;
    }
    use std::net::ToSocketAddrs;
    (host, port).to_socket_addrs().ok()?.find(|a| a.is_ipv4())
}

/// Packet loss for tests: independent (Bernoulli) loss plus bursts (Gilbert-Elliott: a "bad" state that drops
/// everything for `burst_len` packets on average).
#[derive(Debug, Clone)]
pub struct LossModel {
    pub loss: f64,
    pub burst_prob: f64,
    pub burst_len: f64,
    in_burst: bool,
    rng: u64,
    pub dropped: u64,
    pub seen: u64,
    /// While this is on, everything is dropped: a Wi-Fi stall, the link gone for a while (the test switches it).
    pub cut: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl LossModel {
    pub fn new(loss: f64, burst_prob: f64, burst_len: f64, seed: u64) -> Self {
        LossModel { loss, burst_prob, burst_len: burst_len.max(1.0), in_burst: false, rng: seed | 1, dropped: 0, seen: 0, cut: None }
    }

    /// No packets at all while `cut` is on (and none lost otherwise).
    pub fn stall(cut: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Self {
        LossModel { cut: Some(cut), ..LossModel::none() }
    }

    pub fn none() -> Self {
        LossModel::new(0.0, 0.0, 1.0, 1)
    }

    fn rand(&mut self) -> f64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng >> 11) as f64 / (1u64 << 53) as f64
    }

    /// True if this packet should be dropped.
    pub fn drop_next(&mut self) -> bool {
        self.seen += 1;
        if self.cut.as_ref().is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            self.dropped += 1;
            return true;
        }
        if self.in_burst {
            if self.rand() < 1.0 / self.burst_len {
                self.in_burst = false;
            }
            self.dropped += 1;
            return true;
        }
        if self.burst_prob > 0.0 && self.rand() < self.burst_prob {
            self.in_burst = true;
            self.dropped += 1;
            return true;
        }
        if self.loss > 0.0 && self.rand() < self.loss {
            self.dropped += 1;
            return true;
        }
        false
    }
}

/// Delay variation for tests (Wi-Fi-like jitter): every packet is held back a random 0..`max_us` before it is
/// handed on, so packets also arrive out of order. Kept in release order (a heap).
/// (release time, arrival order, datagram, sender).
type Held = (u64, u64, Vec<u8>, SocketAddr);

#[derive(Debug)]
pub struct DelayLine {
    pub max_us: u64,
    rng: u64,
    held: std::collections::BinaryHeap<std::cmp::Reverse<Held>>,
    seq: u64,
    pub delayed: u64,
}

impl DelayLine {
    pub fn new(max_us: u64, seed: u64) -> Self {
        DelayLine { max_us, rng: seed | 1, held: Default::default(), seq: 0, delayed: 0 }
    }

    fn rand(&mut self) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }

    /// Takes a packet that just arrived at `now`.
    pub fn push(&mut self, now: u64, data: &[u8], from: SocketAddr) {
        let d = if self.max_us > 0 { self.rand() % (self.max_us + 1) } else { 0 };
        self.seq += 1;
        self.delayed += 1;
        self.held.push(std::cmp::Reverse((now + d, self.seq, data.to_vec(), from)));
    }

    /// The next packet whose time has come.
    pub fn pop(&mut self, now: u64) -> Option<(Vec<u8>, SocketAddr)> {
        if self.held.peek().is_some_and(|std::cmp::Reverse(p)| p.0 <= now) {
            return self.held.pop().map(|std::cmp::Reverse((_, _, d, f))| (d, f));
        }
        None
    }
}

/// A network this PC is connected to and how Windows treats it. On a "Public" network Windows Firewall blocks
/// incoming connections by default, so the other computer cannot reach DuoScreen there (the most common reason
/// the receiver is "not found").
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkInfo {
    pub name: String,
    /// "public", "private" or "domain".
    pub category: &'static str,
}

/// `NLM_NETWORK_CATEGORY` as a word.
pub fn category_word(c: i32) -> &'static str {
    match c {
        0 => "public",
        2 => "domain",
        _ => "private",
    }
}

/// The networks this PC is connected to now (Network List Manager, read only). Empty if it cannot be asked.
/// With `adapters` (ids "{GUID}", see [`lan_adapters`]) only the networks reached through one of them are listed:
/// a Hyper-V / WSL switch or a VPN shows up as an "Unidentified network", which Windows calls public, and must not
/// be reported as the network DuoScreen runs on. (Elsewhere: none, there is no such firewall category to warn about.)
#[cfg(not(windows))]
pub fn connected_networks(_adapters: &[String]) -> Vec<NetworkInfo> {
    vec![]
}

#[cfg(windows)]
pub fn connected_networks(adapters: &[String]) -> Vec<NetworkInfo> {
    use windows::Win32::Networking::NetworkListManager::{INetwork, INetworkConnection, INetworkListManager, NetworkListManager, NLM_ENUM_NETWORK_CONNECTED};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
    let want: Vec<String> = adapters.iter().map(|g| guid_key(g)).collect();
    let mut out = vec![];
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(nlm) = CoCreateInstance::<_, INetworkListManager>(&NetworkListManager, None, CLSCTX_ALL) else { return out };
        let Ok(list) = nlm.GetNetworks(NLM_ENUM_NETWORK_CONNECTED) else { return out };
        for _ in 0..16 {
            let mut item: [Option<INetwork>; 1] = [None];
            let mut fetched = 0u32;
            if list.Next(&mut item, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let Some(n) = item[0].take() else { break };
            if !want.is_empty() {
                let mut ids = vec![];
                if let Ok(conns) = n.GetNetworkConnections() {
                    for _ in 0..16 {
                        let mut c: [Option<INetworkConnection>; 1] = [None];
                        let mut got = 0u32;
                        if conns.Next(&mut c, Some(&mut got)).is_err() || got == 0 {
                            break;
                        }
                        if let Some(id) = c[0].take().and_then(|c| c.GetAdapterId().ok()) {
                            ids.push(guid_key(&format!("{id:?}")));
                        }
                    }
                }
                if !ids.iter().any(|i| want.contains(i)) {
                    continue;
                }
            }
            let name = n.GetName().map(|b| b.to_string()).unwrap_or_default();
            let category = n.GetCategory().map(|c| category_word(c.0)).unwrap_or("private");
            out.push(NetworkInfo { name, category });
        }
    }
    out
}

/// "{6b29fc40-ca47-1067-b31d-00dd010662da}" and "6B29FC40-CA47-..." -> the same key.
#[cfg_attr(not(windows), allow(dead_code))]
fn guid_key(g: &str) -> String {
    g.trim_matches(|c| c == '{' || c == '}').to_ascii_uppercase()
}

/// The networks to report now: those reached through the adapters that matter (see [`lan_adapters`]).
pub fn lan_networks(session_ip: Option<Ipv4Addr>) -> Vec<NetworkInfo> {
    let all = adapters();
    let ids: Vec<String> = lan_adapters(&all, session_ip).iter().map(|a| a.guid.clone()).collect();
    connected_networks(&ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The control connection outlasts a paused session's silence limit: a long Wi-Fi stall with the picture closed
    /// must not break it before the session decides (a connection to itself on an ephemeral port of 127.0.0.1).
    #[cfg(windows)]
    #[test]
    fn the_control_connection_waits_longer_than_a_paused_session() {
        use std::os::windows::io::AsRawSocket;
        use windows::Win32::Networking::WinSock::{getsockopt, IPPROTO_TCP, SOCKET, TCP_MAXRT};
        assert!(TCP_GIVE_UP_S as u64 * 1_000_000 > crate::session::PAUSED_QUIET_US);
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let s = connect(l.local_addr().unwrap(), Duration::from_secs(2)).unwrap();
        let (mut v, mut n) = (0u32, 4i32);
        let r = unsafe { getsockopt(SOCKET(s.as_raw_socket() as usize), IPPROTO_TCP.0, TCP_MAXRT, windows::core::PSTR(&mut v as *mut u32 as *mut u8), &mut n) };
        assert_eq!((r, v), (0, TCP_GIVE_UP_S));
    }

    #[test]
    fn the_delay_line_holds_packets_back_and_reorders_them() {
        let from: SocketAddr = "127.0.0.1:1".parse().unwrap();
        let mut d = DelayLine::new(20_000, 7);
        for i in 0..200u8 {
            d.push(1_000_000 + i as u64 * 100, &[i], from);
        }
        assert!(d.pop(1_000_000).is_none() || d.max_us > 0, "nothing is due before its time (bar a zero delay)");
        let mut order = vec![];
        let mut now = 1_000_000;
        while order.len() < 200 {
            now += 500;
            while let Some((p, _)) = d.pop(now) {
                order.push(p[0]);
            }
            assert!(now < 1_100_000, "everything comes out within the delay");
        }
        assert!(order.windows(2).any(|w| w[0] > w[1]), "some packets overtook others");
        let mut sorted = order.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, (0..200u8).collect::<Vec<_>>(), "nothing lost or doubled");
    }

    #[test]
    fn network_categories() {
        assert_eq!(category_word(0), "public");
        assert_eq!(category_word(1), "private");
        assert_eq!(category_word(2), "domain");
        // asking does not fail (whatever this PC is connected to)
        // the networks DuoScreen runs on are some of the connected ones (on this PC a VPN's public network is left out)
        let (all, lan) = (connected_networks(&[]), lan_networks(None));
        assert!(lan.iter().all(|n| all.contains(n)), "{lan:?} {all:?}");
        for n in connected_networks(&[]).into_iter().chain(lan_networks(None)) {
            assert!(["public", "private", "domain"].contains(&n.category), "{n:?}");
        }
    }

    #[test]
    fn addresses_parse() {
        assert_eq!(parse_addr("192.168.1.50", 39501), Some("192.168.1.50:39501".parse().unwrap()));
        assert_eq!(parse_addr(" 10.0.0.2:4000 ", 39501), Some("10.0.0.2:4000".parse().unwrap()));
        assert_eq!(parse_addr("not an ip", 1), None);
        assert_eq!(parse_addr("", 1), None);
    }

    #[test]
    fn linux_interface_names_map_to_their_kind() {
        assert_eq!(if_type_of_name("wlan0"), 71);
        assert_eq!(if_type_of_name("eth0"), 6);
        assert_eq!(if_type_of_name("rmnet_data0"), 0, "cellular is not the LAN");
        assert_eq!(if_type_of_name("tun0"), 0);
        assert_eq!(if_type_of_name("lo"), 0);
    }

    #[test]
    fn typed_addresses_and_names_resolve() {
        // no network needed: addresses parse, "localhost" comes from the hosts file
        assert_eq!(resolve_addr(" 192.168.1.50 ", 39501), Some("192.168.1.50:39501".parse().unwrap()));
        assert_eq!(resolve_addr("localhost", 39501), Some("127.0.0.1:39501".parse().unwrap()));
        assert_eq!(resolve_addr("localhost:4000", 39501), Some("127.0.0.1:4000".parse().unwrap()));
        for bad in ["", "  ", "a b", "localhost:0", "localhost:x", ":39501"] {
            assert_eq!(resolve_addr(bad, 39501), None, "{bad:?}");
        }
    }

    #[test]
    fn local_addresses_are_lan_addresses() {
        for a in local_addrs() {
            assert!(!a.ip.is_loopback() && !a.ip.is_link_local(), "{a:?}");
        }
        // the adapter list agrees with the routing table: the address used toward the router is one of ours
        let all = adapters();
        if let Some(ip) = all.iter().find(|a| a.gateway).and_then(|a| a.addrs.first()).and_then(|&(ip, _)| local_ip_toward(ip)) {
            assert!(all.iter().any(|a| a.addrs.iter().any(|&(x, _)| x == ip)), "{ip} {all:?}");
        }
    }

    fn adapter(guid: &str, if_type: u32, hardware: bool, gateway: bool, ip: [u8; 4], mac: u8) -> Adapter {
        Adapter {
            guid: guid.into(),
            if_type,
            hardware,
            gateway,
            mac: Some([0x10, 0x20, 0x30, 0x40, 0x50, mac]),
            addrs: vec![(Ipv4Addr::from(ip), 24)],
            ..Default::default()
        }
    }

    #[test]
    fn the_lan_is_the_real_card_not_a_virtual_switch_or_vpn() {
        let wsl = adapter("{WSL}", 6, false, false, [172, 20, 48, 1], 1);
        let hyperv = adapter("{HV}", 6, false, false, [172, 31, 0, 1], 2);
        let vpn = adapter("{VPN}", 53, false, false, [10, 8, 0, 5], 3);
        let wifi = adapter("{WIFI}", 71, true, true, [192, 168, 1, 41], 4);
        let lan = adapter("{LAN}", 6, true, true, [192, 168, 1, 40], 5);
        let all = vec![wsl.clone(), hyperv.clone(), vpn.clone(), wifi.clone(), lan.clone()];
        let ids = |v: Vec<&Adapter>| v.iter().map(|a| a.guid.clone()).collect::<Vec<_>>();
        assert_eq!(ids(lan_adapters(&all, None)), ["{WIFI}", "{LAN}"], "real cards only");
        assert_eq!(ids(lan_adapters(&all, Some(Ipv4Addr::new(192, 168, 1, 41)))), ["{WIFI}"], "the session's card");
        assert_eq!(ids(lan_adapters(&all, Some(Ipv4Addr::new(1, 2, 3, 4)))), ["{WIFI}", "{LAN}"], "an address of no card: the real cards");
        // Hyper-V's external switch: the card itself has no address, its switch has the gateway
        let ext = adapter("{EXT}", 6, false, true, [192, 168, 1, 40], 6);
        assert_eq!(ids(lan_adapters(&[wsl.clone(), ext, vpn.clone()], None)), ["{EXT}"]);
        assert_eq!(ids(lan_adapters(&[wsl.clone(), vpn.clone()], None)), ["{WSL}", "{VPN}"], "nothing better: all");
        // "Uyandır": the session's card first, then real cards (wired first), virtual ones last
        let mac = |n: u8| format!("10:20:30:40:50:{n:02X}");
        assert_eq!(wake_macs(&all, None), [mac(5), mac(4), mac(1), mac(2)]);
        assert_eq!(wake_macs(&all, Some(Ipv4Addr::new(192, 168, 1, 41))), [mac(4), mac(5), mac(1), mac(2)]);
        assert!(lan.reaches(Ipv4Addr::new(192, 168, 1, 200)) && !lan.reaches(Ipv4Addr::new(192, 168, 2, 1)));
        assert_eq!(guid_key("{6b29fc40-ca47-1067-b31d-00dd010662da}"), guid_key("6B29FC40-CA47-1067-B31D-00DD010662DA"));
    }

    #[test]
    fn the_cable_is_the_card_the_route_goes_through() {
        let g = 1_000_000_000u64;
        let eth = Adapter { if_index: 7, if_type: 6, hardware: true, description: "Intel(R) Ethernet Controller I225-V".into(), tx_bps: 5 * g / 2, rx_bps: 5 * g / 2, ..Default::default() };
        let wifi = Adapter { if_index: 12, if_type: 71, hardware: true, description: "Intel(R) Wi-Fi 6 AX201".into(), tx_bps: 2 * g, rx_bps: 2 * g, ..Default::default() };
        let tb = Adapter { if_index: 30, if_type: 6, hardware: false, description: "Thunderbolt(TM) Networking".into(), tx_bps: 10 * g, rx_bps: 10 * g, ..Default::default() };
        let all = [eth, wifi, tb];
        assert_eq!(cable_mbps_of(&all, 7), 2500);
        assert_eq!(cable_mbps_of(&all, 12), 0, "Wi-Fi stays on the normal path even with a wired card next to it");
        assert_eq!(cable_mbps_of(&all, 30), 10_000);
        assert_eq!(cable_mbps_of(&all, 99), 0, "an unknown interface");
        // the loopback (the tests' sessions) is never a cable; a real address only reads the routing table
        assert_eq!(cable_mbps_toward(Ipv4Addr::LOCALHOST), 0);
        let _ = cable_mbps_toward(Ipv4Addr::new(192, 168, 1, 1));
    }

    #[test]
    fn loss_model_rates() {
        let mut m = LossModel::new(0.05, 0.0, 1.0, 7);
        let n = 100_000;
        let d = (0..n).filter(|_| m.drop_next()).count() as f64 / n as f64;
        assert!((0.045..0.055).contains(&d), "{d}");
        let mut b = LossModel::new(0.0, 0.002, 8.0, 9);
        let d = (0..n).filter(|_| b.drop_next()).count() as f64 / n as f64;
        assert!((0.008..0.03).contains(&d), "bursts of ~8 at 0.2 %: {d}");
        assert!(!LossModel::none().drop_next());
    }

    #[test]
    fn media_socket_binds_inside_the_allowed_range() {
        let _ports = crate::port_lock();
        let s = media_socket("127.0.0.1:39647".parse().unwrap()).unwrap();
        assert_eq!(s.local_addr().unwrap().port(), 39647);
        // a second bind to the same port fails (exclusive use)
        assert!(media_socket("127.0.0.1:39647".parse().unwrap()).is_err());
    }
}
