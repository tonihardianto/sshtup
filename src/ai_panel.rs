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
                    cfg.provider = p.name.to_string();
                    if p.name != "Custom" {
                        cfg.format = p.format.clone();
                        cfg.base_url = p.base_url.to_string();
                    }
                    cfg.model.clear();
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
