//! The Monitor screen: reads a few numbers from Linux hosts over ssh while the screen is shown.

use crate::app::App;
use crate::icons::Icon;
use crate::model::{Host, Protocol};
use crate::screens::{empty_state, page_header};
use crate::sftp::icon_btn;
use crate::ui::{AMBER, BG_CONTENT, BLUE, BORDER, CARD, GREEN, MUTED, RED, TEXT, submenu_item};
use eframe::egui::{self, Color32, Frame, Pos2, RichText, Sense, Stroke, Vec2};
use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

/// Every line it prints starts with a known word, so a login banner is simply skipped.
/// `df -l` leaves network filesystems out, so a dead NFS share cannot hang the check.
pub const SCRIPT: &str = r#"head -n 1 /proc/stat
grep -E '^(MemTotal|MemAvailable|SwapTotal|SwapFree):' /proc/meminfo
echo "load $(cat /proc/loadavg)"
echo "up $(cat /proc/uptime)"
echo "kernel $(uname -r)"
echo "cores $(grep -c '^processor' /proc/cpuinfo)"
( . /etc/os-release 2>/dev/null; echo "os $PRETTY_NAME" )
LC_ALL=C df -Pk / | tail -n +2 | sed 's/^/disk /'
LC_ALL=C df -Pkl 2>/dev/null | tail -n +2 | head -n 40 | sed 's/^/disk /'
grep -vE '^ *(lo|veth|br-|docker|virbr)' /proc/net/dev | sed -n 's/^ *\([^:|]*\):/net \1 /p' | head -n 20
"#;
/// Added to `SCRIPT` for a host whose details are open.
const DETAIL_SCRIPT: &str = r#"echo detail
LC_ALL=C ps -eo pid,pcpu,pmem,comm --sort=-pcpu 2>/dev/null | head -n 7 | tail -n +2 | sed 's/^ */proc /'
if command -v systemctl >/dev/null 2>&1 && f=$(systemctl --failed --no-legend --plain 2>/dev/null); then
echo "has systemd"
printf '%s\n' "$f" | sed '/^$/d;s/^/failed /' | head -n 30
fi
if d=$(timeout 10 docker ps -a --format '{{.Names}}|{{.Status}}' 2>/dev/null); then
echo "has docker"
printf '%s\n' "$d" | sed '/^$/d;s/^/ctr /' | head -n 50
fi
"#;
/// Who has been knocking in the last day. Added to the details only every `SEC_EVERY`.
/// Without these groups `journalctl` quietly shows nothing, which would read as "no attempts".
// shortcut: needs journald, and Nginx logs named *access.log in /var/log/nginx in the default format; past 8 s the SSH count is partial and the web part shows as unavailable
const SEC_SCRIPT: &str = r#"echo sec
case " $(id -nG) " in *" root "*|*" adm "*|*" wheel "*|*" systemd-journal "*)
if command -v journalctl >/dev/null 2>&1; then
echo "has ssh"
timeout 8 journalctl _COMM=sshd _COMM=sshd-session --since '24 hours ago' -n 200000 -o short --no-pager 2>/dev/null | awk '
{ ip = ""; for (i = 7; i <= NF; i++) if ($i == "port") ip = $(i-1) }
$6 == "Accepted" { ok[$9 " " ip]++; next }
($6 == "Failed" && $7 == "password") || ($6 == "Invalid" && $7 == "user") || ($6 == "Connection" && ($9 == "authenticating" || $9 == "invalid")) || ($6 == "Disconnected" && ($8 == "authenticating" || $8 == "invalid")) { if (!($5 in seen)) { seen[$5] = 1; n++; if (ip != "") from[ip]++ } }
END { print "sshfail", n+0; for (i in from) print "sship", from[i], i; for (i in ok) print "sshok", ok[i], i }
' | sort -k1,1 -k2,2nr | awk '++n[$1] <= 5'
fi;;
esac
set --
for f in /var/log/nginx/*access.log; do [ -r "$f" ] && set -- "$@" "$f.1" "$f"; done
if [ $# -gt 0 ]; then
tail -q -n 200000 "$@" 2>/dev/null | timeout 8 awk -v c="$(date -d '24 hours ago' +%Y%m%d%H%M%S)" '
{ split($4, t, /[[\/:]/); m = index("JanFebMarAprMayJunJulAugSepOctNovDec", t[3]); if (!m || $4 !~ /^\[[0-9]/) next
  known++; if (sprintf("%04d%02d%02d%02d%02d%02d", t[4], (m+2)/3, t[2], t[5], t[6], t[7]) < c) next }
$6 == "\"POST" && tolower($7) ~ /login|signin|sign-in/ { l++; lip[$1]++ }
$9 == "429" { r++; rip[$1]++ }
END { if (NR && !known) exit
  print "has web"; print "weblogin", l+0; print "web429", r+0
  for (i in lip) print "webloginip", lip[i], i; for (i in rip) print "web429ip", rip[i], i }
' | sort -k1,1 -k2,2nr | awk '++n[$1] <= 5'
fi
"#;
const SEC_EVERY: Duration = Duration::from_secs(300);
pub const INTERVAL: Duration = Duration::from_secs(10);
pub const STALE: Duration = Duration::from_secs(30);
/// CPU readings kept for the little graph: five minutes at `INTERVAL`.
const HISTORY: usize = 30;
const GRAPH_H: f32 = 12.0;
const TIMEOUT: Duration = Duration::from_secs(30);
/// Reading a day of logs takes longer than reading a few numbers.
const SEC_TIMEOUT: Duration = Duration::from_secs(60);

pub struct Sample {
    pub cpu_total: u64,
    pub cpu_idle: u64,
    pub mem_pct: f32,
    pub mem_used_kb: u64,
    pub mem_total_kb: u64,
    pub swap_used_kb: u64,
    pub swap_total_kb: u64,
    pub load: [f32; 3],
    pub uptime: u64,
    pub os: String,
    pub kernel: String,
    pub cores: u32,
    pub disks: Vec<Disk>,
    /// Whether the fields below were asked for.
    pub detail: bool,
    pub procs: Vec<Proc>,
    /// None when the host has no systemd.
    pub failed: Option<Vec<String>>,
    /// (name, status); None when Docker is missing or this user may not ask it.
    pub containers: Option<Vec<(String, String)>>,
    /// (interface, bytes received, bytes sent) since boot.
    pub net: Vec<(String, u64, u64)>,
}

pub struct Disk {
    pub mount: String,
    pub used_kb: u64,
    pub total_kb: u64,
    pub pct: u8,
}

pub struct Proc {
    pub pid: u32,
    pub cpu: f32,
    pub mem: f32,
    pub name: String,
}

fn parse_disk(w: &[&str]) -> Option<Disk> {
    let [dev, total, used, _, pct, mount @ ..] = w else { return None };
    let mount = mount.join(" ");
    // real disks only (snap images are always "100% full"), but always the root filesystem
    if mount != "/" && (!dev.starts_with("/dev/") || dev.starts_with("/dev/loop")) {
        return None;
    }
    Some(Disk { mount, used_kb: used.parse().ok()?, total_kb: total.parse().ok()?, pct: pct.strip_suffix('%')?.parse().ok()? })
}

fn parse_proc(w: &[&str]) -> Option<Proc> {
    let [pid, cpu, mem, name @ ..] = w else { return None };
    let name = name.join(" ");
    if name.is_empty() || name == "ps" {
        return None;
    }
    Some(Proc { pid: pid.parse().ok()?, cpu: cpu.parse().ok()?, mem: mem.parse().ok()?, name })
}

pub fn parse_sample(out: &str) -> Option<Sample> {
    let (mut cpu, mut total, mut avail, mut load, mut uptime) = (None, None, None, None, None);
    let (mut swap_total, mut swap_free, mut cores) = (0u64, 0u64, 0u32);
    let (mut os, mut kernel, mut detail) = (String::new(), String::new(), false);
    let (mut disks, mut procs, mut net) = (Vec::<Disk>::new(), Vec::new(), Vec::new());
    let (mut failed, mut containers) = (None::<Vec<String>>, None::<Vec<(String, String)>>);
    for line in out.lines() {
        let (key, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let w: Vec<&str> = rest.split_whitespace().collect();
        let first = w.first().copied().unwrap_or("");
        match key {
            "cpu" => {
                let n: Vec<u64> = w.iter().take(8).filter_map(|x| x.parse().ok()).collect();
                if n.len() >= 5 {
                    cpu = Some((n.iter().sum::<u64>(), n[3] + n[4]));
                }
            }
            "MemTotal:" => total = first.parse::<u64>().ok(),
            "MemAvailable:" => avail = first.parse::<u64>().ok(),
            "SwapTotal:" => swap_total = first.parse().unwrap_or(0),
            "SwapFree:" => swap_free = first.parse().unwrap_or(0),
            "load" => {
                let n: Vec<f32> = w.iter().take(3).filter_map(|x| x.parse().ok()).collect();
                load = <[f32; 3]>::try_from(n).ok();
            }
            "up" => uptime = first.parse::<f64>().ok().map(|x| x as u64),
            "os" => os = rest.trim().to_string(),
            "kernel" => kernel = rest.trim().to_string(),
            "cores" => cores = first.parse().unwrap_or(0),
            "disk" => {
                if let Some(d) = parse_disk(&w).filter(|d| disks.iter().all(|x| x.mount != d.mount)) {
                    disks.push(d);
                }
            }
            "detail" => detail = true,
            "proc" if procs.len() < 5 => procs.extend(parse_proc(&w)),
            "has" if first == "systemd" => failed = Some(Vec::new()),
            "has" if first == "docker" => containers = Some(Vec::new()),
            "failed" => {
                if let Some(f) = &mut failed {
                    f.push(first.to_string());
                }
            }
            "ctr" => {
                if let (Some(c), Some((name, status))) = (&mut containers, rest.split_once('|')) {
                    c.push((name.to_string(), status.to_string()));
                }
            }
            "net" if w.len() >= 10 => {
                if let (Ok(rx), Ok(tx)) = (w[1].parse::<u64>(), w[9].parse::<u64>()) {
                    net.push((first.to_string(), rx, tx));
                }
            }
            _ => {}
        }
    }
    let ((cpu_total, cpu_idle), mem_total_kb, avail) = (cpu?, total.filter(|t| *t > 0)?, avail?);
    let mem_used_kb = mem_total_kb.saturating_sub(avail);
    Some(Sample {
        cpu_total,
        cpu_idle,
        mem_pct: mem_used_kb as f32 * 100.0 / mem_total_kb as f32,
        mem_used_kb,
        mem_total_kb,
        swap_used_kb: swap_total.saturating_sub(swap_free),
        swap_total_kb: swap_total,
        load: load?,
        uptime: uptime?,
        os,
        kernel,
        cores,
        disks,
        detail,
        procs,
        failed,
        containers,
        net,
    })
}

/// Each part is None when the host would not let us read it.
pub struct Security {
    pub ssh: Option<SshSec>,
    pub web: Option<WebSec>,
}

#[derive(Default)]
pub struct SshSec {
    pub failed: u32,
    /// (rejected connections, address)
    pub ips: Vec<(u32, String)>,
    /// (successful logins, user, address)
    pub logins: Vec<(u32, String, String)>,
}

#[derive(Default)]
pub struct WebSec {
    pub logins: u32,
    pub login_ips: Vec<(u32, String)>,
    /// Requests answered with "429 Too Many Requests".
    pub limited: u32,
    pub limited_ips: Vec<(u32, String)>,
}

/// None when the output has no security part at all.
fn parse_security(out: &str) -> Option<Security> {
    let (mut asked, mut ssh, mut web) = (false, None::<SshSec>, None::<WebSec>);
    for line in out.lines() {
        let w: Vec<&str> = line.split_whitespace().collect();
        let n = w.get(1).and_then(|x| x.parse::<u32>().ok());
        match (w.as_slice(), n) {
            (["sec"], _) => asked = true,
            (["has", "ssh"], _) => ssh = Some(SshSec::default()),
            (["has", "web"], _) => web = Some(WebSec::default()),
            (["sshfail", _], Some(n)) => ssh.iter_mut().for_each(|s| s.failed = n),
            (["sship", _, ip], Some(n)) => ssh.iter_mut().for_each(|s| s.ips.push((n, ip.to_string()))),
            (["sshok", _, user, ip], Some(n)) => ssh.iter_mut().for_each(|s| s.logins.push((n, user.to_string(), ip.to_string()))),
            (["weblogin", _], Some(n)) => web.iter_mut().for_each(|s| s.logins = n),
            (["web429", _], Some(n)) => web.iter_mut().for_each(|s| s.limited = n),
            (["webloginip", _, ip], Some(n)) => web.iter_mut().for_each(|s| s.login_ips.push((n, ip.to_string()))),
            (["web429ip", _, ip], Some(n)) => web.iter_mut().for_each(|s| s.limited_ips.push((n, ip.to_string()))),
            _ => {}
        }
    }
    asked.then_some(Security { ssh, web })
}

pub fn cpu_pct(prev: &Sample, now: &Sample) -> Option<f32> {
    let total = now.cpu_total.checked_sub(prev.cpu_total).filter(|t| *t > 0)?;
    let idle = now.cpu_idle.checked_sub(prev.cpu_idle)?;
    Some(total.saturating_sub(idle) as f32 * 100.0 / total as f32)
}

fn net_rates(prev: &Sample, now: &Sample, elapsed: Duration) -> Vec<(String, f32, f32)> {
    let secs = elapsed.as_secs_f32();
    if secs <= 0.0 {
        return Vec::new();
    }
    now.net
        .iter()
        .filter_map(|(name, rx, tx)| {
            let (_, prx, ptx) = prev.net.iter().find(|p| p.0 == *name)?;
            Some((name.clone(), rx.checked_sub(*prx)? as f32 / secs, tx.checked_sub(*ptx)? as f32 / secs))
        })
        .collect()
}

/// Errors that trying again would only repeat (and could get this computer banned).
pub fn is_auth_error(e: &str) -> bool {
    ["Permission denied (", "Too many authentication failures", "Host key verification failed"].iter().any(|m| e.contains(m))
}

pub fn fmt_kb(kb: u64) -> String {
    match kb {
        1_073_741_824.. => format!("{:.1} TB", kb as f64 / 1_073_741_824.0),
        1_048_576.. => format!("{:.1} GB", kb as f64 / 1_048_576.0),
        1_024.. => format!("{} MB", kb / 1_024),
        _ => format!("{kb} KB"),
    }
}

/// Bytes received and sent since boot, over all interfaces.
fn traffic(s: &Sample) -> (u64, u64) {
    s.net.iter().fold((0, 0), |(rx, tx), n| (rx + n.1, tx + n.2))
}

#[derive(Debug, PartialEq)]
enum Level {
    Normal,
    High,
    Critical,
}

fn level(pct: f32) -> Level {
    match pct {
        90.0.. => Level::Critical,
        75.0.. => Level::High,
        _ => Level::Normal,
    }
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
    /// (interface, bytes per second in, out), from the last two readings.
    pub rates: Vec<(String, f32, f32)>,
    /// Recent CPU percentages, oldest first.
    pub history: VecDeque<f32>,
    /// The details are shown.
    pub open: bool,
    /// The last security reading and when it was taken.
    pub sec: Option<(Security, Instant)>,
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

    pub fn sec_due(&self, now: Instant) -> bool {
        self.open && self.sec.as_ref().is_none_or(|(_, at)| now.saturating_duration_since(*at) >= SEC_EVERY)
    }

    /// What the next check runs, and how long it may take.
    fn script(&self, now: Instant) -> (String, Duration) {
        let mut script = if self.open { format!("{SCRIPT}{DETAIL_SCRIPT}") } else { SCRIPT.to_string() };
        if !self.sec_due(now) {
            return (script, TIMEOUT);
        }
        script.insert_str(0, SEC_SCRIPT);
        (script, SEC_TIMEOUT)
    }

    pub fn apply(&mut self, r: Result<String, String>, now: Instant) {
        self.job = None;
        self.next = Some(now + INTERVAL);
        if let Some(sec) = r.as_ref().ok().and_then(|out| parse_security(out)) {
            self.sec = Some((sec, now));
        }
        match r.and_then(|out| parse_sample(&out).ok_or_else(|| "Could not read stats (Linux only)".to_string())) {
            Ok(s) => {
                if self.fresh(now).is_none() {
                    self.history.clear();
                }
                self.cpu = self.fresh(now).and_then(|p| cpu_pct(p, &s));
                if let Some(c) = self.cpu {
                    self.history.push_back(c);
                    if self.history.len() > HISTORY {
                        self.history.pop_front();
                    }
                }
                self.rates = match (self.fresh(now), &self.last) {
                    (Some(p), Some((_, at))) => net_rates(p, &s, now.saturating_duration_since(*at)),
                    _ => Vec::new(),
                };
                self.last = Some((s, now));
                self.error = None;
            }
            Err(e) => {
                self.paused = is_auth_error(&e);
                self.error = Some(e);
                self.last = None;
                self.cpu = None;
                self.rates.clear();
                self.history.clear();
                self.sec = None;
            }
        }
    }

    /// Takes in a result that finished at `done`; the screen may only pick it up much later.
    pub fn finish(&mut self, r: Result<String, String>, done: Instant, now: Instant) {
        if now.saturating_duration_since(done) > STALE && !r.as_ref().is_err_and(|e| is_auth_error(e)) {
            *self = Self { open: self.open, ..Self::default() };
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
        self.sec = None;
    }
}

fn columns_for(width: f32) -> usize {
    if width >= 900.0 { 2 } else { 1 }
}

fn muted(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.label(RichText::new(text.into()).size(12.0).color(MUTED()));
}

fn level_color(pct: f32, normal: Color32) -> Color32 {
    match level(pct) {
        Level::Critical => RED(),
        Level::High => AMBER(),
        Level::Normal => normal,
    }
}

fn bar(ui: &mut egui::Ui, pct: Option<f32>, width: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width.max(20.0), 6.0), Sense::hover());
    ui.painter().rect_filled(rect, 4, BORDER());
    if let Some(p) = pct {
        let mut fill = rect;
        fill.set_width(rect.width() * (p / 100.0).clamp(0.0, 1.0));
        ui.painter().rect_filled(fill, 4, level_color(p, BLUE()));
    }
}

/// CPU over the last few minutes, always on a 0 to 100 scale.
fn graph(ui: &mut egui::Ui, values: &VecDeque<f32>) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), GRAPH_H), Sense::hover());
    ui.painter().line_segment([rect.left_bottom(), rect.right_bottom()], Stroke::new(1.0, BORDER()));
    let step = rect.width() / (HISTORY - 1) as f32;
    let points: Vec<Pos2> = values
        .iter()
        .rev()
        .enumerate()
        .map(|(i, v)| Pos2::new(rect.right() - step * i as f32, rect.bottom() - rect.height() * (v / 100.0).clamp(0.0, 1.0)))
        .collect();
    ui.painter().line(points, Stroke::new(1.5, BLUE()));
}

/// One of the three boxes. `middle` is the bar or graph under the number.
fn tile(ui: &mut egui::Ui, name: &str, pct: Option<f32>, note: String, middle: impl FnOnce(&mut egui::Ui)) {
    Frame::new().fill(BG_CONTENT()).corner_radius(8).inner_margin(8).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 3.0;
        ui.horizontal(|ui| {
            muted(ui, name);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let value = pct.map_or("-".into(), |v| format!("{v:.0}%"));
                ui.label(RichText::new(value).size(16.0).strong().color(pct.map_or(MUTED(), |v| level_color(v, TEXT()))));
            });
        });
        ui.allocate_ui(Vec2::new(ui.available_width(), GRAPH_H), |ui| {
            ui.set_min_height(GRAPH_H);
            middle(ui);
        });
        ui.add(egui::Label::new(RichText::new(note).size(11.0).color(MUTED())).truncate());
    });
}

/// OS, the three boxes, disks and network: what every card shows.
fn summary(ui: &mut egui::Ui, s: Option<&Sample>, cpu: Option<f32>, history: &VecDeque<f32>, rates: &[(String, f32, f32)]) {
    if let Some(s) = s {
        let cores = (s.cores > 0).then(|| format!("{} core", s.cores)).unwrap_or_default();
        let facts = [s.os.clone(), s.kernel.clone(), cores, format!("up {}", fmt_uptime(s.uptime))];
        let facts = facts.into_iter().filter(|f| !f.is_empty()).collect::<Vec<_>>().join("  ·  ");
        ui.add(egui::Label::new(RichText::new(facts).size(11.5).color(MUTED())).truncate());
    }
    let sizes = |used: u64, total: u64| format!("{} of {}", fmt_kb(used), fmt_kb(total));
    let swap = s.filter(|s| s.swap_total_kb > 0).map(|s| s.swap_used_kb as f32 * 100.0 / s.swap_total_kb as f32);
    ui.columns(3, |col| {
        let load = s.map_or(String::new(), |s| format!("load {:.2} · {:.2} · {:.2}", s.load[0], s.load[1], s.load[2]));
        tile(&mut col[0], "CPU", cpu, load, |ui| graph(ui, history));
        let ram = s.map(|s| s.mem_pct);
        let note = s.map_or(String::new(), |s| sizes(s.mem_used_kb, s.mem_total_kb));
        tile(&mut col[1], "RAM", ram, note, |ui| bar(ui, ram, ui.available_width()));
        let note = s.map_or(String::new(), |s| if s.swap_total_kb > 0 { sizes(s.swap_used_kb, s.swap_total_kb) } else { "no swap".into() });
        tile(&mut col[2], "Swap", swap, note, |ui| bar(ui, swap, ui.available_width()));
    });
    let Some(s) = s else { return };
    for d in &s.disks {
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(Vec2::new(80.0, 14.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.set_min_width(80.0);
                ui.add(egui::Label::new(RichText::new(&d.mount).size(12.0)).truncate());
            });
            bar(ui, Some(f32::from(d.pct)), ui.available_width() - 170.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                muted(ui, format!("{} / {}", fmt_kb(d.used_kb), fmt_kb(d.total_kb)));
                ui.label(RichText::new(format!("{}%", d.pct)).size(12.0).color(level_color(f32::from(d.pct), TEXT())));
            });
        });
    }
    if s.net.is_empty() {
        return;
    }
    ui.horizontal(|ui| {
        let speed = |v: f32| format!("{}/s", fmt_kb((v / 1024.0) as u64));
        let now = (!rates.is_empty()).then(|| rates.iter().fold((0.0, 0.0), |(a, b), r| (a + r.1, b + r.2)));
        ui.label(RichText::new(format!("↓ {}", now.map_or("-".into(), |n| speed(n.0)))).size(12.0));
        ui.label(RichText::new(format!("↑ {}", now.map_or("-".into(), |n| speed(n.1)))).size(12.0));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let (rx, tx) = traffic(s);
            muted(ui, format!("since boot ↓ {} ↑ {}", fmt_kb(rx / 1024), fmt_kb(tx / 1024)));
        });
    });
}

fn details(ui: &mut egui::Ui, id: u64, s: &Sample, rates: &[(String, f32, f32)], sec: Option<&Security>) {
    let title = |ui: &mut egui::Ui, text: &str| {
        ui.add_space(10.0);
        ui.label(RichText::new(text).size(12.5).strong());
    };
    if !s.detail {
        ui.add_space(8.0);
        muted(ui, "Loading details…");
        return;
    }
    title(ui, "Top processes (CPU averaged since each one started)");
    egui::Grid::new(("mon-proc", id)).num_columns(4).spacing([18.0, 2.0]).show(ui, |ui| {
        for head in ["PID", "CPU", "RAM", "Name"] {
            muted(ui, head);
        }
        ui.end_row();
        for p in &s.procs {
            muted(ui, p.pid.to_string());
            muted(ui, format!("{:.1}%", p.cpu));
            muted(ui, format!("{:.1}%", p.mem));
            muted(ui, p.name.as_str());
            ui.end_row();
        }
    });
    title(ui, "Failed services");
    match &s.failed {
        None => muted(ui, "Not available (no systemd)"),
        Some(f) if f.is_empty() => muted(ui, "None"),
        Some(f) => {
            for unit in f {
                ui.label(RichText::new(unit).size(12.5).color(RED()));
            }
        }
    }
    title(ui, "Docker containers");
    match &s.containers {
        None => muted(ui, "Not available (not installed, or this user may not use it)"),
        Some(c) if c.is_empty() => muted(ui, "None"),
        Some(c) => {
            egui::Grid::new(("mon-ctr", id)).num_columns(2).spacing([18.0, 2.0]).show(ui, |ui| {
                for (name, status) in c {
                    muted(ui, name.as_str());
                    let color = if status.starts_with("Up") && !status.contains("unhealthy") { MUTED() } else { AMBER() };
                    ui.label(RichText::new(status).size(12.5).color(color));
                    ui.end_row();
                }
            });
        }
    }
    title(ui, "Network");
    if rates.is_empty() {
        muted(ui, "Measuring…");
    }
    egui::Grid::new(("mon-net", id)).num_columns(3).spacing([18.0, 2.0]).show(ui, |ui| {
        for (name, rx, tx) in rates {
            muted(ui, name.as_str());
            muted(ui, format!("in {}/s", fmt_kb((rx / 1024.0) as u64)));
            muted(ui, format!("out {}/s", fmt_kb((tx / 1024.0) as u64)));
            ui.end_row();
        }
    });
    title(ui, "Security (last 24 hours, read every 5 minutes)");
    security(ui, sec);
}

fn item(ui: &mut egui::Ui, text: String) {
    ui.horizontal(|ui| {
        ui.add_space(12.0);
        muted(ui, text);
    });
}

/// "address (count)" lines under a heading with the total.
fn counted(ui: &mut egui::Ui, what: &str, total: u32, ips: &[(u32, String)]) {
    let color = if total > 0 { TEXT() } else { MUTED() };
    ui.label(RichText::new(format!("{what}: {total}")).size(12.0).color(color));
    for (n, ip) in ips {
        item(ui, format!("{ip}  ×{n}"));
    }
}

fn security(ui: &mut egui::Ui, sec: Option<&Security>) {
    let Some(sec) = sec else {
        muted(ui, "Reading the logs…");
        return;
    };
    match &sec.ssh {
        None => muted(ui, "SSH: not available (needs journald, and root or the adm or systemd-journal group)"),
        Some(s) => {
            counted(ui, "Rejected SSH connections", s.failed, &s.ips);
            ui.label(RichText::new("Successful SSH logins").size(12.0));
            if s.logins.is_empty() {
                item(ui, "None".into());
            }
            for (n, user, ip) in &s.logins {
                item(ui, format!("{user} from {ip}  ×{n}"));
            }
        }
    }
    match &sec.web {
        None => muted(ui, "Web: not available (no readable Nginx log in the default place and format)"),
        Some(w) => {
            counted(ui, "Web login attempts (POST …login)", w.logins, &w.login_ips);
            counted(ui, "Blocked as too many requests (429)", w.limited, &w.limited_ips);
        }
    }
}

enum Act {
    Add(u64),
    Remove(u64),
    Recheck(u64),
    Details(u64),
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
            let n = columns_for(ui.available_width());
            ui.columns(n, |cols| {
                for (i, h) in shown.iter().enumerate() {
                    let ui = &mut cols[i % n];
                    let Some(m) = self.monitor.get(&h.id) else { continue };
                    let s = m.fresh(now);
                    let (status, color): (&str, Color32) = match (&m.error, s) {
                        (Some(_), _) => ("offline", RED()),
                        (None, Some(_)) => ("online", GREEN()),
                        (None, None) => ("checking…", MUTED()),
                    };
                    Frame::new().fill(CARD()).stroke(Stroke::new(1.0, BORDER())).corner_radius(10).inner_margin(10).show(ui, |ui| {
                        ui.set_width(ui.available_width().min(560.0));
                        ui.spacing_mut().item_spacing.y = 5.0;
                        ui.spacing_mut().interact_size.y = 26.0; // header row: as tall as the icon buttons, so the dot lines up
                        ui.horizontal(|ui| {
                            let (dot, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                            ui.painter().circle_filled(dot.center(), 4.0, color);
                            // buttons first, so a long host name is cut short instead of pushing them out
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if icon_btn(ui, Icon::Close, true, "Remove from Monitor").clicked() {
                                    act = Some(Act::Remove(h.id));
                                }
                                if icon_btn(ui, Icon::Sync, true, "Recheck").clicked() {
                                    act = Some(Act::Recheck(h.id));
                                }
                                let (icon, tip) = if m.open { (Icon::ChevUp, "Hide details") } else { (Icon::ChevDown, "Details") };
                                if icon_btn(ui, icon, true, tip).clicked() {
                                    act = Some(Act::Details(h.id));
                                }
                                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                    ui.label(RichText::new(status).size(11.5).color(color));
                                    ui.add(egui::Label::new(RichText::new(h.display_label()).size(13.5).strong()).truncate());
                                });
                            });
                        });
                        ui.spacing_mut().interact_size.y = 18.0;
                        if let Some(e) = &m.error {
                            let note = if m.paused { " (checks stopped, press Recheck)" } else { "" };
                            ui.label(RichText::new(format!("{e}{note}")).size(11.5).color(MUTED()));
                        } else {
                            summary(ui, s, s.and(m.cpu), &m.history, &m.rates);
                            if let (true, Some(s)) = (m.open, s) {
                                details(ui, h.id, s, &m.rates, m.sec.as_ref().map(|(x, _)| x));
                            }
                        }
                    });
                    ui.add_space(8.0);
                }
            });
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
            Some(Act::Details(id)) => {
                if let Some(m) = self.monitor.get_mut(&id) {
                    m.open = !m.open;
                    if m.open {
                        m.next = None; // fetch them now rather than at the next round
                    }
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
        let (script, timeout) = m.script(now);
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
            let r = crate::sftp::run_ssh_within(&cfg, &script, Some(timeout));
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
        assert_eq!((s.cpu_total, s.cpu_idle, s.uptime), (1000, 800, 90061));
        assert_eq!((s.mem_pct, s.load), (61.0, [0.42, 0.30, 0.20]));
        assert!(!s.detail && s.failed.is_none() && s.containers.is_none());
    }

    #[test]
    fn server_facts_and_swap() {
        let s = parse_sample(&format!("{A}SwapTotal: 2000 kB\nSwapFree: 1500 kB\nos Ubuntu 22.04 LTS\nkernel 5.15.0\ncores 4\n")).unwrap();
        assert_eq!((s.os.as_str(), s.kernel.as_str(), s.cores), ("Ubuntu 22.04 LTS", "5.15.0", 4));
        assert_eq!((s.mem_used_kb, s.mem_total_kb, s.swap_used_kb, s.swap_total_kb), (610, 1000, 500, 2000));
    }

    #[test]
    fn local_disks_without_repeats_or_snaps() {
        let more = "disk overlay 100 50 50 50% /var/lib/docker/x\ndisk /dev/loop1 10 10 0 100% /snap/core\ndisk /dev/sda1 100 78 22 78% /\ndisk /dev/sdb1 200 162 38 81% /mnt/my data\n";
        let s = parse_sample(&format!("{A}{more}")).unwrap();
        let got: Vec<_> = s.disks.iter().map(|d| (d.mount.as_str(), d.used_kb, d.total_kb, d.pct)).collect();
        assert_eq!(got, [("/", 78, 100, 78), ("/mnt/my data", 162, 200, 81)]);
    }

    #[test]
    fn details() {
        let more = "detail\nproc 1 0.0 0.1 ps\nproc 812 12.5 3.0 mysqld\nhas systemd\nfailed nginx.service loaded failed failed A web server\nhas docker\nctr web|Up 3 days\nnet eth0 1000 1 0 0 0 0 0 0 2000 1 0 0 0 0 0 0\n";
        let s = parse_sample(&format!("{A}{more}")).unwrap();
        assert!(s.detail);
        assert_eq!(s.procs.len(), 1); // our own `ps` is left out
        assert_eq!((s.procs[0].pid, s.procs[0].cpu, s.procs[0].mem, s.procs[0].name.as_str()), (812, 12.5, 3.0, "mysqld"));
        assert_eq!(s.failed, Some(vec!["nginx.service".to_string()]));
        assert_eq!(s.containers, Some(vec![("web".to_string(), "Up 3 days".to_string())]));
        assert_eq!(s.net, [("eth0".to_string(), 1000, 2000)]);
    }

    #[test]
    fn network_speed_is_bytes_per_second() {
        let t = Instant::now();
        let mut m = HostMon::default();
        let out = |rx: u64, tx: u64| format!("{A}net eth0 {rx} 0 0 0 0 0 0 0 {tx} 0\n");
        m.apply(Ok(out(1000, 2000)), t);
        assert!(m.rates.is_empty());
        m.apply(Ok(out(11_000, 2000)), t + INTERVAL);
        assert_eq!(m.rates, [("eth0".to_string(), 1000.0, 0.0)]);
    }

    #[test]
    fn cpu_history_is_short_and_restarts_after_a_gap() {
        let t = Instant::now();
        let mut m = HostMon::default();
        let out = |n: u64| A.replace(B.0, &format!("{} 0 0 {} 0", n * 100, n * 300));
        for n in 1..=40 {
            m.apply(Ok(out(n)), t + INTERVAL * n as u32);
        }
        assert_eq!((m.history.len(), m.history.back()), (HISTORY, Some(&25.0)));
        m.apply(Err("Connection refused".into()), t + INTERVAL * 41);
        assert!(m.history.is_empty());
        m.apply(Ok(out(42)), t);
        m.apply(Ok(out(43)), t + INTERVAL);
        m.apply(Ok(out(44)), t + STALE * 3);
        assert!(m.history.is_empty()); // a line across the gap would invent the minutes in between
    }

    #[test]
    fn traffic_adds_up_the_interfaces() {
        let s = parse_sample(&format!("{A}net eth0 1000 0 0 0 0 0 0 0 20 0\nnet eth1 500 0 0 0 0 0 0 0 5 0\n")).unwrap();
        assert_eq!(traffic(&s), (1500, 25));
        assert_eq!(fmt_kb(1_610_612_736), "1.5 TB");
    }

    #[test]
    fn fuller_means_louder() {
        assert_eq!([level(10.0), level(75.0), level(90.0)], [Level::Normal, Level::High, Level::Critical]);
    }

    #[test]
    fn two_columns_only_when_both_fit() {
        assert_eq!([columns_for(500.0), columns_for(899.0), columns_for(900.0), columns_for(2000.0)], [1, 1, 2, 2]);
    }

    #[test]
    fn sizes() {
        assert_eq!([fmt_kb(512), fmt_kb(40 * 1024), fmt_kb(3_984_589)], ["512 KB", "40 MB", "3.8 GB"]);
    }

    #[test]
    fn details_stay_open_when_an_old_result_is_dropped() {
        let t = Instant::now();
        let mut m = HostMon { open: true, ..Default::default() };
        m.finish(Ok(A.into()), t, t + STALE * 2);
        assert!(m.open);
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

    #[test]
    fn security_lines() {
        assert!(parse_security(A).is_none());
        let none = parse_security(&format!("{A}sec\n")).unwrap();
        assert!(none.ssh.is_none() && none.web.is_none());
        let out = "sec\nhas ssh\nsshfail 7\nsship 5 1.2.3.4\nsshok 2 root 9.9.9.9\nhas web\nweblogin 3\nwebloginip 3 5.5.5.5\nweb429 1\nweb429ip 1 5.5.5.5\n";
        let s = parse_security(out).unwrap();
        let ssh = s.ssh.unwrap();
        assert_eq!((ssh.failed, ssh.ips, ssh.logins), (7, vec![(5, "1.2.3.4".to_string())], vec![(2, "root".to_string(), "9.9.9.9".to_string())]));
        let web = s.web.unwrap();
        assert_eq!((web.logins, web.limited, web.login_ips.len(), web.limited_ips.len()), (3, 1, 1, 1));
    }

    #[test]
    fn security_is_read_rarely_and_only_with_details_open() {
        let t = Instant::now();
        let mut m = HostMon::default();
        assert!(!m.sec_due(t));
        m.open = true;
        assert!(m.sec_due(t));
        m.apply(Ok(format!("{A}sec\n")), t);
        assert!(!m.sec_due(t + INTERVAL) && m.sec_due(t + SEC_EVERY));
        m.apply(Ok(A.into()), t + INTERVAL); // an ordinary round keeps what was read
        assert!(m.sec.is_some());
        m.recheck();
        assert!(m.sec_due(t));
    }

    #[test]
    fn logs_are_read_before_the_numbers() {
        // the numbers are timed when the check ends, so nothing slow may follow them
        let t = Instant::now();
        let m = HostMon { open: true, ..Default::default() };
        let (script, timeout) = m.script(t);
        assert!(script.starts_with(SEC_SCRIPT) && script.ends_with(DETAIL_SCRIPT) && timeout == SEC_TIMEOUT);
        assert_eq!(HostMon::default().script(t), (SCRIPT.to_string(), TIMEOUT));
    }

    /// Runs the real script with stand-in tools, since the counting happens in shell and awk.
    #[cfg(unix)]
    fn run_security(groups: &str, logs: &[(&str, &str)]) -> Security {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("sshtup-sec-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        std::fs::create_dir_all(&dir).unwrap();
        let journal = "Dec 08 10:00:00 h sshd[11]: Invalid user admin from 1.2.3.4 port 5\n\
            Dec 08 10:00:01 h sshd[11]: Failed password for invalid user admin from 1.2.3.4 port 5 ssh2\n\
            Dec 08 10:00:02 h sshd[12]: Connection closed by authenticating user root 1.2.3.4 port 6 [preauth]\n\
            Dec 08 10:00:03 h sshd-session[13]: Failed password for invalid user x from 6.6.6.6 port 1 from 2.2.2.2 port 7 ssh2\n\
            Dec 08 10:00:03 h sshd[15]: Disconnected from authenticating user root 2.2.2.2 port 9 [preauth]\n\
            Dec 08 10:00:04 h sshd[14]: Accepted publickey for toni from 9.9.9.9 port 8 ssh2\n";
        let tools = [("id", format!("echo '{groups}'")), ("date", "echo 20261207100000".into()), ("timeout", "shift; exec \"$@\"".into()), ("journalctl", format!("cat <<'END'\n{journal}END"))];
        for (name, body) in tools {
            std::fs::write(dir.join(name), format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        for (name, text) in logs {
            std::fs::write(dir.join(name), text).unwrap();
        }
        let script = SEC_SCRIPT.replace("/var/log/nginx", dir.to_str().unwrap());
        let path = format!("{}:/usr/bin:/bin", dir.display());
        let out = std::process::Command::new("/bin/sh").arg("-c").arg(script).env("PATH", path).output().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(out.status.success());
        parse_security(&String::from_utf8_lossy(&out.stdout)).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn security_script_counts_the_last_day() {
        let hit = |ip: &str, day: &str, req: &str, status: u16| format!("{ip} - - [{day}/Dec/2026:12:00:00 +0700] \"{req} HTTP/1.1\" {status} 10 \"-\" \"curl\"\n");
        let log = [hit("5.5.5.5", "08", "POST /api/Login", 401), hit("5.5.5.5", "08", "POST /api/login", 429), hit("5.5.5.5", "01", "POST /login", 429), hit("7.7.7.7", "08", "GET /login", 200)].concat();
        let api = hit("8.8.8.8", "08", "POST /signin", 401);
        let s = run_security("toni adm", &[("access.log", &log), ("api.access.log", &api)]); // sites often log to their own file
        let ssh = s.ssh.unwrap();
        assert_eq!(ssh.failed, 4); // one per connection, however many lines it wrote
        assert_eq!(ssh.ips, [(2, "1.2.3.4".to_string()), (2, "2.2.2.2".to_string())]); // a user name cannot fake the address
        assert_eq!(ssh.logins, [(1, "toni".to_string(), "9.9.9.9".to_string())]);
        let web = s.web.unwrap();
        assert_eq!((web.logins, web.login_ips, web.limited), (3, vec![(2, "5.5.5.5".to_string()), (1, "8.8.8.8".to_string())], 1));
    }

    #[cfg(unix)]
    #[test]
    fn security_script_says_unavailable_rather_than_zero() {
        let s = run_security("toni sudo", &[]);
        assert!(s.ssh.is_none() && s.web.is_none());
        assert!(run_security("toni", &[("access.log", "{\"not\":\"the default format\"}\n")]).web.is_none());
        assert_eq!(run_security("toni", &[("access.log", "")]).web.unwrap().logins, 0);
    }
}
