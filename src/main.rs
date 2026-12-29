mod elo;
mod energy_log;
mod firebase;
mod extra_ui;
mod models;
mod modes;
mod sys_integration;

use eframe::egui;
use egui::{
    Align2, Color32, FontData, FontDefinitions, FontFamily, FontId, Pos2, Rect, Rounding, Shape,
    Stroke, TextureHandle, Vec2,
};
use elo::{
    censor_sentence, compute_elo_delta, elo_to_level, ielts_estimate, level_cefr, level_progress,
    mask_word, pick_weighted_word, refresh_badges, timed_seconds_for_elo,
};
use firebase::{
    build_schools, demo_leaderboard, player_record_from_save, sanitize_key, spawn_sync, SyncResult,
};
use models::{
    load_firebase_config, load_save, load_words, resolve_asset_path, save_json_atomic,
    save_to_disk, short_tr, tr_upper, BadgeId, FirebaseConfig, GameMode, PlayerRecord, SaveData,
    SchoolRanking, WordEntry,
};
use rand::seq::SliceRandom;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const IDLE_LIMIT_SECS: u64 = 180; // 3 dakika hareketsizlikte otomatik kapanis
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

const DUEL_MAX_HP: i32 = 1000;
const DUEL_BASE_DAMAGE: i32 = 100;
const DUEL_WRONG_PENALTY: i32 = 60;
const DUEL_QUESTION_SECS: f32 = 12.0;
const DUEL_STALE_SECS: u64 = 7200; // 2 saatten eski lobileri listeden gizle
const MAX_TXT_IMPORT_BYTES: u64 = 2 * 1024 * 1024; // 4 GB RAM korumasi: max 2 MB TXT

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Screen {
    Onboarding,
    Game,
    Duel,
    Settings,
    Leaderboard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeaderboardTab {
    Schools,
    Global,
    Weekly,
}

#[derive(Debug, Clone)]
struct Question {
    word: WordEntry,
    mode: GameMode, // EngToTr, TrToEng, or FillBlank
    prompt: String,
    options: [String; 4],
    correct_idx: usize,
    hint_text: String,
    used_hint: bool,
    answered: Option<usize>,
    elo_delta: i32,
    asked_at: Instant,
    time_limit: Option<f32>,
    timed_out: bool,
}

// ============================================================
// DUELLO VERI YAPILARI (1v1, 1000 HP, Firebase /duel_lobbies)
// ============================================================

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
struct DuelLobby {
    lobby_id: String,
    lobby_name: String,
    status: String, // "waiting" | "playing" | "finished" | "cancelled"
    elo_reward: i32,
    max_hp: i32,
    host_id: String,
    host_name: String,
    host_school: String,
    host_elo: i32,
    host_hp: i32,
    host_streak: u32,
    guest_id: String,
    guest_name: String,
    guest_school: String,
    guest_elo: i32,
    guest_hp: i32,
    guest_streak: u32,
    winner_id: String,
    winner_name: String,
    last_action: String,
    created_at: u64,
    updated_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
struct DuelHistoryEntry {
    lobby_name: String,
    opponent_name: String,
    opponent_school: String,
    won: bool,
    my_hp: i32,
    opp_hp: i32,
    elo_delta: i32,
    is_bot: bool,
    finished_at: u64,
}

#[derive(Debug, Clone)]
enum DuelPhase {
    Lobby,
    Waiting {
        lobby_id: String,
    },
    Playing {
        lobby_id: String,
        is_bot: bool,
    },
    Finished {
        lobby_name: String,
        opponent_name: String,
        won: bool,
        my_hp: i32,
        opp_hp: i32,
        elo_delta: i32,
        is_bot: bool,
    },
}

enum DuelActionResult {
    Created(Result<DuelLobby, String>),
    Joined(Result<DuelLobby, String>),
    Synced {
        lobby_id: String,
        result: Result<DuelLobby, String>,
    },
    Cancelled(Result<String, String>),
}

// ============================================================
// GUNCELLEME KONTROLU & YAPILANDIRMA
// ============================================================

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
struct AppLocalConfig {
    github_repo: String, // orn: "kullanici/kelime-oyunu-pardus"
}

enum UpdateCheckResult {
    UpToDate {
        current: String,
        latest: String,
    },
    Available {
        current: String,
        latest: String,
        url: String,
        deb_url: Option<String>,
    },
    Error(String),
}

struct WordGameApp {
    base_words: Vec<WordEntry>,
    custom_words: Vec<WordEntry>,
    words: Vec<WordEntry>,
    save: SaveData,
    firebase_cfg: FirebaseConfig,
    local_cfg: AppLocalConfig,
    http_agent: ureq::Agent,
    screen: Screen,
    lb_tab: LeaderboardTab,
    current_q: Option<Question>,
    show_hint: bool,
    last_word_en: Option<String>,
    toast: Option<(String, Color32, Instant)>,

    // Assets
    bg_tex: Option<TextureHandle>,
    badge_tex: HashMap<BadgeId, TextureHandle>,
    assets_loaded: bool,

    // Activity & timers
    opened_at_unix: u64,
    last_activity: Instant,
    session_tick: Instant,
    last_save_tick: Instant,
    save_dirty: bool,
    next_q_timer: Option<Instant>,
    idle_shutdown_err: Option<(String, Instant)>,

    // Leaderboard sync
    sync_rx: Option<Receiver<SyncResult>>,
    lb_players: Vec<PlayerRecord>,
    lb_schools: Vec<SchoolRanking>,
    lb_status: String,
    lb_online: bool,

    // Duel state
    duel_phase: DuelPhase,
    duel_lobbies: Vec<DuelLobby>,
    duel_active: Option<DuelLobby>,
    duel_history: Vec<DuelHistoryEntry>,
    duel_q: Option<Question>,
    duel_show_hint: bool,
    duel_last_word_en: Option<String>,
    duel_next_q_timer: Option<Instant>,
    bot_attack_timer: Option<Instant>,
    duel_lobby_name_input: String,
    duel_elo_reward_choice: i32,
    duel_status: String,
    duel_list_rx: Option<Receiver<Result<Vec<DuelLobby>, String>>>,
    duel_action_rxs: Vec<Receiver<DuelActionResult>>,
    duel_lobby_busy: bool,
    duel_poll_rx: Option<Receiver<Result<Option<DuelLobby>, String>>>,
    last_duel_list_poll: Instant,
    last_duel_state_poll: Instant,
    applied_duel_ids: HashSet<String>,

    // Custom words manager UI state
    show_custom_words: bool,
    custom_en_input: String,
    custom_tr_input: String,
    custom_ex_input: String,
    custom_cefr_input: String,
    custom_file_path_input: String,
    custom_paste_input: String,
    custom_word_status: String,

    // Update checker UI state
    update_rx: Option<Receiver<UpdateCheckResult>>,
    update_status: String,
    update_release_url: Option<String>,
    update_deb_url: Option<String>,

    // UI temporary states
    onboarding_err: String,
    break_status: String,
    badge_status: String,
    confirm_reset: bool,
    show_weak_words: bool,

    // Yeni modlar + haftalik siralama
    extra: Option<extra_ui::ExtraState>,
    mode_menu_open: bool,
    weekly_rows: Vec<modes::WeeklyRecord>,
    weekly_rx: Option<Receiver<extra_ui::WeeklySync>>,
    weekly_status: String,
}

impl WordGameApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        install_turkish_fonts(&cc.egui_ctx);
        cc.egui_ctx.set_visuals(egui::Visuals::light());
        // Akilli tahta dokunmatik ekranda rahat tiklama icin minimum buton dolgu ve yuksekligi
        cc.egui_ctx.style_mut(|style| {
            style.spacing.button_padding = Vec2::new(12.0, 7.0);
            style.spacing.interact_size.y = 32.0;
        });

        let base_words = load_words();
        let custom_words = load_custom_words();
        let words = merge_word_lists(&base_words, &custom_words);

        let mut save = load_save();
        let mut save_changed = false;
        if save.name.trim().is_empty() {
            save.name = generate_anon_name();
            save_changed = true;
        }
        // Acilista hak edilmis rozetleri senkronize et ve secili rozeti dogrula
        if !refresh_badges(&mut save).is_empty() {
            save_changed = true;
        }
        if !save.unlocked_badges.contains(&save.selected_badge) {
            save.selected_badge = BadgeId::Badge2026;
            save_changed = true;
        }
        if save_changed {
            save_to_disk(&save);
        }

        let firebase_cfg = load_firebase_config();
        let local_cfg = load_local_config();
        let http_agent = http_agent();
        let duel_history = load_duel_history();
        let opened_at_unix = unix_secs();

        // Onceki kapanistan kuyrukta bekleyen enerji loglari varsa arka planda gonder
        if let Some(base_url) = valid_firebase_url(&firebase_cfg) {
            energy_log::spawn_flush_pending(base_url);
        }

        let screen = if save.onboarded && !save.school.trim().is_empty() {
            Screen::Game
        } else {
            Screen::Onboarding
        };

        let local_rec = player_record_from_save(&save);
        let lb_players = demo_leaderboard(&local_rec);
        let lb_schools = build_schools(&lb_players);

        let duel_status = if valid_firebase_url(&firebase_cfg).is_some() {
            "Lobi listesi yenilemeye hazır.".to_string()
        } else {
            "Firebase URL bulunamadı — Bot (Pratik) düello aktif.".to_string()
        };

        let mut app = Self {
            base_words,
            custom_words,
            words,
            save,
            firebase_cfg,
            local_cfg,
            http_agent,
            screen,
            lb_tab: LeaderboardTab::Schools,
            current_q: None,
            show_hint: false,
            last_word_en: None,
            toast: None,
            bg_tex: None,
            badge_tex: HashMap::new(),
            assets_loaded: false,
            opened_at_unix,
            last_activity: Instant::now(),
            session_tick: Instant::now(),
            last_save_tick: Instant::now(),
            save_dirty: false,
            next_q_timer: None,
            idle_shutdown_err: None,
            sync_rx: None,
            lb_players,
            lb_schools,
            lb_status: "Yerel sıralama hazır (yenilemek için butona bas)".to_string(),
            lb_online: false,

            duel_phase: DuelPhase::Lobby,
            duel_lobbies: Vec::new(),
            duel_active: None,
            duel_history,
            duel_q: None,
            duel_show_hint: false,
            duel_last_word_en: None,
            duel_next_q_timer: None,
            bot_attack_timer: None,
            duel_lobby_name_input: "Sınıf Düellosu".to_string(),
            duel_elo_reward_choice: 50,
            duel_status,
            duel_list_rx: None,
            duel_action_rxs: Vec::new(),
            duel_lobby_busy: false,
            duel_poll_rx: None,
            last_duel_list_poll: Instant::now() - Duration::from_secs(10),
            last_duel_state_poll: Instant::now(),
            applied_duel_ids: HashSet::new(),

            show_custom_words: false,
            custom_en_input: String::new(),
            custom_tr_input: String::new(),
            custom_ex_input: String::new(),
            custom_cefr_input: "B1".to_string(),
            custom_file_path_input: String::new(),
            custom_paste_input: String::new(),
            custom_word_status: String::new(),

            update_rx: None,
            update_status: format!("Sürüm: v{}", APP_VERSION),
            update_release_url: None,
            update_deb_url: None,

            onboarding_err: String::new(),
            break_status: String::new(),
            badge_status: String::new(),
            confirm_reset: false,
            show_weak_words: false,
            extra: None,
            mode_menu_open: false,
            weekly_rows: Vec::new(),
            weekly_rx: None,
            weekly_status: String::new(),
        };

        if app.save.settings.fullscreen {
            cc.egui_ctx
                .send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
        }

        app.generate_next_question();
        app.trigger_sync();
        app
    }

    fn send_energy_shutdown_log(&self, reason: &str, idle_secs: u64) {
        let Some(base_url) = valid_firebase_url(&self.firebase_cfg) else {
            return;
        };
        let shutdown_at = unix_secs();
        let (date_tr, time_tr) = energy_log::tr_date_time(shutdown_at);
        let board_id = energy_log::anonymous_board_id(&self.save.player_id);
        let rand_tag: u32 = rand::thread_rng().gen_range(1000..9999);
        let event_id = format!("{}_{}_{}", board_id, shutdown_at, rand_tag);

        let log = energy_log::EnergyLog {
            event_id,
            board_id,
            school: self.save.school.trim().to_string(),
            opened_at: self.opened_at_unix,
            shutdown_at,
            date_tr,
            time_tr,
            session_secs: shutdown_at.saturating_sub(self.opened_at_unix),
            idle_secs,
            system_uptime_secs: energy_log::read_system_uptime_secs(),
            reason: reason.to_string(),
            app_version: APP_VERSION.to_string(),
        };

        let _ = energy_log::record_and_send_sync(&base_url, log);
    }

    fn rebuild_word_pool(&mut self) {
        self.words = merge_word_lists(&self.base_words, &self.custom_words);
    }

    fn load_textures_if_needed(&mut self, ctx: &egui::Context) {
        if self.assets_loaded {
            return;
        }
        self.assets_loaded = true;

        // Arka plan: anitkabir.png veya anitkabir.jpg (4 GB RAM icin 1920x1080 ustu olceklenir)
        for rel in ["anitkabir.png", "anitkabir.jpg", "anitkabir.jpeg"] {
            if let Some(path) = resolve_asset_path(rel) {
                if let Ok(img) = image::open(&path) {
                    let img = if img.width() > 1920 || img.height() > 1080 {
                        img.resize(1920, 1080, image::imageops::FilterType::Triangle)
                    } else {
                        img
                    };
                    let rgba = img.to_rgba8();
                    let size = [rgba.width() as usize, rgba.height() as usize];
                    let ci = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                    self.bg_tex =
                        Some(ctx.load_texture("bg_anitkabir", ci, egui::TextureOptions::LINEAR));
                    break;
                }
            }
        }

        // Rozet PNG'leri
        for b in BadgeId::ALL {
            let rel = format!("badges/{}", b.filename());
            if let Some(path) = resolve_asset_path(&rel) {
                if let Ok(img) = image::open(&path) {
                    let rgba = img.to_rgba8();
                    let size = [rgba.width() as usize, rgba.height() as usize];
                    let ci = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                    let tex = ctx.load_texture(
                        format!("badge_{}", b.key()),
                        ci,
                        egui::TextureOptions::LINEAR,
                    );
                    self.badge_tex.insert(b, tex);
                }
            }
        }
    }

    fn sync_local_player_in_lb(&mut self) {
        let local = player_record_from_save(&self.save);
        if let Some(existing) = self
            .lb_players
            .iter_mut()
            .find(|p| p.player_id == local.player_id)
        {
            *existing = local;
        } else {
            self.lb_players.push(local);
        }
        self.lb_players.sort_by(|a, b| {
            b.elo
                .cmp(&a.elo)
                .then(b.total_answered.cmp(&a.total_answered))
                .then(a.name.cmp(&b.name))
        });
        self.lb_schools = build_schools(&self.lb_players);
    }

    fn trigger_sync(&mut self) {
        if self.sync_rx.is_some() {
            return;
        }
        let local = player_record_from_save(&self.save);
        self.sync_rx = Some(spawn_sync(
            self.http_agent.clone(),
            self.firebase_cfg.clone(),
            local,
        ));
        self.lb_status = "Sıralama eşitleniyor...".to_string();
    }

    fn poll_sync(&mut self) {
        let received = self.sync_rx.as_ref().and_then(|rx| rx.try_recv().ok());
        if let Some(res) = received {
            match res {
                SyncResult::Success {
                    players,
                    schools,
                    online,
                    warning,
                } => {
                    self.lb_players = players;
                    self.lb_schools = schools;
                    self.lb_online = online;
                    if let Some(w) = warning {
                        self.lb_status = format!("Firebase bağlı — {}", w);
                    } else {
                        self.lb_status = "Firebase ile senkronize (Canlı)".to_string();
                    }
                }
                SyncResult::Offline {
                    players,
                    schools,
                    reason,
                } => {
                    self.lb_players = players;
                    self.lb_schools = schools;
                    self.lb_online = false;
                    self.lb_status = reason;
                }
            }
            if let Some(pos) = self
                .lb_players
                .iter()
                .position(|p| p.player_id == self.save.player_id)
            {
                self.save.last_known_rank = Some(pos + 1);
                let unlocked = refresh_badges(&mut self.save);
                if !unlocked.is_empty() {
                    self.save_dirty = true;
                    save_to_disk(&self.save);
                }
                for b in unlocked {
                    self.push_toast(
                        format!("Yeni rozet açıldı: {}!", b.title()),
                        Color32::from_rgb(245, 176, 20),
                    );
                }
            }
            self.sync_rx = None;
        }
    }

    fn push_toast(&mut self, msg: String, color: Color32) {
        if self.save.settings.notifications {
            self.toast = Some((msg, color, Instant::now()));
        }
    }

    // ---------------- SOLO SORU MANTIGI ----------------

    fn generate_next_question(&mut self) {
        if self.extra.is_some() {
            self.next_extra_question();
            return;
        }
        let time_limit = if self.save.settings.game_mode == GameMode::Timed {
            Some(timed_seconds_for_elo(self.save.elo))
        } else {
            None
        };
        let q = build_question(
            &self.words,
            &self.save,
            self.last_word_en.as_deref(),
            self.save.settings.game_mode,
            time_limit,
        );
        if let Some(ref qq) = q {
            self.last_word_en = Some(qq.word.en.clone());
        }
        self.show_hint = false;
        self.next_q_timer = None;
        self.current_q = q;
    }

    fn answer_question(&mut self, chosen: Option<usize>, timed_out: bool) {
        if self.extra.is_some() {
            self.answer_extra(chosen);
            return;
        }
        let Some(ref mut q) = self.current_q else {
            return;
        };
        if q.answered.is_some() || q.timed_out {
            return;
        }

        let is_correct = !timed_out && chosen == Some(q.correct_idx);
        let is_timed_mode = q.time_limit.is_some();

        let prev_streak = self.save.streak;
        let prev_wrong_streak = self.save.wrong_streak;

        if is_correct {
            self.save.streak += 1;
            self.save.wrong_streak = 0;
            if self.save.streak > self.save.best_streak {
                self.save.best_streak = self.save.streak;
            }
            if is_timed_mode {
                self.save.timed_correct += 1;
                if self.save.streak > self.save.timed_best_streak {
                    self.save.timed_best_streak = self.save.streak;
                }
            }
        } else {
            self.save.streak = 0;
            self.save.wrong_streak += 1;
        }

        let delta = compute_elo_delta(
            self.save.elo,
            q.word.level,
            is_correct,
            prev_streak,
            prev_wrong_streak,
            q.used_hint,
            is_timed_mode,
        );

        self.save.elo = (self.save.elo + delta).max(100);
        if self.save.elo > self.save.peak_elo {
            self.save.peak_elo = self.save.elo;
        }
        self.save.total_answered += 1;
        if is_correct {
            self.save.total_correct += 1;
        } else {
            self.save.total_wrong += 1;
        }

        let ws = self.save.word_stats.entry(q.word.en.clone()).or_default();
        ws.seen += 1;
        if is_correct {
            ws.correct += 1;
            ws.weight = (ws.weight * 0.78).max(0.35);
        } else {
            ws.wrong += 1;
            ws.weight = (ws.weight * 1.9 + 1.0).min(8.0);
        }

        q.answered = chosen.or(Some(usize::MAX));
        q.timed_out = timed_out;
        q.elo_delta = delta;

        let new_badges = refresh_badges(&mut self.save);
        if is_correct {
            if self.save.elo >= 4000 {
                self.push_toast(
                    format!("+{} ELO • IELTS 9.5 EFSANESİ!", delta),
                    Color32::from_rgb(185, 85, 255),
                );
            } else {
                self.push_toast(
                    format!("DOĞRU! +{} ELO (Seri x{})", delta, self.save.streak),
                    Color32::from_rgb(38, 166, 65),
                );
            }
        } else if timed_out {
            self.push_toast(
                format!("SÜRE DOLDU! {} ELO", delta),
                Color32::from_rgb(220, 48, 56),
            );
        } else {
            self.push_toast(
                format!("YANLIŞ! {} ELO", delta),
                Color32::from_rgb(220, 48, 56),
            );
        }

        for b in new_badges {
            self.push_toast(
                format!("ROZET KAZANILDI: {}!", b.title()),
                Color32::from_rgb(240, 175, 18),
            );
        }

        self.schedule_next(is_correct);
        self.save_dirty = false;
        save_to_disk(&self.save);
    }

    // ---------------- DUELLO AG & MANTIK ----------------

    fn trigger_duel_list(&mut self) {
        let Some(base_url) = valid_firebase_url(&self.firebase_cfg) else {
            self.duel_status =
                "Firebase URL ayarlı değil — Bot düellosunu kullanabilirsin.".to_string();
            return;
        };
        if self.duel_list_rx.is_some() {
            return;
        }
        self.last_duel_list_poll = Instant::now();
        self.duel_status = "Açık lobiler yükleniyor...".to_string();
        self.duel_list_rx = Some(spawn_duel_list(self.http_agent.clone(), base_url));
    }

    fn create_online_duel_lobby(&mut self) {
        let Some(base_url) = valid_firebase_url(&self.firebase_cfg) else {
            self.duel_status =
                "Çevrimiçi lobi için Firebase URL gerekli. Hızlı Pratik (Bot) modunu açabilirsin."
                    .to_string();
            return;
        };
        if self.duel_lobby_busy {
            return;
        }
        let now = unix_secs();
        let rand_suffix: u32 = rand::thread_rng().gen_range(1000..9999);
        let lobby_id = format!("duel_{}_{}", now, rand_suffix);
        let lobby_name = {
            let trimmed = self.duel_lobby_name_input.trim();
            if trimmed.is_empty() {
                "Sınıf Düellosu".to_string()
            } else {
                trimmed.chars().take(36).collect()
            }
        };
        let lobby = DuelLobby {
            lobby_id,
            lobby_name,
            status: "waiting".to_string(),
            elo_reward: self.duel_elo_reward_choice,
            max_hp: DUEL_MAX_HP,
            host_id: self.save.player_id.clone(),
            host_name: self.save.name.clone(),
            host_school: self.save.school.clone(),
            host_elo: self.save.elo,
            host_hp: DUEL_MAX_HP,
            host_streak: 0,
            guest_id: String::new(),
            guest_name: String::new(),
            guest_school: String::new(),
            guest_elo: 0,
            guest_hp: DUEL_MAX_HP,
            guest_streak: 0,
            winner_id: String::new(),
            winner_name: String::new(),
            last_action: "Rakip bekleniyor...".to_string(),
            created_at: now,
            updated_at: now,
        };
        self.duel_lobby_busy = true;
        self.duel_status = "Lobi oluşturuluyor...".to_string();
        self.duel_action_rxs
            .push(spawn_duel_create(self.http_agent.clone(), base_url, lobby));
    }

    fn cancel_lobby_by_id(&mut self, lobby_id: String) {
        let Some(base_url) = valid_firebase_url(&self.firebase_cfg) else {
            return;
        };
        self.duel_lobbies.retain(|l| l.lobby_id != lobby_id);
        self.duel_status = "Lobi kapatılıyor...".to_string();
        self.duel_action_rxs.push(spawn_duel_cancel(
            self.http_agent.clone(),
            base_url,
            lobby_id,
            self.save.name.clone(),
            false,
            String::new(),
            String::new(),
        ));
    }

    fn join_online_duel_lobby(&mut self, target: DuelLobby) {
        let Some(base_url) = valid_firebase_url(&self.firebase_cfg) else {
            return;
        };
        if self.duel_lobby_busy {
            return;
        }
        if target.host_id == self.save.player_id {
            self.duel_status = "Kendi açtığın lobiye katılamazsın.".to_string();
            return;
        }
        self.duel_lobby_busy = true;
        self.duel_status = format!("\"{}\" lobisine katılınıyor...", target.lobby_name);
        self.duel_action_rxs.push(spawn_duel_join(
            self.http_agent.clone(),
            base_url,
            target.lobby_id,
            self.save.player_id.clone(),
            self.save.name.clone(),
            self.save.school.clone(),
            self.save.elo,
        ));
    }

    fn start_bot_duel(&mut self) {
        let now = unix_secs();
        let lobby_id = format!("bot_{}", now);
        let lobby = DuelLobby {
            lobby_id: lobby_id.clone(),
            lobby_name: "Pratik Düello (AI)".to_string(),
            status: "playing".to_string(),
            elo_reward: 0,
            max_hp: DUEL_MAX_HP,
            host_id: self.save.player_id.clone(),
            host_name: self.save.name.clone(),
            host_school: self.save.school.clone(),
            host_elo: self.save.elo,
            host_hp: DUEL_MAX_HP,
            host_streak: 0,
            guest_id: "AI_BOT".to_string(),
            guest_name: "PARDUS BOT".to_string(),
            guest_school: "Pratik Modu".to_string(),
            guest_elo: self.save.elo,
            guest_hp: DUEL_MAX_HP,
            guest_streak: 0,
            winner_id: String::new(),
            winner_name: String::new(),
            last_action: "Düello başladı! İlk 0 HP'ye düşen kaybeder.".to_string(),
            created_at: now,
            updated_at: now,
        };
        self.duel_active = Some(lobby);
        self.duel_phase = DuelPhase::Playing {
            lobby_id,
            is_bot: true,
        };
        self.duel_status = "Bot düellosu aktif (ELO etkilemez)".to_string();
        self.generate_next_duel_question();
        self.schedule_next_bot_attack();
    }

    fn schedule_next_bot_attack(&mut self) {
        let mut rng = rand::thread_rng();
        let delay_ms = rng.gen_range(5000..8500);
        self.bot_attack_timer = Some(Instant::now() + Duration::from_millis(delay_ms));
    }

    fn leave_active_duel(&mut self) {
        let phase = self.duel_phase.clone();
        if let DuelPhase::Waiting { lobby_id } = phase {
            if let Some(base_url) = valid_firebase_url(&self.firebase_cfg) {
                self.duel_action_rxs.push(spawn_duel_cancel(
                    self.http_agent.clone(),
                    base_url,
                    lobby_id,
                    self.save.name.clone(),
                    false,
                    String::new(),
                    String::new(),
                ));
            }
        } else if let DuelPhase::Playing {
            lobby_id,
            is_bot: false,
        } = phase
        {
            if let Some(lobby) = self.duel_active.clone() {
                let (opp_id, opp_name) = if lobby.host_id == self.save.player_id {
                    (lobby.guest_id.clone(), lobby.guest_name.clone())
                } else {
                    (lobby.host_id.clone(), lobby.host_name.clone())
                };
                if let Some(base_url) = valid_firebase_url(&self.firebase_cfg) {
                    self.duel_action_rxs.push(spawn_duel_cancel(
                        self.http_agent.clone(),
                        base_url,
                        lobby_id.clone(),
                        self.save.name.clone(),
                        true,
                        opp_id.clone(),
                        opp_name.clone(),
                    ));
                }
                // Ayrilma (forfeit) sonucunu yerel Elo ve gecmise de isle
                if !opp_id.is_empty() && !self.applied_duel_ids.contains(&lobby_id) {
                    let mut fin = lobby;
                    fin.status = "finished".to_string();
                    fin.winner_id = opp_id;
                    fin.winner_name = opp_name;
                    self.finalize_duel(fin, false);
                    self.duel_phase = DuelPhase::Lobby;
                    self.duel_status = "Düellodan ayrıldın (hükmen mağlubiyet).".to_string();
                    self.trigger_duel_list();
                    return;
                }
            }
        }
        self.duel_active = None;
        self.duel_q = None;
        self.duel_next_q_timer = None;
        self.bot_attack_timer = None;
        self.duel_poll_rx = None;
        self.duel_lobby_busy = false;
        self.duel_phase = DuelPhase::Lobby;
        self.trigger_duel_list();
    }

    fn generate_next_duel_question(&mut self) {
        let q = build_question(
            &self.words,
            &self.save,
            self.duel_last_word_en.as_deref(),
            GameMode::Mixed,
            Some(DUEL_QUESTION_SECS),
        );
        if let Some(ref qq) = q {
            self.duel_last_word_en = Some(qq.word.en.clone());
        }
        self.duel_show_hint = false;
        self.duel_next_q_timer = None;
        self.duel_q = q;
    }

    fn answer_duel_question(&mut self, chosen: Option<usize>, timed_out: bool) {
        let is_bot = match self.duel_phase {
            DuelPhase::Playing { is_bot, .. } => is_bot,
            _ => return,
        };

        let Some(ref mut q) = self.duel_q else {
            return;
        };
        if q.answered.is_some() || q.timed_out {
            return;
        }

        let elapsed = q.asked_at.elapsed().as_secs_f32();
        let is_correct = !timed_out && chosen == Some(q.correct_idx);
        let word_level = q.word.level;
        let used_hint = q.used_hint;

        q.answered = chosen.or(Some(usize::MAX));
        q.timed_out = timed_out;

        let Some(ref mut lobby) = self.duel_active else {
            return;
        };

        let am_host = lobby.host_id == self.save.player_id;
        let (my_streak, opp_id, opp_name) = if am_host {
            if is_correct {
                lobby.host_streak += 1;
            } else {
                lobby.host_streak = 0;
            }
            (
                lobby.host_streak,
                lobby.guest_id.clone(),
                lobby.guest_name.clone(),
            )
        } else {
            if is_correct {
                lobby.guest_streak += 1;
            } else {
                lobby.guest_streak = 0;
            }
            (
                lobby.guest_streak,
                lobby.host_id.clone(),
                lobby.host_name.clone(),
            )
        };

        let (dmg_to_opp, dmg_to_self, action_msg) = if is_correct {
            let dmg = compute_duel_damage(word_level, elapsed, my_streak, used_hint);
            (
                dmg,
                0,
                format!(
                    "{} doğru bildi: -{} HP! (Seri x{})",
                    self.save.name, dmg, my_streak
                ),
            )
        } else if timed_out {
            (
                0,
                DUEL_WRONG_PENALTY,
                format!("{} süre doldu: -{} HP!", self.save.name, DUEL_WRONG_PENALTY),
            )
        } else {
            (
                0,
                DUEL_WRONG_PENALTY,
                format!(
                    "{} yanlış cevapladı: -{} HP!",
                    self.save.name, DUEL_WRONG_PENALTY
                ),
            )
        };

        self.save.total_answered += 1;
        if is_correct {
            self.save.total_correct += 1;
        } else {
            self.save.total_wrong += 1;
        }
        let ws = self.save.word_stats.entry(q.word.en.clone()).or_default();
        ws.seen += 1;
        if is_correct {
            ws.correct += 1;
            ws.weight = (ws.weight * 0.78).max(0.35);
        } else {
            ws.wrong += 1;
            ws.weight = (ws.weight * 1.9 + 1.0).min(8.0);
        }
        q.elo_delta = if is_correct { dmg_to_opp } else { -dmg_to_self };

        if am_host {
            lobby.guest_hp = (lobby.guest_hp - dmg_to_opp).max(0);
            lobby.host_hp = (lobby.host_hp - dmg_to_self).max(0);
        } else {
            lobby.host_hp = (lobby.host_hp - dmg_to_opp).max(0);
            lobby.guest_hp = (lobby.guest_hp - dmg_to_self).max(0);
        }
        lobby.last_action = action_msg.clone();
        lobby.updated_at = unix_secs();

        if is_correct {
            self.push_toast(
                format!("TAM İSABET! Rakibe -{} HP", dmg_to_opp),
                Color32::from_rgb(38, 166, 65),
            );
        } else {
            self.push_toast(
                format!("-{} HP CEZA!", DUEL_WRONG_PENALTY),
                Color32::from_rgb(220, 48, 56),
            );
        }

        let Some(lobby_clone) = self.duel_active.clone() else {
            return;
        };
        let my_hp_now = if am_host {
            lobby_clone.host_hp
        } else {
            lobby_clone.guest_hp
        };
        let opp_hp_now = if am_host {
            lobby_clone.guest_hp
        } else {
            lobby_clone.host_hp
        };

        if is_bot {
            if opp_hp_now <= 0 || my_hp_now <= 0 {
                let mut fin = lobby_clone;
                fin.status = "finished".to_string();
                if opp_hp_now <= 0 {
                    fin.winner_id = self.save.player_id.clone();
                    fin.winner_name = self.save.name.clone();
                } else {
                    fin.winner_id = opp_id;
                    fin.winner_name = opp_name;
                }
                self.finalize_duel(fin, true);
                return;
            }
        } else if let Some(base_url) = valid_firebase_url(&self.firebase_cfg) {
            self.duel_action_rxs.push(spawn_duel_hit(
                self.http_agent.clone(),
                base_url,
                lobby_clone.lobby_id,
                am_host,
                dmg_to_opp,
                dmg_to_self,
                my_streak,
                action_msg,
                self.save.player_id.clone(),
                self.save.name.clone(),
            ));
        }

        self.save_dirty = false;
        save_to_disk(&self.save);
        self.duel_next_q_timer =
            Some(Instant::now() + Duration::from_millis(if is_correct { 900 } else { 1450 }));
    }

    fn apply_bot_turn(&mut self) {
        let Some(ref mut lobby) = self.duel_active else {
            return;
        };
        if lobby.status != "playing" {
            return;
        }
        let mut rng = rand::thread_rng();
        let bot_correct = rng.gen_bool(0.68);
        if bot_correct {
            lobby.guest_streak += 1;
            let lvl = rng.gen_range(1..=4);
            let dmg = 75 + lvl * 12 + ((lobby.guest_streak.saturating_sub(1)).min(3) as i32) * 10;
            lobby.host_hp = (lobby.host_hp - dmg).max(0);
            lobby.last_action = format!("PARDUS BOT doğru bildi: -{} HP!", dmg);
            self.push_toast(
                format!("BOT SALDIRISI: -{} HP!", dmg),
                Color32::from_rgb(224, 118, 22),
            );
        } else {
            lobby.guest_streak = 0;
            lobby.guest_hp = (lobby.guest_hp - DUEL_WRONG_PENALTY).max(0);
            lobby.last_action = format!("PARDUS BOT şaşırdı: -{} HP!", DUEL_WRONG_PENALTY);
            self.push_toast(
                format!("BOT HATA YAPTI: -{} HP!", DUEL_WRONG_PENALTY),
                Color32::from_rgb(38, 166, 65),
            );
        }
        let Some(ref mut lobby) = self.duel_active else {
            return;
        };
        lobby.updated_at = unix_secs();

        if lobby.host_hp <= 0 || lobby.guest_hp <= 0 {
            let mut fin = lobby.clone();
            fin.status = "finished".to_string();
            if fin.guest_hp <= 0 {
                fin.winner_id = self.save.player_id.clone();
                fin.winner_name = self.save.name.clone();
            } else {
                fin.winner_id = "AI_BOT".to_string();
                fin.winner_name = "PARDUS BOT".to_string();
            }
            self.finalize_duel(fin, true);
        } else {
            self.schedule_next_bot_attack();
        }
    }

    fn finalize_duel(&mut self, lobby: DuelLobby, is_bot: bool) {
        let am_host = lobby.host_id == self.save.player_id;
        let my_hp = if am_host {
            lobby.host_hp
        } else {
            lobby.guest_hp
        };
        let opp_hp = if am_host {
            lobby.guest_hp
        } else {
            lobby.host_hp
        };
        let opponent_name = if am_host {
            lobby.guest_name.clone()
        } else {
            lobby.host_name.clone()
        };
        let opponent_school = if am_host {
            lobby.guest_school.clone()
        } else {
            lobby.host_school.clone()
        };
        let won = lobby.winner_id == self.save.player_id;

        let mut elo_delta = 0;
        if !is_bot && !self.applied_duel_ids.contains(&lobby.lobby_id) {
            self.applied_duel_ids.insert(lobby.lobby_id.clone());
            let reward = lobby.elo_reward.max(50);
            elo_delta = if won { reward } else { -(reward / 2) };
            self.save.elo = (self.save.elo + elo_delta).max(100);
            if self.save.elo > self.save.peak_elo {
                self.save.peak_elo = self.save.elo;
            }
            refresh_badges(&mut self.save);
            save_to_disk(&self.save);
            self.trigger_sync();
        }

        let entry = DuelHistoryEntry {
            lobby_name: lobby.lobby_name.clone(),
            opponent_name: if opponent_name.is_empty() {
                "Rakip".to_string()
            } else {
                opponent_name.clone()
            },
            opponent_school,
            won,
            my_hp,
            opp_hp,
            elo_delta,
            is_bot,
            finished_at: unix_secs(),
        };
        self.duel_history.insert(0, entry);
        self.duel_history.truncate(25);
        save_duel_history(&self.duel_history);

        self.duel_q = None;
        self.duel_next_q_timer = None;
        self.bot_attack_timer = None;
        self.duel_poll_rx = None;
        self.duel_active = None;
        self.duel_phase = DuelPhase::Finished {
            lobby_name: lobby.lobby_name,
            opponent_name: if opponent_name.is_empty() {
                "Rakip".to_string()
            } else {
                opponent_name
            },
            won,
            my_hp,
            opp_hp,
            elo_delta,
            is_bot,
        };
    }

    fn poll_duel_network(&mut self, ctx: &egui::Context) {
        let list_res = self.duel_list_rx.as_ref().and_then(|rx| rx.try_recv().ok());
        if let Some(res) = list_res {
            self.duel_list_rx = None;
            match res {
                Ok(mut list) => {
                    let now = unix_secs();
                    list.retain(|l| {
                        l.status == "waiting"
                            && now.saturating_sub(l.updated_at.max(l.created_at)) < DUEL_STALE_SECS
                    });
                    list.sort_by(|a, b| b.created_at.cmp(&a.created_at));
                    self.duel_status = format!("{} açık lobi bulundu.", list.len());
                    self.duel_lobbies = list;
                }
                Err(e) => {
                    self.duel_status = format!("Lobi listesi alınamadı: {}", e);
                }
            }
        }

        let mut completed_actions = Vec::new();
        self.duel_action_rxs.retain(|rx| match rx.try_recv() {
            Ok(res) => {
                completed_actions.push(res);
                false
            }
            Err(mpsc::TryRecvError::Empty) => true,
            Err(mpsc::TryRecvError::Disconnected) => false,
        });
        for res in completed_actions {
            match res {
                DuelActionResult::Created(Ok(lobby)) => {
                    self.duel_lobby_busy = false;
                    let id = lobby.lobby_id.clone();
                    self.duel_active = Some(lobby);
                    self.duel_phase = DuelPhase::Waiting { lobby_id: id };
                    self.last_duel_state_poll = Instant::now();
                    self.duel_status = "Lobi açıldı! Rakibin katılması bekleniyor...".to_string();
                }
                DuelActionResult::Created(Err(e)) => {
                    self.duel_lobby_busy = false;
                    self.duel_status = format!("Lobi oluşturulamadı: {}", e);
                }
                DuelActionResult::Joined(Ok(lobby)) => {
                    self.duel_lobby_busy = false;
                    let id = lobby.lobby_id.clone();
                    self.duel_active = Some(lobby);
                    self.duel_phase = DuelPhase::Playing {
                        lobby_id: id,
                        is_bot: false,
                    };
                    self.duel_status = "Düello başladı!".to_string();
                    self.generate_next_duel_question();
                }
                DuelActionResult::Joined(Err(e)) => {
                    self.duel_lobby_busy = false;
                    self.duel_status = format!("Lobiye katılınamadı: {}", e);
                    self.trigger_duel_list();
                }
                DuelActionResult::Synced { lobby_id, result } => match result {
                    Ok(lobby) => {
                        let matches_active = matches!(
                            &self.duel_phase,
                            DuelPhase::Playing {
                                lobby_id: active_id,
                                is_bot: false,
                            } if *active_id == lobby_id
                        );
                        if matches_active {
                            if lobby.status == "finished" {
                                self.finalize_duel(lobby, false);
                            } else {
                                self.duel_active = Some(lobby);
                            }
                        }
                    }
                    Err(e) => {
                        self.duel_status = format!("Senkron hatası: {}", e);
                    }
                },
                DuelActionResult::Cancelled(Ok(msg)) => {
                    self.duel_lobby_busy = false;
                    self.duel_status = msg;
                }
                DuelActionResult::Cancelled(Err(e)) => {
                    self.duel_lobby_busy = false;
                    self.duel_status = format!("İptal hatası: {}", e);
                }
            }
        }

        let poll_res = self.duel_poll_rx.as_ref().and_then(|rx| rx.try_recv().ok());
        if let Some(res) = poll_res {
            self.duel_poll_rx = None;
            match res {
                Ok(Some(lobby)) => match self.duel_phase.clone() {
                    DuelPhase::Waiting { lobby_id } if lobby.lobby_id == lobby_id => {
                        if lobby.status == "playing" && !lobby.guest_id.is_empty() {
                            self.duel_active = Some(lobby);
                            self.duel_phase = DuelPhase::Playing {
                                lobby_id,
                                is_bot: false,
                            };
                            self.duel_status = "Rakip katıldı! Düello başladı!".to_string();
                            self.push_toast(
                                "RAKİP KATILDI! DÜELLO BAŞLADI!".to_string(),
                                Color32::from_rgb(245, 165, 20),
                            );
                            self.generate_next_duel_question();
                        } else if lobby.status == "cancelled" {
                            self.duel_active = None;
                            self.duel_phase = DuelPhase::Lobby;
                            self.duel_status = "Lobi iptal edildi.".to_string();
                            self.push_toast(
                                "Lobi iptal edildi.".to_string(),
                                Color32::from_rgb(210, 82, 42),
                            );
                        } else {
                            self.duel_active = Some(lobby);
                        }
                    }
                    DuelPhase::Playing {
                        lobby_id,
                        is_bot: false,
                    } if lobby.lobby_id == lobby_id => {
                        if lobby.status == "finished" {
                            self.finalize_duel(lobby, false);
                        } else if lobby.status == "cancelled" {
                            self.duel_active = None;
                            self.duel_phase = DuelPhase::Lobby;
                            self.duel_status = "Düello rakip tarafından iptal edildi.".to_string();
                            self.push_toast(
                                "Düello iptal edildi.".to_string(),
                                Color32::from_rgb(210, 82, 42),
                            );
                        } else if self.duel_action_rxs.is_empty() {
                            // Ucus halinde yerel vurus yokken guncel snapshot uygula (HP titremesini onler)
                            let cur_updated = self
                                .duel_active
                                .as_ref()
                                .map(|c| c.updated_at)
                                .unwrap_or(0);
                            if lobby.updated_at >= cur_updated {
                                self.duel_active = Some(lobby);
                            }
                        }
                    }
                    _ => {}
                },
                Ok(None) => {}
                Err(e) => {
                    self.duel_status = format!("Bağlantı gecikti: {}", e);
                }
            }
        }

        if self.screen == Screen::Duel {
            match self.duel_phase.clone() {
                DuelPhase::Lobby => {
                    if self.last_duel_list_poll.elapsed() >= Duration::from_secs(4) {
                        self.trigger_duel_list();
                    }
                    if valid_firebase_url(&self.firebase_cfg).is_some() {
                        ctx.request_repaint_after(Duration::from_secs(4));
                    }
                }
                DuelPhase::Waiting { lobby_id }
                | DuelPhase::Playing {
                    lobby_id,
                    is_bot: false,
                } => {
                    if self.duel_poll_rx.is_none()
                        && self.last_duel_state_poll.elapsed() >= Duration::from_millis(1200)
                    {
                        if let Some(base_url) = valid_firebase_url(&self.firebase_cfg) {
                            self.last_duel_state_poll = Instant::now();
                            self.duel_poll_rx =
                                Some(spawn_duel_fetch(self.http_agent.clone(), base_url, lobby_id));
                        }
                    }
                    ctx.request_repaint_after(Duration::from_millis(1200));
                }
                _ => {}
            }
        }
    }

    // ---------------- GUNCELLEME KONTROLU ----------------

    fn trigger_update_check(&mut self) {
        if self.update_rx.is_some() {
            return;
        }
        let repo = self.local_cfg.github_repo.trim().to_string();
        if !is_valid_github_repo(&repo) {
            self.update_status =
                "GitHub deposunu 'kullanici/repo' biçiminde gir.".to_string();
            return;
        }
        save_local_config(&self.local_cfg);
        self.update_status = "GitHub Releases kontrol ediliyor...".to_string();
        self.update_rx = Some(spawn_update_check(
            self.http_agent.clone(),
            repo,
            APP_VERSION.to_string(),
        ));
    }

    fn poll_update_check(&mut self) {
        let res = self.update_rx.as_ref().and_then(|rx| rx.try_recv().ok());
        if let Some(r) = res {
            self.update_rx = None;
            match r {
                UpdateCheckResult::UpToDate { current, latest } => {
                    self.update_status =
                        format!("Güncelsin! (Kurulu: v{} • Son: {})", current, latest);
                    self.update_release_url = None;
                    self.update_deb_url = None;
                }
                UpdateCheckResult::Available {
                    current,
                    latest,
                    url,
                    deb_url,
                } => {
                    self.update_status =
                        format!("Yeni sürüm var: {} (Kurulu: v{})", latest, current);
                    self.update_release_url = Some(url);
                    self.update_deb_url = deb_url;
                    self.push_toast(
                        format!("Yeni sürüm mevcut: {}!", latest),
                        Color32::from_rgb(19, 108, 210),
                    );
                }
                UpdateCheckResult::Error(e) => {
                    self.update_status = format!("Güncelleme kontrol hatası: {}", e);
                }
            }
        }
    }

    // ---------------- OZEL KELIME YONETIMI ----------------

    fn add_custom_words(&mut self, incoming: Vec<WordEntry>) -> usize {
        let mut existing: HashSet<String> = self
            .custom_words
            .iter()
            .map(|w| w.en.to_lowercase())
            .collect();
        let mut added = 0;
        for mut w in incoming {
            w.en = w.en.trim().to_string();
            w.tr = w.tr.trim().to_string();
            if w.en.is_empty() || w.tr.is_empty() {
                continue;
            }
            if existing.insert(w.en.to_lowercase()) {
                self.custom_words.push(w);
                added += 1;
            }
        }
        if added > 0 {
            save_custom_words(&self.custom_words);
            self.rebuild_word_pool();
        }
        added
    }

    fn save_now(&mut self) {
        let elapsed = self.session_tick.elapsed().as_secs();
        if elapsed > 0 {
            self.save.total_play_seconds += elapsed;
            self.session_tick = Instant::now();
        }
        self.save_dirty = false;
        save_to_disk(&self.save);
    }

    // ---------------- CIZIM: ARKA PLAN & UST BAR ----------------

    fn draw_background(&self, ctx: &egui::Context, rect: Rect) {
        let painter = ctx.layer_painter(egui::LayerId::background());
        if let Some(tex) = &self.bg_tex {
            let tex_size = tex.size_vec2();
            let screen_ratio = rect.width() / rect.height().max(1.0);
            let tex_ratio = tex_size.x / tex_size.y.max(1.0);
            let uv = if screen_ratio > tex_ratio {
                let h = tex_ratio / screen_ratio;
                let y0 = (1.0 - h) * 0.5;
                Rect::from_min_max(Pos2::new(0.0, y0), Pos2::new(1.0, y0 + h))
            } else {
                let w = screen_ratio / tex_ratio;
                let x0 = (1.0 - w) * 0.5;
                Rect::from_min_max(Pos2::new(x0, 0.0), Pos2::new(x0 + w, 1.0))
            };
            painter.image(tex.id(), rect, uv, Color32::WHITE);
            painter.rect_filled(
                rect,
                Rounding::ZERO,
                Color32::from_rgba_unmultiplied(8, 10, 16, 85),
            );
        } else {
            painter.rect_filled(rect, Rounding::ZERO, Color32::from_rgb(16, 18, 24));
            for i in 0..90u32 {
                let fx = ((i.wrapping_mul(7919) % 1000) as f32) / 1000.0;
                let fy = ((i.wrapping_mul(3571) % 1000) as f32) / 1000.0;
                let r = if i % 7 == 0 { 1.9 } else { 1.1 };
                let a = if i % 5 == 0 { 180 } else { 95 };
                painter.circle_filled(
                    Pos2::new(rect.left() + fx * rect.width(), rect.top() + fy * rect.height()),
                    r,
                    Color32::from_rgba_unmultiplied(235, 240, 255, a),
                );
            }
            let base_y = rect.bottom() - rect.height() * 0.14;
            let cx = rect.center().x;
            let mw = (rect.width() * 0.34).min(460.0);
            let mh = (rect.height() * 0.25).min(190.0);
            let body = Rect::from_min_max(
                Pos2::new(cx - mw * 0.5, base_y - mh),
                Pos2::new(cx + mw * 0.5, base_y),
            );
            painter.rect_filled(body, Rounding::ZERO, Color32::from_rgb(38, 41, 49));
            let col_w = mw / 14.0;
            for c in 0..8 {
                let x = body.left() + mw * 0.08 + c as f32 * col_w * 1.65;
                painter.rect_filled(
                    Rect::from_min_size(
                        Pos2::new(x, body.top() + 18.0),
                        Vec2::new(col_w * 0.58, mh - 18.0),
                    ),
                    Rounding::ZERO,
                    Color32::from_rgb(24, 26, 33),
                );
            }
            
