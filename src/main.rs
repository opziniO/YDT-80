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
    last_activity: Instant,
    session_tick: Instant,
    app_started_at: Instant,
    opened_at_unix: u64,
    session_event_id: String,
    energy_shutdown_logged: bool,
    energy_exit_logged: bool,
    last_save_tick: Instant,
    save_dirty: bool,
    next_q_timer: Option<Instant>,
    idle_shutdown_err: Option<(String, Instant)>,

    // Achievement session trackers
    session_no_hint_correct: u32,
    session_used_hint: bool,
    duel_dropped_low_hp: bool,
    duel_made_mistake: bool,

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
        let cw_count = custom_words.len() as u32;
        if save.custom_words_count != cw_count {
            save.custom_words_count = cw_count;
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
        let opened_at_unix = unix_secs();
        let (today_tr, time_tr) = energy_log::tr_date_time(opened_at_unix);
        // Onceki kapanistan bu acilisa kadar 08:15-15:50 arasinda kapali kalinan sureyi ekle
        if save.energy_today_date_tr != today_tr {
            save.energy_today_date_tr = today_tr.clone();
            save.energy_saved_secs_today = 0;
            save_changed = true;
        }
        if save.energy_last_shutdown_unix > 0 && opened_at_unix > save.energy_last_shutdown_unix {
            let added_total = energy_log::school_window_overlap_secs(
                save.energy_last_shutdown_unix,
                opened_at_unix,
            );
            if added_total > 0 {
                save.energy_saved_secs_total =
                    save.energy_saved_secs_total.saturating_add(added_total);
                // Bugune dusen kismi ayrica kaydet
                let today_start_tr = (opened_at_unix as i64 + 3 * 3600).div_euclid(86_400) * 86_400 - 3 * 3600;
                let today_start_unix = today_start_tr.max(0) as u64;
                let added_today = energy_log::school_window_overlap_secs(
                    save.energy_last_shutdown_unix.max(today_start_unix),
                    opened_at_unix,
                );
                save.energy_saved_secs_today =
                    save.energy_saved_secs_today.saturating_add(added_today);
                save_changed = true;
            }
        }
        if save_changed {
            save_to_disk(&save);
        }
        let board_id = energy_log::anonymous_board_id(&save.player_id);
        let session_event_id = format!("{}_{}", opened_at_unix, board_id);
        if let Some(base_url) = valid_firebase_url(&firebase_cfg) {
            energy_log::spawn_flush_pending(base_url.clone());
            let start_log = energy_log::EnergyLog {
                event_id: session_event_id.clone(),
                board_id,
                school: save.school.clone(),
                opened_at: opened_at_unix,
                shutdown_at: opened_at_unix,
                date_tr: today_tr,
                time_tr,
                session_secs: 0,
                idle_secs: 0,
                system_uptime_secs: energy_log::read_system_uptime_secs(),
                reason: "session_start".to_string(),
                closed_by_app: false,
                app_version: APP_VERSION.to_string(),
            };
            energy_log::spawn_send_async(base_url, start_log);
        }
        let local_cfg = load_local_config();
        let http_agent = http_agent();
        let duel_history = load_duel_history();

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
            last_activity: Instant::now(),
            session_tick: Instant::now(),
            app_started_at: Instant::now(),
            opened_at_unix,
            session_event_id,
            energy_shutdown_logged: false,
            energy_exit_logged: false,
            last_save_tick: Instant::now(),
            save_dirty: false,
            next_q_timer: None,
            idle_shutdown_err: None,
            session_no_hint_correct: 0,
            session_used_hint: false,
            duel_dropped_low_hp: false,
            duel_made_mistake: false,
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
        let q_mode = q.mode;
        let q_used_hint = q.used_hint;
        let q_is_academic = {
            let c = q.word.cefr.trim().to_ascii_uppercase();
            c.starts_with("C1") || c.starts_with("C2") || q.word.level >= 8
        };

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
            if q_mode == GameMode::FillBlank {
                self.save.fill_blank_correct = self.save.fill_blank_correct.saturating_add(1);
            }
            if q_is_academic {
                self.save.academic_correct = self.save.academic_correct.saturating_add(1);
            }
            if !q_used_hint && !self.session_used_hint {
                self.session_no_hint_correct = self.session_no_hint_correct.saturating_add(1);
                if self.session_no_hint_correct >= 20 {
                    self.save.pure_talent_unlocked = true;
                }
            }
        } else {
            self.save.streak = 0;
            self.save.wrong_streak += 1;
        }
        if is_morning_tr(unix_secs()) {
            self.save.morning_answered = self.save.morning_answered.saturating_add(1);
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
        self.duel_dropped_low_hp = false;
        self.duel_made_mistake = false;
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
        let q_mode = q.mode;
        let q_is_academic = {
            let c = q.word.cefr.trim().to_ascii_uppercase();
            c.starts_with("C1") || c.starts_with("C2") || q.word.level >= 8
        };

        q.answered = chosen.or(Some(usize::MAX));
        q.timed_out = timed_out;

        if !is_correct {
            self.duel_made_mistake = true;
        }
        if is_morning_tr(unix_secs()) {
            self.save.morning_answered = self.save.morning_answered.saturating_add(1);
        }
        if is_correct {
            if q_mode == GameMode::FillBlank {
                self.save.fill_blank_correct = self.save.fill_blank_correct.saturating_add(1);
            }
            if q_is_academic {
                self.save.academic_correct = self.save.academic_correct.saturating_add(1);
            }
            if !used_hint && !self.session_used_hint {
                self.session_no_hint_correct = self.session_no_hint_correct.saturating_add(1);
                if self.session_no_hint_correct >= 20 {
                    self.save.pure_talent_unlocked = true;
                }
            }
        }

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
        if my_hp_now > 0 && my_hp_now < 150 {
            self.duel_dropped_low_hp = true;
        }
        let new_duel_badges = refresh_badges(&mut self.save);
        for b in new_duel_badges {
            self.push_toast(
                format!("ROZET KAZANILDI: {}!", b.title()),
                Color32::from_rgb(240, 175, 18),
            );
        }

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
        if lobby.host_hp > 0 && lobby.host_hp < 150 {
            self.duel_dropped_low_hp = true;
        }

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

        if won {
            if self.duel_dropped_low_hp {
                self.save.clutch_won = true;
            }
            if my_hp >= DUEL_MAX_HP && !self.duel_made_mistake {
                self.save.flawless_duel_won = true;
            }
            if is_bot {
                self.save.bot_win_streak = self.save.bot_win_streak.saturating_add(1);
            } else {
                self.save.online_duel_win_streak =
                    self.save.online_duel_win_streak.saturating_add(1);
            }
        } else if is_bot {
            self.save.bot_win_streak = 0;
        } else {
            self.save.online_duel_win_streak = 0;
        }

        let mut elo_delta = 0;
        if !is_bot && !self.applied_duel_ids.contains(&lobby.lobby_id) {
            self.applied_duel_ids.insert(lobby.lobby_id.clone());
            let reward = lobby.elo_reward.max(50);
            elo_delta = if won { reward } else { -(reward / 2) };
            self.save.elo = (self.save.elo + elo_delta).max(100);
            if self.save.elo > self.save.peak_elo {
                self.save.peak_elo = self.save.elo;
            }
            self.trigger_sync();
        }
        let unlocked = refresh_badges(&mut self.save);
        save_to_disk(&self.save);
        for b in unlocked {
            self.push_toast(
                format!("ROZET KAZANILDI: {}!", b.title()),
                Color32::from_rgb(240, 175, 18),
            );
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
                    self.duel_dropped_low_hp = false;
                    self.duel_made_mistake = false;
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
                            self.duel_dropped_low_hp = false;
                            self.duel_made_mistake = false;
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
            self.save.custom_words_count = self.custom_words.len() as u32;
            if added >= 2 || self.custom_words.len() >= 25 {
                self.save.imported_custom_list = true;
            }
            let unlocked = refresh_badges(&mut self.save);
            save_to_disk(&self.save);
            for b in unlocked {
                self.push_toast(
                    format!("ROZET KAZANILDI: {}!", b.title()),
                    Color32::from_rgb(240, 175, 18),
                );
            }
        }
        added
    }

    fn send_energy_event_sync(&mut self, reason: &str, closed_by_app: bool, idle_secs: u64) {
        let now = unix_secs();
        self.save.energy_last_shutdown_unix = now;
        self.save.energy_last_shutdown_by_app = closed_by_app;
        if closed_by_app {
            self.save.energy_auto_shutdown_count =
                self.save.energy_auto_shutdown_count.saturating_add(1);
        }
        save_to_disk(&self.save);

        let Some(base_url) = valid_firebase_url(&self.firebase_cfg) else {
            return;
        };
        let (date_tr, time_tr) = energy_log::tr_date_time(now);
        let board_id = energy_log::anonymous_board_id(&self.save.player_id);
        let event_id = format!("{}_{}", self.session_event_id, reason);
        let log = energy_log::EnergyLog {
            event_id,
            board_id,
            school: self.save.school.clone(),
            opened_at: self.opened_at_unix,
            shutdown_at: now,
            date_tr,
            time_tr,
            session_secs: self.app_started_at.elapsed().as_secs(),
            idle_secs,
            system_uptime_secs: energy_log::read_system_uptime_secs(),
            reason: reason.to_string(),
            closed_by_app,
            app_version: APP_VERSION.to_string(),
        };
        energy_log::record_and_send_sync(&base_url, log);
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
            painter.rect_filled(
                Rect::from_min_size(
                    Pos2::new(rect.left(), base_y),
                    Vec2::new(rect.width(), rect.bottom() - base_y),
                ),
                Rounding::ZERO,
                Color32::from_rgb(27, 30, 38),
            );
        }
    }

    fn draw_top_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let bar_h = 62.0;
        let avail_w = ui.available_width();
        let (bar_rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, bar_h), egui::Sense::hover());

        let exit_size = 44.0;
        let pill_rect = Rect::from_min_max(
            bar_rect.min,
            Pos2::new(bar_rect.max.x - exit_size - 16.0, bar_rect.max.y),
        );
        ui.painter().rect_filled(
            pill_rect,
            Rounding::same(31.0),
            Color32::from_rgb(252, 252, 254),
        );

        let ring_center = Pos2::new(pill_rect.left() + 34.0, pill_rect.center().y);
        draw_faceit_ring(ui.painter(), ring_center, 22.0, self.save.elo);

        let elo_text_color = if self.save.elo >= 4000 {
            Color32::from_rgb(168, 52, 235)
        } else {
            Color32::from_rgb(247, 198, 24)
        };
        ui.painter().text(
            Pos2::new(pill_rect.left() + 68.0, pill_rect.center().y),
            Align2::LEFT_CENTER,
            format!("{}", self.save.elo),
            FontId::proportional(28.0),
            elo_text_color,
        );

        if pill_rect.width() > 740.0 {
            let tag = if pill_rect.width() > 920.0 {
                format!(
                    "{}  •  {}  •  {}",
                    level_cefr(self.save.elo),
                    ielts_estimate(self.save.elo),
                    self.save.name
                )
            } else {
                format!(
                    "{}  •  {}",
                    level_cefr(self.save.elo),
                    ielts_estimate(self.save.elo)
                )
            };
            ui.painter().text(
                Pos2::new(pill_rect.left() + 162.0, pill_rect.center().y + 1.0),
                Align2::LEFT_CENTER,
                tag,
                FontId::proportional(14.0),
                Color32::from_rgb(110, 114, 126),
            );
        }

        let ctrl_w = 104.0;
        let ctrl_h = 44.0;
        let ctrl_rect = Rect::from_min_size(
            Pos2::new(
                pill_rect.right() - ctrl_w - 14.0,
                pill_rect.center().y - ctrl_h * 0.5,
            ),
            Vec2::new(ctrl_w, ctrl_h),
        );
        ui.painter().rect_filled(
            ctrl_rect,
            Rounding::same(22.0),
            Color32::from_rgb(203, 205, 210),
        );

        // DUELLO butonu (vektor capraz kilic + yazi — font bagimsiz)
        let duel_w = 118.0;
        let duel_rect = Rect::from_min_size(
            Pos2::new(
                ctrl_rect.left() - duel_w - 10.0,
                pill_rect.center().y - ctrl_h * 0.5,
            ),
            Vec2::new(duel_w, ctrl_h),
        );
        let duel_resp = ui.interact(duel_rect, egui::Id::new("top_duel_btn"), egui::Sense::click());
        let duel_bg = if self.screen == Screen::Duel {
            Color32::from_rgb(224, 52, 46)
        } else if duel_resp.hovered() {
            Color32::from_rgb(245, 148, 22)
        } else {
            Color32::from_rgb(235, 120, 24)
        };
        ui.painter()
            .rect_filled(duel_rect, Rounding::same(22.0), duel_bg);
        draw_crossed_swords(
            ui.painter(),
            Pos2::new(duel_rect.left() + 24.0, duel_rect.center().y),
            10.0,
            Color32::WHITE,
        );
        ui.painter().text(
            Pos2::new(duel_rect.center().x + 12.0, duel_rect.center().y),
            Align2::CENTER_CENTER,
            "DÜELLO",
            FontId::proportional(14.0),
            Color32::WHITE,
        );
        if duel_resp.on_hover_text("1v1 Düello (1000 HP)").clicked() {
            if self.screen == Screen::Duel {
                self.screen = Screen::Game;
            } else {
                self.screen = Screen::Duel;
                if matches!(self.duel_phase, DuelPhase::Lobby) {
                    self.trigger_duel_list();
                }
            }
        }

        // ≡ Siralama butonu
        let lb_rect = Rect::from_min_size(ctrl_rect.min, Vec2::new(ctrl_w * 0.5, ctrl_h));
        let lb_resp = ui.interact(lb_rect, egui::Id::new("top_lb_btn"), egui::Sense::click());
        let lbc = lb_rect.center();
        let stroke_col = if self.screen == Screen::Leaderboard {
            Color32::from_rgb(22, 104, 206)
        } else {
            Color32::from_rgb(35, 38, 45)
        };
        ui.painter()
            .add(Shape::circle_stroke(lbc, 15.0, Stroke::new(1.8, stroke_col)));
        for dy in [-5.0, 0.0, 5.0] {
            ui.painter().line_segment(
                [
                    Pos2::new(lbc.x - 7.5, lbc.y + dy),
                    Pos2::new(lbc.x + 7.5, lbc.y + dy),
                ],
                Stroke::new(2.0, stroke_col),
            );
        }
        if lb_resp
            .on_hover_text("Dünya & Okullar Arası Sıralama")
            .clicked()
        {
            if self.screen == Screen::Leaderboard {
                self.screen = Screen::Game;
            } else {
                self.screen = Screen::Leaderboard;
                self.trigger_sync();
            }
        }

        // ⚙ Ayarlar / X Geri don butonu
        let set_rect = Rect::from_min_size(
            Pos2::new(ctrl_rect.left() + ctrl_w * 0.5, ctrl_rect.top()),
            Vec2::new(ctrl_w * 0.5, ctrl_h),
        );
        let set_resp = ui.interact(set_rect, egui::Id::new("top_set_btn"), egui::Sense::click());
        let sc = set_rect.center();
        if matches!(
            self.screen,
            Screen::Settings | Screen::Leaderboard | Screen::Duel
        ) {
            ui.painter().add(Shape::circle_stroke(
                sc,
                15.0,
                Stroke::new(1.8, Color32::from_rgb(35, 38, 45)),
            ));
            ui.painter().line_segment(
                [Pos2::new(sc.x - 6.0, sc.y - 6.0), Pos2::new(sc.x + 6.0, sc.y + 6.0)],
                Stroke::new(2.2, Color32::from_rgb(35, 38, 45)),
            );
            ui.painter().line_segment(
                [Pos2::new(sc.x + 6.0, sc.y - 6.0), Pos2::new(sc.x - 6.0, sc.y + 6.0)],
                Stroke::new(2.2, Color32::from_rgb(35, 38, 45)),
            );
        } else {
            let gcol = Color32::from_rgb(35, 38, 45);
            ui.painter()
                .add(Shape::circle_stroke(sc, 8.5, Stroke::new(3.6, gcol)));
            for k in 0..8 {
                let ang = (k as f32) * std::f32::consts::PI / 4.0;
                let p1 = Pos2::new(sc.x + ang.cos() * 10.0, sc.y + ang.sin() * 10.0);
                let p2 = Pos2::new(sc.x + ang.cos() * 14.2, sc.y + ang.sin() * 14.2);
                ui.painter().line_segment([p1, p2], Stroke::new(4.2, gcol));
            }
            ui.painter()
                .circle_filled(sc, 4.2, Color32::from_rgb(203, 205, 210));
        }
        if set_resp.on_hover_text("Ayarlar / Geri Dön").clicked() {
            if matches!(
                self.screen,
                Screen::Settings | Screen::Leaderboard | Screen::Duel
            ) {
                self.screen = Screen::Game;
                self.confirm_reset = false;
                self.save_now();
            } else {
                self.screen = Screen::Settings;
            }
        }

        // En sag: Kirmizi X cikis butonu
        let exit_center = Pos2::new(bar_rect.max.x - exit_size * 0.5, bar_rect.center().y);
        let exit_rect = Rect::from_center_size(exit_center, Vec2::splat(exit_size));
        let exit_resp = ui.interact(exit_rect, egui::Id::new("top_exit_btn"), egui::Sense::click());
        let red_col = if exit_resp.hovered() {
            Color32::from_rgb(210, 32, 32)
        } else {
            Color32::from_rgb(235, 50, 48)
        };
        ui.painter()
            .circle_filled(exit_center, exit_size * 0.5, red_col);
        ui.painter().line_segment(
            [
                Pos2::new(exit_center.x - 9.0, exit_center.y - 9.0),
                Pos2::new(exit_center.x + 9.0, exit_center.y + 9.0),
            ],
            Stroke::new(4.2, Color32::WHITE),
        );
        ui.painter().line_segment(
            [
                Pos2::new(exit_center.x + 9.0, exit_center.y - 9.0),
                Pos2::new(exit_center.x - 9.0, exit_center.y + 9.0),
            ],
            Stroke::new(4.2, Color32::WHITE),
        );
        if exit_resp.on_hover_text("Kaydet ve Çık").clicked() {
            self.save_now();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    // ---------------- CIZIM: KVKK UYUMLU ONBOARDING ----------------

    fn draw_onboarding(&mut self, ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.14).max(20.0));
            egui::Frame::none()
                .fill(Color32::from_rgba_unmultiplied(255, 255, 255, 246))
                .rounding(Rounding::same(26.0))
                .inner_margin(egui::Margin::symmetric(36.0, 28.0))
                .show(ui, |ui| {
                    ui.set_max_width(520.0);
                    ui.heading(
                        egui::RichText::new("HOŞ GELDİN! • OKULUNU SEÇ")
                            .size(26.0)
                            .color(Color32::from_rgb(22, 24, 30))
                            .strong(),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(
                            "KVKK uyumlu anonim mod: Gerçek ad, soyad veya doğum tarihi toplanmaz.",
                        )
                        .size(14.0)
                        .color(Color32::from_rgb(38, 128, 56))
                        .strong(),
                    );
                    ui.add_space(16.0);

                    ui.label(
                        egui::RichText::new("ANONİM TAKMA AD (İSTEĞE BAĞLI)")
                            .strong()
                            .size(14.0),
                    );
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.save.name)
                                .hint_text("Örn: ANONİM-4821")
                                .desired_width(300.0)
                                .font(FontId::proportional(19.0)),
                        );
                        if ui.button("Yeni Kod Üret").clicked() {
                            self.save.name = generate_anon_name();
                        }
                    });
                    ui.add_space(14.0);

                    ui.label(
                        egui::RichText::new("OKUL ADI (SIRALAMA İÇİN ZORUNLU)")
                            .strong()
                            .size(14.0),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.save.school)
                            .hint_text("Örn: Atatürk Anadolu Lisesi")
                            .desired_width(420.0)
                            .font(FontId::proportional(19.0)),
                    );

                    if !self.onboarding_err.is_empty() {
                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new(&self.onboarding_err)
                                .color(Color32::from_rgb(210, 35, 35))
                                .strong(),
                        );
                    }

                    ui.add_space(20.0);
                    let btn = egui::Button::new(
                        egui::RichText::new("BAŞLA")
                            .size(21.0)
                            .color(Color32::WHITE)
                            .strong(),
                    )
                    .fill(Color32::from_rgb(19, 104, 206))
                    .rounding(Rounding::same(22.0))
                    .min_size(Vec2::new(220.0, 50.0));

                    if ui.add(btn).clicked() {
                        if self.save.school.trim().len() < 3 {
                            self.onboarding_err = "Lütfen okul adını eksiksiz gir.".to_string();
                        } else {
                            if self.save.name.trim().is_empty() {
                                self.save.name = generate_anon_name();
                            } else {
                                self.save.name = tr_upper(self.save.name.trim());
                            }
                            self.save.school = self.save.school.trim().to_string();
                            self.save.onboarded = true;
                            self.onboarding_err.clear();
                            self.save_now();
                            self.trigger_sync();
                            self.screen = Screen::Game;
                        }
                    }
                });
        });
    }

    // ---------------- CIZIM: SOLO OYUN ----------------

    fn toggle_hint(&mut self) {
        self.show_hint = !self.show_hint;
        if self.show_hint {
            self.session_used_hint = true;
            self.session_no_hint_correct = 0;
            if let Some(ref mut q) = self.current_q {
                q.used_hint = true;
            }
        }
    }

    fn toggle_duel_hint(&mut self) {
        self.duel_show_hint = !self.duel_show_hint;
        if self.duel_show_hint {
            self.session_used_hint = true;
            self.session_no_hint_correct = 0;
            if let Some(ref mut q) = self.duel_q {
                q.used_hint = true;
            }
        }
    }

    // ---------------- CIZIM: 1v1 DUELLO EKRANI ----------------

    fn draw_duel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        match self.duel_phase.clone() {
            DuelPhase::Lobby => self.draw_duel_lobby(ui),
            DuelPhase::Waiting { .. } => self.draw_duel_waiting(ui, ctx),
            DuelPhase::Playing { is_bot, .. } => self.draw_duel_playing(ui, ctx, is_bot),
            DuelPhase::Finished {
                lobby_name,
                opponent_name,
                won,
                my_hp,
                opp_hp,
                elo_delta,
                is_bot,
            } => self.draw_duel_finished(
                ui,
                &lobby_name,
                &opponent_name,
                won,
                my_hp,
                opp_hp,
                elo_delta,
                is_bot,
            ),
        }
    }

    fn draw_duel_lobby(&mut self, ui: &mut egui::Ui) {
        ui.add_space(10.0);
        let card_h = (ui.available_height() - 10.0).max(360.0);
        let mut join_target: Option<DuelLobby> = None;
        let mut cancel_own_id: Option<String> = None;
        let mut want_bot = false;
        let mut want_refresh = false;
        let mut want_create = false;
        let busy = self.duel_lobby_busy;
        let my_id = self.save.player_id.clone();

        egui::Frame::none()
            .fill(Color32::from_rgba_unmultiplied(255, 255, 255, 248))
            .rounding(Rounding::same(26.0))
            .inner_margin(egui::Margin::symmetric(24.0, 18.0))
            .show(ui, |ui| {
                ui.set_min_height(card_h);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("1v1 DÜELLO LOBİSİ (1000 HP)")
                            .size(23.0)
                            .strong()
                            .color(Color32::from_rgb(18, 20, 26)),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new("Yenile")
                                    .min_size(Vec2::new(76.0, 36.0))
                                    .rounding(Rounding::same(12.0)),
                            )
                            .clicked()
                        {
                            want_refresh = true;
                        }
                        if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new("Hızlı Pratik (Bot)")
                                        .color(Color32::WHITE)
                                        .strong(),
                                )
                                .fill(Color32::from_rgb(232, 122, 24))
                                .rounding(Rounding::same(14.0))
                                .min_size(Vec2::new(156.0, 36.0)),
                            )
                            .clicked()
                        {
                            want_bot = true;
                        }
                    });
                });
                ui.label(
                    egui::RichText::new(&self.duel_status)
                        .size(13.0)
                        .color(Color32::from_rgb(80, 88, 102)),
                );
                ui.add_space(10.0);

                ui.columns(2, |cols| {
                    // Sol: Lobi Olustur + Acik Lobiler
                    let left = &mut cols[0];
                    egui::Frame::none()
                        .fill(Color32::from_rgb(236, 238, 242))
                        .rounding(Rounding::same(16.0))
                        .inner_margin(egui::Margin::same(14.0))
                        .show(left, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(egui::RichText::new("YENİ LOBİ OLUŞTUR").strong().size(15.0));
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                ui.label("Lobi Adı:");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.duel_lobby_name_input)
                                        .desired_width((ui.available_width() - 4.0).max(110.0))
                                        .font(FontId::proportional(15.0)),
                                );
                            });
                            ui.add_space(6.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.label("Ödül:");
                                for reward in [50, 100] {
                                    let active = self.duel_elo_reward_choice == reward;
                                    let b = egui::Button::new(
                                        egui::RichText::new(format!("{} ELO", reward))
                                            .strong()
                                            .color(if active {
                                                Color32::WHITE
                                            } else {
                                                Color32::BLACK
                                            }),
                                    )
                                    .fill(if active {
                                        Color32::from_rgb(19, 108, 210)
                                    } else {
                                        Color32::from_rgb(214, 218, 224)
                                    })
                                    .rounding(Rounding::same(12.0))
                                    .min_size(Vec2::new(78.0, 34.0));
                                    if ui.add(b).clicked() {
                                        self.duel_elo_reward_choice = reward;
                                    }
                                }
                                let create_btn = egui::Button::new(
                                    egui::RichText::new(if busy {
                                        "İŞLENİYOR..."
                                    } else {
                                        "LOBİ KUR"
                                    })
                                    .color(Color32::WHITE)
                                    .strong(),
                                )
                                .fill(if busy {
                                    Color32::from_rgb(130, 148, 134)
                                } else {
                                    Color32::from_rgb(28, 152, 58)
                                })
                                .rounding(Rounding::same(14.0))
                                .min_size(Vec2::new(112.0, 36.0));
                                if ui.add_enabled(!busy, create_btn).clicked() {
                                    want_create = true;
                                }
                            });
                            ui.add_space(4.0);
                            ui.label(
                                egui::RichText::new(
                                    "Doğru: 100 HP + zorluk + hız + seri bonusu  •  Yanlış: -60 HP",
                                )
                                .size(12.0)
                                .color(Color32::from_rgb(90, 94, 104)),
                            );
                        });

                    left.add_space(10.0);
                    left.label(egui::RichText::new("AÇIK LOBİLER").strong().size(15.0));
                    left.add_space(4.0);
                    let lobbies_h = left.available_height().max(110.0);
                    egui::ScrollArea::vertical()
                        .id_salt("duel_open_lobbies")
                        .auto_shrink([false, false])
                        .max_height(lobbies_h)
                        .show(left, |ui| {
                            let row_w = (ui.available_width() - 6.0).max(200.0);
                            if self.duel_lobbies.is_empty() {
                                ui.label(
                                    egui::RichText::new(
                                        "Şu an açık lobi yok. Yukarıdan lobi kurabilir veya Bot ile pratik yapabilirsin.",
                                    )
                                    .color(Color32::from_rgb(110, 114, 124)),
                                );
                            } else {
                                for lobby in &self.duel_lobbies {
                                    let is_mine = lobby.host_id == my_id;
                                    egui::Frame::none()
                                        .fill(if is_mine {
                                            Color32::from_rgb(232, 240, 255)
                                        } else {
                                            Color32::from_rgb(244, 246, 250)
                                        })
                                        .rounding(Rounding::same(12.0))
                                        .inner_margin(egui::Margin::symmetric(12.0, 9.0))
                                        .show(ui, |ui| {
                                            ui.set_width((row_w - 24.0).max(160.0));
                                            ui.horizontal(|ui| {
                                                let avail = ui.available_width();
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(egui::Align::Center),
                                                    |ui| {
                                                        if is_mine {
                                                            if ui
                                                                .add(
                                                                    egui::Button::new(
                                                                        egui::RichText::new("KAPAT")
                                                                            .color(Color32::WHITE)
                                                                            .strong(),
                                                                    )
                                                                    .fill(Color32::from_rgb(208, 48, 48))
                                                                    .rounding(Rounding::same(12.0))
                                                                    .min_size(Vec2::new(78.0, 34.0)),
                                                                )
                                                                .clicked()
                                                            {
                                                                cancel_own_id = Some(lobby.lobby_id.clone());
                                                            }
                                                        } else {
                                                            let join_btn = egui::Button::new(
                                                                egui::RichText::new("KATIL")
                                                                    .color(Color32::WHITE)
                                                                    .strong(),
                                                            )
                                                            .fill(Color32::from_rgb(19, 108, 210))
                                                            .rounding(Rounding::same(12.0))
                                                            .min_size(Vec2::new(78.0, 34.0));
                                                            if ui
                                                                .add_enabled(!busy, join_btn)
                                                                .clicked()
                                                            {
                                                                join_target = Some(lobby.clone());
                                                            }
                                                        }
                                                        let text_w = (avail - 90.0).max(80.0);
                                                        ui.allocate_ui_with_layout(
                                                            Vec2::new(text_w, 38.0),
                                                            egui::Layout::top_down(egui::Align::Min),
                                                            |ui| {
                                                                ui.set_max_width(text_w);
                                                                let title = if is_mine {
                                                                    format!("{} (Senin lobin)", lobby.lobby_name)
                                                                } else {
                                                                    lobby.lobby_name.clone()
                                                                };
                                                                ui.add(
                                                                    egui::Label::new(
                                                                        egui::RichText::new(title)
                                                                            .size(15.0)
                                                                            .strong(),
                                                                    )
                                                                    .truncate(),
                                                                );
                                                                ui.add(
                                                                    egui::Label::new(
                                                                        egui::RichText::new(format!(
                                                                            "{} ({}) • {} ELO • Ödül: {} ELO",
                                                                            lobby.host_name,
                                                                            lobby.host_school,
                                                                            lobby.host_elo,
                                                                            lobby.elo_reward
                                                                        ))
                                                                        .size(12.0)
                                                                        .color(Color32::from_rgb(96, 100, 112)),
                                                                    )
                                                                    .truncate(),
                                                                );
                                                            },
                                                        );
                                                    },
                                                );
                                            });
                                        });
                                    ui.add_space(4.0);
                                }
                            }
                        });

                    // Sag: Duello Gecmisi
                    let right = &mut cols[1];
                    right.label(egui::RichText::new("SON DÜELLO GEÇMİŞİ").strong().size(15.0));
                    right.add_space(6.0);
                    let hist_h = right.available_height().max(150.0);
                    egui::ScrollArea::vertical()
                        .id_salt("duel_history_list")
                        .auto_shrink([false, false])
                        .max_height(hist_h)
                        .show(right, |ui| {
                            let row_w = (ui.available_width() - 6.0).max(200.0);
                            if self.duel_history.is_empty() {
                                ui.label(
                                    egui::RichText::new("Henüz tamamlanan düello yok.")
                                        .color(Color32::from_rgb(110, 114, 124)),
                                );
                            } else {
                                for h in &self.duel_history {
                                    let bg = if h.won {
                                        Color32::from_rgb(230, 248, 234)
                                    } else {
                                        Color32::from_rgb(252, 232, 232)
                                    };
                                    egui::Frame::none()
                                        .fill(bg)
                                        .rounding(Rounding::same(12.0))
                                        .inner_margin(egui::Margin::symmetric(12.0, 8.0))
                                        .show(ui, |ui| {
                                            ui.set_width((row_w - 24.0).max(160.0));
                                            let elo_txt = if h.is_bot {
                                                "Pratik".to_string()
                                            } else if h.elo_delta >= 0 {
                                                format!("+{} ELO", h.elo_delta)
                                            } else {
                                                format!("{} ELO", h.elo_delta)
                                            };
                                            ui.horizontal(|ui| {
                                                let avail = ui.available_width();
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(egui::Align::Center),
                                                    |ui| {
                                                        ui.label(
                                                            egui::RichText::new(format!(
                                                                "{}-{} HP • {}",
                                                                h.my_hp, h.opp_hp, elo_txt
                                                            ))
                                                            .size(12.0)
                                                            .strong()
                                                            .color(Color32::from_rgb(56, 62, 74)),
                                                        );
                                                        let left_w = (avail - 150.0).max(80.0);
                                                        ui.allocate_ui_with_layout(
                                                            Vec2::new(left_w, 20.0),
                                                            egui::Layout::left_to_right(egui::Align::Center),
                                                            |ui| {
                                                                ui.set_max_width(left_w);
                                                                let badge_col = if h.won {
                                                                    Color32::from_rgb(28, 148, 52)
                                                                } else {
                                                                    Color32::from_rgb(208, 42, 42)
                                                                };
                                                                ui.label(
                                                                    egui::RichText::new(if h.won {
                                                                        "GALİBİYET"
                                                                    } else {
                                                                        "MAĞLUBİYET"
                                                                    })
                                                                    .size(12.0)
                                                                    .strong()
                                                                    .color(badge_col),
                                                                );
                                                                ui.add(
                                                                    egui::Label::new(
                                                                        egui::RichText::new(format!(
                                                                            "vs {}",
                                                                            h.opponent_name
                                                                        ))
                                                                        .strong(),
                                                                    )
                                                                    .truncate(),
                                                                );
                                                            },
                                                        );
                                                    },
                                                );
                                            });
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(format!(
                                                        "{} • {}",
                                                        h.lobby_name,
                                                        format_timestamp_tr(h.finished_at)
                                                    ))
                                                    .size(11.0)
                                                    .color(Color32::from_rgb(100, 104, 114)),
                                                )
                                                .truncate(),
                                            );
                                        });
                                    ui.add_space(4.0);
                                }
                            }
                        });
                });
            });

        if want_bot {
            self.start_bot_duel();
        } else if want_refresh {
            self.trigger_duel_list();
        } else if want_create {
            self.create_online_duel_lobby();
        } else if let Some(id) = cancel_own_id {
            self.cancel_lobby_by_id(id);
        } else if let Some(target) = join_target {
            self.join_online_duel_lobby(target);
        }
    }

    fn draw_duel_waiting(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        // 60 FPS spinner yerine dusuk CPU'lu 600ms noktali bekleme gostergesi
        ctx.request_repaint_after(Duration::from_millis(600));
        let dots = match (unix_secs() % 3) {
            0 => ".",
            1 => "..",
            _ => "...",
        };
        let lobby_name = self
            .duel_active
            .as_ref()
            .map(|l| l.lobby_name.clone())
            .unwrap_or_else(|| "Düello Lobisi".to_string());
        let elo_reward = self
            .duel_active
            .as_ref()
            .map(|l| l.elo_reward)
            .unwrap_or(50);

        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.2).max(24.0));
            egui::Frame::none()
                .fill(Color32::from_rgba_unmultiplied(255, 255, 255, 248))
                .rounding(Rounding::same(26.0))
                .inner_margin(egui::Margin::symmetric(40.0, 32.0))
                .show(ui, |ui| {
                    ui.set_max_width(520.0);
                    ui.heading(
                        egui::RichText::new(format!("{} — BEKLENİYOR", lobby_name))
                            .size(24.0)
                            .strong(),
                    );
                    ui.add_space(10.0);
                    ui.label(
                        egui::RichText::new(format!(
                            "Başlangıç: 1000 HP  •  Ödül: {} ELO",
                            elo_reward
                        ))
                        .size(16.0)
                        .color(Color32::from_rgb(70, 74, 86)),
                    );
                    ui.add_space(14.0);
                    ui.label(
                        egui::RichText::new(format!("Rakip bekleniyor{}", dots))
                            .size(20.0)
                            .strong()
                            .color(Color32::from_rgb(19, 108, 210)),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new(
                            "Başka bir tahta/oyuncu KATIL dediğinde maç otomatik başlayacak.",
                        )
                        .size(14.0)
                        .color(Color32::from_rgb(90, 94, 108)),
                    );
                    ui.add_space(20.0);
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new("LOBİYİ İPTAL ET")
                                    .color(Color32::WHITE)
                                    .strong(),
                            )
                            .fill(Color32::from_rgb(212, 42, 42))
                            .rounding(Rounding::same(18.0))
                            .min_size(Vec2::new(200.0, 48.0)),
                        )
                        .clicked()
                    {
                        self.leave_active_duel();
                    }
                });
        });
    }

    fn draw_duel_playing(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, is_bot: bool) {
        let Some(lobby) = self.duel_active.clone() else {
            return;
        };
        let am_host = lobby.host_id == self.save.player_id;
        let (my_name, my_hp, my_streak, opp_name, opp_hp, opp_streak) = if am_host {
            (
                lobby.host_name.clone(),
                lobby.host_hp,
                lobby.host_streak,
                lobby.guest_name.clone(),
                lobby.guest_hp,
                lobby.guest_streak,
            )
        } else {
            (
                lobby.guest_name.clone(),
                lobby.guest_hp,
                lobby.guest_streak,
                lobby.host_name.clone(),
                lobby.host_hp,
                lobby.host_streak,
            )
        };
        let max_hp = lobby.max_hp.max(1);
        let mut want_leave = false;

        ui.add_space(8.0);
        egui::Frame::none()
            .fill(Color32::from_rgba_unmultiplied(24, 26, 34, 234))
            .rounding(Rounding::same(22.0))
            .inner_margin(egui::Margin::symmetric(18.0, 10.0))
            .show(ui, |ui| {
                let total_w = ui.available_width().max(320.0);
                let header_h = 74.0;
                let (hdr_rect, _) =
                    ui.allocate_exact_size(Vec2::new(total_w, header_h), egui::Sense::hover());
                let painter = ui.painter_at(hdr_rect);
                let mid_w = 122.0;
                let side_w = ((total_w - mid_w - 24.0) * 0.5).max(80.0);
                let left_rect = Rect::from_min_size(hdr_rect.min, Vec2::new(side_w, header_h));
                let mid_rect = Rect::from_center_size(
                    Pos2::new(hdr_rect.center().x, hdr_rect.center().y),
                    Vec2::new(mid_w, header_h),
                );
                let right_rect = Rect::from_min_size(
                    Pos2::new(hdr_rect.right() - side_w, hdr_rect.top()),
                    Vec2::new(side_w, header_h),
                );

                // SOL: SEN (isim solda, HP sagda, bar soldan saga)
                let my_hp_txt = if my_streak >= 2 {
                    format!("x{}  {} HP", my_streak, my_hp)
                } else {
                    format!("{} HP", my_hp)
                };
                let my_hp_galley = painter.layout_no_wrap(
                    my_hp_txt,
                    FontId::proportional(15.0),
                    Color32::from_rgb(90, 235, 120),
                );
                let my_hp_w = my_hp_galley.size().x;
                let my_name_rect = Rect::from_min_max(
                    Pos2::new(left_rect.left(), left_rect.top() + 4.0),
                    Pos2::new(
                        (left_rect.right() - my_hp_w - 10.0).max(left_rect.left() + 40.0),
                        left_rect.top() + 28.0,
                    ),
                );
                let my_name_g = painter.layout_no_wrap(
                    my_name,
                    FontId::proportional(15.0),
                    Color32::WHITE,
                );
                painter.with_clip_rect(my_name_rect).galley(
                    Pos2::new(
                        my_name_rect.left(),
                        my_name_rect.center().y - my_name_g.size().y * 0.5,
                    ),
                    my_name_g,
                    Color32::WHITE,
                );
                painter.galley(
                    Pos2::new(
                        left_rect.right() - my_hp_w,
                        my_name_rect.center().y - my_hp_galley.size().y * 0.5,
                    ),
                    my_hp_galley,
                    Color32::from_rgb(90, 235, 120),
                );
                let my_bar = Rect::from_min_size(
                    Pos2::new(left_rect.left(), left_rect.top() + 36.0),
                    Vec2::new(side_w, 18.0),
                );
                draw_hp_bar_rect(
                    &painter,
                    my_bar,
                    my_hp,
                    max_hp,
                    Color32::from_rgb(42, 196, 86),
                    false,
                );

                // ORTA: VS, odul ve Ayril butonu
                painter.text(
                    Pos2::new(mid_rect.center().x, mid_rect.top() + 13.0),
                    Align2::CENTER_CENTER,
                    "VS",
                    FontId::proportional(20.0),
                    Color32::from_rgb(250, 196, 28),
                );
                let tag = if is_bot {
                    "Pratik".to_string()
                } else {
                    format!("{} ELO", lobby.elo_reward)
                };
                painter.text(
                    Pos2::new(mid_rect.center().x, mid_rect.top() + 32.0),
                    Align2::CENTER_CENTER,
                    tag,
                    FontId::proportional(11.0),
                    Color32::from_rgb(200, 204, 214),
                );
                let leave_rect = Rect::from_center_size(
                    Pos2::new(mid_rect.center().x, mid_rect.bottom() - 15.0),
                    Vec2::new(84.0, 28.0),
                );
                let leave_resp = ui.interact(
                    leave_rect,
                    egui::Id::new("duel_leave_btn"),
                    egui::Sense::click(),
                );
                let leave_col = if leave_resp.hovered() {
                    Color32::from_rgb(204, 48, 48)
                } else {
                    Color32::from_rgb(175, 42, 42)
                };
                painter.rect_filled(leave_rect, Rounding::same(10.0), leave_col);
                painter.text(
                    leave_rect.center(),
                    Align2::CENTER_CENTER,
                    "Ayrıl",
                    FontId::proportional(12.0),
                    Color32::WHITE,
                );
                if leave_resp.clicked() {
                    want_leave = true;
                }

                // SAG: RAKIP (HP solda, isim sagda, bar sagdan sola erir)
                let opp_hp_txt = if opp_streak >= 2 {
                    format!("{} HP  x{}", opp_hp, opp_streak)
                } else {
                    format!("{} HP", opp_hp)
                };
                let opp_hp_galley = painter.layout_no_wrap(
                    opp_hp_txt,
                    FontId::proportional(15.0),
                    Color32::from_rgb(255, 110, 100),
                );
                let opp_hp_w = opp_hp_galley.size().x;
                let opp_name_rect = Rect::from_min_max(
                    Pos2::new(
                        (right_rect.left() + opp_hp_w + 10.0)
                            .min(right_rect.right() - 40.0),
                        right_rect.top() + 4.0,
                    ),
                    Pos2::new(right_rect.right(), right_rect.top() + 28.0),
                );
                painter.galley(
                    Pos2::new(
                        right_rect.left(),
                        opp_name_rect.center().y - opp_hp_galley.size().y * 0.5,
                    ),
                    opp_hp_galley,
                    Color32::from_rgb(255, 110, 100),
                );
                let opp_name_g = painter.layout_no_wrap(
                    opp_name,
                    FontId::proportional(15.0),
                    Color32::WHITE,
                );
                let opp_name_x = if opp_name_g.size().x <= opp_name_rect.width() {
                    opp_name_rect.right() - opp_name_g.size().x
                } else {
                    opp_name_rect.left()
                };
                painter.with_clip_rect(opp_name_rect).galley(
                    Pos2::new(
                        opp_name_x,
                        opp_name_rect.center().y - opp_name_g.size().y * 0.5,
                    ),
                    opp_name_g,
                    Color32::WHITE,
                );
                let opp_bar = Rect::from_min_size(
                    Pos2::new(right_rect.left(), right_rect.top() + 36.0),
                    Vec2::new(side_w, 18.0),
                );
                draw_hp_bar_rect(
                    &painter,
                    opp_bar,
                    opp_hp,
                    max_hp,
                    Color32::from_rgb(232, 62, 56),
                    true,
                );

                if !lobby.last_action.is_empty() {
                    ui.add_space(2.0);
                    ui.vertical_centered(|ui| {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&lobby.last_action)
                                    .size(13.0)
                                    .color(Color32::from_rgb(232, 236, 245)),
                            )
                            .truncate(),
                        );
                    });
                }
            });

        if want_leave {
            self.leave_active_duel();
            return;
        }

        let Some(q) = self.duel_q.clone() else {
            return;
        };

        if let Some(limit) = q.time_limit {
            if q.answered.is_none() && !q.timed_out {
                let elapsed = q.asked_at.elapsed().as_secs_f32();
                let remain = (limit - elapsed).max(0.0);
                draw_timer_bar(ui, (remain / limit).clamp(0.0, 1.0));
                if remain <= 0.0 {
                    self.answer_duel_question(None, true);
                } else {
                    ctx.request_repaint_after(Duration::from_millis(120));
                }
            }
        }

        if q.answered.is_none() && !q.timed_out {
            if ctx.input(|i| i.key_pressed(egui::Key::Num1)) {
                self.answer_duel_question(Some(0), false);
            } else if ctx.input(|i| i.key_pressed(egui::Key::Num2)) {
                self.answer_duel_question(Some(1), false);
            } else if ctx.input(|i| i.key_pressed(egui::Key::Num3)) {
                self.answer_duel_question(Some(2), false);
            } else if ctx.input(|i| i.key_pressed(egui::Key::Num4)) {
                self.answer_duel_question(Some(3), false);
            } else if ctx.input(|i| i.key_pressed(egui::Key::H)) {
                self.toggle_duel_hint();
            }
        } else if ctx.input(|i| i.key_pressed(egui::Key::Space) || i.key_pressed(egui::Key::Enter))
        {
            self.generate_next_duel_question();
        }

        ui.add_space(10.0);
        if draw_question_pill(ui, &q, self.duel_show_hint, "duel_hint_qmark") {
            self.toggle_duel_hint();
        }

        if q.answered.is_some() || q.timed_out {
            ui.add_space(4.0);
            let txt = if q.elo_delta > 0 {
                format!(
                    "HARİKA! Rakibe -{} HP vurdun • {} = {}",
                    q.elo_delta,
                    q.word.en.to_ascii_uppercase(),
                    q.word.tr
                )
            } else {
                format!(
                    "{} HP ceza • {} = {}",
                    q.elo_delta,
                    q.word.en.to_ascii_uppercase(),
                    q.word.tr
                )
            };
            let bg_col = if q.elo_delta > 0 {
                Color32::from_rgba_unmultiplied(30, 148, 56, 235)
            } else {
                Color32::from_rgba_unmultiplied(210, 42, 46, 235)
            };
            ui.vertical_centered(|ui| {
                egui::Frame::none()
                    .fill(bg_col)
                    .rounding(Rounding::same(16.0))
                    .inner_margin(egui::Margin::symmetric(16.0, 6.0))
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(txt)
                                .size(15.0)
                                .strong()
                                .color(Color32::WHITE),
                        );
                    });
            });
        }

        let bottom_panel_h = (ui.available_height() - 12.0).clamp(145.0, 290.0);
        let spacer = (ui.available_height() - bottom_panel_h - 8.0).max(6.0);
        ui.add_space(spacer);

        if let Some(clicked_idx) = draw_answer_grid(ui, &q, bottom_panel_h, "duel_ans_btn_") {
            if q.answered.is_none() && !q.timed_out {
                self.answer_duel_question(Some(clicked_idx), false);
            } else {
                self.generate_next_duel_question();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_duel_finished(
        &mut self,
        ui: &mut egui::Ui,
        lobby_name: &str,
        opponent_name: &str,
        won: bool,
        my_hp: i32,
        opp_hp: i32,
        elo_delta: i32,
        is_bot: bool,
    ) {
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.18).max(24.0));
            egui::Frame::none()
                .fill(Color32::from_rgba_unmultiplied(255, 255, 255, 248))
                .rounding(Rounding::same(26.0))
                .inner_margin(egui::Margin::symmetric(44.0, 32.0))
                .show(ui, |ui| {
                    ui.set_max_width(500.0);
                    let (title, col) = if won {
                        ("ZAFER!", Color32::from_rgb(28, 152, 58))
                    } else {
                        ("YENİLGİ", Color32::from_rgb(212, 42, 42))
                    };
                    ui.label(egui::RichText::new(title).size(42.0).strong().color(col));
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new(format!("{}  •  vs {}", lobby_name, opponent_name))
                            .size(18.0)
                            .strong(),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(format!("Kalan HP: SEN {}  —  RAKİP {}", my_hp, opp_hp))
                            .size(16.0),
                    );
                    ui.add_space(10.0);
                    let elo_msg = if is_bot {
                        "Pratik düellosu (ELO değişmedi)".to_string()
                    } else if elo_delta >= 0 {
                        format!("+{} ELO kazandın!", elo_delta)
                    } else {
                        format!("{} ELO kaybettin", elo_delta)
                    };
                    ui.label(
                        egui::RichText::new(elo_msg)
                            .size(22.0)
                            .strong()
                            .color(if elo_delta >= 0 {
                                Color32::from_rgb(212, 152, 8)
                            } else {
                                Color32::from_rgb(212, 42, 42)
                            }),
                    );
                    ui.add_space(22.0);
                    let btn_w = 172.0;
                    let gap = 14.0;
                    let total_btn_w = btn_w * 2.0 + gap;
                    ui.horizontal(|ui| {
                        ui.add_space(((ui.available_width() - total_btn_w) * 0.5).max(0.0));
                        if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new("LOBİYE DÖN")
                                        .color(Color32::WHITE)
                                        .strong(),
                                )
                                .fill(Color32::from_rgb(19, 108, 210))
                                .rounding(Rounding::same(18.0))
                                .min_size(Vec2::new(btn_w, 48.0)),
                            )
                            .clicked()
                        {
                            self.duel_phase = DuelPhase::Lobby;
                            self.trigger_duel_list();
                        }
                        ui.add_space(gap);
                        if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new("BOT İLE TEKRAR")
                                        .color(Color32::WHITE)
                                        .strong(),
                                )
                                .fill(Color32::from_rgb(232, 122, 24))
                                .rounding(Rounding::same(18.0))
                                .min_size(Vec2::new(btn_w, 48.0)),
                            )
                            .clicked()
                        {
                            self.start_bot_duel();
                        }
                    });
                });
        });
    }

    // ---------------- CIZIM: AYARLAR + OZEL KELIME + GUNCELLEME ----------------

    fn draw_settings(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.add_space(10.0);
        let avail = ui.available_size();
        let card_h = (avail.y - 8.0).max(300.0);
        let card_w = avail.x.max(320.0);
        egui::Frame::none()
            .fill(Color32::WHITE)
            .rounding(Rounding::same(26.0))
            .inner_margin(egui::Margin::symmetric(24.0, 16.0))
            .show(ui, |ui| {
                ui.set_width((card_w - 48.0).max(272.0));
                ui.set_max_height((card_h - 32.0).max(260.0));
                ui.vertical_centered(|ui| {
                    ui.label(
                        egui::RichText::new("AYARLAR")
                            .size(26.0)
                            .strong()
                            .color(Color32::from_rgb(16, 18, 22)),
                    );
                });
                ui.add_space(8.0);

                let scroll_h = (card_h - 90.0).max(200.0);
                egui::ScrollArea::vertical()
                    .id_salt("settings_scroll")
                    .max_height(scroll_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let inner_w = (ui.available_width() - 16.0).max(260.0);
                        let two_col = inner_w >= 860.0;
                        let col_gap = 20.0;
                        let col_w = if two_col {
                            ((inner_w - col_gap) * 0.5).floor()
                        } else {
                            inner_w
                        };

                        if two_col {
                            ui.horizontal_top(|ui| {
                                ui.allocate_ui(Vec2::new(col_w, 0.0), |ui| {
                                    ui.vertical(|ui| self.draw_settings_left(ui, ctx, col_w));
                                });
                                ui.add_space(col_gap);
                                ui.allocate_ui(Vec2::new(col_w, 0.0), |ui| {
                                    ui.vertical(|ui| self.draw_settings_right(ui, col_w));
                                });
                            });
                        } else {
                            ui.vertical(|ui| {
                                self.draw_settings_left(ui, ctx, col_w);
                                ui.add_space(16.0);
                                self.draw_settings_right(ui, col_w);
                            });
                        }
                        ui.add_space(12.0);
                    });
            });
    }

    fn draw_settings_left(&mut self, left: &mut egui::Ui, ctx: &egui::Context, col_w: f32) {
                            left.set_width(col_w);
                            left.set_max_width(col_w);
                            left.add_space(4.0);

                        if draw_toggle_row(
                            left,
                            "BİLDİRİMLER",
                            &mut self.save.settings.notifications,
                        ) {
                            self.save_now();
                        }
                        left.add_space(12.0);

                        if draw_toggle_row(
                            left,
                            "TENEFFÜSTE OTOMATİK AÇ",
                            &mut self.save.settings.auto_open_breaks,
                        ) {
                            self.break_status = sys_integration::apply_break_timer(
                                self.save.settings.auto_open_breaks,
                                &self.save.settings.break_times,
                            );
                            self.save_now();
                        }
                        left.add_space(12.0);

                        if draw_toggle_row(
                            left,
                            "3 DK HAREKETSİZLİKTE TAHTAYI KAPAT",
                            &mut self.save.settings.auto_close_idle,
                        ) {
                            self.last_activity = Instant::now();
                            self.idle_shutdown_err = None;
                            self.save_now();
                        }
                        left.add_space(12.0);

                        if draw_toggle_row(
                            left,
                            "TAM EKRAN (TAHTA MODU)",
                            &mut self.save.settings.fullscreen,
                        ) {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(
                                self.save.settings.fullscreen,
                            ));
                            self.save_now();
                        }
                        left.add_space(12.0);

                        if draw_toggle_row(
                            left,
                            "ALT TARAF MODU (KISA BOYLU / ERİŞİLEBİLİR YERLEŞİM)",
                            &mut self.save.settings.bottom_layout_mode,
                        ) {
                            self.save_now();
                        }
                        left.add_space(12.0);

                        if draw_toggle_row(
                            left,
                            "SORU SONRASI DETAY KARTI (EŞ/ZIT ANLAM & İPUCU)",
                            &mut self.save.settings.show_post_question_detail,
                        ) {
                            self.save_now();
                        }

                        left.add_space(14.0);
                        egui::Frame::none()
                            .fill(Color32::from_rgb(232, 234, 238))
                            .rounding(Rounding::same(16.0))
                            .inner_margin(egui::Margin::symmetric(14.0, 12.0))
                            .show(left, |ui| {
                                ui.label(
                                    egui::RichText::new("TENEFFÜS ZİL SAATLERİ (SS:DD)")
                                        .size(13.0)
                                        .strong()
                                        .color(Color32::from_rgb(35, 38, 45)),
                                );
                                ui.add_space(6.0);
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.save.settings.break_times)
                                        .desired_width(ui.available_width())
                                        .font(FontId::proportional(14.0)),
                                );
                                ui.add_space(6.0);
                                if ui
                                    .add(
                                        egui::Button::new(
                                            egui::RichText::new("Zil Saatlerini Uygula")
                                                .color(Color32::WHITE)
                                                .strong(),
                                        )
                                        .fill(Color32::from_rgb(28, 152, 58))
                                        .rounding(Rounding::same(10.0)),
                                    )
                                    .clicked()
                                {
                                    self.break_status = sys_integration::apply_break_timer(
                                        self.save.settings.auto_open_breaks,
                                        &self.save.settings.break_times,
                                    );
                                    self.save_now();
                                }
                                if !self.break_status.is_empty() {
                                    ui.add_space(4.0);
                                    ui.label(
                                        egui::RichText::new(&self.break_status)
                                            .size(12.0)
                                            .color(Color32::from_rgb(45, 78, 52)),
                                    );
                                }
                            });

                        // GUNCELLEME KONTROLU KARTI
                        left.add_space(12.0);
                        egui::Frame::none()
                            .fill(Color32::from_rgb(232, 238, 248))
                            .rounding(Rounding::same(16.0))
                            .inner_margin(egui::Margin::symmetric(14.0, 12.0))
                            .show(left, |ui| {
                                ui.label(
                                    egui::RichText::new(format!(
                                        "GÜNCELLEME KONTROLÜ (v{})",
                                        APP_VERSION
                                    ))
                                    .size(13.0)
                                    .strong()
                                    .color(Color32::from_rgb(24, 48, 86)),
                                );
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.label("Repo:");
                                    if ui
                                        .add(
                                            egui::TextEdit::singleline(&mut self.local_cfg.github_repo)
                                                .hint_text("kullanici/repo-adi")
                                                .desired_width((ui.available_width() - 10.0).max(120.0))
                                                .font(FontId::proportional(13.0)),
                                        )
                                        .lost_focus()
                                    {
                                        save_local_config(&self.local_cfg);
                                    }
                                });
                                ui.add_space(6.0);
                                ui.horizontal_wrapped(|ui| {
                                    let checking = self.update_rx.is_some();
                                    if ui
                                        .add_enabled(
                                            !checking,
                                            egui::Button::new(
                                                egui::RichText::new(if checking {
                                                    "Kontrol ediliyor..."
                                                } else {
                                                    "Güncelleme Kontrol Et"
                                                })
                                                .color(Color32::WHITE)
                                                .strong(),
                                            )
                                            .fill(Color32::from_rgb(19, 108, 210))
                                            .rounding(Rounding::same(10.0))
                                            .min_size(Vec2::new(152.0, 34.0)),
                                        )
                                        .clicked()
                                    {
                                        self.trigger_update_check();
                                    }
                                    if let Some(url) = self.update_release_url.clone() {
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    egui::RichText::new("Releases'te Aç")
                                                        .color(Color32::WHITE)
                                                        .strong(),
                                                )
                                                .fill(Color32::from_rgb(28, 152, 58))
                                                .rounding(Rounding::same(10.0))
                                                .min_size(Vec2::new(118.0, 34.0)),
                                            )
                                            .clicked()
                                        {
                                            if let Err(e) = open_url(&url) {
                                                self.update_status = e;
                                            }
                                        }
                                    }
                                    if let Some(deb_url) = self.update_deb_url.clone() {
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    egui::RichText::new(".deb İndir")
                                                        .color(Color32::WHITE)
                                                        .strong(),
                                                )
                                                .fill(Color32::from_rgb(232, 122, 24))
                                                .rounding(Rounding::same(10.0))
                                                .min_size(Vec2::new(96.0, 34.0)),
                                            )
                                            .clicked()
                                        {
                                            if let Err(e) = open_url(&deb_url) {
                                                self.update_status = e;
                                            }
                                        }
                                    }
                                });
                                ui.add_space(4.0);
                                ui.label(
                                    egui::RichText::new(&self.update_status)
                                        .size(12.0)
                                        .color(Color32::from_rgb(45, 58, 82)),
                                );
                            });

                        // TUBITAK 2204-A ENERJI TASARRUFU KARTI (08:15 - 15:50)
                        left.add_space(12.0);
                        let today_mins = self.save.energy_saved_secs_today / 60;
                        let total_mins = self.save.energy_saved_secs_total / 60;
                        let today_kwh = energy_log::secs_to_kwh(self.save.energy_saved_secs_today);
                        let total_kwh = energy_log::secs_to_kwh(self.save.energy_saved_secs_total);
                        egui::Frame::none()
                            .fill(Color32::from_rgb(228, 245, 232))
                            .rounding(Rounding::same(16.0))
                            .inner_margin(egui::Margin::symmetric(14.0, 11.0))
                            .show(left, |ui| {
                                ui.set_width((col_w - 28.0).max(200.0));
                                ui.label(
                                    egui::RichText::new("⚡ ENERJİ TASARRUFU (08:15 – 15:50)")
                                        .size(13.0)
                                        .strong()
                                        .color(Color32::from_rgb(20, 92, 42)),
                                );
                                ui.add_space(4.0);
                                ui.label(
                                    egui::RichText::new(format!(
                                        "Bugün kapalı: {} dk (~{:.3} kWh)",
                                        today_mins, today_kwh
                                    ))
                                    .size(13.0)
                                    .strong()
                                    .color(Color32::from_rgb(24, 62, 34)),
                                );
                                ui.label(
                                    egui::RichText::new(format!(
                                        "Toplam kapalı: {} sa {} dk (~{:.3} kWh) • Otomatik kapatma: {} kez",
                                        total_mins / 60,
                                        total_mins % 60,
                                        total_kwh,
                                        self.save.energy_auto_shutdown_count
                                    ))
                                    .size(12.0)
                                    .color(Color32::from_rgb(42, 78, 52)),
                                );
                                ui.label(
                                    egui::RichText::new(
                                        "Varsayım: Pardus ETAP tahta ortalama ~180 W (0.18 kW).",
                                    )
                                    .size(10.5)
                                    .color(Color32::from_rgb(76, 108, 84)),
                                );
                            });

                        // OZEL KELIME YONETIMI
                        left.add_space(12.0);
                        left.horizontal_wrapped(|ui| {
                            if ui
                                .button(format!(
                                    "Özel Kelimeler ({})",
                                    self.custom_words.len()
                                ))
                                .clicked()
                            {
                                self.show_custom_words = !self.show_custom_words;
                            }
                            if ui.button("Zayıf Kelimeler (SM-2)").clicked() {
                                self.show_weak_words = !self.show_weak_words;
                            }
                            if !self.confirm_reset {
                                if ui.button("İlerlemeyi Sıfırla").clicked() {
                                    self.confirm_reset = true;
                                }
                            } else if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("EMİN MİSİN? SIFIRLA")
                                            .color(Color32::WHITE)
                                            .strong(),
                                    )
                                    .fill(Color32::from_rgb(212, 42, 42)),
                                )
                                .clicked()
                            {
                                let keep_id = self.save.player_id.clone();
                                let keep_name = self.save.name.clone();
                                let keep_school = self.save.school.clone();
                                let keep_settings = self.save.settings.clone();
                                self.save = SaveData::default();
                                self.save.player_id = keep_id;
                                self.save.name = keep_name;
                                self.save.onboarded = !keep_school.trim().is_empty();
                                self.save.school = keep_school;
                                self.save.settings = keep_settings;
                                self.confirm_reset = false;
                                self.save_now();
                                self.generate_next_question();
                            }
                        });

                        if self.show_custom_words {
                            left.add_space(8.0);
                            self.draw_custom_words_panel(left);
                        }

                        if self.show_weak_words {
                            left.add_space(8.0);
                            let mut weak: Vec<(&String, u32, f32)> = self
                                .save
                                .word_stats
                                .iter()
                                .filter(|(_, s)| s.wrong > 0)
                                .map(|(k, s)| (k, s.wrong, s.weight))
                                .collect();
                            weak.sort_by(|a, b| {
                                b.1.cmp(&a.1)
                                    .then(b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal))
                            });
                            egui::Frame::none()
                                .fill(Color32::from_rgb(245, 246, 248))
                                .rounding(Rounding::same(12.0))
                                .inner_margin(egui::Margin::same(10.0))
                                .show(left, |ui| {
                                    if weak.is_empty() {
                                        ui.label("Henüz yanlış yapılan kelime yok.");
                                    } else {
                                        for (w, wrong, _) in weak.iter().take(6) {
                                            ui.label(format!(
                                                "• {} ({} yanlış)",
                                                w.to_ascii_uppercase(),
                                                wrong
                                            ));
                                        }
                                    }
                                });
                        }

    }

    // ================= SAG SUTUN =================
    fn draw_settings_right(&mut self, right: &mut egui::Ui, col_w: f32) {
                        right.set_width(col_w);
                        right.set_max_width(col_w);
                        right.add_space(4.0);

                        let mut clicked_badge: Option<(BadgeId, bool)> = None;
                        let mut profile_dirty = false;
                        egui::Frame::none()
                            .fill(Color32::from_rgb(198, 198, 200))
                            .rounding(Rounding::same(18.0))
                            .inner_margin(egui::Margin::symmetric(16.0, 12.0))
                            .show(right, |ui| {
                                ui.label(
                                    egui::RichText::new("ANONİM HESAP (KVKK UYUMLU):")
                                        .size(16.0)
                                        .strong()
                                        .color(Color32::from_rgb(20, 22, 26)),
                                );
                                ui.add_space(6.0);

                                ui.horizontal(|ui| {
                                    ui.add_sized(
                                        [92.0, 28.0],
                                        egui::Label::new(
                                            egui::RichText::new("TAKMA AD").strong().size(14.0),
                                        ),
                                    );
                                    if ui
                                        .add(
                                            egui::TextEdit::singleline(&mut self.save.name)
                                                .desired_width(
                                                    (ui.available_width() - 118.0).max(90.0),
                                                )
                                                .font(FontId::proportional(16.0)),
                                        )
                                        .lost_focus()
                                    {
                                        if self.save.name.trim().is_empty() {
                                            self.save.name = generate_anon_name();
                                        } else {
                                            self.save.name = tr_upper(self.save.name.trim());
                                        }
                                        profile_dirty = true;
                                    }
                                    if ui
                                        .add(
                                            egui::Button::new("Anonim Üret")
                                                .min_size(Vec2::new(104.0, 32.0)),
                                        )
                                        .clicked()
                                    {
                                        self.save.name = generate_anon_name();
                                        profile_dirty = true;
                                    }
                                });
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.add_sized(
                                        [92.0, 28.0],
                                        egui::Label::new(
                                            egui::RichText::new("OKUL").strong().size(14.0),
                                        ),
                                    );
                                    if ui
                                        .add(
                                            egui::TextEdit::singleline(&mut self.save.school)
                                                .desired_width(
                                                    (ui.available_width() - 6.0).max(110.0),
                                                )
                                                .font(FontId::proportional(16.0)),
                                        )
                                        .lost_focus()
                                    {
                                        self.save.school = self.save.school.trim().to_string();
                                        profile_dirty = true;
                                    }
                                });

                                ui.add_space(8.0);
                                let selected_now = self.save.selected_badge;
                                let unlocked_snapshot = self.save.unlocked_badges.clone();
                                // Cizimdeki gibi genis yatay rozet paneli (7x3) + en sagda kare SECILEN kutusu
                                let sel_box_w = 104.0;
                                let avail_badge_w = ui.available_width();
                                let side_by_side = avail_badge_w >= 430.0;
                                let grid_outer_w = if side_by_side {
                                    (avail_badge_w - sel_box_w - 10.0).max(300.0)
                                } else {
                                    avail_badge_w.max(260.0)
                                };
                                let per_row = if grid_outer_w >= 440.0 {
                                    7usize
                                } else if grid_outer_w >= 370.0 {
                                    6usize
                                } else {
                                    5usize
                                };
                                let gap = 5.0;
                                let cell_w = (((grid_outer_w - 12.0) - gap * (per_row as f32 - 1.0))
                                    / per_row as f32)
                                    .clamp(48.0, 68.0);
                                let cell_h = (cell_w * 1.04).clamp(54.0, 68.0);

                                let draw_grid = |ui: &mut egui::Ui,
                                                 app: &WordGameApp,
                                                 clicked: &mut Option<(BadgeId, bool)>| {
                                    egui::Frame::none()
                                        .fill(Color32::WHITE)
                                        .rounding(Rounding::same(14.0))
                                        .inner_margin(egui::Margin::same(6.0))
                                        .show(ui, |ui| {
                                            ui.set_width((grid_outer_w - 12.0).max(240.0));
                                            ui.vertical(|ui| {
                                                ui.spacing_mut().item_spacing = Vec2::new(gap, gap);
                                                for chunk in BadgeId::ALL.chunks(per_row) {
                                                    ui.horizontal(|ui| {
                                                        for &badge in chunk {
                                                            let unlocked =
                                                                unlocked_snapshot.contains(&badge);
                                                            let selected = selected_now == badge;
                                                            let (brect, resp) = ui
                                                                .allocate_exact_size(
                                                                    Vec2::new(cell_w, cell_h),
                                                                    egui::Sense::click(),
                                                                );
                                                            if selected {
                                                                ui.painter().rect_filled(
                                                                    brect.shrink(1.0),
                                                                    Rounding::same(9.0),
                                                                    Color32::from_rgb(
                                                                        226, 240, 255,
                                                                    ),
                                                                );
                                                                ui.painter().rect_stroke(
                                                                    brect.shrink(1.0),
                                                                    Rounding::same(9.0),
                                                                    Stroke::new(
                                                                        2.4,
                                                                        Color32::from_rgb(
                                                                            22, 112, 224,
                                                                        ),
                                                                    ),
                                                                );
                                                            } else if resp.hovered() && unlocked {
                                                                ui.painter().rect_filled(
                                                                    brect.shrink(1.0),
                                                                    Rounding::same(9.0),
                                                                    Color32::from_rgb(
                                                                        240, 244, 250,
                                                                    ),
                                                                );
                                                            }
                                                            let icon_sz = (cell_w * 0.56).clamp(26.0, 38.0);
                                                            let icon_rect = Rect::from_center_size(
                                                                Pos2::new(
                                                                    brect.center().x,
                                                                    brect.top() + icon_sz * 0.5 + 5.0,
                                                                ),
                                                                Vec2::splat(icon_sz),
                                                            );
                                                            app.draw_badge_icon(
                                                                ui.painter(),
                                                                icon_rect,
                                                                badge,
                                                                unlocked,
                                                            );
                                                            if selected {
                                                                let dot = Pos2::new(
                                                                    brect.right() - 10.0,
                                                                    brect.top() + 10.0,
                                                                );
                                                                ui.painter().circle_filled(
                                                                    dot,
                                                                    7.0,
                                                                    Color32::from_rgb(
                                                                        22, 152, 58,
                                                                    ),
                                                                );
                                                                let ck = Stroke::new(
                                                                    1.8,
                                                                    Color32::WHITE,
                                                                );
                                                                ui.painter().line_segment(
                                                                    [
                                                                        Pos2::new(
                                                                            dot.x - 3.2,
                                                                            dot.y + 0.2,
                                                                        ),
                                                                        Pos2::new(
                                                                            dot.x - 0.8,
                                                                            dot.y + 2.8,
                                                                        ),
                                                                    ],
                                                                    ck,
                                                                );
                                                                ui.painter().line_segment(
                                                                    [
                                                                        Pos2::new(
                                                                            dot.x - 0.8,
                                                                            dot.y + 2.8,
                                                                        ),
                                                                        Pos2::new(
                                                                            dot.x + 3.4,
                                                                            dot.y - 2.6,
                                                                        ),
                                                                    ],
                                                                    ck,
                                                                );
                                                            }
                                                            let title_col = if unlocked {
                                                                Color32::from_rgb(20, 22, 26)
                                                            } else {
                                                                Color32::from_rgb(150, 152, 160)
                                                            };
                                                            let title_clip = Rect::from_min_max(
                                                                Pos2::new(brect.left() + 2.0, brect.bottom() - 22.0),
                                                                Pos2::new(brect.right() - 2.0, brect.bottom() - 2.0),
                                                            );
                                                            let tg = ui.painter().layout(
                                                                badge.title().to_string(),
                                                                FontId::proportional(8.0),
                                                                title_col,
                                                                title_clip.width(),
                                                            );
                                                            ui.painter().with_clip_rect(title_clip).galley(
                                                                Pos2::new(
                                                                    brect.center().x - tg.size().x * 0.5,
                                                                    title_clip.center().y - tg.size().y * 0.5,
                                                                ),
                                                                tg,
                                                                title_col,
                                                            );
                                                            let tip = if unlocked {
                                                                format!(
                                                                    "{} (Vitrinde göstermek için dokun)",
                                                                    badge.title()
                                                                )
                                                            } else {
                                                                format!(
                                                                    "KİLİTLİ: {}",
                                                                    badge.requirement()
                                                                )
                                                            };
                                                            if resp.on_hover_text(tip).clicked() {
                                                                *clicked = Some((badge, unlocked));
                                                            }
                                                        }
                                                    });
                                                }
                                            });
                                        });
                                };

                                let draw_selected_box = |ui: &mut egui::Ui, app: &WordGameApp| {
                                    egui::Frame::none()
                                        .fill(Color32::from_rgb(174, 176, 182))
                                        .rounding(Rounding::same(14.0))
                                        .inner_margin(egui::Margin::same(8.0))
                                        .show(ui, |ui| {
                                            ui.vertical(|ui| {
                                                ui.set_width(96.0);
                                                ui.vertical_centered(|ui| {
                                                    ui.label(
                                                        egui::RichText::new("SEÇİLEN")
                                                            .size(10.0)
                                                            .strong(),
                                                    );
                                                    let (srect, _) = ui.allocate_exact_size(
                                                        Vec2::splat(64.0),
                                                        egui::Sense::hover(),
                                                    );
                                                    app.draw_badge_icon(
                                                        ui.painter(),
                                                        srect,
                                                        selected_now,
                                                        true,
                                                    );
                                                    ui.label(
                                                        egui::RichText::new(selected_now.title())
                                                            .size(9.5)
                                                            .strong(),
                                                    );
                                                });
                                            });
                                        });
                                };

                                if side_by_side {
                                    ui.label(
                                        egui::RichText::new("ROZETLER").strong().size(14.0),
                                    );
                                    ui.add_space(4.0);
                                    ui.horizontal_top(|ui| {
                                        draw_grid(ui, self, &mut clicked_badge);
                                        ui.add_space(8.0);
                                        draw_selected_box(ui, self);
                                    });
                                } else {
                                    // Dar/olcekli tahta ekranlarinda SECILEN kutusunun kesilmesini onler
                                    ui.label(egui::RichText::new("ROZETLER").strong().size(15.0));
                                    ui.add_space(4.0);
                                    ui.horizontal_top(|ui| {
                                        draw_selected_box(ui, self);
                                        ui.add_space(6.0);
                                        ui.vertical(|ui| {
                                            ui.label(
                                                egui::RichText::new(
                                                    "Açık bir rozete dokunarak vitrin rozetini seç:",
                                                )
                                                .size(12.0)
                                                .color(Color32::from_rgb(38, 42, 50)),
                                            );
                                        });
                                    });
                                    ui.add_space(6.0);
                                    draw_grid(ui, self, &mut clicked_badge);
                                }

                                if !self.badge_status.is_empty() {
                                    ui.add_space(4.0);
                                    ui.label(
                                        egui::RichText::new(&self.badge_status)
                                            .size(12.0)
                                            .strong()
                                            .color(Color32::from_rgb(24, 62, 128)),
                                    );
                                }
                            });

                        if let Some((badge, unlocked)) = clicked_badge {
                            if unlocked {
                                self.save.selected_badge = badge;
                                self.badge_status =
                                    format!("Vitrin rozeti kaydedildi: {}", badge.title());
                                self.save_now();
                                self.sync_local_player_in_lb();
                                self.trigger_sync();
                                self.push_toast(
                                    format!("Vitrin rozeti: {}", badge.title()),
                                    Color32::from_rgb(22, 112, 224),
                                );
                            } else {
                                self.badge_status =
                                    format!("KİLİTLİ ({}): {}", badge.title(), badge.requirement());
                            }
                        }
                        if profile_dirty {
                            self.save_now();
                            self.sync_local_player_in_lb();
                            self.trigger_sync();
                        }

                        right.add_space(12.0);
                        right.label(
                            egui::RichText::new("OYUN GEÇMİŞİ")
                                .size(16.0)
                                .strong()
                                .color(Color32::from_rgb(24, 26, 30)),
                        );
                        right.add_space(4.0);

                        let mins = (self.save.total_play_seconds
                            + self.session_tick.elapsed().as_secs())
                            / 60;
                        egui::Frame::none()
                            .fill(Color32::from_rgb(198, 198, 200))
                            .rounding(Rounding::same(18.0))
                            .inner_margin(egui::Margin::symmetric(16.0, 12.0))
                            .show(right, |ui| {
                                ui.label(
                                    egui::RichText::new(format!(
                                        "OYNANAN SÜRE: {} DK  •  TOPLAM KELİME: {}",
                                        mins,
                                        self.words.len()
                                    ))
                                    .size(14.0)
                                    .strong(),
                                );
                                ui.label(egui::RichText::new("ÇÖZÜLEN SORU").size(14.0).strong());
                                ui.add_space(4.0);

                                egui::Frame::none()
                                    .fill(Color32::WHITE)
                                    .rounding(Rounding::same(16.0))
                                    .inner_margin(egui::Margin::symmetric(16.0, 12.0))
                                    .show(ui, |ui| {
                                        let total_q = self.save.total_answered.max(1) as f32;
                                        let ok_ratio =
                                            (self.save.total_correct as f32 / total_q).clamp(0.0, 1.0);
                                        let bad_ratio =
                                            (self.save.total_wrong as f32 / total_q).clamp(0.0, 1.0);
                                        ui.horizontal(|ui| {
                                            ui.add_sized(
                                                [120.0, 64.0],
                                                egui::Label::new(
                                                    egui::RichText::new(format!(
                                                        "{}",
                                                        self.save.total_answered
                                                    ))
                                                    .size(46.0)
                                                    .strong()
                                                    .color(Color32::from_rgb(82, 92, 224)),
                                                ),
                                            );
                                            ui.add_space(10.0);
                                            ui.vertical(|ui| {
                                                let bar_w =
                                                    (ui.available_width() - 78.0).clamp(90.0, 260.0);
                                                let draw_stat_bar =
                                                    |ui: &mut egui::Ui,
                                                     count: u64,
                                                     ratio: f32,
                                                     color: Color32,
                                                     track: Color32| {
                                                        ui.horizontal(|ui| {
                                                            egui::Frame::none()
                                                                .fill(color)
                                                                .rounding(Rounding::same(10.0))
                                                                .inner_margin(
                                                                    egui::Margin::symmetric(
                                                                        10.0, 4.0,
                                                                    ),
                                                                )
                                                                .show(ui, |ui| {
                                                                    ui.set_min_width(48.0);
                                                                    ui.vertical_centered(|ui| {
                                                                        ui.label(
                                                                            egui::RichText::new(
                                                                                format!("{}", count),
                                                                            )
                                                                            .size(20.0)
                                                                            .strong()
                                                                            .color(Color32::WHITE),
                                                                        );
                                                                    });
                                                                });
                                                            ui.add_space(6.0);
                                                            let (trect, _) = ui
                                                                .allocate_exact_size(
                                                                    Vec2::new(bar_w, 16.0),
                                                                    egui::Sense::hover(),
                                                                );
                                                            ui.painter().rect_filled(
                                                                trect,
                                                                Rounding::same(8.0),
                                                                track,
                                                            );
                                                            let fill_w = (trect.width() * ratio)
                                                                .max(if count > 0 {
                                                                    14.0
                                                                } else {
                                                                    0.0
                                                                });
                                                            if fill_w > 0.0 {
                                                                let frect = Rect::from_min_size(
                                                                    trect.min,
                                                                    Vec2::new(
                                                                        fill_w,
                                                                        trect.height(),
                                                                    ),
                                                                );
                                                                ui.painter().rect_filled(
                                                                    frect,
                                                                    Rounding::same(8.0),
                                                                    color,
                                                                );
                                                            }
                                                        });
                                                    };

                                                draw_stat_bar(
                                                    ui,
                                                    self.save.total_correct,
                                                    ok_ratio,
                                                    Color32::from_rgb(122, 186, 62),
                                                    Color32::from_rgb(230, 242, 218),
                                                );
                                                ui.add_space(6.0);
                                                draw_stat_bar(
                                                    ui,
                                                    self.save.total_wrong,
                                                    bad_ratio,
                                                    Color32::from_rgb(220, 28, 48),
                                                    Color32::from_rgb(248, 224, 228),
                                                );
                                            });
                                        });
                                    });

                                ui.add_space(8.0);
                                ui.label(egui::RichText::new("ELO").size(14.0).strong());
                                egui::Frame::none()
                                    .fill(Color32::WHITE)
                                    .rounding(Rounding::same(16.0))
                                    .inner_margin(egui::Margin::symmetric(16.0, 10.0))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            let (rr, _) = ui.allocate_exact_size(
                                                Vec2::splat(54.0),
                                                egui::Sense::hover(),
                                            );
                                            draw_faceit_ring(
                                                ui.painter(),
                                                rr.center(),
                                                24.0,
                                                self.save.elo,
                                            );
                                            ui.label(
                                                egui::RichText::new(format!("{}", self.save.elo))
                                                    .size(34.0)
                                                    .strong()
                                                    .color(Color32::from_rgb(245, 196, 22)),
                                            );
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    egui::Frame::none()
                                                        .fill(Color32::from_rgb(206, 206, 208))
                                                        .rounding(Rounding::same(12.0))
                                                        .inner_margin(egui::Margin::symmetric(
                                                            12.0, 6.0,
                                                        ))
                                                        .show(ui, |ui| {
                                                            ui.vertical_centered(|ui| {
                                                                ui.label(
                                                                    egui::RichText::new(
                                                                        "ELO REKORU",
                                                                    )
                                                                    .size(11.0)
                                                                    .strong(),
                                                                );
                                                                ui.label(
                                                                    egui::RichText::new(format!(
                                                                        "{}",
                                                                        self.save.peak_elo
                                                                    ))
                                                                    .size(22.0)
                                                                    .strong()
                                                                    .color(Color32::from_rgb(
                                                                        218, 28, 48,
                                                                    )),
                                                                );
                                                            });
                                                        });
                                                },
                                            );
                                        });
                                    });
                            });
    }

    fn draw_custom_words_panel(&mut self, ui: &mut egui::Ui) {
        let mut remove_idx: Option<usize> = None;
        let mut clear_all = false;
        let mut pending_import: Option<Vec<WordEntry>> = None;

        egui::Frame::none()
            .fill(Color32::from_rgb(244, 246, 250))
            .rounding(Rounding::same(14.0))
            .inner_margin(egui::Margin::same(12.0))
            .show(ui, |ui| {
                ui.label(
                    egui::RichText::new("ÖZEL KELİME HAVUZU (custom_words.json)")
                        .size(13.0)
                        .strong(),
                );
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new("TXT biçimi: kelime ; anlam ; örnek cümle ; B1")
                        .size(11.0)
                        .color(Color32::from_rgb(95, 100, 112)),
                );
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    if ui.button("TXT Dosyası Seç").clicked() {
                        match pick_txt_file() {
                            Ok(path) => match read_txt_file_safe(&path) {
                                Ok(content) => {
                                    let parsed = parse_words_from_txt(&content);
                                    self.custom_file_path_input = path.display().to_string();
                                    self.custom_word_status =
                                        format!("Dosyadan {} kelime okundu.", parsed.len());
                                    pending_import = Some(parsed);
                                }
                                Err(e) => {
                                    self.custom_word_status = e;
                                }
                            },
                            Err(e) => {
                                self.custom_word_status = e;
                            }
                        }
                    }
                    ui.add(
                        egui::TextEdit::singleline(&mut self.custom_file_path_input)
                            .hint_text("veya dosya yolu")
                            .desired_width((ui.available_width() - 80.0).max(80.0)),
                    );
                    if ui.button("Yükle").clicked() {
                        let p = PathBuf::from(self.custom_file_path_input.trim());
                        match read_txt_file_safe(&p) {
                            Ok(content) => {
                                let parsed = parse_words_from_txt(&content);
                                self.custom_word_status =
                                    format!("{} satır kelime bulundu.", parsed.len());
                                pending_import = Some(parsed);
                            }
                            Err(e) => {
                                self.custom_word_status = e;
                            }
                        }
                    }
                });

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.custom_en_input)
                            .hint_text("English")
                            .desired_width(110.0),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.custom_tr_input)
                            .hint_text("Türkçe")
                            .desired_width(120.0),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.custom_cefr_input)
                            .hint_text("B1")
                            .desired_width(40.0),
                    );
                    if ui.button("Ekle").clicked() {
                        let en = self.custom_en_input.trim().to_string();
                        let tr = self.custom_tr_input.trim().to_string();
                        let cefr = normalize_cefr(&self.custom_cefr_input);
                        let example = if self.custom_ex_input.trim().is_empty() {
                            format!("Let's practice the word {} today.", en)
                        } else {
                            self.custom_ex_input.trim().to_string()
                        };
                        if !en.is_empty() && !tr.is_empty() {
                            pending_import = Some(vec![WordEntry {
                                en,
                                tr,
                                level: cefr_to_level(&cefr),
                                cefr,
                                example,
                                source: "custom".to_string(), ..Default::default() }]);
                            self.custom_en_input.clear();
                            self.custom_tr_input.clear();
                            self.custom_ex_input.clear();
                        }
                    }
                });
                ui.add(
                    egui::TextEdit::singleline(&mut self.custom_ex_input)
                        .hint_text("Örnek cümle (opsiyonel)")
                        .desired_width(ui.available_width()),
                );

                ui.add_space(6.0);
                ui.add(
                    egui::TextEdit::multiline(&mut self.custom_paste_input)
                        .hint_text("Toplu kelime yapıştır (her satır: en ; tr ; örnek ; CEFR)")
                        .desired_rows(2)
                        .desired_width(ui.available_width()),
                );
                ui.horizontal(|ui| {
                    if ui.button("Yapıştırılanları İçe Aktar").clicked() {
                        let parsed = parse_words_from_txt(&self.custom_paste_input);
                        self.custom_paste_input.clear();
                        pending_import = Some(parsed);
                    }
                    if !self.custom_words.is_empty() && ui.button("Tümünü Temizle").clicked() {
                        clear_all = true;
                    }
                });

                if !self.custom_word_status.is_empty() {
                    ui.label(
                        egui::RichText::new(&self.custom_word_status)
                            .size(12.0)
                            .color(Color32::from_rgb(38, 120, 56)),
                    );
                }

                if !self.custom_words.is_empty() {
                    ui.add_space(4.0);
                    egui::ScrollArea::vertical()
                        .id_salt("custom_words_scroll")
                        .max_height(130.0)
                        .show(ui, |ui| {
                            for (i, w) in self.custom_words.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "• {} = {} ({})",
                                            w.en, w.tr, w.cefr
                                        ))
                                        .size(12.0),
                                    );
                                    if ui
                                        .add(
                                            egui::Button::new("Sil")
                                                .min_size(Vec2::new(56.0, 30.0)),
                                        )
                                        .clicked()
                                    {
                                        remove_idx = Some(i);
                                    }
                                });
                            }
                        });
                }
            });

        if let Some(items) = pending_import {
            let added = self.add_custom_words(items);
            self.custom_word_status = format!("{} yeni özel kelime eklendi.", added);
        }
        if let Some(i) = remove_idx {
            if i < self.custom_words.len() {
                self.custom_words.remove(i);
                save_custom_words(&self.custom_words);
                self.rebuild_word_pool();
            }
        }
        if clear_all {
            self.custom_words.clear();
            save_custom_words(&self.custom_words);
            self.rebuild_word_pool();
            self.custom_word_status = "Özel kelimeler temizlendi.".to_string();
        }
    }

    // ---------------- CIZIM: SIRALAMA ----------------

    fn draw_leaderboard(&mut self, ui: &mut egui::Ui) {
        ui.add_space(12.0);
        let card_h = (ui.available_height() - 12.0).max(360.0);
        let mut want_refresh = false;
        let my_school_norm = tr_upper(self.save.school.trim());
        let my_player_id = self.save.player_id.clone();

        egui::Frame::none()
            .fill(Color32::WHITE)
            .rounding(Rounding::same(26.0))
            .inner_margin(egui::Margin::symmetric(26.0, 18.0))
            .show(ui, |ui| {
                ui.set_min_height(card_h);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("SIRALAMA")
                            .size(26.0)
                            .strong()
                            .color(Color32::from_rgb(16, 18, 22)),
                    );
                    ui.add_space(12.0);
                    let s_active = self.lb_tab == LeaderboardTab::Schools;
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new("OKULLAR ARASI").strong().color(
                                    if s_active {
                                        Color32::WHITE
                                    } else {
                                        Color32::BLACK
                                    },
                                ),
                            )
                            .fill(if s_active {
                                Color32::from_rgb(19, 104, 206)
                            } else {
                                Color32::from_rgb(225, 227, 232)
                            })
                            .rounding(Rounding::same(14.0))
                            .min_size(Vec2::new(136.0, 36.0)),
                        )
                        .clicked()
                    {
                        self.lb_tab = LeaderboardTab::Schools;
                    }
                    let g_active = self.lb_tab == LeaderboardTab::Global;
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new("DÜNYA / OYUNCULAR").strong().color(
                                    if g_active {
                                        Color32::WHITE
                                    } else {
                                        Color32::BLACK
                                    },
                                ),
                            )
                            .fill(if g_active {
                                Color32::from_rgb(19, 104, 206)
                            } else {
                                Color32::from_rgb(225, 227, 232)
                            })
                            .rounding(Rounding::same(14.0))
                            .min_size(Vec2::new(164.0, 36.0)),
                        )
                        .clicked()
                    {
                        self.lb_tab = LeaderboardTab::Global;
                    }
                    let w_active = self.lb_tab == LeaderboardTab::Weekly;
                    if ui
                        .add(
                            egui::Button::new(egui::RichText::new("HAFTALIK SINAV").strong().color(
                                if w_active { Color32::WHITE } else { Color32::BLACK },
                            ))
                            .fill(if w_active {
                                Color32::from_rgb(19, 104, 206)
                            } else {
                                Color32::from_rgb(225, 227, 232)
                            })
                            .rounding(Rounding::same(14.0))
                            .min_size(Vec2::new(150.0, 36.0)),
                        )
                        .clicked()
                    {
                        self.lb_tab = LeaderboardTab::Weekly;
                        self.sync_weekly();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let syncing = self.sync_rx.is_some()
                            || (self.lb_tab == LeaderboardTab::Weekly && self.weekly_rx.is_some());
                        if ui
                            .add_enabled(
                                !syncing,
                                egui::Button::new(if syncing { "Eşitleniyor..." } else { "Yenile" })
                                    .min_size(Vec2::new(88.0, 36.0))
                                    .rounding(Rounding::same(12.0)),
                            )
                            .clicked()
                        {
                            want_refresh = true;
                        }
                    });
                });

                let status_col = if self.lb_online {
                    Color32::from_rgb(26, 148, 52)
                } else {
                    Color32::from_rgb(138, 106, 30)
                };
                ui.label(
                    egui::RichText::new(if self.lb_tab == LeaderboardTab::Weekly {
                        &self.weekly_status
                    } else {
                        &self.lb_status
                    })
                        .size(13.0)
                        .color(status_col),
                );
                ui.add_space(8.0);

                // Sutun basliklari ve satirlar ayni X koordinatlarini kullanir (piksel hassasiyetinde hizalama)
                let table_w = (ui.available_width() - 12.0).max(360.0);
                let (hdr_rect, _) =
                    ui.allocate_exact_size(Vec2::new(table_w, 26.0), egui::Sense::hover());
                let hp = ui.painter_at(hdr_rect);
                hp.rect_filled(hdr_rect, Rounding::same(8.0), Color32::from_rgb(236, 239, 244));
                let hdr_col = Color32::from_rgb(82, 88, 102);
                let hdr_font = FontId::proportional(11.5);

                match self.lb_tab {
                    LeaderboardTab::Schools => {
                        let elo_r = hdr_rect.right() - 14.0;
                        let q_r = elo_r - 126.0;
                        let p_r = q_r - 96.0;
                        hp.text(Pos2::new(hdr_rect.left() + 14.0, hdr_rect.center().y), Align2::LEFT_CENTER, "#", hdr_font.clone(), hdr_col);
                        hp.text(Pos2::new(hdr_rect.left() + 62.0, hdr_rect.center().y), Align2::LEFT_CENTER, "OKUL ADI", hdr_font.clone(), hdr_col);
                        hp.text(Pos2::new(p_r, hdr_rect.center().y), Align2::RIGHT_CENTER, "ÖĞRENCİ", hdr_font.clone(), hdr_col);
                        hp.text(Pos2::new(q_r, hdr_rect.center().y), Align2::RIGHT_CENTER, "SORU", hdr_font.clone(), hdr_col);
                        hp.text(Pos2::new(elo_r, hdr_rect.center().y), Align2::RIGHT_CENTER, "ORT. ELO", hdr_font, hdr_col);
                    }
                    LeaderboardTab::Global => {
                        let ielts_r = hdr_rect.right() - 14.0;
                        let elo_r = ielts_r - 86.0;
                        let ring_cx = elo_r - 102.0;
                        hp.text(Pos2::new(hdr_rect.left() + 14.0, hdr_rect.center().y), Align2::LEFT_CENTER, "#", hdr_font.clone(), hdr_col);
                        hp.text(Pos2::new(hdr_rect.left() + 74.0, hdr_rect.center().y), Align2::CENTER_CENTER, "ROZET", hdr_font.clone(), hdr_col);
                        hp.text(Pos2::new(hdr_rect.left() + 102.0, hdr_rect.center().y), Align2::LEFT_CENTER, "OYUNCU / OKUL", hdr_font.clone(), hdr_col);
                        hp.text(Pos2::new(ring_cx, hdr_rect.center().y), Align2::CENTER_CENTER, "SEV.", hdr_font.clone(), hdr_col);
                        hp.text(Pos2::new(elo_r, hdr_rect.center().y), Align2::RIGHT_CENTER, "ELO", hdr_font.clone(), hdr_col);
                        hp.text(Pos2::new(ielts_r, hdr_rect.center().y), Align2::RIGHT_CENTER, "IELTS", hdr_font, hdr_col);
                    }
                    LeaderboardTab::Weekly => extra_ui::weekly_header(&hp, hdr_rect),
                }
                ui.add_space(4.0);

                let row_step = match self.lb_tab {
                    LeaderboardTab::Schools => 48.0,
                    LeaderboardTab::Global | LeaderboardTab::Weekly => 54.0,
                };
                let total_rows = match self.lb_tab {
                    LeaderboardTab::Schools => self.lb_schools.len(),
                    LeaderboardTab::Global => self.lb_players.len(),
                    LeaderboardTab::Weekly => self.weekly_rows.len(),
                };
                let scroll_h = ui.available_height().max(120.0);

                if total_rows == 0 {
                    ui.add_space(12.0);
                    ui.label(
                        egui::RichText::new("Henüz sıralama kaydı bulunamadı.")
                            .size(15.0)
                            .color(Color32::from_rgb(100, 104, 116)),
                    );
                } else {
                // Sanal kaydirma: yuzlerce/binlerce oyuncu olsa bile yalnizca gorunen satirlar cizilir
                egui::ScrollArea::vertical()
                    .id_salt(match self.lb_tab {
                        LeaderboardTab::Schools => "lb_scroll_schools",
                        LeaderboardTab::Global => "lb_scroll_global",
                        LeaderboardTab::Weekly => "lb_scroll_weekly",
                    })
                    .auto_shrink([false, false])
                    .max_height(scroll_h)
                    .show_rows(ui, row_step, total_rows, |ui, row_range| {
                        let visible_count = row_range.end.saturating_sub(row_range.start);
                        let (block_rect, _) = ui.allocate_exact_size(
                            Vec2::new(table_w, visible_count as f32 * row_step),
                            egui::Sense::hover(),
                        );
                        let row_pad_bottom = 4.0;

                        match self.lb_tab {
                            LeaderboardTab::Schools => {
                                for (local_idx, i) in row_range.enumerate() {
                                    let Some(s) = self.lb_schools.get(i) else {
                                        continue;
                                    };
                                    let row_rect = Rect::from_min_size(
                                        Pos2::new(
                                            block_rect.left(),
                                            block_rect.top() + local_idx as f32 * row_step,
                                        ),
                                        Vec2::new(table_w, row_step - row_pad_bottom),
                                    );
                                    let is_mine = !my_school_norm.is_empty()
                                        && tr_upper(s.school.trim()) == my_school_norm;
                                    let bg = if is_mine {
                                        Color32::from_rgb(226, 238, 255)
                                    } else if i % 2 == 0 {
                                        Color32::from_rgb(242, 243, 246)
                                    } else {
                                        Color32::WHITE
                                    };
                                    let rp = ui.painter_at(row_rect);
                                    rp.rect_filled(row_rect, Rounding::same(12.0), bg);
                                    if is_mine {
                                        rp.rect_stroke(
                                            row_rect.shrink(0.5),
                                            Rounding::same(12.0),
                                            Stroke::new(1.5, Color32::from_rgb(90, 148, 232)),
                                        );
                                    }
                                    let cy = row_rect.center().y;
                                    let elo_r = row_rect.right() - 14.0;
                                    let q_r = elo_r - 126.0;
                                    let p_r = q_r - 96.0;
                                    let name_l = row_rect.left() + 62.0;
                                    let name_r = (p_r - 92.0).max(name_l + 60.0);

                                    rp.text(
                                        Pos2::new(row_rect.left() + 14.0, cy),
                                        Align2::LEFT_CENTER,
                                        format!("#{}", i + 1),
                                        FontId::proportional(17.0),
                                        Color32::from_rgb(28, 30, 38),
                                    );
                                    let name_clip = Rect::from_min_max(
                                        Pos2::new(name_l, row_rect.top()),
                                        Pos2::new(name_r, row_rect.bottom()),
                                    );
                                    let sg = rp.layout_no_wrap(
                                        s.school.clone(),
                                        FontId::proportional(16.5),
                                        Color32::from_rgb(18, 20, 26),
                                    );
                                    rp.with_clip_rect(name_clip).galley(
                                        Pos2::new(name_l, cy - sg.size().y * 0.5),
                                        sg,
                                        Color32::from_rgb(18, 20, 26),
                                    );
                                    rp.text(
                                        Pos2::new(p_r, cy),
                                        Align2::RIGHT_CENTER,
                                        format!("{} öğr.", s.players),
                                        FontId::proportional(13.5),
                                        Color32::from_rgb(72, 76, 88),
                                    );
                                    rp.text(
                                        Pos2::new(q_r, cy),
                                        Align2::RIGHT_CENTER,
                                        format!("{}", s.total_answered),
                                        FontId::proportional(13.5),
                                        Color32::from_rgb(72, 76, 88),
                                    );
                                    let elo_col = if s.avg_elo >= 4000 {
                                        Color32::from_rgb(168, 52, 235)
                                    } else {
                                        Color32::from_rgb(212, 152, 8)
                                    };
                                    rp.text(
                                        Pos2::new(elo_r, cy),
                                        Align2::RIGHT_CENTER,
                                        format!("{} ELO", s.avg_elo),
                                        FontId::proportional(17.0),
                                        elo_col,
                                    );
                                }
                            }
                            LeaderboardTab::Weekly => {
                                self.draw_weekly_rows(ui, block_rect, table_w, row_step, row_range);
                            }
                            LeaderboardTab::Global => {
                                for (local_idx, i) in row_range.enumerate() {
                                    let Some(p) = self.lb_players.get(i) else {
                                        continue;
                                    };
                                    let row_rect = Rect::from_min_size(
                                        Pos2::new(
                                            block_rect.left(),
                                            block_rect.top() + local_idx as f32 * row_step,
                                        ),
                                        Vec2::new(table_w, row_step - row_pad_bottom),
                                    );
                                    let is_me = p.player_id == my_player_id;
                                    let bg = if is_me {
                                        Color32::from_rgb(226, 238, 255)
                                    } else if i % 2 == 0 {
                                        Color32::from_rgb(242, 243, 246)
                                    } else {
                                        Color32::WHITE
                                    };
                                    let rp = ui.painter_at(row_rect);
                                    rp.rect_filled(row_rect, Rounding::same(12.0), bg);
                                    if is_me {
                                        rp.rect_stroke(
                                            row_rect.shrink(0.5),
                                            Rounding::same(12.0),
                                            Stroke::new(1.5, Color32::from_rgb(90, 148, 232)),
                                        );
                                    }
                                    let cy = row_rect.center().y;
                                    let ielts_r = row_rect.right() - 14.0;
                                    let elo_r = ielts_r - 86.0;
                                    let ring_cx = elo_r - 102.0;
                                    let name_l = row_rect.left() + 102.0;
                                    let name_r = (ring_cx - 26.0).max(name_l + 60.0);

                                    rp.text(
                                        Pos2::new(row_rect.left() + 14.0, cy),
                                        Align2::LEFT_CENTER,
                                        format!("#{}", i + 1),
                                        FontId::proportional(17.0),
                                        Color32::from_rgb(28, 30, 38),
                                    );
                                    let badge_rect = Rect::from_center_size(
                                        Pos2::new(row_rect.left() + 74.0, cy),
                                        Vec2::splat(30.0),
                                    );
                                    self.draw_badge_icon(
                                        &rp,
                                        badge_rect,
                                        BadgeId::from_key(&p.selected_badge),
                                        true,
                                    );

                                    let name_clip = Rect::from_min_max(
                                        Pos2::new(name_l, row_rect.top()),
                                        Pos2::new(name_r, row_rect.bottom()),
                                    );
                                    let ng = rp.layout_no_wrap(
                                        p.name.clone(),
                                        FontId::proportional(15.5),
                                        Color32::from_rgb(18, 20, 26),
                                    );
                                    let sg = rp.layout_no_wrap(
                                        p.school.clone(),
                                        FontId::proportional(11.5),
                                        Color32::from_rgb(100, 104, 116),
                                    );
                                    let text_h = ng.size().y + sg.size().y;
                                    let top_y = cy - text_h * 0.5;
                                    let clipped = rp.with_clip_rect(name_clip);
                                    clipped.galley(Pos2::new(name_l, top_y), ng, Color32::from_rgb(18, 20, 26));
                                    clipped.galley(
                                        Pos2::new(name_l, top_y + 18.0),
                                        sg,
                                        Color32::from_rgb(100, 104, 116),
                                    );

                                    draw_faceit_ring(&rp, Pos2::new(ring_cx, cy), 15.0, p.elo);
                                    let elo_col = if p.elo >= 4000 {
                                        Color32::from_rgb(168, 52, 235)
                                    } else {
                                        Color32::from_rgb(212, 152, 8)
                                    };
                                    rp.text(
                                        Pos2::new(elo_r, cy),
                                        Align2::RIGHT_CENTER,
                                        format!("{}", p.elo),
                                        FontId::proportional(18.5),
                                        elo_col,
                                    );
                                    rp.text(
                                        Pos2::new(ielts_r, cy),
                                        Align2::RIGHT_CENTER,
                                        ielts_estimate(p.elo),
                                        FontId::proportional(12.0),
                                        Color32::from_rgb(100, 104, 116),
                                    );
                                }
                            }
                        }
                    });
                }
            });

        if want_refresh {
            if self.lb_tab == LeaderboardTab::Weekly {
                self.sync_weekly();
            }
            self.trigger_sync();
        }
    }

    fn draw_badge_icon(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        badge: BadgeId,
        unlocked: bool,
    ) {
        if let Some(tex) = self.badge_tex.get(&badge) {
            let tint = if unlocked {
                Color32::WHITE
            } else {
                Color32::from_rgba_unmultiplied(120, 120, 120, 95)
            };
            painter.image(
                tex.id(),
                rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                tint,
            );
            return;
        }
        let c = rect.center();
        let r = rect.width().min(rect.height()) * 0.45;
        let (bg, txt) = match badge {
            BadgeId::Schooler => (Color32::from_rgb(38, 174, 224), "S"),
            BadgeId::Season7 => (Color32::from_rgb(185, 22, 34), "7"),
            BadgeId::Season1 => (Color32::from_rgb(212, 162, 24), "1"),
            BadgeId::Season4 => (Color32::from_rgb(185, 22, 34), "4"),
            BadgeId::Badge2026 => (Color32::from_rgb(122, 74, 212), "26"),
            BadgeId::TimedMode => (Color32::from_rgb(38, 148, 52), "T"),
            BadgeId::Questions1000 => (Color32::from_rgb(198, 28, 38), "1K"),
            BadgeId::ClutchUstasi => (Color32::from_rgb(217, 119, 6), "CLT"),
            BadgeId::CiziksizZafer => (Color32::from_rgb(16, 185, 129), "100%"),
            BadgeId::BotAvcisi => (Color32::from_rgb(99, 102, 241), "BOT"),
            BadgeId::ArenaSerisi => (Color32::from_rgb(239, 68, 68), "ARN"),
            BadgeId::EightyOfEighty => (Color32::from_rgb(234, 179, 8), "80"),
            BadgeId::AlevAldi => (Color32::from_rgb(249, 115, 22), "20X"),
            BadgeId::SafYetenek => (Color32::from_rgb(14, 165, 233), "SAF"),
            BadgeId::BaglamUstasi => (Color32::from_rgb(20, 184, 166), "BGL"),
            BadgeId::HataAvcisi => (Color32::from_rgb(244, 63, 94), "HTA"),
            BadgeId::KendiMufredati => (Color32::from_rgb(139, 92, 246), "TXT"),
            BadgeId::AkademikZihin => (Color32::from_rgb(59, 130, 246), "C1+"),
            BadgeId::SonSaniyeKurtarisi => (Color32::from_rgb(220, 38, 38), "15S"),
            BadgeId::Sabahci => (Color32::from_rgb(245, 158, 11), "SBH"),
        };
        let fill = if unlocked {
            bg
        } else {
            Color32::from_rgb(160, 162, 168)
        };
        painter.circle_filled(c, r, fill);
        painter.add(Shape::circle_stroke(c, r, Stroke::new(2.0, Color32::WHITE)));
        painter.text(
            c,
            Align2::CENTER_CENTER,
            txt,
            FontId::proportional((r * 0.9).max(9.0)),
            Color32::WHITE,
        );
    }
}

impl eframe::App for WordGameApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.load_textures_if_needed(ctx);
        self.poll_sync();
        self.poll_weekly();
        self.poll_duel_network(ctx);
        self.poll_update_check();

        if let Some(t) = self.next_q_timer {
            if Instant::now() >= t {
                if self.screen == Screen::Game {
                    self.generate_next_question();
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(120));
            }
        }

        if let Some(t) = self.duel_next_q_timer {
            if Instant::now() >= t {
                if matches!(self.duel_phase, DuelPhase::Playing { .. }) {
                    self.generate_next_duel_question();
                } else {
                    self.duel_next_q_timer = None;
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(120));
            }
        }

        if let DuelPhase::Playing { is_bot: true, .. } = self.duel_phase {
            if let Some(t) = self.bot_attack_timer {
                if Instant::now() >= t {
                    self.apply_bot_turn();
                } else {
                    ctx.request_repaint_after(Duration::from_millis(250));
                }
            }
        }

        // Bosta gereksiz disk yazimini onle (eMMC/HDD korumasi)
        if self.last_save_tick.elapsed() >= Duration::from_secs(30) {
            self.last_save_tick = Instant::now();
            if self.save_dirty || self.session_tick.elapsed().as_secs() >= 60 {
                self.save_now();
            }
        }

        if self.save.settings.auto_close_idle {
            let has_activity = ctx.input(|i| {
                i.pointer.any_down()
                    || i.pointer.any_pressed()
                    || i.pointer.any_released()
                    || i.pointer.delta().length_sq() > 4.0
                    || i.raw_scroll_delta.length_sq() > 0.0
                    || i.events.iter().any(|e| {
                        matches!(
                            e,
                            egui::Event::Key { .. }
                                | egui::Event::Text(_)
                                | egui::Event::Touch { .. }
                        )
                    })
            });
            if has_activity {
                self.last_activity = Instant::now();
                self.idle_shutdown_err = None;
            }

            let elapsed = self.last_activity.elapsed().as_secs();
            if elapsed >= IDLE_LIMIT_SECS {
                if cfg!(target_os = "linux") {
                    let should_try = self
                        .idle_shutdown_err
                        .as_ref()
                        .map(|(_, at)| at.elapsed() >= Duration::from_secs(30))
                        .unwrap_or(true);
                    if should_try {
                        self.save_now();
                        self.send_energy_event_sync("auto_idle", true, elapsed);
                        match sys_integration::shutdown_system() {
                            Ok(()) => {
                                self.energy_shutdown_logged = true;
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                return;
                            }
                            Err(err) => {
                                self.idle_shutdown_err = Some((err, Instant::now()));
                            }
                        }
                    }
                } else {
                    self.save_now();
                    self.send_energy_event_sync("auto_idle", true, elapsed);
                    self.energy_shutdown_logged = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    return;
                }
            }

            if let Some((err_msg, _)) = self.idle_shutdown_err.clone() {
                egui::Area::new(egui::Id::new("idle_error_area"))
                    .anchor(Align2::CENTER_BOTTOM, [0.0, -24.0])
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        egui::Frame::none()
                            .fill(Color32::from_rgba_unmultiplied(156, 26, 28, 245))
                            .rounding(Rounding::same(16.0))
                            .inner_margin(egui::Margin::symmetric(20.0, 12.0))
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        egui::RichText::new(err_msg)
                                            .size(14.0)
                                            .strong()
                                            .color(Color32::WHITE),
                                    );
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                egui::RichText::new("DEVAM ET")
                                                    .color(Color32::from_rgb(20, 22, 26))
                                                    .strong(),
                                            )
                                            .fill(Color32::WHITE)
                                            .rounding(Rounding::same(12.0))
                                            .min_size(Vec2::new(108.0, 36.0)),
                                        )
                                        .clicked()
                                    {
                                        self.last_activity = Instant::now();
                                        self.idle_shutdown_err = None;
                                    }
                                });
                            });
                    });
            } else {
                let remaining = IDLE_LIMIT_SECS.saturating_sub(elapsed);
                if remaining <= 15 {
                    egui::Area::new(egui::Id::new("idle_warning_area"))
                        .anchor(Align2::CENTER_BOTTOM, [0.0, -24.0])
                        .order(egui::Order::Foreground)
                        .show(ctx, |ui| {
                            egui::Frame::none()
                                .fill(Color32::from_rgba_unmultiplied(24, 26, 32, 240))
                                .rounding(Rounding::same(18.0))
                                .inner_margin(egui::Margin::symmetric(22.0, 12.0))
                                .show(ui, |ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "İşlem yapılmadı, tahta {} sn içinde kapatılacak",
                                                remaining
                                            ))
                                            .size(16.0)
                                            .strong()
                                            .color(Color32::WHITE),
                                        );
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    egui::RichText::new("DEVAM ET")
                                                        .color(Color32::WHITE)
                                                        .strong(),
                                                )
                                                .fill(Color32::from_rgb(28, 152, 58))
                                                .rounding(Rounding::same(12.0))
                                                .min_size(Vec2::new(112.0, 38.0)),
                                            )
                                            .clicked()
                                        {
                                            self.last_activity = Instant::now();
                                            self.save.saved_last_second = true;
                                            let unlocked = refresh_badges(&mut self.save);
                                            self.save_now();
                                            for b in unlocked {
                                                self.push_toast(
                                                    format!("ROZET KAZANILDI: {}!", b.title()),
                                                    Color32::from_rgb(240, 175, 18),
                                                );
                                            }
                                        }
                                    });
                                });
                        });
                }
            }
            ctx.request_repaint_after(Duration::from_secs(1));
        }

        let screen_rect = ctx.screen_rect();
        self.draw_background(ctx, screen_rect);

        egui::CentralPanel::default()
            .frame(egui::Frame::none().inner_margin(egui::Margin::symmetric(18.0, 14.0)))
            .show(ctx, |ui| {
                self.draw_top_bar(ui, ctx);
                match self.screen {
                    Screen::Onboarding => self.draw_onboarding(ui),
                    Screen::Game => self.draw_game(ui, ctx),
                    Screen::Duel => self.draw_duel(ui, ctx),
                    Screen::Settings => self.draw_settings(ui, ctx),
                    Screen::Leaderboard => self.draw_leaderboard(ui),
                }
            });

        let active_toast = self.toast.as_ref().and_then(|(msg, color, since)| {
            if since.elapsed() < Duration::from_secs(2) {
                Some((msg.clone(), *color))
            } else {
                None
            }
        });
        if let Some((msg, color)) = active_toast {
            let max_w = (ctx.screen_rect().width() * 0.82).clamp(240.0, 900.0);
            egui::Area::new(egui::Id::new("toast_area"))
                .anchor(Align2::CENTER_TOP, [0.0, 86.0])
                .movable(false)
                .interactable(false)
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    let font = FontId::proportional(15.0);
                    let single_w = ui
                        .painter()
                        .layout_no_wrap(msg.clone(), font, Color32::WHITE)
                        .size()
                        .x;
                    egui::Frame::none()
                        .fill(color)
                        .rounding(Rounding::same(18.0))
                        .inner_margin(egui::Margin::symmetric(20.0, 9.0))
                        .show(ui, |ui| {
                            if single_w <= max_w {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&msg)
                                            .size(15.0)
                                            .strong()
                                            .color(Color32::WHITE),
                                    )
                                    .wrap_mode(egui::TextWrapMode::Extend),
                                );
                            } else {
                                ui.set_max_width(max_w);
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&msg)
                                            .size(15.0)
                                            .strong()
                                            .color(Color32::WHITE),
                                    )
                                    .wrap(),
                                );
                            }
                        });
                });
            ctx.request_repaint_after(Duration::from_millis(120));
        } else if self.toast.is_some() {
            self.toast = None;
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_now();
        if !self.energy_shutdown_logged && !self.energy_exit_logged {
            self.energy_exit_logged = true;
            let idle_secs = self.last_activity.elapsed().as_secs();
            self.send_energy_event_sync("manual_exit", false, idle_secs);
        }
    }
}

// ============================================================
// PAYLASILAN SORU & ARAYUZ YARDIMCILARI
// ============================================================

fn build_question(
    words: &[WordEntry],
    save: &SaveData,
    last_en: Option<&str>,
    selected_mode: GameMode,
    forced_time_limit: Option<f32>,
) -> Option<Question> {
    if words.is_empty() {
        return None;
    }
    let word = pick_weighted_word(words, save, last_en).clone();

    let mut rng = rand::thread_rng();
    let effective_mode = match selected_mode {
        GameMode::Mixed | GameMode::Timed => match rng.gen_range(0..3) {
            0 => GameMode::EngToTr,
            1 => GameMode::TrToEng,
            _ => GameMode::FillBlank,
        },
        m => m,
    };

    let mut distractors: Vec<WordEntry> = words
        .iter()
        .filter(|w| w.en.to_lowercase() != word.en.to_lowercase())
        .filter(|w| (w.level as i32 - word.level as i32).abs() <= 2)
        .cloned()
        .collect();
    if distractors.len() < 3 {
        distractors = words
            .iter()
            .filter(|w| w.en.to_lowercase() != word.en.to_lowercase())
            .cloned()
            .collect();
    }
    distractors.shuffle(&mut rng);
    distractors.truncate(3);

    let censored_ex = censor_sentence(&word.example, &word.en);

    let (prompt, correct_str, distractor_strs, hint_text) = match effective_mode {
        GameMode::EngToTr => {
            let c_tr = short_tr(&word.tr);
            let d_tr: Vec<String> = distractors.iter().map(|d| short_tr(&d.tr)).collect();
            let hint = format!(
                "İpucu ({}): {}  •  \"{}\"",
                word.cefr,
                mask_word(&tr_upper(&c_tr)),
                censored_ex
            );
            (
                word.en.to_ascii_uppercase(),
                tr_upper(&c_tr),
                d_tr.into_iter().map(|s| tr_upper(&s)).collect(),
                hint,
            )
        }
        GameMode::TrToEng => {
            let c_en = word.en.to_ascii_uppercase();
            let d_en: Vec<String> = distractors
                .iter()
                .map(|d| d.en.to_ascii_uppercase())
                .collect();
            let hint = format!(
                "İpucu ({}): {} ({} harf)  •  \"{}\"",
                word.cefr,
                mask_word(&c_en),
                word.en.chars().filter(|c| c.is_alphabetic()).count(),
                censored_ex
            );
            (tr_upper(&short_tr(&word.tr)), c_en, d_en, hint)
        }
        _ => {
            let c_en = word.en.to_ascii_uppercase();
            let d_en: Vec<String> = distractors
                .iter()
                .map(|d| d.en.to_ascii_uppercase())
                .collect();
            let hint = format!(
                "İpucu ({}): {} ({} harf)  •  Anlam: {}",
                word.cefr,
                mask_word(&c_en),
                word.en.chars().filter(|c| c.is_alphabetic()).count(),
                mask_word(&tr_upper(&short_tr(&word.tr)))
            );
            (censored_ex, c_en, d_en, hint)
        }
    };

    let mut opts = vec![correct_str.clone()];
    for d in distractor_strs {
        if !opts.contains(&d) {
            opts.push(d);
        }
    }
    while opts.len() < 4 {
        opts.push("—".to_string());
    }
    opts.truncate(4);
    opts.shuffle(&mut rng);
    let correct_idx = opts.iter().position(|o| o == &correct_str).unwrap_or(0);

    Some(Question {
        word,
        mode: effective_mode,
        prompt,
        options: [
            opts[0].clone(),
            opts[1].clone(),
            opts[2].clone(),
            opts[3].clone(),
        ],
        correct_idx,
        hint_text,
        used_hint: false,
        answered: None,
        elo_delta: 0,
        asked_at: Instant::now(),
        time_limit: forced_time_limit,
        timed_out: false,
    })
}

fn compute_duel_damage(word_level: u8, elapsed_secs: f32, streak: u32, used_hint: bool) -> i32 {
    let diff_bonus = ((word_level as i32).clamp(1, 6) - 1) * 10;
    let speed_bonus = if elapsed_secs < 3.0 {
        35
    } else if elapsed_secs < 5.0 {
        20
    } else if elapsed_secs < 8.0 {
        10
    } else {
        0
    };
    let streak_bonus = if streak >= 2 {
        (streak.saturating_sub(1).min(5) as i32) * 15
    } else {
        0
    };
    let total = DUEL_BASE_DAMAGE + diff_bonus + speed_bonus + streak_bonus;
    if used_hint {
        (total / 2).max(25)
    } else {
        total
    }
}

fn draw_timer_bar(ui: &mut egui::Ui, frac: f32) {
    ui.add_space(6.0);
    let bar_w = (ui.available_width() * 0.44).clamp(280.0, 560.0);
    let (brect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 12.0), egui::Sense::hover());
    let inner = Rect::from_center_size(brect.center(), Vec2::new(bar_w, 10.0));
    ui.painter().rect_filled(
        inner,
        Rounding::same(5.0),
        Color32::from_rgba_unmultiplied(255, 255, 255, 160),
    );
    let fill_col = if frac > 0.4 {
        Color32::from_rgb(38, 175, 72)
    } else {
        Color32::from_rgb(232, 52, 52)
    };
    let fg = Rect::from_min_size(inner.min, Vec2::new(inner.width() * frac, inner.height()));
    ui.painter().rect_filled(fg, Rounding::same(5.0), fill_col);
}

fn draw_hp_bar_rect(
    painter: &egui::Painter,
    rect: Rect,
    hp: i32,
    max_hp: i32,
    color: Color32,
    align_right: bool,
) {
    let frac = (hp as f32 / max_hp.max(1) as f32).clamp(0.0, 1.0);
    let r = Rounding::same(rect.height() * 0.5);
    painter.rect_filled(rect, r, Color32::from_rgb(52, 56, 66));
    let fg_w = rect.width() * frac;
    let fg = if align_right {
        Rect::from_min_size(
            Pos2::new(rect.right() - fg_w, rect.top()),
            Vec2::new(fg_w, rect.height()),
        )
    } else {
        Rect::from_min_size(rect.min, Vec2::new(fg_w, rect.height()))
    };
    if fg_w > 1.0 {
        painter.rect_filled(fg, r, color);
    }
}

fn draw_question_pill(ui: &mut egui::Ui, q: &Question, show_hint: bool, hint_id: &str) -> bool {
    let avail_w = ui.available_width().max(320.0);
    let q_w = match q.mode {
        GameMode::FillBlank => (avail_w * 0.84).clamp(320.0, 960.0),
        _ => (avail_w * 0.48).clamp(320.0, 640.0),
    };
    let text_area_w = (q_w - 86.0).max(160.0);
    let font_sz = match q.mode {
        GameMode::FillBlank => 18.0,
        _ if q.prompt.chars().count() > 14 => 26.0,
        _ => 36.0,
    };
    let text_col = Color32::from_rgb(16, 18, 22);
    let prompt_galley = ui.painter().layout(
        q.prompt.clone(),
        FontId::proportional(font_sz),
        text_col,
        text_area_w,
    );
    let min_h = if q.mode == GameMode::FillBlank {
        68.0
    } else {
        62.0
    };
    let q_h = (prompt_galley.size().y + 26.0).max(min_h).min(150.0);

    let (row_rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, q_h), egui::Sense::hover());
    let pill_rect = Rect::from_center_size(row_rect.center(), Vec2::new(q_w, q_h));
    ui.painter()
        .rect_filled(pill_rect, Rounding::same((q_h * 0.5).min(36.0)), Color32::WHITE);

    let text_clip = Rect::from_min_max(
        Pos2::new(pill_rect.left() + 22.0, pill_rect.top() + 6.0),
        Pos2::new(pill_rect.right() - 56.0, pill_rect.bottom() - 6.0),
    );
    let p_size = prompt_galley.size();
    let px = text_clip.center().x - p_size.x * 0.5;
    let py = text_clip.center().y - p_size.y * 0.5;
    ui.painter()
        .with_clip_rect(text_clip)
        .galley(Pos2::new(px, py), prompt_galley, text_col);

    let hint_btn_rect = Rect::from_center_size(
        Pos2::new(pill_rect.right() - 32.0, pill_rect.center().y),
        Vec2::new(46.0, 46.0),
    );
    let hint_resp = ui.interact(hint_btn_rect, egui::Id::new(hint_id), egui::Sense::click());
    let qcol = if hint_resp.hovered() || show_hint {
        Color32::from_rgb(19, 104, 206)
    } else {
        Color32::from_rgb(170, 173, 180)
    };
    ui.painter().text(
        hint_btn_rect.center(),
        Align2::CENTER_CENTER,
        "?",
        FontId::proportional(32.0),
        qcol,
    );
    let toggled = hint_resp
        .on_hover_text("Sansürlü ipucu göster (hasar/Elo yarıya iner)")
        .clicked();

    if show_hint {
        ui.add_space(6.0);
        let bw = (avail_w * 0.68).clamp(300.0, 780.0);
        let hint_col = Color32::from_rgb(28, 30, 38);
        let hint_galley = ui.painter().layout(
            q.hint_text.clone(),
            FontId::proportional(13.5),
            hint_col,
            (bw - 36.0).max(160.0),
        );
        let bh = (hint_galley.size().y + 18.0).clamp(38.0, 104.0);
        let (brow, _) = ui.allocate_exact_size(Vec2::new(avail_w, bh), egui::Sense::hover());
        let brect = Rect::from_center_size(brow.center(), Vec2::new(bw, bh));
        let tx = hint_btn_rect.center().x.min(brect.right() - 24.0);
        ui.painter().add(Shape::convex_polygon(
            vec![
                Pos2::new(tx - 9.0, brect.top() + 1.0),
                Pos2::new(tx + 9.0, brect.top() + 1.0),
                Pos2::new(tx, brect.top() - 10.0),
            ],
            Color32::WHITE,
            Stroke::NONE,
        ));
        ui.painter()
            .rect_filled(brect, Rounding::same((bh * 0.5).min(22.0)), Color32::WHITE);
        let h_size = hint_galley.size();
        ui.painter().with_clip_rect(brect.shrink(6.0)).galley(
            Pos2::new(brect.center().x - h_size.x * 0.5, brect.center().y - h_size.y * 0.5),
            hint_galley,
            hint_col,
        );
    } else {
        ui.add_space(8.0);
    }

    toggled
}

fn draw_answer_grid(
    ui: &mut egui::Ui,
    q: &Question,
    bottom_panel_h: f32,
    id_prefix: &str,
) -> Option<usize> {
    let (panel_rect, _) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), bottom_panel_h),
        egui::Sense::hover(),
    );
    ui.painter().rect_filled(
        panel_rect,
        Rounding::same(28.0),
        Color32::from_rgba_unmultiplied(255, 255, 255, 226),
    );

    let pad = 18.0;
    let gap = 16.0;
    let bw = ((panel_rect.width() - pad * 2.0 - gap) * 0.5).max(120.0);
    let bh = ((panel_rect.height() - pad * 2.0 - gap) * 0.5).max(56.0);

    let colors = [
        Color32::from_rgb(224, 34, 62),  // Kirmizi - Ucgen
        Color32::from_rgb(245, 174, 16), // Sari - Baklava
        Color32::from_rgb(19, 108, 210), // Mavi - Daire
        Color32::from_rgb(30, 146, 22),  // Yesil - Kare
    ];

    let mut clicked = None;
    for idx in 0..4 {
        let row = idx / 2;
        let col = idx % 2;
        let x = panel_rect.left() + pad + (col as f32) * (bw + gap);
        let y = panel_rect.top() + pad + (row as f32) * (bh + gap);
        let brect = Rect::from_min_size(Pos2::new(x, y), Vec2::new(bw, bh));
        let resp = ui.interact(
            brect,
            egui::Id::new(format!("{}{}", id_prefix, idx)),
            egui::Sense::click(),
        );

        let mut fill = colors[idx];
        let mut border = Stroke::NONE;
        if q.answered.is_some() || q.timed_out {
            if idx == q.correct_idx {
                fill = Color32::from_rgb(28, 168, 42);
                border = Stroke::new(5.0, Color32::WHITE);
            } else if q.answered == Some(idx) {
                fill = Color32::from_rgb(210, 28, 38);
                border = Stroke::new(4.0, Color32::from_rgb(60, 10, 10));
            } else {
                fill = Color32::from_rgba_unmultiplied(fill.r(), fill.g(), fill.b(), 105);
            }
        } else if resp.hovered() {
            fill = fill.gamma_multiply(1.08);
        }

        let rounding = Rounding::same((bh * 0.5).min(48.0));
        ui.painter().rect_filled(brect, rounding, fill);
        if border.width > 0.0 {
            ui.painter().rect_stroke(brect, rounding, border);
        }

        let r = (bh * 0.24).clamp(13.0, 23.0);
        let ic = Pos2::new(brect.left() + 26.0 + r, brect.center().y);
        match idx {
            0 => {
                ui.painter().add(Shape::convex_polygon(
                    vec![
                        Pos2::new(ic.x, ic.y - r),
                        Pos2::new(ic.x + r, ic.y + r * 0.85),
                        Pos2::new(ic.x - r, ic.y + r * 0.85),
                    ],
                    Color32::WHITE,
                    Stroke::NONE,
                ));
            }
            1 => {
                ui.painter().add(Shape::convex_polygon(
                    vec![
                        Pos2::new(ic.x, ic.y - r),
                        Pos2::new(ic.x + r, ic.y),
                        Pos2::new(ic.x, ic.y + r),
                        Pos2::new(ic.x - r, ic.y),
                    ],
                    Color32::WHITE,
                    Stroke::NONE,
                ));
            }
            2 => {
                ui.painter().circle_filled(ic, r * 0.92, Color32::WHITE);
            }
            _ => {
                ui.painter().rect_filled(
                    Rect::from_center_size(ic, Vec2::splat(r * 1.7)),
                    Rounding::same(3.0),
                    Color32::WHITE,
                );
            }
        }

        let opt_text = &q.options[idx];
        let text_left = ic.x + r + 14.0;
        let text_right = brect.right() - 18.0;
        let text_clip = Rect::from_min_max(
            Pos2::new(text_left, brect.top() + 6.0),
            Pos2::new(text_right.max(text_left + 40.0), brect.bottom() - 6.0),
        );
        let fs = if opt_text.chars().count() > 22 {
            17.0
        } else if opt_text.chars().count() > 15 {
            21.0
        } else if bh < 74.0 {
            22.0
        } else {
            27.0
        };
        let og = ui.painter().layout(
            opt_text.clone(),
            FontId::proportional(fs),
            Color32::WHITE,
            text_clip.width(),
        );
        let os = og.size();
        ui.painter().with_clip_rect(text_clip).galley(
            Pos2::new(
                text_clip.center().x - os.x * 0.5,
                text_clip.center().y - os.y * 0.5,
            ),
            og,
            Color32::WHITE,
        );

        if resp.clicked() {
            clicked = Some(idx);
        }
    }
    clicked
}

fn draw_crossed_swords(painter: &egui::Painter, center: Pos2, r: f32, color: Color32) {
    let st = Stroke::new(2.3, color);
    painter.line_segment(
        [
            Pos2::new(center.x - r, center.y + r),
            Pos2::new(center.x + r, center.y - r),
        ],
        st,
    );
    painter.line_segment(
        [
            Pos2::new(center.x - r, center.y - r),
            Pos2::new(center.x + r, center.y + r),
        ],
        st,
    );
    let h = Stroke::new(2.0, color);
    painter.line_segment(
        [
            Pos2::new(center.x - r * 0.8, center.y + r * 0.25),
            Pos2::new(center.x - r * 0.25, center.y + r * 0.8),
        ],
        h,
    );
    painter.line_segment(
        [
            Pos2::new(center.x + r * 0.25, center.y + r * 0.8),
            Pos2::new(center.x + r * 0.8, center.y + r * 0.25),
        ],
        h,
    );
}

fn draw_toggle_row(ui: &mut egui::Ui, label: &str, value: &mut bool) -> bool {
    let mut changed = false;
    let total_w = ui.available_width().max(220.0);
    let size = Vec2::new(60.0, 34.0);
    let row_h = 38.0;
    let (row_rect, _) = ui.allocate_exact_size(Vec2::new(total_w, row_h), egui::Sense::hover());

    // Sol tarafta sabit alan icinde sola yasli yazi
    let label_rect = Rect::from_min_max(
        row_rect.min,
        Pos2::new((row_rect.right() - size.x - 16.0).max(row_rect.left() + 100.0), row_rect.bottom()),
    );
    ui.allocate_ui_at_rect(label_rect, |ui| {
        ui.set_min_width(label_rect.width());
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(label)
                        .size(14.0)
                        .strong()
                        .color(Color32::from_rgb(16, 18, 22)),
                )
                .wrap(),
            );
        });
    });

    // Sag kenara tam yaslanmis ON/OFF switch
    let rect = Rect::from_center_size(
        Pos2::new(row_rect.right() - size.x * 0.5, row_rect.center().y),
        size,
    );
    let resp = ui.interact(
        rect,
        egui::Id::new(format!("toggle_{}", label)),
        egui::Sense::click(),
    );
    if resp.clicked() {
        *value = !*value;
        changed = true;
    }
    let bg = if *value {
        Color32::from_rgb(24, 214, 18)
    } else {
        Color32::from_rgb(190, 192, 198)
    };
    ui.painter().rect_filled(rect, Rounding::same(17.0), bg);
    let cx = if *value {
        rect.right() - 17.0
    } else {
        rect.left() + 17.0
    };
    ui.painter()
        .circle_filled(Pos2::new(cx, rect.center().y), 13.5, Color32::WHITE);
    changed
}

fn draw_faceit_ring(painter: &egui::Painter, center: Pos2, radius: f32, elo: i32) {
    let lvl = elo_to_level(elo);
    let progress = level_progress(elo);
    painter.circle_filled(center, radius, Color32::from_rgb(20, 22, 26));
    let track_r = radius - 3.5;
    painter.add(Shape::circle_stroke(
        center,
        track_r,
        Stroke::new(3.5_f32, Color32::from_rgb(56, 60, 68)),
    ));

    let ring_col = if elo >= 4000 {
        Color32::from_rgb(190, 72, 255)
    } else if lvl >= 9 {
        Color32::from_rgb(245, 58, 42)
    } else if lvl >= 4 {
        Color32::from_rgb(250, 198, 22)
    } else {
        Color32::from_rgb(225, 228, 235)
    };

    let segments = 24;
    let start_ang = -std::f32::consts::FRAC_PI_2;
    let span = std::f32::consts::TAU * progress;
    let pts: Vec<Pos2> = (0..=segments)
        .map(|k| {
            let a = start_ang + span * (k as f32 / segments as f32);
            Pos2::new(center.x + a.cos() * track_r, center.y + a.sin() * track_r)
        })
        .collect();
    painter.add(Shape::line(pts, Stroke::new(4.0_f32, ring_col)));

    let label = if elo >= 4000 {
        "9.5".to_string()
    } else {
        format!("{}", lvl)
    };
    painter.text(
        center,
        Align2::CENTER_CENTER,
        label,
        FontId::proportional((radius * 0.72).max(11.0)),
        ring_col,
    );
}

// ============================================================
// FIREBASE DUELLO REST ISLEMLERI (ureq 2.10, paylasilan Agent + ETag/If-Match)
// ============================================================

fn http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(6))
        .build()
}

fn http_get_json(agent: &ureq::Agent, url: &str, user_agent: Option<&str>) -> Result<Value, String> {
    let mut req = agent.get(url);
    if let Some(ua) = user_agent {
        req = req
            .set("User-Agent", ua)
            .set("Accept", "application/vnd.github+json");
    }
    let body = req
        .call()
        .map_err(|e| e.to_string())?
        .into_string()
        .map_err(|e| e.to_string())?;
    serde_json::from_str::<Value>(&body).map_err(|e| e.to_string())
}

fn http_get_json_etag(
    agent: &ureq::Agent,
    url: &str,
) -> Result<(Value, Option<String>), String> {
    let resp = agent
        .get(url)
        .set("X-Firebase-ETag", "true")
        .call()
        .map_err(|e| e.to_string())?;
    let etag = resp.header("ETag").map(|s| s.to_string());
    let body = resp.into_string().map_err(|e| e.to_string())?;
    let val = serde_json::from_str::<Value>(&body).map_err(|e| e.to_string())?;
    Ok((val, etag))
}

enum ConditionalPut {
    Ok,
    Conflict(Value, Option<String>),
}

fn http_put_if_match(
    agent: &ureq::Agent,
    url: &str,
    payload: &Value,
    etag: &str,
) -> Result<ConditionalPut, String> {
    let raw = serde_json::to_string(payload).map_err(|e| e.to_string())?;
    match agent
        .put(url)
        .set("Content-Type", "application/json")
        .set("If-Match", etag)
        .send_string(&raw)
    {
        Ok(_) => Ok(ConditionalPut::Ok),
        Err(ureq::Error::Status(412, resp)) => {
            let new_etag = resp.header("ETag").map(|s| s.to_string());
            let body = resp.into_string().map_err(|e| e.to_string())?;
            let val = serde_json::from_str::<Value>(&body).map_err(|e| e.to_string())?;
            Ok(ConditionalPut::Conflict(val, new_etag))
        }
        Err(e) => Err(e.to_string()),
    }
}

fn http_send_json(agent: &ureq::Agent, method: &str, url: &str, payload: &Value) -> Result<(), String> {
    let raw = serde_json::to_string(payload).map_err(|e| e.to_string())?;
    let req = if method == "PUT" {
        agent.put(url)
    } else {
        agent.request(method, url)
    };
    req.set("Content-Type", "application/json")
        .send_string(&raw)
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn valid_firebase_url(cfg: &FirebaseConfig) -> Option<String> {
    let u = cfg.database_url.trim().trim_end_matches('/');
    if (u.starts_with("https://") || u.starts_with("http://"))
        && !u.contains("YOUR_")
        && !u.contains("EXAMPLE")
    {
        Some(u.to_string())
    } else {
        None
    }
}

fn spawn_duel_list(agent: ureq::Agent, base_url: String) -> Receiver<Result<Vec<DuelLobby>, String>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let url = format!("{}/duel_lobbies.json", base_url);
        let res = http_get_json(&agent, &url, None).map(|val| {
            let mut lobbies = Vec::new();
            if let Some(map) = val.as_object() {
                for (k, v) in map {
                    if let Ok(mut lobby) = serde_json::from_value::<DuelLobby>(v.clone()) {
                        if lobby.lobby_id.is_empty() {
                            lobby.lobby_id = k.clone();
                        }
                        if lobby.max_hp <= 0 {
                            lobby.max_hp = DUEL_MAX_HP;
                        }
                        lobbies.push(lobby);
                    }
                }
            }
            lobbies
        });
        let _ = tx.send(res);
    });
    rx
}

fn spawn_duel_fetch(
    agent: ureq::Agent,
    base_url: String,
    lobby_id: String,
) -> Receiver<Result<Option<DuelLobby>, String>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let safe_id = sanitize_key(&lobby_id);
        let url = format!("{}/duel_lobbies/{}.json", base_url, safe_id);
        let res = http_get_json(&agent, &url, None).map(|val| {
            if val.is_null() {
                None
            } else {
                serde_json::from_value::<DuelLobby>(val).ok()
            }
        });
        let _ = tx.send(res);
    });
    rx
}

fn spawn_duel_create(
    agent: ureq::Agent,
    base_url: String,
    lobby: DuelLobby,
) -> Receiver<DuelActionResult> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let safe_id = sanitize_key(&lobby.lobby_id);
        let url = format!("{}/duel_lobbies/{}.json", base_url, safe_id);
        let payload = serde_json::to_value(&lobby).unwrap_or_else(|_| json!({}));
        let res = http_send_json(&agent, "PUT", &url, &payload).map(|_| lobby);
        let _ = tx.send(DuelActionResult::Created(res));
    });
    rx
}

fn spawn_duel_join(
    agent: ureq::Agent,
    base_url: String,
    lobby_id: String,
    guest_id: String,
    guest_name: String,
    guest_school: String,
    guest_elo: i32,
) -> Receiver<DuelActionResult> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let safe_id = sanitize_key(&lobby_id);
        let url = format!("{}/duel_lobbies/{}.json", base_url, safe_id);
        let res = (|| -> Result<DuelLobby, String> {
            let (mut val, mut etag) = http_get_json_etag(&agent, &url)?;
            for _attempt in 0..3 {
                let mut lobby = serde_json::from_value::<DuelLobby>(val)
                    .map_err(|_| "Lobi bulunamadı.".to_string())?;
                if lobby.status != "waiting" || !lobby.guest_id.is_empty() {
                    return Err("Bu lobi artık dolu veya kapandı.".to_string());
                }
                let now = unix_secs();
                lobby.guest_id = guest_id.clone();
                lobby.guest_name = guest_name.clone();
                lobby.guest_school = guest_school.clone();
                lobby.guest_elo = guest_elo;
                lobby.guest_hp = DUEL_MAX_HP;
                lobby.guest_streak = 0;
                lobby.status = "playing".to_string();
                lobby.last_action = format!("{} düelloya katıldı!", guest_name);
                lobby.updated_at = now;

                if let Some(ref tag) = etag {
                    let full_payload =
                        serde_json::to_value(&lobby).map_err(|e| e.to_string())?;
                    match http_put_if_match(&agent, &url, &full_payload, tag)? {
                        ConditionalPut::Ok => return Ok(lobby),
                        ConditionalPut::Conflict(new_val, new_etag) => {
                            val = new_val;
                            etag = new_etag;
                            continue;
                        }
                    }
                } else {
                    let patch = json!({
                        "guest_id": lobby.guest_id,
                        "guest_name": lobby.guest_name,
                        "guest_school": lobby.guest_school,
                        "guest_elo": lobby.guest_elo,
                        "guest_hp": DUEL_MAX_HP,
                        "guest_streak": 0,
                        "status": "playing",
                        "last_action": lobby.last_action,
                        "updated_at": now,
                    });
                    http_send_json(&agent, "PATCH", &url, &patch)?;
                    return Ok(lobby);
                }
            }
            Err("Lobiye katılım çakıştı, lütfen tekrar dene.".to_string())
        })();
        let _ = tx.send(DuelActionResult::Joined(res));
    });
    rx
}

#[allow(clippy::too_many_arguments)]
fn spawn_duel_hit(
    agent: ureq::Agent,
    base_url: String,
    lobby_id: String,
    am_host: bool,
    dmg_to_opp: i32,
    dmg_to_self: i32,
    my_streak: u32,
    action_msg: String,
    my_id: String,
    my_name: String,
) -> Receiver<DuelActionResult> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let safe_id = sanitize_key(&lobby_id);
        let url = format!("{}/duel_lobbies/{}.json", base_url, safe_id);
        let result = (|| -> Result<DuelLobby, String> {
            let (mut val, mut etag) = http_get_json_etag(&agent, &url)?;
            for _attempt in 0..3 {
                let mut lobby = serde_json::from_value::<DuelLobby>(val)
                    .map_err(|_| "Lobi verisi okunamadı.".to_string())?;
                if lobby.status == "finished" || lobby.status == "cancelled" {
                    return Ok(lobby);
                }

                let now = unix_secs();
                if am_host {
                    lobby.host_hp = (lobby.host_hp - dmg_to_self).max(0);
                    lobby.guest_hp = (lobby.guest_hp - dmg_to_opp).max(0);
                    lobby.host_streak = my_streak;
                } else {
                    lobby.guest_hp = (lobby.guest_hp - dmg_to_self).max(0);
                    lobby.host_hp = (lobby.host_hp - dmg_to_opp).max(0);
                    lobby.guest_streak = my_streak;
                }
                lobby.last_action = action_msg.clone();
                lobby.updated_at = now;

                if lobby.host_hp <= 0 || lobby.guest_hp <= 0 {
                    let opp_won = (am_host && lobby.host_hp <= 0)
                        || (!am_host && lobby.guest_hp <= 0);
                    let (winner_id, winner_name) = if opp_won {
                        if am_host {
                            (lobby.guest_id.clone(), lobby.guest_name.clone())
                        } else {
                            (lobby.host_id.clone(), lobby.host_name.clone())
                        }
                    } else {
                        (my_id.clone(), my_name.clone())
                    };
                    lobby.status = "finished".to_string();
                    lobby.winner_id = winner_id;
                    lobby.winner_name = winner_name;
                }

                if let Some(ref tag) = etag {
                    let full_payload =
                        serde_json::to_value(&lobby).map_err(|e| e.to_string())?;
                    match http_put_if_match(&agent, &url, &full_payload, tag)? {
                        ConditionalPut::Ok => return Ok(lobby),
                        ConditionalPut::Conflict(new_val, new_etag) => {
                            val = new_val;
                            etag = new_etag;
                            continue;
                        }
                    }
                } else {
                    let mut patch = json!({
                        "host_hp": lobby.host_hp,
                        "guest_hp": lobby.guest_hp,
                        "last_action": lobby.last_action,
                        "updated_at": now,
                    });
                    if am_host {
                        patch["host_streak"] = json!(my_streak);
                    } else {
                        patch["guest_streak"] = json!(my_streak);
                    }
                    if lobby.status == "finished" {
                        patch["status"] = json!("finished");
                        patch["winner_id"] = json!(lobby.winner_id);
                        patch["winner_name"] = json!(lobby.winner_name);
                    }
                    http_send_json(&agent, "PATCH", &url, &patch)?;
                    return Ok(lobby);
                }
            }
            Err("Eşzamanlı güncelleme çakıştı, bir sonraki kontrolde yenilenecek.".to_string())
        })();
        let _ = tx.send(DuelActionResult::Synced { lobby_id, result });
    });
    rx
}

fn spawn_duel_cancel(
    agent: ureq::Agent,
    base_url: String,
    lobby_id: String,
    my_name: String,
    forfeit: bool,
    opp_id: String,
    opp_name: String,
) -> Receiver<DuelActionResult> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let safe_id = sanitize_key(&lobby_id);
        let url = format!("{}/duel_lobbies/{}.json", base_url, safe_id);
        let now = unix_secs();
        let patch = if forfeit && !opp_id.is_empty() {
            json!({
                "status": "finished",
                "winner_id": opp_id,
                "winner_name": opp_name,
                "last_action": format!("{} düellodan ayrıldı.", my_name),
                "updated_at": now,
            })
        } else {
            json!({
                "status": "cancelled",
                "last_action": format!("{} lobiyi kapattı.", my_name),
                "updated_at": now,
            })
        };
        let res = http_send_json(&agent, "PATCH", &url, &patch)
            .map(|_| "Lobi kapatıldı.".to_string());
        let _ = tx.send(DuelActionResult::Cancelled(res));
    });
    rx
}

// ============================================================
// GUNCELLEME KONTROLU (GitHub Releases API)
// ============================================================

fn is_valid_github_repo(repo: &str) -> bool {
    let mut parts = repo.split('/');
    let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let ok_seg = |s: &str| {
        !s.is_empty()
            && !s.starts_with('.')
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    ok_seg(owner) && ok_seg(name)
}

fn spawn_update_check(
    agent: ureq::Agent,
    repo: String,
    current_ver: String,
) -> Receiver<UpdateCheckResult> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let api_url = format!("https://api.github.com/repos/{}/releases/latest", repo);
        let ua = format!("YDT80-Pardus/{}", current_ver);
        let msg = match http_get_json(&agent, &api_url, Some(&ua)) {
            Ok(val) => {
                let latest = val
                    .get("tag_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let html_url = val
                    .get("html_url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let deb_url = val
                    .get("assets")
                    .and_then(|a| a.as_array())
                    .and_then(|arr| {
                        arr.iter().find_map(|item| {
                            let name = item.get("name").and_then(|v| v.as_str())?;
                            if name.ends_with(".deb") {
                                item.get("browser_download_url")
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.to_string())
                            } else {
                                None
                            }
                        })
                    });
                if latest.is_empty() {
                    UpdateCheckResult::Error("Yayınlanmış sürüm bulunamadı.".to_string())
                } else if is_newer_version(&latest, &current_ver) {
                    UpdateCheckResult::Available {
                        current: current_ver,
                        latest,
                        url: if html_url.is_empty() {
                            format!("https://github.com/{}/releases", repo)
                        } else {
                            html_url
                        },
                        deb_url,
                    }
                } else {
                    UpdateCheckResult::UpToDate {
                        current: current_ver,
                        latest,
                    }
                }
            }
            Err(e) => UpdateCheckResult::Error(e),
        };
        let _ = tx.send(msg);
    });
    rx
}

fn parse_semver(s: &str) -> (u32, u32, u32) {
    let cleaned = s.trim().trim_start_matches('v').trim_start_matches('V');
    let mut parts = cleaned
        .split('.')
        .map(|p| p.chars().take_while(|c| c.is_ascii_digit()).collect::<String>())
        .map(|p| p.parse::<u32>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

fn is_newer_version(latest: &str, current: &str) -> bool {
    parse_semver(latest) > parse_semver(current)
}

fn open_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://"))
        || trimmed.contains(['\r', '\n', '"'])
    {
        return Err("Geçersiz bağlantı adresi engellendi.".to_string());
    }
    #[cfg(target_os = "linux")]
    {
        Command::new("xdg-open")
            .arg(trimmed)
            .spawn()
            .map_err(|e| format!("Tarayıcı açılamadı: {}", e))?;
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        Command::new("cmd")
            .args(["/C", "start", "", trimmed])
            .spawn()
            .map_err(|e| format!("Tarayıcı açılamadı: {}", e))?;
        Ok(())
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = trimmed;
        Err("Bu platformda bağlantı otomatik açılamıyor.".to_string())
    }
}

// ============================================================
// YEREL DOSYALAR: custom_words.json, duel_history.json, app_config.json
// ============================================================

fn app_data_dir() -> PathBuf {
    let base = dirs::data_local_dir()
        .or_else(dirs::config_dir)
        .unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("kelime-oyunu-pardus");
    let _ = fs::create_dir_all(&dir);
    dir
}

fn load_json_file<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> T {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<T>(&s).ok())
        .unwrap_or_default()
}

fn save_json_file<T: Serialize>(path: &Path, val: &T) {
    if let Err(e) = save_json_atomic(path, val) {
        eprintln!("[YDT 80⭐] Dosya yazma hatası ({}): {}", path.display(), e);
    }
}

fn load_custom_words() -> Vec<WordEntry> {
    load_json_file(&app_data_dir().join("custom_words.json"))
}

fn save_custom_words(words: &[WordEntry]) {
    save_json_file(&app_data_dir().join("custom_words.json"), &words);
}

fn load_duel_history() -> Vec<DuelHistoryEntry> {
    load_json_file(&app_data_dir().join("duel_history.json"))
}

fn save_duel_history(hist: &[DuelHistoryEntry]) {
    save_json_file(&app_data_dir().join("duel_history.json"), &hist);
}

fn load_local_config() -> AppLocalConfig {
    let mut cfg: AppLocalConfig = load_json_file(&app_data_dir().join("app_config.json"));
    if cfg.github_repo.trim().is_empty() {
        if let Some(asset_cfg) = resolve_asset_path("app_config.json") {
            let fallback: AppLocalConfig = load_json_file(&asset_cfg);
            if !fallback.github_repo.trim().is_empty() {
                cfg.github_repo = fallback.github_repo;
            }
        }
    }
    cfg
}

fn save_local_config(cfg: &AppLocalConfig) {
    save_json_file(&app_data_dir().join("app_config.json"), cfg);
}

fn read_txt_file_safe(path: &Path) -> Result<String, String> {
    let meta = fs::metadata(path).map_err(|e| format!("Dosyaya erişilemedi: {}", e))?;
    if !meta.is_file() {
        return Err("Seçilen yol bir dosya değil.".to_string());
    }
    if meta.len() > MAX_TXT_IMPORT_BYTES {
        return Err("Dosya çok büyük (en fazla 2 MB TXT içe aktarılabilir).".to_string());
    }
    fs::read_to_string(path).map_err(|e| {
        format!(
            "Dosya UTF-8 olarak okunamadı (UTF-8 kaydedip tekrar dene): {}",
            e
        )
    })
}

fn merge_word_lists(base: &[WordEntry], custom: &[WordEntry]) -> Vec<WordEntry> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(base.len() + custom.len());
    for w in custom.iter().chain(base.iter()) {
        let key = w.en.trim().to_lowercase();
        if !key.is_empty() && seen.insert(key) {
            out.push(w.clone());
        }
    }
    out
}

fn normalize_cefr(s: &str) -> String {
    match s.trim().to_ascii_uppercase().as_str() {
        "A1" => "A1".to_string(),
        "A2" => "A2".to_string(),
        "B1" => "B1".to_string(),
        "B2" => "B2".to_string(),
        "C1" => "C1".to_string(),
        "C2" => "C2".to_string(),
        _ => "B1".to_string(),
    }
}

fn cefr_to_level(cefr: &str) -> u8 {
    match cefr.trim().to_ascii_uppercase().as_str() {
        "A1" => 1,
        "A2" => 2,
        "B1" => 3,
        "B2" => 4,
        "C1" => 5,
        "C2" => 6,
        _ => 3,
    }
}

fn parse_words_from_txt(content: &str) -> Vec<WordEntry> {
    let mut out = Vec::new();
    let cleaned = content.trim_start_matches('\u{feff}');
    // Check if the user has selected a custom delimiter with at most 4 fields
    // (avoid splitting colons/dashes inside example sentences).
    for raw_line in cleaned.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        let parts: Vec<String> = if line.contains('\t') {
            line.splitn(4, '\t').map(|s| s.trim().to_string()).collect()
        } else if line.contains(';') {
            line.splitn(4, ';').map(|s| s.trim().to_string()).collect()
        } else if line.contains('|') {
            line.splitn(4, '|').map(|s| s.trim().to_string()).collect()
        } else if line.contains('=') {
            line.splitn(4, '=').map(|s| s.trim().to_string()).collect()
        } else if line.contains(" - ") {
            line.splitn(4, " - ")
                .map(|s| s.trim().to_string())
                .collect()
        } else if line.contains(':') {
            line.splitn(4, ':').map(|s| s.trim().to_string()).collect()
        } else {
            continue;
        };

        if parts.len() < 2 {
            continue;
        }
        let en = parts[0].trim().to_string();
        let tr = parts[1].trim().to_string();
        if en.is_empty() || tr.is_empty() {
            continue;
        }

        let mut example = format!("Let's learn the word {} in context.", en);
        let mut cefr = "B1".to_string();

        if parts.len() >= 3 && !parts[2].is_empty() {
            let p2_up = parts[2].to_ascii_uppercase();
            if matches!(p2_up.as_str(), "A1" | "A2" | "B1" | "B2" | "C1" | "C2") {
                cefr = p2_up;
            } else {
                example = parts[2].clone();
            }
        }
        if parts.len() >= 4 && !parts[3].is_empty() {
            cefr = normalize_cefr(&parts[3]);
        }

        out.push(WordEntry {
            en,
            tr,
            level: cefr_to_level(&cefr),
            cefr,
            example,
            source: "custom".to_string(), ..Default::default() });
    }
    out
}

fn pick_txt_file() -> Result<PathBuf, String> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(out) = Command::new("zenity")
            .args([
                "--file-selection",
                "--title=Kelime TXT Dosyası Seç",
                "--file-filter=Metin Dosyaları (*.txt) | *.txt",
            ])
            .output()
        {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !s.is_empty() {
                    return Ok(PathBuf::from(s));
                }
            }
            return Err("Dosya seçimi iptal edildi.".to_string());
        }
        if let Ok(out) = Command::new("kdialog")
            .args(["--getopenfilename", ".", "*.txt | Metin Dosyaları"])
            .output()
        {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !s.is_empty() {
                    return Ok(PathBuf::from(s));
                }
            }
        }
        Err("zenity/kdialog bulunamadı; dosya yolunu elle gir veya metni yapıştır.".to_string())
    }
    #[cfg(target_os = "windows")]
    {
        let script = "Add-Type -AssemblyName System.Windows.Forms; $f = New-Object System.Windows.Forms.OpenFileDialog; $f.Filter = 'Text Files (*.txt)|*.txt|All Files (*.*)|*.*'; if ($f.ShowDialog() -eq 'OK') { Write-Output $f.FileName }";
        let out = Command::new("powershell")
            .args(["-NoProfile", "-Command", script])
            .output()
            .map_err(|e| format!("Dosya penceresi açılamadı: {}", e))?;
        if !out.status.success() {
            return Err("Dosya seçimi başarısız oldu.".to_string());
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if s.is_empty() {
            Err("Dosya seçilmedi.".to_string())
        } else {
            Ok(PathBuf::from(s))
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        Err("Otomatik dosya seçici bu sistemde desteklenmiyor; yolu elle gir.".to_string())
    }
}

fn generate_anon_name() -> String {
    let code: u32 = rand::thread_rng().gen_range(1000..9999);
    format!("ANONİM-{}", code)
}

fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// Harici tarih kutuphanesi olmadan UTC+3 (Turkiye) tarih/saat bicimlendirici
fn format_timestamp_tr(ts: u64) -> String {
    let local = ts.saturating_add(3 * 3600);
    let secs_in_day = local % 86400;
    let hour = secs_in_day / 3600;
    let minute = (secs_in_day % 3600) / 60;
    let z = (local / 86400) as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{:02}.{:02}.{} {:02}:{:02}", d, m, year, hour, minute)
}

fn install_turkish_fonts(ctx: &egui::Context) {
    let mut candidates = Vec::new();
    if let Some(p) = resolve_asset_path("fonts/font.ttf") {
        candidates.push(p);
    }
    for sys in [
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
        "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf",
        "C:\\Windows\\Fonts\\segoeui.ttf",
        "C:\\Windows\\Fonts\\arial.ttf",
    ] {
        candidates.push(PathBuf::from(sys));
    }

    for path in candidates {
        if let Ok(bytes) = fs::read(&path) {
            let mut fonts = FontDefinitions::default();
            fonts
                .font_data
                .insert("tr_sans".to_owned(), FontData::from_owned(bytes));
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, "tr_sans".to_owned());
            fonts
                .families
                .entry(FontFamily::Monospace)
                .or_default()
                .push("tr_sans".to_owned());
            ctx.set_fonts(fonts);
            return;
        }
    }
}

fn load_window_icon() -> Option<std::sync::Arc<egui::IconData>> {
    for rel in ["icon.png", "badges/2026.png"] {
        if let Some(path) = resolve_asset_path(rel) {
            if let Ok(img) = image::open(&path) {
                let small = img.resize_exact(64, 64, image::imageops::FilterType::Triangle);
                let rgba = small.to_rgba8();
                return Some(std::sync::Arc::new(egui::IconData {
                    rgba: rgba.into_raw(),
                    width: 64,
                    height: 64,
                }));
            }
        }
    }
    None
}

fn is_morning_tr(unix_secs: u64) -> bool {
    let tr = unix_secs as i64 + 3 * 3600;
    let day_secs = tr.rem_euclid(86_400);
    let hour = day_secs / 3600;
    let minute = (day_secs % 3600) / 60;
    hour < 8 || (hour == 8 && minute < 30)
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let is_auto_launch = args.iter().any(|a| a == "--auto-launch");

    if is_auto_launch {
        let save = load_save();
        if !save.settings.auto_open_breaks {
            return Ok(());
        }
    }

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("YDT 80⭐")
        .with_app_id("kelime-oyunu")
        .with_inner_size([1280.0, 720.0])
        .with_min_inner_size([860.0, 540.0]);
    if let Some(icon) = load_window_icon() {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "YDT 80⭐",
        options,
        Box::new(|cc| Ok(Box::new(WordGameApp::new(cc)))),
    )
}
