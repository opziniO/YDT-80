use crate::models::{tr_upper, FirebaseConfig, PlayerRecord, SaveData, SchoolRanking};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver};
use std::thread;

pub enum SyncResult {
    Success {
        players: Vec<PlayerRecord>,
        schools: Vec<SchoolRanking>,
        online: bool,
        warning: Option<String>,
    },
    Offline {
        players: Vec<PlayerRecord>,
        schools: Vec<SchoolRanking>,
        reason: String,
    },
}

pub fn build_schools(players: &[PlayerRecord]) -> Vec<SchoolRanking> {
    let mut map: HashMap<String, (String, usize, i64, i32, u64)> = HashMap::new();
    for p in players {
        let display_name = if p.school.trim().is_empty() {
            "Belirtilmemiş Okul".to_string()
        } else {
            p.school.trim().to_string()
        };
        let norm_key = tr_upper(&display_name);
        let entry = map
            .entry(norm_key)
            .or_insert_with(|| (display_name.clone(), 0, 0, i32::MIN, 0));
        entry.1 += 1;
        entry.2 += p.elo as i64;
        entry.3 = entry.3.max(p.elo);
        entry.4 += p.total_answered;
    }

    let mut schools: Vec<SchoolRanking> = map
        .into_values()
        .map(|(school, players, sum_elo, top_elo, total_answered)| SchoolRanking {
            school,
            players,
            avg_elo: (sum_elo / players.max(1) as i64) as i32,
            top_elo: if top_elo == i32::MIN { 0 } else { top_elo },
            total_answered,
        })
        .collect();

    schools.sort_by(|a, b| {
        b.avg_elo
            .cmp(&a.avg_elo)
            .then(b.top_elo.cmp(&a.top_elo))
            .then(a.school.cmp(&b.school))
    });
    schools
}

pub fn demo_leaderboard(local: &PlayerRecord) -> Vec<PlayerRecord> {
    let mut list = vec![
        local.clone(),
        PlayerRecord {
            player_id: "demo_1".into(),
            name: "12/A".into(),
            school: "Hakkari Fen Lisesi".into(),
            elo: 4720,
            peak_elo: 5095,
            total_answered: 8240,
            total_correct: 7030,
            selected_badge: "1000_soru".into(),
        },
        PlayerRecord {
            player_id: "demo_2".into(),
            name: "11/C".into(),
            school: "İzmir Fen Lisesi".into(),
            elo: 3610,
            peak_elo: 3680,
            total_answered: 620,
            total_correct: 498,
            selected_badge: "timed".into(),
        },
        PlayerRecord {
            player_id: "demo_3".into(),
            name: "12/Dil".into(),
            school: "Atatürk Anadolu Lisesi".into(),
            elo: 1670,
            peak_elo: 1670,
            total_answered: 410,
            total_correct: 325,
            selected_badge: "2026".into(),
        },
        PlayerRecord {
            player_id: "demo_4".into(),
            name: "12/D Dil".into(),
            school: "Atatürk Anadolu Lisesi".into(),
            elo: 1180,
            peak_elo: 1240,
            total_answered: 255,
            total_correct: 192,
            selected_badge: "2026".into(),
        },
        PlayerRecord {
            player_id: "demo_5".into(),
            name: "12/A İsmetler".into(),
            school: "Cumhuriyet Anadolu Lisesi".into(),
            elo: 890,
            peak_elo: 1040,
            total_answered: 132,
            total_correct: 81,
            selected_badge: "schooler".into(),
        },
    ];
    list.sort_by(|a, b| b.elo.cmp(&a.elo));
    list
}

pub fn sanitize_key(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| {
            !c.is_control()
                && !c.is_whitespace()
                && !matches!(c, '.' | '#' | '$' | '[' | ']' | '/' | '?' | '&')
        })
        .collect();
    if cleaned.is_empty() {
        "anon_player".to_string()
    } else {
        cleaned
    }
}

pub fn player_record_from_save(save: &SaveData) -> PlayerRecord {
    PlayerRecord {
        player_id: save.player_id.clone(),
        name: save.name.clone(),
        school: save.school.clone(),
        elo: save.elo,
        peak_elo: save.peak_elo,
        total_answered: save.total_answered,
        total_correct: save.total_correct,
        selected_badge: save.selected_badge.key().to_string(),
    }
}

/// Arka plan thread'inde calisir; okul interneti yavassa veya MEB filtresi engellerse UI asla donmaz.
/// Tek paylasilan ureq::Agent kullanilarak i3-2200M'de TLS/RAM maliyeti dusurulur.
pub fn spawn_sync(
    agent: ureq::Agent,
    cfg: FirebaseConfig,
    local_record: PlayerRecord,
) -> Receiver<SyncResult> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let base_url = cfg.database_url.trim().trim_end_matches('/').to_string();
        if base_url.is_empty()
            || !(base_url.starts_with("https://") || base_url.starts_with("http://"))
            || base_url.contains("YOUR_")
            || base_url.contains("EXAMPLE")
        {
            let players = demo_leaderboard(&local_record);
            let schools = build_schools(&players);
            let _ = tx.send(SyncResult::Offline {
                players,
                schools,
                reason: "Çevrimdışı demo mod (firebase_config.json boş)".to_string(),
            });
            return;
        }

        let safe_id = sanitize_key(&local_record.player_id);
        let put_url = format!("{}/players/{}.json", base_url, safe_id);
        let upload_warning = agent
            .put(&put_url)
            .send_json(&local_record)
            .err()
            .map(|e| format!("Skor buluta yazılamadı ({})", e));

        let get_url = format!("{}/players.json", base_url);
        match agent.get(&get_url).call() {
            Ok(resp) => match resp.into_json::<Option<HashMap<String, Value>>>() {
                Ok(Some(map)) => {
                    // Tek bir bozuk/eksik kayit tum siralamayi dusurmesin diye satir satir parse et
                    let mut players = Vec::with_capacity(map.len() + 1);
                    for (k, v) in map {
                        if v.is_null() {
                            continue;
                        }
                        if let Ok(mut p) = serde_json::from_value::<PlayerRecord>(v) {
                            if p.player_id.trim().is_empty() {
                                p.player_id = k;
                            }
                            if p.name.trim().is_empty() {
                                p.name = "OYUNCU".to_string();
                            }
                            // Kendi yerel kaydimiz daha guncel (ornegin PUT hata verdiyse veya yeni rozet secildiyse)
                            if p.player_id == local_record.player_id {
                                players.push(local_record.clone());
                            } else {
                                players.push(p);
                            }
                        }
                    }
                    if !players.iter().any(|p| p.player_id == local_record.player_id) {
                        players.push(local_record.clone());
                    }
                    players.sort_by(|a, b| {
                        b.elo
                            .cmp(&a.elo)
                            .then(b.total_answered.cmp(&a.total_answered))
                            .then(a.name.cmp(&b.name))
                    });
                    let schools = build_schools(&players);
                    let _ = tx.send(SyncResult::Success {
                        players,
                        schools,
                        online: true,
                        warning: upload_warning,
                    });
                }
                Ok(None) => {
                    let players = vec![local_record];
                    let schools = build_schools(&players);
                    let _ = tx.send(SyncResult::Success {
                        players,
                        schools,
                        online: true,
                        warning: upload_warning,
                    });
                }
                Err(e) => {
                    let players = demo_leaderboard(&local_record);
                    let schools = build_schools(&players);
                    let _ = tx.send(SyncResult::Offline {
                        players,
                        schools,
                        reason: format!("Firebase yanıtı okunamadı ({})", e),
                    });
                }
            },
            Err(_) => {
                let players = demo_leaderboard(&local_record);
                let schools = build_schools(&players);
                let _ = tx.send(SyncResult::Offline {
                    players,
                    schools,
                    reason: "İnternet/MEB ağı bağlantısı yok — yerel sıralama gösteriliyor."
                        .to_string(),
                });
            }
        }
    });
    rx
}
