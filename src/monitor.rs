//! The Monitor screen: reads a few numbers from Linux hosts over ssh while the screen is shown.

use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

/// Every line it prints starts with a known word, so a login banner is simply skipped.
pub const SCRIPT: &str = r#"head -n 1 /proc/stat
grep -E '^(MemTotal|MemAvailable):' /proc/meminfo
echo "load $(cat /proc/loadavg)"
echo "up $(cat /proc/uptime)"
LC_ALL=C df -P / | tail -n 1 | sed 's/^/disk /'
"#;
pub const INTERVAL: Duration = Duration::from_secs(10);
pub const STALE: Duration = Duration::from_secs(30);

pub struct Sample {
    pub cpu_total: u64,
    pub cpu_idle: u64,
    pub mem_pct: f32,
    pub disk_pct: Option<u8>,
    pub load1: f32,
    pub uptime: u64,
}

pub fn parse_sample(out: &str) -> Option<Sample> {
    let (mut cpu, mut total, mut avail, mut load1, mut uptime, mut disk_pct) = (None, None, None, None, None, None);
    for line in out.lines() {
        let mut w = line.split_whitespace();
        match w.next() {
            Some("cpu") => {
                let n: Vec<u64> = w.take(8).filter_map(|x| x.parse().ok()).collect();
                if n.len() >= 5 {
                    cpu = Some((n.iter().sum::<u64>(), n[3] + n[4]));
                }
            }
            Some("MemTotal:") => total = w.next().and_then(|x| x.parse::<u64>().ok()),
            Some("MemAvailable:") => avail = w.next().and_then(|x| x.parse::<u64>().ok()),
            Some("load") => load1 = w.next().and_then(|x| x.parse().ok()),
            Some("up") => uptime = w.next().and_then(|x| x.parse::<f64>().ok()).map(|x| x as u64),
            Some("disk") => disk_pct = w.find_map(|x| x.strip_suffix('%')?.parse().ok()),
            _ => {}
        }
    }
    let ((cpu_total, cpu_idle), total, avail) = (cpu?, total.filter(|t| *t > 0)?, avail?);
    let mem_pct = total.saturating_sub(avail) as f32 * 100.0 / total as f32;
    Some(Sample { cpu_total, cpu_idle, mem_pct, disk_pct, load1: load1?, uptime: uptime? })
}

pub fn cpu_pct(prev: &Sample, now: &Sample) -> Option<f32> {
    let total = now.cpu_total.checked_sub(prev.cpu_total).filter(|t| *t > 0)?;
    let idle = now.cpu_idle.checked_sub(prev.cpu_idle)?;
    Some(total.saturating_sub(idle) as f32 * 100.0 / total as f32)
}

/// Errors that trying again would only repeat (and could get this computer banned).
pub fn is_auth_error(e: &str) -> bool {
    ["Permission denied (", "Too many authentication failures", "Host key verification failed"].iter().any(|m| e.contains(m))
}

pub fn fmt_uptime(secs: u64) -> String {
    match secs {
        86_400.. => format!("{}d", secs / 86_400),
        3_600.. => format!("{}h", secs / 3_600),
        _ => format!("{}m", secs / 60),
    }
}

/// What is known about one monitored host.
#[derive(Default)]
pub struct HostMon {
    pub last: Option<(Sample, Instant)>,
    pub cpu: Option<f32>,
    pub error: Option<String>,
    pub paused: bool,
    pub job: Option<Receiver<Result<String, String>>>,
    pub next: Option<Instant>,
}

impl HostMon {
    pub fn due(&self, now: Instant) -> bool {
        !self.paused && self.job.is_none() && self.next.is_none_or(|t| now >= t)
    }

    pub fn apply(&mut self, r: Result<String, String>, now: Instant) {
        self.job = None;
        self.next = Some(now + INTERVAL);
        match r.and_then(|out| parse_sample(&out).ok_or_else(|| "Could not read stats (Linux only)".to_string())) {
            Ok(s) => {
                self.cpu = self.fresh(now).and_then(|p| cpu_pct(p, &s));
                self.last = Some((s, now));
                self.error = None;
            }
            Err(e) => {
                self.paused = is_auth_error(&e);
                self.error = Some(e);
                self.last = None;
                self.cpu = None;
            }
        }
    }

    /// The last reading, unless it is too old to show as current.
    pub fn fresh(&self, now: Instant) -> Option<&Sample> {
        self.last.as_ref().filter(|(_, at)| now.saturating_duration_since(*at) <= STALE).map(|(s, _)| s)
    }

    pub fn recheck(&mut self) {
        self.paused = false;
        self.next = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "Welcome!\ncpu  100 0 100 700 100 0 0 0 0 0\nMemTotal: 1000 kB\nMemAvailable: 390 kB\nload 0.42 0.30 0.20 1/100 123\nup 90061.50 1000.00\ndisk /dev/sda1 100 78 22 78% /\n";
    const B: (&str, &str) = ("100 0 100 700 100", "200 0 200 900 100");

    #[test]
    fn parse() {
        let s = parse_sample(A).unwrap();
        assert_eq!((s.cpu_total, s.cpu_idle, s.disk_pct, s.uptime), (1000, 800, Some(78), 90061));
        assert_eq!((s.mem_pct, s.load1), (61.0, 0.42));
    }

    #[test]
    fn not_linux() {
        assert!(parse_sample("disk /dev/disk1 100 78 22 78% /\n").is_none());
    }

    #[test]
    fn cpu() {
        let a = parse_sample(A).unwrap();
        let b = parse_sample(&A.replace(B.0, B.1)).unwrap();
        assert_eq!(cpu_pct(&a, &b), Some(50.0));
        assert_eq!(cpu_pct(&b, &a), None); // counters going backwards = reboot
        assert_eq!(cpu_pct(&a, &a), None);
    }

    #[test]
    fn auth_errors() {
        assert!(is_auth_error("me@h: Permission denied (publickey,password)."));
        assert!(is_auth_error("Host key verification failed."));
        assert!(is_auth_error("Received disconnect: Too many authentication failures"));
        assert!(!is_auth_error("ssh: connect to host h port 22: Connection refused"));
    }

    #[test]
    fn uptime() {
        assert_eq!([fmt_uptime(90061), fmt_uptime(7200), fmt_uptime(300)], ["1d", "2h", "5m"]);
    }

    #[test]
    fn scheduling() {
        let t = Instant::now();
        let mut m = HostMon::default();
        assert!(m.due(t));
        m.apply(Err("Connection refused".into()), t);
        assert!(!m.due(t) && m.due(t + INTERVAL));
        m.apply(Err("Permission denied (password).".into()), t);
        assert!(m.paused && !m.due(t + INTERVAL));
        m.recheck();
        assert!(m.due(t));
        let (_tx, rx) = std::sync::mpsc::channel();
        m.job = Some(rx);
        assert!(!m.due(t));
    }

    #[test]
    fn stale_sample() {
        let t = Instant::now();
        let mut m = HostMon::default();
        m.apply(Ok(A.into()), t);
        assert!(m.fresh(t).is_some() && m.fresh(t + STALE * 2).is_none());
        m.apply(Ok(A.replace(B.0, B.1)), t + STALE * 2);
        assert_eq!(m.cpu, None); // no difference against old data
    }
}
