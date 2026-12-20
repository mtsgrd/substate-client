//! Terminal output shared by direct CLI reads and tool delivery.
pub mod hints;
pub mod public;
use hints::{Lookup, guidance};

use substate_protocol::{
    Advice, Batch, Lines, SessionId, Signal,
    github::{Kind, Notice, Record, Status},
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

fn github_record(record: &Record, actor: &SessionId) -> String {
    let status = match record.status {
        Status::Unknown => "unknown",
        Status::Pending => "pending",
        Status::Passed => "passed",
        Status::Failed => "failed",
        Status::Red => "red",
        Status::Green => "green",
    };
    let owner = match &record.holder {
        Some(id) if id == actor => "  You own the fix.",
        Some(_) => "  Another session owns the fix.",
        None if record.status == Status::Red => "  No one owns the fix.",
        None => "",
    };
    format!(
        "{}  {status}  {}{owner}  source=GitHub",
        field(&record.key, 120),
        field(&record.head, 64)
    )
}

pub fn records(records: &[Record], actor: &SessionId) -> String {
    state(&[], records, actor)
}

/// Show every recoverable job ID, including uncertain jobs that still count
/// against the group's limit. Waiting jobs retain the service's FIFO order.
pub fn groups(records: &[substate_protocol::groups::Group]) -> String {
    use std::fmt::Write;
    use substate_protocol::groups::State;
    if records.is_empty() {
        return "No workspace groups. Create one with substate create-group NAME --limit N.\n"
            .into();
    }
    let mut text = String::new();
    for group in records {
        let count = |state| group.jobs.iter().filter(|job| job.state == state).count();
        let _ = writeln!(
            text,
            "{}  limit={}  running={}  waiting={}  uncertain={}",
            field(&group.name, MAX_CHARS),
            group.limit,
            count(State::Running),
            count(State::Waiting),
            count(State::Uncertain)
        );
        if let Some(detail) = &group.detail {
            let _ = writeln!(text, "  {}", field(detail, MAX_CHARS));
        }
        let mut position = 0;
        for job in &group.jobs {
            let id = field(&job.id, 32);
            match job.state {
                State::Waiting => {
                    position += 1;
                    let _ = writeln!(text, "  {id}  waiting #{position}");
                }
                State::Running => {
                    let _ = writeln!(text, "  {id}  running");
                }
                State::Uncertain => {
                    let _ = writeln!(text, "  {id}  uncertain (slot held)");
                }
            }
        }
    }
    text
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
    let mut line = format!(
        "{}  {}{revision}  version={}  source={source}  at={}",
        field(&r.key, 80),
        r.status,
        r.version,
        r.source.at
    );
    if r.key.starts_with("lease/") {
        let ownership = if r.holders.contains(actor) {
            "  You hold a slot.".to_owned()
        } else if let Some(i) = r.queue.iter().position(|id| id == actor) {
            format!("  You are #{} in line.", i + 1)
        } else {
            String::new()
        };
        line.push_str(&format!(
            "{ownership}  holders={}/{}  queued={}  term={}s",
            r.holders.len(),
            r.slots,
            r.queue.len(),
            r.term
        ));
    }
    line
}

/// One bounded listing covers both sources. Expand metadata for a single key.
pub fn state(keys: &[keys::Record], github: &[Record], actor: &SessionId) -> String {
    let mut lines: Vec<_> = keys
        .iter()
        .map(|r| key_record(r, actor))
        .chain(github.iter().map(|r| github_record(r, actor)))
        .collect();
    if let [r] = keys
        && github.is_empty()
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
        "Use substate state KEY --session NAME to inspect one.",
        String::clone,
    )
    .0
}

fn key_notice(n: &keys::Notice, lookup: &Lookup<'_>) -> String {
    let key = field(&n.key, 120);
    match n.kind {
        keys::Kind::Changed => format!(
            "{key} changed to {}. {}",
            n.status,
            guidance(
                hints::STATUS,
                &[("key", &n.key), ("status", &n.status)],
                lookup
            )
        ),
        keys::Kind::Granted => format!("You now hold {key}. Release it when finished."),
        keys::Kind::Lost => format!("You lost {key}. Stop using the resource and check its state."),
    }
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
    instruction(signal.advice, &path, &signal.path, &|_, _| None)
}

fn instruction(advice: Advice, path: &str, raw: &str, lookup: &Lookup<'_>) -> String {
    match advice {
        Advice::Continue => format!("You reported {path} first. Continue there."),
        Advice::Yield => format!(
            "Another session has precedence on {path}. {}",
            guidance(hints::OVERLAP, &[("path", raw)], lookup)
        ),
        Advice::Possible => format!("Possible overlap in {path}. No one has precedence."),
        Advice::Note => format!("Another session changed {path}. Carry on."),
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
        Kind::Failed => format!(
            "Checks failed for {head} on {branch}. {}",
            hint(hints::FAILED)
        ),
        Kind::Passed => {
            format!(
                "Checks passed for {head} on {branch}. {}",
                hint(hints::PASSED)
            )
        }
        Kind::Red if n.branch == "main" => format!(
            "Checks on main are red at {head}. Check ownership with substate state branch/main/health --session NAME. To volunteer, run substate take branch/main/health --session NAME."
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
fn groups_for_display(signals: Vec<Signal>) -> Vec<Item> {
    let mut index = std::collections::BTreeMap::new();
    let mut groups = Vec::<Vec<(usize, Signal)>>::new();
    for (order, signal) in signals.into_iter().enumerate() {
        let key = (
            signal.path.clone(),
            signal.advice as u8,
            signal.lines.is_some(),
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
        return instruction(
            first.advice,
            &location(&first.path, first.lines),
            &first.path,
            lookup,
        );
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
    instruction(first.advice, &location, &first.path, lookup)
}

enum Item {
    Route(substate_protocol::routing::Notice),
    Key(keys::Notice),
    Notice(Notice),
    Signals(Vec<(usize, Signal)>),
}

impl Item {
    fn wakes(&self) -> bool {
        match self {
            Self::Route(n) => n.reason.wakes(),
            Self::Key(_) => true,
            Self::Notice(n) => n.wake,
            Self::Signals(s) => s[0].1.advice != Advice::Note,
        }
    }

    fn line(&self, lookup: &Lookup<'_>) -> String {
        match self {
            Self::Route(n) => format!(
                "{} · {}. {} {}",
                field(&n.source, 80),
                field(&n.key, 120),
                n.reason.explanation(),
                guidance(
                    hints::REPORT,
                    &[("source", &n.source), ("key", &n.key)],
                    lookup
                )
            ),
            Self::Key(n) => key_notice(n, lookup),
            Self::Notice(n) => notice(n, lookup),
            Self::Signals(s) => grouped(s, lookup),
        }
    }
}

// A landing that changes the disputed lines replaces the old instruction
// to resume there. A deferred note cannot replace an actionable clearance.
fn replaces_resume(n: &Notice, signal: &Signal) -> bool {
    n.wake
        && n.kind == Kind::Landed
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

pub fn wake_with(mut batch: Batch, replay: bool, lookup: &Lookup<'_>) -> Option<(String, Batch)> {
    batch.signals.retain(|s| {
        s.advice != Advice::Resume || !batch.notices.iter().any(|n| replaces_resume(n, s))
    });
    let mut items: Vec<_> = batch
        .keys
        .drain(..)
        .map(Item::Key)
        .chain(batch.routes.drain(..).map(Item::Route))
        .chain(batch.notices.drain(..).map(Item::Notice))
        .chain(groups_for_display(std::mem::take(&mut batch.signals)))
        .collect();
    items.sort_by_key(|item| !item.wakes());
    if !items.first()?.wakes() {
        return None;
    }
    let (text, shown) = listing(
        &items,
        replay,
        "Use substate state --session NAME for details.",
        |item| {
            let line = item.line(lookup);
            // Never deliver a partial instruction if a substitution grows too long.
            if line.chars().count() > MAX_CHARS {
                item.line(&|_, _| None)
            } else {
                line
            }
        },
    );
    let mut displayed = Vec::new();
    for item in items.into_iter().take(shown) {
        match item {
            Item::Route(n) => batch.routes.push(n),
            Item::Key(n) => batch.keys.push(n),
            Item::Notice(n) => batch.notices.push(n),
            Item::Signals(s) => displayed.extend(s),
        }
    }
    displayed.sort_unstable_by_key(|(order, _)| *order);
    batch
        .signals
        .extend(displayed.into_iter().map(|(_, signal)| signal));
    Some((text, batch))
}
