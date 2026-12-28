//! Changing a list line by line, so that a screen which adds or removes a line writes no syntax
//! of its own.

use std::collections::BTreeSet;

use crate::lines::{parse, rules, Line};
use crate::Condition;

/// The header of the block of `condition` which the list ends with (comments and blank lines
/// aside), and the line after its last pattern.
fn last_block<S: AsRef<str>>(list: &[S], condition: &Condition) -> Option<(usize, usize)> {
    let lines = parse(list).0;
    let (last, line) = lines
        .iter()
        .enumerate()
        .rev()
        .find(|(_, line)| !matches!(line, Line::Blank | Line::Comment))?;
    match line {
        Line::Header(of) if of.same(condition) => Some((last, last + 1)),
        Line::Block(header, of, _) if of.same(condition) => Some((*header, last + 1)),
        _ => None,
    }
}

/// `pattern` added for all devices, or for those of `condition`: into the block of it at the end
/// of the list, or as a line of its own.
pub fn add(list: &mut Vec<String>, condition: Option<&Condition>, pattern: &str) {
    let Some(condition) = condition else {
        list.push(pattern.to_owned());
        return;
    };
    match last_block(list, condition) {
        Some((_, at)) => list.insert(at, format!("  {pattern}")),
        None => list.push(format!("{condition}: {pattern}")),
    }
}

/// `patterns` (comments among them) as a block of `condition` at the end of the list. Nothing is
/// added when the list already has every one of them for that condition.
pub fn append<S: AsRef<str>>(list: &mut Vec<String>, condition: &Condition, patterns: &[S]) {
    let known: Vec<String> = rules(list)
        .into_iter()
        .filter(|rule| rule.condition.as_ref().is_some_and(|c| c.same(condition)))
        .map(|rule| rule.pattern)
        .collect();
    if patterns.iter().all(|pattern| {
        let pattern = pattern.as_ref();
        pattern.starts_with('#') || known.iter().any(|k| k == pattern)
    }) {
        return;
    }
    let at = match last_block(list, condition) {
        Some((_, at)) => at,
        None => {
            list.push(format!("{condition}:"));
            list.len()
        }
    };
    let added = patterns
        .iter()
        .map(|pattern| format!("  {}", pattern.as_ref()));
    list.splice(at..at, added);
}

/// The block of `condition` which the list ends with, apart from what is before it: the lines
/// before, and the block's patterns and comments without their indentation.
pub fn take<S: AsRef<str>>(
    list: &[S],
    condition: &Condition,
) -> Option<(Vec<String>, Vec<String>)> {
    let (header, _) = last_block(list, condition)?;
    let owned = |line: &S| line.as_ref().to_owned();
    let before = list[..header].iter().map(owned).collect();
    let block = list[header + 1..]
        .iter()
        .map(|line| line.as_ref().trim_start())
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    Some((before, block))
}

/// The lines of `condition`, wherever they are, apart from the others: for lines which are kept
/// elsewhere than the list. The first: the list without them, as it is written. The second: their
/// patterns, with the comments and blank lines which are indented in their blocks, all without
/// condition and indentation. A line of a block which has a condition of its own (a mistake) is
/// kept as it is written.
pub fn split_off<S: AsRef<str>>(list: &[S], condition: &Condition) -> (Vec<String>, Vec<String>) {
    let (mut rest, mut taken) = (Vec::new(), Vec::new());
    // whether the block which is open is one of `condition`
    let mut inside = false;
    for (line, parsed) in list.iter().zip(parse(list).0) {
        let line = line.as_ref();
        match parsed {
            Line::Header(of) => {
                inside = of.same(condition);
                if !inside {
                    rest.push(line.to_owned());
                }
            }
            Line::Block(_, of, _) if of.same(condition) => taken.push(line.trim_start().to_owned()),
            Line::Single(Some(of), pattern) if of.same(condition) => {
                inside = false;
                taken.push(pattern);
            }
            Line::Blank | Line::Comment if inside && line.starts_with(char::is_whitespace) => {
                taken.push(line.trim_start().to_owned());
            }
            Line::Blank | Line::Comment => rest.push(line.to_owned()),
            Line::Block(..) | Line::Single(..) => {
                inside = false;
                rest.push(line.to_owned());
            }
        }
    }
    (rest, taken)
}

/// `lines` as a block of `condition` at the end of the list, the other way round from
/// [`split_off`]: comments and blank lines among them stay as they are. Nothing for no lines.
pub fn put_block<S: AsRef<str>>(list: &mut Vec<String>, condition: &Condition, lines: &[S]) {
    if lines.is_empty() {
        return;
    }
    list.push(format!("{condition}:"));
    list.extend(lines.iter().map(|line| format!("  {}", line.as_ref())));
}

/// The list without the patterns of these lines ([`crate::Rule::index`]). A block which is left
/// without one goes with its condition.
pub fn remove(list: &mut Vec<String>, indexes: &BTreeSet<usize>) {
    let lines = parse(list).0;
    let header_of = |line: &Line| match line {
        Line::Block(header, ..) => Some(*header),
        _ => None,
    };
    let with = |removed: bool| {
        lines
            .iter()
            .enumerate()
            .filter(|(index, _)| indexes.contains(index) == removed)
            .filter_map(|(_, line)| header_of(line))
            .collect::<BTreeSet<usize>>()
    };
    let emptied: BTreeSet<usize> = with(true).difference(&with(false)).copied().collect();
    let mut index = 0;
    list.retain(|_| {
        let keep = !indexes.contains(&index) && !emptied.contains(&index);
        index += 1;
        keep
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned(list: &[&str]) -> Vec<String> {
        list.iter().map(|line| (*line).to_owned()).collect()
    }

    fn condition(text: &str) -> Condition {
        Condition::parse(text).expect(text)
    }

    #[test]
    fn a_pattern_goes_to_its_condition() {
        let mut list = owned(&["*.tmp"]);
        add(&mut list, Some(&condition("android")), "/videos/");
        add(&mut list, None, "/work/");
        assert_eq!(list, owned(&["*.tmp", "android: /videos/", "/work/"]));
        let mut list = owned(&["linux, windows:", "  a", "", "# end"]);
        add(&mut list, Some(&condition("windows, linux")), "b");
        assert_eq!(list, owned(&["linux, windows:", "  a", "  b", "", "# end"]));
    }

    #[test]
    fn a_block_is_appended_once() {
        let mut list = owned(&["*.tmp"]);
        let own = condition("@desk");
        append(&mut list, &own, &["# mine", "a", "!b"]);
        let once = owned(&["*.tmp", "@desk:", "  # mine", "  a", "  !b"]);
        assert_eq!(list, once);
        append(&mut list, &own, &["# mine", "a", "!b"]);
        assert_eq!(list, once);
        append(&mut list, &own, &["c"]);
        assert_eq!(list.last().map(String::as_str), Some("  c"));
        assert_eq!(list.len(), once.len() + 1);
    }

    #[test]
    fn the_last_block_is_taken() {
        let list = owned(&["*.tmp", "@Desk:", "  a", "", "  # b", "  c"]);
        let (before, block) = take(&list, &condition("@desk")).expect("block");
        assert_eq!(before, owned(&["*.tmp"]));
        assert_eq!(block, owned(&["a", "# b", "c"]));
        assert_eq!(take(&list, &condition("@other")), None);
        assert_eq!(take(&["@desk:", "  a", "b"], &condition("@desk")), None);
    }

    #[test]
    fn lines_of_a_condition_are_split_off_and_put_back() {
        let list = owned(&[
            "*.tmp",
            "this: a",
            "# for all",
            "This:",
            "  # mine",
            "  b",
            "",
            "  ",
            "  !c",
            "# for all too",
            "android:",
            "  # theirs",
            "  d",
            "not this: e",
            "this, android: f",
        ]);
        let this = condition("this");
        let nested = owned(&["this:", "  android: g"]);
        assert_eq!(split_off(&nested, &this).1, owned(&["android: g"]));
        let (rest, taken) = split_off(&list, &this);
        assert_eq!(
            rest,
            owned(&[
                "*.tmp",
                "# for all",
                "",
                "# for all too",
                "android:",
                "  # theirs",
                "  d",
                "not this: e",
                "this, android: f",
            ])
        );
        assert_eq!(taken, owned(&["a", "# mine", "b", "", "!c"]));
        let mut joined = rest.clone();
        put_block(&mut joined, &this, &taken);
        assert_eq!(split_off(&joined, &this), (rest.clone(), taken));
        let mut joined = rest.clone();
        put_block(&mut joined, &this, &["# only a comment"]);
        assert_eq!(split_off(&joined, &this).1, owned(&["# only a comment"]));
        put_block::<&str>(&mut joined, &this, &[]);
        assert_eq!(joined.len(), rest.len() + 2);
    }

    #[test]
    fn an_emptied_block_goes() {
        let list = owned(&["a", "android:", "  b", "  c", "mobile: d"]);
        let without = |indexes: &[usize]| {
            let mut list = list.clone();
            remove(&mut list, &indexes.iter().copied().collect());
            list
        };
        assert_eq!(without(&[2]), owned(&["a", "android:", "  c", "mobile: d"]));
        assert_eq!(without(&[2, 3]), owned(&["a", "mobile: d"]));
        assert_eq!(without(&[0, 4]), owned(&["android:", "  b", "  c"]));
    }
}
