//! Effects: loading one onto the selected layer, pinning, making and
//! deleting them, and the shader editor.

use std::time::Instant;

use super::UiCommand;
use crate::app::App;
use crate::ui::panels::catalog_panel::CatalogDrop;

#[derive(Debug, Clone, PartialEq)]
pub enum EffectCommand {
    /// Load an effect onto the selected layer, by its place in the catalog.
    Load(usize),
    /// Put an effect on the stack, by name: the catalog may have been
    /// rescanned since it was sent (#3124).
    Place { name: String, at: CatalogDrop },
    /// Pin an effect by name, or unpin it when it is pinned.
    ToggleFavorite(String),
    /// Remove an effect's files from disk, by its place in the catalog.
    Delete(usize),
    /// Ask for a name for a new effect.
    PromptNew,
    /// Ask for a name for a copy of the selected layer's effect.
    PromptCopy,
    /// Make a new effect from the template.
    Create(String),
    /// Copy the selected layer's effect under a new name.
    Copy(String),
    /// Open the selected layer's shader in the editor.
    OpenEditor,
    /// Write the editor's tabs to disk.
    SaveEditor,
    /// Clear the shader error the status bar shows.
    DismissShaderError,
}

impl From<EffectCommand> for UiCommand {
    fn from(c: EffectCommand) -> Self {
        UiCommand::Effect(c)
    }
}

pub(super) fn apply(app: &mut App, command: EffectCommand) {
    match command {
        EffectCommand::Load(index) => load(app, index),
        EffectCommand::Place { name, at } => {
            let index = app
                .effect_loader
                .effects
                .iter()
                .position(|e| e.name == name);
            if index.is_some_and(|index| app.place_effect(index, at)) {
                app.preset_store.mark_dirty();
            }
        }
        EffectCommand::ToggleFavorite(name) => {
            toggle_favorite(&mut app.settings.favorite_effects, name);
            app.settings.save();
        }
        EffectCommand::Delete(index) => delete(app, index),
        EffectCommand::PromptNew => app.shader_editor.new_effect_prompt = true,
        EffectCommand::PromptCopy => {
            app.shader_editor.new_effect_prompt = true;
            app.shader_editor.copy_builtin_mode = true;
        }
        EffectCommand::Create(name) => {
            if let Err(e) = app.create_new_effect(&name) {
                log::error!("Failed to create effect: {e}");
                fail(app, format!("Create failed: {e}"));
            }
        }
        EffectCommand::Copy(name) => {
            if let Err(e) = app.copy_builtin_effect(&name) {
                log::error!("Failed to copy effect: {e}");
                fail(app, format!("Copy failed: {e}"));
            }
        }
        EffectCommand::OpenEditor => open_editor(app),
        EffectCommand::SaveEditor => save_editor(app),
        EffectCommand::DismissShaderError => {
            if let Some(e) = app.layer_stack.active_mut().and_then(|l| l.as_effect_mut()) {
                e.shader_error = None;
            }
            app.shader_editor.compile_error = None;
        }
    }
}

fn fail(app: &mut App, message: String) {
    app.status_error = Some((message, Instant::now()));
}

/// A locked layer keeps its effect.
fn load(app: &mut App, index: usize) {
    if app.layer_stack.active().is_some_and(|l| l.locked) {
        return;
    }
    app.load_effect(index);
    app.preset_store.mark_dirty();
}

/// Pin `name`, or unpin it when it is pinned.
fn toggle_favorite(favorites: &mut Vec<String>, name: String) {
    if !unpin(favorites, &name) {
        favorites.push(name);
    }
}

/// Unpin `name`. False when it was not pinned.
fn unpin(favorites: &mut Vec<String>, name: &str) -> bool {
    match favorites.iter().position(|f| f == name) {
        Some(at) => {
            favorites.remove(at);
            true
        }
        None => false,
    }
}

fn delete(app: &mut App, index: usize) {
    match app.effect_loader.delete_effect(index) {
        Ok(name) => {
            log::info!("Deleted effect: {name}");
            // A deleted effect can't stay pinned.
            if unpin(&mut app.settings.favorite_effects, &name) {
                app.settings.save();
            }
            // The editor may have been on the deleted effect.
            app.shader_editor.open = false;
            // The selected layer's effect index is into the list before the
            // rescan. The effect stays drawn and is gone from the catalog.
            app.effect_loader.current_effect = None;
        }
        Err(e) => {
            log::error!("Failed to delete effect: {e}");
            fail(app, format!("Delete failed: {e}"));
        }
    }
}

/// Open the first pass of the selected layer's effect, with its `.pfx` on
/// the other tab.
fn open_editor(app: &mut App) {
    let Some(index) = app.layer_stack.active().and_then(|l| l.effect_index()) else {
        return;
    };
    let Some(effect) = app.effect_loader.effects.get(index).cloned() else {
        return;
    };
    let passes = effect.normalized_passes();
    let Some(pass) = passes.first() else {
        return;
    };
    let path = app.effect_loader.resolve_shader_path(&pass.shader);
    let Ok(content) = std::fs::read_to_string(&path) else {
        log::error!("Could not read shader: {}", path.display());
        return;
    };
    app.shader_editor.open_file(&effect.name, path, content);
    if let Some(pfx_path) = &effect.source_path {
        if let Ok(pfx) = std::fs::read_to_string(pfx_path) {
            app.shader_editor.load_paired_pfx(pfx_path.clone(), pfx);
        }
    }
}

/// Write the tab showing, and the other tab when it has unsaved changes.
fn save_editor(app: &mut App) {
    if let Some(path) = app.shader_editor.file_path.clone() {
        match std::fs::write(&path, &app.shader_editor.code) {
            Ok(()) => {
                app.shader_editor.disk_content = app.shader_editor.code.clone();
                log::info!("Saved shader: {}", path.display());
            }
            Err(e) => {
                log::error!("Failed to save shader: {e}");
                fail(app, format!("Save failed: {e}"));
            }
        }
    }
    if !app.shader_editor.paired_is_dirty() {
        return;
    }
    if let Some(path) = app.shader_editor.paired_path.clone() {
        match std::fs::write(&path, &app.shader_editor.paired_content) {
            Ok(()) => {
                app.shader_editor.paired_disk_content = app.shader_editor.paired_content.clone();
                log::info!("Saved paired file: {}", path.display());
            }
            Err(e) => {
                log::error!("Failed to save paired file: {e}");
                fail(app, format!("Save failed: {e}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_toggle_unpins_and_keeps_the_others() {
        let mut pinned = vec!["Flux".to_string(), "Tide".to_string()];
        toggle_favorite(&mut pinned, "Sumi".into());
        assert_eq!(pinned, ["Flux", "Tide", "Sumi"]);
        toggle_favorite(&mut pinned, "Flux".into());
        assert_eq!(pinned, ["Tide", "Sumi"]);
        assert!(!unpin(&mut pinned, "Flux"));
        assert_eq!(pinned, ["Tide", "Sumi"]);
    }
}
