use egui::{RichText, Ui};

use crate::commands::{self, MediaCommand};
use crate::ui::theme::colors::theme_colors;
use crate::ui::theme::tokens::*;

/// Snapshot of webcam layer state for UI (avoids borrow conflicts).
#[derive(Debug, Clone)]
pub struct WebcamInfo {
    pub device_name: String,
    pub width: u32,
    pub height: u32,
    pub mirror: bool,
    /// The app's camera list, shared, not copied: this struct is rebuilt
    /// every frame.
    pub available_devices: std::sync::Arc<[(u32, String)]>,
    pub device_index: u32,
    pub capture_running: bool,
}

pub fn draw_webcam_panel(ui: &mut Ui, info: &WebcamInfo) {
    let tc = theme_colors(ui.ctx());

    // Device selector (only show if multiple devices)
    if info.available_devices.len() > 1 {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Camera")
                    .size(SMALL_SIZE)
                    .color(tc.text_secondary),
            );

            let selected_name = info
                .available_devices
                .iter()
                .find(|(idx, _)| *idx == info.device_index)
                .map(|(_, name)| name.as_str())
                .unwrap_or(&info.device_name);

            egui::ComboBox::from_id_salt("webcam_device_combo")
                .selected_text(RichText::new(truncate_name(selected_name, 24)).size(SMALL_SIZE))
                .width(ui.available_width() - 4.0)
                .show_ui(ui, |ui| {
                    for (idx, name) in info.available_devices.iter() {
                        let selected = *idx == info.device_index;
                        let label = truncate_name(name, 40);
                        if ui
                            .selectable_label(selected, RichText::new(&label).size(SMALL_SIZE))
                            .clicked()
                            && !selected
                        {
                            commands::send(ui.ctx(), MediaCommand::SwitchWebcam(*idx));
                        }
                    }
                });
        });
        ui.add_space(4.0);
    }

    ui.label(RichText::new(&info.device_name).size(BODY_SIZE).strong());
    ui.label(
        RichText::new(format!("{}x{}", info.width, info.height))
            .size(SMALL_SIZE)
            .color(tc.text_secondary),
    );

    if !info.capture_running {
        ui.add_space(4.0);
        ui.label(
            RichText::new("Camera not available")
                .size(SMALL_SIZE)
                .color(tc.error),
        );
    }

    ui.add_space(4.0);

    // Mirror toggle
    let mut mirror = info.mirror;
    if ui
        .checkbox(&mut mirror, RichText::new("Mirror").size(SMALL_SIZE))
        .changed()
    {
        commands::send(ui.ctx(), MediaCommand::WebcamMirror(mirror));
    }

    ui.add_space(4.0);

    // Stop/disconnect button
    if ui
        .button(
            RichText::new("Disconnect")
                .size(SMALL_SIZE)
                .color(tc.text_secondary),
        )
        .clicked()
    {
        commands::send(ui.ctx(), MediaCommand::RemoveWebcamLayer);
    }
}

fn truncate_name(name: &str, max: usize) -> String {
    crate::ui::widgets::truncate_chars(name, max)
}

#[cfg(test)]
mod tests {
    use super::truncate_name;

    /// OS device names are often multibyte ("Caméra FaceTime HD"); byte slicing panicked (#104).
    #[test]
    fn truncate_name_is_char_safe() {
        assert_eq!(truncate_name("Caméra FaceTime HD", 4), "Cam…");
        assert_eq!(truncate_name("Caméra FaceTime HD", 5), "Camé…");
        assert_eq!(truncate_name("Cam", 5), "Cam");
    }
}
