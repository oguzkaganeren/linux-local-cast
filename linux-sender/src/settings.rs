use crate::i18n::Language;
use crate::streamer::{AudioCodecChoice, CodecChoice, EncoderChoice, StreamMode, TransportChoice};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const FPS_OPTIONS: &[u32] = &[30, 60, 120];
pub const BITRATE_OPTIONS: &[u32] = &[6, 12, 18, 25, 40];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResolutionPreset {
    #[serde(rename = "native")]
    Native,
    #[serde(rename = "720p")]
    Hd720,
    #[serde(rename = "1080p")]
    Fhd1080,
    #[serde(rename = "1440p")]
    Qhd1440,
    #[serde(rename = "4k")]
    Uhd4k,
}

impl ResolutionPreset {
    /// Returns `None` for `Native` (resolved dynamically from the Wayland portal stream size).
    pub fn dims(&self) -> Option<(u32, u32)> {
        match self {
            Self::Native => None,
            Self::Hd720 => Some((1280, 720)),
            Self::Fhd1080 => Some((1920, 1080)),
            Self::Qhd1440 => Some((2560, 1440)),
            Self::Uhd4k => Some((3840, 2160)),
        }
    }

    pub fn short_label(&self) -> &'static str {
        match self {
            Self::Native => "Native",
            Self::Hd720 => "720p",
            Self::Fhd1080 => "1080p",
            Self::Qhd1440 => "1440p",
            Self::Uhd4k => "4K",
        }
    }
}

fn default_lang() -> Language {
    Language::detect_system()
}

fn default_resolution() -> ResolutionPreset {
    ResolutionPreset::Fhd1080
}

fn default_fps() -> u32 {
    60
}

fn default_bitrate_mbps() -> u32 {
    12
}

fn default_audio_enabled() -> bool {
    true
}

fn default_encoder() -> EncoderChoice {
    EncoderChoice::Auto
}

fn default_codec() -> CodecChoice {
    CodecChoice::Auto
}

fn default_mode() -> StreamMode {
    StreamMode::Game
}

fn default_adaptive_bitrate() -> bool {
    true
}

fn default_transport() -> TransportChoice {
    TransportChoice::Tcp
}

fn default_audio_codec() -> AudioCodecChoice {
    AudioCodecChoice::Auto
}

fn default_color_10bit() -> bool {
    false
}

fn default_hdr10() -> bool {
    false
}

fn default_encrypt() -> bool {
    false
}

fn default_virtual_display() -> bool {
    false
}

fn default_remote_input_enabled() -> bool {
    true
}

fn default_remember_screen() -> bool {
    true
}

fn default_auto_reconnect() -> bool {
    true
}

fn default_mute_pc_while_casting() -> bool {
    false
}

fn default_gamepad_enabled() -> bool {
    true
}

fn default_diag_log() -> bool {
    false
}

pub fn generate_client_id() -> String {
    let mut bytes = [0u8; 16];
    let mut filled: bool;
    #[cfg(not(target_os = "linux"))]
    {
        filled = false;
    }
    #[cfg(target_os = "linux")]
    {
        let mut offset = 0usize;
        while offset < bytes.len() {
            let rc = unsafe {
                libc::getrandom(
                    bytes[offset..].as_mut_ptr() as *mut libc::c_void,
                    bytes.len() - offset,
                    0,
                )
            };
            if rc > 0 {
                offset += rc as usize;
            } else {
                break;
            }
        }
        filled = offset == bytes.len();
    }
    if !filled {
        if let Ok(mut f) = fs::File::open("/dev/urandom") {
            use std::io::Read;
            filled = f.read_exact(&mut bytes).is_ok();
        }
    }
    if filled {
        let mut hex = String::with_capacity(3 + bytes.len() * 2);
        hex.push_str("lc-");
        for b in bytes {
            use std::fmt::Write as _;
            let _ = write!(hex, "{:02x}", b);
        }
        hex
    } else {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("lc-{:x}-{:x}", nanos, std::process::id())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    #[serde(default = "default_lang")]
    pub lang: Language,
    #[serde(default = "default_resolution")]
    pub resolution: ResolutionPreset,
    #[serde(default = "default_fps")]
    pub fps: u32,
    #[serde(default = "default_bitrate_mbps")]
    pub bitrate_mbps: u32,
    #[serde(default = "default_audio_enabled")]
    pub audio_enabled: bool,
    #[serde(default = "default_encoder")]
    pub encoder: EncoderChoice,
    #[serde(default = "default_codec")]
    pub codec: CodecChoice,
    #[serde(default = "default_mode")]
    pub mode: StreamMode,
    #[serde(default = "default_transport")]
    pub transport: TransportChoice,
    #[serde(default = "default_audio_codec")]
    pub audio_codec: AudioCodecChoice,
    #[serde(default = "default_color_10bit")]
    pub color_10bit: bool,
    #[serde(default = "default_hdr10")]
    pub hdr10: bool,
    #[serde(default = "default_encrypt")]
    pub encrypt: bool,
    #[serde(default = "default_virtual_display")]
    pub virtual_display: bool,
    #[serde(default = "default_adaptive_bitrate")]
    pub adaptive_bitrate: bool,
    #[serde(default = "default_remember_screen")]
    pub remember_screen: bool,
    #[serde(default)]
    pub portal_restore_token: Option<String>,
    #[serde(default = "default_auto_reconnect")]
    pub auto_reconnect: bool,
    #[serde(default = "default_mute_pc_while_casting")]
    pub mute_pc_while_casting: bool,
    #[serde(default)]
    pub audio_app_filter: String,
    #[serde(default = "default_gamepad_enabled")]
    pub gamepad_enabled: bool,
    #[serde(default = "default_remote_input_enabled")]
    pub remote_input_enabled: bool,
    #[serde(default = "default_diag_log")]
    pub diag_log: bool,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub manual_ip: String,
    #[serde(default)]
    pub adb_tv_ip: String,
    #[serde(default)]
    pub adb_apk_path: String,
    #[serde(default)]
    pub pair_tokens: std::collections::HashMap<String, String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            lang: default_lang(),
            resolution: default_resolution(),
            fps: default_fps(),
            bitrate_mbps: default_bitrate_mbps(),
            audio_enabled: default_audio_enabled(),
            encoder: default_encoder(),
            codec: default_codec(),
            mode: default_mode(),
            transport: default_transport(),
            audio_codec: default_audio_codec(),
            color_10bit: default_color_10bit(),
            hdr10: default_hdr10(),
            encrypt: default_encrypt(),
            virtual_display: default_virtual_display(),
            adaptive_bitrate: default_adaptive_bitrate(),
            remember_screen: default_remember_screen(),
            portal_restore_token: None,
            auto_reconnect: default_auto_reconnect(),
            mute_pc_while_casting: default_mute_pc_while_casting(),
            audio_app_filter: String::new(),
            gamepad_enabled: default_gamepad_enabled(),
            remote_input_enabled: default_remote_input_enabled(),
            diag_log: default_diag_log(),
            client_id: String::new(),
            manual_ip: String::new(),
            adb_tv_ip: String::new(),
            adb_apk_path: String::new(),
            pair_tokens: std::collections::HashMap::new(),
        }
    }
}

impl AppSettings {
    fn sanitized(mut self) -> Self {
        if !FPS_OPTIONS.contains(&self.fps) {
            self.fps = default_fps();
        }
        if !BITRATE_OPTIONS.contains(&self.bitrate_mbps) {
            self.bitrate_mbps = default_bitrate_mbps();
        }
        if self.hdr10 {
            self.color_10bit = true;
        }
        self.client_id = self.client_id.trim().to_string();
        self.manual_ip = self.manual_ip.trim().to_string();
        self.adb_tv_ip = self.adb_tv_ip.trim().to_string();
        self.adb_apk_path = self.adb_apk_path.trim().to_string();
        self.audio_app_filter = self.audio_app_filter.trim().to_string();
        self.portal_restore_token = self
            .portal_restore_token
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(ToOwned::to_owned);
        self.pair_tokens = self
            .pair_tokens
            .into_iter()
            .filter_map(|(k, v)| {
                let k = k.trim().to_string();
                let v = v.trim().to_string();
                if k.is_empty() || v.is_empty() {
                    None
                } else {
                    Some((k, v))
                }
            })
            .collect();
        self
    }
}

pub fn config_path() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_absolute() {
                return Some(p.join("localcast").join("settings.json"));
            }
        }
    }
    std::env::var_os("HOME").map(|home| {
        PathBuf::from(home)
            .join(".config")
            .join("localcast")
            .join("settings.json")
    })
}

pub fn load() -> AppSettings {
    match config_path() {
        Some(path) => load_from(&path),
        None => {
            log::warn!("Could not determine config directory; using default settings");
            AppSettings::default()
        }
    }
}

pub fn load_from(path: &Path) -> AppSettings {
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return AppSettings::default();
        }
        Err(err) => {
            log::warn!("Failed to read settings from {}: {}", path.display(), err);
            return AppSettings::default();
        }
    };

    match serde_json::from_str::<AppSettings>(&raw) {
        Ok(parsed) => parsed.sanitized(),
        Err(err) => {
            log::warn!(
                "Failed to parse settings from {}: {}; falling back to defaults",
                path.display(),
                err
            );
            AppSettings::default()
        }
    }
}

pub fn save(settings: &AppSettings) {
    let Some(path) = config_path() else {
        log::warn!("Could not determine config directory; skipping settings save");
        return;
    };
    if let Err(err) = save_to(&path, settings) {
        log::warn!("Failed to save settings to {}: {}", path.display(), err);
    }
}

fn ensure_parent_dir(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    Ok(())
}

pub fn save_to(path: &Path, settings: &AppSettings) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    ensure_parent_dir(path)?;

    let json = serde_json::to_string_pretty(settings)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_name = format!(
        "{}.tmp.{}.{}.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("settings.json"),
        std::process::id(),
        seq,
        nanos
    );
    let tmp_path = path.with_file_name(tmp_name);

    let write_res = (|| -> std::io::Result<()> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(json.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

static HAS_PAIR_TOKENS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static HAS_PAIR_TOKENS_INIT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn get_pair_token_for(device_id: Option<&str>, target_ip: &str) -> Option<String> {
    let s = load();
    HAS_PAIR_TOKENS.store(
        !s.pair_tokens.is_empty(),
        std::sync::atomic::Ordering::Relaxed,
    );
    HAS_PAIR_TOKENS_INIT.store(true, std::sync::atomic::Ordering::Release);
    if let Some(id) = device_id.map(str::trim).filter(|id| !id.is_empty()) {
        if let Some(tok) = s.pair_tokens.get(&format!("id:{}", id)) {
            return Some(tok.clone());
        }
    }
    s.pair_tokens.get(target_ip.trim()).cloned()
}

pub fn save_pair_token_for(device_id: Option<&str>, target_ip: &str, token: &str) {
    let token = token.trim();
    let id = device_id.map(str::trim).filter(|id| !id.is_empty());
    let ip_key = target_ip.trim();
    if token.is_empty() || (id.is_none() && ip_key.is_empty()) {
        return;
    }
    let mut s = load();
    if let Some(id) = id {
        s.pair_tokens
            .insert(format!("id:{}", id), token.to_string());
        if !ip_key.is_empty() {
            s.pair_tokens.remove(ip_key);
        }
    } else {
        s.pair_tokens.insert(ip_key.to_string(), token.to_string());
    }
    HAS_PAIR_TOKENS.store(
        !s.pair_tokens.is_empty(),
        std::sync::atomic::Ordering::Relaxed,
    );
    HAS_PAIR_TOKENS_INIT.store(true, std::sync::atomic::Ordering::Release);
    save(&s);
}

pub fn clear_all_pair_tokens() {
    let mut s = load();
    if !s.pair_tokens.is_empty() {
        s.pair_tokens.clear();
        save(&s);
    }
    HAS_PAIR_TOKENS.store(false, std::sync::atomic::Ordering::Relaxed);
    HAS_PAIR_TOKENS_INIT.store(true, std::sync::atomic::Ordering::Release);
}

pub fn has_pair_tokens() -> bool {
    if !HAS_PAIR_TOKENS_INIT.load(std::sync::atomic::Ordering::Acquire) {
        let has = !load().pair_tokens.is_empty();
        HAS_PAIR_TOKENS.store(has, std::sync::atomic::Ordering::Relaxed);
        HAS_PAIR_TOKENS_INIT.store(true, std::sync::atomic::Ordering::Release);
        return has;
    }
    HAS_PAIR_TOKENS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_settings_path(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir()
            .join(format!(
                "localcast-test-{}-{}-{}",
                tag,
                std::process::id(),
                nanos
            ))
            .join("settings.json")
    }

    #[test]
    fn roundtrip_preserves_all_saved_settings() {
        let path = temp_settings_path("roundtrip");
        let saved = AppSettings {
            lang: Language::Tr,
            resolution: ResolutionPreset::Uhd4k,
            fps: 30,
            bitrate_mbps: 40,
            audio_enabled: false,
            encoder: EncoderChoice::Nvenc,
            codec: CodecChoice::H265,
            mode: StreamMode::Smooth,
            transport: TransportChoice::Tcp,
            audio_codec: AudioCodecChoice::Opus,
            color_10bit: true,
            hdr10: true,
            encrypt: true,
            virtual_display: true,
            adaptive_bitrate: false,
            remember_screen: true,
            portal_restore_token: Some("tok-123".to_string()),
            auto_reconnect: false,
            mute_pc_while_casting: true,
            audio_app_filter: "Counter-Strike 2".to_string(),
            gamepad_enabled: false,
            remote_input_enabled: false,
            diag_log: true,
            client_id: "lc-test-id".to_string(),
            manual_ip: "192.168.1.42".to_string(),
            adb_tv_ip: "192.168.1.50".to_string(),
            adb_apk_path: "/tmp/localcast-tv.apk".to_string(),
            pair_tokens: std::collections::HashMap::new(),
        };

        save_to(&path, &saved).expect("save settings");
        let loaded = load_from(&path);
        assert_eq!(loaded, saved);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn partial_and_invalid_values_fall_back_safely() {
        let path = temp_settings_path("partial");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"{"lang":"de","resolution":"1440p","fps":144,"bitrate_mbps":999,"audio_enabled":false}"#,
        )
        .unwrap();

        let loaded = load_from(&path);
        assert_eq!(loaded.lang, Language::De);
        assert_eq!(loaded.resolution, ResolutionPreset::Qhd1440);
        assert_eq!(loaded.fps, 60);
        assert_eq!(loaded.bitrate_mbps, 12);
        assert!(!loaded.audio_enabled);
        assert_eq!(loaded.encoder, EncoderChoice::Auto);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn sanitized_enforces_hdr10_10bit_and_trims_string_fields() {
        let path = temp_settings_path("sanitize");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"{"hdr10":true,"color_10bit":false,"manual_ip":" 192.168.1.42 ","adb_tv_ip":" 192.168.1.50\n","client_id":"  lc-abc  ","audio_app_filter":"  Firefox  ","portal_restore_token":"   ","pair_tokens":{" id:tv1 ":" tok-1 ","":"bad","id:empty":"   "}}"#,
        )
        .unwrap();

        let loaded = load_from(&path);
        assert!(loaded.hdr10);
        assert!(loaded.color_10bit);
        assert_eq!(loaded.manual_ip, "192.168.1.42");
        assert_eq!(loaded.adb_tv_ip, "192.168.1.50");
        assert_eq!(loaded.client_id, "lc-abc");
        assert_eq!(loaded.audio_app_filter, "Firefox");
        assert_eq!(loaded.portal_restore_token, None);
        assert_eq!(loaded.pair_tokens.len(), 1);
        assert_eq!(
            loaded.pair_tokens.get("id:tv1").map(String::as_str),
            Some("tok-1")
        );

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn corrupt_json_returns_defaults() {
        let path = temp_settings_path("corrupt");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{ not valid json").unwrap();

        let loaded = load_from(&path);
        assert_eq!(loaded, AppSettings::default());

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn save_to_enforces_owner_only_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_settings_path("perms");
        save_to(&path, &AppSettings::default()).expect("save settings");
        let file_mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        let dir_mode = fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);
        assert_eq!(dir_mode, 0o700);
        assert!(ensure_parent_dir(Path::new("settings.json")).is_ok());
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
}
