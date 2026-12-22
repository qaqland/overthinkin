use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use russh::client::Msg;
use russh::{Channel, ChannelMsg};
use tracing::debug;

/// Dump /proc/net/tcp{,6} immediately, then every 2 seconds.
pub const PROBE_SCRIPT: &str = "\
while true; do \
      cat /proc/net/tcp* || exit 1; \
      echo ---SYNC---; \
      sleep 2; \
done";

/// How a remote listening port can be reached over loopback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Target {
    /// IPv4 loopback/wildcard (`127.0.0.1`, `0.0.0.0`, or `::ffff:127.0.0.1`).
    V4 = 0,
    /// IPv6 loopback (`::1`).
    V6 = 1,
    /// IPv6 wildcard (`::`); reachable via `::1`, and `127.0.0.1` when dual-stack.
    V6Any = 2,
    /// Listening on both IPv4 and IPv6.
    Both = 3,
}

impl Target {
    pub fn merge(self, other: Self) -> Self {
        match (self, other) {
            (a, b) if a == b => a,
            (Self::V6, Self::V6Any) | (Self::V6Any, Self::V6) => Self::V6Any,
            _ => Self::Both,
        }
    }

    pub fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::V6,
            2 => Self::V6Any,
            3 => Self::Both,
            _ => Self::V4,
        }
    }

    pub fn hosts(self) -> &'static [&'static str] {
        match self {
            Self::V4 => &["127.0.0.1"],
            Self::V6 => &["::1"],
            Self::V6Any => &["::1", "127.0.0.1"],
            Self::Both => &["127.0.0.1", "::1"],
        }
    }
}

const SYNC_MARKER: &[u8] = b"---SYNC---";
const MAX_PROBE_FRAME_BYTES: usize = 1024 * 1024;

/// Wait until a full `---SYNC---`-terminated frame has been received.
/// Any EOF, close, timeout, or oversized frame means the connection or remote
/// shell is unusable.
pub async fn read_frame(
    chan: &mut Channel<Msg>,
    buf: &mut Vec<u8>,
    timeout: Duration,
) -> Result<Vec<u8>> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(pos) = buf
            .windows(SYNC_MARKER.len())
            .position(|w| w == SYNC_MARKER)
        {
            let frame = buf[..pos].to_vec();
            let mut end = pos + SYNC_MARKER.len();
            if buf.get(end) == Some(&b'\r') {
                end += 1;
            }
            if buf.get(end) == Some(&b'\n') {
                end += 1;
            }
            buf.drain(..end);
            return Ok(frame);
        }
        let msg = tokio::time::timeout_at(deadline, chan.wait())
            .await
            .map_err(|_| anyhow!("probe timed out; connection presumed dead"))?
            .ok_or_else(|| anyhow!("probe channel closed (remote shell exited)"))?;
        match msg {
            ChannelMsg::Data { data } => append_probe_data(buf, &data)?,
            ChannelMsg::ExtendedData { data, .. } => {
                debug!("remote probe stderr: {}", String::from_utf8_lossy(&data))
            }
            ChannelMsg::Eof | ChannelMsg::Close => {
                bail!("remote probe shell exited (EOF)")
            }
            ChannelMsg::ExitStatus { exit_status } => {
                bail!("remote probe shell exited with status {exit_status}")
            }
            ChannelMsg::Failure => bail!("remote exec request failed"),
            _ => {}
        }
    }
}

fn append_probe_data(buf: &mut Vec<u8>, data: &[u8]) -> Result<()> {
    if buf.len().saturating_add(data.len()) > MAX_PROBE_FRAME_BYTES {
        bail!("probe frame exceeds {MAX_PROBE_FRAME_BYTES} bytes");
    }
    buf.extend_from_slice(data);
    Ok(())
}

/// One parsed probe frame -> map of listening ports we care about and how to reach them.
pub fn parse_frame(frame: &[u8]) -> Result<BTreeMap<u16, Target>> {
    let text = String::from_utf8_lossy(frame);
    let mut ports = BTreeMap::new();
    let mut saw_content = false;
    let mut recognized = false;
    for line in text.lines().map(str::trim) {
        if line.is_empty() {
            continue;
        }
        saw_content = true;
        match parse_proc_line(line) {
            ProcLine::Listen(port, target) => {
                recognized = true;
                ports
                    .entry(port)
                    .and_modify(|existing: &mut Target| *existing = existing.merge(target))
                    .or_insert(target);
            }
            ProcLine::Ignored => recognized = true,
            ProcLine::Invalid => debug!("unparsed probe line: {line}"),
        }
    }
    if saw_content && !recognized {
        bail!("frame did not match /proc/net/tcp* format");
    }
    Ok(ports)
}

enum ProcLine {
    Listen(u16, Target),
    Ignored,
    Invalid,
}

/// /proc/net/tcp{,6} line: `sl local_address rem_address st ...`
/// local_address is little-endian hex "AABBCCDD:PPPP" (tcp) or 32 hex chars
/// (tcp6, four little-endian u32 words). st 0A = LISTEN.
fn parse_proc_line(line: &str) -> ProcLine {
    if line.starts_with("sl") {
        return ProcLine::Ignored;
    }
    let fields: Vec<&str> = line.split_whitespace().collect();
    if fields.len() < 4 {
        return ProcLine::Invalid;
    }
    let Some((addr_hex, port_hex)) = fields[1].split_once(':') else {
        return ProcLine::Invalid;
    };
    if port_hex.len() != 4 {
        return ProcLine::Invalid;
    }
    let (Some(ip), Ok(port)) = (
        parse_local_addr(addr_hex),
        u16::from_str_radix(port_hex, 16),
    ) else {
        return ProcLine::Invalid;
    };
    if fields[3] != "0A" {
        return ProcLine::Ignored;
    }
    match classify_target(ip) {
        Some(target) => ProcLine::Listen(port, target),
        None => ProcLine::Ignored,
    }
}

fn parse_local_addr(hex: &str) -> Option<IpAddr> {
    match hex.len() {
        8 => {
            let raw = u32::from_str_radix(hex, 16).ok()?;
            Some(IpAddr::V4(Ipv4Addr::from(raw.to_le_bytes())))
        }
        32 => {
            let mut bytes = [0u8; 16];
            for (index, chunk) in bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let word = u32::from_str_radix(hex.get(index * 8..index * 8 + 8)?, 16).ok()?;
                *chunk = word.to_le_bytes();
            }
            Some(IpAddr::V6(Ipv6Addr::from(bytes)))
        }
        _ => None,
    }
}

fn classify_target(ip: IpAddr) -> Option<Target> {
    match ip {
        IpAddr::V4(v4) if v4 == Ipv4Addr::LOCALHOST || v4 == Ipv4Addr::UNSPECIFIED => {
            Some(Target::V4)
        }
        IpAddr::V6(v6) if v6 == Ipv6Addr::LOCALHOST => Some(Target::V6),
        IpAddr::V6(v6) if v6 == Ipv6Addr::UNSPECIFIED => Some(Target::V6Any),
        IpAddr::V6(v6)
            if v6
                .to_ipv4_mapped()
                .is_some_and(|v4| v4 == Ipv4Addr::LOCALHOST || v4 == Ipv4Addr::UNSPECIFIED) =>
        {
            Some(Target::V4)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_proc_net_tcp_hex() {
        let frame = b"  sl  local_address rem_address   st tx_queue ...\n\
                      0: 0100007F:0BB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000 1000 0 0 0\n\
                      1: 00000000:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000 1000 0 0 0\n\
                      2: AC101C05:170C 00000000:0000 0A 00000000:00000000 00:00000000 00000000 1000 0 0 0\n\
                      3: 0100007F:0BB9 00000000:0000 01 00000000:00000000 00:00000000 00000000 1000 0 0 0\n";
        let ports = parse_frame(frame).unwrap();
        assert_eq!(
            ports,
            BTreeMap::from([(3000, Target::V4), (8080, Target::V4)])
        );
    }

    #[test]
    fn parse_proc_net_tcp6_hex() {
        let frame = b"  sl  local_address                         remote_address                        st ...\n\
                      0: 00000000000000000000000001000000:0BB8 00000000000000000000000000000000:0000 0A 0 0\n\
                      1: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 0 0\n\
                      2: 0000000000000000FFFF00000100007F:0401 00000000000000000000000000000000:0000 0A 0 0\n\
                      3: 0000000000000000FFFF0000051C10AC:170C 00000000000000000000000000000000:0000 0A 0 0\n\
                      4: 000080FE000000000000000001000000:170D 00000000000000000000000000000000:0000 0A 0 0\n";
        let ports = parse_frame(frame).unwrap();
        assert_eq!(
            ports,
            BTreeMap::from([
                (1025, Target::V4),
                (3000, Target::V6),
                (8080, Target::V6Any),
            ])
        );
    }

    #[test]
    fn merges_ipv4_and_ipv6_same_port() {
        let frame = b"  sl  local_address rem_address   st ...\n\
                      0: 0100007F:0BB8 00000000:0000 0A 0 0\n\
                        sl  local_address                         remote_address                        st ...\n\
                      0: 00000000000000000000000001000000:0BB8 00000000000000000000000000000000:0000 0A 0 0\n";
        let ports = parse_frame(frame).unwrap();
        assert_eq!(ports, BTreeMap::from([(3000, Target::Both)]));
        assert_eq!(Target::V4.hosts(), &["127.0.0.1"]);
        assert_eq!(Target::V6.hosts(), &["::1"]);
        assert_eq!(Target::V6Any.hosts(), &["::1", "127.0.0.1"]);
        assert_eq!(Target::Both.hosts(), &["127.0.0.1", "::1"]);
    }

    #[test]
    fn parse_garbage_frame_fails() {
        assert!(parse_frame(b"cat: /proc/net/tcp*: No such file or directory").is_err());
        assert_eq!(parse_frame(b"\n").unwrap(), BTreeMap::new());
    }

    #[test]
    fn limits_probe_buffer_growth() {
        let mut buffer = vec![0; MAX_PROBE_FRAME_BYTES];
        assert!(append_probe_data(&mut buffer, &[0]).is_err());
    }
}
