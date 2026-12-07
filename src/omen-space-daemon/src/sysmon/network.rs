//! Network adapters (throughput, link, Wi-Fi signal) and latency.
//!
//! Adapter data is cheap sysfs/procfs reads done with every telemetry sample.
//! Latency needs real ICMP traffic, so the pinger only runs while a client is
//! watching (`SysMon.WatchNetwork`, renewed by the GUI while the Monitoring page
//! is open) and stops on its own afterwards: the daemon never pings in the
//! background otherwise.

use omen_types::{NetAdapter, NetKind, NetworkTelemetry, PingStats};
use std::collections::{HashMap, VecDeque};
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Public host used for "internet" latency (Cloudflare's resolver, which
/// answers ICMP everywhere and is commonly used for this).
pub const INTERNET_TARGET: Ipv4Addr = Ipv4Addr::new(1, 1, 1, 1);
/// How long pings keep running after the last `WatchNetwork` call.
const WATCH_TTL: Duration = Duration::from_secs(30);
const PING_INTERVAL: Duration = Duration::from_secs(2);
const PING_TIMEOUT: Duration = Duration::from_millis(1000);
/// Pings kept per target for average / jitter / loss.
const PING_WINDOW: usize = 15;

// ── Adapters ──────────────────────────────────────────────────────────────────

/// `(time, rx_bytes, tx_bytes)` of an adapter's previous sample.
type CounterSample = (Instant, u64, u64);

/// Byte counters from the previous sample, per adapter.
static COUNTERS: Mutex<Option<HashMap<String, CounterSample>>> = Mutex::new(None);

fn read_trim(p: &Path) -> Option<String> {
    std::fs::read_to_string(p)
        .ok()
        .map(|s| s.trim().to_string())
}

fn read_u64(p: &Path) -> Option<u64> {
    read_trim(p)?.parse().ok()
}

/// Kind of a physical adapter by name; `None` for virtual links (VPN, bridge…).
pub fn adapter_kind(dev: &str) -> Option<NetKind> {
    physical_adapters(Path::new("/sys"))
        .into_iter()
        .find(|a| a.0 == dev)
        .map(|a| a.1)
}

/// Physical adapters under `<sys>/class/net`: those backed by a device
/// (`device` link), which leaves out loopback, bridges, veth, Docker, VPN tun.
fn physical_adapters(sys: &Path) -> Vec<(String, NetKind, bool, Option<u32>)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(sys.join("class/net")) else {
        return out;
    };
    for e in entries.flatten() {
        let dir = e.path();
        if !dir.join("device").exists() {
            continue;
        }
        let name = e.file_name().to_string_lossy().to_string();
        let kind = if dir.join("wireless").exists() || dir.join("phy80211").exists() {
            NetKind::Wifi
        } else if read_trim(&dir.join("type")).as_deref() == Some("1") {
            NetKind::Ethernet
        } else {
            NetKind::Other
        };
        let connected = read_trim(&dir.join("operstate")).as_deref() == Some("up")
            && read_trim(&dir.join("carrier")).as_deref() == Some("1");
        // `speed` is -1 (or unreadable) without a link or on Wi-Fi.
        let speed = if connected {
            read_trim(&dir.join("speed"))
                .and_then(|s| s.parse::<i64>().ok())
                .filter(|&v| v > 0)
                .map(|v| v as u32)
        } else {
            None
        };
        out.push((name, kind, connected, speed));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// `(interface, gateway)` of the IPv4 default route from `/proc/net/route`.
pub fn parse_default_route(route_table: &str) -> Option<(String, Ipv4Addr)> {
    for line in route_table.lines().skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 4 || f[1] != "00000000" {
            continue;
        }
        let flags = u32::from_str_radix(f[3], 16).ok()?;
        if flags & 0x3 != 0x3 {
            // Needs RTF_UP | RTF_GATEWAY.
            continue;
        }
        // The kernel prints the address as a native-endian u32.
        let gw = u32::from_str_radix(f[2], 16).ok()?;
        return Some((f[0].to_string(), Ipv4Addr::from(gw.to_le_bytes())));
    }
    None
}

/// Signal level (dBm) per interface from `/proc/net/wireless`.
pub fn parse_wireless_levels(text: &str) -> HashMap<String, i32> {
    let mut out = HashMap::new();
    for line in text.lines().skip(2) {
        let Some((iface, rest)) = line.split_once(':') else {
            continue;
        };
        // status, link quality, level, noise, ...
        let cols: Vec<&str> = rest.split_whitespace().collect();
        if let Some(level) = cols
            .get(2)
            .and_then(|l| l.trim_end_matches('.').parse::<f64>().ok())
        {
            // Some drivers report an unsigned 8-bit value instead of dBm.
            let dbm = if level > 0.0 { level - 256.0 } else { level };
            if dbm < 0.0 {
                out.insert(iface.trim().to_string(), dbm.round() as i32);
            }
        }
    }
    out
}

/// Bytes per second between two counter readings; 0 on the first sample or a
/// counter reset.
pub fn rate(prev: Option<(Instant, u64)>, now: Instant, bytes: u64) -> f64 {
    match prev {
        Some((t, b)) if bytes >= b => {
            let dt = now.saturating_duration_since(t).as_secs_f64();
            if dt > 0.0 {
                (bytes - b) as f64 / dt
            } else {
                0.0
            }
        }
        _ => 0.0,
    }
}

/// Current network telemetry. Adapter rates are measured against the previous
/// call; latency comes from the on-demand pinger.
pub fn current_network() -> NetworkTelemetry {
    let sys = Path::new("/sys");
    let now = Instant::now();
    let default_if = std::fs::read_to_string("/proc/net/route")
        .ok()
        .and_then(|t| parse_default_route(&t))
        .map(|(i, _)| i);
    let levels = std::fs::read_to_string("/proc/net/wireless")
        .map(|t| parse_wireless_levels(&t))
        .unwrap_or_default();

    let mut guard = COUNTERS.lock().unwrap_or_else(|e| e.into_inner());
    let counters = guard.get_or_insert_with(HashMap::new);
    let mut adapters = Vec::new();
    for (name, kind, connected, speed_mbps) in physical_adapters(sys) {
        let stats = sys.join("class/net").join(&name).join("statistics");
        let rx = read_u64(&stats.join("rx_bytes")).unwrap_or(0);
        let tx = read_u64(&stats.join("tx_bytes")).unwrap_or(0);
        let prev = counters.get(&name).copied();
        let rx_bps = rate(prev.map(|(t, r, _)| (t, r)), now, rx);
        let tx_bps = rate(prev.map(|(t, _, x)| (t, x)), now, tx);
        counters.insert(name.clone(), (now, rx, tx));
        adapters.push(NetAdapter {
            signal_dbm: if kind == NetKind::Wifi && connected {
                levels.get(&name).copied()
            } else {
                None
            },
            default_route: default_if.as_deref() == Some(name.as_str()),
            name,
            kind,
            connected,
            speed_mbps,
            rx_bps,
            tx_bps,
        });
    }
    drop(guard);

    let (gateway, internet) = pinger_snapshot();
    NetworkTelemetry {
        adapters,
        gateway,
        internet,
    }
}

// ── Latency (on demand) ───────────────────────────────────────────────────────

#[derive(Default)]
struct PingTarget {
    addr: Option<Ipv4Addr>,
    /// `Some(ms)` for a reply, `None` for a lost ping.
    window: VecDeque<Option<f64>>,
}

impl PingTarget {
    fn record(&mut self, addr: Ipv4Addr, result: Option<f64>) {
        if self.addr != Some(addr) {
            // Gateway changed (other network): start a fresh window.
            self.addr = Some(addr);
            self.window.clear();
        }
        if self.window.len() == PING_WINDOW {
            self.window.pop_front();
        }
        self.window.push_back(result);
    }

    fn stats(&self) -> Option<PingStats> {
        let addr = self.addr?;
        if self.window.is_empty() {
            return None;
        }
        Some(summarize(&addr.to_string(), &self.window))
    }
}

/// Last / average / jitter / loss over a window of ping results.
pub fn summarize(target: &str, window: &VecDeque<Option<f64>>) -> PingStats {
    let replies: Vec<f64> = window.iter().flatten().copied().collect();
    let samples = window.len() as u32;
    let lost = window.iter().filter(|r| r.is_none()).count();
    let avg = (!replies.is_empty()).then(|| replies.iter().sum::<f64>() / replies.len() as f64);
    let jitter = (replies.len() >= 2).then(|| {
        replies.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f64>() / (replies.len() - 1) as f64
    });
    PingStats {
        target: target.to_string(),
        last_ms: window.back().copied().flatten(),
        avg_ms: avg,
        jitter_ms: jitter,
        loss_pct: if samples > 0 {
            lost as f64 * 100.0 / samples as f64
        } else {
            0.0
        },
        samples,
    }
}

struct Pinger {
    watch_until: Option<Instant>,
    running: bool,
    gateway: PingTarget,
    internet: PingTarget,
}

static PINGER: Mutex<Pinger> = Mutex::new(Pinger {
    watch_until: None,
    running: false,
    gateway: PingTarget {
        addr: None,
        window: VecDeque::new(),
    },
    internet: PingTarget {
        addr: None,
        window: VecDeque::new(),
    },
});

fn pinger_snapshot() -> (Option<PingStats>, Option<PingStats>) {
    let p = PINGER.lock().unwrap_or_else(|e| e.into_inner());
    let watching = p.watch_until.is_some_and(|t| Instant::now() < t);
    if !watching {
        return (None, None);
    }
    (p.gateway.stats(), p.internet.stats())
}

/// Keep pinging for `WATCH_TTL` from now; starts the pinger thread if needed.
pub fn watch() {
    let mut p = PINGER.lock().unwrap_or_else(|e| e.into_inner());
    p.watch_until = Some(Instant::now() + WATCH_TTL);
    if p.running {
        return;
    }
    p.running = true;
    drop(p);
    let spawned = std::thread::Builder::new()
        .name("net-pinger".into())
        .spawn(pinger_loop);
    if let Err(e) = spawned {
        log::warn!("network: could not start pinger thread: {}", e);
        PINGER.lock().unwrap_or_else(|e| e.into_inner()).running = false;
    }
}

fn pinger_loop() {
    let mut seq: u16 = 0;
    loop {
        {
            let mut p = PINGER.lock().unwrap_or_else(|e| e.into_inner());
            if !p.watch_until.is_some_and(|t| Instant::now() < t) {
                // Nobody is watching: stop and forget old results.
                p.running = false;
                p.watch_until = None;
                p.gateway = PingTarget::default();
                p.internet = PingTarget::default();
                return;
            }
        }
        let started = Instant::now();
        let gateway = std::fs::read_to_string("/proc/net/route")
            .ok()
            .and_then(|t| parse_default_route(&t))
            .map(|(_, gw)| gw);
        let mut results = Vec::new();
        if let Some(gw) = gateway {
            seq = seq.wrapping_add(1);
            results.push((true, gw, icmp_ping(gw, seq, PING_TIMEOUT)));
        }
        seq = seq.wrapping_add(1);
        results.push((
            false,
            INTERNET_TARGET,
            icmp_ping(INTERNET_TARGET, seq, PING_TIMEOUT),
        ));
        {
            let mut p = PINGER.lock().unwrap_or_else(|e| e.into_inner());
            if gateway.is_none() {
                p.gateway = PingTarget::default();
            }
            for (is_gw, addr, rtt) in results {
                let rtt = rtt.map(|d| d.as_secs_f64() * 1000.0);
                if is_gw {
                    p.gateway.record(addr, rtt);
                } else {
                    p.internet.record(addr, rtt);
                }
            }
        }
        std::thread::sleep(PING_INTERVAL.saturating_sub(started.elapsed()));
    }
}

/// ICMP echo checksum (RFC 1071).
pub fn icmp_checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    for chunk in data.chunks(2) {
        let word = if chunk.len() == 2 {
            u16::from_be_bytes([chunk[0], chunk[1]])
        } else {
            u16::from_be_bytes([chunk[0], 0])
        };
        sum += word as u32;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// Echo request: type 8, code 0, checksum, identifier (the kernel replaces it
/// for ping sockets), sequence, 16-byte payload.
pub fn echo_request(seq: u16) -> [u8; 24] {
    let mut pkt = [0u8; 24];
    pkt[0] = 8;
    pkt[6..8].copy_from_slice(&seq.to_be_bytes());
    pkt[8..].copy_from_slice(b"omen-space-ping!");
    let sum = icmp_checksum(&pkt);
    pkt[2..4].copy_from_slice(&sum.to_be_bytes());
    pkt
}

/// One ICMP echo over an unprivileged ping socket (`SOCK_DGRAM`/`IPPROTO_ICMP`;
/// allowed for root and by `net.ipv4.ping_group_range` on current distros).
/// Returns the round-trip time, or `None` on timeout or error.
fn icmp_ping(addr: Ipv4Addr, seq: u16, timeout: Duration) -> Option<Duration> {
    // SAFETY: plain socket syscalls on a descriptor owned by this function;
    // every buffer passed is a valid local with its real length.
    unsafe {
        let fd = libc::socket(
            libc::AF_INET,
            libc::SOCK_DGRAM | libc::SOCK_CLOEXEC,
            libc::IPPROTO_ICMP,
        );
        if fd < 0 {
            return None;
        }
        let close = |r| {
            libc::close(fd);
            r
        };
        let tv = libc::timeval {
            tv_sec: timeout.as_secs() as libc::time_t,
            tv_usec: timeout.subsec_micros() as libc::suseconds_t,
        };
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            &tv as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        );
        let sa = libc::sockaddr_in {
            sin_family: libc::AF_INET as libc::sa_family_t,
            sin_port: 0,
            sin_addr: libc::in_addr {
                s_addr: u32::from_ne_bytes(addr.octets()),
            },
            sin_zero: [0; 8],
        };
        let pkt = echo_request(seq);
        let start = Instant::now();
        let sent = libc::sendto(
            fd,
            pkt.as_ptr() as *const libc::c_void,
            pkt.len(),
            0,
            &sa as *const _ as *const libc::sockaddr,
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        );
        if sent < 0 {
            return close(None);
        }
        let mut buf = [0u8; 128];
        loop {
            let n = libc::recv(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len(), 0);
            if n < 8 {
                // Timeout (EAGAIN) or error.
                return close(None);
            }
            // Echo reply (type 0) with our sequence number.
            if buf[0] == 0 && u16::from_be_bytes([buf[6], buf[7]]) == seq {
                return close(Some(start.elapsed()));
            }
            if start.elapsed() >= timeout {
                return close(None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_route_and_gateway_from_proc_net_route() {
        let table =
            "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
                     docker0\t000011AC\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0\n\
                     eno1\t00000000\t010FA8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n";
        let (iface, gw) = parse_default_route(table).unwrap();
        assert_eq!(iface, "eno1");
        assert_eq!(gw, Ipv4Addr::new(192, 168, 15, 1));
        assert!(parse_default_route("Iface\tDestination\n").is_none());
    }

    #[test]
    fn wireless_levels_in_dbm() {
        let text = "Inter-| sta-|   Quality        |   Discarded packets               | Missed | WE\n \
                    face | tus | link level noise |  nwid  crypt   frag  retry   misc | beacon | 22\n \
                    wlan0: 0000   57.  -53.  -256        0      0      0      0      0        0\n \
                    wlp2s0: 0000   40.  200.  0        0      0      0      0      0        0\n";
        let levels = parse_wireless_levels(text);
        assert_eq!(levels.get("wlan0"), Some(&-53));
        assert_eq!(levels.get("wlp2s0"), Some(&-56), "unsigned 8-bit level");
    }

    #[test]
    fn rates_from_counters() {
        let t0 = Instant::now();
        assert_eq!(rate(None, t0, 1000), 0.0, "first sample");
        let t1 = t0 + Duration::from_secs(2);
        assert_eq!(rate(Some((t0, 1000)), t1, 5000), 2000.0);
        assert_eq!(rate(Some((t0, 5000)), t1, 10), 0.0, "counter reset");
    }

    #[test]
    fn ping_summary() {
        let w: VecDeque<Option<f64>> = [Some(10.0), Some(14.0), None, Some(12.0)].into();
        let s = summarize("1.1.1.1", &w);
        assert_eq!(s.samples, 4);
        assert_eq!(s.loss_pct, 25.0);
        assert_eq!(s.last_ms, Some(12.0));
        assert_eq!(s.avg_ms, Some(12.0));
        // |14-10| and |12-14| over the replies, in order.
        assert_eq!(s.jitter_ms, Some(3.0));
        let lost: VecDeque<Option<f64>> = [None, None].into();
        let s = summarize("x", &lost);
        assert_eq!((s.avg_ms, s.jitter_ms, s.loss_pct), (None, None, 100.0));
    }

    #[test]
    fn echo_request_checksum_is_valid() {
        let pkt = echo_request(0x1234);
        assert_eq!(pkt[0], 8);
        assert_eq!(&pkt[6..8], &[0x12, 0x34]);
        // A correct ICMP checksum makes the whole packet sum to zero.
        assert_eq!(icmp_checksum(&pkt), 0);
    }

    /// Sends real ICMP; run with `--ignored` on a machine with a network.
    #[test]
    #[ignore]
    fn live_ping_loopback_and_gateway() {
        let rtt = icmp_ping(Ipv4Addr::LOCALHOST, 1, PING_TIMEOUT).expect("loopback reply");
        assert!(rtt < Duration::from_millis(50));
        if let Some((_, gw)) = std::fs::read_to_string("/proc/net/route")
            .ok()
            .and_then(|t| parse_default_route(&t))
        {
            eprintln!("gateway {} -> {:?}", gw, icmp_ping(gw, 2, PING_TIMEOUT));
        }
        eprintln!(
            "internet -> {:?}",
            icmp_ping(INTERNET_TARGET, 3, PING_TIMEOUT)
        );
    }

    #[test]
    fn ping_window_restarts_when_the_gateway_changes() {
        let mut t = PingTarget::default();
        let a = Ipv4Addr::new(192, 168, 1, 1);
        for _ in 0..PING_WINDOW + 3 {
            t.record(a, Some(1.0));
        }
        assert_eq!(t.window.len(), PING_WINDOW);
        t.record(Ipv4Addr::new(10, 0, 0, 1), None);
        assert_eq!(t.window.len(), 1);
        assert_eq!(t.stats().unwrap().target, "10.0.0.1");
    }
}
