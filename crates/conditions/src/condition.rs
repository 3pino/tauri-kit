//! What stands before the `:` of a line: `android`, `not @kaz-win10`, `windows, linux`.

use std::fmt;

/// The system a list is read on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    Linux,
    Mac,
    Android,
}

impl Platform {
    /// The one this program was built for.
    pub const fn current() -> Self {
        if cfg!(target_os = "android") {
            Platform::Android
        } else if cfg!(windows) {
            Platform::Windows
        } else if cfg!(target_os = "macos") {
            Platform::Mac
        } else {
            Platform::Linux
        }
    }
}

/// The device a list is read on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub platform: Platform,
    /// Its name on the tailnet (the MagicDNS short name); None: not known.
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Term {
    Desktop,
    Mobile,
    Android,
    Windows,
    Linux,
    /// `@name`: the device of that name.
    Device(String),
    /// A word this version does not know.
    Unknown(String),
}

/// One or more terms of which one holds, or with `not`, none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Condition {
    pub not: bool,
    pub any: Vec<Term>,
}

/// The name without the `pinohub-` which Pinohub joins the tailnet under, unless the OS's Tailscale carries the
/// device: one device, either way.
fn plain(name: &str) -> &str {
    const PREFIX: &str = "pinohub-";
    match name.get(..PREFIX.len()) {
        Some(start) if start.eq_ignore_ascii_case(PREFIX) && name.len() > PREFIX.len() => {
            &name[PREFIX.len()..]
        }
        _ => name,
    }
}

/// Whether `name` can be a device's name.
fn is_device_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// A word which can be a term: two characters or more, so that a drive (`C:`) is none.
fn is_word(word: &str) -> bool {
    word.len() >= 2
        && word.starts_with(|c: char| c.is_ascii_alphabetic())
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn term(text: &str) -> Option<Term> {
    if let Some(name) = text.strip_prefix('@') {
        // a path or words with spaces are not meant as a name
        let other = name.contains(|c: char| c.is_whitespace() || c == '/' || c == '\\');
        return (!other).then(|| Term::Device(name.to_owned()));
    }
    if !is_word(text) {
        return None;
    }
    Some(match text.to_ascii_lowercase().as_str() {
        "desktop" => Term::Desktop,
        "mobile" => Term::Mobile,
        "android" => Term::Android,
        "windows" => Term::Windows,
        "linux" => Term::Linux,
        _ => Term::Unknown(text.to_owned()),
    })
}

impl Condition {
    /// The condition of `text`, what stands before the `:`; None: it is not written as one.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let (not, list) = match text.split_once(char::is_whitespace) {
            Some((word, rest)) if word.eq_ignore_ascii_case("not") => (true, rest.trim_start()),
            _ => (false, text),
        };
        let any = list
            .split(',')
            .map(|part| term(part.trim()))
            .collect::<Option<Vec<_>>>()?;
        Some(Self { not, any })
    }

    /// `@name`.
    pub fn device(name: &str) -> Self {
        Self {
            not: false,
            any: vec![Term::Device(name.to_owned())],
        }
    }

    /// Whether this version knows every term as written.
    pub fn is_known(&self) -> bool {
        self.any.iter().all(|term| match term {
            Term::Unknown(_) => false,
            Term::Device(name) => is_device_name(name),
            _ => true,
        })
    }

    /// The device names it names.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.any.iter().filter_map(|term| match term {
            Term::Device(name) => Some(name.as_str()),
            _ => None,
        })
    }

    /// Whether it holds on a device; None: that cannot be told.
    pub fn holds(&self, device: &Device) -> Option<bool> {
        let mut unknown = false;
        let mut found = false;
        for term in &self.any {
            let holds = match term {
                Term::Desktop => Some(device.platform != Platform::Android),
                Term::Mobile | Term::Android => Some(device.platform == Platform::Android),
                Term::Windows => Some(device.platform == Platform::Windows),
                Term::Linux => Some(device.platform == Platform::Linux),
                Term::Device(wanted) if is_device_name(wanted) => device
                    .name
                    .as_ref()
                    .map(|name| plain(name).eq_ignore_ascii_case(plain(wanted))),
                Term::Device(_) | Term::Unknown(_) => None,
            };
            match holds {
                Some(true) => found = true,
                Some(false) => {}
                None => unknown = true,
            }
        }
        let any = if found {
            Some(true)
        } else if unknown {
            None
        } else {
            Some(false)
        };
        any.map(|holds| holds != self.not)
    }

    /// Whether two conditions say the same: the order of the terms and the case of names aside.
    pub fn same(&self, other: &Self) -> bool {
        let key = |condition: &Self| {
            let mut terms: Vec<String> = condition
                .any
                .iter()
                .map(|term| term.to_string().to_ascii_lowercase())
                .collect();
            terms.sort();
            terms.dedup();
            terms
        };
        self.not == other.not && key(self) == key(other)
    }
}

impl fmt::Display for Term {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Term::Desktop => f.write_str("desktop"),
            Term::Mobile => f.write_str("mobile"),
            Term::Android => f.write_str("android"),
            Term::Windows => f.write_str("windows"),
            Term::Linux => f.write_str("linux"),
            Term::Device(name) => write!(f, "@{name}"),
            Term::Unknown(word) => f.write_str(word),
        }
    }
}

/// As it is written before the `:`.
impl fmt::Display for Condition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.not {
            f.write_str("not ")?;
        }
        for (i, term) in self.any.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            term.fmt(f)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(platform: Platform, name: Option<&str>) -> Device {
        Device {
            platform,
            name: name.map(str::to_owned),
        }
    }

    fn holds(condition: &str, on: &Device) -> Option<bool> {
        Condition::parse(condition).expect(condition).holds(on)
    }

    #[test]
    fn systems() {
        let phone = device(Platform::Android, Some("pixel-9a"));
        let pc = device(Platform::Windows, Some("kaz-win10"));
        let linux = device(Platform::Linux, Some("desk"));
        for (condition, on_phone, on_pc, on_linux) in [
            ("desktop", false, true, true),
            ("mobile", true, false, false),
            ("android", true, false, false),
            ("windows", false, true, false),
            ("Linux", false, false, true),
            ("windows, linux", false, true, true),
            ("not android", false, true, true),
            ("NOT windows,linux", true, false, false),
        ] {
            assert_eq!(holds(condition, &phone), Some(on_phone), "{condition}");
            assert_eq!(holds(condition, &pc), Some(on_pc), "{condition}");
            assert_eq!(holds(condition, &linux), Some(on_linux), "{condition}");
        }
    }

    #[test]
    fn names_are_compared_without_case() {
        let pc = device(Platform::Windows, Some("kaz-win10"));
        assert_eq!(holds("@Kaz-Win10", &pc), Some(true));
        assert_eq!(holds("not @kaz-win10", &pc), Some(false));
        assert_eq!(holds("@other", &pc), Some(false));
        assert_eq!(holds("android, @kaz-win10", &pc), Some(true));
    }

    #[test]
    fn pinohubs_prefix_makes_no_other_device() {
        for name in ["kaz-win10", "Pinohub-kaz-win10"] {
            let pc = device(Platform::Windows, Some(name));
            for written in ["@kaz-win10", "@pinohub-kaz-win10"] {
                assert_eq!(holds(written, &pc), Some(true), "{written} on {name}");
                assert_eq!(holds(&format!("not {written}"), &pc), Some(false));
            }
            assert_eq!(holds("@win10", &pc), Some(false));
        }
        let prefix_only = device(Platform::Linux, Some("pinohub"));
        assert_eq!(holds("@pinohub", &prefix_only), Some(true));
        assert_eq!(holds("@pinohub-", &prefix_only), Some(false));
    }

    #[test]
    fn what_cannot_be_told() {
        let unnamed = device(Platform::Android, None);
        assert_eq!(holds("@pixel-9a", &unnamed), None);
        assert_eq!(holds("not @pixel-9a", &unnamed), None);
        // one term which holds is enough
        assert_eq!(holds("android, @other", &unnamed), Some(true));
        assert_eq!(holds("not android, @other", &unnamed), Some(false));
        assert_eq!(holds("ios", &unnamed), None);
        assert_eq!(holds("not ios", &unnamed), None);
        assert_eq!(holds("@a.b", &device(Platform::Linux, Some("a"))), None);
    }

    #[test]
    fn what_is_not_a_condition() {
        for text in [
            "C",
            "?",
            "/proc",
            "*.a",
            "a b",
            "android,",
            "",
            "x.y",
            "@a/b",
            "@my phone",
        ] {
            assert_eq!(Condition::parse(text), None, "{text}");
        }
    }

    #[test]
    fn written_and_compared() {
        let condition = Condition::parse("Not  Windows ,@Desk").expect("condition");
        assert_eq!(condition.to_string(), "not windows, @Desk");
        assert!(condition.same(&Condition::parse("not @desk, windows").expect("condition")));
        assert!(!condition.same(&Condition::parse("windows, @desk").expect("condition")));
    }
}
