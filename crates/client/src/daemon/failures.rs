//! Tells a session what became of the failing tests it asked about. The
//! service says what happened at which commit; Git here says whether that
//! is news to this branch. A fix it lacks, or word that the default branch
//! has the failure, wakes it. Who fixes it rides along.
use crate::state::Session;
use substate_client::output::failures as output;
use substate_observation::{contains, default_branch};
use substate_protocol::failures::{News as Item, Operation, What};
use substate_protocol::{Batch, Registration, Service};

/// What a wake says of failing tests, and what is heard once printed.
#[derive(Default)]
pub(super) struct News {
    pub text: String,
    pub wakes: bool,
    pub heard: Vec<u64>,
}

/// Have the service forget what the session was told, and say what it did.
pub(super) fn confirm(service: &mut dyn Service, actor: &Registration, told: Vec<u64>) -> Vec<u64> {
    let ids = told.clone();
    if !told.is_empty() && service.failures(actor, Operation::Heard { ids }).is_ok() {
        told
    } else {
        vec![]
    }
}

/// The news of failing tests in what the service answered. Desktop's reads
/// tell it, as of comments.
pub(super) fn take(session: &mut Session, batch: &mut Option<Batch>, desktop: bool) -> News {
    match batch {
        Some(batch) if !desktop => news(session, &std::mem::take(&mut batch.failures)),
        _ => News::default(),
    }
}

/// What of `items` the session has yet to hear, by what its branch holds.
fn news(session: &mut Session, items: &[Item]) -> News {
    let root = session.binding.as_ref().map(|b| b.root.clone());
    let Some(root) = root.filter(|_| !items.is_empty()) else {
        return News::default();
    };
    let main = default_branch(&root).unwrap_or_else(|| "the default branch".into());
    let has = |commit: &str| contains(&root, commit, "HEAD") == Some(true);
    sort(session, items, &main, has)
}

/// What says nothing to a branch that `has` a commit or not counts as heard
/// at once.
fn sort(session: &mut Session, items: &[Item], main: &str, has: impl Fn(&str) -> bool) -> News {
    let mut news = News::default();
    for item in items {
        if session.failures.contains(&item.id) {
            continue;
        }
        let (silent, wakes) = match &item.what {
            What::Over(over) if has(&over.commit) => (over.cause.is_some(), false),
            What::Over(_) => (false, true),
            What::Default { commit } => (!has(commit), true),
            What::Fixing { .. } | What::Stopped { .. } => (false, false),
        };
        if silent {
            session.failures.push(item.id);
            continue;
        }
        news.wakes |= wakes;
        news.text.push_str(&output::told(item, wakes, main));
        news.heard.push(item.id);
    }
    news
}

#[cfg(test)]
mod tests {
    use super::*;
    use substate_protocol::failures::Over;

    #[test]
    fn news_wakes_only_a_branch_it_changes_something_for() {
        let mut session = Session::default();
        let (has, lacks) = ("a".repeat(40), "f".repeat(40));
        let over = |commit: &str, cause: Option<&str>| {
            What::Over(Over {
                commit: commit.into(),
                by: Some("export".into()),
                cause: cause.map(Into::into),
                at: 0,
            })
        };
        let default = |commit: &str| What::Default {
            commit: commit.into(),
        };
        // Whether it is told, and whether it wakes.
        let cases = [
            (over(&lacks, Some("rounding")), (true, true)),
            (over(&has, Some("rounding")), (false, false)),
            (over(&has, None), (true, false)),
            (default(&has), (true, true)),
            (default(&lacks), (false, false)),
            (What::Stopped { by: None }, (true, false)),
        ];
        for (id, (what, expected)) in (1..).zip(cases) {
            let test = "a".into();
            let items = [Item { id, test, what }];
            let told = sort(&mut session, &items, "main", |commit| commit == has);
            assert_eq!((!told.text.is_empty(), told.wakes), expected, "{items:?}");
            session.failures.extend(told.heard);
            let again = sort(&mut session, &items, "main", |commit| commit == has);
            assert!(again.text.is_empty(), "told twice");
        }
    }
}
