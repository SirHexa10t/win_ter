//! What a game given the network mustn't reach ([`blocked`]): this computer's own addresses,
//! through which pasta would bring it to what listens here; and, unless it's let reach the local
//! network (`--network-lan`), that too — the ranges kept for local networks, wherever the computer
//! is ([`LOCAL_V4`], [`LOCAL_V6`]), and the networks this computer is on ([`Own`]). The rules that
//! refuse them in the game's network namespace ([`keep_off`]) are set by the sandbox's step under
//! pasta, before bubblewrap starts. A game connecting to one is refused at once (EACCES: `ip
//! rule`'s `prohibit`); and, run with no capability, it can't take the rules away. Multicast and
//! broadcast, pasta passes on to nowhere anyway.

use std::fmt;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::process::{Command, Stdio};

/// A network: an address, and how many of its leading bits are the network's (`10.0.0.0/8`); an
/// address alone, where they all are (`/32`, `/128`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Net {
    addr: IpAddr,
    len: u8,
}

impl Net {
    /// `text` as a network, `ADDRESS/LENGTH`, its address cut to the network's bits; None where it
    /// isn't one.
    pub(crate) fn parse(text: &str) -> Option<Net> {
        let (addr, len) = text.split_once('/')?;
        Net::new(addr.parse().ok()?, len.parse().ok()?)
    }

    /// `addr`'s network of `len` bits; None where the address has fewer.
    fn new(addr: IpAddr, len: u8) -> Option<Net> {
        let bits = if addr.is_ipv4() { 32 } else { 128 };
        (len <= bits).then(|| Net { addr: masked(addr, len), len })
    }

    /// Whether `other` is all inside this network: the same kind of address, a network as long or
    /// longer, with the same leading bits.
    pub(crate) fn holds(&self, other: &Net) -> bool {
        self.len <= other.len && masked(other.addr, self.len) == self.addr
    }

    fn is_ipv6(&self) -> bool {
        self.addr.is_ipv6()
    }
}

impl fmt::Display for Net {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.addr, self.len)
    }
}

/// `addr` with all but its first `len` bits cleared (`len` no more than it has).
fn masked(addr: IpAddr, len: u8) -> IpAddr {
    match addr {
        IpAddr::V4(v4) => {
            let mask = u32::MAX.checked_shl(32 - u32::from(len)).unwrap_or(0);
            IpAddr::V4(Ipv4Addr::from(u32::from(v4) & mask))
        }
        IpAddr::V6(v6) => {
            let mask = u128::MAX.checked_shl(128 - u32::from(len)).unwrap_or(0);
            IpAddr::V6(Ipv6Addr::from(u128::from(v6) & mask))
        }
    }
}

/// The networks kept for local use in IPv4, wherever the computer is: "this network" (0/8), the
/// private ranges (10/8, 172.16/12, 192.168/16), shared address space (100.64/10: a carrier's NAT,
/// and Tailscale's), link-local (169.254/16, a cloud's metadata server's too), multicast (224/4:
/// what finds games and devices around) and the reserved rest (240/4, broadcast's address
/// included).
const LOCAL_V4: &[&str] = &[
    "0.0.0.0/8",
    "10.0.0.0/8",
    "100.64.0.0/10",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "224.0.0.0/4",
    "240.0.0.0/4",
];

/// And in IPv6: unique local (fc00::/7), link-local (fe80::/10), site-local (fec0::/10, retired,
/// still routed) and multicast (ff00::/8). IPv4's are blocked through NAT64's prefix too
/// ([`NAT64`]).
const LOCAL_V6: &[&str] = &["fc00::/7", "fe80::/10", "fec0::/10", "ff00::/8"];

/// The prefix through which an IPv6-only network reaches IPv4 addresses (NAT64's well-known one,
/// RFC 6052): the IPv4 address in its last 32 bits.
const NAT64: Ipv6Addr = Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, 0, 0);

/// How long a network of this computer's, of those its interfaces are on, must be at least to be
/// taken for a local one — IPv4's, then IPv6's. A VPN routes all traffic through itself with
/// broader ones (`0.0.0.0/1`, `::/1`, `2000::/3`), which would cut the game off the internet; no
/// local network is broader than these.
const SHORTEST_LOCAL: (u8, u8) = (8, 32);

/// This computer's own networks and addresses, as it is on now ([`Own::here`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Own {
    /// The networks its interfaces are on, but loopback's: the local networks it's on, ranges
    /// kept for local use or not (an IPv6 one never is).
    pub(crate) networks: Vec<Net>,
    /// Its addresses, but loopback's (and IPv6's link-local ones): the namespace pasta makes has
    /// one of them as its own, and the rest lead to what listens here.
    pub(crate) addresses: Vec<Net>,
}

impl Own {
    /// This computer's, from `/proc`: the networks its interfaces are on (its main routes with no
    /// gateway, [`SHORTEST_LOCAL`] long at least), and its addresses.
    pub(crate) fn here() -> Own {
        let read = |file: &str| std::fs::read_to_string(file).unwrap_or_default();
        let mut networks = on_link_v4(&read("/proc/net/route"));
        networks.extend(on_link_v6(&read("/proc/net/ipv6_route")));
        let mut addresses = addresses_v4(&read("/proc/net/fib_trie"));
        addresses.extend(addresses_v6(&read("/proc/net/if_inet6")));
        Own { networks, addresses }
    }
}

/// The networks a game given the network mustn't reach, each once: let reach the local network
/// (`lan`), `own`'s addresses alone; otherwise the local ranges — IPv4's, IPv4's again through
/// NAT64's prefix, then IPv6's — then of `own`'s networks and addresses, those none of them holds,
/// by their prefixes' lengths, shortest first (so that one held by another of them is left out).
pub(crate) fn blocked(own: &Own, lan: bool) -> Vec<Net> {
    let mut nets: Vec<Net> = Vec::new();
    if lan {
        for net in &own.addresses {
            if !nets.contains(net) {
                nets.push(*net);
            }
        }
        return nets;
    }
    let v4: Vec<Net> = LOCAL_V4.iter().filter_map(|net| Net::parse(net)).collect();
    let nat64 = v4.iter().filter_map(|net| match net.addr {
        IpAddr::V4(addr) => {
            let addr = Ipv6Addr::from(u128::from(NAT64) | u128::from(u32::from(addr)));
            Net::new(IpAddr::V6(addr), 96 + net.len)
        }
        IpAddr::V6(_) => None,
    });
    let v6 = LOCAL_V6.iter().filter_map(|net| Net::parse(net));
    nets.extend(v4.iter().copied().chain(nat64).chain(v6));
    let mut theirs: Vec<Net> = own.networks.iter().chain(&own.addresses).copied().collect();
    theirs.sort_by_key(|net| net.len);
    for net in theirs {
        if !nets.iter().any(|known| known.holds(&net)) {
            nets.push(net);
        }
    }
    nets
}

/// The IPv4 networks the interfaces are on, from `/proc/net/route`: its routes with no gateway,
/// loopback's left out. Each address and mask is the kernel's (network-order) word, printed in
/// hex as a number of this computer's.
fn on_link_v4(route: &str) -> Vec<Net> {
    let word = |hex: &str| u32::from_str_radix(hex, 16).ok().map(u32::to_ne_bytes);
    route
        .lines()
        .skip(1)
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let [iface, dest, gateway, _, _, _, _, mask, ..] = fields[..] else { return None };
            if iface == "lo" || gateway != "00000000" {
                return None;
            }
            let len = u8::try_from(u32::from_ne_bytes(word(mask)?).count_ones()).ok()?;
            Net::new(IpAddr::V4(Ipv4Addr::from(word(dest)?)), len)
        })
        .filter(|net| net.len >= SHORTEST_LOCAL.0)
        .collect()
}

/// This computer's IPv4 addresses, from `/proc/net/fib_trie`: each leaf (`|-- ADDRESS`) with a
/// `/32 host LOCAL` entry under it, loopback's left out.
fn addresses_v4(fib_trie: &str) -> Vec<Net> {
    let mut leaf: Option<Ipv4Addr> = None;
    let mut found: Vec<Net> = Vec::new();
    for line in fib_trie.lines().map(str::trim_start) {
        if let Some(addr) = line.strip_prefix("|-- ") {
            leaf = addr.trim().parse().ok();
        } else if line.starts_with("/32 host LOCAL") {
            let net =
                leaf.filter(|addr| !addr.is_loopback()).and_then(|addr| Net::new(addr.into(), 32));
            if let Some(net) = net.filter(|net| !found.contains(net)) {
                found.push(net);
            }
        }
    }
    found
}

/// The IPv6 networks the interfaces are on, from `/proc/net/ipv6_route`: its routes with no next
/// hop, loopback's left out.
fn on_link_v6(ipv6_route: &str) -> Vec<Net> {
    ipv6_route
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let [dest, len, _, _, next_hop, _, _, _, _, iface] = fields[..] else { return None };
            if iface == "lo" || u128::from_str_radix(next_hop, 16).ok()? != 0 {
                return None;
            }
            let addr = Ipv6Addr::from(u128::from_str_radix(dest, 16).ok()?);
            Net::new(IpAddr::V6(addr), u8::from_str_radix(len, 16).ok()?)
        })
        .filter(|net| net.len >= SHORTEST_LOCAL.1)
        .collect()
}

/// This computer's global IPv6 addresses, from `/proc/net/if_inet6` (scope `00`).
fn addresses_v6(if_inet6: &str) -> Vec<Net> {
    if_inet6
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let [addr, _, _, scope, _, iface] = fields[..] else { return None };
            if iface == "lo" || scope != "00" {
                return None;
            }
            Net::new(IpAddr::V6(Ipv6Addr::from(u128::from_str_radix(addr, 16).ok()?)), 128)
        })
        .collect()
}

/// The priority of the rule that lets name lookups through ([`batches`]): before the refusals.
const LET_THROUGH: u32 = 50;
/// The priority of the rules that refuse the local networks: before the main routing table's.
const REFUSE: u32 = 100;

/// Set the rules that keep this network namespace's processes off `nets`, by `ip`: each refused
/// (`prohibit`), but the address `dns`, where name lookups go ([`batches`]). IPv6's only where this
/// kernel has IPv6. What `ip` said, where it couldn't.
pub(crate) fn keep_off(ip: &Path, nets: &[Net], dns: &str) -> Result<(), String> {
    let (v4, v6) = batches(nets, dns);
    run(ip, "-4", &v4)?;
    if !v6.is_empty() && Path::new("/proc/sys/net/ipv6").exists() {
        run(ip, "-6", &v6)?;
    }
    Ok(())
}

/// The rules for `nets` as `ip -batch` reads them, IPv4's and IPv6's: first, IPv4's that lets
/// `dns` through; then a refusal (`prohibit`) for each network.
fn batches(nets: &[Net], dns: &str) -> (String, String) {
    let mut v4 = format!("rule add priority {LET_THROUGH} to {dns}/32 lookup main\n");
    let mut v6 = String::new();
    for net in nets {
        let rules = if net.is_ipv6() { &mut v6 } else { &mut v4 };
        rules.push_str(&format!("rule add priority {REFUSE} to {net} prohibit\n"));
    }
    (v4, v6)
}

/// `ip FAMILY -batch -`, reading `batch`; what it said, where it failed.
fn run(ip: &Path, family: &str, batch: &str) -> Result<(), String> {
    let mut child = Command::new(ip)
        .args([family, "-batch", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("couldn't start {}: {err}", ip.display()))?;
    let written = child.stdin.take().map(|mut stdin| stdin.write_all(batch.as_bytes()));
    let output = child.wait_with_output().map_err(|err| format!("{}: {err}", ip.display()))?;
    if let Some(Err(err)) = written {
        return Err(format!("couldn't give {} its rules: {err}", ip.display()));
    }
    match output.status.success() {
        true => Ok(()),
        false => Err(format!(
            "{} {family}: {}",
            ip.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn net(text: &str) -> Net {
        Net::parse(text).unwrap_or_else(|| panic!("{text} is a network"))
    }

    /// A network is read as `ADDRESS/LENGTH`, its address cut to the network's bits, and written
    /// back as read; one holds another all inside it, of the same kind of address only.
    #[test]
    fn networks_are_read_cut_to_their_bits_and_told_apart() {
        assert_eq!(net("10.1.2.3/8").to_string(), "10.0.0.0/8");
        assert_eq!(net("2001:db8:1:2::5/64").to_string(), "2001:db8:1:2::/64");
        assert_eq!(net("0.0.0.0/0").to_string(), "0.0.0.0/0");
        for nonsense in ["10.0.0.0", "10.0.0.0/33", "fc00::/129", "local/8", "10.0.0.0/-1", ""] {
            assert_eq!(Net::parse(nonsense), None, "{nonsense}");
        }
        assert!(net("10.0.0.0/8").holds(&net("10.20.30.0/24")));
        assert!(net("10.0.0.0/8").holds(&net("10.0.0.0/8")));
        assert!(!net("10.20.30.0/24").holds(&net("10.0.0.0/8")));
        assert!(!net("10.0.0.0/8").holds(&net("11.0.0.0/24")));
        assert!(net("0.0.0.0/0").holds(&net("203.0.113.9/32")));
        assert!(!net("0.0.0.0/0").holds(&net("::/128")), "IPv4's networks hold no IPv6 address");
        assert!(!net("::/0").holds(&net("10.0.0.0/8")));
        assert!(net("fc00::/7").holds(&net("fd12:3456::/48")));
    }

    /// The local ranges come first — IPv4's, IPv4's through NAT64's prefix, IPv6's — then this
    /// computer's networks and addresses none of them holds, shortest prefixes first, each once; let reach
    /// the local network, its addresses alone are blocked, each once.
    #[test]
    fn the_local_ranges_come_first_then_this_computers_networks_they_dont_hold() {
        let own = Own {
            networks: vec![
                net("192.168.1.0/24"),
                net("203.0.113.0/24"),
                net("2001:db8:1::/64"),
                net("203.0.113.0/24"),
            ],
            addresses: vec![
                net("192.168.1.50/32"),
                net("198.51.100.7/32"),
                net("2001:db8:1::5/128"),
                net("192.168.1.50/32"),
            ],
        };
        let shown = |nets: Vec<Net>| nets.iter().map(Net::to_string).collect::<Vec<_>>();
        assert_eq!(
            shown(super::blocked(&own, true)),
            ["192.168.1.50/32", "198.51.100.7/32", "2001:db8:1::5/128"]
        );
        let blocked = shown(super::blocked(&own, false));
        let local = LOCAL_V4.len() * 2 + LOCAL_V6.len();
        assert_eq!(blocked[..LOCAL_V4.len()], *LOCAL_V4);
        for nat64 in ["64:ff9b::a00:0/104", "64:ff9b::c0a8:0/112", "64:ff9b::ac10:0/108"] {
            assert!(blocked[LOCAL_V4.len()..local].contains(&nat64.to_string()), "{nat64}");
        }
        assert_eq!(blocked[local - LOCAL_V6.len()..local], *LOCAL_V6);
        assert_eq!(blocked[local..], ["203.0.113.0/24", "198.51.100.7/32", "2001:db8:1::/64"]);
    }

    /// From `/proc`: the networks the interfaces are on — routes with no gateway, but loopback's,
    /// the default, and a VPN's catch-alls — and this computer's addresses, but loopback's and
    /// IPv6's link-local ones.
    #[test]
    fn this_computers_networks_and_addresses_are_read_from_proc() {
        let route = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
            eth0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n\
            eth0\t0001A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\t0\t0\t0\n\
            eth1\t007100CB\t00000000\t0001\t0\t0\t100\t00FFFFFF\t0\t0\t0\n\
            tun0\t00000000\t00000000\t0001\t0\t0\t0\t00000080\t0\t0\t0\n\
            ppp0\t00000000\t00000000\t0001\t0\t0\t0\t00000000\t0\t0\t0\n\
            lo\t0000007F\t00000000\t0001\t0\t0\t0\t000000FF\t0\t0\t0\n";
        let on_link: Vec<String> = on_link_v4(route).iter().map(Net::to_string).collect();
        assert_eq!(on_link, ["192.168.1.0/24", "203.0.113.0/24"]);

        let fib_trie = "Main:\n  +-- 0.0.0.0/0 3 0 5\n     |-- 0.0.0.0\n        /0 universe UNICAST\n     \
            +-- 127.0.0.0/8 2 0 2\n        |-- 127.0.0.1\n           /32 host LOCAL\n     \
            +-- 192.168.1.0/24 2 0 2\n        |-- 192.168.1.0\n           /24 link UNICAST\n        \
            |-- 192.168.1.50\n           /32 host LOCAL\n        |-- 192.168.1.255\n           /32 link BROADCAST\n\
            Local:\n  +-- 192.168.1.0/24 2 0 2\n        |-- 192.168.1.50\n           /32 host LOCAL\n        \
            |-- 198.51.100.7\n           /32 host LOCAL\n";
        let addresses: Vec<String> = addresses_v4(fib_trie).iter().map(Net::to_string).collect();
        assert_eq!(addresses, ["192.168.1.50/32", "198.51.100.7/32"]);

        let zero = "00000000000000000000000000000000";
        let ipv6_route = format!(
            "{zero} 00 {zero} 00 fe800000000000000000000000000001 00000400 00000001 00000000 00450003 eth0\n\
             20010db8000100000000000000000000 40 {zero} 00 {zero} 00000100 00000001 00000000 00000001 eth0\n\
             fe800000000000000000000000000000 40 {zero} 00 {zero} 00000100 00000001 00000000 00000001 eth0\n\
             {zero} 01 {zero} 00 {zero} 00000000 00000001 00000000 00000001 wg0\n\
             20000000000000000000000000000000 03 {zero} 00 {zero} 00000000 00000001 00000000 00000001 wg0\n\
             {zero} 00 {zero} 00 {zero} ffffffff 00000001 00000000 00200200 lo\n"
        );
        let on_link: Vec<String> = on_link_v6(&ipv6_route).iter().map(Net::to_string).collect();
        assert_eq!(on_link, ["2001:db8:1::/64", "fe80::/64"]);

        let if_inet6 = "00000000000000000000000000000001 01 80 10 80       lo\n\
            20010db8000100000000000000000005 02 40 00 00     eth0\n\
            fe800000000000000000000000000001 02 40 20 80     eth0\n";
        let addresses: Vec<String> = addresses_v6(if_inet6).iter().map(Net::to_string).collect();
        assert_eq!(addresses, ["2001:db8:1::5/128"]);
    }

    /// The rules, as `ip -batch` reads them: IPv4's first lets name lookups through, ahead of the
    /// refusals; each network is refused in its own family's batch.
    #[test]
    fn the_rules_let_name_lookups_through_before_refusing_the_local_networks() {
        let nets = [net("10.0.0.0/8"), net("fc00::/7"), net("192.168.0.0/16")];
        let (v4, v6) = batches(&nets, "169.254.1.1");
        assert_eq!(
            v4,
            "rule add priority 50 to 169.254.1.1/32 lookup main\n\
             rule add priority 100 to 10.0.0.0/8 prohibit\n\
             rule add priority 100 to 192.168.0.0/16 prohibit\n"
        );
        assert_eq!(v6, "rule add priority 100 to fc00::/7 prohibit\n");
    }
}
