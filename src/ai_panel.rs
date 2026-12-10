//! The AI assistant: its page in Settings and the panel beside the terminal.

use crate::ai::{self, AiFormat, Delta, Job, Msg, PRESETS};
use crate::ai_guard;
use crate::app::App;
use crate::model::AiMode;
use crate::sftp::RunResult;
use crate::vaultcrypt::{LogKey, LogSink};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrd};
use std::sync::{Arc, Mutex};
use crate::ui::{field_label, flat_button, input_box, section_title, submenu_item, text_field_ex, GREEN, MUTED, RED};
use eframe::egui::{self, RichText};
use std::sync::mpsc::{Receiver, TryRecvError};

/// What the Settings page is waiting for.
#[derive(Default)]
pub struct SettingsState {
    test: Option<Job>,
    test_text: String,
    /// The test's outcome: the reply or the error, and whether it worked.
    test_out: Option<(String, bool)>,
    models: Option<Receiver<Result<Vec<String>, String>>>,
    model_list: Vec<String>,
    models_err: Option<String>,
    /// A switch to Ask or DWYOR waiting for the person to confirm.
    confirm_mode: Option<(Option<u64>, AiMode)>,
    /// What is typed in the host search of "What the assistant may do".
    host_search: String,
}

fn note(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(11.5).color(MUTED()));
}

impl App {
    pub fn settings_ai(&mut self, ui: &mut egui::Ui) {
        section_title(ui, "AI ASSISTANT");
        note(ui, "Ask about the server from a panel beside the terminal. Suggested commands are typed into the terminal only when you press Insert, and never run until you press Enter.");
        ui.add_space(8.0);
        let before = self.vault.settings.ai.clone();
        let st = &mut self.ai_settings;
        let cfg = &mut self.vault.settings.ai;

        field_label(ui, "Provider", false);
        let shown = if cfg.provider.is_empty() { "Off" } else { cfg.provider.as_str() };
        egui::ComboBox::from_id_salt("ai-provider").width(260.0).selected_text(RichText::new(shown).size(12.5)).show_ui(ui, |ui| {
            if ui.selectable_label(cfg.provider.is_empty(), "Off").clicked() {
                cfg.provider.clear();
            }
            for p in PRESETS {
                if ui.selectable_label(cfg.provider == p.name, p.name).clicked() && cfg.provider != p.name {
                    ai::choose_provider(cfg, p.name);
                    st.model_list.clear();
                }
            }
        });
        if cfg.provider.is_empty() {
            return;
        }
        ui.add_space(6.0);
        let custom = cfg.provider == "Custom";
        if custom {
            field_label(ui, "API format", false);
            ui.horizontal(|ui| {
                ui.selectable_value(&mut cfg.format, AiFormat::OpenAi, "OpenAI-compatible");
                ui.selectable_value(&mut cfg.format, AiFormat::Anthropic, "Anthropic");
            });
            ui.add_space(4.0);
            let err = if cfg.base_url.trim().is_empty() { None } else { ai::check_base_url(&cfg.base_url).err() };
            text_field_ex(ui, "Base URL", true, err.as_deref(), None, &mut cfg.base_url, "https://…/v1", false);
        } else {
            field_label(ui, "Base URL", false);
            ui.horizontal(|ui| {
                ui.label(RichText::new(&cfg.base_url).size(12.5).monospace());
                if ui.link(RichText::new("Edit").size(12.0)).clicked() {
                    cfg.provider = "Custom".into();
                }
            });
            ui.add_space(4.0);
        }
        if ai::needs_key(cfg) {
            text_field_ex(ui, "API key", false, None, None, &mut cfg.api_key, "Paste the key", true);
            note(ui, "Stored in this computer's vault, encrypted when a master password is set. Never synced.");
            ui.add_space(4.0);
        }
        field_label(ui, "Model", true);
        ui.horizontal(|ui| {
            ui.set_max_width(520.0);
            let w = (ui.available_width() - 120.0).max(160.0);
            ui.allocate_ui(egui::vec2(w, 34.0), |ui| input_box(ui, egui::Id::new("ai-model"), &mut cfg.model, "Model name", None, false, false));
            if st.models.is_none() && flat_button(ui, "Load models").clicked() {
                let (tx, rx) = std::sync::mpsc::channel();
                let c = cfg.clone();
                let ctx = ui.ctx().clone();
                std::thread::spawn(move || {
                    let _ = tx.send(ai::fetch_models(&c));
                    ctx.request_repaint();
                });
                st.models = Some(rx);
                st.models_err = None;
            }
            if st.models.is_some() {
                ui.spinner();
            }
        });
        if let Some(rx) = &st.models {
            match rx.try_recv() {
                Ok(Ok(list)) => (st.model_list, st.models) = (list, None),
                Ok(Err(e)) => (st.models_err, st.models) = (Some(e), None),
                Err(TryRecvError::Disconnected) => st.models = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        if let Some(e) = &st.models_err {
            ui.label(RichText::new(e).size(11.5).color(RED()));
        }
        if !st.model_list.is_empty() {
            egui::ComboBox::from_id_salt("ai-models").width(260.0).height(320.0).selected_text(RichText::new("Choose a model").size(12.5)).show_ui(ui, |ui| {
                for m in &st.model_list {
                    if ui.selectable_label(cfg.model == *m, m).clicked() {
                        cfg.model = m.clone();
                    }
                }
            });
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if st.test.is_none() && flat_button(ui, "Test").clicked() {
                st.test = Some(ai::start_chat(cfg, vec![Msg { user: true, text: "Reply with OK.".into() }], Some(ui.ctx().clone()), ai::SYSTEM));
                st.test_text.clear();
                st.test_out = None;
            }
            if st.test.is_some() {
                ui.spinner();
                ui.label(RichText::new("Waiting for the provider…").size(12.0).color(MUTED()));
            }
        });
        if let Some(job) = &st.test {
            loop {
                match job.rx.try_recv() {
                    Ok(Delta::Text(t)) => st.test_text.push_str(&t),
                    Ok(Delta::Done) => {
                        st.test_out = Some((format!("Works. The model said: {}", st.test_text.trim().chars().take(80).collect::<String>()), true));
                        break;
                    }
                    Ok(Delta::Error(e)) => {
                        st.test_out = Some((e, false));
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        st.test_out.get_or_insert(("No answer".into(), false));
                        break;
                    }
                }
            }
            if st.test_out.is_some() {
                st.test = None;
            }
        }
        if let Some((m, ok)) = &st.test_out {
            ui.label(RichText::new(m).size(12.0).color(if *ok { GREEN() } else { RED() }));
        }

        ui.add_space(14.0);
        section_title(ui, "WHAT THE ASSISTANT MAY DO");
        note(ui, "Suggest only shows commands. Ask runs one after you click Run. DWYOR (do what you ought to run) runs harmless ones by itself and asks before destructive ones. sudo is always refused. Kept on this computer only. The mode of the host you are working on can also be changed in the assistant panel.");
        ui.add_space(4.0);
        let label_of = |m: AiMode| match m {
            AiMode::Off => "Off",
            AiMode::Suggest => "Suggest",
            AiMode::Ask => "Ask",
            AiMode::Dwyor => "DWYOR",
        };
        let mut change: Option<(Option<u64>, AiMode)> = None;
        let mut rows: Vec<(Option<u64>, String)> = vec![(None, "Local terminal".into())];
        rows.extend(self.vault.hosts.iter().map(|h| (Some(h.id), h.display_label())));
        let default = self.vault.settings.ai_default_mode;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Hosts without their own mode").size(12.5));
            egui::ComboBox::from_id_salt("ai-default-mode").selected_text(label_of(default)).show_ui(ui, |ui| {
                // DWYOR is chosen per host, never as the default
                for m in [AiMode::Off, AiMode::Suggest, AiMode::Ask] {
                    if ui.selectable_label(default == m, label_of(m)).clicked() && default != m {
                        self.vault.settings.ai_default_mode = m;
                        self.dirty = true;
                    }
                }
            });
        });
        ui.add_space(6.0);
        ui.add(egui::TextEdit::singleline(&mut st.host_search).hint_text("Find a host to give it its own mode").desired_width(f32::INFINITY));
        let settings = &self.vault.settings;
        let (shown, more) = visible_rows(&rows, &|h| crate::ai_guard::has_own_mode(settings, h), &st.host_search, 12);
        if shown.is_empty() {
            let msg = if st.host_search.trim().is_empty() { "No host has its own mode yet, so all follow the setting above." } else { "No host matches." };
            ui.label(RichText::new(msg).size(12.0).color(MUTED()));
        } else if st.host_search.trim().is_empty() {
            ui.label(RichText::new(format!("Hosts with their own mode ({})", shown.len())).size(12.0).color(MUTED()));
        }
        let mut reset: Option<Option<u64>> = None;
        for i in shown {
            let (host, label) = &rows[i];
            let cur = crate::ai_guard::mode_for(&self.vault.settings, *host);
            let own = crate::ai_guard::has_own_mode(&self.vault.settings, *host);
            ui.horizontal(|ui| {
                ui.label(RichText::new(label).size(12.5));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    egui::ComboBox::from_id_salt(("ai-mode", host.unwrap_or(0))).selected_text(label_of(cur)).show_ui(ui, |ui| {
                        for m in [AiMode::Off, AiMode::Suggest, AiMode::Ask, AiMode::Dwyor] {
                            if ui.selectable_label(cur == m, label_of(m)).clicked() && cur != m {
                                change = Some((*host, m));
                            }
                        }
                    });
                    if own && ui.add(egui::Button::new(RichText::new("Use default").size(11.5)).frame(false)).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        reset = Some(*host);
                    }
                });
            });
        }
        if more > 0 {
            ui.label(RichText::new(format!("{more} more match. Type more to narrow it down.")).size(12.0).color(MUTED()));
        }
        if let Some(host) = reset {
            crate::ai_guard::clear_mode(&mut self.vault.settings, host);
            self.dirty = true;
        }
        if let Some((host, m)) = change {
            if matches!(m, AiMode::Ask | AiMode::Dwyor) {
                st.confirm_mode = Some((host, m));
            } else {
                crate::ai_guard::set_mode(&mut self.vault.settings, host, m);
                self.dirty = true;
            }
        }
        if let Some((host, m)) = st.confirm_mode {
            ui.add_space(6.0);
            ui.label(RichText::new(format!("{} lets the assistant run commands on this {}. Rules reduce the risk but cannot remove it: a command can still change or delete what your login may. A dedicated user without sudo is the safest way. What commands print is sent to your provider.", label_of(m), if host.is_none() { "computer" } else { "host" })).size(12.0).color(crate::ui::AMBER()));
            ui.horizontal(|ui| {
                if crate::ui::primary_button(ui, &format!("Turn on {}", label_of(m))).clicked() {
                    crate::ai_guard::set_mode(&mut self.vault.settings, host, m);
                    self.dirty = true;
                    st.confirm_mode = None;
                }
                if flat_button(ui, "Cancel").clicked() {
                    st.confirm_mode = None;
                }
            });
        }
        if self.vault.settings.ai != before {
            self.dirty = true;
        }
    }
}

/// The conversation in one terminal tab. Gone when the tab closes; dropping it stops a running reply.
/// Closing the panel only hides it: the chat, and any reply or command in progress, carry on.
#[derive(Default)]
pub struct Chat {
    /// Whether the panel is on screen.
    pub shown: bool,
    /// Panel width the person dragged it to; None until then.
    pub width: Option<f32>,
    pub msgs: Vec<Msg>,
    pub input: String,
    /// Terminal text to send with the next question, shown (and editable) first.
    pub attach: Option<String>,
    job: Option<Job>,
    /// The reply as it streams in.
    reply: String,
    /// The question being answered, put back if the provider fails.
    pending: Option<(String, Option<String>)>,
    error: Option<String>,
    /// The "text leaves this computer" notice is showing.
    confirm: bool,
    /// What the panel may do on this host; set every frame from the settings.
    mode: AiMode,
    /// The host of the terminal in focus now, and the one the running task started on (None = Local).
    host_now: Option<u64>,
    task_host: Option<Option<u64>>,
    agent: AgentState,
    /// A switch to Ask or DWYOR waiting for the person to confirm.
    confirm_mode: Option<AiMode>,
    /// "New chat" waiting for the person to confirm.
    confirm_clear: bool,
    /// How tall the box at the bottom was last frame, so the messages take exactly the rest.
    composer_h: f32,
    /// Which attach button filled `attach`: Some(true) the last lines, Some(false) the selection.
    attach_recent: Option<bool>,
    /// Something to tell the person that is not a model reply (the step limit, a stopped command).
    note: Option<String>,
    /// This task's log file, made when the first command runs.
    log: Arc<Mutex<Option<LogSink>>>,
}

/// Where an agent task stands: commands sent back so far, a command waiting for a click, and one running.
#[derive(Default)]
struct AgentState {
    steps: u32,
    pending: Option<(String, String)>,
    running: Option<Running>,
}

struct Running {
    cmd: String,
    rx: std::sync::mpsc::Receiver<Result<RunResult, String>>,
    stop: Arc<AtomicBool>,
}

/// Starts a command and hands back where its result will arrive. It logs the command itself.
pub type Runner<'a> = &'a dyn Fn(String, Arc<AtomicBool>, Arc<Mutex<Option<LogSink>>>) -> std::sync::mpsc::Receiver<Result<RunResult, String>>;

pub const MAX_STEPS: u32 = 15;

/// What to do with a model reply that has finished.
#[derive(Debug, PartialEq)]
pub enum Next {
    Done,
    Run(String),
    /// A command to show with Run and Skip, and why it needs a click (empty when every command does).
    Ask(String, String),
    /// Say this to the model and let it answer.
    Tell(String),
    /// End the task and show this to the person.
    Stop(String),
}

pub fn next(mode: AiMode, steps: u32, reply: &str) -> Next {
    if !matches!(mode, AiMode::Ask | AiMode::Dwyor) {
        return Next::Done;
    }
    let told = match ai_guard::run_block(reply) {
        Ok(None) => return Next::Done,
        Err(e) => e,
        Ok(Some(cmd)) => {
            let v = ai_guard::check(&cmd);
            match ai_guard::decide(mode, &v) {
                _ if steps >= MAX_STEPS => String::new(),
                ai_guard::Decision::Run => return Next::Run(cmd),
                ai_guard::Decision::AskUser => return Next::Ask(cmd, if let ai_guard::Verdict::Approve(w) = v { w } else { String::new() }),
                ai_guard::Decision::Refuse => match v {
                    ai_guard::Verdict::Refused(w) => format!("Command refused: {w}. Nothing was run."),
                    _ => String::new(),
                },
            }
        }
    };
    // the limit ends the task: telling the model would only invite another command
    if steps >= MAX_STEPS {
        return Next::Stop(format!("Stopped after {MAX_STEPS} commands (the limit). Send a message to go on."));
    }
    Next::Tell(told)
}

/// Writes one finished command to this task's log, in the same form (and encryption) as session logs.
pub fn log_run(sink: &Mutex<Option<LogSink>>, title: &str, key: Option<&LogKey>, cmd: &str, res: &Result<RunResult, String>) {
    let Ok(mut g) = sink.lock() else { return };
    if g.is_none() {
        let dir = crate::model::data_dir().join("logs");
        let _ = std::fs::create_dir_all(&dir);
        let safe: String = title.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
        let mut p = dir.join(format!("{}__AI-agent-{}.log", crate::model::now_secs(), safe));
        let mut n = 2;
        while p.exists() {
            p = dir.join(format!("{}__AI-agent-{}-{}.log", crate::model::now_secs(), safe, n));
            n += 1;
        }
        *g = LogSink::create(&p, key);
    }
    let Some(s) = g.as_mut() else { return };
    let text = match res {
        Ok(r) => format!("$ {cmd}\n{}\n[{}]\n\n", ai_guard::shorten(&ai_guard::mask_secrets(&r.out), 20_000), if r.timed_out { "stopped after the time limit".to_string() } else if r.stopped { "stopped".to_string() } else { format!("exit code {}", r.code.map(|c| c.to_string()).unwrap_or_else(|| "none".into())) }),
        Err(e) => format!("$ {cmd}\n[could not run: {e}]\n\n"),
    };
    s.write(text.as_bytes());
}

impl Drop for Chat {
    fn drop(&mut self) {
        if let Some(j) = &self.job {
            j.stop.store(true, AtomicOrd::SeqCst);
        }
        if let Some(r) = &self.agent.running {
            r.stop.store(true, AtomicOrd::SeqCst);
        }
    }
}

pub enum PanelAct {
    SetMode(AiMode),
    AddSnippet(String),
    Insert(Vec<u8>),
    Copy(String),
    Close,
    Warned,
    OpenSettings,
}

pub enum Grab {
    Selection,
    Recent,
}

pub const RECENT_LINES: usize = 100;

impl Chat {
    /// Takes in what the provider sent since the last frame. Returns the reply when it just finished.
    fn poll(&mut self) -> Option<String> {
        let job = self.job.as_ref()?;
        let end = loop {
            match job.rx.try_recv() {
                Ok(Delta::Text(t)) => self.reply.push_str(&t),
                Ok(Delta::Done) => break Some(None),
                Ok(Delta::Error(e)) => break Some(Some(e)),
                Err(TryRecvError::Empty) => break None,
                // a stream that ended without Done is cut off: whatever command it held is not acted on
                Err(TryRecvError::Disconnected) => break Some(Some(if self.reply.is_empty() { "No answer".into() } else { "The connection to the provider was lost".into() })),
            }
        };
        match end {
            None => {}
            // an empty reply (only reasoning came back) is no turn: Anthropic refuses empty content for good
            Some(None) if self.reply.trim().is_empty() => self.fail("No answer".into()),
            Some(None) => {
                self.finish(None);
                return self.msgs.last().map(|m| m.text.clone());
            }
            Some(Some(e)) => self.fail(e),
        }
        None
    }

    fn system(&self) -> &'static str {
        if matches!(self.mode, AiMode::Ask | AiMode::Dwyor) { ai_guard::AGENT_SYSTEM } else { ai::SYSTEM }
    }

    /// Acts on a finished reply: run its command, ask about it, answer the model, or end the task.
    fn after_reply(&mut self, reply: &str, cfg: &ai::AiSettings, ctx: &egui::Context, runner: Runner) {
        match next(self.mode, self.agent.steps, reply) {
            Next::Done => {}
            Next::Run(cmd) => self.start_run(cmd, runner),
            Next::Ask(cmd, why) => self.agent.pending = Some((cmd, why)),
            Next::Tell(m) => self.tell(m, cfg, ctx),
            Next::Stop(m) => self.note = Some(m),
        }
    }

    fn start_run(&mut self, cmd: String, runner: Runner) {
        let stop = Arc::new(AtomicBool::new(false));
        let rx = runner(cmd.clone(), stop.clone(), self.log.clone());
        self.agent.running = Some(Running { cmd, rx, stop });
    }

    /// Sends the model something it did not hear from the person (a command's result, a refusal) and counts a step.
    fn tell(&mut self, text: String, cfg: &ai::AiSettings, ctx: &egui::Context) {
        if !matches!(self.mode, AiMode::Ask | AiMode::Dwyor) {
            return;
        }
        self.agent.steps += 1;
        self.msgs.push(Msg { user: true, text });
        self.reply.clear();
        self.job = Some(ai::start_chat(cfg, self.msgs.clone(), Some(ctx.clone()), self.system()));
    }

    /// Called every frame: drops a waiting or running command once agent mode no longer applies, or the focus
    /// moved to another host than the one the task started on.
    fn enforce(&mut self, mode: AiMode, host: Option<u64>) {
        self.mode = mode;
        self.host_now = host;
        let active = self.agent.pending.is_some() || self.agent.running.is_some();
        let why = if !matches!(mode, AiMode::Ask | AiMode::Dwyor) {
            Some("Stopped: the assistant may no longer run commands here.")
        } else if active && self.task_host.is_some_and(|h| h != host) {
            Some("Stopped: the terminal in focus is on another host than the one this task started on.")
        } else {
            None
        };
        if let Some(w) = why {
            if let Some(r) = self.agent.running.take() {
                r.stop.store(true, AtomicOrd::SeqCst);
            }
            if self.agent.pending.take().is_some() || active {
                self.note = Some(w.into());
            }
        }
    }

    /// Takes in the result of the running command and passes it on to the model.
    fn poll_run(&mut self, cfg: &ai::AiSettings, ctx: &egui::Context) {
        let Some(r) = &self.agent.running else { return };
        let res = match r.rx.try_recv() {
            Ok(res) => res,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(_) => Err("it ended without a result".into()),
        };
        let cmd = self.agent.running.take().map(|r| r.cmd).unwrap_or_default();
        let msg = match res {
            Ok(r) => ai_guard::result_message(&cmd, r.code, &r.out),
            Err(e) => format!("Command: {cmd}\nThe command could not run: {e}"),
        };
        self.tell(msg, cfg, ctx);
    }

    /// The provider failed: with nothing back, the question returns to the box to try again; otherwise keep what came.
    fn fail(&mut self, e: String) {
        if self.reply.trim().is_empty() {
            self.msgs.pop();
            if let Some((q, a)) = self.pending.take() {
                self.input = q;
                self.attach = a;
            }
            self.reply.clear();
            self.job = None;
        } else {
            self.finish(Some("(cut short)"));
        }
        self.error = Some(e);
    }

    /// Keeps the reply so far as the model's turn.
    fn finish(&mut self, note: Option<&str>) {
        let mut text = std::mem::take(&mut self.reply);
        if let Some(n) = note {
            text = format!("{}\n\n{n}", text.trim_end()).trim().to_string();
        }
        self.msgs.push(Msg { user: false, text });
        self.job = None;
        self.pending = None;
    }

    fn send(&mut self, cfg: &ai::AiSettings, ctx: &egui::Context) {
        let q = self.input.trim().to_string();
        let attach = self.attach.take().filter(|a| !a.trim().is_empty());
        let mut text = q.clone();
        if let Some(a) = &attach {
            text = format!("{}\n\nTerminal output:\n```\n{}\n```", q, a.trim_end()).trim().to_string();
        }
        self.pending = Some((q, attach));
        self.msgs.push(Msg { user: true, text });
        self.input.clear();
        self.reply.clear();
        self.error = None;
        self.note = None;
        // a new question is a new task: the step count starts again, on the host in focus now
        self.agent = AgentState::default();
        self.task_host = Some(self.host_now);
        self.job = Some(ai::start_chat(cfg, self.msgs.clone(), Some(ctx.clone()), self.system()));
    }

    /// Moves the conversation along: drops what the mode no longer allows, takes in a finished reply or command.
    /// Runs every frame, also while the panel is hidden.
    pub fn tick(&mut self, cfg: &ai::AiSettings, ctx: &egui::Context, mode: AiMode, host: Option<u64>, runner: Runner) {
        self.enforce(mode, host);
        if let Some(reply) = self.poll() {
            self.after_reply(&reply, cfg, ctx, runner);
        }
        self.poll_run(cfg, ctx);
    }

    /// Starts over: stops the reply and any command, and forgets the conversation. The panel keeps its width.
    fn clear(&mut self) {
        if let Some(j) = &self.job {
            j.stop.store(true, AtomicOrd::SeqCst);
        }
        if let Some(r) = &self.agent.running {
            r.stop.store(true, AtomicOrd::SeqCst);
        }
        let mut fresh = Chat::default();
        fresh.width = self.width;
        fresh.shown = self.shown;
        // Drop on the old value would stop things again, harmlessly; the flags are already set
        *self = fresh;
    }

    /// Ends whatever is going on: the reply being written, the command running, the command waiting for a click.
    fn stop(&mut self) {
        if let Some(j) = &self.job {
            j.stop.store(true, AtomicOrd::SeqCst);
            self.finish(Some("(stopped)"));
        }
        if let Some(r) = self.agent.running.take() {
            // the result is not wanted any more, so it is not sent to the model
            r.stop.store(true, AtomicOrd::SeqCst);
            self.note = Some("Stopped. Waiting for the command was cancelled here; on a remote host it may still be running.".into());
        }
        if self.agent.pending.take().is_some() {
            self.note = Some("Stopped. The command was not run.".into());
        }
    }
}

/// A small square icon button for a command row; `accent` tints it blue (the main action).
pub(crate) fn cmd_icon(ui: &mut egui::Ui, icon: crate::icons::Icon, enabled: bool, tip: &str, accent: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::click());
    let hot = enabled && resp.hovered();
    if hot {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let blue = crate::ui::BLUE();
    // only a hover shade: the blue icon already marks the main action
    let fill = if hot { Some(crate::ui::CARD_HOVER()) } else { None };
    let _ = blue;
    if let Some(f) = fill {
        ui.painter().rect_filled(rect, 8.0, f);
    }
    let col = if !enabled { MUTED().linear_multiply(0.45) } else if accent { accent_blue() } else if hot { crate::ui::TEXT() } else { MUTED() };
    crate::icons::paint(ui.painter(), rect.center(), 15.0, icon, col);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, tip));
    resp.on_hover_text(tip)
}

/// A command with a header bar ("bash · N lines" and the icons), its text, and a fold for long ones.
fn code_block(ui: &mut egui::Ui, cmd: &str, closed: bool, bracketed: bool, agent: bool, n_lines: usize, acts: &mut Vec<PanelAct>) {
    use crate::icons::Icon;
    const FOLD_AT: usize = 6;
    const SHOWN: usize = 5;
    let key = egui::Id::new(("ai-code-open", cmd));
    let long = closed && n_lines > FOLD_AT;
    let open: bool = ui.data(|d| d.get_temp(key)).unwrap_or(false);
    let bg = crate::ui::BG_WINDOW();
    egui::Frame::new().fill(bg).stroke(egui::Stroke::new(1.0, crate::ui::BORDER())).corner_radius(10).show(ui, |ui| {
        ui.set_width(ui.available_width() - 2.0);
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::Frame::new().fill(bg.lerp_to_gamma(egui::Color32::WHITE, 0.04)).corner_radius(egui::CornerRadius { nw: 10, ne: 10, sw: 0, se: 0 }).inner_margin(egui::Margin { left: 12, right: 6, top: 3, bottom: 3 }).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("bash · {n_lines} {}", if n_lines == 1 { "line" } else { "lines" })).monospace().size(11.5).color(MUTED()));
                if closed {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if cmd_icon(ui, Icon::Snippet, true, "Add to snippets", false).clicked() {
                            acts.push(PanelAct::AddSnippet(ai::copy_text(cmd)));
                        }
                        if !agent {
                            if cmd_icon(ui, Icon::Copy, true, "Copy", false).clicked() {
                                acts.push(PanelAct::Copy(ai::copy_text(cmd)));
                            }
                            let bytes = ai::insert_bytes(cmd, bracketed);
                            let tip = if bytes.is_some() { "Insert into the terminal (nothing runs until you press Enter)" } else { "This shell cannot take several lines at once: copy it instead" };
                            if cmd_icon(ui, Icon::Terminal, bytes.is_some(), tip, true).clicked() {
                                acts.extend(bytes.map(PanelAct::Insert));
                            }
                        }
                    });
                }
            });
        });
        let folded = long && !open;
        let shown: String = if folded { cmd.lines().take(SHOWN).collect::<Vec<_>>().join("\n") } else { cmd.to_string() };
        let body = egui::Frame::new().inner_margin(egui::Margin::same(12)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new(shown).monospace().size(12.5)).wrap().selectable(true));
        });
        if folded {
            // fade the last lines into the box
            let r = body.response.rect;
            let fade = egui::Rect::from_min_max(egui::pos2(r.left() + 1.0, r.bottom() - 30.0), egui::pos2(r.right() - 1.0, r.bottom()));
            let mut mesh = egui::Mesh::default();
            let clear = bg.gamma_multiply(0.0);
            mesh.colored_vertex(fade.left_top(), clear);
            mesh.colored_vertex(fade.right_top(), clear);
            mesh.colored_vertex(fade.right_bottom(), bg);
            mesh.colored_vertex(fade.left_bottom(), bg);
            mesh.add_triangle(0, 1, 2);
            mesh.add_triangle(0, 2, 3);
            ui.painter().add(egui::Shape::mesh(mesh));
        }
        if long {
            ui.separator();
            let label = if open { "Collapse".to_string() } else { format!("Show all · {n_lines} lines") };
            let r = ui.add_sized([ui.available_width(), 32.0], egui::Button::new(RichText::new(label).size(11.5).color(link_blue())).frame(false));
            if r.clicked() {
                ui.data_mut(|d| d.insert_temp(key, !open));
            }
        }
    });
}

/// The assistant's mark: a four-point sparkle on a tinted square (`side` px).
fn badge(ui: &mut egui::Ui, side: f32) {
    let (r, _) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::hover());
    let blue = crate::ui::BLUE();
    ui.painter().rect_filled(r, side * 0.28, blue.gamma_multiply(0.22));
    let (c, k) = (r.center(), side * 0.28);
    let pts = vec![c + egui::vec2(0.0, -k), c + egui::vec2(k * 0.28, -k * 0.28), c + egui::vec2(k, 0.0), c + egui::vec2(k * 0.28, k * 0.28), c + egui::vec2(0.0, k), c + egui::vec2(-k * 0.28, k * 0.28), c + egui::vec2(-k, 0.0), c + egui::vec2(-k * 0.28, -k * 0.28)];
    ui.painter().add(egui::Shape::convex_polygon(pts, accent_blue(), egui::Stroke::NONE));
}

/// A piece of one line: plain, **bold** or `code`.
#[derive(Debug, PartialEq)]
struct Span {
    text: String,
    bold: bool,
    code: bool,
}

/// Splits a line at **bold** and `code`. A marker that is never closed stays as typed (the reply may still be streaming).
fn spans(line: &str) -> Vec<Span> {
    let mut out: Vec<Span> = vec![];
    let mut plain = String::new();
    let mut rest = line;
    let flush = |plain: &mut String, out: &mut Vec<Span>| {
        if !plain.is_empty() {
            out.push(Span { text: std::mem::take(plain), bold: false, code: false });
        }
    };
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix("**") {
            if let Some(end) = r.find("**").filter(|e| *e > 0) {
                flush(&mut plain, &mut out);
                out.push(Span { text: r[..end].to_string(), bold: true, code: false });
                rest = &r[end + 2..];
                continue;
            }
        } else if let Some(r) = rest.strip_prefix('`') {
            if let Some(end) = r.find('`').filter(|e| *e > 0) {
                flush(&mut plain, &mut out);
                out.push(Span { text: r[..end].to_string(), bold: false, code: true });
                rest = &r[end + 1..];
                continue;
            }
        }
        let c = rest.chars().next().unwrap_or(' ');
        plain.push(c);
        rest = &rest[c.len_utf8()..];
    }
    flush(&mut plain, &mut out);
    out
}

#[derive(Debug, PartialEq)]
enum LineKind {
    Plain,
    Heading,
    Bullet,
}

/// Recognises a heading (`#`) or a bullet (`-`, `*`) and gives the line without its marker.
fn line_kind(line: &str) -> (LineKind, String) {
    let t = line.trim_start();
    if t.starts_with('#') {
        let h = t.trim_start_matches('#');
        if h.starts_with(' ') {
            return (LineKind::Heading, h.trim().to_string());
        }
    }
    for m in ["- ", "* "] {
        if let Some(r) = t.strip_prefix(m) {
            return (LineKind::Bullet, r.trim_end().to_string());
        }
    }
    (LineKind::Plain, line.to_string())
}

/// Draws a text segment of a reply: headings and bullets, with **bold** and `code` inside.
fn render_text(ui: &mut egui::Ui, text: &str) {
    for line in text.lines() {
        if line.trim().is_empty() {
            ui.add_space(4.0);
            continue;
        }
        let (kind, body) = line_kind(line);
        let mut job = egui::text::LayoutJob::default();
        job.wrap.max_width = ui.available_width();
        if kind == LineKind::Bullet {
            job.append("•  ", 0.0, egui::TextFormat { font_id: egui::FontId::proportional(12.5), color: MUTED(), ..Default::default() });
        }
        let base = ui.visuals().text_color();
        for sp in spans(&body) {
            let size = if kind == LineKind::Heading { 14.0 } else { 12.5 };
            let fmt = if sp.code {
                egui::TextFormat { font_id: egui::FontId::monospace(12.0), color: base, background: crate::ui::BG_WINDOW(), ..Default::default() }
            } else {
                egui::TextFormat { font_id: egui::FontId::proportional(size), color: if sp.bold || kind == LineKind::Heading { if crate::ui::is_light() { egui::Color32::BLACK } else { egui::Color32::WHITE } } else { base }, ..Default::default() }
            };
            job.append(&sp.text, 0.0, fmt);
        }
        ui.add(egui::Label::new(job).wrap().selectable(true));
    }
}

/// The mode chip in the header: shows the mode and, where it may be changed, opens a menu of the others.
fn mode_pill(ui: &mut egui::Ui, mode: AiMode, pickable: bool) -> Option<AiMode> {
    let name = |m: AiMode| match m {
        AiMode::Off => "Off",
        AiMode::Suggest => "Suggest",
        AiMode::Ask => "Ask",
        AiMode::Dwyor => "DWYOR",
    };
    let galley = ui.painter().layout_no_wrap(name(mode).to_string(), egui::FontId::proportional(12.5), crate::ui::TEXT());
    let w = 12.0 + galley.size().x + 6.0 + 12.0 + 8.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 28.0), if pickable { egui::Sense::click() } else { egui::Sense::hover() });
    let hot = pickable && resp.hovered();
    if hot {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let stroke = if hot { crate::ui::MUTED() } else { crate::ui::BORDER() };
    ui.painter().rect_stroke(rect, 14.0, egui::Stroke::new(1.0, stroke), egui::StrokeKind::Inside);
    let text_pos = egui::pos2(rect.left() + 12.0, rect.center().y - galley.size().y / 2.0);
    let col = if mode == AiMode::Dwyor { crate::ui::AMBER() } else { crate::ui::TEXT() };
    ui.painter().galley(text_pos, galley, col);
    if pickable {
        crate::icons::paint(ui.painter(), egui::pos2(rect.right() - 14.0, rect.center().y), 12.0, crate::icons::Icon::ChevDown, crate::ui::MUTED());
    }
    let mut chosen = None;
    if pickable {
        egui::Popup::menu(&resp).gap(6.0).width(230.0).show(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for (m, hint) in [(AiMode::Suggest, "Only shows commands"), (AiMode::Ask, "Runs one after you click Run"), (AiMode::Dwyor, "Runs safe ones itself, asks for the rest")] {
                let (r, rr) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 46.0), egui::Sense::click());
                let on = mode == m;
                if on {
                    ui.painter().rect_filled(r, 8.0, crate::ui::BLUE().gamma_multiply(0.22));
                } else if rr.hovered() {
                    ui.painter().rect_filled(r, 8.0, crate::ui::CARD_HOVER());
                }
                if rr.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                let title = if m == AiMode::Dwyor { crate::ui::AMBER() } else { crate::ui::TEXT() };
                ui.painter().text(egui::pos2(r.left() + 12.0, r.top() + 15.0), egui::Align2::LEFT_CENTER, name(m), egui::FontId::proportional(13.0), title);
                ui.painter().text(egui::pos2(r.left() + 12.0, r.top() + 32.0), egui::Align2::LEFT_CENTER, hint, egui::FontId::proportional(11.0), crate::ui::MUTED());
                if on {
                    // a check mark on the mode in use
                    let c = egui::pos2(r.right() - 16.0, r.center().y);
                    let st = egui::Stroke::new(1.6, accent_blue());
                    ui.painter().line_segment([c + egui::vec2(-4.5, 0.5), c + egui::vec2(-1.5, 3.5)], st);
                    ui.painter().line_segment([c + egui::vec2(-1.5, 3.5), c + egui::vec2(4.5, -3.5)], st);
                }
                if rr.clicked() && !on {
                    chosen = Some(m);
                    ui.close();
                }
            }
        });
        resp.on_hover_text("What the assistant may do on this host");
    }
    chosen
}

/// Which rows of the per-host list to show. With an empty search: only the hosts that have a mode of their own.
/// With a search: every host whose name contains it, at most `limit`. Also returns how many more matched.
fn visible_rows(rows: &[(Option<u64>, String)], own: &dyn Fn(Option<u64>) -> bool, search: &str, limit: usize) -> (Vec<usize>, usize) {
    let q = search.trim().to_lowercase();
    let hits: Vec<usize> = (0..rows.len()).filter(|&i| if q.is_empty() { own(rows[i].0) } else { rows[i].1.to_lowercase().contains(&q) }).collect();
    let more = hits.len().saturating_sub(limit);
    (hits.into_iter().take(limit).collect(), more)
}

/// The blue of the small accent icons and ticks: light on the dark looks, the scheme's own blue on light ones.
fn accent_blue() -> egui::Color32 {
    crate::ui::derived(0x8DB8FF, 0x1B6FC9, |p| if p.light { crate::ui::mix(p.blue, p.blue, 0.0) } else { crate::ui::mix(p.blue, p.text, 0.45) })
}

/// The blue of link-like text on a blue-tinted button.
fn link_blue() -> egui::Color32 {
    crate::ui::derived(0xA9C9FF, 0x1B6FC9, |p| if p.light { crate::ui::mix(p.blue, p.blue, 0.0) } else { crate::ui::mix(p.blue, p.text, 0.55) })
}

/// The fill of the user's message bubble. Its text is white, so it stays a dark enough blue.
fn bubble_blue() -> egui::Color32 {
    crate::ui::derived(0x2B4FA8, 0x2B4FA8, |p| crate::ui::mix(p.blue, 0x000000, 0.2))
}

/// A reply: plain text, and each finished fenced block with Insert and Copy.
fn render_reply(ui: &mut egui::Ui, text: &str, bracketed: bool, agent: bool, acts: &mut Vec<PanelAct>) {
    for seg in ai::segments(text) {
        match seg {
            ai::Seg::Text(t) => {
                render_text(ui, &t);
            }
            ai::Seg::Code { text: cmd, closed } => {
                // every command looks the same: header bar with the icons, then the text
                let n_lines = cmd.lines().count().max(1);
                code_block(ui, &cmd, closed, bracketed, agent, n_lines, acts);
            }
        }
    }
}

/// The panel beside the terminal. `ready` says why the AI cannot be used, if it cannot.
#[allow(clippy::too_many_arguments)]
pub fn panel(ui: &mut egui::Ui, chat: &mut Chat, cfg: &ai::AiSettings, ready: Result<(), String>, warned: bool, bracketed: bool, mode: AiMode, host: Option<u64>, pickable: bool, runner: Runner, mut grab: impl FnMut(Grab) -> String) -> Vec<PanelAct> {
    let mut acts = vec![];
    let ctx = ui.ctx().clone();
    chat.tick(cfg, &ctx, mode, host, runner);
    egui::Frame::new().fill(crate::ui::CARD()).inner_margin(12).show(ui, |ui| {
        ui.set_min_size(ui.available_size());
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.horizontal(|ui| {
            badge(ui, 34.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.label(RichText::new("AI Assistant").size(15.0).strong());
                if ready.is_ok() {
                    // cut short when the panel is narrow
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let (r, _) = ui.allocate_exact_size(egui::vec2(8.0, 14.0), egui::Sense::hover());
                        ui.painter().circle_filled(r.center(), 3.0, crate::ui::GREEN());
                        ui.add(egui::Label::new(RichText::new(&cfg.model).monospace().size(11.5).color(MUTED())).truncate());
                    });
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::sftp::icon_btn(ui, crate::icons::Icon::Close, true, "Close the panel").clicked() {
                    acts.push(PanelAct::Close);
                }
                let started = !chat.msgs.is_empty() || chat.job.is_some() || chat.agent.running.is_some() || chat.agent.pending.is_some();
                if started && crate::sftp::icon_btn(ui, crate::icons::Icon::Pencil, true, "New chat").clicked() {
                    chat.confirm_clear = true;
                }
                if ready.is_ok() {
                    if let Some(m) = mode_pill(ui, mode, pickable) {
                        if m == AiMode::Suggest {
                            acts.push(PanelAct::SetMode(m));
                        } else {
                            chat.confirm_mode = Some(m);
                        }
                    }
                }
            });
        });
        let bottom = chat.composer_h.max(120.0) + 20.0;
        egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink(false).max_height((ui.available_height() - bottom).max(80.0)).show(ui, |ui| {
            if chat.msgs.is_empty() && chat.job.is_none() {
                note(ui, "Ask about this server. Attach the selected text or the last lines of the terminal when the question is about them.");
            }
            let mut run_pending = false;
            let mut skip_pending = false;
            for (i, m) in chat.msgs.iter().enumerate() {
                if m.user && m.text.starts_with("Command: ") {
                    // what a command printed, sent back to the model: folded, it can be long
                    let head = m.text.lines().next().unwrap_or("Command").chars().take(60).collect::<String>();
                    egui::CollapsingHeader::new(RichText::new(head).size(11.5).color(MUTED())).id_salt(("ai-out", i)).show(ui, |ui| {
                        ui.add(egui::Label::new(RichText::new(&m.text).monospace().size(11.0)).wrap().selectable(true));
                    });
                } else if m.user {
                    // the attached terminal text is shown as a small label, the question as a bubble on the right
                    let (q, attached) = match m.text.split_once("\n\nTerminal output:\n") {
                        Some((q, rest)) => (q.to_string(), Some(rest.lines().count().saturating_sub(2))),
                        None => (m.text.clone(), None),
                    };
                    ui.with_layout(egui::Layout::top_down(egui::Align::Max), |ui| {
                        if let Some(n) = attached {
                            egui::Frame::new().stroke(egui::Stroke::new(1.0, crate::ui::BORDER())).corner_radius(12).inner_margin(egui::Margin::symmetric(10, 3)).show(ui, |ui| {
                                ui.label(RichText::new(format!("Terminal output · {n} lines")).size(11.5).color(MUTED()));
                            });
                        }
                        if !q.trim().is_empty() {
                            let maxw = (ui.available_width() * 0.85).max(80.0);
                            egui::Frame::new().fill(bubble_blue()).corner_radius(egui::CornerRadius { nw: 14, ne: 14, sw: 14, se: 4 }).inner_margin(egui::Margin::symmetric(12, 8)).show(ui, |ui| {
                                ui.set_max_width(maxw - 24.0);
                                ui.add(egui::Label::new(RichText::new(&q).size(12.5).color(egui::Color32::WHITE)).wrap().selectable(true));
                            });
                        }
                    });
                } else {
                    ui.horizontal(|ui| {
                        badge(ui, 18.0);
                        ui.label(RichText::new("Assistant Response").size(11.5).color(MUTED()));
                    });
                    render_reply(ui, &m.text, bracketed, matches!(mode, AiMode::Ask | AiMode::Dwyor), &mut acts);
                }
                ui.add_space(4.0);
            }
            if chat.job.is_some() {
                render_reply(ui, &chat.reply, bracketed, matches!(mode, AiMode::Ask | AiMode::Dwyor), &mut acts);
                // the text itself shows it is working; the spinner is only for the wait before the first word
                if chat.reply.is_empty() {
                    ui.spinner();
                }
            }
            if let Some((cmd, why)) = &chat.agent.pending {
                egui::Frame::new().fill(crate::ui::BG_WINDOW()).stroke(egui::Stroke::new(1.0, crate::ui::AMBER())).corner_radius(8).inner_margin(8).show(ui, |ui| {
                    ui.set_width(ui.available_width() - 18.0);
                    let head = if why.is_empty() { "Run this command?".to_string() } else { format!("Needs your approval: {why}") };
                    ui.label(RichText::new(head).size(12.0).color(crate::ui::AMBER()));
                    ui.add(egui::Label::new(RichText::new(cmd).monospace().size(12.0)).wrap().selectable(true));
                    ui.horizontal(|ui| {
                        run_pending = crate::ui::primary_button(ui, "Run").clicked();
                        skip_pending = flat_button(ui, "Skip").clicked();
                    });
                });
            }
            if let Some(r) = &chat.agent.running {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.add(egui::Label::new(RichText::new(format!("Running: {}", r.cmd)).monospace().size(11.5).color(MUTED())).wrap());
                });
            }
            if let Some(n) = &chat.note {
                ui.label(RichText::new(n).size(12.0).color(crate::ui::AMBER()));
            }
            if let Some(e) = &chat.error {
                ui.label(RichText::new(e).size(12.0).color(RED()));
            }
            if run_pending {
                if let Some((cmd, _)) = chat.agent.pending.take() {
                    chat.start_run(cmd, runner);
                }
            } else if skip_pending {
                chat.agent.pending = None;
                chat.tell("The user skipped this command.".into(), cfg, &ctx);
            }
        });

        ui.separator();
        if let Err(why) = &ready {
            ui.label(RichText::new(why).size(12.0).color(MUTED()));
            if ui.link(RichText::new("Open Settings > AI").size(12.0)).clicked() {
                acts.push(PanelAct::OpenSettings);
            }
            return;
        }
        if chat.confirm_clear {
            ui.label(RichText::new("Start a new chat? This conversation is cleared, and a reply or command that is running is stopped.").size(12.0));
            ui.horizontal(|ui| {
                if crate::ui::primary_button(ui, "New chat").clicked() {
                    // clear() makes a fresh Chat, which also drops this flag
                    chat.clear();
                }
                if flat_button(ui, "Cancel").clicked() {
                    chat.confirm_clear = false;
                }
            });
            return;
        }
        if let Some(m) = chat.confirm_mode {
            let m_name = if m == AiMode::Dwyor { "DWYOR" } else { "Ask" };
            ui.label(RichText::new(format!("{m_name} lets the assistant run commands on this host. sudo is always refused, but a command can still change or delete what your login may. Output is sent to {}.", cfg.provider)).size(12.0).color(crate::ui::AMBER()));
            ui.horizontal(|ui| {
                if crate::ui::primary_button(ui, &format!("Turn on {m_name}")).clicked() {
                    acts.push(PanelAct::SetMode(m));
                    chat.confirm_mode = None;
                }
                if flat_button(ui, "Cancel").clicked() {
                    chat.confirm_mode = None;
                }
            });
            return;
        }
        if chat.confirm {
            ui.label(RichText::new(format!("What you send goes to {}. Do not send passwords or personal data.", cfg.provider)).size(12.0));
            ui.horizontal(|ui| {
                if crate::ui::primary_button(ui, "Send").clicked() {
                    chat.confirm = false;
                    acts.push(PanelAct::Warned);
                    chat.send(cfg, &ctx);
                }
                if flat_button(ui, "Cancel").clicked() {
                    chat.confirm = false;
                }
            });
            return;
        }
        let composer_top = ui.cursor().top();
        if let Some(a) = &mut chat.attach {
            let mut remove = false;
            ui.horizontal(|ui| {
                note(ui, "Sent with your question (you can edit it):");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    remove = ui.small_button("×").on_hover_text("Do not send it").clicked();
                });
            });
            egui::ScrollArea::vertical().id_salt("ai-attach").max_height(110.0).auto_shrink([false, true]).show(ui, |ui| {
                // own box with an exact width: the shared box overflowed its margins here and cut off the first letters
                egui::Frame::new().fill(crate::ui::BG_WINDOW()).stroke(egui::Stroke::new(1.0, crate::ui::BORDER())).corner_radius(6).inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
                    let w = (ui.available_width() - 4.0).max(40.0);
                    ui.add(egui::TextEdit::multiline(a).id(egui::Id::new("ai-attach-box")).frame(egui::Frame::NONE).font(egui::TextStyle::Monospace).desired_rows(4).desired_width(w).margin(egui::Vec2::ZERO));
                });
            });
            if remove {
                chat.attach = None;
            }
        }
        let busy = chat.job.is_some() || chat.agent.running.is_some() || chat.agent.pending.is_some();
        let mut go = false;
        let input_id = egui::Id::new("ai-input");
        let focused = ui.memory(|m| m.has_focus(input_id));
        let ring = if focused { crate::ui::BLUE() } else { crate::ui::BORDER() };
        // the attach buttons sit above the box, not in it
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(!busy, |ui| {
                // less padding above and below the text, so the pills are flatter
                ui.spacing_mut().button_padding = egui::vec2(10.0, 1.0);
                // the app's normal controls are taller than this: the row height comes from here
                ui.spacing_mut().interact_size.y = 22.0;
                // small pill buttons, left aligned, as wide as their text; the one in use has a blue edge
                let chip = |ui: &mut egui::Ui, label: String, on: bool, tip: &str| {
                    let mut b = egui::Button::new(RichText::new(label).size(11.5)).corner_radius(255).min_size(egui::vec2(0.0, 22.0));
                    if on {
                        b = b.stroke(egui::Stroke::new(1.0, crate::ui::BLUE()));
                    }
                    ui.add(b).on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
                };
                if chip(ui, "Attach selection".into(), chat.attach_recent == Some(false) && chat.attach.is_some(), "Send the text selected in the terminal with your question") {
                    let t = grab(Grab::Selection);
                    if t.trim().is_empty() {
                        chat.error = Some("Nothing is selected in the terminal".into());
                    } else {
                        chat.attach = Some(t);
                        chat.attach_recent = Some(false);
                    }
                }
                if chip(ui, format!("Last {RECENT_LINES} lines"), chat.attach_recent == Some(true) && chat.attach.is_some(), "Send the last lines shown in the terminal with your question") {
                    chat.attach = Some(grab(Grab::Recent));
                    chat.attach_recent = Some(true);
                }
            });
        });
        // one rounded box: the question and the send button
        egui::Frame::new().fill(crate::ui::BG_WINDOW()).stroke(egui::Stroke::new(1.0, ring)).corner_radius(14).inner_margin(egui::Margin::symmetric(10, 10)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
            // Enter sends, Shift+Enter is a new line: take the key before the box sees it
            if focused && !busy && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift) {
                ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
                go = true;
            }
            let w = ui.available_width();
            ui.add_enabled(!busy, egui::TextEdit::multiline(&mut chat.input).id(input_id).frame(egui::Frame::NONE).hint_text("Ask about this server").desired_rows(2).desired_width(w).margin(egui::Vec2::ZERO));
            ui.horizontal(|ui| {
                ui.add(egui::Label::new(RichText::new("Enter sends · Shift+Enter new line").size(11.0).color(MUTED())).truncate());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let can = busy || !chat.input.trim().is_empty() || chat.attach.is_some();
                    let (rect, resp) = ui.allocate_exact_size(egui::vec2(34.0, 34.0), egui::Sense::click());
                    let blue = crate::ui::BLUE();
                    let painter = ui.painter();
                    if busy {
                        painter.rect_stroke(rect, 10.0, egui::Stroke::new(1.0, crate::ui::BORDER()), egui::StrokeKind::Inside);
                        painter.rect_filled(egui::Rect::from_center_size(rect.center(), egui::vec2(12.0, 12.0)), 3.0, crate::ui::TEXT());
                    } else {
                        let fill = if !can { blue.gamma_multiply(0.35) } else if resp.hovered() { blue.gamma_multiply(1.15) } else { blue };
                        painter.rect_filled(rect, 10.0, fill);
                        let st = egui::Stroke::new(2.0, egui::Color32::WHITE);
                        let c = rect.center();
                        painter.line_segment([c + egui::vec2(0.0, 7.0), c + egui::vec2(0.0, -7.0)], st);
                        painter.line_segment([c + egui::vec2(-6.0, -1.0), c + egui::vec2(0.0, -7.0)], st);
                        painter.line_segment([c + egui::vec2(6.0, -1.0), c + egui::vec2(0.0, -7.0)], st);
                    }
                    let resp = resp.on_hover_text(if busy { "Stop" } else { "Send" }).on_hover_cursor(egui::CursorIcon::PointingHand);
                    if resp.clicked() {
                        if busy {
                            chat.stop();
                        } else if can {
                            go = true;
                        }
                    }
                });
            });
        });
        // the cursor, not min_rect: the panel is stretched to its full height, so min_rect would count the gap
        // below the box and the box would creep up a little more every frame
        chat.composer_h = ui.cursor().top() - composer_top;
        if go && !busy && (!chat.input.trim().is_empty() || chat.attach.is_some()) {
            if warned {
                chat.send(cfg, &ctx);
            } else {
                chat.confirm = true;
            }
        }
    });
    acts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(cmd: &str) -> String {
        format!("Let me check.\n```sshtup-run\n{cmd}\n```")
    }

    #[test]
    fn no_block_means_done() {
        assert_eq!(next(AiMode::Dwyor, 0, "All good."), Next::Done);
    }

    #[test]
    fn auto_runs_in_dwyor_and_asks_in_ask() {
        assert_eq!(next(AiMode::Dwyor, 0, &block("ls -la")), Next::Run("ls -la".into()));
        assert!(matches!(next(AiMode::Ask, 0, &block("ls -la")), Next::Ask(c, _) if c == "ls -la"));
    }

    #[test]
    fn a_refused_command_is_told_not_run() {
        assert!(matches!(next(AiMode::Dwyor, 0, &block("cd /x && sudo ls")), Next::Tell(t) if t.contains("sudo") && t.contains("Nothing was run")));
        assert!(matches!(next(AiMode::Ask, 0, &block("sudo ls")), Next::Tell(_)));
    }

    #[test]
    fn destructive_asks_even_in_dwyor() {
        assert!(matches!(next(AiMode::Dwyor, 0, &block("rm -rf build")), Next::Ask(c, why) if c == "rm -rf build" && !why.is_empty()));
    }

    #[test]
    fn two_blocks_are_told_to_send_one() {
        let two = format!("{}\n{}", block("ls"), block("df"));
        assert!(matches!(next(AiMode::Dwyor, 0, &two), Next::Tell(t) if t.contains("exactly one")));
    }

    #[test]
    fn the_step_limit_ends_the_task() {
        assert!(matches!(next(AiMode::Dwyor, MAX_STEPS, &block("ls")), Next::Stop(m) if m.contains("limit")));
        assert!(matches!(next(AiMode::Dwyor, MAX_STEPS - 1, &block("ls")), Next::Run(_)));
        // a refused or malformed reply at the limit ends the task too, so the model cannot be asked for ever
        assert!(matches!(next(AiMode::Dwyor, MAX_STEPS, &block("sudo ls")), Next::Stop(_)));
    }

    #[test]
    fn suggest_mode_never_runs() {
        assert_eq!(next(AiMode::Suggest, 0, &block("ls")), Next::Done);
        assert_eq!(next(AiMode::Off, 0, &block("ls")), Next::Done);
    }

    #[test]
    fn leaving_agent_mode_drops_a_waiting_or_running_command() {
        let mut c = Chat::default();
        c.agent.pending = Some(("rm -rf build".into(), "x".into()));
        c.enforce(AiMode::Suggest, None);
        assert!(c.agent.pending.is_none());
        let (_tx, rx) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        c.agent.running = Some(Running { cmd: "ls".into(), rx, stop: stop.clone() });
        c.enforce(AiMode::Off, None);
        assert!(c.agent.running.is_none() && stop.load(AtomicOrd::SeqCst));
    }

    #[test]
    fn a_task_stops_when_the_focused_host_changes() {
        let mut c = Chat::default();
        c.enforce(AiMode::Dwyor, Some(1));
        c.task_host = Some(Some(1));
        c.agent.pending = Some(("ls".into(), String::new()));
        c.enforce(AiMode::Dwyor, Some(1));
        assert!(c.agent.pending.is_some());
        c.enforce(AiMode::Dwyor, Some(2));
        assert!(c.agent.pending.is_none() && c.note.as_deref().is_some_and(|n| n.contains("another host")));
    }

    #[test]
    fn a_lost_connection_does_not_run_a_half_reply() {
        let mut c = Chat::default();
        let (tx, rx) = std::sync::mpsc::channel();
        c.msgs.push(Msg { user: true, text: "x".into() });
        c.job = Some(Job { rx, stop: Arc::new(AtomicBool::new(false)) });
        tx.send(Delta::Text("```sshtup-run\nls\n```".into())).unwrap();
        drop(tx);
        assert_eq!(c.poll(), None);
        assert!(c.error.is_some());
    }

    #[test]
    fn bold_and_code_spans() {
        let t = |s: &str| spans(s).into_iter().map(|x| (x.text, x.bold, x.code)).collect::<Vec<_>>();
        assert_eq!(t("plain"), vec![("plain".to_string(), false, false)]);
        assert_eq!(t("a **b** c"), vec![("a ".into(), false, false), ("b".into(), true, false), (" c".into(), false, false)]);
        assert_eq!(t("run `ls -l` now"), vec![("run ".into(), false, false), ("ls -l".into(), false, true), (" now".into(), false, false)]);
        // markers that are not closed yet (a reply still streaming) stay as typed
        assert_eq!(t("a **b"), vec![("a **b".to_string(), false, false)]);
        assert_eq!(t("a `b"), vec![("a `b".to_string(), false, false)]);
        // inside code, ** is just text
        assert_eq!(t("`a **b** c`"), vec![("a **b** c".to_string(), false, true)]);
        assert_eq!(t("**4. Hitung IP**"), vec![("4. Hitung IP".to_string(), true, false)]);
    }

    #[test]
    fn line_kinds() {
        assert_eq!(line_kind("## Title"), (LineKind::Heading, "Title".to_string()));
        assert_eq!(line_kind("- item"), (LineKind::Bullet, "item".to_string()));
        assert_eq!(line_kind("* item"), (LineKind::Bullet, "item".to_string()));
        assert_eq!(line_kind("  - nested"), (LineKind::Bullet, "nested".to_string()));
        assert_eq!(line_kind("text"), (LineKind::Plain, "text".to_string()));
        assert_eq!(line_kind("**bold** start"), (LineKind::Plain, "**bold** start".to_string()));
    }

    #[test]
    fn new_chat_clears_everything_and_stops_work() {
        let mut c = Chat::default();
        c.width = Some(300.0);
        c.shown = true;
        c.msgs.push(Msg { user: true, text: "x".into() });
        c.msgs.push(Msg { user: false, text: "y".into() });
        c.input = "next".into();
        c.attach = Some("t".into());
        c.error = Some("e".into());
        c.note = Some("n".into());
        c.agent.steps = 4;
        c.agent.pending = Some(("ls".into(), String::new()));
        let (_tx, rx) = std::sync::mpsc::channel();
        let jstop = Arc::new(AtomicBool::new(false));
        c.job = Some(Job { rx, stop: jstop.clone() });
        let (_tx2, rx2) = std::sync::mpsc::channel();
        let rstop = Arc::new(AtomicBool::new(false));
        c.agent.running = Some(Running { cmd: "ls".into(), rx: rx2, stop: rstop.clone() });
        c.reply = "partial".into();
        c.clear();
        assert!(c.msgs.is_empty() && c.input.is_empty() && c.attach.is_none() && c.error.is_none() && c.note.is_none() && c.reply.is_empty());
        assert!(c.job.is_none() && c.agent.running.is_none() && c.agent.pending.is_none() && c.agent.steps == 0);
        assert!(jstop.load(AtomicOrd::SeqCst) && rstop.load(AtomicOrd::SeqCst));
        // the panel keeps its width
        assert_eq!(c.width, Some(300.0));
        assert!(c.shown, "New chat must not hide the panel");
    }

    #[test]
    fn the_host_list_shows_only_own_modes_until_you_search() {
        let rows: Vec<(Option<u64>, String)> = vec![(None, "Local terminal".into()), (Some(1), "WEB-01".into()), (Some(2), "web-02".into()), (Some(3), "DB".into())];
        let own = |h: Option<u64>| h == Some(3);
        assert_eq!(visible_rows(&rows, &own, "", 10), (vec![3], 0));
        assert_eq!(visible_rows(&rows, &own, "  ", 10), (vec![3], 0));
        assert_eq!(visible_rows(&rows, &own, "web", 10), (vec![1, 2], 0));
        assert_eq!(visible_rows(&rows, &own, "WEB", 1), (vec![1], 1));
        assert_eq!(visible_rows(&rows, &own, "nope", 10), (vec![], 0));
    }

    #[test]
    fn an_empty_reply_leaves_no_empty_turn_and_returns_the_question() {
        let mut c = Chat::default();
        let (tx, rx) = std::sync::mpsc::channel();
        c.msgs.push(Msg { user: true, text: "disk?".into() });
        c.pending = Some(("disk?".into(), None));
        c.job = Some(Job { rx, stop: Default::default() });
        tx.send(Delta::Done).unwrap();
        c.poll();
        assert!(c.msgs.is_empty() && c.job.is_none());
        assert_eq!((c.input.as_str(), c.error.as_deref()), ("disk?", Some("No answer")));
    }
}
