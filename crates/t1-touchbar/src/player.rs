//! Plexamp page data: the provider's `plex-state` answer (« key value » lines
//! written by `t1-plexamp state`), parsed by the provider worker with its
//! covers loaded, then published for the renderer (text cannot cross in the
//! `Copy` desktop state).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::framebuffer::Rgb;
use crate::stock_art::AppIcon;

/// Covers are straight-alpha RGBA files of this height (`t1-plexamp`): square
/// for Plexamp, wider for a video thumbnail (16:9 gives 92 pixels).
pub const COVER_SIDE: u32 = 52;
/// Widest cover accepted.
pub const COVER_MAX_WIDTH: u32 = 96;
/// Queue entries shown on the queue page.
pub const QUEUE_ENTRIES: usize = 4;
/// Waveform points kept.
pub const WAVE_POINTS: usize = 96;
/// Covers kept in memory by the worker (current track + queue, with margin).
const COVER_CACHE: usize = 24;

/// Command sent to Plexamp (`plex-cmd`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlayerOp {
    PlayPause,
    Next,
    Previous,
    Shuffle,
    /// Off → whole queue → current track → off.
    Repeat,
    Love,
    /// Artist radio: the artist and similar ones from the library.
    Radio,
    /// Position in thousandths of the track.
    Seek(u16),
    /// Play queue item to jump to.
    Jump(u32),
}

impl PlayerOp {
    /// `plex-cmd` arguments.
    #[must_use]
    pub fn arguments(self) -> (&'static str, Option<String>) {
        match self {
            Self::PlayPause => ("playpause", None),
            Self::Next => ("next", None),
            Self::Previous => ("prev", None),
            Self::Shuffle => ("shuffle", None),
            Self::Repeat => ("repeat", None),
            Self::Love => ("love", None),
            Self::Radio => ("radio", None),
            Self::Seek(permille) => ("seek-permille", Some(permille.min(1_000).to_string())),
            Self::Jump(id) => ("jump", Some(id.to_string())),
        }
    }
}

/// Repeat mode of the play queue (Plex values: 0 off, 1 track, 2 whole queue).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Repeat {
    #[default]
    Off,
    One,
    All,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct QueueEntry {
    pub id: u32,
    pub title: String,
    pub artist: String,
    pub cover: Option<Arc<AppIcon>>,
}

/// Latest Plexamp state; `present` is false when Plexamp does not answer.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PlayerInfo {
    pub present: bool,
    pub playing: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// Position and length in milliseconds at the time of the poll.
    pub time_ms: u64,
    pub duration_ms: u64,
    pub shuffle: bool,
    pub repeat: Repeat,
    /// Loudness per point, 0..=255 (empty without the server).
    pub wave: Vec<u8>,
    pub queue: Vec<QueueEntry>,
    pub loved: bool,
    pub cover: Option<Arc<AppIcon>>,
    /// Dominant colour of the cover, for the played part of the waveform.
    pub accent: Option<Rgb>,
    /// The Plex server answered (waveform, queue, heart and radio available).
    pub server: bool,
}

impl PlayerInfo {
    /// Position in thousandths of the track.
    #[must_use]
    pub fn progress(&self, position_ms: u64) -> u16 {
        if self.duration_ms == 0 {
            return 0;
        }
        u16::try_from(position_ms.min(self.duration_ms) * 1_000 / self.duration_ms).unwrap_or(1_000)
    }
}

/// Reads the covers named by the state, keeping the decoded ones between polls.
#[derive(Debug, Default)]
pub struct CoverCache {
    covers: HashMap<PathBuf, Arc<AppIcon>>,
}

impl CoverCache {
    fn get(&mut self, path: &Path) -> Option<Arc<AppIcon>> {
        if let Some(icon) = self.covers.get(path) {
            return Some(Arc::clone(icon));
        }
        // only files written by t1-plexamp in its runtime directory
        if path.extension().is_none_or(|extension| extension != "rgba") {
            return None;
        }
        let rgba = fs::read(path).ok()?;
        let row = usize::try_from(COVER_SIDE * 4).ok()?;
        let width = u32::try_from(rgba.len() / row).ok()?;
        if rgba.len() % row != 0 || !(COVER_SIDE..=COVER_MAX_WIDTH).contains(&width) {
            return None;
        }
        if self.covers.len() >= COVER_CACHE {
            self.covers.clear();
        }
        let icon = Arc::new(AppIcon {
            width,
            height: COVER_SIDE,
            rgba,
        });
        self.covers.insert(path.to_owned(), Arc::clone(&icon));
        Some(icon)
    }
}

fn hex_color(value: &str) -> Option<Rgb> {
    if value.len() != 6 {
        return None;
    }
    let channel = |at: usize| u8::from_str_radix(value.get(at..at + 2)?, 16).ok();
    Some(Rgb {
        red: channel(0)?,
        green: channel(2)?,
        blue: channel(4)?,
    })
}

fn wave(value: &str) -> Vec<u8> {
    value
        .as_bytes()
        .chunks_exact(2)
        .filter_map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .take(WAVE_POINTS)
        .collect()
}

/// Parses `t1-plexamp state`; unknown keys are ignored.
pub fn parse(output: &[u8], covers: &mut CoverCache) -> PlayerInfo {
    let text = String::from_utf8_lossy(output);
    let mut info = PlayerInfo::default();
    for line in text.lines() {
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        match key {
            "state" => {
                info.present = value != "stopped";
                info.playing = value == "playing";
            }
            "title" => value.clone_into(&mut info.title),
            "artist" => value.clone_into(&mut info.artist),
            "album" => value.clone_into(&mut info.album),
            "time" => info.time_ms = value.parse().unwrap_or(0),
            "duration" => info.duration_ms = value.parse().unwrap_or(0),
            "shuffle" => info.shuffle = value == "1",
            "repeat" => {
                info.repeat = match value {
                    "1" => Repeat::One,
                    "2" => Repeat::All,
                    _ => Repeat::Off,
                }
            }
            "wave" => info.wave = wave(value),
            "loved" => info.loved = value == "1",
            "cover" => info.cover = covers.get(Path::new(value)),
            "accent" => info.accent = hex_color(value),
            "server" => info.server = value == "1",
            "queue" if info.queue.len() < QUEUE_ENTRIES => {
                let mut fields = value.split('\t');
                let (Some(id), Some(title), Some(artist), Some(cover)) =
                    (fields.next(), fields.next(), fields.next(), fields.next())
                else {
                    continue;
                };
                let Ok(id) = id.parse() else { continue };
                info.queue.push(QueueEntry {
                    id,
                    title: title.to_owned(),
                    artist: artist.to_owned(),
                    cover: (cover != "-").then(|| covers.get(Path::new(cover))).flatten(),
                });
            }
            _ => {}
        }
    }
    info
}

/// State read by the provider worker, with the moment of the poll (renderer clock
/// unknown here: the renderer stamps a change when it notices it).
static PLAYER: Mutex<Option<PlayerInfo>> = Mutex::new(None);

pub(crate) fn publish(info: PlayerInfo) {
    if let Ok(mut slot) = PLAYER.lock() {
        *slot = Some(info);
    }
}

/// Takes the latest published state, if a new one arrived since the last call.
#[must_use]
pub fn take() -> Option<PlayerInfo> {
    PLAYER.lock().ok().and_then(|mut slot| slot.take())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_state_lines() {
        let mut covers = CoverCache::default();
        let info = parse(
            b"state playing\ntitle Bad Romance\nartist Lady Gaga\ntime 1000\nduration 4000\nshuffle 1\n\
              repeat 2\nwave 00ff80\nqueue 12\tAnna\tBlankass\t-\nqueue x\tbad\tline\t-\nloved 1\n\
              accent ae7553\nserver 1\n",
            &mut covers,
        );
        assert!(info.present && info.playing && info.shuffle && info.loved && info.server);
        assert_eq!(info.title, "Bad Romance");
        assert_eq!(info.repeat, Repeat::All);
        assert_eq!(info.wave, [0, 255, 128]);
        assert_eq!(info.queue.len(), 1);
        assert_eq!(info.queue[0].id, 12);
        assert_eq!(info.accent, Some(Rgb { red: 0xae, green: 0x75, blue: 0x53 }));
        assert_eq!(info.progress(1000), 250);
        assert!(!parse(b"state stopped\n", &mut covers).present);
    }

    #[test]
    fn keeps_square_and_wide_covers_only() {
        let dir = std::env::temp_dir().join(format!("t1-cover-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut covers = CoverCache::default();
        for (width, kept) in [(52, true), (92, true), (40, false), (120, false)] {
            let path = dir.join(format!("{width}.rgba"));
            fs::write(&path, vec![0; usize::try_from(width * COVER_SIDE * 4).unwrap()]).unwrap();
            assert_eq!(covers.get(&path).map(|icon| icon.width), kept.then_some(width), "{width}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
