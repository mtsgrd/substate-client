//! Terminal output shared by direct CLI reads and tool delivery.
pub mod hints;
use hints::{Lookup, guidance};

use substate_protocol::{
    Advice, Batch, Lines, SessionId, Signal, Told,
    github::{Kind, Notice},
    keys,
};

const MAX_LINES: usize = 8;
const MAX_CHARS: usize = 240;

// Never let data inject terminal controls, line breaks or direction changes.
// Count Unicode scalar values so clipping never splits a UTF-8 character.
fn safe_char(c: char) -> char {
    match c {
        '\u{61c}'
        | '\u{200b}'..='\u{200f}'
        | '\u{2028}'..='\u{202e}'
        | '\u{2066}'..='\u{2069}'
        | '\u{feff}' => '�',
        c if c.is_control() => '�',
        c => c,
    }
}
fn field(value: &str, limit: usize) -> String {
    let mut chars = value.chars().map(safe_char);
    let mut text: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        text.pop();
        text.push('…');
    }
    text
}

fn listing<T>(
    items: &[T],
    replay: bool,
    hint: &str,
    render: impl Fn(&T) -> String,
) -> (String, usize) {
    let mut output = String::new();
    if replay {
        output.push_str("Replaying an unconfirmed wake.\n");
    }
    let available = MAX_LINES - usize::from(replay);
    let shown = if items.len() > available {
        available - 1
    } else {
        items.len()
    };
    for item in &items[..shown] {
        output.push_str(&field(&render(item), MAX_CHARS));
        output.push('\n');
    }
    if shown < items.len() {
        output.push_str(&format!("{} more. {hint}\n", items.len() - shown));
    }
    (output, shown)
}

fn short_commit(id: &str) -> String {
    id.chars().take(7).collect()
}

fn key_record(r: &keys::Record, actor: &SessionId) -> String {
    let source = match r.source.kind {
        keys::Writer::Session if r.source.id == actor.0 => "you".to_owned(),
        keys::Writer::Session => "session".to_owned(),
        keys::Writer::Webhook => format!("webhook/{}", field(&r.source.id, 32)),
        keys::Writer::Service => "service".to_owned(),
    };
    let revision = r
        .commit
        .as_deref()
        .map_or_else(String::new, |id| format!(" at {}", short_commit(id)));
    format!(
        "{}  {}{revision}  version={}  source={source}  at={}",
        field(&r.key, 80),
        r.status,
        r.version,
        r.source.at
    )
}

/// A bounded listing of keys, or one key read with all its metadata.
pub fn state(keys: &[keys::Record], actor: &SessionId, read: bool) -> String {
    let mut lines: Vec<_> = keys.iter().map(|r| key_record(r, actor)).collect();
    if let [r] = keys
        && read
    {
        if let Some(commit) = &r.commit {
            lines.push(format!("  commit={commit}"));
        }
        if let Some(detail) = &r.detail {
            lines.push(format!("  detail={detail}"));
        }
        if let Some(link) = &r.link {
            lines.push(format!("  link={link}"));
        }
        if !r.paths.is_empty() {
            lines.push(format!("  paths={}", r.paths.join(", ")));
        }
    }
    listing(
        &lines,
        false,
        "Use substate read KEY --session NAME to inspect one.",
        String::clone,
    )
    .0
}

fn key_notice(n: &keys::Notice, lookup: &Lookup<'_>) -> String {
    // A branch's checks finishing on a session's own head wakes it through
    // the health key; say what happened, as the checks hints expect.
    if let (Some(branch), Some(commit)) = (keys::health_branch(&n.key), &n.commit) {
        let hint = |event| guidance(event, &[("branch", branch), ("commit", commit)], lookup);
        let (branch, head) = (field(branch, 36), short_commit(commit));
        match n.status.as_str() {
            "red" => {
                return format!(
                    "Checks failed for {head} on {branch}. {}",
                    hint(hints::FAILED)
                );
            }
            "green" => {
                return format!(
                    "Checks passed for {head} on {branch}. {}",
                    hint(hints::PASSED)
                );
            }
            _ => {}
        }
    }
    let key = field(&n.key, 120);
    format!(
        "{key} changed to {}. {}",
        n.status,
        guidance(
            hints::STATUS,
            &[("key", &n.key), ("status", &n.status)],
            lookup
        )
    )
}

fn range(lines: Lines) -> String {
    format!("lines {}–{}", lines.start, lines.end)
}

fn location(path: &str, lines: Option<Lines>) -> String {
    let path = field(path, 96);
    match lines {
        Some(r) => format!("{path} {}", range(r)),
        None => path,
    }
}

pub fn render(signal: &Signal) -> String {
    let path = location(&signal.path, signal.lines);
    instruction(signal, &path, &|_, _| None)
}

fn instruction(signal: &Signal, path: &str, lookup: &Lookup<'_>) -> String {
    let raw = &signal.path;
    match signal.advice {
        Advice::Continue => format!("You reported {path} first. Continue there."),
        Advice::Yield => format!(
            "{} has precedence on {path}. {}",
            signal
                .other
                .as_deref()
                .map_or_else(|| "Another session".into(), |name| field(name, 36)),
            guidance(hints::OVERLAP, &[("path", raw)], lookup)
        ),
        Advice::Possible => match signal.other.as_deref() {
            Some(name) => format!(
                "Possible overlap in {path} with {}. No one has precedence: settle it with them before editing further.",
                field(name, 36)
            ),
            None => format!("Possible overlap in {path}. No one has precedence."),
        },
        Advice::Note => format!(
            "{} changed {path}. Carry on.",
            signal
                .other
                .as_deref()
                .map_or_else(|| "Another session".into(), |name| field(name, 36))
        ),
        Advice::Resume => format!("The overlap in {path} cleared. Review your edits and resume."),
    }
}

fn notice(n: &Notice, lookup: &Lookup<'_>) -> String {
    let hint = |event| guidance(event, &[("branch", &n.branch), ("commit", &n.head)], lookup);
    let branch = field(&n.branch, 36);
    let head = short_commit(&n.head);
    match n.kind {
        Kind::Landed => {
            let change = n.path.as_ref().map_or_else(String::new, |path| {
                format!(" and changed {}", location(path, n.lines))
            });
            format!("{head} landed on {branch}{change}. {}", hint(hints::LANDED))
        }
        Kind::Red if n.branch == "main" => format!(
            "Checks on main are red at {head}. Read it with substate read substate/health/main --session NAME. A session watching the fixer role is asked to fix it."
        ),
        Kind::Red => {
            format!("{branch} is red at {head}. Review the failing checks before integrating.")
        }
        Kind::Green => {
            format!("{branch} is green again at {head}. Review the latest head before integrating.")
        }
    }
}

// Group by the original path before clipping. Different instructions on
// different parts of a file must never be combined into a single action.
fn groups_for_display(signals: Vec<(usize, Signal)>) -> Vec<Item> {
    let mut index = std::collections::BTreeMap::new();
    let mut groups = Vec::<Vec<(usize, Signal)>>::new();
    for (order, signal) in signals {
        let key = (
            signal.path.clone(),
            signal.advice as u8,
            signal.lines.is_some(),
            signal.other.clone(),
        );
        let i = *index.entry(key).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[i].push((order, signal));
    }
    groups.into_iter().map(Item::Signals).collect()
}

fn grouped(signals: &[(usize, Signal)], lookup: &Lookup<'_>) -> String {
    let first = &signals[0].1;
    if signals.len() == 1 || first.lines.is_none() {
        return instruction(first, &location(&first.path, first.lines), lookup);
    }
    let ranges: std::collections::BTreeSet<_> = signals
        .iter()
        .filter_map(|(_, s)| s.lines.map(|r| (r.start, r.end)))
        .collect();
    let mut location = field(&first.path, 96);
    location.push_str(" lines ");
    for (i, (start, end)) in ranges.iter().enumerate() {
        let span = format!("{start}–{end}");
        if location.chars().count() + span.len() > 137 {
            location.push_str(&format!(" (+{} more)", ranges.len() - i));
            break;
        }
        if i > 0 {
            location.push_str(", ");
        }
        location.push_str(&span);
    }
    instruction(first, &location, lookup)
}

// Each item keeps the order it was told in, so what was shown can be
// handed back as the key notices it came from.
enum Item {
    Key(usize),
    Notice(usize, Notice),
    Signals(Vec<(usize, Signal)>),
}

impl Item {
    fn wakes(&self, keys: &[keys::Notice]) -> bool {
        match self {
            Self::Key(i) => keys[*i].kind == keys::Kind::Changed,
            Self::Notice(_, n) => n.kind == Kind::Landed,
            Self::Signals(s) => s[0].1.advice != Advice::Note,
        }
    }

    fn line(&self, keys: &[keys::Notice], lookup: &Lookup<'_>) -> String {
        match self {
            Self::Key(i) => key_notice(&keys[*i], lookup),
            Self::Notice(_, n) => notice(n, lookup),
            Self::Signals(s) => grouped(s, lookup),
        }
    }
}

// A landing that changes the disputed lines replaces the old instruction
// to resume there. A deferred note cannot replace an actionable clearance.
fn replaces_resume(n: &Notice, signal: &Signal) -> bool {
    n.kind == Kind::Landed
        && n.path.as_deref() == Some(&signal.path)
        && match (n.lines, signal.lines) {
            (Some(a), Some(b)) => a.start <= b.end && b.start <= a.end,
            _ => true,
        }
}

/// Return the text and only the facts actually shown, retaining the service
/// cursor. Acknowledgment and behavior tracking still wait for successful I/O.
pub fn wake(batch: Batch, replay: bool) -> Option<(String, Batch)> {
    wake_with(batch, replay, &|_, _| None)
}

pub fn wake_with(batch: Batch, replay: bool, lookup: &Lookup<'_>) -> Option<(String, Batch)> {
    let Batch { keys, position } = batch;
    // What a session's advice and notes keys told is shown as itself; any
    // other key as its change. `told` numbers each entry and its key.
    let mut told = Vec::new();
    let mut items = Vec::new();
    for (i, key) in keys.iter().enumerate() {
        if key.told.is_empty() {
            items.push(Item::Key(i));
        }
        told.extend(key.told.iter().map(|entry| (i, entry)));
    }
    let landed: Vec<&Notice> = told
        .iter()
        .filter_map(|(_, entry)| match entry {
            Told::GitHub(n) => Some(n),
            Told::Advice(_) => None,
        })
        .collect();
    let mut signals = Vec::new();
    for (order, (_, entry)) in told.iter().enumerate() {
        match entry {
            Told::GitHub(n) => items.push(Item::Notice(order, n.clone())),
            Told::Advice(s)
                if s.advice != Advice::Resume || !landed.iter().any(|n| replaces_resume(n, s)) =>
            {
                signals.push((order, s.clone()));
            }
            Told::Advice(_) => {}
        }
    }
    items.extend(groups_for_display(signals));
    items.sort_by_key(|item| !item.wakes(&keys));
    if !items.first()?.wakes(&keys) {
        return None;
    }
    let (text, shown) = listing(
        &items,
        replay,
        "Use substate keys --session NAME for details.",
        |item| {
            let line = item.line(&keys, lookup);
            // Never deliver a partial instruction if a substitution grows too long.
            if line.chars().count() > MAX_CHARS {
                item.line(&keys, &|_, _| None)
            } else {
                line
            }
        },
    );
    // Hand back each key shown, with only the told entries shown.
    let mut plain = std::collections::BTreeSet::new();
    let mut entries = std::collections::BTreeSet::new();
    for item in items.into_iter().take(shown) {
        match item {
            Item::Key(i) => {
                plain.insert(i);
            }
            Item::Notice(order, _) => {
                entries.insert(order);
            }
            Item::Signals(s) => entries.extend(s.into_iter().map(|(order, _)| order)),
        }
    }
    let displayed = keys
        .iter()
        .enumerate()
        .filter_map(|(i, key)| {
            if key.told.is_empty() {
                return plain.contains(&i).then(|| key.clone());
            }
            let told: Vec<Told> = told
                .iter()
                .enumerate()
                .filter(|(order, (from, _))| *from == i && entries.contains(order))
                .map(|(_, (_, entry))| (*entry).clone())
                .collect();
            (!told.is_empty()).then(|| keys::Notice {
                told,
                ..key.clone()
            })
        })
        .collect();
    Some((
        text,
        Batch {
            keys: displayed,
            position,
        },
    ))
}
