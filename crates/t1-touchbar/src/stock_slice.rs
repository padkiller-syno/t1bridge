//! Dependency-free Boot Camp-style default Touch Bar surface.

use std::{error::Error, fmt};

use crate::framebuffer::{FramebufferError, Rectangle, Rgb, Xrgb8888Frame};
use crate::gesture::{DisplayContact, Gesture};
use crate::stock_art::{self, AppIcon, Symbol};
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
pub struct StockCapabilities(u8);

impl StockCapabilities {
    pub const DISPLAY_BRIGHTNESS: Self = Self(1);
    pub const KEYBOARD_BACKLIGHT: Self = Self(2);
    pub const AUDIO: Self = Self(4);
    pub const MEDIA: Self = Self(8);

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
    /// Launches the configured application at this index.
    LaunchApp(u8),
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Control {
    DisplayDown,
    DisplayUp,
    KeyboardDown,
    KeyboardUp,
    MediaPrevious,
    MediaPlayPause,
    MediaNext,
    Mute,
    VolumeDown,
    VolumeUp,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct NativeControl {
    control: Control,
    x: u32,
    width: u32,
}

const NORMAL_CONTROLS: [NativeControl; 10] = [
    NativeControl {
        control: Control::DisplayDown,
        x: 194,
        width: 182,
    },
    NativeControl {
        control: Control::DisplayUp,
        x: 384,
        width: 182,
    },
    NativeControl {
        control: Control::KeyboardDown,
        x: 602,
        width: 182,
    },
    NativeControl {
        control: Control::KeyboardUp,
        x: 792,
        width: 182,
    },
    NativeControl {
        control: Control::MediaPrevious,
        x: 1_010,
        width: 182,
    },
    NativeControl {
        control: Control::MediaPlayPause,
        x: 1_200,
        width: 182,
    },
    NativeControl {
        control: Control::MediaNext,
        x: 1_390,
        width: 182,
    },
    NativeControl {
        control: Control::Mute,
        x: 1_608,
        width: 182,
    },
    NativeControl {
        control: Control::VolumeDown,
        x: 1_798,
        width: 182,
    },
    NativeControl {
        control: Control::VolumeUp,
        x: 1_988,
        width: 182,
    },
];

/// Index ranges of `NORMAL_CONTROLS` drawn together as one capsule.
const CONTROL_GROUPS: [(usize, usize); 4] = [(0, 2), (2, 4), (4, 7), (7, 10)];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LaidOutControl {
    control: Control,
    bounds: Rectangle,
}

/// Pure fixed-geometry layout and hit testing for the maintained default.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StockBar {
    width: u32,
    height: u32,
    capabilities: StockCapabilities,
    app_count: u8,
    apps_open: bool,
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
                apps_open: false,
            })
        }
    }

    /// Same bar with `count` launcher entries; the page opens only with entries.
    #[must_use]
    pub const fn with_apps(self, count: u8, open: bool) -> Self {
        Self {
            app_count: count,
            apps_open: open && count > 0,
            ..self
        }
    }

    #[must_use]
    pub const fn apps_open(self) -> bool {
        self.apps_open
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
        if frame.width() != self.width || frame.height() != self.height {
            return Err(StockSliceError::FrameGeometryMismatch);
        }
        frame.clear(BACKGROUND);
        if fn_held {
            self.render_function_row(frame, pressed)
        } else {
            self.render_normal_row(frame, levels, pressed, apps)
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
        if fn_held {
            return self.function_hit_test(x, y);
        }
        if contains(self.escape_bounds(), x, y) {
            return Some(StockAction::Escape);
        }
        if self.apps_open {
            if contains(self.apps_close_bounds(), x, y) {
                return Some(StockAction::ToggleApps);
            }
            return (0..self.app_count)
                .find(|index| contains(self.app_slot(*index), x, y))
                .map(StockAction::LaunchApp);
        }
        self.normal_controls()
            .into_iter()
            .find(|item| self.control_available(item.control) && contains(item.bounds, x, y))
            .map(|item| control_action(item.control))
    }

    fn render_normal_row(
        self,
        frame: &mut Xrgb8888Frame<'_>,
        levels: StockLevels,
        pressed: Option<StockAction>,
        apps: &[AppIcon],
    ) -> Result<(), StockSliceError> {
        self.draw_plate(
            frame,
            self.escape_bounds(),
            CAPSULE_RADIUS,
            StockAction::Escape,
            pressed,
        )?;
        stock_art::draw_label(frame, self.escape_bounds(), stock_labels::ESC, LABEL)?;
        if self.apps_open {
            let key = self.apps_close_bounds();
            self.draw_plate(frame, key, CAPSULE_RADIUS, StockAction::ToggleApps, pressed)?;
            stock_art::draw_symbol(frame, key, Symbol::Close, LABEL)?;
            return self.render_apps(frame, pressed, apps);
        }
        let controls = self.normal_controls();
        for (first, end) in CONTROL_GROUPS {
            let members: Vec<LaidOutControl> = controls[first..end]
                .iter()
                .copied()
                .filter(|item| self.control_visible(item.control))
                .collect();
            let (Some(head), Some(tail)) = (members.first(), members.last()) else {
                continue;
            };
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
                let action = control_action(item.control);
                let playing =
                    item.control == Control::MediaPlayPause && matches!(levels.playing, Some(true));
                let highlight = match (pressed == Some(action), playing) {
                    (true, false) => Some((PRESSED_TOP, PRESSED_BOTTOM)),
                    (true, true) => Some((PLAYING_PRESSED_TOP, PLAYING_PRESSED_BOTTOM)),
                    (false, true) => Some((PLAYING_TOP, PLAYING_BOTTOM)),
                    (false, false) => None,
                };
                if let Some((top, bottom)) = highlight {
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
                }
                stock_art::draw_symbol(
                    frame,
                    item.bounds,
                    symbol_for(item.control, levels),
                    label_color(item.control, levels),
                )?;
            }
            if let Some((permille, fill)) = group_gauge(head.control, levels) {
                let track = self.draw_gauge(frame, capsule, permille, fill)?;
                if head.control == Control::DisplayDown && levels.auto_brightness == Some(false) {
                    self.draw_manual_dot(frame, track)?;
                }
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
                let symbol = if self.apps_open { Symbol::Close } else { Symbol::Apps };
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

    /// Escape plus F1-F12, and the launcher key after escape when apps exist.
    const fn function_slot_count(self) -> u32 {
        if self.app_count > 0 {
            FUNCTION_SLOT_COUNT + 1
        } else {
            FUNCTION_SLOT_COUNT
        }
    }

    const fn function_action(self, slot: u32) -> Option<StockAction> {
        match (self.app_count > 0, slot) {
            (true, 1) => Some(StockAction::ToggleApps),
            (true, 0) => function_action(0),
            (true, _) => function_action(slot - 1),
            (false, _) => function_action(slot),
        }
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

    fn normal_controls(self) -> Vec<LaidOutControl> {
        NORMAL_CONTROLS
            .into_iter()
            .map(|item| LaidOutControl {
                control: item.control,
                bounds: Rectangle {
                    x: self.scaled_x(item.x),
                    y: self.scaled_y(PLATE_Y),
                    width: self.scaled_x(item.width).max(1),
                    height: self.scaled_y(PLATE_HEIGHT).max(1),
                },
            })
            .collect()
    }

    const fn control_available(self, control: Control) -> bool {
        match control {
            Control::DisplayDown | Control::DisplayUp => self
                .capabilities
                .contains(StockCapabilities::DISPLAY_BRIGHTNESS),
            Control::KeyboardDown | Control::KeyboardUp => self
                .capabilities
                .contains(StockCapabilities::KEYBOARD_BACKLIGHT),
            Control::MediaPrevious | Control::MediaPlayPause | Control::MediaNext => {
                self.capabilities.contains(StockCapabilities::MEDIA)
            }
            Control::Mute | Control::VolumeDown | Control::VolumeUp => {
                self.capabilities.contains(StockCapabilities::AUDIO)
            }
        }
    }

    const fn control_visible(self, control: Control) -> bool {
        matches!(
            control,
            Control::MediaPrevious | Control::MediaPlayPause | Control::MediaNext
        ) || self.control_available(control)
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

fn scale(value: u32, extent: u32, native_extent: u32) -> u32 {
    u32::try_from(
        (u64::from(value) * u64::from(extent) + u64::from(native_extent) / 2)
            / u64::from(native_extent),
    )
    .unwrap_or(extent)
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

const fn control_action(control: Control) -> StockAction {
    match control {
        Control::DisplayDown => StockAction::StepDisplayBrightness(StepDirection::Down),
        Control::DisplayUp => StockAction::StepDisplayBrightness(StepDirection::Up),
        Control::KeyboardDown => StockAction::StepKeyboardBacklight(StepDirection::Down),
        Control::KeyboardUp => StockAction::StepKeyboardBacklight(StepDirection::Up),
        Control::MediaPrevious => StockAction::MediaPrevious,
        Control::MediaPlayPause => StockAction::MediaPlayPause,
        Control::MediaNext => StockAction::MediaNext,
        Control::Mute => StockAction::ToggleMute,
        Control::VolumeDown => StockAction::StepVolume(StepDirection::Down),
        Control::VolumeUp => StockAction::StepVolume(StepDirection::Up),
    }
}

/// Play/pause shows the action a tap will perform once MPRIS state is known.
const fn symbol_for(control: Control, levels: StockLevels) -> Symbol {
    match (control, levels.playing) {
        (Control::MediaPlayPause, Some(true)) => Symbol::Pause,
        (Control::MediaPlayPause, Some(false)) => Symbol::Play,
        _ => control_symbol(control),
    }
}

const fn label_color(control: Control, levels: StockLevels) -> Rgb {
    match control {
        Control::Mute if levels.muted => MUTED_LABEL,
        Control::Mute | Control::VolumeDown | Control::VolumeUp if levels.external_output => {
            EXTERNAL_OUTPUT_LABEL
        }
        Control::DisplayDown | Control::DisplayUp if levels.night_light => NIGHT_LIGHT_LABEL,
        Control::KeyboardDown | Control::KeyboardUp
            if matches!(levels.keyboard_backlight, Some(0)) =>
        {
            BACKLIGHT_OFF_LABEL
        }
        _ => LABEL,
    }
}

/// Gauge level and fill for the capsule that starts with `head`, if any.
const fn group_gauge(head: Control, levels: StockLevels) -> Option<(u16, Rgb)> {
    if let (Control::MediaPrevious, Some(progress)) = (head, levels.progress) {
        return Some((progress, PROGRESS_FILL));
    }
    let (level, fill) = match head {
        Control::DisplayDown => (levels.display_brightness, GAUGE_FILL),
        Control::KeyboardDown => (levels.keyboard_backlight, GAUGE_FILL),
        Control::Mute => (
            levels.volume,
            match levels.volume {
                _ if levels.muted => MUTED_LABEL,
                Some(volume) if volume > LOUD_VOLUME_PERCENT => LOUD_GAUGE_FILL,
                _ => GAUGE_FILL,
            },
        ),
        _ => (None, GAUGE_FILL),
    };
    match level {
        Some(level) => Some((level as u16 * 10, fill)),
        None => None,
    }
}

const fn control_symbol(control: Control) -> Symbol {
    match control {
        Control::DisplayDown => Symbol::DisplayDown,
        Control::DisplayUp => Symbol::DisplayUp,
        Control::KeyboardDown => Symbol::KeyboardDown,
        Control::KeyboardUp => Symbol::KeyboardUp,
        Control::MediaPrevious => Symbol::Previous,
        Control::MediaPlayPause => Symbol::PlayPause,
        Control::MediaNext => Symbol::Next,
        Control::Mute => Symbol::Mute,
        Control::VolumeDown => Symbol::VolumeDown,
        Control::VolumeUp => Symbol::VolumeUp,
    }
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
    fn launcher_key_follows_escape_in_the_fn_row_only() {
        let bar = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all())
            .unwrap()
            .with_apps(3, false);
        let key = bar.function_slot(1);
        assert_eq!(
            bar.action_for_gesture(tap(f64::from(key.x + key.width / 2), 30.0), true),
            Some(StockAction::ToggleApps)
        );
        let last = bar.function_slot(13);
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

    #[test]
    fn normal_row_uses_fixed_grouped_controls() {
        let bar = StockBar::new(NATIVE_WIDTH, NATIVE_HEIGHT, all()).unwrap();
        assert_eq!(bar.escape_bounds().x, 0);
        let items = bar.normal_controls();
        assert_eq!(items.len(), 10);
        assert_eq!(items[0].bounds.x, 194);
        assert_eq!(items[9].bounds.x + items[9].bounds.width, NATIVE_WIDTH);
        for item in items {
            let action = bar.action_at(
                DisplayContact::new(1, f64::from(item.bounds.x + item.bounds.width / 2), 30.0)
                    .unwrap(),
                false,
            );
            assert_eq!(action, Some(control_action(item.control)));
        }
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
        assert_eq!(full.normal_controls(), reduced.normal_controls());
        assert!(reduced.control_visible(Control::MediaPrevious));
        assert!(!reduced.control_available(Control::MediaPrevious));
        let media = full.normal_controls()[4].bounds;
        let contact = DisplayContact::new(
            1,
            f64::from(media.x + media.width / 2),
            f64::from(media.y + media.height / 2),
        )
        .unwrap();
        assert_eq!(
            full.action_at(contact, false),
            Some(StockAction::MediaPrevious)
        );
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
