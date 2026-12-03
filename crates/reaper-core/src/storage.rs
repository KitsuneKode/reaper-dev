use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub const DEFAULT_PROXY_CACHE_MAX_BYTES: u64 = 10 * 1024 * 1024 * 1024; // 10 GiB
pub const DEFAULT_PROXY_CACHE_TTL_DAYS: u64 = 14;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CacheSweepReport {
    pub removed_files: usize,
    pub freed_bytes: u64,
    pub remaining_bytes: u64,
}

fn is_disposable_proxy_artifact(name: &str) -> bool {
    name.ends_with(".proxy.mp4") || name.ends_with(".proxy.mp4.part")
}

/// Sweeps expired and over-quota disposable preview proxies in `cache_dir` using mtime LRU.
/// Never touches original recordings in `$XDG_DATA_HOME/reaper/media`.
pub fn sweep_proxy_cache(cache_dir: &Path, max_bytes: u64, max_age: Duration) -> CacheSweepReport {
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return CacheSweepReport {
            removed_files: 0,
            freed_bytes: 0,
            remaining_bytes: 0,
        };
    };
    let now = SystemTime::now();
    let mut candidates: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut removed_files = 0usize;
    let mut freed_bytes = 0u64;

    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !is_disposable_proxy_artifact(name) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let size = meta.len();
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let age = now.duration_since(modified).unwrap_or(Duration::ZERO);
        if age > max_age {
            if fs::remove_file(&path).is_ok() {
                removed_files += 1;
                freed_bytes = freed_bytes.saturating_add(size);
            }
        } else {
            candidates.push((path, size, modified));
        }
    }

    let mut total_bytes: u64 = candidates.iter().map(|(_, sz, _)| *sz).sum();
    if total_bytes > max_bytes {
        // Evict oldest-modified proxies first until under budget.
        candidates.sort_by_key(|(_, _, mtime)| *mtime);
        for (path, size, _) in candidates {
            if total_bytes <= max_bytes {
                break;
            }
            if fs::remove_file(&path).is_ok() {
                removed_files += 1;
                freed_bytes = freed_bytes.saturating_add(size);
                total_bytes = total_bytes.saturating_sub(size);
            }
        }
    }

    CacheSweepReport {
        removed_files,
        freed_bytes,
        remaining_bytes: total_bytes,
    }
}

pub fn configured_proxy_cache_limits() -> (u64, Duration) {
    let max_bytes = std::env::var("REAPER_PROXY_CACHE_MAX_BYTES")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(DEFAULT_PROXY_CACHE_MAX_BYTES);
    let ttl_days = std::env::var("REAPER_PROXY_CACHE_TTL_DAYS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(DEFAULT_PROXY_CACHE_TTL_DAYS);
    (
        max_bytes,
        Duration::from_secs(ttl_days.saturating_mul(86_400)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sweep_evicts_oldest_proxies_over_quota_and_never_touches_originals(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!(
            "reaper-proxy-cache-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir)?;
        let original = dir.join("vid-master.mp4");
        let p1 = dir.join("vid-1.proxy.mp4");
        let p2 = dir.join("vid-2.proxy.mp4");
        fs::write(&original, vec![1u8; 4096])?;
        fs::write(&p1, vec![2u8; 2000])?;
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&p2, vec![3u8; 2000])?;

        let report = sweep_proxy_cache(&dir, 2500, Duration::from_secs(3600));
        assert_eq!(report.removed_files, 1);
        assert_eq!(report.freed_bytes, 2000);
        assert_eq!(report.remaining_bytes, 2000);
        assert!(
            original.is_file(),
            "master recordings must never be evicted"
        );
        assert!(!p1.exists(), "oldest proxy should be evicted first");
        assert!(p2.is_file(), "newest proxy within quota should remain");

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
