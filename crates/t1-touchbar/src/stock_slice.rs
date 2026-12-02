//! Dependency-free Boot Camp-style default Touch Bar surface.

use std::{error::Error, fmt};

use crate::framebuffer::{FramebufferError, Rectangle, Rgb, Xrgb8888Frame};
use crate::gesture::{DisplayContact, Gesture};
use crate::stock_art::{self, Align, AppIcon, Symbol};
use crate::player::{PlayerOp, Repeat};
use crate::system_info::{SystemInfo, HISTORY};

const fn rgb(red: u8, green: u8, blue: u8) -> Rgb {
    Rgb { red, green, blue }
}
const SUN: Rgb = rgb(255, 200, 40);
const SUN_HOT: Rgb = rgb(255, 128, 24);
const MOON: Rgb = rgb(250, 226, 150);
const STAR: Rgb = rgb(255, 244, 200);
const SUN_CLOUD: Rgb = rgb(255, 222, 150);
const NIGHT_CLOUD: Rgb = rgb(196, 204, 232);
const CLOUD: Rgb = rgb(196, 204, 216);
const FOG: Rgb = rgb(172, 178, 190);
const RAIN_CLOUD: Rgb = rgb(132, 190, 255);
const RAIN: Rgb = rgb(90, 170, 255);
const SNOW_CLOUD: Rgb = rgb(196, 230, 255);
const SNOW: Rgb = rgb(240, 250, 255);
const STORM_CLOUD: Rgb = rgb(186, 156, 255);
const LIGHTNING: Rgb = rgb(255, 232, 80);

/// Triangle wave in 0..=100 over `period` milliseconds (smooth enough at 25 frames/s).
fn wave(ms: u32, period: u32) -> u32 {
    let at = ms % period.max(1) * 200 / period.max(1);
    if at <= 100 { at } else { 200 - at }
}

/// `a` towards `b` by `t` percent.
fn mix(a: Rgb, b: Rgb, t: u32) -> Rgb {
    let channel = |x: u8, y: u8| {
        let (x, y, t) = (u32::from(x), u32::from(y), t.min(100));
        u8::try_from((x * (100 - t) + y * t) / 100).unwrap_or(u8::MAX)
    };
    rgb(channel(a.red, b.red), channel(a.green, b.green), channel(a.blue, b.blue))
}

/// Colour of a weather icon at rest.
const fn weather_color(icon: crate::agenda::WeatherIcon) -> Rgb {
    use crate::agenda::WeatherIcon;
    match icon {
        WeatherIcon::Clear => SUN,
        WeatherIcon::ClearNight => MOON,
        WeatherIcon::FewClouds => SUN_CLOUD,
        WeatherIcon::FewCloudsNight => NIGHT_CLOUD,
        WeatherIcon::Overcast => CLOUD,
        WeatherIcon::Fog => FOG,
        WeatherIcon::Showers => RAIN_CLOUD,
        WeatherIcon::Snow => SNOW_CLOUD,
        WeatherIcon::Storm => STORM_CLOUD,
    }
}

/// Translucent dot or bar; drawing errors (outside the frame) are ignored.
fn speck(frame: &mut Xrgb8888Frame<'_>, x: u32, y: u32, (width, height): (u32, u32), color: Rgb, alpha: u32) {
    let _ = frame.blend_rectangle(
        Rectangle { x, y, width, height },
        color,
        u8::try_from(alpha.min(255)).unwrap_or(u8::MAX),
    );
}

/// `count` particles falling from under the cloud to the bottom of `cell`, one loop
/// every `period` ms; `sway` px of side drift (snow). Fading in and out.
fn draw_falling(
    frame: &mut Xrgb8888Frame<'_>,
    cell: Rectangle,
    ms: u32,
    (count, period, size, sway): (u32, u32, (u32, u32), u32),
    color: Rgb,
) {
    let top = cell.y + cell.height * 11 / 20;
    let span = (cell.y + cell.height).saturating_sub(top + size.1 + 2).max(1);
    let spread = 20_u32.min(cell.width);
    let first = cell.x + (cell.width - spread) / 2;
    for index in 0..count {
        let phase = (ms + index * period / count) % period;
        let fall = phase * span / period;
        let drift = if sway == 0 { 0 } else { wave(ms + index * 300, 1_200) * sway / 100 };
        let x = (first + index * spread / count.max(1) + drift).min(cell.x + cell.width.saturating_sub(size.0));
        let alpha = 255 - wave(phase, period * 2).saturating_sub(50) * 2;
        speck(frame, x, top + fall, size, color, alpha);
    }
}

/// Weather icon in `cell`, in the colour of its condition. While `animation` runs
/// (ms): the sun glows towards orange, stars twinkle round the moon, clouds drift,
/// fog banks slide, rain and snow fall, a storm flashes yellow over its plate.
fn draw_weather_icon(
    frame: &mut Xrgb8888Frame<'_>,
    cell: Rectangle,
    icon: crate::agenda::WeatherIcon,
    animation: Option<u32>,
) -> Result<(), FramebufferError> {
    use crate::agenda::WeatherIcon;
    let symbol = weather_symbol(icon);
    let color = weather_color(icon);
    let Some(ms) = animation else {
        return stock_art::draw_symbol(frame, cell, symbol, color);
    };
    let shifted = |pixels: u32, period: u32| {
        let offset = wave(ms, period) * pixels * 2 / 100;
        Rectangle {
            x: (cell.x + offset).saturating_sub(pixels),
            ..cell
        }
    };
    let middle_x = cell.x + cell.width / 2;
    let middle_y = cell.y + cell.height / 2;
    match icon {
        WeatherIcon::Clear => {
            stock_art::draw_symbol(frame, cell, symbol, mix(SUN, SUN_HOT, wave(ms, 1_400)))
        }
        WeatherIcon::ClearNight => {
            stock_art::draw_symbol(frame, cell, symbol, color)?;
            // four stars round the moon, twinkling out of step
            for (index, (dx, dy)) in [(-19_i32, -12_i32), (16, -15), (19, 6), (-17, 11)].into_iter().enumerate() {
                let index = u32::try_from(index).unwrap_or(0);
                let alpha = wave(ms + index * 450, 1_300) * 255 / 100;
                let x = middle_x.saturating_add_signed(dx);
                let y = middle_y.saturating_add_signed(dy);
                speck(frame, x, y, (2, 2), STAR, alpha);
            }
            Ok(())
        }
        WeatherIcon::FewClouds => {
            stock_art::draw_symbol(frame, shifted(3, 3_000), symbol, mix(SUN_CLOUD, SUN, wave(ms, 1_600)))
        }
        WeatherIcon::FewCloudsNight | WeatherIcon::Overcast => {
            stock_art::draw_symbol(frame, shifted(3, 3_000), symbol, color)
        }
        WeatherIcon::Fog => {
            stock_art::draw_symbol(frame, shifted(4, 2_400), symbol, color)?;
            // three banks sliding across the cell, each its own way
            for (index, row) in [cell.height * 3 / 10, cell.height / 2, cell.height * 7 / 10].into_iter().enumerate() {
                let index = u32::try_from(index).unwrap_or(0);
                let length = cell.width / 3;
                let travel = cell.width - length;
                let offset = wave(ms + index * 700, 2_600 + index * 500) * travel / 100;
                speck(frame, cell.x + offset, cell.y + row, (length, 2), rgb(206, 212, 222), 90);
            }
            Ok(())
        }
        WeatherIcon::Showers => {
            stock_art::draw_symbol(frame, cell, symbol, color)?;
            draw_falling(frame, cell, ms, (4, 520, (2, 6), 0), RAIN);
            Ok(())
        }
        WeatherIcon::Snow => {
            stock_art::draw_symbol(frame, cell, symbol, color)?;
            draw_falling(frame, cell, ms, (4, 1_700, (3, 3), 4), SNOW);
            Ok(())
        }
        WeatherIcon::Storm => {
            // two quick flashes every 1.9 s: the plate lights up, the cloud turns yellow
            let beat = ms % 1_900;
            let flash = beat < 90 || (180..250).contains(&beat);
            if flash {
                speck(frame, cell.x, cell.y, (cell.width, cell.height), LIGHTNING, 70);
            }
            stock_art::draw_symbol(frame, cell, symbol, if flash { LIGHTNING } else { color })?;
            draw_falling(frame, cell, ms, (4, 450, (2, 6), 0), RAIN);
            Ok(())
        }
    }
}

/// Icon of a weather condition written by `t1-agenda`.
fn weather_symbol(icon: crate::agenda::WeatherIcon) -> Symbol {
    use crate::agenda::WeatherIcon;
    match icon {
        WeatherIcon::Clear => Symbol::WeatherClear,
        WeatherIcon::ClearNight => Symbol::WeatherClearNight,
        WeatherIcon::FewClouds => Symbol::WeatherFewClouds,
        WeatherIcon::FewCloudsNight => Symbol::WeatherFewCloudsNight,
        WeatherIcon::Overcast => Symbol::WeatherOvercast,
        WeatherIcon::Fog => Symbol::WeatherFog,
        WeatherIcon::Showers => Symbol::WeatherShowers,
        WeatherIcon::Snow => Symbol::WeatherSnow,
        WeatherIcon::Storm => Symbol::WeatherStorm,
    }
}
use crate::stock_labels::{self, AlphaMask};

const NATIVE_WIDTH: u32 = 2_170;
const NATIVE_HEIGHT: u32 = 60;
const ACTIVE_RIGHT: u32 = NATIVE_WIDTH;
const FUNCTION_SLOT_COUNT: u32 = 13;
/// The launcher key lives in the fn row, right after escape (one slot more).
/// Launcher page (fn released): escape, a close key, then the icons.
const APPS_CLOSE_X: u32 = 170;
const APPS_CLOSE_WIDTH: u32 = 92;
const APPS_AREA_X: u32 = 278;
const PLATE_Y: u32 = 0;
const PLATE_HEIGHT: u32 = 60;
/// Corner radius close to the physical keycaps (was a 30 px pill).
const CAPSULE_RADIUS: u32 = 10;
/// Gauges keep clear of the plate edges whatever the radius.
const GAUGE_MARGIN: u32 = 18;
const PRESSED_INSET: u32 = 4;
const SEPARATOR_INSET_Y: u32 = 16;
const SEPARATOR_WIDTH: u32 = 2;

const BACKGROUND: Rgb = Rgb {
    red: 0,
    green: 0,
    blue: 0,
};
const PLATE_TOP: Rgb = Rgb {
    red: 60,
    green: 60,
    blue: 64,
};
const PLATE_BOTTOM: Rgb = Rgb {
    red: 42,
    green: 42,
    blue: 46,
};
const PRESSED_TOP: Rgb = Rgb {
    red: 98,
    green: 98,
    blue: 104,
};
const PRESSED_BOTTOM: Rgb = Rgb {
    red: 78,
    green: 78,
    blue: 84,
};
const SEPARATOR: Rgb = Rgb {
    red: 72,
    green: 72,
    blue: 78,
};
const LABEL: Rgb = Rgb {
    red: 235,
    green: 235,
    blue: 240,
};
const BACKLIGHT_OFF_LABEL: Rgb = Rgb {
    red: 255,
    green: 159,
    blue: 10,
};
const PLAYING_TOP: Rgb = Rgb {
    red: 40,
    green: 128,
    blue: 66,
};
const PLAYING_BOTTOM: Rgb = Rgb {
    red: 28,
    green: 100,
    blue: 50,
};
const PLAYING_PRESSED_TOP: Rgb = Rgb {
    red: 62,
    green: 160,
    blue: 88,
};
const PLAYING_PRESSED_BOTTOM: Rgb = Rgb {
    red: 46,
    green: 130,
    blue: 70,
};
const EXTERNAL_OUTPUT_LABEL: Rgb = Rgb {
    red: 10,
    green: 132,
    blue: 255,
};
const NIGHT_LIGHT_LABEL: Rgb = Rgb {
    red: 255,
    green: 140,
    blue: 60,
};
const LOUD_GAUGE_FILL: Rgb = Rgb {
    red: 255,
    green: 159,
    blue: 10,
};
/// Volume above which the gauge turns orange as a hearing reminder.
const LOUD_VOLUME_PERCENT: u8 = 80;
/// Toggle switched off (auto brightness, effects, night light).
const DIM_LABEL: Rgb = Rgb {
    red: 118,
    green: 118,
    blue: 122,
};
const SLIDER_TRACK: Rgb = Rgb {
    red: 72,
    green: 72,
    blue: 74,
};
const LOAD_HIGH: Rgb = Rgb {
    red: 255,
    green: 69,
    blue: 58,
};
const PROGRESS_FILL: Rgb = Rgb {
    red: 48,
    green: 209,
    blue: 88,
};
const GAUGE_TRACK: Rgb = Rgb {
    red: 70,
    green: 70,
    blue: 76,
};
const GAUGE_FILL: Rgb = Rgb {
    red: 190,
    green: 190,
    blue: 198,
};
const GAUGE_Y: u32 = 51;
const GAUGE_HEIGHT: u32 = 3;
const MUTED_LABEL: Rgb = Rgb {
    red: 255,
    green: 69,
    blue: 58,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FunctionKey {
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StepDirection {
    Down,
    Up,
}

/// Independently available default-renderer controls.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StockCapabilities(u16);

impl StockCapabilities {
    pub const DISPLAY_BRIGHTNESS: Self = Self(1);
    pub const KEYBOARD_BACKLIGHT: Self = Self(2);
    pub const AUDIO: Self = Self(4);
    pub const MEDIA: Self = Self(8);
    /// The desktop has no audio effects toggle (EasyEffects absent): no « Effets » key.
    pub const NO_EFFECTS: Self = Self(16);
    /// The desktop has no automatic brightness (KDE): no « auto » key.
    pub const NO_AUTO_BRIGHTNESS: Self = Self(32);
    /// The battery charge limit can be lifted: « 100 % » key on the energy page.
    pub const FULL_CHARGE: Self = Self(64);
    /// The camera cannot be cut (no `facetime-auto`, T2): the call page camera
    /// key only shows whether the camera is in use.
    pub const NO_CAMERA_SWITCH: Self = Self(128);
    /// The desktop colour theme can be read and set: « Clair / Auto / Sombre » on the lights page.
    pub const THEME: Self = Self(256);

    #[must_use]
    pub const fn contains(self, capability: Self) -> bool {
        self.0 & capability.0 == capability.0
    }
}

impl std::ops::BitOr for StockCapabilities {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

/// Renderer-known desktop levels. The fixed Boot Camp face uses mute only;
/// the remaining values stay available to replacement renderers and providers.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StockLevels {
    pub display_brightness: Option<u8>,
    pub keyboard_backlight: Option<u8>,
    pub volume: Option<u8>,
    pub muted: bool,
    pub playing: Option<bool>,
    pub external_output: bool,
    pub night_light: bool,
    /// Track progress in thousandths, interpolated by the renderer.
    pub progress: Option<u16>,
    pub auto_brightness: Option<bool>,
    pub mic_muted: Option<bool>,
    pub output: Option<AudioOutput>,
    pub effects: Option<bool>,
    /// Application recording from the microphone (a call), if any.
    pub call: Option<CallApp>,
    /// Call duration shown on the call page.
    pub call_seconds: u32,
    /// The virtual camera is feeding the real camera to an application.
    pub camera_live: bool,
    /// Active power profile; `None` without `power-profiles-daemon`.
    pub power_profile: Option<PowerProfile>,
    /// Battery charge limit lifted (charges to 100 %).
    pub full_charge: Option<bool>,
    /// The camera is cut on purpose (black frames, real camera off).
    pub camera_blocked: bool,
    /// Desktop colour theme; `None` when it cannot be read.
    pub theme: Option<ColorTheme>,
    /// Battery of the headset (USB dongle) in percent; `None` without one.
    pub headset_battery: Option<u8>,
    /// Seconds left on the timer; `None` when it is not running.
    pub timer_remaining: Option<u32>,
    /// Duration the timer starts with (minutes), set by a drag on its key.
    pub timer_minutes: u8,
    /// The timer has just ended: its key blinks.
    pub timer_ringing: bool,
    /// Screen recording in progress: seconds since it started.
    pub recording_seconds: Option<u32>,
}

/// Application recognised from the stream recording the microphone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CallApp {
    Meet,
    Talk,
    WhatsApp,
    Teams,
    Zoom,
    Firefox,
    Chromium,
    Other,
}

impl CallApp {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Meet => "Meet",
            Self::Talk => "Talk",
            Self::WhatsApp => "WhatsApp",
            Self::Teams => "Teams",
            Self::Zoom => "Zoom",
            Self::Firefox => "Firefox",
            Self::Chromium => "Chromium",
            Self::Other => "Appel",
        }
    }
}

/// Kind of the default sink, for the output key of the volume page.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AudioOutput {
    #[default]
    Speakers,
    Headphones,
    Bluetooth,
    Usb,
}

/// Power profile of `power-profiles-daemon`, chosen on the system page.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PowerProfile {
    Saver,
    Balanced,
    Performance,
}

impl PowerProfile {
    /// Name used by `power-profiles-daemon` (`ActiveProfile`, `powerprofilesctl`).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Saver => "power-saver",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
        }
    }

    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "power-saver" => Some(Self::Saver),
            "balanced" => Some(Self::Balanced),
            "performance" => Some(Self::Performance),
            _ => None,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Saver => "Économie",
            Self::Balanced => "Équilibré",
            Self::Performance => "Performance",
        }
    }
}

/// Desktop colour theme chosen on the lights page: light, dark, or switched by
/// the desktop itself with the time of day (KDE `AutomaticLookAndFeel`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColorTheme {
    Light,
    Auto,
    Dark,
}

impl ColorTheme {
    /// Name used by the desktop provider (`set-theme`, `theme=`).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Auto => "auto",
            Self::Dark => "dark",
        }
    }

    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "light" => Some(Self::Light),
            "auto" => Some(Self::Auto),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Light => "Clair",
            Self::Auto => "Auto",
            Self::Dark => "Sombre",
        }
    }
}

/// Pages of the normal row (fn released).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Page {
    #[default]
    Main,
    Volume,
    Lights,
    System,
    Apps,
    /// Shown while an application records from the microphone.
    Call,
    /// Clipboard history: opens by itself on a new text selection.
    Clipboard,
    /// Plexamp: cover, title, waveform, heart and transport keys.
    Player,
    /// Plexamp options: shuffle, repeat, queue, artist radio.
    PlayerMenu,
    /// The next tracks of the Plexamp queue; a touch plays one.
    PlayerQueue,
    /// Tools: clipboard, launcher, screenshot, screen recording.
    Tools,
    /// CPU, memory, GPU and VRAM on one band (a touch on the CPU meter of the system page).
    Resources,
    /// Wifi, IP address and VPN switch (a touch on the network key of the system page).
    Network,
    /// Weather details: condition, wind, rain, feels-like and humidity, next hours
    /// (a long press on the forecast).
    Weather,
    /// Shortcuts of the focused application (a horizontal swipe on the main page).
    Shortcuts,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StockAction {
    Escape,
    Function(FunctionKey),
    StepDisplayBrightness(StepDirection),
    StepKeyboardBacklight(StepDirection),
    ToggleMute,
    StepVolume(StepDirection),
    MediaPrevious,
    MediaPlayPause,
    MediaNext,
    /// Opens or closes the launcher page.
    ToggleApps,
    /// Plays the weather animation again (touch on the forecast).
    AnimateWeather,
    /// Double tap on the forecast: refreshes the weather now (and plays the animation).
    RefreshWeather,
    /// Opens the calendar application (short touch on the main-page agenda).
    OpenCalendar,
    /// Launches the configured application at this index.
    LaunchApp(u8),
    OpenPage(Page),
    /// Back to the main page (close key of the volume, lights and system pages).
    ClosePage,
    /// The banner: opens the application that sent the notification.
    NotificationOpen,
    /// A key of the shortcuts page (1 to 5).
    Shortcut(u8),
    /// The banner's cross: hides it.
    NotificationDismiss,
    /// Absolute levels in percent, from a slider position.
    SetVolume(u8),
    SetDisplayBrightness(u8),
    SetKeyboardBacklight(u8),
    ToggleMic,
    CycleOutput,
    ToggleEffects,
    ToggleAutoBrightness,
    ToggleNightLight,
    /// Keyboard backlight off, or back to its previous level.
    ToggleKeyboardLight,
    /// Camera cut on purpose (black frames, real camera off), or back.
    ToggleCamera,
    SetPowerProfile(PowerProfile),
    /// Charge to 100 % this time, or back to the charge limit.
    ToggleFullCharge,
    SetTheme(ColorTheme),
    /// Makes this clipboard history entry (0 = newest) the clipboard content again.
    CopyClipboard(u8),
    /// The clipboard history follows the finger: scroll of the strip, in native
    /// pixels from the newest entry (clamped by the renderer).
    ClipboardScroll(u16),
    /// Unfolds the compact volume key of the main page (mute, slider, output).
    ExpandAudio,
    /// Unfolds (or folds back) the power profiles from the battery of the system page.
    TogglePower,
    /// Plexamp command (play/pause, skip, heart, shuffle, repeat, radio, seek).
    Player(PlayerOp),
    /// Plays this entry (0 = next) of the Plexamp queue page.
    PlayerJump(u8),
    /// Finger dragged on the waveform (thousandths): shown at once, the seek is
    /// sent once, when the finger lifts.
    PlayerScrub(u16),
    /// Starts the timer, or cancels the one running.
    TimerToggle,
    /// Duration of the next timer, in minutes (drag on the timer chip).
    SetTimerMinutes(u8),
    /// Screenshot of the whole screen (tools page).
    Screenshot,
    /// Starts or stops the screen recording (tools page).
    ToggleRecording,
    /// Brings the VPN up or down (network page).
    ToggleVpn,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StockSliceError {
    InvalidGeometry,
    FrameGeometryMismatch,
    Drawing(FramebufferError),
}

impl fmt::Display for StockSliceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidGeometry => "invalid stock bar geometry",
            Self::FrameGeometryMismatch => "stock bar frame geometry changed",
            Self::Drawing(_) => "stock bar drawing failed",
        })
    }
}

impl Error for StockSliceError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Drawing(error) => Some(error),
            Self::InvalidGeometry | Self::FrameGeometryMismatch => None,
        }
    }
}

impl From<FramebufferError> for StockSliceError {
    fn from(error: FramebufferError) -> Self {
        Self::Drawing(error)
    }
}

/// One element of a page.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Item {
    Apps,
    Close,
    /// Tools page key opening the clipboard history.
    ClipboardKey,
    /// Tools page key opening the application launcher.
    AppsLauncher,
    /// Main-page timer chip: the duration (a drag sets it, in steps of 5 minutes) or the time
    /// left; a tap starts or cancels the timer.
    TimerChip,
    /// Tools page: screenshot of the whole screen.
    Screenshot,
    /// Tools page: starts or stops the screen recording, shows its duration.
    Record,
    /// One key for both lights: a tap opens the lights page, a drag on the
    /// left (display) or right (keyboard) half sets that level.
    Lights,
    MediaPrevious,
    MediaPlayPause,
    MediaNext,
    SystemMeter,
    /// Weather forecast (+3, +6, +9 h) in place of the media keys while no player is open.
    Forecast,
    /// Weather page: condition and temperature (with its icon).
    WeatherNow,
    /// Weather page: wind speed and direction.
    WeatherWind,
    /// Weather page: rain now and the chance of rain within the hour.
    WeatherRain,
    /// Weather page: feels-like temperature and humidity.
    WeatherFeels,
    /// Weather page: rain today (total and highest chance).
    WeatherDay,
    Mute,
    VolumePill,
    VolumeSlider,
    /// Compact volume key of the main page; a tap unfolds it.
    AudioKey,
    /// Output (and headset battery) at the end of the unfolded volume: opens the volume page.
    AudioMore,
    Output,
    Mic,
    Effects,
    DisplaySlider,
    AutoBrightness,
    NightLight,
    KeyboardSlider,
    KeyboardToggle,
    CpuGraph,
    Thermal,
    Memory,
    Vram,
    BatteryInfo,
    Gpu,
    /// System page key: throughput, `VPN` when connected; a touch opens the network page.
    Network,
    /// Network page: wifi name and signal.
    NetWifi,
    /// Network page: IPv4 address.
    NetIp,
    /// Network page: the WireGuard connection; a touch switches it.
    NetVpn,
    Profile(PowerProfile),
    FullCharge,
    Theme(ColorTheme),
    CallInfo,
    CallMic,
    CallCamera,
    /// Plexamp page: cover, title and artist.
    PlayerTrack,
    /// Waveform with the played part; a touch seeks there.
    PlayerWave,
    PlayerLove,
    PlayerPrevious,
    PlayerPlayPause,
    PlayerNext,
    /// Opens the options page.
    PlayerMore,
    PlayerShuffle,
    PlayerRepeat,
    PlayerQueueKey,
    PlayerRadio,
    /// Plexamp queue entry (0 = next track).
    QueueEntry(u8),
    /// Shortcuts page key (0 to 4).
    Shortcut(u8),
}

/// Native position of an element; consecutive elements sharing `group` are
/// drawn as one capsule with separators, as on the physical keyboard.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Slot {
    item: Item,
    x: u32,
    width: u32,
    group: u8,
}

const fn slot(item: Item, x: u32, width: u32, group: u8) -> Slot {
    Slot {
        item,
        x,
        width,
        group,
    }
}

/// Applications, lights, clipboard and media; the system meter (the track
/// while a player plays, next to the media keys) and the volume follow
/// (`StockBar::main_items`): compact volume key, or unfolded volume.
const MAIN_PAGE: [Slot; 6] = [
    slot(Item::Apps, APPS_CLOSE_X, APPS_CLOSE_WIDTH, 0),
    slot(Item::Lights, 278, 280, 1),
    slot(Item::TimerChip, 574, 140, 2),
    slot(Item::MediaPrevious, 730, 152, 3),
    slot(Item::MediaPlayPause, 890, 152, 3),
    slot(Item::MediaNext, 1_050, 152, 3),
];
/// Forecast plate: the span of the three media keys.
/// Notification banner: from the media keys to the right edge, cross at its end.
const BANNER_X: u32 = 730;
/// Where a horizontal swipe opens the shortcuts page: media keys up to the volume key.
/// A horizontal drag of this many native pixels opens the shortcuts.
const SWIPE_DISTANCE: u32 = 140;
const SWIPE_ZONE_X: u32 = 730;
const SWIPE_ZONE_END: u32 = 1_900;
const BANNER_WIDTH: u32 = NATIVE_WIDTH - BANNER_X;
const BANNER_CROSS: u32 = 110;
const FORECAST_X: u32 = 730;
const FORECAST_WIDTH: u32 = 1_202 - FORECAST_X;
/// System meter start; folded, it runs up to the compact volume key.
const METER_X: u32 = 1_218;
/// Right end of the volume area (end of the active surface).
const AUDIO_RIGHT: u32 = 2_170;
const AUDIO_COMPACT_WIDTH: u32 = 220;
const AUDIO_MUTE_WIDTH: u32 = 140;
const AUDIO_MORE_WIDTH: u32 = 150;
const AUDIO_GAP: u32 = 8;
const GROUP_GAP: u32 = 16;
/// Below this width the shrinking meter is not drawn (unfolded volume).
const METER_MIN_WIDTH: u32 = 80;
/// Below this width the meter keeps its plate only (during the animation).
const METER_CONTENT_WIDTH: u32 = 380;
/// Unfolding in thousandths: 0 = compact key, 1000 = mute + slider + output.
pub const AUDIO_OPEN: u16 = 1_000;
/// Optical centring of ⏮ and ⏭ (see `optical_shift`).
const OPTICAL_SHIFT: u32 = 4;
/// Elapsed (left) and remaining (right) time on each side of the waveform.
const WAVE_TIME_ZONE: u32 = 84;
/// Waveform played part without a cover colour.
const WAVE_PLAYED: Rgb = Rgb {
    red: 229,
    green: 160,
    blue: 13,
};
const LOVED: Rgb = Rgb {
    red: 255,
    green: 69,
    blue: 88,
};

/// Clipboard history: a strip of entries side by side from `CLIP_STRIP_X`
/// to the right end, scrolled by the finger; a touch copies one back.
const CLIPBOARD_PAGE: [Slot; 1] = [slot(Item::Close, APPS_CLOSE_X, APPS_CLOSE_WIDTH, 0)];
const CLIP_STRIP_X: u32 = 278;
const CLIP_ENTRY_WIDTH: u32 = 461;
const CLIP_ENTRY_PITCH: u32 = 477;

/// Furthest scroll of the clipboard strip (native pixels) for `count` entries:
/// the oldest entry then ends at the right edge.
#[must_use]
pub fn clipboard_max_scroll(count: usize) -> u16 {
    let count = u32::try_from(count).unwrap_or(u32::MAX).max(1);
    let total = count.saturating_mul(CLIP_ENTRY_PITCH) - (CLIP_ENTRY_PITCH - CLIP_ENTRY_WIDTH);
    u16::try_from(total.saturating_sub(AUDIO_RIGHT - CLIP_STRIP_X)).unwrap_or(u16::MAX)
}

/// Plexamp: close | cover and title | waveform | heart | previous, play, next | options.
const PLAYER_PAGE: [Slot; 8] = [
    slot(Item::Close, APPS_CLOSE_X, APPS_CLOSE_WIDTH, 0),
    slot(Item::PlayerTrack, 278, 412, 1),
    slot(Item::PlayerWave, 706, 884, 2),
    slot(Item::PlayerLove, 1_606, 92, 3),
    slot(Item::PlayerPrevious, 1_714, 112, 4),
    slot(Item::PlayerPlayPause, 1_826, 112, 4),
    slot(Item::PlayerNext, 1_938, 112, 4),
    slot(Item::PlayerMore, 2_066, 104, 5),
];

/// Plexamp options; the close key leads back to the player page.
const PLAYER_MENU_PAGE: [Slot; 5] = [
    slot(Item::Close, APPS_CLOSE_X, APPS_CLOSE_WIDTH, 0),
    slot(Item::PlayerShuffle, 278, 461, 1),
    slot(Item::PlayerRepeat, 755, 461, 2),
    slot(Item::PlayerQueueKey, 1_232, 461, 3),
    slot(Item::PlayerRadio, 1_709, 461, 4),
];

/// The next four tracks of the Plexamp queue.
const PLAYER_QUEUE_PAGE: [Slot; 5] = [
    slot(Item::Close, APPS_CLOSE_X, APPS_CLOSE_WIDTH, 0),
    slot(Item::QueueEntry(0), 278, 461, 1),
    slot(Item::QueueEntry(1), 755, 461, 2),
    slot(Item::QueueEntry(2), 1_232, 461, 3),
    slot(Item::QueueEntry(3), 1_709, 461, 4),
];

const VOLUME_PAGE: [Slot; 6] = [
    slot(Item::Close, APPS_CLOSE_X, APPS_CLOSE_WIDTH, 0),
    slot(Item::Mute, 278, 140, 1),
    slot(Item::VolumeSlider, 434, 996, 2),
    slot(Item::Output, 1_446, 260, 3),
    slot(Item::Mic, 1_714, 220, 3),
    slot(Item::Effects, 1_942, 228, 3),
];

/// Without « Effets », the volume slider takes its place.
const VOLUME_PAGE_PLAIN: [Slot; 5] = [
    slot(Item::Close, APPS_CLOSE_X, APPS_CLOSE_WIDTH, 0),
    slot(Item::Mute, 278, 140, 1),
    slot(Item::VolumeSlider, 434, 1_224, 2),
    slot(Item::Output, 1_674, 260, 3),
    slot(Item::Mic, 1_942, 228, 3),
];

/// Without « auto », the display slider takes its place.
const LIGHTS_PAGE_PLAIN: [Slot; 5] = [
    slot(Item::Close, APPS_CLOSE_X, APPS_CLOSE_WIDTH, 0),
    slot(Item::DisplaySlider, 278, 864, 1),
    slot(Item::NightLight, 1_158, 136, 2),
    slot(Item::KeyboardSlider, 1_310, 664, 3),
    slot(Item::KeyboardToggle, 1_990, 180, 4),
];

/// With the colour theme (KDE): « Clair / Auto / Sombre » between night light and keyboard.
const LIGHTS_PAGE_PLAIN_THEME: [Slot; 8] = [
    slot(Item::Close, APPS_CLOSE_X, APPS_CLOSE_WIDTH, 0),
    slot(Item::DisplaySlider, 278, 680, 1),
    slot(Item::NightLight, 974, 136, 2),
    slot(Item::Theme(ColorTheme::Light), 1_126, 120, 3),
    slot(Item::Theme(ColorTheme::Auto), 1_254, 120, 3),
    slot(Item::Theme(ColorTheme::Dark), 1_382, 128, 3),
    slot(Item::KeyboardSlider, 1_526, 448, 4),
    slot(Item::KeyboardToggle, 1_990, 180, 5),
];

const LIGHTS_PAGE_THEME: [Slot; 9] = [
    slot(Item::Close, APPS_CLOSE_X, APPS_CLOSE_WIDTH, 0),
    slot(Item::DisplaySlider, 278, 536, 1),
    slot(Item::AutoBrightness, 830, 136, 2),
    slot(Item::NightLight, 974, 136, 2),
    slot(Item::Theme(ColorTheme::Light), 1_126, 120, 3),
    slot(Item::Theme(ColorTheme::Auto), 1_254, 120, 3),
    slot(Item::Theme(ColorTheme::Dark), 1_382, 128, 3),
    slot(Item::KeyboardSlider, 1_526, 448, 4),
    slot(Item::KeyboardToggle, 1_990, 180, 5),
];

const LIGHTS_PAGE: [Slot; 6] = [
    slot(Item::Close, APPS_CLOSE_X, APPS_CLOSE_WIDTH, 0),
    slot(Item::DisplaySlider, 278, 720, 1),
    slot(Item::AutoBrightness, 1_014, 136, 2),
    slot(Item::NightLight, 1_158, 136, 2),
    slot(Item::KeyboardSlider, 1_310, 664, 3),
    slot(Item::KeyboardToggle, 1_990, 180, 4),
];

/// System readings; the battery, at the right end, unfolds the power profiles
/// to its left like the main-page volume (see `system_slots`).
const SYSTEM_PAGE: [Slot; 4] = [
    slot(Item::Close, APPS_CLOSE_X, APPS_CLOSE_WIDTH, 0),
    slot(Item::CpuGraph, 278, 362, 1),
    slot(Item::Thermal, 656, 330, 2),
    slot(Item::Network, 1_002, 908, 3),
];
/// CPU, memory, GPU and VRAM side by side.
const RESOURCES_PAGE: [Slot; 4] = [
    slot(Item::CpuGraph, APPS_CLOSE_X, 668, 1),
    slot(Item::Memory, 854, 360, 2),
    slot(Item::Gpu, 1_230, 480, 3),
    slot(Item::Vram, 1_726, 444, 4),
];
/// Five shortcuts of the focused application, labels from `SystemInfo.shortcuts`.
const SHORTCUTS_PAGE: [Slot; 6] = [
    slot(Item::Close, APPS_CLOSE_X, APPS_CLOSE_WIDTH, 0),
    slot(Item::Shortcut(0), 278, 365, 1),
    slot(Item::Shortcut(1), 659, 365, 2),
    slot(Item::Shortcut(2), 1_040, 365, 3),
    slot(Item::Shortcut(3), 1_421, 365, 4),
    slot(Item::Shortcut(4), 1_802, 368, 5),
];
/// Wifi, IP address and VPN switch.
const NETWORK_PAGE: [Slot; 4] = [
    slot(Item::Close, APPS_CLOSE_X, APPS_CLOSE_WIDTH, 0),
    slot(Item::NetWifi, 278, 640, 1),
    slot(Item::NetIp, 934, 420, 2),
    slot(Item::NetVpn, 1_370, 800, 3),
];
/// Condition, wind, rain now and today, feels-like and humidity.
const WEATHER_PAGE: [Slot; 6] = [
    slot(Item::Close, APPS_CLOSE_X, APPS_CLOSE_WIDTH, 0),
    slot(Item::WeatherNow, 278, 370, 1),
    slot(Item::WeatherWind, 662, 340, 2),
    slot(Item::WeatherRain, 1_016, 370, 3),
    slot(Item::WeatherDay, 1_400, 390, 4),
    slot(Item::WeatherFeels, 1_804, 366, 5),
];
/// Compact battery reading, at the right end of the system page.
const BATTERY_X: u32 = 1_940;
const BATTERY_WIDTH: u32 = 230;
/// Left end of the unfolded power profiles: they cover everything after the CPU graph.
const POWER_LEFT: u32 = 656;
const FULL_CHARGE_WIDTH: u32 = 144;

/// Application and duration, microphone and camera, then speaker mute and volume.
const CALL_PAGE: [Slot; 6] = [
    slot(Item::Close, APPS_CLOSE_X, APPS_CLOSE_WIDTH, 0),
    slot(Item::CallInfo, 278, 640, 1),
    slot(Item::CallMic, 934, 300, 2),
    slot(Item::CallCamera, 1_242, 300, 2),
    slot(Item::Mute, 1_558, 140, 3),
    slot(Item::VolumePill, 1_706, 464, 3),
];

/// Clipboard, launcher, screenshot and screen recording.
const TOOLS_PAGE: [Slot; 5] = [
    slot(Item::Close, APPS_CLOSE_X, APPS_CLOSE_WIDTH, 0),
    slot(Item::ClipboardKey, 278, 280, 1),
    slot(Item::AppsLauncher, 574, 280, 2),
    slot(Item::Screenshot, 870, 520, 3),
    slot(Item::Record, 1_390, 780, 4),
];

/// Width kept for the icon at the left of sliders, the meter and labelled keys.
const ICON_ZONE: u32 = 64;
/// Width kept for the value at the right of sliders and meters.
const VALUE_ZONE: u32 = 86;
const SLIDER_TRACK_HEIGHT: u32 = 6;
/// Room for « 12,5 % · 54° » at the right of the main-page meter.
const METER_TEXT_ZONE: u32 = 170;
const SLIDER_KNOB: u32 = 24;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LaidOutItem {
    item: Item,
    bounds: Rectangle,
    group: u8,
}

/// Pure fixed-geometry layout and hit testing for the maintained default.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StockBar {
    width: u32,
    height: u32,
    capabilities: StockCapabilities,
    app_count: u8,
    page: Page,
    /// A call is in progress: the main-page meter becomes a way back to the call page.
    call_active: bool,
    /// A timer runs or rings: its chip shows on the main page.
    timer_on: bool,
    /// A notification banner covers the right of the main page.
    banner: bool,
    /// The timer alarm takes the whole bar: any touch stops it.
    alarm: bool,
    /// Plexamp is the player: the main-page meter (showing the track) opens its page.
    plexamp: bool,
    /// A player plays and `t1-plexamp state` describes it: the main-page meter shows
    /// its cover (or thumbnail), title and artist (Plexamp or any other MPRIS player).
    reading: bool,
    /// No player is open and `t1-agenda` gives a forecast: it takes the media keys' place.
    forecast: bool,
    /// The main-page meter shows the agenda (`t1-agenda` wrote something).
    agenda: bool,
    /// Unfolding of the main-page volume, or of the system-page power profiles
    /// (0 = compact key, `AUDIO_OPEN` = unfolded).
    audio_open: u16,
    /// Scroll of the clipboard strip in native pixels (0 = newest entry first).
    clip_scroll: u16,
}

impl StockBar {
    /// # Errors
    ///
    /// Rejects zero dimensions.
    pub const fn new(
        width: u32,
        height: u32,
        capabilities: StockCapabilities,
    ) -> Result<Self, StockSliceError> {
        if width == 0 || height == 0 {
            Err(StockSliceError::InvalidGeometry)
        } else {
            Ok(Self {
                width,
                height,
                capabilities,
                app_count: 0,
                page: Page::Main,
                call_active: false,
                timer_on: false,
                banner: false,
                alarm: false,
                plexamp: false,
                reading: false,
                forecast: false,
                agenda: false,
                audio_open: 0,
                clip_scroll: 0,
            })
        }
    }

    /// Same bar with `count` launcher entries; the page opens only with entries.
    #[must_use]
    pub const fn with_apps(self, count: u8, open: bool) -> Self {
        let page = match (open && count > 0, self.page) {
            (true, _) => Page::Apps,
            (false, Page::Apps) => Page::Main,
            (false, page) => page,
        };
        Self {
            app_count: count,
            page,
            ..self
        }
    }

    /// Same bar showing `page` (the launcher page needs entries).
    #[must_use]
    pub const fn with_page(self, page: Page) -> Self {
        let page = match page {
            Page::Apps if self.app_count == 0 => Page::Main,
            page => page,
        };
        Self { page, ..self }
    }

    /// Same bar with the clipboard strip scrolled by `scroll` native pixels.
    #[must_use]
    pub const fn with_clip_scroll(self, scroll: u16) -> Self {
        Self {
            clip_scroll: scroll,
            ..self
        }
    }

    #[must_use]
    pub const fn clip_scroll(self) -> u16 {
        self.clip_scroll
    }

    /// Clipboard entry under `x` (display pixels), gaps excluded.
    fn clip_entry_at(self, x: u32) -> Option<u8> {
        let start = self.scaled_x(CLIP_STRIP_X);
        let position = x.checked_sub(start)? + self.scaled_x(u32::from(self.clip_scroll));
        let pitch = self.scaled_x(CLIP_ENTRY_PITCH).max(1);
        (position % pitch < self.scaled_x(CLIP_ENTRY_WIDTH))
            .then(|| u8::try_from(position / pitch).ok())
            .flatten()
    }

    #[must_use]
    pub const fn capabilities_contain(self, capability: StockCapabilities) -> bool {
        self.capabilities.contains(capability)
    }

    /// Same bar knowing whether a timer runs (or rings): its chip shows on the main page.
    #[must_use]
    pub const fn with_timer(self, on: bool) -> Self {
        Self { timer_on: on, ..self }
    }

    /// Same bar knowing whether the timer alarm takes the whole bar.
    #[must_use]
    pub const fn with_alarm(self, on: bool) -> Self {
        Self { alarm: on, ..self }
    }

    /// Same bar knowing whether a notification banner shows (main page only).
    #[must_use]
    pub const fn with_banner(self, on: bool) -> Self {
        Self { banner: on, ..self }
    }

    /// Same bar knowing whether a call is in progress.
    #[must_use]
    pub const fn with_call(self, active: bool) -> Self {
        Self {
            call_active: active,
            ..self
        }
    }

    /// Same bar knowing whether the player followed is Plexamp.
    #[must_use]
    pub const fn with_plexamp(self, plexamp: bool) -> Self {
        Self { plexamp, ..self }
    }

    /// Same bar knowing whether the main-page meter shows the illustrated reading.
    #[must_use]
    pub const fn with_reading(self, reading: bool) -> Self {
        Self { reading, ..self }
    }

    /// Same bar knowing whether the main-page meter shows the agenda.
    #[must_use]
    pub const fn with_agenda(self, agenda: bool) -> Self {
        Self { agenda, ..self }
    }

    #[must_use]
    pub const fn agenda(self) -> bool {
        self.agenda
    }

    /// Same bar knowing whether a forecast is available for the media keys' place.
    #[must_use]
    pub const fn with_forecast(self, forecast: bool) -> Self {
        Self { forecast, ..self }
    }

    /// Same bar with the main-page volume unfolded to `permille` thousandths.
    #[must_use]
    pub const fn with_audio_open(self, permille: u16) -> Self {
        let audio_open = if permille > AUDIO_OPEN { AUDIO_OPEN } else { permille };
        Self { audio_open, ..self }
    }

    #[must_use]
    pub const fn plexamp(self) -> bool {
        self.plexamp
    }

    #[must_use]
    pub const fn reading(self) -> bool {
        self.reading
    }

    #[must_use]
    pub const fn forecast(self) -> bool {
        self.forecast
    }

    #[must_use]
    pub const fn audio_open(self) -> u16 {
        self.audio_open
    }

    #[must_use]
    pub const fn apps_open(self) -> bool {
        matches!(self.page, Page::Apps)
    }

    #[must_use]
    pub const fn page(self) -> Page {
        self.page
    }

    #[must_use]
    pub const fn width(self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(self) -> u32 {
        self.height
    }

    #[must_use]
    pub(crate) fn escape_right(self) -> u32 {
        let bounds = self.escape_bounds();
        bounds.x.saturating_add(bounds.width)
    }

    /// # Errors
    ///
    /// Rejects a changed frame geometry or an internally invalid draw.
    pub fn render(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        fn_held: bool,
        levels: StockLevels,
    ) -> Result<(), StockSliceError> {
        self.render_pressed(frame, fn_held, levels, None)
    }

    /// Draws the surface; `apps` supplies launcher icons by index.
    ///
    /// # Errors
    ///
    /// Rejects a changed frame geometry or an internally invalid draw.
    pub fn render_with_apps(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        fn_held: bool,
        levels: StockLevels,
        pressed: Option<StockAction>,
        apps: &[AppIcon],
    ) -> Result<(), StockSliceError> {
        self.render_page(frame, fn_held, levels, pressed, apps, &SystemInfo::default())
    }

    /// Draws the surface with launcher icons and system readings.
    ///
    /// # Errors
    ///
    /// Rejects a changed frame geometry or an internally invalid draw.
    pub fn render_page(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        fn_held: bool,
        levels: StockLevels,
        pressed: Option<StockAction>,
        apps: &[AppIcon],
        system: &SystemInfo,
    ) -> Result<(), StockSliceError> {
        if frame.width() != self.width || frame.height() != self.height {
            return Err(StockSliceError::FrameGeometryMismatch);
        }
        frame.clear(BACKGROUND);
        if fn_held {
            self.render_function_row(frame, pressed)
        } else {
            self.render_normal_row(frame, levels, pressed, apps, system)
        }
    }

    /// Draws the fixed surface with an optional actively pressed control.
    ///
    /// # Errors
    ///
    /// Rejects a changed frame geometry or an internally invalid draw.
    pub fn render_pressed(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        fn_held: bool,
        levels: StockLevels,
        pressed: Option<StockAction>,
    ) -> Result<(), StockSliceError> {
        self.render_with_apps(frame, fn_held, levels, pressed, &[])
    }

    /// Maps a completed tap to one currently visible action.
    #[must_use]
    pub fn action_for_gesture(self, gesture: Gesture, fn_held: bool) -> Option<StockAction> {
        let Gesture::Tap(contact) = gesture else {
            return None;
        };
        self.action_at(contact, fn_held)
    }

    /// Maps an active display contact to the control beneath it.
    #[must_use]
    pub fn action_at(self, contact: DisplayContact, fn_held: bool) -> Option<StockAction> {
        if contact.x() >= f64::from(self.width) || contact.y() >= f64::from(self.height) {
            return None;
        }
        let x = display_coordinate(contact.x());
        let y = display_coordinate(contact.y());
        if self.alarm {
            return Some(StockAction::TimerToggle);
        }
        if fn_held {
            return self.function_hit_test(x, y);
        }
        if contains(self.escape_bounds(), x, y) {
            return Some(StockAction::Escape);
        }
        if self.apps_open() {
            if contains(self.apps_close_bounds(), x, y) {
                return Some(StockAction::ToggleApps);
            }
            return (0..self.app_count)
                .find(|index| contains(self.app_slot(*index), x, y))
                .map(StockAction::LaunchApp);
        }
        if self.banner_shown() && x >= self.scaled_x(BANNER_X) {
            return Some(if x >= self.scaled_x(BANNER_X + BANNER_WIDTH - BANNER_CROSS) {
                StockAction::NotificationDismiss
            } else {
                StockAction::NotificationOpen
            });
        }
        if self.page == Page::Clipboard && x >= self.scaled_x(CLIP_STRIP_X) {
            return self.clip_entry_at(x).map(StockAction::CopyClipboard);
        }
        let item = self
            .page_items()
            .into_iter()
            .find(|item| contains(item.bounds, x, y))?;
        self.item_action(item, x)
    }

    /// Horizontal distance of the swipe, in display pixels.
    #[must_use]
    pub fn swipe_distance(self) -> f64 {
        f64::from(self.scaled_x(SWIPE_DISTANCE).max(1))
    }

    /// Whether a press here may start the swipe that opens the shortcuts page: the
    /// middle of the main page (media keys and meter), where nothing follows a finger.
    #[must_use]
    pub fn swipe_zone_at(self, contact: DisplayContact, fn_held: bool) -> bool {
        let x = contact.x();
        self.page == Page::Main
            && !fn_held
            && !self.apps_open()
            && !self.banner_shown()
            && x >= f64::from(self.scaled_x(SWIPE_ZONE_X))
            && x < f64::from(self.scaled_x(SWIPE_ZONE_END))
            && self.drag_action_at(contact, false).is_none()
    }

    /// Slider value under a dragging contact, for the controls that follow the
    /// finger (sliders, and the volume key of the main page).
    #[must_use]
    pub fn drag_action_at(self, contact: DisplayContact, fn_held: bool) -> Option<StockAction> {
        if fn_held || self.apps_open() || contact.x() >= f64::from(self.width) {
            return None;
        }
        let x = display_coordinate(contact.x());
        let item = self
            .page_items()
            .into_iter()
            .find(|item| x >= item.bounds.x && x < item.bounds.x + item.bounds.width)?;
        match item.item {
            Item::PlayerWave => Some(StockAction::PlayerScrub(self.wave_permille(item.bounds, x))),
            // 5 to 90 minutes along the chip, in steps of 5
            Item::TimerChip => Some(StockAction::SetTimerMinutes(
                5 * (1 + u8::try_from(u32::from(self.drag_value(item.bounds.x, item.bounds.width, x)) * 17 / 100).unwrap_or(17)),
            )),
            Item::Lights => {
                let half = item.bounds.width / 2;
                let (start, capability) = if x < item.bounds.x + half {
                    (item.bounds.x, StockCapabilities::DISPLAY_BRIGHTNESS)
                } else {
                    (item.bounds.x + half, StockCapabilities::KEYBOARD_BACKLIGHT)
                };
                if !self.capabilities.contains(capability) {
                    return None;
                }
                let value = self.drag_value(start, half, x);
                Some(if capability == StockCapabilities::DISPLAY_BRIGHTNESS {
                    StockAction::SetDisplayBrightness(value)
                } else {
                    StockAction::SetKeyboardBacklight(value)
                })
            }
            // compact volume key: a drag sets the volume along the key (a tap still unfolds it)
            Item::AudioKey => self
                .item_available(Item::AudioKey)
                .then(|| StockAction::SetVolume(self.drag_value(item.bounds.x, item.bounds.width, x))),
            Item::VolumePill => self.item_available(Item::VolumePill).then(|| {
                StockAction::SetVolume(self.slider_value(item.bounds, x))
            }),
            Item::VolumeSlider | Item::DisplaySlider | Item::KeyboardSlider => {
                self.item_action(item, x)
            }
            _ => None,
        }
    }

    fn item_action(self, item: LaidOutItem, x: u32) -> Option<StockAction> {
        if !self.item_available(item.item) {
            return None;
        }
        Some(match item.item {
            Item::Apps => StockAction::OpenPage(Page::Tools),
            Item::AppsLauncher => StockAction::ToggleApps,
            Item::TimerChip => StockAction::TimerToggle,
            Item::Screenshot => StockAction::Screenshot,
            Item::Record => StockAction::ToggleRecording,
            Item::Close => StockAction::ClosePage,
            Item::Lights => StockAction::OpenPage(Page::Lights),
            Item::MediaPrevious => StockAction::MediaPrevious,
            Item::MediaPlayPause => StockAction::MediaPlayPause,
            Item::MediaNext => StockAction::MediaNext,
            // a touch on the forecast plays its animation again
            Item::Forecast => StockAction::AnimateWeather,
            Item::SystemMeter if self.call_active => StockAction::OpenPage(Page::Call),
            Item::SystemMeter if self.plexamp => StockAction::OpenPage(Page::Player),
            // the agenda opens the calendar; a long press still opens the system page
            Item::SystemMeter if self.agenda && !self.reading => StockAction::OpenCalendar,
            Item::SystemMeter => StockAction::OpenPage(Page::System),
            Item::ClipboardKey => StockAction::OpenPage(Page::Clipboard),
            Item::Mute => StockAction::ToggleMute,
            Item::VolumePill | Item::AudioMore => StockAction::OpenPage(Page::Volume),
            Item::AudioKey => StockAction::ExpandAudio,
            Item::VolumeSlider => StockAction::SetVolume(self.slider_value(item.bounds, x)),
            Item::Output => StockAction::CycleOutput,
            Item::Mic => StockAction::ToggleMic,
            Item::Effects => StockAction::ToggleEffects,
            Item::DisplaySlider => {
                StockAction::SetDisplayBrightness(self.slider_value(item.bounds, x))
            }
            Item::AutoBrightness => StockAction::ToggleAutoBrightness,
            Item::NightLight => StockAction::ToggleNightLight,
            Item::KeyboardSlider => {
                StockAction::SetKeyboardBacklight(self.slider_value(item.bounds, x))
            }
            Item::KeyboardToggle => StockAction::ToggleKeyboardLight,
            Item::CallMic => StockAction::ToggleMic,
            Item::CallCamera if self.capabilities.contains(StockCapabilities::NO_CAMERA_SWITCH) => {
                return None;
            }
            Item::CallCamera => StockAction::ToggleCamera,
            Item::Profile(profile) => StockAction::SetPowerProfile(profile),
            Item::FullCharge => StockAction::ToggleFullCharge,
            Item::Theme(theme) => StockAction::SetTheme(theme),
            Item::BatteryInfo if matches!(self.page, Page::System) => StockAction::TogglePower,
            Item::PlayerTrack => StockAction::OpenPage(Page::PlayerQueue),
            Item::PlayerWave => StockAction::Player(PlayerOp::Seek(self.wave_permille(item.bounds, x))),
            Item::PlayerLove => StockAction::Player(PlayerOp::Love),
            Item::PlayerPrevious => StockAction::Player(PlayerOp::Previous),
            Item::PlayerPlayPause => StockAction::Player(PlayerOp::PlayPause),
            Item::PlayerNext => StockAction::Player(PlayerOp::Next),
            Item::PlayerMore => StockAction::OpenPage(Page::PlayerMenu),
            Item::PlayerShuffle => StockAction::Player(PlayerOp::Shuffle),
            Item::PlayerRepeat => StockAction::Player(PlayerOp::Repeat),
            Item::PlayerQueueKey => StockAction::OpenPage(Page::PlayerQueue),
            Item::PlayerRadio => StockAction::Player(PlayerOp::Radio),
            Item::QueueEntry(index) => StockAction::PlayerJump(index),
            Item::Shortcut(index) => StockAction::Shortcut(index + 1),
            Item::CpuGraph if self.page == Page::System => StockAction::OpenPage(Page::Resources),
            Item::CpuGraph if self.page == Page::Resources => StockAction::ClosePage,
            Item::Network => StockAction::OpenPage(Page::Network),
            Item::NetVpn => StockAction::ToggleVpn,
            Item::CpuGraph
            | Item::Thermal
            | Item::Memory
            | Item::Vram
            | Item::BatteryInfo
            | Item::Gpu
            | Item::NetWifi
            | Item::NetIp
            | Item::WeatherNow
            | Item::WeatherWind
            | Item::WeatherRain
            | Item::WeatherFeels
            | Item::WeatherDay
            | Item::CallInfo => {
                return None;
            }
        })
    }

    /// Bars of the waveform: between the elapsed and remaining times.
    fn wave_track(self, bounds: Rectangle) -> Rectangle {
        let side = self.scaled_x(WAVE_TIME_ZONE);
        Rectangle {
            x: bounds.x + side,
            width: bounds.width.saturating_sub(2 * side).max(1),
            ..bounds
        }
    }

    /// Position in thousandths of the track under `x` on the waveform.
    fn wave_permille(self, bounds: Rectangle, x: u32) -> u16 {
        let track = self.wave_track(bounds);
        let offset = x.saturating_sub(track.x).min(track.width);
        u16::try_from(u64::from(offset) * 1_000 / u64::from(track.width)).unwrap_or(1_000)
    }

    /// Track of a slider (or of the volume key): between the icon and the value.
    fn slider_track(self, bounds: Rectangle) -> Rectangle {
        let left = self.scaled_x(ICON_ZONE);
        let right = self.scaled_x(VALUE_ZONE);
        Rectangle {
            x: bounds.x + left,
            width: bounds.width.saturating_sub(left + right).max(1),
            ..bounds
        }
    }

    /// Percentage at `x`, clamped to the track ends so the extremes are easy to hit.
    /// 0..=100 along a key dragged from `start` over `width`, ends clamped (a
    /// margin on each side) so 0 and 100 are easy to reach.
    fn drag_value(self, start: u32, width: u32, x: u32) -> u8 {
        let margin = self.scaled_x(16).min(width / 4);
        let start = start + margin;
        let span = width.saturating_sub(2 * margin).max(1);
        u8::try_from((u64::from(x.saturating_sub(start).min(span)) * 100 + u64::from(span) / 2) / u64::from(span))
            .unwrap_or(100)
    }

    fn slider_value(self, bounds: Rectangle, x: u32) -> u8 {
        let track = self.slider_track(bounds);
        let offset = x.saturating_sub(track.x).min(track.width);
        u8::try_from((u64::from(offset) * 100 + u64::from(track.width) / 2) / u64::from(track.width))
            .unwrap_or(100)
    }

    fn render_normal_row(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        levels: StockLevels,
        pressed: Option<StockAction>,
        apps: &[AppIcon],
        system: &SystemInfo,
    ) -> Result<(), StockSliceError> {
        self.draw_plate(
            frame,
            self.escape_bounds(),
            CAPSULE_RADIUS,
            StockAction::Escape,
            pressed,
        )?;
        stock_art::draw_label(frame, self.escape_bounds(), stock_labels::ESC, LABEL)?;
        if self.apps_open() {
            let key = self.apps_close_bounds();
            self.draw_plate(frame, key, CAPSULE_RADIUS, StockAction::ToggleApps, pressed)?;
            stock_art::draw_symbol(frame, key, Symbol::Close, LABEL)?;
            return self.render_apps(frame, pressed, apps);
        }
        let items = self.page_items();
        let mut start = 0;
        while start < items.len() {
            let group = items[start].group;
            let end = items[start..]
                .iter()
                .position(|item| item.group != group)
                .map_or(items.len(), |offset| start + offset);
            let members = &items[start..end];
            let (head, tail) = (members[0], members[members.len() - 1]);
            let capsule = Rectangle {
                width: tail.bounds.x + tail.bounds.width - head.bounds.x,
                ..head.bounds
            };
            stock_art::draw_gradient_plate(
                frame,
                capsule,
                self.scaled_y(CAPSULE_RADIUS).max(1),
                PLATE_TOP,
                PLATE_BOTTOM,
            )?;
            for (index, item) in members.iter().enumerate() {
                if index > 0 {
                    self.draw_separator(frame, item.bounds)?;
                }
                self.draw_highlight(frame, *item, levels, pressed)?;
                self.draw_item(frame, *item, levels, system)?;
            }
            start = end;
        }
        if self.page() == Page::Clipboard {
            self.draw_clipboard_strip(frame, pressed, system)?;
        }
        if self.banner_shown() {
            self.draw_banner(frame, pressed, system)?;
        }
        if self.alarm {
            self.draw_alarm(frame, system)?;
        }
        Ok(())
    }

    /// The clipboard strip: drawn whole entries in a wider scratch frame (the
    /// drawing helpers do not clip), then its visible window copied in, and a
    /// scroll bar under it when the history is longer than the bar.
    fn draw_clipboard_strip(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        pressed: Option<StockAction>,
        system: &SystemInfo,
    ) -> Result<(), StockSliceError> {
        let area = Rectangle {
            x: self.scaled_x(CLIP_STRIP_X),
            y: self.scaled_y(PLATE_Y),
            width: self.width.saturating_sub(self.scaled_x(CLIP_STRIP_X)).max(1),
            height: self.scaled_y(PLATE_HEIGHT).max(1),
        };
        let pitch = self.scaled_x(CLIP_ENTRY_PITCH).max(1);
        let entry_width = self.scaled_x(CLIP_ENTRY_WIDTH).max(1);
        let scroll = self.scaled_x(u32::from(self.clip_scroll));
        // the scratch frame starts one pitch left of the window and ends one right
        let scratch_width = area.width + 2 * pitch;
        let mut pixels = vec![0_u8; usize::try_from(scratch_width * area.height * 4).unwrap_or(0)];
        let mut scratch = Xrgb8888Frame::new(scratch_width, area.height, scratch_width * 4, &mut pixels)?;
        scratch.clear(BACKGROUND);
        let count = system.clipboard.len().max(1);
        let first = scroll / pitch;
        let inset = self.scaled_y(PRESSED_INSET);
        let padding = self.scaled_x(14);
        for index in first..=(scroll + area.width) / pitch {
            let Ok(position) = usize::try_from(index) else { break };
            if position >= count {
                break;
            }
            let left = pitch + index * pitch - scroll;
            let bounds = Rectangle {
                x: left,
                y: 0,
                width: entry_width,
                height: area.height,
            };
            stock_art::draw_gradient_plate(
                &mut scratch,
                bounds,
                self.scaled_y(CAPSULE_RADIUS).max(1),
                PLATE_TOP,
                PLATE_BOTTOM,
            )?;
            if u8::try_from(index).is_ok_and(|index| pressed == Some(StockAction::CopyClipboard(index))) {
                stock_art::draw_gradient_plate(
                    &mut scratch,
                    Rectangle {
                        x: left + inset,
                        y: inset,
                        width: entry_width.saturating_sub(2 * inset).max(1),
                        height: area.height.saturating_sub(2 * inset).max(1),
                    },
                    self.scaled_y(CAPSULE_RADIUS - PRESSED_INSET).max(1),
                    PRESSED_TOP,
                    PRESSED_BOTTOM,
                )?;
            }
            let text = system
                .clipboard
                .get(position)
                .map_or("Historique vide", String::as_str);
            let text_bounds = Rectangle {
                x: left + padding,
                width: entry_width.saturating_sub(2 * padding).max(1),
                ..bounds
            };
            stock_art::draw_text(&mut scratch, text_bounds, text, LABEL, Align::Center)?;
        }
        // XRGB (B, G, R, X) of the window to opaque RGBA
        let row_bytes = usize::try_from(scratch_width * 4).unwrap_or(0);
        let skip = usize::try_from(pitch * 4).unwrap_or(0);
        let window = usize::try_from(area.width * 4).unwrap_or(0);
        let mut rgba = Vec::with_capacity(window * usize::try_from(area.height).unwrap_or(0));
        for row in scratch.as_bytes().chunks_exact(row_bytes) {
            for pixel in row[skip..skip + window].chunks_exact(4) {
                rgba.extend_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
            }
        }
        frame.blend_rgba(area, &rgba)?;
        let max_scroll = u32::from(clipboard_max_scroll(system.clipboard.len()));
        if max_scroll > 0 {
            let total = area.width + self.scaled_x(max_scroll);
            let thumb = (area.width * area.width / total).max(self.scaled_x(40));
            let travel = area.width.saturating_sub(thumb);
            let offset = travel * u32::from(self.clip_scroll).min(max_scroll) / max_scroll;
            let height = self.scaled_y(3).max(2);
            let y = (area.y + area.height).saturating_sub(self.scaled_y(4) + height);
            speck(frame, area.x + offset, y, (thumb, height), LABEL, 150);
        }
        Ok(())
    }

    /// Pressed (or playing) shading of a key.
    fn draw_highlight(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        item: LaidOutItem,
        levels: StockLevels,
        pressed: Option<StockAction>,
    ) -> Result<(), StockSliceError> {
        let is_pressed = !is_slider(item.item)
            && pressed.is_some()
            && pressed == self.item_action(item, item.bounds.x);
        let playing = matches!(item.item, Item::MediaPlayPause | Item::PlayerPlayPause)
            && matches!(levels.playing, Some(true));
        let (top, bottom) = match (is_pressed, playing) {
            (true, false) => (PRESSED_TOP, PRESSED_BOTTOM),
            (true, true) => (PLAYING_PRESSED_TOP, PLAYING_PRESSED_BOTTOM),
            (false, true) => (PLAYING_TOP, PLAYING_BOTTOM),
            (false, false) => return Ok(()),
        };
        let inset = self.scaled_y(PRESSED_INSET);
        stock_art::draw_gradient_plate(
            frame,
            Rectangle {
                x: item.bounds.x + inset,
                y: item.bounds.y + inset,
                width: item.bounds.width.saturating_sub(2 * inset).max(1),
                height: item.bounds.height.saturating_sub(2 * inset).max(1),
            },
            self.scaled_y(CAPSULE_RADIUS - PRESSED_INSET).max(1),
            top,
            bottom,
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    fn draw_item(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        item: LaidOutItem,
        levels: StockLevels,
        system: &SystemInfo,
    ) -> Result<(), StockSliceError> {
        let bounds = item.bounds;
        let icon_zone = Rectangle {
            width: self.scaled_x(ICON_ZONE).min(bounds.width),
            ..bounds
        };
        let value_zone = Rectangle {
            x: bounds.x + bounds.width.saturating_sub(self.scaled_x(VALUE_ZONE)),
            width: self.scaled_x(VALUE_ZONE).min(bounds.width).saturating_sub(self.scaled_x(14)),
            ..bounds
        };
        let volume_color = if levels.muted {
            MUTED_LABEL
        } else if levels.external_output {
            EXTERNAL_OUTPUT_LABEL
        } else {
            LABEL
        };
        let volume_fill = match levels.volume {
            _ if levels.muted => MUTED_LABEL,
            Some(volume) if volume > LOUD_VOLUME_PERCENT => LOUD_GAUGE_FILL,
            _ => GAUGE_FILL,
        };
        match item.item {
            Item::Apps | Item::AppsLauncher => stock_art::draw_symbol(frame, bounds, Symbol::Apps, LABEL)?,
            Item::TimerChip => {
                let (text, color) = match levels.timer_remaining {
                    Some(left) => (format!("{}:{:02}", left / 60, left % 60), PROGRESS_FILL),
                    None if levels.timer_ringing => ("0:00".to_owned(), MUTED_LABEL),
                    None => (format!("{} min", levels.timer_minutes), LABEL),
                };
                self.draw_icon_and_label(frame, bounds, Symbol::Timer, &text, color)?;
            }
            Item::Screenshot => {
                self.draw_icon_and_label(frame, bounds, Symbol::Screenshot, "Capture d'écran", LABEL)?;
            }
            Item::Record => match levels.recording_seconds {
                Some(seconds) => {
                    let text = format!("Arrêter · {}:{:02}", seconds / 60, seconds % 60);
                    self.draw_icon_and_label(frame, bounds, Symbol::Record, &text, MUTED_LABEL)?;
                }
                None => self.draw_icon_and_label(frame, bounds, Symbol::Record, "Enregistrer l'écran", LABEL)?,
            },
            Item::ClipboardKey => stock_art::draw_symbol(frame, bounds, Symbol::Clipboard, LABEL)?,
            Item::Close => stock_art::draw_symbol(frame, bounds, Symbol::Close, LABEL)?,
            Item::Lights => {
                // display and keyboard side by side, each with its gauge, one tap target
                let half = bounds.width / 2;
                let display = Rectangle { width: half, ..bounds };
                let keyboard = Rectangle {
                    x: bounds.x + half,
                    width: bounds.width - half,
                    ..bounds
                };
                if self.capabilities.contains(StockCapabilities::DISPLAY_BRIGHTNESS) {
                    let color = if levels.night_light { NIGHT_LIGHT_LABEL } else { LABEL };
                    stock_art::draw_symbol(frame, display, Symbol::DisplayUp, color)?;
                    if let Some(level) = levels.display_brightness {
                        let track = self.draw_gauge(frame, display, u16::from(level) * 10, GAUGE_FILL)?;
                        if levels.auto_brightness == Some(false) {
                            self.draw_manual_dot(frame, track)?;
                        }
                    }
                }
                if self.capabilities.contains(StockCapabilities::KEYBOARD_BACKLIGHT) {
                    let off = matches!(levels.keyboard_backlight, Some(0));
                    let color = if off { BACKLIGHT_OFF_LABEL } else { LABEL };
                    stock_art::draw_symbol(frame, keyboard, Symbol::KeyboardUp, color)?;
                    if let Some(level) = levels.keyboard_backlight {
                        self.draw_gauge(frame, keyboard, u16::from(level) * 10, GAUGE_FILL)?;
                    }
                }
            }
            Item::MediaPrevious | Item::PlayerPrevious => {
                stock_art::draw_symbol(frame, self.optical_shift(bounds, false), Symbol::Previous, LABEL)?;
            }
            Item::MediaPlayPause => {
                let symbol = match levels.playing {
                    Some(true) => Symbol::Pause,
                    Some(false) => Symbol::Play,
                    None => Symbol::PlayPause,
                };
                stock_art::draw_symbol(frame, bounds, symbol, LABEL)?;
            }
            Item::MediaNext | Item::PlayerNext => {
                stock_art::draw_symbol(frame, self.optical_shift(bounds, true), Symbol::Next, LABEL)?;
            }
            Item::SystemMeter if bounds.width < self.scaled_x(METER_CONTENT_WIDTH) => {}
            Item::SystemMeter if levels.call.is_some() => {
                // during a call the meter shows the call and leads back to its page
                let app = levels.call.map_or("Appel", CallApp::label);
                let (minutes, seconds) = (levels.call_seconds / 60, levels.call_seconds % 60);
                let text = format!("{app} · {minutes}:{seconds:02}");
                let color = if levels.mic_muted == Some(true) { MUTED_LABEL } else { PROGRESS_FILL };
                self.draw_icon_and_label(frame, bounds, Symbol::Call, &text, color)?;
            }
            Item::SystemMeter if self.reading && system.player.present => {
                // cover (or video thumbnail), title over artist and the progress in the
                // cover colour when the player gives one; a touch opens the Plexamp page,
                // or the system page for another player
                self.draw_now_playing(frame, bounds, system)?;
            }
            Item::SystemMeter
                if levels.playing == Some(true) && system.now_playing.is_some() =>
            {
                // while a player plays, the meter shows the track (tap: system page as before)
                let label = system.now_playing.as_deref().unwrap_or_default();
                let margin = self.scaled_x(14);
                let inner = Rectangle {
                    x: bounds.x + margin,
                    width: bounds.width.saturating_sub(2 * margin).max(1),
                    ..bounds
                };
                self.draw_icon_and_label(frame, inner, Symbol::Play, label, LABEL)?;
            }
            Item::Forecast => {
                self.draw_forecast(frame, bounds, &system.agenda.forecast, system.agenda.animation_ms)?;
            }
            Item::WeatherNow => match system.agenda.weather {
                Some(weather) => {
                    let text = format!("{}° · {}", weather.celsius, weather.icon.label());
                    self.draw_weather_and_label(frame, bounds, weather.icon, &text, None)?;
                }
                None => {
                    stock_art::draw_text(frame, bounds, "Météo –", LABEL, Align::Center)?;
                }
            },
            Item::WeatherWind => {
                let detail = system.agenda.detail;
                let text = match (detail.wind_kmh, detail.wind_deg) {
                    (Some(kmh), Some(deg)) => format!("Vent {kmh} km/h du {}", compass(deg)),
                    (Some(kmh), None) => format!("Vent {kmh} km/h"),
                    _ => "Vent –".to_owned(),
                };
                stock_art::draw_text(frame, bounds, &text, LABEL, Align::Center)?;
            }
            Item::WeatherRain => {
                let detail = system.agenda.detail;
                let text = match (detail.rain_tenths, detail.rain_pct) {
                    (Some(tenths), Some(pct)) => {
                        format!("Pluie {},{} mm · {pct} % dans 1 h", tenths / 10, tenths % 10)
                    }
                    (Some(tenths), None) => format!("Pluie {},{} mm", tenths / 10, tenths % 10),
                    _ => "Pluie –".to_owned(),
                };
                stock_art::draw_text(frame, bounds, &text, LABEL, Align::Center)?;
            }
            Item::WeatherFeels => {
                let detail = system.agenda.detail;
                let text = match (detail.feels, detail.humidity) {
                    (Some(feels), Some(humidity)) => format!("Ressenti {feels}° · humidité {humidity} %"),
                    (Some(feels), None) => format!("Ressenti {feels}°"),
                    _ => "Ressenti –".to_owned(),
                };
                stock_art::draw_text(frame, bounds, &text, LABEL, Align::Center)?;
            }
            Item::WeatherDay => {
                let detail = system.agenda.detail;
                let text = match (detail.day_rain_tenths, detail.day_rain_pct) {
                    (Some(tenths), Some(pct)) => {
                        format!("Pluie aujourd'hui {},{} mm · risque {pct} %", tenths / 10, tenths % 10)
                    }
                    (Some(tenths), None) => format!("Pluie aujourd'hui {},{} mm", tenths / 10, tenths % 10),
                    _ => "Pluie aujourd'hui –".to_owned(),
                };
                stock_art::draw_text(frame, bounds, &text, LABEL, Align::Center)?;
            }
            Item::SystemMeter if !system.agenda.is_empty() => {
                // next appointment and weather instead of the CPU meter, which stays on
                // the system page (a touch still opens it): redrawn at most once a minute
                self.draw_agenda(frame, bounds, &system.agenda)?;
            }
            Item::SystemMeter => {
                stock_art::draw_symbol(frame, icon_zone, Symbol::Cpu, LABEL)?;
                let text_width = self.scaled_x(METER_TEXT_ZONE);
                let graph = Rectangle {
                    x: bounds.x + icon_zone.width,
                    width: bounds
                        .width
                        .saturating_sub(icon_zone.width + text_width)
                        .max(1),
                    ..bounds
                };
                self.draw_history(frame, graph, system, 2)?;
                let text = match (system.cpu(), system.temperature_c) {
                    (Some(cpu), Some(celsius)) => format!("{} · {celsius}°", cpu_text(cpu)),
                    (Some(cpu), None) => cpu_text(cpu),
                    (None, Some(celsius)) => format!("{celsius}°"),
                    (None, None) => "–".to_owned(),
                };
                let zone = Rectangle {
                    x: bounds.x + bounds.width.saturating_sub(text_width),
                    width: text_width.saturating_sub(self.scaled_x(14)),
                    ..bounds
                };
                stock_art::draw_text(frame, zone, &text, LABEL, Align::Right)?;
            }
            Item::PlayerTrack => self.draw_track(frame, bounds, system)?,
            Item::PlayerWave => self.draw_wave(frame, bounds, system)?,
            Item::PlayerLove => {
                let player = &system.player;
                let (symbol, color) = match (player.server, player.loved) {
                    (false, _) => (Symbol::HeartOutline, DIM_LABEL),
                    (true, true) => (Symbol::Heart, LOVED),
                    (true, false) => (Symbol::HeartOutline, LABEL),
                };
                stock_art::draw_symbol(frame, bounds, symbol, color)?;
            }
            Item::PlayerPlayPause => {
                let symbol = if system.player.playing { Symbol::Pause } else { Symbol::Play };
                stock_art::draw_symbol(frame, bounds, symbol, LABEL)?;
            }
            Item::PlayerMore => stock_art::draw_symbol(frame, bounds, Symbol::More, LABEL)?,
            Item::PlayerShuffle => {
                let color = if system.player.shuffle { self.accent(system) } else { LABEL };
                let text = if system.player.shuffle { "Aléatoire" } else { "Dans l’ordre" };
                self.draw_icon_and_label(frame, bounds, Symbol::Shuffle, text, color)?;
            }
            Item::PlayerRepeat => {
                let (symbol, text, color) = match system.player.repeat {
                    Repeat::Off => (Symbol::Repeat, "Sans répétition", LABEL),
                    Repeat::All => (Symbol::Repeat, "Répéter la file", self.accent(system)),
                    Repeat::One => (Symbol::RepeatOne, "Répéter le titre", self.accent(system)),
                };
                self.draw_icon_and_label(frame, bounds, symbol, text, color)?;
            }
            Item::PlayerQueueKey => {
                let color = if system.player.server { LABEL } else { DIM_LABEL };
                self.draw_icon_and_label(frame, bounds, Symbol::Queue, "File d’attente", color)?;
            }
            Item::PlayerRadio => {
                let color = if system.player.server { LABEL } else { DIM_LABEL };
                self.draw_icon_and_label(frame, bounds, Symbol::Radio, "Radio de l’artiste", color)?;
            }
            Item::Shortcut(index) => {
                if let Some(label) = system.shortcuts.get(usize::from(index)) {
                    stock_art::draw_text(frame, bounds, label, LABEL, Align::Center)?;
                }
            }
            Item::QueueEntry(index) => match system.player.queue.get(usize::from(index)) {
                Some(entry) => self.draw_cover_and_lines(
                    frame,
                    bounds,
                    entry.cover.as_deref(),
                    &entry.title,
                    &entry.artist,
                )?,
                None if index == 0 => {
                    let text = if system.player.server { "File vide" } else { "Serveur Plex injoignable" };
                    stock_art::draw_text(frame, bounds, text, DIM_LABEL, Align::Center)?;
                }
                None => {}
            },
            Item::Mute => {
                let color = if levels.muted { MUTED_LABEL } else { volume_color };
                stock_art::draw_symbol(frame, bounds, Symbol::Mute, color)?;
            }
            Item::VolumePill | Item::AudioKey => {
                stock_art::draw_symbol(frame, icon_zone, Symbol::VolumeUp, volume_color)?;
                if let Some(volume) = levels.volume {
                    self.draw_gauge(frame, bounds, u16::from(volume) * 10, volume_fill)?;
                }
                stock_art::draw_text(frame, value_zone, &percent_text(levels.volume), LABEL, Align::Right)?;
            }
            Item::VolumeSlider => {
                stock_art::draw_symbol(frame, icon_zone, Symbol::VolumeUp, volume_color)?;
                self.draw_slider(frame, bounds, levels.volume, volume_fill)?;
                stock_art::draw_text(frame, value_zone, &percent_text(levels.volume), LABEL, Align::Right)?;
            }
            Item::Output => {
                let (symbol, label) = output_symbol(levels.output);
                match levels.headset_battery {
                    Some(battery) => {
                        let text = format!("{label} · {battery} %");
                        self.draw_icon_and_label(frame, bounds, symbol, &text, battery_color(battery))?;
                    }
                    None => self.draw_icon_and_label(frame, bounds, symbol, label, LABEL)?,
                }
            }
            Item::AudioMore => {
                let (symbol, _) = output_symbol(levels.output);
                match levels.headset_battery {
                    Some(battery) => {
                        let text = format!("{battery} %");
                        self.draw_icon_and_label(frame, bounds, symbol, &text, battery_color(battery))?;
                    }
                    None => stock_art::draw_symbol(frame, bounds, symbol, volume_color)?,
                }
            }
            Item::Mic => {
                let (symbol, color) = match levels.mic_muted {
                    Some(true) => (Symbol::MicOff, MUTED_LABEL),
                    _ => (Symbol::Mic, LABEL),
                };
                self.draw_icon_and_label(frame, bounds, symbol, "Micro", color)?;
            }
            Item::Effects => {
                let color = match levels.effects {
                    Some(true) => PROGRESS_FILL,
                    Some(false) => DIM_LABEL,
                    None => LABEL,
                };
                self.draw_icon_and_label(frame, bounds, Symbol::Effects, "Effets", color)?;
            }
            Item::DisplaySlider => {
                let color = if levels.night_light { NIGHT_LIGHT_LABEL } else { LABEL };
                stock_art::draw_symbol(frame, icon_zone, Symbol::DisplayUp, color)?;
                self.draw_slider(frame, bounds, levels.display_brightness, GAUGE_FILL)?;
                stock_art::draw_text(
                    frame,
                    value_zone,
                    &percent_text(levels.display_brightness),
                    LABEL,
                    Align::Right,
                )?;
            }
            Item::AutoBrightness => {
                let color = if levels.auto_brightness == Some(false) { DIM_LABEL } else { LABEL };
                stock_art::draw_text(frame, bounds, "auto", color, Align::Center)?;
            }
            Item::NightLight => {
                let color = if levels.night_light { NIGHT_LIGHT_LABEL } else { DIM_LABEL };
                stock_art::draw_symbol(frame, bounds, Symbol::Night, color)?;
            }
            Item::KeyboardSlider => {
                stock_art::draw_symbol(frame, icon_zone, Symbol::KeyboardUp, LABEL)?;
                self.draw_slider(frame, bounds, levels.keyboard_backlight, GAUGE_FILL)?;
                stock_art::draw_text(
                    frame,
                    value_zone,
                    &percent_text(levels.keyboard_backlight),
                    LABEL,
                    Align::Right,
                )?;
            }
            Item::KeyboardToggle => {
                let off = matches!(levels.keyboard_backlight, Some(0));
                let color = if off { BACKLIGHT_OFF_LABEL } else { LABEL };
                stock_art::draw_symbol(frame, bounds, Symbol::Keyboard, color)?;
            }
            Item::CpuGraph => {
                stock_art::draw_symbol(frame, icon_zone, Symbol::Cpu, LABEL)?;
                self.draw_history(frame, self.slider_track(bounds), system, 3)?;
                let text = system.cpu().map_or_else(|| "–".to_owned(), cpu_text);
                stock_art::draw_text(frame, value_zone, &text, LABEL, Align::Right)?;
            }
            Item::Thermal => {
                let text = match (system.temperature_c, system.fan_rpm) {
                    (Some(celsius), Some(rpm)) => format!("{celsius}° · {rpm} tr/min"),
                    (Some(celsius), None) => format!("{celsius}°"),
                    (None, Some(rpm)) => format!("{rpm} tr/min"),
                    (None, None) => "–".to_owned(),
                };
                stock_art::draw_text(frame, bounds, &text, LABEL, Align::Center)?;
            }
            Item::Memory => {
                let text = system.memory_mib.map_or_else(
                    || "RAM –".to_owned(),
                    |(used, total)| format!("RAM {} / {} Go", gigabytes(used), gigabytes(total)),
                );
                stock_art::draw_text(frame, bounds, &text, LABEL, Align::Center)?;
            }
            Item::Vram => {
                let text = system.vram_mib.map_or_else(
                    || "VRAM –".to_owned(),
                    |(used, total)| format!("VRAM {} / {} Go", gigabytes(used), gigabytes(total)),
                );
                stock_art::draw_text(frame, bounds, &text, LABEL, Align::Center)?;
            }
            Item::BatteryInfo => {
                let (text, color) = system.battery.map_or_else(
                    || ("–".to_owned(), LABEL),
                    |battery| {
                        let color = if battery.charging {
                            PROGRESS_FILL
                        } else if battery.on_battery && battery.percent < 20 {
                            LOAD_HIGH
                        } else {
                            LABEL
                        };
                        (
                            format!("{} % · {} W", battery.percent, tenths(battery.deciwatts)),
                            color,
                        )
                    },
                );
                self.draw_icon_and_label(frame, bounds, Symbol::Battery, &text, color)?;
            }
            Item::CallInfo => {
                let app = levels.call.map_or("Appel", CallApp::label);
                let (minutes, seconds) = (levels.call_seconds / 60, levels.call_seconds % 60);
                let text = format!("{app} · {minutes}:{seconds:02}");
                self.draw_icon_and_label(frame, bounds, Symbol::Call, &text, PROGRESS_FILL)?;
            }
            Item::CallMic => {
                let (symbol, text, color) = match levels.mic_muted {
                    Some(true) => (Symbol::MicOff, "Micro coupé", MUTED_LABEL),
                    _ => (Symbol::Mic, "Micro", LABEL),
                };
                self.draw_icon_and_label(frame, bounds, symbol, text, color)?;
            }
            Item::CallCamera => {
                let (symbol, text, color) = if levels.camera_blocked {
                    (Symbol::CameraOff, "Caméra coupée", MUTED_LABEL)
                } else if levels.camera_live {
                    (Symbol::Camera, "Caméra", PROGRESS_FILL)
                } else {
                    (Symbol::Camera, "Caméra", DIM_LABEL)
                };
                self.draw_icon_and_label(frame, bounds, symbol, text, color)?;
            }
            Item::Network => {
                let text = system.network_bytes_per_second.map_or_else(
                    || "↓ – · ↑ –".to_owned(),
                    |(received, sent)| format!("↓ {} · ↑ {}", rate_text(received), rate_text(sent)),
                );
                let tag = if system.net.vpn_active { self.scaled_x(150).min(bounds.width) } else { 0 };
                let text_width = self.scaled_x(400).min(bounds.width);
                let graph_left = self.scaled_x(20);
                let graph = Rectangle {
                    x: bounds.x + graph_left,
                    width: bounds.width.saturating_sub(graph_left + text_width + tag).max(1),
                    ..bounds
                };
                self.draw_net_history(frame, graph, system)?;
                let text_zone = Rectangle {
                    x: bounds.x + bounds.width - tag - text_width,
                    width: text_width,
                    ..bounds
                };
                stock_art::draw_text(frame, text_zone, &text, LABEL, Align::Center)?;
                if tag > 0 {
                    let vpn = Rectangle { x: bounds.x + bounds.width - tag, width: tag, ..bounds };
                    stock_art::draw_text(frame, vpn, "VPN", PROGRESS_FILL, Align::Center)?;
                }
            }
            Item::NetWifi => {
                let net = &system.net;
                let text = match (net.ssid.is_empty(), net.ip.is_empty(), net.signal) {
                    (false, _, Some(signal)) => format!("{} · {signal} %", net.ssid),
                    (false, _, None) => net.ssid.clone(),
                    (true, false, _) => "Filaire".to_owned(),
                    (true, true, _) => "Hors ligne".to_owned(),
                };
                let color = if net.ssid.is_empty() && net.ip.is_empty() { MUTED_LABEL } else { LABEL };
                stock_art::draw_text(frame, bounds, &text, color, Align::Center)?;
            }
            Item::NetIp => {
                let ip = &system.net.ip;
                stock_art::draw_text(frame, bounds, if ip.is_empty() { "–" } else { ip }, LABEL, Align::Center)?;
            }
            Item::NetVpn => {
                let net = &system.net;
                let (text, color) = if net.vpn_name.is_empty() {
                    ("VPN · aucun".to_owned(), DIM_LABEL)
                } else if net.vpn_active {
                    (format!("VPN {} · connecté", net.vpn_name), PROGRESS_FILL)
                } else {
                    (format!("VPN {} · coupé", net.vpn_name), LABEL)
                };
                stock_art::draw_text(frame, bounds, &text, color, Align::Center)?;
            }
            Item::Gpu => {
                let text = gpu_text(system);
                stock_art::draw_text(frame, bounds, &text, LABEL, Align::Center)?;
            }
            Item::Profile(profile) => {
                let color = if levels.power_profile != Some(profile) {
                    DIM_LABEL
                } else {
                    match profile {
                        PowerProfile::Saver => PROGRESS_FILL,
                        PowerProfile::Balanced => LABEL,
                        PowerProfile::Performance => LOAD_HIGH,
                    }
                };
                stock_art::draw_text(frame, bounds, profile.label(), color, Align::Center)?;
            }
            Item::FullCharge => {
                let color = if levels.full_charge == Some(true) { PROGRESS_FILL } else { DIM_LABEL };
                stock_art::draw_text(frame, bounds, "100 %", color, Align::Center)?;
            }
            Item::Theme(theme) => {
                let color = if levels.theme == Some(theme) { LABEL } else { DIM_LABEL };
                stock_art::draw_text(frame, bounds, theme.label(), color, Align::Center)?;
            }
        }
        Ok(())
    }

    /// Icon then text, centred together in `bounds`.
    /// Forecast hours side by side: icon, then « 18h 4° ».
    fn draw_forecast(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        bounds: Rectangle,
        forecast: &[crate::agenda::Forecast],
        animation_ms: Option<u32>,
    ) -> Result<(), StockSliceError> {
        let count = u32::try_from(forecast.len()).unwrap_or(1).max(1);
        let cell = bounds.width / count;
        for (index, hour) in (0_u32..).zip(forecast) {
            let cell_bounds = Rectangle {
                x: bounds.x + index * cell,
                width: cell,
                ..bounds
            };
            let text = format!("{} {}°", hour.label, hour.celsius);
            // each hour starts its loops a little later: the drops do not fall in step
            let animation = animation_ms.map(|ms| ms + index * 230);
            self.draw_weather_and_label(frame, cell_bounds, hour.icon, &text, animation)?;
        }
        Ok(())
    }

    /// Weather icon (animated while `animation` runs) followed by `text`, centred.
    fn draw_weather_and_label(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        bounds: Rectangle,
        icon: crate::agenda::WeatherIcon,
        text: &str,
        animation: Option<u32>,
    ) -> Result<(), StockSliceError> {
        let icon_width = self.scaled_x(44).min(bounds.width);
        let (text_width, _) = stock_art::text_mask(text, bounds.width.saturating_sub(icon_width));
        let left = bounds.x + bounds.width.saturating_sub(icon_width + text_width) / 2;
        draw_weather_icon(
            frame,
            Rectangle {
                x: left,
                width: icon_width,
                ..bounds
            },
            icon,
            animation,
        )?;
        stock_art::draw_text(
            frame,
            Rectangle {
                x: left + icon_width,
                width: text_width.max(1),
                ..bounds
            },
            text,
            LABEL,
            Align::Left,
        )?;
        Ok(())
    }

    /// Main page: calendar icon and « Demain 15:00 · Titre ». An appointment within
    /// the hour (or under way) is drawn in the accent colour.
    fn draw_agenda(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        bounds: Rectangle,
        agenda: &crate::agenda::AgendaInfo,
    ) -> Result<(), StockSliceError> {
        let margin = self.scaled_x(14);
        let icon = self.scaled_x(44).min(bounds.width);
        // the weather lives on the forecast plate: the agenda keeps the whole width
        let right = bounds.x + bounds.width.saturating_sub(margin);
        let left = bounds.x + margin / 2;
        let (text, color) = match agenda.event_text() {
            Some(text) => {
                let soon = agenda
                    .event
                    .as_ref()
                    .is_some_and(|event| event.start <= agenda.minute * 60 + 3600);
                (text, if soon { PROGRESS_FILL } else { LABEL })
            }
            None => ("Aucun rendez-vous".to_owned(), DIM_LABEL),
        };
        stock_art::draw_symbol(
            frame,
            Rectangle {
                x: left,
                width: icon,
                ..bounds
            },
            Symbol::Calendar,
            color,
        )?;
        stock_art::draw_text(
            frame,
            Rectangle {
                x: left + icon,
                width: right.saturating_sub(left + icon).max(1),
                ..bounds
            },
            &text,
            color,
            Align::Left,
        )?;
        Ok(())
    }

    fn draw_icon_and_label(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        bounds: Rectangle,
        symbol: Symbol,
        text: &str,
        color: Rgb,
    ) -> Result<(), StockSliceError> {
        let icon = self.scaled_x(44).min(bounds.width);
        let (text_width, _) = stock_art::text_mask(text, bounds.width.saturating_sub(icon));
        let total = icon + text_width;
        let left = bounds.x + bounds.width.saturating_sub(total) / 2;
        stock_art::draw_symbol(
            frame,
            Rectangle {
                x: left,
                width: icon,
                ..bounds
            },
            symbol,
            color,
        )?;
        stock_art::draw_text(
            frame,
            Rectangle {
                x: left + icon,
                width: text_width.max(1),
                ..bounds
            },
            text,
            color,
            Align::Left,
        )?;
        Ok(())
    }

    /// Slider: track, filled part and a round knob at the level.
    fn draw_slider(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        bounds: Rectangle,
        level: Option<u8>,
        fill: Rgb,
    ) -> Result<(), StockSliceError> {
        let area = self.slider_track(bounds);
        let height = self.scaled_y(SLIDER_TRACK_HEIGHT).max(2);
        let track = Rectangle {
            y: bounds.y + (bounds.height - height) / 2,
            height,
            ..area
        };
        stock_art::draw_gradient_plate(frame, track, height / 2, SLIDER_TRACK, SLIDER_TRACK)?;
        let Some(level) = level else {
            return Ok(());
        };
        let filled = track.width * u32::from(level.min(100)) / 100;
        if filled > 0 {
            stock_art::draw_gradient_plate(
                frame,
                Rectangle {
                    width: filled.max(height),
                    ..track
                },
                height / 2,
                fill,
                fill,
            )?;
        }
        let knob = self.scaled_y(SLIDER_KNOB).max(4);
        let centre = track.x + filled;
        stock_art::draw_gradient_plate(
            frame,
            Rectangle {
                x: centre.saturating_sub(knob / 2).max(bounds.x),
                y: bounds.y + (bounds.height - knob) / 2,
                width: knob,
                height: knob,
            },
            knob / 2,
            LABEL,
            LABEL,
        )?;
        Ok(())
    }

    /// CPU history as bars, newest on the right, coloured by load, on a square-root
    /// scale so that light loads stay readable.
    /// ⏮ and ⏭ carry their weight in the triangle, opposite the thin bar: centred by
    /// their box they look off-centre, so they move a little toward the bar.
    fn optical_shift(self, bounds: Rectangle, right: bool) -> Rectangle {
        let shift = self.scaled_x(OPTICAL_SHIFT);
        Rectangle {
            x: if right { bounds.x + shift } else { bounds.x.saturating_sub(shift) },
            ..bounds
        }
    }

    /// Played part colour: the cover's, else the Plexamp orange.
    fn accent(self, system: &SystemInfo) -> Rgb {
        system.player.accent.unwrap_or(WAVE_PLAYED)
    }

    /// Cover on the left, then two lines (title, then artist dimmed); one line
    /// when the plate is too short for two.
    fn draw_cover_and_lines(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        bounds: Rectangle,
        cover: Option<&AppIcon>,
        first: &str,
        second: &str,
    ) -> Result<(), StockSliceError> {
        let pad = self.scaled_x(4);
        let side = bounds.height;
        let text_x = if let Some(cover) = cover {
            let width = side.max(cover.width);
            stock_art::draw_app_icon(frame, Rectangle { x: bounds.x + pad, width, ..bounds }, cover)?;
            bounds.x + pad + width + self.scaled_x(8)
        } else {
            bounds.x + self.scaled_x(16)
        };
        let text = Rectangle {
            x: text_x,
            width: (bounds.x + bounds.width).saturating_sub(text_x + self.scaled_x(12)).max(1),
            ..bounds
        };
        let line = crate::overlay_font::LINE_HEIGHT;
        if second.is_empty() || bounds.height < 2 * line {
            stock_art::draw_text(frame, text, first, LABEL, Align::Left)?;
            return Ok(());
        }
        let top = bounds.y + (bounds.height - 2 * line) / 2;
        stock_art::draw_text(frame, Rectangle { y: top, height: line, ..text }, first, LABEL, Align::Left)?;
        stock_art::draw_text(
            frame,
            Rectangle { y: top + line, height: line, ..text },
            second,
            DIM_LABEL,
            Align::Left,
        )?;
        Ok(())
    }

    /// Main-bar reading: cover, title and artist a little higher than centred, the
    /// progress as a thin gauge under the text; centred without a gauge when the
    /// player gives no length (a video in a browser).
    fn draw_now_playing(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        bounds: Rectangle,
        system: &SystemInfo,
    ) -> Result<(), StockSliceError> {
        let player = &system.player;
        let pad = self.scaled_x(4);
        let side = bounds.height;
        let mut text_x = bounds.x + self.scaled_x(16);
        if let Some(cover) = player.cover.as_deref() {
            let width = side.max(cover.width);
            let zone = Rectangle { x: bounds.x + pad, width, ..bounds };
            stock_art::draw_app_icon(frame, zone, cover)?;
            text_x = bounds.x + pad + width + self.scaled_x(8);
        }
        let right = bounds.x + bounds.width - self.scaled_x(16);
        let text = Rectangle { x: text_x, width: right.saturating_sub(text_x).max(1), ..bounds };
        let line = crate::overlay_font::LINE_HEIGHT;
        if bounds.height < 2 * line + self.scaled_y(6) {
            stock_art::draw_text(frame, text, &player.title, LABEL, Align::Left)?;
            return Ok(());
        }
        let gauge_shown = player.duration_ms > 0;
        let top = if gauge_shown {
            bounds.y + self.scaled_y(1)
        } else {
            bounds.y + (bounds.height + self.scaled_y(3)).saturating_sub(2 * line) / 2
        };
        stock_art::draw_text(frame, Rectangle { y: top, height: line, ..text }, &player.title, LABEL, Align::Left)?;
        stock_art::draw_text(
            frame,
            Rectangle { y: top + line - self.scaled_y(3), height: line, ..text },
            &player.artist,
            DIM_LABEL,
            Align::Left,
        )?;
        if !gauge_shown {
            return Ok(());
        }
        let gauge = Rectangle {
            x: text.x - self.scaled_x(GAUGE_MARGIN),
            width: text.width + 2 * self.scaled_x(GAUGE_MARGIN),
            ..bounds
        };
        self.draw_gauge(frame, gauge, player.progress(system.player_position_ms), self.accent(system))?;
        Ok(())
    }

    fn draw_track(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        bounds: Rectangle,
        system: &SystemInfo,
    ) -> Result<(), StockSliceError> {
        let player = &system.player;
        if !player.present {
            stock_art::draw_text(frame, bounds, "Plexamp à l’arrêt", DIM_LABEL, Align::Center)?;
            return Ok(());
        }
        self.draw_cover_and_lines(frame, bounds, player.cover.as_deref(), &player.title, &player.artist)
    }

    /// Loudness bars, the played part in the cover colour, with the elapsed and
    /// remaining times; a thin gauge when the server gave no waveform.
    fn draw_wave(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        bounds: Rectangle,
        system: &SystemInfo,
    ) -> Result<(), StockSliceError> {
        let player = &system.player;
        if !player.present {
            return Ok(());
        }
        let position = system.player_position_ms;
        let progress = u32::from(player.progress(position));
        let accent = self.accent(system);
        let side = self.scaled_x(WAVE_TIME_ZONE);
        let left = Rectangle { width: side.saturating_sub(self.scaled_x(10)), ..bounds };
        let right = Rectangle {
            x: bounds.x + bounds.width.saturating_sub(side) + self.scaled_x(10),
            width: side.saturating_sub(self.scaled_x(10)),
            ..bounds
        };
        stock_art::draw_text(frame, left, &clock(position), LABEL, Align::Right)?;
        let remaining = player.duration_ms.saturating_sub(position);
        stock_art::draw_text(frame, right, &format!("-{}", clock(remaining)), DIM_LABEL, Align::Left)?;
        let track = self.wave_track(bounds);
        let track = Rectangle {
            x: track.x + self.scaled_x(8),
            width: track.width.saturating_sub(self.scaled_x(16)).max(1),
            ..track
        };
        if player.wave.is_empty() {
            let height = self.scaled_y(4).max(1);
            let y = bounds.y + (bounds.height - height) / 2;
            frame.fill_rectangle(Rectangle { y, height, ..track }, SLIDER_TRACK)?;
            let played = track.width * progress / 1_000;
            if played > 0 {
                frame.fill_rectangle(Rectangle { y, height, width: played, ..track }, accent)?;
            }
            return Ok(());
        }
        let count = u32::try_from(player.wave.len()).unwrap_or(1).max(1);
        let span = self.scaled_y(44).min(bounds.height).max(2);
        let middle = bounds.y + bounds.height / 2;
        let played_bars = count * progress / 1_000;
        for (index, level) in player.wave.iter().enumerate() {
            let index = u32::try_from(index).unwrap_or(0);
            let start = track.x + ceiling_partition(index, track.width, count);
            let end = track.x + ceiling_partition(index + 1, track.width, count);
            let width = (end - start).saturating_sub(self.scaled_x(3).max(1)).max(1);
            let height = (span * u32::from(*level) / 255).max(2);
            let color = if index < played_bars { accent } else { SLIDER_TRACK };
            frame.fill_rectangle(
                Rectangle {
                    x: start,
                    y: middle - height / 2,
                    width,
                    height,
                },
                color,
            )?;
        }
        Ok(())
    }

    fn draw_history(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        area: Rectangle,
        system: &SystemInfo,
        gap: u32,
    ) -> Result<(), StockSliceError> {
        let top = self.scaled_y(12);
        let height = self.scaled_y(36).max(1);
        let slot = (area.width / u32::try_from(HISTORY).unwrap_or(1)).max(1);
        let bar = slot.saturating_sub(gap).max(1);
        let right = area.x + area.width;
        for (age, load) in system.cpu_history.iter().rev().enumerate() {
            let offset = slot * (u32::try_from(age).unwrap_or(u32::MAX) + 1);
            if offset > area.width {
                break;
            }
            // square-root scale: 1 % → 10 % of the height, 5 % → 22 %, 25 % → 50 %
            let level = u32::from((*load).min(1_000)) * 1_000;
            let bar_height = (height * level.isqrt() / 1_000).max(2);
            let color = match *load {
                0..=599 => PROGRESS_FILL,
                600..=849 => LOUD_GAUGE_FILL,
                _ => LOAD_HIGH,
            };
            frame.fill_rectangle(
                Rectangle {
                    x: right - offset,
                    y: area.y + top + height - bar_height,
                    width: bar,
                    height: bar_height,
                },
                color,
            )?;
        }
        Ok(())
    }

    fn banner_shown(self) -> bool {
        self.banner && self.page == Page::Main && !self.apps_open()
    }

    /// The notification banner: a plate over the media keys, the meter and the
    /// volume, its line at the left and a cross at the right.
    fn draw_banner(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        pressed: Option<StockAction>,
        system: &SystemInfo,
    ) -> Result<(), StockSliceError> {
        let plate = Rectangle {
            x: self.scaled_x(BANNER_X),
            y: 0,
            width: self.scaled_x(BANNER_WIDTH),
            height: self.height,
        };
        let (top, bottom) = match (pressed == Some(StockAction::NotificationOpen), system.banner_flash) {
            (true, _) => (PRESSED_TOP, PRESSED_BOTTOM),
            (false, 1) => (rgb(255, 149, 0), rgb(232, 104, 0)),
            (false, 2) => (rgb(215, 58, 20), rgb(160, 30, 10)),
            (false, _) => (rgb(214, 96, 12), rgb(150, 62, 6)),
        };
        stock_art::draw_gradient_plate(frame, plate, self.scaled_y(CAPSULE_RADIUS).max(1), top, bottom)?;
        let cross_width = self.scaled_x(BANNER_CROSS);
        let text = Rectangle {
            x: plate.x + self.scaled_x(24),
            width: plate.width.saturating_sub(cross_width + self.scaled_x(48)),
            ..plate
        };
        stock_art::draw_text(frame, text, system.banner.as_deref().unwrap_or(""), LABEL, Align::Left)?;
        let cross = Rectangle { x: plate.x + plate.width - cross_width, width: cross_width, ..plate };
        self.draw_separator(frame, cross)?;
        stock_art::draw_symbol(frame, cross, Symbol::Close, LABEL)?;
        Ok(())
    }

    /// The timer alarm: the whole bar flashes red and white (fast, full width, unlike the
    /// orange notification banner) with the message centred.
    fn draw_alarm(self, frame: &mut Xrgb8888Frame<'_>, system: &SystemInfo) -> Result<(), StockSliceError> {
        let plate = Rectangle { x: 0, y: 0, width: self.width, height: self.height };
        let red_phase = system.timer_alarm != 2;
        let (top, bottom, ink) = if red_phase {
            (rgb(255, 69, 58), rgb(200, 24, 20), rgb(255, 255, 255))
        } else {
            (rgb(255, 255, 255), rgb(226, 226, 230), rgb(200, 24, 20))
        };
        stock_art::draw_gradient_plate(frame, plate, 0, top, bottom)?;
        stock_art::draw_text(frame, plate, "MINUTEUR TERMINÉ  —  touchez pour arrêter", ink, Align::Center)?;
        Ok(())
    }

    /// Network throughput wave: received bars (green) with the sent ones
    /// (orange) beside them, square-root scaled against the busiest second of
    /// the window (at least 100 ko/s, so idle noise stays low).
    fn draw_net_history(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        area: Rectangle,
        system: &SystemInfo,
    ) -> Result<(), StockSliceError> {
        let top = self.scaled_y(12);
        let height = self.scaled_y(36).max(1);
        let slot = (area.width / u32::try_from(HISTORY).unwrap_or(1)).max(2);
        let half = (slot / 2).max(1);
        let right = area.x + area.width;
        let peak = system
            .net_history
            .iter()
            .flat_map(|(received, sent)| [*received, *sent])
            .max()
            .unwrap_or(0)
            .max(100_000);
        let scaled = |value: u64| -> u32 {
            let ratio = u32::try_from(value * 1_000_000 / peak).unwrap_or(1_000_000).min(1_000_000);
            (height * ratio.isqrt() / 1_000).max(1)
        };
        for (age, (received, sent)) in system.net_history.iter().rev().enumerate() {
            let offset = slot * (u32::try_from(age).unwrap_or(u32::MAX) + 1);
            if offset > area.width {
                break;
            }
            for (value, color, x) in [
                (*received, PROGRESS_FILL, right - offset),
                (*sent, LOUD_GAUGE_FILL, right - offset + half),
            ] {
                let bar_height = scaled(value);
                frame.fill_rectangle(
                    Rectangle {
                        x,
                        y: area.y + top + height - bar_height,
                        width: half.saturating_sub(u32::from(slot > 3)).max(1),
                        height: bar_height,
                    },
                    color,
                )?;
            }
        }
        Ok(())
    }

    /// Launcher page: one capsule, a separated slot per configured application.
    fn render_apps(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        pressed: Option<StockAction>,
        apps: &[AppIcon],
    ) -> Result<(), StockSliceError> {
        let first = self.app_slot(0);
        let last = self.app_slot(self.app_count.saturating_sub(1));
        stock_art::draw_gradient_plate(
            frame,
            Rectangle {
                width: last.x + last.width - first.x,
                ..first
            },
            self.scaled_y(CAPSULE_RADIUS).max(1),
            PLATE_TOP,
            PLATE_BOTTOM,
        )?;
        for index in 0..self.app_count {
            let slot = self.app_slot(index);
            if index > 0 {
                self.draw_separator(frame, slot)?;
            }
            if pressed == Some(StockAction::LaunchApp(index)) {
                let inset = self.scaled_y(PRESSED_INSET);
                stock_art::draw_gradient_plate(
                    frame,
                    Rectangle {
                        x: slot.x + inset,
                        y: slot.y + inset,
                        width: slot.width.saturating_sub(2 * inset).max(1),
                        height: slot.height.saturating_sub(2 * inset).max(1),
                    },
                    self.scaled_y(CAPSULE_RADIUS - PRESSED_INSET).max(1),
                    PRESSED_TOP,
                    PRESSED_BOTTOM,
                )?;
            }
            if let Some(icon) = apps.get(usize::from(index)) {
                stock_art::draw_app_icon(frame, slot, icon)?;
            }
        }
        Ok(())
    }

    /// Level bar along the flat bottom edge of a capsule.
    fn draw_gauge(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        capsule: Rectangle,
        permille: u16,
        fill: Rgb,
    ) -> Result<Rectangle, StockSliceError> {
        let margin = self.scaled_x(GAUGE_MARGIN);
        let track = Rectangle {
            x: capsule.x + margin,
            y: capsule.y + self.scaled_y(GAUGE_Y),
            width: capsule.width.saturating_sub(2 * margin).max(1),
            height: self.scaled_y(GAUGE_HEIGHT).max(1),
        };
        let radius = track.height / 2;
        stock_art::draw_gradient_plate(frame, track, radius, GAUGE_TRACK, GAUGE_TRACK)?;
        let filled = track.width * u32::from(permille.min(1_000)) / 1_000;
        if filled > 0 {
            stock_art::draw_gradient_plate(
                frame,
                Rectangle {
                    width: filled.max(track.height),
                    ..track
                },
                radius,
                fill,
                fill,
            )?;
        }
        Ok(track)
    }

    /// Small dot after a gauge: automatic brightness is off (manual level).
    fn draw_manual_dot(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        track: Rectangle,
    ) -> Result<(), StockSliceError> {
        let size = self.scaled_y(6).max(2);
        let dot = Rectangle {
            x: track.x + track.width + self.scaled_x(8),
            y: (track.y + track.height / 2).saturating_sub(size / 2),
            width: size,
            height: size,
        };
        stock_art::draw_gradient_plate(frame, dot, size / 2, GAUGE_FILL, GAUGE_FILL)?;
        Ok(())
    }

    /// Thin divider centred in the gap left of `bounds`, inside its capsule.
    fn draw_separator(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        bounds: Rectangle,
    ) -> Result<(), StockSliceError> {
        let gap_offset = self.scaled_x(4) + SEPARATOR_WIDTH / 2;
        let inset = self.scaled_y(SEPARATOR_INSET_Y);
        frame.fill_rectangle(
            Rectangle {
                x: bounds.x.saturating_sub(gap_offset),
                y: bounds.y + inset,
                width: SEPARATOR_WIDTH,
                height: bounds.height.saturating_sub(2 * inset).max(1),
            },
            SEPARATOR,
        )?;
        Ok(())
    }

    fn render_function_row(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        pressed: Option<StockAction>,
    ) -> Result<(), StockSliceError> {
        for slot in 0..self.function_slot_count() {
            let bounds = self.function_slot(slot);
            if bounds.width == 0 {
                continue;
            }
            let action = self.function_action(slot).ok_or(StockSliceError::InvalidGeometry)?;
            self.draw_plate(frame, bounds, CAPSULE_RADIUS, action, pressed)?;
            if action == StockAction::ToggleApps {
                let symbol = if self.apps_open() { Symbol::Close } else { Symbol::Apps };
                stock_art::draw_symbol(frame, bounds, symbol, LABEL)?;
            } else {
                stock_art::draw_label(frame, bounds, function_label(action)?, LABEL)?;
            }
        }
        Ok(())
    }

    fn draw_plate(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        bounds: Rectangle,
        radius: u32,
        action: StockAction,
        pressed: Option<StockAction>,
    ) -> Result<(), StockSliceError> {
        let (top, bottom) = if pressed == Some(action) {
            (PRESSED_TOP, PRESSED_BOTTOM)
        } else {
            (PLATE_TOP, PLATE_BOTTOM)
        };
        stock_art::draw_gradient_plate(frame, bounds, self.scaled_y(radius).max(1), top, bottom)?;
        Ok(())
    }

    fn function_hit_test(self, x: u32, y: u32) -> Option<StockAction> {
        if x >= self.active_right() || y >= self.height {
            return None;
        }
        let slot = u32::try_from(
            u64::from(x) * u64::from(self.function_slot_count()) / u64::from(self.active_right()),
        )
        .ok()?;
        let bounds = self.function_slot(slot);
        contains(bounds, x, y)
            .then(|| self.function_action(slot))
            .flatten()
    }

    /// Escape plus F1-F12 only: the launcher key stays on the normal row.
    #[allow(clippy::unused_self)]
    const fn function_slot_count(self) -> u32 {
        FUNCTION_SLOT_COUNT
    }

    #[allow(clippy::unused_self)]
    const fn function_action(self, slot: u32) -> Option<StockAction> {
        function_action(slot)
    }

    /// Normal-row escape keeps the 13-slot width whether or not the launcher exists.
    fn escape_bounds(self) -> Rectangle {
        self.function_slot_of(0, FUNCTION_SLOT_COUNT)
    }

    fn apps_close_bounds(self) -> Rectangle {
        Rectangle {
            x: self.scaled_x(APPS_CLOSE_X),
            y: self.scaled_y(PLATE_Y),
            width: self.scaled_x(APPS_CLOSE_WIDTH).max(1),
            height: self.scaled_y(PLATE_HEIGHT).max(1),
        }
    }

    /// Equal slots across the launcher span; gaps are the separators' room.
    fn app_slot(self, index: u8) -> Rectangle {
        let left = self.scaled_x(APPS_AREA_X);
        let span = self.active_right().saturating_sub(left);
        let count = u32::from(self.app_count.max(1));
        let start = left + ceiling_partition(u32::from(index), span, count);
        let end = left + ceiling_partition(u32::from(index) + 1, span, count);
        let gap = self.scaled_x(4);
        Rectangle {
            x: start + if index == 0 { 0 } else { gap },
            y: self.scaled_y(PLATE_Y),
            width: (end - start).saturating_sub(if index == 0 { 0 } else { gap }).max(1),
            height: self.scaled_y(PLATE_HEIGHT).max(1),
        }
    }

    fn function_slot(self, slot: u32) -> Rectangle {
        self.function_slot_of(slot, self.function_slot_count())
    }

    fn function_slot_of(self, slot: u32, count: u32) -> Rectangle {
        let active_right = self.active_right();
        let left = ceiling_partition(slot, active_right, count);
        let right = ceiling_partition(slot + 1, active_right, count);
        let inset = self.scaled_x(5).min((right - left) / 2);
        let left_inset = if slot == 0 { 0 } else { inset };
        Rectangle {
            x: left + left_inset,
            y: self.scaled_y(PLATE_Y),
            width: (right - left).saturating_sub(left_inset + inset),
            height: self.scaled_y(PLATE_HEIGHT).max(1),
        }
    }

    /// Main page: fixed keys, then the system meter and the volume, which grows
    /// to the left over the meter as it unfolds (compact key below half-way).
    fn main_slots(self) -> Vec<Slot> {
        let mut slots = MAIN_PAGE.to_vec();
        // no player open: the forecast replaces the (useless) media keys
        if self.forecast && !self.capabilities.contains(StockCapabilities::MEDIA) {
            slots.retain(|slot| !matches!(slot.item, Item::MediaPrevious | Item::MediaPlayPause | Item::MediaNext));
            slots.push(slot(Item::Forecast, FORECAST_X, FORECAST_WIDTH, 3));
        }
        let audio = self.item_available(Item::AudioKey);
        let open = if audio { u32::from(self.audio_open) } else { 0 };
        let compact_left = if audio { AUDIO_RIGHT - AUDIO_COMPACT_WIDTH } else { AUDIO_RIGHT + GROUP_GAP };
        let audio_left = compact_left - (compact_left - METER_X) * open / u32::from(AUDIO_OPEN);
        let meter_width = audio_left.saturating_sub(GROUP_GAP + METER_X);
        if meter_width >= METER_MIN_WIDTH {
            slots.push(slot(Item::SystemMeter, METER_X, meter_width, 4));
        }
        if !audio {
            return slots;
        }
        if open * 2 < u32::from(AUDIO_OPEN) {
            slots.push(slot(Item::AudioKey, audio_left, AUDIO_RIGHT - audio_left, 5));
        } else {
            let slider_x = audio_left + AUDIO_MUTE_WIDTH + AUDIO_GAP;
            let more_x = AUDIO_RIGHT - AUDIO_MORE_WIDTH;
            slots.push(slot(Item::Mute, audio_left, AUDIO_MUTE_WIDTH, 5));
            slots.push(slot(Item::VolumeSlider, slider_x, more_x.saturating_sub(AUDIO_GAP + slider_x).max(1), 5));
            slots.push(slot(Item::AudioMore, more_x, AUDIO_MORE_WIDTH, 5));
        }
        slots
    }

    /// System page: readings, then the battery, whose power profiles grow to the
    /// left over the readings as they unfold (compact battery below half-way).
    fn system_slots(self) -> Vec<Slot> {
        let open = u32::from(self.audio_open);
        let left = BATTERY_X - (BATTERY_X - POWER_LEFT) * open / u32::from(AUDIO_OPEN);
        let mut slots: Vec<Slot> = SYSTEM_PAGE
            .iter()
            .copied()
            .filter(|slot| slot.x + slot.width + GROUP_GAP <= left)
            .collect();
        if open * 2 < u32::from(AUDIO_OPEN) {
            slots.push(slot(Item::BatteryInfo, left, AUDIO_RIGHT - left, 7));
            return slots;
        }
        let mut right = BATTERY_X;
        if self.capabilities.contains(StockCapabilities::FULL_CHARGE) {
            right -= AUDIO_GAP + FULL_CHARGE_WIDTH;
            slots.push(slot(Item::FullCharge, right, FULL_CHARGE_WIDTH, 8));
        }
        let span = right.saturating_sub(AUDIO_GAP + left);
        for (index, profile) in [PowerProfile::Saver, PowerProfile::Balanced, PowerProfile::Performance]
            .into_iter()
            .enumerate()
        {
            #[allow(clippy::cast_possible_truncation)]
            let index = index as u32;
            let start = left + ceiling_partition(index, span, 3);
            let end = left + ceiling_partition(index + 1, span, 3);
            let gap = if index == 0 { 0 } else { AUDIO_GAP };
            slots.push(slot(Item::Profile(profile), start + gap, (end - start).saturating_sub(gap).max(1), 7));
        }
        slots.push(slot(Item::BatteryInfo, BATTERY_X, BATTERY_WIDTH, 8));
        // keep the drawing order left to right
        slots.sort_by_key(|slot| slot.x);
        slots
    }

    fn page_items(self) -> Vec<LaidOutItem> {
        let main;
        let slots: &[Slot] = match self.page {
            Page::Main | Page::Apps => {
                main = self.main_slots();
                &main
            }
            Page::Volume if self.capabilities.contains(StockCapabilities::NO_EFFECTS) => {
                &VOLUME_PAGE_PLAIN
            }
            Page::Volume => &VOLUME_PAGE,
            Page::Lights => match (
                self.capabilities.contains(StockCapabilities::NO_AUTO_BRIGHTNESS),
                self.capabilities.contains(StockCapabilities::THEME),
            ) {
                (true, true) => &LIGHTS_PAGE_PLAIN_THEME,
                (true, false) => &LIGHTS_PAGE_PLAIN,
                (false, true) => &LIGHTS_PAGE_THEME,
                (false, false) => &LIGHTS_PAGE,
            },
            Page::System => {
                main = self.system_slots();
                &main
            }
            Page::Call => &CALL_PAGE,
            Page::Clipboard => &CLIPBOARD_PAGE,
            Page::Player => &PLAYER_PAGE,
            Page::PlayerMenu => &PLAYER_MENU_PAGE,
            Page::PlayerQueue => &PLAYER_QUEUE_PAGE,
            Page::Tools => &TOOLS_PAGE,
            Page::Shortcuts => &SHORTCUTS_PAGE,
            Page::Resources => &RESOURCES_PAGE,
            Page::Network => &NETWORK_PAGE,
            Page::Weather => &WEATHER_PAGE,
        };
        slots
            .iter()
            .filter(|slot| self.item_visible(slot.item))
            .map(|slot| LaidOutItem {
                item: slot.item,
                bounds: Rectangle {
                    x: self.scaled_x(slot.x),
                    y: self.scaled_y(PLATE_Y),
                    width: self.scaled_x(slot.width).max(1),
                    height: self.scaled_y(PLATE_HEIGHT).max(1),
                },
                group: slot.group,
            })
            .collect()
    }

    const fn item_available(self, item: Item) -> bool {
        match item {
            Item::Lights => self.capabilities.contains(StockCapabilities::DISPLAY_BRIGHTNESS)
                || self.capabilities.contains(StockCapabilities::KEYBOARD_BACKLIGHT),
            Item::DisplaySlider | Item::AutoBrightness | Item::NightLight => {
                self.capabilities.contains(StockCapabilities::DISPLAY_BRIGHTNESS)
            }
            Item::KeyboardSlider | Item::KeyboardToggle => self
                .capabilities
                .contains(StockCapabilities::KEYBOARD_BACKLIGHT),
            Item::MediaPrevious | Item::MediaPlayPause | Item::MediaNext => {
                self.capabilities.contains(StockCapabilities::MEDIA)
            }
            Item::Mute
            | Item::VolumePill
            | Item::AudioKey
            | Item::AudioMore
            | Item::VolumeSlider
            | Item::Output
            | Item::Mic
            | Item::Effects
            | Item::CallMic => self.capabilities.contains(StockCapabilities::AUDIO),
            Item::Apps | Item::ClipboardKey | Item::TimerChip | Item::Screenshot | Item::Record => true,
            Item::AppsLauncher => self.app_count > 0,
            Item::Close
            | Item::SystemMeter
            | Item::Forecast
            | Item::CpuGraph
            | Item::Thermal
            | Item::Memory
            | Item::Vram
            | Item::BatteryInfo
            | Item::Gpu
            | Item::Network
            | Item::NetWifi
            | Item::NetIp
            | Item::NetVpn
            | Item::Profile(_)
            | Item::FullCharge
            | Item::Theme(_)
            | Item::CallInfo
            | Item::CallCamera
            | Item::PlayerTrack
            | Item::PlayerWave
            | Item::PlayerLove
            | Item::PlayerPrevious
            | Item::PlayerPlayPause
            | Item::PlayerNext
            | Item::PlayerMore
            | Item::PlayerShuffle
            | Item::PlayerRepeat
            | Item::PlayerQueueKey
            | Item::PlayerRadio
            | Item::QueueEntry(_)
            | Item::WeatherNow
            | Item::WeatherWind
            | Item::WeatherRain
            | Item::WeatherFeels
            | Item::WeatherDay
            | Item::Shortcut(_) => true,
        }
    }

    /// Media keys keep their place (inactive) without a player; the launcher
    /// key needs entries; everything else shows when it can act.
    const fn item_visible(self, item: Item) -> bool {
        matches!(
            item,
            Item::MediaPrevious | Item::MediaPlayPause | Item::MediaNext
        ) || self.item_available(item)
    }

    fn active_right(self) -> u32 {
        scale(ACTIVE_RIGHT, self.width, NATIVE_WIDTH).max(1)
    }

    fn scaled_x(self, value: u32) -> u32 {
        scale(value, self.width, NATIVE_WIDTH)
    }

    fn scaled_y(self, value: u32) -> u32 {
        scale(value, self.height, NATIVE_HEIGHT)
    }
}

/// French compass point of a wind direction in degrees (315° gives « NO »).
fn compass(degrees: u16) -> &'static str {
    const POINTS: [&str; 8] = ["N", "NE", "E", "SE", "S", "SO", "O", "NO"];
    POINTS[usize::from((degrees % 360 + 22) / 45) % 8]
}

fn scale(value: u32, extent: u32, native_extent: u32) -> u32 {
    u32::try_from(
        (u64::from(value) * u64::from(extent) + u64::from(native_extent) / 2)
            / u64::from(native_extent),
    )
    .unwrap_or(extent)
}

/// « m:ss » (or « h:mm:ss ») of a duration in milliseconds.
fn clock(ms: u64) -> String {
    let seconds = ms / 1_000;
    let (hours, minutes, seconds) = (seconds / 3_600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

fn ceiling_partition(index: u32, extent: u32, count: u32) -> u32 {
    let numerator = u64::from(index) * u64::from(extent);
    u32::try_from(numerator.div_ceil(u64::from(count))).unwrap_or(extent)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn display_coordinate(value: f64) -> u32 {
    value as u32
}

fn contains(bounds: Rectangle, x: u32, y: u32) -> bool {
    x >= bounds.x
        && y >= bounds.y
        && x < bounds.x.saturating_add(bounds.width)
        && y < bounds.y.saturating_add(bounds.height)
}

const fn is_slider(item: Item) -> bool {
    matches!(
        item,
        Item::VolumeSlider | Item::DisplaySlider | Item::KeyboardSlider
    )
}

/// Symbol and name of the default sink.
const fn output_symbol(output: Option<AudioOutput>) -> (Symbol, &'static str) {
    match output {
        Some(AudioOutput::Headphones) => (Symbol::Headphones, "Casque"),
        Some(AudioOutput::Bluetooth) => (Symbol::Bluetooth, "Bluetooth"),
        Some(AudioOutput::Usb) => (Symbol::Headphones, "USB"),
        Some(AudioOutput::Speakers) | None => (Symbol::Speakers, "Haut-parleurs"),
    }
}

/// Headset battery: orange at 20 % and below, red at 10 % and below.
const fn battery_color(percent: u8) -> Rgb {
    if percent <= 10 {
        LOAD_HIGH
    } else if percent <= 20 {
        LOUD_GAUGE_FILL
    } else {
        LABEL
    }
}

/// CPU load from tenths of a percent: one decimal below 10 % (« 0,5 % »), whole above.
fn cpu_text(tenths: u16) -> String {
    if tenths < 100 {
        format!("{},{} %", tenths / 10, tenths % 10)
    } else {
        format!("{} %", (tenths + 5) / 10)
    }
}

fn percent_text(value: Option<u8>) -> String {
    value.map_or_else(|| "–".to_owned(), |value| format!("{value} %"))
}

/// Tenths as a French decimal: 193 → "19,3".
fn tenths(value: u32) -> String {
    format!("{},{}", value / 10, value % 10)
}

/// Radeon tile: load, temperature and power on the system page; level and
/// power on the energy page (where the level follows the chosen profile).
fn gpu_text(system: &SystemInfo) -> String {
    let parts: Vec<String> = [
        system.gpu_busy_percent.map(|percent| format!("GPU {percent} %")),
        system.gpu_temperature_c.map(|celsius| format!("{celsius}°")),
        system.gpu_deciwatts.map(|deciwatts| format!("{} W", tenths(deciwatts))),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() { "GPU –".to_owned() } else { parts.join(" · ") }
}

/// Bytes per second, French decimal units: « 850 o/s », « 34 ko/s », « 1,2 Mo/s », « 12 Mo/s ».
fn rate_text(bytes_per_second: u64) -> String {
    match bytes_per_second {
        0..1_000 => format!("{bytes_per_second} o/s"),
        1_000..1_000_000 => format!("{} ko/s", (bytes_per_second + 500) / 1_000),
        1_000_000..10_000_000 => {
            let tenths = (bytes_per_second + 50_000) / 100_000;
            format!("{},{} Mo/s", tenths / 10, tenths % 10)
        }
        _ => format!("{} Mo/s", (bytes_per_second + 500_000) / 1_000_000),
    }
}

/// MiB as gigabytes with one decimal, French style.
fn gigabytes(mib: u32) -> String {
    tenths((mib * 10 + 512) / 1_024)
}

const fn function_action(slot: u32) -> Option<StockAction> {
    Some(match slot {
        0 => StockAction::Escape,
        1 => StockAction::Function(FunctionKey::F1),
        2 => StockAction::Function(FunctionKey::F2),
        3 => StockAction::Function(FunctionKey::F3),
        4 => StockAction::Function(FunctionKey::F4),
        5 => StockAction::Function(FunctionKey::F5),
        6 => StockAction::Function(FunctionKey::F6),
        7 => StockAction::Function(FunctionKey::F7),
        8 => StockAction::Function(FunctionKey::F8),
        9 => StockAction::Function(FunctionKey::F9),
        10 => StockAction::Function(FunctionKey::F10),
        11 => StockAction::Function(FunctionKey::F11),
        12 => StockAction::Function(FunctionKey::F12),
        _ => return None,
    })
}

fn function_label(action: StockAction) -> Result<AlphaMask, StockSliceError> {
    Ok(match action {
        StockAction::Escape => stock_labels::ESC,
        StockAction::Function(FunctionKey::F1) => stock_labels::F1,
        StockAction::Function(FunctionKey::F2) => stock_labels::F2,
        StockAction::Function(FunctionKey::F3) => stock_labels::F3,
        StockAction::Function(FunctionKey::F4) => stock_labels::F4,
        StockAction::Function(FunctionKey::F5) => stock_labels::F5,
        StockAction::Function(FunctionKey::F6) => stock_labels::F6,
        StockAction::Function(FunctionKey::F7) => stock_labels::F7,
        StockAction::Function(FunctionKey::F8) => stock_labels::F8,
        StockAction::Function(FunctionKey::F9) => stock_labels::F9,
        StockAction::Function(FunctionKey::F10) => stock_labels::F10,
        StockAction::Function(FunctionKey::F11) => stock_labels::F11,
        StockAction::Function(FunctionKey::F12) => stock_labels::F12,
        _ => return Err(StockSliceError::InvalidGeometry),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> StockCapabilities {
        StockCapabilities::DISPLAY_BRIGHTNESS
            | StockCapabilities::KEYBOARD_BACKLIGHT
            | StockCapabilities::AUDIO
            | StockCapabilities::MEDIA
    }

    fn tap(x: f64, y: f64) -> Gesture {
        Gesture::Tap(DisplayContact::new(1, x, y).unwrap())
    }

    #[test]
    fn fn_row_is_escape_plus_twelve_uniform_slots_across_the_display() {
        let bar = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all()).unwrap();
        let expected = [
            StockAction::Escape,
            StockAction::Function(FunctionKey::F1),
            StockAction::Function(FunctionKey::F2),
            StockAction::Function(FunctionKey::F3),
            StockAction::Function(FunctionKey::F4),
            StockAction::Function(FunctionKey::F5),
            StockAction::Function(FunctionKey::F6),
            StockAction::Function(FunctionKey::F7),
            StockAction::Function(FunctionKey::F8),
            StockAction::Function(FunctionKey::F9),
            StockAction::Function(FunctionKey::F10),
            StockAction::Function(FunctionKey::F11),
            StockAction::Function(FunctionKey::F12),
        ];
        for (slot, action) in expected.into_iter().enumerate() {
            let bounds = bar.function_slot(u32::try_from(slot).unwrap());
            assert_eq!(
                bar.action_for_gesture(tap(f64::from(bounds.x + bounds.width / 2), 30.0), true,),
                Some(action),
            );
        }
        assert_eq!(
            bar.action_for_gesture(tap(2_080.0, 30.0), true),
            Some(StockAction::Function(FunctionKey::F12))
        );
    }

    #[test]
    fn fn_row_keeps_only_escape_and_function_keys_with_a_launcher() {
        let bar = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all())
            .unwrap()
            .with_apps(3, false);
        let key = bar.function_slot(1);
        assert_eq!(
            bar.action_for_gesture(tap(f64::from(key.x + key.width / 2), 30.0), true),
            Some(StockAction::Function(FunctionKey::F1))
        );
        let last = bar.function_slot(12);
        assert_eq!(
            bar.action_for_gesture(tap(f64::from(last.x + last.width / 2), 30.0), true),
            Some(StockAction::Function(FunctionKey::F12))
        );
        assert_eq!(bar.escape_bounds(), StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all()).unwrap().escape_bounds());
        let open = bar.with_apps(3, true);
        let close = open.apps_close_bounds();
        assert_eq!(
            open.action_for_gesture(tap(f64::from(close.x + 5), 30.0), false),
            Some(StockAction::ToggleApps)
        );
        let first = open.app_slot(0);
        assert_eq!(
            open.action_for_gesture(tap(f64::from(first.x + 5), 30.0), false),
            Some(StockAction::LaunchApp(0))
        );
    }

    fn at(x: u32) -> DisplayContact {
        DisplayContact::new(1, f64::from(x), 30.0).unwrap()
    }

    #[test]
    fn every_page_fits_the_display_without_overlap() {
        let bar = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all())
            .unwrap()
            .with_apps(3, false);
        for page in [
            Page::Main,
            Page::Volume,
            Page::Lights,
            Page::System,
            Page::Call,
            Page::Tools,
            Page::Shortcuts,
            Page::Resources,
            Page::Network,
            Page::Weather,
        ] {
            let items = bar.with_page(page).page_items();
            assert!(!items.is_empty());
            let mut right = bar.escape_right();
            for item in &items {
                assert!(item.bounds.x >= right, "{page:?} {:?} overlaps", item.item);
                right = item.bounds.x + item.bounds.width;
            }
            assert_eq!(right, NATIVE_WIDTH, "{page:?} must reach the right edge");
        }
    }

    #[test]
    fn tools_page_keys_open_pages_and_act() {
        let bar = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all())
            .unwrap()
            .with_apps(3, false)
            .with_page(Page::Tools);
        let expected = [
            (Item::Close, Some(StockAction::ClosePage)),
            (Item::ClipboardKey, Some(StockAction::OpenPage(Page::Clipboard))),
            (Item::AppsLauncher, Some(StockAction::ToggleApps)),
            (Item::Screenshot, Some(StockAction::Screenshot)),
            (Item::Record, Some(StockAction::ToggleRecording)),
        ];
        let items = bar.page_items();
        assert_eq!(items.len(), expected.len());
        for (item, (kind, action)) in items.iter().zip(expected) {
            assert_eq!(item.item, kind);
            assert_eq!(bar.action_at(at(item.bounds.x + item.bounds.width / 2), false), action);
        }
    }

    #[test]
    fn main_page_keys_open_pages_and_act() {
        let bar = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all())
            .unwrap()
            .with_apps(3, false);
        let expected = [
            (Item::Apps, Some(StockAction::OpenPage(Page::Tools))),
            (Item::Lights, Some(StockAction::OpenPage(Page::Lights))),
            (Item::TimerChip, Some(StockAction::TimerToggle)),
            (Item::MediaPrevious, Some(StockAction::MediaPrevious)),
            (Item::MediaPlayPause, Some(StockAction::MediaPlayPause)),
            (Item::MediaNext, Some(StockAction::MediaNext)),
            (Item::SystemMeter, Some(StockAction::OpenPage(Page::System))),
            (Item::AudioKey, Some(StockAction::ExpandAudio)),
        ];
        let items = bar.page_items();
        assert_eq!(items.len(), expected.len());
        for (item, (kind, action)) in items.iter().zip(expected) {
            assert_eq!(item.item, kind);
            assert_eq!(bar.action_at(at(item.bounds.x + item.bounds.width / 2), false), action);
        }
        // a drag along the chip sets the minutes, in steps of 5
        let main = bar.page_items();
        let chip = main.iter().find(|item| item.item == Item::TimerChip).unwrap().bounds;
        assert_eq!(bar.drag_action_at(at(chip.x), false), Some(StockAction::SetTimerMinutes(5)));
        assert_eq!(bar.drag_action_at(at(chip.x + chip.width - 1), false), Some(StockAction::SetTimerMinutes(90)));
        // the chip starts and stops the timer, running or not
        let running = bar.with_timer(true);
        let chip = items.iter().find(|item| item.item == Item::TimerChip).unwrap().bounds;
        assert_eq!(running.action_at(at(chip.x + chip.width / 2), false), Some(StockAction::TimerToggle));
        // a drag along the compact volume key sets the volume, ends included
        let audio = items.iter().find(|item| item.item == Item::AudioKey).unwrap().bounds;
        assert_eq!(bar.drag_action_at(at(audio.x), false), Some(StockAction::SetVolume(0)));
        assert_eq!(
            bar.drag_action_at(at(audio.x + audio.width - 1), false),
            Some(StockAction::SetVolume(100))
        );
        assert_eq!(
            bar.drag_action_at(at(audio.x + audio.width / 2), false),
            Some(StockAction::SetVolume(50))
        );
        // a drag on either half of the lights key sets that level
        let lights = items[1].bounds;
        assert_eq!(bar.drag_action_at(at(lights.x), false), Some(StockAction::SetDisplayBrightness(0)));
        assert_eq!(
            bar.drag_action_at(at(lights.x + lights.width - 1), false),
            Some(StockAction::SetKeyboardBacklight(100))
        );
        assert_eq!(bar.drag_action_at(at(items[3].bounds.x + 5), false), None);
        // unfolded: mute, slider (drag sets the level), output key opening the volume page
        let open = bar.with_audio_open(AUDIO_OPEN);
        let kinds: Vec<_> = open.page_items().iter().map(|item| item.item).collect();
        assert_eq!(
            kinds[kinds.len() - 3..],
            [Item::Mute, Item::VolumeSlider, Item::AudioMore]
        );
        assert!(!kinds.contains(&Item::SystemMeter));
        let more = open.page_items()[kinds.len() - 1].bounds;
        assert_eq!(
            open.action_at(at(more.x + more.width / 2), false),
            Some(StockAction::OpenPage(Page::Volume))
        );
        // the main-page key opens the tools; the launcher key inside them needs entries
        let no_apps = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all()).unwrap();
        assert_eq!(
            no_apps.action_at(at(APPS_CLOSE_X + 10), false),
            Some(StockAction::OpenPage(Page::Tools))
        );
        assert_eq!(no_apps.with_page(Page::Tools).action_at(at(600), false), None);
    }

    #[test]
    fn clipboard_strip_entries_copy_their_line_back_wherever_it_is_scrolled() {
        let bar = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all()).unwrap().with_page(Page::Clipboard);
        let items = bar.page_items();
        assert_eq!(items.len(), 1);
        assert_eq!(bar.action_at(at(items[0].bounds.x + 10), false), Some(StockAction::ClosePage));
        for index in 0..4_u8 {
            let x = CLIP_STRIP_X + u32::from(index) * CLIP_ENTRY_PITCH + CLIP_ENTRY_WIDTH / 2;
            assert_eq!(bar.action_at(at(x), false), Some(StockAction::CopyClipboard(index)));
        }
        // the gap between two entries copies nothing
        assert_eq!(bar.action_at(at(CLIP_STRIP_X + CLIP_ENTRY_WIDTH + 5), false), None);
        // scrolled by one and a half entries: the left edge shows entry 1's right half
        let scrolled = bar.with_clip_scroll(u16::try_from(CLIP_ENTRY_PITCH * 3 / 2).unwrap());
        assert_eq!(scrolled.action_at(at(CLIP_STRIP_X + 10), false), Some(StockAction::CopyClipboard(1)));
        assert_eq!(scrolled.action_at(at(2_160), false), Some(StockAction::CopyClipboard(5)));
        // the oldest of twenty entries ends at the right edge at full scroll
        let full = bar.with_clip_scroll(clipboard_max_scroll(20));
        assert_eq!(full.action_at(at(2_160), false), Some(StockAction::CopyClipboard(19)));
        assert_eq!(clipboard_max_scroll(4), 0);
    }

    #[test]
    fn the_clipboard_strip_moves_with_its_scroll() {
        let bar = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all()).unwrap().with_page(Page::Clipboard);
        let mut system = SystemInfo::default();
        system.clipboard = (0..9).map(|index| format!("entrée {index}")).collect();
        let draw = |bar: StockBar, system: &SystemInfo| {
            let mut pixels = vec![0_u8; (NATIVE_WIDTH * NATIVE_HEIGHT * 4) as usize];
            let mut frame =
                Xrgb8888Frame::new(NATIVE_WIDTH, NATIVE_HEIGHT, NATIVE_WIDTH * 4, &mut pixels).unwrap();
            bar.render_page(&mut frame, false, StockLevels::default(), None, &[], system).unwrap();
            pixels
        };
        let newest = draw(bar, &system);
        assert_ne!(newest, draw(bar.with_clip_scroll(37), &system));
        // fully scrolled and empty histories draw without error
        let _ = draw(bar.with_clip_scroll(clipboard_max_scroll(9)), &system);
        let _ = draw(bar, &SystemInfo::default());
    }

    #[test]
    fn theme_keys_appear_only_with_a_readable_theme_and_pick_it() {
        let centre = |bar: StockBar, kind: Item| {
            let item = bar.page_items().into_iter().find(|item| item.item == kind).unwrap();
            bar.action_at(at(item.bounds.x + item.bounds.width / 2), false)
        };
        let plain = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all()).unwrap().with_page(Page::Lights);
        assert!(plain.page_items().iter().all(|item| !matches!(item.item, Item::Theme(_))));
        for extra in [StockCapabilities::THEME, StockCapabilities::THEME | StockCapabilities::NO_AUTO_BRIGHTNESS] {
            let lights = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all() | extra)
                .unwrap()
                .with_page(Page::Lights);
            for theme in [ColorTheme::Light, ColorTheme::Auto, ColorTheme::Dark] {
                assert_eq!(centre(lights, Item::Theme(theme)), Some(StockAction::SetTheme(theme)));
                assert_eq!(ColorTheme::from_name(theme.name()), Some(theme));
            }
            // the other keys keep working beside them
            assert_eq!(centre(lights, Item::NightLight), Some(StockAction::ToggleNightLight));
            assert_eq!(centre(lights, Item::KeyboardToggle), Some(StockAction::ToggleKeyboardLight));
            let items = lights.page_items();
            assert!(items.windows(2).all(|pair| pair[0].bounds.x + pair[0].bounds.width <= pair[1].bounds.x));
        }
        assert_eq!(ColorTheme::from_name("sepia"), None);
    }

    #[test]
    fn system_graph_and_network_key_open_the_resources_and_network_pages() {
        let bar = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all()).unwrap();
        let centre = |bar: StockBar, kind: Item| {
            let item = bar.page_items().into_iter().find(|item| item.item == kind).unwrap();
            bar.action_at(at(item.bounds.x + item.bounds.width / 2), false)
        };
        let system = bar.with_page(Page::System);
        assert_eq!(centre(system, Item::CpuGraph), Some(StockAction::OpenPage(Page::Resources)));
        assert_eq!(centre(system, Item::Network), Some(StockAction::OpenPage(Page::Network)));
        assert_eq!(centre(system, Item::Thermal), None);
        // the band: memory, GPU and VRAM only read, the CPU graph (same icon) goes back
        let resources = bar.with_page(Page::Resources);
        let kinds: Vec<Item> = resources.page_items().iter().map(|item| item.item).collect();
        assert_eq!(kinds, [Item::CpuGraph, Item::Memory, Item::Gpu, Item::Vram]);
        for kind in [Item::Memory, Item::Gpu, Item::Vram] {
            assert_eq!(centre(resources, kind), None);
        }
        assert_eq!(centre(resources, Item::CpuGraph), Some(StockAction::ClosePage));
        // network page: wifi and IP read, the VPN key switches
        let network = bar.with_page(Page::Network);
        assert_eq!(centre(network, Item::NetWifi), None);
        assert_eq!(centre(network, Item::NetIp), None);
        assert_eq!(centre(network, Item::NetVpn), Some(StockAction::ToggleVpn));
    }

    #[test]
    fn system_battery_unfolds_the_power_profiles_in_place() {
        let bar = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all()).unwrap();
        let system = bar.with_page(Page::System);
        let centre = |bar: StockBar, kind: Item| {
            let item = bar.page_items().into_iter().find(|item| item.item == kind).unwrap();
            bar.action_at(at(item.bounds.x + item.bounds.width / 2), false)
        };
        // folded: the battery is the last reading and toggles the profiles; the GPU only reads
        let items = system.page_items();
        assert_eq!(items.last().unwrap().item, Item::BatteryInfo);
        assert_eq!(centre(system, Item::BatteryInfo), Some(StockAction::TogglePower));
        assert_eq!(centre(system, Item::Thermal), None);
        assert!(items.iter().all(|item| !matches!(item.item, Item::Profile(_))));
        // unfolded: CPU graph kept, readings covered, profiles then the battery
        let open = system.with_audio_open(AUDIO_OPEN);
        let kinds: Vec<Item> = open.page_items().iter().map(|item| item.item).collect();
        assert_eq!(
            kinds,
            [
                Item::Close,
                Item::CpuGraph,
                Item::Profile(PowerProfile::Saver),
                Item::Profile(PowerProfile::Balanced),
                Item::Profile(PowerProfile::Performance),
                Item::BatteryInfo,
            ]
        );
        assert_eq!(centre(open, Item::BatteryInfo), Some(StockAction::TogglePower));
        for profile in [PowerProfile::Saver, PowerProfile::Balanced, PowerProfile::Performance] {
            assert_eq!(centre(open, Item::Profile(profile)), Some(StockAction::SetPowerProfile(profile)));
            assert_eq!(PowerProfile::from_name(profile.name()), Some(profile));
        }
        assert_eq!(PowerProfile::from_name("turbo"), None);
        // half-way: still the compact battery, wider, over the hidden readings
        let half = system.with_audio_open(AUDIO_OPEN / 2 - 1).page_items();
        assert_eq!(half.last().unwrap().item, Item::BatteryInfo);
        assert!(half.iter().all(|item| item.item != Item::Gpu));
        // « 100 % » only with a battery charge limit, between the profiles and the battery
        let charge = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all() | StockCapabilities::FULL_CHARGE)
            .unwrap()
            .with_page(Page::System)
            .with_audio_open(AUDIO_OPEN);
        let kinds: Vec<Item> = charge.page_items().iter().map(|item| item.item).collect();
        assert_eq!(kinds[kinds.len() - 2..], [Item::FullCharge, Item::BatteryInfo]);
        assert_eq!(centre(charge, Item::FullCharge), Some(StockAction::ToggleFullCharge));
        assert_eq!(
            centre(charge, Item::Profile(PowerProfile::Saver)),
            Some(StockAction::SetPowerProfile(PowerProfile::Saver))
        );
        for bar in [open, charge] {
            let items = bar.page_items();
            for pair in items.windows(2) {
                assert!(pair[0].bounds.x + pair[0].bounds.width <= pair[1].bounds.x);
            }
        }
    }

    #[test]
    fn the_shortcuts_page_has_five_keys_and_a_close() {
        let bar = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all()).unwrap().with_page(Page::Shortcuts);
        let items = bar.page_items();
        assert_eq!(items[0].item, Item::Close);
        for (index, item) in items[1..].iter().enumerate() {
            let at_centre = at(item.bounds.x + item.bounds.width / 2);
            let number = u8::try_from(index + 1).unwrap();
            assert_eq!(bar.action_at(at_centre, false), Some(StockAction::Shortcut(number)));
        }
        // the zone of the swipe: media keys and meter, not the left keys, not the volume
        let main = bar.with_page(Page::Main);
        assert!(main.swipe_zone_at(at(900), false));
        assert!(!main.swipe_zone_at(at(300), false));
        assert!(!main.swipe_zone_at(at(2_000), false));
        assert!(!main.with_banner(true).swipe_zone_at(at(900), false));
        assert!(!bar.swipe_zone_at(at(900), false));
    }

    #[test]
    fn the_banner_covers_the_right_of_the_main_page_only() {
        let bar = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all()).unwrap();
        let plain = bar.with_page(Page::Main);
        let banner = plain.with_banner(true);
        // left of the banner nothing changes, Esc and the keys stay reachable
        assert_eq!(banner.action_at(at(10), false), plain.action_at(at(10), false));
        assert_eq!(banner.action_at(at(300), false), plain.action_at(at(300), false));
        // the media keys, meter and volume are covered by the banner text
        for x in [760, 1_100, 1_500, 1_900] {
            assert_eq!(banner.action_at(at(x), false), Some(StockAction::NotificationOpen));
        }
        // the cross at its right end dismisses
        assert_eq!(banner.action_at(at(2_120), false), Some(StockAction::NotificationDismiss));
        // other pages, the launcher and the function row ignore the flag
        assert_ne!(
            banner.with_page(Page::System).action_at(at(1_500), false),
            Some(StockAction::NotificationOpen)
        );
        assert_ne!(banner.action_at(at(1_500), true), Some(StockAction::NotificationOpen));
    }

    #[test]
    fn secondary_pages_close_and_sliders_span_their_track() {
        let bar = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all());
        for page in [Page::Volume, Page::Lights, Page::System] {
            let bar = bar.unwrap().with_page(page);
            assert_eq!(bar.page(), page);
            assert_eq!(bar.action_at(at(APPS_CLOSE_X + 10), false), Some(StockAction::ClosePage));
        }
        let volume = bar.unwrap().with_page(Page::Volume);
        let slider = volume.page_items()[2];
        assert_eq!(slider.item, Item::VolumeSlider);
        let track = volume.slider_track(slider.bounds);
        assert_eq!(volume.action_at(at(track.x), false), Some(StockAction::SetVolume(0)));
        assert_eq!(
            volume.action_at(at(track.x + track.width / 2), false),
            Some(StockAction::SetVolume(50))
        );
        assert_eq!(
            volume.drag_action_at(at(slider.bounds.x + slider.bounds.width - 2), false),
            Some(StockAction::SetVolume(100))
        );
        let lights = bar.unwrap().with_page(Page::Lights);
        let items = lights.page_items();
        assert_eq!(
            lights.action_at(at(items[2].bounds.x + 10), false),
            Some(StockAction::ToggleAutoBrightness)
        );
        assert!(matches!(
            lights.drag_action_at(at(items[4].bounds.x + 200), false),
            Some(StockAction::SetKeyboardBacklight(_))
        ));
        // on the system page, the CPU meter opens the resources band and the network key the network page
        let system = bar.unwrap().with_page(Page::System);
        let graph = system.page_items()[1].bounds;
        assert_eq!(system.action_at(at(graph.x + 50), false), Some(StockAction::OpenPage(Page::Resources)));
        // the launcher page needs entries
        assert_eq!(bar.unwrap().with_page(Page::Apps).page(), Page::Main);
    }

    #[test]
    fn player_pages_lay_out_and_map_their_keys() {
        let bar = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all()).unwrap();
        // the meter opens the Plexamp page only while it shows a Plexamp track
        let main = bar.page_items();
        let meter = main.iter().find(|item| item.item == Item::SystemMeter).unwrap().bounds;
        assert_eq!(bar.action_at(at(meter.x + 20), false), Some(StockAction::OpenPage(Page::System)));
        assert_eq!(
            bar.with_plexamp(true).action_at(at(meter.x + 20), false),
            Some(StockAction::OpenPage(Page::Player))
        );
        // another player's reading (a video) keeps the system page
        assert_eq!(
            bar.with_reading(true).action_at(at(meter.x + 20), false),
            Some(StockAction::OpenPage(Page::System))
        );
        for page in [Page::Player, Page::PlayerMenu, Page::PlayerQueue] {
            let bar = bar.with_page(page);
            let items = bar.page_items();
            assert_eq!(items[0].item, Item::Close);
            assert_eq!(bar.action_at(at(APPS_CLOSE_X + 10), false), Some(StockAction::ClosePage));
            for pair in items.windows(2) {
                assert!(pair[0].bounds.x + pair[0].bounds.width <= pair[1].bounds.x);
            }
            let last = items.last().unwrap().bounds;
            assert!(last.x + last.width <= NATIVE_WIDTH);
        }
        let player = bar.with_page(Page::Player);
        let key = |item| player.page_items().into_iter().find(|laid| laid.item == item).unwrap().bounds;
        let tap = |item| player.action_at(at(key(item).x + key(item).width / 2), false);
        assert_eq!(tap(Item::PlayerPlayPause), Some(StockAction::Player(PlayerOp::PlayPause)));
        assert_eq!(tap(Item::PlayerNext), Some(StockAction::Player(PlayerOp::Next)));
        assert_eq!(tap(Item::PlayerPrevious), Some(StockAction::Player(PlayerOp::Previous)));
        assert_eq!(tap(Item::PlayerLove), Some(StockAction::Player(PlayerOp::Love)));
        assert_eq!(tap(Item::PlayerMore), Some(StockAction::OpenPage(Page::PlayerMenu)));
        assert_eq!(tap(Item::PlayerTrack), Some(StockAction::OpenPage(Page::PlayerQueue)));
        // the waveform seeks: its ends are 0 and the end of the track
        let wave = key(Item::PlayerWave);
        let track = player.wave_track(wave);
        assert_eq!(player.action_at(at(track.x), false), Some(StockAction::Player(PlayerOp::Seek(0))));
        assert_eq!(
            player.action_at(at(track.x + track.width / 2), false),
            Some(StockAction::Player(PlayerOp::Seek(500)))
        );
        assert_eq!(
            player.action_at(at(wave.x + wave.width - 2), false),
            Some(StockAction::Player(PlayerOp::Seek(1_000)))
        );
        // a drag follows the finger (the seek is sent on release by the renderer)
        assert_eq!(
            player.drag_action_at(at(track.x + track.width / 4), false),
            Some(StockAction::PlayerScrub(250))
        );
        let menu = bar.with_page(Page::PlayerMenu);
        let actions: Vec<_> = menu
            .page_items()
            .iter()
            .skip(1)
            .map(|item| menu.action_at(at(item.bounds.x + 30), false))
            .collect();
        assert_eq!(
            actions,
            [
                Some(StockAction::Player(PlayerOp::Shuffle)),
                Some(StockAction::Player(PlayerOp::Repeat)),
                Some(StockAction::OpenPage(Page::PlayerQueue)),
                Some(StockAction::Player(PlayerOp::Radio)),
            ]
        );
        let queue = bar.with_page(Page::PlayerQueue);
        for (index, item) in queue.page_items().iter().skip(1).enumerate() {
            assert_eq!(
                queue.action_at(at(item.bounds.x + 30), false),
                Some(StockAction::PlayerJump(u8::try_from(index).unwrap()))
            );
        }
        assert_eq!(clock(61_500), "1:01");
        assert_eq!(clock(3_725_000), "1:02:05");
    }

    /// `T1_PREVIEW_DIR=/tmp cargo test -p t1-touchbar preview -- --ignored`
    /// writes one PPM image per page, drawn by the real renderer code.
    #[test]
    #[ignore = "writes preview images"]
    fn preview_pages() {
        let Ok(dir) = std::env::var("T1_PREVIEW_DIR") else {
            return;
        };
        let bar = StockBar::new(
            NATIVE_WIDTH,
            NATIVE_HEIGHT,
            all() | StockCapabilities::THEME | StockCapabilities::NO_AUTO_BRIGHTNESS,
        )
        .unwrap()
        .with_apps(4, false);
        let levels = StockLevels {
            theme: Some(ColorTheme::Auto),
            night_light: true,
            display_brightness: Some(55),
            keyboard_backlight: Some(44),
            volume: Some(34),
            muted: false,
            playing: Some(true),
            progress: Some(400),
            auto_brightness: Some(true),
            mic_muted: Some(false),
            output: Some(AudioOutput::Speakers),
            effects: Some(true),
            call: Some(CallApp::Meet),
            call_seconds: 754,
            camera_live: true,
            power_profile: Some(PowerProfile::Balanced),
            ..StockLevels::default()
        };
        let mut system = SystemInfo::default();
        for second in 0..HISTORY {
            let wave = (second * 37 % 23) as u16 * 4 + if second % 11 == 0 { 180 } else { 8 };
            system.cpu_history.push_back(wave);
        }
        system.temperature_c = Some(54);
        system.net = crate::system_info::NetInfo {
            ssid: "Freebox-A10C64-2.4".to_owned(),
            signal: Some(74),
            ip: "192.168.1.155".to_owned(),
            vpn_name: "wg-wag1".to_owned(),
            vpn_active: true,
        };
        system.fan_rpm = Some(2_160);
        system.memory_mib = Some((5_222, 15_680));
        system.vram_mib = Some((1_434, 4_096));
        system.battery = Some(crate::system_info::Battery {
            percent: 42,
            deciwatts: 189,
            charging: false,
            on_battery: true,
        });
        system.gpu_level = Some("low".to_owned());
        system.gpu_deciwatts = Some(70);
        system.gpu_temperature_c = Some(64);
        system.gpu_busy_percent = Some(81);
        system.network_bytes_per_second = Some((12_345_678, 345_000));
        system.net_history = (0..48_u64)
            .map(|i| (((i * 37) % 11 + 1) * 1_100_000 * (i % 7 + 1) / 4, (i % 5) * 90_000 + 20_000))
            .collect();
        system.now_playing = Some("Bohemian Rhapsody — Queen (Remastered 2011, version longue)".to_owned());
        system.clipboard = vec![
            "ssh benoit@192.168.0.223 journalctl -k -b".to_owned(),
            "Bonjour, les fichiers sont dans le dossier partagé ⏎ Bonne journée".to_owned(),
            "https://github.com/t2linux/linux-t2-patches".to_owned(),
            "cargo test -p t1-touchbar".to_owned(),
            "Réunion jeudi 14 h, salle 2".to_owned(),
            "/etc/pipewire/pipewire.conf.d/51-t2-dsp.conf".to_owned(),
        ];
        // Plexamp: a real `t1-plexamp state` answer when given, else a made-up one
        let state = std::env::var("T1_PREVIEW_PLAYER")
            .ok()
            .and_then(|path| std::fs::read(path).ok())
            .unwrap_or_else(|| {
                let wave: String = (0..96_u32)
                    .map(|i| format!("{:02x}", 60 + (i * 53 % 37) * 5 + if i % 9 < 5 { 40 } else { 0 }))
                    .collect();
                format!(
                    "state playing\ntitle Bohemian Rhapsody\nartist Queen\ntime 128000\nduration 354000\n\
                     shuffle 1\nrepeat 2\nwave {wave}\nqueue 1\tAnna\tBlankass\t-\n\
                     queue 2\tMr. Brightside\tThe Killers\t-\nloved 1\naccent e5a00d\nserver 1\n"
                )
                .into_bytes()
            });
        system.player = crate::player::parse(&state, &mut crate::player::CoverCache::default());
        system.player_position_ms = system.player.time_ms;
        // headset on USB with its battery, no call: the volume area as seen day to day
        let headset = StockLevels {
            call: None,
            output: Some(AudioOutput::Usb),
            external_output: true,
            headset_battery: Some(64),
            ..levels
        };
        let timer_running = StockLevels { timer_remaining: Some(1_134), timer_minutes: 25, ..levels };
        let timer_idle = StockLevels { timer_minutes: 25, ..levels };
        for (name, page, open, levels) in [
            ("main-minuteur", Page::Main, 0, timer_running),
            ("main-notification", Page::Main, 0, timer_idle),
            ("raccourcis", Page::Shortcuts, 0, timer_idle),
            ("outils", Page::Tools, 0, timer_idle),
            ("outils-enregistrement", Page::Tools, 0, StockLevels { recording_seconds: Some(135), ..timer_idle }),
            
            ("main", Page::Main, 0, levels),
            ("main-lecture", Page::Main, 0, headset),
            ("main-deploiement", Page::Main, 600, headset),
            ("main-deploye", Page::Main, AUDIO_OPEN, headset),
            ("volume", Page::Volume, 0, levels),
            ("volume-casque", Page::Volume, 0, headset),
            ("lights", Page::Lights, 0, levels),
            ("system", Page::System, 0, levels),
            ("ressources", Page::Resources, 0, levels),
            ("reseau", Page::Network, 0, levels),
            ("system-modes", Page::System, AUDIO_OPEN, levels),
            ("call", Page::Call, 0, levels),
            ("historique", Page::Clipboard, 0, levels),
            ("historique-defile", Page::Clipboard, 0, levels),
            ("plexamp-accueil", Page::Main, 0, headset),
            ("plexamp", Page::Player, 0, headset),
            ("plexamp-options", Page::PlayerMenu, 0, headset),
            ("plexamp-file", Page::PlayerQueue, 0, headset),
            ("meteo", Page::Weather, 0, levels),
        ] {
            let mut pixels = vec![0_u8; (NATIVE_WIDTH * NATIVE_HEIGHT * 4) as usize];
            let mut frame =
                Xrgb8888Frame::new(NATIVE_WIDTH, NATIVE_HEIGHT, NATIVE_WIDTH * 4, &mut pixels).unwrap();
            let mut system = system.clone();
            if name == "raccourcis" {
                system.shortcuts = ["Nouvel onglet", "Fermer l'onglet", "Rouvrir l'onglet", "Recharger", "Précédent"]
                    .map(str::to_owned)
                    .to_vec();
            }
            if name == "meteo" {
                system.agenda = crate::agenda::parse(
                    "weather_temp 7\nweather_icon showers\nforecast 11h 7 showers\nforecast 15h 8 overcast\n\
                     forecast 18h 6 clear-night\nweather_feels 5 93\nweather_wind 14 315\nweather_rain 2 40\n\
                     weather_day 2 9 34 80\n",
                );
            }
            system.banner = (name == "main-notification")
                .then(|| "Calendrier · Réunion d'équipe — Dans 5 minutes, salle Alpha".to_owned());
            bar.with_page(page)
                .with_timer(name == "main-minuteur")
                .with_banner(name == "main-notification")
                .with_plexamp(name.starts_with("plexamp"))
                .with_reading(name.starts_with("plexamp"))
                .with_audio_open(open)
                .with_clip_scroll(if name == "historique-defile" { 700 } else { 0 })
                .render_page(&mut frame, false, levels, None, &[], &system)
                .unwrap();
            let mut ppm = format!("P6 {NATIVE_WIDTH} {NATIVE_HEIGHT} 255\n").into_bytes();
            for chunk in pixels.chunks_exact(4) {
                ppm.extend_from_slice(&[chunk[2], chunk[1], chunk[0]]);
            }
            std::fs::write(format!("{dir}/touchbar-{name}.ppm"), ppm).unwrap();
        }
        // another player (a video in a browser): thumbnail, title and channel, no length
        let mut video = system.clone();
        video.player = crate::player::parse(
            &std::env::var("T1_PREVIEW_VIDEO")
                .ok()
                .and_then(|path| std::fs::read(path).ok())
                .unwrap_or_else(|| b"state playing\ntitle Comment marche un moteur Stirling ?\nartist fantadmin\n".to_vec()),
            &mut crate::player::CoverCache::default(),
        );
        video.player_position_ms = 0;
        let mut pixels = vec![0_u8; (NATIVE_WIDTH * NATIVE_HEIGHT * 4) as usize];
        let mut frame = Xrgb8888Frame::new(NATIVE_WIDTH, NATIVE_HEIGHT, NATIVE_WIDTH * 4, &mut pixels).unwrap();
        bar.with_page(Page::Main)
            .with_reading(true)
            .render_page(&mut frame, false, headset, None, &[], &video)
            .unwrap();
        let mut ppm = format!("P6 {NATIVE_WIDTH} {NATIVE_HEIGHT} 255\n").into_bytes();
        for chunk in pixels.chunks_exact(4) {
            ppm.extend_from_slice(&[chunk[2], chunk[1], chunk[0]]);
        }
        std::fs::write(format!("{dir}/touchbar-video-accueil.ppm"), ppm).unwrap();
        // main page while music plays, no call
        let mut pixels = vec![0_u8; (NATIVE_WIDTH * NATIVE_HEIGHT * 4) as usize];
        let mut frame = Xrgb8888Frame::new(NATIVE_WIDTH, NATIVE_HEIGHT, NATIVE_WIDTH * 4, &mut pixels).unwrap();
        let playing = StockLevels {
            call: None,
            ..levels
        };
        bar.with_page(Page::Main)
            .render_page(&mut frame, false, playing, None, &[], &system)
            .unwrap();
        let mut ppm = format!("P6 {NATIVE_WIDTH} {NATIVE_HEIGHT} 255\n").into_bytes();
        for chunk in pixels.chunks_exact(4) {
            ppm.extend_from_slice(&[chunk[2], chunk[1], chunk[0]]);
        }
        std::fs::write(format!("{dir}/touchbar-lecture.ppm"), ppm).unwrap();
        // main page at rest: next appointment and weather instead of the CPU meter
        let idle = StockLevels {
            call: None,
            playing: Some(false),
            ..levels
        };
        let bar_forecast = StockBar::new(
            NATIVE_WIDTH,
            NATIVE_HEIGHT,
            StockCapabilities::AUDIO
                | StockCapabilities::DISPLAY_BRIGHTNESS
                | StockCapabilities::KEYBOARD_BACKLIGHT
                | StockCapabilities::THEME,
        )
        .unwrap()
        .with_apps(4, false)
        .with_forecast(true);
        for (name, minutes_before) in [("agenda-bientot", 25_u64), ("agenda-demain", 17 * 60)] {
            let start = 1_796_133_600_u64;
            let agenda = crate::agenda::AgendaInfo {
                minute: (start - minutes_before * 60) / 60,
                ..crate::agenda::parse(
                    "event_start 1796133600\nevent_end 1796137200\nevent_when Demain 15:00\n\
                     event_title Point Hebdo js seb\nweather_temp 3\nweather_icon showers\n\
                     forecast 2h 3 overcast\nforecast 5h 1 fog\nforecast 8h 4 few-clouds\n",
                )
            };
            let resting = SystemInfo {
                agenda,
                now_playing: None,
                ..system.clone()
            };
            let mut pixels = vec![0_u8; (NATIVE_WIDTH * NATIVE_HEIGHT * 4) as usize];
            let mut frame = Xrgb8888Frame::new(NATIVE_WIDTH, NATIVE_HEIGHT, NATIVE_WIDTH * 4, &mut pixels).unwrap();
            bar_forecast
                .with_page(Page::Main)
                .render_page(&mut frame, false, idle, None, &[], &resting)
                .unwrap();
            let mut ppm = format!("P6 {NATIVE_WIDTH} {NATIVE_HEIGHT} 255\n").into_bytes();
            for chunk in pixels.chunks_exact(4) {
                ppm.extend_from_slice(&[chunk[2], chunk[1], chunk[0]]);
            }
            std::fs::write(format!("{dir}/touchbar-{name}.ppm"), ppm).unwrap();
        }
        // weather animation: a few frames of rain, snow and storm (for a GIF)
        for (set, sample, step) in [
            ("anim", "forecast 22h 3 showers\nforecast 1h -1 snow\nforecast 4h 8 storm\n"),
            ("anim2", "forecast 14h 12 clear\nforecast 23h 4 clear-night\nforecast 7h 2 fog\n"),
        ]
        .into_iter()
        .flat_map(|sample| (0..30_u32).map(move |step| (sample, step)))
        .map(|((set, sample), step)| (set, sample, step))
        {
            let mut agenda = crate::agenda::parse(sample);
            agenda.minute = (1_796_133_600 - 17 * 3600) / 60;
            agenda.animation_ms = Some(step * 40);
            let resting = SystemInfo {
                agenda,
                now_playing: None,
                ..system.clone()
            };
            let mut pixels = vec![0_u8; (NATIVE_WIDTH * NATIVE_HEIGHT * 4) as usize];
            let mut frame = Xrgb8888Frame::new(NATIVE_WIDTH, NATIVE_HEIGHT, NATIVE_WIDTH * 4, &mut pixels).unwrap();
            bar_forecast
                .with_page(Page::Main)
                .render_page(&mut frame, false, idle, None, &[], &resting)
                .unwrap();
            let mut ppm = format!("P6 {NATIVE_WIDTH} {NATIVE_HEIGHT} 255\n").into_bytes();
            for chunk in pixels.chunks_exact(4) {
                ppm.extend_from_slice(&[chunk[2], chunk[1], chunk[0]]);
            }
            std::fs::write(format!("{dir}/touchbar-{set}-{step:02}.ppm"), ppm).unwrap();
        }
    }

    #[test]
    fn forecast_takes_the_media_keys_place_only_without_player() {
        let items = |capabilities, forecast| {
            StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, capabilities)
                .unwrap()
                .with_forecast(forecast)
                .page_items()
                .into_iter()
                .map(|item| item.item)
                .collect::<Vec<_>>()
        };
        let plain = StockCapabilities::AUDIO;
        let media = StockCapabilities::AUDIO | StockCapabilities::MEDIA;
        let without_player = items(plain, true);
        assert!(without_player.contains(&Item::Forecast));
        assert!(!without_player.contains(&Item::MediaPlayPause));
        let with_player = items(media, true);
        assert!(with_player.contains(&Item::MediaPlayPause));
        assert!(!with_player.contains(&Item::Forecast));
        // no forecast written: the keys stay as before
        assert!(items(plain, false).contains(&Item::MediaPlayPause));
        let bar = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, plain).unwrap().with_forecast(true);
        let forecast = bar.page_items().into_iter().find(|item| item.item == Item::Forecast).unwrap().bounds;
        assert_eq!(
            bar.action_at(at(forecast.x + forecast.width / 2), false),
            Some(StockAction::AnimateWeather)
        );
        // the agenda opens the calendar, the CPU meter the system page
        let meter = |bar: StockBar| {
            let meter = bar.page_items().into_iter().find(|item| item.item == Item::SystemMeter).unwrap().bounds;
            bar.action_at(at(meter.x + meter.width / 2), false)
        };
        assert_eq!(meter(bar.with_agenda(true)), Some(StockAction::OpenCalendar));
        assert_eq!(meter(bar), Some(StockAction::OpenPage(Page::System)));
    }

    #[test]
    fn camera_key_is_only_an_indicator_without_camera_switch() {
        let call = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all() | StockCapabilities::NO_CAMERA_SWITCH)
            .unwrap()
            .with_page(Page::Call);
        let items = call.page_items();
        let camera = items.iter().find(|item| item.item == Item::CallCamera).unwrap().bounds;
        assert_eq!(call.action_at(at(camera.x + camera.width / 2), false), None);
        let mic = items.iter().find(|item| item.item == Item::CallMic).unwrap().bounds;
        assert_eq!(call.action_at(at(mic.x + mic.width / 2), false), Some(StockAction::ToggleMic));
    }

    #[test]
    fn call_page_keys_toggle_microphone_and_camera() {
        let call = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all())
            .unwrap()
            .with_page(Page::Call);
        let items = call.page_items();
        let action = |kind: Item| {
            let bounds = items.iter().find(|item| item.item == kind).unwrap().bounds;
            call.action_at(at(bounds.x + bounds.width / 2), false)
        };
        assert_eq!(action(Item::Close), Some(StockAction::ClosePage));
        assert_eq!(action(Item::CallInfo), None);
        assert_eq!(action(Item::CallMic), Some(StockAction::ToggleMic));
        assert_eq!(action(Item::CallCamera), Some(StockAction::ToggleCamera));
        assert_eq!(action(Item::Mute), Some(StockAction::ToggleMute));
        assert_eq!(action(Item::VolumePill), Some(StockAction::OpenPage(Page::Volume)));
        // back on the main page, the meter leads to the call page while a call lasts
        let main = |active: bool| {
            let bar = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all()).unwrap().with_call(active);
            let meter = bar
                .page_items()
                .into_iter()
                .find(|item| item.item == Item::SystemMeter)
                .unwrap()
                .bounds;
            bar.action_at(at(meter.x + meter.width / 2), false)
        };
        assert_eq!(main(true), Some(StockAction::OpenPage(Page::Call)));
        assert_eq!(main(false), Some(StockAction::OpenPage(Page::System)));
    }

    #[test]
    fn cpu_load_shows_a_decimal_below_ten_percent() {
        assert_eq!(cpu_text(0), "0,0 %");
        assert_eq!(cpu_text(5), "0,5 %");
        assert_eq!(cpu_text(99), "9,9 %");
        assert_eq!(cpu_text(100), "10 %");
        assert_eq!(cpu_text(374), "37 %");
        assert_eq!(cpu_text(1_000), "100 %");
    }

    #[test]
    fn media_capability_loss_keeps_fixed_chrome_but_disables_actions() {
        let full = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all()).unwrap();
        let reduced = StockBar::new(
            NATIVE_WIDTH,
            NATIVE_HEIGHT,
            StockCapabilities::DISPLAY_BRIGHTNESS | StockCapabilities::KEYBOARD_BACKLIGHT,
        )
        .unwrap();
        assert!(reduced.item_visible(Item::MediaPrevious));
        assert!(!reduced.item_available(Item::MediaPrevious));
        let media = full
            .page_items()
            .into_iter()
            .find(|item| item.item == Item::MediaPrevious)
            .unwrap()
            .bounds;
        let contact = at(media.x + media.width / 2);
        assert_eq!(full.action_at(contact, false), Some(StockAction::MediaPrevious));
        assert_eq!(reduced.action_at(contact, false), None);
    }

    #[test]
    fn rendering_is_antialiased_and_pressed_state_is_distinct() {
        let bar = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all()).unwrap();
        let length = usize::try_from(NATIVE_WIDTH * NATIVE_HEIGHT * 4).unwrap();
        let mut normal = vec![0_u8; length];
        let mut pressed = vec![0_u8; length];
        Xrgb8888Frame::new(NATIVE_WIDTH, NATIVE_HEIGHT, NATIVE_WIDTH * 4, &mut normal)
            .and_then(|mut frame| {
                bar.render(&mut frame, false, StockLevels::default())
                    .map_err(|error| match error {
                        StockSliceError::Drawing(error) => error,
                        _ => FramebufferError::InvalidGeometry,
                    })
            })
            .unwrap();
        Xrgb8888Frame::new(NATIVE_WIDTH, NATIVE_HEIGHT, NATIVE_WIDTH * 4, &mut pressed)
            .and_then(|mut frame| {
                bar.render_pressed(
                    &mut frame,
                    false,
                    StockLevels::default(),
                    Some(StockAction::Escape),
                )
                .map_err(|error| match error {
                    StockSliceError::Drawing(error) => error,
                    _ => FramebufferError::InvalidGeometry,
                })
            })
            .unwrap();
        assert_ne!(normal, pressed);
        assert!(
            normal
                .iter()
                .any(|channel| !matches!(*channel, 0 | 42 | 60 | 235))
        );
    }

    #[test]
    fn geometry_mismatch_is_atomic() {
        let bar = StockBar::new(10, 2, StockCapabilities::default()).unwrap();
        let mut pixels = [0x5a; 72];
        let before = pixels;
        let mut frame = Xrgb8888Frame::new(9, 2, 36, &mut pixels).unwrap();
        assert_eq!(
            bar.render(&mut frame, false, StockLevels::default()),
            Err(StockSliceError::FrameGeometryMismatch),
        );
        assert_eq!(pixels, before);
    }
}
