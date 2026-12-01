//! Antialiased mask composition for the built-in Boot Camp-style surface.

use crate::framebuffer::{FramebufferError, Rectangle, Rgb, Xrgb8888Frame};
use crate::stock_icons;
use crate::stock_labels::AlphaMask;

const SAMPLE_GRID: u32 = 4;
const SAMPLE_COUNT: u32 = SAMPLE_GRID * SAMPLE_GRID;
const NATIVE_PLATE_HEIGHT: u32 = 60;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
// The « down » glyphs belonged to the former step keys; kept with the generated masks.
#[allow(dead_code)]
pub(crate) enum Symbol {
    DisplayDown,
    DisplayUp,
    KeyboardDown,
    KeyboardUp,
    Previous,
    PlayPause,
    Play,
    Pause,
    Apps,
    Close,
    Next,
    Mute,
    VolumeDown,
    VolumeUp,
    Mic,
    MicOff,
    Speakers,
    Headphones,
    Bluetooth,
    Night,
    Keyboard,
    Effects,
    Cpu,
    Battery,
    Call,
    HangUp,
    Camera,
    CameraOff,
    Clipboard,
    Heart,
    HeartOutline,
    Shuffle,
    Repeat,
    RepeatOne,
    Queue,
    Radio,
    More,
    Calendar,
    WeatherClear,
    WeatherClearNight,
    WeatherFewClouds,
    WeatherFewCloudsNight,
    WeatherOvercast,
    WeatherFog,
    WeatherShowers,
    WeatherSnow,
    WeatherStorm,
    Timer,
    Screenshot,
    Record,
}

/// Horizontal placement of a text run inside its bounds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Align {
    Left,
    Center,
    Right,
}

/// Writes `text` in the embedded font, vertically centred in `bounds`.
/// Returns the drawn width (0 when nothing fits).
pub(crate) fn draw_text(
    frame: &mut Xrgb8888Frame<'_>,
    bounds: Rectangle,
    text: &str,
    color: Rgb,
    align: Align,
) -> Result<u32, FramebufferError> {
    let height = crate::overlay_font::LINE_HEIGHT;
    if text.is_empty() || bounds.width == 0 || bounds.height < height {
        return Ok(0);
    }
    let (width, mask) = text_mask(text, bounds.width);
    if width == 0 {
        return Ok(0);
    }
    let x = match align {
        Align::Left => bounds.x,
        Align::Center => bounds.x + (bounds.width - width) / 2,
        Align::Right => bounds.x + bounds.width - width,
    };
    frame.blend_mask(
        Rectangle {
            x,
            y: bounds.y + (bounds.height - height) / 2,
            width,
            height,
        },
        &mask,
        color,
    )?;
    Ok(width)
}

/// Rounded plate shaded from `top` to `bottom`, one blended row at a time.
pub(crate) fn draw_gradient_plate(
    frame: &mut Xrgb8888Frame<'_>,
    bounds: Rectangle,
    radius: u32,
    top: Rgb,
    bottom: Rgb,
) -> Result<(), FramebufferError> {
    let mask = rounded_mask(bounds.width, bounds.height, radius);
    let row_length = usize::try_from(bounds.width).unwrap_or(0);
    let span = bounds.height.saturating_sub(1).max(1);
    for (row, alpha) in (0..bounds.height).zip(mask.chunks_exact(row_length)) {
        let mix = |from: u8, to: u8| {
            let value = (u32::from(from) * (span - row) + u32::from(to) * row + span / 2) / span;
            u8::try_from(value).unwrap_or(u8::MAX)
        };
        frame.blend_mask(
            Rectangle {
                y: bounds.y + row,
                height: 1,
                ..bounds
            },
            alpha,
            Rgb {
                red: mix(top.red, bottom.red),
                green: mix(top.green, bottom.green),
                blue: mix(top.blue, bottom.blue),
            },
        )?;
    }
    Ok(())
}

/// Rounded-rectangle coverage, computed once per size: plates are redrawn on every
/// frame (the system meter refreshes the bar every second or two) and their
/// 16-sample antialiasing was most of the renderer's CPU time.
fn rounded_mask(width: u32, height: u32, radius: u32) -> std::rc::Rc<[u8]> {
    thread_local! {
        static CACHE: std::cell::RefCell<std::collections::HashMap<(u32, u32, u32), std::rc::Rc<[u8]>>> =
            std::cell::RefCell::new(std::collections::HashMap::new());
    }
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() > 256 {
            cache.clear();
        }
        cache
            .entry((width, height, radius))
            .or_insert_with(|| rounded_mask_uncached(width, height, radius).into())
            .clone()
    })
}

fn rounded_mask_uncached(width: u32, height: u32, radius: u32) -> Vec<u8> {
    let radius = f64::from(radius.min(width / 2).min(height / 2));
    rasterize(width, height, |x, y| {
        let left = radius;
        let right = f64::from(width) - radius;
        let top = radius;
        let bottom = f64::from(height) - radius;
        if (x >= left && x <= right) || (y >= top && y <= bottom) {
            return true;
        }
        let center_x = if x < left { left } else { right };
        let center_y = if y < top { top } else { bottom };
        let dx = x - center_x;
        let dy = y - center_y;
        dx * dx + dy * dy <= radius * radius
    })
}

pub(crate) fn draw_label(
    frame: &mut Xrgb8888Frame<'_>,
    bounds: Rectangle,
    label: AlphaMask,
    color: Rgb,
) -> Result<(), FramebufferError> {
    draw_label_with_opacity(frame, bounds, label, color, u8::MAX)
}

pub(crate) fn draw_label_with_opacity(
    frame: &mut Xrgb8888Frame<'_>,
    bounds: Rectangle,
    label: AlphaMask,
    color: Rgb,
    opacity: u8,
) -> Result<(), FramebufferError> {
    let width = scaled_dimension(label.width, bounds.height, bounds.width);
    let height = scaled_dimension(label.height, bounds.height, bounds.height);
    let mut pixels = resize_mask(label, width, height);
    if opacity != u8::MAX {
        for alpha in &mut pixels {
            *alpha = u8::try_from((u16::from(*alpha) * u16::from(opacity) + 127) / 255)
                .unwrap_or(u8::MAX);
        }
    }
    frame.blend_mask(
        Rectangle {
            x: bounds.x + (bounds.width - width) / 2,
            y: bounds.y + (bounds.height - height) / 2,
            width,
            height,
        },
        &pixels,
        color,
    )
}

/// Full-color launcher icon (straight-alpha RGBA), loaded at runtime.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AppIcon {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl AppIcon {
    /// Parses `width:u32le height:u32le` followed by RGBA rows.
    #[must_use]
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let width = u32::from_le_bytes(bytes.get(0..4)?.try_into().ok()?);
        let height = u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?);
        let rgba = bytes.get(8..)?.to_vec();
        let valid = (1..=NATIVE_PLATE_HEIGHT).contains(&width)
            && (1..=NATIVE_PLATE_HEIGHT).contains(&height)
            && rgba.len() == usize::try_from(width * height * 4).ok()?;
        valid.then_some(Self {
            width,
            height,
            rgba,
        })
    }
}

/// Centers a launcher icon in `bounds`, skipped when it does not fit.
pub(crate) fn draw_app_icon(
    frame: &mut Xrgb8888Frame<'_>,
    bounds: Rectangle,
    icon: &AppIcon,
) -> Result<(), FramebufferError> {
    if icon.width > bounds.width || icon.height > bounds.height {
        return Ok(());
    }
    frame.blend_rgba(
        Rectangle {
            x: bounds.x + (bounds.width - icon.width) / 2,
            y: bounds.y + (bounds.height - icon.height) / 2,
            width: icon.width,
            height: icon.height,
        },
        &icon.rgba,
    )
}

/// Antialiased filled circle of `size` pixels.
pub(crate) fn rounded_dot(size: u32) -> Vec<u8> {
    let radius = f64::from(size) / 2.0;
    rasterize(size, size, |x, y| {
        let dx = x - radius;
        let dy = y - radius;
        dx * dx + dy * dy <= radius * radius
    })
}

/// Lays `text` out in the embedded font as one alpha mask (`width`, pixels),
/// cut with an ellipsis to fit `max_width`; unknown characters become `?`.
pub(crate) fn text_mask(text: &str, max_width: u32) -> (u32, Vec<u8>) {
    let glyph = |ch: char| {
        crate::overlay_font::GLYPHS
            .iter()
            .find(|(c, _, _)| *c == ch)
            .or_else(|| crate::overlay_font::GLYPHS.iter().find(|(c, _, _)| *c == '?'))
            .map(|(_, width, pixels)| (*width, *pixels))
    };
    let mut glyphs: Vec<(u32, &[u8])> = text.chars().filter_map(glyph).collect();
    let total = |glyphs: &[(u32, &[u8])]| glyphs.iter().map(|(width, _)| width).sum::<u32>();
    if total(&glyphs) > max_width {
        let ellipsis = glyph('…');
        let room = max_width.saturating_sub(ellipsis.map_or(0, |(width, _)| width));
        while !glyphs.is_empty() && total(&glyphs) > room {
            glyphs.pop();
        }
        glyphs.extend(ellipsis);
    }
    let width = total(&glyphs);
    let height = crate::overlay_font::LINE_HEIGHT;
    let mut mask = vec![0_u8; usize::try_from(width * height).unwrap_or(0)];
    let mut left = 0_u32;
    for (glyph_width, pixels) in glyphs {
        for row in 0..height {
            for column in 0..glyph_width {
                let source = usize::try_from(row * glyph_width + column).unwrap_or(0);
                let target = usize::try_from(row * width + left + column).unwrap_or(0);
                mask[target] = pixels[source];
            }
        }
        left += glyph_width;
    }
    (width, mask)
}

pub(crate) fn draw_symbol(
    frame: &mut Xrgb8888Frame<'_>,
    bounds: Rectangle,
    symbol: Symbol,
    color: Rgb,
) -> Result<(), FramebufferError> {
    let mask = match symbol {
        Symbol::DisplayDown => stock_icons::DISPLAY_DOWN,
        Symbol::DisplayUp => stock_icons::DISPLAY_UP,
        Symbol::KeyboardDown => stock_icons::KEYBOARD_DOWN,
        Symbol::KeyboardUp => stock_icons::KEYBOARD_UP,
        Symbol::Previous => stock_icons::PREVIOUS,
        Symbol::PlayPause => stock_icons::PLAY_PAUSE,
        Symbol::Play => stock_icons::PLAY,
        Symbol::Pause => stock_icons::PAUSE,
        Symbol::Apps => stock_icons::APPS,
        Symbol::Close => stock_icons::CLOSE,
        Symbol::Next => stock_icons::NEXT,
        Symbol::Mute => stock_icons::MUTE,
        Symbol::VolumeDown => stock_icons::VOLUME_DOWN,
        Symbol::VolumeUp => stock_icons::VOLUME_UP,
        Symbol::Mic => stock_icons::MIC,
        Symbol::MicOff => stock_icons::MIC_OFF,
        Symbol::Speakers => stock_icons::SPEAKERS,
        Symbol::Headphones => stock_icons::HEADPHONES,
        Symbol::Bluetooth => stock_icons::BLUETOOTH,
        Symbol::Night => stock_icons::NIGHT,
        Symbol::Keyboard => stock_icons::KEYBOARD,
        Symbol::Effects => stock_icons::EFFECTS,
        Symbol::Cpu => stock_icons::CPU,
        Symbol::Battery => stock_icons::BATTERY,
        Symbol::Call => stock_icons::CALL,
        Symbol::HangUp => stock_icons::HANG_UP,
        Symbol::Camera => stock_icons::CAMERA,
        Symbol::CameraOff => stock_icons::CAMERA_OFF,
        Symbol::Clipboard => stock_icons::CLIPBOARD,
        Symbol::Heart => stock_icons::HEART,
        Symbol::HeartOutline => stock_icons::HEART_OUTLINE,
        Symbol::Shuffle => stock_icons::SHUFFLE,
        Symbol::Repeat => stock_icons::REPEAT,
        Symbol::RepeatOne => stock_icons::REPEAT_ONE,
        Symbol::Queue => stock_icons::QUEUE,
        Symbol::Radio => stock_icons::RADIO,
        Symbol::More => stock_icons::MORE,
        Symbol::Calendar => stock_icons::CALENDAR,
        Symbol::WeatherClear => stock_icons::WEATHER_CLEAR,
        Symbol::WeatherClearNight => stock_icons::WEATHER_CLEAR_NIGHT,
        Symbol::WeatherFewClouds => stock_icons::WEATHER_FEW_CLOUDS,
        Symbol::WeatherFewCloudsNight => stock_icons::WEATHER_FEW_CLOUDS_NIGHT,
        Symbol::WeatherOvercast => stock_icons::WEATHER_OVERCAST,
        Symbol::WeatherFog => stock_icons::WEATHER_FOG,
        Symbol::WeatherShowers => stock_icons::WEATHER_SHOWERS,
        Symbol::WeatherSnow => stock_icons::WEATHER_SNOW,
        Symbol::WeatherStorm => stock_icons::WEATHER_STORM,
        Symbol::Timer => stock_icons::TIMER,
        Symbol::Screenshot => stock_icons::SCREENSHOT,
        Symbol::Record => stock_icons::RECORD,
    };
    draw_label(frame, bounds, mask, color)
}

fn scaled_dimension(native: u32, plate_height: u32, maximum: u32) -> u32 {
    u32::try_from(
        (u64::from(native) * u64::from(plate_height)).div_ceil(u64::from(NATIVE_PLATE_HEIGHT)),
    )
    .unwrap_or(maximum)
    .clamp(1, maximum)
}

fn resize_mask(label: AlphaMask, width: u32, height: u32) -> Vec<u8> {
    let mut output = vec![0_u8; usize::try_from(u64::from(width) * u64::from(height)).unwrap_or(0)];
    for y in 0..height {
        let source_y = (u64::from(y) * u64::from(label.height) / u64::from(height))
            .min(u64::from(label.height - 1));
        for x in 0..width {
            let source_x = (u64::from(x) * u64::from(label.width) / u64::from(width))
                .min(u64::from(label.width - 1));
            let source = usize::try_from(source_y * u64::from(label.width) + source_x).unwrap_or(0);
            let destination =
                usize::try_from(u64::from(y) * u64::from(width) + u64::from(x)).unwrap_or(0);
            output[destination] = label.pixels[source];
        }
    }
    output
}

fn rasterize(width: u32, height: u32, contains: impl Fn(f64, f64) -> bool) -> Vec<u8> {
    let mut mask = vec![0_u8; usize::try_from(u64::from(width) * u64::from(height)).unwrap_or(0)];
    for y in 0..height {
        for x in 0..width {
            let mut covered = 0_u32;
            for sample_y in 0..SAMPLE_GRID {
                for sample_x in 0..SAMPLE_GRID {
                    let sample_x =
                        f64::from(x) + (f64::from(sample_x) + 0.5) / f64::from(SAMPLE_GRID);
                    let sample_y =
                        f64::from(y) + (f64::from(sample_y) + 0.5) / f64::from(SAMPLE_GRID);
                    covered += u32::from(contains(sample_x, sample_y));
                }
            }
            let index =
                usize::try_from(u64::from(y) * u64::from(width) + u64::from(x)).unwrap_or(0);
            mask[index] =
                u8::try_from((covered * 255 + SAMPLE_COUNT / 2) / SAMPLE_COUNT).unwrap_or(255);
        }
    }
    mask
}
