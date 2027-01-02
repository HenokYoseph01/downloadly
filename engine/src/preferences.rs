use crate::{ManagerError, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Accent {
    #[default]
    Mint,
    Ocean,
    Iris,
    Rose,
    #[serde(alias = "crimson")]
    Wine,
    Amber,
    Lime,
    Tropical,
    Teal,
    Vintage,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Preferences {
    pub directory: Option<PathBuf>,
    pub connections: usize,
    pub adaptive_connections: bool,
    pub jobs: usize,
    pub speed_kbps: u32,
    pub auto_start: bool,
    pub notifications: bool,
    pub tray: bool,
    pub light: bool,
    // The original service rejects unknown values of "accent". A new key
    // lets it ignore newer colors while we can still read every old choice.
    #[serde(rename = "color_theme", alias = "accent")]
    pub accent: Accent,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            directory: None,
            connections: 8,
            adaptive_connections: true,
            jobs: 2,
            speed_kbps: 0,
            auto_start: true,
            notifications: false,
            tray: false,
            light: false,
            accent: Accent::default(),
        }
    }
}

impl Preferences {
    pub(crate) fn check_limits(&self) -> Result<()> {
        if !(1..=crate::MAX_CONNECTIONS).contains(&self.connections)
            || !(1..=16).contains(&self.jobs)
        {
            return Err(ManagerError::Invalid(
                "Connections and simultaneous downloads must be between 1 and 16".into(),
            ));
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        self.check_limits()?;
        if let Some(path) = &self.directory {
            if !path.is_absolute() || !path.is_dir() {
                return Err(ManagerError::Invalid(
                    "Choose an existing download folder".into(),
                ));
            }
        }
        Ok(())
    }
}
