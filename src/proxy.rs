use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::net::Ipv4Addr;

pub const ENVIRONMENT_VARIABLES: [&str; 5] = [
    "ALL_PROXY",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "FTP_PROXY",
    "NO_PROXY",
];

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProxyConfig {
    pub enabled: bool,
    pub server: Option<String>,
    pub bypass: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct ProxyServers {
    default: Option<String>,
    http: Option<String>,
    https: Option<String>,
    ftp: Option<String>,
    socks: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InvalidProxy(pub String);

impl fmt::Display for InvalidProxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InvalidProxy {}

impl ProxyConfig {
    pub fn environment(&self) -> Result<BTreeMap<&'static str, Option<String>>, InvalidProxy> {
        let mut values = BTreeMap::new();
        for name in ENVIRONMENT_VARIABLES {
            values.insert(name, None);
        }

        if !self.enabled {
            return Ok(values);
        }

        let server = self
            .server
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                InvalidProxy("proxy is enabled but no proxy server is configured".into())
            })?;
        let servers = ProxyServers::parse(server)?;

        values.insert(
            "HTTP_PROXY",
            servers.http.or_else(|| servers.default.clone()),
        );
        values.insert(
            "HTTPS_PROXY",
            servers.https.or_else(|| servers.default.clone()),
        );
        values.insert("FTP_PROXY", servers.ftp.or_else(|| servers.default.clone()));
        values.insert("ALL_PROXY", servers.socks.or(servers.default));
        values.insert(
            "NO_PROXY",
            self.bypass
                .as_deref()
                .map(convert_bypass_list)
                .filter(|s| !s.is_empty()),
        );
        Ok(values)
    }
}

impl ProxyServers {
    fn parse(value: &str) -> Result<Self, InvalidProxy> {
        if !value.contains('=') {
            let server = normalize_server(value, "http")?;
            return Ok(Self {
                default: Some(server),
                ..Self::default()
            });
        }

        let mut servers = Self::default();
        for entry in value.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            let (protocol, server) = entry
                .split_once('=')
                .ok_or_else(|| InvalidProxy("invalid protocol-specific proxy entry".into()))?;
            match protocol.trim().to_ascii_lowercase().as_str() {
                "http" => servers.http = Some(normalize_server(server, "http")?),
                "https" => servers.https = Some(normalize_server(server, "http")?),
                "ftp" => servers.ftp = Some(normalize_server(server, "http")?),
                "socks" => servers.socks = Some(normalize_server(server, "socks4")?),
                _ => return Err(InvalidProxy("unsupported proxy protocol".into())),
            }
        }

        if servers == Self::default() {
            return Err(InvalidProxy("no usable proxy server is configured".into()));
        }
        Ok(servers)
    }
}

fn normalize_server(value: &str, default_scheme: &str) -> Result<String, InvalidProxy> {
    let value = value.trim();
    if value.is_empty()
        || value.chars().any(|c| c.is_control() || c.is_whitespace())
        || value.contains(';')
    {
        return Err(InvalidProxy(
            "proxy server contains invalid characters".into(),
        ));
    }

    let (scheme, authority) = match value.split_once("://") {
        Some((scheme, authority)) => (scheme.to_ascii_lowercase(), authority),
        None => (default_scheme.to_string(), value),
    };
    if !matches!(
        scheme.as_str(),
        "http" | "https" | "socks4" | "socks5" | "socks5h"
    ) {
        return Err(InvalidProxy("unsupported proxy URL scheme".into()));
    }
    let invalid = || InvalidProxy("invalid proxy server".into());
    if authority.contains(['/', '?', '#', '@', '\\']) {
        return Err(invalid());
    }
    let port = if let Some(rest) = authority.strip_prefix('[') {
        let (host, suffix) = rest.split_once(']').ok_or_else(invalid)?;
        host.parse::<std::net::Ipv6Addr>().map_err(|_| invalid())?;
        if suffix.is_empty() {
            None
        } else {
            Some(suffix.strip_prefix(':').ok_or_else(invalid)?)
        }
    } else {
        let (host, port) = authority
            .split_once(':')
            .map_or((authority, None), |(h, p)| (h, Some(p)));
        if host.is_empty() || host.contains(['[', ']']) {
            return Err(invalid());
        }
        port
    };
    if port.is_some_and(|p| {
        !p.bytes().all(|b| b.is_ascii_digit()) || p.parse::<u16>().unwrap_or(0) == 0
    }) {
        return Err(InvalidProxy("invalid proxy server".into()));
    }

    Ok(format!("{scheme}://{authority}"))
}

// Accept whole trailing wildcard octets only. A partial octet or a port
// restriction cannot be represented by an IPv4 network.
fn ipv4_wildcard(entry: &str) -> Option<(u8, u32)> {
    let prefix = entry.strip_suffix(".*")?.trim_end_matches(".*");
    if entry.split('.').count() > 4 {
        return None;
    }
    let mut octets = [0; 4];
    let mut bits = 0;
    for (index, part) in prefix.split('.').enumerate() {
        if !part.bytes().all(|b| b.is_ascii_digit()) || (part.len() > 1 && part.starts_with('0')) {
            return None;
        }
        octets[index] = part.parse::<u8>().ok()?;
        bits += 8;
    }
    Some((bits, Ipv4Addr::from(octets).into()))
}

fn bypass_host(entry: &str) -> &str {
    let Some(suffix) = entry.strip_prefix('*') else {
        return entry;
    };
    // Approximate *example.com by the domain and its subdomains. Keep
    // *.example.com as .example.com for clients that distinguish the two.
    if suffix.starts_with('.') && !suffix.contains('*') {
        return suffix;
    }
    if suffix.contains('.')
        && suffix.bytes().any(|b| b.is_ascii_alphabetic())
        && suffix.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        suffix
    } else {
        entry
    }
}

fn convert_bypass_list(value: &str) -> String {
    let mut local = false;
    let mut entries = Vec::new();
    let mut networks = BTreeMap::new();
    for entry in value.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        if entry.eq_ignore_ascii_case("<local>") {
            local = true;
        } else if let Some(network) = ipv4_wildcard(entry) {
            networks.entry(network).or_insert(entries.len());
            entries.push(String::new());
        } else {
            entries.push(bypass_host(entry).to_owned());
        }
    }
    // Process longest prefixes first. Only sibling networks can form a
    // larger block without adding addresses. Keep the earliest list position.
    while let Some(((bits, addr), index)) = networks.pop_last() {
        let size = 1u32 << (32 - bits);
        if bits > 1 {
            if let Some(other) = networks.remove(&(bits, addr ^ size)) {
                let first = index.min(other);
                networks
                    .entry((bits - 1, addr & !size))
                    .and_modify(|i| *i = first.min(*i))
                    .or_insert(first);
                continue;
            }
        }
        entries[index] = format!("{}/{bits}", Ipv4Addr::from(addr));
    }
    if local {
        entries.extend(["localhost", "127.0.0.1", "::1"].map(String::from));
    }
    let mut seen = HashSet::new();
    entries.retain(|entry| !entry.is_empty() && seen.insert(entry.to_ascii_lowercase()));
    entries.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled(server: &str) -> ProxyConfig {
        ProxyConfig {
            enabled: true,
            server: Some(server.into()),
            bypass: None,
        }
    }

    #[test]
    fn disabled_proxy_clears_managed_variables() {
        let values = ProxyConfig::default().environment().unwrap();
        assert_eq!(values.len(), ENVIRONMENT_VARIABLES.len());
        assert!(values.values().all(Option::is_none));
    }

    #[test]
    fn simple_server_applies_to_standard_protocols() {
        let values = enabled("127.0.0.1:8080").environment().unwrap();
        assert_eq!(
            values["HTTP_PROXY"].as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(
            values["HTTPS_PROXY"].as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(
            values["FTP_PROXY"].as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(
            values["ALL_PROXY"].as_deref(),
            Some("http://127.0.0.1:8080")
        );
    }

    #[test]
    fn protocol_specific_servers_are_mapped_independently() {
        let values =
            enabled("http=proxy.local:8080;https=secure.local:8443;socks=socks.local:1080")
                .environment()
                .unwrap();
        assert_eq!(
            values["HTTP_PROXY"].as_deref(),
            Some("http://proxy.local:8080")
        );
        assert_eq!(
            values["HTTPS_PROXY"].as_deref(),
            Some("http://secure.local:8443")
        );
        assert_eq!(
            values["ALL_PROXY"].as_deref(),
            Some("socks4://socks.local:1080")
        );
        assert_eq!(values["FTP_PROXY"], None);
    }

    #[test]
    fn specific_proxy_does_not_become_a_default() {
        for (protocol, name) in [
            ("http", "HTTP_PROXY"),
            ("https", "HTTPS_PROXY"),
            ("ftp", "FTP_PROXY"),
        ] {
            let values = enabled(&format!("{protocol}=host:80"))
                .environment()
                .unwrap();
            assert_eq!(values[name].as_deref(), Some("http://host:80"));
            assert_eq!(values.values().flatten().count(), 1);
        }
    }

    #[test]
    fn errors_never_echo_input() {
        for input in [
            "http://user:secret=xyz@host:80",
            "secret://host",
            "user:secret@host:80",
        ] {
            assert!(!enabled(input)
                .environment()
                .unwrap_err()
                .to_string()
                .contains("secret"));
        }
    }

    #[test]
    fn socks_only_server_is_supported() {
        let values = enabled("socks=127.0.0.1:1080").environment().unwrap();
        assert_eq!(
            values["ALL_PROXY"].as_deref(),
            Some("socks4://127.0.0.1:1080")
        );
        assert_eq!(values["HTTP_PROXY"], None);
    }

    #[test]
    fn bypass_list_uses_common_no_proxy_syntax() {
        let mut config = enabled("proxy.local:8080");
        config.bypass = Some("*.example.com;localhost;<local>;192.168.*".into());
        let values = config.environment().unwrap();
        assert_eq!(
            values["NO_PROXY"].as_deref(),
            Some(".example.com,localhost,192.168.0.0/16,127.0.0.1,::1")
        );
    }

    #[test]
    fn private_networks_collapse_without_losing_explicit_loopback() {
        let ranges = (16..=31)
            .rev()
            .map(|n| format!("172.{n}.*"))
            .collect::<Vec<_>>()
            .join(";");
        let list = format!("*example.com;localhost;*.local;127.*;10.*;{ranges};192.168.*;<local>");
        assert_eq!(
            convert_bypass_list(&list),
            "example.com,localhost,.local,127.0.0.0/8,10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,127.0.0.1,::1"
        );
    }

    #[test]
    fn merged_networks_preserve_gaps_and_alignment() {
        assert_eq!(
            convert_bypass_list("172.17.*;host;172.18.*;172.20.*;172.21.*;172.20.*"),
            "172.17.0.0/16,host,172.18.0.0/16,172.20.0.0/15"
        );
        assert_eq!(
            convert_bypass_list("192.168.111.*;192.168.110.*;192.168.110.0/23"),
            "192.168.110.0/23"
        );
    }

    #[test]
    fn wildcard_octets_and_existing_rules_are_deduplicated() {
        assert_eq!(
            convert_bypass_list(
                " 10.*.*.*;10.*;192.168.*.*;192.168.0.0/16; ;<LOCAL>;LOCALHOST;::1"
            ),
            "10.0.0.0/8,192.168.0.0/16,LOCALHOST,::1,127.0.0.1"
        );
        assert_eq!(convert_bypass_list(" ; ; "), "");
        assert_eq!(convert_bypass_list("*"), "*");
    }

    #[test]
    fn unsupported_patterns_do_not_expand_into_networks_or_domains() {
        for entry in [
            "256.*",
            "01.*",
            "+1.*",
            "10..*",
            "10.*.1.*",
            "10.1.2.3.*",
            "10.1*",
            "10.*:8080",
            "*.*",
            "*foo*bar.com",
            "*123.45",
            "server:8080",
            "2001:db8::/32",
        ] {
            assert_eq!(convert_bypass_list(entry), entry);
        }
    }

    #[test]
    fn enabled_proxy_requires_a_server() {
        let error = ProxyConfig {
            enabled: true,
            server: None,
            bypass: None,
        }
        .environment()
        .unwrap_err();
        assert!(error.to_string().contains("no proxy server"));
    }

    #[test]
    fn invalid_servers_are_rejected() {
        for server in [
            "http=",
            "proxy.local:99999",
            "proxy.local/path",
            "proxy local:80",
            "[::1]:99999",
            "[::1]:",
            "[::1]x",
            "[invalid]:80",
            ":8080",
            "host:",
            "host:0",
            "host:+80",
        ] {
            assert!(enabled(server).environment().is_err(), "accepted {server}");
        }
    }

    #[test]
    fn ipv6_servers_are_preserved() {
        let values = enabled("[::1]:8080").environment().unwrap();
        assert_eq!(values["HTTP_PROXY"].as_deref(), Some("http://[::1]:8080"));
    }
}
