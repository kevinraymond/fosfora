//! How the interface looks: its theme and its scale.

use std::time::Instant;

use super::UiCommand;
use crate::app::App;
use crate::ui::panels::appearance_panel::clamp_scale;
use crate::ui::theme::{ThemeMode, custom};

#[derive(Debug, Clone, PartialEq)]
pub enum AppearanceCommand {
    UseTheme(ThemeMode),
    /// Save the theme in use as a new file in the themes folder, and use it.
    SaveThemeCopy,
    OpenThemesFolder,
    /// Read the themes folder again.
    ReloadThemes,
    /// Set the interface scale, 1.0 for 100 %.
    Scale(f32),
}

impl From<AppearanceCommand> for UiCommand {
    fn from(c: AppearanceCommand) -> Self {
        UiCommand::Appearance(c)
    }
}

pub(super) fn apply(app: &mut App, command: AppearanceCommand) {
    use AppearanceCommand as C;
    let themes = custom::themes_dir();
    let mut pick = None;
    let mut relisted = false;
    match command {
        C::UseTheme(theme) => pick = Some(theme),
        C::ReloadThemes => {
            app.custom_themes = custom::load_dir(&themes);
            relisted = true;
            pick = Some(app.settings.theme.clone());
        }
        C::SaveThemeCopy => {
            relisted = true;
            let name = format!(
                "{} copy",
                app.settings.theme.display_name(&app.custom_themes)
            );
            match custom::write_new(&themes, &name, &app.egui_overlay.palette) {
                Ok(path) => {
                    log::info!("theme saved to {}", path.display());
                    app.custom_themes = custom::load_dir(&themes);
                    pick = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .map(|s| ThemeMode::Custom(s.into()));
                }
                Err(e) => fail(app, format!("Could not save the theme: {e}")),
            }
        }
        C::OpenThemesFolder => {
            if let Err(e) = custom::reveal(&themes) {
                fail(app, format!("Could not open the themes folder: {e}"));
            }
        }
        C::Scale(scale) => return app.sync_interface_scale(Some(scale)),
    }
    if relisted {
        custom::publish(&app.egui_overlay.context(), &app.custom_themes);
    }
    if let Some(theme) = pick {
        app.egui_overlay
            .set_palette(theme.palette(&app.custom_themes));
        if theme != app.settings.theme {
            app.settings.theme = theme;
            app.settings.save();
        }
    }
}

fn fail(app: &mut App, message: String) {
    app.status_error = Some((message, Instant::now()));
}

/// The scale to hold, from one the interface asked for or else egui's zoom,
/// kept inside the slider's range.
fn wanted_scale(asked: Option<f32>, zoom: f32) -> f32 {
    clamp_scale(asked.unwrap_or(zoom))
}

impl App {
    /// Keep egui's zoom and the saved scale on one value (#3125). The
    /// slider asks for a scale; Ctrl +/− change egui's zoom directly, so
    /// with nothing asked the zoom is followed, clamped to the slider's
    /// range. A new zoom lands at the next pass, so call this once a frame:
    /// a second call would read the zoom from before the first.
    pub fn sync_interface_scale(&mut self, asked: Option<f32>) {
        let ctx = self.egui_overlay.context();
        let zoom = ctx.zoom_factor();
        let want = wanted_scale(asked, zoom);
        #[expect(
            clippy::float_cmp,
            reason = "change detection: any edit, however small, is stored"
        )]
        if want != zoom {
            ctx.set_zoom_factor(want);
        }
        #[expect(
            clippy::float_cmp,
            reason = "change detection: any edit, however small, is stored"
        )]
        if want != self.settings.ui_scale {
            self.settings.ui_scale = want;
            self.settings.save();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_asked_scale_wins_over_the_zoom_and_both_are_clamped() {
        assert_eq!(wanted_scale(Some(1.5), 1.0), 1.5);
        assert_eq!(wanted_scale(None, 1.2), 1.2);
        assert_eq!(wanted_scale(None, 3.0), 2.0);
        assert_eq!(wanted_scale(Some(0.1), 1.0), 0.8);
        assert_eq!(wanted_scale(Some(f32::NAN), 1.5), 1.0);
    }
}
