//! Short-lived, checkout-local editor. No account credentials or network
//! service. File access requires the launch capability and this exact origin.
use super::{Hint, catalog, files};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    List,
    Open {
        id: String,
    },
    History {
        id: String,
    },
    Preview {
        id: String,
        original: Option<String>,
        text: String,
        sample: bool,
    },
    Save {
        id: String,
        original: Option<String>,
        text: String,
    },
}

fn preview(hint: Hint<'_>, yaml: &str, second: bool) -> io::Result<String> {
    let branch = if second {
        "billing/tax"
    } else {
        "auth-refresh"
    };
    let commit = if second { "b904af2" } else { "a83bc21" };
    let doc = hint.describe(yaml)?;
    if let Hint::Role(name) = hint {
        let role = crate::roles::parse(name, yaml)?;
        let branch = if role.when.default_branch == Some(true) {
            "master"
        } else {
            branch
        };
        let key = role.when.key.replace("**", branch).replace('*', branch);
        let value = role
            .when
            .equals
            .as_deref()
            .unwrap_or(if key.ends_with("/head") {
                commit
            } else {
                "ready"
            });
        let mut fields = vec![
            ("branch", branch),
            ("commit", commit),
            ("value", value),
            ("key", &key),
            ("default_branch", "master"),
        ];
        if let Some(source) = &role.when.source {
            fields.push(("source", source));
        }
        return substate_client::output::hints::expand(&role.instructions, &fields)
            .map_err(io::Error::other);
    }
    let fields = [
        ("branch", branch),
        ("commit", commit),
        ("source", if second { "linear" } else { "sentry" }),
        ("key", if second { "issue/12" } else { "issue/428" }),
        ("status", if second { "ready" } else { "failed" }),
        (
            "path",
            if second {
                "src/billing.rs"
            } else {
                "src/session.rs"
            },
        ),
    ];
    substate_client::output::hints::expand(doc["text"].as_str().unwrap_or_default(), &fields)
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .map_err(io::Error::other)
}

fn apply(root: &Path, request: Request) -> io::Result<Value> {
    let save = matches!(request, Request::Save { .. });
    let second = matches!(request, Request::Preview { sample: true, .. });
    match request {
        Request::List => Ok(
            json!({"items":catalog(root)?,"repo":root.file_name().and_then(|v|v.to_str()).unwrap_or("Checkout"),
            "branch":crate::discovery::git_bounded(root,&["rev-parse","--abbrev-ref","HEAD"],1024).unwrap_or_default().trim()}),
        ),
        Request::Open { id } => Hint::parse(&id)?.open(root),
        Request::History { id } => files::history(root, Hint::parse(&id)?),
        Request::Save { id, original, text }
        | Request::Preview {
            id, original, text, ..
        } => {
            let hint = Hint::parse(&id)?;
            let raw = original
                .clone()
                .or_else(|| hint.default_yaml())
                .ok_or_else(|| io::Error::other("Missing role"))?;
            let yaml = files::revised(hint, &raw, &text)?;
            if save {
                files::save(root, hint, original.as_deref(), &yaml)?;
                return hint.open(root);
            }
            Ok(json!({"preview":preview(hint,&yaml,second)?,"yaml":yaml}))
        }
    }
}

fn reply(mut stream: &TcpStream, status: &str, mime: &str, body: &str) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: {mime}; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nCross-Origin-Resource-Policy: same-origin\r\nContent-Security-Policy: default-src 'self'; base-uri 'none'; frame-ancestors 'none'; object-src 'none'; form-action 'none'\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body.as_bytes())
}

fn handle(stream: &TcpStream, root: &Path, host: &str, token: &str) -> io::Result<()> {
    let timeout = Some(Duration::from_secs(3));
    stream.set_read_timeout(timeout)?;
    stream.set_write_timeout(timeout)?;
    let mut input = BufReader::new(stream);
    let mut header = String::new();
    while !header.ends_with("\r\n\r\n") {
        if (&mut input).take(8192).read_line(&mut header)? == 0 || header.len() > 8192 {
            return Ok(());
        }
    }
    let get = |key: &str| {
        let mut matches = header
            .lines()
            .filter_map(|line| line.split_once(':'))
            .filter(|(k, _)| k.eq_ignore_ascii_case(key));
        let (_, v) = matches.next()?;
        matches.next().is_none().then(|| v.trim())
    };
    let deny = || {
        reply(
            stream,
            "403 Forbidden",
            "text/plain",
            "Open the editor from Substate.",
        )
    };
    if get("Host") != Some(host) {
        return deny();
    }
    match header.lines().next() {
        Some("GET / HTTP/1.1") => reply(stream, "200 OK", "text/html", include_str!("editor.html")),
        Some("GET /editor.js HTTP/1.1") => reply(
            stream,
            "200 OK",
            "text/javascript",
            include_str!("editor.js"),
        ),
        Some("GET /editor.css HTTP/1.1") => {
            reply(stream, "200 OK", "text/css", include_str!("editor.css"))
        }
        Some("POST /hints HTTP/1.1") => {
            let Some(len) = get("Content-Length")
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|n| *n <= 131072)
            else {
                return deny();
            };
            let mut bytes = vec![0; len];
            input.read_exact(&mut bytes)?;
            // Read the bounded body before rejecting to avoid resetting the connection.
            if get("Origin") != Some(format!("http://{host}").as_str())
                || get("Authorization") != Some(format!("Bearer {token}").as_str())
                || get("Content-Type") != Some("application/json")
            {
                return deny();
            }
            let Ok(request) = serde_json::from_slice(&bytes) else {
                return deny();
            };
            match apply(root, request) {
                Ok(data) => reply(stream, "200 OK", "application/json", &data.to_string()),
                Err(e) => reply(
                    stream,
                    "400 Bad Request",
                    "application/json",
                    &json!({"error":e.to_string()}).to_string(),
                ),
            }
        }
        _ => deny(),
    }
}

pub(super) fn serve(root: &Path, open: bool) -> io::Result<()> {
    let socket = TcpListener::bind(("127.0.0.1", 0))?;
    let host = socket.local_addr()?.to_string();
    let token = crate::live::unique_id().map_err(io::Error::other)?;
    let url = format!("http://{host}/#{token}");
    writeln!(io::stdout(), "{url}")?;
    io::stdout().flush()?;
    if open {
        let launcher = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        let _ = Command::new(launcher)
            .arg(&url)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let start = Instant::now();
    for stream in socket.incoming() {
        if start.elapsed() > Duration::from_secs(3600) {
            break;
        }
        let stream = stream?;
        let _ = handle(&stream, root, &host, &token);
    }
    Ok(())
}
