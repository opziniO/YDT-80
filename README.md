# YDT 80⭐ — Pardus ETAP İngilizce Kelime Oyunu (TÜBİTAK Projesi)

Tamamen **Rust (`eframe/egui` + OpenGL `glow`)** ile geliştirilmiş, **4 GB RAM / i3-2200M** gibi düşük donanımlı Pardus ETAP akıllı tahtalarda akıcı çalışan, **okullar arası ve dünya sıralamalı**, **1v1 1000 HP düello modlu**, **teneffüs zamanlayıcılı** ve `.deb` paketiyle tek tıkla kurulabilir İngilizce kelime oyunudur.

---

## Öne Çıkan Özellikler

* **Kelime Havuzu (`368` kelime + özel TXT içe aktarma):**
  * `assets/words.json` içinde A1'den `IELTS 9.5` seviyesine kadar 368 kelime (çift kayıt yok).
  * **Seviye koruması:** Seviye 1 (A1) oyuncusuna asla B2/C1/C2 kelime çıkmaz.
  * **Özel Kelimeler (`.txt`):** `kelime ; anlam ; örnek cümle ; B1` biçiminde en fazla 2 MB UTF-8 `.txt` dosyası veya doğrudan metin yapıştırma ile eklenebilir.
  * **Yeni & Zayıf Kelimeler Pratiği (SM-2 benzeri ağırlık):** Hiç sorulmamış yeni kelimeler (`1.35×`) ve yanlış yapılan kelimeler daha sık tekrar karşımıza çıkar.
* **FACEIT Tarzı Seviyeler & CS2 Premier Tarzı Elo:**
  * Seviye 1–10 (`1450 Elo = Seviye 7`) ve **4.000+ Elo = IELTS 9.5 Efsanesi**.
  * Seri yaptıkça sorular zorlaşır; Elo yükseldikçe kazanılan puan azalır, yanlışta kesilen puan ağırlaşır.
* **1v1 Düello Modu (`1000 HP`):**
  * **Hızlı Pratik (Bot)** veya Firebase üzerinden gerçek zamanlı **çevrimiçi lobi** (ETag / `If-Match` ile çakışma korumalı).
  * Doğru cevap: `100 HP` + zorluk + hız + seri bonusu hasar; yanlış/süre dolması: `-60 HP`.
* **Oyun Modları:** `KARIŞIK`, `ENG → TR`, `TR → ENG`, `BOŞLUK`, `SÜREYE KARŞI`
* **Sansürlü `?` İpucu:** Örnek cümledeki hedef kelime sansürlenir ve cevabın harf iskeleti gösterilir.
* **Rozet Sistemi (`SEÇİLEN` vitrini dahil):**
  * `SCHOOLER`, `2026`, `SÜREYE KARŞI`, `1.000 SORU`, `SEZON 1.Sİ`, `SEZON 4.SÜ`, `SEZON 7.Sİ`.
  * Dokunmatik ekran uyumlu seçim ve anlık durum mesajı; seçilen rozet liderlik tablosu ve Firebase ile eşitlenir.
* **Ayarlardan Yönetilebilen Pardus Akıllı Tahta Otomasyonu:**
  * **Bildirimler** (açık/kapalı)
  * **Teneffüste Otomatik Aç** (`systemd --user` zamanlayıcısı + zil saatleri; kapatıldığında `mask` ile global tetikleme de durdurulur)
  * **3 dk Hareketsizlikte Tahtayı Kapat** (son 15 sn'de dokunarak iptal edilebilen uyarı; `systemctl`, `loginctl`, `dbus-send`, `gdbus`, masaüstü oturum kapatıcıları ve yerel aktif oturum `polkit` kuralı ile sistemi kapatır, hata olursa `~/.config/kelime-oyunu/poweroff.log` dosyasına yazar)
  * **GitHub Releases Güncelleme Kontrolü:** `kullanici/repo` ayarlanarak son sürüm ve doğrudan `.deb` indirme bağlantısı kontrol edilebilir.
* **Dünya & Okullar Arası Sıralama (`≡`) — KVKK Uyumlu:**
  * İlk açılışta yalnızca **isteğe bağlı anonim takma ad** ve **okul adı** sorulur (gerçek ad, soyad veya doğum tarihi toplanmaz).
  * Firebase Realtime Database REST API ile arka planda (paylaşılan HTTP bağlantısı ve sanal kaydırmalı tablo ile arayüzü dondurmadan) eşitlenir; ağ yoksa çevrimdışı yerel modda çalışır.

---

## Klasör Yapısı

```text
YDT 80/
├── .github/workflows/build-deb.yml          # Tag/push ile otomatik Pardus .deb & Release
├── Cargo.toml                               # Rust bağımlılıkları (eframe/egui glow, rustls)
├── assets/
│   ├── words.json                           # 368 kelimelik temel havuz
│   ├── firebase_config.json                 # Firebase RTDB URL ayarı
│   ├── anitkabir.png                        # Arka plan görseli (1920×1080)
│   ├── icon.png                             # Uygulama ikonu (500×500)
│   ├── badges/                              # 7 rozet PNG dosyası
│   └── fonts/FONT_BURAYA_KOY.txt            # İsteğe bağlı özel font rehberi
├── packaging/
│   ├── build_deb.sh                         # Lokal .deb oluşturucu
│   ├── bin/kelime-oyunu-autolaunch          # Tekil pencere & DISPLAY korumalı başlatıcı
│   ├── desktop/kelime-oyunu.desktop         # Uygulamalar menüsü ve masaüstü kısayolu
│   ├── polkit/49-ydt80-poweroff.rules       # Yerel aktif oturum için dar kapsamlı kapatma izni
│   ├── systemd/                             # Teneffüs servis ve timer şablonları
│   └── DEBIAN/                              # control, postinst, prerm, postrm
└── src/
    ├── main.rs                              # Arayüz, düello, ayarlar, güncelleme, idle shutdown
    ├── models.rs                            # Veri yapıları, atomik kayıt/yükleme
    ├── elo.rs                               # Elo, seviye, IELTS, rozet ve ağırlıklı seçim
    ├── firebase.rs                          # Arka plan HTTP senkronizasyonu
    └── sys_integration.rs                   # systemd --user ve sistem kapatma entegrasyonu
```

---

## Pardus Akıllı Tahtaya Kurulum

```bash
./packaging/build_deb.sh
sudo apt install ./kelime-oyunu-pardus_1.0.0_amd64.deb
```

* Grafik sürücüsü kaynaklı siyah ekran olursa test için: `LIBGL_ALWAYS_SOFTWARE=1 kelime-oyunu`
* GitHub Actions `ubuntu-22.04` (glibc 2.35) kullanır; **Pardus 23 (Debian 12)** ve üstüyle uyumludur. Pardus 21 (Debian 11) için `.deb` dosyasını Debian 11/Pardus 21 makinede `./packaging/build_deb.sh` ile üretebilirsiniz.
