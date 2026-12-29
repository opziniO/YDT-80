use crate::models::{config_dir, save_json_atomic};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

const PENDING_FILE: &str = "pending_power_logs.json";
const MAX_PENDING_ITEMS: usize = 200;
const MAX_RETRY_ATTEMPTS: u8 = 5;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnergyLog {
    pub event_id: String,
    pub board_id: String,
    pub school: String,
    pub opened_at: u64,
    pub shutdown_at: u64,
    pub date_tr: String,
    pub time_tr: String,
    pub session_secs: u64,
    pub idle_secs: u64,
    pub system_uptime_secs: Option<u64>,
    pub reason: String, // "session_start" | "auto_idle" | "manual_exit"
    #[serde(default)]
    pub closed_by_app: bool,
    pub app_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingLog {
    log: EnergyLog,
    attempts: u8,
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn anonymous_board_id(fallback_player_id: &str) -> String {
    let raw = fs::read_to_string("/etc/machine-id")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback_player_id.to_string());
    format!("b_{:016x}", fnv1a_64(raw.as_bytes()))
}

pub fn read_system_uptime_secs() -> Option<u64> {
    fs::read_to_string("/proc/uptime")
        .ok()?
        .split_whitespace()
        .next()?
        .parse::<f64>()
        .ok()
        .map(|v| v.max(0.0) as u64)
}

/// Okul saati penceresi: 08:15 - 15:50 (Turkiye UTC+3)
pub const SCHOOL_WINDOW_START_SECS: i64 = 8 * 3600 + 15 * 60; // 08:15
pub const SCHOOL_WINDOW_END_SECS: i64 = 15 * 3600 + 50 * 60; // 15:50
/// Ortalama Pardus ETAP etkilesimli tahta aktif guc tuketimi (kW) — 35 W
pub const BOARD_POWER_KW: f64 = 0.035;

/// Verilen [start_unix, end_unix] araliginin gunluk 08:15-15:50 (UTC+3) penceresiyle
/// kesisen toplam saniyesini hesaplar. Hafta sonlarini (Cmt/Paz) haric tutar.
pub fn school_window_overlap_secs(start_unix: u64, end_unix: u64) -> u64 {
    if end_unix <= start_unix {
        return 0;
    }
    let tr_start = start_unix as i64 + 3 * 3600;
    let tr_end = end_unix as i64 + 3 * 3600;
    let first_day = tr_start.div_euclid(86_400);
    let last_day = tr_end.div_euclid(86_400);
    // Guvenlik siniri: en fazla son 30 gunu tara
    let day_from = first_day.max(last_day - 30);
    let mut total: i64 = 0;

    for day in day_from..=last_day {
        // 1970-01-01 Persembe (3): 0=Pzt .. 4=Cum, 5=Cmt, 6=Paz
        let weekday = (day + 3).rem_euclid(7);
        if weekday >= 5 {
            continue;
        }
        let win_start = day * 86_400 + SCHOOL_WINDOW_START_SECS;
        let win_end = day * 86_400 + SCHOOL_WINDOW_END_SECS;
        let ov_start = tr_start.max(win_start);
        let ov_end = tr_end.min(win_end);
        if ov_end > ov_start {
            total += ov_end - ov_start;
        }
    }
    total.max(0) as u64
}

pub fn secs_to_kwh(secs: u64) -> f64 {
    (secs as f64 / 3600.0) * BOARD_POWER_KW
}

/// Howard Hinnant algoritmasi — chrono olmadan UTC+3 tarih/saat
pub fn tr_date_time(unix_secs: u64) -> (String, String) {
    let tr = unix_secs as i64 + 3 * 3600;
    let days = tr.div_euclid(86_400);
    let day_secs = tr.rem_euclid(86_400);
    let hour = day_secs / 3600;
    let minute = (day_secs % 3600) / 60;
    let second = day_secs % 60;

    let z = days + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    (
        format!("{:04}-{:02}-{:02}", y, m, d),
        format!("{:02}:{:02}:{:02}", hour, minute, second),
    )
}

fn pending_path() -> PathBuf {
    config_dir().join(PENDING_FILE)
}

fn load_pending() -> Vec<PendingLog> {
    fs::read_to_string(pending_path())
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<PendingLog>>(&s).ok())
        .unwrap_or_default()
}

fn save_pending(items: &[PendingLog]) {
    let path = pending_path();
    if items.is_empty() {
        let _ = fs::remove_file(path);
    } else {
        let _ = save_json_atomic(&path, &items);
    }
}

fn put_once(agent: &ureq::Agent, base_url: &str, log: &EnergyLog) -> bool {
    let url = format!(
        "{}/energy_logs/{}/{}.json",
        base_url.trim_end_matches('/'),
        log.date_tr,
        log.event_id
    );
    let Ok(payload) = serde_json::to_value(log) else {
        return false;
    };
    match agent
        .put(&url)
        .set("Content-Type", "application/json")
        .send_json(payload)
    {
        Ok(resp) => (200..300).contains(&resp.status()),
        Err(_) => false,
    }
}

/// Kapanis komutundan HEMEN ONCE senkron cagir (en fazla ~3 sn bekler)
pub fn record_and_send_sync(base_url: &str, log: EnergyLog) -> bool {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(3))
        .build();
    if put_once(&agent, base_url, &log) {
        return true;
    }
    let mut pending = load_pending();
    if !pending.iter().any(|p| p.log.event_id == log.event_id) {
        pending.push(PendingLog { log, attempts: 1 });
        if pending.len() > MAX_PENDING_ITEMS {
            let drop_n = pending.len() - MAX_PENDING_ITEMS;
            pending.drain(0..drop_n);
        }
        save_pending(&pending);
    }
    false
}

/// Arka planda (UI'i bloklamadan) bir enerji kaydi yollar; basarisizsa kuyruga alir
pub fn spawn_send_async(base_url: String, log: EnergyLog) {
    thread::spawn(move || {
        let _ = record_and_send_sync(&base_url, log);
    });
}

/// Oyun acilisinda kuyruktaki gonderilememis kayitlari arka planda yollar
pub fn spawn_flush_pending(base_url: String) {
    if !pending_path().exists() {
        return;
    }
    thread::spawn(move || {
        let mut pending = load_pending();
        if pending.is_empty() {
            return;
        }
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(5))
            .build();
        let mut remaining = Vec::new();
        for mut item in pending.drain(..) {
            if put_once(&agent, &base_url, &item.log) {
                continue;
            }
            item.attempts = item.attempts.saturating_add(1);
            if item.attempts < MAX_RETRY_ATTEMPTS {
                remaining.push(item);
            }
        }
        save_pending(&remaining);
    });
}
