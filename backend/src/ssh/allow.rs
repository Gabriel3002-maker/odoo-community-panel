//! Which addresses may open an SSH session: single addresses and ranges, written one per line.
//! An empty list lets nobody in, and ranges wide enough to mean "anyone" are refused.

use std::net::IpAddr;

/// Fewest leading bits a range may fix: a /16 of IPv4 or a /48 of IPv6 at the widest.
const MIN_PREFIX_V4: u8 = 16;
const MIN_PREFIX_V6: u8 = 48;
const MAX_ENTRIES: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Net {
    addr: IpAddr,
    prefix: u8,
}

fn masked(addr: IpAddr, prefix: u8) -> IpAddr {
    match addr {
        IpAddr::V4(a) => {
            let mask = if prefix == 0 {
                0
            } else {
                u32::MAX << (32 - u32::from(prefix))
            };
            IpAddr::V4((u32::from(a) & mask).into())
        }
        IpAddr::V6(a) => {
            let mask = if prefix == 0 {
                0
            } else {
                u128::MAX << (128 - u32::from(prefix))
            };
            IpAddr::V6((u128::from(a) & mask).into())
        }
    }
}

/// A client that reaches us over IPv6 sockets can show up as an IPv4-mapped address.
fn plain(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    }
}

impl Net {
    fn parse(text: &str) -> Result<Net, String> {
        let (ip, prefix) = match text.split_once('/') {
            Some((ip, p)) => (ip, Some(p)),
            None => (text, None),
        };
        let addr: IpAddr = ip.parse().map_err(|_| format!("'{text}' no es una direccion IP"))?;
        let addr = plain(addr);
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix: u8 = match prefix {
            Some(p) => p.parse().map_err(|_| format!("'{text}': la mascara no es un numero"))?,
            None => max,
        };
        let min = if addr.is_ipv4() { MIN_PREFIX_V4 } else { MIN_PREFIX_V6 };
        if prefix > max {
            return Err(format!("'{text}': mascara demasiado grande"));
        }
        if prefix < min {
            return Err(format!(
                "'{text}': el rango es demasiado amplio (minimo /{min}); pon las direcciones que de verdad usan"
            ));
        }
        Ok(Net {
            addr: masked(addr, prefix),
            prefix,
        })
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        let ip = plain(ip);
        ip.is_ipv4() == self.addr.is_ipv4() && masked(ip, self.prefix) == self.addr
    }

    pub fn text(&self) -> String {
        if self.prefix == if self.addr.is_ipv4() { 32 } else { 128 } {
            self.addr.to_string()
        } else {
            format!("{}/{}", self.addr, self.prefix)
        }
    }
}

/// Reads the list as people write it: separated by lines, spaces, commas or semicolons.
pub fn parse_list(text: &str) -> Result<Vec<Net>, String> {
    let mut out: Vec<Net> = Vec::new();
    for item in text
        .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .filter(|i| !i.is_empty())
    {
        let net = Net::parse(item)?;
        if !out.contains(&net) {
            out.push(net);
        }
    }
    if out.len() > MAX_ENTRIES {
        return Err(format!("como mucho {MAX_ENTRIES} direcciones"));
    }
    Ok(out)
}

pub fn allows(list: &[Net], ip: IpAddr) -> bool {
    list.iter().any(|n| n.contains(ip))
}

/// The list in the form it is stored: one clean entry per line.
pub fn to_text(list: &[Net]) -> String {
    list.iter().map(Net::text).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn single_addresses_and_ranges_match() {
        let list = parse_list("203.0.113.7, 198.51.100.0/24\n2001:db8:1:2::/64").unwrap();
        assert!(allows(&list, ip("203.0.113.7")));
        assert!(!allows(&list, ip("203.0.113.8")));
        assert!(allows(&list, ip("198.51.100.200")));
        assert!(!allows(&list, ip("198.51.101.1")));
        assert!(allows(&list, ip("2001:db8:1:2:aaaa::1")));
        assert!(!allows(&list, ip("2001:db8:1:3::1")));
    }

    #[test]
    fn an_empty_list_lets_nobody_in() {
        let list = parse_list("  \n ").unwrap();
        assert!(list.is_empty());
        assert!(!allows(&list, ip("203.0.113.7")));
    }

    #[test]
    fn ranges_that_mean_anyone_are_refused() {
        for bad in [
            "0.0.0.0/0",
            "10.0.0.0/8",
            "::/0",
            "2001:db8::/32",
            "1.2.3.4/33",
            "x",
            "1.2.3.4/x",
            "1.2.3",
        ] {
            assert!(parse_list(bad).is_err(), "{bad}");
        }
        assert!(parse_list("10.1.0.0/16").is_ok());
    }

    #[test]
    fn mapped_addresses_count_as_ipv4() {
        let list = parse_list("203.0.113.7").unwrap();
        assert!(allows(&list, ip("::ffff:203.0.113.7")));
        assert!(!allows(&list, ip("2001:db8::1")));
    }

    #[test]
    fn the_stored_text_is_clean_and_without_repeats() {
        let list = parse_list("203.0.113.7 203.0.113.7;198.51.100.9/24").unwrap();
        assert_eq!(to_text(&list), "203.0.113.7\n198.51.100.0/24");
        assert!(parse_list("1.2.3.4 ").is_ok());
        let many: String = (0..60).map(|i| format!("203.0.113.{i} ")).collect();
        assert!(parse_list(&many).is_err());
    }
}
