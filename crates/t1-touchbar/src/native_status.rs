//! Native desktop status for the MacBookPro13,3 (GNOME + PipeWire) and the
//! MacBookPro15,1 (T2, KDE Plasma + PipeWire), replacing the
//! provider script's `status` operation that used to be spawned every second.
//!
//! - audio: a PulseAudio-protocol client (`pipewire-pulse`); one connection is
//!   subscribed to sink/source/server events and wakes only when they change, a
//!   second one answers the queries;
//! - D-Bus (`zbus`): one session connection kept open, short call timeout: display
//!   power (Mutter), MPRIS player, Night Light; one system connection for the
//!   active power profile (`power-profiles-daemon`);
//! - display and keyboard backlight levels: read from sysfs;
//! - GNOME settings (automatic brightness, EasyEffects bypass): read with `gsettings`
//!   only when the dconf database file changes;
//! - calls: an application recording from the microphone (its stream), and the
//!   virtual camera state written by `facetime-auto` in `$XDG_RUNTIME_DIR`, or,
//!   without it (T2), the `uvcvideo` module reference count (camera opened).
//!
//! On KDE (KWin on the session bus) the GNOME-only sources are replaced: display
//! power from the internal panel's DRM `dpms` attribute, Night Color from KWin.
//!
//! Any missing piece makes [`NativeStatus::status`] return `None`, and the caller
//! falls back to the provider script. Actions stay in the script: they only run on
//! a key press.

use std::collections::HashMap;
use std::ffi::CString;
use std::io::BufReader;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command as Process;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use pulseaudio::protocol::{self, Command, Prop, SubscriptionMask};
use zbus::blocking::Connection;
use zbus::blocking::fdo::{DBusProxy, PropertiesProxy};
use zbus::names::InterfaceName;
use zbus::zvariant::OwnedValue;

use crate::desktop_provider::{DesktopCapabilities, DesktopState, IdleLevel, OutputKind};
use crate::stock_slice::{CallApp, ColorTheme, PowerProfile};

const DBUS_TIMEOUT: Duration = Duration::from_millis(300);
const PLAYER_LIST_TTL: Duration = Duration::from_secs(5);
const AUDIO_RETRY: Duration = Duration::from_secs(2);
/// KWin's default day colour temperature: below it, night color is warming the screen.
const KDE_DAY_TEMPERATURE: u32 = 6_500;
const DISPLAY_BACKLIGHT: &str = "/sys/class/backlight/gmux_backlight";
const KEYBOARD_BACKLIGHT: &str = "/sys/class/leds/spi::kbd_backlight";
const LED_CLASS: &str = "/sys/class/leds";
const DRM_CLASS: &str = "/sys/class/drm";
const PLAYER_PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER_INTERFACE: &str = "org.mpris.MediaPlayer2.Player";

/// Default sink and source, as last reported by the sound server.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct AudioState {
    volume: u8,
    muted: bool,
    mic_muted: Option<bool>,
    kind: OutputKind,
    /// EasyEffects is running (its virtual sink exists).
    effects_present: bool,
    /// Application recording from the microphone.
    call: Option<CallApp>,
}

#[derive(Debug, Default)]
struct SettingsCache {
    stamp: Option<SystemTime>,
    checked: bool,
    auto_brightness: Option<bool>,
    effects_bypassed: Option<bool>,
    /// GNOME `org.gnome.desktop.interface color-scheme` (light or dark).
    gnome_theme: Option<ColorTheme>,
}

/// Status source kept alive for the renderer's lifetime.
pub struct NativeStatus {
    audio: Arc<Mutex<Option<AudioState>>>,
    bus: Connection,
    /// System bus, for `power-profiles-daemon`; `None` if it cannot be reached.
    system_bus: Option<Connection>,
    player: Option<String>,
    player_checked: Option<Instant>,
    settings: SettingsCache,
    dconf: PathBuf,
    runtime: Option<PathBuf>,
    /// Keyboard backlight LED (`spi::kbd_backlight` on the T1, `:white:kbd_backlight` on the T2).
    keyboard_backlight: PathBuf,
    /// `dpms` attribute of the internal panel, for KDE.
    panel_dpms: Option<PathBuf>,
    /// KWin (KDE) or Mutter (GNOME) seen on the bus; `None` until one appears.
    kde: Option<bool>,
    /// Battery `charge_control_end_threshold` (T2: SMC charge limit), if any.
    charge_limit: Option<PathBuf>,
    /// `kdeglobals`, read again only when written: colour theme of KDE.
    kdeglobals: PathBuf,
    theme: (Option<SystemTime>, Option<ColorTheme>),
}

impl NativeStatus {
    /// Connects to the session bus and starts the audio thread; `None` when the
    /// session bus or the sound server socket is unavailable.
    #[must_use]
    pub fn start() -> Option<Self> {
        pulseaudio::socket_path_from_env()?;
        let bus = zbus::blocking::connection::Builder::session()
            .ok()?
            .method_timeout(DBUS_TIMEOUT)
            .build()
            .ok()?;
        let audio = Arc::new(Mutex::new(None));
        let shared = Arc::clone(&audio);
        thread::Builder::new()
            .name("t1-native-audio".into())
            .spawn(move || audio_thread(&shared))
            .ok()?;
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
        let system_bus = zbus::blocking::connection::Builder::system()
            .ok()
            .and_then(|builder| builder.method_timeout(DBUS_TIMEOUT).build().ok());
        Some(Self {
            audio,
            bus,
            system_bus,
            player: None,
            player_checked: None,
            settings: SettingsCache::default(),
            dconf: config.join("dconf/user"),
            runtime: std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
            keyboard_backlight: keyboard_backlight_dir(),
            panel_dpms: panel_dpms_path(),
            kde: None,
            charge_limit: charge_limit_path(),
            kdeglobals: config.join("kdeglobals"),
            theme: (None, None),
        })
    }

    /// Current desktop state, or `None` while the sound server is not answering
    /// (the caller then asks the provider script).
    pub fn status(&mut self) -> Option<DesktopState> {
        let audio = (*self.audio.lock().ok()?)?;
        self.refresh_settings();
        let mut capabilities = DesktopCapabilities::AUDIO
            | DesktopCapabilities::LEVEL_FEEDBACK
            | DesktopCapabilities::DISPLAY_POWER;
        let mut state = DesktopState {
            volume: Some(audio.volume),
            muted: audio.muted,
            display_off: self.display_off(),
            display_brightness: backlight_percent(Path::new(DISPLAY_BACKLIGHT)),
            keyboard_backlight: backlight_percent(&self.keyboard_backlight),
            external_output: audio.kind != OutputKind::Speakers,
            night_light: self.night_light(),
            // `None`: no GNOME automatic brightness (KDE has none).
            auto_brightness: self.settings.auto_brightness,
            mic_muted: audio.mic_muted,
            output_kind: Some(audio.kind),
            effects: audio
                .effects_present
                .then_some(self.settings.effects_bypassed.map(|bypassed| !bypassed))
                .flatten(),
            call: audio.call,
            camera_live: self.camera_live(),
            camera_blocked: self
                .runtime
                .as_ref()
                .is_some_and(|dir| dir.join("facetime-auto.off").exists()),
            no_camera_switch: std::env::var_os("HOME")
                .is_none_or(|home| !std::path::Path::new(&home).join(".local/bin/facetime-auto").exists()),
            power_profile: self.power_profile(),
            // 0 = no limit set (charges to 100 %), like 100.
            full_charge: self
                .charge_limit
                .as_deref()
                .and_then(read_number)
                .map(|limit| limit == 0 || limit >= 100),
            theme: self.theme(),
            headset_battery: headset_battery(Path::new(POWER_SUPPLY_CLASS)),
            idle: self.idle(),
            ..DesktopState::default()
        };
        if self.player_state(&mut state) {
            capabilities = capabilities | DesktopCapabilities::MEDIA;
        }
        state.capabilities = capabilities;
        Some(state)
    }

    fn property(&self, destination: &str, path: &str, interface: &str, name: &str) -> Option<OwnedValue> {
        property_on(&self.bus, destination, path, interface, name)
    }

    fn power_profile(&self) -> Option<PowerProfile> {
        let value = property_on(
            self.system_bus.as_ref()?,
            "org.freedesktop.UPower.PowerProfiles",
            "/org/freedesktop/UPower/PowerProfiles",
            "org.freedesktop.UPower.PowerProfiles",
            "ActiveProfile",
        )?;
        PowerProfile::from_name(&String::try_from(value).ok()?)
    }

    /// `facetime-auto` writes `camera` while it feeds the real camera (T1).
    /// Without it (T2: plain UVC camera), the camera is live while a program
    /// holds a `uvcvideo` device open: each open file takes a module reference.
    fn camera_live(&self) -> bool {
        if let Some(state) = self
            .runtime
            .as_ref()
            .and_then(|dir| std::fs::read_to_string(dir.join("facetime-auto.state")).ok())
        {
            return state.trim() == "camera";
        }
        read_number(std::path::Path::new("/sys/module/uvcvideo/refcnt")).is_some_and(|count| count > 0)
    }

    /// GNOME idle monitor (keyboard, pointer, keys sent by the bar): inactivity as a
    /// panel level; `Active` when it cannot be read (Mutter missing). KDE has no idle
    /// time on the bus (`GetSessionIdleTime` is not supported under Wayland): there,
    /// `t1-idle` (swayidle, `ext-idle-notify` of KWin) writes the level in
    /// `$XDG_RUNTIME_DIR/t1-idle` and removes it on activity.
    fn idle(&mut self) -> IdleLevel {
        if self.kde() {
            return self
                .runtime
                .as_ref()
                .and_then(|dir| std::fs::read_to_string(dir.join("t1-idle")).ok())
                .map_or(IdleLevel::Active, |text| idle_from_file(&text));
        }
        self.bus
            .call_method(
                Some("org.gnome.Mutter.IdleMonitor"),
                "/org/gnome/Mutter/IdleMonitor/Core",
                Some("org.gnome.Mutter.IdleMonitor"),
                "GetIdletime",
                &(),
            )
            .ok()
            .and_then(|reply| reply.body().deserialize::<u64>().ok())
            .map_or(IdleLevel::Active, |millis| IdleLevel::after(Duration::from_millis(millis)))
    }

    /// Mutter reports the desktop display powered down (`PowerSaveMode` ≠ 0).
    fn display_off(&mut self) -> bool {
        if self.kde() {
            return self
                .panel_dpms
                .as_ref()
                .and_then(|path| std::fs::read_to_string(path).ok())
                .is_some_and(|state| state.trim() == "Off");
        }
        self.property(
            "org.gnome.Mutter.DisplayConfig",
            "/org/gnome/Mutter/DisplayConfig",
            "org.gnome.Mutter.DisplayConfig",
            "PowerSaveMode",
        )
        .and_then(|value| i32::try_from(value).ok())
        .is_some_and(|mode| mode != 0)
    }

    fn night_light(&mut self) -> bool {
        if self.kde() {
            let flag = |name| {
                self.property(
                    "org.kde.KWin.NightLight",
                    "/org/kde/KWin/NightLight",
                    "org.kde.KWin.NightLight",
                    name,
                )
                .and_then(|value| bool::try_from(value).ok())
            };
            // Lit while the screen is (or is turning) warm: target below the day temperature. In the
            // schedule mode (KWin 6.6 « DarkLight ») night color is `enabled` all day long without
            // any visible effect, and `running` stays true for the seconds of the fade back to day.
            let warm = self
                .property(
                    "org.kde.KWin.NightLight",
                    "/org/kde/KWin/NightLight",
                    "org.kde.KWin.NightLight",
                    "targetTemperature",
                )
                .and_then(|value| u32::try_from(value).ok())
                .is_some_and(|kelvin| kelvin < KDE_DAY_TEMPERATURE);
            return warm && !flag("inhibited").unwrap_or(false);
        }
        self.property(
            "org.gnome.SettingsDaemon.Color",
            "/org/gnome/SettingsDaemon/Color",
            "org.gnome.SettingsDaemon.Color",
            "NightLightActive",
        )
        .and_then(|value| bool::try_from(value).ok())
        .unwrap_or(false)
    }

    /// MPRIS player on the bus, the playing one first (list re-read every few seconds), with its
    /// playback state and track position. Returns whether a player answered.
    fn player_state(&mut self, state: &mut DesktopState) -> bool {
        let stale = self
            .player_checked
            .is_none_or(|at| at.elapsed() >= PLAYER_LIST_TTL);
        if stale || self.player.is_none() && self.player_checked.is_none() {
            let players: Vec<String> = DBusProxy::new(&self.bus)
                .ok()
                .and_then(|proxy| proxy.list_names().ok())
                .map(|names| {
                    names
                        .into_iter()
                        .map(|name| name.to_string())
                        .filter(|name| name.starts_with("org.mpris.MediaPlayer2."))
                        .collect()
                })
                .unwrap_or_default();
            // the one playing (a paused Plexamp must not hide a video), else the one
            // followed so far, else the first
            let playing = players.iter().find(|name| {
                self.property(name, PLAYER_PATH, PLAYER_INTERFACE, "PlaybackStatus")
                    .and_then(|value| String::try_from(value).ok())
                    .is_some_and(|status| status == "Playing")
            });
            self.player = playing
                .or_else(|| players.iter().find(|name| self.player.as_ref() == Some(*name)))
                .or_else(|| players.first())
                .cloned();
            self.player_checked = Some(Instant::now());
        }
        PLEXAMP.store(
            self.player.as_deref() == Some("org.mpris.MediaPlayer2.Plexamp"),
            std::sync::atomic::Ordering::Relaxed,
        );
        let Some(player) = self.player.clone() else {
            publish_now_playing(None);
            return false;
        };
        let Some(status) = self
            .property(&player, PLAYER_PATH, PLAYER_INTERFACE, "PlaybackStatus")
            .and_then(|value| String::try_from(value).ok())
        else {
            // player gone: look again on the next poll
            publish_now_playing(None);
            self.player = None;
            self.player_checked = None;
            return false;
        };
        state.playing = match status.as_str() {
            "Playing" => Some(true),
            "Paused" | "Stopped" => Some(false),
            _ => None,
        };
        let position = self
            .property(&player, PLAYER_PATH, PLAYER_INTERFACE, "Position")
            .and_then(|value| i64::try_from(value).ok())
            .and_then(|micros| u64::try_from(micros).ok());
        let metadata = self
            .property(&player, PLAYER_PATH, PLAYER_INTERFACE, "Metadata")
            .and_then(|value| HashMap::<String, OwnedValue>::try_from(value).ok());
        let length = metadata
            .as_ref()
            .and_then(|metadata| metadata.get("mpris:length").and_then(track_length));
        publish_now_playing(metadata.as_ref().and_then(track_label));
        if let (Some(position), Some(length)) = (position, length)
            && length > 0
        {
            state.track_position_ms = Some(position / 1_000);
            state.track_length_ms = Some(length / 1_000);
        }
        true
    }

    /// KDE when KWin owns its name on the session bus, GNOME when Mutter does;
    /// asked again on each call until one of them is seen.
    fn kde(&mut self) -> bool {
        if let Some(kde) = self.kde {
            return kde;
        }
        let Ok(proxy) = DBusProxy::new(&self.bus) else {
            return false;
        };
        let owned = |name: &'static str| {
            zbus::names::BusName::try_from(name)
                .ok()
                .and_then(|name| proxy.name_has_owner(name).ok())
                .unwrap_or(false)
        };
        if owned("org.kde.KWin") {
            self.kde = Some(true);
        } else if owned("org.gnome.Mutter.DisplayConfig") {
            self.kde = Some(false);
        }
        self.kde.unwrap_or(false)
    }

    /// KDE colour theme from `kdeglobals` (`[KDE]` `AutomaticLookAndFeel`, `LookAndFeelPackage`),
    /// read again only when the file was written. On GNOME: `auto` while the
    /// `t1bridge/theme-auto` marker exists (set by the desktop provider, which switches
    /// `color-scheme` on a schedule), else `color-scheme` read with the other GNOME settings.
    fn theme(&mut self) -> Option<ColorTheme> {
        if !self.kde() {
            let marker = self.dconf.parent()?.parent()?.join("t1bridge/theme-auto");
            if marker.exists() {
                return Some(ColorTheme::Auto);
            }
            self.refresh_settings();
            return self.settings.gnome_theme;
        }
        let stamp = std::fs::metadata(&self.kdeglobals).and_then(|meta| meta.modified()).ok()?;
        if self.theme.0 != Some(stamp) {
            let text = std::fs::read_to_string(&self.kdeglobals).ok()?;
            self.theme = (Some(stamp), Some(theme_from_kdeglobals(&text)));
        }
        self.theme.1
    }

    /// Re-reads the GNOME settings only when the dconf database was written
    /// (once only if there is no dconf database).
    fn refresh_settings(&mut self) {
        let stamp = std::fs::metadata(&self.dconf).and_then(|meta| meta.modified()).ok();
        if stamp == self.settings.stamp && self.settings.checked {
            return;
        }
        self.settings.checked = true;
        self.settings.stamp = stamp;
        self.settings.auto_brightness =
            gsettings_flag("org.gnome.settings-daemon.plugins.power", "ambient-enabled");
        self.settings.effects_bypassed = gsettings_flag("com.github.wwmm.easyeffects", "bypass");
        self.settings.gnome_theme = gsettings_string("org.gnome.desktop.interface", "color-scheme")
            .map(|scheme| theme_from_color_scheme(&scheme));
    }
}

/// Colour theme of a `kdeglobals` file: automatic switching first, then the
/// global theme package (« …dark… » = dark, anything else = light).
fn theme_from_kdeglobals(text: &str) -> ColorTheme {
    let mut in_kde = false;
    let (mut automatic, mut package) = (false, String::new());
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_kde = line == "[KDE]";
        } else if in_kde {
            match line.split_once('=') {
                Some(("AutomaticLookAndFeel", value)) => automatic = value.trim() == "true",
                Some(("LookAndFeelPackage", value)) => package = value.trim().to_ascii_lowercase(),
                _ => {}
            }
        }
    }
    if automatic {
        ColorTheme::Auto
    } else if package.contains("dark") {
        ColorTheme::Dark
    } else {
        ColorTheme::Light
    }
}

/// « Title — Artist » of the current MPRIS player, written by the status thread
/// (the desktop state crossing threads is `Copy`, so it cannot carry text).
static NOW_PLAYING: Mutex<Option<String>> = Mutex::new(None);

fn publish_now_playing(label: Option<String>) {
    if let Ok(mut slot) = NOW_PLAYING.lock() {
        *slot = label;
    }
}

/// The MPRIS player followed is Plexamp (its page can open from the main bar).
static PLEXAMP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[must_use]
pub fn plexamp() -> bool {
    PLEXAMP.load(std::sync::atomic::Ordering::Relaxed)
}

/// Latest track label seen by the native status, if a player has one.
#[must_use]
pub fn now_playing() -> Option<String> {
    NOW_PLAYING.lock().ok().and_then(|slot| slot.clone())
}

/// `xesam:title`, followed by the first `xesam:artist` when there is one.
fn track_label(metadata: &HashMap<String, OwnedValue>) -> Option<String> {
    let title = metadata
        .get("xesam:title")
        .and_then(|value| String::try_from(value.try_clone().ok()?).ok())
        .map(|title| title.trim().to_owned())
        .filter(|title| !title.is_empty())?;
    let artist = metadata
        .get("xesam:artist")
        .and_then(|value| Vec::<String>::try_from(value.try_clone().ok()?).ok())
        .and_then(|artists| artists.into_iter().map(|artist| artist.trim().to_owned()).find(|artist| !artist.is_empty()));
    Some(match artist {
        Some(artist) => format!("{title} — {artist}"),
        None => title,
    })
}

/// `mpris:length` is an int64 by the specification, but some players send uint64.
fn track_length(value: &OwnedValue) -> Option<u64> {
    let value = value.try_clone().ok()?;
    i64::try_from(&value)
        .ok()
        .and_then(|micros| u64::try_from(micros).ok())
        .or_else(|| u64::try_from(&value).ok())
}

fn gsettings_string(schema: &str, key: &str) -> Option<String> {
    let output = Process::new("gsettings").args(["get", schema, key]).output().ok()?;
    let value = std::str::from_utf8(&output.stdout).ok()?.trim().trim_matches('\'');
    (!value.is_empty()).then(|| value.to_owned())
}

/// GNOME `color-scheme`: `prefer-dark` is dark, `default` and `prefer-light` are light.
fn theme_from_color_scheme(scheme: &str) -> ColorTheme {
    if scheme == "prefer-dark" {
        ColorTheme::Dark
    } else {
        ColorTheme::Light
    }
}

fn gsettings_flag(schema: &str, key: &str) -> Option<bool> {
    let output = Process::new("gsettings").args(["get", schema, key]).output().ok()?;
    match std::str::from_utf8(&output.stdout).ok()?.trim() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// The T1's SPI keyboard LED if present, else the only `*:kbd_backlight` LED.
fn keyboard_backlight_dir() -> PathBuf {
    let preferred = PathBuf::from(KEYBOARD_BACKLIGHT);
    if preferred.exists() {
        return preferred;
    }
    std::fs::read_dir(LED_CLASS)
        .ok()
        .and_then(|entries| {
            entries.filter_map(Result::ok).map(|entry| entry.path()).find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name == "kbd_backlight" || name.ends_with(":kbd_backlight"))
            })
        })
        .unwrap_or(preferred)
}

/// Charge limit attribute of the system battery, if the driver offers one.
const POWER_SUPPLY_CLASS: &str = "/sys/class/power_supply";

/// Battery of a headset: a device battery (`scope` = Device, e.g. `hidpp_battery_*`
/// of a Logitech G935) whose USB device also has a sound card. `None` without one,
/// or while the headset is off (no capacity reported).
fn headset_battery(class: &Path) -> Option<u8> {
    std::fs::read_dir(class)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|dir| {
            std::fs::read_to_string(dir.join("scope")).is_ok_and(|scope| scope.trim() == "Device")
        })
        .filter(|dir| usb_device_has_sound(&dir.join("device")))
        .find_map(|dir| battery_percent(&dir))
}

/// Capacity in percent, or the coarse level when only that is known.
fn battery_percent(dir: &Path) -> Option<u8> {
    if let Some(capacity) = read_number(&dir.join("capacity")) {
        return u8::try_from(capacity.min(100)).ok();
    }
    match std::fs::read_to_string(dir.join("capacity_level")).ok()?.trim() {
        "Full" => Some(100),
        "High" => Some(75),
        "Normal" => Some(50),
        "Low" => Some(20),
        "Critical" => Some(5),
        _ => None,
    }
}

/// Walks up from a battery's device to its USB device (the directory with
/// `idVendor`) and looks for a sound card on one of its interfaces.
fn usb_device_has_sound(device: &Path) -> bool {
    let Ok(mut dir) = std::fs::canonicalize(device) else {
        return false;
    };
    for _ in 0..8 {
        if dir.join("idVendor").exists() {
            return std::fs::read_dir(&dir).is_ok_and(|entries| {
                entries
                    .filter_map(Result::ok)
                    .any(|entry| entry.path().join("sound").is_dir())
            });
        }
        if !dir.pop() {
            break;
        }
    }
    false
}

fn charge_limit_path() -> Option<PathBuf> {
    std::fs::read_dir("/sys/class/power_supply")
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|dir| {
            std::fs::read_to_string(dir.join("type")).is_ok_and(|kind| kind.trim() == "Battery")
                && dir.join("charge_control_end_threshold").exists()
        })
        .map(|dir| dir.join("charge_control_end_threshold"))
}

/// `dpms` of the internal panel (`cardN-eDP-M`), if any.
fn panel_dpms_path() -> Option<PathBuf> {
    std::fs::read_dir(DRM_CLASS)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("card") && name.contains("-eDP-"))
        })
        .map(|path| path.join("dpms"))
}

fn read_number(path: &Path) -> Option<u64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Level in percent, rounded like the provider script.
fn backlight_percent(dir: &Path) -> Option<u8> {
    let level = read_number(&dir.join("brightness"))?;
    let maximum = read_number(&dir.join("max_brightness")).filter(|maximum| *maximum > 0)?;
    u8::try_from(((level * 100 + maximum / 2) / maximum).min(100)).ok()
}

/// One property read, without proxy caching (values change behind our back).
fn property_on(
    bus: &Connection,
    destination: &str,
    path: &str,
    interface: &str,
    name: &str,
) -> Option<OwnedValue> {
    let proxy = PropertiesProxy::builder(bus)
        .destination(destination)
        .ok()?
        .path(path)
        .ok()?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .ok()?;
    proxy
        .get(InterfaceName::try_from(interface).ok()?, name)
        .ok()
}

/// Keeps the shared audio state up to date; reconnects after any failure.
fn audio_thread(shared: &Mutex<Option<AudioState>>) {
    loop {
        if let Err(error) = follow_audio(shared) {
            eprintln!("t1-touchbar: native audio status: {error}");
        }
        if let Ok(mut state) = shared.lock() {
            *state = None;
        }
        thread::sleep(AUDIO_RETRY);
    }
}

type AudioResult<T> = Result<T, Box<dyn std::error::Error>>;

struct PulseConnection {
    socket: BufReader<UnixStream>,
    version: u16,
    sequence: u32,
}

impl PulseConnection {
    fn open(name: &str) -> AudioResult<Self> {
        let path = pulseaudio::socket_path_from_env().ok_or("no sound server socket")?;
        let mut socket = BufReader::new(UnixStream::connect(path)?);
        let cookie = pulseaudio::cookie_path_from_env()
            .and_then(|path| std::fs::read(path).ok())
            .unwrap_or_default();
        protocol::write_command_message(
            socket.get_mut(),
            0,
            &Command::Auth(protocol::AuthParams {
                version: protocol::MAX_VERSION,
                supports_shm: false,
                supports_memfd: false,
                cookie,
            }),
            protocol::MAX_VERSION,
        )?;
        let (_, reply) =
            protocol::read_reply_message::<protocol::AuthReply>(&mut socket, protocol::MAX_VERSION)?;
        let version = protocol::MAX_VERSION.min(reply.version);
        let mut props = protocol::Props::new();
        props.set(Prop::ApplicationName, CString::new(name)?);
        protocol::write_command_message(socket.get_mut(), 1, &Command::SetClientName(props), version)?;
        protocol::read_reply_message::<protocol::SetClientNameReply>(&mut socket, version)?;
        Ok(Self {
            socket,
            version,
            sequence: 2,
        })
    }

    fn send(&mut self, command: &Command) -> AudioResult<()> {
        self.sequence = self.sequence.wrapping_add(1);
        protocol::write_command_message(self.socket.get_mut(), self.sequence, command, self.version)?;
        Ok(())
    }

    fn query<T: protocol::CommandReply>(&mut self, command: &Command) -> AudioResult<T> {
        self.send(command)?;
        let (_, reply) = protocol::read_reply_message::<T>(&mut self.socket, self.version)?;
        Ok(reply)
    }
}

/// `T1_NATIVE_DEBUG=1` traces every sound server event and the state read after it.
fn follow_audio(shared: &Mutex<Option<AudioState>>) -> AudioResult<()> {
    let debug = std::env::var_os("T1_NATIVE_DEBUG").is_some();
    let mut events = PulseConnection::open("t1-touchbar events")?;
    let mut queries = PulseConnection::open("t1-touchbar")?;
    events.send(&Command::Subscribe(
        SubscriptionMask::SINK
            | SubscriptionMask::SOURCE
            | SubscriptionMask::SOURCE_OUTPUT
            | SubscriptionMask::SERVER,
    ))?;
    protocol::read_ack_message(&mut events.socket)?;
    loop {
        let state = read_audio(&mut queries)?;
        if debug {
            eprintln!("t1-touchbar: native audio {state:?}");
        }
        if let Ok(mut shared) = shared.lock() {
            *shared = Some(state);
        }
        // sleeps here until the server reports a change
        let (_, event) = protocol::read_command_message(&mut events.socket, events.version)?;
        if debug {
            eprintln!("t1-touchbar: native audio event {event:?}");
        }
        if !matches!(event, Command::SubscribeEvent(_)) {
            continue;
        }
    }
}

fn read_audio(connection: &mut PulseConnection) -> AudioResult<AudioState> {
    let server = connection.query::<protocol::ServerInfo>(&Command::GetServerInfo)?;
    let sink_name = server.default_sink_name.ok_or("no default sink")?;
    let sink = connection.query::<protocol::SinkInfo>(&Command::GetSinkInfo(protocol::GetSinkInfo {
        index: None,
        name: Some(sink_name),
    }))?;
    let volume = sink
        .cvolume
        .channels()
        .iter()
        .map(protocol::Volume::as_u32)
        .max()
        .unwrap_or(0);
    let mic_muted = match server.default_source_name {
        Some(name) => connection
            .query::<protocol::SourceInfo>(&Command::GetSourceInfo(protocol::GetSourceInfo {
                index: None,
                name: Some(name),
            }))
            .ok()
            .map(|source| source.muted),
        None => None,
    };
    let effects_present = connection
        .query::<protocol::SinkInfo>(&Command::GetSinkInfo(protocol::GetSinkInfo {
            index: None,
            name: Some(CString::new("easyeffects_sink")?),
        }))
        .is_ok();
    let call = connection
        .query::<protocol::SourceOutputInfoList>(&Command::GetSourceOutputInfoList)
        .ok()
        .and_then(|outputs| outputs.iter().find_map(call_app));
    Ok(AudioState {
        volume: u8::try_from((u64::from(volume) * 100 + 0x8000) / 0x1_0000)
            .unwrap_or(100)
            .min(100),
        muted: sink.muted,
        mic_muted,
        kind: output_kind(&sink),
        effects_present,
        call,
    })
}

fn prop_text(props: &protocol::Props, prop: Prop) -> String {
    props
        .get(prop)
        .map(|bytes| String::from_utf8_lossy(bytes).trim_end_matches('\0').to_owned())
        .unwrap_or_default()
}

/// Recording streams that are not calls: level meters, speech, sound effects.
const NOT_CALLS: [&str; 6] = [
    "easyeffects",
    "gnome-control-center",
    "gnome settings",
    "pavucontrol",
    "speech-dispatcher",
    "t1-touchbar",
];

/// Application behind a recording stream, `None` for streams that are not calls.
fn call_app(output: &protocol::SourceOutputInfo) -> Option<CallApp> {
    let name = prop_text(&output.props, Prop::ApplicationName).to_lowercase();
    let id = prop_text(&output.props, Prop::ApplicationId).to_lowercase();
    let binary = prop_text(&output.props, Prop::ApplicationProcessBinary).to_lowercase();
    let media = prop_text(&output.props, Prop::MediaName);
    let everything = format!("{name} {id} {binary}");
    // No application at all: the input of a DSP (filter-chain loaded by WirePlumber, e.g.
    // effect_input.t2-151-mic), always present, never a call (seen as a call, 01/12/2026).
    if everything.trim().is_empty() {
        return None;
    }
    if NOT_CALLS.iter().any(|skip| everything.contains(skip)) {
        return None;
    }
    Some(classify_call(&everything, &media))
}

/// Call application from the stream's application fields and media (tab) name.
fn classify_call(application: &str, media: &str) -> CallApp {
    let media_lower = media.to_lowercase();
    if media.starts_with("Meet ") || media_lower.contains("google meet") {
        CallApp::Meet
    } else if application.contains("talk") || media_lower.contains("nextcloud talk") {
        CallApp::Talk
    } else if application.contains("karere") || application.contains("whatsapp") || media_lower.contains("whatsapp") {
        CallApp::WhatsApp
    } else if application.contains("teams") || media_lower.contains("teams") {
        CallApp::Teams
    } else if application.contains("zoom") || media_lower.contains("zoom") {
        CallApp::Zoom
    } else if application.contains("firefox") {
        CallApp::Firefox
    } else if application.contains("chrom") {
        CallApp::Chromium
    } else {
        CallApp::Other
    }
}

fn output_kind(sink: &protocol::SinkInfo) -> OutputKind {
    let name = sink.name.to_bytes();
    let bus = sink.props.get(Prop::DeviceBus).unwrap_or_default();
    let port = sink
        .ports
        .get(sink.active_port)
        .map(|port| port.name.to_bytes())
        .unwrap_or_default();
    if name.starts_with(b"bluez_output") || bus.starts_with(b"bluetooth") {
        OutputKind::Bluetooth
    } else if bus.starts_with(b"usb") || name.starts_with(b"alsa_output.usb") {
        OutputKind::Usb
    } else if port.windows(10).any(|window| window == b"headphones")
        // T2 (apple-t2-audio-config): one sink per output, `…HiFi__Headphones__sink`
        || name.windows(10).any(|window| window.eq_ignore_ascii_case(b"headphones"))
    {
        OutputKind::Headphones
    } else {
        OutputKind::Speakers
    }
}

/// Level written by `t1-idle` (`dim` or `off`); anything else counts as active.
fn idle_from_file(text: &str) -> IdleLevel {
    match text.trim() {
        "off" => IdleLevel::Off,
        "dim" => IdleLevel::Dim,
        _ => IdleLevel::Active,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn kde_idle_level_comes_from_the_t1_idle_file() {
        use super::idle_from_file as level;
        assert_eq!(level("off\n"), IdleLevel::Off);
        assert_eq!(level("dim"), IdleLevel::Dim);
        assert_eq!(level(""), IdleLevel::Active);
        assert_eq!(level("autre"), IdleLevel::Active);
    }

    #[test]
    fn kde_theme_follows_automatic_switching_then_the_package() {
        use super::theme_from_color_scheme as gnome;
        assert_eq!(gnome("prefer-dark"), ColorTheme::Dark);
        assert_eq!(gnome("default"), ColorTheme::Light);
        assert_eq!(gnome("prefer-light"), ColorTheme::Light);
        use super::theme_from_kdeglobals as theme;
        assert_eq!(theme("[KDE]\nAutomaticLookAndFeel=true\nLookAndFeelPackage=org.kubuntudark.desktop\n"), ColorTheme::Auto);
        assert_eq!(theme("[KDE]\nLookAndFeelPackage=org.kubuntudark.desktop\n"), ColorTheme::Dark);
        assert_eq!(theme("[KDE]\nAutomaticLookAndFeel=false\nLookAndFeelPackage=org.kde.breeze.desktop\n"), ColorTheme::Light);
        // a key of another group does not count
        assert_eq!(theme("[General]\nAutomaticLookAndFeel=true\n[KDE]\nLookAndFeelPackage=org.kde.breeze.desktop\n"), ColorTheme::Light);
    }

    use super::*;
    use zbus::zvariant::Value;

    #[test]
    fn headset_battery_needs_a_device_battery_on_a_usb_device_with_sound() {
        let root = std::env::temp_dir().join(format!("t1-headset-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let usb = root.join("devices/usb1/1-2");
        let hid = usb.join("1-2:1.3/0003:046D:0A87.0001");
        std::fs::create_dir_all(usb.join("1-2:1.0/sound/card2")).unwrap();
        std::fs::create_dir_all(&hid).unwrap();
        std::fs::write(usb.join("idVendor"), "046d\n").unwrap();
        let class = root.join("class");
        let headset = class.join("hidpp_battery_0");
        let laptop = class.join("BAT0");
        std::fs::create_dir_all(&headset).unwrap();
        std::fs::create_dir_all(&laptop).unwrap();
        std::os::unix::fs::symlink(&hid, headset.join("device")).unwrap();
        std::fs::write(headset.join("scope"), "Device\n").unwrap();
        std::fs::write(laptop.join("scope"), "System\n").unwrap();
        std::fs::write(laptop.join("capacity"), "42\n").unwrap();
        // headset off: no capacity, nothing shown; the laptop battery never counts
        assert_eq!(headset_battery(&class), None);
        std::fs::write(headset.join("capacity_level"), "Normal\n").unwrap();
        assert_eq!(headset_battery(&class), Some(50));
        std::fs::write(headset.join("capacity"), "64\n").unwrap();
        assert_eq!(headset_battery(&class), Some(64));
        // a mouse (no sound card on its USB device) is not a headset
        std::fs::remove_dir_all(usb.join("1-2:1.0/sound")).unwrap();
        assert_eq!(headset_battery(&class), None);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn calls_are_recognised_from_the_stream_fields() {
        assert_eq!(classify_call("firefox  firefox-esr", "Meet – unx-kgng-cja"), CallApp::Meet);
        assert_eq!(classify_call("firefox  firefox-esr", "Some page"), CallApp::Firefox);
        assert_eq!(
            classify_call("nextcloud talk com.nextcloud.talk nextcloud talk", "WebRTC"),
            CallApp::Talk
        );
        assert_eq!(classify_call("karere  karere", "Playback"), CallApp::WhatsApp);
        assert_eq!(classify_call("chromium  chromium", "Microsoft Teams"), CallApp::Teams);
        assert_eq!(classify_call("chromium  chromium", "x"), CallApp::Chromium);
        assert_eq!(classify_call("obs  obs", "mic"), CallApp::Other);
    }

    #[test]
    fn track_length_accepts_signed_and_unsigned_microseconds() {
        let signed = OwnedValue::try_from(Value::I64(180_000_000)).unwrap();
        let unsigned = OwnedValue::try_from(Value::U64(240_000_000)).unwrap();
        let negative = OwnedValue::try_from(Value::I64(-1)).unwrap();
        assert_eq!(track_length(&signed), Some(180_000_000));
        assert_eq!(track_length(&unsigned), Some(240_000_000));
        assert_eq!(track_length(&negative), None);
    }
}
