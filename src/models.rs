use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WordEntry {
    pub en: String,
    pub tr: String,
    pub level: u8,
    pub cefr: String,
    pub example: String,
    pub source: String,
    #[serde(default)]
    pub pos: String,
    #[serde(default)]
    pub synonyms: Vec<String>,
    #[serde(default)]
    pub antonyms: Vec<String>,
    #[serde(default)]
    pub exam_tip: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GameMode {
    Mixed,
    EngToTr,
    TrToEng,
    FillBlank,
    Timed,
}

impl GameMode {
    pub fn label(self) -> &'static str {
        match self {
            GameMode::Mixed => "KARIŞIK",
            GameMode::EngToTr => "ENG → TR",
            GameMode::TrToEng => "TR → ENG",
            GameMode::FillBlank => "BOŞLUK",
            GameMode::Timed => "SÜREYE KARŞI",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BadgeId {
    Schooler,
    Season7,
    Season1,
    Season4,
    Badge2026,
    TimedMode,
    Questions1000,
    ClutchUstasi,
    CiziksizZafer,
    BotAvcisi,
    ArenaSerisi,
    EightyOfEighty,
    AlevAldi,
    SafYetenek,
    BaglamUstasi,
    HataAvcisi,
    KendiMufredati,
    AkademikZihin,
    SonSaniyeKurtarisi,
    Sabahci,
}

impl BadgeId {
    pub const ALL: [BadgeId; 20] = [
        BadgeId::Schooler,
        BadgeId::Season7,
        BadgeId::Season1,
        BadgeId::Season4,
        BadgeId::Badge2026,
        BadgeId::TimedMode,
        BadgeId::Questions1000,
        BadgeId::ClutchUstasi,
        BadgeId::CiziksizZafer,
        BadgeId::BotAvcisi,
        BadgeId::ArenaSerisi,
        BadgeId::EightyOfEighty,
        BadgeId::AlevAldi,
        BadgeId::SafYetenek,
        BadgeId::BaglamUstasi,
        BadgeId::HataAvcisi,
        BadgeId::KendiMufredati,
        BadgeId::AkademikZihin,
        BadgeId::SonSaniyeKurtarisi,
        BadgeId::Sabahci,
    ];

    pub fn filename(self) -> &'static str {
        match self {
            BadgeId::Schooler => "schooler.png",
            BadgeId::Season7 => "sezon_7.png",
            BadgeId::Season1 => "sezon_1.png",
            BadgeId::Season4 => "sezon_4.png",
            BadgeId::Badge2026 => "2026.png",
            BadgeId::TimedMode => "sureye_karsi.png",
            BadgeId::Questions1000 => "1000_soru.png",
            BadgeId::ClutchUstasi => "Clutch Ustası.png",
            BadgeId::CiziksizZafer => "Çiziksiz Zafer.png",
            BadgeId::BotAvcisi => "Bot Avcısı.png",
            BadgeId::ArenaSerisi => "Arena Serisi.png",
            BadgeId::EightyOfEighty => "80'de 80.png",
            BadgeId::AlevAldi => "Alev Aldı.png",
            BadgeId::SafYetenek => "Saf Yetenek.png",
            BadgeId::BaglamUstasi => "Bağlam Ustası.png",
            BadgeId::HataAvcisi => "Hata Avcısı.png",
            BadgeId::KendiMufredati => "Kendi Müfredatı.png",
            BadgeId::AkademikZihin => "Akademik Zihin.png",
            BadgeId::SonSaniyeKurtarisi => "Son Saniye Kurtarışı.png",
            BadgeId::Sabahci => "Sabahçı.png",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            BadgeId::Schooler => "SCHOOLER",
            BadgeId::Season7 => "SEZON 7.Sİ",
            BadgeId::Season1 => "SEZON 1.Sİ",
            BadgeId::Season4 => "SEZON 4.SÜ",
            BadgeId::Badge2026 => "2026",
            BadgeId::TimedMode => "SÜREYE KARŞI",
            BadgeId::Questions1000 => "1.000 SORU",
            BadgeId::ClutchUstasi => "CLUTCH USTASI",
            BadgeId::CiziksizZafer => "ÇİZİKSİZ ZAFER",
            BadgeId::BotAvcisi => "BOT AVCISI",
            BadgeId::ArenaSerisi => "ARENA SERİSİ",
            BadgeId::EightyOfEighty => "80'DE 80",
            BadgeId::AlevAldi => "ALEV ALDI",
            BadgeId::SafYetenek => "SAF YETENEK",
            BadgeId::BaglamUstasi => "BAĞLAM USTASI",
            BadgeId::HataAvcisi => "HATA AVCISI",
            BadgeId::KendiMufredati => "KENDİ MÜFREDATI",
            BadgeId::AkademikZihin => "AKADEMİK ZİHİN",
            BadgeId::SonSaniyeKurtarisi => "SON SANİYE",
            BadgeId::Sabahci => "SABAHÇI",
        }
    }

    pub fn requirement(self) -> &'static str {
        match self {
            BadgeId::Schooler => "3. seviye ve altına düşenlere verilir.",
            BadgeId::Season7 => "Sıralamada ilk 7'ye girenlere verilir.",
            BadgeId::Season1 => "Sıralamada 1. olana verilir.",
            BadgeId::Season4 => "Sıralamada ilk 4'e girenlere verilir.",
            BadgeId::Badge2026 => "2026 sezonundaki herkese açık.",
            BadgeId::TimedMode => "Süreye Karşı modunda 10 doğru veya 5 seri yap.",
            BadgeId::Questions1000 => "Toplam 1.000 soru çözenlere verilir.",
            BadgeId::ClutchUstasi => "150 HP altındayken geri dönüp düello kazan.",
            BadgeId::CiziksizZafer => "Hiç yanlış yapmadan 1000 HP tam canla düello kazan.",
            BadgeId::BotAvcisi => "Hızlı Pratik modunda botu art arda 5 kez yen.",
            BadgeId::ArenaSerisi => "Çevrimiçi düellolarda 3 maçlık galibiyet serisi yakala.",
            BadgeId::EightyOfEighty => "4000+ Elo barajını aş.",
            BadgeId::AlevAldi => "Üst üste 20 doğru cevap ver.",
            BadgeId::SafYetenek => "Hiç ipucu açmadan tek oturumda 20 doğru ver.",
            BadgeId::BaglamUstasi => "Boşluk doldurma modunda toplam 100 doğru yap.",
            BadgeId::HataAvcisi => "Önceden yanlış yaptığın 50 farklı kelimeyi doğru bil.",
            BadgeId::KendiMufredati => "Özel liste içe aktar veya en az 25 kelime ekle.",
            BadgeId::AkademikZihin => "C1/C2 seviyesinde toplam 50 doğru yap.",
            BadgeId::SonSaniyeKurtarisi => "Kapanma sayacı son 15 sn'deyken DEVAM ET'e bas.",
            BadgeId::Sabahci => "Saat 08:30'dan önce toplam 10 soru çöz.",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            BadgeId::Schooler => "schooler",
            BadgeId::Season7 => "season_7",
            BadgeId::Season1 => "season_1",
            BadgeId::Season4 => "season_4",
            BadgeId::Badge2026 => "2026",
            BadgeId::TimedMode => "timed",
            BadgeId::Questions1000 => "1000_soru",
            BadgeId::ClutchUstasi => "clutch_ustasi",
            BadgeId::CiziksizZafer => "ciziksiz_zafer",
            BadgeId::BotAvcisi => "bot_avcisi",
            BadgeId::ArenaSerisi => "arena_serisi",
            BadgeId::EightyOfEighty => "80de_80",
            BadgeId::AlevAldi => "alev_aldi",
            BadgeId::SafYetenek => "saf_yetenek",
            BadgeId::BaglamUstasi => "baglam_ustasi",
            BadgeId::HataAvcisi => "hata_avcisi",
            BadgeId::KendiMufredati => "kendi_mufredati",
            BadgeId::AkademikZihin => "akademik_zihin",
            BadgeId::SonSaniyeKurtarisi => "son_saniye_kurtarisi",
            BadgeId::Sabahci => "sabahci",
        }
    }

    pub fn from_key(key: &str) -> BadgeId {
        match key.trim().to_ascii_lowercase().as_str() {
            "schooler" => BadgeId::Schooler,
            "season_7" | "sezon_7" => BadgeId::Season7,
            "season_1" | "sezon_1" => BadgeId::Season1,
            "season_4" | "sezon_4" => BadgeId::Season4,
            "timed" | "sureye_karsi" => BadgeId::TimedMode,
            "1000_soru" | "questions_1000" => BadgeId::Questions1000,
            "clutch_ustasi" => BadgeId::ClutchUstasi,
            "ciziksiz_zafer" => BadgeId::CiziksizZafer,
            "bot_avcisi" => BadgeId::BotAvcisi,
            "arena_serisi" => BadgeId::ArenaSerisi,
            "80de_80" => BadgeId::EightyOfEighty,
            "alev_aldi" => BadgeId::AlevAldi,
            "saf_yetenek" => BadgeId::SafYetenek,
            "baglam_ustasi" => BadgeId::BaglamUstasi,
            "hata_avcisi" => BadgeId::HataAvcisi,
            "kendi_mufredati" => BadgeId::KendiMufredati,
            "akademik_zihin" => BadgeId::AkademikZihin,
            "son_saniye_kurtarisi" => BadgeId::SonSaniyeKurtarisi,
            "sabahci" => BadgeId::Sabahci,
            _ => BadgeId::Badge2026,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WordStats {
    pub seen: u32,
    pub correct: u32,
    pub wrong: u32,
    pub weight: f32,
}

impl Default for WordStats {
    fn default() -> Self {
        Self {
            seen: 0,
            correct: 0,
            wrong: 0,
            weight: 1.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub notifications: bool,
    pub auto_open_breaks: bool,
    pub auto_close_idle: bool,
    pub fullscreen: bool,
    pub break_times: String,
    pub game_mode: GameMode,
    #[serde(default)]
    pub bottom_layout_mode: bool,
    #[serde(default = "default_true")]
    pub show_post_question_detail: bool,
}

fn default_true() -> bool {
    true
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            notifications: true,
            auto_open_breaks: true,
            auto_close_idle: true,
            fullscreen: false,
            break_times: "09:10, 10:00, 10:50, 11:40, 12:30, 14:00, 14:50".to_string(),
            game_mode: GameMode::Mixed,
            bottom_layout_mode: false,
            show_post_question_detail: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SaveData {
    pub player_id: String,
    pub name: String,
    pub birth_date: String,
    pub school: String,
    pub onboarded: bool,
    pub elo: i32,
    pub peak_elo: i32,
    pub lowest_level: u8,
    pub total_answered: u64,
    pub total_correct: u64,
    pub total_wrong: u64,
    pub total_play_seconds: u64,
    pub streak: u32,
    pub best_streak: u32,
    pub wrong_streak: u32,
    pub timed_correct: u32,
    pub timed_best_streak: u32,
    pub last_known_rank: Option<usize>,
    pub selected_badge: BadgeId,
    pub unlocked_badges: Vec<BadgeId>,
    pub word_stats: HashMap<String, WordStats>,
    pub settings: AppSettings,
    #[serde(default)]
    pub sudden_death_best_score: u32,
    /// Resmi deneme basladigi an kilitlenir (kapatip yeniden deneme olmasin)
    #[serde(default)]
    pub weekly_attempt_key: Option<String>,
    #[serde(default)]
    pub last_weekly_submitted_key: Option<String>,
    #[serde(default)]
    pub weekly_correct: u8,
    #[serde(default)]
    pub weekly_time_ms: u32,
    // 13 yeni basarim takip alanlari
    #[serde(default)]
    pub bot_win_streak: u32,
    #[serde(default)]
    pub online_duel_win_streak: u32,
    #[serde(default)]
    pub fill_blank_correct: u32,
    #[serde(default)]
    pub academic_correct: u32,
    #[serde(default)]
    pub morning_answered: u32,
    #[serde(default)]
    pub saved_last_second: bool,
    #[serde(default)]
    pub imported_custom_list: bool,
    #[serde(default)]
    pub custom_words_count: u32,
    #[serde(default)]
    pub clutch_won: bool,
    #[serde(default)]
    pub flawless_duel_won: bool,
    #[serde(default)]
    pub pure_talent_unlocked: bool,
    // TUBITAK 2204-A enerji tasarrufu takibi (08:15 - 15:50)
    #[serde(default)]
    pub energy_last_shutdown_unix: u64,
    #[serde(default)]
    pub energy_last_shutdown_by_app: bool,
    #[serde(default)]
    pub energy_saved_secs_total: u64,
    #[serde(default)]
    pub energy_saved_secs_today: u64,
    #[serde(default)]
    pub energy_today_date_tr: String,
    #[serde(default)]
    pub energy_auto_shutdown_count: u32,
}

impl Default for SaveData {
    fn default() -> Self {
        let now_ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(2026);
        Self {
            player_id: format!("p_{:x}", now_ns),
            name: "OYUNCU".to_string(),
            birth_date: String::new(),
            school: String::new(),
            onboarded: false,
            elo: 1000,
            peak_elo: 1000,
            lowest_level: 4,
            total_answered: 0,
            total_correct: 0,
            total_wrong: 0,
            total_play_seconds: 0,
            streak: 0,
            best_streak: 0,
            wrong_streak: 0,
            timed_correct: 0,
            timed_best_streak: 0,
            last_known_rank: None,
            selected_badge: BadgeId::Badge2026,
            unlocked_badges: vec![BadgeId::Badge2026],
            word_stats: HashMap::new(),
            settings: AppSettings::default(),
            sudden_death_best_score: 0,
            weekly_attempt_key: None,
            last_weekly_submitted_key: None,
            weekly_correct: 0,
            weekly_time_ms: 0,
            bot_win_streak: 0,
            online_duel_win_streak: 0,
            fill_blank_correct: 0,
            academic_correct: 0,
            morning_answered: 0,
            saved_last_second: false,
            imported_custom_list: false,
            custom_words_count: 0,
            clutch_won: false,
            flawless_duel_won: false,
            pure_talent_unlocked: false,
            energy_last_shutdown_unix: 0,
            energy_last_shutdown_by_app: false,
            energy_saved_secs_total: 0,
            energy_saved_secs_today: 0,
            energy_today_date_tr: String::new(),
            energy_auto_shutdown_count: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct FirebaseConfig {
    pub database_url: String,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PlayerRecord {
    pub player_id: String,
    pub name: String,
    pub school: String,
    pub elo: i32,
    pub peak_elo: i32,
    pub total_answered: u64,
    pub total_correct: u64,
    pub selected_badge: String,
}

#[derive(Debug, Clone)]
pub struct SchoolRanking {
    pub school: String,
    pub players: usize,
    pub avg_elo: i32,
    pub top_elo: i32,
    pub total_answered: u64,
}

pub fn config_dir() -> PathBuf {
    let base = dirs::config_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("kelime-oyunu")
}

pub fn save_path() -> PathBuf {
    config_dir().join("save.json")
}

pub fn save_json_atomic<T: Serialize>(path: &Path, data: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Klasör oluşturulamadı: {}", e))?;
    }
    let json = serde_json::to_string_pretty(data)
        .map_err(|e| format!("JSON oluşturulamadı: {}", e))?;

    let tmp_name = format!(
        "{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("data.json")
    );
    let tmp_path = path.with_file_name(tmp_name);
    {
        let mut file =
            fs::File::create(&tmp_path).map_err(|e| format!("Geçici dosya açılamadı: {}", e))?;
        file.write_all(json.as_bytes())
            .map_err(|e| format!("Geçici dosyaya yazılamadı: {}", e))?;
        let _ = file.sync_all();
    }
    if let Err(e) = fs::rename(&tmp_path, path) {
        // Fallback: hedef uzerine yaz (ornegin Windows/farkli dosya sistemi edge-case)
        let write_res = fs::write(path, json.as_bytes());
        let _ = fs::remove_file(&tmp_path);
        write_res.map_err(|we| format!("Dosya kaydedilemedi ({} / {})", e, we))?;
    }
    Ok(())
}

pub fn load_save() -> SaveData {
    let path = save_path();
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(mut data) = serde_json::from_str::<SaveData>(&raw) {
            if !data.unlocked_badges.contains(&BadgeId::Badge2026) {
                data.unlocked_badges.push(BadgeId::Badge2026);
            }
            if data.player_id.trim().is_empty() {
                data.player_id = SaveData::default().player_id;
            }
            if data.elo < 100 {
                data.elo = 100;
            }
            if data.peak_elo < data.elo {
                data.peak_elo = data.elo;
            }
            for ws in data.word_stats.values_mut() {
                if !ws.weight.is_finite() {
                    ws.weight = 1.0;
                } else {
                    ws.weight = ws.weight.clamp(0.2, 8.0);
                }
            }
            if !data.unlocked_badges.contains(&data.selected_badge) {
                data.selected_badge = BadgeId::Badge2026;
            }
            return data;
        }
    }
    SaveData::default()
}

pub fn save_to_disk(data: &SaveData) {
    let path = save_path();
    if let Err(e) = save_json_atomic(&path, data) {
        eprintln!("[YDT 80⭐] Kayıt hatası ({}): {}", path.display(), e);
    }
}

pub fn resolve_asset_path(rel: &str) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    candidates.push(config_dir().join("assets").join(rel));
    candidates.push(PathBuf::from("assets").join(rel));
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("assets").join(rel));
        }
    }
    candidates.push(PathBuf::from("/usr/share/kelime-oyunu/assets").join(rel));

    candidates.into_iter().find(|p| p.exists())
}

pub fn load_words() -> Vec<WordEntry> {
    if let Some(path) = resolve_asset_path("words.json") {
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(words) = serde_json::from_str::<Vec<WordEntry>>(&raw) {
                let valid = sanitize_word_list(words);
                if valid.len() >= 10 {
                    return valid;
                }
            }
        }
    }
    // Embedded fallback so even a standalone copied binary has the full pool
    let embedded = include_str!("../assets/words.json");
    serde_json::from_str::<Vec<WordEntry>>(embedded)
        .map(sanitize_word_list)
        .unwrap_or_default()
}

fn sanitize_word_list(words: Vec<WordEntry>) -> Vec<WordEntry> {
    words
        .into_iter()
        .filter(|w| !w.en.trim().is_empty() && !w.tr.trim().is_empty())
        .map(|mut w| {
            w.en = w.en.trim().to_string();
            w.tr = w.tr.trim().to_string();
            w.level = w.level.clamp(1, 10);
            if w.cefr.trim().is_empty() {
                w.cefr = "B1".to_string();
            }
            w
        })
        .collect()
}

pub fn load_firebase_config() -> FirebaseConfig {
    let cfg_override = config_dir().join("firebase_config.json");
    if let Ok(raw) = fs::read_to_string(&cfg_override) {
        if let Ok(cfg) = serde_json::from_str::<FirebaseConfig>(&raw) {
            return cfg;
        }
    }
    if let Some(path) = resolve_asset_path("firebase_config.json") {
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(cfg) = serde_json::from_str::<FirebaseConfig>(&raw) {
                return cfg;
            }
        }
    }
    FirebaseConfig::default()
}

pub fn tr_upper(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for ch in s.chars() {
        match ch {
            'i' => out.push('İ'),
            'ı' => out.push('I'),
            'ğ' => out.push('Ğ'),
            'ü' => out.push('Ü'),
            'ş' => out.push('Ş'),
            'ö' => out.push('Ö'),
            'ç' => out.push('Ç'),
            _ => out.extend(ch.to_uppercase()),
        }
    }
    out
}

pub fn short_tr(meaning: &str) -> String {
    let first = meaning.split([';', ',']).next().unwrap_or(meaning).trim();
    if first.chars().count() > 26 {
        let mut s: String = first.chars().take(24).collect();
        s.push('…');
        s
    } else {
        first.to_string()
    }
}
