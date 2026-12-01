//! Desktop notifications seen by `t1-notify-watch` (a D-Bus monitor of the session
//! bus): it keeps the latest one in `$XDG_RUNTIME_DIR/t1-notification`, one line
//! `<ms>\t<app>\t<title>\t<body>\t<desktop-entry>`, and the bar shows it as a banner.

use std::path::Path;

/// One notification: `seq` is the emission time in milliseconds, it tells a new one apart.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Notification {
    pub seq: u64,
    pub app: String,
    pub summary: String,
    pub body: String,
    /// Desktop entry of the sender (what `open-notification` launches), may be empty.
    pub entry: String,
}

impl Notification {
    /// Parses the file content; `None` when it is empty or not made of the five fields.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let mut fields = text.trim_end_matches('\n').split('\t');
        let seq = fields.next()?.parse().ok()?;
        let app = fields.next()?.to_owned();
        let summary = fields.next()?.to_owned();
        let body = fields.next()?.to_owned();
        let entry = fields.next()?.to_owned();
        if summary.is_empty() && body.is_empty() {
            return None;
        }
        Some(Self { seq, app, summary, body, entry })
    }

    /// The latest notification written in `runtime`, if any.
    #[must_use]
    pub fn read(runtime: &Path) -> Option<Self> {
        Self::parse(&std::fs::read_to_string(runtime.join("t1-notification")).ok()?)
    }

    /// « app · title — body », the single line of the banner.
    #[must_use]
    pub fn banner_text(&self) -> String {
        let mut text = String::new();
        if !self.app.is_empty() {
            text.push_str(&self.app);
            text.push_str(" · ");
        }
        text.push_str(&self.summary);
        if !self.body.is_empty() {
            if !self.summary.is_empty() {
                text.push_str(" — ");
            }
            text.push_str(&self.body);
        }
        text.chars().take(90).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_gives_a_banner() {
        let line = "1796147969196\tCalendrier\tRéunion\tDans 5 minutes\torg.gnome.Calendar\n";
        let note = Notification::parse(line).unwrap();
        assert_eq!(note.seq, 1_796_147_969_196);
        assert_eq!(note.entry, "org.gnome.Calendar");
        assert_eq!(note.banner_text(), "Calendrier · Réunion — Dans 5 minutes");
    }

    #[test]
    fn empty_or_broken_lines_give_nothing() {
        assert_eq!(Notification::parse(""), None);
        assert_eq!(Notification::parse("12\tapp\t\t\t\n"), None);
        assert_eq!(Notification::parse("abc\ta\tb\tc\td"), None);
        assert_eq!(Notification::parse("12\ta\tb"), None);
    }

    #[test]
    fn the_banner_is_cut_to_one_line() {
        let note = Notification::parse(&format!("1\ta\t{}\t\t\n", "x".repeat(300))).unwrap();
        assert_eq!(note.banner_text().chars().count(), 90);
    }
}
