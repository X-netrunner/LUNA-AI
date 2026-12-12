//! update_guard.rs — Strict official-source verification for Halcyon ecosystem
//! updates, plus a TTL-bounded quiet window so verified updates do not trigger
//! false-positive antivirus/watchdog warnings.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const OFFICIAL_OWNER: &str = "X-netrunner";
const OFFICIAL_REPOS: &[&str] = &[
    "Halcyon",
    "LUNA-AI",
    "ai-firewall",
    "ai-antivirus",
    "halcyon-music",
];
const UPDATE_TTL_SECS: u64 = 1200; // 20 minutes

#[derive(Debug, Clone, Serialize, Deserialize)]
struct UpdateMarker {
    repo: String,
    url: String,
    started_epoch: u64,
}

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn marker_path() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("luna")
        .join("halcyon-update.lock")
}

/// Strictly validates that `raw_url` points to an official `X-netrunner`
/// Halcyon ecosystem repository over HTTPS or SSH. Anything else returns an
/// error to prevent tampered or third-party update sources.
pub fn verify_official_url(raw_url: &str) -> Result<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        bail!("Refused empty update URL — only official X-netrunner Halcyon sources are allowed.");
    }

    let repo_part = if let Some(rest) = trimmed.strip_prefix("https://github.com/") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix("git@github.com:") {
        rest
    } else {
        bail!(
            "Untrusted update source '{trimmed}': only official https://github.com/{OFFICIAL_OWNER}/... \
             or git@github.com:{OFFICIAL_OWNER}/... URLs are allowed."
        );
    };

    if repo_part.contains('?') || repo_part.contains('#') || repo_part.contains("..") {
        bail!("Tampered or malformed update URL '{trimmed}'.");
    }

    let clean = repo_part.trim_end_matches('/').trim_end_matches(".git");
    let Some((owner, repo)) = clean.split_once('/') else {
        bail!("Invalid GitHub repository path in '{trimmed}'.");
    };
    if repo.contains('/') {
        bail!("Unexpected extra path segments in update URL '{trimmed}'.");
    }
    if owner != OFFICIAL_OWNER {
        bail!(
            "Untrusted repository owner '{owner}' in '{trimmed}': expected '{OFFICIAL_OWNER}'."
        );
    }
    if !OFFICIAL_REPOS.contains(&repo) {
        bail!(
            "Repository '{repo}' is not an official Halcyon ecosystem repo ({}).",
            OFFICIAL_REPOS.join(", ")
        );
    }

    Ok(repo.to_string())
}

pub fn verify_repo_origin(repo_dir: &Path) -> Result<(String, String)> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(["remote", "get-url", "origin"])
        .output()
        .with_context(|| format!("Failed to inspect git remote for {}", repo_dir.display()))?;
    if !out.status.success() {
        bail!(
            "Could not read git origin for {}: {}",
            repo_dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let url = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let repo = verify_official_url(&url)?;
    Ok((repo, url))
}

pub fn begin_verified_update(repo: &str, url: &str) -> Result<()> {
    verify_official_url(url)?;
    let path = marker_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let marker = UpdateMarker {
        repo: repo.to_string(),
        url: url.to_string(),
        started_epoch: now_epoch(),
    };
    let tmp = path.with_extension(format!("lock.{}.tmp", uuid::Uuid::new_v4()));
    std::fs::write(&tmp, serde_json::to_string(&marker)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn end_verified_update() {
    let _ = std::fs::remove_file(marker_path());
}

/// True only when an active update marker exists, has not expired, AND still
/// verifies against the official `X-netrunner` allowlist.
pub fn is_verified_update_active() -> bool {
    let Ok(raw) = std::fs::read_to_string(marker_path()) else {
        return false;
    };
    let Ok(marker) = serde_json::from_str::<UpdateMarker>(&raw) else {
        return false;
    };
    if now_epoch().saturating_sub(marker.started_epoch) > UPDATE_TTL_SECS {
        end_verified_update();
        return false;
    }
    verify_official_url(&marker.url).is_ok()
}

fn find_repo_dir(target: &str) -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    let mut candidates = Vec::new();
    if target.eq_ignore_ascii_case("halcyon") {
        if let Some(h) = std::env::var_os("HALCYON_DIR") {
            candidates.push(PathBuf::from(h));
        }
        candidates.push(home.join(".config/Halcyon"));
        candidates.push(home.join("Projects/Halcyon"));
    } else {
        candidates.push(home.join("Projects").join(target));
        candidates.push(home.join(".local/src").join(target));
    }
    candidates.into_iter().find(|p| p.join(".git").exists())
}

pub async fn run_tool(args: &serde_json::Value) -> Result<String> {
    let action = args["action"].as_str().unwrap_or("status").trim();
    let target = args["target"].as_str().unwrap_or("Halcyon").trim();
    let url_override = args["url"].as_str().map(str::trim).filter(|s| !s.is_empty());

    if let Some(u) = url_override {
        verify_official_url(u)?;
    }

    match action {
        "status" => Ok(format!(
            "verified_update_active={}",
            is_verified_update_active()
        )),
        "verify" => {
            let dir = find_repo_dir(target)
                .with_context(|| format!("Repository '{target}' not found on disk"))?;
            let (repo, url) = verify_repo_origin(&dir)?;
            Ok(format!("Verified official repo '{repo}' ({url}) at {}", dir.display()))
        }
        "update" => {
            let dir = find_repo_dir(target)
                .with_context(|| format!("Repository '{target}' not found on disk"))?;
            let (repo, url) = verify_repo_origin(&dir)?;
            if let Some(u) = url_override {
                let req_repo = verify_official_url(u)?;
                if req_repo != repo {
                    bail!("URL '{u}' does not match local repository '{repo}'");
                }
            }

            begin_verified_update(&repo, &url)?;
            let pull_res = tokio::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(["pull", "--ff-only", "origin"])
                .stdin(std::process::Stdio::null())
                .output()
                .await;
            end_verified_update();

            let out = pull_res.context("Failed to run git pull")?;
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
            .trim()
            .to_string();
            if !out.status.success() {
                bail!("Official update for '{repo}' failed: {text}");
            }
            Ok(format!("Updated official repo '{repo}' ({url}):\n{text}"))
        }
        other => bail!("Unknown halcyon_update action '{other}'. Use: status, verify, update"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_official_x_netrunner_urls() {
        assert_eq!(
            verify_official_url("https://github.com/X-netrunner/Halcyon.git").unwrap(),
            "Halcyon"
        );
        assert_eq!(
            verify_official_url("https://github.com/X-netrunner/LUNA-AI").unwrap(),
            "LUNA-AI"
        );
        assert_eq!(
            verify_official_url("git@github.com:X-netrunner/ai-firewall.git").unwrap(),
            "ai-firewall"
        );
    }

    #[test]
    fn rejects_tampered_or_unofficial_urls() {
        assert!(verify_official_url("http://github.com/X-netrunner/Halcyon").is_err());
        assert!(verify_official_url("https://github.com/other/Halcyon").is_err());
        assert!(verify_official_url("https://evil.com/X-netrunner/Halcyon").is_err());
        assert!(verify_official_url("https://github.com/X-netrunner/unknown-repo").is_err());
        assert!(verify_official_url("https://github.com/X-netrunner/Halcyon?token=1").is_err());
    }
}
