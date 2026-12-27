use crate::models::config_dir;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;

/// "09:10, 10:00, 10:50" -> vec!["09:10", "10:00", "10:50"]
pub fn parse_break_times(raw: &str) -> Vec<String> {
    let mut times: Vec<String> = raw
        .split([',', ';', '\n'])
        .map(|s| s.trim())
        .filter(|s| {
            let parts: Vec<&str> = s.split(':').collect();
            if parts.len() != 2 {
                return false;
            }
            let h = parts[0].parse::<u32>();
            let m = parts[1].parse::<u32>();
            matches!((h, m), (Ok(hh), Ok(mm)) if hh <= 23 && mm <= 59)
        })
        .map(|s| {
            let parts: Vec<&str> = s.split(':').collect();
            let hh = parts[0].parse::<u32>().unwrap_or(9);
            let mm = parts[1].parse::<u32>().unwrap_or(0);
            format!("{:02}:{:02}", hh, mm)
        })
        .collect();
    times.sort();
    times.dedup();
    times
}

fn systemd_user_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|c| c.join("systemd").join("user"))
}

fn binary_path_for_exec() -> String {
    if PathBuf::from("/usr/bin/kelime-oyunu").exists() {
        "/usr/bin/kelime-oyunu".to_string()
    } else if let Ok(exe) = std::env::current_exe() {
        exe.to_string_lossy().to_string()
    } else {
        "/usr/bin/kelime-oyunu".to_string()
    }
}

/// Pardus/Linux uzerinde systemd --user zamanlayicisini ayarlar.
/// Windows'ta veya systemd olmayan ortamda cokmeden bilgi mesaji doner.
pub fn apply_break_timer(enabled: bool, raw_times: &str) -> String {
    if !cfg!(target_os = "linux") {
        return "Ayar kaydedildi (otomatik zamanlayıcı yalnızca Pardus/Linux üzerinde aktiftir)."
            .to_string();
    }

    let Some(dir) = systemd_user_dir() else {
        return "Ayar kaydedildi (kullanıcı config klasörü bulunamadı).".to_string();
    };

    if !enabled {
        let _ = Command::new("systemctl")
            .args(["--user", "stop", "kelime-oyunu-teneffus.timer"])
            .output();
        let _ = Command::new("systemctl")
            .args(["--user", "disable", "kelime-oyunu-teneffus.timer"])
            .output();
        // /etc/systemd/user icindeki global linki de bastirmak icin mask uygula
        let _ = Command::new("systemctl")
            .args(["--user", "mask", "kelime-oyunu-teneffus.timer"])
            .output();
        return "Teneffüste otomatik açılış KAPATILDI (zil gelse bile uygulama açılmayacak)."
            .to_string();
    }

    let times = parse_break_times(raw_times);
    if times.is_empty() {
        return "Geçerli zil saati bulunamadı! Örnek format: 09:10, 10:00, 10:50".to_string();
    }

    if let Err(e) = fs::create_dir_all(&dir) {
        return format!("Zamanlayıcı klasörü oluşturulamadı: {}", e);
    }

    let svc_path = dir.join("kelime-oyunu-teneffus.service");
    let tmr_path = dir.join("kelime-oyunu-teneffus.timer");

    // Eger onceki kapatma /dev/null symlink (mask) biraktiysa once kaldir
    let _ = Command::new("systemctl")
        .args(["--user", "unmask", "kelime-oyunu-teneffus.timer"])
        .output();
    if let Ok(meta) = fs::symlink_metadata(&tmr_path) {
        if meta.file_type().is_symlink() {
            let _ = fs::remove_file(&tmr_path);
        }
    }

    let exec_line = if PathBuf::from("/usr/bin/kelime-oyunu-autolaunch").exists() {
        "/usr/bin/kelime-oyunu-autolaunch".to_string()
    } else {
        let exec_bin = binary_path_for_exec().replace('"', "\\\"");
        format!(
            "/usr/bin/flock -n %t/kelime-oyunu.lock \"{}\" --auto-launch",
            exec_bin
        )
    };

    let service_content = format!(
        "[Unit]\nDescription=YDT 80⭐ Teneffus Otomatik Acilisi\nAfter=graphical-session.target\n\n[Service]\nType=simple\nPassEnvironment=DISPLAY WAYLAND_DISPLAY XAUTHORITY XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS\nExecStart={}\n",
        exec_line
    );

    let mut calendar_lines = String::new();
    for t in &times {
        calendar_lines.push_str(&format!("OnCalendar=Mon..Fri *-*-* {}:00\n", t));
    }

    let timer_content = format!(
        "[Unit]\nDescription=Teneffus saatlerinde YDT 80⭐ uygulamasini otomatik baslatir\n\n[Timer]\n{}AccuracySec=5s\nPersistent=false\n\n[Install]\nWantedBy=timers.target\n",
        calendar_lines
    );

    if let Err(e) = fs::write(&svc_path, service_content) {
        return format!("Servis dosyası yazılamadı: {}", e);
    }
    if let Err(e) = fs::write(&tmr_path, timer_content) {
        return format!("Zamanlayıcı dosyası yazılamadı: {}", e);
    }

    let _ = Command::new("systemctl")
        .args(["--user", "daemon-reload"])
        .output();
    match Command::new("systemctl")
        .args(["--user", "enable", "--now", "kelime-oyunu-teneffus.timer"])
        .output()
    {
        Ok(out) if out.status.success() => format!(
            "Teneffüs zamanlayıcısı AKTİF ({} zil saati uygulandı).",
            times.len()
        ),
        Ok(_) => "Ayar ve zil dosyaları kaydedildi (aktif masaüstü oturumunda devreye girer)."
            .to_string(),
        Err(_) => "Ayar kaydedildi (systemctl bulunamadı).".to_string(),
    }
}

fn log_poweroff_error(msg: &str) {
    let dir = config_dir();
    let _ = fs::create_dir_all(&dir);
    let log_path = dir.join("poweroff.log");
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path) {
        let _ = writeln!(f, "[{}] {}", ts, msg);
    }
}

fn try_cmd(program: &str, args: &[&str]) -> Result<(), String> {
    match Command::new(program).args(args).output() {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let detail = if !stderr.is_empty() {
                stderr
            } else if !stdout.is_empty() {
                stdout
            } else {
                format!("çıkış kodu {:?}", out.status.code())
            };
            Err(format!("{} {}: {}", program, args.join(" "), detail))
        }
        Err(e) => Err(format!("{}: {}", program, e)),
    }
}

/// Pardus ETAP akilli tahtayi (sistemi) kapatir.
/// Basarisiz olursa tum nedenleri poweroff.log dosyasina yazar ve Err doner.
#[cfg(target_os = "linux")]
pub fn shutdown_system() -> Result<(), String> {
    let mut attempts: Vec<(&str, &[&str])> = vec![
        ("systemctl", &["poweroff", "--no-wall"]),
        ("loginctl", &["poweroff"]),
        (
            "/usr/bin/dbus-send",
            &[
                "--system",
                "--print-reply",
                "--dest=org.freedesktop.login1",
                "/org/freedesktop/login1",
                "org.freedesktop.login1.Manager.PowerOff",
                "boolean:false",
            ],
        ),
        (
            "/usr/bin/gdbus",
            &[
                "call",
                "--system",
                "--dest",
                "org.freedesktop.login1",
                "--object-path",
                "/org/freedesktop/login1",
                "--method",
                "org.freedesktop.login1.Manager.PowerOff",
                "false",
            ],
        ),
    ];

    let desktop = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .to_ascii_uppercase();
    if desktop.contains("XFCE") {
        attempts.push(("/usr/bin/xfce4-session-logout", &["--halt", "--fast"]));
    } else if desktop.contains("CINNAMON") {
        attempts.push((
            "/usr/bin/cinnamon-session-quit",
            &["--power-off", "--force", "--no-prompt"],
        ));
    } else if desktop.contains("GNOME") {
        attempts.push((
            "/usr/bin/gnome-session-quit",
            &["--power-off", "--force", "--no-prompt"],
        ));
    }

    attempts.extend_from_slice(&[
        ("systemctl", &["poweroff", "-i", "--no-wall"]),
        ("/usr/sbin/shutdown", &["-h", "now"]),
        ("/sbin/shutdown", &["-h", "now"]),
        ("/usr/sbin/poweroff", &[]),
        ("/sbin/poweroff", &[]),
        ("/usr/bin/sudo", &["-n", "/usr/sbin/poweroff"]),
    ]);

    let mut errors = Vec::new();
    for (prog, args) in attempts {
        match try_cmd(prog, args) {
            Ok(()) => return Ok(()),
            Err(e) => errors.push(e),
        }
    }

    let summary = errors.join(" | ");
    log_poweroff_error(&summary);
    Err(
        "Sistem kapatma izni alınamadı (polkit/yetki hatası). Ayrıntı: ~/.config/kelime-oyunu/poweroff.log"
            .to_string(),
    )
}

#[cfg(not(target_os = "linux"))]
pub fn shutdown_system() -> Result<(), String> {
    let msg = "Sistem kapatma yalnızca Pardus/Linux üzerinde çalıştırılır.";
    log_poweroff_error(msg);
    Err(msg.to_string())
}
