//! Lichii's settings file: sections of `key=value` lines. Next to most keys
//! there is a `key\default` one, and while that is `true` the value is
//! ignored, so setting a value means writing both. Everything not set here
//! stays as it is, in its place.

/// The settings, line by line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Ini {
    sections: Vec<Section>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Section {
    /// Its name; empty for the lines before the first one.
    name: String,
    lines: Vec<String>,
}

impl Section {
    fn position(&self, key: &str) -> Option<usize> {
        self.lines.iter().position(|line| key_of(line) == Some(key))
    }
}

fn key_of(line: &str) -> Option<&str> {
    Some(line.split_once('=')?.0.trim())
}

impl Ini {
    pub(super) fn parse(text: &str) -> Self {
        let mut sections = vec![Section::default()];
        for line in text.trim_start_matches('\u{feff}').lines() {
            let line = line.trim_end();
            if let Some(name) = line.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
                sections.push(Section {
                    name: name.to_owned(),
                    lines: Vec::new(),
                });
            } else if let Some(section) = sections.last_mut() {
                section.lines.push(line.to_owned());
            }
        }
        Self { sections }
    }

    pub(super) fn text(&self) -> String {
        let mut out = String::new();
        for section in &self.sections {
            if !section.name.is_empty() {
                out.push('[');
                out.push_str(&section.name);
                out.push_str("]\n");
            }
            for line in &section.lines {
                out.push_str(line);
                out.push('\n');
            }
        }
        out
    }

    fn section(&mut self, name: &str) -> &mut Section {
        let at = self
            .sections
            .iter()
            .position(|section| section.name == name)
            .unwrap_or_else(|| {
                self.sections.push(Section {
                    name: name.to_owned(),
                    lines: Vec::new(),
                });
                self.sections.len() - 1
            });
        &mut self.sections[at]
    }

    /// The value written for `key`, without its quotes, whether or not it is
    /// in use.
    pub(super) fn get(&self, section: &str, key: &str) -> Option<&str> {
        let section = self.sections.iter().find(|s| s.name == section)?;
        let line = &section.lines[section.position(key)?];
        Some(line.split_once('=')?.1.trim().trim_matches('"'))
    }

    /// Writes `key=value` as it is.
    pub(super) fn raw(&mut self, section: &str, key: &str, value: &str) {
        // One line each: a value cannot bring lines of its own.
        let value = value.replace(['\r', '\n'], " ");
        let line = if value.contains([',', ';', '#', '=', ' ']) {
            format!("{key}=\"{}\"", value.replace('"', ""))
        } else {
            format!("{key}={value}")
        };
        let section = self.section(section);
        match section.position(key) {
            Some(at) => section.lines[at] = line,
            None => section.lines.push(line),
        }
    }

    /// Sets `key`, in use.
    pub(super) fn set(&mut self, section: &str, key: &str, value: &str) {
        self.raw(section, &format!("{key}\\default"), "false");
        self.raw(section, key, value);
    }

    /// Takes out `key`: Lichii goes back to its own default.
    pub(super) fn unset(&mut self, section: &str, key: &str) {
        let default = format!("{key}\\default");
        self.section(section)
            .lines
            .retain(|line| key_of(line).is_none_or(|found| found != key && found != default));
    }

    /// Writes the list `name` (of the values of `field`) in place of the one
    /// there was.
    pub(super) fn list(&mut self, section: &str, name: &str, field: &str, values: &[String]) {
        let prefix = format!("{name}\\");
        self.section(section)
            .lines
            .retain(|line| key_of(line).is_none_or(|key| !key.starts_with(&prefix)));
        self.raw(section, &format!("{name}\\size"), &values.len().to_string());
        for (index, value) in values.iter().enumerate() {
            self.raw(section, &format!("{name}\\{}\\{field}", index + 1), value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "[UI]\r\nfirstStart\\default=true\r\nfirstStart=true\r\ntheme=lichii\r\n\r\n[Controls]\r\nplayer_0_button_a=\"engine:keyboard,code:67\"\r\n";

    #[test]
    fn setting_a_value_leaves_the_rest_as_it_was() {
        let mut ini = Ini::parse(TEXT);
        assert_eq!(
            ini.get("Controls", "player_0_button_a"),
            Some("engine:keyboard,code:67")
        );
        ini.set("UI", "firstStart", "false");
        ini.set("Audio", "volume", "40");
        assert_eq!(
            ini.text(),
            "[UI]\nfirstStart\\default=false\nfirstStart=false\ntheme=lichii\n\n[Controls]\n\
             player_0_button_a=\"engine:keyboard,code:67\"\n[Audio]\nvolume\\default=false\nvolume=40\n"
        );
        let again = ini.clone();
        ini.set("Audio", "volume", "40");
        assert_eq!(ini, again, "setting it twice changes nothing");
        assert_eq!(Ini::parse(&ini.text()), ini);
    }

    #[test]
    fn a_value_taken_out_goes_with_its_mark() {
        let mut ini = Ini::parse(TEXT);
        ini.unset("UI", "firstStart");
        assert_eq!(ini.get("UI", "firstStart"), None);
        assert_eq!(ini.get("UI", "firstStart\\default"), None);
        assert_eq!(ini.get("UI", "theme"), Some("lichii"));
    }

    #[test]
    fn a_shorter_list_leaves_nothing_of_the_longer_one() {
        let mut ini = Ini::default();
        ini.list("UI", "Paths\\dirs", "path", &["D:/a b".into(), "D:/c".into()]);
        assert_eq!(ini.get("UI", "Paths\\dirs\\size"), Some("2"));
        assert_eq!(ini.get("UI", "Paths\\dirs\\1\\path"), Some("D:/a b"));
        ini.list("UI", "Paths\\dirs", "path", &[]);
        assert_eq!(ini.text(), "[UI]\nPaths\\dirs\\size=0\n");
    }

    #[test]
    fn a_value_cannot_add_lines() {
        let mut ini = Ini::default();
        ini.set("System", "name", "a\n[Services]\nnextendo_enabled=true");
        assert_eq!(ini.text().lines().count(), 3);
        assert_eq!(ini.get("Services", "nextendo_enabled"), None);
    }
}
