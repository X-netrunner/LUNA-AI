//! capabilities.rs — Auto-discovers Halcyon and standalone ecosystem components
//! (`ai-firewall`, `ai-antivirus`, `sysmode`, `halcyon-music`/MPRIS, file manager).
//!
//! Supports two deployment modes transparently:
//!   1. Standalone: User installs Luna alongside `ai-firewall` / `ai-antivirus` /
//!      music / file manager without Halcyon. Luna detects them and connects directly.
//!   2. Full Halcyon: Halcyon is present and ties everything together; Luna adapts
//!      Halcyon's UI/settings/security posture to personalize the desktop for the user.

use std::path::PathBuf;
use std::sync::OnceLock;

#[derive(Debug, Clone, Default)]
pub struct Capabilities {
    pub halcyon: bool,
    pub ai_firewall: Option<PathBuf>,
    pub ai_antivirus: Option<PathBuf>,
    pub sysmode: Option<PathBuf>,
    pub music_player: Option<String>,
    pub file_manager: Option<String>,
}

static DETECTED: OnceLock<Capabilities> = OnceLock::new();

pub fn detect() -> &'static Capabilities {
    DETECTED.get_or_init(probe)
}

pub fn probe() -> Capabilities {
    let halcyon = crate::tools::halcyon::script_path().is_some();
    let ai_firewall = find_bin("ai-firewall")
        .or_else(|| existing_file("/usr/local/bin/ai-firewall"))
        .or_else(|| existing_file("/usr/bin/ai-firewall"));
    let ai_antivirus = find_bin("ai-antivirus")
        .or_else(|| existing_file("/usr/local/bin/ai-antivirus"))
        .or_else(|| existing_file("/usr/bin/ai-antivirus"));
    let sysmode = find_bin("sysmode").or_else(|| existing_file("/usr/local/bin/sysmode"));

    let music_player = if find_bin("halcyon-music").is_some() {
        Some("halcyon-music".into())
    } else if find_bin("playerctl").is_some() {
        Some("mpris/playerctl".into())
    } else {
        None
    };

    let file_manager = ["halcyon-files", "dolphin", "nemo", "thunar", "nautilus", "xdg-open"]
        .into_iter()
        .find(|b| find_bin(b).is_some())
        .map(str::to_string);

    Capabilities {
        halcyon,
        ai_firewall,
        ai_antivirus,
        sysmode,
        music_player,
        file_manager,
    }
}

fn existing_file(p: &str) -> Option<PathBuf> {
    let path = PathBuf::from(p);
    path.is_file().then_some(path)
}

fn find_bin(name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(home) = dirs::home_dir() {
        dirs.push(home.join(".local/bin"));
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path_var));
    }
    for dir in dirs {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

impl Capabilities {
    pub fn has_defense_suite(&self) -> bool {
        self.ai_firewall.is_some() || self.ai_antivirus.is_some()
    }

    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.halcyon {
            parts.push("halcyon");
        }
        if self.ai_firewall.is_some() {
            parts.push("ai-firewall");
        }
        if self.ai_antivirus.is_some() {
            parts.push("ai-antivirus");
        }
        if self.sysmode.is_some() {
            parts.push("sysmode");
        }
        if self.music_player.is_some() {
            parts.push("music");
        }
        if self.file_manager.is_some() {
            parts.push("files");
        }
        if parts.is_empty() {
            "core".into()
        } else {
            parts.join(", ")
        }
    }

    pub fn prompt_block(&self) -> String {
        let mut lines = Vec::new();
        if self.halcyon {
            lines.push(
                "- Halcyon desktop is connected: adapt Halcyon settings, themes, notes, \
                 calendar, and security posture to the user's preferences using \
                 halcyon_info / halcyon_do / halcyon_security."
                    .to_string(),
            );
        } else if self.has_defense_suite() {
            lines.push(
                "- Standalone mode (no Halcyon): Luna is connected directly to the local \
                 defense tools. Use halcyon_info (firewall / antivirus / overview) to read \
                 status & alerts, and halcyon_security (fw-ban, fw-unban, fw-open, fw-close, \
                 av-scan, av-ack, av-exception) to manage them."
                    .to_string(),
            );
        }
        if let Some(ref fm) = self.file_manager {
            lines.push(format!("- File manager available: {fm}"));
        }
        if let Some(ref mp) = self.music_player {
            lines.push(format!("- Music control available: {mp}"));
        }
        if lines.is_empty() {
            String::new()
        } else {
            format!("\n[Connected Ecosystem: {}]\n{}", self.summary(), lines.join("\n"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_formats_connected_components() {
        let caps = Capabilities {
            halcyon: false,
            ai_firewall: Some(PathBuf::from("/usr/bin/ai-firewall")),
            ai_antivirus: Some(PathBuf::from("/usr/bin/ai-antivirus")),
            sysmode: None,
            music_player: Some("playerctl".into()),
            file_manager: None,
        };
        assert_eq!(caps.summary(), "ai-firewall, ai-antivirus, music");
        assert!(caps.has_defense_suite());
        assert!(caps.prompt_block().contains("Standalone mode"));
    }

    #[test]
    fn halcyon_mode_mentions_adaptation() {
        let caps = Capabilities {
            halcyon: true,
            ..Default::default()
        };
        assert!(caps.prompt_block().contains("Halcyon desktop is connected"));
    }
}
