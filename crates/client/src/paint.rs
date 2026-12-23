//! Colour for what a person reads at a terminal: the terminal's own sixteen
//! colours, so each follows its theme, and a colour says one thing wherever
//! it shows. Only where a terminal reads it and nothing asked for none
//! (`NO_COLOR`, `TERM=dumb`, `--color never`). Piped, as agents and scripts
//! read it, every byte is what it was: commands write as before, and what
//! they write is painted a line at a time on its way out ([`Lines`]).
use crate::cli::Color;
use clap::builder::StyledStr;
use std::io::{self, IsTerminal as _, Write};
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy)]
enum Style {
    /// What to find: a heading.
    Strong,
    /// What to read past: details under a line.
    Quiet,
    /// Something to type.
    Code,
    Link,
    /// Fine: passed, landed, ready, clear to go on.
    Good,
    /// Worth a look: waiting, queued, a possible overlap.
    Warn,
    /// Wrong: failed, red, an error.
    Bad,
}

impl Style {
    const fn code(self) -> &'static str {
        match self {
            Self::Strong => "1",
            Self::Quiet => "2",
            Self::Code => "36",
            Self::Link => "4",
            Self::Good => "32",
            // Bold, as plain yellow is faint on a light ground.
            Self::Warn => "1;33",
            Self::Bad => "1;31",
        }
    }
}

fn styled(style: Style, text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    format!("\x1b[{}m{text}\x1b[0m", style.code())
}

static CHOICE: AtomicU8 = AtomicU8::new(0);

/// Says when this process colours, as `--color` asked.
pub fn choose(color: Color) {
    let choice = match color {
        Color::Auto => 0,
        Color::Always => 1,
        Color::Never => 2,
    };
    CHOICE.store(choice, Ordering::Relaxed);
}

fn decide(terminal: bool) -> bool {
    match CHOICE.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => {
            terminal
                && std::env::var_os("NO_COLOR").is_none_or(|it| it.is_empty())
                && std::env::var_os("TERM").is_none_or(|term| term != "dumb")
        }
    }
}

/// Whether to colour standard output.
pub fn wanted() -> bool {
    decide(io::stdout().is_terminal())
}

/// Whether to colour standard error.
pub fn wanted_on_stderr() -> bool {
    decide(io::stderr().is_terminal())
}

/// An error as `substate:` prints it, its name in red where a terminal reads it.
pub fn error(message: &str) -> String {
    if wanted_on_stderr() {
        format!(
            "{} {}",
            styled(Style::Bad, "substate:"),
            spans(message, false)
        )
    } else {
        format!("substate: {message}")
    }
}

/// A warning on standard error, in yellow where a terminal reads it.
pub fn warning(message: &str) -> String {
    if wanted_on_stderr() {
        styled(Style::Warn, message)
    } else {
        message.to_owned()
    }
}

/// Text clap styled: with its styles where `on`, plain otherwise.
pub fn clap(text: &StyledStr, on: bool) -> String {
    if on {
        text.ansi().to_string()
    } else {
        text.to_string()
    }
}

/// Help clap renders, on standard output. Where a terminal reads it, it keeps
/// clap's styles and the command lists are painted as clap paints its own:
/// headings bold, commands in cyan.
pub fn help(text: &StyledStr) -> String {
    if wanted() {
        lists(&clap(text, true))
    } else {
        clap(text, false)
    }
}

fn lists(text: &str) -> String {
    text.split_inclusive('\n')
        .map(|line| {
            let (body, end) = line
                .strip_suffix('\n')
                .map_or((line, ""), |body| (body, "\n"));
            format!("{}{end}", help_line(body))
        })
        .collect()
}

fn help_line(line: &str) -> String {
    if !line.starts_with(' ') && line.ends_with(':') && !line.contains("\x1b") {
        return styled(Style::Strong, line);
    }
    if let Some(entry) = line.strip_prefix("  ")
        && let Some((name, about)) = entry.split_once("  ")
        && !name.is_empty()
        && !name.contains(' ')
        && !name.contains('\x1b')
    {
        let gap = &about[..about.len() - about.trim_start().len()];
        return format!(
            "  {}  {gap}{}",
            styled(Style::Code, name),
            about.trim_start()
        );
    }
    if let Some((what, command)) = line.split_once(": substate ") {
        return format!(
            "{what}: {}",
            styled(Style::Code, &format!("substate {command}"))
        );
    }
    line.to_owned()
}

/// A line a command printed, at a terminal.
pub fn line(text: &str) -> String {
    let body = text.trim_start();
    let indent = &text[..text.len() - body.len()];
    // JSON is for a program, colour or not.
    if body.starts_with('{') || body.starts_with('[') {
        return text.to_owned();
    }
    // Something to type, alone on its line.
    if indent.len() == 2 && body.starts_with("substate ") {
        return format!("{indent}{}", styled(Style::Code, body));
    }
    // A detail under a line, as `  link=…`.
    if !indent.is_empty()
        && let Some((name, _)) = body.split_once('=')
        && !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphabetic())
    {
        return format!("{indent}{}", styled(Style::Quiet, body));
    }
    format!("{indent}{}", spans(body, true))
}

const OUTCOMES: [(&str, Style); 22] = [
    ("failed", Style::Bad),
    ("failure", Style::Bad),
    ("red", Style::Bad),
    ("error", Style::Bad),
    ("broken", Style::Bad),
    ("refused", Style::Bad),
    ("passed", Style::Good),
    ("success", Style::Good),
    ("green", Style::Good),
    ("ready", Style::Good),
    ("landed", Style::Good),
    ("merged", Style::Good),
    ("cleared", Style::Good),
    ("Continue", Style::Good),
    ("Paired.", Style::Good),
    ("waiting", Style::Warn),
    ("Waiting", Style::Warn),
    ("queued", Style::Warn),
    ("Queued", Style::Warn),
    ("running", Style::Warn),
    ("Unconfirmed", Style::Warn),
    ("Possible", Style::Warn),
];

/// What ends a word that isn't the word's.
const TRAILING: [char; 5] = [',', ':', '.', ')', ';'];

/// Backticks as code, links underlined, and with `outcomes`, words that say
/// how something went in their colour. An error's line is red already.
fn spans(text: &str, outcomes: bool) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('`')
            && let Some(end) = after.find('`')
            && end > 0
        {
            out.push_str(&styled(Style::Code, &after[..end]));
            rest = &after[end + 1..];
            continue;
        }
        let at_word = out.is_empty() || out.ends_with(|c: char| c.is_whitespace() || c == '(');
        let token = rest.split(char::is_whitespace).next().unwrap_or_default();
        if at_word && !token.is_empty() {
            let word = token.trim_end_matches(TRAILING);
            let style = if word.starts_with("https://") || word.starts_with("http://") {
                Some(Style::Link)
            } else if outcomes {
                OUTCOMES
                    .iter()
                    .find(|(said, _)| *said == word || *said == token)
                    .map(|(_, style)| *style)
            } else {
                None
            };
            if let Some(style) = style {
                let said = if token == "Paired." { token } else { word };
                out.push_str(&styled(style, said));
                rest = &rest[said.len()..];
                continue;
            }
        }
        let mut chars = rest.chars();
        if let Some(c) = chars.next() {
            out.push(c);
        }
        rest = chars.as_str();
    }
    out
}

/// What a command writes, painted a line at a time when `on`, and passed
/// through untouched otherwise.
pub struct Lines<W: Write> {
    out: W,
    on: bool,
    /// The start of a line not ended yet.
    held: Vec<u8>,
}

impl<W: Write> Lines<W> {
    pub fn new(out: W, on: bool) -> Self {
        Self {
            out,
            on,
            held: Vec::new(),
        }
    }

    fn emit(&mut self, line: &[u8]) -> io::Result<()> {
        match std::str::from_utf8(line) {
            Ok(text) => self.out.write_all(self::line(text).as_bytes()),
            Err(_) => self.out.write_all(line),
        }
    }
}

impl<W: Write> Write for Lines<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !self.on {
            return self.out.write(buf);
        }
        self.held.extend_from_slice(buf);
        while let Some(end) = self.held.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.held.drain(..=end).collect();
            self.emit(&line[..end])?;
            self.out.write_all(b"\n")?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.held.is_empty() {
            let line = std::mem::take(&mut self.held);
            self.emit(&line)?;
        }
        self.out.flush()
    }
}

impl<W: Write> Drop for Lines<W> {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_painted_by_what_it_says_and_json_is_left_alone() {
        assert_eq!(
            line("substate/health/main changed to red."),
            format!(
                "substate/health/main changed to {}.",
                styled(Style::Bad, "red")
            )
        );
        assert_eq!(
            line("Possible overlap in a.rs. No one has precedence."),
            format!(
                "{} overlap in a.rs. No one has precedence.",
                styled(Style::Warn, "Possible")
            )
        );
        assert_eq!(
            line("  link=https://x"),
            format!("  {}", styled(Style::Quiet, "link=https://x"))
        );
        assert_eq!(line(r#"{"key":"red"}"#), r#"{"key":"red"}"#);
        // Part of a word is not the word.
        assert_eq!(line("redirected and unready"), "redirected and unready");
    }

    #[test]
    fn painting_off_writes_every_byte_as_it_was() {
        let mut out = Vec::new();
        Lines::new(&mut out, false)
            .write_all(b"failed\npart")
            .unwrap();
        assert_eq!(out, b"failed\npart");
        let mut out = Vec::new();
        Lines::new(&mut out, true)
            .write_all(b"failed\npart")
            .unwrap();
        assert_eq!(
            out,
            format!("{}\npart", styled(Style::Bad, "failed")).into_bytes()
        );
    }
}
