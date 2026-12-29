// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! The per-instance Squid proxy: its configuration, reload and log.

use std::fmt;
use std::fs;
use std::io::{BufRead, BufReader};
use std::net::Ipv4Addr;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::thread::sleep;
use std::time::Duration;

use crate::config::{Instance, read_list};
use crate::domains::dedupe;
use crate::fsutil::{atomic_write, remove_all};
use crate::image::PROXY;
use crate::podman;
use crate::quote::printable;
use crate::ui::{Context, Fail, Res, err_line, out_bytes};
use crate::validate::Item;

pub const PORT: u16 = 3128;
/// Where Squid sends allowed tunnels to itself, to check the name in them.
const TLS_PORT: u16 = 3129;
/// Certificate and key, without which Squid turns that check off. It signs only
/// errors for a client in such a tunnel, and nothing trusts it.
const CERT: &str = "tls.pem";

/// Prints a new key and certificate.
const MAKE_CERT: &str = "openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
-subj /CN=paddock -days 36500 -keyout /tmp/key -out /tmp/cert 2>/dev/null && cat /tmp/key /tmp/cert";

/// Asks proxy $1 for paddock.invalid until it reaches its own port $2. Squid looks
/// for that before it opens it, so without this the first tunnel would fail.
const PROBE: &str = r#"for i in {1..100}; do
  if exec 3<>"/dev/tcp/$1/$2"; then
    printf 'CONNECT paddock.invalid:443 HTTP/1.1\r\n\r\n' >&3
    read -r -t 5 _ code _ <&3
    exec 3>&-
    [ "$code" != 200 ] || exit 0
  fi 2>/dev/null
  sleep 0.1
done
exit 1"#;

/// Where an allowlist entry comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Base,
    Tool,
    Instance,
}

impl Source {
    pub const ALL: [Source; 3] = [Source::Base, Source::Tool, Source::Instance];

    pub fn name(self) -> &'static str {
        match self {
            Source::Base => "base",
            Source::Tool => "tool",
            Source::Instance => "instance",
        }
    }
}

/// The proxy's address on the internal network, and that network.
pub struct ProxyNet {
    pub subnet: String,
    pub ip: Ipv4Addr,
}

/// Last usable host address of an IPv4 network in CIDR notation.
fn last_host(cidr: &str) -> Res<Ipv4Addr> {
    let parsed = cidr
        .split_once('/')
        .and_then(|(a, p)| Some((a.parse::<Ipv4Addr>().ok()?, p.parse::<u32>().ok()?)));
    let Some((addr, prefix)) = parsed else { die!("invalid internal subnet {cidr}") };
    if prefix > 29 {
        die!("internal subnet {cidr} is too small");
    }
    let host_bits = u32::MAX >> prefix;
    Ok(((u32::from(addr) | host_bits) - 1).into())
}

const SQUID_POLICY: &str = r#"acl allowlist dstdomain -n "/etc/paddock/allowlist.txt"
acl CONNECT method CONNECT
acl port_https port 443
acl port_http port 80
acl proto_http proto HTTP
# Loopback, "this network", RFC 1918, CGNAT, link-local, IETF/test/benchmark
# ranges, multicast/reserved; IPv6 loopback/unspecified, NAT64, ULA, link-local,
# documentation, multicast. No ::ffff:0:0/96: with IPv6 on, Squid stores IPv4
# addresses v4-mapped, so that entry equals 0.0.0.0/0 and would deny every IPv4
# destination. Mapped addresses are matched by the IPv4 entries instead.
acl forbidden_dst dst 0.0.0.0/8 10.0.0.0/8 100.64.0.0/10 127.0.0.0/8 169.254.0.0/16 172.16.0.0/12 192.0.0.0/24 192.0.2.0/24 192.88.99.0/24 192.168.0.0/16 198.18.0.0/15 198.51.100.0/24 203.0.113.0/24 224.0.0.0/4 240.0.0.0/4
acl forbidden_dst dst ::/128 ::1/128 64:ff9b::/96 64:ff9b:1::/48 fc00::/7 fe80::/10 fec0::/10 2001:db8::/32 ff00::/8

http_access deny !agent_net !tls_port
http_access deny tls_port !self
http_access deny tls_port !CONNECT
http_access deny !allowlist
http_access deny CONNECT !port_https
http_access deny !CONNECT !port_http
http_access deny !CONNECT !proto_http
# paddock's own request after a start, see PROBE; not worth a DNS lookup.
http_access allow CONNECT self probe_name
http_access deny forbidden_dst
http_access allow agent_net
http_access allow tls_port self
http_access deny all

# An allowed host can share its servers with others (a CDN), and the name in the
# TLS connection chooses between them. So allowed tunnels go through tls_port,
# which reads that name, passes the connection on as it is, or ends it. Not on
# the first port: Squid would answer denied requests there with a certificate of
# its own instead of 403.
cache_peer_access paddock_tls allow CONNECT !tls_port
cache_peer_access paddock_tls deny all
never_direct allow CONNECT !tls_port
acl step1 at_step SslBump1
ssl_bump peek step1
ssl_bump splice allowed_name
ssl_bump terminate all
"#;

/// Names of the cache_peers in squid-extra.conf.
fn peers(extra: &str) -> Vec<&str> {
    fn name(line: &str) -> Option<&str> {
        let mut words = line.split_ascii_whitespace();
        if words.next()? != "cache_peer" {
            return None;
        }
        let host = words.next()?;
        Some(words.find_map(|w| w.strip_prefix("name=")).unwrap_or(host))
    }
    extra.lines().filter_map(name).collect()
}

fn squid_conf(name: &str, net: &ProxyNet, extra: Option<&str>) -> String {
    let ProxyNet { ip, subnet } = net;
    let mut include = String::from("\n");
    if let Some(extra) = extra {
        include += "# user additions from squid-extra.conf\ninclude /etc/paddock/extra.conf\n";
        for peer in peers(extra) {
            include += &format!("cache_peer_access {peer} deny CONNECT !tls_port\n");
        }
    }
    format!(
        "# generated by paddock for instance '{name}' - do not edit, regenerated on start
# and on every 'paddock domains' change.

# Listen on the internal network only.
http_port {ip}:{PORT}
# From this proxy to itself, see below.
http_port 127.0.0.1:{TLS_PORT} ssl-bump tls-cert=/etc/paddock/{CERT} generate-host-certificates=off
cache_peer 127.0.0.1 parent {TLS_PORT} 0 no-query no-digest no-netdb-exchange name=paddock_tls
icp_port 0
htcp_port 0

pid_filename /tmp/squid.pid
coredump_dir /tmp
cache deny all
cache_mem 8 MB
via off
forwarded_for delete
httpd_suppress_version_string on
shutdown_lifetime 1 seconds
logfile_rotate 0

logformat paddock paddock-access %{{%Y-%m-%dT%H:%M:%S%z}}tl %>a %rm %>rd %>rP %Ss %>Hs
# A name in a TLS connection that is not allowed, as a denied request for it.
logformat paddock_name paddock-access %{{%Y-%m-%dT%H:%M:%S%z}}tl %>a CONNECT %#ssl::>sni %>rP TCP_DENIED 403
acl agent_net src {subnet}
acl self src {ip}/32 127.0.0.1/32
acl tls_port localport {TLS_PORT}
acl probe_name dstdomain -n paddock.invalid
acl allowed_name ssl::server_name \"/etc/paddock/allowlist.txt\"
access_log stdio:/dev/stdout paddock agent_net !self
access_log stdio:/dev/stdout paddock_name tls_port !allowed_name
cache_log /dev/stderr

{SQUID_POLICY}{include}"
    )
}

impl Instance<'_> {
    pub fn proxy_net(&self) -> Res<ProxyNet> {
        let (net, name) = (self.int_net(), &self.name);
        let format = "{{range .Subnets}}{{.Subnet}} {{end}}";
        let Some(subnets) = podman::capture(&["network", "inspect", "--format", format, &net])
        else {
            die!("network {net} is missing; run 'paddock recreate {name}'")
        };
        let Some(subnet) = subnets.split_whitespace().find(|s| !s.contains(':')) else {
            die!("network {net} has no IPv4 subnet")
        };
        Ok(ProxyNet { ip: last_host(subnet)?, subnet: subnet.into() })
    }

    /// Domains the instance may reach from one source, in file order.
    pub fn domains_from(&self, src: Source) -> Res<Vec<String>> {
        let f = match src {
            Source::Base => self.ctx.data_file("domains.txt"),
            Source::Tool => self.ctx.data_file(&format!("tools/{}/domains.txt", self.tool_name()?)),
            Source::Instance => return self.domains(),
        };
        f.map_or(Ok(Vec::new()), |f| read_list(&f, Item::Domain))
    }

    /// Writes squid.conf and the allowlist, mounted read-only into the proxy.
    pub fn generate_proxy_config(&self) -> Res<ProxyNet> {
        let dir = self.dir.join("proxy");
        fs::create_dir_all(&dir)
            .and_then(|()| fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)))
            .context(|| format!("cannot create {}", dir.display()))?;
        let net = self.proxy_net()?;

        let mut all = Vec::new();
        for src in Source::ALL {
            all.extend(self.domains_from(src)?);
        }
        let mut allow = format!(
            "# generated by paddock: domains.txt + tools/{}/domains.txt + instances/{}/domains.txt\n",
            self.tool_name()?,
            self.name
        );
        for d in dedupe(&all) {
            allow.push_str(&d);
            allow.push('\n');
        }
        // never empty: Squid rejects an empty dstdomain file
        allow.push_str("paddock.invalid\n");
        atomic_write(&dir.join("allowlist.txt"), allow.as_bytes())?;

        let user_extra = self.ctx.config_dir.join("squid-extra.conf");
        let mut extra = None;
        if user_extra.is_file() {
            let text = fs::read(&user_extra).context(|| user_extra.display().to_string())?;
            atomic_write(&dir.join("extra.conf"), &text)?;
            extra = Some(String::from_utf8_lossy(&text).into_owned());
        } else {
            remove_all(&dir.join("extra.conf"))?;
        }
        if !dir.join(CERT).is_file() {
            let args =
                ["run", "--rm", "--network=none", "--cap-drop=ALL", PROXY, "sh", "-c", MAKE_CERT];
            let pem = podman::capture(&args).unwrap_or_default();
            if pem.matches("-----BEGIN ").count() != 2 {
                die!("could not make a certificate with the proxy image {PROXY}; it needs openssl");
            }
            atomic_write(&dir.join(CERT), pem.as_bytes())?;
        }
        let conf = squid_conf(&self.name, &net, extra.as_deref());
        atomic_write(&dir.join("squid.conf"), conf.as_bytes())?;
        Ok(net)
    }

    /// Applies a changed allowlist, without a restart if the proxy runs.
    pub fn reload_proxy(&self) -> Res<()> {
        let pc = self.proxy();
        let net = self.generate_proxy_config()?;
        if !podman::is_running(&pc) {
            return Ok(());
        }
        let squid = |action| ["exec", &pc, "squid", "-k", action, "-f", "/etc/paddock/squid.conf"];
        if !podman::succeeds(&squid("parse")) {
            die!(
                "proxy rejected the new configuration; see 'podman exec {pc} squid -k parse -f /etc/paddock/squid.conf'"
            );
        }
        let (ok, output) = podman::capture_all(&squid("reconfigure"));
        if !ok {
            err_line(output.trim_end());
            die!("failed to reload proxy {pc}");
        }
        self.probe_proxy(net.ip)?;
        info!("proxy reloaded");
        Ok(())
    }

    /// Waits until tunnels get through the proxy.
    fn probe_proxy(&self, ip: Ipv4Addr) -> Res<()> {
        let (pc, ip, port) = (self.proxy(), ip.to_string(), PORT.to_string());
        if !podman::succeeds(&["exec", &pc, "bash", "-c", PROBE, "_", &ip, &port]) {
            die!("proxy {pc} does not pass on connections; see 'podman logs {pc}'");
        }
        Ok(())
    }

    /// Waits for the listening line of the run that began at `since`; the
    /// container keeps the logs of earlier runs.
    pub fn wait_proxy_ready(&self, ip: Ipv4Addr, since: &str) -> Res<()> {
        let pc = self.proxy();
        let (addr, tls_addr) = (format!("{ip}:{PORT}"), format!("127.0.0.1:{TLS_PORT}"));
        for _ in 0..50 {
            if !podman::is_running(&pc) {
                break;
            }
            let (ok, log) = podman::capture_all(&["logs", "--since", since, &pc]);
            let listens = |how: &str, at: &str| {
                let at = |l: &str| l.split_once(how).is_some_and(|(_, r)| r.contains(at));
                log.lines().any(at)
            };
            // "SSL bumped": without the certificate, Squid would not check names.
            if ok
                && listens("Accepting HTTP Socket connections at", &addr)
                && listens("Accepting SSL bumped HTTP Socket connections at", &tls_addr)
            {
                return self.probe_proxy(ip);
            }
            sleep(Duration::from_millis(200));
        }
        err_line(podman::capture_all(&["logs", "--tail", "20", &pc]).1.trim_end());
        die!("proxy {pc} did not become ready")
    }

    /// Prints the proxy log: every request, or the last `tail` of them.
    pub fn print_log(&self, follow: bool, raw: bool, tail: Option<usize>) -> Res<()> {
        let pc = self.proxy();
        if !podman::exists("container", &pc) {
            die!("proxy container {pc} does not exist");
        }
        let mut args = vec!["logs".to_string()];
        if follow {
            args.push("--follow".into());
        }
        if raw {
            if let Some(n) = tail {
                args.extend(["--tail".into(), n.to_string()]);
            }
            args.push(pc);
            let e = podman::command(&args).exec();
            die!("cannot run podman: {e}");
        }
        args.push(pc);
        // stdout and stderr share a pipe, so that lines stay in order.
        let (reader, writer) = std::io::pipe()?;
        let mut cmd = podman::command(&args);
        cmd.stdout(writer.try_clone()?).stderr(writer);
        let mut child = cmd.spawn().context(|| "cannot run podman".into())?;
        drop(cmd);
        let mut last = std::collections::VecDeque::new();
        for line in BufReader::new(reader).split(b'\n') {
            let Some(access) = Access::parse(&line?) else {
                continue;
            };
            let text = format!("{access}\n").into_bytes();
            match tail {
                None => out_bytes(&text),
                Some(n) => {
                    if last.len() == n {
                        last.pop_front();
                    }
                    last.push_back(text);
                }
            }
        }
        last.iter().for_each(|l| out_bytes(l));
        let s = child.wait()?;
        if s.success() { Ok(()) } else { Err(Fail::silent(podman::exit_code(s))) }
    }
}

/// A request in the proxy's access log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Access {
    pub time: String,
    pub denied: bool,
    pub method: String,
    pub host: String,
    pub port: String,
    pub code: String,
    pub status: String,
}

impl Access {
    /// Parses a line of the proxy's log, None if it is no access log line.
    pub fn parse(line: &[u8]) -> Option<Self> {
        let line = String::from_utf8_lossy(line);
        let mut f = line.split([' ', '\t']).filter(|w| !w.is_empty());
        if f.next()? != "paddock-access" {
            return None;
        }
        let mut next = || f.next().unwrap_or_default().to_string();
        let (time, _client, method, host, port, code, status) =
            (next(), next(), next(), next(), next(), next(), next());
        Some(Access { time, denied: code.contains("DENIED"), method, host, port, code, status })
    }
}

/// `TIME ALLOWED/DENIED METHOD host:port (squid-code status)`. The agent chooses the
/// method and the host.
impl fmt::Display for Access {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let Access { time, method, host, port, code, status, .. } = self;
        let (method, host) = (printable(method), printable(host));
        let verdict = if self.denied { "DENIED" } else { "ALLOWED" };
        write!(f, "{time} {verdict:<7} {method:<7} {host}:{port} ({code} {status})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_address() {
        let ip = |s| last_host(s).unwrap().to_string();
        assert_eq!(ip("10.89.1.0/24"), "10.89.1.254");
        assert_eq!(ip("10.89.1.77/29"), "10.89.1.78");
        assert_eq!(ip("172.16.0.0/12"), "172.31.255.254");
        assert!(last_host("10.0.0.0/30").is_err() && last_host("x/24").is_err());
    }

    #[test]
    fn peers_in_extra() {
        let extra = "# cache_peer x\ncache_peer a.b parent 1 0 default\n cache_peer c parent 1 0 name=d x\n";
        assert_eq!(peers(extra), ["a.b", "d"]);
    }

    #[test]
    fn access_lines() {
        let l =
            b"paddock-access 2026-01-01T00:00:00+0000 10.0.0.2 GET example.com 80 TCP_DENIED 403";
        let want = "2026-01-01T00:00:00+0000 DENIED  GET     example.com:80 (TCP_DENIED 403)";
        assert_eq!(Access::parse(l).unwrap().to_string(), want);
        let l = b"paddock-access 2026-01-01T00:00:00+0000 10.0.0.2 G\x1b[2J x\x07.com 80 TCP_DENIED 403";
        let text = Access::parse(l).unwrap().to_string();
        assert!(text.contains(r"$'G\E[2J' $'x\a.com':80"), "{text}");
        assert!(Access::parse(b"2026/01/01 kid1| Starting").is_none());
        assert!(Access::parse(b"").is_none());
    }
}
