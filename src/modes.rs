//! Yeni modlarin arayuzden bagimsiz, test edilebilir mantigi.
use crate::models::{short_tr, tr_upper, WordEntry};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const WEEKLY_QUESTIONS: usize = 20;
pub const MAX_SHIELDS: u8 = 3;
pub const SHIELD_EVERY: u8 = 5;
/// Haftalik sinav her tahtada ayni olsun diye yalnizca gomulu havuzdan uretilir.
const EMBEDDED_WORDS: &str = include_str!("../assets/words.json");

// ---------------- Deterministik PRNG ----------------

pub struct SplitMix64(pub u64);

impl SplitMix64 {
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n.max(1) as u64) as usize
    }
    pub fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            v.swap(i, self.below(i + 1));
        }
    }
}

fn fnv1a(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)
    })
}

// ---------------- ISO hafta (UTC+3) ----------------

fn civil_year(days: i64) -> i64 {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    yoe + era * 400 + i64::from(mp >= 10)
}

fn days_jan1(year: i64) -> i64 {
    let y = year - 1;
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + 306;
    era * 146_097 + doe - 719_468
}

/// Turkiye saatiyle ISO hafta anahtari: "2026-W53". Pazartesi 00:00'da yenilenir.
pub fn week_key(unix_secs: u64) -> String {
    let days = (unix_secs as i64 + 3 * 3600) / 86_400;
    let thursday = days - (days + 3).rem_euclid(7) + 3;
    let year = civil_year(thursday);
    let week = (thursday - days_jan1(year)) / 7 + 1;
    format!("{}-W{:02}", year, week)
}

/// Sonraki Pazartesi 00:00 (TR) icin kalan saniye.
pub fn secs_to_next_week(unix_secs: u64) -> u64 {
    let local = unix_secs + 3 * 3600;
    let weekday = (local / 86_400 + 3) % 7;
    (7 - weekday) * 86_400 - local % 86_400
}

// ---------------- Hazir soru ----------------

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub word: WordEntry,
    pub prompt: String,
    pub options: [String; 4],
    pub correct_idx: usize,
    pub hint: String,
}

/// Dogru + 3 benzersiz celdiriciden karistirilmis 4 sik kurar.
fn make_options(correct: String, wrong: &[String], rng: &mut SplitMix64) -> Option<([String; 4], usize)> {
    let mut opts = vec![correct.clone()];
    for w in wrong {
        if opts.len() < 4 && !opts.contains(w) {
            opts.push(w.clone());
        }
    }
    if opts.len() != 4 {
        return None;
    }
    rng.shuffle(&mut opts);
    let idx = opts.iter().position(|o| *o == correct)?;
    Some((opts.try_into().ok()?, idx))
}

pub fn embedded_words() -> Vec<WordEntry> {
    serde_json::from_str(EMBEDDED_WORDS).unwrap_or_default()
}

pub fn weekly_exam(key: &str) -> Vec<Item> {
    weekly_from(&embedded_words(), key)
}

fn weekly_from(words: &[WordEntry], key: &str) -> Vec<Item> {
    let mut pool: Vec<&WordEntry> = words.iter().filter(|w| !w.en.is_empty() && !w.tr.is_empty()).collect();
    pool.sort_by_key(|w| w.en.to_lowercase());
    pool.dedup_by_key(|w| w.en.to_lowercase());

    let mut rng = SplitMix64(fnv1a(key));
    let mut order: Vec<usize> = (0..pool.len()).collect();
    rng.shuffle(&mut order);

    let mut out = Vec::with_capacity(WEEKLY_QUESTIONS);
    for &i in &order {
        if out.len() == WEEKLY_QUESTIONS {
            break;
        }
        let w = pool[i];
        let to_tr = out.len() % 2 == 0;
        let show = |x: &WordEntry| {
            if to_tr {
                tr_upper(&short_tr(&x.tr))
            } else {
                x.en.to_ascii_uppercase()
            }
        };
        let mut others: Vec<usize> = (0..pool.len())
            .filter(|&j| j != i && pool[j].level.abs_diff(w.level) <= 2)
            .filter(|&j| short_tr(&pool[j].tr) != short_tr(&w.tr))
            .collect();
        rng.shuffle(&mut others);
        let wrong: Vec<String> = others.iter().take(12).map(|&j| show(pool[j])).collect();
        let Some((options, correct_idx)) = make_options(show(w), &wrong, &mut rng) else {
            continue;
        };
        out.push(Item {
            word: w.clone(),
            prompt: if to_tr {
                w.en.to_ascii_uppercase()
            } else {
                tr_upper(&short_tr(&w.tr))
            },
            options,
            correct_idx,
            hint: "Haftalık sınavda ipucu kapalıdır.".to_string(),
        });
    }
    out
}

// ---------------- Es anlamli modu ----------------

fn meaning_set(w: &WordEntry) -> HashSet<String> {
    std::iter::once(&w.en)
        .chain(w.synonyms.iter())
        .map(|s| s.trim().to_lowercase())
        .collect()
}

pub fn synonym_pool(words: &[WordEntry]) -> Vec<WordEntry> {
    let usable = |list: &[WordEntry]| -> Vec<WordEntry> {
        list.iter()
            .filter(|w| !w.synonyms.is_empty() && !w.pos.is_empty())
            .cloned()
            .collect()
    };
    let pool = usable(words);
    // Kullanicidaki eski words.json'da veri yoksa gomulu havuza dus
    if pool.len() >= 20 {
        pool
    } else {
        usable(&embedded_words())
    }
}

pub fn synonym_item(pool: &[WordEntry], target: &WordEntry, seed: u64) -> Option<Item> {
    let mut rng = SplitMix64(seed);
    let banned = meaning_set(target);
    let mut others: Vec<&WordEntry> = pool
        .iter()
        .filter(|w| w.pos == target.pos && meaning_set(w).is_disjoint(&banned))
        .filter(|w| short_tr(&w.tr) != short_tr(&target.tr))
        .collect();
    rng.shuffle(&mut others);
    // Yakin zorluktakiler once
    others.sort_by_key(|w| w.level.abs_diff(target.level) > 2);
    let wrong: Vec<String> = others
        .iter()
        .filter_map(|w| w.synonyms.first())
        .map(|s| s.to_ascii_uppercase())
        .collect();
    let correct = target.synonyms.first()?.to_ascii_uppercase();
    let (options, correct_idx) = make_options(correct, &wrong, &mut rng)?;
    Some(Item {
        word: target.clone(),
        prompt: format!("{}\n“{}”", target.en.to_ascii_uppercase(), target.example),
        options,
        correct_idx,
        hint: format!("Türkçe: {}", target.tr),
    })
}

// ---------------- Phrasal verb + edat ----------------

/// cumle | dogru | yanlis,yanlis,yanlis | kalip | Turkce
const PHRASALS: &str = include_str!("phrasals.txt");

pub struct Phrasal {
    pub sentence: &'static str,
    pub answer: &'static str,
    pub wrong: [&'static str; 3],
    pub pattern: &'static str,
    pub tr: &'static str,
}

pub fn phrasals() -> Vec<Phrasal> {
    PHRASALS
        .lines()
        .filter_map(|line| {
            let mut p = line.split('|');
            let sentence = p.next()?;
            let answer = p.next()?;
            let mut w = p.next()?.split(',');
            let wrong = [w.next()?, w.next()?, w.next()?];
            Some(Phrasal { sentence, answer, wrong, pattern: p.next()?, tr: p.next()? })
        })
        .collect()
}

pub fn phrasal_item(p: &Phrasal, seed: u64) -> Option<Item> {
    let mut rng = SplitMix64(seed);
    let wrong: Vec<String> = p.wrong.iter().map(|s| s.to_string()).collect();
    let (options, correct_idx) = make_options(p.answer.to_string(), &wrong, &mut rng)?;
    Some(Item {
        word: WordEntry {
            en: p.pattern.to_string(),
            tr: p.tr.to_string(),
            level: 6,
            cefr: "B2".to_string(),
            example: p.sentence.replace("____", p.answer),
            exam_tip: Some(format!("“{}” kalıbını bir bütün olarak öğren.", p.pattern)),
            ..Default::default()
        },
        prompt: p.sentence.to_string(),
        options,
        correct_idx,
        hint: format!("Anlam: {}", p.tr),
    })
}

// ---------------- Son Nefes ----------------

#[derive(Debug, Clone, Default)]
pub struct SuddenDeath {
    pub score: u32,
    pub shields: u8,
    pub progress: u8,
    pub over: bool,
}

#[derive(Debug, PartialEq)]
pub enum SdEvent {
    Correct,
    ShieldGained,
    ShieldBroken,
    GameOver,
    Ignored,
}

impl SuddenDeath {
    pub fn answer(&mut self, correct: bool) -> SdEvent {
        if self.over {
            return SdEvent::Ignored;
        }
        if correct {
            self.score = self.score.saturating_add(1);
            self.progress += 1;
            if self.progress >= SHIELD_EVERY {
                self.progress = 0;
                if self.shields < MAX_SHIELDS {
                    self.shields += 1;
                    return SdEvent::ShieldGained;
                }
            }
            SdEvent::Correct
        } else if self.shields > 0 {
            self.shields -= 1;
            self.progress = 0;
            SdEvent::ShieldBroken
        } else {
            self.over = true;
            SdEvent::GameOver
        }
    }
}

// ---------------- Haftalik siralama ----------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WeeklyRecord {
    pub player_id: String,
    pub name: String,
    pub school: String,
    pub correct: u8,
    pub time_ms: u32,
}

/// Bozuk kayitlari tek tek atlar; dogru sayisi azalan, sure artan siralar.
pub fn parse_weekly(map: serde_json::Map<String, serde_json::Value>) -> Vec<WeeklyRecord> {
    let mut list: Vec<WeeklyRecord> = map
        .into_iter()
        .filter_map(|(key, v)| {
            let mut r: WeeklyRecord = serde_json::from_value(v).ok()?;
            if r.player_id.is_empty() {
                r.player_id = key;
            }
            (r.correct as usize <= WEEKLY_QUESTIONS && r.time_ms > 0).then_some(r)
        })
        .collect();
    sort_weekly(&mut list);
    list
}

pub fn sort_weekly(list: &mut [WeeklyRecord]) {
    list.sort_by(|a, b| {
        b.correct
            .cmp(&a.correct)
            .then(a.time_ms.cmp(&b.time_ms))
            .then(a.player_id.cmp(&b.player_id))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::SaveData;

    #[test]
    fn weekly_is_deterministic() {
        let a = weekly_exam("2026-W53");
        assert_eq!(a.len(), WEEKLY_QUESTIONS);
        assert_eq!(a, weekly_exam("2026-W53"));
        assert_ne!(a, weekly_exam("2027-W01"));
        let mut reversed = embedded_words();
        reversed.reverse();
        assert_eq!(a, weekly_from(&reversed, "2026-W53"));
        // PRNG/hash degisirse tahtalar ayrisir: referans degeri sabitle
        assert_eq!(SplitMix64(0).next_u64(), 0xE220_A839_7B1D_CDAF);
    }

    #[test]
    fn week_boundary_is_monday_midnight_turkey() {
        // 2027-01-04 00:00 TR = 2027-01-03 21:00 UTC
        let monday = 1_799_010_000;
        assert_eq!(week_key(monday - 1), "2026-W53");
        assert_eq!(week_key(monday), "2027-W01");
        assert_eq!(secs_to_next_week(monday - 1), 1);
        assert_eq!(secs_to_next_week(monday), 7 * 86_400);
    }

    #[test]
    fn sudden_death_shields() {
        let mut s = SuddenDeath::default();
        for _ in 0..4 {
            assert_eq!(s.answer(true), SdEvent::Correct);
        }
        assert_eq!(s.answer(true), SdEvent::ShieldGained);
        s.answer(true);
        assert_eq!(s.answer(false), SdEvent::ShieldBroken);
        assert_eq!((s.shields, s.progress, s.over), (0, 0, false));
        assert_eq!(s.answer(false), SdEvent::GameOver);
        assert_eq!(s.answer(true), SdEvent::Ignored);
        assert_eq!(s.score, 6);
        let mut m = SuddenDeath::default();
        (0..40).for_each(|_| {
            m.answer(true);
        });
        assert_eq!(m.shields, MAX_SHIELDS);
    }

    #[test]
    fn synonym_distractors_never_overlap() {
        let pool = synonym_pool(&embedded_words());
        for target in &pool {
            for seed in 0..20 {
                let item = synonym_item(&pool, target, seed).expect("4 sik");
                for (i, o) in item.options.iter().enumerate() {
                    let is_syn = meaning_set(target).contains(&o.to_lowercase());
                    assert_eq!(is_syn, i == item.correct_idx, "{} -> {}", target.en, o);
                }
            }
        }
    }

    #[test]
    fn phrasals_have_four_unique_options_one_correct() {
        let all = phrasals();
        assert!(all.len() >= 50);
        assert_eq!(all.len(), PHRASALS.lines().count());
        for p in &all {
            assert_eq!(p.sentence.matches("____").count(), 1, "{}", p.sentence);
            let item = phrasal_item(p, 7).expect(p.sentence);
            assert_eq!(item.options.iter().collect::<HashSet<_>>().len(), 4);
            assert_eq!(item.options.iter().filter(|o| *o == p.answer).count(), 1);
            assert_eq!(item.options[item.correct_idx], p.answer);
        }
    }

    #[test]
    fn old_files_load_without_new_fields() {
        let s: SaveData = serde_json::from_str(
            r#"{"elo":1777,"selected_badge":"TimedMode","settings":{"notifications":false,"game_mode":"FillBlank"}}"#,
        )
        .expect("eski save.json");
        assert_eq!(s.elo, 1777);
        assert_eq!(s.sudden_death_best_score, 0);
        assert!(s.last_weekly_submitted_key.is_none());
        assert!(s.settings.show_post_question_detail && !s.settings.bottom_layout_mode);
        let w: Vec<WordEntry> =
            serde_json::from_str(r#"[{"en":"a","tr":"b","level":1}]"#).expect("eski words.json");
        assert!(w[0].synonyms.is_empty() && w[0].exam_tip.is_none());
    }

    #[test]
    fn weekly_ranking_skips_broken_rows() {
        let v = serde_json::json!({
            "a": {"correct": 18, "time_ms": 90000}, "b": {"correct": 18, "time_ms": 80000},
            "c": {"correct": 20, "time_ms": 200000}, "bad": "x", "cheat": {"correct": 99, "time_ms": 1}
        });
        let ids: Vec<String> = parse_weekly(v.as_object().cloned().unwrap_or_default())
            .into_iter()
            .map(|r| r.player_id)
            .collect();
        assert_eq!(ids, ["c", "b", "a"]);
    }
}
