//! The AI assistant: its page in Settings and the panel beside the terminal.

use crate::ai::{self, AiFormat, Delta, Job, Msg, PRESETS};
use crate::app::App;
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
                st.test = Some(ai::start_chat(cfg, vec![Msg { user: true, text: "Reply with OK.".into() }], Some(ui.ctx().clone())));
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
        section_title(ui, "OFF FOR THESE HOSTS");
        note(ui, "The panel cannot be used in terminals to these hosts, for example servers with personal data. Kept on this computer only.");
        ui.add_space(4.0);
        let mut remove = None;
        for id in &self.vault.settings.ai_blocked {
            let label = self.vault.hosts.iter().find(|h| h.id == *id).map(|h| h.display_label()).unwrap_or_else(|| "(deleted host)".into());
            ui.horizontal(|ui| {
                ui.label(RichText::new(label).size(12.5));
                if ui.small_button("Remove").clicked() {
                    remove = Some(*id);
                }
            });
        }
        let others: Vec<(u64, String)> = self.vault.hosts.iter().filter(|h| !self.vault.settings.ai_blocked.contains(&h.id)).map(|h| (h.id, h.display_label())).collect();
        let mut add = None;
        ui.add_enabled_ui(!others.is_empty(), |ui| {
            ui.menu_button("+ Add host", |ui| {
                egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                    for (id, label) in &others {
                        if submenu_item(ui, label).clicked() {
                            add = Some(*id);
                            ui.close();
                        }
                    }
                });
            });
        });
        if let Some(id) = remove {
            self.vault.settings.ai_blocked.retain(|x| *x != id);
            self.dirty = true;
        }
        if let Some(id) = add {
            self.vault.settings.ai_blocked.push(id);
            self.dirty = true;
        }
        if self.vault.settings.ai != before {
            self.dirty = true;
        }
    }
}

/// The conversation in one terminal tab. Gone when the tab closes; dropping it stops a running reply.
#[derive(Default)]
pub struct Chat {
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
}

impl Drop for Chat {
    fn drop(&mut self) {
        if let Some(j) = &self.job {
            j.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

pub enum PanelAct {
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
    /// Takes in what the provider sent since the last frame.
    fn poll(&mut self) {
        let Some(job) = &self.job else { return };
        let end = loop {
            match job.rx.try_recv() {
                Ok(Delta::Text(t)) => self.reply.push_str(&t),
                Ok(Delta::Done) => break Some(None),
                Ok(Delta::Error(e)) => break Some(Some(e)),
                Err(TryRecvError::Empty) => break None,
                Err(TryRecvError::Disconnected) => break Some(if self.reply.is_empty() { Some("No answer".into()) } else { None }),
            }
        };
        match end {
            None => {}
            // an empty reply (only reasoning came back) is no turn: Anthropic refuses empty content for good
            Some(None) if self.reply.trim().is_empty() => self.fail("No answer".into()),
            Some(None) => self.finish(None),
            Some(Some(e)) => self.fail(e),
        }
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
        self.job = Some(ai::start_chat(cfg, self.msgs.clone(), Some(ctx.clone())));
    }

    fn stop(&mut self) {
        if let Some(j) = &self.job {
            j.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        self.finish(Some("(stopped)"));
    }
}

/// A reply: plain text, and each finished fenced block with Insert and Copy.
fn render_reply(ui: &mut egui::Ui, text: &str, bracketed: bool, acts: &mut Vec<PanelAct>) {
    for seg in ai::segments(text) {
        match seg {
            ai::Seg::Text(t) => {
                ui.add(egui::Label::new(RichText::new(t).size(12.5)).wrap().selectable(true));
            }
            ai::Seg::Code { text: cmd, closed } => {
                egui::Frame::new().fill(crate::ui::BG_WINDOW()).corner_radius(6).inner_margin(8).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(egui::Label::new(RichText::new(&cmd).monospace().size(12.0)).wrap().selectable(true));
                    if !closed {
                        return;
                    }
                    ui.horizontal(|ui| {
                        let bytes = ai::insert_bytes(&cmd, bracketed);
                        let r = ui.add_enabled(bytes.is_some(), egui::Button::new(RichText::new("Insert").size(12.0)).corner_radius(6));
                        let r = r.on_hover_text("Types it into the terminal. Nothing runs until you press Enter.").on_disabled_hover_text("This shell cannot take several lines at once: copy it instead");
                        if r.clicked() {
                            acts.extend(bytes.map(PanelAct::Insert));
                        }
                        if ui.add(egui::Button::new(RichText::new("Copy").size(12.0)).corner_radius(6)).clicked() {
                            acts.push(PanelAct::Copy(ai::copy_text(&cmd)));
                        }
                    });
                });
            }
        }
    }
}

/// The panel beside the terminal. `ready` says why the AI cannot be used, if it cannot.
#[allow(clippy::too_many_arguments)]
pub fn panel(ui: &mut egui::Ui, chat: &mut Chat, cfg: &ai::AiSettings, ready: Result<(), String>, warned: bool, bracketed: bool, mut grab: impl FnMut(Grab) -> String) -> Vec<PanelAct> {
    let mut acts = vec![];
    chat.poll();
    let ctx = ui.ctx().clone();
    egui::Frame::new().fill(crate::ui::CARD()).inner_margin(12).show(ui, |ui| {
        ui.set_min_size(ui.available_size());
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.horizontal(|ui| {
            ui.label(RichText::new("AI assistant").size(13.5).strong());
            if ready.is_ok() {
                ui.label(RichText::new(&cfg.model).size(11.5).color(MUTED()));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::sftp::icon_btn(ui, crate::icons::Icon::Close, true, "Close the panel").clicked() {
                    acts.push(PanelAct::Close);
                }
            });
        });
        let bottom = if chat.attach.is_some() { 220.0 } else { 110.0 };
        egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink(false).max_height((ui.available_height() - bottom).max(80.0)).show(ui, |ui| {
            if chat.msgs.is_empty() && chat.job.is_none() {
                note(ui, "Ask about this server. Attach the selected text or the last lines of the terminal when the question is about them.");
            }
            for m in &chat.msgs {
                if m.user {
                    egui::Frame::new().fill(crate::ui::BG_WINDOW()).corner_radius(8).inner_margin(8).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(egui::Label::new(RichText::new(&m.text).size(12.5)).wrap().selectable(true));
                    });
                } else {
                    render_reply(ui, &m.text, bracketed, &mut acts);
                }
                ui.add_space(4.0);
            }
            if chat.job.is_some() {
                render_reply(ui, &chat.reply, bracketed, &mut acts);
                ui.spinner();
            }
            if let Some(e) = &chat.error {
                ui.label(RichText::new(e).size(12.0).color(RED()));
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
        if let Some(a) = &mut chat.attach {
            let mut remove = false;
            ui.horizontal(|ui| {
                note(ui, "Sent with your question (you can edit it):");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    remove = ui.small_button("×").on_hover_text("Do not send it").clicked();
                });
            });
            egui::ScrollArea::vertical().id_salt("ai-attach").max_height(110.0).show(ui, |ui| {
                crate::ui::multiline_box(ui, egui::Id::new("ai-attach-box"), a, "", 4, false);
            });
            if remove {
                chat.attach = None;
            }
        }
        let busy = chat.job.is_some();
        ui.horizontal(|ui| {
            ui.add_enabled_ui(!busy, |ui| {
                if ui.small_button("Attach selection").clicked() {
                    let t = grab(Grab::Selection);
                    if t.trim().is_empty() {
                        chat.error = Some("Nothing is selected in the terminal".into());
                    } else {
                        chat.attach = Some(t);
                    }
                }
                if ui.small_button(format!("Attach last {RECENT_LINES} lines")).clicked() {
                    chat.attach = Some(grab(Grab::Recent));
                }
            });
        });
        let mut go = false;
        ui.horizontal(|ui| {
            let w = ui.available_width() - 70.0;
            let r = ui.add_enabled(!busy, egui::TextEdit::singleline(&mut chat.input).hint_text("Ask about this server").desired_width(w.max(80.0)).margin(egui::vec2(8.0, 7.0)));
            go = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if busy {
                if flat_button(ui, "Stop").clicked() {
                    chat.stop();
                }
            } else if crate::ui::primary_button(ui, "Send").clicked() {
                go = true;
            }
        });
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
