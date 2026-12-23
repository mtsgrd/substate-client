//! Inspect only simple shell chains. Never retain status values or command text.
use super::scripts::identifier;
use crate::Action;

#[derive(Default)]
pub(super) struct Commands {
    pub calls: Vec<String>,
    pub keys: Vec<String>,
}

pub(super) const RESULT_ARGS: &str = r#""$STATUS" --commit "$TESTED_SHA""#;

/// The key `part` publishes, if it is a `substate set` the command line
/// takes: parsing it as the command line does checks the key.
fn publisher(part: &str) -> Option<String> {
    if let Some(prefix) = part.strip_suffix(RESULT_ARGS) {
        let key = prefix.strip_prefix("substate set ")?.strip_suffix(' ')?;
        Action::parse(&["set", key, "passed"]).ok()?;
        return Some(key.into());
    }
    let literal = [
        r#" --commit "$(git rev-parse HEAD)""#,
        r#" --commit "$GITHUB_SHA""#,
        " --commit ${{ github.sha }}",
    ]
    .into_iter()
    .find_map(|suffix| part.strip_suffix(suffix))
    .unwrap_or(part);
    let words = literal.split_ascii_whitespace().collect::<Vec<_>>();
    let ["substate", args @ ..] = words.as_slice() else {
        return None;
    };
    let key = match args {
        // `-` is a value read from standard input: parsing it here would read
        // discovery's own. It is no literal status, so the line is skipped.
        ["set", _, "-", ..] => return None,
        ["set", key, _] => *key,
        ["set", key, _, "--commit", _] if literal == part => *key,
        _ => return None,
    };
    Action::parse(args).ok()?;
    Some(key.into())
}

pub(super) fn inspect(command: &str) -> Commands {
    let mut result = Commands::default();
    for part in command.trim_end_matches(['\r', '\n']).split("&&") {
        let part = part.trim_matches([' ', '\t']);
        if part.contains(['\n', '\r']) {
            return Commands::default();
        }
        if let Some(key) = publisher(part) {
            result.keys.push(key);
            continue;
        }
        if !part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-/ \t".contains(&b))
        {
            return Commands::default();
        }
        let mut words = part.split_ascii_whitespace();
        match words.next() {
            Some("npm" | "pnpm" | "yarn") => {
                if let (Some("run"), Some(name), None) = (words.next(), words.next(), words.next())
                    && identifier(name)
                {
                    result.calls.push(name.to_owned());
                }
            }
            None | Some("cd" | "pushd" | "popd" | "source" | "." | "eval" | "exec") => {
                return Commands::default();
            }
            Some(_) => (),
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_templates_without_losing_script_dependencies() {
        for args in [
            RESULT_ARGS,
            r#"ready --commit "$(git rev-parse HEAD)""#,
            r#"passed --commit "$GITHUB_SHA""#,
            "passed --commit ${{ github.sha }}",
            "failed",
        ] {
            let result = inspect(&format!(
                "npm run compile && substate set checks/api {args}"
            ));
            assert_eq!(result.keys, ["checks/api"]);
            assert_eq!(result.calls, ["compile"]);
        }
    }

    #[test]
    fn ignores_indirect_or_invalid_publishers() {
        for command in [
            "echo substate set key ready",
            "echo 'x && substate set key ready && y'",
            "substate set $KEY ready",
            "substate set checks/api ready --commit invalid",
            "substate set Branch/main ready",
            "substate set --watch ready",
            "substate set key ready; echo secret",
            "substate set key ready && echo $SECRET",
            "substate set key ready\nexit 0",
            "substate set key -",
        ] {
            assert!(inspect(command).keys.is_empty(), "{command}");
        }
    }
}
