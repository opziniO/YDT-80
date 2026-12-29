<div align="center">

# YDT 80

**Pardus ETAP Akıllı Tahtalar için Yeni Nesil İngilizce Kelime Oyunu**

*Tamamen Rust ile geliştirildi • Sistem fark etmeksizin akıcı şekilde çalışan • 1v1 Düello & Okullar Arası Sıralama*

<br>

[![Son Sürümü İndir](https://img.shields.io/badge/Pardus_.deb_İndir-Son_Sürüm-136CD2?style=for-the-badge&logo=debian&logoColor=white)](https://github.com/opziniO/YDT-80/releases/tag/TUBITAK)
[![Rust](https://img.shields.io/badge/Rust-eframe%2Fegui-E34F26?style=for-the-badge&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Pardus](https://img.shields.io/badge/Pardus_ETAP-23%2B-FFCC00?style=for-the-badge&logo=linux&logoColor=black)](https://www.pardus.org.tr/)

<br>

<img src="assets/screenshot.png" alt="YDT 80 Oyun Ekranı" width="85%" style="border-radius: 12px;" />

</div>

---

## Ekran Görüntüleri

<div align="center">
  <table>
    <tr>
      <td align="center" width="50%">
        <img src="assets/duello.png" alt="1v1 Düello Lobisi" width="100%" />
        <br><sub><b>1v1 Düello Lobisi (1000 HP)</b></sub>
      </td>
      <td align="center" width="50%">
        <img src="assets/ayarlar.png" alt="Ayarlar ve Rozetler" width="100%" />
        <br><sub><b>Ayarlar, Zil Saatleri ve Rozet Vitrini</b></sub>
      </td>
    </tr>
  </table>
</div>

---

## Öne Çıkan Özellikler

* **Zengin Kelime Havuzu + Özel `.txt` Desteği:** A1'den IELTS 9.5 seviyesine uzanan temel havuzun yanında, `kelime ; anlam ; örnek cümle ; B1` formatında kendi listeni tek tıkla içe aktarabilirsin.
* **Akıllı Tekrar Algoritması (SM-2):** Yeni kelimeler ve yanlış yapılanlar ağırlıklı olarak tekrar karşına çıkar; seviye koruması sayesinde A1 oyuncusuna B2/C1/C2 kelime gelmez.
* **Özgün Dereceli Seviye & ELO Sistemi:** 1–10 arası dinamik seviye yapısı ve 4.000+ ELO'da **IELTS 9.5** zirve rütbesi. Seri yaptıkça sorular zorlaşır, doğruluk ve hız performansına göre puan hesaplanır.
* **1v1 Düello Modu (`1000 HP`):** İster bota karşı pratik yap, ister Firebase üzerinden gerçek zamanlı lobi kurup başka tahtalarla rekabet et.
* **Çoklu Oyun Modları:** `KARIŞIK`, `ENG → TR`, `TR → ENG`, `BOŞLUK`, `SÜREYE KARŞI`, `EŞ ANLAM`, `PHRASAL & EDAT`, `SON NEFES` ve `HAFTALIK SINAV`.
* **Başarım & Vitrin Sistemi:** Kilidi açılan rozetleri profilinde sergile; seçtiğin rozet liderlik tablosunda diğer okullara görünsün.
* **Pardus Akıllı Tahta Otomasyonu:**
  * Teneffüs zil saatlerine göre otomatik açılış (`systemd --user`).
  * 3 dakika hareketsizlikte tahtayı güvenli kapatma (son 15 sn'de dokunarak iptal edilebilir).
  * Uygulama içinden GitHub Releases güncelleme kontrolü.
* **KVKK Uyumlu Sıralama:** Gerçek ad, soyad veya doğum tarihi toplanmaz; sadece anonim takma ad ve okul adı ile okullar arası ve genel sıralama tutulur.

---

## Hızlı Kurulum (Pardus 23 / Debian 12+)

Yukarıdaki **Son Sürümü İndir** butonundan güncel `.deb` paketini indirdikten sonra çift tıklayarak veya terminalden kurabilirsin:

```bash
sudo apt install ./kelime-oyunu-pardus_*_amd64.deb
