//! Per-application shortcuts of the shortcuts page. The GNOME extension `t1-osd`
//! writes the focused window's class in `$XDG_RUNTIME_DIR/t1-focus`;
//! `~/.config/t1bridge/shortcuts.conf` (`class<TAB>label<TAB>combo`, `*` = common)
//! gives the keys; `t1-shortcuts run N` sends the N-th one (same resolution there).

use std::path::Path;

/// Keys of the page.
pub const COUNT: usize = 5;

/// Labels of the shortcuts for `class`: its own lines first, then the common ones (`*`).
#[must_use]
pub fn resolve(config: &str, class: &str) -> Vec<String> {
    let rows: Vec<(&str, &str)> = config
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let (target, label, _combo) = (fields.next()?, fields.next()?, fields.next()?);
            Some((target, label))
        })
        .collect();
    let own = rows.iter().filter(|(target, _)| !class.is_empty() && *target == class);
    let common = rows.iter().filter(|(target, _)| *target == "*");
    own.chain(common).take(COUNT).map(|(_, label)| (*label).to_owned()).collect()
}

/// The shortcuts for the focused window, read from the runtime directory and the user's config.
#[must_use]
pub fn load(runtime: &Path, config: &Path) -> Vec<String> {
    let class = std::fs::read_to_string(runtime.join("t1-focus")).unwrap_or_default();
    let config = std::fs::read_to_string(config).unwrap_or_default();
    resolve(&config, class.lines().next().unwrap_or("").trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = "# commentaire\nfirefox\tOnglet\tctrl+t\nfirefox\tRecharger\tctrl+r\n*\tCopier\tctrl+c\n*\tColler\tctrl+v\n*\tAnnuler\tctrl+z\n*\tTout\tctrl+a\nmauvaise ligne\n";

    #[test]
    fn the_applications_lines_come_first_then_the_common_ones_up_to_five() {
        assert_eq!(resolve(CONFIG, "firefox"), ["Onglet", "Recharger", "Copier", "Coller", "Annuler"]);
    }

    #[test]
    fn an_unknown_or_unknown_class_gets_the_common_ones() {
        assert_eq!(resolve(CONFIG, "inconnu"), ["Copier", "Coller", "Annuler", "Tout"]);
        assert_eq!(resolve(CONFIG, ""), ["Copier", "Coller", "Annuler", "Tout"]);
        assert!(resolve("", "firefox").is_empty());
    }
}
