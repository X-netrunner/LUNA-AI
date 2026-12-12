//! adaptive.rs — Adaptive user policy, activity/power awareness, and
//! cross-stack security correlation for Luna + Halcyon + Firewall + Antivirus.
//!
//! Zero-LLM runtime checks:
//!   - Detects battery power and fullscreen/gaming windows so heavy background
//!     jobs (safety checks, system indexing, backups) defer until idle/AC.
//!   - Persists learned user preferences (`~/.local/share/luna/adaptive_policy.json`)
//!     so Luna personalizes Halcyon and security posture to the user's taste.
//!   - Correlates `ai-antivirus` unacked alerts with `ai-firewall` state in the
//!     background daemon without spamming duplicate notifications.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AdaptivePolicy {
    pub quiet_when_gaming: bool,
    pub defer_heavy_on_battery: bool,
    pub auto_adapt_halcyon: bool,
    pub preferred_mode: Option<String>,
    pub trusted_apps: Vec<String>,
    pub trusted_ports: Vec<u16>,
    pub halcyon_prefs: Vec<String>,
}

impl Default for AdaptivePolicy {
    fn default() -> Self {
        Self {
            quiet_when_gaming: true,
            defer_heavy_on_battery: true,
            auto_adapt_halcyon: true,
            preferred_mode: None,
            trusted_apps: Vec::new(),
            trusted_ports: Vec::new(),
            halcyon_prefs: Vec::new(),
        }
    }
}

impl AdaptivePolicy {
    pub fn path() -> PathBuf {
        dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("luna")
            .join("adaptive_policy.json")
    }

    pub fn load() -> Self {
        let p = Self::path();
        std::fs::read_to_string(&p)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        let p = Self::path();
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).context("Failed to create adaptive policy dir")?;
        }
        let json = serde_json::to_string_pretty(self)?;
        let tmp = p.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4()));
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, &p)?;
        Ok(())
    }

    pub fn prompt_block(&self) -> String {
        let mut items = Vec::new();
        if let Some(ref mode) = self.preferred_mode {
            items.push(format!("preferred_mode={mode}"));
        }
        if !self.trusted_apps.is_empty() {
            items.push(format!("trusted_apps={}", self.trusted_apps.join(", ")));
        }
        if !self.trusted_ports.is_empty() {
            let ports: Vec<String> = self.trusted_ports.iter().map(u16::to_string).collect();
            items.push(format!("trusted_ports={}", ports.join(", ")));
        }
        if !self.halcyon_prefs.is_empty() {
            items.push(format!("halcyon_prefs={}", self.halcyon_prefs.join("; ")));
        }
        if items.is_empty() {
            String::new()
        } else {
            format!("\n[Adaptive User Profile]\n- {}", items.join("\n- "))
        }
    }

    pub fn apply_action(&mut self, args: &serde_json::Value) -> Result<String> {
        let action = args["action"].as_str().unwrap_or("show").trim();
        let value = args["value"].as_str().unwrap_or("").trim();
        match action {
            "show" => Ok(serde_json::to_string_pretty(self)?),
            "trust_app" => {
                anyhow::ensure!(!value.is_empty(), "Pass value=<app_name>");
                if !self.trusted_apps.iter().any(|a| a == value) {
                    self.trusted_apps.push(value.to_string());
                    self.save()?;
                }
                Ok(format!("Trusted app '{value}' saved to adaptive policy."))
            }
            "untrust_app" => {
                self.trusted_apps.retain(|a| a != value);
                self.save()?;
                Ok(format!("Removed '{value}' from trusted apps."))
            }
            "trust_port" => {
                let port: u16 = value
                    .parse()
                    .map_err(|_| anyhow::anyhow!("Pass value=<port_number> (1..65535)"))?;
                anyhow::ensure!(port > 0, "Port must be > 0");
                if !self.trusted_ports.contains(&port) {
                    self.trusted_ports.push(port);
                    self.save()?;
                }
                Ok(format!("Trusted port {port} saved to adaptive policy."))
            }
            "untrust_port" => {
                let port: u16 = value
                    .parse()
                    .map_err(|_| anyhow::anyhow!("Pass value=<port_number>"))?;
                self.trusted_ports.retain(|p| *p != port);
                self.save()?;
                Ok(format!("Removed port {port} from trusted ports."))
            }
            "add_pref" => {
                anyhow::ensure!(!value.is_empty(), "Pass value=<preference>");
                if !self.halcyon_prefs.iter().any(|p| p == value) {
                    self.halcyon_prefs.push(value.to_string());
                    self.save()?;
                }
                Ok(format!("Saved Halcyon/user preference: '{value}'."))
            }
            "set_mode" => {
                self.preferred_mode = if value.is_empty() {
                    None
                } else {
                    Some(value.to_string())
                };
                self.save()?;
                Ok(format!("Preferred mode set to '{}'.", value))
            }
            "set_gaming_quiet" => {
                self.quiet_when_gaming = matches!(value, "true" | "1" | "on" | "yes");
                self.save()?;
                Ok(format!("quiet_when_gaming = {}", self.quiet_when_gaming))
            }
            "set_battery_defer" => {
                self.defer_heavy_on_battery = matches!(value, "true" | "1" | "on" | "yes");
                self.save()?;
                Ok(format!(
                    "defer_heavy_on_battery = {}",
                    self.defer_heavy_on_battery
                ))
            }
            other => anyhow::bail!(
                "Unknown adaptive_policy action '{other}'. Use: show, trust_app, untrust_app, \
                 trust_port, untrust_port, add_pref, set_mode, set_gaming_quiet, set_battery_defer"
            ),
        }
    }
}

pub fn is_on_battery() -> bool {
    let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("BAT") {
            continue;
        }
        if let Ok(status) = std::fs::read_to_string(entry.path().join("status")) {
            if status.trim().eq_ignore_ascii_case("Discharging") {
                return true;
            }
        }
    }
    false
}

pub async fn is_gaming_or_fullscreen() -> bool {
    if let Ok(Ok(output)) = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        tokio::process::Command::new("hyprctl")
            .args(["activewindow", "-j"])
            .stdin(std::process::Stdio::null())
            .output(),
    )
    .await
    {
        if output.status.success() {
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&output.stdout) {
                let fs = &v["fullscreen"];
                if fs.as_bool() == Some(true) || fs.as_i64().is_some_and(|n| n > 0) {
                    return true;
                }
            }
        }
    }
    false
}

/// Returns `Some(reason)` if heavy background jobs should wait.
pub async fn should_defer_heavy_work(policy: &AdaptivePolicy) -> Option<&'static str> {
    if policy.defer_heavy_on_battery && is_on_battery() {
        return Some("on battery power");
    }
    if policy.quiet_when_gaming && is_gaming_or_fullscreen().await {
        return Some("fullscreen/gaming active");
    }
    None
}

fn seen_alerts() -> &'static Mutex<HashSet<String>> {
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SEEN.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Inspects `ai-antivirus` unacked alerts and `ai-firewall` status (when
/// installed) and returns a single correlated summary if there is a *new*
/// unacknowledged security event.
pub async fn poll_security_correlation() -> Option<String> {
    if crate::update_guard::is_verified_update_active() {
        return None;
    }
    let caps = crate::capabilities::detect();
    let av = caps.ai_antivirus.as_ref()?;

    let out = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tokio::process::Command::new(av)
            .args(["alerts", "--unacked"])
            .stdin(std::process::Stdio::null())
            .output(),
    )
    .await
    .ok()?
    .ok()?;

    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut new_lines = Vec::new();
    {
        let mut seen = seen_alerts().lock().ok()?;
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let lower = line.to_ascii_lowercase();
            if lower.contains("no unacknowledged") || lower.starts_with("id ") || line.starts_with("---") || line.starts_with("===") {
                continue;
            }
            if (lower.contains("high") || lower.contains("critical") || lower.contains("medium"))
                && seen.insert(line.to_string())
            {
                new_lines.push(line.to_string());
            }
        }
    }

    if new_lines.is_empty() {
        return None;
    }

    let fw_note = if let Some(ref fw) = caps.ai_firewall {
        match tokio::time::timeout(
            std::time::Duration::from_secs(3),
            tokio::process::Command::new(fw)
                .args(["status"])
                .stdin(std::process::Stdio::null())
                .output(),
        )
        .await
        {
            Ok(Ok(o)) if o.status.success() => {
                let s = String::from_utf8_lossy(&o.stdout);
                let summary: Vec<&str> = s.lines().take(2).collect();
                if summary.is_empty() {
                    String::new()
                } else {
                    format!("\nFirewall: {}", summary.join(" | "))
                }
            }
            _ => String::new(),
        }
    } else {
        String::new()
    };

    Some(format!(
        "{} new unacknowledged alert(s):\n{}{}",
        new_lines.len(),
        new_lines.into_iter().take(3).collect::<Vec<_>>().join("\n"),
        fw_note
    ))
}

fn failed_services_seen() -> &'static Mutex<HashSet<String>> {
    static FAILED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    FAILED.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Checks core ecosystem systemd services and returns a diagnostic if any
/// enabled service entered `failed` state (suppressed during verified updates).
pub async fn check_service_health() -> Option<String> {
    if crate::update_guard::is_verified_update_active() {
        return None;
    }
    let units: &[(&str, bool)] = &[
        ("luna-whapp.service", true),
        ("ollama.service", false),
        ("ai-firewall.service", false),
        ("ai-antivirus-engined.service", false),
    ];

    let mut newly_failed = Vec::new();
    for &(unit, is_user) in units {
        let mut cmd = tokio::process::Command::new("systemctl");
        if is_user {
            cmd.arg("--user");
        }
        cmd.args(["is-failed", unit])
            .stdin(std::process::Stdio::null());
        let Ok(Ok(out)) =
            tokio::time::timeout(std::time::Duration::from_secs(2), cmd.output()).await
        else {
            continue;
        };
        let state = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if state == "failed" {
            let is_new = failed_services_seen()
                .lock()
                .map(|mut s| s.insert(unit.to_string()))
                .unwrap_or(false);
            if is_new {
                newly_failed.push(format!("{unit} is failed (check journalctl -u {unit})"));
            }
        } else if let Ok(mut s) = failed_services_seen().lock() {
            s.remove(unit);
        }
    }

    if newly_failed.is_empty() {
        None
    } else {
        Some(newly_failed.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_policy_defers_conservatively() {
        let p = AdaptivePolicy::default();
        assert!(p.quiet_when_gaming);
        assert!(p.defer_heavy_on_battery);
        assert!(p.auto_adapt_halcyon);
        assert!(p.prompt_block().is_empty());
    }

    #[test]
    fn prompt_block_includes_learned_preferences() {
        let p = AdaptivePolicy {
            preferred_mode: Some("cyber".into()),
            trusted_apps: vec!["zeditor".into()],
            trusted_ports: vec![11434],
            halcyon_prefs: vec!["compact bar".into()],
            ..Default::default()
        };
        let block = p.prompt_block();
        assert!(block.contains("preferred_mode=cyber"));
        assert!(block.contains("trusted_apps=zeditor"));
        assert!(block.contains("trusted_ports=11434"));
        assert!(block.contains("halcyon_prefs=compact bar"));
    }
}
