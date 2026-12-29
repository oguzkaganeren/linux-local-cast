use crate::benchmark::{BenchmarkPhase, NetworkQuality, RecommendationReason};
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    En,
    Tr,
    De,
}

impl Language {
    pub fn detect_system() -> Self {
        let lang = ["LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"]
            .iter()
            .find_map(|k| {
                std::env::var(k)
                    .ok()
                    .map(|v| v.trim().to_lowercase())
                    .filter(|v| !v.is_empty() && v != "c" && v != "posix")
            })
            .unwrap_or_default();
        if lang.starts_with("tr") {
            Language::Tr
        } else if lang.starts_with("de") {
            Language::De
        } else {
            Language::En
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Language::En => "EN",
            Language::Tr => "TR",
            Language::De => "DE",
        }
    }

    pub fn all() -> [Language; 3] {
        [Language::En, Language::Tr, Language::De]
    }
}

pub struct Strings {
    #[allow(dead_code)]
    pub subtitle: &'static str,
    pub scan_tvs: &'static str,
    pub scanning_tvs: &'static str,
    pub discovered_tvs: &'static str,
    pub no_tv_found: &'static str,
    pub no_tv_hint: &'static str,
    pub no_tv_install_adb: &'static str,
    pub cast: &'static str,
    pub stop_cast: &'static str,
    pub dismiss: &'static str,
    pub manual_connect: &'static str,
    pub ip_placeholder: &'static str,
    pub connect_and_cast: &'static str,
    pub stream_settings: &'static str,
    pub resolution: &'static str,
    pub framerate: &'static str,
    pub bitrate: &'static str,
    pub encoder: &'static str,
    pub enc_auto: &'static str,
    pub enc_nvenc: &'static str,
    pub enc_vaapi: &'static str,
    pub enc_x264: &'static str,
    pub codec: &'static str,
    pub codec_auto: &'static str,
    pub stream_mode: &'static str,
    pub mode_game: &'static str,
    pub mode_smooth: &'static str,
    pub transport: &'static str,
    pub transport_udp: &'static str,
    pub transport_tcp: &'static str,
    pub audio_codec: &'static str,
    pub audio_source: &'static str,
    pub audio_all_system: &'static str,
    pub audio_refresh: &'static str,
    pub mute_pc_audio: &'static str,
    pub color_10bit: &'static str,
    pub hdr10: &'static str,
    pub encrypt_stream: &'static str,
    pub virtual_display: &'static str,
    pub remember_screen: &'static str,
    pub reset_screen: &'static str,
    pub auto_reconnect: &'static str,
    pub gamepad_forward: &'static str,
    pub remote_input: &'static str,
    pub autostart: &'static str,
    pub uinput_missing_hint: &'static str,
    pub presets_label: &'static str,
    pub preset_game: &'static str,
    pub preset_cinema: &'static str,
    pub preset_low_bw: &'static str,
    pub lan_test: &'static str,
    pub lan_testing: &'static str,
    pub apply_recommendation: &'static str,
    pub recommendation_applied: &'static str,
    pub recommended_settings: &'static str,
    pub retest: &'static str,
    pub metric_bandwidth: &'static str,
    pub metric_latency: &'static str,
    pub metric_jitter: &'static str,
    pub network_test_no_target: &'static str,
    pub update_tv: &'static str,
    pub diag_log: &'static str,
    pub pin_label: &'static str,
    pub pin_placeholder: &'static str,
    pub adaptive_bitrate: &'static str,
    pub abr_on: &'static str,
    pub abr_off: &'static str,
    pub system_audio: &'static str,
    #[allow(dead_code)]
    pub audio_on: &'static str,
    pub audio_off: &'static str,
    pub adb_section_title: &'static str,
    pub adb_hint: &'static str,
    pub adb_scan_btn: &'static str,
    pub adb_scanning: &'static str,
    pub adb_no_devices: &'static str,
    pub adb_tv_ip: &'static str,
    pub adb_apk_path: &'static str,
    pub adb_browse: &'static str,
    pub adb_need_apk: &'static str,
    pub adb_download_apk: &'static str,
    pub adb_copy_link: &'static str,
    pub adb_link_copied: &'static str,
    pub adb_all_releases: &'static str,
    pub adb_install_btn: &'static str,
    pub adb_installing: &'static str,
    pub adb_select: &'static str,
    pub tab_cast: &'static str,
    pub tab_adb: &'static str,
    pub tab_video: &'static str,
    pub tab_audio: &'static str,
    pub tab_system: &'static str,
    pub stats_speed: &'static str,
    pub tray_ready: &'static str,
    pub tray_start_cast: &'static str,
    pub tray_cast_to: &'static str,
    pub tray_no_tv: &'static str,
    pub tray_show_window: &'static str,
    pub tray_hide_window: &'static str,
    pub tray_quit: &'static str,
}

pub fn strings(lang: Language) -> &'static Strings {
    match lang {
        Language::En => &STRINGS_EN,
        Language::Tr => &STRINGS_TR,
        Language::De => &STRINGS_DE,
    }
}

const STRINGS_EN: Strings = Strings {
            subtitle: "Zero-Internet Local Network Screen Mirroring (Wayland → Android TV)",
            scan_tvs: "Scan TVs",
            scanning_tvs: "Scanning...",
            discovered_tvs: "Android TVs on Network",
            no_tv_found: "No LocalCast TV found yet",
            no_tv_hint: "Open LocalCast TV on your Android TV. Devices on the same Wi-Fi or Ethernet network appear here automatically.",
            no_tv_install_adb: "Install via ADB →",
            cast: "Cast",
            stop_cast: "Stop Cast",
            dismiss: "Dismiss",
            manual_connect: "Connect by Manual IP",
            ip_placeholder: "192.168.1.50",
            connect_and_cast: "Connect & Cast",
            stream_settings: "Stream Settings",
            resolution: "Resolution",
            framerate: "Frame Rate",
            bitrate: "Bitrate",
            encoder: "Encoder",
            enc_auto: "Auto",
            enc_nvenc: "NVENC",
            enc_vaapi: "VA-API",
            enc_x264: "x264",
            codec: "Video Codec",
            codec_auto: "Auto",
            stream_mode: "Mode",
            mode_game: "Game (Low Latency)",
            mode_smooth: "Smooth (Video)",
            transport: "Transport",
            transport_udp: "UDP+FEC (Game)",
            transport_tcp: "TCP",
            audio_codec: "Audio Codec",
            audio_source: "Audio Source",
            audio_all_system: "All System",
            audio_refresh: "Refresh",
            mute_pc_audio: "Mute PC Speakers While Casting",
            color_10bit: "10-bit Color (Main10)",
            hdr10: "HDR10 Metadata (BT.2020 PQ)",
            encrypt_stream: "Encrypt Stream (ChaCha20 + PIN)",
            virtual_display: "Virtual Display (16:9 / Headless)",
            remember_screen: "Remember Screen (1-Click Cast)",
            reset_screen: "Reset",
            auto_reconnect: "Auto-Reconnect",
            gamepad_forward: "TV Gamepads (4P + Rumble) → PC",
            remote_input: "TV Mouse & Keyboard → PC",
            autostart: "Start Minimized on Login",
            uinput_missing_hint: "/dev/uinput not writable — run: sudo usermod -aG input $USER (then re-login)",
            presets_label: "Quick Presets",
            preset_game: "Game 1080p60",
            preset_cinema: "Cinema 4K 10b",
            preset_low_bw: "Low Wi-Fi",
            lan_test: "Network Test",
            lan_testing: "Testing...",
            apply_recommendation: "Apply Recommended",
            recommendation_applied: "✓ Applied",
            recommended_settings: "Recommended Settings",
            retest: "Re-test",
            metric_bandwidth: "Bandwidth",
            metric_latency: "Latency (Avg/P95)",
            metric_jitter: "Jitter",
            network_test_no_target: "Discover a TV or enter a manual TV IP first to run the network test.",
            update_tv: "Update TV",
            diag_log: "Diagnostic Log (logs/)",
            pin_label: "TV Pairing PIN (Optional)",
            pin_placeholder: "4-digit PIN (if enabled on TV)",
            adaptive_bitrate: "Auto Anti-Freeze (ABR)",
            abr_on: "On",
            abr_off: "Off",
            system_audio: "System Audio",
            audio_on: "Enabled",
            audio_off: "Muted",
            adb_section_title: "Install TV App over Network (ADB)",
            adb_hint: "Enable Developer Options → USB/Network Debugging on your TV, then scan your LAN or enter the TV IP manually to push the APK.",
            adb_scan_btn: "Scan ADB TVs",
            adb_scanning: "Scanning LAN...",
            adb_no_devices: "No Android TV with ADB port 5555 found (you can enter IP manually below).",
            adb_tv_ip: "TV IP Address",
            adb_apk_path: "APK File Path",
            adb_browse: "Browse",
            adb_need_apk: "Need the TV APK?",
            adb_download_apk: "Download",
            adb_copy_link: "Copy Link",
            adb_link_copied: "✓ Copied",
            adb_all_releases: "Releases",
            adb_install_btn: "Install & Launch on TV",
            adb_installing: "Installing...",
            adb_select: "Select",
            tab_cast: "Cast",
            tab_adb: "TV App (ADB)",
            tab_video: "Video",
            tab_audio: "Audio",
            tab_system: "Input & System",
            stats_speed: "Speed",
            tray_ready: "Ready",
            tray_start_cast: "Start Cast",
            tray_cast_to: "Cast to TV",
            tray_no_tv: "No TV discovered",
            tray_show_window: "Show LocalCast",
            tray_hide_window: "Hide Window",
    tray_quit: "Quit",
};

const STRINGS_TR: Strings = Strings {
            subtitle: "İnternetsiz Yerel Ağ Ekran Yansıtma (Wayland → Android TV)",
            scan_tvs: "TV Ara",
            scanning_tvs: "Aranıyor...",
            discovered_tvs: "Ağdaki Android TV'ler",
            no_tv_found: "Henüz LocalCast TV bulunamadı",
            no_tv_hint: "Android TV'nizde LocalCast TV uygulamasını açın. Aynı Wi-Fi veya Ethernet ağındaki cihazlar otomatik olarak burada görünür.",
            no_tv_install_adb: "ADB ile Kur →",
            cast: "Yansıt",
            stop_cast: "Yayını Durdur",
            dismiss: "Kapat",
            manual_connect: "Manuel IP ile Bağlan",
            ip_placeholder: "192.168.1.50",
            connect_and_cast: "Bağlan ve Yansıt",
            stream_settings: "Yayın Ayarları",
            resolution: "Çözünürlük",
            framerate: "Kare Hızı",
            bitrate: "Bitrate",
            encoder: "Kodlayıcı",
            enc_auto: "Otomatik",
            enc_nvenc: "NVENC",
            enc_vaapi: "VA-API",
            enc_x264: "x264",
            codec: "Video Kodek",
            codec_auto: "Otomatik",
            stream_mode: "Yayın Modu",
            mode_game: "Oyun (Düşük Gecikme)",
            mode_smooth: "Akıcı (Video)",
            transport: "Aktarım",
            transport_udp: "UDP+FEC (Oyun)",
            transport_tcp: "TCP",
            audio_codec: "Ses Kodeği",
            audio_source: "Ses Kaynağı",
            audio_all_system: "Tüm Sistem",
            audio_refresh: "Yenile",
            mute_pc_audio: "Yansıtırken PC Hoparlörünü Sustur",
            color_10bit: "10-bit Renk (Main10)",
            hdr10: "HDR10 Passthrough (BT.2020 PQ)",
            encrypt_stream: "Şifreli Yayın (ChaCha20 + PIN)",
            virtual_display: "Sanal Ekran (16:9 / Headless)",
            remember_screen: "Ekranı Hatırla (Tek Tık Yayın)",
            reset_screen: "Sıfırla",
            auto_reconnect: "Otomatik Yeniden Bağlan",
            gamepad_forward: "TV Gamepad (4 Oyuncu + Titreşim) → PC",
            remote_input: "TV Fare & Klavye Kontrolü → PC",
            autostart: "Sistemle Tepside Başlat",
            uinput_missing_hint: "/dev/uinput erişimi yok — çalıştırın: sudo usermod -aG input $USER (oturumu yeniden açın)",
            presets_label: "Hızlı Profiller",
            preset_game: "Oyun 1080p60",
            preset_cinema: "Sinema 4K 10b",
            preset_low_bw: "Zayıf Wi-Fi",
            lan_test: "Ağ Testi",
            lan_testing: "Ölçülüyor...",
            apply_recommendation: "Önerilen Ayarları Uygula",
            recommendation_applied: "✓ Uygulandı",
            recommended_settings: "Önerilen Ayarlar",
            retest: "Tekrar Test Et",
            metric_bandwidth: "Bant Genişliği",
            metric_latency: "Gecikme (Ort/P95)",
            metric_jitter: "Dalgalanma (Jitter)",
            network_test_no_target: "Ağ testi yapmak için önce bir TV bulun veya manuel IP girin.",
            update_tv: "TV Güncelle",
            diag_log: "Tanı Logu Kaydet (logs/)",
            pin_label: "TV Eşleştirme PIN (Opsiyonel)",
            pin_placeholder: "4 haneli PIN (TV'de açıksa)",
            adaptive_bitrate: "Otomatik Donma Önleme (ABR)",
            abr_on: "Açık",
            abr_off: "Kapalı",
            system_audio: "Sistem Sesi",
            audio_on: "Açık",
            audio_off: "Kapalı",
            adb_section_title: "Android TV Uygulamasını Ağdan Kur (ADB)",
            adb_hint: "TV'de Geliştirici Seçenekleri → USB/Ağ Hata Ayıklama açıkken ağdaki TV'leri tarayın veya manuel IP girip APK'yı yükleyin.",
            adb_scan_btn: "ADB TV Tara",
            adb_scanning: "Ağ taranıyor...",
            adb_no_devices: "Port 5555 açık Android TV bulunamadı (aşağıdan manuel IP girebilirsiniz).",
            adb_tv_ip: "TV IP Adresi",
            adb_apk_path: "APK Dosya Yolu",
            adb_browse: "Gözat",
            adb_need_apk: "TV APK dosyası yok mu?",
            adb_download_apk: "İndir",
            adb_copy_link: "Linki Kopyala",
            adb_link_copied: "✓ Kopyalandı",
            adb_all_releases: "Sürümler",
            adb_install_btn: "TV'ye Yükle ve Başlat",
            adb_installing: "Yükleniyor...",
            adb_select: "Seç",
            tab_cast: "Yayın",
            tab_adb: "TV Kurulumu (ADB)",
            tab_video: "Video",
            tab_audio: "Ses",
            tab_system: "Giriş & Sistem",
            stats_speed: "Hız",
            tray_ready: "Hazır",
            tray_start_cast: "Yayını Başlat",
            tray_cast_to: "TV'ye Yansıt",
            tray_no_tv: "TV bulunamadı",
            tray_show_window: "LocalCast'i Göster",
            tray_hide_window: "Pencereyi Gizle",
    tray_quit: "Çıkış",
};

const STRINGS_DE: Strings = Strings {
            subtitle: "Lokale Bildschirmspiegelung ohne Internet (Wayland → Android TV)",
            scan_tvs: "TVs suchen",
            scanning_tvs: "Suche...",
            discovered_tvs: "Android TVs im Netzwerk",
            no_tv_found: "Noch kein LocalCast TV gefunden",
            no_tv_hint: "Öffnen Sie LocalCast TV auf Ihrem Android TV. Geräte im selben WLAN/LAN erscheinen hier automatisch.",
            no_tv_install_adb: "Per ADB installieren →",
            cast: "Spiegeln",
            stop_cast: "Stoppen",
            dismiss: "Schließen",
            manual_connect: "Manuelle IP-Verbindung",
            ip_placeholder: "192.168.1.50",
            connect_and_cast: "Verbinden & Spiegeln",
            stream_settings: "Stream-Einstellungen",
            resolution: "Auflösung",
            framerate: "Bildrate",
            bitrate: "Bitrate",
            encoder: "Encoder",
            enc_auto: "Auto",
            enc_nvenc: "NVENC",
            enc_vaapi: "VA-API",
            enc_x264: "x264",
            codec: "Video-Codec",
            codec_auto: "Auto",
            stream_mode: "Modus",
            mode_game: "Gaming (Niedrige Latenz)",
            mode_smooth: "Flüssig (Video)",
            transport: "Transport",
            transport_udp: "UDP+FEC (Gaming)",
            transport_tcp: "TCP",
            audio_codec: "Audio-Codec",
            audio_source: "Audioquelle",
            audio_all_system: "Gesamtes System",
            audio_refresh: "Aktualisieren",
            mute_pc_audio: "PC-Lautsprecher stummschalten",
            color_10bit: "10-Bit Farbe (Main10)",
            hdr10: "HDR10-Metadaten (BT.2020 PQ)",
            encrypt_stream: "Verschlüsselter Stream (ChaCha20 + PIN)",
            virtual_display: "Virtuelles Display (16:9 / Headless)",
            remember_screen: "Bildschirm merken (1-Klick)",
            reset_screen: "Zurücksetzen",
            auto_reconnect: "Auto-Reconnect",
            gamepad_forward: "TV-Gamepads (4P + Rumble) → PC",
            remote_input: "TV-Maus & Tastatur → PC",
            autostart: "Minimiert beim Login starten",
            uinput_missing_hint: "/dev/uinput nicht beschreibbar — ausführen: sudo usermod -aG input $USER",
            presets_label: "Schnellprofile",
            preset_game: "Gaming 1080p60",
            preset_cinema: "Kino 4K 10-Bit",
            preset_low_bw: "Schwaches WLAN",
            lan_test: "Netzwerktest",
            lan_testing: "Teste...",
            apply_recommendation: "Empfohlene anwenden",
            recommendation_applied: "✓ Angewendet",
            recommended_settings: "Empfohlene Einstellungen",
            retest: "Erneut testen",
            metric_bandwidth: "Bandbreite",
            metric_latency: "Latenz (Ø/P95)",
            metric_jitter: "Jitter",
            network_test_no_target: "Suchen Sie zuerst einen TV oder geben Sie eine TV-IP für den Netzwerktest ein.",
            update_tv: "TV-Update",
            diag_log: "Diagnose-Log (logs/)",
            pin_label: "TV-Kopplungs-PIN (Optional)",
            pin_placeholder: "4-stellige PIN (falls am TV aktiv)",
            adaptive_bitrate: "Auto-Bitrate (ABR)",
            abr_on: "Aktiv",
            abr_off: "Aus",
            system_audio: "Systemaudio",
            audio_on: "Aktiv",
            audio_off: "Aus",
            adb_section_title: "TV-App über Netzwerk installieren (ADB)",
            adb_hint: "Aktivieren Sie Entwickleroptionen → USB-/Netzwerk-Debugging auf dem TV und scannen Sie das LAN oder geben Sie die IP ein.",
            adb_scan_btn: "ADB-TVs scannen",
            adb_scanning: "Netzwerk wird gescannt...",
            adb_no_devices: "Kein Android TV mit ADB-Port 5555 gefunden (IP unten manuell eingeben).",
            adb_tv_ip: "TV IP-Adresse",
            adb_apk_path: "APK-Dateipfad",
            adb_browse: "Durchsuchen",
            adb_need_apk: "TV-APK benötigt?",
            adb_download_apk: "Herunterladen",
            adb_copy_link: "Link kopieren",
            adb_link_copied: "✓ Kopiert",
            adb_all_releases: "Releases",
            adb_install_btn: "Auf TV installieren & starten",
            adb_installing: "Wird installiert...",
            adb_select: "Wählen",
            tab_cast: "Spiegeln",
            tab_adb: "TV-App (ADB)",
            tab_video: "Video",
            tab_audio: "Audio",
            tab_system: "Eingabe & System",
            stats_speed: "Rate",
            tray_ready: "Bereit",
            tray_start_cast: "Spiegeln starten",
            tray_cast_to: "Auf TV spiegeln",
            tray_no_tv: "Kein TV gefunden",
            tray_show_window: "LocalCast anzeigen",
            tray_hide_window: "Fenster ausblenden",
    tray_quit: "Beenden",
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum StreamState {
    #[default]
    Idle,
    WaitingForScreenSelection,
    Connecting {
        addr: String,
    },
    Streaming {
        target_name: String,
        encoder: String,
    },
    Reconnecting {
        addr: String,
        attempt: u32,
        max_attempts: u32,
    },
    Stopping,
    Stopped,
    Error,
}

impl StreamState {
    pub fn localize(&self, lang: Language) -> String {
        match (lang, self) {
            (_, StreamState::Idle) => String::new(),

            (Language::En, StreamState::WaitingForScreenSelection) => {
                "Waiting for screen selection...".to_string()
            }
            (Language::Tr, StreamState::WaitingForScreenSelection) => {
                "Ekran seçimi bekleniyor...".to_string()
            }
            (Language::De, StreamState::WaitingForScreenSelection) => {
                "Warte auf Bildschirmauswahl...".to_string()
            }

            (Language::En, StreamState::Connecting { addr }) => {
                format!("Connecting to TV ({})...", addr)
            }
            (Language::Tr, StreamState::Connecting { addr }) => {
                format!("TV'ye bağlanılıyor ({})...", addr)
            }
            (Language::De, StreamState::Connecting { addr }) => {
                format!("Verbinde mit TV ({})...", addr)
            }

            (
                Language::En,
                StreamState::Streaming {
                    target_name,
                    encoder,
                },
            ) => format!("Casting -> {} ({})", target_name, encoder),
            (
                Language::Tr,
                StreamState::Streaming {
                    target_name,
                    encoder,
                },
            ) => format!("Yansıtılıyor -> {} ({})", target_name, encoder),
            (
                Language::De,
                StreamState::Streaming {
                    target_name,
                    encoder,
                },
            ) => format!("Spiegeln -> {} ({})", target_name, encoder),

            (
                Language::En,
                StreamState::Reconnecting {
                    addr,
                    attempt,
                    max_attempts,
                },
            ) => format!(
                "Reconnecting to TV ({}) [{}/{}]...",
                addr, attempt, max_attempts
            ),
            (
                Language::Tr,
                StreamState::Reconnecting {
                    addr,
                    attempt,
                    max_attempts,
                },
            ) => format!(
                "TV'ye yeniden bağlanılıyor ({}) [{}/{}]...",
                addr, attempt, max_attempts
            ),
            (
                Language::De,
                StreamState::Reconnecting {
                    addr,
                    attempt,
                    max_attempts,
                },
            ) => format!(
                "Verbinde erneut mit TV ({}) [{}/{}]...",
                addr, attempt, max_attempts
            ),

            (Language::En, StreamState::Stopping) => "Stopping...".to_string(),
            (Language::Tr, StreamState::Stopping) => "Durduruluyor...".to_string(),
            (Language::De, StreamState::Stopping) => "Wird gestoppt...".to_string(),

            (Language::En, StreamState::Stopped) => "Stopped".to_string(),
            (Language::Tr, StreamState::Stopped) => "Durduruldu".to_string(),
            (Language::De, StreamState::Stopped) => "Gestoppt".to_string(),

            (Language::En, StreamState::Error) => "Error".to_string(),
            (Language::Tr, StreamState::Error) => "Hata".to_string(),
            (Language::De, StreamState::Error) => "Fehler".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamError {
    PortalUnavailable(String),
    PortalSessionFailed(String),
    PortalSelectSourcesFailed(String),
    PortalCancelled(String),
    PortalDenied(String),
    PortalNoStream,
    PipeWireFdOpenFailed(String),
    InvalidAddress(String),
    ConnectFailed { addr: String, detail: String },
    TvNoResponse(String),
    TvInvalidResponse(String),
    PinRequired(Option<String>),
    TvRejected(Option<String>),
    PipelineCreateFailed(String),
    PipelineStartFailed(String),
    GStreamerError(String),
    Internal(String),
}

impl StreamError {
    pub fn localize(&self, lang: Language) -> String {
        match (lang, self) {
            (Language::En, StreamError::PortalUnavailable(d)) => format!(
                "Failed to connect to XDG Desktop Portal ScreenCast service (is xdg-desktop-portal installed?): {}",
                d
            ),
            (Language::Tr, StreamError::PortalUnavailable(d)) => format!(
                "XDG Desktop Portal ScreenCast servisine bağlanılamadı (xdg-desktop-portal kurulu mu?): {}",
                d
            ),
            (Language::De, StreamError::PortalUnavailable(d)) => format!(
                "Verbindung zum XDG Desktop Portal ScreenCast-Dienst fehlgeschlagen (ist xdg-desktop-portal installiert?): {}",
                d
            ),

            (Language::En, StreamError::PortalSessionFailed(d)) => {
                format!("Failed to create ScreenCast session: {}", d)
            }
            (Language::Tr, StreamError::PortalSessionFailed(d)) => {
                format!("ScreenCast oturumu oluşturulamadı: {}", d)
            }
            (Language::De, StreamError::PortalSessionFailed(d)) => {
                format!("ScreenCast-Sitzung konnte nicht erstellt werden: {}", d)
            }

            (Language::En, StreamError::PortalSelectSourcesFailed(d)) => {
                format!("Failed to start screen source selection: {}", d)
            }
            (Language::Tr, StreamError::PortalSelectSourcesFailed(d)) => {
                format!("Ekran kaynağı seçimi başlatılamadı: {}", d)
            }
            (Language::De, StreamError::PortalSelectSourcesFailed(d)) => {
                format!("Auswahl der Bildschirmquelle fehlgeschlagen: {}", d)
            }

            (Language::En, StreamError::PortalCancelled(d)) => {
                format!("Screen sharing was cancelled by user or failed to start: {}", d)
            }
            (Language::Tr, StreamError::PortalCancelled(d)) => {
                format!("Ekran paylaşımı kullanıcı tarafından iptal edildi veya başlatılamadı: {}", d)
            }
            (Language::De, StreamError::PortalCancelled(d)) => {
                format!("Bildschirmfreigabe wurde abgebrochen oder konnte nicht gestartet werden: {}", d)
            }

            (Language::En, StreamError::PortalDenied(d)) => {
                format!("Screen sharing was not approved: {}", d)
            }
            (Language::Tr, StreamError::PortalDenied(d)) => {
                format!("Ekran paylaşımı onaylanmadı: {}", d)
            }
            (Language::De, StreamError::PortalDenied(d)) => {
                format!("Bildschirmfreigabe wurde nicht genehmigt: {}", d)
            }

            (Language::En, StreamError::PortalNoStream) => "No screen stream was selected".to_string(),
            (Language::Tr, StreamError::PortalNoStream) => "Hiçbir ekran akışı seçilmedi".to_string(),
            (Language::De, StreamError::PortalNoStream) => {
                "Kein Bildschirm-Stream ausgewählt".to_string()
            }

            (Language::En, StreamError::PipeWireFdOpenFailed(d)) => {
                format!("Failed to open PipeWire remote fd: {}", d)
            }
            (Language::Tr, StreamError::PipeWireFdOpenFailed(d)) => {
                format!("PipeWire remote fd açılamadı: {}", d)
            }
            (Language::De, StreamError::PipeWireFdOpenFailed(d)) => {
                format!("PipeWire-Remote-FD konnte nicht geöffnet werden: {}", d)
            }

            (Language::En, StreamError::InvalidAddress(d)) => {
                format!("Invalid IP/Port: {}", d)
            }
            (Language::Tr, StreamError::InvalidAddress(d)) => {
                format!("Geçersiz IP/Port: {}", d)
            }
            (Language::De, StreamError::InvalidAddress(d)) => {
                format!("Ungültige IP/Port-Adresse: {}", d)
            }

            (Language::En, StreamError::ConnectFailed { addr, detail }) => {
                format!("Failed to connect to {}: {}", addr, detail)
            }
            (Language::Tr, StreamError::ConnectFailed { addr, detail }) => {
                format!("{} adresine bağlanılamadı: {}", addr, detail)
            }
            (Language::De, StreamError::ConnectFailed { addr, detail }) => {
                format!("Verbindung zu {} fehlgeschlagen: {}", addr, detail)
            }

            (Language::En, StreamError::TvNoResponse(d)) => {
                format!("TV did not respond: {}", d)
            }
            (Language::Tr, StreamError::TvNoResponse(d)) => {
                format!("TV yanıt vermedi: {}", d)
            }
            (Language::De, StreamError::TvNoResponse(d)) => {
                format!("TV hat nicht geantwortet: {}", d)
            }

            (Language::En, StreamError::TvInvalidResponse(d)) => {
                format!("TV sent an invalid response: {}", d)
            }
            (Language::Tr, StreamError::TvInvalidResponse(d)) => {
                format!("TV geçersiz yanıt gönderdi: {}", d)
            }
            (Language::De, StreamError::TvInvalidResponse(d)) => {
                format!("TV hat eine ungültige Antwort gesendet: {}", d)
            }

            (Language::En, StreamError::PinRequired(reason)) => format!(
                "TV requires pairing PIN: {}",
                reason
                    .as_deref()
                    .unwrap_or("Enter the 4-digit PIN displayed on your TV")
            ),
            (Language::Tr, StreamError::PinRequired(reason)) => format!(
                "TV eşleştirme PIN kodu istiyor: {}",
                reason
                    .as_deref()
                    .unwrap_or("TV ekranındaki 4 haneli PIN kodunu girin")
            ),
            (Language::De, StreamError::PinRequired(reason)) => format!(
                "TV erfordert Kopplungs-PIN: {}",
                reason
                    .as_deref()
                    .unwrap_or("4-stellige PIN vom TV-Bildschirm eingeben")
            ),

            (Language::En, StreamError::TvRejected(reason)) => format!(
                "TV rejected the connection: {}",
                reason.as_deref().unwrap_or("Unknown error")
            ),
            (Language::Tr, StreamError::TvRejected(reason)) => format!(
                "TV bağlantıyı reddetti: {}",
                reason.as_deref().unwrap_or("Bilinmeyen hata")
            ),
            (Language::De, StreamError::TvRejected(reason)) => format!(
                "TV hat die Verbindung abgelehnt: {}",
                reason.as_deref().unwrap_or("Unbekannter Fehler")
            ),

            (Language::En, StreamError::PipelineCreateFailed(d)) => {
                format!("Failed to create GStreamer pipeline: {}", d)
            }
            (Language::Tr, StreamError::PipelineCreateFailed(d)) => {
                format!("GStreamer pipeline oluşturulamadı: {}", d)
            }
            (Language::De, StreamError::PipelineCreateFailed(d)) => {
                format!("GStreamer-Pipeline konnte nicht erstellt werden: {}", d)
            }

            (Language::En, StreamError::PipelineStartFailed(d)) => {
                format!("Failed to start GStreamer pipeline: {}", d)
            }
            (Language::Tr, StreamError::PipelineStartFailed(d)) => {
                format!("GStreamer başlatma hatası: {}", d)
            }
            (Language::De, StreamError::PipelineStartFailed(d)) => {
                format!("GStreamer-Startfehler: {}", d)
            }

            (Language::En, StreamError::GStreamerError(d)) => {
                format!("GStreamer error: {}", d)
            }
            (Language::Tr, StreamError::GStreamerError(d)) => {
                format!("GStreamer hatası: {}", d)
            }
            (Language::De, StreamError::GStreamerError(d)) => {
                format!("GStreamer-Fehler: {}", d)
            }

            (_, StreamError::Internal(d)) => d.clone(),
        }
    }
}

impl fmt::Display for StreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.localize(Language::En))
    }
}

impl std::error::Error for StreamError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdbStatus {
    Connecting { tv_ip: String },
    ApkNotFound { apk_path: String },
    AdbNotFound,
    WaitingForTvApproval { target: String },
    ConnectError { detail: String },
    ConnectFailed { target: String, detail: String },
    InstallingApk { apk_path: String },
    InstallError { detail: String },
    InstallFailed { detail: String },
    InstalledAndLaunched { tv_ip: String },
}

impl AdbStatus {
    pub fn localize(&self, lang: Language) -> String {
        match (lang, self) {
            (Language::En, AdbStatus::Connecting { tv_ip }) => {
                format!("Connecting to {} via ADB...", tv_ip)
            }
            (Language::Tr, AdbStatus::Connecting { tv_ip }) => {
                format!("ADB ile {} adresine bağlanılıyor...", tv_ip)
            }
            (Language::De, AdbStatus::Connecting { tv_ip }) => {
                format!("Verbinde per ADB mit {}...", tv_ip)
            }

            (Language::En, AdbStatus::ApkNotFound { apk_path }) => {
                format!("APK file not found: {}", apk_path)
            }
            (Language::Tr, AdbStatus::ApkNotFound { apk_path }) => {
                format!("APK dosyası bulunamadı: {}", apk_path)
            }
            (Language::De, AdbStatus::ApkNotFound { apk_path }) => {
                format!("APK-Datei nicht gefunden: {}", apk_path)
            }

            (Language::En, AdbStatus::AdbNotFound) => {
                "`adb` not found. Install with: sudo pacman -S android-tools".to_string()
            }
            (Language::Tr, AdbStatus::AdbNotFound) => {
                "Sistemde `adb` bulunamadı. Kurmak için: sudo pacman -S android-tools".to_string()
            }
            (Language::De, AdbStatus::AdbNotFound) => {
                "`adb` nicht gefunden. Installieren mit: sudo pacman -S android-tools".to_string()
            }

            (Language::En, AdbStatus::WaitingForTvApproval { target }) => format!(
                "Connecting to TV ({})... Accept the prompt on your TV screen if shown.",
                target
            ),
            (Language::Tr, AdbStatus::WaitingForTvApproval { target }) => format!(
                "TV'ye bağlanılıyor ({})... TV ekranında onay isterse kabul edin.",
                target
            ),
            (Language::De, AdbStatus::WaitingForTvApproval { target }) => format!(
                "Verbinde mit TV ({})... Bitte auf dem TV-Bildschirm bestätigen.",
                target
            ),

            (Language::En, AdbStatus::ConnectError { detail }) => {
                format!("adb connect error: {}", detail)
            }
            (Language::Tr, AdbStatus::ConnectError { detail }) => {
                format!("adb bağlantı hatası: {}", detail)
            }
            (Language::De, AdbStatus::ConnectError { detail }) => {
                format!("adb-Verbindungsfehler: {}", detail)
            }

            (_, AdbStatus::ConnectFailed { target, detail }) => {
                format!("ADB ({}): {}", target, detail)
            }

            (Language::En, AdbStatus::InstallingApk { apk_path }) => {
                format!("Installing APK to TV ({})...", apk_path)
            }
            (Language::Tr, AdbStatus::InstallingApk { apk_path }) => {
                format!("APK TV'ye yükleniyor ({})...", apk_path)
            }
            (Language::De, AdbStatus::InstallingApk { apk_path }) => {
                format!("Installiere APK auf TV ({})...", apk_path)
            }

            (Language::En, AdbStatus::InstallError { detail }) => {
                format!("adb install error: {}", detail)
            }
            (Language::Tr, AdbStatus::InstallError { detail }) => {
                format!("adb kurulum hatası: {}", detail)
            }
            (Language::De, AdbStatus::InstallError { detail }) => {
                format!("adb-Installationsfehler: {}", detail)
            }

            (Language::En, AdbStatus::InstallFailed { detail }) => {
                format!("APK install failed: {}", detail)
            }
            (Language::Tr, AdbStatus::InstallFailed { detail }) => {
                format!("APK kurulumu başarısız: {}", detail)
            }
            (Language::De, AdbStatus::InstallFailed { detail }) => {
                format!("APK-Installation fehlgeschlagen: {}", detail)
            }

            (Language::En, AdbStatus::InstalledAndLaunched { tv_ip }) => {
                format!("LocalCast TV installed and launched on {}!", tv_ip)
            }
            (Language::Tr, AdbStatus::InstalledAndLaunched { tv_ip }) => {
                format!("LocalCast TV yüklendi ve {} üzerinde başlatıldı!", tv_ip)
            }
            (Language::De, AdbStatus::InstalledAndLaunched { tv_ip }) => {
                format!(
                    "LocalCast TV wurde installiert und auf {} gestartet!",
                    tv_ip
                )
            }
        }
    }
}

impl BenchmarkPhase {
    pub fn localize(&self, lang: Language) -> &'static str {
        match (lang, self) {
            (Language::En, BenchmarkPhase::Connecting) => "Connecting to TV...",
            (Language::Tr, BenchmarkPhase::Connecting) => "TV'ye bağlanılıyor...",
            (Language::De, BenchmarkPhase::Connecting) => "Verbinde mit TV...",

            (Language::En, BenchmarkPhase::MeasuringLatency) => "Measuring latency & jitter...",
            (Language::Tr, BenchmarkPhase::MeasuringLatency) => {
                "Gecikme ve dalgalanma ölçülüyor..."
            }
            (Language::De, BenchmarkPhase::MeasuringLatency) => "Messe Latenz & Jitter...",

            (Language::En, BenchmarkPhase::MeasuringBandwidth) => "Measuring bandwidth...",
            (Language::Tr, BenchmarkPhase::MeasuringBandwidth) => "Bant genişliği ölçülüyor...",
            (Language::De, BenchmarkPhase::MeasuringBandwidth) => "Messe Bandbreite...",
        }
    }
}

impl NetworkQuality {
    pub fn localize(&self, lang: Language) -> &'static str {
        match (lang, self) {
            (Language::En, NetworkQuality::Excellent) => "Excellent",
            (Language::Tr, NetworkQuality::Excellent) => "Mükemmel",
            (Language::De, NetworkQuality::Excellent) => "Ausgezeichnet",

            (Language::En, NetworkQuality::Good) => "Good",
            (Language::Tr, NetworkQuality::Good) => "İyi",
            (Language::De, NetworkQuality::Good) => "Gut",

            (Language::En, NetworkQuality::Fair) => "Fair",
            (Language::Tr, NetworkQuality::Fair) => "Orta",
            (Language::De, NetworkQuality::Fair) => "Mittel",

            (Language::En, NetworkQuality::Weak) => "Weak",
            (Language::Tr, NetworkQuality::Weak) => "Zayıf",
            (Language::De, NetworkQuality::Weak) => "Schwach",
        }
    }
}

impl RecommendationReason {
    pub fn localize(&self, lang: Language) -> &'static str {
        match (lang, self) {
            (Language::En, RecommendationReason::ExcellentLink) => {
                "Fast, low-latency link — ideal for high bitrate and UDP+FEC low-latency streaming."
            }
            (Language::Tr, RecommendationReason::ExcellentLink) => {
                "Hızlı ve düşük gecikmeli bağlantı — yüksek bitrate ve UDP+FEC düşük gecikme için ideal."
            }
            (Language::De, RecommendationReason::ExcellentLink) => {
                "Schnelle Verbindung mit geringer Latenz — ideal für hohe Bitrate und UDP+FEC."
            }

            (Language::En, RecommendationReason::GoodLink) => {
                "Solid local network — smooth 60 FPS streaming with balanced bitrate works reliably."
            }
            (Language::Tr, RecommendationReason::GoodLink) => {
                "Sağlam yerel ağ — dengeli bitrate ile akıcı 60 FPS yayın için uygun."
            }
            (Language::De, RecommendationReason::GoodLink) => {
                "Stabiles lokales Netzwerk — flüssiges 60-FPS-Streaming mit ausgewogener Bitrate."
            }

            (Language::En, RecommendationReason::JitteryLink) => {
                "Latency spikes/jitter detected — TCP + Smooth mode + ABR recommended to prevent stutters."
            }
            (Language::Tr, RecommendationReason::JitteryLink) => {
                "Gecikme dalgalanması (jitter) tespit edildi — takılmayı önlemek için TCP + Akıcı mod + ABR önerilir."
            }
            (Language::De, RecommendationReason::JitteryLink) => {
                "Latenzschwankungen (Jitter) erkannt — TCP + Flüssig-Modus + ABR gegen Ruckler empfohlen."
            }

            (Language::En, RecommendationReason::LimitedBandwidth) => {
                "Moderate bandwidth — balanced resolution, bitrate, and efficient codec recommended."
            }
            (Language::Tr, RecommendationReason::LimitedBandwidth) => {
                "Sınırlı bant genişliği — dengeli çözünürlük, bitrate ve verimli kodek önerilir."
            }
            (Language::De, RecommendationReason::LimitedBandwidth) => {
                "Begrenzte Bandbreite — ausgewogene Auflösung, Bitrate und effizienter Codec empfohlen."
            }

            (Language::En, RecommendationReason::WeakLink) => {
                "Weak or congested network — 720p over TCP with ABR recommended to avoid freezes."
            }
            (Language::Tr, RecommendationReason::WeakLink) => {
                "Zayıf veya yoğun ağ — donmaları önlemek için TCP + ABR ile 720p yayın önerilir."
            }
            (Language::De, RecommendationReason::WeakLink) => {
                "Schwaches oder ausgelastetes Netzwerk — 720p über TCP mit ABR gegen Aussetzer empfohlen."
            }
        }
    }
}
