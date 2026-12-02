//! Optional, distribution-owned desktop integration for the user renderer.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{
    Arc, Condvar, Mutex,
    mpsc::{self, Receiver, TryRecvError},
};
use std::thread;
use std::time::{Duration, Instant};

pub const PROVIDER_ENVIRONMENT: &str = "T1BRIDGE_DESKTOP_PROVIDER";

const STATUS_MAGIC: &str = "T1BRIDGE-DESKTOP";
const STATUS_VERSION: &str = "1";
const STATUS_OUTPUT_LIMIT: usize = 128;
/// `clip-list`: a few lines of clipboard history, already shortened by the provider.
const CLIPBOARD_OUTPUT_LIMIT: usize = 16_384;
const CLIPBOARD_DEADLINE: Duration = Duration::from_millis(1_500);
/// Entries kept from `clip-list` (the clipboard page shows four at a time).
pub const CLIPBOARD_ENTRIES: usize = 20;
/// `plex-state`: Plexamp state lines (`t1-plexamp state`, at most 4 KiB).
const PLAYER_OUTPUT_LIMIT: usize = 4_096;
const PLAYER_DEADLINE: Duration = Duration::from_millis(2_500);
const NET_OUTPUT_LIMIT: usize = 1_024;
const NET_DEADLINE: Duration = Duration::from_millis(3_000);
const CALL_DEADLINE: Duration = Duration::from_millis(500);
const STATUS_INTERVAL: Duration = Duration::from_secs(1);
const WAIT_INTERVAL: Duration = Duration::from_millis(5);
const ACTION_QUEUE_CAPACITY: usize = 16;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DesktopCapabilities(u8);

impl DesktopCapabilities {
    pub const AUDIO: Self = Self(1);
    pub const MEDIA: Self = Self(2);
    pub const NOTIFICATION: Self = Self(4);
    pub const LEVEL_FEEDBACK: Self = Self(8);
    pub const DISPLAY_POWER: Self = Self(16);
    const ALL: u8 = Self::AUDIO.0
        | Self::MEDIA.0
        | Self::NOTIFICATION.0
        | Self::LEVEL_FEEDBACK.0
        | Self::DISPLAY_POWER.0;

    #[must_use]
    pub const fn contains(self, capability: Self) -> bool {
        self.0 & capability.0 == capability.0
    }
}

impl std::ops::BitOr for DesktopCapabilities {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DesktopState {
    pub capabilities: DesktopCapabilities,
    pub volume: Option<u8>,
    pub muted: bool,
    /// True only while a provider advertising display power reports the
    /// desktop display off. An absent or failed provider never blanks.
    pub display_off: bool,
    /// Optional `key=value` extras after the fixed fields: MPRIS playback
    /// (`play=0|1`) and display/keyboard levels in percent (`disp=`, `kbd=`).
    pub playing: Option<bool>,
    pub display_brightness: Option<u8>,
    pub keyboard_backlight: Option<u8>,
    /// Sound goes to headphones or Bluetooth (`out=1`); GNOME Night Light is
    /// currently tinting the screen (`night=1`).
    pub external_output: bool,
    pub night_light: bool,
    /// MPRIS track position and length in milliseconds (`pos=`, `len=`).
    pub track_position_ms: Option<u64>,
    pub track_length_ms: Option<u64>,
    /// GNOME automatic brightness (`auto=0|1`).
    pub auto_brightness: Option<bool>,
    /// Default source muted (`mic=0|1`).
    pub mic_muted: Option<bool>,
    /// Kind of the default sink (`sink=sp|hp|bt|usb`).
    pub output_kind: Option<OutputKind>,
    /// EasyEffects processing active (`fx=0|1`).
    pub effects: Option<bool>,
    /// Application recording from the microphone (native status only).
    pub call: Option<crate::stock_slice::CallApp>,
    /// Virtual camera feeding the real camera; camera cut on purpose.
    pub camera_live: bool,
    pub camera_blocked: bool,
    /// No way to cut the camera (no `facetime-auto`, T2): the key is only an indicator.
    pub no_camera_switch: bool,
    /// Screen recording in progress: seconds since it started (`t1-record`).
    pub recording_seconds: Option<u32>,
    /// Active `power-profiles-daemon` profile (`prof=power-saver|balanced|performance`).
    pub power_profile: Option<crate::stock_slice::PowerProfile>,
    /// Battery charge limit lifted (`Some(true)` = charges to 100 %); `None` when the
    /// battery has no charge limit control (T2: SMC limit at 80 %).
    pub full_charge: Option<bool>,
    /// Desktop colour theme (`theme=light|auto|dark`); `None` when unknown.
    pub theme: Option<crate::stock_slice::ColorTheme>,
    /// Modification time (ns) of `$XDG_RUNTIME_DIR/t1bridge-selection`, touched by
    /// a selection watcher whenever the primary selection changes; 0 when absent.
    pub selection: u64,
    /// Battery of a headset in percent (`hsbat=`); absent without one.
    pub headset_battery: Option<u8>,
    /// Desktop inactivity (GNOME idle monitor) as a Touch Bar panel level.
    pub idle: IdleLevel,
}

/// Panel level after inactivity: dimmed, then dark. Ordered from the most awake.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub enum IdleLevel {
    #[default]
    Active,
    Dim,
    Off,
}

/// Inactivity before the panel is dimmed.
pub const IDLE_DIM_AFTER: Duration = Duration::from_secs(60);
/// Inactivity before the panel goes dark.
pub const IDLE_OFF_AFTER: Duration = Duration::from_secs(180);

impl IdleLevel {
    /// Level for an inactivity of `idle`.
    #[must_use]
    pub fn after(idle: Duration) -> Self {
        if idle >= IDLE_OFF_AFTER {
            Self::Off
        } else if idle >= IDLE_DIM_AFTER {
            Self::Dim
        } else {
            Self::Active
        }
    }
}

/// Where the default sink plays.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OutputKind {
    #[default]
    Speakers,
    Headphones,
    Bluetooth,
    Usb,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DesktopAction {
    SetVolume(u8),
    ToggleMute,
    MediaPrevious,
    MediaPlayPause,
    MediaNext,
    ShowDisplayBrightness,
    ShowKeyboardBacklight,
    /// Launches the application on this line of the provider's list.
    LaunchApp(u8),
    /// Opens the calendar application (touch on the main-page agenda).
    OpenCalendar,
    /// Asks the agenda script for fresh weather, bypassing its 30-minute cache.
    RefreshWeather,
    /// Absolute display brightness and keyboard backlight, in percent (sliders).
    SetDisplayBrightness(u8),
    SetKeyboardBacklight(u8),
    ToggleMic,
    /// Makes the next hardware sink the default one.
    CycleOutput,
    ToggleEffects,
    ToggleAutoBrightness,
    ToggleNightLight,
    /// Camera cut on purpose (black frames, real camera off), or back.
    ToggleCamera,
    /// Screenshot of the whole screen, saved in the pictures folder (`t1-screenshot`).
    Screenshot,
    /// Starts or stops the screen recording (`t1-record`).
    ToggleRecording,
    SetPowerProfile(crate::stock_slice::PowerProfile),
    /// Charge to 100 % this time, or back to the 80 % limit.
    ToggleFullCharge,
    SetTheme(crate::stock_slice::ColorTheme),
    /// Reads the clipboard history (`clip-list`); the result is published for
    /// [`clipboard_history`].
    ListClipboard,
    /// Makes this history entry (0 = newest) the clipboard content again (`clip-copy`).
    CopyClipboard(u8),
    /// Reads the Plexamp state (`plex-state`); the result is published for
    /// [`crate::player::take`].
    PlayerState,
    /// Reads wifi, IP and VPN (`net-state`); the result is published for [`take_net_info`].
    NetState,
    /// Sends the N-th shortcut (1 to 5) of the focused application (`shortcut N`, `t1-shortcuts run`).
    Shortcut(u8),
    /// Opens the application that sent the notification on the banner (`open-notification`, detached).
    OpenNotification,
    /// Brings the WireGuard connection up, or down when it is up (`toggle-vpn`, detached).
    ToggleVpn,
    /// Plexamp command (`plex-cmd`), detached by the provider.
    PlayerCommand(crate::player::PlayerOp),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RendererFallback {
    SelectionUnavailable,
    SelectionExited,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DesktopProviderError {
    Spawn,
    Timeout,
    Failed,
    Output,
    Status,
}

impl fmt::Display for DesktopProviderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Spawn => "desktop provider could not start",
            Self::Timeout => "desktop provider timed out",
            Self::Failed => "desktop provider rejected the operation",
            Self::Output => "desktop provider output failed",
            Self::Status => "desktop provider status is invalid",
        })
    }
}

impl std::error::Error for DesktopProviderError {}

/// Resolves one already-read provider environment value.
///
/// Only an absolute executable regular file is accepted. Symlinks are followed
/// by normal filesystem metadata resolution.
#[must_use]
pub fn resolve_provider_path(value: Option<&OsStr>) -> Option<PathBuf> {
    let path = PathBuf::from(value.filter(|value| !value.is_empty())?);
    if !path.is_absolute() {
        return None;
    }
    let metadata = fs::metadata(&path).ok()?;
    (metadata.is_file() && metadata.permissions().mode() & 0o111 != 0).then_some(path)
}

/// Sends the optional provider notification synchronously at renderer fallback.
///
/// Failure is reported to the caller so it can emit the one journal diagnostic.
#[must_use]
pub fn notify_renderer_fallback(path: &Path, reason: RendererFallback) -> bool {
    let Ok(state) = query_status(path) else {
        return false;
    };
    if !state
        .capabilities
        .contains(DesktopCapabilities::NOTIFICATION)
    {
        return false;
    }
    run_action(path, ProviderOperation::NotifyRendererFallback(reason)).is_ok()
}

/// Nonblocking handle to one bounded provider worker.
pub struct DesktopProvider {
    actions: Arc<ActionMailbox>,
    states: Receiver<DesktopState>,
}

#[derive(Debug, Default)]
struct ActionQueue {
    pending: VecDeque<DesktopAction>,
    closed: bool,
}

#[derive(Debug, Default)]
struct ActionMailbox {
    queue: Mutex<ActionQueue>,
    ready: Condvar,
}

impl DesktopProvider {
    /// Starts a worker only for a currently valid provider path.
    #[must_use]
    pub fn start(path: &Path) -> Option<Self> {
        Self::start_with(path, false)
    }

    /// Same, with the status read in-process ([`crate::native_status`]) when
    /// `native` is set; the script's `status` stays the fallback.
    #[must_use]
    pub fn start_with(path: &Path, native: bool) -> Option<Self> {
        let path = resolve_provider_path(Some(path.as_os_str()))?;
        let (state_sender, state_receiver) = mpsc::channel();
        let actions = Arc::new(ActionMailbox::default());
        let worker_actions = Arc::clone(&actions);
        thread::Builder::new()
            .name("t1-desktop-provider".into())
            .spawn(move || provider_worker(&path, &worker_actions, &state_sender, native))
            .ok()?;
        Some(Self {
            actions,
            states: state_receiver,
        })
    }

    /// Returns the newest available status and discards superseded snapshots.
    #[must_use]
    pub fn take_latest(&self) -> Option<DesktopState> {
        let mut latest = None;
        loop {
            match self.states.try_recv() {
                Ok(state) => latest = Some(state),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => return latest,
            }
        }
    }

    /// Queues one action without blocking display or input work.
    ///
    /// Consecutive volume positions replace the pending position instead of
    /// building a drag backlog. Returns false when the bounded action queue is
    /// full or the worker is gone.
    #[must_use]
    pub fn dispatch(&self, action: DesktopAction) -> bool {
        let Ok(mut queue) = self.actions.queue.lock() else {
            return false;
        };
        if queue.closed {
            return false;
        }
        let action = match action {
            DesktopAction::SetVolume(value) => DesktopAction::SetVolume(value.min(100)),
            DesktopAction::SetDisplayBrightness(value) => {
                DesktopAction::SetDisplayBrightness(value.min(100))
            }
            DesktopAction::SetKeyboardBacklight(value) => {
                DesktopAction::SetKeyboardBacklight(value.min(100))
            }
            action => action,
        };
        if is_absolute(action)
            && let Some(pending) = queue.pending.back_mut()
            && std::mem::discriminant(pending) == std::mem::discriminant(&action)
        {
            *pending = action;
        } else if queue.pending.len() < ACTION_QUEUE_CAPACITY {
            queue.pending.push_back(action);
        } else {
            return false;
        }
        self.actions.ready.notify_one();
        true
    }
}

/// Slider settings: only the latest pending value of each kind matters.
const fn is_absolute(action: DesktopAction) -> bool {
    matches!(
        action,
        DesktopAction::SetVolume(_)
            | DesktopAction::SetDisplayBrightness(_)
            | DesktopAction::SetKeyboardBacklight(_)
            | DesktopAction::PlayerState
            | DesktopAction::NetState
    )
}

impl Drop for DesktopProvider {
    fn drop(&mut self) {
        if let Ok(mut queue) = self.actions.queue.lock() {
            queue.closed = true;
            self.actions.ready.notify_one();
        }
    }
}

fn provider_worker(
    path: &Path,
    actions: &ActionMailbox,
    states: &mpsc::Sender<DesktopState>,
    native: bool,
) {
    let mut available = None;
    let mut covers = crate::player::CoverCache::default();
    // In-process status (no script spawned every second); the script's `status`
    // remains the fallback whenever the native source has no answer.
    let mut native = native
        .then(crate::native_status::NativeStatus::start)
        .flatten();
    loop {
        let native_state = native.as_mut().and_then(crate::native_status::NativeStatus::status);
        let state = if let Some(state) = native_state {
            report_availability(&mut available, true);
            state
        } else if let Ok(state) = query_status(path) {
            report_availability(&mut available, true);
            state
        } else {
            report_availability(&mut available, false);
            DesktopState::default()
        };
        let mut state = state;
        state.selection = selection_marker();
        // Publish every authoritative poll, including an unchanged value. The
        // renderer may be displaying an optimistic action result that a failed
        // or no-op provider did not actually apply.
        if states.send(state).is_err() {
            return;
        }

        let refresh_at = Instant::now() + STATUS_INTERVAL;
        loop {
            let Some(action) = take_action(actions, refresh_at) else {
                if actions.queue.lock().is_ok_and(|queue| queue.closed) {
                    return;
                }
                break;
            };
            if action == DesktopAction::PlayerState {
                let output = run_provider_limited(
                    path,
                    &["v1", "plex-state"],
                    Some(PLAYER_OUTPUT_LIMIT),
                    PLAYER_DEADLINE,
                )
                .unwrap_or_default();
                crate::player::publish(crate::player::parse(&output, &mut covers));
                continue;
            }
            if action == DesktopAction::NetState {
                let output = run_provider_limited(path, &["v1", "net-state"], Some(NET_OUTPUT_LIMIT), NET_DEADLINE)
                    .unwrap_or_default();
                if let Ok(mut slot) = NET.lock() {
                    *slot = Some(crate::system_info::parse_net_info(&output));
                }
                continue;
            }
            if action == DesktopAction::ListClipboard {
                publish_clipboard(query_clipboard(path).unwrap_or_default());
                continue;
            }
            if run_action(path, ProviderOperation::Desktop(action)).is_err() {
                report_availability(&mut available, false);
            }
        }
    }
}

fn take_action(actions: &ActionMailbox, deadline: Instant) -> Option<DesktopAction> {
    let mut queue = actions.queue.lock().ok()?;
    loop {
        if queue.closed {
            return None;
        }
        if let Some(action) = queue.pending.pop_front() {
            return Some(action);
        }
        let wait = deadline.saturating_duration_since(Instant::now());
        if wait.is_zero() {
            return None;
        }
        let (next, timed) = actions.ready.wait_timeout(queue, wait).ok()?;
        queue = next;
        if timed.timed_out() {
            return None;
        }
    }
}

fn report_availability(previous: &mut Option<bool>, current: bool) {
    use t1_platform::diagnostics::{Component, Outcome, Record, Stage, emit};
    if *previous == Some(current) {
        return;
    }
    emit(Record::new(
        Component::Provider,
        Stage::ProviderStatus,
        if current { Outcome::Ok } else { Outcome::Error },
        None,
    ));
    if !current {
        eprintln!("t1-touchbar: configured desktop provider is unavailable");
    }
    *previous = Some(current);
}

/// Wifi, IP and VPN read by the provider worker (`net-state`), until taken.
static NET: Mutex<Option<crate::system_info::NetInfo>> = Mutex::new(None);

/// The latest `net-state` answer, if a new one arrived since the last call.
#[must_use]
pub fn take_net_info() -> Option<crate::system_info::NetInfo> {
    NET.lock().ok().and_then(|mut slot| slot.take())
}

/// Clipboard history read by the provider worker (text cannot cross in the
/// `Copy` desktop state); newest first.
static CLIPBOARD: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn publish_clipboard(entries: Vec<String>) {
    if let Ok(mut slot) = CLIPBOARD.lock() {
        *slot = entries;
    }
}

/// Latest clipboard history returned by `clip-list`, newest first.
#[must_use]
pub fn clipboard_history() -> Vec<String> {
    CLIPBOARD.lock().map(|slot| slot.clone()).unwrap_or_default()
}

/// One entry per line, newest first; blank lines are skipped.
fn parse_clipboard(output: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(output)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(CLIPBOARD_ENTRIES)
        .map(str::to_owned)
        .collect()
}

fn query_clipboard(path: &Path) -> Result<Vec<String>, DesktopProviderError> {
    let output = run_provider_limited(
        path,
        &["v1", "clip-list"],
        Some(CLIPBOARD_OUTPUT_LIMIT),
        CLIPBOARD_DEADLINE,
    )?;
    Ok(parse_clipboard(&output))
}

/// Modification time of the selection marker in nanoseconds (0 when absent).
fn selection_marker() -> u64 {
    let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") else {
        return 0;
    };
    fs::metadata(Path::new(&runtime).join("t1bridge-selection"))
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|age| u64::try_from(age.as_nanos()).ok())
        .unwrap_or(0)
}

fn query_status(path: &Path) -> Result<DesktopState, DesktopProviderError> {
    let output = run_provider(path, &["v1", "status"], true)?;
    parse_status(&output)
}

#[derive(Clone, Copy)]
enum ProviderOperation {
    Desktop(DesktopAction),
    NotifyRendererFallback(RendererFallback),
}

fn run_action(path: &Path, operation: ProviderOperation) -> Result<(), DesktopProviderError> {
    let arguments = action_arguments(operation);
    let borrowed: Vec<_> = arguments.iter().map(OsString::as_os_str).collect();
    t1_platform::diagnostics::observe(
        t1_platform::diagnostics::Component::Provider,
        t1_platform::diagnostics::Stage::ProviderAction,
        || run_provider(path, &borrowed, false),
    )
    .map(|_| ())
}

fn action_arguments(operation: ProviderOperation) -> Vec<OsString> {
    let mut arguments = vec![OsString::from("v1")];
    match operation {
        ProviderOperation::Desktop(DesktopAction::SetVolume(value)) => {
            arguments.push(OsString::from("set-volume"));
            arguments.push(OsString::from(value.min(100).to_string()));
        }
        ProviderOperation::Desktop(DesktopAction::ToggleMute) => {
            arguments.push(OsString::from("toggle-mute"));
        }
        ProviderOperation::Desktop(DesktopAction::MediaPrevious) => {
            arguments.push(OsString::from("media-previous"));
        }
        ProviderOperation::Desktop(DesktopAction::MediaPlayPause) => {
            arguments.push(OsString::from("media-play-pause"));
        }
        ProviderOperation::Desktop(DesktopAction::MediaNext) => {
            arguments.push(OsString::from("media-next"));
        }
        ProviderOperation::Desktop(DesktopAction::ShowDisplayBrightness) => {
            arguments.push(OsString::from("show-display-brightness"));
        }
        ProviderOperation::Desktop(DesktopAction::ShowKeyboardBacklight) => {
            arguments.push(OsString::from("show-keyboard-backlight"));
        }
        ProviderOperation::Desktop(DesktopAction::OpenCalendar) => {
            arguments.push(OsString::from("open-calendar"));
        }
        ProviderOperation::Desktop(DesktopAction::RefreshWeather) => {
            arguments.push(OsString::from("refresh-weather"));
        }
        ProviderOperation::Desktop(DesktopAction::LaunchApp(index)) => {
            arguments.push(OsString::from("launch-app"));
            arguments.push(OsString::from(index.to_string()));
        }
        ProviderOperation::Desktop(DesktopAction::SetDisplayBrightness(value)) => {
            arguments.push(OsString::from("set-display-brightness"));
            arguments.push(OsString::from(value.min(100).to_string()));
        }
        ProviderOperation::Desktop(DesktopAction::SetKeyboardBacklight(value)) => {
            arguments.push(OsString::from("set-keyboard-backlight"));
            arguments.push(OsString::from(value.min(100).to_string()));
        }
        ProviderOperation::Desktop(DesktopAction::ToggleMic) => {
            arguments.push(OsString::from("toggle-mic"));
        }
        ProviderOperation::Desktop(DesktopAction::CycleOutput) => {
            arguments.push(OsString::from("cycle-output"));
        }
        ProviderOperation::Desktop(DesktopAction::ToggleEffects) => {
            arguments.push(OsString::from("toggle-effects"));
        }
        ProviderOperation::Desktop(DesktopAction::ToggleAutoBrightness) => {
            arguments.push(OsString::from("toggle-auto-brightness"));
        }
        ProviderOperation::Desktop(DesktopAction::ToggleNightLight) => {
            arguments.push(OsString::from("toggle-night-light"));
        }
        ProviderOperation::Desktop(DesktopAction::ToggleCamera) => {
            arguments.push(OsString::from("toggle-camera"));
        }
        ProviderOperation::Desktop(DesktopAction::Screenshot) => {
            arguments.push(OsString::from("screenshot"));
        }
        ProviderOperation::Desktop(DesktopAction::ToggleRecording) => {
            arguments.push(OsString::from("toggle-recording"));
        }
        ProviderOperation::Desktop(DesktopAction::SetPowerProfile(profile)) => {
            arguments.push(OsString::from("set-power-profile"));
            arguments.push(OsString::from(profile.name()));
        }
        ProviderOperation::Desktop(DesktopAction::ToggleFullCharge) => {
            arguments.push(OsString::from("toggle-full-charge"));
        }
        ProviderOperation::Desktop(DesktopAction::SetTheme(theme)) => {
            arguments.push(OsString::from("set-theme"));
            arguments.push(OsString::from(theme.name()));
        }
        ProviderOperation::Desktop(DesktopAction::ListClipboard) => {
            arguments.push(OsString::from("clip-list"));
        }
        ProviderOperation::Desktop(DesktopAction::CopyClipboard(index)) => {
            arguments.push(OsString::from("clip-copy"));
            arguments.push(OsString::from(index.to_string()));
        }
        ProviderOperation::Desktop(DesktopAction::PlayerState) => {
            arguments.push(OsString::from("plex-state"));
        }
        ProviderOperation::Desktop(DesktopAction::NetState) => {
            arguments.push(OsString::from("net-state"));
        }
        ProviderOperation::Desktop(DesktopAction::Shortcut(number)) => {
            arguments.push(OsString::from("shortcut"));
            arguments.push(OsString::from(number.to_string()));
        }
        ProviderOperation::Desktop(DesktopAction::OpenNotification) => {
            arguments.push(OsString::from("open-notification"));
        }
        ProviderOperation::Desktop(DesktopAction::ToggleVpn) => {
            arguments.push(OsString::from("toggle-vpn"));
        }
        ProviderOperation::Desktop(DesktopAction::PlayerCommand(op)) => {
            let (name, argument) = op.arguments();
            arguments.push(OsString::from("plex-cmd"));
            arguments.push(OsString::from(name));
            if let Some(argument) = argument {
                arguments.push(OsString::from(argument));
            }
        }
        ProviderOperation::NotifyRendererFallback(reason) => {
            arguments.push(OsString::from("notify-renderer-fallback"));
            arguments.push(OsString::from(match reason {
                RendererFallback::SelectionUnavailable => "selection-unavailable",
                RendererFallback::SelectionExited => "selection-exited",
            }));
        }
    }
    arguments
}

fn run_provider(
    path: &Path,
    arguments: &[impl AsRef<OsStr>],
    capture_output: bool,
) -> Result<Vec<u8>, DesktopProviderError> {
    run_provider_limited(
        path,
        arguments,
        capture_output.then_some(STATUS_OUTPUT_LIMIT),
        CALL_DEADLINE,
    )
}

fn run_provider_limited(
    path: &Path,
    arguments: &[impl AsRef<OsStr>],
    output_limit: Option<usize>,
    call_deadline: Duration,
) -> Result<Vec<u8>, DesktopProviderError> {
    let capture_output = output_limit.is_some();
    let limit = output_limit.unwrap_or(0);
    let mut command = Command::new(path);
    command
        .args(arguments)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    let mut reader = if capture_output {
        let (reader, writer) = UnixStream::pair().map_err(|_| DesktopProviderError::Output)?;
        reader
            .set_nonblocking(true)
            .map_err(|_| DesktopProviderError::Output)?;
        let descriptor: OwnedFd = writer.into();
        command.stdout(Stdio::from(descriptor));
        Some(reader)
    } else {
        command.stdout(Stdio::null());
        None
    };
    let mut child = command.spawn().map_err(|_| DesktopProviderError::Spawn)?;
    let deadline = Instant::now() + call_deadline;
    let mut output = Vec::new();
    loop {
        if let Some(reader) = reader.as_mut()
            && let Err(error) = read_available(reader, &mut output, limit)
        {
            terminate(&mut child);
            return Err(error);
        }
        match child.try_wait().map_err(|_| DesktopProviderError::Failed)? {
            Some(status) => {
                if let Some(reader) = reader.as_mut()
                    && let Err(error) = read_available(reader, &mut output, limit)
                {
                    terminate(&mut child);
                    return Err(error);
                }
                return finish_status(status, output);
            }
            None if Instant::now() >= deadline => {
                terminate(&mut child);
                return Err(DesktopProviderError::Timeout);
            }
            None => thread::sleep(WAIT_INTERVAL),
        }
    }
}

fn read_available(
    reader: &mut UnixStream,
    output: &mut Vec<u8>,
    limit: usize,
) -> Result<(), DesktopProviderError> {
    let mut buffer = [0_u8; 64];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(length) => {
                if output.len().saturating_add(length) > limit {
                    return Err(DesktopProviderError::Output);
                }
                output.extend_from_slice(&buffer[..length]);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return Err(DesktopProviderError::Output),
        }
    }
}

fn terminate(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn finish_status(status: ExitStatus, output: Vec<u8>) -> Result<Vec<u8>, DesktopProviderError> {
    status
        .success()
        .then_some(output)
        .ok_or(DesktopProviderError::Failed)
}

fn parse_status(output: &[u8]) -> Result<DesktopState, DesktopProviderError> {
    let text = std::str::from_utf8(output).map_err(|_| DesktopProviderError::Status)?;
    let tokens: Vec<_> = text.split_ascii_whitespace().collect();
    let fixed = tokens
        .iter()
        .position(|token| token.contains('='))
        .unwrap_or(tokens.len());
    let (fields, extras) = tokens.split_at(fixed);
    let (magic, version, capability_field, volume_field, muted_field, display_field) =
        match fields {
            [magic, version, capabilities, volume, muted] => {
                (*magic, *version, *capabilities, *volume, *muted, None)
            }
            [magic, version, capabilities, volume, muted, display] => (
                *magic,
                *version,
                *capabilities,
                *volume,
                *muted,
                Some(*display),
            ),
            _ => return Err(DesktopProviderError::Status),
        };
    if magic != STATUS_MAGIC || version != STATUS_VERSION {
        return Err(DesktopProviderError::Status);
    }
    let bits = capability_field
        .parse::<u8>()
        .map_err(|_| DesktopProviderError::Status)?;
    if bits & !DesktopCapabilities::ALL != 0 {
        return Err(DesktopProviderError::Status);
    }
    let capabilities = DesktopCapabilities(bits);
    let (volume, muted) = if capabilities.contains(DesktopCapabilities::AUDIO) {
        let volume = volume_field
            .parse::<u8>()
            .map_err(|_| DesktopProviderError::Status)?;
        if volume > 100 {
            return Err(DesktopProviderError::Status);
        }
        let muted = parse_flag(muted_field)?;
        (Some(volume), muted)
    } else if volume_field == "-" && muted_field == "-" {
        (None, false)
    } else {
        return Err(DesktopProviderError::Status);
    };
    // The display field exists exactly when display power is advertised, so
    // a minor-zero renderer keeps rejecting the bit and a minor-zero provider
    // keeps sending five fields.
    let display_off = match (
        capabilities.contains(DesktopCapabilities::DISPLAY_POWER),
        display_field,
    ) {
        (true, Some(display)) => !parse_flag(display)?,
        (false, None) => false,
        _ => return Err(DesktopProviderError::Status),
    };
    let mut state = DesktopState {
        capabilities,
        volume,
        muted,
        display_off,
        ..DesktopState::default()
    };
    for extra in extras {
        match extra.split_once('=') {
            Some(("play", value)) => state.playing = Some(parse_flag(value)?),
            Some(("disp", value)) => state.display_brightness = Some(parse_percent(value)?),
            Some(("kbd", value)) => state.keyboard_backlight = Some(parse_percent(value)?),
            Some(("out", value)) => state.external_output = parse_flag(value)?,
            Some(("night", value)) => state.night_light = parse_flag(value)?,
            Some(("pos", value)) => state.track_position_ms = Some(parse_millis(value)?),
            Some(("len", value)) => state.track_length_ms = Some(parse_millis(value)?),
            Some(("auto", value)) => state.auto_brightness = Some(parse_flag(value)?),
            Some(("mic", value)) => state.mic_muted = Some(parse_flag(value)?),
            Some(("fx", value)) => state.effects = Some(parse_flag(value)?),
            Some(("hsbat", value)) => state.headset_battery = Some(parse_percent(value)?),
            Some(("prof", value)) => {
                state.power_profile = crate::stock_slice::PowerProfile::from_name(value);
            }
            Some(("theme", value)) => {
                state.theme = crate::stock_slice::ColorTheme::from_name(value);
            }
            Some(("sink", value)) => {
                state.output_kind = Some(match value {
                    "sp" => OutputKind::Speakers,
                    "hp" => OutputKind::Headphones,
                    "bt" => OutputKind::Bluetooth,
                    "usb" => OutputKind::Usb,
                    _ => return Err(DesktopProviderError::Status),
                });
            }
            // a newer provider may report more: ignore unknown keys, reject malformed tokens
            Some((key, _)) if !key.is_empty() => {}
            _ => return Err(DesktopProviderError::Status),
        }
    }
    Ok(state)
}

fn parse_millis(field: &str) -> Result<u64, DesktopProviderError> {
    field
        .parse::<u64>()
        .map_err(|_| DesktopProviderError::Status)
}

fn parse_percent(field: &str) -> Result<u8, DesktopProviderError> {
    field
        .parse::<u8>()
        .ok()
        .filter(|value| *value <= 100)
        .ok_or(DesktopProviderError::Status)
}

fn parse_flag(field: &str) -> Result<bool, DesktopProviderError> {
    match field {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => Err(DesktopProviderError::Status),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn status_parser_accepts_exact_capability_state_combinations() {
        assert_eq!(
            parse_status(b"T1BRIDGE-DESKTOP 1 15 42 1\n"),
            Ok(DesktopState {
                capabilities: DesktopCapabilities::AUDIO
                    | DesktopCapabilities::MEDIA
                    | DesktopCapabilities::NOTIFICATION
                    | DesktopCapabilities::LEVEL_FEEDBACK,
                volume: Some(42),
                muted: true,
                display_off: false,
                ..DesktopState::default()
            })
        );
        assert_eq!(
            parse_status(b"T1BRIDGE-DESKTOP 1 6 - -\n"),
            Ok(DesktopState {
                capabilities: DesktopCapabilities::MEDIA | DesktopCapabilities::NOTIFICATION,
                volume: None,
                muted: false,
                display_off: false,
                ..DesktopState::default()
            })
        );
    }

    #[test]
    fn status_parser_reads_display_power_only_when_advertised() {
        assert_eq!(
            parse_status(b"T1BRIDGE-DESKTOP 1 17 42 0 0\n"),
            Ok(DesktopState {
                capabilities: DesktopCapabilities::AUDIO | DesktopCapabilities::DISPLAY_POWER,
                volume: Some(42),
                muted: false,
                display_off: true,
                ..DesktopState::default()
            })
        );
        assert_eq!(
            parse_status(b"T1BRIDGE-DESKTOP 1 16 - - 1\n"),
            Ok(DesktopState {
                capabilities: DesktopCapabilities::DISPLAY_POWER,
                volume: None,
                muted: false,
                display_off: false,
                ..DesktopState::default()
            })
        );
        for invalid in [
            b"T1BRIDGE-DESKTOP 1 16 - -".as_slice(),
            b"T1BRIDGE-DESKTOP 1 16 - - 2",
            b"T1BRIDGE-DESKTOP 1 16 - - -",
            b"T1BRIDGE-DESKTOP 1 1 42 0 1",
            b"T1BRIDGE-DESKTOP 1 17 42 0",
        ] {
            assert_eq!(parse_status(invalid), Err(DesktopProviderError::Status));
        }
    }

    #[test]
    fn status_parser_reads_optional_level_extras() {
        assert_eq!(
            parse_status(b"T1BRIDGE-DESKTOP 1 17 42 0 1 play=1 disp=55 kbd=0 out=1 night=1 pos=1500 len=180000 auto=0 mic=1 sink=hp fx=0 hsbat=64 theme=dark later=7\n"),
            Ok(DesktopState {
                mic_muted: Some(true),
                output_kind: Some(OutputKind::Headphones),
                effects: Some(false),
                call: None,
                camera_live: false,
                camera_blocked: false,
                no_camera_switch: false,
                recording_seconds: None,
                power_profile: None,
                full_charge: None,
                theme: Some(crate::stock_slice::ColorTheme::Dark),
                selection: 0,
                headset_battery: Some(64),
                idle: IdleLevel::Active,
                capabilities: DesktopCapabilities::AUDIO | DesktopCapabilities::DISPLAY_POWER,
                volume: Some(42),
                muted: false,
                display_off: false,
                playing: Some(true),
                display_brightness: Some(55),
                keyboard_backlight: Some(0),
                external_output: true,
                night_light: true,
                track_position_ms: Some(1_500),
                track_length_ms: Some(180_000),
                auto_brightness: Some(false),
            })
        );
        for invalid in [
            b"T1BRIDGE-DESKTOP 1 1 42 0 disp=101".as_slice(),
            b"T1BRIDGE-DESKTOP 1 1 42 0 play=2",
            b"T1BRIDGE-DESKTOP 1 1 42 0 sink=hdmi",
            b"T1BRIDGE-DESKTOP 1 1 42 0 mic=2",
            b"T1BRIDGE-DESKTOP 1 1 42 kbd=3 0",
        ] {
            assert_eq!(parse_status(invalid), Err(DesktopProviderError::Status));
        }
    }

    #[test]
    fn status_parser_rejects_ambiguous_or_unbounded_state() {
        for invalid in [
            b"T1BRIDGE-DESKTOP 2 7 42 0".as_slice(),
            b"T1BRIDGE-DESKTOP 1 32 - -",
            b"T1BRIDGE-DESKTOP 1 1 - -",
            b"T1BRIDGE-DESKTOP 1 0 42 0",
            b"T1BRIDGE-DESKTOP 1 1 101 0",
            b"T1BRIDGE-DESKTOP 1 1 42 2",
            b"T1BRIDGE-DESKTOP 1 0 - - trailing",
        ] {
            assert_eq!(parse_status(invalid), Err(DesktopProviderError::Status));
        }
    }

    #[test]
    fn action_arguments_are_fixed_and_values_are_bounded() {
        assert_eq!(
            action_arguments(ProviderOperation::Desktop(DesktopAction::SetVolume(255))),
            ["v1", "set-volume", "100"]
        );
        assert_eq!(
            action_arguments(ProviderOperation::Desktop(DesktopAction::MediaPlayPause)),
            ["v1", "media-play-pause"]
        );
        assert_eq!(
            action_arguments(ProviderOperation::Desktop(
                DesktopAction::ShowDisplayBrightness
            )),
            ["v1", "show-display-brightness"]
        );
        assert_eq!(
            action_arguments(ProviderOperation::Desktop(
                DesktopAction::ShowKeyboardBacklight
            )),
            ["v1", "show-keyboard-backlight"]
        );
        assert_eq!(
            action_arguments(ProviderOperation::NotifyRendererFallback(
                RendererFallback::SelectionExited,
            )),
            ["v1", "notify-renderer-fallback", "selection-exited"]
        );
    }

    #[test]
    fn volume_drag_retains_only_the_latest_pending_position() {
        let (_state_sender, state_receiver) = mpsc::channel();
        let provider = DesktopProvider {
            actions: Arc::new(ActionMailbox::default()),
            states: state_receiver,
        };

        assert!(provider.dispatch(DesktopAction::SetVolume(20)));
        assert!(provider.dispatch(DesktopAction::SetVolume(40)));
        assert!(provider.dispatch(DesktopAction::SetVolume(80)));
        assert_eq!(
            take_action(
                &provider.actions,
                Instant::now() + Duration::from_millis(10)
            ),
            Some(DesktopAction::SetVolume(80))
        );
    }

    #[test]
    fn volume_coalescing_preserves_discrete_action_order() {
        let (_state_sender, state_receiver) = mpsc::channel();
        let provider = DesktopProvider {
            actions: Arc::new(ActionMailbox::default()),
            states: state_receiver,
        };

        assert!(provider.dispatch(DesktopAction::SetVolume(20)));
        assert!(provider.dispatch(DesktopAction::ToggleMute));
        assert!(provider.dispatch(DesktopAction::SetVolume(40)));
        assert!(provider.dispatch(DesktopAction::SetVolume(80)));
        for expected in [
            DesktopAction::SetVolume(20),
            DesktopAction::ToggleMute,
            DesktopAction::SetVolume(80),
        ] {
            assert_eq!(
                take_action(
                    &provider.actions,
                    Instant::now() + Duration::from_millis(10)
                ),
                Some(expected)
            );
        }
    }

    #[test]
    fn provider_path_requires_an_absolute_executable_file() {
        let executable = std::env::current_exe().expect("current test executable");
        assert_eq!(
            resolve_provider_path(Some(executable.as_os_str())),
            Some(executable)
        );
        assert_eq!(
            resolve_provider_path(Some(OsStr::new("relative/provider"))),
            None
        );
        assert_eq!(resolve_provider_path(None), None);

        let directory = std::env::temp_dir();
        assert_eq!(resolve_provider_path(Some(directory.as_os_str())), None);
        let mode = fs::metadata(std::env::current_exe().unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0);
    }
}
