//! The Monitor screen: reads a few numbers from Linux hosts over ssh while the screen is shown.

use crate::app::App;
use crate::model::{Host, Protocol};
use crate::screens::{empty_state, page_header};
use crate::ui::{AMBER, BORDER, CARD, GREEN, MUTED, RED, flat_button, submenu_item};
use eframe::egui::{self, Color32, Frame, RichText, Stroke};
use std::sync::mpsc::{Receiver, TryRecvError};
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
const TIMEOUT: Duration = Duration::from_secs(30);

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
    /// A running check; it sends its result with the time it finished.
    pub job: Option<Receiver<(Result<String, String>, Instant)>>,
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

    /// Takes in a result that finished at `done`; the screen may only pick it up much later.
    pub fn finish(&mut self, r: Result<String, String>, done: Instant, now: Instant) {
        if now.saturating_duration_since(done) > STALE && !r.as_ref().is_err_and(|e| is_auth_error(e)) {
            *self = Self::default();
        } else {
            self.apply(r, done);
        }
    }

    /// The app itself will not connect to this host: show why and wait for Recheck.
    pub fn refuse(&mut self, why: String, now: Instant) {
        self.apply(Err(why), now);
        self.paused = true;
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

fn metric(ui: &mut egui::Ui, name: &str, value: Option<f32>) {
    let (text, color) = match value {
        Some(v) if v >= 90.0 => (format!("{name} {v:.0}%"), RED()),
        Some(v) if v >= 75.0 => (format!("{name} {v:.0}%"), AMBER()),
        Some(v) => (format!("{name} {v:.0}%"), MUTED()),
        None => (format!("{name} -"), MUTED()),
    };
    ui.label(RichText::new(text).size(12.5).color(color));
}

enum Act {
    Add(u64),
    Remove(u64),
    Recheck(u64),
}

impl App {
    /// Drawing this screen is what drives the checks, so they stop as soon as it is not shown.
    pub fn screen_monitor(&mut self, ui: &mut egui::Ui) {
        let mut act = None;
        let usable = |h: &&Host| h.protocol == Protocol::Ssh && self.in_vault("host", h.id);
        let watched = &self.vault.settings.monitored;
        let shown: Vec<Host> = watched.iter().filter_map(|id| self.vault.hosts.iter().find(|h| h.id == *id)).filter(usable).cloned().collect();
        let others: Vec<(u64, String)> = self.vault.hosts.iter().filter(usable).filter(|h| !watched.contains(&h.id)).map(|h| (h.id, h.display_label())).collect();

        page_header(ui, "Monitor", |ui| {
            ui.add_enabled_ui(!others.is_empty(), |ui| {
                ui.menu_button("+ Add host", |ui| {
                    ui.set_min_width(180.0);
                    egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                        for (id, label) in &others {
                            if submenu_item(ui, label).clicked() {
                                act = Some(Act::Add(*id));
                                ui.close();
                            }
                        }
                    });
                });
            });
        });
        if shown.is_empty() {
            empty_state(ui, "No hosts monitored", "Add a Linux host to see its CPU, memory and disk while this screen is open.");
        }

        let now = Instant::now();
        for h in &shown {
            self.monitor_tick(h, now, ui.ctx());
        }

        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            let w = ui.available_width().min(760.0) - 30.0;
            for h in &shown {
                let Some(m) = self.monitor.get(&h.id) else { continue };
                let s = m.fresh(now);
                let (status, color): (&str, Color32) = match (&m.error, s) {
                    (Some(_), _) => ("offline", RED()),
                    (None, Some(_)) => ("online", GREEN()),
                    (None, None) => ("checking…", MUTED()),
                };
                Frame::new().fill(CARD()).stroke(Stroke::new(1.0, BORDER())).corner_radius(10).inner_margin(14).show(ui, |ui| {
                    ui.set_width(w);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(h.display_label()).size(14.0).strong());
                        ui.label(RichText::new(status).size(12.5).color(color));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if flat_button(ui, "Remove").clicked() {
                                act = Some(Act::Remove(h.id));
                            }
                            if flat_button(ui, "Recheck").clicked() {
                                act = Some(Act::Recheck(h.id));
                            }
                        });
                    });
                    if let Some(e) = &m.error {
                        let note = if m.paused { " (checks stopped, press Recheck)" } else { "" };
                        ui.label(RichText::new(format!("{e}{note}")).size(12.0).color(MUTED()));
                    } else {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 18.0;
                            metric(ui, "CPU", s.and(m.cpu));
                            metric(ui, "RAM", s.map(|s| s.mem_pct));
                            metric(ui, "Disk /", s.and_then(|s| s.disk_pct).map(f32::from));
                            let load = s.map_or("-".into(), |s| format!("{:.2}", s.load1));
                            let up = s.map_or("-".into(), |s| fmt_uptime(s.uptime));
                            ui.label(RichText::new(format!("Load {load}")).size(12.5).color(MUTED()));
                            ui.label(RichText::new(format!("Up {up}")).size(12.5).color(MUTED()));
                        });
                    }
                });
                ui.add_space(8.0);
            }
        });

        match act {
            Some(Act::Add(id)) => {
                self.vault.settings.monitored.push(id);
                self.dirty = true;
            }
            Some(Act::Remove(id)) => {
                self.vault.settings.monitored.retain(|x| *x != id);
                self.monitor.remove(&id);
                self.dirty = true;
            }
            Some(Act::Recheck(id)) => {
                if let Some(m) = self.monitor.get_mut(&id) {
                    m.recheck();
                }
            }
            None => {}
        }
        ui.ctx().request_repaint_after(Duration::from_secs(1));
    }

    /// Takes in a finished check of this host and starts the next one when it is time.
    fn monitor_tick(&mut self, h: &Host, now: Instant, ctx: &egui::Context) {
        let m = self.monitor.entry(h.id).or_default();
        if let Some(rx) = &m.job {
            match rx.try_recv() {
                Ok((r, done)) => m.finish(r, done, now),
                Err(TryRecvError::Disconnected) => m.apply(Err("Check failed".into()), now),
                Err(TryRecvError::Empty) => {}
            }
        }
        if self.demo || !m.due(now) {
            return;
        }
        crate::model::tighten_known_hosts();
        if let Some(why) = self.connection_problem(h) {
            if let Some(m) = self.monitor.get_mut(&h.id) {
                m.refuse(why, now);
            }
            return;
        }
        let mut cfg = self.sftp_cfg(h);
        cfg.batch_if_no_secret();
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = crate::sftp::run_ssh_within(&cfg, SCRIPT, Some(TIMEOUT));
            let _ = tx.send((r, Instant::now()));
            ctx.request_repaint();
        });
        if let Some(m) = self.monitor.get_mut(&h.id) {
            m.job = Some(rx);
        }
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
    fn a_result_that_waited_too_long_is_dropped() {
        let t = Instant::now();
        let mut m = HostMon::default();
        m.finish(Ok(A.into()), t, t + STALE * 2);
        assert!(m.last.is_none() && m.error.is_none() && m.due(t + STALE * 2));
        m.finish(Err("Permission denied (password).".into()), t, t + STALE * 2);
        assert!(m.paused); // a refused login still counts, however old
    }

    #[test]
    fn refused_host_stays_paused() {
        let mut m = HostMon::default();
        m.refuse("bad key".into(), Instant::now());
        assert!(m.paused && m.error.as_deref() == Some("bad key"));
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
