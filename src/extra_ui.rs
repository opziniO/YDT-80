//! Oyun ekrani, yeni 4 mod, detay karti ve haftalik siralama arayuzu.
use super::*;
use crate::modes::{self, Item, SdEvent, SuddenDeath, WeeklyRecord, WEEKLY_QUESTIONS};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExtraMode {
    Synonym,
    Phrasal,
    SuddenDeath,
    Weekly,
}

impl ExtraMode {
    const ALL: [ExtraMode; 4] = [Self::Synonym, Self::Phrasal, Self::SuddenDeath, Self::Weekly];

    fn label(self) -> &'static str {
        match self {
            Self::Synonym => "EŞ ANLAM",
            Self::Phrasal => "PHRASAL & EDAT",
            Self::SuddenDeath => "SON NEFES",
            Self::Weekly => "HAFTALIK SINAV",
        }
    }
}

pub(crate) struct ExtraState {
    mode: ExtraMode,
    sd: SuddenDeath,
    exam: Vec<Item>,
    exam_key: String,
    idx: usize,
    correct: u8,
    time_ms: u32,
    official: bool,
    notice: String,
    last: usize,
}

pub(crate) struct WeeklySync {
    rows: Vec<WeeklyRecord>,
    status: String,
}

const RED: Color32 = Color32::from_rgb(220, 48, 56);
const GREEN: Color32 = Color32::from_rgb(28, 152, 58);
const INK: Color32 = Color32::from_rgb(16, 18, 22);

fn big_button(ui: &mut egui::Ui, text: &str, fill: Color32) -> bool {
    ui.add(
        egui::Button::new(egui::RichText::new(text).size(19.0).strong().color(Color32::WHITE))
            .fill(fill)
            .rounding(Rounding::same(18.0))
            .min_size(Vec2::new(210.0, 56.0)),
    )
    .clicked()
}

fn chip(ui: &mut egui::Ui, text: &str, active: bool) -> bool {
    let fill = if active {
        Color32::from_rgb(245, 196, 26)
    } else {
        Color32::from_rgba_unmultiplied(255, 255, 255, 220)
    };
    ui.add(
        egui::Button::new(egui::RichText::new(text).size(13.0).strong().color(INK))
            .fill(fill)
            .rounding(Rounding::same(16.0))
            .min_size(Vec2::new(0.0, 34.0)),
    )
    .clicked()
}

fn white_card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::none()
        .fill(Color32::from_rgba_unmultiplied(255, 255, 255, 246))
        .rounding(Rounding::same(24.0))
        .inner_margin(egui::Margin::symmetric(24.0, 16.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
}

fn line(ui: &mut egui::Ui, text: impl Into<String>, size: f32) {
    ui.add(egui::Label::new(egui::RichText::new(text).size(size).color(INK)).wrap());
}

fn fmt_time(ms: u32) -> String {
    format!("{:.1} sn", ms as f32 / 1000.0)
}

fn renewal_text() -> String {
    let s = modes::secs_to_next_week(unix_secs());
    format!(
        "Yeni sınav: Pazartesi 00:00 ({} gün {} saat {} dk kaldı)",
        s / 86_400,
        s % 86_400 / 3600,
        s % 3600 / 60
    )
}

fn to_question(item: Item, mode: GameMode) -> Question {
    Question {
        word: item.word,
        mode,
        prompt: item.prompt,
        options: item.options,
        correct_idx: item.correct_idx,
        hint_text: item.hint,
        used_hint: false,
        answered: None,
        elo_delta: 0,
        asked_at: Instant::now(),
        time_limit: None,
        timed_out: false,
    }
}

impl WordGameApp {
    pub(crate) fn schedule_next(&mut self, correct: bool) {
        // Detay karti aciksa "Devam Et" beklenir
        self.next_q_timer = (!self.save.settings.show_post_question_detail)
            .then(|| Instant::now() + Duration::from_millis(if correct { 950 } else { 1900 }));
    }

    fn select_classic(&mut self, mode: GameMode) {
        self.mode_menu_open = false;
        if self.extra.is_some() || self.save.settings.game_mode != mode {
            self.extra = None;
            self.save.settings.game_mode = mode;
            self.save_now();
            self.generate_next_question();
        }
    }

    fn start_extra(&mut self, mode: ExtraMode) {
        self.mode_menu_open = false;
        self.extra = Some(ExtraState {
            mode,
            sd: SuddenDeath::default(),
            exam: Vec::new(),
            exam_key: String::new(),
            idx: 0,
            correct: 0,
            time_ms: 0,
            official: false,
            notice: String::new(),
            last: usize::MAX,
        });
        self.current_q = None;
        self.next_q_timer = None;
        self.show_hint = false;
        if mode != ExtraMode::Weekly {
            self.next_extra_question();
        }
    }

    fn start_weekly(&mut self) {
        let key = modes::week_key(unix_secs());
        let used = [&self.save.weekly_attempt_key, &self.save.last_weekly_submitted_key]
            .iter()
            .any(|k| k.as_deref() == Some(key.as_str()));
        let Some(ex) = self.extra.as_mut() else {
            return;
        };
        ex.exam = modes::weekly_exam(&key);
        ex.exam_key = key.clone();
        ex.idx = 0;
        ex.correct = 0;
        ex.time_ms = 0;
        ex.official = !used;
        if !used {
            self.save.weekly_attempt_key = Some(key);
            self.save_now();
        }
        self.next_extra_question();
    }

    pub(crate) fn next_extra_question(&mut self) {
        self.next_q_timer = None;
        self.show_hint = false;
        self.current_q = None;
        let Some(ex) = self.extra.as_mut() else {
            return;
        };
        ex.notice.clear();
        let mut rng = rand::thread_rng();
        self.current_q = match ex.mode {
            ExtraMode::Synonym => {
                let pool = modes::synonym_pool(&self.words);
                if pool.is_empty() {
                    None
                } else {
                    let mut i = rng.gen_range(0..pool.len());
                    if i == ex.last {
                        i = (i + 1) % pool.len();
                    }
                    ex.last = i;
                    modes::synonym_item(&pool, &pool[i], rng.gen())
                        .map(|it| to_question(it, GameMode::FillBlank))
                }
            }
            ExtraMode::Phrasal => {
                let all = modes::phrasals();
                if all.is_empty() {
                    None
                } else {
                    let mut i = rng.gen_range(0..all.len());
                    if i == ex.last {
                        i = (i + 1) % all.len();
                    }
                    ex.last = i;
                    modes::phrasal_item(&all[i], rng.gen()).map(|it| to_question(it, GameMode::FillBlank))
                }
            }
            ExtraMode::SuddenDeath => {
                if ex.sd.over {
                    None
                } else {
                    let q = build_question(
                        &self.words,
                        &self.save,
                        self.last_word_en.as_deref(),
                        GameMode::Mixed,
                        None,
                    );
                    self.last_word_en = q.as_ref().map(|q| q.word.en.clone());
                    q
                }
            }
            ExtraMode::Weekly => ex.exam.get(ex.idx).cloned().map(|it| {
                let mode = if ex.idx % 2 == 0 { GameMode::EngToTr } else { GameMode::TrToEng };
                to_question(it, mode)
            }),
        };
    }

    /// Yeni modlarda Elo ve seri DEGISMEZ (sabit havuzla Elo kasilamaz).
    pub(crate) fn answer_extra(&mut self, chosen: Option<usize>) {
        let (Some(q), Some(ex)) = (self.current_q.as_mut(), self.extra.as_mut()) else {
            return;
        };
        if q.answered.is_some() {
            return;
        }
        let correct = chosen == Some(q.correct_idx);
        q.answered = chosen.or(Some(usize::MAX));
        self.save.total_answered += 1;
        if correct {
            self.save.total_correct += 1;
        } else {
            self.save.total_wrong += 1;
        }

        let mut finished_official = false;
        match ex.mode {
            ExtraMode::SuddenDeath => {
                ex.notice = match ex.sd.answer(correct) {
                    SdEvent::ShieldGained => "🛡 Kalkan kazandın!".to_string(),
                    SdEvent::ShieldBroken => "Kalkan kırıldı!".to_string(),
                    SdEvent::GameOver => "Son nefes! Tur bitti.".to_string(),
                    _ => String::new(),
                };
                self.save.sudden_death_best_score = self.save.sudden_death_best_score.max(ex.sd.score);
            }
            ExtraMode::Weekly => {
                let ms = q.asked_at.elapsed().as_millis().min(u32::MAX as u128) as u32;
                ex.time_ms = ex.time_ms.saturating_add(ms.max(1));
                ex.correct += u8::from(correct);
                ex.idx += 1;
                if ex.idx >= ex.exam.len() && ex.official {
                    self.save.last_weekly_submitted_key = Some(ex.exam_key.clone());
                    self.save.weekly_correct = ex.correct;
                    self.save.weekly_time_ms = ex.time_ms;
                    finished_official = true;
                }
            }
            _ => {}
        }

        let (msg, color) = if !ex.notice.is_empty() {
            (ex.notice.clone(), if correct { GREEN } else { RED })
        } else if correct {
            ("DOĞRU!".to_string(), GREEN)
        } else {
            ("YANLIŞ!".to_string(), RED)
        };
        self.push_toast(msg, color);
        self.schedule_next(correct);
        self.save_now();
        if finished_official {
            self.sync_weekly();
        }
    }

    // ---------------- Haftalik siralama ----------------

    fn my_weekly_record(&self, key: &str) -> Option<WeeklyRecord> {
        (self.save.last_weekly_submitted_key.as_deref() == Some(key)).then(|| WeeklyRecord {
            player_id: self.save.player_id.clone(),
            name: self.save.name.clone(),
            school: self.save.school.clone(),
            correct: self.save.weekly_correct,
            time_ms: self.save.weekly_time_ms,
        })
    }

    /// Kendi resmi skorunu (varsa) yazar, sonra haftanin listesini okur. Yazma basarisizsa her yenilemede tekrar dener.
    pub(crate) fn sync_weekly(&mut self) {
        let key = modes::week_key(unix_secs());
        let mine = self.my_weekly_record(&key);
        let Some(base) = valid_firebase_url(&self.firebase_cfg) else {
            self.weekly_rows = mine.into_iter().collect();
            self.weekly_status = format!("{} • Firebase ayarlı değil: yalnızca bu tahtanın skoru", key);
            return;
        };
        if self.weekly_rx.is_some() {
            return;
        }
        let agent = self.http_agent.clone();
        let (tx, rx) = mpsc::channel();
        self.weekly_rx = Some(rx);
        self.weekly_status = format!("{} • Eşitleniyor...", key);
        thread::spawn(move || {
            let mut warning = String::new();
            if let Some(rec) = &mine {
                let url = format!(
                    "{}/weekly_leaderboard/{}/{}.json",
                    base,
                    key,
                    firebase::sanitize_key(&rec.player_id)
                );
                if let Err(e) = serde_json::to_value(rec)
                    .map_err(|e| e.to_string())
                    .and_then(|v| http_send_json(&agent, "PUT", &url, &v))
                {
                    warning = format!(" • UYARI: skorun buluta YAZILAMADI ({}). Yenile'ye bas.", e);
                }
            }
            let url = format!("{}/weekly_leaderboard/{}.json", base, key);
            let (mut rows, status) = match http_get_json(&agent, &url, None) {
                Ok(Value::Object(map)) => (modes::parse_weekly(map), "Canlı"),
                Ok(Value::Null) => (Vec::new(), "Henüz kayıt yok"),
                _ => (Vec::new(), "Liste okunamadı (internet/izin)"),
            };
            if let Some(rec) = mine {
                rows.retain(|r| r.player_id != rec.player_id);
                rows.push(rec);
                modes::sort_weekly(&mut rows);
            }
            let _ = tx.send(WeeklySync {
                rows,
                status: format!("{} • {}{}", key, status, warning),
            });
        });
    }

    pub(crate) fn poll_weekly(&mut self) {
        if let Some(res) = self.weekly_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            if res.status.contains("UYARI") {
                self.push_toast("Haftalık skor buluta yazılamadı!".to_string(), RED);
            }
            self.weekly_rows = res.rows;
            self.weekly_status = res.status;
            self.weekly_rx = None;
        }
    }

    pub(crate) fn draw_weekly_rows(
        &self,
        ui: &mut egui::Ui,
        block: Rect,
        table_w: f32,
        row_step: f32,
        range: std::ops::Range<usize>,
    ) {
        let my_school = tr_upper(self.save.school.trim());
        for (local, i) in range.enumerate() {
            let Some(r) = self.weekly_rows.get(i) else {
                continue;
            };
            let row = Rect::from_min_size(
                Pos2::new(block.left(), block.top() + local as f32 * row_step),
                Vec2::new(table_w, row_step - 4.0),
            );
            let mine = !my_school.is_empty() && tr_upper(r.school.trim()) == my_school;
            let p = ui.painter_at(row);
            let bg = if mine {
                Color32::from_rgb(226, 238, 255)
            } else if i % 2 == 0 {
                Color32::from_rgb(242, 243, 246)
            } else {
                Color32::WHITE
            };
            p.rect_filled(row, Rounding::same(12.0), bg);
            if r.player_id == self.save.player_id {
                p.rect_stroke(row.shrink(0.5), Rounding::same(12.0), Stroke::new(1.5, Color32::from_rgb(90, 148, 232)));
            }
            let cy = row.center().y;
            let time_r = row.right() - 14.0;
            let score_r = time_r - 110.0;
            p.text(Pos2::new(row.left() + 14.0, cy), Align2::LEFT_CENTER, format!("#{}", i + 1), FontId::proportional(17.0), INK);
            let clip = p.with_clip_rect(Rect::from_min_max(
                Pos2::new(row.left() + 62.0, row.top()),
                Pos2::new((score_r - 80.0).max(row.left() + 122.0), row.bottom()),
            ));
            clip.text(Pos2::new(row.left() + 62.0, cy - 8.0), Align2::LEFT_CENTER, &r.name, FontId::proportional(15.5), INK);
            clip.text(Pos2::new(row.left() + 62.0, cy + 11.0), Align2::LEFT_CENTER, &r.school, FontId::proportional(11.5), Color32::from_rgb(100, 104, 116));
            p.text(Pos2::new(score_r, cy), Align2::RIGHT_CENTER, format!("{} / {}", r.correct, WEEKLY_QUESTIONS), FontId::proportional(18.0), INK);
            p.text(Pos2::new(time_r, cy), Align2::RIGHT_CENTER, fmt_time(r.time_ms), FontId::proportional(15.0), INK);
        }
    }

    // ---------------- Oyun ekrani ----------------

    fn draw_mode_chips(&mut self, ui: &mut egui::Ui) {
        let current = self.extra.as_ref().map(|e| e.mode);
        ui.horizontal_wrapped(|ui| {
            for m in [GameMode::Mixed, GameMode::EngToTr, GameMode::TrToEng, GameMode::FillBlank, GameMode::Timed] {
                if chip(ui, m.label(), current.is_none() && self.save.settings.game_mode == m) {
                    self.select_classic(m);
                }
            }
            for m in ExtraMode::ALL {
                if chip(ui, m.label(), current == Some(m)) && current != Some(m) {
                    self.start_extra(m);
                }
            }
        });
    }

    fn draw_status_line(&mut self, ui: &mut egui::Ui) {
        let bottom = self.save.settings.bottom_layout_mode;
        let text = match self.extra.as_ref() {
            None => {
                let mut t = self.save.settings.game_mode.label().to_string();
                if self.save.streak >= 2 {
                    t += &format!("  •  SERİ x{}", self.save.streak);
                }
                t
            }
            Some(ex) => match ex.mode {
                ExtraMode::SuddenDeath => format!(
                    "SON NEFES  •  Skor {}  •  🛡 x{} ({}/5)  •  Rekor {}  {}",
                    ex.sd.score, ex.sd.shields, ex.sd.progress, self.save.sudden_death_best_score, ex.notice
                ),
                ExtraMode::Weekly if !ex.exam.is_empty() => format!(
                    "HAFTALIK SINAV {}  •  {}/{}  •  Doğru {}  •  {}",
                    ex.exam_key,
                    (ex.idx + usize::from(self.current_q.as_ref().is_some_and(|q| q.answered.is_none())))
                        .min(ex.exam.len()),
                    ex.exam.len(),
                    ex.correct,
                    if ex.official { "RESMİ DENEME" } else { "Pratik Modu — Resmi skor değişmez" }
                ),
                _ => ex.mode.label().to_string(),
            },
        };
        let show_back = bottom || self.extra.is_some();
        ui.horizontal_wrapped(|ui| {
            if show_back && chip(ui, if bottom { "‹ Geri / Modlar" } else { "‹ Geri" }, false) {
                if bottom {
                    self.mode_menu_open = !self.mode_menu_open;
                } else {
                    let m = self.save.settings.game_mode;
                    self.select_classic(m);
                }
            }
            if show_back || self.save.streak >= 2 {
                let _ = chip(ui, &text, false);
            }
        });
    }

    pub(crate) fn draw_game(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.add_space(10.0);
        let bottom = self.save.settings.bottom_layout_mode;
        if !bottom {
            self.draw_mode_chips(ui);
            ui.add_space(4.0);
        }
        self.draw_status_line(ui);
        if bottom {
            // Ust kisim bos kalir; etkilesim alani ekranin alt ~%55'i
            let screen = ctx.screen_rect();
            let target = screen.top() + screen.height() * 0.45;
            ui.add_space((target - ui.cursor().top()).max(8.0));
            if self.mode_menu_open {
                self.draw_mode_chips(ui);
                return;
            }
        }

        let Some(q) = self.current_q.clone() else {
            self.draw_extra_screen(ui);
            return;
        };

        if let Some(limit) = q.time_limit {
            if q.answered.is_none() && !q.timed_out {
                let remain = (limit - q.asked_at.elapsed().as_secs_f32()).max(0.0);
                draw_timer_bar(ui, (remain / limit).clamp(0.0, 1.0));
                if remain <= 0.0 {
                    self.answer_question(None, true);
                } else {
                    ctx.request_repaint_after(Duration::from_millis(120));
                }
            }
        }

        let answered = q.answered.is_some() || q.timed_out;
        if !answered {
            let keys = [egui::Key::Num1, egui::Key::Num2, egui::Key::Num3, egui::Key::Num4];
            if let Some(i) = keys.iter().position(|k| ctx.input(|i| i.key_pressed(*k))) {
                self.answer_question(Some(i), false);
            } else if ctx.input(|i| i.key_pressed(egui::Key::H)) {
                self.toggle_hint();
            }
        } else if ctx.input(|i| i.key_pressed(egui::Key::Space) || i.key_pressed(egui::Key::Enter)) {
            self.generate_next_question();
            return;
        }

        ui.add_space(if bottom { 4.0 } else { 16.0 });
        let detail = answered && self.save.settings.show_post_question_detail;
        if draw_question_pill(ui, &q, self.show_hint && !detail, "hint_qmark") {
            self.toggle_hint();
        }

        if detail {
            ui.add_space(6.0);
            if self.draw_detail_card(ui, &q) {
                self.generate_next_question();
            }
            return;
        }

        if answered {
            let msg = if self.extra.is_some() {
                format!("{} = {}", q.word.en.to_ascii_uppercase(), q.word.tr)
            } else {
                format!("{:+} ELO  •  {} = {}  ({})", q.elo_delta, q.word.en.to_ascii_uppercase(), q.word.tr, q.word.cefr)
            };
            let ok = q.answered == Some(q.correct_idx) && !q.timed_out;
            ui.vertical_centered(|ui| {
                egui::Frame::none()
                    .fill(if ok { GREEN } else { RED })
                    .rounding(Rounding::same(16.0))
                    .inner_margin(egui::Margin::symmetric(18.0, 6.0))
                    .show(ui, |ui| {
                        ui.label(egui::RichText::new(msg).size(16.0).strong().color(Color32::WHITE));
                    });
            });
        }

        let panel_h = (ui.available_height() - 10.0).clamp(150.0, 290.0);
        ui.add_space((ui.available_height() - panel_h - 4.0).max(4.0));
        if let Some(i) = draw_answer_grid(ui, &q, panel_h, "ans_btn_") {
            if answered {
                self.generate_next_question();
            } else {
                self.answer_question(Some(i), false);
            }
        }
    }

    /// "Devam Et" ustte durur: kart uzun olsa da buton ekran disina tasmaz.
    fn draw_detail_card(&self, ui: &mut egui::Ui, q: &Question) -> bool {
        let mut next = false;
        let ok = q.answered == Some(q.correct_idx) && !q.timed_out;
        white_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(if ok { "DOĞRU!" } else { "YANLIŞ" })
                        .size(22.0)
                        .strong()
                        .color(if ok { GREEN } else { RED }),
                );
                if self.extra.is_none() {
                    ui.label(egui::RichText::new(format!("{:+} ELO", q.elo_delta)).size(16.0).color(INK));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    next = big_button(ui, "Devam Et", GREEN);
                });
            });
            egui::ScrollArea::vertical()
                .id_salt("detail_card")
                .max_height((ui.available_height() - 4.0).max(80.0))
                .show(ui, |ui| {
                    let w = &q.word;
                    line(ui, format!("Doğru cevap: {}", q.options[q.correct_idx]), 19.0);
                    line(ui, format!("{} = {}", w.en, w.tr), 15.0);
                    if !w.synonyms.is_empty() {
                        line(ui, format!("Eş anlamlılar: {}", w.synonyms.join(", ")), 15.0);
                    }
                    if !w.antonyms.is_empty() {
                        line(ui, format!("Zıt anlamlılar: {}", w.antonyms.join(", ")), 15.0);
                    }
                    if !w.example.trim().is_empty() {
                        line(ui, format!("Örnek: {}", w.example), 15.0);
                    }
                    if let Some(tip) = w.exam_tip.as_deref().filter(|t| !t.trim().is_empty()) {
                        line(ui, format!("YDT ipucu: {}", tip), 15.0);
                    }
                });
        });
        next
    }

    /// Soru olmayan durumlar: sinav girisi/sonucu ve Son Nefes sonucu.
    fn draw_extra_screen(&mut self, ui: &mut egui::Ui) {
        let Some(ex) = self.extra.as_ref() else {
            return;
        };
        let (mode, over, score, done) = (ex.mode, ex.sd.over, ex.sd.score, !ex.exam.is_empty());
        let (correct, time_ms, official) = (ex.correct, ex.time_ms, ex.official);
        let key = modes::week_key(unix_secs());
        let mine = self.my_weekly_record(&key);
        let used = mine.is_some() || self.save.weekly_attempt_key.as_deref() == Some(key.as_str());
        let best = self.save.sudden_death_best_score;
        let (mut again, mut start, mut board) = (false, false, false);
        white_card(ui, |ui| {
            ui.vertical_centered(|ui| match mode {
                ExtraMode::SuddenDeath if over => {
                    line(ui, "TUR BİTTİ", 26.0);
                    line(ui, format!("Toplam doğru: {}  •  En iyi skor: {}", score, best), 19.0);
                    again = big_button(ui, "Tekrar Oyna", GREEN);
                }
                ExtraMode::Weekly if done => {
                    line(ui, "SINAV BİTTİ", 26.0);
                    line(ui, format!("{} / {} doğru  •  {}", correct, WEEKLY_QUESTIONS, fmt_time(time_ms)), 22.0);
                    if !official {
                        line(ui, "Pratik Modu — Resmi skor değişmez", 16.0);
                    }
                    line(ui, renewal_text(), 15.0);
                    board = big_button(ui, "Sıralamayı Gör", Color32::from_rgb(19, 104, 206));
                }
                ExtraMode::Weekly => {
                    line(ui, format!("HAFTALIK SINAV • {}", key), 24.0);
                    line(ui, "20 soru, tüm tahtalarda aynı. Resmi deneme haftada 1 kez: başlayınca hakkın kullanılır.", 15.0);
                    if let Some(r) = &mine {
                        line(ui, format!("Resmi skorun: {} / 20  •  {}", r.correct, fmt_time(r.time_ms)), 18.0);
                    }
                    if used {
                        line(ui, "Pratik Modu — Resmi skor değişmez", 17.0);
                    }
                    line(ui, renewal_text(), 14.0);
                    start = big_button(ui, if used { "Pratik Başlat" } else { "Resmi Sınavı Başlat" }, GREEN);
                }
                _ => line(ui, "Bu mod için soru bulunamadı.", 17.0),
            });
        });
        if again {
            self.start_extra(ExtraMode::SuddenDeath);
        }
        if start {
            self.start_weekly();
        }
        if board {
            self.lb_tab = LeaderboardTab::Weekly;
            self.screen = Screen::Leaderboard;
            self.sync_weekly();
        }
    }
}

pub(crate) fn weekly_header(p: &egui::Painter, r: Rect) {
    let col = Color32::from_rgb(82, 88, 102);
    let font = FontId::proportional(11.5);
    let y = r.center().y;
    let time_r = r.right() - 14.0;
    p.text(Pos2::new(r.left() + 14.0, y), Align2::LEFT_CENTER, "#", font.clone(), col);
    p.text(Pos2::new(r.left() + 62.0, y), Align2::LEFT_CENTER, "OYUNCU / OKUL", font.clone(), col);
    p.text(Pos2::new(time_r - 110.0, y), Align2::RIGHT_CENTER, "DOĞRU / 20", font.clone(), col);
    p.text(Pos2::new(time_r, y), Align2::RIGHT_CENTER, "SÜRE", font, col);
}
