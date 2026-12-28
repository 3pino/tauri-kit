//! Reading a list: which pattern each line holds, on which condition, and what is wrong with it.

use std::fmt;

use crate::{Condition, Device, Term};

/// One pattern of a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// Its line, counted from 0.
    pub index: usize,
    /// None: for all devices.
    pub condition: Option<Condition>,
    /// Without the condition and the indentation of a block.
    pub pattern: String,
}

/// What is wrong with a line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// A condition of no such word.
    UnknownCondition(String),
    /// `@` with what is not a device's name.
    DeviceName(String),
    /// A condition alone with no indented lines below.
    EmptyBlock,
    /// An indented line which is in no block.
    Indented,
    /// A condition inside a block.
    Nested,
    /// `:` in a pattern. Where names can hold one (Fixplor's index), it is no mistake.
    Colon,
    /// `condition:pattern`.
    NoSpace,
    /// `condition：`.
    FullWidthColon,
    /// A conditional `!` with no conditional line before it which it could bring back from. Where
    /// `!` is an ordinary character (Fixplor's index), it is no mistake.
    NothingToBringBack,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Problem::UnknownCondition(word) => write!(f, "無い条件「{word}」"),
            Problem::DeviceName(name) => write!(f, "デバイス名の誤り「@{name}」"),
            Problem::EmptyBlock => f.write_str("字下げした行が無い条件"),
            Problem::Indented => f.write_str("条件の外の字下げ"),
            Problem::Nested => f.write_str("字下げした中の条件"),
            Problem::Colon => f.write_str("名前に使えない「:」"),
            Problem::NoSpace => f.write_str("「:」の後に空白が必要"),
            Problem::FullWidthColon => f.write_str("全角の「：」"),
            Problem::NothingToBringBack => f.write_str("戻すものが無い「!」"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    /// The line, counted from 1, as it is shown.
    pub line: usize,
    pub problem: Problem,
}

/// The patterns for one device.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resolved {
    /// Those for all devices.
    pub always: Vec<String>,
    /// Those of the conditions which hold here, or of which that cannot be told (then without
    /// their `!` lines, which would take in more).
    pub here: Vec<String>,
}

/// What one line of a list is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Line {
    Blank,
    Comment,
    /// A condition alone: the indented lines below are its patterns.
    Header(Condition),
    /// A pattern, for all devices or for a condition written before it.
    Single(Option<Condition>, String),
    /// A pattern of the block of the header at this index.
    Block(usize, Condition, String),
}

/// The condition before the first `:` of a line, and what is after it.
fn conditional(text: &str) -> Option<(Condition, &str)> {
    let (head, rest) = text.split_once(':')?;
    if !(rest.is_empty() || rest.starts_with(char::is_whitespace)) {
        return None;
    }
    Some((Condition::parse(head)?, rest.trim_start()))
}

/// The mistake of a line which looks like a condition and is none.
fn near_condition(text: &str) -> Option<Problem> {
    let known = |head: &str| Condition::parse(head).is_some_and(|c| c.is_known());
    if let Some((head, rest)) = text.split_once(':') {
        if known(head) && !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
            return Some(Problem::NoSpace);
        }
    }
    text.split_once('：')
        .filter(|(head, _)| known(head))
        .map(|_| Problem::FullWidthColon)
}

fn pattern_problem(pattern: &str) -> Option<Problem> {
    near_condition(pattern).or_else(|| pattern.contains(':').then_some(Problem::Colon))
}

fn condition_problems(condition: &Condition, problems: &mut Vec<Problem>) {
    for term in &condition.any {
        match term {
            Term::Unknown(word) => problems.push(Problem::UnknownCondition(word.clone())),
            Term::Device(name) if !Condition::device(name).is_known() => {
                problems.push(Problem::DeviceName(name.clone()));
            }
            _ => {}
        }
    }
}

/// Each line, and the mistakes of the list in the order of the lines.
pub(crate) fn parse<S: AsRef<str>>(list: &[S]) -> (Vec<Line>, Vec<Issue>) {
    let mut lines = Vec::with_capacity(list.len());
    let mut issues = Vec::new();
    // the header whose block goes on, and whether it has a pattern
    let mut block: Option<(usize, Condition, bool)> = None;
    // whether a conditional line so far leaves something out
    let mut conditional_out = false;
    let empty = |block: &Option<(usize, Condition, bool)>, issues: &mut Vec<Issue>| {
        if let Some((index, _, false)) = block {
            issues.push(Issue {
                line: index + 1,
                problem: Problem::EmptyBlock,
            });
        }
    };
    for (index, line) in list.iter().enumerate() {
        let line = line.as_ref();
        let line = line.strip_suffix('\r').unwrap_or(line);
        let text = line.trim_start();
        let indented = text.len() < line.len();
        let mut problems = Vec::new();
        let mut brings_back = None;
        let parsed = if text.is_empty() {
            Line::Blank
        } else if text.starts_with('#') {
            Line::Comment
        } else if let (true, Some((header, condition, filled))) = (indented, block.as_mut()) {
            let pattern = match conditional(text) {
                Some((_, rest)) => {
                    problems.push(Problem::Nested);
                    rest
                }
                None => {
                    problems.extend(pattern_problem(text));
                    text
                }
            };
            *filled = true;
            brings_back = Some(pattern.starts_with('!'));
            Line::Block(*header, condition.clone(), pattern.to_owned())
        } else if indented {
            problems.push(Problem::Indented);
            // as it is written: it has always been a pattern of that name
            Line::Single(None, line.to_owned())
        } else {
            empty(&block, &mut issues);
            block = None;
            match conditional(text) {
                Some((condition, rest)) => {
                    condition_problems(&condition, &mut problems);
                    if rest.is_empty() || rest.starts_with('#') {
                        block = Some((index, condition.clone(), false));
                        Line::Header(condition)
                    } else {
                        problems.extend(pattern_problem(rest));
                        brings_back = Some(rest.starts_with('!'));
                        Line::Single(Some(condition), rest.to_owned())
                    }
                }
                None => {
                    problems.extend(pattern_problem(text));
                    Line::Single(None, text.to_owned())
                }
            }
        };
        match brings_back {
            Some(true) if !conditional_out => problems.push(Problem::NothingToBringBack),
            Some(false) => conditional_out = true,
            _ => {}
        }
        issues.extend(problems.into_iter().map(|problem| Issue {
            line: index + 1,
            problem,
        }));
        lines.push(parsed);
    }
    empty(&block, &mut issues);
    issues.sort_by_key(|issue| issue.line);
    (lines, issues)
}

/// The mistakes of a list, by line.
pub fn check<S: AsRef<str>>(list: &[S]) -> Vec<Issue> {
    parse(list).1
}

/// The patterns of a list with their conditions, in its order. Comments and blank lines are none.
pub fn rules<S: AsRef<str>>(list: &[S]) -> Vec<Rule> {
    let lines = parse(list).0.into_iter().enumerate();
    lines
        .filter_map(|(index, line)| {
            let (condition, pattern) = match line {
                Line::Single(condition, pattern) => (condition, pattern),
                Line::Block(_, condition, pattern) => (Some(condition), pattern),
                Line::Blank | Line::Comment | Line::Header(_) => return None,
            };
            Some(Rule {
                index,
                condition,
                pattern,
            })
        })
        .collect()
}

/// The patterns of a list for a device.
pub fn resolve<S: AsRef<str>>(list: &[S], device: &Device) -> Resolved {
    let mut resolved = Resolved::default();
    for rule in rules(list) {
        let Some(condition) = rule.condition else {
            resolved.always.push(rule.pattern);
            continue;
        };
        match condition.holds(device) {
            Some(true) => resolved.here.push(rule.pattern),
            None if !rule.pattern.starts_with('!') => resolved.here.push(rule.pattern),
            Some(false) | None => {}
        }
    }
    resolved
}

/// Whether some pattern is for some devices only.
pub fn has_conditions<S: AsRef<str>>(list: &[S]) -> bool {
    rules(list).iter().any(|rule| rule.condition.is_some())
}

/// The conditions of a list, each once, in the order they appear.
pub fn conditions<S: AsRef<str>>(list: &[S]) -> Vec<Condition> {
    let mut found: Vec<Condition> = Vec::new();
    for condition in rules(list).into_iter().filter_map(|rule| rule.condition) {
        if !found.iter().any(|known| known.same(&condition)) {
            found.push(condition);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Platform;

    const LIST: &[&str] = &[
        "# videos are large",
        "*.tmp",
        "android: videos/",
        "not @kaz-win10: /work/",
        "windows, linux:",
        "  *.apk",
        "",
        "# still in the block",
        "\t/build/",
        "  !keep.apk",
        "node_modules/",
    ];

    fn on(platform: Platform, name: Option<&str>) -> Resolved {
        let device = Device {
            platform,
            name: name.map(str::to_owned),
        };
        resolve(LIST, &device)
    }

    fn owned(list: &[&str]) -> Vec<String> {
        list.iter().map(|line| (*line).to_owned()).collect()
    }

    #[test]
    fn the_patterns_of_each_device() {
        let phone = on(Platform::Android, Some("pixel-9a"));
        assert_eq!(phone.always, owned(&["*.tmp", "node_modules/"]));
        assert_eq!(phone.here, owned(&["videos/", "/work/"]));
        let pc = on(Platform::Windows, Some("kaz-win10"));
        assert_eq!(pc.here, owned(&["*.apk", "/build/", "!keep.apk"]));
        let linux = on(Platform::Linux, Some("desk"));
        assert_eq!(
            linux.here,
            owned(&["/work/", "*.apk", "/build/", "!keep.apk"])
        );
    }

    #[test]
    fn without_a_name_more_is_left_out() {
        let unnamed = on(Platform::Windows, None);
        assert!(unnamed.here.contains(&"/work/".to_owned()));
        let later = resolve(
            &["ios: a", "ios: !b", "ios:", "  c", "  !d"],
            &Device {
                platform: Platform::Linux,
                name: None,
            },
        );
        assert_eq!(later.here, owned(&["a", "c"]));
    }

    #[test]
    fn a_list_without_conditions_is_as_before() {
        let list = [
            "/proc",
            "C:\\Windows",
            "?:\\$Recycle.Bin",
            "c:",
            ".*",
            "node_modules",
            "a:b",
            "!keep",
        ];
        let device = Device {
            platform: Platform::Windows,
            name: None,
        };
        assert_eq!(resolve(&list, &device).always, owned(&list));
        assert!(!has_conditions(&list));
        // where `:` and `!` are ordinary, nothing is said against them
        let ordinary =
            |issue: &Issue| matches!(issue.problem, Problem::Colon | Problem::NothingToBringBack);
        assert!(check(&list).iter().all(ordinary));
    }

    #[test]
    fn a_good_list_has_no_mistakes() {
        assert_eq!(check(LIST), Vec::new());
        assert!(has_conditions(LIST));
        assert_eq!(
            conditions(LIST)
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            owned(&["android", "not @kaz-win10", "windows, linux"])
        );
    }

    #[test]
    fn mistakes_and_their_lines() {
        use Problem::*;
        let list = [
            "andriod: a",
            "android:",
            "b",
            "  c",
            "linux:",
            "  mobile: d",
            "videos/ android:",
            "android:e",
            "android： f",
            "@a.b: g",
            "linux: !h",
            "windows:",
        ];
        let found: Vec<(usize, Problem)> = check(&list)
            .into_iter()
            .map(|issue| (issue.line, issue.problem))
            .collect();
        assert_eq!(
            found,
            vec![
                (1, UnknownCondition("andriod".into())),
                (2, EmptyBlock),
                (4, Indented),
                (6, Nested),
                (7, Colon),
                (8, NoSpace),
                (9, FullWidthColon),
                (10, DeviceName("a.b".into())),
                (12, EmptyBlock),
            ]
        );
    }

    #[test]
    fn a_bang_with_nothing_before_it() {
        let found = check(&["*.tmp", "android: !a.tmp"]);
        assert_eq!(found[0].problem, Problem::NothingToBringBack);
        assert!(check(&["android: *.mp4", "android: !a.mp4"]).is_empty());
    }
}
