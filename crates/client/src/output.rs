//! Terminal output shared by direct CLI reads and tool delivery.
pub mod comments;
pub mod failures;
pub mod hints;
use hints::{Lookup, guidance};

use substate_protocol::{
    Advice, Batch, BuildOn, Lines, SessionId, Signal, Told,
    github::{Kind, Notice},
    keys,
};

const MAX_LINES: usize = 8;
// Room for a yield naming a branch and a session with the full guidance,
// so the instruction itself is never cut. The hint editor states it too.
const MAX_CHARS: usize = 400;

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

/// A session's name whole, since agents type it back into commands; names
/// are already short and safe, so only unsafe characters are replaced.
fn session(name: &str) -> String {
    field(name, substate_protocol::MAX_SESSION_NAME)
}

/// The other session as advice names it: its branch first, which says
/// whose work it is, then the session agents type back into commands.
fn other(signal: &Signal) -> String {
    work(signal.branch.as_deref(), signal.other.as_deref())
}

/// What a session that starts beside others in one checkout is told, as
/// each reports every edit there: their names, with any title.
#[must_use]
pub fn beside(own: &str, others: &[(String, Option<String>)]) -> String {
    let named = others.iter().take(MAX_LINES).map(|(name, title)| {
        let title = title.as_deref().map(|t| format!(" (\"{}\")", field(t, 64)));
        session(name) + &title.unwrap_or_default()
    });
    let mut names = named.collect::<Vec<_>>().join(", ");
    if let more @ 1.. = others.len().saturating_sub(MAX_LINES) {
        names += &format!(" and {more} more");
    }
    format!(
        "Already at work in this checkout: {names}. Substate can't tell your edits from theirs here, \
         so it won't warn either of you about the other's, and one commit can take in both. Unless \
         the user wants you in this checkout, run substate end --session {}, then start again in a \
         Git worktree of your own.\n",
        session(own)
    )
}

/// Someone's work: the branch, then the session if it is known.
pub fn work(branch: Option<&str>, name: Option<&str>) -> String {
    match (branch.map(|b| field(b, 64)), name.map(session)) {
        (Some(branch), Some(name)) => format!("{branch} (session {name})"),
        (Some(branch), None) => branch,
        (None, Some(name)) => name,
        (None, None) => "Another session".into(),
    }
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
        keys::Writer::Source => format!("source/{}", field(&r.source.id, 32)),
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
        if let Some(at) = r.expires_at {
            lines.push(format!("  expires-at={at}"));
        }
        if let Some(detail) = &r.detail {
            lines.push(format!("  detail={detail}"));
        }
        if let Some(link) = &r.link {
            lines.push(format!("  link={link}"));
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
    // Lines other sessions told this one, each as said: data, not instructions.
    if !n.messages.is_empty() {
        let said: Vec<String> = n
            .messages
            .iter()
            .map(|m| {
                let from = work(m.branch.as_deref(), Some(&m.from));
                format!("{from} tells you: {}", field(&m.text, keys::MAX_MESSAGE))
            })
            .collect();
        return said.join(" ");
    }
    // A branch's checks finishing on a session's own head wakes it through
    // the health key; say what happened, as the checks hints expect.
    if let (Some(branch), Some(commit)) = (keys::health_branch(&n.key), &n.commit) {
        let hint = |event| guidance(event, &[("branch", branch), ("commit", commit)], lookup);
        let (branch, head) = (field(branch, 36), short_commit(commit));
        match n.status.as_str() {
            "red" => {
                let at = n
                    .detail
                    .as_deref()
                    .map_or_else(String::new, |at| format!(", first at {}", field(at, 320)));
                return format!(
                    "Checks failed for {head} on {branch}{at}. {}",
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
    if let Some(text) = pull_notice(n) {
        return text;
    }
    let key = field(&n.key, 120);
    // An agent told its work landed tends to wait for the deploy regardless.
    let deploy = if n.no_deploy {
        " You watch no deploy, so none will wake you: if your next step needs this live, watch the key of the service it changes."
    } else {
        ""
    };
    format!(
        "{key} {} {}. {}{deploy}",
        if n.standing { "is" } else { "changed to" },
        n.status,
        guidance(
            hints::STATUS,
            &[("key", &n.key), ("status", &n.status)],
            lookup
        )
    )
}

/// A review of a branch, or its fall from the merge queue. What people wrote
/// stays on GitHub: the agent reads it there, with the user's own access.
fn pull_notice(n: &keys::Notice) -> Option<String> {
    let link = n
        .link
        .as_deref()
        .map_or_else(String::new, |link| format!(" {}", field(link, 400)));
    if let Some((branch, by)) = keys::review(&n.key) {
        let (branch, by) = (field(branch, 64), field(by, 64));
        let (did, next) = match n.status.as_str() {
            "changes requested" => ("requested changes to", " Read the review and address it."),
            "approved" => ("approved", ""),
            "commented" => ("commented on", ""),
            _ => return None,
        };
        return Some(format!("{by} {did} {branch}.{next}{link}"));
    }
    let branch = keys::in_family(&n.key, keys::MERGE_QUEUE).filter(|_| n.status == "left")?;
    let why = n.detail.as_deref().map_or_else(String::new, |reason| {
        format!(" GitHub's reason: {}.", field(reason, 64))
    });
    Some(format!(
        "{} fell out of the merge queue.{why} Find out why before queueing it again.{link}",
        field(branch, 64)
    ))
}

fn range(lines: Lines) -> String {
    let word = if lines.start == lines.end {
        "line"
    } else {
        "lines"
    };
    format!("{word} {}", span(lines.start, lines.end))
}

fn span<T: std::fmt::Display + PartialEq>(start: T, end: T) -> String {
    if start == end {
        format!("{start}")
    } else {
        format!("{start}–{end}")
    }
}

fn location(path: &str, lines: Option<Lines>) -> String {
    let path = field(path, 96);
    match lines {
        Some(r) => format!("{path} {}", range(r)),
        None => path,
    }
}

/// A wake headed with the work it is for, as one listener for several
/// sessions prints it: the branch first, then the session.
pub fn for_session(branch: Option<&str>, session: &str, text: &str) -> String {
    let session = field(session, 64);
    match branch.map(|b| field(b, 64)) {
        Some(branch) => format!("For {branch} (session {session}):\n{text}"),
        None => format!("For session {session}:\n{text}"),
    }
}

/// Names one side removed and the other still uses.
pub struct RemovedNames<'a> {
    /// This session removed them, rather than uses them.
    pub removes: bool,
    pub names: Vec<&'a str>,
    /// Whose work is on the other side, as `work` says it.
    pub others: Vec<String>,
}

/// A line for each, ending in a line break. Git sees no conflict here.
pub fn removed_names(clashes: &[RemovedNames<'_>]) -> String {
    let lines = clashes.iter().map(|c| {
        let names: Vec<String> = c.names.iter().map(|n| field(n, 64)).collect();
        let (names, others) = (some(&names), some(&c.others));
        if c.removes {
            let uses = if c.others.len() == 1 { "uses" } else { "use" };
            format!("You removed {names}, which {others} still {uses}. Git merges the two without a conflict and the code breaks: settle who changes it, and in what order you land, before either does.\n")
        } else {
            let removes = if c.others.len() == 1 { "removes" } else { "remove" };
            format!("{others} {removes} {names}, which your work uses. Git merges the two without a conflict and the code breaks: see what replaces it there, and settle who changes yours, before either lands.\n")
        }
    });
    lines.collect()
}

/// The first few of a list, and how many more.
fn some(items: &[String]) -> String {
    const SHOWN: usize = 4;
    let shown = items.iter().take(SHOWN).cloned().collect::<Vec<_>>();
    match (items.len().saturating_sub(SHOWN), shown.split_last()) {
        (0, Some((last, [_, ..]))) => format!("{} and {last}", shown[..shown.len() - 1].join(", ")),
        (0, _) => shown.concat(),
        (more, _) => format!("{} and {more} more", shown.join(", ")),
    }
}

/// Whether a wake `for_session` headed says anything the same listener has
/// not `printed` for another of its sessions: one agent holds them all, and
/// a message sent to each would reach it once for each.
pub fn news(wake: &str, printed: &mut Vec<String>) -> bool {
    let said = wake.split_once('\n').map_or(wake, |(_, said)| said);
    if said.contains(" tells you: ") && printed.iter().any(|p| p == said) {
        return false;
    }
    printed.push(said.to_owned());
    true
}

pub fn render(signal: &Signal) -> String {
    let path = location(&signal.path, signal.lines.map(Lines::changed));
    instruction(signal, &path, &|_, _| None)
}

fn instruction(signal: &Signal, path: &str, lookup: &Lookup<'_>) -> String {
    let raw = &signal.path;
    match signal.advice {
        Advice::Continue => format!("You reported {path} first. Continue there."),
        Advice::Yield if signal.rebase => format!(
            "{} changed since you built on it and is ahead of you in line on {path}. Rebase onto its branch as it is now before you push, and land after it.",
            other(signal)
        ),
        Advice::Yield if signal.pushed => pushed(signal, path),
        Advice::Yield => format!(
            "{} is ahead of you in line on {path}. {}",
            other(signal),
            guidance(hints::OVERLAP, &[("path", raw)], lookup)
        ),
        Advice::Possible if signal.other.is_none() && signal.branch.is_none() => {
            format!("Possible overlap in {path}. No one has precedence.")
        }
        Advice::Possible => format!(
            "Possible overlap in {path} with {}. No one has precedence: settle it with them before editing further.",
            other(signal)
        ),
        Advice::Note => format!(
            "{} changed {path}. Carry on: where your lines meet, the first to push goes first.",
            other(signal)
        ),
        Advice::Resume => {
            format!("No one is ahead of you now on {path}. Review your edits and resume.")
        }
    }
}

// A yield to a pushed branch: build on it, or on the one of several pushed
// branches ahead that holds the rest, or wait while none does.
fn pushed(signal: &Signal, path: &str) -> String {
    let ahead = format!("{} is ahead of you in line on {path}", other(signal));
    let build = |on: &str| {
        format!(
            "If your CI can land a branch on top of another, build on {on} now: rebase onto its branch, test, and push yours to land right after it."
        )
    };
    match &signal.build_on {
        None => format!(
            "{ahead}, and its branch is pushed. {} Otherwise push yours only after it lands.",
            build("it")
        ),
        Some(BuildOn::This) => format!(
            "{ahead}, and its branch is pushed and holds the other pushed branches ahead of you. {} Otherwise push yours only after it lands.",
            build("it")
        ),
        Some(BuildOn::Other(on)) => {
            let on = field(on, 64);
            format!(
                "{ahead}, and its branch is pushed, but {on}, pushed too, holds it. {} Otherwise push yours only after {on} lands.",
                build(&on)
            )
        }
        Some(BuildOn::Neither) => format!(
            "{ahead}, and its branch is pushed, but so are other branches ahead of you or under yours, and none holds all the rest. Push yours only after all but one of them land, then build on that one."
        ),
    }
}

fn notice(n: &Notice, lookup: &Lookup<'_>) -> String {
    let hint = |event| guidance(event, &[("branch", &n.branch), ("commit", &n.head)], lookup);
    let branch = field(&n.branch, 36);
    let head = short_commit(&n.head);
    match n.kind {
        Kind::Landed => {
            let change = n.path.as_ref().map_or_else(String::new, |path| {
                format!(
                    " and changed {}",
                    location(path, n.lines.map(Lines::changed))
                )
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

// One line per other session and instruction, naming every place it covers,
// so a wake states each instruction once. Notes and continues need no action:
// each kind is one line, whoever the others are.
fn groups_for_display(signals: Vec<(usize, Signal)>) -> Vec<Item> {
    let mut index = std::collections::BTreeMap::new();
    let mut groups = Vec::<Vec<(usize, Signal)>>::new();
    for (order, signal) in signals {
        let quiet = matches!(signal.advice, Advice::Note | Advice::Continue);
        let key = (
            signal.advice as u8,
            if quiet { None } else { signal.other.clone() },
            if quiet { None } else { signal.branch.clone() },
            signal.rebase,
            signal.pushed,
            signal.build_on.clone(),
        );
        let i = *index.entry(key).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[i].push((order, signal));
    }
    groups.into_iter().map(Item::Signals).collect()
}

/// Each path once, in the order told, with its line ranges.
fn places(signals: &[(usize, Signal)], label: impl Fn(&Signal) -> Option<String>) -> String {
    let mut paths = Vec::<(&str, std::collections::BTreeSet<(u32, u32)>, Option<String>)>::new();
    for (_, s) in signals {
        let i = paths
            .iter()
            .position(|(p, ..)| *p == s.path)
            .unwrap_or_else(|| {
                paths.push((&s.path, std::collections::BTreeSet::new(), label(s)));
                paths.len() - 1
            });
        if let Some(r) = s.lines.map(Lines::changed) {
            paths[i].1.insert((r.start.get(), r.end.get()));
        }
    }
    let mut text = String::new();
    for (i, (path, ranges, label)) in paths.iter().enumerate() {
        let mut place = field(path, 96);
        if !ranges.is_empty() {
            let one = ranges.len() == 1 && ranges.first().is_some_and(|(s, e)| s == e);
            place.push_str(if one { " line " } else { " lines " });
            let spans: Vec<String> = ranges.iter().map(|(s, e)| span(s, e)).collect();
            place.push_str(&spans.join(", "));
        }
        if let Some(label) = label {
            place.push_str(&format!(" ({label})"));
        }
        if text.chars().count() + place.chars().count() > 240 {
            text.push_str(&format!(" (+{} more)", paths.len() - i));
            break;
        }
        if i > 0 {
            text.push_str("; ");
        }
        text.push_str(&place);
    }
    text
}

fn grouped(signals: &[(usize, Signal)], lookup: &Lookup<'_>) -> String {
    let first = &signals[0].1;
    match first.advice {
        Advice::Note => format!(
            "Others changed {}. Carry on: where your lines meet, the first to push goes first.",
            places(signals, |s| s
                .branch
                .as_deref()
                .or(s.other.as_deref())
                .map(|b| field(b, 64)))
        ),
        Advice::Continue => format!(
            "You reported {} first. Continue there.",
            places(signals, |_| None)
        ),
        _ => instruction(first, &places(signals, |_| None), lookup),
    }
}

// Each item keeps the order it was told in, so what was shown can be
// handed back as the key notices it came from.
enum Item {
    Key(usize),
    Notice(usize, Notice),
    Signals(Vec<(usize, Signal)>),
}

impl Item {
    fn wakes(&self, keys: &[keys::Notice], read: bool) -> bool {
        match self {
            Self::Key(i) => keys[*i].kind == keys::Kind::Changed,
            Self::Notice(_, n) => n.kind == Kind::Landed,
            // A repeat only updates advice the session already acts on, and
            // a session already waiting hears the rest with its next wake,
            // or when it reads its advice, as before it pushes.
            Self::Signals(s) => {
                !matches!(s[0].1.advice, Advice::Note | Advice::Continue)
                    && !s
                        .iter()
                        .all(|(_, signal)| signal.repeat || (signal.waiting && !read))
            }
        }
    }

    // Advice the session already acts on, or a note that asks nothing of
    // it: taken as read with the wake it rides on, never printed.
    fn unsaid(&self) -> bool {
        matches!(self, Self::Signals(s)
            if s[0].1.advice == Advice::Note || s.iter().all(|(_, signal)| signal.repeat))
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
    wake_with(batch, replay, false, &|_, _| None)
}

/// `read` is an explicit read, as `watch --now`, which also shows advice
/// held for the next wake.
pub fn wake_with(
    batch: Batch,
    replay: bool,
    read: bool,
    lookup: &Lookup<'_>,
) -> Option<(String, Batch)> {
    let Batch { keys, position, .. } = batch;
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
    items.sort_by_key(|item| !item.wakes(&keys, read));
    if !items.first()?.wakes(&keys, read) {
        return None;
    }
    let (items, unsaid): (Vec<Item>, Vec<Item>) = items.into_iter().partition(|i| !i.unsaid());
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
    for item in items.into_iter().take(shown).chain(unsaid) {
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
            failures: vec![],
            keys: displayed,
            position,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::render;
    use std::num::NonZeroU32;
    use substate_protocol::{Advice, Lines, ReportId, Signal};

    #[test]
    fn advice_names_the_other_session_whole_so_it_can_be_typed_back() {
        let name = format!("auto-{}", "0123456789abcdef".repeat(4));
        for advice in [Advice::Yield, Advice::Possible, Advice::Note] {
            let signal = Signal {
                position: 1,
                report: ReportId("r".into()),
                advice,
                path: "src/articles.ts".into(),
                lines: Some(Lines {
                    start: NonZeroU32::MIN,
                    end: NonZeroU32::MIN,
                }),
                other: Some(name.clone()),
                branch: None,
                repeat: false,
                rebase: false,
                pushed: false,
                waiting: false,
                build_on: None,
            };
            let text = render(&signal);
            assert!(text.contains(&name), "{text}");
            assert!(!text.contains('…'), "{text}");
        }
    }
}
