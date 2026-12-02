//! Main-page agenda and weather: « key value » lines written by `t1-agenda`
//! in `$XDG_RUNTIME_DIR/t1-agenda` (every 5 min, rewritten only when they change).
//!
//! The renderer only stats the file on its main-page tick and parses it again
//! when its modification time moves; the relative label (« Dans 25 min », « En
//! cours ») is computed here from the wall clock, so the bar changes at most
//! once a minute.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// Longest title kept (characters); the drawing elides further.
const TITLE_MAX: usize = 64;
/// Below this delay the start is shown as « Dans N min ».
const SOON_SECONDS: u64 = 60 * 60;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WeatherIcon {
    Clear,
    ClearNight,
    FewClouds,
    FewCloudsNight,
    Overcast,
    Fog,
    Showers,
    Snow,
    Storm,
}

impl WeatherIcon {
    /// The condition in words, for the weather page.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Clear | Self::ClearNight => "Dégagé",
            Self::FewClouds | Self::FewCloudsNight => "Éclaircies",
            Self::Overcast => "Couvert",
            Self::Fog => "Brouillard",
            Self::Showers => "Averses",
            Self::Snow => "Neige",
            Self::Storm => "Orage",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "clear" => Self::Clear,
            "clear-night" => Self::ClearNight,
            "few-clouds" => Self::FewClouds,
            "few-clouds-night" => Self::FewCloudsNight,
            "overcast" => Self::Overcast,
            "fog" => Self::Fog,
            "showers" => Self::Showers,
            "snow" => Self::Snow,
            "storm" => Self::Storm,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgendaEvent {
    /// Unix seconds.
    pub start: u64,
    pub end: u64,
    /// Day and time as the helper wrote them (« Demain 15:00 », « 15:00 »).
    pub when: String,
    pub title: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Weather {
    pub celsius: i16,
    pub icon: WeatherIcon,
}

/// Weather details for the weather page; each value is `None` when the helper had none.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WeatherDetail {
    /// Feels-like temperature, °C.
    pub feels: Option<i16>,
    /// Relative humidity, %.
    pub humidity: Option<u8>,
    /// Wind speed, km/h, and the direction it blows from, degrees.
    pub wind_kmh: Option<u16>,
    pub wind_deg: Option<u16>,
    /// Rain now, tenths of a millimetre, and the chance of rain within the hour, %.
    pub rain_tenths: Option<u16>,
    pub rain_pct: Option<u8>,
    /// Today: lowest and highest temperature, °C.
    pub day_min: Option<i16>,
    pub day_max: Option<i16>,
    /// Today: total rain, tenths of a millimetre, and the highest chance of rain, %.
    pub day_rain_tenths: Option<u16>,
    pub day_rain_pct: Option<u8>,
}

/// One forecast hour: label as written (« 18h »), temperature and condition.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Forecast {
    pub label: String,
    pub celsius: i16,
    pub icon: WeatherIcon,
}

/// At most this many forecast hours are kept.
pub const FORECAST_MAX: usize = 3;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AgendaInfo {
    pub event: Option<AgendaEvent>,
    pub weather: Option<Weather>,
    /// Forecast in a few hours (`t1-agenda`: +3, +6, +9 h).
    pub forecast: Vec<Forecast>,
    /// Ressenti, humidité, vent et pluie (page météo).
    pub detail: WeatherDetail,
    /// Wall clock in whole minutes (Unix), for the relative label.
    pub minute: u64,
    /// Weather animation under way: milliseconds since it started (set by the renderer).
    pub animation_ms: Option<u32>,
}

impl AgendaInfo {
    /// Nothing to show: the main page keeps the system meter.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.event.is_none() && self.weather.is_none() && self.forecast.is_empty()
    }

    /// Event line, relative to `minute`; `None` once the event has ended.
    #[must_use]
    pub fn event_text(&self) -> Option<String> {
        let event = self.event.as_ref()?;
        let now = self.minute * 60;
        if now >= event.end {
            return None;
        }
        let when = if now >= event.start {
            "En cours".to_owned()
        } else if event.start - now <= SOON_SECONDS {
            format!("Dans {} min", (event.start - now).div_ceil(60))
        } else {
            event.when.clone()
        };
        Some(format!("{when} · {}", event.title))
    }
}

/// Parses the helper's lines; unknown keys and bad values are ignored.
#[must_use]
pub fn parse(text: &str) -> AgendaInfo {
    let (mut start, mut end, mut when, mut title) = (None, None, None, None);
    let (mut celsius, mut icon) = (None, None);
    let mut detail = WeatherDetail::default();
    let mut forecast = Vec::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(' ') else { continue };
        let value = value.trim();
        match key {
            "event_start" => start = value.parse::<u64>().ok(),
            "event_end" => end = value.parse::<u64>().ok(),
            "event_when" => when = Some(value.to_owned()),
            "event_title" => title = Some(value.chars().take(TITLE_MAX).collect::<String>()),
            "weather_temp" => celsius = value.parse::<i16>().ok(),
            "weather_icon" => icon = WeatherIcon::from_name(value),
            "weather_day" => {
                let parts: Vec<Option<i64>> = value.split_whitespace().map(|part| part.parse().ok()).collect();
                let at = |index: usize| parts.get(index).copied().flatten();
                detail.day_min = at(0).and_then(|v| i16::try_from(v).ok());
                detail.day_max = at(1).and_then(|v| i16::try_from(v).ok());
                detail.day_rain_tenths = at(2).and_then(|v| u16::try_from(v).ok());
                detail.day_rain_pct = at(3).and_then(|v| u8::try_from(v).ok());
            }
            "weather_feels" => {
                let (feels, humidity) = pair(value);
                detail.feels = feels.and_then(|v| i16::try_from(v).ok());
                detail.humidity = humidity.and_then(|v| u8::try_from(v).ok());
            }
            "weather_wind" => {
                let (kmh, deg) = pair(value);
                detail.wind_kmh = kmh.and_then(|v| u16::try_from(v).ok());
                detail.wind_deg = deg.and_then(|v| u16::try_from(v).ok());
            }
            "weather_rain" => {
                let (tenths, pct) = pair(value);
                detail.rain_tenths = tenths.and_then(|v| u16::try_from(v).ok());
                detail.rain_pct = pct.and_then(|v| u8::try_from(v).ok());
            }
            "forecast" if forecast.len() < FORECAST_MAX => {
                let mut parts = value.split_whitespace();
                if let (Some(label), Some(Ok(celsius)), Some(Some(icon))) = (
                    parts.next(),
                    parts.next().map(str::parse::<i16>),
                    parts.next().map(WeatherIcon::from_name),
                ) {
                    forecast.push(Forecast {
                        label: label.chars().take(4).collect(),
                        celsius,
                        icon,
                    });
                }
            }
            _ => {}
        }
    }
    let event = match (start, end, title) {
        (Some(start), Some(end), Some(title)) if end > start => Some(AgendaEvent {
            start,
            end,
            when: when.unwrap_or_default(),
            title,
        }),
        _ => None,
    };
    let weather = match (celsius, icon) {
        (Some(celsius), Some(icon)) => Some(Weather { celsius, icon }),
        _ => None,
    };
    AgendaInfo {
        event,
        weather,
        forecast,
        detail,
        minute: 0,
        animation_ms: None,
    }
}

/// Two integers of a helper line (« 14 315 »); `-` or junk gives `None`.
fn pair(value: &str) -> (Option<i64>, Option<i64>) {
    let mut parts = value.split_whitespace().map(|part| part.parse::<i64>().ok());
    (parts.next().flatten(), parts.next().flatten())
}

/// Reads the helper's file again only when its modification time changes.
#[derive(Debug, Default)]
pub struct AgendaReader {
    path: Option<PathBuf>,
    stamp: Option<SystemTime>,
    parsed: AgendaInfo,
}

impl AgendaReader {
    #[must_use]
    pub fn new() -> Self {
        Self {
            path: std::env::var_os("XDG_RUNTIME_DIR").map(|dir| PathBuf::from(dir).join("t1-agenda")),
            ..Self::default()
        }
    }

    /// Current agenda with the minute filled from the wall clock.
    pub fn read(&mut self) -> AgendaInfo {
        if let Some(path) = &self.path {
            let stamp = std::fs::metadata(path).and_then(|meta| meta.modified()).ok();
            if stamp != self.stamp {
                self.stamp = stamp;
                self.parsed = std::fs::read_to_string(path).map(|text| parse(&text)).unwrap_or_default();
            }
        }
        let minute = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs() / 60);
        AgendaInfo {
            minute,
            ..self.parsed.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "event_start 1796133600\nevent_end 1796137200\nevent_when Demain 15:00\n\
        event_title Point Hebdo\nweather_temp -3\nweather_icon showers\nunknown x\n\
        forecast 18h 4 overcast\nforecast 21h -1 clear-night\nforecast bad x y\n";

    #[test]
    fn parses_event_and_weather() {
        let info = parse(SAMPLE);
        let event = info.event.as_ref().unwrap();
        assert_eq!((event.start, event.end), (1_796_133_600, 1_796_137_200));
        assert_eq!(event.when, "Demain 15:00");
        assert_eq!(event.title, "Point Hebdo");
        assert_eq!(
            info.weather,
            Some(Weather {
                celsius: -3,
                icon: WeatherIcon::Showers
            })
        );
        assert_eq!(info.forecast.len(), 2);
        assert_eq!(info.forecast[1].label, "21h");
        assert_eq!(info.forecast[1].celsius, -1);
        assert_eq!(info.forecast[1].icon, WeatherIcon::ClearNight);
        assert!(parse("").is_empty());
        assert!(parse("weather_temp 4\nweather_icon unknown\n").weather.is_none());
    }

    #[test]
    fn parses_the_weather_details() {
        let info = parse("weather_temp 7\nweather_icon showers\nweather_feels 5 93\nweather_wind 14 315\nweather_rain 2 40\n");
        assert_eq!(
            info.detail,
            WeatherDetail {
                feels: Some(5),
                humidity: Some(93),
                wind_kmh: Some(14),
                wind_deg: Some(315),
                rain_tenths: Some(2),
                rain_pct: Some(40),
                ..WeatherDetail::default()
            }
        );
        assert_eq!(info.weather.map(|weather| weather.icon.label()), Some("Averses"));
        let day = parse("weather_day 2 9 34 80\n").detail;
        assert_eq!((day.day_min, day.day_max, day.day_rain_tenths, day.day_rain_pct), (Some(2), Some(9), Some(34), Some(80)));
        // a missing or unreadable value stays unknown, the others are kept
        let partial = parse("weather_wind - 315\nweather_rain 2 x\n");
        assert_eq!(partial.detail.wind_kmh, None);
        assert_eq!(partial.detail.wind_deg, Some(315));
        assert_eq!(partial.detail.rain_tenths, Some(2));
        assert_eq!(partial.detail.rain_pct, None);
    }

    #[test]
    fn labels_follow_the_clock() {
        let mut info = parse(SAMPLE);
        info.minute = (1_796_133_600 - 2 * 3600) / 60;
        assert_eq!(info.event_text().unwrap(), "Demain 15:00 · Point Hebdo");
        info.minute = (1_796_133_600 - 25 * 60) / 60;
        assert_eq!(info.event_text().unwrap(), "Dans 25 min · Point Hebdo");
        info.minute = 1_796_133_600 / 60 + 5;
        assert_eq!(info.event_text().unwrap(), "En cours · Point Hebdo");
        info.minute = 1_796_137_200 / 60;
        assert_eq!(info.event_text(), None);
    }
}
