//! daemon/cleanup.rs — Disk hygiene
//!
//! Measures reclaimable space and either cleans (auto mode) or reports
//! (notify mode). Only ever touches four safe locations: the pacman
//! package cache, ~/.cache files older than N days, the trash, and
//! systemd journals.

use crate::config::LunaConfig;
use anyhow::Result;
use std::time::{Duration, Instant};

use super::sh;

struct DiskUsage {
    used_pct: u32,
    pacman_cache_mb: u64,
    user_cache_mb: u64,
    trash_mb: u64,
}

/// One disk-hygiene cycle: measure, then act according to cleanup_mode.
pub(crate) async fn disk_cycle(
    config: &LunaConfig,
    last_cleanup: &mut Option<Instant>,
    last_notify: &mut Option<Instant>,
) -> Result<()> {
    let usage = measure_disk(&config.daemon.pacman_cache_keep.to_string()).await;

    // Auto mode: actually clean when / crosses the proactive threshold.
    // One-hour cooldown between runs.
    if config.daemon.cleanup_mode == "auto"
        && usage.used_pct >= config.proactive.disk_full_threshold
    {
        let cooled = last_cleanup
            .map(|t| t.elapsed() > Duration::from_secs(3600))
            .unwrap_or(true);
        if cooled {
            // ANNOUNCE BEFORE ACTING — one message listing what's about to
            // happen, then clean, then the after-summary below.
            super::notify(
                "Luna — about to act",
                &format!(
                    "Disk is at {}% — I'm cleaning up:\n- pacman cache (keep last {} versions)\n\
                     - ~/.cache older than {} days\n- trash older than {} days\n\
                     - systemd journals (vacuum > {} days)",
                    usage.used_pct,
                    config.daemon.pacman_cache_keep,
                    config.daemon.cache_max_age_days,
                    config.daemon.trash_max_age_days,
                    config.daemon.journal_vacuum_days
                ),
            )
            .await;
            let sudo = config.agent.sudo_password.as_deref();
            let freed = run_cleanup(config, sudo).await;
            *last_cleanup = Some(Instant::now());
            if freed.reclaimed_mb > 0 {
                super::notify(
                    "Luna daemon",
                    &format!(
                        "Disk was {}% full — cleaned {} MiB:\n{}",
                        usage.used_pct,
                        freed.reclaimed_mb,
                        freed.actions.join("\n")
                    ),
                )
                .await;
            }
        }
        return Ok(());
    }

    // Notify mode: report reclaimable space, change nothing.
    if config.daemon.cleanup_mode != "auto" {
        let potential = usage.pacman_cache_mb + usage.user_cache_mb + usage.trash_mb;
        let worth_it = potential >= config.daemon.min_notify_mb;
        let cooled = last_notify
            .map(|t| t.elapsed() > Duration::from_secs(24 * 3600))
            .unwrap_or(true);
        if worth_it && cooled {
            super::notify(
                "Luna daemon",
                &format!(
                    "Reclaimable space: {} MiB\n- pacman cache: {} MiB (say 'clean pacman cache')\n\
                     - ~/.cache: {} MiB older than {}d (say 'clean caches')\n\
                     - trash: {} MiB older than {}d (say 'empty trash')",
                    potential,
                    usage.pacman_cache_mb,
                    usage.user_cache_mb,
                    config.daemon.cache_max_age_days,
                    usage.trash_mb,
                    config.daemon.trash_max_age_days,
                ),
            )
            .await;
            *last_notify = Some(Instant::now());
        }
    }

    Ok(())
}

async fn measure_disk(_keep: &str) -> DiskUsage {
    let used_pct = sh("df -h / | awk 'NR==2 {print $5}' | tr -d '%'")
        .await
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);

    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    DiskUsage {
        used_pct,
        pacman_cache_mb: size_of("/var/cache/pacman/pkg").await,
        user_cache_mb: size_of(&format!("{}/.cache", home)).await,
        trash_mb: size_of(&format!("{}/.local/share/Trash", home)).await,
    }
}

struct CleanupResult {
    reclaimed_mb: u64,
    actions: Vec<String>,
}

/// Actually delete things — only ever touches the four safe locations.
async fn run_cleanup(config: &LunaConfig, sudo: Option<&str>) -> CleanupResult {
    let mut result = CleanupResult {
        reclaimed_mb: 0,
        actions: Vec::new(),
    };
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    let safe_home = home.replace('\'', "'\\''");

    let before_pacman = size_of("/var/cache/pacman/pkg").await;
    let before_cache = size_of(&format!("{}/.cache", home)).await;
    let before_trash = size_of(&format!("{}/.local/share/Trash", home)).await;

    // 1. pacman cache — official paccache tool keeps N versions
    if let Some(pass) = sudo {
        let keep = config.daemon.pacman_cache_keep;
        let rk_arg = format!("-rk{}", keep);
        let ok1 = sudo_run(pass, &["paccache", &rk_arg]).await.is_ok();
        let ok2 = sudo_run(pass, &["paccache", "-ruk0"]).await.is_ok();
        if ok1 || ok2 {
            let after = size_of("/var/cache/pacman/pkg").await;
            if before_pacman > after {
                result
                    .actions
                    .push(format!("pacman cache: {} MiB freed", before_pacman - after));
                result.reclaimed_mb += before_pacman - after;
            }
        }
    } else {
        tracing::debug!("No sudo password in config — skipping pacman cache");
    }

    // 2. user cache — files untouched for cache_max_age_days
    let days = config.daemon.cache_max_age_days;
    let _ = sh(&format!(
        "find '{}/.cache' -type f -mtime +{} -delete 2>/dev/null",
        safe_home, days
    ))
    .await;
    let after_cache = size_of(&format!("{}/.cache", home)).await;
    if before_cache > after_cache {
        result.actions.push(format!(
            "~/.cache: {} MiB freed",
            before_cache - after_cache
        ));
        result.reclaimed_mb += before_cache - after_cache;
    }

    // 3. trash — items older than trash_max_age_days (files + info sidecars)
    let tdays = config.daemon.trash_max_age_days;
    let _ = sh(&format!(
        "find '{}/.local/share/Trash/files' -mindepth 1 -mtime +{} \
         -exec rm -rf {{}} + 2>/dev/null; \
         find '{}/.local/share/Trash/info' -name '*.trashinfo' -mtime +{} -delete 2>/dev/null",
        safe_home, tdays, safe_home, tdays
    ))
    .await;
    let after_trash = size_of(&format!("{}/.local/share/Trash", home)).await;
    if before_trash > after_trash {
        result
            .actions
            .push(format!("trash: {} MiB freed", before_trash - after_trash));
        result.reclaimed_mb += before_trash - after_trash;
    }

    // 4. journal vacuum — system logs (needs sudo)
    if let Some(pass) = sudo {
        let days = config.daemon.journal_vacuum_days;
        let vac_arg = format!("--vacuum-time={}d", days);
        if let Ok(out) = sudo_run(pass, &["journalctl", &vac_arg]).await {
            if let Some(last) = out.lines().last().map(str::trim) {
                if !last.is_empty() && !last.contains("No files") {
                    result.actions.push(format!("journals: {}", last));
                }
            }
        }
    }

    tracing::info!(
        "Cleanup reclaimed ~{} MiB: {}",
        result.reclaimed_mb,
        result.actions.join("; ")
    );
    result
}

async fn size_of(path: &str) -> u64 {
    sh(&format!("du -sm '{}' 2>/dev/null | cut -f1", path))
        .await
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

// ── Orphaned packages (pacman -Qdtq) ─────────────────────────────────────────
// With orphan_cleanup_days = 0 the daemon only notifies once per run. With a
// positive value it stamps a "first seen" marker the day orphans appear and
// auto-removes them (via sudo pacman -Rns) once that window elapses, then
// forgets the marker so a later batch gets its own grace period. Packages in
// [daemon] orphan_keep are never touched.

pub(crate) async fn orphans_cycle(config: &LunaConfig) -> Result<()> {
    // Collect orphans and drop everything on the keep-list.
    let raw = sh("pacman -Qtdq 2>/dev/null").await.unwrap_or_default();
    let mut orphans: Vec<String> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    orphans.retain(|p| !config.daemon.orphan_keep.iter().any(|k| k == p));
    orphans.sort();

    if orphans.is_empty() {
        super::job_forget("orphans");
        return Ok(());
    }

    let n = orphans.len();
    let grace = config.daemon.orphan_cleanup_days;

    let list = |pkgs: &[String]| pkgs.join(" ");
    let prompt = |pkgs: &[String]| {
        format!(
            "{} orphaned package(s) found: {}. Say 'sudo pacman -Rns --noconfirm {}' to remove them.",
            n,
            list(pkgs),
            list(pkgs)
        )
    };

    // Notify-only mode: report once per daemon run, touch nothing.
    if grace == 0 {
        use std::sync::atomic::{AtomicBool, Ordering};
        static ONCE: AtomicBool = AtomicBool::new(false);
        if !ONCE.swap(true, Ordering::Relaxed) {
            super::notify("Luna daemon", &prompt(&orphans)).await;
        }
        return Ok(());
    }

    // Grace mode: give the user time to intervene before auto-cleaning.
    match super::job_marker_age("orphans") {
        None => {
            super::job_done("orphans");
            super::notify(
                "Luna daemon",
                &format!(
                    "{} orphaned package(s) found. They will be auto-removed in {} days — \
                     set [daemon] orphan_cleanup_days = 0 to only be notified, or add any \
                     you want to keep to orphan_keep.\n{}",
                    n,
                    grace,
                    prompt(&orphans)
                ),
            )
            .await;
        }
        Some(age) if (age as u32) < grace => {
            // Still inside the grace window — wait.
        }
        Some(_) => match config.agent.sudo_password.as_deref() {
            Some(pass) => {
                let safe = pass.replace('\'', "'\\''");
                let cmd = format!(
                    "echo '{}' | sudo -S pacman -Rns --noconfirm {} >/dev/null 2>&1; echo RC=$?",
                    safe,
                    list(&orphans)
                );
                match sh(&cmd).await {
                    Ok(out) if out.trim().ends_with("RC=0") => {
                        super::job_forget("orphans");
                        super::notify(
                            "Luna daemon",
                            &format!("Auto-removed {} orphaned package(s): {}", n, list(&orphans)),
                        )
                        .await;
                    }
                    Ok(out) => {
                        let rc = out.trim().rsplit("RC=").next().unwrap_or("?");
                        super::notify(
                            "Luna daemon",
                            &format!(
                                "Tried to auto-remove {} orphaned package(s) but pacman \
                                     exited with status {rc} — check manually.\n{}",
                                n,
                                prompt(&orphans)
                            ),
                        )
                        .await;
                    }
                    Err(e) => {
                        super::notify(
                            "Luna daemon",
                            &format!(
                                "Tried to auto-remove {} orphaned package(s) but the \
                                     removal command failed: {}",
                                n, e
                            ),
                        )
                        .await;
                    }
                }
            }
            None => {
                super::notify(
                    "Luna daemon",
                    &format!(
                        "{} orphaned package(s) are due for automatic removal, but no sudo \
                             password is configured. Add [agent] sudo_password to luna.toml \
                             (ironically the same requirement as the WhatsApp bridge).\n{}",
                        n,
                        prompt(&orphans)
                    ),
                )
                .await;
            }
        },
    }

    Ok(())
}

async fn sudo_run(pass: &str, args: &[&str]) -> Result<String> {
    use tokio::io::AsyncWriteExt;
    let mut child = tokio::process::Command::new("sudo")
        .arg("-S")
        .arg("-p")
        .arg("")
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(format!("{}\n", pass).as_bytes()).await;
    }
    let out = child.wait_with_output().await?;
    if !out.status.success() {
        anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}
