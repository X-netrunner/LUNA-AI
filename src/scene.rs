//! scene.rs — Coordinated desktop/security scene modes (`coding`, `gaming`,
//! `lockdown`, `normal`) across Halcyon, adaptive policy, music, and sysmode.

use anyhow::{bail, Result};
use serde_json::json;

pub async fn apply_scene(mode: &str, sudo_pass: Option<&str>) -> Result<String> {
    let m = mode.trim().to_ascii_lowercase();
    if !matches!(m.as_str(), "coding" | "gaming" | "lockdown" | "normal") {
        bail!("Unknown scene '{mode}'. Choose: coding, gaming, lockdown, normal");
    }

    let mut policy = crate::adaptive::AdaptivePolicy::load();
    policy.preferred_mode = Some(m.clone());
    if m == "gaming" {
        policy.quiet_when_gaming = true;
    }
    policy.save()?;

    let mut notes = vec![format!("Adaptive profile set to '{m}'")];
    let caps = crate::capabilities::detect();

    if caps.halcyon {
        match m.as_str() {
            "gaming" => {
                let _ = crate::tools::halcyon::call(
                    "do",
                    &json!({"action": "gaming", "args": ["on"]}),
                    None,
                )
                .await;
                let _ = crate::tools::halcyon::call(
                    "do",
                    &json!({"action": "dnd", "args": ["on"]}),
                    None,
                )
                .await;
                notes.push("Halcyon gaming mode & DND requested".into());
            }
            "coding" => {
                let _ = crate::tools::halcyon::call(
                    "do",
                    &json!({"action": "dnd", "args": ["on"]}),
                    None,
                )
                .await;
                notes.push("Halcyon DND requested for coding focus".into());
            }
            "normal" => {
                let _ = crate::tools::halcyon::call(
                    "do",
                    &json!({"action": "gaming", "args": ["off"]}),
                    None,
                )
                .await;
                let _ = crate::tools::halcyon::call(
                    "do",
                    &json!({"action": "dnd", "args": ["off"]}),
                    None,
                )
                .await;
                notes.push("Halcyon gaming mode & DND cleared".into());
            }
            _ => {}
        }
    }

    if m == "lockdown" && caps.sysmode.is_some() && sudo_pass.is_some() {
        let cfg = crate::config::SysmodeConfig::default();
        match crate::tools::sysmode::switch_mode(&cfg, "lockdown", None, sudo_pass).await {
            Ok(_) => notes.push("sysmode switched to lockdown".into()),
            Err(e) => notes.push(format!("sysmode lockdown skipped: {e}")),
        }
    }

    if let Some(ref mp) = caps.music_player {
        if mp.contains("playerctl") && (m == "gaming" || m == "lockdown") {
            let _ = tokio::process::Command::new("playerctl")
                .arg("pause")
                .stdin(std::process::Stdio::null())
                .output()
                .await;
        }
    }

    Ok(notes.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rejects_unknown_scene() {
        assert!(apply_scene("party", None).await.is_err());
    }
}
