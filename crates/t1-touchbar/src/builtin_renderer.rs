//! Production built-in renderer for the first private Touch Bar cutover.

use std::collections::BTreeMap;
use std::fmt;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use t1_platform::diagnostics::{Component, Outcome, Record, Stage, emit};
use t1_platform::frame_memfd::RendererFrame;
use t1_platform::seqpacket::{self, SeqPacketClient, SeqPacketError};
use t1_touchbar_hw::digitizer::DisplayDimensions;
use t1_touchbar_hw::packet::MAX_PACKET_LENGTH;
use t1_touchbar_hw::wire::{
    self, AncillaryMetadata, ClientMessage, Envelope, ErrorCode, FeatureBits, Hello, HelloAck,
    InputContact, KeyCode, RegisterBuffer, ServiceMessage, StepDirection as WireStepDirection,
    SubmitFrame, TapKeys, WireInputFrame,
};

use crate::desktop_provider::{
    IdleLevel,
    DesktopAction, DesktopCapabilities, DesktopProvider, DesktopState, OutputKind,
};
use crate::framebuffer::Xrgb8888Frame;
use crate::gesture::{DisplayContact, GestureEngine, GestureSettings};
use crate::overlay_state::{OverlayState, OverlayWatcher};
use crate::player::PlayerOp;
use crate::stock_art::AppIcon;
use crate::stock_slice::{
    AUDIO_OPEN,
    AudioOutput, clipboard_max_scroll, FunctionKey, Page, StepDirection, StockAction, StockBar, StockCapabilities,
    StockLevels,
};
use crate::system_info::{SystemInfo, SystemSampler};
use crate::touch_id_overlay::TouchIdOverlay;

const BUFFER_ID: u32 = 1;
const FIRST_FRAME_ID: u64 = 1;
const MAX_PENDING_REQUESTS: usize = 64;
const SEND_ATTEMPTS: usize = 64;
const SEND_RETRY_DELAY: Duration = Duration::from_millis(2);
const RECEIVE_RETRY_DELAY: Duration = Duration::from_millis(5);
/// With nothing animating, the loop sleeps on the socket this long at most:
/// touches and acks still wake it at once; provider and overlay polls lag ≤ 100 ms.
const IDLE_RECEIVE_WAIT: Duration = Duration::from_millis(100);
/// Weather animation: played this long (touch on the forecast, new weather, panel
/// waking up), one drawn step every `WEATHER_FRAME` (25 frames/s), still otherwise.
const WEATHER_ANIMATION: Duration = Duration::from_secs(5);
const WEATHER_FRAME: u32 = 40;
const INITIAL_RECONNECT_DELAY: Duration = Duration::from_millis(50);
const MAX_RECONNECT_DELAY: Duration = Duration::from_secs(2);
const VOLUME_STEP_PERCENT: u8 = 6;
/// One of the 16 hardware brightness steps, for the optimistic gauge.
const BRIGHTNESS_STEP_PERCENT: u8 = 6;
/// After a local change, provider polls (up to 1 s stale) cannot roll levels back.
const LOCAL_LEVEL_GRACE: Duration = Duration::from_millis(1_200);
const GAUGE_EASE_INTERVAL: Duration = Duration::from_millis(16);
const HOLD_REPEAT_DELAY: Duration = Duration::from_millis(350);
/// Same tap again within this delay = a bounce of the digitizer, not a new press.
const TAP_BOUNCE: Duration = Duration::from_millis(400);
/// A frame not released by the hardware service after this long is reported.
const FRAME_STALL: Duration = Duration::from_secs(2);
/// The agenda opens on a double tap: a second tap within this window of the first one.
/// Closer than [`DOUBLE_TAP_MIN`] it is a digitizer bounce of the same finger.
const DOUBLE_TAP_MAX: Duration = Duration::from_millis(500);
const DOUBLE_TAP_MIN: Duration = Duration::from_millis(100);
const HOLD_REPEAT_INTERVAL: Duration = Duration::from_millis(90);
/// Long press on the main-bar Plexamp reading: the system page (its tap opens Plexamp).
const LONG_PRESS: Duration = Duration::from_millis(500);
const OVERLAY_FADE_DURATION: Duration = Duration::from_millis(150);
const ENROLLMENT_PROGRESS_DURATION: Duration = Duration::from_millis(220);
/// Volume, lights and power pages go back to the main page after this idle time.
/// Minutes of a timer started with a tap.
const TIMER_DEFAULT_MINUTES: u8 = 25;
/// How long a finished timer blinks.
const TIMER_RING: Duration = Duration::from_secs(45);
/// The alarm flips red/white this often.
const TIMER_ALARM_STEP_MS: u128 = 250;
const TOOLS_PAGE_TIMEOUT: Duration = Duration::from_secs(20);
const PAGE_TIMEOUT: Duration = Duration::from_secs(6);
/// The system monitor stays longer: it is read, not operated.
const SYSTEM_PAGE_TIMEOUT: Duration = Duration::from_secs(30);
/// Wifi, IP and VPN are re-read this often while a system page is open.
const NET_POLL_INTERVAL: Duration = Duration::from_secs(4);
/// The notification file is read twice a second; a banner stays up for ten seconds, flashing during the first three.
const NOTIFICATION_POLL: Duration = Duration::from_millis(500);
const NOTIFICATION_SHOWN: Duration = Duration::from_secs(10);
/// The banner flashes (bright/dark every 350 ms) this long after it appears, then keeps a steady accent.
const NOTIFICATION_FLASH: Duration = Duration::from_millis(3_150);
const NOTIFICATION_FLASH_STEP_MS: u128 = 350;
/// A VPN switch takes a moment: the next read waits for it.
const VPN_SWITCH_SETTLE: Duration = Duration::from_secs(3);
/// The launcher page goes back to the main page when no application was picked.
const APPS_TIMEOUT: Duration = Duration::from_secs(10);
/// Clipboard page opened by a text selection (or by hand) closes after this.
const CLIPBOARD_PAGE_TIMEOUT: Duration = Duration::from_secs(8);
/// The Plexamp page stays a while (it is watched); its options and queue less.
const PLAYER_PAGE_TIMEOUT: Duration = Duration::from_secs(30);
/// Plexamp polled this often while one of its pages is shown.
const PLAYER_POLL_INTERVAL: Duration = Duration::from_secs(1);
/// On the main bar (cover, title and progress of the meter), less often.
const PLAYER_MAIN_POLL_INTERVAL: Duration = Duration::from_secs(3);
/// After a command, the next poll comes sooner (Plexamp answers in ~0.3 s).
const PLAYER_COMMAND_POLL: Duration = Duration::from_millis(450);
/// Selection changes this soon after a copy-back are ignored (clipboard/selection sync).
/// Unfolding (and folding) of the main-page volume.
const AUDIO_ANIMATION: Duration = Duration::from_millis(180);
/// The unfolded volume folds back once left untouched this long.
const AUDIO_OPEN_TIMEOUT: Duration = Duration::from_secs(4);
const CLIPBOARD_COPY_QUIET: Duration = Duration::from_secs(2);
/// Below this movement (display pixels) a touch on the clipboard strip is a tap.
const CLIPBOARD_TAP_SLOP: f64 = 30.0;
/// System readings: every second on the system page, every two on the main page.
const SYSTEM_PAGE_INTERVAL: Duration = Duration::from_secs(1);
const SYSTEM_METER_INTERVAL: Duration = Duration::from_secs(2);
/// Battery re-read at most this often: on the T1 each ACPI refresh costs ~160
/// embedded-controller interrupts (2 s sampling kept 80 interrupts/s going).
const BATTERY_INTERVAL: Duration = Duration::from_secs(30);
/// Keyboard level restored by the backlight toggle when none was seen yet.
const DEFAULT_KEYBOARD_LEVEL: u8 = 50;

/// Static, redaction-safe failure from one hardware-service connection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BuiltinRendererError {
    ConnectionUnavailable,
    Transport,
    Protocol,
    Negotiation,
    Frame,
    Gesture,
    ServiceRejected,
}

impl fmt::Display for BuiltinRendererError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::ConnectionUnavailable => "Touch Bar hardware service is unavailable",
            Self::Transport => "Touch Bar hardware connection was lost",
            Self::Protocol => "Touch Bar hardware protocol failed",
            Self::Negotiation => "Touch Bar display negotiation failed",
            Self::Frame => "Touch Bar frame setup failed",
            Self::Gesture => "Touch Bar input sequence failed",
            Self::ServiceRejected => "Touch Bar hardware request was rejected",
        })
    }
}

impl std::error::Error for BuiltinRendererError {}

/// Runs the built-in renderer and reconnects forever with capped backoff.
pub fn run_forever(provider_path: Option<&Path>) {
    // T1BRIDGE_NATIVE_STATUS=0 brings back the script's `status` every second.
    let native = std::env::var_os("T1BRIDGE_NATIVE_STATUS").is_none_or(|value| value != "0");
    let provider = provider_path.and_then(|path| DesktopProvider::start_with(path, native));
    let mut delay = INITIAL_RECONNECT_DELAY;
    loop {
        if let Err(error) = t1_platform::diagnostics::observe(
            t1_platform::diagnostics::Component::Renderer,
            t1_platform::diagnostics::Stage::RendererConnect,
            || run_once(provider.as_ref()),
        ) {
            eprintln!("t1-touchbar: {error}; reconnecting");
        }
        thread::sleep(delay);
        delay = next_reconnect_delay(delay);
    }
}

fn next_reconnect_delay(delay: Duration) -> Duration {
    delay.saturating_mul(2).min(MAX_RECONNECT_DELAY)
}

fn run_once(provider: Option<&DesktopProvider>) -> Result<(), BuiltinRendererError> {
    let NegotiatedConnection {
        mut connection,
        request_ids,
        ack,
        features,
    } = negotiate_default_features()?;
    let dimensions = DisplayDimensions::new(ack.width, ack.height)
        .map_err(|_| BuiltinRendererError::Negotiation)?;
    let mut session = RendererSession::new(
        dimensions,
        request_ids,
        stock_capabilities(features, ack.minor),
    )?;
    session.register(&connection)?;
    let overlay_watcher = OverlayWatcher::start();
    let clock = Instant::now();

    loop {
        session.advance(clock.elapsed(), &connection, provider)?;
        if let Some(state) = provider.and_then(DesktopProvider::take_latest) {
            session.set_desktop_state(state)?;
            session.submit_if_ready(&connection)?;
        }
        if let Some(observation) = overlay_watcher.take_latest() {
            let overlay = observation.overlay();
            session.set_overlay(
                overlay.map(|overlay| overlay.state),
                overlay.and_then(|overlay| overlay.enrollment_progress),
            );
            session.submit_if_ready(&connection)?;
        }
        if let Some(envelope) = connection.try_receive_service(Some(dimensions))? {
            session.handle_with_provider(envelope, &connection, provider)?;
        } else {
            let wait = if session.needs_frequent_ticks() {
                RECEIVE_RETRY_DELAY
            } else {
                IDLE_RECEIVE_WAIT
            };
            // a poll failure falls back to the old fixed nap instead of spinning
            if connection.client().wait_readable(wait).is_err() {
                thread::sleep(RECEIVE_RETRY_DELAY);
            }
        }
    }
}

struct HardwareConnection {
    descriptor: OwnedFd,
    receive_buffer: Vec<u8>,
}

impl HardwareConnection {
    fn new(descriptor: OwnedFd) -> Self {
        Self {
            descriptor,
            receive_buffer: vec![0; MAX_PACKET_LENGTH],
        }
    }

    fn client(&self) -> SeqPacketClient<'_> {
        SeqPacketClient::new(self.descriptor.as_fd())
    }

    fn send_request(
        &self,
        envelope: &Envelope<ClientMessage>,
        dimensions: Option<DisplayDimensions>,
        descriptor: Option<BorrowedFd<'_>>,
    ) -> Result<(), BuiltinRendererError> {
        let packet = wire::encode_client(envelope, dimensions)
            .map_err(|_| BuiltinRendererError::Protocol)?;
        for _ in 0..SEND_ATTEMPTS {
            match self.client().send_with_fd(&packet, descriptor) {
                Ok(()) => return Ok(()),
                Err(SeqPacketError::WouldBlock | SeqPacketError::Interrupted) => {
                    thread::sleep(SEND_RETRY_DELAY);
                }
                Err(_) => return Err(BuiltinRendererError::Transport),
            }
        }
        Err(BuiltinRendererError::Transport)
    }

    fn receive_service(
        &mut self,
        dimensions: Option<DisplayDimensions>,
    ) -> Result<Envelope<ServiceMessage>, BuiltinRendererError> {
        loop {
            let client = SeqPacketClient::new(self.descriptor.as_fd());
            match client.receive(&mut self.receive_buffer) {
                Ok(length) => {
                    return wire::decode_service(
                        &self.receive_buffer[..length],
                        AncillaryMetadata::default(),
                        dimensions,
                    )
                    .map_err(|_| BuiltinRendererError::Protocol);
                }
                Err(SeqPacketError::WouldBlock | SeqPacketError::Interrupted) => {
                    thread::sleep(RECEIVE_RETRY_DELAY);
                }
                Err(_) => return Err(BuiltinRendererError::Transport),
            }
        }
    }

    fn try_receive_service(
        &mut self,
        dimensions: Option<DisplayDimensions>,
    ) -> Result<Option<Envelope<ServiceMessage>>, BuiltinRendererError> {
        let client = SeqPacketClient::new(self.descriptor.as_fd());
        match client.receive(&mut self.receive_buffer) {
            Ok(length) => wire::decode_service(
                &self.receive_buffer[..length],
                AncillaryMetadata::default(),
                dimensions,
            )
            .map(Some)
            .map_err(|_| BuiltinRendererError::Protocol),
            Err(SeqPacketError::WouldBlock | SeqPacketError::Interrupted) => Ok(None),
            Err(_) => Err(BuiltinRendererError::Transport),
        }
    }
}

struct NegotiatedConnection {
    connection: HardwareConnection,
    request_ids: RequestIds,
    ack: HelloAck,
    features: FeatureBits,
}

enum HelloOutcome {
    Accepted(NegotiatedConnection),
    Unsupported,
}

fn negotiate_default_features() -> Result<NegotiatedConnection, BuiltinRendererError> {
    negotiate_default_features_with(|features| {
        Ok(match connect_and_hello(features)? {
            HelloOutcome::Accepted(connection) => Some(connection),
            HelloOutcome::Unsupported => None,
        })
    })?
    .ok_or(BuiltinRendererError::Negotiation)
}

fn negotiate_default_features_with<Connection, Error>(
    mut connect: impl FnMut(FeatureBits) -> Result<Option<Connection>, Error>,
) -> Result<Option<Connection>, Error> {
    let base = FeatureBits::INITIAL_SERVICE | FeatureBits::TOUCH_ID_CANCELLATION;
    let optional = FeatureBits::DISPLAY_BRIGHTNESS | FeatureBits::KEYBOARD_BACKLIGHT;
    if let Some(connection) = connect(base | optional)? {
        return Ok(Some(connection));
    }

    let mut supported = base;
    for feature in [
        FeatureBits::DISPLAY_BRIGHTNESS,
        FeatureBits::KEYBOARD_BACKLIGHT,
    ] {
        if connect(base | feature)?.is_some() {
            supported = supported | feature;
        }
    }
    connect(supported)
}

fn connect_and_hello(features: FeatureBits) -> Result<HelloOutcome, BuiltinRendererError> {
    let descriptor =
        seqpacket::connect_touchbar().map_err(|_| BuiltinRendererError::ConnectionUnavailable)?;
    let mut connection = HardwareConnection::new(descriptor);
    let mut request_ids = RequestIds::new();
    let request_id = request_ids.next(&BTreeMap::new())?;
    connection.send_request(
        &Envelope {
            request_id,
            message: ClientMessage::Hello(Hello {
                minor: wire::PROTOCOL_MINOR,
                required_features: features,
            }),
        },
        None,
        None,
    )?;
    let response = connection.receive_service(None)?;
    if response.request_id != request_id {
        return Err(BuiltinRendererError::Protocol);
    }
    match response.message {
        ServiceMessage::HelloAck(ack) => Ok(HelloOutcome::Accepted(NegotiatedConnection {
            connection,
            request_ids,
            ack,
            features,
        })),
        ServiceMessage::Error(ErrorCode::UnsupportedFeature) => Ok(HelloOutcome::Unsupported),
        ServiceMessage::Error(_) => Err(BuiltinRendererError::ServiceRejected),
        _ => Err(BuiltinRendererError::Protocol),
    }
}

fn stock_capabilities(features: FeatureBits, protocol_minor: u16) -> StockCapabilities {
    let mut capabilities = StockCapabilities::default();
    if protocol_minor >= 1 && features.contains(FeatureBits::DISPLAY_BRIGHTNESS) {
        capabilities = capabilities | StockCapabilities::DISPLAY_BRIGHTNESS;
    }
    if protocol_minor >= 1 && features.contains(FeatureBits::KEYBOARD_BACKLIGHT) {
        capabilities = capabilities | StockCapabilities::KEYBOARD_BACKLIGHT;
    }
    capabilities
}

fn desktop_stock_capabilities(state: DesktopState) -> StockCapabilities {
    let mut capabilities = StockCapabilities::default();
    if state.capabilities.contains(DesktopCapabilities::AUDIO) {
        capabilities = capabilities | StockCapabilities::AUDIO;
    }
    if state.capabilities.contains(DesktopCapabilities::MEDIA) {
        capabilities = capabilities | StockCapabilities::MEDIA;
    }
    if state.effects.is_none() {
        capabilities = capabilities | StockCapabilities::NO_EFFECTS;
    }
    if state.auto_brightness.is_none() {
        capabilities = capabilities | StockCapabilities::NO_AUTO_BRIGHTNESS;
    }
    if state.full_charge.is_some() {
        capabilities = capabilities | StockCapabilities::FULL_CHARGE;
    }
    if state.theme.is_some() {
        capabilities = capabilities | StockCapabilities::THEME;
    }
    if state.no_camera_switch {
        capabilities = capabilities | StockCapabilities::NO_CAMERA_SWITCH;
    }
    capabilities
}

const fn is_player_page(page: Page) -> bool {
    matches!(page, Page::Player | Page::PlayerMenu | Page::PlayerQueue)
}

fn dispatch_desktop(provider: Option<&DesktopProvider>, action: DesktopAction) {
    if let Some(provider) = provider {
        let _ = provider.dispatch(action);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PendingRequest {
    Register,
    Submit { frame_id: u64 },
    TapKeys,
    CancelTouchId,
    HardwareAction(Option<DesktopAction>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct InFlightFrame {
    frame_id: u64,
    acknowledged: bool,
}

struct RendererSession {
    dimensions: DisplayDimensions,
    stride: u32,
    byte_length: u64,
    stock: StockBar,
    hardware_capabilities: StockCapabilities,
    desktop_state: DesktopState,
    pending_desktop_state: Option<DesktopState>,
    display_off: bool,
    levels: StockLevels,
    shown_levels: StockLevels,
    levels_grace_until: Duration,
    gauge_last_update: Duration,
    track: Option<TrackClock>,
    apps: Vec<AppIcon>,
    /// Last interaction on a secondary page (auto-close).
    page_touched_at: Duration,
    system: SystemInfo,
    sampler: Option<SystemSampler>,
    system_sampled_at: Option<Duration>,
    keyboard_restore: u8,
    /// Start of the current call (an application recording from the microphone).
    call_started_at: Option<Duration>,
    /// Timer: minutes it starts with, end instant while it runs, end of the blinking.
    timer_minutes: u8,
    timer_ends_at: Option<Duration>,
    timer_ring_until: Option<Duration>,
    timer_shown: Option<u32>,
    /// Call page closed by the user: not reopened until the call ends.
    call_dismissed: bool,
    /// Last selection marker seen (`None` until the first desktop state).
    selection_seen: Option<u64>,
    /// The clipboard history must be read again (page opened, new selection).
    clipboard_refresh: bool,
    clipboard_copied_at: Option<Duration>,
    /// Next Plexamp poll (`None` = now) and the moment the shown state arrived.
    player_poll_at: Option<Duration>,
    /// Next `net-state` read while a system page is open.
    net_poll_at: Option<Duration>,
    /// Latest notification read, the sequence number already shown (or skipped at
    /// start-up) and when its banner ends.
    notification: Option<crate::notification::Notification>,
    notification_seen: Option<u64>,
    notification_until: Option<Duration>,
    notification_poll_at: Option<Duration>,
    player_received_at: Duration,
    call_shown_seconds: u32,
    /// Main-page volume: animation start value, target and start time, last touch.
    audio_from: u16,
    audio_target: u16,
    audio_animated_at: Duration,
    audio_touched_at: Duration,
    touch_context: Option<TouchIdContext>,
    touch_misses: u8,
    touch_attempt_start: Duration,
    touch_timer_px: u32,
    touch_id: TouchIdOverlay,
    overlay_state: Option<OverlayState>,
    overlay_visual_state: Option<OverlayState>,
    overlay_opacity: u8,
    overlay_start_opacity: u8,
    overlay_target_opacity: u8,
    overlay_last_update: Duration,
    enrollment_progress: Option<u8>,
    enrollment_progress_start: u16,
    enrollment_progress_visual: u16,
    enrollment_progress_target: u16,
    enrollment_progress_last_update: Duration,
    now: Duration,
    input: InputInterpreter,
    frame: RendererFrame,
    /// Pixels of the last frame handed to the service (empty: next one is full).
    presented: Vec<u8>,
    registered: bool,
    dirty: bool,
    /// Last look at the touch debug flag file.
    touch_debug_checked_at: Option<Duration>,
    /// Last battery reading (see [`BATTERY_INTERVAL`]).
    battery_sampled_at: Option<Duration>,
    /// `t1-agenda` file (next appointment, weather) for the main page.
    agenda: crate::agenda::AgendaReader,
    /// Desktop inactivity level from the last desktop state.
    desktop_idle: IdleLevel,
    /// Last contact on the bar; `None` until the first tick (counts as now).
    touched_at: Option<Duration>,
    /// Panel level applied: dimmed after a minute, dark after three.
    panel: IdleLevel,
    /// Start of the weather animation under way.
    weather_animation: Option<Duration>,
    in_flight: Option<InFlightFrame>,
    /// When the frame in flight was sent, and whether its stall was reported.
    in_flight_since: Option<Duration>,
    stall_reported: bool,
    next_frame_id: u64,
    request_ids: RequestIds,
    pending: BTreeMap<u32, PendingRequest>,
}

impl RendererSession {
    fn new(
        dimensions: DisplayDimensions,
        request_ids: RequestIds,
        capabilities: StockCapabilities,
    ) -> Result<Self, BuiltinRendererError> {
        let stride = dimensions
            .width()
            .checked_mul(4)
            .ok_or(BuiltinRendererError::Negotiation)?;
        let byte_length = u64::from(stride)
            .checked_mul(u64::from(dimensions.height()))
            .ok_or(BuiltinRendererError::Negotiation)?;
        let frame = RendererFrame::new(byte_length).map_err(|_| BuiltinRendererError::Frame)?;
        let touch_id = TouchIdOverlay::new(dimensions.width(), dimensions.height());
        let stock = StockBar::new(dimensions.width(), dimensions.height(), capabilities)
            .map_err(|_| BuiltinRendererError::Negotiation)?;
        let input = InputInterpreter::new(dimensions, stock)?;
        Ok(Self {
            dimensions,
            stride,
            byte_length,
            stock,
            hardware_capabilities: capabilities,
            desktop_state: DesktopState::default(),
            pending_desktop_state: None,
            display_off: false,
            levels: StockLevels::default(),
            shown_levels: StockLevels::default(),
            levels_grace_until: Duration::ZERO,
            gauge_last_update: Duration::ZERO,
            track: None,
            apps: Vec::new(),
            page_touched_at: Duration::ZERO,
            system: SystemInfo::default(),
            sampler: None,
            system_sampled_at: None,
            keyboard_restore: DEFAULT_KEYBOARD_LEVEL,
            call_started_at: None,
            timer_minutes: TIMER_DEFAULT_MINUTES,
            timer_ends_at: None,
            timer_ring_until: None,
            timer_shown: None,
            call_dismissed: false,
            selection_seen: None,
            clipboard_refresh: false,
            clipboard_copied_at: None,
            player_poll_at: None,
            net_poll_at: None,
            notification: None,
            notification_seen: None,
            notification_until: None,
            notification_poll_at: None,
            player_received_at: Duration::ZERO,
            call_shown_seconds: 0,
            audio_from: 0,
            audio_target: 0,
            audio_animated_at: Duration::ZERO,
            audio_touched_at: Duration::ZERO,
            touch_context: None,
            touch_misses: 0,
            touch_attempt_start: Duration::ZERO,
            touch_timer_px: 0,
            touch_id,
            overlay_state: None,
            overlay_visual_state: None,
            overlay_opacity: 0,
            overlay_start_opacity: 0,
            overlay_target_opacity: 0,
            overlay_last_update: Duration::ZERO,
            enrollment_progress: None,
            enrollment_progress_start: 0,
            enrollment_progress_visual: 0,
            enrollment_progress_target: 0,
            enrollment_progress_last_update: Duration::ZERO,
            now: Duration::ZERO,
            input,
            frame,
            registered: false,
            presented: Vec::new(),
            dirty: true,
            touch_debug_checked_at: None,
            battery_sampled_at: None,
            agenda: crate::agenda::AgendaReader::new(),
            desktop_idle: IdleLevel::Active,
            touched_at: None,
            panel: IdleLevel::Active,
            weather_animation: None,
            in_flight: None,
            in_flight_since: None,
            stall_reported: false,
            next_frame_id: FIRST_FRAME_ID,
            request_ids,
            pending: BTreeMap::new(),
        })
    }

    fn register(&mut self, connection: &HardwareConnection) -> Result<(), BuiltinRendererError> {
        let request_id = self.allocate_request(PendingRequest::Register)?;
        let message = Envelope {
            request_id,
            message: ClientMessage::RegisterBuffer(RegisterBuffer {
                buffer_id: BUFFER_ID,
                stride: self.stride,
                byte_length: self.byte_length,
            }),
        };
        if let Err(error) = connection.send_request(
            &message,
            Some(self.dimensions),
            Some(self.frame.descriptor()),
        ) {
            self.pending.remove(&request_id);
            return Err(error);
        }
        Ok(())
    }

    #[cfg(test)]
    fn handle(
        &mut self,
        envelope: Envelope<ServiceMessage>,
        connection: &HardwareConnection,
    ) -> Result<(), BuiltinRendererError> {
        self.handle_with_provider(envelope, connection, None)
    }

    fn handle_with_provider(
        &mut self,
        envelope: Envelope<ServiceMessage>,
        connection: &HardwareConnection,
        provider: Option<&DesktopProvider>,
    ) -> Result<(), BuiltinRendererError> {
        match envelope.message {
            ServiceMessage::Ack => self.handle_ack(envelope.request_id, connection, provider),
            ServiceMessage::Error(code) => self.handle_error(envelope.request_id, code, connection),
            ServiceMessage::FrameReleased(release) => {
                if envelope.request_id != 0 || release.buffer_id != BUFFER_ID {
                    return Err(BuiltinRendererError::Protocol);
                }
                let Some(in_flight) = self.in_flight else {
                    return Err(BuiltinRendererError::Protocol);
                };
                if !in_flight.acknowledged || release.frame_id != in_flight.frame_id {
                    return Err(BuiltinRendererError::Protocol);
                }
                self.in_flight = None;
                if let Some(since) = self.in_flight_since.take() {
                    let waited = self.now.saturating_sub(since);
                    if waited >= FRAME_STALL || self.stall_reported {
                        eprintln!(
                            "t1-touch: image {} libérée après {} ms",
                            release.frame_id,
                            waited.as_millis()
                        );
                    }
                }
                self.stall_reported = false;
                self.submit_if_ready(connection)
            }
            ServiceMessage::InputFrame(frame) => {
                if envelope.request_id != 0 {
                    return Err(BuiltinRendererError::Protocol);
                }
                let outcome = self.observe_input(frame)?;
                self.dirty |= outcome.redraw;
                if !self.input.is_idle() || !outcome.actions.is_empty() {
                    self.page_touched_at = self.now;
                }
                let acted = !outcome.actions.is_empty();
                for action in outcome.actions {
                    self.dispatch(action, connection, provider)?;
                }
                if outcome.cancel_touch_id {
                    self.send_cancel_touch_id(connection)?;
                }
                self.apply_pending_desktop_state()?;
                let sent_before = self.next_frame_id;
                self.submit_if_ready(connection)?;
                if acted && self.input.debug {
                    eprintln!(
                        "t1-touch:   après l'action : page={:?}, applis ouvertes={}, image envoyée={}, \
                         à redessiner={}, image en attente={:?} depuis {:?} ms, panneau={:?}, écran éteint={}",
                        self.stock.page(),
                        self.stock.apps_open(),
                        self.next_frame_id != sent_before,
                        self.dirty,
                        self.in_flight,
                        self.in_flight_since.map(|at| self.now.saturating_sub(at).as_millis()),
                        self.panel,
                        self.display_off,
                    );
                }
                Ok(())
            }
            ServiceMessage::HelloAck(_) => Err(BuiltinRendererError::Protocol),
        }
    }

    fn handle_ack(
        &mut self,
        request_id: u32,
        connection: &HardwareConnection,
        provider: Option<&DesktopProvider>,
    ) -> Result<(), BuiltinRendererError> {
        let pending = self
            .pending
            .remove(&request_id)
            .ok_or(BuiltinRendererError::Protocol)?;
        match pending {
            PendingRequest::Register if !self.registered => {
                self.registered = true;
                self.presented.clear();
                self.submit_if_ready(connection)
            }
            PendingRequest::Submit { frame_id } => {
                let Some(in_flight) = self.in_flight.as_mut() else {
                    return Err(BuiltinRendererError::Protocol);
                };
                if in_flight.frame_id != frame_id || in_flight.acknowledged {
                    return Err(BuiltinRendererError::Protocol);
                }
                in_flight.acknowledged = true;
                Ok(())
            }
            PendingRequest::HardwareAction(feedback) => {
                if let Some(feedback) = feedback {
                    dispatch_desktop(provider, feedback);
                }
                Ok(())
            }
            PendingRequest::CancelTouchId => {
                emit(Record::new(
                    Component::Renderer,
                    Stage::TouchIdCancel,
                    Outcome::Ok,
                    None,
                ));
                Ok(())
            }
            PendingRequest::TapKeys => Ok(()),
            PendingRequest::Register => Err(BuiltinRendererError::Protocol),
        }
    }

    fn handle_error(
        &mut self,
        request_id: u32,
        _code: ErrorCode,
        _connection: &HardwareConnection,
    ) -> Result<(), BuiltinRendererError> {
        let pending = self
            .pending
            .remove(&request_id)
            .ok_or(BuiltinRendererError::Protocol)?;
        if matches!(pending, PendingRequest::CancelTouchId) {
            emit(Record::new(
                Component::Renderer,
                Stage::TouchIdCancel,
                Outcome::Error,
                None,
            ));
        }
        match pending {
            PendingRequest::TapKeys
            | PendingRequest::CancelTouchId
            | PendingRequest::HardwareAction(_) => {
                eprintln!("t1-touchbar: typed action was rejected");
                Ok(())
            }
            PendingRequest::Register | PendingRequest::Submit { .. } => {
                Err(BuiltinRendererError::ServiceRejected)
            }
        }
    }

    /// Feeds one hardware input frame through the interpreter.
    ///
    /// While the desktop display is off the panel is dark, so contacts are
    /// dropped before interpretation: nothing is pressed, repeated, tapped, or
    /// used to cancel Touch ID. Fn state is still tracked so the row is right
    /// when the display returns. Suppressed touches must end before a fresh
    /// gesture can begin on the restored display.
    fn observe_input(
        &mut self,
        mut frame: WireInputFrame,
    ) -> Result<InputOutcome, BuiltinRendererError> {
        let touching = frame.contacts.iter().any(|contact| contact.tip);
        // a dark (idle) panel wakes on the first contact, which presses nothing
        if self.display_off || self.panel == IdleLevel::Off || self.input.wait_for_touch_release {
            self.input.wait_for_touch_release = touching;
            frame.contacts.clear();
        }
        if touching {
            self.touched_at = Some(self.now);
            self.advance_idle(self.now);
        }
        self.input.ingest_at(&frame, self.overlay_state, self.now)
    }

    fn send_keys(
        &mut self,
        keys: &[KeyCode],
        connection: &HardwareConnection,
    ) -> Result<(), BuiltinRendererError> {
        for keys in keys.chunks(wire::MAX_KEYS) {
            let request_id = self.allocate_request(PendingRequest::TapKeys)?;
            let message = Envelope {
                request_id,
                message: ClientMessage::TapKeys(TapKeys {
                    keys: keys.to_vec(),
                }),
            };
            if let Err(error) = connection.send_request(&message, Some(self.dimensions), None) {
                self.pending.remove(&request_id);
                return Err(error);
            }
        }
        Ok(())
    }

    fn send_cancel_touch_id(
        &mut self,
        connection: &HardwareConnection,
    ) -> Result<(), BuiltinRendererError> {
        let request_id = self.allocate_request(PendingRequest::CancelTouchId)?;
        let message = cancellation_request(request_id);
        emit(Record::new(
            Component::Renderer,
            Stage::TouchIdCancel,
            Outcome::Begin,
            None,
        ));
        if let Err(error) = connection.send_request(&message, Some(self.dimensions), None) {
            emit(Record::new(
                Component::Renderer,
                Stage::TouchIdCancel,
                Outcome::Error,
                None,
            ));
            self.pending.remove(&request_id);
            return Err(error);
        }
        Ok(())
    }

    fn dispatch(
        &mut self,
        action: StockAction,
        connection: &HardwareConnection,
        provider: Option<&DesktopProvider>,
    ) -> Result<(), BuiltinRendererError> {
        if let Some(key) = action_key(action) {
            return self.send_keys(&[key], connection);
        }
        match action {
            StockAction::StepDisplayBrightness(direction) => {
                self.levels.display_brightness = step_level(
                    self.levels.display_brightness,
                    direction,
                    BRIGHTNESS_STEP_PERCENT,
                );
                self.hold_local_levels();
                let feedback = self
                    .desktop_state
                    .capabilities
                    .contains(DesktopCapabilities::LEVEL_FEEDBACK)
                    .then_some(DesktopAction::ShowDisplayBrightness);
                self.send_hardware_action(
                    ClientMessage::StepDisplayBrightness(wire_step(direction)),
                    feedback,
                    connection,
                )
            }
            StockAction::StepKeyboardBacklight(direction) => {
                self.levels.keyboard_backlight = step_level(
                    self.levels.keyboard_backlight,
                    direction,
                    BRIGHTNESS_STEP_PERCENT,
                );
                self.hold_local_levels();
                let feedback = self
                    .desktop_state
                    .capabilities
                    .contains(DesktopCapabilities::LEVEL_FEEDBACK)
                    .then_some(DesktopAction::ShowKeyboardBacklight);
                self.send_hardware_action(
                    ClientMessage::StepKeyboardBacklight(wire_step(direction)),
                    feedback,
                    connection,
                )
            }
            StockAction::ToggleMute => {
                self.levels.muted = !self.levels.muted;
                self.hold_local_levels();
                dispatch_desktop(provider, DesktopAction::ToggleMute);
                Ok(())
            }
            StockAction::StepVolume(direction) => {
                let current = self.levels.volume.unwrap_or(0);
                let value = match direction {
                    StepDirection::Down => current.saturating_sub(VOLUME_STEP_PERCENT),
                    StepDirection::Up => current.saturating_add(VOLUME_STEP_PERCENT).min(100),
                };
                self.levels.volume = Some(value);
                self.hold_local_levels();
                dispatch_desktop(provider, DesktopAction::SetVolume(value));
                Ok(())
            }
            StockAction::MediaPrevious => {
                dispatch_desktop(provider, DesktopAction::MediaPrevious);
                Ok(())
            }
            StockAction::MediaPlayPause => {
                self.levels.playing = self.levels.playing.map(|playing| !playing);
                self.hold_local_levels();
                dispatch_desktop(provider, DesktopAction::MediaPlayPause);
                Ok(())
            }
            StockAction::MediaNext => {
                dispatch_desktop(provider, DesktopAction::MediaNext);
                Ok(())
            }
            StockAction::OpenCalendar => {
                dispatch_desktop(provider, DesktopAction::OpenCalendar);
                Ok(())
            }
            StockAction::AnimateWeather => {
                self.start_weather_animation(self.now);
                Ok(())
            }
            StockAction::RefreshWeather => {
                self.start_weather_animation(self.now);
                dispatch_desktop(provider, DesktopAction::RefreshWeather);
                Ok(())
            }
            StockAction::ToggleApps => {
                let open = !self.stock.apps_open();
                if open {
                    self.apps = load_app_icons();
                }
                self.set_apps_page(open);
                Ok(())
            }
            StockAction::LaunchApp(index) => {
                dispatch_desktop(provider, DesktopAction::LaunchApp(index));
                self.set_apps_page(false);
                Ok(())
            }
            StockAction::OpenPage(page) => {
                if page == Page::Call {
                    self.call_dismissed = false;
                }
                if page == Page::Clipboard {
                    self.clipboard_refresh = true;
                }
                if is_player_page(page) && !is_player_page(self.stock.page()) {
                    self.player_poll_at = None;
                }
                self.set_page(page);
                Ok(())
            }
            StockAction::ExpandAudio => {
                self.animate_audio(AUDIO_OPEN);
                Ok(())
            }
            StockAction::TogglePower => {
                self.animate_audio(if self.audio_target == AUDIO_OPEN { 0 } else { AUDIO_OPEN });
                Ok(())
            }
            StockAction::ClosePage => {
                if self.stock.page() == Page::Call {
                    self.call_dismissed = true;
                }
                let back = match self.stock.page() {
                    Page::PlayerMenu | Page::PlayerQueue => Page::Player,
                    Page::Resources | Page::Network => Page::System,
                    _ => Page::Main,
                };
                self.set_page(back);
                Ok(())
            }
            StockAction::ToggleCamera => {
                self.levels.camera_blocked = !self.levels.camera_blocked;
                self.hold_local_levels();
                dispatch_desktop(provider, DesktopAction::ToggleCamera);
                Ok(())
            }
            StockAction::SetVolume(value) => {
                self.levels.volume = Some(value);
                self.shown_levels.volume = Some(value);
                self.hold_local_levels();
                dispatch_desktop(provider, DesktopAction::SetVolume(value));
                Ok(())
            }
            StockAction::SetDisplayBrightness(value) => {
                self.levels.display_brightness = Some(value);
                self.shown_levels.display_brightness = Some(value);
                self.hold_local_levels();
                dispatch_desktop(provider, DesktopAction::SetDisplayBrightness(value));
                Ok(())
            }
            StockAction::SetKeyboardBacklight(value) => {
                self.set_keyboard_level(value, provider);
                Ok(())
            }
            StockAction::ToggleKeyboardLight => {
                let level = match self.levels.keyboard_backlight {
                    Some(0) => self.keyboard_restore,
                    _ => 0,
                };
                self.set_keyboard_level(level, provider);
                Ok(())
            }
            StockAction::ToggleMic => {
                self.levels.mic_muted = self.levels.mic_muted.map(|muted| !muted);
                self.hold_local_levels();
                dispatch_desktop(provider, DesktopAction::ToggleMic);
                Ok(())
            }
            StockAction::CycleOutput => {
                dispatch_desktop(provider, DesktopAction::CycleOutput);
                Ok(())
            }
            StockAction::ToggleEffects => {
                self.levels.effects = self.levels.effects.map(|on| !on);
                self.hold_local_levels();
                dispatch_desktop(provider, DesktopAction::ToggleEffects);
                Ok(())
            }
            StockAction::ToggleAutoBrightness => {
                self.levels.auto_brightness = self.levels.auto_brightness.map(|on| !on);
                self.hold_local_levels();
                dispatch_desktop(provider, DesktopAction::ToggleAutoBrightness);
                Ok(())
            }
            StockAction::ToggleNightLight => {
                self.levels.night_light = !self.levels.night_light;
                self.hold_local_levels();
                dispatch_desktop(provider, DesktopAction::ToggleNightLight);
                Ok(())
            }
            StockAction::SetPowerProfile(profile) => {
                self.levels.power_profile = Some(profile);
                self.hold_local_levels();
                dispatch_desktop(provider, DesktopAction::SetPowerProfile(profile));
                Ok(())
            }
            StockAction::CopyClipboard(index) => {
                if usize::from(index) < self.system.clipboard.len() {
                    dispatch_desktop(provider, DesktopAction::CopyClipboard(index));
                    self.clipboard_copied_at = Some(self.now);
                    self.set_page(Page::Main);
                }
                Ok(())
            }
            StockAction::ToggleVpn => {
                if !self.system.net.vpn_name.is_empty() {
                    // shown at once; the reads that follow confirm it
                    self.system.net.vpn_active = !self.system.net.vpn_active;
                    self.dirty = true;
                    dispatch_desktop(provider, DesktopAction::ToggleVpn);
                    self.net_poll_at = Some(self.now + VPN_SWITCH_SETTLE);
                }
                Ok(())
            }
            StockAction::Screenshot => {
                dispatch_desktop(provider, DesktopAction::Screenshot);
                Ok(())
            }
            StockAction::NotificationOpen => {
                dispatch_desktop(provider, DesktopAction::OpenNotification);
                self.hide_notification();
                Ok(())
            }
            StockAction::Shortcut(number) => {
                dispatch_desktop(provider, DesktopAction::Shortcut(number));
                self.page_touched_at = self.now;
                Ok(())
            }
            StockAction::NotificationDismiss => {
                self.hide_notification();
                Ok(())
            }
            StockAction::ToggleRecording => {
                dispatch_desktop(provider, DesktopAction::ToggleRecording);
                Ok(())
            }
            StockAction::TimerToggle => {
                if self.timer_ends_at.is_some() || self.timer_ring_until.is_some() {
                    self.timer_ends_at = None;
                    self.timer_ring_until = None;
                } else {
                    let seconds = u64::from(self.timer_minutes) * 60;
                    self.timer_ends_at = Some(self.now + Duration::from_secs(seconds));
                }
                self.timer_shown = None;
                self.page_touched_at = self.now;
                self.dirty = true;
                Ok(())
            }
            StockAction::SetTimerMinutes(minutes) => {
                if self.timer_ends_at.is_none() {
                    self.timer_minutes = minutes.clamp(1, 180);
                    self.dirty = true;
                }
                self.page_touched_at = self.now;
                Ok(())
            }
            StockAction::ClipboardScroll(scroll) => {
                let scroll = scroll.min(clipboard_max_scroll(self.system.clipboard.len()));
                self.set_clip_scroll(scroll);
                self.page_touched_at = self.now;
                Ok(())
            }
            StockAction::SetTheme(theme) => {
                self.levels.theme = Some(theme);
                self.hold_local_levels();
                dispatch_desktop(provider, DesktopAction::SetTheme(theme));
                Ok(())
            }
            StockAction::ToggleFullCharge => {
                self.levels.full_charge = self.levels.full_charge.map(|on| !on);
                self.hold_local_levels();
                dispatch_desktop(provider, DesktopAction::ToggleFullCharge);
                Ok(())
            }
            StockAction::Player(op) => {
                self.player_command(op, provider);
                Ok(())
            }
            StockAction::PlayerScrub(permille) => {
                // follow the finger; polls wait until the seek is sent
                let player = &mut self.system.player;
                player.time_ms = player.duration_ms * u64::from(permille.min(1_000)) / 1_000;
                self.system.player_position_ms = player.time_ms;
                self.player_received_at = self.now;
                self.dirty = true;
                Ok(())
            }
            StockAction::PlayerJump(index) => {
                if let Some(entry) = self.system.player.queue.get(usize::from(index)) {
                    let id = entry.id;
                    self.player_command(PlayerOp::Jump(id), provider);
                    self.set_page(Page::Player);
                }
                Ok(())
            }
            StockAction::Escape | StockAction::Function(_) => unreachable!(),
        }
    }

    /// Sends a Plexamp command, shows its expected effect at once (the next
    /// polls confirm it) and polls again soon.
    fn player_command(&mut self, op: PlayerOp, provider: Option<&DesktopProvider>) {
        let player = &mut self.system.player;
        if !player.present {
            return;
        }
        let needs_server = matches!(op, PlayerOp::Love | PlayerOp::Radio | PlayerOp::Jump(_));
        if needs_server && !player.server {
            return;
        }
        match op {
            PlayerOp::PlayPause => {
                // freeze or restart the interpolated clock where it is
                player.time_ms = self.system.player_position_ms;
                player.playing = !player.playing;
                self.player_received_at = self.now;
            }
            PlayerOp::Love => player.loved = !player.loved,
            PlayerOp::Shuffle => player.shuffle = !player.shuffle,
            PlayerOp::Repeat => {
                player.repeat = match player.repeat {
                    crate::player::Repeat::Off => crate::player::Repeat::All,
                    crate::player::Repeat::All => crate::player::Repeat::One,
                    crate::player::Repeat::One => crate::player::Repeat::Off,
                };
            }
            PlayerOp::Seek(permille) => {
                player.time_ms = player.duration_ms * u64::from(permille.min(1_000)) / 1_000;
                self.system.player_position_ms = player.time_ms;
                self.player_received_at = self.now;
            }
            PlayerOp::Radio => self.set_page(Page::Player),
            PlayerOp::Next | PlayerOp::Previous | PlayerOp::Jump(_) => {}
        }
        dispatch_desktop(provider, DesktopAction::PlayerCommand(op));
        self.player_poll_at = Some(self.now + PLAYER_COMMAND_POLL);
        self.dirty = true;
    }

    /// While a Plexamp page is shown (every second), or the main-bar meter shows
    /// a playing track (every three): polls the state, takes the answers, and
    /// moves the shown position between two polls.
    fn advance_player(&mut self, now: Duration, provider: Option<&DesktopProvider>) {
        let page = self.stock.page();
        let main = page == Page::Main && !self.stock.apps_open() && self.stock.reading();
        if !(is_player_page(page) || main) || self.display_off || self.input.fn_pressed() {
            return;
        }
        if self.player_poll_at.is_none_or(|at| now >= at) {
            dispatch_desktop(provider, DesktopAction::PlayerState);
            let interval = if main { PLAYER_MAIN_POLL_INTERVAL } else { PLAYER_POLL_INTERVAL };
            self.player_poll_at = Some(now + interval);
        }
        if self.input.scrub.is_some() {
            return;
        }
        if let Some(info) = crate::player::take() {
            if info != self.system.player {
                self.system.player = info;
                self.dirty = true;
            }
            self.player_received_at = now;
        }
        let player = &self.system.player;
        let elapsed = if player.playing {
            u64::try_from(now.saturating_sub(self.player_received_at).as_millis()).unwrap_or(0)
        } else {
            0
        };
        let position = (player.time_ms + elapsed).min(player.duration_ms);
        // one redraw a second (time shown, gauge and waveform follow)
        if position / 1_000 != self.system.player_position_ms / 1_000 {
            self.dirty = true;
        }
        self.system.player_position_ms = position;
    }

    fn send_hardware_action(
        &mut self,
        action: ClientMessage,
        feedback: Option<DesktopAction>,
        connection: &HardwareConnection,
    ) -> Result<(), BuiltinRendererError> {
        let request_id = self.allocate_request(PendingRequest::HardwareAction(feedback))?;
        let message = Envelope {
            request_id,
            message: action,
        };
        if let Err(error) = connection.send_request(&message, Some(self.dimensions), None) {
            self.pending.remove(&request_id);
            return Err(error);
        }
        Ok(())
    }

    fn submit_if_ready(
        &mut self,
        connection: &HardwareConnection,
    ) -> Result<(), BuiltinRendererError> {
        if !self.registered || !self.dirty || self.in_flight.is_some() {
            return Ok(());
        }
        self.render()?;
        // Unchanged pixels (a sample that moves no pixel, an equal redraw) are
        // not sent: no copy to the panel, no USB transfer. A changed frame is
        // still sent whole: partial rectangles wedged the T2 panel (appletbdrm
        // USB timeouts -110 within two minutes, 26/11/2026).
        let Some(_changed) = frame_damage(
            &self.presented,
            self.frame.as_mut_slice(),
            self.stride,
            self.dimensions,
        ) else {
            self.dirty = false;
            return Ok(());
        };
        self.presented.clear();
        self.presented.extend_from_slice(self.frame.as_mut_slice());
        let frame_id = self.take_frame_id();
        let request_id = self.allocate_request(PendingRequest::Submit { frame_id })?;
        let message = Envelope {
            request_id,
            message: ClientMessage::SubmitFrame(SubmitFrame {
                buffer_id: BUFFER_ID,
                frame_id,
                damage: Vec::new(),
            }),
        };
        if let Err(error) = connection.send_request(&message, Some(self.dimensions), None) {
            self.pending.remove(&request_id);
            return Err(error);
        }
        self.in_flight = Some(InFlightFrame {
            frame_id,
            acknowledged: false,
        });
        self.in_flight_since = Some(self.now);
        self.dirty = false;
        Ok(())
    }

    fn render(&mut self) -> Result<(), BuiltinRendererError> {
        if self.display_off || self.panel == IdleLevel::Off {
            self.frame.as_mut_slice().fill(0);
            return Ok(());
        }
        let touch_view = (self.overlay_opacity > 0)
            .then(|| self.touch_view())
            .flatten();
        let call_seconds = self.call_seconds(self.now);
        let timer_remaining = self.timer_remaining(self.now);
        let timer_minutes = self.timer_minutes;
        let timer_ringing = self.timer_ring_until.is_some() && self.now.as_secs() % 2 == 0;
        let mut frame = Xrgb8888Frame::new(
            self.dimensions.width(),
            self.dimensions.height(),
            self.stride,
            self.frame.as_mut_slice(),
        )
        .map_err(|_| BuiltinRendererError::Frame)?;
        let fn_visible = self.input.fn_pressed() && self.overlay_visual_state.is_none();
        self.stock
            .render_page(
                &mut frame,
                fn_visible,
                StockLevels {
                    display_brightness: self.shown_levels.display_brightness,
                    keyboard_backlight: self.shown_levels.keyboard_backlight,
                    volume: self.shown_levels.volume,
                    call_seconds,
                    timer_remaining,
                    timer_minutes,
                    timer_ringing,
                    ..self.levels
                },
                self.input.pressed(),
                &self.apps,
                &self.system,
            )
            .map_err(|_| BuiltinRendererError::Frame)?;
        if self.overlay_opacity > 0 {
            let left = self.stock.escape_right();
            if left < self.dimensions.width() {
                frame
                    .blend_rectangle(
                        crate::framebuffer::Rectangle {
                            x: left,
                            y: 0,
                            width: self.dimensions.width() - left,
                            height: self.dimensions.height(),
                        },
                        crate::framebuffer::Rgb {
                            red: 0,
                            green: 0,
                            blue: 0,
                        },
                        self.overlay_opacity,
                    )
                    .map_err(|_| BuiltinRendererError::Frame)?;
            }
        }
        if let Some(view) = &touch_view {
            draw_touch_context(&mut frame, view).map_err(|_| BuiltinRendererError::Frame)?;
        }
        let rendered = self
            .touch_id
            .render_with_progress(
                &mut frame,
                self.overlay_visual_state,
                (self.overlay_visual_state == Some(OverlayState::Enrollment))
                    .then_some(self.enrollment_progress_visual),
                self.overlay_opacity,
            )
            .map_err(|_| BuiltinRendererError::Frame);
        if self.panel == IdleLevel::Dim {
            dim_frame(self.frame.as_mut_slice());
        }
        rendered
    }

    fn set_overlay(&mut self, state: Option<OverlayState>, progress: Option<u8>) {
        if self.overlay_state == state && self.enrollment_progress == progress {
            return;
        }
        let state_changed = self.overlay_state != state;
        if state_changed {
            self.track_touch_attempts(self.overlay_state, state);
        }
        self.overlay_state = state;
        self.enrollment_progress = progress;
        self.enrollment_progress_start = self.enrollment_progress_visual;
        self.enrollment_progress_target = u16::from(progress.unwrap_or(0)) * 10;
        self.enrollment_progress_last_update = self.now;
        if state_changed {
            emit(Record::new(
                Component::Renderer,
                Stage::Overlay,
                if state.is_some() {
                    Outcome::Begin
                } else {
                    Outcome::Ok
                },
                None,
            ));
            self.overlay_start_opacity = self.overlay_opacity;
            self.overlay_last_update = self.now;
            match state {
                Some(state) => {
                    self.input.cancel_repeat();
                    self.overlay_visual_state = Some(state);
                    self.overlay_target_opacity = u8::MAX;
                }
                None => self.overlay_target_opacity = 0,
            }
        }
        self.dirty = true;
    }

    fn advance(
        &mut self,
        now: Duration,
        connection: &HardwareConnection,
        provider: Option<&DesktopProvider>,
    ) -> Result<(), BuiltinRendererError> {
        self.now = now;
        self.advance_touch_debug(now);
        self.report_frame_stall(now);
        self.advance_idle(now);
        self.advance_timer(now);
        self.advance_overlay_fade(now);
        self.advance_enrollment_progress(now);
        self.advance_track(now);
        self.advance_touch_timer();
        self.advance_gauges(now);
        self.advance_page(now);
        self.advance_audio(now);
        self.advance_call(now);
        self.advance_clipboard(provider);
        self.advance_player(now, provider);
        self.advance_net(now, provider);
        self.advance_notification(now);
        self.advance_system(now);
        self.advance_weather_animation(now);
        if !self.display_off
            && let Some(page) = self.input.take_long_press(now)
        {
            self.set_page(page);
        }
        if !self.display_off
            && !self.input.wait_for_touch_release
            && let Some(action) = self.input.take_repeat(now)
        {
            self.dispatch(action, connection, provider)?;
        }
        self.submit_if_ready(connection)
    }

    /// Touch ID context: each `pam_fprintd` try is its own overlay session, so the
    /// miss count lives as long as the PAM request (same context timestamp).
    fn track_touch_attempts(&mut self, previous: Option<OverlayState>, next: Option<OverlayState>) {
        match next {
            Some(OverlayState::Authenticate | OverlayState::Approve) if previous.is_none() => {
                let context = load_touch_context();
                let same_request = matches!(
                    (&context, &self.touch_context),
                    (Some(new), Some(old)) if new.timestamp == old.timestamp
                );
                if !same_request {
                    self.touch_misses = 0;
                }
                self.touch_context = context;
                self.touch_attempt_start = self.now;
            }
            Some(OverlayState::Authenticate | OverlayState::Approve) => {
                self.touch_attempt_start = self.now;
            }
            Some(OverlayState::Retry) => {
                self.touch_misses = self.touch_misses.saturating_add(1);
                self.touch_attempt_start = self.now;
            }
            _ => {}
        }
    }

    /// Panel level from the desktop and bar inactivity: the most awake wins, and a
    /// Touch ID request always lights the panel. Redraws only on a change.
    fn advance_idle(&mut self, now: Duration) {
        let touched_at = *self.touched_at.get_or_insert(now);
        let level = if self.overlay_state.is_some() {
            IdleLevel::Active
        } else {
            self.desktop_idle.min(IdleLevel::after(now.saturating_sub(touched_at)))
        };
        if level != self.panel {
            if level == IdleLevel::Off {
                self.input.cancel_touches();
            }
            let waking = level == IdleLevel::Active;
            self.panel = level;
            self.dirty = true;
            if waking {
                self.start_weather_animation(now);
            }
        }
    }

    /// Plays the weather animation on the main page, when there is weather to show.
    fn start_weather_animation(&mut self, now: Duration) {
        let agenda = &self.system.agenda;
        if self.stock.page() == Page::Main && (agenda.weather.is_some() || !agenda.forecast.is_empty()) {
            self.weather_animation = Some(now);
        }
    }

    /// One animation step per `WEATHER_FRAME`; stops (one still frame) after
    /// `WEATHER_ANIMATION`, off the main page, or on a dimmed or dark panel.
    fn advance_weather_animation(&mut self, now: Duration) {
        let Some(start) = self.weather_animation else {
            return;
        };
        let elapsed = now.saturating_sub(start);
        let running = elapsed < WEATHER_ANIMATION
            && self.stock.page() == Page::Main
            && self.panel == IdleLevel::Active
            && !self.display_off;
        let step = running.then(|| {
            let ms = u32::try_from(elapsed.as_millis()).unwrap_or(u32::MAX);
            ms - ms % WEATHER_FRAME
        });
        if !running {
            self.weather_animation = None;
        }
        if self.system.agenda.animation_ms != step {
            self.system.agenda.animation_ms = step;
            self.dirty = true;
        }
    }

    /// Redraws only when the countdown bar loses a pixel.
    fn advance_touch_timer(&mut self) {
        if !matches!(
            self.overlay_visual_state,
            Some(OverlayState::Authenticate | OverlayState::Approve)
        ) {
            return;
        }
        let pixels = self.touch_timer_width(self.touch_panel().map_or(0, |panel| panel.width));
        if pixels != self.touch_timer_px {
            self.touch_timer_px = pixels;
            self.dirty = true;
        }
    }

    /// Free span between escape and the Touch ID indicator.
    fn touch_panel(&self) -> Option<crate::framebuffer::Rectangle> {
        let state = self.overlay_visual_state?;
        let indicator = self.touch_id.bounds(state)?;
        let left = self.stock.escape_right() + TOUCH_PANEL_MARGIN;
        let right = indicator.x.checked_sub(TOUCH_PANEL_MARGIN)?;
        (right > left + TOUCH_PANEL_MARGIN).then(|| crate::framebuffer::Rectangle {
            x: left,
            y: 0,
            width: right - left,
            height: self.dimensions.height(),
        })
    }

    fn touch_timer_width(&self, span: u32) -> u32 {
        let Some(context) = &self.touch_context else {
            return 0;
        };
        let total = context.timeout.as_millis().max(1);
        let left = context
            .timeout
            .saturating_sub(self.now.saturating_sub(self.touch_attempt_start))
            .as_millis();
        u32::try_from(u128::from(span) * left / total).unwrap_or(0)
    }

    /// Snapshot of what the Touch ID panel shows, taken before the frame is borrowed.
    fn touch_view(&self) -> Option<TouchView> {
        let context = self.touch_context.clone()?;
        let panel = self.touch_panel()?;
        let state = self.overlay_visual_state?;
        (state != OverlayState::Enrollment).then(|| TouchView {
            timer: self.touch_timer_width(panel.width),
            urgent: self.now.saturating_sub(self.touch_attempt_start) + Duration::from_secs(5)
                >= context.timeout,
            context,
            panel,
            state,
            misses: self.touch_misses,
            opacity: self.overlay_opacity,
        })
    }

    /// Moves the track progress with the local clock between provider polls.
    fn advance_track(&mut self, now: Duration) {
        let playing = self.levels.playing == Some(true);
        let progress = self.track.map(|track| track.permille(now, playing));
        if self.levels.progress != progress {
            self.levels.progress = progress;
            self.dirty = true;
        }
    }

    /// Eases displayed gauge levels toward their targets in a few frames.
    fn advance_gauges(&mut self, now: Duration) {
        if self.shown_levels == self.levels
            || now.saturating_sub(self.gauge_last_update) < GAUGE_EASE_INTERVAL
        {
            return;
        }
        self.gauge_last_update = now;
        self.shown_levels = StockLevels {
            display_brightness: ease_level(
                self.shown_levels.display_brightness,
                self.levels.display_brightness,
            ),
            keyboard_backlight: ease_level(
                self.shown_levels.keyboard_backlight,
                self.levels.keyboard_backlight,
            ),
            volume: ease_level(self.shown_levels.volume, self.levels.volume),
            ..self.levels
        };
        self.dirty = true;
    }

    fn hold_local_levels(&mut self) {
        self.levels_grace_until = self.now + LOCAL_LEVEL_GRACE;
        self.dirty = true;
    }

    fn advance_overlay_fade(&mut self, now: Duration) {
        if self.overlay_opacity == self.overlay_target_opacity {
            return;
        }
        let elapsed = now.saturating_sub(self.overlay_last_update);
        let duration_nanos = OVERLAY_FADE_DURATION.as_nanos().max(1);
        let progress = elapsed.as_nanos().min(duration_nanos);
        self.overlay_opacity = if self.overlay_target_opacity >= self.overlay_start_opacity {
            let span = self.overlay_target_opacity - self.overlay_start_opacity;
            self.overlay_start_opacity.saturating_add(
                u8::try_from(u128::from(span) * progress / duration_nanos).unwrap_or(span),
            )
        } else {
            let span = self.overlay_start_opacity - self.overlay_target_opacity;
            self.overlay_start_opacity.saturating_sub(
                u8::try_from(u128::from(span) * progress / duration_nanos).unwrap_or(span),
            )
        };
        if self.overlay_opacity == 0 && self.overlay_target_opacity == 0 {
            self.overlay_visual_state = None;
        }
        self.dirty = true;
    }

    fn advance_enrollment_progress(&mut self, now: Duration) {
        if self.enrollment_progress_visual == self.enrollment_progress_target {
            return;
        }
        let elapsed = now.saturating_sub(self.enrollment_progress_last_update);
        let duration_nanos = ENROLLMENT_PROGRESS_DURATION.as_nanos().max(1);
        let progress = elapsed.as_nanos().min(duration_nanos);
        let start = self.enrollment_progress_start;
        let target = self.enrollment_progress_target;
        self.enrollment_progress_visual = if target >= start {
            start.saturating_add(
                u16::try_from(u128::from(target - start) * progress / duration_nanos)
                    .unwrap_or(target - start),
            )
        } else {
            start.saturating_sub(
                u16::try_from(u128::from(start - target) * progress / duration_nanos)
                    .unwrap_or(start - target),
            )
        };
        self.dirty = true;
    }

    /// Whether something advances on its own and needs the 5 ms loop: a frame to
    /// send, an active touch or key repeat, a fade or gauge easing, or the Touch ID
    /// countdown. Otherwise the loop can sleep until input arrives.
    fn needs_frequent_ticks(&self) -> bool {
        self.dirty
            || !self.input.is_idle()
            || self.overlay_opacity != self.overlay_target_opacity
            || self.overlay_visual_state.is_some()
            || self.enrollment_progress_visual != self.enrollment_progress_target
            || self.shown_levels.display_brightness != self.levels.display_brightness
            || self.shown_levels.keyboard_backlight != self.levels.keyboard_backlight
            || self.shown_levels.volume != self.levels.volume
            || self.stock.audio_open() != self.audio_target
            || self.weather_animation.is_some()
    }

    /// Starts unfolding (`AUDIO_OPEN`) or folding (0) the main-page volume.
    fn animate_audio(&mut self, target: u16) {
        self.audio_from = self.stock.audio_open();
        self.audio_target = target;
        self.audio_animated_at = self.now;
        self.audio_touched_at = self.now;
        self.dirty = true;
    }

    /// Eases the main-page volume toward its target (layout changes wait for the
    /// finger to lift), and folds it back once left untouched. The battery of
    /// the system page stays unfolded: its profiles and « 100 % » are settings,
    /// read before being touched (folded after 4 s, they vanished under the
    /// finger, 01/12/2026); leaving the page or touching the battery folds it.
    fn advance_audio(&mut self, now: Duration) {
        if self.audio_target == AUDIO_OPEN && self.stock.page() != Page::System {
            if !self.input.is_idle() {
                self.audio_touched_at = now;
            } else if now.saturating_sub(self.audio_touched_at) >= AUDIO_OPEN_TIMEOUT {
                self.animate_audio(0);
            }
        }
        let current = self.stock.audio_open();
        if current == self.audio_target || !self.input.is_idle() {
            return;
        }
        let duration = AUDIO_ANIMATION.as_nanos().max(1);
        let elapsed = now.saturating_sub(self.audio_animated_at).as_nanos().min(duration);
        // ease-out cubic: fast start, soft landing
        #[allow(clippy::cast_precision_loss)]
        let t = elapsed as f64 / duration as f64;
        let eased = 1.0 - (1.0 - t).powi(3);
        let (from, target) = (f64::from(self.audio_from), f64::from(self.audio_target));
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let value = (from + (target - from) * eased).round() as u16;
        let value = if elapsed >= duration { self.audio_target } else { value };
        let stock = self.stock.with_audio_open(value);
        if stock != self.stock {
            self.stock = stock;
            self.input.set_stock(stock);
            self.dirty = true;
        }
    }

    /// Turns the touch journal on or off with its flag file; on turning on,
    /// writes the whole input state (what a dead key needs to be understood).
    /// Logs once (always, not only in debug) a frame the hardware service has
    /// not released after `FRAME_STALL`: nothing else is drawn until it is.
    fn report_frame_stall(&mut self, now: Duration) {
        if self.stall_reported {
            return;
        }
        let (Some(frame), Some(since)) = (self.in_flight, self.in_flight_since) else {
            return;
        };
        let waited = now.saturating_sub(since);
        if waited >= FRAME_STALL {
            self.stall_reported = true;
            eprintln!(
                "t1-touch: image {} toujours en attente après {} ms (acquittée={}) : plus aucun rendu",
                frame.frame_id,
                waited.as_millis(),
                frame.acknowledged
            );
        }
    }

    fn advance_touch_debug(&mut self, now: Duration) {
        if self.touch_debug_checked_at.is_some_and(|at| now.saturating_sub(at) < TOUCH_DEBUG_CHECK) {
            return;
        }
        self.touch_debug_checked_at = Some(now);
        let debug = touch_debug_flag();
        if debug == self.input.debug {
            return;
        }
        self.input.debug = debug;
        if debug {
            eprintln!("t1-touch: debug activé ; {}", self.input.debug_state(now));
            eprintln!(
                "t1-touch: rendu : page={:?}, applis ouvertes={}, icônes d'applis={}, écran éteint={}, \
                 Touch ID={:?}, relevé={}, Plexamp={}",
                self.stock.page(),
                self.stock.apps_open(),
                self.apps.len(),
                self.display_off,
                self.overlay_state,
                self.stock.reading(),
                self.stock.plexamp(),
            );
        } else {
            eprintln!("t1-touch: debug désactivé");
        }
    }

    fn set_page(&mut self, page: Page) {
        // any page change folds the main-page volume at once
        self.audio_target = 0;
        let stock = self.stock.with_page(page).with_audio_open(0);
        // the clipboard page always opens on the newest entries
        let stock = stock.with_clip_scroll(0);
        if stock != self.stock {
            self.stock = stock;
            self.input.set_stock(stock);
        }
        if page == Page::Shortcuts {
            // the focused application's keys, read when the page opens
            let runtime = std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_default();
            let config = std::env::var_os("HOME")
                .map(|home| std::path::Path::new(&home).join(".config/t1bridge/shortcuts.conf"))
                .unwrap_or_default();
            self.system.shortcuts = crate::shortcuts::load(std::path::Path::new(&runtime), &config);
        }
        self.page_touched_at = self.now;
        self.system_sampled_at = None;
        self.net_poll_at = None;
        if page == Page::System {
            // a fresh battery reading when the page opens
            self.battery_sampled_at = None;
        }
        self.dirty = true;
    }

    fn set_clip_scroll(&mut self, scroll: u16) {
        let stock = self.stock.with_clip_scroll(scroll);
        if stock != self.stock {
            self.stock = stock;
            self.input.set_stock(stock);
            self.dirty = true;
        }
    }

    fn set_keyboard_level(&mut self, value: u8, provider: Option<&DesktopProvider>) {
        if let Some(level @ 1..) = self.levels.keyboard_backlight {
            self.keyboard_restore = level;
        }
        self.levels.keyboard_backlight = Some(value);
        self.shown_levels.keyboard_backlight = Some(value);
        self.hold_local_levels();
        dispatch_desktop(provider, DesktopAction::SetKeyboardBacklight(value));
    }

    /// Secondary pages close themselves once left untouched.
    fn advance_page(&mut self, now: Duration) {
        let timeout = match self.stock.page() {
            Page::Volume | Page::Lights => Some(PAGE_TIMEOUT),
            Page::System | Page::Resources | Page::Network => Some(SYSTEM_PAGE_TIMEOUT),
            Page::Clipboard => Some(CLIPBOARD_PAGE_TIMEOUT),
            Page::Player => Some(PLAYER_PAGE_TIMEOUT),
            Page::PlayerMenu | Page::PlayerQueue => Some(CLIPBOARD_PAGE_TIMEOUT),
            Page::Tools | Page::Shortcuts => Some(TOOLS_PAGE_TIMEOUT),
            _ => None,
        };
        if timeout.is_some_and(|timeout| {
            self.input.is_idle() && now.saturating_sub(self.page_touched_at) >= timeout
        }) {
            self.set_page(Page::Main);
        }
        if self.stock.apps_open()
            && self.input.is_idle()
            && now.saturating_sub(self.page_touched_at) >= APPS_TIMEOUT
        {
            self.set_apps_page(false);
        }
    }

    /// Follows the call reported by the desktop state: opens the call page when it
    /// starts (unless dismissed), back to the main page when it ends, and redraws
    /// the duration once a second. Page changes wait for the finger to lift.
    fn advance_call(&mut self, now: Duration) {
        let page = self.stock.page();
        if self.input.is_idle() {
            if self.levels.call.is_some() {
                let replaceable = matches!(
                    page,
                    Page::Main | Page::Volume | Page::Lights | Page::System
                ) && !(page != Page::Main
                    && now.saturating_sub(self.page_touched_at) < PAGE_TIMEOUT);
                if !self.call_dismissed && replaceable {
                    self.set_page(Page::Call);
                }
            } else if page == Page::Call {
                self.set_page(Page::Main);
            }
        }
        if matches!(self.stock.page(), Page::Call | Page::Main) && self.levels.call.is_some() {
            let seconds = self.call_seconds(now);
            if seconds != self.call_shown_seconds {
                self.call_shown_seconds = seconds;
                self.dirty = true;
            }
        }
    }

    /// A new text selection (marker touched by the selection watcher) opens the
    /// clipboard page from the main bar, or keeps an open one up to date.
    fn note_selection(&mut self, selection: u64) {
        let previous = self.selection_seen.replace(selection);
        if previous.is_none_or(|previous| previous == selection) || selection == 0 {
            return;
        }
        if self
            .clipboard_copied_at
            .is_some_and(|at| self.now.saturating_sub(at) < CLIPBOARD_COPY_QUIET)
        {
            return;
        }
        match self.stock.page() {
            Page::Main if !self.stock.apps_open() && self.input.is_idle() && self.levels.call.is_none() => {
                self.clipboard_refresh = true;
                self.set_page(Page::Clipboard);
            }
            Page::Clipboard => {
                self.clipboard_refresh = true;
                self.page_touched_at = self.now;
            }
            _ => {}
        }
    }

    /// Asks the provider for the history when needed, and shows its answer.
    fn advance_clipboard(&mut self, provider: Option<&DesktopProvider>) {
        if self.clipboard_refresh {
            self.clipboard_refresh = false;
            dispatch_desktop(provider, DesktopAction::ListClipboard);
        }
        if self.stock.page() == Page::Clipboard {
            let history = crate::desktop_provider::clipboard_history();
            if history != self.system.clipboard {
                // a new copy moves every entry: back to the newest ones
                self.set_clip_scroll(0);
                self.system.clipboard = history;
                self.dirty = true;
            }
        }
    }

    /// Whole seconds left on the running timer (rounded up, so it shows the full time at the start).
    fn timer_remaining(&self, now: Duration) -> Option<u32> {
        self.timer_ends_at.map(|end| {
            let left = end.saturating_sub(now);
            u32::try_from(left.as_secs() + u64::from(left.subsec_nanos() > 0)).unwrap_or(u32::MAX)
        })
    }

    /// Counts the timer down, ends it (the bar wakes, the tools page opens and blinks) and stops the blinking.
    fn advance_timer(&mut self, now: Duration) {
        if self.timer_ends_at.is_some_and(|end| now >= end) {
            self.timer_ends_at = None;
            self.timer_ring_until = Some(now + TIMER_RING);
            self.touched_at = Some(now);
        }
        if self.timer_ring_until.is_some_and(|until| now >= until) {
            self.timer_ring_until = None;
            self.dirty = true;
        }
        let alarm = if self.timer_ring_until.is_some() {
            if (now.as_millis() / TIMER_ALARM_STEP_MS) % 2 == 0 { 1 } else { 2 }
        } else {
            0
        };
        if alarm != self.system.timer_alarm {
            self.system.timer_alarm = alarm;
            if alarm != 0 {
                self.touched_at = Some(now);
            }
            self.dirty = true;
        }
        let shown = if self.timer_ring_until.is_some() {
            Some(now.as_secs() as u32 % 2)
        } else {
            self.timer_remaining(now)
        };
        if shown != self.timer_shown {
            self.timer_shown = shown;
            self.dirty = true;
        }
        let stock = self.stock.with_timer(self.timer_ends_at.is_some() || self.timer_ring_until.is_some());
        let stock = stock.with_alarm(self.timer_ring_until.is_some());
        if stock != self.stock && self.input.is_idle() {
            self.stock = stock;
            self.input.set_stock(stock);
            self.dirty = true;
        }
    }

    /// Reads wifi, IP and VPN while a system page is open (they feed the network key and page).
    fn advance_net(&mut self, now: Duration, provider: Option<&DesktopProvider>) {
        if !matches!(self.stock.page(), Page::System | Page::Network) || self.display_off || self.input.fn_pressed() {
            return;
        }
        if self.net_poll_at.is_none_or(|at| now >= at) {
            dispatch_desktop(provider, DesktopAction::NetState);
            self.net_poll_at = Some(now + NET_POLL_INTERVAL);
        }
        if let Some(info) = crate::desktop_provider::take_net_info() {
            if info != self.system.net {
                self.system.net = info;
                self.dirty = true;
            }
        }
    }

    /// Shows a notification the watcher wrote as a banner on the main page: the file
    /// present at start-up is skipped, a later one wakes the bar for a few seconds.
    fn advance_notification(&mut self, now: Duration) {
        if self.notification_poll_at.is_none_or(|at| now >= at) {
            self.notification_poll_at = Some(now + NOTIFICATION_POLL);
            let latest = std::env::var_os("XDG_RUNTIME_DIR")
                .and_then(|dir| crate::notification::Notification::read(std::path::Path::new(&dir)));
            match (self.notification_seen, latest) {
                (None, latest) => self.notification_seen = Some(latest.map_or(0, |note| note.seq)),
                (Some(seen), Some(note)) if note.seq > seen => {
                    self.notification_seen = Some(note.seq);
                    self.system.banner = Some(note.banner_text());
                    self.notification = Some(note);
                    self.notification_until = Some(now + NOTIFICATION_SHOWN);
                    self.touched_at = Some(now);
                    self.dirty = true;
                }
                _ => {}
            }
        }
        if self.notification_until.is_some_and(|until| now >= until) {
            self.hide_notification();
        }
        let flash = self.notification_until.map_or(0, |until| {
            let age = now.saturating_sub(until.saturating_sub(NOTIFICATION_SHOWN));
            if age >= NOTIFICATION_FLASH {
                0
            } else if (age.as_millis() / NOTIFICATION_FLASH_STEP_MS) % 2 == 0 {
                1
            } else {
                2
            }
        });
        if flash != self.system.banner_flash {
            self.system.banner_flash = flash;
            self.touched_at = Some(now);
            self.dirty = true;
        }
        let stock = self.stock.with_banner(self.notification_until.is_some());
        if stock != self.stock && self.input.is_idle() {
            self.stock = stock;
            self.input.set_stock(stock);
            self.dirty = true;
        }
    }

    fn hide_notification(&mut self) {
        self.notification_until = None;
        self.system.banner = None;
        self.system.banner_flash = 0;
        self.dirty = true;
    }

    fn call_seconds(&self, now: Duration) -> u32 {
        self.call_started_at.map_or(0, |start| {
            u32::try_from(now.saturating_sub(start).as_secs()).unwrap_or(u32::MAX)
        })
    }

    /// Records the start and end of a call from a desktop state.
    fn note_call(&mut self, call: Option<crate::stock_slice::CallApp>) {
        match (self.levels.call, call) {
            (None, Some(_)) => {
                self.call_started_at = Some(self.now);
                self.call_dismissed = false;
            }
            (Some(_), None) => {
                self.call_started_at = None;
                self.call_dismissed = false;
            }
            _ => {}
        }
        if self.levels.call != call {
            self.levels.call = call;
            self.dirty = true;
        }
        let stock = self.stock.with_call(call.is_some());
        if stock != self.stock && self.input.is_idle() {
            self.stock = stock;
            self.input.set_stock(stock);
        }
    }

    /// System readings, only while the meter or the system page is on screen.
    fn advance_system(&mut self, now: Duration) {
        let interval = match self.stock.page() {
            Page::System => SYSTEM_PAGE_INTERVAL,
            Page::Main => SYSTEM_METER_INTERVAL,
            _ => return,
        };
        if self.display_off || self.panel == IdleLevel::Off || self.input.fn_pressed() {
            return;
        }
        if self
            .system_sampled_at
            .is_some_and(|at| now.saturating_sub(at) < interval)
        {
            return;
        }
        let before = self.system.clone();
        let main = self.stock.page() == Page::Main;
        // the weather page shows the agenda's details too
        if main || self.stock.page() == Page::Weather {
            // a stat every tick, a parse only when `t1-agenda` rewrote its file
            let animation_ms = self.system.agenda.animation_ms;
            self.system.agenda = self.agenda.read();
            self.system.agenda.animation_ms = animation_ms;
            if main
                && (self.system.agenda.weather != before.agenda.weather
                    || self.system.agenda.forecast != before.agenda.forecast)
            {
                self.start_weather_animation(now);
            }
        }
        // the main page shows the agenda when there is one: no CPU sampling there,
        // the meter (and its history) belongs to the system page
        if !main || self.system.agenda.is_empty() {
            let sampler = self.sampler.get_or_insert_with(SystemSampler::discover);
            // the battery only on the system page, and at most every BATTERY_INTERVAL
            let battery = self.stock.page() == Page::System
                && self.battery_sampled_at.is_none_or(|at| now.saturating_sub(at) >= BATTERY_INTERVAL);
            if battery {
                self.battery_sampled_at = Some(now);
            }
            sampler.sample(&mut self.system, battery);
        }
        self.system.now_playing = crate::native_status::now_playing();
        // while a player plays, the meter shows its cover (or thumbnail) and track;
        // it opens the Plexamp page when that player is Plexamp
        let reading = self.levels.playing == Some(true) && self.system.now_playing.is_some();
        let plexamp = reading && crate::native_status::plexamp();
        // no player: the forecast takes the media keys' place on the main page
        let forecast = !self.system.agenda.forecast.is_empty();
        let agenda = !self.system.agenda.is_empty();
        let stock = self
            .stock
            .with_plexamp(plexamp)
            .with_reading(reading)
            .with_forecast(forecast)
            .with_agenda(agenda);
        if stock != self.stock && self.input.is_idle() {
            self.stock = stock;
            self.input.set_stock(stock);
        }
        self.system_sampled_at = Some(now);
        self.dirty |= self.system != before;
    }

    /// Rebuilds the bar geometry for the launcher entries and page state.
    fn set_apps_page(&mut self, open: bool) {
        let count = u8::try_from(self.apps.len()).unwrap_or(u8::MAX);
        let stock = self.stock.with_apps(count, open);
        if stock != self.stock {
            self.stock = stock;
            self.input.set_stock(stock);
        }
        self.dirty = true;
    }

    /// Picks up launcher icons written by the desktop provider's helper.
    fn sync_app_icons(&mut self) {
        if app_icon_count() != self.apps.len() {
            self.apps = load_app_icons();
            self.set_apps_page(self.stock.apps_open());
        }
    }

    fn set_desktop_state(&mut self, state: DesktopState) -> Result<(), BuiltinRendererError> {
        self.desktop_idle = state.idle;
        self.sync_app_icons();
        self.note_call(state.call);
        self.note_selection(state.selection);
        // Display power follows the desktop immediately, even under an active
        // touch: a dark panel must not keep showing controls.
        if self.display_off != state.display_off {
            self.display_off = state.display_off;
            if self.display_off {
                self.input.cancel_touches();
            }
            self.dirty = true;
        }
        // Levels never change the layout: adopt them at once, even mid-touch,
        // so gauges follow a held brightness or volume key.
        // Optional keys (« Effets », « auto », « 100 % ») also change the layout:
        // the first state may come from the provider script, without them.
        if self.desktop_state.capabilities == state.capabilities
            && desktop_stock_capabilities(self.desktop_state) == desktop_stock_capabilities(state)
            && self.pending_desktop_state.is_none()
        {
            self.desktop_state = state;
            self.adopt_levels(state);
            return Ok(());
        }
        if !self.input.is_idle() {
            self.pending_desktop_state = Some(state);
            return Ok(());
        }
        self.apply_desktop_state(state)
    }

    fn apply_pending_desktop_state(&mut self) -> Result<(), BuiltinRendererError> {
        if !self.input.is_idle() {
            return Ok(());
        }
        let Some(state) = self.pending_desktop_state.take() else {
            return Ok(());
        };
        self.apply_desktop_state(state)
    }

    fn apply_desktop_state(&mut self, state: DesktopState) -> Result<(), BuiltinRendererError> {
        let capabilities = self.hardware_capabilities | desktop_stock_capabilities(state);
        let stock = StockBar::new(
            self.dimensions.width(),
            self.dimensions.height(),
            capabilities,
        )
        .map_err(|_| BuiltinRendererError::Negotiation)?
        .with_apps(
            u8::try_from(self.apps.len()).unwrap_or(u8::MAX),
            self.stock.apps_open(),
        )
        .with_page(self.stock.page())
        .with_call(self.levels.call.is_some())
        .with_timer(self.timer_ends_at.is_some() || self.timer_ring_until.is_some())
        .with_banner(self.notification_until.is_some())
        .with_alarm(self.timer_ring_until.is_some())
        .with_audio_open(self.stock.audio_open())
        // kept across a rebuild (a player appearing): no media keys flash meanwhile
        .with_reading(self.stock.reading())
        .with_forecast(self.stock.forecast())
        .with_agenda(self.stock.agenda());
        self.stock = stock;
        self.input.set_stock(stock);
        self.adopt_levels(state);
        self.desktop_state = state;
        self.pending_desktop_state = None;
        self.dirty = true;
        Ok(())
    }

    fn adopt_levels(&mut self, state: DesktopState) {
        self.track = match (state.track_position_ms, state.track_length_ms) {
            (Some(position_ms), Some(length_ms)) if length_ms > 0 => Some(TrackClock {
                position_ms,
                length_ms,
                at: self.now,
            }),
            _ => None,
        };
        self.levels.auto_brightness = state.auto_brightness;
        if self.now < self.levels_grace_until {
            return;
        }
        let levels = StockLevels {
            display_brightness: state.display_brightness,
            keyboard_backlight: state.keyboard_backlight,
            volume: state.volume,
            muted: state.muted,
            playing: state.playing,
            external_output: state.external_output,
            night_light: state.night_light,
            progress: self.levels.progress,
            auto_brightness: state.auto_brightness,
            mic_muted: state.mic_muted,
            output: state.output_kind.map(|kind| match kind {
                OutputKind::Speakers => AudioOutput::Speakers,
                OutputKind::Headphones => AudioOutput::Headphones,
                OutputKind::Bluetooth => AudioOutput::Bluetooth,
                OutputKind::Usb => AudioOutput::Usb,
            }),
            effects: state.effects,
            call: self.levels.call,
            call_seconds: 0,
            timer_remaining: None,
            timer_minutes: 0,
            timer_ringing: false,
            recording_seconds: state.recording_seconds,
            camera_live: state.camera_live,
            camera_blocked: state.camera_blocked,
            power_profile: state.power_profile,
            full_charge: state.full_charge,
            theme: state.theme,
            headset_battery: state.headset_battery,
        };
        if self.levels != levels {
            self.levels = levels;
            self.dirty = true;
        }
    }

    fn allocate_request(&mut self, kind: PendingRequest) -> Result<u32, BuiltinRendererError> {
        if self.pending.len() >= MAX_PENDING_REQUESTS {
            return Err(BuiltinRendererError::Protocol);
        }
        let request_id = self.request_ids.next(&self.pending)?;
        self.pending.insert(request_id, kind);
        Ok(request_id)
    }

    fn take_frame_id(&mut self) -> u64 {
        let current = self.next_frame_id;
        self.next_frame_id = self.next_frame_id.wrapping_add(1);
        if self.next_frame_id == 0 {
            self.next_frame_id = 1;
        }
        current
    }
}

/// What the PAM request is about, written by the `pam_exec` helper just before
/// `pam_fprintd` (`key=value` lines: `ts`, `label`, `tries`, `timeout`).
#[derive(Clone, Debug, Eq, PartialEq)]
struct TouchIdContext {
    timestamp: u64,
    label: String,
    tries: u8,
    timeout: Duration,
}

/// Everything the Touch ID panel needs for one frame.
struct TouchView {
    context: TouchIdContext,
    panel: crate::framebuffer::Rectangle,
    state: OverlayState,
    misses: u8,
    timer: u32,
    urgent: bool,
    opacity: u8,
}

/// What is being authorized, remaining tries and time left for this try.
fn draw_touch_context(
    frame: &mut Xrgb8888Frame<'_>,
    view: &TouchView,
) -> Result<(), crate::framebuffer::FramebufferError> {
    use crate::framebuffer::Rectangle;
    let panel = view.panel;
    let fade = |alpha: u8| {
        u8::try_from((u16::from(alpha) * u16::from(view.opacity) + 127) / 255).unwrap_or(u8::MAX)
    };
    let live = view.state != OverlayState::Success;
    let tries = view.context.tries;
    // tries, right-aligned: lit = still available, dim = used (red right after a miss)
    let dot = TOUCH_DOT_SIZE;
    let dots_width = u32::from(tries) * (dot + TOUCH_DOT_GAP);
    let mut text_right = panel.x + panel.width;
    if live && tries > 0 && dots_width < panel.width {
        let mask: Vec<u8> = crate::stock_art::rounded_dot(dot)
            .iter()
            .map(|a| fade(*a))
            .collect();
        for index in 0..tries {
            let used = index >= tries.saturating_sub(view.misses);
            let color = match (used, view.state) {
                (true, OverlayState::Retry) => TOUCH_MISS,
                (true, _) => TOUCH_DIM,
                (false, _) => TOUCH_TEXT,
            };
            frame.blend_mask(
                Rectangle {
                    x: panel.x + panel.width - dots_width
                        + u32::from(index) * (dot + TOUCH_DOT_GAP),
                    y: (panel.height - dot) / 2,
                    width: dot,
                    height: dot,
                },
                &mask,
                color,
            )?;
        }
        text_right = text_right.saturating_sub(dots_width + TOUCH_PANEL_MARGIN);
    }
    let (width, mask) =
        crate::stock_art::text_mask(&view.context.label, text_right.saturating_sub(panel.x));
    let height = crate::overlay_font::LINE_HEIGHT.min(panel.height);
    if width > 0 {
        let mask: Vec<u8> = mask.iter().map(|a| fade(*a)).collect();
        frame.blend_mask(
            Rectangle {
                x: panel.x,
                y: (panel.height - height) / 2,
                width,
                height,
            },
            &mask,
            TOUCH_TEXT,
        )?;
    }
    if live && view.state != OverlayState::Retry && view.timer > 0 {
        frame.blend_rectangle(
            Rectangle {
                x: panel.x,
                y: panel.height - TOUCH_TIMER_BOTTOM,
                width: view.timer,
                height: TOUCH_TIMER_HEIGHT,
            },
            if view.urgent { TOUCH_URGENT } else { TOUCH_DIM },
            view.opacity,
        )?;
    }
    Ok(())
}

const TOUCH_CONTEXT_PATH: &str = "/run/t1bridge/touch-id-context";
/// A context older than this belongs to an earlier, finished request.
const TOUCH_CONTEXT_MAX_AGE_S: u64 = 120;
const TOUCH_PANEL_MARGIN: u32 = 24;
const TOUCH_DOT_SIZE: u32 = 10;
const TOUCH_DOT_GAP: u32 = 10;
const TOUCH_TIMER_HEIGHT: u32 = 3;
const TOUCH_TIMER_BOTTOM: u32 = 9;
const TOUCH_TEXT: crate::framebuffer::Rgb = crate::framebuffer::Rgb {
    red: 220,
    green: 220,
    blue: 224,
};
const TOUCH_DIM: crate::framebuffer::Rgb = crate::framebuffer::Rgb {
    red: 90,
    green: 90,
    blue: 96,
};
const TOUCH_MISS: crate::framebuffer::Rgb = crate::framebuffer::Rgb {
    red: 255,
    green: 69,
    blue: 58,
};
const TOUCH_URGENT: crate::framebuffer::Rgb = crate::framebuffer::Rgb {
    red: 255,
    green: 159,
    blue: 10,
};

fn load_touch_context() -> Option<TouchIdContext> {
    if cfg!(test) {
        return None;
    }
    let bytes = std::fs::read(TOUCH_CONTEXT_PATH).ok()?;
    if bytes.len() > 1_024 {
        return None;
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut context = TouchIdContext {
        timestamp: 0,
        label: String::new(),
        tries: 3,
        timeout: Duration::from_secs(30),
    };
    for line in text.lines() {
        match line.split_once('=') {
            Some(("ts", value)) => context.timestamp = value.parse().ok()?,
            Some(("label", value)) => {
                context.label = value
                    .chars()
                    .filter(|ch| !ch.is_control())
                    .take(200)
                    .collect();
            }
            Some(("tries", value)) => context.tries = value.parse::<u8>().ok()?.min(10),
            Some(("timeout", value)) => {
                context.timeout = Duration::from_secs(value.parse::<u64>().ok()?.clamp(1, 600));
            }
            _ => {}
        }
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    (now.saturating_sub(context.timestamp) <= TOUCH_CONTEXT_MAX_AGE_S && !context.label.is_empty())
        .then_some(context)
}

/// Launcher icons: `N.rgba` (0, 1, …) written by `t1-touchbar-apps`; none in tests.
fn app_icon_dir() -> Option<std::path::PathBuf> {
    if cfg!(test) {
        return None;
    }
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| std::path::Path::new(&home).join(".cache"))
        })?;
    Some(cache.join("t1bridge/apps"))
}

fn app_icon_count() -> usize {
    let Some(dir) = app_icon_dir() else {
        return 0;
    };
    (0..usize::from(u8::MAX))
        .take_while(|index| dir.join(format!("{index}.rgba")).is_file())
        .count()
}

fn load_app_icons() -> Vec<AppIcon> {
    let Some(dir) = app_icon_dir() else {
        return Vec::new();
    };
    (0..app_icon_count())
        .map_while(|index| {
            std::fs::read(dir.join(format!("{index}.rgba")))
                .ok()
                .and_then(|bytes| AppIcon::parse(&bytes))
        })
        .collect()
}

/// Last polled MPRIS position, extrapolated at normal rate while playing.
#[derive(Clone, Copy, Debug)]
struct TrackClock {
    position_ms: u64,
    length_ms: u64,
    at: Duration,
}

impl TrackClock {
    fn permille(self, now: Duration, playing: bool) -> u16 {
        let elapsed = if playing {
            u64::try_from(now.saturating_sub(self.at).as_millis()).unwrap_or(u64::MAX)
        } else {
            0
        };
        let position = self.position_ms.saturating_add(elapsed).min(self.length_ms);
        u16::try_from(position * 1_000 / self.length_ms).unwrap_or(1_000)
    }
}

fn step_level(level: Option<u8>, direction: StepDirection, step: u8) -> Option<u8> {
    level.map(|level| match direction {
        StepDirection::Down => level.saturating_sub(step),
        StepDirection::Up => level.saturating_add(step).min(100),
    })
}

/// Moves a third of the remaining distance (at least one unit) per frame.
fn ease_level(shown: Option<u8>, target: Option<u8>) -> Option<u8> {
    match (shown, target) {
        (Some(shown), Some(target)) if shown != target => {
            let distance = i16::from(target) - i16::from(shown);
            let next = i16::from(shown) + distance / 3 + distance.signum();
            Some(u8::try_from(next).unwrap_or(target))
        }
        _ => target,
    }
}

const fn wire_step(direction: StepDirection) -> WireStepDirection {
    match direction {
        StepDirection::Down => WireStepDirection::Down,
        StepDirection::Up => WireStepDirection::Up,
    }
}

const fn cancellation_request(request_id: u32) -> Envelope<ClientMessage> {
    Envelope {
        request_id,
        message: ClientMessage::CancelTouchId,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RequestIds {
    next: u32,
}

impl RequestIds {
    const fn new() -> Self {
        Self { next: 1 }
    }

    fn next(
        &mut self,
        pending: &BTreeMap<u32, PendingRequest>,
    ) -> Result<u32, BuiltinRendererError> {
        for _ in 0..=MAX_PENDING_REQUESTS {
            let candidate = self.next;
            self.next = self.next.wrapping_add(1);
            if self.next == 0 {
                self.next = 1;
            }
            if candidate != 0 && !pending.contains_key(&candidate) {
                return Ok(candidate);
            }
        }
        Err(BuiltinRendererError::Protocol)
    }
}

#[derive(Debug, Eq, PartialEq)]
struct InputOutcome {
    redraw: bool,
    actions: Vec<StockAction>,
    cancel_touch_id: bool,
}

struct InputInterpreter {
    stock: StockBar,
    touch_id: TouchIdOverlay,
    gestures: GestureEngine,
    fn_pressed: bool,
    wait_for_touch_release: bool,
    pressed: Option<StockAction>,
    repeat: Option<RepeatState>,
    suppress_tap: Option<StockAction>,
    /// Waveform position under a dragging finger, sent as one seek on release.
    scrub: Option<u16>,
    /// Finger sweeping the clipboard strip: its press position and the scroll
    /// then; the strip follows it once it has moved [`CLIPBOARD_TAP_SLOP`].
    clip_swipe: Option<ClipSwipe>,
    /// Start x of a press that may become the swipe opening the shortcuts page.
    shortcut_swipe: Option<f64>,
    /// When the finger held on the Plexamp reading becomes a long press.
    long_press_at: Option<Duration>,
    /// Last tap action and when it (or a bounce of it) was seen, for [`TAP_BOUNCE`].
    last_tap: Option<(StockAction, Duration)>,
    /// First tap on the agenda, waiting for the second one ([`DOUBLE_TAP_MAX`]).
    calendar_tap: Option<Duration>,
    /// First tap on the forecast, waiting for a possible second one.
    weather_tap: Option<Duration>,
    /// Every gesture and its outcome go to the journal (flag file [`TOUCH_DEBUG_FLAG`]).
    debug: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ClipSwipe {
    from_x: f64,
    scroll: u16,
    /// Entry under the press, copied on release if the finger barely moved.
    entry: Option<StockAction>,
    scrolling: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RepeatState {
    action: StockAction,
    next_at: Duration,
    fired: bool,
}

impl InputInterpreter {
    fn new(dimensions: DisplayDimensions, stock: StockBar) -> Result<Self, BuiltinRendererError> {
        let touch_id = TouchIdOverlay::new(dimensions.width(), dimensions.height());
        let drag_distance = (f64::from(dimensions.height()) / 4.0).max(1.0);
        let settings = GestureSettings::new(drag_distance, Duration::MAX, wire::MAX_CONTACTS)
            .map_err(|_| BuiltinRendererError::Gesture)?;
        Ok(Self {
            stock,
            touch_id,
            gestures: GestureEngine::new(settings),
            fn_pressed: false,
            wait_for_touch_release: false,
            pressed: None,
            repeat: None,
            suppress_tap: None,
            scrub: None,
            clip_swipe: None,
            shortcut_swipe: None,
            long_press_at: None,
            last_tap: None,
            calendar_tap: None,
            weather_tap: None,
            debug: false,
        })
    }

    const fn fn_pressed(&self) -> bool {
        self.fn_pressed
    }

    const fn pressed(&self) -> Option<StockAction> {
        self.pressed
    }

    fn is_idle(&self) -> bool {
        !self.wait_for_touch_release && self.gestures.is_idle()
    }

    fn set_stock(&mut self, stock: StockBar) {
        // idle, or a touch already cancelled (long press): its contacts are ignored until lifted
        debug_assert!(self.gestures.is_idle());
        self.stock = stock;
    }

    #[cfg(test)]
    fn ingest(
        &mut self,
        frame: &WireInputFrame,
        overlay_state: Option<OverlayState>,
    ) -> Result<InputOutcome, BuiltinRendererError> {
        self.ingest_at(
            frame,
            overlay_state,
            Duration::from_nanos(frame.monotonic_ns),
        )
    }

    fn ingest_at(
        &mut self,
        frame: &WireInputFrame,
        overlay_state: Option<OverlayState>,
        now: Duration,
    ) -> Result<InputOutcome, BuiltinRendererError> {
        let mut redraw = self.fn_pressed != frame.fn_pressed;
        self.fn_pressed = frame.fn_pressed;
        let contacts = frame
            .contacts
            .iter()
            .filter(|contact| contact.tip)
            .map(display_contact)
            .collect::<Result<Vec<_>, _>>()?;
        let pressed = contacts
            .first()
            .filter(|contact| {
                !self
                    .touch_id
                    .covers_contact(**contact, overlay_state, self.fn_pressed)
            })
            .and_then(|contact| self.stock.action_at(*contact, self.fn_pressed));
        redraw |= self.pressed != pressed;
        if self.pressed != pressed {
            if pressed.is_none()
                && let Some(repeat) = self.repeat
                && repeat.fired
            {
                self.suppress_tap = Some(repeat.action);
            }
            self.repeat = pressed
                .filter(|action| repeatable(*action))
                .map(|action| RepeatState {
                    action,
                    next_at: now.saturating_add(HOLD_REPEAT_DELAY),
                    fired: false,
                });
        }
        if self.pressed != pressed {
            self.long_press_at = pressed
                .filter(|action| long_press_page(*action).is_some())
                .map(|_| now.saturating_add(LONG_PRESS));
        }
        self.pressed = pressed;
        let gestures = self
            .gestures
            .ingest_frame(Duration::from_nanos(frame.monotonic_ns), &contacts)
            .map_err(|_| BuiltinRendererError::Gesture)?;
        let mut actions = Vec::new();
        let mut cancel_touch_id = false;
        for gesture in gestures {
            let logged = self.debug
                && !matches!(gesture, crate::gesture::Gesture::Move { .. } | crate::gesture::Gesture::Drag { .. });
            if logged {
                eprintln!("t1-touch: geste {} appuyé={pressed:?} t={}ms", gesture_text(gesture), now.as_millis());
            }
            if matches!(
                gesture,
                crate::gesture::Gesture::DragStart(_) | crate::gesture::Gesture::Drag { .. }
            ) {
                self.repeat = None;
                self.suppress_tap = None;
            }
            if let crate::gesture::Gesture::Release(_) = gesture
                && let Some(permille) = self.scrub.take()
            {
                actions.push(StockAction::Player(PlayerOp::Seek(permille)));
            }
            let cancels =
                self.touch_id
                    .cancellation_for_gesture(gesture, overlay_state, self.fn_pressed);
            if overlay_state.is_some() && matches!(gesture, crate::gesture::Gesture::Press(_)) {
                emit(Record::new(
                    Component::Renderer,
                    Stage::OverlayPress,
                    if cancels { Outcome::Ok } else { Outcome::Error },
                    None,
                ));
            }
            if cancels {
                cancel_touch_id = true;
                if logged {
                    eprintln!("t1-touch:   -> annule Touch ID ({overlay_state:?})");
                }
                continue;
            }
            if let crate::gesture::Gesture::Tap(contact) = gesture
                && self
                    .touch_id
                    .covers_contact(contact, overlay_state, self.fn_pressed)
            {
                eprintln!("t1-touch: rejet : tape sous l'invite Touch ID ({overlay_state:?}) x={:.0}", contact.x());
                continue;
            }
            if self.stock.page() == Page::Clipboard && !self.fn_pressed {
                match gesture {
                    crate::gesture::Gesture::Press(contact) => {
                        self.clip_swipe = Some(ClipSwipe {
                            from_x: contact.x(),
                            scroll: self.stock.clip_scroll(),
                            entry: self
                                .stock
                                .action_at(contact, false)
                                .filter(|action| matches!(action, StockAction::CopyClipboard(_))),
                            scrolling: false,
                        });
                    }
                    crate::gesture::Gesture::DragStart(_) | crate::gesture::Gesture::Move { .. } => {
                        if self.clip_swipe.is_some() {
                            continue;
                        }
                    }
                    crate::gesture::Gesture::Drag { to, .. } => {
                        if let Some(swipe) = self.clip_swipe.as_mut() {
                            let moved = swipe.from_x - to.x();
                            if moved.abs() >= CLIPBOARD_TAP_SLOP {
                                swipe.scrolling = true;
                            }
                            if swipe.scrolling {
                                // no key lights up under a scrolling finger
                                self.pressed = None;
                                // finger to the left = the strip moves on to older entries
                                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                                let scroll = (f64::from(swipe.scroll) + moved).clamp(0.0, f64::from(u16::MAX)) as u16;
                                actions.retain(|queued| !matches!(queued, StockAction::ClipboardScroll(_)));
                                actions.push(StockAction::ClipboardScroll(scroll));
                            }
                            continue;
                        }
                    }
                    crate::gesture::Gesture::Release(_) => {
                        if let Some(swipe) = self.clip_swipe.take()
                            && !swipe.scrolling
                            && let Some(entry) = swipe.entry
                        {
                            // a short wobble is still a tap: the entry is copied
                            if self.debug {
                                eprintln!("t1-touch:   -> {entry:?} (tape avec léger glissé)");
                            }
                            actions.push(entry);
                            self.clip_swipe = Some(ClipSwipe { scrolling: true, ..swipe });
                        }
                    }
                    crate::gesture::Gesture::Tap(_) => {
                        // handled at the release above (the tap would copy twice)
                        if self.clip_swipe.take().is_some() {
                            continue;
                        }
                    }
                    crate::gesture::Gesture::Hold(_) => {}
                }
            }
            match gesture {
                crate::gesture::Gesture::Press(contact) => {
                    self.shortcut_swipe = self
                        .stock
                        .swipe_zone_at(contact, self.fn_pressed)
                        .then(|| contact.x());
                }
                crate::gesture::Gesture::Drag { to, .. } => {
                    if let Some(from_x) = self.shortcut_swipe
                        && (to.x() - from_x).abs() >= self.stock.swipe_distance()
                    {
                        self.shortcut_swipe = None;
                        self.pressed = None;
                        actions.push(StockAction::OpenPage(Page::Shortcuts));
                        continue;
                    }
                }
                crate::gesture::Gesture::Release(_) | crate::gesture::Gesture::Tap(_) => {
                    self.shortcut_swipe = None;
                }
                _ => {}
            }
            let dragged = match gesture {
                crate::gesture::Gesture::DragStart(contact)
                | crate::gesture::Gesture::Drag { to: contact, .. } => Some(contact),
                _ => None,
            };
            if let Some(contact) = dragged {
                if let Some(action) = self.stock.drag_action_at(contact, self.fn_pressed) {
                    if let StockAction::PlayerScrub(permille) = action {
                        self.scrub = Some(permille);
                    }
                    actions.retain(|queued| {
                        std::mem::discriminant(queued) != std::mem::discriminant(&action)
                    });
                    actions.push(action);
                }
                continue;
            }
            let Some(action) = self.stock.action_for_gesture(gesture, self.fn_pressed) else {
                if logged && matches!(gesture, crate::gesture::Gesture::Tap(_)) {
                    eprintln!(
                        "t1-touch:   -> aucune action (page {:?}, applis {}, fn {})",
                        self.stock.page(),
                        self.stock.apps_open(),
                        self.fn_pressed
                    );
                }
                continue;
            };
            if self.suppress_tap == Some(action) {
                self.suppress_tap = None;
                eprintln!("t1-touch: rejet : {action:?} supprimée (fin d'une répétition)");
                continue;
            }
            // The forecast: a single tap plays the animation, a double tap refreshes the weather.
            let action = if action == StockAction::AnimateWeather {
                match self.weather_tap.map(|at| now.saturating_sub(at)) {
                    Some(gap) if gap < DOUBLE_TAP_MIN => continue,
                    Some(gap) if gap <= DOUBLE_TAP_MAX => {
                        self.weather_tap = None;
                        StockAction::RefreshWeather
                    }
                    _ => {
                        self.weather_tap = Some(now);
                        action
                    }
                }
            } else {
                action
            };
            // The agenda opens on a double tap only (a single one does nothing).
            if action == StockAction::OpenCalendar {
                match self.calendar_tap.map(|at| now.saturating_sub(at)) {
                    Some(gap) if gap < DOUBLE_TAP_MIN => {
                        eprintln!("t1-touch: rejet : agenda, rebond à {}ms de la 1re tape", gap.as_millis());
                        continue;
                    }
                    Some(gap) if gap <= DOUBLE_TAP_MAX => {
                        self.calendar_tap = None;
                        self.last_tap = Some((action, now));
                        if logged {
                            eprintln!("t1-touch:   -> {action:?} (double tape, {}ms)", gap.as_millis());
                        }
                        if !actions.contains(&action) {
                            actions.push(action);
                        }
                        continue;
                    }
                    _ => {
                        self.calendar_tap = Some(now);
                        if logged {
                            eprintln!("t1-touch:   -> agenda : 1re tape, attente de la 2e");
                        }
                        continue;
                    }
                }
            }
            // The T2 digitizer sometimes splits one finger into several short contacts: each one
            // ended in a tap, so a toggle key flipped 2 to 5 times per press (even = no effect).
            // The same tap within TAP_BOUNCE of the previous one (or of its bounces) is dropped.
            // Escape, F-keys and steps may really be tapped twice in a row: never filtered.
            let debounced = !matches!(
                action,
                StockAction::Escape
                    | StockAction::Function(_)
                    | StockAction::StepDisplayBrightness(_)
                    | StockAction::StepKeyboardBacklight(_)
                    | StockAction::StepVolume(_)
            );
            let bounce = debounced
                && self.last_tap.is_some_and(|(last, at)| {
                    last == action && now.saturating_sub(at) < TAP_BOUNCE
                });
            if bounce {
                eprintln!(
                    "t1-touch: rejet : {action:?} anti-rebond (précédente à t={}ms, maintenant t={}ms)",
                    self.last_tap.map_or(0, |(_, at)| at.as_millis()),
                    now.as_millis()
                );
            }
            self.last_tap = Some((action, now));
            if bounce {
                continue;
            }
            if logged {
                eprintln!("t1-touch:   -> {action:?}");
            }
            if !actions.contains(&action) {
                actions.push(action);
            }
        }
        Ok(InputOutcome {
            redraw,
            actions,
            cancel_touch_id,
        })
    }

    /// Interpreter state, written to the journal when the debug flag appears.
    fn debug_state(&self, now: Duration) -> String {
        format!(
            "maintenant t={}ms, appuyé={:?}, répétition={:?}, suppression={:?}, appui long={:?}, \
             dernière tape={:?}, attente du lever={}, contacts actifs={}, fn={}, page={:?}, applis ouvertes={}",
            now.as_millis(),
            self.pressed,
            self.repeat,
            self.suppress_tap,
            self.long_press_at,
            self.last_tap.map(|(action, at)| (action, at.as_millis())),
            self.wait_for_touch_release,
            self.gestures.contact_count(),
            self.fn_pressed,
            self.stock.page(),
            self.stock.apps_open(),
        )
    }

    fn take_repeat(&mut self, now: Duration) -> Option<StockAction> {
        let repeat = self.repeat.as_mut()?;
        if now < repeat.next_at || self.pressed != Some(repeat.action) {
            return None;
        }
        repeat.fired = true;
        repeat.next_at = now.saturating_add(HOLD_REPEAT_INTERVAL);
        Some(repeat.action)
    }

    /// The finger held on the Plexamp reading, the agenda or the forecast long enough:
    /// the touch is cancelled (no tap on release) and the caller opens the page returned.
    fn take_long_press(&mut self, now: Duration) -> Option<Page> {
        if self.long_press_at.is_none_or(|at| now < at) {
            return None;
        }
        let page = self.pressed.and_then(long_press_page)?;
        self.long_press_at = None;
        self.cancel_touches();
        Some(page)
    }

    fn cancel_repeat(&mut self) {
        self.repeat = None;
        self.suppress_tap = None;
    }

    fn cancel_touches(&mut self) {
        self.wait_for_touch_release |= !self.gestures.is_idle();
        self.gestures.cancel_all();
        self.pressed = None;
        self.scrub = None;
        self.long_press_at = None;
        self.cancel_repeat();
    }
}

/// Main-bar items whose long press opens a page instead of their tap action: the
/// Plexamp reading (tap = Plexamp) and the agenda (double tap = calendar) open the
/// system page; the forecast (tap = animation) opens the weather details.
const fn long_press_page(action: StockAction) -> Option<Page> {
    match action {
        StockAction::OpenPage(Page::Player) | StockAction::OpenCalendar => Some(Page::System),
        StockAction::AnimateWeather => Some(Page::Weather),
        _ => None,
    }
}

const fn repeatable(action: StockAction) -> bool {
    matches!(
        action,
        StockAction::StepDisplayBrightness(_)
            | StockAction::StepKeyboardBacklight(_)
            | StockAction::StepVolume(_)
    )
}

/// Touch debug switch: while this file exists in `$XDG_RUNTIME_DIR`, every
/// gesture and its outcome are journaled (checked once a second, no restart).
const TOUCH_DEBUG_FLAG: &str = "t1-touch-debug";
const TOUCH_DEBUG_CHECK: Duration = Duration::from_secs(1);

fn touch_debug_flag() -> bool {
    std::env::var_os("XDG_RUNTIME_DIR")
        .is_some_and(|dir| std::path::Path::new(&dir).join(TOUCH_DEBUG_FLAG).exists())
}

fn gesture_text(gesture: crate::gesture::Gesture) -> String {
    use crate::gesture::Gesture;
    let (name, contact) = match gesture {
        Gesture::Press(contact) => ("appui", contact),
        Gesture::Move { to, .. } => ("déplacement", to),
        Gesture::DragStart(contact) => ("début de glissé", contact),
        Gesture::Drag { to, .. } => ("glissé", to),
        Gesture::Hold(contact) => ("maintien", contact),
        Gesture::Release(contact) => ("lever", contact),
        Gesture::Tap(contact) => ("tape", contact),
    };
    format!("{name} x={:.0} y={:.0}", contact.x(), contact.y())
}

fn display_contact(contact: &InputContact) -> Result<DisplayContact, BuiltinRendererError> {
    DisplayContact::new(
        u32::from(contact.id),
        f64::from(contact.x),
        f64::from(contact.y),
    )
    .map_err(|_| BuiltinRendererError::Gesture)
}

const fn action_key(action: StockAction) -> Option<KeyCode> {
    Some(match action {
        StockAction::Escape => KeyCode::Escape,
        StockAction::Function(FunctionKey::F1) => KeyCode::F1,
        StockAction::Function(FunctionKey::F2) => KeyCode::F2,
        StockAction::Function(FunctionKey::F3) => KeyCode::F3,
        StockAction::Function(FunctionKey::F4) => KeyCode::F4,
        StockAction::Function(FunctionKey::F5) => KeyCode::F5,
        StockAction::Function(FunctionKey::F6) => KeyCode::F6,
        StockAction::Function(FunctionKey::F7) => KeyCode::F7,
        StockAction::Function(FunctionKey::F8) => KeyCode::F8,
        StockAction::Function(FunctionKey::F9) => KeyCode::F9,
        StockAction::Function(FunctionKey::F10) => KeyCode::F10,
        StockAction::Function(FunctionKey::F11) => KeyCode::F11,
        StockAction::Function(FunctionKey::F12) => KeyCode::F12,
        StockAction::StepDisplayBrightness(_)
        | StockAction::StepKeyboardBacklight(_)
        | StockAction::ToggleMute
        | StockAction::StepVolume(_)
        | StockAction::MediaPrevious
        | StockAction::MediaPlayPause
        | StockAction::MediaNext
        | StockAction::ToggleApps
        | StockAction::AnimateWeather
        | StockAction::RefreshWeather
        | StockAction::OpenCalendar
        | StockAction::LaunchApp(_)
        | StockAction::OpenPage(_)
        | StockAction::ClosePage
        | StockAction::SetVolume(_)
        | StockAction::SetDisplayBrightness(_)
        | StockAction::SetKeyboardBacklight(_)
        | StockAction::ToggleMic
        | StockAction::CycleOutput
        | StockAction::ToggleEffects
        | StockAction::ToggleAutoBrightness
        | StockAction::ToggleNightLight
        | StockAction::ToggleKeyboardLight
        | StockAction::ToggleCamera
        | StockAction::SetPowerProfile(_)
        | StockAction::ToggleFullCharge
        | StockAction::SetTheme(_)
        | StockAction::CopyClipboard(_)
        | StockAction::ClipboardScroll(_)
        | StockAction::ExpandAudio
        | StockAction::TogglePower
        | StockAction::Player(_)
        | StockAction::PlayerJump(_)
        | StockAction::TimerToggle
        | StockAction::Screenshot
        | StockAction::NotificationOpen
        | StockAction::NotificationDismiss
        | StockAction::Shortcut(_)
        | StockAction::ToggleVpn
        | StockAction::ToggleRecording
        | StockAction::SetTimerMinutes(_)
        | StockAction::PlayerScrub(_) => return None,
    })
}

/// Damage of `current` against the previously presented pixels: `None` when
/// nothing changed, an empty list (whole display) without a previous frame,
/// otherwise the one rectangle bounding every changed pixel.
/// Idle dimming: the OLED panel draws power per lit pixel, so the frame itself
/// is darkened (to 30 %) rather than a backlight.
fn dim_frame(pixels: &mut [u8]) {
    for byte in pixels {
        *byte = u8::try_from(u16::from(*byte) * 77 / 255).unwrap_or(0);
    }
}

fn frame_damage(
    presented: &[u8],
    current: &[u8],
    stride: u32,
    dimensions: DisplayDimensions,
) -> Option<Vec<t1_touchbar_hw::frame_state::DamageRectangle>> {
    const PIXEL: usize = 4;
    if presented.len() != current.len() {
        return Some(Vec::new());
    }
    let stride = usize::try_from(stride).ok()?;
    let width = usize::try_from(dimensions.width()).ok()?;
    let height = usize::try_from(dimensions.height()).ok()?;
    let row = |y: usize| y * stride..y * stride + width * PIXEL;
    let changed = |y: usize| presented[row(y)] != current[row(y)];
    let top = (0..height).find(|&y| changed(y))?;
    let bottom = (top..height).rev().find(|&y| changed(y)).unwrap_or(top);
    let (mut left, mut right) = (width, 0);
    for y in top..=bottom {
        let (old, new) = (&presented[row(y)], &current[row(y)]);
        if let Some(x) = (0..left).find(|&x| old[x * PIXEL..][..PIXEL] != new[x * PIXEL..][..PIXEL])
        {
            left = x;
        }
        if let Some(x) = (right..width)
            .rev()
            .find(|&x| old[x * PIXEL..][..PIXEL] != new[x * PIXEL..][..PIXEL])
        {
            right = x;
        }
    }
    let to_u32 = |value: usize| u32::try_from(value).ok();
    Some(vec![t1_touchbar_hw::frame_state::DamageRectangle {
        x: to_u32(left)?,
        y: to_u32(top)?,
        width: to_u32(right.max(left) - left + 1)?,
        height: to_u32(bottom - top + 1)?,
    }])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    mod display_power;
    mod idle_panel;

    fn dimensions() -> DisplayDimensions {
        DisplayDimensions::new(130, 20).expect("valid synthetic dimensions")
    }

    #[test]
    fn the_unfolded_battery_of_the_system_page_never_folds_on_its_own() {
        let mut session = session();
        session.set_page(Page::System);
        session.animate_audio(AUDIO_OPEN);
        session.advance_audio(Duration::from_secs(1));
        assert_eq!(session.stock.audio_open(), AUDIO_OPEN);
        session.advance_audio(Duration::from_secs(30));
        assert_eq!(session.stock.audio_open(), AUDIO_OPEN);

        // the main-page volume still folds back after AUDIO_OPEN_TIMEOUT
        session.set_page(Page::Main);
        session.now = Duration::from_secs(40);
        session.animate_audio(AUDIO_OPEN);
        session.advance_audio(Duration::from_secs(41));
        assert_eq!(session.stock.audio_open(), AUDIO_OPEN);
        session.now = Duration::from_secs(46);
        session.advance_audio(Duration::from_secs(46));
        session.advance_audio(Duration::from_secs(47));
        assert_eq!(session.stock.audio_open(), 0);
    }

    fn session() -> RendererSession {
        RendererSession::new(
            dimensions(),
            RequestIds { next: 2 },
            StockCapabilities::default(),
        )
        .expect("renderer session")
    }

    fn new_interpreter() -> InputInterpreter {
        let dimensions = dimensions();
        let stock = StockBar::new(
            dimensions.width(),
            dimensions.height(),
            StockCapabilities::default(),
        )
        .unwrap();
        InputInterpreter::new(dimensions, stock).expect("input interpreter")
    }

    fn inert_connection() -> HardwareConnection {
        let (connection, _peer) = UnixStream::pair().expect("synthetic descriptor pair");
        HardwareConnection::new(OwnedFd::from(connection))
    }

    fn input(monotonic_ns: u64, fn_pressed: bool, contacts: Vec<InputContact>) -> WireInputFrame {
        WireInputFrame {
            monotonic_ns,
            fn_pressed,
            contacts,
        }
    }

    fn contact(id: u8, x: u32, y: u32) -> InputContact {
        InputContact {
            id,
            tip: true,
            in_range: true,
            x,
            y,
        }
    }

    #[test]
    fn hello_requires_render_input_keys_and_touch_id_cancellation() {
        let encoded = wire::encode_client(
            &Envelope {
                request_id: 1,
                message: ClientMessage::Hello(Hello {
                    minor: wire::PROTOCOL_MINOR,
                    required_features: FeatureBits::INITIAL_SERVICE
                        | FeatureBits::TOUCH_ID_CANCELLATION,
                }),
            },
            None,
        )
        .expect("encode hello");
        let decoded = wire::decode_client(&encoded, AncillaryMetadata::default(), None)
            .expect("decode hello");
        let ClientMessage::Hello(hello) = decoded.message else {
            panic!("hello message expected");
        };
        assert_eq!(hello.required_features.bits(), 0x27);
    }

    #[test]
    fn feature_negotiation_keeps_the_first_complete_connection() {
        let base = FeatureBits::INITIAL_SERVICE | FeatureBits::TOUCH_ID_CANCELLATION;
        let all = base | FeatureBits::DISPLAY_BRIGHTNESS | FeatureBits::KEYBOARD_BACKLIGHT;
        let mut calls = Vec::new();

        let accepted = negotiate_default_features_with(|required| {
            calls.push(required);
            Ok::<_, ()>(Some(required))
        })
        .expect("feature probe succeeds");

        assert_eq!(accepted, Some(all));
        assert_eq!(calls, [all]);
    }

    #[test]
    fn feature_negotiation_discovers_optional_controls_independently() {
        let base = FeatureBits::INITIAL_SERVICE | FeatureBits::TOUCH_ID_CANCELLATION;
        let display = FeatureBits::DISPLAY_BRIGHTNESS;
        let keyboard = FeatureBits::KEYBOARD_BACKLIGHT;
        let supported = base | display;
        let mut calls = Vec::new();

        let accepted = negotiate_default_features_with(|required| {
            calls.push(required);
            Ok::<_, ()>(supported.contains(required).then_some(required))
        })
        .expect("feature probes succeed");

        assert_eq!(accepted, Some(supported));
        assert_eq!(
            calls,
            [
                base | display | keyboard,
                base | display,
                base | keyboard,
                supported
            ]
        );
    }

    #[test]
    fn feature_negotiation_rejects_a_service_missing_the_base_contract() {
        let base = FeatureBits::INITIAL_SERVICE | FeatureBits::TOUCH_ID_CANCELLATION;
        let display = FeatureBits::DISPLAY_BRIGHTNESS;
        let keyboard = FeatureBits::KEYBOARD_BACKLIGHT;
        let mut calls = Vec::new();

        let accepted = negotiate_default_features_with(|required| {
            calls.push(required);
            Ok::<_, ()>(None::<FeatureBits>)
        })
        .expect("unsupported probes are valid responses");

        assert_eq!(accepted, None);
        assert_eq!(
            calls,
            [
                base | display | keyboard,
                base | display,
                base | keyboard,
                base
            ]
        );
    }

    #[test]
    fn negotiated_root_features_enable_only_matching_surface_controls() {
        let base = FeatureBits::INITIAL_SERVICE | FeatureBits::TOUCH_ID_CANCELLATION;
        assert_eq!(stock_capabilities(base, 1), StockCapabilities::default());
        assert_eq!(
            stock_capabilities(base | FeatureBits::DISPLAY_BRIGHTNESS, 1),
            StockCapabilities::DISPLAY_BRIGHTNESS
        );
        assert_eq!(
            stock_capabilities(base | FeatureBits::KEYBOARD_BACKLIGHT, 1),
            StockCapabilities::KEYBOARD_BACKLIGHT
        );
        assert_eq!(
            stock_capabilities(
                base | FeatureBits::DISPLAY_BRIGHTNESS | FeatureBits::KEYBOARD_BACKLIGHT,
                0
            ),
            StockCapabilities::default()
        );
    }

    #[test]
    fn provider_state_changes_only_provider_controls_and_levels() {
        let mut session = RendererSession::new(
            dimensions(),
            RequestIds { next: 2 },
            StockCapabilities::DISPLAY_BRIGHTNESS,
        )
        .expect("renderer session");
        let state = DesktopState {
            capabilities: DesktopCapabilities::AUDIO | DesktopCapabilities::MEDIA,
            volume: Some(61),
            muted: true,
            display_off: false,
            ..DesktopState::default()
        };
        session
            .set_desktop_state(state)
            .expect("apply desktop state");
        assert_eq!(session.desktop_state, state);
        assert_eq!(session.levels.volume, Some(61));
        assert!(session.levels.muted);
        assert_eq!(
            session.stock,
            StockBar::new(
                dimensions().width(),
                dimensions().height(),
                StockCapabilities::DISPLAY_BRIGHTNESS
                    | StockCapabilities::AUDIO
                    | StockCapabilities::MEDIA
                    | StockCapabilities::NO_EFFECTS
                    | StockCapabilities::NO_AUTO_BRIGHTNESS,
            )
            .unwrap()
        );

        session
            .set_desktop_state(DesktopState::default())
            .expect("withdraw desktop state");
        assert_eq!(session.levels.volume, None);
        assert!(!session.levels.muted);
        assert_eq!(
            session.stock,
            StockBar::new(
                dimensions().width(),
                dimensions().height(),
                StockCapabilities::DISPLAY_BRIGHTNESS
                    | StockCapabilities::NO_EFFECTS
                    | StockCapabilities::NO_AUTO_BRIGHTNESS,
            )
            .unwrap()
        );
    }

    #[test]
    fn optional_keys_appear_when_a_later_state_offers_them() {
        let mut session = session();
        let first = DesktopState {
            capabilities: DesktopCapabilities::AUDIO,
            volume: Some(40),
            ..DesktopState::default()
        };
        session.set_desktop_state(first).expect("first state");
        assert!(
            !session
                .stock
                .capabilities_contain(StockCapabilities::FULL_CHARGE)
        );
        let later = DesktopState {
            full_charge: Some(false),
            ..first
        };
        session.set_desktop_state(later).expect("later state");
        assert!(
            session
                .stock
                .capabilities_contain(StockCapabilities::FULL_CHARGE)
        );
    }

    #[test]
    fn unchanged_provider_state_corrects_optimistic_audio_levels() {
        let mut session = session();
        let state = DesktopState {
            capabilities: DesktopCapabilities::AUDIO,
            volume: Some(42),
            muted: false,
            display_off: false,
            ..DesktopState::default()
        };
        session
            .set_desktop_state(state)
            .expect("apply authoritative audio state");
        session.levels.volume = Some(87);
        session.levels.muted = true;
        session.dirty = false;

        session
            .set_desktop_state(state)
            .expect("reconcile unchanged authoritative state");

        assert_eq!(session.desktop_state, state);
        assert_eq!(session.levels.volume, Some(42));
        assert!(!session.levels.muted);
        assert!(session.dirty);
    }

    #[test]
    fn provider_layout_change_waits_for_active_touch_to_end() {
        let mut session = session();
        session
            .input
            .ingest(&input(1, false, vec![contact(1, 60, 10)]), None)
            .expect("start active touch");
        let state = DesktopState {
            capabilities: DesktopCapabilities::AUDIO,
            volume: Some(50),
            muted: false,
            display_off: false,
            ..DesktopState::default()
        };
        session
            .set_desktop_state(state)
            .expect("defer desktop state");
        assert_eq!(session.desktop_state, DesktopState::default());
        assert_eq!(session.pending_desktop_state, Some(state));

        session
            .input
            .ingest(&input(2, false, Vec::new()), None)
            .expect("finish active touch");
        session
            .apply_pending_desktop_state()
            .expect("apply deferred desktop state");
        assert_eq!(session.desktop_state, state);
        assert_eq!(session.pending_desktop_state, None);
    }

    #[test]
    fn brightness_steps_map_to_typed_wire_directions() {
        assert_eq!(wire_step(StepDirection::Down), WireStepDirection::Down);
        assert_eq!(wire_step(StepDirection::Up), WireStepDirection::Up);
    }

    #[test]
    fn reconnect_backoff_doubles_and_stays_capped() {
        let mut delay = INITIAL_RECONNECT_DELAY;
        let expected = [100, 200, 400, 800, 1_600, 2_000, 2_000];
        for expected_millis in expected {
            delay = next_reconnect_delay(delay);
            assert_eq!(delay, Duration::from_millis(expected_millis));
        }
    }

    #[test]
    fn production_session_renders_initial_escape_and_fn_redraw() {
        let mut session = session();
        assert_eq!(session.stride, 520);
        assert_eq!(session.byte_length, 10_400);
        assert_eq!(session.frame.as_mut_slice().len(), 10_400);
        session.render().expect("render initial Escape frame");
        let initial = session.frame.as_mut_slice().to_vec();
        assert!(initial.iter().any(|byte| *byte != 0));

        session
            .input
            .ingest(&input(1, true, Vec::new()), None)
            .expect("accept Fn transition");
        session.render().expect("render function row");
        assert_ne!(session.frame.as_mut_slice(), initial);
    }

    #[test]
    fn cosmetic_overlay_transitions_dirty_and_change_the_frame_only_on_state_change() {
        let mut session = session();
        session.render().expect("render stock frame");
        let stock = session.frame.as_mut_slice().to_vec();
        session.dirty = false;

        session.set_overlay(Some(OverlayState::Enrollment), Some(0));
        assert!(session.dirty);
        session.advance_overlay_fade(OVERLAY_FADE_DURATION);
        session.render().expect("render enrollment overlay");
        let enrollment = session.frame.as_mut_slice().to_vec();
        assert_ne!(enrollment, stock);

        session.dirty = false;
        session.set_overlay(Some(OverlayState::Enrollment), Some(0));
        assert!(!session.dirty);
        session.set_overlay(Some(OverlayState::Success), None);
        assert!(session.dirty);
        session.render().expect("render success overlay");
        assert_ne!(session.frame.as_mut_slice(), enrollment);

        session.dirty = false;
        session.now = OVERLAY_FADE_DURATION;
        session.set_overlay(None, None);
        assert!(session.dirty);
        session.advance_overlay_fade(OVERLAY_FADE_DURATION.saturating_mul(2));
        session.render().expect("remove cosmetic overlay");
        assert_eq!(session.frame.as_mut_slice(), stock);
    }

    #[test]
    fn enrollment_progress_animates_to_each_bounded_target() {
        let mut session = session();
        session.set_overlay(Some(OverlayState::Enrollment), Some(0));
        session.advance_overlay_fade(OVERLAY_FADE_DURATION);
        session.render().expect("render empty progress");
        let empty = session.frame.as_mut_slice().to_vec();

        session.dirty = false;
        session.now = OVERLAY_FADE_DURATION;
        session.set_overlay(Some(OverlayState::Enrollment), Some(60));
        assert!(session.dirty);
        session
            .advance_enrollment_progress(OVERLAY_FADE_DURATION + ENROLLMENT_PROGRESS_DURATION / 2);
        assert!((1..600).contains(&session.enrollment_progress_visual));
        session.render().expect("render partial progress");
        assert_ne!(session.frame.as_mut_slice(), empty);

        session.advance_enrollment_progress(OVERLAY_FADE_DURATION + ENROLLMENT_PROGRESS_DURATION);
        assert_eq!(session.enrollment_progress_visual, 600);
    }

    #[test]
    fn overlay_crossfade_cancels_hidden_control_repeats() {
        let mut session = RendererSession::new(
            dimensions(),
            RequestIds { next: 2 },
            StockCapabilities::DISPLAY_BRIGHTNESS,
        )
        .expect("renderer session");
        session.input.repeat = Some(RepeatState {
            action: StockAction::StepDisplayBrightness(StepDirection::Down),
            next_at: HOLD_REPEAT_DELAY,
            fired: false,
        });
        session.input.pressed = Some(StockAction::StepDisplayBrightness(StepDirection::Down));

        session.set_overlay(Some(OverlayState::Authenticate), None);
        assert_eq!(session.input.repeat, None);
        session.advance_overlay_fade(OVERLAY_FADE_DURATION / 2);
        assert!(session.overlay_opacity > 0 && session.overlay_opacity < u8::MAX);
        session.advance_overlay_fade(OVERLAY_FADE_DURATION);
        assert_eq!(session.overlay_opacity, u8::MAX);

        session.render().expect("render opaque overlay");
        let hidden_control_offset = 20 * 4;
        assert_eq!(
            &session.frame.as_mut_slice()[hidden_control_offset..hidden_control_offset + 4],
            &[0, 0, 0, 0]
        );

        session.now = OVERLAY_FADE_DURATION;
        session.set_overlay(None, None);
        session.advance_overlay_fade(OVERLAY_FADE_DURATION + OVERLAY_FADE_DURATION / 2);
        assert!(session.overlay_opacity > 0 && session.overlay_opacity < u8::MAX);
        session.advance_overlay_fade(OVERLAY_FADE_DURATION.saturating_mul(2));
        assert_eq!(session.overlay_opacity, 0);
        assert_eq!(session.overlay_visual_state, None);
    }

    #[test]
    fn input_socket_routes_one_cancel_and_consumes_ack_without_release_repeat() {
        let (renderer, hardware) =
            t1_platform::seqpacket::pair_for_test().expect("local hardware protocol socket pair");
        let mut connection = HardwareConnection::new(renderer);
        let hardware = SeqPacketClient::new(hardware.as_fd());
        let mut session = session();
        session.set_overlay(Some(OverlayState::Authenticate), None);
        let mut packet = vec![0; MAX_PACKET_LENGTH];

        for (timestamp, contacts) in [
            (1, vec![contact(1, 60, 10)]),
            (2, vec![contact(1, 60, 10)]),
            (3, Vec::new()),
        ] {
            let frame = wire::encode_service(
                &Envelope {
                    request_id: 0,
                    message: ServiceMessage::InputFrame(input(timestamp, false, contacts)),
                },
                Some(dimensions()),
            )
            .expect("encode input frame");
            hardware.send(&frame).expect("deliver input frame");
            let frame = connection
                .receive_service(Some(dimensions()))
                .expect("receive input frame");
            session.handle(frame, &connection).expect("dispatch input");

            if timestamp != 1 {
                assert_eq!(
                    hardware.receive(&mut packet),
                    Err(SeqPacketError::WouldBlock)
                );
                assert!(session.pending.is_empty());
                continue;
            }
            let length = hardware.receive(&mut packet).expect("receive cancellation");
            let request = wire::decode_client(
                &packet[..length],
                AncillaryMetadata::default(),
                Some(dimensions()),
            )
            .expect("decode cancellation");
            assert!(matches!(request.message, ClientMessage::CancelTouchId));
            assert_eq!(session.pending.len(), 1);
            let ack = wire::encode_service(
                &Envelope {
                    request_id: request.request_id,
                    message: ServiceMessage::Ack,
                },
                Some(dimensions()),
            )
            .expect("encode acknowledgement");
            hardware.send(&ack).expect("deliver acknowledgement");
            let ack = connection
                .receive_service(Some(dimensions()))
                .expect("receive acknowledgement");
            session
                .handle(ack, &connection)
                .expect("consume acknowledgement");
            assert!(session.pending.is_empty());
            assert_eq!(session.overlay_state, Some(OverlayState::Authenticate));
        }
    }

    #[test]
    fn cancellation_request_is_typed_and_ack_is_cosmetic_neutral() {
        let mut session = session();
        session.set_overlay(Some(OverlayState::Authenticate), None);
        let request = cancellation_request(71);
        let packet =
            wire::encode_client(&request, Some(dimensions())).expect("encode typed cancellation");
        let request =
            wire::decode_client(&packet, AncillaryMetadata::default(), Some(dimensions()))
                .expect("decode typed cancellation");
        assert!(matches!(request.message, ClientMessage::CancelTouchId));

        let connection = inert_connection();
        session
            .pending
            .insert(request.request_id, PendingRequest::CancelTouchId);
        session
            .handle(
                Envelope {
                    request_id: request.request_id,
                    message: ServiceMessage::Ack,
                },
                &connection,
            )
            .expect("cancellation delivery acknowledgement");
        assert_eq!(session.overlay_state, Some(OverlayState::Authenticate));
        assert!(!session.pending.contains_key(&request.request_id));
    }

    #[test]
    fn submit_ack_release_and_typed_error_complete_owned_state() {
        let mut session = session();
        let connection = inert_connection();
        session.pending.insert(
            7,
            PendingRequest::Submit {
                frame_id: FIRST_FRAME_ID,
            },
        );
        session.in_flight = Some(InFlightFrame {
            frame_id: FIRST_FRAME_ID,
            acknowledged: false,
        });
        session.dirty = false;

        session
            .handle(
                Envelope {
                    request_id: 7,
                    message: ServiceMessage::Ack,
                },
                &connection,
            )
            .expect("accept matching submit Ack");
        assert_eq!(
            session.in_flight,
            Some(InFlightFrame {
                frame_id: FIRST_FRAME_ID,
                acknowledged: true,
            })
        );
        session
            .handle(
                Envelope {
                    request_id: 0,
                    message: ServiceMessage::FrameReleased(wire::FrameReleased {
                        buffer_id: BUFFER_ID,
                        frame_id: FIRST_FRAME_ID,
                    }),
                },
                &connection,
            )
            .expect("accept matching frame release");
        assert_eq!(session.in_flight, None);

        session.pending.insert(8, PendingRequest::TapKeys);
        session
            .handle(
                Envelope {
                    request_id: 8,
                    message: ServiceMessage::Error(ErrorCode::ActionDenied),
                },
                &connection,
            )
            .expect("consume typed key rejection without reconnecting");
        assert!(!session.pending.contains_key(&8));

        session.overlay_state = Some(OverlayState::Retry);
        session.pending.insert(10, PendingRequest::CancelTouchId);
        session
            .handle(
                Envelope {
                    request_id: 10,
                    message: ServiceMessage::Error(ErrorCode::ActionDenied),
                },
                &connection,
            )
            .expect("consume typed cancellation rejection without reconnecting");
        assert!(!session.pending.contains_key(&10));
        assert_eq!(session.overlay_state, Some(OverlayState::Retry));

        session.pending.insert(9, PendingRequest::Register);
        assert_eq!(
            session.handle(
                Envelope {
                    request_id: 9,
                    message: ServiceMessage::Error(ErrorCode::InvalidBuffer),
                },
                &connection,
            ),
            Err(BuiltinRendererError::ServiceRejected)
        );
    }

    #[test]
    fn mismatched_release_is_a_hard_protocol_failure() {
        let mut session = session();
        let connection = inert_connection();
        session.in_flight = Some(InFlightFrame {
            frame_id: 4,
            acknowledged: true,
        });

        assert_eq!(
            session.handle(
                Envelope {
                    request_id: 0,
                    message: ServiceMessage::FrameReleased(wire::FrameReleased {
                        buffer_id: BUFFER_ID,
                        frame_id: 5,
                    }),
                },
                &connection,
            ),
            Err(BuiltinRendererError::Protocol)
        );
    }

    #[test]
    fn fn_transition_redraws_and_completed_tap_maps_to_typed_function_key() {
        let mut interpreter = new_interpreter();
        assert_eq!(
            interpreter
                .ingest(&input(1, true, Vec::new()), None)
                .expect("Fn transition"),
            InputOutcome {
                redraw: true,
                actions: Vec::new(),
                cancel_touch_id: false,
            }
        );
        assert!(interpreter.fn_pressed());
        assert_eq!(
            interpreter
                .ingest(&input(2, true, vec![contact(4, 15, 8)]), None)
                .expect("function press")
                .actions,
            []
        );
        assert_eq!(
            interpreter
                .ingest(&input(3, true, Vec::new()), None)
                .expect("function release")
                .actions,
            [StockAction::Function(FunctionKey::F1)]
        );
    }

    #[test]
    fn escape_remains_active_without_fn_and_function_regions_do_not() {
        let mut interpreter = new_interpreter();
        interpreter
            .ingest(&input(1, false, vec![contact(1, 4, 8)]), None)
            .expect("Escape press");
        assert_eq!(
            interpreter
                .ingest(&input(2, false, Vec::new()), None)
                .expect("Escape release")
                .actions,
            [StockAction::Escape]
        );
        interpreter
            .ingest(&input(3, false, vec![contact(2, 15, 8)]), None)
            .expect("inactive function press");
        // without fn the touch reaches the main page key (Tools) under it, never a function key
        assert_eq!(
            interpreter
                .ingest(&input(4, false, Vec::new()), None)
                .expect("inactive function release")
                .actions,
            [StockAction::OpenPage(Page::Tools)]
        );
    }

    #[test]
    fn drag_does_not_emit_a_key_and_duplicate_slot_taps_are_deduplicated() {
        let mut interpreter = new_interpreter();
        interpreter
            .ingest(&input(1, true, vec![contact(1, 15, 8)]), None)
            .expect("Fn press");
        interpreter
            .ingest(&input(2, true, vec![contact(1, 80, 8)]), None)
            .expect("drag");
        assert!(
            interpreter
                .ingest(&input(3, true, Vec::new()), None)
                .expect("drag release")
                .actions
                .is_empty()
        );

        interpreter
            .ingest(
                &input(4, true, vec![contact(2, 15, 8), contact(3, 16, 8)]),
                None,
            )
            .expect("two presses");
        assert_eq!(
            interpreter
                .ingest(&input(5, true, Vec::new()), None)
                .expect("two releases")
                .actions,
            [StockAction::Function(FunctionKey::F1)]
        );
    }

    #[test]
    fn a_horizontal_swipe_on_the_middle_of_the_main_page_opens_the_shortcuts() {
        // the synthetic display is 130 px wide: the middle of the main page is x 44..100
        let mut interpreter = new_interpreter();
        interpreter.ingest(&input(1, false, vec![contact(1, 48, 10)]), None).expect("press");
        let mut opened = Vec::new();
        for (time, x) in [(2, 52), (3, 56), (4, 60), (5, 64)] {
            opened.extend(interpreter.ingest(&input(time, false, vec![contact(1, x, 10)]), None).expect("drag").actions);
        }
        interpreter.ingest(&input(6, false, Vec::new()), None).expect("release");
        assert_eq!(opened, [StockAction::OpenPage(Page::Shortcuts)]);
        // a short wobble, or a swipe starting on the left keys, opens nothing
        interpreter.ingest(&input(7, false, vec![contact(1, 48, 10)]), None).expect("press");
        let wobble = interpreter.ingest(&input(8, false, vec![contact(1, 51, 10)]), None).expect("wobble");
        assert!(!wobble.actions.contains(&StockAction::OpenPage(Page::Shortcuts)));
        interpreter.ingest(&input(9, false, Vec::new()), None).expect("release");
        interpreter.ingest(&input(10, false, vec![contact(1, 18, 10)]), None).expect("press");
        let left = interpreter.ingest(&input(11, false, vec![contact(1, 40, 10)]), None).expect("drag");
        assert!(!left.actions.contains(&StockAction::OpenPage(Page::Shortcuts)));
    }

    #[test]
    fn a_long_press_on_the_plexamp_reading_is_cancelled_without_a_tap() {
        let dimensions = DisplayDimensions::new(2_170, 60).expect("native dimensions");
        let stock = StockBar::new(2_170, 60, StockCapabilities::default())
            .unwrap()
            .with_plexamp(true);
        let mut interpreter = InputInterpreter::new(dimensions, stock).expect("input interpreter");
        // the meter starts at 1218 on the main bar
        let held = |time| input(time, false, vec![contact(1, 1_925, 30)]);
        interpreter.ingest(&held(1), None).expect("press");
        assert_eq!(interpreter.pressed, Some(StockAction::OpenPage(Page::Player)));
        assert_eq!(interpreter.take_long_press(Duration::from_millis(200)), None);
        assert_eq!(interpreter.take_long_press(Duration::from_millis(600)), Some(Page::System));
        interpreter.set_stock(stock.with_page(Page::System));
        interpreter.ingest(&held(700_000_000), None).expect("still held");
        let release = interpreter.ingest(&input(800_000_000, false, Vec::new()), None).expect("release");
        assert!(release.actions.is_empty());
        // a short touch still opens Plexamp
        let mut interpreter = InputInterpreter::new(dimensions, stock).expect("input interpreter");
        interpreter.ingest(&held(1), None).expect("press");
        let release = interpreter.ingest(&input(100_000_000, false, Vec::new()), None).expect("release");
        assert_eq!(release.actions, [StockAction::OpenPage(Page::Player)]);
    }

    #[test]
    fn a_long_press_on_the_forecast_opens_the_weather_page_without_a_tap() {
        let dimensions = DisplayDimensions::new(2_170, 60).expect("native dimensions");
        let stock = StockBar::new(2_170, 60, StockCapabilities::default())
            .unwrap()
            .with_forecast(true);
        let mut interpreter = InputInterpreter::new(dimensions, stock).expect("input interpreter");
        let held = |time| input(time, false, vec![contact(1, 900, 30)]);
        interpreter.ingest(&held(1), None).expect("press");
        assert_eq!(interpreter.pressed, Some(StockAction::AnimateWeather));
        assert_eq!(interpreter.take_long_press(Duration::from_millis(200)), None);
        assert_eq!(interpreter.take_long_press(Duration::from_millis(600)), Some(Page::Weather));
    }

    #[test]
    fn a_long_press_on_the_agenda_opens_the_system_page_without_a_tap() {
        let dimensions = DisplayDimensions::new(2_170, 60).expect("native dimensions");
        let stock = StockBar::new(2_170, 60, StockCapabilities::default())
            .unwrap()
            .with_agenda(true);
        let mut interpreter = InputInterpreter::new(dimensions, stock).expect("input interpreter");
        let held = |time| input(time, false, vec![contact(1, 1_925, 30)]);
        interpreter.ingest(&held(1), None).expect("press");
        assert_eq!(interpreter.pressed, Some(StockAction::OpenCalendar));
        assert_eq!(interpreter.take_long_press(Duration::from_millis(200)), None);
        assert_eq!(interpreter.take_long_press(Duration::from_millis(600)), Some(Page::System));
        interpreter.set_stock(stock.with_page(Page::System));
        interpreter.ingest(&held(700_000_000), None).expect("still held");
        let release = interpreter.ingest(&input(800_000_000, false, Vec::new()), None).expect("release");
        assert!(release.actions.is_empty());
        // a single short touch does nothing: the agenda opens on a double tap
        let mut interpreter = InputInterpreter::new(dimensions, stock).expect("input interpreter");
        interpreter.ingest(&held(1), None).expect("press");
        let release = interpreter.ingest(&input(100_000_000, false, Vec::new()), None).expect("release");
        assert!(release.actions.is_empty());
        // a bounce 30 ms later is not the second tap
        interpreter.ingest(&held(110_000_000), None).expect("bounce press");
        let release = interpreter.ingest(&input(130_000_000, false, Vec::new()), None).expect("bounce release");
        assert!(release.actions.is_empty());
        interpreter.ingest(&held(300_000_000), None).expect("second press");
        let release = interpreter.ingest(&input(350_000_000, false, Vec::new()), None).expect("second release");
        assert_eq!(release.actions, [StockAction::OpenCalendar]);
        // two taps too far apart: still nothing
        let mut interpreter = InputInterpreter::new(dimensions, stock).expect("input interpreter");
        interpreter.ingest(&held(1), None).expect("press");
        interpreter.ingest(&input(100_000_000, false, Vec::new()), None).expect("release");
        interpreter.ingest(&held(800_000_000), None).expect("late press");
        let release = interpreter.ingest(&input(900_000_000, false, Vec::new()), None).expect("late release");
        assert!(release.actions.is_empty());
    }

    #[test]
    fn a_drag_on_the_waveform_scrubs_then_seeks_once_on_release() {
        let dimensions = DisplayDimensions::new(2_170, 60).expect("native dimensions");
        let stock = StockBar::new(2_170, 60, StockCapabilities::default())
            .unwrap()
            .with_page(Page::Player);
        let mut interpreter = InputInterpreter::new(dimensions, stock).expect("input interpreter");
        let mut actions = Vec::new();
        for (time, x) in [(1, 900), (20_000_000, 1_000), (40_000_000, 1_150)] {
            actions.extend(
                interpreter
                    .ingest(&input(time, false, vec![contact(1, x, 30)]), None)
                    .expect("drag")
                    .actions,
            );
        }
        assert!(!actions.is_empty());
        assert!(actions.iter().all(|action| matches!(action, StockAction::PlayerScrub(_))));
        let StockAction::PlayerScrub(last) = *actions.last().unwrap() else { unreachable!() };
        let release = interpreter.ingest(&input(60_000_000, false, Vec::new()), None).expect("release");
        assert_eq!(release.actions, [StockAction::Player(PlayerOp::Seek(last))]);
        assert!(interpreter.scrub.is_none());
    }

    #[test]
    fn the_clipboard_strip_follows_the_finger_and_a_wobbly_tap_still_copies() {
        let dimensions = DisplayDimensions::new(2_170, 60).expect("native dimensions");
        let stock = StockBar::new(2_170, 60, StockCapabilities::default())
            .unwrap()
            .with_page(Page::Clipboard)
            .with_clip_scroll(100);
        let mut interpreter = InputInterpreter::new(dimensions, stock).expect("input interpreter");
        let mut actions = Vec::new();
        for (time, x) in [(1, 1_600), (20_000_000, 1_500), (40_000_000, 1_350)] {
            actions.extend(
                interpreter
                    .ingest(&input(time, false, vec![contact(1, x, 30)]), None)
                    .expect("sweep")
                    .actions,
            );
        }
        actions.extend(interpreter.ingest(&input(60_000_000, false, Vec::new()), None).expect("release").actions);
        // the scroll follows the finger, 250 px to the left from 100; nothing is copied
        assert_eq!(actions.last(), Some(&StockAction::ClipboardScroll(350)));
        assert!(actions.iter().all(|action| matches!(action, StockAction::ClipboardScroll(_))));
        assert!(interpreter.clip_swipe.is_none());
        // a tap that slides 20 px (past the gesture threshold) still copies its entry
        let stock = stock.with_clip_scroll(0);
        let mut interpreter = InputInterpreter::new(dimensions, stock).expect("input interpreter");
        let mut actions = Vec::new();
        for (time, x) in [(100_000_000, 500), (120_000_000, 520)] {
            actions.extend(
                interpreter
                    .ingest(&input(time, false, vec![contact(1, x, 30)]), None)
                    .expect("wobble")
                    .actions,
            );
        }
        actions.extend(interpreter.ingest(&input(140_000_000, false, Vec::new()), None).expect("release").actions);
        assert_eq!(actions, [StockAction::CopyClipboard(0)]);
        // a clean tap copies once
        let mut interpreter = InputInterpreter::new(dimensions, stock).expect("input interpreter");
        interpreter.ingest(&input(200_000_000, false, vec![contact(1, 800, 30)]), None).expect("press");
        let release = interpreter.ingest(&input(260_000_000, false, Vec::new()), None).expect("release");
        assert_eq!(release.actions, [StockAction::CopyClipboard(1)]);
    }

    #[test]
    fn only_changed_pixels_are_sent_and_identical_frames_are_skipped() {
        let dimensions = dimensions();
        // stride wider than the row: padding bytes never count as damage
        let stride = 130 * 4 + 8;
        let previous = vec![0_u8; stride as usize * 20];
        assert_eq!(frame_damage(&[], &previous, stride, dimensions), Some(Vec::new()));
        assert_eq!(frame_damage(&previous, &previous, stride, dimensions), None);
        let mut padded = previous.clone();
        padded[130 * 4] = 1;
        assert_eq!(frame_damage(&previous, &padded, stride, dimensions), None);
        let mut current = previous.clone();
        let pixel = |x: usize, y: usize| y * stride as usize + x * 4;
        current[pixel(7, 3) + 2] = 9;
        current[pixel(2, 11)] = 9;
        current[pixel(40, 5) + 1] = 9;
        assert_eq!(
            frame_damage(&previous, &current, stride, dimensions),
            Some(vec![t1_touchbar_hw::frame_state::DamageRectangle {
                x: 2,
                y: 3,
                width: 39,
                height: 9,
            }])
        );
    }

    #[test]
    fn bouncing_contacts_of_one_press_toggle_once_but_function_keys_repeat() {
        let dimensions = dimensions();
        let stock = StockBar::new(
            dimensions.width(),
            dimensions.height(),
            StockCapabilities::AUDIO,
        )
        .unwrap()
        .with_page(Page::Volume);
        let mut interpreter = InputInterpreter::new(dimensions, stock).expect("input interpreter");
        let tap =
            |interpreter: &mut InputInterpreter, id: u8, at_ms: u64, x: u32, fn_pressed: bool| {
                interpreter
                    .ingest(
                        &input(at_ms * 1_000_000, fn_pressed, vec![contact(id, x, 10)]),
                        None,
                    )
                    .expect("press");
                interpreter
                    .ingest(
                        &input((at_ms + 40) * 1_000_000, fn_pressed, Vec::new()),
                        None,
                    )
                    .expect("release")
                    .actions
            };
        // mute key of the volume page (native 278..418 → 17..25 of 130): one finger seen as
        // three contacts, then a new press
        let mut mutes = 0;
        for (id, at_ms) in [(1, 0), (2, 120), (3, 260), (4, 900)] {
            mutes += tap(&mut interpreter, id, at_ms, 21, false)
                .iter()
                .filter(|action| **action == StockAction::ToggleMute)
                .count();
        }
        assert_eq!(mutes, 2);
        // F1 twice in a row stays two key presses
        assert_eq!(
            tap(&mut interpreter, 5, 2_000, 15, true),
            [StockAction::Function(FunctionKey::F1)]
        );
        assert_eq!(
            tap(&mut interpreter, 6, 2_100, 15, true),
            [StockAction::Function(FunctionKey::F1)]
        );
    }

    #[test]
    fn cancellation_on_press_deduplicates_contacts_and_never_repeats_on_release() {
        let active = Some(OverlayState::Authenticate);
        let mut interpreter = new_interpreter();
        let outcome = interpreter
            .ingest(
                &input(1, false, vec![contact(1, 24, 10), contact(2, 25, 10)]),
                active,
            )
            .expect("two overlay presses");
        assert!(outcome.cancel_touch_id);
        assert!(outcome.actions.is_empty());
        let outcome = interpreter
            .ingest(&input(2, false, Vec::new()), active)
            .expect("two overlay releases");
        assert!(!outcome.cancel_touch_id);
        assert!(outcome.actions.is_empty());

        let mut absent = new_interpreter();
        absent
            .ingest(&input(1, false, vec![contact(1, 24, 10)]), None)
            .expect("press without overlay");
        assert!(
            !absent
                .ingest(&input(2, false, Vec::new()), None)
                .expect("release without overlay")
                .cancel_touch_id
        );

        let mut label = new_interpreter();
        assert!(
            label
                .ingest(&input(1, false, vec![contact(1, 60, 10)]), active)
                .expect("label press")
                .cancel_touch_id
        );
        assert!(
            !label
                .ingest(&input(2, false, Vec::new()), active)
                .expect("label release")
                .cancel_touch_id
        );

        let mut dragged = new_interpreter();
        assert!(
            dragged
                .ingest(&input(1, false, vec![contact(1, 24, 10)]), active)
                .expect("overlay press")
                .cancel_touch_id
        );
        dragged
            .ingest(&input(2, false, vec![contact(1, 80, 10)]), active)
            .expect("overlay drag");
        assert!(
            !dragged
                .ingest(&input(3, false, Vec::new()), active)
                .expect("drag release")
                .cancel_touch_id
        );

        let mut function_row = new_interpreter();
        assert!(
            function_row
                .ingest(&input(1, true, vec![contact(1, 80, 8)]), active)
                .expect("function press")
                .cancel_touch_id
        );
        let outcome = function_row
            .ingest(&input(2, true, Vec::new()), active)
            .expect("function release");
        assert!(!outcome.cancel_touch_id);
        assert!(outcome.actions.is_empty());
    }

    #[test]
    fn held_contact_cannot_cancel_a_new_overlay_and_escape_stays_available() {
        let mut interpreter = new_interpreter();
        let held = vec![contact(1, 80, 10)];
        assert!(
            interpreter
                .ingest(
                    &input(1, false, held.clone()),
                    Some(OverlayState::Authenticate)
                )
                .unwrap()
                .cancel_touch_id
        );
        assert!(
            !interpreter
                .ingest(&input(2, false, held.clone()), None)
                .unwrap()
                .cancel_touch_id
        );
        assert!(
            !interpreter
                .ingest(&input(3, false, held), Some(OverlayState::Approve))
                .unwrap()
                .cancel_touch_id
        );
        assert!(
            !interpreter
                .ingest(&input(4, false, Vec::new()), Some(OverlayState::Approve))
                .unwrap()
                .cancel_touch_id
        );

        let outcome = interpreter
            .ingest(
                &input(5, false, vec![contact(2, 4, 10)]),
                Some(OverlayState::Authenticate),
            )
            .unwrap();
        assert!(!outcome.cancel_touch_id);
        let outcome = interpreter
            .ingest(
                &input(6, false, Vec::new()),
                Some(OverlayState::Authenticate),
            )
            .unwrap();
        assert!(!outcome.cancel_touch_id);
        assert_eq!(outcome.actions, [StockAction::Escape]);
    }

    #[test]
    fn held_page_keys_do_not_repeat_and_open_their_page_once_on_release() {
        let dimensions = dimensions();
        let stock = StockBar::new(
            dimensions.width(),
            dimensions.height(),
            StockCapabilities::DISPLAY_BRIGHTNESS,
        )
        .unwrap();
        let mut interpreter = InputInterpreter::new(dimensions, stock).unwrap();
        let held = contact(1, 20, 8);

        interpreter
            .ingest_at(&input(1, false, vec![held]), None, Duration::ZERO)
            .unwrap();
        assert_eq!(
            interpreter.pressed(),
            Some(StockAction::OpenPage(Page::Lights))
        );
        assert_eq!(interpreter.take_repeat(HOLD_REPEAT_DELAY), None);
        assert_eq!(
            interpreter.take_repeat(HOLD_REPEAT_DELAY + HOLD_REPEAT_INTERVAL),
            None
        );
    }

    #[test]
    fn request_ids_skip_zero_and_pending_values_after_wrap() {
        let mut ids = RequestIds { next: u32::MAX };
        let mut pending = BTreeMap::new();
        pending.insert(u32::MAX, PendingRequest::TapKeys);

        assert_eq!(ids.next(&pending), Ok(1));
        assert_eq!(ids.next(&pending), Ok(2));
    }

    #[test]
    fn every_stock_action_has_the_exact_wire_key() {
        let expected = [
            (StockAction::Escape, KeyCode::Escape),
            (StockAction::Function(FunctionKey::F1), KeyCode::F1),
            (StockAction::Function(FunctionKey::F2), KeyCode::F2),
            (StockAction::Function(FunctionKey::F3), KeyCode::F3),
            (StockAction::Function(FunctionKey::F4), KeyCode::F4),
            (StockAction::Function(FunctionKey::F5), KeyCode::F5),
            (StockAction::Function(FunctionKey::F6), KeyCode::F6),
            (StockAction::Function(FunctionKey::F7), KeyCode::F7),
            (StockAction::Function(FunctionKey::F8), KeyCode::F8),
            (StockAction::Function(FunctionKey::F9), KeyCode::F9),
            (StockAction::Function(FunctionKey::F10), KeyCode::F10),
            (StockAction::Function(FunctionKey::F11), KeyCode::F11),
            (StockAction::Function(FunctionKey::F12), KeyCode::F12),
        ];
        for (action, key) in expected {
            assert_eq!(action_key(action), Some(key));
        }
    }
}
