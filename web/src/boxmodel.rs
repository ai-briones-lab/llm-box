// SPDX-License-Identifier: GPL-3.0-or-later
//! One model for the whole box, not one per project: the router holds one model at a time
//! (`--models-max 1`), so two projects on two models would reload them at each message, and a
//! request for another model while one is working fails ("model name=… is not running").

use std::{io, path::PathBuf, sync::Mutex};

use crate::llama::{self, Model};

pub struct BoxModel {
    file: PathBuf,
    chosen: Mutex<Option<String>>,
    /// What the last `resolve` or `set` gave: the model Pis are put on.
    current: Mutex<Option<String>>,
}

impl BoxModel {
    pub fn load(file: PathBuf) -> Self {
        let chosen = std::fs::read_to_string(&file)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        BoxModel {
            file,
            current: Mutex::new(chosen.clone()),
            chosen: Mutex::new(chosen),
        }
    }

    /// The chosen model while the router has it; before any choice (or once it is gone), the
    /// one a new project would start with: `wanted`, else the loaded one, else the first.
    pub fn resolve(&self, models: &[Model], wanted: Option<&str>) -> Option<String> {
        let chosen = self.chosen.lock().unwrap().clone();
        let m = chosen
            .filter(|c| models.iter().any(|m| &m.id == c))
            .or_else(|| llama::default_model(models, wanted).map(String::from));
        if m.is_some() {
            *self.current.lock().unwrap() = m.clone();
        }
        m
    }

    pub fn current(&self) -> Option<String> {
        self.current.lock().unwrap().clone()
    }

    pub fn set(&self, id: &str) -> io::Result<()> {
        std::fs::write(&self.file, format!("{id}\n"))?;
        *self.chosen.lock().unwrap() = Some(id.to_string());
        *self.current.lock().unwrap() = Some(id.to_string());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(id: &str, loaded: bool) -> Model {
        Model {
            places: 1,
            id: id.into(),
            loaded,
            status: if loaded { "loaded" } else { "unloaded" }.into(),
            context: 4096,
            compact_at: 3072,
            chat_only: false,
        }
    }

    #[test]
    fn the_choice_is_kept_while_the_router_has_it() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("model");
        let models = [m("a", false), m("b", true)];
        let b = BoxModel::load(file.clone());
        assert_eq!(
            b.resolve(&models, None).as_deref(),
            Some("b"),
            "the loaded one"
        );
        assert_eq!(b.resolve(&models, Some("a")).as_deref(), Some("a"));
        b.set("a").unwrap();
        assert_eq!(b.resolve(&models, None).as_deref(), Some("a"));
        let again = BoxModel::load(file);
        assert_eq!(
            again.resolve(&models, None).as_deref(),
            Some("a"),
            "kept on disk"
        );
        assert_eq!(
            again.resolve(&models[1..], None).as_deref(),
            Some("b"),
            "gone: fallback"
        );
        assert_eq!(again.current().as_deref(), Some("b"));
        assert_eq!(again.resolve(&[], None), None);
        assert_eq!(
            again.current().as_deref(),
            Some("b"),
            "kept when the router has nothing"
        );
    }
}
